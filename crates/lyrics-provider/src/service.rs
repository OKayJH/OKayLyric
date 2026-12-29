//! 多源并发歌词服务（LRCLIB + 网易云 + 酷狗）、繁转简规范化与外语全句自动补全翻译。

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use crate::kugou::KugouProvider;
use crate::lrc::{merge_translations_from_donor, propagate_repeated_line_translations, Lyrics};
use crate::lrclib::LrclibProvider;
use crate::netease::NeteaseProvider;
use crate::store::{CacheLookup, LocalStore};
use crate::translate::{
    fill_missing_translations, needs_foreign_translation, LyricsTranslator, OnlineLyricsTranslator,
};
use crate::zh::normalize_lyrics_to_simplified;
use crate::{LyricsError, LyricsProvider, TrackQuery};

/// 多源歌词调度器，支持三源并发拉取（LRCLIB + 网易云 + 酷狗）、中文源开关、择优评分、简体转换与外语译文自动补全。
pub struct MultiSourceLyricsService {
    lrclib: Arc<dyn LyricsProvider>,
    netease: Arc<dyn LyricsProvider>,
    kugou: Option<Arc<dyn LyricsProvider>>,
    translator: Option<Arc<dyn LyricsTranslator>>,
    store: Option<Arc<LocalStore>>,
    chinese_source_enabled: Arc<AtomicBool>,
    auto_translate_enabled: Arc<AtomicBool>,
    per_source_timeout: Duration,
    failed_translate_cooldown: Mutex<HashMap<String, Instant>>,
}

const TRANSLATE_FAIL_COOLDOWN: Duration = Duration::from_secs(120);

fn translate_cooldown_key(query: &TrackQuery) -> String {
    format!(
        "{}|{}",
        query.title.trim().to_lowercase(),
        query.artist.trim().to_lowercase()
    )
}

impl MultiSourceLyricsService {
    pub fn new(store: Option<Arc<LocalStore>>, chinese_source_enabled: bool) -> Self {
        Self::new_with_options(store, chinese_source_enabled, true)
    }

    pub fn new_with_options(
        store: Option<Arc<LocalStore>>,
        chinese_source_enabled: bool,
        auto_translate_enabled: bool,
    ) -> Self {
        Self {
            lrclib: Arc::new(LrclibProvider::new("https://lrclib.net")),
            netease: Arc::new(NeteaseProvider::new()),
            kugou: Some(Arc::new(KugouProvider::new())),
            translator: Some(Arc::new(OnlineLyricsTranslator::new())),
            store,
            chinese_source_enabled: Arc::new(AtomicBool::new(chinese_source_enabled)),
            auto_translate_enabled: Arc::new(AtomicBool::new(auto_translate_enabled)),
            per_source_timeout: Duration::from_secs(5),
            failed_translate_cooldown: Mutex::new(HashMap::new()),
        }
    }

    pub fn with_providers(
        lrclib: Arc<dyn LyricsProvider>,
        netease: Arc<dyn LyricsProvider>,
        store: Option<Arc<LocalStore>>,
        chinese_source_enabled: bool,
    ) -> Self {
        Self {
            lrclib,
            netease,
            kugou: None,
            translator: None,
            store,
            chinese_source_enabled: Arc::new(AtomicBool::new(chinese_source_enabled)),
            auto_translate_enabled: Arc::new(AtomicBool::new(false)),
            per_source_timeout: Duration::from_secs(5),
            failed_translate_cooldown: Mutex::new(HashMap::new()),
        }
    }

    pub fn with_providers_and_translator(
        lrclib: Arc<dyn LyricsProvider>,
        netease: Arc<dyn LyricsProvider>,
        translator: Arc<dyn LyricsTranslator>,
        store: Option<Arc<LocalStore>>,
        chinese_source_enabled: bool,
        auto_translate_enabled: bool,
    ) -> Self {
        Self {
            lrclib,
            netease,
            kugou: None,
            translator: Some(translator),
            store,
            chinese_source_enabled: Arc::new(AtomicBool::new(chinese_source_enabled)),
            auto_translate_enabled: Arc::new(AtomicBool::new(auto_translate_enabled)),
            per_source_timeout: Duration::from_secs(5),
            failed_translate_cooldown: Mutex::new(HashMap::new()),
        }
    }

    pub fn with_three_providers(
        lrclib: Arc<dyn LyricsProvider>,
        netease: Arc<dyn LyricsProvider>,
        kugou: Arc<dyn LyricsProvider>,
        store: Option<Arc<LocalStore>>,
        chinese_source_enabled: bool,
    ) -> Self {
        Self {
            lrclib,
            netease,
            kugou: Some(kugou),
            translator: None,
            store,
            chinese_source_enabled: Arc::new(AtomicBool::new(chinese_source_enabled)),
            auto_translate_enabled: Arc::new(AtomicBool::new(false)),
            per_source_timeout: Duration::from_secs(5),
            failed_translate_cooldown: Mutex::new(HashMap::new()),
        }
    }

    pub fn set_chinese_source_enabled(&self, enabled: bool) {
        self.chinese_source_enabled.store(enabled, Ordering::Relaxed);
    }

    pub fn is_chinese_source_enabled(&self) -> bool {
        self.chinese_source_enabled.load(Ordering::Relaxed)
    }

    pub fn set_auto_translate_enabled(&self, enabled: bool) {
        self.auto_translate_enabled.store(enabled, Ordering::Relaxed);
    }

    pub fn is_auto_translate_enabled(&self) -> bool {
        self.auto_translate_enabled.load(Ordering::Relaxed)
    }

    pub fn store(&self) -> Option<Arc<LocalStore>> {
        self.store.clone()
    }

    pub fn clear_translation_cooldown(&self, query: &TrackQuery) {
        let key = translate_cooldown_key(query);
        if let Ok(mut guard) = self.failed_translate_cooldown.lock() {
            guard.remove(&key);
        }
    }

    /// 对已有歌词异步检查并补全缺失的外语译文，回写 SQLite 缓存；失败时记录短暂冷却，避免阻塞首屏与重复请求。
    pub async fn ensure_translations(
        &self,
        query: &TrackQuery,
        lyrics: &Lyrics,
    ) -> Option<Lyrics> {
        self.translate_recording(query, lyrics, None).await
    }

    pub async fn translate_recording(
        &self,
        query: &TrackQuery,
        lyrics: &Lyrics,
        song_id: Option<u64>,
    ) -> Option<Lyrics> {
        if !self.is_auto_translate_enabled() {
            return None;
        }
        let translator = self.translator.as_ref()?;
        if !needs_foreign_translation(lyrics) {
            return None;
        }
        let key = translate_cooldown_key(query);
        if let Ok(guard) = self.failed_translate_cooldown.lock() {
            if let Some(failed_at) = guard.get(&key) {
                if failed_at.elapsed() < TRANSLATE_FAIL_COOLDOWN {
                    return None;
                }
            }
        }
        let mut updated = lyrics.clone();
        let changed = match tokio::time::timeout(
            Duration::from_secs(12),
            fill_missing_translations(&mut updated, translator.as_ref()),
        )
        .await
        {
            Ok(c) => c,
            Err(_) => {
                log::warn!("外语歌词补全翻译超时");
                false
            }
        };
        if !changed {
            if let Ok(mut guard) = self.failed_translate_cooldown.lock() {
                if guard.len() > 256 {
                    guard.retain(|_, ts| ts.elapsed() < TRANSLATE_FAIL_COOLDOWN);
                }
                guard.insert(key, Instant::now());
            }
            return None;
        }
        if let Ok(mut guard) = self.failed_translate_cooldown.lock() {
            guard.remove(&key);
        }
        normalize_lyrics_to_simplified(&mut updated);
        updated.recompute_flags();
        if let Some(store) = &self.store {
            store.put_recording(query, song_id, Some(&updated));
        }
        Some(updated)
    }

    /// 已经上屏的逐行歌词可在后台补齐时间，录音编号及原文保持不变。
    pub async fn refresh_word_times(
        &self, query: &TrackQuery, lyrics: &Lyrics, song_id: Option<u64>,
    ) -> Option<Lyrics> {
        let store = self.store.as_ref()?;
        if !self.is_chinese_source_enabled() || lyrics.has_word_timing || !lyrics.is_synced()
            || !store.claim_timing_refresh(query, song_id)
        {
            return None;
        }
        let fetch = async {
            if let Some(id) = song_id {
                self.netease.fetch_by_song_id(id, query.duration_secs).await
            } else {
                self.netease.fetch(query).await
            }
        };
        let mut donor = tokio::time::timeout(self.per_source_timeout, fetch).await.ok()?.ok()??;
        if !self.is_chinese_source_enabled() { return None; }
        normalize_lyrics_to_simplified(&mut donor);
        let CacheLookup::Hit(mut current) = store.get_recording(query, song_id) else { return None };
        if current.synced.len() != lyrics.synced.len()
            || current.synced.iter().zip(&lyrics.synced).any(|(a,b)| a.time != b.time || a.text != b.text)
            || fill_word_times(&mut current, &donor) == 0
        {
            return None;
        }
        store.put_recording(query, song_id, Some(&current));
        Some(current)
    }

    /// 声纹提供的录音编号优先于同名版本的搜索缓存，失败后仍允许其他来源提供同步歌词。
    pub async fn lookup_recording(
        &self, query: &TrackQuery, song_id: Option<u64>,
    ) -> (Option<u64>, Result<Option<Lyrics>, LyricsError>) {
        let Some(id) = song_id.filter(|id| *id > 0 && self.is_chinese_source_enabled()) else {
            return (None, self.get(query).await);
        };
        if let Some(store) = &self.store {
            if let CacheLookup::Hit(lyrics) = store.get_recording(query, Some(id)) {
                if lyrics.is_synced() { return (Some(id), Ok(Some(lyrics))); }
            }
        }
        let lookup = self.netease.fetch_by_song_id(id, query.duration_secs);
        if let Ok(Ok(Some(mut lyrics))) = tokio::time::timeout(Duration::from_millis(900), lookup).await {
            if lyrics.is_synced() && self.is_chinese_source_enabled() {
                propagate_repeated_line_translations(&mut lyrics.synced);
                normalize_lyrics_to_simplified(&mut lyrics);
                lyrics.recompute_flags();
                if !lyrics.has_word_timing {
                    if let Some(CacheLookup::Hit(cached)) = self.store.as_ref().map(|s| s.get_lyrics(query)) {
                        fill_word_times(&mut lyrics, &cached);
                    }
                }
                log::info!("[LYR] 网易云按录音编号取词，同步行={}", lyrics.synced.len());
                if let Some(store) = &self.store {
                    store.put_recording(query, Some(id), Some(&lyrics));
                }
                return (Some(id), Ok(Some(lyrics)));
            }
        }
        (None, self.get(query).await)
    }

    /// 优先查 SQLite 缓存；未命中时并发请求 LRCLIB、网易云与酷狗，
    /// 完成繁转简规范化与跨源译文借用后立即返回原文（外语在线补全交由后台异步推送，不阻塞首屏）。
    pub async fn get(&self, query: &TrackQuery) -> Result<Option<Lyrics>, LyricsError> {
        if let Some(store) = &self.store {
            match store.get_lyrics(query) {
                CacheLookup::Hit(mut cached) => {
                    log::info!("[LYR] 缓存来源={} 同步行={} 逐字={}", cached.source, cached.synced.len(), cached.has_word_timing);
                    normalize_lyrics_to_simplified(&mut cached);
                    return Ok(Some(cached));
                }
                CacheLookup::KnownMiss => {
                    log::info!("[LYR] 暂无匹配，等待缓存过期");
                    return Ok(None);
                }
                CacheLookup::Unknown => {}
            }
        }

        let use_cn = self.is_chinese_source_enabled();
        let timeout_dur = self.per_source_timeout;

        let (lrc_res, ne_res, kg_res) = if use_cn {
            let f1 = async {
                match tokio::time::timeout(timeout_dur, self.lrclib.fetch(query)).await {
                    Ok(res) => res,
                    Err(_) => Err(LyricsError::Network("LRCLIB 请求超时".into())),
                }
            };
            let f2 = async {
                match tokio::time::timeout(timeout_dur, self.netease.fetch(query)).await {
                    Ok(res) => res,
                    Err(_) => Err(LyricsError::Network("网易云歌词源请求超时".into())),
                }
            };
            let f3 = async {
                let Some(kg) = &self.kugou else {
                    return None;
                };
                Some(match tokio::time::timeout(timeout_dur, kg.fetch(query)).await {
                    Ok(res) => res,
                    Err(_) => Err(LyricsError::Network("酷狗歌词源请求超时".into())),
                })
            };
            let (a, b, c) = tokio::join!(f1, f2, f3);
            (a, Some(b), c)
        } else {
            let res = match tokio::time::timeout(timeout_dur, self.lrclib.fetch(query)).await {
                Ok(r) => r,
                Err(_) => Err(LyricsError::Network("LRCLIB 请求超时".into())),
            };
            (res, None, None)
        };

        let mut candidates: Vec<Lyrics> = Vec::new();
        let mut last_err: Option<LyricsError> = None;

        match lrc_res {
            Ok(Some(l)) => candidates.push(l),
            Ok(None) => {}
            Err(e) => {
                log::warn!("LRCLIB 拉取失败: {e}");
                last_err = Some(e);
            }
        }
        if let Some(res) = ne_res {
            match res {
                Ok(Some(l)) => candidates.push(l),
                Ok(None) => {}
                Err(e) => {
                    log::warn!("网易云歌词源拉取失败（已自动降级）: {e}");
                    if last_err.is_none() {
                        last_err = Some(e);
                    }
                }
            }
        }
        if let Some(res) = kg_res {
            match res {
                Ok(Some(l)) => candidates.push(l),
                Ok(None) => {}
                Err(e) => {
                    log::warn!("酷狗歌词源拉取失败（已自动降级）: {e}");
                    if last_err.is_none() {
                        last_err = Some(e);
                    }
                }
            }
        }

        log::info!("[LYR] 中文源={use_cn} 返回={:?}", candidates.iter()
            .map(|l| (&l.source, l.synced.len(), l.has_word_timing)).collect::<Vec<_>>());
        let donors: Vec<Lyrics> = candidates
            .iter()
            .filter(|c| (c.has_translation || c.has_word_timing) && c.is_synced())
            .cloned()
            .collect();

        let chosen = pick_best_lyrics(query, candidates);
        if let Some(mut lyrics) = chosen {
            if let (Some(a), Some(b)) = (query.duration_secs, lyrics.duration_secs) {
                if (a - b).abs() > 3.5 && lyrics.is_synced() {
                    lyrics.drop_timings();
                }
            }
            if lyrics.is_synced() {
                for donor in &donors {
                    if donor.source != lyrics.source {
                        if donor.has_translation {
                            merge_translations_from_donor(&mut lyrics.synced, &donor.synced);
                        }
                        fill_word_times(&mut lyrics, donor);
                    }
                }
                propagate_repeated_line_translations(&mut lyrics.synced);
            }
            log::info!("[LYR] 选用={} 同步行={} 逐字={}", lyrics.source, lyrics.synced.len(), lyrics.has_word_timing);
            normalize_lyrics_to_simplified(&mut lyrics);
            lyrics.recompute_flags();
            if let Some(store) = &self.store {
                store.put_lyrics(query, Some(&lyrics));
            }
            return Ok(Some(lyrics));
        }

        if let Some(err) = last_err {
            return Err(err);
        }

        if let Some(store) = &self.store {
            store.put_lyrics(query, None);
        }
        Ok(None)
    }
}

// 只借用文字、句首和前后顺序相符的时间，不用其他版本替换原词。
pub(crate) fn fill_word_times(target: &mut Lyrics, donor: &Lyrics) -> usize {
    if !donor.has_word_timing || target.synced.len() < 3
        || target.duration_secs.zip(donor.duration_secs).is_some_and(|(a,b)| (a-b).abs() > 1.)
    {
        return 0;
    }
    let mut matches = Vec::new();
    let mut index = 0;
    for (i, line) in target.synced.iter().enumerate() {
        if line.text.trim().is_empty() { continue; }
        while index < donor.synced.len() && donor.synced[index].time < line.time - 0.24 {
            index += 1;
        }
        let Some(other) = donor.synced.get(index) else { break };
        if (other.time - line.time).abs() <= 0.24 && other.text.trim() == line.text.trim() {
            matches.push((i, index));
            index += 1;
        }
    }
    if matches.len() < 3 || matches.len() * 2 < target.synced.len() { return 0; }
    let mut count = 0;
    for (i, j) in matches {
        let src = &donor.synced[j];
        let next = target.synced.get(i + 1).map_or(f64::INFINITY, |l| l.time);
        let line = &mut target.synced[i];
        let delta = line.time - src.time;
        let end = line.end_time.unwrap_or(next).min(next);
        if !line.words.is_empty() || src.words.len() < 2
            || src.words.iter().any(|w| !w.start.is_finite() || !w.end.is_finite()
                || w.end <= w.start || w.start < src.time || w.end + delta > end + 0.05)
            || src.words.windows(2).any(|pair| pair[1].start < pair[0].start)
            || src.words.iter().map(|w| w.text.as_str()).collect::<String>().trim() != line.text.trim()
        {
            continue;
        }
        line.words.clone_from(&src.words);
        for word in &mut line.words {
            word.start += delta;
            word.end += delta;
        }
        count += 1;
    }
    if count > 0 { target.recompute_flags(); }
    count
}

fn contains_cjk(text: &str) -> bool {
    text.chars()
        .any(|c| ('\u{4E00}'..='\u{9FFF}').contains(&c) || ('\u{3040}'..='\u{30FF}').contains(&c))
}

fn score_lyrics(query: &TrackQuery, lyrics: &Lyrics) -> f64 {
    let mut score = 0.0;
    if lyrics.is_synced() {
        score += 100.0;
    } else if lyrics.plain.is_some() {
        score += 20.0;
    }
    if lyrics.has_word_timing {
        let timed = lyrics.synced.iter().filter(|l| l.words.len() >= 2).count();
        score += 25.0 * timed as f64 / lyrics.synced.len().max(1) as f64;
    }
    if lyrics.has_translation {
        score += 18.0;
    }
    if let (Some(a), Some(b)) = (query.duration_secs, lyrics.duration_secs) {
        let diff = (a - b).abs();
        if diff <= 3.0 {
            score += 30.0 - diff * 5.0;
        } else {
            score -= 60.0;
        }
    }
    let cjk = contains_cjk(&query.title) || contains_cjk(&query.artist);
    if cjk && (lyrics.source == "netease" || lyrics.source == "kugou") {
        score += 14.0;
    } else if !cjk && lyrics.source == "lrclib" {
        score += 10.0;
    }
    score
}

fn pick_best_lyrics(query: &TrackQuery, candidates: Vec<Lyrics>) -> Option<Lyrics> {
    candidates
        .into_iter()
        .max_by(|a, b| score_lyrics(query, a).total_cmp(&score_lyrics(query, b)))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::lrc::parse_lrc;
    use async_trait::async_trait;

    #[test]
    fn fills_only_matching_recording_and_preserves_existing_words() {
        let mut original = Lyrics {
            synced: parse_lrc("[00:01.10]清晨\n[00:04.00]海边\n[00:07.00]回家\n[00:10.00]远方"),
            ..Default::default()
        };
        let mut donor = Lyrics {
            synced: crate::parse_yrc("[1000,2000](1000,800,0)清(1800,1200,0)晨\n[4000,2000](4000,800,0)海(4800,1200,0)边\n[7000,2000](7000,800,0)回(7800,1200,0)家\n[10000,2000](10000,800,0)大(10800,1200,0)海"),
            ..Default::default()
        };
        donor.recompute_flags();
        let mut live = original.clone();
        live.synced[0].time = 0.;
        assert_eq!(fill_word_times(&mut live, &donor), 0);
        assert_eq!(fill_word_times(&mut original, &donor), 3);
        assert_eq!(original.synced[0].words[0].start, 1.1);
        assert!(original.synced[3].words.is_empty());
        assert!(original.has_word_timing);
        assert_eq!(fill_word_times(&mut original, &donor), 0);
    }

    struct StubProvider {
        id: &'static str,
        result: Result<Option<Lyrics>, LyricsError>,
    }

    #[async_trait]
    impl LyricsProvider for StubProvider {
        fn id(&self) -> &'static str {
            self.id
        }
        async fn fetch(&self, query: &TrackQuery) -> Result<Option<Lyrics>, LyricsError> {
            let _ = query;
            self.result.clone()
        }
    }

    #[tokio::test]
    async fn falls_back_gracefully_and_prefers_bilingual_chinese_synced() {
        let mut ne_lyrics = Lyrics {
            synced: parse_lrc("[00:10.00]Hello\n[00:10.00]你好"),
            duration_secs: Some(210.0),
            source: "netease".into(),
            ..Default::default()
        };
        ne_lyrics.recompute_flags();

        let service = MultiSourceLyricsService::with_providers(
            Arc::new(StubProvider {
                id: "lrclib",
                result: Err(LyricsError::Network("timeout".into())),
            }),
            Arc::new(StubProvider {
                id: "netease",
                result: Ok(Some(ne_lyrics)),
            }),
            Some(Arc::new(LocalStore::open_in_memory().unwrap())),
            true,
        );

        let q = TrackQuery {
            title: "Hello".into(),
            artist: "Adele".into(),
            album: None,
            duration_secs: Some(210.5),
        };
        let hit = service.get(&q).await.unwrap().unwrap();
        assert_eq!(hit.source, "netease");
        assert!(hit.has_translation);
    }

    struct StubTranslator;

    #[async_trait]
    impl LyricsTranslator for StubTranslator {
        async fn translate_batch(&self, lines: &[String]) -> Result<Vec<String>, String> {
            Ok(lines
                .iter()
                .map(|l| format!("完整翻譯:{l}"))
                .collect())
        }
    }

    #[tokio::test]
    async fn simplifies_traditional_and_auto_translates_missing_foreign_lines() {
        let mut lrc_only = Lyrics {
            synced: parse_lrc("[00:10.00]Go on, breathe in\n[00:15.00]Never give up"),
            duration_secs: Some(200.0),
            source: "lrclib".into(),
            ..Default::default()
        };
        lrc_only.recompute_flags();

        let mut ne_partial = Lyrics {
            synced: parse_lrc(
                "[00:10.40]Go on, breathe in\n[00:10.40]繼續深呼吸\n[00:15.00]Never give up",
            ),
            duration_secs: Some(200.0),
            source: "netease".into(),
            ..Default::default()
        };
        ne_partial.recompute_flags();

        let service = MultiSourceLyricsService::with_providers_and_translator(
            Arc::new(StubProvider {
                id: "lrclib",
                result: Ok(Some(lrc_only)),
            }),
            Arc::new(StubProvider {
                id: "netease",
                result: Ok(Some(ne_partial)),
            }),
            Arc::new(StubTranslator),
            Some(Arc::new(LocalStore::open_in_memory().unwrap())),
            true,
            true,
        );

        let q = TrackQuery {
            title: "Breathe".into(),
            artist: "Mackenzie Ziegler".into(),
            album: None,
            duration_secs: Some(200.0),
        };
        let hit = service.get(&q).await.unwrap().unwrap();
        // 首屏立即返回已完成跨源借用与繁转简的原文，不阻塞在在线翻译
        assert!(hit.has_translation);
        assert_eq!(hit.synced[0].translation.as_deref(), Some("继续深呼吸"));
        assert!(hit.synced[1].translation.is_none());

        // 后台异步补译并回写 SQLite 缓存
        let translated = service.ensure_translations(&q, &hit).await.unwrap();
        assert_eq!(translated.synced[0].translation.as_deref(), Some("继续深呼吸"));
        assert!(translated.synced[1]
            .translation
            .as_deref()
            .is_some_and(|t| t.contains("完整翻译")));

        // 再次命中缓存即可直接获得完整简体译文
        let cached = service.get(&q).await.unwrap().unwrap();
        assert!(cached.synced[1]
            .translation
            .as_deref()
            .is_some_and(|t| t.contains("完整翻译")));
    }

    #[tokio::test]
    async fn exact_id_beats_cached_miss_but_respects_source_setting() {
        let q = TrackQuery {
            title: "时过境迁".into(),
            artist: "苏艺馨Chency".into(),
            album: None,
            duration_secs: None,
        };
        let store = Arc::new(LocalStore::open_in_memory().unwrap());
        store.put_lyrics(&q, None);
        let stub = Arc::new(StubProvider {
            id: "none",
            result: Ok(None),
        });
        let svc =
            MultiSourceLyricsService::with_providers(stub.clone(), stub, Some(store.clone()), true);
        for id in [2078101758, 3447077863] {
            let lyrics = Lyrics {
                synced: parse_lrc(&format!("[00:01.00]{id}")),
                source: "netease".into(),
                ..Default::default()
            };
            store.put_recording(&q, Some(id), Some(&lyrics));
        }
        for id in [3447077863, 2078101758] {
            let l = svc.lookup_recording(&q, Some(id)).await.1.unwrap().unwrap();
            assert_eq!(l.synced[0].text, id.to_string());
        }
        svc.set_chinese_source_enabled(false);
        assert!(svc
            .lookup_recording(&q, Some(2078101758))
            .await
            .1
            .unwrap()
            .is_none());
        assert!(svc.get(&q).await.unwrap().is_none());
    }
    #[tokio::test]
    #[ignore = "显式联网检查网易云歌曲编号对应的同步歌词"]
    async fn exact_lyrics_live() {
        let svc = MultiSourceLyricsService::new(None, true);
        for (id, duration) in [
            (3412835914, 237.599),
            (2078101758, 269.117),
            (3447077863, 236.818),
            (431610389, 249.236),
        ] {
            let q = TrackQuery {
                title: String::new(),
                artist: String::new(),
                album: None,
                duration_secs: Some(duration),
            };
            let l = svc.lookup_recording(&q, Some(id)).await.1.unwrap().unwrap();
            println!(
                "LYRIC {id} {} {} {}",
                l.source,
                l.synced.len(),
                l.has_word_timing
            );
            assert_eq!(l.source, "netease");
            assert!(l.is_synced());
        }
    }

    #[tokio::test]
    async fn translated_fallback_keeps_its_own_cache_key() {
        let q = TrackQuery {
            title: "Song".into(),
            artist: "Artist".into(),
            album: None,
            duration_secs: None,
        };
        let store = Arc::new(LocalStore::open_in_memory().unwrap());
        let source = Arc::new(StubProvider {
            id: "lrclib",
            result: Ok(Some(Lyrics {
                synced: parse_lrc("[00:01.00]Take one step"),
                source: "lrclib".into(),
                ..Default::default()
            })),
        });
        let ne = Arc::new(StubProvider {
            id: "netease",
            result: Ok(None),
        });
        let svc = MultiSourceLyricsService::with_providers_and_translator(
            source,
            ne,
            Arc::new(StubTranslator),
            Some(store.clone()),
            true,
            true,
        );
        let (actual, lyrics) = svc.lookup_recording(&q, Some(123)).await;
        assert!(actual.is_none());
        svc.translate_recording(&q, &lyrics.unwrap().unwrap(), actual)
            .await
            .unwrap();
        assert!(matches!(
            store.get_recording(&q, Some(123)),
            CacheLookup::Unknown
        ));
        assert!(matches!(store.get_lyrics(&q),CacheLookup::Hit(l) if l.has_translation));
    }
}
