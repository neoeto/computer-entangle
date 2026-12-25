use serde::{Deserialize, Serialize};

/// Supported video codecs in preference order.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum VideoCodecKind {
    H265,
    H264,
    /// Uncompressed RGBA / BGRA tile fallback for debugging or zero-codec environments.
    RawRgba,
    /// Fast Sub-filtered zlib lossless RGBA (full 4:4:4 RGB) used for still-frame text refinement
    /// and ultra-crisp LAN 4:4:4 mode.
    LosslessRgba,
}

impl VideoCodecKind {
    pub const fn label(&self) -> &'static str {
        match self {
            Self::H265 => "H.265/HEVC",
            Self::H264 => "H.264/AVC",
            Self::RawRgba => "Raw RGBA",
            Self::LosslessRgba => "无损 4:4:4",
        }
    }
}

/// User-facing streaming quality preset.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
pub enum QualityPreset {
    #[default]
    Auto,
    Ultra,
    Balanced,
    LowLatency,
}

impl QualityPreset {
    pub const fn label(&self) -> &'static str {
        match self {
            Self::Auto => "自动",
            Self::Ultra => "超清原画",
            Self::Balanced => "流畅均衡",
            Self::LowLatency => "极速低延迟",
        }
    }
}

/// Strategy for handling resolution mismatch between host monitor and controller viewport.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
pub enum ResolutionAdaptMode {
    /// Keep host native resolution unchanged and stream full native pixels.
    Native,
    /// Non-invasive: downscale on the host using high-quality Area filtering to match the
    /// controller's physical viewport when host resolution exceeds controller viewport.
    #[default]
    ViewportScale,
    /// Temporarily switch host OS display mode to best match the controller's physical viewport
    /// for true 1:1 pixel-for-pixel clarity; automatically restored on disconnect.
    MatchDisplay,
}

impl ResolutionAdaptMode {
    pub const fn label(self) -> &'static str {
        match self {
            Self::Native => "远端原画",
            Self::ViewportScale => "视口适配",
            Self::MatchDisplay => "匹配分辨率",
        }
    }

    pub const fn next(self) -> Self {
        match self {
            Self::ViewportScale => Self::MatchDisplay,
            Self::MatchDisplay => Self::Native,
            Self::Native => Self::ViewportScale,
        }
    }
}

/// Chroma precision mode for remote desktop text clarity.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
pub enum ChromaMode {
    /// Standard YUV 4:2:0 video streaming (with automatic still-frame refinement on clean links).
    #[default]
    Yuv420,
    /// Full-chroma 4:4:4 crisp text mode (aggressive lossless 4:4:4 refinement + full-res chroma).
    Yuv444,
}

impl ChromaMode {
    pub const fn label(self) -> &'static str {
        match self {
            Self::Yuv420 => "4:2:0",
            Self::Yuv444 => "4:4:4",
        }
    }

    pub const fn toggle(self) -> Self {
        match self {
            Self::Yuv420 => Self::Yuv444,
            Self::Yuv444 => Self::Yuv420,
        }
    }
}

/// Header written at the start of every video unidirectional QUIC stream (after stream kind byte).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct VideoFrameHeader {
    pub display_id: u32,
    pub codec: VideoCodecKind,
    pub frame_id: u64,
    pub pts_us: u64,
    pub width: u32,
    pub height: u32,
    pub is_keyframe: bool,
    pub payload_len: u32,
}

/// Supported audio codecs over QUIC datagrams.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum AudioCodecKind {
    Opus,
    /// Raw 16-bit signed interleaved PCM fallback.
    Pcm16,
}

/// Compact header placed at the start of every QUIC audio datagram.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AudioDatagramHeader {
    pub seq: u32,
    pub timestamp_ms: u32,
    pub sample_rate: u32,
    pub channels: u8,
    pub codec: AudioCodecKind,
}

/// Complete audio datagram packet (serialized directly inside one QUIC datagram).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AudioDatagram {
    pub header: AudioDatagramHeader,
    pub payload: Vec<u8>,
}
