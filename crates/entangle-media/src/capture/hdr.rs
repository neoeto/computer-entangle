use std::{mem::MaybeUninit, sync::OnceLock};

use half::f16;
use rayon::prelude::*;
use xcap::HdrImage;

const KNEE: f32 = 0.75;
const SRGB_STEPS: usize = 4096;
const PIXELS_PER_CHUNK: usize = 32_768;

/// Converts xcap's linear scRGB (including its normalized HDR10 input) into SDR sRGB.
/// The white level incorporates the Windows SDR content brightness setting.
#[derive(Default)]
pub(super) struct ToneMapper {
    white_scale: f32,
    linear: Vec<f32>,
}

impl ToneMapper {
    pub(super) fn map(&mut self, frame: &HdrImage, rgba: &mut Vec<u8>) {
        let white_scale = frame.reference_white_nits() / frame.sdr_white_nits();
        if self.linear.is_empty() || self.white_scale != white_scale {
            self.white_scale = white_scale;
            self.linear.clear();
            self.linear.extend((0..=u16::MAX).map(|bits| {
                let linear = f16::from_bits(bits).to_f32() * white_scale;
                if linear.is_finite() { linear } else { 0.0 }
            }));
        }

        let linear = &self.linear;
        let srgb = srgb_table();
        let len = frame.as_bytes().len() / 6 * 4;
        rgba.clear();
        rgba.reserve(len);
        frame
            .as_bytes()
            .par_chunks(PIXELS_PER_CHUNK * 6)
            .zip(rgba.spare_capacity_mut()[..len].par_chunks_mut(PIXELS_PER_CHUNK * 4))
            .for_each(|(src, dst)| {
                for (src, dst) in src
                    .as_chunks::<6>()
                    .0
                    .iter()
                    .zip(dst.as_chunks_mut::<4>().0)
                {
                    let mut r = linear[u16::from_le_bytes([src[0], src[1]]) as usize];
                    let mut g = linear[u16::from_le_bytes([src[2], src[3]]) as usize];
                    let mut b = linear[u16::from_le_bytes([src[4], src[5]]) as usize];
                    let min = r.min(g).min(b);
                    // Bring out-of-gamut colors into sRGB by mixing toward neutral at constant luma.
                    if min < 0.0 {
                        let luma = (0.2126 * r + 0.7152 * g + 0.0722 * b).max(0.0);
                        let saturation = luma / (luma - min);
                        r = luma + (r - luma) * saturation;
                        g = luma + (g - luma) * saturation;
                        b = luma + (b - luma) * saturation;
                    }

                    let peak = r.max(g).max(b);
                    if peak > KNEE {
                        // A smooth shoulder approaches white without clipping HDR highlights.
                        // Apply the same gain to all channels to preserve their ratios.
                        let excess = peak - KNEE;
                        let headroom = 1.0 - KNEE;
                        let gain = (KNEE + headroom * excess / (headroom + excess)) / peak;
                        r *= gain;
                        g *= gain;
                        b *= gain;
                    }
                    *dst = [lookup(srgb, r), lookup(srgb, g), lookup(srgb, b), 255]
                        .map(MaybeUninit::new);
                }
            });
        // HdrImage stores whole RGB16 pixels. The chunks above initialize four
        // bytes for each of those pixels, including the final partial chunk.
        unsafe { rgba.set_len(len) };
    }
}

fn lookup(table: &[u8; SRGB_STEPS + 1], value: f32) -> u8 {
    table[((value * SRGB_STEPS as f32 + 0.5) as usize).min(SRGB_STEPS)]
}

fn srgb_table() -> &'static [u8; SRGB_STEPS + 1] {
    static TABLE: OnceLock<[u8; SRGB_STEPS + 1]> = OnceLock::new();
    TABLE.get_or_init(|| {
        std::array::from_fn(|i| {
            let t = i as f32 / SRGB_STEPS as f32;
            let srgb = if t <= 0.003_130_8 {
                12.92 * t
            } else {
                1.055 * t.powf(1.0 / 2.4) - 0.055
            };
            (srgb * 255.0).round() as u8
        })
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normalizes_windows_white_and_preserves_highlight_steps() {
        let pixels = [
            [0.0; 3],
            [0.45; 3],
            [2.5; 3],
            [5.0; 3],
            [12.5; 3],
            [5.0, 1.0, -0.5],
        ];
        let raw = pixels
            .into_iter()
            .flatten()
            .flat_map(|v| f16::from_f32(v).to_le_bytes())
            .collect();
        let input = HdrImage::new(6, 1, raw, 80.0).with_sdr_white(200.0);
        let mut rgba = Vec::new();
        ToneMapper::default().map(&input, &mut rgba);
        assert_eq!(&rgba[..4], &[0, 0, 0, 255]);
        assert!((116..=119).contains(&rgba[4]));
        assert!((238..=242).contains(&rgba[8]));
        assert!(rgba[8] < rgba[12] && rgba[12] < rgba[16]);
        assert!(rgba[20] > rgba[21] && rgba[21] > rgba[22]);
        assert!(rgba.as_chunks::<4>().0.iter().all(|p| p[3] == 255));
    }

    #[test]
    fn maps_the_tail_of_a_parallel_frame_when_reusing_output() {
        let pixels = PIXELS_PER_CHUNK + 1;
        let channel = f16::from_f32(0.5).to_le_bytes();
        let sample = [
            channel[0], channel[1], channel[0], channel[1], channel[0], channel[1],
        ];
        let input = HdrImage::new(pixels as u32, 1, sample.repeat(pixels), 80.0);
        let mut output = vec![42; pixels * 4 + 8];
        let mut mapper = ToneMapper::default();
        for input in [input.clone(), input.with_sdr_white(160.0)] {
            mapper.map(&input, &mut output);
            assert_eq!(output.len(), pixels * 4);
            assert_eq!(&output[..4], &output[output.len() - 4..]);
            assert_eq!(output[output.len() - 1], 255);
        }
    }
}
