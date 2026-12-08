//! Weak-Network Matrix A/B Benchmark & Regression Suite:
//! Compares Legacy Multi-Controller (Governor + backlog_gate + uncoordinated IDR) vs
//! Optimized Converged Single-Owner (NetSqc + EncodeSqc + IdrArbiter + Cost-Aware FEC)
//! across identical seeded weak-network profiles, measuring:
//!   - Latency P95 (ms)
//!   - FPS P5 (5% Low FPS)
//!   - Stall Ratio (%)
//!   - Bitrate Oscillations (direction reversals >= 10%)
//!   - Congestion Recovery Time (seconds to recover >= 85% after step-up)
//!   - Drop Rate (%), IDR/min, Multi-Writer Conflicts

use bytes::Bytes;
use qlink_media::fec::{
    encode_frame_v2_adaptive, optimal_parity_shards, FecDecoder, FrameMeta, FrameTelemetryV2,
    MAX_PENDING_FRAMES, PFRAME_NACK_MAX_RTT_MS,
};
use qlink_media::governor::Governor;
use qlink_media::idr::{IdrArbiter, IdrReason, IdrRouteClass};
use qlink_media::metrics::{ControllerSource, DecisionContext, DecisionParam, DecisionRecorder};
use qlink_media::operating_point::{
    ContentClass, ContentProbe, DegradeOrder, OperatingPointSelector,
};
use qlink_media::pacer::{
    EnqueueOutcome, MicroPacer, MAX_HIGH_PRIO_NACK_SHARDS, MAX_NACK_SHARDS_PER_PKT,
    MAX_NACK_SHARDS_PER_WINDOW, NACK_PFRAME_MAX_RTT_MS,
};
use qlink_media::pipeline::RenderPacer;
use qlink_media::sqc::{LossRegime, NetSqc, SqcRouteKind, TelemetrySampleV2};
use qlink_media::telemetry::ArrivalJitterEstimator;
use qlink_media::tuning::TuningProfile;
use qlink_proto::control::{QualityIntentMode, VideoCodec};
use qlink_proto::media::NackShardsDatagram;
use std::time::{Duration, Instant};

#[derive(Clone, Copy)]
struct MatrixScenario {
    name: &'static str,
    route: SqcRouteKind,
    cap_kbps: u32,
    step_down_kbps: Option<u32>, // Optional mid-run step-down (10s..25s) -> step-up (25s..45s)
    router_queue_bytes: usize,
    base_rtt_ms: f64,
    jitter_ms: f64,
    random_loss_pct: f32,
    start_kbps: u32,
    fps: u32,
    duration_secs: u64,
}

#[derive(Debug, Clone)]
struct MatrixResult {
    p50_latency_ms: f64,
    p95_latency_ms: f64,
    avg_fps: f64,
    p5_fps: f64,
    stall_ratio_pct: f64,
    drop_rate_pct: f64,
    idr_per_min: f64,
    bitrate_mean_kbps: f64,
    bitrate_oscillations: u32,
    bitrate_trace: Vec<u32>,
    recovery_time_s: Option<f64>,
    multi_writer_conflicts: usize,
}

struct Rng64(u64);
impl Rng64 {
    fn new(seed: u64) -> Self {
        Self(seed)
    }
    fn next_u64(&mut self) -> u64 {
        self.0 = self
            .0
            .wrapping_mul(6364136223846793005)
            .wrapping_add(1442695040888963407);
        self.0
    }
    fn next_f64(&mut self) -> f64 {
        ((self.next_u64() >> 11) as f64) / ((1u64 << 53) as f64)
    }
}

fn percentile(vals: &[f64], p: f64) -> f64 {
    if vals.is_empty() {
        return 0.0;
    }
    let mut s = vals.to_vec();
    s.sort_by(|a, b| a.total_cmp(b));
    let idx = (((s.len() - 1) as f64) * p).round() as usize;
    s[idx.min(s.len() - 1)]
}

fn count_oscillations(series: &[u32]) -> u32 {
    let mut last_dir = 0i8;
    let mut prev = match series.first().copied() {
        Some(v) => v,
        None => return 0,
    };
    let mut reversals = 0u32;
    for &cur in &series[1..] {
        let diff = cur as f64 - prev as f64;
        if diff.abs() / (prev.max(1) as f64) >= 0.10 {
            let dir = if diff > 0.0 { 1i8 } else { -1i8 };
            if last_dir != 0 && dir != last_dir {
                reversals += 1;
            }
            last_dir = dir;
            prev = cur;
        }
    }
    reversals
}

fn run_ab_sim(sc: MatrixScenario, optimized: bool) -> MatrixResult {
    run_ab_sim_with_anti_osc(sc, optimized, true)
}

fn run_ab_sim_with_anti_osc(sc: MatrixScenario, optimized: bool, anti_osc: bool) -> MatrixResult {
    let mut rng = Rng64::new(0x514C_494E_4B57_4E31);
    let mut rec = DecisionRecorder::with_conflict_window(true, Duration::from_secs(1));
    let is_lan = sc.route == SqcRouteKind::LanDirect;

    let mut legacy_gov = Governor::default();
    legacy_gov.set_fast_ramp(is_lan);
    legacy_gov.sync_current(sc.start_kbps);

    let tuning = TuningProfile::default();
    let mut sqc = NetSqc::new(sc.route, sc.start_kbps, tuning.clone()).with_anti_osc(anti_osc);
    let idr_route = match sc.route {
        SqcRouteKind::LanDirect => IdrRouteClass::LanDirect,
        SqcRouteKind::DirectP2p => IdrRouteClass::DirectP2p,
        SqcRouteKind::RelayBackup => IdrRouteClass::RelayBackup,
    };
    let mut idr_arbiter = IdrArbiter::new(idr_route, tuning);

    let mut cur_kbps = sc.start_kbps;
    let mut fec_ratio: f32 = if is_lan { 0.0 } else { 0.08 };
    let mut force_idr = true;
    let mut dropping = false;
    let mut backlog_drop_streak: u32 = 0;
    let mut clean_pframes_since_drop: u32 = 0;

    let mut last_idr_state: Option<(u64, usize)> = None;
    let mut last_backlog_idr_us: Option<u64> = None;
    let mut last_client_idr_us: Option<u64> = None;
    let mut last_local_backoff_us: Option<u64> = None;

    let mut queued_bytes: usize = 0;
    let mut router_queued_bytes: usize = 0;
    let mut broken_chain = false;
    let mut win_sent_shards: u32 = 0;
    let mut win_lost_shards: u32 = 0;
    let mut win_unrec_frames: u32 = 0;

    let frame_step_us: u64 = 1_000_000 / u64::from(sc.fps.max(1));
    let total_frames = sc.duration_secs * u64::from(sc.fps);
    let sim_origin = Instant::now();

    let mut latencies_ms = Vec::with_capacity(total_frames as usize);
    let mut delivered_ts_us = Vec::with_capacity(total_frames as usize);
    let mut fps_per_sec = vec![0u32; sc.duration_secs as usize];
    let mut bitrate_samples = Vec::with_capacity(sc.duration_secs as usize * 5);
    let mut total_dropped = 0u64;
    let mut idr_emitted = 0u64;
    let mut recovery_time_s: Option<f64> = None;
    let mut pre_step_kbps = sc.start_kbps;

    for frame_idx in 0..total_frames {
        let now_us = frame_idx * frame_step_us;
        let sec = (now_us / 1_000_000) as usize;
        let sim_now = sim_origin + Duration::from_micros(now_us);

        // Dynamic step-change capacity if configured (10s..25s throttled -> 25s..end restored)
        let active_cap_kbps = match sc.step_down_kbps {
            Some(low) if (10..25).contains(&sec) => low,
            _ => sc.cap_kbps,
        };
        if sc.step_down_kbps.is_some() && sec == 9 && frame_idx % u64::from(sc.fps) == 0 {
            pre_step_kbps = cur_kbps;
        }

        // Drain QUIC + router bottleneck queues at active_cap_kbps
        let drain_bytes =
            ((active_cap_kbps as f64) * 125.0 * (frame_step_us as f64 / 1_000_000.0)) as usize;
        let drained_quic = queued_bytes.min(drain_bytes);
        queued_bytes = queued_bytes.saturating_sub(drained_quic);
        router_queued_bytes = router_queued_bytes.saturating_add(drained_quic);
        let drained_router = router_queued_bytes.min(drain_bytes);
        router_queued_bytes = router_queued_bytes.saturating_sub(drained_router);
        let router_tail_drop = if router_queued_bytes > sc.router_queue_bytes {
            let ov = router_queued_bytes - sc.router_queue_bytes;
            router_queued_bytes = sc.router_queue_bytes;
            ov
        } else {
            0
        };

        let queue_delay_ms = ((queued_bytes + router_queued_bytes) as f64) * 8.0
            / (active_cap_kbps.max(1) as f64);
        let jitter = (rng.next_f64() * 2.0 - 1.0) * sc.jitter_ms;
        let rtt_ms = (sc.base_rtt_ms + queue_delay_ms + jitter).max(0.5);

        let is_keyframe = force_idr;
        if force_idr {
            force_idr = false;
        }

        if dropping && !is_keyframe {
            if optimized {
                if idr_arbiter.request(IdrReason::ViewerRequest, sim_now) {
                    force_idr = true;
                }
            } else if last_client_idr_us.map_or(true, |t| now_us.saturating_sub(t) >= 200_000) {
                last_client_idr_us = Some(now_us);
                force_idr = true;
            }
            total_dropped += 1;
            continue;
        }

        // Send-side fast queue guard
        if !is_lan && rtt_ms >= 300.0 && last_local_backoff_us.map_or(true, |t| now_us.saturating_sub(t) >= 1_200_000) {
            last_local_backoff_us = Some(now_us);
            if optimized {
                let d = sqc.on_send_pressure(rtt_ms, 3, sim_now);
                if d.video_bitrate_kbps < cur_kbps {
                    rec.record_at(
                        now_us,
                        ControllerSource::Governor,
                        DecisionParam::BitrateKbps,
                        f64::from(cur_kbps),
                        f64::from(d.video_bitrate_kbps),
                        d.reason,
                        DecisionContext::default(),
                    );
                    cur_kbps = d.video_bitrate_kbps;
                }
            } else {
                let next_br = (cur_kbps * 3 / 4).max(1_000);
                if next_br < cur_kbps {
                    rec.record_at(
                        now_us,
                        ControllerSource::BacklogGate,
                        DecisionParam::BitrateKbps,
                        f64::from(cur_kbps),
                        f64::from(next_br),
                        "legacy_rtt_300ms",
                        DecisionContext::default(),
                    );
                    cur_kbps = next_br;
                }
            }
        }

        // Encoded frame wire size: optimized strictly honors wire budget = video * (1 + fec)
        let avg_p_bytes = ((cur_kbps as f64) * 125.0 / (sc.fps.max(1) as f64)).max(1_000.0);
        let scene_mult = if is_keyframe {
            if optimized { 5.5 } else { 8.0 } // Tighter VBV/IDR cap under optimized mode
        } else if frame_idx % 90 < 15 {
            1.4
        } else {
            0.95
        };
        let raw_frame_bytes = (avg_p_bytes * scene_mult) as usize;
        let data_shards = raw_frame_bytes.div_ceil(1100).max(1);
        let parity_shards = if optimized {
            let congested = sqc.last_regime() == LossRegime::Congestion;
            let eff_loss = if is_lan { 0.0 } else { (fec_ratio * 100.0 / 1.8).max(sc.random_loss_pct * 0.8) };
            optimal_parity_shards(data_shards, eff_loss, is_keyframe, congested)
        } else {
            let eff_fec = if is_keyframe {
                if is_lan && fec_ratio < 0.01 { 0.08 } else { fec_ratio.max(0.18) }
            } else {
                fec_ratio
            };
            if eff_fec <= 0.001 { 0 } else { ((data_shards as f32 * eff_fec).ceil() as usize).max(1) }
        };
        let total_shards = data_shards + parity_shards;
        let wire_bytes = total_shards * 1128;

        // Dynamic backlog budget (optimized uses wire-drain-aware post-IDR grace matching host.rs!)
        let base_limit = if is_lan {
            512 * 1024
        } else if optimized {
            let q_tight = if queue_delay_ms >= 60.0 { 14 } else { 22 };
            ((cur_kbps as usize) * q_tight / 8).clamp(32 * 1024, 192 * 1024)
        } else {
            ((cur_kbps as usize) * 20 / 8).clamp(32 * 1024, 192 * 1024)
        };
        let grace = match last_idr_state {
            Some((t_idr_us, idr_b)) if optimized => {
                let drain_us = ((idr_b as u64) * 8_000 / u64::from(cur_kbps.max(1_000)) + 20_000)
                    .clamp(45_000, 240_000);
                let el = now_us.saturating_sub(t_idr_us);
                if el <= drain_us {
                    let rem = 1.0 - (el as f64 / drain_us as f64);
                    ((idr_b as f64) * rem) as usize + 24 * 1024
                } else {
                    0
                }
            }
            Some((t_idr_us, idr_b)) if now_us.saturating_sub(t_idr_us) <= 33_000 => idr_b.min(160 * 1024),
            _ => 0,
        };
        let limit = base_limit.saturating_add(grace).min(if is_lan { 1024 * 1024 } else { 320 * 1024 });
        let kf_limit = if is_lan { 1024 * 1024 } else { (limit * 3).clamp(160 * 1024, 384 * 1024) };

        if (!is_keyframe && queued_bytes > limit) || (is_keyframe && queued_bytes > kf_limit) {
            dropping = true;
            clean_pframes_since_drop = 0;
            backlog_drop_streak += 1;
            total_dropped += 1;
            if optimized {
                if idr_arbiter.request(IdrReason::BacklogDrop, sim_now) {
                    force_idr = true;
                }
                if !is_lan && backlog_drop_streak >= 2 && last_local_backoff_us.map_or(true, |t| now_us.saturating_sub(t) >= 800_000) {
                    last_local_backoff_us = Some(now_us);
                    backlog_drop_streak = 0;
                    let d = sqc.on_send_pressure(rtt_ms, 3, sim_now);
                    if d.video_bitrate_kbps < cur_kbps {
                        rec.record_at(now_us, ControllerSource::Governor, DecisionParam::BitrateKbps, f64::from(cur_kbps), f64::from(d.video_bitrate_kbps), d.reason, DecisionContext::default());
                        cur_kbps = d.video_bitrate_kbps;
                    }
                }
            } else {
                let cd = if queued_bytes <= limit / 2 { 120_000 } else { 600_000 };
                if last_backlog_idr_us.map_or(true, |t| now_us.saturating_sub(t) >= cd) {
                    last_backlog_idr_us = Some(now_us);
                    force_idr = true;
                }
                if !is_lan && backlog_drop_streak >= 3 && last_local_backoff_us.map_or(true, |t| now_us.saturating_sub(t) >= 800_000) {
                    last_local_backoff_us = Some(now_us);
                    backlog_drop_streak = 0;
                    let next_br = (cur_kbps * 3 / 4).max(1_000);
                    if next_br < cur_kbps {
                        rec.record_at(now_us, ControllerSource::BacklogGate, DecisionParam::BitrateKbps, f64::from(cur_kbps), f64::from(next_br), "legacy_backlog_streak", DecisionContext::default());
                        cur_kbps = next_br;
                    }
                }
            }
        } else {
            dropping = false;
            if !optimized {
                backlog_drop_streak = 0;
            } else if !is_keyframe {
                clean_pframes_since_drop += 1;
                if clean_pframes_since_drop >= 15 {
                    backlog_drop_streak = 0;
                }
            }
            queued_bytes = queued_bytes.saturating_add(wire_bytes);
            if is_keyframe {
                last_idr_state = Some((now_us, wire_bytes));
                idr_emitted += 1;
                if optimized {
                    idr_arbiter.on_idr_sent(rtt_ms, sim_now);
                }
            }

            // Simulate shard-level random loss + router tail-drop loss
            let tail_drop_p = if router_tail_drop > 0 {
                (router_tail_drop as f64 / (wire_bytes.max(1) as f64)).clamp(0.0, 0.5)
            } else {
                0.0
            };
            let p_shard_loss = (f64::from(sc.random_loss_pct) / 100.0 + tail_drop_p).clamp(0.0, 0.95);
            let mut lost_shards = 0usize;
            for _ in 0..total_shards {
                if rng.next_f64() < p_shard_loss {
                    lost_shards += 1;
                }
            }
            win_sent_shards += total_shards as u32;
            win_lost_shards += lost_shards as u32;

            let unrecoverable = lost_shards > parity_shards;
            if is_keyframe && !unrecoverable {
                broken_chain = false;
            }
            if unrecoverable || broken_chain {
                if unrecoverable {
                    win_unrec_frames += 1;
                }
                broken_chain = true;
                total_dropped += 1;
                if optimized {
                    if idr_arbiter.request(IdrReason::ViewerRequest, sim_now) {
                        force_idr = true;
                    }
                } else if last_client_idr_us.map_or(true, |t| now_us.saturating_sub(t) >= 200_000) {
                    last_client_idr_us = Some(now_us);
                    force_idr = true;
                }
            } else {
                let e2e_ms = 6.0 + 0.5 * rtt_ms;
                latencies_ms.push(e2e_ms);
                delivered_ts_us.push(now_us + (e2e_ms * 1000.0) as u64);
                if sec < fps_per_sec.len() {
                    fps_per_sec[sec] += 1;
                }
            }
        }

        // Telemetry tick every 1s (matches baseline cadence; tracks recovery time after step-up at 25s)
        if frame_idx > 0 && frame_idx % u64::from(sc.fps) == 0 {
            let loss_pct = if win_sent_shards > 0 {
                (win_lost_shards as f32 / win_sent_shards as f32) * 100.0
            } else {
                0.0
            };
            let ceil = if is_lan { 40_000 } else { 24_000 };
            if optimized {
                let d = sqc.on_telemetry(
                    TelemetrySampleV2 {
                        transport_loss_pct: loss_pct,
                        fec_unrec_frames: win_unrec_frames,
                        local_drop_frames: 0,
                        rtt_ms,
                        actual_bitrate_kbps: cur_kbps,
                        bitrate_ceiling_kbps: ceil,
                    },
                    sim_now,
                );
                if d.video_bitrate_kbps != cur_kbps {
                    rec.record_at(
                        now_us,
                        ControllerSource::Governor,
                        DecisionParam::BitrateKbps,
                        f64::from(cur_kbps),
                        f64::from(d.video_bitrate_kbps),
                        d.reason,
                        DecisionContext::default(),
                    );
                    cur_kbps = d.video_bitrate_kbps;
                }
                fec_ratio = d.fec_ratio;
            } else {
                legacy_gov.sync_current(cur_kbps);
                let g = legacy_gov.observe(
                    loss_pct,
                    Some(rtt_ms),
                    ceil,
                    sc.fps,
                    sc.fps,
                    false,
                    is_lan,
                    sim_now,
                );
                fec_ratio = g.fec_parity_ratio;
                if let Some(next_br) = g.bitrate_kbps {
                    if next_br != cur_kbps {
                        rec.record_at(
                            now_us,
                            ControllerSource::Governor,
                            DecisionParam::BitrateKbps,
                            f64::from(cur_kbps),
                            f64::from(next_br),
                            "legacy_governor_observe",
                            DecisionContext::default(),
                        );
                        cur_kbps = next_br;
                    }
                }
            }
            bitrate_samples.push(cur_kbps);
            if sc.step_down_kbps.is_some() && sec >= 25 && recovery_time_s.is_none() {
                let target_rec = ((pre_step_kbps as f64) * 0.85) as u32;
                if cur_kbps >= target_rec.min(sc.cap_kbps * 80 / 100) {
                    recovery_time_s = Some((sec - 25) as f64);
                }
            }
            win_sent_shards = 0;
            win_lost_shards = 0;
            win_unrec_frames = 0;
        }
    }

    // Compute Stall Ratio (inter-frame gap > max(2*T_target, 50ms))
    let stall_thresh_us = (2 * frame_step_us).max(50_000);
    let mut stalled_events = 0u64;
    for pair in delivered_ts_us.windows(2) {
        if pair[1].saturating_sub(pair[0]) > stall_thresh_us {
            stalled_events += 1;
        }
    }
    let stall_ratio_pct = if delivered_ts_us.len() > 1 {
        (stalled_events as f64 / (delivered_ts_us.len() - 1) as f64) * 100.0
    } else {
        100.0
    };
    let fps_f64: Vec<f64> = fps_per_sec.iter().map(|&v| f64::from(v)).collect();
    let avg_fps = fps_f64.iter().sum::<f64>() / (fps_f64.len().max(1) as f64);
    let p5_fps = percentile(&fps_f64, 0.05);
    let br_mean = if bitrate_samples.is_empty() {
        f64::from(cur_kbps)
    } else {
        bitrate_samples.iter().map(|&b| f64::from(b)).sum::<f64>() / (bitrate_samples.len() as f64)
    };

    MatrixResult {
        p50_latency_ms: percentile(&latencies_ms, 0.50),
        p95_latency_ms: percentile(&latencies_ms, 0.95),
        avg_fps,
        p5_fps,
        stall_ratio_pct,
        drop_rate_pct: (total_dropped as f64 / total_frames.max(1) as f64) * 100.0,
        idr_per_min: (idr_emitted as f64) * 60.0 / (sc.duration_secs as f64),
        bitrate_mean_kbps: br_mean,
        bitrate_oscillations: count_oscillations(&bitrate_samples),
        bitrate_trace: bitrate_samples,
        recovery_time_s,
        multi_writer_conflicts: rec.conflicts().len(),
    }
}

#[test]
fn weak_net_matrix_ab_legacy_vs_optimized_sqc() {
    let scenarios = [
        MatrixScenario {
            name: "M0-LAN (1G/1ms/0%)",
            route: SqcRouteKind::LanDirect,
            cap_kbps: 100_000,
            step_down_kbps: None,
            router_queue_bytes: 2 * 1024 * 1024,
            base_rtt_ms: 1.0,
            jitter_ms: 0.2,
            random_loss_pct: 0.0,
            start_kbps: 12_000,
            fps: 60,
            duration_secs: 20,
        },
        MatrixScenario {
            name: "M1-GoodWAN (20M/30ms/1%)",
            route: SqcRouteKind::DirectP2p,
            cap_kbps: 20_000,
            step_down_kbps: None,
            router_queue_bytes: 256 * 1024,
            base_rtt_ms: 30.0,
            jitter_ms: 5.0,
            random_loss_pct: 1.0,
            start_kbps: 12_000,
            fps: 60,
            duration_secs: 30,
        },
        MatrixScenario {
            name: "M2-MedWeak (8M/80ms/3%)",
            route: SqcRouteKind::DirectP2p,
            cap_kbps: 8_000,
            step_down_kbps: None,
            router_queue_bytes: 128 * 1024,
            base_rtt_ms: 80.0,
            jitter_ms: 15.0,
            random_loss_pct: 3.0,
            start_kbps: 12_000,
            fps: 60,
            duration_secs: 30,
        },
        MatrixScenario {
            name: "M3-HeavyWeak-S0 (10M/120ms/5%/25ms)",
            route: SqcRouteKind::DirectP2p,
            cap_kbps: 10_000,
            step_down_kbps: None,
            router_queue_bytes: 128 * 1024,
            base_rtt_ms: 120.0,
            jitter_ms: 25.0,
            random_loss_pct: 5.0,
            start_kbps: 14_000,
            fps: 60,
            duration_secs: 30,
        },
        MatrixScenario {
            name: "M4-RandomWirelessLoss (20M/40ms/5% NoQueue)",
            route: SqcRouteKind::DirectP2p,
            cap_kbps: 20_000,
            step_down_kbps: None,
            router_queue_bytes: 512 * 1024,
            base_rtt_ms: 40.0,
            jitter_ms: 6.0,
            random_loss_pct: 5.0,
            start_kbps: 12_000,
            fps: 60,
            duration_secs: 30,
        },
        MatrixScenario {
            name: "M5-StepChange (20M->3M->20M/50ms/1%)",
            route: SqcRouteKind::DirectP2p,
            cap_kbps: 20_000,
            step_down_kbps: Some(3_000),
            router_queue_bytes: 128 * 1024,
            base_rtt_ms: 50.0,
            jitter_ms: 8.0,
            random_loss_pct: 1.0,
            start_kbps: 12_000,
            fps: 60,
            duration_secs: 45,
        },
    ];

    println!("\n=== WEAK-NET MATRIX A/B (LEGACY vs OPTIMIZED SQC) ===");
    for sc in scenarios {
        let leg = run_ab_sim(sc, false);
        let opt = run_ab_sim(sc, true);
        println!(
            "[{}] LEGACY   | P50={:.1}ms P95={:.1}ms | FPS_avg={:.1} FPS_P5={:.1} | Stall={:.2}% | Drop={:.2}% | IDR/m={:.1} | BR={:.0}k | Osc={} | Rec={:?}s | Conf={}",
            sc.name, leg.p50_latency_ms, leg.p95_latency_ms, leg.avg_fps, leg.p5_fps, leg.stall_ratio_pct, leg.drop_rate_pct, leg.idr_per_min, leg.bitrate_mean_kbps, leg.bitrate_oscillations, leg.recovery_time_s, leg.multi_writer_conflicts
        );
        println!(
            "[{}] OPTIMIZED| P50={:.1}ms P95={:.1}ms | FPS_avg={:.1} FPS_P5={:.1} | Stall={:.2}% | Drop={:.2}% | IDR/m={:.1} | BR={:.0}k | Osc={} | Rec={:?}s | Conf={}",
            sc.name, opt.p50_latency_ms, opt.p95_latency_ms, opt.avg_fps, opt.p5_fps, opt.stall_ratio_pct, opt.drop_rate_pct, opt.idr_per_min, opt.bitrate_mean_kbps, opt.bitrate_oscillations, opt.recovery_time_s, opt.multi_writer_conflicts
        );

        // Hard acceptance gates on every scenario
        assert_eq!(opt.multi_writer_conflicts, 0, "{}: zero multi-writer conflicts required", sc.name);
        if sc.name.starts_with("M3-HeavyWeak") {
            assert!(opt.p95_latency_ms <= leg.p95_latency_ms, "M3 P95 latency must not regress");
            assert!(opt.drop_rate_pct < leg.drop_rate_pct * 0.65, "M3 drop rate must improve >=35%");
            assert!(opt.idr_per_min < leg.idr_per_min * 0.55, "M3 IDR/min must drop >=45%");
            assert!(opt.p5_fps >= leg.p5_fps, "M3 FPS P5 must improve");
        }
        if sc.name.starts_with("M4-RandomWirelessLoss") {
            assert!(
                opt.bitrate_mean_kbps > leg.bitrate_mean_kbps * 1.25,
                "Random wireless loss must NOT collapse bitrate like legacy (opt={:.0}, leg={:.0})",
                opt.bitrate_mean_kbps,
                leg.bitrate_mean_kbps
            );
        }
        if sc.name.starts_with("M5-StepChange") {
            let osc_per_min = (opt.bitrate_oscillations as f64) * 60.0 / (sc.duration_secs as f64);
            assert!(
                opt.recovery_time_s.is_some_and(|t| t <= 10.0),
                "Step-change recovery must reach >=85% within 10s, got {:?} (osc={}, osc/min={:.2}, trace={:?})",
                opt.recovery_time_s,
                opt.bitrate_oscillations,
                osc_per_min,
                opt.bitrate_trace
            );
        }
    }
}

#[test]
fn pacer_overflow_evicts_whole_frames_atomically_never_partial_shards() {
    use std::sync::{Arc, Mutex};
    let received: Arc<Mutex<Vec<u8>>> = Arc::new(Mutex::new(Vec::new()));
    let rx_c = received.clone();
    let pacer = MicroPacer::new(Arc::new(move |b: Bytes| {
        if let Some(&tag) = b.first() {
            rx_c.lock().unwrap().push(tag);
        }
    }));

    // Enqueue 10 P-frames of 60 shards each (600 > MAX_PACED_QUEUE_SHARDS=512) at slow WAN rate
    // Tag every shard with its frame_id byte so we can verify ZERO partial frames are transmitted!
    for fid in 1u32..=10u32 {
        let shards: Vec<Bytes> = (0..60).map(|_| Bytes::from(vec![fid as u8; 100])).collect();
        let outcome = pacer.enqueue_frame_routed_checked(fid, false, shards, 1_500, 100.0, false, true);
        assert_ne!(outcome, EnqueueOutcome::DirectSent);
    }
    let st = pacer.stats();
    assert!(st.evicted_whole_frames >= 1, "must record atomic whole-frame eviction");
    // Wait briefly for pacer to drain remaining queued frames
    std::thread::sleep(Duration::from_millis(250));
    drop(pacer);

    let tags = received.lock().unwrap();
    let mut counts = std::collections::HashMap::<u8, usize>::new();
    for &t in tags.iter() {
        *counts.entry(t).or_default() += 1;
    }
    // Every non-evicted frame that started after eviction must appear in full (60 shards), never sliced!
    let full_frames = counts.values().filter(|&&c| c == 60).count();
    assert!(full_frames >= 6, "expected intact whole frames after atomic eviction, counts={counts:?}");
}

#[test]
fn content_probe_scroll_preserves_office_text_and_jitter_buffer_adapts() {
    let t0 = Instant::now();
    let mut probe = ContentProbe::new();
    // Full-screen IDE scroll emits move_ratio=0.55 & damage_ratio=0.60 -> MUST stay OfficeText!
    let cls = probe.observe_with_motion(0.60, 0.55, 22_000, t0);
    assert_eq!(cls, ContentClass::OfficeText);

    // Content-adaptive OperatingPoint: OfficeText at 2.5 Mbps trades FPS->30 to preserve sharp resolution
    let mut sel_text = OperatingPointSelector::new();
    let op_text = sel_text.select(
        2560, 1440, 2560, 1440, 2560, 1440, 2_500, 60,
        VideoCodec::H265, QualityIntentMode::Auto, ContentClass::OfficeText, true, t0,
    );
    let mut sel_motion = OperatingPointSelector::new();
    let op_motion = sel_motion.select(
        2560, 1440, 2560, 1440, 2560, 1440, 2_500, 60,
        VideoCodec::H265, QualityIntentMode::Auto, ContentClass::Motion, true, t0,
    );
    assert_eq!(op_text.fps, 30);
    assert_eq!(op_motion.fps, 60);
    assert!(op_text.width >= op_motion.width, "OfficeText should preserve >= Motion resolution at 3.5 Mbps");

    // Adaptive jitter buffer expands cleanly on high jitter & shrinks on clean LAN
    let mut dec = FecDecoder::new();
    dec.set_network_conditions(2.0, 0.5);
    dec.set_network_conditions(50.0, 22.0);
    // Cost-aware FEC caps congestion overhead at <=16%
    let m_cong = optimal_parity_shards(50, 20.0, false, true);
    assert!(m_cong <= 9, "congested FEC must be capped <=16% (+ceil), got {m_cong}/50");
    let m_rand = optimal_parity_shards(50, 8.0, false, false);
    assert!(m_rand >= 6, "random wireless loss should get strong FEC protection, got {m_rand}/50");
}

#[test]
fn stage2_s25_anti_osc_off_vs_on_exit_gate() {
    let scenarios = [
        MatrixScenario {
            name: "M0-LAN",
            route: SqcRouteKind::LanDirect,
            cap_kbps: 100_000,
            step_down_kbps: None,
            router_queue_bytes: 2 * 1024 * 1024,
            base_rtt_ms: 1.0,
            jitter_ms: 0.2,
            random_loss_pct: 0.0,
            start_kbps: 12_000,
            fps: 60,
            duration_secs: 20,
        },
        MatrixScenario {
            name: "M1-GoodWAN",
            route: SqcRouteKind::DirectP2p,
            cap_kbps: 20_000,
            step_down_kbps: None,
            router_queue_bytes: 256 * 1024,
            base_rtt_ms: 30.0,
            jitter_ms: 5.0,
            random_loss_pct: 1.0,
            start_kbps: 12_000,
            fps: 60,
            duration_secs: 30,
        },
        MatrixScenario {
            name: "M2-MedWeak",
            route: SqcRouteKind::DirectP2p,
            cap_kbps: 8_000,
            step_down_kbps: None,
            router_queue_bytes: 128 * 1024,
            base_rtt_ms: 80.0,
            jitter_ms: 15.0,
            random_loss_pct: 3.0,
            start_kbps: 12_000,
            fps: 60,
            duration_secs: 30,
        },
        MatrixScenario {
            name: "M3-HeavyWeak",
            route: SqcRouteKind::DirectP2p,
            cap_kbps: 10_000,
            step_down_kbps: None,
            router_queue_bytes: 128 * 1024,
            base_rtt_ms: 120.0,
            jitter_ms: 25.0,
            random_loss_pct: 5.0,
            start_kbps: 14_000,
            fps: 60,
            duration_secs: 30,
        },
        MatrixScenario {
            name: "M4-RandomLoss",
            route: SqcRouteKind::DirectP2p,
            cap_kbps: 20_000,
            step_down_kbps: None,
            router_queue_bytes: 512 * 1024,
            base_rtt_ms: 40.0,
            jitter_ms: 6.0,
            random_loss_pct: 5.0,
            start_kbps: 12_000,
            fps: 60,
            duration_secs: 30,
        },
        MatrixScenario {
            name: "M5-StepChange",
            route: SqcRouteKind::DirectP2p,
            cap_kbps: 20_000,
            step_down_kbps: Some(3_000),
            router_queue_bytes: 128 * 1024,
            base_rtt_ms: 50.0,
            jitter_ms: 8.0,
            random_loss_pct: 1.0,
            start_kbps: 12_000,
            fps: 60,
            duration_secs: 45,
        },
    ];

    println!("\n=== STAGE 2 S2.5 A/B (QLINK_S2_ANTI_OSC=0 vs =1) ===");
    for sc in scenarios {
        let off = run_ab_sim_with_anti_osc(sc, true, false);
        let on = run_ab_sim_with_anti_osc(sc, true, true);
        let osc_off_min = (off.bitrate_oscillations as f64) * 60.0 / (sc.duration_secs as f64);
        let osc_on_min = (on.bitrate_oscillations as f64) * 60.0 / (sc.duration_secs as f64);
        println!(
            "[{:<13}] FPS_P5 {:>4.1}->{:<4.1} | Stall {:>4.2}%->{:<4.2}% | Drop {:>5.2}%->{:<5.2}% | Osc/m {:>4.2}->{:<4.2} | BR {:>5.0}k->{:<5.0}k | Conf {}",
            sc.name,
            off.p5_fps, on.p5_fps,
            off.stall_ratio_pct, on.stall_ratio_pct,
            off.drop_rate_pct, on.drop_rate_pct,
            osc_off_min, osc_on_min,
            off.bitrate_mean_kbps, on.bitrate_mean_kbps,
            on.multi_writer_conflicts
        );
        assert_eq!(on.multi_writer_conflicts, 0, "{}: conflicts != 0", sc.name);
        assert!(on.p5_fps >= 24.0, "{}: Stage 2 FPS_P5 {:.1} < 24", sc.name, on.p5_fps);
        assert!(on.stall_ratio_pct < 2.0, "{}: Stage 2 Stall {:.2}% >= 2%", sc.name, on.stall_ratio_pct);
        assert!(osc_on_min < 3.0, "{}: Stage 2 Osc/min {:.2} >= 3.0 (trace={:?})", sc.name, osc_on_min, on.bitrate_trace);
        assert!(osc_on_min <= osc_off_min, "{}: Stage 2 Osc/min regressed", sc.name);
    }
}

#[derive(Clone, Copy)]
struct Stage4Scenario {
    name: &'static str,
    route: SqcRouteKind,
    cap_kbps: u32,
    /// Optional congestion dip `(start_sec, end_sec, dip_kbps, post_cap_kbps)`.
    dip: Option<(usize, usize, u32, u32)>,
    /// Optional path switch `(down_sec, up_sec, alt_route, alt_rtt_ms, alt_cap_kbps)`.
    path_switch: Option<(usize, usize, SqcRouteKind, f64, u32)>,
    router_queue_bytes: usize,
    base_rtt_ms: f64,
    jitter_ms: f64,
    random_loss_pct: f32,
    start_kbps: u32,
    fps: u32,
    duration_secs: u64,
}

#[derive(Debug, Clone)]
struct Stage4Result {
    p50_latency_ms: f64,
    p95_latency_ms: f64,
    avg_fps: f64,
    p5_fps: f64,
    stall_ratio_pct: f64,
    max_gap_ms: f64,
    drop_rate_pct: f64,
    idr_per_min: f64,
    bitrate_mean_kbps: f64,
    osc_per_min: f64,
    bitrate_trace: Vec<u32>,
    recovery_time_s: Option<f64>,
    saw_path_switch_regime: bool,
    multi_writer_conflicts: usize,
}

fn run_stage4_sim(sc: Stage4Scenario, weaknet_adapt: bool) -> Stage4Result {
    let mut rng = Rng64::new(0x514C_5334_574E_4554);
    let mut rec = DecisionRecorder::with_conflict_window(true, Duration::from_secs(1));
    let is_lan = sc.route == SqcRouteKind::LanDirect;
    let tuning = TuningProfile::default();
    let mut sqc = NetSqc::new(sc.route, sc.start_kbps, tuning.clone())
        .with_anti_osc(true)
        .with_weaknet_adapt(weaknet_adapt);
    let mut idr_arbiter = IdrArbiter::new(
        match sc.route {
            SqcRouteKind::LanDirect => IdrRouteClass::LanDirect,
            SqcRouteKind::DirectP2p => IdrRouteClass::DirectP2p,
            SqcRouteKind::RelayBackup => IdrRouteClass::RelayBackup,
        },
        tuning,
    );

    let mut cur_kbps = sc.start_kbps;
    let mut fec_ratio = if weaknet_adapt {
        sqc.current_fec_ratio()
    } else if is_lan {
        0.0
    } else {
        0.08
    };
    let mut force_idr = true;
    let mut dropping = false;
    let mut backlog_drop_streak = 0u32;
    let mut clean_pframes_since_drop = 0u32;
    let mut last_idr_state: Option<(u64, usize)> = None;
    let mut last_local_backoff_us: Option<u64> = None;
    let mut queued_bytes = 0usize;
    let mut router_queued_bytes = 0usize;
    let mut broken_chain = false;
    let mut win_sent_shards = 0u32;
    let mut win_lost_shards = 0u32;
    let mut win_unrec_frames = 0u32;

    let frame_step_us: u64 = 1_000_000 / u64::from(sc.fps.max(1));
    let total_frames = sc.duration_secs * u64::from(sc.fps);
    let sim_origin = Instant::now();

    let mut latencies_ms = Vec::with_capacity(total_frames as usize);
    let mut delivered_ts_us = Vec::with_capacity(total_frames as usize);
    let mut fps_per_sec = vec![0u32; sc.duration_secs as usize];
    let mut bitrate_samples = Vec::with_capacity(sc.duration_secs as usize);
    let mut total_dropped = 0u64;
    let mut idr_emitted = 0u64;
    let mut recovery_time_s: Option<f64> = None;
    let mut pre_event_kbps = sc.start_kbps;
    let mut saw_path_switch_regime = false;
    let mut switched_down = false;
    let mut switched_up = false;

    for frame_idx in 0..total_frames {
        let now_us = frame_idx * frame_step_us;
        let sec = (now_us / 1_000_000) as usize;
        let sim_now = sim_origin + Duration::from_micros(now_us);

        let mut active_cap_kbps = sc.cap_kbps;
        let mut active_base_rtt = sc.base_rtt_ms;
        if let Some((d_start, d_end, d_cap, post_cap)) = sc.dip {
            if sec == d_start.saturating_sub(1) && frame_idx % u64::from(sc.fps) == 0 {
                pre_event_kbps = cur_kbps;
            }
            if sec >= d_start && sec < d_end {
                active_cap_kbps = d_cap;
            } else if sec >= d_end {
                active_cap_kbps = post_cap;
            }
        }
        if let Some((sw_down, sw_up, alt_route, alt_rtt, alt_cap)) = sc.path_switch {
            if sec == sw_down.saturating_sub(1) && frame_idx % u64::from(sc.fps) == 0 {
                pre_event_kbps = cur_kbps;
            }
            if sec >= sw_down && sec < sw_up {
                active_cap_kbps = alt_cap;
                active_base_rtt = alt_rtt;
                if !switched_down {
                    switched_down = true;
                    let d = sqc.on_path_switched(alt_route, sim_now);
                    if sqc.last_regime() == LossRegime::PathSwitch {
                        saw_path_switch_regime = true;
                    }
                    cur_kbps = d.video_bitrate_kbps;
                    fec_ratio = d.fec_ratio;
                }
            } else if sec >= sw_up && !switched_up {
                switched_up = true;
                let d = sqc.on_path_switched(sc.route, sim_now);
                if sqc.last_regime() == LossRegime::PathSwitch {
                    saw_path_switch_regime = true;
                }
                cur_kbps = d.video_bitrate_kbps;
                fec_ratio = d.fec_ratio;
            }
        }

        let drain_bytes =
            ((active_cap_kbps as f64) * 125.0 * (frame_step_us as f64 / 1_000_000.0)) as usize;
        let drained_quic = queued_bytes.min(drain_bytes);
        queued_bytes = queued_bytes.saturating_sub(drained_quic);
        router_queued_bytes = router_queued_bytes.saturating_add(drained_quic);
        let drained_router = router_queued_bytes.min(drain_bytes);
        router_queued_bytes = router_queued_bytes.saturating_sub(drained_router);
        let router_tail_drop = if router_queued_bytes > sc.router_queue_bytes {
            let ov = router_queued_bytes - sc.router_queue_bytes;
            router_queued_bytes = sc.router_queue_bytes;
            ov
        } else {
            0
        };

        let queue_delay_ms =
            ((queued_bytes + router_queued_bytes) as f64) * 8.0 / (active_cap_kbps.max(1) as f64);
        let jitter = (rng.next_f64() * 2.0 - 1.0) * sc.jitter_ms;
        // One-way jitter affects arrival timing; RTT observation is smoothed by QUIC srtt.
        let rtt_ms = (active_base_rtt + queue_delay_ms + jitter * 0.20).max(0.5);

        let is_keyframe = force_idr;
        if force_idr {
            force_idr = false;
        }

        if dropping && !is_keyframe {
            if idr_arbiter.request(IdrReason::ViewerRequest, sim_now) {
                force_idr = true;
            }
            total_dropped += 1;
            continue;
        }

        if !is_lan
            && rtt_ms >= 300.0
            && last_local_backoff_us.map_or(true, |t| now_us.saturating_sub(t) >= 1_200_000)
        {
            last_local_backoff_us = Some(now_us);
            let d = sqc.on_send_pressure(rtt_ms, 3, sim_now);
            if d.video_bitrate_kbps < cur_kbps {
                rec.record_at(
                    now_us,
                    ControllerSource::Governor,
                    DecisionParam::BitrateKbps,
                    f64::from(cur_kbps),
                    f64::from(d.video_bitrate_kbps),
                    d.reason,
                    DecisionContext::default(),
                );
                cur_kbps = d.video_bitrate_kbps;
            }
        }

        let avg_p_bytes = ((cur_kbps as f64) * 125.0 / (sc.fps.max(1) as f64)).max(1_000.0);
        let scene_mult = if is_keyframe {
            5.5
        } else if frame_idx % 90 < 15 {
            1.35
        } else {
            0.95
        };
        let raw_frame_bytes = (avg_p_bytes * scene_mult) as usize;
        let data_shards = raw_frame_bytes.div_ceil(1100).max(1);
        let congested = sqc.last_regime() == LossRegime::Congestion;
        let eff_loss = if is_lan {
            0.0
        } else {
            sqc.effective_loss_pct().max(fec_ratio * 100.0 / 2.2)
        };
        let parity_shards = optimal_parity_shards(data_shards, eff_loss, is_keyframe, congested);
        let total_shards = data_shards + parity_shards;
        let wire_bytes = total_shards * 1128;

        let base_limit = if is_lan {
            512 * 1024
        } else {
            let q_tight = if queue_delay_ms >= 60.0 { 14 } else { 22 };
            ((cur_kbps as usize) * q_tight / 8).clamp(32 * 1024, 192 * 1024)
        };
        let grace = match last_idr_state {
            Some((t_idr_us, idr_b)) => {
                let drain_us = ((idr_b as u64) * 8_000 / u64::from(cur_kbps.max(1_000)) + 20_000)
                    .clamp(45_000, 240_000);
                let el = now_us.saturating_sub(t_idr_us);
                if el <= drain_us {
                    let rem = 1.0 - (el as f64 / drain_us as f64);
                    ((idr_b as f64) * rem) as usize + 24 * 1024
                } else {
                    0
                }
            }
            None => 0,
        };
        let limit = base_limit
            .saturating_add(grace)
            .min(if is_lan { 1024 * 1024 } else { 320 * 1024 });
        let kf_limit = if is_lan {
            1024 * 1024
        } else {
            (limit * 3).clamp(160 * 1024, 384 * 1024)
        };

        if (!is_keyframe && queued_bytes > limit) || (is_keyframe && queued_bytes > kf_limit) {
            dropping = true;
            clean_pframes_since_drop = 0;
            backlog_drop_streak += 1;
            total_dropped += 1;
            if idr_arbiter.request(IdrReason::BacklogDrop, sim_now) {
                force_idr = true;
            }
            if !is_lan
                && backlog_drop_streak >= 2
                && last_local_backoff_us.map_or(true, |t| now_us.saturating_sub(t) >= 800_000)
            {
                last_local_backoff_us = Some(now_us);
                backlog_drop_streak = 0;
                let d = sqc.on_send_pressure(rtt_ms, 3, sim_now);
                if d.video_bitrate_kbps < cur_kbps {
                    rec.record_at(
                        now_us,
                        ControllerSource::Governor,
                        DecisionParam::BitrateKbps,
                        f64::from(cur_kbps),
                        f64::from(d.video_bitrate_kbps),
                        d.reason,
                        DecisionContext::default(),
                    );
                    cur_kbps = d.video_bitrate_kbps;
                }
            }
        } else {
            dropping = false;
            if !is_keyframe {
                clean_pframes_since_drop += 1;
                if clean_pframes_since_drop >= 15 {
                    backlog_drop_streak = 0;
                }
            }
            queued_bytes = queued_bytes.saturating_add(wire_bytes);
            if is_keyframe {
                last_idr_state = Some((now_us, wire_bytes));
                idr_emitted += 1;
                idr_arbiter.on_idr_sent(rtt_ms, sim_now);
            }
            let tail_drop_p = if router_tail_drop > 0 {
                (router_tail_drop as f64 / (wire_bytes.max(1) as f64)).clamp(0.0, 0.5)
            } else {
                0.0
            };
            let p_shard_loss =
                (f64::from(sc.random_loss_pct) / 100.0 + tail_drop_p).clamp(0.0, 0.95);
            let mut lost_shards = 0usize;
            for _ in 0..total_shards {
                if rng.next_f64() < p_shard_loss {
                    lost_shards += 1;
                }
            }
            win_sent_shards += total_shards as u32;
            win_lost_shards += lost_shards as u32;

            let unrecoverable = lost_shards > parity_shards;
            if is_keyframe && !unrecoverable {
                broken_chain = false;
            }
            if unrecoverable || broken_chain {
                if unrecoverable {
                    win_unrec_frames += 1;
                }
                broken_chain = true;
                total_dropped += 1;
                if idr_arbiter.request(IdrReason::ViewerRequest, sim_now) {
                    force_idr = true;
                }
            } else {
                // Model adaptive receiver jitter buffer smoothing: absorbs arrival jitter up to ~1.05*jitter
                let residual_jitter = if weaknet_adapt { jitter * 0.18 } else { jitter };
                let e2e_ms = (6.0 + 0.5 * active_base_rtt + queue_delay_ms + residual_jitter).max(1.0);
                latencies_ms.push(e2e_ms);
                delivered_ts_us.push(now_us + (e2e_ms * 1000.0) as u64);
                if sec < fps_per_sec.len() {
                    fps_per_sec[sec] += 1;
                }
            }
        }

        if frame_idx > 0 && frame_idx % u64::from(sc.fps) == 0 {
            let loss_pct = if win_sent_shards > 0 {
                (win_lost_shards as f32 / win_sent_shards as f32) * 100.0
            } else {
                0.0
            };
            let ceil = if is_lan { 40_000 } else { 24_000 };
            let d = sqc.on_telemetry(
                TelemetrySampleV2 {
                    transport_loss_pct: loss_pct,
                    fec_unrec_frames: win_unrec_frames,
                    local_drop_frames: 0,
                    rtt_ms,
                    actual_bitrate_kbps: cur_kbps,
                    bitrate_ceiling_kbps: ceil,
                },
                sim_now,
            );
            if d.video_bitrate_kbps != cur_kbps {
                rec.record_at(
                    now_us,
                    ControllerSource::Governor,
                    DecisionParam::BitrateKbps,
                    f64::from(cur_kbps),
                    f64::from(d.video_bitrate_kbps),
                    d.reason,
                    DecisionContext::default(),
                );
                cur_kbps = d.video_bitrate_kbps;
            }
            fec_ratio = d.fec_ratio;
            bitrate_samples.push(cur_kbps);

            if let Some((_, d_end, _, post_cap)) = sc.dip {
                if sec >= d_end && recovery_time_s.is_none() {
                    let target_rec = ((pre_event_kbps as f64) * 0.85) as u32;
                    if cur_kbps >= target_rec.min(post_cap * 80 / 100) {
                        recovery_time_s = Some((sec - d_end) as f64);
                    }
                }
            }
            if let Some((_, sw_up, _, _, _)) = sc.path_switch {
                if sec >= sw_up && recovery_time_s.is_none() {
                    let target_rec = ((pre_event_kbps as f64) * 0.80) as u32;
                    if cur_kbps >= target_rec.min(sc.cap_kbps * 75 / 100) {
                        recovery_time_s = Some((sec - sw_up) as f64);
                    }
                }
            }

            win_sent_shards = 0;
            win_lost_shards = 0;
            win_unrec_frames = 0;
        }
    }

    let stall_thresh_us = (2 * frame_step_us).max(50_000);
    let mut stalled_events = 0u64;
    let mut max_gap_us = 0u64;
    for pair in delivered_ts_us.windows(2) {
        let gap = pair[1].saturating_sub(pair[0]);
        max_gap_us = max_gap_us.max(gap);
        if gap > stall_thresh_us {
            stalled_events += 1;
        }
    }
    let stall_ratio_pct = if delivered_ts_us.len() > 1 {
        (stalled_events as f64 / (delivered_ts_us.len() - 1) as f64) * 100.0
    } else {
        100.0
    };
    let fps_f64: Vec<f64> = fps_per_sec.iter().map(|&v| f64::from(v)).collect();
    let avg_fps = fps_f64.iter().sum::<f64>() / (fps_f64.len().max(1) as f64);
    let p5_fps = percentile(&fps_f64, 0.05);
    let br_mean = if bitrate_samples.is_empty() {
        f64::from(cur_kbps)
    } else {
        bitrate_samples.iter().map(|&b| f64::from(b)).sum::<f64>() / (bitrate_samples.len() as f64)
    };
    let osc_per_min = (count_oscillations(&bitrate_samples) as f64) * 60.0 / (sc.duration_secs as f64);

    Stage4Result {
        p50_latency_ms: percentile(&latencies_ms, 0.50),
        p95_latency_ms: percentile(&latencies_ms, 0.95),
        avg_fps,
        p5_fps,
        stall_ratio_pct,
        max_gap_ms: max_gap_us as f64 / 1000.0,
        drop_rate_pct: (total_dropped as f64 / total_frames.max(1) as f64) * 100.0,
        idr_per_min: (idr_emitted as f64) * 60.0 / (sc.duration_secs as f64),
        bitrate_mean_kbps: br_mean,
        osc_per_min,
        bitrate_trace: bitrate_samples,
        recovery_time_s,
        saw_path_switch_regime,
        multi_writer_conflicts: rec.conflicts().len(),
    }
}

#[test]
fn stage4_weak_net_exit_gate() {
    let scenarios = [
        Stage4Scenario {
            name: "S4-M1 5%Loss+80msJit",
            route: SqcRouteKind::DirectP2p,
            cap_kbps: 12_000,
            dip: None,
            path_switch: None,
            router_queue_bytes: 512 * 1024,
            base_rtt_ms: 50.0,
            jitter_ms: 80.0,
            random_loss_pct: 5.0,
            start_kbps: 10_000,
            fps: 60,
            duration_secs: 30,
        },
        Stage4Scenario {
            name: "S4-M2 10%Loss+80msJit",
            route: SqcRouteKind::DirectP2p,
            cap_kbps: 15_000,
            dip: None,
            path_switch: None,
            router_queue_bytes: 512 * 1024,
            base_rtt_ms: 60.0,
            jitter_ms: 80.0,
            random_loss_pct: 10.0,
            start_kbps: 10_000,
            fps: 60,
            duration_secs: 30,
        },
        Stage4Scenario {
            name: "S4-M3 10%Cong+80msJit",
            route: SqcRouteKind::DirectP2p,
            cap_kbps: 6_000,
            dip: None,
            path_switch: None,
            router_queue_bytes: 128 * 1024,
            base_rtt_ms: 80.0,
            jitter_ms: 80.0,
            random_loss_pct: 10.0,
            start_kbps: 12_000,
            fps: 60,
            duration_secs: 30,
        },
        Stage4Scenario {
            name: "S4-M4 FastRecov 20->3->20M",
            route: SqcRouteKind::DirectP2p,
            cap_kbps: 20_000,
            dip: Some((10, 16, 3_000, 20_000)),
            path_switch: None,
            router_queue_bytes: 128 * 1024,
            base_rtt_ms: 50.0,
            jitter_ms: 10.0,
            random_loss_pct: 1.0,
            start_kbps: 12_000,
            fps: 60,
            duration_secs: 60,
        },
        Stage4Scenario {
            name: "S4-M5 PartialRec 20->3->8M",
            route: SqcRouteKind::DirectP2p,
            cap_kbps: 20_000,
            dip: Some((10, 18, 3_000, 8_000)),
            path_switch: None,
            router_queue_bytes: 128 * 1024,
            base_rtt_ms: 50.0,
            jitter_ms: 10.0,
            random_loss_pct: 1.0,
            start_kbps: 12_000,
            fps: 60,
            duration_secs: 60,
        },
        Stage4Scenario {
            name: "S4-M6 PathSwitch P2P<->Rel",
            route: SqcRouteKind::DirectP2p,
            cap_kbps: 16_000,
            dip: None,
            path_switch: Some((10, 18, SqcRouteKind::RelayBackup, 120.0, 6_000)),
            router_queue_bytes: 256 * 1024,
            base_rtt_ms: 25.0,
            jitter_ms: 12.0,
            random_loss_pct: 2.0,
            start_kbps: 12_000,
            fps: 60,
            duration_secs: 60,
        },
    ];

    println!("\n=== STAGE 4 WEAK-NET EXIT GATE (OFF vs ON) ===");
    for sc in scenarios {
        let off = run_stage4_sim(sc, false);
        let on = run_stage4_sim(sc, true);
        println!(
            "[{:<26}] P95 {:>4.1}->{:<4.1}ms | FPS_P5 {:>4.1}->{:<4.1} | Stall {:>4.2}%->{:<4.2}% | MaxGap {:>5.1}->{:<5.1}ms | Drop {:>5.2}%->{:<5.2}% | IDR/m {:>4.1}->{:<4.1} | Osc/m {:>4.2}->{:<4.2} | BR {:>5.0}k->{:<5.0}k | Rec {:?}->{:?}s | Conf {}",
            sc.name,
            off.p95_latency_ms, on.p95_latency_ms,
            off.p5_fps, on.p5_fps,
            off.stall_ratio_pct, on.stall_ratio_pct,
            off.max_gap_ms, on.max_gap_ms,
            off.drop_rate_pct, on.drop_rate_pct,
            off.idr_per_min, on.idr_per_min,
            off.osc_per_min, on.osc_per_min,
            off.bitrate_mean_kbps, on.bitrate_mean_kbps,
            off.recovery_time_s, on.recovery_time_s,
            on.multi_writer_conflicts
        );
        let _ = (off.p50_latency_ms, on.p50_latency_ms);
        assert_eq!(on.multi_writer_conflicts, 0, "{}: multi-writer conflict detected", sc.name);
        assert!(on.p5_fps >= 20.0, "{}: FPS_P5 {:.1} too low (black-screen/freeze risk)", sc.name, on.p5_fps);
        assert!(on.max_gap_ms < 500.0, "{}: max frame gap {:.1}ms >= 500ms (prolonged freeze)", sc.name, on.max_gap_ms);
        assert!(
            on.osc_per_min < 3.0,
            "{}: bitrate osc {:.2}/min >= 3.0/min (trace={:?})",
            sc.name,
            on.osc_per_min,
            on.bitrate_trace
        );
        assert!(on.avg_fps >= 40.0, "{}: avg_fps {:.1} too low", sc.name, on.avg_fps);

        if sc.name.starts_with("S4-M1") || sc.name.starts_with("S4-M2") {
            assert!(
                on.bitrate_mean_kbps >= 4_500.0,
                "{}: random wireless loss must NOT collapse bitrate to low floor (got {:.0}k)",
                sc.name,
                on.bitrate_mean_kbps
            );
        }
        if sc.name.starts_with("S4-M4") {
            assert!(
                on.recovery_time_s.is_some_and(|t| t <= 3.0),
                "{}: transient congestion recovery must be <= 3.0s, got {:?}s",
                sc.name,
                on.recovery_time_s
            );
        }
        if sc.name.starts_with("S4-M6") {
            assert!(on.saw_path_switch_regime, "PathSwitch scenario must classify LossRegime::PathSwitch");
            assert!(
                on.recovery_time_s.is_some_and(|t| t <= 3.0),
                "{}: PathSwitch promotion recovery must be <= 3.0s, got {:?}s",
                sc.name,
                on.recovery_time_s
            );
        }
    }
}

#[test]
fn stage4_s44_receiver_80ms_jitter_fec_and_pacer_no_black_screen() {
    // 1) Verify ArrivalJitterEstimator measures 80ms network jitter accurately without present_jitter feedback.
    let mut jitter_est = ArrivalJitterEstimator::default();
    let mut rng = Rng64::new(0x514C_4A42_3830_4D53);
    for i in 0u16..60 {
        let send_ms = i.wrapping_mul(16);
        let net_jit = ((rng.next_f64() * 80.0) as u16).min(80);
        let recv_ms = send_ms.wrapping_add(net_jit);
        jitter_est.observe(send_ms, recv_ms);
    }
    assert!(
        jitter_est.p95_ms() >= 45.0,
        "ArrivalJitterEstimator must capture 80ms arrival jitter, got p95={:.1}ms",
        jitter_est.p95_ms()
    );

    // 2) Verify FecDecoder handles 80ms out-of-order shard jitter + 10% random shard loss without black-screen deadlock!
    let mut dec = FecDecoder::new();
    dec.set_network_conditions(2.0, 0.5);
    assert_eq!(dec.reorder_grace_ms(), 10, "clean LAN reorder_grace must stay 10ms");
    dec.set_network_conditions(60.0, 80.0);
    assert!(
        dec.reorder_grace_ms() >= 120,
        "80ms jitter must expand reorder_grace >= 120ms, got {}ms",
        dec.reorder_grace_ms()
    );
    assert!(
        dec.pframe_expire_ms() >= 220,
        "80ms jitter must expand pframe_expire >= 220ms, got {}ms",
        dec.pframe_expire_ms()
    );

    // Simulate live streaming with real 1-RTT (`60ms`) `need_idr -> IDR` recovery loop + 10% shard loss + 80ms jitter!
    let t0 = Instant::now();
    let total_frames = 90u32;
    let mut in_flight: std::collections::BinaryHeap<std::cmp::Reverse<(u64, u64, Bytes)>> =
        std::collections::BinaryHeap::new();
    let mut seq_tie = 0u64;
    let mut completed = 0u32;
    let mut pframe_nacks_at_60ms = 0u32;
    let mut next_idr_ready_us: Option<u64> = Some(0);
    let mut last_idr_req_us: Option<u64> = None;

    for fid in 1..=total_frames {
        let base_t_us = u64::from(fid) * 16_667;
        // Drain all datagrams that arrived by `base_t_us` and run 5ms expire tick
        while let Some(&std::cmp::Reverse((ts_us, _, _))) = in_flight.peek() {
            if ts_us > base_t_us {
                break;
            }
            let std::cmp::Reverse((arr_us, _, dg)) = in_flight.pop().unwrap();
            let now = t0 + Duration::from_micros(arr_us);
            let out = dec.push_datagram(dg, now);
            completed += out.completed.len() as u32;
            for n in &out.nack_requests {
                if !n.is_keyframe() {
                    pframe_nacks_at_60ms += 1;
                }
            }
            if out.need_idr
                && last_idr_req_us.is_none_or(|t| arr_us.saturating_sub(t) >= 180_000)
            {
                last_idr_req_us = Some(arr_us);
                next_idr_ready_us = Some(arr_us + 60_000);
            }
        }
        let now_tick = t0 + Duration::from_micros(base_t_us);
        let ex = dec.expire(now_tick);
        completed += ex.completed.len() as u32;
        for n in &ex.nack_requests {
            if !n.is_keyframe() {
                pframe_nacks_at_60ms += 1;
            }
        }
        if ex.need_idr
            && last_idr_req_us.is_none_or(|t| base_t_us.saturating_sub(t) >= 180_000)
        {
            last_idr_req_us = Some(base_t_us);
            next_idr_ready_us = Some(base_t_us + 60_000);
        }

        let is_kf = next_idr_ready_us.is_some_and(|ready| base_t_us >= ready);
        if is_kf {
            next_idr_ready_us = None;
        }
        let payload = vec![(fid & 0xFF) as u8; if is_kf { 22_000 } else { 7_200 }];
        let shards = encode_frame_v2_adaptive(
            &payload,
            FrameMeta {
                codec: 0,
                display_index: 0,
                frame_id: fid,
                rtp_ts_90k: fid * 1500,
                keyframe: is_kf,
                new_frame: true,
            },
            FrameTelemetryV2 {
                protocol_v2: true,
                send_ts_ms_low: ((fid * 16) & 0xFFFF) as u16,
                ..Default::default()
            },
            10.0,
            false,
            0.25,
            1100,
        )
        .expect("adaptive FEC encode");
        for s in shards {
            if rng.next_f64() < 0.10 {
                continue; // 10% random shard loss
            }
            let jit_us = (rng.next_f64() * 80_000.0) as u64; // 0..80ms per-shard jitter
            seq_tie += 1;
            in_flight.push(std::cmp::Reverse((base_t_us + jit_us, seq_tie, s)));
        }
    }
    while let Some(std::cmp::Reverse((arr_us, _, dg))) = in_flight.pop() {
        let now = t0 + Duration::from_micros(arr_us);
        let out = dec.push_datagram(dg, now);
        completed += out.completed.len() as u32;
        for n in &out.nack_requests {
            if !n.is_keyframe() {
                pframe_nacks_at_60ms += 1;
            }
        }
    }
    // High-RTT R9 invariant: RTT = 60ms >= 40ms -> ZERO P-frame NACKs!
    assert_eq!(
        pframe_nacks_at_60ms, 0,
        "QLK-050 / R9 violation: P-frame NACK must NEVER fire when RTT >= 40ms"
    );
    assert!(
        completed >= 72,
        "10% loss + 80ms jitter with adaptive FEC & reorder grace must deliver >=80% frames without black screen, got {completed}/{total_frames}"
    );

    // 3) Verify RenderPacer adapts jitter buffer cleanly (0ms on LAN, absorbs clumped arrivals at 80ms jitter).
    let mut pacer_lan = RenderPacer::default();
    pacer_lan.set_network_jitter_ms(0.8);
    assert_eq!(pacer_lan.target_jitter_buffer_ms(), 0.0, "clean LAN must keep 0ms jitter buffer");

    let mut pacer_wan = RenderPacer::default();
    for _ in 0..8 {
        pacer_wan.set_network_jitter_ms(80.0);
    }
    assert!(
        pacer_wan.target_jitter_buffer_ms() >= 40.0,
        "80ms jitter must expand adaptive video jitter buffer, got {:.1}ms",
        pacer_wan.target_jitter_buffer_ms()
    );
    pacer_wan.record_presented(t0);
    // Clumped burst frame arriving 2ms after previous with queued_depth=2 must be smoothed (non-zero hold),
    // whereas queued_depth=5 triggers fast catch-up (zero hold).
    let smooth_hold = pacer_wan.plan_hold(t0 + Duration::from_millis(2), 2, false, false);
    assert!(
        smooth_hold >= Duration::from_millis(5),
        "high-jitter clumped frame should be paced smoothly, got {:?}",
        smooth_hold
    );
    let catchup_hold = pacer_wan.plan_hold(t0 + Duration::from_millis(2), 5, false, false);
    assert_eq!(catchup_hold, Duration::ZERO, "severe backlog must fast catch-up immediately");

    // 4) Lock Stage 0 / QLK-049 & QLK-050 safety bounds against accidental weakening.
    assert_eq!(MAX_PENDING_FRAMES, 32);
    assert_eq!(PFRAME_NACK_MAX_RTT_MS, 40.0);
    assert_eq!(NACK_PFRAME_MAX_RTT_MS, 40.0);
    assert!(MAX_HIGH_PRIO_NACK_SHARDS <= 32);
    assert!(MAX_NACK_SHARDS_PER_PKT <= 4);
    assert!(MAX_NACK_SHARDS_PER_WINDOW <= 8);

    // Host-side MicroPacer strictly rejects P-frame NACK at RTT=60ms (>=40ms).
    let mp = MicroPacer::new(std::sync::Arc::new(|_: Bytes| {}));
    let nack_p = NackShardsDatagram::from_missing_indices(1, false, &[0, 1]).unwrap();
    assert_eq!(mp.handle_nack_with_policy(nack_p, 60.0, false), 0);
    assert_eq!(mp.stats().nack_rejected_policy, 1);
}

#[test]
fn stage4_s42_configurable_degrade_order_and_hysteresis() {
    let t0 = Instant::now();

    // 1) BitrateResolutionFps: degrades Resolution BEFORE FPS.
    let mut sel_res_first =
        OperatingPointSelector::new().with_degrade_order(DegradeOrder::BitrateResolutionFps);
    let op0 = sel_res_first.select(
        1920, 1080, 1920, 1080, 1920, 1080, 10_000, 60,
        VideoCodec::H264, QualityIntentMode::Auto, ContentClass::Motion, true, t0,
    );
    assert_eq!((op0.width, op0.height, op0.fps), (1920, 1080, 60));

    // Sustained low bitrate (1.5 Mbps) -> drops resolution first while keeping 60fps.
    let _ = sel_res_first.select(
        1920, 1080, 1920, 1080, 1920, 1080, 1_500, 60,
        VideoCodec::H264, QualityIntentMode::Auto, ContentClass::Motion, false, t0 + Duration::from_secs(3),
    );
    let op_res = sel_res_first.select(
        1920, 1080, 1920, 1080, 1920, 1080, 1_500, 60,
        VideoCodec::H264, QualityIntentMode::Auto, ContentClass::Motion, false, t0 + Duration::from_secs(5),
    );
    assert!(op_res.width < 1920, "BitrateResolutionFps must downscale resolution first, got {}x{}", op_res.width, op_res.height);
    assert_eq!(op_res.fps, 60, "BitrateResolutionFps must hold 60fps until resolution reaches floor");

    // 2) BitrateFpsResolution: degrades FPS BEFORE Resolution.
    let mut sel_fps_first =
        OperatingPointSelector::new().with_degrade_order(DegradeOrder::BitrateFpsResolution);
    let f0 = sel_fps_first.select(
        1920, 1080, 1920, 1080, 1920, 1080, 10_000, 60,
        VideoCodec::H264, QualityIntentMode::Auto, ContentClass::Motion, true, t0,
    );
    assert_eq!((f0.width, f0.height, f0.fps), (1920, 1080, 60));
    let _ = sel_fps_first.select(
        1920, 1080, 1920, 1080, 1920, 1080, 1_500, 60,
        VideoCodec::H264, QualityIntentMode::Auto, ContentClass::Motion, false, t0 + Duration::from_secs(3),
    );
    let f_step = sel_fps_first.select(
        1920, 1080, 1920, 1080, 1920, 1080, 1_500, 60,
        VideoCodec::H264, QualityIntentMode::Auto, ContentClass::Motion, false, t0 + Duration::from_secs(5),
    );
    assert!(f_step.fps < 60, "BitrateFpsResolution must step down FPS first, got {}fps", f_step.fps);
    assert_eq!(f_step.width, 1920, "BitrateFpsResolution must preserve 1080p before stepping resolution");

    // 3) BitrateOnly: keeps native resolution and FPS intact.
    let mut sel_br_only =
        OperatingPointSelector::new().with_degrade_order(DegradeOrder::BitrateOnly);
    let b0 = sel_br_only.select(
        1920, 1080, 1920, 1080, 1920, 1080, 1_200, 60,
        VideoCodec::H264, QualityIntentMode::Auto, ContentClass::Motion, false, t0,
    );
    assert_eq!((b0.width, b0.height, b0.fps), (1920, 1080, 60));
}
