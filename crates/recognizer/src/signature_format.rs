//! Shazam 二进制声纹签名格式编解码。
//!
//! 算法与二进制结构源自 SongRec / Cadence (GPL-3.0-or-later)。

use std::error::Error;
use std::io::{Cursor, Seek, SeekFrom, Write};

use base64::Engine;
use byteorder::{LittleEndian, ReadBytesExt, WriteBytesExt};
use crc32fast::Hasher;

const DATA_URI_PREFIX: &str = "data:audio/vnd.shazam.sig;base64,";

pub struct FrequencyPeak {
    pub fft_pass_number: u32,
    pub peak_magnitude: u16,
    pub corrected_peak_frequency_bin: u16,
}

#[derive(Hash, Eq, PartialEq, Ord, PartialOrd, Debug, Clone, Copy)]
pub enum FrequencyBand {
    Band250To520 = 0,
    Band520To1450 = 1,
    Band1450To3500 = 2,
    Band3500To5500 = 3,
}

struct RawSignatureHeader {
    magic1: u32,
    crc32: u32,
    size_minus_header: u32,
    magic2: u32,
    void1: [u32; 3],
    shifted_sample_rate_id: u32,
    void2: [u32; 2],
    number_samples_plus_divided_sample_rate: u32,
    fixed_value: u32,
}

pub struct DecodedSignature {
    pub sample_rate_hz: u32,
    pub number_samples: u32,
    pub frequency_band_to_sound_peaks: [Vec<FrequencyPeak>; 4],
}

fn invalid_signature(reason: &str) -> Box<dyn Error> {
    format!("Invalid Shazam signature ({reason})").into()
}

impl DecodedSignature {
    pub fn decode_from_binary(data: &[u8]) -> Result<Self, Box<dyn Error>> {
        if data.len() <= 56 {
            return Err(invalid_signature("too short"));
        }

        let mut cursor = Cursor::new(data);
        let header = RawSignatureHeader {
            magic1: cursor.read_u32::<LittleEndian>()?,
            crc32: cursor.read_u32::<LittleEndian>()?,
            size_minus_header: cursor.read_u32::<LittleEndian>()?,
            magic2: cursor.read_u32::<LittleEndian>()?,
            void1: [
                cursor.read_u32::<LittleEndian>()?,
                cursor.read_u32::<LittleEndian>()?,
                cursor.read_u32::<LittleEndian>()?,
            ],
            shifted_sample_rate_id: cursor.read_u32::<LittleEndian>()?,
            void2: [
                cursor.read_u32::<LittleEndian>()?,
                cursor.read_u32::<LittleEndian>()?,
            ],
            number_samples_plus_divided_sample_rate: cursor.read_u32::<LittleEndian>()?,
            fixed_value: cursor.read_u32::<LittleEndian>()?,
        };
        let _ = (&header.void1, &header.void2, header.fixed_value);

        let mut hasher = Hasher::new();
        hasher.update(&data[8..]);
        if header.magic1 != 0xcafe2580 || header.magic2 != 0x94119c00 {
            return Err(invalid_signature("wrong magic number"));
        }
        if header.size_minus_header as usize != data.len() - 48 {
            return Err(invalid_signature("wrong size"));
        }
        if header.crc32 != hasher.finalize() {
            return Err(invalid_signature("wrong checksum"));
        }

        let sample_rate_hz: u32 = match header.shifted_sample_rate_id >> 27 {
            1 => 8000,
            2 => 11025,
            3 => 16000,
            4 => 32000,
            5 => 44100,
            6 => 48000,
            _ => return Err(invalid_signature("invalid sample rate")),
        };

        let number_samples = header
            .number_samples_plus_divided_sample_rate
            .checked_sub((sample_rate_hz as f32 * 0.24) as u32)
            .ok_or_else(|| invalid_signature("wrong number of samples"))?;

        if cursor.read_u32::<LittleEndian>()? != 0x40000000
            || cursor.read_u32::<LittleEndian>()? as usize != data.len() - 48
        {
            return Err(invalid_signature("wrong first chunk"));
        }

        let mut frequency_band_to_sound_peaks: [Vec<FrequencyPeak>; 4] = Default::default();

        while cursor.position() < data.len() as u64 {
            let frequency_band_id = cursor.read_u32::<LittleEndian>()?;
            let frequency_peaks_size = cursor.read_u32::<LittleEndian>()?;
            let frequency_peaks_padding = (4 - frequency_peaks_size % 4) % 4;

            let peaks_start = cursor.position() as usize;
            let peaks = peaks_start
                .checked_add(frequency_peaks_size as usize)
                .and_then(|peaks_end| data.get(peaks_start..peaks_end))
                .ok_or_else(|| invalid_signature("frequency peaks past end"))?;
            let mut peaks_cursor = Cursor::new(peaks);

            let frequency_band = match frequency_band_id.wrapping_sub(0x60030040) {
                0 => FrequencyBand::Band250To520,
                1 => FrequencyBand::Band520To1450,
                2 => FrequencyBand::Band1450To3500,
                3 => FrequencyBand::Band3500To5500,
                _ => return Err(invalid_signature("invalid frequency band")),
            };

            let mut fft_pass_number: u32 = 0;
            while peaks_cursor.position() < frequency_peaks_size as u64 {
                let offset = peaks_cursor.read_u8()?;
                if offset == 0xff {
                    fft_pass_number = peaks_cursor.read_u32::<LittleEndian>()?;
                } else {
                    fft_pass_number = fft_pass_number
                        .checked_add(offset as u32)
                        .ok_or_else(|| invalid_signature("fft pass overflow"))?;
                    frequency_band_to_sound_peaks[frequency_band as usize].push(FrequencyPeak {
                        fft_pass_number,
                        peak_magnitude: peaks_cursor.read_u16::<LittleEndian>()?,
                        corrected_peak_frequency_bin: peaks_cursor.read_u16::<LittleEndian>()?,
                    });
                }
            }

            cursor.seek(SeekFrom::Current(
                frequency_peaks_size as i64 + frequency_peaks_padding as i64,
            ))?;
        }

        Ok(Self {
            sample_rate_hz,
            number_samples,
            frequency_band_to_sound_peaks,
        })
    }

    pub fn decode_from_uri(uri: &str) -> Result<Self, Box<dyn Error>> {
        if let Some(encoded) = uri.strip_prefix(DATA_URI_PREFIX) {
            let raw = base64::engine::general_purpose::STANDARD.decode(encoded)?;
            Self::decode_from_binary(&raw)
        } else {
            Err(invalid_signature("missing data uri prefix"))
        }
    }

    pub fn encode_to_binary(&self) -> Result<Vec<u8>, Box<dyn Error>> {
        let mut cursor = Cursor::new(Vec::new());
        cursor.write_u32::<LittleEndian>(0xcafe2580)?;
        cursor.write_u32::<LittleEndian>(0)?;
        cursor.write_u32::<LittleEndian>(0)?;
        cursor.write_u32::<LittleEndian>(0x94119c00)?;
        cursor.write_u32::<LittleEndian>(0)?;
        cursor.write_u32::<LittleEndian>(0)?;
        cursor.write_u32::<LittleEndian>(0)?;
        let rate_id: u32 = match self.sample_rate_hz {
            8000 => 1,
            11025 => 2,
            16000 => 3,
            32000 => 4,
            44100 => 5,
            48000 => 6,
            _ => return Err(invalid_signature("unsupported sample rate")),
        };
        cursor.write_u32::<LittleEndian>(rate_id << 27)?;
        cursor.write_u32::<LittleEndian>(0)?;
        cursor.write_u32::<LittleEndian>(0)?;
        cursor.write_u32::<LittleEndian>(
            self.number_samples + (self.sample_rate_hz as f32 * 0.24) as u32,
        )?;
        cursor.write_u32::<LittleEndian>((15 << 19) + 0x40000)?;
        cursor.write_u32::<LittleEndian>(0x40000000)?;
        cursor.write_u32::<LittleEndian>(0)?;

        for (band_idx, peaks) in self.frequency_band_to_sound_peaks.iter().enumerate() {
            if peaks.is_empty() {
                continue;
            }
            let mut peaks_cursor = Cursor::new(Vec::new());
            let mut fft_pass_number = 0u32;
            for peak in peaks {
                if peak.fft_pass_number < fft_pass_number {
                    return Err(invalid_signature("unsorted peaks"));
                }
                if peak.fft_pass_number - fft_pass_number >= 255 {
                    peaks_cursor.write_u8(0xff)?;
                    peaks_cursor.write_u32::<LittleEndian>(peak.fft_pass_number)?;
                    fft_pass_number = peak.fft_pass_number;
                }
                peaks_cursor.write_u8((peak.fft_pass_number - fft_pass_number) as u8)?;
                peaks_cursor.write_u16::<LittleEndian>(peak.peak_magnitude)?;
                peaks_cursor.write_u16::<LittleEndian>(peak.corrected_peak_frequency_bin)?;
                fft_pass_number = peak.fft_pass_number;
            }
            let peaks_buf = peaks_cursor.into_inner();
            cursor.write_u32::<LittleEndian>(0x60030040 + band_idx as u32)?;
            cursor.write_u32::<LittleEndian>(peaks_buf.len() as u32)?;
            cursor.write_all(&peaks_buf)?;
            for _ in 0..((4 - peaks_buf.len() as u32 % 4) % 4) {
                cursor.write_u8(0)?;
            }
        }

        let total_len = cursor.position() as u32;
        cursor.seek(SeekFrom::Start(8))?;
        cursor.write_u32::<LittleEndian>(total_len - 48)?;
        cursor.seek(SeekFrom::Start(52))?;
        cursor.write_u32::<LittleEndian>(total_len - 48)?;

        cursor.seek(SeekFrom::Start(4))?;
        let mut hasher = Hasher::new();
        hasher.update(&cursor.get_ref()[8..]);
        cursor.write_u32::<LittleEndian>(hasher.finalize())?;

        Ok(cursor.into_inner())
    }

    pub fn encode_to_uri(&self) -> Result<String, Box<dyn Error>> {
        let bin = self.encode_to_binary()?;
        Ok(format!(
            "{DATA_URI_PREFIX}{}",
            base64::engine::general_purpose::STANDARD.encode(bin)
        ))
    }
}
