//! S0 Baseline Suite: Multi-Controller Oscillation Reproduction & Distribution Equivalence.
//!
//! Strictly observational tests that reproduce the exact current Qlink control-loop behavior
//! (real `Governor` + `host.rs` backlog gate formula + `main.rs` `video_tx_task` local backoff
//! + `RequestIdr` 120ms/600ms cooldowns) under:
//!   1. Weak network: 10 Mbps cap + 128 KiB bounded queue + 120 ms base RTT + 5% loss + 25 ms jitter
//!   2. Normal LAN:   40 Mbps + 1 ms RTT + 0% loss
//!   3. Instrumentation ON vs OFF equivalence (compares decision logs & bitrate/latency distributions,
//!      verifying zero behavioral drift and < 0.5 ms overhead).

use qlink_media::governor::Governor;
use qlink_media::metrics::{
    emit_decision_trace, set_decision_log_enabled, BaselineSummary, ControllerSource,
    DecisionContext, DecisionParam, DecisionRecorder,
};
use std::path::PathBuf;
use std::time::{Duration, Instant};

#[derive(Clone, Copy)]
struct LinkProfile {
    name: &'static str,
    is_lan: bool,
    cap_kbps: u32,
    router_queue_bytes: usize,
    base_rtt_ms: f64,
    jitter_ms: f64,
    loss_percent: f32,
    start_kbps: u32,
    fps: u32,
    duration_secs: u64,
}

/// Deterministic LCG PRNG so baseline runs are 100% reproducible across machines and commits.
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

/// Mirrors `qlink-core/src/host.rs::compute_backlog_limit` (non-LAN / LAN exact formula).
fn legacy_backlog_limit(
    is_lan: bool,
    kbps: u32,
    fps: u32,
    last_idr: Option<(u64, usize)>,
    now_us: u64,
) -> usize {
    let base = if is_lan {
        1024 * 1024
    } else {
        let rate_budget = (kbps as usize) * 125 / 50; // ~20 ms wire-rate P-frame budget
        rate_budget.clamp(32 * 1024, 192 * 1024)
    };
    let grace = match last_idr {
        Some((t_idr_us, idr_bytes)) => {
            let grace_us = (2_000_000u64 / u64::from(fps.max(10))).clamp(30_000, 140_000);
            if now_us.saturating_sub(t_idr_us) <= grace_us {
                idr_bytes.min(160 * 1024)
            } else {
                0
            }
        }
        None => 0,
    };
    let max_cap = if is_lan { 1024 * 1024 } else { 256 * 1024 };
    base.saturating_add(grace).min(max_cap)
}

fn legacy_keyframe_backlog_limit(is_lan: bool, limit: usize) -> usize {
    if is_lan {
        1024 * 1024
    } else {
        (limit * 3).clamp(160 * 1024, 384 * 1024)
    }
}

/// Runs the exact current multi-controller feedback loop in deterministic simulated time.
fn run_legacy_control_simulation(
    profile: LinkProfile,
    enable_decision_recorder: bool,
    emit_traces: bool,
) -> (BaselineSummary, f64) {
    set_decision_log_enabled(emit_traces);

    let mut rng = Rng64::new(0x514C_494E_4B53_3031);
    let mut rec = DecisionRecorder::with_conflict_window(enable_decision_recorder, Duration::from_secs(1));

    let mut governor = Governor::default();
    governor.set_fast_ramp(profile.is_lan);
    governor.sync_current(profile.start_kbps);

    let mut cur_kbps = profile.start_kbps;
    let mut cur_fps = profile.fps;
    let mut fec_ratio: f32 = if profile.is_lan { 0.0 } else { 0.08 };
    let mut force_idr = true;
    let mut dropping = false;
    let mut backlog_drop_streak: u32 = 0;

    let mut last_idr_state: Option<(u64, usize)> = None;
    let mut last_backlog_idr_us: Option<u64> = None;
    let mut last_client_idr_us: Option<u64> = None;
    let mut last_local_backoff_us: Option<u64> = None;

    let mut queued_bytes: usize = 0;
    let mut router_queued_bytes: usize = 0;
    let mut sent_in_tel_window: u32 = 0;
    let mut lost_in_tel_window: u32 = 0;
    let mut broken_chain = false;

    let frame_step_us: u64 = 1_000_000 / u64::from(profile.fps.max(1));
    let total_frames = profile.duration_secs * u64::from(profile.fps);
    let sim_origin = Instant::now();
    let wall_start = Instant::now();

    for frame_idx in 0..total_frames {
        let now_us = frame_idx * frame_step_us;
        let sim_now = sim_origin + Duration::from_micros(now_us);

        // Drain QUIC send buffer + bottleneck router queue at link capacity (`cap_kbps`).
        let drain_bytes = ((profile.cap_kbps as f64) * 125.0 * (frame_step_us as f64 / 1_000_000.0)) as usize;
        let drained_from_quic = queued_bytes.min(drain_bytes);
        queued_bytes = queued_bytes.saturating_sub(drained_from_quic);

        router_queued_bytes = router_queued_bytes.saturating_add(drained_from_quic);
        let router_drained = router_queued_bytes.min(drain_bytes);
        router_queued_bytes = router_queued_bytes.saturating_sub(router_drained);
        let router_tail_drop = if router_queued_bytes > profile.router_queue_bytes {
            let overflow = router_queued_bytes - profile.router_queue_bytes;
            router_queued_bytes = profile.router_queue_bytes;
            overflow
        } else {
            0
        };

        // Instantaneous path RTT = base_rtt + queuing delay + symmetric jitter.
        let queue_delay_ms =
            ((queued_bytes + router_queued_bytes) as f64) * 8.0 / (profile.cap_kbps.max(1) as f64);
        let jitter = (rng.next_f64() * 2.0 - 1.0) * profile.jitter_ms;
        let rtt_ms = (profile.base_rtt_ms + queue_delay_ms + jitter).max(0.5);

        let is_keyframe = force_idr;
        if force_idr {
            force_idr = false;
        }

        // Dropping state waits for next IDR (mirrors `video_tx_task` line 1248 + Viewer RequestIdr watchdog).
        if dropping && !is_keyframe {
            if last_client_idr_us.map_or(true, |t| now_us.saturating_sub(t) >= 200_000) {
                last_client_idr_us = Some(now_us);
                force_idr = true;
                rec.record_at(
                    now_us,
                    ControllerSource::IdrLimiter,
                    DecisionParam::IdrRequested,
                    0.0,
                    1.0,
                    "viewer_stall_request_idr",
                    DecisionContext {
                        rtt_ms,
                        loss_percent: profile.loss_percent,
                        queued_bytes,
                        backlog_limit: legacy_backlog_limit(
                            profile.is_lan,
                            cur_kbps,
                            cur_fps,
                            last_idr_state,
                            now_us,
                        ),
                    },
                );
            }
            rec.record_frame_sample(cur_kbps, 0.0, true);
            continue;
        }

        // Mirrors `video_tx_task` fast RTT >= 300ms local bitrate cut (main.rs:1253-1264).
        if !profile.is_lan
            && rtt_ms >= 300.0
            && last_local_backoff_us.map_or(true, |t| now_us.saturating_sub(t) >= 1_200_000)
        {
            last_local_backoff_us = Some(now_us);
            let next_br = (cur_kbps * 3 / 4).max(1_000);
            if next_br < cur_kbps {
                let ctx = DecisionContext {
                    rtt_ms,
                    loss_percent: profile.loss_percent,
                    queued_bytes,
                    backlog_limit: legacy_backlog_limit(profile.is_lan, cur_kbps, cur_fps, last_idr_state, now_us),
                };
                rec.record_at(
                    now_us,
                    ControllerSource::BacklogGate,
                    DecisionParam::BitrateKbps,
                    f64::from(cur_kbps),
                    f64::from(next_br),
                    "video_tx_fast_rtt_gt_300ms_backoff",
                    ctx,
                );
                emit_decision_trace(
                    ControllerSource::BacklogGate,
                    DecisionParam::BitrateKbps,
                    f64::from(cur_kbps),
                    f64::from(next_br),
                    "video_tx_fast_rtt_gt_300ms_backoff",
                    ctx,
                );
                cur_kbps = next_br;
            }
        }

        // Compute encoded frame wire bytes (IDR ~ 8x avg P-frame, plus RS-FEC overhead).
        let avg_p_bytes = ((cur_kbps as f64) * 125.0 / (cur_fps.max(1) as f64)).max(1_200.0);
        let eff_fec = if is_keyframe {
            if profile.is_lan && fec_ratio < 0.01 {
                0.08
            } else {
                fec_ratio.max(0.18)
            }
        } else {
            fec_ratio
        };
        let scene_mult = if is_keyframe {
            8.0
        } else if frame_idx % 90 < 15 {
            1.45 // Periodic dynamic scrolling / window motion burst
        } else {
            0.95
        };
        let wire_bytes = (avg_p_bytes * scene_mult * (1.0 + f64::from(eff_fec))) as usize;

        let limit = legacy_backlog_limit(profile.is_lan, cur_kbps, cur_fps, last_idr_state, now_us);
        let kf_limit = legacy_keyframe_backlog_limit(profile.is_lan, limit);

        let ctx = DecisionContext {
            rtt_ms,
            loss_percent: profile.loss_percent,
            queued_bytes,
            backlog_limit: if is_keyframe { kf_limit } else { limit },
        };

        if (!is_keyframe && queued_bytes > limit) || (is_keyframe && queued_bytes > kf_limit) {
            // Mirrors `HostVideoSender::send_video_frame_v2_paced` returning `Ok(0)` -> `video_tx_task`.
            dropping = true;
            backlog_drop_streak = backlog_drop_streak.saturating_add(1);
            rec.record_at(
                now_us,
                ControllerSource::BacklogGate,
                DecisionParam::FrameDropped,
                if is_keyframe { 1.0 } else { 0.0 },
                queued_bytes as f64,
                "backlog_exceeded",
                ctx,
            );
            emit_decision_trace(
                ControllerSource::BacklogGate,
                DecisionParam::FrameDropped,
                if is_keyframe { 1.0 } else { 0.0 },
                queued_bytes as f64,
                "backlog_exceeded",
                ctx,
            );

            let idr_cd_us = if queued_bytes <= limit / 2 {
                120_000
            } else {
                600_000
            };
            if last_backlog_idr_us.map_or(true, |t| now_us.saturating_sub(t) >= idr_cd_us) {
                last_backlog_idr_us = Some(now_us);
                force_idr = true;
                rec.record_at(
                    now_us,
                    ControllerSource::IdrLimiter,
                    DecisionParam::IdrRequested,
                    0.0,
                    (idr_cd_us / 1000) as f64,
                    "backlog_drop_idr",
                    ctx,
                );
            }

            if !profile.is_lan
                && backlog_drop_streak >= 3
                && last_local_backoff_us.map_or(true, |t| now_us.saturating_sub(t) >= 800_000)
            {
                last_local_backoff_us = Some(now_us);
                backlog_drop_streak = 0;
                let next_br = (cur_kbps * 3 / 4).max(1_000);
                if next_br < cur_kbps {
                    rec.record_at(
                        now_us,
                        ControllerSource::BacklogGate,
                        DecisionParam::BitrateKbps,
                        f64::from(cur_kbps),
                        f64::from(next_br),
                        "video_tx_backlog_streak_backoff",
                        ctx,
                    );
                    cur_kbps = next_br;
                }
            }
            rec.record_frame_sample(cur_kbps, 0.0, true);
        } else {
            // Frame admitted into QUIC send buffer.
            dropping = false;
            backlog_drop_streak = 0;
            queued_bytes = queued_bytes.saturating_add(wire_bytes);
            sent_in_tel_window += 1;

            if is_keyframe {
                last_idr_state = Some((now_us, wire_bytes));
                broken_chain = false;
                rec.record_at(
                    now_us,
                    ControllerSource::IdrLimiter,
                    DecisionParam::IdrEmitted,
                    0.0,
                    wire_bytes as f64,
                    "idr_sent_paced",
                    ctx,
                );
            }

            // Determine whether frame suffers unrecoverable loss (random burst loss exceeding FEC or router tail drop).
            let random_loss_hit = (rng.next_f64() * 100.0) < f64::from(profile.loss_percent);
            let unrecovered_loss = router_tail_drop > 0
                || (random_loss_hit && (rng.next_f64() > f64::from(eff_fec).min(0.65)));

            if unrecovered_loss {
                lost_in_tel_window += 1;
                broken_chain = true;
                // Viewer requests IDR with independent 120ms cooldown (main.rs:1943).
                if last_client_idr_us.map_or(true, |t| now_us.saturating_sub(t) >= 120_000) {
                    last_client_idr_us = Some(now_us);
                    force_idr = true;
                    rec.record_at(
                        now_us,
                        ControllerSource::IdrLimiter,
                        DecisionParam::IdrRequested,
                        0.0,
                        1.0,
                        "viewer_request_idr",
                        ctx,
                    );
                }
                rec.record_frame_sample(cur_kbps, 0.0, true);
            } else if broken_chain {
                rec.record_frame_sample(cur_kbps, 0.0, true);
            } else {
                // One-way transit + capture/encode (~6ms baseline) + queuing delay.
                let frame_lat_ms = 6.0 + (rtt_ms * 0.5);
                rec.record_frame_sample(cur_kbps, frame_lat_ms, false);
            }
        }

        // 1 Hz Viewer Telemetry tick driving REAL `Governor::observe` (host.rs:641-655 & main.rs:1948-2020).
        if frame_idx > 0 && frame_idx % u64::from(profile.fps) == 0 {
            let observed_loss = if sent_in_tel_window > 0 {
                (lost_in_tel_window as f32) * 100.0 / (sent_in_tel_window as f32)
            } else {
                profile.loss_percent
            };
            sent_in_tel_window = 0;
            lost_in_tel_window = 0;

            let route_ceil = if profile.is_lan { 40_000 } else { 24_000 };
            governor.sync_current(cur_kbps);
            let decision = governor.observe(
                observed_loss,
                Some(rtt_ms),
                route_ceil,
                cur_fps,
                profile.fps,
                true,
                profile.is_lan,
                sim_now,
            );
            let tel_ctx = DecisionContext {
                rtt_ms,
                loss_percent: observed_loss,
                queued_bytes,
                backlog_limit: limit,
            };
            if (decision.fec_parity_ratio - fec_ratio).abs() >= 0.005 {
                rec.record_at(
                    now_us,
                    ControllerSource::Governor,
                    DecisionParam::FecRatio,
                    f64::from(fec_ratio),
                    f64::from(decision.fec_parity_ratio),
                    "governor_fec_update",
                    tel_ctx,
                );
                fec_ratio = decision.fec_parity_ratio;
            }
            if let Some(next_br) = decision.bitrate_kbps {
                let clamped = next_br.clamp(1_000, route_ceil);
                if clamped != cur_kbps {
                    rec.record_at(
                        now_us,
                        ControllerSource::Governor,
                        DecisionParam::BitrateKbps,
                        f64::from(cur_kbps),
                        f64::from(clamped),
                        "telemetry_governor_auto_bitrate",
                        tel_ctx,
                    );
                    cur_kbps = clamped;
                }
            }
            if let Some(next_fps) =
                qlink_media::governor::map_fps_decision(decision.fps, cur_fps, profile.fps)
            {
                if next_fps != cur_fps {
                    rec.record_at(
                        now_us,
                        ControllerSource::Governor,
                        DecisionParam::TargetFps,
                        f64::from(cur_fps),
                        f64::from(next_fps),
                        "telemetry_governor_fps_step",
                        tel_ctx,
                    );
                    cur_fps = next_fps;
                }
            }
        }
    }

    let wall_elapsed_ms = wall_start.elapsed().as_secs_f64() * 1000.0;
    let summary = rec.summarize(profile.name, profile.duration_secs as f64);
    (summary, wall_elapsed_ms)
}

/// Stage 0 converged single-writer control simulation (`NetSqc` + `IdrArbiter`, QLK-034).
/// Runs the exact same link profile & deterministic PRNG as `run_legacy_control_simulation`,
/// routing both telemetry and send-side backlog pressure through `NetSqc` as the sole
/// bitrate/FEC writer and gating all IDR requests through `IdrArbiter`.
fn run_sqc_converged_simulation(
    profile: LinkProfile,
    enable_decision_recorder: bool,
    emit_traces: bool,
) -> (BaselineSummary, f64) {
    use qlink_media::idr::{IdrArbiter, IdrReason, IdrRouteClass};
    use qlink_media::sqc::{NetSqc, SqcRouteKind, TelemetrySampleV2};
    use qlink_media::tuning::TuningProfile;

    set_decision_log_enabled(emit_traces);

    let mut rng = Rng64::new(0x514C_494E_4B53_3031);
    let mut rec = DecisionRecorder::with_conflict_window(enable_decision_recorder, Duration::from_secs(1));

    let sqc_route = if profile.is_lan {
        SqcRouteKind::LanDirect
    } else {
        SqcRouteKind::DirectP2p
    };
    let idr_route = if profile.is_lan {
        IdrRouteClass::LanDirect
    } else {
        IdrRouteClass::DirectP2p
    };
    let tuning = TuningProfile::default();
    let mut sqc = NetSqc::new(sqc_route, profile.start_kbps, tuning.clone());
    let mut idr = IdrArbiter::new(idr_route, tuning);

    let mut cur_kbps = NetSqc::video_bitrate_for_budget(profile.start_kbps, sqc.current_fec_ratio());
    let cur_fps = profile.fps;
    let mut fec_ratio: f32 = sqc.current_fec_ratio();
    let mut force_idr = true;
    let mut dropping = false;
    let mut backlog_drop_streak: u32 = 0;
    let mut clean_pframes_since_drop: u32 = 0;

    let mut last_idr_state: Option<(u64, usize)> = None;
    let mut queued_bytes: usize = 0;
    let mut router_queued_bytes: usize = 0;
    let mut sent_in_tel_window: u32 = 0;
    let mut lost_in_tel_window: u32 = 0;
    let mut unrec_in_tel_window: u32 = 0;
    let mut delivered_bytes_in_tel_window: usize = 0;
    let mut broken_chain = false;

    let frame_step_us: u64 = 1_000_000 / u64::from(profile.fps.max(1));
    let total_frames = profile.duration_secs * u64::from(profile.fps);
    let sim_origin = Instant::now();
    let wall_start = Instant::now();

    for frame_idx in 0..total_frames {
        let now_us = frame_idx * frame_step_us;
        let sim_now = sim_origin + Duration::from_micros(now_us);

        let drain_bytes = ((profile.cap_kbps as f64) * 125.0 * (frame_step_us as f64 / 1_000_000.0)) as usize;
        let drained_from_quic = queued_bytes.min(drain_bytes);
        queued_bytes = queued_bytes.saturating_sub(drained_from_quic);

        router_queued_bytes = router_queued_bytes.saturating_add(drained_from_quic);
        let router_drained = router_queued_bytes.min(drain_bytes);
        router_queued_bytes = router_queued_bytes.saturating_sub(router_drained);
        let router_tail_drop = if router_queued_bytes > profile.router_queue_bytes {
            let overflow = router_queued_bytes - profile.router_queue_bytes;
            router_queued_bytes = profile.router_queue_bytes;
            overflow
        } else {
            0
        };

        let queue_delay_ms =
            ((queued_bytes + router_queued_bytes) as f64) * 8.0 / (profile.cap_kbps.max(1) as f64);
        let jitter = (rng.next_f64() * 2.0 - 1.0) * profile.jitter_ms;
        let rtt_ms = (profile.base_rtt_ms + queue_delay_ms + jitter).max(0.5);

        let is_keyframe = force_idr;
        if force_idr {
            force_idr = false;
        }

        if dropping && !is_keyframe {
            if idr.request_for_role(IdrReason::ViewerRequest, true, sim_now) {
                force_idr = true;
                rec.record_at(
                    now_us,
                    ControllerSource::IdrLimiter,
                    DecisionParam::IdrRequested,
                    0.0,
                    1.0,
                    "sqc_idr_arbiter_stall_request",
                    DecisionContext {
                        rtt_ms,
                        loss_percent: profile.loss_percent,
                        queued_bytes,
                        backlog_limit: legacy_backlog_limit(
                            profile.is_lan,
                            cur_kbps,
                            cur_fps,
                            last_idr_state,
                            now_us,
                        ),
                    },
                );
            }
            rec.record_frame_sample(cur_kbps, 0.0, true);
            continue;
        }

        // Send-side pressure routed exclusively through `NetSqc` (single authoritative writer).
        if !profile.is_lan && (rtt_ms >= 300.0 || backlog_drop_streak >= 2) {
            let dec = sqc.on_send_pressure(rtt_ms, backlog_drop_streak, sim_now);
            let next_br = dec.video_bitrate_kbps.clamp(1_000, cur_kbps.max(1_000));
            if next_br < cur_kbps {
                let ctx = DecisionContext {
                    rtt_ms,
                    loss_percent: profile.loss_percent,
                    queued_bytes,
                    backlog_limit: legacy_backlog_limit(profile.is_lan, cur_kbps, cur_fps, last_idr_state, now_us),
                };
                rec.record_at(
                    now_us,
                    ControllerSource::Governor,
                    DecisionParam::BitrateKbps,
                    f64::from(cur_kbps),
                    f64::from(next_br),
                    dec.reason,
                    ctx,
                );
                emit_decision_trace(
                    ControllerSource::Governor,
                    DecisionParam::BitrateKbps,
                    f64::from(cur_kbps),
                    f64::from(next_br),
                    dec.reason,
                    ctx,
                );
                cur_kbps = next_br;
                backlog_drop_streak = 0;
            }
        }

        let avg_p_bytes = ((cur_kbps as f64) * 125.0 / (cur_fps.max(1) as f64)).max(1_200.0);
        let eff_fec = if is_keyframe {
            if profile.is_lan && fec_ratio < 0.01 {
                0.08
            } else {
                fec_ratio.max(0.18)
            }
        } else {
            fec_ratio
        };
        let scene_mult = if is_keyframe {
            8.0
        } else if frame_idx % 90 < 15 {
            1.45
        } else {
            0.95
        };
        let wire_bytes = (avg_p_bytes * scene_mult * (1.0 + f64::from(eff_fec))) as usize;

        let limit = legacy_backlog_limit(profile.is_lan, cur_kbps, cur_fps, last_idr_state, now_us);
        let kf_limit = legacy_keyframe_backlog_limit(profile.is_lan, limit);

        let ctx = DecisionContext {
            rtt_ms,
            loss_percent: profile.loss_percent,
            queued_bytes,
            backlog_limit: if is_keyframe { kf_limit } else { limit },
        };

        if (!is_keyframe && queued_bytes > limit) || (is_keyframe && queued_bytes > kf_limit) {
            dropping = true;
            clean_pframes_since_drop = 0;
            backlog_drop_streak = backlog_drop_streak.saturating_add(1);
            rec.record_at(
                now_us,
                ControllerSource::BacklogGate,
                DecisionParam::FrameDropped,
                if is_keyframe { 1.0 } else { 0.0 },
                queued_bytes as f64,
                "backlog_exceeded",
                ctx,
            );
            emit_decision_trace(
                ControllerSource::BacklogGate,
                DecisionParam::FrameDropped,
                if is_keyframe { 1.0 } else { 0.0 },
                queued_bytes as f64,
                "backlog_exceeded",
                ctx,
            );

            if idr.request_for_role(IdrReason::BacklogDrop, true, sim_now) {
                force_idr = true;
                rec.record_at(
                    now_us,
                    ControllerSource::IdrLimiter,
                    DecisionParam::IdrRequested,
                    0.0,
                    idr.cooldown().as_millis() as f64,
                    "sqc_backlog_drop_idr",
                    ctx,
                );
            }
            // Mirror production `main.rs:2144-2164`: route sustained backlog streak through sole `NetSqc`.
            if !profile.is_lan && backlog_drop_streak >= 2 {
                let dec = sqc.on_send_pressure(rtt_ms, backlog_drop_streak, sim_now);
                let next_br = dec.video_bitrate_kbps.clamp(1_000, cur_kbps.max(1_000));
                if next_br < cur_kbps {
                    rec.record_at(
                        now_us,
                        ControllerSource::Governor,
                        DecisionParam::BitrateKbps,
                        f64::from(cur_kbps),
                        f64::from(next_br),
                        dec.reason,
                        ctx,
                    );
                    emit_decision_trace(
                        ControllerSource::Governor,
                        DecisionParam::BitrateKbps,
                        f64::from(cur_kbps),
                        f64::from(next_br),
                        dec.reason,
                        ctx,
                    );
                    cur_kbps = next_br;
                    backlog_drop_streak = 0;
                }
            }
            rec.record_frame_sample(cur_kbps, 0.0, true);
        } else {
            dropping = false;
            // Mirror production `main.rs:2172-2177`: require >=15 clean P-frames before clearing streak.
            if !is_keyframe {
                clean_pframes_since_drop = clean_pframes_since_drop.saturating_add(1);
                if clean_pframes_since_drop >= 15 {
                    backlog_drop_streak = 0;
                }
            }
            queued_bytes = queued_bytes.saturating_add(wire_bytes);
            sent_in_tel_window += 1;
            delivered_bytes_in_tel_window = delivered_bytes_in_tel_window.saturating_add(wire_bytes);

            if is_keyframe {
                last_idr_state = Some((now_us, wire_bytes));
                broken_chain = false;
                idr.on_idr_sent(rtt_ms, sim_now);
                rec.record_at(
                    now_us,
                    ControllerSource::IdrLimiter,
                    DecisionParam::IdrEmitted,
                    0.0,
                    wire_bytes as f64,
                    "idr_sent_paced",
                    ctx,
                );
            }

            let random_loss_hit = (rng.next_f64() * 100.0) < f64::from(profile.loss_percent);
            let unrecovered_loss = router_tail_drop > 0
                || (random_loss_hit && (rng.next_f64() > f64::from(eff_fec).min(0.65)));

            if unrecovered_loss {
                lost_in_tel_window += 1;
                unrec_in_tel_window += 1;
                broken_chain = true;
                if idr.request_for_role(IdrReason::ViewerRequest, true, sim_now) {
                    force_idr = true;
                    rec.record_at(
                        now_us,
                        ControllerSource::IdrLimiter,
                        DecisionParam::IdrRequested,
                        0.0,
                        1.0,
                        "sqc_viewer_request_idr",
                        ctx,
                    );
                }
                rec.record_frame_sample(cur_kbps, 0.0, true);
            } else if broken_chain {
                // Mirror real `FecDecoder` (`need_idr = true` while reference chain is broken):
                // re-ask `IdrArbiter` so recovery fires cleanly once cooldown elapses instead of stalling.
                if idr.request_for_role(IdrReason::ViewerRequest, true, sim_now) {
                    force_idr = true;
                    rec.record_at(
                        now_us,
                        ControllerSource::IdrLimiter,
                        DecisionParam::IdrRequested,
                        0.0,
                        1.0,
                        "sqc_broken_chain_recovery_idr",
                        ctx,
                    );
                }
                rec.record_frame_sample(cur_kbps, 0.0, true);
            } else {
                let frame_lat_ms = 6.0 + (rtt_ms * 0.5);
                rec.record_frame_sample(cur_kbps, frame_lat_ms, false);
            }
        }

        // 1 Hz Telemetry tick driving sole authoritative `NetSqc`.
        if frame_idx > 0 && frame_idx % u64::from(profile.fps) == 0 {
            let observed_loss = if sent_in_tel_window > 0 {
                (lost_in_tel_window as f32) * 100.0 / (sent_in_tel_window as f32)
            } else {
                profile.loss_percent
            };
            let unrec_cnt = unrec_in_tel_window;
            let actual_kbps = ((delivered_bytes_in_tel_window as u64) * 8 / 1000) as u32;
            sent_in_tel_window = 0;
            lost_in_tel_window = 0;
            unrec_in_tel_window = 0;
            delivered_bytes_in_tel_window = 0;

            let route_ceil = if profile.is_lan { 40_000 } else { 24_000 };
            let dec = sqc.on_telemetry(
                TelemetrySampleV2 {
                    transport_loss_pct: observed_loss,
                    fec_unrec_frames: unrec_cnt,
                    local_drop_frames: 0,
                    rtt_ms,
                    actual_bitrate_kbps: actual_kbps.max(500),
                    bitrate_ceiling_kbps: route_ceil,
                },
                sim_now,
            );
            let tel_ctx = DecisionContext {
                rtt_ms,
                loss_percent: observed_loss,
                queued_bytes,
                backlog_limit: limit,
            };
            if (dec.fec_ratio - fec_ratio).abs() >= 0.005 {
                rec.record_at(
                    now_us,
                    ControllerSource::Governor,
                    DecisionParam::FecRatio,
                    f64::from(fec_ratio),
                    f64::from(dec.fec_ratio),
                    "sqc_authoritative_fec_update",
                    tel_ctx,
                );
                fec_ratio = dec.fec_ratio;
            }
            let clamped = dec.video_bitrate_kbps.clamp(1_000, route_ceil);
            if clamped != cur_kbps {
                rec.record_at(
                    now_us,
                    ControllerSource::Governor,
                    DecisionParam::BitrateKbps,
                    f64::from(cur_kbps),
                    f64::from(clamped),
                    dec.reason,
                    tel_ctx,
                );
                cur_kbps = clamped;
            }
        }
    }

    let wall_elapsed_ms = wall_start.elapsed().as_secs_f64() * 1000.0;
    let summary = rec.summarize(profile.name, profile.duration_secs as f64);
    (summary, wall_elapsed_ms)
}

fn s0_use_legacy_sim() -> bool {
    std::env::var("QLINK_S0_LEGACY_SIM")
        .is_ok_and(|v| v == "1" || v.eq_ignore_ascii_case("true"))
}

fn maybe_write_json(filename: &str, json: &str) {
    if let Ok(dir) = std::env::var("QLINK_S0_OUT_DIR") {
        let path = PathBuf::from(dir).join(filename);
        if let Some(parent) = path.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        std::fs::write(&path, json).expect("failed to write S0 baseline JSON");
    }
}

#[test]
fn s0_reproduce_weak_net_oscillation_and_multi_writer_conflict() {
    let profile = LinkProfile {
        name: "weak_net_10mbps_128k_120ms_5pct_25ms",
        is_lan: false,
        cap_kbps: 10_000,
        router_queue_bytes: 128 * 1024,
        base_rtt_ms: 120.0,
        jitter_ms: 25.0,
        loss_percent: 5.0,
        start_kbps: 14_000,
        fps: 60,
        duration_secs: 30,
    };

    let (legacy_summary, _) = run_legacy_control_simulation(profile, true, false);
    let (summary, _) = if s0_use_legacy_sim() {
        (legacy_summary.clone(), 0.0)
    } else {
        run_sqc_converged_simulation(profile, true, false)
    };
    let json = summary.to_json_pretty();
    println!(
        "\n[S0 BASELINE - WEAK NET (converged vs legacy: conflicts {} -> {}, drop_ratio {:.3}% -> {:.3}%, idr {} -> {})]\n{json}\n",
        legacy_summary.multi_writer_conflicts,
        summary.multi_writer_conflicts,
        legacy_summary.drop_ratio_percent,
        summary.drop_ratio_percent,
        legacy_summary.idr_emitted,
        summary.idr_emitted,
    );
    maybe_write_json("weak_net_baseline.json", &json);

    if s0_use_legacy_sim() {
        assert!(summary.idr_emitted >= 10);
        assert!(summary.writes_by_source.len() >= 2);
    } else {
        // Stage 0 exit gate (QLK-034): zero multi-writer conflicts & significant drop reduction vs legacy!
        assert_eq!(
            summary.multi_writer_conflicts, 0,
            "Stage 0 converged NetSqc must eliminate all multi-writer conflicts, got {}",
            summary.multi_writer_conflicts
        );
        assert!(
            summary.drop_ratio_percent < legacy_summary.drop_ratio_percent,
            "Stage 0 converged drop_ratio ({:.3}%) must improve over legacy ({:.3}%)",
            summary.drop_ratio_percent,
            legacy_summary.drop_ratio_percent
        );
        assert!(
            summary.idr_emitted < legacy_summary.idr_emitted,
            "Stage 0 converged IDR count ({}) must improve over legacy ({})",
            summary.idr_emitted,
            legacy_summary.idr_emitted
        );
    }
}

#[test]
fn s0_lan_normal_baseline() {
    let profile = LinkProfile {
        name: "lan_normal_1gbps_1ms",
        is_lan: true,
        cap_kbps: 1_000_000,
        router_queue_bytes: 1024 * 1024,
        base_rtt_ms: 1.0,
        jitter_ms: 0.2,
        loss_percent: 0.0,
        start_kbps: 20_000,
        fps: 60,
        duration_secs: 15,
    };

    let (summary, _) = if s0_use_legacy_sim() {
        run_legacy_control_simulation(profile, true, false)
    } else {
        run_sqc_converged_simulation(profile, true, false)
    };
    let json = summary.to_json_pretty();
    println!("\n[S0 BASELINE - LAN NORMAL]\n{json}\n");
    maybe_write_json("lan_baseline.json", &json);

    assert_eq!(summary.multi_writer_conflicts, 0);
    assert_eq!(summary.dropped_frames, 0, "clean LAN baseline should drop 0 frames");
    assert!(
        summary.latency_ms.p95 < 15.0,
        "clean LAN p95 latency unexpectedly high: {:.2}ms",
        summary.latency_ms.p95
    );
}

#[test]
fn s0_logging_toggle_distribution_equivalence() {
    let profile = LinkProfile {
        name: "equivalence_check_weak_net",
        is_lan: false,
        cap_kbps: 10_000,
        router_queue_bytes: 128 * 1024,
        base_rtt_ms: 120.0,
        jitter_ms: 25.0,
        loss_percent: 5.0,
        start_kbps: 14_000,
        fps: 60,
        duration_secs: 30,
    };

    let (off_sum, off_ms) = if s0_use_legacy_sim() {
        run_legacy_control_simulation(profile, false, false)
    } else {
        run_sqc_converged_simulation(profile, false, false)
    };
    let (on_sum, on_ms) = if s0_use_legacy_sim() {
        run_legacy_control_simulation(profile, true, true)
    } else {
        run_sqc_converged_simulation(profile, true, true)
    };
    set_decision_log_enabled(false);

    // Zero behavioral drift: bitrate & latency distributions must match identically.
    assert_eq!(off_sum.total_frames, on_sum.total_frames);
    assert_eq!(off_sum.dropped_frames, on_sum.dropped_frames);
    assert!((off_sum.bitrate_kbps.mean - on_sum.bitrate_kbps.mean).abs() < 1e-6);
    assert!((off_sum.bitrate_kbps.p95 - on_sum.bitrate_kbps.p95).abs() < 1e-6);
    assert!((off_sum.latency_ms.p50 - on_sum.latency_ms.p50).abs() < 1e-6);
    assert!((off_sum.latency_ms.p95 - on_sum.latency_ms.p95).abs() < 1e-6);
    assert!((off_sum.latency_ms.p99 - on_sum.latency_ms.p99).abs() < 1e-6);

    let per_frame_overhead_ms = (on_ms - off_ms).max(0.0) / (on_sum.total_frames.max(1) as f64);
    let eq_json = format!(
        "{{\n  \"off_wall_ms\": {:.3},\n  \"on_wall_ms\": {:.3},\n  \"per_frame_overhead_ms\": {:.6},\n  \"bitrate_mean_delta_kbps\": {:.6},\n  \"latency_p95_delta_ms\": {:.6},\n  \"equivalent\": true\n}}",
        off_ms,
        on_ms,
        per_frame_overhead_ms,
        (on_sum.bitrate_kbps.mean - off_sum.bitrate_kbps.mean).abs(),
        (on_sum.latency_ms.p95 - off_sum.latency_ms.p95).abs()
    );
    println!("\n[S0 EQUIVALENCE CHECK]\n{eq_json}\n");
    maybe_write_json("overhead_equivalence.json", &eq_json);

    assert!(
        per_frame_overhead_ms < 0.5,
        "S0 decision logging per-frame overhead exceeded 0.5ms: {:.4}ms",
        per_frame_overhead_ms
    );
}

// ============================================================================
// M4 Mandatory Weak-Net & SQC Convergence CI Regression Gates (5 Gates)
// ============================================================================

#[test]
fn m4_gate1_lan_zero_loss_with_local_drop_zero_halving_and_zero_fec() {
    use qlink_media::sqc::{NetSqc, SqcRouteKind, TelemetrySampleV2};
    use qlink_media::tuning::TuningProfile;
    let t0 = Instant::now();
    let mut sqc = NetSqc::new(SqcRouteKind::LanDirect, 12_000, TuningProfile::default());
    for i in 0..30u64 {
        let d = sqc.on_telemetry(
            TelemetrySampleV2 {
                transport_loss_pct: 0.0,
                fec_unrec_frames: 0,
                local_drop_frames: 4,
                rtt_ms: 1.8,
                actual_bitrate_kbps: 10_500,
                bitrate_ceiling_kbps: 25_000,
            },
            t0 + Duration::from_secs(i),
        );
        assert_eq!(d.total_budget_kbps, 12_000, "LAN local drop must NEVER halve bitrate");
        assert_eq!(d.fec_ratio, 0.0, "LAN local drop must NEVER inflate FEC");
        assert!(d.step_down_operating_point);
    }
}

#[test]
fn m4_gate2_4k_at_4mbps_bpp_downscales_cleanly_without_oscillation() {
    use qlink_media::operating_point::{ContentClass, OperatingPointSelector};
    use qlink_proto::control::{QualityIntentMode, VideoCodec};
    let t0 = Instant::now();
    let mut sel = OperatingPointSelector::new();
    let op = sel.select(
        3840,
        2160,
        3840,
        2160,
        0,
        0,
        4_000,
        60,
        VideoCodec::H265,
        QualityIntentMode::Auto,
        ContentClass::Motion,
        true,
        t0,
    );
    assert!(op.width <= 1920, "4K@4Mbps must downscale to <=1080p for crisp bpp, got {}x{}", op.width, op.height);
    // Oscillating bitrate around boundary within 2s must NOT ping-pong
    let op2 = sel.select(
        3840,
        2160,
        3840,
        2160,
        0,
        0,
        5_500,
        60,
        VideoCodec::H265,
        QualityIntentMode::Auto,
        ContentClass::Motion,
        true,
        t0 + Duration::from_secs(2),
    );
    assert_eq!((op2.width, op2.height), (op.width, op.height));
}

#[test]
fn m4_gate3_weak_net_profiles_no_idr_storm_and_wire_budget_bounded() {
    use qlink_media::idr::{IdrArbiter, IdrReason, IdrRouteClass};
    use qlink_media::sqc::{NetSqc, SqcRouteKind, TelemetrySampleV2};
    use qlink_media::tuning::TuningProfile;
    let profiles = [
        ("30ms_1pct", SqcRouteKind::DirectP2p, IdrRouteClass::DirectP2p, 30.0, 1.0, 1u32),
        ("80ms_3pct", SqcRouteKind::DirectP2p, IdrRouteClass::DirectP2p, 80.0, 3.0, 2u32),
        ("150ms_10pct_burst", SqcRouteKind::RelayBackup, IdrRouteClass::RelayBackup, 150.0, 10.0, 5u32),
    ];
    let t0 = Instant::now();
    for (name, sqc_r, idr_r, rtt, loss, unrec) in profiles {
        let mut sqc = NetSqc::new(sqc_r, 8_000, TuningProfile::default());
        let mut idr = IdrArbiter::new(idr_r, TuningProfile::default());
        for sec in 0..10u64 {
            let now = t0 + Duration::from_secs(sec);
            let d = sqc.on_telemetry(
                TelemetrySampleV2 {
                    transport_loss_pct: loss,
                    fec_unrec_frames: unrec,
                    local_drop_frames: 0,
                    rtt_ms: rtt,
                    actual_bitrate_kbps: 5_000,
                    bitrate_ceiling_kbps: 15_000,
                },
                now,
            );
            let wire = (d.video_bitrate_kbps as f32) * (1.0 + d.fec_ratio);
            assert!(
                wire <= (d.total_budget_kbps as f32) + 2.0,
                "{name}: video+fec wire budget violated"
            );
            // Burst 5 duplicate IDR triggers within 100ms -> at most 1 granted per cooldown!
            for ms in [0u64, 20, 40, 60, 80] {
                idr.request(IdrReason::ViewerRequest, now + Duration::from_millis(ms));
            }
        }
        let (granted, suppressed) = idr.stats();
        assert!(granted <= 10 && suppressed >= 35, "{name}: IDR storm not suppressed ({granted} granted, {suppressed} suppressed)");
    }
}

#[test]
fn m4_gate4_sqc_converged_zero_multi_writer_conflicts() {
    use qlink_media::sqc::{NetSqc, SqcRouteKind, TelemetrySampleV2};
    use qlink_media::tuning::TuningProfile;

    let mut rec = DecisionRecorder::with_conflict_window(true, Duration::from_secs(1));
    let t0 = Instant::now();
    let mut sqc = NetSqc::new(SqcRouteKind::DirectP2p, 10_000, TuningProfile::default());
    let mut prev_br = 10_000u32;
    for i in 0..20u64 {
        let now = t0 + Duration::from_millis(i * 500);
        let d1 = sqc.on_telemetry(
            TelemetrySampleV2 {
                transport_loss_pct: if i % 4 == 0 { 4.5 } else { 0.2 },
                fec_unrec_frames: if i % 4 == 0 { 2 } else { 0 },
                local_drop_frames: 0,
                rtt_ms: if i % 3 == 0 { 310.0 } else { 45.0 },
                actual_bitrate_kbps: 6_000,
                bitrate_ceiling_kbps: 15_000,
            },
            now,
        );
        if d1.video_bitrate_kbps != prev_br {
            rec.record_at(
                i * 500_000,
                ControllerSource::Governor,
                DecisionParam::BitrateKbps,
                f64::from(prev_br),
                f64::from(d1.video_bitrate_kbps),
                d1.reason,
                DecisionContext::default(),
            );
            prev_br = d1.video_bitrate_kbps;
        }
        let d2 = sqc.on_send_pressure(320.0, 3, now + Duration::from_millis(50));
        if d2.video_bitrate_kbps != prev_br {
            rec.record_at(
                i * 500_000 + 50_000,
                ControllerSource::Governor,
                DecisionParam::BitrateKbps,
                f64::from(prev_br),
                f64::from(d2.video_bitrate_kbps),
                d2.reason,
                DecisionContext::default(),
            );
            prev_br = d2.video_bitrate_kbps;
        }
    }

    assert!(
        rec.conflicts().is_empty(),
        "M4 converged NetSqc must produce ZERO multi-writer bitrate conflicts, got {}",
        rec.conflicts().len()
    );
}

#[test]
fn m4_gate5_lan_large_idr_gt36_shards_uses_light_pacer() {
    use bytes::Bytes;
    use qlink_media::pacer::{EnqueueOutcome, MicroPacer, LAN_DIRECT_BURST_SHARDS};
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::Arc;

    let sent = Arc::new(AtomicUsize::new(0));
    let sent_c = sent.clone();
    let pacer = MicroPacer::new(Arc::new(move |_b: Bytes| {
        sent_c.fetch_add(1, Ordering::Relaxed);
    }));

    // <= LAN_DIRECT_BURST_SHARDS (56) on LAN -> DirectSent (zero sleep)
    let small: Vec<Bytes> = (0..LAN_DIRECT_BURST_SHARDS)
        .map(|_| Bytes::from_static(&[0u8; 100]))
        .collect();
    assert_eq!(
        pacer.enqueue_frame_routed_checked(1, false, small, 12_000, 1.0, true, false),
        EnqueueOutcome::DirectSent
    );

    // > LAN_DIRECT_BURST_SHARDS (e.g. 64-shard 4K LAN IDR) -> MUST enter light pacer (`Queued`), NOT direct bypass!
    let large_idr: Vec<Bytes> = (0..64).map(|_| Bytes::from_static(&[0u8; 100])).collect();
    let expected_total = LAN_DIRECT_BURST_SHARDS + 64;
    let t0 = Instant::now();
    assert_eq!(
        pacer.enqueue_frame_routed_checked(2, true, large_idr, 12_000, 1.0, true, false),
        EnqueueOutcome::Queued
    );
    // Wait up to 100ms for all shards to flush
    while sent.load(Ordering::Relaxed) < expected_total && t0.elapsed() < Duration::from_millis(100) {
        std::thread::sleep(Duration::from_millis(1));
    }
    assert_eq!(sent.load(Ordering::Relaxed), expected_total);
    let spread = MicroPacer::compute_lan_light_spread_window(64);
    assert!(spread >= Duration::from_micros(1500) && spread <= Duration::from_millis(4));
}
