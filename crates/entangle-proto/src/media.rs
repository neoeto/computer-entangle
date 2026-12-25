use serde::{Deserialize, Serialize};

/// Supported video codecs in preference order.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum VideoCodecKind {
    H265,
    H264,
    /// Uncompressed RGBA / BGRA tile fallback for debugging or zero-codec environments.
    RawRgba,
}

impl VideoCodecKind {
    pub const fn label(&self) -> &'static str {
        match self {
            Self::H265 => "H.265/HEVC",
            Self::H264 => "H.264/AVC",
            Self::RawRgba => "Raw RGBA",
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
