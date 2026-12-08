//! Fast integer BGRA <-> NV12 color conversion & nearest/box downscaling (BT.601 studio range).
//!
//! Operates directly on packed 32-bit BGRA (DXGI / Win32 DIB layout) and NV12 (Y plane + interleaved UV plane).

/// Stage 3 feature switch: unified BT.709 color space & high-quality scaling across CPU/GPU
/// (default `true`; set `QLINK_UNIFIED_COLOR_SCALE=0` for instant rollback).
pub fn unified_color_scale_enabled() -> bool {
    !matches!(
        std::env::var("QLINK_UNIFIED_COLOR_SCALE").as_deref(),
        Ok("0") | Ok("false") | Ok("FALSE")
    )
}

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
    let (dw, dh) = align_even(dst_w, dst_h);
    let y_size = (dw * dh) as usize;
    let uv_size = y_size / 2;
    nv12_out.resize(y_size + uv_size, 0);

    let (y_plane, uv_plane) = nv12_out.split_at_mut(y_size);
    let dw_u = dw as usize;
    let dh_u = dh as usize;
    let sw_u = src_w as usize;
    let sh_u = src_h as usize;

    // Fast path: 1:1 no scaling
    if sw_u == dw_u && sh_u == dh_u {
        for row in (0..dh_u).step_by(2) {
            let r0 = &src[row * src_stride..row * src_stride + dw_u * 4];
            let r1 = &src[(row + 1) * src_stride..(row + 1) * src_stride + dw_u * 4];
            let (y0, y1) = y_plane[row * dw_u..(row + 2) * dw_u].split_at_mut(dw_u);
            let uv = &mut uv_plane[(row / 2) * dw_u..(row / 2 + 1) * dw_u];

            for col in (0..dw_u).step_by(2) {
                let i0 = col * 4;
                let i1 = i0 + 4;

                let (b00, g00, r00) = (r0[i0] as i32, r0[i0 + 1] as i32, r0[i0 + 2] as i32);
                let (b01, g01, r01) = (r0[i1] as i32, r0[i1 + 1] as i32, r0[i1 + 2] as i32);
                let (b10, g10, r10) = (r1[i0] as i32, r1[i0 + 1] as i32, r1[i0 + 2] as i32);
                let (b11, g11, r11) = (r1[i1] as i32, r1[i1 + 1] as i32, r1[i1 + 2] as i32);

                y0[col] = rgb_to_y(r00, g00, b00);
                y0[col + 1] = rgb_to_y(r01, g01, b01);
                y1[col] = rgb_to_y(r10, g10, b10);
                y1[col + 1] = rgb_to_y(r11, g11, b11);

                let r_avg = (r00 + r01 + r10 + r11 + 2) >> 2;
                let g_avg = (g00 + g01 + g10 + g11 + 2) >> 2;
                let b_avg = (b00 + b01 + b10 + b11 + 2) >> 2;
                uv[col] = rgb_to_u(r_avg, g_avg, b_avg);
                uv[col + 1] = rgb_to_v(r_avg, g_avg, b_avg);
            }
        }
        return;
    }

    // Scaled path: fast fixed-point 2x2 bilinear interpolation for crisp text & UI edges
    let step_x = ((sw_u.saturating_sub(1)) << 16) / dw_u.saturating_sub(1).max(1);
    let step_y = ((sh_u.saturating_sub(1)) << 16) / dh_u.saturating_sub(1).max(1);
    let max_x = sw_u.saturating_sub(1);
    let max_y = sh_u.saturating_sub(1);

    #[inline(always)]
    fn sample_bilinear(
        row_a: &[u8],
        row_b: &[u8],
        x0: usize,
        x1: usize,
        fx: i32,
        fy: i32,
    ) -> (i32, i32, i32) {
        let ifx = 256 - fx;
        let ify = 256 - fy;
        let w00 = (ifx * ify) >> 8;
        let w01 = (fx * ify) >> 8;
        let w10 = (ifx * fy) >> 8;
        let w11 = 256 - w00 - w01 - w10;
        let i0 = x0 * 4;
        let i1 = x1 * 4;
        let b = (row_a[i0] as i32 * w00
            + row_a[i1] as i32 * w01
            + row_b[i0] as i32 * w10
            + row_b[i1] as i32 * w11
            + 128)
            >> 8;
        let g = (row_a[i0 + 1] as i32 * w00
            + row_a[i1 + 1] as i32 * w01
            + row_b[i0 + 1] as i32 * w10
            + row_b[i1 + 1] as i32 * w11
            + 128)
            >> 8;
        let r = (row_a[i0 + 2] as i32 * w00
            + row_a[i1 + 2] as i32 * w01
            + row_b[i0 + 2] as i32 * w10
            + row_b[i1 + 2] as i32 * w11
            + 128)
            >> 8;
        (r, g, b)
    }

    for row in (0..dh_u).step_by(2) {
        let fy0_fp = row * step_y;
        let sy0_a = (fy0_fp >> 16).min(max_y);
        let sy0_b = (sy0_a + 1).min(max_y);
        let wy0 = ((fy0_fp >> 8) & 0xFF) as i32;

        let fy1_fp = (row + 1) * step_y;
        let sy1_a = (fy1_fp >> 16).min(max_y);
        let sy1_b = (sy1_a + 1).min(max_y);
        let wy1 = ((fy1_fp >> 8) & 0xFF) as i32;

        let r0a = &src[sy0_a * src_stride..];
        let r0b = &src[sy0_b * src_stride..];
        let r1a = &src[sy1_a * src_stride..];
        let r1b = &src[sy1_b * src_stride..];
        let (y0, y1) = y_plane[row * dw_u..(row + 2) * dw_u].split_at_mut(dw_u);
        let uv = &mut uv_plane[(row / 2) * dw_u..(row / 2 + 1) * dw_u];

        for col in (0..dw_u).step_by(2) {
            let fx0_fp = col * step_x;
            let sx0_a = (fx0_fp >> 16).min(max_x);
            let sx0_b = (sx0_a + 1).min(max_x);
            let wx0 = ((fx0_fp >> 8) & 0xFF) as i32;

            let fx1_fp = (col + 1) * step_x;
            let sx1_a = (fx1_fp >> 16).min(max_x);
            let sx1_b = (sx1_a + 1).min(max_x);
            let wx1 = ((fx1_fp >> 8) & 0xFF) as i32;

            let (r00, g00, b00) = sample_bilinear(r0a, r0b, sx0_a, sx0_b, wx0, wy0);
            let (r01, g01, b01) = sample_bilinear(r0a, r0b, sx1_a, sx1_b, wx1, wy0);
            let (r10, g10, b10) = sample_bilinear(r1a, r1b, sx0_a, sx0_b, wx0, wy1);
            let (r11, g11, b11) = sample_bilinear(r1a, r1b, sx1_a, sx1_b, wx1, wy1);

            y0[col] = rgb_to_y(r00, g00, b00);
            y0[col + 1] = rgb_to_y(r01, g01, b01);
            y1[col] = rgb_to_y(r10, g10, b10);
            y1[col + 1] = rgb_to_y(r11, g11, b11);

            let r_avg = (r00 + r01 + r10 + r11 + 2) >> 2;
            let g_avg = (g00 + g01 + g10 + g11 + 2) >> 2;
            let b_avg = (b00 + b01 + b10 + b11 + 2) >> 2;
            uv[col] = rgb_to_u(r_avg, g_avg, b_avg);
            uv[col + 1] = rgb_to_v(r_avg, g_avg, b_avg);
        }
    }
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
    let w = width as usize;
    let h = height as usize;
    bgra_out.resize(w * h * 4, 255);

    for row in 0..h {
        let y_row = &nv12[row * y_stride..];
        let uv_row = &nv12[uv_offset + (row / 2) * y_stride..];
        let dst_row = &mut bgra_out[row * w * 4..(row + 1) * w * 4];

        for col in 0..w {
            let y = (y_row[col] as i32 - 16).max(0);
            let uv_idx = col & !1;
            let u = uv_row[uv_idx] as i32 - 128;
            let v = uv_row[uv_idx + 1] as i32 - 128;

            let c = 298 * y;
            let r = ((c + 409 * v + 128) >> 8).clamp(0, 255) as u8;
            let g = ((c - 100 * u - 208 * v + 128) >> 8).clamp(0, 255) as u8;
            let b = ((c + 516 * u + 128) >> 8).clamp(0, 255) as u8;

            let p = col * 4;
            dst_row[p] = b;
            dst_row[p + 1] = g;
            dst_row[p + 2] = r;
            dst_row[p + 3] = 255;
        }
    }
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

#[inline(always)]
fn sample_bilinear_bgra(
    row_a: &[u8],
    row_b: &[u8],
    x0: usize,
    x1: usize,
    fx: i32,
    fy: i32,
) -> (i32, i32, i32) {
    let ifx = 256 - fx;
    let ify = 256 - fy;
    let w00 = (ifx * ify) >> 8;
    let w01 = (fx * ify) >> 8;
    let w10 = (ifx * fy) >> 8;
    let w11 = 256 - w00 - w01 - w10;
    let i0 = x0 * 4;
    let i1 = x1 * 4;
    let b = (row_a[i0] as i32 * w00
        + row_a[i1] as i32 * w01
        + row_b[i0] as i32 * w10
        + row_b[i1] as i32 * w11
        + 128)
        >> 8;
    let g = (row_a[i0 + 1] as i32 * w00
        + row_a[i1 + 1] as i32 * w01
        + row_b[i0 + 1] as i32 * w10
        + row_b[i1 + 1] as i32 * w11
        + 128)
        >> 8;
    let r = (row_a[i0 + 2] as i32 * w00
        + row_a[i1 + 2] as i32 * w01
        + row_b[i0 + 2] as i32 * w10
        + row_b[i1 + 2] as i32 * w11
        + 128)
        >> 8;
    (r, g, b)
}

/// Converts BGRA to tightly-packed BT.709 Studio Range NV12 (R11 universal baseline).
/// Stage 3: uses 1:1 exact fast path when `(src_w, src_h) == (dst_w, dst_h)` and unified
/// fixed-point bilinear downscaling when scaled (eliminating nearest-neighbor text aliasing).
pub fn bgra_to_nv12_bt709(
    src: &[u8],
    src_w: u32,
    src_h: u32,
    src_stride: usize,
    dst_w: u32,
    dst_h: u32,
    nv12_out: &mut Vec<u8>,
) {
    let (dw_u32, dh_u32) = align_even(dst_w, dst_h);
    let dw = dw_u32 as usize;
    let dh = dh_u32 as usize;
    let sw = src_w as usize;
    let sh = src_h as usize;
    let y_size = dw * dh;
    let uv_size = y_size / 2;
    nv12_out.resize(y_size + uv_size, 128);
    if sw == 0 || sh == 0 || dw == 0 || dh == 0 {
        return;
    }
    let (y_plane, uv_plane) = nv12_out.split_at_mut(y_size);
    if sw == dw && sh == dh {
        for row in (0..dh).step_by(2) {
            let r0 = &src[row * src_stride..row * src_stride + dw * 4];
            let r1 = &src[(row + 1) * src_stride..(row + 1) * src_stride + dw * 4];
            let (y0, y1) = y_plane[row * dw..(row + 2) * dw].split_at_mut(dw);
            let uv = &mut uv_plane[(row / 2) * dw..(row / 2 + 1) * dw];
            for col in (0..dw).step_by(2) {
                let i0 = col * 4;
                let i1 = i0 + 4;
                let (b00, g00, r00) = (r0[i0] as i32, r0[i0 + 1] as i32, r0[i0 + 2] as i32);
                let (b01, g01, r01) = (r0[i1] as i32, r0[i1 + 1] as i32, r0[i1 + 2] as i32);
                let (b10, g10, r10) = (r1[i0] as i32, r1[i0 + 1] as i32, r1[i0 + 2] as i32);
                let (b11, g11, r11) = (r1[i1] as i32, r1[i1 + 1] as i32, r1[i1 + 2] as i32);
                y0[col] = rgb_to_y_bt709(r00, g00, b00);
                y0[col + 1] = rgb_to_y_bt709(r01, g01, b01);
                y1[col] = rgb_to_y_bt709(r10, g10, b10);
                y1[col + 1] = rgb_to_y_bt709(r11, g11, b11);
                let r_avg = (r00 + r01 + r10 + r11 + 2) >> 2;
                let g_avg = (g00 + g01 + g10 + g11 + 2) >> 2;
                let b_avg = (b00 + b01 + b10 + b11 + 2) >> 2;
                uv[col] = rgb_to_u_bt709(r_avg, g_avg, b_avg);
                uv[col + 1] = rgb_to_v_bt709(r_avg, g_avg, b_avg);
            }
        }
        return;
    }

    if !unified_color_scale_enabled() {
        for row in (0..dh).step_by(2) {
            let sy0 = (row * sh / dh).min(sh - 1);
            let sy1 = ((row + 1) * sh / dh).min(sh - 1);
            let srow0 = &src[sy0 * src_stride..];
            let srow1 = &src[sy1 * src_stride..];
            let (y0, y1) = y_plane[row * dw..(row + 2) * dw].split_at_mut(dw);
            let uv = &mut uv_plane[(row / 2) * dw..(row / 2 + 1) * dw];
            for col in (0..dw).step_by(2) {
                let sx0 = (col * sw / dw).min(sw - 1) * 4;
                let sx1 = ((col + 1) * sw / dw).min(sw - 1) * 4;
                let (b00, g00, r00) = (srow0[sx0] as i32, srow0[sx0 + 1] as i32, srow0[sx0 + 2] as i32);
                let (b01, g01, r01) = (srow0[sx1] as i32, srow0[sx1 + 1] as i32, srow0[sx1 + 2] as i32);
                let (b10, g10, r10) = (srow1[sx0] as i32, srow1[sx0 + 1] as i32, srow1[sx0 + 2] as i32);
                let (b11, g11, r11) = (srow1[sx1] as i32, srow1[sx1 + 1] as i32, srow1[sx1 + 2] as i32);
                y0[col] = rgb_to_y_bt709(r00, g00, b00);
                y0[col + 1] = rgb_to_y_bt709(r01, g01, b01);
                y1[col] = rgb_to_y_bt709(r10, g10, b10);
                y1[col + 1] = rgb_to_y_bt709(r11, g11, b11);
                let r_avg = (r00 + r01 + r10 + r11 + 2) >> 2;
                let g_avg = (g00 + g01 + g10 + g11 + 2) >> 2;
                let b_avg = (b00 + b01 + b10 + b11 + 2) >> 2;
                uv[col] = rgb_to_u_bt709(r_avg, g_avg, b_avg);
                uv[col + 1] = rgb_to_v_bt709(r_avg, g_avg, b_avg);
            }
        }
        return;
    }

    let step_x = ((sw.saturating_sub(1)) << 16) / dw.saturating_sub(1).max(1);
    let step_y = ((sh.saturating_sub(1)) << 16) / dh.saturating_sub(1).max(1);
    let max_x = sw.saturating_sub(1);
    let max_y = sh.saturating_sub(1);

    for row in (0..dh).step_by(2) {
        let fy0_fp = row * step_y;
        let sy0_a = (fy0_fp >> 16).min(max_y);
        let sy0_b = (sy0_a + 1).min(max_y);
        let wy0 = ((fy0_fp >> 8) & 0xFF) as i32;

        let fy1_fp = (row + 1) * step_y;
        let sy1_a = (fy1_fp >> 16).min(max_y);
        let sy1_b = (sy1_a + 1).min(max_y);
        let wy1 = ((fy1_fp >> 8) & 0xFF) as i32;

        let r0a = &src[sy0_a * src_stride..];
        let r0b = &src[sy0_b * src_stride..];
        let r1a = &src[sy1_a * src_stride..];
        let r1b = &src[sy1_b * src_stride..];
        let (y0, y1) = y_plane[row * dw..(row + 2) * dw].split_at_mut(dw);
        let uv = &mut uv_plane[(row / 2) * dw..(row / 2 + 1) * dw];

        for col in (0..dw).step_by(2) {
            let fx0_fp = col * step_x;
            let sx0_a = (fx0_fp >> 16).min(max_x);
            let sx0_b = (sx0_a + 1).min(max_x);
            let wx0 = ((fx0_fp >> 8) & 0xFF) as i32;

            let fx1_fp = (col + 1) * step_x;
            let sx1_a = (fx1_fp >> 16).min(max_x);
            let sx1_b = (sx1_a + 1).min(max_x);
            let wx1 = ((fx1_fp >> 8) & 0xFF) as i32;

            let (r00, g00, b00) = sample_bilinear_bgra(r0a, r0b, sx0_a, sx0_b, wx0, wy0);
            let (r01, g01, b01) = sample_bilinear_bgra(r0a, r0b, sx1_a, sx1_b, wx1, wy0);
            let (r10, g10, b10) = sample_bilinear_bgra(r1a, r1b, sx0_a, sx0_b, wx0, wy1);
            let (r11, g11, b11) = sample_bilinear_bgra(r1a, r1b, sx1_a, sx1_b, wx1, wy1);

            y0[col] = rgb_to_y_bt709(r00, g00, b00);
            y0[col + 1] = rgb_to_y_bt709(r01, g01, b01);
            y1[col] = rgb_to_y_bt709(r10, g10, b10);
            y1[col + 1] = rgb_to_y_bt709(r11, g11, b11);

            let r_avg = (r00 + r01 + r10 + r11 + 2) >> 2;
            let g_avg = (g00 + g01 + g10 + g11 + 2) >> 2;
            let b_avg = (b00 + b01 + b10 + b11 + 2) >> 2;
            uv[col] = rgb_to_u_bt709(r_avg, g_avg, b_avg);
            uv[col + 1] = rgb_to_v_bt709(r_avg, g_avg, b_avg);
        }
    }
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
    let w = width as usize;
    let h = height as usize;
    bgra_out.resize(w * h * 4, 255);
    for row in 0..h {
        let y_row = &nv12[row * y_stride..];
        let uv_row = &nv12[uv_offset + (row / 2) * y_stride..];
        let dst_row = &mut bgra_out[row * w * 4..(row + 1) * w * 4];
        for col in 0..w {
            let y = (y_row[col] as f32 - 16.0).max(0.0) * (255.0 / 219.0);
            let uv_idx = col & !1;
            let u = (uv_row[uv_idx] as f32 - 128.0) * (255.0 / 224.0);
            let v = (uv_row[uv_idx + 1] as f32 - 128.0) * (255.0 / 224.0);
            let r = (y + 1.5748 * v).round().clamp(0.0, 255.0) as u8;
            let g = (y - 0.187324 * u - 0.468124 * v).round().clamp(0.0, 255.0) as u8;
            let b = (y + 1.8556 * u).round().clamp(0.0, 255.0) as u8;
            let p = col * 4;
            dst_row[p] = b;
            dst_row[p + 1] = g;
            dst_row[p + 2] = r;
            dst_row[p + 3] = 255;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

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
        // Test 2560x1440 -> 1920x1080 and tiny 4x4 -> 2x2 edge cases without panicking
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

    #[test]
    fn stage3_bt709_bilinear_downscale_monotonic_no_nearest_aliasing() {
        let (sw, sh) = (96u32, 54u32);
        let (dw, dh) = (72u32, 40u32); // 75% text scale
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
        bgra_to_nv12_bt709(&bgra, sw, sh, (sw * 4) as usize, dw, dh, &mut nv12);
        assert_eq!(nv12.len(), (dw * dh * 3 / 2) as usize);
        let row0 = &nv12[..dw as usize];
        for c in 1..dw as usize {
            assert!(
                row0[c] >= row0[c - 1],
                "Stage 3 BT.709 bilinear ramp must stay monotonic at col {c}"
            );
            assert!(
                row0[c].abs_diff(row0[c - 1]) <= 6,
                "Stage 3 BT.709 bilinear downscale must avoid nearest-neighbor step jumps at col {c}"
            );
        }
        // Verify 1px thin vertical text stroke survives 75% downscale without vanishing.
        let mut stroke = vec![0u8; (sw * sh * 4) as usize];
        for y in 0..sh {
            let x = 35u32;
            let idx = ((y * sw + x) * 4) as usize;
            stroke[idx] = 255;
            stroke[idx + 1] = 255;
            stroke[idx + 2] = 255;
            stroke[idx + 3] = 255;
        }
        bgra_to_nv12_bt709(&stroke, sw, sh, (sw * 4) as usize, dw, dh, &mut nv12);
        let peak_y = nv12[..dw as usize].iter().copied().max().unwrap_or(16);
        assert!(
            peak_y > 60,
            "1px stroke must remain visible after BT.709 bilinear downscale (got peak Y={peak_y})"
        );
    }
}
