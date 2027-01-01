//! Proxy-bypassing WebSocket signaling + optional E2EE QUIC WebSocket Relay Tunnel.
//!
//! Binary frames starting with `0x04` (`MAGIC_WS_RELAY`) carry `[0x04 | 16B session_id | quic_datagram]`,
//! which is mathematically disjoint from Protobuf `SignalEnvelope` wire tags (`0x0A..=0x3A`).

use anyhow::{anyhow, Result};
use bytes::{BufMut, Bytes, BytesMut};
use futures_util::{SinkExt, StreamExt};
use prost::Message as _;
use qlink_proto::signaling::{Ping, Pong, SignalBody, SignalEnvelope};
use std::net::{IpAddr, SocketAddr};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
use tokio::sync::mpsc;
use tokio_tungstenite::tungstenite::Message;

const CONNECT_TIMEOUT: Duration = Duration::from_secs(10);
const PHYSICAL_BYPASS_TCP_TIMEOUT: Duration = Duration::from_secs(2);
const HEARTBEAT_INTERVAL: Duration = Duration::from_secs(10);
const HEARTBEAT_TIMEOUT_MS: u64 = 35_000;

pub const MAGIC_WS_RELAY: u8 = 0x04;
pub const WS_RELAY_HEADER_LEN: usize = 1 + 16;
const WS_OUT_CHANNEL_CAP: usize = 512;
/// Maximum queued unreliable WS-relay media frames before dropping excess frames to prevent
/// TCP-over-TCP bufferbloat (32 frames * ~1.2 KB ~= 38 KB, keeping WS relay latency < 80ms!).
const WS_RELAY_MAX_QUEUED_FRAMES: usize = 32;

/// Canonical message signed by the Viewer's permanent Ed25519 key for `/ws` `ConnectRequest` PoP.
/// `raw_target_device_id` MUST be the exact wire string placed in `ConnectRequest.target_device_id`
/// (before Hub resolves a 9-digit `short_id` or normalizes formatting).
pub fn canonical_connect_request_message(
    session_id: &str,
    raw_target_device_id: &str,
    viewer_device_id: &str,
    timestamp_unix: u64,
    probe_key: &[u8],
) -> String {
    format!(
        "CONNECT:{}:{}:{}:{}:{}",
        session_id,
        raw_target_device_id,
        viewer_device_id,
        timestamp_unix,
        hex::encode(probe_key)
    )
}

/// Signs a `ConnectRequest` using the Viewer's permanent Ed25519 `DeviceIdentity`.
pub fn sign_connect_request(
    identity: &crate::identity::DeviceIdentity,
    session_id: &str,
    raw_target_device_id: &str,
    timestamp_unix: u64,
    probe_key: &[u8],
) -> Vec<u8> {
    let msg = canonical_connect_request_message(
        session_id,
        raw_target_device_id,
        &identity.device_id,
        timestamp_unix,
        probe_key,
    );
    identity.sign(msg.as_bytes()).to_vec()
}

#[derive(Clone)]
pub struct SignalSender {
    tx: mpsc::Sender<Bytes>,
    out_cap: usize,
    last_rx_ms: Arc<AtomicU64>,
    relay_grants_trusted: bool,
}

impl SignalSender {
    pub(crate) fn from_bytes_channel(tx: mpsc::Sender<Bytes>) -> Self {
        let out_cap = tx.max_capacity();
        Self {
            tx,
            out_cap,
            last_rx_ms: Arc::new(AtomicU64::new(0)),
            relay_grants_trusted: false,
        }
    }

    #[allow(dead_code)]
    pub(crate) fn from_channel(tx: mpsc::Sender<Vec<u8>>) -> Self {
        let out_cap = tx.max_capacity().max(1);
        let (btx, mut brx) = mpsc::channel::<Bytes>(out_cap);
        if let Ok(rt) = tokio::runtime::Handle::try_current() {
            rt.spawn(async move {
                while let Some(frame) = brx.recv().await {
                    if tx.send(frame.to_vec()).await.is_err() {
                        break;
                    }
                }
            });
        }
        Self {
            tx: btx,
            out_cap,
            last_rx_ms: Arc::new(AtomicU64::new(0)),
            relay_grants_trusted: false,
        }
    }

    /// Only successfully authenticated WSS transport, or an explicitly local
    /// plain loopback connection, can supply a trusted MASQUE bearer grant.
    pub fn relay_grants_trusted(&self) -> bool { self.relay_grants_trusted }

    /// Monotonic ms offset of the most recently received frame from the signaling server.
    pub fn last_rx_ms(&self) -> u64 {
        self.last_rx_ms.load(Ordering::Relaxed)
    }

    pub async fn send(&self, env: SignalEnvelope) -> Result<()> {
        self.tx
            .send(Bytes::from(env.encode_to_vec()))
            .await
            .map_err(|_| anyhow!("signaling channel closed"))
    }

    /// Non-blocking enqueue of an E2EE QUIC datagram over the signaling WebSocket relay tunnel.
    pub fn try_send_ws_relay(&self, session_id_16: &[u8; 16], payload: &[u8]) -> bool {
        let queued = self.out_cap.saturating_sub(self.tx.capacity());
        if queued >= WS_RELAY_MAX_QUEUED_FRAMES {
            return false;
        }
        let mut frame = BytesMut::with_capacity(WS_RELAY_HEADER_LEN + payload.len());
        frame.put_u8(MAGIC_WS_RELAY);
        frame.extend_from_slice(session_id_16);
        frame.extend_from_slice(payload);
        self.tx.try_send(frame.freeze()).is_ok()
    }

    /// Zero-copy-friendly `Bytes` variant of `try_send_ws_relay`.
    pub fn try_send_ws_relay_bytes(&self, session_id_16: &[u8; 16], payload: Bytes) -> bool {
        self.try_send_ws_relay(session_id_16, &payload)
    }
}

pub enum SignalClientEvent {
    Message(SignalEnvelope),
    WsRelayDatagram { session_id: String, data: Vec<u8> },
    Disconnected,
}

#[derive(Debug, Clone)]
pub(crate) struct ParsedProxy {
    scheme: String,
    host: String,
    port: u16,
    auth: Option<(String, String)>,
}

fn percent_decode(raw: &str) -> String {
    let bytes = raw.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' && i + 2 < bytes.len() {
            let hi = (bytes[i + 1] as char).to_digit(16);
            let lo = (bytes[i + 2] as char).to_digit(16);
            if let (Some(h), Some(l)) = (hi, lo) {
                out.push(((h << 4) | l) as u8);
                i += 3;
                continue;
            }
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8(out).unwrap_or_else(|_| raw.to_string())
}

fn parse_proxy_url_str(ws_url: &str, raw_proxy: &str) -> Option<ParsedProxy> {
    if let Some((thost, _)) = parse_ws_host_port(ws_url) {
        if matches!(thost.as_str(), "127.0.0.1" | "localhost" | "::1") {
            return None;
        }
    }
    let raw = raw_proxy.trim();
    if raw.is_empty() {
        return None;
    }
    let (scheme, rest) = raw.split_once("://")?;
    let scheme_lc = scheme.to_ascii_lowercase();
    if scheme_lc != "http" && scheme_lc != "socks5" {
        return None;
    }
    let rest = rest.split('/').next().unwrap_or(rest);
    let (auth, host_port) = match rest.rsplit_once('@') {
        Some((creds, hp)) => {
            let pair = match creds.split_once(':') {
                Some((u, p)) => (percent_decode(u), percent_decode(p)),
                None => (percent_decode(creds), String::new()),
            };
            (Some(pair), hp)
        }
        None => (None, rest),
    };
    let (host, port_s) = host_port.rsplit_once(':')?;
    let port: u16 = port_s.parse().ok().filter(|&p| p > 0)?;
    if host.is_empty() {
        return None;
    }
    Some(ParsedProxy {
        scheme: scheme_lc,
        host: host.trim_matches(['[', ']']).to_string(),
        port,
        auth,
    })
}

pub(crate) fn parse_proxy_env(ws_url: &str) -> Option<ParsedProxy> {
    let raw = std::env::var("QLINK_PROXY_URL").ok()?;
    parse_proxy_url_str(ws_url, &raw)
}

pub(crate) fn parse_ws_host_port(ws_url: &str) -> Option<(String, u16)> {
    let (scheme, rest) = ws_url.split_once("://")?;
    let default_port = if scheme.eq_ignore_ascii_case("wss") { 443 } else { 80 };
    let authority = rest.split('/').next()?;
    if let Some(stripped) = authority.strip_prefix('[') {
        let (v6, after) = stripped.split_once(']')?;
        let port = after
            .strip_prefix(':')
            .and_then(|p| p.parse::<u16>().ok())
            .unwrap_or(default_port);
        return Some((v6.to_string(), port));
    }
    match authority.rsplit_once(':') {
        Some((h, p)) => Some((h.to_string(), p.parse().ok().unwrap_or(default_port))),
        None => Some((authority.to_string(), default_port)),
    }
}

pub(crate) async fn open_proxied_tcp(proxy: &ParsedProxy, target_host: &str, target_port: u16) -> Result<tokio::net::TcpStream> {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let mut tcp = tokio::net::TcpStream::connect((proxy.host.as_str(), proxy.port))
        .await
        .map_err(|e| anyhow!("proxy connect {}:{} failed: {e}", proxy.host, proxy.port))?;
    let _ = tcp.set_nodelay(true);

    if proxy.scheme == "http" {
        let auth_hdr = if let Some((ref u, ref p)) = proxy.auth {
            let b64 = data_encoding::BASE64.encode(format!("{u}:{p}").as_bytes());
            format!("Proxy-Authorization: Basic {b64}\r\n")
        } else {
            String::new()
        };
        let target_authority = if target_host.contains(':') {
            format!("[{target_host}]:{target_port}")
        } else {
            format!("{target_host}:{target_port}")
        };
        let req = format!(
            "CONNECT {target_authority} HTTP/1.1\r\nHost: {target_authority}\r\n{auth_hdr}Proxy-Connection: Keep-Alive\r\n\r\n"
        );
        tcp.write_all(req.as_bytes()).await?;
        let mut buf = Vec::with_capacity(512);
        let mut byte = [0u8; 1];
        while buf.len() < 8192 {
            tcp.read_exact(&mut byte).await?;
            buf.push(byte[0]);
            if buf.ends_with(b"\r\n\r\n") {
                break;
            }
        }
        let head = String::from_utf8_lossy(&buf);
        let first_line = head.lines().next().unwrap_or("");
        let status_ok = first_line.starts_with("HTTP/1.")
            && first_line.split_whitespace().nth(1) == Some("200");
        if !status_ok {
            return Err(anyhow!("HTTP proxy CONNECT rejected: {first_line}"));
        }
        Ok(tcp)
    } else {
        // RFC 1928 SOCKS5 connect
        let use_auth = proxy
            .auth
            .as_ref()
            .is_some_and(|(u, _)| !u.is_empty() && u.len() <= 255);
        if use_auth {
            tcp.write_all(&[0x05, 0x02, 0x00, 0x02]).await?;
        } else {
            tcp.write_all(&[0x05, 0x01, 0x00]).await?;
        }
        let mut method_resp = [0u8; 2];
        tcp.read_exact(&mut method_resp).await?;
        if method_resp[0] != 0x05 {
            return Err(anyhow!("invalid SOCKS5 greeting"));
        }
        if method_resp[1] == 0x02 {
            let (u, p) = proxy.auth.as_ref().ok_or_else(|| anyhow!("SOCKS5 proxy requires auth"))?;
            if u.len() > 255 || p.len() > 255 {
                return Err(anyhow!("SOCKS5 credentials too long"));
            }
            let mut auth_pkt = Vec::with_capacity(3 + u.len() + p.len());
            auth_pkt.push(0x01);
            auth_pkt.push(u.len() as u8);
            auth_pkt.extend_from_slice(u.as_bytes());
            auth_pkt.push(p.len() as u8);
            auth_pkt.extend_from_slice(p.as_bytes());
            tcp.write_all(&auth_pkt).await?;
            let mut auth_resp = [0u8; 2];
            tcp.read_exact(&mut auth_resp).await?;
            if auth_resp[1] != 0x00 {
                return Err(anyhow!("SOCKS5 authentication failed"));
            }
        } else if method_resp[1] != 0x00 {
            return Err(anyhow!("SOCKS5 proxy rejected auth methods"));
        }

        let hb = target_host.as_bytes();
        if hb.len() > 255 {
            return Err(anyhow!("target host too long for SOCKS5"));
        }
        let mut cmd = Vec::with_capacity(7 + hb.len());
        cmd.extend_from_slice(&[0x05, 0x01, 0x00, 0x03, hb.len() as u8]);
        cmd.extend_from_slice(hb);
        cmd.extend_from_slice(&target_port.to_be_bytes());
        tcp.write_all(&cmd).await?;

        let mut hdr = [0u8; 4];
        tcp.read_exact(&mut hdr).await?;
        if hdr[1] != 0x00 {
            return Err(anyhow!("SOCKS5 connect failed (code {})", hdr[1]));
        }
        match hdr[3] {
            0x01 => {
                let mut skip = [0u8; 6];
                tcp.read_exact(&mut skip).await?;
            }
            0x03 => {
                let mut dlen = [0u8; 1];
                tcp.read_exact(&mut dlen).await?;
                let mut skip = vec![0u8; dlen[0] as usize + 2];
                tcp.read_exact(&mut skip).await?;
            }
            0x04 => {
                let mut skip = [0u8; 18];
                tcp.read_exact(&mut skip).await?;
            }
            _ => return Err(anyhow!("unknown SOCKS5 ATYP")),
        }
        Ok(tcp)
    }
}

pub(crate) fn should_attempt_physical_tcp_bypass(
    ws_url: &str,
    has_explicit_proxy: bool,
    bypass_if_index: Option<u32>,
    overlay_enabled: bool,
) -> Option<u32> {
    if has_explicit_proxy || overlay_enabled {
        return None;
    }
    let if_idx = bypass_if_index?;
    let (host, _) = parse_ws_host_port(ws_url)?;
    if matches!(host.as_str(), "127.0.0.1" | "localhost" | "::1") {
        return None;
    }
    Some(if_idx)
}

pub(crate) fn filter_physical_bypass_addrs(addrs: Vec<SocketAddr>) -> Vec<SocketAddr> {
    addrs
        .into_iter()
        .filter(|sa| match sa.ip() {
            IpAddr::V4(v4) => !crate::nic::is_filtered_virtual_v4(v4) && !v4.is_loopback(),
            IpAddr::V6(v6) => !v6.is_loopback(),
        })
        .collect()
}

pub(crate) fn sort_physical_bypass_addrs(addrs: &mut [SocketAddr], has_public_v6: bool) {
    if !has_public_v6 {
        addrs.sort_by_key(|sa| sa.is_ipv6());
    }
}

#[cfg(windows)]
fn pin_tcp_socket_to_interface(
    sock: &tokio::net::TcpSocket,
    if_index: u32,
    is_v6: bool,
) -> std::io::Result<()> {
    use std::os::windows::io::AsRawSocket;
    #[link(name = "ws2_32")]
    extern "system" {
        fn setsockopt(s: usize, level: i32, optname: i32, optval: *const u8, optlen: i32) -> i32;
    }
    const IPPROTO_IP: i32 = 0;
    const IP_UNICAST_IF: i32 = 31;
    const IPPROTO_IPV6: i32 = 41;
    const IPV6_UNICAST_IF: i32 = 31;

    let raw = sock.as_raw_socket() as usize;
    let rc = if is_v6 {
        let v6_idx = if_index;
        unsafe {
            setsockopt(
                raw,
                IPPROTO_IPV6,
                IPV6_UNICAST_IF,
                (&v6_idx as *const u32).cast::<u8>(),
                std::mem::size_of::<u32>() as i32,
            )
        }
    } else {
        let v4_idx = if_index.to_be();
        unsafe {
            setsockopt(
                raw,
                IPPROTO_IP,
                IP_UNICAST_IF,
                (&v4_idx as *const u32).cast::<u8>(),
                std::mem::size_of::<u32>() as i32,
            )
        }
    };
    if rc != 0 {
        return Err(std::io::Error::last_os_error());
    }
    Ok(())
}

#[cfg(windows)]
async fn open_physical_bypass_tcp(
    host: &str,
    port: u16,
    if_index: u32,
) -> Result<tokio::net::TcpStream> {
    let resolved: Vec<SocketAddr> =
        tokio::time::timeout(Duration::from_secs(2), tokio::net::lookup_host((host, port)))
            .await
            .map_err(|_| anyhow!("DNS lookup timed out for physical TCP bypass"))??
            .collect();
    let mut candidates = filter_physical_bypass_addrs(resolved);
    sort_physical_bypass_addrs(&mut candidates, crate::nic::local_has_public_v6());
    if candidates.is_empty() {
        return Err(anyhow!(
            "no non-virtual IP resolved for physical TCP bypass (likely Fake-IP DNS)"
        ));
    }
    let mut last_err = anyhow!("no candidate connected");
    for addr in candidates.into_iter().take(4) {
        let sock = match addr {
            SocketAddr::V4(_) => tokio::net::TcpSocket::new_v4()?,
            SocketAddr::V6(_) => tokio::net::TcpSocket::new_v6()?,
        };
        pin_tcp_socket_to_interface(&sock, if_index, addr.is_ipv6())?;
        match tokio::time::timeout(PHYSICAL_BYPASS_TCP_TIMEOUT, sock.connect(addr)).await {
            Ok(Ok(tcp)) => {
                let _ = tcp.set_nodelay(true);
                return Ok(tcp);
            }
            Ok(Err(e)) => last_err = anyhow!("physical TCP connect to {addr} failed: {e}"),
            Err(_) => last_err = anyhow!("physical TCP connect to {addr} timed out"),
        }
    }
    Err(last_err)
}

fn signal_loopback_ip(ip: IpAddr) -> bool {
    ip.is_loopback()
        || matches!(ip, IpAddr::V6(v) if v.to_ipv4_mapped().is_some_and(|v4| v4.is_loopback()))
}

fn authenticated_local_plain_signal(ws_url: &str, peer: Option<SocketAddr>, proxied: bool) -> bool {
    if proxied || !peer.is_some_and(|a| signal_loopback_ip(a.ip())) {
        return false;
    }
    let Ok(uri) = ws_url.parse::<tokio_tungstenite::tungstenite::http::Uri>() else {
        return false;
    };
    if uri.scheme_str() != Some("ws")
        || uri.authority().is_some_and(|a| a.as_str().contains('@'))
    {
        return false;
    }
    uri.host().is_some_and(|host| {
        let host = host.trim_start_matches('[').trim_end_matches(']');
        host.eq_ignore_ascii_case("localhost")
            || host.parse::<IpAddr>().is_ok_and(signal_loopback_ip)
    })
}

fn signal_stream_grant_trusted(
    ws_url: &str,
    stream: &tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>,
    proxied: bool,
) -> bool {
    // Production constructs the TLS stream only via the default WebPKI client.
    match stream {
        tokio_tungstenite::MaybeTlsStream::Rustls(_) => ws_url
            .parse::<tokio_tungstenite::tungstenite::http::Uri>()
            .ok()
            .is_some_and(|u| u.scheme_str() == Some("wss")),
        tokio_tungstenite::MaybeTlsStream::Plain(tcp) => {
            authenticated_local_plain_signal(ws_url, tcp.peer_addr().ok(), proxied)
        }
        _ => false,
    }
}

pub async fn connect_signaling(
    ws_url: &str,
) -> Result<(SignalSender, mpsc::Receiver<SignalClientEvent>)> {
    let _ = rustls::crypto::ring::default_provider().install_default();
    let explicit_proxy = parse_proxy_env(ws_url);
    let (ws_stream, _) = if let (Some(proxy), Some((thost, tport))) =
        (explicit_proxy.as_ref(), parse_ws_host_port(ws_url))
    {
        tokio::time::timeout(CONNECT_TIMEOUT, async {
            let tcp = open_proxied_tcp(proxy, &thost, tport).await?;
            let (ws, resp) = tokio_tungstenite::client_async_tls(ws_url, tcp)
                .await
                .map_err(|e| anyhow!("proxied WS handshake failed: {e}"))?;
            Ok::<_, anyhow::Error>((ws, resp))
        })
        .await
        .map_err(|_| anyhow!("signaling proxy WS connect timeout"))??
    } else {
        // On Windows with Mihomo/Clash TUN hijacking default route and no explicit proxy,
        // pin outgoing signaling TCP to the exact same physical NIC as UDP STUN/QAD/P2P so
        // TCP signaling and UDP hole-punching never split across TUN vs physical egress.
        #[cfg(windows)]
        let bypass_attempt = {
            let overlay_enabled = crate::nic::OverlayNicPolicy::from_env().is_enabled();
            if let (Some(if_idx), Some((thost, tport))) = (
                should_attempt_physical_tcp_bypass(
                    ws_url,
                    false,
                    crate::nic::tun_bypass_if_index(),
                    overlay_enabled,
                ),
                parse_ws_host_port(ws_url),
            ) {
                match tokio::time::timeout(CONNECT_TIMEOUT, async {
                    let tcp = open_physical_bypass_tcp(&thost, tport, if_idx).await?;
                    let (ws, resp) = tokio_tungstenite::client_async_tls(ws_url, tcp)
                        .await
                        .map_err(|e| anyhow!("physical-bypass WS handshake failed: {e}"))?;
                    Ok::<_, anyhow::Error>((ws, resp))
                })
                .await
                {
                    Ok(Ok(pair)) => {
                        tracing::info!(
                            if_index = if_idx,
                            host = %thost,
                            "Connected signaling TCP/WS via physical NIC bypass (unified with UDP)"
                        );
                        Some(pair)
                    }
                    Ok(Err(e)) => {
                        tracing::debug!(
                            if_index = if_idx,
                            host = %thost,
                            error = %e,
                            "Physical NIC TCP signaling bypass failed; falling back to default system route"
                        );
                        None
                    }
                    Err(_) => {
                        tracing::debug!(
                            if_index = if_idx,
                            host = %thost,
                            "Physical NIC TCP signaling bypass timed out; falling back to default system route"
                        );
                        None
                    }
                }
            } else {
                None
            }
        };
        #[cfg(not(windows))]
        let bypass_attempt: Option<(
            tokio_tungstenite::WebSocketStream<
                tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>,
            >,
            tokio_tungstenite::tungstenite::handshake::client::Response,
        )> = None;

        if let Some(pair) = bypass_attempt {
            pair
        } else {
            tokio::time::timeout(
                CONNECT_TIMEOUT,
                tokio_tungstenite::connect_async_with_config(ws_url, None, true),
            )
            .await
            .map_err(|_| anyhow!("signaling WS connect timeout"))?
            .map_err(|e| anyhow!("signaling WS connect failed: {e}"))?
        }
    };

    // Inspect the connection actually established, not a hostname substring or
    // user-supplied "trusted" flag. The default rustls client validates WebPKI.
    let relay_grants_trusted =
        signal_stream_grant_trusted(ws_url, ws_stream.get_ref(), explicit_proxy.is_some());
    let (mut write, mut read) = ws_stream.split();
    let (tx_out, mut rx_out) = mpsc::channel::<Bytes>(WS_OUT_CHANNEL_CAP);
    let (tx_evt, rx_evt) = mpsc::channel::<SignalClientEvent>(512);

    let started = Instant::now();
    let last_rx_ms = Arc::new(AtomicU64::new(0));
    let done = Arc::new(AtomicBool::new(false));
    let (shutdown_tx, mut shutdown_rx_read) = tokio::sync::watch::channel(false);

    // Writer task + periodic Ping (Delay missed ticks so Modern Standby wakeups never burst pings)
    let wr_done = done.clone();
    let wr_shutdown = shutdown_tx.clone();
    let mut wr_shutdown_rx = shutdown_tx.subscribe();
    let writer = tokio::spawn(async move {
        let mut ping_tick = tokio::time::interval(HEARTBEAT_INTERVAL);
        ping_tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        loop {
            tokio::select! {
                _ = wr_shutdown_rx.changed() => break,
                _ = ping_tick.tick() => {
                    let ts_ms = SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default().as_millis() as u64;
                    let env = SignalEnvelope::wrap(SignalBody::Ping(Ping { ts_ms }));
                    let bytes = Bytes::from(env.encode_to_vec());
                    if write.send(Message::Binary(bytes)).await.is_err() {
                        break;
                    }
                }
                msg = rx_out.recv() => {
                    let Some(bytes) = msg else { break };
                    if write.send(Message::Binary(bytes)).await.is_err() {
                        break;
                    }
                }
            }
        }
        // Propagate writer failure immediately to reader & watchdog instead of going silent for 35s
        wr_done.store(true, Ordering::Release);
        let _ = wr_shutdown.send(true);
    });
    let writer_abort = writer.abort_handle();

    // Reader task
    let rx_last = last_rx_ms.clone();
    let rx_done = done.clone();
    let tx_evt_read = tx_evt.clone();
    let tx_pong = tx_out.clone();
    let rd_shutdown = shutdown_tx.clone();
    let rd_writer_abort = writer_abort.clone();
    let reader = tokio::spawn(async move {
        loop {
            let next_frame = tokio::select! {
                _ = shutdown_rx_read.changed() => break,
                f = read.next() => f,
            };
            let Some(frame) = next_frame else { break };
            match frame {
                Ok(Message::Binary(data)) => {
                    rx_last.store(started.elapsed().as_millis() as u64, Ordering::Relaxed);
                    let slice = data.as_ref();
                    if slice.len() > WS_RELAY_HEADER_LEN && slice[0] == MAGIC_WS_RELAY {
                        if let Ok(session_id) = std::str::from_utf8(&slice[1..WS_RELAY_HEADER_LEN]) {
                            let _ = tx_evt_read.try_send(SignalClientEvent::WsRelayDatagram {
                                session_id: session_id.to_string(),
                                data: slice[WS_RELAY_HEADER_LEN..].to_vec(),
                            });
                        }
                        continue;
                    }
                    if let Ok(env) = SignalEnvelope::decode(slice) {
                        match &env.body {
                            Some(SignalBody::Ping(p)) => {
                                let _ = tx_pong.try_send(Bytes::from(
                                    SignalEnvelope::wrap(SignalBody::Pong(Pong { ts_ms: p.ts_ms }))
                                        .encode_to_vec(),
                                ));
                            }
                            Some(SignalBody::Pong(_)) => {}
                            _ => {
                                if tx_evt_read.send(SignalClientEvent::Message(env)).await.is_err() {
                                    break;
                                }
                            }
                        }
                    }
                }
                Ok(Message::Close(_)) | Err(_) => break,
                _ => {
                    rx_last.store(started.elapsed().as_millis() as u64, Ordering::Relaxed);
                }
            }
        }
        rx_done.store(true, Ordering::Release);
        let _ = rd_shutdown.send(true);
        rd_writer_abort.abort();
        let _ = tx_evt_read.send(SignalClientEvent::Disconnected).await;
    });
    let reader_abort = reader.abort_handle();

    // Independent Half-Open TCP Watchdog: aborts BOTH reader and writer so dead TCP sockets never leak
    let wd_evt = tx_evt.clone();
    let wd_last = last_rx_ms.clone();
    tokio::spawn(async move {
        let mut tick = tokio::time::interval(Duration::from_secs(1));
        tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        loop {
            tick.tick().await;
            if done.load(Ordering::Acquire) || wd_evt.is_closed() {
                return;
            }
            let idle_ms = (started.elapsed().as_millis() as u64)
                .saturating_sub(wd_last.load(Ordering::Relaxed));
            if idle_ms > HEARTBEAT_TIMEOUT_MS {
                tracing::warn!(idle_ms, "signaling watchdog: half-open socket detected");
                done.store(true, Ordering::Release);
                let _ = shutdown_tx.send(true);
                writer_abort.abort();
                reader_abort.abort();
                let _ = wd_evt.send(SignalClientEvent::Disconnected).await;
                return;
            }
        }
    });

    Ok((
        SignalSender {
            tx: tx_out,
            out_cap: WS_OUT_CHANNEL_CAP,
            last_rx_ms,
            relay_grants_trusted,
        },
        rx_evt,
    ))
}

#[cfg(test)]
mod tests {
    use super::{parse_proxy_url_str, parse_ws_host_port};

    #[test]
    fn masque_grant_plain_signal_requires_real_local_peer_and_local_authority_without_proxy() {
        let local = Some("127.0.0.1:54321".parse().unwrap());
        let remote = Some("192.0.2.10:80".parse().unwrap());
        assert!(super::authenticated_local_plain_signal("ws://127.0.0.1:8330/ws",local,false));
        assert!(super::authenticated_local_plain_signal("ws://[::1]:8330/ws",Some("[::1]:8330".parse().unwrap()),false));
        assert!(!super::authenticated_local_plain_signal("ws://127.0.0.1:8330/ws",remote,false));
        assert!(!super::authenticated_local_plain_signal("ws://example.invalid/ws?host=127.0.0.1",local,false));
        assert!(!super::authenticated_local_plain_signal("ws://localhost.example.invalid/ws",local,false));
        assert!(!super::authenticated_local_plain_signal("ws://127.0.0.1:8330/ws",local,true));
        assert!(!super::authenticated_local_plain_signal("wss://127.0.0.1:8330/ws",local,false));
        let mapped_local = Some("[::ffff:127.0.0.1]:54321".parse().unwrap());
        assert!(super::authenticated_local_plain_signal("ws://[::ffff:127.0.0.1]:8330/ws",mapped_local,false));
        assert!(!super::authenticated_local_plain_signal("ws://[::ffff:192.0.2.10]:8330/ws",mapped_local,false));
    }

    #[tokio::test]
    async fn masque_grant_trust_uses_established_verified_wss_stream() {
        use rcgen::{CertificateParams, KeyPair, PKCS_ED25519};
        use rustls::pki_types::{PrivateKeyDer, PrivatePkcs8KeyDer};
        use std::sync::Arc;

        let _ = rustls::crypto::ring::default_provider().install_default();
        let ca_key = KeyPair::generate_for(&PKCS_ED25519).unwrap();
        let mut ca_params = CertificateParams::new(Vec::<String>::new()).unwrap();
        ca_params.is_ca = rcgen::IsCa::Ca(rcgen::BasicConstraints::Unconstrained);
        ca_params.key_usages = vec![rcgen::KeyUsagePurpose::KeyCertSign];
        let ca = ca_params.self_signed(&ca_key).unwrap();
        let key = KeyPair::generate_for(&PKCS_ED25519).unwrap();
        let mut leaf_params = CertificateParams::new(vec!["localhost".into()]).unwrap();
        leaf_params.extended_key_usages = vec![rcgen::ExtendedKeyUsagePurpose::ServerAuth];
        let leaf = leaf_params.signed_by(&key, &ca, &ca_key).unwrap();
        let server_config = rustls::ServerConfig::builder()
            .with_no_client_auth()
            .with_single_cert(
                vec![leaf.der().clone()],
                PrivateKeyDer::Pkcs8(PrivatePkcs8KeyDer::from(key.serialize_der())),
            )
            .unwrap();
        let acceptor = tokio_rustls::TlsAcceptor::from(Arc::new(server_config));
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let task = tokio::spawn(async move {
            while let Ok((tcp, _)) = listener.accept().await {
                let acceptor = acceptor.clone();
                tokio::spawn(async move {
                    if let Ok(tls) = acceptor.accept(tcp).await {
                        if let Ok(mut ws) = tokio_tungstenite::accept_async(tls).await {
                            use futures_util::StreamExt;
                            let _ = ws.next().await;
                        }
                    }
                });
            }
        });
        let url = format!("wss://localhost:{}/ws", addr.port());
        let mut roots = rustls::RootCertStore::empty();
        roots.add(ca.der().clone()).unwrap();
        let client = rustls::ClientConfig::builder()
            .with_root_certificates(roots)
            .with_no_client_auth();
        let tcp = tokio::net::TcpStream::connect(addr).await.unwrap();
        let (ws, _) = tokio::time::timeout(std::time::Duration::from_secs(3),
            tokio_tungstenite::client_async_tls_with_config(
                url.as_str(), tcp, None,
                Some(tokio_tungstenite::Connector::Rustls(Arc::new(client))),
            )
        ).await.unwrap().unwrap();
        assert!(super::signal_stream_grant_trusted(&url, ws.get_ref(), false));
        assert!(!super::signal_stream_grant_trusted(
            &format!("ws://localhost:{}/ws", addr.port()), ws.get_ref(), false));
        drop(ws);

        // Default production WebPKI does not trust the fixture CA. It cannot
        // yield an established WSS stream or a trusted relay grant.
        let tcp = tokio::net::TcpStream::connect(addr).await.unwrap();
        let untrusted = tokio::time::timeout(std::time::Duration::from_secs(3),
            tokio_tungstenite::client_async_tls_with_config(url.as_str(), tcp, None, None)
        ).await.unwrap();
        assert!(untrusted.is_err());
        task.abort();
    }

    #[test]
    fn red_team_proxy_parser_decodes_credentials_and_blocks_loopback_query_bypass() {
        // Loopback authority must bypass proxy
        assert!(parse_proxy_url_str("ws://127.0.0.1:9000/ws", "http://127.0.0.1:7890").is_none());
        assert!(parse_proxy_url_str("ws://localhost:9000/ws", "http://127.0.0.1:7890").is_none());
        assert!(parse_proxy_url_str("ws://[::1]:9000/ws", "http://127.0.0.1:7890").is_none());

        // Query string containing "localhost" MUST NOT bypass the configured proxy!
        let p = parse_proxy_url_str(
            "wss://hub.example.com/ws?next=localhost",
            "socks5://user%40corp:p%3A%40ss%251@127.0.0.1:1080",
        )
        .expect("remote host with localhost in query must still use proxy");
        assert_eq!(p.scheme, "socks5");
        assert_eq!(p.host, "127.0.0.1");
        assert_eq!(p.port, 1080);
        assert_eq!(p.auth, Some(("user@corp".into(), "p:@ss%1".into())));

        // IPv6 WS authority parsing
        assert_eq!(
            parse_ws_host_port("wss://[2408::1]:8443/ws"),
            Some(("2408::1".into(), 8443))
        );
    }

    #[test]
    fn signal_sender_bytes_channel_frames_and_caps_ws_relay_queue() {
        use super::{SignalSender, MAGIC_WS_RELAY, WS_RELAY_HEADER_LEN, WS_RELAY_MAX_QUEUED_FRAMES};
        use bytes::Bytes;
        use tokio::sync::mpsc;

        let (tx, mut rx) = mpsc::channel::<Bytes>(64);
        let sender = SignalSender::from_bytes_channel(tx);
        let sid = [0x5Au8; 16];
        let payload = Bytes::from_static(b"quic-datagram-bytes");
        assert!(sender.try_send_ws_relay_bytes(&sid, payload));

        let frame = rx.try_recv().expect("frame must be queued");
        assert_eq!(frame.len(), WS_RELAY_HEADER_LEN + b"quic-datagram-bytes".len());
        assert_eq!(frame[0], MAGIC_WS_RELAY);
        assert_eq!(&frame[1..WS_RELAY_HEADER_LEN], &sid);
        assert_eq!(&frame[WS_RELAY_HEADER_LEN..], b"quic-datagram-bytes");

        for i in 0..WS_RELAY_MAX_QUEUED_FRAMES {
            assert!(sender.try_send_ws_relay(&sid, &[i as u8]));
        }
        assert!(
            !sender.try_send_ws_relay(&sid, b"overflow"),
            "WS relay queue must cap buffered frames to prevent TCP-over-TCP bufferbloat"
        );
    }

    #[test]
    fn physical_tcp_bypass_decision_and_fake_ip_filtering() {
        use super::{
            filter_physical_bypass_addrs, should_attempt_physical_tcp_bypass,
            sort_physical_bypass_addrs, PHYSICAL_BYPASS_TCP_TIMEOUT,
        };
        use std::net::SocketAddr;

        assert_eq!(PHYSICAL_BYPASS_TCP_TIMEOUT, std::time::Duration::from_secs(2));

        assert_eq!(
            should_attempt_physical_tcp_bypass("wss://hub.qlinkapp.top/ws", false, Some(12), false),
            Some(12)
        );
        assert_eq!(
            should_attempt_physical_tcp_bypass("wss://hub.qlinkapp.top/ws", true, Some(12), false),
            None,
            "explicit user proxy must disable physical NIC bypass"
        );
        assert_eq!(
            should_attempt_physical_tcp_bypass("wss://hub.qlinkapp.top/ws", false, Some(12), true),
            None,
            "overlay NIC policy must disable physical NIC bypass"
        );
        assert_eq!(
            should_attempt_physical_tcp_bypass("ws://127.0.0.1:9000/ws", false, Some(12), false),
            None,
            "loopback hub must never bind physical NIC"
        );
        assert_eq!(
            should_attempt_physical_tcp_bypass("wss://hub.qlinkapp.top/ws", false, None, false),
            None
        );

        let mixed: Vec<SocketAddr> = vec![
            "198.18.0.5:443".parse().unwrap(),
            "100.64.0.1:443".parse().unwrap(),
            "127.0.0.1:443".parse().unwrap(),
            "8.156.41.13:443".parse().unwrap(),
            "[2408:4000::1]:443".parse().unwrap(),
        ];
        let filtered = filter_physical_bypass_addrs(mixed);
        assert_eq!(
            filtered,
            vec![
                "8.156.41.13:443".parse::<SocketAddr>().unwrap(),
                "[2408:4000::1]:443".parse::<SocketAddr>().unwrap(),
            ]
        );

        let v6_first_orig: Vec<SocketAddr> = vec![
            "[2408:4000::1]:443".parse().unwrap(),
            "[2408:4000::2]:443".parse().unwrap(),
            "8.156.41.13:443".parse().unwrap(),
            "8.156.41.14:443".parse().unwrap(),
        ];
        let mut no_v6 = v6_first_orig.clone();
        sort_physical_bypass_addrs(&mut no_v6, false);
        assert_eq!(
            no_v6,
            vec![
                "8.156.41.13:443".parse::<SocketAddr>().unwrap(),
                "8.156.41.14:443".parse::<SocketAddr>().unwrap(),
                "[2408:4000::1]:443".parse::<SocketAddr>().unwrap(),
                "[2408:4000::2]:443".parse::<SocketAddr>().unwrap(),
            ]
        );
        let mut with_v6 = v6_first_orig.clone();
        sort_physical_bypass_addrs(&mut with_v6, true);
        assert_eq!(with_v6, v6_first_orig);
    }

    #[test]
    fn connect_request_pop_signing_and_tamper_rejection() {
        use super::{canonical_connect_request_message, sign_connect_request};
        use crate::identity::{verify_ed25519, DeviceIdentity};

        let viewer = DeviceIdentity::generate();
        let probe_key = [0x42u8; 32];
        let ts = 1_765_000_000u64;
        let raw_target = "842602123";
        let sig = sign_connect_request(&viewer, "sess-001", raw_target, ts, &probe_key);
        assert_eq!(sig.len(), 64);

        let canonical = canonical_connect_request_message(
            "sess-001",
            raw_target,
            &viewer.device_id,
            ts,
            &probe_key,
        );
        assert!(verify_ed25519(
            &viewer.public_key_bytes(),
            canonical.as_bytes(),
            &sig
        ));

        // Tampering target_device_id (e.g., resolved vs raw) or probe_key MUST fail verification
        let tampered_target = canonical_connect_request_message(
            "sess-001",
            "QL-HOST-1111",
            &viewer.device_id,
            ts,
            &probe_key,
        );
        assert!(!verify_ed25519(
            &viewer.public_key_bytes(),
            tampered_target.as_bytes(),
            &sig
        ));
    }
}
