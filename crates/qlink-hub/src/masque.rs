//! Self-hosted Rust Edge RFC 9298 HTTP/3 MASQUE (`CONNECT-UDP`) relay server
//! with same-port `0x03`/`0x06` multiplexing, strict anti-SSRF validation,
//! E2EE zero-trust ciphertext forwarding, and 200ms token-bucket rate limiting.

use super::{relay_mono_ms, HubState, RelaySession};
use anyhow::{anyhow, bail, Context, Result};
use qlink_net::masque_relay::{
    decode_token_hex, encode_connect_udp_response_frame, encode_h3_control_stream_init,
    is_valid_masque_udp_path, masque_endpoint_config, masque_server_config_self_signed_with_pin,
    masque_server_config_with_cert, MasqueRelayPin, parse_masque_role, process_peer_uni_stream,
    read_connect_udp_request, unwrap_masque_udp_datagram, wrap_masque_udp_datagram, H3Settings,
    MasquePeerRole, MASQUE_DGRAM_BUF_BYTES,
};
use qlink_net::mux::{
    build_relay_qad_echo, unwrap_v4_mapped, MAGIC_ASSIST, MAGIC_RELAY, RELAY_HEADER_LEN,
};
use qlink_net::quinn;
use qlink_net::quinn::udp::{RecvMeta, Transmit, UdpSocketState};
use qlink_net::quinn::{
    AsyncUdpSocket, Connection, Endpoint, SendDatagramError, UdpPoller, VarInt,
};
use socket2::{Domain, Protocol, Socket, Type};
use std::collections::HashMap;
use std::fmt;
use std::io::{self, IoSliceMut};
use std::net::{IpAddr, SocketAddr};
use std::pin::Pin;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, RwLock};
use std::task::{Context as TaskContext, Poll};
use std::time::Duration;
use tokio::net::UdpSocket;
use tokio::sync::{oneshot, Notify, Semaphore};

const MAX_MASQUE_CONNS: usize = 2048;
const MAX_UNAUTH_MASQUE_PER_IP: usize = 16;
const MASQUE_HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(5);
const MAX_GSO_SEGMENTS: usize = 16;

struct UnauthIpGuard {
    map: Arc<Mutex<HashMap<IpAddr, usize>>>,
    ip: IpAddr,
}

impl UnauthIpGuard {
    fn try_acquire(map: Arc<Mutex<HashMap<IpAddr, usize>>>, ip: IpAddr) -> Option<Self> {
        {
            let mut g = map.lock().unwrap_or_else(|e| e.into_inner());
            let cnt = g.get(&ip).copied().unwrap_or(0);
            if cnt >= MAX_UNAUTH_MASQUE_PER_IP {
                return None;
            }
            g.insert(ip, cnt + 1);
        }
        Some(Self { map, ip })
    }
}

impl Drop for UnauthIpGuard {
    fn drop(&mut self) {
        let mut g = self.map.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(cnt) = g.get_mut(&self.ip) {
            if *cnt <= 1 {
                g.remove(&self.ip);
            } else {
                *cnt -= 1;
            }
        }
    }
}

#[cfg(windows)]
const MAX_BATCH_RECV: usize = 1;
#[cfg(not(windows))]
const MAX_BATCH_RECV: usize = 16;

/// Resolves the MASQUE HTTP/3 UDP bind address without altering `pub struct HubArgs`:
/// - `QLINK_HUB_MASQUE_BIND="off"|"disabled"|"none"` disables MASQUE listener (`None`).
/// - Valid `SocketAddr` in `QLINK_HUB_MASQUE_BIND` binds that exact socket address.
/// - When unset: if `relay_bind.port() == 0` (isolated tests), binds `<relay_ip>:0` on an
///   ephemeral port; otherwise defaults to `<relay_ip>:443`.
pub fn masque_bind_from_env(relay_bind: SocketAddr) -> Option<SocketAddr> {
    if let Ok(raw) = std::env::var("QLINK_HUB_MASQUE_BIND") {
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            return None;
        }
        if trimmed.eq_ignore_ascii_case("off")
            || trimmed.eq_ignore_ascii_case("disabled")
            || trimmed.eq_ignore_ascii_case("none")
        {
            return None;
        }
        match trimmed.parse::<SocketAddr>() {
            Ok(addr) => return Some(addr),
            Err(e) => {
                tracing::warn!(raw = %trimmed, error = %e, "Invalid QLINK_HUB_MASQUE_BIND; ignoring");
                return None;
            }
        }
    }
    if relay_bind.port() == 0 {
        Some(SocketAddr::new(relay_bind.ip(), 0))
    } else {
        Some(SocketAddr::new(relay_bind.ip(), 443))
    }
}

/// Resolves the public MASQUE address advertised inside `RelayGrant.relay_masque_addr`.
/// Prefers `QLINK_HUB_PUBLIC_MASQUE` when explicitly configured; otherwise formats
/// `<sanitized_public_host>:<bound_port>`.
pub fn resolve_public_masque_addr(
    sanitized_public_host: &str,
    bound_masque_addr: Option<SocketAddr>,
) -> String {
    if let Ok(raw) = std::env::var("QLINK_HUB_PUBLIC_MASQUE") {
        let trimmed = raw.trim();
        if !trimmed.is_empty() {
            return trimmed.to_string();
        }
    }
    let Some(addr) = bound_masque_addr else {
        return String::new();
    };
    let host = sanitized_public_host.trim();
    if host.is_empty() {
        return String::new();
    }
    if host.contains(':') && !host.starts_with('[') {
        format!("[{host}]:{}", addr.port())
    } else {
        format!("{host}:{}", addr.port())
    }
}

// ============================================================================
// Same-Port UDP Multiplexer (`0x03`/`0x06` Legacy/Assist + `h3` QUIC)
// ============================================================================

fn normalize_udp_target(local: SocketAddr, target: SocketAddr) -> SocketAddr {
    match (local, target) {
        (SocketAddr::V4(_), SocketAddr::V6(v6)) => {
            if let Some(v4) = v6.ip().to_ipv4_mapped() {
                SocketAddr::new(IpAddr::V4(v4), v6.port())
            } else {
                target
            }
        }
        (SocketAddr::V6(_), SocketAddr::V4(v4)) => {
            SocketAddr::new(IpAddr::V6(v4.ip().to_ipv6_mapped()), v4.port())
        }
        _ => target,
    }
}

fn is_gso_unsupported_error(err: &io::Error) -> bool {
    #[cfg(windows)]
    {
        return matches!(err.raw_os_error(), Some(10022 | 10042 | 10045));
    }
    #[cfg(all(unix, any(target_os = "linux", target_os = "android")))]
    {
        return matches!(err.raw_os_error(), Some(22 | 5 | 95));
    }
    #[cfg(all(unix, not(any(target_os = "linux", target_os = "android"))))]
    {
        return matches!(err.raw_os_error(), Some(22 | 5 | 45));
    }
    #[cfg(not(any(windows, unix)))]
    {
        false
    }
}

/// Dispatches a `0x03` (`MAGIC_RELAY`) or `0x06` (`MAGIC_ASSIST`) packet received on the MASQUE
/// UDP port BEFORE it reaches `quinn::Endpoint` (which would otherwise silently drop non-QUIC packets).
fn handle_multiplexed_legacy_relay(
    sock: &UdpSocket,
    local_addr: SocketAddr,
    state: &HubState,
    from_raw: SocketAddr,
    pkt: &[u8],
) {
    let n = pkt.len();
    if n < RELAY_HEADER_LEN {
        return;
    }
    let from_unwrapped = unwrap_v4_mapped(from_raw);
    if state.security.check_banned(from_unwrapped.ip()).is_some() {
        return;
    }
    let magic = pkt[0];
    if magic != MAGIC_RELAY && magic != MAGIC_ASSIST {
        return;
    }
    let is_reg = magic == MAGIC_RELAY && n == RELAY_HEADER_LEN;
    let pure_relay_allowed = state.accounts.allow_pure_relay();
    let bootstrap_only = magic == MAGIC_RELAY && !is_reg && !pure_relay_allowed;
    if bootstrap_only && !state.bgp_assist_enabled {
        return;
    }
    if magic == MAGIC_ASSIST && !state.bgp_assist_enabled {
        return;
    }
    let Ok(token): Result<[u8; 16], _> = pkt[1..RELAY_HEADER_LEN].try_into() else {
        return;
    };
    let Some(sess) = state.relay_sessions.get(&token) else {
        return;
    };
    let now_ms = relay_mono_ms();
    let Some(target) = sess.resolve_peer_fast(from_raw, now_ms, is_reg) else {
        return;
    };
    if is_reg {
        sess.last_active_ms.store(now_ms, Ordering::Relaxed);
        let qad = build_relay_qad_echo(&token, from_unwrapped);
        if state.allow_qad_echo(&sess, now_ms, qad.len(), pure_relay_allowed) {
            let dst = normalize_udp_target(local_addr, from_raw);
            let _ = sock.try_send_to(&qad, dst);
        }
    } else if magic == MAGIC_ASSIST {
        if state.allow_assist_packet(&sess, now_ms, n, pure_relay_allowed) {
            if let Some(peer) = target {
                state.assist_bytes_total.fetch_add(n as u64, Ordering::Relaxed);
                let dst = normalize_udp_target(local_addr, peer);
                let _ = sock.try_send_to(pkt, dst);
            }
        }
    } else if bootstrap_only {
        if state.allow_bootstrap_packet(&sess, now_ms, n) {
            if let Some(peer) = target {
                state.assist_bytes_total.fetch_add(n as u64, Ordering::Relaxed);
                let dst = normalize_udp_target(local_addr, peer);
                let _ = sock.try_send_to(pkt, dst);
            }
        }
    } else {
        let global_ok = RelaySession::check_bucket_200ms(
            &state.global_bucket_200ms,
            &state.global_bucket_bytes,
            now_ms,
            n,
            state.global_relay_max_bytes_per_sec,
        );
        if global_ok && sess.record_and_check_rate(now_ms, n, state.relay_max_bytes_per_sec) {
            if let Some(peer) = target {
                state.relay_bytes_total.fetch_add(n as u64, Ordering::Relaxed);
                let dst = normalize_udp_target(local_addr, peer);
                let _ = sock.try_send_to(pkt, dst);
            }
        }
    }
}

struct MasqueMultiplexUdpSocket {
    sock: Arc<UdpSocket>,
    local_addr: SocketAddr,
    udp_state: Option<Arc<UdpSocketState>>,
    gso_disabled: AtomicBool,
    state: Arc<HubState>,
}

impl MasqueMultiplexUdpSocket {
    fn new(sock: Arc<UdpSocket>, local_addr: SocketAddr, state: Arc<HubState>) -> Self {
        let udp_state = match UdpSocketState::new((&*sock).into()) {
            Ok(st) => Some(Arc::new(st)),
            Err(e) => {
                tracing::debug!(error = %e, %local_addr, "MASQUE UdpSocketState::new failed; disabling GSO");
                None
            }
        };
        let gso_disabled = AtomicBool::new(udp_state.is_none());
        Self {
            sock,
            local_addr,
            udp_state,
            gso_disabled,
            state,
        }
    }

    fn try_send_single(&self, payload: &[u8], dst: SocketAddr) -> io::Result<()> {
        match self.sock.try_send_to(payload, dst) {
            Ok(_) => Ok(()),
            Err(e) if e.kind() == io::ErrorKind::WouldBlock => Err(e),
            Err(e) => {
                tracing::debug!(error = %e, %dst, "Absorbing transient MASQUE UDP send error");
                Ok(())
            }
        }
    }
}

impl fmt::Debug for MasqueMultiplexUdpSocket {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("MasqueMultiplexUdpSocket")
            .field("local_addr", &self.local_addr)
            .finish()
    }
}

#[derive(Debug)]
struct MasqueUdpPoller {
    sock: Arc<UdpSocket>,
}

impl UdpPoller for MasqueUdpPoller {
    fn poll_writable(self: Pin<&mut Self>, cx: &mut TaskContext<'_>) -> Poll<io::Result<()>> {
        self.sock.poll_send_ready(cx)
    }
}

impl AsyncUdpSocket for MasqueMultiplexUdpSocket {
    fn create_io_poller(self: Arc<Self>) -> Pin<Box<dyn UdpPoller>> {
        Box::pin(MasqueUdpPoller {
            sock: self.sock.clone(),
        })
    }

    fn try_send(&self, transmit: &Transmit<'_>) -> io::Result<()> {
        let dst = normalize_udp_target(self.local_addr, transmit.destination);
        if let Some(seg_size) = transmit.segment_size.filter(|&s| s > 0) {
            if !self.gso_disabled.load(Ordering::Acquire) {
                if let Some(ref udp_state) = self.udp_state {
                    let adapted = Transmit {
                        destination: dst,
                        ecn: transmit.ecn,
                        contents: transmit.contents,
                        segment_size: Some(seg_size),
                        src_ip: transmit.src_ip,
                    };
                    match self.sock.try_io(tokio::io::Interest::WRITABLE, || {
                        udp_state.try_send((&*self.sock).into(), &adapted)
                    }) {
                        Ok(()) => return Ok(()),
                        Err(e) if e.kind() == io::ErrorKind::WouldBlock => return Err(e),
                        Err(e) if is_gso_unsupported_error(&e) => {
                            self.gso_disabled.store(true, Ordering::Release);
                            tracing::warn!(
                                error = %e,
                                %dst,
                                seg_size,
                                "MASQUE UDP GSO unsupported; falling back to single-segment sends"
                            );
                        }
                        Err(e) => {
                            tracing::debug!(error = %e, %dst, "Absorbing transient MASQUE GSO send error");
                            return Ok(());
                        }
                    }
                }
            }
            for chunk in transmit.contents.chunks(seg_size) {
                self.try_send_single(chunk, dst)?;
            }
            return Ok(());
        }
        self.try_send_single(transmit.contents, dst)
    }

    fn poll_recv(
        &self,
        cx: &mut TaskContext<'_>,
        bufs: &mut [IoSliceMut<'_>],
        meta: &mut [RecvMeta],
    ) -> Poll<io::Result<usize>> {
        let cap = bufs.len().min(meta.len()).min(MAX_BATCH_RECV);
        if cap == 0 {
            return Poll::Ready(Ok(0));
        }

        let mut count = 0usize;
        while count < cap {
            let recv_res = if count == 0 {
                let mut read_buf = tokio::io::ReadBuf::new(&mut bufs[count]);
                match self.sock.poll_recv_from(cx, &mut read_buf) {
                    Poll::Pending => break,
                    Poll::Ready(Ok(from_raw)) => Ok((read_buf.filled().len(), from_raw)),
                    Poll::Ready(Err(e)) => Err(e),
                }
            } else {
                match self.sock.try_recv_from(&mut bufs[count]) {
                    Ok((len, from_raw)) => Ok((len, from_raw)),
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
                    if count > 0 {
                        break;
                    }
                    return Poll::Ready(Err(e));
                }
                Ok((len, from_raw)) => {
                    if len == 0 {
                        continue;
                    }
                    let first = bufs[count][0];
                    if first == MAGIC_RELAY || first == MAGIC_ASSIST {
                        handle_multiplexed_legacy_relay(
                            &self.sock,
                            self.local_addr,
                            &self.state,
                            from_raw,
                            &bufs[count][..len],
                        );
                        continue;
                    }
                    meta[count] = RecvMeta {
                        addr: normalize_udp_target(self.local_addr, from_raw),
                        len,
                        stride: len,
                        ecn: None,
                        dst_ip: None,
                    };
                    count += 1;
                }
            }
        }

        if count > 0 {
            Poll::Ready(Ok(count))
        } else {
            Poll::Pending
        }
    }

    fn local_addr(&self) -> io::Result<SocketAddr> {
        Ok(self.local_addr)
    }

    fn max_transmit_segments(&self) -> usize {
        if self.gso_disabled.load(Ordering::Acquire) {
            return 1;
        }
        let Some(ref udp_state) = self.udp_state else {
            return 1;
        };
        udp_state.max_gso_segments().clamp(1, MAX_GSO_SEGMENTS)
    }

    fn max_receive_segments(&self) -> usize {
        1
    }

    fn may_fragment(&self) -> bool {
        false
    }
}

// ============================================================================
// Paired MASQUE Tunnel Registry (Zero-Decrypt E2EE Forwarding)
// ============================================================================

#[derive(Clone)]
struct MasquePeerEndpoint {
    conn: Connection,
    qsid: u64,
}

#[derive(Default)]
struct MasquePairSlot {
    /// `[0]` = Host (`'h'`), `[1]` = Viewer (`'v'`).
    peers: RwLock<[Option<MasquePeerEndpoint>; 2]>,
}

impl MasquePairSlot {
    #[inline]
    fn role_index(role: MasquePeerRole) -> usize {
        match role {
            MasquePeerRole::Host => 0,
            MasquePeerRole::Viewer => 1,
        }
    }

    fn set_slot(&self, idx: usize, ep: MasquePeerEndpoint) -> Option<Connection> {
        let mut g = self.peers.write().unwrap_or_else(|e| e.into_inner());
        let prev = g[idx].replace(ep);
        prev.and_then(|old| {
            if old.conn.stable_id() != g[idx].as_ref().map(|n| n.conn.stable_id()).unwrap_or(0) {
                Some(old.conn)
            } else {
                None
            }
        })
    }

    #[inline]
    fn peer_for(&self, my_idx: usize) -> Option<(Connection, u64)> {
        let peer_idx = 1 - my_idx;
        let g = self.peers.read().unwrap_or_else(|e| e.into_inner());
        g[peer_idx].as_ref().map(|p| (p.conn.clone(), p.qsid))
    }

    /// Removes `idx` only if `conn.stable_id()` matches, returning `true` when both slots are empty.
    fn clear_if_match(&self, idx: usize, stable_id: usize) -> bool {
        let mut g = self.peers.write().unwrap_or_else(|e| e.into_inner());
        if g[idx]
            .as_ref()
            .is_some_and(|p| p.conn.stable_id() == stable_id)
        {
            g[idx] = None;
        }
        g[0].is_none() && g[1].is_none()
    }
}

#[derive(Default)]
struct MasqueTunnelRegistry {
    tunnels: RwLock<HashMap<[u8; 16], Arc<MasquePairSlot>>>,
}

impl MasqueTunnelRegistry {
    fn register(
        &self,
        token: [u8; 16],
        role: MasquePeerRole,
        conn: Connection,
        qsid: u64,
    ) -> (Arc<MasquePairSlot>, usize, Option<Connection>) {
        let idx = MasquePairSlot::role_index(role);
        let slot = {
            let g = self.tunnels.read().unwrap_or_else(|e| e.into_inner());
            g.get(&token).cloned()
        };
        let slot = match slot {
            Some(s) => s,
            None => {
                let mut g = self.tunnels.write().unwrap_or_else(|e| e.into_inner());
                g.entry(token)
                    .or_insert_with(|| Arc::new(MasquePairSlot::default()))
                    .clone()
            }
        };
        let replaced = slot.set_slot(idx, MasquePeerEndpoint { conn, qsid });
        (slot, idx, replaced)
    }

    fn unregister(&self, token: &[u8; 16], idx: usize, stable_id: usize) {
        let slot = {
            let g = self.tunnels.read().unwrap_or_else(|e| e.into_inner());
            g.get(token).cloned()
        };
        let Some(slot) = slot else {
            return;
        };
        if slot.clear_if_match(idx, stable_id) {
            let mut g = self.tunnels.write().unwrap_or_else(|e| e.into_inner());
            if let Some(cur) = g.get(token) {
                let empty = {
                    let p = cur.peers.read().unwrap_or_else(|e| e.into_inner());
                    p[0].is_none() && p[1].is_none()
                };
                if empty {
                    g.remove(token);
                }
            }
        }
    }
}

// ============================================================================
// Server Lifecycle & RFC 9298 Session Handler
// ============================================================================

pub struct MasqueServerHandle {
    local_addr: SocketAddr,
    public_pin: MasqueRelayPin,
    endpoint: Endpoint,
    shutdown_flag: Arc<AtomicBool>,
    shutdown_notify: Arc<Notify>,
    accept_task: Mutex<Option<tokio::task::JoinHandle<()>>>,
}

impl MasqueServerHandle {
    pub fn local_addr(&self) -> SocketAddr {
        self.local_addr
    }

    pub fn public_pin(&self) -> &MasqueRelayPin { &self.public_pin }

    pub fn shutdown(&self) {
        self.shutdown_flag.store(true, Ordering::Release);
        self.shutdown_notify.notify_waiters();
        self.endpoint.close(0u32.into(), b"masque_shutdown");
        if let Ok(mut guard) = self.accept_task.lock() {
            if let Some(h) = guard.take() {
                h.abort();
            }
        }
    }
}

impl Drop for MasqueServerHandle {
    fn drop(&mut self) {
        self.shutdown();
    }
}

/// One listener configuration and its exact public TLS key identity. The pin
/// is derived from the same leaf certificate consumed by Rustls.
pub(crate) struct MasqueListenerIdentity {
    pub(crate) config: quinn::ServerConfig,
    pub(crate) pin: MasqueRelayPin,
}

fn listener_identity_with_cert(
    cert: rustls::pki_types::CertificateDer<'static>,
    key: rustls::pki_types::PrivateKeyDer<'static>,
) -> Result<MasqueListenerIdentity> {
    let pin = MasqueRelayPin::from_certificate(&cert)?;
    let config = masque_server_config_with_cert(cert, key)?;
    Ok(MasqueListenerIdentity { config, pin })
}

pub(crate) fn load_server_identity_from_env() -> Result<MasqueListenerIdentity> {
    let cert_path = std::env::var_os("QLINK_HUB_MASQUE_CERT");
    let key_path = std::env::var_os("QLINK_HUB_MASQUE_KEY");
    match (cert_path, key_path) {
        (Some(c_path), Some(k_path)) => {
            let cert_bytes = std::fs::read(&c_path)
                .with_context(|| format!("read QLINK_HUB_MASQUE_CERT {:?}", c_path))?;
            let key_bytes = std::fs::read(&k_path)
                .with_context(|| format!("read QLINK_HUB_MASQUE_KEY {:?}", k_path))?;
            let cert = rustls::pki_types::CertificateDer::from(cert_bytes);
            let key = rustls::pki_types::PrivateKeyDer::try_from(key_bytes)
                .map_err(|e| anyhow!("invalid QLINK_HUB_MASQUE_KEY DER: {e}"))?;
            listener_identity_with_cert(cert, key)
        }
        (None, None) => {
            let (config, pin) = masque_server_config_self_signed_with_pin()?;
            Ok(MasqueListenerIdentity { config, pin })
        }
        _ => bail!("QLINK_HUB_MASQUE_CERT and QLINK_HUB_MASQUE_KEY must be supplied together"),
    }
}

pub(crate) fn bind_masque_udp_socket(bind_addr: SocketAddr) -> Result<(Arc<UdpSocket>, SocketAddr)> {
    let domain = if bind_addr.is_ipv6() {
        Domain::IPV6
    } else {
        Domain::IPV4
    };
    let sock = Socket::new(domain, Type::DGRAM, Some(Protocol::UDP))
        .with_context(|| format!("create MASQUE UDP socket for {bind_addr}"))?;
    let _ = sock.set_reuse_address(true);
    if bind_addr.is_ipv6() {
        let _ = sock.set_only_v6(false);
    }
    let _ = sock.set_recv_buffer_size(MASQUE_DGRAM_BUF_BYTES);
    let _ = sock.set_send_buffer_size(MASQUE_DGRAM_BUF_BYTES);
    sock.set_nonblocking(true)?;
    sock.bind(&bind_addr.into())
        .with_context(|| format!("bind MASQUE UDP socket on {bind_addr}"))?;
    let std_sock: std::net::UdpSocket = sock.into();
    let local_addr = std_sock.local_addr()?;
    let tokio_sock = UdpSocket::from_std(std_sock)?;
    Ok((Arc::new(tokio_sock), local_addr))
}

/// Starts the self-hosted HTTP/3 MASQUE `CONNECT-UDP` server on `bind_addr`
/// (with same-port `0x03`/`0x06` multiplexing before `quinn::Endpoint`).
pub async fn start_masque_server(
    bind_addr: SocketAddr,
    state: Arc<HubState>,
) -> Result<MasqueServerHandle> {
    let (udp_sock, local_addr) = bind_masque_udp_socket(bind_addr)?;
    let identity = load_server_identity_from_env()?;
    start_masque_server_on_socket(udp_sock, local_addr, state, identity)
}

/// Starts the MASQUE `CONNECT-UDP` server on a pre-bound UDP socket so `HubState` can
/// embed the resolved ephemeral/public `public_masque_addr` prior to listener start.
pub(crate) fn start_masque_server_on_socket(
    udp_sock: Arc<UdpSocket>,
    local_addr: SocketAddr,
    state: Arc<HubState>,
    identity: MasqueListenerIdentity,
) -> Result<MasqueServerHandle> {
    let MasqueListenerIdentity { config: server_cfg, pin: public_pin } = identity;
    let runtime = quinn::default_runtime()
        .ok_or_else(|| anyhow!("no Tokio runtime available for MASQUE server"))?;
    let mux_sock = Arc::new(MasqueMultiplexUdpSocket::new(
        udp_sock,
        local_addr,
        state.clone(),
    ));
    let endpoint = Endpoint::new_with_abstract_socket(
        masque_endpoint_config(),
        Some(server_cfg),
        mux_sock,
        runtime,
    )
    .context("create MASQUE quinn::Endpoint")?;

    let registry = Arc::new(MasqueTunnelRegistry::default());
    let conn_sem = Arc::new(Semaphore::new(MAX_MASQUE_CONNS));
    let unauth_per_ip: Arc<Mutex<HashMap<IpAddr, usize>>> = Arc::new(Mutex::new(HashMap::new()));
    let shutdown_flag = Arc::new(AtomicBool::new(false));
    let shutdown_notify = Arc::new(Notify::new());

    let ep_loop = endpoint.clone();
    let flag_loop = shutdown_flag.clone();
    let notify_loop = shutdown_notify.clone();
    let accept_task = tokio::spawn(async move {
        loop {
            if flag_loop.load(Ordering::Acquire) {
                break;
            }
            let incoming = tokio::select! {
                _ = notify_loop.notified() => break,
                inc = ep_loop.accept() => match inc {
                    Some(i) => i,
                    None => break,
                },
            };
            let remote_ip = unwrap_v4_mapped(incoming.remote_address()).ip();
            if state.security.check_banned(remote_ip).is_some() {
                incoming.refuse();
                continue;
            }
            let Some(unauth_guard) = UnauthIpGuard::try_acquire(unauth_per_ip.clone(), remote_ip)
            else {
                incoming.refuse();
                continue;
            };
            let Ok(permit) = conn_sem.clone().try_acquire_owned() else {
                drop(unauth_guard);
                incoming.refuse();
                continue;
            };
            let st = state.clone();
            let reg = registry.clone();
            let shut = notify_loop.clone();
            let shut_flag = flag_loop.clone();
            tokio::spawn(async move {
                let _permit = permit;
                if let Err(e) =
                    handle_masque_connection(incoming, st, reg, shut, shut_flag, unauth_guard)
                        .await
                {
                    tracing::debug!(error = %e, "MASQUE connection closed");
                }
            });
        }
    });

    tracing::info!(addr = %local_addr, "Self-hosted RFC 9298 HTTP/3 MASQUE relay listening");
    Ok(MasqueServerHandle {
        local_addr,
        public_pin,
        endpoint,
        shutdown_flag,
        shutdown_notify,
        accept_task: Mutex::new(Some(accept_task)),
    })
}

async fn send_error_and_close(
    conn: &Connection,
    req_send: &mut quinn::SendStream,
    status: u16,
    reason: &'static [u8],
) {
    if let Ok(frame) = encode_connect_udp_response_frame(status) {
        let _ = req_send.write_all(&frame).await;
    }
    let _ = req_send.finish();
    let _ = tokio::time::timeout(Duration::from_millis(200), req_send.stopped()).await;
    conn.close(VarInt::from_u32(0x100), reason);
}

async fn handle_masque_connection(
    incoming: quinn::Incoming,
    state: Arc<HubState>,
    registry: Arc<MasqueTunnelRegistry>,
    shutdown_notify: Arc<Notify>,
    shutdown_flag: Arc<AtomicBool>,
    unauth_guard: UnauthIpGuard,
) -> Result<()> {
    let handshake_deadline = tokio::time::Instant::now() + MASQUE_HANDSHAKE_TIMEOUT;
    let conn = tokio::time::timeout_at(handshake_deadline, incoming)
        .await
        .map_err(|_| anyhow!("MASQUE QUIC handshake timeout"))?
        .context("MASQUE QUIC accept failed")?;

    // Open server HTTP/3 control stream (`0x00`) immediately and keep `ctrl_send` alive
    // for the full connection lifetime so we never trigger `H3_CLOSED_CRITICAL_STREAM`.
    let ctrl_send = tokio::time::timeout_at(handshake_deadline, async {
        let mut s = conn
            .open_uni()
            .await
            .context("open server H3 control stream")?;
        s.write_all(&encode_h3_control_stream_init())
            .await
            .context("write server H3 SETTINGS")?;
        Ok::<_, anyhow::Error>(s)
    })
    .await
    .map_err(|_| anyhow!("MASQUE server control stream timeout"))??;

    // Accept client uni streams (extract client SETTINGS & safely drain QPACK/GREASE).
    let (settings_tx, settings_rx) = oneshot::channel::<Result<H3Settings>>();
    let settings_tx_slot = Arc::new(Mutex::new(Some(settings_tx)));
    let uni_conn = conn.clone();
    let uni_task = tokio::spawn(async move {
        let slot = settings_tx_slot;
        while let Ok(recv) = uni_conn.accept_uni().await {
            tokio::spawn(process_peer_uni_stream(recv, Some(slot.clone())));
        }
    });
    struct AbortOnDrop(Vec<tokio::task::AbortHandle>);
    impl Drop for AbortOnDrop {
        fn drop(&mut self) {
            for h in self.0.drain(..) {
                h.abort();
            }
        }
    }
    let _uni_guard = AbortOnDrop(vec![uni_task.abort_handle()]);

    // Wait for CONNECT-UDP bidirectional stream + request HEADERS + peer SETTINGS within single total deadline.
    let ((mut req_send, mut req_recv), peer_settings) = tokio::time::timeout_at(
        handshake_deadline,
        async {
            tokio::try_join!(
                async {
                    conn.accept_bi()
                        .await
                        .context("accept MASQUE CONNECT-UDP stream")
                },
                async {
                    settings_rx
                        .await
                        .map_err(|_| anyhow!("client closed before HTTP/3 SETTINGS"))?
                }
            )
        },
    )
    .await
    .map_err(|_| anyhow!("MASQUE CONNECT-UDP setup timeout"))??;

    if !peer_settings.h3_datagram {
        send_error_and_close(&conn, &mut req_send, 400, b"missing_h3_datagram").await;
        bail!("client did not advertise SETTINGS_H3_DATAGRAM=1");
    }

    let req = tokio::time::timeout_at(
        handshake_deadline,
        read_connect_udp_request(&mut req_recv),
    )
    .await
    .map_err(|_| anyhow!("MASQUE CONNECT-UDP request HEADERS timeout"))??;

    // Anti-SSRF hard wall:
    // NEVER connect/dial or forward to any host/port parsed from `:path`!
    // Only validate `:path` shape and require BOTH `allow_pure_relay()` AND a live
    // Hub-issued `session_token` in `state.relay_sessions`.
    if !is_valid_masque_udp_path(&req.path) {
        send_error_and_close(&conn, &mut req_send, 400, b"invalid_masque_path").await;
        bail!("invalid MASQUE :path {}", req.path);
    }
    let Some(token) = decode_token_hex(&req.token_hex) else {
        send_error_and_close(&conn, &mut req_send, 403, b"invalid_token").await;
        bail!("invalid MASQUE x-qlink-token");
    };
    if !state.accounts.allow_pure_relay() {
        send_error_and_close(&conn, &mut req_send, 403, b"pure_relay_disabled").await;
        bail!("MASQUE rejected because allow_pure_relay is false");
    }
    if state.relay_sessions.get(&token).is_none() {
        send_error_and_close(&conn, &mut req_send, 403, b"unknown_session").await;
        bail!("MASQUE token not found in state.relay_sessions");
    }
    let Some(role) = parse_masque_role(&req.role) else {
        send_error_and_close(&conn, &mut req_send, 400, b"invalid_role").await;
        bail!("invalid MASQUE x-qlink-role");
    };
    let client_qsid = req_recv.id().index();

    // Admit tunnel: send `:status = 200` + `capsule-protocol = ?1` and keep `req_send` alive.
    let ok_frame = encode_connect_udp_response_frame(200)?;
    tokio::time::timeout_at(handshake_deadline, req_send.write_all(&ok_frame))
        .await
        .map_err(|_| anyhow!("MASQUE 200 response timeout"))?
        .context("write MASQUE 200 response")?;

    drop(unauth_guard);

    let (pair_slot, my_idx, replaced_conn) =
        registry.register(token, role, conn.clone(), client_qsid);
    if let Some(old) = replaced_conn {
        old.close(0u32.into(), b"masque_roamed");
    }
    let my_stable_id = conn.stable_id();

    let mut req_drain_buf = [0u8; 256];
    loop {
        if shutdown_flag.load(Ordering::Acquire) {
            break;
        }
        tokio::select! {
            _ = shutdown_notify.notified() => break,
            dgram_res = conn.read_datagram() => {
                let Ok(dgram) = dgram_res else {
                    break;
                };
                let Some((qsid, inner_quic_pkt)) = unwrap_masque_udp_datagram(&dgram) else {
                    continue;
                };
                if qsid != client_qsid || inner_quic_pkt.is_empty() {
                    continue;
                }
                if !state.accounts.allow_pure_relay() {
                    break;
                }
                let Some(sess) = state.relay_sessions.get(&token) else {
                    break;
                };
                let now_ms = relay_mono_ms();
                let inner_len = inner_quic_pkt.len();
                let global_ok = RelaySession::check_bucket_200ms(
                    &state.global_bucket_200ms,
                    &state.global_bucket_bytes,
                    now_ms,
                    inner_len,
                    state.global_relay_max_bytes_per_sec,
                );
                if global_ok && sess.record_and_check_rate(now_ms, inner_len, state.relay_max_bytes_per_sec) {
                    if let Some((peer_conn, peer_qsid)) = pair_slot.peer_for(my_idx) {
                        let wrapped = wrap_masque_udp_datagram(peer_qsid, inner_quic_pkt);
                        match peer_conn.send_datagram(wrapped) {
                            Ok(()) => {
                                state
                                    .relay_bytes_total
                                    .fetch_add(inner_len as u64, Ordering::Relaxed);
                            }
                            Err(SendDatagramError::ConnectionLost(_)) => {
                                pair_slot.clear_if_match(1 - my_idx, peer_conn.stable_id());
                            }
                            Err(SendDatagramError::TooLarge) => {
                                tracing::debug!(
                                    inner_len,
                                    peer_max = ?peer_conn.max_datagram_size(),
                                    "MASQUE peer outer datagram TooLarge; dropped packet"
                                );
                            }
                            Err(SendDatagramError::UnsupportedByPeer | SendDatagramError::Disabled) => {}
                        }
                    }
                }
            }
            read_res = req_recv.read(&mut req_drain_buf) => {
                match read_res {
                    Ok(Some(_)) => {}
                    Ok(None) | Err(_) => break,
                }
            }
        }
    }

    registry.unregister(&token, my_idx, my_stable_id);
    conn.close(0u32.into(), b"masque_tunnel_closed");
    drop((ctrl_send, req_send));
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::accounts::AccountStore;
    use crate::mobile_files::MobileFileBroker;
    use crate::otp::{OtpGatewayConfig, OtpStore};
    use crate::security::{SecurityConfig, SecurityState};
    use crate::{ConnectTelemetryStore, ShardedRelayMap};
    use qlink_net::masque_relay::MasqueRelayHandle;
    use qlink_net::mux::{parse_relay_qad_echo, MAGIC_RELAY_QAD};
    use std::sync::atomic::AtomicU64;

    fn test_hub_state(relay_max_mbps: u64) -> Arc<HubState> {
        let mut sec = SecurityConfig::default();
        sec.ip_allowlist.insert("127.0.0.1".parse().unwrap());
        Arc::new(HubState {
            hosts: tokio::sync::RwLock::new(HashMap::new()),
            mobile_presence: tokio::sync::RwLock::new(HashMap::new()),
            mobile_files: MobileFileBroker::new(),
            pending_sessions: tokio::sync::RwLock::new(HashMap::new()),
            ws_relay_tunnels: tokio::sync::RwLock::new(HashMap::new()),
            relay_sessions: ShardedRelayMap::new(),
            control_leases: tokio::sync::RwLock::new(HashMap::new()),
            control_nudges: tokio::sync::RwLock::new(HashMap::new()),
            nudge_cooldowns: tokio::sync::RwLock::new(HashMap::new()),
            power_cooldowns: tokio::sync::RwLock::new(HashMap::new()),
            connect_req_replays: tokio::sync::RwLock::new(HashMap::new()),
            qr_sessions: tokio::sync::RwLock::new(HashMap::new()),
            otp_store: Arc::new(OtpStore::new()),
            otp_gateways: Arc::new(OtpGatewayConfig::default()),
            accounts: Arc::new(AccountStore::open(None).unwrap()),
            security: Arc::new(SecurityState::new(sec, None)),
            public_stun_addr: String::new(),
            public_stun_secondary_addr: String::new(),
            public_relay_udp_addr: String::new(),
            public_masque_addr: String::new(),
            public_masque_pin: None,
            cf_relay_ws_url: String::new(),
            cf_relay_hmac_secret: String::new(),
            telemetry: ConnectTelemetryStore::new(None),
            relay_max_bytes_per_sec: relay_max_mbps * 1_000_000 / 8,
            assist_max_bytes_per_sec: 512 * 1_000 / 8,
            global_relay_max_bytes_per_sec: 0,
            bgp_assist_enabled: true,
            global_bucket_200ms: AtomicU64::new(0),
            global_bucket_bytes: AtomicU64::new(0),
            qad_global_bucket_200ms: AtomicU64::new(0),
            qad_global_bucket_bytes: AtomicU64::new(0),
            relay_bytes_total: AtomicU64::new(0),
            assist_bytes_total: AtomicU64::new(0),
        })
    }

    // Never inspect operator configured certificate/key paths in tests.
    async fn start_test_masque_server(state: Arc<HubState>) -> Result<MasqueServerHandle> {
        let (config, pin) = masque_server_config_self_signed_with_pin()?;
        let (sock, addr) = bind_masque_udp_socket("127.0.0.1:0".parse().unwrap())?;
        start_masque_server_on_socket(sock, addr, state, MasqueListenerIdentity { config, pin })
    }

    #[tokio::test]
    async fn masque_listener_identity_pin_matches_actual_config_and_changes_with_fresh_key() {
        let state = test_hub_state(100);
        state.accounts.set_allow_pure_relay(true).unwrap();
        let token = [0x72;16];
        state.relay_sessions.insert(token,RelaySession::new(relay_mono_ms()));
        let (cert,key) = qlink_net::masque_relay::generate_masque_self_signed_cert().unwrap();
        let expected = MasqueRelayPin::from_certificate(&cert).unwrap();
        let first = listener_identity_with_cert(cert,key).unwrap();
        assert_eq!(first.pin,expected);
        let (sock,addr)=bind_masque_udp_socket("127.0.0.1:0".parse().unwrap()).unwrap();
        let srv=start_masque_server_on_socket(sock,addr,state.clone(),first).unwrap();
        assert_eq!(srv.public_pin(),&expected);
        let authorized=MasqueRelayHandle::connect_with_relay_pin(
            addr,&addr.to_string(),token,'v',Duration::from_secs(3),None,Some(expected.clone())).await.unwrap();
        // The same advertised pin was required to complete actual CONNECT-UDP on the actual listener.
        assert!(!authorized.is_closed());
        authorized.connection().close(0u32.into(),b"fixture done");
        srv.shutdown();
        drop(srv);
        let fresh=start_test_masque_server(state.clone()).await.unwrap();
        assert_ne!(fresh.public_pin(),&expected,"default regeneration changes the certificate key");
        let addr2=fresh.local_addr();
        let wrong_pin=MasqueRelayHandle::connect_with_relay_pin(
            addr2,&addr2.to_string(),token,'v',Duration::from_secs(3),None,Some(expected)).await;
        assert!(wrong_pin.is_err(), "old grant pin cannot authenticate a new listener identity");
        let fresh_ok=MasqueRelayHandle::connect_with_relay_pin(
            addr2,&addr2.to_string(),token,'v',Duration::from_secs(3),None,Some(fresh.public_pin().clone())).await.unwrap();
        assert!(!fresh_ok.is_closed());
        fresh.shutdown();
    }

    #[tokio::test]
    async fn masque_server_rejects_unknown_token_and_disabled_pure_relay_anti_ssrf() {
        let state = test_hub_state(100);
        let srv = start_test_masque_server(state.clone())
            .await
            .unwrap();
        let addr = srv.local_addr();

        // 1) Unknown token (not in state.relay_sessions) -> 403 rejection.
        let unknown_tok = [0x99u8; 16];
        let err = MasqueRelayHandle::connect_with_relay_pin(
            addr,
            &addr.to_string(),
            unknown_tok,
            'v',
            Duration::from_secs(3),
            None,
            Some(srv.public_pin().clone()),
        )
        .await
        .unwrap_err();
        assert!(err.to_string().contains("403"), "unexpected err: {err}");

        // 2) Known token, but allow_pure_relay == false -> 403 rejection.
        let valid_tok = [0x44u8; 16];
        state
            .relay_sessions
            .insert(valid_tok, RelaySession::new(relay_mono_ms()));
        let _ = state.accounts.set_allow_pure_relay(false);
        let err2 = MasqueRelayHandle::connect_with_relay_pin(
            addr,
            &addr.to_string(),
            valid_tok,
            'h',
            Duration::from_secs(3),
            None,
            Some(srv.public_pin().clone()),
        )
        .await
        .unwrap_err();
        assert!(err2.to_string().contains("403"), "unexpected err2: {err2}");

        // 3) Invalid x-qlink-role -> 400 rejection (must not silently default to Viewer).
        let _ = state.accounts.set_allow_pure_relay(true);
        let err3 = MasqueRelayHandle::connect_with_relay_pin(
            addr,
            &addr.to_string(),
            valid_tok,
            'x',
            Duration::from_secs(3),
            None,
            Some(srv.public_pin().clone()),
        )
        .await
        .unwrap_err();
        assert!(err3.to_string().contains("400"), "unexpected err3: {err3}");

        srv.shutdown();
    }

    #[test]
    fn unauth_ip_guard_enforces_per_ip_limit_and_releases_on_drop() {
        let map: Arc<Mutex<HashMap<IpAddr, usize>>> = Arc::new(Mutex::new(HashMap::new()));
        let ip: IpAddr = "198.51.100.77".parse().unwrap();
        let mut guards = Vec::new();
        for _ in 0..MAX_UNAUTH_MASQUE_PER_IP {
            guards.push(
                UnauthIpGuard::try_acquire(map.clone(), ip).expect("slot under limit must succeed"),
            );
        }
        assert!(
            UnauthIpGuard::try_acquire(map.clone(), ip).is_none(),
            "exceeding MAX_UNAUTH_MASQUE_PER_IP must be refused"
        );
        drop(guards.pop());
        let reacquired = UnauthIpGuard::try_acquire(map.clone(), ip);
        assert!(reacquired.is_some(), "dropping guard must release slot");
        drop(reacquired);
        drop(guards);
        assert!(
            map.lock().unwrap().is_empty(),
            "empty IP entries must be cleaned up on drop"
        );
    }

    #[tokio::test]
    async fn masque_server_pairs_e2ee_tunnels_and_multiplexes_0x03_0x06_same_port() {
        let state = test_hub_state(100);
        state.accounts.set_allow_pure_relay(true).unwrap();
        let srv = start_test_masque_server(state.clone())
            .await
            .unwrap();
        let addr = srv.local_addr();

        let token = [0x7Au8; 16];
        state
            .relay_sessions
            .insert(token, RelaySession::new(relay_mono_ms()));

        let addr_str = addr.to_string();
        let (host_handle, viewer_handle) = tokio::try_join!(
            MasqueRelayHandle::connect_with_relay_pin(
                addr,
                &addr_str,
                token,
                'h',
                Duration::from_secs(3),
                None,
                Some(srv.public_pin().clone()),
            ),
            MasqueRelayHandle::connect_with_relay_pin(
                addr,
                &addr_str,
                token,
                'v',
                Duration::from_secs(3),
                None,
                Some(srv.public_pin().clone()),
            )
        )
        .unwrap();

        let mut initial_pkt = vec![0xC0u8; 1200];
        initial_pkt[1..5].copy_from_slice(b"E2EE");
        viewer_handle.try_send_inner_datagram(&initial_pkt).unwrap();
        let got_at_host =
            tokio::time::timeout(Duration::from_secs(2), host_handle.recv_inner_datagram())
                .await
                .unwrap()
                .unwrap();
        assert_eq!(got_at_host, initial_pkt);

        let reply_pkt = vec![0x40u8; 320];
        host_handle.try_send_inner_datagram(&reply_pkt).unwrap();
        let got_at_viewer =
            tokio::time::timeout(Duration::from_secs(2), viewer_handle.recv_inner_datagram())
                .await
                .unwrap()
                .unwrap();
        assert_eq!(got_at_viewer, reply_pkt);
        assert!(state.relay_bytes_total.load(Ordering::Relaxed) >= 1520);

        // Same-port `0x03` QAD registration + `0x06` BGP Assist multiplexing on MASQUE UDP port.
        let legacy_tok = [0x55u8; 16];
        state
            .relay_sessions
            .insert(legacy_tok, RelaySession::new(relay_mono_ms()));
        let peer_a = UdpSocket::bind("127.0.0.1:0").await.unwrap();
        let peer_b = UdpSocket::bind("127.0.0.1:0").await.unwrap();
        let mut reg = [0u8; RELAY_HEADER_LEN];
        reg[0] = MAGIC_RELAY;
        reg[1..].copy_from_slice(&legacy_tok);
        peer_a.send_to(&reg, addr).await.unwrap();
        peer_b.send_to(&reg, addr).await.unwrap();

        let mut qad_buf = [0u8; 64];
        let (qn, _) = tokio::time::timeout(Duration::from_secs(2), peer_a.recv_from(&mut qad_buf))
            .await
            .unwrap()
            .unwrap();
        assert_eq!(qad_buf[0], MAGIC_RELAY_QAD);
        assert_eq!(
            parse_relay_qad_echo(&qad_buf[..qn]),
            Some((legacy_tok, peer_a.local_addr().unwrap()))
        );
        let _ = tokio::time::timeout(Duration::from_secs(2), peer_b.recv_from(&mut qad_buf))
            .await
            .unwrap()
            .unwrap();

        let mut assist = Vec::with_capacity(RELAY_HEADER_LEN + 8);
        assist.push(MAGIC_ASSIST);
        assist.extend_from_slice(&legacy_tok);
        assist.extend_from_slice(b"nack-ltr");
        peer_a.send_to(&assist, addr).await.unwrap();
        let (an, _) = tokio::time::timeout(Duration::from_secs(2), peer_b.recv_from(&mut qad_buf))
            .await
            .unwrap()
            .unwrap();
        assert_eq!(&qad_buf[..an], &assist[..]);

        host_handle.close();
        viewer_handle.close();
        srv.shutdown();
    }

    #[test]
    fn public_masque_addr_formatting_handles_v4_and_v6() {
        let a4: SocketAddr = "0.0.0.0:443".parse().unwrap();
        assert_eq!(resolve_public_masque_addr("8.156.41.13", Some(a4)), "8.156.41.13:443");
        assert_eq!(
            resolve_public_masque_addr("2409:8a00::1", Some(a4)),
            "[2409:8a00::1]:443"
        );
        assert_eq!(resolve_public_masque_addr("", Some(a4)), "");
        assert_eq!(resolve_public_masque_addr("8.156.41.13", None), "");
    }

    #[tokio::test]
    async fn masque_multiplex_enforces_split_assist_and_qad_buckets_when_pure_relay_off() {
        let mut state = Arc::try_unwrap(test_hub_state(100)).ok().unwrap();
        // Configure an aggressive per-session assist rate (>1 Mbps) to verify ASSIST_DATA_GLOBAL_BPS clamps it.
        state.assist_max_bytes_per_sec = 500_000;
        let state = Arc::new(state);
        state.accounts.set_allow_pure_relay(false).unwrap();

        let srv = start_test_masque_server(state.clone())
            .await
            .unwrap();
        let addr = srv.local_addr();

        let tok_flood = [0xA1u8; 16];
        let tok_qad = [0xB2u8; 16];
        let now = relay_mono_ms();
        state.relay_sessions.insert(tok_flood, RelaySession::new(now));
        state.relay_sessions.insert(tok_qad, RelaySession::new(now));

        let flood_a = UdpSocket::bind("127.0.0.1:0").await.unwrap();
        let flood_b = UdpSocket::bind("127.0.0.1:0").await.unwrap();
        let qad_peer = UdpSocket::bind("127.0.0.1:0").await.unwrap();

        let mut reg = [0u8; RELAY_HEADER_LEN];
        reg[0] = MAGIC_RELAY;
        reg[1..].copy_from_slice(&tok_flood);
        flood_a.send_to(&reg, addr).await.unwrap();
        flood_b.send_to(&reg, addr).await.unwrap();
        let mut buf = [0u8; 2048];
        let _ = tokio::time::timeout(Duration::from_secs(1), flood_a.recv_from(&mut buf))
            .await
            .unwrap()
            .unwrap();
        let _ = tokio::time::timeout(Duration::from_secs(1), flood_b.recv_from(&mut buf))
            .await
            .unwrap()
            .unwrap();

        // Flood 40 * 1000B = 40,000B of 0x06 MAGIC_ASSIST within one 200ms window:
        // must be capped at ASSIST_DATA_GLOBAL_BPS / 5 = 20,000B (<= 20 packets).
        let mut assist = vec![0u8; 1000];
        assist[0] = MAGIC_ASSIST;
        assist[1..RELAY_HEADER_LEN].copy_from_slice(&tok_flood);
        for _ in 0..40 {
            flood_a.send_to(&assist, addr).await.unwrap();
        }

        // Immediately while assist global bucket is saturated, a fresh session's 0x05 QAD echo MUST still succeed!
        reg[1..].copy_from_slice(&tok_qad);
        qad_peer.send_to(&reg, addr).await.unwrap();
        let (qn, _) = tokio::time::timeout(Duration::from_secs(1), qad_peer.recv_from(&mut buf))
            .await
            .expect("0x05 QAD echo must not be starved by 0x06 assist flood")
            .unwrap();
        assert_eq!(buf[0], MAGIC_RELAY_QAD);
        assert_eq!(
            parse_relay_qad_echo(&buf[..qn]),
            Some((tok_qad, qad_peer.local_addr().unwrap()))
        );

        let mut forwarded_assist = 0usize;
        while let Ok(Ok((n, _))) =
            tokio::time::timeout(Duration::from_millis(60), flood_b.recv_from(&mut buf)).await
        {
            if n == 1000 && buf[0] == MAGIC_ASSIST {
                forwarded_assist += 1;
            }
        }
        assert!(
            forwarded_assist > 0 && forwarded_assist <= 22,
            "MASQUE 0x06 assist burst must be capped near 20,000B/200ms, got {forwarded_assist}"
        );

        // Per-session QAD cap (<= 256B / 200ms, ~10 IPv4 24B echoes) drops excessive QAD spam on a single session.
        let mut qad_echoes = 0usize;
        for _ in 0..25 {
            qad_peer.send_to(&reg, addr).await.unwrap();
        }
        while let Ok(Ok((n, _))) =
            tokio::time::timeout(Duration::from_millis(60), qad_peer.recv_from(&mut buf)).await
        {
            if n >= 24 && buf[0] == MAGIC_RELAY_QAD {
                qad_echoes += 1;
            }
        }
        assert!(
            qad_echoes <= 11,
            "per-session QAD cap must throttle burst spam (got {qad_echoes})"
        );

        srv.shutdown();
    }

    #[test]
    fn masque_bind_from_env_handles_disabled_explicit_and_default() {
        static ENV_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());
        let _lock = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        struct Guard(&'static str, Option<std::ffi::OsString>);
        impl Guard {
            fn set(k: &'static str, v: Option<&str>) -> Self {
                let prev = std::env::var_os(k);
                match v {
                    Some(val) => std::env::set_var(k, val),
                    None => std::env::remove_var(k),
                }
                Self(k, prev)
            }
        }
        impl Drop for Guard {
            fn drop(&mut self) {
                match self.1.take() {
                    Some(val) => std::env::set_var(self.0, val),
                    None => std::env::remove_var(self.0),
                }
            }
        }

        let _g0 = Guard::set("QLINK_HUB_MASQUE_BIND", None);
        assert_eq!(
            masque_bind_from_env("127.0.0.1:0".parse().unwrap()),
            Some("127.0.0.1:0".parse().unwrap())
        );
        assert_eq!(
            masque_bind_from_env("0.0.0.0:3479".parse().unwrap()),
            Some("0.0.0.0:443".parse().unwrap())
        );
        {
            let _g1 = Guard::set("QLINK_HUB_MASQUE_BIND", Some("off"));
            assert_eq!(masque_bind_from_env("0.0.0.0:3479".parse().unwrap()), None);
        }
        {
            let _g2 = Guard::set("QLINK_HUB_MASQUE_BIND", Some("127.0.0.1:8443"));
            assert_eq!(
                masque_bind_from_env("0.0.0.0:3479".parse().unwrap()),
                Some("127.0.0.1:8443".parse().unwrap())
            );
        }
    }
}
