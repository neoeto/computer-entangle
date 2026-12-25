use entangle_proto::VideoCodecKind;

use crate::codec::{EncodedPacket, VideoDecoder, VideoEncoder};
use crate::{DecodedFrame, FramePixels, MediaError};

pub struct RawRgbaEncoder;

impl VideoEncoder for RawRgbaEncoder {
    fn codec_kind(&self) -> VideoCodecKind {
        VideoCodecKind::RawRgba
    }

    fn backend_name(&self) -> &'static str {
        "RawRGBA"
    }

    fn is_hardware(&self) -> bool {
        false
    }

    fn encode_rgba(
        &mut self,
        rgba: &[u8],
        width: u32,
        height: u32,
        _force_keyframe: bool,
    ) -> Result<EncodedPacket, MediaError> {
        Ok(EncodedPacket {
            codec: VideoCodecKind::RawRgba,
            is_keyframe: true,
            width,
            height,
            data: rgba.to_vec(),
        })
    }

    fn set_bitrate_kbps(&mut self, _bitrate_kbps: u32) {}
}

pub struct RawRgbaDecoder;

impl VideoDecoder for RawRgbaDecoder {
    fn codec_kind(&self) -> VideoCodecKind {
        VideoCodecKind::RawRgba
    }

    fn backend_name(&self) -> &'static str {
        "RawRGBA"
    }

    fn is_hardware(&self) -> bool {
        false
    }

    fn decode(
        &mut self,
        display_id: u32,
        frame_id: u64,
        width: u32,
        height: u32,
        data: &[u8],
    ) -> Result<Option<DecodedFrame>, MediaError> {
        let expected = (width as usize) * (height as usize) * 4;
        if data.len() != expected {
            return Err(MediaError::Codec(format!(
                "raw RGBA size mismatch: got {}, expected {}",
                data.len(),
                expected
            )));
        }
        Ok(Some(DecodedFrame {
            display_id,
            frame_id,
            width,
            height,
            pixels: FramePixels::Rgba(data.to_vec()),
        }))
    }
}
