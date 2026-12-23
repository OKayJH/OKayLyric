//! Windows 多源音频采集模块。
//!
//! 对上提供统一 16 kHz 单声道音频流抽象 `AudioSource`、环形缓冲、重采样、
//! WASAPI Loopback/麦克风采集（含静音补帧与热插拔重连）及 SMTC 会话监听。

pub mod resample;
pub mod ring;
pub mod smtc;
pub mod wasapi;

pub use resample::{to_16k_mono, Resampler};
pub use ring::{
    encode_wav, rms, spectral_activity, AudioClip, AudioSource, MicProcessor, NoAudio, RingBuffer,
    SAMPLE_RATE,
};
pub use smtc::{read_current_session, watch_media_session, MediaSessionInfo};
pub use wasapi::{
    detect_bluetooth_name, enumerate_devices, reopen_backoff, AudioCaptureHandle, AudioDeviceInfo,
    AudioInputKind, DeviceChangeCallback, RING_SECONDS,
};
