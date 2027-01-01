//! 本地音频活跃度检测（VAD）与短时能量突变/骤降检测。

/// 滑动窗口音频活跃度检测器，区分有效音乐播放、静音、能量骤升以及相对基线的音量骤降。
#[derive(Clone, Debug)]
pub struct VadDetector {
    ema_rms: f32,
    baseline_ready: bool,
    slow_rms: f32,
    slow_ready: bool,
    in_dip: bool,
    consecutive_active: u32,
    quiet_music: QuietMusic,
}

impl Default for VadDetector {
    fn default() -> Self {
        Self::new()
    }
}

/// 低电平时观察约两秒内的起伏。只把多次同时出现的频谱和响度变化当作弱音乐。
#[derive(Default, Clone, Debug)]
struct QuietMusic {
    samples: [(f32, f32); 20],
    tick: usize,
    filled: usize,
    active: bool,
}

impl QuietMusic {
    fn observe(&mut self, rms: f32, activity: f32, floor: f32) {
        self.tick = (self.tick + 1) % (self.samples.len() * 3);
        if !self.tick.is_multiple_of(3) { return; }
        self.samples[self.tick / 3] = (rms, activity);
        self.filled = (self.filled + 1).min(self.samples.len());
        let mut usable = 0;
        let mut edges = 0;
        let mut changes = 0;
        let mut last = self.samples[self.tick / 3];
        for i in 1..self.filled {
            let (level, act) = self.samples[(self.tick / 3 + self.samples.len() - i) % self.samples.len()];
            if level >= floor * 0.34 && act > 0.025 {
                usable += 1;
                if last.0 >= floor * 0.34 {
                    if last.0.max(level) > last.0.min(level) * 1.16 { edges += 1; }
                    if (last.1 - act).abs() > 0.024 { changes += 1; }
                }
            }
            last = (level, act);
        }
        self.active = (usable >= 12 && edges >= 2 && changes >= 2)
            || (self.active && usable >= 10 && edges >= 1 && changes >= 1);
    }
}

/// 单帧 VAD 分析结果。
#[derive(Clone, Copy, Debug)]
pub struct VadReading {
    pub is_active: bool,
    pub energy_jump: bool,
    /// 麦克风拾音期间能量相对近期音乐基线骤降（约 -10.5 dB 以下），触发停播探测确认。
    pub dip: bool,
    /// 相对近期音乐慢基线的深度骤降（约 -12 dB 以下，对应真实停播跌至底噪而非轻柔唱段）。
    pub deep_dip: bool,
    pub rms: f32,
    pub activity: f32,
}

impl VadDetector {
    pub fn new() -> Self {
        Self {
            ema_rms: 0.0,
            baseline_ready: false,
            slow_rms: 0.0,
            slow_ready: false,
            in_dip: false,
            consecutive_active: 0,
            quiet_music: QuietMusic::default(),
        }
    }

    pub(crate) fn music_motion(&self) -> bool { self.quiet_music.active }

    // 弱段复核还考虑两秒内较慢的音色变化，首识维持原来的短时判断。
    pub(crate) fn sustained_motion(&self) -> bool {
        let q = &self.quiet_music;
        if q.active { return true; }
        if q.filled < q.samples.len() { return false; }
        let mut low = 1.0f32;
        let mut high = 0.0f32;
        let mut changes = 0;
        for i in 1..q.samples.len() {
            let idx = (q.tick / 3 + i) % q.samples.len();
            let (a, activity) = q.samples[idx];
            let b = q.samples[(idx + 1) % q.samples.len()].0;
            low = low.min(activity);
            high = high.max(activity);
            if a.max(b) > a.min(b) * 1.25 { changes += 1; }
        }
        changes >= 3 && high - low >= 0.035
    }

    pub(crate) fn mic_threshold(&mut self, rms: f32, activity: f32, floor: f32) -> f32 {
        self.quiet_music.observe(rms, activity, floor);
        if self.quiet_music.active && activity > 0.025 { floor * 0.34 } else { floor }
    }

    pub fn reset(&mut self) {
        self.quiet_music = QuietMusic::default();
        self.ema_rms = 0.0;
        self.baseline_ready = false;
        self.slow_rms = 0.0;
        self.slow_ready = false;
        self.in_dip = false;
        self.consecutive_active = 0;
    }

    /// 识曲确认当前轻柔段仍为在播曲目时，将慢基线平滑校准至当前响度，避免反复触发停播探测。
    pub fn rebase(&mut self, rms: f32) {
        if rms.is_finite() && rms > 0.0 {
            self.slow_rms = rms;
            self.slow_ready = true;
            self.ema_rms = rms;
            self.baseline_ready = true;
        }
        self.in_dip = false;
    }

    /// 评估当前 RMS 与频谱活跃度，判断是否存在有效音频、能量骤升或相对基线骤降。
    pub fn evaluate(
        &mut self,
        rms: f32,
        spectral_activity: f32,
        rms_threshold: f32,
        activity_threshold: f32,
    ) -> VadReading {
        let is_active = rms >= rms_threshold && spectral_activity >= activity_threshold;
        let mut energy_jump = false;
        // 相对骤降采用迟滞门限（进入 -10.5 dB，退出 -8.4 dB）：
        // 避免流行歌主副歌间常见的 -8~-10 dB 强弱落差误入骤降态，同时稳定捕捉停播跌落底噪
        let dip_ratio = if self.in_dip { 0.38 } else { 0.30 };
        let dip = is_active
            && self.slow_ready
            && self.slow_rms > rms_threshold * 4.0
            && rms < self.slow_rms * dip_ratio;
        let deep_dip = dip && rms < self.slow_rms * 0.25;
        self.in_dip = dip;

        if is_active && !dip {
            self.consecutive_active = self.consecutive_active.saturating_add(1);
            if self.baseline_ready && self.ema_rms > rms_threshold * 1.5 {
                let ratio = rms / self.ema_rms;
                // 能量骤升超过 5.5 倍（约 +14.8 dB）视为潜在切歌或剧烈场景切换信号，避免正常副歌高潮误触发重识
                if ratio >= 5.5 && self.consecutive_active > 10 {
                    energy_jump = true;
                }
            }
            if !self.baseline_ready {
                self.ema_rms = rms;
                self.baseline_ready = true;
            } else {
                self.ema_rms = self.ema_rms * 0.94 + rms * 0.06;
            }
            if !self.slow_ready {
                self.slow_rms = rms;
                self.slow_ready = true;
            } else if rms > self.slow_rms {
                // 音量回升时快速重建音乐基线，避免轻音过后无法迅速捕捉停播骤降
                self.slow_rms = self.slow_rms * 0.92 + rms * 0.08;
            } else {
                self.slow_rms = self.slow_rms * 0.985 + rms * 0.015;
            }
        } else if dip {
            // 骤降期间极慢衰减慢基线，稳稳撑过完整停播探测窗口
            self.consecutive_active = 0;
            self.ema_rms = self.ema_rms * 0.94 + rms * 0.06;
            self.slow_rms *= 0.9992;
        } else {
            self.consecutive_active = 0;
            self.ema_rms *= 0.92;
            self.slow_rms *= 0.995;
        }

        VadReading {
            is_active,
            energy_jump,
            dip,
            deep_dip,
            rms,
            activity: spectral_activity,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn detects_active_audio_and_energy_jump() {
        let mut vad = VadDetector::new();
        // 静音保持非活跃
        let silent = vad.evaluate(0.0001, 0.0, 0.002, 0.02);
        assert!(!silent.is_active);
        assert!(!silent.energy_jump);
        assert!(!silent.dip);

        // 稳定音乐
        for _ in 0..20 {
            let r = vad.evaluate(0.05, 0.12, 0.002, 0.02);
            assert!(r.is_active);
            assert!(!r.energy_jump);
            assert!(!r.dip);
        }

        // 常规副歌渐强（4 倍）不误触发切歌突变
        let chorus = vad.evaluate(0.20, 0.16, 0.002, 0.02);
        assert!(chorus.is_active);
        assert!(!chorus.energy_jump);
        assert!(!chorus.dip);

        // 能量突然拉升 > 5.5 倍触发能量突变
        let jump = vad.evaluate(0.40, 0.22, 0.002, 0.02);
        assert!(jump.is_active);
        assert!(jump.energy_jump);
        assert!(!jump.dip);
    }

    #[test]
    fn detects_relative_dip_during_mic_stop_and_recovers() {
        let mut vad = VadDetector::new();
        for _ in 0..40 {
            let r = vad.evaluate(0.16, 0.15, 0.0003, 0.008);
            assert!(r.is_active);
            assert!(!r.dip);
        }

        // 常规乐句轻柔回落（-9.5 dB）不得误触发相对骤降
        let soft_passage = vad.evaluate(0.054, 0.14, 0.0003, 0.008);
        assert!(soft_passage.is_active);
        assert!(!soft_passage.dip);

        // 音乐停播跌至环境底噪：仍高于绝对静音门限，但相对基线骤降持续超过探测窗口
        for _ in 0..120 {
            let r = vad.evaluate(0.012, 0.08, 0.0003, 0.008);
            assert!(r.is_active);
            assert!(r.dip);
            assert!(r.deep_dip);
        }

        // 新歌响起立即退出骤降态
        let resumed = vad.evaluate(0.12, 0.14, 0.0003, 0.008);
        assert!(resumed.is_active);
        assert!(!resumed.dip);
    }

    #[test]
    fn holds_dip_baseline_through_probe_window_in_moderate_snr() {
        let mut vad = VadDetector::new();
        for _ in 0..45 {
            let r = vad.evaluate(0.055, 0.14, 0.0003, 0.008);
            assert!(r.is_active);
            assert!(!r.dip);
        }

        // 中等信噪比（约 14 dB）停播后，慢基线需撑过完整 3.3 秒（100 帧）停播探测窗口
        for frame in 0..100 {
            let r = vad.evaluate(0.011, 0.09, 0.0003, 0.008);
            assert!(r.is_active);
            assert!(r.dip, "第 {frame} 帧提前退出了相对骤降状态");
        }
    }
}

/// 仅观察已经计算的活跃度，短促的打击乐和单帧噪声不应引起联网检查。
#[derive(Default)]
pub(crate) struct TimbreChange {
    baseline: f32,
    level: f32,
    frames: u16,
    streak: i8,
    history: [(f32, f32); 8],
    next: usize,
    rise: u8,
    pub(crate) strong_cut: bool,
    pub(crate) contrast: bool,
}

impl TimbreChange {
    pub(crate) fn simultaneous_rise(&self) -> bool {
        self.rise == 2
    }

    pub(crate) fn observe(&mut self, activity: f32, rms: f32) -> bool {
        if self.frames == 0 {
            self.baseline = activity;
            self.level = rms;
        }
        // 麦克风统计覆盖约 250 毫秒，跨窗口比较，避免渐变平均值掩盖突然快进。
        let changed = self.frames > 24 && self.history.iter().any(|&(old, act)| {
            old > 0. && rms > old * 2.2 && activity - act > 0.10
        });
        let (old, act) = self.history[self.next];
        self.contrast = self.frames > 24 && old > 0.
            && ((activity - act).abs() > 0.075
                || (rms.max(old) > rms.min(old) * 1.6 && (activity - act).abs() > 0.03));
        self.history[self.next] = (rms, activity);
        self.next = (self.next + 1) % self.history.len();
        if changed {
            self.rise = self.rise.saturating_add(1);
        } else {
            self.rise = 0;
        }
        let delta = activity - self.baseline;
        self.frames = self.frames.saturating_add(1);
        let surge = rms > 3.2 * self.level && self.level > 0.;
        self.strong_cut = surge || delta.abs() >= 0.40;
        let spectral_cut = delta.abs() >= 0.26;
        if self.frames > 24 && (spectral_cut || surge) {
            let direction = if surge || delta > 0. { 1 } else { -1 };
            self.streak = if self.streak.signum() == direction {
                self.streak + direction
            } else {
                direction
            };
            if self.streak.abs() >= 5 {
                self.baseline = activity;
                self.level = rms;
                self.streak = 0;
                return true;
            }
        } else {
            self.streak = 0;
            self.baseline += 0.12 * delta;
            self.level += 0.12 * (rms - self.level);
        }
        self.rise == 2
    }
}

#[cfg(test)]
mod change_tests {
    use super::*;

    #[test]
    fn simultaneous_increase_needs_two_frames() {
        let mut detector = TimbreChange::default();
        for _ in 0..32 {
            assert!(!detector.observe(0.1, 0.01));
        }
        assert!(!detector.observe(0.24, 0.025));
        assert!(!detector.observe(0.1, 0.01));
        assert!(!detector.observe(0.24, 0.025));
        assert!(detector.observe(0.24, 0.025));
        assert!(detector.simultaneous_rise());
        assert!(!detector.observe(0.24, 0.025));
    }

    #[test]
    fn a_short_transient_never_triggers_a_check() {
        let mut detector = TimbreChange::default();
        for x in [0.2; 40].into_iter().chain([0.7; 4]).chain([0.2; 20]) {
            assert!(!detector.observe(x, 0.1));
        }
        assert_eq!((0..40).filter(|_| detector.observe(0.62, 0.1)).count(), 1);
    }
}
