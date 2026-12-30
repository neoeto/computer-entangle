//! Cross-platform media engine for Computer Entangle:
//! - Screen capture (macOS & Windows via native APIs + deterministic Mock capturer for tests)
//! - Hardware/Software video codecs (Apple VideoToolbox H.264/H.265, OpenH264 fallback, RawRgba)
//! - Adaptive Bitrate Controller (ABR) driven by QUIC telemetry
//! - System audio loopback capture, pure-Rust Opus codec, jitter buffer, and playback

pub mod abr;
pub mod audio;
pub mod audio_linux;
pub mod capture;
pub mod codec;
#[cfg(target_os = "macos")]
pub(crate) mod macos_compat;
pub mod pixel;
pub mod recorder;

pub use abr::*;
pub use audio::*;
pub use capture::*;
pub use codec::*;
pub use pixel::*;
pub use recorder::*;

#[derive(Debug, thiserror::Error)]
pub enum MediaError {
    #[error("screen capture error: {0}")]
    Capture(String),
    #[error("display not found: id={0}")]
    DisplayNotFound(u32),
    #[error("video codec error: {0}")]
    Codec(String),
    #[error("audio error: {0}")]
    Audio(String),
    #[error("permission denied: {0}")]
    PermissionDenied(String),
}
