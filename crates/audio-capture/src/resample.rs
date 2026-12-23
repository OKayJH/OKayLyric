//! 任意采样率与多声道音频向 16 kHz 单声道 f32 PCM 的流式重采样与下混。
//!
//! 采用 63 阶汉明窗 Sinc 低通滤波器（7 kHz 截止，压制 8 kHz 奈奎斯特混叠）
//! 加线性插值，完整覆盖 Shazam 声纹所需的 250 Hz ~ 5.5 kHz 频段。

use crate::ring::SAMPLE_RATE;

pub struct Resampler {
    channels: usize,
    taps: Vec<f32>,
    raw: Vec<f32>,
    filtered: Vec<f32>,
    pos: f64,
    step: f64,
}

impl Resampler {
    pub fn new(in_rate: u32, channels: u16) -> Self {
        let r = in_rate.max(1) as f64;
        let taps: Vec<f32> = if in_rate <= SAMPLE_RATE {
            vec![1.0]
        } else {
            let n = 63usize;
            let fc = 7000.0 / r;
            let mid = (n - 1) as f64 / 2.0;
            let pi = std::f64::consts::PI;
            let raw: Vec<f64> = (0..n)
                .map(|i| {
                    let x = i as f64 - mid;
                    let sinc = if x == 0.0 {
                        2.0 * fc
                    } else {
                        (2.0 * pi * fc * x).sin() / (pi * x)
                    };
                    sinc * (0.54 - 0.46 * (2.0 * pi * i as f64 / (n - 1) as f64).cos())
                })
                .collect();
            let sum: f64 = raw.iter().sum();
            raw.iter().map(|t| (t / sum) as f32).collect()
        };

        Self {
            channels: channels.max(1) as usize,
            raw: vec![0.0; taps.len().saturating_sub(1)],
            taps,
            filtered: Vec::new(),
            pos: 0.0,
            step: r / SAMPLE_RATE as f64,
        }
    }

    /// 输入交错多声道 f32 样本，向 `out` 追加 16 kHz 单声道输出。
    pub fn process(&mut self, interleaved: &[f32], out: &mut Vec<f32>) {
        let ch = self.channels;
        let nt = self.taps.len();
        for frame in interleaved.chunks_exact(ch) {
            let mono = frame.iter().sum::<f32>() / ch as f32;
            self.raw.push(mono);
            let window = &self.raw[self.raw.len() - nt..];
            let sum = window.iter().zip(&self.taps).map(|(a, b)| a * b).sum();
            self.filtered.push(sum);
            if self.raw.len() > 4 * nt + 1024 {
                let drop_count = self.raw.len() - (nt - 1);
                self.raw.drain(..drop_count);
            }
        }
        while self.pos + 1.0 < self.filtered.len() as f64 {
            let idx = self.pos as usize;
            let frac = (self.pos - idx as f64) as f32;
            out.push(self.filtered[idx] * (1.0 - frac) + self.filtered[idx + 1] * frac);
            self.pos += self.step;
        }
        let consumed = (self.pos as usize).min(self.filtered.len());
        self.filtered.drain(..consumed);
        self.pos -= consumed as f64;
    }
}

/// 一次性将整段交错采样转为 16 kHz 单声道。
pub fn to_16k_mono(interleaved: &[f32], rate: u32, channels: u16) -> Vec<f32> {
    let mut rs = Resampler::new(rate, channels);
    let est = interleaved.len() * 16 / (rate as usize / 1000).max(1) / channels.max(1) as usize + 16;
    let mut out = Vec::with_capacity(est);
    rs.process(interleaved, &mut out);
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ring::rms;

    fn sine_wave(freq: f64, rate: u32, secs: f64, channels: u16) -> Vec<f32> {
        let frames = (rate as f64 * secs) as usize;
        let mut out = Vec::with_capacity(frames * channels as usize);
        for i in 0..frames {
            let v = (2.0 * std::f64::consts::PI * freq * i as f64 / rate as f64).sin() as f32 * 0.5;
            for _ in 0..channels {
                out.push(v);
            }
        }
        out
    }

    #[test]
    fn downmixes_and_resamples_consistently() {
        let input = sine_wave(1000.0, 48_000, 1.5, 2);
        let whole = to_16k_mono(&input, 48_000, 2);
        assert!((whole.len() as i64 - 24_000).abs() <= 4);

        let mut rs = Resampler::new(48_000, 2);
        let mut streamed = Vec::new();
        for chunk in input.chunks(2 * 384) {
            rs.process(chunk, &mut streamed);
        }
        assert_eq!(streamed.len(), whole.len());
        assert!(streamed.iter().zip(&whole).all(|(a, b)| (a - b).abs() < 1e-5));
        assert!((rms(&whole[1000..]) - 0.5 / 2.0f32.sqrt()).abs() < 0.02);
    }

    #[test]
    fn suppresses_high_frequency_aliasing() {
        let out = to_16k_mono(&sine_wave(12_000.0, 44_100, 1.0, 1), 44_100, 1);
        assert!(rms(&out[1000..]) < 0.02);
    }
}
