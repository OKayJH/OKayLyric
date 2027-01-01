//! 五态有限状态机同步引擎：`Idle -> Listening -> Recognizing -> Synced <-> Resyncing`。

use std::collections::VecDeque;
use std::sync::Arc;
use std::time::{Duration, Instant};

use audio_capture::{AudioClip, AudioSource, MediaSessionInfo};
use lyrics_provider::{LocalStore, Lyrics, LyricsError, MultiSourceLyricsService, NewHistoryEntry, TrackQuery};
use recognizer::{Dispatcher, Route, normalize_basic, RecognitionResult, RecognizerChain, RecognizerError, Track};
use serde::{Deserialize, Serialize};
use tokio::sync::{mpsc, watch};

use crate::clock::{Correction, SyncClock};
use crate::vad::VadDetector;

/// 音频采集与识别模式。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum CaptureMode {
    /// 智能模式（默认）：播放器支持 SMTC 时零延迟直连，无媒体标签时无缝走 WASAPI 内录声纹识别。
    #[default]
    Auto,
    /// 纯系统内录声纹模式（WASAPI Loopback）。
    SystemLoopback,
    /// 麦克风环境监听模式。
    Microphone,
}

/// 严格五态有限状态机枚举。
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum EngineState {
    /// 待机：静音无音频或用户手动暂停持续监听。
    Idle,
    /// 监听中：检测到活跃音频，正在积累有效声纹音频窗口。
    Listening,
    /// 识别中：已发起声纹识别请求等待响应。
    Recognizing,
    /// 已同步：本地高精度时钟稳定驱动歌词滚动。
    Synced,
    /// 静默纠偏中：后台按周期或突变策略校准时间轴与换歌确认，不打断前台滚动。
    Resyncing,
}

/// 引擎运行参数配置（测试中可缩短时间参数实现毫秒级确定性验证）。
#[derive(Clone, Debug)]
pub struct EngineConfig {
    /// 首次识曲所需的连续活跃音频时长（秒，用于系统内录无损通道）。
    pub first_clip_secs: f64,
    /// 麦克风首次识曲所需的连续活跃音频时长（秒，保证环境声纹充足稳定）。
    pub mic_first_clip_secs: f64,
    /// 单次识曲发送的最大音频时长（秒）。
    pub max_clip_secs: f64,
    /// 首轮未命中后的重试延迟序列（秒）。
    pub retry_delays_secs: Vec<f64>,
    /// 连续重试均未命中后的冷却时长（秒）。
    pub not_found_cooldown_secs: f64,
    /// 同步状态下后台静默纠偏间隔（秒）。
    pub resync_interval_secs: f64,
    /// SMTC 持续维护时间轴时的低频声纹核验间隔（秒）。
    pub smtc_resync_interval_secs: f64,
    /// 系统内录静默纠偏发送的音频时长（秒）。
    pub resync_clip_secs: f64,
    /// 麦克风静默纠偏发送的音频时长（秒）。
    pub mic_resync_clip_secs: f64,
    /// 系统内录静音间隙或能量突变后的快速确认切片时长（秒）。
    pub quick_confirm_clip_secs: f64,
    /// 麦克风静音间隙或音量骤降后的快速确认切片时长（秒）。
    pub mic_quick_confirm_clip_secs: f64,
    /// 触发快速确认的静音间隙阈值（秒）。
    pub gap_trigger_secs: f64,
    /// 两次识别之间的最小间隔（秒）。
    pub min_check_spacing_secs: f64,
    /// 短切片首识后触发自动二次核验的时长阈值（秒）；切片短于该值会在数秒后以长切片静默核验。
    pub verify_short_clip_below_secs: f64,
    /// 短切片首识后等待多久触发静默复核（秒）。
    pub initial_verify_delay_secs: f64,
    /// 短切片首识静默复核使用的音频时长（秒）。
    pub initial_verify_clip_secs: f64,
    /// 麦克风音量骤降后等待多久发起停播探测（秒）。
    pub quiet_probe_wait_secs: f64,
    /// 同曲大幅跳变二次确认门限（秒）：正常播放中单次偏差超过此值需复核一次，避免重复副歌误跳段。
    pub seek_confirm_threshold_secs: f64,
    /// 同曲大幅跳变二次复核使用的长切片时长（秒），跨过重复副歌边界确认真实位置。
    pub seek_verify_clip_secs: f64,
    /// 识别出第二首歌之前保持当前歌词与进度（声音变弱或间歇静音时不暂停、不清空）。
    pub hold_lyrics_until_next_track: bool,
    /// 歌词冻结保持期间（播完或停止播放），轮询检测下一首歌的间隔（秒）。
    pub ended_poll_interval_secs: f64,
    /// 冻结保持期间连续多次未命中后放缓轮询的间隔上限（秒），减少无效识曲请求。
    pub max_hold_poll_interval_secs: f64,
    /// 静音或音量骤降间隙之后快速确认换歌时与上次识曲的最小间隔（秒）。
    pub hint_check_spacing_secs: f64,
    /// 麦克风模式下触发快速换歌确认的音量骤降间隙阈值（秒）。
    pub mic_gap_trigger_secs: f64,
    /// 内录模式 RMS 活跃门限。
    pub silence_rms: f32,
    /// 麦克风模式 RMS 活跃门限。
    pub mic_silence_rms: f32,
    /// 频谱活跃度门限。
    pub spectral_activity_threshold: f32,
    /// 内录连续静音多久冻结时钟（秒）；保持模式下只冻结进度、保留歌词。
    pub pause_after_secs: f64,
    /// 麦克风彻底无声（含短暂切后台/音频路由重建）多久冻结时钟（秒）。
    pub mic_hard_silence_secs: f64,
    /// 麦克风连续静音多久冻结时钟（秒，仅关闭「换歌前保持歌词」时生效；保持模式改用识曲结果判断是否停播）。
    pub mic_pause_after_secs: f64,
    /// 滚动 60 秒窗口内允许的最大声纹识曲请求预算（0 表示不限；生产默认 14 留出余量防 Shazam 20 次/分限流）。
    pub rate_budget_per_min: usize,
    /// 歌曲暂停/静音多久清空当前曲目回到待机（秒，仅关闭「换歌前保持歌词」时生效）。
    pub forget_after_secs: f64,
    /// 触发限流后的退避等待时长（秒）。
    pub rate_limit_backoff_secs: f64,
    /// 状态机内部驱动周期（默认 33ms）。
    pub tick_interval: Duration,
    /// 阅读视觉提前量（秒，默认 0.15s）。
    pub lead_secs: f64,
    /// 有线输出声画延迟补偿（秒，默认 0.03s）。
    pub output_latency_secs: f64,
    /// 蓝牙输出声画延迟补偿（秒，默认 0.20s）。
    pub bluetooth_latency_secs: f64,
}

impl Default for EngineConfig {
    fn default() -> Self {
        Self {
            first_clip_secs: 2.5,
            mic_first_clip_secs: 2.65,
            max_clip_secs: 10.0,
            retry_delays_secs: vec![0.8, 1.5, 2.5],
            not_found_cooldown_secs: 12.0,
            resync_interval_secs: 20.0,
            smtc_resync_interval_secs: 60.0,
            resync_clip_secs: 4.5,
            mic_resync_clip_secs: 4.5,
            quick_confirm_clip_secs: 2.5,
            mic_quick_confirm_clip_secs: 2.65,
            gap_trigger_secs: 0.30,
            min_check_spacing_secs: 3.0,
            verify_short_clip_below_secs: 3.4,
            initial_verify_delay_secs: 4.5,
            initial_verify_clip_secs: 5.5,
            quiet_probe_wait_secs: 2.7,
            seek_confirm_threshold_secs: 4.0,
            seek_verify_clip_secs: 6.0,
            hold_lyrics_until_next_track: true,
            ended_poll_interval_secs: 2.5,
            max_hold_poll_interval_secs: 12.0,
            hint_check_spacing_secs: 1.2,
            mic_gap_trigger_secs: 0.45,
            silence_rms: 0.0008,
            mic_silence_rms: 0.00075,
            spectral_activity_threshold: 0.010,
            pause_after_secs: 0.9,
            mic_hard_silence_secs: 1.6,
            mic_pause_after_secs: 5.0,
            rate_budget_per_min: 14,
            forget_after_secs: 30.0,
            rate_limit_backoff_secs: 25.0,
            tick_interval: Duration::from_millis(33),
            lead_secs: 0.15,
            output_latency_secs: 0.03,
            bluetooth_latency_secs: 0.20,
        }
    }
}

/// 推向 UI 层的不可变实时状态快照。
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct EngineSnapshot {
    pub state: EngineState,
    pub mode: CaptureMode,
    pub monitoring_paused: bool,
    pub playback_paused: bool,
    pub track: Option<Track>,
    pub lyrics: Option<Arc<Lyrics>>,
    pub lyrics_loading: bool,
    /// 当前有效歌词展示位置（秒，已综合 RTT、输出延迟、提前量与设备手动偏移）。
    pub position_secs: Option<f64>,
    /// 播放推进速率（暂停或未同步时为 0.0）。
    pub rate: f64,
    pub level: f32,
    pub manual_offset_ms: i64,
    pub output_latency_ms: i64,
    pub active_device_id: String,
    pub active_device_name: String,
    pub is_bluetooth: bool,
    pub last_rtt_ms: Option<u64>,
    pub not_found_hint: bool,
    pub notice: Option<String>,
    pub content_rev: u64,
}

/// 发送给引擎的控制指令。
pub enum EngineCommand {
    /// 手动暂停或恢复持续监听。
    SetMonitoringPaused(bool),
    /// 立即清空当前曲目并重新识曲。
    RetryNow,
    /// 调整当前音频设备的手动偏移（毫秒，正数表示歌词提前，支持 ±100 / ±500）。
    AdjustOffsetMs(i64),
    /// 重置当前音频设备的手动偏移为 0。
    ResetOffset,
    /// 切换采集模式与底层音频源；`preserve_track` 为真时仅更换底层采集句柄而不清空当前曲目。
    SetCapture {
        mode: CaptureMode,
        source: Arc<dyn AudioSource>,
        preserve_track: bool,
    },
    /// 外部上报 Windows SMTC 媒体会话更新。
    MediaSession(Option<MediaSessionInfo>),
    /// 开关中文歌词源。
    SetChineseLyricsEnabled(bool),
    SetNeteaseRecognition(bool),
    /// 开关外语歌词缺失译文自动补全；开启后若当前曲目缺失译文将立即后台补齐。
    SetAutoTranslateEnabled(bool),
    /// 开关「换歌前保持当前歌词与进度」。
    SetHoldLyricsUntilNextTrack(bool),
    /// 安全关闭引擎。
    Shutdown,
}

const MIN_SMTC_DURATION_SECS: f64 = 30.0;
const NOTICE_OFFLINE: &str = "识曲服务暂时不可达，正在等待网络恢复…";
const NOTICE_RATE_LIMITED: &str = "识曲请求过于频繁，稍后自动继续…";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum RecPurpose {
    Initial,
    Resync,
}

struct RecOutcome {
    lyrics_candidate: Option<Track>,
    generation: u64,
    disputed: bool,
    purpose: RecPurpose,
    /// 麦克风音量骤降期间发起的停播探测。
    quiet_probe: bool,
    for_track: Option<String>,
    clip_end: Instant,
    clip_secs: f64,
    result: Result<Option<RecognitionResult>, RecognizerError>,
}

struct PendingSwitch {
    alias: bool,
    disputed: bool,
    track: Track,
    first_offset: f64,
    anchor_t: f64,
    rate: f64,
}

#[derive(Clone, Copy, Debug)]
struct PendingSeek {
    target_offset: f64,
    anchor_t: f64,
    quick_forward: bool,
    precise: bool,
}

impl PendingSeek {
    fn spacing(self, normal: f64) -> f64 {
        if self.quick_forward && self.precise { normal.min(0.5) }
        else if self.quick_forward { normal.min(0.8) } else { normal }
    }
}

type LyricsReply = (String, Option<u64>, Result<Option<Lyrics>, LyricsError>);

struct ActiveTrack {
    lyrics_song_id: Option<u64>,
    lyrics_query_duration: Option<f64>,
    track: Track,
    clock: SyncClock,
    lyrics: Option<Arc<Lyrics>>,
    lyrics_loading: bool,
    lyrics_id: String,
    recording_id: Option<String>,
    /// 音乐视频片头等导致的播放器时间轴与原曲时间轴差值。
    smtc_offset: f64,
    resync_misses: u32,
    untimed: bool,
    /// 短切片快速首识尚未经过长切片二次交叉核验。
    needs_initial_verify: bool,
    adopted_at: Instant,
    /// 保持模式下曲目已播完或已停止播放：歌词与进度冻结，等待识曲结果决定续播或切歌。
    frozen_hold: bool,
    /// 当前冻结是否因曲目自然播完至尾句触发；播完后若再命中同曲前段，须经两次复核才解除冻结，防止尾奏或重句误跳回开头。
    ended_at_tail: bool,
    /// 进入冻结保持的停播起始时刻，限制轮询切片不得倒溯至停播前的旧歌音频造成误续播。
    frozen_since: Option<Instant>,
    /// 同曲大幅跳变待二次复核（防止重复副歌 1:00 误跳到 2:00）。
    pending_seek: Option<PendingSeek>,
    pending_drift: Option<(f64, f64, u8)>,
    last_gap: Option<Instant>,
    alternate_since: Option<Instant>,
    timbre: crate::vad::TimbreChange,
    levels: [(f32, f32); 21],
    level_at: Option<Instant>,
    dip_check: Option<Instant>,
    last_timbre_check: Option<(Instant, bool)>,
    transition_at: Option<Instant>,
    /// 首次核查延长取样时，原定下一次检查仍按短片段的时间安排。
    next_regular: Option<Instant>,
    // 记录短暂停音和弱转折，识曲片段覆盖转折时可提前下次核查。
    brief_gap: bool,
    possible_cut: Option<Instant>,
    advanced_at: Option<Instant>,
    weak_frames: u32,
    // 保留最近可靠的时间锚，避免长时间无匹配后连续采用同一错误乐段。
    reliable_t: f64,
    disputed_jump: Option<(f64, f64)>,
    confirmed_at: Option<Instant>,
    /// 本曲是否已触发过后台外语译文补全，防止部分译文场景反复派发请求。
    translation_requested: bool,
}

// 同一片段已由两个来源独立命中同一位置。只借用歌词编号，不替换录音、速度或备选位置。
fn corroborated_lyrics_id(track: &Track, other: &Track) -> Option<u64> {
    let title = |t: &str| lyrics_provider::normalize_text(&lyrics_provider::to_simplified_chinese(t));
    let name = title(&track.title);
    if track.provider != "shazam" || different_recording_id(track, other) || name.is_empty() || name != title(&other.title)
        || lyrics_provider::extract_version_tags(&track.title) != lyrics_provider::extract_version_tags(&other.title)
        || track.duration_secs.zip(other.duration_secs).is_some_and(|(a,b)| (a-b).abs() > 1.)
        || !(same_artist(&track.artist, &other.artist)
            || recognizer::shazam::matches_localized_recording(track, &other.artist, &other.title))
    {
        return None;
    }
    other.netease_id()
}

fn needs_edition_check(track: &Track) -> bool {
    track.netease_id().is_some()
        && (track.title.contains(['(', '（', '[', '【', '-']) || track.title.contains("现场"))
        && lyrics_provider::extract_version_tags(&track.title).iter()
            .any(|tag| matches!(*tag, "live" | "现场" | "remix"))
}

fn different_recording_id(a: &Track, b: &Track) -> bool {
    let language = |t: &Track| lyrics_provider::normalize::language(&t.title,t.album.as_deref());
    if language(a).zip(language(b)).is_some_and(|(x,y)| x != y) { return true; }
    if let Some((x,y)) = a.isrc.as_deref().zip(b.isrc.as_deref()).filter(|(x,y)| !x.is_empty() && !y.is_empty()) {
        return !x.eq_ignore_ascii_case(y);
    }
    a.provider == b.provider && a.provider_track_id.as_ref().zip(b.provider_track_id.as_ref())
        .is_some_and(|(x,y)| !x.is_empty() && !y.is_empty() && x != y)
}

fn matching_recording(a: &Track, b: &Track) -> bool {
    !different_recording_id(a,b) && a.same_song(b) && (a.title == b.title
        || lyrics_provider::extract_version_tags(&a.title) == lyrics_provider::extract_version_tags(&b.title))
}

fn same_artist(a: &str, b: &str) -> bool {
    let name = |s: &str| match normalize_basic(s).replace(' ', "").as_str() {
        "gem邓紫棋" | "邓紫棋" | "gem" => "邓紫棋".to_string(),
        other => other.to_owned(),
    };
    !a.trim().is_empty() && (a.eq_ignore_ascii_case(b) || name(a) == name(b))
}

impl ActiveTrack {
    // 使用已有的电平和频谱读数比较连续的两段声音，只提前检查，曲目仍由声纹确认。
    fn changed_sound(&mut self, now: Instant, rms: f32, activity: f32) -> bool {
        if let Some(last) = self.level_at {
            let dt = now.saturating_duration_since(last).as_millis();
            if dt < 240 { return false; }
            if dt > 500 { self.levels.fill((0., 0.)); }
        }
        self.level_at = Some(now);
        self.levels.rotate_left(1);
        self.levels[20] = (rms, activity);
        if self.levels[0].0 <= 0. { return false; }
        let avg = |s: &[(f32,f32)]| {
            let n = s.len() as f32;
            let (r,a) = s.iter().fold((0.,0.), |(r,a), v| (r+v.0,a+v.1));
            (r/n, a/n)
        };
        let (r,a) = avg(&self.levels[..6]);
        let (x,b) = avg(&self.levels[7..12]);
        let (y,c) = avg(&self.levels[12..17]);
        let (z,d) = avg(&self.levels[17..]);
        let drop = x.max(y) * 2. < r && z * 1.5 < r && b.max(c) + 0.06 < a;
        let rise = self.next_regular.is_some() && x.min(y).min(z) > r * 1.5
            && (b.min(c).min(d) > a + 0.07 || (b.max(c) + 0.07 < a
                && z*d > r*a && d < a && x.max(y).max(z) < 1.15 * x.min(y).min(z)));
        drop || rise
    }

    // 首次长片段即将就绪时保留原定检查，避免一次音量起伏重置进度。
    fn advance_check(&self, elapsed: f64, requested: bool, in_flight: bool,
        netease: bool, cfg: &EngineConfig) -> bool {
        let ready = elapsed + cfg.mic_quick_confirm_clip_secs;
        if self.timbre.simultaneous_rise() {
            // 网易云在前后声音混合时也可能提前命中新位置，保留这次检查。
            netease || requested || in_flight
                || (elapsed >= cfg.hint_check_spacing_secs
                && (!self.needs_initial_verify || ready < cfg.initial_verify_delay_secs))
        } else {
            !requested && (self.needs_initial_verify || self.timbre.strong_cut
                || ready < cfg.resync_interval_secs.min(5.5))
        }
    }

    fn consistent_seek(&self, at: f64, measured: f64, mic: bool, spacing: f64) -> bool {
        self.pending_seek.is_some_and(|ps| {
            let dt = at - ps.anchor_t;
            let expected = ps.target_offset + self.clock.base_rate() * dt;
            let (min_step, tolerance) = if mic && ps.quick_forward {
                ((ps.spacing(spacing) - 0.04).max(0.05), if ps.precise && dt < 0.56 { 0.10 }
                    else if ps.precise && dt < 0.76 { 0.16 } else { 0.35 })
            } else if mic {
                ((spacing - 0.12).max(0.05), 0.65)
            } else {
                (0.05, 3.0)
            };
            (min_step..=12.0).contains(&dt) && (measured - expected).abs() <= tolerance
        })
    }

    // 单路识曲可能在同一伴奏上交替给出相差数秒的两个位置。
    // 同一批重叠音频只算一次，恢复正常、换方向或超过时限时重新计算。
    fn defer_drift(&mut self, delta: f64, at: f64, netease: bool, independent_secs: f64) -> bool {
        let uncertain = netease && delta.abs() > 1.;
        let votes = self.pending_drift.filter(|(prior, t, _)|
            (0.05..=12.).contains(&(at - t)) && (prior - delta).abs() < 0.25);
        let required = if uncertain { 3 } else { 2 };
        if uncertain && votes.is_some_and(|(_, t, _)| at - t < independent_secs) {
            return true;
        }
        let count = votes.map_or(1, |(_, _, n)| n + 1);
        self.pending_drift = (count < required).then_some((delta, at, count));
        count < required
    }

    fn edition_conflict(&self, other: &Track) -> bool {
        let ours = &self.track;
        let title = |s: &str| lyrics_provider::normalize_text(&lyrics_provider::to_simplified_chinese(s));
        title(&ours.title) == title(&other.title)
            && (!same_artist(&ours.artist, &other.artist)
                || !matching_recording(ours, other))
    }

    fn needs_distinct_audio(&mut self, at: f64, delta: f64, span: f64) -> bool {
        // 普通前跳仍走快速检查。长时间失去定位后的回跳及随后的反向跳变，
        // 需跨过两段新音频，防止重叠采样重复命中同一伴奏。
        if let Some((start, previous)) = self.disputed_jump {
            if at - start <= 4. * span {
                if (delta - previous).abs() > 1. {
                    self.disputed_jump = Some((at, delta));
                    return true;
                }
                return at - start < 2. * span;
            }
            self.disputed_jump = None;
        }
        if delta < 0. && at - self.reliable_t > 2. * span {
            self.disputed_jump = Some((at, delta));
            return true;
        }
        false
    }

    fn repeated_line(&self, predicted: f64, observed: f64) -> bool {
        let Some(lyrics) = self.lyrics.as_ref() else { return false };
        let (Some(i), Some(j)) = (lyrics.line_at(predicted), lyrics.line_at(observed)) else {
            return false;
        };
        if i == j { return false; }
        // 刚跨过换行点时两个时间轴可能还差一拍，检查前一句的尾音。
        let compact = |text: &str| text.chars().filter(|c| c.is_alphanumeric())
            .flat_map(char::to_lowercase).collect::<String>();
        for x in i.saturating_sub(1)..=i {
            if x != i && predicted - lyrics.synced[i].time > 0.6 { continue; }
            for y in j.saturating_sub(1)..=j {
                if x == y || (y != j && observed - lyrics.synced[j].time > 0.6) { continue; }
                let a = &lyrics.synced[x];
                let b = &lyrics.synced[y];
                if (predicted - a.time - observed + b.time).abs() >= 1.0 { continue; }
                let key = compact(&a.text);
                if !key.is_empty() && key == compact(&b.text) { return true; }
            }
        }
        // 两段副歌可能只改了中间一句。前后两句均相同且间隔吻合时保留原进度。
        let nearby = |x: usize, y: usize| {
            let (Some(a),Some(b)) = (lyrics.synced.get(x),lyrics.synced.get(y)) else { return false; };
            let key = compact(&a.text);
            (predicted - a.time - observed + b.time).abs() < 0.65 && key.chars().count() >= 3
                && key == compact(&b.text)
        };
        i > 0 && j > 0 && nearby(i-1,j-1) && nearby(i+1,j+1)
    }

    // 歌手别名和英文缩写仅用于复核已播放的录音，不参与首次选曲。
    fn continuing_edition(&self, result: &RecognitionResult, at: f64) -> bool {
        let a = &self.track;
        let b = &result.track;
        if self.frozen_hold || different_recording_id(a,b) || (a.netease_id().is_none() && b.netease_id().is_none())
            || (self.clock.position(at) - result.offset_secs).abs() > 0.4
            || (self.clock.base_rate() - result.rate).abs() > 0.015
            || a.duration_secs.zip(b.duration_secs).is_some_and(|(x,y)| (x-y).abs() > 2.)
            || lyrics_provider::extract_version_tags(&a.title) != lyrics_provider::extract_version_tags(&b.title)
        {
            return false;
        }
        let title = |s: &str| s.split_whitespace().map(|w| {
            if w.eq_ignore_ascii_case("u") { "you".into() } else { w.to_lowercase() }
        }).collect::<Vec<String>>().join(" ");
        same_artist(&a.artist, &b.artist)
            && title(&a.title) == title(&b.title)
    }

    // 仅处理同歌手的跨文字标题，时间、版本和录音长度都要相容。
    fn localized_title(&self, result: &RecognitionResult, at: f64, end: Instant) -> bool {
        let a = &self.track;
        let b = &result.track;
        if !matches!((a.provider.as_str(), b.provider.as_str()), ("netease","shazam") | ("shazam","netease"))
            || self.ended_at_tail || different_recording_id(a,b)
            || a.artist.trim().is_empty()
            || !a.artist.trim().eq_ignore_ascii_case(b.artist.trim())
            || a.duration_secs.zip(b.duration_secs).is_some_and(|(x,y)| (x-y).abs() > 2.)
            || (self.clock.base_rate()-result.rate).abs() > 0.015
        {
            return false;
        }
        let elapsed = self.frozen_since.map_or(0., |start| {
            end.saturating_duration_since(start).as_secs_f64().min(10.)
        });
        let predicted = self.clock.position(at) + elapsed * self.clock.base_rate();
        if predicted < 10. || (predicted-result.offset_secs).abs() > 0.40 {
            return false;
        }
        let versions = lyrics_provider::extract_version_tags(&a.title);
        versions == lyrics_provider::extract_version_tags(&b.title)
            && (lyrics_provider::has_cjk(&a.title) != lyrics_provider::has_cjk(&b.title)
                || lyrics_provider::to_simplified_chinese(&a.title)
                    == lyrics_provider::to_simplified_chinese(&b.title))
    }
}

pub fn smtc_matches_track(info: &MediaSessionInfo, track: &Track) -> bool {
    let combined = normalize_basic(&format!("{} {}", info.artist, info.title));
    let target = normalize_basic(&track.title);
    let info_title = normalize_basic(&info.title);
    !target.is_empty() && (combined.contains(&target)
        || (!info_title.is_empty() && target.contains(&info_title))
        || recognizer::shazam::matches_localized_recording(track, &info.artist, &info.title))
}

pub struct SyncEngine {
    cfg: EngineConfig,
    mode: CaptureMode,
    source: Arc<dyn AudioSource>,
    recognizers: Arc<Dispatcher>,
    netease_enabled: bool,
    generation: u64,
    last_clip_tail: Option<[f32; 16]>,
    recognition_task: Option<tokio::task::AbortHandle>,
    extra_requests: VecDeque<Instant>,
    lyrics: Arc<MultiSourceLyricsService>,
    store: Option<Arc<LocalStore>>,

    t0: Instant,
    state: EngineState,
    monitoring_paused: bool,
    playback_paused: bool,
    current: Option<ActiveTrack>,
    vad: VadDetector,

    sound_since: Option<Instant>,
    silent_since: Option<Instant>,
    /// 仅统计连续彻底无声（`!reading.is_active`）的起始时刻，与相对骤降 `dip` 隔离。
    hard_silent_since: Option<Instant>,
    /// 连续满足 `reading.is_active` 的起始时刻（不受旧歌高基线 `dip` 阻断，供冻结态轻音新歌轮询）。
    active_since: Option<Instant>,
    fresh_from: Instant,
    attempts: usize,
    next_attempt: Instant,
    in_flight: bool,
    last_check: Instant,
    last_diagnostic: Instant,
    confirm_requested: bool,
    pending_switch: Option<PendingSwitch>,
    smtc: Option<MediaSessionInfo>,
    smtc_deferred: bool,
    /// 刚经历静音或音量骤降间隙，下一次识别到不同曲目时直接切换，无需二次防抖。
    switch_hint: bool,
    /// 当前低音量段短探测未命中的时刻，与常规纠偏的失败次数相互独立。
    quiet_probe_at: Option<Instant>,
    /// 滚动 60 秒窗口内的识曲请求时间戳队列，用于主动避开 Shazam 429 频率限制。
    recent_rec_at: VecDeque<Instant>,

    active_device_id: String,
    manual_offset_ms: i64,
    last_rtt_ms: Option<u64>,
    not_found_hint: bool,
    notice: Option<String>,
    content_rev: u64,

    rec_tx: mpsc::UnboundedSender<RecOutcome>,
    rec_rx: mpsc::UnboundedReceiver<RecOutcome>,
    lyrics_tx: mpsc::UnboundedSender<LyricsReply>,
    lyrics_rx: mpsc::UnboundedReceiver<LyricsReply>,
}

impl SyncEngine {
    pub fn new(
        cfg: EngineConfig,
        mode: CaptureMode,
        source: Arc<dyn AudioSource>,
        recognizers: RecognizerChain,
        lyrics: Arc<MultiSourceLyricsService>,
        store: Option<Arc<LocalStore>>,
    ) -> Self {
        let now = Instant::now();
        let (rec_tx, rec_rx) = mpsc::unbounded_channel();
        let (lyrics_tx, lyrics_rx) = mpsc::unbounded_channel();
        let dev_id = source.active_device_id();
        let saved_offset = store
            .as_ref()
            .map(|s| s.get_device_offset_ms(&dev_id))
            .unwrap_or(0);

        Self {
            cfg,
            mode,
            source,
            recognizers: Arc::new(Dispatcher::new(recognizers)),
            netease_enabled: false,
            generation: 0,
            last_clip_tail: None,
            recognition_task: None,
            extra_requests: VecDeque::new(),
            lyrics,
            store,
            t0: now,
            state: EngineState::Idle,
            monitoring_paused: false,
            playback_paused: false,
            current: None,
            vad: VadDetector::new(),
            sound_since: None,
            silent_since: Some(now),
            hard_silent_since: Some(now),
            active_since: None,
            fresh_from: now,
            attempts: 0,
            next_attempt: now,
            in_flight: false,
            last_check: now,
            last_diagnostic: now,
            confirm_requested: false,
            pending_switch: None,
            smtc: None,
            smtc_deferred: false,
            switch_hint: false,
            quiet_probe_at: None,
            recent_rec_at: VecDeque::new(),
            active_device_id: dev_id,
            manual_offset_ms: saved_offset,
            last_rtt_ms: None,
            not_found_hint: false,
            notice: None,
            content_rev: 0,
            rec_tx,
            rec_rx,
            lyrics_tx,
            lyrics_rx,
        }
    }

    fn secs(&self, at: Instant) -> f64 {
        at.saturating_duration_since(self.t0).as_secs_f64()
    }

    fn output_latency_secs(&self) -> f64 {
        if self.mode == CaptureMode::Microphone || self.source.is_microphone() {
            0.0
        } else if self.source.is_bluetooth() {
            self.cfg.bluetooth_latency_secs
        } else {
            self.cfg.output_latency_secs
        }
    }

    fn sync_device_offset_if_changed(&mut self) {
        let current_dev = self.source.active_device_id();
        if current_dev != self.active_device_id && !current_dev.is_empty() {
            self.active_device_id = current_dev.clone();
            if let Some(store) = &self.store {
                self.manual_offset_ms = store.get_device_offset_ms(&current_dev);
            }
            log::info!(
                "已加载音频设备偏移: {} ({} ms)",
                self.source.active_device_name(),
                self.manual_offset_ms
            );
        }
    }

    pub fn snapshot(&self, now: Instant) -> EngineSnapshot {
        let latency = self.output_latency_secs();
        let manual = self.manual_offset_ms as f64 / 1000.0;
        // 冻结保持（播完或停播等待下一首）时对外按暂停上报，避免界面与共享端按速率继续外推歌词
        let switching = self.pending_switch.as_ref().filter(|p| !p.alias && self.source.is_microphone()
            && self.current.as_ref().is_some_and(|c| !c.frozen_hold && c.track.title != p.track.title)
            && (0.0..=12.).contains(&(self.secs(now) - p.anchor_t)));
        let clock_frozen = switching.is_some() || self.current.as_ref().is_some_and(|c| c.clock.is_paused());
        let is_rolling = matches!(self.state, EngineState::Synced | EngineState::Resyncing)
            && !self.playback_paused
            && !clock_frozen;

        let position_secs = self.current.as_ref().map(|cur| {
            let raw = cur.clock.position(switching.map_or_else(|| self.secs(now), |p| p.anchor_t));
            (raw - latency + self.cfg.lead_secs + manual).max(0.0)
        });

        let rate = if is_rolling {
            self.current.as_ref().map_or(0.0, |c| c.clock.rate())
        } else {
            0.0
        };

        EngineSnapshot {
            state: self.state,
            mode: self.mode,
            monitoring_paused: self.monitoring_paused,
            playback_paused: self.playback_paused || clock_frozen,
            track: self.current.as_ref().map(|c| c.track.clone()),
            lyrics: self.current.as_ref().and_then(|c| c.lyrics.clone()),
            lyrics_loading: self.current.as_ref().is_some_and(|c| c.lyrics_loading),
            position_secs,
            rate,
            level: if self.monitoring_paused {
                0.0
            } else {
                self.source.level()
            },
            manual_offset_ms: self.manual_offset_ms,
            output_latency_ms: (latency * 1000.0).round() as i64,
            active_device_id: self.source.active_device_id(),
            active_device_name: self.source.active_device_name(),
            is_bluetooth: self.source.is_bluetooth(),
            last_rtt_ms: self.last_rtt_ms,
            not_found_hint: self.not_found_hint,
            notice: self.notice.clone().or_else(|| self.source.error()).or_else(|| {
                if self.monitoring_paused || !self.source.is_microphone() { return None; }
                if self.pending_switch.as_ref().is_some_and(|p| !p.alias && (0.0..=12.).contains(&(self.secs(now) - p.anchor_t))) {
                    Some("正在确认歌曲".into())
                } else if self.current.as_ref().is_some_and(|c| c.resync_misses >= 2)
                    && self.active_since.is_some() {
                    Some("正在重新识别".into())
                } else if self.vad.music_motion() && self.source.level() < self.cfg.mic_silence_rms
                    && (self.current.is_none() || clock_frozen) {
                    Some("声音较弱".into())
                } else { None }
            }),
            content_rev: self.content_rev,
        }
    }

    pub async fn run(
        mut self,
        mut cmds: mpsc::Receiver<EngineCommand>,
        out: watch::Sender<EngineSnapshot>,
    ) {
        let mut ticker = tokio::time::interval(self.cfg.tick_interval);
        ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        let mut last_pub = Instant::now();
        let mut last_signature = None;

        loop {
            tokio::select! {
                _ = ticker.tick() => self.tick(Instant::now()),
                Some(outcome) = self.rec_rx.recv() => self.on_recognition(outcome, Instant::now()),
                Some((id, song_id, res)) = self.lyrics_rx.recv() => self.on_lyrics(id, song_id, res),
                cmd = cmds.recv() => match cmd {
                    None | Some(EngineCommand::Shutdown) => return,
                    Some(c) => self.handle_command(c, Instant::now()),
                },
            }

            let snap = self.snapshot(Instant::now());
            let sig = (
                snap.state,
                snap.mode,
                snap.monitoring_paused,
                snap.playback_paused,
                snap.content_rev,
                snap.manual_offset_ms,
                snap.output_latency_ms,
                snap.not_found_hint,
                snap.notice.clone(),
                snap.active_device_id.clone(),
            );
            if Some(&sig) != last_signature.as_ref() || last_pub.elapsed() >= Duration::from_millis(120) {
                last_signature = Some(sig);
                last_pub = Instant::now();
                if out.send(snap).is_err() {
                    return;
                }
            }
        }
    }

    pub fn handle_command(&mut self, cmd: EngineCommand, now: Instant) {
        match cmd {
            EngineCommand::SetMonitoringPaused(paused) => {
                let t = self.secs(now);
                self.monitoring_paused = paused;
                if paused {
                    self.cancel_recognition();
                    self.state = EngineState::Idle;
                    self.playback_paused = true;
                    if let Some(cur) = self.current.as_mut() {
                        cur.clock.pause(t);
                    }
                    self.vad.reset();
                } else {
                    self.fresh_from = now;
                    self.next_attempt = now;
                    self.attempts = 0;
                    self.not_found_hint = false;
                    self.silent_since = None;
                    self.hard_silent_since = None;
                    self.quiet_probe_at = None;
                    if let Some(cur) = self.current.as_mut() {
                        if !cur.frozen_hold {
                            cur.clock.resume(t);
                        }
                        self.playback_paused = false;
                        self.state = EngineState::Synced;
                        self.confirm_requested = true;
                        self.switch_hint = true;
                    } else {
                        self.state = EngineState::Idle;
                    }
                }
            }
            EngineCommand::RetryNow => {
                self.reset_to_listen(now, true);
                if self.mode == CaptureMode::Auto {
                    let cached = self.smtc.clone();
                    self.on_media_session(cached, now);
                }
            }
            EngineCommand::AdjustOffsetMs(delta_ms) => {
                self.sync_device_offset_if_changed();
                self.manual_offset_ms = (self.manual_offset_ms + delta_ms).clamp(-5000, 5000);
                if let Some(store) = &self.store {
                    store.set_device_offset_ms(
                        &self.source.active_device_id(),
                        &self.source.active_device_name(),
                        self.manual_offset_ms,
                    );
                }
            }
            EngineCommand::ResetOffset => {
                self.sync_device_offset_if_changed();
                self.manual_offset_ms = 0;
                if let Some(store) = &self.store {
                    store.set_device_offset_ms(
                        &self.source.active_device_id(),
                        &self.source.active_device_name(),
                        0,
                    );
                }
            }
            EngineCommand::SetCapture {
                mode,
                source,
                preserve_track,
            } => {
                self.cancel_recognition();
                self.mode = mode;
                self.source = source;
                self.vad.reset();
                self.sync_device_offset_if_changed();
                if mode != CaptureMode::Auto {
                    self.smtc = None;
                }
                if !preserve_track {
                    self.reset_to_listen(now, true);
                }
            }
            EngineCommand::MediaSession(info) => self.on_media_session(info, now),
            EngineCommand::SetNeteaseRecognition(enabled) => {
                if self.netease_enabled != enabled {
                    self.netease_enabled = enabled;
                    self.cancel_recognition();
                    self.pending_switch = None;
                    self.next_attempt = now;
                    if self.current.is_some() {
                        self.confirm_requested = true;
                    }
                }
            }
            EngineCommand::SetChineseLyricsEnabled(enabled) => {
                self.lyrics.set_chinese_source_enabled(enabled);
            }
            EngineCommand::SetAutoTranslateEnabled(enabled) => {
                self.lyrics.set_auto_translate_enabled(enabled);
                if enabled {
                    if let Some(cur) = self.current.as_mut() {
                        if let Some(existing) = cur.lyrics.as_ref() {
                            if lyrics_provider::needs_foreign_translation(existing) {
                                cur.translation_requested = true;
                                let svc = self.lyrics.clone();
                                let tx = self.lyrics_tx.clone();
                                let id = cur.lyrics_id.clone();
                                let song_id = cur.lyrics_song_id;
                                let query = TrackQuery {
                                    title: cur.track.title.clone(),
                                    artist: cur.track.artist.clone(),
                                    album: cur.track.album.clone(),
                                    duration_secs: cur.lyrics_query_duration,
                                };
                                svc.clear_translation_cooldown(&query);
                                let existing_owned = (**existing).clone();
                                tokio::spawn(async move {
                                    if let Some(updated) =
                                        svc.translate_recording(&query, &existing_owned, song_id).await
                                    {
                                        let _ = tx.send((id, song_id, Ok(Some(updated))));
                                    }
                                });
                            }
                        }
                    }
                }
            }
            EngineCommand::SetHoldLyricsUntilNextTrack(hold) => {
                // 两种模式均由声音恢复或识曲结果自动续播，切换开关时保持当前暂停状态
                self.cfg.hold_lyrics_until_next_track = hold;
            }
            EngineCommand::Shutdown => {}
        }
    }

    fn on_media_session(&mut self, info: Option<MediaSessionInfo>, now: Instant) {
        if self.monitoring_paused || self.mode != CaptureMode::Auto {
            self.smtc = None;
            return;
        }
        if let Some(ref item) = info {
            if item.duration_secs.is_some_and(|d| d < MIN_SMTC_DURATION_SECS) {
                return;
            }
        }
        let prev = std::mem::replace(&mut self.smtc, info.clone());
        let Some(h) = info else {
            // 播放器停止并撤销媒体会话时立即请求音频快速复核，避免继续空播旧歌词
            if let (Some(p), Some(cur)) = (prev.as_ref(), self.current.as_ref()) {
                if p.playing != Some(false) && smtc_matches_track(p, &cur.track) {
                    self.confirm_requested = true;
                    self.switch_hint = true;
                }
            }
            return;
        };

        let is_new = prev.as_ref().is_none_or(|p| !p.same_item(&h))
            || std::mem::take(&mut self.smtc_deferred);
        let pos = h.position_at(now);
        let matches_cur = self
            .current
            .as_ref()
            .is_some_and(|c| smtc_matches_track(&h, &c.track));

        if is_new && !matches_cur {
            if h.playing == Some(false) {
                self.smtc_deferred = true;
                return;
            }
            if let Some(p) = pos {
                if !h.title.trim().is_empty() {
                    let track = Track {
                        title: h.title.clone(),
                        artist: h.artist.clone(),
                        album: h.album.clone(),
                        duration_secs: h.duration_secs,
                        isrc: None,
                        cover_url: None,
                        provider: "smtc".to_string(),
                        provider_track_id: None,
                    };
                    let rec = RecognitionResult {
                        track,
                        offset_secs: p,
                        rate: 1.0,
                        alternatives: Vec::new(),
                        rtt_ms: 0,
                    };
                    self.adopt(rec, self.secs(now), now, self.cfg.verify_short_clip_below_secs, None);
                    self.fresh_from = now;
                    self.confirm_requested = true;
                    return;
                }
            } else {
                self.reset_to_listen(now, true);
                return;
            }
        }

        if !matches_cur {
            return;
        }

        let t = self.secs(now);
        if let Some(cur) = self.current.as_mut() {
            match h.playing {
                Some(false) if !self.playback_paused => {
                    cur.clock.pause(t);
                    self.playback_paused = true;
                }
                Some(true) if self.playback_paused || cur.frozen_hold => {
                    // 媒体会话明确报告同一首歌正在播放，直接解除冻结续播
                    cur.clock.resume(t);
                    cur.frozen_hold = false;
                    cur.ended_at_tail = false;
                    cur.frozen_since = None;
                    self.playback_paused = false;
                }
                _ => {}
            }
            if let Some(p) = pos {
                if h.playing != Some(false) && cur.clock.base_rate() == 1.0 && !cur.frozen_hold {
                    let mapped = p + cur.smtc_offset;
                    if (mapped - cur.clock.position(t)).abs() > 1.2 {
                        cur.clock = SyncClock::new(mapped, t);
                        self.confirm_requested = true;
                    }
                }
            }
        }
    }

    fn smtc_holds_timeline(&self) -> bool {
        if self.mode != CaptureMode::Auto {
            return false;
        }
        match (&self.smtc, &self.current) {
            (Some(h), Some(cur)) => {
                h.position_secs.is_some()
                    && smtc_matches_track(h, &cur.track)
                    && cur.clock.base_rate() == 1.0
            }
            _ => false,
        }
    }

    fn smtc_paused_this_song(&self) -> bool {
        if self.mode != CaptureMode::Auto {
            return false;
        }
        match (&self.smtc, &self.current) {
            (Some(h), Some(cur)) => h.playing == Some(false) && smtc_matches_track(h, &cur.track),
            _ => false,
        }
    }

    fn reset_to_listen(&mut self, now: Instant, fresh: bool) {
        self.cancel_recognition();
        if self.current.take().is_some() {
            self.content_rev += 1;
        }
        if fresh {
            self.fresh_from = now;
        }
        self.attempts = 0;
        self.next_attempt = now;
        self.confirm_requested = false;
        self.switch_hint = false;
        self.quiet_probe_at = None;
        self.hard_silent_since = None;
        self.active_since = None;
        self.pending_switch = None;
        self.playback_paused = false;
        self.not_found_hint = false;
        self.notice = None;
        self.state = if self.monitoring_paused || self.sound_since.is_none() {
            EngineState::Idle
        } else {
            EngineState::Listening
        };
    }

    // 音量表覆盖 250 毫秒，短暂停顿有时落在两帧之间。只在音量恢复时检查一次尾部音频。
    fn short_gap_end(&self, now: Instant, dip: f64) -> Option<Instant> {
        let clip = self.source.latest(dip + 0.25)?;
        if !clip.is_microphone || now.saturating_duration_since(clip.end).as_millis() > 150 { return None; }
        let mut quiet = 0;
        let mut end = None;
        for (i, block) in clip.samples.rchunks_exact(320).enumerate() {
            if audio_capture::rms(block) <= self.cfg.mic_silence_rms * 0.34 {
                if quiet == 0 { end = clip.end.checked_sub(Duration::from_millis(i as u64 * 20)); }
                quiet += 1;
                if quiet >= 8 { return end; }
            } else { quiet = 0; }
        }
        None
    }

    fn fresh_sound_secs(&self, now: Instant) -> f64 {
        self.sound_since
            .map_or(0.0, |since| now.saturating_duration_since(since.max(self.fresh_from)).as_secs_f64())
    }

    /// 驱动状态机步进一拍（公开供单元测试精确模拟时间推进）。
    pub fn tick(&mut self, now: Instant) {
        self.sync_device_offset_if_changed();
        if self.monitoring_paused {
            self.state = EngineState::Idle;
            return;
        }

        let is_mic = self.mode == CaptureMode::Microphone || self.source.is_microphone();
        let (rms_th, pause_after, gap_min) = if is_mic {
            (
                self.cfg.mic_silence_rms,
                self.cfg.mic_pause_after_secs,
                self.cfg.mic_gap_trigger_secs,
            )
        } else {
            (self.cfg.silence_rms, self.cfg.pause_after_secs, self.cfg.gap_trigger_secs)
        };

        let rms = self.source.level();
        let activity = self.source.activity();
        let threshold = if is_mic {
            self.vad.mic_threshold(rms, activity, rms_th)
        } else { rms_th };
        let reading = self.vad.evaluate(
            rms,
            activity,
            threshold,
            self.cfg.spectral_activity_threshold,
        );

        let (first_clip_secs, resync_clip_secs, quick_confirm_clip_secs) = if is_mic {
            (
                self.cfg.mic_first_clip_secs,
                self.cfg.mic_resync_clip_secs,
                self.cfg.mic_quick_confirm_clip_secs,
            )
        } else {
            (
                self.cfg.first_clip_secs,
                self.cfg.resync_clip_secs,
                self.cfg.quick_confirm_clip_secs,
            )
        };

        let in_track = matches!(self.state, EngineState::Synced | EngineState::Resyncing);
        // 相对骤降仅用于已锁定曲目后的停播与换歌间隙检测；首识阶段仅看绝对活跃度，避免乐句强弱起伏打断缓冲积累
        let quiet = !reading.is_active || (is_mic && in_track && reading.dip);
        let netease_timing = self.netease_enabled && self.current.as_ref()
            .is_some_and(|c| c.track.provider == "netease");
        // 连续的音色变化可提前已有的周期检查，既不额外并发，也不据此直接换歌。
        let mut sound_changed = false;
        let follows_player = is_mic && in_track && self.smtc.is_some() && self.smtc_holds_timeline();
        if let Some(cur) = self.current.as_mut().filter(|_| is_mic && in_track) {
            if !reading.is_active || cur.frozen_hold || follows_player {
                cur.weak_frames = 0;
            } else if reading.dip && !self.in_flight && cur.pending_seek.is_none() {
                cur.weak_frames = cur.weak_frames.saturating_add(1);
            }
            if !reading.is_active && !cur.frozen_hold && !follows_player {
                cur.brief_gap = true;
            }
            if !reading.is_active || cur.frozen_hold || follows_player {
                cur.timbre = Default::default();
                cur.level_at = None;
                cur.levels.fill((0., 0.));
            } else if !quiet && cur.timbre.observe(reading.activity, reading.rms)
                && cur.resync_misses == 0
                // 静音或持续弱音后已取得完整片段，渐强的前奏无需再次截断这次采样。
                && !(self.in_flight && self.switch_hint
                    && (cur.last_gap.is_some_and(|g| (first_clip_secs..=resync_clip_secs)
                            .contains(&self.last_check.saturating_duration_since(g).as_secs_f64()))
                        || cur.dip_check == Some(self.last_check))
                    && now.saturating_duration_since(self.last_check).as_secs_f64() < self.cfg.hint_check_spacing_secs)
                // 已提前检查后，短期内只有强转折能再次调整周期。
                && (cur.timbre.strong_cut || cur.advanced_at.is_none_or(|at|
                    now.saturating_duration_since(at).as_secs_f64() >= self.cfg.resync_interval_secs))
                && cur.pending_seek.is_none() && self.pending_switch.is_none()
                && cur.advance_check(now.saturating_duration_since(self.last_check).as_secs_f64(),
                    self.confirm_requested, self.in_flight, netease_timing, &self.cfg)
                && cur.last_timbre_check.is_none_or(|(at, _)| now.saturating_duration_since(at).as_secs_f64()
                    >= if cur.timbre.simultaneous_rise() { 5.5 } else { 12. })
            {
                // 只保留变化起点后的声音。音色单独变化时，不推迟已安排的检查。
                // 250 毫秒滑窗中的能量和频谱同时上升时，变化通常始于检测前数帧。
                let preceding = if cur.timbre.simultaneous_rise() {
                    if cur.confirmed_at.is_none() && cur.advanced_at.is_none() { 3 } else { 1 }
                } else { 4 };
                let edge = now.checked_sub(self.cfg.tick_interval * preceding).unwrap_or(now);
                cur.transition_at = Some(edge);
                cur.last_timbre_check = Some((now, cur.timbre.simultaneous_rise()));
                self.fresh_from = self.fresh_from.max(edge);
                self.confirm_requested = true;
                log::info!("[SYNC] 持续音色变化，提前校准");
            }
            sound_changed = reading.is_active && !cur.frozen_hold && !follows_player
                && cur.changed_sound(now, rms, activity);
        }
        let clear_gap = self.hard_silent_since.is_some_and(|start|
            reading.is_active && now.saturating_duration_since(start).as_millis() >= 120);
        if is_mic && clear_gap {
            if let Some(cur) = self.current.as_mut() {
                cur.last_gap = Some(now);
                cur.pending_drift = None;
            }
        }
        let mut resumed_signal = self.hard_silent_since.is_some() && reading.is_active;
        if let Some(cur) = self.current.as_mut().filter(|_| is_mic && in_track && !follows_player) {
            if !quiet {
                resumed_signal |= std::mem::take(&mut cur.brief_gap);
            }
            if !cur.frozen_hold && (cur.timbre.contrast || resumed_signal) {
                cur.possible_cut = Some(now);
            }
        }
        if reading.is_active {
            self.hard_silent_since = None;
            self.active_since.get_or_insert(now);
        } else {
            self.hard_silent_since.get_or_insert(now);
            self.active_since = None;
        }
        let hard_silent_for = self
            .hard_silent_since
            .map_or(0.0, |s| now.saturating_duration_since(s).as_secs_f64());
        let active_for = self
            .active_since
            .map_or(0.0, |s| now.saturating_duration_since(s).as_secs_f64());

        // 首识阶段容忍乐句间短停顿与换气，避免反复清零计时拖慢识别；已同步阶段精准捕捉切歌间隙
        let clear_grace = if matches!(self.state, EngineState::Idle | EngineState::Listening) {
            pause_after.min(if is_mic { 0.85 } else { 0.50 })
        } else {
            gap_min.min(0.30)
        };
        if quiet {
            let silent_start = *self.silent_since.get_or_insert(now);
            let dip_secs = now.saturating_duration_since(silent_start).as_secs_f64();
            if dip_secs >= clear_grace {
                self.sound_since = None;
            }
        } else {
            let prev_gap = self
                .silent_since
                .map(|s| now.saturating_duration_since(s).as_secs_f64())
                .unwrap_or(0.0);
            if self.sound_since.is_none() && self.state == EngineState::Idle {
                self.state = EngineState::Listening;
                self.attempts = 0;
                self.next_attempt = now;
                self.not_found_hint = false;
            }
            // 采音电平覆盖过去 250ms。短静音可能仅有一帧低于绝对阈值，只触发核查。
            // 联合上升之后又出现短停顿时，用更近的声音恢复点取样。
            let refine = (0.2..gap_min).contains(&prev_gap) && self.confirm_requested
                && self.current.as_ref().is_some_and(|c| c.last_timbre_check.is_some_and(|(at, rise)|
                    rise && at > self.last_check && (0.6..first_clip_secs).contains(&now.saturating_duration_since(at).as_secs_f64())));
            let short_gap = if is_mic && in_track && !follows_player && !resumed_signal
                && (0.03..gap_min.min(0.5)).contains(&prev_gap) && self.pending_switch.is_none()
                && self.current.as_ref().is_some_and(|c| !c.frozen_hold && c.pending_seek.is_none())
            {
                self.short_gap_end(now, prev_gap).filter(|end| *end > self.last_check && *end > self.fresh_from && *end <= now)
            } else { None };
            if let (Some(end), Some(c)) = (short_gap, self.current.as_mut()) {
                c.last_gap = Some(end);
                c.transition_at = Some(end);
                c.pending_drift = None;
                self.confirm_requested = true;
                self.fresh_from = end;
                self.sound_since = Some(end);
            }
            let gap_hint = (resumed_signal && prev_gap > 0.) || refine;
            if is_mic && in_track && !follows_player && (gap_hint || reading.energy_jump) {
                if let Some(cur) = self.current.as_mut() {
                    if cur.pending_seek.is_none() && !cur.frozen_hold
                        && (!self.confirm_requested || gap_hint || prev_gap >= gap_min)
                    {
                        let edge = if resumed_signal && prev_gap < gap_min {
                            self.active_since.unwrap_or(now).max(self.fresh_from)
                        } else { now };
                        cur.transition_at = Some(edge);
                        if gap_hint && prev_gap < gap_min
                            && (resumed_signal || !netease_timing)
                        {
                            self.confirm_requested = true;
                            let first = edge.checked_sub(self.cfg.tick_interval).unwrap_or(edge).max(self.fresh_from);
                            cur.transition_at = Some(first);
                            self.fresh_from = first;
                            self.sound_since.get_or_insert(first);
                        }
                    }
                }
            }
            let new_gap = self.current.as_ref().and_then(|c| c.last_gap)
                .is_some_and(|gap| gap > self.last_check);
            // 麦克风持续有声时，第二次相对变轻不重新计算第一段已经采到的声音。
            let keep_audio = is_mic && !follows_player && !resumed_signal && !new_gap
                && self.current.as_ref().is_some_and(|c| c.pending_seek.is_some()
                    || (self.switch_hint && self.confirm_requested && !c.needs_initial_verify && !c.frozen_hold
                        && self.fresh_from > self.last_check && self.pending_switch.is_none()
                        && c.weak_frames as f64 * self.cfg.tick_interval.as_secs_f64() >= 1.2
                        && now.saturating_duration_since(self.last_check).as_secs_f64() >= self.cfg.resync_interval_secs.min(5.5)
                        && (self.cfg.hint_check_spacing_secs..first_clip_secs).contains(&now.saturating_duration_since(self.fresh_from).as_secs_f64())
                        && self.vad.sustained_motion()));
            if prev_gap >= gap_min
                && matches!(self.state, EngineState::Synced | EngineState::Resyncing)
            {
                self.confirm_requested = true;
                self.switch_hint = true;
                if !self.in_flight && (self.pending_switch.is_none() || new_gap || !is_mic)
                    && !keep_audio {
                    self.fresh_from = now;
                    if let Some(cur) = self.current.as_mut().filter(|c|
                        is_mic && !c.needs_initial_verify && c.pending_seek.is_none() && !c.frozen_hold) {
                        cur.transition_at = Some(now);
                    }
                }
            }
            if reading.energy_jump
                && (!is_mic || !self.confirm_requested || resumed_signal || prev_gap >= gap_min
                    || self.current.as_ref().is_some_and(|c| c.frozen_hold && !self.switch_hint))
                && matches!(self.state, EngineState::Synced | EngineState::Resyncing)
                && !self.current.as_ref().is_some_and(|cur| is_mic && !cur.frozen_hold
                    && prev_gap == 0. && cur.next_regular.is_some_and(|at|
                        at >= now && at.duration_since(now).as_secs_f64() < first_clip_secs))
            {
                self.confirm_requested = true;
                if !self.in_flight && !keep_audio && (self.pending_switch.is_none() || new_gap || !is_mic) {
                    self.fresh_from = now;
                }
                if let Some(cur) = self.current.as_mut() {
                    if cur.frozen_hold {
                        cur.resync_misses = 0;
                        self.switch_hint = true;
                        self.next_attempt = now;
                    }
                }
            }
            self.sound_since.get_or_insert(now);
            self.silent_since = None;
            self.quiet_probe_at = None;
        }

        let fresh = self.fresh_sound_secs(now);
        // 长前奏后出现显著变化，可提前结束漏识等待，仍按普通请求计数。
        if is_mic && self.current.is_none() && self.not_found_hint && !quiet && reading.energy_jump
            && self.vad.music_motion() && !self.in_flight && self.pending_switch.is_none()
            && self.notice.is_none() && now.saturating_duration_since(self.last_check).as_secs_f64() >= resync_clip_secs {
            self.next_attempt = self.next_attempt.min(now + Duration::from_secs_f64(first_clip_secs));
        }
        if is_mic && !self.in_flight && now.saturating_duration_since(self.last_check).as_secs() >= 10
            && now.saturating_duration_since(self.last_diagnostic).as_secs() >= 15 {
            self.last_diagnostic = now;
            let reason = if now < self.next_attempt { "等待重试" } else if quiet { "电平或频谱低" }
                else if fresh < first_clip_secs { "积累样本" } else { "等待复核或采集" };
            log::info!("[REC] {reason} state={:?} rms={rms:.5} threshold={threshold:.5} activity={activity:.3} fresh={fresh:.2} retry={:.2}",
                self.state, self.next_attempt.saturating_duration_since(now).as_secs_f64());
        }
        let silent_for = self
            .silent_since
            .map_or(0.0, |s| now.saturating_duration_since(s).as_secs_f64());

        match self.state {
            EngineState::Idle => {
                if !quiet {
                    self.state = EngineState::Listening;
                }
            }
            EngineState::Listening => {
                if quiet && silent_for >= pause_after {
                    self.state = EngineState::Idle;
                } else if !self.in_flight
                    && fresh >= first_clip_secs
                    && now >= self.next_attempt
                    && !self.recognizers.is_empty()
                {
                    let len = fresh.min(self.cfg.max_clip_secs);
                    let urgent = !is_mic || self.pending_switch.is_some() || (self.attempts < 2 && !self.not_found_hint);
                    if self.spawn_recognition(RecPurpose::Initial, len, now, false, urgent) {
                        self.state = EngineState::Recognizing;
                    }
                }
            }
            EngineState::Recognizing => {
                if !self.in_flight {
                    self.state = if !quiet {
                        EngineState::Listening
                    } else {
                        EngineState::Idle
                    };
                }
            }
            EngineState::Synced | EngineState::Resyncing => {
                let t = self.secs(now);
                let silence_start_t = self.silent_since.map(|s| self.secs(s));
                let hold_mode = self.cfg.hold_lyrics_until_next_track;

                let (song_finished, already_frozen, needs_verify, verify_elapsed, misses) =
                    if let Some(cur) = self.current.as_ref() {
                        let total = cur
                            .track
                            .duration_secs
                            .or_else(|| cur.lyrics.as_ref().and_then(|l| l.duration_secs));
                        let finished = !cur.untimed
                            && !cur.frozen_hold
                            && !self.playback_paused
                            && total.is_some_and(|d| cur.clock.position(t) > d + 1.5);
                        (
                            finished,
                            cur.frozen_hold,
                            cur.needs_initial_verify,
                            now.saturating_duration_since(cur.adopted_at).as_secs_f64(),
                            cur.resync_misses,
                        )
                    } else {
                        (true, false, false, 0.0, 0)
                    };

                if song_finished {
                    if hold_mode {
                        if let Some(cur) = self.current.as_mut() {
                            log::info!("当前曲目已播至结尾，保持歌词展示直至识别出下一首歌");
                            cur.clock.pause(t);
                            cur.frozen_hold = true;
                            cur.ended_at_tail = true;
                            cur.frozen_since = Some(now);
                            cur.pending_seek = None;
                            cur.needs_initial_verify = false;
                        }
                        self.confirm_requested = true;
                        self.switch_hint = true;
                    } else {
                        log::info!("当前曲目已播完，自动切换监听下一首");
                        self.reset_to_listen(now, true);
                        return;
                    }
                }

                if self.playback_paused {
                    if self.smtc_paused_this_song() {
                        return;
                    }
                    if !quiet {
                        // 单次敲击或背景脉冲保持暂停，恢复时保留已经采集的声音。
                        if is_mic && already_frozen && active_for < first_clip_secs.min(0.45) {
                            return;
                        }
                        if let Some(cur) = self.current.as_mut() {
                            if !cur.frozen_hold {
                                cur.clock.resume(t);
                            }
                        }
                        self.playback_paused = false;
                        self.confirm_requested = true;
                        self.switch_hint = true;
                        self.fresh_from = if is_mic && already_frozen {
                            self.active_since.unwrap_or(now).max(self.fresh_from)
                        } else { now };
                    } else if !hold_mode && silent_for >= self.cfg.forget_after_secs {
                        log::info!("音频长时间停止，退回待机状态");
                        self.reset_to_listen(now, false);
                        self.state = EngineState::Idle;
                    }
                    return;
                }

                // 内录静音即停播；麦克风彻底无声需持续 mic_hard_silence_secs 才冻结，避免切后台/路由瞬断误停；
                // 麦克风存在环境底噪的相对骤降由下方 3.0s+ 停播探测用识曲结果判断，避免轻柔段落误停
                let hard_mic_silence =
                    is_mic && !reading.is_active && hard_silent_for >= self.cfg.mic_hard_silence_secs;
                if already_frozen && hard_mic_silence {
                    self.vad.reset();
                    self.playback_paused = true;
                    return;
                }
                if (silent_for >= pause_after && (!hold_mode || !is_mic)) || hard_mic_silence {
                    let pause_at = if hard_mic_silence {
                        self.hard_silent_since.map(|s| self.secs(s)).unwrap_or(t)
                    } else {
                        silence_start_t.unwrap_or(t)
                    };
                    log::info!(
                        "[FSM] 静音冻结播放 (is_mic={}, hard={}, silent={:.2}s, hard_silent={:.2}s)",
                        is_mic,
                        hard_mic_silence,
                        silent_for,
                        hard_silent_for
                    );
                    if let Some(cur) = self.current.as_mut() {
                        cur.clock.pause(pause_at);
                        if hold_mode {
                            cur.frozen_hold = true;
                            cur.ended_at_tail = false;
                            cur.pending_seek = None;
                            cur.frozen_since =
                                Some(self.hard_silent_since.or(self.silent_since).unwrap_or(now));
                        }
                    }
                    if hard_mic_silence {
                        // 彻底无声停播后清空旧歌慢基线，防止后续轻音新歌被旧基线误判为骤降
                        self.vad.reset();
                    }
                    self.playback_paused = true;
                    self.confirm_requested = true;
                    return;
                }

                let ended_now = already_frozen || (song_finished && hold_mode);

                if !self.in_flight && now >= self.next_attempt && !self.recognizers.is_empty() {
                    let since_last = now.saturating_duration_since(self.last_check).as_secs_f64();

                    // 麦克风保持模式：音量相对基线骤降后，截取足够长（>=2.65s）的骤降段音频探测是否已停播；
                    // 若处于中度轻柔唱段首次探测未命中，稍候 1.2s 自动以更长切片（>=4.5s）复核一次避免误冻结
                    let audible_seek = reading.is_active && self.current.as_ref()
                        .is_some_and(|c| c.pending_seek.is_some_and(|p| p.quick_forward || (!c.frozen_hold
                            && p.target_offset < c.clock.position(p.anchor_t) && self.vad.sustained_motion())));
                    let verifying_song = self.pending_switch.is_some() && self.confirm_requested && reading.is_active;
                    // 反复变轻会多次清空相对音量计时。整段一直有声且弱段已够首识时长时复核。
                    // 真静音之后，弱前奏也要从恢复采音时算起。过早检查容易再次命中上一首。
                    let intro_age = self.current.as_ref().filter(|c| is_mic && !ended_now && !follows_player
                        && self.pending_switch.is_none() && c.pending_seek.is_none())
                        .and_then(|c| c.last_gap).filter(|g| *g > self.last_check
                            || (misses == 1 && self.switch_hint && self.confirm_requested))
                        .map(|g| now.saturating_duration_since(g).as_secs_f64())
                        .filter(|age| *age <= resync_clip_secs);
                    let soft_intro = quiet && reading.is_active && intro_age.is_some();
                    let intro_audio = intro_age.unwrap_or(0.).min(active_for);
                    if soft_intro && intro_audio < first_clip_secs { return; }
                    if soft_intro {
                        self.switch_hint = true;
                        self.confirm_requested = true;
                    }
                    // 首次校准已经到期且反复变轻时，允许用完整的连续长片段核对，避免计时一直重置。
                    let overdue = self.switch_hint && needs_verify && is_mic && !follows_player && reading.is_active
                        && verify_elapsed >= self.cfg.initial_verify_delay_secs
                        && since_last >= 2. * resync_clip_secs && self.fresh_from > self.last_check
                        && now.saturating_duration_since(self.fresh_from).as_secs_f64() >= self.cfg.hint_check_spacing_secs
                        && self.current.as_ref().is_some_and(|c| c.transition_at != Some(self.fresh_from)
                            && c.last_gap.is_none_or(|g| g <= self.last_check)
                            // 整段均方电平低于 约 -24 dBFS，排除正常响度的强弱交替。
                            && c.levels[0].0 > 0. && c.levels.iter().map(|(r,_)| r * r).sum::<f32>() < 0.004 * c.levels.len() as f32)
                        && self.vad.sustained_motion()
                        && self.source.latest(0.1).is_some_and(|tail|
                            now.saturating_duration_since(tail.end) <= Duration::from_millis(150)
                                && tail.rms() >= self.cfg.mic_silence_rms);
                    let weak_switch = self.switch_hint && !ended_now && misses == 0
                        && self.pending_switch.is_none() && (overdue || (!needs_verify && self.vad.music_motion()))
                        && fresh < first_clip_secs
                        && since_last.min(active_for) >= resync_clip_secs
                        && (since_last >= self.cfg.max_hold_poll_interval_secs || self.cfg.rate_budget_per_min == 0
                            || self.recent_rec_at.len() + 4 < self.cfg.rate_budget_per_min)
                        && self.current.as_ref().is_some_and(|c| c.pending_seek.is_none()
                            && c.weak_frames as f64 * self.cfg.tick_interval.as_secs_f64() >= first_clip_secs
                            && (since_last >= self.cfg.max_hold_poll_interval_secs
                                || c.advanced_at.is_none_or(|t| now.saturating_duration_since(t).as_secs() >= 60)));
                    // 较轻的前奏反复穿过相对音量线。已有一整段持续的音乐时仍按原周期取样。
                    let edge_age = now.saturating_duration_since(self.fresh_from).as_secs_f64();
                    let weak_secs = self.current.as_ref().map_or(0., |c| c.weak_frames as f64 * self.cfg.tick_interval.as_secs_f64());
                    let continuous = is_mic && !ended_now && !follows_player && reading.is_active
                        && self.switch_hint && self.confirm_requested && misses == 0 && !needs_verify
                        && self.pending_switch.is_none() && self.fresh_from > self.last_check
                        && since_last >= self.cfg.resync_interval_secs.min(5.5) && active_for >= resync_clip_secs
                        && edge_age >= first_clip_secs && fresh < first_clip_secs
                        && self.fresh_from.duration_since(self.last_check).as_secs_f64() >= self.cfg.min_check_spacing_secs
                        && (!quiet || silent_for > 0.35)
                        && (self.cfg.rate_budget_per_min == 0 || self.recent_rec_at.len() + 6 < self.cfg.rate_budget_per_min)
                        && self.current.as_ref().is_some_and(|c| c.pending_seek.is_none() && c.confirmed_at.is_none()
                            && c.transition_at == Some(self.fresh_from)
                            && ((quiet && weak_secs >= 1.8 && c.next_regular.is_none_or(|due| due <= now)
                                    && (c.last_timbre_check.is_none_or(|(t,_)| t > self.last_check) || silent_for > 0.6))
                                || (!quiet && weak_secs >= self.cfg.hint_check_spacing_secs && c.next_regular.is_none()
                                    && self.fresh_from.duration_since(self.last_check).as_secs_f64() < resync_clip_secs
                                    && self.sound_since.is_some_and(|s|
                                        now.saturating_duration_since(s).as_secs_f64() >= 0.2
                                        && s.saturating_duration_since(self.fresh_from).as_secs_f64() >= self.cfg.hint_check_spacing_secs))))
                        && self.vad.sustained_motion()
                        && self.source.latest(0.1).is_some_and(|tail|
                            now.saturating_duration_since(tail.end) <= Duration::from_millis(150)
                                && tail.rms() >= self.cfg.mic_silence_rms);
                    if hold_mode && is_mic && quiet && !ended_now && !audible_seek && !verifying_song && !weak_switch && !soft_intro && !continuous {
                        let first_probe = self.quiet_probe_at.is_none();
                        let second_confirm = !first_probe;
                        let spacing = if first_probe { 0.0 } else { self.cfg.hint_check_spacing_secs };
                        let probe_wait = if second_confirm {
                            resync_clip_secs.min(self.cfg.max_clip_secs)
                        } else {
                            self.cfg.quiet_probe_wait_secs.min(first_clip_secs)
                        };
                        if silent_for >= probe_wait && since_last >= spacing {
                            let probe_cap = if second_confirm {
                                self.cfg.seek_verify_clip_secs.max(resync_clip_secs)
                            } else {
                                resync_clip_secs
                                    .max(quick_confirm_clip_secs)
                                    .max(probe_wait)
                            };
                            let len = silent_for.clamp(probe_wait, probe_cap);
                            if self.spawn_recognition(RecPurpose::Resync, len, now, true, misses < 1) {
                                self.state = EngineState::Resyncing;
                            }
                        }
                        return;
                    }

                    let fresh = if soft_intro {
                        intro_audio
                    } else if continuous {
                        first_clip_secs
                    } else if weak_switch {
                        resync_clip_secs
                    } else if verifying_song {
                        fresh.max(active_for.min(now.saturating_duration_since(self.fresh_from).as_secs_f64()))
                    } else { fresh };
                    // 原有提前复核已到期且采音未中断时，音色变化无需再等待整段新音频。
                    let ahead = since_last < self.cfg.resync_interval_secs.min(5.5)
                        && self.current.as_ref().is_some_and(|c| c.next_regular.is_none_or(|due| now < due));
                    let mixed_revisit = ahead && is_mic && !follows_player && !ended_now && !quiet && misses == 0
                        && !self.confirm_requested && !self.switch_hint && active_for >= resync_clip_secs
                        && since_last >= self.cfg.min_check_spacing_secs + 0.5 && fresh >= first_clip_secs
                        && self.current.as_ref().is_some_and(|c| c.next_regular.is_some()
                            && c.pending_seek.is_none() && c.confirmed_at.is_none() && weak_secs >= 0.25 && self.fresh_from <= self.last_check
                            && c.possible_cut.is_some_and(|at| now.saturating_duration_since(at).as_secs_f64() >= self.cfg.gap_trigger_secs)
                            && c.last_timbre_check.is_some_and(|(t,_)| t <= self.last_check
                                && self.last_check.duration_since(t).as_secs_f64() <= self.cfg.min_check_spacing_secs));
                    let shifted = ahead && sound_changed && !ended_now && !quiet && !self.confirm_requested
                        && !needs_verify && misses == 0 && !self.switch_hint && self.pending_switch.is_none()
                        && active_for >= resync_clip_secs && since_last >= self.cfg.hint_check_spacing_secs
                        && (self.cfg.rate_budget_per_min == 0 || self.recent_rec_at.len() + 5 < self.cfg.rate_budget_per_min)
                        && self.current.as_ref().is_some_and(|c| c.pending_seek.is_none() && c.confirmed_at.is_none()
                            && c.advanced_at.is_none() && c.last_gap.is_none_or(|g| g < self.last_check)
                            && (since_last >= resync_clip_secs || (c.next_regular.is_some() && since_last <= first_clip_secs
                                && c.possible_cut.is_none_or(|at| now.saturating_duration_since(at) >= self.cfg.tick_interval * 3))));
                    let due = is_mic && !follows_player && !ended_now && !quiet
                        && !self.switch_hint && self.pending_switch.is_none() && misses == 0
                        && self.current.as_ref().is_some_and(|c| c.next_regular.is_some_and(|at| now >= at
                                && at.saturating_duration_since(self.last_check).as_secs_f64() >= self.cfg.min_check_spacing_secs + self.cfg.hint_check_spacing_secs)
                            && c.last_timbre_check.is_some_and(|(t, _)| t > self.last_check)
                            && !c.needs_initial_verify && c.pending_seek.is_none())
                        && active_for >= resync_clip_secs && since_last >= self.cfg.min_check_spacing_secs;
                    let pending = self.current.as_mut().and_then(|cur| {
                        cur.pending_seek = cur.pending_seek.filter(|ps| (t - ps.anchor_t).abs() <= 12.);
                        cur.pending_seek
                    });
                    let mut keep_regular = None;
                    let (should_check, clip_len, min_fresh, avail_fresh, urgent) = if shifted || mixed_revisit {
                        (true, quick_confirm_clip_secs, first_clip_secs, active_for, false)
                    } else if due {
                        (true, resync_clip_secs, resync_clip_secs, active_for, false)
                    } else if let Some(ps) =
                        pending.filter(|_| self.confirm_requested)
                    {
                        let mut spacing = ps.spacing(self.cfg.hint_check_spacing_secs);
                        // 等待有效采音期间越过长时间失去定位的边界，预留完整的独立片段。
                        if is_mic && ps.precise && !ps.quick_forward && self.current.as_ref().is_some_and(|c|
                            c.track.provider == "netease" && self.secs(now) - c.reliable_t > 2. * resync_clip_secs
                                && c.last_gap.is_none_or(|g| now.saturating_duration_since(g).as_secs_f64() > self.cfg.seek_verify_clip_secs)
                                && c.lyrics.as_ref().is_none_or(|l| l.synced.is_empty())) {
                            spacing = spacing.max(resync_clip_secs);
                        }
                        // 同曲大幅跳变复核：采用更长切片跨过重复副歌段，辨别真实拖进度与重复副歌误匹配；
                        // 若当前处于冻结保持态，仍限制切片不得倒溯至冻结前音频
                        let target_len = self
                            .cfg
                            .seek_verify_clip_secs
                            .min(self.cfg.max_clip_secs)
                            .max(resync_clip_secs);
                        let fast = is_mic && !ended_now && self.current.as_ref().is_some_and(|cur| {
                            cur.transition_at.is_some_and(|edge|
                                now.saturating_duration_since(edge).as_secs_f64() <= target_len)
                        });
                        let min_needed = if fast || (is_mic && ps.quick_forward && !ended_now) {
                            first_clip_secs + ps.spacing(self.cfg.hint_check_spacing_secs)
                        } else {
                            resync_clip_secs.max(first_clip_secs)
                        }.min(target_len);
                        let usable = if ended_now {
                            let since_frozen = self
                                .current
                                .as_ref()
                                .and_then(|c| c.frozen_since)
                                .map_or(active_for, |fs| {
                                    now.saturating_duration_since(fs).as_secs_f64()
                                });
                            (if !quiet { fresh } else { active_for }).min(since_frozen)
                        } else if is_mic && (ps.quick_forward || audible_seek) && reading.is_active {
                            // 有声弱段会重置相对音量计时，已验证的连续声音仍可用来核对候选。
                            let limit = if self.current.as_ref().is_some_and(|c|
                                c.last_timbre_check.is_some_and(|(t, _)| t <= self.last_check && t >= self.fresh_from)
                                && c.advanced_at == Some(self.last_check)) {
                                target_len
                            } else { now.saturating_duration_since(self.fresh_from).as_secs_f64() };
                            fresh.max(active_for.min(limit))
                        } else {
                            fresh
                        };
                        (
                            since_last >= spacing && (!ended_now || reading.is_active),
                            usable
                                .min(self.cfg.max_clip_secs)
                                .max(min_needed)
                                .min(target_len.max(min_needed)),
                            min_needed,
                            usable,
                            true,
                        )
                    } else if needs_verify
                        && !self.confirm_requested
                        && verify_elapsed >= self.cfg.initial_verify_delay_secs
                    {
                        let target_len = self
                            .cfg
                            .initial_verify_clip_secs
                            .min(self.cfg.max_clip_secs);
                        (
                            since_last >= self.cfg.min_check_spacing_secs,
                            target_len,
                            target_len,
                            fresh,
                            false,
                        )
                    } else if ended_now {
                        // 冻结保持期间：声音恢复或处于低音量新歌（reading.is_active 但仍低于旧基线）时按节奏轮询检测；
                        // 严格限制切片不倒溯至停播前（frozen_since），避免把旧歌残音误识别为自动续播
                        let verifying_switch = self.pending_switch.is_some() && self.confirm_requested;
                        let spacing = if verifying_switch || (self.switch_hint && !quiet) {
                            self.cfg.hint_check_spacing_secs
                        } else if misses > 3 {
                            self.cfg.max_hold_poll_interval_secs
                        } else if !quiet {
                            self.cfg
                                .ended_poll_interval_secs
                                .min(self.cfg.min_check_spacing_secs)
                        } else {
                            self.cfg.ended_poll_interval_secs
                        };
                        let since_frozen = self
                            .current
                            .as_ref()
                            .and_then(|c| c.frozen_since)
                            .map_or(active_for, |fs| {
                                now.saturating_duration_since(fs).as_secs_f64()
                            });
                        let mut usable = (if !quiet { fresh } else { active_for }).min(since_frozen);
                        if verifying_switch {
                            // 轻音新歌会低于旧基线，按连续有效采音和上次切片末尾截取独立样本。
                            usable = usable.min(now.saturating_duration_since(self.fresh_from).as_secs_f64());
                        }
                        let cap = if !quiet {
                            self.cfg.max_clip_secs
                        } else {
                            resync_clip_secs.max(first_clip_secs)
                        };
                        let target_len = usable.min(cap).max(first_clip_secs);
                        (
                            since_last >= spacing && reading.is_active,
                            target_len,
                            first_clip_secs,
                            usable,
                            verifying_switch || self.switch_hint || misses < 3,
                        )
                    } else if self.confirm_requested && self.switch_hint {
                        // 刚经历静音或音量骤降间隙：用间隙之后的完整新歌切片尽快确认是否已换歌
                        // 仅有相对音量下降时保留首轮长片段，绝对静音后仍快速切歌。
                        let volume_only = needs_verify && is_mic && intro_age.is_none() && self.pending_switch.is_none()
                            && self.current.as_ref().is_some_and(|c| c.transition_at != Some(self.fresh_from));
                        let min_needed = if volume_only {
                            let interval = self.cfg.resync_interval_secs.min(5.5);
                            keep_regular = Some(self.fresh_from + Duration::from_secs_f64(first_clip_secs + interval));
                            resync_clip_secs
                        } else {
                            first_clip_secs.min(quick_confirm_clip_secs)
                        };
                        let target_len = fresh.min(self.cfg.max_clip_secs).max(min_needed);
                        (
                            since_last >= self.cfg.hint_check_spacing_secs,
                            target_len,
                            min_needed,
                            fresh,
                            !weak_switch,
                        )
                    } else if self.confirm_requested {
                        let retry_longer = misses >= 1
                            && self.pending_switch.is_none()
                            && !self.switch_hint;
                        let recent_edge = self.current.as_ref().and_then(|c| c.transition_at)
                            .is_some_and(|at| now.saturating_duration_since(at).as_secs_f64() <= resync_clip_secs);
                        let spacing = if self.pending_switch.is_some() || (recent_edge && !retry_longer) {
                            self.cfg.hint_check_spacing_secs
                        } else {
                            self.cfg.min_check_spacing_secs
                        };
                        let min_needed = if self.pending_switch.is_some() {
                            first_clip_secs.min(quick_confirm_clip_secs)
                        } else if retry_longer {
                            resync_clip_secs
                        } else {
                            quick_confirm_clip_secs
                        };
                        let target_len = if self.pending_switch.is_some() {
                            fresh.min(resync_clip_secs).max(min_needed)
                        } else if retry_longer {
                            // 常规长切片纠偏首次未命中时延长切片（而非缩回短切片），避免轻柔段落二次未命中误冻结
                            fresh
                                .min(self.cfg.seek_verify_clip_secs)
                                .max(resync_clip_secs)
                        } else {
                            quick_confirm_clip_secs
                        };
                        let regular = self.current.as_ref().is_some_and(|c|
                            recent_edge && c.last_timbre_check.is_some_and(|(at, _)| at > self.last_check));
                        (since_last >= spacing, target_len, min_needed, fresh, !regular && (!is_mic || misses < 2 || self.pending_switch.is_some()))
                    } else {
                        let interval = if self.smtc_holds_timeline() {
                            self.cfg.smtc_resync_interval_secs
                        } else if is_mic {
                            // 没有播放器进度时，即使音量平稳也需要定期检查同曲快进。
                            // 若上次网易云检查跨越第二次音量变化，提早一次常规复核。
                            let overlapped = netease_timing && self.current.as_ref()
                                .and_then(|c| c.transition_at).is_some_and(|t| t > self.fresh_from && t < self.last_check
                                    && self.last_check.duration_since(t).as_secs_f64() < first_clip_secs);
                            let regular = self.cfg.resync_interval_secs.min(5.5);
                            let stable = !self.switch_hint && misses == 0 && self.current.as_ref().is_some_and(|c|
                                c.advanced_at.is_some_and(|at| now.saturating_duration_since(at).as_secs_f64() < 3. * regular)
                                    && c.transition_at.is_none_or(|t| t < self.last_check));
                            if overlapped {
                                regular.min(self.cfg.min_check_spacing_secs)
                            } else if stable {
                                // 提前检查后仍在原位置，平稳播放的两次检查平分已提前的时间。
                                let tick = self.cfg.tick_interval.as_secs_f64().max(0.001);
                                let early = self.cfg.min_check_spacing_secs + self.cfg.hint_check_spacing_secs;
                                let saved = ((regular / tick).ceil() - (early / tick).ceil()).max(0.);
                                let first = self.current.as_ref().and_then(|c| c.advanced_at) == Some(self.last_check);
                                let half = if first { (saved * 0.5).ceil() } else { (saved * 0.5).floor() };
                                (regular + half * tick).min(self.cfg.resync_interval_secs)
                            } else { regular }
                        } else {
                            self.cfg.resync_interval_secs
                        };
                        (
                            since_last >= interval || (is_mic && !follows_player
                                && since_last >= self.cfg.min_check_spacing_secs
                                && self.current.as_ref().and_then(|c| c.next_regular).is_some_and(|at| now >= at)),
                            resync_clip_secs,
                            resync_clip_secs,
                            fresh,
                            false,
                        )
                    };

                    if should_check
                        && avail_fresh >= min_fresh
                        && self.spawn_recognition(RecPurpose::Resync, clip_len, now, false, urgent)
                    {
                        if let Some(cur) = self.current.as_mut() {
                            cur.dip_check = (continuous && quiet).then_some(now);
                            if shifted || mixed_revisit || weak_switch || (is_mic && !urgent && since_last < self.cfg.resync_interval_secs.min(5.5)
                                && cur.next_regular.is_some_and(|due| now >= due)
                                && !needs_verify && (!self.confirm_requested || due)) {
                                cur.advanced_at = Some(now);
                            }
                            // 请求发出后，持续变化的声音会覆盖片段内的转折。此处按采样时刻保存判断。
                            let after_seek = cur.confirmed_at.is_some_and(|at| {
                                let elapsed = now.saturating_duration_since(at).as_secs_f64();
                                elapsed >= 2. * resync_clip_secs && elapsed < 3. * resync_clip_secs
                            });
                            let mixed = is_mic && !follows_player && (!needs_verify || (self.recent_rec_at.len() >= 3 && cur.last_timbre_check.is_some_and(|(t,_)|
                                    t.saturating_duration_since(cur.adopted_at).as_secs_f64() >= self.cfg.initial_verify_delay_secs)
                                && cur.transition_at.is_some_and(|t| now.saturating_duration_since(t).as_secs_f64() < resync_clip_secs)))
                                && !ended_now && !self.switch_hint
                                && cur.pending_seek.is_none() && misses == 0
                                && now.saturating_duration_since(cur.adopted_at).as_secs_f64()
                                    >= self.cfg.initial_verify_delay_secs + first_clip_secs
                                && cur.possible_cut.is_some_and(|at| now.saturating_duration_since(at).as_secs_f64() < first_clip_secs)
                                && (after_seek || (cur.advanced_at.is_none_or(|at| now.saturating_duration_since(at).as_secs() >= 60)
                                    && cur.confirmed_at.is_none_or(|at| now.saturating_duration_since(at).as_secs_f64()
                                        >= 2. * self.cfg.resync_interval_secs.min(5.5))
                                    && (self.cfg.rate_budget_per_min == 0
                                        || self.recent_rec_at.len() + 4 < self.cfg.rate_budget_per_min
                                        || (cur.confirmed_at.is_none()
                                            && now.saturating_duration_since(cur.adopted_at).as_secs() >= 60
                                            && cur.possible_cut.is_some_and(|at| (self.cfg.tick_interval * 2..Duration::from_secs_f64(self.cfg.hint_check_spacing_secs)).contains(&now.saturating_duration_since(at)))
                                            && self.recent_rec_at.len() + 3 <= self.cfg.rate_budget_per_min
                                            && self.recent_rec_at.front().is_some_and(|t| now.saturating_duration_since(*t).as_secs_f64() + resync_clip_secs >= 60.)))));
                            let early = if after_seek {
                                resync_clip_secs + self.cfg.tick_interval.as_secs_f64()
                            } else { self.cfg.min_check_spacing_secs + self.cfg.hint_check_spacing_secs };
                            cur.next_regular = keep_regular.or_else(|| mixed.then(|| now + Duration::from_secs_f64(early)));
                        }
                        self.confirm_requested = false;
                        self.state = EngineState::Resyncing;
                    }
                }
            }
        }
    }

    fn allow_recognition_budget(&mut self, now: Instant, urgent: bool) -> bool {
        let max_per_min = self.cfg.rate_budget_per_min;
        if max_per_min == 0 {
            return true;
        }
        while let Some(&front) = self.recent_rec_at.front() {
            if now.saturating_duration_since(front) >= Duration::from_secs(60) {
                self.recent_rec_at.pop_front();
            } else {
                break;
            }
        }
        let limit = if urgent {
            max_per_min
        } else if self.source.is_microphone() || self.mode == CaptureMode::Microphone {
            // 保留两次紧急请求用于复核或切歌，所有请求共用原有的滚动上限。
            max_per_min.saturating_sub(2).max(1)
        } else {
            ((max_per_min * 6) / 10).max(6).min(max_per_min)
        };
        if self.recent_rec_at.len() >= limit {
            let cooldown_until = self
                .recent_rec_at
                .front()
                .map(|&oldest| oldest + Duration::from_secs(60))
                .unwrap_or_else(|| now + Duration::from_secs(2))
                .min(now + Duration::from_secs(5));
            // 未送出的请求不重置校准周期，冷却结束后即可重新检查。
            self.next_attempt = self.next_attempt.max(cooldown_until);
            log::info!(
                "[REC] 频控预算保护跳过识曲 (60s内已发={}, 限额={}, urgent={})",
                self.recent_rec_at.len(),
                limit,
                urgent
            );
            return false;
        }
        self.recent_rec_at.push_back(now);
        true
    }

    fn cancel_recognition(&mut self) {
        self.generation = self.generation.wrapping_add(1);
        self.last_clip_tail = None;
        if let Some(task) = self.recognition_task.take() { task.abort(); }
        self.in_flight = false;
        if self.state == EngineState::Resyncing { self.state = EngineState::Synced; }
        if self.state == EngineState::Recognizing { self.state = EngineState::Listening; }
    }

    fn desired_route(&self, purpose: RecPurpose, quiet_probe: bool) -> Route {
        if !self.netease_enabled { return Route::Primary; }
        if let Some(p) = self.pending_switch.as_ref().filter(|p| p.disputed) {
            if needs_edition_check(&p.track) { return Route::Both; }
            return if p.track.provider == "netease" { Route::Netease } else { Route::Primary };
        }
        if purpose == RecPurpose::Initial { return Route::Both; }
        let Some(cur) = &self.current else { return Route::Both; };
        if cur.track.provider == "smtc" || self.smtc_holds_timeline() { return Route::Primary; }
        if !quiet_probe && cur.pending_seek.is_none() && (self.switch_hint || cur.resync_misses >= 2
            || self.pending_switch.is_some() || cur.ended_at_tail) {
            return Route::Both;
        }
        if cur.track.provider == "netease" { Route::Netease } else { Route::Primary }
    }

    fn spawn_recognition(
        &mut self,
        purpose: RecPurpose,
        secs: f64,
        now: Instant,
        quiet_probe: bool,
        urgent: bool,
    ) -> bool {
        let desired = self.desired_route(purpose, quiet_probe);
        let Some(mut route) = self.recognizers.available(desired, self.netease_enabled, now) else {
            self.next_attempt = now + Duration::from_secs(1);
            return false;
        };
        let Some(mut clip) = self.source.latest(secs) else { return false; };
        let checking_rewind = clip.is_microphone && self.current.as_ref().is_some_and(|c|
            c.pending_seek.is_some_and(|p| (!c.frozen_hold || p.precise) && p.target_offset < c.clock.position(p.anchor_t)));
        if checking_rewind {
            // 采音中断后末尾时间可能跳过数秒，另外核查缓冲区实际新增的样本。
            if let Some(tail) = self.last_clip_tail.filter(|s| s.iter().any(|v| *v != s[0])) {
                let needed = (self.cfg.mic_first_clip_secs * audio_capture::SAMPLE_RATE as f64).round() as usize;
                if clip.samples.len() < needed || clip.samples[clip.samples.len().saturating_sub(needed + tail.len() - 1)..]
                    .windows(tail.len()).any(|part| part == tail)
                {
                    self.next_attempt = now + Duration::from_millis(250);
                    return false;
                }
            }
        }
        if self.pending_switch.as_ref().is_some_and(|p| p.disputed || clip.is_microphone) {
            // 使用采集末尾而非墙上时钟判断新片段，避免停采后再次验证同一段音频。
            let mut samples = (clip.end.saturating_duration_since(self.fresh_from).as_secs_f64()
                * audio_capture::SAMPLE_RATE as f64).round() as usize;
            // 暂停采集后首次写入会更新整段的结束时间，按重叠的末尾样本排除仍在缓冲区的旧音频。
            if let Some(tail) = self.last_clip_tail {
                if let Some(i) = clip.samples.windows(tail.len()).rposition(|part| part == tail) {
                    samples = samples.min(clip.samples.len() - i - tail.len());
                }
            }
            let min_secs = if clip.is_microphone { self.cfg.mic_first_clip_secs } else { self.cfg.first_clip_secs };
            if samples.min(clip.samples.len()) < (min_secs * audio_capture::SAMPLE_RATE as f64).round() as usize {
                return false;
            }
            if samples < clip.samples.len() {
                clip.samples.drain(..clip.samples.len() - samples);
                clip.start = self.fresh_from;
            }
        }
        if !self.allow_recognition_budget(now, urgent) {
            return false;
        }
        if route == Route::Both {
            self.extra_requests.retain(|t| now.saturating_duration_since(*t) < Duration::from_secs(60));
            if self.extra_requests.len() >= 4 {
                // 并发额度用尽时跟随待确认的录音。连续未命中时交替查询，仍然只发一次。
                let use_netease = self.pending_switch.as_ref().map_or_else(
                    || self.current.as_ref().is_some_and(|c|
                        (c.track.provider == "netease") != (c.resync_misses % 2 == 1)),
                    |p| p.track.provider == "netease");
                route = if use_netease { Route::Netease } else { Route::Primary };
            } else {
                self.extra_requests.push_back(now);
            }
        }
        self.last_clip_tail = if (self.netease_enabled || clip.is_microphone) && clip.samples.len() >= 16 {
            clip.samples[clip.samples.len() - 16..].try_into().ok()
        } else {
            None
        };
        if clip.is_microphone {
            let active = clip.samples.as_chunks::<1600>().0.iter()
                .filter(|s| audio_capture::rms(&s[..]) >= self.cfg.mic_silence_rms).count();
            log::info!("[REC] 有效片段约{:.1}s 请求={secs:.2}s 采集延迟={}ms 近期轮数={}",
                active as f32 * 0.1, now.saturating_duration_since(clip.end).as_millis(), self.recent_rec_at.len());
        }
        let clip = AudioClip::normalized(clip);
        let clip_dur = clip.duration_secs();
        let clip_rms = clip.rms();
        let raw_lvl = self.source.level();
        let raw_act = self.source.activity();
        log::info!(
            "[REC] 发起识曲 route={route:?} purpose={:?} quiet_probe={} urgent={} clip={:.2}s norm_rms={:.3} raw_rms={:.4} act={:.3} mic={}",
            purpose,
            quiet_probe,
            urgent,
            clip_dur,
            clip_rms,
            raw_lvl,
            raw_act,
            clip.is_microphone
        );
        self.in_flight = true;
        self.last_check = now;
        if let Some(c) = self.current.as_mut() { c.weak_frames = 0; }
        let rec = self.recognizers.clone();
        let tx = self.rec_tx.clone();
        let for_track = self.current.as_ref().map(|c| c.track.identity());
        self.generation = self.generation.wrapping_add(1);
        let generation = self.generation;
        let dual_enabled = self.netease_enabled;
        let pinned = self.current.as_ref()
            .filter(|cur| route == Route::Both && !cur.ended_at_tail)
            .and_then(|cur| {
                let id = cur.track.netease_id()?;
                let pos = cur.clock.position(self.secs(clip.end));
                let elapsed = cur.frozen_since.map_or(0., |from| clip.end.saturating_duration_since(from).as_secs_f64().min(10.));
                Some((id, pos + elapsed * cur.clock.base_rate()))
            });
        let task = tokio::spawn(async move {
            let clip_end = clip.end;
            let clip_secs = clip.duration_secs();
            let mut lyrics_candidate = None;
            let (result, disputed) = if dual_enabled {
                rec.recognize_with_candidate(route, &clip, pinned, &mut lyrics_candidate).await
            } else {
                (rec.recognize_primary(&clip).await, false)
            };
            match &result {
                Ok(Some(hit)) => {
                    log::info!("[REC] 来源={} 曲目编号={:?} 专辑={:?} 版本候选={:?}",
                        hit.track.provider, hit.track.provider_track_id, hit.track.album,
                        lyrics_candidate.as_ref().map(|t| (&t.title,&t.artist,&t.provider_track_id)));
                    log::info!(
                        "[REC] 命中 {} - {} offset={:.2}s rate={:.3} alts={} rtt={}ms",
                        hit.track.title,
                        hit.track.artist,
                        hit.offset_secs,
                        hit.rate,
                        hit.alternatives.len(),
                        hit.rtt_ms
                    );
                }
                Ok(None) => {
                    log::info!(
                        "[REC] 未命中 purpose={:?} quiet_probe={} clip={:.2}s",
                        purpose,
                        quiet_probe,
                        clip_secs
                    );
                }
                Err(err) => {
                    log::warn!("[REC] 识曲异常: {err}");
                }
            }
            let _ = tx.send(RecOutcome {
                lyrics_candidate,
                generation,
                disputed,
                purpose,
                quiet_probe,
                for_track,
                clip_end,
                clip_secs,
                result,
            });
        });
        self.recognition_task = Some(task.abort_handle());
        true
    }

    fn adopt(&mut self, rec: RecognitionResult, anchor_t: f64, now: Instant, clip_secs: f64,
        lyrics_candidate: Option<Track>) {
        self.cancel_recognition();
        let id = format!("{}:{}", self.generation, rec.track.identity());
        let track = rec.track.clone();
        let mut clock = SyncClock::new(rec.offset_secs, anchor_t);
        if (rec.rate - 1.0).abs() > 0.008 {
            clock.set_base_rate(rec.rate, anchor_t);
        }
        let needs_initial_verify =
            track.provider != "smtc" && clip_secs < self.cfg.verify_short_clip_below_secs;

        self.current = Some(ActiveTrack {
            track: track.clone(),
            clock,
            lyrics: None,
            lyrics_loading: true,
            lyrics_id: id.clone(),
            lyrics_song_id: None,
            lyrics_query_duration: track.duration_secs,
            recording_id: rec.alternatives.first().map(|a| a.id.clone()),
            smtc_offset: 0.0,
            resync_misses: 0,
            untimed: false,
            needs_initial_verify,
            adopted_at: now,
            frozen_hold: false,
            ended_at_tail: false,
            frozen_since: None,
            pending_seek: None,
            pending_drift: None,
            last_gap: None,
            alternate_since: None,
            timbre: Default::default(),
            levels: [(0., 0.); 21],
            level_at: None,
            dip_check: None,
            last_timbre_check: None,
            transition_at: None,
            next_regular: None,
            brief_gap: false,
            possible_cut: None,
            advanced_at: None,
            weak_frames: 0,
            reliable_t: anchor_t,
            disputed_jump: None,
            confirmed_at: None,
            translation_requested: false,
        });
        self.content_rev += 1;
        self.state = EngineState::Synced;
        self.playback_paused = false;
        self.last_check = now;
        self.confirm_requested = false;
        self.switch_hint = false;
        self.quiet_probe_at = None;
        self.silent_since = None;
        self.hard_silent_since = None;
        self.pending_switch = None;
        self.vad.rebase(self.source.level());
        self.not_found_hint = false;
        self.notice = None;
        self.last_rtt_ms = (rec.rtt_ms > 0).then_some(rec.rtt_ms);

        // 记入本地 SQLite 听歌历史
        if let Some(store) = &self.store {
            store.record_history(&NewHistoryEntry {
                title: track.title.clone(),
                artist: track.artist.clone(),
                album: track.album.clone(),
                cover_url: track.cover_url.clone(),
                duration_secs: track.duration_secs,
                source: track.provider.clone(),
            });
        }

        // 异步多源拉取歌词
        let svc = self.lyrics.clone();
        let tx = self.lyrics_tx.clone();
        let song_id = track.netease_id().or_else(|| {
            lyrics_candidate.as_ref().and_then(|other| corroborated_lyrics_id(&track, other))
        });
        let query = TrackQuery {
            title: track.title,
            artist: track.artist,
            album: track.album,
            duration_secs: track.duration_secs,
        };
        tokio::spawn(async move {
            let (actual_id, res) = svc.lookup_recording(&query, song_id).await;
            let _ = tx.send((id, actual_id, res));
        });
    }

    fn on_recognition(&mut self, outcome: RecOutcome, now: Instant) {
        if outcome.generation != self.generation { return; }
        self.recognition_task = None;
        self.in_flight = false;
        if self.monitoring_paused {
            return;
        }
        // 丢弃曲目重置前的过期音频结果
        if outcome.clip_end < self.fresh_from {
            if self.state == EngineState::Recognizing {
                self.state = EngineState::Listening;
            } else if self.state == EngineState::Resyncing {
                self.state = EngineState::Synced;
            }
            return;
        }

        let current_id = self.current.as_ref().map(|c| c.track.identity());
        if outcome.purpose == RecPurpose::Resync && outcome.for_track != current_id {
            return;
        }

        let anchor_t = self.secs(outcome.clip_end);

        match outcome.result {
            Ok(Some(mut rec)) => {
                self.notice = None;
                self.attempts = 0;
                self.not_found_hint = false;
                self.last_rtt_ms = Some(rec.rtt_ms);

                let mic_capture = self.source.is_microphone() || self.mode == CaptureMode::Microphone;
                // 两个来源已给出相同位置时，优先沿用仍在播放的录音编号。
                if let (Some(c), Some(other)) = (&self.current, &outcome.lyrics_candidate) {
                    let elapsed = c.frozen_since.map_or(0., |s| outcome.clip_end.saturating_duration_since(s).as_secs_f64());
                    if mic_capture && !outcome.disputed && !c.ended_at_tail
                        && (!c.frozen_hold || c.resync_misses >= 2)
                        && c.track.netease_id().is_some() && c.track.netease_id() == other.netease_id()
                        && matching_recording(&c.track, other)
                        && (c.clock.position(anchor_t) + elapsed * c.clock.base_rate() - rec.offset_secs).abs() <= 0.65
                    {
                        rec.track = c.track.clone();
                        rec.alternatives.clear();
                    }
                }
                let pinned_offset = self.current.as_ref().and_then(|c| {
                    if different_recording_id(&c.track, &rec.track) { return None; }
                    let rid = c.recording_id.as_ref()?;
                    let here = c.clock.position(anchor_t);
                    rec.alternatives
                        .iter()
                        .filter(|a| &a.id == rid)
                        .min_by(|a, b| {
                            (a.offset_secs - here)
                                .abs()
                                .total_cmp(&(b.offset_secs - here).abs())
                        })
                        .map(|a| a.offset_secs)
                });

                let same_song = self.current.as_ref().is_some_and(|c| {
                    pinned_offset.is_some()
                        || matching_recording(&c.track, &rec.track)
                        || c.continuing_edition(&rec, anchor_t)
                        || (c.track.provider == "smtc"
                            && smtc_matches_track(
                                &MediaSessionInfo {
                                    title: c.track.title.clone(),
                                    artist: c.track.artist.clone(),
                                    album: c.track.album.clone(),
                                    app_id: String::new(),
                                    duration_secs: c.track.duration_secs,
                                    position_secs: None,
                                    playing: None,
                                    sampled_at: now,
                                },
                                &rec.track,
                            ))
                });

                // 首次出现的明显变速版本可能只匹配到相似伴奏。用全新音频核对曲目与时间轴后再展示。
                let corroborated = !outcome.disputed && outcome.lyrics_candidate.as_ref()
                    .is_some_and(|other| corroborated_lyrics_id(&rec.track, other).is_some());
                let suspicious = (self.source.is_microphone() || self.mode == CaptureMode::Microphone)
                    && (rec.rate - 1.0).abs() >= 0.03
                    && rec.alternatives.len() <= 1;
                // 已核对过的录音若仍在原进度附近，偶发的同名翻唱不替换歌手和歌词。
                // 新歌开头、明确的停顿、不同语言或明显的新位置仍进入正常换歌判断。
                if mic_capture && !same_song && !suspicious && !corroborated && rec.offset_secs > 10.
                    && self.current.as_ref().is_some_and(|c| !c.frozen_hold && !c.ended_at_tail
                        && c.track.provider != "smtc" && c.reliable_t > self.secs(c.adopted_at)
                        && c.last_gap.is_none_or(|gap| self.secs(gap) < c.reliable_t)
                        && c.alternate_since.is_none_or(|t| now.saturating_duration_since(t).as_secs_f64() <= 15.)
                        && (c.clock.position(anchor_t) - rec.offset_secs).abs() <= 1.6
                        && !same_artist(&c.track.artist, &rec.track.artist)
                        && (c.edition_conflict(&rec.track)
                            || (c.track.netease_id().is_some() && rec.track.provider == "shazam"
                                && c.lyrics.as_ref().is_some_and(|l| !l.synced.is_empty())
                                && (c.clock.position(anchor_t) - rec.offset_secs).abs() <= 0.4
                                && !different_recording_id(&c.track, &rec.track)
                                && lyrics_provider::is_cross_script_artist_pair(&c.track.artist, &rec.track.artist)
                                && lyrics_provider::has_cjk(&c.track.title) != lyrics_provider::has_cjk(&rec.track.title)
                                && lyrics_provider::extract_version_tags(&c.track.title)
                                    == lyrics_provider::extract_version_tags(&rec.track.title)))
                        && outcome.lyrics_candidate.as_ref().is_none_or(|other|
                            !different_recording_id(&c.track, other))
                        && lyrics_provider::normalize::language(&c.track.title, c.track.album.as_deref())
                            == lyrics_provider::normalize::language(&rec.track.title, rec.track.album.as_deref()))
                {
                    self.pending_switch = None;
                    self.switch_hint = false;
                    self.confirm_requested = false;
                    self.state = EngineState::Synced;
                    if let Some(cur) = self.current.as_mut() {
                        cur.resync_misses = 0;
                        cur.pending_seek = None;
                        cur.pending_drift = None;
                        cur.alternate_since.get_or_insert(now);
                    }
                    log::info!("[SYNC] 录音与当前进度接近，保留已确认的歌词");
                    return;
                }
                let confirmed = self.pending_switch.as_ref().is_some_and(|p| {
                    let elapsed = anchor_t - p.anchor_t;
                    (!outcome.disputed || p.disputed) && matching_recording(&p.track, &rec.track)
                        && elapsed > 0.0 && elapsed <= 12.0
                        && (rec.offset_secs - p.first_offset - elapsed * p.rate).abs() <= 2.0
                });
                let verifying_variant = self.pending_switch.as_ref().is_some_and(|p| {
                    (p.rate - 1.0).abs() >= 0.03 && matching_recording(&p.track, &rec.track)
                });
                let disputed = outcome.disputed || self.pending_switch.as_ref()
                    .is_some_and(|p| p.disputed && matching_recording(&p.track, &rec.track));
                // 现场及混音录音可能与原版共享一段伴奏。单次命中先等全新音频，
                // 复核时仍让主来源参与，以保留原版的曲目信息。
                let verify_edition = !same_song
                    && (self.source.is_microphone() || self.mode == CaptureMode::Microphone)
                    && needs_edition_check(&rec.track);
                let verify_recording = !same_song && (suspicious || verifying_variant || verify_edition)
                    && !self.smtc.as_ref().is_some_and(|h| smtc_matches_track(h, &rec.track));
                if (disputed || verify_recording) && !confirmed {
                    log::info!("[REC] 等待独立片段复核 disputed={disputed} rate={:.3}", rec.rate);
                    if let Some(cur) = self.current.as_mut() {
                        cur.pending_seek = None;
                    }
                    self.pending_switch = Some(PendingSwitch {
                        alias: false,
                        disputed,
                        track: rec.track,
                        first_offset: rec.offset_secs,
                        anchor_t,
                        rate: rec.rate,
                    });
                    self.fresh_from = outcome.clip_end;
                    self.confirm_requested = true;
                    self.state = if self.current.is_some() { EngineState::Synced } else { EngineState::Listening };
                    return;
                }

                // 单次跨语言结果只延续原进度，下一次仍是新曲目时按正常换歌处理。
                let tentative_alias = !same_song && !confirmed && !suspicious
                    && self.current.as_ref().is_some_and(|c| c.localized_title(&rec, anchor_t, outcome.clip_end));
                if same_song || tentative_alias {
                    self.pending_switch = tentative_alias.then(|| PendingSwitch {
                        alias: true, disputed: false, track: rec.track.clone(), first_offset: rec.offset_secs,
                        anchor_t, rate: rec.rate,
                    });
                    if tentative_alias {
                        self.confirm_requested = true;
                        log::info!("[SYNC] 不同语言的曲目信息，保留歌词等待下一次核对");
                    }
                    self.switch_hint = false;
                    if outcome.quiet_probe {
                        // 停播探测命中原曲说明处于轻柔段落，校准慢基线并清除静音计时防止下一拍误判换歌
                        self.vad.rebase(self.source.level());
                        self.silent_since = None;
                        self.hard_silent_since = None;
                        self.quiet_probe_at = None;
                        self.sound_since.get_or_insert(now);
                    }
                    let mut chosen_offset = pinned_offset;
                    if let Some(cur) = self.current.as_mut() {
                        cur.resync_misses = 0;
                        cur.alternate_since = None;
                        let mic = self.mode == CaptureMode::Microphone || self.source.is_microphone();
                        let player_timed = cur.track.provider == "smtc";
                        let was_initial_verify = cur.needs_initial_verify;
                        cur.needs_initial_verify = false;
                        if cur.track.provider == "smtc" {
                            let mut upgraded = rec.track.clone();
                            upgraded.duration_secs =
                                upgraded.duration_secs.or(cur.track.duration_secs);
                            let here = cur.clock.position(anchor_t);
                            if let Some(best_alt) = rec.alternatives.iter().min_by(|a, b| {
                                (a.offset_secs - here)
                                    .abs()
                                    .total_cmp(&(b.offset_secs - here).abs())
                            }) {
                                cur.recording_id = Some(best_alt.id.clone());
                                chosen_offset = Some(best_alt.offset_secs);
                            }
                            cur.track = upgraded;
                            self.content_rev += 1;
                        }

                        if rec.track.provider != "netease" && (rec.rate - cur.clock.base_rate()).abs() > 0.01 {
                            cur.clock.set_base_rate(rec.rate, anchor_t);
                        }

                        // 同曲存在多个候选偏移（如 1:00 与 2:00 重复副歌）时，优先采纳最贴近当前预测位置的候选；
                        // 长时间暂停冻结（> 15s）不再用随时间膨胀的漂移窗口改写主匹配，防止续播时误选远端重复副歌
                        let predicted_here = cur.clock.position(anchor_t);
                        let seek_guard = self.cfg.seek_confirm_threshold_secs;
                        let dt_frozen = cur
                            .frozen_since
                            .map_or(0.0, |fs| now.saturating_duration_since(fs).as_secs_f64());
                        let expected_ref = if cur.frozen_hold && dt_frozen <= 15.0 {
                            predicted_here + dt_frozen * 0.5
                        } else {
                            predicted_here
                        };
                        if !rec.alternatives.is_empty() {
                            if let Some(nearest) = rec.alternatives.iter().min_by(|a, b| {
                                (a.offset_secs - expected_ref)
                                    .abs()
                                    .total_cmp(&(b.offset_secs - expected_ref).abs())
                            }) {
                                let cur_dist =
                                    chosen_offset.unwrap_or(rec.offset_secs) - expected_ref;
                                let near_dist = nearest.offset_secs - expected_ref;
                                let alt_window = if cur.frozen_hold && dt_frozen <= 15.0 {
                                    (dt_frozen + seek_guard.max(6.0)).min(22.0)
                                } else {
                                    seek_guard.max(4.0)
                                };
                                if near_dist.abs() <= alt_window
                                    && near_dist.abs() + 0.5 < cur_dist.abs()
                                {
                                    chosen_offset = Some(nearest.offset_secs);
                                    cur.recording_id = Some(nearest.id.clone());
                                }
                            }
                        }

                        let measured = chosen_offset.unwrap_or(rec.offset_secs);
                        log::info!(
                            "[SYNC] 预测={predicted_here:.2}s 采用={measured:.2}s 冻结={} 待复核={}",
                            cur.frozen_hold, cur.pending_seek.is_some()
                        );
                        let mut unfroze_now = false;
                        if cur.frozen_hold {
                            let total = cur
                                .track
                                .duration_secs
                                .or_else(|| cur.lyrics.as_ref().and_then(|l| l.duration_secs));
                            if total.is_none_or(|d| measured < d - 1.0) {
                                // 冻结态下禁止单次反向大跳、超窗大幅前跳或已播完曲目单次跳回前段：
                                // 必须经过第二次长切片吻合复核（如用户真的单曲循环/大幅拖进度）才解除冻结
                                let backward_jump =
                                    seek_guard > 0.0 && measured < predicted_here - seek_guard.max(4.0);
                                let forward_slack = dt_frozen.min(20.0) + seek_guard.max(6.0);
                                let impossible_forward =
                                    seek_guard > 0.0 && measured > predicted_here + forward_slack;
                                let need_frozen_confirm =
                                    seek_guard > 0.0 && (cur.ended_at_tail || backward_jump || impossible_forward);

                                let allow_unfreeze = if !need_frozen_confirm {
                                    true
                                } else {
                                    let repeated = mic && !cur.ended_at_tail && cur.repeated_line(predicted_here, measured);
                                    // 短暂停后两家同时认出同一录音和位置，仍需完整的新音频复核一次。
                                    let same_position = corroborated || (!outcome.disputed
                                        && cur.track.provider == rec.track.provider && rec.track.provider == "shazam"
                                        && cur.track.provider_track_id.is_some() && cur.track.provider_track_id == rec.track.provider_track_id
                                        && outcome.lyrics_candidate.as_ref().is_some_and(|other|
                                            other.netease_id().is_some() && !different_recording_id(&rec.track, other)
                                            && !rec.track.title.is_empty() && normalize_basic(&rec.track.title) == normalize_basic(&other.title)
                                            && lyrics_provider::is_cross_script_artist_pair(&rec.track.artist, &other.artist)
                                            && lyrics_provider::extract_version_tags(&rec.track.title)
                                                == lyrics_provider::extract_version_tags(&other.title)));
                                    let agreed_rewind = mic && backward_jump && !repeated && !cur.ended_at_tail
                                        && dt_frozen <= 15. && cur.last_gap.is_some_and(|gap|
                                            cur.frozen_since.is_some_and(|s| gap >= s) && outcome.clip_end >= gap)
                                        && cur.disputed_jump.is_none()
                                        && cur.pending_seek.map_or(same_position, |ps| ps.precise);
                                    let independent = !mic || !backward_jump || cur.ended_at_tail || agreed_rewind || !cur.needs_distinct_audio(
                                        anchor_t, measured - predicted_here - cur.frozen_since.map_or(0., |t|
                                            outcome.clip_end.saturating_duration_since(t).as_secs_f64()),
                                        self.cfg.mic_resync_clip_secs,
                                    );
                                    let fresh = !agreed_rewind || cur.pending_seek.is_some_and(|ps|
                                        anchor_t - ps.anchor_t >= self.cfg.mic_first_clip_secs
                                        && (measured - ps.target_offset - (anchor_t - ps.anchor_t) * cur.clock.base_rate()).abs() <= 0.35);
                                    let confirmed = independent && fresh && !repeated && cur.consistent_seek(
                                        anchor_t, measured, mic, self.cfg.hint_check_spacing_secs,
                                    );
                                    if confirmed {
                                        log::info!(
                                            "冻结态二次复核确认跳转 ({:+.1} s)，解除冻结同步",
                                            measured - predicted_here
                                        );
                                        true
                                    } else {
                                        log::info!(
                                            "冻结态拦截单次大幅跳变 ({:+.1} s, tail={})，保持当前歌词并发起长切片复核",
                                            measured - predicted_here,
                                            cur.ended_at_tail
                                        );
                                        cur.pending_seek = Some(PendingSeek {
                                            target_offset: measured,
                                            anchor_t,
                                            quick_forward: false,
                                            precise: agreed_rewind && (same_position || fresh),
                                        });
                                        self.confirm_requested = true;
                                        self.next_attempt = if agreed_rewind {
                                            outcome.clip_end.min(now) + Duration::from_secs_f64(self.cfg.mic_first_clip_secs)
                                        } else if independent {
                                            now + Duration::from_secs_f64(self.cfg.hint_check_spacing_secs)
                                        } else {
                                            outcome.clip_end.min(now) + Duration::from_secs_f64(self.cfg.mic_resync_clip_secs)
                                        };
                                        false
                                    }
                                };

                                if allow_unfreeze {
                                    cur.frozen_hold = false;
                                    cur.ended_at_tail = false;
                                    cur.frozen_since = None;
                                    cur.pending_seek = None;
                                    let rate = cur.clock.base_rate();
                                    cur.clock = SyncClock::new(measured, anchor_t);
                                    cur.clock.set_base_rate(rate, anchor_t);
                                    self.playback_paused = false;
                                    self.vad.rebase(self.source.level());
                                    self.silent_since = None;
                                    self.hard_silent_since = None;
                                    self.quiet_probe_at = None;
                                    self.sound_since.get_or_insert(now);
                                    cur.reliable_t = anchor_t;
                                    cur.disputed_jump = None;
                                    unfroze_now = true;
                                }
                            }
                        }
                        if let Some(h) = self
                            .smtc
                            .as_ref()
                            .filter(|h| smtc_matches_track(h, &cur.track))
                        {
                            if let Some(p) = h.position_at(outcome.clip_end) {
                                if cur.clock.base_rate() == 1.0 {
                                    let diff = measured - p;
                                    cur.smtc_offset = if diff.abs() > 0.5 { diff } else { 0.0 };
                                }
                            }
                        }

                        if !cur.frozen_hold && !unfroze_now {
                            let jump_err = (measured - predicted_here).abs();
                            // 麦克风的首轮长片段也可能命中另一段副歌。
                            let protect = mic && !player_timed;
                            let single_source = protect && rec.track.provider == "netease"
                                && cur.last_gap.is_none_or(|gap|
                                    outcome.clip_end.saturating_duration_since(gap).as_secs_f64() > self.cfg.seek_verify_clip_secs);
                            let recent_gap = protect && cur.last_gap.is_some_and(|g|
                                outcome.clip_end.saturating_duration_since(g).as_secs_f64() <= self.cfg.seek_verify_clip_secs);
                            let drift_limit = if single_source && seek_guard > 0. { seek_guard.max(5.) }
                                else if recent_gap { seek_guard.min(cur.clock.seek_threshold) } else { seek_guard };
                            let need_seek_guard = (protect || !was_initial_verify)
                                && seek_guard > 0.0 && jump_err > drift_limit;
                            if need_seek_guard {
                                cur.pending_drift = None;
                                let ambiguous = protect && cur.repeated_line(predicted_here, measured);
                                // 反向大跳时，两次高度重叠的长片段可能来自同一段副歌。
                                let rewind = protect && measured < predicted_here;
                                let fresh_recheck = !rewind || cur.pending_seek.is_some_and(|p|
                                    anchor_t - p.anchor_t >= self.cfg.mic_first_clip_secs);
                                // 首次回拖命中时仍在正常校准周期内，采集第二段的时间不计作失去定位。
                                // 只认可未冲突、未重复且两段位置严格连续的候选。
                                let unmarked_rewind = rewind && rec.track.provider == "netease" && !recent_gap
                                    && cur.lyrics.as_ref().is_none_or(|lyrics| lyrics.synced.is_empty());
                                let timely_rewind = rewind && fresh_recheck && !ambiguous && cur.disputed_jump.is_none()
                                    && cur.pending_seek.is_some_and(|p| p.precise && !p.quick_forward
                                        && (!unmarked_rewind || anchor_t - p.anchor_t >= self.cfg.mic_resync_clip_secs)
                                        && (self.cfg.mic_first_clip_secs..=self.cfg.seek_verify_clip_secs).contains(&(anchor_t - p.anchor_t))
                                        && (measured - p.target_offset - cur.clock.base_rate() * (anchor_t - p.anchor_t)).abs() <= 0.15)
                                    && rec.alternatives.iter().all(|a| (a.offset_secs - measured).abs() <= 0.4);
                                let disputed = protect && !timely_rewind && cur.needs_distinct_audio(
                                    anchor_t, measured - predicted_here, self.cfg.mic_resync_clip_secs,
                                );
                                let confirmed_seek = !disputed && !ambiguous && fresh_recheck && cur.consistent_seek(
                                    anchor_t, measured, protect, self.cfg.hint_check_spacing_secs,
                                );
                                if confirmed_seek {
                                    cur.pending_seek = None;
                                    cur.confirmed_at = Some(now);
                                    cur.reliable_t = anchor_t;
                                    cur.disputed_jump = None;
                                    cur.advanced_at = None;
                                    match cur.clock.observe(measured, anchor_t) {
                                        Correction::Smooth { error } => {
                                            log::debug!("复核后平滑融合: {:+.0} ms", error * 1000.0);
                                        }
                                        Correction::Step { error } => {
                                            log::info!("复核后步进校准: {:+.0} ms", error * 1000.0);
                                        }
                                        Correction::Seek { error } => {
                                            log::info!("二次复核确认进度跳转: {:+.1} s", error);
                                        }
                                    }
                                } else {
                                    log::info!(
                                        "拦截单次大幅跳变 ({:+.1} s)，发起长切片复核防止重复副歌误跳",
                                        measured - predicted_here
                                    );
                                    // 长片段或刚检测到转折后的单一前跳候选提前检查，第二次必须精确前进。
                                    // 重复歌词、不同位置候选、后退与冻结均保留较长等待。
                                    let pending = PendingSeek {
                                        target_offset: measured,
                                        anchor_t,
                                        precise: !disputed && !ambiguous && if rewind {
                                            rec.alternatives.iter().all(|a| (a.offset_secs - measured).abs() <= 0.4)
                                        } else {
                                            measured - predicted_here >= 8.
                                                && cur.last_gap.into_iter().chain(cur.last_timbre_check.map(|(t,_)| t))
                                                    .any(|event| (2.4..=4.5).contains(&outcome.clip_end.saturating_duration_since(event).as_secs_f64()))
                                        },
                                        quick_forward: protect && !ambiguous && measured > predicted_here
                                            && (outcome.clip_secs >= 4.5 || (outcome.clip_secs >= 2.65
                                                && cur.transition_at.is_some_and(|t| outcome.clip_end >= t
                                                    && outcome.clip_end.saturating_duration_since(t).as_secs_f64() <= 4.5
                                                    && outcome.clip_end.saturating_duration_since(self.fresh_from).as_secs_f64() >= 2.65)))
                                            && rec.alternatives.iter().all(|a| (a.offset_secs - measured).abs() <= 0.4),
                                    };
                                    cur.pending_seek = Some(pending);
                                    self.confirm_requested = true;
                                    let delay = if disputed {
                                        self.cfg.mic_resync_clip_secs
                                    } else if ambiguous {
                                        self.cfg.min_check_spacing_secs
                                    } else if unmarked_rewind && anchor_t - cur.reliable_t + self.cfg.mic_first_clip_secs
                                        >= 2. * self.cfg.mic_resync_clip_secs {
                                        self.cfg.mic_resync_clip_secs.max(self.cfg.mic_first_clip_secs)
                                    } else if rewind {
                                        self.cfg.mic_first_clip_secs.max(self.cfg.hint_check_spacing_secs)
                                    } else { pending.spacing(self.cfg.hint_check_spacing_secs) };
                                    // 下一片段在网络等待期间已经开始采集，按音频末尾安排复核。
                                    self.next_attempt = if protect {
                                        outcome.clip_end.min(now)
                                    } else { now } + Duration::from_secs_f64(delay);
                                    log::info!("[SYNC] 位置候选={measured:.2} 重句={ambiguous} 复核间隔={delay:.2}s");
                                }
                            } else {
                                cur.pending_seek = None;
                                // 复核仍在原进度，且取样结束时的音色突变已经平息，下一次常规检查可略微提前。
                                let span = self.cfg.mic_resync_clip_secs;
                                if protect && jump_err <= cur.clock.smooth_threshold && cur.next_regular.is_none()
                                    && !outcome.quiet_probe && !self.confirm_requested
                                    && cur.confirmed_at.is_some_and(|at| (self.cfg.resync_interval_secs.max(2. * span)..=60.)
                                        .contains(&self.last_check.saturating_duration_since(at).as_secs_f64()))
                                    && cur.possible_cut.is_some_and(|at| at <= self.last_check
                                        && self.last_check.duration_since(at) <= self.cfg.tick_interval * 2)
                                    && cur.advanced_at.is_none_or(|at| self.last_check.saturating_duration_since(at).as_secs_f64() >= 2. * span)
                                    && self.recent_rec_at.len() + 2 == self.cfg.rate_budget_per_min
                                    && self.recent_rec_at.front().is_some_and(|t|
                                        self.last_check.saturating_duration_since(*t).as_secs_f64() + span >= 60.)
                                {
                                    cur.next_regular = Some(self.last_check + Duration::from_secs_f64(span) + self.cfg.tick_interval);
                                }
                                let signed = measured - predicted_here;
                                if protect && jump_err > cur.clock.smooth_threshold
                                    && cur.defer_drift(signed, anchor_t, single_source, self.cfg.mic_first_clip_secs)
                                {
                                    if jump_err > 1. && !outcome.quiet_probe && !self.confirm_requested
                                        && (self.cfg.rate_budget_per_min == 0
                                            || self.recent_rec_at.len() + 2 < self.cfg.rate_budget_per_min) {
                                        let spacing = self.cfg.min_check_spacing_secs.max(self.cfg.mic_first_clip_secs);
                                        let due = self.last_check + Duration::from_secs_f64(spacing);
                                        cur.next_regular = Some(cur.next_regular.map_or(due, |t| t.min(due)));
                                    }
                                    log::info!("[SYNC] 暂缓位置偏差 {signed:+.3}s");
                                    self.state = EngineState::Synced;
                                    return;
                                }
                                cur.pending_drift = None;
                                cur.reliable_t = anchor_t;
                                cur.disputed_jump = None;
                                match cur.clock.observe(measured, anchor_t) {
                                    Correction::Smooth { error } => {
                                        log::debug!("静默纠偏平滑融合: {:+.0} ms", error * 1000.0);
                                    }
                                    Correction::Step { error } => {
                                        log::info!("静默纠偏步进校准: {:+.0} ms", error * 1000.0);
                                    }
                                    Correction::Seek { error } => {
                                        log::info!("检测到进度拖动: {:+.1} s", error);
                                    }
                                }
                            }
                        }
                    }
                    self.state = EngineState::Synced;
                    return;
                }

                // 换歌防抖确认（在 Resync 期间识别出不同曲目）
                if outcome.purpose == RecPurpose::Resync {
                    let smtc_matches_new = self
                        .smtc
                        .as_ref()
                        .is_some_and(|h| smtc_matches_track(h, &rec.track));
                    let smtc_matches_old = self.current.as_ref().is_some_and(|cur| {
                        self.smtc
                            .as_ref()
                            .is_some_and(|h| smtc_matches_track(h, &cur.track))
                    });

                    if smtc_matches_old && !smtc_matches_new {
                        self.state = EngineState::Synced;
                        return;
                    }

                    // 麦克风连续播放时，首轮复核命中另一首也要等一段新音频。
                    let mic = self.source.is_microphone() || self.mode == CaptureMode::Microphone;
                    let immediate_switch = self.current.as_ref().is_some_and(|cur| {
                        if mic && cur.edition_conflict(&rec.track) {
                            let localized = rec.track.provider == "shazam"
                                && lyrics_provider::is_cross_script_artist_pair(&cur.track.artist, &rec.track.artist)
                                && outcome.lyrics_candidate.as_ref().is_some_and(|other|
                                    same_artist(&cur.track.artist, &other.artist)
                                    && different_recording_id(&cur.track, other));
                            return localized && (cur.frozen_hold || self.switch_hint);
                        }
                        if mic {
                            // 长合集和旧歌常共享片段。若新歌位置仍贴着旧进度，保留一次独立复核。
                            if rec.offset_secs > 600. && cur.track.duration_secs.is_some_and(|d| d < 600.) {
                                return false;
                            }
                            let fresh_intro = cur.last_gap.is_some_and(|g| {
                                let age = outcome.clip_end.saturating_duration_since(g).as_secs_f64();
                                (self.cfg.mic_first_clip_secs..=self.cfg.mic_resync_clip_secs).contains(&age)
                                    && (age - rec.offset_secs).abs() <= 1.5
                            }) && rec.track.provider_track_id.is_some() && !outcome.quiet_probe
                                && (!same_artist(&cur.track.artist, &rec.track.artist)
                                    || (cur.track.provider == rec.track.provider && different_recording_id(&cur.track, &rec.track)
                                        && !rec.track.title.trim().is_empty() && normalize_basic(&rec.track.title) != normalize_basic(&cur.track.title)));
                            if (corroborated || fresh_intro) && rec.offset_secs <= 10. && !suspicious
                                && !disputed && !verify_recording && cur.clock.position(anchor_t) > 12. {
                                return true;
                            }
                            let elapsed = cur.frozen_since.map_or(0., |s|
                                outcome.clip_end.saturating_duration_since(s).as_secs_f64());
                            if !cur.ended_at_tail && !corroborated && rec.offset_secs > 10.
                                && (rec.track.netease_id().is_none() || cur.lyrics.is_some())
                                && (cur.clock.position(anchor_t) + elapsed * cur.clock.base_rate()
                                    - rec.offset_secs).abs() <= 1.6 {
                                return false;
                            }
                        }
                        cur.frozen_hold || (!mic && cur.needs_initial_verify)
                            || (self.switch_hint && (!mic || cur.transition_at == Some(self.fresh_from)
                                || (rec.track.netease_id().is_none()
                                    && (cur.track.netease_id().is_none() || !same_artist(&cur.track.artist, &rec.track.artist)))))
                    });

                    if !smtc_matches_new && !immediate_switch && !confirmed {
                        log::info!(
                            "检测到潜在换歌 ({} - {})，触发二次确认防抖",
                            rec.track.artist,
                            rec.track.title
                        );
                        // 第二次定位可能落到另一句，保留仍与原时钟相符的首个候选再核一次。
                        let retain_first = mic && self.pending_switch.as_ref().is_some_and(|p|
                            !p.disputed && !p.alias && matching_recording(&p.track, &rec.track)
                            && anchor_t > p.anchor_t && anchor_t - p.anchor_t <= self.cfg.mic_resync_clip_secs
                            && self.current.as_ref().is_some_and(|c| !c.frozen_hold && c.edition_conflict(&rec.track)
                                && (c.clock.position(p.anchor_t) - p.first_offset).abs() <= 1.6));
                        if !retain_first {
                            self.pending_switch = Some(PendingSwitch {
                                alias: false, disputed: false,
                                track: rec.track,
                                first_offset: rec.offset_secs,
                                anchor_t,
                                rate: rec.rate,
                            });
                        }
                        if mic {
                            self.fresh_from = outcome.clip_end;
                            if let Some(cur) = self.current.as_mut() {
                                cur.pending_seek = None;
                            }
                        }
                        self.confirm_requested = true;
                        self.next_attempt =
                            now + Duration::from_secs_f64(self.cfg.hint_check_spacing_secs);
                        self.state = EngineState::Synced;
                        return;
                    }
                }

                self.adopt(rec, anchor_t, now, outcome.clip_secs, outcome.lyrics_candidate);
            }
            Ok(None) | Err(_) => {
                let had_candidate = self.pending_switch.take().is_some();
                if outcome.result.is_ok() {
                    self.notice = None;
                } else if let Err(err) = &outcome.result {
                    log::warn!("识曲异常: {err}");
                    self.notice = Some(match err {
                        RecognizerError::RateLimited(_) => NOTICE_RATE_LIMITED.to_string(),
                        _ => NOTICE_OFFLINE.to_string(),
                    });
                }

                if matches!(outcome.result, Err(RecognizerError::RateLimited(_)))
                    && (!self.netease_enabled || self.recognizers.available(Route::Both, true, now).is_none()) {
                    self.next_attempt =
                        now + Duration::from_secs_f64(self.cfg.rate_limit_backoff_secs);
                    self.state = if self.current.is_some() {
                        EngineState::Synced
                    } else {
                        EngineState::Listening
                    };
                    return;
                }

                match outcome.purpose {
                    RecPurpose::Initial => {
                        if self.attempts < self.cfg.retry_delays_secs.len() {
                            let delay = self.cfg.retry_delays_secs[self.attempts];
                            self.attempts += 1;
                            self.next_attempt = now + Duration::from_secs_f64(delay);
                            if self.source.is_microphone() && !had_candidate && outcome.result.is_ok()
                                && self.attempts <= 2 && self.source.level() < self.cfg.mic_silence_rms * 2. {
                                let goal = if self.attempts == 1 { 4. } else { 6. };
                                let wait = (goal - outcome.clip_secs).max(0.);
                                self.next_attempt = self.next_attempt.max(outcome.clip_end + Duration::from_secs_f64(wait));
                            }
                        } else {
                            self.not_found_hint = true;
                            self.attempts = 0;
                            self.next_attempt =
                                now + Duration::from_secs_f64(self.cfg.not_found_cooldown_secs);
                        }
                        self.state = EngineState::Listening;
                    }
                    RecPurpose::Resync => {
                        let no_match = outcome.result.is_ok();
                        if self.smtc_holds_timeline() {
                            self.state = EngineState::Synced;
                            return;
                        }
                        let mut should_reidentify = false;
                        let hold_mode = self.cfg.hold_lyrics_until_next_track;
                        let now_t = self.secs(now);
                        let freeze_t = self.silent_since.map(|s| self.secs(s)).unwrap_or(now_t);
                        if let Some(cur) = self.current.as_mut() {
                            cur.needs_initial_verify = false;
                            if no_match {
                                cur.resync_misses += 1;
                            }
                            if !hold_mode {
                                if cur.resync_misses >= 2 {
                                    should_reidentify = true;
                                } else if no_match {
                                    self.confirm_requested = true;
                                    self.next_attempt = now
                                        + Duration::from_secs_f64(self.cfg.min_check_spacing_secs);
                                }
                            } else if cur.frozen_hold {
                                self.switch_hint = false;
                                let poll = if cur.resync_misses > 3 {
                                    self.cfg.max_hold_poll_interval_secs
                                } else {
                                    self.cfg.ended_poll_interval_secs
                                };
                                self.next_attempt = now + Duration::from_secs_f64(poll);
                            } else if no_match && outcome.quiet_probe {
                                let recovered = self.silent_since.is_none_or(|s| s > outcome.clip_end);
                                if self.quiet_probe_at.is_none() || recovered {
                                    // 一次声纹缺失不能区分轻音、环境噪声和停播。等待更长的实音再判断。
                                    cur.resync_misses = 0;
                                    log::info!("[SYNC] 短探测未命中，继续播放，已恢复={recovered}");
                                    if recovered {
                                        self.quiet_probe_at = None;
                                    } else {
                                        self.quiet_probe_at = Some(now);
                                    }
                                    self.next_attempt = now
                                        + Duration::from_secs_f64(self.cfg.hint_check_spacing_secs);
                                } else if self.vad.sustained_motion() && cur.resync_misses <= 2
                                    && self.hard_silent_since.is_none() && self.active_since.is_some() {
                                    self.next_attempt = now + Duration::from_secs_f64(self.cfg.mic_resync_clip_secs);
                                    log::info!("[SYNC] 弱段仍有连续声音变化，延长检查间隔");
                                } else {
                                    log::info!("麦克风停播探测未命中，冻结当前歌词与进度等待续播或切歌");
                                    cur.clock.pause(freeze_t);
                                    cur.frozen_hold = true;
                                    cur.ended_at_tail = false;
                                    cur.pending_seek = None;
                                    cur.frozen_since = Some(self.silent_since.unwrap_or(now));
                                    self.switch_hint = false;
                                }
                            } else if outcome.quiet_probe {
                                self.next_attempt = self.next_attempt.max(now + Duration::from_secs_f64(self.cfg.min_check_spacing_secs));
                            } else if no_match && cur.resync_misses >= 2
                                && (self.mode == CaptureMode::Microphone || self.source.is_microphone())
                                && cur.pending_seek.is_none() && self.silent_since.is_none()
                                && self.active_since.is_some_and(|s| now.saturating_duration_since(s)
                                    .as_secs_f64() >= self.cfg.mic_resync_clip_secs)
                                && ((!self.switch_hint && cur.resync_misses == 2)
                                    || (cur.resync_misses <= 4 && self.vad.sustained_motion()
                                        && (!self.switch_hint || (now_t - cur.reliable_t <= 25.
                                            && cur.last_gap.is_none_or(|gap| now.saturating_duration_since(gap)
                                                .as_secs_f64() > self.cfg.seek_verify_clip_secs)))))
                            {
                                // 持续变化的声音比单次音量起伏更可靠，改用较长片段再检查。
                                self.switch_hint = false;
                                self.confirm_requested = true;
                                let interval = if cur.resync_misses == 2 { self.cfg.ended_poll_interval_secs }
                                    else { self.cfg.mic_resync_clip_secs };
                                self.next_attempt = now + Duration::from_secs_f64(interval);
                            } else if no_match && cur.resync_misses >= 2 {
                                log::info!("连续识曲未命中，冻结当前歌词与进度等待续播或切歌");
                                cur.clock.pause(now_t);
                                cur.frozen_hold = true;
                                cur.ended_at_tail = false;
                                cur.pending_seek = None;
                                cur.frozen_since = Some(self.silent_since.unwrap_or(now));
                                self.switch_hint = false;
                            } else if no_match {
                                self.confirm_requested = true;
                                let spacing = if self.switch_hint {
                                    self.cfg.hint_check_spacing_secs
                                } else {
                                    self.cfg.min_check_spacing_secs
                                };
                                // 弱前奏未命中时，网络往返期间已经录到的声音也属于下一次的长片段。
                                let intro = self.switch_hint && cur.resync_misses == 1 && self.source.is_microphone()
                                    && cur.last_gap.is_some_and(|g| (self.cfg.mic_first_clip_secs..self.cfg.mic_resync_clip_secs)
                                        .contains(&outcome.clip_end.saturating_duration_since(g).as_secs_f64()));
                                let start = if intro { outcome.clip_end.min(now) } else { now };
                                self.next_attempt = start + Duration::from_secs_f64(spacing);
                            }
                        }
                        if should_reidentify {
                            log::info!("连续两次静默纠偏未命中，回退重新识曲");
                            self.reset_to_listen(now, false);
                        } else {
                            self.state = EngineState::Synced;
                        }
                    }
                }
            }
        }
    }

    fn on_lyrics(&mut self, id: String, song_id: Option<u64>, res: Result<Option<Lyrics>, LyricsError>) {
        let Some(cur) = self.current.as_mut() else {
            return;
        };
        if cur.lyrics_id != id {
            return;
        }
        cur.lyrics_loading = false;
        cur.lyrics_song_id = song_id;
        let mut spawn_translation: Option<(TrackQuery, Lyrics)> = None;
        match res {
            Ok(opt) => {
                cur.lyrics = opt.map(|mut l| {
                    if cur.track.duration_secs.is_none() {
                        cur.track.duration_secs = l.duration_secs;
                    }
                    if cur.untimed {
                        l.drop_timings();
                    }
                    let needs_words = self.lyrics.is_chinese_source_enabled()
                        && !l.has_word_timing && l.is_synced() && self.lyrics.store().is_some();
                    let needs_translation = self.lyrics.is_auto_translate_enabled()
                        && lyrics_provider::needs_foreign_translation(&l);
                    if !cur.translation_requested && (needs_translation || needs_words) {
                        cur.translation_requested = true;
                        spawn_translation = Some((
                            TrackQuery {
                                title: cur.track.title.clone(),
                                artist: cur.track.artist.clone(),
                                album: cur.track.album.clone(),
                                duration_secs: cur.lyrics_query_duration,
                            },
                            l.clone(),
                        ));
                    }
                    Arc::new(l)
                });
            }
            Err(err) => {
                log::warn!("获取歌词失败: {err}");
            }
        }
        self.content_rev += 1;

        if let Some((query, lyrics)) = spawn_translation {
            let song_id = cur.lyrics_song_id;
            let svc = self.lyrics.clone();
            let tx = self.lyrics_tx.clone();
            tokio::spawn(async move {
                let lyrics = if let Some(updated) = svc.refresh_word_times(&query, &lyrics, song_id).await {
                    let _ = tx.send((id.clone(), song_id, Ok(Some(updated.clone()))));
                    updated
                } else { lyrics };
                if let Some(updated) = svc.translate_recording(&query, &lyrics, song_id).await {
                    let _ = tx.send((id, song_id, Ok(Some(updated))));
                }
            });
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use async_trait::async_trait;
    use lyrics_provider::{parse_lrc, LyricsProvider};
    use recognizer::Recognizer;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::Mutex;

    struct MockSource {
        active: AtomicBool,
        microphone: AtomicBool,
        level: Mutex<f32>,
        activity: Mutex<f32>,
        device_id: Mutex<String>,
    }

    impl MockSource {
        fn new() -> Self {
            Self {
                active: AtomicBool::new(false),
                microphone: AtomicBool::new(false),
                level: Mutex::new(0.0),
                activity: Mutex::new(0.0),
                device_id: Mutex::new("speaker-1".to_string()),
            }
        }
        fn new_mic() -> Self {
            let s = Self::new();
            s.microphone.store(true, Ordering::SeqCst);
            *s.device_id.lock().unwrap() = "mobile-mic".to_string();
            s
        }
        fn set_playing(&self, playing: bool) {
            self.active.store(playing, Ordering::SeqCst);
            *self.level.lock().unwrap() = if playing { 0.15 } else { 0.0 };
            *self.activity.lock().unwrap() = if playing { 0.18 } else { 0.0 };
        }
        fn set_signal(&self, level: f32, activity: f32) {
            self.active.store(level > 0.0 && activity > 0.0, Ordering::SeqCst);
            *self.level.lock().unwrap() = level;
            *self.activity.lock().unwrap() = activity;
        }
    }

    impl AudioSource for MockSource {
        fn latest(&self, secs: f64) -> Option<AudioClip> {
            let n = (secs * 16_000.0).max(160.0) as usize;
            let amp = *self.level.lock().unwrap();
            let samples: Vec<f32> = (0..n)
                .map(|i| (i as f32 * 0.2).sin() * amp)
                .collect();
            let now = Instant::now();
            Some(AudioClip {
                samples,
                start: now - Duration::from_secs_f64(secs),
                end: now,
                device_id: self.active_device_id(),
                is_microphone: self.microphone.load(Ordering::SeqCst),
            })
        }

        fn level(&self) -> f32 {
            *self.level.lock().unwrap()
        }

        fn activity(&self) -> f32 {
            *self.activity.lock().unwrap()
        }

        fn is_microphone(&self) -> bool {
            self.microphone.load(Ordering::SeqCst)
        }

        fn active_device_id(&self) -> String {
            self.device_id.lock().unwrap().clone()
        }
    }

    struct MockRecognizer {
        current_song: Mutex<Option<(String, String, f64, f64)>>,
        offset_bias: Mutex<f64>,
    }

    #[async_trait]
    impl Recognizer for MockRecognizer {
        fn id(&self) -> &'static str {
            "mock"
        }

        async fn recognize(
            &self,
            clip: &AudioClip,
        ) -> Result<Option<RecognitionResult>, RecognizerError> {
            let _ = clip;
            let guard = self.current_song.lock().unwrap().clone();
            let bias = *self.offset_bias.lock().unwrap();
            let Some((title, artist, base_offset, duration)) = guard else {
                return Ok(None);
            };
            Ok(Some(RecognitionResult {
                track: Track {
                    title,
                    artist,
                    album: None,
                    duration_secs: Some(duration),
                    isrc: None,
                    cover_url: None,
                    provider: "mock".to_string(),
                    provider_track_id: None,
                },
                offset_secs: base_offset + bias,
                rate: 1.0,
                alternatives: Vec::new(),
                rtt_ms: 45,
            }))
        }
    }

    struct MockLyrics;

    #[async_trait]
    impl LyricsProvider for MockLyrics {
        fn id(&self) -> &'static str {
            "mock"
        }
        async fn fetch(&self, query: &TrackQuery) -> Result<Option<Lyrics>, LyricsError> {
            let mut l = Lyrics {
                synced: parse_lrc(&format!("[00:10.00]{} 第一句\n[00:25.00]{} 第二句", query.title, query.title)),
                duration_secs: query.duration_secs,
                source: "mock".into(),
                ..Default::default()
            };
            l.recompute_flags();
            Ok(Some(l))
        }
    }

    fn fast_cfg() -> EngineConfig {
        EngineConfig {
            first_clip_secs: 0.08,
            mic_first_clip_secs: 0.08,
            max_clip_secs: 0.2,
            retry_delays_secs: vec![0.05],
            not_found_cooldown_secs: 0.2,
            resync_interval_secs: 0.15,
            smtc_resync_interval_secs: 0.5,
            resync_clip_secs: 0.05,
            mic_resync_clip_secs: 0.05,
            quick_confirm_clip_secs: 0.05,
            mic_quick_confirm_clip_secs: 0.05,
            gap_trigger_secs: 0.05,
            min_check_spacing_secs: 0.05,
            verify_short_clip_below_secs: 0.0,
            initial_verify_delay_secs: 0.1,
            initial_verify_clip_secs: 0.1,
            quiet_probe_wait_secs: 0.08,
            seek_confirm_threshold_secs: 4.0,
            seek_verify_clip_secs: 0.12,
            hold_lyrics_until_next_track: false,
            ended_poll_interval_secs: 0.08,
            max_hold_poll_interval_secs: 0.20,
            hint_check_spacing_secs: 0.03,
            mic_gap_trigger_secs: 0.05,
            pause_after_secs: 0.10,
            mic_hard_silence_secs: 0.10,
            mic_pause_after_secs: 0.12,
            rate_budget_per_min: 0,
            forget_after_secs: 0.25,
            tick_interval: Duration::from_millis(15),
            lead_secs: 0.0,
            output_latency_secs: 0.0,
            bluetooth_latency_secs: 0.2,
            ..EngineConfig::default()
        }
    }

    #[tokio::test]
    async fn full_fsm_lifecycle_idle_sync_resync_switch_and_stop_fallback() {
        let source = Arc::new(MockSource::new());
        let rec = Arc::new(MockRecognizer {
            current_song: Mutex::new(Some(("晴天".into(), "周杰伦".into(), 20.0, 260.0))),
            offset_bias: Mutex::new(0.0),
        });
        let store = Arc::new(LocalStore::open_in_memory().unwrap());
        let lyrics_svc = Arc::new(MultiSourceLyricsService::with_providers(
            Arc::new(MockLyrics),
            Arc::new(MockLyrics),
            Some(store.clone()),
            false,
        ));

        let engine = SyncEngine::new(
            fast_cfg(),
            CaptureMode::SystemLoopback,
            source.clone(),
            RecognizerChain {
                recognizers: vec![rec.clone()],
            },
            lyrics_svc,
            Some(store.clone()),
        );
        let (cmd_tx, cmd_rx) = mpsc::channel(16);
        let (snap_tx, snap_rx) = watch::channel(engine.snapshot(Instant::now()));
        let handle = tokio::spawn(engine.run(cmd_rx, snap_tx));

        // 1. 初始静音应保持 Idle
        tokio::time::sleep(Duration::from_millis(60)).await;
        assert_eq!(snap_rx.borrow().state, EngineState::Idle);

        // 2. 播放歌曲 A -> Listening -> Recognizing -> Synced
        source.set_playing(true);
        tokio::time::sleep(Duration::from_millis(260)).await;
        {
            let s = snap_rx.borrow();
            assert!(matches!(s.state, EngineState::Synced | EngineState::Resyncing));
            assert_eq!(s.track.as_ref().unwrap().title, "晴天");
            assert!(s.lyrics.as_ref().is_some_and(|l| l.is_synced()));
        }

        // 3. 模拟发生 600ms 漂移 -> Resyncing 自动纠偏但不换歌
        *rec.offset_bias.lock().unwrap() = 0.65;
        tokio::time::sleep(Duration::from_millis(240)).await;
        assert_eq!(snap_rx.borrow().track.as_ref().unwrap().title, "晴天");

        // 4. 切换至歌曲 B -> 经防抖确认后自动平滑切歌并入库历史
        *rec.current_song.lock().unwrap() = Some(("稻香".into(), "周杰伦".into(), 12.0, 223.0));
        *rec.offset_bias.lock().unwrap() = 0.0;
        tokio::time::sleep(Duration::from_millis(450)).await;
        {
            let s = snap_rx.borrow();
            assert_eq!(s.track.as_ref().unwrap().title, "稻香");
            let history = store.list_history(10);
            assert!(history.iter().any(|h| h.title == "晴天"));
            assert!(history.iter().any(|h| h.title == "稻香"));
        }

        // 5. 手动调整设备偏移并验证持久化
        cmd_tx.send(EngineCommand::AdjustOffsetMs(100)).await.unwrap();
        tokio::time::sleep(Duration::from_millis(50)).await;
        assert_eq!(snap_rx.borrow().manual_offset_ms, 100);
        assert_eq!(store.get_device_offset_ms("speaker-1"), 100);

        // 6. 音乐停止超时 -> 自动暂停并回退至 Idle
        source.set_playing(false);
        tokio::time::sleep(Duration::from_millis(420)).await;
        {
            let s = snap_rx.borrow();
            assert_eq!(s.state, EngineState::Idle);
            assert!(s.track.is_none());
        }

        cmd_tx.send(EngineCommand::Shutdown).await.unwrap();
        handle.await.unwrap();
    }

    #[tokio::test]
    async fn switches_offset_per_audio_device_and_handles_track_end() {
        let source = Arc::new(MockSource::new());
        let rec = Arc::new(MockRecognizer {
            // 歌曲当前在 9.95s，总时长 10.0s，很快将播完并触发自动结束重置
            current_song: Mutex::new(Some(("短曲测试".into(), "歌手甲".into(), 9.95, 10.0))),
            offset_bias: Mutex::new(0.0),
        });
        let store = Arc::new(LocalStore::open_in_memory().unwrap());
        store.set_device_offset_ms("bt-earbuds", "AirPods", 250);
        store.set_device_offset_ms("speaker-1", "扬声器", -100);

        let lyrics_svc = Arc::new(MultiSourceLyricsService::with_providers(
            Arc::new(MockLyrics),
            Arc::new(MockLyrics),
            Some(store.clone()),
            false,
        ));

        let engine = SyncEngine::new(
            fast_cfg(),
            CaptureMode::SystemLoopback,
            source.clone(),
            RecognizerChain {
                recognizers: vec![rec.clone()],
            },
            lyrics_svc,
            Some(store.clone()),
        );
        let (cmd_tx, cmd_rx) = mpsc::channel(16);
        let (snap_tx, snap_rx) = watch::channel(engine.snapshot(Instant::now()));
        let handle = tokio::spawn(engine.run(cmd_rx, snap_tx));

        assert_eq!(snap_rx.borrow().manual_offset_ms, -100);

        // 切换至蓝牙输出设备后自动加载蓝牙设备的 +250ms 偏移
        *source.device_id.lock().unwrap() = "bt-earbuds".to_string();
        tokio::time::sleep(Duration::from_millis(60)).await;
        assert_eq!(snap_rx.borrow().manual_offset_ms, 250);

        // 播放短曲，超过总时长 + 1.5s 后应自动重置并准备识别下一首
        source.set_playing(true);
        tokio::time::sleep(Duration::from_millis(200)).await;
        assert_eq!(snap_rx.borrow().track.as_ref().unwrap().title, "短曲测试");

        // 切至新曲（模拟下一首即将播放），等待原曲播完超时自动重置并识别到新曲
        *rec.current_song.lock().unwrap() = Some(("下一首歌".into(), "歌手乙".into(), 5.0, 200.0));
        tokio::time::sleep(Duration::from_millis(1850)).await;
        assert_eq!(snap_rx.borrow().track.as_ref().unwrap().title, "下一首歌");

        // 验证手动暂停监听切入 Idle，停止采集源时保留当前曲目与蓝牙设备偏移，恢复后无缝续接
        cmd_tx.send(EngineCommand::SetMonitoringPaused(true)).await.unwrap();
        cmd_tx
            .send(EngineCommand::SetCapture {
                mode: CaptureMode::SystemLoopback,
                source: Arc::new(audio_capture::NoAudio),
                preserve_track: true,
            })
            .await
            .unwrap();
        tokio::time::sleep(Duration::from_millis(60)).await;
        {
            let snap = snap_rx.borrow();
            assert_eq!(snap.state, EngineState::Idle);
            assert!(snap.monitoring_paused);
            assert_eq!(snap.track.as_ref().unwrap().title, "下一首歌");
            assert_eq!(snap.manual_offset_ms, 250);
        }

        cmd_tx
            .send(EngineCommand::SetCapture {
                mode: CaptureMode::SystemLoopback,
                source: source.clone(),
                preserve_track: true,
            })
            .await
            .unwrap();
        cmd_tx.send(EngineCommand::SetMonitoringPaused(false)).await.unwrap();
        tokio::time::sleep(Duration::from_millis(60)).await;
        {
            let snap = snap_rx.borrow();
            assert!(!snap.monitoring_paused);
            assert_eq!(snap.track.as_ref().unwrap().title, "下一首歌");
            assert_eq!(snap.manual_offset_ms, 250);
        }

        cmd_tx.send(EngineCommand::Shutdown).await.unwrap();
        handle.await.unwrap();
    }

    #[tokio::test]
    async fn hold_mode_loopback_pauses_without_clearing_and_switches_quickly_to_next_song() {
        let source = Arc::new(MockSource::new());
        let rec = Arc::new(MockRecognizer {
            current_song: Mutex::new(Some(("晴天".into(), "周杰伦".into(), 20.0, 260.0))),
            offset_bias: Mutex::new(0.0),
        });
        let store = Arc::new(LocalStore::open_in_memory().unwrap());
        let lyrics_svc = Arc::new(MultiSourceLyricsService::with_providers(
            Arc::new(MockLyrics),
            Arc::new(MockLyrics),
            Some(store.clone()),
            false,
        ));

        let mut cfg = fast_cfg();
        cfg.hold_lyrics_until_next_track = true;

        let engine = SyncEngine::new(
            cfg,
            CaptureMode::SystemLoopback,
            source.clone(),
            RecognizerChain {
                recognizers: vec![rec.clone()],
            },
            lyrics_svc,
            Some(store.clone()),
        );
        let (cmd_tx, cmd_rx) = mpsc::channel(16);
        let (snap_tx, snap_rx) = watch::channel(engine.snapshot(Instant::now()));
        let handle = tokio::spawn(engine.run(cmd_rx, snap_tx));

        // 1. 识别到歌曲 A
        source.set_playing(true);
        tokio::time::sleep(Duration::from_millis(240)).await;
        {
            let s = snap_rx.borrow();
            assert_eq!(s.track.as_ref().unwrap().title, "晴天");
            assert!(!s.playback_paused);
        }

        // 2. 内录静音超过 pause_after 与 forget_after：进度立即冻结暂停，但保留当前歌词不清空
        source.set_playing(false);
        tokio::time::sleep(Duration::from_millis(380)).await;
        let frozen_pos = {
            let s = snap_rx.borrow();
            assert_eq!(s.track.as_ref().unwrap().title, "晴天");
            assert!(s.lyrics.is_some());
            assert!(s.playback_paused);
            assert_eq!(s.rate, 0.0);
            s.position_secs.unwrap()
        };
        tokio::time::sleep(Duration::from_millis(120)).await;
        assert!((snap_rx.borrow().position_secs.unwrap() - frozen_pos).abs() < 0.02);

        // 3. 声音恢复但上游连续未命中：仍保留当前歌词不清空，并重新冻结停止空滚
        *rec.current_song.lock().unwrap() = None;
        source.set_playing(true);
        tokio::time::sleep(Duration::from_millis(380)).await;
        {
            let s = snap_rx.borrow();
            assert_eq!(s.track.as_ref().unwrap().title, "晴天");
            assert!(s.lyrics.is_some());
            assert!(s.playback_paused);
        }

        // 4. 识别到第二首歌后立即切换并恢复滚动
        *rec.current_song.lock().unwrap() = Some(("稻香".into(), "周杰伦".into(), 14.0, 223.0));
        tokio::time::sleep(Duration::from_millis(350)).await;
        {
            let s = snap_rx.borrow();
            assert_eq!(s.track.as_ref().unwrap().title, "稻香");
            assert!(!s.playback_paused);
            assert!(s.rate > 0.0);
        }

        cmd_tx.send(EngineCommand::Shutdown).await.unwrap();
        handle.await.unwrap();
    }

    #[tokio::test]
    async fn mic_hold_mode_pauses_on_quiet_probe_miss_and_keeps_rolling_on_soft_passage() {
        let source = Arc::new(MockSource::new_mic());
        let rec = Arc::new(MockRecognizer {
            current_song: Mutex::new(Some(("晴天".into(), "周杰伦".into(), 30.0, 260.0))),
            offset_bias: Mutex::new(0.0),
        });
        let store = Arc::new(LocalStore::open_in_memory().unwrap());
        let lyrics_svc = Arc::new(MultiSourceLyricsService::with_providers(
            Arc::new(MockLyrics),
            Arc::new(MockLyrics),
            Some(store.clone()),
            false,
        ));

        let mut cfg = fast_cfg();
        cfg.hold_lyrics_until_next_track = true;
        cfg.resync_interval_secs = 2.0;

        let engine = SyncEngine::new(
            cfg,
            CaptureMode::Auto,
            source.clone(),
            RecognizerChain {
                recognizers: vec![rec.clone()],
            },
            lyrics_svc,
            Some(store),
        );
        let (cmd_tx, cmd_rx) = mpsc::channel(16);
        let (snap_tx, snap_rx) = watch::channel(engine.snapshot(Instant::now()));
        let handle = tokio::spawn(engine.run(cmd_rx, snap_tx));

        // 1. 稳定播放建立音乐基线并锁定歌曲 A
        source.set_signal(0.18, 0.16);
        tokio::time::sleep(Duration::from_millis(280)).await;
        assert_eq!(snap_rx.borrow().track.as_ref().unwrap().title, "晴天");
        assert!(!snap_rx.borrow().playback_paused);

        // 2. 轻柔演唱段落：音量跌至基线 1/10 但识曲仍能识别为原曲 -> 不误暂停，继续推进
        source.set_signal(0.015, 0.09);
        tokio::time::sleep(Duration::from_millis(220)).await;
        {
            let s = snap_rx.borrow();
            assert_eq!(s.track.as_ref().unwrap().title, "晴天");
            assert!(!s.playback_paused);
            assert!(s.rate > 0.0);
        }

        // 3. 恢复正常音量再真正停播（环境底噪仍高于绝对门限，但停播探测返回未命中）
        source.set_signal(0.18, 0.16);
        tokio::time::sleep(Duration::from_millis(180)).await;
        *rec.current_song.lock().unwrap() = None;
        source.set_signal(0.010, 0.08);
        tokio::time::sleep(Duration::from_millis(280)).await;
        {
            let s = snap_rx.borrow();
            assert_eq!(s.track.as_ref().unwrap().title, "晴天");
            assert!(s.lyrics.is_some());
            assert!(s.playback_paused);
            assert_eq!(s.rate, 0.0);
        }

        // 4. 播放下一首新歌 -> 立刻解除冻结并切歌，不等待二次防抖
        *rec.current_song.lock().unwrap() = Some(("七里香".into(), "周杰伦".into(), 18.0, 299.0));
        source.set_signal(0.18, 0.16);
        tokio::time::sleep(Duration::from_millis(260)).await;
        {
            let s = snap_rx.borrow();
            assert_eq!(s.track.as_ref().unwrap().title, "七里香");
            assert!(!s.playback_paused);
            assert!(s.rate > 0.0);
        }

        cmd_tx.send(EngineCommand::Shutdown).await.unwrap();
        handle.await.unwrap();
    }

    #[tokio::test]
    async fn mic_hold_mode_switches_immediately_after_brief_gap_and_freezes_on_high_noise_stop() {
        let source = Arc::new(MockSource::new_mic());
        let rec = Arc::new(MockRecognizer {
            current_song: Mutex::new(Some(("晴天".into(), "周杰伦".into(), 20.0, 260.0))),
            offset_bias: Mutex::new(0.0),
        });
        let store = Arc::new(LocalStore::open_in_memory().unwrap());
        let lyrics_svc = Arc::new(MultiSourceLyricsService::with_providers(
            Arc::new(MockLyrics),
            Arc::new(MockLyrics),
            Some(store.clone()),
            false,
        ));

        let mut cfg = fast_cfg();
        cfg.hold_lyrics_until_next_track = true;
        cfg.resync_interval_secs = 1.5;

        let mut engine = SyncEngine::new(
            cfg,
            CaptureMode::Auto,
            source.clone(),
            RecognizerChain {
                recognizers: vec![rec.clone()],
            },
            lyrics_svc,
            Some(store),
        );
        // 用采音时间推进，避免执行器忙时跳过整个 80 毫秒的间隙。
        async fn advance(engine: &mut SyncEngine, now: &mut Instant, ms: u64) -> usize {
            let until = *now + Duration::from_millis(ms);
            let mut requests = 0;
            while *now < until {
                engine.tick(*now);
                if engine.in_flight {
                    let mut reply = engine.rec_rx.recv().await.unwrap();
                    reply.clip_end = *now;
                    engine.on_recognition(reply, *now);
                    requests += 1;
                }
                *now = (*now + engine.cfg.tick_interval).min(until);
            }
            requests
        }
        let mut now = Instant::now();

        // 1. 锁定歌曲 A
        source.set_signal(0.18, 0.16);
        advance(&mut engine, &mut now, 260).await;
        assert_eq!(engine.snapshot(now).track.as_ref().unwrap().title, "晴天");

        // 2. 经历短暂切歌骤降间隙（80ms >= mic_gap_trigger_secs），随即播放歌曲 B -> 单次命中即刻切歌
        source.set_signal(0.010, 0.08);
        advance(&mut engine, &mut now, 80).await;
        *rec.current_song.lock().unwrap() = Some(("夜曲".into(), "周杰伦".into(), 10.0, 226.0));
        source.set_signal(0.18, 0.16);
        assert_eq!(advance(&mut engine, &mut now, 220).await, 1);
        assert_eq!(engine.snapshot(now).track.as_ref().unwrap().title, "夜曲");

        // 3. 媒体会话撤销后触发快速确认；若持续高底噪未命中 2 次也会自动冻结，避免无限空播
        engine.handle_command(EngineCommand::MediaSession(Some(MediaSessionInfo {
            title: "夜曲".into(),
            artist: "周杰伦".into(),
            album: None,
            app_id: "com.netease.cloudmusic".into(),
            duration_secs: Some(226.0),
            position_secs: Some(12.0),
            playing: Some(true),
            sampled_at: now,
        })), now);
        advance(&mut engine, &mut now, 40).await;
        *rec.current_song.lock().unwrap() = None;
        engine.handle_command(EngineCommand::MediaSession(None), now);
        advance(&mut engine, &mut now, 360).await;
        {
            let s = engine.snapshot(now);
            assert_eq!(s.track.as_ref().unwrap().title, "夜曲");
            assert!(s.playback_paused);
            assert_eq!(s.rate, 0.0);
        }
    }

    struct ClipLenRecognizer;

    #[async_trait]
    impl Recognizer for ClipLenRecognizer {
        fn id(&self) -> &'static str {
            "clip-len-mock"
        }

        async fn recognize(
            &self,
            clip: &AudioClip,
        ) -> Result<Option<RecognitionResult>, RecognizerError> {
            let (title, offset) = if clip.duration_secs() < 0.14 {
                ("短切片误识曲目", 5.0)
            } else {
                ("长切片真实曲目", 18.0)
            };
            Ok(Some(RecognitionResult {
                track: Track {
                    title: title.to_string(),
                    artist: "测试歌手".to_string(),
                    album: None,
                    duration_secs: Some(210.0),
                    isrc: None,
                    cover_url: None,
                    provider: "mock".to_string(),
                    provider_track_id: None,
                },
                offset_secs: offset,
                rate: 1.0,
                alternatives: Vec::new(),
                rtt_ms: 30,
            }))
        }
    }

    #[tokio::test]
    async fn short_clip_initial_verify_auto_corrects_false_lock() {
        let source = Arc::new(MockSource::new());
        let store = Arc::new(LocalStore::open_in_memory().unwrap());
        let lyrics_svc = Arc::new(MultiSourceLyricsService::with_providers(
            Arc::new(MockLyrics),
            Arc::new(MockLyrics),
            Some(store.clone()),
            false,
        ));

        let mut cfg = fast_cfg();
        cfg.first_clip_secs = 0.08;
        cfg.verify_short_clip_below_secs = 0.14;
        cfg.initial_verify_delay_secs = 0.12;
        cfg.initial_verify_clip_secs = 0.18;
        cfg.max_clip_secs = 0.25;
        cfg.resync_interval_secs = 5.0;

        let engine = SyncEngine::new(
            cfg,
            CaptureMode::SystemLoopback,
            source.clone(),
            RecognizerChain {
                recognizers: vec![Arc::new(ClipLenRecognizer)],
            },
            lyrics_svc,
            Some(store),
        );
        let (cmd_tx, cmd_rx) = mpsc::channel(16);
        let (snap_tx, snap_rx) = watch::channel(engine.snapshot(Instant::now()));
        let handle = tokio::spawn(engine.run(cmd_rx, snap_tx));

        source.set_playing(true);
        tokio::time::sleep(Duration::from_millis(450)).await;
        assert_eq!(
            snap_rx.borrow().track.as_ref().unwrap().title,
            "长切片真实曲目"
        );

        cmd_tx.send(EngineCommand::Shutdown).await.unwrap();
        handle.await.unwrap();
    }

    #[tokio::test]
    async fn external_mic_stop_preserves_dynamic_drop_and_freezes_in_hold_mode() {
        // 使用真实 ExternalAudioHandle（模拟手机 100ms PCM16 麦克风输入）端到端验证停播冻结
        let external = audio_capture::ExternalAudioHandle::new(16_000, 1, true);
        let rec = Arc::new(MockRecognizer {
            current_song: Mutex::new(Some(("晴天".into(), "周杰伦".into(), 25.0, 260.0))),
            offset_bias: Mutex::new(0.0),
        });
        let store = Arc::new(LocalStore::open_in_memory().unwrap());
        let lyrics_svc = Arc::new(MultiSourceLyricsService::with_providers(
            Arc::new(MockLyrics),
            Arc::new(MockLyrics),
            Some(store.clone()),
            false,
        ));

        let mut cfg = fast_cfg();
        cfg.hold_lyrics_until_next_track = true;
        cfg.first_clip_secs = 0.25;
        cfg.mic_first_clip_secs = 0.25;
        cfg.quick_confirm_clip_secs = 0.25;
        cfg.mic_quick_confirm_clip_secs = 0.25;
        cfg.resync_interval_secs = 5.0; // 拉长常规纠偏周期，确保只能依靠停播探测快速冻结

        let engine = SyncEngine::new(
            cfg,
            CaptureMode::Auto,
            external.source(),
            RecognizerChain {
                recognizers: vec![rec.clone()],
            },
            lyrics_svc,
            Some(store),
        );
        let (cmd_tx, cmd_rx) = mpsc::channel(16);
        let (snap_tx, snap_rx) = watch::channel(engine.snapshot(Instant::now()));
        let handle = tokio::spawn(engine.run(cmd_rx, snap_tx));

        let push_music = |step: usize| {
            let mut pcm = Vec::with_capacity(1600);
            for i in 0..1600usize {
                let t = (step * 1600 + i) as f32 / 16_000.0;
                let s = 0.12 * (0.6 * (2.0 * std::f32::consts::PI * 440.0 * t).sin()
                    + 0.4 * (2.0 * std::f32::consts::PI * 990.0 * t).sin());
                pcm.push((s * 32767.0) as i16);
            }
            external.push_pcm_i16(&pcm, 16_000, 1, true);
        };
        let push_room_noise = |seed: u64| {
            let mut state = seed.wrapping_mul(6364136223846793005).wrapping_add(1);
            let mut pcm = Vec::with_capacity(1600);
            for _ in 0..1600usize {
                state = state.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
                let u = ((state >> 33) as f32 / (u32::MAX as f32)) * 2.0 - 1.0;
                // 约 RMS 0.008 的普通室内环境底噪（相对音乐约 -17.5 dB）
                let s = u * 0.014;
                pcm.push((s * 32767.0) as i16);
            }
            external.push_pcm_i16(&pcm, 16_000, 1, true);
        };

        // 1. 持续推送 0.8s 真实音乐，建立基线并识别歌曲 A
        for step in 0..16 {
            push_music(step);
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        assert_eq!(snap_rx.borrow().track.as_ref().unwrap().title, "晴天");
        assert!(!snap_rx.borrow().playback_paused);

        // 2. 音乐暂停，改为持续推送普通室内环境底噪 0.9s，必须在远短于 5s 周期内冻结进度
        *rec.current_song.lock().unwrap() = None;
        for step in 0..18 {
            push_room_noise(step as u64 + 100);
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        {
            let s = snap_rx.borrow();
            assert_eq!(s.track.as_ref().unwrap().title, "晴天");
            assert!(s.playback_paused, "普通室内底噪停播后未通过骤降探测及时冻结进度");
            assert_eq!(s.rate, 0.0);
        }

        cmd_tx.send(EngineCommand::Shutdown).await.unwrap();
        handle.await.unwrap();
    }

    #[tokio::test]
    async fn mic_short_breath_pause_keeps_initial_listen_window_and_fast_switch_on_short_gap() {
        let source = Arc::new(MockSource::new_mic());
        let rec = Arc::new(MockRecognizer {
            current_song: Mutex::new(Some(("晴天".into(), "周杰伦".into(), 20.0, 260.0))),
            offset_bias: Mutex::new(0.0),
        });
        let store = Arc::new(LocalStore::open_in_memory().unwrap());
        let lyrics_svc = Arc::new(MultiSourceLyricsService::with_providers(
            Arc::new(MockLyrics),
            Arc::new(MockLyrics),
            Some(store.clone()),
            false,
        ));

        let mut cfg = fast_cfg();
        cfg.hold_lyrics_until_next_track = true;
        cfg.first_clip_secs = 0.24;
        cfg.mic_first_clip_secs = 0.24;
        cfg.mic_gap_trigger_secs = 0.08;
        cfg.gap_trigger_secs = 0.06;
        cfg.resync_interval_secs = 4.0;

        let engine = SyncEngine::new(
            cfg,
            CaptureMode::Microphone,
            source.clone(),
            RecognizerChain {
                recognizers: vec![rec.clone()],
            },
            lyrics_svc,
            Some(store),
        );
        let (cmd_tx, cmd_rx) = mpsc::channel(16);
        let (snap_tx, snap_rx) = watch::channel(engine.snapshot(Instant::now()));
        let handle = tokio::spawn(engine.run(cmd_rx, snap_tx));

        // 播放 0.14s 后出现 0.09s 短暂乐句停顿，再继续播放 0.16s：不应清零首识计时，应很快识别成功
        source.set_signal(0.14, 0.15);
        tokio::time::sleep(Duration::from_millis(140)).await;
        source.set_signal(0.01, 0.08);
        tokio::time::sleep(Duration::from_millis(90)).await;
        source.set_signal(0.14, 0.15);
        tokio::time::sleep(Duration::from_millis(160)).await;
        assert_eq!(
            snap_rx.borrow().track.as_ref().map(|t| t.title.as_str()),
            Some("晴天"),
            "首识期间短暂乐句停顿不应清零计时导致无法及时识别"
        );

        // 播放期间发生彻底静音（无底噪）超过 pause_after_secs 应立即冻结，新歌响起后快速直切
        *rec.current_song.lock().unwrap() = Some(("一路向北".into(), "周杰伦".into(), 16.0, 295.0));
        source.set_signal(0.0, 0.0);
        tokio::time::sleep(Duration::from_millis(160)).await;
        assert!(snap_rx.borrow().playback_paused, "麦克风彻底静音应立即冻结进度");
        source.set_signal(0.15, 0.16);
        tokio::time::sleep(Duration::from_millis(340)).await;
        assert_eq!(
            snap_rx.borrow().track.as_ref().map(|t| t.title.as_str()),
            Some("一路向北")
        );

        cmd_tx.send(EngineCommand::Shutdown).await.unwrap();
        handle.await.unwrap();
    }

    #[tokio::test]
    async fn loud_song_frozen_switches_promptly_to_softer_next_song() {
        let source = Arc::new(MockSource::new_mic());
        let rec = Arc::new(MockRecognizer {
            current_song: Mutex::new(Some(("高响度曲目".into(), "歌手甲".into(), 20.0, 240.0))),
            offset_bias: Mutex::new(0.0),
        });
        let store = Arc::new(LocalStore::open_in_memory().unwrap());
        let lyrics_svc = Arc::new(MultiSourceLyricsService::with_providers(
            Arc::new(MockLyrics),
            Arc::new(MockLyrics),
            Some(store.clone()),
            false,
        ));

        let mut cfg = fast_cfg();
        cfg.hold_lyrics_until_next_track = true;
        cfg.resync_interval_secs = 4.0;
        cfg.ended_poll_interval_secs = 0.08;

        let engine = SyncEngine::new(
            cfg,
            CaptureMode::Auto,
            source.clone(),
            RecognizerChain {
                recognizers: vec![rec.clone()],
            },
            lyrics_svc,
            Some(store),
        );
        let (cmd_tx, cmd_rx) = mpsc::channel(16);
        let (snap_tx, snap_rx) = watch::channel(engine.snapshot(Instant::now()));
        let handle = tokio::spawn(engine.run(cmd_rx, snap_tx));

        // 1. 高响度曲目建立高基线（0.25）并锁定
        source.set_signal(0.25, 0.16);
        tokio::time::sleep(Duration::from_millis(240)).await;
        assert_eq!(snap_rx.borrow().track.as_ref().unwrap().title, "高响度曲目");

        // 2. 停播进入环境底噪冻结
        *rec.current_song.lock().unwrap() = None;
        source.set_signal(0.010, 0.08);
        tokio::time::sleep(Duration::from_millis(260)).await;
        assert!(snap_rx.borrow().playback_paused);

        // 3. 紧接着播放低 12 dB 的轻音新歌（0.04，仍远低于旧基线 0.25 * 0.45）：应快速切换而非长时间卡滞
        *rec.current_song.lock().unwrap() = Some(("轻音新歌".into(), "歌手乙".into(), 12.0, 210.0));
        source.set_signal(0.040, 0.14);
        tokio::time::sleep(Duration::from_millis(320)).await;
        {
            let s = snap_rx.borrow();
            assert_eq!(s.track.as_ref().unwrap().title, "轻音新歌");
            assert!(!s.playback_paused);
            assert!(s.rate > 0.0);
        }

        cmd_tx.send(EngineCommand::Shutdown).await.unwrap();
        handle.await.unwrap();
    }

    #[tokio::test]
    async fn mic_initial_listening_does_not_reset_on_dynamic_dip() {
        // 模拟歌曲前奏强弱起伏：首识阶段音量相对前拍骤降但仍高于静音门限，不得清零缓冲计时
        let source = Arc::new(MockSource::new_mic());
        let rec = Arc::new(MockRecognizer {
            current_song: Mutex::new(Some(("稻香".into(), "周杰伦".into(), 12.0, 223.0))),
            offset_bias: Mutex::new(0.0),
        });
        let store = Arc::new(LocalStore::open_in_memory().unwrap());
        let lyrics_svc = Arc::new(MultiSourceLyricsService::with_providers(
            Arc::new(MockLyrics),
            Arc::new(MockLyrics),
            Some(store.clone()),
            false,
        ));

        let mut cfg = fast_cfg();
        cfg.mic_first_clip_secs = 0.24;
        cfg.mic_pause_after_secs = 0.40;
        cfg.hold_lyrics_until_next_track = true;

        let engine = SyncEngine::new(
            cfg,
            CaptureMode::Microphone,
            source.clone(),
            RecognizerChain {
                recognizers: vec![rec],
            },
            lyrics_svc,
            Some(store),
        );
        let (cmd_tx, cmd_rx) = mpsc::channel(16);
        let (snap_tx, snap_rx) = watch::channel(engine.snapshot(Instant::now()));
        let handle = tokio::spawn(engine.run(cmd_rx, snap_tx));

        // 0.12s 强音鼓点 -> 0.22s 轻柔人声（低于 0.20 * 0.36 = 0.072，会触发 dip 但仍活跃）
        source.set_signal(0.20, 0.16);
        tokio::time::sleep(Duration::from_millis(120)).await;
        source.set_signal(0.03, 0.12);
        tokio::time::sleep(Duration::from_millis(220)).await;

        assert_eq!(
            snap_rx.borrow().track.as_ref().map(|t| t.title.as_str()),
            Some("稻香"),
            "首识阶段遇到轻柔段落不应被 dip 清零计时"
        );

        cmd_tx.send(EngineCommand::Shutdown).await.unwrap();
        handle.await.unwrap();
    }

    struct SequenceOffsetRecognizer {
        responses: Mutex<std::collections::VecDeque<(f64, Vec<recognizer::AlternativeOffset>)>>,
    }

    #[async_trait]
    impl Recognizer for SequenceOffsetRecognizer {
        fn id(&self) -> &'static str {
            "seq-mock"
        }

        async fn recognize(
            &self,
            _clip: &AudioClip,
        ) -> Result<Option<RecognitionResult>, RecognizerError> {
            let next = {
                let mut q = self.responses.lock().unwrap();
                if q.len() > 1 {
                    q.pop_front()
                } else {
                    q.front().cloned()
                }
            };
            let Some((offset_secs, alternatives)) = next else {
                return Ok(None);
            };
            Ok(Some(RecognitionResult {
                track: Track {
                    title: "晴天".to_string(),
                    artist: "周杰伦".to_string(),
                    album: None,
                    duration_secs: Some(269.0),
                    isrc: None,
                    cover_url: None,
                    provider: "mock".to_string(),
                    provider_track_id: None,
                },
                offset_secs,
                rate: 1.0,
                alternatives,
                rtt_ms: 40,
            }))
        }
    }

    #[tokio::test]
    async fn field_periodic_offsets_do_not_move_a_playing_song() {
        let (mut e, at) = rolling_mic(32.86).await;
        e.current.as_mut().unwrap().track.provider = "netease".into();
        for (ms, offset) in [(10290,46.59),(15800,52.08),(21300,54.16),(26800,63.10),
            (32300,68.58),(37800,70.66),(43300,76.16),(48600,84.89),(54100,90.38),
            (59800,92.74),(64000,101.17),(65200,102.37),(72400,109.57)] {
            let now = at + Duration::from_millis(ms);
            e.on_recognition(position_reply(&e,now,Some(offset)),now);
            let delta = e.current.as_ref().unwrap().clock.position(e.secs(now)) - 32.86 - ms as f64 / 1000.;
            assert!(delta.abs() < 0.4, "time={ms} delta={delta}");
        }
    }

    #[tokio::test]
    async fn field_persistent_small_move_and_return_to_original_are_distinct() {
        let (mut e, at) = rolling_mic(70.).await;
        e.current.as_mut().unwrap().track.provider = "netease".into();
        for (dt,delta) in [(4,3.4),(8,0.),(12,-3.4),(15,-3.4),(18,-3.4)] {
            let now = at + Duration::from_secs(dt);
            let expected = 70. + dt as f64;
            e.on_recognition(position_reply(&e,now,Some(expected + delta)),now);
            let shift = e.current.as_ref().unwrap().clock.position(e.secs(now)) - expected;
            assert!((shift - if dt == 18 { -3.4 } else { 0. }).abs() < 0.1);
        }
    }

    #[tokio::test]
    async fn field_motion_during_a_volume_change_survives_missed_fingerprints() {
        let (mut e, at) = rolling_mic(54.).await;
        e.active_since = Some(at);
        e.switch_hint = true;
        for i in 0..90 {
            let (level, act) = if i % 12 < 6 { (0.0028, 0.29) } else { (0.0015, 0.20) };
            e.vad.mic_threshold(level, act, e.cfg.mic_silence_rms);
        }
        for seconds in [5, 9, 13, 17] {
            let now = at + Duration::from_secs(seconds);
            e.on_recognition(position_reply(&e,now,None),now);
            assert!(!e.snapshot(now).playback_paused, "time={seconds}");
        }
    }

    #[tokio::test]
    async fn field_recurring_cover_is_not_a_switch_but_a_new_intro_is() {
        let (mut e, at) = rolling_mic(51.).await;
        let initial = e.current.as_ref().unwrap().track.clone();
        let first = at + Duration::from_secs(4);
        e.on_recognition(position_reply(&e, first, Some(55.)), first);
        for (dt,off) in [(10,61.2),(13,64.2),(19,3.),(22,6.)] {
            let now = at + Duration::from_secs(dt);
            let mut reply = position_reply(&e,now,Some(off));
            let track = &mut reply.result.as_mut().unwrap().as_mut().unwrap().track;
            track.title = format!("{}（翻唱版）", initial.title);
            track.artist = "另一歌手".into();
            e.on_recognition(reply,now);
            let snap = e.snapshot(now);
            if dt <= 13 {assert!(!snap.playback_paused);}
            assert_eq!(snap.track.unwrap().artist == initial.artist, dt < 22);
        }
    }

    #[tokio::test]
    async fn field_switch_uses_both_matching_recordings_but_rejects_conflicts() {
        for same in [false,true] {
            let (mut e,at) = rolling_mic(120.).await;
            let end = at + Duration::from_secs(5);
            let mut reply = position_reply(&e,end,Some(3.1));
            let track = &mut reply.result.as_mut().unwrap().as_mut().unwrap().track;
            track.title = "新录音".into();
            track.provider = "shazam".into();
            let mut other = track.clone();
            if !same {other.artist = "不同艺人".into();}
            other.provider = "netease".into();
            other.provider_track_id = Some("311".into());
            reply.lyrics_candidate = Some(other);
            e.on_recognition(reply,end);
            assert_eq!(e.snapshot(end).track.unwrap().title == "新录音",same);
        }
    }

    #[tokio::test]
    async fn field_budget_resumes_at_first_available_slot() {
        let mut e = mic_engine();
        let now = Instant::now();
        for n in 0..14 {
            assert!(e.allow_recognition_budget(now-Duration::from_millis(59710-n*3000),true));
        }
        assert!(!e.allow_recognition_budget(now,true));
        assert_eq!(e.next_attempt,now+Duration::from_millis(290));
        assert!(e.allow_recognition_budget(e.next_attempt,true));
        assert!(!e.allow_recognition_budget(now+Duration::from_millis(291),true));
    }

    #[tokio::test]
    async fn field_short_silence_with_corroborated_rewind_uses_fresh_audio() {
        let (mut e, at) = rolling_mic(124.08).await;
        let mic = Arc::new(MockSource::new_mic());
        e.source = mic.clone();
        let c = e.current.as_mut().unwrap();
        c.track.provider = "shazam".into();
        c.track.provider_track_id = Some("51".into());
        e.tick(at + Duration::from_millis(1510));
        e.tick(at + Duration::from_millis(3150));
        assert!(e.snapshot(at+Duration::from_secs(4)).playback_paused);
        mic.set_playing(true);
        e.tick(at+Duration::from_millis(7500));
        e.tick(at+Duration::from_millis(8000));
        for (ms,pos) in [(10180,42.34),(12900,45.06)] {
            let end = at + Duration::from_millis(ms);
            let mut reply = position_reply(&e,end,Some(pos));
            if ms == 10180 {
                let mut t = e.current.as_ref().unwrap().track.clone();
                t.provider = "netease".into();
                t.provider_track_id = Some("77".into());
                t.artist = "Singer".into();
                reply.lyrics_candidate = Some(t);
            }
            e.on_recognition(reply,end);
            if ms == 10180 {
                assert!(e.snapshot(end).playback_paused);
                assert!(e.next_attempt <= end + Duration::from_millis(2700));
            } else {
                assert!(!e.snapshot(end).playback_paused);
                assert!((e.snapshot(end).position_secs.unwrap()-pos).abs()<0.2);
            }
        }
    }

    #[tokio::test]
    async fn field_clear_gap_allows_precise_forward_confirmation_only() {
        for (step,drift,accepted) in [(400,0.,false),(627,0.3,false),(627,0.,true)] {
            let (mut e,at) = rolling_mic(30.).await;
            let mic = Arc::new(MockSource::new_mic());
            e.source = mic.clone();
            e.tick(at+Duration::from_millis(50));
            mic.set_playing(true);
            e.tick(at+Duration::from_millis(310));
            let end = at+Duration::from_millis(3010);
            let mut first = position_reply(&e,end,Some(122.7));
            first.clip_secs = 2.67;
            e.on_recognition(first,end);
            assert!(e.next_attempt <= end + Duration::from_millis(620));
            let now = end+Duration::from_millis(step);
            e.on_recognition(position_reply(&e,now,Some(122.7+step as f64/1000.+drift)),now);
            assert_eq!(e.snapshot(now).position_secs.unwrap()>100.,accepted);
        }
    }

    #[tokio::test]
    async fn field_limited_parallel_requests_use_the_relevant_source() {
        struct Provider(&'static str);
        #[async_trait]
        impl Recognizer for Provider {
            fn id(&self) -> &'static str { self.0 }
            async fn recognize(&self, _: &AudioClip) -> Result<Option<RecognitionResult>, RecognizerError> {
                Err(RecognizerError::Network(self.0.into()))
            }
        }
        for (misses, expected) in [(0,"netease"),(1,"primary"),(2,"netease"),(3,"primary")] {
            let (mut e, at) = rolling_mic(51.).await;
            e.recognizers = Arc::new(Dispatcher::new(RecognizerChain {
                recognizers: vec![Arc::new(Provider("primary")),Arc::new(Provider("netease"))],
            }));
            e.netease_enabled = true;
            let c = e.current.as_mut().unwrap();
            c.track.provider = "netease".into();
            c.track.provider_track_id = Some("51".into());
            c.resync_misses = misses;
            e.switch_hint = true;
            e.extra_requests.extend([at;4]);
            assert!(e.spawn_recognition(RecPurpose::Resync, 3., at, false, true));
            let reply = e.rec_rx.recv().await.unwrap();
            assert!(matches!(reply.result,Err(RecognizerError::Network(ref x)) if x == expected));
            assert_eq!(e.extra_requests.len(),4);
        }
    }

    #[tokio::test]
    async fn field_repeated_volume_spikes_do_not_discard_pending_samples() {
        let (mut e, at) = rolling_mic(80.).await;
        let mic = Arc::new(MockSource::new_mic());
        e.source = mic.clone();
        mic.set_signal(0.003,0.22);
        e.vad.rebase(0.003);
        for i in 1..=25 { e.tick(at+Duration::from_millis(33*i)); }
        let start = at+Duration::from_millis(858);
        mic.set_signal(0.03,0.23);
        e.tick(start);
        assert!(e.confirm_requested);
        let from = e.fresh_from;
        mic.set_signal(0.3,0.22);
        e.tick(start+Duration::from_millis(33));
        assert_eq!(from,e.fresh_from);
    }

    #[tokio::test]
    async fn field_suspicious_compilation_needs_confirmation_even_when_frozen() {
        let (mut e,at) = rolling_mic(65.).await;
        let c = e.current.as_mut().unwrap();
        c.frozen_hold = true;
        c.frozen_since = Some(at);
        for n in 1..=2 {
            let now = at+Duration::from_secs(3*n);
            let mut r = position_reply(&e,now,Some(1000.+3.*n as f64));
            let other = &mut r.result.as_mut().unwrap().as_mut().unwrap().track;
            other.title = "长录音".into();
            other.duration_secs = Some(2190.);
            e.on_recognition(r,now);
            assert_eq!(e.snapshot(now).track.unwrap().title == "长录音",n == 2);
        }
    }

    #[tokio::test]
    async fn field_one_bad_offset_does_not_erase_an_accurate_singer_candidate() {
        let (mut e,at) = rolling_mic(10.81).await;
        for (ms,pos) in [(10560,20.44),(13260,14.88),(15970,24.98)] {
            let end = at + Duration::from_millis(ms);
            let mut reply = position_reply(&e,end,Some(pos));
            let t = &mut reply.result.as_mut().unwrap().as_mut().unwrap().track;
            t.artist = "候选歌手".into();
            t.provider = "netease".into();
            t.provider_track_id = Some("151".into());
            e.on_recognition(reply,end);
            assert_eq!(e.current.as_ref().unwrap().track.artist == "候选歌手", ms==15970);
        }
    }

    #[tokio::test]
    async fn field_live_lyrics_survive_recurring_foreign_titles() {
        let (mut e,at) = rolling_mic(26.76).await;
        let c = e.current.as_mut().unwrap();
        c.track.provider = "netease".into();
        c.track.provider_track_id = Some("122".into());
        c.lyrics = Some(Arc::new(Lyrics {
            synced: parse_lrc("[00:10.00]第一句\n[00:25.00]第二句"), ..Default::default()
        }));
        let session = c.lyrics_id.clone();
        for step in [6,102,107,113] {
            let end = at + Duration::from_secs(step);
            let mut reply = position_reply(&e,end,Some(26.76 + step as f64));
            if step > 6 {
                let t = &mut reply.result.as_mut().unwrap().as_mut().unwrap().track;
                t.artist = "Artist".into();
                t.title = "Song Title".into();
                t.provider = "shazam".into();
                t.provider_track_id = Some("42".into());
                e.switch_hint = true;
            }
            e.on_recognition(reply,end);
            assert_eq!(e.current.as_ref().unwrap().lyrics_id,session);
            assert!(!e.snapshot(end).playback_paused);
        }
        for step in [122,125] {
            let end = at + Duration::from_secs(step);
            let mut reply = position_reply(&e,end,Some(26.76 + step as f64));
            let t = &mut reply.result.as_mut().unwrap().as_mut().unwrap().track;
            t.artist = "Artist".into();
            t.title = "Song Title".into();
            t.provider = "shazam".into();
            t.provider_track_id = Some("42".into());
            e.on_recognition(reply,end);
        }
        assert_ne!(e.current.unwrap().lyrics_id,session);
    }

    #[tokio::test]
    async fn field_alternate_source_retains_the_current_recording_after_misses() {
        let (mut e,at) = rolling_mic(112.97).await;
        let now = at + Duration::from_secs(35);
        let t = e.secs(at);
        let c = e.current.as_mut().unwrap();
        c.track.provider = "netease".into();
        c.track.provider_track_id = Some("139".into());
        c.frozen_hold = true;
        c.clock.pause(t+14.);
        c.frozen_since = Some(at+Duration::from_secs(14));
        c.resync_misses = 4;
        let session = c.lyrics_id.clone();
        let mut reply = position_reply(&e,now,Some(147.94));
        reply.lyrics_candidate = Some(e.current.as_ref().unwrap().track.clone());
        let h = reply.result.as_mut().unwrap().as_mut().unwrap();
        h.track.provider = "shazam".into();
        h.track.provider_track_id = Some("72".into());
        h.track.artist = "其他歌手".into();
        h.track.title.push_str(" (其他版本)");
        e.on_recognition(reply,now);
        let snap = e.snapshot(now);
        assert!(!snap.playback_paused);
        assert!((snap.position_secs.unwrap()-147.94).abs()<0.2);
        assert_eq!(e.current.as_ref().unwrap().lyrics_id,session);
        assert_eq!(e.current.unwrap().resync_misses,0);
    }

    #[tokio::test]
    async fn field_weak_continuous_sound_is_not_a_quiet_gap() {
        let (mut e,at) = rolling_mic(66.).await;
        let ring = Arc::new(audio_capture::RingBuffer::new(5.));
        ring.set_device_meta("mic".into(),"mic".into(),false,true);
        ring.push(&vec![0.00052;4000],at);
        ring.push(&vec![0.01;640],at);
        e.source = ring;
        assert_eq!(e.short_gap_end(at,0.15),None);
    }

    #[tokio::test]
    async fn field_short_gap_between_meter_samples_starts_a_new_window() {
        let (mut e, at) = rolling_mic(46.).await;
        let ring = Arc::new(audio_capture::RingBuffer::new(5.));
        ring.set_device_meta("mic".into(),"mic".into(),false,true);
        e.source = ring.clone();
        e.vad.rebase(0.1);
        ring.push(&vec![0.1;4000], at);
        e.silent_since = Some(at+Duration::from_millis(190));
        ring.push(&vec![0.;4000],at+Duration::from_millis(250));
        let end = at+Duration::from_millis(316);
        let new: Vec<_> = (0..1056).map(|i| 0.22*(i as f32*0.25).sin()).collect();
        ring.push(&new,end);
        e.tick(end);
        assert!(e.confirm_requested);
        assert!((220..=280).contains(&e.fresh_from.duration_since(at).as_millis()));
    }

    #[tokio::test]
    async fn field_new_music_after_a_real_gap_does_not_query_the_previous_intro() {
        let (mut e,at) = rolling_mic(50.).await;
        let mic = Arc::new(MockSource::new_mic());
        e.source = mic.clone();
        e.vad.rebase(0.1);
        for i in 0..=140 {
            if i==36 { mic.set_signal(0.008,0.2); }
            let end = at+Duration::from_millis(i*33);
            e.tick(end);
            if e.in_flight {
                let elapsed = (i-36)*33;
                assert!((2650..=2750).contains(&elapsed), "active_ms={elapsed}");
                let mut reply = e.rec_rx.recv().await.unwrap();
                reply.clip_end = end;
                let h = reply.result.as_mut().unwrap().as_mut().unwrap();
                h.track.title = "另一首作品".into();
                h.track.artist = "新歌手".into();
                h.track.provider = "netease".into();
                h.track.provider_track_id = Some("454".into());
                h.offset_secs = 3.62;
                e.on_recognition(reply,end);
                assert_eq!(e.current.unwrap().track.title,"另一首作品");
                return;
            }
        }
        panic!("新歌未被检查");
    }

    #[tokio::test]
    async fn field_short_seek_with_clean_cut_gets_an_early_second_measurement() {
        let (mut e,at) = rolling_mic(32.).await;
        let first = at + Duration::from_secs(4);
        let c = e.current.as_mut().unwrap();
        c.track.provider = "netease".into();
        c.last_gap = Some(at+Duration::from_secs(1));
        e.on_recognition(position_reply(&e,first,Some(39.4)),first);
        assert!(e.confirm_requested);
        assert!(e.next_attempt <= first+Duration::from_millis(1300));
        let later = first+Duration::from_millis(1300);
        e.on_recognition(position_reply(&e,later,Some(40.7)),later);
        assert!((e.snapshot(later).position_secs.unwrap()-40.7).abs()<0.2);
    }

    #[tokio::test]
    async fn field_moderate_seek_rechecks_without_waiting_for_three_regular_cycles() {
        let (mut e,at) = rolling_mic(65.).await;
        e.current.as_mut().unwrap().track.provider = "netease".into();
        let mut requests = 0;
        for i in 1..=375 {
            let dt = i * 33;
            let now = at + Duration::from_millis(dt);
            e.tick(now);
            if !e.in_flight { continue; }
            let mut reply = e.rec_rx.recv().await.unwrap();
            requests += 1;
            reply.clip_end = now;
            let h = reply.result.as_mut().unwrap().as_mut().unwrap();
            h.track = e.current.as_ref().unwrap().track.clone();
            h.offset_secs = 68.4 + dt as f64 / 1000.;
            e.on_recognition(reply,now);
            if e.current.as_ref().unwrap().clock.position(e.secs(now)) > 67. + dt as f64 / 1000. {
                assert_eq!(requests,3);
                return;
            }
        }
        panic!("仍在等待小幅拖动的确认");
    }

    #[tokio::test]
    async fn repeated_chorus_single_false_jump_is_rejected_and_closest_alternative_preferred() {
        use recognizer::AlternativeOffset;
        let source = Arc::new(MockSource::new_mic());
        let responses = std::collections::VecDeque::from(vec![
            // 1. 首次锁定在 60.0s（1:00 副歌）
            (
                60.0,
                vec![AlternativeOffset {
                    id: "rec-a".into(),
                    offset_secs: 60.0,
                }],
            ),
            // 2. 候选列表里同时有 120.2s（排第一）与 60.2s -> 应优先选最靠近 60s 的 60.2s
            (
                120.2,
                vec![
                    AlternativeOffset {
                        id: "rec-a".into(),
                        offset_secs: 120.2,
                    },
                    AlternativeOffset {
                        id: "rec-a".into(),
                        offset_secs: 60.2,
                    },
                ],
            ),
            // 3. 单次误命中第二段副歌 120.4s（无 60s 候选）-> 拦截不跳转，触发二次复核
            (
                120.4,
                vec![AlternativeOffset {
                    id: "rec-a".into(),
                    offset_secs: 120.4,
                }],
            ),
            // 4. 复核回到真实进度 60.5s -> 始终保持在 1:00 附近，绝不误跳 2:00
            (
                60.5,
                vec![AlternativeOffset {
                    id: "rec-a".into(),
                    offset_secs: 60.5,
                }],
            ),
        ]);
        let rec = Arc::new(SequenceOffsetRecognizer {
            responses: Mutex::new(responses),
        });
        let store = Arc::new(LocalStore::open_in_memory().unwrap());
        let lyrics_svc = Arc::new(MultiSourceLyricsService::with_providers(
            Arc::new(MockLyrics),
            Arc::new(MockLyrics),
            Some(store.clone()),
            false,
        ));

        let mut cfg = fast_cfg();
        cfg.resync_interval_secs = 0.10;
        cfg.hint_check_spacing_secs = 0.05;
        cfg.seek_confirm_threshold_secs = 4.0;
        cfg.seek_verify_clip_secs = 0.12;

        let engine = SyncEngine::new(
            cfg,
            CaptureMode::Microphone,
            source.clone(),
            RecognizerChain {
                recognizers: vec![rec],
            },
            lyrics_svc,
            Some(store),
        );
        let (cmd_tx, cmd_rx) = mpsc::channel(16);
        let (snap_tx, snap_rx) = watch::channel(engine.snapshot(Instant::now()));
        let handle = tokio::spawn(engine.run(cmd_rx, snap_tx));

        source.set_signal(0.18, 0.16);
        for _ in 0..14 {
            tokio::time::sleep(Duration::from_millis(55)).await;
            if let Some(pos) = snap_rx.borrow().position_secs {
                assert!(
                    pos < 75.0,
                    "重复副歌单次误匹配不应导致歌词跳至 2:00，当前进度: {pos:.2}s"
                );
            }
        }
        assert!(
            snap_rx.borrow().position_secs.is_some_and(|p| (59.0..70.0).contains(&p)),
            "歌词进度应稳定维持在 1:00 附近"
        );

        cmd_tx.send(EngineCommand::Shutdown).await.unwrap();
        handle.await.unwrap();
    }

    fn mic_engine() -> SyncEngine {
        let source = Arc::new(MockSource::new_mic());
        source.set_playing(true);
        SyncEngine::new(
            EngineConfig::default(),
            CaptureMode::Microphone,
            source,
            RecognizerChain {
                recognizers: vec![Arc::new(SequenceOffsetRecognizer {
                    responses: Mutex::new(VecDeque::from([(30.0, vec![])])),
                })],
            },
            Arc::new(MultiSourceLyricsService::with_providers(
                Arc::new(MockLyrics), Arc::new(MockLyrics), None, false,
            )),
            None,
        )
    }

    #[tokio::test]
    async fn mic_continuity_bilingual_alias_needs_recording_evidence() {
        struct Localized(&'static str, &'static str, &'static str, &'static str);
        #[async_trait]
        impl Recognizer for Localized {
            fn id(&self) -> &'static str { self.0 }
            async fn recognize(&self, _: &AudioClip) -> Result<Option<RecognitionResult>, RecognizerError> {
                if self.0 == "shazam" { tokio::time::sleep(Duration::from_millis(20)).await; }
                Ok(Some(RecognitionResult {
                    track: Track {
                        title: self.1.into(), artist: self.2.into(), album: None, duration_secs: None,
                        isrc: None, cover_url: None, provider: self.0.into(), provider_track_id: Some(self.3.into()),
                    },
                    offset_secs: 35.98, rate: 1., alternatives: vec![], rtt_ms: 20,
                }))
            }
        }
        for (other_id, same_recording) in [("120",true),("121",false)] {
            let (mut e, _) = rolling_mic(35.98).await;
            // 此处的采音源返回真实的采样结束时间，播放时钟也使用同一时间。
            let at = Instant::now();
            let t = e.secs(at);
            let cur = e.current.as_mut().unwrap();
            cur.clock = SyncClock::new(35.98, t);
            cur.track.title = "闭目入神".into();
            cur.track.artist = "郑中基".into();
            cur.track.provider = "netease".into();
            cur.track.provider_track_id = Some("120".into());
            let session = cur.lyrics_id.clone();
            e.netease_enabled = true;
            e.switch_hint = true;
            e.recognizers = Arc::new(Dispatcher::new(RecognizerChain { recognizers: vec![
                Arc::new(Localized("shazam", "閉目入神", "Ronald Cheng", "1234")),
                Arc::new(Localized("netease", "闭目入神", "郑中基", other_id)),
            ] }));
            assert!(e.spawn_recognition(RecPurpose::Resync, 2.65, at, false, true));
            let mut reply = e.rec_rx.recv().await.unwrap();
            reply.clip_end = at;
            e.on_recognition(reply, at);
            assert_eq!(e.current.as_ref().unwrap().lyrics_id == session, same_recording);
        }
    }

    #[tokio::test]
    async fn mic_continuity_first_quiet_miss_has_its_own_counter() {
        let (mut e, start) = rolling_mic(61.29).await;
        let at = start + Duration::from_secs(6);
        e.current.as_mut().unwrap().resync_misses = 1;
        e.silent_since = Some(start + Duration::from_secs(3));
        let mut miss = position_reply(&e, at, None);
        miss.quiet_probe = true;
        miss.clip_secs = 2.67;
        e.on_recognition(miss, at);
        assert!(!e.snapshot(at).playback_paused);
        e.tick(at + Duration::from_millis(100));
        assert!(!e.snapshot(at).playback_paused);
        assert_eq!(e.current.as_ref().unwrap().resync_misses, 0);
    }

    #[tokio::test]
    async fn mic_continuity_frozen_rejects_stationary_and_accepts_progressing_positions() {
        let (mut e, at) = rolling_mic(165.31).await;
        let t = e.secs(at);
        let cur = e.current.as_mut().unwrap();
        cur.clock.pause(t);
        cur.frozen_hold = true;
        cur.frozen_since = Some(at);
        for dt in [0,1600] {
            let now = at + Duration::from_millis(dt);
            e.on_recognition(position_reply(&e, now, Some(74.06)), now);
            assert!(e.snapshot(now).playback_paused);
        }
        let next = at + Duration::from_millis(3500);
        e.on_recognition(position_reply(&e, next, Some(75.96)), next);
        assert!(!e.snapshot(next).playback_paused);
    }

    #[tokio::test]
    async fn mic_continuity_different_title_by_same_artist_can_switch() {
        let (mut e, at) = rolling_mic(75.).await;
        let cur = e.current.as_mut().unwrap();
        cur.track.provider = "shazam".into();
        cur.track.artist = "Artist".into();
        cur.track.title = "Song".into();
        e.switch_hint = true;
        for dt in [0,3] {
            let end = at + Duration::from_secs(dt);
            let mut response = position_reply(&e, end, Some(75. + dt as f64));
            let track = &mut response.result.as_mut().unwrap().as_mut().unwrap().track;
            track.title = "下一首".into();
            track.provider = "netease".into();
            e.on_recognition(response, end);
        }
        assert_eq!(e.current.unwrap().track.title, "下一首");
    }

    #[tokio::test]
    async fn mic_forward_after_transition_requires_progressing_audio() {
        let (mut e, at) = rolling_mic(30.).await;
        e.fresh_from = at - Duration::from_millis(2670);
        e.current.as_mut().unwrap().transition_at = Some(e.fresh_from);
        let mut short = position_reply(&e, at, Some(120.));
        short.clip_secs = 2.67;
        e.on_recognition(short, at);
        assert!(e.snapshot(at).position_secs.unwrap() < 31.);
        assert_eq!(e.next_attempt, at + Duration::from_millis(800));
        let later = at + Duration::from_millis(825);
        e.on_recognition(position_reply(&e, later, Some(120.825)), later);
        assert!((e.current.as_ref().unwrap().clock.position(e.secs(later)) - 120.825).abs() < 0.1);
    }

    #[tokio::test]
    async fn mic_conflicting_positions_keep_the_long_recheck() {
        let (mut e, at) = rolling_mic(30.).await;
        e.fresh_from = at - Duration::from_millis(2670);
        e.current.as_mut().unwrap().transition_at = Some(e.fresh_from);
        let mut short = position_reply(&e, at, Some(120.));
        short.clip_secs = 2.67;
        short.result.as_mut().unwrap().as_mut().unwrap().alternatives.push(
            recognizer::AlternativeOffset { id: "other".into(), offset_secs: 80. }
        );
        e.on_recognition(short, at);
        assert_eq!(e.next_attempt, at + Duration::from_millis(1200));
        assert!(e.snapshot(at).position_secs.unwrap() < 31.);
    }

    #[tokio::test]
    async fn localized_track_keeps_the_matching_player_timeline() {
        let (mut e, at) = rolling_mic(30.).await;
        let track = &mut e.current.as_mut().unwrap().track;
        track.provider = "shazam".into();
        track.provider_track_id = Some("40055024".into());
        let mut info = MediaSessionInfo {
            title: "Sunny Day".into(), artist: "Jay Chou".into(), album: None,
            app_id: String::new(), duration_secs: None, position_secs: Some(30.),
            playing: Some(true), sampled_at: at,
        };
        assert!(smtc_matches_track(&info, track));
        info.artist = "Other".into();
        assert!(!smtc_matches_track(&info, track));
    }

    #[tokio::test]
    async fn extended_first_check_preserves_the_next_regular_check() {
        let (mut e, at) = rolling_mic(30.).await;
        e.current.as_mut().unwrap().needs_initial_verify = true;
        e.fresh_from = at;
        e.switch_hint = true;
        e.confirm_requested = true;
        e.tick(at + Duration::from_secs(3));
        assert!(!e.in_flight);
        let sent = at + Duration::from_millis(4500);
        e.tick(sent);
        assert!(e.in_flight);
        let mut initial = e.rec_rx.recv().await.unwrap();
        initial.clip_end = sent;
        initial.result.as_mut().unwrap().as_mut().unwrap().offset_secs = 34.5;
        e.on_recognition(initial, sent);
        e.tick(at + Duration::from_secs(8));
        assert!(!e.in_flight);
        e.tick(at + Duration::from_millis(8150));
        assert!(e.in_flight);
        assert!(e.current.unwrap().next_regular.is_none());
    }

    #[tokio::test]
    async fn mic_unconfirmed_live_edition_keeps_both_sources_available() {
        for (original, disputed) in [(true, false), (true, true), (false, false), (false, true)] {
            let mut e = mic_engine();
            e.netease_enabled = true;
            let start = Instant::now();
            e.tick(start);
            let at = start + Duration::from_secs(10);
            e.tick(at);
            let mut first = e.rec_rx.recv().await.unwrap();
            first.clip_end = at;
            first.disputed = disputed;
            let hit = first.result.as_mut().unwrap().as_mut().unwrap();
            hit.track.title = "倒数 (Live)".into();
            hit.track.artist = "G.E.M.邓紫棋".into();
            hit.track.provider = "netease".into();
            hit.track.provider_track_id = Some("1313107594".into());
            hit.offset_secs = 14.39;
            let mut next = hit.clone();
            e.on_recognition(first, at);
            assert!(e.current.is_none());
            assert_eq!(e.desired_route(RecPurpose::Initial, false), Route::Both);
            let later = at + Duration::from_secs(3);
            e.source = fresh_mic_segment(later);
            e.tick(later);
            assert!(e.in_flight);
            let mut second = e.rec_rx.recv().await.unwrap();
            next.offset_secs += 3.;
            if original {
                next.track.title = "倒数".into();
                next.track.artist = "邓紫棋".into();
                next.track.provider = "shazam".into();
                next.track.provider_track_id = Some("434294253".into());
                next.offset_secs = 7.655;
            }
            let title = next.track.title.clone();
            second.result = Ok(Some(next));
            e.on_recognition(second, later);
            assert_eq!(e.current.unwrap().track.title, title);
        }
    }

    #[tokio::test]
    async fn mic_version_conflict_cannot_replace_an_active_recording_on_one_clip() {
        let (mut e, at) = rolling_mic(12.).await;
        let cur = e.current.as_mut().unwrap();
        cur.needs_initial_verify = true;
        cur.track.provider = "netease".into();
        cur.track.provider_track_id = Some("234064".into());
        cur.track.artist = "G.E.M.邓紫棋".into();
        cur.track.title = "Where Did U Go".into();
        e.switch_hint = true;
        let mut reply = position_reply(&e, at, Some(42.));
        let t = &mut reply.result.as_mut().unwrap().as_mut().unwrap().track;
        t.provider_track_id = Some("1331885158".into());
        t.title = "Where Did You Go".into();
        t.artist = "邓紫棋".into();
        let mut live = t.clone();
        live.title.push_str(" (Live)");
        assert!(!matching_recording(t, &live));
        let mut remix = t.clone();
        remix.title.push_str(" (Remix)");
        assert!(!matching_recording(t, &remix));
        e.on_recognition(reply, at);
        assert_eq!(e.current.as_ref().unwrap().track.netease_id(), Some(234064));
        assert!(e.pending_switch.is_some());
        assert_eq!(e.fresh_from, at);
        let end = at + Duration::from_secs(3);
        let mut next = position_reply(&e, end, Some(15.));
        let t = &mut next.result.as_mut().unwrap().as_mut().unwrap().track;
        t.provider = "shazam".into();
        t.provider_track_id = Some("46876930".into());
        t.artist = "邓紫棋".into();
        e.on_recognition(next, end);
        assert!(e.pending_switch.is_none());
        assert_eq!(e.current.as_ref().unwrap().track.netease_id(), Some(234064));
        assert!((e.current.as_ref().unwrap().clock.position(e.secs(end)) - 15.).abs() < 0.1);
    }

    // 用与测试时钟一致的采集末尾，避免把真实墙钟时间当作新样本。
    fn fresh_mic_segment(at: Instant) -> Arc<audio_capture::RingBuffer> {
        let ring = Arc::new(audio_capture::RingBuffer::new(4.));
        ring.set_device_meta("mic".into(), "mic".into(), false, true);
        let samples: Vec<_> = (0..48000).map(|i| 0.08 * (i as f32 * 0.25).sin()).collect();
        ring.push(&samples, at);
        ring
    }

    #[tokio::test]
    async fn repeated_neighbors_protect_a_changed_middle_line() {
        let (mut e, _) = rolling_mic(15.).await;
        let cur = e.current.as_mut().unwrap();
        let lrc = "[00:10]相同开头\n[00:14]第一段\n[00:18]相同结尾\n[01:10]相同开头\n[01:14]第二段\n[01:18]相同结尾";
        cur.lyrics = Some(Arc::new(Lyrics { synced: parse_lrc(lrc), ..Default::default() }));
        assert!(cur.repeated_line(15.,75.));
        assert!(!cur.repeated_line(15.,77.));
    }

    #[tokio::test]
    async fn tagged_albums_cannot_share_recording_or_lyrics() {
        let (engine, _) = rolling_mic(70.).await;
        for (a,b) in [("专辑（粤）","专辑 (國)"),("精选 (Mandarin)","精选 (粵語版)")] {
            let mut track = engine.current.as_ref().unwrap().track.clone();
            track.title = "同名歌曲".into();
            track.album = Some(a.into());
            track.provider = "shazam".into();
            let mut other = track.clone();
            other.provider = "netease".into();
            other.provider_track_id = Some("4321".into());
            other.album = Some(b.into());
            assert!(!matching_recording(&track,&other));
            assert!(corroborated_lyrics_id(&track,&other).is_none());
            other.album = track.album.clone();
            assert_eq!(corroborated_lyrics_id(&track,&other),Some(4321));
        }
    }

    #[tokio::test]
    async fn localized_candidate_keeps_rolling() {
        let (mut engine, at) = rolling_mic(75.).await;
        let current = engine.current.as_mut().unwrap();
        current.track.provider = "shazam".into();
        current.track.title = "Original".into();
        let mut reply = position_reply(&engine,at,Some(75.));
        let candidate = &mut reply.result.as_mut().unwrap().as_mut().unwrap().track;
        candidate.provider = "netease".into();
        candidate.title = "原曲".into();
        engine.on_recognition(reply,at);
        assert!(engine.pending_switch.as_ref().is_some_and(|p| p.alias));
        let snap = engine.snapshot(at + Duration::from_secs(1));
        assert!(!snap.playback_paused);
        assert!(snap.position_secs.unwrap() >= 76.);
    }

    #[tokio::test]
    async fn late_rewind_needs_independent_windows_but_forward_resume_stays_fast() {
        for (target,steps) in [(98.04,vec![0,4500,9000]),(245.,vec![0,1500])] {
            let (mut e, at) = rolling_mic(214.32).await;
            let t = e.secs(at);
            let c = e.current.as_mut().unwrap();
            c.clock.pause(t);
            c.frozen_hold = true;
            c.frozen_since = Some(at);
            for step in &steps {
                let now = at + Duration::from_millis(60000+step);
                e.on_recognition(position_reply(&e,now,Some(target+*step as f64/1000.)),now);
                if Some(step) != steps.last() {
                    assert!(e.snapshot(now).playback_paused);
                    if target<100. {assert!(e.next_attempt >= now+Duration::from_secs(4));}
                } else {
                    assert!(!e.snapshot(now).playback_paused);
                }
            }
        }
    }

    #[tokio::test]
    async fn relative_dip_with_music_can_survive_two_failed_probes() {
        let (mut e, at) = rolling_mic(30.).await;
        e.silent_since = Some(at);
        e.active_since = Some(at);
        for i in 0..90 {
            let (rms,act) = if i%12 < 6 {(0.004,0.26)} else {(0.002,0.19)};
            e.vad.mic_threshold(rms,act,e.cfg.mic_silence_rms);
        }
        for secs in [3,5] {
            let now = at + Duration::from_secs(secs);
            let mut miss = position_reply(&e,now,None);
            miss.quiet_probe = true;
            e.on_recognition(miss,now);
            assert!(!e.snapshot(now).playback_paused);
        }
    }

    #[tokio::test]
    async fn revision_checks_active_music_does_not_freeze_on_three_misses() {
        let (mut engine, at) = rolling_mic(23.).await;
        engine.active_since = Some(at);
        for i in 0..90 {
            let (rms, act) = if i % 12 < 6 { (0.004, 0.26) } else { (0.002, 0.19) };
            engine.vad.mic_threshold(rms, act, engine.cfg.mic_silence_rms);
        }
        for secs in [5, 8, 11] {
            let now = at + Duration::from_secs(secs);
            engine.on_recognition(position_reply(&engine, now, None), now);
        }
        let snap = engine.snapshot(at + Duration::from_secs(12));
        assert!(!snap.playback_paused);
        assert!(snap.position_secs.unwrap() > 34.);
        assert!(snap.notice.is_some());
    }

    #[tokio::test]
    async fn revision_checks_late_rewind_and_immediate_reverse_are_not_seeks() {
        let (mut e, at) = rolling_mic(39.63).await;
        for (ms, offset) in [(21300, 19.86), (24200, 22.76), (29420, 27.98),
                             (35000, 157.74), (35825, 158.54)] {
            let now = at + Duration::from_millis(ms);
            e.on_recognition(position_reply(&e, now, Some(offset)), now);
            let expected = 39.63 + ms as f64 / 1000.;
            assert!((e.snapshot(now).position_secs.unwrap() - expected).abs() < 1.);
        }
    }

    #[tokio::test]
    async fn revision_checks_held_track_does_not_switch_singer_on_one_hit() {
        let (mut e, at) = rolling_mic(100.).await;
        let cur = e.current.as_mut().unwrap();
        cur.frozen_hold = true;
        cur.frozen_since = Some(at);
        let original = cur.track.artist.clone();
        let now = at + Duration::from_secs(4);
        let mut other = position_reply(&e, now, Some(104.));
        other.result.as_mut().unwrap().as_mut().unwrap().track.artist = "另一个歌手".into();
        e.on_recognition(other, now);
        assert_eq!(e.current.unwrap().track.artist, original);
    }

    #[tokio::test]
    async fn revision_checks_quiet_music_can_start_without_triggering_on_noise() {
        for varying in [false, true] {
            let mut e = mic_engine();
            let mic = Arc::new(MockSource::new_mic());
            e.source = mic.clone();
            let start = Instant::now();
            for t in 0..210 {
                let pulse = varying && t % 21 < 9;
                mic.set_signal(if pulse { 0.00067 } else { 0.00039 }, if pulse { 0.28 } else { 0.17 });
                e.tick(start + Duration::from_millis(33 * t));
                if e.in_flight { break; }
            }
            assert_eq!(e.in_flight, varying);
        }
    }

    async fn rolling_mic(offset: f64) -> (SyncEngine, Instant) {
        let mut engine = mic_engine();
        let start = Instant::now();
        engine.tick(start);
        let at = start + Duration::from_secs(10);
        engine.tick(at);
        let mut initial = engine.rec_rx.recv().await.unwrap();
        initial.clip_end = at;
        initial.result.as_mut().unwrap().as_mut().unwrap().offset_secs = offset;
        engine.on_recognition(initial, at);
        (engine, at)
    }

    fn position_reply(engine: &SyncEngine, at: Instant, offset: Option<f64>) -> RecOutcome {
        let track = &engine.current.as_ref().unwrap().track;
        RecOutcome {
            lyrics_candidate: None,
            generation: engine.generation,
            purpose: RecPurpose::Resync,
            disputed: false,
            quiet_probe: false,
            for_track: Some(track.identity()),
            clip_end: at,
            clip_secs: 4.5,
            result: Ok(offset.map(|offset_secs| RecognitionResult {
                track: track.clone(), offset_secs, rate: 1., alternatives: vec![], rtt_ms: 300,
            })),
        }
    }

    #[tokio::test]
    async fn mic_continuity_quiet_miss_does_not_rewind_a_live_song() {
        let (mut e, start) = rolling_mic(61.29).await;
        let mic = Arc::new(MockSource::new_mic());
        mic.set_signal(0.0029, 0.552);
        e.source = mic;
        let at = start + Duration::from_millis(4322);
        e.tick(at - Duration::from_millis(2670));
        e.tick(at);
        assert!(e.in_flight);
        let mut miss = e.rec_rx.recv().await.unwrap();
        assert!(miss.quiet_probe);
        miss.clip_end = at;
        miss.result = Ok(None);
        let received = at + Duration::from_millis(626);
        e.on_recognition(miss, received);
        assert!(!e.snapshot(received).playback_paused);
        let next = start + Duration::from_millis(6830);
        assert!(e.snapshot(next).position_secs.unwrap() > 67.9);
        e.on_recognition(position_reply(&e, next, Some(68.19)), next);
        assert!(!e.snapshot(next).playback_paused);
    }

    #[tokio::test]
    async fn mic_continuity_first_recheck_needs_proof_of_a_large_jump() {
        let (mut e, start) = rolling_mic(3.19).await;
        e.current.as_mut().unwrap().needs_initial_verify = true;
        let at = start + Duration::from_millis(8300);
        let mut first = position_reply(&e, at, Some(142.48));
        first.clip_secs = 5.5;
        e.on_recognition(first, at + Duration::from_millis(371));
        assert!(e.snapshot(at).position_secs.unwrap() < 13.);
        let next = at + Duration::from_millis(1500);
        e.on_recognition(position_reply(&e, next, Some(143.98)), next);
        assert!((e.snapshot(next).position_secs.unwrap() - 143.98).abs() < 0.4);
    }

    #[tokio::test]
    async fn long_forward_check_needs_precise_progress_and_rejects_a_stale_offset() {
        for (step, offset, accepted) in [(550, 120.55, false), (810, 120., false),
            (810, 121.35, false), (810, 120.81, true)] {
            let (mut engine, at) = rolling_mic(30.).await;
            engine.on_recognition(position_reply(&engine, at, Some(120.)), at);
            let next = at + Duration::from_millis(step);
            engine.on_recognition(position_reply(&engine, next, Some(offset)), next);
            assert_eq!(engine.snapshot(next).position_secs.unwrap() > 100., accepted);
        }
    }

    #[tokio::test]
    async fn silence_after_quiet_freeze_discards_the_old_volume_baseline() {
        let (mut e, at) = rolling_mic(36.).await;
        let mic = Arc::new(MockSource::new_mic());
        e.source = mic.clone();
        e.vad.rebase(0.2);
        let time = e.secs(at);
        let c = e.current.as_mut().unwrap();
        c.clock.pause(time);
        c.frozen_hold = true;
        c.frozen_since = Some(at);
        mic.set_signal(0., 0.);
        e.tick(at);
        e.tick(at + Duration::from_secs(2));
        assert!(e.playback_paused);
        mic.set_signal(0.003, 0.12);
        e.tick(at + Duration::from_millis(2100));
        assert!(e.playback_paused);
        e.tick(at + Duration::from_millis(2700));
        assert!(!e.playback_paused);
        assert_eq!(e.current.unwrap().frozen_since, Some(at));
    }

    #[tokio::test]
    async fn lyrics_hint_rejects_another_edition_or_singer() {
        let (e, _) = rolling_mic(41.).await;
        let mut primary = e.current.unwrap().track;
        primary.provider = "shazam".into();
        let mut peer = primary.clone();
        peer.provider = "netease".into();
        peer.provider_track_id = Some("314".into());
        assert_eq!(corroborated_lyrics_id(&primary, &peer), Some(314));
        peer.title.push_str(" (Live)");
        assert!(corroborated_lyrics_id(&primary, &peer).is_none());
        peer.title = primary.title.clone();
        peer.artist = "其他歌手".into();
        assert!(corroborated_lyrics_id(&primary, &peer).is_none());
        peer.artist = "Different Singer".into();
        assert!(corroborated_lyrics_id(&primary, &peer).is_none());
    }

    #[tokio::test]
    async fn rewind_after_capture_stall_needs_enough_new_samples() {
        let (mut e, at) = rolling_mic(165.).await;
        let ring = Arc::new(audio_capture::RingBuffer::new(10.));
        ring.set_device_meta("mic".into(), "mic".into(), false, true);
        let old: Vec<f32> = (0..72000).map(|i| (i as f32 * 0.17).sin()).collect();
        ring.push(&old, at);
        e.source = ring.clone();
        e.last_clip_tail = Some(old[old.len()-16..].try_into().unwrap());
        e.on_recognition(position_reply(&e, at, Some(74.)), at);
        let later = at + Duration::from_secs(4);
        ring.push(&[0.04; 528], later);
        assert!(!e.spawn_recognition(RecPurpose::Resync, 6., later, false, true));
        let next = later + Duration::from_secs(3);
        ring.push(&vec![0.07; 48000], next);
        assert!(e.spawn_recognition(RecPurpose::Resync, 6., next, false, true));
        e.cancel_recognition();
    }

    #[tokio::test]
    async fn backward_recheck_requires_new_audio_even_without_lyrics() {
        let (mut e, at) = rolling_mic(38.36).await;
        e.on_recognition(position_reply(&e, at, Some(15.56)), at);
        let next = at + Duration::from_millis(1220);
        e.on_recognition(position_reply(&e, next, Some(16.78)), next);
        assert!(e.snapshot(next).position_secs.unwrap() > 39.);
        let later = at + Duration::from_millis(4100);
        e.on_recognition(position_reply(&e, later, Some(19.66)), later);
        assert!(e.snapshot(later).position_secs.unwrap() < 21.);
    }

    #[tokio::test]
    async fn repeated_phrase_ignores_punctuation_and_line_boundary_jitter() {
        let (mut e, at) = rolling_mic(68.).await;
        e.current.as_mut().unwrap().lyrics = Some(Arc::new(Lyrics {
            synced: parse_lrc("[00:10.00]Stay, here!\n[00:14.00]Morning\n[01:08.00]Stay here\n[01:12.30]Evening"),
            ..Default::default()
        }));
        for dt in [0, 2900, 4100] {
            let now = at + Duration::from_millis(dt);
            e.on_recognition(position_reply(&e, now, Some(10. + dt as f64 / 1000.)), now);
            assert!(e.snapshot(now).position_secs.unwrap() >= 68.);
        }
    }

    #[tokio::test]
    async fn steady_audio_survives_two_misses_then_freezes_on_third() {
        let (mut e, at) = rolling_mic(55.).await;
        e.tick(at);
        for i in 1..=3 {
            let now = at + Duration::from_secs(4 * i);
            e.tick(now - Duration::from_millis(400));
            e.on_recognition(position_reply(&e, now, None), now);
            assert_eq!(e.snapshot(now).playback_paused, i == 3);
        }
    }

    #[tokio::test]
    async fn mic_continuity_repeated_lines_need_distinguishing_audio() {
        let (mut e, at) = rolling_mic(165.31).await;
        e.current.as_mut().unwrap().lyrics = Some(Arc::new(Lyrics {
            synced: parse_lrc("[01:13.00]再次相遇\n[01:18.00]转身\n[02:44.25]再次相遇\n[02:49.25]向前"),
            ..Default::default()
        }));
        for dt in [0, 1584, 3200] {
            let now = at + Duration::from_millis(dt);
            e.on_recognition(position_reply(&e, now, Some(74.06 + dt as f64 / 1000.)), now);
            assert!(e.snapshot(now).position_secs.unwrap() > 165.);
        }
        let next = at + Duration::from_secs(5);
        e.on_recognition(position_reply(&e, next, Some(170.31)), next);
        assert!(e.current.as_ref().unwrap().pending_seek.is_none());
    }

    #[tokio::test]
    async fn mic_continuity_does_not_confirm_a_stationary_chorus_offset() {
        let (mut e, at) = rolling_mic(165.31).await;
        for dt in [0, 1600] {
            let now = at + Duration::from_millis(dt);
            e.on_recognition(position_reply(&e, now, Some(74.06)), now);
            assert!(e.snapshot(now).position_secs.unwrap() > 165.);
        }
    }

    #[tokio::test]
    async fn mic_continuity_single_drift_is_ignored_but_persistent_drift_is_corrected() {
        let (mut e, at) = rolling_mic(120.67).await;
        for (dt, pos, expected) in [(0,120.03,120.67),(6,126.67,126.67),(12,133.31,132.67),(18,139.31,139.31)] {
            let now = at + Duration::from_secs(dt);
            e.on_recognition(position_reply(&e, now, Some(pos)), now);
            assert!((e.current.as_ref().unwrap().clock.position(e.secs(now)) - expected).abs() < 0.12);
        }
    }

    #[tokio::test]
    async fn mic_continuity_translation_of_title_preserves_the_lyrics_session() {
        let (mut e, at) = rolling_mic(105.33).await;
        let current = e.current.as_mut().unwrap();
        current.track.title = "The Time of Walking On Remembrance".into();
        current.track.artist = "NELL".into();
        current.track.provider = "shazam".into();
        let id = current.lyrics_id.clone();
        let mut change = position_reply(&e, at, Some(105.34));
        let observed = &mut change.result.as_mut().unwrap().as_mut().unwrap().track;
        observed.title = "기억을 걷는 시간".into();
        observed.artist = "Nell".into();
        observed.provider = "netease".into();
        e.switch_hint = true;
        e.on_recognition(change, at);
        assert_eq!(e.current.as_ref().unwrap().lyrics_id, id);
    }

    #[tokio::test]
    async fn microphone_seek_after_steady_audio_uses_two_timely_observations() {
        let mut engine = mic_engine();
        let start = Instant::now();
        engine.tick(start);
        let seek_at = start + Duration::from_secs(10);
        engine.tick(seek_at);
        let mut initial = engine.rec_rx.recv().await.unwrap();
        initial.clip_end = seek_at;
        engine.on_recognition(initial, seek_at);
        let mut checks = 0;
        for step in 1..=80 {
            let dt = f64::from(step) / 10.0;
            let now = seek_at + Duration::from_secs_f64(dt);
            if now < engine.next_attempt { continue; }
            engine.tick(now);
            if !engine.in_flight { continue; }
            let mut result = engine.rec_rx.recv().await.unwrap();
            result.clip_end = now;
            result.result.as_mut().unwrap().as_mut().unwrap().offset_secs = 120.0 + dt;
            let received = now + Duration::from_millis(350);
            engine.on_recognition(result, received);
            checks += 1;
            let pos = engine.snapshot(received).position_secs.unwrap();
            if checks == 1 {
                assert!(pos < 40.0);
            } else {
                assert!((pos - 120.0 - dt - 0.35).abs() < 0.5);
                assert!(dt + 0.35 <= 8.0);
                return;
            }
        }
        panic!("音量平稳时快进，8 秒内仅校准 {checks} 次");
    }

    #[tokio::test]
    async fn microphone_rechecks_a_single_speed_shift_before_displaying_a_new_title() {
        let mut engine = mic_engine();
        let now = Instant::now();
        engine.tick(now);
        let at = now + Duration::from_secs(10);
        engine.tick(at);
        let mut hit = engine.rec_rx.recv().await.unwrap();
        hit.clip_end = at;
        hit.result.as_mut().unwrap().as_mut().unwrap().rate = 1.041;
        engine.on_recognition(hit, at);
        assert!(engine.current.is_none());
        engine.source = fresh_mic_segment(at + Duration::from_secs(3));
        engine.tick(at + Duration::from_secs(3));
        assert!(engine.in_flight);
        let mut second = engine.rec_rx.recv().await.unwrap();
        assert!(second.clip_secs <= 3.01);
        second.clip_end = at + Duration::from_secs(3);
        let rec = second.result.as_mut().unwrap().as_mut().unwrap();
        rec.rate = 1.041;
        rec.offset_secs += 3.1;
        engine.on_recognition(second, at + Duration::from_secs(3));
        assert!(engine.current.is_some());
    }

    #[tokio::test]
    async fn frozen_mic_rechecks_a_soft_new_variant_using_only_new_audio() {
        let mut e = mic_engine();
        let start = Instant::now();
        e.tick(start);
        let at = start + Duration::from_secs(10);
        e.tick(at);
        let mut initial = e.rec_rx.recv().await.unwrap();
        initial.clip_end = at;
        e.on_recognition(initial, at);
        let current = e.current.as_mut().unwrap();
        current.frozen_hold = true;
        current.frozen_since = Some(at);
        current.resync_misses = 5;
        e.vad.rebase(1.0);
        let first = at + Duration::from_secs(14);
        e.tick(first);
        assert!(e.in_flight);
        let mut result = e.rec_rx.recv().await.unwrap();
        result.clip_end = first;
        let hit = result.result.as_mut().unwrap().as_mut().unwrap();
        hit.track.title = "新歌".into();
        hit.rate = 1.041;
        e.on_recognition(result, first);
        assert_eq!(e.current.as_ref().unwrap().track.title, "晴天");
        e.tick(first + Duration::from_secs(2));
        assert!(!e.in_flight);
        e.source = fresh_mic_segment(first + Duration::from_secs(3));
        e.tick(first + Duration::from_secs(3));
        assert!(e.in_flight);
        assert!(e.rec_rx.recv().await.unwrap().clip_secs <= 3.01);
    }

    #[tokio::test]
    async fn skipped_budget_check_is_not_a_new_audio_observation() {
        let mut engine = mic_engine();
        let now = Instant::now();
        let last = now - Duration::from_secs(7);
        engine.last_check = last;
        for i in 0..14 {
            assert!(engine.allow_recognition_budget(last - Duration::from_secs(14 - i), true));
        }
        assert!(!engine.allow_recognition_budget(now, false));
        assert_eq!(engine.last_check, last);
    }

    #[tokio::test]
    async fn genuine_user_seek_confirmed_by_two_consistent_hits() {
        let source = Arc::new(MockSource::new_mic());
        let responses = std::collections::VecDeque::from(vec![
            (60.0, vec![]),
            // 用户手动拖至 2:00（120s），连续两次识别均落在 120s 轨道上 -> 确认跳转
            (120.0, vec![]),
            (120.2, vec![]),
            (120.4, vec![]),
        ]);
        let rec = Arc::new(SequenceOffsetRecognizer {
            responses: Mutex::new(responses),
        });
        let store = Arc::new(LocalStore::open_in_memory().unwrap());
        let lyrics_svc = Arc::new(MultiSourceLyricsService::with_providers(
            Arc::new(MockLyrics),
            Arc::new(MockLyrics),
            Some(store.clone()),
            false,
        ));

        let mut cfg = fast_cfg();
        cfg.resync_interval_secs = 0.10;
        cfg.hint_check_spacing_secs = 0.05;
        cfg.seek_confirm_threshold_secs = 4.0;
        cfg.seek_verify_clip_secs = 0.10;

        let engine = SyncEngine::new(
            cfg,
            CaptureMode::Microphone,
            source.clone(),
            RecognizerChain {
                recognizers: vec![rec],
            },
            lyrics_svc,
            Some(store),
        );
        let (cmd_tx, cmd_rx) = mpsc::channel(16);
        let (snap_tx, snap_rx) = watch::channel(engine.snapshot(Instant::now()));
        let handle = tokio::spawn(engine.run(cmd_rx, snap_tx));

        source.set_signal(0.18, 0.16);
        tokio::time::sleep(Duration::from_millis(620)).await;
        let final_pos = snap_rx.borrow().position_secs.unwrap_or(0.0);
        assert!(
            final_pos >= 119.5,
            "真实进度拖动经两次吻合复核后应跳转到 120s 附近，实得 {final_pos:.2}s"
        );

        cmd_tx.send(EngineCommand::Shutdown).await.unwrap();
        handle.await.unwrap();
    }

    #[tokio::test]
    async fn rate_budget_prevents_shazam_429_flood() {
        use std::sync::atomic::AtomicUsize;

        struct CountingRecognizer {
            calls: Arc<AtomicUsize>,
        }

        #[async_trait]
        impl Recognizer for CountingRecognizer {
            fn id(&self) -> &'static str {
                "count-mock"
            }

            async fn recognize(
                &self,
                _clip: &AudioClip,
            ) -> Result<Option<RecognitionResult>, RecognizerError> {
                self.calls.fetch_add(1, Ordering::SeqCst);
                Ok(Some(RecognitionResult {
                    track: Track {
                        title: "晴天".into(),
                        artist: "周杰伦".into(),
                        album: None,
                        duration_secs: Some(269.0),
                        isrc: None,
                        cover_url: None,
                        provider: "mock".into(),
                        provider_track_id: None,
                    },
                    offset_secs: 30.0,
                    rate: 1.0,
                    alternatives: vec![],
                    rtt_ms: 20,
                }))
            }
        }

        let calls = Arc::new(AtomicUsize::new(0));
        let source = Arc::new(MockSource::new_mic());
        let store = Arc::new(LocalStore::open_in_memory().unwrap());
        let lyrics_svc = Arc::new(MultiSourceLyricsService::with_providers(
            Arc::new(MockLyrics),
            Arc::new(MockLyrics),
            Some(store.clone()),
            false,
        ));

        let mut cfg = fast_cfg();
        cfg.resync_interval_secs = 0.04;
        cfg.rate_budget_per_min = 4;

        let engine = SyncEngine::new(
            cfg,
            CaptureMode::Microphone,
            source.clone(),
            RecognizerChain {
                recognizers: vec![Arc::new(CountingRecognizer {
                    calls: calls.clone(),
                })],
            },
            lyrics_svc,
            Some(store),
        );
        let (cmd_tx, cmd_rx) = mpsc::channel(16);
        let (snap_tx, _snap_rx) = watch::channel(engine.snapshot(Instant::now()));
        let handle = tokio::spawn(engine.run(cmd_rx, snap_tx));

        source.set_signal(0.18, 0.16);
        tokio::time::sleep(Duration::from_millis(520)).await;
        assert!(
            calls.load(Ordering::SeqCst) <= 4,
            "60 秒频控预算上限为 4 次，实际请求次数不应超限: {}",
            calls.load(Ordering::SeqCst)
        );

        cmd_tx.send(EngineCommand::Shutdown).await.unwrap();
        handle.await.unwrap();
    }

    #[tokio::test]
    async fn mic_brief_app_switch_audio_gap_does_not_freeze_song() {
        let source = Arc::new(MockSource::new_mic());
        let rec = Arc::new(MockRecognizer {
            current_song: Mutex::new(Some(("Coffee".into(), "beabadoobee".into(), 20.0, 126.0))),
            offset_bias: Mutex::new(0.0),
        });
        let store = Arc::new(LocalStore::open_in_memory().unwrap());
        let lyrics_svc = Arc::new(MultiSourceLyricsService::with_providers(
            Arc::new(MockLyrics),
            Arc::new(MockLyrics),
            Some(store.clone()),
            false,
        ));

        let mut cfg = fast_cfg();
        cfg.hold_lyrics_until_next_track = true;
        cfg.mic_hard_silence_secs = 0.35;

        let engine = SyncEngine::new(
            cfg,
            CaptureMode::Microphone,
            source.clone(),
            RecognizerChain {
                recognizers: vec![rec],
            },
            lyrics_svc,
            Some(store),
        );
        let (cmd_tx, cmd_rx) = mpsc::channel(16);
        let (snap_tx, snap_rx) = watch::channel(engine.snapshot(Instant::now()));
        let handle = tokio::spawn(engine.run(cmd_rx, snap_tx));

        source.set_signal(0.16, 0.15);
        tokio::time::sleep(Duration::from_millis(220)).await;
        assert_eq!(snap_rx.borrow().track.as_ref().unwrap().title, "Coffee");
        assert!(!snap_rx.borrow().playback_paused);

        // 模拟切后台/音频路由重启造成的 0.18s 瞬断（小于 mic_hard_silence_secs=0.35s）：不得冻结或丢歌
        source.set_signal(0.0, 0.0);
        tokio::time::sleep(Duration::from_millis(180)).await;
        source.set_signal(0.16, 0.15);
        tokio::time::sleep(Duration::from_millis(120)).await;

        let snap = snap_rx.borrow().clone();
        assert_eq!(snap.track.as_ref().unwrap().title, "Coffee");
        assert!(!snap.playback_paused, "短暂音频中断不应导致已识别歌曲冻结");
        assert!(snap.rate > 0.0);

        cmd_tx.send(EngineCommand::Shutdown).await.unwrap();
        handle.await.unwrap();
    }

    #[tokio::test]
    async fn frozen_hold_poll_clip_never_reaches_back_before_pause() {
        struct RecordingClipRec {
            match_enabled: Arc<std::sync::atomic::AtomicBool>,
            max_poll_clip_ms: Arc<std::sync::atomic::AtomicU64>,
        }

        #[async_trait::async_trait]
        impl Recognizer for RecordingClipRec {
            fn id(&self) -> &'static str {
                "recording-clip"
            }

            async fn recognize(
                &self,
                clip: &AudioClip,
            ) -> Result<Option<RecognitionResult>, RecognizerError> {
                if self.match_enabled.load(std::sync::atomic::Ordering::SeqCst) {
                    return Ok(Some(RecognitionResult {
                        track: Track {
                            title: "Coffee".into(),
                            artist: "beabadoobee".into(),
                            album: None,
                            duration_secs: Some(126.0),
                            cover_url: None,
                            isrc: None,
                            provider: "mock".into(),
                            provider_track_id: None,
                        },
                        offset_secs: 20.0,
                        rate: 1.0,
                        alternatives: Vec::new(),
                        rtt_ms: 5,
                    }));
                }
                let ms = (clip.duration_secs() * 1000.0).round() as u64;
                self.max_poll_clip_ms
                    .fetch_max(ms, std::sync::atomic::Ordering::SeqCst);
                Ok(None)
            }
        }

        let source = Arc::new(MockSource::new_mic());
        let match_enabled = Arc::new(std::sync::atomic::AtomicBool::new(true));
        let max_poll_clip_ms = Arc::new(std::sync::atomic::AtomicU64::new(0));
        let rec = Arc::new(RecordingClipRec {
            match_enabled: match_enabled.clone(),
            max_poll_clip_ms: max_poll_clip_ms.clone(),
        });
        let store = Arc::new(LocalStore::open_in_memory().unwrap());
        let lyrics_svc = Arc::new(MultiSourceLyricsService::with_providers(
            Arc::new(MockLyrics),
            Arc::new(MockLyrics),
            Some(store.clone()),
            false,
        ));

        let mut cfg = fast_cfg();
        cfg.hold_lyrics_until_next_track = true;
        cfg.max_clip_secs = 1.2;
        cfg.mic_first_clip_secs = 0.06;
        cfg.mic_resync_clip_secs = 0.12;
        cfg.mic_quick_confirm_clip_secs = 0.08;
        cfg.quiet_probe_wait_secs = 0.08;
        cfg.ended_poll_interval_secs = 0.08;

        let engine = SyncEngine::new(
            cfg,
            CaptureMode::Microphone,
            source.clone(),
            RecognizerChain {
                recognizers: vec![rec],
            },
            lyrics_svc,
            Some(store),
        );
        let (cmd_tx, cmd_rx) = mpsc::channel(16);
        let (snap_tx, snap_rx) = watch::channel(engine.snapshot(Instant::now()));
        let handle = tokio::spawn(engine.run(cmd_rx, snap_tx));

        // 锁定歌曲并稳定运行一段时间，使 active_for 远大于 resync_clip_secs
        source.set_signal(0.18, 0.15);
        tokio::time::sleep(Duration::from_millis(320)).await;
        assert_eq!(snap_rx.borrow().track.as_ref().unwrap().title, "Coffee");

        // 模拟停播只剩环境底噪：停播探测未命中冻结后，后续轮询切片不得拉取停播前的长历史（max_clip_secs=1200ms）
        match_enabled.store(false, std::sync::atomic::Ordering::SeqCst);
        source.set_signal(0.02, 0.12);
        tokio::time::sleep(Duration::from_millis(360)).await;
        assert!(snap_rx.borrow().playback_paused, "停播后应保持冻结");
        let observed_ms = max_poll_clip_ms.load(std::sync::atomic::Ordering::SeqCst);
        assert!(
            observed_ms <= 220,
            "冻结轮询切片不得倒溯至停播前旧歌（期望 <=220ms，实际 {observed_ms}ms）"
        );

        cmd_tx.send(EngineCommand::Shutdown).await.unwrap();
        handle.await.unwrap();
    }

    #[tokio::test]
    async fn ended_track_rejects_single_spurious_backward_jump_and_switches_to_next_song() {
        struct TailJumpRecognizer {
            step: Mutex<usize>,
        }

        #[async_trait]
        impl Recognizer for TailJumpRecognizer {
            fn id(&self) -> &'static str {
                "tail-jump-mock"
            }

            async fn recognize(
                &self,
                _clip: &AudioClip,
            ) -> Result<Option<RecognitionResult>, RecognizerError> {
                let mut idx = self.step.lock().unwrap();
                *idx += 1;
                let n = *idx;
                match n {
                    // 1. 锁定在尾句 104.5s（总时长 105.0s，很快自然播完冻结）
                    1 => Ok(Some(RecognitionResult {
                        track: Track {
                            title: "旧歌尾声".into(),
                            artist: "歌手甲".into(),
                            album: None,
                            duration_secs: Some(105.0),
                            cover_url: None,
                            isrc: None,
                            provider: "mock".into(),
                            provider_track_id: None,
                        },
                        offset_secs: 104.5,
                        rate: 1.0,
                        alternatives: vec![],
                        rtt_ms: 20,
                    })),
                    // 2. 曲目已播完冻结后，单次误命中旧歌前段 27.5s（类似重复尾句）-> 必须拦截保持在尾句冻结
                    2 => Ok(Some(RecognitionResult {
                        track: Track {
                            title: "旧歌尾声".into(),
                            artist: "歌手甲".into(),
                            album: None,
                            duration_secs: Some(105.0),
                            cover_url: None,
                            isrc: None,
                            provider: "mock".into(),
                            provider_track_id: None,
                        },
                        offset_secs: 27.5,
                        rate: 1.0,
                        alternatives: vec![],
                        rtt_ms: 20,
                    })),
                    // 3+. 外部已切到新歌 -> 直接无缝切歌
                    _ => Ok(Some(RecognitionResult {
                        track: Track {
                            title: "全新下一首".into(),
                            artist: "歌手乙".into(),
                            album: None,
                            duration_secs: Some(210.0),
                            cover_url: None,
                            isrc: None,
                            provider: "mock".into(),
                            provider_track_id: None,
                        },
                        offset_secs: 12.0,
                        rate: 1.0,
                        alternatives: vec![],
                        rtt_ms: 20,
                    })),
                }
            }
        }

        let source = Arc::new(MockSource::new_mic());
        let rec = Arc::new(TailJumpRecognizer {
            step: Mutex::new(0),
        });
        let store = Arc::new(LocalStore::open_in_memory().unwrap());
        let lyrics_svc = Arc::new(MultiSourceLyricsService::with_providers(
            Arc::new(MockLyrics),
            Arc::new(MockLyrics),
            Some(store.clone()),
            false,
        ));

        let mut cfg = fast_cfg();
        cfg.hold_lyrics_until_next_track = true;
        cfg.resync_interval_secs = 5.0;
        cfg.ended_poll_interval_secs = 0.08;
        cfg.hint_check_spacing_secs = 0.05;
        cfg.seek_confirm_threshold_secs = 4.0;
        cfg.seek_verify_clip_secs = 0.12;

        let engine = SyncEngine::new(
            cfg,
            CaptureMode::Microphone,
            source.clone(),
            RecognizerChain {
                recognizers: vec![rec],
            },
            lyrics_svc,
            Some(store),
        );
        let (cmd_tx, cmd_rx) = mpsc::channel(16);
        let (snap_tx, snap_rx) = watch::channel(engine.snapshot(Instant::now()));
        let handle = tokio::spawn(engine.run(cmd_rx, snap_tx));

        source.set_signal(0.18, 0.16);
        // 等待锁定 -> 播完冻结（约 2.0s）-> 单次误命中 27.5s 被拦截 -> 切到新歌
        let mut saw_new_song = false;
        for _ in 0..45 {
            tokio::time::sleep(Duration::from_millis(65)).await;
            let s = snap_rx.borrow().clone();
            if let Some(t) = s.track.as_ref() {
                if t.title == "旧歌尾声" {
                    let pos = s.position_secs.unwrap_or(0.0);
                    assert!(
                        pos >= 100.0,
                        "已播完旧歌绝不允许因单次误命中跳回前段歌词，实得 {pos:.2}s"
                    );
                } else if t.title == "全新下一首" {
                    saw_new_song = true;
                    break;
                }
            }
        }
        assert!(saw_new_song, "播完冻结后应顺利切至下一首新歌");

        cmd_tx.send(EngineCommand::Shutdown).await.unwrap();
        handle.await.unwrap();
    }

    #[tokio::test]
    async fn soft_verse_moderate_dip_confirms_with_longer_clip_and_unfreeze_skips_stale_seek_guard() {
        struct SoftVerseRecognizer {
            calls: Mutex<usize>,
        }

        #[async_trait]
        impl Recognizer for SoftVerseRecognizer {
            fn id(&self) -> &'static str {
                "soft-verse-mock"
            }

            async fn recognize(
                &self,
                clip: &AudioClip,
            ) -> Result<Option<RecognitionResult>, RecognizerError> {
                let mut c = self.calls.lock().unwrap();
                *c += 1;
                let n = *c;
                if n == 1 {
                    return Ok(Some(RecognitionResult {
                        track: Track {
                            title: "If Only".into(),
                            artist: "Tester".into(),
                            album: None,
                            duration_secs: Some(210.0),
                            cover_url: None,
                            isrc: None,
                            provider: "mock".into(),
                            provider_track_id: None,
                        },
                        offset_secs: 40.0,
                        rate: 1.0,
                        alternatives: vec![],
                        rtt_ms: 20,
                    }));
                }
                // 首次短停播探测未命中，二次长切片复核命中真实前进进度 45.2s
                if n == 2 && clip.duration_secs() < 0.14 {
                    return Ok(None);
                }
                Ok(Some(RecognitionResult {
                    track: Track {
                        title: "If Only".into(),
                        artist: "Tester".into(),
                        album: None,
                        duration_secs: Some(210.0),
                        cover_url: None,
                        isrc: None,
                        provider: "mock".into(),
                        provider_track_id: None,
                    },
                    offset_secs: 45.2,
                    rate: 1.0,
                    alternatives: vec![],
                    rtt_ms: 20,
                }))
            }
        }

        let source = Arc::new(MockSource::new_mic());
        let rec = Arc::new(SoftVerseRecognizer {
            calls: Mutex::new(0),
        });
        let store = Arc::new(LocalStore::open_in_memory().unwrap());
        let lyrics_svc = Arc::new(MultiSourceLyricsService::with_providers(
            Arc::new(MockLyrics),
            Arc::new(MockLyrics),
            Some(store.clone()),
            false,
        ));

        let mut cfg = fast_cfg();
        cfg.hold_lyrics_until_next_track = true;
        cfg.mic_first_clip_secs = 0.08;
        cfg.quiet_probe_wait_secs = 0.08;
        cfg.mic_resync_clip_secs = 0.15;
        cfg.seek_verify_clip_secs = 0.18;
        cfg.max_clip_secs = 0.22;
        cfg.resync_interval_secs = 5.0;
        cfg.hint_check_spacing_secs = 0.04;

        let engine = SyncEngine::new(
            cfg,
            CaptureMode::Microphone,
            source.clone(),
            RecognizerChain {
                recognizers: vec![rec],
            },
            lyrics_svc,
            Some(store),
        );
        let (cmd_tx, cmd_rx) = mpsc::channel(16);
        let (snap_tx, snap_rx) = watch::channel(engine.snapshot(Instant::now()));
        let handle = tokio::spawn(engine.run(cmd_rx, snap_tx));

        // 1. 强音段锁定歌曲
        source.set_signal(0.18, 0.16);
        tokio::time::sleep(Duration::from_millis(240)).await;
        assert_eq!(snap_rx.borrow().track.as_ref().unwrap().title, "If Only");

        // 2. 进入中度轻柔唱段（0.049 / 0.18 = 0.27，约 -11.3 dB，非深停播）：首次短探测未命中不得立刻冻结
        source.set_signal(0.049, 0.14);
        for _ in 0..8 {
            tokio::time::sleep(Duration::from_millis(45)).await;
            let s = snap_rx.borrow();
            assert!(!s.playback_paused, "中度轻柔唱段不应在首次短探测未命中时立刻冻结");
            assert!(s.rate > 0.0);
        }

        cmd_tx.send(EngineCommand::Shutdown).await.unwrap();
        handle.await.unwrap();
    }

    #[tokio::test]
    async fn dual_route_limits_rechecks_and_rejects_stale_hits() {
        let mut e = mic_engine();
        let start = Instant::now();
        e.handle_command(EngineCommand::SetNeteaseRecognition(true), start);
        e.tick(start);
        let at = start + Duration::from_secs(10);
        e.tick(at);
        let mut first = e.rec_rx.recv().await.unwrap();
        first.clip_end = at;
        first
            .result
            .as_mut()
            .unwrap()
            .as_mut()
            .unwrap()
            .track
            .provider = "netease".into();
        assert_eq!(e.desired_route(RecPurpose::Initial, false), Route::Both);
        e.on_recognition(first, at);
        assert_eq!(e.desired_route(RecPurpose::Resync, false), Route::Netease);
        e.current.as_mut().unwrap().resync_misses = 1;
        assert_eq!(e.desired_route(RecPurpose::Resync, false), Route::Netease);
        e.current.as_mut().unwrap().resync_misses = 2;
        assert_eq!(e.desired_route(RecPurpose::Resync, false), Route::Both);
        assert_eq!(e.desired_route(RecPurpose::Resync, true), Route::Netease);
        e.current.as_mut().unwrap().resync_misses = 0;
        e.current.as_mut().unwrap().track.provider = "shazam".into();
        assert_eq!(e.desired_route(RecPurpose::Resync, false), Route::Primary);
        e.switch_hint = true;
        assert_eq!(e.desired_route(RecPurpose::Resync, false), Route::Both);
        e.current.as_mut().unwrap().pending_seek = Some(PendingSeek {
            target_offset: 120.,
            anchor_t: 10.,
            quick_forward: false,
            precise: false,
        });
        assert_eq!(e.desired_route(RecPurpose::Resync, false), Route::Primary);
        let old = e.generation;
        e.handle_command(EngineCommand::SetNeteaseRecognition(false), at);
        assert_eq!(e.desired_route(RecPurpose::Initial, false), Route::Primary);
        e.in_flight = true;
        e.on_recognition(
            RecOutcome {
                lyrics_candidate: None,
                generation: old,
                disputed: false,
                quiet_probe: false,
                for_track: None,
                purpose: RecPurpose::Initial,
                clip_end: at,
                clip_secs: 3.,
                result: Ok(None),
            },
            at,
        );
        assert!(e.in_flight);
        assert_eq!(e.state, EngineState::Synced);
    }

    #[tokio::test]
    async fn netease_observation_preserves_measured_rate_during_resume() {
        let mut e = mic_engine();
        let now = Instant::now();
        e.tick(now);
        let at = now + Duration::from_secs(10);
        e.tick(at);
        let mut first = e.rec_rx.recv().await.unwrap();
        first.clip_end = at;
        let mut same = first.result.clone();
        e.on_recognition(first, at);
        let cur = e.current.as_mut().unwrap();
        cur.clock.set_base_rate(1.043, 10.);
        cur.clock.pause(10.);
        cur.frozen_hold = true;
        cur.frozen_since = Some(at);
        let track = cur.track.identity();
        same.as_mut().unwrap().as_mut().unwrap().track.provider = "netease".into();
        let later = at + Duration::from_secs(1);
        e.on_recognition(
            RecOutcome {
                lyrics_candidate: None,
                generation: e.generation,
                disputed: false,
                quiet_probe: false,
                for_track: Some(track),
                purpose: RecPurpose::Resync,
                clip_end: later,
                clip_secs: 3.,
                result: same,
            },
            later,
        );
        assert_eq!(e.current.as_ref().unwrap().clock.base_rate(), 1.043);
    }

    // 使用相同的采样和网络时序重放单引擎与双引擎，确保同曲大跳转不多等一轮。
    #[tokio::test]
    async fn seek_matrix_is_unchanged_with_an_extra_provider() {
        struct SilentSecond;
        #[async_trait]
        impl Recognizer for SilentSecond {
            fn id(&self) -> &'static str {
                "netease"
            }
            async fn recognize(
                &self,
                _: &AudioClip,
            ) -> Result<Option<RecognitionResult>, RecognizerError> {
                Ok(None)
            }
        }
        async fn simulate(gap: u64, seek: u64, enabled: bool, spectral_cut: bool) -> u64 {
            let mut e = mic_engine();
            let mic = Arc::new(MockSource::new_mic());
            e.source = mic.clone();
            e.recognizers = Arc::new(Dispatcher::new(RecognizerChain {
                recognizers: vec![
                    Arc::new(SequenceOffsetRecognizer {
                        responses: Mutex::new(VecDeque::from([(30.0, vec![])])),
                    }),
                    Arc::new(SilentSecond),
                ],
            }));
            let start = Instant::now();
            e.handle_command(EngineCommand::SetNeteaseRecognition(enabled), start);
            let mut pending: Option<(u64, RecOutcome)> = None;
            for ms in (0..=seek + 15000).step_by(50) {
                let now = start + Duration::from_millis(ms);
                mic.set_playing(ms < seek || ms >= seek + gap);
                if spectral_cut && ms >= seek {
                    mic.set_signal(0.15, 0.61);
                }
                if pending.as_ref().is_some_and(|(at, _)| ms >= *at) {
                    e.on_recognition(pending.take().unwrap().1, now);
                    if e.snapshot(now).position_secs.is_some_and(|x| x > 100.) {
                        return ms - seek;
                    }
                }
                e.tick(now);
                if e.in_flight && pending.is_none() {
                    let mut result = e.rec_rx.recv().await.unwrap();
                    result.clip_end = now;
                    let t = (ms as f64 - seek as f64) / 1000.;
                    result
                        .result
                        .as_mut()
                        .unwrap()
                        .as_mut()
                        .unwrap()
                        .offset_secs = if t < 2.65 + gap as f64 / 1000. {
                        30. + t
                    } else {
                        120. + t - gap as f64 / 1000.
                    };
                    pending = Some((ms + 350, result));
                }
            }
            panic!("快进后未恢复 gap={gap} seek={seek}");
        }
        for gap in [0, 250] {
            for seek in (9000..=14000).step_by(500) {
                let a = simulate(gap, seek, false, false).await;
                let b = simulate(gap, seek, true, false).await;
                println!("SEEK {gap} {seek} {a} {b}");
                assert_eq!(a, b);
                if gap > 0 {
                    assert!(a <= 4500, "短暂停顿后恢复耗时 {a}ms");
                } else {
                    let cut = simulate(0, seek, true, true).await;
                    println!("CUT {seek} {cut}");
                    assert!(cut <= 4500, "持续音色突变后恢复耗时 {cut}ms");
                }
            }
        }
    }

    #[tokio::test]
    async fn disputed_title_needs_new_samples_even_after_capture_stalls() {
        let mut engine = mic_engine();
        let start = Instant::now();
        engine.handle_command(EngineCommand::SetNeteaseRecognition(true), start);
        engine.tick(start);
        let at = start + Duration::from_secs(10);
        let ring = Arc::new(audio_capture::RingBuffer::new(10.));
        ring.set_device_meta("mic".into(), "mic".into(), false, true);
        let old: Vec<f32> = (0..64000).map(|i| (i as f32 * 0.125).sin()).collect();
        ring.push(&old, at);
        engine.source = ring.clone();
        assert!(engine.spawn_recognition(RecPurpose::Initial, 4., at, false, true));
        let mut outcome = engine.rec_rx.recv().await.unwrap();
        outcome.clip_end = at;
        outcome.disputed = true;
        let mut same = outcome.result.clone();
        let current = &same.as_ref().unwrap().as_ref().unwrap().track;
        engine.smtc = Some(MediaSessionInfo {
            title: current.title.clone(), artist: current.artist.clone(),
            album: None, app_id: String::new(), duration_secs: None,
            position_secs: None, playing: Some(true), sampled_at: at,
        });
        engine.on_recognition(outcome, at);
        assert!(engine.current.is_none());
        let now = at + Duration::from_secs(3);
        assert!(!engine.spawn_recognition(RecPurpose::Initial, 3., now, false, true));
        ring.push(&vec![0.2; 3200], at + Duration::from_millis(2700));
        assert!(!engine.spawn_recognition(RecPurpose::Initial, 3., now, false, true));
        engine.pending_switch.as_mut().unwrap().disputed = false;
        assert!(!engine.spawn_recognition(RecPurpose::Initial, 3., now, false, true));
        engine.pending_switch.as_mut().unwrap().disputed = true;
        ring.push(&vec![0.2; 44800], now);
        assert!(engine.spawn_recognition(RecPurpose::Initial, 3., now, false, true));
        let mut verified = engine.rec_rx.recv().await.unwrap();
        same.as_mut().unwrap().as_mut().unwrap().offset_secs += 3.;
        verified.result = same;
        engine.on_recognition(verified, now);
        assert!(engine.current.is_some());
    }

    #[tokio::test]
    async fn timely_rewind_does_not_become_stale_while_collecting_new_audio() {
        for (elapsed, second, accepted) in [(7000, 30.71, true), (7000, 30.99, false), (13500, 30.71, false)] {
            let (mut e, at) = rolling_mic(115.).await;
            let first = at + Duration::from_millis(elapsed);
            e.on_recognition(position_reply(&e, first, Some(28.)), first);
            let next = first + Duration::from_millis(2700);
            e.on_recognition(position_reply(&e, next, Some(second)), next);
            assert_eq!(e.snapshot(next).position_secs.unwrap() < 40., accepted);
        }
    }

    #[tokio::test]
    async fn precise_cut_needs_tight_progress_on_the_earliest_forward_check() {
        for (delta, accepted) in [(0.51, true), (0.65, false)] {
            let (mut e, at) = rolling_mic(30.).await;
            e.current.as_mut().unwrap().last_gap = Some(at);
            let first = at + Duration::from_secs(3);
            e.on_recognition(position_reply(&e, first, Some(110.)), first);
            assert!(e.next_attempt <= first + Duration::from_millis(510));
            let next = first + Duration::from_millis(510);
            e.on_recognition(position_reply(&e, next, Some(110. + delta)), next);
            assert_eq!(e.snapshot(next).position_secs.unwrap() > 100., accepted);
        }
    }

    #[tokio::test]
    async fn a_rise_during_a_post_silence_query_keeps_the_clean_audio() {
        let (mut e, at) = rolling_mic(35.).await;
        let mic = Arc::new(MockSource::new_mic());
        mic.set_signal(0.01, 0.12);
        e.source = mic.clone();
        e.vad.rebase(0.01);
        e.next_attempt = at + Duration::from_secs(10);
        for i in 1..=85 { e.tick(at + Duration::from_millis(i * 33)); }
        let end = at + Duration::from_millis(2805);
        e.current.as_mut().unwrap().last_gap = Some(at);
        e.fresh_from = at;
        e.last_check = end;
        e.switch_hint = true;
        e.in_flight = true;
        mic.set_signal(0.09, 0.55);
        for i in 7..=12 { e.tick(end + Duration::from_millis(i * 33)); }
        assert!(e.fresh_from <= end);
    }

    #[tokio::test]
    async fn persistent_level_changes_are_distinct_from_a_brief_accent() {
        for (period, changed) in [(2, false), (15, true)] {
            let (mut e, at) = rolling_mic(36.).await;
            let cur = e.current.as_mut().unwrap();
            for i in 0..21 {
                let (rms, activity) = if (6..6 + period).contains(&i) { (0.05, 0.13) } else { (0.24, 0.26) };
                let triggered = cur.changed_sound(at + Duration::from_millis(250*i), rms, activity);
                assert_eq!(triggered, changed && i == 20);
            }
            assert!(!cur.changed_sound(at + Duration::from_secs(8), 0.24, 0.26));
        }
    }

    #[tokio::test]
    async fn no_early_rewind_when_the_recording_has_competing_offsets() {
        let (mut e, at) = rolling_mic(110.).await;
        let first = at + Duration::from_secs(7);
        let mut reply = position_reply(&e, first, Some(30.));
        reply.result.as_mut().unwrap().as_mut().unwrap().alternatives.push(
            recognizer::AlternativeOffset { id: "other".into(), offset_secs: 50. }
        );
        e.on_recognition(reply, first);
        let next = first + Duration::from_millis(2700);
        e.on_recognition(position_reply(&e, next, Some(32.7)), next);
        assert!(e.snapshot(next).position_secs.unwrap() > 110.);
    }

    #[tokio::test]
    async fn rewind_without_lyrics_or_a_gap_waits_for_independent_audio() {
        for (delay, accepted) in [(2700, false), (4530, true)] {
            let (mut e, at) = rolling_mic(115.).await;
            let c = e.current.as_mut().unwrap();
            c.track.provider = "netease".into();
            c.lyrics = None;
            let first = at + Duration::from_secs(7);
            e.on_recognition(position_reply(&e, first, Some(28.)), first);
            assert_eq!(e.next_attempt, first + Duration::from_millis(4500));
            let next = first + Duration::from_millis(delay);
            let position = 28. + delay as f64 / 1000.;
            e.on_recognition(position_reply(&e, next, Some(position)), next);
            assert_eq!(e.snapshot(next).position_secs.unwrap() < 40., accepted);
        }
    }

    #[tokio::test]
    async fn intro_retry_counts_audio_recorded_during_the_request() {
        for gap in [false, true] {
            let (mut e, at) = rolling_mic(35.).await;
            if gap { e.current.as_mut().unwrap().last_gap = Some(at); }
            e.switch_hint = true;
            let end = at + Duration::from_millis(2673);
            let now = end + Duration::from_millis(350);
            let mut reply = position_reply(&e, end, None);
            reply.clip_secs = 2.673;
            e.on_recognition(reply, now);
            let start = if gap { end } else { now };
            assert_eq!(e.next_attempt, start + Duration::from_millis(1200));
            assert!(!e.snapshot(now).playback_paused);
        }
    }

    #[tokio::test]
    async fn delayed_first_check_uses_only_continuous_quiet_music() {
        for (level, stale, expect) in [(0.02, false, true), (0.15, false, false), (0.02, true, false)] {
            let (mut e, at) = rolling_mic(31.).await;
            let now = at + Duration::from_secs(11);
            let ring = Arc::new(audio_capture::RingBuffer::new(12.));
            ring.set_device_meta("mic".into(), "mic".into(), false, true);
            let data = (0..80000).map(|i| (i as f32 * 0.2).sin() * 0.02).collect::<Vec<_>>();
            let end = if stale { now - Duration::from_secs(1) } else { now };
            ring.push_with_raw(&data, &data, end);
            e.source = ring;
            let c = e.current.as_mut().unwrap();
            c.needs_initial_verify = true;
            c.weak_frames = 95;
            c.level_at = Some(now);
            c.levels.fill((level, 0.20));
            e.active_since = Some(at);
            e.sound_since = Some(now - Duration::from_secs(1));
            e.fresh_from = now - Duration::from_secs(2);
            e.last_check = at;
            e.confirm_requested = true;
            e.switch_hint = true;
            for i in 0..90 {
                let (rms, act) = if i % 12 < 6 { (0.02, 0.26) } else { (0.01, 0.19) };
                e.vad.mic_threshold(rms, act, e.cfg.mic_silence_rms);
            }
            e.tick(now);
            assert_eq!(e.in_flight, expect, "level={level}, stale={stale}");
        }
    }
}
