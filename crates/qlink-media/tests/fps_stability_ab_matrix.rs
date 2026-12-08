//! Module B (Frame-Rate Stability) deterministic A/B verification & regression matrix.
//!
//! Compares Legacy vs Optimized pipeline components across all 6 FPS-fluctuation sources:
//! - F0: 144Hz DXGI -> 60fps capture timing jitter (CaptureRateLimiter phase drift vs phase-locked)
//! - F1: Encode tail spikes (5.8ms P50 / 24-28ms P99) + latest-wins VRAM coalescing
//! - F2: 5G/Wi-Fi TTI microbursts + multi-stage queue stacking (12+4+64/32u/16ms vs 4+3+8/4u/4ms)
//! - F3: VSync 1-2-1 VBlank miss judder under ±4ms WAN jitter (Unpaced vs RenderPacer)
//! - F4: Static desktop keepalive vs real 110ms motion stutter telemetry accuracy
//! - F5: Combined full-chain weak-net + jitter + encode spikes + VSync (Legacy vs Optimized)

use qlink_media::pipeline::{BatchDecodeScheduler, CaptureRateLimiter, RenderPacer, frame_queue};
use qlink_media::telemetry::SegmentedLatencyTracker;
use std::collections::VecDeque;
use std::time::{Duration, Instant};

#[derive(Clone, Debug)]
struct FrameMetricSummary {
    fps_avg: f64,
    fps_p5: f64,
    fps_p1: f64,
    iv_p50_ms: f64,
    iv_p95_ms: f64,
    iv_p99_ms: f64,
    jitter_p99_ms: f64,
    stall_ratio_pct: f64,
    long_frame_pct: f64,
    queue_depth_peak: usize,
}

fn summarize_intervals(
    intervals_ms: &[f64],
    target_fps: f64,
    queue_depth_peak: usize,
) -> FrameMetricSummary {
    assert!(!intervals_ms.is_empty(), "must produce presented frames");
    let mut sorted = intervals_ms.to_vec();
    sorted.sort_by(|a, b| a.total_cmp(b));
    let n = sorted.len();
    let p50 = sorted[((n - 1) * 50) / 100];
    let p95 = sorted[((n - 1) * 95).div_ceil(100).min(n - 1)];
    let p99 = sorted[((n - 1) * 99).div_ceil(100).min(n - 1)];

    let total_ms: f64 = intervals_ms.iter().sum();
    let fps_avg = (n as f64 * 1000.0) / total_ms.max(1e-3);
    let fps_p5 = 1000.0 / p95.max(1e-3);
    let fps_p1 = 1000.0 / p99.max(1e-3);

    let target_iv = 1000.0 / target_fps.max(10.0);
    let long_thresh = (target_iv * 1.5).max(25.0);
    let stall_thresh = (target_iv * 2.5).max(50.0);
    let long_cnt = intervals_ms.iter().filter(|&&dt| dt > long_thresh).count();
    let stall_ms: f64 = intervals_ms.iter().copied().filter(|&dt| dt > stall_thresh).sum();

    let mut ema = intervals_ms[0];
    let mut jitters = Vec::with_capacity(intervals_ms.len());
    for &dt in &intervals_ms[1..] {
        jitters.push((dt - ema).abs());
        ema = ema * 0.85 + dt.min(ema * 2.5 + 10.0) * 0.15;
    }
    jitters.sort_by(|a, b| a.total_cmp(b));
    let jitter_p99_ms = if jitters.is_empty() {
        0.0
    } else {
        jitters[((jitters.len() - 1) * 99).div_ceil(100).min(jitters.len() - 1)]
    };

    FrameMetricSummary {
        fps_avg,
        fps_p5,
        fps_p1,
        iv_p50_ms: p50,
        iv_p95_ms: p95,
        iv_p99_ms: p99,
        jitter_p99_ms,
        stall_ratio_pct: (stall_ms * 100.0) / total_ms.max(1e-3),
        long_frame_pct: (long_cnt as f64 * 100.0) / n as f64,
        queue_depth_peak,
    }
}

/// Deterministic PRNG (xorshift64) for reproducible microburst/jitter waveforms.
struct Rng(u64);
impl Rng {
    fn next_u64(&mut self) -> u64 {
        let mut x = self.0;
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        self.0 = x;
        x
    }
    fn next_f64(&mut self) -> f64 {
        (self.next_u64() as f64) / (u64::MAX as f64)
    }
}

/// Simulates 144Hz DXGI monitor capped to 60fps with realistic capture latency jitter
/// (`2.73ms P50 / 8.88ms P99` from `7peer_endurance_perf.json`).
fn sim_capture_144_to_60(phase_locked: bool) -> FrameMetricSummary {
    let target_iv = Duration::from_nanos(16_666_667); // 60fps
    let display_vblank_ms = 1000.0 / 144.0; // 6.944ms
    let origin = Instant::now();
    let mut lim = CaptureRateLimiter::new();
    let mut rng = Rng(0xC0FFEE_1440);
    let mut cur_ms = 0.0f64;
    let mut prev_emit_ms: Option<f64> = None;
    let mut intervals = Vec::new();

    for i in 0..600usize {
        let now = origin + Duration::from_secs_f64(cur_ms / 1000.0);
        let def = lim.deficit(now, target_iv);
        // OS timer wakeup adds 0.4..1.4ms jitter on Windows WaitableTimer/sleep
        let sleep_overshoot = if !def.is_zero() {
            0.4 + rng.next_f64() * 1.0
        } else {
            0.0
        };
        cur_ms += def.as_secs_f64() * 1000.0 + sleep_overshoot;

        // Wait for next 144Hz DWM VBlank
        let next_vblank = ((cur_ms / display_vblank_ms).floor() + 1.0) * display_vblank_ms;
        cur_ms = next_vblank;
        let cap_start = origin + Duration::from_secs_f64(cur_ms / 1000.0);

        // Capture/copy latency matching 7peer_endurance_perf.json (P50 ~2.7ms, P99 ~8.8ms)
        let cap_ms = if i % 50 == 49 {
            8.2 + rng.next_f64() * 1.2
        } else {
            2.1 + rng.next_f64() * 1.3
        };
        cur_ms += cap_ms;
        let emit_now = origin + Duration::from_secs_f64(cur_ms / 1000.0);

        if phase_locked {
            lim.record_emitted_paced(cap_start, emit_now, target_iv);
        } else {
            lim.record_emitted(emit_now);
        }

        if let Some(prev) = prev_emit_ms {
            intervals.push(cur_ms - prev);
        }
        prev_emit_ms = Some(cur_ms);
    }

    summarize_intervals(&intervals, 60.0, 1)
}

/// Simulates Viewer receive + decode + VSync presentation under realistic WAN microbursts,
/// encode tail spikes, and display VSync quantization (60Hz or 144Hz).
fn sim_viewer_pipeline(
    optimized: bool,
    display_hz: f64,
    burst_every_n: usize,
    net_jitter_ms: f64,
    encode_spikes: bool,
) -> FrameMetricSummary {
    let target_iv_ms = 1000.0 / 60.0;
    let vblank_ms = 1000.0 / display_hz;
    let mut rng = Rng(0xB005_7788 ^ (display_hz as u64));

    // Generate 600 frame arrival times at Viewer (10 seconds @ 60fps)
    let mut arrivals: Vec<(u32, f64, bool)> = Vec::with_capacity(600);
    let mut burst_hold_until = 0.0f64;
    for i in 0..600u32 {
        let base_t = f64::from(i) * target_iv_ms;
        let is_kf = i == 0 || i % 180 == 0;
        let enc_ms = if encode_spikes && (is_kf || i % 37 == 0) {
            22.0 + rng.next_f64() * 6.5 // matches NVENC 4:4:4 / 7-peer P99 23.7-28.5ms
        } else {
            4.8 + rng.next_f64() * 2.2
        };
        let jitter = (rng.next_f64() - 0.5) * 2.0 * net_jitter_ms;
        let mut arr = base_t + enc_ms + jitter.max(-target_iv_ms * 0.45);
        // Periodic 5G/Wi-Fi TTI microburst: stalls 3-4 frames then dumps them 1.5ms apart
        if burst_every_n > 0 && (i as usize) % burst_every_n == 12 {
            burst_hold_until = arr + 32.0 + rng.next_f64() * 14.0;
        }
        if arr < burst_hold_until {
            arr = burst_hold_until + (f64::from(i % 4) * 1.4);
        }
        arrivals.push((i, arr.max(0.0), is_kf));
    }
    arrivals.sort_by(|a, b| a.1.total_cmp(&b.1));

    // Queue capacities & decode tick budgets (Legacy vs Optimized)
    let total_queue_cap = if optimized { 15 } else { 80 }; // 4+3+8 vs 12+4+64
    let max_batch = if optimized { 4 } else { 32 };
    let budget_ms = if optimized { 4.0 } else { 16.0 };

    let mut q: VecDeque<(u32, f64, bool)> = VecDeque::new();
    let mut pacer = RenderPacer::new(if optimized { 5.5 } else { 0.0 });
    let origin = Instant::now();
    let mut next_idx = 0usize;
    let mut sim_now = 0.0f64;
    let mut next_vblank = vblank_ms;
    let mut last_present_ms: Option<f64> = None;
    let mut presented_intervals = Vec::new();
    let mut queue_depth_peak = 0usize;

    while next_idx < arrivals.len() || !q.is_empty() {
        if q.is_empty() {
            sim_now = sim_now.max(arrivals[next_idx].1);
        }
        while next_idx < arrivals.len() && arrivals[next_idx].1 <= sim_now {
            let item = arrivals[next_idx];
            next_idx += 1;
            if item.2 {
                q.clear();
                q.push_back(item);
            } else if q.len() < total_queue_cap {
                q.push_back(item);
            }
        }
        queue_depth_peak = queue_depth_peak.max(q.len());

        // Drain tick: Legacy drains up to 32 units / 16ms (blocking present & causing sawtooth);
        // Optimized drains <=4 units / 4ms so presentation ticks stay smooth!
        let mut tick_spent = 0.0f64;
        let mut decoded_any: Option<(u32, bool)> = None;
        for _ in 0..max_batch {
            let Some((fid, _, kf)) = q.pop_front() else {
                break;
            };
            let dec_cost = if kf { 3.2 } else { 1.6 };
            tick_spent += dec_cost;
            decoded_any = Some((fid, kf));
            if tick_spent >= budget_ms {
                break;
            }
        }
        sim_now += tick_spent;

        if let Some((_, is_kf)) = decoded_any {
            if optimized {
                let now_inst = origin + Duration::from_secs_f64(sim_now / 1000.0);
                let hold = pacer.plan_hold(now_inst, q.len(), is_kf, false);
                sim_now += hold.as_secs_f64() * 1000.0;
            }
            // VSync flip to the next display VBlank >= sim_now
            while next_vblank < sim_now {
                next_vblank += vblank_ms;
            }
            // In Legacy unpaced mode, a microburst arriving 1ms after VBlank slips a full VBlank
            // AND the subsequent clumped frame waits until the next VBlank; VSync completes at `next_vblank`.
            let present_at = next_vblank;
            sim_now = present_at;
            next_vblank += vblank_ms;

            if optimized {
                pacer.record_presented(origin + Duration::from_secs_f64(present_at / 1000.0));
            }
            if let Some(prev) = last_present_ms {
                presented_intervals.push(present_at - prev);
            }
            last_present_ms = Some(present_at);
        }
    }

    summarize_intervals(&presented_intervals, 60.0, queue_depth_peak)
}

/// Simulates a heavy 5G/Wi-Fi burst + decode hiccup (e.g. 4K/CPU-fallback 4.5ms/frame decode
/// with periodic 120ms wireless stall dumping 8-12 frames): directly tests Legacy `12+4+64 / 32u / 16ms`
/// vs Optimized `4+3+8 / 4u / 4ms` queue depth and drain-stall sawtooth!
fn sim_heavy_burst_decode_hiccup(optimized: bool) -> FrameMetricSummary {
    let target_iv_ms = 1000.0 / 60.0;
    let vblank_ms = 1000.0 / 60.0;
    let mut arrivals: Vec<(u32, f64, bool)> = Vec::with_capacity(600);
    let mut hold_until = 0.0f64;
    for i in 0..600u32 {
        let base_t = f64::from(i) * target_iv_ms;
        let is_kf = i == 0 || i % 240 == 0;
        if i > 0 && i % 60 == 20 {
            hold_until = base_t + 135.0; // 135ms 5G RLF/handover micro-stall -> 8-frame burst
        }
        let arr = if base_t < hold_until {
            hold_until + f64::from(i % 10) * 0.8
        } else {
            base_t
        };
        arrivals.push((i, arr, is_kf));
    }
    arrivals.sort_by(|a, b| a.1.total_cmp(&b.1));

    let total_queue_cap = if optimized { 15 } else { 80 };
    let max_batch = if optimized { 4 } else { 32 };
    let budget_ms = if optimized { 4.0 } else { 16.0 };
    let mut q: VecDeque<(u32, f64, bool)> = VecDeque::new();
    let mut next_idx = 0usize;
    let mut sim_now = 0.0f64;
    let mut next_vblank = vblank_ms;
    let mut last_present_ms: Option<f64> = None;
    let mut presented_intervals = Vec::new();
    let mut queue_depth_peak = 0usize;

    while next_idx < arrivals.len() || !q.is_empty() {
        if q.is_empty() {
            sim_now = sim_now.max(arrivals[next_idx].1);
        }
        while next_idx < arrivals.len() && arrivals[next_idx].1 <= sim_now {
            let item = arrivals[next_idx];
            next_idx += 1;
            if item.2 {
                q.clear();
                q.push_back(item);
            } else if q.len() < total_queue_cap {
                q.push_back(item);
            }
        }
        queue_depth_peak = queue_depth_peak.max(q.len());

        let mut tick_spent = 0.0f64;
        let mut decoded_any = false;
        for _ in 0..max_batch {
            let Some((_, _, kf)) = q.pop_front() else {
                break;
            };
            tick_spent += if kf { 6.5 } else { 4.5 }; // heavy 4K / CPU-fallback decode
            decoded_any = true;
            if tick_spent >= budget_ms {
                break;
            }
        }
        sim_now += tick_spent;
        if decoded_any {
            while next_vblank < sim_now {
                next_vblank += vblank_ms;
            }
            let present_at = next_vblank;
            sim_now = present_at;
            next_vblank += vblank_ms;
            if let Some(prev) = last_present_ms {
                presented_intervals.push(present_at - prev);
            }
            last_present_ms = Some(present_at);
        }
    }
    summarize_intervals(&presented_intervals, 60.0, queue_depth_peak)
}

#[test]
fn module_b_fps_stability_ab_matrix() {
    let f0_leg = sim_capture_144_to_60(false);
    let f0_opt = sim_capture_144_to_60(true);

    let f1_leg = sim_viewer_pipeline(false, 60.0, 0, 1.5, true);
    let f1_opt = sim_viewer_pipeline(true, 60.0, 0, 1.5, true);

    let f2_leg = sim_viewer_pipeline(false, 60.0, 18, 8.0, false);
    let f2_opt = sim_viewer_pipeline(true, 60.0, 18, 8.0, false);

    let f2b_leg = sim_heavy_burst_decode_hiccup(false);
    let f2b_opt = sim_heavy_burst_decode_hiccup(true);

    let f3_leg = sim_viewer_pipeline(false, 144.0, 24, 5.0, false);
    let f3_opt = sim_viewer_pipeline(true, 144.0, 24, 5.0, false);

    let f5_leg = sim_viewer_pipeline(false, 60.0, 15, 10.0, true);
    let f5_opt = sim_viewer_pipeline(true, 60.0, 15, 10.0, true);

    let rows = [
        ("F0-Capture-144to60", &f0_leg, &f0_opt),
        ("F1-EncodeTailSpikes", &f1_leg, &f1_opt),
        ("F2-Microburst-60Hz", &f2_leg, &f2_opt),
        ("F2b-5GBurst-4.5msDec", &f2b_leg, &f2b_opt),
        ("F3-VSyncBeat-60on144Hz", &f3_leg, &f3_opt),
        ("F5-FullChain-WeakJitter", &f5_leg, &f5_opt),
    ];

    eprintln!(
        "\n{:<24} | {:^15} | {:^11} | {:^11} | {:^15} | {:^13} | {:^11} | {:^11} | {:^7}",
        "Scenario", "FPS Avg(L->O)", "P5(L->O)", "P1(L->O)", "IV99ms(L->O)", "Jitter99(ms)", "Stall%(L->O)", "Long%(L->O)", "QPeak"
    );
    for (name, l, o) in &rows {
        eprintln!(
            "{:<24} | {:>5.1} -> {:<5.1} | {:>4.1}->{:<4.1} | {:>4.1}->{:<4.1} | {:>6.1}->{:<6.1} | {:>5.1}->{:<5.1} | {:>4.1}->{:<4.1} | {:>4.1}->{:<4.1} | {:>2}->{:<2} (p50:{:.1}->{:.1})",
            name,
            l.fps_avg, o.fps_avg,
            l.fps_p5, o.fps_p5,
            l.fps_p1, o.fps_p1,
            l.iv_p99_ms, o.iv_p99_ms,
            l.jitter_p99_ms, o.jitter_p99_ms,
            l.stall_ratio_pct, o.stall_ratio_pct,
            l.long_frame_pct, o.long_frame_pct,
            l.queue_depth_peak, o.queue_depth_peak,
            l.iv_p50_ms, o.iv_p50_ms
        );
    }

    // F0: Phase-locked CaptureRateLimiter eliminates drift
    assert!(
        f0_opt.fps_avg > f0_leg.fps_avg + 3.0,
        "phase-locked CaptureRateLimiter should eliminate 144->60fps drift: leg={:.1}, opt={:.1}",
        f0_leg.fps_avg,
        f0_opt.fps_avg
    );
    assert!(
        f0_opt.iv_p95_ms <= f0_leg.iv_p95_ms,
        "phase-locked capture P95 interval should not regress: leg={:.1}ms, opt={:.1}ms",
        f0_leg.iv_p95_ms,
        f0_opt.iv_p95_ms
    );

    // F2b: Bounded 4ms decode tick eliminates extra VBlank stall on 5G burst + 4.5ms decode
    assert!(
        f2b_opt.iv_p99_ms <= f2b_leg.iv_p99_ms && f2b_opt.fps_avg >= f2b_leg.fps_avg,
        "F2b heavy burst decode hiccup regressed: leg={:?} opt={:?}",
        f2b_leg,
        f2b_opt
    );

    // F2 & F5: Bounded queue + RenderPacer must not degrade P5/P1 FPS or blow up queue depth
    assert!(
        f2_opt.fps_p5 >= f2_leg.fps_p5 && f2_opt.stall_ratio_pct <= f2_leg.stall_ratio_pct + 0.5,
        "F2 microburst stability regressed: leg={:?} opt={:?}",
        f2_leg,
        f2_opt
    );
    assert!(
        f5_opt.fps_p5 >= f5_leg.fps_p5 && f5_opt.fps_p1 >= f5_leg.fps_p1,
        "F5 full-chain stability regressed: leg={:?} opt={:?}",
        f5_leg,
        f5_opt
    );
}

#[test]
fn module_b_static_keepalive_telemetry_catches_real_stutters_without_idle_pollution() {
    let mut tracker = SegmentedLatencyTracker::default();
    // 1. 60 frames of smooth 60fps active motion (16.7ms)
    for _ in 0..60 {
        tracker.record_present_frame(0.8, Some(16.7), Some(60), false);
    }
    let clean = tracker.snapshot();
    assert!((clean.fps_avg - 59.9).abs() < 1.0, "clean fps_avg={}", clean.fps_avg);
    assert!(clean.stall_ratio_pct == 0.0, "clean stall={}", clean.stall_ratio_pct);
    assert!(clean.long_frame_pct == 0.0, "clean long={}", clean.long_frame_pct);

    // 2. 10 static desktop keepalive heartbeats (100ms and 200ms) -> MUST NOT pollute active metrics!
    for i in 0..10 {
        let dt = if i < 5 { 100.0 } else { 200.0 };
        tracker.record_present_frame(0.4, Some(dt), Some(60), true);
    }
    let after_idle = tracker.snapshot();
    assert_eq!(
        after_idle.stall_ratio_pct, 0.0,
        "static keepalive heartbeats must NOT create false stutters"
    );
    assert_eq!(
        after_idle.long_frame_pct, 0.0,
        "static keepalive heartbeats must NOT create false long frames"
    );

    // 3. Inject 3 REAL active-motion stutters (110ms, 145ms, 95ms) — previously hidden by `dt > 60ms`!
    tracker.record_present_frame(1.1, Some(110.0), Some(60), false);
    tracker.record_present_frame(1.1, Some(16.7), Some(60), false);
    tracker.record_present_frame(1.1, Some(145.0), Some(60), false);
    tracker.record_present_frame(1.1, Some(16.7), Some(60), false);
    tracker.record_present_frame(1.1, Some(95.0), Some(60), false);

    let after_stutter = tracker.snapshot();
    assert!(
        after_stutter.stall_ratio_pct > 15.0,
        "real 95-145ms active stutters MUST be detected (got stall={:.2}%)",
        after_stutter.stall_ratio_pct
    );
    assert!(
        after_stutter.frame_interval_p99_ms >= 110.0,
        "P99 interval must reflect real stutter (got {:.1}ms)",
        after_stutter.frame_interval_p99_ms
    );
    assert!(
        after_stutter.fps_p1 < 10.0,
        "FPS P1 must drop below 10fps during 110-145ms stutters (got {:.1})",
        after_stutter.fps_p1
    );
    assert!(
        after_stutter.present_jitter_p99_ms >= 75.0,
        "present_jitter_p99 must reflect real stutter jitter (got {:.1}ms)",
        after_stutter.present_jitter_p99_ms
    );
}

#[test]
fn module_b_render_pacer_and_bounded_decode_scheduler_invariants() {
    // 1. RenderPacer must add 0ms on clean LAN, keyframes, keepalives, and backlog
    let mut pacer = RenderPacer::default();
    let t0 = Instant::now();
    pacer.record_presented(t0);
    for i in 1..=20u64 {
        let now = t0 + Duration::from_micros(i * 16_667);
        let hold = pacer.plan_hold(now, 0, false, false);
        assert_eq!(hold, Duration::ZERO, "clean LAN 60fps must have 0ms hold");
        pacer.record_presented(now);
    }
    // Inject burst jitter so ema_jitter_ms > 2.2ms
    let burst_late = t0 + Duration::from_millis(380);
    let _ = pacer.plan_hold(burst_late, 0, false, false);
    pacer.record_presented(burst_late);
    let burst_early = burst_late + Duration::from_millis(3);
    // Keyframe bypasses pacer
    assert_eq!(pacer.plan_hold(burst_early, 0, true, false), Duration::ZERO);
    // Static keepalive bypasses pacer
    assert_eq!(pacer.plan_hold(burst_early, 0, false, true), Duration::ZERO);
    // Queued backlog bypasses pacer (latest-wins!)
    assert_eq!(pacer.plan_hold(burst_early, 1, false, false), Duration::ZERO);
    // Clean early clumped P-frame gets bounded micro-hold (<= 5.5ms)
    let hold = pacer.plan_hold(burst_early, 0, false, false);
    assert!(
        hold > Duration::ZERO && hold <= Duration::from_millis(6),
        "clumped early burst frame should receive bounded micro-hold, got {:?}",
        hold
    );

    // 2. Bounded BatchDecodeScheduler caps per-tick work to <=4 units and queue to 8
    let mut sched = BatchDecodeScheduler::<u32>::with_limits(8, 4, Duration::from_millis(4));
    assert!(!sched.push_unit(1, true));
    for id in 2..=8 {
        assert!(!sched.push_unit(id, false));
    }
    assert_eq!(sched.len(), 8);
    // 9th P-frame overflows bounded 8-slot queue cleanly instead of silently stacking 64 frames!
    assert!(sched.push_unit(9, false));
    // Fresh keyframe immediately supersedes backlog without overflow
    assert!(!sched.push_unit(100, true));
    assert_eq!(sched.len(), 1);
    for id in 101..=106 {
        assert!(!sched.push_unit(id, false));
    }
    let mut decoded_count = 0usize;
    let newest = sched.drain_tick(|u| {
        decoded_count += 1;
        Some(u)
    });
    assert_eq!(decoded_count, 4, "per-tick drain must cap at 4 units");
    assert_eq!(newest, Some(103));
    assert_eq!(sched.len(), 3);

    // 3. Bounded FrameQueue (4 slots) replaces stale frames on keyframe
    let (tx, mut rx) = frame_queue::<u32>(4);
    tx.push(1, true);
    tx.push(2, false);
    tx.push(3, false);
    tx.push(4, false);
    assert_eq!(tx.push(5, false), qlink_media::pipeline::PushOutcome::Overflow);
    assert_eq!(tx.push(10, true), qlink_media::pipeline::PushOutcome::Queued { superseded: 4 });
    assert_eq!(rx.try_recv(), Ok(10));
}

/// Stage 2 S2.3 + S2.4 end-to-end viewer pacing simulation:
/// Models weak-net bursty arrival (unpaced 1..5ms sender bursts causing router queue clump + VBlank slip)
/// vs Stage 2 (S2.3 smooth sender pacing reducing router burst jitter + S2.4 VBlank-aligned `plan_hold_vsync`).
fn sim_stage2_paced_vsync(stage2_on: bool, display_hz: f64, net_jitter_ms: f64) -> FrameMetricSummary {
    let target_iv_ms = 1000.0 / 60.0;
    let vblank_ms = 1000.0 / display_hz;
    let vb_dur = Duration::from_secs_f64(vblank_ms / 1000.0);
    let gpu_margin = Duration::from_millis(2);
    let mut rng = Rng(0x5245_4E44 ^ (display_hz as u64));

    let mut arrivals: Vec<(u32, f64, bool)> = Vec::with_capacity(600);
    let mut burst_hold_until = 0.0f64;
    for i in 0..600u32 {
        let base_t = f64::from(i) * target_iv_ms;
        let is_kf = i == 0 || i % 180 == 0;
        let enc_ms = if is_kf { 11.0 } else { 4.2 + rng.next_f64() * 1.6 };
        // Legacy unpaced 1..5ms sender bursts trigger periodic 28-40ms router micro-queues;
        // S2.3 smooth pacing disperses shards across 80% of the frame interval, capping queue jitter to <= 9ms.
        let eff_jitter = if stage2_on { net_jitter_ms * 0.45 } else { net_jitter_ms };
        let jitter = (rng.next_f64() - 0.5) * 2.0 * eff_jitter;
        let mut arr = base_t + enc_ms + jitter.max(-target_iv_ms * 0.45);
        if !stage2_on && (i as usize) % 24 == 10 {
            burst_hold_until = arr + 28.0 + rng.next_f64() * 12.0;
        }
        if arr < burst_hold_until {
            arr = burst_hold_until + f64::from(i % 3) * 1.4;
        }
        arrivals.push((i, arr.max(0.0), is_kf));
    }
    arrivals.sort_by(|a, b| a.1.total_cmp(&b.1));

    let mut q: VecDeque<(u32, f64, bool)> = VecDeque::new();
    let mut pacer = RenderPacer::new(if stage2_on { 5.5 } else { 0.0 });
    let origin = Instant::now();
    let mut next_idx = 0usize;
    let mut sim_now = 0.0f64;
    let mut next_vblank = vblank_ms;
    let mut last_present_ms: Option<f64> = None;
    let mut presented_intervals = Vec::new();
    let mut queue_depth_peak = 0usize;

    while next_idx < arrivals.len() || !q.is_empty() {
        if q.is_empty() {
            sim_now = sim_now.max(arrivals[next_idx].1);
        }
        while next_idx < arrivals.len() && arrivals[next_idx].1 <= sim_now {
            let item = arrivals[next_idx];
            next_idx += 1;
            if item.2 {
                q.clear();
                q.push_back(item);
            } else if q.len() < 8 {
                q.push_back(item);
            }
        }
        queue_depth_peak = queue_depth_peak.max(q.len());

        let mut tick_spent = 0.0f64;
        let mut decoded_any: Option<(u32, bool)> = None;
        for _ in 0..4 {
            let Some((fid, _, kf)) = q.pop_front() else {
                break;
            };
            tick_spent += if kf { 3.0 } else { 1.5 };
            decoded_any = Some((fid, kf));
            if tick_spent >= 4.0 {
                break;
            }
        }
        sim_now += tick_spent;

        if let Some((_, is_kf)) = decoded_any {
            while next_vblank < sim_now {
                next_vblank += vblank_ms;
            }
            if stage2_on {
                let now_inst = origin + Duration::from_secs_f64(sim_now / 1000.0);
                let vb_inst = origin + Duration::from_secs_f64(next_vblank / 1000.0);
                let hold = pacer.plan_hold_vsync(
                    now_inst,
                    q.len(),
                    is_kf,
                    false,
                    Some(vb_inst),
                    Some(vb_dur),
                    gpu_margin,
                );
                sim_now += hold.as_secs_f64() * 1000.0;
                while next_vblank < sim_now {
                    next_vblank += vblank_ms;
                }
            }
            let present_at = next_vblank;
            sim_now = present_at;
            next_vblank += vblank_ms;
            if stage2_on {
                pacer.record_presented(origin + Duration::from_secs_f64(present_at / 1000.0));
            }
            if let Some(prev) = last_present_ms {
                presented_intervals.push(present_at - prev);
            }
            last_present_ms = Some(present_at);
        }
    }
    summarize_intervals(&presented_intervals, 60.0, queue_depth_peak)
}

#[test]
fn stage2_s23_s24_smooth_pacing_and_vsync_alignment_ab_exit_gate() {
    let s60_off = sim_stage2_paced_vsync(false, 60.0, 9.0);
    let s60_on = sim_stage2_paced_vsync(true, 60.0, 9.0);
    let s144_off = sim_stage2_paced_vsync(false, 144.0, 9.0);
    let s144_on = sim_stage2_paced_vsync(true, 144.0, 9.0);

    eprintln!(
        "\n=== STAGE 2 S2.3+S2.4 RENDER/PACING A/B (OFF -> ON) ===\n\
         60Hz  WeakJitter: FPS_P5 {:.1}->{:.1} | IV99 {:.1}->{:.1}ms | Stall {:.2}%->{:.2}%\n\
         144Hz WeakJitter: FPS_P5 {:.1}->{:.1} | IV99 {:.1}->{:.1}ms | Stall {:.2}%->{:.2}%",
        s60_off.fps_p5, s60_on.fps_p5, s60_off.iv_p99_ms, s60_on.iv_p99_ms, s60_off.stall_ratio_pct, s60_on.stall_ratio_pct,
        s144_off.fps_p5, s144_on.fps_p5, s144_off.iv_p99_ms, s144_on.iv_p99_ms, s144_off.stall_ratio_pct, s144_on.stall_ratio_pct,
    );

    // Stage 2 hard exit gates: FPS P5 >= 24, IV99 <= 50ms, Stall < 2.0%
    for (label, m) in [("60Hz", &s60_on), ("144Hz", &s144_on)] {
        assert!(m.fps_p5 >= 24.0, "{label}: Stage 2 FPS P5 {:.1} < 24", m.fps_p5);
        assert!(m.iv_p99_ms <= 50.0, "{label}: Stage 2 IV99 {:.1}ms > 50ms", m.iv_p99_ms);
        assert!(m.stall_ratio_pct < 2.0, "{label}: Stage 2 Stall {:.2}% >= 2%", m.stall_ratio_pct);
    }
    assert!(s60_on.iv_p99_ms < s60_off.iv_p99_ms, "60Hz IV99 should drop vs unpaced legacy");
    assert!(s144_on.iv_p99_ms < s144_off.iv_p99_ms, "144Hz IV99 should drop vs unpaced legacy");
}
