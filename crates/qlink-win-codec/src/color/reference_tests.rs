//! Independent scalar checks for the original conversion formulas.
//! Exercise the actual public API (including CPU dispatch) on every build.
use super::*;

fn decode_reference(hd: bool, full: bool, y: u8, u: u8, v: u8) -> [u8; 4] {
    if hd {
        let y = if full {
            y as f32
        } else {
            (y as f32 - 16.).max(0.) * (255. / 219.)
        };
        let scale = if full { 1. } else { 255. / 224. };
        let u = (u as f32 - 128.) * scale;
        let v = (v as f32 - 128.) * scale;
        let code = |c: f32| c.round().clamp(0., 255.) as u8;
        [
            code(y + 1.8556 * u),
            code(y - 0.187324 * u - 0.468124 * v),
            code(y + 1.5748 * v),
            255,
        ]
    } else {
        let base = 298 * (i32::from(y) - 16).max(0) + 128;
        let u = i32::from(u) - 128;
        let v = i32::from(v) - 128;
        let code = |sum: i32| ((base + sum) >> 8).clamp(0, 255) as u8;
        [code(516 * u), code(-100 * u - 208 * v), code(409 * v), 255]
    }
}

fn random_bytes(n: usize) -> Vec<u8> {
    let mut x = 123456789u32;
    (0..n)
        .map(|_| {
            x ^= x << 13;
            x ^= x >> 17;
            x ^= x << 5;
            (x >> 12) as u8
        })
        .collect()
}

#[test]
fn row_padding_gap_tail_and_odd_visible_area_match_the_scalar_decoder() {
    let mut dst = vec![0xa5; 4096];
    for w in [
        1usize, 2, 6, 7, 8, 9, 14, 15, 16, 17, 18, 23, 24, 31, 32, 33, 640, 1918,
    ] {
        for h in [1usize, 2, 3, 4, 9] {
            let chroma = w.next_multiple_of(2);
            let stride = chroma + 7;
            let uv = h * stride + 13;
            let src = random_bytes(1 + uv + ((h - 1) / 2) * stride + chroma);
            let src = &src[1..]; // unaligned first pixel, no padding after the last UV pair
            for (hd, full, decode) in [
                (false, false, nv12_to_bgra as fn(&[u8], u32, u32, usize, usize, &mut Vec<u8>)),
                (true, false, nv12_to_bgra_bt709),
                (true, true, nv12_to_bgra_bt709_full),
            ] {
                decode(src, w as u32, h as u32, stride, uv, &mut dst);
                assert_eq!(dst.len(), w * h * 4);
                for (i, px) in dst.chunks_exact(4).enumerate() {
                    let (row, col) = (i / w, i % w);
                    let p = uv + row / 2 * stride + (col & !1);
                    let want = decode_reference(hd, full, src[row * stride + col], src[p], src[p + 1]);
                    assert_eq!(px, want, "hd={hd} full={full} {w}x{h} at {row}/{col}");
                }
            }
        }
    }
}

#[test]
fn full_range_bt709_and_ayuv_match_scalar_reference() {
    let mut dst = Vec::new();
    // Explicit full-range BT.709 NV12 edge codes (black Y=0, white Y=255, extreme chroma)
    let samples = [
        (0u8, 128u8, 128u8),
        (16, 128, 128),
        (235, 128, 128),
        (255, 128, 128),
        (128, 0, 255),
        (128, 255, 0),
    ];
    let w = 16usize;
    let h = 2usize;
    let mut nv12 = vec![0u8; w * h * 3 / 2];
    for x in 0..w {
        let (y, u, v) = samples[x % samples.len()];
        nv12[x] = y;
        nv12[w + x] = y;
        if x % 2 == 0 {
            nv12[w * h + x] = u;
            nv12[w * h + x + 1] = v;
        }
    }
    nv12_to_bgra_bt709_full(&nv12, w as u32, h as u32, w, w * h, &mut dst);
    assert_eq!(dst.len(), w * h * 4);
    for (i, px) in dst.chunks_exact(4).enumerate() {
        let col = i % w;
        let (y, _, _) = samples[col % samples.len()];
        let uv_base = w * h + (col & !1);
        let want = decode_reference(true, true, y, nv12[uv_base], nv12[uv_base + 1]);
        assert_eq!(px, want, "bt709_full col={col}");
    }

    // AYUV packed [V, U, Y, A] with row padding for BT.601, BT.709 studio, and BT.709 full
    let ayuv_w = 6usize;
    let ayuv_h = 2usize;
    let pitch = ayuv_w * 4 + 8;
    let mut ayuv = vec![0u8; pitch * ayuv_h];
    for r in 0..ayuv_h {
        for c in 0..ayuv_w {
            let (y, u, v) = samples[(r * ayuv_w + c) % samples.len()];
            let p = r * pitch + c * 4;
            ayuv[p..p + 4].copy_from_slice(&[v, u, y, 255]);
        }
    }
    for (hd, full, conv) in [
        (false, false, ayuv_to_bgra::<false, false> as fn(&[u8], usize, usize, usize, &mut Vec<u8>)),
        (true, false, ayuv_to_bgra::<true, false>),
        (true, true, ayuv_to_bgra::<true, true>),
    ] {
        conv(&ayuv, ayuv_w, ayuv_h, pitch, &mut dst);
        assert_eq!(dst.len(), ayuv_w * ayuv_h * 4);
        for (i, px) in dst.chunks_exact(4).enumerate() {
            let r = i / ayuv_w;
            let c = i % ayuv_w;
            let p = r * pitch + c * 4;
            let want = decode_reference(hd, full, ayuv[p + 2], ayuv[p + 1], ayuv[p]);
            assert_eq!(px, want, "ayuv hd={hd} full={full} r={r} c={c}");
        }
    }
}

#[test]
#[ignore = "manual optimized reference sweep, all 16,777,216 8-bit YUV triples per matrix"]
fn every_yuv_triple_matches_the_original_decoder() {
    #[cfg(target_arch = "x86_64")]
    println!("color kernel avx2={}", packed::use_avx2(512));
    #[cfg(not(target_arch = "x86_64"))]
    println!("color kernel avx2=false");
    const W: usize = 512;
    const H: usize = 128;
    const Y: usize = W * H;
    let mut src = vec![0; Y + Y / 2];
    let mut pixels = Vec::new();
    for (i, v) in src[..Y].iter_mut().enumerate() {
        *v = (2 * (i / W) + (i & 1)) as u8;
    }
    for (hd, full, decode) in [
        (false, false, nv12_to_bgra as fn(&[u8], u32, u32, usize, usize, &mut Vec<u8>)),
        (true, false, nv12_to_bgra_bt709),
        (true, true, nv12_to_bgra_bt709_full),
    ] {
        for u in 0..=255u8 {
            for (v, uv) in src[Y..].chunks_exact_mut(2).enumerate() {
                uv.copy_from_slice(&[u, v as u8]);
            }
            decode(&src, W as u32, H as u32, W, Y, &mut pixels);
            assert_eq!(pixels.len(), Y * 4);
            for (i, px) in pixels.chunks_exact(4).enumerate() {
                let v = (i / 2) as u8;
                let y = src[i];
                let expected = decode_reference(hd, full, y, u, v);
                assert_eq!(px, expected, "hd={hd} full={full} y={y} u={u} v={v}");
            }
        }
        println!("hd={hd} full={full} exact YUV triples {}", Y * 256);
    }
}

fn encode_reference(
    hd: bool,
    src: &[u8],
    w: usize,
    h: usize,
    pitch: usize,
    dw: usize,
    dh: usize,
) -> Vec<u8> {
    let mut out = vec![0u8; dw * dh * 3 / 2];
    let rgb = |x: usize, y: usize| {
        let p = y * pitch + x * 4;
        [
            i32::from(src[p + 2]),
            i32::from(src[p + 1]),
            i32::from(src[p]),
        ]
    };
    let get = |x: usize, y: usize| {
        if (w, h) == (dw, dh) || hd {
            return rgb(x * w / dw, y * h / dh);
        }
        // Reproduce the original 16.16 sample positions and rounding.
        // The bottom right weight gets the integer remainder.
        let sx = x * ((w - 1) * 65_536 / (dw - 1));
        let sy = y * ((h - 1) * 65_536 / (dh - 1));
        let x0 = sx / 65_536;
        let y0 = sy / 65_536;
        let x1 = (x0 + 1).min(w - 1);
        let y1 = (y0 + 1).min(h - 1);
        let a = (sx / 256 % 256) as i32;
        let b = (sy / 256 % 256) as i32;
        let left = (256 - a) * (256 - b) / 256;
        let right = a * (256 - b) / 256;
        let below = (256 - a) * b / 256;
        let last = 256 - left - right - below;
        std::array::from_fn(|c| {
            (rgb(x0, y0)[c] * left
                + rgb(x1, y0)[c] * right
                + rgb(x0, y1)[c] * below
                + rgb(x1, y1)[c] * last
                + 128)
                / 256
        })
    };
    let matrix = if hd {
        [[47, 157, 16], [-26, -86, 112], [112, -102, -10]]
    } else {
        [[66, 129, 25], [-38, -74, 112], [112, -94, -18]]
    };
    let channel = |i: usize, rgb: [i32; 3]| {
        let [r, g, b] = rgb;
        let [kr, kg, kb] = matrix[i];
        let x = (r * kr + g * kg + b * kb + 128) >> 8;
        if i == 0 {
            (x + 16).clamp(16, 235) as u8
        } else {
            (x + 128).clamp(16, 240) as u8
        }
    };
    for y in (0..dh).step_by(2) {
        for x in (0..dw).step_by(2) {
            let mut sum = [2; 3];
            for yy in y..y + 2 {
                for xx in x..x + 2 {
                    let rgb = get(xx, yy);
                    out[yy * dw + xx] = channel(0, rgb);
                    for c in 0..3 {
                        sum[c] += rgb[c];
                    }
                }
            }
            let avg = sum.map(|n| n >> 2);
            let i = dw * dh + y / 2 * dw + x;
            out[i] = channel(1, avg);
            out[i + 1] = channel(2, avg);
        }
    }
    out
}

#[test]
fn missing_capture_resets_reused_luma_and_chroma() {
    for convert in [bgra_to_nv12, bgra_to_nv12_bt709] {
        let mut out = vec![0xfb; 100];
        for (w, h) in [(0, 0), (5, 0), (0, 7)] {
            out.fill(0xfb);
            convert(&[], w, h, 0, 5, 3, &mut out);
            assert_eq!(&out[..8], &[16; 8]);
            assert_eq!(&out[8..], &[128; 4]);
        }
    }
}

#[test]
fn unscaled_bgra_matches_every_luma_and_box_filtered_chroma_code() {
    let mut out = vec![0xaf; 32];
    for w in [
        2usize, 4, 6, 8, 10, 14, 16, 18, 22, 30, 32, 34, 64, 854, 1920, 3840,
    ] {
        let h = 6;
        for padding in [0usize, 1, 37] {
            let pitch = w * 4 + padding;
            let src = random_bytes(3 + (h - 1) * pitch + w * 4);
            let src = &src[3..];
            for hd in [false, true] {
                let encode = if hd { bgra_to_nv12_bt709 } else { bgra_to_nv12 };
                encode(src, w as u32, h as u32, pitch, w as u32, h as u32, &mut out);
                let want = encode_reference(hd, src, w, h, pitch, w, h);
                assert_eq!(out.len(), want.len());
                if let Some(i) = out.iter().zip(&want).position(|(a, b)| a != b) {
                    panic!(
                        "hd={hd} w={w} padding={padding} byte={i}, got {} expected {}",
                        out[i], want[i]
                    );
                }
            }
        }
    }
}

#[test]
fn bt709_scaled_uses_the_same_source_pixels_on_uneven_ratios() {
    scaled_samples(true);
}

#[test]
fn bt601_scaled_preserves_interpolation_and_rounding() {
    scaled_samples(false);
}

fn scaled_samples(hd: bool) {
    let mut out = Vec::new();
    for (sw, sh, dw, dh) in [
        (1usize, 1, 4, 4),
        (1, 19, 2, 4),
        (19, 1, 32, 6),
        (37, 17, 16, 8),
        (15, 15, 30, 22),
        (22, 39, 16, 42),
        (38, 47, 56, 16),
        (1920, 5, 1280, 6),
        (854, 11, 638, 12),
        (128, 48, 192, 84),
        (8, 14, 8, 22),
        (1919, 19, 854, 14),
        (64, 32, 2, 2),
    ] {
        for padding in [0usize, 1, 7] {
            let pitch = sw * 4 + padding;
            let src = random_bytes((sh - 1) * pitch + sw * 4);
            let encode = if hd { bgra_to_nv12_bt709 } else { bgra_to_nv12 };
            encode(
                &src, sw as u32, sh as u32, pitch, dw as u32, dh as u32, &mut out,
            );
            let want = encode_reference(hd, &src, sw, sh, pitch, dw, dh);
            assert_eq!(out.len(), want.len());
            if let Some(i) = out.iter().zip(&want).position(|(a, b)| a != b) {
                panic!(
                    "hd={hd} {sw}x{sh} to {dw}x{dh} pitch={pitch} byte={i}, got {} expected {}",
                    out[i], want[i]
                );
            }
        }
    }
}

#[test]
#[ignore = "manual optimized reference sweep, all 16,777,216 RGB values as 2x2 tiles per matrix"]
fn every_rgb_triple_matches_the_original_encoder() {
    const W: usize = 512;
    const H: usize = 512;
    let mut pixels = vec![0; W * H * 4];
    let mut out = Vec::new();
    for hd in [false, true] {
        let encode = if hd { bgra_to_nv12_bt709 } else { bgra_to_nv12 };
        for r in 0..=255u8 {
            for (i, px) in pixels.chunks_exact_mut(4).enumerate() {
                px.copy_from_slice(&[((i % W) / 2) as u8, (i / (W * 2)) as u8, r, (i % 251) as u8]);
            }
            encode(
                &pixels,
                W as u32,
                H as u32,
                W * 4,
                W as u32,
                H as u32,
                &mut out,
            );
            let want = encode_reference(hd, &pixels, W, H, W * 4, W, H);
            assert_eq!(out.len(), want.len());
            if let Some(i) = out.iter().zip(&want).position(|(a, b)| a != b) {
                panic!(
                    "hd={hd} r={r} byte={i}, got {} expected {}",
                    out[i], want[i]
                );
            }
        }
        println!("hd={hd} exact RGB triples {}", W * H * 256 / 4);
    }
}
