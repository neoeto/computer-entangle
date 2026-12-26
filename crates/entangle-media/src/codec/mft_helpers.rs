//! Cross-platform bitstream & NV12 layout helpers shared with Windows Media Foundation MFT.

use entangle_proto::VideoCodecKind;

/// Pack two `u32` values (e.g. width/height or fps num/den) into a Media Foundation `UINT64` attribute.
#[inline]
pub const fn pack_u32_pair(hi: u32, lo: u32) -> u64 {
    ((hi as u64) << 32) | (lo as u64)
}

/// Unpack a Media Foundation `UINT64` attribute back into `(hi, lo)`.
#[inline]
pub const fn unpack_u32_pair(val: u64) -> (u32, u32) {
    ((val >> 32) as u32, val as u32)
}

/// Scan an Annex-B H.264 / H.265 bitstream for an IDR / keyframe NAL unit.
/// Used as a driver-independent fallback when an encoder MFT omits `MFSampleExtension_CleanPoint`.
pub fn annex_b_contains_keyframe(codec: VideoCodecKind, data: &[u8]) -> bool {
    let mut i = 0usize;
    let len = data.len();
    while i + 3 < len {
        let sc_len = if data[i] == 0 && data[i + 1] == 0 {
            if data[i + 2] == 1 {
                3
            } else if i + 4 < len && data[i + 2] == 0 && data[i + 3] == 1 {
                4
            } else {
                0
            }
        } else {
            0
        };

        if sc_len > 0 {
            let nal_idx = i + sc_len;
            if nal_idx < len {
                let header = data[nal_idx];
                match codec {
                    VideoCodecKind::H264 => {
                        let nal_type = header & 0x1F;
                        // 5 = IDR slice
                        if nal_type == 5 {
                            return true;
                        }
                    }
                    VideoCodecKind::H265 => {
                        let nal_type = (header >> 1) & 0x3F;
                        // 19 = IDR_W_RADL, 20 = IDR_N_LP, 21 = CRA_NUT
                        if (19..=21).contains(&nal_type) {
                            return true;
                        }
                    }
                    _ => {}
                }
            }
            i += sc_len;
        } else {
            i += 1;
        }
    }
    false
}

/// Copy tightly packed NV12 `(y, uv)` planes out of a potentially row-padded or height-aligned
/// Media Foundation NV12 output buffer.
pub fn extract_nv12_planes(
    buf: &[u8],
    width: usize,
    height: usize,
    stride: usize,
    plane_height: usize,
) -> Option<(Vec<u8>, Vec<u8>)> {
    let w = width & !1;
    let h = height & !1;
    if w == 0 || h == 0 {
        return None;
    }
    let row_stride = stride.max(w);
    let uv_h = h / 2;

    // Some hardware decoders align the Y plane height to 16 (e.g. 1080 -> 1088) before UV starts.
    let y_rows = plane_height.max(h);
    let aligned_uv_offset = row_stride.checked_mul(y_rows)?;
    let uv_bytes_needed = row_stride.checked_mul(uv_h)?;

    let uv_offset = if aligned_uv_offset
        .checked_add(uv_bytes_needed)
        .is_some_and(|end| end <= buf.len())
    {
        aligned_uv_offset
    } else {
        // Fallback: tightly stacked height without extra vertical padding
        let tight_offset = row_stride.checked_mul(h)?;
        if tight_offset.checked_add(uv_bytes_needed)? > buf.len() {
            return None;
        }
        tight_offset
    };

    let mut y = vec![0u8; w * h];
    if row_stride == w {
        y.copy_from_slice(&buf[..w * h]);
    } else {
        for row in 0..h {
            let src = &buf[row * row_stride..row * row_stride + w];
            y[row * w..(row + 1) * w].copy_from_slice(src);
        }
    }

    let mut uv = vec![0u8; w * uv_h];
    if row_stride == w {
        uv.copy_from_slice(&buf[uv_offset..uv_offset + w * uv_h]);
    } else {
        for row in 0..uv_h {
            let src = &buf[uv_offset + row * row_stride..uv_offset + row * row_stride + w];
            uv[row * w..(row + 1) * w].copy_from_slice(src);
        }
    }

    Some((y, uv))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pack_and_unpack_u32_pair_roundtrips() {
        let packed = pack_u32_pair(1920, 1080);
        assert_eq!(unpack_u32_pair(packed), (1920, 1080));
    }

    #[test]
    fn detects_h264_and_h265_annex_b_keyframes() {
        // H.264 SPS (7) + PPS (8) + IDR (5)
        let h264_idr = [0, 0, 0, 1, 0x67, 0x42, 0, 0, 0, 1, 0x68, 0xCE, 0, 0, 1, 0x65, 0x88];
        let h264_p = [0, 0, 0, 1, 0x41, 0x9A, 0x01];
        assert!(annex_b_contains_keyframe(VideoCodecKind::H264, &h264_idr));
        assert!(!annex_b_contains_keyframe(VideoCodecKind::H264, &h264_p));

        // HEVC IDR_W_RADL (type 19 -> (19 << 1) = 0x26) and TRAIL_R (type 1 -> 0x02)
        let hevc_idr = [0, 0, 0, 1, 0x26, 0x01, 0xAF];
        let hevc_p = [0, 0, 0, 1, 0x02, 0x01, 0xAF];
        assert!(annex_b_contains_keyframe(VideoCodecKind::H265, &hevc_idr));
        assert!(!annex_b_contains_keyframe(VideoCodecKind::H265, &hevc_p));
    }

    #[test]
    fn extracts_padded_nv12_planes_with_aligned_height() {
        let w = 4usize;
        let h = 4usize;
        let stride = 8usize;
        let plane_h = 6usize; // 2 extra padding rows before UV
        let mut buf = vec![0u8; stride * plane_h + stride * (h / 2)];
        for r in 0..h {
            for c in 0..w {
                buf[r * stride + c] = (10 + r * w + c) as u8;
            }
        }
        let uv_off = stride * plane_h;
        for r in 0..(h / 2) {
            for c in 0..w {
                buf[uv_off + r * stride + c] = (100 + r * w + c) as u8;
            }
        }

        let (y, uv) = extract_nv12_planes(&buf, w, h, stride, plane_h).expect("valid nv12");
        assert_eq!(y.len(), w * h);
        assert_eq!(uv.len(), w * (h / 2));
        assert_eq!(y[0], 10);
        assert_eq!(y[15], 25);
        assert_eq!(uv[0], 100);
        assert_eq!(uv[7], 107);
    }
}
