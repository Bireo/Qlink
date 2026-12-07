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
pub const DISCO_BETTER_MIN_IMPROVEMENT_MS: f64 = 10.0;
pub const DISCO_BETTER_MIN_RATIO: f64 = 0.85;
pub const DISCO_BETTER_CONSECUTIVE_WINS: u32 = 3;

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
    baseline_rtt_ms: Option<f64>,
    last_heartbeat_tx: Option<Instant>,
    last_direct_pong: Option<Instant>,
    last_alt_probe: Instant,
    alt_streaks: HashMap<SocketAddr, AltWinStreak>,
    pending: HashMap<[u8; 8], (SocketAddr, Instant)>,
    trust_expired_notified: bool,
}

impl DiscoTracker {
    pub fn new(now: Instant) -> Self {
        Self {
            active_direct: None,
            active_ema_rtt_ms: None,
            baseline_rtt_ms: None,
            last_heartbeat_tx: None,
            last_direct_pong: None,
            last_alt_probe: now,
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

    pub fn clear_active_direct(&mut self) {
        self.active_direct = None;
        self.active_ema_rtt_ms = None;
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
            if entry.wins >= DISCO_BETTER_CONSECUTIVE_WINS {
                let new_rtt = entry.ema_rtt_ms;
                self.set_active_direct(from, new_rtt, now);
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
}
