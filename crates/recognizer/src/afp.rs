//! 网易云音频特征。参数和格式参考 XiaoMengXinX 的
//! NeteaseCloudMusic-Audio-Recognize-Reverse (GPL-3.0)。
use aes::cipher::{block_padding::Pkcs7, BlockEncryptMut, KeyInit};
use base64::{engine::general_purpose::STANDARD, Engine};
use flate2::{write::ZlibEncoder, Compression};
use realfft::{RealFftPlanner, RealToComplex};
use rustfft::num_complex::Complex32;
use std::{io::Write, sync::Arc};

const SIZE: usize = 2048;
const HOP: usize = 160;
const FIRST: usize = 25;
const BINS: usize = SIZE / 2 - FIRST;
const CLIENT: &[u8] = b"hyai_1.2.0_client_1.0.0";

#[derive(PartialEq, Debug)]
struct Peak {
    bin: u32,
    frame: u32,
    level: f32,
}

pub(super) struct Afp {
    fft: Arc<dyn RealToComplex<f32>>,
    window: Vec<f32>,
    frame: Vec<f32>,
    spectrum: Vec<Complex32>,
    scratch: Vec<Complex32>,
    levels: Vec<f32>,
}

impl Default for Afp {
    fn default() -> Self {
        let fft = RealFftPlanner::new().plan_fft_forward(SIZE);
        Self {
            window: (0..SIZE)
                .map(|n| {
                    (0.54 - 0.46 * (std::f64::consts::TAU * n as f64 / (SIZE - 1) as f64).cos())
                        as f32
                })
                .collect(),
            frame: fft.make_input_vec(),
            spectrum: fft.make_output_vec(),
            scratch: fft.make_scratch_vec(),
            fft,
            levels: Vec::new(),
        }
    }
}

// 按频率连续存放时间序列，避免为每个候选峰分配邻域。
fn neighborhood(
    mat: &[f32],
    frames: usize,
    bin: usize,
    t: usize,
    df: usize,
    dt: usize,
) -> impl Iterator<Item = f32> + '_ {
    let range = t.saturating_sub(dt)..(t + dt + 1).min(frames);
    (bin.saturating_sub(df)..(bin + df + 1).min(BINS)).flat_map(move |b| {
        mat[b * frames + range.start..b * frames + range.end]
            .iter()
            .copied()
    })
}

impl Afp {
    fn peaks(&mut self, pcm: &[f32]) -> Vec<Peak> {
        if pcm.len() < SIZE {
            return Vec::new();
        }
        let frames = 1 + (pcm.len() - SIZE) / HOP;
        self.levels.resize(frames * BINS, 0.);
        let mut sum = 0f64;
        for (t, slice) in pcm.windows(SIZE).step_by(HOP).enumerate() {
            for ((dest, &x), &w) in self.frame.iter_mut().zip(slice).zip(&self.window) {
                *dest = x * w;
            }
            self.fft
                .process_with_scratch(&mut self.frame, &mut self.spectrum, &mut self.scratch)
                .expect("FFT 输入尺寸固定");
            for (b, c) in self.spectrum[FIRST..SIZE / 2].iter().enumerate() {
                let level = c.norm().max(1.1192093e-6).ln();
                self.levels[b * frames + t] = level;
                sum += level as f64;
            }
        }
        let mean = (sum / self.levels.len() as f64) as f32;
        for x in &mut self.levels {
            *x -= mean;
        }
        let mat = &self.levels;
        let mut peaks = Vec::new();
        for b in 0..BINS {
            let mut t = 0;
            while t < frames {
                let i = b * frames + t;
                let level = mat[i];
                if (t > 0 && mat[i - 1] > level)
                    || (t + 1 < frames && mat[i + 1] > level)
                    || neighborhood(mat, frames, b, t, 1, 1).any(|x| x > level)
                {
                    t += 1;
                    continue;
                }
                // 检出局部峰后跳过一帧。先排除被强峰覆盖的点，减少均值运算。
                if level > 0. && !neighborhood(mat, frames, b, t, 30, 8).any(|x| x > level) {
                    let (total, n) = neighborhood(mat, frames, b, t, 10, 5)
                        .fold((0f32, 0usize), |(s, n), x| (s + x, n + 1));
                    let local = total / n as f32;
                    if local > 2. || level - local > 1. {
                        peaks.push(Peak {
                            bin: (b + FIRST) as u32,
                            frame: t as u32,
                            level,
                        });
                    }
                }
                t += 2;
            }
        }
        peaks.sort_unstable_by_key(|p| (p.frame, p.bin));
        peaks
    }

    pub(super) fn encode(&mut self, pcm: &[f32]) -> std::io::Result<Option<String>> {
        let peaks = self.peaks(pcm);
        if peaks.is_empty() {
            return Ok(None);
        }
        let mut data = Vec::with_capacity(80 + 12 * peaks.len());
        let version = |v: &mut Vec<u8>| {
            v.extend_from_slice(&(CLIENT.len() as u32).to_le_bytes());
            v.extend_from_slice(CLIENT);
        };
        version(&mut data);
        data.extend_from_slice(&[0; 8]);
        data.extend_from_slice(&(pcm.len() as f32 / 8000.).to_le_bytes());
        data.extend_from_slice(b"FPVER");
        version(&mut data);
        data.extend_from_slice(b"Peak");
        data.extend_from_slice(&(peaks.len() as u32).to_le_bytes());
        for peak in peaks {
            data.extend_from_slice(&peak.bin.to_le_bytes());
            data.extend_from_slice(&peak.frame.to_le_bytes());
            data.extend_from_slice(&peak.level.to_le_bytes());
        }
        let mut stream = ZlibEncoder::new(Vec::new(), Compression::default());
        stream.write_all(&data)?;
        // 公开客户端的固定封装格式，仅用于提交本次计算出的音乐特征。
        let client = ecb::Encryptor::<aes::Aes128>::new(b"4B97221F27F02907".into());
        Ok(Some(STANDARD.encode(
            client.encrypt_padded_vec_mut::<Pkcs7>(&stream.finish()?),
        )))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn short_or_silent_audio_has_no_peaks() {
        let mut computer = Afp::default();
        for len in [0, 2047, 2048, 48000] {
            assert!(computer.peaks(&vec![0.; len]).is_empty());
        }
    }
    #[test]
    fn identifies_frequency_and_time_in_order() {
        let input: Vec<_> = (0..32000)
            .map(|i| {
                let t = i as f64 / 8000.;
                [(1., 625.), (2.5, 1250.)]
                    .into_iter()
                    .map(|(at, hz)| {
                        ((t * hz * std::f64::consts::TAU).sin() * (-80. * (t - at).powi(2)).exp())
                            as f32
                    })
                    .sum::<f32>()
            })
            .collect();
        let mut processor = Afp::default();
        let peaks = processor.peaks(&input);
        for (bin, frame) in [(160, 44), (320, 119)] {
            assert!(peaks
                .iter()
                .any(|p| p.bin == bin && p.frame.abs_diff(frame) <= 1 && p.level > 1.));
        }
        assert!(peaks
            .windows(2)
            .all(|p| (p[0].frame, p[0].bin) < (p[1].frame, p[1].bin)));
        assert!(peaks.iter().all(|p| p.level.is_finite()));
        assert_eq!(peaks, processor.peaks(&input));
    }
}
