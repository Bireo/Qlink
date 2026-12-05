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
pub struct LinkCoordinator {
    route: RouteBudgetKind,
    bw_est_kbps: u32,
    interactive_demand_kbps: u32,
    interactive_p95_ms: f64,
    bulk_quota_kbps: u32,
    pause_until: Option<Instant>,
    next_bulk_send_at: Option<Instant>,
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
            bulk_quota_kbps: initial_bulk,
            pause_until: None,
            next_bulk_send_at: None,
        }
    }

    pub fn set_route(&mut self, route: RouteBudgetKind) {
        self.route = route;
        self.bulk_quota_kbps = self.bulk_quota_kbps.min(route.bulk_ceiling_kbps());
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
}
