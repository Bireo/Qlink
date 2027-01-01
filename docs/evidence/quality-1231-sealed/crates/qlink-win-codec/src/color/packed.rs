//! Shared CPU conversion. All plane boundaries stay in checked Rust slices.
//! The x86 kernel handles complete blocks only. Odd widths and short tails
//! always use the same scalar coefficients as the non-vector path.
use super::{rgb_to_u, rgb_to_u_bt709, rgb_to_v, rgb_to_v_bt709, rgb_to_y, rgb_to_y_bt709};

#[cfg(target_arch = "x86_64")]
#[inline]
pub(super) fn use_avx2(width: usize) -> bool {
    // The standalone reference sweep runs in a second test process to
    // cover the portable path on wide frames even on AVX2 hosts.
    #[cfg(test)]
    if std::env::var_os("QLINK_TEST_SCALAR_COLOR").is_some() {
        return false;
    }
    width >= 8 && std::is_x86_feature_detected!("avx2")
}

pub(super) fn encode<const HD: bool>(
    src: &[u8],
    input: (u32, u32),
    pitch: usize,
    output: (u32, u32),
    out: &mut Vec<u8>,
) {
    let (sw, sh) = (input.0 as usize, input.1 as usize);
    let (width, height) = (output.0 as usize, output.1 as usize);
    let pixels = width * height;
    out.resize(pixels + pixels / 2, 128);
    let (luma, chroma) = out.split_at_mut(pixels);
    if sw == 0 || sh == 0 {
        // A transient empty capture must not expose the previous output.
        luma.fill(16);
        chroma.fill(128);
        return;
    }
    let mut scaler =
        (input != output).then(|| super::scale::Scaler::new::<HD>(sw, sh, width, height));
    #[cfg(target_arch = "x86_64")]
    let avx = use_avx2(width);
    for row in (0..height).step_by(2) {
        let (top, bottom) = if let Some(scaler) = &mut scaler {
            scaler.rows(src, pitch, row)
        } else {
            (
                &src[row * pitch..][..width * 4],
                &src[(row + 1) * pitch..][..width * 4],
            )
        };
        let (y0, y1) = luma[row * width..][..2 * width].split_at_mut(width);
        let uv = &mut chroma[(row / 2) * width..][..width];
        #[cfg(target_arch = "x86_64")]
        let start = if avx {
            // SAFETY: AVX2 is checked once per frame. The kernel independently
            // bounds all loads and stores to these complete row slices.
            unsafe { super::avx2::encode_rows::<HD>(top, bottom, y0, y1, uv) }
        } else {
            0
        };
        #[cfg(not(target_arch = "x86_64"))]
        let start = 0;
        for x in (start..width).step_by(2) {
            let p = x * 4;
            let y = |r: i32, g: i32, b: i32| {
                if HD {
                    rgb_to_y_bt709(r, g, b)
                } else {
                    rgb_to_y(r, g, b)
                }
            };
            let mut sum = [2i32; 3];
            for (src, dst) in [(top, &mut *y0), (bottom, &mut *y1)] {
                for dx in 0..2 {
                    let i = p + dx * 4;
                    let (b, g, r) = (
                        i32::from(src[i]),
                        i32::from(src[i + 1]),
                        i32::from(src[i + 2]),
                    );
                    dst[x + dx] = y(r, g, b);
                    sum[0] += r;
                    sum[1] += g;
                    sum[2] += b;
                }
            }
            let [r, g, b] = sum.map(|s| s >> 2);
            uv[x] = if HD {
                rgb_to_u_bt709(r, g, b)
            } else {
                rgb_to_u(r, g, b)
            };
            uv[x + 1] = if HD {
                rgb_to_v_bt709(r, g, b)
            } else {
                rgb_to_v(r, g, b)
            };
        }
    }
}

#[inline]
fn studio_code(value: f32) -> u8 {
    // Rust saturates float-to-byte casts. Values below the rounding
    // threshold must be handled first: next_down(0.5) + 0.5 can be 1.0.
    if value < 0.5 {
        0
    } else {
        (value + 0.5) as u8
    }
}

#[inline]
fn decode_pixel<const HD: bool>(y: u8, u: u8, v: u8) -> [u8; 4] {
    if HD {
        let y = (y as f32 - 16.0).max(0.0) * (255.0 / 219.0);
        let u = (u as f32 - 128.0) * (255.0 / 224.0);
        let v = (v as f32 - 128.0) * (255.0 / 224.0);
        let r = studio_code(y + 1.5748 * v);
        let g = studio_code(y - 0.187324 * u - 0.468124 * v);
        let b = studio_code(y + 1.8556 * u);
        [b, g, r, 255]
    } else {
        let c = 298 * (i32::from(y) - 16).max(0);
        let u = i32::from(u) - 128;
        let v = i32::from(v) - 128;
        let r = ((c + 409 * v + 128) >> 8).clamp(0, 255) as u8;
        let g = ((c - 100 * u - 208 * v + 128) >> 8).clamp(0, 255) as u8;
        let b = ((c + 516 * u + 128) >> 8).clamp(0, 255) as u8;
        [b, g, r, 255]
    }
}

pub(super) fn decode<const HD: bool>(
    src: &[u8],
    width: u32,
    height: u32,
    pitch: usize,
    uv_offset: usize,
    out: &mut Vec<u8>,
) {
    let (w, h) = (width as usize, height as usize);
    out.resize(w * h * 4, 255);
    if w == 0 || h == 0 {
        return;
    }
    #[cfg(target_arch = "x86_64")]
    let avx = use_avx2(w);
    for row in (0..h).step_by(2) {
        let y0 = &src[row * pitch..][..w];
        let uv = &src[uv_offset + (row / 2) * pitch..][..w.next_multiple_of(2)];
        let (dst0, rest) = out[row * w * 4..].split_at_mut(w * 4);
        if row + 1 == h {
            for (x, pixel) in dst0.chunks_exact_mut(4).enumerate() {
                pixel.copy_from_slice(&decode_pixel::<HD>(y0[x], uv[x & !1], uv[x | 1]));
            }
            break;
        }
        let dst1 = &mut rest[..w * 4];
        let y1 = &src[(row + 1) * pitch..][..w];
        #[cfg(target_arch = "x86_64")]
        let start = if avx {
            // SAFETY: AVX2 was detected above. Only whole blocks are accessed.
            unsafe { super::avx2::decode_rows::<HD>(y0, y1, uv, dst0, dst1) }
        } else {
            0
        };
        #[cfg(not(target_arch = "x86_64"))]
        let start = 0;
        for x in start..w {
            let (u, v) = (uv[x & !1], uv[x | 1]);
            dst0[4 * x..4 * x + 4].copy_from_slice(&decode_pixel::<HD>(y0[x], u, v));
            dst1[4 * x..4 * x + 4].copy_from_slice(&decode_pixel::<HD>(y1[x], u, v));
        }
    }
}
