//! 本地音频活跃度检测（VAD）与短时能量突变检测。

/// 滑动窗口音频活跃度检测器，区分有效音乐播放、静音以及能量突变切歌信号。
#[derive(Clone, Debug)]
pub struct VadDetector {
    ema_rms: f32,
    baseline_ready: bool,
    consecutive_active: u32,
}

impl Default for VadDetector {
    fn default() -> Self {
        Self::new()
    }
}

/// 单帧 VAD 分析结果。
#[derive(Clone, Copy, Debug)]
pub struct VadReading {
    pub is_active: bool,
    pub energy_jump: bool,
    pub rms: f32,
    pub activity: f32,
}

impl VadDetector {
    pub fn new() -> Self {
        Self {
            ema_rms: 0.0,
            baseline_ready: false,
            consecutive_active: 0,
        }
    }

    pub fn reset(&mut self) {
        self.ema_rms = 0.0;
        self.baseline_ready = false;
        self.consecutive_active = 0;
    }

    /// 评估当前 RMS 与频谱活跃度，判断是否存在有效音频以及是否出现显著能量突变。
    pub fn evaluate(
        &mut self,
        rms: f32,
        spectral_activity: f32,
        rms_threshold: f32,
        activity_threshold: f32,
    ) -> VadReading {
        let is_active = rms >= rms_threshold && spectral_activity >= activity_threshold;
        let mut energy_jump = false;

        if is_active {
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
        } else {
            self.consecutive_active = 0;
            self.ema_rms *= 0.92;
        }

        VadReading {
            is_active,
            energy_jump,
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

        // 稳定音乐
        for _ in 0..20 {
            let r = vad.evaluate(0.05, 0.12, 0.002, 0.02);
            assert!(r.is_active);
            assert!(!r.energy_jump);
        }

        // 常规副歌渐强（4 倍）不误触发切歌突变
        let chorus = vad.evaluate(0.20, 0.16, 0.002, 0.02);
        assert!(chorus.is_active);
        assert!(!chorus.energy_jump);

        // 能量突然拉升 > 5.5 倍触发能量突变
        let jump = vad.evaluate(0.40, 0.22, 0.002, 0.02);
        assert!(jump.is_active);
        assert!(jump.energy_jump);
    }
}
