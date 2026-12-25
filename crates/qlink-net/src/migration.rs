//! Phase 2.2: Hybrid Hot-Switch & Background Relay -> P2P Promotion Engine (R1).
//!
//! Coordinates three zero-drop resilience layers on top of `MuxHandle`'s Logical Peer Alias table:
//! 1. **Background Relay -> P2P Promotion**: probes direct P2P candidates on an exponential
//!    `10s -> 30s -> 60s` schedule using authenticated `0x02` HMAC probes. After **3 consecutive
//!    winning probe replies**, promotes the live QUIC connection to Direct P2P with a `200ms`
//!    dual-send overlap window (interruption `< 150ms`, zero QUIC reconnect).
//! 2. **Unilateral `< 600ms` Blackhole Self-Rescue**: if an active Direct P2P path goes silent
//!    for `> 400ms` while an armed UDP Relay route exists, immediately flips outbound traffic back
//!    to UDP Relay with `[0x03 | token]`. The peer's `MuxUdpSocket` automatically detects the
//!    authenticated Relay envelope and flips its own alias back — zero signaling needed!
//! 3. **Extreme `> 3s` Make-Before-Break Hot Takeover**: if sustained silence persists past `3s`
//!    (e.g. dual-network teardown or dead relay), signals the session to dial a fresh replacement
//!    QUIC connection BEFORE closing the stalled one.

use crate::congestion_cc::MediaCcBridge;
use crate::connector::{
    build_probe, build_symmetric_prediction_ports, is_sane_probe_target, verify_probe,
};
use crate::mux::{DemuxPacket, MuxHandle, PhysicalTarget, RelayRoute};
use rand::RngCore;
use std::collections::{HashMap, VecDeque};
use std::net::SocketAddr;
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};
use tokio::sync::mpsc;

pub const PROBE_KIND_PING: u8 = 0x01;
pub const PROBE_KIND_PONG: u8 = 0x02;

#[derive(Clone, Debug)]
pub struct PathMigrationConfig {
    /// Exponential background probe cadence while running on Relay (`10s -> 30s -> 60s`).
    pub probe_schedule: [Duration; 3],
    /// Consecutive verified PONG replies required before promoting Relay -> P2P (default 3).
    pub required_consecutive_wins: u32,
    /// Dual-send overlap window during Relay -> P2P promotion (default 200ms).
    pub dual_send_overlap: Duration,
    /// Silent duration on Direct P2P before triggering unilateral Token Relay rescue (default 400ms).
    pub blackhole_rescue_after: Duration,
    /// Sustained no-progress silence before escalating to Make-Before-Break dual-QUIC takeover (default 3000ms).
    pub make_before_break_after: Duration,
}

impl Default for PathMigrationConfig {
    fn default() -> Self {
        Self {
            probe_schedule: [
                Duration::from_secs(10),
                Duration::from_secs(30),
                Duration::from_secs(60),
            ],
            required_consecutive_wins: 3,
            dual_send_overlap: Duration::from_millis(200),
            blackhole_rescue_after: Duration::from_millis(400),
            make_before_break_after: Duration::from_millis(3000),
        }
    }
}

impl PathMigrationConfig {
    /// LAN-specific profile: a Wi-Fi channel scan, DFS radar check, UAC desktop switch, or
    /// high-res encoder rebuild can silence a healthy PC-to-PC link for 400-1000 ms.
    pub fn lan() -> Self {
        Self {
            probe_schedule: [
                Duration::from_secs(3),
                Duration::from_secs(10),
                Duration::from_secs(30),
            ],
            required_consecutive_wins: 3,
            dual_send_overlap: Duration::from_millis(200),
            blackhole_rescue_after: Duration::from_millis(1_200),
            make_before_break_after: Duration::from_millis(6_000),
        }
    }
    /// Desktop PC-to-PC Direct P2P profile: avoids 400ms false Relay demotions and 3s QUIC kills
    /// during 4K/2K encoder reconfiguration, DXGI ACCESS_LOST, or UAC switches.
    pub fn desktop_p2p() -> Self {
        Self {
            probe_schedule: [
                Duration::from_secs(5),
                Duration::from_secs(15),
                Duration::from_secs(30),
            ],
            required_consecutive_wins: 3,
            dual_send_overlap: Duration::from_millis(200),
            blackhole_rescue_after: Duration::from_millis(1_200),
            make_before_break_after: Duration::from_millis(6_000),
        }
    }
    /// Conservative Plan-1 safeguard profile activated by `StabilityGuard` after oscillation or
    /// repeated blackholes: higher promotion hysteresis (5 wins) and wider rescue window to stop flapping.
    pub fn safe_plan1() -> Self {
        Self {
            probe_schedule: [
                Duration::from_secs(15),
                Duration::from_secs(30),
                Duration::from_secs(60),
            ],
            required_consecutive_wins: 5,
            dual_send_overlap: Duration::from_millis(250),
            blackhole_rescue_after: Duration::from_millis(1_800),
            make_before_break_after: Duration::from_millis(6_000),
        }
    }
}

/// Process-wide per-peer stability guard that automatically downgrades flapping/high-jitter peers
/// from aggressive FastMode (Plan 2) to conservative SafeMode (Plan 1) for 10 minutes.
#[derive(Default)]
pub struct StabilityGuard {
    inner: Mutex<HashMap<String, PeerStabilityEntry>>,
}

#[derive(Default)]
struct PeerStabilityEntry {
    events: VecDeque<Instant>,
    safe_until: Option<Instant>,
}

const STABILITY_WINDOW: Duration = Duration::from_secs(60);
const STABILITY_SAFE_TTL: Duration = Duration::from_secs(600);
const STABILITY_TRIGGER_COUNT: usize = 2;

impl StabilityGuard {
    pub fn record_instability(&self, peer_key: &str) -> bool {
        self.record_instability_at(peer_key, Instant::now())
    }

    pub fn record_instability_at(&self, peer_key: &str, now: Instant) -> bool {
        let mut guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        if guard.len() > 256 && !guard.contains_key(peer_key) {
            guard.retain(|_, e| e.safe_until.is_some_and(|u| u > now));
        }
        let entry = guard.entry(peer_key.to_string()).or_default();
        while entry
            .events
            .front()
            .is_some_and(|t| now.saturating_duration_since(*t) > STABILITY_WINDOW)
        {
            entry.events.pop_front();
        }
        entry.events.push_back(now);
        if entry.events.len() >= STABILITY_TRIGGER_COUNT {
            entry.safe_until = Some(now + STABILITY_SAFE_TTL);
            return true;
        }
        entry.safe_until.is_some_and(|u| u > now)
    }

    pub fn is_safe_mode(&self, peer_key: &str) -> bool {
        self.is_safe_mode_at(peer_key, Instant::now())
    }

    pub fn is_safe_mode_at(&self, peer_key: &str, now: Instant) -> bool {
        let guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        guard
            .get(peer_key)
            .and_then(|e| e.safe_until)
            .is_some_and(|u| u > now)
    }
}

static GLOBAL_STABILITY_GUARD: OnceLock<StabilityGuard> = OnceLock::new();

pub fn stability_guard() -> &'static StabilityGuard {
    GLOBAL_STABILITY_GUARD.get_or_init(StabilityGuard::default)
}
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum MigrationAction {
    None,
    /// Promote Relay -> Direct P2P with `200ms` dual-send overlap.
    PromoteToDirect {
        peer_addr: SocketAddr,
        epoch: u64,
        overlap: Duration,
    },
    /// Unilateral `< 600ms` blackhole self-rescue back onto armed UDP Relay (zero signaling).
    UnilateralRelayRescue {
        relay: RelayRoute,
        epoch: u64,
    },
    /// Sustained `> 3s` silence -> initiate Make-Before-Break dual-QUIC replacement connection.
    TriggerMakeBeforeBreakReconnect {
        silent_ms: u64,
    },
}

/// Stateful controller governing Relay -> P2P promotion cadence, 3-win hysteresis,
/// `> 400ms` blackhole self-rescue, and `> 3s` Make-Before-Break escalation.
pub struct PathMigrationController {
    cfg: PathMigrationConfig,
    probe_attempt: usize,
    consecutive_wins: u32,
    winning_candidate: Option<SocketAddr>,
    mbb_triggered: bool,
}

impl PathMigrationController {
    pub fn new(cfg: PathMigrationConfig) -> Self {
        Self {
            cfg,
            probe_attempt: 0,
            consecutive_wins: 0,
            winning_candidate: None,
            mbb_triggered: false,
        }
    }

    pub fn config(&self) -> &PathMigrationConfig {
        &self.cfg
    }

    /// Swaps the timing profile in place, e.g. once the route is known to be `LanDirect`.
    /// Resets the probe cadence so the new schedule applies from the start.
    pub fn set_config(&mut self, cfg: PathMigrationConfig) {
        self.cfg = cfg;
        self.probe_attempt = 0;
    }

    /// Returns the next background Relay -> P2P probe interval (`10s -> 30s -> 60s`) and advances schedule.
    pub fn next_probe_interval(&mut self) -> Duration {
        let idx = self.probe_attempt.min(self.cfg.probe_schedule.len() - 1);
        self.probe_attempt = self.probe_attempt.saturating_add(1);
        self.cfg.probe_schedule[idx]
    }

    /// Records a missed probe round, resetting the 3-consecutive-win hysteresis streak.
    pub fn record_probe_miss(&mut self) {
        self.consecutive_wins = 0;
        self.winning_candidate = None;
    }

    /// Records one verified HMAC PONG reply from `from`.
    /// Returns `Some(peer_addr)` ONLY after `required_consecutive_wins` (3) consecutive replies!
    pub fn record_probe_win(&mut self, from: SocketAddr) -> Option<SocketAddr> {
        if self.winning_candidate == Some(from) {
            self.consecutive_wins = self.consecutive_wins.saturating_add(1);
        } else {
            self.winning_candidate = Some(from);
            self.consecutive_wins = 1;
        }
        if self.consecutive_wins >= self.cfg.required_consecutive_wins {
            self.consecutive_wins = 0;
            self.probe_attempt = 0;
            Some(from)
        } else {
            None
        }
    }

    /// Evaluates live `MuxHandle` health for P2P blackhole self-rescue and `> 3s` Make-Before-Break.
    /// Uses `unanswered_tx_ms` (continuous outbound QUIC traffic with zero inbound response) so idle static
    /// desktops NEVER falsely trigger blackhole failover onto Relay!
    pub fn evaluate_health(&mut self, mux: &MuxHandle) -> MigrationAction {
        self.evaluate_health_with_rtt_and_bridge(mux, 0.0, None)
    }

    /// RTT-aware health evaluation: keeps `cfg.blackhole_rescue_after` (400ms) on low-RTT LAN links,
    /// while extending the rescue threshold to `max(cfg, 1400ms)` on WAN/IPv6/5G links (`rtt_ms >= 25ms`)
    /// so normal cellular/wireless jitter spikes never falsely trip unilateral Relay failover.
    pub fn evaluate_health_with_rtt(&mut self, mux: &MuxHandle, rtt_ms: f64) -> MigrationAction {
        self.evaluate_health_with_rtt_and_bridge(mux, rtt_ms, None)
    }

    /// C1: Explicit path-transition reset hook invoked on `Relay <-> Direct` switches.
    /// Bumps `MediaCcBridge::epoch` (flushing stale RTT / LEDBAT `base_delay`), refreshes GSO
    /// `max_transmit_segments` on `MuxHandle`, and returns the updated path epoch.
    pub fn on_path_transition_reset(
        &self,
        mux: &MuxHandle,
        cc_bridge: Option<&MediaCcBridge>,
    ) -> u64 {
        if let Some(bridge) = cc_bridge {
            bridge.bump_epoch();
        }
        let _ = mux.refresh_transmit_segments();
        mux.bump_path_epoch()
    }

    /// RTT-aware health evaluation with optional `MediaCcBridge` reset on unilateral failover.
    pub fn evaluate_health_with_rtt_and_bridge(
        &mut self,
        mux: &MuxHandle,
        rtt_ms: f64,
        cc_bridge: Option<&MediaCcBridge>,
    ) -> MigrationAction {
        let Some(alias) = mux.alias_snapshot() else {
            return MigrationAction::None;
        };
        let silent_ms = alias.unanswered_tx_ms;
        let base_rescue_ms = self.cfg.blackhole_rescue_after.as_millis() as u64;
        let wan_extended = rtt_ms.is_finite() && rtt_ms >= 25.0;
        let rescue_after_ms = if wan_extended {
            base_rescue_ms.max(1400)
        } else {
            base_rescue_ms
        };
        let cfg_mbb_ms = self.cfg.make_before_break_after.as_millis() as u64;
        // When pure relay is OFF (no armed relay bridge), give 5G cell handovers & brief tunnel fades
        // 5.5s of patience instead of tearing down QUIC at 3.0s.
        let mbb_after_ms = if wan_extended && alias.armed_relay.is_none() {
            cfg_mbb_ms.max(5_500)
        } else if wan_extended {
            cfg_mbb_ms.max(rescue_after_ms.saturating_add(1600))
        } else {
            cfg_mbb_ms
        };

        // Reset MBB flag whenever fresh QUIC traffic arrives or link is idle.
        if silent_ms < rescue_after_ms {
            self.mbb_triggered = false;
            return MigrationAction::None;
        }

        // Tier 1 Rescue: Active Direct P2P silent >= rescue_after_ms with armed Relay -> unilateral Token flip!
        if matches!(alias.active, PhysicalTarget::Direct(_)) && silent_ms >= rescue_after_ms {
            if let Some(relay) = mux.trigger_unilateral_relay_rescue() {
                let _ = self.on_path_transition_reset(mux, cc_bridge);
                let epoch = mux.alias_snapshot().map(|a| a.switch_count).unwrap_or(1);
                return MigrationAction::UnilateralRelayRescue { relay, epoch };
            }
        }

        // Tier 2 Extreme Fallback: Sustained silence -> Make-Before-Break reconnect!
        if !self.mbb_triggered && silent_ms >= mbb_after_ms {
            self.mbb_triggered = true;
            return MigrationAction::TriggerMakeBeforeBreakReconnect { silent_ms };
        }

        MigrationAction::None
    }
}

/// Runs a single fast 3-round authenticated HMAC probe burst against `candidates` (plus bounded
/// symmetric stride predictions when `include_predictions` is true) over `mux`.
/// shortcut: live-session PunchSync probes via main mux + stride window without swapping the live
/// QUIC socket; upgrade to secondary-path QUIC migration if random-sym-to-random-sym live promotion is needed.
pub async fn run_p2p_promotion_probe_burst(
    mux: &MuxHandle,
    probe_rx: &mut mpsc::Receiver<DemuxPacket>,
    probe_key: &[u8; 32],
    candidates: &[SocketAddr],
    ctrl: &mut PathMigrationController,
    per_round_timeout: Duration,
) -> Option<(SocketAddr, u64)> {
    run_p2p_promotion_probe_burst_ex(mux, probe_rx, probe_key, candidates, ctrl, per_round_timeout, false).await
}

pub async fn run_p2p_promotion_probe_burst_ex(
    mux: &MuxHandle,
    probe_rx: &mut mpsc::Receiver<DemuxPacket>,
    probe_key: &[u8; 32],
    candidates: &[SocketAddr],
    ctrl: &mut PathMigrationController,
    per_round_timeout: Duration,
    include_predictions: bool,
) -> Option<(SocketAddr, u64)> {
    if candidates.is_empty() {
        return None;
    }
    let mut probe_targets: Vec<SocketAddr> = candidates.to_vec();
    if include_predictions {
        let v4_cands: Vec<SocketAddr> = candidates.iter().copied().filter(|a| a.is_ipv4()).collect();
        for pred in build_symmetric_prediction_ports(&v4_cands, None).into_iter().take(24) {
            if !probe_targets.contains(&pred) {
                probe_targets.push(pred);
            }
        }
    }
    let rounds = ctrl.config().required_consecutive_wins;
    for _ in 0..rounds {
        let mut nonce = [0u8; 8];
        rand::thread_rng().fill_bytes(&mut nonce);
        let ping = build_probe(PROBE_KIND_PING, nonce, probe_key);
        for &cand in &probe_targets {
            let _ = mux.send_raw(&ping, cand).await;
        }

        let deadline = tokio::time::Instant::now() + per_round_timeout;
        let mut round_winner: Option<SocketAddr> = None;
        while tokio::time::Instant::now() < deadline {
            let rem = deadline.saturating_duration_since(tokio::time::Instant::now());
            match tokio::time::timeout(rem, probe_rx.recv()).await {
                Ok(Some(pkt)) => {
                    let Some((kind, rx_nonce)) = verify_probe(&pkt.data, probe_key) else {
                        continue;
                    };
                    if kind == PROBE_KIND_PING {
                        // Answer peer's concurrent probe so NAT pinholes open symmetrically!
                        let pong = build_probe(PROBE_KIND_PONG, rx_nonce, probe_key);
                        let _ = mux.send_raw(&pong, pkt.from).await;
                    } else if kind == PROBE_KIND_PONG && rx_nonce == nonce {
                        round_winner = Some(pkt.from);
                        break;
                    }
                }
                Ok(None) => return None,
                Err(_) => break,
            }
        }

        if let Some(winner) = round_winner {
            mux.register_known_direct(winner);
            if let Some(promoted_addr) = ctrl.record_probe_win(winner) {
                let overlap = ctrl.config().dual_send_overlap;
                let epoch =
                    mux.switch_alias_with_dual_send(PhysicalTarget::Direct(promoted_addr), overlap);
                let _ = ctrl.on_path_transition_reset(mux, None);
                return Some((promoted_addr, epoch));
            }
        } else {
            ctrl.record_probe_miss();
            return None;
        }
    }
    None
}

/// Host-side coordinated background punch burst triggered by Viewer's `PunchSync` over QUIC.
/// Opens outbound NAT pinholes on Host's live mux socket in lockstep with Viewer's promotion probe.
pub async fn run_host_punch_sync_burst(
    mux: MuxHandle,
    probe_key: [u8; 32],
    raw_addrs: Vec<String>,
    include_predictions: bool,
) {
    let mut targets: Vec<SocketAddr> = raw_addrs
        .into_iter()
        .filter_map(|s| s.parse::<SocketAddr>().ok())
        .filter(is_sane_probe_target)
        .take(16)
        .collect();
    if targets.is_empty() {
        return;
    }
    if include_predictions {
        let v4_cands: Vec<SocketAddr> = targets.iter().copied().filter(|a| a.is_ipv4()).collect();
        for pred in build_symmetric_prediction_ports(&v4_cands, None).into_iter().take(24) {
            if !targets.contains(&pred) {
                targets.push(pred);
            }
        }
    }
    for _ in 0..4 {
        let mut nonce = [0u8; 8];
        rand::thread_rng().fill_bytes(&mut nonce);
        let ping = build_probe(PROBE_KIND_PING, nonce, &probe_key);
        for &cand in &targets {
            let _ = mux.send_raw(&ping, cand).await;
        }
        tokio::time::sleep(Duration::from_millis(80)).await;
    }
}

/// Passive responder task for Host/peer side: answers incoming HMAC-authenticated `PROBE_KIND_PING`
/// with `PROBE_KIND_PONG` and pre-registers `known_direct` so inbound Direct QUIC packets seamlessly
/// rewrite to `logical_peer` the instant Viewer promotes!
pub fn spawn_probe_responder(
    mux: MuxHandle,
    mut probe_rx: mpsc::Receiver<DemuxPacket>,
    probe_key: [u8; 32],
) -> tokio::task::JoinHandle<()> {
    tokio::spawn(async move {
        while let Some(pkt) = probe_rx.recv().await {
            let Some((kind, nonce)) = verify_probe(&pkt.data, &probe_key) else {
                continue;
            };
            if kind == PROBE_KIND_PING {
                mux.register_known_direct(pkt.from);
                let pong = build_probe(PROBE_KIND_PONG, nonce, &probe_key);
                let _ = mux.send_raw(&pong, pkt.from).await;
            }
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::mux::{bind_mux_socket, RELAY_VIRTUAL_PEER_V4};
    use std::net::{IpAddr, Ipv4Addr};

    #[test]
    fn migration_controller_enforces_exponential_schedule_and_3_consecutive_wins() {
        let mut ctrl = PathMigrationController::new(PathMigrationConfig::default());
        assert_eq!(ctrl.next_probe_interval(), Duration::from_secs(10));
        assert_eq!(ctrl.next_probe_interval(), Duration::from_secs(30));
        assert_eq!(ctrl.next_probe_interval(), Duration::from_secs(60));
        assert_eq!(ctrl.next_probe_interval(), Duration::from_secs(60));

        let peer: SocketAddr = "198.51.100.10:50000".parse().unwrap();
        assert_eq!(ctrl.record_probe_win(peer), None);
        assert_eq!(ctrl.record_probe_win(peer), None);
        // Miss resets streak!
        ctrl.record_probe_miss();
        assert_eq!(ctrl.record_probe_win(peer), None);
        assert_eq!(ctrl.record_probe_win(peer), None);
        // 3rd consecutive win triggers promotion!
        assert_eq!(ctrl.record_probe_win(peer), Some(peer));
    }

    #[tokio::test]
    async fn migration_controller_triggers_unilateral_rescue_and_mbb_escalation() {
        let (_mux_sock, mux, _ch) = bind_mux_socket(0).unwrap();
        let relay = RelayRoute {
            server_addr: SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 44399),
            session_token: [0xAB; 16],
            virtual_peer: RELAY_VIRTUAL_PEER_V4,
        };
        let p2p_addr: SocketAddr = "127.0.0.1:44401".parse().unwrap();
        mux.set_logical_peer_alias(
            RELAY_VIRTUAL_PEER_V4,
            PhysicalTarget::Direct(p2p_addr),
            Some(relay.clone()),
        );

        let mut ctrl = PathMigrationController::new(PathMigrationConfig {
            blackhole_rescue_after: Duration::from_millis(40),
            make_before_break_after: Duration::from_millis(120),
            ..Default::default()
        });
        assert_eq!(ctrl.evaluate_health(&mux), MigrationAction::None);

        // Idle link (zero outbound TX) MUST NOT falsely trigger blackhole rescue even after 60ms!
        tokio::time::sleep(Duration::from_millis(60)).await;
        assert_eq!(
            ctrl.evaluate_health(&mux),
            MigrationAction::None,
            "idle static desktop must NEVER falsely trigger P2P blackhole Relay rescue"
        );

        // Now outbound QUIC traffic starts (`mark_outbound_tx`) with zero inbound replies -> blackhole!
        mux.mark_outbound_tx();
        tokio::time::sleep(Duration::from_millis(55)).await;
        match ctrl.evaluate_health(&mux) {
            MigrationAction::UnilateralRelayRescue { relay: r, epoch } => {
                assert_eq!(r, relay);
                assert_eq!(epoch, 1);
            }
            other => panic!("expected UnilateralRelayRescue, got {other:?}"),
        }
        assert!(matches!(
            mux.alias_snapshot().unwrap().active,
            PhysicalTarget::UdpRelay(_)
        ));

        // If silence continues past make_before_break_after -> escalates to Make-Before-Break!
        tokio::time::sleep(Duration::from_millis(80)).await;
        assert!(matches!(
            ctrl.evaluate_health(&mux),
            MigrationAction::TriggerMakeBeforeBreakReconnect { .. }
        ));
    }

    #[test]
    fn lan_profile_waits_longer_before_flipping_to_relay() {
        let lan = PathMigrationConfig::lan();
        assert_eq!(lan.blackhole_rescue_after, Duration::from_millis(1_200));
        assert_eq!(
            PathMigrationConfig::default().blackhole_rescue_after,
            Duration::from_millis(400)
        );
        assert_eq!(lan.probe_schedule[0], Duration::from_secs(3));
    }

    #[test]
    fn lan_profile_reprobes_the_direct_path_sooner() {
        let mut ctrl = PathMigrationController::new(PathMigrationConfig::lan());
        assert_eq!(ctrl.next_probe_interval(), Duration::from_secs(3));
        assert_eq!(ctrl.next_probe_interval(), Duration::from_secs(10));
        assert_eq!(ctrl.next_probe_interval(), Duration::from_secs(30));
        // Saturated at the last entry; must never panic.
        assert_eq!(ctrl.next_probe_interval(), Duration::from_secs(30));

        let mut wan = PathMigrationController::new(PathMigrationConfig::default());
        assert_eq!(wan.next_probe_interval(), Duration::from_secs(10));
    }

    #[test]
    fn switching_to_the_lan_profile_takes_effect_immediately() {
        let mut ctrl = PathMigrationController::new(PathMigrationConfig::default());
        assert_eq!(ctrl.config().blackhole_rescue_after, Duration::from_millis(400));
        ctrl.set_config(PathMigrationConfig::lan());
        assert_eq!(ctrl.config().blackhole_rescue_after, Duration::from_millis(1_200));
        // The new cadence restarts from the first entry.
        assert_eq!(ctrl.next_probe_interval(), Duration::from_secs(3));
    }

    #[test]
    fn stability_guard_downgrades_to_plan1_after_two_instabilities_and_expires() {
        let g = StabilityGuard::default();
        let t0 = Instant::now();
        assert!(!g.is_safe_mode_at("QL-PEER-1", t0));
        assert!(!g.record_instability_at("QL-PEER-1", t0));
        assert!(g.record_instability_at("QL-PEER-1", t0 + Duration::from_secs(10)));
        assert!(g.is_safe_mode_at("QL-PEER-1", t0 + Duration::from_secs(11)));
        assert!(!g.is_safe_mode_at("QL-PEER-1", t0 + Duration::from_secs(620)));
    }

    #[tokio::test]
    async fn path_transition_reset_bumps_cc_bridge_and_refreshes_gso_segments() {
        let (_mux_sock, mux, _ch) = bind_mux_socket(0).unwrap();
        let bridge = MediaCcBridge::new();
        let relay = RelayRoute {
            server_addr: SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 44399),
            session_token: [0xCD; 16],
            virtual_peer: RELAY_VIRTUAL_PEER_V4,
        };
        let p2p_addr: SocketAddr = "127.0.0.1:44402".parse().unwrap();
        mux.set_logical_peer_alias(
            RELAY_VIRTUAL_PEER_V4,
            PhysicalTarget::UdpRelay(relay.clone()),
            Some(relay),
        );

        let ctrl = PathMigrationController::new(PathMigrationConfig::default());
        assert_eq!(bridge.epoch(), 0);
        let ep1 = ctrl.on_path_transition_reset(&mux, Some(&bridge));
        assert_eq!(bridge.epoch(), 1);
        assert!(ep1 >= 1);
        assert_eq!(mux.cached_transmit_segments(), 1, "Relay path must force GSO=1");

        // Promote to Direct (zero dual-send overlap -> GSO refreshed immediately)
        mux.switch_alias_with_dual_send(PhysicalTarget::Direct(p2p_addr), Duration::ZERO);
        let ep2 = ctrl.on_path_transition_reset(&mux, Some(&bridge));
        assert_eq!(bridge.epoch(), 2);
        assert!(ep2 > ep1);
        assert!(mux.cached_transmit_segments() >= 1);
    }
}
