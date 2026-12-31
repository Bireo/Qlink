//! Converged Streaming Quality Control (`NetSQC` + `EncodeSQC`, M4).
//!
//! Collapses legacy competing bitrate/FEC/FPS writers into a single coherent control plane:
//! - **3-Domain Loss Isolation**: separates `transport_loss_pct` (window delta), `fec_unrec_frames`,
//!   and `local_drop_frames` (Viewer decode/render bottleneck).
//! - **Local Bottleneck Routing**: `local_drop_frames > 0 && transport_loss_pct < 0.5%` steps down
//!   operating point (resolution/FPS) WITHOUT inflating FEC or falsely halving network bitrate!
//! - **Single-Frame Deadzone**: `transport_loss < 1% && fec_unrec_frames <= 1 && rtt_delta < 20ms`
//!   triggers ZERO backoff.
//! - **LAN Policy Exemption**: requires 2 consecutive `>= 2%` loss windows or 3 consecutive `+25ms`
//!   RTT spikes; uses gentle `-18%` backoff instead of halving; skips ramp-up when actual bitrate
//!   `< 55%` of cap (static/office screens).
//! - **Total Wire Budget Invariant**: `video_kbps * (1 + fec_ratio) <= total_budget_kbps`.

use crate::metrics::{emit_decision_trace, ControllerSource, DecisionContext, DecisionParam};
use crate::tuning::TuningProfile;
use std::time::{Duration, Instant};

/// Real-time kill-switch check for `QLINK_DISABLE_SINGLE_LOOP_CC` (no `OnceLock` cache).
#[inline]
pub fn is_single_loop_cc_disabled() -> bool {
    let Some(raw) = std::env::var_os("QLINK_DISABLE_SINGLE_LOOP_CC") else {
        return false;
    };
    let v = raw.to_string_lossy();
    let t = v.trim();
    t == "1" || t.eq_ignore_ascii_case("true") || t.eq_ignore_ascii_case("on")
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SqcRouteKind {
    LanDirect,
    DirectP2p,
    RelayBackup,
}

#[derive(Clone, Copy, Debug, Default)]
pub struct TelemetrySampleV2 {
    pub transport_loss_pct: f32,
    pub fec_unrec_frames: u32,
    pub local_drop_frames: u32,
    pub rtt_ms: f64,
    pub actual_bitrate_kbps: u32,
    pub bitrate_ceiling_kbps: u32,
}

/// High-frequency (25–50 ms) delay-gradient feedback sample for single-loop GCC/SCReAM `NetSqc`.
#[derive(Clone, Copy, Debug, Default)]
pub struct DelayGradientSample {
    pub gradient_ms_per_s: f32,
    pub queue_delay_ms: f64,
    pub rtt_ms: f64,
    pub transport_loss_pct: f32,
    pub fec_unrec_frames: u32,
    pub local_drop_frames: u32,
    pub actual_bitrate_kbps: u32,
    pub bitrate_ceiling_kbps: u32,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct SqcDecision {
    pub total_budget_kbps: u32,
    pub video_bitrate_kbps: u32,
    pub fec_ratio: f32,
    pub step_down_operating_point: bool,
    pub reason: &'static str,
}

#[derive(Clone, Copy, Debug)]
struct ProbeRttState {
    started_at: Instant,
    pre_probe_budget_kbps: u32,
    pre_probe_rtt_ms: f64,
    probe_min_rtt_ms: f64,
}

/// Sole authoritative owner of network bitrate budget + FEC overhead allocation (`NetSQC`).
pub struct NetSqc {
    route: SqcRouteKind,
    tuning: TuningProfile,
    total_budget_kbps: u32,
    fec_ratio: f32,
    baseline_rtt_ms: f64,
    rtt_win_min_ms: f64,
    rtt_win_start: Option<Instant>,
    last_baseline_drop_at: Option<Instant>,
    baseline_at_last_drop_ms: f64,
    first_sample_at: Option<Instant>,
    probe_rtt: Option<ProbeRttState>,
    last_probe_ended_at: Option<Instant>,
    probe_no_drop_streak: u8,
    lan_loss_streak: u32,
    lan_rtt_streak: u32,
    wan_jitter_streak: u32,
    clean_windows: u32,
    last_backoff_at: Option<Instant>,
    last_ramp_at: Option<Instant>,
    clean_since: Option<Instant>,
    last_gradient_backoff_at: Option<Instant>,
    last_gradient_ramp_at: Option<Instant>,
    delivery_rate_ema_kbps: f64,
}

impl NetSqc {
    pub fn new(route: SqcRouteKind, initial_kbps: u32, tuning: TuningProfile) -> Self {
        Self {
            route,
            tuning,
            total_budget_kbps: initial_kbps.max(1_000),
            fec_ratio: if route == SqcRouteKind::LanDirect { 0.0 } else { 0.08 },
            baseline_rtt_ms: 0.0,
            rtt_win_min_ms: f64::INFINITY,
            rtt_win_start: None,
            last_baseline_drop_at: None,
            baseline_at_last_drop_ms: 0.0,
            first_sample_at: None,
            probe_rtt: None,
            last_probe_ended_at: None,
            probe_no_drop_streak: 0,
            lan_loss_streak: 0,
            lan_rtt_streak: 0,
            wan_jitter_streak: 0,
            clean_windows: 0,
            last_backoff_at: None,
            last_ramp_at: None,
            clean_since: None,
            last_gradient_backoff_at: None,
            last_gradient_ramp_at: None,
            delivery_rate_ema_kbps: 0.0,
        }
    }

    pub fn set_route(&mut self, route: SqcRouteKind) {
        self.route = route;
        self.reset_path_baseline();
        if route == SqcRouteKind::LanDirect {
            self.fec_ratio = 0.0;
        }
    }

    /// Resets path RTT baseline, streak counters, and backoff cooldowns on `Relay <-> Direct` transitions.
    pub fn reset_path_baseline(&mut self) {
        self.lan_loss_streak = 0;
        self.lan_rtt_streak = 0;
        self.wan_jitter_streak = 0;
        self.clean_windows = 0;
        self.baseline_rtt_ms = 0.0;
        self.rtt_win_min_ms = f64::INFINITY;
        self.rtt_win_start = None;
        self.last_baseline_drop_at = None;
        self.baseline_at_last_drop_ms = 0.0;
        self.first_sample_at = None;
        self.probe_rtt = None;
        self.last_probe_ended_at = None;
        self.probe_no_drop_streak = 0;
        self.last_backoff_at = None;
        self.last_ramp_at = None;
        self.clean_since = None;
        self.last_gradient_backoff_at = None;
        self.last_gradient_ramp_at = None;
        self.delivery_rate_ema_kbps = 0.0;
    }

    /// Time-based 10-second windowed minimum RTT baseline (BBR/Copa style):
    /// lowers promptly when RTT drops, and only raises to the 10-second window minimum once
    /// a full 10s window elapses so 40Hz samples never absorb standing cellular bufferbloat.
    fn update_baseline_rtt(&mut self, rtt_ms: f64, now: Instant) {
        if self.first_sample_at.is_none() {
            self.first_sample_at = Some(now);
        }
        if !(rtt_ms > 0.0 && rtt_ms.is_finite()) {
            return;
        }
        if self.baseline_rtt_ms <= 0.0 {
            self.baseline_rtt_ms = rtt_ms;
            self.baseline_at_last_drop_ms = rtt_ms;
            self.rtt_win_min_ms = rtt_ms;
            self.rtt_win_start = Some(now);
            self.last_baseline_drop_at = Some(now);
            return;
        }
        if rtt_ms < self.baseline_rtt_ms {
            self.baseline_rtt_ms = self.baseline_rtt_ms * 0.8 + rtt_ms * 0.2;
            if self.baseline_at_last_drop_ms - self.baseline_rtt_ms >= 5.0 {
                self.last_baseline_drop_at = Some(now);
                self.baseline_at_last_drop_ms = self.baseline_rtt_ms;
            }
        }
        match self.rtt_win_start {
            None => {
                self.rtt_win_start = Some(now);
                self.rtt_win_min_ms = rtt_ms;
            }
            Some(win_start) => {
                self.rtt_win_min_ms = self.rtt_win_min_ms.min(rtt_ms);
                if now.saturating_duration_since(win_start) >= Duration::from_secs(10) {
                    let win_min = self.rtt_win_min_ms.min(600.0);
                    if win_min > self.baseline_rtt_ms {
                        self.baseline_rtt_ms = win_min;
                        self.baseline_at_last_drop_ms = win_min;
                    }
                    self.rtt_win_start = Some(now);
                    self.rtt_win_min_ms = rtt_ms;
                }
            }
        }
    }

    /// Periodic BBR/Copa-style `ProbeRTT` standing-queue drain on non-LAN links.
    /// Temporarily paces at 60% for 250ms and 85% for 250ms to distinguish standing cellular
    /// bufferbloat (RTT drops >= 20ms -> snap baseline & settle at 82%) from true physical
    /// propagation delay (RTT flat -> restore 100% budget immediately).
    #[allow(clippy::too_many_arguments)]
    fn step_probe_rtt(
        &mut self,
        rtt_ms: f64,
        transport_loss_pct: f32,
        fec_unrec_frames: u32,
        local_drop_frames: u32,
        actual_bitrate_kbps: u32,
        q_est: f64,
        ceiling: u32,
        now: Instant,
    ) -> Option<SqcDecision> {
        if self.route == SqcRouteKind::LanDirect {
            self.probe_rtt = None;
            return None;
        }

        if let Some(mut state) = self.probe_rtt {
            if transport_loss_pct >= 5.0 || fec_unrec_frames >= 3 || local_drop_frames > 0 {
                self.probe_rtt = None;
                self.last_probe_ended_at = Some(now);
                return None;
            }
            if rtt_ms > 0.0 && rtt_ms.is_finite() {
                state.probe_min_rtt_ms = state.probe_min_rtt_ms.min(rtt_ms);
            }
            let elapsed = now.saturating_duration_since(state.started_at);
            if elapsed < Duration::from_millis(250) {
                self.probe_rtt = Some(state);
                let drained = ((state.pre_probe_budget_kbps as f32) * 0.60)
                    .round()
                    .clamp(1_450.0, ceiling as f32) as u32;
                return Some(SqcDecision {
                    total_budget_kbps: drained,
                    video_bitrate_kbps: Self::video_bitrate_for_budget(drained, self.fec_ratio),
                    fec_ratio: self.fec_ratio,
                    step_down_operating_point: false,
                    reason: "sqc_probe_rtt_drain",
                });
            }
            if elapsed < Duration::from_millis(500) {
                self.probe_rtt = Some(state);
                let observe = ((state.pre_probe_budget_kbps as f32) * 0.85)
                    .round()
                    .clamp(1_450.0, ceiling as f32) as u32;
                return Some(SqcDecision {
                    total_budget_kbps: observe,
                    video_bitrate_kbps: Self::video_bitrate_for_budget(observe, self.fec_ratio),
                    fec_ratio: self.fec_ratio,
                    step_down_operating_point: false,
                    reason: "sqc_probe_rtt_observe",
                });
            }

            // Probe complete (>= 500ms)
            self.probe_rtt = None;
            self.last_probe_ended_at = Some(now);
            if state.probe_min_rtt_ms + 20.0 <= state.pre_probe_rtt_ms {
                let prev = self.total_budget_kbps;
                self.probe_no_drop_streak = 0;
                self.baseline_rtt_ms = state.probe_min_rtt_ms;
                self.baseline_at_last_drop_ms = state.probe_min_rtt_ms;
                self.rtt_win_min_ms = state.probe_min_rtt_ms;
                self.rtt_win_start = Some(now);
                self.last_baseline_drop_at = Some(now);
                self.total_budget_kbps = ((state.pre_probe_budget_kbps as f32) * 0.82)
                    .round()
                    .clamp(1_450.0, ceiling as f32) as u32;
                self.clean_windows = 0;
                self.clean_since = None;
                emit_decision_trace(
                    ControllerSource::Governor,
                    DecisionParam::BitrateKbps,
                    f64::from(prev),
                    f64::from(self.total_budget_kbps),
                    "sqc_probe_rtt_queue_cleared",
                    DecisionContext {
                        rtt_ms: state.probe_min_rtt_ms,
                        loss_percent: transport_loss_pct,
                        ..Default::default()
                    },
                );
                return Some(SqcDecision {
                    total_budget_kbps: self.total_budget_kbps,
                    video_bitrate_kbps: Self::video_bitrate_for_budget(
                        self.total_budget_kbps,
                        self.fec_ratio,
                    ),
                    fec_ratio: self.fec_ratio,
                    step_down_operating_point: false,
                    reason: "sqc_probe_rtt_queue_cleared",
                });
            } else {
                // High RTT did not drop during drain -> physical propagation delay (e.g. VPN/international),
                // NOT a standing queue! Exponentially back off future ProbeRTT cycles (10s -> 25s -> 60s).
                self.probe_no_drop_streak = self.probe_no_drop_streak.saturating_add(1).min(4);
                self.total_budget_kbps = state.pre_probe_budget_kbps.min(ceiling);
                return Some(SqcDecision {
                    total_budget_kbps: self.total_budget_kbps,
                    video_bitrate_kbps: Self::video_bitrate_for_budget(
                        self.total_budget_kbps,
                        self.fec_ratio,
                    ),
                    fec_ratio: self.fec_ratio,
                    step_down_operating_point: false,
                    reason: "sqc_probe_rtt_restored",
                });
            }
        }

        // Trigger conditions for starting a new ProbeRTT cycle (skip during acute >=100ms bloat burst,
        // skip during idle/static low-load streams <1.5 Mbps, and exponentially back off on physical high-RTT VPN links).
        let probe_cooldown = match self.probe_no_drop_streak {
            0 => Duration::from_secs(10),
            1 => Duration::from_secs(25),
            _ => Duration::from_secs(60),
        };
        let probe_cooled = self
            .last_probe_ended_at
            .is_none_or(|t| now.saturating_duration_since(t) >= probe_cooldown);
        let baseline_stale = self
            .last_baseline_drop_at
            .is_none_or(|t| now.saturating_duration_since(t) >= probe_cooldown);
        let initial_check_due = self.last_probe_ended_at.is_none()
            && self
                .first_sample_at
                .is_some_and(|t| now.saturating_duration_since(t) >= Duration::from_secs(4));
        let active_load_ok =
            self.delivery_rate_ema_kbps.max(f64::from(actual_bitrate_kbps)) >= 1_500.0;

        if rtt_ms >= 90.0
            && rtt_ms.is_finite()
            && q_est < 100.0
            && transport_loss_pct < 3.0
            && fec_unrec_frames == 0
            && local_drop_frames == 0
            && active_load_ok
            && self.total_budget_kbps > 2_500
            && probe_cooled
            && (baseline_stale || initial_check_due)
        {
            let pre_budget = self.total_budget_kbps.min(ceiling);
            self.probe_rtt = Some(ProbeRttState {
                started_at: now,
                pre_probe_budget_kbps: pre_budget,
                pre_probe_rtt_ms: rtt_ms,
                probe_min_rtt_ms: rtt_ms,
            });
            let drained = ((pre_budget as f32) * 0.60)
                .round()
                .clamp(1_450.0, ceiling as f32) as u32;
            return Some(SqcDecision {
                total_budget_kbps: drained,
                video_bitrate_kbps: Self::video_bitrate_for_budget(drained, self.fec_ratio),
                fec_ratio: self.fec_ratio,
                step_down_operating_point: false,
                reason: "sqc_probe_rtt_drain",
            });
        }

        None
    }

    /// Feeds measured Receiver delivery throughput (`rx_bytes_delta / dt`, in kbps) into an EWMA
    /// anchor so mild wireless/5G jitter never crushes `total_budget_kbps` far below what the link
    /// is actively delivering with low loss.
    pub fn observe_delivery_window(&mut self, kbps: u32, elapsed_ms: u32) {
        if kbps == 0 || elapsed_ms == 0 { return; }
        let sample = f64::from(kbps.min(150_000));
        let alpha = 1.0 - (-f64::from(elapsed_ms.min(2000)) / 1000.0).exp();
        if self.delivery_rate_ema_kbps <= 0.0 {
            self.delivery_rate_ema_kbps = sample;
        } else {
            self.delivery_rate_ema_kbps += alpha * (sample - self.delivery_rate_ema_kbps);
        }
    }
    pub fn observe_delivery_rate_kbps(&mut self, delivery_kbps: u32) {
        if delivery_kbps == 0 {
            return;
        }
        let sample = f64::from(delivery_kbps.min(150_000));
        if self.delivery_rate_ema_kbps <= 0.0 {
            self.delivery_rate_ema_kbps = sample;
        } else {
            let alpha = if sample > self.delivery_rate_ema_kbps { 0.30 } else { 0.18 };
            self.delivery_rate_ema_kbps =
                self.delivery_rate_ema_kbps * (1.0 - alpha) + sample * alpha;
        }
    }

    #[inline]
    pub fn delivery_rate_ema_kbps(&self) -> u32 {
        self.delivery_rate_ema_kbps.round().max(0.0) as u32
    }

    pub fn sync_manual_bitrate(&mut self, kbps: u32) {
        self.total_budget_kbps = kbps.clamp(1_000, qlink_proto::quality::MAX_BITRATE_KBPS);
    }

    /// Computes video bitrate after reserving FEC parity overhead so wire rate NEVER exceeds budget.
    #[inline]
    pub fn video_bitrate_for_budget(total_budget_kbps: u32, fec_ratio: f32) -> u32 {
        let ratio = if fec_ratio.is_finite() { fec_ratio.clamp(0.0, 0.50) } else { 0.50 };
        (f64::from(total_budget_kbps) / (1.0 + f64::from(ratio))).floor() as u32
    }

    /// Unified send-side pressure signal (replaces direct `video_tx_task` mutations of `target_bitrate`!).
    /// Runs through `NetSqc` with `ControllerSource::Governor` so there is strictly ONE bitrate writer.
    pub fn on_send_pressure(&mut self, rtt_ms: f64, backlog_streak: u32, now: Instant) -> SqcDecision {
        let prev = self.total_budget_kbps;
        let cooled = self
            .last_backoff_at
            .is_none_or(|t| now.saturating_duration_since(t) >= Duration::from_millis(800));
        let mut reason = "send_pressure_hold";
        let queue_delta = if self.baseline_rtt_ms > 0.0 {
            (rtt_ms - self.baseline_rtt_ms).max(0.0)
        } else {
            rtt_ms
        };
        if self.route != SqcRouteKind::LanDirect
            && cooled
            && (queue_delta >= 150.0 || rtt_ms >= 360.0 || backlog_streak >= 3)
        {
            self.total_budget_kbps = ((self.total_budget_kbps as f32) * 0.80).round().max(1_450.0) as u32;
            self.last_backoff_at = Some(now);
            self.clean_windows = 0;
            reason = "sqc_send_pressure_backoff";
            emit_decision_trace(
                ControllerSource::Governor,
                DecisionParam::BitrateKbps,
                f64::from(prev),
                f64::from(self.total_budget_kbps),
                reason,
                DecisionContext {
                    rtt_ms,
                    ..Default::default()
                },
            );
        }
        SqcDecision {
            total_budget_kbps: self.total_budget_kbps,
            video_bitrate_kbps: Self::video_bitrate_for_budget(self.total_budget_kbps, self.fec_ratio),
            fec_ratio: self.fec_ratio,
            step_down_operating_point: false,
            reason,
        }
    }

    /// Evaluates one v2.0 3-domain telemetry window and returns the authoritative bitrate + FEC +
    /// operating-point decision.
    pub fn on_telemetry(&mut self, s: TelemetrySampleV2, now: Instant) -> SqcDecision {
        let ceiling = s.bitrate_ceiling_kbps.max(1_000);
        self.update_baseline_rtt(s.rtt_ms, now);
        let rtt_delta = (s.rtt_ms - self.baseline_rtt_ms).max(0.0);

        // 1. Local Viewer decode/render bottleneck isolation:
        //    `local_drop_frames > 0` while transport loss is clean (< 0.5%) -> step down
        //    operating point (resolution/FPS) ONLY; NEVER inflate FEC or halve network bitrate!
        if s.local_drop_frames > 0 && s.transport_loss_pct < 0.5 && s.fec_unrec_frames == 0 {
            if self.probe_rtt.is_some() {
                self.probe_rtt = None;
                self.last_probe_ended_at = Some(now);
            }
            return SqcDecision {
                total_budget_kbps: self.total_budget_kbps.min(ceiling),
                video_bitrate_kbps: Self::video_bitrate_for_budget(
                    self.total_budget_kbps.min(ceiling),
                    self.fec_ratio,
                ),
                fec_ratio: self.fec_ratio,
                step_down_operating_point: true,
                reason: "local_decode_bottleneck_step_down",
            };
        }

        if let Some(dec) = self.step_probe_rtt(
            s.rtt_ms,
            s.transport_loss_pct,
            s.fec_unrec_frames,
            s.local_drop_frames,
            s.actual_bitrate_kbps,
            0.0,
            ceiling,
            now,
        ) {
            return dec;
        }

        // 2. Single-frame deadzone: tiny isolated hiccup causes ZERO backoff!
        if s.transport_loss_pct < self.tuning.single_frame_deadzone_loss_pct
            && s.fec_unrec_frames <= 1
            && rtt_delta < self.tuning.single_frame_deadzone_rtt_delta_ms
        {
            self.lan_loss_streak = 0;
            self.lan_rtt_streak = 0;
            self.wan_jitter_streak = 0;
            self.clean_windows = self.clean_windows.saturating_add(1);
            return self.maybe_ramp_up(s, ceiling, now);
        }

        // 3. LAN policy exemption: require sustained confirmation + gentle backoff (never blindly halve!)
        if self.route == SqcRouteKind::LanDirect {
            if s.transport_loss_pct >= self.tuning.lan_loss_threshold_pct {
                self.lan_loss_streak += 1;
            } else {
                self.lan_loss_streak = 0;
            }
            if rtt_delta >= self.tuning.lan_rtt_spike_delta_ms {
                self.lan_rtt_streak += 1;
            } else {
                self.lan_rtt_streak = 0;
            }
            let confirmed = self.lan_loss_streak >= self.tuning.lan_loss_confirm_windows
                || self.lan_rtt_streak >= self.tuning.lan_rtt_spike_confirm_windows;
            if !confirmed {
                return SqcDecision {
                    total_budget_kbps: self.total_budget_kbps.min(ceiling),
                    video_bitrate_kbps: Self::video_bitrate_for_budget(
                        self.total_budget_kbps.min(ceiling),
                        self.fec_ratio,
                    ),
                    fec_ratio: self.fec_ratio,
                    step_down_operating_point: false,
                    reason: "lan_exemption_unconfirmed_hold",
                };
            }
            let prev = self.total_budget_kbps;
            self.total_budget_kbps = ((self.total_budget_kbps as f32)
                * self.tuning.lan_gentle_backoff_factor)
                .round()
                .clamp(6_000.0, ceiling as f32) as u32;
            self.fec_ratio = (s.transport_loss_pct / 100.0 * 1.4).clamp(0.0, 0.15);
            self.lan_loss_streak = 0;
            self.lan_rtt_streak = 0;
            self.clean_windows = 0;
            self.last_backoff_at = Some(now);
            emit_decision_trace(
                ControllerSource::Governor,
                DecisionParam::BitrateKbps,
                f64::from(prev),
                f64::from(self.total_budget_kbps),
                "lan_confirmed_gentle_backoff",
                DecisionContext {
                    rtt_ms: s.rtt_ms,
                    loss_percent: s.transport_loss_pct,
                    ..Default::default()
                },
            );
            return SqcDecision {
                total_budget_kbps: self.total_budget_kbps,
                video_bitrate_kbps: Self::video_bitrate_for_budget(self.total_budget_kbps, self.fec_ratio),
                fec_ratio: self.fec_ratio,
                step_down_operating_point: false,
                reason: "lan_confirmed_gentle_backoff",
            };
        }

        // 4. WAN / P2P / Relay congestion response (bounded wire budget = video + FEC)
        // Use baseline-relative jitter thresholds (`max(90ms, 0.45*baseline)` / `max(140ms, 0.65*baseline)`)
        // so high-RTT VPN/5G links (~220ms physical RTT) absorb normal ±95ms radio/proxy jitter at 0% loss
        // without collapsing to 3-7fps or oscillating 1440P <-> 900P!
        let mild_jitter_cap_ms = (self.baseline_rtt_ms * 0.45).max(90.0);
        let severe_rtt_delta_ms = (self.baseline_rtt_ms * 0.65).max(140.0);
        if self.route == SqcRouteKind::DirectP2p
            && s.transport_loss_pct < 3.0
            && s.fec_unrec_frames <= 1
            && rtt_delta < mild_jitter_cap_ms
        {
            self.wan_jitter_streak = self.wan_jitter_streak.saturating_add(1);
            if self.wan_jitter_streak < 2 {
                return SqcDecision {
                    total_budget_kbps: self.total_budget_kbps.min(ceiling),
                    video_bitrate_kbps: Self::video_bitrate_for_budget(
                        self.total_budget_kbps.min(ceiling),
                        self.fec_ratio,
                    ),
                    fec_ratio: self.fec_ratio,
                    step_down_operating_point: false,
                    reason: "p2p_5g_jitter_unconfirmed_hold",
                };
            }
        }
        self.wan_jitter_streak = 0;
        // Enforce a 1.5s backoff cooldown so a 500ms 5G RTT blip cannot multiply-collapse
        // budget 3-5x in a row at 5Hz (e.g. 48 Mbps -> 1 Mbps in 0.6s!).
        let wan_cooled = self
            .last_backoff_at
            .is_none_or(|t| now.saturating_duration_since(t) >= Duration::from_millis(1500));
        if !wan_cooled {
            return SqcDecision {
                total_budget_kbps: self.total_budget_kbps.min(ceiling),
                video_bitrate_kbps: Self::video_bitrate_for_budget(
                    self.total_budget_kbps.min(ceiling),
                    self.fec_ratio,
                ),
                fec_ratio: self.fec_ratio,
                step_down_operating_point: false,
                reason: "wan_sqc_backoff_cooldown_hold",
            };
        }
        let prev = self.total_budget_kbps;
        let factor = if s.transport_loss_pct >= 8.0
            || s.fec_unrec_frames >= 4
            || rtt_delta >= severe_rtt_delta_ms
        {
            0.70
        } else {
            self.tuning.wan_loss_backoff_factor.max(0.78)
        };
        // Readability floor: total budget >= 1,450 kbps guarantees >= 1,200 kbps video after <=18% FEC
        // while strictly preserving the wire invariant `video * (1 + fec) <= total_budget`!
        self.total_budget_kbps = ((self.total_budget_kbps as f32) * factor)
            .round()
            .clamp(1_450.0, ceiling as f32) as u32;
        // Congestion-collapse FEC guard: suppress FEC to 16% ONLY when queueing/RTT delta
        // confirms genuine bufferbloat, NOT when high random loss (>=18%) occurs on a flat queue!
        let queue_congested = rtt_delta >= 120.0;
        let max_fec = if queue_congested {
            0.16
        } else if s.transport_loss_pct >= 18.0 && rtt_delta < 35.0 {
            0.50
        } else if self.total_budget_kbps <= 3_000 && s.transport_loss_pct < 12.0 {
            0.18
        } else {
            0.35
        };
        let raw_fec = ((s.transport_loss_pct / 100.0) * 1.8).clamp(0.06, max_fec);
        self.fec_ratio = if queue_congested {
            raw_fec.min(0.16)
        } else {
            raw_fec
        };
        let step_down_op = self.total_budget_kbps <= 2_500
            && (s.transport_loss_pct >= 4.0 || rtt_delta >= 80.0);
        self.clean_windows = 0;
        self.last_backoff_at = Some(now);
        emit_decision_trace(
            ControllerSource::Governor,
            DecisionParam::BitrateKbps,
            f64::from(prev),
            f64::from(self.total_budget_kbps),
            "wan_sqc_backoff",
            DecisionContext {
                rtt_ms: s.rtt_ms,
                loss_percent: s.transport_loss_pct,
                ..Default::default()
            },
        );
        SqcDecision {
            total_budget_kbps: self.total_budget_kbps,
            video_bitrate_kbps: Self::video_bitrate_for_budget(self.total_budget_kbps, self.fec_ratio),
            fec_ratio: self.fec_ratio,
            step_down_operating_point: step_down_op,
            reason: "wan_sqc_backoff",
        }
    }

    fn maybe_ramp_up(&mut self, s: TelemetrySampleV2, ceiling: u32, now: Instant) -> SqcDecision {
        // Decay FEC smoothly toward route floor during clean windows
        let fec_floor = if self.route == SqcRouteKind::LanDirect {
            0.0
        } else {
            0.08
        };
        self.fec_ratio = (self.fec_ratio * 0.85).max(fec_floor);
        if self.fec_ratio < 0.01 && self.route == SqcRouteKind::LanDirect {
            self.fec_ratio = 0.0;
        }

        let ramp_cooldown = match self.route {
            SqcRouteKind::LanDirect => Duration::from_millis(600),
            SqcRouteKind::DirectP2p => Duration::from_millis(800),
            SqcRouteKind::RelayBackup => Duration::from_millis(1000),
        };
        let ramp_cooled = self
            .last_ramp_at
            .is_none_or(|t| now.saturating_duration_since(t) >= ramp_cooldown);

        // Allow clean links to climb smoothly to the user's selected ceiling regardless of VBR
        // static-desktop utilization (previously `util >= 0.55` trapped 0%-loss desktop streams at 10-16 Mbps!).
        if self.clean_windows >= 2
            && ramp_cooled
            && self.total_budget_kbps < ceiling
        {
            let prev = self.total_budget_kbps;
            let (pct, min_step) = match self.route {
                SqcRouteKind::LanDirect => (0.35f32, 1_500.0f32),
                SqcRouteKind::DirectP2p => (0.25f32, 1_000.0f32),
                SqcRouteKind::RelayBackup => (0.18f32, 600.0f32),
            };
            let step = ((self.total_budget_kbps as f32) * pct).max(min_step) as u32;
            self.total_budget_kbps = (self.total_budget_kbps + step).min(ceiling);
            self.last_ramp_at = Some(now);
            emit_decision_trace(
                ControllerSource::Governor,
                DecisionParam::BitrateKbps,
                f64::from(prev),
                f64::from(self.total_budget_kbps),
                "sqc_clean_ramp_up",
                DecisionContext {
                    rtt_ms: s.rtt_ms,
                    loss_percent: s.transport_loss_pct,
                    ..Default::default()
                },
            );
        }

        SqcDecision {
            total_budget_kbps: self.total_budget_kbps.min(ceiling),
            video_bitrate_kbps: Self::video_bitrate_for_budget(
                self.total_budget_kbps.min(ceiling),
                self.fec_ratio,
            ),
            fec_ratio: self.fec_ratio,
            step_down_operating_point: false,
            reason: "sqc_clean_hold_or_ramp",
        }
    }

    /// Evaluates high-frequency (25–50 ms) delay-gradient feedback using asymmetric GCC/SCReAM
    /// congestion response (no 1500 ms cooling stall). Honors real-time `QLINK_DISABLE_SINGLE_LOOP_CC`.
    pub fn on_delay_gradient(&mut self, s: DelayGradientSample, now: Instant) -> SqcDecision {
        if is_single_loop_cc_disabled() {
            return self.on_telemetry(
                TelemetrySampleV2 {
                    transport_loss_pct: s.transport_loss_pct,
                    fec_unrec_frames: s.fec_unrec_frames,
                    local_drop_frames: s.local_drop_frames,
                    rtt_ms: s.rtt_ms,
                    actual_bitrate_kbps: s.actual_bitrate_kbps,
                    bitrate_ceiling_kbps: s.bitrate_ceiling_kbps,
                },
                now,
            );
        }

        let ceiling = s.bitrate_ceiling_kbps.max(1_000);
        self.update_baseline_rtt(s.rtt_ms, now);

        // Preserve 3-domain local decode bottleneck isolation.
        if s.local_drop_frames > 0 && s.transport_loss_pct < 0.5 && s.fec_unrec_frames == 0 {
            if self.probe_rtt.is_some() {
                self.probe_rtt = None;
                self.last_probe_ended_at = Some(now);
            }
            let capped = self.total_budget_kbps.min(ceiling);
            return SqcDecision {
                total_budget_kbps: capped,
                video_bitrate_kbps: Self::video_bitrate_for_budget(capped, self.fec_ratio),
                fec_ratio: self.fec_ratio,
                step_down_operating_point: true,
                reason: "local_decode_bottleneck_step_down",
            };
        }

        let is_wifi_lan = self.route == SqcRouteKind::LanDirect
            && (self.baseline_rtt_ms >= 4.0 || (self.baseline_rtt_ms <= 0.0 && s.rtt_ms >= 4.5));
        let (base_q_th, g_th, floor_kbps, fec_floor) = match self.route {
            SqcRouteKind::LanDirect if is_wifi_lan => (22.0_f64, 30.0_f32, 6_000.0_f64, 0.0_f32),
            SqcRouteKind::LanDirect => (6.0_f64, 18.0_f32, 12_000.0_f64, 0.0_f32),
            SqcRouteKind::DirectP2p => (23.0_f64, 28.0_f32, 1_450.0_f64, 0.08_f32),
            SqcRouteKind::RelayBackup => (23.0_f64, 24.0_f32, 1_450.0_f64, 0.08_f32),
        };
        // On high-baseline VPN / overseas links (>80 ms RTT) with zero/negligible loss and a flat
        // delay gradient, allow proportional jitter (up to 40% of baseline, capped at 120 ms) before
        // cutting bitrate so normal VPN tunnel jitter doesn't trigger false bitrate collapses.
        let q_th = if self.route != SqcRouteKind::LanDirect
            && self.baseline_rtt_ms > 80.0
            && s.transport_loss_pct < 1.0
            && s.fec_unrec_frames == 0
            && s.gradient_ms_per_s <= g_th
        {
            (self.baseline_rtt_ms * 0.40).clamp(base_q_th, 120.0)
        } else {
            base_q_th
        };
        let q_est = if s.queue_delay_ms.is_finite() {
            s.queue_delay_ms.max(0.0)
        } else {
            0.0
        };
        if let Some(dec) = self.step_probe_rtt(
            s.rtt_ms,
            s.transport_loss_pct,
            s.fec_unrec_frames,
            s.local_drop_frames,
            s.actual_bitrate_kbps,
            q_est,
            ceiling,
            now,
        ) {
            return dec;
        }
        let severe_loss = s.transport_loss_pct >= 8.0 || s.fec_unrec_frames >= 4;
        let queue_over = q_est > q_th;
        let gradient_rising = s.gradient_ms_per_s > g_th && q_est > 0.4 * q_th;

        if queue_over || gradient_rising || s.transport_loss_pct >= 6.0 || s.fec_unrec_frames >= 3 {
            self.clean_since = None;
            // On shared/dorm Wi-Fi LAN, require 2 consecutive congested samples before cutting
            // budget so single 802.11 A-MPDU / CSMA-CA spikes never trigger false bitrate drops.
            if is_wifi_lan && !severe_loss && q_est < 55.0 {
                self.lan_rtt_streak = self.lan_rtt_streak.saturating_add(1);
                if self.lan_rtt_streak < 2 {
                    let capped = self.total_budget_kbps.min(ceiling);
                    return SqcDecision {
                        total_budget_kbps: capped,
                        video_bitrate_kbps: Self::video_bitrate_for_budget(capped, self.fec_ratio),
                        fec_ratio: self.fec_ratio,
                        step_down_operating_point: false,
                        reason: "wifi_lan_jitter_unconfirmed_hold",
                    };
                }
            } else {
                self.lan_rtt_streak = 0;
            }
            let severe_q_th = if self.route != SqcRouteKind::LanDirect && self.baseline_rtt_ms > 80.0 {
                (self.baseline_rtt_ms * 0.65).max(120.0)
            } else {
                120.0
            };
            // Preserve the fast emergency response. Only ordinary high-RTT
            // fluctuations need an extended cooldown.
            // A short path can cross 60 ms solely because the measured queue
            // just started growing. Keep the 40 ms response for that early
            // ramp, without treating a large RTT jump as a short path.
            let early_rise = gradient_rising
                && self.baseline_rtt_ms > 0.0
                && self.baseline_rtt_ms <= 60.0
                && s.rtt_ms <= self.baseline_rtt_ms + q_th;
            let cooldown = if severe_loss || q_est >= severe_q_th || s.rtt_ms <= 60.0 || early_rise {
                40
            } else {
                s.rtt_ms.clamp(40.0, 500.0) as u64
            };
            let micro_cooled = self.last_gradient_backoff_at.is_none_or(|t| {
                now.saturating_duration_since(t) >= Duration::from_millis(cooldown)
            });
            if !micro_cooled {
                let capped = self.total_budget_kbps.min(ceiling);
                return SqcDecision {
                    total_budget_kbps: capped,
                    video_bitrate_kbps: Self::video_bitrate_for_budget(capped, self.fec_ratio),
                    fec_ratio: self.fec_ratio,
                    step_down_operating_point: false,
                    reason: "sqc_gradient_micro_cooldown_hold",
                };
            }
            let prev = self.total_budget_kbps;
            let excess_ratio = ((q_est - q_th) / q_th).max(0.0);
            let mut beta = if is_wifi_lan {
                (1.0 - 0.12 * excess_ratio).clamp(0.84, 0.96)
            } else {
                (1.0 - 0.18 * excess_ratio).clamp(0.72, 0.96)
            };
            if severe_loss || q_est >= severe_q_th {
                beta = beta.min(0.75);
            }
            let effective_floor = if !severe_loss
                && q_est < severe_q_th
                && self.delivery_rate_ema_kbps >= 1_500.0
                && self.route != SqcRouteKind::RelayBackup
            {
                (self.delivery_rate_ema_kbps * 0.88).max(floor_kbps)
            } else {
                floor_kbps
            };
            self.total_budget_kbps = ((f64::from(self.total_budget_kbps) * beta).round())
                .clamp(effective_floor.min(f64::from(ceiling)), f64::from(ceiling))
                as u32;
            self.lan_rtt_streak = 0;
            if self.route != SqcRouteKind::LanDirect || s.transport_loss_pct >= 2.0 {
                // Only cap FEC at 16% when the bottleneck queue is genuinely congested or growing;
                // high non-congestive random wireless loss (>=18%) with a flat queue MUST retain
                // strong FEC (up to 50%) while `video_bitrate_for_budget` preserves total wire budget.
                let queue_congested =
                    q_est >= 80.0 || (q_est >= 40.0 && s.gradient_ms_per_s > g_th);
                let max_fec = if queue_congested {
                    0.16
                } else if s.transport_loss_pct >= 18.0 && q_est < 35.0 && s.gradient_ms_per_s <= g_th {
                    0.50
                } else {
                    0.35
                };
                let raw_fec = ((s.transport_loss_pct / 100.0) * 1.8).clamp(fec_floor, max_fec);
                self.fec_ratio = if queue_congested {
                    raw_fec.min(0.16)
                } else {
                    raw_fec
                };
            }
            self.last_gradient_backoff_at = Some(now);
            let step_down_op = self.total_budget_kbps <= 2_500
                && (s.transport_loss_pct >= 4.0 || q_est >= 40.0);
            emit_decision_trace(
                ControllerSource::Governor,
                DecisionParam::BitrateKbps,
                f64::from(prev),
                f64::from(self.total_budget_kbps),
                "sqc_gradient_asymmetric_backoff",
                DecisionContext {
                    rtt_ms: s.rtt_ms,
                    loss_percent: s.transport_loss_pct,
                    ..Default::default()
                },
            );
            return SqcDecision {
                total_budget_kbps: self.total_budget_kbps,
                video_bitrate_kbps: Self::video_bitrate_for_budget(
                    self.total_budget_kbps,
                    self.fec_ratio,
                ),
                fec_ratio: self.fec_ratio,
                step_down_operating_point: step_down_op,
                reason: "sqc_gradient_asymmetric_backoff",
            };
        }

        self.lan_rtt_streak = 0;

        // Steady/clean recovery: requires >= 200 ms clean queue and gentle gradient.
        // 5G/DirectP2p tolerates mild radio TTI micro-jitter so budget recovers promptly after spikes.
        let clean_q_cap = if self.route == SqcRouteKind::DirectP2p {
            0.75 * q_th
        } else {
            0.5 * q_th
        };
        let clean_grad_cap = if self.route == SqcRouteKind::DirectP2p {
            8.0_f32
        } else if is_wifi_lan {
            5.0_f32
        } else {
            3.0_f32
        };
        let clean_loss_cap = if self.route == SqcRouteKind::DirectP2p {
            1.5_f32
        } else {
            1.0_f32
        };
        if q_est <= clean_q_cap
            && s.gradient_ms_per_s <= clean_grad_cap
            && s.transport_loss_pct < clean_loss_cap
            && s.fec_unrec_frames == 0
        {
            self.fec_ratio = (self.fec_ratio * 0.90).max(fec_floor);
            if self.fec_ratio < 0.01 && self.route == SqcRouteKind::LanDirect {
                self.fec_ratio = 0.0;
            }
            let clean_start = *self.clean_since.get_or_insert(now);
            let sustained_clean =
                now.saturating_duration_since(clean_start) >= Duration::from_millis(200);
            let ramp_cooled = self
                .last_gradient_ramp_at
                .is_none_or(|t| now.saturating_duration_since(t) >= Duration::from_millis(150));
            if sustained_clean && ramp_cooled && self.total_budget_kbps < ceiling {
                let prev = self.total_budget_kbps;
                let (pct, min_step) = match self.route {
                    SqcRouteKind::LanDirect => (0.18_f32, 800.0_f32),
                    SqcRouteKind::DirectP2p => (0.10_f32, 400.0_f32),
                    SqcRouteKind::RelayBackup => (0.06_f32, 250.0_f32),
                };
                let step = ((self.total_budget_kbps as f32) * pct).max(min_step) as u32;
                self.total_budget_kbps = (self.total_budget_kbps + step).min(ceiling);
                self.last_gradient_ramp_at = Some(now);
                emit_decision_trace(
                    ControllerSource::Governor,
                    DecisionParam::BitrateKbps,
                    f64::from(prev),
                    f64::from(self.total_budget_kbps),
                    "sqc_gradient_clean_ramp",
                    DecisionContext {
                        rtt_ms: s.rtt_ms,
                        loss_percent: s.transport_loss_pct,
                        ..Default::default()
                    },
                );
            }
        } else {
            self.clean_since = None;
        }

        let capped = self.total_budget_kbps.min(ceiling);
        SqcDecision {
            total_budget_kbps: capped,
            video_bitrate_kbps: Self::video_bitrate_for_budget(capped, self.fec_ratio),
            fec_ratio: self.fec_ratio,
            step_down_operating_point: false,
            reason: "sqc_gradient_hold_or_ramp",
        }
    }
}

/// Sole control-variable owners per Blueprint Invariant I4 ("one variable, one writer").
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum ControlOwner {
    EncodeSqc,
    NetSqc,
    LinkCoordinator,
    IdrArbiter,
    SessionRegistry,
}

/// Control variables tracked by [`DecisionRecorder`] for S0 conflict detection.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum ControlVariable {
    BitrateKbps,
    Resolution,
    Fps,
    QpBounds,
    FecRatio,
    BulkQuota,
    IdrTrigger,
    CapabilityEpoch,
}

/// S0 runtime conflict detector enforcing Blueprint Invariant I4: if two different owners write the
/// same [`ControlVariable`] inside `conflict_window`, `conflicts()` increments immediately.
#[derive(Debug)]
pub struct DecisionRecorder {
    conflict_window: Duration,
    last_writes: std::collections::HashMap<ControlVariable, (ControlOwner, Instant)>,
    conflict_count: u64,
}

impl Default for DecisionRecorder {
    fn default() -> Self {
        Self::new(Duration::from_secs(2))
    }
}

impl DecisionRecorder {
    pub fn new(conflict_window: Duration) -> Self {
        Self {
            conflict_window,
            last_writes: std::collections::HashMap::new(),
            conflict_count: 0,
        }
    }

    pub fn record(&mut self, owner: ControlOwner, var: ControlVariable, now: Instant) -> bool {
        let mut conflicted = false;
        if let Some((prev_owner, prev_at)) = self.last_writes.get(&var).copied() {
            if prev_owner != owner && now.saturating_duration_since(prev_at) < self.conflict_window {
                self.conflict_count = self.conflict_count.saturating_add(1);
                conflicted = true;
            }
        }
        self.last_writes.insert(var, (owner, now));
        conflicted
    }

    pub fn conflicts(&self) -> u64 {
        self.conflict_count
    }
}

/// M4 Sole Encode-Plane Controller (`EncodeSqc`) owning `(width, height, fps, qp_min, qp_max)` for
/// one Rendition based on primary `NetSqc` available bandwidth + `ContentProbe` + `QualityIntent`.
#[derive(Debug)]
pub struct EncodeSqc {
    selector: crate::operating_point::OperatingPointSelector,
    pub recorder: DecisionRecorder,
}

impl Default for EncodeSqc {
    fn default() -> Self {
        Self::new()
    }
}

impl EncodeSqc {
    pub fn new() -> Self {
        Self {
            selector: crate::operating_point::OperatingPointSelector::new(),
            recorder: DecisionRecorder::default(),
        }
    }

    #[allow(clippy::too_many_arguments)]
    pub fn select_operating_point(
        &mut self,
        src_w: u32,
        src_h: u32,
        cfg_max_w: u32,
        cfg_max_h: u32,
        peer_max_w: u32,
        peer_max_h: u32,
        bitrate_kbps: u32,
        target_fps: u32,
        codec: qlink_proto::control::VideoCodec,
        intent: qlink_proto::control::QualityIntentMode,
        content: crate::operating_point::ContentClass,
        auto_enabled: bool,
        now: Instant,
    ) -> crate::operating_point::OperatingPoint {
        let op = self.selector.select(
            src_w,
            src_h,
            cfg_max_w,
            cfg_max_h,
            peer_max_w,
            peer_max_h,
            bitrate_kbps,
            target_fps,
            codec,
            intent,
            content,
            auto_enabled,
            now,
        );
        self.recorder
            .record(ControlOwner::EncodeSqc, ControlVariable::Resolution, now);
        self.recorder
            .record(ControlOwner::EncodeSqc, ControlVariable::QpBounds, now);
        op
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lan_local_decode_drop_never_halves_bitrate_or_inflates_fec() {
        let t0 = Instant::now();
        let mut sqc = NetSqc::new(SqcRouteKind::LanDirect, 12_000, TuningProfile::default());
        for i in 0..10u64 {
            let d = sqc.on_telemetry(
                TelemetrySampleV2 {
                    transport_loss_pct: 0.0,
                    fec_unrec_frames: 0,
                    local_drop_frames: 3,
                    rtt_ms: 2.0,
                    actual_bitrate_kbps: 10_000,
                    bitrate_ceiling_kbps: 25_000,
                },
                t0 + Duration::from_secs(i),
            );
            assert_eq!(d.total_budget_kbps, 12_000, "LAN network budget must stay untouched");
            assert_eq!(d.fec_ratio, 0.0, "FEC must stay 0 on local decode drop");
            assert!(d.step_down_operating_point, "must route to OperatingPoint step-down");
        }
    }

    #[test]
    fn wire_budget_invariant_holds_under_high_wan_fec() {
        let t0 = Instant::now();
        let mut sqc = NetSqc::new(SqcRouteKind::DirectP2p, 10_000, TuningProfile::default());
        let d = sqc.on_telemetry(
            TelemetrySampleV2 {
                transport_loss_pct: 10.0,
                fec_unrec_frames: 4,
                local_drop_frames: 0,
                rtt_ms: 95.0,
                actual_bitrate_kbps: 9_000,
                bitrate_ceiling_kbps: 15_000,
            },
            t0,
        );
        let wire_est = (d.video_bitrate_kbps as f32) * (1.0 + d.fec_ratio);
        assert!(
            wire_est <= (d.total_budget_kbps as f32) + 2.0,
            "video ({}) + fec ({:.2}) = {wire_est:.0} must not exceed total budget {}",
            d.video_bitrate_kbps,
            d.fec_ratio,
            d.total_budget_kbps
        );
    }

    #[test]
    fn decision_recorder_detects_multi_writer_conflict_and_allows_single_owner() {
        let t0 = Instant::now();
        let mut rec = DecisionRecorder::new(Duration::from_secs(2));
        assert!(!rec.record(ControlOwner::EncodeSqc, ControlVariable::Resolution, t0));
        assert!(!rec.record(
            ControlOwner::EncodeSqc,
            ControlVariable::Resolution,
            t0 + Duration::from_millis(100),
        ));
        assert_eq!(rec.conflicts(), 0);
        // Competing writer within conflict window must trip S0 conflict counter
        assert!(rec.record(
            ControlOwner::NetSqc,
            ControlVariable::Resolution,
            t0 + Duration::from_millis(200),
        ));
        assert_eq!(rec.conflicts(), 1);
    }

    #[test]
    fn static_screen_below_readability_baseline_still_ramps_up() {
        let t0 = Instant::now();
        let mut sqc = NetSqc::new(SqcRouteKind::DirectP2p, 2_000, TuningProfile::default());
        // Simulate static office desktop outputting only 300 kbps (util = 15% < 55% floor):
        // must still recover smoothly back toward 10 Mbps readability baseline!
        let mut last = 2_000u32;
        for i in 0..8u64 {
            let d = sqc.on_telemetry(
                TelemetrySampleV2 {
                    transport_loss_pct: 0.0,
                    fec_unrec_frames: 0,
                    local_drop_frames: 0,
                    rtt_ms: 25.0,
                    actual_bitrate_kbps: 300,
                    bitrate_ceiling_kbps: 24_000,
                },
                t0 + Duration::from_secs(i),
            );
            last = d.total_budget_kbps;
        }
        assert!(last >= 6_000, "static desktop must recover out of low-bitrate dip, stuck at {last}");
    }

    static SQC_ENV_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

    struct SingleLoopEnvGuard {
        prev: Option<std::ffi::OsString>,
    }

    impl SingleLoopEnvGuard {
        fn set(val: Option<&str>) -> Self {
            let prev = std::env::var_os("QLINK_DISABLE_SINGLE_LOOP_CC");
            match val {
                Some(v) => unsafe { std::env::set_var("QLINK_DISABLE_SINGLE_LOOP_CC", v) },
                None => unsafe { std::env::remove_var("QLINK_DISABLE_SINGLE_LOOP_CC") },
            }
            Self { prev }
        }
    }

    impl Drop for SingleLoopEnvGuard {
        fn drop(&mut self) {
            match self.prev.take() {
                Some(v) => unsafe { std::env::set_var("QLINK_DISABLE_SINGLE_LOOP_CC", v) },
                None => unsafe { std::env::remove_var("QLINK_DISABLE_SINGLE_LOOP_CC") },
            }
        }
    }

    #[test]
    fn delay_gradient_responds_within_50ms_and_kill_switch_toggles_live() {
        let _lock = SQC_ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let _clean = SingleLoopEnvGuard::set(None);
        let t0 = Instant::now();
        let mut sqc = NetSqc::new(SqcRouteKind::DirectP2p, 20_000, TuningProfile::default());

        // Fast asymmetric backoff at t=0 and again at t=45ms (no 1500ms cooldown!)
        let d1 = sqc.on_delay_gradient(
            DelayGradientSample {
                gradient_ms_per_s: 35.0,
                queue_delay_ms: 14.0,
                rtt_ms: 48.0,
                transport_loss_pct: 0.0,
                fec_unrec_frames: 0,
                local_drop_frames: 0,
                actual_bitrate_kbps: 18_000,
                bitrate_ceiling_kbps: 30_000,
            },
            t0,
        );
        assert_eq!(d1.reason, "sqc_gradient_asymmetric_backoff");
        assert!(d1.total_budget_kbps < 20_000);

        let d2 = sqc.on_delay_gradient(
            DelayGradientSample {
                gradient_ms_per_s: 40.0,
                queue_delay_ms: 16.0,
                rtt_ms: 50.0,
                transport_loss_pct: 0.0,
                fec_unrec_frames: 0,
                local_drop_frames: 0,
                actual_bitrate_kbps: d1.total_budget_kbps,
                bitrate_ceiling_kbps: 30_000,
            },
            t0 + Duration::from_millis(45),
        );
        assert_eq!(d2.reason, "sqc_gradient_asymmetric_backoff");
        assert!(d2.total_budget_kbps < d1.total_budget_kbps);

        // Path reset clears cooldowns & baseline immediately
        sqc.reset_path_baseline();
        let d3 = sqc.on_delay_gradient(
            DelayGradientSample {
                gradient_ms_per_s: 0.0,
                queue_delay_ms: 1.0,
                rtt_ms: 15.0,
                transport_loss_pct: 0.0,
                fec_unrec_frames: 0,
                local_drop_frames: 0,
                actual_bitrate_kbps: d2.total_budget_kbps,
                bitrate_ceiling_kbps: 30_000,
            },
            t0 + Duration::from_millis(50),
        );
        assert_eq!(d3.reason, "sqc_gradient_hold_or_ramp");

        // Live Kill-Switch toggle (no OnceLock): routes to legacy 1500ms-cooldown on_telemetry
        {
            let _off = SingleLoopEnvGuard::set(Some("1"));
            assert!(is_single_loop_cc_disabled());
            let legacy = sqc.on_delay_gradient(
                DelayGradientSample {
                    gradient_ms_per_s: 120.0,
                    queue_delay_ms: 160.0,
                    rtt_ms: 210.0,
                    transport_loss_pct: 5.0,
                    fec_unrec_frames: 2,
                    local_drop_frames: 0,
                    actual_bitrate_kbps: 15_000,
                    bitrate_ceiling_kbps: 30_000,
                },
                t0 + Duration::from_millis(60),
            );
            assert_eq!(legacy.reason, "wan_sqc_backoff");
        }
        // Removing env var restores single-loop gradient response immediately
        assert!(!is_single_loop_cc_disabled());
    }

    #[test]
    fn gradient_cooldown_distinguishes_early_queue_rise_from_long_rtt() {
        let _lock = SQC_ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let _clean = SingleLoopEnvGuard::set(None);
        for (baseline, rtt, quick) in [(55.0, 73.0, true), (95.0, 113.0, false), (55.0, 240.0, false)] {
            let mut sqc = NetSqc::new(SqcRouteKind::RelayBackup, 8_000, TuningProfile::default());
            let t0 = Instant::now();
            let sample = |rtt_ms, queue_delay_ms, gradient_ms_per_s, transport_loss_pct| DelayGradientSample {
                rtt_ms,
                queue_delay_ms,
                gradient_ms_per_s,
                transport_loss_pct,
                fec_unrec_frames: 0,
                local_drop_frames: 0,
                actual_bitrate_kbps: 8_000,
                bitrate_ceiling_kbps: 8_000,
            };
            sqc.on_delay_gradient(sample(baseline, 0.0, 0.0, 0.0), t0);
            let start = t0 + Duration::from_millis(60);
            let first = sqc.on_delay_gradient(sample(baseline + 14.0, 14.0, 35.0, 0.0), start);
            assert_eq!(first.reason, "sqc_gradient_asymmetric_backoff");
            let second = sqc.on_delay_gradient(
                sample(rtt, 18.0, 35.0, 0.0),
                start + Duration::from_millis(45),
            );
            if quick {
                assert_eq!(second.reason, "sqc_gradient_asymmetric_backoff");
                assert!(second.total_budget_kbps < first.total_budget_kbps);
            } else {
                assert_eq!(second.reason, "sqc_gradient_micro_cooldown_hold");
                assert_eq!(second.total_budget_kbps, first.total_budget_kbps);
            }
            let loss = sqc.on_delay_gradient(
                sample(rtt, 18.0, 35.0, 10.0),
                start + Duration::from_millis(90),
            );
            assert_eq!(loss.reason, "sqc_gradient_asymmetric_backoff");
        }
    }

    #[test]
    fn sqc_wifi_lan_jitter_does_not_crush_budget_to_6mbps() {
        let _lock = SQC_ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let _clean = SingleLoopEnvGuard::set(None);
        let t0 = Instant::now();
        let mut sqc = NetSqc::new(SqcRouteKind::LanDirect, 24_000, TuningProfile::default());

        // Dorm Wi-Fi LAN: 8-12ms RTT with normal 6-16ms wireless queue jitter and 0% loss
        // MUST NEVER collapse budget down to 6 Mbps!
        for i in 0..20u64 {
            let q = if i % 2 == 0 { 14.0 } else { 8.0 };
            let d = sqc.on_delay_gradient(
                DelayGradientSample {
                    gradient_ms_per_s: 15.0,
                    queue_delay_ms: q,
                    rtt_ms: 9.0,
                    transport_loss_pct: 0.0,
                    fec_unrec_frames: 0,
                    local_drop_frames: 0,
                    actual_bitrate_kbps: 22_000,
                    bitrate_ceiling_kbps: 40_000,
                },
                t0 + Duration::from_millis(i * 45),
            );
            assert!(
                d.total_budget_kbps >= 24_000,
                "Wi-Fi LAN normal 8-14ms jitter must not crush budget (step {i}: {})",
                d.total_budget_kbps
            );
        }
    }

    #[test]
    fn sqc_5g_bufferbloat_1000ms_rapid_drain_without_oscillation() {
        let _lock = SQC_ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let _clean = SingleLoopEnvGuard::set(None);
        let t0 = Instant::now();
        let mut sqc = NetSqc::new(SqcRouteKind::DirectP2p, 24_000, TuningProfile::default());

        // Normal 5G jitter (16ms queue, low gradient) holds steady without false cuts
        let hold = sqc.on_delay_gradient(
            DelayGradientSample {
                gradient_ms_per_s: 6.0,
                queue_delay_ms: 16.0,
                rtt_ms: 55.0,
                transport_loss_pct: 0.0,
                fec_unrec_frames: 0,
                local_drop_frames: 0,
                actual_bitrate_kbps: 20_000,
                bitrate_ceiling_kbps: 24_000,
            },
            t0,
        );
        assert_eq!(hold.total_budget_kbps, 24_000);

        // Severe bufferbloat onset (180ms+ queue heading toward 1000ms) rapidly drains budget
        let mut budget = hold.total_budget_kbps;
        for i in 1..=5u64 {
            let d = sqc.on_delay_gradient(
                DelayGradientSample {
                    gradient_ms_per_s: 140.0,
                    queue_delay_ms: 180.0,
                    rtt_ms: 240.0,
                    transport_loss_pct: 0.5,
                    fec_unrec_frames: 0,
                    local_drop_frames: 0,
                    actual_bitrate_kbps: budget,
                    bitrate_ceiling_kbps: 24_000,
                },
                t0 + Duration::from_millis(i * 50),
            );
            assert!(d.total_budget_kbps < budget);
            budget = d.total_budget_kbps;
        }
        assert!(
            budget <= 10_000,
            "sustained 180ms bufferbloat must rapidly drain rate below 10 Mbps, got {budget}"
        );
    }

    #[test]
    fn sqc_5g_p2p_delivery_rate_floor_prevents_1450kbps_collapse_under_zero_loss() {
        let _lock = SQC_ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let _clean = SingleLoopEnvGuard::set(None);
        let t0 = Instant::now();
        let mut sqc = NetSqc::new(SqcRouteKind::DirectP2p, 14_000, TuningProfile::default());
        // Simulate 5G P2P actively delivering ~7.5 Mbps with 0% loss while experiencing mild 30-45ms jitter.
        for _ in 0..8 {
            sqc.observe_delivery_rate_kbps(7_500);
        }
        for i in 0..12u64 {
            let d = sqc.on_delay_gradient(
                DelayGradientSample {
                    gradient_ms_per_s: 36.0,
                    queue_delay_ms: 35.0,
                    rtt_ms: 68.0,
                    transport_loss_pct: 0.0,
                    fec_unrec_frames: 0,
                    local_drop_frames: 0,
                    actual_bitrate_kbps: 7_500,
                    bitrate_ceiling_kbps: 24_000,
                },
                t0 + Duration::from_millis(i * 50),
            );
            assert!(
                d.total_budget_kbps >= 6_000,
                "5G delivery-rate floor must prevent 1450kbps collapse under 0% loss (step {i}: {})",
                d.total_budget_kbps
            );
        }
    }

    #[test]
    fn high_random_loss_with_flat_queue_preserves_emergency_fec_while_congested_queue_caps_it() {
        let _lock = SQC_ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let _clean = SingleLoopEnvGuard::set(None);
        let t0 = Instant::now();

        // High random loss (25%) with flat/non-growing queue (10ms, 0 gradient):
        // must NOT crush FEC down to 16%!
        let mut sqc_flat = NetSqc::new(SqcRouteKind::DirectP2p, 4_000, TuningProfile::default());
        let d_flat = sqc_flat.on_delay_gradient(
            DelayGradientSample {
                gradient_ms_per_s: 0.0,
                queue_delay_ms: 10.0,
                rtt_ms: 80.0,
                transport_loss_pct: 25.0,
                fec_unrec_frames: 4,
                local_drop_frames: 0,
                actual_bitrate_kbps: 2_000,
                bitrate_ceiling_kbps: 12_000,
            },
            t0,
        );
        assert!(
            d_flat.fec_ratio >= 0.40,
            "25% random loss with flat queue must keep strong FEC (>=0.40), got {}",
            d_flat.fec_ratio
        );
        let wire_est = (d_flat.video_bitrate_kbps as f32) * (1.0 + d_flat.fec_ratio);
        assert!(wire_est <= (d_flat.total_budget_kbps as f32) + 2.0);

        // True queue congestion (95ms queue + rising gradient): still caps FEC to <=0.16!
        let mut sqc_cong = NetSqc::new(SqcRouteKind::DirectP2p, 4_000, TuningProfile::default());
        let d_cong = sqc_cong.on_delay_gradient(
            DelayGradientSample {
                gradient_ms_per_s: 45.0,
                queue_delay_ms: 95.0,
                rtt_ms: 175.0,
                transport_loss_pct: 25.0,
                fec_unrec_frames: 4,
                local_drop_frames: 0,
                actual_bitrate_kbps: 2_000,
                bitrate_ceiling_kbps: 12_000,
            },
            t0,
        );
        assert!(
            d_cong.fec_ratio <= 0.16 + 1e-6,
            "congested queue (95ms) must still cap FEC at <=0.16, got {}",
            d_cong.fec_ratio
        );
    }

    #[test]
    fn probe_rtt_drains_5g_standing_queue_and_lowers_baseline() {
        let _lock = SQC_ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let _clean = SingleLoopEnvGuard::set(None);
        let t0 = Instant::now();
        let mut sqc = NetSqc::new(SqcRouteKind::DirectP2p, 10_000, TuningProfile::default());

        // Simulate 5G DirectP2p locked in a 220ms standing bufferbloat queue with 0% loss
        for step in 0..40u64 {
            let d = sqc.on_delay_gradient(
                DelayGradientSample {
                    gradient_ms_per_s: 0.0,
                    queue_delay_ms: 0.0,
                    rtt_ms: 220.0,
                    transport_loss_pct: 0.0,
                    fec_unrec_frames: 0,
                    local_drop_frames: 0,
                    actual_bitrate_kbps: 9_400,
                    bitrate_ceiling_kbps: 10_000,
                },
                t0 + Duration::from_millis(step * 100),
            );
            assert_ne!(d.reason, "sqc_probe_rtt_drain");
        }

        // At t = 4.0s, initial standing-queue ProbeRTT triggers Drain (60%)
        let drain_start = sqc.on_delay_gradient(
            DelayGradientSample {
                gradient_ms_per_s: 0.0,
                queue_delay_ms: 0.0,
                rtt_ms: 220.0,
                transport_loss_pct: 0.0,
                fec_unrec_frames: 0,
                local_drop_frames: 0,
                actual_bitrate_kbps: 9_400,
                bitrate_ceiling_kbps: 10_000,
            },
            t0 + Duration::from_millis(4_000),
        );
        assert_eq!(drain_start.reason, "sqc_probe_rtt_drain");
        assert_eq!(drain_start.total_budget_kbps, 6_000);

        // During Drain & Observe, RTT drops to true physical 55ms
        let drain_mid = sqc.on_delay_gradient(
            DelayGradientSample {
                gradient_ms_per_s: -20.0,
                queue_delay_ms: 0.0,
                rtt_ms: 120.0,
                transport_loss_pct: 0.0,
                fec_unrec_frames: 0,
                local_drop_frames: 0,
                actual_bitrate_kbps: 6_000,
                bitrate_ceiling_kbps: 10_000,
            },
            t0 + Duration::from_millis(4_150),
        );
        assert_eq!(drain_mid.reason, "sqc_probe_rtt_drain");

        let observe = sqc.on_delay_gradient(
            DelayGradientSample {
                gradient_ms_per_s: -10.0,
                queue_delay_ms: 0.0,
                rtt_ms: 55.0,
                transport_loss_pct: 0.0,
                fec_unrec_frames: 0,
                local_drop_frames: 0,
                actual_bitrate_kbps: 7_500,
                bitrate_ceiling_kbps: 10_000,
            },
            t0 + Duration::from_millis(4_300),
        );
        assert_eq!(observe.reason, "sqc_probe_rtt_observe");
        assert_eq!(observe.total_budget_kbps, 8_500);

        // At t = 4.5s, ProbeRTT completes: confirms standing bloat, snaps baseline, lowers budget
        let done = sqc.on_delay_gradient(
            DelayGradientSample {
                gradient_ms_per_s: 0.0,
                queue_delay_ms: 0.0,
                rtt_ms: 55.0,
                transport_loss_pct: 0.0,
                fec_unrec_frames: 0,
                local_drop_frames: 0,
                actual_bitrate_kbps: 8_000,
                bitrate_ceiling_kbps: 10_000,
            },
            t0 + Duration::from_millis(4_500),
        );
        assert_eq!(done.reason, "sqc_probe_rtt_queue_cleared");
        assert!(
            sqc.baseline_rtt_ms <= 60.0,
            "baseline_rtt_ms must snap to drained physical floor <= 60ms, got {}",
            sqc.baseline_rtt_ms
        );
        assert!(
            done.total_budget_kbps < 9_000,
            "standing-queue confirmation must settle budget below bloat rate (<9000), got {}",
            done.total_budget_kbps
        );
    }

    #[test]
    fn probe_rtt_preserves_overseas_true_propagation_rtt() {
        let _lock = SQC_ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let _clean = SingleLoopEnvGuard::set(None);
        let t0 = Instant::now();
        let mut sqc = NetSqc::new(SqcRouteKind::DirectP2p, 10_000, TuningProfile::default());

        // True overseas 180ms physical RTT: stays 180ms even during drain
        for step in 0..=45u64 {
            let ms = step * 100;
            let d = sqc.on_delay_gradient(
                DelayGradientSample {
                    gradient_ms_per_s: 0.0,
                    queue_delay_ms: 0.0,
                    rtt_ms: 180.0,
                    transport_loss_pct: 0.0,
                    fec_unrec_frames: 0,
                    local_drop_frames: 0,
                    actual_bitrate_kbps: 9_500,
                    bitrate_ceiling_kbps: 10_000,
                },
                t0 + Duration::from_millis(ms),
            );
            if ms == 4_000 {
                assert_eq!(d.reason, "sqc_probe_rtt_drain");
            } else if ms == 4_300 {
                assert_eq!(d.reason, "sqc_probe_rtt_observe");
            } else if ms == 4_500 {
                assert_eq!(d.reason, "sqc_probe_rtt_restored");
                assert_eq!(
                    d.total_budget_kbps, 10_000,
                    "overseas physical propagation RTT must restore 100% budget"
                );
            }
        }
    }

    #[test]
    fn probe_rtt_never_triggers_on_lan() {
        let _lock = SQC_ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let _clean = SingleLoopEnvGuard::set(None);
        let t0 = Instant::now();
        let mut sqc = NetSqc::new(SqcRouteKind::LanDirect, 20_000, TuningProfile::default());

        for step in 0..=60u64 {
            let d = sqc.on_delay_gradient(
                DelayGradientSample {
                    gradient_ms_per_s: 0.0,
                    queue_delay_ms: 0.0,
                    rtt_ms: 120.0,
                    transport_loss_pct: 0.0,
                    fec_unrec_frames: 0,
                    local_drop_frames: 0,
                    actual_bitrate_kbps: 18_000,
                    bitrate_ceiling_kbps: 20_000,
                },
                t0 + Duration::from_millis(step * 250),
            );
            assert!(
                !d.reason.starts_with("sqc_probe_rtt"),
                "ProbeRTT must never trigger on LanDirect (step {step}: {})",
                d.reason
            );
        }
    }

    #[test]
    fn probe_rtt_backs_off_exponentially_on_physical_high_rtt_vpn() {
        let _lock = SQC_ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let _clean = SingleLoopEnvGuard::set(None);
        let t0 = Instant::now();
        let mut sqc = NetSqc::new(SqcRouteKind::DirectP2p, 10_000, TuningProfile::default());

        // Advance 40 seconds on stable 240ms VPN physical RTT with active load (>1500 kbps).
        // First ProbeRTT fires around t=4s, then backs off to >=25s gap instead of every 10s.
        let mut probe_starts = Vec::new();
        for step in 0..=400u64 {
            let ms = step * 100;
            let d = sqc.on_delay_gradient(
                DelayGradientSample {
                    gradient_ms_per_s: 0.0,
                    queue_delay_ms: 0.0,
                    rtt_ms: 240.0,
                    transport_loss_pct: 0.0,
                    fec_unrec_frames: 0,
                    local_drop_frames: 0,
                    actual_bitrate_kbps: 8_000,
                    bitrate_ceiling_kbps: 10_000,
                },
                t0 + Duration::from_millis(ms),
            );
            if d.reason == "sqc_probe_rtt_drain" && probe_starts.last().copied().is_none_or(|p| ms - p > 1_000) {
                probe_starts.push(ms);
            }
        }
        assert!(
            probe_starts.len() <= 2,
            "physical high-RTT VPN must exponentially back off ProbeRTT (got starts at {probe_starts:?})"
        );
        if probe_starts.len() == 2 {
            assert!(
                probe_starts[1] - probe_starts[0] >= 24_000,
                "second ProbeRTT must back off to >=25s gap, got {:?}",
                probe_starts
            );
        }
    }

    #[test]
    fn high_baseline_vpn_jitter_without_loss_preserves_budget() {
        let _lock = SQC_ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let _clean = SingleLoopEnvGuard::set(None);
        let t0 = Instant::now();
        let mut sqc = NetSqc::new(SqcRouteKind::DirectP2p, 10_000, TuningProfile::default());

        // Establish 260ms baseline RTT on VPN/5G, then inject 100ms jitter (<45% of 260ms = 117ms) with 0% loss.
        let _ = sqc.on_delay_gradient(
            DelayGradientSample {
                gradient_ms_per_s: 0.0,
                queue_delay_ms: 0.0,
                rtt_ms: 260.0,
                transport_loss_pct: 0.0,
                fec_unrec_frames: 0,
                local_drop_frames: 0,
                actual_bitrate_kbps: 6_000,
                bitrate_ceiling_kbps: 10_000,
            },
            t0,
        );
        let d = sqc.on_delay_gradient(
            DelayGradientSample {
                gradient_ms_per_s: 0.0,
                queue_delay_ms: 100.0,
                rtt_ms: 360.0,
                transport_loss_pct: 0.0,
                fec_unrec_frames: 0,
                local_drop_frames: 0,
                actual_bitrate_kbps: 6_000,
                bitrate_ceiling_kbps: 10_000,
            },
            t0 + Duration::from_millis(200),
        );
        assert_ne!(
            d.reason, "sqc_gradient_severe_cut",
            "100ms jitter on 260ms VPN baseline with 0% loss must not trigger severe cut"
        );
        assert!(
            d.total_budget_kbps >= 9_000,
            "budget must not collapse on baseline-proportional VPN jitter (got {})",
            d.total_budget_kbps
        );
    }
}
