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
use std::collections::HashMap;
use std::net::SocketAddr;
use std::time::{Duration, Instant};

const PROBE_PING: u8 = 0x01;
const PROBE_PONG: u8 = 0x02;

pub const DISCO_HEARTBEAT_INTERVAL: Duration = Duration::from_secs(3);
pub const DISCO_TRUST_DURATION: Duration = Duration::from_millis(6500);
pub const DISCO_BETTER_PATH_INTERVAL: Duration = Duration::from_secs(30);
pub const DISCO_BETTER_MIN_IMPROVEMENT_MS: f64 = 15.0;
pub const DISCO_BETTER_MIN_RATIO: f64 = 0.80;
pub const DISCO_BETTER_CONSECUTIVE_WINS: u32 = 3;
pub const DISCO_SWITCH_COOLDOWN: Duration = Duration::from_secs(30);
pub const DISCO_PROBE_MAX_AGE: Duration = Duration::from_secs(2);

/// Returns true when `addr` is a private/loopback/link-local LAN address that should never
/// be opportunistically preempted by a public WAN/IPv6 candidate while healthy.
pub fn is_private_lan_addr(addr: SocketAddr) -> bool {
    match addr {
        SocketAddr::V4(v4) => {
            let ip = v4.ip();
            ip.is_private() || ip.is_loopback() || ip.is_link_local()
        }
        SocketAddr::V6(v6) => {
            let ip = v6.ip();
            if let Some(mapped) = ip.to_ipv4_mapped() {
                mapped.is_private() || mapped.is_loopback() || mapped.is_link_local()
            } else {
                let seg0 = ip.segments()[0];
                ip.is_loopback() || (seg0 & 0xfe00) == 0xfc00 || (seg0 & 0xffc0) == 0xfe80
            }
        }
    }
}

fn same_peer_addr(a: SocketAddr, b: SocketAddr) -> bool {
    let norm = |s: SocketAddr| match s {
        SocketAddr::V6(v6) => match v6.ip().to_ipv4_mapped() {
            Some(v4) => SocketAddr::new(std::net::IpAddr::V4(v4), v6.port()),
            None => s,
        },
        other => other,
    };
    norm(a) == norm(b)
}

#[derive(Clone, Debug, PartialEq)]
pub enum DiscoAction {
    None,
    /// Send a 3s keepalive heartbeat on the active direct address.
    SendHeartbeat(SocketAddr),
    /// Direct path failed to answer Disco heartbeats for >6.5s -> proactively fail over to Relay.
    TrustExpired {
        stale_addr: SocketAddr,
        silent_ms: u64,
    },
    /// Time to probe alternative direct candidates (periodic 30s or RTT degradation).
    ProbeAlternatives,
    /// Alternative path beat active path for 3 consecutive probes -> seamless dual-send hot switch!
    SwitchToBetter {
        new_addr: SocketAddr,
        new_rtt_ms: f64,
        old_rtt_ms: f64,
    },
}

#[derive(Clone, Debug)]
struct AltWinStreak {
    wins: u32,
    ema_rtt_ms: f64,
}

/// Deterministic state machine governing active Disco keepalives, trust expiry, and better-path roaming.
pub struct DiscoTracker {
    active_direct: Option<SocketAddr>,
    active_ema_rtt_ms: Option<f64>,
    quic_rtt_ms: Option<f64>,
    baseline_rtt_ms: Option<f64>,
    last_heartbeat_tx: Option<Instant>,
    last_direct_pong: Option<Instant>,
    last_alt_probe: Instant,
    last_switch_at: Option<Instant>,
    alt_streaks: HashMap<SocketAddr, AltWinStreak>,
    pending: HashMap<[u8; 8], (SocketAddr, Instant)>,
    trust_expired_notified: bool,
}

impl DiscoTracker {
    pub fn new(now: Instant) -> Self {
        Self {
            active_direct: None,
            active_ema_rtt_ms: None,
            quic_rtt_ms: None,
            baseline_rtt_ms: None,
            last_heartbeat_tx: None,
            last_direct_pong: None,
            last_alt_probe: now,
            last_switch_at: None,
            alt_streaks: HashMap::new(),
            pending: HashMap::new(),
            trust_expired_notified: false,
        }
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
        self.trust_expired_notified = false;
    }

    /// Feeds Quinn's live smoothed QUIC RTT on the active path so queued/delayed UDP probe replies
    /// can never falsely inflate the active path RTT above ground truth.
    pub fn observe_quic_rtt(&mut self, quic_rtt_ms: f64) {
        if quic_rtt_ms.is_finite() && quic_rtt_ms > 0.0 && quic_rtt_ms < 5_000.0 {
            self.quic_rtt_ms = Some(quic_rtt_ms);
        }
    }

    pub fn clear_active_direct(&mut self) {
        self.active_direct = None;
        self.active_ema_rtt_ms = None;
        self.quic_rtt_ms = None;
        self.baseline_rtt_ms = None;
        self.last_direct_pong = None;
        self.trust_expired_notified = false;
    }

    pub fn active_direct(&self) -> Option<SocketAddr> {
        self.active_direct
    }

    pub fn active_rtt_ms(&self) -> Option<f64> {
        self.active_ema_rtt_ms
    }

    /// Registers an outbound probe nonce sent to `target` at `now`.
    pub fn track_probe(&mut self, nonce: [u8; 8], target: SocketAddr, now: Instant) {
        self.pending
            .retain(|_, (_, sent)| now.saturating_duration_since(*sent) <= DISCO_PROBE_MAX_AGE);
        if self.pending.len() >= 128 {
            self.pending.clear();
        }
        self.pending.insert(nonce, (target, now));
        if self.active_direct.is_some_and(|a| same_peer_addr(a, target)) {
            self.last_heartbeat_tx = Some(now);
        }
    }

    /// Processes an incoming verified `PROBE_PONG` and updates RTT / trust / better-path streaks.
    pub fn on_pong(&mut self, from: SocketAddr, nonce: [u8; 8], now: Instant) -> DiscoAction {
        let Some((sent_to, sent_at)) = self.pending.remove(&nonce) else {
            return DiscoAction::None;
        };
        if !same_peer_addr(sent_to, from) {
            return DiscoAction::None;
        }
        let elapsed = now.saturating_duration_since(sent_at);
        // Reject stale replies that sat unread in a socket/channel buffer (>2s) so they can never
        // poison `active_ema_rtt_ms` and trigger false 27s LAN<->WAN ping-pong switches!
        if elapsed > DISCO_PROBE_MAX_AGE {
            return DiscoAction::None;
        }
        let rtt_ms = (elapsed.as_secs_f64() * 1000.0).max(0.1);

        if self.active_direct.is_some_and(|a| same_peer_addr(a, from)) {
            self.last_direct_pong = Some(now);
            self.trust_expired_notified = false;
            // Cross-check single UDP probe spike against Quinn's live QUIC RTT when available.
            let trusted_rtt = match self.quic_rtt_ms {
                Some(q) if rtt_ms > (q * 2.5).max(q + 80.0) => (q * 1.5).min(rtt_ms),
                _ => rtt_ms,
            };
            let ema = match self.active_ema_rtt_ms {
                Some(prev) => prev * 0.75 + trusted_rtt * 0.25,
                None => trusted_rtt,
            };
            self.active_ema_rtt_ms = Some(ema);
            let base = self.baseline_rtt_ms.get_or_insert(ema);
            if ema < *base {
                *base = ema;
            }
            // If active non-LAN path degraded sharply (>+40ms over baseline), trigger early alt probe
            let active_is_lan = self.active_direct.is_some_and(is_private_lan_addr);
            if !active_is_lan
                && ema - *base >= 40.0
                && now.saturating_duration_since(self.last_alt_probe) >= Duration::from_secs(5)
            {
                self.last_alt_probe = now;
                return DiscoAction::ProbeAlternatives;
            }
            return DiscoAction::None;
        }

        // Never preempt a healthy private LAN direct link with a public WAN/IPv6 candidate!
        if let Some(active) = self.active_direct {
            if is_private_lan_addr(active) && !is_private_lan_addr(from) && !self.trust_expired_notified {
                self.alt_streaks.remove(&from);
                return DiscoAction::None;
            }
        }
        // Post-switch 30s cooldown prevents WAN/5G route flapping.
        if self
            .last_switch_at
            .is_some_and(|t| now.saturating_duration_since(t) < DISCO_SWITCH_COOLDOWN)
        {
            self.alt_streaks.clear();
            return DiscoAction::None;
        }

        // Alternative candidate replied! Cross-check active path against Quinn's live QUIC RTT
        // so a stale or jittered probe can never make the active path look artificially worse.
        let Some(cur_rtt) = (match (self.active_ema_rtt_ms, self.quic_rtt_ms) {
            (Some(p), Some(q)) => Some(p.min(q * 1.25)),
            (Some(p), None) => Some(p),
            (None, Some(q)) => Some(q),
            (None, None) => None,
        }) else {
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

        // When currently on WAN/IPv6 and a reachable private LAN candidate replies cleanly (<=30ms),
        // promote to private LAN even if RTT difference is small (e.g. 11ms IPv6 -> 10ms LAN).
        let lan_upgrade = self
            .active_direct
            .is_some_and(|a| !is_private_lan_addr(a))
            && is_private_lan_addr(from)
            && entry.ema_rtt_ms <= 30.0
            && entry.ema_rtt_ms <= cur_rtt + 5.0;
        let is_materially_faster = lan_upgrade
            || (entry.ema_rtt_ms <= cur_rtt * DISCO_BETTER_MIN_RATIO
                && (cur_rtt - entry.ema_rtt_ms) >= DISCO_BETTER_MIN_IMPROVEMENT_MS);
        if is_materially_faster {
            entry.wins += 1;
            if entry.wins >= DISCO_BETTER_CONSECUTIVE_WINS {
                let new_rtt = entry.ema_rtt_ms;
                self.set_active_direct(from, new_rtt, now);
                self.last_switch_at = Some(now);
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
        self.pending
            .retain(|_, (_, sent)| now.saturating_duration_since(*sent) <= DISCO_PROBE_MAX_AGE);
        let Some(active) = self.active_direct else {
            return DiscoAction::None;
        };

        // 1) Check 6.5s direct trust expiration (Tailscale trustUDPAddrDuration parity)
        if let Some(last_pong) = self.last_direct_pong {
            let silent = now.saturating_duration_since(last_pong);
            if silent >= DISCO_TRUST_DURATION && !self.trust_expired_notified {
                self.trust_expired_notified = true;
                return DiscoAction::TrustExpired {
                    stale_addr: active,
                    silent_ms: silent.as_millis() as u64,
                };
            }
        }

        // 2) Check 3s active heartbeat schedule
        let hb_due = self
            .last_heartbeat_tx
            .is_none_or(|t| now.saturating_duration_since(t) >= DISCO_HEARTBEAT_INTERVAL);
        if hb_due {
            self.last_heartbeat_tx = Some(now);
            return DiscoAction::SendHeartbeat(active);
        }

        // 3) Check 30s periodic better-path probing (skipped while healthy private LAN is active)
        let cooldown_clear = self
            .last_switch_at
            .is_none_or(|t| now.saturating_duration_since(t) >= DISCO_SWITCH_COOLDOWN);
        if !is_private_lan_addr(active)
            && cooldown_clear
            && now.saturating_duration_since(self.last_alt_probe) >= DISCO_BETTER_PATH_INTERVAL
        {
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
    fn disco_rejects_stale_queued_pongs_and_never_preempts_healthy_lan() {
        let t0 = Instant::now();
        let lan: SocketAddr = "10.48.249.24:5000".parse().unwrap();
        let pub_v6: SocketAddr = "[2408:846a:9900:452b::1]:5000".parse().unwrap();
        let mut disco = DiscoTracker::new(t0);
        disco.set_active_direct(lan, 14.0, t0);
        disco.observe_quic_rtt(14.0);

        // Simulate stale PONG sitting 6 seconds in channel buffer -> must be ignored
        let stale_nonce = [9u8; 8];
        disco.track_probe(stale_nonce, lan, t0);
        assert_eq!(
            disco.on_pong(lan, stale_nonce, t0 + Duration::from_secs(6)),
            DiscoAction::None
        );
        assert!(
            disco.active_rtt_ms().unwrap() < 20.0,
            "stale 6s pong must not poison active_ema_rtt_ms"
        );

        // Even if public IPv6 replies in 2ms for 5 consecutive rounds, healthy LAN must stay locked
        for i in 0..5u8 {
            let n = [i + 1; 8];
            let send_t = t0 + Duration::from_millis(100 * (i as u64 + 1));
            disco.track_probe(n, pub_v6, send_t);
            let act = disco.on_pong(pub_v6, n, send_t + Duration::from_millis(2));
            assert_eq!(act, DiscoAction::None);
        }
        assert_eq!(disco.active_direct(), Some(lan));
    }

    #[test]
    fn disco_quic_rtt_crosscheck_and_30s_cooldown_prevent_wan_flapping() {
        let t0 = Instant::now();
        let v4: SocketAddr = "120.230.10.5:5000".parse().unwrap();
        let v6: SocketAddr = "[2408:846a:9900::1]:5000".parse().unwrap();
        let mut disco = DiscoTracker::new(t0);
        disco.set_active_direct(v4, 80.0, t0);
        // Live QUIC says v4 is actually 35ms -> v6 at 30ms is NOT >=20% and >=15ms faster
        disco.observe_quic_rtt(35.0);
        for i in 0..4u8 {
            let n = [i + 10; 8];
            let send_t = t0 + Duration::from_millis(200 * (i as u64 + 1));
            disco.track_probe(n, v6, send_t);
            assert_eq!(
                disco.on_pong(v6, n, send_t + Duration::from_millis(30)),
                DiscoAction::None
            );
        }
        assert_eq!(disco.active_direct(), Some(v4));

        // Now QUIC confirms v4 really degraded to 95ms, v6 is 40ms -> 3 clean wins switch to v6
        disco.observe_quic_rtt(95.0);
        let mut switched_at = t0;
        for i in 0..3u8 {
            let n = [i + 20; 8];
            let send_t = t0 + Duration::from_secs(2) + Duration::from_millis(200 * (i as u64 + 1));
            disco.track_probe(n, v6, send_t);
            let act = disco.on_pong(v6, n, send_t + Duration::from_millis(40));
            if i == 2 {
                assert!(matches!(act, DiscoAction::SwitchToBetter { new_addr, .. } if new_addr == v6));
                switched_at = send_t + Duration::from_millis(40);
            }
        }
        assert_eq!(disco.active_direct(), Some(v6));

        // Within 30s post-switch cooldown, even a 5ms reply on v4 must NOT flip back
        disco.observe_quic_rtt(80.0);
        for i in 0..4u8 {
            let n = [i + 30; 8];
            let send_t = switched_at + Duration::from_secs(5) + Duration::from_millis(100 * i as u64);
            disco.track_probe(n, v4, send_t);
            assert_eq!(
                disco.on_pong(v4, n, send_t + Duration::from_millis(5)),
                DiscoAction::None
            );
        }
        assert_eq!(disco.active_direct(), Some(v6));
    }
}
