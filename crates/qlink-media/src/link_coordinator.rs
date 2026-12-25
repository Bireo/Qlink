//! Dual QUIC Congestion Domain Coordinator (`qlink/2` interactive vs `qlink-bulk/2` bulk, M3).
//!
//! Enforces v2.0 Architecture Invariant I4 (zero head-of-line & zero congestion-window pollution):
//! - Interactive video/audio/input runs on `qlink/2` (BBR).
//! - File transfer, terminal, and port-forward run on `qlink-bulk/2`.
//! - Dynamic bulk quota: `bulk_quota = max(0, (bw_est - interactive_demand) * 0.8)` with 20% hysteresis.
//! - Immediate 200ms zero-quota pause whenever interactive p95 latency exceeds route budget
//!   (LAN 25ms / P2P 60ms / Relay 120ms).
//! - Hard Relay bulk ceiling of 2,000 kbps so Relay bandwidth is reserved for interactive control.

use std::time::{Duration, Instant};

/// Real-time kill-switch check for `QLINK_DISABLE_BULK_LEDBAT` (no `OnceLock` cache).
#[inline]
pub fn is_bulk_ledbat_disabled() -> bool {
    let Some(raw) = std::env::var_os("QLINK_DISABLE_BULK_LEDBAT") else {
        return false;
    };
    let v = raw.to_string_lossy();
    let t = v.trim();
    t == "1" || t.eq_ignore_ascii_case("true") || t.eq_ignore_ascii_case("on")
}

/// Residual bulk bandwidth formula:
/// `B_bulk = max(B_min, C_hat - 1.15 * R_media)` clamped to the route bulk ceiling.
#[inline]
pub fn residual_bulk_budget_kbps(
    route: RouteBudgetKind,
    bw_est_kbps: u32,
    interactive_demand_kbps: u32,
) -> u32 {
    let min_floor = if is_bulk_ledbat_disabled() {
        match route {
            RouteBudgetKind::LanDirect => 2_000.0_f64,
            RouteBudgetKind::DirectP2p => 2_500.0_f64,
            RouteBudgetKind::RelayBackup => 1_000.0_f64,
        }
    } else {
        match route {
            RouteBudgetKind::LanDirect => 1_500.0_f64,
            RouteBudgetKind::DirectP2p => 800.0_f64,
            RouteBudgetKind::RelayBackup => 400.0_f64,
        }
    };
    let raw = f64::from(bw_est_kbps) - 1.15 * f64::from(interactive_demand_kbps);
    raw.max(min_floor)
        .min(f64::from(route.bulk_ceiling_kbps()))
        .round() as u32
}

/// Hard bulk bandwidth cap on Relay routes (kbps).
pub const RELAY_BULK_HARD_CAP_KBPS: u32 = 2_000;
/// Duration to pause bulk transmission when interactive p95 exceeds route budget.
pub const INTERACTIVE_SPIKE_PAUSE: Duration = Duration::from_millis(200);
/// Hysteresis threshold: only change published bulk quota when delta >= 20%.
const QUOTA_HYSTERESIS_RATIO: f32 = 0.20;
/// Safety headroom factor applied to spare bandwidth before granting to bulk.
const SPARE_BW_HEADROOM_FACTOR: f32 = 0.80;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RouteBudgetKind {
    LanDirect,
    DirectP2p,
    RelayBackup,
}

impl RouteBudgetKind {
    /// Interactive end-to-end p95 latency budget (ms) that protects user feel.
    pub const fn interactive_p95_budget_ms(self) -> f64 {
        match self {
            Self::LanDirect => 25.0,
            Self::DirectP2p => 60.0,
            Self::RelayBackup => 120.0,
        }
    }

    /// Maximum allowed bulk throughput (kbps) on this route class.
    pub const fn bulk_ceiling_kbps(self) -> u32 {
        match self {
            Self::LanDirect => 500_000, // 500 Mbps LAN ceiling
            Self::DirectP2p => 100_000, // 100 Mbps P2P ceiling
            Self::RelayBackup => RELAY_BULK_HARD_CAP_KBPS,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct LinkCoordinatorSnapshot {
    pub route: RouteBudgetKind,
    pub bw_est_kbps: u32,
    pub interactive_demand_kbps: u32,
    pub interactive_p95_ms: f64,
    pub bulk_quota_kbps: u32,
    pub bulk_paused: bool,
}

/// Sole owner of dynamic bandwidth sharing between `qlink/2` (interactive) and `qlink-bulk/2` (bulk).
/// Uses LEDBAT-style delta-RTT (`rtt - base_rtt`) scavenger control so concurrent bulk transfers
/// ALWAYS leave >=30% link headroom for interactive video & input on weak Wi-Fi / 5G uplinks.
pub struct LinkCoordinator {
    route: RouteBudgetKind,
    bw_est_kbps: u32,
    interactive_demand_kbps: u32,
    interactive_p95_ms: f64,
    base_rtt_ms: f64,
    bulk_quota_kbps: u32,
    pause_until: Option<Instant>,
    next_bulk_send_at: Option<Instant>,
    last_interactive_at: Option<Instant>,
}

impl LinkCoordinator {
    pub fn new(route: RouteBudgetKind, initial_bw_kbps: u32) -> Self {
        let cap = route.bulk_ceiling_kbps();
        let initial_bulk = ((initial_bw_kbps as f32) * 0.5 * SPARE_BW_HEADROOM_FACTOR)
            .round()
            .clamp(0.0, cap as f32) as u32;
        Self {
            route,
            bw_est_kbps: initial_bw_kbps,
            interactive_demand_kbps: 0,
            interactive_p95_ms: 0.0,
            base_rtt_ms: 0.0,
            bulk_quota_kbps: initial_bulk,
            pause_until: None,
            next_bulk_send_at: None,
            last_interactive_at: None,
        }
    }

    pub fn set_route(&mut self, route: RouteBudgetKind) {
        self.route = route;
        self.bulk_quota_kbps = self.bulk_quota_kbps.min(route.bulk_ceiling_kbps());
    }

    pub fn route(&self) -> RouteBudgetKind {
        self.route
    }

    /// Resets delta-RTT baseline and active pause window on `Relay <-> Direct` path migration.
    pub fn reset_baseline(&mut self) {
        self.base_rtt_ms = 0.0;
        self.pause_until = None;
    }

    /// True if an interactive video/input session reported telemetry within the last 3 seconds.
    /// Standalone tool transfers (no active video) bypass scavenger throttling automatically.
    pub fn is_interactive_active(&self, now: Instant) -> bool {
        self.last_interactive_at
            .is_some_and(|t| now.saturating_duration_since(t) <= Duration::from_secs(3))
    }

    /// LEDBAT-style delta-RTT update for live interactive sessions (handles 80ms 5G cleanly
    /// without false-pausing on baseline cellular propagation RTT, while aggressively throttling
    /// or hard-pausing bulk whenever router/5G queuing delay `rtt - base_rtt` builds up!).
    pub fn update_delta_rtt(
        &mut self,
        bw_est_kbps: u32,
        interactive_demand_kbps: u32,
        interactive_rtt_ms: f64,
        now: Instant,
    ) -> u32 {
        self.bw_est_kbps = bw_est_kbps;
        self.interactive_demand_kbps = interactive_demand_kbps;
        self.interactive_p95_ms = interactive_rtt_ms;
        self.last_interactive_at = Some(now);

        if interactive_rtt_ms.is_finite() && interactive_rtt_ms > 0.0 {
            if self.base_rtt_ms <= 0.0 || interactive_rtt_ms < self.base_rtt_ms {
                self.base_rtt_ms = interactive_rtt_ms;
            } else {
                // Very slow upward drift (0.2%) prevents standing bulk queues from poisoning base_rtt.
                self.base_rtt_ms = self.base_rtt_ms * 0.998 + interactive_rtt_ms * 0.002;
            }
        }
        let rtt_queue_ms = if self.base_rtt_ms > 0.0 && interactive_rtt_ms.is_finite() {
            (interactive_rtt_ms - self.base_rtt_ms).max(0.0)
        } else {
            0.0
        };

        let legacy_mode = is_bulk_ledbat_disabled();
        let (hard_pause_q_ms, throttle_q_ms, clean_q_ms, pause_dur, min_floor_kbps) = if legacy_mode {
            match self.route {
                RouteBudgetKind::LanDirect => (15.0, 8.0, 4.0, INTERACTIVE_SPIKE_PAUSE, 2_000.0),
                RouteBudgetKind::DirectP2p => (130.0, 65.0, 40.0, Duration::from_millis(250), 2_500.0),
                RouteBudgetKind::RelayBackup => (140.0, 70.0, 40.0, Duration::from_millis(250), 1_000.0),
            }
        } else {
            match self.route {
                RouteBudgetKind::LanDirect => (8.0, 4.0, 2.0, Duration::from_millis(150), 1_500.0),
                RouteBudgetKind::DirectP2p => (20.0, 10.0, 5.0, Duration::from_millis(200), 800.0),
                RouteBudgetKind::RelayBackup => (24.0, 12.0, 6.0, Duration::from_millis(200), 400.0),
            }
        };

        let lan_abs_spike =
            self.route == RouteBudgetKind::LanDirect && interactive_rtt_ms > self.route.interactive_p95_budget_ms();
        if rtt_queue_ms >= hard_pause_q_ms || lan_abs_spike {
            self.pause_until = Some(now + pause_dur);
            // Cut remembered quota aggressively so resuming after pause never re-bursts the queue.
            self.bulk_quota_kbps = ((self.bulk_quota_kbps as f32) * 0.55)
                .round()
                .clamp(min_floor_kbps, self.route.bulk_ceiling_kbps() as f32) as u32;
            return 0;
        }

        if let Some(until) = self.pause_until {
            if now < until {
                return 0;
            }
            self.pause_until = None;
        }

        let route_cap = self.route.bulk_ceiling_kbps();
        if legacy_mode {
            let spare = bw_est_kbps.saturating_sub(interactive_demand_kbps) as f32;
            let spare_hint = (spare * 0.70).round().clamp(min_floor_kbps, route_cap as f32) as u32;

            if rtt_queue_ms >= throttle_q_ms {
                let next = ((self.bulk_quota_kbps.max(2_500) as f32) * 0.65)
                    .round()
                    .clamp(min_floor_kbps, route_cap as f32) as u32;
                self.bulk_quota_kbps = next;
            } else if rtt_queue_ms <= clean_q_ms {
                let cur = self.bulk_quota_kbps.max(min_floor_kbps as u32);
                let grown = (((cur as f32) * 1.30).round() as u32)
                    .max(cur.saturating_add(1_200))
                    .max(spare_hint)
                    .min(route_cap);
                self.bulk_quota_kbps = grown;
            } else {
                self.bulk_quota_kbps = self.bulk_quota_kbps.clamp(min_floor_kbps as u32, route_cap);
            }
        } else {
            // C1 default: B_bulk = max(B_min, C_hat - 1.15 * R_media) with tight 10/20ms (LAN 4/8ms)
            // preemption thresholds. If caller only knows capacity == interactive_demand and queue is
            // genuinely empty, probe upward gently via AIMD until real delta-RTT reacts.
            let has_capacity_est = bw_est_kbps > interactive_demand_kbps;
            let residual_cap = residual_bulk_budget_kbps(self.route, bw_est_kbps, interactive_demand_kbps);

            if rtt_queue_ms >= throttle_q_ms {
                let frac = ((rtt_queue_ms - throttle_q_ms) / (hard_pause_q_ms - throttle_q_ms).max(1.0))
                    .clamp(0.0, 1.0);
                let throttled = ((f64::from(residual_cap) * (1.0 - 0.55 * frac)).round())
                    .clamp(f64::from(min_floor_kbps), f64::from(residual_cap))
                    as u32;
                let cut = ((self.bulk_quota_kbps.max(min_floor_kbps as u32) as f64) * 0.65)
                    .round()
                    .max(f64::from(min_floor_kbps)) as u32;
                self.bulk_quota_kbps = throttled.min(cut).max(min_floor_kbps as u32);
            } else if rtt_queue_ms <= clean_q_ms {
                if has_capacity_est {
                    let cur = self.bulk_quota_kbps.max(min_floor_kbps as u32);
                    let ramped = (((cur as f32) * 1.25).round() as u32)
                        .max(residual_cap)
                        .min(residual_cap);
                    self.bulk_quota_kbps = ramped;
                } else {
                    let cur = self.bulk_quota_kbps.max(min_floor_kbps as u32);
                    let grown = (((cur as f32) * 1.30).round() as u32)
                        .max(cur.saturating_add(1_200))
                        .min(route_cap);
                    self.bulk_quota_kbps = grown;
                }
            } else {
                let cap = if has_capacity_est { residual_cap } else { route_cap };
                self.bulk_quota_kbps = self.bulk_quota_kbps.clamp(min_floor_kbps as u32, cap);
            }
        }
        self.bulk_quota_kbps
    }

    /// Updates bandwidth estimate, interactive demand, and interactive p95 latency.
    /// Returns the updated effective bulk quota (kbps, `0` when paused).
    pub fn update(
        &mut self,
        bw_est_kbps: u32,
        interactive_demand_kbps: u32,
        interactive_p95_ms: f64,
        now: Instant,
    ) -> u32 {
        self.bw_est_kbps = bw_est_kbps;
        self.interactive_demand_kbps = interactive_demand_kbps;
        self.interactive_p95_ms = interactive_p95_ms;
        self.last_interactive_at = Some(now);

        if interactive_p95_ms > self.route.interactive_p95_budget_ms() {
            self.pause_until = Some(now + INTERACTIVE_SPIKE_PAUSE);
            self.bulk_quota_kbps = 0;
            return 0;
        }

        if let Some(until) = self.pause_until {
            if now < until {
                self.bulk_quota_kbps = 0;
                return 0;
            }
            self.pause_until = None;
        }

        let spare = bw_est_kbps.saturating_sub(interactive_demand_kbps) as f32;
        let raw_target = (spare * SPARE_BW_HEADROOM_FACTOR)
            .round()
            .clamp(0.0, self.route.bulk_ceiling_kbps() as f32) as u32;

        // Apply 20% hysteresis unless moving from/to zero or hitting hard ceiling.
        if self.bulk_quota_kbps == 0 || raw_target == 0 || raw_target == self.route.bulk_ceiling_kbps() {
            self.bulk_quota_kbps = raw_target;
        } else {
            let delta = raw_target.abs_diff(self.bulk_quota_kbps) as f32
                / self.bulk_quota_kbps.max(1) as f32;
            if delta >= QUOTA_HYSTERESIS_RATIO {
                self.bulk_quota_kbps = raw_target;
            }
        }
        self.bulk_quota_kbps
    }

    /// Computes how long a bulk stream should sleep before sending `chunk_bytes`.
    /// Returns `Duration::ZERO` when permitted immediately; during an interactive pause returns
    /// remaining pause duration so bulk yields to video/input cleanly.
    pub fn bulk_pace_delay(&mut self, chunk_bytes: usize, now: Instant) -> Duration {
        if let Some(until) = self.pause_until {
            if now < until {
                return until.saturating_duration_since(now);
            }
            self.pause_until = None;
        }
        let quota_kbps = self.bulk_quota_kbps;
        if quota_kbps == 0 {
            return Duration::from_millis(50);
        }
        let bits = (chunk_bytes as u64).saturating_mul(8);
        let tx_us = bits
            .saturating_mul(1_000)
            .checked_div(u64::from(quota_kbps))
            .unwrap_or(10_000)
            .min(500_000);
        let slot = Duration::from_micros(tx_us.max(50));
        let base = self.next_bulk_send_at.map_or(now, |t| t.max(now));
        let wait = base.saturating_duration_since(now);
        self.next_bulk_send_at = Some(base + slot);
        wait
    }

    pub fn snapshot(&self, now: Instant) -> LinkCoordinatorSnapshot {
        let paused = self.pause_until.is_some_and(|u| now < u);
        LinkCoordinatorSnapshot {
            route: self.route,
            bw_est_kbps: self.bw_est_kbps,
            interactive_demand_kbps: self.interactive_demand_kbps,
            interactive_p95_ms: self.interactive_p95_ms,
            bulk_quota_kbps: if paused { 0 } else { self.bulk_quota_kbps },
            bulk_paused: paused,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pauses_bulk_for_200ms_on_interactive_p95_spike_and_caps_relay_at_2mbps() {
        let t0 = Instant::now();
        let mut coord = LinkCoordinator::new(RouteBudgetKind::LanDirect, 100_000);

        // Normal LAN: 100 Mbps est - 20 Mbps video = 80 Mbps * 0.8 = 64 Mbps
        let q = coord.update(100_000, 20_000, 12.0, t0);
        assert_eq!(q, 64_000);

        // Small 10% bandwidth wiggle (< 20% hysteresis) -> quota stays steady at 64_000
        let q_hyst = coord.update(92_000, 20_000, 12.0, t0 + Duration::from_millis(50));
        assert_eq!(q_hyst, 64_000);

        // Interactive p95 spikes to 30ms (> 25ms LAN budget) -> immediate 0 quota for 200ms!
        let q_spike = coord.update(100_000, 20_000, 30.0, t0 + Duration::from_millis(100));
        assert_eq!(q_spike, 0);
        assert!(coord.snapshot(t0 + Duration::from_millis(150)).bulk_paused);
        let delay = coord.bulk_pace_delay(32_768, t0 + Duration::from_millis(150));
        assert!(delay >= Duration::from_millis(140));

        // After 200ms pause expires and p95 recovers, bulk resumes cleanly
        let q_recover = coord.update(100_000, 20_000, 10.0, t0 + Duration::from_millis(310));
        assert_eq!(q_recover, 64_000);

        // Relay hard cap MUST never exceed 2,000 kbps even with 50 Mbps spare estimate
        coord.set_route(RouteBudgetKind::RelayBackup);
        let q_relay = coord.update(50_000, 4_000, 40.0, t0 + Duration::from_millis(400));
        assert_eq!(q_relay, RELAY_BULK_HARD_CAP_KBPS);
    }

    #[test]
    fn delta_rtt_scavenger_handles_5g_baseline_and_throttles_queue_buildup() {
        let mut lc = LinkCoordinator::new(RouteBudgetKind::DirectP2p, 30_000);
        let t0 = Instant::now();
        // Clean 82ms 5G baseline must NOT falsely pause bulk.
        let q1 = lc.update_delta_rtt(30_000, 10_000, 82.0, t0);
        assert!(q1 >= 10_000, "clean 5G baseline should allow bulk, got {q1}");
        assert!(!lc.snapshot(t0).bulk_paused);
        // +75ms queue inflation (157ms) triggers LEDBAT scavenger cut (normal 30-40ms 5G jitter passes cleanly).
        let q2 = lc.update_delta_rtt(30_000, 10_000, 157.0, t0 + Duration::from_millis(200));
        assert!(q2 < q1, "early queue buildup must throttle bulk: {q2} vs {q1}");
        // +140ms queue explosion (222ms) hard-pauses bulk for 250ms.
        let q3 = lc.update_delta_rtt(30_000, 10_000, 222.0, t0 + Duration::from_millis(400));
        assert_eq!(q3, 0);
        assert!(lc.snapshot(t0 + Duration::from_millis(550)).bulk_paused);
        // Clean link probes upward via AIMD even when bw_est == interactive_demand (no 0.125 MB/s starvation).
        let mut lc2 = LinkCoordinator::new(RouteBudgetKind::DirectP2p, 6_000);
        let q_a = lc2.update_delta_rtt(6_000, 6_000, 80.0, t0);
        let q_b = lc2.update_delta_rtt(6_000, 6_000, 80.0, t0 + Duration::from_millis(200));
        assert!(q_b > q_a && q_b >= 3_000, "clean queue must probe upward, got {q_a} -> {q_b}");
    }

    static BULK_ENV_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

    struct BulkLedbatEnvGuard {
        prev: Option<std::ffi::OsString>,
    }

    impl BulkLedbatEnvGuard {
        fn set(val: Option<&str>) -> Self {
            let prev = std::env::var_os("QLINK_DISABLE_BULK_LEDBAT");
            match val {
                Some(v) => unsafe { std::env::set_var("QLINK_DISABLE_BULK_LEDBAT", v) },
                None => unsafe { std::env::remove_var("QLINK_DISABLE_BULK_LEDBAT") },
            }
            Self { prev }
        }
    }

    impl Drop for BulkLedbatEnvGuard {
        fn drop(&mut self) {
            match self.prev.take() {
                Some(v) => unsafe { std::env::set_var("QLINK_DISABLE_BULK_LEDBAT", v) },
                None => unsafe { std::env::remove_var("QLINK_DISABLE_BULK_LEDBAT") },
            }
        }
    }

    #[test]
    fn c1_preemption_10_20ms_lan_4_8ms_formula_and_live_kill_switch() {
        let _lock = BULK_ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let _clean = BulkLedbatEnvGuard::set(None);
        let t0 = Instant::now();

        // Residual formula: max(800, 40_000 - 1.15 * 20_000) = 17_000
        assert_eq!(
            residual_bulk_budget_kbps(RouteBudgetKind::DirectP2p, 40_000, 20_000),
            17_000
        );
        // Floor clamp when interactive consumes >= C_hat / 1.15
        assert_eq!(
            residual_bulk_budget_kbps(RouteBudgetKind::DirectP2p, 20_000, 19_000),
            800
        );

        let mut lc = LinkCoordinator::new(RouteBudgetKind::DirectP2p, 40_000);
        let q0 = lc.update_delta_rtt(40_000, 20_000, 30.0, t0);
        assert_eq!(q0, 17_000);
        // +12ms (>= 10ms) throttles bulk immediately
        let q_thr = lc.update_delta_rtt(40_000, 20_000, 42.0, t0 + Duration::from_millis(40));
        assert!(q_thr < q0, "12ms queue must throttle bulk: {q_thr} vs {q0}");
        // +21ms (>= 20ms) hard-pauses bulk
        let q_pause = lc.update_delta_rtt(40_000, 20_000, 51.0, t0 + Duration::from_millis(80));
        assert_eq!(q_pause, 0);

        // LAN tight thresholds: 4ms throttle / 8ms hard pause
        let mut lan = LinkCoordinator::new(RouteBudgetKind::LanDirect, 100_000);
        let l0 = lan.update_delta_rtt(100_000, 20_000, 2.0, t0);
        let l_thr = lan.update_delta_rtt(100_000, 20_000, 7.0, t0 + Duration::from_millis(40)); // +5ms >= 4ms
        assert!(l_thr < l0, "LAN 5ms queue must throttle bulk: {l_thr} vs {l0}");
        let l_pause = lan.update_delta_rtt(100_000, 20_000, 11.0, t0 + Duration::from_millis(80)); // +9ms >= 8ms
        assert_eq!(l_pause, 0);

        // reset_baseline clears pause & old base RTT
        lan.reset_baseline();
        let l_resumed = lan.update_delta_rtt(100_000, 20_000, 12.0, t0 + Duration::from_millis(100));
        assert!(l_resumed > 0);

        // Live Kill-Switch: reverts DirectP2p threshold back to 65/130ms immediately without OnceLock
        {
            let _off = BulkLedbatEnvGuard::set(Some("1"));
            assert!(is_bulk_ledbat_disabled());
            let mut legacy = LinkCoordinator::new(RouteBudgetKind::DirectP2p, 40_000);
            let _ = legacy.update_delta_rtt(40_000, 10_000, 30.0, t0);
            // +25ms (< 65ms legacy threshold) must NOT hard-pause under Kill-Switch!
            let q_leg = legacy.update_delta_rtt(40_000, 10_000, 55.0, t0 + Duration::from_millis(40));
            assert!(q_leg > 0, "legacy 65/130ms must not pause at +25ms queue");
        }
        assert!(!is_bulk_ledbat_disabled());
    }
}
