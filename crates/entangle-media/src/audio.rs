//! Remote audio engine:
//! - Pure-Rust Opus codec (48 kHz stereo, 20 ms frames = 960 samples/ch)
//! - Cross-platform system audio loopback capture via `cpal` (CoreAudio macOS 14.6+ & WASAPI Windows)
//! - Low-latency jitter-buffered audio playback via `cpal` + lock-free `ringbuf`

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};

use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use entangle_proto::{AudioCodecKind, AudioDatagram, AudioDatagramHeader};
use ringbuf::HeapRb;
use ringbuf::traits::{Consumer, Observer, Producer, Split};
use rusty_opus::{Application, OpusDecoder, OpusEncoder};
use tokio::sync::mpsc;

use crate::MediaError;

pub const AUDIO_SAMPLE_RATE: u32 = 48_000;
pub const AUDIO_CHANNELS: usize = 2;
/// 20 ms frame at 48 kHz = 960 samples per channel (1920 interleaved f32 samples).
pub const AUDIO_FRAME_SAMPLES_PER_CH: usize = 960;
pub const AUDIO_FRAME_INTERLEAVED: usize = AUDIO_FRAME_SAMPLES_PER_CH * AUDIO_CHANNELS;

/// Pure-Rust Opus audio encoder wrapper.
pub struct AudioEncoder {
    encoder: OpusEncoder,
}

impl AudioEncoder {
    pub fn new(bitrate_bps: i32) -> Result<Self, MediaError> {
        let mut encoder = OpusEncoder::new(
            AUDIO_SAMPLE_RATE as i32,
            AUDIO_CHANNELS,
            Application::Audio,
        )
        .map_err(|e| MediaError::Audio(format!("OpusEncoder init failed: {e:?}")))?;
        encoder.bitrate_bps = bitrate_bps;
        Ok(Self { encoder })
    }

    pub fn encode_frame(&mut self, interleaved_f32: &[f32]) -> Result<Vec<u8>, MediaError> {
        if interleaved_f32.len() != AUDIO_FRAME_INTERLEAVED {
            return Err(MediaError::Audio(format!(
                "expected {} samples, got {}",
                AUDIO_FRAME_INTERLEAVED,
                interleaved_f32.len()
            )));
        }
        let mut out = [0u8; 1500];
        let n = self
            .encoder
            .encode(interleaved_f32, AUDIO_FRAME_SAMPLES_PER_CH, &mut out)
            .map_err(|e| MediaError::Audio(format!("Opus encode failed: {e:?}")))?;
        Ok(out[..n].to_vec())
    }
}

/// Pure-Rust Opus audio decoder wrapper with PLC (Packet Loss Concealment).
pub struct AudioDecoder {
    decoder: OpusDecoder,
}

impl AudioDecoder {
    pub fn new() -> Result<Self, MediaError> {
        let decoder = OpusDecoder::new(AUDIO_SAMPLE_RATE as i32, AUDIO_CHANNELS)
            .map_err(|e| MediaError::Audio(format!("OpusDecoder init failed: {e:?}")))?;
        Ok(Self { decoder })
    }

    pub fn decode_packet(&mut self, payload: &[u8]) -> Result<Vec<f32>, MediaError> {
        let mut pcm = vec![0.0f32; AUDIO_FRAME_INTERLEAVED];
        let decoded = self
            .decoder
            .decode(payload, AUDIO_FRAME_SAMPLES_PER_CH, &mut pcm)
            .map_err(|e| MediaError::Audio(format!("Opus decode failed: {e:?}")))?;
        pcm.truncate(decoded * AUDIO_CHANNELS);
        Ok(pcm)
    }

    /// Generate 20 ms of concealed audio when a QUIC datagram is dropped.
    pub fn conceal_loss(&mut self) -> Result<Vec<f32>, MediaError> {
        self.decode_packet(&[])
    }
}

/// Live system-audio loopback capturer emitting encoded `AudioDatagram` packets.
pub struct SystemAudioCapturer {
    #[cfg(not(target_os = "linux"))]
    _stream: cpal::Stream,
    #[cfg(target_os = "linux")]
    _linux: crate::audio_linux::LinuxAudioLoopback,
}

impl SystemAudioCapturer {
    /// Start capturing system audio loopback:
    /// - Windows: WASAPI loopback via `cpal`
    /// - macOS 14.2+: CoreAudio process tap via `cpal`
    /// - Linux: PipeWire `STREAM_CAPTURE_SINK` with PulseAudio `@DEFAULT_MONITOR@` fallback
    pub fn start(tx: mpsc::Sender<AudioDatagram>) -> Result<Self, MediaError> {
        #[cfg(target_os = "linux")]
        {
            let _linux = crate::audio_linux::LinuxAudioLoopback::start(tx)?;
            return Ok(Self { _linux });
        }

        #[cfg(not(target_os = "linux"))]
        {
        #[cfg(target_os = "macos")]
        if !crate::macos_compat::supports_coreaudio_process_tap() {
            let (maj, min, patch) = crate::macos_compat::macos_product_version();
            return Err(MediaError::Audio(format!(
                "macOS system audio loopback requires macOS 14.2+ (current: {maj}.{min}.{patch})"
            )));
        }

        let host = cpal::default_host();
        let device = host
            .default_output_device()
            .ok_or_else(|| MediaError::Audio("no default audio output device for loopback".into()))?;

        let supported = device
            .default_output_config()
            .map_err(|e| MediaError::Audio(format!("default_output_config failed: {e}")))?;

        let src_rate = supported.sample_rate();
        let src_channels = supported.channels() as usize;
        let config: cpal::StreamConfig = supported.into();

        let mut encoder = AudioEncoder::new(96_000)?;
        let mut accum: Vec<f32> = Vec::with_capacity(AUDIO_FRAME_INTERLEAVED * 2);
        let mut seq: u32 = 0;

        let stream = device
            .build_input_stream(
                config,
                move |data: &[f32], _| {
                    // Convert source channels + sample rate to 48 kHz stereo f32.
                    let frames = data.len() / src_channels.max(1);
                    let ratio = src_rate as f64 / AUDIO_SAMPLE_RATE as f64;
                    let dst_frames = ((frames as f64) / ratio).round() as usize;
                    for i in 0..dst_frames {
                        let src_i = (((i as f64) * ratio) as usize).min(frames.saturating_sub(1));
                        let base = src_i * src_channels;
                        let l = data.get(base).copied().unwrap_or(0.0);
                        let r = if src_channels >= 2 {
                            data.get(base + 1).copied().unwrap_or(l)
                        } else {
                            l
                        };
                        accum.push(l);
                        accum.push(r);
                    }

                    while accum.len() >= AUDIO_FRAME_INTERLEAVED {
                        let frame: Vec<f32> = accum.drain(..AUDIO_FRAME_INTERLEAVED).collect();
                        if let Ok(payload) = encoder.encode_frame(&frame) {
                            let pkt = AudioDatagram {
                                header: AudioDatagramHeader {
                                    seq,
                                    timestamp_ms: seq.saturating_mul(20),
                                    sample_rate: AUDIO_SAMPLE_RATE,
                                    channels: AUDIO_CHANNELS as u8,
                                    codec: AudioCodecKind::Opus,
                                },
                                payload,
                            };
                            seq = seq.wrapping_add(1);
                            let _ = tx.try_send(pkt);
                        }
                    }
                },
                |err| {
                    tracing::warn!("system audio loopback stream error: {err}");
                },
                None,
            )
            .map_err(|e| MediaError::Audio(format!("loopback build_input_stream failed: {e}")))?;

        stream
            .play()
            .map_err(|e| MediaError::Audio(format!("loopback stream play failed: {e}")))?;

        Ok(Self { _stream: stream })
        }
    }
}

/// Low-latency jitter-buffered audio player for the Controller side.
pub struct AudioPlayer {
    _stream: cpal::Stream,
    producer: ringbuf::HeapProd<f32>,
    decoder: AudioDecoder,
    muted: Arc<AtomicBool>,
    volume_bits: Arc<AtomicU32>,
}

impl AudioPlayer {
    pub fn start() -> Result<Self, MediaError> {
        let host = cpal::default_host();
        let device = host
            .default_output_device()
            .ok_or_else(|| MediaError::Audio("no default audio output device".into()))?;
        let supported = device
            .default_output_config()
            .map_err(|e| MediaError::Audio(format!("default_output_config failed: {e}")))?;

        let dst_rate = supported.sample_rate();
        let dst_channels = supported.channels() as usize;
        let config: cpal::StreamConfig = supported.into();

        // ~120 ms lock-free ring buffer (6 frames of 20 ms at 48 kHz stereo)
        let rb = HeapRb::<f32>::new(AUDIO_FRAME_INTERLEAVED * 6);
        let (producer, mut consumer) = rb.split();

        let muted = Arc::new(AtomicBool::new(false));
        let volume_bits = Arc::new(AtomicU32::new(1.0f32.to_bits()));
        let muted_cb = muted.clone();
        let vol_cb = volume_bits.clone();

        let stream = device
            .build_output_stream(
                config,
                move |out: &mut [f32], _| {
                    let is_muted = muted_cb.load(Ordering::Relaxed);
                    let vol = f32::from_bits(vol_cb.load(Ordering::Relaxed));
                    let out_frames = out.len() / dst_channels.max(1);
                    let ratio = AUDIO_SAMPLE_RATE as f64 / dst_rate as f64;

                    let mut last_l = 0.0f32;
                    let mut last_r = 0.0f32;
                    let mut src_pos = 0.0f64;

                    for f in 0..out_frames {
                        while src_pos >= 1.0 || f == 0 {
                            if let (Some(l), Some(r)) = (consumer.try_pop(), consumer.try_pop()) {
                                last_l = l;
                                last_r = r;
                            } else {
                                last_l = 0.0;
                                last_r = 0.0;
                            }
                            if f == 0 {
                                break;
                            }
                            src_pos -= 1.0;
                        }
                        src_pos += ratio;

                        let gain = if is_muted { 0.0 } else { vol };
                        let base = f * dst_channels;
                        if dst_channels >= 2 {
                            out[base] = last_l * gain;
                            out[base + 1] = last_r * gain;
                            for c in 2..dst_channels {
                                out[base + c] = 0.0;
                            }
                        } else if dst_channels == 1 {
                            out[base] = (last_l + last_r) * 0.5 * gain;
                        }
                    }
                },
                |err| {
                    tracing::warn!("audio playback stream error: {err}");
                },
                None,
            )
            .map_err(|e| MediaError::Audio(format!("output stream init failed: {e}")))?;

        stream
            .play()
            .map_err(|e| MediaError::Audio(format!("output stream play failed: {e}")))?;

        Ok(Self {
            _stream: stream,
            producer,
            decoder: AudioDecoder::new()?,
            muted,
            volume_bits,
        })
    }

    pub fn push_datagram(&mut self, pkt: &AudioDatagram) -> Result<(), MediaError> {
        let pcm = match pkt.header.codec {
            AudioCodecKind::Opus => self.decoder.decode_packet(&pkt.payload)?,
            AudioCodecKind::Pcm16 => pkt
                .payload
                .as_chunks::<2>()
                .0
                .iter()
                .map(|c| i16::from_le_bytes([c[0], c[1]]) as f32 / 32768.0)
                .collect(),
        };
        // If buffer is nearly full, skip oldest overflow smoothly by only pushing available space.
        if self.producer.vacant_len() >= pcm.len() {
            for sample in pcm {
                let _ = self.producer.try_push(sample);
            }
        }
        Ok(())
    }

    pub fn set_muted(&self, muted: bool) {
        self.muted.store(muted, Ordering::Relaxed);
    }

    pub fn set_volume(&self, volume: f32) {
        self.volume_bits
            .store(volume.clamp(0.0, 1.5).to_bits(), Ordering::Relaxed);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pure_rust_opus_encode_decode_and_plc() {
        let mut enc = AudioEncoder::new(96_000).unwrap();
        let mut dec = AudioDecoder::new().unwrap();

        // Generate a 440 Hz stereo sine wave (20 ms)
        let mut pcm = vec![0.0f32; AUDIO_FRAME_INTERLEAVED];
        for i in 0..AUDIO_FRAME_SAMPLES_PER_CH {
            let t = i as f32 / AUDIO_SAMPLE_RATE as f32;
            let s = (2.0 * std::f32::consts::PI * 440.0 * t).sin() * 0.5;
            pcm[i * 2] = s;
            pcm[i * 2 + 1] = s;
        }

        let encoded = enc.encode_frame(&pcm).unwrap();
        assert!(!encoded.is_empty());
        assert!(encoded.len() < 1200, "Opus 20ms frame must fit one QUIC datagram");

        let decoded = dec.decode_packet(&encoded).unwrap();
        assert_eq!(decoded.len(), AUDIO_FRAME_INTERLEAVED);

        let plc = dec.conceal_loss().unwrap();
        assert_eq!(plc.len(), AUDIO_FRAME_INTERLEAVED);
    }
}
