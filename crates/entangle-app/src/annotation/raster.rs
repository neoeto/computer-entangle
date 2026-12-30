//! Pure-Rust anti-aliased 2D SDF rasterizer for auto-fading screen annotations.
//!
//! Shared identically by:
//! - Controller GPU overlay (`VideoCanvasPipeline`, premultiplied RGBA)
//! - macOS native click-through `NSWindow` overlay (premultiplied RGBA)
//! - Windows native click-through `UpdateLayeredWindow` DIB (premultiplied BGRA)

use entangle_proto::{AnnotationShape, AnnotationStroke};

/// Output channel order for premultiplied 32-bit pixels.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PixelOrder {
    /// `[R, G, B, A]` premultiplied (wgpu & macOS CoreGraphics).
    PremulRgba,
    /// `[B, G, R, A]` premultiplied (Windows Win32 `UpdateLayeredWindow` DIB).
    #[allow(dead_code)]
    PremulBgra,
}

/// Rasterize all visible strokes into `buf` (exact size `width * height * 4`).
/// Clears `buf` first and uses tight per-stroke bounding-box clipping for sub-millisecond speed.
pub fn rasterize_strokes(
    strokes: &[(&AnnotationStroke, f32)],
    width: u32,
    height: u32,
    order: PixelOrder,
    buf: &mut Vec<u8>,
) {
    let w = width as usize;
    let h = height as usize;
    let needed = w.saturating_mul(h).saturating_mul(4);
    buf.resize(needed, 0);
    buf.fill(0);
    if w == 0 || h == 0 || strokes.is_empty() {
        return;
    }

    let wf = width as f32;
    let hf = height as f32;
    // Scale logical stroke width gently relative to a 1080p reference height so annotations
    // look proportional on both 720p windows and 2K/4K displays.
    let res_scale = (hf / 900.0).clamp(0.75, 2.25);

    for &(stroke, fade_alpha) in strokes {
        let base_alpha = (f32::from(stroke.color_rgba[3]) / 255.0) * fade_alpha.clamp(0.0, 1.0);
        if base_alpha <= 0.002 {
            continue;
        }
        let color = [
            f32::from(stroke.color_rgba[0]) / 255.0,
            f32::from(stroke.color_rgba[1]) / 255.0,
            f32::from(stroke.color_rgba[2]) / 255.0,
        ];
        let half_w = (stroke.stroke_width * res_scale * 0.5).clamp(1.25, 18.0);
        let halo_pad = (half_w * 0.65).clamp(1.5, 5.0);

        match &stroke.shape {
            AnnotationShape::Ellipse { start, end } => {
                let x0 = start.x * wf;
                let y0 = start.y * hf;
                let x1 = end.x * wf;
                let y1 = end.y * hf;
                draw_ellipse(buf, w, h, order, x0, y0, x1, y1, half_w, halo_pad, color, base_alpha);
            }
            AnnotationShape::Arrow { start, end } => {
                let x0 = start.x * wf;
                let y0 = start.y * hf;
                let x1 = end.x * wf;
                let y1 = end.y * hf;
                draw_arrow(buf, w, h, order, x0, y0, x1, y1, half_w, halo_pad, color, base_alpha);
            }
            AnnotationShape::Freehand { points } => {
                draw_freehand(buf, w, h, order, points, wf, hf, half_w, halo_pad, color, base_alpha);
            }
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn draw_ellipse(
    buf: &mut [u8],
    w: usize,
    h: usize,
    order: PixelOrder,
    x0: f32,
    y0: f32,
    x1: f32,
    y1: f32,
    half_w: f32,
    halo_pad: f32,
    color: [f32; 3],
    alpha: f32,
) {
    let cx = (x0 + x1) * 0.5;
    let cy = (y0 + y1) * 0.5;
    let rx = ((x1 - x0).abs() * 0.5).max(3.0);
    let ry = ((y1 - y0).abs() * 0.5).max(3.0);

    let pad = half_w + halo_pad + 3.0;
    let (min_x, max_x, min_y, max_y) = clamp_bbox(cx - rx - pad, cx + rx + pad, cy - ry - pad, cy + ry + pad, w, h);
    let inv_rx2 = 1.0 / (rx * rx);
    let inv_ry2 = 1.0 / (ry * ry);

    for py in min_y..=max_y {
        let dy = py as f32 + 0.5 - cy;
        for px in min_x..=max_x {
            let dx = px as f32 + 0.5 - cx;
            // Gradient-normalized implicit ellipse SDF: |f| / |grad f|
            // Gives uniform visual stroke width even for strongly stretched ellipses.
            let qx = dx * dx * inv_rx2;
            let qy = dy * dy * inv_ry2;
            let f = (qx + qy).sqrt() - 1.0;
            let gx = dx * inv_rx2;
            let gy = dy * inv_ry2;
            let grad = (gx * gx + gy * gy).sqrt();
            let dist = if grad > 1e-6 {
                let norm_f = (qx + qy).sqrt();
                (f.abs() * norm_f) / grad
            } else {
                rx.min(ry)
            };
            blend_stroked_sdf(buf, (py * w + px) * 4, order, dist, half_w, halo_pad, color, alpha);
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn draw_arrow(
    buf: &mut [u8],
    w: usize,
    h: usize,
    order: PixelOrder,
    x0: f32,
    y0: f32,
    x1: f32,
    y1: f32,
    half_w: f32,
    halo_pad: f32,
    color: [f32; 3],
    alpha: f32,
) {
    let dx = x1 - x0;
    let dy = y1 - y0;
    let len = (dx * dx + dy * dy).sqrt();
    if !len.is_finite() || len < 2.0 {
        // Tiny click: render a crisp red target dot
        let pad = half_w * 2.0 + halo_pad + 3.0;
        let (min_x, max_x, min_y, max_y) = clamp_bbox(x0 - pad, x0 + pad, y0 - pad, y0 + pad, w, h);
        for py in min_y..=max_y {
            for px in min_x..=max_x {
                let d = ((px as f32 + 0.5 - x0).hypot(py as f32 + 0.5 - y0) - half_w * 1.4).max(0.0);
                blend_filled_sdf(buf, (py * w + px) * 4, order, d, halo_pad, color, alpha);
            }
        }
        return;
    }

    let ux = dx / len;
    let uy = dy / len;
    let nx = -uy;
    let ny = ux;

    // Arrowhead proportions scale naturally with stroke width and never panic on short drags
    let max_head_len = (len * 0.65).max(2.0);
    let head_len = (half_w * 7.0).max(16.0).min(max_head_len);
    let head_half_w = (head_len * 0.56).min(len * 0.48).max(half_w * 1.4);

    // Tip = (x1, y1), base center = tip - u * head_len
    let bx = x1 - ux * head_len;
    let by = y1 - uy * head_len;
    let wing_l = (bx + nx * head_half_w, by + ny * head_half_w);
    let wing_r = (bx - nx * head_half_w, by - ny * head_half_w);

    // Shaft ends slightly inside the arrowhead base so there is no gap or sharp poke-through
    let shaft_end_x = x1 - ux * (head_len * 0.72);
    let shaft_end_y = y1 - uy * (head_len * 0.72);

    let min_xf = x0.min(x1).min(wing_l.0).min(wing_r.0);
    let max_xf = x0.max(x1).max(wing_l.0).max(wing_r.0);
    let min_yf = y0.min(y1).min(wing_l.1).min(wing_r.1);
    let max_yf = y0.max(y1).max(wing_l.1).max(wing_r.1);
    let pad = half_w + halo_pad + 3.0;
    let (min_x, max_x, min_y, max_y) = clamp_bbox(min_xf - pad, max_xf + pad, min_yf - pad, max_yf + pad, w, h);

    for py in min_y..=max_y {
        let fy = py as f32 + 0.5;
        for px in min_x..=max_x {
            let fx = px as f32 + 0.5;
            // Signed distance to shaft capsule (negative inside)
            let d_shaft = sd_segment(fx, fy, x0, y0, shaft_end_x, shaft_end_y) - half_w;
            // Signed distance to filled arrowhead triangle (negative inside)
            let d_head = sd_triangle(fx, fy, (x1, y1), wing_l, wing_r);
            // Union of shaft and arrowhead -> single seamless shape with clean continuous halo!
            let d_union = d_shaft.min(d_head);
            blend_filled_sdf(buf, (py * w + px) * 4, order, d_union, halo_pad, color, alpha);
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn draw_freehand(
    buf: &mut [u8],
    w: usize,
    h: usize,
    order: PixelOrder,
    points: &[entangle_proto::NormalizedPoint],
    wf: f32,
    hf: f32,
    half_w: f32,
    halo_pad: f32,
    color: [f32; 3],
    alpha: f32,
) {
    if points.is_empty() {
        return;
    }

    let mut min_xf = f32::INFINITY;
    let mut max_xf = f32::NEG_INFINITY;
    let mut min_yf = f32::INFINITY;
    let mut max_yf = f32::NEG_INFINITY;
    let mut pts: Vec<(f32, f32)> = Vec::with_capacity(points.len());
    for p in points {
        let px = p.x * wf;
        let py = p.y * hf;
        min_xf = min_xf.min(px);
        max_xf = max_xf.max(px);
        min_yf = min_yf.min(py);
        max_yf = max_yf.max(py);
        pts.push((px, py));
    }

    let pad = half_w + halo_pad + 3.0;
    let (min_x, max_x, min_y, max_y) = clamp_bbox(min_xf - pad, max_xf + pad, min_yf - pad, max_yf + pad, w, h);

    for py in min_y..=max_y {
        let fy = py as f32 + 0.5;
        for px in min_x..=max_x {
            let fx = px as f32 + 0.5;
            let mut min_d = f32::INFINITY;
            if pts.len() == 1 {
                min_d = (fx - pts[0].0).hypot(fy - pts[0].1);
            } else {
                for seg in pts.windows(2) {
                    // Quick per-segment AABB reject keeps multi-segment freehand fast
                    let sx_min = seg[0].0.min(seg[1].0) - pad;
                    let sx_max = seg[0].0.max(seg[1].0) + pad;
                    if fx < sx_min || fx > sx_max {
                        continue;
                    }
                    let sy_min = seg[0].1.min(seg[1].1) - pad;
                    let sy_max = seg[0].1.max(seg[1].1) + pad;
                    if fy < sy_min || fy > sy_max {
                        continue;
                    }
                    let d = sd_segment(fx, fy, seg[0].0, seg[0].1, seg[1].0, seg[1].1);
                    if d < min_d {
                        min_d = d;
                    }
                }
            }
            if min_d <= pad {
                blend_stroked_sdf(buf, (py * w + px) * 4, order, min_d, half_w, halo_pad, color, alpha);
            }
        }
    }
}

/// Unsigned distance to a line segment `AB`.
#[inline]
fn sd_segment(px: f32, py: f32, ax: f32, ay: f32, bx: f32, by: f32) -> f32 {
    let pax = px - ax;
    let pay = py - ay;
    let bax = bx - ax;
    let bay = by - ay;
    let denom = bax * bax + bay * bay;
    let h = if denom > 1e-6 {
        ((pax * bax + pay * bay) / denom).clamp(0.0, 1.0)
    } else {
        0.0
    };
    (pax - bax * h).hypot(pay - bay * h)
}

/// Exact signed distance to a 2D triangle (negative inside, positive outside).
#[inline]
fn sd_triangle(px: f32, py: f32, p0: (f32, f32), p1: (f32, f32), p2: (f32, f32)) -> f32 {
    let e0 = (p1.0 - p0.0, p1.1 - p0.1);
    let e1 = (p2.0 - p1.0, p2.1 - p1.1);
    let e2 = (p0.0 - p2.0, p0.1 - p2.1);

    let v0 = (px - p0.0, py - p0.1);
    let v1 = (px - p1.0, py - p1.1);
    let v2 = (px - p2.0, py - p2.1);

    let pq0 = sub_scaled(v0, e0, (dot(v0, e0) / dot(e0, e0).max(1e-6)).clamp(0.0, 1.0));
    let pq1 = sub_scaled(v1, e1, (dot(v1, e1) / dot(e1, e1).max(1e-6)).clamp(0.0, 1.0));
    let pq2 = sub_scaled(v2, e2, (dot(v2, e2) / dot(e2, e2).max(1e-6)).clamp(0.0, 1.0));

    let s = (e0.0 * e2.1 - e0.1 * e2.0).signum();
    let d0 = (dot(pq0, pq0), s * (v0.0 * e0.1 - v0.1 * e0.0));
    let d1 = (dot(pq1, pq1), s * (v1.0 * e1.1 - v1.1 * e1.0));
    let d2 = (dot(pq2, pq2), s * (v2.0 * e2.1 - v2.1 * e2.0));

    let min_dist2 = d0.0.min(d1.0).min(d2.0);
    let min_edge = d0.1.min(d1.1).min(d2.1);
    -min_dist2.sqrt() * min_edge.signum()
}

#[inline]
fn dot(a: (f32, f32), b: (f32, f32)) -> f32 {
    a.0 * b.0 + a.1 * b.1
}

#[inline]
fn sub_scaled(v: (f32, f32), e: (f32, f32), t: f32) -> (f32, f32) {
    (v.0 - e.0 * t, v.1 - e.1 * t)
}

#[inline]
fn clamp_bbox(
    min_xf: f32,
    max_xf: f32,
    min_yf: f32,
    max_yf: f32,
    w: usize,
    h: usize,
) -> (usize, usize, usize, usize) {
    let min_x = (min_xf.floor().max(0.0) as usize).min(w - 1);
    let max_x = (max_xf.ceil().max(0.0) as usize).min(w - 1);
    let min_y = (min_yf.floor().max(0.0) as usize).min(h - 1);
    let max_y = (max_yf.ceil().max(0.0) as usize).min(h - 1);
    (min_x, max_x, min_y, max_y)
}

#[inline]
fn smoothstep_cov(signed_d: f32) -> f32 {
    // 1.2px anti-aliased edge coverage
    (0.5 - signed_d / 1.2).clamp(0.0, 1.0)
}

/// Blend an unsigned-distance stroke (half-width `half_w`) with a subtle dark contrast halo.
#[inline]
#[allow(clippy::too_many_arguments)]
fn blend_stroked_sdf(
    buf: &mut [u8],
    offset: usize,
    order: PixelOrder,
    unsigned_d: f32,
    half_w: f32,
    halo_pad: f32,
    color: [f32; 3],
    alpha: f32,
) {
    blend_filled_sdf(buf, offset, order, unsigned_d - half_w, halo_pad, color, alpha);
}

/// Blend a signed-distance shape (`signed_d <= 0` inside) with an outer dark halo for high legibility.
#[inline]
fn blend_filled_sdf(
    buf: &mut [u8],
    offset: usize,
    order: PixelOrder,
    signed_d: f32,
    halo_pad: f32,
    color: [f32; 3],
    alpha: f32,
) {
    let halo_cov = smoothstep_cov(signed_d - halo_pad);
    if halo_cov <= 0.001 {
        return;
    }
    let fill_cov = smoothstep_cov(signed_d);

    // Dark slate halo (#090D16) underneath the bright stroke
    let halo_a = halo_cov * 0.45 * alpha;
    let fill_a = fill_cov * alpha;

    // Composite fill over halo (both premultiplied)
    let out_a = fill_a + halo_a * (1.0 - fill_a);
    if out_a <= 0.001 {
        return;
    }
    let halo_rgb = [0.035, 0.051, 0.086];
    let src_r = color[0] * fill_a + halo_rgb[0] * halo_a * (1.0 - fill_a);
    let src_g = color[1] * fill_a + halo_rgb[1] * halo_a * (1.0 - fill_a);
    let src_b = color[2] * fill_a + halo_rgb[2] * halo_a * (1.0 - fill_a);

    // Porter-Duff Source-Over onto existing premultiplied destination pixel
    let (r_idx, g_idx, b_idx) = match order {
        PixelOrder::PremulRgba => (offset, offset + 1, offset + 2),
        PixelOrder::PremulBgra => (offset + 2, offset + 1, offset),
    };
    let a_idx = offset + 3;

    let dst_r = f32::from(buf[r_idx]) / 255.0;
    let dst_g = f32::from(buf[g_idx]) / 255.0;
    let dst_b = f32::from(buf[b_idx]) / 255.0;
    let dst_a = f32::from(buf[a_idx]) / 255.0;

    let inv_a = 1.0 - out_a;
    let res_r = (src_r + dst_r * inv_a).clamp(0.0, 1.0);
    let res_g = (src_g + dst_g * inv_a).clamp(0.0, 1.0);
    let res_b = (src_b + dst_b * inv_a).clamp(0.0, 1.0);
    let res_a = (out_a + dst_a * inv_a).clamp(0.0, 1.0);

    buf[r_idx] = (res_r * 255.0 + 0.5) as u8;
    buf[g_idx] = (res_g * 255.0 + 0.5) as u8;
    buf[b_idx] = (res_b * 255.0 + 0.5) as u8;
    buf[a_idx] = (res_a * 255.0 + 0.5) as u8;
}

#[cfg(test)]
mod tests {
    use super::*;
    use entangle_proto::{
        DEFAULT_ANNOTATION_COLOR_RGBA, DEFAULT_ANNOTATION_FADE_MS, DEFAULT_ANNOTATION_HOLD_MS,
        NormalizedPoint,
    };

    #[test]
    fn rasterizes_ellipse_arrow_and_freehand_with_fading_alpha() {
        let ellipse = AnnotationStroke {
            id: 1,
            display_id: 1,
            shape: AnnotationShape::Ellipse {
                start: NormalizedPoint::new(0.25, 0.25),
                end: NormalizedPoint::new(0.75, 0.75),
            },
            color_rgba: DEFAULT_ANNOTATION_COLOR_RGBA,
            stroke_width: 5.0,
            in_progress: false,
            hold_ms: DEFAULT_ANNOTATION_HOLD_MS,
            fade_ms: DEFAULT_ANNOTATION_FADE_MS,
        };
        let arrow = AnnotationStroke {
            id: 2,
            display_id: 1,
            shape: AnnotationShape::Arrow {
                start: NormalizedPoint::new(0.1, 0.1),
                end: NormalizedPoint::new(0.9, 0.9),
            },
            color_rgba: [56, 189, 248, 255],
            stroke_width: 5.0,
            in_progress: false,
            hold_ms: DEFAULT_ANNOTATION_HOLD_MS,
            fade_ms: DEFAULT_ANNOTATION_FADE_MS,
        };
        let freehand = AnnotationStroke {
            id: 3,
            display_id: 1,
            shape: AnnotationShape::Freehand {
                points: vec![
                    NormalizedPoint::new(0.1, 0.8),
                    NormalizedPoint::new(0.3, 0.7),
                    NormalizedPoint::new(0.5, 0.85),
                ],
            },
            color_rgba: [34, 197, 94, 255],
            stroke_width: 4.0,
            in_progress: false,
            hold_ms: DEFAULT_ANNOTATION_HOLD_MS,
            fade_ms: DEFAULT_ANNOTATION_FADE_MS,
        };

        let mut buf_full = Vec::new();
        rasterize_strokes(
            &[(&ellipse, 1.0), (&arrow, 1.0), (&freehand, 1.0)],
            320,
            180,
            PixelOrder::PremulRgba,
            &mut buf_full,
        );
        let alpha_sum_full: u64 = buf_full
            .as_chunks::<4>()
            .0
            .iter()
            .map(|p| u64::from(p[3]))
            .sum();
        assert!(alpha_sum_full > 10_000, "expected visible strokes");

        // Verify premultiplied invariant: r,g,b <= a for every pixel
        for px in buf_full.as_chunks::<4>().0 {
            assert!(px[0] <= px[3] && px[1] <= px[3] && px[2] <= px[3]);
        }

        let mut buf_faded = Vec::new();
        rasterize_strokes(
            &[(&ellipse, 0.3), (&arrow, 0.3), (&freehand, 0.3)],
            320,
            180,
            PixelOrder::PremulBgra,
            &mut buf_faded,
        );
        let alpha_sum_faded: u64 = buf_faded
            .as_chunks::<4>()
            .0
            .iter()
            .map(|p| u64::from(p[3]))
            .sum();
        assert!(alpha_sum_faded > 0 && alpha_sum_faded < alpha_sum_full);
    }

    #[test]
    fn rasterizes_short_and_zero_length_arrows_without_panicking() {
        let mut buf = Vec::new();
        for dx_px in [0.0f32, 1.0, 3.0, 8.0, 13.457, 24.0, 80.0] {
            let arrow = AnnotationStroke {
                id: 10,
                display_id: 1,
                shape: AnnotationShape::Arrow {
                    start: NormalizedPoint::new(0.5, 0.5),
                    end: NormalizedPoint::new(0.5 + dx_px / 1000.0, 0.5),
                },
                color_rgba: DEFAULT_ANNOTATION_COLOR_RGBA,
                stroke_width: 4.5,
                in_progress: true,
                hold_ms: 0,
                fade_ms: 0,
            };
            rasterize_strokes(&[(&arrow, 1.0)], 1000, 600, PixelOrder::PremulRgba, &mut buf);
            let alpha_sum: u64 = buf.as_chunks::<4>().0.iter().map(|p| u64::from(p[3])).sum();
            assert!(alpha_sum > 0, "expected visible pixels for dx_px={dx_px}");
        }
    }
}
