//! Wire protocol definitions and length-prefixed framing for Computer Entangle.

pub mod control;
pub mod files;
pub mod framing;
pub mod input;
pub mod media;
pub mod support;
pub mod terminal;

pub use control::*;
pub use files::*;
pub use framing::*;
pub use input::*;
pub use media::*;
pub use support::*;
pub use terminal::*;

/// Current wire protocol version (v5 adds trackpad smooth inertial scrolling, pinch-to-zoom,
/// smart magnify, and navigation/side-button gesture passthrough).
pub const PROTOCOL_VERSION: u16 = 5;
/// Protocol v4 introduced in-session quick chat / link bubbles & screen annotations.
pub const PROTOCOL_V4: u16 = 4;
/// Protocol v3 introduced headless file/terminal sessions & remote PTY.
pub const PROTOCOL_V3: u16 = 3;
/// Protocol v2 introduced LAN high-refresh negotiation.
pub const PROTOCOL_V2: u16 = 2;
pub const LEGACY_PROTOCOL_VERSION: u16 = 1;

/// Default UDP port for QUIC listener in LAN mode.
pub const DEFAULT_PORT: u16 = 29480;
/// Separate endpoint for the opt-in machine-wide service.
pub const DEFAULT_SYSTEM_SERVICE_PORT: u16 = DEFAULT_PORT + 2;

/// mDNS service type for LAN peer discovery.
pub const MDNS_SERVICE_TYPE: &str = "_entangle._udp.local.";

/// Maximum control message size (16 MiB, accommodates PNG clipboard images).
pub const MAX_CONTROL_FRAME_BYTES: usize = 16 * 1024 * 1024;

/// Maximum video frame payload size (16 MiB).
pub const MAX_VIDEO_FRAME_BYTES: usize = 16 * 1024 * 1024;

/// Maximum file stream message size (2 MiB, chunks are 256 KiB).
pub const MAX_FILE_FRAME_BYTES: usize = 2 * 1024 * 1024;

/// Maximum terminal stream message size (256 KiB per PTY I/O frame).
pub const MAX_TERMINAL_FRAME_BYTES: usize = 256 * 1024;

/// Operating system family reported during handshake and discovery.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, serde::Serialize, serde::Deserialize)]
pub enum OsKind {
    MacOs,
    Windows,
    Linux,
    #[default]
    Other,
}

impl OsKind {
    pub const fn current() -> Self {
        #[cfg(target_os = "macos")]
        {
            Self::MacOs
        }
        #[cfg(target_os = "windows")]
        {
            Self::Windows
        }
        #[cfg(target_os = "linux")]
        {
            Self::Linux
        }
        #[cfg(not(any(target_os = "macos", target_os = "windows", target_os = "linux")))]
        {
            Self::Other
        }
    }

    pub const fn as_str(&self) -> &'static str {
        match self {
            Self::MacOs => "macos",
            Self::Windows => "windows",
            Self::Linux => "linux",
            Self::Other => "other",
        }
    }

    pub fn from_str_lossy(s: &str) -> Self {
        match s.to_ascii_lowercase().as_str() {
            "macos" | "darwin" => Self::MacOs,
            "windows" | "win32" => Self::Windows,
            "linux" => Self::Linux,
            _ => Self::Other,
        }
    }
}

/// Identifies a QUIC bidirectional stream's logical purpose via its first byte.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub enum BiStreamKind {
    Control = 0x01,
    FileControl = 0x02,
    FileTransfer = 0x03,
    ClipboardFile = 0x04,
    Terminal = 0x05,
}

impl TryFrom<u8> for BiStreamKind {
    type Error = ProtoError;

    fn try_from(value: u8) -> Result<Self, Self::Error> {
        match value {
            0x01 => Ok(Self::Control),
            0x02 => Ok(Self::FileControl),
            0x03 => Ok(Self::FileTransfer),
            0x04 => Ok(Self::ClipboardFile),
            0x05 => Ok(Self::Terminal),
            other => Err(ProtoError::UnknownStreamKind(other)),
        }
    }
}

/// Identifies a QUIC unidirectional stream's logical purpose via its first byte.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub enum UniStreamKind {
    VideoFrame = 0x10,
}

impl TryFrom<u8> for UniStreamKind {
    type Error = ProtoError;

    fn try_from(value: u8) -> Result<Self, Self::Error> {
        match value {
            0x10 => Ok(Self::VideoFrame),
            other => Err(ProtoError::UnknownStreamKind(other)),
        }
    }
}

#[derive(Debug, thiserror::Error)]
pub enum ProtoError {
    #[error("serialization error: {0}")]
    Codec(#[from] postcard::Error),
    #[error("frame length {actual} exceeds limit {limit}")]
    FrameTooLarge { actual: usize, limit: usize },
    #[error("unknown stream kind byte: 0x{0:02x}")]
    UnknownStreamKind(u8),
    #[error("unexpected EOF while reading frame")]
    UnexpectedEof,
    #[error("I/O error: {0}")]
    Io(#[from] std::io::Error),
}
