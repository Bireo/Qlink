//! M3 Active Disco Path Keepalive & Continuous Best-Path Selector (`qlink-net::disco`).
//!
//! Inspired by Tailscale `wgengine/magicsock/endpoint.go`:
//! - Sends lightweight 26-byte HMAC `PROBE_PING` heartbeats every `3s` (`DISCO_HEARTBEAT_INTERVAL`)
//!   on the active direct path so aggressive carrier CGNAT pinholes (often 30-60s idle timeout)
//!   never silently expire while viewing a static desktop.
//! - Expires direct path trust after `6.5s` without verified PONG (`DISCO_TRUST_DURATION`),
//!   proactively falling back to the armed Relay socket before user input hits a blackhole.
//! - Periodically probes alternative direct candidates every `30s` (or immediately on RTT
//!   degradation `>+40ms` / `netmon` network change) and hot-switches when an alternative is
//!   `>=10ms` AND `>=15%` faster for `3` consecutive verified replies.

use crate::connector::{build_probe, verify_probe};
use crate::mux::MuxHandle;
use rand::RngCore;
use std::collections::{HashMap, VecDeque};
use std::net::SocketAddr;
use std::time::{Duration, Instant};

const PROBE_PING: u8 = 0x01;
const PROBE_PONG: u8 = 0x02;

pub const DISCO_HEARTBEAT_INTERVAL: Duration = Duration::from_secs(3);
pub const DISCO_TRUST_DURATION: Duration = Duration::from_millis(6500);
pub const DISCO_BETTER_PATH_INTERVAL: Duration = Duration::from_secs(30);
pub const DISCO_BETTER_MIN_IMPROVEMENT_MS: f64 = 10.0;
pub const DISCO_BETTER_MIN_RATIO: f64 = 0.85;
pub const DISCO_BETTER_CONSECUTIVE_WINS: u32 = 3;
pub const DISCO_MIN_SWITCH_DWELL: Duration = Duration::from_secs(15);
pub const DISCO_MAX_SWITCHES_PER_MINUTE: usize = 2;

/// Stage 5.2 / 5.3: Route- and NAT-aligned Disco keepalive + anti-flap profile.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DiscoProfile {
    pub heartbeat_interval: Duration,
    pub trust_duration: Duration,
    pub min_switch_dwell: Duration,
    pub better_consecutive_wins: u32,
    pub max_switches_per_60s: usize,
}

impl Default for DiscoProfile {
    fn default() -> Self {
        Self {
            heartbeat_interval: DISCO_HEARTBEAT_INTERVAL,
            trust_duration: DISCO_TRUST_DURATION,
            min_switch_dwell: DISCO_MIN_SWITCH_DWELL,
            better_consecutive_wins: DISCO_BETTER_CONSECUTIVE_WINS,
            max_switches_per_60s: DISCO_MAX_SWITCHES_PER_MINUTE,
        }
    }
}

impl DiscoProfile {
    /// Local Area Network direct link: lower overhead 5s heartbeat, 12s trust window.
    pub fn lan() -> Self {
        Self {
            heartbeat_interval: Duration::from_secs(5),
            trust_duration: Duration::from_secs(12),
            ..Self::default()
        }
    }

    /// Standard broadband/Cone P2P: 3s heartbeat, 7.5s trust window.
    pub fn wan_p2p() -> Self {
        Self {
            heartbeat_interval: Duration::from_secs(3),
            trust_duration: Duration::from_millis(7500),
            ..Self::default()
        }
    }

    /// Aggressive CGNAT / cellular hotspot / Symmetric NAT: 2s keepalive (4-7x margin against 10-15s NAT timeouts).
    pub fn aggressive_nat() -> Self {
        Self {
            heartbeat_interval: Duration::from_secs(2),
            trust_duration: Duration::from_millis(6500),
            ..Self::default()
        }
    }

    /// Conservative anti-flap profile after repeated instability.
    pub fn safe_plan1() -> Self {
        Self {
            heartbeat_interval: Duration::from_secs(3),
            trust_duration: Duration::from_millis(8500),
            min_switch_dwell: Duration::from_secs(30),
            better_consecutive_wins: 5,
            max_switches_per_60s: 1,
        }
    }
}

/// Stage 5.3: Continuous direct-path quality telemetry snapshot (RTT + loss + bandwidth trend).
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct PathQualitySnapshot {
    pub rtt_ema_ms: f64,
    pub rtt_baseline_ms: f64,
    pub probe_loss_pct: f64,
    pub quic_loss_pct: f64,
    pub est_bw_kbps: f64,
    pub degraded_streak: u32,
    pub switches_last_60s: usize,
}

#[derive(Clone, Debug, PartialEq)]
pub enum DiscoAction {
    None,
    /// Send a keepalive heartbeat on the active direct address.
    SendHeartbeat(SocketAddr),
    /// Direct path failed to answer Disco heartbeats for > trust_duration -> fail over / recover.
    TrustExpired {
        stale_addr: SocketAddr,
        silent_ms: u64,
    },
    /// Time to probe alternative direct candidates (periodic 30s or RTT/quality degradation).
    ProbeAlternatives,
    /// Alternative path beat active path for N consecutive probes (respecting dwell & anti-flap cap).
    SwitchToBetter {
        new_addr: SocketAddr,
        new_rtt_ms: f64,
        old_rtt_ms: f64,
    },
    /// Active direct path sustained severe quality degradation (loss/RTT/BW) for >=3 cycles.
    QualityDegraded {
        active_addr: SocketAddr,
        rtt_ms: f64,
        loss_pct: f64,
        est_bw_kbps: f64,
    },
}

#[derive(Clone, Debug)]
struct AltWinStreak {
    wins: u32,
    ema_rtt_ms: f64,
}

/// Deterministic state machine governing active Disco keepalives, trust expiry,
/// 3D path quality monitoring (RTT/loss/bandwidth), and anti-flap better-path roaming.
pub struct DiscoTracker {
    profile: DiscoProfile,
    active_direct: Option<SocketAddr>,
    active_ema_rtt_ms: Option<f64>,
    baseline_rtt_ms: Option<f64>,
    last_heartbeat_tx: Option<Instant>,
    last_direct_pong: Option<Instant>,
    last_alt_probe: Instant,
    alt_streaks: HashMap<SocketAddr, AltWinStreak>,
    pending: HashMap<[u8; 8], (SocketAddr, Instant)>,
    trust_expired_notified: bool,
    /// Sliding window of last 10 active-path probe outcomes (`true = PONG`, `false = timed out`).
    active_probe_window: VecDeque<bool>,
    quic_loss_pct: f64,
    est_bw_kbps: f64,
    peak_bw_kbps: f64,
    degraded_streak: u32,
    last_switch_at: Option<Instant>,
    switch_history: VecDeque<Instant>,
}

impl DiscoTracker {
    pub fn new(now: Instant) -> Self {
        Self::with_profile(now, DiscoProfile::default())
    }

    pub fn with_profile(now: Instant, profile: DiscoProfile) -> Self {
        Self {
            profile,
            active_direct: None,
            active_ema_rtt_ms: None,
            baseline_rtt_ms: None,
            last_heartbeat_tx: None,
            last_direct_pong: None,
            last_alt_probe: now,
            alt_streaks: HashMap::new(),
            pending: HashMap::new(),
            trust_expired_notified: false,
            active_probe_window: VecDeque::with_capacity(12),
            quic_loss_pct: 0.0,
            est_bw_kbps: 0.0,
            peak_bw_kbps: 0.0,
            degraded_streak: 0,
            last_switch_at: None,
            switch_history: VecDeque::with_capacity(8),
        }
    }

    pub fn profile(&self) -> DiscoProfile {
        self.profile
    }

    pub fn set_profile(&mut self, profile: DiscoProfile) {
        self.profile = profile;
    }

    pub fn set_active_direct(&mut self, addr: SocketAddr, initial_rtt_ms: f64, now: Instant) {
        self.active_direct = Some(addr);
        let rtt = if initial_rtt_ms.is_finite() && initial_rtt_ms > 0.0 {
            Some(initial_rtt_ms)
        } else {
            None
        };
        self.active_ema_rtt_ms = rtt;
        self.baseline_rtt_ms = rtt;
        self.last_direct_pong = Some(now);
        self.last_heartbeat_tx = Some(now);
        self.alt_streaks.clear();
        self.active_probe_window.clear();
        self.degraded_streak = 0;
        self.trust_expired_notified = false;
    }

    pub fn clear_active_direct(&mut self) {
        self.active_direct = None;
        self.active_ema_rtt_ms = None;
        self.baseline_rtt_ms = None;
        self.last_direct_pong = None;
        self.active_probe_window.clear();
        self.degraded_streak = 0;
        self.trust_expired_notified = false;
    }

    pub fn active_direct(&self) -> Option<SocketAddr> {
        self.active_direct
    }

    pub fn active_rtt_ms(&self) -> Option<f64> {
        self.active_ema_rtt_ms
    }

    fn record_probe_outcome(&mut self, ok: bool) {
        if self.active_probe_window.len() >= 10 {
            self.active_probe_window.pop_front();
        }
        self.active_probe_window.push_back(ok);
    }

    pub fn probe_loss_pct(&self) -> f64 {
        if self.active_probe_window.is_empty() {
            return 0.0;
        }
        let lost = self.active_probe_window.iter().filter(|&&ok| !ok).count();
        (lost as f64 / self.active_probe_window.len() as f64) * 100.0
    }

    fn prune_switch_history(&mut self, now: Instant) {
        while self
            .switch_history
            .front()
            .is_some_and(|t| now.saturating_duration_since(*t) > Duration::from_secs(60))
        {
            self.switch_history.pop_front();
        }
    }

    /// Returns `true` if anti-flap dwell hysteresis and 60s switch cap permit a proactive switch.
    pub fn can_switch_now(&mut self, now: Instant) -> bool {
        self.prune_switch_history(now);
        if self.switch_history.len() >= self.profile.max_switches_per_60s {
            return false;
        }
        if let Some(prev) = self.last_switch_at {
            if now.saturating_duration_since(prev) < self.profile.min_switch_dwell {
                return false;
            }
        }
        true
    }

    /// Feeds live QUIC transport RTT, loss %, and estimated bandwidth (kbps) for 3D quality evaluation.
    /// Emits `DiscoAction::QualityDegraded` only after 3 consecutive degraded windows (anti-spike hysteresis).
    pub fn update_transport_quality(
        &mut self,
        quic_rtt_ms: f64,
        quic_loss_pct: f64,
        est_bw_kbps: f64,
        now: Instant,
    ) -> DiscoAction {
        let Some(active) = self.active_direct else {
            return DiscoAction::None;
        };
        if quic_rtt_ms.is_finite() && quic_rtt_ms > 0.0 {
            let ema = match self.active_ema_rtt_ms {
                Some(prev) => prev * 0.8 + quic_rtt_ms * 0.2,
                None => quic_rtt_ms,
            };
            self.active_ema_rtt_ms = Some(ema);
            let base = self.baseline_rtt_ms.get_or_insert(ema);
            if ema < *base {
                *base = ema;
            }
        }
        if quic_loss_pct.is_finite() && quic_loss_pct >= 0.0 {
            self.quic_loss_pct = quic_loss_pct.clamp(0.0, 100.0);
        }
        if est_bw_kbps.is_finite() && est_bw_kbps > 0.0 {
            self.est_bw_kbps = est_bw_kbps;
            if est_bw_kbps > self.peak_bw_kbps {
                self.peak_bw_kbps = est_bw_kbps;
            }
        }

        let effective_loss = self.quic_loss_pct.max(self.probe_loss_pct());
        let rtt_now = self.active_ema_rtt_ms.unwrap_or(quic_rtt_ms.max(0.0));
        let rtt_base = self.baseline_rtt_ms.unwrap_or(rtt_now);
        let rtt_delta = (rtt_now - rtt_base).max(0.0);
        let bw_collapsed = self.peak_bw_kbps >= 4_000.0
            && self.est_bw_kbps > 0.0
            && self.est_bw_kbps < self.peak_bw_kbps * 0.20
            && effective_loss >= 8.0;
        let is_degraded = effective_loss >= 15.0 || rtt_delta >= 120.0 || bw_collapsed;

        if is_degraded {
            self.degraded_streak = self.degraded_streak.saturating_add(1);
            if self.degraded_streak >= 3 && self.can_switch_now(now) {
                self.degraded_streak = 0;
                self.last_alt_probe = now;
                return DiscoAction::QualityDegraded {
                    active_addr: active,
                    rtt_ms: rtt_now,
                    loss_pct: effective_loss,
                    est_bw_kbps: self.est_bw_kbps,
                };
            }
        } else {
            self.degraded_streak = 0;
        }
        DiscoAction::None
    }

    pub fn quality_snapshot(&mut self, now: Instant) -> PathQualitySnapshot {
        self.prune_switch_history(now);
        PathQualitySnapshot {
            rtt_ema_ms: self.active_ema_rtt_ms.unwrap_or(0.0),
            rtt_baseline_ms: self.baseline_rtt_ms.unwrap_or(0.0),
            probe_loss_pct: self.probe_loss_pct(),
            quic_loss_pct: self.quic_loss_pct,
            est_bw_kbps: self.est_bw_kbps,
            degraded_streak: self.degraded_streak,
            switches_last_60s: self.switch_history.len(),
        }
    }

    /// Registers an outbound probe nonce sent to `target` at `now`.
    pub fn track_probe(&mut self, nonce: [u8; 8], target: SocketAddr, now: Instant) {
        if self.pending.len() >= 128 {
            self.pending
                .retain(|_, (_, sent)| now.saturating_duration_since(*sent) < Duration::from_secs(10));
        }
        self.pending.insert(nonce, (target, now));
        if self.active_direct == Some(target) {
            self.last_heartbeat_tx = Some(now);
        }
    }

    /// Processes an incoming verified `PROBE_PONG` and updates RTT / trust / better-path streaks.
    pub fn on_pong(&mut self, from: SocketAddr, nonce: [u8; 8], now: Instant) -> DiscoAction {
        let Some((_sent_to, sent_at)) = self.pending.remove(&nonce) else {
            return DiscoAction::None;
        };
        let rtt_ms = (now.saturating_duration_since(sent_at).as_secs_f64() * 1000.0).max(0.1);

        if self.active_direct == Some(from) {
            self.last_direct_pong = Some(now);
            self.trust_expired_notified = false;
            self.record_probe_outcome(true);
            let ema = match self.active_ema_rtt_ms {
                Some(prev) => prev * 0.75 + rtt_ms * 0.25,
                None => rtt_ms,
            };
            self.active_ema_rtt_ms = Some(ema);
            let base = self.baseline_rtt_ms.get_or_insert(ema);
            if ema < *base {
                *base = ema;
            }
            // If active path degraded sharply (>+40ms over baseline), trigger early alt probe
            if ema - *base >= 40.0
                && now.saturating_duration_since(self.last_alt_probe) >= Duration::from_secs(5)
            {
                self.last_alt_probe = now;
                return DiscoAction::ProbeAlternatives;
            }
            return DiscoAction::None;
        }

        // Alternative candidate replied! Check if it consistently beats the active direct path.
        let Some(cur_rtt) = self.active_ema_rtt_ms else {
            return DiscoAction::None;
        };
        let entry = self.alt_streaks.entry(from).or_insert(AltWinStreak {
            wins: 0,
            ema_rtt_ms: rtt_ms,
        });
        entry.ema_rtt_ms = if entry.wins == 0 {
            rtt_ms
        } else {
            entry.ema_rtt_ms * 0.6 + rtt_ms * 0.4
        };

        let is_materially_faster = entry.ema_rtt_ms <= cur_rtt * DISCO_BETTER_MIN_RATIO
            && (cur_rtt - entry.ema_rtt_ms) >= DISCO_BETTER_MIN_IMPROVEMENT_MS;
        if is_materially_faster {
            entry.wins += 1;
            let new_rtt = entry.ema_rtt_ms;
            let req_wins = self.profile.better_consecutive_wins;
            if entry.wins >= req_wins {
                if !self.can_switch_now(now) {
                    return DiscoAction::None;
                }
                self.set_active_direct(from, new_rtt, now);
                self.last_switch_at = Some(now);
                self.switch_history.push_back(now);
                return DiscoAction::SwitchToBetter {
                    new_addr: from,
                    new_rtt_ms: new_rtt,
                    old_rtt_ms: cur_rtt,
                };
            }
        } else {
            entry.wins = 0;
        }
        DiscoAction::None
    }

    /// Evaluates timers at `now` and returns the next scheduled Disco action.
    pub fn poll_due(&mut self, now: Instant) -> DiscoAction {
        let Some(active) = self.active_direct else {
            return DiscoAction::None;
        };

        // Reap timed-out active probes (> 2.5s) into the probe loss window.
        let mut expired_active = 0usize;
        self.pending.retain(|_, (target, sent)| {
            if now.saturating_duration_since(*sent) >= Duration::from_millis(2500) {
                if *target == active {
                    expired_active += 1;
                }
                false
            } else {
                true
            }
        });
        for _ in 0..expired_active {
            self.record_probe_outcome(false);
        }

        // 1) Check direct trust expiration (profile-aligned NAT keepalive window)
        if let Some(last_pong) = self.last_direct_pong {
            let silent = now.saturating_duration_since(last_pong);
            if silent >= self.profile.trust_duration && !self.trust_expired_notified {
                self.trust_expired_notified = true;
                return DiscoAction::TrustExpired {
                    stale_addr: active,
                    silent_ms: silent.as_millis() as u64,
                };
            }
        }

        // 2) Check active heartbeat schedule (2s aggressive NAT / 3s WAN / 5s LAN)
        let hb_due = self
            .last_heartbeat_tx
            .is_none_or(|t| now.saturating_duration_since(t) >= self.profile.heartbeat_interval);
        if hb_due {
            self.last_heartbeat_tx = Some(now);
            return DiscoAction::SendHeartbeat(active);
        }

        // 3) Check 30s periodic better-path probing
        if now.saturating_duration_since(self.last_alt_probe) >= DISCO_BETTER_PATH_INTERVAL {
            self.last_alt_probe = now;
            return DiscoAction::ProbeAlternatives;
        }

        DiscoAction::None
    }

    /// Sends one authenticated Disco `PROBE_PING` over `mux` to `target` and tracks its nonce.
    pub async fn send_ping(
        &mut self,
        mux: &MuxHandle,
        probe_key: &[u8; 32],
        target: SocketAddr,
    ) -> std::io::Result<()> {
        let mut nonce = [0u8; 8];
        rand::thread_rng().fill_bytes(&mut nonce);
        let ping = build_probe(PROBE_PING, nonce, probe_key);
        let now = Instant::now();
        mux.send_raw(&ping, target).await?;
        self.track_probe(nonce, target, now);
        Ok(())
    }

    /// Handles a raw probe datagram: echoes `PONG` on `PING` (keeping peer pinholes alive) or
    /// advances RTT/roaming state on `PONG`.
    pub async fn handle_packet(
        &mut self,
        mux: &MuxHandle,
        probe_key: &[u8; 32],
        from: SocketAddr,
        data: &[u8],
    ) -> DiscoAction {
        let Some((kind, nonce)) = verify_probe(data, probe_key) else {
            return DiscoAction::None;
        };
        if kind == PROBE_PING {
            let pong = build_probe(PROBE_PONG, nonce, probe_key);
            let _ = mux.send_raw(&pong, from).await;
            DiscoAction::None
        } else if kind == PROBE_PONG {
            self.on_pong(from, nonce, Instant::now())
        } else {
            DiscoAction::None
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn disco_triggers_heartbeat_at_3s_and_expires_trust_at_6500ms() {
        let t0 = Instant::now();
        let addr: SocketAddr = "1.2.3.4:5000".parse().unwrap();
        let mut disco = DiscoTracker::new(t0);
        disco.set_active_direct(addr, 25.0, t0);

        assert_eq!(disco.poll_due(t0 + Duration::from_secs(2)), DiscoAction::None);
        assert_eq!(
            disco.poll_due(t0 + Duration::from_secs(3)),
            DiscoAction::SendHeartbeat(addr)
        );
        // Without a PONG, trust expires at 6.5s
        let expired = disco.poll_due(t0 + Duration::from_millis(6600));
        assert!(
            matches!(expired, DiscoAction::TrustExpired { stale_addr, .. } if stale_addr == addr),
            "expected TrustExpired, got {expired:?}"
        );
    }

    #[test]
    fn disco_switches_to_faster_alternative_after_3_consecutive_wins() {
        let t0 = Instant::now();
        let slow: SocketAddr = "1.2.3.4:5000".parse().unwrap();
        let fast: SocketAddr = "192.168.1.10:5000".parse().unwrap();
        let mut disco = DiscoTracker::new(t0);
        disco.set_active_direct(slow, 60.0, t0);

        for i in 0..3u8 {
            let nonce = [i; 8];
            let send_t = t0 + Duration::from_millis(100 * (i as u64 + 1));
            disco.track_probe(nonce, fast, send_t);
            let act = disco.on_pong(fast, nonce, send_t + Duration::from_millis(5));
            if i < 2 {
                assert_eq!(act, DiscoAction::None);
            } else {
                assert!(
                    matches!(act, DiscoAction::SwitchToBetter { new_addr, .. } if new_addr == fast),
                    "expected SwitchToBetter on 3rd win, got {act:?}"
                );
            }
        }
        assert_eq!(disco.active_direct(), Some(fast));
    }

    #[test]
    fn stage5_disco_enforces_dwell_hysteresis_and_60s_anti_flap_cap() {
        let t0 = Instant::now();
        let p1: SocketAddr = "1.2.3.4:5000".parse().unwrap();
        let p2: SocketAddr = "192.168.1.10:5000".parse().unwrap();
        let p3: SocketAddr = "192.168.1.11:5000".parse().unwrap();
        let mut disco = DiscoTracker::new(t0);
        disco.set_active_direct(p1, 80.0, t0);

        // 1st switch: p1 -> p2 at t0+300ms succeeds after 3 wins
        for i in 0..3u8 {
            let t = t0 + Duration::from_millis(100 * (i as u64 + 1));
            disco.track_probe([1, i, 0, 0, 0, 0, 0, 0], p2, t);
            let act = disco.on_pong(p2, [1, i, 0, 0, 0, 0, 0, 0], t + Duration::from_millis(20));
            if i == 2 {
                assert!(matches!(act, DiscoAction::SwitchToBetter { new_addr, .. } if new_addr == p2));
            }
        }

        // Immediately trying to switch to an even faster p3 within 15s dwell MUST be blocked!
        for i in 0..4u8 {
            let t = t0 + Duration::from_secs(2) + Duration::from_millis(100 * i as u64);
            disco.track_probe([2, i, 0, 0, 0, 0, 0, 0], p3, t);
            let act = disco.on_pong(p3, [2, i, 0, 0, 0, 0, 0, 0], t + Duration::from_millis(2));
            assert_eq!(act, DiscoAction::None, "must not flap within 15s dwell");
        }
        assert_eq!(disco.active_direct(), Some(p2));

        // After 16s dwell, 2nd switch (p2 -> p3) is permitted
        let t16 = t0 + Duration::from_secs(16);
        disco.track_probe([3, 0, 0, 0, 0, 0, 0, 0], p3, t16);
        let act = disco.on_pong(p3, [3, 0, 0, 0, 0, 0, 0, 0], t16 + Duration::from_millis(2));
        assert!(matches!(act, DiscoAction::SwitchToBetter { new_addr, .. } if new_addr == p3));

        // Even after another 16s (t=32s, still within 60s window), 3rd switch is blocked by max 2/60s cap!
        let t33 = t0 + Duration::from_secs(33);
        assert!(!disco.can_switch_now(t33), "60s max-2 anti-flap cap must hold");
        // After 61s from first switch, cap opens again
        assert!(disco.can_switch_now(t0 + Duration::from_secs(62)));
    }

    #[test]
    fn stage5_disco_3d_quality_degradation_requires_3_sustained_cycles() {
        let t0 = Instant::now();
        let active: SocketAddr = "114.242.10.20:40000".parse().unwrap();
        let mut disco = DiscoTracker::with_profile(t0, DiscoProfile::aggressive_nat());
        assert_eq!(disco.profile().heartbeat_interval, Duration::from_secs(2));
        disco.set_active_direct(active, 25.0, t0);

        // Single spike -> must NOT trigger degradation
        assert_eq!(
            disco.update_transport_quality(160.0, 20.0, 2000.0, t0 + Duration::from_secs(1)),
            DiscoAction::None
        );
        // Recovery resets streak
        assert_eq!(
            disco.update_transport_quality(26.0, 0.5, 12000.0, t0 + Duration::from_secs(2)),
            DiscoAction::None
        );
        // 3 consecutive degraded cycles trigger QualityDegraded
        assert_eq!(
            disco.update_transport_quality(30.0, 18.0, 4000.0, t0 + Duration::from_secs(3)),
            DiscoAction::None
        );
        assert_eq!(
            disco.update_transport_quality(30.0, 20.0, 3000.0, t0 + Duration::from_secs(4)),
            DiscoAction::None
        );
        let deg = disco.update_transport_quality(30.0, 22.0, 2500.0, t0 + Duration::from_secs(5));
        assert!(
            matches!(deg, DiscoAction::QualityDegraded { active_addr, loss_pct, .. } if active_addr == active && loss_pct >= 20.0),
            "expected QualityDegraded on 3rd consecutive cycle, got {deg:?}"
        );
    }
}
