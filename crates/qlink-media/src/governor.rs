//! Send-side congestion controller (Governor) + dynamic FEC parity advisor.
//!
//! Incorporates the field-proven hysteresis logic from `uu-remote-linux`:
//! - Tracks dynamic `base_rtt_ms` so long-haul paths aren't penalized as congested.
//! - Requires 2 consecutive RTT-inflation reports to prevent Wi-Fi jitter sawtooth.
//! - Remembers `broken_at` and caps recovery at 90%, probing upward every 60 s.
//! - Walks an adaptive FPS ladder `[144..5]` when already at the 800 kbps bitrate floor.
//! - Recommends adaptive Reed-Solomon FEC parity ratio (0% on LAN -> 10%..35% on lossy links).

use std::time::{Duration, Instant};

/// Hard weak-signal readability floor (1.2 Mbps keeps 720p@24-30fps desktop text legible
/// instead of collapsing into 500 kbps unreadable mosaic).
pub const FLOOR_KBPS: u32 = 1_200;
pub const AUTO_CEILING_KBPS: u32 = 16_000;
const FPS_LADDER: [u32; 15] = [240, 165, 144, 120, 90, 60, 45, 30, 24, 20, 15, 12, 10, 8, 5];

const DECREASE_AFTER: Duration = Duration::from_secs(3);
const INCREASE_AFTER: Duration = Duration::from_secs(3);
const PROBE_AFTER: Duration = Duration::from_secs(25);
const RECOVERY_AFTER_DECREASE: Duration = Duration::from_secs(5);
const MIN_STEP_KBPS: u32 = 500;

const CONGESTION_LOSS_PERCENT: f32 = 10.0;
const SOFT_LOSS_PERCENT: f32 = 4.5;
const CLEAN_LOSS_PERCENT: f32 = 2.5;
const CONGESTION_RTT_MS: f64 = 180.0;
const CLEAN_RTT_MS: f64 = 110.0;
/// Proactive bufferbloat guard: +35ms on low-RTT wired WAN (<50ms base), widened to +65ms on
/// high-RTT 5G/cellular links (>=50ms base) so normal cellular radio jitter never triggers a rollercoaster.
const CONGESTION_QUEUE_MS: f64 = 35.0;
const CELLULAR_CONGESTION_QUEUE_MS: f64 = 65.0;
const CLEAN_QUEUE_MS: f32 = 30.0;
const CELLULAR_CLEAN_QUEUE_MS: f64 = 50.0;
const RTT_CONFIRMATIONS: u8 = 2;
const CELLULAR_RTT_CONFIRMATIONS: u8 = 4;
const SEVERE_RTT_CONFIRMATIONS: u8 = 4;
/// Periodically refresh base RTT baseline every 45s so a path/route change never sticks to a stale floor.
const BASE_RTT_REFRESH: Duration = Duration::from_secs(45);

#[derive(Debug, Default, PartialEq)]
pub struct GovernorDecision {
    pub bitrate_kbps: Option<u32>,
    pub fps: Option<Option<u32>>,
    pub fec_parity_ratio: f32,
}

#[derive(Default)]
pub struct Governor {
    cap: Option<u32>,
    fps: Option<u32>,
    applied: Option<Instant>,
    rtt_over: u8,
    severe_rtt_over: u8,
    clean_streak: u8,
    decreased_at: Option<Instant>,
    broken_at: Option<(u32, Instant)>,
    loss_at: Option<Instant>,
    base_rtt_ms: Option<f64>,
    base_rtt_updated_at: Option<Instant>,
    smoothed_loss: f32,
    /// Minimum RS-FEC parity ratio on non-LAN paths (phone-hotspot / cellular uplinks suffer bursty
    /// single-packet loss that telemetry only reports one RTT later).
    fec_floor: f32,
    /// Direct low-RTT path (LAN / IPv6 / P2P): ramp up faster (2 s gate, +50%) instead of 4 s / +25%.
    fast_ramp: bool,
}

/// Auto-quality bitrate ceiling per route. Relay keeps a bounded 16 Mbps cap; direct paths may
/// climb to near-lossless quality.
pub fn auto_ceiling_for(is_lan: bool, is_direct: bool) -> u32 {
    if is_lan {
        80_000
    } else if is_direct {
        50_000
    } else {
        AUTO_CEILING_KBPS
    }
}

/// Auto/Smart mode readability floor per route so desktop text stays crisp instead of collapsing
/// into mosaic under mild wireless jitter (extreme sustained collapse may still drain to `FLOOR_KBPS`).
pub fn auto_readability_floor_for(is_lan: bool, is_direct: bool) -> u32 {
    if is_lan {
        6_000
    } else if is_direct {
        2_500
    } else {
        2_000
    }
}

impl Governor {
    /// Enables the faster increase profile for direct (non-relay) paths.
    pub fn set_fast_ramp(&mut self, on: bool) {
        self.fast_ramp = on;
    }

    /// Syncs the controller with the bitrate the encoder is actually using. Without this the first
    /// `observe` assumes `current == ceiling` and never ramps up from the session's start bitrate.
    pub fn sync_current(&mut self, kbps: u32) {
        self.cap = Some(kbps.max(FLOOR_KBPS));
    }

    /// Resets stale congestion ceilings when the user explicitly selects a new quality preset or
    /// bitrate slider mid-session so the requested bitrate takes effect immediately.
    pub fn on_manual_target_change(&mut self, kbps: u32) {
        self.cap = Some(kbps.max(FLOOR_KBPS));
        self.broken_at = None;
        self.decreased_at = None;
        self.applied = None;
        self.rtt_over = 0;
        self.severe_rtt_over = 0;
        self.clean_streak = 0;
    }

    /// Clears Governor FPS ladder suppression on explicit user FPS switch or Super-Res exit
    /// so stale transient drops can never trap FPS below the requested ceiling.
    pub fn on_manual_fps_reset(&mut self) {
        self.fps = None;
        self.loss_at = None;
        self.broken_at = None;
        self.decreased_at = None;
        self.applied = None;
        self.rtt_over = 0;
        self.severe_rtt_over = 0;
        self.clean_streak = 0;
    }

    /// Preserves manual-tier ceiling when the host policy intentionally rejects a transient backoff,
    /// preventing `broken_at * 0.90` (e.g. 14M * 0.9 = 12.6M) from poisoning future recovery.
    pub fn on_manual_hold(&mut self, current_kbps: u32) {
        self.cap = Some(current_kbps.max(FLOOR_KBPS));
        self.broken_at = None;
        self.decreased_at = None;
        self.rtt_over = 0;
        self.severe_rtt_over = 0;
    }

    /// Sets the dynamic FEC parity floor (clamped to `0.0..=0.30`).
    /// Honored on both WAN/5G and lossy Wi-Fi/hotspot LAN; wired LAN leaves floor at `0.0`.
    pub fn set_fec_floor(&mut self, floor: f32) {
        self.fec_floor = floor.clamp(0.0, 0.50);
    }

    /// Phase 2.2: Resets stale path RTT/congestion memory after a Relay <-> P2P hot path switch.
    /// Prevents old Relay high-RTT baseline or `broken_at` cap from throttling the newly promoted P2P/LAN link!
    pub fn on_path_switched(&mut self, is_lan: bool, is_direct: bool) {
        self.base_rtt_ms = None;
        self.base_rtt_updated_at = None;
        self.rtt_over = 0;
        self.severe_rtt_over = 0;
        self.clean_streak = 0;
        self.broken_at = None;
        self.decreased_at = None;
        self.loss_at = None;
        self.applied = None;
        self.smoothed_loss = 0.0;
        self.fast_ramp = is_lan || is_direct;
        if is_lan {
            self.fec_floor = 0.0;
        }
    }

    /// Computes recommended RS-FEC parity ratio from recent smoothed loss.
    /// Graduated parity headroom keeps 5G/WAN overhead lean at mild 1-4% loss (8-12% instead of 25%)
    /// so video bitrate isn't starved while preserving strong 0-RTT burst recovery under heavy loss.
    pub fn recommended_fec_ratio(loss_percent: f32, is_lan: bool) -> f32 {
        if is_lan && loss_percent < 0.2 {
            return 0.0;
        }
        if loss_percent < 0.5 {
            0.0
        } else if loss_percent < 2.0 {
            0.08
        } else if loss_percent < 4.0 {
            0.12
        } else if loss_percent < 7.0 {
            0.18
        } else if loss_percent < 10.0 {
            0.26
        } else {
            0.35
        }
    }

    pub fn observe(
        &mut self,
        loss_percent: f32,
        rtt_ms: Option<f64>,
        ceiling_kbps: u32,
        current_fps: u32,
        ceiling_fps: u32,
        fps_adapt_enabled: bool,
        is_lan: bool,
        now: Instant,
    ) -> GovernorDecision {
        self.smoothed_loss = self.smoothed_loss * 0.6 + loss_percent.max(0.0) * 0.4;
        let fec_parity_ratio =
            Self::recommended_fec_ratio(self.smoothed_loss.max(loss_percent), is_lan)
                .max(self.fec_floor);

        let current = self.cap.map_or(ceiling_kbps, |c| c.min(ceiling_kbps));
        if let Some(rtt) = rtt_ms.filter(|r| r.is_finite() && *r > 0.0) {
            let stale = self
                .base_rtt_updated_at
                .is_some_and(|at| now.duration_since(at) >= BASE_RTT_REFRESH);
            // Never let a congestion / bufferbloat spike poison `base_rtt_ms` upward during a
            // periodic 45s refresh — only refresh upward when the link is genuinely clean and
            // RTT is close to the tracked baseline (never hardcode an absolute 160ms ceiling
            // that breaks 240ms+ cross-region / overseas links!).
            let can_refresh_up = stale
                && loss_percent < CLEAN_LOSS_PERCENT
                && self.base_rtt_ms.is_none_or(|b| rtt < (b * 1.35).max(b + 35.0));
            if self.base_rtt_ms.is_none_or(|b| rtt <= b) {
                self.base_rtt_ms = Some(rtt);
                self.base_rtt_updated_at = Some(now);
            } else if can_refresh_up {
                let prev = self.base_rtt_ms.unwrap_or(rtt);
                // Blend slowly upward (25%) so a brief jitter blip cannot mask real queuing delay.
                self.base_rtt_ms = Some(prev * 0.75 + rtt * 0.25);
                self.base_rtt_updated_at = Some(now);
            }
        }
        let base = self.base_rtt_ms.unwrap_or(0.0);
        let is_high_rtt_cellular = !is_lan && base >= 50.0;
        let clean_queue = if is_high_rtt_cellular {
            CELLULAR_CLEAN_QUEUE_MS
        } else {
            f64::from(CLEAN_QUEUE_MS)
        };
        let clean_rtt = if base > 0.0 {
            (base + clean_queue).max(25.0)
        } else {
            CLEAN_RTT_MS
        };

        let queue_thresh = if is_high_rtt_cellular {
            CELLULAR_CONGESTION_QUEUE_MS
        } else {
            CONGESTION_QUEUE_MS
        };
        let rtt_knee = if base > 0.0 {
            (base + queue_thresh).max(55.0)
        } else {
            CONGESTION_RTT_MS
        };
        self.rtt_over = if rtt_ms.is_some_and(|r| r >= rtt_knee) {
            self.rtt_over.saturating_add(1)
        } else {
            0
        };
        // Severe RTT must be judged by queuing delta above `base_rtt_ms`, NOT an absolute
        // 260ms ceiling that permanently traps 240-350ms physical RTT links at 1000kbps!
        let raw_severe_rtt = rtt_ms.is_some_and(|r| {
            if base > 0.0 {
                r >= base + 120.0
            } else {
                r >= 450.0
            }
        });
        // Require consecutive severe RTT samples so a single 200ms 5G radio blip NEVER halves bitrate!
        self.severe_rtt_over = if raw_severe_rtt {
            self.severe_rtt_over.saturating_add(1)
        } else {
            0
        };
        let severe_rtt = self.severe_rtt_over >= SEVERE_RTT_CONFIRMATIONS;
        let severe_loss = loss_percent >= CONGESTION_LOSS_PERCENT || severe_rtt;
        let rtt_req = if is_high_rtt_cellular {
            CELLULAR_RTT_CONFIRMATIONS
        } else {
            RTT_CONFIRMATIONS
        };
        let soft_congested =
            loss_percent >= SOFT_LOSS_PERCENT || self.rtt_over >= rtt_req;
        let congested = severe_loss || soft_congested;
        // Congestion-collapse & low-bitrate FEC guard: when massive loss (>=20%), RTT queue
        // explosion, or low bitrate (<=3 Mbps) occurs, piling +44-50% extra FEC parity onto a
        // constrained link inflates IDRs and worsens latency. Cap FEC so bitrate backoff drains cleanly.
        // Only after emergency source reduction is visible on the next tick.
        // Both ends of the queue must agree that the path has drained.
        let fec_parity_ratio = if self.fec_floor >= 0.50 && !is_lan && current <= 1_200
            && self.rtt_over == 0 && !severe_rtt
        {
            0.50
        } else if loss_percent >= 20.0
            || severe_rtt
            || (loss_percent >= 12.0 && self.rtt_over >= 1)
        {
            fec_parity_ratio.min(0.16)
        } else if !is_lan && current <= 3_000 {
            fec_parity_ratio.min(0.18)
        } else {
            fec_parity_ratio
        };
        let settled = self
            .decreased_at
            .is_none_or(|at| now.duration_since(at) >= RECOVERY_AFTER_DECREASE);
        let clean = loss_percent < CLEAN_LOSS_PERCENT
            && rtt_ms.is_none_or(|r| r < clean_rtt)
            && settled;

        if congested {
            self.rtt_over = 0;
            self.severe_rtt_over = 0;
            self.clean_streak = 0;
            self.broken_at = Some((current, now));
            if severe_loss || loss_percent >= SOFT_LOSS_PERCENT {
                self.loss_at = Some(now);
            }
            // Catastrophic packet loss (>=10%) halves immediately; transient 5G RTT spikes or
            // moderate wireless loss (4.5..10%) step down smoothly by -20% (with a 2.5s hold gate)
            // so 5G/P2P/Wi-Fi never suffers violent bitrate/FPS rollercoaster drops!
            let catastrophic_loss = loss_percent >= CONGESTION_LOSS_PERCENT;
            let reduced = if catastrophic_loss {
                (current / 2).max(FLOOR_KBPS).min(current)
            } else {
                (current * 4 / 5).max(FLOOR_KBPS).min(current)
            };
            let gate = if loss_percent >= 20.0 {
                Duration::from_millis(800)
            } else if catastrophic_loss {
                DECREASE_AFTER
            } else {
                Duration::from_millis(2500)
            };
            let can_decrease = self
                .decreased_at
                .is_none_or(|at| now.duration_since(at) >= gate);
            // Prioritize readability under congestion: once bitrate approaches the readability
            // band (<= 3 Mbps on non-LAN, <= 6 Mbps on LAN) and FPS is still > 30, step FPS down
            // immediately alongside/before crushing bitrate further so per-frame bpp doubles!
            let fps_relief_thresh = if is_lan { 6_000 } else { 3_000 };
            let fps_relief = if fps_adapt_enabled
                && reduced <= fps_relief_thresh
                && current_fps > 30
            {
                let next_down = FPS_LADDER
                    .iter()
                    .filter(|&&s| s < current_fps && s >= 30)
                    .max()
                    .copied();
                self.step_fps(next_down, Duration::from_millis(1500), now).map(Some)
            } else {
                None
            };
            if reduced != current && can_decrease {
                self.decreased_at = Some(now);
                self.applied = Some(now);
                self.cap = Some(reduced);
                return GovernorDecision {
                    bitrate_kbps: Some(reduced),
                    fps: fps_relief,
                    fec_parity_ratio,
                };
            }
            if fps_relief.is_some() {
                return GovernorDecision {
                    bitrate_kbps: None,
                    fps: fps_relief,
                    fec_parity_ratio,
                };
            }
            if current <= FLOOR_KBPS {
                self.decreased_at = Some(now);
            }
            if fps_adapt_enabled && current <= FLOOR_KBPS {
                let next_down = FPS_LADDER.iter().filter(|&&s| s < current_fps).max().copied();
                if let Some(step) = self.step_fps(next_down, DECREASE_AFTER, now) {
                    return GovernorDecision {
                        bitrate_kbps: None,
                        fps: Some(Some(step)),
                        fec_parity_ratio,
                    };
                }
            }
            return GovernorDecision {
                fec_parity_ratio,
                ..Default::default()
            };
        }

        if clean {
            self.clean_streak = self.clean_streak.saturating_add(1);
            // Hold `broken_at * 0.90` steady across 25 clean 5Hz ticks (~5s) instead of 4 ticks (0.8s)
            // so 5G/P2P stabilizes smoothly below its true uplink ceiling without sawtooth oscillation!
            if self.clean_streak >= 25 && self.broken_at.is_some() {
                self.broken_at = None;
            }
            let effective_aim = self
                .broken_at
                .filter(|(_, at)| now.duration_since(*at) < PROBE_AFTER)
                .map_or(ceiling_kbps, |(broken, _)| {
                    (broken * 9 / 10).max(FLOOR_KBPS).min(ceiling_kbps)
                });
            let (step, gate) = if self.fast_ramp {
                ((current / 2).max(MIN_STEP_KBPS), INCREASE_AFTER / 2)
            } else {
                ((current / 4).max(MIN_STEP_KBPS), INCREASE_AFTER)
            };
            let target = (current + step).min(effective_aim.max(current));
            if let Some(cap) = self.apply(target, current, gate, now) {
                return GovernorDecision {
                    bitrate_kbps: Some(cap),
                    fps: None,
                    fec_parity_ratio,
                };
            }
        }

        let quiet = self.loss_at.is_none_or(|at| now.duration_since(at) >= PROBE_AFTER);
        if fps_adapt_enabled && self.fps.is_some() && quiet {
            if current_fps >= ceiling_fps {
                self.fps = None;
                return GovernorDecision {
                    bitrate_kbps: None,
                    fps: Some(None),
                    fec_parity_ratio,
                };
            }
            let up = FPS_LADDER
                .iter()
                .filter(|&&s| s > current_fps)
                .min()
                .map(|&s| s.min(ceiling_fps));
            if let Some(step) = self.step_fps(up, INCREASE_AFTER, now) {
                return GovernorDecision {
                    bitrate_kbps: None,
                    fps: Some(Some(step)),
                    fec_parity_ratio,
                };
            }
        }

        GovernorDecision {
            fec_parity_ratio,
            ..Default::default()
        }
    }

    fn apply(&mut self, target: u32, current: u32, gate: Duration, now: Instant) -> Option<u32> {
        if target == current || self.applied.is_some_and(|at| now.duration_since(at) < gate) {
            return None;
        }
        self.applied = Some(now);
        self.cap = Some(target);
        Some(target)
    }

    fn step_fps(&mut self, target: Option<u32>, gate: Duration, now: Instant) -> Option<u32> {
        let target = target.filter(|&t| {
            Some(t) != self.fps && self.applied.is_none_or(|at| now.duration_since(at) >= gate)
        })?;
        self.applied = Some(now);
        self.fps = Some(target);
        Some(target)
    }
}

/// Maps a `GovernorDecision::fps` onto a concrete target frame rate.
/// `None` means "no change"; `Some(None)` means "restore the user's ceiling".
pub fn map_fps_decision(
    decision: Option<Option<u32>>,
    current_fps: u32,
    ceiling_fps: u32,
) -> Option<u32> {
    let ceiling = if ceiling_fps >= qlink_proto::quality::UNLIMITED_FPS {
        qlink_proto::quality::UNLIMITED_FPS
    } else {
        ceiling_fps.clamp(15, 240)
    };
    match decision? {
        Some(step) => Some(step.clamp(15, ceiling.min(240))),
        None => Some(ceiling).filter(|&c| c != current_fps),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dynamic_fec_floor_honored_on_hotspot_lan_and_wan_without_oscillation() {
        let t0 = Instant::now();
        let mut hotspot = Governor::default();
        hotspot.set_fec_floor(0.06);
        let d = hotspot.observe(0.0, Some(40.0), 8000, 60, 60, true, false, t0);
        assert!(d.fec_parity_ratio >= 0.06, "clean hotspot link keeps FEC floor");
        hotspot.sync_current(750);
        hotspot.set_fec_floor(0.50);
        assert_eq!(hotspot.observe(22.0, Some(40.0), 1500, 15, 60, true, false, t0).fec_parity_ratio, 0.50);
        assert!(hotspot.observe(22.0, Some(160.0), 1500, 15, 60, true, false, t0).fec_parity_ratio <= 0.16);
        hotspot.set_fec_floor(0.12);
        assert!(hotspot.observe(22.0, Some(80.0), 1500, 15, 60, true, false, t0).fec_parity_ratio < 0.50);

        // Explicit LAN FEC floor (e.g. lossy Xiaomi 14 Wi-Fi hotspot LAN) must be honored
        // rather than wiped back to 0.0 on the next telemetry tick.
        let mut hotspot_lan = Governor::default();
        hotspot_lan.set_fec_floor(0.06);
        let d_hs_lan = hotspot_lan.observe(0.0, Some(12.0), 8000, 60, 60, true, true, t0);
        assert_eq!(d_hs_lan.fec_parity_ratio, 0.06, "hotspot LAN honors explicit FEC floor");
        hotspot_lan.on_path_switched(true, true);
        let d_clean_lan = hotspot_lan.observe(0.0, Some(1.0), 8000, 60, 60, true, true, t0);
        assert_eq!(d_clean_lan.fec_parity_ratio, 0.0, "clean wired LAN pays 0% FEC");

        let mut plain = Governor::default();
        let d_plain = plain.observe(0.0, Some(40.0), 8000, 60, 60, true, false, t0);
        assert_eq!(d_plain.fec_parity_ratio, 0.0, "default WAN behaviour unchanged");
    }

    #[test]
    fn halves_on_loss_and_caps_recovery_below_broken_rate() {
        let mut g = Governor::default();
        let t0 = Instant::now();
        let d = g.observe(12.0, Some(50.0), 8000, 60, 60, true, false, t0);
        assert_eq!(d.bitrate_kbps, Some(4000));
        assert!(d.fec_parity_ratio >= 0.30);

        // Recovery after 10s settles at <= 90% of 8000 = 7200
        let d2 = g.observe(0.0, Some(30.0), 8000, 60, 60, true, false, t0 + Duration::from_secs(12));
        assert_eq!(d2.bitrate_kbps, Some(5000));
        let d3 = g.observe(0.0, Some(30.0), 8000, 60, 60, true, false, t0 + Duration::from_secs(17));
        assert_eq!(d3.bitrate_kbps, Some(6250));
        let d4 = g.observe(0.0, Some(30.0), 8000, 60, 60, true, false, t0 + Duration::from_secs(22));
        assert_eq!(d4.bitrate_kbps, Some(7200));
    }

    #[test]
    fn synced_start_bitrate_ramps_up_to_route_ceiling() {
        let t0 = Instant::now();
        let ceiling = auto_ceiling_for(true, true);
        let mut g = Governor::default();
        g.set_fast_ramp(true);
        g.sync_current(8000);
        let d = g.observe(0.0, Some(2.0), ceiling, 60, 60, true, true, t0);
        assert_eq!(d.bitrate_kbps, Some(12_000), "fast ramp +50% on first clean report");
        let d = g.observe(0.0, Some(2.0), ceiling, 60, 60, true, true, t0 + Duration::from_millis(500));
        assert_eq!(d.bitrate_kbps, None, "2 s gate respected");
        let mut t = t0;
        let mut last = 12_000;
        for _ in 0..10 {
            t += Duration::from_secs(2);
            g.sync_current(last);
            if let Some(b) = g.observe(0.0, Some(2.0), ceiling, 60, 60, true, true, t).bitrate_kbps {
                last = b;
            }
        }
        assert_eq!(last, 80_000);
        assert_eq!(auto_ceiling_for(false, false), AUTO_CEILING_KBPS, "relay keeps AUTO_CEILING_KBPS cap");
    }

    #[test]
    fn readability_floor_and_fps_relief_prevent_mosaic_collapse() {
        assert_eq!(FLOOR_KBPS, 1_200);
        assert_eq!(auto_readability_floor_for(true, true), 6_000);
        assert_eq!(auto_readability_floor_for(false, true), 2_500);
        assert_eq!(auto_readability_floor_for(false, false), 2_000);
        let t0 = Instant::now();
        let mut g = Governor::default();
        g.sync_current(3_000);
        let d = g.observe(10.0, Some(120.0), 16_000, 60, 60, true, false, t0);
        assert_eq!(d.bitrate_kbps, Some(1_500));
        assert_eq!(d.fps, Some(Some(45)), "must step FPS down for readability relief before crushing below 1.2M");
        assert!(d.fec_parity_ratio <= 0.18, "low-bitrate FEC must stay capped to prevent IDR bloat");
    }

    #[test]
    fn proactive_queue_inflation_backs_off_before_bufferbloat_reaches_80ms() {
        let t0 = Instant::now();
        let mut g = Governor::default();
        g.sync_current(20_000);
        // Baseline cross-network P2P RTT = 25ms (ramped 20_000 -> 24_000 cleanly)
        let _ = g.observe(0.0, Some(25.0), 24_000, 60, 60, true, false, t0);
        // Queue starts building to 65ms (+40ms over 25ms base) -> 2 consecutive confirmations back off 25%
        // immediately (never blocked by the recent ramp-up!)
        let d1 = g.observe(0.0, Some(65.0), 24_000, 60, 60, true, false, t0 + Duration::from_millis(200));
        assert_eq!(d1.bitrate_kbps, None, "single jitter spike does not trigger sawtooth");
        let d2 = g.observe(0.0, Some(68.0), 24_000, 60, 60, true, false, t0 + Duration::from_millis(400));
        assert_eq!(d2.bitrate_kbps, Some(19_200), "proactive smooth 20% backoff from 24000 -> 19200 drains queue without rollercoaster drop");
    }

    #[test]
    fn phase2_on_path_switched_resets_stale_relay_state_for_p2p_promotion() {
        let t0 = Instant::now();
        let mut g = Governor::default();
        g.sync_current(8_000);
        // Simulate congested Relay path (12% loss, 110ms RTT -> drops to 4000 kbps and records broken_at=8000)
        let d_relay = g.observe(12.0, Some(110.0), 12_000, 60, 60, true, false, t0);
        assert_eq!(d_relay.bitrate_kbps, Some(4_000));
        assert!(d_relay.fec_parity_ratio >= 0.30);

        // Seamless Relay -> Direct P2P promotion fires!
        g.on_path_switched(false, true);
        g.sync_current(4_000);
        // Immediate clean P2P report (18ms RTT, 0% loss) must NOT be blocked by Relay's broken_at or 10s loss cooldown!
        let d_p2p = g.observe(0.0, Some(18.0), 24_000, 60, 60, true, false, t0 + Duration::from_millis(500));
        assert_eq!(d_p2p.bitrate_kbps, Some(6_000), "promoted P2P must fast-ramp +50% immediately");
        assert_eq!(d_p2p.fec_parity_ratio, 0.0, "stale Relay loss must not poison promoted P2P FEC");
    }

    #[test]
    fn red_team_sustained_loss_with_1s_telemetry_never_starves_repeated_backoff() {
        let mut t = Instant::now();
        let mut g = Governor::default();
        g.sync_current(30_000);
        let mut cur = 30_000u32;
        for _ in 0..20 {
            t += Duration::from_secs(1);
            let d = g.observe(22.0, Some(220.0), 30_000, 60, 60, false, false, t);
            if let Some(k) = d.bitrate_kbps {
                cur = k;
            }
        }
        assert!(
            cur <= 2_000,
            "1s telemetry under sustained 22% loss must continue halving every 3s down toward FLOOR_KBPS, stuck at {cur}"
        );
    }

    #[test]
    fn high_base_rtt_248ms_clean_link_never_locks_at_floor_and_ramps_up() {
        let mut t = Instant::now();
        let mut g = Governor::default();
        g.set_fast_ramp(true);
        g.sync_current(3_000);
        // Simulate a 248ms cross-region / overseas link with 0ms queuing (248..256ms) and 0.4% loss.
        // Previously hardcoded `r >= 260ms` / `rtt < 160ms` locked bitrate at 1000kbps forever!
        let mut cur = 3_000u32;
        for i in 0..20 {
            t += Duration::from_secs(1);
            let rtt = 248.0 + ((i % 3) as f64) * 4.0;
            let d = g.observe(0.4, Some(rtt), 24_000, 60, 60, true, false, t);
            if let Some(k) = d.bitrate_kbps {
                cur = k;
            }
        }
        assert!(
            cur >= 12_000,
            "clean 248ms physical-RTT link must ramp up cleanly instead of stalling at 1000kbps (got {cur})"
        );
    }

    #[test]
    fn wan_direct_path_switch_keeps_smooth_ramp_when_fast_ramp_disabled() {
        let mut t = Instant::now();
        let mut g = Governor::default();
        g.on_path_switched(false, true);
        // Host runtime enforces `set_fast_ramp(is_lan)` after promotion so WAN IPv6 stays smooth.
        g.set_fast_ramp(false);
        g.sync_current(12_000);
        // Initial clean tick steps +25% (12_000 -> 15_000, not +50% -> 18_000)
        let d0 = g.observe(0.0, Some(70.0), 24_000, 60, 60, true, false, t);
        assert_eq!(d0.bitrate_kbps, Some(15_000));
        // At +2s (< INCREASE_AFTER = 3s), WAN direct must NOT ramp again
        t += Duration::from_secs(2);
        let d1 = g.observe(0.0, Some(70.0), 24_000, 60, 60, true, false, t);
        assert_eq!(d1.bitrate_kbps, None, "WAN direct must wait full INCREASE_AFTER gate");
        // At +4s (>= 3s), steps smoothly again
        t += Duration::from_secs(2);
        let d2 = g.observe(0.0, Some(70.0), 24_000, 60, 60, true, false, t);
        assert_eq!(d2.bitrate_kbps, Some(18_750));
    }

    #[test]
    fn manual_uhd_and_original_reach_steady_state_without_12_6m_broken_at_lockout() {
        let mut t = Instant::now();
        let mut g = Governor::default();
        g.set_fast_ramp(false);
        g.sync_current(14_000);
        // Simulate a brief 4.5% wireless blip at 14M startup where host manual policy holds bitrate:
        let d_blip = g.observe(4.5, Some(72.0), 35_000, 60, 60, false, false, t);
        assert!(d_blip.bitrate_kbps.is_some());
        // Host rejects non-severe manual backoff and clears poisoned `broken_at`:
        g.on_manual_hold(14_000);
        let mut cur = 14_000u32;
        for _ in 0..5 {
            t += Duration::from_secs(3);
            g.sync_current(cur);
            let d = g.observe(0.0, Some(70.0), 35_000, 60, 60, false, false, t);
            if let Some(next) = d.bitrate_kbps {
                cur = next;
            }
        }
        assert_eq!(cur, 35_000, "manual Original must converge all the way to 35_000 kbps (got {cur})");
    }
}
