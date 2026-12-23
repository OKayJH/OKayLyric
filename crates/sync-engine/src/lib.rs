//! 同步状态机与时钟校准核心模块。

pub mod clock;
pub mod engine;
pub mod vad;

pub use clock::{compensate_rtt, compute_effective_position, Correction, SyncClock};
pub use engine::{
    smtc_matches_track, CaptureMode, EngineCommand, EngineConfig, EngineSnapshot, EngineState,
    SyncEngine,
};
pub use vad::{VadDetector, VadReading};
