//! Proxy-bypassing WebSocket signaling + optional E2EE QUIC WebSocket Relay Tunnel.
//!
//! Binary frames starting with `0x04` (`MAGIC_WS_RELAY`) carry `[0x04 | 16B session_id | quic_datagram]`,
//! which is mathematically disjoint from Protobuf `SignalEnvelope` wire tags (`0x0A..=0x3A`).

use anyhow::{anyhow, Result};
use futures_util::{SinkExt, StreamExt};
use prost::Message as _;
use qlink_proto::signaling::{Ping, Pong, SignalBody, SignalEnvelope};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
use tokio::sync::mpsc;
use tokio_tungstenite::tungstenite::Message;

const CONNECT_TIMEOUT: Duration = Duration::from_secs(10);
const HEARTBEAT_INTERVAL: Duration = Duration::from_secs(6);
const HEARTBEAT_TIMEOUT_MS: u64 = 24_000;
const WS_WRITE_TIMEOUT: Duration = Duration::from_secs(5);

pub const MAGIC_WS_RELAY: u8 = 0x04;
pub const WS_RELAY_HEADER_LEN: usize = 1 + 16;
const WS_OUT_CHANNEL_CAP: usize = 512;
/// Maximum queued unreliable WS-relay media frames before dropping excess frames to prevent
/// TCP-over-TCP bufferbloat (32 frames * ~1.2 KB ~= 38 KB, keeping WS relay latency < 80ms!).
const WS_RELAY_MAX_QUEUED_FRAMES: usize = 32;

#[derive(Clone)]
pub struct SignalSender {
    tx: mpsc::Sender<Vec<u8>>,
    out_cap: usize,
}

impl SignalSender {
    pub(crate) fn from_channel(tx: mpsc::Sender<Vec<u8>>) -> Self {
        let out_cap = tx.max_capacity();
        Self { tx, out_cap }
    }

    pub async fn send(&self, env: SignalEnvelope) -> Result<()> {
        self.tx
            .send(env.encode_to_vec())
            .await
            .map_err(|_| anyhow!("signaling channel closed"))
    }

    /// Non-blocking enqueue of an E2EE QUIC datagram over the signaling WebSocket relay tunnel.
    pub fn try_send_ws_relay(&self, session_id_16: &[u8; 16], payload: &[u8]) -> bool {
        let queued = self.out_cap.saturating_sub(self.tx.capacity());
        if queued >= WS_RELAY_MAX_QUEUED_FRAMES {
            return false;
        }
        let mut frame = Vec::with_capacity(WS_RELAY_HEADER_LEN + payload.len());
        frame.push(MAGIC_WS_RELAY);
        frame.extend_from_slice(session_id_16);
        frame.extend_from_slice(payload);
        self.tx.try_send(frame).is_ok()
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

pub async fn connect_signaling(
    ws_url: &str,
) -> Result<(SignalSender, mpsc::Receiver<SignalClientEvent>)> {
    let _ = rustls::crypto::ring::default_provider().install_default();
    let (ws_stream, _) = if let (Some(proxy), Some((thost, tport))) =
        (parse_proxy_env(ws_url), parse_ws_host_port(ws_url))
    {
        tokio::time::timeout(CONNECT_TIMEOUT, async {
            let tcp = open_proxied_tcp(&proxy, &thost, tport).await?;
            let (ws, resp) = tokio_tungstenite::client_async_tls(ws_url, tcp)
                .await
                .map_err(|e| anyhow!("proxied WS handshake failed: {e}"))?;
            Ok::<_, anyhow::Error>((ws, resp))
        })
        .await
        .map_err(|_| anyhow!("signaling proxy WS connect timeout"))??
    } else {
        tokio::time::timeout(
            CONNECT_TIMEOUT,
            tokio_tungstenite::connect_async_with_config(ws_url, None, true),
        )
            .await
            .map_err(|_| anyhow!("signaling WS connect timeout"))?
            .map_err(|e| anyhow!("signaling WS connect failed: {e}"))?
    };

    let (mut write, mut read) = ws_stream.split();
    let (tx_out, mut rx_out) = mpsc::channel::<Vec<u8>>(WS_OUT_CHANNEL_CAP);
    let (tx_evt, rx_evt) = mpsc::channel::<SignalClientEvent>(512);

    let started = Instant::now();
    let last_rx_ms = Arc::new(AtomicU64::new(0));
    let done = Arc::new(AtomicBool::new(false));

    // Writer task + periodic Ping (MissedTickBehavior::Skip prevents post-sleep burst kicks!)
    let wr_done = done.clone();
    let tx_evt_write = tx_evt.clone();
    let writer = tokio::spawn(async move {
        let mut ping_tick = tokio::time::interval(HEARTBEAT_INTERVAL);
        ping_tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        loop {
            tokio::select! {
                _ = ping_tick.tick() => {
                    let ts_ms = SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default().as_millis() as u64;
                    let env = SignalEnvelope::wrap(SignalBody::Ping(Ping { ts_ms }));
                    let bytes = env.encode_to_vec();
                    match tokio::time::timeout(WS_WRITE_TIMEOUT, write.send(Message::Binary(bytes.into()))).await {
                        Ok(Ok(())) => {}
                        Ok(Err(e)) => {
                            tracing::warn!(error = %e, "signaling WS ping write error");
                            break;
                        }
                        Err(_) => {
                            tracing::warn!("signaling WS ping write timed out");
                            break;
                        }
                    }
                }
                msg = rx_out.recv() => {
                    let Some(bytes) = msg else { break };
                    match tokio::time::timeout(WS_WRITE_TIMEOUT, write.send(Message::Binary(bytes.into()))).await {
                        Ok(Ok(())) => {}
                        Ok(Err(e)) => {
                            tracing::warn!(error = %e, "signaling WS write error");
                            break;
                        }
                        Err(_) => {
                            tracing::warn!("signaling WS write timed out");
                            break;
                        }
                    }
                }
            }
        }
        // Never die silently while reader is still alive: signal watchdog to tear down immediately.
        if !wr_done.swap(true, Ordering::AcqRel) {
            let _ = tx_evt_write.send(SignalClientEvent::Disconnected).await;
        }
    });
    let writer_abort = writer.abort_handle();
    let wd_writer_abort = writer_abort.clone();

    // Reader task
    let rx_last = last_rx_ms.clone();
    let rx_done = done.clone();
    let tx_evt_read = tx_evt.clone();
    let tx_pong = tx_out.clone();
    let reader = tokio::spawn(async move {
        while let Some(frame) = read.next().await {
            if tx_evt_read.is_closed() || rx_done.load(Ordering::Acquire) {
                break;
            }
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
                                let _ = tx_pong.try_send(
                                    SignalEnvelope::wrap(SignalBody::Pong(Pong { ts_ms: p.ts_ms }))
                                        .encode_to_vec(),
                                );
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
                Ok(Message::Pong(_)) => {
                    rx_last.store(started.elapsed().as_millis() as u64, Ordering::Relaxed);
                }
                Ok(Message::Ping(_)) => {
                    // Do NOT feed the half-open watchdog on incoming RFC-6455 Ping alone;
                    // only bidirectional Pong / application Binary traffic proves the writer works.
                }
                Ok(Message::Close(frame)) => {
                    tracing::warn!(?frame, "signaling WS closed by peer");
                    break;
                }
                Err(e) => {
                    tracing::warn!(error = %e, "signaling WS read error");
                    break;
                }
                _ => {}
            }
        }
        writer_abort.abort();
        if !rx_done.swap(true, Ordering::AcqRel) {
            let _ = tx_evt_read.send(SignalClientEvent::Disconnected).await;
        }
    });
    let reader_abort = reader.abort_handle();

    // Independent Half-Open TCP Watchdog
    let wd_evt = tx_evt.clone();
    tokio::spawn(async move {
        let mut tick = tokio::time::interval(Duration::from_secs(1));
        tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        loop {
            tick.tick().await;
            if done.load(Ordering::Acquire) || wd_evt.is_closed() {
                // M-06: Caller dropped SignalSender/Receiver or writer/reader exited; abort both WS tasks immediately.
                reader_abort.abort();
                wd_writer_abort.abort();
                return;
            }
            let idle_ms = (started.elapsed().as_millis() as u64)
                .saturating_sub(last_rx_ms.load(Ordering::Relaxed));
            if idle_ms > HEARTBEAT_TIMEOUT_MS {
                tracing::warn!(idle_ms, "signaling watchdog: half-open socket detected");
                reader_abort.abort();
                wd_writer_abort.abort();
                if !done.swap(true, Ordering::AcqRel) {
                    let _ = wd_evt.send(SignalClientEvent::Disconnected).await;
                }
                return;
            }
        }
    });

    Ok((
        SignalSender {
            tx: tx_out,
            out_cap: WS_OUT_CHANNEL_CAP,
        },
        rx_evt,
    ))
}

#[cfg(test)]
mod tests {
    use super::{parse_proxy_url_str, parse_ws_host_port};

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
}
