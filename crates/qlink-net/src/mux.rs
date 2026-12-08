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
use quinn::udp::{RecvMeta, Transmit};
use quinn::{AsyncUdpSocket, UdpPoller};
use std::fmt;
use std::io::{self, IoSliceMut};
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use std::pin::Pin;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, RwLock};
use std::task::{Context, Poll};
use std::time::{Duration, Instant};
use tokio::net::UdpSocket;
use tokio::sync::mpsc;

pub const MAGIC_PROBE: u8 = 0x02;
pub const MAGIC_RELAY: u8 = 0x03;
/// QLK-037: Authenticated `probe_key` MAC rescue sub-kind carried inside a `0x03` relay envelope.
pub const PROBE_KIND_RESCUE: u8 = 0x03;
/// Phase 2.3: DF-flag PMTU probe magic (`0x04`, disjoint from QUIC Fixed Bit `0x40`).
pub const MAGIC_PMTU: u8 = 0x04;
/// M4: Relay QUIC Address Discovery (QAD) echo magic (`0x05`, disjoint from QUIC Fixed Bit `0x40`).
pub const MAGIC_RELAY_QAD: u8 = 0x05;
pub const PMTU_KIND_REQ: u8 = 0x01;
pub const PMTU_KIND_ACK: u8 = 0x02;
pub const PMTU_ACK_LEN: usize = 12; // [0x04 | 0x02 | 8B nonce | u16 BE recv_len]
pub const RELAY_HEADER_LEN: usize = 1 + 16;
const STACK_RELAY_BUF_LEN: usize = 1536;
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
        4 if data.len() >= 24 => {
            let ip = Ipv4Addr::new(data[20], data[21], data[22], data[23]);
            Some((token, SocketAddr::new(IpAddr::V4(ip), port)))
        }
        6 if data.len() >= 36 => {
            let octets: [u8; 16] = data[20..36].try_into().ok()?;
            let ip = Ipv6Addr::from(octets);
            Some((token, SocketAddr::new(IpAddr::V6(ip), port)))
        }
        _ => None,
    }
}

#[derive(Clone, Debug)]
struct SocketSlot {
    sock: Arc<UdpSocket>,
    local_addr: SocketAddr,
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
}

pub fn qlk037_auth_flip_enabled() -> bool {
    std::env::var("QLINK_S5_QLK037_AUTH_FLIP")
        .ok()
        .map(|v| {
            let t = v.trim();
            t != "0" && !t.eq_ignore_ascii_case("false")
        })
        .unwrap_or(true)
}

/// Computes total QUIC frames that succeeded AEAD header-unprotection + decryption in `quinn`.
/// Only genuinely authenticated QUIC packets advance this counter (forged 18B garbage cannot).
pub fn quic_aead_decrypted_frame_count(stats: &quinn::ConnectionStats) -> u64 {
    let f = &stats.frame_rx;
    f.acks
        .saturating_add(f.crypto)
        .saturating_add(f.datagram)
        .saturating_add(u64::from(f.handshake_done))
        .saturating_add(f.max_data)
        .saturating_add(f.max_stream_data)
        .saturating_add(f.max_streams_bidi)
        .saturating_add(f.max_streams_uni)
        .saturating_add(f.new_connection_id)
        .saturating_add(f.new_token)
        .saturating_add(f.path_challenge)
        .saturating_add(f.path_response)
        .saturating_add(f.ping)
        .saturating_add(f.reset_stream)
        .saturating_add(f.retire_connection_id)
        .saturating_add(f.stop_sending)
        .saturating_add(f.stream)
}

/// Stage 5.2: Pre-disconnect send/receive gap diagnostics for pinpointing NAT mapping timeouts.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DisconnectGapSnapshot {
    pub last_rx_gap_ms: u64,
    pub last_tx_gap_ms: u64,
    pub unanswered_tx_ms: u64,
    pub last_direct_pong_gap_ms: Option<u64>,
    pub active_route: &'static str,
    pub switch_count: u64,
    pub nat_timeout_suspected: bool,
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
    pub prev_direct: Option<SocketAddr>,
    pub switch_count: u64,
    pub last_quic_rx_at: Instant,
    /// Duration (in ms) of continuous unanswered outbound QUIC traffic (`0` when idle or receiving ACKs/data).
    /// Prevents idle static desktops from falsely triggering `>400ms` P2P blackhole self-rescue!
    pub unanswered_tx_ms: u64,
    pub rescued_to_relay: bool,
    /// Timestamp of the last switch/rescue (used for anti-flap dwell hysteresis).
    pub last_switch_at: Instant,
    /// QLK-037: Pending inbound `0x03` rescue awaiting QUIC AEAD decryption progress `(armed_at, baseline_aead_rx)`.
    pub pending_relay_rescue: Option<(Instant, u64)>,
    /// Stage 5.3: Consecutive verified spaced direct packets observed while rescued on Relay `(count, last_seen)`.
    pub direct_heal_streak: (u32, Option<Instant>),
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
/// on the exact same dual-socket multiplexer owned by `quinn::Endpoint`.
#[derive(Clone)]
pub struct MuxHandle {
    /// Primary / relay-anchored UDP socket (never clobbered by live background birthday promotion).
    relay_slot: Arc<RwLock<SocketSlot>>,
    /// Dedicated promoted Direct P2P UDP socket (installed when background birthday wins on a live session).
    direct_slot: Arc<RwLock<Option<SocketSlot>>>,
    relay: Arc<RwLock<Option<RelayRoute>>>,
    ws_relay: Arc<RwLock<Option<WsRelayRoute>>>,
    cf_ws_active: Arc<AtomicBool>,
    peer_alias: Arc<RwLock<Option<PeerAliasState>>>,
    mux_origin: Instant,
    last_quic_rx_ms: Arc<AtomicU64>,
    last_quic_tx_ms: Arc<AtomicU64>,
    last_direct_pong_ms_plus1: Arc<AtomicU64>,
    /// `0` when no outbound traffic is currently unanswered; otherwise `ms + 1` since `mux_origin`
    /// of the first outbound QUIC packet sent since the last received QUIC packet.
    unanswered_since_ms_plus1: Arc<AtomicU64>,
    /// QLK-037: Monotonically increasing count of QUIC frames authenticated by AEAD decryption.
    aead_rx_count: Arc<AtomicU64>,
    /// QLK-037: Session probe key for authenticating `0x03` MAC rescue frames.
    rescue_probe_key: Arc<RwLock<Option<[u8; 32]>>>,
    ws_inbound_tx: mpsc::Sender<Vec<u8>>,
    direct_inbound_tx: mpsc::Sender<(SocketAddr, Vec<u8>)>,
    socket_swap_tx: mpsc::Sender<()>,
    bypass_if_index: Arc<RwLock<Option<u32>>>,
    /// Most recent public address echoed by our UDP Relay via QAD (`0x05`).
    relay_qad_addr: Arc<RwLock<Option<SocketAddr>>>,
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

    /// Returns the latest public address observed by the UDP Relay server (QAD `0x05`), if any.
    pub fn relay_observed_addr(&self) -> Option<SocketAddr> {
        *self.relay_qad_addr.read().unwrap()
    }

    pub fn tun_bypass_if_index(&self) -> Option<u32> {
        *self.bypass_if_index.read().unwrap()
    }

    /// QLK-022: Pins this UDP socket directly to the physical NIC ONLY when explicitly opted in
    /// (`QLINK_ALLOW_TUN_BYPASS=1`) and a userspace TUN proxy hijacks the Windows default route.
    /// Never silently bypasses corporate VPNs; emits explicit audit/user guidance when TUN is detected.
    pub fn enable_tun_bypass(&self) -> Option<u32> {
        let policy = nic::TunBypassPolicy::from_env();
        self.enable_tun_bypass_with_policy(policy.is_allowed())
    }

    /// QLK-022: Explicit policy-controlled TUN bypass with clear operator/user notice.
    pub fn enable_tun_bypass_with_policy(&self, allow_tun_bypass: bool) -> Option<u32> {
        if nic::OverlayNicPolicy::from_env().is_enabled() {
            return None;
        }
        let if_idx = nic::tun_bypass_if_index()?;
        if !allow_tun_bypass {
            *self.bypass_if_index.write().unwrap() = None;
            tracing::warn!(
                candidate_if_index = if_idx,
                "QLK-022: TUN/VPN default-route hijack detected; TUN bypass is disabled by policy (set QLINK_ALLOW_TUN_BYPASS=1 or enable in Settings to allow bypassing TUN for direct P2P)"
            );
            return None;
        }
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
                    "QLK-022: Explicit TUN bypass active — pinned P2P/QUIC UDP socket to physical NIC"
                );
                Some(if_idx)
            }
            Err(e) => {
                tracing::warn!(if_index = if_idx, error = %e, "Failed to pin UDP socket to physical NIC");
                None
            }
        }
    }

    /// Stage 5.4: Rebinds the primary UDP socket after an OS network switch (Wi-Fi <-> 5G / AP roam / DHCP IP change),
    /// drops any stale dedicated `direct_slot`, reapplies explicit TUN bypass policy, and wakes `quinn` immediately.
    pub fn rebind_for_network_change(&self) -> io::Result<SocketAddr> {
        let std_sock = bind_dual_stack_std(0, 4 * 1024 * 1024)?;
        std_sock.set_nonblocking(true)?;
        let new_sock = Arc::new(UdpSocket::from_std(std_sock)?);
        let new_addr = new_sock.local_addr()?;
        *self.direct_slot.write().unwrap() = None;
        *self.relay_slot.write().unwrap() = SocketSlot {
            sock: new_sock,
            local_addr: new_addr,
        };
        *self.relay_qad_addr.write().unwrap() = None;
        let _ = self.enable_tun_bypass();
        let _ = self.socket_swap_tx.try_send(());
        Ok(new_addr)
    }

    /// QLK-037: Registers the session's 32-byte `probe_key` so authenticated `0x03` rescue frames can be verified.
    pub fn set_probe_key(&self, key: [u8; 32]) {
        *self.rescue_probe_key.write().unwrap() = Some(key);
    }

    /// QLK-037: Synchronizes the cumulative count of QUIC frames authenticated by AEAD decryption.
    /// If a `0x03` relay rescue packet was pending AEAD verification and `total` strictly advanced
    /// within the verification window, atomically commits the flip to `PhysicalTarget::UdpRelay`.
    /// Returns `true` if a pending relay flip was just confirmed.
    pub fn sync_quic_aead_rx(&self, total_decrypted_frames: u64) -> bool {
        let prev = self.aead_rx_count.fetch_max(total_decrypted_frames, Ordering::AcqRel);
        let current = prev.max(total_decrypted_frames);
        let has_pending = self
            .peer_alias
            .read()
            .unwrap()
            .as_ref()
            .is_some_and(|a| a.pending_relay_rescue.is_some());
        if !has_pending {
            return false;
        }
        let mut guard = self.peer_alias.write().unwrap();
        let Some(alias) = guard.as_mut() else {
            return false;
        };
        let Some((since, baseline)) = alias.pending_relay_rescue else {
            return false;
        };
        let now = Instant::now();
        if since.elapsed() > Duration::from_millis(500) {
            alias.pending_relay_rescue = None;
            return false;
        }
        if current > baseline {
            alias.pending_relay_rescue = None;
            let in_overlap = now < alias.rescue_guard_until
                || alias
                    .dual_send
                    .as_ref()
                    .is_some_and(|(_, until)| now < *until);
            if matches!(alias.active, PhysicalTarget::Direct(_)) && !in_overlap {
                if let Some(armed) = alias.armed_relay.clone() {
                    let now_ms = self.mux_origin.elapsed().as_millis() as u64;
                    self.last_quic_rx_ms.store(now_ms, Ordering::Relaxed);
                    self.unanswered_since_ms_plus1.store(0, Ordering::Relaxed);
                    alias.active = PhysicalTarget::UdpRelay(armed);
                    alias.dual_send = None;
                    alias.rescued_to_relay = true;
                    alias.last_switch_at = now;
                    alias.direct_heal_streak = (0, None);
                    alias.switch_count = alias.switch_count.saturating_add(1);
                    tracing::warn!(
                        logical_peer = %alias.logical_peer,
                        switch_count = alias.switch_count,
                        "QLK-037: Authenticated Relay rescue confirmed after QUIC AEAD decryption progress"
                    );
                    return true;
                }
            }
        }
        false
    }

    /// Stage 5.2: Records a verified direct Disco PONG timestamp for NAT keepalive diagnostics.
    pub fn record_direct_pong(&self) {
        let now_plus1 = (self.mux_origin.elapsed().as_millis() as u64).saturating_add(1);
        self.last_direct_pong_ms_plus1.store(now_plus1, Ordering::Relaxed);
    }

    /// Stage 5.2: Captures pre-disconnect send/receive gap metrics to pinpoint NAT mapping timeouts.
    pub fn disconnect_gap_snapshot(&self) -> DisconnectGapSnapshot {
        let now_ms = self.mux_origin.elapsed().as_millis() as u64;
        let rx_ms = self.last_quic_rx_ms.load(Ordering::Relaxed);
        let tx_ms = self.last_quic_tx_ms.load(Ordering::Relaxed);
        let last_rx_gap_ms = now_ms.saturating_sub(rx_ms);
        let last_tx_gap_ms = now_ms.saturating_sub(tx_ms);
        let unans = self.unanswered_since_ms_plus1.load(Ordering::Relaxed);
        let unanswered_tx_ms = if unans == 0 {
            0
        } else {
            now_ms.saturating_sub(unans - 1)
        };
        let pong_p1 = self.last_direct_pong_ms_plus1.load(Ordering::Relaxed);
        let last_direct_pong_gap_ms = if pong_p1 == 0 {
            None
        } else {
            Some(now_ms.saturating_sub(pong_p1 - 1))
        };
        let (active_route, switch_count) = self
            .peer_alias
            .read()
            .unwrap()
            .as_ref()
            .map(|a| {
                let r = match &a.active {
                    PhysicalTarget::Direct(addr) => match addr {
                        SocketAddr::V4(v4) if v4.ip().is_private() || v4.ip().is_loopback() => "lan",
                        SocketAddr::V6(v6) if nic::is_public_v6(*v6.ip()) => "ipv6",
                        SocketAddr::V6(_) => "lan",
                        SocketAddr::V4(_) => "ipv4_p2p",
                    },
                    PhysicalTarget::UdpRelay(_) => "udp_relay",
                    PhysicalTarget::WsRelay => "ws_relay",
                };
                (r, a.switch_count)
            })
            .unwrap_or(("unknown", 0));
        // Classic NAT mapping expiration signature: outbound keepalives/packets kept flowing
        // (`last_tx_gap_ms < 6s`) while peer inbound traffic went silent (`>= 8s`).
        let nat_timeout_suspected =
            matches!(active_route, "ipv4_p2p" | "ipv6")
                && last_rx_gap_ms >= 8_000
                && last_tx_gap_ms < 6_000
                && unanswered_tx_ms >= 3_000;
        DisconnectGapSnapshot {
            last_rx_gap_ms,
            last_tx_gap_ms,
            unanswered_tx_ms,
            last_direct_pong_gap_ms,
            active_route,
            switch_count,
            nat_timeout_suspected,
        }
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

    /// Sends a raw datagram on the active direct socket (or primary socket if no separate direct socket is promoted).
    pub async fn send_raw(&self, data: &[u8], to: SocketAddr) -> io::Result<usize> {
        let slot = self.active_direct_slot();
        let target = normalize_target(slot.local_addr, to);
        if crate::wire_tap::is_enabled() {
            let tun_if = self.tun_bypass_if_index().unwrap_or(0);
            crate::wire_tap::record_wire_packet(
                crate::wire_tap::DIR_TX,
                crate::wire_tap::TRANSPORT_UDP_DIRECT,
                slot.local_addr,
                to,
                data,
                2,
                tun_if,
            );
        }
        slot.sock.send_to(data, target).await
    }

    /// Sends a raw datagram explicitly over the relay-anchored primary socket.
    pub async fn send_raw_on_relay_socket(&self, data: &[u8], to: SocketAddr) -> io::Result<usize> {
        let slot = self.relay_socket_slot();
        let target = normalize_target(slot.local_addr, to);
        if crate::wire_tap::is_enabled() {
            let tun_if = self.tun_bypass_if_index().unwrap_or(0);
            crate::wire_tap::record_wire_packet(
                crate::wire_tap::DIR_TX,
                crate::wire_tap::TRANSPORT_UDP_RELAY,
                slot.local_addr,
                to,
                data,
                3,
                tun_if,
            );
        }
        slot.sock.send_to(data, target).await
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
        let _ = sock_ref.set_recv_buffer_size(4 * 1024 * 1024);
        let _ = sock_ref.set_send_buffer_size(4 * 1024 * 1024);
        *self.relay_slot.write().unwrap() = SocketSlot {
            sock: new_socket,
            local_addr: new_addr,
        };
        let _ = self.socket_swap_tx.try_send(());
        Ok(new_addr)
    }

    /// Installs a winning background Birthday-Attack UDP socket into the dedicated `direct_slot`
    /// without disturbing the active `relay_slot`. Upgrades OS buffers to 4 MiB and wakes `quinn`.
    pub fn promote_direct_socket(&self, new_socket: Arc<UdpSocket>) -> io::Result<SocketAddr> {
        let new_addr = new_socket.local_addr()?;
        let sock_ref = socket2::SockRef::from(&*new_socket);
        let _ = sock_ref.set_recv_buffer_size(4 * 1024 * 1024);
        let _ = sock_ref.set_send_buffer_size(4 * 1024 * 1024);
        *self.direct_slot.write().unwrap() = Some(SocketSlot {
            sock: new_socket,
            local_addr: new_addr,
        });
        let _ = self.socket_swap_tx.try_send(());
        Ok(new_addr)
    }

    /// Clears any dedicated direct socket (e.g. after network interface change teardown).
    pub fn clear_direct_socket(&self) {
        *self.direct_slot.write().unwrap() = None;
        let _ = self.socket_swap_tx.try_send(());
    }

    pub fn set_relay_route(&self, route: Option<RelayRoute>) {
        *self.relay.write().unwrap() = route;
    }

    pub fn relay_route(&self) -> Option<RelayRoute> {
        self.relay.read().unwrap().clone()
    }

    pub fn set_ws_relay(&self, route: Option<WsRelayRoute>) {
        if route.is_none() {
            self.cf_ws_active.store(false, Ordering::Release);
        }
        *self.ws_relay.write().unwrap() = route;
    }

    pub fn set_cf_ws_relay_active(&self, active: bool) {
        self.cf_ws_active.store(active, Ordering::Release);
    }

    pub fn has_cf_ws_relay(&self) -> bool {
        self.cf_ws_active.load(Ordering::Acquire) && self.has_ws_relay()
    }

    pub fn has_ws_relay(&self) -> bool {
        self.ws_relay.read().unwrap().is_some()
    }

    /// Feeds an incoming E2EE QUIC datagram received via the signaling WebSocket relay tunnel into `quinn`.
    pub fn inject_ws_relay_datagram(&self, data: Vec<u8>) {
        if crate::wire_tap::is_enabled() {
            let tun_if = self.tun_bypass_if_index().unwrap_or(0);
            crate::wire_tap::record_wire_packet(
                crate::wire_tap::DIR_RX,
                crate::wire_tap::TRANSPORT_WS_RELAY,
                self.relay_local_addr(),
                RELAY_VIRTUAL_PEER_V4,
                &data,
                4,
                tun_if,
            );
        }
        let _ = self.ws_inbound_tx.try_send(data);
    }

    pub fn ws_inbound_sender(&self) -> mpsc::Sender<Vec<u8>> {
        self.ws_inbound_tx.clone()
    }

    /// Sends a 17-byte `[0x03 | token]` registration datagram on the relay-anchored socket so the
    /// relay server learns our stable NAT-mapped UDP address and echoes back a QAD (`0x05`) reply.
    pub async fn register_with_relay(&self, server_addr: SocketAddr, token: [u8; 16]) -> io::Result<()> {
        let mut pkt = [0u8; RELAY_HEADER_LEN];
        pkt[0] = MAGIC_RELAY;
        pkt[1..17].copy_from_slice(&token);
        self.send_raw_on_relay_socket(&pkt, server_addr).await?;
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
        self.last_quic_tx_ms.store(now_ms, Ordering::Relaxed);
        self.unanswered_since_ms_plus1.store(0, Ordering::Relaxed);
        let now = Instant::now();
        *self.peer_alias.write().unwrap() = Some(PeerAliasState {
            logical_peer: unwrap_v4_mapped(logical_peer),
            active: norm_active,
            dual_send: None,
            rescue_guard_until: now,
            armed_relay,
            known_direct,
            prev_direct: None,
            switch_count: 0,
            last_quic_rx_at: now,
            unanswered_tx_ms: 0,
            rescued_to_relay: false,
            last_switch_at: now,
            pending_relay_rescue: None,
            direct_heal_streak: (0, None),
        });
    }

    /// Pre-registers a verified P2P candidate address so inbound Direct QUIC packets from it
    /// are transparently rewritten to `logical_peer` even before the outbound flip completes.
    pub fn register_known_direct(&self, addr: SocketAddr) {
        if let Some(alias) = self.peer_alias.write().unwrap().as_mut() {
            let norm = unwrap_v4_mapped(addr);
            if alias.known_direct != Some(norm) {
                if let Some(old) = alias.known_direct {
                    alias.prev_direct = Some(old);
                }
                alias.known_direct = Some(norm);
            }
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
        if let PhysicalTarget::Direct(old_addr) = prev {
            alias.prev_direct = Some(old_addr);
        }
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
        alias.last_switch_at = now;
        alias.pending_relay_rescue = None;
        alias.direct_heal_streak = (0, None);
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
        let now = Instant::now();
        alias.dual_send = match prev {
            PhysicalTarget::Direct(addr) => Some((
                PhysicalTarget::Direct(addr),
                now + Duration::from_millis(1200),
            )),
            _ => None,
        };
        alias.rescued_to_relay = true;
        alias.last_switch_at = now;
        alias.pending_relay_rescue = None;
        alias.direct_heal_streak = (0, None);
        alias.switch_count = alias.switch_count.saturating_add(1);
        // QLK-037: Best-effort authenticated `probe_key` MAC rescue notification inside `0x03` envelope
        // so upgraded peers can verify and flip instantaneously without waiting for AEAD frame cadence.
        if let Some(key) = *self.rescue_probe_key.read().unwrap() {
            let mut nonce = [0u8; 8];
            let ts_bytes = (self.mux_origin.elapsed().as_nanos() as u64).to_be_bytes();
            nonce.copy_from_slice(&ts_bytes);
            let mac_probe = crate::connector::build_probe(PROBE_KIND_RESCUE, nonce, &key);
            let mut pkt = [0u8; RELAY_HEADER_LEN + 26];
            pkt[0] = MAGIC_RELAY;
            pkt[1..RELAY_HEADER_LEN].copy_from_slice(&relay.session_token);
            pkt[RELAY_HEADER_LEN..].copy_from_slice(&mac_probe);
            let slot = self.relay_socket_slot();
            let dst = normalize_target(slot.local_addr, relay.server_addr);
            let _ = slot.sock.try_send_to(&pkt, dst);
        }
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
        let now_ms = self.mux_origin.elapsed().as_millis() as u64;
        self.last_quic_tx_ms.store(now_ms, Ordering::Relaxed);
        let now_plus1 = now_ms.saturating_add(1);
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
}

/// Binds a dual-stack UDP socket (falls back to IPv4 `0.0.0.0:0` if IPv6 is unavailable)
/// and returns `(MuxUdpSocket_for_quinn, MuxHandle, MuxChannels)`.
pub fn bind_mux_socket(bind_port: u16) -> Result<(MuxUdpSocket, MuxHandle, MuxChannels)> {
    let std_sock = bind_dual_stack_std(bind_port, 4 * 1024 * 1024)?;
    std_sock.set_nonblocking(true)?;
    let socket = Arc::new(UdpSocket::from_std(std_sock)?);
    let local_addr = socket.local_addr()?;
    let relay_slot = Arc::new(RwLock::new(SocketSlot {
        sock: socket,
        local_addr,
    }));
    let direct_slot = Arc::new(RwLock::new(None));
    let relay = Arc::new(RwLock::new(None));
    let ws_relay = Arc::new(RwLock::new(None));
    let cf_ws_active = Arc::new(AtomicBool::new(false));
    let peer_alias = Arc::new(RwLock::new(None));
    let mux_origin = Instant::now();
    let last_quic_rx_ms = Arc::new(AtomicU64::new(0));
    let last_quic_tx_ms = Arc::new(AtomicU64::new(0));
    let last_direct_pong_ms_plus1 = Arc::new(AtomicU64::new(0));
    let unanswered_since_ms_plus1 = Arc::new(AtomicU64::new(0));
    let aead_rx_count = Arc::new(AtomicU64::new(0));
    let rescue_probe_key = Arc::new(RwLock::new(None));
    let relay_qad_addr = Arc::new(RwLock::new(None));
    let (stun_tx, stun_rx) = mpsc::channel(64);
    let (probe_tx, probe_rx) = mpsc::channel(1024);
    let (ws_inbound_tx, ws_inbound_rx) = mpsc::channel(512);
    let (direct_inbound_tx, direct_inbound_rx) = mpsc::channel(64);
    let (socket_swap_tx, socket_swap_rx) = mpsc::channel(8);

    let handle = MuxHandle {
        relay_slot: relay_slot.clone(),
        direct_slot: direct_slot.clone(),
        relay: relay.clone(),
        ws_relay: ws_relay.clone(),
        cf_ws_active,
        peer_alias: peer_alias.clone(),
        mux_origin,
        last_quic_rx_ms: last_quic_rx_ms.clone(),
        last_quic_tx_ms: last_quic_tx_ms.clone(),
        last_direct_pong_ms_plus1: last_direct_pong_ms_plus1.clone(),
        unanswered_since_ms_plus1: unanswered_since_ms_plus1.clone(),
        aead_rx_count: aead_rx_count.clone(),
        rescue_probe_key: rescue_probe_key.clone(),
        ws_inbound_tx,
        direct_inbound_tx,
        socket_swap_tx,
        bypass_if_index: Arc::new(RwLock::new(None)),
        relay_qad_addr: relay_qad_addr.clone(),
    };
    let mux = MuxUdpSocket {
        relay_slot,
        direct_slot,
        relay,
        ws_relay,
        peer_alias,
        mux_origin,
        last_quic_rx_ms,
        last_quic_tx_ms,
        unanswered_since_ms_plus1,
        aead_rx_count,
        rescue_probe_key,
        ws_inbound_rx: Mutex::new(ws_inbound_rx),
        direct_inbound_rx: Mutex::new(direct_inbound_rx),
        socket_swap_rx: Mutex::new(socket_swap_rx),
        stun_tx,
        probe_tx,
        relay_qad_addr,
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
    relay_slot: Arc<RwLock<SocketSlot>>,
    direct_slot: Arc<RwLock<Option<SocketSlot>>>,
    relay: Arc<RwLock<Option<RelayRoute>>>,
    ws_relay: Arc<RwLock<Option<WsRelayRoute>>>,
    peer_alias: Arc<RwLock<Option<PeerAliasState>>>,
    mux_origin: Instant,
    last_quic_rx_ms: Arc<AtomicU64>,
    last_quic_tx_ms: Arc<AtomicU64>,
    unanswered_since_ms_plus1: Arc<AtomicU64>,
    aead_rx_count: Arc<AtomicU64>,
    rescue_probe_key: Arc<RwLock<Option<[u8; 32]>>>,
    ws_inbound_rx: Mutex<mpsc::Receiver<Vec<u8>>>,
    direct_inbound_rx: Mutex<mpsc::Receiver<(SocketAddr, Vec<u8>)>>,
    socket_swap_rx: Mutex<mpsc::Receiver<()>>,
    stun_tx: mpsc::Sender<DemuxPacket>,
    probe_tx: mpsc::Sender<DemuxPacket>,
    relay_qad_addr: Arc<RwLock<Option<SocketAddr>>>,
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

    /// Sends one payload over the exact physical socket appropriate for `target`:
    /// - `Direct`: uses `direct_slot` if installed, else `relay_slot`
    /// - `UdpRelay`: ALWAYS uses `relay_slot` with zero-allocation stack framing (`<= 1536B`)
    /// - `WsRelay`: dispatches onto signaling/CF WS relay tunnel
    fn send_via_target(
        &self,
        relay_slot: &SocketSlot,
        direct_slot: Option<&SocketSlot>,
        target: &PhysicalTarget,
        contents: &[u8],
    ) -> io::Result<()> {
        match target {
            PhysicalTarget::Direct(peer) => {
                let slot = direct_slot.unwrap_or(relay_slot);
                let dst = normalize_target(slot.local_addr, *peer);
                if crate::wire_tap::is_enabled() {
                    let tun_if = 0u32;
                    crate::wire_tap::record_wire_packet(
                        crate::wire_tap::DIR_TX,
                        crate::wire_tap::TRANSPORT_UDP_DIRECT,
                        slot.local_addr,
                        *peer,
                        contents,
                        2,
                        tun_if,
                    );
                }
                Self::try_send_datagram(&slot.sock, contents, dst)
            }
            PhysicalTarget::UdpRelay(route) => {
                let total = RELAY_HEADER_LEN + contents.len();
                let dst = normalize_target(relay_slot.local_addr, route.server_addr);
                if total <= STACK_RELAY_BUF_LEN {
                    let mut stack_buf = [0u8; STACK_RELAY_BUF_LEN];
                    stack_buf[0] = MAGIC_RELAY;
                    stack_buf[1..RELAY_HEADER_LEN].copy_from_slice(&route.session_token);
                    stack_buf[RELAY_HEADER_LEN..total].copy_from_slice(contents);
                    if crate::wire_tap::is_enabled() {
                        let tun_if = 0u32;
                        crate::wire_tap::record_wire_packet(
                            crate::wire_tap::DIR_TX,
                            crate::wire_tap::TRANSPORT_UDP_RELAY,
                            relay_slot.local_addr,
                            route.server_addr,
                            &stack_buf[..total],
                            3,
                            tun_if,
                        );
                    }
                    Self::try_send_datagram(&relay_slot.sock, &stack_buf[..total], dst)
                } else {
                    let mut wrapped = Vec::with_capacity(total);
                    wrapped.push(MAGIC_RELAY);
                    wrapped.extend_from_slice(&route.session_token);
                    wrapped.extend_from_slice(contents);
                    if crate::wire_tap::is_enabled() {
                        let tun_if = 0u32;
                        crate::wire_tap::record_wire_packet(
                            crate::wire_tap::DIR_TX,
                            crate::wire_tap::TRANSPORT_UDP_RELAY,
                            relay_slot.local_addr,
                            route.server_addr,
                            &wrapped,
                            3,
                            tun_if,
                        );
                    }
                    Self::try_send_datagram(&relay_slot.sock, &wrapped, dst)
                }
            }
            PhysicalTarget::WsRelay => {
                if crate::wire_tap::is_enabled() {
                    let tun_if = 0u32;
                    crate::wire_tap::record_wire_packet(
                        crate::wire_tap::DIR_TX,
                        crate::wire_tap::TRANSPORT_WS_RELAY,
                        relay_slot.local_addr,
                        RELAY_VIRTUAL_PEER_V4,
                        contents,
                        4,
                        tun_if,
                    );
                }
                if let Some(ws) = self.ws_relay.read().unwrap().as_ref() {
                    let _ = ws.sig_tx.try_send_ws_relay(&ws.session_id_16, contents);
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
        if crate::wire_tap::is_enabled() {
            let tun_if = 0u32;
            let tr = if first == MAGIC_RELAY || first == MAGIC_RELAY_QAD {
                crate::wire_tap::TRANSPORT_UDP_RELAY
            } else {
                crate::wire_tap::TRANSPORT_UDP_DIRECT
            };
            let rc = if tr == crate::wire_tap::TRANSPORT_UDP_RELAY { 3 } else { 2 };
            crate::wire_tap::record_wire_packet(
                crate::wire_tap::DIR_RX,
                tr,
                slot.local_addr,
                from,
                filled,
                rc,
                tun_if,
            );
        }

        // 1) STUN response / request -> demux to STUN channel
        if stun::is_stun_packet(filled) {
            let _ = self.stun_tx.try_send(DemuxPacket {
                from,
                data: filled.to_vec(),
            });
            return false;
        }

        // 2) Qlink P2P / Disco Probe packet -> demux to Probe channel
        if first == MAGIC_PROBE {
            let _ = self.probe_tx.try_send(DemuxPacket {
                from,
                data: filled.to_vec(),
            });
            return false;
        }

        // 2.5) Phase 2.3 DF-PMTU probe request -> non-amplifying 12B ACK echo
        if first == MAGIC_PMTU {
            if (1200..=1500).contains(&len) && filled[1] == PMTU_KIND_REQ {
                let mut ack = [0u8; PMTU_ACK_LEN];
                ack[0] = MAGIC_PMTU;
                ack[1] = PMTU_KIND_ACK;
                ack[2..10].copy_from_slice(&filled[2..10]);
                ack[10..12].copy_from_slice(&(len as u16).to_be_bytes());
                let _ = slot.sock.try_send_to(&ack, from_raw);
            }
            return false;
        }

        // 2.8) M4 Relay QAD observed-address echo (`0x05`)
        if first == MAGIC_RELAY_QAD {
            if let Some((_tok, observed)) = parse_relay_qad_echo(filled) {
                *self.relay_qad_addr.write().unwrap() = Some(observed);
            }
            return false;
        }

        // 3) Qlink Relay Envelope -> unwrap 17B header & map to logical/virtual peer addr for quinn.
        if first == MAGIC_RELAY {
            if len <= RELAY_HEADER_LEN {
                return false;
            }
            let token_slice = &filled[1..RELAY_HEADER_LEN];
            let payload_slice = &filled[RELAY_HEADER_LEN..len];
            let auth_flip_strict = qlk037_auth_flip_enabled();
            let mut matched_peer: Option<SocketAddr> = None;
            let mut need_immediate_flip = false;
            let mut need_pending_aead_flip = false;
            let mut consume_mac_rescue_frame = false;

            // Check if the 0x03 payload is a `probe_key` MAC-authenticated rescue control frame (QLK-037).
            let mac_rescue_valid = payload_slice.len() == 26
                && payload_slice[0] == MAGIC_PROBE
                && self
                    .rescue_probe_key
                    .read()
                    .unwrap()
                    .as_ref()
                    .is_some_and(|key| {
                        crate::connector::verify_probe(payload_slice, key)
                            .is_some_and(|(kind, _)| kind == PROBE_KIND_RESCUE)
                    });

            if let Some(alias) = self.peer_alias.read().unwrap().as_ref() {
                let relay_match = alias.armed_relay.as_ref().is_some_and(|r| {
                    r.session_token.as_slice() == token_slice
                        && (!auth_flip_strict || unwrap_v4_mapped(r.server_addr) == from)
                });
                if relay_match {
                    let now = Instant::now();
                    let in_overlap = now < alias.rescue_guard_until
                        || alias
                            .dual_send
                            .as_ref()
                            .is_some_and(|(_, until)| now < *until);
                    if mac_rescue_valid {
                        consume_mac_rescue_frame = true;
                        if matches!(alias.active, PhysicalTarget::Direct(_)) && !in_overlap {
                            need_immediate_flip = true;
                        }
                    } else if matches!(alias.active, PhysicalTarget::Direct(_)) && !in_overlap {
                        if auth_flip_strict {
                            // QLK-037: Do NOT flip P2P -> Relay on unauthenticated plaintext 0x03!
                            // Deliver payload to `quinn` and only flip once AEAD decryption count increments.
                            need_pending_aead_flip = true;
                        } else {
                            self.last_quic_rx_ms.store(
                                self.mux_origin.elapsed().as_millis() as u64,
                                Ordering::Relaxed,
                            );
                            self.unanswered_since_ms_plus1.store(0, Ordering::Relaxed);
                            need_immediate_flip = true;
                        }
                    } else {
                        // Already on Relay or inside valid overlap window.
                        self.last_quic_rx_ms.store(
                            self.mux_origin.elapsed().as_millis() as u64,
                            Ordering::Relaxed,
                        );
                        self.unanswered_since_ms_plus1.store(0, Ordering::Relaxed);
                    }
                    matched_peer = Some(alias.logical_peer);
                }
            }

            if need_immediate_flip {
                if let Some(alias) = self.peer_alias.write().unwrap().as_mut() {
                    let now = Instant::now();
                    let in_overlap = now < alias.rescue_guard_until
                        || alias
                            .dual_send
                            .as_ref()
                            .is_some_and(|(_, until)| now < *until);
                    if matches!(alias.active, PhysicalTarget::Direct(_)) && !in_overlap {
                        if let Some(armed) = alias.armed_relay.clone() {
                            self.last_quic_rx_ms.store(
                                self.mux_origin.elapsed().as_millis() as u64,
                                Ordering::Relaxed,
                            );
                            self.unanswered_since_ms_plus1.store(0, Ordering::Relaxed);
                            alias.active = PhysicalTarget::UdpRelay(armed);
                            alias.dual_send = None;
                            alias.rescued_to_relay = true;
                            alias.last_switch_at = now;
                            alias.pending_relay_rescue = None;
                            alias.direct_heal_streak = (0, None);
                            alias.switch_count = alias.switch_count.saturating_add(1);
                            tracing::warn!(
                                logical_peer = %alias.logical_peer,
                                switch_count = alias.switch_count,
                                mac_authenticated = mac_rescue_valid,
                                "Unilateral Relay Token self-rescue triggered on inbound 0x03 packet"
                            );
                        }
                    }
                }
            } else if need_pending_aead_flip {
                if let Some(alias) = self.peer_alias.write().unwrap().as_mut() {
                    let now = Instant::now();
                    let arm_fresh = alias
                        .pending_relay_rescue
                        .is_none_or(|(since, _)| since.elapsed() > Duration::from_millis(500));
                    if arm_fresh && matches!(alias.active, PhysicalTarget::Direct(_)) {
                        let baseline = self.aead_rx_count.load(Ordering::Acquire);
                        alias.pending_relay_rescue = Some((now, baseline));
                    }
                }
            }

            if consume_mac_rescue_frame {
                return false;
            }

            if matched_peer.is_none() {
                matched_peer = self.relay.read().unwrap().as_ref().and_then(|route| {
                    if token_slice == route.session_token.as_slice()
                        && (!auth_flip_strict || unwrap_v4_mapped(route.server_addr) == from)
                    {
                        Some(route.virtual_peer)
                    } else {
                        None
                    }
                });
            }

            let Some(virtual_peer) = matched_peer else {
                return false;
            };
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

        // 4) Standard QUIC packet -> lock-light read + atomic rx timestamp
        let mut effective_addr = from_raw;
        let mut check_direct_heal = false;
        if let Some(alias) = self.peer_alias.read().unwrap().as_ref() {
            let matches_direct = matches!(alias.active, PhysicalTarget::Direct(p) if p == from)
                || alias.known_direct == Some(from)
                || alias.prev_direct == Some(from)
                || matches!(alias.dual_send, Some((PhysicalTarget::Direct(p), _)) if p == from)
                || alias.logical_peer == from;
            if matches_direct {
                self.last_quic_rx_ms.store(
                    self.mux_origin.elapsed().as_millis() as u64,
                    Ordering::Relaxed,
                );
                self.unanswered_since_ms_plus1.store(0, Ordering::Relaxed);
                effective_addr = normalize_target(slot.local_addr, alias.logical_peer);
                if alias.rescued_to_relay && matches!(alias.active, PhysicalTarget::UdpRelay(_)) {
                    check_direct_heal = true;
                }
            }
        }
        if check_direct_heal {
            // Stage 5.3: Anti-flap hysteresis for Direct heal after Relay rescue.
            // Require >=10s dwell on Relay AND >=3 spaced Direct packets (>=50ms apart)
            // instead of flipping back on a single stray packet!
            if let Some(alias) = self.peer_alias.write().unwrap().as_mut() {
                let now = Instant::now();
                let dwell_ok = now.saturating_duration_since(alias.last_switch_at)
                    >= Duration::from_secs(10);
                if alias.rescued_to_relay
                    && matches!(alias.active, PhysicalTarget::UdpRelay(_))
                    && dwell_ok
                {
                    let spaced = alias
                        .direct_heal_streak
                        .1
                        .is_none_or(|t| now.saturating_duration_since(t) >= Duration::from_millis(50));
                    if spaced {
                        alias.direct_heal_streak.0 = alias.direct_heal_streak.0.saturating_add(1);
                        alias.direct_heal_streak.1 = Some(now);
                    }
                    if alias.direct_heal_streak.0 >= 3 {
                        alias.active = PhysicalTarget::Direct(from);
                        alias.known_direct = Some(from);
                        alias.dual_send = None;
                        alias.rescued_to_relay = false;
                        alias.last_switch_at = now;
                        alias.direct_heal_streak = (0, None);
                        alias.switch_count = alias.switch_count.saturating_add(1);
                        tracing::info!(
                            peer = %from,
                            switch_count = alias.switch_count,
                            "Healed outbound alias back to Direct P2P after dwell + 3 spaced live Direct packets"
                        );
                    }
                }
            }
        }
        *meta_out = RecvMeta {
            addr: effective_addr,
            len,
            stride: len,
            ecn: None,
            dst_ip: None,
        };
        true
    }

    /// Drains ready UDP packets from `slot` into `bufs[count..cap]`.
    /// Uses `poll_recv_from(cx)` only when `*count == 0` (to register readiness waker cleanly),
    /// and lock-free non-blocking `try_recv_from` for subsequent packets in the same batch so
    /// we never exhaust Tokio's coop budget or spuriously clear Windows AFD readiness mid-batch!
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
            let recv_res = if *count == 0 {
                let mut read_buf = tokio::io::ReadBuf::new(&mut bufs[idx]);
                match slot.sock.poll_recv_from(cx, &mut read_buf) {
                    Poll::Pending => break,
                    Poll::Ready(Ok(from_raw)) => Ok((read_buf.filled().len(), from_raw)),
                    Poll::Ready(Err(e)) => Err(e),
                }
            } else {
                match slot.sock.try_recv_from(&mut bufs[idx]) {
                    Ok((len, from_raw)) => Ok((len, from_raw)),
                    Err(e) if e.kind() == io::ErrorKind::WouldBlock => break,
                    Err(e) => Err(e),
                }
            };
            match recv_res {
                Err(e) => {
                    #[cfg(windows)]
                    if matches!(e.raw_os_error(), Some(10054 | 10040 | 10051 | 10052 | 10065)) {
                        continue;
                    }
                    #[cfg(not(windows))]
                    if matches!(
                        e.kind(),
                        io::ErrorKind::ConnectionReset
                            | io::ErrorKind::ConnectionRefused
                            | io::ErrorKind::NetworkUnreachable
                            | io::ErrorKind::HostUnreachable
                            | io::ErrorKind::Interrupted
                    ) {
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
                }
            }
        }
        Ok(())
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
            let now_ms = self.mux_origin.elapsed().as_millis() as u64;
            self.last_quic_tx_ms.store(now_ms, Ordering::Relaxed);
            let now_plus1 = now_ms.saturating_add(1);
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
                transmit.contents,
            );
            if let Some(secondary) = maybe_dual {
                let _ = self.send_via_target(
                    &relay_slot,
                    direct_slot.as_ref(),
                    &secondary,
                    transmit.contents,
                );
            }
            return res;
        }

        // 1. UDP Backup Relay route (legacy / pre-alias)
        if let Some(route) = self.relay.read().unwrap().as_ref() {
            if dest == unwrap_v4_mapped(route.virtual_peer) {
                return self.send_via_target(
                    &relay_slot,
                    direct_slot.as_ref(),
                    &PhysicalTarget::UdpRelay(route.clone()),
                    transmit.contents,
                );
            }
        }
        // 2. WebSocket Relay Tunnel route
        if let Some(ws) = self.ws_relay.read().unwrap().as_ref() {
            if dest == unwrap_v4_mapped(ws.virtual_peer) {
                let _ = ws.sig_tx.try_send_ws_relay(&ws.session_id_16, transmit.contents);
                return Ok(());
            }
        }
        let slot = direct_slot.as_ref().unwrap_or(&relay_slot);
        let target = normalize_target(slot.local_addr, dest);
        Self::try_send_datagram(&slot.sock, transmit.contents, target)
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
        let direct_slot = self.direct_slot.read().unwrap().clone();
        let norm_local = direct_slot
            .as_ref()
            .map(|d| d.local_addr)
            .unwrap_or(relay_slot.local_addr);
        let mut count = 0usize;

        // 0) Deliver any early direct QUIC datagrams captured on a promoted Birthday-Attack socket
        if let Ok(mut rx) = self.direct_inbound_rx.lock() {
            while count < cap {
                match rx.poll_recv(cx) {
                    Poll::Ready(Some((from, data))) => {
                        self.last_quic_rx_ms.store(
                            self.mux_origin.elapsed().as_millis() as u64,
                            Ordering::Relaxed,
                        );
                        self.unanswered_since_ms_plus1.store(0, Ordering::Relaxed);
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
        if let Ok(mut rx) = self.ws_inbound_rx.lock() {
            while count < cap {
                match rx.poll_recv(cx) {
                    Poll::Ready(Some(data)) => {
                        if !ws_active {
                            continue;
                        }
                        self.last_quic_rx_ms.store(
                            self.mux_origin.elapsed().as_millis() as u64,
                            Ordering::Relaxed,
                        );
                        self.unanswered_since_ms_plus1.store(0, Ordering::Relaxed);
                        if self.peer_alias.read().unwrap().is_none()
                            && self.relay.read().unwrap().is_some()
                        {
                            *self.relay.write().unwrap() = None;
                        }
                        let n = data.len().min(bufs[count].len());
                        bufs[count][..n].copy_from_slice(&data[..n]);
                        let addr = normalize_target(relay_slot.local_addr, RELAY_VIRTUAL_PEER_V4);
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

        // 2) Drain dedicated Direct P2P socket (if promoted during live Relay session)
        if let Some(ref d_slot) = direct_slot {
            if count < cap {
                self.drain_socket_batch(cx, d_slot, bufs, meta, &mut count, cap)?;
            }
        }

        // 3) Drain primary / Relay-anchored UDP socket
        if count < cap {
            self.drain_socket_batch(cx, &relay_slot, bufs, meta, &mut count, cap)?;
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
        1
    }

    fn max_receive_segments(&self) -> usize {
        1
    }

    fn may_fragment(&self) -> bool {
        false
    }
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
    async fn qlk037_forged_18b_relay_packet_cannot_downgrade_direct_p2p() {
        let (mux_sock, mux, _ch) = bind_mux_socket(0).unwrap();
        let direct_peer: SocketAddr = "192.168.1.50:42000".parse().unwrap();
        let relay_srv: SocketAddr = "114.114.114.114:3479".parse().unwrap();
        let token = [0x5Au8; 16];
        let probe_key = [0x99u8; 32];
        mux.set_probe_key(probe_key);
        let relay = RelayRoute {
            server_addr: relay_srv,
            session_token: token,
            virtual_peer: RELAY_VIRTUAL_PEER_V4,
        };
        mux.set_logical_peer_alias(
            RELAY_VIRTUAL_PEER_V4,
            PhysicalTarget::Direct(direct_peer),
            Some(relay.clone()),
        );
        // Prime AEAD count at 10
        mux.sync_quic_aead_rx(10);

        let slot = mux.relay_slot.read().unwrap().clone();
        let mut meta = RecvMeta::default();

        // 1) Spoofed 18-byte 0x03 packet from attacker IP -> rejected completely
        let mut forged = [0u8; 64];
        forged[0] = MAGIC_RELAY;
        forged[1..17].copy_from_slice(&token);
        forged[17] = 0x41; // 1B garbage
        let attacker: SocketAddr = "198.51.100.77:55555".parse().unwrap();
        assert!(!mux_sock.process_udp_packet(&slot, attacker, &mut forged, 18, &mut meta));
        assert_eq!(mux.alias_snapshot().unwrap().active, PhysicalTarget::Direct(direct_peer));
        assert_eq!(mux.alias_snapshot().unwrap().switch_count, 0);

        // 2) Even if relayed through `relay_srv`, 100 forged 18B garbage packets without AEAD progress MUST NOT flip P2P!
        for _ in 0..100 {
            let mut pkt = [0u8; 64];
            pkt[0] = MAGIC_RELAY;
            pkt[1..17].copy_from_slice(&token);
            pkt[17] = 0x41;
            let delivered = mux_sock.process_udp_packet(&slot, relay_srv, &mut pkt, 18, &mut meta);
            assert!(delivered, "payload forwarded to quinn for AEAD verification");
            // Simulate quinn rejecting garbage (AEAD count stays 10)
            assert!(!mux.sync_quic_aead_rx(10));
        }
        assert_eq!(mux.alias_snapshot().unwrap().active, PhysicalTarget::Direct(direct_peer));
        assert_eq!(mux.alias_snapshot().unwrap().switch_count, 0);

        // 3) Once QUIC AEAD decryption count strictly increments (10 -> 11), pending rescue commits cleanly!
        assert!(mux.sync_quic_aead_rx(11));
        assert_eq!(mux.alias_snapshot().unwrap().active, PhysicalTarget::UdpRelay(relay.clone()));
        assert_eq!(mux.alias_snapshot().unwrap().switch_count, 1);

        // 4) Reset back to Direct and test `probe_key` MAC-authenticated rescue frame (instant flip)
        mux.switch_alias_with_dual_send(PhysicalTarget::Direct(direct_peer), Duration::ZERO);
        let mac_probe = crate::connector::build_probe(PROBE_KIND_RESCUE, [7u8; 8], &probe_key);
        let mut mac_pkt = [0u8; 64];
        mac_pkt[0] = MAGIC_RELAY;
        mac_pkt[1..17].copy_from_slice(&token);
        mac_pkt[17..17 + 26].copy_from_slice(&mac_probe);
        let delivered = mux_sock.process_udp_packet(&slot, relay_srv, &mut mac_pkt, 17 + 26, &mut meta);
        assert!(!delivered, "MAC rescue control frame consumed internally");
        assert_eq!(mux.alias_snapshot().unwrap().active, PhysicalTarget::UdpRelay(relay));
    }

    #[tokio::test]
    async fn stage5_single_stray_direct_packet_does_not_ping_pong_after_relay_rescue() {
        let (mux_sock, mux, _ch) = bind_mux_socket(0).unwrap();
        let direct_peer: SocketAddr = "192.168.1.50:42000".parse().unwrap();
        let relay = RelayRoute {
            server_addr: "114.114.114.114:3479".parse().unwrap(),
            session_token: [0x66; 16],
            virtual_peer: RELAY_VIRTUAL_PEER_V4,
        };
        mux.set_logical_peer_alias(
            RELAY_VIRTUAL_PEER_V4,
            PhysicalTarget::Direct(direct_peer),
            Some(relay.clone()),
        );
        assert!(mux.trigger_unilateral_relay_rescue().is_some());
        let slot = mux.relay_slot.read().unwrap().clone();
        let mut meta = RecvMeta::default();
        // Send 5 stray Direct packets immediately after rescue (<10s dwell) -> MUST stay on Relay
        for _ in 0..5 {
            let mut pkt = [0x40u8; 64];
            let _ = mux_sock.process_udp_packet(&slot, direct_peer, &mut pkt, 48, &mut meta);
        }
        assert_eq!(mux.alias_snapshot().unwrap().active, PhysicalTarget::UdpRelay(relay));
    }

    #[tokio::test]
    async fn stage5_rebind_for_network_change_swaps_socket_and_clears_direct_slot() {
        let (_mux_sock, mux, _ch) = bind_mux_socket(0).unwrap();
        let old_relay_addr = mux.relay_local_addr();
        let aux = Arc::new(bind_aux_udp_socket().unwrap());
        let _ = mux.promote_direct_socket(aux).unwrap();
        assert!(mux.has_dedicated_direct_socket());

        let new_addr = mux.rebind_for_network_change().unwrap();
        assert!(!mux.has_dedicated_direct_socket());
        assert_eq!(mux.relay_local_addr(), new_addr);
        assert_eq!(mux.local_addr(), new_addr);
        // Port should be freshly bound (or valid ephemeral)
        assert_ne!(new_addr.port(), 0);
        let _ = old_relay_addr;
    }
}
