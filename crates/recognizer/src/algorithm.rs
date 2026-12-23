//! Shazam 声纹特征提取算法（2048 点 Hanning 窗 RealFFT + 频域/时域局部极大值筛选）。
//!
//! 改编自 SongRec / Cadence (GPL-3.0-or-later)。

use realfft::RealFftPlanner;
use rustfft::num_complex::Complex;
use rustfft::num_traits::Zero;

use crate::hanning::HANNING_WINDOW_2048_MULTIPLIERS;
use crate::signature_format::{DecodedSignature, FrequencyBand, FrequencyPeak};

pub struct SignatureGenerator {
    ring_buffer_of_samples: Box<[i16; 2048]>,
    ring_buffer_of_samples_index: usize,
    reordered_ring_buffer_of_samples: Box<[f32; 2048]>,
    complex_fft_output: Box<[Complex<f32>; 1025]>,
    fft_outputs: Box<[[f32; 1025]; 256]>,
    fft_outputs_index: u8,
    fft_object: RealFftPlanner<f32>,
    spread_fft_outputs: Box<[[f32; 1025]; 256]>,
    spread_fft_outputs_index: u8,
    num_spread_ffts_done: u32,
    signature: DecodedSignature,
}

impl SignatureGenerator {
    pub fn make_signature_from_buffer(f32_mono_16khz_buffer: &[f32]) -> DecodedSignature {
        let mut generator = Self {
            ring_buffer_of_samples: Box::new([0i16; 2048]),
            ring_buffer_of_samples_index: 0,
            reordered_ring_buffer_of_samples: Box::new([0.0f32; 2048]),
            complex_fft_output: Box::new([Complex::zero(); 1025]),
            fft_outputs: heap_zeroed(),
            fft_outputs_index: 0u8,
            fft_object: RealFftPlanner::<f32>::new(),
            spread_fft_outputs: heap_zeroed(),
            spread_fft_outputs_index: 0u8,
            num_spread_ffts_done: 0,
            signature: DecodedSignature {
                sample_rate_hz: 16000,
                number_samples: f32_mono_16khz_buffer.len() as u32,
                frequency_band_to_sound_peaks: Default::default(),
            },
        };

        let s16_buffer: Vec<i16> = f32_mono_16khz_buffer
            .iter()
            .map(|s| (s.clamp(-1.0, 1.0) * i16::MAX as f32) as i16)
            .collect();

        for block in s16_buffer.as_chunks::<128>().0 {
            generator.do_fft(block);
            generator.do_peak_spreading();
            generator.num_spread_ffts_done += 1;
            if generator.num_spread_ffts_done >= 46 {
                generator.do_peak_recognition();
            }
        }

        generator.signature
    }

    fn do_fft(&mut self, block: &[i16; 128]) {
        self.ring_buffer_of_samples
            [self.ring_buffer_of_samples_index..self.ring_buffer_of_samples_index + 128]
            .copy_from_slice(block);

        self.ring_buffer_of_samples_index = (self.ring_buffer_of_samples_index + 128) & 2047;

        for (index, multiplier) in HANNING_WINDOW_2048_MULTIPLIERS.iter().enumerate() {
            self.reordered_ring_buffer_of_samples[index] = self.ring_buffer_of_samples
                [(index + self.ring_buffer_of_samples_index) & 2047]
                as f32
                * multiplier;
        }

        self.fft_object
            .plan_fft_forward(2048)
            .process(
                &mut *self.reordered_ring_buffer_of_samples,
                &mut *self.complex_fft_output,
            )
            .expect("2048 点 FFT 计算");

        let real_fft_results = &mut self.fft_outputs[self.fft_outputs_index as usize];
        for (result, complex) in real_fft_results
            .iter_mut()
            .zip(self.complex_fft_output.iter())
        {
            *result =
                ((complex.re.powi(2) + complex.im.powi(2)) / ((1 << 17) as f32)).max(0.0000000001);
        }

        self.fft_outputs_index = self.fft_outputs_index.wrapping_add(1);
    }

    fn do_peak_spreading(&mut self) {
        let real_fft_results = &self.fft_outputs[self.fft_outputs_index.wrapping_sub(1) as usize];
        let spread_fft_results =
            &mut self.spread_fft_outputs[self.spread_fft_outputs_index as usize];

        spread_fft_results.copy_from_slice(real_fft_results);
        for position in 0..=1022 {
            spread_fft_results[position] = spread_fft_results[position]
                .max(spread_fft_results[position + 1])
                .max(spread_fft_results[position + 2]);
        }

        let spread_copy = *spread_fft_results;
        for position in 0..=1024 {
            for former_offset in [1u8, 3, 6] {
                let target = &mut self.spread_fft_outputs
                    [self.spread_fft_outputs_index.wrapping_sub(former_offset) as usize];
                target[position] = target[position].max(spread_copy[position]);
            }
        }

        self.spread_fft_outputs_index = self.spread_fft_outputs_index.wrapping_add(1);
    }

    fn do_peak_recognition(&mut self) {
        let fft_minus_46 = &self.fft_outputs[self.fft_outputs_index.wrapping_sub(46) as usize];
        let fft_minus_49 =
            &self.spread_fft_outputs[self.spread_fft_outputs_index.wrapping_sub(49) as usize];

        for bin_position in 10..=1014 {
            if fft_minus_46[bin_position] >= 1.0 / 64.0
                && fft_minus_46[bin_position] >= fft_minus_49[bin_position - 1]
            {
                let mut max_neighbor = 0.0f32;
                for offset in [-10i32, -7, -4, -3, 1, 2, 5, 8] {
                    max_neighbor =
                        max_neighbor.max(fft_minus_49[(bin_position as i32 + offset) as usize]);
                }

                if fft_minus_46[bin_position] > max_neighbor {
                    let mut max_time_neighbor = max_neighbor;
                    for other_offset in [
                        -53i32, -45, 165, 172, 179, 186, 193, 200, 214, 221, 228, 235, 242, 249,
                    ] {
                        let other_fft = &self.spread_fft_outputs
                            [((self.spread_fft_outputs_index as i32 + other_offset) & 255) as usize];
                        max_time_neighbor = max_time_neighbor.max(other_fft[bin_position - 1]);
                    }

                    if fft_minus_46[bin_position] > max_time_neighbor {
                        let fft_pass_number = self.num_spread_ffts_done - 46;
                        let mag =
                            fft_minus_46[bin_position].ln().max(1.0 / 64.0) * 1477.3 + 6144.0;
                        let mag_before =
                            fft_minus_46[bin_position - 1].ln().max(1.0 / 64.0) * 1477.3 + 6144.0;
                        let mag_after =
                            fft_minus_46[bin_position + 1].ln().max(1.0 / 64.0) * 1477.3 + 6144.0;

                        let var1 = mag * 2.0 - mag_before - mag_after;
                        if var1 <= 0.0 {
                            continue;
                        }
                        let var2 = (mag_after - mag_before) * 32.0 / var1;
                        let corrected_bin = ((bin_position as i32 * 64) + (var2 as i32)) as u16;
                        let freq_hz = corrected_bin as f32 * (16000.0 / 2.0 / 1024.0 / 64.0);

                        let band = match freq_hz as i32 {
                            250..=519 => FrequencyBand::Band250To520,
                            520..=1449 => FrequencyBand::Band520To1450,
                            1450..=3499 => FrequencyBand::Band1450To3500,
                            3500..=5500 => FrequencyBand::Band3500To5500,
                            _ => continue,
                        };

                        self.signature.frequency_band_to_sound_peaks[band as usize].push(
                            FrequencyPeak {
                                fft_pass_number,
                                peak_magnitude: mag as u16,
                                corrected_peak_frequency_bin: corrected_bin,
                            },
                        );
                    }
                }
            }
        }
    }
}

fn heap_zeroed() -> Box<[[f32; 1025]; 256]> {
    vec![[0.0f32; 1025]; 256]
        .into_boxed_slice()
        .try_into()
        .expect("固定 256x1025 频谱缓存")
}
