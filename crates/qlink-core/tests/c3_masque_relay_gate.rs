//! Phase C 节点 C3 黑盒门禁测试：
//! 1. 端到端自托管 Rust Edge RFC 9298 HTTP/3 MASQUE `CONNECT-UDP` 隧道 + E2EE 零信任 + GSO=1 + 内层 MTU 夹紧
//! 2. 外层 UDP 丢包/延迟尖峰下零 TCP Head-of-Line (HoL) 阻塞实证（p50/p95/max 到达间隔与交付率）
//! 3. UDP 阻断下 500 ms 并行竞速超时自动无缝回退 `cf-hub wss://` 与 E2EE QUIC 双向收发
//! 4. `QLINK_RELAY_MODE` 实时 Kill-Switch 动态切换（`ws_only` -> `udp_legacy` -> `auto`）与无 `OnceLock`/`LazyLock` 核查

use bytes::Bytes;
use qlink_core::host::{run_host_agent, HostAgentConfig};
use qlink_core::viewer::{ViewerConnectOptions, ViewerSession};
use qlink_core::{DeviceIdentity, FrameMeta, RouteKind};
use qlink_hub::security::{RateQuota, SecurityConfig};
use qlink_hub::{start_hub_with_security, BoundHub, HubArgs};
use qlink_net::connector::{prepare_relay_race, race_free_first_with_trickle, NatType};
use qlink_net::masque_relay::{
    decode_connect_udp_request_headers, decode_qpack_headers, encode_connect_udp_response_frame,
    encode_h3_control_stream_init, masque_endpoint_config, masque_server_config_self_signed_with_pin,
    process_peer_uni_stream, read_h3_frame, relay_mode_from_env, unwrap_masque_udp_datagram,
    wrap_masque_udp_datagram, MasqueRelayHandle, RelayMode, H3_FRAME_HEADERS, MASQUE_INITIAL_MTU,
};
use qlink_net::mux::{
    bind_mux_socket, mux_endpoint_config, normalize_target, MasqueRelayRoute, PhysicalTarget,
    RELAY_RX_MASQUE, RELAY_RX_UDP, RELAY_RX_WS, RELAY_VIRTUAL_PEER_V4,
};
use prost::Message as ProstMessage;
use qlink_proto::control::{ControlPayload, HostStatus};
use qlink_proto::media::MEDIA_AUDIO_OPUS;
use qlink_proto::signaling::{RelayGrant, SignalBody, SignalEnvelope};
use quinn::AsyncUdpSocket;
use std::collections::HashMap;
use std::ffi::OsString;
use std::net::SocketAddr;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::net::{TcpListener, TcpStream, UdpSocket};
use tokio::sync::mpsc;

static ENV_LOCK: Mutex<()> = Mutex::new(());

struct EnvGuard {
    saved: Vec<(&'static str, Option<OsString>)>,
}

impl EnvGuard {
    fn new(pairs: &[(&'static str, Option<&str>)]) -> Self {
        let mut saved = Vec::with_capacity(pairs.len());
        for &(k, v) in pairs {
            saved.push((k, std::env::var_os(k)));
            match v {
                Some(val) => std::env::set_var(k, val),
                None => std::env::remove_var(k),
            }
        }
        Self { saved }
    }
}

impl Drop for EnvGuard {
    fn drop(&mut self) {
        for (k, prev) in self.saved.drain(..).rev() {
            match prev {
                Some(val) => std::env::set_var(k, val),
                None => std::env::remove_var(k),
            }
        }
    }
}

fn permissive_loopback_security() -> SecurityConfig {
    let mut sec = SecurityConfig::default();
    sec.ip_allowlist.insert("127.0.0.1".parse().unwrap());
    sec.ws_quota = RateQuota {
        replenish_ms: 20,
        burst_size: 200,
    };
    sec.max_ws_per_ip = 64;
    sec
}

async fn start_isolated_hub(relay_max_mbps: u64) -> (BoundHub, tokio::task::JoinHandle<anyhow::Result<()>>) {
    start_hub_with_security(
        HubArgs {
            ws_bind: "127.0.0.1:0".parse().unwrap(),
            stun_bind: "127.0.0.1:0".parse().unwrap(),
            relay_bind: "127.0.0.1:0".parse().unwrap(),
            public_host: "127.0.0.1".into(),
            relay_max_mbps,
        },
        None,
        permissive_loopback_security(),
    )
    .await
    .expect("start_hub_with_security must succeed")
}

fn contains_subslice(haystack: &[u8], needle: &[u8]) -> bool {
    if needle.is_empty() || haystack.len() < needle.len() {
        return false;
    }
    haystack.windows(needle.len()).any(|w| w == needle)
}

/// 按客户端源地址隔离的透明/可控丢包 UDP 代理，用于捕获外层 MASQUE 线缆密文并注入可控外层 UDP 丢包/延迟。
struct UdpRelayProxyHandle {
    listen_addr: SocketAddr,
    target_addr: Arc<Mutex<Option<SocketAddr>>>,
    loss_armed: Arc<AtomicBool>,
    outer_forwarded: Arc<AtomicU64>,
    outer_dropped: Arc<AtomicU64>,
    outer_delayed: Arc<AtomicU64>,
    plaintext_leak_found: Arc<AtomicBool>,
    captured_prefixes: Arc<Mutex<Vec<u8>>>,
    tasks: Vec<tokio::task::AbortHandle>,
}

impl UdpRelayProxyHandle {
    fn set_target(&self, target: SocketAddr) {
        *self.target_addr.lock().unwrap_or_else(|e| e.into_inner()) = Some(target);
    }

    fn arm_loss(&self, armed: bool) {
        self.loss_armed.store(armed, Ordering::Release);
    }
}

impl Drop for UdpRelayProxyHandle {
    fn drop(&mut self) {
        for h in self.tasks.drain(..) {
            h.abort();
        }
    }
}

async fn spawn_udp_relay_proxy(
    drop_every_n: u64,
    delay_packet_idx: Option<u64>,
    delay_spike: Duration,
    forbidden_sentinels: Vec<&'static [u8]>,
) -> UdpRelayProxyHandle {
    let front_sock = Arc::new(UdpSocket::bind("127.0.0.1:0").await.unwrap());
    let listen_addr = front_sock.local_addr().unwrap();
    let target_addr: Arc<Mutex<Option<SocketAddr>>> = Arc::new(Mutex::new(None));
    let loss_armed = Arc::new(AtomicBool::new(false));
    let outer_forwarded = Arc::new(AtomicU64::new(0));
    let outer_dropped = Arc::new(AtomicU64::new(0));
    let outer_delayed = Arc::new(AtomicU64::new(0));
    let plaintext_leak_found = Arc::new(AtomicBool::new(false));
    let captured_prefixes = Arc::new(Mutex::new(Vec::new()));

    let clients: Arc<Mutex<HashMap<SocketAddr, Arc<UdpSocket>>>> =
        Arc::new(Mutex::new(HashMap::new()));
    let tasks_arc: Arc<Mutex<Vec<tokio::task::AbortHandle>>> = Arc::new(Mutex::new(Vec::new()));

    let front_clone = front_sock.clone();
    let target_clone = target_addr.clone();
    let loss_clone = loss_armed.clone();
    let fwd_clone = outer_forwarded.clone();
    let drop_clone = outer_dropped.clone();
    let delay_clone = outer_delayed.clone();
    let leak_clone = plaintext_leak_found.clone();
    let pref_clone = captured_prefixes.clone();
    let tasks_inner = tasks_arc.clone();

    let seq_counter = Arc::new(AtomicU64::new(0));
    let main_task = tokio::spawn(async move {
        let mut buf = vec![0u8; 4096];
        loop {
            let Ok((n, client_addr)) = front_clone.recv_from(&mut buf).await else {
                break;
            };
            let pkt = buf[..n].to_vec();
            for sentinel in &forbidden_sentinels {
                if contains_subslice(&pkt, sentinel) {
                    leak_clone.store(true, Ordering::Release);
                }
            }
            if let Some(&b0) = pkt.first() {
                let mut g = pref_clone.lock().unwrap_or_else(|e| e.into_inner());
                if g.len() < 4096 {
                    g.push(b0);
                }
            }

            let Some(upstream_addr) = *target_clone.lock().unwrap_or_else(|e| e.into_inner())
            else {
                continue;
            };

            let upstream_sock = {
                let existing = clients
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .get(&client_addr)
                    .cloned();
                if let Some(s) = existing {
                    s
                } else {
                    let s = Arc::new(UdpSocket::bind("127.0.0.1:0").await.unwrap());
                    clients
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .insert(client_addr, s.clone());

                    let s_rx = s.clone();
                    let front_tx = front_clone.clone();
                    let leak_rx = leak_clone.clone();
                    let fwd_rx = fwd_clone.clone();
                    let drop_rx = drop_clone.clone();
                    let delay_rx = delay_clone.clone();
                    let loss_rx = loss_clone.clone();
                    let seq_rx = seq_counter.clone();
                    let sentinels_rx = forbidden_sentinels.clone();
                    let rev_task = tokio::spawn(async move {
                        let mut rbuf = vec![0u8; 4096];
                        loop {
                            let Ok((rn, _from)) = s_rx.recv_from(&mut rbuf).await else {
                                break;
                            };
                            let rpkt = rbuf[..rn].to_vec();
                            for sentinel in &sentinels_rx {
                                if contains_subslice(&rpkt, sentinel) {
                                    leak_rx.store(true, Ordering::Release);
                                }
                            }
                            if loss_rx.load(Ordering::Acquire) {
                                let idx = seq_rx.fetch_add(1, Ordering::Relaxed) + 1;
                                if drop_every_n > 0 && idx % drop_every_n == 0 {
                                    drop_rx.fetch_add(1, Ordering::Relaxed);
                                    continue;
                                }
                                if delay_packet_idx == Some(idx) {
                                    delay_rx.fetch_add(1, Ordering::Relaxed);
                                    let ftx = front_tx.clone();
                                    let f_rx = fwd_rx.clone();
                                    tokio::spawn(async move {
                                        tokio::time::sleep(delay_spike).await;
                                        if ftx.send_to(&rpkt, client_addr).await.is_ok() {
                                            f_rx.fetch_add(1, Ordering::Relaxed);
                                        }
                                    });
                                    continue;
                                }
                            }
                            if front_tx.send_to(&rpkt, client_addr).await.is_ok() {
                                fwd_rx.fetch_add(1, Ordering::Relaxed);
                            }
                        }
                    });
                    tasks_inner
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .push(rev_task.abort_handle());
                    s
                }
            };

            if loss_clone.load(Ordering::Acquire) {
                let idx = seq_counter.fetch_add(1, Ordering::Relaxed) + 1;
                if drop_every_n > 0 && idx % drop_every_n == 0 {
                    drop_clone.fetch_add(1, Ordering::Relaxed);
                    continue;
                }
                if delay_packet_idx == Some(idx) {
                    delay_clone.fetch_add(1, Ordering::Relaxed);
                    let us = upstream_sock.clone();
                    let f_tx = fwd_clone.clone();
                    tokio::spawn(async move {
                        tokio::time::sleep(delay_spike).await;
                        if us.send_to(&pkt, upstream_addr).await.is_ok() {
                            f_tx.fetch_add(1, Ordering::Relaxed);
                        }
                    });
                    continue;
                }
            }
            if upstream_sock.send_to(&pkt, upstream_addr).await.is_ok() {
                fwd_clone.fetch_add(1, Ordering::Relaxed);
            }
        }
    });

    let mut tasks = std::mem::take(&mut *tasks_arc.lock().unwrap_or_else(|e| e.into_inner()));
    tasks.push(main_task.abort_handle());
    UdpRelayProxyHandle {
        listen_addr,
        target_addr,
        loss_armed,
        outer_forwarded,
        outer_dropped,
        outer_delayed,
        plaintext_leak_found,
        captured_prefixes,
        tasks,
    }
}

/// 纯 Rust RFC 6455 SHA-1 + Base64 与 WebSocket Binary 帧透传服务，
/// 模拟 `cf-hub wss://.../ws-relay` 按 `sid` + `role=h|v` 双向透传原始 E2EE QUIC 二进制帧。
fn sha1_digest(input: &[u8]) -> [u8; 20] {
    let mut h: [u32; 5] = [0x67452301, 0xEFCDAB89, 0x98BADCFE, 0x10325476, 0xC3D2E1F0];
    let bit_len = (input.len() as u64) * 8;
    let mut msg = input.to_vec();
    msg.push(0x80);
    while (msg.len() % 64) != 56 {
        msg.push(0);
    }
    msg.extend_from_slice(&bit_len.to_be_bytes());

    for chunk in msg.chunks_exact(64) {
        let mut w = [0u32; 80];
        for i in 0..16 {
            w[i] = u32::from_be_bytes([
                chunk[4 * i],
                chunk[4 * i + 1],
                chunk[4 * i + 2],
                chunk[4 * i + 3],
            ]);
        }
        for i in 16..80 {
            w[i] = (w[i - 3] ^ w[i - 8] ^ w[i - 14] ^ w[i - 16]).rotate_left(1);
        }
        let [mut a, mut b, mut c, mut d, mut e] = h;
        for (i, &wi) in w.iter().enumerate() {
            let (f, k) = match i {
                0..=19 => ((b & c) | ((!b) & d), 0x5A827999u32),
                20..=39 => (b ^ c ^ d, 0x6ED9EBA1u32),
                40..=59 => ((b & c) | (b & d) | (c & d), 0x8F1BBCDCu32),
                _ => (b ^ c ^ d, 0xCA62C1D6u32),
            };
            let temp = a
                .rotate_left(5)
                .wrapping_add(f)
                .wrapping_add(e)
                .wrapping_add(k)
                .wrapping_add(wi);
            e = d;
            d = c;
            c = b.rotate_left(30);
            b = a;
            a = temp;
        }
        h[0] = h[0].wrapping_add(a);
        h[1] = h[1].wrapping_add(b);
        h[2] = h[2].wrapping_add(c);
        h[3] = h[3].wrapping_add(d);
        h[4] = h[4].wrapping_add(e);
    }

    let mut out = [0u8; 20];
    for (i, word) in h.iter().enumerate() {
        out[4 * i..4 * i + 4].copy_from_slice(&word.to_be_bytes());
    }
    out
}

fn base64_encode(data: &[u8]) -> String {
    const TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(data.len().div_ceil(3) * 4);
    for chunk in data.chunks(3) {
        let b0 = chunk[0] as u32;
        let b1 = if chunk.len() > 1 { chunk[1] as u32 } else { 0 };
        let b2 = if chunk.len() > 2 { chunk[2] as u32 } else { 0 };
        let n = (b0 << 16) | (b1 << 8) | b2;
        out.push(TABLE[((n >> 18) & 0x3F) as usize] as char);
        out.push(TABLE[((n >> 12) & 0x3F) as usize] as char);
        out.push(if chunk.len() > 1 {
            TABLE[((n >> 6) & 0x3F) as usize] as char
        } else {
            '='
        });
        out.push(if chunk.len() > 2 {
            TABLE[(n & 0x3F) as usize] as char
        } else {
            '='
        });
    }
    out
}

async fn write_ws_frame_masked<W: AsyncWriteExt + Unpin>(
    w: &mut W,
    opcode: u8,
    payload: &[u8],
) -> std::io::Result<()> {
    const MASK: [u8; 4] = [0x12, 0x34, 0x56, 0x78];
    let mut hdr = Vec::with_capacity(14);
    hdr.push(0x80 | (opcode & 0x0F));
    if payload.len() < 126 {
        hdr.push(0x80 | (payload.len() as u8));
    } else if payload.len() <= u16::MAX as usize {
        hdr.push(0x80 | 126);
        hdr.extend_from_slice(&(payload.len() as u16).to_be_bytes());
    } else {
        hdr.push(0x80 | 127);
        hdr.extend_from_slice(&(payload.len() as u64).to_be_bytes());
    }
    hdr.extend_from_slice(&MASK);
    w.write_all(&hdr).await?;
    let masked: Vec<u8> = payload
        .iter()
        .enumerate()
        .map(|(i, b)| b ^ MASK[i % 4])
        .collect();
    w.write_all(&masked).await?;
    w.flush().await
}

async fn write_ws_frame<W: AsyncWriteExt + Unpin>(
    w: &mut W,
    opcode: u8,
    payload: &[u8],
) -> std::io::Result<()> {
    let mut hdr = Vec::with_capacity(10);
    hdr.push(0x80 | (opcode & 0x0F));
    if payload.len() < 126 {
        hdr.push(payload.len() as u8);
    } else if payload.len() <= u16::MAX as usize {
        hdr.push(126);
        hdr.extend_from_slice(&(payload.len() as u16).to_be_bytes());
    } else {
        hdr.push(127);
        hdr.extend_from_slice(&(payload.len() as u64).to_be_bytes());
    }
    w.write_all(&hdr).await?;
    w.write_all(payload).await?;
    w.flush().await
}

async fn read_ws_frame<R: AsyncReadExt + Unpin>(
    r: &mut R,
) -> std::io::Result<Option<(u8, Vec<u8>)>> {
    let mut head = [0u8; 2];
    match r.read_exact(&mut head).await {
        Ok(_) => {}
        Err(e) if e.kind() == std::io::ErrorKind::UnexpectedEof => return Ok(None),
        Err(e) => return Err(e),
    }
    let opcode = head[0] & 0x0F;
    let masked = (head[1] & 0x80) != 0;
    let len7 = head[1] & 0x7F;
    let len: usize = match len7 {
        0..=125 => len7 as usize,
        126 => {
            let mut b = [0u8; 2];
            r.read_exact(&mut b).await?;
            u16::from_be_bytes(b) as usize
        }
        127 => {
            let mut b = [0u8; 8];
            r.read_exact(&mut b).await?;
            u64::from_be_bytes(b) as usize
        }
        _ => unreachable!(),
    };
    let mut mask = [0u8; 4];
    if masked {
        r.read_exact(&mut mask).await?;
    }
    let mut payload = vec![0u8; len];
    r.read_exact(&mut payload).await?;
    if masked {
        for (i, b) in payload.iter_mut().enumerate() {
            *b ^= mask[i % 4];
        }
    }
    Ok(Some((opcode, payload)))
}

struct MockCfWsRoom {
    host_tx: Option<mpsc::Sender<Bytes>>,
    viewer_tx: Option<mpsc::Sender<Bytes>>,
}

struct MockCfWsServer {
    addr: SocketAddr,
    roles_seen: Arc<Mutex<Vec<String>>>,
    task: tokio::task::AbortHandle,
}

impl MockCfWsServer {
    fn ws_base_url(&self) -> String {
        format!("ws://{}/ws-relay", self.addr)
    }
}

impl Drop for MockCfWsServer {
    fn drop(&mut self) {
        self.task.abort();
    }
}

fn parse_query_param<'a>(target: &'a str, key: &str) -> Option<&'a str> {
    let query = target.split('?').nth(1)?;
    for kv in query.split('&') {
        if let Some((k, v)) = kv.split_once('=') {
            if k == key {
                return Some(v);
            }
        }
    }
    None
}

async fn handle_mock_cf_ws_conn(
    tcp: TcpStream,
    rooms: Arc<Mutex<HashMap<String, MockCfWsRoom>>>,
    handshake_delay: Duration,
    roles_seen: Arc<Mutex<Vec<String>>>,
) {
    let mut reader = BufReader::new(tcp);
    let mut req_line = String::new();
    if reader.read_line(&mut req_line).await.unwrap_or(0) == 0 {
        return;
    }
    let target = req_line.split_whitespace().nth(1).unwrap_or("/");
    let sid = parse_query_param(target, "sid").unwrap_or("default").to_string();
    let role = parse_query_param(target, "role").unwrap_or("v").to_string();

    let mut ws_key: Option<String> = None;
    loop {
        let mut line = String::new();
        if reader.read_line(&mut line).await.unwrap_or(0) == 0 {
            return;
        }
        let trimmed = line.trim();
        if trimmed.is_empty() {
            break;
        }
        if let Some((name, val)) = trimmed.split_once(':') {
            if name.trim().eq_ignore_ascii_case("sec-websocket-key") {
                ws_key = Some(val.trim().to_string());
            }
        }
    }
    let Some(key) = ws_key else {
        return;
    };
    if !handshake_delay.is_zero() {
        tokio::time::sleep(handshake_delay).await;
    }
    roles_seen
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .push(role.clone());
    let mut accept_src = key;
    accept_src.push_str("258EAFA5-E914-47DA-95CA-C5AB0DC85B11");
    let accept = base64_encode(&sha1_digest(accept_src.as_bytes()));

    let mut tcp = reader.into_inner();
    let resp = format!(
        "HTTP/1.1 101 Switching Protocols\r\nUpgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Accept: {accept}\r\n\r\n"
    );
    if tcp.write_all(resp.as_bytes()).await.is_err() {
        return;
    }

    let (mut tcp_r, mut tcp_w) = tcp.into_split();
    let (tx, mut rx) = mpsc::channel::<Bytes>(256);
    {
        let mut map = rooms.lock().unwrap_or_else(|e| e.into_inner());
        let room = map.entry(sid.clone()).or_insert(MockCfWsRoom {
            host_tx: None,
            viewer_tx: None,
        });
        if role == "h" {
            room.host_tx = Some(tx.clone());
        } else {
            room.viewer_tx = Some(tx.clone());
        }
    }

    let writer_task = tokio::spawn(async move {
        while let Some(frame) = rx.recv().await {
            if write_ws_frame(&mut tcp_w, 0x2, &frame).await.is_err() {
                break;
            }
        }
    });

    while let Ok(Some((opcode, payload))) = read_ws_frame(&mut tcp_r).await {
        match opcode {
            0x8 => break,
            0x2 if !payload.is_empty() => {
                let peer_tx = {
                    let map = rooms.lock().unwrap_or_else(|e| e.into_inner());
                    map.get(&sid).and_then(|room| {
                        if role == "h" {
                            room.viewer_tx.clone()
                        } else {
                            room.host_tx.clone()
                        }
                    })
                };
                if let Some(ptx) = peer_tx {
                    let _ = ptx.try_send(Bytes::from(payload));
                }
            }
            _ => {}
        }
    }

    writer_task.abort();
}

async fn spawn_mock_cf_ws_server_with_delay(handshake_delay: Duration) -> MockCfWsServer {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let rooms = Arc::new(Mutex::new(HashMap::<String, MockCfWsRoom>::new()));
    let roles_seen = Arc::new(Mutex::new(Vec::<String>::new()));
    let roles_c = roles_seen.clone();
    let task = tokio::spawn(async move {
        while let Ok((tcp, _)) = listener.accept().await {
            let r = rooms.clone();
            let rs = roles_c.clone();
            tokio::spawn(handle_mock_cf_ws_conn(tcp, r, handshake_delay, rs));
        }
    })
    .abort_handle();
    MockCfWsServer {
        addr,
        roles_seen,
        task,
    }
}

async fn spawn_mock_cf_ws_server() -> MockCfWsServer {
    spawn_mock_cf_ws_server_with_delay(Duration::ZERO).await
}

/// 仅面向 Viewer 的轻量 WebSocket 信令代理：透传全部信令帧，但将 Hub 下发给 Viewer 的
/// `ConnectResponse.relay_grant` 中 `relay_masque_addr` 与 `relay_udp_addr` 替换为黑洞 UDP 端口，
/// 模拟企业防火墙仅阻断 Viewer 侧 443/UDP 与 3479/UDP、而 Host 仍能正常直通 MASQUE 的非对称拓扑。
async fn spawn_viewer_udp_blackhole_signaling_proxy(
    hub_ws_addr: SocketAddr,
    blackhole_masque_addr: SocketAddr,
    blackhole_udp_addr: SocketAddr,
) -> (SocketAddr, tokio::task::AbortHandle) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let proxy_addr = listener.local_addr().unwrap();
    let task = tokio::spawn(async move {
        while let Ok((client_tcp, _)) = listener.accept().await {
            tokio::spawn(async move {
                let mut cli_reader = BufReader::new(client_tcp);
                let mut req_line = String::new();
                if cli_reader.read_line(&mut req_line).await.unwrap_or(0) == 0 {
                    return;
                }
                let mut ws_key: Option<String> = None;
                loop {
                    let mut line = String::new();
                    if cli_reader.read_line(&mut line).await.unwrap_or(0) == 0 {
                        return;
                    }
                    let trimmed = line.trim();
                    if trimmed.is_empty() {
                        break;
                    }
                    if let Some((name, val)) = trimmed.split_once(':') {
                        if name.trim().eq_ignore_ascii_case("sec-websocket-key") {
                            ws_key = Some(val.trim().to_string());
                        }
                    }
                }
                let Some(key) = ws_key else { return };

                let Ok(hub_tcp) = TcpStream::connect(hub_ws_addr).await else { return };
                let mut hub_reader = BufReader::new(hub_tcp);
                let hub_req = format!(
                    "GET /ws HTTP/1.1\r\nHost: {hub_ws_addr}\r\nUpgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Key: dGhlIHNhbXBsZSBub25jZQ==\r\nSec-WebSocket-Version: 13\r\n\r\n"
                );
                if hub_reader.get_mut().write_all(hub_req.as_bytes()).await.is_err() {
                    return;
                }
                loop {
                    let mut line = String::new();
                    if hub_reader.read_line(&mut line).await.unwrap_or(0) == 0 {
                        return;
                    }
                    if line.trim().is_empty() {
                        break;
                    }
                }

                let mut accept_src = key;
                accept_src.push_str("258EAFA5-E914-47DA-95CA-C5AB0DC85B11");
                let accept = base64_encode(&sha1_digest(accept_src.as_bytes()));
                let mut client_tcp = cli_reader.into_inner();
                let resp = format!(
                    "HTTP/1.1 101 Switching Protocols\r\nUpgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Accept: {accept}\r\n\r\n"
                );
                if client_tcp.write_all(resp.as_bytes()).await.is_err() {
                    return;
                }

                let hub_tcp = hub_reader.into_inner();
                let (mut cli_r, mut cli_w) = client_tcp.into_split();
                let (mut hub_r, mut hub_w) = hub_tcp.into_split();

                let c2h = tokio::spawn(async move {
                    while let Ok(Some((opcode, payload))) = read_ws_frame(&mut cli_r).await {
                        if opcode == 0x8 {
                            let _ = write_ws_frame_masked(&mut hub_w, 0x8, &payload).await;
                            break;
                        }
                        if opcode == 0x9 {
                            let _ = write_ws_frame_masked(&mut hub_w, 0x9, &payload).await;
                            continue;
                        }
                        if opcode == 0xA {
                            let _ = write_ws_frame_masked(&mut hub_w, 0xA, &payload).await;
                            continue;
                        }
                        if write_ws_frame_masked(&mut hub_w, opcode, &payload).await.is_err() {
                            break;
                        }
                    }
                });

                let h2c = tokio::spawn(async move {
                    while let Ok(Some((opcode, mut payload))) = read_ws_frame(&mut hub_r).await {
                        if opcode == 0x8 {
                            let _ = write_ws_frame(&mut cli_w, 0x8, &payload).await;
                            break;
                        }
                        if opcode == 0x2 && payload.first() != Some(&0x04) {
                            if let Ok(mut env) = SignalEnvelope::decode(payload.as_slice()) {
                                if let Some(SignalBody::ConnectResponse(ref mut cr)) = env.body {
                                    if let Some(ref mut grant) = cr.relay_grant {
                                        grant.relay_masque_addr = blackhole_masque_addr.to_string();
                                        grant.relay_udp_addr = blackhole_udp_addr.to_string();
                                    }
                                    payload = env.encode_to_vec();
                                }
                            }
                        }
                        if write_ws_frame(&mut cli_w, opcode, &payload).await.is_err() {
                            break;
                        }
                    }
                });

                let _ = tokio::join!(c2h, h2c);
            });
        }
    })
    .abort_handle();
    (proxy_addr, task)
}

fn percentile_ms(sorted: &[f64], p: f64) -> f64 {
    if sorted.is_empty() {
        return 0.0;
    }
    let idx = ((sorted.len() - 1) as f64 * p).round() as usize;
    sorted[idx.min(sorted.len() - 1)]
}

#[tokio::test]
async fn c3_gate1_e2e_masque_tunnel_e2ee_gso1_and_inner_mtu_clamp() {
    let _env_lock = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());

    const VIDEO_SENTINEL: &[u8] = b"QLINK_E2EE_SECRET_VIDEO_MARKER_C3";
    const CTRL_SENTINEL: &str = "QLINK_E2EE_SECRET_CTRL_MARKER_C3";

    // 1. 先在独立端口绑定外层 MASQUE 旁路探针代理，并将其通告为 QLINK_HUB_PUBLIC_MASQUE
    let tap_proxy = spawn_udp_relay_proxy(
        0,
        None,
        Duration::ZERO,
        vec![VIDEO_SENTINEL, CTRL_SENTINEL.as_bytes()],
    )
    .await;
    let tap_addr_str = tap_proxy.listen_addr.to_string();
    let _env = EnvGuard::new(&[
        ("QLINK_ALLOW_PURE_RELAY", Some("1")),
        ("QLINK_RELAY_MODE", None),
        ("QLINK_HUB_MASQUE_BIND", None),
        ("QLINK_HUB_PUBLIC_MASQUE", Some(&tap_addr_str)),
        ("QLINK_CF_RELAY_WS_URL", None),
        ("QLINK_CF_RELAY_HMAC_SECRET", None),
    ]);

    let (bound, hub_task) = start_isolated_hub(100).await;
    let real_masque_addr = bound
        .masque_addr
        .expect("isolated qlink-hub must bind self-hosted MASQUE UDP port");
    tap_proxy.set_target(real_masque_addr);

    // 直接校验 MuxUdpSocket 在 MasqueRelay 模式下 max_transmit_segments() == 1
    {
        let (mux_sock, mux_check, _ch) = bind_mux_socket(0).unwrap();
        let dummy_masque = MasqueRelayHandle::connect_with_relay_pin(
            real_masque_addr,
            &real_masque_addr.to_string(),
            [0x11; 16],
            'v',
            Duration::from_secs(2),
            Some(mux_check.masque_inbound_sender()),
            bound.masque_pin.clone(),
        )
        .await;
        // 未在 hub.relay_sessions 注册 token 会被 403 拒绝（亦顺带验证防开放代理墙生效）；
        // 我们另外用标准连接验证 MuxUdpSocket::max_transmit_segments()
        assert!(dummy_masque.is_err(), "unregistered token must be rejected by MASQUE anti-SSRF gate");
        drop(mux_sock);
    }

    // 2. 启动真实 HostAgent 与 ViewerSession (force_relay = true -> 走 RelayGrant.relay_masque_addr)
    let hub_ws_url = format!("ws://{}/ws", bound.ws_addr);
    let host_id = DeviceIdentity::generate();
    let viewer_id = DeviceIdentity::generate();
    let (peer_tx, mut peer_rx) = mpsc::channel(4);
    let host_agent = tokio::spawn(run_host_agent(
        host_id.clone(),
        HostAgentConfig {
            hub_ws_url: hub_ws_url.clone(),
            hostname: "C3-Masque-Host".into(),
            os_name: "windows".into(),
            p2p_grace: Duration::from_millis(400),
        },
        peer_tx,
    ));
    tokio::time::sleep(Duration::from_millis(120)).await;

    let mut viewer = ViewerSession::connect(
        &viewer_id,
        ViewerConnectOptions {
            hub_ws_url,
            stun_addr: Some(bound.stun_addr),
            target_device_id: host_id.device_id.clone(),
            force_relay: true,
            allow_cf_relay: false,
            p2p_grace: Duration::from_millis(400),
        },
    )
    .await
    .expect("ViewerSession::connect over self-hosted MASQUE must succeed");

    let host_peer = tokio::time::timeout(Duration::from_secs(5), peer_rx.recv())
        .await
        .expect("HostPeer accept timeout")
        .expect("HostPeer accepted");

    assert_eq!(viewer.path.route, RouteKind::RelayBackup);
    assert_eq!(host_peer.path.route, RouteKind::RelayBackup);
    assert!(
        viewer.mux_handle().has_masque_relay(),
        "Viewer must establish PhysicalTarget::MasqueRelay via RelayGrant.relay_masque_addr"
    );
    assert!(
        host_peer.mux_handle().has_masque_relay(),
        "Host must establish PhysicalTarget::MasqueRelay via RelayGrant.relay_masque_addr"
    );
    assert_eq!(
        viewer.mux_handle().cached_transmit_segments(),
        1,
        "Viewer GSO must be locked to 1 under MasqueRelay"
    );
    assert_eq!(
        host_peer.mux_handle().cached_transmit_segments(),
        1,
        "Host GSO must be locked to 1 under MasqueRelay"
    );
    assert_eq!(viewer.mux_handle().refresh_transmit_segments(), 1);
    assert_eq!(host_peer.mux_handle().refresh_transmit_segments(), 1);

    // 3. 校验内层 effective_masque_max_datagram_size <= outer_max - 2 与 MuxUdpSocket::max_transmit_segments() == 1
    let host_masque_cap = host_peer
        .mux_handle()
        .effective_masque_max_datagram_size()
        .expect("Host MASQUE inner datagram cap must be present");
    let viewer_masque_cap = viewer
        .mux_handle()
        .effective_masque_max_datagram_size()
        .expect("Viewer MASQUE inner datagram cap must be present");
    assert!(
        host_masque_cap <= (MASQUE_INITIAL_MTU as usize) + 100 && host_masque_cap >= 1180,
        "unexpected host masque inner cap: {host_masque_cap}"
    );
    assert!(
        viewer_masque_cap >= 1180,
        "unexpected viewer masque inner cap: {viewer_masque_cap}"
    );

    // 4. 经 HostVideoSender 发送小帧与大帧（含多片分片 IDR/P 帧），携带明文特征串以验证中继层全密文
    let video_sender = host_peer.video_sender();
    video_sender.set_rate_hints(12_000, 60);

    let mut frame_specs: Vec<(u32, bool, Vec<u8>)> = Vec::new();
    for (idx, &(sz, kf)) in [
        (384usize, true),
        (900, false),
        (4_200, false),
        (16_384, true),
        (6_400, false),
        (28_672, true),
    ]
    .iter()
    .enumerate()
    {
        let fid = (idx + 1) as u32;
        let mut buf: Vec<u8> = (0..sz).map(|i| ((i * 29 + idx * 13) % 251) as u8).collect();
        buf[..VIDEO_SENTINEL.len()].copy_from_slice(VIDEO_SENTINEL);
        frame_specs.push((fid, kf, buf));
    }

    for (fid, kf, payload) in &frame_specs {
        let sent_shards = video_sender
            .send_video_frame_paced(
                payload,
                FrameMeta {
                    codec: 2,
                    display_index: 0,
                    frame_id: *fid,
                    rtp_ts_90k: fid * 1500,
                    keyframe: *kf,
                    new_frame: true,
                },
            )
            .await
            .expect("send_video_frame_paced over MASQUE must succeed");
        assert!(sent_shards > 0, "frame {fid} must not be dropped");
    }

    for (fid, _kf, expected) in &frame_specs {
        let rx = tokio::time::timeout(Duration::from_secs(4), viewer.recv_video_frame())
            .await
            .expect("recv_video_frame over MASQUE timeout")
            .expect("viewer video stream closed");
        assert_eq!(rx.frame_id, *fid);
        assert_eq!(rx.data.as_ref(), expected.as_slice());
    }

    // 同时验证双向控制面（Viewer Input + HostStatus 携带明文特征串）
    host_peer
        .send_control(qlink_proto::control::ControlMessage {
            seq: 1,
            ts_ms: 100,
            payload: Some(ControlPayload::HostStatus(HostStatus {
                auth_accepted: true,
                auth_message: CTRL_SENTINEL.into(),
                active_fps: 60,
                active_bitrate_kbps: 12_000,
                ..Default::default()
            })),
        })
        .await
        .unwrap();
    let ctrl_msg = tokio::time::timeout(Duration::from_secs(3), viewer.recv_control())
        .await
        .unwrap()
        .expect("viewer must receive HostStatus over MASQUE");
    match ctrl_msg.payload {
        Some(ControlPayload::HostStatus(st)) => assert_eq!(st.auth_message, CTRL_SENTINEL),
        other => panic!("unexpected HostStatus: {other:?}"),
    }

    // 5. 校验线缆密文性与零 TooLarge/溢出丢包
    let pacer_stats = host_peer.pacer_stats();
    assert_eq!(pacer_stats.dropped_queue_overflow, 0);
    let captured_fwd = tap_proxy.outer_forwarded.load(Ordering::Acquire);
    assert!(captured_fwd > 20, "tap proxy must observe real MASQUE outer UDP traffic, got {captured_fwd}");
    {
        let prefixes = tap_proxy.captured_prefixes.lock().unwrap_or_else(|e| e.into_inner());
        assert!(!prefixes.is_empty());
        assert!(
            prefixes.iter().all(|&b0| (b0 & 0xC0) != 0),
            "every outer MASQUE UDP packet must carry QUIC header bits (no raw 0x03/0x11/0x12 plaintext)"
        );
    }
    assert!(
        !tap_proxy.plaintext_leak_found.load(Ordering::Acquire),
        "MASQUE relay wire path must NEVER expose plaintext video/control sentinels!"
    );

    // 6. 额外验证在纯 MasqueRelay + MuxUdpSocket 下 AsyncUdpSocket::max_transmit_segments() == 1，
    //    以及经本地 MASQUE 中继转发器解包出的内层负载依然是 E2EE QUIC 密文（非明文视频/控制字节）
    {
        let (tx_sock, tx_mux, _tx_ch) = bind_mux_socket(0).unwrap();
        let (rx_sock, rx_mux, _rx_ch) = bind_mux_socket(0).unwrap();

        let (srv_cfg, server_pin) = masque_server_config_self_signed_with_pin().unwrap();
        let std_srv = std::net::UdpSocket::bind("127.0.0.1:0").unwrap();
        std_srv.set_nonblocking(true).unwrap();
        let srv_addr = std_srv.local_addr().unwrap();
        let srv_ep = quinn::Endpoint::new(
            masque_endpoint_config(),
            Some(srv_cfg),
            std_srv,
            quinn::default_runtime().unwrap(),
        )
        .unwrap();

        let inner_cipher_seen = Arc::new(AtomicU64::new(0));
        let inner_leak = Arc::new(AtomicBool::new(false));
        let seen_c = inner_cipher_seen.clone();
        let leak_c = inner_leak.clone();

        let relay_task = tokio::spawn(async move {
            let mut conns: Vec<(quinn::Connection, u64)> = Vec::new();
            let (fwd_tx, mut fwd_rx) = mpsc::channel::<(usize, Vec<u8>)>(128);
            for idx in 0..2usize {
                let inc = srv_ep.accept().await.unwrap();
                let conn = inc.await.unwrap();
                let mut ctrl = conn.open_uni().await.unwrap();
                ctrl.write_all(&encode_h3_control_stream_init()).await.unwrap();
                let uni_c = conn.clone();
                tokio::spawn(async move {
                    while let Ok(r) = uni_c.accept_uni().await {
                        tokio::spawn(process_peer_uni_stream(r, None));
                    }
                });
                let (mut rs, mut rr) = conn.accept_bi().await.unwrap();
                if let Ok(Some(f)) = read_h3_frame(&mut rr, 65536).await {
                    if f.frame_type == H3_FRAME_HEADERS {
                        let hdrs = decode_qpack_headers(&f.payload).unwrap();
                        let _ = decode_connect_udp_request_headers(&hdrs).unwrap();
                    }
                }
                rs.write_all(&encode_connect_udp_response_frame(200).unwrap())
                    .await
                    .unwrap();
                let qsid = rr.id().index();
                conns.push((conn.clone(), qsid));
                let ftx = fwd_tx.clone();
                let c_read = conn.clone();
                tokio::spawn(async move {
                    let _hold = (ctrl, rs, rr);
                    while let Ok(dgram) = c_read.read_datagram().await {
                        if let Some((q, inner)) = unwrap_masque_udp_datagram(&dgram) {
                            if q == qsid {
                                let _ = ftx.send((idx, inner.to_vec())).await;
                            }
                        }
                    }
                });
            }
            while let Some((src_idx, inner)) = fwd_rx.recv().await {
                if contains_subslice(&inner, VIDEO_SENTINEL)
                    || contains_subslice(&inner, CTRL_SENTINEL.as_bytes())
                {
                    leak_c.store(true, Ordering::Release);
                }
                if let Some(&b0) = inner.first() {
                    // RFC 9000 QUIC Short Header (0x40 Fixed Bit) or Long Header (0x80)
                    assert!(
                        (b0 & 0xC0) != 0,
                        "inner MASQUE datagram payload must be encrypted QUIC packet, got first byte 0x{b0:02x}"
                    );
                }
                seen_c.fetch_add(1, Ordering::Relaxed);
                let dst = 1 - src_idx;
                let (ref dst_conn, dst_qsid) = conns[dst];
                let _ = dst_conn.send_datagram(wrap_masque_udp_datagram(dst_qsid, &inner));
            }
        });

        let tok = [0x99u8; 16];
        let (mh_a, mh_b) = tokio::try_join!(
            MasqueRelayHandle::connect_with_relay_pin(
                srv_addr,
                "masque.qlink.local",
                tok,
                'h',
                Duration::from_secs(2),
                Some(tx_mux.masque_inbound_sender()),
                Some(server_pin.clone()),
            ),
            MasqueRelayHandle::connect_with_relay_pin(
                srv_addr,
                "masque.qlink.local",
                tok,
                'v',
                Duration::from_secs(2),
                Some(rx_mux.masque_inbound_sender()),
                Some(server_pin.clone()),
            )
        )
        .unwrap();

        let outer_max_a = mh_a.outer_max_datagram_size().unwrap();
        assert!(
            mh_a.effective_inner_max_datagram_size() <= outer_max_a - 2,
            "effective_inner_max_datagram_size ({}) must be <= outer_max - 2 ({})",
            mh_a.effective_inner_max_datagram_size(),
            outer_max_a - 2
        );

        tx_mux.set_masque_relay(Some(MasqueRelayRoute {
            handle: mh_a,
            virtual_peer: RELAY_VIRTUAL_PEER_V4,
        }));
        rx_mux.set_masque_relay(Some(MasqueRelayRoute {
            handle: mh_b,
            virtual_peer: RELAY_VIRTUAL_PEER_V4,
        }));
        let tx_sock = Arc::new(tx_sock);
        let rx_sock = Arc::new(rx_sock);
        assert_eq!(AsyncUdpSocket::max_transmit_segments(&*tx_sock), 1);
        assert_eq!(AsyncUdpSocket::max_transmit_segments(&*rx_sock), 1);
        assert_eq!(tx_mux.cached_transmit_segments(), 1);

        let id_h = DeviceIdentity::generate();
        let id_v = DeviceIdentity::generate();
        let srv_inner_ep = quinn::Endpoint::new_with_abstract_socket(
            mux_endpoint_config(),
            Some(id_h.quic_server_config(Some(id_v.public_key_bytes())).unwrap()),
            tx_sock,
            quinn::default_runtime().unwrap(),
        )
        .unwrap();
        let cli_inner_ep = quinn::Endpoint::new_with_abstract_socket(
            mux_endpoint_config(),
            None,
            rx_sock,
            quinn::default_runtime().unwrap(),
        )
        .unwrap();
        let cli_cfg = id_v.quic_client_config(id_h.public_key_bytes()).unwrap();
        let target = normalize_target(rx_mux.local_addr(), RELAY_VIRTUAL_PEER_V4);
        let (c_cli, c_srv) = tokio::join!(
            async { cli_inner_ep.connect_with(cli_cfg, target, "qlink.local").unwrap().await.unwrap() },
            async { srv_inner_ep.accept().await.unwrap().await.unwrap() }
        );
        let mut msg = vec![0x7Au8; 640];
        msg[..VIDEO_SENTINEL.len()].copy_from_slice(VIDEO_SENTINEL);
        c_srv.send_datagram(Bytes::from(msg.clone())).unwrap();
        let got = tokio::time::timeout(Duration::from_secs(2), c_cli.read_datagram())
            .await
            .unwrap()
            .unwrap();
        assert_eq!(got.as_ref(), msg.as_slice());
        assert!(inner_cipher_seen.load(Ordering::Acquire) >= 4);
        assert!(!inner_leak.load(Ordering::Acquire), "inner MASQUE forwarded packets must stay E2EE ciphertext");

        relay_task.abort();
    }

    viewer.close();
    host_peer.close();
    host_agent.abort();
    hub_task.abort();
}

#[tokio::test]
async fn c3_gate2_masque_outer_loss_zero_tcp_hol_blocking() {
    let _env_lock = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());

    // 外层丢包代理：握手阶段放行，数据突发阶段施加 ~8.3% 随机等效确定性丢包 (1/12) + 第 45 包 120ms 延迟尖峰
    let lossy_proxy = spawn_udp_relay_proxy(12, Some(45), Duration::from_millis(120), vec![]).await;
    let proxy_addr_str = lossy_proxy.listen_addr.to_string();
    let _env = EnvGuard::new(&[
        ("QLINK_ALLOW_PURE_RELAY", Some("1")),
        ("QLINK_RELAY_MODE", None),
        ("QLINK_HUB_MASQUE_BIND", None),
        ("QLINK_HUB_PUBLIC_MASQUE", Some(&proxy_addr_str)),
        ("QLINK_CF_RELAY_WS_URL", None),
        ("QLINK_CF_RELAY_HMAC_SECRET", None),
    ]);

    let (bound, hub_task) = start_isolated_hub(100).await;
    lossy_proxy.set_target(bound.masque_addr.expect("MASQUE port bound"));

    let hub_ws_url = format!("ws://{}/ws", bound.ws_addr);
    let host_id = DeviceIdentity::generate();
    let viewer_id = DeviceIdentity::generate();
    let (peer_tx, mut peer_rx) = mpsc::channel(4);
    let host_agent = tokio::spawn(run_host_agent(
        host_id.clone(),
        HostAgentConfig {
            hub_ws_url: hub_ws_url.clone(),
            hostname: "C3-HoL-Host".into(),
            os_name: "windows".into(),
            p2p_grace: Duration::from_millis(300),
        },
        peer_tx,
    ));
    tokio::time::sleep(Duration::from_millis(120)).await;

    let mut viewer = ViewerSession::connect(
        &viewer_id,
        ViewerConnectOptions {
            hub_ws_url,
            stun_addr: Some(bound.stun_addr),
            target_device_id: host_id.device_id.clone(),
            force_relay: true,
            allow_cf_relay: false,
            p2p_grace: Duration::from_millis(300),
        },
    )
    .await
    .expect("ViewerSession::connect over lossy proxy MASQUE must succeed");
    let host_peer = tokio::time::timeout(Duration::from_secs(5), peer_rx.recv())
        .await
        .unwrap()
        .unwrap();
    assert!(viewer.mux_handle().has_masque_relay());
    assert!(host_peer.mux_handle().has_masque_relay());

    // 激活外层 UDP 8.3% 丢包 + 单包 120ms 延迟尖峰
    lossy_proxy.arm_loss(true);

    const TOTAL_DGRAMS: u32 = 140;
    let send_t0 = Instant::now();
    let rx_task = tokio::spawn(async move {
        let mut arrivals: Vec<(u32, Instant, u64)> = Vec::with_capacity(TOTAL_DGRAMS as usize);
        let deadline = tokio::time::Instant::now() + Duration::from_millis(2500);
        loop {
            tokio::select! {
                _ = tokio::time::sleep_until(deadline) => break,
                pkt = viewer.recv_audio_packet() => {
                    let Some(d) = pkt else { break };
                    let now = Instant::now();
                    let sent_us = if d.payload.len() >= 8 {
                        u64::from_be_bytes(d.payload[..8].try_into().unwrap())
                    } else {
                        0
                    };
                    arrivals.push((d.seq, now, sent_us));
                    if arrivals.len() >= TOTAL_DGRAMS as usize {
                        break;
                    }
                }
            }
        }
        (arrivals, viewer)
    });

    for seq in 0..TOTAL_DGRAMS {
        let mut payload = vec![0x3Cu8; 640];
        let sent_us = send_t0.elapsed().as_micros() as u64;
        payload[..8].copy_from_slice(&sent_us.to_be_bytes());
        host_peer
            .send_audio_packet(MEDIA_AUDIO_OPUS, seq, seq * 960, &payload)
            .expect("send_audio_packet over MASQUE");
        tokio::time::sleep(Duration::from_millis(5)).await;
    }

    // 留出尾部传输余量后停止等待
    tokio::time::sleep(Duration::from_millis(350)).await;
    let (arrivals, viewer) = rx_task.await.unwrap();
    let dropped_outer = lossy_proxy.outer_dropped.load(Ordering::Acquire);
    let delayed_outer = lossy_proxy.outer_delayed.load(Ordering::Acquire);

    assert!(
        dropped_outer >= 5,
        "expected >= 5 outer UDP drops injected by proxy, got {dropped_outer}"
    );
    assert!(
        arrivals.len() >= 100 && arrivals.len() < TOTAL_DGRAMS as usize,
        "expected >=100 delivered inner QUIC datagrams and real unrecovered outer drops (<{TOTAL_DGRAMS}), got {}",
        arrivals.len()
    );

    let mut gaps_ms: Vec<f64> = arrivals
        .windows(2)
        .map(|w| w[1].1.saturating_duration_since(w[0].1).as_secs_f64() * 1000.0)
        .collect();
    gaps_ms.sort_by(|a, b| a.total_cmp(b));

    let mut owd_ms: Vec<f64> = arrivals
        .iter()
        .map(|&(_seq, rx_at, sent_us)| {
            let rx_us = rx_at.saturating_duration_since(send_t0).as_micros() as f64;
            ((rx_us - sent_us as f64) / 1000.0).max(0.0)
        })
        .collect();
    owd_ms.sort_by(|a, b| a.total_cmp(b));

    let gap_p50 = percentile_ms(&gaps_ms, 0.50);
    let gap_p95 = percentile_ms(&gaps_ms, 0.95);
    let gap_max = *gaps_ms.last().unwrap_or(&0.0);
    let owd_p50 = percentile_ms(&owd_ms, 0.50);
    let owd_p95 = percentile_ms(&owd_ms, 0.95);
    let owd_max = *owd_ms.last().unwrap_or(&0.0);
    let delivery_pct = (arrivals.len() as f64 / TOTAL_DGRAMS as f64) * 100.0;

    eprintln!(
        "[C3-GATE2] sent={TOTAL_DGRAMS} delivered={} ({delivery_pct:.1}%) outer_dropped={dropped_outer} outer_delayed={delayed_outer} gap_p50={gap_p50:.2}ms gap_p95={gap_p95:.2}ms gap_max={gap_max:.2}ms owd_p50={owd_p50:.2}ms owd_p95={owd_p95:.2}ms owd_max={owd_max:.2}ms",
        arrivals.len()
    );

    // 验证单个外层 UDP 丢包/尖峰不会造成 TCP HoL 全连接阶梯卡顿
    assert!(
        gap_p95 <= 35.0,
        "p95 inter-arrival gap must stay bounded without TCP HoL stalls, got {gap_p95:.2}ms"
    );
    assert!(
        gap_max <= 95.0,
        "max inter-arrival gap must not hit TCP HoL staircase (>=120ms), got {gap_max:.2}ms"
    );
    assert!(
        owd_p95 <= 40.0,
        "p95 one-way delay must remain low under outer UDP loss, got {owd_p95:.2}ms"
    );

    viewer.close();
    host_peer.close();
    host_agent.abort();
    hub_task.abort();
}

#[tokio::test]
async fn c3_gate3_udp_blocked_500ms_auto_fallback_to_cf_ws_relay_and_e2ee_quic() {
    let _env_lock = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let _env = EnvGuard::new(&[("QLINK_RELAY_MODE", None)]);

    let mock_cf = spawn_mock_cf_ws_server().await;
    let blackhole_masque = UdpSocket::bind("127.0.0.1:0").await.unwrap();
    let blackhole_udp = UdpSocket::bind("127.0.0.1:0").await.unwrap();

    let sid = "c3gate3session01";
    let sid16: [u8; 16] = *b"c3gate3session01";
    let grant = RelayGrant {
        relay_udp_addr: blackhole_udp.local_addr().unwrap().to_string(),
        relay_tls_addr: format!("{}?sid={sid}&exp=9999999999&sig=00", mock_cf.ws_base_url()),
        relay_masque_addr: blackhole_masque.local_addr().unwrap().to_string(),
        session_token: vec![0xA3; 16],
        expires_at_unix: u64::MAX,
        ..Default::default()
    };

    let host_id = DeviceIdentity::generate();
    let viewer_id = DeviceIdentity::generate();
    let (h_sock, h_mux, mut h_ch) = bind_mux_socket(0).unwrap();
    let (v_sock, v_mux, mut v_ch) = bind_mux_socket(0).unwrap();

    let t0 = Instant::now();
    let (h_prep, v_prep) = tokio::join!(
        prepare_relay_race(&h_mux, Some(&grant), Some(sid16), 'h', true, true),
        prepare_relay_race(&v_mux, Some(&grant), Some(sid16), 'v', true, true),
    );
    let race_elapsed = t0.elapsed();
    eprintln!("[C3-GATE3] 500ms UDP-blocked MASQUE->WS fallback elapsed={race_elapsed:?}");

    assert!(
        race_elapsed >= Duration::from_millis(450) && race_elapsed < Duration::from_millis(1800),
        "expected ~500ms MASQUE race timeout (never 5s+ hang), got {race_elapsed:?}"
    );
    assert_eq!(h_prep.mode, RelayMode::Auto);
    assert_eq!(v_prep.mode, RelayMode::Auto);
    assert!(h_prep.masque.is_none() && v_prep.masque.is_none());
    assert!(h_prep.cf_ws.is_some() && v_prep.cf_ws.is_some());
    assert!(h_mux.has_ws_relay() && !h_mux.has_masque_relay());
    assert!(v_mux.has_ws_relay() && !v_mux.has_masque_relay());

    let (h_won, v_won) = tokio::try_join!(
        race_free_first_with_trickle(
            &h_mux,
            &mut h_ch.probe_rx,
            [0x22; 32],
            &[],
            None,
            None,
            Some(&grant),
            true,
            false,
            true,
            Duration::from_millis(40),
            Arc::new(std::sync::atomic::AtomicU32::new(NatType::Unknown.to_hint())),
        ),
        race_free_first_with_trickle(
            &v_mux,
            &mut v_ch.probe_rx,
            [0x22; 32],
            &[],
            None,
            None,
            Some(&grant),
            true,
            false,
            true,
            Duration::from_millis(40),
            Arc::new(std::sync::atomic::AtomicU32::new(NatType::Unknown.to_hint())),
        )
    )
    .unwrap();
    assert_eq!(h_won.route, RouteKind::RelayBackup);
    assert_eq!(v_won.route, RouteKind::RelayBackup);
    assert!(h_mux.has_ws_relay() && !h_mux.has_masque_relay());
    assert!(v_mux.has_ws_relay() && !v_mux.has_masque_relay());
    let h_sock = Arc::new(h_sock);
    let v_sock = Arc::new(v_sock);
    assert_eq!(AsyncUdpSocket::max_transmit_segments(&*h_sock), 1);
    assert_eq!(AsyncUdpSocket::max_transmit_segments(&*v_sock), 1);

    let runtime = quinn::default_runtime().unwrap();
    let h_ep = quinn::Endpoint::new_with_abstract_socket(
        mux_endpoint_config(),
        Some(host_id.quic_server_config(Some(viewer_id.public_key_bytes())).unwrap()),
        h_sock,
        runtime.clone(),
    )
    .unwrap();
    let v_ep = quinn::Endpoint::new_with_abstract_socket(
        mux_endpoint_config(),
        None,
        v_sock,
        runtime,
    )
    .unwrap();
    let v_cfg = viewer_id.quic_client_config(host_id.public_key_bytes()).unwrap();
    let v_target = normalize_target(v_mux.local_addr(), v_won.peer_addr);

    let (v_conn, h_conn) = tokio::time::timeout(Duration::from_secs(4), async {
        tokio::try_join!(
            async { v_ep.connect_with(v_cfg, v_target, "qlink.local")?.await.map_err(anyhow::Error::from) },
            async {
                let inc = h_ep.accept().await.ok_or_else(|| anyhow::anyhow!("closed"))?;
                inc.await.map_err(anyhow::Error::from)
            }
        )
    })
    .await
    .expect("E2EE QUIC handshake over WS fallback timeout")
    .expect("E2EE QUIC handshake over WS fallback failed");

    // 双向 QUIC 流 + Datagram 收发 100% 校验
    let (mut v_send, mut v_recv) = v_conn.open_bi().await.unwrap();
    v_send.write_all(b"ping-over-ws-fallback").await.unwrap();
    v_send.finish().unwrap();

    let (mut h_send, mut h_recv) = h_conn.accept_bi().await.unwrap();
    let got_req = h_recv.read_to_end(1024).await.unwrap();
    assert_eq!(got_req, b"ping-over-ws-fallback");
    h_send.write_all(b"pong-over-ws-fallback").await.unwrap();
    h_send.finish().unwrap();

    let got_resp = v_recv.read_to_end(1024).await.unwrap();
    assert_eq!(got_resp, b"pong-over-ws-fallback");

    for seq in 0..16u8 {
        let pkt = vec![seq; 512];
        h_conn.send_datagram(Bytes::from(pkt.clone())).unwrap();
        let rx = tokio::time::timeout(Duration::from_secs(2), v_conn.read_datagram())
            .await
            .unwrap()
            .unwrap();
        assert_eq!(rx.as_ref(), pkt.as_slice());
    }
}

#[tokio::test]
async fn c3_gate4_qlink_relay_mode_kill_switch_dynamic_switch_and_no_oncelock_check() {
    // 1. 静态扫描验证读取 QLINK_RELAY_MODE 的模块不含 OnceLock / LazyLock 缓存（忽略注释行）
    let masque_src = include_str!("../../qlink-net/src/masque_relay.rs");
    let masque_code_only: String = masque_src
        .lines()
        .filter(|l| !l.trim_start().starts_with("//"))
        .collect::<Vec<_>>()
        .join("\n");
    assert!(
        !masque_code_only.contains("OnceLock") && !masque_code_only.contains("LazyLock"),
        "masque_relay.rs code must NEVER cache QLINK_RELAY_MODE in OnceLock/LazyLock"
    );
    assert!(
        masque_code_only.contains("std::env::var_os(\"QLINK_RELAY_MODE\")"),
        "masque_relay.rs must read QLINK_RELAY_MODE directly via std::env::var_os"
    );
    for (name, src) in [
        ("connector.rs", include_str!("../../qlink-net/src/connector.rs")),
        ("host.rs", include_str!("../../qlink-core/src/host.rs")),
        ("viewer.rs", include_str!("../../qlink-core/src/viewer.rs")),
    ] {
        for (idx, line) in src.lines().enumerate() {
            let trimmed = line.trim_start();
            if trimmed.starts_with("//") {
                continue;
            }
            assert!(
                !trimmed.contains("LazyLock"),
                "{name}:{} must not use LazyLock",
                idx + 1
            );
            if trimmed.contains("QLINK_RELAY_MODE") || trimmed.contains("relay_mode_from_env") {
                assert!(
                    !trimmed.contains("OnceLock"),
                    "{name}:{} caches QLINK_RELAY_MODE in OnceLock",
                    idx + 1
                );
            }
        }
    }

    // 2. 同进程动态切换 QLINK_RELAY_MODE: ws_only -> udp_legacy -> auto
    let _env_lock = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let mock_cf = spawn_mock_cf_ws_server().await;
    let cf_base = mock_cf.ws_base_url();
    let _base_env = EnvGuard::new(&[
        ("QLINK_ALLOW_PURE_RELAY", Some("1")),
        ("QLINK_ALLOW_CF_RELAY", Some("1")),
        ("QLINK_RELAY_MODE", None),
        ("QLINK_HUB_MASQUE_BIND", None),
        ("QLINK_HUB_PUBLIC_MASQUE", None),
        ("QLINK_CF_RELAY_WS_URL", Some(&cf_base)),
        ("QLINK_CF_RELAY_HMAC_SECRET", Some("c3-kill-switch-secret")),
    ]);

    let (bound, hub_task) = start_isolated_hub(100).await;
    assert!(bound.masque_addr.is_some());
    let hub_ws_url = format!("ws://{}/ws", bound.ws_addr);

    for (mode_env, expect_kind) in [
        (Some("ws_only"), RELAY_RX_WS),
        (Some("udp_legacy"), RELAY_RX_UDP),
        (None, RELAY_RX_MASQUE),
    ] {
        let _mode_guard = EnvGuard::new(&[("QLINK_RELAY_MODE", mode_env)]);
        let expected_mode = match mode_env {
            Some("ws_only") => RelayMode::WsOnly,
            Some("udp_legacy") => RelayMode::UdpLegacy,
            _ => RelayMode::Auto,
        };
        assert_eq!(relay_mode_from_env(), expected_mode);

        let host_id = DeviceIdentity::generate();
        let viewer_id = DeviceIdentity::generate();
        let (peer_tx, mut peer_rx) = mpsc::channel(4);
        let host_agent = tokio::spawn(run_host_agent(
            host_id.clone(),
            HostAgentConfig {
                hub_ws_url: hub_ws_url.clone(),
                hostname: "C3-KillSwitch-Host".into(),
                os_name: "windows".into(),
                p2p_grace: Duration::from_millis(300),
            },
            peer_tx,
        ));
        tokio::time::sleep(Duration::from_millis(120)).await;

        let mut viewer = ViewerSession::connect(
            &viewer_id,
            ViewerConnectOptions {
                hub_ws_url: hub_ws_url.clone(),
                stun_addr: Some(bound.stun_addr),
                target_device_id: host_id.device_id.clone(),
                force_relay: true,
                allow_cf_relay: false,
                p2p_grace: Duration::from_millis(300),
            },
        )
        .await
        .unwrap_or_else(|e| panic!("connect failed for QLINK_RELAY_MODE={mode_env:?}: {e}"));

        let host_peer = tokio::time::timeout(Duration::from_secs(5), peer_rx.recv())
            .await
            .unwrap()
            .unwrap();

        let v_mux = viewer.mux_handle();
        let h_mux = host_peer.mux_handle();

        // 验证每种动态切换模式均能端到端收发真实视频帧
        let payload = vec![0x5Eu8; 2048];
        host_peer
            .send_video_frame_paced(
                &payload,
                FrameMeta {
                    codec: 2,
                    display_index: 0,
                    frame_id: 1,
                    rtp_ts_90k: 90_000,
                    keyframe: true,
                    new_frame: true,
                },
            )
            .await
            .unwrap();
        let rx = tokio::time::timeout(Duration::from_secs(3), viewer.recv_video_frame())
            .await
            .unwrap()
            .unwrap();
        assert_eq!(rx.data.as_ref(), payload.as_slice());

        let v_active = v_mux.alias_snapshot().expect("viewer alias_snapshot").active;
        let h_active = h_mux.alias_snapshot().expect("host alias_snapshot").active;
        match expect_kind {
            RELAY_RX_WS => {
                assert!(matches!(v_active, PhysicalTarget::WsRelay), "expected viewer WsRelay, got {v_active:?}");
                assert!(matches!(h_active, PhysicalTarget::WsRelay), "expected host WsRelay, got {h_active:?}");
                assert!(v_mux.has_ws_relay() && !v_mux.has_masque_relay() && v_mux.relay_route().is_none());
                assert!(h_mux.has_ws_relay() && !h_mux.has_masque_relay() && h_mux.relay_route().is_none());
            }
            RELAY_RX_UDP => {
                assert!(matches!(v_active, PhysicalTarget::UdpRelay(_)), "expected viewer UdpRelay, got {v_active:?}");
                assert!(matches!(h_active, PhysicalTarget::UdpRelay(_)), "expected host UdpRelay, got {h_active:?}");
                assert!(!v_mux.has_masque_relay() && v_mux.relay_route().is_some());
                assert!(!h_mux.has_masque_relay() && h_mux.relay_route().is_some());
            }
            RELAY_RX_MASQUE => {
                assert!(matches!(v_active, PhysicalTarget::MasqueRelay), "expected viewer MasqueRelay, got {v_active:?}");
                assert!(matches!(h_active, PhysicalTarget::MasqueRelay), "expected host MasqueRelay, got {h_active:?}");
                assert!(v_mux.has_masque_relay() && !v_mux.has_ws_relay());
                assert!(h_mux.has_masque_relay() && !h_mux.has_ws_relay());
            }
            _ => unreachable!(),
        }
        assert_eq!(v_mux.last_relay_rx_kind(), expect_kind);
        assert_eq!(h_mux.last_relay_rx_kind(), expect_kind);
        assert_eq!(v_mux.cached_transmit_segments(), 1);
        assert_eq!(h_mux.cached_transmit_segments(), 1);

        eprintln!(
            "[C3-GATE4] mode={mode_env:?} v_active={v_active:?} h_active={h_active:?} masque={} ws={} udp03={} gso={}",
            v_mux.has_masque_relay(),
            v_mux.has_ws_relay(),
            v_mux.relay_route().is_some(),
            v_mux.cached_transmit_segments()
        );

        viewer.close();
        host_peer.close();
        host_agent.abort();
    }

    hub_task.abort();
}

#[tokio::test]
async fn c3_gate5_asymmetric_host_masque_viewer_ws_only_converges() {
    let _env_lock = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());

    // 1. 启动人为延迟 120ms 握手应答的模拟 cf-hub WS Relay，确保 Host 侧本地 MASQUE (~20-30ms) 先赢
    let delayed_cf = spawn_mock_cf_ws_server_with_delay(Duration::from_millis(120)).await;
    let cf_base = delayed_cf.ws_base_url();
    let _env = EnvGuard::new(&[
        ("QLINK_ALLOW_PURE_RELAY", Some("1")),
        ("QLINK_ALLOW_CF_RELAY", Some("1")),
        ("QLINK_RELAY_MODE", None),
        ("QLINK_HUB_MASQUE_BIND", None),
        ("QLINK_HUB_PUBLIC_MASQUE", None),
        ("QLINK_CF_RELAY_WS_URL", Some(&cf_base)),
        ("QLINK_CF_RELAY_HMAC_SECRET", Some("c3-gate5-asym-secret")),
    ]);

    let (bound, hub_task) = start_isolated_hub(100).await;
    assert!(
        bound.masque_addr.is_some(),
        "isolated qlink-hub must bind MASQUE port"
    );
    let host_ws_url = format!("ws://{}/ws", bound.ws_addr);

    // 2. 为 Viewer 挂接黑洞 443/UDP & 3479/UDP 代理，模拟仅 Viewer 侧 UDP 被封、Host 侧 MASQUE 正常胜出
    let blackhole_masque = UdpSocket::bind("127.0.0.1:0").await.unwrap();
    let blackhole_udp = UdpSocket::bind("127.0.0.1:0").await.unwrap();
    let (viewer_proxy_addr, viewer_proxy_task) = spawn_viewer_udp_blackhole_signaling_proxy(
        bound.ws_addr,
        blackhole_masque.local_addr().unwrap(),
        blackhole_udp.local_addr().unwrap(),
    )
    .await;
    let viewer_ws_url = format!("ws://{viewer_proxy_addr}/ws");

    let host_id = DeviceIdentity::generate();
    let viewer_id = DeviceIdentity::generate();
    let (peer_tx, mut peer_rx) = mpsc::channel(4);
    let host_agent = tokio::spawn(run_host_agent(
        host_id.clone(),
        HostAgentConfig {
            hub_ws_url: host_ws_url,
            hostname: "C3-Asym-Host".into(),
            os_name: "windows".into(),
            p2p_grace: Duration::from_millis(300),
        },
        peer_tx,
    ));
    tokio::time::sleep(Duration::from_millis(120)).await;

    let mut viewer = ViewerSession::connect(
        &viewer_id,
        ViewerConnectOptions {
            hub_ws_url: viewer_ws_url,
            stun_addr: Some(bound.stun_addr),
            target_device_id: host_id.device_id.clone(),
            force_relay: true,
            allow_cf_relay: false,
            p2p_grace: Duration::from_millis(300),
        },
    )
    .await
    .expect("asymmetric Host(MASQUE-first) <-> Viewer(UDP-blocked/WS) must converge");

    let host_peer = tokio::time::timeout(Duration::from_secs(6), peer_rx.recv())
        .await
        .expect("HostPeer accept timeout in asymmetric convergence")
        .expect("HostPeer accepted");

    assert_eq!(viewer.path.route, RouteKind::RelayBackup);
    assert_eq!(host_peer.path.route, RouteKind::RelayBackup);
    assert!(
        viewer.mux_handle().has_ws_relay() && !viewer.mux_handle().has_masque_relay(),
        "Viewer must fall back to WsRelay when MASQUE/UDP are blackholed"
    );
    assert!(
        host_peer.mux_handle().has_ws_relay() && !host_peer.mux_handle().has_masque_relay(),
        "Host must retain cf_ws_bg and converge onto WsRelay despite MASQUE winning first"
    );
    assert_eq!(viewer.mux_handle().cached_transmit_segments(), 1);
    assert_eq!(host_peer.mux_handle().cached_transmit_segments(), 1);

    // 3. 验证双方经 WsRelay 双向 E2EE 视频帧 + 控制消息 100% 互通
    let frame_payload: Vec<u8> = (0..6_144).map(|i| ((i * 19 + 3) % 251) as u8).collect();
    host_peer
        .send_video_frame_paced(
            &frame_payload,
            FrameMeta {
                codec: 2,
                display_index: 0,
                frame_id: 1,
                rtp_ts_90k: 90_000,
                keyframe: true,
                new_frame: true,
            },
        )
        .await
        .unwrap();
    let rx_frame = tokio::time::timeout(Duration::from_secs(4), viewer.recv_video_frame())
        .await
        .expect("recv_video_frame over asymmetric WsRelay timeout")
        .unwrap();
    assert_eq!(rx_frame.frame_id, 1);
    assert_eq!(rx_frame.data.as_ref(), frame_payload.as_slice());

    host_peer
        .send_control(qlink_proto::control::ControlMessage {
            seq: 10,
            ts_ms: 200,
            payload: Some(ControlPayload::HostStatus(HostStatus {
                auth_accepted: true,
                auth_message: "c3_gate5_asym_ws_ok".into(),
                active_fps: 60,
                active_bitrate_kbps: 8_000,
                ..Default::default()
            })),
        })
        .await
        .unwrap();
    let ctrl_msg = tokio::time::timeout(Duration::from_secs(3), viewer.recv_control())
        .await
        .unwrap()
        .expect("viewer must receive HostStatus over asymmetric WsRelay");
    match ctrl_msg.payload {
        Some(ControlPayload::HostStatus(st)) => {
            assert_eq!(st.auth_message, "c3_gate5_asym_ws_ok");
        }
        other => panic!("unexpected HostStatus payload: {other:?}"),
    }

    let roles = delayed_cf.roles_seen.lock().unwrap_or_else(|e| e.into_inner());
    assert!(
        roles.iter().any(|r| r == "h") && roles.iter().any(|r| r == "v"),
        "delayed cf-hub mock must observe both host ('h') and viewer ('v') roles, got {roles:?}"
    );
    eprintln!("[C3-GATE5] asymmetric Host(MASQUE+cf_ws_bg@120ms) <-> Viewer(WS) converged: roles={roles:?}");

    viewer.close();
    host_peer.close();
    host_agent.abort();
    viewer_proxy_task.abort();
    hub_task.abort();
}

#[tokio::test]
async fn c3_gate6_host_peer_send_video_frame_over_masque_clamped_zero_toolarge() {
    let _env_lock = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let _env = EnvGuard::new(&[
        ("QLINK_ALLOW_PURE_RELAY", Some("1")),
        ("QLINK_RELAY_MODE", None),
        ("QLINK_HUB_MASQUE_BIND", None),
        ("QLINK_HUB_PUBLIC_MASQUE", None),
        ("QLINK_CF_RELAY_WS_URL", None),
        ("QLINK_CF_RELAY_HMAC_SECRET", None),
    ]);

    let (bound, hub_task) = start_isolated_hub(100).await;
    assert!(bound.masque_addr.is_some());
    let hub_ws_url = format!("ws://{}/ws", bound.ws_addr);

    let host_id = DeviceIdentity::generate();
    let viewer_id = DeviceIdentity::generate();
    let (peer_tx, mut peer_rx) = mpsc::channel(4);
    let host_agent = tokio::spawn(run_host_agent(
        host_id.clone(),
        HostAgentConfig {
            hub_ws_url: hub_ws_url.clone(),
            hostname: "C3-SendVideoFrame-Host".into(),
            os_name: "windows".into(),
            p2p_grace: Duration::from_millis(300),
        },
        peer_tx,
    ));
    tokio::time::sleep(Duration::from_millis(120)).await;

    let mut viewer = ViewerSession::connect(
        &viewer_id,
        ViewerConnectOptions {
            hub_ws_url,
            stun_addr: Some(bound.stun_addr),
            target_device_id: host_id.device_id.clone(),
            force_relay: true,
            allow_cf_relay: false,
            p2p_grace: Duration::from_millis(300),
        },
    )
    .await
    .expect("ViewerSession::connect over MASQUE must succeed");

    let host_peer = tokio::time::timeout(Duration::from_secs(5), peer_rx.recv())
        .await
        .expect("HostPeer accept timeout")
        .expect("HostPeer accepted");

    assert!(host_peer.mux_handle().has_masque_relay());
    assert!(viewer.mux_handle().has_masque_relay());
    assert_eq!(host_peer.mux_handle().cached_transmit_segments(), 1);
    let masque_cap = host_peer
        .mux_handle()
        .effective_masque_max_datagram_size()
        .expect("HostPeer effective_masque_max_datagram_size must be present");
    assert!(masque_cap >= 1180);

    // 直接调用 HostPeer::send_video_frame(...) 发送小帧与多分片大帧（含关键帧与 P 帧）：
    // 注意 Viewer 侧 `FrameQueue` 在未消费时新关键帧会取代旧未消费帧，因此逐帧/同批次并发消费验证每帧 100% 完整到达
    let specs: [(usize, bool); 6] = [
        (256, true),
        (780, false),
        (4_096, false),
        (16_384, false),
        (24_576, true),
        (32_768, false),
    ];
    let mut frames: Vec<(u32, bool, Vec<u8>)> = Vec::with_capacity(specs.len());
    for (idx, &(sz, kf)) in specs.iter().enumerate() {
        let fid = (idx + 1) as u32;
        let payload: Vec<u8> = (0..sz).map(|i| ((i * 37 + idx * 17) % 251) as u8).collect();
        let sent_shards = host_peer
            .send_video_frame(
                &payload,
                FrameMeta {
                    codec: 2,
                    display_index: 0,
                    frame_id: fid,
                    rtp_ts_90k: fid * 1500,
                    keyframe: kf,
                    new_frame: true,
                },
            )
            .expect("HostPeer::send_video_frame over MASQUE must succeed");
        assert!(sent_shards > 0);
        let rx = tokio::time::timeout(Duration::from_secs(4), viewer.recv_video_frame())
            .await
            .expect("viewer recv_video_frame timeout")
            .expect("video stream closed");
        assert_eq!(rx.frame_id, fid);
        assert_eq!(rx.data.as_ref(), payload.as_slice());
        frames.push((fid, kf, payload));
    }

    assert_eq!(host_peer.pacer_stats().dropped_queue_overflow, 0);
    eprintln!(
        "[C3-GATE6] HostPeer::send_video_frame over MASQUE PASS: frames={} masque_cap={masque_cap} gso={}",
        frames.len(),
        host_peer.mux_handle().cached_transmit_segments()
    );

    viewer.close();
    host_peer.close();
    host_agent.abort();
    hub_task.abort();
}
