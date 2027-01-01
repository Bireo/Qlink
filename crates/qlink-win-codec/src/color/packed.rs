use super::scale::Scaler;

#[inline]
fn luma<const HD: bool>(pixel: &[u8]) -> u8 {
    let (r, g, b) = (pixel[2] as i32, pixel[1] as i32, pixel[0] as i32);
    if HD {
        super::rgb_to_y_bt709(r, g, b)
    } else {
        super::rgb_to_y(r, g, b)
    }
}

#[cfg(target_arch = "x86_64")]
#[inline]
pub(super) fn use_avx2(width: usize) -> bool {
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
    nv12: &mut Vec<u8>,
) {
    let (sw, sh) = (input.0 as usize, input.1 as usize);
    let (w, h) = (output.0 as usize, output.1 as usize);
    let Some(size) = w.checked_mul(h).and_then(|n| n.checked_add(n / 2)) else {
        nv12.clear();
        return;
    };
    nv12.resize(size, 0);
    let (y, uv) = nv12.split_at_mut(w * h);
    let required = pitch
        .checked_mul(sh.saturating_sub(1))
        .and_then(|n| n.checked_add(sw.checked_mul(4)?));
    if sw == 0 || sh == 0 || pitch < sw.saturating_mul(4) || required.is_none_or(|n| n > src.len())
    {
        y.fill(16);
        uv.fill(128);
        return;
    }

    let mut scaler = (input != output).then(|| Scaler::new::<HD>((sw, sh), (w, h)));
    #[cfg(target_arch = "x86_64")]
    let vectorized = use_avx2(w);
    for row in (0..h).step_by(2) {
        let (a, b) = if let Some(scale) = scaler.as_mut() {
            scale.rows::<HD>(src, pitch, row)
        } else {
            (
                &src[row * pitch..][..w * 4],
                &src[(row + 1) * pitch..][..w * 4],
            )
        };
        let (y0, y1) = y[row * w..][..2 * w].split_at_mut(w);
        let chroma = &mut uv[row / 2 * w..][..w];
        #[cfg(target_arch = "x86_64")]
        let start = if vectorized {
            // SAFETY: AVX2 is available and all slices cover one complete row.
            unsafe { super::avx2::encode_rows::<HD>(a, b, y0, y1, chroma) }
        } else {
            0
        };
        #[cfg(not(target_arch = "x86_64"))]
        let start = 0;
        for x in (start..w).step_by(2) {
            let top = &a[x * 4..][..8];
            let bottom = &b[x * 4..][..8];
            y0[x] = luma::<HD>(top);
            y0[x + 1] = luma::<HD>(&top[4..]);
            y1[x] = luma::<HD>(bottom);
            y1[x + 1] = luma::<HD>(&bottom[4..]);
            let avg = |k: usize| {
                (top[k] as i32 + top[k + 4] as i32 + bottom[k] as i32 + bottom[k + 4] as i32 + 2)
                    >> 2
            };
            let (r, g, b) = (avg(2), avg(1), avg(0));
            let (u, v) = if HD {
                (
                    super::rgb_to_u_bt709(r, g, b),
                    super::rgb_to_v_bt709(r, g, b),
                )
            } else {
                (super::rgb_to_u(r, g, b), super::rgb_to_v(r, g, b))
            };
            chroma[x] = u;
            chroma[x + 1] = v;
        }
    }
}

#[inline]
pub(super) fn pixel<const HD: bool, const FULL: bool>(y: u8, u: u8, v: u8) -> [u8; 4] {
    let u = u as i32 - 128;
    let v = v as i32 - 128;
    if HD {
        let y = if FULL {
            y as f32
        } else {
            y.saturating_sub(16) as f32 * (255.0 / 219.0)
        };
        let scale = if FULL { 1.0 } else { 255.0 / 224.0 };
        let u = u as f32 * scale;
        let v = v as f32 * scale;
        return [
            (y + 1.8556 * u).round() as u8,
            (y - 0.187324 * u - 0.468124 * v).round() as u8,
            (y + 1.5748 * v).round() as u8,
            255,
        ];
    }
    let c = 298 * y.saturating_sub(16) as i32 + 128;
    let clip = |x: i32| (x >> 8).clamp(0, 255) as u8;
    [
        clip(c + 516 * u),
        clip(c - 100 * u - 208 * v),
        clip(c + 409 * v),
        255,
    ]
}

pub(super) fn decode<const HD: bool, const FULL: bool>(
    src: &[u8],
    width: u32,
    height: u32,
    pitch: usize,
    uv_offset: usize,
    bgra: &mut Vec<u8>,
) {
    let (w, h) = (width as usize, height as usize);
    let Some(size) = w.checked_mul(h).and_then(|n| n.checked_mul(4)) else {
        bgra.clear();
        return;
    };
    if size == 0 {
        bgra.clear();
        return;
    }
    let cw = w.next_multiple_of(2);
    let y_end = pitch.checked_mul(h - 1).and_then(|n| n.checked_add(w));
    let uv_end = pitch
        .checked_mul((h - 1) / 2)
        .and_then(|n| n.checked_add(uv_offset))
        .and_then(|n| n.checked_add(cw));
    if pitch < cw || y_end.is_none_or(|n| n > uv_offset) || uv_end.is_none_or(|n| n > src.len()) {
        bgra.clear();
        return;
    }
    bgra.resize(size, 255);
    #[cfg(target_arch = "x86_64")]
    let vectorized = use_avx2(w);
    for row in (0..h).step_by(2) {
        let chroma = &src[uv_offset + row / 2 * pitch..][..cw];
        let y0 = &src[row * pitch..][..w];
        let y1 = if row + 1 < h {
            &src[(row + 1) * pitch..][..w]
        } else {
            &[]
        };
        let rows = &mut bgra[row * w * 4..][..(w + y1.len()) * 4];
        let (top, bottom) = rows.split_at_mut(w * 4);
        #[cfg(target_arch = "x86_64")]
        let start = if vectorized && !y1.is_empty() {
            // SAFETY: AVX2 was detected once for the frame. Both output rows
            // are disjoint, and the odd-width chroma tail is handled below.
            unsafe { super::avx2::decode_rows::<HD, FULL>(y0, y1, chroma, top, bottom) }
        } else {
            0
        };
        #[cfg(not(target_arch = "x86_64"))]
        let start = 0;
        for (ys, out) in [(y0, top), (y1, bottom)] {
            for x in start..ys.len() {
                let uv = x & !1;
                let value = pixel::<HD, FULL>(ys[x], chroma[uv], chroma[uv + 1]);
                out[x * 4..][..4].copy_from_slice(&value);
            }
        }
    }
}
