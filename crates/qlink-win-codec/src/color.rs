//! BGRA <-> NV12 conversion for legacy BT.601 and v2 BT.709 streams.
//!
//! Operates directly on packed 32-bit BGRA (DXGI / Win32 DIB layout) and NV12 (Y plane + interleaved UV plane).

#[cfg(target_arch = "x86_64")]
#[path = "color/avx2.rs"]
mod avx2;
#[path = "color/packed.rs"]
mod packed;
#[path = "color/scale.rs"]
mod scale;
#[cfg(test)]
#[path = "color/reference_tests.rs"]
mod reference_tests;

/// Ensures even dimensions (H.264 4:2:0 requires width & height divisible by 2).
pub fn align_even(w: u32, h: u32) -> (u32, u32) {
    ((w & !1).max(2), (h & !1).max(2))
}

/// Converts BGRA (`src_stride` bytes per row) into tightly-packed NV12 (`dst_w * dst_h * 3 / 2` bytes).
/// Supports optional scaling when `(src_w, src_h) != (dst_w, dst_h)`.
pub fn bgra_to_nv12(
    src: &[u8],
    src_w: u32,
    src_h: u32,
    src_stride: usize,
    dst_w: u32,
    dst_h: u32,
    nv12_out: &mut Vec<u8>,
) {
    packed::encode::<false>(
        src, (src_w, src_h), src_stride, align_even(dst_w, dst_h), nv12_out,
    );
}

/// Converts NV12 (`y_stride` bytes per row, UV plane starting at `uv_offset`) into tightly-packed 32-bit BGRA.
pub fn nv12_to_bgra(
    nv12: &[u8],
    width: u32,
    height: u32,
    y_stride: usize,
    uv_offset: usize,
    bgra_out: &mut Vec<u8>,
) {
    packed::decode::<false, false>(nv12, width, height, y_stride, uv_offset, bgra_out);
}

#[inline(always)]
fn rgb_to_y(r: i32, g: i32, b: i32) -> u8 {
    (((66 * r + 129 * g + 25 * b + 128) >> 8) + 16).clamp(16, 235) as u8
}

#[inline(always)]
fn rgb_to_u(r: i32, g: i32, b: i32) -> u8 {
    (((-38 * r - 74 * g + 112 * b + 128) >> 8) + 128).clamp(16, 240) as u8
}

#[inline(always)]
fn rgb_to_v(r: i32, g: i32, b: i32) -> u8 {
    (((112 * r - 94 * g - 18 * b + 128) >> 8) + 128).clamp(16, 240) as u8
}

// Phase 3A (R11): Exact ITU-R BT.709 Studio Range (16..235 Y, 16..240 UV) integer helpers.
// Kr = 0.2126, Kg = 0.7152, Kb = 0.0722
#[inline(always)]
pub fn rgb_to_y_bt709(r: i32, g: i32, b: i32) -> u8 {
    (((47 * r + 157 * g + 16 * b + 128) >> 8) + 16).clamp(16, 235) as u8
}

#[inline(always)]
pub fn rgb_to_u_bt709(r: i32, g: i32, b: i32) -> u8 {
    (((-26 * r - 86 * g + 112 * b + 128) >> 8) + 128).clamp(16, 240) as u8
}

#[inline(always)]
pub fn rgb_to_v_bt709(r: i32, g: i32, b: i32) -> u8 {
    (((112 * r - 102 * g - 10 * b + 128) >> 8) + 128).clamp(16, 240) as u8
}

/// Converts BGRA to tightly-packed BT.709 Studio Range NV12 (R11 universal baseline).
pub fn bgra_to_nv12_bt709(
    src: &[u8],
    src_w: u32,
    src_h: u32,
    src_stride: usize,
    dst_w: u32,
    dst_h: u32,
    nv12_out: &mut Vec<u8>,
) {
    packed::encode::<true>(
        src, (src_w, src_h), src_stride, align_even(dst_w, dst_h), nv12_out,
    );
}

/// Converts BT.709 Studio Range NV12 to tightly-packed 32-bit BGRA.
pub fn nv12_to_bgra_bt709(
    nv12: &[u8],
    width: u32,
    height: u32,
    y_stride: usize,
    uv_offset: usize,
    bgra_out: &mut Vec<u8>,
) {
    packed::decode::<true, false>(nv12, width, height, y_stride, uv_offset, bgra_out);
}

/// Decodes v2 full-range NV12 into opaque BGRA.
pub fn nv12_to_bgra_bt709_full(
    nv12: &[u8],
    width: u32,
    height: u32,
    y_stride: usize,
    uv_offset: usize,
    bgra_out: &mut Vec<u8>,
) {
    packed::decode::<true, true>(nv12, width, height, y_stride, uv_offset, bgra_out);
}

/// Converts packed DXGI AYUV ([V, U, Y, A]) to display BGRA.
pub(crate) fn ayuv_to_bgra<const HD: bool, const FULL: bool>(
    src: &[u8],
    width: usize,
    height: usize,
    pitch: usize,
    out: &mut Vec<u8>,
) {
    let bytes = width * 4;
    out.resize(bytes * height, 255);
    for (row, dst) in out.chunks_exact_mut(bytes).enumerate() {
        let line = &src[row * pitch..][..bytes];
        for (from, to) in line.chunks_exact(4).zip(dst.chunks_exact_mut(4)) {
            to.copy_from_slice(&packed::pixel::<HD, FULL>(from[2], from[1], from[0]));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // No encoder, decoder device, GPU, or production forward conversion is
    // involved. One reference image has nontrivial pitch, a gap before UV,
    // different chroma on each 2x2 tile, and a distinct luma pattern per row.
    fn assert_padded_nv12_decode(
        decode: fn(&[u8], u32, u32, usize, usize, &mut Vec<u8>),
        expected_bgr: [[u8; 3]; 8],
    ) {
        const W: usize = 4;
        const H: usize = 4;
        const PITCH: usize = 7;
        const UV: usize = PITCH * H + 3;
        let mut input = [0xadu8; UV + PITCH + W]; // no trailing row padding
        let y_codes = [81, 120, 41, 72, 16, 235, 96, 150];
        let ids = [0, 1, 2, 3, 1, 0, 3, 2, 4, 5, 6, 7, 5, 4, 7, 6];
        for (i, &id) in ids.iter().enumerate() {
            input[(i / W) * PITCH + i % W] = y_codes[id];
        }
        input[UV..UV + W].copy_from_slice(&[90, 240, 240, 110]);
        input[UV + PITCH..UV + PITCH + W].copy_from_slice(&[128, 128, 90, 80]);

        // Reuse an oversized buffer; every alpha byte must become opaque,
        // and no old suffix or sentinel bytes may survive.
        let mut actual = vec![0xa5u8; W * H * 4 + 19];
        decode(&input, W as u32, H as u32, PITCH, UV, &mut actual);
        assert_eq!(actual.len(), W * H * 4);
        for (i, (&id, pixel)) in ids.iter().zip(actual.chunks_exact(4)).enumerate() {
            for channel in 0..3 {
                let want = expected_bgr[id][channel];
                assert!(pixel[channel].abs_diff(want) <= 1,
                    "pixel {i} channel {channel}: got {}, want {want}", pixel[channel]);
            }
            assert_eq!(pixel[3], 255, "pixel {i} alpha");
        }
    }

    // Independent known answers: Y excursion 219, Cb/Cr excursion 224,
    // expand to 8-bit BGR, round and clamp. Allow one code for integer CSC.
    #[test]
    fn offline_bt601_padded_nv12_decodes_known_bgra() {
        assert_padded_nv12_decode(nv12_to_bgra, [
            [0, 0, 254], [44, 45, 255], [255, 0, 0], [255, 36, 36],
            [0, 0, 0], [255, 255, 255], [16, 147, 17], [79, 210, 79],
        ]);
    }

    #[test]
    fn offline_bt709_padded_nv12_decodes_known_bgra() {
        assert_padded_nv12_decode(nv12_to_bgra_bt709, [
            [0, 24, 255], [41, 70, 255], [255, 15, 0], [255, 51, 33],
            [0, 0, 0], [255, 255, 255], [13, 127, 7], [76, 190, 70],
        ]);
    }

    #[test]
    fn bgra_nv12_roundtrip_preserves_primary_colors() {
        let (w, h) = (16u32, 16u32);
        let mut bgra = vec![0u8; (w * h * 4) as usize];
        // Pure green frame (B=0, G=220, R=0, A=255)
        for px in bgra.chunks_exact_mut(4) {
            px[0] = 0;
            px[1] = 220;
            px[2] = 0;
            px[3] = 255;
        }
        let mut nv12 = Vec::new();
        bgra_to_nv12(&bgra, w, h, (w * 4) as usize, w, h, &mut nv12);
        let mut out = Vec::new();
        nv12_to_bgra(&nv12, w, h, w as usize, (w * h) as usize, &mut out);
        assert!(out[0] < 10); // B
        assert!((out[1] as i32 - 220).abs() <= 6); // G
        assert!(out[2] < 10); // R
    }

    #[test]
    fn red_team_bilinear_downscale_preserves_smooth_gradients_and_bounds() {
        // Small 64x36 -> 48x26 gradient and 4x4 -> 2x2 bounds case; not a speed test.
        let (sw, sh) = (64u32, 36u32);
        let (dw, dh) = (48u32, 26u32);
        let mut bgra = vec![0u8; (sw * sh * 4) as usize];
        for y in 0..sh {
            for x in 0..sw {
                let idx = ((y * sw + x) * 4) as usize;
                let v = ((x * 255) / (sw - 1)) as u8;
                bgra[idx] = v;
                bgra[idx + 1] = v;
                bgra[idx + 2] = v;
                bgra[idx + 3] = 255;
            }
        }
        let mut nv12 = Vec::new();
        bgra_to_nv12(&bgra, sw, sh, (sw * 4) as usize, dw, dh, &mut nv12);
        assert_eq!(nv12.len(), (dw * dh * 3 / 2) as usize);
        // Verify monotonic horizontal luminance gradient on row 0 (no nearest-neighbor jumps/inversions)
        let row0 = &nv12[..dw as usize];
        for c in 1..dw as usize {
            assert!(row0[c] >= row0[c - 1], "bilinear ramp must stay monotonic at col {c}");
        }
        // Tiny edge case
        let tiny = vec![128u8; 4 * 4 * 4];
        bgra_to_nv12(&tiny, 4, 4, 16, 2, 2, &mut nv12);
        assert_eq!(nv12.len(), 6);
    }

    // One real-sized synthetic image, not a throughput, device, or display benchmark.
    // Each target gray pixel is replicated into a 2x2 source block: endpoint-aligned
    // samples x*(2*W-1)/(W-1) lie in [2*x, 2*x+1], where both neighbors agree.
    #[test]
    fn offline_bt601_uhd_to_fhd_matches_gray_reference_and_padded_rows() {
        const W: usize = 1920;
        const H: usize = 1080;
        const SRC_W: usize = 2 * W;
        const SRC_H: usize = 2 * H;
        const ROW_BYTES: usize = SRC_W * 4;
        const PITCH: usize = ROW_BYTES + 32;

        let gray_at = |x: usize, y: usize| ((x * 17 ^ y * 31) & 255) as u8;
        // Row padding retains its sentinel. The final row has no trailing padding.
        let mut src = vec![0xadu8; (SRC_H - 1) * PITCH + ROW_BYTES];
        for (sy, row) in src.chunks_mut(PITCH).enumerate() {
            for (sx, pixel) in row[..ROW_BYTES].chunks_exact_mut(4).enumerate() {
                let g = gray_at(sx / 2, sy / 2);
                pixel.copy_from_slice(&[g, g, g, 255]);
            }
        }

        let mut nv12 = Vec::new();
        bgra_to_nv12(&src, SRC_W as u32, SRC_H as u32, PITCH, W as u32, H as u32, &mut nv12);
        assert_eq!(nv12.len(), W * H * 3 / 2);
        let (y_plane, uv) = nv12.split_at(W * H);
        for (y, row) in y_plane.chunks_exact(W).enumerate() {
            for (x, &code) in row.iter().enumerate() {
                // Equal R/G/B: ideal studio-range luma is 16 + round(219 * gray / 255).
                let gray = usize::from(gray_at(x, y));
                let want = (16 + (219 * gray + 127) / 255) as u8;
                assert!(code.abs_diff(want) <= 1, "luma ({x},{y}): got {code}, want {want}");
            }
        }
        // All chroma is neutral independently of the converter's integer coefficients.
        assert!(uv.iter().all(|&code| code == 128), "non-neutral chroma in gray frame");
    }

    #[test]
    fn phase3a_bt709_studio_roundtrip_error_under_4_of_255() {
        let (w, h) = (16u32, 16u32);
        let mut nv12 = Vec::new();
        let mut out = Vec::new();
        for [b, g, r, a] in [
            [0u8, 0, 255, 255],
            [0, 255, 0, 255],
            [255, 0, 0, 255],
            [0, 0, 0, 255],
            [255, 255, 255, 255],
            [64, 180, 230, 255],
            [128, 128, 128, 255],
        ] {
            let bgra = [b, g, r, a].repeat((w * h) as usize);
            bgra_to_nv12_bt709(&bgra, w, h, (w * 4) as usize, w, h, &mut nv12);
            nv12_to_bgra_bt709(&nv12, w, h, w as usize, (w * h) as usize, &mut out);
            assert!(
                out[0].abs_diff(b) < 4 && out[1].abs_diff(g) < 4 && out[2].abs_diff(r) < 4,
                "BT.709 RGB error >= 4/255 for input ({r},{g},{b}) -> got ({},{},{})",
                out[2],
                out[1],
                out[0]
            );
        }
    }
}
