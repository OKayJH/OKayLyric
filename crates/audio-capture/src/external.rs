//! 跨平台外部 PCM 音频注入源：供 Android（AudioRecord / AudioPlaybackCapture）与
//! iOS（AVAudioEngine）原生采集层将音频流送入统一 16 kHz 单声道环形缓冲区。

use std::sync::{Arc, Mutex};
use std::time::Instant;

use crate::resample::Resampler;
use crate::ring::{AudioSource, MicHighPass, MicProcessor, RingBuffer, SAMPLE_RATE};
use crate::wasapi::RING_SECONDS;

// 每八个样本抽查一个，记录输入端接近满幅的比例，不保存波形。
#[derive(Default)]
struct InputQuality {
    checked: usize,
    clipped: usize,
    peak: f32,
    previous: Option<Instant>,
    max_gap_ms: u128,
}

impl InputQuality {
    fn observe(&mut self, data: &[f32], rate: u32, channels: u16) {
        let now = Instant::now();
        if let Some(last) = self.previous.replace(now) {
            self.max_gap_ms = self.max_gap_ms.max(now.duration_since(last).as_millis());
        }
        for v in data.iter().step_by(8) {
            self.peak = self.peak.max(v.abs());
            self.clipped += usize::from(v.abs() >= 0.999);
            self.checked += 1;
        }
        if self.checked >= rate as usize * channels as usize {
            log::info!("[MIC] 输入峰值={:.4} 近满幅={:.3}% 最大回调间隔={}ms",
                self.peak, self.clipped as f64 * 100. / self.checked as f64, self.max_gap_ms);
            *self = Self { previous: Some(now), ..Self::default() };
        }
    }
}

struct ExternalState {
    resampler: Resampler,
    mic_hp: MicHighPass,
    mic_proc: MicProcessor,
    sample_rate: u32,
    channels: u16,
    is_microphone: bool,
    f32_scratch: Vec<f32>,
    out_scratch: Vec<f32>,
    quality: InputQuality,
    raw_scratch: Vec<f32>,
}

/// 线程安全的外部音频流注入句柄，适配移动端原生采集桥接。
#[derive(Clone)]
pub struct ExternalAudioHandle {
    ring: Arc<RingBuffer>,
    state: Arc<Mutex<ExternalState>>,
}

impl ExternalAudioHandle {
    pub fn new(sample_rate: u32, channels: u16, is_microphone: bool) -> Self {
        let ring = Arc::new(RingBuffer::new(RING_SECONDS));
        ring.set_device_meta(
            if is_microphone {
                "mobile-mic".to_string()
            } else {
                "mobile-playback".to_string()
            },
            if is_microphone {
                "手机麦克风".to_string()
            } else {
                "系统音频内录".to_string()
            },
            false,
            is_microphone,
        );
        Self {
            ring,
            state: Arc::new(Mutex::new(ExternalState {
                resampler: Resampler::new(sample_rate.max(8000), channels.max(1)),
                mic_hp: MicHighPass::new(),
                mic_proc: MicProcessor::new(),
                sample_rate: sample_rate.max(8000),
                channels: channels.max(1),
                is_microphone,
                f32_scratch: Vec::with_capacity(4096),
                out_scratch: Vec::with_capacity(2048),
                quality: InputQuality::default(),
                raw_scratch: Vec::with_capacity(2048),
            })),
        }
    }

    pub fn source(&self) -> Arc<dyn AudioSource> {
        self.ring.clone()
    }

    pub fn ring(&self) -> Arc<RingBuffer> {
        self.ring.clone()
    }

    /// 切换输入采样率、声道数或麦克风标志时重置重采样状态。
    pub fn reconfigure(&self, sample_rate: u32, channels: u16, is_microphone: bool) {
        let rate = sample_rate.max(8000);
        let ch = channels.max(1);
        if let Ok(mut guard) = self.state.lock() {
            if guard.sample_rate != rate || guard.channels != ch || guard.is_microphone != is_microphone {
                guard.quality = InputQuality::default();
            }
            if guard.sample_rate != rate || guard.channels != ch {
                guard.resampler = Resampler::new(rate, ch);
                guard.mic_hp.reset();
                guard.mic_proc = MicProcessor::new();
                guard.sample_rate = rate;
                guard.channels = ch;
            }
            if guard.is_microphone != is_microphone {
                guard.mic_hp.reset();
                guard.mic_proc = MicProcessor::new();
                guard.is_microphone = is_microphone;
                self.ring.set_microphone(is_microphone);
            }
        }
    }

    pub fn set_device_meta(
        &self,
        device_id: String,
        device_name: String,
        is_bluetooth: bool,
        is_microphone: bool,
    ) {
        self.ring
            .set_device_meta(device_id, device_name, is_bluetooth, is_microphone);
    }

    pub fn set_error(&self, message: impl Into<String>) {
        self.ring.set_error(message);
    }

    pub fn clear_error(&self) {
        self.ring.clear_error();
    }

    /// 注入交错小端 16-bit PCM 样本（Android `AudioRecord` 常用格式）。
    pub fn push_pcm_i16(&self, pcm: &[i16], sample_rate: u32, channels: u16, is_microphone: bool) {
        if pcm.is_empty() {
            return;
        }
        self.reconfigure(sample_rate, channels, is_microphone);
        if let Ok(mut guard) = self.state.lock() {
            let state = &mut *guard;
            state.f32_scratch.clear();
            state
                .f32_scratch
                .extend(pcm.iter().map(|&v| v as f32 / 32768.0));
            if state.is_microphone { state.quality.observe(&state.f32_scratch, state.sample_rate, state.channels); }
            state.out_scratch.clear();
            if state.sample_rate == SAMPLE_RATE && state.channels == 1 {
                state.out_scratch.extend_from_slice(&state.f32_scratch);
            } else {
                state
                    .resampler
                    .process(&state.f32_scratch, &mut state.out_scratch);
            }
            if !state.out_scratch.is_empty() {
                if state.is_microphone {
                    state.mic_hp.process(&mut state.out_scratch);
                    state.raw_scratch.clear();
                    state.raw_scratch.extend_from_slice(&state.out_scratch);
                    state.mic_proc.process(&mut state.out_scratch);
                    self.ring
                        .push_with_raw(&state.out_scratch, &state.raw_scratch, Instant::now());
                } else {
                    self.ring.push(&state.out_scratch, Instant::now());
                }
            }
        }
    }

    /// 注入交错 32-bit float PCM 样本（iOS `AVAudioEngine` 常用格式）。
    pub fn push_pcm_f32(&self, pcm: &[f32], sample_rate: u32, channels: u16, is_microphone: bool) {
        if pcm.is_empty() {
            return;
        }
        self.reconfigure(sample_rate, channels, is_microphone);
        if let Ok(mut guard) = self.state.lock() {
            let state = &mut *guard;
            if state.is_microphone { state.quality.observe(pcm, state.sample_rate, state.channels); }
            state.out_scratch.clear();
            if state.sample_rate == SAMPLE_RATE && state.channels == 1 {
                state.out_scratch.extend_from_slice(pcm);
            } else {
                state.resampler.process(pcm, &mut state.out_scratch);
            }
            if !state.out_scratch.is_empty() {
                if state.is_microphone {
                    state.mic_hp.process(&mut state.out_scratch);
                    state.raw_scratch.clear();
                    state.raw_scratch.extend_from_slice(&state.out_scratch);
                    state.mic_proc.process(&mut state.out_scratch);
                    self.ring
                        .push_with_raw(&state.out_scratch, &state.raw_scratch, Instant::now());
                } else {
                    self.ring.push(&state.out_scratch, Instant::now());
                }
            }
        }
    }

    /// 注入指定毫秒数的静音帧（移动端静音无帧或暂停补齐时使用）。
    pub fn push_silence_ms(&self, duration_ms: u32) {
        let count = ((duration_ms as u64 * SAMPLE_RATE as u64) / 1000) as usize;
        self.ring.push_silence(count, Instant::now());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn external_handle_resamples_stereo_i16_and_f32_into_ring() {
        let handle = ExternalAudioHandle::new(48_000, 2, false);
        let frames = 4800usize;
        let mut stereo_i16 = Vec::with_capacity(frames * 2);
        for i in 0..frames {
            let v = ((2.0 * std::f32::consts::PI * 660.0 * i as f32 / 48_000.0).sin() * 12000.0)
                as i16;
            stereo_i16.push(v);
            stereo_i16.push(v);
        }
        handle.push_pcm_i16(&stereo_i16, 48_000, 2, false);
        let clip = handle.source().latest(0.5).unwrap();
        assert!(clip.samples.len() >= 1500 && clip.samples.len() <= 1650);
        assert!(clip.rms() > 0.1);

        // 注入静音后电平应回落
        handle.push_silence_ms(300);
        assert_eq!(handle.source().level(), 0.0);
    }
}
