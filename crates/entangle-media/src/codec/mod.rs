//! Video encoder/decoder trait and platform-aware factory:
//! - macOS: Apple VideoToolbox hardware H.264/H.265 (with OpenH264 software fallback)
//! - Windows: Media Foundation MFT hardware H.264/H.265 (NVENC/QSV/AMF, with OpenH264 fallback)
//! - Universal: Lossless 4:4:4 & RawRgba fallbacks

pub mod lossless;
#[cfg(target_os = "windows")]
pub mod media_foundation;
pub mod mft_helpers;
pub mod openh264_codec;
pub mod raw;
#[cfg(target_os = "macos")]
pub mod videotoolbox;

use entangle_proto::VideoCodecKind;

use crate::{DecodedFrame, MediaError};

#[derive(Debug, Clone)]
pub struct EncodedPacket {
    pub codec: VideoCodecKind,
    pub is_keyframe: bool,
    pub width: u32,
    pub height: u32,
    pub data: Vec<u8>,
}

pub trait VideoEncoder: Send {
    fn codec_kind(&self) -> VideoCodecKind;
    fn backend_name(&self) -> &'static str;
    fn is_hardware(&self) -> bool;

    /// Encode one RGBA8 frame into an Annex-B bitstream (or raw buffer for `RawRgba`).
    fn encode_rgba(
        &mut self,
        rgba: &[u8],
        width: u32,
        height: u32,
        force_keyframe: bool,
    ) -> Result<EncodedPacket, MediaError>;

    /// Adjust target bitrate (kbps) dynamically from the ABR controller.
    fn set_bitrate_kbps(&mut self, bitrate_kbps: u32);
}

pub trait VideoDecoder: Send {
    fn codec_kind(&self) -> VideoCodecKind;
    fn backend_name(&self) -> &'static str;
    fn is_hardware(&self) -> bool;

    /// Decode an incoming packet into a GPU-ready `DecodedFrame` (NV12 or RGBA).
    fn decode(
        &mut self,
        display_id: u32,
        frame_id: u64,
        width: u32,
        height: u32,
        data: &[u8],
    ) -> Result<Option<DecodedFrame>, MediaError>;
}

/// Create the best available encoder for the requested codec (hardware first, then software fallback).
pub fn create_video_encoder(
    preferred: VideoCodecKind,
    width: u32,
    height: u32,
    bitrate_kbps: u32,
    fps: u8,
) -> Result<Box<dyn VideoEncoder>, MediaError> {
    match preferred {
        VideoCodecKind::RawRgba => Ok(Box::new(raw::RawRgbaEncoder)),
        VideoCodecKind::LosslessRgba => Ok(Box::new(lossless::LosslessRgbaEncoder)),
        VideoCodecKind::H265 | VideoCodecKind::H264 => {
            #[cfg(target_os = "macos")]
            {
                if preferred == VideoCodecKind::H265
                    && let Ok(vt) = videotoolbox::VideoToolboxEncoder::new(
                        VideoCodecKind::H265,
                        width,
                        height,
                        bitrate_kbps,
                        fps,
                    )
                {
                    return Ok(Box::new(vt));
                }
                if let Ok(vt) = videotoolbox::VideoToolboxEncoder::new(
                    VideoCodecKind::H264,
                    width,
                    height,
                    bitrate_kbps,
                    fps,
                ) {
                    return Ok(Box::new(vt));
                }
            }
            #[cfg(target_os = "windows")]
            {
                if preferred == VideoCodecKind::H265 {
                    match media_foundation::MftVideoEncoder::new(
                        VideoCodecKind::H265,
                        width,
                        height,
                        bitrate_kbps,
                        fps,
                    ) {
                        Ok(mft) => return Ok(Box::new(mft)),
                        Err(e) => {
                            tracing::warn!(
                                "Windows MFT H.265 encoder unavailable, falling back: {e}"
                            );
                        }
                    }
                }
                match media_foundation::MftVideoEncoder::new(
                    VideoCodecKind::H264,
                    width,
                    height,
                    bitrate_kbps,
                    fps,
                ) {
                    Ok(mft) => return Ok(Box::new(mft)),
                    Err(e) => {
                        tracing::warn!(
                            "Windows MFT H.264 encoder unavailable, falling back to OpenH264: {e}"
                        );
                    }
                }
            }
            #[cfg(not(any(target_os = "macos", target_os = "windows")))]
            let _ = (width, height);

            let sw = openh264_codec::OpenH264Encoder::new(bitrate_kbps, fps)?;
            Ok(Box::new(sw))
        }
    }
}

/// Create a matching video decoder for the wire codec.
pub fn create_video_decoder(codec: VideoCodecKind) -> Result<Box<dyn VideoDecoder>, MediaError> {
    match codec {
        VideoCodecKind::RawRgba => Ok(Box::new(raw::RawRgbaDecoder)),
        VideoCodecKind::LosslessRgba => Ok(Box::new(lossless::LosslessRgbaDecoder)),
        VideoCodecKind::H264 => {
            #[cfg(target_os = "macos")]
            {
                if let Ok(vt) = videotoolbox::VideoToolboxDecoder::new(VideoCodecKind::H264) {
                    return Ok(Box::new(vt));
                }
            }
            #[cfg(target_os = "windows")]
            {
                match media_foundation::MftVideoDecoder::new(VideoCodecKind::H264) {
                    Ok(mft) => return Ok(Box::new(mft)),
                    Err(e) => {
                        tracing::warn!(
                            "Windows MFT H.264 decoder unavailable, falling back to OpenH264: {e}"
                        );
                    }
                }
            }
            let sw = openh264_codec::OpenH264Decoder::new()?;
            Ok(Box::new(sw))
        }
        VideoCodecKind::H265 => {
            #[cfg(target_os = "macos")]
            {
                if let Ok(vt) = videotoolbox::VideoToolboxDecoder::new(VideoCodecKind::H265) {
                    return Ok(Box::new(vt));
                }
            }
            #[cfg(target_os = "windows")]
            {
                match media_foundation::MftVideoDecoder::new(VideoCodecKind::H265) {
                    Ok(mft) => return Ok(Box::new(mft)),
                    Err(e) => {
                        tracing::warn!("Windows MFT H.265 decoder unavailable: {e}");
                    }
                }
            }
            Err(MediaError::Codec(
                "H.265 hardware decoder unavailable on this platform; negotiate H.264".into(),
            ))
        }
    }
}

/// Report supported video codecs for **encoding** (host side) in preference order.
pub fn supported_encode_codecs() -> Vec<VideoCodecKind> {
    #[cfg(target_os = "macos")]
    {
        vec![
            VideoCodecKind::H265,
            VideoCodecKind::H264,
            VideoCodecKind::LosslessRgba,
            VideoCodecKind::RawRgba,
        ]
    }
    #[cfg(target_os = "windows")]
    {
        if media_foundation::has_hevc_encoder_support() {
            vec![
                VideoCodecKind::H265,
                VideoCodecKind::H264,
                VideoCodecKind::LosslessRgba,
                VideoCodecKind::RawRgba,
            ]
        } else {
            vec![
                VideoCodecKind::H264,
                VideoCodecKind::LosslessRgba,
                VideoCodecKind::RawRgba,
            ]
        }
    }
    #[cfg(not(any(target_os = "macos", target_os = "windows")))]
    {
        vec![
            VideoCodecKind::H264,
            VideoCodecKind::LosslessRgba,
            VideoCodecKind::RawRgba,
        ]
    }
}

/// Report supported video codecs for **decoding** (controller side) in preference order.
/// Only advertises H.265 when hardware-accelerated HEVC decoding is actually available so
/// controllers do not fall into a slow software HEVC decoder.
pub fn supported_decode_codecs() -> Vec<VideoCodecKind> {
    #[cfg(target_os = "macos")]
    {
        vec![
            VideoCodecKind::H265,
            VideoCodecKind::H264,
            VideoCodecKind::LosslessRgba,
            VideoCodecKind::RawRgba,
        ]
    }
    #[cfg(target_os = "windows")]
    {
        if media_foundation::has_hevc_decoder_support() {
            vec![
                VideoCodecKind::H265,
                VideoCodecKind::H264,
                VideoCodecKind::LosslessRgba,
                VideoCodecKind::RawRgba,
            ]
        } else {
            vec![
                VideoCodecKind::H264,
                VideoCodecKind::LosslessRgba,
                VideoCodecKind::RawRgba,
            ]
        }
    }
    #[cfg(not(any(target_os = "macos", target_os = "windows")))]
    {
        vec![
            VideoCodecKind::H264,
            VideoCodecKind::LosslessRgba,
            VideoCodecKind::RawRgba,
        ]
    }
}

/// Report supported codecs on this platform in preference order (defaults to host encode codecs).
pub fn supported_video_codecs() -> Vec<VideoCodecKind> {
    supported_encode_codecs()
}
