//! Single Authoritative IDR Arbiter (`IdrArbiter`, M4).
//!
//! Replaces 3 independent IDR cooldown/request loops (`video_tx_task`, `RequestIdr`, encoder drop)
//! with one rate-limited arbiter featuring in-flight IDR suppression and route-aware cooldowns:
//! - LAN Direct: 150ms
//! - P2P WAN: 350ms
//! - Relay Backup: 600ms

use crate::tuning::TuningProfile;
use std::time::{Duration, Instant};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum IdrRouteClass {
    LanDirect,
    DirectP2p,
    RelayBackup,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum IdrReason {
    ViewerRequest,
    BacklogDrop,
    PacerOverflow,
    EncoderDrop,
    Reconfigure,
}

pub struct IdrArbiter {
    route: IdrRouteClass,
    tuning: TuningProfile,
    last_granted_at: Option<Instant>,
    inflight_idr_until: Option<Instant>,
    granted_total: u64,
    suppressed_total: u64,
}

impl IdrArbiter {
    pub fn new(route: IdrRouteClass, tuning: TuningProfile) -> Self {
        Self {
            route,
            tuning,
            last_granted_at: None,
            inflight_idr_until: None,
            granted_total: 0,
            suppressed_total: 0,
        }
    }

    pub fn set_route(&mut self, route: IdrRouteClass) {
        self.route = route;
    }

    pub fn cooldown(&self) -> Duration {
        let ms = match self.route {
            IdrRouteClass::LanDirect => self.tuning.idr_cooldown_lan_ms,
            IdrRouteClass::DirectP2p => self.tuning.idr_cooldown_p2p_ms,
            IdrRouteClass::RelayBackup => self.tuning.idr_cooldown_relay_ms,
        };
        Duration::from_millis(ms)
    }

    /// Notifies the arbiter that a keyframe was just emitted onto the wire so duplicate requests
    /// arriving within ~1.5x RTT (or half cooldown) are suppressed cleanly.
    pub fn on_idr_sent(&mut self, rtt_ms: f64, now: Instant) {
        let inflight_ms = (rtt_ms * 1.5).clamp(40.0, 250.0) as u64;
        self.inflight_idr_until = Some(now + Duration::from_millis(inflight_ms));
        self.last_granted_at = Some(now);
    }

    /// Requests an IDR frame. `IdrReason::Reconfigure` always bypasses cooldown; all recovery
    /// triggers share one unified cooldown + in-flight suppression gate to prevent IDR storms.
    pub fn request(&mut self, reason: IdrReason, now: Instant) -> bool {
        if reason == IdrReason::Reconfigure {
            self.last_granted_at = Some(now);
            self.granted_total += 1;
            return true;
        }
        if self.inflight_idr_until.is_some_and(|u| now < u) {
            self.suppressed_total += 1;
            return false;
        }
        if self
            .last_granted_at
            .is_some_and(|t| now.saturating_duration_since(t) < self.cooldown())
        {
            self.suppressed_total += 1;
            return false;
        }
        self.last_granted_at = Some(now);
        self.granted_total += 1;
        true
    }

    pub fn stats(&self) -> (u64, u64) {
        (self.granted_total, self.suppressed_total)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn idr_arbiter_enforces_route_cooldowns_and_suppresses_storms() {
        let t0 = Instant::now();
        let mut arb = IdrArbiter::new(IdrRouteClass::DirectP2p, TuningProfile::default());
        assert!(arb.request(IdrReason::ViewerRequest, t0));
        // Duplicate BacklogDrop / PacerOverflow 50ms later MUST be suppressed!
        assert!(!arb.request(IdrReason::BacklogDrop, t0 + Duration::from_millis(50)));
        assert!(!arb.request(IdrReason::PacerOverflow, t0 + Duration::from_millis(200)));
        // After 350ms P2P cooldown, next request succeeds
        assert!(arb.request(IdrReason::ViewerRequest, t0 + Duration::from_millis(360)));
        // Reconfigure always passes immediately
        assert!(arb.request(IdrReason::Reconfigure, t0 + Duration::from_millis(370)));
        assert_eq!(arb.stats(), (3, 2));
    }
}
