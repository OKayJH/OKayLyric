//! 跨平台多源音频采集模块。
//!
//! 对上提供统一 16 kHz 单声道音频流抽象 `AudioSource`、环形缓冲、重采样、
//! Windows WASAPI/SMTC 采集以及移动端外部 PCM 注入桥接句柄 `ExternalAudioHandle`。

pub mod external;
pub mod resample;
pub mod ring;
pub mod smtc;
pub mod wasapi;

pub use external::ExternalAudioHandle;
pub use resample::{to_16k_mono, Resampler};
pub use ring::{
    encode_wav, rms, spectral_activity, AudioClip, AudioSource, MicHighPass, MicProcessor,
    NoAudio, RingBuffer, SAMPLE_RATE,
};
pub use smtc::{read_current_session, watch_media_session, MediaSessionInfo};
pub use wasapi::{
    detect_bluetooth_name, enumerate_devices, reopen_backoff, AudioCaptureHandle, AudioDeviceInfo,
    AudioInputKind, DeviceChangeCallback, RING_SECONDS,
};
