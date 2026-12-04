//! Single-UDP-socket multiplexer implementing `quinn::AsyncUdpSocket`.
//!
//! RFC 9000 guarantees every QUIC v1 packet has Fixed Bit `0x40` set (`(byte0 & 0x40) != 0`),
//! so first bytes `0x00..=0x3F` are 100% mathematically disjoint from QUIC:
//! - `0x00 | 0x01` (with STUN magic cookie) -> RFC 5389 STUN Binding
//! - `0x02` -> Qlink authenticated P2P hole-punch Probe (`PING` / `PONG`)
//! - `0x03` -> Qlink Relay Envelope (`[0x03 | 16B session_token | quic_payload]`)
//! - Everything else -> delivered directly to `quinn::Endpoint` with zero extra copies.

use crate::nic;
use crate::signaling::SignalSender;
use crate::stun;
use anyhow::Result;
use quinn::udp::{RecvMeta, Transmit};
use quinn::{AsyncUdpSocket, UdpPoller};
use std::fmt;
use std::io::{self, IoSliceMut};
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use std::pin::Pin;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, RwLock};
use std::task::{Context, Poll};
use std::time::{Duration, Instant};
use tokio::net::UdpSocket;
use tokio::sync::mpsc;

pub const MAGIC_PROBE: u8 = 0x02;
pub const MAGIC_RELAY: u8 = 0x03;
/// Phase 2.3: DF-flag PMTU probe magic (`0x04`, disjoint from QUIC Fixed Bit `0x40`).
pub const MAGIC_PMTU: u8 = 0x04;
pub const PMTU_KIND_REQ: u8 = 0x01;
pub const PMTU_KIND_ACK: u8 = 0x02;
pub const PMTU_ACK_LEN: usize = 12; // [0x04 | 0x02 | 8B nonce | u16 BE recv_len]
pub const RELAY_HEADER_LEN: usize = 1 + 16;

/// Non-routable RFC 5737 TEST-NET-1 virtual peer address used internally by `quinn`
/// whenever a connection routes through the backup Relay server (UDP or WebSocket).
pub const RELAY_VIRTUAL_PEER_V4: SocketAddr =
    SocketAddr::new(IpAddr::V4(Ipv4Addr::new(192, 0, 2, 254)), 44300);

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

#[derive(Debug)]
pub struct DemuxPacket {
    pub from: SocketAddr,
    pub data: Vec<u8>,
}

/// Shared handle to send raw STUN/Probe/Relay control packets and configure relay routing
/// on the exact same UDP socket owned by `quinn::Endpoint`.
#[derive(Clone)]
pub struct MuxHandle {
    socket: Arc<RwLock<Arc<UdpSocket>>>,
    relay: Arc<RwLock<Option<RelayRoute>>>,
    ws_relay: Arc<RwLock<Option<WsRelayRoute>>>,
    peer_alias: Arc<RwLock<Option<PeerAliasState>>>,
    mux_origin: Instant,
    last_quic_rx_ms: Arc<AtomicU64>,
    /// `0` when no outbound traffic is currently unanswered; otherwise `ms + 1` since `mux_origin`
    /// of the first outbound QUIC packet sent since the last received QUIC packet.
    unanswered_since_ms_plus1: Arc<AtomicU64>,
    ws_inbound_tx: mpsc::Sender<Vec<u8>>,
    direct_inbound_tx: mpsc::Sender<(SocketAddr, Vec<u8>)>,
    socket_swap_tx: mpsc::Sender<()>,
    local_addr: Arc<RwLock<SocketAddr>>,
    bypass_if_index: Arc<RwLock<Option<u32>>>,
}

impl MuxHandle {
    pub fn local_addr(&self) -> SocketAddr {
        *self.local_addr.read().unwrap()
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
        if nic::OverlayNicPolicy::from_env().is_enabled() {
            return None;
        }
        let if_idx = nic::tun_bypass_if_index()?;
        let sock = self.socket.read().unwrap().clone();
        match pin_udp_to_interface(&sock, if_idx) {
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

    fn current_socket(&self) -> (Arc<UdpSocket>, SocketAddr) {
        let sock = self.socket.read().unwrap().clone();
        let addr = *self.local_addr.read().unwrap();
        (sock, addr)
    }

    pub async fn send_raw(&self, data: &[u8], to: SocketAddr) -> io::Result<usize> {
        let (sock, local) = self.current_socket();
        let target = normalize_target(local, to);
        sock.send_to(data, target).await
    }

    /// Re-injects an early QUIC datagram (e.g. Viewer's QUIC Initial received on a winning
    /// auxiliary Birthday-Attack socket right before promotion) so `quinn` processes it with 0ms loss.
    pub fn inject_direct_datagram(&self, from: SocketAddr, data: Vec<u8>) {
        let _ = self.direct_inbound_tx.try_send((from, data));
    }

    /// Atomically promotes a winning auxiliary Birthday-Attack UDP socket to become
    /// the active QUIC socket owned by `MuxUdpSocket`, upgrading its OS buffers to 4 MiB
    /// and immediately waking `quinn`'s `poll_recv` loop.
    pub fn promote_socket(&self, new_socket: Arc<UdpSocket>) -> io::Result<SocketAddr> {
        let new_addr = new_socket.local_addr()?;
        let sock_ref = socket2::SockRef::from(&*new_socket);
        let _ = sock_ref.set_recv_buffer_size(4 * 1024 * 1024);
        let _ = sock_ref.set_send_buffer_size(4 * 1024 * 1024);
        *self.socket.write().unwrap() = new_socket;
        *self.local_addr.write().unwrap() = new_addr;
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
        *self.ws_relay.write().unwrap() = route;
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

    /// Sends a 17-byte `[0x03 | token]` registration datagram to the relay server so it
    /// learns our NAT-mapped UDP address before QUIC packets flow.
    pub async fn register_with_relay(&self, server_addr: SocketAddr, token: [u8; 16]) -> io::Result<()> {
        let mut pkt = [0u8; RELAY_HEADER_LEN];
        pkt[0] = MAGIC_RELAY;
        pkt[1..17].copy_from_slice(&token);
        self.send_raw(&pkt, server_addr).await?;
        Ok(())
    }

    /// Phase 2.2: Arms the Logical Peer Alias table for seamless Relay <-> P2P hot switching.
    pub fn set_logical_peer_alias(
        &self,
        logical_peer: SocketAddr,
        active: PhysicalTarget,
        armed_relay: Option<RelayRoute>,
    ) {
        let known_direct = match &active {
            PhysicalTarget::Direct(addr) => Some(unwrap_v4_mapped(*addr)),
            _ => None,
        };
        let norm_active = match active {
            PhysicalTarget::Direct(addr) => PhysicalTarget::Direct(unwrap_v4_mapped(addr)),
            other => other,
        };
        let now_ms = self.mux_origin.elapsed().as_millis() as u64;
        self.last_quic_rx_ms.store(now_ms, Ordering::Relaxed);
        self.unanswered_since_ms_plus1.store(0, Ordering::Relaxed);
        *self.peer_alias.write().unwrap() = Some(PeerAliasState {
            logical_peer: unwrap_v4_mapped(logical_peer),
            active: norm_active,
            dual_send: None,
            rescue_guard_until: Instant::now(),
            armed_relay,
            known_direct,
            switch_count: 0,
            last_quic_rx_at: Instant::now(),
            unanswered_tx_ms: 0,
            rescued_to_relay: false,
        });
    }

    /// Pre-registers a verified P2P candidate address so inbound Direct QUIC packets from it
    /// are transparently rewritten to `logical_peer` even before the outbound flip completes.
    pub fn register_known_direct(&self, addr: SocketAddr) {
        if let Some(alias) = self.peer_alias.write().unwrap().as_mut() {
            alias.known_direct = Some(unwrap_v4_mapped(addr));
        }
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
                alias.known_direct = Some(norm);
                PhysicalTarget::Direct(norm)
            }
            PhysicalTarget::UdpRelay(route) => {
                alias.armed_relay = Some(route.clone());
                PhysicalTarget::UdpRelay(route)
            }
            PhysicalTarget::WsRelay => PhysicalTarget::WsRelay,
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
        alias.switch_count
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
        Some(relay)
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

/// Maps IPv4 destination to IPv4-mapped IPv6 if our socket is dual-stack `[::]`.
pub fn normalize_target(local: SocketAddr, to: SocketAddr) -> SocketAddr {
    match (local, to) {
        (SocketAddr::V6(_), SocketAddr::V4(v4)) => {
            SocketAddr::new(IpAddr::V6(v4.ip().to_ipv6_mapped()), v4.port())
        }
        _ => to,
    }
}

/// Unwraps IPv4-mapped IPv6 source addresses back to clean `SocketAddr::V4`.
pub fn unwrap_v4_mapped(addr: SocketAddr) -> SocketAddr {
    match addr {
        SocketAddr::V6(v6) => {
            if let Some(v4) = v6.ip().to_ipv4_mapped() {
                SocketAddr::new(IpAddr::V4(v4), v6.port())
            } else {
                addr
            }
        }
        v4 => v4,
    }
}

pub struct MuxChannels {
    pub stun_rx: mpsc::Receiver<DemuxPacket>,
    pub probe_rx: mpsc::Receiver<DemuxPacket>,
}

/// Binds a dual-stack UDP socket (falls back to IPv4 `0.0.0.0:0` if IPv6 is unavailable)
/// and returns `(MuxUdpSocket_for_quinn, MuxHandle, MuxChannels)`.
pub fn bind_mux_socket(bind_port: u16) -> Result<(MuxUdpSocket, MuxHandle, MuxChannels)> {
    let std_sock = bind_dual_stack_std(bind_port, 4 * 1024 * 1024)?;
    std_sock.set_nonblocking(true)?;
    let socket = Arc::new(UdpSocket::from_std(std_sock)?);
    let local_addr = socket.local_addr()?;
    let shared_socket = Arc::new(RwLock::new(socket));
    let shared_local_addr = Arc::new(RwLock::new(local_addr));
    let relay = Arc::new(RwLock::new(None));
    let ws_relay = Arc::new(RwLock::new(None));
    let peer_alias = Arc::new(RwLock::new(None));
    let mux_origin = Instant::now();
    let last_quic_rx_ms = Arc::new(AtomicU64::new(0));
    let unanswered_since_ms_plus1 = Arc::new(AtomicU64::new(0));
    let (stun_tx, stun_rx) = mpsc::channel(64);
    let (probe_tx, probe_rx) = mpsc::channel(512);
    let (ws_inbound_tx, ws_inbound_rx) = mpsc::channel(512);
    let (direct_inbound_tx, direct_inbound_rx) = mpsc::channel(32);
    let (socket_swap_tx, socket_swap_rx) = mpsc::channel(4);

    let handle = MuxHandle {
        socket: shared_socket.clone(),
        relay: relay.clone(),
        ws_relay: ws_relay.clone(),
        peer_alias: peer_alias.clone(),
        mux_origin,
        last_quic_rx_ms: last_quic_rx_ms.clone(),
        unanswered_since_ms_plus1: unanswered_since_ms_plus1.clone(),
        ws_inbound_tx,
        direct_inbound_tx,
        socket_swap_tx,
        local_addr: shared_local_addr.clone(),
        bypass_if_index: Arc::new(RwLock::new(None)),
    };
    let mux = MuxUdpSocket {
        socket: shared_socket,
        relay,
        ws_relay,
        peer_alias,
        mux_origin,
        last_quic_rx_ms,
        unanswered_since_ms_plus1,
        ws_inbound_rx: Mutex::new(ws_inbound_rx),
        direct_inbound_rx: Mutex::new(direct_inbound_rx),
        socket_swap_rx: Mutex::new(socket_swap_rx),
        local_addr: shared_local_addr,
        stun_tx,
        probe_tx,
    };
    Ok((mux, handle, MuxChannels { stun_rx, probe_rx }))
}

/// Binds a lightweight ephemeral UDP socket (32 KiB buffers) for Birthday-Attack Symmetric NAT punching.
/// Uses the same dual-stack family as `bind_mux_socket` so `promote_socket` never changes address family.
pub fn bind_aux_udp_socket() -> io::Result<UdpSocket> {
    bind_aux_udp_socket_on(None)
}

/// Binds an auxiliary Birthday-Attack UDP socket, optionally pinned to a physical NIC (TUN bypass).
pub fn bind_aux_udp_socket_on(bypass_if_index: Option<u32>) -> io::Result<UdpSocket> {
    let std_sock = bind_dual_stack_std(0, 32 * 1024)?;
    std_sock.set_nonblocking(true)?;
    let sock = UdpSocket::from_std(std_sock)?;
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
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

#[cfg(not(windows))]
pub fn pin_udp_to_interface(_sock: &UdpSocket, _if_index: u32) -> io::Result<()> {
    Ok(())
}

fn bind_dual_stack_std(port: u16, buf_bytes: usize) -> io::Result<std::net::UdpSocket> {
    use socket2::{Domain, Protocol, Socket, Type};
    // Try dual-stack IPv6 first so one single UDP port speaks BOTH IPv4 and Public IPv6!
    if let Ok(sock) = Socket::new(Domain::IPV6, Type::DGRAM, Some(Protocol::UDP)) {
        if sock.set_only_v6(false).is_ok() {
            let _ = sock.set_recv_buffer_size(buf_bytes);
            let _ = sock.set_send_buffer_size(buf_bytes);
            let addr = SocketAddr::new(IpAddr::V6(Ipv6Addr::UNSPECIFIED), port);
            if sock.bind(&addr.into()).is_ok() {
                return Ok(sock.into());
            }
        }
    }
    // Fallback to IPv4-only if OS disabled IPv6 stack.
    let sock = Socket::new(Domain::IPV4, Type::DGRAM, Some(Protocol::UDP))?;
    let _ = sock.set_recv_buffer_size(buf_bytes);
    let _ = sock.set_send_buffer_size(buf_bytes);
    let addr = SocketAddr::new(IpAddr::V4(Ipv4Addr::UNSPECIFIED), port);
    sock.bind(&addr.into())?;
    Ok(sock.into())
}

pub struct MuxUdpSocket {
    socket: Arc<RwLock<Arc<UdpSocket>>>,
    relay: Arc<RwLock<Option<RelayRoute>>>,
    ws_relay: Arc<RwLock<Option<WsRelayRoute>>>,
    peer_alias: Arc<RwLock<Option<PeerAliasState>>>,
    mux_origin: Instant,
    last_quic_rx_ms: Arc<AtomicU64>,
    unanswered_since_ms_plus1: Arc<AtomicU64>,
    ws_inbound_rx: Mutex<mpsc::Receiver<Vec<u8>>>,
    direct_inbound_rx: Mutex<mpsc::Receiver<(SocketAddr, Vec<u8>)>>,
    socket_swap_rx: Mutex<mpsc::Receiver<()>>,
    local_addr: Arc<RwLock<SocketAddr>>,
    stun_tx: mpsc::Sender<DemuxPacket>,
    probe_tx: mpsc::Sender<DemuxPacket>,
}

impl MuxUdpSocket {
    fn try_send_datagram(sock: &UdpSocket, payload: &[u8], target: SocketAddr) -> io::Result<()> {
        match sock.try_send_to(payload, target) {
            Ok(_) => Ok(()),
            Err(e) if e.kind() == io::ErrorKind::WouldBlock => Err(e),
            Err(e) => {
                // UDP is best-effort: a single unreachable IPv6/TUN/VPN address must NOT
                // abort `quinn::Connecting` in 0ms and force premature fallback to Relay!
                tracing::debug!(error = %e, %target, "Absorbing transient UDP send error");
                Ok(())
            }
        }
    }

    fn send_via_target(
        &self,
        sock: &UdpSocket,
        local_addr: SocketAddr,
        target: &PhysicalTarget,
        contents: &[u8],
    ) -> io::Result<()> {
        match target {
            PhysicalTarget::Direct(peer) => {
                let dst = normalize_target(local_addr, *peer);
                Self::try_send_datagram(sock, contents, dst)
            }
            PhysicalTarget::UdpRelay(route) => {
                let mut wrapped = Vec::with_capacity(RELAY_HEADER_LEN + contents.len());
                wrapped.push(MAGIC_RELAY);
                wrapped.extend_from_slice(&route.session_token);
                wrapped.extend_from_slice(contents);
                let dst = normalize_target(local_addr, route.server_addr);
                Self::try_send_datagram(sock, &wrapped, dst)
            }
            PhysicalTarget::WsRelay => {
                if let Some(ws) = self.ws_relay.read().unwrap().as_ref() {
                    let _ = ws.sig_tx.try_send_ws_relay(&ws.session_id_16, contents);
                }
                Ok(())
            }
        }
    }
}

impl fmt::Debug for MuxUdpSocket {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("MuxUdpSocket")
            .field("local_addr", &*self.local_addr.read().unwrap())
            .finish()
    }
}

#[derive(Debug)]
struct TokioUdpPoller {
    socket: Arc<RwLock<Arc<UdpSocket>>>,
}

impl UdpPoller for TokioUdpPoller {
    fn poll_writable(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        let sock = self.socket.read().unwrap().clone();
        sock.poll_send_ready(cx)
    }
}

impl AsyncUdpSocket for MuxUdpSocket {
    fn create_io_poller(self: Arc<Self>) -> Pin<Box<dyn UdpPoller>> {
        Box::pin(TokioUdpPoller {
            socket: self.socket.clone(),
        })
    }

    fn try_send(&self, transmit: &Transmit<'_>) -> io::Result<()> {
        let dest = unwrap_v4_mapped(transmit.destination);
        let local_addr = *self.local_addr.read().unwrap();
        let sock = self.socket.read().unwrap().clone();

        // 0. Phase 2.2 Logical Peer Alias Routing Table (supports Relay <-> P2P hot switch + 200ms dual-send overlap!)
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
            // Start unanswered-TX blackhole timer ONLY when we actually transmit outbound QUIC traffic!
            let now_plus1 = (self.mux_origin.elapsed().as_millis() as u64).saturating_add(1);
            let _ = self.unanswered_since_ms_plus1.compare_exchange(
                0,
                now_plus1,
                Ordering::Relaxed,
                Ordering::Relaxed,
            );
            let res = self.send_via_target(&sock, local_addr, &primary, transmit.contents);
            if let Some(secondary) = maybe_dual {
                // Best-effort duplicate on previous route during 200ms seamless overlap window
                let _ = self.send_via_target(&sock, local_addr, &secondary, transmit.contents);
            }
            return res;
        }

        // 1. UDP Backup Relay route (legacy / pre-alias)
        if let Some(route) = self.relay.read().unwrap().as_ref() {
            if dest == unwrap_v4_mapped(route.virtual_peer) {
                return self.send_via_target(
                    &sock,
                    local_addr,
                    &PhysicalTarget::UdpRelay(route.clone()),
                    transmit.contents,
                );
            }
        }
        // 2. WebSocket Relay Tunnel route (works over Cloudflare Hub even on double-symmetric 5G NAT!)
        if let Some(ws) = self.ws_relay.read().unwrap().as_ref() {
            if dest == unwrap_v4_mapped(ws.virtual_peer) {
                let _ = ws.sig_tx.try_send_ws_relay(&ws.session_id_16, transmit.contents);
                return Ok(());
            }
        }
        let target = normalize_target(local_addr, dest);
        Self::try_send_datagram(&sock, transmit.contents, target)
    }

    fn poll_recv(
        &self,
        cx: &mut Context<'_>,
        bufs: &mut [IoSliceMut<'_>],
        meta: &mut [RecvMeta],
    ) -> Poll<io::Result<usize>> {
        if bufs.is_empty() || meta.is_empty() {
            return Poll::Ready(Ok(0));
        }

        // Drain any socket-promotion wakeups & keep waker registered for future promotions
        if let Ok(mut swap_rx) = self.socket_swap_rx.lock() {
            while let Poll::Ready(Some(())) = swap_rx.poll_recv(cx) {}
        }

        let local_addr = *self.local_addr.read().unwrap();

        // 0) Deliver any early direct QUIC datagrams captured on a promoted Birthday-Attack socket
        if let Ok(mut rx) = self.direct_inbound_rx.lock() {
            if let Poll::Ready(Some((from, data))) = rx.poll_recv(cx) {
                let n = data.len().min(bufs[0].len());
                bufs[0][..n].copy_from_slice(&data[..n]);
                let addr = normalize_target(local_addr, from);
                meta[0] = RecvMeta {
                    addr,
                    len: n,
                    stride: n,
                    ecn: None,
                    dst_ip: None,
                };
                return Poll::Ready(Ok(1));
            }
        }

        // 1) Poll incoming E2EE QUIC datagram arriving via WebSocket Relay Tunnel
        //    (only deliver while ws_relay is active; drain/discard stale packets if direct P2P won)
        let ws_active = self.ws_relay.read().unwrap().is_some();
        if let Ok(mut rx) = self.ws_inbound_rx.lock() {
            while let Poll::Ready(Some(data)) = rx.poll_recv(cx) {
                if !ws_active {
                    continue;
                }
                // Auto-align handshake replies: if the peer fell back to WS Relay while we still
                // had a pre-armed UDP Relay route, clear `self.relay` so `try_send` replies over
                // the exact same WS Relay tunnel instead of splitting across unreachable UDP 3479.
                if self.peer_alias.read().unwrap().is_none()
                    && self.relay.read().unwrap().is_some()
                {
                    *self.relay.write().unwrap() = None;
                }
                let n = data.len().min(bufs[0].len());
                bufs[0][..n].copy_from_slice(&data[..n]);
                let addr = normalize_target(local_addr, RELAY_VIRTUAL_PEER_V4);
                meta[0] = RecvMeta {
                    addr,
                    len: n,
                    stride: n,
                    ecn: None,
                    dst_ip: None,
                };
                return Poll::Ready(Ok(1));
            }
        }

        loop {
            let sock = self.socket.read().unwrap().clone();
            let cur_local = *self.local_addr.read().unwrap();
            let mut read_buf = tokio::io::ReadBuf::new(&mut bufs[0]);
            match sock.poll_recv_from(cx, &mut read_buf) {
                Poll::Pending => return Poll::Pending,
                Poll::Ready(Err(e)) => {
                    // On Windows, ICMP Port Unreachable produces WSAECONNRESET (10054) and any
                    // oversized UDP packet (e.g., DF-PMTU probe > quinn recv buffer) produces
                    // WSAEMSGSIZE (10040); ignore both so one stray packet never disrupts quinn!
                    #[cfg(windows)]
                    if matches!(e.raw_os_error(), Some(10054 | 10040)) {
                        continue;
                    }
                    return Poll::Ready(Err(e));
                }
                Poll::Ready(Ok(from_raw)) => {
                    let from = unwrap_v4_mapped(from_raw);
                    let len = read_buf.filled().len();
                    if len == 0 {
                        continue;
                    }
                    let first = read_buf.filled()[0];

                    // 1) STUN response / request -> demux to STUN channel
                    if stun::is_stun_packet(read_buf.filled()) {
                        let _ = self.stun_tx.try_send(DemuxPacket {
                            from,
                            data: read_buf.filled().to_vec(),
                        });
                        continue;
                    }

                    // 2) Qlink P2P Probe packet -> demux to Probe channel
                    if first == MAGIC_PROBE {
                        let _ = self.probe_tx.try_send(DemuxPacket {
                            from,
                            data: read_buf.filled().to_vec(),
                        });
                        continue;
                    }

                    // 2.5) Phase 2.3 DF-PMTU probe request -> non-amplifying 12B ACK echo
                    // (request >= 1200B, reply = 12B -> < 0.01x amplification, zero extra port needed!)
                    if first == MAGIC_PMTU {
                        if len >= 1200 && len <= 1500 && read_buf.filled()[1] == PMTU_KIND_REQ {
                            let mut ack = [0u8; PMTU_ACK_LEN];
                            ack[0] = MAGIC_PMTU;
                            ack[1] = PMTU_KIND_ACK;
                            ack[2..10].copy_from_slice(&read_buf.filled()[2..10]);
                            ack[10..12].copy_from_slice(&(len as u16).to_be_bytes());
                            let _ = sock.try_send_to(&ack, from_raw);
                        }
                        continue;
                    }

                    // 3) Qlink Relay Envelope -> unwrap 17B header & map to logical/virtual peer addr for quinn.
                    //    Phase 2.2 Unilateral Token Self-Rescue: if peer switches back to armed Relay during a
                    //    P2P blackhole (>400ms), receiving a valid `[0x03 | token | quic]` packet AUTOMATICALLY
                    //    flips our outbound alias back to Relay with ZERO signaling round-trip!
                    if first == MAGIC_RELAY {
                        if len <= RELAY_HEADER_LEN {
                            continue;
                        }
                        let token_slice = &read_buf.filled()[1..RELAY_HEADER_LEN];
                        let mut matched_peer: Option<SocketAddr> = None;
                        let mut need_rescue_flip = false;

                        if let Some(alias) = self.peer_alias.read().unwrap().as_ref() {
                            let token_ok = alias
                                .armed_relay
                                .as_ref()
                                .is_some_and(|r| r.session_token.as_slice() == token_slice);
                            if token_ok {
                                self.last_quic_rx_ms.store(
                                    self.mux_origin.elapsed().as_millis() as u64,
                                    Ordering::Relaxed,
                                );
                                self.unanswered_since_ms_plus1.store(0, Ordering::Relaxed);
                                let now = Instant::now();
                                let in_overlap = now < alias.rescue_guard_until
                                    || alias
                                        .dual_send
                                        .as_ref()
                                        .is_some_and(|(_, until)| now < *until);
                                if matches!(alias.active, PhysicalTarget::Direct(_)) && !in_overlap {
                                    need_rescue_flip = true;
                                }
                                matched_peer = Some(alias.logical_peer);
                            }
                        }

                        if need_rescue_flip {
                            if let Some(alias) = self.peer_alias.write().unwrap().as_mut() {
                                let now = Instant::now();
                                let in_overlap = now < alias.rescue_guard_until
                                    || alias
                                        .dual_send
                                        .as_ref()
                                        .is_some_and(|(_, until)| now < *until);
                                if matches!(alias.active, PhysicalTarget::Direct(_)) && !in_overlap {
                                    if let Some(armed) = alias.armed_relay.clone() {
                                        alias.active = PhysicalTarget::UdpRelay(armed);
                                        alias.dual_send = None;
                                        alias.rescued_to_relay = true;
                                        alias.switch_count = alias.switch_count.saturating_add(1);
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
                                if token_slice == route.session_token.as_slice() {
                                    Some(route.virtual_peer)
                                } else {
                                    None
                                }
                            });
                        }

                        let Some(virtual_peer) = matched_peer else {
                            continue;
                        };
                        let payload_len = len - RELAY_HEADER_LEN;
                        // Shift payload left in-place inside bufs[0]
                        bufs[0].copy_within(RELAY_HEADER_LEN..len, 0);
                        let addr = normalize_target(cur_local, virtual_peer);
                        meta[0] = RecvMeta {
                            addr,
                            len: payload_len,
                            stride: payload_len,
                            ecn: None,
                            dst_ip: None,
                        };
                        return Poll::Ready(Ok(1));
                    }

                    // 4) Standard QUIC packet -> lock-free read + atomic rx timestamp (zero hot-path write lock!)
                    let mut effective_addr = from_raw;
                    let mut need_direct_heal = false;
                    if let Some(alias) = self.peer_alias.read().unwrap().as_ref() {
                        let matches_direct = matches!(alias.active, PhysicalTarget::Direct(p) if p == from)
                            || alias.known_direct == Some(from)
                            || alias.logical_peer == from;
                        if matches_direct {
                            self.last_quic_rx_ms.store(
                                self.mux_origin.elapsed().as_millis() as u64,
                                Ordering::Relaxed,
                            );
                            self.unanswered_since_ms_plus1.store(0, Ordering::Relaxed);
                            effective_addr = normalize_target(cur_local, alias.logical_peer);
                            // Self-heal split-brain: if unilateral Relay rescue triggered during a brief
                            // wireless jitter spike while Direct packets are STILL arriving from the peer
                            // (and Relay wasn't active on the peer), immediately restore Direct outbound so
                            // ACKs never blackhole onto an unregistered Relay!
                            if alias.rescued_to_relay
                                && matches!(alias.active, PhysicalTarget::UdpRelay(_))
                            {
                                need_direct_heal = true;
                            }
                        }
                    }
                    if need_direct_heal {
                        if let Some(alias) = self.peer_alias.write().unwrap().as_mut() {
                            if alias.rescued_to_relay
                                && matches!(alias.active, PhysicalTarget::UdpRelay(_))
                            {
                                alias.active = PhysicalTarget::Direct(from);
                                alias.known_direct = Some(from);
                                alias.dual_send = None;
                                alias.rescued_to_relay = false;
                                alias.switch_count = alias.switch_count.saturating_add(1);
                                tracing::info!(
                                    peer = %from,
                                    "Healed outbound alias back to Direct P2P after receiving live Direct QUIC traffic"
                                );
                            }
                        }
                    }
                    meta[0] = RecvMeta {
                        addr: effective_addr,
                        len,
                        stride: len,
                        ecn: None,
                        dst_ip: None,
                    };
                    return Poll::Ready(Ok(1));
                }
            }
        }
    }

    fn local_addr(&self) -> io::Result<SocketAddr> {
        Ok(*self.local_addr.read().unwrap())
    }

    fn max_transmit_segments(&self) -> usize {
        1
    }

    fn max_receive_segments(&self) -> usize {
        1
    }

    fn may_fragment(&self) -> bool {
        false
    }
}
