//! 4-Tier Free-First Connectivity Engine (with NAT Classification, UPnP IGD,
//! Adaptive Symmetric NAT Port Prediction, and Birthday-Attack Multi-Socket Punching):
//!   Tier 0: LAN Direct IPv4 / IPv6 & Phone Hotspot Gateway (< 1 ms, free)
//!   Tier 1: Public IPv6 Direct (10-35 ms, free — penetrates IPv4 CGNAT/5G!)
//!   Tier 2: UPnP IGD + Multi-STUN Simultaneous UDP Hole-Punching + Symmetric NAT Birthday Attack (free)
//!   Tier 2.5 (opt-in): Overlay/Mesh NIC fallback via `QLINK_ALLOW_OVERLAY_NICS` (e.g. EasyTier)
//!   Tier 3: Backup Relay (qlink-hub UDP Relay -> Cloudflare Hub WS Relay, ONLY if Tier 0..2 fail)

use crate::cf_relay::{connect_cf_ws_relay, CfRelayHandle};
use crate::masque_relay::{relay_mode_from_env, validate_masque_grant_expiry, MasqueRelayHandle, MasqueRelayPin, RelayMode};
use crate::mux::{
    bind_aux_udp_socket_on, normalize_target, unwrap_v4_mapped, DemuxPacket, MasqueRelayRoute,
    MuxHandle, RelayRoute, WsRelayRoute, MAGIC_PROBE, RELAY_VIRTUAL_PEER_V4,
};
use crate::{nic, portmap, stun, upnp};
use anyhow::{anyhow, Result};
use qlink_proto::signaling::{Candidate, CandidateKind, RelayGrant};
use rand::{Rng, RngCore};
use std::collections::{HashMap, HashSet, VecDeque};
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tokio::net::UdpSocket;
use tokio::sync::mpsc;

const PROBE_PING: u8 = 0x01;
const PROBE_PONG: u8 = 0x02;
/// `[0x02 | kind(1) | nonce(8) | mac(16)]` = 26 bytes
const PROBE_LEN: usize = 26;
/// RFC 9000 minimum QUIC Initial datagram size (1200 bytes) for MTU-safe probe validation.
pub const PROBE_MTU_LEN: usize = 1200;
/// Bounded legacy-peer fallback window when a candidate only echoes 26B probes (older v2.2 peers).
const MTU_LEGACY_FALLBACK_SETTLE: Duration = Duration::from_millis(180);

/// Two-Round × 5-Attempt (10 total) Direct + Aliyun Dual-Stack Hole-Punch budget constants.
pub const ROUND1_ATTEMPTS: u8 = 5;
pub const ROUND2_ATTEMPTS: u8 = 5;
pub const TWO_ROUND_TOTAL_ATTEMPTS: u8 = ROUND1_ATTEMPTS + ROUND2_ATTEMPTS;
pub const ROUND1_DEFAULT_BUDGET: Duration = Duration::from_millis(1200);
pub const ROUND2_DEFAULT_BUDGET: Duration = Duration::from_millis(1800);
pub const TWO_ROUND_DEFAULT_BUDGET: Duration = Duration::from_millis(3000);

/// Max auxiliary UDP sockets opened progressively during Round 2 Birthday-Attack punching (`64 -> 128 -> 256`).
const MAX_BIRTHDAY_AUX_SOCKETS: usize = 256;
/// Max predicted ports sent per tick (65ms) to stay polite on carrier/home routers.
const PRED_BATCH_SIZE: usize = 20;
/// Max random ephemeral ports sprayed per tick (65ms) toward a Symmetric NAT peer.
const RANDOM_BATCH_SIZE: usize = 24;
/// Upper cap on total random ports sprayed per connection attempt.
const MAX_RANDOM_SPRAY_PORTS: usize = 1200;
/// Max remote candidates honored per session (anti-reflection hardening for untrusted ConnectRequests).
const MAX_REMOTE_CANDIDATES: usize = 16;
/// Process-wide cap on concurrent Birthday-Attack/random-spray punches (anti-DoS / anti-reflection).
const MAX_CONCURRENT_BIRTHDAY: usize = 2;

static BIRTHDAY_SLOTS: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

/// Resolves all usable IPv4 + IPv6 endpoints for a `RelayGrant.relay_udp_addr` specification
/// (IPv4 first, followed by at most one global IPv6 address for dual-stack QAD pinhole opening).
pub async fn resolve_relay_addrs(spec: &str) -> Vec<SocketAddr> {
    let trimmed = spec.trim();
    if trimmed.is_empty() {
        return Vec::new();
    }
    let is_usable = |sa: &SocketAddr| {
        sa.port() != 0
            && !sa.ip().is_unspecified()
            && !sa.ip().is_multicast()
            && !is_vpn_fake_ip(sa)
    };
    if let Ok(sa) = trimmed.parse::<SocketAddr>() {
        return if is_usable(&sa) { vec![sa] } else { Vec::new() };
    }
    let Some((host, port_str)) = trimmed.rsplit_once(':') else {
        return Vec::new();
    };
    let host_clean = host.trim().trim_matches(|c| c == '[' || c == ']');
    let Ok(port) = port_str.trim().parse::<u16>() else {
        return Vec::new();
    };
    if host_clean.is_empty() || port == 0 {
        return Vec::new();
    }
    let Ok(Ok(resolved)) = tokio::time::timeout(
        Duration::from_millis(2500),
        tokio::net::lookup_host((host_clean, port)),
    )
    .await
    else {
        return Vec::new();
    };
    let mut v4_first = None;
    let mut v6_first = None;
    for sa in resolved {
        if !is_usable(&sa) {
            continue;
        }
        if sa.is_ipv4() && v4_first.is_none() {
            v4_first = Some(sa);
        } else if sa.is_ipv6() && v6_first.is_none() {
            v6_first = Some(sa);
        }
    }
    let mut out = Vec::with_capacity(2);
    if let Some(a) = v4_first {
        out.push(a);
    }
    if let Some(a) = v6_first {
        out.push(a);
    }
    out
}

/// Selects a single relay UDP endpoint from `addrs` so a client never registers both IPv4 and
/// IPv6 with the same `session_token` (which would occupy both slots of Hub's `AtomicPeerPair`).
/// Prefers IPv6 only on IPv6-only hosts (no non-loopback IPv4 route, global IPv6 present);
/// otherwise prefers IPv4 and falls back to `addrs.first().copied()`.
pub fn select_best_relay_addr(addrs: &[SocketAddr]) -> Option<SocketAddr> {
    if addrs.len() <= 1 {
        return addrs.first().copied();
    }
    let local_ips = nic::probe_route_local_ips();
    let has_v4 = local_ips
        .iter()
        .any(|ip| matches!(ip, IpAddr::V4(v4) if !v4.is_loopback()));
    let has_v6 = local_ips.iter().any(IpAddr::is_ipv6);
    if !has_v4 && has_v6 {
        addrs
            .iter()
            .copied()
            .find(SocketAddr::is_ipv6)
            .or_else(|| addrs.first().copied())
    } else {
        addrs
            .iter()
            .copied()
            .find(SocketAddr::is_ipv4)
            .or_else(|| addrs.first().copied())
    }
}

/// Resolves a `RelayGrant.relay_udp_addr` specification (`ip:port`, `[ipv6]:port`, or `host:port`)
/// into a single routable `SocketAddr` via [`select_best_relay_addr`], rejecting port-0 /
/// unspecified / multicast addresses. Returns `None` if empty or unresolvable so callers can
/// cleanly fall back to Tier 3B WebSocket E2EE Relay.
pub async fn resolve_relay_addr(spec: &str) -> Option<SocketAddr> {
    let addrs = resolve_relay_addrs(spec).await;
    select_best_relay_addr(&addrs)
}

/// RAII permit for one concurrent Birthday-Attack punch slot.
struct BirthdayPermit;

impl BirthdayPermit {
    fn try_acquire() -> Option<Self> {
        use std::sync::atomic::Ordering;
        let mut cur = BIRTHDAY_SLOTS.load(Ordering::Relaxed);
        loop {
            if cur >= MAX_CONCURRENT_BIRTHDAY {
                return None;
            }
            match BIRTHDAY_SLOTS.compare_exchange_weak(
                cur,
                cur + 1,
                Ordering::AcqRel,
                Ordering::Relaxed,
            ) {
                Ok(_) => return Some(Self),
                Err(actual) => cur = actual,
            }
        }
    }
}

impl Drop for BirthdayPermit {
    fn drop(&mut self) {
        BIRTHDAY_SLOTS.fetch_sub(1, std::sync::atomic::Ordering::AcqRel);
    }
}

/// Rejects obviously invalid / abusive probe targets supplied by an untrusted remote peer,
/// including link-local IPv6 `fe80::/10` unless explicitly scoped (`scope_id != 0`).
pub fn is_sane_probe_target(a: &SocketAddr) -> bool {
    if a.port() == 0 {
        return false;
    }
    match a {
        SocketAddr::V4(v4) => {
            let ip = v4.ip();
            !(ip.is_unspecified() || ip.is_multicast() || ip.is_broadcast())
        }
        SocketAddr::V6(v6) => {
            let ip = v6.ip();
            if ip.is_unspecified() || ip.is_multicast() {
                return false;
            }
            !(nic::is_link_local_v6(*ip) && v6.scope_id() == 0)
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RouteKind {
    LanDirect,
    Ipv6Direct,
    Ipv4P2p,
    RelayBackup,
}

impl RouteKind {
    pub fn label(self) -> &'static str {
        match self {
            Self::LanDirect => "局域网直连",
            Self::Ipv6Direct => "IPv6 直连",
            Self::Ipv4P2p => "P2P 直连",
            Self::RelayBackup => "中转通道",
        }
    }

    pub fn is_lan(self) -> bool {
        self == Self::LanDirect
    }

    pub fn is_relay(self) -> bool {
        self == Self::RelayBackup
    }
}

/// Detected IPv4 NAT behavior from concurrent multi-STUN discovery.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum NatType {
    /// Host holds the public IPv4 directly (no IPv4 NAT).
    OpenInternet,
    /// Endpoint-Independent Mapping (Full/Restricted/Port-Restricted Cone NAT): P2P-friendly.
    Cone,
    /// Endpoint-Dependent Mapping (Symmetric NAT): port changes per destination.
    /// `stride` is `Some(d)` if consecutive STUN ports exhibit a predictable step `1..=64`.
    Symmetric { stride: Option<i32> },
    /// No STUN server responded over UDP (strict firewall or offline).
    UdpBlocked,
    /// Only 1 STUN server responded or STUN skipped (e.g. loopback test).
    #[default]
    Unknown,
}

impl NatType {
    pub fn label(self) -> String {
        match self {
            Self::OpenInternet => "公网直连 (Open Internet)".into(),
            Self::Cone => "锥型 NAT (Cone / 易打洞)".into(),
            Self::Symmetric {
                stride: Some(stride),
            } => {
                format!("对称 NAT (顺序端口步长 +{stride} / 可预测打洞)")
            }
            Self::Symmetric { stride: None } => "对称 NAT (随机端口 / 生日攻击打洞)".into(),
            Self::UdpBlocked => "UDP 受阻 / STUN 无响应".into(),
            Self::Unknown => "未知 NAT".into(),
        }
    }

    pub fn is_symmetric(self) -> bool {
        matches!(self, Self::Symmetric { .. })
    }

    pub fn is_easy(self) -> bool {
        matches!(self, Self::OpenInternet | Self::Cone)
    }

    pub fn to_hint(self) -> u32 {
        match self {
            Self::Unknown => 0,
            Self::OpenInternet => 1,
            Self::Cone => 2,
            Self::Symmetric { stride: None } => 3,
            Self::Symmetric { stride: Some(d) } => {
                if (1..=64).contains(&d) {
                    (d + 3) as u32
                } else {
                    3
                }
            }
            Self::UdpBlocked => 255,
        }
    }

    pub fn from_hint(v: u32) -> Self {
        match v {
            1 => Self::OpenInternet,
            2 => Self::Cone,
            3 => Self::Symmetric { stride: None },
            4..=67 => Self::Symmetric {
                stride: Some((v - 3) as i32),
            },
            255 => Self::UdpBlocked,
            _ => Self::Unknown,
        }
    }
}

/// Incremental candidate/NAT update produced by `spawn_trickle_gatherer` or received over signaling.
#[derive(Clone, Debug, Default)]
pub struct TrickleUpdate {
    pub candidates: Vec<Candidate>,
    pub nat_hint: Option<NatType>,
    pub end_of_candidates: bool,
    /// Present when local gateway PCP / NAT-PMP / UPnP IGD mapping succeeded (for session lease renewal).
    pub port_mapping: Option<portmap::PortMapping>,
}

impl TrickleUpdate {
    pub fn from_proto(t: qlink_proto::signaling::CandidateTrickle) -> Self {
        let mut cands = t.candidates;
        if let Some(single) = t.candidate {
            cands.push(single);
        }
        let nat_hint = (t.nat_hint != 0).then(|| NatType::from_hint(t.nat_hint));
        Self {
            candidates: cands,
            nat_hint,
            end_of_candidates: t.end_of_candidates,
            port_mapping: None,
        }
    }

    pub fn into_proto(
        self,
        session_id: String,
        to_device_id: String,
    ) -> qlink_proto::signaling::CandidateTrickle {
        qlink_proto::signaling::CandidateTrickle {
            session_id,
            to_device_id,
            candidate: None,
            candidates: self.candidates,
            end_of_candidates: self.end_of_candidates,
            nat_hint: self.nat_hint.map_or(0, NatType::to_hint),
        }
    }
}

#[derive(Clone, Debug)]
pub struct StunObservation {
    pub server: SocketAddr,
    pub mapped: SocketAddr,
    pub rtt_ms: f64,
}

#[derive(Clone, Debug)]
pub struct StunReport {
    pub nat_type: NatType,
    pub mapped_addrs: Vec<SocketAddr>,
    pub observations: Vec<StunObservation>,
}

#[derive(Clone, Debug)]
pub struct CandidateReport {
    pub candidates: Vec<Candidate>,
    pub nat_type: NatType,
    pub upnp_mapped: Option<SocketAddr>,
    pub stun_observations: Vec<StunObservation>,
    pub overlay_candidates: usize,
}

#[derive(Clone, Debug)]
pub struct WonPath {
    pub route: RouteKind,
    pub peer_addr: SocketAddr,
    pub rtt_ms: f64,
    /// `true` when either endpoint sits behind a phone hotspot / cellular uplink (bursty loss, jitter,
    /// small UDP buffers): senders then apply a FEC floor and gentler pacing.
    pub hotspot_link: bool,
}

/// Explicit Two-Round × 5-Attempt (10 Total) Direct + Aliyun Dual-Stack Hole-Punch phase.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PunchPhase {
    /// Round 1 (Attempts 1..=5, ~1.2s total): LAN IPv4/IPv6, Public IPv6, STUN/QAD + port prediction.
    Round1Direct { attempt: u8 },
    /// Round 2 (Attempts 6..=10, ~1.8s total): Progressive Birthday (64->128->256) + IPv6 pinhole + QAD assist.
    Round2Progressive { attempt: u8 },
    /// Both rounds (all 10 direct/assist attempts) exhausted.
    Exhausted,
}

/// Deterministic timing schedule for the Two-Round × 5-Attempt (10 total) hole-punch state machine.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct TwoRoundPunchSchedule {
    pub round1_budget: Duration,
    pub round2_budget: Duration,
    pub total_budget: Duration,
}

impl TwoRoundPunchSchedule {
    pub fn phase_at(&self, elapsed: Duration) -> PunchPhase {
        if self.total_budget.is_zero() || elapsed >= self.total_budget {
            return PunchPhase::Exhausted;
        }
        if elapsed < self.round1_budget {
            let r1_ms = self.round1_budget.as_millis().max(1);
            let idx = ((elapsed.as_millis() * u128::from(ROUND1_ATTEMPTS)) / r1_ms)
                .min(u128::from(ROUND1_ATTEMPTS - 1)) as u8;
            PunchPhase::Round1Direct { attempt: idx + 1 }
        } else {
            let r2_elapsed = elapsed.saturating_sub(self.round1_budget);
            let r2_ms = self.round2_budget.as_millis().max(1);
            let idx = ((r2_elapsed.as_millis() * u128::from(ROUND2_ATTEMPTS)) / r2_ms)
                .min(u128::from(ROUND2_ATTEMPTS - 1)) as u8;
            PunchPhase::Round2Progressive {
                attempt: ROUND1_ATTEMPTS + idx + 1,
            }
        }
    }
}

/// Computes the Two-Round × 5-Attempt schedule for a given `p2p_grace` budget:
/// - Standard production budget (`>= 2.5s`): Round 1 = `1.2s` (5 attempts), Round 2 = remaining (default `1.8s`, 5 attempts).
/// - Shorter test budgets (`< 2.5s`): 40% Round 1 / 60% Round 2.
pub fn compute_two_round_schedule(p2p_grace: Duration) -> TwoRoundPunchSchedule {
    if p2p_grace.is_zero() {
        return TwoRoundPunchSchedule {
            round1_budget: Duration::ZERO,
            round2_budget: Duration::ZERO,
            total_budget: Duration::ZERO,
        };
    }
    let round1_budget = if p2p_grace >= Duration::from_millis(2500) {
        ROUND1_DEFAULT_BUDGET
    } else {
        Duration::from_millis(((p2p_grace.as_millis() as u64) * 40 / 100).max(1))
    };
    let round2_budget = p2p_grace.saturating_sub(round1_budget);
    TwoRoundPunchSchedule {
        round1_budget,
        round2_budget,
        total_budget: p2p_grace,
    }
}

/// Progressive Round 2 (Attempts 6..=10) coordinated Birthday port wave target (`64 -> 128 -> 256`).
pub fn round2_target_ports(attempt: u8) -> usize {
    match attempt {
        6 => 64,
        7 => 128,
        8..=10 => 256,
        _ => 0,
    }
}

/// Computes the effective Round 2 start timestamp while guaranteeing Attempt 6 (64-port wave +
/// first QAD assist refresh) is NEVER skipped on short `p2p_grace` budgets under `trickle_settling`.
pub fn effective_round2_start(
    schedule: TwoRoundPunchSchedule,
    trickle_settling: bool,
) -> Duration {
    if !trickle_settling || schedule.round2_budget.is_zero() {
        return schedule.round1_budget;
    }
    let attempt6_len_ms = (schedule.round2_budget.as_millis() as u64) / u64::from(ROUND2_ATTEMPTS);
    let max_settle_ms = attempt6_len_ms / 2;
    let desired = schedule.round1_budget.max(Duration::from_millis(550));
    let ceiling = schedule.round1_budget + Duration::from_millis(max_settle_ms);
    desired.min(ceiling)
}

/// Escalation gate for Cloudflare Workers E2EE WebSocket edge relay (`cf_relay.rs`):
/// ONLY escalates when Hub granted `relay_tls_addr` (`has_edge_free_relay`) AND either BOTH
/// hole-punch rounds (all 10 direct/assist attempts) have failed or `force_relay` was requested.
pub fn should_escalate_to_cf_edge_relay(
    direct_rounds_exhausted: bool,
    has_edge_free_relay: bool,
    force_relay: bool,
) -> bool {
    has_edge_free_relay && (direct_rounds_exhausted || force_relay)
}

/// Builds an authenticated 26-byte P2P Probe packet (`PING` or `PONG`).
pub fn build_probe(kind: u8, nonce: [u8; 8], probe_key: &[u8; 32]) -> [u8; PROBE_LEN] {
    let mut pkt = [0u8; PROBE_LEN];
    pkt[0] = MAGIC_PROBE;
    pkt[1] = kind;
    pkt[2..10].copy_from_slice(&nonce);
    let mac = blake3::keyed_hash(probe_key, &pkt[0..10]);
    pkt[10..26].copy_from_slice(&mac.as_bytes()[..16]);
    pkt
}

/// Builds an authenticated 1200-byte RFC 9000 MTU-safe padded P2P Probe packet (`PING` or `PONG`).
/// Uses the exact same 26-byte authenticated header followed by zero padding to 1200 bytes so paths
/// that blackhole RFC 9000 QUIC Initial packets (e.g. broken virtual NICs / Mihomo TUN) cannot win.
pub fn build_padded_probe(kind: u8, nonce: [u8; 8], probe_key: &[u8; 32]) -> [u8; PROBE_MTU_LEN] {
    let mut pkt = [0u8; PROBE_MTU_LEN];
    let hdr = build_probe(kind, nonce, probe_key);
    pkt[..PROBE_LEN].copy_from_slice(&hdr);
    pkt
}

/// Returns `true` when `data` is a `>=1200`-byte RFC 9000 MTU-safe probe packet.
#[inline]
pub fn is_mtu_safe_probe(data: &[u8]) -> bool {
    data.len() >= PROBE_MTU_LEN
}

type ProbePending = HashMap<[u8; 8], (CandidateKind, SocketAddr, Instant)>;

fn take_mtu_verified_reply(
    pending: &mut ProbePending, mtu_pending: &mut ProbePending,
    already_verified: &HashSet<SocketAddr>, packet: &[u8], nonce: [u8; 8], from: SocketAddr,
) -> Option<(CandidateKind, SocketAddr, Instant)> {
    if is_mtu_safe_probe(packet) {
        mtu_pending.remove(&nonce).or_else(|| pending.remove(&nonce))
    } else if already_verified.contains(&from) {
        pending.remove(&nonce)
    } else {
        None
    }
}

/// Verifies an incoming P2P Probe packet (26B compact or 1200B MTU-safe) and returns `(kind, nonce)`.
pub fn verify_probe(data: &[u8], probe_key: &[u8; 32]) -> Option<(u8, [u8; 8])> {
    if (data.len() != PROBE_LEN && data.len() != PROBE_MTU_LEN) || data[0] != MAGIC_PROBE {
        return None;
    }
    let expected = blake3::keyed_hash(probe_key, &data[0..10]);
    if &expected.as_bytes()[..16] != &data[10..26] {
        return None;
    }
    let mut nonce = [0u8; 8];
    nonce.copy_from_slice(&data[2..10]);
    Some((data[1], nonce))
}

/// Low-latency domestic China + redundant dual-stack IPv6/IPv4 STUN pool
/// (includes direct IPv4/IPv6 literals to bypass VPN Fake-IP DNS and avoid IPv6 DNS starvation).
pub const DEFAULT_PUBLIC_STUN_HOSTS: &[&str] = &[
    "stun.miwifi.com:3478",
    "stun.qq.com:3478",
    "stun.chat.bilibili.com:3478",
    "stun.cloudflare.com:3478",
    "stun.l.google.com:19302",
    "stun1.l.google.com:19302",
    "stun.nextcloud.com:3478",
    "stun.sipgate.net:3478",
    "stun.hot-chilli.net:3478",
    "111.206.174.2:3478",
    "114.132.197.231:3478",
    "106.12.251.193:3478",
    "162.159.207.0:3478",
    "[2606:4700:49::]:3478",
];

fn is_vpn_fake_ip(sa: &SocketAddr) -> bool {
    match sa.ip() {
        IpAddr::V4(v4) => {
            let [a, b, ..] = v4.octets();
            a == 198 && (b == 18 || b == 19)
        }
        IpAddr::V6(v6) => {
            let segs = v6.segments();
            // Reject RFC 5180 benchmarking (2001:2::/48) & Clash/Mihomo ULA Fake-IPv6 (fc00::/7)
            (segs[0] == 0x2001 && segs[1] == 0x0002 && segs[2] == 0x0000)
                || (segs[0] & 0xfe00) == 0xfc00
        }
    }
}

/// How long resolved public STUN endpoints are reused. A long-lived Host resolves the pool on every
/// ConnectRequest otherwise, putting up to 650ms of DNS latency on each connection's critical path.
const STUN_POOL_CACHE_TTL: Duration = Duration::from_secs(600);

type StunPoolCacheEntry = (Instant, Vec<String>, Vec<SocketAddr>);
static STUN_POOL_CACHE: std::sync::Mutex<Option<StunPoolCacheEntry>> = std::sync::Mutex::new(None);

#[derive(Clone, Debug)]
struct StunNodeScore {
    ewma_rtt_ms: f64,
    consecutive_timeouts: u32,
    updated_at: Instant,
}

static STUN_SCOREBOARD: std::sync::OnceLock<std::sync::Mutex<HashMap<SocketAddr, StunNodeScore>>> =
    std::sync::OnceLock::new();

fn stun_scoreboard() -> &'static std::sync::Mutex<HashMap<SocketAddr, StunNodeScore>> {
    STUN_SCOREBOARD.get_or_init(|| std::sync::Mutex::new(HashMap::new()))
}

pub fn record_stun_rtt(server: SocketAddr, rtt_ms: f64) {
    if !rtt_ms.is_finite() || rtt_ms < 0.0 {
        return;
    }
    let now = Instant::now();
    let mut map = stun_scoreboard().lock().unwrap_or_else(|e| e.into_inner());
    map.entry(server)
        .and_modify(|s| {
            s.ewma_rtt_ms = s.ewma_rtt_ms * 0.7 + rtt_ms * 0.3;
            s.consecutive_timeouts = 0;
            s.updated_at = now;
        })
        .or_insert(StunNodeScore {
            ewma_rtt_ms: rtt_ms,
            consecutive_timeouts: 0,
            updated_at: now,
        });
}

pub fn record_stun_timeout(server: SocketAddr) {
    let now = Instant::now();
    let mut map = stun_scoreboard().lock().unwrap_or_else(|e| e.into_inner());
    map.entry(server)
        .and_modify(|s| {
            s.consecutive_timeouts = s.consecutive_timeouts.saturating_add(1).min(10);
            s.updated_at = now;
        })
        .or_insert(StunNodeScore {
            ewma_rtt_ms: 500.0,
            consecutive_timeouts: 1,
            updated_at: now,
        });
}

/// Ranks STUN endpoints by `(decayed_timeouts, ewma_rtt_ms)` so the fastest healthy nodes lead round 0.
pub fn rank_stun_servers(servers: &[SocketAddr]) -> Vec<SocketAddr> {
    let now = Instant::now();
    let map = stun_scoreboard().lock().unwrap_or_else(|e| e.into_inner());
    let mut indexed: Vec<(usize, SocketAddr, u32, f64)> = servers
        .iter()
        .enumerate()
        .map(|(idx, &srv)| {
            if let Some(s) = map.get(&srv) {
                let decayed = if now.saturating_duration_since(s.updated_at) > Duration::from_secs(600) {
                    0
                } else {
                    s.consecutive_timeouts
                };
                (idx, srv, decayed, s.ewma_rtt_ms)
            } else {
                // P4: Give Hub-provided primary/secondary STUN nodes (idx 0..=1) an optimistic 25ms
                // prior so self-hosted Aliyun dual-STUN always leads Round 0 ahead of cold public STUNs.
                let prior_ms = if idx < 2 { 25.0 } else { 120.0 };
                (idx, srv, 0, prior_ms)
            }
        })
        .collect();
    indexed.sort_by(|a, b| {
        a.2.cmp(&b.2)
            .then_with(|| a.3.partial_cmp(&b.3).unwrap_or(std::cmp::Ordering::Equal))
            .then_with(|| a.0.cmp(&b.0))
    });
    indexed.into_iter().map(|(_, srv, _, _)| srv).collect()
}

fn cached_stun_pool(extra_hosts: &[&str], now: Instant) -> Option<Vec<SocketAddr>> {
    let guard = STUN_POOL_CACHE.lock().unwrap_or_else(|e| e.into_inner());
    let (at, key, addrs) = guard.as_ref()?;
    let fresh = now.saturating_duration_since(*at) < STUN_POOL_CACHE_TTL;
    (fresh
        && key
            .iter()
            .map(String::as_str)
            .eq(extra_hosts.iter().copied()))
    .then(|| addrs.clone())
}

fn store_stun_pool(extra_hosts: &[&str], addrs: &[SocketAddr], now: Instant) {
    // Never cache an empty result: DNS may simply have been down for this attempt.
    if addrs.is_empty() {
        return;
    }
    let key = extra_hosts.iter().map(|h| h.to_string()).collect();
    *STUN_POOL_CACHE.lock().unwrap_or_else(|e| e.into_inner()) = Some((now, key, addrs.to_vec()));
}

/// Resolves multiple STUN endpoints concurrently (filtering out VPN Fake-IPs).
/// P4: Automatically appends Hub's secondary STUN port (`3478` -> `3480`) ONLY when `primary`
/// is a non-loopback self-hosted Hub STUN address (not a known third-party public STUN IP
/// from `DEFAULT_PUBLIC_STUN_HOSTS` that does not listen on `:3480`).
pub async fn resolve_stun_pool(
    primary: Option<SocketAddr>,
    extra_hosts: &[&str],
) -> Vec<SocketAddr> {
    let derived_secondary = primary.and_then(|p| {
        let is_third_party_literal = extra_hosts
            .iter()
            .any(|h| h.parse::<SocketAddr>().ok() == Some(p));
        if !p.ip().is_loopback() && p.port() == 3478 && !is_third_party_literal {
            Some(SocketAddr::new(p.ip(), 3480))
        } else {
            None
        }
    });
    resolve_stun_pool_pair(primary, derived_secondary, extra_hosts).await
}

/// Resolves Hub primary + optional secondary STUN endpoints ahead of public fallback STUNs.
pub async fn resolve_stun_pool_pair(
    primary: Option<SocketAddr>,
    secondary: Option<SocketAddr>,
    extra_hosts: &[&str],
) -> Vec<SocketAddr> {
    let mut out = Vec::new();
    for opt in [primary, secondary] {
        if let Some(p) = opt {
            if !is_vpn_fake_ip(&p) && !out.contains(&p) {
                out.push(p);
            }
        }
    }
    let resolved = match cached_stun_pool(extra_hosts, Instant::now()) {
        Some(addrs) => addrs,
        None => {
            let addrs = resolve_stun_hosts(extra_hosts).await;
            store_stun_pool(extra_hosts, &addrs, Instant::now());
            addrs
        }
    };
    for a in resolved {
        if !out.contains(&a) {
            out.push(a);
        }
    }
    out
}

async fn resolve_stun_hosts(extra_hosts: &[&str]) -> Vec<SocketAddr> {
    let mut out = Vec::new();
    let mut join_set: tokio::task::JoinSet<Vec<SocketAddr>> = tokio::task::JoinSet::new();

    for &host in extra_hosts {
        let trimmed = host.trim();
        if trimmed.is_empty() {
            continue;
        }
        // Fast-parse IPv4/IPv6 literals synchronously (0ms, zero DNS thread contention).
        if let Ok(sa) = trimmed.parse::<SocketAddr>() {
            if !is_vpn_fake_ip(&sa) && !out.contains(&sa) {
                out.push(sa);
            }
            continue;
        }
        let h = trimmed.to_string();
        join_set.spawn(async move {
            tokio::time::timeout(Duration::from_millis(650), tokio::net::lookup_host(&h))
                .await
                .ok()
                .and_then(|r| r.ok())
                .map(|iter| iter.filter(|a| !is_vpn_fake_ip(a)).collect::<Vec<_>>())
                .unwrap_or_default()
        });
    }

    let total_deadline = tokio::time::Instant::now() + Duration::from_millis(650);
    let mut v4_count = out.iter().filter(|a| a.is_ipv4()).count();
    let mut v6_count = out.iter().filter(|a| a.is_ipv6()).count();
    let started = Instant::now();

    loop {
        let rem = total_deadline.saturating_duration_since(tokio::time::Instant::now());
        if rem.is_zero() {
            break;
        }
        match tokio::time::timeout(rem, join_set.join_next()).await {
            Ok(Some(Ok(addrs))) => {
                if let Some(v4) = addrs.iter().find(|a| a.is_ipv4()).copied() {
                    if !out.contains(&v4) {
                        out.push(v4);
                        v4_count += 1;
                    }
                }
                if let Some(v6) = addrs.iter().find(|a| a.is_ipv6()).copied() {
                    if !out.contains(&v6) {
                        out.push(v6);
                        v6_count += 1;
                    }
                }
                // Early finish once we have redundant IPv4 + IPv6 endpoints and >250ms elapsed
                // so a single dead DNS hostname never adds the full 650ms stall.
                if v4_count >= 3 && v6_count >= 2 && started.elapsed() >= Duration::from_millis(250)
                {
                    break;
                }
            }
            Ok(Some(Err(_))) => continue,
            Ok(None) | Err(_) => break,
        }
    }
    join_set.abort_all();
    out
}

/// Classifies local IPv4 NAT behavior by comparing mapped addresses across distinct STUN endpoints.
pub fn classify_nat_type(local_ips: &[IpAddr], observations: &[StunObservation]) -> NatType {
    // P4 fast-path: If two distinct ports on the SAME STUN server IP (e.g. Hub 3478 & 3480)
    // observed DIFFERENT external mappings, the NAT is definitively port-dependent Symmetric!
    // Compute exact stride immediately in <25ms without waiting on third-party STUNs.
    let mut by_ip_endpoints: HashMap<IpAddr, Vec<(u16, SocketAddr)>> = HashMap::new();
    for obs in observations {
        if !obs.mapped.is_ipv4() {
            continue;
        }
        let entry = by_ip_endpoints.entry(obs.server.ip()).or_default();
        if !entry.iter().any(|(p, _)| *p == obs.server.port()) {
            entry.push((obs.server.port(), obs.mapped));
        }
    }
    for (_srv_ip, eps) in &by_ip_endpoints {
        if eps.len() >= 2 {
            let first = eps[0].1;
            if eps.iter().any(|(_, m)| *m != first) {
                let same_pub_ip = eps.iter().all(|(_, m)| m.ip() == first.ip());
                if same_pub_ip {
                    let mut ports: Vec<u16> = eps.iter().map(|(_, m)| m.port()).collect();
                    ports.sort_unstable();
                    ports.dedup();
                    if ports.len() >= 2 {
                        let diffs: Vec<i32> = ports
                            .windows(2)
                            .map(|w| w[1] as i32 - w[0] as i32)
                            .collect();
                        if diffs.iter().all(|&d| (1..=64).contains(&d)) {
                            return NatType::Symmetric {
                                stride: diffs.into_iter().min(),
                            };
                        }
                    }
                }
                return NatType::Symmetric { stride: None };
            }
        }
    }

    // Keep one observation per distinct STUN server IP (IPv4 only for IPv4 NAT classification)
    let mut by_server_ip: Vec<(IpAddr, SocketAddr)> = Vec::new();
    for obs in observations {
        if !obs.mapped.is_ipv4() {
            continue;
        }
        if !by_server_ip
            .iter()
            .any(|(srv_ip, _)| *srv_ip == obs.server.ip())
        {
            by_server_ip.push((obs.server.ip(), obs.mapped));
        }
    }

    if by_server_ip.is_empty() {
        // This classifier describes IPv4 mapping behavior, not overall UDP reachability.
        // A valid IPv6-only STUN response proves UDP is working on that family, but
        // supplies no evidence of the IPv4 NAT type.
        return if observations.is_empty() { NatType::UdpBlocked } else { NatType::Unknown };
    }

    let first_mapped = by_server_ip[0].1;
    let all_same_mapped = by_server_ip.iter().all(|(_, m)| *m == first_mapped);
    if all_same_mapped && local_ips.contains(&first_mapped.ip()) {
        return NatType::OpenInternet;
    }

    if by_server_ip.len() < 2 {
        return NatType::Unknown;
    }

    // Robust Endpoint-Independent-Mapping proof: a true Symmetric NAT allocates a DIFFERENT external
    // port per destination, so if ANY two distinct STUN servers observe the IDENTICAL mapped address
    // the NAT is EIM (Cone). This tolerates a single flaky/rebound/load-balanced STUN observation
    // (e.g. dual-uplink routers or mapping refresh between retransmits) without false Symmetric verdicts.
    let any_pair_shares_mapping = by_server_ip
        .iter()
        .enumerate()
        .any(|(i, (_, a))| by_server_ip.iter().skip(i + 1).any(|(_, b)| a == b));
    if any_pair_shares_mapping {
        return NatType::Cone;
    }

    // Distinct STUN servers observed different mapped ports or IPs -> Symmetric NAT
    let first_ip = first_mapped.ip();
    let same_public_ip = by_server_ip.iter().all(|(_, m)| m.ip() == first_ip);
    if same_public_ip {
        let mut ports: Vec<u16> = by_server_ip.iter().map(|(_, m)| m.port()).collect();
        ports.sort_unstable();
        ports.dedup();
        if ports.len() >= 2 {
            let diffs: Vec<i32> = ports
                .windows(2)
                .map(|w| w[1] as i32 - w[0] as i32)
                .collect();
            if diffs.iter().all(|&d| (1..=64).contains(&d)) {
                let min_stride = diffs.into_iter().min();
                return NatType::Symmetric { stride: min_stride };
            }
        }
    }

    NatType::Symmetric { stride: None }
}

/// A reply must correspond to an already-sent transaction from the expected
/// endpoint. IPv4-mapped send/receive representations are canonicalized.
fn matches_stun_reply(
    transaction: &([u8; 12], SocketAddr, Instant, bool),
    reply_id: [u8; 12], from: SocketAddr, mapped: SocketAddr,
    replied: &HashSet<SocketAddr>,
) -> bool {
    let (id, server, _, sent) = transaction;
    *id == reply_id && *sent
        && crate::mux::unwrap_v4_mapped(*server) == crate::mux::unwrap_v4_mapped(from)
        && !replied.contains(server)
        && is_sane_probe_target(&mapped)
}

/// Discovers our NAT-mapped public addresses AND classifies NAT type by blasting STUN Binding Requests
/// across multiple distinct STUN servers in parallel.
pub async fn stun_discover_detailed(
    mux: &MuxHandle,
    stun_rx: &mut mpsc::Receiver<DemuxPacket>,
    stun_servers: &[SocketAddr],
    local_ips: &[IpAddr],
    timeout: Duration,
) -> StunReport {
    if stun_servers.is_empty() {
        return StunReport {
            nat_type: NatType::Unknown,
            mapped_addrs: Vec::new(),
            observations: Vec::new(),
        };
    }

    let ranked = rank_stun_servers(stun_servers);
    let mut tx_ids: Vec<([u8; 12], SocketAddr, Instant, bool)> = Vec::with_capacity(ranked.len());
    for &srv in &ranked {
        let mut tx = [0u8; 12];
        rand::thread_rng().fill_bytes(&mut tx);
        tx_ids.push((tx, srv, Instant::now(), false));
    }

    let distinct_v4_servers = stun_servers
        .iter()
        .filter(|s| s.is_ipv4())
        .map(|s| s.ip())
        .collect::<HashSet<_>>()
        .len();
    let want_v4_replies = distinct_v4_servers.min(2);
    let has_public_v6 = local_ips
        .iter()
        .any(|ip| matches!(ip, IpAddr::V6(v6) if nic::is_public_v6(*v6)));
    let has_v6_stun = ranked.iter().any(SocketAddr::is_ipv6);

    let mut found: Vec<SocketAddr> = Vec::new();
    let mut observations: Vec<StunObservation> = Vec::new();
    let mut replied_v4_servers: HashSet<IpAddr> = HashSet::new();
    let mut replied_endpoints: HashSet<SocketAddr> = HashSet::new();
    let mut first_v4_at: Option<tokio::time::Instant> = None;
    let mut enough_v4_at: Option<tokio::time::Instant> = None;
    let mut first_v6_at: Option<tokio::time::Instant> = None;

    let hard_deadline = tokio::time::Instant::now() + timeout;
    let mut retry = tokio::time::interval(Duration::from_millis(220));
    let mut rounds = 0u8;

    loop {
        // Dynamically tighten deadline once we have 1 or 2 distinct STUN IPv4 responses:
        // - With 2+ distinct STUN servers replied: wait 40ms (or up to 120ms if public IPv6 STUN is in flight).
        // - With 1 STUN server replied: wait up to 220ms for a 2nd server so Cone vs Symmetric is reliable!
        let mut effective_deadline = hard_deadline;
        if let Some(t) = enough_v4_at {
            let v6_grace = if has_public_v6 && has_v6_stun && first_v6_at.is_none() {
                Duration::from_millis(120)
            } else {
                Duration::from_millis(40)
            };
            effective_deadline = effective_deadline.min(t + v6_grace);
        } else if let Some(t) = first_v4_at {
            effective_deadline = effective_deadline.min(t + Duration::from_millis(220));
        }

        tokio::select! {
            _ = tokio::time::sleep_until(effective_deadline) => break,
            _ = retry.tick() => {
                if rounds < 3 {
                    let now = Instant::now();
                    let mut v4_sent_r0 = 0usize;
                    let mut v6_sent_r0 = 0usize;
                    for (tx, srv, sent_at, was_sent) in tx_ids.iter_mut() {
                        if rounds == 0 {
                            // Round 0: blast top 4 IPv4 STUNs AND up to 3 IPv6 STUNs in parallel!
                            if srv.is_ipv6() {
                                if v6_sent_r0 >= 3 {
                                    continue;
                                }
                                v6_sent_r0 += 1;
                            } else {
                                if v4_sent_r0 >= 4 {
                                    continue;
                                }
                                v4_sent_r0 += 1;
                            }
                        }
                        if replied_endpoints.contains(srv) {
                            continue;
                        }
                        let req = stun::build_binding_request(*tx);
                        if mux.send_raw(&req, *srv).await.is_ok() {
                            if !*was_sent {
                                *sent_at = now;
                                *was_sent = true;
                            }
                        }
                    }
                    rounds += 1;
                }
            }
            pkt = stun_rx.recv() => {
                let Some(pkt) = pkt else { break };
                if let Some((resp_tx, mapped)) = stun::parse_binding_response(&pkt.data) {
                    if let Some((_, srv, sent_at, _)) = tx_ids.iter().find(|t| matches_stun_reply(t, resp_tx, pkt.from, mapped, &replied_endpoints)) {
                        let rtt_ms = sent_at.elapsed().as_secs_f64() * 1000.0;
                        record_stun_rtt(*srv, rtt_ms);
                        replied_endpoints.insert(*srv);
                        if !found.contains(&mapped) {
                            found.push(mapped);
                        }
                        if !observations.iter().any(|o| o.server == *srv && o.mapped == mapped) {
                            observations.push(StunObservation {
                                server: *srv,
                                mapped,
                                rtt_ms,
                            });
                        }
                        if mapped.is_ipv4() {
                            replied_v4_servers.insert(srv.ip());
                            if first_v4_at.is_none() {
                                first_v4_at = Some(tokio::time::Instant::now());
                            }
                            if replied_v4_servers.len() >= want_v4_replies && enough_v4_at.is_none() {
                                enough_v4_at = Some(tokio::time::Instant::now());
                            }
                        } else if mapped.is_ipv6() && first_v6_at.is_none() {
                            first_v6_at = Some(tokio::time::Instant::now());
                        }
                    }
                }
            }
        }
    }

    if rounds > 0 {
        for (_, srv, _, was_sent) in &tx_ids {
            if *was_sent && !observations.iter().any(|o| o.server == *srv) {
                record_stun_timeout(*srv);
            }
        }
    }
    let nat_type = classify_nat_type(local_ips, &observations);
    StunReport {
        nat_type,
        mapped_addrs: found,
        observations,
    }
}

/// Discovers our NAT-mapped public address by blasting STUN Binding Requests across all STUN servers in parallel.
pub async fn stun_discover_many(
    mux: &MuxHandle,
    stun_rx: &mut mpsc::Receiver<DemuxPacket>,
    stun_servers: &[SocketAddr],
    timeout: Duration,
) -> Vec<SocketAddr> {
    stun_discover_detailed(mux, stun_rx, stun_servers, &[], timeout)
        .await
        .mapped_addrs
}

/// Synchronously gathers zero-latency local candidates (LAN IPv4/IPv6, Public IPv6, opt-in overlay)
/// so ConnectRequest / ConnectResponse can be sent immediately without waiting for STUN/UPnP.
pub fn gather_instant_candidates(local_port: u16) -> (Vec<Candidate>, Vec<IpAddr>) {
    let mut list = nic::gather_physical_candidates(local_port);
    let local_ips: Vec<IpAddr> = list
        .iter()
        .filter_map(|c| c.addr.parse::<SocketAddr>().ok().map(|sa| sa.ip()))
        .collect();
    let overlay_policy = nic::OverlayNicPolicy::from_env();
    for c in nic::gather_overlay_candidates(local_port, &overlay_policy) {
        if !list.iter().any(|existing| existing.addr == c.addr) {
            list.push(c);
        }
    }
    list.sort_by(|a, b| b.priority.cmp(&a.priority));
    (list, local_ips)
}

/// Runs STUN + UPnP IGD concurrently in the background and streams candidates as soon as each
/// responds (true RFC 8838 Trickle), eliminating 650-950ms serial gathering stalls on both peers.
pub fn spawn_trickle_gatherer(
    mux: MuxHandle,
    stun_rx: mpsc::Receiver<DemuxPacket>,
    stun_server: Option<SocketAddr>,
    local_ips: Vec<IpAddr>,
) -> mpsc::Receiver<TrickleUpdate> {
    spawn_trickle_gatherer_with_extras(mux, stun_rx, stun_server, Vec::new(), local_ips)
}

/// Same as [`spawn_trickle_gatherer`], plus `extra_priority_stuns` (e.g. Hub IPv6 AAAA `:3478`
/// endpoint) that are blasted immediately on Round 0 alongside IPv4 STUNs to punch cellular
/// IPv6 stateful firewalls in 1 RTT with ~40 bytes of traffic!
pub fn spawn_trickle_gatherer_with_extras(
    mux: MuxHandle,
    mut stun_rx: mpsc::Receiver<DemuxPacket>,
    stun_server: Option<SocketAddr>,
    extra_priority_stuns: Vec<SocketAddr>,
    local_ips: Vec<IpAddr>,
) -> mpsc::Receiver<TrickleUpdate> {
    let (tx, rx) = mpsc::channel::<TrickleUpdate>(16);
    tokio::spawn(async move {
        let local_port = mux.local_addr().port();
        let is_loopback_stun = stun_server.is_some_and(|sa| sa.ip().is_loopback());

        // Spawn PCP + NAT-PMP + UPnP IGD race in parallel so its 650ms timeout never blocks STUN replies.
        let upnp_tx = tx.clone();
        let upnp_handle = tokio::spawn(async move {
            if is_loopback_stun {
                return;
            }
            if let Some(m) =
                portmap::discover_and_map_any(local_port, 600, Duration::from_millis(650)).await
            {
                let ext = m.external_addr.to_string();
                let _ = upnp_tx
                    .send(TrickleUpdate {
                        candidates: vec![Candidate::new(CandidateKind::UpnpV4, ext)],
                        nat_hint: None,
                        end_of_candidates: false,
                        port_mapping: Some(m),
                    })
                    .await;
            }
        });

        let mut servers = if is_loopback_stun {
            stun_server.into_iter().collect::<Vec<_>>()
        } else {
            rank_stun_servers(&resolve_stun_pool(stun_server, DEFAULT_PUBLIC_STUN_HOSTS).await)
        };
        if !is_loopback_stun {
            for extra in extra_priority_stuns {
                if !is_vpn_fake_ip(&extra) && !servers.contains(&extra) {
                    servers.insert(0, extra);
                }
            }
        }

        let mut nat_type = NatType::Unknown;
        if !servers.is_empty() {
            let mut tx_ids: Vec<([u8; 12], SocketAddr, Instant, bool)> =
                Vec::with_capacity(servers.len());
            for &srv in &servers {
                let mut tid = [0u8; 12];
                rand::thread_rng().fill_bytes(&mut tid);
                tx_ids.push((tid, srv, Instant::now(), false));
            }
            let distinct_v4 = servers
                .iter()
                .filter(|s| s.is_ipv4())
                .map(|s| s.ip())
                .collect::<HashSet<_>>()
                .len();
            let want_v4 = distinct_v4.min(2);
            let has_local_v4 = local_ips
                .iter()
                .any(|ip| matches!(ip, IpAddr::V4(v4) if !v4.is_loopback()));
            let has_public_v6 = local_ips
                .iter()
                .any(|ip| matches!(ip, IpAddr::V6(v6) if nic::is_public_v6(*v6)));
            let has_v6_stun = servers.iter().any(SocketAddr::is_ipv6);
            let mut emitted: HashSet<SocketAddr> = HashSet::new();
            let mut observations: Vec<StunObservation> = Vec::new();
            let mut replied_v4: HashSet<IpAddr> = HashSet::new();
            let mut replied_endpoints: HashSet<SocketAddr> = HashSet::new();
            let mut first_v4_at: Option<tokio::time::Instant> = None;
            let mut enough_v4_at: Option<tokio::time::Instant> = None;
            let mut first_v6_at: Option<tokio::time::Instant> = None;
            // Generous 1800ms upper bound for cold 4G/5G cellular DNS+STUN while keeping 40ms
            // early exit as soon as 2 STUN endpoints reply (0ms extra latency on healthy links).
            let hard_deadline = tokio::time::Instant::now() + Duration::from_millis(1800);
            let mut retry = tokio::time::interval(Duration::from_millis(220));
            let mut rounds = 0u8;

            loop {
                let mut deadline = hard_deadline;
                if let Some(t) = enough_v4_at {
                    let v6_grace = if has_public_v6 && has_v6_stun && first_v6_at.is_none() {
                        Duration::from_millis(120)
                    } else {
                        Duration::from_millis(40)
                    };
                    deadline = deadline.min(t + v6_grace);
                } else if let Some(t) = first_v4_at {
                    deadline = deadline.min(t + Duration::from_millis(220));
                } else if !has_local_v4 || want_v4 == 0 {
                    if let Some(t) = first_v6_at {
                        deadline = deadline.min(t + Duration::from_millis(120));
                    }
                }
                tokio::select! {
                    _ = tokio::time::sleep_until(deadline) => break,
                    _ = retry.tick() => {
                        if rounds < 3 {
                            let now = Instant::now();
                            let mut v4_sent_r0 = 0usize;
                            let mut v6_sent_r0 = 0usize;
                            for (tid, srv, sent_at, was_sent) in tx_ids.iter_mut() {
                                if rounds == 0 {
                                    // Round 0: probe top 4 IPv4 STUNs AND up to 3 IPv6 STUNs
                                    // concurrently (0ms stagger for cellular IPv6 pinhole opening!).
                                    if srv.is_ipv6() {
                                        if v6_sent_r0 >= 3 {
                                            continue;
                                        }
                                        v6_sent_r0 += 1;
                                    } else {
                                        if v4_sent_r0 >= 4 {
                                            continue;
                                        }
                                        v4_sent_r0 += 1;
                                    }
                                }
                                if replied_endpoints.contains(srv) {
                                    continue;
                                }
                                let req = stun::build_binding_request(*tid);
                                if mux.send_raw(&req, *srv).await.is_ok() && !*was_sent {
                                    *sent_at = now;
                                    *was_sent = true;
                                }
                            }
                            rounds += 1;
                        }
                    }
                    pkt = stun_rx.recv() => {
                        let Some(pkt) = pkt else { break };
                        let Some((resp_tx, mapped)) = stun::parse_binding_response(&pkt.data) else {
                            continue;
                        };
                        let Some((_, srv, sent_at, _)) = tx_ids.iter().find(|t| matches_stun_reply(t, resp_tx, pkt.from, mapped, &replied_endpoints)) else {
                            continue;
                        };
                        let rtt_ms = sent_at.elapsed().as_secs_f64() * 1000.0;
                        record_stun_rtt(*srv, rtt_ms);
                        replied_endpoints.insert(*srv);
                        if !observations.iter().any(|o| o.server == *srv && o.mapped == mapped) {
                            observations.push(StunObservation { server: *srv, mapped, rtt_ms });
                        }
                        if emitted.insert(mapped) {
                            let kind = match mapped {
                                SocketAddr::V4(_) => CandidateKind::SrflxV4,
                                SocketAddr::V6(_) => CandidateKind::PublicV6,
                            };
                            let _ = tx.send(TrickleUpdate {
                                candidates: vec![Candidate::new(kind, mapped.to_string())],
                                nat_hint: None,
                                end_of_candidates: false,
                                port_mapping: None,
                            }).await;
                        }
                        if mapped.is_ipv4() {
                            replied_v4.insert(srv.ip());
                            if first_v4_at.is_none() {
                                first_v4_at = Some(tokio::time::Instant::now());
                            }
                            // Early finish if dual-port same-IP already proved Symmetric NAT!
                            let fast_sym = matches!(
                                classify_nat_type(&local_ips, &observations),
                                NatType::Symmetric { .. }
                            );
                            if (replied_v4.len() >= want_v4 || fast_sym) && enough_v4_at.is_none() {
                                enough_v4_at = Some(tokio::time::Instant::now());
                            }
                        } else if mapped.is_ipv6() && first_v6_at.is_none() {
                            first_v6_at = Some(tokio::time::Instant::now());
                        }
                    }
                }
            }
            if rounds > 0 {
                for (_, srv, _, was_sent) in &tx_ids {
                    if *was_sent && !observations.iter().any(|o| o.server == *srv) {
                        record_stun_timeout(*srv);
                    }
                }
            }
            nat_type = classify_nat_type(&local_ips, &observations);
            let _ = tx
                .send(TrickleUpdate {
                    candidates: Vec::new(),
                    nat_hint: Some(nat_type),
                    end_of_candidates: false,
                    port_mapping: None,
                })
                .await;
        }

        let _ = upnp_handle.await;
        let _ = tx
            .send(TrickleUpdate {
                candidates: Vec::new(),
                nat_hint: Some(nat_type),
                end_of_candidates: true,
                port_mapping: None,
            })
            .await;
    });
    rx
}

/// Gathers physical NIC candidates (Tier 0 LAN + Tier 1 Public IPv6), parallel UPnP IGD mapping
/// (Tier 2 `UpnpV4`), parallel multi-STUN discovery with NAT classification (Tier 2 `SrflxV4`),
/// and optional overlay/mesh NIC candidates (`QLINK_ALLOW_OVERLAY_NICS`).
pub async fn gather_candidates_with_report(
    mux: &MuxHandle,
    stun_rx: &mut mpsc::Receiver<DemuxPacket>,
    stun_server: Option<SocketAddr>,
) -> CandidateReport {
    let local_port = mux.local_addr().port();
    let mut list = nic::gather_physical_candidates(local_port);
    let local_ips: Vec<IpAddr> = list
        .iter()
        .filter_map(|c| c.addr.parse::<SocketAddr>().ok().map(|sa| sa.ip()))
        .collect();

    // Opt-in overlay/mesh NIC candidates (e.g. EasyTier virtual IP) at priority 550 (below native P2P, above Relay)
    let overlay_policy = nic::OverlayNicPolicy::from_env();
    let overlay_list = nic::gather_overlay_candidates(local_port, &overlay_policy);
    let overlay_candidates = overlay_list.len();
    for c in overlay_list {
        if !list.iter().any(|existing| existing.addr == c.addr) {
            list.push(c);
        }
    }

    let is_loopback_stun = stun_server.is_some_and(|sa| sa.ip().is_loopback());
    let (stun_report, upnp_mapping) = if let Some(sa) = stun_server {
        let stun_fut = async {
            let servers = if is_loopback_stun {
                vec![sa]
            } else {
                resolve_stun_pool(Some(sa), DEFAULT_PUBLIC_STUN_HOSTS).await
            };
            stun_discover_detailed(
                mux,
                stun_rx,
                &servers,
                &local_ips,
                Duration::from_millis(950),
            )
            .await
        };
        let upnp_fut = async {
            if is_loopback_stun {
                None
            } else {
                portmap::discover_and_map_any(local_port, 600, Duration::from_millis(650)).await
            }
        };
        tokio::join!(stun_fut, upnp_fut)
    } else {
        // Never silently skip STUN/UPnP when `stun_server` is None (e.g. mobile hostname didn't
        // pre-parse): if we have non-loopback local IPs or public network access, probe defaults!
        let servers = resolve_stun_pool(None, DEFAULT_PUBLIC_STUN_HOSTS).await;
        let stun_fut = stun_discover_detailed(
            mux,
            stun_rx,
            &servers,
            &local_ips,
            Duration::from_millis(950),
        );
        let upnp_fut = portmap::discover_and_map_any(local_port, 600, Duration::from_millis(650));
        tokio::join!(stun_fut, upnp_fut)
    };

    let upnp_mapped = upnp_mapping.map(|m| m.external_addr);
    if let Some(ext) = upnp_mapped {
        let s = ext.to_string();
        if !list.iter().any(|c| c.addr == s) {
            list.push(Candidate::new(CandidateKind::UpnpV4, s));
        }
    }

    for mapped in &stun_report.mapped_addrs {
        let kind = match mapped {
            SocketAddr::V4(_) => CandidateKind::SrflxV4,
            SocketAddr::V6(_) => CandidateKind::PublicV6,
        };
        let s = mapped.to_string();
        if !list.iter().any(|c| c.addr == s) {
            list.push(Candidate::new(kind, s));
        }
    }

    list.sort_by(|a, b| b.priority.cmp(&a.priority));

    tracing::info!(
        nat = %stun_report.nat_type.label(),
        upnp = ?upnp_mapped,
        candidates = list.len(),
        overlay = overlay_candidates,
        "Gathered P2P connectivity candidates"
    );

    CandidateReport {
        candidates: list,
        nat_type: stun_report.nat_type,
        upnp_mapped,
        stun_observations: stun_report.observations,
        overlay_candidates,
    }
}

fn classify_route(kind: CandidateKind, addr: SocketAddr) -> RouteKind {
    if kind == CandidateKind::Relay {
        return RouteKind::RelayBackup;
    }
    // Always unwrap IPv4-mapped IPv6 (`[::ffff:10.x.x.x]`) before route classification so dual-stack
    // sockets on phone hotspots / Wi-Fi LAN are never misclassified as WAN IPv6 Direct!
    let addr = crate::mux::unwrap_v4_mapped(addr);
    // Physical address takes precedence over candidate label: if a STUN/UPnP candidate
    // actually resolves/responds over loopback or RFC1918 LAN, it IS a LAN direct link
    // and must receive full zero-pacing LAN bitrate & latency instead of throttled WAN P2P!
    match addr {
        SocketAddr::V4(v4) if v4.ip().is_private() || v4.ip().is_loopback() => {
            return RouteKind::LanDirect;
        }
        SocketAddr::V6(v6) if nic::is_public_v6(*v6.ip()) => {
            return RouteKind::Ipv6Direct;
        }
        SocketAddr::V6(_) => {
            return RouteKind::LanDirect;
        }
        _ => {}
    }
    match kind {
        CandidateKind::LanV4 | CandidateKind::LanV6 => RouteKind::LanDirect,
        CandidateKind::PublicV6 => RouteKind::Ipv6Direct,
        CandidateKind::SrflxV4 | CandidateKind::UpnpV4 => RouteKind::Ipv4P2p,
        CandidateKind::Relay => RouteKind::RelayBackup,
        CandidateKind::Unknown => match addr {
            SocketAddr::V6(v6) if nic::is_public_v6(*v6.ip()) => RouteKind::Ipv6Direct,
            SocketAddr::V6(_) => RouteKind::LanDirect,
            SocketAddr::V4(_) => RouteKind::Ipv4P2p,
        },
    }
}

#[derive(Clone, Debug)]
struct RemoteSymHint {
    is_symmetric: bool,
    stride: Option<i32>,
    public_v4_targets: Vec<SocketAddr>,
    public_v4_ips: Vec<Ipv4Addr>,
}

/// Infers whether the remote peer is behind Symmetric NAT (and its observed port stride)
/// directly from its advertised `SrflxV4` candidates (zero Protobuf wire changes required!).
fn infer_remote_sym_hint(targets: &[(CandidateKind, SocketAddr, u32)]) -> RemoteSymHint {
    let mut by_ip: HashMap<Ipv4Addr, Vec<u16>> = HashMap::new();
    let mut public_v4_targets = Vec::new();
    let mut public_v4_ips = Vec::new();

    for &(kind, addr, prio) in targets {
        if prio == nic::OVERLAY_CANDIDATE_PRIORITY {
            continue;
        }
        if matches!(kind, CandidateKind::SrflxV4 | CandidateKind::UpnpV4) {
            if let SocketAddr::V4(v4) = addr {
                if upnp::is_routable_public_v4(*v4.ip()) {
                    if !public_v4_targets.contains(&addr) {
                        public_v4_targets.push(addr);
                    }
                    if !public_v4_ips.contains(v4.ip()) {
                        public_v4_ips.push(*v4.ip());
                    }
                    if kind == CandidateKind::SrflxV4 {
                        let entry = by_ip.entry(*v4.ip()).or_default();
                        if !entry.contains(&v4.port()) {
                            entry.push(v4.port());
                        }
                    }
                }
            }
        }
    }

    let mut is_symmetric = false;
    let mut stride = None;
    for ports in by_ip.values_mut() {
        if ports.len() >= 2 {
            is_symmetric = true;
            ports.sort_unstable();
            let diffs: Vec<i32> = ports
                .windows(2)
                .map(|w| w[1] as i32 - w[0] as i32)
                .collect();
            if diffs.iter().all(|&d| (1..=64).contains(&d)) {
                stride = diffs.into_iter().min();
            }
        }
    }

    RemoteSymHint {
        is_symmetric,
        stride,
        public_v4_targets,
        public_v4_ips,
    }
}

/// Builds a prioritized list of predicted IPv4 ports for Sequential Symmetric NAT traversal:
/// 1) Exact observed stride predictions (`max_port + k * stride`),
/// 2) Wide forward sequential window (`+1..=+64`) and small backward window (`-1..=-12`).
pub fn build_symmetric_prediction_ports(
    srflx_v4_addrs: &[SocketAddr],
    observed_stride: Option<i32>,
) -> Vec<SocketAddr> {
    let mut existing: HashSet<SocketAddr> = srflx_v4_addrs.iter().copied().collect();
    let mut out = Vec::new();

    let mut by_ip: HashMap<Ipv4Addr, Vec<u16>> = HashMap::new();
    for &sa in srflx_v4_addrs {
        if let SocketAddr::V4(v4) = sa {
            let entry = by_ip.entry(*v4.ip()).or_default();
            if !entry.contains(&v4.port()) {
                entry.push(v4.port());
            }
        }
    }

    for (ip, mut ports) in by_ip {
        ports.sort_unstable();
        let max_p = *ports.last().unwrap_or(&0) as i32;
        let min_p = *ports.first().unwrap_or(&0) as i32;

        let mut push_port = |p: i32| {
            if (1024..=65534).contains(&p) {
                let cand = SocketAddr::new(IpAddr::V4(ip), p as u16);
                if existing.insert(cand) {
                    out.push(cand);
                }
            }
        };

        // 1) Exact stride predictions first
        if let Some(d) = observed_stride.filter(|&d| (1..=64).contains(&d)) {
            for k in 1..=24 {
                push_port(max_p + k * d);
            }
            for k in 1..=4 {
                push_port(min_p - k * d);
            }
        }

        // 2) Interleaved close deltas (+/-1..=8), then wider forward sequential CGNAT window (+9..=+64)
        for d in 1..=8 {
            push_port(max_p + d);
            push_port(min_p - d);
        }
        for d in 9..=64 {
            push_port(max_p + d);
        }
        for d in 9..=12 {
            push_port(min_p - d);
        }
    }

    out
}

const AUX_KIND_QUIC: u8 = 0xFF;
/// Max early QUIC datagrams buffered per auxiliary socket (QUIC Initial + a few coalesced retransmits).
const EARLY_QUIC_PER_SOCKET: usize = 8;

struct AuxPacket {
    aux_idx: usize,
    from: SocketAddr,
    kind: u8,
    nonce: [u8; 8],
    is_padded: bool,
    /// Raw QUIC datagram (only when `kind == AUX_KIND_QUIC`), captured from the peer's public IP.
    data: Option<Vec<u8>>,
}

/// Buffers QUIC datagrams that arrive on a Birthday-Attack auxiliary socket BEFORE it is promoted
/// to the main `quinn` socket, so the winning peer's QUIC Initial is re-injected with 0 ms loss
/// instead of waiting a full QUIC retransmission timeout (critical on lossy phone-hotspot links).
#[derive(Default)]
struct EarlyQuicBuffer {
    per_idx: HashMap<usize, Vec<(SocketAddr, Vec<u8>)>>,
}

impl EarlyQuicBuffer {
    fn push(&mut self, idx: usize, from: SocketAddr, data: Vec<u8>) {
        if self.per_idx.len() >= 256 && !self.per_idx.contains_key(&idx) {
            return;
        }
        let slot = self.per_idx.entry(idx).or_default();
        if slot.len() < EARLY_QUIC_PER_SOCKET {
            slot.push((from, data));
        }
    }

    fn take(&mut self, idx: usize) -> Vec<(SocketAddr, Vec<u8>)> {
        self.per_idx.remove(&idx).unwrap_or_default()
    }
}

/// RAII guard that immediately aborts all auxiliary Birthday-Attack recv tasks on drop.
struct AuxTaskGuard {
    handles: Vec<tokio::task::JoinHandle<()>>,
}

impl AuxTaskGuard {
    fn abort_all(&mut self) {
        for h in self.handles.drain(..) {
            h.abort();
        }
    }
}

impl Drop for AuxTaskGuard {
    fn drop(&mut self) {
        self.abort_all();
    }
}

/// C3: Strict 500ms budget for RFC 9298 MASQUE `CONNECT-UDP` parallel race against `cf-hub wss://`.
pub const MASQUE_RACE_TIMEOUT: Duration = Duration::from_millis(500);
pub const CF_WS_RACE_TIMEOUT: Duration = Duration::from_millis(900);

struct CfWsBgState {
    disarmed: bool,
    handle: Option<CfRelayHandle>,
}

/// Background handle keeping an in-flight `cf-hub wss://` dial alive after MASQUE wins
/// the 500ms race so asymmetric peers (e.g. Viewer with 443/UDP blocked) can still converge.
pub struct CfWsBackgroundDial {
    state: Arc<Mutex<CfWsBgState>>,
    abort: tokio::task::AbortHandle,
}

impl CfWsBackgroundDial {
    pub fn is_connected(&self) -> bool {
        self.state.lock().unwrap_or_else(|e| e.into_inner()).handle.is_some()
    }

    pub fn is_pending_or_connected(&self) -> bool {
        !self.state.lock().unwrap_or_else(|e| e.into_inner()).disarmed
    }

    pub fn disarm(&self, mux: Option<&MuxHandle>) {
        {
            let mut g = self.state.lock().unwrap_or_else(|e| e.into_inner());
            g.disarmed = true;
            g.handle = None;
        }
        self.abort.abort();
        if let Some(m) = mux {
            m.set_ws_relay(None);
        }
    }
}

impl Drop for CfWsBackgroundDial {
    fn drop(&mut self) {
        {
            let mut g = self.state.lock().unwrap_or_else(|e| e.into_inner());
            g.disarmed = true;
            g.handle = None;
        }
        self.abort.abort();
    }
}

/// Holds the active relay transport handles dialed by [`prepare_relay_race`].
pub struct PreparedRelayRace {
    pub mode: RelayMode,
    pub masque: Option<MasqueRelayHandle>,
    pub cf_ws: Option<CfRelayHandle>,
    pub cf_ws_bg: Option<CfWsBackgroundDial>,
}

impl PreparedRelayRace {
    pub fn has_cf_ws_or_pending(&self) -> bool {
        self.cf_ws.is_some() || self.cf_ws_bg.is_some()
    }
}

/// Validate the trust origin, grant lifetime, token shape and explicit pin
/// before DNS or MASQUE handshake. No-pin means WebPKI, not unverified TLS.
fn masque_grant_pin_at(grant: &RelayGrant, trusted_signal: bool, now_unix: u64) -> Result<Option<MasqueRelayPin>> {
    if !trusted_signal { return Err(anyhow!("MASQUE grant came from unauthenticated signaling")); }
    if grant.assist_only || grant.relay_masque_addr.trim().is_empty() || grant.session_token.len() != 16 {
        return Err(anyhow!("MASQUE relay grant is unavailable or not permitted"));
    }
    validate_masque_grant_expiry(grant.expires_at_unix, now_unix)?;
    MasqueRelayPin::from_grant_fields(grant.relay_masque_pin_version, &grant.relay_masque_pin)
}

/// C3: Executes the `500 ms` parallel relay race between self-hosted HTTP/3 MASQUE
/// (`RelayGrant.relay_masque_addr`) and independent CF WebSocket relay (`RelayGrant.relay_tls_addr`),
/// respecting the real-time `QLINK_RELAY_MODE` kill-switch (`auto` / `ws_only` / `udp_legacy`).
pub async fn prepare_relay_race(
    mux: &MuxHandle,
    relay_grant: Option<&RelayGrant>,
    session_id_16: Option<[u8; 16]>,
    role: char,
    allow_pure_relay: bool,
    trusted_signal: bool,
) -> PreparedRelayRace {
    let mode = relay_mode_from_env();
    let has_edge_free = relay_grant.is_some_and(|g| !g.relay_tls_addr.trim().is_empty());
    let Some(grant) = relay_grant.filter(|g| (allow_pure_relay && !g.assist_only) || has_edge_free) else {
        return PreparedRelayRace {
            mode,
            masque: None,
            cf_ws: None,
            cf_ws_bg: None,
        };
    };

    let cf_url = grant.relay_tls_addr.trim().to_string();
    let want_ws = !cf_url.is_empty() && session_id_16.is_some();

    if mode.is_ws_only() {
        mux.set_masque_relay(None);
        mux.set_relay_route(None);
        let cf_ws = if want_ws {
            let sid16 = session_id_16.unwrap();
            match connect_cf_ws_relay(
                &cf_url,
                role,
                CF_WS_RACE_TIMEOUT,
                mux.ws_inbound_sender(),
                Some(mux.clone()),
            )
            .await
            {
                Ok(cf_handle) => {
                    mux.set_ws_relay(Some(WsRelayRoute {
                        sig_tx: cf_handle.sender.clone(),
                        session_id_16: sid16,
                        virtual_peer: RELAY_VIRTUAL_PEER_V4,
                    }));
                    Some(cf_handle)
                }
                Err(e) => {
                    tracing::warn!(error = %e, "CF WS relay dial failed under QLINK_RELAY_MODE=ws_only");
                    None
                }
            }
        } else {
            None
        };
        return PreparedRelayRace {
            mode,
            masque: None,
            cf_ws,
            cf_ws_bg: None,
        };
    }

    if !mode.allows_masque() {
        // RelayMode::UdpLegacy: skip MASQUE, keep CF WS dialed as backup alongside 0x03 UDP.
        mux.set_masque_relay(None);
        let cf_ws = if want_ws {
            let sid16 = session_id_16.unwrap();
            match connect_cf_ws_relay(
                &cf_url,
                role,
                CF_WS_RACE_TIMEOUT,
                mux.ws_inbound_sender(),
                Some(mux.clone()),
            )
            .await
            {
                Ok(cf_handle) => {
                    mux.set_ws_relay(Some(WsRelayRoute {
                        sig_tx: cf_handle.sender.clone(),
                        session_id_16: sid16,
                        virtual_peer: RELAY_VIRTUAL_PEER_V4,
                    }));
                    Some(cf_handle)
                }
                Err(e) => {
                    tracing::warn!(error = %e, "CF WS relay backup dial failed under QLINK_RELAY_MODE=udp_legacy");
                    None
                }
            }
        } else {
            None
        };
        return PreparedRelayRace {
            mode,
            masque: None,
            cf_ws,
            cf_ws_bg: None,
        };
    }

    // RelayMode::Auto: parallel race between MASQUE (500ms budget) and CF WS (900ms budget).
    // Strictly gate MASQUE (Aliyun paid relay) on `allow_pure_relay && !grant.assist_only` so
    // zero-Aliyun CF-only sessions never dial Aliyun MASQUE while still dialing CF WS.
    let masque_spec = grant.relay_masque_addr.trim().to_string();
    let token_opt = <[u8; 16]>::try_from(grant.session_token.as_slice()).ok();
    let masque_pin = if allow_pure_relay && !grant.assist_only && !masque_spec.is_empty() && token_opt.is_some() {
        let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH);
        match now.map_err(anyhow::Error::from).and_then(|d| masque_grant_pin_at(grant, trusted_signal, d.as_secs())) {
            Ok(pin) => Some(pin),
            Err(e) => {
                tracing::warn!(reason = %e, "MASQUE authorization/trust rejected; retaining permitted alternative routes");
                None
            }
        }
    } else { None };
    let want_masque = masque_pin.is_some();
    let grant_expiry = grant.expires_at_unix;

    let masque_in_tx = mux.masque_inbound_sender();
    let masque_fut = async move {
        let token = token_opt?;
        let pin = masque_pin?;
        let auth = masque_spec.clone();
        let res = tokio::time::timeout(MASQUE_RACE_TIMEOUT, async {
            let server_addr = resolve_relay_addr(&masque_spec)
                .await
                .ok_or_else(|| anyhow!("unresolvable relay_masque_addr: {masque_spec}"))?;
            MasqueRelayHandle::connect_with_grant_pin(
                server_addr,
                &auth,
                token,
                role,
                MASQUE_RACE_TIMEOUT,
                Some(masque_in_tx),
                pin,
                grant_expiry,
            )
            .await
        })
        .await;
        match res {
            Ok(Ok(h)) => Some(h),
            Ok(Err(e)) => {
                tracing::warn!(error = %e, "MASQUE CONNECT-UDP race failed within 500ms");
                None
            }
            Err(_) => {
                tracing::warn!("MASQUE CONNECT-UDP race timed out at 500ms");
                None
            }
        }
    };

    match (want_masque, want_ws) {
        (true, true) => {
            let sid16 = session_id_16.unwrap();
            let ws_in_tx = mux.ws_inbound_sender();
            let mux_ws_close = mux.clone();
            let mut ws_task = tokio::spawn(async move {
                connect_cf_ws_relay(
                    &cf_url,
                    role,
                    CF_WS_RACE_TIMEOUT,
                    ws_in_tx,
                    Some(mux_ws_close),
                )
                .await
            });
            let mut pinned_masque = std::pin::pin!(masque_fut);
            let mut ws_finished: Option<Option<CfRelayHandle>> = None;
            let masque_handle = loop {
                tokio::select! {
                    m_res = &mut pinned_masque => {
                        break m_res;
                    }
                    ws_join = &mut ws_task, if ws_finished.is_none() => {
                        let opt_ws = match ws_join {
                            Ok(Ok(cf_handle)) => {
                                mux.set_ws_relay(Some(WsRelayRoute {
                                    sig_tx: cf_handle.sender.clone(),
                                    session_id_16: sid16,
                                    virtual_peer: RELAY_VIRTUAL_PEER_V4,
                                }));
                                Some(cf_handle)
                            }
                            Ok(Err(e)) => {
                                tracing::warn!(error = %e, "CF WS relay dial failed during MASQUE race");
                                None
                            }
                            Err(_) => None,
                        };
                        ws_finished = Some(opt_ws);
                    }
                }
            };
            if let Some(mh) = masque_handle {
                mux.set_masque_relay(Some(MasqueRelayRoute {
                    handle: mh.clone(),
                    virtual_peer: RELAY_VIRTUAL_PEER_V4,
                }));
                let (cf_ws, cf_ws_bg) = match ws_finished {
                    Some(opt) => (opt, None),
                    None => {
                        let bg_state = Arc::new(Mutex::new(CfWsBgState {
                            disarmed: false,
                            handle: None,
                        }));
                        let bg_state_task = bg_state.clone();
                        let mux_bg = mux.clone();
                        let watcher = tokio::spawn(async move {
                            match ws_task.await {
                                Ok(Ok(cf_handle)) => {
                                    let mut g = bg_state_task.lock().unwrap_or_else(|e| e.into_inner());
                                    if !g.disarmed {
                                        mux_bg.set_ws_relay(Some(WsRelayRoute {
                                            sig_tx: cf_handle.sender.clone(),
                                            session_id_16: sid16,
                                            virtual_peer: RELAY_VIRTUAL_PEER_V4,
                                        }));
                                        g.handle = Some(cf_handle);
                                    } else {
                                        drop(cf_handle);
                                    }
                                }
                                Ok(Err(e)) => {
                                    tracing::warn!(error = %e, "CF WS background relay dial failed after MASQUE win");
                                }
                                Err(_) => {}
                            }
                        });
                        (
                            None,
                            Some(CfWsBackgroundDial {
                                state: bg_state,
                                abort: watcher.abort_handle(),
                            }),
                        )
                    }
                };
                tracing::info!(
                    server = %mh.server_addr(),
                    has_ws_backup = cf_ws.is_some(),
                    has_ws_bg = cf_ws_bg.is_some(),
                    "MASQUE CONNECT-UDP won 500ms parallel relay race"
                );
                return PreparedRelayRace {
                    mode,
                    masque: Some(mh),
                    cf_ws,
                    cf_ws_bg,
                };
            }
            let cf_ws = match ws_finished {
                Some(opt) => opt,
                None => match ws_task.await {
                    Ok(Ok(cf_handle)) => {
                        mux.set_ws_relay(Some(WsRelayRoute {
                            sig_tx: cf_handle.sender.clone(),
                            session_id_16: sid16,
                            virtual_peer: RELAY_VIRTUAL_PEER_V4,
                        }));
                        Some(cf_handle)
                    }
                    Ok(Err(e)) => {
                        tracing::warn!(error = %e, "CF WS relay dial failed after MASQUE timeout");
                        None
                    }
                    Err(_) => None,
                },
            };
            PreparedRelayRace {
                mode,
                masque: None,
                cf_ws,
                cf_ws_bg: None,
            }
        }
        (true, false) => {
            let masque = masque_fut.await;
            if let Some(ref mh) = masque {
                mux.set_masque_relay(Some(MasqueRelayRoute {
                    handle: mh.clone(),
                    virtual_peer: RELAY_VIRTUAL_PEER_V4,
                }));
                tracing::info!(server = %mh.server_addr(), "MASQUE CONNECT-UDP relay armed");
            }
            PreparedRelayRace {
                mode,
                masque,
                cf_ws: None,
                cf_ws_bg: None,
            }
        }
        (false, true) => {
            let sid16 = session_id_16.unwrap();
            let cf_ws = match connect_cf_ws_relay(
                &cf_url,
                role,
                CF_WS_RACE_TIMEOUT,
                mux.ws_inbound_sender(),
                Some(mux.clone()),
            )
            .await
            {
                Ok(cf_handle) => {
                    mux.set_ws_relay(Some(WsRelayRoute {
                        sig_tx: cf_handle.sender.clone(),
                        session_id_16: sid16,
                        virtual_peer: RELAY_VIRTUAL_PEER_V4,
                    }));
                    Some(cf_handle)
                }
                Err(e) => {
                    tracing::warn!(error = %e, "CF WS relay pre-dial failed; UDP relay remains ready");
                    None
                }
            };
            PreparedRelayRace {
                mode,
                masque: None,
                cf_ws,
                cf_ws_bg: None,
            }
        }
        (false, false) => PreparedRelayRace {
            mode,
            masque: None,
            cf_ws: None,
            cf_ws_bg: None,
        },
    }
}

/// Runs the 4-tier Free-First race with optional Relay-Assisted P2P hole-punching (`relay_assist`):
/// - When `force_relay` is `true`, skips P2P and forces pure Relay (diagnostic / test mode).
/// - When `relay_assist` is `true` (and `force_relay` is `false`), pre-warms the Relay channel
///   for instant failover AND accelerates P2P hole-punching (0ms port prediction + 60ms
///   Birthday-Attack multi-socket punching + 45ms probe cadence), only falling back to pure
///   Relay data transfer if P2P completely fails to converge.
#[allow(clippy::too_many_arguments)]
pub async fn race_free_first_with_assist(
    mux: &MuxHandle,
    probe_rx: &mut mpsc::Receiver<DemuxPacket>,
    probe_key: [u8; 32],
    remote_candidates: &[Candidate],
    relay_grant: Option<&RelayGrant>,
    force_relay: bool,
    relay_assist: bool,
    p2p_grace: Duration,
    local_nat: NatType,
) -> Result<WonPath> {
    race_free_first_with_policy(
        mux,
        probe_rx,
        probe_key,
        remote_candidates,
        relay_grant,
        force_relay,
        relay_assist,
        true,
        p2p_grace,
        local_nat,
    )
    .await
}

#[allow(clippy::too_many_arguments)]
pub async fn race_free_first_with_policy(
    mux: &MuxHandle,
    probe_rx: &mut mpsc::Receiver<DemuxPacket>,
    probe_key: [u8; 32],
    remote_candidates: &[Candidate],
    relay_grant: Option<&RelayGrant>,
    force_relay: bool,
    relay_assist: bool,
    allow_pure_relay: bool,
    p2p_grace: Duration,
    local_nat: NatType,
) -> Result<WonPath> {
    let local_nat_atomic = Arc::new(std::sync::atomic::AtomicU32::new(local_nat.to_hint()));
    race_free_first_with_trickle(
        mux,
        probe_rx,
        probe_key,
        remote_candidates,
        None,
        None,
        relay_grant,
        force_relay,
        relay_assist,
        allow_pure_relay,
        p2p_grace,
        local_nat_atomic,
    )
    .await
}

/// Runs the 4-tier Free-First race with live bidirectional Trickle candidate injection.
/// Newly trickled candidates are probed immediately upon arrival (0ms wait for next tick),
/// and symmetric NAT stride / birthday-attack schedules adapt dynamically as `SrflxV4` or
/// `nat_hint` updates stream in.
#[allow(clippy::too_many_arguments)]
pub async fn race_free_first_with_trickle(
    mux: &MuxHandle,
    probe_rx: &mut mpsc::Receiver<DemuxPacket>,
    probe_key: [u8; 32],
    remote_candidates: &[Candidate],
    mut trickle_rx: Option<mpsc::Receiver<TrickleUpdate>>,
    seen_direct_out: Option<Arc<std::sync::Mutex<Vec<SocketAddr>>>>,
    relay_grant: Option<&RelayGrant>,
    force_relay: bool,
    relay_assist: bool,
    allow_pure_relay: bool,
    p2p_grace: Duration,
    local_nat_hint: Arc<std::sync::atomic::AtomicU32>,
) -> Result<WonPath> {
    let has_edge_free_relay = relay_grant.is_some_and(|g| !g.relay_tls_addr.trim().is_empty());
    if force_relay && (!allow_pure_relay || relay_grant.is_some_and(|g| g.assist_only)) && !has_edge_free_relay {
        return Err(anyhow!("中转服务维护中，暂不可用"));
    }
    let read_local_nat = || NatType::from_hint(local_nat_hint.load(std::sync::atomic::Ordering::Relaxed));
    let local_hotspot_ip = nic::detect_phone_hotspot().map(|(_, ip)| ip);
    let local_hotspot = local_hotspot_ip.is_some();
    let remote_hotspot = remote_candidates.iter().any(|c| {
        c.kind_enum() == CandidateKind::LanV4
            && c.addr
                .parse::<SocketAddr>()
                .ok()
                .is_some_and(|sa| matches!(sa.ip(), IpAddr::V4(v4) if nic::is_phone_hotspot_v4(v4)))
    });
    let local_no_v6 = !nic::local_has_public_v6();
    // Compute hotspot status per actual winning path (matching `/24` prefix against detected
    // local phone hotspot IP, e.g. Xiaomi 14 `10.48.249.x`) so a USB-tethered iPhone (`172.20.10.x`)
    // plugged into a broadband PC NEVER falsely chokes global IPv6 Direct or Wi-Fi LAN (`192.168.1.x`),
    // while same-hotspot LAN sessions ARE properly paced for SoftAP's shallow Wi-Fi TX ring!
    let path_hotspot = |route: RouteKind, peer_addr: SocketAddr| -> bool {
        classify_path_hotspot_with_ip(
            route,
            peer_addr,
            local_hotspot_ip,
            local_hotspot,
            remote_hotspot,
            local_no_v6,
        )
    };

    if !force_relay {
        // Pre-warm Hub dual-stack UDP QAD registration (`0x05` IPv4 + IPv6) even when
        // `assist_only = true` or `!allow_pure_relay`: single 17-byte QAD ping per endpoint
        // (1 IPv4 + at most 1 IPv6) at t = 0 with rhythmic >=550ms wave spacing (zero bursts).
        const QAD_MIN_WAVE_SPACING: Duration = Duration::from_millis(550);
        let relay_mode_pre = relay_mode_from_env();
        let mut dual_stack_qad_endpoints: Vec<(SocketAddr, [u8; 16])> = Vec::new();
        let mut last_qad_sent_at: Option<Instant> = None;
        let mut round1_mid_qad_sent = false;
        if (relay_assist || !allow_pure_relay) && !(allow_pure_relay && relay_mode_pre.is_ws_only())
        {
            if let Some(grant) = relay_grant {
                if let Ok(token) = <[u8; 16]>::try_from(grant.session_token.as_slice()) {
                    let addrs = resolve_relay_addrs(&grant.relay_udp_addr).await;
                    for server_addr in addrs {
                        dual_stack_qad_endpoints.push((server_addr, token));
                        let _ = mux.register_with_relay(server_addr, token).await;
                    }
                    if !dual_stack_qad_endpoints.is_empty() {
                        last_qad_sent_at = Some(Instant::now());
                        tracing::info!(
                            qad_endpoints = dual_stack_qad_endpoints.len(),
                            assist_only = grant.assist_only,
                            "Round 1 dual-stack Aliyun 0x05 QAD assist pre-warmed (single rhythmic 17B ping, zero pure-relay data)"
                        );
                    }
                }
            }
        }

        let mut targets: Vec<(CandidateKind, SocketAddr, u32)> = remote_candidates
            .iter()
            .filter(|c| c.kind_enum().is_free_direct_or_p2p())
            .filter_map(|c| {
                c.addr.parse::<SocketAddr>().ok().and_then(|a| {
                    if !is_sane_probe_target(&a) {
                        return None;
                    }
                    let kind = c.kind_enum();
                    let prio = if c.priority > 0 {
                        c.priority
                    } else {
                        kind.default_priority()
                    };
                    Some((kind, a, prio))
                })
            })
            .take(MAX_REMOTE_CANDIDATES)
            .collect();

        let has_trickle = trickle_rx.is_some();
        if !targets.is_empty() || has_trickle {
        let mut peer_ports: Vec<u16> = Vec::new();
        for &(_, a, _) in &targets {
            if a.port() != 0 && !peer_ports.contains(&a.port()) {
                peer_ports.push(a.port());
            }
        }
        for gw in nic::gather_physical_gateways() {
            for &port in &peer_ports {
                let gw_sa = SocketAddr::new(IpAddr::V4(gw), port);
                if !targets.iter().any(|(_, a, _)| *a == gw_sa) {
                    targets.push((
                        CandidateKind::LanV4,
                        gw_sa,
                        CandidateKind::LanV4.default_priority(),
                    ));
                }
            }
        }

        targets.sort_by_key(|(_, _, prio)| std::cmp::Reverse(*prio));
        if let Some(ref out) = seen_direct_out {
            if let Ok(mut guard) = out.lock() {
                for &(_, a, _) in &targets {
                    if !guard.contains(&a) {
                        guard.push(a);
                    }
                }
            }
        }

        let mut remote_nat_hint = NatType::Unknown;
        let recompute_sym = |targets: &[(CandidateKind, SocketAddr, u32)],
                             remote_nat: NatType| -> (RemoteSymHint, Vec<SocketAddr>) {
            let mut sym = infer_remote_sym_hint(targets);
            if let NatType::Symmetric { stride } = remote_nat {
                sym.is_symmetric = true;
                if sym.stride.is_none() {
                    sym.stride = stride;
                }
            }
            let srflx: Vec<SocketAddr> = targets
                .iter()
                .filter(|(k, a, p)| {
                    *k == CandidateKind::SrflxV4
                        && a.is_ipv4()
                        && *p != nic::OVERLAY_CANDIDATE_PRIORITY
                })
                .map(|(_, a, _)| *a)
                .collect();
            let preds = build_symmetric_prediction_ports(&srflx, sym.stride);
            (sym, preds)
        };

        let (mut sym_hint, mut pred_targets) = recompute_sym(&targets, remote_nat_hint);
        let mut pred_cursor: usize = 0;

        let mut sprayed_random_ports: HashSet<(Ipv4Addr, u16)> = HashSet::new();
        for &(_, sa, _) in &targets {
            if let SocketAddr::V4(v4) = sa {
                sprayed_random_ports.insert((*v4.ip(), v4.port()));
            }
        }
        for &sa in &pred_targets {
            if let SocketAddr::V4(v4) = sa {
                sprayed_random_ports.insert((*v4.ip(), v4.port()));
            }
        }

        let mut pending: HashMap<[u8; 8], (CandidateKind, SocketAddr, Instant)> = HashMap::new();
        let mut mtu_pending: HashMap<[u8; 8], (CandidateKind, SocketAddr, Instant)> =
            HashMap::new();
        let mut mtu_verified_addrs: HashSet<SocketAddr> = HashSet::new();
        let mut mtu_retry_queue: VecDeque<(tokio::time::Instant, CandidateKind, SocketAddr)> =
            VecDeque::new();
        let mut trickle_bursts: VecDeque<(tokio::time::Instant, CandidateKind, SocketAddr)> =
            VecDeque::new();
        let mut last_trickle_candidate_at: Option<Instant> = None;

        // Lazy Birthday-Attack auxiliary socket pool (spawned progressively in Round 2: 64 -> 128 -> 256)
        let mut aux_sockets: Vec<Arc<UdpSocket>> = Vec::new();
        let mut aux_guard = AuxTaskGuard {
            handles: Vec::new(),
        };
        let (aux_tx, mut aux_rx) = mpsc::channel::<AuxPacket>(256);
        let mut aux_pending: HashMap<[u8; 8], (usize, SocketAddr, Instant)> = HashMap::new();
        let mut aux_spawned = false;
        let mut aux_last_blast = Instant::now();
        let mut early_quic = EarlyQuicBuffer::default();
        let mut birthday_permit: Option<BirthdayPermit> = None;

        let schedule = compute_two_round_schedule(p2p_grace);
        let started = Instant::now();
        let deadline = tokio::time::Instant::now() + p2p_grace;
        let mut tick = tokio::time::interval(if relay_assist {
            Duration::from_millis(80)
        } else {
            Duration::from_millis(100)
        });
        let mut round: u32 = 0;
        let mut last_round2_attempt: u8 = 0;
        let mut best_won: Option<WonPath> = None;
        let mut rtt_settle_deadline: Option<tokio::time::Instant> = None;
        let mut unverified_won: Option<WonPath> = None;
        let mut unverified_fallback_deadline: Option<tokio::time::Instant> = None;

        loop {
            let local_nat = read_local_nat();
            let aggressive_cgnat = local_hotspot && local_no_v6 && !local_nat.is_easy();
            let pred_start = if relay_assist {
                Duration::ZERO
            } else if aggressive_cgnat {
                Duration::from_millis(90)
            } else if sym_hint.is_symmetric {
                Duration::from_millis(180)
            } else {
                Duration::from_millis(360)
            };
            let trickle_settling = !trickle_bursts.is_empty()
                || last_trickle_candidate_at
                    .is_some_and(|t| t.elapsed() < Duration::from_millis(100));
            let round2_start = effective_round2_start(schedule, trickle_settling);
            let can_birthday = !sym_hint.public_v4_targets.is_empty()
                && (relay_assist || p2p_grace >= Duration::from_millis(900));

            tokio::select! {
                _ = tokio::time::sleep_until(deadline) => break,
                _ = async {
                    match trickle_bursts.front() {
                        Some((at, _, _)) => tokio::time::sleep_until(*at).await,
                        None => std::future::pending().await,
                    }
                } => {
                    let now_tokio = tokio::time::Instant::now();
                    while let Some(&(at, _, _)) = trickle_bursts.front() {
                        if at > now_tokio {
                            break;
                        }
                        if let Some((_, kind, addr)) = trickle_bursts.pop_front() {
                            let mut nonce = [0u8; 8];
                            rand::thread_rng().fill_bytes(&mut nonce);
                            let ping = build_probe(PROBE_PING, nonce, &probe_key);
                            if mux.send_raw(&ping, addr).await.is_ok() {
                                pending.insert(nonce, (kind, addr, Instant::now()));
                            }
                        }
                    }
                }
                _ = async {
                    match mtu_retry_queue.front() {
                        Some((at, _, _)) => tokio::time::sleep_until(*at).await,
                        None => std::future::pending().await,
                    }
                } => {
                    let now_tokio = tokio::time::Instant::now();
                    while let Some(&(at, _, _)) = mtu_retry_queue.front() {
                        if at > now_tokio {
                            break;
                        }
                        if let Some((_, kind, addr)) = mtu_retry_queue.pop_front() {
                            if !mtu_verified_addrs.contains(&addr) {
                                let mut mtu_nonce = [0u8; 8];
                                rand::thread_rng().fill_bytes(&mut mtu_nonce);
                                let padded = build_padded_probe(PROBE_PING, mtu_nonce, &probe_key);
                                if mux.send_raw(&padded, addr).await.is_ok() {
                                    mtu_pending.insert(mtu_nonce, (kind, addr, Instant::now()));
                                }
                            }
                        }
                    }
                }
                _ = async {
                    match rtt_settle_deadline {
                        Some(dl) => tokio::time::sleep_until(dl).await,
                        None => std::future::pending().await,
                    }
                } => {
                    if let Some(won) = best_won.take() {
                        aux_guard.abort_all();
                        mux.set_relay_route(None);
                        tracing::info!(
                            route = won.route.label(),
                            peer = %won.peer_addr,
                            rtt_ms = format!("{:.2}", won.rtt_ms),
                            "RTT-aware Happy Eyeballs selected lowest-RTT MTU-verified P2P path!"
                        );
                        return Ok(won);
                    }
                    rtt_settle_deadline = None;
                }
                _ = async {
                    match unverified_fallback_deadline {
                        Some(dl) if best_won.is_none() => tokio::time::sleep_until(dl).await,
                        _ => std::future::pending().await,
                    }
                } => {
                    unverified_fallback_deadline = None;
                    if best_won.is_none() {
                        if let Some(won) = unverified_won.take() {
                            aux_guard.abort_all();
                            mux.set_relay_route(None);
                            tracing::info!(
                                route = won.route.label(),
                                peer = %won.peer_addr,
                                rtt_ms = format!("{:.2}", won.rtt_ms),
                                "Selected compact-probe P2P path after legacy MTU settle fallback"
                            );
                            return Ok(won);
                        }
                    }
                }
                // Live Trickle candidate/NAT injection (RFC 8838): probe immediately on arrival
                // with a 3-probe spaced burst to open cellular/SOHO IPv6/IPv4 pinholes right away!
                maybe_upd = async {
                    match trickle_rx.as_mut() {
                        Some(rx) => rx.recv().await,
                        None => std::future::pending().await,
                    }
                } => {
                    let Some(upd) = maybe_upd else {
                        trickle_rx = None;
                        continue;
                    };
                    if let Some(hint) = upd.nat_hint {
                        if hint != NatType::Unknown {
                            remote_nat_hint = hint;
                        }
                    }
                    let mut changed = upd.nat_hint.is_some();
                    for c in upd.candidates {
                        if !c.kind_enum().is_free_direct_or_p2p() {
                            continue;
                        }
                        let Ok(addr) = c.addr.parse::<SocketAddr>() else { continue };
                        if !is_sane_probe_target(&addr) {
                            continue;
                        }
                        let kind = c.kind_enum();
                        let prio = if c.priority > 0 { c.priority } else { kind.default_priority() };
                        if !targets.iter().any(|(_, a, _)| *a == addr) && targets.len() < MAX_REMOTE_CANDIDATES * 2 {
                            targets.push((kind, addr, prio));
                            changed = true;
                            last_trickle_candidate_at = Some(Instant::now());
                            if let Some(ref out) = seen_direct_out {
                                if let Ok(mut guard) = out.lock() {
                                    if !guard.contains(&addr) {
                                        guard.push(addr);
                                    }
                                }
                            }
                            let mut nonce = [0u8; 8];
                            rand::thread_rng().fill_bytes(&mut nonce);
                            let ping = build_probe(PROBE_PING, nonce, &probe_key);
                            if mux.send_raw(&ping, addr).await.is_ok() {
                                pending.insert(nonce, (kind, addr, Instant::now()));
                            }
                            if matches!(
                                kind,
                                CandidateKind::PublicV6
                                    | CandidateKind::LanV4
                                    | CandidateKind::LanV6
                                    | CandidateKind::SrflxV4
                                    | CandidateKind::UpnpV4
                            ) {
                                let now_tokio = tokio::time::Instant::now();
                                trickle_bursts.push_back((
                                    now_tokio + Duration::from_millis(15),
                                    kind,
                                    addr,
                                ));
                                trickle_bursts.push_back((
                                    now_tokio + Duration::from_millis(35),
                                    kind,
                                    addr,
                                ));
                            }
                            // If Birthday-Attack auxiliary sockets are already live and a fresh
                            // remote public IPv4 candidate (STUN/QAD) just trickled in, blast it
                            // immediately across the aux pool so Symmetric NATs converge in 1 RTT!
                            if aux_spawned
                                && kind == CandidateKind::SrflxV4
                                && addr.is_ipv4()
                                && !aux_sockets.is_empty()
                            {
                                for (idx, sock) in aux_sockets.iter().enumerate() {
                                    let aux_local =
                                        sock.local_addr().unwrap_or_else(|_| mux.local_addr());
                                    let mut aux_nonce = [0u8; 8];
                                    rand::thread_rng().fill_bytes(&mut aux_nonce);
                                    let aux_ping = build_probe(PROBE_PING, aux_nonce, &probe_key);
                                    let norm = normalize_target(aux_local, addr);
                                    if sock.send_to(&aux_ping, norm).await.is_ok() {
                                        aux_pending.insert(aux_nonce, (idx, addr, Instant::now()));
                                    }
                                }
                            }
                        }
                    }
                    if changed {
                        targets.sort_by_key(|(_, _, prio)| std::cmp::Reverse(*prio));
                        let (new_sym, new_preds) = recompute_sym(&targets, remote_nat_hint);
                        sym_hint = new_sym;
                        pred_targets = new_preds;
                        for &sa in &pred_targets {
                            if let SocketAddr::V4(v4) = sa {
                                sprayed_random_ports.insert((*v4.ip(), v4.port()));
                            }
                        }
                    }
                    if upd.end_of_candidates {
                        trickle_rx = None;
                    }
                }
                _ = tick.tick() => {
                    let elapsed = started.elapsed();

                    // Stage 0: Tiered Direct & STUN probing (LAN -> IPv6 -> UPnP -> STUN -> Opt-in Overlay)
                    // In Relay-Assisted P2P mode, fire all non-overlay candidates on tick 0 with zero stagger!
                    for &(kind, addr, prio) in &targets {
                        let allow = if prio == nic::OVERLAY_CANDIDATE_PRIORITY {
                            elapsed >= Duration::from_millis(140) || round >= 2
                        } else {
                            match kind {
                                CandidateKind::LanV4 | CandidateKind::LanV6 => true,
                                // Always give LAN a 25ms head-start (even with relay_assist) so same-network
                                // direct LAN beats dual-stack IPv6 cleanly before probing WAN/IPv6/STUN.
                                CandidateKind::PublicV6 | CandidateKind::UpnpV4 | _ => {
                                    elapsed >= Duration::from_millis(25) || round >= 1
                                }
                            }
                        };
                        if !allow {
                            continue;
                        }
                        let mut nonce = [0u8; 8];
                        rand::thread_rng().fill_bytes(&mut nonce);
                        let ping = build_probe(PROBE_PING, nonce, &probe_key);
                        if mux.send_raw(&ping, addr).await.is_ok() {
                            pending.insert(nonce, (kind, addr, Instant::now()));
                        }
                    }

                    // Stage 1: Adaptive Stride & Wide Sequential Port Window (for sequential Symmetric NAT)
                    if elapsed >= pred_start && !pred_targets.is_empty() {
                        let count = pred_targets.len().min(PRED_BATCH_SIZE);
                        for _ in 0..count {
                            let addr = pred_targets[pred_cursor % pred_targets.len()];
                            pred_cursor = pred_cursor.wrapping_add(1);
                            let mut nonce = [0u8; 8];
                            rand::thread_rng().fill_bytes(&mut nonce);
                            let ping = build_probe(PROBE_PING, nonce, &probe_key);
                            if mux.send_raw(&ping, addr).await.is_ok() {
                                pending.insert(nonce, (CandidateKind::SrflxV4, addr, Instant::now()));
                            }
                        }
                    }

                    // Round 1 mid-point rhythmic QAD refresh (Attempt 3, ~600ms, ONLY if QAD has not
                    // echoed an observed address yet) + Round 2 Waves 1 & 3 (Attempts 6 & 8) with
                    // strict >=550ms spacing (max 3-4 x 17B = <=68B to Aliyun per attempt).
                    let phase = schedule.phase_at(elapsed);
                    if !round1_mid_qad_sent
                        && !dual_stack_qad_endpoints.is_empty()
                        && matches!(phase, PunchPhase::Round1Direct { attempt } if attempt >= 3)
                        && mux.relay_observed_addr().is_none()
                        && last_qad_sent_at.is_none_or(|t| t.elapsed() >= QAD_MIN_WAVE_SPACING)
                    {
                        round1_mid_qad_sent = true;
                        last_qad_sent_at = Some(Instant::now());
                        for &(server_addr, token) in &dual_stack_qad_endpoints {
                            let _ = mux.register_with_relay(server_addr, token).await;
                        }
                    }

                    // Round 2 (Attempts 6..=10, triggered ONLY after Round 1's 5 attempts fail):
                    // 5 progressive coordinated birthday/dual-stack hole-punch waves (64 -> 128 -> 256
                    // ports + IPv6 pinhole + Aliyun IPv4/IPv6 0x05 QAD assist; strictly NO pure relay).
                    if let PunchPhase::Round2Progressive { attempt } = phase {
                        // Never skip Attempt 6 (64-port wave + first QAD refresh) even on coarse ticks
                        // with a short `p2p_grace`: the first Round 2 wave always starts at Attempt 6.
                        let effective_attempt = if last_round2_attempt == 0 {
                            ROUND1_ATTEMPTS + 1
                        } else {
                            attempt
                        };
                        let new_wave = effective_attempt > last_round2_attempt;
                        let target_ports =
                            round2_target_ports(effective_attempt).min(MAX_BIRTHDAY_AUX_SOCKETS);
                        if new_wave && elapsed >= round2_start {
                            let prev_attempt = last_round2_attempt;
                            last_round2_attempt = effective_attempt;
                            tracing::info!(
                                round = 2,
                                attempt = effective_attempt,
                                target_ports,
                                local_nat = %local_nat.label(),
                                remote_symmetric = sym_hint.is_symmetric,
                                "Entering Round 2 progressive hole-punch wave"
                            );
                            // IPv6 pinhole burst on every Round 2 wave
                            for &(kind, addr, _) in &targets {
                                if matches!(kind, CandidateKind::PublicV6 | CandidateKind::LanV6) {
                                    let mut nonce = [0u8; 8];
                                    rand::thread_rng().fill_bytes(&mut nonce);
                                    let ping = build_probe(PROBE_PING, nonce, &probe_key);
                                    if mux.send_raw(&ping, addr).await.is_ok() {
                                        pending.insert(nonce, (kind, addr, Instant::now()));
                                    }
                                }
                            }
                            // Dual-stack Aliyun IPv4/IPv6 0x05 QAD assist refresh on Waves 1 & 3 (Attempts 6 & 8)
                            let hit_qad_wave = (prev_attempt < 6 && effective_attempt >= 6)
                                || (prev_attempt < 8 && effective_attempt >= 8);
                            if hit_qad_wave
                                && !dual_stack_qad_endpoints.is_empty()
                                && last_qad_sent_at
                                    .is_none_or(|t| t.elapsed() >= QAD_MIN_WAVE_SPACING)
                            {
                                last_qad_sent_at = Some(Instant::now());
                                for &(server_addr, token) in &dual_stack_qad_endpoints {
                                    let _ = mux.register_with_relay(server_addr, token).await;
                                }
                            }
                        }

                        if can_birthday && elapsed >= round2_start && birthday_permit.is_none() && !aux_spawned {
                            birthday_permit = BirthdayPermit::try_acquire();
                        }
                        if can_birthday && elapsed >= round2_start && birthday_permit.is_some() {
                            // 2A: Progressively expand auxiliary UDP sockets: 64 -> 128 -> 256
                            if aux_sockets.len() < target_ports {
                                aux_spawned = true;
                                let start_idx = aux_sockets.len();
                                let target_pool = sym_hint.public_v4_targets.clone();
                                let peer_public_ips: Arc<Vec<Ipv4Addr>> =
                                    Arc::new(sym_hint.public_v4_ips.clone());
                                let bypass_if = mux.tun_bypass_if_index();
                                for idx in start_idx..target_ports {
                                    let Ok(sock) = bind_aux_udp_socket_on(bypass_if) else {
                                        break;
                                    };
                                    let sock = Arc::new(sock);
                                    aux_sockets.push(sock.clone());

                                    let r_sock = sock.clone();
                                    let r_tx = aux_tx.clone();
                                    let r_peer_ips = peer_public_ips.clone();
                                    let handle = tokio::spawn(async move {
                                        let mut buf = [0u8; 2048];
                                        loop {
                                            match r_sock.recv_from(&mut buf).await {
                                                Ok((n, from_raw)) => {
                                                    let from = unwrap_v4_mapped(from_raw);
                                                    if let Some((kind, nonce)) =
                                                        verify_probe(&buf[..n], &probe_key)
                                                    {
                                                        let _ = r_tx.try_send(AuxPacket {
                                                            aux_idx: idx,
                                                            from,
                                                            kind,
                                                            nonce,
                                                            is_padded: is_mtu_safe_probe(&buf[..n]),
                                                            data: None,
                                                        });
                                                    } else if n > 0
                                                        && (buf[0] & 0x40) != 0
                                                        && !stun::is_stun_packet(&buf[..n])
                                                        && matches!(from.ip(), IpAddr::V4(v4) if r_peer_ips.contains(&v4))
                                                    {
                                                        let _ = r_tx.try_send(AuxPacket {
                                                            aux_idx: idx,
                                                            from,
                                                            kind: AUX_KIND_QUIC,
                                                            nonce: [0u8; 8],
                                                            is_padded: false,
                                                            data: Some(buf[..n].to_vec()),
                                                        });
                                                    }
                                                }
                                                Err(_e) => {
                                                    #[cfg(windows)]
                                                    if _e.raw_os_error() == Some(10054) {
                                                        continue;
                                                    }
                                                    break;
                                                }
                                            }
                                        }
                                    });
                                    aux_guard.handles.push(handle);

                                    let aux_local =
                                        sock.local_addr().unwrap_or_else(|_| mux.local_addr());
                                    for &peer_sa in target_pool.iter().take(2) {
                                        let mut nonce = [0u8; 8];
                                        rand::thread_rng().fill_bytes(&mut nonce);
                                        let ping = build_probe(PROBE_PING, nonce, &probe_key);
                                        let norm = normalize_target(aux_local, peer_sa);
                                        if sock.send_to(&ping, norm).await.is_ok() {
                                            aux_pending.insert(nonce, (idx, peer_sa, Instant::now()));
                                        }
                                    }
                                    if (idx - start_idx + 1) % 32 == 0 && idx + 1 < target_ports {
                                        tokio::time::sleep(Duration::from_millis(2)).await;
                                    }
                                }
                                aux_last_blast = Instant::now();
                                tracing::info!(
                                    aux_sockets = aux_sockets.len(),
                                    attempt,
                                    local_nat = %local_nat.label(),
                                    remote_symmetric = sym_hint.is_symmetric,
                                    "Expanded Round 2 Birthday-Attack multi-socket pool"
                                );
                            } else if (new_wave || aux_last_blast.elapsed() >= Duration::from_millis(450))
                                && !aux_sockets.is_empty()
                            {
                                aux_last_blast = Instant::now();
                                if let Some(&primary_v4) = sym_hint.public_v4_targets.first() {
                                    for (idx, sock) in aux_sockets.iter().enumerate() {
                                        let aux_local =
                                            sock.local_addr().unwrap_or_else(|_| mux.local_addr());
                                        let mut nonce = [0u8; 8];
                                        rand::thread_rng().fill_bytes(&mut nonce);
                                        let ping = build_probe(PROBE_PING, nonce, &probe_key);
                                        let norm = normalize_target(aux_local, primary_v4);
                                        if sock.send_to(&ping, norm).await.is_ok() {
                                            aux_pending
                                                .insert(nonce, (idx, primary_v4, Instant::now()));
                                        }
                                        if (idx + 1) % 32 == 0 && idx + 1 < aux_sockets.len() {
                                            tokio::time::sleep(Duration::from_millis(2)).await;
                                        }
                                    }
                                }
                            }

                            // 2B: Progressive random ephemeral port spray from main mux socket
                            let spray_batch = match attempt {
                                6 => RANDOM_BATCH_SIZE,
                                7 => RANDOM_BATCH_SIZE * 2,
                                _ => RANDOM_BATCH_SIZE * 3,
                            };
                            if sprayed_random_ports.len() < MAX_RANDOM_SPRAY_PORTS
                                && !sym_hint.public_v4_ips.is_empty()
                            {
                                let mut batch: Vec<(SocketAddr, [u8; 8])> =
                                    Vec::with_capacity(spray_batch);
                                {
                                    let mut rng = rand::thread_rng();
                                    for i in 0..spray_batch {
                                        let ip = sym_hint.public_v4_ips
                                            [i % sym_hint.public_v4_ips.len()];
                                        let port: u16 = rng.gen_range(1024..=65535);
                                        if !sprayed_random_ports.insert((ip, port)) {
                                            continue;
                                        }
                                        let mut nonce = [0u8; 8];
                                        rng.fill_bytes(&mut nonce);
                                        batch.push((SocketAddr::new(IpAddr::V4(ip), port), nonce));
                                    }
                                }
                                for (addr, nonce) in batch {
                                    let ping = build_probe(PROBE_PING, nonce, &probe_key);
                                    if mux.send_raw(&ping, addr).await.is_ok() {
                                        pending.insert(
                                            nonce,
                                            (CandidateKind::SrflxV4, addr, Instant::now()),
                                        );
                                    }
                                }
                            }
                        }
                    }

                    round = round.saturating_add(1);
                }

                // Incoming probe on the primary Mux socket
                pkt = probe_rx.recv() => {
                    let Some(pkt) = pkt else { break };
                    let Some((kind, nonce)) = verify_probe(&pkt.data, &probe_key) else {
                        continue;
                    };
                    if kind == PROBE_PING {
                        // 1) Immediately echo PONG matching incoming size (1200B padded for MTU probes,
                        //    26B compact for standard probes -> zero amplification).
                        if is_mtu_safe_probe(&pkt.data) {
                            let pong = build_padded_probe(PROBE_PONG, nonce, &probe_key);
                            let _ = mux.send_raw(&pong, pkt.from).await;
                        } else {
                            let pong = build_probe(PROBE_PONG, nonce, &probe_key);
                            let _ = mux.send_raw(&pong, pkt.from).await;
                        }
                        // 2) RFC 8445 Peer-Reflexive (PRFLX) discovery: punch back to `pkt.from` immediately!
                        let prflx_kind = match pkt.from {
                            SocketAddr::V4(v4) if v4.ip().is_private() || v4.ip().is_loopback() => CandidateKind::LanV4,
                            SocketAddr::V6(v6) if nic::is_public_v6(*v6.ip()) => CandidateKind::PublicV6,
                            SocketAddr::V6(_) => CandidateKind::LanV6,
                            SocketAddr::V4(_) => CandidateKind::SrflxV4,
                        };
                        if !targets.iter().any(|(_, a, _)| *a == pkt.from) && targets.len() < 48 {
                            targets.push((prflx_kind, pkt.from, prflx_kind.default_priority()));
                        }
                        let mut rev_nonce = [0u8; 8];
                        rand::thread_rng().fill_bytes(&mut rev_nonce);
                        let rev_ping = build_probe(PROBE_PING, rev_nonce, &probe_key);
                        if mux.send_raw(&rev_ping, pkt.from).await.is_ok() {
                            pending.insert(rev_nonce, (prflx_kind, pkt.from, Instant::now()));
                        }
                    } else if kind == PROBE_PONG {
                        // A compact PONG to a padded challenge cannot demonstrate the
                        // reverse 1200-byte path. Legacy peers retain the compact,
                        // unverified fallback; only a padded reply proves this direction.
                        let verified_hit = take_mtu_verified_reply(
                            &mut pending, &mut mtu_pending, &mtu_verified_addrs, &pkt.data, nonce, pkt.from,
                        );
                        if let Some((cand_kind, _sent_to, sent_at)) = verified_hit {
                            mtu_verified_addrs.insert(pkt.from);
                            unverified_fallback_deadline = None;
                            let route = classify_route(cand_kind, pkt.from);
                            let rtt_ms = sent_at.elapsed().as_secs_f64() * 1000.0;
                            let candidate = WonPath {
                                route,
                                peer_addr: pkt.from,
                                rtt_ms,
                                hotspot_link: path_hotspot(route, pkt.from),
                            };
                            // Immediate win ONLY for MTU-verified direct LAN, or <=12ms P2P when NO LAN candidates exist!
                            let has_lan_candidates = targets
                                .iter()
                                .any(|(k, _, _)| matches!(k, CandidateKind::LanV4 | CandidateKind::LanV6));
                            if route == RouteKind::LanDirect || (!has_lan_candidates && rtt_ms <= 12.0) {
                                aux_guard.abort_all();
                                mux.set_relay_route(None);
                                tracing::info!(
                                    route = route.label(),
                                    peer = %pkt.from,
                                    rtt_ms = format!("{rtt_ms:.2}"),
                                    mtu_bytes = PROBE_MTU_LEN,
                                    "MTU-verified P2P/Direct path won!"
                                );
                                return Ok(candidate);
                            }
                            let is_better = match &best_won {
                                None => true,
                                Some(prev) => {
                                    if route == RouteKind::LanDirect && prev.route != RouteKind::LanDirect {
                                        true
                                    } else if prev.route == RouteKind::LanDirect && route != RouteKind::LanDirect {
                                        false
                                    } else {
                                        rtt_ms + 3.0 < prev.rtt_ms
                                    }
                                }
                            };
                            if is_better {
                                best_won = Some(candidate);
                            }
                            let settle_ms = if has_lan_candidates {
                                150
                            } else if rtt_ms > 60.0 {
                                ((rtt_ms * 1.1) as u64).clamp(90, 220)
                            } else {
                                90
                            };
                            rtt_settle_deadline.get_or_insert_with(|| {
                                (tokio::time::Instant::now() + Duration::from_millis(settle_ms)).min(deadline)
                            });
                        } else if let Some((cand_kind, _sent_to, sent_at)) = pending.remove(&nonce) {
                            // Received compact 26B PONG on an unverified path: immediately verify
                            // RFC 9000 1200-byte MTU capability so MTU-blackholed virtual NICs / TUNs
                            // cannot falsely beat real MTU-capable direct paths!
                            let route = classify_route(cand_kind, pkt.from);
                            let rtt_ms = sent_at.elapsed().as_secs_f64() * 1000.0;
                            let candidate = WonPath {
                                route,
                                peer_addr: pkt.from,
                                rtt_ms,
                                hotspot_link: path_hotspot(route, pkt.from),
                            };
                            let mut mtu_nonce = [0u8; 8];
                            rand::thread_rng().fill_bytes(&mut mtu_nonce);
                            let padded = build_padded_probe(PROBE_PING, mtu_nonce, &probe_key);
                            if mux.send_raw(&padded, pkt.from).await.is_ok() {
                                mtu_pending.insert(mtu_nonce, (cand_kind, pkt.from, Instant::now()));
                            }
                            let now_tokio = tokio::time::Instant::now();
                            mtu_retry_queue.push_back((
                                now_tokio + Duration::from_millis(55),
                                cand_kind,
                                pkt.from,
                            ));

                            let prev_unverified_peer = unverified_won.as_ref().map(|w| w.peer_addr);
                            let is_better_unverified = match &unverified_won {
                                None => true,
                                Some(prev) => {
                                    if route == RouteKind::LanDirect && prev.route != RouteKind::LanDirect {
                                        true
                                    } else if prev.route == RouteKind::LanDirect && route != RouteKind::LanDirect {
                                        false
                                    } else {
                                        rtt_ms + 3.0 < prev.rtt_ms
                                    }
                                }
                            };
                            if is_better_unverified {
                                unverified_won = Some(candidate);
                            }
                            if best_won.is_none() {
                                let base_dl = (now_tokio + MTU_LEGACY_FALLBACK_SETTLE).min(deadline);
                                match unverified_fallback_deadline {
                                    None => {
                                        unverified_fallback_deadline = Some(base_dl);
                                    }
                                    Some(existing) if prev_unverified_peer != Some(pkt.from) => {
                                        // A second distinct candidate just launched a 1200B check;
                                        // give it up to 120ms to beat a potentially blackholed first candidate.
                                        let extended =
                                            (now_tokio + Duration::from_millis(120)).min(deadline);
                                        if extended > existing {
                                            unverified_fallback_deadline = Some(extended);
                                        }
                                    }
                                    _ => {}
                                }
                            }
                        }
                    }
                }

                // Incoming verified probe on one of the Birthday-Attack auxiliary sockets!
                Some(aux_pkt) = aux_rx.recv(), if aux_spawned => {
                    if aux_pkt.kind == AUX_KIND_QUIC {
                        if let Some(data) = aux_pkt.data {
                            early_quic.push(aux_pkt.aux_idx, aux_pkt.from, data);
                        }
                        continue;
                    }
                    let Some(sock) = aux_sockets.get(aux_pkt.aux_idx).cloned() else {
                        continue;
                    };
                    let aux_local = sock.local_addr().unwrap_or_else(|_| mux.local_addr());
                    if aux_pkt.kind == PROBE_PING {
                        // Peer's spray HIT our auxiliary NAT pinhole! Reply PONG + reverse PING on this exact socket!
                        let norm = normalize_target(aux_local, aux_pkt.from);
                        if aux_pkt.is_padded {
                            let pong = build_padded_probe(PROBE_PONG, aux_pkt.nonce, &probe_key);
                            let _ = sock.send_to(&pong, norm).await;
                        } else {
                            let pong = build_probe(PROBE_PONG, aux_pkt.nonce, &probe_key);
                            let _ = sock.send_to(&pong, norm).await;
                        }

                        let mut rev_nonce = [0u8; 8];
                        rand::thread_rng().fill_bytes(&mut rev_nonce);
                        let rev_ping = build_probe(PROBE_PING, rev_nonce, &probe_key);
                        if sock.send_to(&rev_ping, norm).await.is_ok() {
                            aux_pending.insert(rev_nonce, (aux_pkt.aux_idx, aux_pkt.from, Instant::now()));
                        }
                    } else if aux_pkt.kind == PROBE_PONG {
                        if let Some((orig_idx, _sent_to, sent_at)) = aux_pending.remove(&aux_pkt.nonce) {
                            if orig_idx == aux_pkt.aux_idx {
                                // Stop ALL aux reader tasks before promoting the winning socket to quinn!
                                aux_guard.abort_all();
                                tokio::task::yield_now().await;
                                // Drain anything the reader tasks queued right before abort (early QUIC Initial!)
                                while let Ok(p) = aux_rx.try_recv() {
                                    if p.kind == AUX_KIND_QUIC {
                                        if let Some(data) = p.data {
                                            early_quic.push(p.aux_idx, p.from, data);
                                        }
                                    }
                                }
                                if let Ok(promoted_local) = mux.promote_socket(sock) {
                                    let early = early_quic.take(aux_pkt.aux_idx);
                                    let early_count = early.len();
                                    for (from, data) in early {
                                        mux.inject_direct_datagram(from, data);
                                    }
                                    let rtt_ms = sent_at.elapsed().as_secs_f64() * 1000.0;
                                    mux.set_relay_route(None);
                                    // Keep `ws_relay` armed until QUIC handshake finishes on direct path.
                                    tracing::info!(
                                        route = RouteKind::Ipv4P2p.label(),
                                        peer = %aux_pkt.from,
                                        promoted_local = %promoted_local,
                                        aux_idx = aux_pkt.aux_idx,
                                        early_quic_replayed = early_count,
                                        rtt_ms = format!("{rtt_ms:.2}"),
                                        "Birthday-Attack auxiliary socket won Symmetric NAT hole-punch!"
                                    );
                                    return Ok(WonPath {
                                        route: RouteKind::Ipv4P2p,
                                        peer_addr: aux_pkt.from,
                                        rtt_ms,
                                        hotspot_link: path_hotspot(RouteKind::Ipv4P2p, aux_pkt.from),
                                    });
                                }
                            }
                        }
                    }
                }
            }
        }
        aux_guard.abort_all();
        if let Some(won) = best_won.take().or_else(|| unverified_won.take()) {
            mux.set_relay_route(None);
            tracing::info!(
                route = won.route.label(),
                peer = %won.peer_addr,
                rtt_ms = format!("{:.2}", won.rtt_ms),
                "Selected best RTT P2P path at race deadline!"
            );
            return Ok(won);
        }
        }
    }

    if !allow_pure_relay || relay_grant.is_some_and(|g| g.assist_only) {
        // Zero-Aliyun Edge Free Relay rescue: when Hub signed a Cloudflare Worker WS or MASQUE
        // edge endpoint (`has_edge_free_relay`), ONLY activate an already-armed edge transport
        // here; if not yet dialed (normal post-10-attempt escalation), return cleanly so the
        // caller's CF Edge Relay Escalation Gate dials CF WS with zero Aliyun UDP/WS fallback!
        if has_edge_free_relay {
            let relay_mode_edge = relay_mode_from_env();
            if relay_mode_edge.allows_masque() && mux.has_masque_relay() {
                mux.set_relay_route(None);
                tracing::info!(
                    "Direct/P2P did not complete under assist_only; activating zero-Aliyun MASQUE edge relay"
                );
                return Ok(WonPath {
                    route: RouteKind::RelayBackup,
                    peer_addr: RELAY_VIRTUAL_PEER_V4,
                    rtt_ms: 0.0,
                    hotspot_link: path_hotspot(RouteKind::RelayBackup, RELAY_VIRTUAL_PEER_V4),
                });
            }
            if mux.has_ws_relay() {
                mux.set_relay_route(None);
                tracing::info!(
                    "Direct/P2P did not complete under assist_only; activating zero-Aliyun CF WebSocket edge relay"
                );
                return Ok(WonPath {
                    route: RouteKind::RelayBackup,
                    peer_addr: RELAY_VIRTUAL_PEER_V4,
                    rtt_ms: 0.0,
                    hotspot_link: path_hotspot(RouteKind::RelayBackup, RELAY_VIRTUAL_PEER_V4),
                });
            }
            return Err(anyhow!("直连建立失败，等待边缘中转升级"));
        }
        // Minimal-traffic Punch-Assist Bootstrap: when pure relay is disabled (`assist_only`),
        // allow a tiny hard-capped UDP control-plane bootstrap ONLY when a valid `relay_grant`
        // + `relay_assist` is active so both peers can run 256-socket role-asymmetric `PunchSync v2`
        // and hot-switch to Direct P2P with ZERO video bytes sent over the server!
        let bootstrap_enabled = std::env::var("QLINK_ASSIST_BOOTSTRAP_SECS")
            .ok()
            .and_then(|v| v.trim().parse::<u64>().ok())
            .unwrap_or(12)
            > 0;
        let relay_mode_boot = relay_mode_from_env();
        if bootstrap_enabled && relay_assist && !force_relay && relay_mode_boot.allows_udp_legacy() {
            if let Some(grant) = relay_grant {
                if let (Some(server_addr), Ok(token)) = (
                    resolve_relay_addr(&grant.relay_udp_addr).await,
                    <[u8; 16]>::try_from(grant.session_token.as_slice()),
                ) {
                    mux.set_masque_relay(None);
                    mux.set_ws_relay(None);
                    mux.set_relay_route(Some(RelayRoute {
                        server_addr,
                        session_token: token,
                        virtual_peer: RELAY_VIRTUAL_PEER_V4,
                    }));
                    for _ in 0..2 {
                        let _ = mux.register_with_relay(server_addr, token).await;
                        tokio::time::sleep(Duration::from_millis(12)).await;
                    }
                    tracing::info!(
                        relay = %server_addr,
                        "Initial P2P window elapsed; activating minimal-traffic Punch-Assist Bootstrap for coordinated 256-socket P2P promotion"
                    );
                    return Ok(WonPath {
                        route: RouteKind::RelayBackup,
                        peer_addr: RELAY_VIRTUAL_PEER_V4,
                        rtt_ms: 0.0,
                        hotspot_link: path_hotspot(RouteKind::RelayBackup, RELAY_VIRTUAL_PEER_V4),
                    });
                }
            }
        }
        return Err(anyhow!("直连建立失败，请检查双方网络后重试"));
    }

    let relay_mode = relay_mode_from_env();
    if relay_mode.is_ws_only() {
        mux.set_masque_relay(None);
        mux.set_relay_route(None);
        if mux.has_ws_relay() {
            tracing::info!(
                "QLINK_RELAY_MODE=ws_only active; bypassing MASQUE & 0x03 UDP and activating WebSocket Relay"
            );
            return Ok(WonPath {
                route: RouteKind::RelayBackup,
                peer_addr: RELAY_VIRTUAL_PEER_V4,
                rtt_ms: 0.0,
                hotspot_link: path_hotspot(RouteKind::RelayBackup, RELAY_VIRTUAL_PEER_V4),
            });
        }
        return Err(anyhow!("直连与中转通道均不可用，请检查网络后重试"));
    }

    if !relay_mode.allows_masque() {
        mux.set_masque_relay(None);
    } else if mux.has_masque_relay() {
        mux.set_relay_route(None);
        tracing::info!(
            "Direct/P2P did not finish within window; activating RFC 9298 HTTP/3 MASQUE Relay (zero TCP HoL)"
        );
        return Ok(WonPath {
            route: RouteKind::RelayBackup,
            peer_addr: RELAY_VIRTUAL_PEER_V4,
            rtt_ms: 0.0,
            hotspot_link: path_hotspot(RouteKind::RelayBackup, RELAY_VIRTUAL_PEER_V4),
        });
    }

    // Tier 3A (CF-First cost optimization): when Aliyun Hub signed an independent CF WS Relay URL
    // (`relay_tls_addr`) and the caller connected it onto `mux`, prefer CF WS Relay BEFORE Aliyun UDP
    // (skipped when `QLINK_RELAY_MODE=udp_legacy` forces 0x03 UDP first).
    let prefer_cf_ws = !matches!(relay_mode, RelayMode::UdpLegacy)
        && relay_grant.is_some_and(|g| !g.relay_tls_addr.trim().is_empty())
        && mux.has_ws_relay();
    if prefer_cf_ws {
        mux.set_relay_route(None);
        tracing::info!(
            "Direct/P2P did not finish within window; activating CF-First E2EE WebSocket Relay (Aliyun UDP kept as backup)"
        );
        return Ok(WonPath {
            route: RouteKind::RelayBackup,
            peer_addr: RELAY_VIRTUAL_PEER_V4,
            rtt_ms: 0.0,
            hotspot_link: path_hotspot(RouteKind::RelayBackup, RELAY_VIRTUAL_PEER_V4),
        });
    }

    // Tier 3A-deferred (CF-First when BOTH allow_pure_relay && allow_cf_relay are ON):
    // When all 10 direct/assist hole-punch attempts failed and Hub granted a zero-Aliyun CF
    // Workers WS edge endpoint (`has_edge_free_relay`) that has not been dialed yet, yield to
    // the caller so CF WS is dialed FIRST before any Aliyun UDP fallback!
    if !force_relay
        && !matches!(relay_mode, RelayMode::UdpLegacy)
        && has_edge_free_relay
        && !mux.has_ws_relay()
    {
        tracing::info!(
            "All 10 direct/assist hole-punch attempts exhausted with CF edge relay granted; yielding to caller CF Workers WS escalation before Aliyun UDP fallback"
        );
        return Err(anyhow!("直连建立失败，等待边缘中转升级"));
    }

    // Tier 3B: Dedicated UDP Backup Relay (self-hosted Aliyun qlink-hub)
    // Skip pure video relay when `grant.assist_only == true` (Hub disabled pure relay while keeping
    // `0x06` BGP Assist active).
    if let Some(grant) = relay_grant.filter(|g| allow_pure_relay && !g.assist_only) {
        let resolved_addr = resolve_relay_addr(&grant.relay_udp_addr).await;
        let token_res = <[u8; 16]>::try_from(grant.session_token.as_slice());
        match (resolved_addr, token_res) {
            (Some(server_addr), Ok(token)) => {
                // Keep `ws_relay` armed until the QUIC handshake actually succeeds on UDP Relay:
                // if UDP 3479 is firewalled or blocked by carrier NAT, Viewer/Host will hot-fallback
                // to Tier 3B WebSocket E2EE Relay without timing out!
                mux.set_relay_route(Some(RelayRoute {
                    server_addr,
                    session_token: token,
                    virtual_peer: RELAY_VIRTUAL_PEER_V4,
                }));
                for _ in 0..3 {
                    let _ = mux.register_with_relay(server_addr, token).await;
                    tokio::time::sleep(Duration::from_millis(20)).await;
                }

                tracing::warn!(
                    relay = %server_addr,
                    raw_addr = %grant.relay_udp_addr,
                    "Free Direct/P2P did not complete or relay forced; activating UDP Relay"
                );
                return Ok(WonPath {
                    route: RouteKind::RelayBackup,
                    peer_addr: RELAY_VIRTUAL_PEER_V4,
                    rtt_ms: 0.0,
                    hotspot_link: path_hotspot(RouteKind::RelayBackup, RELAY_VIRTUAL_PEER_V4),
                });
            }
            (None, _) => {
                tracing::warn!(
                    raw_addr = %grant.relay_udp_addr,
                    has_ws_relay = mux.has_ws_relay(),
                    "RelayGrant relay_udp_addr is empty or unresolvable; falling back to WebSocket Relay"
                );
            }
            (_, Err(_)) => {
                tracing::warn!(
                    token_len = grant.session_token.len(),
                    has_ws_relay = mux.has_ws_relay(),
                    "RelayGrant session_token is invalid; falling back to WebSocket Relay"
                );
            }
        }
    }

    // Tier 3B: WebSocket E2EE QUIC Relay Tunnel (Cloudflare Hub fallback — 100% traversal on strict 5G NAT!)
    if mux.has_ws_relay() {
        mux.set_relay_route(None);
        tracing::warn!(
            "Direct/P2P timed out or relay forced; activating E2EE WebSocket Relay Tunnel"
        );
        return Ok(WonPath {
            route: RouteKind::RelayBackup,
            peer_addr: RELAY_VIRTUAL_PEER_V4,
            rtt_ms: 0.0,
            hotspot_link: path_hotspot(RouteKind::RelayBackup, RELAY_VIRTUAL_PEER_V4),
        });
    }

    Err(anyhow!("直连与中转通道均不可用，请检查网络后重试"))
}

fn classify_path_hotspot_with_ip(
    route: RouteKind,
    peer_addr: SocketAddr,
    local_hotspot_ip: Option<std::net::Ipv4Addr>,
    local_hotspot: bool,
    remote_hotspot: bool,
    local_no_v6: bool,
) -> bool {
    match route {
        RouteKind::Ipv6Direct => false,
        RouteKind::LanDirect => match peer_addr.ip() {
            IpAddr::V4(v4) => {
                nic::is_phone_hotspot_v4(v4)
                    || local_hotspot_ip
                        .is_some_and(|hs| hs.octets()[..3] == v4.octets()[..3])
            }
            IpAddr::V6(_) => false,
        },
        RouteKind::Ipv4P2p | RouteKind::RelayBackup => {
            remote_hotspot || (local_hotspot && local_no_v6)
        }
    }
}

#[cfg(test)]
fn classify_path_hotspot(
    route: RouteKind,
    peer_addr: SocketAddr,
    local_hotspot: bool,
    remote_hotspot: bool,
    local_no_v6: bool,
) -> bool {
    classify_path_hotspot_with_ip(route, peer_addr, None, local_hotspot, remote_hotspot, local_no_v6)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::mux::bind_mux_socket;

    #[test]
    fn stun_dns_cache_expires_and_does_not_mix_pools() {
        let now = Instant::now();
        let hosts = ["cache-test.invalid:3478"];
        let addrs = ["192.0.2.1:3478".parse().unwrap()];
        store_stun_pool(&hosts, &addrs, now);
        assert_eq!(cached_stun_pool(&hosts, now).unwrap(), addrs);
        assert!(cached_stun_pool(&["other.invalid:3478"], now).is_none());
        assert!(cached_stun_pool(&hosts, now + STUN_POOL_CACHE_TTL).is_none());
        store_stun_pool(&hosts, &[], now);
        assert_eq!(cached_stun_pool(&hosts, now).unwrap(), addrs);
    }

    fn obs(srv: &str, mapped: &str) -> StunObservation {
        StunObservation {
            server: srv.parse().unwrap(),
            mapped: mapped.parse().unwrap(),
            rtt_ms: 15.0,
        }
    }

    #[test]
    fn stun_reply_must_match_sent_transaction_source_and_not_duplicate() {
        let server:SocketAddr="192.0.2.1:3478".parse().unwrap();
        let same_mapped:SocketAddr="[::ffff:192.0.2.1]:3478".parse().unwrap();
        let other:SocketAddr="192.0.2.2:3478".parse().unwrap();
        let mapped:SocketAddr="192.0.2.55:40000".parse().unwrap();
        let id=[4;12];
        let mut replied=HashSet::new();
        let mut pending=(id,server,Instant::now(),false);
        assert!(!matches_stun_reply(&pending,id,server,mapped,&replied));
        pending.3=true;
        assert!(!matches_stun_reply(&pending,id,other,mapped,&replied));
        assert!(!matches_stun_reply(&pending,[5;12],server,mapped,&replied));
        assert!(!matches_stun_reply(&pending,id,server,"0.0.0.0:0".parse().unwrap(),&replied));
        assert!(matches_stun_reply(&pending,id,server,mapped,&replied));
        assert!(matches_stun_reply(&pending,id,same_mapped,mapped,&replied));
        replied.insert(server);
        assert!(!matches_stun_reply(&pending,id,server,mapped,&replied));
    }

    #[test]
    fn valid_ipv6_only_observation_is_not_udp_blocked_ipv4_nat_remains_unknown() {
        let local:IpAddr="2001:db8::1".parse().unwrap();
        let result=classify_nat_type(&[local],&[obs("[2001:db8::2]:3478","[2001:db8::1]:40000")]);
        assert_eq!(result,NatType::Unknown);
        assert_eq!(classify_nat_type(&[local],&[]),NatType::UdpBlocked);
        assert_eq!(classify_nat_type(&["192.0.2.55".parse().unwrap()],
            &[obs("192.0.2.1:3478","192.0.2.55:40000")]),NatType::OpenInternet);
    }

    #[test]
    fn compact_reply_cannot_promote_padded_mtu_challenge_to_verified() {
        let nonce=[0x11;8];
        let peer="192.0.2.22:34000".parse().unwrap();
        let mut pending=ProbePending::new();
        let mut mtu_pending=ProbePending::new();
        let known=HashSet::new();
        mtu_pending.insert(nonce,(CandidateKind::SrflxV4,peer,Instant::now()));
        let compact=build_probe(PROBE_PONG,nonce,&[2;32]);
        let padded=build_padded_probe(PROBE_PONG,nonce,&[2;32]);
        assert!(take_mtu_verified_reply(&mut pending,&mut mtu_pending,&known,&compact,nonce,peer).is_none());
        assert!(mtu_pending.contains_key(&nonce),"wait for an actual padded response");
        assert!(take_mtu_verified_reply(&mut pending,&mut mtu_pending,&known,&padded,nonce,peer).is_some());
        assert!(!mtu_pending.contains_key(&nonce));
        assert!(take_mtu_verified_reply(&mut pending,&mut mtu_pending,&known,&padded,nonce,peer).is_none());
    }

    #[test]
    fn classifies_nat_types_accurately() {
        // Open internet
        let open = classify_nat_type(
            &["114.242.10.20".parse().unwrap()],
            &[
                obs("111.206.174.2:3478", "114.242.10.20:51234"),
                obs("114.132.197.231:3478", "114.242.10.20:51234"),
            ],
        );
        assert_eq!(open, NatType::OpenInternet);

        // Cone NAT (same external port across distinct STUN servers)
        let cone = classify_nat_type(
            &["192.168.1.10".parse().unwrap()],
            &[
                obs("111.206.174.2:3478", "114.242.10.20:51234"),
                obs("114.132.197.231:3478", "114.242.10.20:51234"),
            ],
        );
        assert_eq!(cone, NatType::Cone);

        // Sequential Symmetric NAT (stride +2)
        let seq_sym = classify_nat_type(
            &["192.168.1.10".parse().unwrap()],
            &[
                obs("111.206.174.2:3478", "114.242.10.20:40000"),
                obs("114.132.197.231:3478", "114.242.10.20:40002"),
                obs("106.12.251.193:3478", "114.242.10.20:40004"),
            ],
        );
        assert_eq!(seq_sym, NatType::Symmetric { stride: Some(2) });

        // Random Symmetric NAT
        let rand_sym = classify_nat_type(
            &["192.168.1.10".parse().unwrap()],
            &[
                obs("111.206.174.2:3478", "114.242.10.20:14231"),
                obs("114.132.197.231:3478", "114.242.10.20:58912"),
            ],
        );
        assert_eq!(rand_sym, NatType::Symmetric { stride: None });

        // Regression (live-observed): 2 of 3 distinct STUN servers agree -> EIM proven -> Cone, NOT Symmetric
        let flaky = classify_nat_type(
            &["192.168.1.10".parse().unwrap()],
            &[
                obs("106.13.248.6:3478", "116.171.15.71:46774"),
                obs("106.12.251.193:3478", "116.171.15.71:46200"),
                obs("111.206.174.2:3478", "116.171.15.71:46774"),
            ],
        );
        assert_eq!(flaky, NatType::Cone);

        // UDP blocked
        assert_eq!(classify_nat_type(&[], &[]), NatType::UdpBlocked);
    }

    #[test]
    fn builds_stride_and_sequential_prediction_window() {
        let base = vec![
            "114.242.10.20:40000".parse().unwrap(),
            "114.242.10.20:40003".parse().unwrap(),
        ];
        let preds = build_symmetric_prediction_ports(&base, Some(3));
        assert!(preds.contains(&"114.242.10.20:40006".parse().unwrap()));
        assert!(preds.contains(&"114.242.10.20:40009".parse().unwrap()));
        assert!(preds.contains(&"114.242.10.20:40050".parse().unwrap()));
        assert!(!preds.contains(&"114.242.10.20:40000".parse().unwrap()));
        assert!(!preds.contains(&"114.242.10.20:40003".parse().unwrap()));
    }

    #[test]
    fn sanitizes_untrusted_probe_targets_and_infers_symmetric_peer() {
        assert!(!is_sane_probe_target(&"1.2.3.4:0".parse().unwrap()));
        assert!(!is_sane_probe_target(&"0.0.0.0:5000".parse().unwrap()));
        assert!(!is_sane_probe_target(&"224.0.0.1:5000".parse().unwrap()));
        assert!(!is_sane_probe_target(
            &"255.255.255.255:5000".parse().unwrap()
        ));
        assert!(!is_sane_probe_target(&"[ff02::1]:5000".parse().unwrap()));
        assert!(is_sane_probe_target(
            &"114.242.10.20:40000".parse().unwrap()
        ));

        let sym = infer_remote_sym_hint(&[
            (
                CandidateKind::SrflxV4,
                "114.242.10.20:40000".parse().unwrap(),
                600,
            ),
            (
                CandidateKind::SrflxV4,
                "114.242.10.20:40002".parse().unwrap(),
                600,
            ),
            (
                CandidateKind::SrflxV4,
                "10.126.126.2:40000".parse().unwrap(),
                nic::OVERLAY_CANDIDATE_PRIORITY,
            ),
        ]);
        assert!(sym.is_symmetric);
        assert_eq!(sym.stride, Some(2));
        assert_eq!(sym.public_v4_ips, vec![Ipv4Addr::new(114, 242, 10, 20)]);

        let cone = infer_remote_sym_hint(&[(
            CandidateKind::SrflxV4,
            "114.242.10.20:40000".parse().unwrap(),
            600,
        )]);
        assert!(!cone.is_symmetric);
    }

    #[test]
    fn birthday_slots_are_capped_and_released() {
        let a = BirthdayPermit::try_acquire().expect("slot 1");
        let b = BirthdayPermit::try_acquire().expect("slot 2");
        assert!(BirthdayPermit::try_acquire().is_none());
        drop(a);
        let c = BirthdayPermit::try_acquire().expect("slot freed");
        drop(b);
        drop(c);
    }

    #[test]
    fn early_quic_buffer_is_bounded_per_socket_and_taken_once() {
        let mut buf = EarlyQuicBuffer::default();
        let from: SocketAddr = "114.242.10.20:40000".parse().unwrap();
        for i in 0..20u8 {
            buf.push(7, from, vec![0x40 | i; 1200]);
        }
        buf.push(9, from, vec![0x41; 10]);
        let first = buf.take(7);
        assert_eq!(first.len(), EARLY_QUIC_PER_SOCKET);
        assert_eq!(
            first[0].1[0], 0x40,
            "arrival order preserved (QUIC Initial first)"
        );
        assert!(buf.take(7).is_empty(), "taken exactly once");
        assert_eq!(buf.take(9).len(), 1, "other sockets untouched");
        for idx in 0..400usize {
            buf.push(idx, from, vec![0x40]);
        }
        assert!(buf.per_idx.len() <= 256, "socket index map is capped");
    }

    #[tokio::test]
    async fn injected_early_datagram_reaches_quinn_poll_recv_first() {
        use quinn::udp::RecvMeta;
        use quinn::AsyncUdpSocket;
        let (mux_sock, mux_handle, _channels) = bind_mux_socket(0).unwrap();
        let peer: SocketAddr = "114.242.10.20:40000".parse().unwrap();
        let payload = vec![0xC3u8; 1200];
        mux_handle.inject_direct_datagram(peer, payload.clone());

        let waker = futures_util::task::noop_waker();
        let mut cx = std::task::Context::from_waker(&waker);
        let mut storage = vec![0u8; 2048];
        let mut bufs = [std::io::IoSliceMut::new(&mut storage)];
        let mut meta = [RecvMeta::default()];
        let polled = mux_sock.poll_recv(&mut cx, &mut bufs, &mut meta);
        match polled {
            std::task::Poll::Ready(Ok(1)) => {}
            other => panic!("expected 1 injected datagram, got {other:?}"),
        }
        assert_eq!(meta[0].len, 1200);
        assert_eq!(unwrap_v4_mapped(meta[0].addr), peer);
        assert_eq!(&storage[..1200], &payload[..]);
    }

    #[tokio::test]
    async fn birthday_aux_socket_wins_and_promotes_mux() {
        let (mux_sock, mux_handle, mut channels) = bind_mux_socket(0).unwrap();
        let original_port = mux_handle.local_addr().port();

        // Drive MuxUdpSocket::poll_recv via a real quinn Endpoint just like production
        let endpoint = quinn::Endpoint::new_with_abstract_socket(
            quinn::EndpointConfig::default(),
            None,
            Arc::new(mux_sock),
            Arc::new(quinn::TokioRuntime),
        )
        .unwrap();

        // Bind a mock peer socket that IGNORES probes from `original_port` (simulating a blocked main port
        // behind Symmetric NAT), and ONLY replies PONG to probes arriving from an auxiliary birthday socket!
        let mock_peer = UdpSocket::bind("127.0.0.1:0").await.unwrap();
        let mock_peer_addr = mock_peer.local_addr().unwrap();
        let probe_key = [0xABu8; 32];

        let peer_task = tokio::spawn(async move {
            let mut buf = [0u8; 128];
            while let Ok((n, from)) = mock_peer.recv_from(&mut buf).await {
                if from.port() == original_port {
                    continue; // Simulate main socket pinhole blocked!
                }
                if let Some((PROBE_PING, nonce)) = verify_probe(&buf[..n], &probe_key) {
                    let pong = build_probe(PROBE_PONG, nonce, &probe_key);
                    let _ = mock_peer.send_to(&pong, from).await;
                    break;
                }
            }
        });

        // Give `race_free_first_with_nat` a synthetic "public" candidate? Wait: loopback isn't public,
        // so test direct promotion + aux socket mechanics cleanly with a loopback-friendly check:
        // Note: `infer_remote_sym_hint` filters non-public IPs, so here we directly test `promote_socket`
        // verifying that packets sent to the promoted socket arrive through `MuxUdpSocket::poll_recv`!
        let aux = Arc::new(bind_aux_udp_socket_on(None).unwrap());
        let aux_port = aux.local_addr().unwrap().port();
        assert_ne!(aux_port, original_port);

        let nonce = [1u8, 2, 3, 4, 5, 6, 7, 8];
        let ping = build_probe(PROBE_PING, nonce, &probe_key);
        let target = normalize_target(aux.local_addr().unwrap(), mock_peer_addr);
        aux.send_to(&ping, target).await.unwrap();

        let mut resp_buf = [0u8; 64];
        let (n, from_raw) =
            tokio::time::timeout(Duration::from_secs(2), aux.recv_from(&mut resp_buf))
                .await
                .unwrap()
                .unwrap();
        assert_eq!(
            verify_probe(&resp_buf[..n], &probe_key),
            Some((PROBE_PONG, nonce))
        );
        assert_eq!(unwrap_v4_mapped(from_raw), mock_peer_addr);

        // Promote winning aux socket into MuxHandle and verify subsequent probes route through MuxUdpSocket!
        let promoted_addr = mux_handle.promote_socket(aux).unwrap();
        assert_eq!(promoted_addr.port(), aux_port);
        assert_eq!(mux_handle.local_addr().port(), aux_port);

        // Send a fresh probe directly to the promoted port and confirm MuxUdpSocket demuxes it to probe_rx!
        let sender = UdpSocket::bind("127.0.0.1:0").await.unwrap();
        let probe2 = build_probe(PROBE_PING, [9u8; 8], &probe_key);
        sender
            .send_to(
                &probe2,
                SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), aux_port),
            )
            .await
            .unwrap();

        let demuxed = tokio::time::timeout(Duration::from_secs(2), channels.probe_rx.recv())
            .await
            .unwrap()
            .unwrap();
        assert_eq!(
            verify_probe(&demuxed.data, &probe_key),
            Some((PROBE_PING, [9u8; 8]))
        );

        let _ = peer_task.await;
        drop(endpoint);
    }

    #[tokio::test]
    async fn relay_assist_prefers_direct_p2p_when_reachable() {
        use crate::mux::bind_mux_socket;
        let (mux_sock, mux_handle, mut channels) = bind_mux_socket(0).unwrap();
        let _endpoint = quinn::Endpoint::new_with_abstract_socket(
            quinn::EndpointConfig::default(),
            None,
            Arc::new(mux_sock),
            Arc::new(quinn::TokioRuntime),
        )
        .unwrap();

        let peer = UdpSocket::bind("127.0.0.1:0").await.unwrap();
        let peer_addr = peer.local_addr().unwrap();
        let probe_key = [0x5Au8; 32];
        let responder = tokio::spawn(async move {
            let mut buf = [0u8; 128];
            if let Ok((n, from)) = peer.recv_from(&mut buf).await {
                if let Some((PROBE_PING, nonce)) = verify_probe(&buf[..n], &probe_key) {
                    let pong = build_probe(PROBE_PONG, nonce, &probe_key);
                    let _ = peer.send_to(&pong, from).await;
                }
            }
        });

        let cands = vec![Candidate {
            kind: CandidateKind::LanV4 as i32,
            addr: peer_addr.to_string(),
            priority: 1000,
        }];
        let relay_grant = RelayGrant {
            relay_udp_addr: "127.0.0.1:19999".to_string(),
            relay_tls_addr: String::new(),
            session_token: vec![0x11; 16],
            expires_at_unix: 0,
            ..Default::default()
        };
        let won = race_free_first_with_assist(
            &mux_handle,
            &mut channels.probe_rx,
            probe_key,
            &cands,
            Some(&relay_grant),
            false,
            true,
            Duration::from_millis(800),
            NatType::Unknown,
        )
        .await
        .expect("relay_assist must win direct P2P when reachable");
        assert_eq!(won.route, RouteKind::LanDirect);
        assert!(!won.route.is_relay());
        let _ = responder.await;
    }

    #[tokio::test]
    async fn relay_assist_falls_back_to_pure_relay_when_p2p_blocked() {
        use crate::mux::bind_mux_socket;
        let (mux_sock, mux_handle, mut channels) = bind_mux_socket(0).unwrap();
        let _endpoint = quinn::Endpoint::new_with_abstract_socket(
            quinn::EndpointConfig::default(),
            None,
            Arc::new(mux_sock),
            Arc::new(quinn::TokioRuntime),
        )
        .unwrap();

        // Bind a dead socket that never responds to probes (simulating blocked P2P)
        let silent_peer = UdpSocket::bind("127.0.0.1:0").await.unwrap();
        let relay_sock = UdpSocket::bind("127.0.0.1:0").await.unwrap();
        let probe_key = [0x7Bu8; 32];

        let cands = vec![Candidate {
            kind: CandidateKind::LanV4 as i32,
            addr: silent_peer.local_addr().unwrap().to_string(),
            priority: 1000,
        }];
        let relay_grant = RelayGrant {
            relay_udp_addr: relay_sock.local_addr().unwrap().to_string(),
            relay_tls_addr: String::new(),
            session_token: vec![0x22; 16],
            expires_at_unix: 0,
            ..Default::default()
        };
        // Feed REAL unreachable P2P candidate so `relay_assist` genuinely attempts hole-punching
        // across the grace window before falling back cleanly to pure Relay!
        let won = race_free_first_with_assist(
            &mux_handle,
            &mut channels.probe_rx,
            probe_key,
            &cands,
            Some(&relay_grant),
            false,
            true,
            Duration::from_millis(220),
            NatType::Unknown,
        )
        .await
        .expect("relay_assist must fall back cleanly to pure Relay when P2P is impossible");
        assert_eq!(won.route, RouteKind::RelayBackup);
        assert!(won.route.is_relay());
        assert_eq!(won.route.label(), "中转通道");
        drop(silent_peer);
    }

    #[tokio::test]
    async fn resolve_relay_addr_handles_ip_hostname_and_rejects_invalid() {
        assert_eq!(
            resolve_relay_addr("127.0.0.1:3479").await,
            Some("127.0.0.1:3479".parse().unwrap())
        );
        let lh = resolve_relay_addr("localhost:3479").await;
        assert!(lh.is_some(), "localhost:3479 must resolve via DNS");
        assert_eq!(lh.unwrap().port(), 3479);
        assert_eq!(resolve_relay_addr("").await, None);
        assert_eq!(resolve_relay_addr("0.0.0.0:3479").await, None);
        assert_eq!(resolve_relay_addr("127.0.0.1:0").await, None);
        assert_eq!(select_best_relay_addr(&[]), None);
        let v4: SocketAddr = "8.156.41.13:3479".parse().unwrap();
        let v6: SocketAddr = "[2408:4001::1]:3479".parse().unwrap();
        assert_eq!(select_best_relay_addr(&[v4]), Some(v4));
        assert_eq!(select_best_relay_addr(&[v6]), Some(v6));
        assert!(matches!(select_best_relay_addr(&[v4, v6]), Some(a) if a == v4 || a == v6));
    }

    #[tokio::test]
    async fn force_relay_falls_back_to_ws_relay_when_udp_addr_invalid() {
        use crate::mux::bind_mux_socket;
        let (mux_sock, mux_handle, mut channels) = bind_mux_socket(0).unwrap();
        let _endpoint = quinn::Endpoint::new_with_abstract_socket(
            quinn::EndpointConfig::default(),
            None,
            Arc::new(mux_sock),
            Arc::new(quinn::TokioRuntime),
        )
        .unwrap();

        let (ws_tx, _ws_rx) = mpsc::channel::<Vec<u8>>(8);
        mux_handle.set_ws_relay(Some(crate::mux::WsRelayRoute {
            sig_tx: crate::signaling::SignalSender::from_channel(ws_tx),
            session_id_16: [0x11; 16],
            virtual_peer: RELAY_VIRTUAL_PEER_V4,
        }));

        let bad_grant = RelayGrant {
            relay_udp_addr: ":3479".to_string(),
            relay_tls_addr: String::new(),
            session_token: vec![0x33; 16],
            expires_at_unix: 0,
            ..Default::default()
        };
        let won = race_free_first_with_assist(
            &mux_handle,
            &mut channels.probe_rx,
            [0x5Au8; 32],
            &[],
            Some(&bad_grant),
            true,
            false,
            Duration::from_millis(100),
            NatType::Unknown,
        )
        .await
        .expect("force_relay must gracefully fall back to WS Relay when relay_udp_addr is invalid");
        assert_eq!(won.route, RouteKind::RelayBackup);
        assert!(mux_handle.has_ws_relay());
    }

    #[tokio::test]
    async fn disallow_pure_relay_blocks_force_relay_and_fallback_with_maintenance_msg() {
        use crate::mux::bind_mux_socket;
        let (mux_sock, mux_handle, mut channels) = bind_mux_socket(0).unwrap();
        let _endpoint = quinn::Endpoint::new_with_abstract_socket(
            quinn::EndpointConfig::default(),
            None,
            Arc::new(mux_sock),
            Arc::new(quinn::TokioRuntime),
        )
        .unwrap();

        let (ws_tx, _ws_rx) = mpsc::channel::<Vec<u8>>(8);
        mux_handle.set_ws_relay(Some(crate::mux::WsRelayRoute {
            sig_tx: crate::signaling::SignalSender::from_channel(ws_tx),
            session_id_16: [0x22; 16],
            virtual_peer: RELAY_VIRTUAL_PEER_V4,
        }));

        let err_force = race_free_first_with_policy(
            &mux_handle,
            &mut channels.probe_rx,
            [0x6Bu8; 32],
            &[],
            None,
            true,
            false,
            false,
            Duration::from_millis(80),
            NatType::Unknown,
        )
        .await
        .expect_err("force_relay must be rejected when allow_pure_relay == false");
        let s_force = err_force.to_string();
        assert!(s_force.contains("维护中"));
        assert!(!s_force.contains("管理员"));

        // With relay_assist == true and allow_pure_relay == false, P2P assist attempts punching
        // but must NOT fall back to pure server relay when P2P cannot complete.
        let unreachable_p2p = vec![Candidate::new(
            CandidateKind::SrflxV4,
            "192.0.2.99:54321",
        )];
        let err_assist = race_free_first_with_policy(
            &mux_handle,
            &mut channels.probe_rx,
            [0x6Bu8; 32],
            &unreachable_p2p,
            None,
            false,
            true,
            false,
            Duration::from_millis(120),
            NatType::Symmetric { stride: Some(1) },
        )
        .await
        .expect_err("relay_assist must not fall back to pure relay when allow_pure_relay == false");
        let s_assist = err_assist.to_string();
        assert!(s_assist.contains("直连建立失败"), "unexpected err: {s_assist}");
        assert!(!s_assist.contains("管理员"));
    }

    #[tokio::test]
    async fn trickle_candidate_arriving_late_wins_race_immediately() {
        use crate::mux::bind_mux_socket;
        let (mux_sock, mux_handle, mut channels) = bind_mux_socket(0).unwrap();
        let _endpoint = quinn::Endpoint::new_with_abstract_socket(
            quinn::EndpointConfig::default(),
            None,
            Arc::new(mux_sock),
            Arc::new(quinn::TokioRuntime),
        )
        .unwrap();

        let peer = UdpSocket::bind("127.0.0.1:0").await.unwrap();
        let peer_addr = peer.local_addr().unwrap();
        let probe_key = [0x99u8; 32];
        let responder = tokio::spawn(async move {
            let mut buf = [0u8; 128];
            if let Ok((n, from)) = peer.recv_from(&mut buf).await {
                if let Some((PROBE_PING, nonce)) = verify_probe(&buf[..n], &probe_key) {
                    let pong = build_probe(PROBE_PONG, nonce, &probe_key);
                    let _ = peer.send_to(&pong, from).await;
                }
            }
        });

        let (trickle_tx, trickle_rx) = mpsc::channel::<TrickleUpdate>(4);
        tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(40)).await;
            let _ = trickle_tx
                .send(TrickleUpdate {
                    candidates: vec![Candidate::new(CandidateKind::LanV4, peer_addr.to_string())],
                    nat_hint: Some(NatType::Cone),
                    end_of_candidates: true,
                    port_mapping: None,
                })
                .await;
        });

        let seen = Arc::new(std::sync::Mutex::new(Vec::new()));
        let won = race_free_first_with_trickle(
            &mux_handle,
            &mut channels.probe_rx,
            probe_key,
            &[],
            Some(trickle_rx),
            Some(seen.clone()),
            None,
            false,
            false,
            false,
            Duration::from_secs(2),
            Arc::new(std::sync::atomic::AtomicU32::new(NatType::Cone.to_hint())),
        )
        .await
        .expect("late-trickled candidate should win P2P race");
        assert_eq!(won.route, RouteKind::LanDirect);
        assert_eq!(won.peer_addr, peer_addr);
        assert!(seen.lock().unwrap().contains(&peer_addr));
        let _ = responder.await;
    }

    #[test]
    fn stun_scoreboard_ranks_fastest_healthy_servers_first() {
        let slow: SocketAddr = "198.51.100.1:3478".parse().unwrap();
        let fast: SocketAddr = "198.51.100.2:3478".parse().unwrap();
        let dead: SocketAddr = "198.51.100.3:3478".parse().unwrap();
        record_stun_rtt(slow, 180.0);
        record_stun_rtt(fast, 18.0);
        record_stun_timeout(dead);
        let ranked = rank_stun_servers(&[dead, slow, fast]);
        assert_eq!(ranked, vec![fast, slow, dead]);
    }

    #[test]
    fn classify_route_public_ipv6_never_mislabeled_as_ipv4_p2p() {
        let pub_v6: SocketAddr = "[2408:846a:9810:3370:1ca2:9a91:2c02:ed63]:52311"
            .parse()
            .unwrap();
        assert_eq!(
            classify_route(CandidateKind::SrflxV4, pub_v6),
            RouteKind::Ipv6Direct
        );
        assert_eq!(
            classify_route(CandidateKind::UpnpV4, pub_v6),
            RouteKind::Ipv6Direct
        );
        let link_local_v6: SocketAddr = "[fe80::1]:52311".parse().unwrap();
        assert_eq!(
            classify_route(CandidateKind::PublicV6, link_local_v6),
            RouteKind::LanDirect
        );
    }

    #[test]
    fn dual_port_same_ip_stun_detects_symmetric_nat_stride_immediately() {
        let local_ips = vec![IpAddr::V4(Ipv4Addr::new(192, 168, 1, 50))];
        let obs = vec![
            StunObservation {
                server: "8.156.41.13:3478".parse().unwrap(),
                mapped: "120.230.10.5:41000".parse().unwrap(),
                rtt_ms: 18.0,
            },
            StunObservation {
                server: "8.156.41.13:3480".parse().unwrap(),
                mapped: "120.230.10.5:41002".parse().unwrap(),
                rtt_ms: 19.0,
            },
        ];
        assert_eq!(
            classify_nat_type(&local_ips, &obs),
            NatType::Symmetric { stride: Some(2) }
        );
    }

    #[test]
    fn classify_path_hotspot_never_chokes_ipv6_direct_or_wifi_lan() {
        let pub_v6: SocketAddr = "[2408:846a:9810::1]:52311".parse().unwrap();
        let wifi_lan: SocketAddr = "192.168.1.50:52311".parse().unwrap();
        let iphone_usb: SocketAddr = "172.20.10.2:52311".parse().unwrap();
        let pub_v4: SocketAddr = "120.230.10.5:41000".parse().unwrap();
        // USB-tethered iPhone present on PC (`local_hotspot = true`) must NOT choke IPv6 Direct or Wi-Fi LAN
        assert!(!classify_path_hotspot(RouteKind::Ipv6Direct, pub_v6, true, true, false));
        assert!(!classify_path_hotspot(RouteKind::LanDirect, wifi_lan, true, false, false));
        assert!(classify_path_hotspot(RouteKind::LanDirect, iphone_usb, true, false, false));
        // Broadband dual-stack PC (`local_no_v6 = false`) talking over IPv4 P2P isn't a phone hotspot
        assert!(!classify_path_hotspot(RouteKind::Ipv4P2p, pub_v4, true, false, false));
        // Remote peer on phone hotspot subnet over IPv4 P2P IS a hotspot link
        assert!(classify_path_hotspot(RouteKind::Ipv4P2p, pub_v4, false, true, false));
        // Xiaomi 14 randomized `10.48.249.x` hotspot matches `/24` on LanDirect without affecting 192.168.1.x
        let xiaomi_hs_local: std::net::Ipv4Addr = "10.48.249.24".parse().unwrap();
        let xiaomi_hs_peer: SocketAddr = "10.48.249.124:61008".parse().unwrap();
        assert!(classify_path_hotspot_with_ip(
            RouteKind::LanDirect,
            xiaomi_hs_peer,
            Some(xiaomi_hs_local),
            true,
            false,
            false,
        ));
        assert!(!classify_path_hotspot_with_ip(
            RouteKind::LanDirect,
            wifi_lan,
            Some(xiaomi_hs_local),
            true,
            false,
            false,
        ));
    }

    struct ConnectorEnvGuard {
        key: &'static str,
        prev: Option<std::ffi::OsString>,
    }

    impl ConnectorEnvGuard {
        fn set(key: &'static str, val: Option<&str>) -> Self {
            let prev = std::env::var_os(key);
            match val {
                Some(v) => std::env::set_var(key, v),
                None => std::env::remove_var(key),
            }
            Self { key, prev }
        }
    }

    impl Drop for ConnectorEnvGuard {
        fn drop(&mut self) {
            match &self.prev {
                Some(v) => std::env::set_var(self.key, v),
                None => std::env::remove_var(self.key),
            }
        }
    }

    fn spawn_loopback_masque_server() -> (
        SocketAddr, MasqueRelayPin, Arc<std::sync::atomic::AtomicUsize>, tokio::task::JoinHandle<()>,
    ) {
        use crate::masque_relay::{
            decode_connect_udp_request_headers, decode_qpack_headers,
            encode_connect_udp_response_frame, encode_h3_control_stream_init, masque_endpoint_config,
            masque_server_config_self_signed_with_pin, process_peer_uni_stream, read_h3_frame,
            H3_FRAME_HEADERS,
        };
        let (server_cfg, pin) = masque_server_config_self_signed_with_pin().unwrap();
        let receipts = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let std_srv = std::net::UdpSocket::bind("127.0.0.1:0").unwrap();
        std_srv.set_nonblocking(true).unwrap();
        let addr = std_srv.local_addr().unwrap();
        let runtime = quinn::default_runtime().unwrap();
        let ep = quinn::Endpoint::new(
            masque_endpoint_config(),
            Some(server_cfg),
            std_srv,
            runtime,
        )
        .unwrap();
        let task_receipts = receipts.clone();
        let task = tokio::spawn(async move {
            while let Some(inc) = ep.accept().await {
                let conn_receipts = task_receipts.clone();
                tokio::spawn(async move {
                    let Ok(conn) = inc.await else { return };
                    let Ok(mut srv_ctrl) = conn.open_uni().await else { return };
                    let _ = srv_ctrl.write_all(&encode_h3_control_stream_init()).await;
                    if let Ok(cli_uni) = conn.accept_uni().await {
                        let (tx, _rx) = tokio::sync::oneshot::channel();
                        let slot = Arc::new(std::sync::Mutex::new(Some(tx)));
                        tokio::spawn(process_peer_uni_stream(cli_uni, Some(slot)));
                    }
                    let Ok((mut req_send, mut req_recv)) = conn.accept_bi().await else { return };
                    if let Ok(Some(frame)) = read_h3_frame(&mut req_recv, 64 * 1024).await {
                        if frame.frame_type == H3_FRAME_HEADERS {
                            if let Ok(hdrs) = decode_qpack_headers(&frame.payload) {
                                if decode_connect_udp_request_headers(&hdrs).is_ok() {
                                    conn_receipts.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                                }
                            }
                        }
                    }
                    let _ = req_send
                        .write_all(&encode_connect_udp_response_frame(200).unwrap())
                        .await;
                    let _ = tokio::time::timeout(Duration::from_secs(3), conn.closed()).await;
                    drop((srv_ctrl, req_send, req_recv));
                });
            }
        });
        (addr, pin, receipts, task)
    }

    async fn spawn_loopback_ws_server() -> (String, tokio::task::JoinHandle<()>) {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let task = tokio::spawn(async move {
            while let Ok((tcp, _)) = listener.accept().await {
                tokio::spawn(async move {
                    let Ok(_ws) = tokio_tungstenite::accept_async(tcp).await else { return };
                    tokio::time::sleep(Duration::from_secs(3)).await;
                });
            }
        });
        (format!("ws://{addr}/ws-relay?sid=0123456789abcdef&exp=9999999999&sig=00"), task)
    }

    #[test]
    fn masque_grant_legacy_json_defaults_absent_pin_without_changing_token() {
        let mut current=RelayGrant{relay_masque_addr:"127.0.0.1:443".into(),session_token:vec![9;16],
            expires_at_unix:12345,relay_masque_pin_version:1,relay_masque_pin:vec![7;32],..Default::default()};
        let mut json=serde_json::to_value(&current).unwrap();
        json.as_object_mut().unwrap().remove("relay_masque_pin_version");
        json.as_object_mut().unwrap().remove("relay_masque_pin");
        let old:RelayGrant=serde_json::from_value(json).unwrap();
        current.relay_masque_pin_version=0;
        current.relay_masque_pin.clear();
        assert_eq!(old,current);
    }

    #[test]
    fn masque_grant_pin_validation_is_fail_closed_for_untrusted_expired_and_bad_version() {
        let mut grant = RelayGrant {
            relay_masque_addr: "127.0.0.1:443".into(),
            session_token: vec![3;16],
            expires_at_unix: 1001,
            ..Default::default()
        };
        // Exact old-grant representation: strict WebPKI, not permit-all.
        assert_eq!(masque_grant_pin_at(&grant,true,1000).unwrap(),None);
        assert!(masque_grant_pin_at(&grant,false,1000).is_err());
        assert!(masque_grant_pin_at(&grant,true,1001).is_err());
        grant.relay_masque_pin_version=1;
        grant.relay_masque_pin=vec![1;32];
        assert_eq!(masque_grant_pin_at(&grant,true,1000).unwrap(),Some(MasqueRelayPin::Ed25519([1;32])));
        grant.relay_masque_pin.pop();
        assert!(masque_grant_pin_at(&grant,true,1000).is_err());
        grant.relay_masque_pin=vec![1;32];
        grant.relay_masque_pin_version=99;
        assert!(masque_grant_pin_at(&grant,true,1000).is_err());
        grant.relay_masque_pin_version=0;
        assert!(masque_grant_pin_at(&grant,true,1000).is_err());
        grant.relay_masque_pin_version=1;
        grant.assist_only=true;
        assert!(masque_grant_pin_at(&grant,true,1000).is_err());
    }

    #[tokio::test]
    async fn masque_grant_bad_trust_sends_no_connect_token_and_preserves_permitted_backup() {
        let _env_lock = crate::ENV_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let _env = ConnectorEnvGuard::set("QLINK_RELAY_MODE", None);
        let (addr,pin,receipts,masque_srv)=spawn_loopback_masque_server();
        let (ws_url,ws_srv)=spawn_loopback_ws_server().await;
        let (_sock,mux,_channels)=crate::mux::bind_mux_socket(0).unwrap();
        let (version,bytes)=pin.to_grant_fields();
        let mut grant=RelayGrant{
            relay_masque_addr:addr.to_string(),
            relay_tls_addr:ws_url,
            session_token:vec![7;16],
            expires_at_unix:u64::MAX,
            ..Default::default()
        };
        let sid=Some([0x42;16]);
        let bad_old=prepare_relay_race(&mux,Some(&grant),sid,'v',true,true).await;
        assert!(bad_old.masque.is_none(),"old self-signed with no pin is not trusted by WebPKI");
        assert!(bad_old.cf_ws.is_some(),"permitted independent WS fallback remains");
        drop(bad_old);
        assert_eq!(receipts.load(std::sync::atomic::Ordering::Relaxed),0);
        grant.relay_masque_pin_version=version;
        grant.relay_masque_pin=bytes.clone();
        let untrusted=prepare_relay_race(&mux,Some(&grant),sid,'v',true,false).await;
        assert!(untrusted.masque.is_none());
        drop(untrusted);
        assert_eq!(receipts.load(std::sync::atomic::Ordering::Relaxed),0);
        grant.expires_at_unix=0;
        let expired=prepare_relay_race(&mux,Some(&grant),sid,'v',true,true).await;
        assert!(expired.masque.is_none());
        drop(expired);
        assert_eq!(receipts.load(std::sync::atomic::Ordering::Relaxed),0);
        grant.expires_at_unix=u64::MAX;
        grant.relay_masque_pin=bytes.clone();
        grant.relay_masque_pin[0]^=1;
        let wrong=prepare_relay_race(&mux,Some(&grant),sid,'v',true,true).await;
        assert!(wrong.masque.is_none());
        assert!(wrong.cf_ws.is_some());
        drop(wrong);
        assert_eq!(receipts.load(std::sync::atomic::Ordering::Relaxed),0,"bad trust must never transmit CONNECT bearer token");
        grant.relay_masque_pin=bytes;
        grant.relay_tls_addr.clear();
        let valid=prepare_relay_race(&mux,Some(&grant),sid,'v',true,true).await;
        assert!(valid.masque.is_some(),"the exact listener pin must preserve legitimate MASQUE connection");
        assert_eq!(receipts.load(std::sync::atomic::Ordering::Relaxed),1);
        drop(valid);
        masque_srv.abort();
        ws_srv.abort();
    }

    #[tokio::test]
    async fn connector_500ms_race_masque_wins_and_falls_back_to_ws_and_honors_kill_switches() {
        let _env_lock = crate::ENV_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let _env = ConnectorEnvGuard::set("QLINK_RELAY_MODE", None);

        use crate::mux::bind_mux_socket;

        let (masque_addr, masque_pin, _receipts, masque_srv) = spawn_loopback_masque_server();
        let (pin_version, pin_bytes) = masque_pin.to_grant_fields();
        let (ws_url, ws_srv) = spawn_loopback_ws_server().await;
        let dead_udp = UdpSocket::bind("127.0.0.1:0").await.unwrap();
        let sid16 = [0x42u8; 16];

        // 1) Auto mode: live MASQUE + live CF WS -> MASQUE wins <= 500ms and clears relay_route
        {
            let (mux_sock, mux, mut ch) = bind_mux_socket(0).unwrap();
            let _ep = quinn::Endpoint::new_with_abstract_socket(
                quinn::EndpointConfig::default(),
                None,
                Arc::new(mux_sock),
                Arc::new(quinn::TokioRuntime),
            )
            .unwrap();
            let grant = RelayGrant {
                relay_udp_addr: dead_udp.local_addr().unwrap().to_string(),
                relay_tls_addr: ws_url.clone(),
                relay_masque_addr: masque_addr.to_string(),
                session_token: vec![0x55; 16],
                expires_at_unix: u64::MAX,
                relay_masque_pin_version: pin_version,
                relay_masque_pin: pin_bytes.clone(),
                ..Default::default()
            };
            let prep = prepare_relay_race(&mux, Some(&grant), Some(sid16), 'v', true, true).await;
            assert_eq!(prep.mode, RelayMode::Auto);
            assert!(prep.masque.is_some());
            assert!(mux.has_masque_relay());
            let won = race_free_first_with_assist(
                &mux,
                &mut ch.probe_rx,
                [0x11; 32],
                &[],
                Some(&grant),
                true,
                false,
                Duration::from_millis(50),
                NatType::Unknown,
            )
            .await
            .unwrap();
            assert_eq!(won.route, RouteKind::RelayBackup);
            assert!(mux.has_masque_relay());
            assert!(mux.relay_route().is_none());
        }

        // 2) Auto mode with blocked MASQUE port (silent UDP socket): 500ms timeout falls back seamlessly to WS
        {
            let blocked_masque = UdpSocket::bind("127.0.0.1:0").await.unwrap();
            let (mux_sock, mux, mut ch) = bind_mux_socket(0).unwrap();
            let _ep = quinn::Endpoint::new_with_abstract_socket(
                quinn::EndpointConfig::default(),
                None,
                Arc::new(mux_sock),
                Arc::new(quinn::TokioRuntime),
            )
            .unwrap();
            let grant = RelayGrant {
                relay_udp_addr: dead_udp.local_addr().unwrap().to_string(),
                relay_tls_addr: ws_url.clone(),
                relay_masque_addr: blocked_masque.local_addr().unwrap().to_string(),
                session_token: vec![0x66; 16],
                expires_at_unix: u64::MAX,
                relay_masque_pin_version: pin_version,
                relay_masque_pin: pin_bytes.clone(),
                ..Default::default()
            };
            let t0 = Instant::now();
            let prep = prepare_relay_race(&mux, Some(&grant), Some(sid16), 'v', true, true).await;
            let elapsed = t0.elapsed();
            assert!(
                elapsed >= Duration::from_millis(450) && elapsed < Duration::from_millis(1200),
                "expected ~500ms MASQUE timeout + parallel WS finish, got {elapsed:?}"
            );
            assert!(prep.masque.is_none());
            assert!(prep.cf_ws.is_some());
            assert!(!mux.has_masque_relay());
            assert!(mux.has_ws_relay());
            let won = race_free_first_with_assist(
                &mux,
                &mut ch.probe_rx,
                [0x11; 32],
                &[],
                Some(&grant),
                true,
                false,
                Duration::from_millis(50),
                NatType::Unknown,
            )
            .await
            .unwrap();
            assert_eq!(won.route, RouteKind::RelayBackup);
            assert!(mux.has_ws_relay());
            assert!(mux.relay_route().is_none());
        }

        // 3) Real-time Kill-Switch: QLINK_RELAY_MODE=ws_only skips MASQUE & 0x03 UDP
        {
            let _g = ConnectorEnvGuard::set("QLINK_RELAY_MODE", Some("ws_only"));
            let (mux_sock, mux, mut ch) = bind_mux_socket(0).unwrap();
            let _ep = quinn::Endpoint::new_with_abstract_socket(
                quinn::EndpointConfig::default(),
                None,
                Arc::new(mux_sock),
                Arc::new(quinn::TokioRuntime),
            )
            .unwrap();
            let grant = RelayGrant {
                relay_udp_addr: dead_udp.local_addr().unwrap().to_string(),
                relay_tls_addr: ws_url.clone(),
                relay_masque_addr: masque_addr.to_string(),
                session_token: vec![0x77; 16],
                expires_at_unix: u64::MAX,
                relay_masque_pin_version: pin_version,
                relay_masque_pin: pin_bytes.clone(),
                ..Default::default()
            };
            let prep = prepare_relay_race(&mux, Some(&grant), Some(sid16), 'v', true, true).await;
            assert_eq!(prep.mode, RelayMode::WsOnly);
            assert!(prep.masque.is_none());
            assert!(prep.cf_ws.is_some());
            assert!(!mux.has_masque_relay());
            let won = race_free_first_with_assist(
                &mux,
                &mut ch.probe_rx,
                [0x11; 32],
                &[],
                Some(&grant),
                true,
                false,
                Duration::from_millis(50),
                NatType::Unknown,
            )
            .await
            .unwrap();
            assert_eq!(won.route, RouteKind::RelayBackup);
            assert!(mux.has_ws_relay());
            assert!(mux.relay_route().is_none());
        }

        // 4) Real-time Kill-Switch: QLINK_RELAY_MODE=udp_legacy skips MASQUE & prefer_cf_ws, picks 0x03 UDP
        {
            let _g = ConnectorEnvGuard::set("QLINK_RELAY_MODE", Some("udp_legacy"));
            let (mux_sock, mux, mut ch) = bind_mux_socket(0).unwrap();
            let _ep = quinn::Endpoint::new_with_abstract_socket(
                quinn::EndpointConfig::default(),
                None,
                Arc::new(mux_sock),
                Arc::new(quinn::TokioRuntime),
            )
            .unwrap();
            let grant = RelayGrant {
                relay_udp_addr: dead_udp.local_addr().unwrap().to_string(),
                relay_tls_addr: ws_url,
                relay_masque_addr: masque_addr.to_string(),
                session_token: vec![0x88; 16],
                expires_at_unix: u64::MAX,
                relay_masque_pin_version: pin_version,
                relay_masque_pin: pin_bytes.clone(),
                ..Default::default()
            };
            let prep = prepare_relay_race(&mux, Some(&grant), Some(sid16), 'v', true, true).await;
            assert_eq!(prep.mode, RelayMode::UdpLegacy);
            assert!(prep.masque.is_none());
            assert!(!mux.has_masque_relay());
            let won = race_free_first_with_assist(
                &mux,
                &mut ch.probe_rx,
                [0x11; 32],
                &[],
                Some(&grant),
                true,
                false,
                Duration::from_millis(50),
                NatType::Unknown,
            )
            .await
            .unwrap();
            assert_eq!(won.route, RouteKind::RelayBackup);
            assert!(mux.relay_route().is_some());
            assert!(!mux.has_masque_relay());
        }

        masque_srv.abort();
        ws_srv.abort();
    }

    #[test]
    fn is_sane_probe_target_rejects_unscoped_fe80_and_allows_scoped_fe80() {
        assert!(!is_sane_probe_target(&"[fe80::1]:44330".parse().unwrap()));
        assert!(is_sane_probe_target(&"[fe80::1%12]:44330".parse().unwrap()));
        assert!(is_sane_probe_target(&"[240e:390::1]:44330".parse().unwrap()));
    }

    #[tokio::test]
    async fn resolve_stun_pool_includes_ipv6_without_starving_behind_slow_ipv4() {
        let extra = [
            "nonexistent-v4-timeout.invalid:3478",
            "111.206.174.2:3478",
            "[2606:4700:49::]:3478",
        ];
        let pool = resolve_stun_pool(None, &extra).await;
        assert!(
            pool.contains(&"111.206.174.2:3478".parse().unwrap()),
            "pool missing IPv4 literal: {pool:?}"
        );
        assert!(
            pool.contains(&"[2606:4700:49::]:3478".parse().unwrap()),
            "pool missing IPv6 literal: {pool:?}"
        );
        assert!(
            DEFAULT_PUBLIC_STUN_HOSTS.iter().any(|h| h.starts_with('[')),
            "DEFAULT_PUBLIC_STUN_HOSTS must include redundant IPv6 literal"
        );
    }

    #[tokio::test]
    async fn trickle_ipv6_candidate_emits_immediate_probe_burst_and_wins_before_stage2() {
        use crate::mux::bind_mux_socket;
        let (mux_sock, mux_handle, mut channels) = bind_mux_socket(0).unwrap();
        let _endpoint = quinn::Endpoint::new_with_abstract_socket(
            quinn::EndpointConfig::default(),
            None,
            Arc::new(mux_sock),
            Arc::new(quinn::TokioRuntime),
        )
        .unwrap();

        // Bind IPv6 loopback peer; drop the 1st probe to verify immediate follow-up burst wins!
        let Ok(peer) = UdpSocket::bind("[::1]:0").await else {
            return;
        };
        let peer_addr = peer.local_addr().unwrap();
        let probe_key = [0x6Eu8; 32];
        let (pings_tx, mut pings_rx) = mpsc::channel::<usize>(8);
        let responder = tokio::spawn(async move {
            let mut buf = [0u8; 128];
            let mut count = 0usize;
            while let Ok((n, from)) = peer.recv_from(&mut buf).await {
                if let Some((PROBE_PING, nonce)) = verify_probe(&buf[..n], &probe_key) {
                    count += 1;
                    let _ = pings_tx.send(count).await;
                    if count >= 2 {
                        let pong = build_probe(PROBE_PONG, nonce, &probe_key);
                        let _ = peer.send_to(&pong, from).await;
                        break;
                    }
                }
            }
        });

        let (trickle_tx, trickle_rx) = mpsc::channel::<TrickleUpdate>(4);
        tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(20)).await;
            let _ = trickle_tx
                .send(TrickleUpdate {
                    candidates: vec![Candidate::new(
                        CandidateKind::PublicV6,
                        peer_addr.to_string(),
                    )],
                    nat_hint: None,
                    end_of_candidates: true,
                    port_mapping: None,
                })
                .await;
        });

        let t0 = Instant::now();
        let won = race_free_first_with_trickle(
            &mux_handle,
            &mut channels.probe_rx,
            probe_key,
            &[],
            Some(trickle_rx),
            None,
            None,
            false,
            true,
            false,
            Duration::from_secs(2),
            Arc::new(std::sync::atomic::AtomicU32::new(NatType::Cone.to_hint())),
        )
        .await
        .expect("trickled IPv6 candidate should win quickly via immediate spaced burst");
        let elapsed = t0.elapsed();
        assert_eq!(won.peer_addr, peer_addr);
        assert!(
            elapsed < Duration::from_millis(350),
            "trickled IPv6 burst should win before 380ms Stage 2, took {elapsed:?}"
        );
        assert!(pings_rx.recv().await.is_some());
        assert!(pings_rx.recv().await.is_some());
        let _ = responder.await;
    }

    #[test]
    fn padded_1200b_probe_roundtrips_and_rejects_bad_lengths_and_tampering() {
        let key = [0x42u8; 32];
        let nonce = [1, 2, 3, 4, 5, 6, 7, 8];
        let padded = build_padded_probe(PROBE_PING, nonce, &key);
        assert_eq!(padded.len(), PROBE_MTU_LEN);
        assert!(is_mtu_safe_probe(&padded));
        assert_eq!(verify_probe(&padded, &key), Some((PROBE_PING, nonce)));

        let compact = build_probe(PROBE_PONG, nonce, &key);
        assert!(!is_mtu_safe_probe(&compact));
        assert_eq!(verify_probe(&compact, &key), Some((PROBE_PONG, nonce)));

        // Intermediate unpadded sizes (e.g. 45B or 512B) must be rejected.
        assert_eq!(verify_probe(&padded[..45], &key), None);
        assert_eq!(verify_probe(&padded[..512], &key), None);

        // MAC tampering must fail verification.
        let mut tampered = padded;
        tampered[15] ^= 0xFF;
        assert_eq!(verify_probe(&tampered, &key), None);
    }

    #[tokio::test]
    async fn mtu_blackholed_fast_candidate_loses_to_1200b_verified_candidate() {
        use crate::mux::bind_mux_socket;
        let (mux_sock, mux_handle, mut channels) = bind_mux_socket(0).unwrap();
        let _endpoint = quinn::Endpoint::new_with_abstract_socket(
            quinn::EndpointConfig::default(),
            None,
            Arc::new(mux_sock),
            Arc::new(quinn::TokioRuntime),
        )
        .unwrap();

        let probe_key = [0x7Du8; 32];

        // Candidate A: simulates Mihomo TUN / broken virtual NIC — replies immediately to 26B probes
        // but silently drops every >=1200B RFC 9000 packet!
        let blackhole_peer = UdpSocket::bind("127.0.0.1:0").await.unwrap();
        let blackhole_addr = blackhole_peer.local_addr().unwrap();
        let blackhole_task = tokio::spawn(async move {
            let mut buf = [0u8; 2048];
            while let Ok((n, from)) = blackhole_peer.recv_from(&mut buf).await {
                if n >= PROBE_MTU_LEN {
                    continue; // MTU blackhole drops 1200B packet!
                }
                if let Some((PROBE_PING, nonce)) = verify_probe(&buf[..n], &probe_key) {
                    let pong = build_probe(PROBE_PONG, nonce, &probe_key);
                    let _ = blackhole_peer.send_to(&pong, from).await;
                }
            }
        });

        // Candidate B: real physical NIC — slightly slower (25ms), supports full 1200B RFC 9000 round-trip!
        let healthy_peer = UdpSocket::bind("127.0.0.1:0").await.unwrap();
        let healthy_addr = healthy_peer.local_addr().unwrap();
        let healthy_task = tokio::spawn(async move {
            let mut buf = [0u8; 2048];
            while let Ok((n, from)) = healthy_peer.recv_from(&mut buf).await {
                if let Some((PROBE_PING, nonce)) = verify_probe(&buf[..n], &probe_key) {
                    tokio::time::sleep(Duration::from_millis(25)).await;
                    if is_mtu_safe_probe(&buf[..n]) {
                        let pong = build_padded_probe(PROBE_PONG, nonce, &probe_key);
                        let _ = healthy_peer.send_to(&pong, from).await;
                    } else {
                        let pong = build_probe(PROBE_PONG, nonce, &probe_key);
                        let _ = healthy_peer.send_to(&pong, from).await;
                    }
                }
            }
        });

        let cands = vec![
            Candidate {
                kind: CandidateKind::LanV4 as i32,
                addr: blackhole_addr.to_string(),
                priority: 1200,
            },
            Candidate {
                kind: CandidateKind::LanV4 as i32,
                addr: healthy_addr.to_string(),
                priority: 1000,
            },
        ];

        let won = race_free_first_with_policy(
            &mux_handle,
            &mut channels.probe_rx,
            probe_key,
            &cands,
            None,
            false,
            false,
            false,
            Duration::from_secs(2),
            NatType::Cone,
        )
        .await
        .expect("MTU-verified candidate must win over MTU-blackholed candidate");

        assert_eq!(
            won.peer_addr, healthy_addr,
            "1200B MTU-verified path must beat faster 26B-only MTU-blackholed path"
        );
        blackhole_task.abort();
        healthy_task.abort();
    }

    #[test]
    fn two_round_ten_attempt_schedule_and_cf_escalation_gate() {
        let sched = compute_two_round_schedule(TWO_ROUND_DEFAULT_BUDGET);
        assert_eq!(sched.round1_budget, Duration::from_millis(1200));
        assert_eq!(sched.round2_budget, Duration::from_millis(1800));
        assert_eq!(sched.phase_at(Duration::from_millis(0)), PunchPhase::Round1Direct { attempt: 1 });
        assert_eq!(sched.phase_at(Duration::from_millis(240)), PunchPhase::Round1Direct { attempt: 2 });
        assert_eq!(sched.phase_at(Duration::from_millis(1199)), PunchPhase::Round1Direct { attempt: 5 });
        assert_eq!(sched.phase_at(Duration::from_millis(1200)), PunchPhase::Round2Progressive { attempt: 6 });
        assert_eq!(sched.phase_at(Duration::from_millis(1560)), PunchPhase::Round2Progressive { attempt: 7 });
        assert_eq!(sched.phase_at(Duration::from_millis(1920)), PunchPhase::Round2Progressive { attempt: 8 });
        assert_eq!(sched.phase_at(Duration::from_millis(2280)), PunchPhase::Round2Progressive { attempt: 9 });
        assert_eq!(sched.phase_at(Duration::from_millis(2999)), PunchPhase::Round2Progressive { attempt: 10 });
        assert_eq!(sched.phase_at(Duration::from_millis(3000)), PunchPhase::Exhausted);

        assert_eq!(round2_target_ports(5), 0);
        assert_eq!(round2_target_ports(6), 64);
        assert_eq!(round2_target_ports(7), 128);
        assert_eq!(round2_target_ports(8), 256);
        assert_eq!(round2_target_ports(9), 256);
        assert_eq!(round2_target_ports(10), 256);

        // CF edge relay escalation gate: NEVER escalate prematurely before both rounds fail.
        assert!(!should_escalate_to_cf_edge_relay(false, true, false));
        assert!(should_escalate_to_cf_edge_relay(true, true, false));
        assert!(!should_escalate_to_cf_edge_relay(true, false, false));
        assert!(should_escalate_to_cf_edge_relay(false, true, true));
    }

    #[test]
    fn effective_round2_start_never_skips_attempt_6_under_trickle_settling() {
        for grace_ms in [100u64, 320, 500, 850, 900, 1100, 1500, 3000] {
            let sched = compute_two_round_schedule(Duration::from_millis(grace_ms));
            for settling in [false, true] {
                let r2_start = effective_round2_start(sched, settling);
                assert!(
                    r2_start >= sched.round1_budget,
                    "grace={grace_ms}ms settling={settling}: r2_start {r2_start:?} < round1_budget {:?}",
                    sched.round1_budget
                );
                assert_eq!(
                    sched.phase_at(r2_start),
                    PunchPhase::Round2Progressive { attempt: 6 },
                    "grace={grace_ms}ms settling={settling}: r2_start {r2_start:?} skipped Attempt 6!"
                );
                assert_eq!(round2_target_ports(6), 64);
            }
        }
    }

    #[tokio::test]
    async fn dual_switch_allow_pure_and_cf_yields_to_cf_escalation_before_aliyun_udp() {
        let (_sock, mux_handle, mut channels) = bind_mux_socket(0).unwrap();
        let probe_key = [0x42u8; 32];
        let grant = RelayGrant {
            relay_udp_addr: "127.0.0.1:3479".into(),
            relay_tls_addr: "wss://relay.example.com/ws-relay?sid=0123456789abcdef&role=v&exp=1999999999&cap=10240&sig=00".into(),
            relay_masque_addr: String::new(),
            session_token: vec![0xAB; 16],
            expires_at_unix: 1_999_999_999,
            assist_only: false,
            ..Default::default()
        };
        let unreachable_cand = vec![Candidate {
            kind: CandidateKind::LanV4 as i32,
            addr: "127.0.0.1:1".into(),
            priority: 1000,
        }];

        // Dual switches ON (`allow_pure_relay = true` + `relay_tls_addr` present, `force_relay = false`):
        // After both rounds fail with `!mux.has_ws_relay()`, MUST yield Err for CF escalation
        // instead of silently bypassing CF onto Aliyun UDP relay!
        let err = race_free_first_with_policy(
            &mux_handle,
            &mut channels.probe_rx,
            probe_key,
            &unreachable_cand,
            Some(&grant),
            false,
            false,
            true,
            Duration::from_millis(120),
            NatType::Cone,
        )
        .await
        .expect_err("dual-switch non-forced race must yield to CF escalation before Aliyun UDP");
        assert!(
            err.to_string().contains("等待边缘中转升级"),
            "unexpected error: {err}"
        );
        assert!(
            mux_handle.relay_route().is_none(),
            "Aliyun UDP relay route must NOT be armed before CF edge escalation is attempted"
        );

        // `force_relay = true` preserves direct UDP fallback when CF WS wasn't pre-dialed.
        let forced = race_free_first_with_policy(
            &mux_handle,
            &mut channels.probe_rx,
            probe_key,
            &unreachable_cand,
            Some(&grant),
            true,
            false,
            true,
            Duration::from_millis(120),
            NatType::Cone,
        )
        .await
        .expect("force_relay=true must still allow Aliyun UDP fallback when WS is not armed");
        assert_eq!(forced.route, RouteKind::RelayBackup);
        assert!(mux_handle.relay_route().is_some());
    }

    #[tokio::test]
    async fn prepare_relay_race_skips_masque_when_pure_relay_disabled_or_assist_only_while_dialing_cf_ws() {
        let _env_lock = crate::ENV_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let _env = ConnectorEnvGuard::set("QLINK_RELAY_MODE", None);

        use crate::mux::bind_mux_socket;

        let masque_sink = UdpSocket::bind("127.0.0.1:0").await.unwrap();
        let masque_addr = masque_sink.local_addr().unwrap();
        let (ws_url, ws_srv) = spawn_loopback_ws_server().await;
        let sid16 = [0x77u8; 16];

        // Case 1: allow_pure_relay == false (even if grant.assist_only == false) -> 0 MASQUE packets, CF WS dialed
        {
            let (_sock, mux, _ch) = bind_mux_socket(0).unwrap();
            let grant = RelayGrant {
                relay_udp_addr: "127.0.0.1:3479".into(),
                relay_tls_addr: ws_url.clone(),
                relay_masque_addr: masque_addr.to_string(),
                session_token: vec![0x11; 16],
                expires_at_unix: u64::MAX,
                assist_only: false,
                ..Default::default()
            };
            let prep = prepare_relay_race(&mux, Some(&grant), Some(sid16), 'v', false, true).await;
            assert!(prep.masque.is_none(), "MASQUE must not dial when allow_pure_relay == false");
            assert!(prep.cf_ws.is_some(), "CF WS must still dial when relay_tls_addr is granted");
            assert!(!mux.has_masque_relay());
            assert!(mux.has_ws_relay());
        }

        // Case 2: grant.assist_only == true (even if allow_pure_relay == true) -> 0 MASQUE packets, CF WS dialed
        {
            let (_sock, mux, _ch) = bind_mux_socket(0).unwrap();
            let grant = RelayGrant {
                relay_udp_addr: "127.0.0.1:3479".into(),
                relay_tls_addr: ws_url.clone(),
                relay_masque_addr: masque_addr.to_string(),
                session_token: vec![0x22; 16],
                expires_at_unix: u64::MAX,
                assist_only: true,
                ..Default::default()
            };
            let prep = prepare_relay_race(&mux, Some(&grant), Some(sid16), 'h', true, true).await;
            assert!(prep.masque.is_none(), "MASQUE must not dial when grant.assist_only == true");
            assert!(prep.cf_ws.is_some(), "CF WS must still dial when relay_tls_addr is granted");
            assert!(!mux.has_masque_relay());
            assert!(mux.has_ws_relay());
        }

        let mut buf = [0u8; 64];
        let got_masque_pkt =
            tokio::time::timeout(Duration::from_millis(80), masque_sink.recv_from(&mut buf))
                .await
                .is_ok();
        assert!(
            !got_masque_pkt,
            "zero UDP packets may be sent to Aliyun MASQUE when allow_pure_relay == false or assist_only == true"
        );
        ws_srv.abort();
    }
}
