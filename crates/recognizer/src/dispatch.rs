//! 单路复核与首识竞速。每次只交付一个结果，未选中的异步请求随调用结束而取消。
use crate::{normalize_basic, RecognitionResult, Recognizer, RecognizerChain, RecognizerError};
use audio_capture::AudioClip;
use std::{
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

type Reply = Result<Option<RecognitionResult>, RecognizerError>;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Route {
    Primary,
    Netease,
    Both,
}

#[derive(Default)]
struct Health {
    failures: u32,
    retry: Option<Instant>,
}
impl Health {
    fn ready(&self, now: Instant) -> bool {
        self.retry.is_none_or(|t| now >= t)
    }
    fn observe(&mut self, res: &Reply, retry_after: Option<Duration>) {
        if res.is_ok() {
            *self = Self::default();
            return;
        }
        self.failures = self.failures.saturating_add(1);
        let limited = matches!(res, Err(RecognizerError::RateLimited(_)));
        if !limited && self.failures < 2 {
            return;
        }
        let delay = if limited { 30 } else { 5 };
        let backoff =
            Duration::from_secs((delay << self.failures.saturating_sub(1).min(6)).min(300));
        let delay = backoff.max(retry_after.unwrap_or_default());
        self.retry = Instant::now().checked_add(delay);
        log::warn!("[REC] 当前识曲来源冷却 {}s", delay.as_secs());
    }
}

pub struct Dispatcher {
    primary: RecognizerChain,
    secondary: Option<Arc<dyn Recognizer>>,
    health: Mutex<[Health; 2]>,
}

impl Dispatcher {
    pub fn new(chain: RecognizerChain) -> Self {
        let (secondary, primary): (Vec<_>, Vec<_>) = chain
            .recognizers
            .into_iter()
            .partition(|r| r.id() == "netease");
        Self {
            primary: RecognizerChain {
                recognizers: primary,
            },
            secondary: secondary.into_iter().next(),
            health: Mutex::default(),
        }
    }
    pub async fn recognize_primary(&self, clip: &AudioClip) -> Reply {
        self.primary.recognize(clip).await
    }
    pub fn is_empty(&self) -> bool {
        self.primary.is_empty() && self.secondary.is_none()
    }
    pub fn available(&self, desired: Route, enabled: bool, now: Instant) -> Option<Route> {
        if !enabled || self.secondary.is_none() {
            return (!self.primary.is_empty()
                && (!enabled || self.health.lock().unwrap()[0].ready(now)))
            .then_some(Route::Primary);
        }
        let health = self.health.lock().unwrap();
        match (
            !self.primary.is_empty() && health[0].ready(now),
            health[1].ready(now),
        ) {
            (true, true) => Some(desired),
            (true, false) => Some(Route::Primary),
            (false, true) => Some(Route::Netease),
            _ => None,
        }
    }
    async fn request(&self, secondary: bool, clip: &AudioClip) -> Reply {
        let started = Instant::now();
        let (reply, wait) = if secondary {
            let Some(ne) = &self.secondary else {
                return Err(RecognizerError::Network("未启用网易云识曲".into()));
            };
            let hit = ne.recognize(clip).await.map(|res| {
                res.filter(|h| {
                    // 合成人声的标注常与原版共享整段伴奏，不作为可靠的录音候选。
                    let title = h.track.title.trim_start().to_ascii_lowercase();
                    !["【ai", "[ai", "(ai ", "（ai "]
                        .iter()
                        .any(|s| title.starts_with(s))
                })
            });
            (hit, ne.retry_after())
        } else {
            (self.primary.recognize(clip).await, None)
        };
        self.health.lock().unwrap()[secondary as usize].observe(&reply, wait);
        let state = match &reply {
            Ok(Some(_)) => "命中",
            Ok(None) => "未命中",
            Err(_) => "异常",
        };
        log::info!(
            "[REC] {} {state} {}ms",
            if secondary { "netease" } else { "primary" },
            started.elapsed().as_millis()
        );
        reply
    }
    /// 布尔值表示存在曲目冲突，交给同步引擎用独立片段复核。
    pub async fn recognize(&self, route: Route, clip: &AudioClip) -> (Reply, bool) {
        self.recognize_tracking(route, clip, None).await
    }

    /// 复核中保留正在播放的录音编号及预期位置，避免跨语言元数据变化触发重复查词。
    pub async fn recognize_tracking(
        &self,
        route: Route,
        clip: &AudioClip,
        pinned: Option<(u64, f64)>,
    ) -> (Reply, bool) {
        self.recognize_with_candidate(route, clip, pinned, &mut None).await
    }

    /// 仅传出同一音频上已返回且位置吻合的第二个结果，取词前另行核对版本和歌手。
    pub async fn recognize_with_candidate(
        &self,
        route: Route,
        clip: &AudioClip,
        pinned: Option<(u64, f64)>,
        candidate: &mut Option<crate::Track>,
    ) -> (Reply, bool) {
        *candidate = None;
        if route != Route::Both {
            return (self.request(route == Route::Netease, clip).await, false);
        }
        let primary = self.request(false, clip);
        let other = self.request(true, clip);
        tokio::pin!(primary, other);
        tokio::select! {
            biased;
            a = &mut primary => {
                let check_suffix = matches!(&a, Ok(Some(h)) if clip.is_microphone && lyric_suffix(&h.track.title));
                if matches!(&a, Ok(Some(h)) if !suspect(h) && !check_suffix) {
                    return (a, false);
                }
                let wait = if check_suffix && matches!(&a, Ok(Some(h)) if !suspect(h)) { 200 } else { 600 };
                match tokio::time::timeout(Duration::from_millis(wait), other).await {
                    Ok(b) => choose(a, b, pinned, clip.is_microphone),
                    Err(_) if wait < 600 => (a, false),
                    Err(_) => {
                        let timeout = Err(RecognizerError::Network("网易云识曲等待超时".into()));
                        self.health.lock().unwrap()[1].observe(&timeout, None);
                        if matches!(a, Ok(None)) { (timeout, false) } else { (a, false) }
                    }
                }
            },
            b = &mut other => {
                let Ok(Some(second)) = &b else {
                    return choose(primary.await, b, pinned, clip.is_microphone);
                };
                let verify = cover_candidate(second);
                match tokio::time::timeout(Duration::from_millis(600), primary).await {
                    Ok(a) => {
                        if let Ok(Some(first)) = &a {
                            if !verify && !suspect(first) && (first.rate - 1.).abs() < 0.015
                                && (first.offset_secs - second.offset_secs).abs() <= 0.12
                                && first.alternatives.iter().all(|alt| (alt.offset_secs - first.offset_secs).abs() < 0.4)
                            {
                                *candidate = Some(second.track.clone());
                            }
                        }
                        choose(a, b, pinned, clip.is_microphone)
                    },
                    Err(_) => (b, verify),
                }
            }
        }
    }
}

fn cover_candidate(h: &RecognitionResult) -> bool {
    let name = h.track.title.to_ascii_lowercase();
    ["(cover", "（cover", "翻唱", "cover】", "cover]", "cover）", "cover)"]
        .iter().any(|s| name.contains(s))
}

// 翻唱上传时常在歌名后附上一句歌词。仅用于等待已在进行的另一请求。
fn lyric_suffix(title: &str) -> bool {
    let Some((base, rest)) = title.rsplit_once(['(', '（']) else { return false };
    let name = rest.to_ascii_lowercase();
    !["演唱会", "演唱會", "现场", "現場", "主题", "主題", "片头", "片頭", "片尾", "原声", "原聲",
      "插曲", "电影", "電影", "电视", "電視", "国语", "國語", "粤语", "粵語", "版本", "live", "remix"]
        .iter().any(|credit| name.contains(credit))
        && !base.trim().is_empty() && rest.trim_end().ends_with([')', '）'])
        && rest.chars().filter(|c| ('一'..='鿿').contains(c)).take(7).count() == 7
}

fn suspect(h: &RecognitionResult) -> bool {
    (h.rate - 1.).abs() >= 0.03 && h.alternatives.len() <= 1
}

fn choose(a: Reply, b: Reply, pinned: Option<(u64, f64)>, microphone: bool) -> (Reply, bool) {
    match (&a, &b) {
        (Ok(Some(x)), Ok(Some(y))) => {
            // 两个来源均已返回时才比较，正常的首识和单路复核没有额外等待。
            let same_title = normalize_basic(&x.track.title) == normalize_basic(&y.track.title);
            let same_artist = normalize_basic(&x.track.artist) == normalize_basic(&y.track.artist);
            let conflict = !same_title || !same_artist || (x.offset_secs - y.offset_secs).abs() > 4.;
            let cjk = |s: &str| s.chars().any(|c| ('一'..='鿿').contains(&c));
            let conflict_artist = same_title && !same_artist && cjk(&x.track.artist) == cjk(&y.track.artist);
            let variant = |s: &str| {
                let name = s.to_ascii_lowercase();
                (name.contains("remix"), ["(live", "（live", "现场", " - live"].iter().any(|t| name.contains(t)))
            };
            // 同名异人且主结果附有长句时，先用有编号的简短曲名取独立声音复核。
            if microphone && same_title && !same_artist && lyric_suffix(&x.track.title)
                && variant(&x.track.title) == (false, false)
                && !y.track.title.contains(['(', '（', '[', '【']) && !cover_candidate(y)
                && y.track.netease_id().is_some() && !x.track.artist.trim().is_empty()
                && !y.track.artist.trim().is_empty() && variant(&y.track.title) == (false, false)
                && (x.offset_secs - y.offset_secs).abs() <= 1.
            {
                return (b, true);
            }
            if conflict && !suspect(x) && !conflict_artist && !cover_candidate(y)
                && variant(&x.track.title) == variant(&y.track.title)
                && (x.offset_secs - y.offset_secs).abs() <= 0.4
                && pinned.is_some_and(|(id, pos)| {
                    y.track.netease_id() == Some(id) && (pos - y.offset_secs).abs() <= 0.4
                })
            {
                log::info!("[REC] 双路位置一致，保留当前录音和歌词");
                (b, false)
            } else if conflict && suspect(x) {
                (b, true)
            } else {
                (a, false)
            }
        }
        (Ok(Some(_)), _) => (a, false),
        (_, Ok(Some(y))) => {
            let needs_confirmation = cover_candidate(y);
            (b, needs_confirmation)
        }
        (Err(_), _) => (a, false),
        _ => (b, false),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{AlternativeOffset, Track};
    use async_trait::async_trait;
    use std::sync::atomic::{AtomicUsize, Ordering};
    struct TestSource(&'static str, u64, Reply, Arc<AtomicUsize>);
    #[async_trait]
    impl Recognizer for TestSource {
        fn id(&self) -> &'static str {
            self.0
        }
        async fn recognize(&self, _: &AudioClip) -> Reply {
            self.3.fetch_add(1, Ordering::Relaxed);
            tokio::time::sleep(Duration::from_millis(self.1)).await;
            self.2.clone()
        }
    }
    fn clip() -> AudioClip {
        AudioClip {
            start: Instant::now(),
            end: Instant::now(),
            samples: vec![],
            is_microphone: true,
            device_id: String::new(),
        }
    }
    fn hit(provider: &str, title: &str, rate: f64) -> Reply {
        Ok(Some(RecognitionResult {
            track: Track {
                title: title.to_string(),
                artist: "测试".into(),
                album: None,
                cover_url: None,
                isrc: None,
                duration_secs: None,
                provider: provider.to_string(),
                provider_track_id: None,
            },
            offset_secs: 169.,
            rate,
            alternatives: vec![AlternativeOffset {
                id: "recording".into(),
                offset_secs: 169.,
            }],
            rtt_ms: 52,
        }))
    }
    fn both(a: u64, x: Reply, b: u64, y: Reply) -> (Dispatcher, Arc<AtomicUsize>) {
        let calls = Arc::new(AtomicUsize::new(0));
        (
            Dispatcher::new(RecognizerChain {
                recognizers: vec![
                    Arc::new(TestSource("shazam", a, x, Arc::default())),
                    Arc::new(TestSource("netease", b, y, calls.clone())),
                ],
            }),
            calls,
        )
    }
    #[tokio::test(start_paused = true)]
    async fn prefer_primary_only_inside_grace_and_do_not_wait_on_miss() {
        for (a, b, ok, provider, delay) in [
            (30, 250, true, "shazam", 30),
            (440, 40, true, "shazam", 440),
            (610, 40, true, "shazam", 610),
            (800, 40, true, "netease", 640),
            (40, 100, false, "netease", 100),
            (200, 40, false, "netease", 200),
        ] {
            let x = if ok {
                hit("shazam", "I Do", 1.01)
            } else {
                Ok(None)
            };
            let (d, _) = both(a, x, b, hit("netease", "I Do", 1.));
            let t = tokio::time::Instant::now();
            let h = d.recognize(Route::Both, &clip()).await.0.unwrap().unwrap();
            assert_eq!(h.track.provider, provider);
            if provider == "shazam" {
                assert_eq!(h.rate, 1.01);
                assert_eq!(h.alternatives.len(), 1);
            }
            assert!(t.elapsed().as_millis().abs_diff(delay) <= 3);
        }
    }
    #[tokio::test(start_paused = true)]
    async fn suspect_speed_does_not_override_original() {
        for (a, b) in [(265, 350), (265, 122)] {
            let (d, _) = both(
                a,
                hit("shazam", "时间是个庸医(车载版)", 1.043),
                b,
                hit("netease", "时过境迁", 1.),
            );
            let (r, disputed) = d.recognize(Route::Both, &clip()).await;
            assert!(disputed);
            assert_eq!(r.unwrap().unwrap().track.title, "时过境迁");
        }
    }
    #[tokio::test(start_paused = true)]
    async fn abnormal_rate_in_a_same_title_cover_needs_another_sample() {
        let mut second = hit("netease", "同名歌曲", 1.);
        second.as_mut().unwrap().as_mut().unwrap().track.artist = "另一位歌手".into();
        let (d, _) = both(250, hit("shazam", "同名歌曲", 1.043), 320, second);
        let (r, conflict) = d.recognize(Route::Both, &clip()).await;
        assert!(conflict);
        assert_eq!(r.unwrap().unwrap().track.provider, "netease");
    }

    #[tokio::test(start_paused = true)]
    async fn independent_limits_and_no_extra_calls() {
        let (d, count) = both(
            40,
            Ok(None),
            10,
            Err(RecognizerError::RateLimited("netease".into())),
        );
        d.recognize(Route::Primary, &clip()).await.0.unwrap();
        assert_eq!(count.load(Ordering::Relaxed), 0);
        assert!(d.recognize(Route::Both, &clip()).await.0.is_err());
        assert_eq!(
            d.available(Route::Both, true, Instant::now()),
            Some(Route::Primary)
        );
        assert_eq!(
            d.available(Route::Both, true, Instant::now() + Duration::from_secs(31)),
            Some(Route::Both)
        );
        assert_eq!(
            d.available(Route::Netease, false, Instant::now()),
            Some(Route::Primary)
        );
    }

    #[tokio::test(start_paused = true)]
    async fn localized_titles_and_unreliable_cover_do_not_preempt_a_normal_hit() {
        for (delay, translated) in [
            (400, "可惜没如果"),
            (1200, "【AI配音】可惜没如果"),
            (750, "可惜没如果 (Cover)"),
        ] {
            let (d, _) = both(
                delay,
                hit("shazam", "If Only", 1.),
                180,
                hit("netease", translated, 1.),
            );
            let (r, conflict) = d.recognize(Route::Both, &clip()).await;
            assert!(!conflict);
            assert_eq!(r.unwrap().unwrap().track.provider, "shazam");
        }
    }

    #[test]
    fn identical_timing_cannot_pin_another_singer_or_live_recording() {
        for (title,artist) in [("原曲","歌手乙"),("原曲 (Live)","测试")] {
            let mut secondary = hit("netease",title,1.);
            let second = &mut secondary.as_mut().unwrap().as_mut().unwrap().track;
            second.provider_track_id = Some("42".into());
            second.artist = artist.into();
            let (reply,_) = choose(hit("shazam","原曲",1.),secondary,Some((42,169.)),true);
            assert_eq!(reply.unwrap().unwrap().track.provider,"shazam");
        }
    }

    #[tokio::test(start_paused = true)]
    async fn a_cover_needs_confirmation_when_the_primary_is_late() {
        let (d, _) = both(5000, Ok(None), 100, hit("netease", "新歌 (Cover)", 1.));
        let begin = tokio::time::Instant::now();
        let (r, conflict) = d.recognize(Route::Both, &clip()).await;
        assert!(begin.elapsed().as_millis().abs_diff(700) <= 3);
        assert!(conflict && r.unwrap().is_some());
    }

    #[tokio::test(start_paused = true)]
    async fn long_lyric_suffix_with_another_singer_needs_a_clean_confirmation() {
        for (primary, secondary) in [(200, 300), (400, 200)] {
            let mut x = hit("shazam", "原曲（繁星照亮了远处的天空）", 1.);
            x.as_mut().unwrap().as_mut().unwrap().track.artist = "另一位".into();
            let mut y = hit("netease", "原曲", 1.);
            y.as_mut().unwrap().as_mut().unwrap().track.provider_track_id = Some("72".into());
            let (d, _) = both(primary, x, secondary, y);
            let (r, conflict) = d.recognize(Route::Both, &clip()).await;
            assert!(conflict);
            assert_eq!(r.unwrap().unwrap().track.provider, "netease");
        }
    }

    #[test]
    fn release_credits_are_not_lyric_suffixes() {
        for title in ["原曲（巡回演唱会现场录音）", "原曲（电影原声带中文主题曲）", "原曲 (電視劇粵語片尾曲)"] {
            assert!(!lyric_suffix(title));
        }
    }

    #[tokio::test(start_paused = true)]
    async fn extra_words_without_a_conflicting_singer_keep_the_primary() {
        for other in ["另一首歌", "原曲"] {
            let (d, _) = both(20, hit("shazam", "原曲（繁星照亮了远处的天空）", 1.), 60, hit("netease", other, 1.));
            let (r, conflict) = d.recognize(Route::Both, &clip()).await;
            assert!(!conflict);
            assert_eq!(r.unwrap().unwrap().track.provider, "shazam");
        }
    }
}
