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

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SqcRouteKind {
    LanDirect,
    DirectP2p,
    RelayBackup,
}

/// Network loss classification used to separate wireless/cellular random packet loss,
/// bottleneck queue-buildup congestion, and P2P/Relay path switches so random loss or path
/// migration never collapses bitrate to 1 Mbps.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LossRegime {
    Clean,
    RandomLoss,
    Congestion,
    PathSwitch,
    LocalBottleneck,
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

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct SqcDecision {
    pub total_budget_kbps: u32,
    pub video_bitrate_kbps: u32,
    pub fec_ratio: f32,
    pub step_down_operating_point: bool,
    pub reason: &'static str,
}

/// Feature flag `QLINK_S2_ANTI_OSC` (default ON; set `=0` to roll back Stage 2 anti-oscillation).
pub fn anti_osc_enabled() -> bool {
    std::env::var("QLINK_S2_ANTI_OSC")
        .map(|v| {
            let t = v.trim();
            t != "0" && !t.eq_ignore_ascii_case("false")
        })
        .unwrap_or(true)
}

/// Feature flag `QLINK_S4_WEAKNET_ADAPT` (default ON; set `=0` to roll back Stage 4 weak-net adaptation).
pub fn weaknet_adapt_enabled() -> bool {
    std::env::var("QLINK_S4_WEAKNET_ADAPT")
        .map(|v| {
            let t = v.trim();
            t != "0" && !t.eq_ignore_ascii_case("false")
        })
        .unwrap_or(true)
}

/// Sole authoritative owner of network bitrate budget + FEC overhead allocation (`NetSQC`).
pub struct NetSqc {
    route: SqcRouteKind,
    tuning: TuningProfile,
    anti_osc: bool,
    weaknet_adapt: bool,
    total_budget_kbps: u32,
    fec_ratio: f32,
    fec_floor: f32,
    effective_loss_pct: f32,
    baseline_rtt_ms: f64,
    prev_rtt_ms: f64,
    rtt_jitter_ewma: f64,
    rtt_q_ewma: f64,
    prev_rtt_q_ewma: f64,
    congestion_rtt_streak: u32,
    unrec_streak: u32,
    estimated_bw_kbps: f32,
    pre_drop_budget_kbps: Option<(u32, Instant)>,
    congestion_ceiling_kbps: Option<(u32, Instant)>,
    path_switch_grace_until: Option<Instant>,
    path_switch_upgraded: bool,
    osc_damp_level: u32,
    ramped_since_backoff: bool,
    clean_ramp_streak: u32,
    last_emitted_video_kbps: u32,
    last_regime: LossRegime,
    link_clean: bool,
    lan_loss_streak: u32,
    lan_rtt_streak: u32,
    clean_windows: u32,
    congestion_free_windows: u32,
    last_backoff_at: Option<Instant>,
    last_ramp_at: Option<Instant>,
}

impl NetSqc {
    pub fn new(route: SqcRouteKind, initial_kbps: u32, tuning: TuningProfile) -> Self {
        let init = initial_kbps.max(1_000);
        let weaknet_adapt = weaknet_adapt_enabled();
        let init_fec = if route == SqcRouteKind::LanDirect {
            0.0
        } else if weaknet_adapt {
            0.12
        } else {
            0.08
        };
        Self {
            route,
            tuning,
            anti_osc: anti_osc_enabled(),
            weaknet_adapt,
            total_budget_kbps: init,
            fec_ratio: init_fec,
            fec_floor: 0.0,
            effective_loss_pct: 0.0,
            baseline_rtt_ms: 0.0,
            prev_rtt_ms: 0.0,
            rtt_jitter_ewma: 0.0,
            rtt_q_ewma: 0.0,
            prev_rtt_q_ewma: 0.0,
            congestion_rtt_streak: 0,
            unrec_streak: 0,
            estimated_bw_kbps: init as f32,
            pre_drop_budget_kbps: None,
            congestion_ceiling_kbps: None,
            path_switch_grace_until: None,
            path_switch_upgraded: false,
            osc_damp_level: 0,
            ramped_since_backoff: false,
            clean_ramp_streak: 0,
            last_emitted_video_kbps: Self::video_bitrate_for_budget(init, init_fec),
            last_regime: LossRegime::Clean,
            link_clean: true,
            lan_loss_streak: 0,
            lan_rtt_streak: 0,
            clean_windows: 0,
            congestion_free_windows: 0,
            last_backoff_at: None,
            last_ramp_at: None,
        }
    }

    pub fn with_anti_osc(mut self, enabled: bool) -> Self {
        self.anti_osc = enabled;
        self
    }

    pub fn with_weaknet_adapt(mut self, enabled: bool) -> Self {
        self.weaknet_adapt = enabled;
        self
    }

    pub fn effective_loss_pct(&self) -> f32 {
        self.effective_loss_pct
    }

    pub fn is_congested(&self) -> bool {
        self.last_regime == LossRegime::Congestion
    }

    /// Bandwidth-estimated wire pacing ceiling (video + FEC) for `MicroPacer` (Stage 2 S2.3).
    /// Never exceeds `total_budget_kbps`, preventing router FIFO bursts above estimated capacity.
    pub fn pacing_wire_kbps(&self) -> u32 {
        let est_cap = (self.estimated_bw_kbps * 1.15).round().max(1_000.0) as u32;
        self.total_budget_kbps.min(est_cap).max(1_000)
    }

    fn record_congestion_ceiling(&mut self, prev: u32, post_backoff: u32, is_queue_congestion: bool, now: Instant) {
        if !self.anti_osc {
            return;
        }
        // Latch the rate `prev` that broke the link.
        // Stage 4 S4.5: under `weaknet_adapt`, only true `up -> down` ceiling reversals increment
        // `osc_damp_level` so a single transient dip (`down -> down` draining into a temporary 3M
        // throttle) never self-locks into 4s/8% slow recovery when bandwidth restores!
        let wall = prev.max(1_500);
        self.clean_ramp_streak = 0;
        if self.weaknet_adapt {
            if self.ramped_since_backoff {
                self.osc_damp_level = (self.osc_damp_level + 1).min(2);
                self.ramped_since_backoff = false;
                // If a fast-recovery leap (between 30%..85% of old pre-drop peak) hits a new lower
                // capacity ceiling (e.g. 20M -> 3M -> 8M partial recovery), retire the obsolete
                // 20M anchor and latch near `post_backoff` so we hold steady without another bounce.
                let retired_leap = self.pre_drop_budget_kbps.is_some_and(|(peak, _)| {
                    prev >= ((peak as f32) * 0.30) as u32 && prev <= ((peak as f32) * 0.85) as u32
                });
                let eff_wall = if retired_leap {
                    self.pre_drop_budget_kbps = None;
                    post_backoff.max(1_500)
                } else {
                    wall
                };
                self.congestion_ceiling_kbps = Some((
                    self.congestion_ceiling_kbps
                        .map_or(eff_wall, |(c, _)| eff_wall.min(c)),
                    now,
                ));
            }
            return;
        }
        let repeated_queue_drop = is_queue_congestion
            && self
                .congestion_ceiling_kbps
                .is_some_and(|(_, at)| now.saturating_duration_since(at) <= Duration::from_secs(12));
        if self.ramped_since_backoff || repeated_queue_drop {
            self.osc_damp_level = (self.osc_damp_level + 1).min(2);
            self.ramped_since_backoff = false;
        }
        self.congestion_ceiling_kbps = Some((
            self.congestion_ceiling_kbps
                .map_or(wall, |(c, _)| wall.min(c)),
            now,
        ));
    }

    /// Applies an 8% hysteresis deadband to steady-state `video_bitrate_kbps` updates while
    /// strictly preserving the wire-budget invariant `video_kbps * (1 + fec_ratio) <= budget`.
    fn emit_video_bitrate(&mut self, budget: u32, fec: f32, force_update: bool) -> u32 {
        let raw = Self::video_bitrate_for_budget(budget, fec);
        if !self.anti_osc || force_update || self.last_emitted_video_kbps == 0 {
            self.last_emitted_video_kbps = raw;
            return raw;
        }
        let prev = self.last_emitted_video_kbps;
        let wire_est = (prev as f32) * (1.0 + fec.clamp(0.0, 0.50));
        if wire_est > (budget as f32) + 2.0 {
            self.last_emitted_video_kbps = raw;
            return raw;
        }
        let rel_delta = (raw.abs_diff(prev) as f32) / (prev.max(1) as f32);
        if rel_delta < 0.08 {
            prev
        } else {
            self.last_emitted_video_kbps = raw;
            raw
        }
    }

    pub fn set_route(&mut self, route: SqcRouteKind) {
        self.route = route;
        self.lan_loss_streak = 0;
        self.lan_rtt_streak = 0;
        self.congestion_rtt_streak = 0;
        self.unrec_streak = 0;
        self.baseline_rtt_ms = 0.0;
        self.prev_rtt_ms = 0.0;
        self.rtt_jitter_ewma = 0.0;
        self.rtt_q_ewma = 0.0;
        self.prev_rtt_q_ewma = 0.0;
        self.pre_drop_budget_kbps = None;
        self.congestion_ceiling_kbps = None;
        self.path_switch_grace_until = None;
        self.path_switch_upgraded = false;
        self.osc_damp_level = 0;
        self.ramped_since_backoff = false;
        self.clean_ramp_streak = 0;
        self.link_clean = true;
        if route == SqcRouteKind::LanDirect {
            self.fec_ratio = 0.0;
            self.fec_floor = 0.0;
        }
        self.last_emitted_video_kbps =
            Self::video_bitrate_for_budget(self.total_budget_kbps, self.fec_ratio);
    }

    /// Stage 4 S4.1: Authoritative single-owner path-switch transition (`Direct <-> Relay`,
    /// `LAN <-> P2P`, or Wi-Fi <-> 5G roaming).
    /// Resets stale baseline RTT & ceiling latches from the old path and opens a 1.5s
    /// `LossRegime::PathSwitch` grace window so new-path RTT shifts never trigger false congestion collapse.
    pub fn on_path_switched(&mut self, new_route: SqcRouteKind, now: Instant) -> SqcDecision {
        let prev_route = self.route;
        let prev_budget = self.total_budget_kbps;
        if !self.weaknet_adapt {
            self.set_route(new_route);
            let video_bitrate_kbps = self.emit_video_bitrate(self.total_budget_kbps, self.fec_ratio, true);
            return SqcDecision {
                total_budget_kbps: self.total_budget_kbps,
                video_bitrate_kbps,
                fec_ratio: self.fec_ratio,
                step_down_operating_point: false,
                reason: "sqc_route_reset_legacy",
            };
        }

        let rank = |r: SqcRouteKind| -> u8 {
            match r {
                SqcRouteKind::RelayBackup => 0,
                SqcRouteKind::DirectP2p => 1,
                SqcRouteKind::LanDirect => 2,
            }
        };
        let upgraded = rank(new_route) > rank(prev_route);
        let downgraded = rank(new_route) < rank(prev_route);

        self.route = new_route;
        self.lan_loss_streak = 0;
        self.lan_rtt_streak = 0;
        self.congestion_rtt_streak = 0;
        self.unrec_streak = 0;
        self.baseline_rtt_ms = 0.0;
        self.prev_rtt_ms = 0.0;
        self.rtt_jitter_ewma = 0.0;
        self.rtt_q_ewma = 0.0;
        self.prev_rtt_q_ewma = 0.0;
        self.congestion_ceiling_kbps = None;
        self.osc_damp_level = 0;
        self.ramped_since_backoff = false;
        self.clean_ramp_streak = 0;
        self.last_backoff_at = None;
        self.last_regime = LossRegime::PathSwitch;
        // Downgrade/handover needs 1.5s RTT re-baseline grace (RTT jumps up);
        // Upgrade (Relay -> Direct / LAN) drops RTT immediately, so 500ms grace suffices.
        self.path_switch_grace_until = Some(
            now + Duration::from_millis(if upgraded { 500 } else { 1500 }),
        );
        self.path_switch_upgraded = upgraded;

        let reason = if downgraded {
            // Preserve pre-downgrade direct peak so returning to Direct P2P recovers in 1-2s!
            if self.pre_drop_budget_kbps.is_none() {
                self.pre_drop_budget_kbps = Some((prev_budget, now));
            }
            self.total_budget_kbps = ((prev_budget as f32) * 0.72)
                .round()
                .clamp(2_000.0, if new_route == SqcRouteKind::RelayBackup { 10_000.0 } else { 20_000.0 }) as u32;
            self.fec_ratio = self.fec_ratio.max(0.16).min(0.24);
            self.link_clean = false;
            self.clean_windows = 0;
            "sqc_path_switch_downgrade"
        } else if upgraded {
            if new_route == SqcRouteKind::LanDirect {
                self.fec_ratio = 0.0;
                self.fec_floor = 0.0;
            } else {
                self.fec_ratio = self.fec_ratio.clamp(0.08, 0.16);
            }
            // Give an immediate safe step toward remembered pre-drop direct peak on promotion.
            if let Some((peak, at)) = self.pre_drop_budget_kbps {
                if now.saturating_duration_since(at) <= Duration::from_secs(120) && peak > self.total_budget_kbps {
                    let target = ((peak as f32) * 0.78) as u32;
                    self.total_budget_kbps = self.total_budget_kbps.max(target);
                }
            } else {
                self.total_budget_kbps = ((self.total_budget_kbps as f32) * 1.25).round().min(20_000.0) as u32;
            }
            self.estimated_bw_kbps = self.estimated_bw_kbps.max(self.total_budget_kbps as f32);
            self.link_clean = true;
            self.clean_windows = 1;
            "sqc_path_switch_upgrade"
        } else {
            // Same-tier handover (e.g. Wi-Fi <-> 5G Direct P2P): hold rate with protective FEC while re-baselining RTT.
            if new_route != SqcRouteKind::LanDirect {
                self.fec_ratio = self.fec_ratio.max(0.14).min(0.24);
            }
            self.link_clean = false;
            self.clean_windows = 0;
            "sqc_path_switch_rebaseline"
        };

        emit_decision_trace(
            ControllerSource::Governor,
            DecisionParam::BitrateKbps,
            f64::from(prev_budget),
            f64::from(self.total_budget_kbps),
            reason,
            DecisionContext::default(),
        );
        let video_bitrate_kbps = self.emit_video_bitrate(self.total_budget_kbps, self.fec_ratio, true);
        SqcDecision {
            total_budget_kbps: self.total_budget_kbps,
            video_bitrate_kbps,
            fec_ratio: self.fec_ratio,
            step_down_operating_point: false,
            reason,
        }
    }

    /// Sets an authoritative FEC parity floor inside `NetSqc` so external callers never
    /// bypass single-owner wire-budget accounting (`video_kbps * (1 + fec_ratio) <= total_budget_kbps`).
    pub fn set_fec_floor(&mut self, floor: f32) {
        self.fec_floor = floor.clamp(0.0, 0.35);
        if self.fec_ratio < self.fec_floor {
            self.fec_ratio = self.fec_floor;
        }
    }

    pub fn is_link_clean(&self) -> bool {
        self.link_clean
    }

    pub fn last_regime(&self) -> LossRegime {
        self.last_regime
    }

    pub fn estimated_bw_kbps(&self) -> u32 {
        self.estimated_bw_kbps.round().max(1_000.0) as u32
    }

    pub fn current_budget_kbps(&self) -> u32 {
        self.total_budget_kbps
    }

    pub fn current_fec_ratio(&self) -> f32 {
        self.fec_ratio
    }

    pub fn sync_manual_bitrate(&mut self, kbps: u32) {
        let clamped = kbps.clamp(1_000, 50_000);
        self.total_budget_kbps = clamped;
        self.estimated_bw_kbps = clamped as f32;
        self.pre_drop_budget_kbps = None;
        self.congestion_ceiling_kbps = None;
        self.osc_damp_level = 0;
        self.ramped_since_backoff = false;
        self.clean_ramp_streak = 0;
        self.last_emitted_video_kbps = Self::video_bitrate_for_budget(clamped, self.fec_ratio);
    }

    /// Congestion-aware manual preset sync: on LAN or clean-queue WAN (`rtt_q_ewma < 25ms`) honors
    /// explicit manual presets (HD 12M / UHD 22M / Original 35M) immediately instead of trapping them
    /// under a stale `congestion_ceiling_kbps`; only clamps gently during active real queue buildup!
    pub fn sync_manual_bitrate_respecting_congestion(&mut self, desired_kbps: u32, is_lan: bool) -> u32 {
        let desired = desired_kbps.clamp(1_000, 50_000);
        if is_lan {
            self.sync_manual_bitrate(desired);
            return desired;
        }
        let actively_congested = self
            .last_backoff_at
            .is_some_and(|t| t.elapsed() < Duration::from_secs(6))
            && self.rtt_q_ewma >= 25.0;
        if actively_congested {
            let safe_cap = self
                .congestion_ceiling_kbps
                .map(|(c, _)| c)
                .unwrap_or(self.total_budget_kbps.saturating_mul(15) / 10)
                .max(3_000);
            let bounded = desired.min(safe_cap);
            self.total_budget_kbps = bounded;
            self.estimated_bw_kbps = self.estimated_bw_kbps.min(bounded as f32);
            self.last_emitted_video_kbps = Self::video_bitrate_for_budget(bounded, self.fec_ratio);
            return bounded;
        }
        // Queue is clean (e.g. flat-RTT 5G/Wi-Fi): clear stale congestion ceiling & oscillation latch
        // so clicking 超清 (22M) / 原画 (35M) visibly raises sharpness right away!
        self.congestion_ceiling_kbps = None;
        self.osc_damp_level = 0;
        self.pre_drop_budget_kbps = None;
        let bounded = if self.rtt_q_ewma < 15.0 {
            desired
        } else {
            desired.min(self.total_budget_kbps.saturating_mul(3).max(16_000))
        };
        self.total_budget_kbps = bounded;
        self.estimated_bw_kbps = self.estimated_bw_kbps.max(bounded as f32);
        self.last_emitted_video_kbps = Self::video_bitrate_for_budget(bounded, self.fec_ratio);
        bounded
    }

    /// Computes video bitrate after reserving FEC parity overhead so wire rate NEVER exceeds budget.
    #[inline]
    pub fn video_bitrate_for_budget(total_budget_kbps: u32, fec_ratio: f32) -> u32 {
        let denom = 1.0 + fec_ratio.clamp(0.0, 0.50);
        ((total_budget_kbps as f32) / denom).round().max(800.0) as u32
    }

    /// Unified send-side pressure signal (replaces direct `video_tx_task` mutations of `target_bitrate`!).
    /// Runs through `NetSqc` with `ControllerSource::Governor` so there is strictly ONE bitrate writer.
    pub fn on_send_pressure(&mut self, rtt_ms: f64, backlog_streak: u32, now: Instant) -> SqcDecision {
        let prev = self.total_budget_kbps;
        let min_cd = if self.anti_osc && backlog_streak < 3 && rtt_ms < 280.0 {
            Duration::from_millis(1200)
        } else {
            Duration::from_millis(800)
        };
        let cooled = self
            .last_backoff_at
            .is_none_or(|t| now.saturating_duration_since(t) >= min_cd);
        let mut reason = "send_pressure_hold";
        let mut changed = false;
        let rtt_q = if self.baseline_rtt_ms > 0.0 {
            (rtt_ms - self.baseline_rtt_ms).max(0.0)
        } else {
            rtt_ms
        };
        if self.route != SqcRouteKind::LanDirect && cooled && (rtt_ms >= 300.0 || backlog_streak >= 2) {
            let keep_peak = self
                .pre_drop_budget_kbps
                .is_some_and(|(_, at)| now.saturating_duration_since(at) <= Duration::from_secs(20));
            let was_sustained = !self.weaknet_adapt || self.congestion_free_windows >= 2;
            if !keep_peak && was_sustained {
                self.pre_drop_budget_kbps = Some((prev, now));
            }
            let factor = if self.anti_osc && rtt_q >= 220.0 {
                0.50
            } else if self.anti_osc && backlog_streak >= 3 && rtt_q >= 120.0 && self.total_budget_kbps > 2_500 {
                0.62
            } else if self.weaknet_adapt && self.anti_osc && self.ramped_since_backoff && rtt_q >= 55.0 {
                0.92
            } else if self.anti_osc && rtt_q >= 55.0 {
                0.85
            } else if self.anti_osc {
                0.94
            } else if backlog_streak >= 3 || rtt_ms >= 300.0 {
                0.72
            } else {
                0.80
            };
            self.total_budget_kbps = ((self.total_budget_kbps as f32) * factor).round().max(1_000.0) as u32;
            self.record_congestion_ceiling(prev, self.total_budget_kbps, rtt_q >= 55.0, now);
            self.estimated_bw_kbps = self.estimated_bw_kbps.min(self.total_budget_kbps as f32 * 1.05);
            self.last_backoff_at = Some(now);
            self.rtt_q_ewma = self.rtt_q_ewma.max(rtt_q);
            self.last_regime = LossRegime::Congestion;
            self.link_clean = false;
            self.clean_windows = 0;
            self.congestion_free_windows = 0;
            changed = true;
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
        let video_bitrate_kbps = self.emit_video_bitrate(self.total_budget_kbps, self.fec_ratio, changed);
        SqcDecision {
            total_budget_kbps: self.total_budget_kbps,
            video_bitrate_kbps,
            fec_ratio: self.fec_ratio,
            step_down_operating_point: false,
            reason,
        }
    }

    /// Evaluates one v2.0 3-domain telemetry window and returns the authoritative bitrate + FEC +
    /// operating-point decision.
    pub fn on_telemetry(&mut self, s: TelemetrySampleV2, now: Instant) -> SqcDecision {
        let ceiling = s.bitrate_ceiling_kbps.max(1_000);
        let in_path_switch_grace = self.weaknet_adapt
            && self.path_switch_grace_until.is_some_and(|u| now < u);
        if !in_path_switch_grace {
            self.path_switch_grace_until = None;
        }
        if s.rtt_ms > 0.0 && s.rtt_ms.is_finite() {
            if self.prev_rtt_ms > 0.0 {
                let rtt_diff = (s.rtt_ms - self.prev_rtt_ms).abs().min(200.0);
                self.rtt_jitter_ewma = self.rtt_jitter_ewma * 0.75 + rtt_diff * 0.25;
            }
            self.prev_rtt_ms = s.rtt_ms;
            if self.baseline_rtt_ms <= 0.0 {
                self.baseline_rtt_ms = s.rtt_ms;
            } else if in_path_switch_grace {
                // Fast physical RTT re-baselining during path-switch grace window so moving
                // from 20ms Direct -> 120ms Relay locks onto 120ms without false +100ms congestion!
                self.baseline_rtt_ms = (self.baseline_rtt_ms * 0.45 + s.rtt_ms * 0.55).min(600.0);
            } else if s.rtt_ms < self.baseline_rtt_ms {
                self.baseline_rtt_ms = self.baseline_rtt_ms * 0.8 + s.rtt_ms * 0.2;
            } else if s.rtt_ms < self.baseline_rtt_ms * 1.5 && self.baseline_rtt_ms < 600.0 {
                // Track true physical baseline RTT up to 600ms (overseas/proxy/satellite) while
                // never allowing multi-second bufferbloat spikes to poison `baseline_rtt_ms`!
                self.baseline_rtt_ms = (self.baseline_rtt_ms * 0.995 + s.rtt_ms * 0.005).min(600.0);
            }
        }
        let loss_clamped = s.transport_loss_pct.clamp(0.0, 50.0);
        self.effective_loss_pct = if loss_clamped >= self.effective_loss_pct {
            self.effective_loss_pct * 0.40 + loss_clamped * 0.60
        } else {
            self.effective_loss_pct * 0.78 + loss_clamped * 0.22
        };
        let rtt_delta = (s.rtt_ms - self.baseline_rtt_ms).max(0.0);
        self.prev_rtt_q_ewma = self.rtt_q_ewma;
        self.rtt_q_ewma = if self.rtt_q_ewma <= 0.0 {
            rtt_delta
        } else if self.weaknet_adapt && rtt_delta < self.rtt_q_ewma * 0.5 && rtt_delta < 15.0 {
            // Fast downward drain confirmation when queuing delay disappears after transient congestion.
            self.rtt_q_ewma * 0.20 + rtt_delta * 0.80
        } else {
            self.rtt_q_ewma * 0.65 + rtt_delta * 0.35
        };
        let rtt_q_slope = self.rtt_q_ewma - self.prev_rtt_q_ewma;
        if s.actual_bitrate_kbps >= 500
            && rtt_delta < 35.0
            && (s.transport_loss_pct < 2.0 || self.weaknet_adapt)
        {
            let delivery_frac = (1.0 - loss_clamped / 100.0).clamp(0.50, 1.0);
            let wire_obs = (s.actual_bitrate_kbps as f32) * (1.0 + self.fec_ratio) * delivery_frac;
            self.estimated_bw_kbps = self.estimated_bw_kbps * 0.75 + wire_obs * 0.25;
        }

        // 0. PathSwitch grace handling (Stage 4 S4.1): stabilize new-path baseline & FEC without
        //    false congestion collapse from old-path RTT jump; allow fast upgrade recovery if clean.
        if in_path_switch_grace {
            self.last_regime = LossRegime::PathSwitch;
            if self.route != SqcRouteKind::LanDirect {
                let target_fec = ((loss_clamped / 100.0) * 2.0 + 0.08)
                    .max(self.fec_floor)
                    .clamp(0.10, 0.28);
                self.fec_ratio = self.fec_ratio * 0.5 + target_fec * 0.5;
            }
            if self.path_switch_upgraded && loss_clamped < 2.0 && s.fec_unrec_frames == 0 {
                self.link_clean = true;
                self.clean_windows = self.clean_windows.saturating_add(1);
                let mut dec = self.maybe_ramp_up(s, ceiling, now);
                dec.reason = "sqc_path_switch_upgrade_ramp";
                return dec;
            }
            // Only cut inside grace if massive real queue explosion occurs on the new path itself.
            if !(rtt_q_slope >= 40.0 && s.fec_unrec_frames >= 6) {
                let out_budget = self.total_budget_kbps.min(ceiling);
                let video_bitrate_kbps = self.emit_video_bitrate(out_budget, self.fec_ratio, false);
                return SqcDecision {
                    total_budget_kbps: out_budget,
                    video_bitrate_kbps,
                    fec_ratio: self.fec_ratio,
                    step_down_operating_point: false,
                    reason: "sqc_path_switch_grace_hold",
                };
            }
        }

        // 1. Local Viewer decode/render bottleneck isolation:
        //    `local_drop_frames > 0` while transport loss is clean (< 0.5%) -> step down
        //    operating point (resolution/FPS) ONLY; NEVER inflate FEC or halve network bitrate!
        if s.local_drop_frames > 0 && s.transport_loss_pct < 0.5 && s.fec_unrec_frames == 0 {
            self.last_regime = LossRegime::LocalBottleneck;
            self.link_clean = false;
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

        // 2. Single-frame deadzone OR 100% FEC-absorbed ambient random loss (0 unrec, flat RTT):
        //    Prevents real 5G/WAN links with 4-10% ambient wireless shard loss (100% absorbed by FEC
        //    with flat queue delay) from resetting `clean_windows` every second and stalling ramp-up!
        let max_absorbed_loss = if self.weaknet_adapt {
            if rtt_delta < 18.0 && self.rtt_q_ewma < 18.0 {
                10.0
            } else {
                6.0
            }
        } else {
            2.5
        };
        let fec_absorbed_clean = self.route != SqcRouteKind::LanDirect
            && s.fec_unrec_frames == 0
            && s.transport_loss_pct < max_absorbed_loss
            && rtt_delta < 20.0;
        if (s.transport_loss_pct < self.tuning.single_frame_deadzone_loss_pct
            && s.fec_unrec_frames <= 1
            && rtt_delta < self.tuning.single_frame_deadzone_rtt_delta_ms)
            || fec_absorbed_clean
        {
            self.lan_loss_streak = 0;
            self.lan_rtt_streak = 0;
            self.congestion_rtt_streak = 0;
            self.unrec_streak = 0;
            self.last_regime = LossRegime::Clean;
            self.link_clean = true;
            self.clean_windows = self.clean_windows.saturating_add(1);
            self.congestion_free_windows = self.congestion_free_windows.saturating_add(1);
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
                self.link_clean = false;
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
            self.pre_drop_budget_kbps.get_or_insert((prev, now));
            let lan_lo = 2_000.0_f32.min(ceiling as f32);
            self.total_budget_kbps = ((self.total_budget_kbps as f32)
                * self.tuning.lan_gentle_backoff_factor)
                .round()
                .clamp(lan_lo, ceiling as f32) as u32;
            self.fec_ratio = (s.transport_loss_pct / 100.0 * 1.4).clamp(0.0, 0.15);
            self.lan_loss_streak = 0;
            self.lan_rtt_streak = 0;
            self.clean_windows = 0;
            self.last_regime = LossRegime::Congestion;
            self.link_clean = false;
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

        // 4. Distinguish Random Wireless/Cellular Loss vs Queue-Buildup Congestion Loss!
        //    - RandomLoss: loss/unrec occurs while queuing delay stays flat (`rtt_delta < 28ms`
        //      and `rtt_q_slope <= 6ms`). Absorb with proactive FEC within `total_budget_kbps`
        //      instead of collapsing bitrate by 30-50%!
        //    - Congestion: queuing delay builds (`rtt_delta >= 45ms` x2, `>= 90ms`, or loss+queue).
        //      Reduce `total_budget_kbps` proportionally and cap FEC <= 16% under severe collapse.
        if rtt_delta >= 45.0 {
            self.congestion_rtt_streak = self.congestion_rtt_streak.saturating_add(1);
        } else {
            self.congestion_rtt_streak = 0;
        }
        if s.fec_unrec_frames >= 2 {
            self.unrec_streak = self.unrec_streak.saturating_add(1);
        } else {
            self.unrec_streak = 0;
        }
        // True random wireless loss (1-10%) with flat RTT (`rtt_delta < 28ms`, `rtt_q_ewma < 25ms`)
        // is absorbed by binomial RS-FEC within the wire budget; congestion requires queuing delay
        // (`rtt_delta`), sustained unrecovered bursts with queue buildup, or heavy loss proving saturation.
        let is_congestion = if self.weaknet_adapt {
            let flat_queue = rtt_delta < 28.0 && self.rtt_q_ewma < 25.0 && rtt_q_slope <= 8.0;
            rtt_delta >= 90.0
                || self.congestion_rtt_streak >= 2
                || s.fec_unrec_frames >= 6
                || (s.transport_loss_pct >= 3.5 && rtt_delta >= 28.0)
                || (rtt_delta >= 55.0 && rtt_q_slope >= 12.0 && s.transport_loss_pct >= 1.5)
                || (!flat_queue && s.fec_unrec_frames >= 5)
                || (self.unrec_streak >= 3 && (rtt_delta >= 20.0 || s.transport_loss_pct >= 14.0))
        } else if self.anti_osc {
            rtt_delta >= 90.0
                || self.congestion_rtt_streak >= 2
                || s.fec_unrec_frames >= 5
                || (self.unrec_streak >= 2 && (rtt_delta >= 20.0 || s.transport_loss_pct >= 12.0))
                || (s.transport_loss_pct >= 3.5 && rtt_delta >= 28.0)
                || (rtt_delta >= 55.0 && rtt_q_slope >= 12.0 && s.transport_loss_pct >= 1.5)
        } else {
            rtt_delta >= 90.0
                || self.congestion_rtt_streak >= 2
                || s.fec_unrec_frames >= 5
                || (self.unrec_streak >= 2 && (rtt_delta >= 20.0 || s.transport_loss_pct >= 12.0))
                || (s.transport_loss_pct >= 3.5 && rtt_delta >= 28.0)
                || (rtt_delta >= 35.0 && rtt_q_slope >= 8.0)
        };

        self.link_clean = false;
        self.clean_windows = 0;

        if !is_congestion {
            // Pure random loss: protect with RS-FEC inside the existing wire budget!
            // Rise quickly so 5%-10% random loss gets full binomial protection in 1 tick; decay smoothly
            // in `maybe_ramp_up` so video bitrate never seesaws on ambient loss.
            self.last_regime = LossRegime::RandomLoss;
            if rtt_delta < 20.0 && s.fec_unrec_frames <= 1 {
                self.congestion_free_windows = self.congestion_free_windows.saturating_add(1);
            }
            let target_fec = if self.weaknet_adapt {
                ((s.transport_loss_pct / 100.0) * 2.4 + 0.06)
                    .max(self.fec_floor)
                    .clamp(0.10, 0.35)
            } else {
                ((s.transport_loss_pct / 100.0) * 1.9 + 0.04)
                    .max(self.fec_floor)
                    .clamp(0.10, 0.35)
            };
            let (old_w, new_w) = if self.weaknet_adapt && target_fec >= self.fec_ratio {
                (0.25, 0.75)
            } else if target_fec >= self.fec_ratio || !self.anti_osc {
                (0.4, 0.6)
            } else {
                (0.75, 0.25)
            };
            self.fec_ratio = (self.fec_ratio * old_w + target_fec * new_w)
                .max(self.fec_floor)
                .clamp(0.10, 0.35);
            let random_cooled = self
                .last_backoff_at
                .is_none_or(|t| now.saturating_duration_since(t) >= Duration::from_millis(2000));
            let prev = self.total_budget_kbps;
            let mut budget_trimmed = false;
            let need_trim = if self.weaknet_adapt {
                self.unrec_streak >= 2 && s.fec_unrec_frames >= 5
            } else {
                s.fec_unrec_frames >= 3 || s.transport_loss_pct >= 8.0
            };
            let reason = if random_cooled && need_trim {
                // Gentle -8% safety trim only on heavy unrecovered random bursts (never cliff-drop)
                self.pre_drop_budget_kbps.get_or_insert((prev, now));
                let rand_lo = 1_500.0_f32.min(ceiling as f32);
                self.total_budget_kbps = ((self.total_budget_kbps as f32) * 0.92)
                    .round()
                    .clamp(rand_lo, ceiling as f32) as u32;
                self.last_backoff_at = Some(now);
                budget_trimmed = true;
                emit_decision_trace(
                    ControllerSource::Governor,
                    DecisionParam::BitrateKbps,
                    f64::from(prev),
                    f64::from(self.total_budget_kbps),
                    "wan_random_loss_fec_shift",
                    DecisionContext {
                        rtt_ms: s.rtt_ms,
                        loss_percent: s.transport_loss_pct,
                        ..Default::default()
                    },
                );
                "wan_random_loss_fec_shift"
            } else {
                "wan_random_loss_fec_absorb"
            };
            let out_budget = self.total_budget_kbps.min(ceiling);
            let video_bitrate_kbps = self.emit_video_bitrate(out_budget, self.fec_ratio, budget_trimmed);
            return SqcDecision {
                total_budget_kbps: out_budget,
                video_bitrate_kbps,
                fec_ratio: self.fec_ratio,
                step_down_operating_point: false,
                reason,
            };
        }

        // True congestion response (bounded wire budget = video + FEC)
        self.last_regime = LossRegime::Congestion;
        let min_cooldown = if rtt_delta >= 180.0 {
            Duration::from_millis(900)
        } else {
            Duration::from_millis(1500)
        };
        let wan_cooled = self
            .last_backoff_at
            .is_none_or(|t| now.saturating_duration_since(t) >= min_cooldown);
        // Drain-phase double-backoff guard: if we already backed off within the last 3.5s and
        // queuing delay is actively draining rapidly, hold the reduced rate instead of plunging
        // far below real link capacity (e.g. 1450k on a 3M link).
        let queue_draining = self.weaknet_adapt
            && self
                .last_backoff_at
                .is_some_and(|t| now.saturating_duration_since(t) <= Duration::from_millis(3500))
            && rtt_q_slope <= -15.0
            && s.fec_unrec_frames <= 3;
        if !wan_cooled || queue_draining {
            let out_budget = self.total_budget_kbps.min(ceiling);
            let video_bitrate_kbps = self.emit_video_bitrate(out_budget, self.fec_ratio, false);
            return SqcDecision {
                total_budget_kbps: out_budget,
                video_bitrate_kbps,
                fec_ratio: self.fec_ratio,
                step_down_operating_point: false,
                reason: if queue_draining {
                    "wan_sqc_queue_drain_hold"
                } else {
                    "wan_sqc_backoff_cooldown_hold"
                },
            };
        }
        let prev = self.total_budget_kbps;
        // Preserve pre-congestion peak for fast recovery ONLY when `prev` was actually sustained
        // cleanly (never fast-recover back to a cold-start bitrate that failed on second 0!).
        let keep_prev_peak = self
            .pre_drop_budget_kbps
            .is_some_and(|(_, at)| now.saturating_duration_since(at) <= Duration::from_secs(20));
        let was_sustained = !self.weaknet_adapt || self.congestion_free_windows >= 2;
        if !keep_prev_peak && was_sustained {
            self.pre_drop_budget_kbps = Some((prev, now));
        }
        let severe = rtt_delta >= 130.0 || s.transport_loss_pct >= 10.0 || s.fec_unrec_frames >= 5;
        let factor = if self.anti_osc && (rtt_delta >= 120.0 || s.fec_unrec_frames >= 5) {
            0.62
        } else if severe {
            0.68
        } else if self.weaknet_adapt && self.ramped_since_backoff && rtt_delta < 95.0 {
            0.91
        } else {
            self.tuning.wan_loss_backoff_factor.max(0.78)
        };
        let cong_lo = 1_200u32.min(ceiling);
        let mut next_budget = ((self.total_budget_kbps as f32) * factor)
            .round()
            .clamp(cong_lo as f32, ceiling as f32) as u32;
        if s.actual_bitrate_kbps >= 1_000 && (s.actual_bitrate_kbps as f32) < (next_budget as f32) {
            // Pull oversized target closer to delivered BWE so queues actually drain
            let bwe_anchor = ((s.actual_bitrate_kbps as f32) * 1.10).max(cong_lo as f32) as u32;
            next_budget = next_budget.min(bwe_anchor.max(next_budget * 3 / 4));
        }
        self.total_budget_kbps = next_budget.clamp(cong_lo, ceiling);
        self.record_congestion_ceiling(prev, self.total_budget_kbps, true, now);
        if self.anti_osc {
            self.estimated_bw_kbps = self.estimated_bw_kbps.min(self.total_budget_kbps as f32 * 1.05);
        }
        // Congestion-collapse FEC guard: cap FEC <= 16% during severe queuing/loss so parity
        // never amplifies router FIFO bloat!
        let fec_cap = if rtt_delta >= 90.0 || s.transport_loss_pct >= 15.0 {
            0.16
        } else {
            0.28
        };
        self.fec_ratio = ((s.transport_loss_pct / 100.0) * 1.6)
            .max(self.fec_floor.min(fec_cap))
            .clamp(0.08, fec_cap);
        self.congestion_rtt_streak = 0;
        self.congestion_free_windows = 0;
        self.last_backoff_at = Some(now);
        emit_decision_trace(
            ControllerSource::Governor,
            DecisionParam::BitrateKbps,
            f64::from(prev),
            f64::from(self.total_budget_kbps),
            "wan_sqc_congestion_backoff",
            DecisionContext {
                rtt_ms: s.rtt_ms,
                loss_percent: s.transport_loss_pct,
                ..Default::default()
            },
        );
        let video_bitrate_kbps = self.emit_video_bitrate(self.total_budget_kbps, self.fec_ratio, true);
        SqcDecision {
            total_budget_kbps: self.total_budget_kbps,
            video_bitrate_kbps,
            fec_ratio: self.fec_ratio,
            step_down_operating_point: false,
            reason: "wan_sqc_congestion_backoff",
        }
    }

    fn maybe_ramp_up(&mut self, s: TelemetrySampleV2, ceiling: u32, now: Instant) -> SqcDecision {
        // Keep FEC floor protective of any ambient random loss (e.g. 1-2% on WAN) while ramping
        let fec_floor = if self.route == SqcRouteKind::LanDirect {
            self.fec_floor.min(0.15)
        } else {
            ((s.transport_loss_pct / 100.0) * 1.6)
                .max(self.fec_floor)
                .clamp(0.08, 0.24)
        };
        let fec_decay = if self.anti_osc { 0.92 } else { 0.85 };
        self.fec_ratio = (self.fec_ratio * fec_decay).max(fec_floor);
        if self.fec_ratio < 0.01 && self.route == SqcRouteKind::LanDirect && self.fec_floor < 0.01 {
            self.fec_ratio = 0.0;
        }

        let deep_dip = self
            .pre_drop_budget_kbps
            .is_some_and(|(peak, _)| self.total_budget_kbps < ((peak as f32) * 0.72) as u32);

        // Clear oscillation damping when cautious probing crosses above the latched ceiling
        // cleanly OR after sustained congestion-free probing past the steady ceiling hold window.
        if self.anti_osc {
            let cleared_past_ceiling = self.congestion_ceiling_kbps.is_some_and(|(c, _)| {
                let clear_thresh = if self.weaknet_adapt && deep_dip {
                    c
                } else {
                    ((c as f32) * 1.10) as u32
                };
                self.total_budget_kbps >= clear_thresh
                    && self.clean_windows >= if self.weaknet_adapt && deep_dip { 1 } else { 2 }
                    && self.rtt_q_ewma < 15.0
            });
            let sustained_clean_probe = if self.weaknet_adapt {
                self.congestion_ceiling_kbps.is_none_or(|(_, at)| {
                    now.saturating_duration_since(at) >= Duration::from_secs(60)
                }) && self.congestion_free_windows >= 12
                    && self.rtt_q_ewma < 12.0
                    && self.clean_ramp_streak >= 1
            } else {
                self.congestion_free_windows >= 8
                    && self.rtt_q_ewma < 15.0
                    && self.clean_ramp_streak >= 1
            };
            if cleared_past_ceiling || sustained_clean_probe {
                self.osc_damp_level = 0;
                self.congestion_ceiling_kbps = None;
            }
        }

        // Expire stale fast-recovery anchor after 45s (covers 15-30s congestion dips)
        if self
            .pre_drop_budget_kbps
            .is_some_and(|(_, at)| now.saturating_duration_since(at) > Duration::from_secs(45))
        {
            self.pre_drop_budget_kbps = None;
        }
        let fast_target = self
            .pre_drop_budget_kbps
            .map(|(peak, _)| {
                let frac = if self.weaknet_adapt { 0.90 } else { 0.85 };
                ((peak as f32) * frac) as u32
            })
            .unwrap_or(0);
        let mut eff_fast_target = fast_target;
        let mut ceiling_hold_active = false;
        let mut safe_ceiling_cap: Option<u32> = None;
        if self.anti_osc && self.osc_damp_level > 0 {
            if let Some((ceil_latch, latched_at)) = self.congestion_ceiling_kbps {
                let safe_latch = if self.weaknet_adapt && self.osc_damp_level <= 1 {
                    ((ceil_latch as f32) * 0.90) as u32
                } else {
                    ((ceil_latch as f32) * 0.82) as u32
                };
                eff_fast_target = eff_fast_target.min(safe_latch);
                // Hold steady at 88-90% of latched ceiling for 15s (was 60s, which trapped manual
                // recovery after transient 5G blips!) when NOT trapped in a deep temporary dip.
                if self.weaknet_adapt && !deep_dip {
                    let hold_window = Duration::from_secs(15);
                    if now.saturating_duration_since(latched_at) < hold_window {
                        ceiling_hold_active = true;
                        safe_ceiling_cap = Some(safe_latch);
                    }
                }
            }
        }
        // Treat `osc_damp_level` as suppressing recovery whenever we are NOT inside an active
        // deep-dip fast-recovery OR once we climb back within 78% of the latched ceiling.
        // This lets a transient dip (`14 Mbps -> 1.5 Mbps -> 20 Mbps`) recover in 1-2s while
        // immediately calming post-ceiling bounces (`!deep_dip` after retiring a stale peak).
        let damped_near_ceiling = self.anti_osc
            && self.osc_damp_level > 0
            && (!self.weaknet_adapt
                || !deep_dip
                || self.congestion_ceiling_kbps.is_none_or(|(c, _)| {
                    self.total_budget_kbps >= ((c as f32) * 0.78) as u32
                }));

        let in_fast_recovery = eff_fast_target > self.total_budget_kbps && self.rtt_q_ewma < 20.0;
        // Stage 4 S4.5: Probe-before-leap drain-confirmed fast recovery.
        // Only engage fast recovery after a genuine congestion dip (`budget < 0.72 * pre_drop`)
        // with confirmed empty queue (`rtt_q_ewma < 10ms`) and zero unrecovered loss.
        let rtt_delta_now = if self.baseline_rtt_ms > 0.0 {
            (s.rtt_ms - self.baseline_rtt_ms).max(0.0)
        } else {
            0.0
        };
        let max_clean_loss = if self.path_switch_upgraded { 3.5 } else { 2.2 };
        let drain_confirmed = self.weaknet_adapt
            && in_fast_recovery
            && (deep_dip || self.path_switch_upgraded)
            && !damped_near_ceiling
            && self.osc_damp_level <= 1
            && self.rtt_q_ewma < 8.0
            && rtt_delta_now < 8.0
            && s.fec_unrec_frames == 0
            && s.transport_loss_pct < max_clean_loss;

        // Post-backoff hold: 4s near latched ceiling, 2s baseline (keeps active dips calm,
        // while Step 2+3 finish in 900ms steps once probe confirms bottleneck cleared!).
        let hold_dur = if damped_near_ceiling {
            Duration::from_secs(4)
        } else if drain_confirmed {
            Duration::from_millis(self.tuning.fast_recovery_hold_ms.max(1800))
        } else {
            Duration::from_secs(2)
        };
        let hold_elapsed = self
            .last_backoff_at
            .is_none_or(|t| now.saturating_duration_since(t) >= hold_dur);
        let ramp_interval = if in_fast_recovery {
            if damped_near_ceiling {
                Duration::from_millis(2850)
            } else if drain_confirmed {
                if self.clean_ramp_streak == 1 {
                    Duration::from_millis(1400)
                } else {
                    Duration::from_millis(900)
                }
            } else {
                Duration::from_millis(950)
            }
        } else if self.anti_osc && self.osc_damp_level > 0 {
            Duration::from_millis(2850)
        } else {
            Duration::from_millis(1900)
        };
        let ramp_cooled = self
            .last_ramp_at
            .is_none_or(|t| now.saturating_duration_since(t) >= ramp_interval);
        let util = if s.actual_bitrate_kbps == 0 {
            1.0
        } else {
            s.actual_bitrate_kbps as f32 / self.total_budget_kbps.max(1) as f32
        };

        let min_clean_windows = if drain_confirmed && self.clean_ramp_streak >= 1 {
            1
        } else {
            2
        };
        let mut budget_changed = false;
        // Do NOT blindly inflate high bitrate caps on static screens where actual_bitrate < 55%,
        // EXCEPT when currently below 12 Mbps so static IDE/text desktops are never trapped in
        // low-bitrate QP-blur (1.5-3.1 Mbps) just because static pixels compress tightly!
        let util_ok = util >= self.tuning.ramp_up_utilization_floor
            || self.total_budget_kbps < 12_000;
        if self.clean_windows >= min_clean_windows
            && hold_elapsed
            && ramp_cooled
            && self.total_budget_kbps < ceiling
            && util_ok
        {
            let prev = self.total_budget_kbps;
            let (step, reason) = if in_fast_recovery {
                let gap = eff_fast_target.saturating_sub(self.total_budget_kbps);
                if drain_confirmed {
                    // Stage 4 S4.5: Progressive 3-stage drain-confirmed fast recovery (~2-3s):
                    // - Step 1 (`clean_ramp_streak == 0`): gentle +8% probe (<10% so an active dip
                    //   never causes oscillation reversals).
                    // - Step 2 (`clean_ramp_streak == 1`, after 1.4s clean probe hold): jump 38% of
                    //   remaining gap (~5.7M video / 6.4M wire -> fits cleanly inside an 8M partial recovery!).
                    // - Step 3 (`clean_ramp_streak >= 2`, queue still <10ms!): complete to `eff_fast_target`.
                    let s = if self.clean_ramp_streak == 0 {
                        ((self.total_budget_kbps as f32) * 0.08).round().max(120.0) as u32
                    } else if self.clean_ramp_streak == 1 && gap > 1_600 {
                        ((gap as f32) * 0.36).round().max(800.0) as u32
                    } else {
                        gap
                    };
                    (s.min(gap), "sqc_drain_confirmed_fast_recovery")
                } else {
                    let (pct, min_step) = if damped_near_ceiling {
                        (0.08, 140.0)
                    } else if self.anti_osc {
                        (0.32, 400.0)
                    } else {
                        (0.32, 1_200.0)
                    };
                    let s = ((self.total_budget_kbps as f32) * pct).max(min_step) as u32;
                    (
                        s.min(gap.max(140)),
                        "sqc_fast_recovery_ramp",
                    )
                }
            } else if ceiling_hold_active
                && safe_ceiling_cap.is_some_and(|cap| self.total_budget_kbps >= cap)
            {
                // Stage 4 anti-oscillation hold: stay rock-steady at 88% of latched ceiling
                // during the 20-30s hold window instead of repeatedly sawtoothing into the wall!
                (0, "sqc_ceiling_hold")
            } else {
                // Gentle probing below/across latched ceiling; only probe when queue is flat
                let pct = if self.anti_osc && self.osc_damp_level > 0 {
                    if self.rtt_q_ewma < 18.0 { 0.08 } else { 0.0 }
                } else {
                    0.06
                };
                if pct <= 0.0 {
                    (0, "sqc_ceiling_hold")
                } else {
                    let raw_step = ((self.total_budget_kbps as f32) * pct).max(140.0) as u32;
                    let bounded_step = if let Some(cap) = safe_ceiling_cap {
                        raw_step.min(cap.saturating_sub(self.total_budget_kbps))
                    } else {
                        raw_step
                    };
                    (bounded_step, "sqc_clean_ramp_up")
                }
            };
            self.total_budget_kbps = (self.total_budget_kbps + step).min(ceiling);
            if self.weaknet_adapt
                && fast_target > 0
                && self.total_budget_kbps >= ((fast_target as f32) * 0.96) as u32
            {
                self.path_switch_upgraded = false;
                if let Some((peak, _)) = self.pre_drop_budget_kbps.take() {
                    // Hold calmly near the remembered pre-drop ceiling after fast recovery completes
                    // instead of immediately overshooting back into the same capacity wall!
                    if self.anti_osc {
                        self.osc_damp_level = self.osc_damp_level.max(1);
                        self.congestion_ceiling_kbps = Some((
                            self.congestion_ceiling_kbps
                                .map_or(peak, |(c, _)| c.max(peak)),
                            now,
                        ));
                    }
                }
            }
            self.last_ramp_at = Some(now);
            budget_changed = self.total_budget_kbps != prev;
            if budget_changed {
                self.ramped_since_backoff = true;
                self.clean_ramp_streak = self.clean_ramp_streak.saturating_add(1);
                emit_decision_trace(
                    ControllerSource::Governor,
                    DecisionParam::BitrateKbps,
                    f64::from(prev),
                    f64::from(self.total_budget_kbps),
                    reason,
                    DecisionContext {
                        rtt_ms: s.rtt_ms,
                        loss_percent: s.transport_loss_pct,
                        ..Default::default()
                    },
                );
            }
        }

        let out_budget = self.total_budget_kbps.min(ceiling);
        let video_bitrate_kbps = self.emit_video_bitrate(out_budget, self.fec_ratio, budget_changed);
        SqcDecision {
            total_budget_kbps: out_budget,
            video_bitrate_kbps,
            fec_ratio: self.fec_ratio,
            step_down_operating_point: false,
            reason: "sqc_clean_hold_or_ramp",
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

    pub fn set_recent_input_wake(&mut self, active: bool) {
        self.selector.set_recent_input_wake(active);
    }

    pub fn set_degrade_order(&mut self, order: crate::tuning::DegradeOrder) {
        self.selector.set_degrade_order(order);
    }

    pub fn step_down_for_decoder_pressure(&mut self, now: Instant) -> bool {
        let changed = self.selector.step_down_for_decoder_pressure(now);
        if changed {
            self.recorder
                .record(ControlOwner::EncodeSqc, ControlVariable::Resolution, now);
        }
        changed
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
    fn distinguishes_random_wireless_loss_from_congestion_and_fast_recovers() {
        let t0 = Instant::now();
        let mut sqc = NetSqc::new(SqcRouteKind::DirectP2p, 12_000, TuningProfile::default());
        // Establish baseline RTT = 40ms
        let _ = sqc.on_telemetry(
            TelemetrySampleV2 {
                transport_loss_pct: 0.0,
                fec_unrec_frames: 0,
                local_drop_frames: 0,
                rtt_ms: 40.0,
                actual_bitrate_kbps: 10_000,
                bitrate_ceiling_kbps: 20_000,
            },
            t0,
        );
        // 1. Random wireless loss (5% loss, flat RTT=44ms, rtt_q=4ms): must absorb via FEC, NOT slash budget!
        let d_rand = sqc.on_telemetry(
            TelemetrySampleV2 {
                transport_loss_pct: 5.0,
                fec_unrec_frames: 1,
                local_drop_frames: 0,
                rtt_ms: 44.0,
                actual_bitrate_kbps: 10_000,
                bitrate_ceiling_kbps: 20_000,
            },
            t0 + Duration::from_secs(1),
        );
        assert_eq!(sqc.last_regime(), LossRegime::RandomLoss);
        assert_eq!(d_rand.total_budget_kbps, 12_000, "random loss without queue buildup must preserve budget");
        assert!(d_rand.fec_ratio >= 0.11, "random loss should boost FEC parity");

        // 2. True congestion (5% loss + 110ms RTT queue): must cut budget and cap FEC <= 16%
        let d_cong = sqc.on_telemetry(
            TelemetrySampleV2 {
                transport_loss_pct: 5.0,
                fec_unrec_frames: 3,
                local_drop_frames: 0,
                rtt_ms: 150.0,
                actual_bitrate_kbps: 9_000,
                bitrate_ceiling_kbps: 20_000,
            },
            t0 + Duration::from_secs(3),
        );
        assert_eq!(sqc.last_regime(), LossRegime::Congestion);
        assert!(d_cong.total_budget_kbps < 10_000, "congestion must reduce budget");
        assert!(d_cong.fec_ratio <= 0.16, "severe queue congestion must cap FEC <= 16%");

        // 3. Fast recovery once link clears: climbs back toward 85% of pre-drop (10,200 kbps) in <= 6s
        let mut last = d_cong;
        for sec in 4..=10u64 {
            last = sqc.on_telemetry(
                TelemetrySampleV2 {
                    transport_loss_pct: 0.0,
                    fec_unrec_frames: 0,
                    local_drop_frames: 0,
                    rtt_ms: 41.0,
                    actual_bitrate_kbps: last.video_bitrate_kbps,
                    bitrate_ceiling_kbps: 20_000,
                },
                t0 + Duration::from_secs(sec),
            );
        }
        assert!(sqc.is_link_clean());
        assert!(
            last.total_budget_kbps >= 10_200,
            "fast recovery should restore >=85% of pre-drop budget within 6s, got {}",
            last.total_budget_kbps
        );
    }

    #[test]
    fn dec8_manual_switch_on_congested_wan_preserves_ceiling() {
        let mut sqc = NetSqc::new(SqcRouteKind::DirectP2p, 10_000, crate::tuning::TuningProfile::default());
        let t0 = Instant::now();
        let _ = sqc.on_send_pressure(450.0, 3, t0);
        let after_pressure = sqc.current_budget_kbps();
        assert!(after_pressure < 10_000);
        // Switching to 35M Original on congested WAN must NOT blast 35 Mbps immediately!
        let bounded = sqc.sync_manual_bitrate_respecting_congestion(35_000, false);
        assert!(
            bounded <= after_pressure.saturating_mul(2),
            "congested WAN preset switch must stay bounded near safe ceiling, got {bounded} (after_pressure={after_pressure})"
        );
        // On LAN, switching to 35M Original still jumps immediately.
        let lan_jump = sqc.sync_manual_bitrate_respecting_congestion(35_000, true);
        assert_eq!(lan_jump, 35_000);
    }

    #[test]
    fn manual_uhd_and_original_break_out_of_stale_ceiling_on_flat_rtt_5g() {
        let mut sqc = NetSqc::new(SqcRouteKind::DirectP2p, 10_000, crate::tuning::TuningProfile::default());
        let t0 = Instant::now();
        // Transient congestion drops budget and latches a ceiling
        let _ = sqc.on_send_pressure(280.0, 3, t0);
        assert!(sqc.current_budget_kbps() < 10_000);
        // Queue drains completely on flat-RTT 80ms 5G (5% ambient RF loss absorbed by FEC)
        for i in 1..=6 {
            let _ = sqc.on_telemetry(
                TelemetrySampleV2 {
                    transport_loss_pct: 4.5,
                    fec_unrec_frames: 0,
                    local_drop_frames: 0,
                    rtt_ms: 80.0,
                    actual_bitrate_kbps: 1_500,
                    bitrate_ceiling_kbps: 35_000,
                },
                t0 + Duration::from_secs(i),
            );
        }
        // User explicitly clicks 超清 (22M) and 原画 (35M) -> MUST break out of stale ceiling!
        let uhd = sqc.sync_manual_bitrate_respecting_congestion(22_000, false);
        assert!(uhd >= 16_000, "flat-RTT manual UHD must not stay trapped at 3M; got {uhd}");
        let orig = sqc.sync_manual_bitrate_respecting_congestion(35_000, false);
        assert!(orig >= 22_000, "flat-RTT manual Original must break out cleanly; got {orig}");
    }

    #[test]
    fn flat_rtt_5g_with_8pct_fec_absorbed_random_loss_ramps_up_smoothly() {
        let mut sqc = NetSqc::new(SqcRouteKind::DirectP2p, 2_400, crate::tuning::TuningProfile::default());
        let t0 = Instant::now();
        for i in 1..=14 {
            let cur = sqc.current_budget_kbps();
            let _ = sqc.on_telemetry(
                TelemetrySampleV2 {
                    transport_loss_pct: 8.5,
                    fec_unrec_frames: 0,
                    local_drop_frames: 0,
                    rtt_ms: 80.0,
                    actual_bitrate_kbps: cur.saturating_mul(9) / 10,
                    bitrate_ceiling_kbps: 22_000,
                },
                t0 + Duration::from_secs(i),
            );
        }
        assert!(
            sqc.current_budget_kbps() > 3_500,
            "100% FEC-absorbed 8.5% flat-RTT 5G random loss must ramp up; stuck at {}",
            sqc.current_budget_kbps()
        );
    }
}
