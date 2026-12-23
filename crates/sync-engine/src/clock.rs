//! 单调时钟与 RTT 延迟补偿、漂移最小二乘拟合校准模块。
//!
//! 全部采用纯数值计算（单调时间秒数），便于精确回放与单元测试。

/// `SyncClock::observe` 对单次静默纠偏观测的处理结果。
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Correction {
    /// 误差在平滑阈值内（默认 <= 400ms），折叠进漂移拟合或温和微调，不引起跳动。
    Smooth { error: f64 },
    /// 误差超过 400ms 且不超过 2.0s，直接修正锚点但不重载歌词。
    Step { error: f64 },
    /// 误差超过 2.0s，判定为进度拖动（Seek），重设锚点与历史观测。
    Seek { error: f64 },
}

/// 根据识曲偏移、单调时钟时间戳与延迟参数计算渲染时刻的有效歌词位置（秒）。
///
/// 关键性质：由于 `recognized_offset` 对应音频切片末尾时刻 `clip_end_secs`，
/// `now_secs - clip_end_secs` 自然包含了签名计算与全部网络往返耗时（RTT），
/// 因此锚定 `clip_end_secs` 即可精确消除网络延迟影响。
pub fn compute_effective_position(
    recognized_offset: f64,
    clip_end_secs: f64,
    now_secs: f64,
    rate: f64,
    output_latency: f64,
    lead: f64,
    manual_offset: f64,
) -> f64 {
    let elapsed = (now_secs - clip_end_secs).max(0.0);
    let song_pos = recognized_offset + rate * elapsed;
    (song_pos - output_latency + lead + manual_offset).max(0.0)
}

/// 显式按 RTT 与播放延迟参数补偿首帧位置（等价于 `now = clip_end + rtt`）。
pub fn compensate_rtt(
    recognized_offset: f64,
    rtt_secs: f64,
    rate: f64,
    output_latency: f64,
    lead: f64,
    manual_offset: f64,
) -> f64 {
    compute_effective_position(
        recognized_offset,
        0.0,
        rtt_secs.max(0.0),
        rate,
        output_latency,
        lead,
        manual_offset,
    )
}

#[derive(Debug, Clone)]
pub struct SyncClock {
    anchor_pos: f64,
    anchor_t: f64,
    rate: f64,
    base_rate: f64,
    paused_at: Option<f64>,
    observations: Vec<(f64, f64)>,
    /// 超过该误差直接步进校准（默认 0.40s）。
    pub smooth_threshold: f64,
    /// 超过该误差视为用户拖动 Seek（默认 2.0s）。
    pub seek_threshold: f64,
    /// 最小二乘速率校准允许的最大漂移比例（默认 ±2%）。
    pub max_rate_error: f64,
}

impl SyncClock {
    pub fn new(pos: f64, t: f64) -> Self {
        Self {
            anchor_pos: pos,
            anchor_t: t,
            rate: 1.0,
            base_rate: 1.0,
            paused_at: None,
            observations: vec![(t, pos)],
            smooth_threshold: 0.40,
            seek_threshold: 2.0,
            max_rate_error: 0.02,
        }
    }

    pub fn set_base_rate(&mut self, rate: f64, t: f64) {
        let clamped = rate.clamp(0.75, 1.25);
        self.anchor_pos = self.position(t);
        self.anchor_t = t;
        self.base_rate = clamped;
        self.rate = clamped;
        self.observations = vec![(t, self.anchor_pos)];
    }

    pub fn base_rate(&self) -> f64 {
        self.base_rate
    }

    pub fn rate(&self) -> f64 {
        self.rate
    }

    pub fn is_paused(&self) -> bool {
        self.paused_at.is_some()
    }

    /// 计算单调时刻 `t` 的歌曲位置（暂停时冻结在暂停瞬间）。
    pub fn position(&self, t: f64) -> f64 {
        let eff_t = self.paused_at.map_or(t, |p| p.min(t));
        self.anchor_pos + self.rate * (eff_t - self.anchor_t)
    }

    pub fn pause(&mut self, t: f64) {
        if self.paused_at.is_none() {
            self.paused_at = Some(t);
        }
    }

    pub fn resume(&mut self, t: f64) {
        if let Some(paused_t) = self.paused_at.take() {
            let frozen = self.anchor_pos + self.rate * (paused_t - self.anchor_t);
            self.anchor_pos = frozen;
            self.anchor_t = t;
            let paused_dur = (t - paused_t).max(0.0);
            for obs in &mut self.observations {
                obs.0 += paused_dur;
            }
        }
    }

    /// 融合一次新的识曲时间观测 `(pos, t)` 并返回采取的校准方式。
    pub fn observe(&mut self, pos: f64, t: f64) -> Correction {
        if self.paused_at.is_some() {
            self.resume(t);
        }
        let predicted = self.position(t);
        let error = pos - predicted;

        if error.abs() > self.seek_threshold {
            self.anchor_pos = pos;
            self.anchor_t = t;
            self.rate = self.base_rate;
            self.observations = vec![(t, pos)];
            return Correction::Seek { error };
        }

        if error.abs() > self.smooth_threshold {
            self.anchor_pos = pos;
            self.anchor_t = t;
            self.observations = vec![(t, pos)];
            return Correction::Step { error };
        }

        self.observations.push((t, pos));
        if self.observations.len() > 8 {
            self.observations.remove(0);
        }

        let span = self
            .observations
            .last()
            .map(|o| o.0)
            .unwrap_or(t)
            - self.observations[0].0;

        if self.observations.len() >= 3 && span >= 20.0 {
            let (intercept, slope) = linear_fit(&self.observations);
            let min_rate = self.base_rate * (1.0 - self.max_rate_error);
            let max_rate = self.base_rate * (1.0 + self.max_rate_error);
            self.rate = slope.clamp(min_rate, max_rate);
            self.anchor_pos = intercept + slope * t;
            self.anchor_t = t;
        } else {
            // 观测点不足时按 0.6 阻尼温和吸收误差，避免小噪声引发视觉跳动
            self.anchor_pos = predicted + error * 0.6;
            self.anchor_t = t;
        }

        Correction::Smooth { error }
    }
}

/// 最小二乘直线拟合 `pos = intercept + slope * t`。
fn linear_fit(points: &[(f64, f64)]) -> (f64, f64) {
    let n = points.len() as f64;
    let mean_t = points.iter().map(|p| p.0).sum::<f64>() / n;
    let mean_p = points.iter().map(|p| p.1).sum::<f64>() / n;
    let mut num = 0.0;
    let mut den = 0.0;
    for (t, p) in points {
        let dt = t - mean_t;
        num += dt * (p - mean_p);
        den += dt * dt;
    }
    let slope = if den > 1e-9 { num / den } else { 1.0 };
    (mean_p - slope * mean_t, slope)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rtt_compensation_cancels_network_delay_accurately() {
        // 切片末尾对应歌曲 45.0s；网络 RTT 耗时 0.82s；有线输出延迟 30ms；阅读提前 150ms；手动偏移 +100ms
        let pos = compensate_rtt(45.0, 0.82, 1.0, 0.03, 0.15, 0.10);
        // 理论值: 45.0 + 0.82 - 0.03 + 0.15 + 0.10 = 46.04s
        assert!((pos - 46.04).abs() < 1e-9);
    }

    #[test]
    fn smooth_step_and_seek_thresholds_work_as_designed() {
        let mut clock = SyncClock::new(20.0, 0.0);
        // 150ms 误差 -> Smooth
        assert!(matches!(clock.observe(30.15, 10.0), Correction::Smooth { .. }));
        // 650ms 误差 -> Step (>400ms, <=2.0s)
        assert!(matches!(clock.observe(40.80, 20.0), Correction::Step { .. }));
        assert!((clock.position(21.0) - 41.80).abs() < 1e-6);
        // 45s 偏差 -> Seek (>2.0s)
        assert!(matches!(clock.observe(95.0, 30.0), Correction::Seek { .. }));
        assert!((clock.position(32.0) - 97.0).abs() < 1e-6);
    }

    #[test]
    fn least_squares_converges_on_playback_rate_drift() {
        // 真实播放器偏快 0.3% 且每次测量含 ±80ms 抖动
        let truth = |t: f64| 15.0 + 1.003 * t;
        let noise = [0.06, -0.07, 0.05, -0.04, 0.08, -0.03, 0.02, -0.05];
        let mut clock = SyncClock::new(truth(0.0) + 0.05, 0.0);
        for (idx, n) in noise.iter().enumerate() {
            let t = 30.0 * (idx + 1) as f64;
            let corr = clock.observe(truth(t) + n, t);
            assert!(matches!(corr, Correction::Smooth { .. }));
        }
        let check_t = 260.0;
        let err = (clock.position(check_t) - truth(check_t)).abs();
        assert!(err < 0.15, "收敛误差过大: {err}");
        assert!((clock.rate() - 1.003).abs() < 0.002, "速率未收敛: {}", clock.rate());
    }

    #[test]
    fn pause_freezes_clock_and_resume_preserves_continuity() {
        let mut clock = SyncClock::new(10.0, 0.0);
        clock.pause(5.0);
        assert!((clock.position(100.0) - 15.0).abs() < 1e-9);
        clock.resume(100.0);
        assert!((clock.position(104.0) - 19.0).abs() < 1e-9);
    }
}
