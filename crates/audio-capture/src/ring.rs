//! 统一音频缓冲、能量检测与麦克风增益/底噪门限处理。

use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Mutex;
use std::time::{Duration, Instant};

/// 识曲内核与音频采集统一使用的采样率（16 kHz 单声道）。
pub const SAMPLE_RATE: u32 = 16_000;

/// 传给识曲内核的一段 16 kHz 单声道音频切片，附带单调时钟起止时间。
#[derive(Clone, Debug)]
pub struct AudioClip {
    pub samples: Vec<f32>,
    /// 切片首样本估算采集时间（单调时钟）。
    pub start: Instant,
    /// 切片末样本采集时间（单调时钟）。
    pub end: Instant,
    /// 采集来源设备标识。
    pub device_id: String,
    /// 是否来自麦克风。
    pub is_microphone: bool,
}

impl AudioClip {
    pub fn duration_secs(&self) -> f64 {
        self.samples.len() as f64 / SAMPLE_RATE as f64
    }

    pub fn rms(&self) -> f32 {
        rms(&self.samples)
    }

    /// 评估音频切片的频谱/过零活跃度，用于区分有效音乐与纯低频电流底噪。
    pub fn spectral_activity(&self) -> f32 {
        spectral_activity(&self.samples)
    }

    /// 将较轻的音频（如环境麦克风采集）平滑归一化到目标峰值 ~0.8，避免 16-bit 量化损失细节。
    /// 麦克风切片采用抗瞬态尖峰参考值，防止偶发敲击或按键爆音压低整段歌曲电平。
    pub fn normalized(mut self) -> Self {
        let peak = self.samples.iter().fold(0.0f32, |m, s| m.max(s.abs()));
        if peak <= 1e-4 {
            return self;
        }
        let ref_peak = if self.is_microphone {
            let mut block_peaks: Vec<f32> = self
                .samples
                .as_chunks::<800>()
                .0
                .iter()
                .map(|chunk| chunk.iter().fold(0.0f32, |m, s| m.max(s.abs())))
                .collect();
            if block_peaks.len() >= 5 {
                block_peaks.sort_by(|a, b| a.total_cmp(b));
                let idx = ((block_peaks.len() - 1) * 9) / 10;
                block_peaks[idx]
            } else {
                peak
            }
        } else {
            peak
        };
        if ref_peak <= 1e-4 {
            return self;
        }
        if ref_peak < 0.55 {
            let gain = (0.8 / ref_peak).min(64.0);
            for sample in &mut self.samples {
                *sample = (*sample * gain).clamp(-0.98, 0.98);
            }
        }
        self
    }

    /// 编码为标准 16-bit PCM WAV 字节流（用于诊断或外部识别接口）。
    pub fn to_wav(&self) -> Vec<u8> {
        encode_wav(&self.samples, SAMPLE_RATE)
    }
}

/// 计算单声道样本均方根能量（RMS）。
pub fn rms(samples: &[f32]) -> f32 {
    if samples.is_empty() {
        return 0.0;
    }
    let sum_sq: f32 = samples.iter().map(|s| s * s).sum();
    (sum_sq / samples.len() as f32).sqrt()
}

/// 计算简化频谱活跃度（结合过零率与相邻样本一阶差分能量比）。
/// 纯直流偏置或极低频 50Hz 嗡鸣返回接近 0；音乐或人声返回明显大于 0.03 的活跃度。
pub fn spectral_activity(samples: &[f32]) -> f32 {
    if samples.len() < 4 {
        return 0.0;
    }
    let energy = rms(samples);
    if energy < 1e-5 {
        return 0.0;
    }
    let mut zero_crossings = 0usize;
    let mut diff_sq_sum = 0.0f32;
    for pair in samples.windows(2) {
        if (pair[0] >= 0.0 && pair[1] < 0.0) || (pair[0] < 0.0 && pair[1] >= 0.0) {
            zero_crossings += 1;
        }
        let d = pair[1] - pair[0];
        diff_sq_sum += d * d;
    }
    let zcr = zero_crossings as f32 / (samples.len() - 1) as f32;
    let diff_rms = (diff_sq_sum / (samples.len() - 1) as f32).sqrt();
    let high_freq_ratio = (diff_rms / (energy + 1e-6)).min(2.0) * 0.5;
    (zcr * 1.5 + high_freq_ratio * 0.5).clamp(0.0, 1.0)
}

/// 麦克风基础自适应底噪门限与增益归一化器。
pub struct MicProcessor {
    noise_floor: f32,
    smooth_gain: f32,
    gate_threshold_ratio: f32,
}

impl Default for MicProcessor {
    fn default() -> Self {
        Self::new()
    }
}

impl MicProcessor {
    pub fn new() -> Self {
        Self {
            noise_floor: 0.0004,
            smooth_gain: 1.0,
            gate_threshold_ratio: 1.8,
        }
    }

    /// 原地执行软底噪门限衰减与平滑自动增益控制，兼顾环境轻音与强音防削波。
    pub fn process(&mut self, samples: &mut [f32]) {
        if samples.is_empty() {
            return;
        }
        let frame_rms = rms(samples);
        let peak = samples.iter().fold(0.0f32, |m, s| m.max(s.abs()));

        // 缓慢跟踪低能量段作为环境底噪估计
        if frame_rms < self.noise_floor * 2.5 {
            self.noise_floor = (self.noise_floor * 0.98 + frame_rms * 0.02).clamp(0.0001, 0.015);
        } else {
            self.noise_floor = (self.noise_floor * 0.9995 + frame_rms * 0.0005).clamp(0.0001, 0.015);
        }

        let gate_level = (self.noise_floor * self.gate_threshold_ratio).max(0.0002);
        if frame_rms < gate_level {
            // 软门限衰减而非硬截断，保留轻柔演唱段落同时压低持续环境底噪
            let atten = (frame_rms / gate_level).powi(2).clamp(0.18, 1.0);
            for s in samples.iter_mut() {
                *s *= atten;
            }
            return;
        }

        // 活跃段目标峰值向 0.45 缓慢靠拢（留足余量防削波）
        let target_gain = if peak > 1e-4 {
            (0.45 / peak).clamp(0.5, 12.0)
        } else {
            1.0
        };
        let alpha = if target_gain < self.smooth_gain { 0.35 } else { 0.08 };
        self.smooth_gain += (target_gain - self.smooth_gain) * alpha;

        for s in samples.iter_mut() {
            *s = (*s * self.smooth_gain).clamp(-0.98, 0.98);
        }
    }

    pub fn noise_floor(&self) -> f32 {
        self.noise_floor
    }
}

/// 麦克风线性一阶高通去直流与低频风噪滤波器（16 kHz 下截止约 110 Hz）。
///
/// 在不压缩真实声压动态、不扭曲 250 Hz ~ 5.5 kHz 音乐声纹包络的前提下，
/// 消除手机或桌面麦克风的直流偏置、50/60 Hz 交流嗡鸣与低频喷麦噪声。
pub struct MicHighPass {
    alpha: f32,
    prev_in: f32,
    prev_out: f32,
}

impl Default for MicHighPass {
    fn default() -> Self {
        Self::new()
    }
}

impl MicHighPass {
    pub fn new() -> Self {
        // 16 kHz 下截止 110 Hz: alpha = 1 / (1 + 2 * pi * fc / fs) ≈ 0.9586
        let rc = 1.0 / (2.0 * std::f32::consts::PI * 110.0);
        let dt = 1.0 / SAMPLE_RATE as f32;
        let alpha = rc / (rc + dt);
        Self {
            alpha,
            prev_in: 0.0,
            prev_out: 0.0,
        }
    }

    pub fn reset(&mut self) {
        self.prev_in = 0.0;
        self.prev_out = 0.0;
    }

    pub fn process(&mut self, samples: &mut [f32]) {
        let a = self.alpha;
        let mut x_prev = self.prev_in;
        let mut y_prev = self.prev_out;
        for sample in samples.iter_mut() {
            let x = if sample.is_finite() { *sample } else { 0.0 };
            let y = a * (y_prev + x - x_prev);
            *sample = y.clamp(-1.0, 1.0);
            x_prev = x;
            y_prev = y;
        }
        self.prev_in = x_prev;
        self.prev_out = y_prev;
    }
}

pub fn encode_wav(samples: &[f32], rate: u32) -> Vec<u8> {
    let data_len = (samples.len() * 2) as u32;
    let mut b = Vec::with_capacity(44 + data_len as usize);
    b.extend_from_slice(b"RIFF");
    b.extend_from_slice(&(36 + data_len).to_le_bytes());
    b.extend_from_slice(b"WAVEfmt ");
    b.extend_from_slice(&16u32.to_le_bytes());
    b.extend_from_slice(&1u16.to_le_bytes());
    b.extend_from_slice(&1u16.to_le_bytes());
    b.extend_from_slice(&rate.to_le_bytes());
    b.extend_from_slice(&(rate * 2).to_le_bytes());
    b.extend_from_slice(&2u16.to_le_bytes());
    b.extend_from_slice(&16u16.to_le_bytes());
    b.extend_from_slice(b"data");
    b.extend_from_slice(&data_len.to_le_bytes());
    for s in samples {
        let q = (s.clamp(-1.0, 1.0) * i16::MAX as f32) as i16;
        b.extend_from_slice(&q.to_le_bytes());
    }
    b
}

/// 统一音频采集源抽象接口，方便引擎与单元测试解耦。
pub trait AudioSource: Send + Sync {
    /// 获取最近 `secs` 秒的 16 kHz 单声道音频切片。
    fn latest(&self, secs: f64) -> Option<AudioClip>;

    /// 获取最近 250ms 的音量 RMS，用于静音与状态判定。
    fn level(&self) -> f32 {
        self.latest(0.25).map(|c| c.rms()).unwrap_or(0.0)
    }

    /// 获取最近 250ms 的频谱活跃度。
    fn activity(&self) -> f32 {
        self.latest(0.25)
            .map(|c| c.spectral_activity())
            .unwrap_or(0.0)
    }

    /// 当前采集错误（设备拔出、无权限等），恢复后返回 `None`。
    fn error(&self) -> Option<String> {
        None
    }

    /// 当前采集流是否来自蓝牙输出设备（用于自动应用蓝牙声画延迟补偿）。
    fn is_bluetooth(&self) -> bool {
        false
    }

    /// 当前是否为麦克风输入模式。
    fn is_microphone(&self) -> bool {
        false
    }

    /// 当前活跃音频设备 ID（用于按输出设备持久化手动偏移）。
    fn active_device_id(&self) -> String {
        "default".to_string()
    }

    /// 当前活跃音频设备显示名。
    fn active_device_name(&self) -> String {
        String::new()
    }
}

/// 空音频源（用于手动暂停监听或纯播放器模式）。
pub struct NoAudio;

impl AudioSource for NoAudio {
    fn latest(&self, secs: f64) -> Option<AudioClip> {
        let _ = secs;
        None
    }

    fn active_device_id(&self) -> String {
        String::new()
    }
}

/// 线程安全的 16 kHz 环形缓冲区，承载采集线程与同步引擎之间的数据流。
pub struct RingBuffer {
    inner: Mutex<RingInner>,
    capacity: usize,
    bluetooth: AtomicBool,
    microphone: AtomicBool,
}

struct RingInner {
    samples: VecDeque<f32>,
    last_push: Option<Instant>,
    error: Option<String>,
    device_id: String,
    device_name: String,
}

impl RingBuffer {
    pub fn new(seconds: f64) -> Self {
        let capacity = (seconds * SAMPLE_RATE as f64).max(1600.0) as usize;
        Self {
            inner: Mutex::new(RingInner {
                samples: VecDeque::with_capacity(capacity),
                last_push: None,
                error: None,
                device_id: "default".to_string(),
                device_name: String::new(),
            }),
            capacity,
            bluetooth: AtomicBool::new(false),
            microphone: AtomicBool::new(false),
        }
    }

    pub fn set_device_meta(&self, id: String, name: String, is_bluetooth: bool, is_microphone: bool) {
        self.bluetooth.store(is_bluetooth, Ordering::Relaxed);
        self.microphone.store(is_microphone, Ordering::Relaxed);
        if let Ok(mut guard) = self.inner.lock() {
            guard.device_id = id;
            guard.device_name = name;
        }
    }

    pub fn push(&self, samples: &[f32], at: Instant) {
        if let Ok(mut guard) = self.inner.lock() {
            for &s in samples {
                if guard.samples.len() >= self.capacity {
                    guard.samples.pop_front();
                }
                guard.samples.push_back(s);
            }
            guard.last_push = Some(at);
            guard.error = None;
        }
    }

    /// 在系统静音导致 WASAPI Loopback 无帧回调时补充零值静音帧，保证时间轴不卡死。
    pub fn push_silence(&self, count: usize, at: Instant) {
        if count == 0 {
            return;
        }
        let capped = count.min(self.capacity);
        if let Ok(mut guard) = self.inner.lock() {
            for _ in 0..capped {
                if guard.samples.len() >= self.capacity {
                    guard.samples.pop_front();
                }
                guard.samples.push_back(0.0);
            }
            guard.last_push = Some(at);
            guard.error = None;
        }
    }

    pub fn set_error(&self, message: impl Into<String>) {
        if let Ok(mut guard) = self.inner.lock() {
            guard.error = Some(message.into());
        }
    }

    pub fn clear_error(&self) {
        if let Ok(mut guard) = self.inner.lock() {
            guard.error = None;
        }
    }

    pub fn clear(&self) {
        if let Ok(mut guard) = self.inner.lock() {
            guard.samples.clear();
            guard.last_push = None;
        }
    }
}

impl AudioSource for RingBuffer {
    fn latest(&self, secs: f64) -> Option<AudioClip> {
        let guard = self.inner.lock().ok()?;
        let end = guard.last_push?;
        // 超过 1.2 秒未推入任何样本（包括静音补帧）说明采集流已断流
        if end.elapsed() > Duration::from_millis(1200) {
            return None;
        }
        let wanted = ((secs * SAMPLE_RATE as f64) as usize).min(guard.samples.len());
        if wanted == 0 {
            return None;
        }
        let start_idx = guard.samples.len() - wanted;
        let samples: Vec<f32> = guard.samples.range(start_idx..).copied().collect();
        let dur = Duration::from_secs_f64(samples.len() as f64 / SAMPLE_RATE as f64);
        let start = end.checked_sub(dur).unwrap_or(end);
        Some(AudioClip {
            samples,
            start,
            end,
            device_id: guard.device_id.clone(),
            is_microphone: self.is_microphone(),
        })
    }

    fn error(&self) -> Option<String> {
        self.inner.lock().ok().and_then(|g| g.error.clone())
    }

    fn is_bluetooth(&self) -> bool {
        self.bluetooth.load(Ordering::Relaxed)
    }

    fn is_microphone(&self) -> bool {
        self.microphone.load(Ordering::Relaxed)
    }

    fn active_device_id(&self) -> String {
        self.inner
            .lock()
            .ok()
            .map(|g| g.device_id.clone())
            .unwrap_or_else(|| "default".to_string())
    }

    fn active_device_name(&self) -> String {
        self.inner
            .lock()
            .ok()
            .map(|g| g.device_name.clone())
            .unwrap_or_default()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ring_buffer_retains_latest_and_handles_silence_padding() {
        let ring = RingBuffer::new(1.0);
        let now = Instant::now();
        ring.push(&vec![0.25; 10_000], now);
        ring.push_silence(8_000, now);
        let clip = ring.latest(2.0).unwrap();
        assert_eq!(clip.samples.len(), 16_000);
        assert!((clip.samples[0] - 0.25).abs() < 1e-6);
        assert!((clip.samples[15_999] - 0.0).abs() < 1e-6);
        assert_eq!(ring.level(), 0.0);
    }

    #[test]
    fn mic_processor_attenuates_quiet_noise_and_normalizes_signal() {
        let mut proc = MicProcessor::new();
        let mut quiet = vec![0.0001; 1600];
        proc.process(&mut quiet);
        assert!(rms(&quiet) < 0.00005);

        let mut tone: Vec<f32> = (0..1600)
            .map(|i| (2.0 * std::f32::consts::PI * 440.0 * i as f32 / 16_000.0).sin() * 0.05)
            .collect();
        for _ in 0..8 {
            proc.process(&mut tone);
        }
        assert!(rms(&tone) > 0.08);
    }

    #[test]
    fn spectral_activity_distinguishes_tone_from_dc_bias() {
        let dc = vec![0.05; 4000];
        let music: Vec<f32> = (0..4000)
            .map(|i| (2.0 * std::f32::consts::PI * 660.0 * i as f32 / 16_000.0).sin() * 0.2)
            .collect();
        assert!(spectral_activity(&dc) < 0.01);
        assert!(spectral_activity(&music) > 0.05);
    }

    #[test]
    fn mic_high_pass_removes_dc_and_preserves_music_dynamics() {
        let mut hp = MicHighPass::new();
        let mut dc = vec![0.15; 3200];
        hp.process(&mut dc);
        assert!(rms(&dc[1600..]) < 0.005);

        hp.reset();
        let mut loud: Vec<f32> = (0..3200)
            .map(|i| (2.0 * std::f32::consts::PI * 660.0 * i as f32 / 16_000.0).sin() * 0.16)
            .collect();
        let mut quiet: Vec<f32> = (0..3200)
            .map(|i| (2.0 * std::f32::consts::PI * 660.0 * i as f32 / 16_000.0).sin() * 0.016)
            .collect();
        hp.process(&mut loud);
        hp.process(&mut quiet);
        let ratio = rms(&loud[800..]) / rms(&quiet[800..]).max(1e-6);
        assert!((ratio - 10.0).abs() < 0.8, "动态比例失真: {ratio}");
    }

    #[test]
    fn mic_clip_normalization_ignores_single_transient_spike() {
        let now = Instant::now();
        let mut samples: Vec<f32> = (0..16_000)
            .map(|i| (2.0 * std::f32::consts::PI * 520.0 * i as f32 / 16_000.0).sin() * 0.04)
            .collect();
        samples[4000] = 0.92;
        let clip = AudioClip {
            samples,
            start: now - Duration::from_secs(1),
            end: now,
            device_id: "mobile-mic".into(),
            is_microphone: true,
        }
        .normalized();
        assert!(rms(&clip.samples[8000..]) > 0.35);
    }
}
