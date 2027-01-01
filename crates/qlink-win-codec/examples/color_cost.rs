//! Standalone CPU-only benchmark. The same file can be built with rustc
//! against an exported 2.3.2 color.rs without changing production sources.
//! No Windows API, graphics device, capture or network access is required.
#[allow(dead_code)]
#[path = "../src/color.rs"]
mod color;

use std::collections::hash_map::DefaultHasher;
use std::hash::{Hash, Hasher};
use std::hint::black_box;
use std::time::Instant;

fn stimulus(size: usize, seed: u32) -> Vec<u8> {
    let mut next = seed;
    let mut data = vec![0; size];
    for chunk in data.chunks_mut(4) {
        next ^= next << 13;
        next ^= next >> 17;
        next ^= next << 5;
        chunk.copy_from_slice(&next.to_le_bytes()[..chunk.len()]);
    }
    data
}

// Reproducible window-like pattern with flat regions, color tiles, thin
// rules and text-sized strokes. No screen is sampled. Generate limited-range
// NV12 independently so a conversion defect cannot affect both inputs.
fn desktop(
    width: usize,
    height: usize,
    pitch: usize,
    stride: usize,
    uv: usize,
    step: usize,
) -> (Vec<u8>, Vec<u8>) {
    let mut bgra = vec![0x58; (height - 1) * pitch + width * 4];
    let mut nv12 = vec![0xa5; uv + (height / 2 - 1) * stride + width];
    for y in 0..height {
        for x in 0..width {
            let xx = (x + 13 * step) % 960;
            let yy = (y + 7 * step) % 540;
            let (r, g, b): (i32, i32, i32) = if xx < 2 || yy < 2 {
                (120, 126, 131)
            } else if yy < 44 {
                (21, 31, 53)
            } else if xx < 184 {
                if yy % 47 < 3 {
                    (91, 148, 224)
                } else {
                    (47, 59, 78)
                }
            } else if (221..735).contains(&xx) && (81..267).contains(&yy) {
                let n = ((xx / 84 + 3 * (yy / 62)) % 7) as i32;
                (28 + n * 26, 196 - n * 21, 114 + yy as i32 % 93)
            } else if yy % 24 < 14
                && xx % 9 < 7
                && (xx * 13 + yy * 3 + (xx / 9) * (yy / 24)) % 11 < 5
            {
                (34, 36, 39)
            } else {
                (244, 246, 249)
            };
            let at = y * pitch + x * 4;
            bgra[at..at + 4].copy_from_slice(&[b as u8, g as u8, r as u8, 255]);
            nv12[y * stride + x] = (16 + ((47 * r + 157 * g + 16 * b + 128) >> 8)) as u8;
            if (x | y) & 1 == 0 {
                let i = uv + (y / 2) * stride + x;
                nv12[i] = (128 + ((-26 * r - 86 * g + 112 * b + 128) >> 8)) as u8;
                nv12[i + 1] = (128 + ((112 * r - 102 * g - 10 * b + 128) >> 8)) as u8;
            }
        }
    }
    (bgra, nv12)
}

fn measure(
    name: &str,
    frames: usize,
    sources: &[Vec<u8>],
    expected: usize,
    convert: impl Fn(&[u8], &mut Vec<u8>),
) {
    // Rotate three sources. Check every warmup byte outside the timer.
    // Setup, input generation, validation and output hashing are excluded.
    let mut output = Vec::new();
    let mut hash = DefaultHasher::new();
    for frame in sources {
        convert(frame, &mut output);
        assert_eq!(output.len(), expected);
        output.hash(&mut hash);
    }
    let mut times = Vec::with_capacity(frames);
    for i in 0..frames {
        let frame = black_box(&sources[i % sources.len()]);
        let start = Instant::now();
        convert(frame, black_box(&mut output));
        let ns = start.elapsed().as_nanos();
        black_box(&output);
        assert_eq!(output.len(), expected);
        times.push(ns);
    }
    times.sort_unstable();
    let q = |p: usize| times[(frames * p).div_ceil(100) - 1];
    println!(
        "{name},{frames},{expected},{:016x},{},{},{},{}",
        hash.finish(),
        q(50),
        q(95),
        q(99),
        times[frames - 1]
    );
}

fn main() {
    let frames = std::env::args()
        .nth(1)
        .map(|s| s.parse::<usize>().unwrap())
        .unwrap_or(80);
    assert!((10..=10_000).contains(&frames));
    let pattern = std::env::args().nth(2).unwrap_or_else(|| "noise".into());
    assert!(matches!(pattern.as_str(), "desktop" | "noise"));
    println!("case,frames,output_bytes,check,p50_ns,p95_ns,p99_ns,max_ns");
    for (w, h) in [(1920usize, 1080usize), (3840, 2160)] {
        let pitch = w * 4 + 64;
        let stride = w + 32;
        let uv = stride * h + 128;
        let (bgra, nv12): (Vec<_>, Vec<_>) = (1..=3)
            .map(|s| {
                if pattern == "desktop" {
                    desktop(w, h, pitch, stride, uv, s)
                } else {
                    (
                        stimulus((h - 1) * pitch + w * 4, s as u32),
                        stimulus(uv + (h / 2 - 1) * stride + w, s as u32 + 3),
                    )
                }
            })
            .unzip();
        let (width, height) = (w as u32, h as u32);
        for hd in [false, true] {
            let matrix = if hd { 709 } else { 601 };
            let forward = if hd {
                color::bgra_to_nv12_bt709
            } else {
                color::bgra_to_nv12
            };
            let reverse = if hd {
                color::nv12_to_bgra_bt709
            } else {
                color::nv12_to_bgra
            };
            measure(
                &format!("bgra_to_nv12_{matrix}_{h}"),
                frames,
                &bgra,
                w * h * 3 / 2,
                |data, dst| forward(data, width, height, pitch, width, height, dst),
            );
            measure(
                &format!("nv12_to_bgra_{matrix}_{h}"),
                frames,
                &nv12,
                w * h * 4,
                |data, dst| reverse(data, width, height, stride, uv, dst),
            );
            if w == 1920 {
                measure(
                    &format!("scale_{matrix}_1080_to_720"),
                    frames,
                    &bgra,
                    1280 * 720 * 3 / 2,
                    |data, dst| forward(data, width, height, pitch, 1280, 720, dst),
                );
            }
        }
    }
}
