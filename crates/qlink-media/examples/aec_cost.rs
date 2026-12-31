//! Offline AEC processing cost only. No device or audio file access.
//! With --pcm write the synthetic signed 16-bit output to stdout for comparison.
use qlink_media::audio_dsp::{
    AudioDspBackend, PbfdafAec3Backend, DSP_FRAME_SAMPLES_48K as SAMPLES,
};
use std::{hint::black_box, io::Write, time::Instant};

fn noise(state: &mut u32) -> i32 {
    *state = state.wrapping_mul(1664525).wrapping_add(1013904223);
    ((*state >> 16) as i32 - 32768) / 3
}

fn main() {
    let n = std::env::args()
        .nth(1)
        .map_or(600, |x| x.parse::<usize>().unwrap());
    assert!((100..=10000).contains(&n));
    let pcm = std::env::args().nth(2).as_deref() == Some("--pcm");
    let mut out = std::io::BufWriter::new(std::io::stdout().lock());
    if !pcm {
        writeln!(
            out,
            "case,frames,mean_ns,p50_ns,p95_ns,p99_ns,max_ns,over_2ms"
        )
        .unwrap();
    }
    for case in ["echo", "double_talk", "path_change", "near_only"] {
        let mut filter = PbfdafAec3Backend::new(true, true);
        let mut a = 0x5189u32;
        let mut b = 0x7712u32;
        let mut render = [0i16; SAMPLES];
        let mut capture = [0i16; SAMPLES];
        let mut history = vec![0i32; 16384];
        let mut samples = Vec::with_capacity(n);
        let mut pos = 0usize;
        const WARM: usize = 40;
        for frame in 0..(n + WARM) {
            let count = frame.saturating_sub(WARM);
            let delay = match case {
                "path_change" if count >= n / 2 => 185 * 48,
                "echo" => 0,
                _ => 95 * 48,
            };
            for i in 0..SAMPLES {
                let far = if case == "near_only" {
                    0
                } else {
                    noise(&mut a)
                };
                let near = if matches!(case, "near_only" | "double_talk") {
                    noise(&mut b)
                } else {
                    0
                };
                render[i] = far as i16;
                history[pos & 16383] = far;
                let tap = |d: usize| history[pos.wrapping_sub(delay + d) & 16383];
                let echo = (tap(0) * 5 + tap(180) * 2 - tap(1230) + tap(6072)) / 10;
                capture[i] = (near + echo) as i16;
                pos += 1;
            }
            let started = Instant::now();
            filter.feed_render_ref(black_box(&render));
            filter.process_capture_mic(black_box(&mut capture));
            let elapsed = started.elapsed().as_nanos() as u64;
            black_box(&capture);
            if frame >= WARM {
                samples.push(elapsed);
                if pcm {
                    for v in capture {
                        out.write_all(&v.to_le_bytes()).unwrap();
                    }
                }
            }
        }
        if !pcm {
            samples.sort_unstable();
            let p = |n_pct: usize| samples[(n * n_pct).div_ceil(100) - 1];
            writeln!(
                out,
                "{case},{n},{},{},{},{},{},{}",
                samples.iter().sum::<u64>() / n as u64,
                p(50),
                p(95),
                p(99),
                p(100),
                samples.iter().filter(|&&x| x >= 2_000_000).count()
            )
            .unwrap();
        }
    }
}
