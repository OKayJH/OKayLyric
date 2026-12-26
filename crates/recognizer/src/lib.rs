//! 声纹识别内核模块。

mod afp;
mod dispatch;
pub use dispatch::{Dispatcher, Route};
mod netease;
pub use netease::NeteaseRecognizer;
pub mod algorithm;
mod hanning;
pub mod shazam;
pub mod signature_format;
pub mod types;
mod user_agent;

pub use algorithm::SignatureGenerator;
pub use shazam::{parse_shazam_response, ShazamRecognizer};
pub use signature_format::{DecodedSignature, FrequencyBand, FrequencyPeak};
pub use types::{
    normalize_basic, AlternativeOffset, RecognitionResult, Recognizer, RecognizerChain,
    RecognizerError, Track,
};
