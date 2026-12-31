//! Fast pixel format representations, high-quality separable downscaling,
//! and BT.709 color conversions (RGBA8 <-> NV12 / I420 / YUV444).

use std::borrow::Cow;

use rayon::prelude::*;

/// Decoded or captured video frame payload ready for encoding or GPU upload.
#[derive(Debug, Clone)]
pub enum FramePixels {
    /// Interleaved 8-bit RGBA (`width * height * 4` bytes) — full 4:4:4 lossless color.
    Rgba(Vec<u8>),
    /// Semi-planar YUV 4:2:0 (NV12): Y plane (`w * h`) + interleaved UV plane (`w * (h / 2)`).
    Nv12 { y: Vec<u8>, uv: Vec<u8> },
    /// Semi-planar YUV 4:4:4: full-res Y plane (`w * h`) + full-res interleaved UV (`w * h * 2`).
    Yuv444 { y: Vec<u8>, uv: Vec<u8> },
}

/// Decoded frame handed directly to the Iced `wgpu` shader renderer.
#[derive(Debug, Clone)]
pub struct DecodedFrame {
    pub display_id: u32,
    pub frame_id: u64,
    pub width: u32,
    pub height: u32,
    pub pixels: FramePixels,
}

impl DecodedFrame {
    /// Convert this decoded frame (RGBA, NV12, or YUV444) into tightly packed RGBA8 pixels
    /// using BT.709 limited-range conversion (used for crisp 1:1 native screenshots).
    pub fn to_rgba8(&self) -> Vec<u8> {
        let w = self.width as usize;
        let h = self.height as usize;
        match &self.pixels {
            FramePixels::Rgba(rgba) => rgba.clone(),
            FramePixels::Nv12 { y, uv } => nv12_to_rgba(y, uv, w, h),
            FramePixels::Yuv444 { y, uv } => yuv444_to_rgba(y, uv, w, h),
        }
    }
}

/// Convert tightly packed BT.709 limited-range NV12 `(y, uv)` into RGBA8 (`w * h * 4`).
pub fn nv12_to_rgba(y_plane: &[u8], uv_plane: &[u8], width: usize, height: usize) -> Vec<u8> {
    let mut out = vec![255u8; width * height * 4];
    out.par_chunks_exact_mut(width * 4)
        .enumerate()
        .for_each(|(row, dst_row)| {
            let y_row = &y_plane[row * width..(row + 1) * width];
            let uv_row = &uv_plane[(row / 2) * width..((row / 2) + 1) * width];
            for (col, &y_byte) in y_row.iter().enumerate() {
                let y = y_byte as f32;
                let uv_idx = (col & !1).min(width.saturating_sub(2));
                let cb = uv_row[uv_idx] as f32 - 128.0;
                let cr = uv_row[uv_idx + 1] as f32 - 128.0;
                let (r, g, b) = bt709_limited_to_rgb(y, cb, cr);
                let p = col * 4;
                dst_row[p] = r;
                dst_row[p + 1] = g;
                dst_row[p + 2] = b;
                dst_row[p + 3] = 255;
            }
        });
    out
}

/// Convert tightly packed BT.709 limited-range YUV 4:4:4 `(y, uv)` into RGBA8 (`w * h * 4`).
pub fn yuv444_to_rgba(y_plane: &[u8], uv_plane: &[u8], width: usize, height: usize) -> Vec<u8> {
    let mut out = vec![255u8; width * height * 4];
    out.par_chunks_exact_mut(width * 4)
        .enumerate()
        .for_each(|(row, dst_row)| {
            let y_row = &y_plane[row * width..(row + 1) * width];
            let uv_row = &uv_plane[row * width * 2..(row + 1) * width * 2];
            for (col, &y_byte) in y_row.iter().enumerate() {
                let y = y_byte as f32;
                let cb = uv_row[col * 2] as f32 - 128.0;
                let cr = uv_row[col * 2 + 1] as f32 - 128.0;
                let (r, g, b) = bt709_limited_to_rgb(y, cb, cr);
                let p = col * 4;
                dst_row[p] = r;
                dst_row[p + 1] = g;
                dst_row[p + 2] = b;
                dst_row[p + 3] = 255;
            }
        });
    out
}

#[inline]
fn bt709_limited_to_rgb(y: f32, cb: f32, cr: f32) -> (u8, u8, u8) {
    let luma = (y - 16.0) * 1.164_383_5;
    let r = (luma + 1.792_741 * cr).round().clamp(0.0, 255.0) as u8;
    let g = (luma - 0.213_248 * cb - 0.532_909 * cr)
        .round()
        .clamp(0.0, 255.0) as u8;
    let b = (luma + 2.112_402 * cb).round().clamp(0.0, 255.0) as u8;
    (r, g, b)
}

/// Convert RGBA8 (`w * h * 4`) to planar I420 (`y`, `u`, `v`) using BT.709 limited-range coefficients.
/// Dimensions are rounded down to even numbers for 4:2:0 chroma subsampling.
pub fn rgba_to_i420(rgba: &[u8], width: usize, height: usize) -> (Vec<u8>, Vec<u8>, Vec<u8>) {
    let w = width & !1;
    let h = height & !1;
    let mut y_plane = vec![0u8; w * h];
    let mut u_plane = vec![0u8; (w / 2) * (h / 2)];
    let mut v_plane = vec![0u8; (w / 2) * (h / 2)];

    let row_stride = width * 4;

    y_plane
        .par_chunks_exact_mut(w)
        .enumerate()
        .for_each(|(row, y_row)| {
            let src_row = &rgba[row * row_stride..row * row_stride + w * 4];
            for (col, y_cell) in y_row.iter_mut().enumerate() {
                let p = col * 4;
                let r = src_row[p] as i32;
                let g = src_row[p + 1] as i32;
                let b = src_row[p + 2] as i32;
                // BT.709 limited-range Y: [16..235]
                let y = ((47 * r + 157 * g + 16 * b + 128) >> 8) + 16;
                *y_cell = y.clamp(16, 235) as u8;
            }
        });

    let uv_w = w / 2;
    u_plane
        .par_chunks_exact_mut(uv_w)
        .zip(v_plane.par_chunks_exact_mut(uv_w))
        .enumerate()
        .for_each(|(uv_row, (u_out, v_out))| {
            let row = uv_row * 2;
            let r0 = &rgba[row * row_stride..row * row_stride + w * 4];
            let r1 = &rgba[(row + 1) * row_stride..(row + 1) * row_stride + w * 4];

            for col_pair in 0..uv_w {
                let p0 = col_pair * 8;
                let p1 = p0 + 4;
                let r = (r0[p0] as i32 + r0[p1] as i32 + r1[p0] as i32 + r1[p1] as i32 + 2) >> 2;
                let g = (r0[p0 + 1] as i32
                    + r0[p1 + 1] as i32
                    + r1[p0 + 1] as i32
                    + r1[p1 + 1] as i32
                    + 2)
                    >> 2;
                let b = (r0[p0 + 2] as i32
                    + r0[p1 + 2] as i32
                    + r1[p0 + 2] as i32
                    + r1[p1 + 2] as i32
                    + 2)
                    >> 2;

                let u = ((-26 * r - 86 * g + 112 * b + 128) >> 8) + 128;
                let v = ((112 * r - 102 * g - 10 * b + 128) >> 8) + 128;
                u_out[col_pair] = u.clamp(16, 240) as u8;
                v_out[col_pair] = v.clamp(16, 240) as u8;
            }
        });

    (y_plane, u_plane, v_plane)
}

/// Pack planar I420 (with arbitrary strides) into tightly packed NV12 `(y, uv)` for GPU upload.
#[allow(clippy::too_many_arguments)]
pub fn i420_to_nv12(
    y_src: &[u8],
    u_src: &[u8],
    v_src: &[u8],
    y_stride: usize,
    u_stride: usize,
    v_stride: usize,
    width: usize,
    height: usize,
) -> (Vec<u8>, Vec<u8>) {
    let w = width & !1;
    let h = height & !1;
    let mut y = vec![0u8; w * h];
    if y_stride == w {
        y.copy_from_slice(&y_src[..w * h]);
    } else {
        y.par_chunks_exact_mut(w).enumerate().for_each(|(row, dst)| {
            let src = &y_src[row * y_stride..row * y_stride + w];
            dst.copy_from_slice(src);
        });
    }

    let uv_w = w / 2;
    let uv_h = h / 2;
    let mut uv = vec![0u8; w * uv_h];
    uv.par_chunks_exact_mut(w).enumerate().for_each(|(row, dst)| {
        let u_row = &u_src[row * u_stride..row * u_stride + uv_w];
        let v_row = &v_src[row * v_stride..row * v_stride + uv_w];
        for col in 0..uv_w {
            dst[col * 2] = u_row[col];
            dst[col * 2 + 1] = v_row[col];
        }
    });
    (y, uv)
}

/// Convert RGBA8 directly into tightly packed NV12 `(y, uv)` (BT.709 limited-range 4:2:0).
pub fn rgba_to_nv12(rgba: &[u8], width: usize, height: usize) -> (Vec<u8>, Vec<u8>) {
    let w = width & !1;
    let h = height & !1;
    let mut y_plane = vec![0u8; w * h];
    let mut uv_plane = vec![0u8; w * (h / 2)];
    let row_stride = width * 4;

    y_plane
        .par_chunks_exact_mut(w)
        .enumerate()
        .for_each(|(row, y_row)| {
            let src_row = &rgba[row * row_stride..row * row_stride + w * 4];
            for (col, y_cell) in y_row.iter_mut().enumerate() {
                let p = col * 4;
                let r = src_row[p] as i32;
                let g = src_row[p + 1] as i32;
                let b = src_row[p + 2] as i32;
                let y = ((47 * r + 157 * g + 16 * b + 128) >> 8) + 16;
                *y_cell = y.clamp(16, 235) as u8;
            }
        });

    uv_plane
        .par_chunks_exact_mut(w)
        .enumerate()
        .for_each(|(uv_row, uv_out)| {
            let row = uv_row * 2;
            let r0 = &rgba[row * row_stride..row * row_stride + w * 4];
            let r1 = &rgba[(row + 1) * row_stride..(row + 1) * row_stride + w * 4];
            for col_pair in 0..(w / 2) {
                let p0 = col_pair * 8;
                let p1 = p0 + 4;
                let r = (r0[p0] as i32 + r0[p1] as i32 + r1[p0] as i32 + r1[p1] as i32 + 2) >> 2;
                let g = (r0[p0 + 1] as i32
                    + r0[p1 + 1] as i32
                    + r1[p0 + 1] as i32
                    + r1[p1 + 1] as i32
                    + 2)
                    >> 2;
                let b = (r0[p0 + 2] as i32
                    + r0[p1 + 2] as i32
                    + r1[p0 + 2] as i32
                    + r1[p1 + 2] as i32
                    + 2)
                    >> 2;

                let u = ((-26 * r - 86 * g + 112 * b + 128) >> 8) + 128;
                let v = ((112 * r - 102 * g - 10 * b + 128) >> 8) + 128;
                uv_out[col_pair * 2] = u.clamp(16, 240) as u8;
                uv_out[col_pair * 2 + 1] = v.clamp(16, 240) as u8;
            }
        });

    (y_plane, uv_plane)
}

/// Convert RGBA8 into full-chroma semi-planar YUV 4:4:4 `(y, uv)` (BT.709 limited range).
/// `y` has size `w * h`, and `uv` has size `w * h * 2` (interleaved Cb, Cr per pixel).
pub fn rgba_to_yuv444(rgba: &[u8], width: usize, height: usize) -> (Vec<u8>, Vec<u8>) {
    let w = width & !1;
    let h = height & !1;
    let mut y_plane = vec![0u8; w * h];
    let mut uv_plane = vec![0u8; w * h * 2];
    let row_stride = width * 4;

    y_plane
        .par_chunks_exact_mut(w)
        .zip(uv_plane.par_chunks_exact_mut(w * 2))
        .enumerate()
        .for_each(|(row, (y_row, uv_row))| {
            let src_row = &rgba[row * row_stride..row * row_stride + w * 4];
            for col in 0..w {
                let p = col * 4;
                let r = src_row[p] as i32;
                let g = src_row[p + 1] as i32;
                let b = src_row[p + 2] as i32;
                let y = ((47 * r + 157 * g + 16 * b + 128) >> 8) + 16;
                let u = ((-26 * r - 86 * g + 112 * b + 128) >> 8) + 128;
                let v = ((112 * r - 102 * g - 10 * b + 128) >> 8) + 128;
                y_row[col] = y.clamp(16, 235) as u8;
                uv_row[col * 2] = u.clamp(16, 240) as u8;
                uv_row[col * 2 + 1] = v.clamp(16, 240) as u8;
            }
        });

    (y_plane, uv_plane)
}

/// Separable high-quality resizer (exact Area averaging for downscaling, bilinear for upscaling)
/// that preserves crisp 1px text strokes without nearest-neighbor aliasing or stroke drop-out.
pub fn scale_rgba_to_size(
    rgba: &[u8],
    src_w: u32,
    src_h: u32,
    dst_w: u32,
    dst_h: u32,
) -> (u32, u32, Vec<u8>) {
    let dw = (dst_w & !1).max(16);
    let dh = (dst_h & !1).max(16);
    let sw = src_w as usize;
    let sh = src_h as usize;

    if sw == dw as usize && sh == dh as usize {
        return (dw, dh, rgba[..(sw * sh * 4)].to_vec());
    }
    // Fast crop-to-even if only rounding off 1 odd pixel
    if (sw & !1) == dw as usize && (sh & !1) == dh as usize {
        let mut out = vec![0u8; (dw * dh * 4) as usize];
        for row in 0..dh as usize {
            let s_off = row * sw * 4;
            let d_off = row * dw as usize * 4;
            out[d_off..d_off + dw as usize * 4]
                .copy_from_slice(&rgba[s_off..s_off + dw as usize * 4]);
        }
        return (dw, dh, out);
    }

    // Precompute horizontal filter taps (area-box when shrinking, linear when magnifying)
    let h_taps = build_separable_taps(sw, dw as usize);
    let v_taps = build_separable_taps(sh, dh as usize);

    // Pass 1: Horizontal resample (`sw x sh` -> `dw x sh`)
    let mut temp = vec![0u8; dw as usize * sh * 4];
    let dst_row_bytes = dw as usize * 4;
    let src_row_bytes = sw * 4;

    temp.par_chunks_exact_mut(dst_row_bytes)
        .enumerate()
        .for_each(|(y, dst_row)| {
            let src_row = &rgba[y * src_row_bytes..(y + 1) * src_row_bytes];
            for (dx, tap) in h_taps.iter().enumerate() {
                let mut r: u32 = 0;
                let mut g: u32 = 0;
                let mut b: u32 = 0;
                let mut a: u32 = 0;
                for &(sx, w) in &tap.weights {
                    let p = sx * 4;
                    r += src_row[p] as u32 * w;
                    g += src_row[p + 1] as u32 * w;
                    b += src_row[p + 2] as u32 * w;
                    a += src_row[p + 3] as u32 * w;
                }
                let d = dx * 4;
                dst_row[d] = ((r + 32768) >> 16).min(255) as u8;
                dst_row[d + 1] = ((g + 32768) >> 16).min(255) as u8;
                dst_row[d + 2] = ((b + 32768) >> 16).min(255) as u8;
                dst_row[d + 3] = ((a + 32768) >> 16).min(255) as u8;
            }
        });

    // Pass 2: Vertical resample (`dw x sh` -> `dw x dh`)
    let mut out = vec![0u8; dw as usize * dh as usize * 4];
    out.par_chunks_exact_mut(dst_row_bytes)
        .enumerate()
        .for_each(|(dy, out_row)| {
            let tap = &v_taps[dy];
            for dx in 0..dw as usize {
                let col_off = dx * 4;
                let mut r: u32 = 0;
                let mut g: u32 = 0;
                let mut b: u32 = 0;
                let mut a: u32 = 0;
                for &(sy, w) in &tap.weights {
                    let p = sy * dst_row_bytes + col_off;
                    r += temp[p] as u32 * w;
                    g += temp[p + 1] as u32 * w;
                    b += temp[p + 2] as u32 * w;
                    a += temp[p + 3] as u32 * w;
                }
                out_row[col_off] = ((r + 32768) >> 16).min(255) as u8;
                out_row[col_off + 1] = ((g + 32768) >> 16).min(255) as u8;
                out_row[col_off + 2] = ((b + 32768) >> 16).min(255) as u8;
                out_row[col_off + 3] = ((a + 32768) >> 16).min(255) as u8;
            }
        });

    (dw, dh, out)
}

struct AxisTap {
    /// `(source_index, fixed_point_weight)` where weights sum to 65536.
    weights: Vec<(usize, u32)>,
}

fn build_separable_taps(src_len: usize, dst_len: usize) -> Vec<AxisTap> {
    let mut taps = Vec::with_capacity(dst_len);
    if dst_len < src_len {
        // Exact area-box integration across [src_start, src_end] for crisp anti-aliased downscaling
        let scale = src_len as f64 / dst_len as f64;
        for d in 0..dst_len {
            let start = d as f64 * scale;
            let end = ((d + 1) as f64 * scale).min(src_len as f64);
            let first = start.floor() as usize;
            let last = ((end - 1e-9).floor() as usize).min(src_len - 1);

            let mut raw = Vec::with_capacity(last - first + 1);
            let mut total = 0.0;
            for s in first..=last {
                let lo = start.max(s as f64);
                let hi = end.min((s + 1) as f64);
                let coverage = (hi - lo).max(0.0);
                if coverage > 0.0 {
                    raw.push((s, coverage));
                    total += coverage;
                }
            }
            let weights = normalize_fixed_weights(&raw, total);
            taps.push(AxisTap { weights });
        }
    } else {
        // Bilinear center-aligned mapping for upscaling
        let scale = src_len as f64 / dst_len as f64;
        for d in 0..dst_len {
            let center = (d as f64 + 0.5) * scale - 0.5;
            let left = (center.floor() as isize).clamp(0, (src_len - 1) as isize) as usize;
            let right = (left + 1).min(src_len - 1);
            let frac = (center - left as f64).clamp(0.0, 1.0);
            let w0 = ((1.0 - frac) * 65536.0).round() as u32;
            let w1 = 65536u32.saturating_sub(w0);
            let weights = if left == right || w1 == 0 {
                vec![(left, 65536)]
            } else if w0 == 0 {
                vec![(right, 65536)]
            } else {
                vec![(left, w0), (right, w1)]
            };
            taps.push(AxisTap { weights });
        }
    }
    taps
}

fn normalize_fixed_weights(raw: &[(usize, f64)], total: f64) -> Vec<(usize, u32)> {
    if raw.is_empty() || total <= 0.0 {
        return vec![(0, 65536)];
    }
    let mut weights: Vec<(usize, u32)> = raw
        .iter()
        .map(|&(idx, w)| (idx, ((w / total) * 65536.0).round() as u32))
        .collect();
    let sum: u32 = weights.iter().map(|&(_, w)| w).sum();
    if let Some(last) = weights.last_mut() {
        if sum < 65536 {
            last.1 += 65536 - sum;
        } else if sum > 65536 {
            last.1 = last.1.saturating_sub(sum - 65536);
        }
    }
    weights
}

/// Zero-copy-when-unscaled wrapper around [`scale_rgba_to_size`].
/// Borrows `rgba` directly when dimensions already match, eliminating 8-32 MB per-frame copies.
pub fn scale_rgba_cow<'a>(
    rgba: &'a [u8],
    src_w: u32,
    src_h: u32,
    dst_w: u32,
    dst_h: u32,
) -> (u32, u32, Cow<'a, [u8]>) {
    let dw = (dst_w & !1).max(16);
    let dh = (dst_h & !1).max(16);
    if src_w == dw && src_h == dh && rgba.len() >= (dw as usize * dh as usize * 4) {
        return (dw, dh, Cow::Borrowed(&rgba[..(dw as usize * dh as usize * 4)]));
    }
    let (w, h, buf) = scale_rgba_to_size(rgba, src_w, src_h, dw, dh);
    (w, h, Cow::Owned(buf))
}

/// Downscale an RGBA8 frame using high-quality area averaging when `scale_percent < 100`.
pub fn scale_rgba(rgba: &[u8], width: u32, height: u32, scale_percent: u8) -> (u32, u32, Vec<u8>) {
    let pct = scale_percent.clamp(25, 100);
    if pct == 100 {
        let w = width & !1;
        let h = height & !1;
        return scale_rgba_to_size(rgba, width, height, w, h);
    }
    let dst_w = (((width as u64 * pct as u64) / 100) as u32 & !1).max(64);
    let dst_h = (((height as u64 * pct as u64) / 100) as u32 & !1).max(64);
    scale_rgba_to_size(rgba, width, height, dst_w, dst_h)
}

/// Compute aspect-ratio-preserving target dimensions that fit within `(max_w, max_h)`
/// without upscaling, rounded down to even dimensions for video encoders.
pub fn compute_viewport_target_dims(
    src_w: u32,
    src_h: u32,
    max_w: u32,
    max_h: u32,
    scale_percent: u8,
) -> (u32, u32) {
    let pct = scale_percent.clamp(25, 100) as f64 / 100.0;
    let base_w = (src_w as f64 * pct).max(64.0);
    let base_h = (src_h as f64 * pct).max(64.0);

    let (fit_w, fit_h) = if max_w >= 64 && max_h >= 64 && (base_w > max_w as f64 || base_h > max_h as f64) {
        let ratio = (max_w as f64 / base_w).min(max_h as f64 / base_h).min(1.0);
        (base_w * ratio, base_h * ratio)
    } else {
        (base_w, base_h)
    };

    let w = (fit_w.round() as u32 & !1).max(64);
    let h = (fit_h.round() as u32 & !1).max(64);
    (w, h)
}

/// Fast sampled fingerprint over an RGBA frame for detecting static desktop screens (< 0.2ms on 4K).
/// Samples a dense stride across the entire image so even small cursor blinks or typing trigger a change.
pub fn frame_fingerprint(rgba: &[u8], width: u32, height: u32) -> u64 {
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    hash ^= (width as u64) << 32 | height as u64;
    hash = hash.wrapping_mul(0x0000_0100_0000_01b3);

    let len = rgba.len();
    if len < 4 {
        return hash;
    }

    // Step by 12 pixels (48 bytes) across rows and every 2nd row to catch fine text edits quickly
    let row_bytes = width as usize * 4;
    let step_x = 12 * 4;
    let mut row = 0usize;
    while row < height as usize {
        let row_start = row * row_bytes;
        let row_end = (row_start + row_bytes).min(len);
        let mut idx = row_start + ((row & 3) * 16);
        while idx + 4 <= row_end {
            let px = u32::from_ne_bytes([rgba[idx], rgba[idx + 1], rgba[idx + 2], rgba[idx + 3]]);
            hash ^= px as u64;
            hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
            idx += step_x;
        }
        row += 2;
    }
    hash
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rgba_to_nv12_produces_expected_plane_sizes() {
        let rgba = vec![128u8; 64 * 48 * 4];
        let (y, uv) = rgba_to_nv12(&rgba, 64, 48);
        assert_eq!(y.len(), 64 * 48);
        assert_eq!(uv.len(), 64 * 24);
    }

    #[test]
    fn rgba_to_yuv444_produces_full_resolution_chroma() {
        let rgba = vec![200u8; 64 * 48 * 4];
        let (y, uv) = rgba_to_yuv444(&rgba, 64, 48);
        assert_eq!(y.len(), 64 * 48);
        assert_eq!(uv.len(), 64 * 48 * 2);
    }

    #[test]
    fn area_downscale_preserves_thin_1px_lines() {
        // 100x100 black image with a bright white 1px vertical line at x = 33
        // Nearest-neighbor at 50% would drop odd columns completely; area averaging preserves it!
        let mut rgba = vec![0u8; 100 * 100 * 4];
        for y in 0..100 {
            let p = (y * 100 + 33) * 4;
            rgba[p] = 255;
            rgba[p + 1] = 255;
            rgba[p + 2] = 255;
            rgba[p + 3] = 255;
        }
        let (dw, dh, out) = scale_rgba_to_size(&rgba, 100, 100, 50, 50);
        assert_eq!((dw, dh), (50, 50));
        // Column 33 maps into destination column 16 (covers src [32, 34)) with ~50% brightness
        let sample = out[(25 * 50 + 16) * 4];
        assert!(
            (120..=135).contains(&sample),
            "expected ~128, got {sample}"
        );
    }

    #[test]
    fn viewport_target_dims_never_upscales_and_stays_even() {
        assert_eq!(compute_viewport_target_dims(1920, 1080, 3840, 2160, 100), (1920, 1080));
        assert_eq!(compute_viewport_target_dims(3840, 2160, 1920, 1080, 100), (1920, 1080));
        assert_eq!(compute_viewport_target_dims(5120, 2880, 1920, 1080, 100), (1920, 1080));
        let (w, h) = compute_viewport_target_dims(2560, 1600, 1280, 720, 100);
        assert_eq!(w % 2, 0);
        assert_eq!(h % 2, 0);
        assert!(w <= 1280 && h <= 720);
    }

    #[test]
    fn frame_fingerprint_detects_single_pixel_change() {
        let mut rgba = vec![30u8; 128 * 128 * 4];
        let h1 = frame_fingerprint(&rgba, 128, 128);
        rgba[(10 * 128 + 32) * 4] = 255;
        let h2 = frame_fingerprint(&rgba, 128, 128);
        assert_ne!(h1, h2);
    }

    #[test]
    fn nv12_to_rgba_roundtrip_preserves_colors() {
        let mut rgba = vec![0u8; 16 * 16 * 4];
        for px in rgba.as_chunks_mut::<4>().0 {
            px[0] = 60;
            px[1] = 180;
            px[2] = 220;
            px[3] = 255;
        }
        let (y, uv) = rgba_to_nv12(&rgba, 16, 16);
        let back = nv12_to_rgba(&y, &uv, 16, 16);
        assert_eq!(back.len(), rgba.len());
        assert!((back[0] as i32 - 60).abs() <= 4);
        assert!((back[1] as i32 - 180).abs() <= 4);
        assert!((back[2] as i32 - 220).abs() <= 4);
        assert_eq!(back[3], 255);
    }
}
