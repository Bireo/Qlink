//! Dual-socket lock-light UDP multiplexer (`MuxUdpSocket v2`) implementing `quinn::AsyncUdpSocket`.
//!
//! RFC 9000 guarantees every QUIC v1 packet has Fixed Bit `0x40` set (`(byte0 & 0x40) != 0`),
//! so first bytes `0x00..=0x3F` are 100% mathematically disjoint from QUIC:
//! - `0x00 | 0x01` (with STUN magic cookie) -> RFC 5389 STUN Binding
//! - `0x02` -> Qlink authenticated P2P hole-punch / Disco Probe (`PING` / `PONG`)
//! - `0x03` -> Qlink Relay Envelope (`[0x03 | 16B session_token | quic_payload]`)
//! - `0x04` -> Qlink DF-PMTU probe (`REQ` / `ACK`)
//! - `0x05` -> Qlink Relay QAD observed-address echo (`[0x05 | 16B token | ver(4|6) | port BE | ip]`)
//! - Everything else -> delivered directly to `quinn::Endpoint` in batched `poll_recv` reads.
//!
//! ## v2 Architecture (M1)
//! Separates `relay_slot` (long-lived UDP socket anchored to the backup UDP Relay) from
//! `direct_slot` (swappable UDP socket that can be atomically promoted from a background
//! Birthday-Attack auxiliary socket during a live Relay session without disrupting `relay_slot`).
//! This enables true 200ms dual-socket overlap during Relay -> Birthday-P2P promotion and
//! preserves `<400ms` unilateral blackhole self-rescue back onto `relay_slot`.

use crate::nic;
use crate::signaling::SignalSender;
use crate::stun;
use anyhow::Result;
use bytes::{BufMut, Bytes, BytesMut};
use quinn::udp::{RecvMeta, Transmit};
use quinn::{AsyncUdpSocket, UdpPoller};
use std::collections::VecDeque;
use std::fmt;
use std::io::{self, IoSliceMut};
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use std::pin::Pin;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicU8, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, RwLock};
use std::task::{Context, Poll};
use std::time::{Duration, Instant};
use tokio::net::UdpSocket;
use tokio::sync::{mpsc, Notify};

pub const MAGIC_PROBE: u8 = 0x02;
pub const MAGIC_RELAY: u8 = 0x03;
/// Phase 2.3: DF-flag PMTU probe magic (`0x04`, disjoint from QUIC Fixed Bit `0x40`).
pub const MAGIC_PMTU: u8 = 0x04;
/// M4: Relay QUIC Address Discovery (QAD) echo magic (`0x05`, disjoint from QUIC Fixed Bit `0x40`).
pub const MAGIC_RELAY_QAD: u8 = 0x05;
/// P4: Low-bandwidth E2EE BGP Assist side-channel (`0x06`, disjoint from QUIC Fixed Bit `0x40`).
/// Carries mirrored critical small packets (Input/Audio/NACK/IDR) over Hub BGP without polluting
/// `quinn`'s Direct P2P RTT/congestion controller or triggering full-relay flip-back.
pub const MAGIC_ASSIST: u8 = 0x06;
/// Client-side smooth 200ms-bucket ceiling for BGP Assist (`512 kbps` = 64_000 B/s => 12_800 B / 200ms).
const ASSIST_MAX_BYTES_PER_200MS: u64 = 12_800;
pub const PMTU_KIND_REQ: u8 = 0x01;
pub const PMTU_KIND_ACK: u8 = 0x02;
pub const PMTU_ACK_LEN: usize = 12; // [0x04 | 0x02 | 8B nonce | u16 BE recv_len]
pub const RELAY_HEADER_LEN: usize = 1 + 16;
const STACK_RELAY_BUF_LEN: usize = 1536;
/// Cap UDP GSO batches to 4 segments (~5 KB) so Wi-Fi/5G APs and Windows dual-stack NICs
/// never drop 16-packet (~21 KB) microbursts or silently blackhole under WSAEMSGSIZE/WSAENOBUFS.
const MAX_QLINK_GSO_SEGMENTS: usize = 4;
pub const RELAY_RX_NONE: u8 = 0;
pub const RELAY_RX_UDP: u8 = 1;
pub const RELAY_RX_WS: u8 = 2;
pub const RELAY_RX_MASQUE: u8 = 3;

/// Real-time kill-switch check for `QLINK_DISABLE_GSO` (strictly uncached; no `OnceLock`).
pub fn gso_disabled_by_env() -> bool {
    let Some(raw) = std::env::var_os("QLINK_DISABLE_GSO") else {
        return false;
    };
    let v = raw.to_string_lossy();
    let t = v.trim();
    t == "1" || t.eq_ignore_ascii_case("true") || t.eq_ignore_ascii_case("on")
}
/// On Windows `mio`/AFD, returning 1 datagram per `poll_recv` call (while letting `quinn`'s own
/// `drive_recv` loop drain ready packets) avoids clearing Tokio's `READABLE` bit via `try_recv_from`
/// without re-registering `cx`, which otherwise stalls bursts until QUIC PTO (~115ms).
#[cfg(windows)]
const MAX_BATCH_RECV: usize = 1;
#[cfg(not(windows))]
const MAX_BATCH_RECV: usize = 16;

/// Non-routable RFC 5737 TEST-NET-1 virtual peer address used internally by `quinn`
/// whenever a connection routes through the backup Relay server (UDP or WebSocket).
pub const RELAY_VIRTUAL_PEER_V4: SocketAddr =
    SocketAddr::new(IpAddr::V4(Ipv4Addr::new(192, 0, 2, 254)), 44300);

/// Builds a QAD observed-address echo packet sent by UDP Relay upon `[0x03 | token]` registration.
pub fn build_relay_qad_echo(token: &[u8; 16], observed: SocketAddr) -> Vec<u8> {
    match observed {
        SocketAddr::V4(v4) => {
            let mut out = Vec::with_capacity(1 + 16 + 1 + 2 + 4);
            out.push(MAGIC_RELAY_QAD);
            out.extend_from_slice(token);
            out.push(4);
            out.extend_from_slice(&v4.port().to_be_bytes());
            out.extend_from_slice(&v4.ip().octets());
            out
        }
        SocketAddr::V6(v6) => {
            let mut out = Vec::with_capacity(1 + 16 + 1 + 2 + 16);
            out.push(MAGIC_RELAY_QAD);
            out.extend_from_slice(token);
            out.push(6);
            out.extend_from_slice(&v6.port().to_be_bytes());
            out.extend_from_slice(&v6.ip().octets());
            out
        }
    }
}

/// Parses a QAD observed-address echo packet `[0x05 | 16B token | ver(4|6) | port BE | ip]`.
pub fn parse_relay_qad_echo(data: &[u8]) -> Option<([u8; 16], SocketAddr)> {
    if data.len() < 24 || data[0] != MAGIC_RELAY_QAD {
        return None;
    }
    let token: [u8; 16] = data[1..17].try_into().ok()?;
    let ver = data[17];
    let port = u16::from_be_bytes([data[18], data[19]]);
    if port == 0 {
        return None;
    }
    match ver {
        4 if data.len() == 24 => {
            let ip = Ipv4Addr::new(data[20], data[21], data[22], data[23]);
            Some((token, SocketAddr::new(IpAddr::V4(ip), port)))
        }
        6 if data.len() == 36 => {
            let octets: [u8; 16] = data[20..36].try_into().ok()?;
            let ip = Ipv6Addr::from(octets);
            Some((token, SocketAddr::new(IpAddr::V6(ip), port)))
        }
        _ => None,
    }
}

/// Builds a `quinn::EndpointConfig` with RFC 9287 Fixed-Bit greasing disabled so QUIC
/// packets preserve the `0x40` Fixed Bit (or `0x80` Long Header) and stay strictly disjoint
/// from Qlink `0x00..=0x3F` demultiplex headers.
pub fn mux_endpoint_config() -> quinn::EndpointConfig {
    let mut ep_cfg = quinn::EndpointConfig::default();
    ep_cfg.grease_quic_bit(false);
    ep_cfg
}

#[derive(Clone, Debug)]
struct SocketSlot {
    generation: u64,
    sock: Arc<UdpSocket>,
    local_addr: SocketAddr,
    udp_state: Option<Arc<quinn::udp::UdpSocketState>>,
    gso_disabled: Arc<AtomicBool>,
    rio: Arc<crate::win_rio::SlotRioState>,
}

impl SocketSlot {
    fn new(sock: Arc<UdpSocket>, local_addr: SocketAddr) -> Self {
        Self::new_with_rio(sock, local_addr, false)
    }

    fn new_with_rio(
        sock: Arc<UdpSocket>,
        local_addr: SocketAddr,
        rio_socket_flagged: bool,
    ) -> Self {
        static NEXT_SLOT_GENERATION: AtomicU64 = AtomicU64::new(1);
        let generation = NEXT_SLOT_GENERATION.fetch_add(1, Ordering::Relaxed);
        let rio = Arc::new(crate::win_rio::SlotRioState::new(rio_socket_flagged));
        match quinn::udp::UdpSocketState::new((&*sock).into()) {
            Ok(state) => Self {
                generation,
                sock,
                local_addr,
                udp_state: Some(Arc::new(state)),
                gso_disabled: Arc::new(AtomicBool::new(false)),
                rio,
            },
            Err(e) => {
                tracing::debug!(
                    error = %e,
                    %local_addr,
                    "UdpSocketState::new failed; gracefully disabling GSO for socket slot"
                );
                Self {
                    generation,
                    sock,
                    local_addr,
                    udp_state: None,
                    gso_disabled: Arc::new(AtomicBool::new(true)),
                    rio,
                }
            }
        }
    }

    fn max_gso_segments(&self) -> usize {
        if self.gso_disabled.load(Ordering::Acquire) {
            return 1;
        }
        let Some(ref state) = self.udp_state else {
            return 1;
        };
        state.max_gso_segments().clamp(1, MAX_QLINK_GSO_SEGMENTS)
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RelayRoute {
    pub server_addr: SocketAddr,
    pub session_token: [u8; 16],
    pub virtual_peer: SocketAddr,
}

/// Phase 2.2: Underlying physical transport target mapped behind a constant `logical_peer` seen by `quinn`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PhysicalTarget {
    Direct(SocketAddr),
    UdpRelay(RelayRoute),
    WsRelay,
    MasqueRelay,
}

/// Phase 2.2: Logical Peer Alias state allowing seamless Relay <-> P2P hot switching
/// without breaking the live `quinn::Connection` remote SocketAddr binding.
#[derive(Clone, Debug)]
pub struct PeerAliasState {
    pub logical_peer: SocketAddr,
    pub active: PhysicalTarget,
    pub dual_send: Option<(PhysicalTarget, Instant)>,
    /// Grace deadline after a Direct promotion during which stale in-flight Relay overlap packets
    /// are still delivered to `quinn` without falsely triggering unilateral Relay flip-back.
    pub rescue_guard_until: Instant,
    pub armed_relay: Option<RelayRoute>,
    pub known_direct: Option<SocketAddr>,
    pub known_direct_v4: Option<SocketAddr>,
    pub known_direct_v6: Option<SocketAddr>,
    pub switch_count: u64,
    pub last_quic_rx_at: Instant,
    /// Duration (in ms) of continuous unanswered outbound QUIC traffic (`0` when idle or receiving ACKs/data).
    /// Prevents idle static desktops from falsely triggering `>400ms` P2P blackhole self-rescue!
    pub unanswered_tx_ms: u64,
    pub rescued_to_relay: bool,
}

#[derive(Clone)]
pub struct WsRelayRoute {
    pub sig_tx: SignalSender,
    pub session_id_16: [u8; 16],
    pub virtual_peer: SocketAddr,
}

#[derive(Clone, Debug)]
pub struct MasqueRelayRoute {
    pub handle: crate::masque_relay::MasqueRelayHandle,
    pub virtual_peer: SocketAddr,
}

#[derive(Debug)]
pub struct DemuxPacket {
    pub from: SocketAddr,
    pub data: Vec<u8>,
}

/// A Direct proof describes one physical socket incarnation, alias switch and peer.
/// A logical QUIC connection or reused local UDP port is insufficient.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct DirectStamp {
    switch_count: u64,
    slot: u64,
    peer: SocketAddr,
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct PendingDirectProbe {
    stamp: DirectStamp,
    nonce: [u8; 8],
    sent: Instant,
}

#[derive(Default)]
struct DirectProofState {
    key: Option<[u8; 32]>,
    pending: VecDeque<PendingDirectProbe>,
    confirmed: Option<(DirectStamp, Instant)>,
}

const DIRECT_PROBE_TTL: Duration = Duration::from_secs(2);
const DIRECT_PROBE_LIMIT: usize = 32;
const DIRECT_PROOF_MAX_AGE: Duration = Duration::from_secs(3);
impl DirectProofState {
    fn track(&mut self, stamp: DirectStamp, data: &[u8], now: Instant) -> Option<PendingDirectProbe> {
        let key = self.key.as_ref()?;
        let (kind, nonce) = crate::connector::verify_probe(data, key)?;
        if kind != 0x01 { return None; }
        self.pending.retain(|p| p.stamp == stamp && now.saturating_duration_since(p.sent) <= DIRECT_PROBE_TTL);
        // Retransmission may not extend a challenge's original lifetime.
        if self.pending.iter().any(|p| p.nonce == nonce) { return None; }
        if self.pending.len() >= DIRECT_PROBE_LIMIT { self.pending.pop_front(); }
        let ticket = PendingDirectProbe { stamp, nonce, sent: now };
        self.pending.push_back(ticket);
        Some(ticket)
    }

    fn cancel(&mut self, ticket: PendingDirectProbe) {
        self.pending.retain(|p| *p != ticket);
    }

    fn confirm(&mut self, stamp: DirectStamp, data: &[u8], now: Instant) -> bool {
        let Some(key) = self.key.as_ref() else { return false; };
        let Some((kind, nonce)) = crate::connector::verify_probe(data, key) else { return false; };
        if kind != 0x02 { return false; }
        let Some(pos) = self.pending.iter().position(|p| {
            p.stamp == stamp && p.nonce == nonce && now.saturating_duration_since(p.sent) <= DIRECT_PROBE_TTL
        }) else { return false; };
        self.pending.remove(pos);
        self.confirmed = Some((stamp, now));
        true
    }

    fn confirmation_at(&self, stamp: DirectStamp) -> Option<Instant> {
        self.confirmed.filter(|(proved, at)| {
            *proved == stamp && Instant::now().saturating_duration_since(*at) <= DIRECT_PROOF_MAX_AGE
        }).map(|(_, at)| at)
    }
}

#[derive(Clone, Copy)]
struct QadRegistration {
    server: SocketAddr,
    token: [u8; 16],
    slot: u64,
    sent: Instant,
}

#[derive(Default)]
struct RelayQadState {
    pending: VecDeque<QadRegistration>,
    observation: Option<(u64, SocketAddr)>,
}

const QAD_REPLY_TTL: Duration = Duration::from_secs(3);
const QAD_PENDING_LIMIT: usize = 8;
impl RelayQadState {
    fn track(&mut self, server: SocketAddr, token: [u8; 16], slot: u64, now: Instant) {
        self.pending.retain(|p| p.slot == slot && now.saturating_duration_since(p.sent) <= QAD_REPLY_TTL);
        // QAD v1 has no per-registration nonce: replace the previous outstanding echo.
        self.pending.retain(|p| !(p.server == server && p.token == token && p.slot == slot));
        if self.pending.len() >= QAD_PENDING_LIMIT { self.pending.pop_front(); }
        self.pending.push_back(QadRegistration { server, token, slot, sent: now });
    }

    fn accept(&mut self, from: SocketAddr, token: [u8; 16], slot: u64, observed: SocketAddr, now: Instant) -> bool {
        if !is_usable_direct_addr(observed) { return false; }
        let Some(pos) = self.pending.iter().position(|p| {
            p.server == from && p.token == token && p.slot == slot
                && now.saturating_duration_since(p.sent) <= QAD_REPLY_TTL
        }) else { return false; };
        self.pending.remove(pos);
        self.observation = Some((slot, observed));
        true
    }

    fn observed(&self, slot: u64) -> Option<SocketAddr> {
        self.observation.filter(|(generation, _)| *generation == slot).map(|(_, addr)| addr)
    }
}

/// Shared handle to send raw STUN/Probe/Relay control packets and configure relay routing
/// on the exact same dual-socket multiplexer owned by `quinn::Endpoint`.
#[derive(Clone)]
pub struct MuxHandle {
    /// Primary / relay-anchored UDP socket (never clobbered by live background birthday promotion).
    relay_slot: Arc<RwLock<SocketSlot>>,
    /// Dedicated promoted Direct P2P UDP socket (installed when background birthday wins on a live session).
    direct_slot: Arc<RwLock<Option<SocketSlot>>>,
    relay: Arc<RwLock<Option<RelayRoute>>>,
    ws_relay: Arc<RwLock<Option<WsRelayRoute>>>,
    masque_relay: Arc<RwLock<Option<MasqueRelayRoute>>>,
    peer_alias: Arc<RwLock<Option<PeerAliasState>>>,
    known_direct_candidates: Arc<RwLock<Vec<SocketAddr>>>,
    direct_proof: Arc<Mutex<DirectProofState>>,
    mux_origin: Instant,
    last_quic_rx_ms: Arc<AtomicU64>,
    authenticated_rx_progress: Arc<AtomicU64>,
    /// `0` when no outbound traffic is currently unanswered; otherwise `ms + 1` since `mux_origin`
    /// of the first outbound QUIC packet sent since the last received QUIC packet.
    unanswered_since_ms_plus1: Arc<AtomicU64>,
    /// Last relay demux channel (an address/routing hint, not an authenticated QUIC path verdict).
    last_relay_rx_kind: Arc<AtomicU8>,
    ws_inbound_tx: mpsc::Sender<Vec<u8>>,
    masque_inbound_tx: mpsc::Sender<Vec<u8>>,
    direct_inbound_tx: mpsc::Sender<(SocketAddr, Vec<u8>)>,
    socket_swap_tx: mpsc::Sender<()>,
    bypass_if_index: Arc<RwLock<Option<u32>>>,
    last_bypass_refresh_ms: Arc<AtomicU64>,
    /// Most recent public address echoed by our UDP Relay via QAD (`0x05`).
    relay_qad: Arc<Mutex<RelayQadState>>,
    /// P4: Inbound receiver for decoupled E2EE BGP Assist packets (`0x06`), taken once by session.
    assist_rx: Arc<Mutex<Option<mpsc::Receiver<Vec<u8>>>>>,
    /// P4: Client-side 200ms smooth rate bucket (`<=512 kbps`) for outbound `0x06` BGP Assist packets.
    assist_bucket_200ms: Arc<AtomicU64>,
    assist_bucket_bytes: Arc<AtomicU64>,
    /// C1: Monotonic path epoch bumped on Relay <-> Direct transitions for baseline/GSO reset.
    path_epoch: Arc<AtomicU64>,
    /// C1: Cached refreshed `max_transmit_segments` value across path transitions.
    cached_transmit_segments: Arc<AtomicUsize>,
    ws_was_armed: Arc<AtomicBool>,
    masque_was_armed: Arc<AtomicBool>,
}

impl MuxHandle {
    /// Returns the active direct socket's local address if promoted, otherwise the primary socket's local address.
    pub fn local_addr(&self) -> SocketAddr {
        if let Some(ref direct) = *self.direct_slot.read().unwrap() {
            return direct.local_addr;
        }
        self.relay_slot.read().unwrap().local_addr
    }

    /// Returns the primary/relay socket's local address (stable across background direct promotions).
    pub fn relay_local_addr(&self) -> SocketAddr {
        self.relay_slot.read().unwrap().local_addr
    }

    /// Returns true if a dedicated Direct P2P socket has been installed alongside the Relay socket.
    pub fn has_dedicated_direct_socket(&self) -> bool {
        self.direct_slot.read().unwrap().is_some()
    }

    /// Returns true if Windows RIO receive isolation is currently active on the active slot.
    pub fn rio_active(&self) -> bool {
        self.active_direct_slot().rio.is_active()
    }

    /// Returns true if Windows RIO encountered an error or kill-switch and permanently fell back.
    pub fn rio_latched_fallback(&self) -> bool {
        self.active_direct_slot().rio.is_latched_fallback()
    }

    /// Returns the observed packet rate (PPS) tracked by the active socket slot's RIO detector.
    pub fn rio_pps(&self) -> u64 {
        self.active_direct_slot().rio.current_pps()
    }

    /// Returns true if the active socket was created with `WSA_FLAG_REGISTERED_IO`.
    pub fn rio_socket_flagged(&self) -> bool {
        self.active_direct_slot().rio.is_rio_socket_flagged()
    }

    /// 返回当前活动槽位是否已成功初始化 `quinn::udp::UdpSocketState`（具备 GSO 探测/分段能力）。
    pub fn active_slot_has_udp_state(&self) -> bool {
        self.active_direct_slot().udp_state.is_some()
    }

    /// 返回当前活动槽位允许的最大 GSO 分段数（无 `UdpSocketState` 或关闭 GSO 时为 `1`）。
    pub fn active_slot_max_gso_segments(&self) -> usize {
        self.active_direct_slot().max_gso_segments()
    }

    /// 当 `direct_slot` 或 `relay_slot` 处于 `WSA_FLAG_REGISTERED_IO` 且已触发 `latch_fallback()` 时，
    /// 原地释放原 `WSA_FLAG_REGISTERED_IO` 句柄并用纯 `socket2` 非阻塞套接字重绑相同端口，
    /// 恢复 `UdpSocketState`（GSO 能力）并保留 `latched_fallback` 标志，确保后续 `drain_socket_batch` 正常收包。
    pub fn try_rebind_plain_slot_on_rio_fallback(&self) -> io::Result<bool> {
        let bypass = *self.bypass_if_index.read().unwrap();
        let direct_rebound = rebind_plain_fallback_direct_slot(&self.direct_slot, bypass)?;
        let relay_rebound = rebind_plain_fallback_relay_slot(&self.relay_slot, bypass)?;
        let rebound = direct_rebound || relay_rebound;
        if rebound {
            let _ = self.socket_swap_tx.try_send(());
        }
        Ok(rebound)
    }

    #[doc(hidden)]
    /// 门禁测试辅助：将外部构造的 `WSA_FLAG_REGISTERED_IO` 套接字安装到 `relay_slot` 并按指定 PPS 激活 RIO。
    /// 通过值传递 `Arc<UdpSocket>` 并在安装后丢弃形参引用，确保 `relay_slot` 独占该句柄生命周期。
    pub fn install_rio_relay_slot_for_test(
        &self,
        sock: Arc<UdpSocket>,
        activate_pps: u64,
    ) -> io::Result<bool> {
        let local_addr = sock.local_addr()?;
        let slot = SocketSlot::new_with_rio(sock.clone(), local_addr, true);
        let activated = slot.rio.try_activate(&sock, activate_pps);
        drop(sock);
        *self.relay_slot.write().unwrap() = slot;
        let _ = self.socket_swap_tx.try_send(());
        Ok(activated)
    }

    #[doc(hidden)]
    /// 门禁测试辅助：在活动槽位上触发 RIO 永久回落闩锁（销毁 `RioRecvEngine`）。
    pub fn trigger_rio_latch_fallback_for_test(&self) {
        if let Some(ref direct) = *self.direct_slot.read().unwrap() {
            direct.rio.latch_fallback();
        }
        self.relay_slot.read().unwrap().rio.latch_fallback();
    }

    /// Returns the latest public address observed by the UDP Relay server (QAD `0x05`), if any.
    pub fn relay_observed_addr(&self) -> Option<SocketAddr> {
        let slot = self.relay_slot.read().unwrap();
        self.relay_qad.lock().unwrap().observed(slot.generation)
    }

    /// Takes ownership of the decoupled `0x06` BGP Assist inbound channel (called once per session).
    pub fn take_assist_rx(&self) -> Option<mpsc::Receiver<Vec<u8>>> {
        self.assist_rx.lock().ok().and_then(|mut g| g.take())
    }

    /// Returns true if an armed UDP Relay route is available for `0x06` BGP Assist or roaming bridge.
    pub fn armed_relay_route(&self) -> Option<RelayRoute> {
        if let Some(ref alias) = *self.peer_alias.read().unwrap() {
            if let Some(ref r) = alias.armed_relay {
                return Some(r.clone());
            }
        }
        self.relay.read().unwrap().clone()
    }

    /// Sends one encrypted payload over the `0x06` BGP Assist side-channel (`[0x06 | 16B token | payload]`)
    /// using the already-open `relay_slot` socket, enforcing a strict client-side `512 kbps` smooth cap.
    /// Non-blocking (`try_send_to`) so it NEVER stalls video/input hot paths.
    pub fn try_send_assist_datagram(&self, payload: &[u8]) -> bool {
        if payload.is_empty() || payload.len() + RELAY_HEADER_LEN > STACK_RELAY_BUF_LEN {
            return false;
        }
        let Some(route) = self.armed_relay_route() else {
            return false;
        };
        let wire_len = (RELAY_HEADER_LEN + payload.len()) as u64;
        let bucket = (self.mux_origin.elapsed().as_millis() as u64) / 200;
        let prev = self.assist_bucket_200ms.load(Ordering::Relaxed);
        if bucket != prev
            && self
                .assist_bucket_200ms
                .compare_exchange(prev, bucket, Ordering::AcqRel, Ordering::Relaxed)
                .is_ok()
        {
            self.assist_bucket_bytes.store(0, Ordering::Relaxed);
        }
        let used = self
            .assist_bucket_bytes
            .fetch_add(wire_len, Ordering::Relaxed)
            + wire_len;
        if used > ASSIST_MAX_BYTES_PER_200MS {
            return false;
        }
        let slot = self.relay_socket_slot();
        let target = normalize_target(slot.local_addr, route.server_addr);
        let mut buf = [0u8; STACK_RELAY_BUF_LEN];
        buf[0] = MAGIC_ASSIST;
        buf[1..RELAY_HEADER_LEN].copy_from_slice(&route.session_token);
        buf[RELAY_HEADER_LEN..RELAY_HEADER_LEN + payload.len()].copy_from_slice(payload);
        slot.sock
            .try_send_to(&buf[..RELAY_HEADER_LEN + payload.len()], target)
            .is_ok()
    }

    /// `bytes::Bytes` zero-copy-friendly extension for `0x06` BGP Assist side-channel sends.
    pub fn try_send_assist_bytes(&self, payload: Bytes) -> bool {
        self.try_send_assist_datagram(&payload)
    }

    pub fn tun_bypass_if_index(&self) -> Option<u32> {
        *self.bypass_if_index.read().unwrap()
    }

    /// Pins this UDP socket directly to the physical NIC when a userspace TUN proxy
    /// (Clash / Mihomo `198.18.0.2`) hijacks the Windows default route, so STUN, hole-punching,
    /// and QUIC media bypass the TUN completely (real NAT mapping, lower latency, direct IPv6).
    ///
    /// No-op when `QLINK_ALLOW_OVERLAY_NICS` is enabled (so EasyTier/Tailscale routes still work)
    /// or when no TUN hijack / multi-NIC ambiguity is detected.
    pub fn enable_tun_bypass(&self) -> Option<u32> {
        let desired = if nic::OverlayNicPolicy::from_env().is_enabled() {
            None
        } else {
            nic::tun_bypass_if_index()
        };
        let Some(if_idx) = desired else {
            if self.bypass_if_index.read().unwrap().is_some() {
                let relay_sock = self.relay_slot.read().unwrap().sock.clone();
                let _ = unpin_udp_interface(&relay_sock);
                if let Some(ref d) = *self.direct_slot.read().unwrap() {
                    let _ = unpin_udp_interface(&d.sock);
                }
                *self.bypass_if_index.write().unwrap() = None;
                tracing::info!("Cleared stale physical NIC UDP bypass; restored default route");
            }
            return None;
        };
        let relay_sock = self.relay_slot.read().unwrap().sock.clone();
        let res = pin_udp_to_interface(&relay_sock, if_idx);
        if let Some(ref d) = *self.direct_slot.read().unwrap() {
            let _ = pin_udp_to_interface(&d.sock, if_idx);
        }
        match res {
            Ok(()) => {
                *self.bypass_if_index.write().unwrap() = Some(if_idx);
                tracing::info!(
                    if_index = if_idx,
                    "Pinned P2P/QUIC UDP socket to physical NIC (bypassing Clash/Mihomo TUN)"
                );
                Some(if_idx)
            }
            Err(e) => {
                tracing::warn!(if_index = if_idx, error = %e, "Failed to pin UDP socket to physical NIC");
                None
            }
        }
    }

    /// Re-evaluates and refreshes (or unbinds) a pinned physical NIC binding when UDP `send_to`
    /// hits a network/host-unreachable or invalid-interface error. Returns `true` if the binding
    /// changed and the caller should retry the send once.
    pub fn refresh_tun_bypass_on_error(&self, target: SocketAddr, err: &io::Error) -> bool {
        refresh_bypass_binding_on_error(
            &self.relay_slot,
            &self.direct_slot,
            &self.bypass_if_index,
            &self.last_bypass_refresh_ms,
            self.mux_origin,
            target,
            err,
        )
    }

    fn active_direct_slot(&self) -> SocketSlot {
        if let Some(ref direct) = *self.direct_slot.read().unwrap() {
            return direct.clone();
        }
        self.relay_slot.read().unwrap().clone()
    }

    fn relay_socket_slot(&self) -> SocketSlot {
        self.relay_slot.read().unwrap().clone()
    }

    /// Bind the keyed discovery proof to this transport; changing the key retires
    /// every outstanding old challenge. No wire change is required.
    pub fn set_probe_key(&self, key: [u8; 32]) {
        let mut proof = self.direct_proof.lock().unwrap();
        if proof.key != Some(key) {
            *proof = DirectProofState { key: Some(key), ..Default::default() };
        }
    }

    fn track_direct_probe(&self, slot: &SocketSlot, to: SocketAddr, data: &[u8]) -> Option<PendingDirectProbe> {
        if data.len() < 2 || data[0] != MAGIC_PROBE || data[1] != 0x01 { return None; }
        let to = unwrap_v4_mapped(to);
        self.with_current_direct_stamp(|stamp| {
            if stamp.slot == slot.generation && stamp.peer == to {
                self.direct_proof.lock().unwrap().track(stamp, data, Instant::now())
            } else { None }
        }).flatten()
    }

    /// While the alias and actual active physical slot are read-locked, perform a
    /// proof operation. Socket replacement cannot race relay teardown.
    fn with_current_direct_stamp<T>(&self, op: impl FnOnce(DirectStamp) -> T) -> Option<T> {
        let alias_guard = self.peer_alias.read().unwrap();
        let alias = alias_guard.as_ref()?;
        let PhysicalTarget::Direct(peer) = alias.active else { return None; };
        let direct_slot = self.direct_slot.read().unwrap();
        let apply = |slot: &SocketSlot| op(DirectStamp {
            switch_count: alias.switch_count,
            slot: slot.generation,
            peer,
        });
        Some(match direct_slot.as_ref() {
            Some(slot) => apply(slot),
            None => apply(&self.relay_slot.read().unwrap()),
        })
    }

    /// Sends a raw datagram on the active direct socket (or primary socket if no separate direct socket is promoted).
    pub async fn send_raw(&self, data: &[u8], to: SocketAddr) -> io::Result<usize> {
        let slot = self.active_direct_slot();
        let ticket = self.track_direct_probe(&slot, to, data);
        let target = normalize_target(slot.local_addr, to);
        let result = match slot.sock.send_to(data, target).await {
            Ok(n) => Ok(n),
            Err(e) if is_interface_route_error(&e) && self.refresh_tun_bypass_on_error(to, &e) => {
                slot.sock.send_to(data, target).await
            }
            Err(e) => Err(e),
        };
        if result.is_err() {
            if let Some(ticket) = ticket { self.direct_proof.lock().unwrap().cancel(ticket); }
        }
        result
    }

    /// `bytes::Bytes` zero-copy-friendly extension of `send_raw`.
    pub async fn send_raw_bytes(&self, data: Bytes, to: SocketAddr) -> io::Result<usize> {
        let slot = self.active_direct_slot();
        let ticket = self.track_direct_probe(&slot, to, &data);
        let target = normalize_target(slot.local_addr, to);
        let result = match slot.sock.send_to(&data, target).await {
            Ok(n) => Ok(n),
            Err(e) if is_interface_route_error(&e) && self.refresh_tun_bypass_on_error(to, &e) => {
                slot.sock.send_to(&data, target).await
            }
            Err(e) => Err(e),
        };
        if result.is_err() {
            if let Some(ticket) = ticket { self.direct_proof.lock().unwrap().cancel(ticket); }
        }
        result
    }

    /// Sends a raw datagram explicitly over the relay-anchored primary socket.
    pub async fn send_raw_on_relay_socket(&self, data: &[u8], to: SocketAddr) -> io::Result<usize> {
        let slot = self.relay_socket_slot();
        let target = normalize_target(slot.local_addr, to);
        match slot.sock.send_to(data, target).await {
            Ok(n) => Ok(n),
            Err(e) if is_interface_route_error(&e) && self.refresh_tun_bypass_on_error(to, &e) => {
                slot.sock.send_to(data, target).await
            }
            Err(e) => Err(e),
        }
    }

    /// Re-injects an early QUIC datagram (e.g. Viewer's QUIC Initial received on a winning
    /// auxiliary Birthday-Attack socket right before promotion) so `quinn` processes it with 0ms loss.
    pub fn inject_direct_datagram(&self, from: SocketAddr, data: Vec<u8>) {
        let _ = self.direct_inbound_tx.try_send((from, data));
    }

    /// Atomically promotes a winning auxiliary Birthday-Attack UDP socket:
    /// - During initial race (before `peer_alias` is armed): swaps the primary socket directly.
    /// - During a live Relay session (`peer_alias` is armed): installs it into the dedicated
    ///   `direct_slot` so `relay_slot` stays 100% alive for 200ms dual-socket overlap and
    ///   `<400ms` blackhole self-rescue!
    pub fn promote_socket(&self, new_socket: Arc<UdpSocket>) -> io::Result<SocketAddr> {
        if self.peer_alias.read().unwrap().is_some() {
            return self.promote_direct_socket(new_socket);
        }
        let new_addr = new_socket.local_addr()?;
        let sock_ref = socket2::SockRef::from(&*new_socket);
        set_udp_sockref_buffers_best_effort(&sock_ref, 4 * 1024 * 1024);
        *self.relay_slot.write().unwrap() = SocketSlot::new(new_socket, new_addr);
        let _ = self.socket_swap_tx.try_send(());
        Ok(new_addr)
    }

    /// Installs a winning background Birthday-Attack UDP socket into the dedicated `direct_slot`
    /// without disturbing the active `relay_slot`. Upgrades OS buffers to 4 MiB and wakes `quinn`.
    pub fn promote_direct_socket(&self, new_socket: Arc<UdpSocket>) -> io::Result<SocketAddr> {
        let new_addr = new_socket.local_addr()?;
        let sock_ref = socket2::SockRef::from(&*new_socket);
        set_udp_sockref_buffers_best_effort(&sock_ref, 4 * 1024 * 1024);
        *self.direct_slot.write().unwrap() = Some(SocketSlot::new(new_socket, new_addr));
        let _ = self.socket_swap_tx.try_send(());
        Ok(new_addr)
    }

    /// Clears any dedicated direct socket (e.g. after network interface change teardown).
    pub fn clear_direct_socket(&self) {
        *self.direct_slot.write().unwrap() = None;
        let _ = self.socket_swap_tx.try_send(());
    }

    /// Rebinds a fresh OS dual-stack UDP socket onto the newly active OS network interface
    /// during Wi-Fi <-> 5G handovers (critical on iOS/Android where the old BSD socket remains
    /// pinned to the torn-down interface and silently fails with `ENETUNREACH`).
    pub fn rebind_sockets_for_handover(&self) -> io::Result<SocketAddr> {
        let new_sock = Arc::new(bind_aux_udp_socket()?);
        let new_addr = new_sock.local_addr()?;
        let sock_ref = socket2::SockRef::from(&*new_sock);
        set_udp_sockref_buffers_best_effort(&sock_ref, 4 * 1024 * 1024);
        *self.bypass_if_index.write().unwrap() = None;
        *self.relay_qad.lock().unwrap() = RelayQadState::default();
        *self.direct_slot.write().unwrap() = None;
        *self.relay_slot.write().unwrap() = SocketSlot::new(new_sock, new_addr);
        let _ = self.socket_swap_tx.try_send(());
        Ok(new_addr)
    }

    pub fn set_relay_route(&self, route: Option<RelayRoute>) {
        *self.relay.write().unwrap() = route;
    }

    pub fn relay_route(&self) -> Option<RelayRoute> {
        self.relay.read().unwrap().clone()
    }

    pub fn set_ws_relay(&self, route: Option<WsRelayRoute>) {
        let armed = route.is_some();
        *self.ws_relay.write().unwrap() = route;
        if armed {
            self.ws_was_armed.store(true, Ordering::Release);
            let _ = self.socket_swap_tx.try_send(());
        }
    }

    pub fn has_ws_relay(&self) -> bool {
        self.ws_relay.read().unwrap().is_some()
    }

    /// Feeds an incoming E2EE QUIC datagram received via the signaling WebSocket relay tunnel into `quinn`.
    pub fn inject_ws_relay_datagram(&self, data: Vec<u8>) {
        let _ = self.ws_inbound_tx.try_send(data);
    }

    pub fn ws_inbound_sender(&self) -> mpsc::Sender<Vec<u8>> {
        self.ws_inbound_tx.clone()
    }

    pub fn set_masque_relay(&self, route: Option<MasqueRelayRoute>) {
        let armed = route.is_some();
        *self.masque_relay.write().unwrap() = route;
        if armed {
            self.masque_was_armed.store(true, Ordering::Release);
            let _ = self.socket_swap_tx.try_send(());
        }
        let _ = self.refresh_transmit_segments();
    }

    pub fn has_masque_relay(&self) -> bool {
        self.masque_relay.read().unwrap().is_some()
    }

    pub fn masque_inbound_sender(&self) -> mpsc::Sender<Vec<u8>> {
        self.masque_inbound_tx.clone()
    }

    /// Feeds an incoming E2EE QUIC datagram unwrapped from an HTTP/3 MASQUE tunnel into `quinn`.
    pub fn inject_masque_relay_datagram(&self, data: Vec<u8>) {
        let _ = self.masque_inbound_tx.try_send(data);
    }

    /// Returns the strict inner datagram size cap imposed by an active MASQUE tunnel, if any.
    pub fn effective_masque_max_datagram_size(&self) -> Option<usize> {
        self.masque_relay
            .read()
            .unwrap()
            .as_ref()
            .map(|r| r.handle.effective_inner_max_datagram_size())
    }

    #[inline]
    pub fn last_relay_rx_kind(&self) -> u8 {
        self.last_relay_rx_kind.load(Ordering::Acquire)
    }

    #[inline]
    pub fn reset_last_relay_rx_kind(&self) {
        self.last_relay_rx_kind.store(RELAY_RX_NONE, Ordering::Release);
    }

    /// Sends a 17-byte `[0x03 | token]` registration datagram on the relay-anchored socket so the
    /// relay server learns our stable NAT-mapped UDP address and echoes back a QAD (`0x05`) reply.
    pub async fn register_with_relay(&self, server_addr: SocketAddr, token: [u8; 16]) -> io::Result<()> {
        let mut pkt = [0u8; RELAY_HEADER_LEN];
        pkt[0] = MAGIC_RELAY;
        pkt[1..17].copy_from_slice(&token);
        // Track before sending so an immediate legitimate echo cannot outrun the registration.
        let server_addr = unwrap_v4_mapped(server_addr);
        let sent = Instant::now();
        let slot = {
            let slot = self.relay_slot.read().unwrap();
            self.relay_qad.lock().unwrap().track(server_addr, token, slot.generation, sent);
            slot.clone()
        };
        let target = normalize_target(slot.local_addr, server_addr);
        let result = match slot.sock.send_to(&pkt, target).await {
            Ok(_) => Ok(()),
            Err(e) if is_interface_route_error(&e) && self.refresh_tun_bypass_on_error(server_addr, &e) => {
                slot.sock.send_to(&pkt, target).await.map(|_| ())
            }
            Err(e) => Err(e),
        };
        if result.is_err() {
            self.relay_qad.lock().unwrap().pending.retain(|p|
                !(p.server == server_addr && p.token == token && p.slot == slot.generation && p.sent == sent));
        }
        result
    }

    /// Phase 2.2: Arms the Logical Peer Alias table for seamless Relay <-> P2P hot switching.
    pub fn set_logical_peer_alias(
        &self,
        logical_peer: SocketAddr,
        active: PhysicalTarget,
        armed_relay: Option<RelayRoute>,
    ) {
        let known_direct = match &active {
            PhysicalTarget::Direct(addr) => {
                let norm = unwrap_v4_mapped(*addr);
                is_usable_direct_addr(norm).then_some(norm)
            }
            _ => None,
        };
        let norm_active = match active {
            PhysicalTarget::Direct(addr) => PhysicalTarget::Direct(unwrap_v4_mapped(addr)),
            other => other,
        };
        let now_ms = self.mux_origin.elapsed().as_millis() as u64;
        self.last_quic_rx_ms.store(now_ms, Ordering::Relaxed);
        self.unanswered_since_ms_plus1.store(0, Ordering::Relaxed);
        let known_direct_v4 = known_direct.filter(SocketAddr::is_ipv4);
        let known_direct_v6 = known_direct.filter(SocketAddr::is_ipv6);
        {
            let mut list = self.known_direct_candidates.write().unwrap();
            list.clear();
            if let Some(kd) = known_direct {
                push_known_direct_addr(&mut list, kd);
            }
        }
        let mut alias_guard = self.peer_alias.write().unwrap();
        {
            let mut proof = self.direct_proof.lock().unwrap();
            proof.pending.clear();
            proof.confirmed = None;
        }
        *alias_guard = Some(PeerAliasState {
            logical_peer: unwrap_v4_mapped(logical_peer),
            active: norm_active,
            dual_send: None,
            rescue_guard_until: Instant::now(),
            armed_relay,
            known_direct,
            known_direct_v4,
            known_direct_v6,
            switch_count: 0,
            last_quic_rx_at: Instant::now(),
            unanswered_tx_ms: 0,
            rescued_to_relay: false,
        });
    }

    /// Pre-registers a verified P2P candidate address so inbound Direct QUIC packets from it
    /// are transparently rewritten to `logical_peer` even before the outbound flip completes.
    /// Maintains separate v4/v6 slots so concurrent dual-stack probes never clobber the active family.
    /// Rejects unscoped link-local `fe80::` addresses (`scope_id == 0`).
    pub fn register_known_direct(&self, addr: SocketAddr) {
        let norm = unwrap_v4_mapped(addr);
        if !is_usable_direct_addr(norm) {
            return;
        }
        {
            let mut list = self.known_direct_candidates.write().unwrap();
            push_known_direct_addr(&mut list, norm);
        }
        if let Some(alias) = self.peer_alias.write().unwrap().as_mut() {
            alias.known_direct = Some(norm);
            if norm.is_ipv6() {
                alias.known_direct_v6 = Some(norm);
            } else {
                alias.known_direct_v4 = Some(norm);
            }
        }
    }

    /// Clears cached verified direct peer addresses (`known_direct`, `known_direct_v4/v6`, and
    /// `known_direct_candidates`) on network handover so stale pre-handover IPs cannot hijack
    /// subsequent `SwitchPath` resolution or unilateral direct-heal matching.
    pub fn clear_known_direct(&self) {
        self.known_direct_candidates.write().unwrap().clear();
        if let Some(alias) = self.peer_alias.write().unwrap().as_mut() {
            alias.known_direct = None;
            alias.known_direct_v4 = None;
            alias.known_direct_v6 = None;
        }
    }

    /// Returns all known verified direct candidate addresses (most recently verified first),
    /// filtering out any unscoped link-local `fe80::` addresses.
    pub fn known_direct_candidates(&self) -> Vec<SocketAddr> {
        let mut out = Vec::new();
        if let Some(ref alias) = *self.peer_alias.read().unwrap() {
            if let PhysicalTarget::Direct(active) = alias.active {
                let active_not_cleared = alias.known_direct == Some(active)
                    || alias.known_direct_v4 == Some(active)
                    || alias.known_direct_v6 == Some(active);
                if active_not_cleared && is_usable_direct_addr(active) {
                    out.push(active);
                }
            }
            for opt in [alias.known_direct, alias.known_direct_v6, alias.known_direct_v4] {
                if let Some(addr) = opt.filter(|a| is_usable_direct_addr(*a)) {
                    if !out.contains(&addr) {
                        out.push(addr);
                    }
                }
            }
        }
        for &addr in self.known_direct_candidates.read().unwrap().iter() {
            if is_usable_direct_addr(addr) && !out.contains(&addr) {
                out.push(addr);
            }
        }
        out
    }

    /// Returns the known direct address strictly matching `prefer_v6` (never crosses IP family).
    pub fn known_direct_for_family(&self, prefer_v6: bool) -> Option<SocketAddr> {
        if let Some(alias) = self.peer_alias.read().unwrap().as_ref() {
            let slot = if prefer_v6 {
                alias.known_direct_v6
            } else {
                alias.known_direct_v4
            };
            if let Some(addr) = slot.filter(|a| is_usable_direct_addr(*a)) {
                return Some(addr);
            }
        }
        self.known_direct_candidates()
            .into_iter()
            .find(|a| a.is_ipv6() == prefer_v6)
    }

    /// Returns `true` if the active alias target is `PhysicalTarget::Direct(peer)` at the exact
    /// switch `epoch`.
    pub fn is_current_direct(&self, epoch: u64, peer: SocketAddr) -> bool {
        self.peer_alias.read().unwrap().as_ref().is_some_and(|a| {
            a.switch_count == epoch && a.active == PhysicalTarget::Direct(unwrap_v4_mapped(peer))
        })
    }

    /// Roll back only the provisional transition. A newer rescue must always win.
    pub fn rollback_unconfirmed_path(&self, epoch: u64, previous: PhysicalTarget) -> bool {
        let mut guard = self.peer_alias.write().unwrap();
        let Some(alias) = guard.as_mut() else { return false; };
        if alias.switch_count != epoch || !matches!(alias.active, PhysicalTarget::Direct(_)) {
            return false;
        }
        alias.active = previous;
        alias.dual_send = None;
        alias.rescue_guard_until = Instant::now();
        alias.switch_count = alias.switch_count.saturating_add(1);
        self.unanswered_since_ms_plus1.store(0, Ordering::Release);
        self.path_epoch.fetch_add(1, Ordering::AcqRel);
        drop(guard);
        let _ = self.refresh_transmit_segments();
        true
    }

    /// Latest keyed, nonce-matched proof of the exact current physical path.
    /// Logical QUIC traffic or a datagram with only a recognizable prefix is not sufficient.
    pub fn direct_confirmed_at(&self) -> Option<Instant> {
        self.with_current_direct_stamp(|stamp| self.direct_proof.lock().unwrap().confirmation_at(stamp)).flatten()
    }

    pub fn is_direct_confirmed(&self) -> bool {
        self.direct_confirmed_at().is_some()
    }

    /// A delayed confirmation/teardown for switch A must not act on a later
    /// switch B whose own challenge has happened to succeed.
    pub fn direct_confirmed_for_switch(&self, epoch: u64, peer: SocketAddr) -> Option<Instant> {
        self.with_current_direct_stamp(|stamp| {
            if stamp.switch_count != epoch || stamp.peer != unwrap_v4_mapped(peer) { return None; }
            self.direct_proof.lock().unwrap().confirmation_at(stamp)
        }).flatten()
    }

    /// Retire fallbacks at a single linearization point under the exact, fresh
    /// physical proof. The small callback retires externally owned tunnel handles
    /// and MUST NOT call back into Mux (or wait on the network).
    pub fn retire_relay_tunnels_for_confirmed_switch(
        &self, epoch: u64, peer: SocketAddr, release_udp: bool, retire_handles: impl FnOnce(),
    ) -> bool {
        self.with_current_direct_stamp(|stamp| {
            if stamp.switch_count != epoch || stamp.peer != unwrap_v4_mapped(peer) { return false; }
            let proof = self.direct_proof.lock().unwrap();
            if proof.confirmation_at(stamp).is_none() { return false; }
            retire_handles();
            if release_udp { *self.relay.write().unwrap() = None; }
            *self.ws_relay.write().unwrap() = None;
            *self.masque_relay.write().unwrap() = None;
            true
        }).unwrap_or(false)
    }

    /// Clear relay only while the proven alias and socket incarnation remain current.
    pub fn clear_relay_route_if_direct_confirmed(&self) -> bool {
        self.with_current_direct_stamp(|stamp| {
            let proof = self.direct_proof.lock().unwrap();
            if proof.confirmation_at(stamp).is_none() { return false; }
            self.set_relay_route(None);
            true
        }).unwrap_or(false)
    }

    /// Phase 2.2: Switches the active physical transport target with an overlap window (`200ms` dual-send)
    /// while keeping `logical_peer` constant for `quinn` and preserving `armed_relay` for blackhole rescue.
    pub fn switch_alias_with_dual_send(&self, new_target: PhysicalTarget, overlap: Duration) -> u64 {
        let mut guard = self.peer_alias.write().unwrap();
        let Some(alias) = guard.as_mut() else {
            return 0;
        };
        let normalized = match new_target {
            PhysicalTarget::Direct(addr) => {
                let norm = unwrap_v4_mapped(addr);
                if is_usable_direct_addr(norm) {
                    alias.known_direct = Some(norm);
                    if norm.is_ipv6() {
                        alias.known_direct_v6 = Some(norm);
                    } else {
                        alias.known_direct_v4 = Some(norm);
                    }
                    push_known_direct_addr(&mut self.known_direct_candidates.write().unwrap(), norm);
                }
                PhysicalTarget::Direct(norm)
            }
            PhysicalTarget::UdpRelay(route) => {
                alias.armed_relay = Some(route.clone());
                PhysicalTarget::UdpRelay(route)
            }
            PhysicalTarget::WsRelay => PhysicalTarget::WsRelay,
            PhysicalTarget::MasqueRelay => PhysicalTarget::MasqueRelay,
        };
        if alias.active == normalized {
            return alias.switch_count;
        }
        let prev = std::mem::replace(&mut alias.active, normalized);
        let now = Instant::now();
        if !overlap.is_zero() {
            alias.dual_send = Some((prev, now + overlap));
            // Guard against peer's staggered SwitchPath dual-send tail packets falsely flipping us back to Relay
            alias.rescue_guard_until = now + overlap + Duration::from_millis(250);
        } else {
            alias.dual_send = None;
            alias.rescue_guard_until = now;
        }
        alias.rescued_to_relay = false;
        alias.switch_count = alias.switch_count.saturating_add(1);
        let count = alias.switch_count;
        drop(guard);
        self.path_epoch.fetch_add(1, Ordering::AcqRel);
        let _ = self.refresh_transmit_segments();
        count
    }

    /// Phase 2.2: Unilateral blackhole self-rescue!
    /// Switches outbound traffic from a blackholed Direct P2P route onto the pre-armed UDP Relay
    /// route with a 1200ms dual-send overlap onto the previous Direct path so transient 5G/Wi-Fi
    /// jitter NEVER causes a half-duplex ACK blackhole if the peer is still sending over Direct!
    pub fn trigger_unilateral_relay_rescue(&self) -> Option<RelayRoute> {
        let mut guard = self.peer_alias.write().unwrap();
        let alias = guard.as_mut()?;
        let relay = alias.armed_relay.clone()?;
        let prev = std::mem::replace(&mut alias.active, PhysicalTarget::UdpRelay(relay.clone()));
        alias.dual_send = match prev {
            PhysicalTarget::Direct(addr) => Some((
                PhysicalTarget::Direct(addr),
                Instant::now() + Duration::from_millis(1200),
            )),
            _ => None,
        };
        alias.rescued_to_relay = true;
        alias.switch_count = alias.switch_count.saturating_add(1);
        drop(guard);
        self.path_epoch.fetch_add(1, Ordering::AcqRel);
        let _ = self.refresh_transmit_segments();
        Some(relay)
    }

    /// C1: Returns the current monotonic path migration epoch (`0` at session start).
    #[inline]
    pub fn path_epoch(&self) -> u64 {
        self.path_epoch.load(Ordering::Acquire)
    }

    /// C1: Increments and returns the path migration epoch.
    #[inline]
    pub fn bump_path_epoch(&self) -> u64 {
        self.path_epoch.fetch_add(1, Ordering::AcqRel).saturating_add(1)
    }

    /// C1: Recomputes and caches the active GSO `max_transmit_segments` after a path transition,
    /// returning `1` under `UdpRelay` / `WsRelay` / active `dual_send` or `QLINK_DISABLE_GSO`.
    pub fn refresh_transmit_segments(&self) -> usize {
        let segs = compute_transmit_segments(
            &self.relay_slot,
            &self.direct_slot,
            &self.peer_alias,
            &self.relay,
            &self.ws_relay,
            &self.masque_relay,
        );
        self.cached_transmit_segments.store(segs, Ordering::Release);
        let _ = self.socket_swap_tx.try_send(());
        segs
    }

    /// Returns the most recently refreshed transmit segment count.
    #[inline]
    pub fn cached_transmit_segments(&self) -> usize {
        self.cached_transmit_segments.load(Ordering::Acquire)
    }

    pub fn alias_snapshot(&self) -> Option<PeerAliasState> {
        let mut snap = self.peer_alias.read().unwrap().clone()?;
        let now_ms = self.mux_origin.elapsed().as_millis() as u64;
        let rx_ms = self.last_quic_rx_ms.load(Ordering::Relaxed);
        snap.last_quic_rx_at = self.mux_origin + Duration::from_millis(rx_ms);
        let unans = self.unanswered_since_ms_plus1.load(Ordering::Relaxed);
        snap.unanswered_tx_ms = if unans == 0 {
            0
        } else {
            now_ms.saturating_sub(unans - 1)
        };
        Some(snap)
    }

    /// Authenticated logical QUIC progress, not evidence of which physical path carried it.
    pub fn observe_authenticated_quic_progress(&self, stats: &quinn::ConnectionStats) {
        let progress = authenticated_quic_frame_count(stats);
        if progress > self.authenticated_rx_progress.fetch_max(progress, Ordering::AcqRel) {
            self.last_quic_rx_ms.store(self.mux_origin.elapsed().as_millis() as u64, Ordering::Release);
            self.unanswered_since_ms_plus1.store(0, Ordering::Release);
        }
    }

    /// Marks outbound QUIC activity (also used by unit tests simulating outbound probe/traffic during blackhole).
    pub fn mark_outbound_tx(&self) {
        let now_plus1 = (self.mux_origin.elapsed().as_millis() as u64).saturating_add(1);
        let _ = self.unanswered_since_ms_plus1.compare_exchange(
            0,
            now_plus1,
            Ordering::Relaxed,
            Ordering::Relaxed,
        );
    }

    pub fn ms_since_last_quic_rx(&self) -> Option<u64> {
        if self.peer_alias.read().unwrap().is_none() {
            return None;
        }
        let now_ms = self.mux_origin.elapsed().as_millis() as u64;
        let rx_ms = self.last_quic_rx_ms.load(Ordering::Relaxed);
        Some(now_ms.saturating_sub(rx_ms))
    }
}

/// Quinn counts these frames after packet processing. Use on an established,
/// TLS-authenticated connection; deliberately carries no physical-path identity.
pub fn authenticated_quic_frame_count(stats: &quinn::ConnectionStats) -> u64 {
    let f = &stats.frame_rx;
    [
        f.acks, f.ack_frequency, f.connection_close, f.crypto, f.data_blocked,
        f.datagram, u64::from(f.handshake_done), f.immediate_ack, f.max_data,
        f.max_stream_data, f.max_streams_bidi, f.max_streams_uni, f.new_connection_id,
        f.new_token, f.path_challenge, f.path_response, f.ping, f.reset_stream,
        f.retire_connection_id, f.stop_sending, f.stream, f.stream_data_blocked,
        f.streams_blocked_bidi, f.streams_blocked_uni,
    ].into_iter().fold(0u64, u64::saturating_add)
}

fn is_usable_direct_addr(addr: SocketAddr) -> bool {
    if addr.port() == 0 {
        return false;
    }
    match addr {
        SocketAddr::V4(v4) => {
            let ip = v4.ip();
            !(ip.is_unspecified() || ip.is_multicast() || ip.is_broadcast())
        }
        SocketAddr::V6(v6) => {
            let ip = *v6.ip();
            if ip.is_unspecified() || ip.is_multicast() {
                return false;
            }
            !(nic::is_link_local_v6(ip) && v6.scope_id() == 0)
        }
    }
}

fn push_known_direct_addr(list: &mut Vec<SocketAddr>, addr: SocketAddr) {
    if !is_usable_direct_addr(addr) {
        return;
    }
    if let Some(pos) = list.iter().position(|&a| a == addr) {
        list.remove(pos);
    }
    list.insert(0, addr);
    if list.len() > 16 {
        list.truncate(16);
    }
}

/// Maps IPv4 destination to IPv4-mapped IPv6 if our socket is dual-stack `[::]`,
/// and symmetrically unwraps IPv4-mapped IPv6 back to IPv4 if our socket is IPv4-only.
pub fn normalize_target(local: SocketAddr, to: SocketAddr) -> SocketAddr {
    match (local, to) {
        (SocketAddr::V6(_), SocketAddr::V4(v4)) => {
            SocketAddr::new(IpAddr::V6(v4.ip().to_ipv6_mapped()), v4.port())
        }
        (SocketAddr::V4(_), SocketAddr::V6(v6)) => {
            if let Some(v4) = v6.ip().to_ipv4_mapped() {
                SocketAddr::new(IpAddr::V4(v4), v6.port())
            } else {
                to
            }
        }
        _ => to,
    }
}

/// Unwraps `::ffff:a.b.c.d` back to canonical IPv4 `a.b.c.d`.
pub fn unwrap_v4_mapped(addr: SocketAddr) -> SocketAddr {
    match addr {
        SocketAddr::V6(v6) => {
            if let Some(v4) = v6.ip().to_ipv4_mapped() {
                SocketAddr::new(IpAddr::V4(v4), v6.port())
            } else {
                addr
            }
        }
        SocketAddr::V4(_) => addr,
    }
}

pub struct MuxChannels {
    pub stun_rx: mpsc::Receiver<DemuxPacket>,
    pub probe_rx: mpsc::Receiver<DemuxPacket>,
    /// Wake a shared receiver on queued PINGs without holding its lock while idle.
    pub ping_ready: Arc<Notify>,
}

/// Binds a dual-stack UDP socket (falls back to IPv4 `0.0.0.0:0` if IPv6 is unavailable)
/// and returns `(MuxUdpSocket_for_quinn, MuxHandle, MuxChannels)`.
pub fn bind_mux_socket(bind_port: u16) -> Result<(MuxUdpSocket, MuxHandle, MuxChannels)> {
    let (socket, rio_flagged) = bind_dual_stack_tokio(bind_port, 4 * 1024 * 1024)?;
    let socket = Arc::new(socket);
    let local_addr = socket.local_addr()?;
    let relay_slot = Arc::new(RwLock::new(SocketSlot::new_with_rio(
        socket,
        local_addr,
        rio_flagged,
    )));
    let direct_slot = Arc::new(RwLock::new(None));
    let relay = Arc::new(RwLock::new(None));
    let ws_relay = Arc::new(RwLock::new(None));
    let masque_relay = Arc::new(RwLock::new(None));
    let peer_alias = Arc::new(RwLock::new(None));
    let known_direct_candidates = Arc::new(RwLock::new(Vec::new()));
    let path_epoch = Arc::new(AtomicU64::new(0));
    let direct_proof = Arc::new(Mutex::new(DirectProofState::default()));
    let mux_origin = Instant::now();
    let last_quic_rx_ms = Arc::new(AtomicU64::new(0));
    let unanswered_since_ms_plus1 = Arc::new(AtomicU64::new(0));
    let last_relay_rx_kind = Arc::new(AtomicU8::new(RELAY_RX_NONE));
    let relay_qad = Arc::new(Mutex::new(RelayQadState::default()));
    let (stun_tx, stun_rx) = mpsc::channel(64);
    let (probe_tx, probe_rx) = mpsc::channel(1024);
    let ping_ready = Arc::new(Notify::new());
    let (ws_inbound_tx, ws_inbound_rx) = mpsc::channel(512);
    let (masque_inbound_tx, masque_inbound_rx) = mpsc::channel(512);
    let (direct_inbound_tx, direct_inbound_rx) = mpsc::channel(64);
    let (socket_swap_tx, socket_swap_rx) = mpsc::channel(8);
    let (assist_tx, assist_rx) = mpsc::channel(256);
    let ws_was_armed = Arc::new(AtomicBool::new(false));
    let masque_was_armed = Arc::new(AtomicBool::new(false));

    let bypass_if_index = Arc::new(RwLock::new(None));
    let last_bypass_refresh_ms = Arc::new(AtomicU64::new(0));

    let handle = MuxHandle {
        relay_slot: relay_slot.clone(),
        direct_slot: direct_slot.clone(),
        relay: relay.clone(),
        ws_relay: ws_relay.clone(),
        masque_relay: masque_relay.clone(),
        peer_alias: peer_alias.clone(),
        known_direct_candidates: known_direct_candidates.clone(),
        direct_proof: direct_proof.clone(),
        mux_origin,
        last_quic_rx_ms: last_quic_rx_ms.clone(),
        authenticated_rx_progress: Arc::new(AtomicU64::new(0)),
        unanswered_since_ms_plus1: unanswered_since_ms_plus1.clone(),
        last_relay_rx_kind: last_relay_rx_kind.clone(),
        ws_inbound_tx,
        masque_inbound_tx,
        direct_inbound_tx,
        socket_swap_tx,
        bypass_if_index: bypass_if_index.clone(),
        last_bypass_refresh_ms: last_bypass_refresh_ms.clone(),
        relay_qad: relay_qad.clone(),
        assist_rx: Arc::new(Mutex::new(Some(assist_rx))),
        assist_bucket_200ms: Arc::new(AtomicU64::new(0)),
        assist_bucket_bytes: Arc::new(AtomicU64::new(0)),
        path_epoch: path_epoch.clone(),
        cached_transmit_segments: Arc::new(AtomicUsize::new(1)),
        ws_was_armed: ws_was_armed.clone(),
        masque_was_armed: masque_was_armed.clone(),
    };
    let mux = MuxUdpSocket {
        relay_slot,
        direct_slot,
        relay,
        ws_relay,
        masque_relay,
        peer_alias,
        path_epoch,
        direct_proof,
        mux_origin,
        unanswered_since_ms_plus1,
        last_relay_rx_kind,
        ws_inbound_rx: Mutex::new(ws_inbound_rx),
        masque_inbound_rx: Mutex::new(masque_inbound_rx),
        direct_inbound_rx: Mutex::new(direct_inbound_rx),
        socket_swap_rx: Mutex::new(socket_swap_rx),
        stun_tx,
        probe_tx,
        ping_ready: ping_ready.clone(),
        relay_qad,
        assist_tx,
        ws_was_armed,
        masque_was_armed,
        bypass_if_index,
        last_bypass_refresh_ms,
    };
    Ok((mux, handle, MuxChannels { stun_rx, probe_rx, ping_ready }))
}

/// Binds a lightweight ephemeral UDP socket (32 KiB buffers) for Birthday-Attack Symmetric NAT punching.
/// Uses the same dual-stack family as `bind_mux_socket` so `promote_socket` never changes address family.
pub fn bind_aux_udp_socket() -> io::Result<UdpSocket> {
    bind_aux_udp_socket_on(None)
}

/// Binds an auxiliary Birthday-Attack UDP socket, optionally pinned to a physical NIC (TUN bypass).
pub fn bind_aux_udp_socket_on(bypass_if_index: Option<u32>) -> io::Result<UdpSocket> {
    let (sock, _rio_flagged) = bind_dual_stack_tokio(0, 32 * 1024)?;
    if let Some(if_idx) = bypass_if_index {
        let _ = pin_udp_to_interface(&sock, if_idx);
    }
    Ok(sock)
}

/// Pins outbound IPv4 + IPv6 UDP datagrams on `sock` directly to the given OS interface index
/// (Windows `IP_UNICAST_IF` in network byte order + `IPV6_UNICAST_IF` in host byte order).
#[cfg(windows)]
pub fn pin_udp_to_interface(sock: &UdpSocket, if_index: u32) -> io::Result<()> {
    use std::os::windows::io::AsRawSocket;
    #[link(name = "ws2_32")]
    extern "system" {
        fn setsockopt(
            s: usize,
            level: i32,
            optname: i32,
            optval: *const u8,
            optlen: i32,
        ) -> i32;
    }
    const IPPROTO_IP: i32 = 0;
    const IP_UNICAST_IF: i32 = 31;
    const IPPROTO_IPV6: i32 = 41;
    const IPV6_UNICAST_IF: i32 = 31;

    let raw = sock.as_raw_socket() as usize;
    let v4_idx = if_index.to_be();
    let rc4 = unsafe {
        setsockopt(
            raw,
            IPPROTO_IP,
            IP_UNICAST_IF,
            (&v4_idx as *const u32).cast::<u8>(),
            std::mem::size_of::<u32>() as i32,
        )
    };
    let v6_idx = if_index;
    let rc6 = unsafe {
        setsockopt(
            raw,
            IPPROTO_IPV6,
            IPV6_UNICAST_IF,
            (&v6_idx as *const u32).cast::<u8>(),
            std::mem::size_of::<u32>() as i32,
        )
    };
    if rc4 != 0 && rc6 != 0 {
        tracing::warn!(if_index, rc4, rc6, "pin_udp_to_interface failed on both IPv4 and IPv6");
        return Err(io::Error::last_os_error());
    }
    if rc4 != 0 || rc6 != 0 {
        tracing::debug!(if_index, rc4, rc6, "pin_udp_to_interface partial bind (single stack)");
    }
    Ok(())
}

#[cfg(not(windows))]
pub fn pin_udp_to_interface(_sock: &UdpSocket, _if_index: u32) -> io::Result<()> {
    Ok(())
}

/// Resets `IP_UNICAST_IF` / `IPV6_UNICAST_IF` to interface index `0` so the OS default routing
/// table resumes handling outbound datagrams (prevents sockets staying trapped on a dead NIC).
pub fn unpin_udp_interface(sock: &UdpSocket) -> io::Result<()> {
    pin_udp_to_interface(sock, 0)
}

/// Returns `true` if a UDP send error indicates a stale/unreachable/invalid pinned interface.
pub fn is_interface_route_error(err: &io::Error) -> bool {
    if matches!(
        err.kind(),
        io::ErrorKind::NetworkUnreachable
            | io::ErrorKind::HostUnreachable
            | io::ErrorKind::AddrNotAvailable
    ) {
        return true;
    }
    match err.raw_os_error() {
        // Windows Winsock: WSAEINVAL (10022), WSAEADDRNOTAVAIL (10049), WSAENETDOWN (10050),
        // WSAENETUNREACH (10051), WSAEHOSTDOWN (10064), WSAEHOSTUNREACH (10065),
        // ERROR_NETWORK_UNREACHABLE (1231)
        #[cfg(windows)]
        Some(10022 | 10049 | 10050 | 10051 | 10064 | 10065 | 1231) => true,
        // Linux / macOS / BSD: ENETUNREACH, EHOSTUNREACH, ENETDOWN, EADDRNOTAVAIL
        #[cfg(unix)]
        Some(49 | 50 | 51 | 65 | 99 | 100 | 101 | 113) => true,
        _ => false,
    }
}

fn refresh_bypass_binding_on_error(
    relay_slot: &RwLock<SocketSlot>,
    direct_slot: &RwLock<Option<SocketSlot>>,
    bypass_if_index: &RwLock<Option<u32>>,
    last_bypass_refresh_ms: &AtomicU64,
    mux_origin: Instant,
    target: SocketAddr,
    err: &io::Error,
) -> bool {
    if !is_interface_route_error(err) {
        return false;
    }
    let Some(current_if) = *bypass_if_index.read().unwrap() else {
        return false;
    };
    // Rate-limit routing table re-reads to at most once per 500ms during probe bursts.
    let now_ms = (mux_origin.elapsed().as_millis() as u64).saturating_add(1);
    let prev_ms = last_bypass_refresh_ms.load(Ordering::Relaxed);
    if prev_ms != 0 && now_ms.saturating_sub(prev_ms) < 500 {
        return false;
    }
    if last_bypass_refresh_ms
        .compare_exchange(prev_ms, now_ms, Ordering::AcqRel, Ordering::Relaxed)
        .is_err()
    {
        return false;
    }
    let target_unwrapped = unwrap_v4_mapped(target);
    let error_on_ipv4 = target_unwrapped.is_ipv4();
    match nic::refresh_tun_bypass_if_index(current_if, error_on_ipv4) {
        nic::TunBypassRefresh::Keep(_) => false,
        nic::TunBypassRefresh::Rebind(new_idx) => {
            let relay_sock = relay_slot.read().unwrap().sock.clone();
            let res = pin_udp_to_interface(&relay_sock, new_idx);
            if let Some(ref d) = *direct_slot.read().unwrap() {
                let _ = pin_udp_to_interface(&d.sock, new_idx);
            }
            if res.is_ok() {
                *bypass_if_index.write().unwrap() = Some(new_idx);
                tracing::info!(
                    old_if = current_if,
                    new_if = new_idx,
                    error = %err,
                    "Auto-refreshed stale UDP physical NIC bypass binding"
                );
                true
            } else {
                let _ = unpin_udp_interface(&relay_sock);
                if let Some(ref d) = *direct_slot.read().unwrap() {
                    let _ = unpin_udp_interface(&d.sock);
                }
                *bypass_if_index.write().unwrap() = None;
                tracing::warn!(
                    old_if = current_if,
                    new_if = new_idx,
                    "Re-pinning UDP bypass failed; unbound to default route"
                );
                true
            }
        }
        nic::TunBypassRefresh::Unbind => {
            let relay_sock = relay_slot.read().unwrap().sock.clone();
            let _ = unpin_udp_interface(&relay_sock);
            if let Some(ref d) = *direct_slot.read().unwrap() {
                let _ = unpin_udp_interface(&d.sock);
            }
            *bypass_if_index.write().unwrap() = None;
            tracing::info!(
                old_if = current_if,
                %target_unwrapped,
                error = %err,
                "Unbound stale/unreachable UDP physical NIC bypass back to default route"
            );
            true
        }
    }
}

fn apply_low_latency_dscp(sock: &socket2::Socket, is_v6: bool) {
    // DSCP AF41 (34 << 2 = 0x88): maps UDP real-time media/control onto Wi-Fi WMM AC_VI hardware
    // priority queue, cutting LAN/Wi-Fi contention jitter by 3-12ms. Best-effort: ignored if OS denies.
    const DSCP_AF41_TOS: u32 = 0x88;
    let _ = sock.set_tos(DSCP_AF41_TOS);
    #[cfg(any(target_os = "linux", target_os = "android"))]
    if is_v6 {
        let _ = sock.set_tclass_v6(DSCP_AF41_TOS);
    }
    #[cfg(any(target_os = "ios", target_os = "macos"))]
    if is_v6 {
        use std::os::unix::io::AsRawFd;
        extern "C" {
            fn setsockopt(fd: i32, level: i32, name: i32, value: *const u8, len: u32) -> i32;
        }
        const IPPROTO_IPV6: i32 = 41;
        const IPV6_TCLASS: i32 = 36;
        let tclass: i32 = DSCP_AF41_TOS as i32;
        unsafe {
            let _ = setsockopt(
                sock.as_raw_fd(),
                IPPROTO_IPV6,
                IPV6_TCLASS,
                (&tclass as *const i32).cast::<u8>(),
                std::mem::size_of::<i32>() as u32,
            );
        }
    }
    #[cfg(not(any(target_os = "linux", target_os = "android", target_os = "ios", target_os = "macos")))]
    let _ = is_v6;
}

/// Darwin/iOS rejects `SO_RCVBUF`/`SO_SNDBUF` above `kern.ipc.maxsockbuf` with ENOBUFS instead
/// of clamping (leaving sockets stuck at ~42-196 KiB and dropping 30+ Mbps LAN bursts). Step down
/// cleanly until the OS accepts the largest buffer it allows.
fn set_udp_buffers_best_effort(sock: &socket2::Socket, target_bytes: usize) {
    let steps = [
        target_bytes,
        4 * 1024 * 1024,
        2 * 1024 * 1024,
        1024 * 1024,
        512 * 1024,
        384 * 1024,
        256 * 1024,
    ];
    for sz in steps {
        if sz <= target_bytes && sock.set_recv_buffer_size(sz).is_ok() {
            break;
        }
    }
    for sz in steps {
        if sz <= target_bytes && sock.set_send_buffer_size(sz).is_ok() {
            break;
        }
    }
}

fn set_udp_sockref_buffers_best_effort(sock: &socket2::SockRef<'_>, target_bytes: usize) {
    let steps = [
        target_bytes,
        4 * 1024 * 1024,
        2 * 1024 * 1024,
        1024 * 1024,
        512 * 1024,
    ];
    for sz in steps {
        if sz <= target_bytes && sock.set_recv_buffer_size(sz).is_ok() {
            break;
        }
    }
    for sz in steps {
        if sz <= target_bytes && sock.set_send_buffer_size(sz).is_ok() {
            break;
        }
    }
}

fn bind_dual_stack_std_plain(port: u16, buf_bytes: usize) -> io::Result<std::net::UdpSocket> {
    use socket2::{Domain, Protocol, Socket, Type};
    // Try dual-stack IPv6 first so one single UDP port speaks BOTH IPv4 and Public IPv6!
    if let Ok(sock) = Socket::new(Domain::IPV6, Type::DGRAM, Some(Protocol::UDP)) {
        if sock.set_only_v6(false).is_ok() {
            set_udp_buffers_best_effort(&sock, buf_bytes);
            apply_low_latency_dscp(&sock, true);
            let addr = SocketAddr::new(IpAddr::V6(Ipv6Addr::UNSPECIFIED), port);
            if sock.bind(&addr.into()).is_ok() {
                return Ok(sock.into());
            }
        }
    }
    // Fallback to IPv4-only if OS disabled IPv6 stack.
    let sock = Socket::new(Domain::IPV4, Type::DGRAM, Some(Protocol::UDP))?;
    set_udp_buffers_best_effort(&sock, buf_bytes);
    apply_low_latency_dscp(&sock, false);
    let addr = SocketAddr::new(IpAddr::V4(Ipv4Addr::UNSPECIFIED), port);
    sock.bind(&addr.into())?;
    Ok(sock.into())
}

/// Windows Winsock2 内核边界说明：
/// 在 Windows 11 Winsock2 上，使用 `WSA_FLAG_REGISTERED_IO` 创建的 UDP 套接字存在以下内核限制：
/// 1. 调用 `set_nonblocking(true)`（底层 `ioctlsocket(FIONBIO)`）会返回 `WSAEOPNOTSUPP (10045)`；
/// 2. 调用 `quinn::udp::UdpSocketState::new`（底层设置 `UDP_SEND_MSG_SIZE` GSO 等选项）也会返回 `WSAEOPNOTSUPP (10045)`；
/// 3. 若绕过非阻塞检查手工构造 `WSA_FLAG_REGISTERED_IO` 槽位并在运行期触发 `latch_fallback()` 释放 `RioRecvEngine`，
///    同一 `WSA_FLAG_REGISTERED_IO` 句柄上再调用标准 `try_recv_from` / `recv_from`（`drain_socket_batch`）仍收不到任何包（返回 `WouldBlock`）。
/// 因此 `bind_dual_stack_tokio` 在 `try_bind_rio_dual_stack_std` 拒绝 `FIONBIO` 时会自动保持纯 `socket2` + GSO；
/// 对于运行期已存在的 `WSA_FLAG_REGISTERED_IO` 槽位，一旦发生 `latch_fallback()`，必须由 `rebind_plain_fallback_*_slot`
/// 先释放旧 `WSA_FLAG_REGISTERED_IO` 句柄并在同端口原地重绑纯 `socket2` 非阻塞套接字，以恢复 `drain_socket_batch` 与 GSO。
#[cfg(windows)]
fn try_bind_rio_dual_stack_std(port: u16, buf_bytes: usize) -> io::Result<std::net::UdpSocket> {
    if let Ok(raw_v6) = crate::win_rio::create_rio_raw_udp_socket(true) {
        let sock = socket2::Socket::from(raw_v6);
        if sock.set_only_v6(false).is_ok() {
            set_udp_buffers_best_effort(&sock, buf_bytes);
            apply_low_latency_dscp(&sock, true);
            let addr = SocketAddr::new(IpAddr::V6(Ipv6Addr::UNSPECIFIED), port);
            if sock.bind(&addr.into()).is_ok() {
                let std_sock: std::net::UdpSocket = sock.into();
                if std_sock.set_nonblocking(true).is_ok() {
                    return Ok(std_sock);
                }
            }
        }
    }
    let raw_v4 = crate::win_rio::create_rio_raw_udp_socket(false)?;
    let sock = socket2::Socket::from(raw_v4);
    set_udp_buffers_best_effort(&sock, buf_bytes);
    apply_low_latency_dscp(&sock, false);
    let addr = SocketAddr::new(IpAddr::V4(Ipv4Addr::UNSPECIFIED), port);
    sock.bind(&addr.into())?;
    let std_sock: std::net::UdpSocket = sock.into();
    std_sock.set_nonblocking(true)?;
    Ok(std_sock)
}

/// 在原地址与端口上构造全新的纯 `socket2` 非阻塞 UDP 套接字（带 `SO_REUSEADDR`、`4 MiB` 缓冲、DSCP 与可选物理网卡绑定），
/// 用于在 RIO 永久闩锁回落时替换原 `WSA_FLAG_REGISTERED_IO` 句柄并同步恢复 `UdpSocketState` GSO 能力。
fn bind_plain_fallback_socket(
    old_addr: SocketAddr,
    buf_bytes: usize,
    bypass_if_index: Option<u32>,
) -> io::Result<(Arc<UdpSocket>, SocketAddr)> {
    use socket2::{Domain, Protocol, Socket, Type};

    let std_sock: std::net::UdpSocket = if old_addr.is_ipv6() && old_addr.ip().is_unspecified() {
        let mut bound = None;
        if let Ok(sock) = Socket::new(Domain::IPV6, Type::DGRAM, Some(Protocol::UDP)) {
            let _ = sock.set_reuse_address(true);
            if sock.set_only_v6(false).is_ok() {
                set_udp_buffers_best_effort(&sock, buf_bytes);
                apply_low_latency_dscp(&sock, true);
                if sock.bind(&old_addr.into()).is_ok() {
                    bound = Some(sock.into());
                }
            }
        }
        match bound {
            Some(s) => s,
            None => {
                let sock = Socket::new(Domain::IPV4, Type::DGRAM, Some(Protocol::UDP))?;
                let _ = sock.set_reuse_address(true);
                set_udp_buffers_best_effort(&sock, buf_bytes);
                apply_low_latency_dscp(&sock, false);
                let v4_addr = SocketAddr::new(IpAddr::V4(Ipv4Addr::UNSPECIFIED), old_addr.port());
                sock.bind(&v4_addr.into())?;
                sock.into()
            }
        }
    } else {
        let domain = Domain::for_address(old_addr);
        let sock = Socket::new(domain, Type::DGRAM, Some(Protocol::UDP))?;
        let _ = sock.set_reuse_address(true);
        set_udp_buffers_best_effort(&sock, buf_bytes);
        apply_low_latency_dscp(&sock, old_addr.is_ipv6());
        sock.bind(&old_addr.into())?;
        sock.into()
    };

    std_sock.set_nonblocking(true)?;
    let tokio_sock = UdpSocket::from_std(std_sock)?;
    if let Some(if_idx) = bypass_if_index {
        let _ = pin_udp_to_interface(&tokio_sock, if_idx);
    }
    let new_addr = tokio_sock.local_addr()?;
    Ok((Arc::new(tokio_sock), new_addr))
}

/// 当 `relay_slot` 为 `WSA_FLAG_REGISTERED_IO` 且已触发 `latch_fallback()` 时，
/// 先以轻量占位槽位换出并 `drop` 旧句柄（彻底关闭原 OS socket），再在原端口原地重绑纯 `socket2` 非阻塞套接字。
fn rebind_plain_fallback_relay_slot(
    relay_slot: &RwLock<SocketSlot>,
    bypass_if_index: Option<u32>,
) -> io::Result<bool> {
    {
        let guard = relay_slot.read().unwrap();
        if !(guard.rio.is_rio_socket_flagged() && guard.rio.is_latched_fallback()) {
            return Ok(false);
        }
    }

    let placeholder_std = bind_dual_stack_std_plain(0, 4096)?;
    placeholder_std.set_nonblocking(true)?;
    let placeholder_addr = placeholder_std.local_addr()?;
    let placeholder_sock = Arc::new(UdpSocket::from_std(placeholder_std)?);
    let placeholder_slot = SocketSlot::new(placeholder_sock, placeholder_addr);
    placeholder_slot.rio.latch_fallback();

    let mut guard = relay_slot.write().unwrap();
    if !(guard.rio.is_rio_socket_flagged() && guard.rio.is_latched_fallback()) {
        return Ok(false);
    }

    let old_addr = guard.local_addr;
    let old_slot = std::mem::replace(&mut *guard, placeholder_slot);
    // 必须先 drop 旧 `SocketSlot` 关闭 `WSA_FLAG_REGISTERED_IO` 句柄，防止 Windows 将包继续投递给旧句柄
    drop(old_slot);

    match bind_plain_fallback_socket(old_addr, 4 * 1024 * 1024, bypass_if_index) {
        Ok((plain_sock, new_addr)) => {
            let new_slot = SocketSlot::new(plain_sock, new_addr);
            new_slot.rio.latch_fallback();
            *guard = new_slot;
            tracing::info!(
                %old_addr,
                %new_addr,
                "Rebound RIO-latched relay_slot onto plain socket2 with GSO restored"
            );
            Ok(true)
        }
        Err(e) => {
            tracing::warn!(
                error = %e,
                %old_addr,
                "Failed to rebind RIO-latched relay_slot to original port"
            );
            Err(e)
        }
    }
}

/// 当 `direct_slot` 为 `WSA_FLAG_REGISTERED_IO` 且已触发 `latch_fallback()` 时，
/// 先释放原 `WSA_FLAG_REGISTERED_IO` 句柄，再在原端口原地重绑纯 `socket2` 非阻塞套接字。
fn rebind_plain_fallback_direct_slot(
    direct_slot: &RwLock<Option<SocketSlot>>,
    bypass_if_index: Option<u32>,
) -> io::Result<bool> {
    {
        let guard = direct_slot.read().unwrap();
        let needs = guard
            .as_ref()
            .is_some_and(|s| s.rio.is_rio_socket_flagged() && s.rio.is_latched_fallback());
        if !needs {
            return Ok(false);
        }
    }

    let mut guard = direct_slot.write().unwrap();
    let needs = guard
        .as_ref()
        .is_some_and(|s| s.rio.is_rio_socket_flagged() && s.rio.is_latched_fallback());
    if !needs {
        return Ok(false);
    }

    let old_slot = guard.take().expect("checked above");
    let old_addr = old_slot.local_addr;
    drop(old_slot);

    match bind_plain_fallback_socket(old_addr, 4 * 1024 * 1024, bypass_if_index) {
        Ok((plain_sock, new_addr)) => {
            let new_slot = SocketSlot::new(plain_sock, new_addr);
            new_slot.rio.latch_fallback();
            *guard = Some(new_slot);
            tracing::info!(
                %old_addr,
                %new_addr,
                "Rebound RIO-latched direct_slot onto plain socket2 with GSO restored"
            );
            Ok(true)
        }
        Err(e) => {
            tracing::warn!(
                error = %e,
                %old_addr,
                "Failed to rebind RIO-latched direct_slot to original port"
            );
            Err(e)
        }
    }
}

fn bind_dual_stack_tokio(port: u16, buf_bytes: usize) -> io::Result<(UdpSocket, bool)> {
    #[cfg(windows)]
    if !crate::win_rio::is_win_rio_disabled() {
        match try_bind_rio_dual_stack_std(port, buf_bytes).and_then(UdpSocket::from_std) {
            Ok(sock) => return Ok((sock, true)),
            Err(e) => {
                tracing::debug!(
                    error = %e,
                    port,
                    "WSA_FLAG_REGISTERED_IO socket creation/conversion unsupported on host; falling back to socket2"
                );
            }
        }
    }
    let std_sock = bind_dual_stack_std_plain(port, buf_bytes)?;
    std_sock.set_nonblocking(true)?;
    let sock = UdpSocket::from_std(std_sock)?;
    Ok((sock, false))
}

pub struct MuxUdpSocket {
    relay_slot: Arc<RwLock<SocketSlot>>,
    direct_slot: Arc<RwLock<Option<SocketSlot>>>,
    relay: Arc<RwLock<Option<RelayRoute>>>,
    ws_relay: Arc<RwLock<Option<WsRelayRoute>>>,
    masque_relay: Arc<RwLock<Option<MasqueRelayRoute>>>,
    peer_alias: Arc<RwLock<Option<PeerAliasState>>>,
    path_epoch: Arc<AtomicU64>,
    direct_proof: Arc<Mutex<DirectProofState>>,
    mux_origin: Instant,
    unanswered_since_ms_plus1: Arc<AtomicU64>,
    last_relay_rx_kind: Arc<AtomicU8>,
    ws_inbound_rx: Mutex<mpsc::Receiver<Vec<u8>>>,
    masque_inbound_rx: Mutex<mpsc::Receiver<Vec<u8>>>,
    direct_inbound_rx: Mutex<mpsc::Receiver<(SocketAddr, Vec<u8>)>>,
    socket_swap_rx: Mutex<mpsc::Receiver<()>>,
    stun_tx: mpsc::Sender<DemuxPacket>,
    probe_tx: mpsc::Sender<DemuxPacket>,
    ping_ready: Arc<Notify>,
    relay_qad: Arc<Mutex<RelayQadState>>,
    assist_tx: mpsc::Sender<Vec<u8>>,
    ws_was_armed: Arc<AtomicBool>,
    masque_was_armed: Arc<AtomicBool>,
    bypass_if_index: Arc<RwLock<Option<u32>>>,
    last_bypass_refresh_ms: Arc<AtomicU64>,
}

fn sanitize_direct_src_ip(
    raw_peer: SocketAddr,
    normalized_dst: SocketAddr,
    src_ip: Option<IpAddr>,
) -> Option<IpAddr> {
    if raw_peer.is_ipv4() != normalized_dst.is_ipv4() {
        return None;
    }
    match (src_ip, normalized_dst) {
        (Some(IpAddr::V4(_)), SocketAddr::V4(_)) => src_ip,
        (Some(IpAddr::V6(v6)), SocketAddr::V6(dst_v6))
            if v6.to_ipv4_mapped().is_none() == dst_v6.ip().to_ipv4_mapped().is_none() =>
        {
            src_ip
        }
        _ => None,
    }
}

fn is_gso_unsupported_error(err: &io::Error) -> bool {
    if matches!(
        err.kind(),
        io::ErrorKind::InvalidInput | io::ErrorKind::Unsupported
    ) {
        return true;
    }
    #[cfg(windows)]
    {
        // WSAEINVAL (10022), WSAEMSGSIZE (10040), WSAENOPROTOOPT (10042), WSAEOPNOTSUPP (10045)
        return matches!(err.raw_os_error(), Some(10022 | 10040 | 10042 | 10045));
    }
    #[cfg(all(unix, any(target_os = "linux", target_os = "android")))]
    {
        // EINVAL (22), EIO (5), EMSGSIZE (90), EOPNOTSUPP (95)
        return matches!(err.raw_os_error(), Some(22 | 5 | 90 | 95));
    }
    #[cfg(all(unix, not(any(target_os = "linux", target_os = "android"))))]
    {
        // EINVAL (22), EIO (5), EMSGSIZE (40), EOPNOTSUPP (45 on Darwin/BSD)
        return matches!(err.raw_os_error(), Some(22 | 5 | 40 | 45));
    }
    #[cfg(not(any(windows, unix)))]
    {
        false
    }
}

impl MuxUdpSocket {
    fn refresh_bypass_on_error(&self, target: SocketAddr, err: &io::Error) -> bool {
        refresh_bypass_binding_on_error(
            &self.relay_slot,
            &self.direct_slot,
            &self.bypass_if_index,
            &self.last_bypass_refresh_ms,
            self.mux_origin,
            target,
            err,
        )
    }

    fn try_send_datagram(&self, sock: &UdpSocket, payload: &[u8], target: SocketAddr) -> io::Result<()> {
        match sock.try_send_to(payload, target) {
            Ok(_) => Ok(()),
            Err(e) if e.kind() == io::ErrorKind::WouldBlock => Err(e),
            Err(e) if is_interface_route_error(&e) && self.refresh_bypass_on_error(target, &e) => {
                match sock.try_send_to(payload, target) {
                    Ok(_) => Ok(()),
                    Err(e2) if e2.kind() == io::ErrorKind::WouldBlock => Err(e2),
                    Err(e2) => {
                        tracing::debug!(error = %e2, %target, "Absorbing UDP send error after bypass refresh");
                        Ok(())
                    }
                }
            }
            Err(e) => {
                // UDP is best-effort: a single unreachable IPv6/TUN/VPN address must NOT
                // abort `quinn::Connecting` in 0ms and force premature fallback to Relay!
                tracing::debug!(error = %e, %target, "Absorbing transient UDP send error");
                Ok(())
            }
        }
    }

    fn send_direct_transmit(
        &self,
        slot: &SocketSlot,
        raw_peer: SocketAddr,
        transmit: &Transmit<'_>,
        allow_gso: bool,
    ) -> io::Result<()> {
        let dst = normalize_target(slot.local_addr, raw_peer);
        if let Some(seg_size) = transmit.segment_size.filter(|&s| s > 0) {
            if allow_gso
                && !gso_disabled_by_env()
                && !slot.gso_disabled.load(Ordering::Acquire)
            {
                if let Some(ref state) = slot.udp_state {
                    let direct_transmit = Transmit {
                        destination: dst,
                        ecn: transmit.ecn,
                        contents: transmit.contents,
                        segment_size: Some(seg_size),
                        src_ip: sanitize_direct_src_ip(raw_peer, dst, transmit.src_ip),
                    };
                    match slot.sock.try_io(tokio::io::Interest::WRITABLE, || {
                        state.try_send((&*slot.sock).into(), &direct_transmit)
                    }) {
                        Ok(()) => return Ok(()),
                        Err(e) if e.kind() == io::ErrorKind::WouldBlock => return Err(e),
                        Err(e) if is_gso_unsupported_error(&e) => {
                            slot.gso_disabled.store(true, Ordering::Release);
                            tracing::warn!(
                                error = %e,
                                %dst,
                                seg_size,
                                "UDP GSO unsupported on socket; persisting gso_disabled and falling back to single-segment sends"
                            );
                        }
                        Err(e) => {
                            if is_interface_route_error(&e) {
                                let _ = self.refresh_bypass_on_error(raw_peer, &e);
                            }
                            // Never silently swallow a failed GSO batch (e.g. WSAENOBUFS 10055):
                            // fall through to single-segment sends so Quinn doesn't count all
                            // segments as sent while 0 actually left the NIC!
                            tracing::debug!(
                                error = %e,
                                %dst,
                                seg_size,
                                "Transient GSO UDP send error; falling back to single-segment sends"
                            );
                        }
                    }
                }
            }
            for chunk in transmit.contents.chunks(seg_size) {
                self.try_send_datagram(&slot.sock, chunk, dst)?;
            }
            return Ok(());
        }
        if let Some(ref state) = slot.udp_state {
            let direct_transmit = Transmit {
                destination: dst,
                ecn: transmit.ecn,
                contents: transmit.contents,
                segment_size: None,
                src_ip: sanitize_direct_src_ip(raw_peer, dst, transmit.src_ip),
            };
            match slot.sock.try_io(tokio::io::Interest::WRITABLE, || {
                state.try_send((&*slot.sock).into(), &direct_transmit)
            }) {
                Ok(()) => return Ok(()),
                Err(e) if e.kind() == io::ErrorKind::WouldBlock => return Err(e),
                Err(e) if is_interface_route_error(&e) && self.refresh_bypass_on_error(raw_peer, &e) => {
                    return self.try_send_datagram(&slot.sock, transmit.contents, dst);
                }
                Err(e) => {
                    tracing::debug!(error = %e, %dst, "Absorbing transient UDP send error");
                    return Ok(());
                }
            }
        }
        self.try_send_datagram(&slot.sock, transmit.contents, dst)
    }

    fn send_udp_relay_chunk(
        &self,
        relay_slot: &SocketSlot,
        route: &RelayRoute,
        payload: &[u8],
    ) -> io::Result<()> {
        let total = RELAY_HEADER_LEN + payload.len();
        let dst = normalize_target(relay_slot.local_addr, route.server_addr);
        if total <= STACK_RELAY_BUF_LEN {
            let mut stack_buf = [0u8; STACK_RELAY_BUF_LEN];
            stack_buf[0] = MAGIC_RELAY;
            stack_buf[1..RELAY_HEADER_LEN].copy_from_slice(&route.session_token);
            stack_buf[RELAY_HEADER_LEN..total].copy_from_slice(payload);
            self.try_send_datagram(&relay_slot.sock, &stack_buf[..total], dst)
        } else {
            let mut buf = BytesMut::with_capacity(total);
            buf.put_u8(MAGIC_RELAY);
            buf.extend_from_slice(&route.session_token);
            buf.extend_from_slice(payload);
            let frame = buf.freeze();
            self.try_send_datagram(&relay_slot.sock, &frame, dst)
        }
    }

    /// Sends one `Transmit` over the exact physical socket appropriate for `target`:
    /// - `Direct`: uses `direct_slot` if installed, else `relay_slot` (with GSO only when `allow_gso`)
    /// - `UdpRelay`: ALWAYS uses `relay_slot`, splitting `segment_size` defensively so every packet carries `[0x03 | 16B token]`
    /// - `WsRelay`: dispatches onto signaling/CF WS relay tunnel, splitting `segment_size` defensively
    fn send_via_target(
        &self,
        relay_slot: &SocketSlot,
        direct_slot: Option<&SocketSlot>,
        target: &PhysicalTarget,
        transmit: &Transmit<'_>,
        allow_gso: bool,
    ) -> io::Result<()> {
        match target {
            PhysicalTarget::Direct(peer) => {
                let slot = direct_slot.unwrap_or(relay_slot);
                self.send_direct_transmit(slot, *peer, transmit, allow_gso)
            }
            PhysicalTarget::UdpRelay(route) => {
                if let Some(seg_size) = transmit.segment_size.filter(|&s| s > 0) {
                    for chunk in transmit.contents.chunks(seg_size) {
                        self.send_udp_relay_chunk(relay_slot, route, chunk)?;
                    }
                    Ok(())
                } else {
                    self.send_udp_relay_chunk(relay_slot, route, transmit.contents)
                }
            }
            PhysicalTarget::WsRelay => {
                if let Some(ws) = self.ws_relay.read().unwrap().as_ref() {
                    if let Some(seg_size) = transmit.segment_size.filter(|&s| s > 0) {
                        for chunk in transmit.contents.chunks(seg_size) {
                            let _ = ws.sig_tx.try_send_ws_relay(&ws.session_id_16, chunk);
                        }
                    } else {
                        let _ = ws
                            .sig_tx
                            .try_send_ws_relay(&ws.session_id_16, transmit.contents);
                    }
                }
                Ok(())
            }
            PhysicalTarget::MasqueRelay => {
                if let Some(mr) = self.masque_relay.read().unwrap().as_ref() {
                    if let Some(seg_size) = transmit.segment_size.filter(|&s| s > 0) {
                        for chunk in transmit.contents.chunks(seg_size) {
                            if let Err(e) = mr.handle.try_send_inner_datagram(chunk) {
                                tracing::debug!(
                                    error = %e,
                                    len = chunk.len(),
                                    "MASQUE relay inner datagram send error"
                                );
                            }
                        }
                    } else if let Err(e) = mr.handle.try_send_inner_datagram(transmit.contents) {
                        tracing::debug!(
                            error = %e,
                            len = transmit.contents.len(),
                            "MASQUE relay inner datagram send error"
                        );
                    }
                }
                Ok(())
            }
        }
    }

    /// Processes a single raw UDP datagram read from `slot` into `buf_out` / `meta_out`.
    /// Returns `true` if a QUIC packet was delivered into `buf_out[..]` & `meta_out`,
    /// or `false` if it was a control/STUN/Probe/PMTU/QAD packet consumed internally.
    fn process_udp_packet(
        &self,
        slot: &SocketSlot,
        from_raw: SocketAddr,
        buf_out: &mut [u8],
        len: usize,
        meta_out: &mut RecvMeta,
    ) -> bool {
        if len == 0 {
            return false;
        }
        let from = unwrap_v4_mapped(from_raw);
        let filled = &buf_out[..len];
        let first = filled[0];
        // 1) STUN response / request -> demux to STUN channel
        if stun::is_stun_packet(filled) {
            let _ = self.stun_tx.try_send(DemuxPacket {
                from,
                data: filled.to_vec(),
            });
            return false;
        }

        // 2) Qlink P2P / Disco Probe packet (26B compact or 1200B RFC 9000 MTU-safe PING/PONG)
        if first == MAGIC_PROBE && (len == 26 || len == 1200) && matches!(filled[1], 0x01 | 0x02) {
            if filled[1] == 0x02 {
                let alias_guard = self.peer_alias.read().unwrap();
                if let Some(alias) = alias_guard.as_ref() {
                    if matches!(alias.active, PhysicalTarget::Direct(p) if p == from) {
                        let direct_slot = self.direct_slot.read().unwrap();
                        let confirm = |current: &SocketSlot| {
                            if slot.generation == current.generation {
                                self.direct_proof.lock().unwrap().confirm(
                                    DirectStamp { switch_count: alias.switch_count, slot: current.generation, peer: from },
                                    filled, Instant::now());
                            }
                        };
                        match direct_slot.as_ref() {
                            Some(current) => confirm(current),
                            None => confirm(&self.relay_slot.read().unwrap()),
                        }
                    }
                }
            }
            let queued = self.probe_tx.try_send(DemuxPacket {
                from,
                data: filled.to_vec(),
            });
            if queued.is_ok() && filled[1] == 0x01 {
                self.ping_ready.notify_one();
            }
            return false;
        }

        // 2.5) Phase 2.3 DF-PMTU probe request -> non-amplifying 12B ACK echo
        if first == MAGIC_PMTU
            && (1200..=1500).contains(&len)
            && filled[1] == PMTU_KIND_REQ
            && filled[10..18] == [0xA5; 8]
        {
            let mut ack = [0u8; PMTU_ACK_LEN];
            ack[0] = MAGIC_PMTU;
            ack[1] = PMTU_KIND_ACK;
            ack[2..10].copy_from_slice(&filled[2..10]);
            ack[10..12].copy_from_slice(&(len as u16).to_be_bytes());
            let _ = slot
                .sock
                .try_send_to(&ack, normalize_target(slot.local_addr, from_raw));
            return false;
        }

        // 2.8) M4 Relay QAD observed-address echo (`0x05`, exact 24B v4 / 36B v6)
        if first == MAGIC_RELAY_QAD {
            if let Some((token, observed)) = parse_relay_qad_echo(filled) {
                let current = self.relay_slot.read().unwrap();
                if slot.generation == current.generation {
                    self.relay_qad.lock().unwrap().accept(from, token, current.generation, observed, Instant::now());
                }
                return false;
            }
        }

        // 2.9) P4 Decoupled E2EE BGP Assist side-channel (`0x06`):
        // Validates 16-byte session token against `armed_relay` or `relay`, strips header,
        // and forwards directly to `assist_tx` WITHOUT touching `quinn` or triggering relay flip-back!
        // Only consumes packets whose 16B session token matches; unrecognized packets fall through so
        // RFC 9287 QUIC Fixed-Bit-greased peers can never lose QUIC packets on `0x06`.
        if first == MAGIC_ASSIST && len > RELAY_HEADER_LEN {
            let token_slice = &filled[1..RELAY_HEADER_LEN];
            let token_ok = self
                .peer_alias
                .read()
                .unwrap()
                .as_ref()
                .and_then(|a| a.armed_relay.as_ref())
                .is_some_and(|r| unwrap_v4_mapped(r.server_addr) == from && r.session_token.as_slice() == token_slice)
                || self
                    .relay
                    .read()
                    .unwrap()
                    .as_ref()
                    .is_some_and(|r| unwrap_v4_mapped(r.server_addr) == from && r.session_token.as_slice() == token_slice);
            let token_ok = token_ok && slot.generation == self.relay_slot.read().unwrap().generation;
            if token_ok {
                let _ = self.assist_tx.try_send(filled[RELAY_HEADER_LEN..].to_vec());
                return false;
            }
        }

        // 3) Qlink Relay Envelope -> unwrap 17B header & map to logical/virtual peer addr for quinn.
        // Only consumes packets whose 16B session token matches an active/armed relay route.
        if first == MAGIC_RELAY && len > RELAY_HEADER_LEN {
            let token_slice = &filled[1..RELAY_HEADER_LEN];
            let mut matched_peer: Option<SocketAddr> = None;
            let mut rescue_epoch = None;

            if let Some(alias) = self.peer_alias.read().unwrap().as_ref() {
                let token_ok = alias
                    .armed_relay
                    .as_ref()
                    .is_some_and(|r| unwrap_v4_mapped(r.server_addr) == from && r.session_token.as_slice() == token_slice)
                    && slot.generation == self.relay_slot.read().unwrap().generation;
                if token_ok {
                    let now = Instant::now();
                    let in_overlap = now < alias.rescue_guard_until
                        || alias
                            .dual_send
                            .as_ref()
                            .is_some_and(|(_, until)| now < *until);
                    if matches!(alias.active, PhysicalTarget::Direct(_)) && !in_overlap {
                        rescue_epoch = Some(alias.switch_count);
                    }
                    matched_peer = Some(alias.logical_peer);
                }
            }

            if let Some(rescue_epoch) = rescue_epoch {
                if let Some(alias) = self.peer_alias.write().unwrap().as_mut() {
                    let now = Instant::now();
                    let in_overlap = now < alias.rescue_guard_until
                        || alias
                            .dual_send
                            .as_ref()
                            .is_some_and(|(_, until)| now < *until);
                    if alias.switch_count == rescue_epoch && matches!(alias.active, PhysicalTarget::Direct(_)) && !in_overlap {
                        if let Some(armed) = alias.armed_relay.clone().filter(|r|
                            unwrap_v4_mapped(r.server_addr) == from && r.session_token.as_slice() == token_slice
                                && slot.generation == self.relay_slot.read().unwrap().generation) {
                            alias.active = PhysicalTarget::UdpRelay(armed);
                            alias.dual_send = None;
                            alias.rescued_to_relay = true;
                            alias.switch_count = alias.switch_count.saturating_add(1);
                            self.path_epoch.fetch_add(1, Ordering::AcqRel);
                            tracing::warn!(
                                logical_peer = %alias.logical_peer,
                                switch_count = alias.switch_count,
                                "Unilateral Relay Token self-rescue triggered on inbound 0x03 packet"
                            );
                        }
                    }
                }
            }

            if matched_peer.is_none() {
                matched_peer = self.relay.read().unwrap().as_ref().and_then(|route| {
                    if token_slice == route.session_token.as_slice()
                        && unwrap_v4_mapped(route.server_addr) == from
                        && slot.generation == self.relay_slot.read().unwrap().generation
                    {
                        Some(route.virtual_peer)
                    } else {
                        None
                    }
                });
            }

            if let Some(virtual_peer) = matched_peer {
                self.last_relay_rx_kind.store(RELAY_RX_UDP, Ordering::Release);
                let payload_len = len - RELAY_HEADER_LEN;
                buf_out.copy_within(RELAY_HEADER_LEN..len, 0);
                let addr = normalize_target(slot.local_addr, virtual_peer);
                *meta_out = RecvMeta {
                    addr,
                    len: payload_len,
                    stride: payload_len,
                    ecn: None,
                    dst_ip: None,
                };
                return true;
            }
        }

        // 4) Logical address translation only. Quinn authenticates the payload after
        // demux. Raw packets cannot confirm a Direct path, heal the alias, or reset
        // the authenticated progress/blackhole watchdog.
        let mut effective_addr = from_raw;
        if let Some(alias) = self.peer_alias.read().unwrap().as_ref() {
            let matches_direct = matches!(alias.active, PhysicalTarget::Direct(p) if p == from)
                || alias.known_direct == Some(from)
                || alias.known_direct_v4 == Some(from)
                || alias.known_direct_v6 == Some(from)
                || alias.logical_peer == from;
            if matches_direct {
                effective_addr = normalize_target(slot.local_addr, alias.logical_peer);
            }
        }
        *meta_out = RecvMeta {
            addr: effective_addr,
            len,
            stride: meta_out.stride.max(1).min(len),
            ecn: meta_out.ecn,
            dst_ip: meta_out.dst_ip,
        };
        true
    }

    /// Drains ready UDP packets from `slot` into `bufs[count..cap]`.
    /// Prefers `quinn::udp::UdpSocketState::recv` (`poll_recv_ready` + `try_io(READABLE)`) so
    /// Windows AFD readiness, `ECN`, and `PKTINFO` match `quinn`'s native Tokio driver cleanly;
    /// falls back to `poll_recv_from`/`try_recv_from` if `udp_state` is unavailable.
    fn drain_socket_batch(
        &self,
        cx: &mut Context<'_>,
        slot: &SocketSlot,
        bufs: &mut [IoSliceMut<'_>],
        meta: &mut [RecvMeta],
        count: &mut usize,
        cap: usize,
    ) -> io::Result<()> {
        while *count < cap {
            let idx = *count;
            let recv_res = if let Some(ref state) = slot.udp_state {
                match slot.sock.poll_recv_ready(cx) {
                    Poll::Pending => break,
                    Poll::Ready(Err(e)) => Err(e),
                    Poll::Ready(Ok(())) => {
                        match slot.sock.try_io(tokio::io::Interest::READABLE, || {
                            state.recv(
                                (&*slot.sock).into(),
                                &mut bufs[idx..idx + 1],
                                &mut meta[idx..idx + 1],
                            )
                        }) {
                            Ok(0) => continue,
                            Ok(_) => Ok((meta[idx].len, meta[idx].addr)),
                            Err(e) if e.kind() == io::ErrorKind::WouldBlock => continue,
                            Err(e) => Err(e),
                        }
                    }
                }
            } else if *count == 0 {
                let mut read_buf = tokio::io::ReadBuf::new(&mut bufs[idx]);
                match slot.sock.poll_recv_from(cx, &mut read_buf) {
                    Poll::Pending => break,
                    Poll::Ready(Ok(from_raw)) => {
                        let len = read_buf.filled().len();
                        meta[idx].stride = len;
                        meta[idx].ecn = None;
                        meta[idx].dst_ip = None;
                        Ok((len, from_raw))
                    }
                    Poll::Ready(Err(e)) => Err(e),
                }
            } else {
                match slot.sock.try_recv_from(&mut bufs[idx]) {
                    Ok((len, from_raw)) => {
                        meta[idx].stride = len;
                        meta[idx].ecn = None;
                        meta[idx].dst_ip = None;
                        Ok((len, from_raw))
                    }
                    Err(e) if e.kind() == io::ErrorKind::WouldBlock => break,
                    Err(e) => Err(e),
                }
            };
            match recv_res {
                Err(e) => {
                    #[cfg(windows)]
                    if matches!(e.raw_os_error(), Some(10054 | 10040)) {
                        continue;
                    }
                    if *count > 0 {
                        break;
                    }
                    return Err(e);
                }
                Ok((len, from_raw)) => {
                    if self.process_udp_packet(
                        slot,
                        from_raw,
                        &mut bufs[idx],
                        len,
                        &mut meta[idx],
                    ) {
                        *count += 1;
                    }
                    if slot.rio.observe_rx_packets(&slot.sock, 1) {
                        break;
                    }
                }
            }
        }
        Ok(())
    }

    fn poll_slot_rio(
        &self,
        cx: &mut Context<'_>,
        slot: &SocketSlot,
        bufs: &mut [IoSliceMut<'_>],
        meta: &mut [RecvMeta],
        count: &mut usize,
        rio_cap: usize,
    ) -> Poll<()> {
        let remaining = rio_cap.saturating_sub(*count);
        if remaining == 0 {
            return Poll::Ready(());
        }
        match slot.rio.poll_recv_rio(cx, remaining, |from_raw, payload, _| {
            let idx = *count;
            if idx >= rio_cap {
                return crate::win_rio::RioPacketOutcome::Consumed;
            }
            let copy_len = payload.len().min(bufs[idx].len());
            bufs[idx][..copy_len].copy_from_slice(&payload[..copy_len]);
            meta[idx] = RecvMeta {
                addr: from_raw,
                len: copy_len,
                stride: copy_len,
                ecn: None,
                dst_ip: None,
            };
            if self.process_udp_packet(slot, from_raw, &mut bufs[idx], copy_len, &mut meta[idx]) {
                *count += 1;
                crate::win_rio::RioPacketOutcome::Delivered(copy_len)
            } else {
                crate::win_rio::RioPacketOutcome::Consumed
            }
        }) {
            Some(Poll::Ready(_)) => Poll::Ready(()),
            Some(Poll::Pending) => Poll::Pending,
            None => Poll::Pending,
        }
    }

    /// 当 `relay_slot` 或 `direct_slot` 发生 RIO 永久回落闩锁且仍持有 `WSA_FLAG_REGISTERED_IO` 句柄时，
    /// 原地释放旧句柄并重绑为纯 `socket2` 非阻塞套接字（恢复 GSO 与标准 `drain_socket_batch` 收包）。
    pub fn try_rebind_plain_slot_on_rio_fallback(&self) -> io::Result<bool> {
        let bypass = *self.bypass_if_index.read().unwrap();
        let direct_rebound = rebind_plain_fallback_direct_slot(&self.direct_slot, bypass)?;
        let relay_rebound = rebind_plain_fallback_relay_slot(&self.relay_slot, bypass)?;
        Ok(direct_rebound || relay_rebound)
    }
}

impl fmt::Debug for MuxUdpSocket {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("MuxUdpSocket")
            .field("relay_local_addr", &self.relay_slot.read().unwrap().local_addr)
            .field(
                "direct_local_addr",
                &self.direct_slot.read().unwrap().as_ref().map(|s| s.local_addr),
            )
            .finish()
    }
}

#[derive(Debug)]
struct TokioUdpPoller {
    relay_slot: Arc<RwLock<SocketSlot>>,
    direct_slot: Arc<RwLock<Option<SocketSlot>>>,
}

impl UdpPoller for TokioUdpPoller {
    fn poll_writable(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        if let Some(ref d) = *self.direct_slot.read().unwrap() {
            if let Poll::Pending = d.sock.poll_send_ready(cx) {
                return Poll::Pending;
            }
        }
        let r = self.relay_slot.read().unwrap().sock.clone();
        r.poll_send_ready(cx)
    }
}

impl AsyncUdpSocket for MuxUdpSocket {
    fn create_io_poller(self: Arc<Self>) -> Pin<Box<dyn UdpPoller>> {
        Box::pin(TokioUdpPoller {
            relay_slot: self.relay_slot.clone(),
            direct_slot: self.direct_slot.clone(),
        })
    }

    fn try_send(&self, transmit: &Transmit<'_>) -> io::Result<()> {
        let dest = unwrap_v4_mapped(transmit.destination);
        let relay_slot = self.relay_slot.read().unwrap().clone();
        let direct_slot = self.direct_slot.read().unwrap().clone();

        // 0. Logical Peer Alias Routing Table (supports Dual-Socket Relay <-> Birthday-P2P hot switch!)
        let alias_dispatch: Option<(PhysicalTarget, Option<PhysicalTarget>)> = {
            let guard = self.peer_alias.read().unwrap();
            guard.as_ref().and_then(|alias| {
                if dest == alias.logical_peer {
                    let dual = alias.dual_send.as_ref().and_then(|(t, until)| {
                        if Instant::now() < *until {
                            Some(t.clone())
                        } else {
                            None
                        }
                    });
                    Some((alias.active.clone(), dual))
                } else {
                    None
                }
            })
        };
        if let Some((primary, maybe_dual)) = alias_dispatch {
            let now_plus1 = (self.mux_origin.elapsed().as_millis() as u64).saturating_add(1);
            let _ = self.unanswered_since_ms_plus1.compare_exchange(
                0,
                now_plus1,
                Ordering::Relaxed,
                Ordering::Relaxed,
            );
            let res = self.send_via_target(
                &relay_slot,
                direct_slot.as_ref(),
                &primary,
                transmit,
                maybe_dual.is_none(),
            );
            if let Some(secondary) = maybe_dual {
                let _ = self.send_via_target(
                    &relay_slot,
                    direct_slot.as_ref(),
                    &secondary,
                    transmit,
                    false,
                );
            }
            return res;
        }

        // 1. Pre-alias Relay routing: honor the relay channel that last delivered inbound QUIC
        // when multiple relay channels are armed simultaneously (zero asymmetric channel split!).
        let rx_kind = self.last_relay_rx_kind.load(Ordering::Acquire);
        if rx_kind == RELAY_RX_MASQUE {
            if let Some(mr) = self.masque_relay.read().unwrap().as_ref() {
                if dest == unwrap_v4_mapped(mr.virtual_peer) {
                    return self.send_via_target(
                        &relay_slot,
                        direct_slot.as_ref(),
                        &PhysicalTarget::MasqueRelay,
                        transmit,
                        false,
                    );
                }
            }
        } else if rx_kind == RELAY_RX_WS {
            if let Some(ws) = self.ws_relay.read().unwrap().as_ref() {
                if dest == unwrap_v4_mapped(ws.virtual_peer) {
                    return self.send_via_target(
                        &relay_slot,
                        direct_slot.as_ref(),
                        &PhysicalTarget::WsRelay,
                        transmit,
                        false,
                    );
                }
            }
        } else if rx_kind == RELAY_RX_UDP {
            if let Some(route) = self.relay.read().unwrap().as_ref() {
                if dest == unwrap_v4_mapped(route.virtual_peer) {
                    return self.send_via_target(
                        &relay_slot,
                        direct_slot.as_ref(),
                        &PhysicalTarget::UdpRelay(route.clone()),
                        transmit,
                        false,
                    );
                }
            }
        }

        // Default pre-alias priority when no inbound relay packet has been seen yet:
        // MASQUE (zero TCP HoL) -> 0x03 UDP Relay -> WS Relay.
        if let Some(mr) = self.masque_relay.read().unwrap().as_ref() {
            if dest == unwrap_v4_mapped(mr.virtual_peer) {
                return self.send_via_target(
                    &relay_slot,
                    direct_slot.as_ref(),
                    &PhysicalTarget::MasqueRelay,
                    transmit,
                    false,
                );
            }
        }
        // 2. UDP Backup Relay route (legacy / pre-alias)
        if let Some(route) = self.relay.read().unwrap().as_ref() {
            if dest == unwrap_v4_mapped(route.virtual_peer) {
                return self.send_via_target(
                    &relay_slot,
                    direct_slot.as_ref(),
                    &PhysicalTarget::UdpRelay(route.clone()),
                    transmit,
                    false,
                );
            }
        }
        // 3. WebSocket Relay Tunnel route
        if let Some(ws) = self.ws_relay.read().unwrap().as_ref() {
            if dest == unwrap_v4_mapped(ws.virtual_peer) {
                return self.send_via_target(
                    &relay_slot,
                    direct_slot.as_ref(),
                    &PhysicalTarget::WsRelay,
                    transmit,
                    false,
                );
            }
        }
        let slot = direct_slot.as_ref().unwrap_or(&relay_slot);
        let pre_alias_gso_allowed = self.relay.read().unwrap().is_none()
            && self.ws_relay.read().unwrap().is_none()
            && self.masque_relay.read().unwrap().is_none();
        self.send_direct_transmit(slot, dest, transmit, pre_alias_gso_allowed)
    }

    fn poll_recv(
        &self,
        cx: &mut Context<'_>,
        bufs: &mut [IoSliceMut<'_>],
        meta: &mut [RecvMeta],
    ) -> Poll<io::Result<usize>> {
        let cap = bufs.len().min(meta.len()).min(MAX_BATCH_RECV);
        if cap == 0 {
            return Poll::Ready(Ok(0));
        }

        // Drain any socket-promotion wakeups & keep waker registered for future promotions
        if let Ok(mut swap_rx) = self.socket_swap_rx.lock() {
            while let Poll::Ready(Some(())) = swap_rx.poll_recv(cx) {}
        }

        let relay_slot = self.relay_slot.read().unwrap().clone();
        let mut direct_slot = self.direct_slot.read().unwrap().clone();
        let relay_local_addr = relay_slot.local_addr;
        let norm_local = direct_slot
            .as_ref()
            .map(|d| d.local_addr)
            .unwrap_or(relay_local_addr);
        let mut count = 0usize;

        // 0) Deliver any early direct QUIC datagrams captured on a promoted Birthday-Attack socket
        if let Ok(mut rx) = self.direct_inbound_rx.lock() {
            while count < cap {
                match rx.poll_recv(cx) {
                    Poll::Ready(Some((from, data))) => {
                        let n = data.len().min(bufs[count].len());
                        bufs[count][..n].copy_from_slice(&data[..n]);
                        let addr = normalize_target(norm_local, from);
                        meta[count] = RecvMeta {
                            addr,
                            len: n,
                            stride: n,
                            ecn: None,
                            dst_ip: None,
                        };
                        count += 1;
                    }
                    _ => break,
                }
            }
        }

        // 1) Poll incoming E2EE QUIC datagrams arriving via WebSocket Relay Tunnel
        let ws_active = self.ws_relay.read().unwrap().is_some();
        if ws_active || self.ws_was_armed.load(Ordering::Acquire) {
            if let Ok(mut rx) = self.ws_inbound_rx.lock() {
                while count < cap {
                    match rx.poll_recv(cx) {
                        Poll::Ready(Some(data)) => {
                            if !ws_active {
                                continue;
                            }
                            if self.peer_alias.read().unwrap().is_none()
                                && self.relay.read().unwrap().is_some()
                            {
                                *self.relay.write().unwrap() = None;
                            }
                            self.last_relay_rx_kind.store(RELAY_RX_WS, Ordering::Release);
                            let peer_target = self
                                .peer_alias
                                .read()
                                .unwrap()
                                .as_ref()
                                .map(|a| a.logical_peer)
                                .unwrap_or(RELAY_VIRTUAL_PEER_V4);
                            let n = data.len().min(bufs[count].len());
                            bufs[count][..n].copy_from_slice(&data[..n]);
                            let addr = normalize_target(relay_local_addr, peer_target);
                            meta[count] = RecvMeta {
                                addr,
                                len: n,
                                stride: n,
                                ecn: None,
                                dst_ip: None,
                            };
                            count += 1;
                        }
                        _ => break,
                    }
                }
            }
        }

        // 1.5) Poll incoming E2EE QUIC datagrams arriving via HTTP/3 MASQUE Relay Tunnel
        let masque_active = self.masque_relay.read().unwrap().is_some();
        if masque_active || self.masque_was_armed.load(Ordering::Acquire) {
            if let Ok(mut rx) = self.masque_inbound_rx.lock() {
                while count < cap {
                    match rx.poll_recv(cx) {
                        Poll::Ready(Some(data)) => {
                            if !masque_active {
                                continue;
                            }
                            self.last_relay_rx_kind
                                .store(RELAY_RX_MASQUE, Ordering::Release);
                            let peer_target = self
                                .peer_alias
                                .read()
                                .unwrap()
                                .as_ref()
                                .map(|a| a.logical_peer)
                                .unwrap_or_else(|| {
                                    self.masque_relay
                                        .read()
                                        .unwrap()
                                        .as_ref()
                                        .map(|r| r.virtual_peer)
                                        .unwrap_or(RELAY_VIRTUAL_PEER_V4)
                                });
                            let n = data.len().min(bufs[count].len());
                            bufs[count][..n].copy_from_slice(&data[..n]);
                            let addr = normalize_target(relay_local_addr, peer_target);
                            meta[count] = RecvMeta {
                                addr,
                                len: n,
                                stride: n,
                                ecn: None,
                                dst_ip: None,
                            };
                            count += 1;
                        }
                        _ => break,
                    }
                }
            }
        }

        // 2) Drain dedicated Direct P2P socket (if promoted during live Relay session)
        let rio_cap = bufs.len().min(meta.len()).min(crate::win_rio::RIO_MAX_BATCH_RECV);
        let mut direct_needs_drain = false;
        if let Some(ref d_slot) = direct_slot {
            if d_slot.rio.is_active() {
                if count < rio_cap {
                    if let Poll::Pending =
                        self.poll_slot_rio(cx, d_slot, bufs, meta, &mut count, rio_cap)
                    {
                        if !d_slot.rio.is_active() && count < cap {
                            direct_needs_drain = true;
                        }
                    }
                }
            } else if count < cap {
                direct_needs_drain = true;
            }
        }
        if direct_needs_drain {
            let needs_rebind = direct_slot
                .as_ref()
                .is_some_and(|s| s.rio.is_rio_socket_flagged() && s.rio.is_latched_fallback());
            if needs_rebind {
                // 务必先 drop 局部 direct_slot 克隆，避免占用旧 fd 导致同端口重绑失败
                drop(direct_slot.take());
                let bypass = *self.bypass_if_index.read().unwrap();
                if let Err(e) = rebind_plain_fallback_direct_slot(&self.direct_slot, bypass) {
                    tracing::warn!(error = %e, "Failed to rebind RIO-latched direct_slot in poll_recv");
                }
                direct_slot = self.direct_slot.read().unwrap().clone();
            }
            if let Some(ref d_slot) = direct_slot {
                self.drain_socket_batch(cx, d_slot, bufs, meta, &mut count, cap)?;
            }
        }
        drop(direct_slot);

        // 3) Drain primary / Relay-anchored UDP socket
        let mut relay_needs_drain = false;
        if relay_slot.rio.is_active() {
            if count < rio_cap {
                if let Poll::Pending =
                    self.poll_slot_rio(cx, &relay_slot, bufs, meta, &mut count, rio_cap)
                {
                    if !relay_slot.rio.is_active() && count < cap {
                        relay_needs_drain = true;
                    }
                }
            }
        } else if count < cap {
            relay_needs_drain = true;
        }
        if relay_needs_drain {
            if relay_slot.rio.is_rio_socket_flagged() && relay_slot.rio.is_latched_fallback() {
                // 务必先 drop 局部 relay_slot 克隆以释放旧 WSA_FLAG_REGISTERED_IO 句柄，再原地重绑纯 socket2
                drop(relay_slot);
                let bypass = *self.bypass_if_index.read().unwrap();
                if let Err(e) = rebind_plain_fallback_relay_slot(&self.relay_slot, bypass) {
                    tracing::warn!(error = %e, "Failed to rebind RIO-latched relay_slot in poll_recv");
                }
                let rebound_slot = self.relay_slot.read().unwrap().clone();
                self.drain_socket_batch(cx, &rebound_slot, bufs, meta, &mut count, cap)?;
            } else {
                self.drain_socket_batch(cx, &relay_slot, bufs, meta, &mut count, cap)?;
            }
        }

        if count > 0 {
            Poll::Ready(Ok(count))
        } else {
            Poll::Pending
        }
    }

    fn local_addr(&self) -> io::Result<SocketAddr> {
        if let Some(ref direct) = *self.direct_slot.read().unwrap() {
            return Ok(direct.local_addr);
        }
        Ok(self.relay_slot.read().unwrap().local_addr)
    }

    fn max_transmit_segments(&self) -> usize {
        compute_transmit_segments(
            &self.relay_slot,
            &self.direct_slot,
            &self.peer_alias,
            &self.relay,
            &self.ws_relay,
            &self.masque_relay,
        )
    }

    fn max_receive_segments(&self) -> usize {
        1
    }

    fn may_fragment(&self) -> bool {
        false
    }
}

fn compute_transmit_segments(
    relay_slot: &RwLock<SocketSlot>,
    direct_slot: &RwLock<Option<SocketSlot>>,
    peer_alias: &RwLock<Option<PeerAliasState>>,
    relay: &RwLock<Option<RelayRoute>>,
    ws_relay: &RwLock<Option<WsRelayRoute>>,
    masque_relay: &RwLock<Option<MasqueRelayRoute>>,
) -> usize {
    if gso_disabled_by_env() || masque_relay.read().unwrap().is_some() {
        return 1;
    }
    let direct_slot = direct_slot.read().unwrap().clone();
    let relay_slot = relay_slot.read().unwrap().clone();
    let active_slot = direct_slot.as_ref().unwrap_or(&relay_slot);

    if let Some(ref alias) = *peer_alias.read().unwrap() {
        let now = Instant::now();
        let in_dual_send = alias
            .dual_send
            .as_ref()
            .is_some_and(|(_, until)| now < *until);
        if matches!(alias.active, PhysicalTarget::Direct(_)) && !in_dual_send {
            return active_slot.max_gso_segments();
        }
        return 1;
    }

    if relay.read().unwrap().is_some() || ws_relay.read().unwrap().is_some() {
        return 1;
    }
    active_slot.max_gso_segments()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn relay_qad_echo_roundtrips_v4_and_v6() {
        let token = [0xABu8; 16];
        let v4: SocketAddr = "114.114.114.114:51820".parse().unwrap();
        let pkt4 = build_relay_qad_echo(&token, v4);
        assert_eq!(pkt4.len(), 24);
        assert_eq!(parse_relay_qad_echo(&pkt4), Some((token, v4)));

        let v6: SocketAddr = "[2409:8a00::1]:44321".parse().unwrap();
        let pkt6 = build_relay_qad_echo(&token, v6);
        assert_eq!(pkt6.len(), 36);
        assert_eq!(parse_relay_qad_echo(&pkt6), Some((token, v6)));
    }

    #[tokio::test]
    async fn dual_socket_promotion_preserves_relay_slot_during_live_session() {
        let (_mux_sock, mux, _ch) = bind_mux_socket(0).unwrap();
        let orig_relay_addr = mux.relay_local_addr();
        let dummy_relay = RelayRoute {
            server_addr: "127.0.0.1:3479".parse().unwrap(),
            session_token: [0x11; 16],
            virtual_peer: RELAY_VIRTUAL_PEER_V4,
        };
        mux.set_logical_peer_alias(
            RELAY_VIRTUAL_PEER_V4,
            PhysicalTarget::UdpRelay(dummy_relay.clone()),
            Some(dummy_relay),
        );

        let aux = Arc::new(bind_aux_udp_socket().unwrap());
        let aux_addr = aux.local_addr().unwrap();
        let promoted = mux.promote_socket(aux).unwrap();
        assert_eq!(promoted, aux_addr);
        assert!(mux.has_dedicated_direct_socket());
        assert_eq!(mux.local_addr(), aux_addr);
        assert_eq!(
            mux.relay_local_addr(),
            orig_relay_addr,
            "relay_slot must remain untouched when promoting direct_slot on a live session!"
        );
    }

    #[tokio::test]
    async fn assist_0x06_demux_never_triggers_relay_rescue_flip() {
        let (mux_sock, mux, _ch) = bind_mux_socket(0).unwrap();
        let mut assist_rx = mux.take_assist_rx().expect("assist_rx must be available once");
        let token = [0x5Au8; 16];
        let direct_peer: SocketAddr = "127.0.0.1:45001".parse().unwrap();
        let relay = RelayRoute {
            server_addr: "127.0.0.1:3479".parse().unwrap(),
            session_token: token,
            virtual_peer: RELAY_VIRTUAL_PEER_V4,
        };
        mux.set_logical_peer_alias(
            direct_peer,
            PhysicalTarget::Direct(direct_peer),
            Some(relay),
        );

        let mut pkt = vec![MAGIC_ASSIST];
        pkt.extend_from_slice(&token);
        pkt.extend_from_slice(b"encrypted-nack-payload");
        let slot = mux.relay_socket_slot();
        let mut meta = RecvMeta::default();
        let pkt_len = pkt.len();
        let delivered_to_quic = mux_sock.process_udp_packet(
            &slot,
            "127.0.0.1:3479".parse().unwrap(),
            &mut pkt,
            pkt_len,
            &mut meta,
        );
        assert!(!delivered_to_quic, "0x06 assist packet must not enter quinn");
        let got = assist_rx.try_recv().expect("assist_rx must receive stripped payload");
        assert_eq!(got, b"encrypted-nack-payload");
        let snap = mux.alias_snapshot().unwrap();
        assert_eq!(
            snap.active,
            PhysicalTarget::Direct(direct_peer),
            "0x06 assist packet must NEVER flip active Direct P2P path back to Relay"
        );
        assert!(!snap.rescued_to_relay);
    }

    struct EnvVarGuard {
        key: &'static str,
        prev: Option<std::ffi::OsString>,
    }

    impl EnvVarGuard {
        fn set(key: &'static str, val: Option<&str>) -> Self {
            let prev = std::env::var_os(key);
            match val {
                Some(v) => std::env::set_var(key, v),
                None => std::env::remove_var(key),
            }
            Self { key, prev }
        }
    }

    impl Drop for EnvVarGuard {
        fn drop(&mut self) {
            match &self.prev {
                Some(v) => std::env::set_var(self.key, v),
                None => std::env::remove_var(self.key),
            }
        }
    }

    #[tokio::test]
    async fn gso_max_transmit_segments_direct_mode_respects_host_cap() {
        let _env_lock = crate::ENV_TEST_LOCK.lock().unwrap();
        let _env = EnvVarGuard::set("QLINK_DISABLE_GSO", None);

        let (mux_sock, mux, _ch) = bind_mux_socket(0).unwrap();
        let direct_peer: SocketAddr = "127.0.0.1:45100".parse().unwrap();

        let pre_alias_segs = mux_sock.max_transmit_segments();
        assert!(
            (1..=MAX_QLINK_GSO_SEGMENTS).contains(&pre_alias_segs),
            "pre-alias max_transmit_segments must be in 1..={MAX_QLINK_GSO_SEGMENTS}, got {pre_alias_segs}"
        );

        mux.set_logical_peer_alias(direct_peer, PhysicalTarget::Direct(direct_peer), None);
        let direct_segs = mux_sock.max_transmit_segments();
        assert_eq!(direct_segs, pre_alias_segs);
        let slot = mux.active_direct_slot();
        if let Some(ref state) = slot.udp_state {
            let raw_host_gso = state.max_gso_segments();
            if raw_host_gso > 1 {
                assert!(
                    direct_segs > 1 && direct_segs <= MAX_QLINK_GSO_SEGMENTS,
                    "host supports GSO ({raw_host_gso}), expected 1 < segs <= 16, got {direct_segs}"
                );
            }
        }
    }

    #[tokio::test]
    async fn gso_kill_switch_env_var_toggles_in_real_time() {
        let _env_lock = crate::ENV_TEST_LOCK.lock().unwrap();
        let _env = EnvVarGuard::set("QLINK_DISABLE_GSO", None);

        let (mux_sock, mux, _ch) = bind_mux_socket(0).unwrap();
        let direct_peer: SocketAddr = "127.0.0.1:45101".parse().unwrap();
        mux.set_logical_peer_alias(direct_peer, PhysicalTarget::Direct(direct_peer), None);
        let baseline = mux_sock.max_transmit_segments();

        for val in ["1", "true", "on"] {
            std::env::set_var("QLINK_DISABLE_GSO", val);
            assert_eq!(
                mux_sock.max_transmit_segments(),
                1,
                "QLINK_DISABLE_GSO={val} must immediately force max_transmit_segments() == 1"
            );
        }

        std::env::remove_var("QLINK_DISABLE_GSO");
        assert_eq!(
            mux_sock.max_transmit_segments(),
            baseline,
            "removing QLINK_DISABLE_GSO must immediately restore direct GSO without OnceLock caching"
        );
    }

    #[tokio::test]
    async fn gso_disabled_for_udp_relay_ws_relay_and_pre_alias_relay() {
        let _env_lock = crate::ENV_TEST_LOCK.lock().unwrap();
        let _env = EnvVarGuard::set("QLINK_DISABLE_GSO", None);

        let (mux_sock, mux, _ch) = bind_mux_socket(0).unwrap();
        let baseline = mux_sock.max_transmit_segments();
        let relay = RelayRoute {
            server_addr: "127.0.0.1:3479".parse().unwrap(),
            session_token: [0x22; 16],
            virtual_peer: RELAY_VIRTUAL_PEER_V4,
        };

        // Pre-Alias with legacy UDP relay armed
        mux.set_relay_route(Some(relay.clone()));
        assert_eq!(mux_sock.max_transmit_segments(), 1);
        mux.set_relay_route(None);
        assert_eq!(mux_sock.max_transmit_segments(), baseline);

        // Pre-Alias with WS relay armed
        let (ws_tx, _ws_rx) = mpsc::channel::<Vec<u8>>(8);
        mux.set_ws_relay(Some(WsRelayRoute {
            sig_tx: SignalSender::from_channel(ws_tx),
            session_id_16: [0x33; 16],
            virtual_peer: RELAY_VIRTUAL_PEER_V4,
        }));
        assert_eq!(mux_sock.max_transmit_segments(), 1);
        mux.set_ws_relay(None);
        assert_eq!(mux_sock.max_transmit_segments(), baseline);

        // Alias with PhysicalTarget::UdpRelay
        mux.set_logical_peer_alias(
            RELAY_VIRTUAL_PEER_V4,
            PhysicalTarget::UdpRelay(relay.clone()),
            Some(relay),
        );
        assert_eq!(mux_sock.max_transmit_segments(), 1);

        // Alias with PhysicalTarget::WsRelay
        mux.switch_alias_with_dual_send(PhysicalTarget::WsRelay, Duration::ZERO);
        assert_eq!(mux_sock.max_transmit_segments(), 1);
    }

    #[tokio::test]
    async fn stale_rollback_cannot_revert_a_newer_path() {
        let (_sock, mux, _ch) = bind_mux_socket(0).unwrap();
        mux.set_logical_peer_alias(RELAY_VIRTUAL_PEER_V4, PhysicalTarget::WsRelay, None);
        let a = "127.0.0.1:45102".parse().unwrap();
        let b = "127.0.0.1:45103".parse().unwrap();
        let first = mux.switch_alias_with_dual_send(PhysicalTarget::Direct(a), Duration::ZERO);
        let next = mux.switch_alias_with_dual_send(PhysicalTarget::Direct(b), Duration::ZERO);
        assert!(!mux.rollback_unconfirmed_path(first, PhysicalTarget::WsRelay));
        assert!(mux.is_current_direct(next, b));
        assert!(mux.rollback_unconfirmed_path(next, PhysicalTarget::WsRelay));
        assert_eq!(mux.alias_snapshot().unwrap().active, PhysicalTarget::WsRelay);
    }
    #[tokio::test]
    async fn gso_disabled_during_dual_send_and_restores_after_expiry() {
        let _env_lock = crate::ENV_TEST_LOCK.lock().unwrap();
        let _env = EnvVarGuard::set("QLINK_DISABLE_GSO", None);

        let (mux_sock, mux, _ch) = bind_mux_socket(0).unwrap();
        let direct_peer: SocketAddr = "127.0.0.1:45102".parse().unwrap();
        let relay = RelayRoute {
            server_addr: "127.0.0.1:3479".parse().unwrap(),
            session_token: [0x44; 16],
            virtual_peer: RELAY_VIRTUAL_PEER_V4,
        };
        mux.set_logical_peer_alias(
            RELAY_VIRTUAL_PEER_V4,
            PhysicalTarget::UdpRelay(relay.clone()),
            Some(relay),
        );
        assert_eq!(mux_sock.max_transmit_segments(), 1);

        mux.switch_alias_with_dual_send(
            PhysicalTarget::Direct(direct_peer),
            Duration::from_millis(80),
        );
        assert_eq!(
            mux_sock.max_transmit_segments(),
            1,
            "GSO must remain disabled while dual_send overlap is active"
        );

        tokio::time::sleep(Duration::from_millis(120)).await;
        let expected = mux.active_direct_slot().max_gso_segments();
        assert_eq!(mux_sock.max_transmit_segments(), expected);
    }

    #[tokio::test]
    async fn gso_disabled_persists_across_slot_clone_and_absorbs_transient_udp_errors() {
        let _env_lock = crate::ENV_TEST_LOCK.lock().unwrap();
        let _env = EnvVarGuard::set("QLINK_DISABLE_GSO", None);

        let (mux_sock, mux, _ch) = bind_mux_socket(0).unwrap();
        let dead_peer: SocketAddr = "127.0.0.1:1".parse().unwrap();
        mux.set_logical_peer_alias(dead_peer, PhysicalTarget::Direct(dead_peer), None);
        mux.active_direct_slot().sock.writable().await.unwrap();

        // Address family mismatch sanitizer checks
        let v4_peer: SocketAddr = "192.168.1.10:5000".parse().unwrap();
        let v6_local: SocketAddr = "[::]:1234".parse().unwrap();
        let norm_v6 = normalize_target(v6_local, v4_peer);
        assert!(
            sanitize_direct_src_ip(v4_peer, norm_v6, Some(IpAddr::V4(Ipv4Addr::new(192, 168, 1, 2)))).is_none(),
            "IPv4 -> v4-mapped IPv6 conversion must clear src_ip"
        );
        assert!(
            sanitize_direct_src_ip(v4_peer, v4_peer, Some(IpAddr::V6(Ipv6Addr::LOCALHOST))).is_none(),
            "mismatched src_ip family must be cleared"
        );
        assert_eq!(
            sanitize_direct_src_ip(v4_peer, v4_peer, Some(IpAddr::V4(Ipv4Addr::new(192, 168, 1, 2)))),
            Some(IpAddr::V4(Ipv4Addr::new(192, 168, 1, 2)))
        );

        // Clone slot and flip gso_disabled; must persist across SocketSlot::clone()
        let cloned_slot = mux.active_direct_slot();
        cloned_slot.gso_disabled.store(true, Ordering::Release);
        assert_eq!(mux_sock.max_transmit_segments(), 1);

        // Transient send error to unreachable peer must be absorbed (Ok(())) even with segment_size
        let payload = [0x55u8; 2400];
        let tx = Transmit {
            destination: dead_peer,
            ecn: None,
            contents: &payload,
            segment_size: Some(1200),
            src_ip: None,
        };
        assert!(mux_sock.try_send(&tx).is_ok());

        // Test GSO error absorption even when GSO is enabled on the slot
        cloned_slot.gso_disabled.store(false, Ordering::Release);
        assert!(mux_sock.try_send(&tx).is_ok());
    }

    #[tokio::test]
    async fn buffered_transmit_defensive_segmentation_for_udp_relay_and_pre_alias_relay() {
        let _env_lock = crate::ENV_TEST_LOCK.lock().unwrap();
        let _env = EnvVarGuard::set("QLINK_DISABLE_GSO", None);

        let relay_rx = UdpSocket::bind("127.0.0.1:0").await.unwrap();
        let relay_addr = relay_rx.local_addr().unwrap();
        let direct_rx = UdpSocket::bind("127.0.0.1:0").await.unwrap();
        let direct_addr = direct_rx.local_addr().unwrap();

        let (mux_sock, mux, _ch) = bind_mux_socket(0).unwrap();
        mux.relay_socket_slot().sock.writable().await.unwrap();

        let token = [0x7Bu8; 16];
        let route = RelayRoute {
            server_addr: relay_addr,
            session_token: token,
            virtual_peer: RELAY_VIRTUAL_PEER_V4,
        };

        let mut payload = vec![0u8; 2400];
        payload[..1200].fill(0xAA);
        payload[1200..].fill(0xBB);

        // 1) Alias PhysicalTarget::UdpRelay with buffered GSO Transmit (segment_size = 1200, len = 2400)
        mux.set_logical_peer_alias(
            RELAY_VIRTUAL_PEER_V4,
            PhysicalTarget::UdpRelay(route.clone()),
            Some(route.clone()),
        );
        let tx = Transmit {
            destination: RELAY_VIRTUAL_PEER_V4,
            ecn: None,
            contents: &payload,
            segment_size: Some(1200),
            src_ip: None,
        };
        mux_sock.try_send(&tx).unwrap();

        let mut buf = [0u8; 2048];
        for expected_fill in [0xAAu8, 0xBBu8] {
            let (n, _) = tokio::time::timeout(Duration::from_secs(1), relay_rx.recv_from(&mut buf))
                .await
                .unwrap()
                .unwrap();
            assert_eq!(n, RELAY_HEADER_LEN + 1200);
            assert_eq!(buf[0], MAGIC_RELAY);
            assert_eq!(&buf[1..RELAY_HEADER_LEN], &token);
            assert!(buf[RELAY_HEADER_LEN..n].iter().all(|&b| b == expected_fill));
        }

        // 2) Active dual_send (Direct + UdpRelay) with buffered GSO Transmit must defensively split BOTH paths
        mux.switch_alias_with_dual_send(
            PhysicalTarget::Direct(direct_addr),
            Duration::from_millis(500),
        );
        mux_sock.try_send(&tx).unwrap();
        for expected_fill in [0xAAu8, 0xBBu8] {
            let (n_dir, _) =
                tokio::time::timeout(Duration::from_secs(1), direct_rx.recv_from(&mut buf))
                    .await
                    .unwrap()
                    .unwrap();
            assert_eq!(n_dir, 1200);
            assert!(buf[..n_dir].iter().all(|&b| b == expected_fill));

            let (n_rel, _) =
                tokio::time::timeout(Duration::from_secs(1), relay_rx.recv_from(&mut buf))
                    .await
                    .unwrap()
                    .unwrap();
            assert_eq!(n_rel, RELAY_HEADER_LEN + 1200);
            assert_eq!(buf[0], MAGIC_RELAY);
            assert_eq!(&buf[1..RELAY_HEADER_LEN], &token);
            assert!(buf[RELAY_HEADER_LEN..n_rel].iter().all(|&b| b == expected_fill));
        }

        // 3) Pre-Alias legacy `self.relay` branch with buffered GSO Transmit
        *mux.peer_alias.write().unwrap() = None;
        mux.set_relay_route(Some(route));
        mux_sock.try_send(&tx).unwrap();
        for expected_fill in [0xAAu8, 0xBBu8] {
            let (n, _) = tokio::time::timeout(Duration::from_secs(1), relay_rx.recv_from(&mut buf))
                .await
                .unwrap()
                .unwrap();
            assert_eq!(n, RELAY_HEADER_LEN + 1200);
            assert_eq!(buf[0], MAGIC_RELAY);
            assert_eq!(&buf[1..RELAY_HEADER_LEN], &token);
            assert!(buf[RELAY_HEADER_LEN..n].iter().all(|&b| b == expected_fill));
        }
    }

    #[tokio::test]
    async fn quinn_loopback_gso_high_throughput_transfer() {
        let _env_lock = crate::ENV_TEST_LOCK.lock().unwrap();
        let _env = EnvVarGuard::set("QLINK_DISABLE_GSO", None);

        let host_id = crate::identity::DeviceIdentity::generate();
        let viewer_id = crate::identity::DeviceIdentity::generate();

        let (srv_mux_sock, srv_mux, _srv_ch) = bind_mux_socket(0).unwrap();
        let (cli_mux_sock, cli_mux, _cli_ch) = bind_mux_socket(0).unwrap();

        let srv_segs = srv_mux_sock.max_transmit_segments();
        let cli_segs = cli_mux_sock.max_transmit_segments();
        eprintln!("[A5 GSO loopback] srv_max_segs={srv_segs}, cli_max_segs={cli_segs}");

        let srv_cfg = host_id
            .quic_server_config(Some(viewer_id.public_key_bytes()))
            .unwrap();
        let cli_cfg = viewer_id
            .quic_client_config(host_id.public_key_bytes())
            .unwrap();

        let srv_ep = quinn::Endpoint::new_with_abstract_socket(
            quinn::EndpointConfig::default(),
            Some(srv_cfg),
            Arc::new(srv_mux_sock),
            Arc::new(quinn::TokioRuntime),
        )
        .unwrap();
        let mut cli_ep = quinn::Endpoint::new_with_abstract_socket(
            quinn::EndpointConfig::default(),
            None,
            Arc::new(cli_mux_sock),
            Arc::new(quinn::TokioRuntime),
        )
        .unwrap();
        cli_ep.set_default_client_config(cli_cfg);

        let srv_port = srv_mux.local_addr().port();
        let connect_addr: SocketAddr = format!("127.0.0.1:{srv_port}").parse().unwrap();

        let srv_task = tokio::spawn(async move {
            let incoming = srv_ep.accept().await.unwrap();
            let conn = incoming.await.unwrap();
            let mut recv = conn.accept_uni().await.unwrap();
            recv.read_to_end(2 * 1024 * 1024 + 1024).await.unwrap()
        });

        let conn = cli_ep
            .connect(connect_addr, "qlink.local")
            .unwrap()
            .await
            .unwrap();
        let total_bytes = 1024 * 1024;
        let payload: Vec<u8> = (0..total_bytes).map(|i| (i % 251) as u8).collect();
        let mut send = conn.open_uni().await.unwrap();
        send.write_all(&payload).await.unwrap();
        send.finish().unwrap();

        let received = tokio::time::timeout(Duration::from_secs(10), srv_task)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(received.len(), total_bytes);
        assert_eq!(received, payload);
        eprintln!(
            "[A5 GSO loopback] transferred {} bytes; cli_gso_disabled={}, srv_gso_disabled={}",
            total_bytes,
            cli_mux.active_direct_slot().gso_disabled.load(Ordering::Acquire),
            srv_mux.active_direct_slot().gso_disabled.load(Ordering::Acquire),
        );
    }

    #[tokio::test]
    async fn masque_relay_disables_gso_splits_segments_and_maps_rx_source() {
        let _env_lock = crate::ENV_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let _env = EnvVarGuard::set("QLINK_DISABLE_GSO", None);

        use crate::masque_relay::{
            decode_connect_udp_request_headers, decode_qpack_headers,
            encode_connect_udp_response_frame, encode_h3_control_stream_init, masque_endpoint_config,
            masque_server_config_self_signed_with_pin, process_peer_uni_stream, read_h3_frame,
            unwrap_masque_udp_datagram, wrap_masque_udp_datagram, MasqueRelayHandle,
            H3_FRAME_HEADERS,
        };
        use futures_util::future::poll_fn;

        let (server_cfg, server_pin) = masque_server_config_self_signed_with_pin().unwrap();
        let std_srv = std::net::UdpSocket::bind("127.0.0.1:0").unwrap();
        std_srv.set_nonblocking(true).unwrap();
        let server_addr = std_srv.local_addr().unwrap();
        let runtime = quinn::default_runtime().unwrap();
        let server_ep = quinn::Endpoint::new(
            masque_endpoint_config(),
            Some(server_cfg),
            std_srv,
            runtime,
        )
        .unwrap();

        let (srv_rx_tx, mut srv_rx_rx) = mpsc::channel::<Vec<u8>>(8);
        let srv_task = tokio::spawn(async move {
            let incoming = server_ep.accept().await.unwrap();
            let conn = incoming.await.unwrap();
            let mut srv_ctrl = conn.open_uni().await.unwrap();
            srv_ctrl
                .write_all(&encode_h3_control_stream_init())
                .await
                .unwrap();

            let cli_uni = conn.accept_uni().await.unwrap();
            let (tx, rx) = tokio::sync::oneshot::channel();
            let slot = Arc::new(Mutex::new(Some(tx)));
            tokio::spawn(process_peer_uni_stream(cli_uni, Some(slot)));
            let _ = rx.await.unwrap().unwrap();

            let (mut req_send, mut req_recv) = conn.accept_bi().await.unwrap();
            let qsid = req_recv.id().index();
            let req_frame = read_h3_frame(&mut req_recv, 64 * 1024).await.unwrap().unwrap();
            assert_eq!(req_frame.frame_type, H3_FRAME_HEADERS);
            let hdrs = decode_qpack_headers(&req_frame.payload).unwrap();
            let _ = decode_connect_udp_request_headers(&hdrs).unwrap();
            req_send
                .write_all(&encode_connect_udp_response_frame(200).unwrap())
                .await
                .unwrap();

            for _ in 0..2 {
                let dgram = conn.read_datagram().await.unwrap();
                let (rx_qsid, inner) = unwrap_masque_udp_datagram(&dgram).unwrap();
                assert_eq!(rx_qsid, qsid);
                srv_rx_tx.send(inner.to_vec()).await.unwrap();
            }
            // Echo one packet back through MASQUE tunnel
            let mut reply = vec![0x40u8; 64];
            reply[1..6].copy_from_slice(b"M_ACK");
            conn.send_datagram(wrap_masque_udp_datagram(qsid, &reply))
                .unwrap();

            let _ = tokio::time::timeout(Duration::from_secs(2), conn.closed()).await;
            drop((srv_ctrl, req_send, req_recv));
            server_ep.close(0u32.into(), b"done");
        });

        let (mux_sock, mux, _ch) = bind_mux_socket(0).unwrap();
        let baseline = mux_sock.max_transmit_segments();
        let handle = MasqueRelayHandle::connect_with_relay_pin(
            server_addr,
            &server_addr.to_string(),
            [0x33; 16],
            'v',
            Duration::from_secs(3),
            Some(mux.masque_inbound_sender()),
            Some(server_pin),
        )
        .await
        .unwrap();

        mux.set_masque_relay(Some(MasqueRelayRoute {
            handle: handle.clone(),
            virtual_peer: RELAY_VIRTUAL_PEER_V4,
        }));
        assert!(mux.has_masque_relay());
        assert_eq!(mux_sock.max_transmit_segments(), 1);
        assert!(mux.effective_masque_max_datagram_size().is_some());

        // Even if PhysicalTarget::Direct is temporarily set while masque_relay is armed, GSO stays 1.
        let direct_peer: SocketAddr = "127.0.0.1:45120".parse().unwrap();
        mux.set_logical_peer_alias(
            direct_peer,
            PhysicalTarget::Direct(direct_peer),
            None,
        );
        assert_eq!(mux_sock.max_transmit_segments(), 1);

        // Switch alias to PhysicalTarget::MasqueRelay (verifies Clone+Debug+PartialEq+Eq too).
        let target_a = PhysicalTarget::MasqueRelay;
        let target_b = target_a.clone();
        assert_eq!(target_a, target_b);
        assert!(!format!("{target_a:?}").is_empty());
        mux.switch_alias_with_dual_send(PhysicalTarget::MasqueRelay, Duration::ZERO);
        assert_eq!(mux_sock.max_transmit_segments(), 1);

        // Send segmented 2400B transmit (segment_size = 1200) -> must split into 2 MASQUE inner dgrams
        let mut payload = vec![0x40u8; 2400];
        payload[..1200].fill(0xC1);
        payload[1200..].fill(0xD2);
        let tx = Transmit {
            destination: direct_peer,
            ecn: None,
            contents: &payload,
            segment_size: Some(1200),
            src_ip: None,
        };
        mux_sock.try_send(&tx).unwrap();

        let p1 = tokio::time::timeout(Duration::from_secs(2), srv_rx_rx.recv())
            .await
            .unwrap()
            .unwrap();
        let p2 = tokio::time::timeout(Duration::from_secs(2), srv_rx_rx.recv())
            .await
            .unwrap()
            .unwrap();
        assert_eq!(p1.len(), 1200);
        assert_eq!(p2.len(), 1200);
        assert!(p1.iter().all(|&b| b == 0xC1));
        assert!(p2.iter().all(|&b| b == 0xD2));

        // Receive echoed packet through poll_recv and verify source address rewrite + last_relay_rx_kind
        let mut rx_buf = [0u8; 2048];
        let mut metas = [RecvMeta::default()];
        let n_recvd = tokio::time::timeout(Duration::from_secs(2), async {
            poll_fn(|cx| {
                let mut iov = [IoSliceMut::new(&mut rx_buf)];
                mux_sock.poll_recv(cx, &mut iov, &mut metas)
            })
            .await
        })
        .await
        .unwrap()
        .unwrap();
        assert_eq!(n_recvd, 1);
        assert_eq!(metas[0].len, 64);
        assert_eq!(&rx_buf[1..6], b"M_ACK");
        assert_eq!(
            unwrap_v4_mapped(metas[0].addr),
            direct_peer,
            "MASQUE inbound must rewrite source addr to peer_alias.logical_peer"
        );
        assert_eq!(mux.last_relay_rx_kind(), RELAY_RX_MASQUE);

        // Verify pre-alias multi-relay disambiguation via last_relay_rx_kind:
        // When both masque_relay and ws_relay are armed in pre-alias, inbound WS RX switches
        // subsequent pre-alias replies to WsRelay instead of misrouting onto MasqueRelay.
        *mux.peer_alias.write().unwrap() = None;
        let (ws_tx, mut ws_rx) = mpsc::channel::<Bytes>(8);
        mux.set_ws_relay(Some(WsRelayRoute {
            sig_tx: SignalSender::from_bytes_channel(ws_tx),
            session_id_16: [0x99; 16],
            virtual_peer: RELAY_VIRTUAL_PEER_V4,
        }));
        mux.inject_ws_relay_datagram(vec![0x40; 32]);
        let n_ws = tokio::time::timeout(Duration::from_secs(1), async {
            poll_fn(|cx| {
                let mut iov = [IoSliceMut::new(&mut rx_buf)];
                mux_sock.poll_recv(cx, &mut iov, &mut metas)
            })
            .await
        })
        .await
        .unwrap()
        .unwrap();
        assert_eq!(n_ws, 1);
        assert_eq!(
            unwrap_v4_mapped(metas[0].addr),
            RELAY_VIRTUAL_PEER_V4,
            "pre-alias WS inbound must map source addr to RELAY_VIRTUAL_PEER_V4"
        );
        assert_eq!(mux.last_relay_rx_kind(), RELAY_RX_WS);

        let reply_tx = Transmit {
            destination: RELAY_VIRTUAL_PEER_V4,
            ecn: None,
            contents: b"\x40ws_reply",
            segment_size: None,
            src_ip: None,
        };
        mux_sock.try_send(&reply_tx).unwrap();
        let ws_frame = ws_rx.try_recv().expect("pre-alias reply must follow last_relay_rx_kind == WS");
        assert!(ws_frame.ends_with(b"\x40ws_reply"));

        mux.set_ws_relay(None);
        mux.set_masque_relay(None);
        mux.reset_last_relay_rx_kind();
        assert_eq!(mux.last_relay_rx_kind(), RELAY_RX_NONE);
        assert_eq!(mux_sock.max_transmit_segments(), baseline);

        handle.close();
        let _ = srv_task.await;
    }

    #[tokio::test]
    async fn early_ws_and_masque_packets_preserved_until_armed_then_drained_after_disarm() {
        use std::future::poll_fn;
        let (mux_sock, mux, _ch) = bind_mux_socket(0).unwrap();

        // Inject early packets BEFORE either tunnel is armed.
        mux.inject_ws_relay_datagram(b"\x40early_ws".to_vec());
        mux.inject_masque_relay_datagram(b"\x40early_mq".to_vec());

        let mut rx_buf = [0u8; 256];
        let mut metas = [RecvMeta::default()];

        let mut polled = false;
        let early_res = poll_fn(|cx| {
            if polled {
                return Poll::Ready(None);
            }
            polled = true;
            let mut iov = [IoSliceMut::new(&mut rx_buf)];
            match mux_sock.poll_recv(cx, &mut iov, &mut metas) {
                Poll::Ready(Ok(n)) => Poll::Ready(Some(n)),
                Poll::Ready(Err(e)) => panic!("unexpected err: {e}"),
                Poll::Pending => Poll::Ready(None),
            }
        })
        .await;
        assert_eq!(early_res, None, "unarmed tunnels must not consume or drop early packets");

        // Now arm WS relay; early WS packet must still be delivered!
        let (ws_tx, _ws_rx) = mpsc::channel::<Bytes>(8);
        mux.set_ws_relay(Some(WsRelayRoute {
            sig_tx: SignalSender::from_bytes_channel(ws_tx),
            session_id_16: [0x12; 16],
            virtual_peer: RELAY_VIRTUAL_PEER_V4,
        }));
        let n_ws = poll_fn(|cx| {
            let mut iov = [IoSliceMut::new(&mut rx_buf)];
            mux_sock.poll_recv(cx, &mut iov, &mut metas)
        })
        .await
        .unwrap();
        assert_eq!(n_ws, 1);
        assert_eq!(&rx_buf[..metas[0].len], b"\x40early_ws");

        // Disarm WS relay; any stale packet arriving afterwards must be drained and discarded.
        mux.set_ws_relay(None);
        mux.inject_ws_relay_datagram(b"\x40stale_ws".to_vec());
        let mut polled2 = false;
        let stale_res = poll_fn(|cx| {
            if polled2 {
                return Poll::Ready(None);
            }
            polled2 = true;
            let mut iov = [IoSliceMut::new(&mut rx_buf)];
            match mux_sock.poll_recv(cx, &mut iov, &mut metas) {
                Poll::Ready(Ok(n)) => Poll::Ready(Some(n)),
                Poll::Ready(Err(e)) => panic!("unexpected err: {e}"),
                Poll::Pending => Poll::Ready(None),
            }
        })
        .await;
        assert_eq!(stale_res, None, "disarmed WS tunnel must drain stale packets");
    }

    #[cfg(windows)]
    #[tokio::test]
    async fn mux_poll_recv_rio_exclusive_batch16_demux_and_fault_latch() {
        use std::future::poll_fn;
        let _env_lock = crate::ENV_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let _env = EnvVarGuard::set("QLINK_WIN_RIO", None);

        let (mux_sock, mux, mut ch) = bind_mux_socket(0).unwrap();
        let std_rio = crate::win_rio::create_rio_raw_udp_socket(false).unwrap();
        let s2 = socket2::Socket::from(std_rio);
        s2.bind(&"127.0.0.1:0".parse::<SocketAddr>().unwrap().into())
            .unwrap();
        let std_rio: std::net::UdpSocket = s2.into();
        let rio_sock = Arc::new(UdpSocket::from_std(std_rio).unwrap());
        let rio_addr = rio_sock.local_addr().unwrap();

        let rio_slot = SocketSlot::new_with_rio(rio_sock.clone(), rio_addr, true);
        assert!(rio_slot.rio.try_activate(&rio_sock, 2000));
        *mux.relay_slot.write().unwrap() = rio_slot.clone();
        assert!(mux.rio_active());

        let peer = UdpSocket::bind("127.0.0.1:0").await.unwrap();
        let peer_addr = peer.local_addr().unwrap();

        // Send 1x 0x02 probe + 18x QUIC packets -> RIO demuxes probe & delivers 16 QUIC in 1 poll_recv!
        let mut probe = vec![MAGIC_PROBE, 0x01];
        probe.resize(26, 0x5A);
        peer.send_to(&probe, rio_addr).await.unwrap();
        for seq in 0u8..18 {
            peer.send_to(&[0x40, seq, 0xAA, 0xBB], rio_addr)
                .await
                .unwrap();
        }
        tokio::time::sleep(Duration::from_millis(20)).await;

        let mut bufs: Vec<Vec<u8>> = (0..16).map(|_| vec![0u8; 2048]).collect();
        let mut metas = [RecvMeta::default(); 16];
        let n1 = tokio::time::timeout(
            Duration::from_secs(1),
            poll_fn(|cx| {
                let mut iovs: Vec<IoSliceMut<'_>> =
                    bufs.iter_mut().map(|b| IoSliceMut::new(b)).collect();
                mux_sock.poll_recv(cx, &mut iovs, &mut metas)
            }),
        )
        .await
        .unwrap()
        .unwrap();
        assert_eq!(n1, 16, "RIO mode in MuxUdpSocket must batch up to 16 QUIC datagrams");
        for i in 0..n1 {
            assert_eq!(unwrap_v4_mapped(metas[i].addr), peer_addr);
            assert_eq!(bufs[i][0], 0x40);
        }
        let demuxed_probe = ch.probe_rx.try_recv().expect("0x02 probe must be demuxed via RIO");
        assert_eq!(demuxed_probe.from, peer_addr);
        assert_eq!(demuxed_probe.data.len(), 26);

        // Drain remaining 2 QUIC packets
        let n2 = tokio::time::timeout(
            Duration::from_secs(1),
            poll_fn(|cx| {
                let mut iovs: Vec<IoSliceMut<'_>> =
                    bufs.iter_mut().map(|b| IoSliceMut::new(b)).collect();
                mux_sock.poll_recv(cx, &mut iovs, &mut metas)
            }),
        )
        .await
        .unwrap()
        .unwrap();
        assert_eq!(n2, 2);

        // Verify Poll::Pending -> RIONotify waker wakeup through MuxUdpSocket::poll_recv
        let peer_bg = peer;
        tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(25)).await;
            let _ = peer_bg.send_to(b"\x40RIO_WAKE", rio_addr).await;
        });
        let n3 = tokio::time::timeout(
            Duration::from_secs(1),
            poll_fn(|cx| {
                let mut iovs: Vec<IoSliceMut<'_>> =
                    bufs.iter_mut().map(|b| IoSliceMut::new(b)).collect();
                mux_sock.poll_recv(cx, &mut iovs, &mut metas)
            }),
        )
        .await
        .unwrap()
        .unwrap();
        assert_eq!(n3, 1);
        assert_eq!(&bufs[0][..metas[0].len], b"\x40RIO_WAKE");

        // Fault injection -> single error latches permanent fallback and drops RIO handles
        let std_rio2 = crate::win_rio::create_rio_raw_udp_socket(false).unwrap();
        let s2_2 = socket2::Socket::from(std_rio2);
        s2_2.bind(&"127.0.0.1:0".parse::<SocketAddr>().unwrap().into())
            .unwrap();
        let std_rio2: std::net::UdpSocket = s2_2.into();
        let rio_sock2 = Arc::new(UdpSocket::from_std(std_rio2).unwrap());
        let rio_addr2 = rio_sock2.local_addr().unwrap();
        let fault_slot = SocketSlot::new_with_rio(rio_sock2.clone(), rio_addr2, true);
        fault_slot.rio.inject_fault_after(Some(0));
        assert!(fault_slot.rio.try_activate(&rio_sock2, 2000));
        drop(rio_sock2);
        *mux.relay_slot.write().unwrap() = fault_slot;
        assert!(mux.rio_active());

        let mut polled_once = false;
        let _ = poll_fn(|cx| {
            if polled_once {
                return Poll::Ready(Ok(0));
            }
            polled_once = true;
            let mut iovs: Vec<IoSliceMut<'_>> =
                bufs.iter_mut().map(|b| IoSliceMut::new(b)).collect();
            match mux_sock.poll_recv(cx, &mut iovs, &mut metas) {
                Poll::Ready(r) => Poll::Ready(r),
                Poll::Pending => Poll::Ready(Ok(0)),
            }
        })
        .await;
        assert!(mux.rio_latched_fallback());
        assert!(!mux.rio_active());
        assert!(!mux.rio_socket_flagged());
        assert!(mux.active_slot_has_udp_state());
        assert!(!mux_sock.try_rebind_plain_slot_on_rio_fallback().unwrap());
    }

    fn process_fixture(mux: &MuxUdpSocket, slot: &SocketSlot, from: SocketAddr, mut data: Vec<u8>) -> bool {
        let len = data.len();
        mux.process_udp_packet(slot, from, &mut data, len, &mut RecvMeta::default())
    }

    #[tokio::test]
    async fn direct_proof_requires_key_nonce_epoch_peer_and_current_socket_before_relay_release() {
        let (mux_sock, mux, _ch) = bind_mux_socket(0).unwrap();
        let relay = RelayRoute {
            server_addr: "127.0.0.1:3479".parse().unwrap(),
            session_token: [0x55; 16], virtual_peer: RELAY_VIRTUAL_PEER_V4,
        };
        // TEST-NET addresses are passed only to the demux fixture; no packets sent.
        let peer: SocketAddr = "192.0.2.10:41000".parse().unwrap();
        let other: SocketAddr = "192.0.2.11:41001".parse().unwrap();
        let key = [0x42;32];
        mux.set_probe_key(key);
        mux.set_relay_route(Some(relay.clone()));
        mux.set_logical_peer_alias(RELAY_VIRTUAL_PEER_V4, PhysicalTarget::UdpRelay(relay.clone()), Some(relay.clone()));
        assert!(!mux.clear_relay_route_if_direct_confirmed());
        let ep = mux.switch_alias_with_dual_send(PhysicalTarget::Direct(peer), Duration::from_millis(120));
        let slot = mux.active_direct_slot();
        // Reverse the old regression: arbitrary raw QUIC / invalid PONG must not confirm.
        assert!(process_fixture(&mux_sock, &slot, peer, vec![0x40;40]));
        let mut bad = vec![MAGIC_PROBE,0x02];
        bad.resize(26,0xaa);
        assert!(!process_fixture(&mux_sock, &slot, peer, bad));
        assert!(!mux.clear_relay_route_if_direct_confirmed());

        let ping = crate::connector::build_probe(0x01,[1;8],&key);
        let pong = crate::connector::build_probe(0x02,[1;8],&key).to_vec();
        assert!(!process_fixture(&mux_sock, &slot, peer, pong.clone()));
        assert!(!mux.is_direct_confirmed(), "unsolicited valid PONG");
        assert!(mux.track_direct_probe(&slot,peer,&ping).is_some());
        assert!(!process_fixture(&mux_sock, &slot, other, pong.clone()));
        assert!(!process_fixture(&mux_sock, &slot, peer, crate::connector::build_probe(0x02,[2;8],&key).to_vec()));
        assert!(!process_fixture(&mux_sock, &slot, peer, crate::connector::build_probe(0x02,[1;8],&[9;32]).to_vec()));
        assert!(!mux.is_direct_confirmed(), "wrong source, nonce or key");
        assert!(!process_fixture(&mux_sock, &slot, peer, pong.clone()));
        assert!(mux.direct_confirmed_for_switch(ep,peer).is_some());
        let proof_time = mux.direct_confirmed_at().unwrap();
        assert!(!process_fixture(&mux_sock, &slot, peer, pong.clone()));
        assert_eq!(mux.direct_confirmed_at(),Some(proof_time), "replay must not refresh proof");
        assert!(mux.clear_relay_route_if_direct_confirmed());

        mux.set_relay_route(Some(relay.clone()));
        let ep2 = mux.switch_alias_with_dual_send(PhysicalTarget::Direct(other),Duration::ZERO);
        let ping2 = crate::connector::build_probe(0x01,[3;8],&key);
        let pong2 = crate::connector::build_probe(0x02,[3;8],&key).to_vec();
        assert!(mux.track_direct_probe(&slot,other,&ping2).is_some());
        // Same socket address is not enough: replace the actual socket incarnation.
        let d = Arc::new(bind_aux_udp_socket().unwrap());
        mux.promote_direct_socket(d).unwrap();
        let current = mux.active_direct_slot();
        assert_ne!(slot.generation,current.generation);
        assert!(!process_fixture(&mux_sock,&slot,other,pong2.clone()));
        assert!(!process_fixture(&mux_sock,&current,other,pong2));
        assert!(!mux.is_direct_confirmed(), "old physical socket proof");
        let ping3=crate::connector::build_probe(0x01,[4;8],&key);
        assert!(mux.track_direct_probe(&current,other,&ping3).is_some());
        assert!(!process_fixture(&mux_sock,&current,other,crate::connector::build_probe(0x02,[4;8],&key).to_vec()));
        assert!(mux.direct_confirmed_for_switch(ep2,other).is_some());
        let called=std::cell::Cell::new(false);
        assert!(!mux.retire_relay_tunnels_for_confirmed_switch(ep,peer,true,||called.set(true)));
        assert!(!called.get());
        assert!(mux.relay_route().is_some());
        assert!(mux.retire_relay_tunnels_for_confirmed_switch(ep2,other,true,||called.set(true)));
        assert!(called.get());
        assert!(mux.relay_route().is_none());
    }

    #[tokio::test]
    async fn direct_raw_or_replayed_probe_cannot_heal_rescue_or_mask_missing_quic_progress() {
        let (mux_sock,mux,_ch)=bind_mux_socket(0).unwrap();
        let peer:SocketAddr="192.0.2.21:40200".parse().unwrap();
        let relay=RelayRoute {server_addr:"127.0.0.1:3479".parse().unwrap(),session_token:[7;16],virtual_peer:RELAY_VIRTUAL_PEER_V4};
        mux.set_logical_peer_alias(peer,PhysicalTarget::Direct(peer),Some(relay.clone()));
        mux.set_relay_route(Some(relay.clone()));
        mux.mark_outbound_tx();
        let outstanding=mux.unanswered_since_ms_plus1.load(Ordering::Acquire);
        assert!(outstanding>0);
        let slot=mux.relay_socket_slot();
        let mut relay_pkt=vec![MAGIC_RELAY]; relay_pkt.extend_from_slice(&relay.session_token); relay_pkt.extend_from_slice(b"\x40fixture");
        // Right token from wrong source is rejected as relay; no route flip.
        let _=process_fixture(&mux_sock,&slot,peer,relay_pkt.clone());
        assert!(matches!(mux.alias_snapshot().unwrap().active,PhysicalTarget::Direct(_)));
        let mut wrong_token=relay_pkt.clone(); wrong_token[1]^=1;
        let _=process_fixture(&mux_sock,&slot,relay.server_addr,wrong_token);
        assert!(matches!(mux.alias_snapshot().unwrap().active,PhysicalTarget::Direct(_)));
        // Legitimate already-authorized relay endpoint retains compatible unilateral rescue.
        assert!(process_fixture(&mux_sock,&slot,relay.server_addr,relay_pkt));
        assert!(matches!(mux.alias_snapshot().unwrap().active,PhysicalTarget::UdpRelay(_)));
        let epoch=mux.path_epoch();
        assert!(process_fixture(&mux_sock,&slot,peer,vec![0x40;40]));
        assert!(matches!(mux.alias_snapshot().unwrap().active,PhysicalTarget::UdpRelay(_)));
        assert_eq!(mux.path_epoch(),epoch);
        assert_eq!(mux.unanswered_since_ms_plus1.load(Ordering::Acquire),outstanding);
        let mut stats=quinn::ConnectionStats::default();
        stats.udp_rx.datagrams=99;
        mux.observe_authenticated_quic_progress(&stats);
        assert_eq!(mux.unanswered_since_ms_plus1.load(Ordering::Acquire),outstanding);
        stats.frame_rx.acks=1;
        mux.observe_authenticated_quic_progress(&stats);
        assert_eq!(mux.unanswered_since_ms_plus1.load(Ordering::Acquire),0);
        // Explicit authenticated promotion is still available, only raw auto-heal is removed.
        mux.set_probe_key([3;32]);
        let ep=mux.switch_alias_with_dual_send(PhysicalTarget::Direct(peer),Duration::ZERO);
        assert!(mux.track_direct_probe(&slot,peer,&crate::connector::build_probe(0x01,[5;8],&[3;32])).is_some());
        let _=process_fixture(&mux_sock,&slot,peer,crate::connector::build_probe(0x02,[5;8],&[3;32]).to_vec());
        assert!(mux.direct_confirmed_for_switch(ep,peer).is_some());
    }

    #[test]
    fn expired_or_prior_path_probes_cannot_be_reused() {
        let mut p=DirectProofState{key:Some([1;32]),..Default::default()};
        let stamp=DirectStamp{switch_count:1,slot:1,peer:"192.0.2.1:42000".parse().unwrap()};
        let now=Instant::now();
        let ping=crate::connector::build_probe(0x01,[1;8],&[1;32]);
        let pong=crate::connector::build_probe(0x02,[1;8],&[1;32]);
        assert!(p.track(stamp,&ping,now).is_some());
        assert!(!p.confirm(DirectStamp{switch_count:2,..stamp},&pong,now));
        assert!(!p.confirm(DirectStamp{slot:2,..stamp},&pong,now));
        assert!(!p.confirm(stamp,&pong,now+DIRECT_PROBE_TTL+Duration::from_millis(1)));
        assert!(p.confirmation_at(stamp).is_none());
    }

    #[test]
    fn failed_direct_send_cancels_only_its_own_pending_challenge() {
        let mut proof=DirectProofState{key:Some([1;32]),..Default::default()};
        let stamp=DirectStamp{switch_count:1,slot:1,peer:"192.0.2.1:42000".parse().unwrap()};
        let now=Instant::now();
        let ping=crate::connector::build_probe(0x01,[1;8],&[1;32]);
        let pong=crate::connector::build_probe(0x02,[1;8],&[1;32]);
        let failed=proof.track(stamp,&ping,now).unwrap();
        assert!(proof.track(stamp,&ping,now).is_none(), "a duplicate cannot replace the first challenge");
        proof.cancel(failed);
        assert!(!proof.confirm(stamp,&pong,now));
        let sent=proof.track(stamp,&ping,now+Duration::from_millis(1)).unwrap();
        assert!(sent.sent>failed.sent);
        proof.cancel(failed);
        assert!(proof.confirm(stamp,&pong,now+Duration::from_millis(2)));
    }

    #[tokio::test]
    async fn qad_echo_requires_registered_token_source_current_socket_and_fresh_receipt() {
        let (mux_sock,mux,_ch)=bind_mux_socket(0).unwrap();
        let relay:SocketAddr="127.0.0.1:3479".parse().unwrap();
        let wrong_source:SocketAddr="127.0.0.1:3480".parse().unwrap();
        let token=[8;16];
        let observed="192.0.2.55:44000".parse().unwrap();
        let old=mux.relay_socket_slot();
        let echo=build_relay_qad_echo(&token,observed);
        assert!(!process_fixture(&mux_sock,&old,relay,echo.clone()));
        assert_eq!(mux.relay_observed_addr(),None);
        {
            let mut q=mux.relay_qad.lock().unwrap();
            q.track(relay,token,old.generation,Instant::now());
        }
        assert!(!process_fixture(&mux_sock,&old,wrong_source,echo.clone()));
        assert!(!process_fixture(&mux_sock,&old,relay,build_relay_qad_echo(&[9;16],observed)));
        assert_eq!(mux.relay_observed_addr(),None);
        assert!(!process_fixture(&mux_sock,&old,relay,echo.clone()));
        assert_eq!(mux.relay_observed_addr(),Some(observed));
        let fake="192.0.2.56:44001".parse().unwrap();
        assert!(!process_fixture(&mux_sock,&old,relay,build_relay_qad_echo(&token,fake)));
        assert_eq!(mux.relay_observed_addr(),Some(observed), "consumed receipt does not replay");
        mux.relay_qad.lock().unwrap().track(relay,token,old.generation,Instant::now());
        mux.rebind_sockets_for_handover().unwrap();
        let current=mux.relay_socket_slot();
        assert_ne!(current.generation,old.generation);
        assert!(!process_fixture(&mux_sock,&old,relay,echo.clone()));
        assert!(!process_fixture(&mux_sock,&current,relay,echo.clone()));
        assert_eq!(mux.relay_observed_addr(),None);
        mux.relay_qad.lock().unwrap().track(relay,token,current.generation,Instant::now()-QAD_REPLY_TTL-Duration::from_millis(1));
        assert!(!process_fixture(&mux_sock,&current,relay,echo.clone()));
        assert_eq!(mux.relay_observed_addr(),None);
        mux.relay_qad.lock().unwrap().track(relay,token,current.generation,Instant::now());
        assert!(!process_fixture(&mux_sock,&current,relay,echo));
        assert_eq!(mux.relay_observed_addr(),Some(observed));
    }

    #[tokio::test]
    async fn known_direct_candidates_and_family_filter_unscoped_link_local() {
        let (_sock, mux, _ch) = bind_mux_socket(0).unwrap();
        let unscoped_fe80: SocketAddr = "[fe80::1]:44330".parse().unwrap();
        let scoped_fe80: SocketAddr = "[fe80::1%12]:44330".parse().unwrap();
        let pub_v6: SocketAddr = "[240e:390:1234::1]:44330".parse().unwrap();
        let pub_v4: SocketAddr = "203.0.113.20:44330".parse().unwrap();
        let mapped_v4: SocketAddr = "[::ffff:203.0.113.21]:44331".parse().unwrap();

        mux.register_known_direct(unscoped_fe80);
        assert!(mux.known_direct_candidates().is_empty());
        assert_eq!(mux.known_direct_for_family(true), None);

        mux.register_known_direct(pub_v4);
        mux.register_known_direct(pub_v6);
        mux.register_known_direct(mapped_v4);
        mux.register_known_direct(scoped_fe80);

        let all = mux.known_direct_candidates();
        assert!(!all.contains(&unscoped_fe80));
        assert!(all.contains(&pub_v4));
        assert!(all.contains(&pub_v6));
        assert!(all.contains(&"203.0.113.21:44331".parse().unwrap()));
        assert!(all.contains(&scoped_fe80));
        assert_eq!(mux.known_direct_for_family(false), Some("203.0.113.21:44331".parse().unwrap()));
        assert_eq!(mux.known_direct_for_family(true), Some(scoped_fe80));

        // Handover invalidation must wipe both v4/v6 slots and candidate list even when active is Direct.
        mux.set_logical_peer_alias(
            RELAY_VIRTUAL_PEER_V4,
            PhysicalTarget::Direct(pub_v4),
            None,
        );
        mux.register_known_direct(pub_v6);
        assert_eq!(mux.known_direct_for_family(false), Some(pub_v4));
        assert_eq!(mux.known_direct_for_family(true), Some(pub_v6));
        mux.clear_known_direct();
        assert!(mux.known_direct_candidates().is_empty());
        assert_eq!(mux.known_direct_for_family(false), None);
        assert_eq!(mux.known_direct_for_family(true), None);
    }

    #[tokio::test]
    async fn rebind_sockets_for_handover_clears_stale_relay_qad_addr() {
        let (_sock, mux, _ch) = bind_mux_socket(0).unwrap();
        let pre_handover_pub: SocketAddr = "203.0.113.55:44330".parse().unwrap();
        let generation = mux.relay_socket_slot().generation;
        mux.relay_qad.lock().unwrap().observation = Some((generation, pre_handover_pub));
        assert_eq!(mux.relay_observed_addr(), Some(pre_handover_pub));

        let new_local = mux.rebind_sockets_for_handover().unwrap();
        assert_ne!(new_local.port(), 0);
        assert_eq!(
            mux.relay_observed_addr(),
            None,
            "rebind_sockets_for_handover must clear stale pre-handover relay_qad_addr"
        );
    }

    #[test]
    fn dual_stack_socket_sets_v6only_false_and_normalizes_symmetrically() {
        let std_sock = bind_dual_stack_std_plain(0, 64 * 1024).unwrap();
        let local = std_sock.local_addr().unwrap();
        if local.is_ipv6() {
            // Functional proof that IPV6_V6ONLY=false is active: dual-stack [::] socket receives IPv4 traffic
            let v4_sender = std::net::UdpSocket::bind("127.0.0.1:0").unwrap();
            let v4_target = SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), local.port());
            v4_sender.send_to(b"dual-stack-v4-ping", v4_target).unwrap();
            std_sock
                .set_read_timeout(Some(Duration::from_secs(1)))
                .unwrap();
            let mut buf = [0u8; 64];
            let (n, from_raw) = std_sock.recv_from(&mut buf).unwrap();
            assert_eq!(&buf[..n], b"dual-stack-v4-ping");
            assert_eq!(unwrap_v4_mapped(from_raw).ip(), IpAddr::V4(Ipv4Addr::LOCALHOST));
        }

        let v6_local: SocketAddr = "[::]:50000".parse().unwrap();
        let v4_local: SocketAddr = "0.0.0.0:50000".parse().unwrap();
        let v4_peer: SocketAddr = "192.168.1.50:44330".parse().unwrap();
        let mapped = normalize_target(v6_local, v4_peer);
        assert_eq!(mapped, "[::ffff:192.168.1.50]:44330".parse::<SocketAddr>().unwrap());
        assert_eq!(normalize_target(v4_local, mapped), v4_peer);
        assert_eq!(unwrap_v4_mapped(mapped), v4_peer);
    }

    #[test]
    fn interface_route_error_classifier_matches_unreachable_and_ignores_would_block() {
        assert!(is_interface_route_error(&io::Error::new(
            io::ErrorKind::NetworkUnreachable,
            "net unreach"
        )));
        assert!(is_interface_route_error(&io::Error::new(
            io::ErrorKind::HostUnreachable,
            "host unreach"
        )));
        assert!(is_interface_route_error(&io::Error::new(
            io::ErrorKind::AddrNotAvailable,
            "addr not avail"
        )));
        #[cfg(windows)]
        {
            assert!(is_interface_route_error(&io::Error::from_raw_os_error(10051)));
            assert!(is_interface_route_error(&io::Error::from_raw_os_error(10065)));
            assert!(is_interface_route_error(&io::Error::from_raw_os_error(10022)));
            assert!(!is_interface_route_error(&io::Error::from_raw_os_error(10035)));
        }
        assert!(!is_interface_route_error(&io::Error::new(
            io::ErrorKind::WouldBlock,
            "would block"
        )));
    }

    #[tokio::test]
    async fn mux_demuxes_both_26b_and_1200b_mtu_probes_and_unpins_stale_bypass() {
        let (mux_sock, mux_handle, mut channels) = bind_mux_socket(0).unwrap();
        let local = mux_handle.local_addr();
        let _endpoint = quinn::Endpoint::new_with_abstract_socket(
            mux_endpoint_config(),
            None,
            Arc::new(mux_sock),
            Arc::new(quinn::TokioRuntime),
        )
        .unwrap();

        let sender = UdpSocket::bind("127.0.0.1:0").await.unwrap();
        let dst = SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), local.port());

        let mut probe_1200 = vec![0u8; 1200];
        probe_1200[0] = MAGIC_PROBE;
        probe_1200[1] = 0x01;
        probe_1200[2..10].copy_from_slice(&[0x42; 8]);
        sender.send_to(&probe_1200, dst).await.unwrap();

        let pkt = tokio::time::timeout(Duration::from_secs(2), channels.probe_rx.recv())
            .await
            .unwrap()
            .unwrap();
        assert_eq!(pkt.data.len(), 1200);
        assert_eq!(pkt.data[0], MAGIC_PROBE);

        // Simulate a stale pinned interface index and verify error-driven refresh unbinds cleanly.
        *mux_handle.bypass_if_index.write().unwrap() = Some(999_999);
        let refreshed = mux_handle.refresh_tun_bypass_on_error(
            "8.8.8.8:3478".parse().unwrap(),
            &io::Error::new(io::ErrorKind::NetworkUnreachable, "stale nic"),
        );
        assert!(refreshed, "stale bypass index must be refreshed/unbound on route error");
        assert_ne!(
            mux_handle.tun_bypass_if_index(),
            Some(999_999),
            "dead interface index must not remain pinned"
        );
    }
}
