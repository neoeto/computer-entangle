//! Cross-platform H.264 encoder & decoder backed by Cisco OpenH264 (`openh264` crate).

use entangle_proto::VideoCodecKind;
use openh264::OpenH264API;
use openh264::decoder::Decoder;
use openh264::encoder::{BitRate, Encoder, EncoderConfig, FrameRate, FrameType};
use openh264::formats::{YUVSource, YUVSlices};

use crate::codec::{EncodedPacket, VideoDecoder, VideoEncoder};
use crate::{DecodedFrame, FramePixels, MediaError, i420_to_nv12, rgba_to_i420};

pub struct OpenH264Encoder {
    encoder: Encoder,
    bitrate_kbps: u32,
    fps: u8,
    last_dims: (u32, u32),
}

impl OpenH264Encoder {
    pub fn new(bitrate_kbps: u32, fps: u8) -> Result<Self, MediaError> {
        let encoder = Self::build_encoder(bitrate_kbps, fps)?;
        Ok(Self {
            encoder,
            bitrate_kbps,
            fps,
            last_dims: (0, 0),
        })
    }

    fn build_encoder(bitrate_kbps: u32, fps: u8) -> Result<Encoder, MediaError> {
        let config = EncoderConfig::new()
            .bitrate(BitRate::from_bps(bitrate_kbps.saturating_mul(1000)))
            .max_frame_rate(FrameRate::from_hz(fps.max(1) as f32))
            .skip_frames(false);
        Encoder::with_api_config(OpenH264API::from_source(), config)
            .map_err(|e| MediaError::Codec(format!("OpenH264 encoder init failed: {e}")))
    }
}

impl VideoEncoder for OpenH264Encoder {
    fn codec_kind(&self) -> VideoCodecKind {
        VideoCodecKind::H264
    }

    fn backend_name(&self) -> &'static str {
        "OpenH264 (SW)"
    }

    fn is_hardware(&self) -> bool {
        false
    }

    fn encode_rgba(
        &mut self,
        rgba: &[u8],
        width: u32,
        height: u32,
        force_keyframe: bool,
    ) -> Result<EncodedPacket, MediaError> {
        let w = (width as usize) & !1;
        let h = (height as usize) & !1;
        if w < 16 || h < 16 {
            return Err(MediaError::Codec(format!("frame too small: {w}x{h}")));
        }
        if self.last_dims != (w as u32, h as u32) {
            self.encoder = Self::build_encoder(self.bitrate_kbps, self.fps)?;
            self.last_dims = (w as u32, h as u32);
        }
        if force_keyframe {
            self.encoder.force_intra_frame();
        }

        let (y, u, v) = rgba_to_i420(rgba, width as usize, height as usize);
        let yuv = YUVSlices::new((&y, &u, &v), (w, h), (w, w / 2, w / 2));

        let bitstream = self
            .encoder
            .encode(&yuv)
            .map_err(|e| MediaError::Codec(format!("OpenH264 encode failed: {e}")))?;

        let is_keyframe = matches!(bitstream.frame_type(), FrameType::IDR | FrameType::I);
        let data = bitstream.to_vec();

        Ok(EncodedPacket {
            codec: VideoCodecKind::H264,
            is_keyframe,
            width: w as u32,
            height: h as u32,
            data,
        })
    }

    fn set_bitrate_kbps(&mut self, bitrate_kbps: u32) {
        if self.bitrate_kbps.abs_diff(bitrate_kbps) >= 500 {
            self.bitrate_kbps = bitrate_kbps;
            if let Ok(enc) = Self::build_encoder(self.bitrate_kbps, self.fps) {
                self.encoder = enc;
            }
        }
    }
}

pub struct OpenH264Decoder {
    decoder: Decoder,
}

impl OpenH264Decoder {
    pub fn new() -> Result<Self, MediaError> {
        let decoder = Decoder::new()
            .map_err(|e| MediaError::Codec(format!("OpenH264 decoder init failed: {e}")))?;
        Ok(Self { decoder })
    }
}

impl VideoDecoder for OpenH264Decoder {
    fn codec_kind(&self) -> VideoCodecKind {
        VideoCodecKind::H264
    }

    fn backend_name(&self) -> &'static str {
        "OpenH264 (SW)"
    }

    fn is_hardware(&self) -> bool {
        false
    }

    fn decode(
        &mut self,
        display_id: u32,
        frame_id: u64,
        _width: u32,
        _height: u32,
        data: &[u8],
    ) -> Result<Option<DecodedFrame>, MediaError> {
        let maybe_yuv = self
            .decoder
            .decode(data)
            .map_err(|e| MediaError::Codec(format!("OpenH264 decode failed: {e}")))?;

        let Some(yuv) = maybe_yuv else {
            return Ok(None);
        };

        let (w, h) = yuv.dimensions();
        let (ys, us, vs) = yuv.strides();
        let (y, uv) = i420_to_nv12(yuv.y(), yuv.u(), yuv.v(), ys, us, vs, w, h);

        Ok(Some(DecodedFrame {
            display_id,
            frame_id,
            width: (w & !1) as u32,
            height: (h & !1) as u32,
            pixels: FramePixels::Nv12 { y, uv },
        }))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::capture::{MockScreenCapturer, ScreenCapturer};

    #[test]
    fn openh264_roundtrip_mock_capture_produces_nv12_frame() {
        let capturer = MockScreenCapturer::new(320, 240);
        let frame = capturer.capture_frame(1, 0).unwrap();

        let mut enc = OpenH264Encoder::new(2_000, 30).unwrap();
        let mut dec = OpenH264Decoder::new().unwrap();

        let pkt = enc
            .encode_rgba(&frame.rgba, frame.width, frame.height, true)
            .unwrap();
        assert!(pkt.is_keyframe);
        assert!(!pkt.data.is_empty());

        let decoded = dec
            .decode(1, 1, pkt.width, pkt.height, &pkt.data)
            .unwrap()
            .expect("keyframe should decode immediately");
        assert_eq!(decoded.width, 320);
        assert_eq!(decoded.height, 240);
        assert!(matches!(decoded.pixels, FramePixels::Nv12 { .. }));
    }
}
