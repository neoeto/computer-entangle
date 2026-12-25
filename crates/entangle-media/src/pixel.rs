//! Fast pixel format representations and conversions (RGBA/BGRA <-> NV12 <-> I420).

/// Decoded or captured video frame payload ready for encoding or GPU upload.
#[derive(Debug, Clone)]
pub enum FramePixels {
    /// Interleaved 8-bit RGBA (`width * height * 4` bytes).
    Rgba(Vec<u8>),
    /// Semi-planar YUV 4:2:0 (NV12): Y plane (`w * h`) + interleaved UV plane (`w * (h / 2)`).
    Nv12 { y: Vec<u8>, uv: Vec<u8> },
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

/// Convert RGBA8 (`w * h * 4`) to planar I420 (`y`, `u`, `v`) using BT.709 coefficients.
/// Dimensions are rounded down to even numbers for 4:2:0 chroma subsampling.
pub fn rgba_to_i420(rgba: &[u8], width: usize, height: usize) -> (Vec<u8>, Vec<u8>, Vec<u8>) {
    let w = width & !1;
    let h = height & !1;
    let mut y_plane = vec![0u8; w * h];
    let mut u_plane = vec![0u8; (w / 2) * (h / 2)];
    let mut v_plane = vec![0u8; (w / 2) * (h / 2)];

    for row in 0..h {
        let src_row = &rgba[row * width * 4..(row * width + w) * 4];
        let y_row = &mut y_plane[row * w..(row + 1) * w];
        for (col, y_cell) in y_row.iter_mut().enumerate().take(w) {
            let p = col * 4;
            let r = src_row[p] as i32;
            let g = src_row[p + 1] as i32;
            let b = src_row[p + 2] as i32;
            // BT.709 limited-range Y: [16..235]
            let y = ((47 * r + 157 * g + 16 * b + 128) >> 8) + 16;
            *y_cell = y.clamp(0, 255) as u8;
        }
    }

    for row in (0..h).step_by(2) {
        let r0 = &rgba[row * width * 4..(row * width + w) * 4];
        let r1 = &rgba[(row + 1) * width * 4..((row + 1) * width + w) * 4];
        let uv_row = row / 2;
        let u_out = &mut u_plane[uv_row * (w / 2)..(uv_row + 1) * (w / 2)];
        let v_out = &mut v_plane[uv_row * (w / 2)..(uv_row + 1) * (w / 2)];

        for col in (0..w).step_by(2) {
            let p0 = col * 4;
            let p1 = (col + 1) * 4;
            let r = (r0[p0] as i32 + r0[p1] as i32 + r1[p0] as i32 + r1[p1] as i32 + 2) >> 2;
            let g = (r0[p0 + 1] as i32 + r0[p1 + 1] as i32 + r1[p0 + 1] as i32 + r1[p1 + 1] as i32 + 2) >> 2;
            let b = (r0[p0 + 2] as i32 + r0[p1 + 2] as i32 + r1[p0 + 2] as i32 + r1[p1 + 2] as i32 + 2) >> 2;

            let u = ((-26 * r - 86 * g + 112 * b + 128) >> 8) + 128;
            let v = ((112 * r - 102 * g - 10 * b + 128) >> 8) + 128;
            u_out[col / 2] = u.clamp(0, 255) as u8;
            v_out[col / 2] = v.clamp(0, 255) as u8;
        }
    }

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
    for row in 0..h {
        let src = &y_src[row * y_stride..row * y_stride + w];
        y[row * w..(row + 1) * w].copy_from_slice(src);
    }

    let uv_w = w / 2;
    let uv_h = h / 2;
    let mut uv = vec![0u8; w * uv_h];
    for row in 0..uv_h {
        let u_row = &u_src[row * u_stride..row * u_stride + uv_w];
        let v_row = &v_src[row * v_stride..row * v_stride + uv_w];
        let dst = &mut uv[row * w..(row + 1) * w];
        for col in 0..uv_w {
            dst[col * 2] = u_row[col];
            dst[col * 2 + 1] = v_row[col];
        }
    }
    (y, uv)
}

/// Convert RGBA8 directly into tightly packed NV12 `(y, uv)`.
pub fn rgba_to_nv12(rgba: &[u8], width: usize, height: usize) -> (Vec<u8>, Vec<u8>) {
    let w = width & !1;
    let h = height & !1;
    let (y, u, v) = rgba_to_i420(rgba, width, height);
    let mut uv = vec![0u8; w * (h / 2)];
    for i in 0..u.len() {
        uv[i * 2] = u[i];
        uv[i * 2 + 1] = v[i];
    }
    (y, uv)
}

/// Downscale an RGBA8 frame using fast box/nearest sampling when `scale_percent < 100`.
pub fn scale_rgba(rgba: &[u8], width: u32, height: u32, scale_percent: u8) -> (u32, u32, Vec<u8>) {
    let pct = scale_percent.clamp(25, 100);
    if pct == 100 {
        return (width & !1, height & !1, rgba.to_vec());
    }
    let dst_w = (((width as u64 * pct as u64) / 100) as u32 & !1).max(64);
    let dst_h = (((height as u64 * pct as u64) / 100) as u32 & !1).max(64);
    let mut out = vec![0u8; (dst_w * dst_h * 4) as usize];
    for dy in 0..dst_h {
        let sy = (dy as u64 * height as u64 / dst_h as u64) as usize;
        for dx in 0..dst_w {
            let sx = (dx as u64 * width as u64 / dst_w as u64) as usize;
            let s_idx = (sy * width as usize + sx) * 4;
            let d_idx = (dy as usize * dst_w as usize + dx as usize) * 4;
            out[d_idx..d_idx + 4].copy_from_slice(&rgba[s_idx..s_idx + 4]);
        }
    }
    (dst_w, dst_h, out)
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
}
