//! Phase C Node C4 Gate: `qlink-hub` multi-core UDP pooling, `recvmmsg`/`sendmmsg` batching,
//! lock-free `AtomicPeerPair` fast path, roaming rebind, and `QLINK_HUB_RELAY_LEGACY_LOOP`
//! real-time kill-switch verification.

use qlink_core::DeviceIdentity;
use qlink_hub::security::{RateQuota, SecurityConfig};
use qlink_hub::{is_hub_relay_legacy_loop, start_hub_with_security, BoundHub, HubArgs};
use qlink_net::mux::{
    parse_relay_qad_echo, MAGIC_ASSIST, MAGIC_RELAY, MAGIC_RELAY_QAD, RELAY_HEADER_LEN,
};
use qlink_net::signaling::{connect_signaling, SignalClientEvent};
use qlink_proto::signaling::{
    ConnectRequest, ConnectResponse, RegisterHost, SignalBody, SignalEnvelope,
};
use std::net::SocketAddr;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpStream, UdpSocket};
use tokio::sync::Mutex;

static ENV_TEST_LOCK: Mutex<()> = Mutex::const_new(());

struct EnvGuard {
    key: &'static str,
    prev: Option<std::ffi::OsString>,
}

impl EnvGuard {
    fn set(key: &'static str, val: Option<&str>) -> Self {
        let prev = std::env::var_os(key);
        match val {
            Some(v) => std::env::set_var(key, v),
            None => std::env::remove_var(key),
        }
        Self { key, prev }
    }
}

impl Drop for EnvGuard {
    fn drop(&mut self) {
        match &self.prev {
            Some(v) => std::env::set_var(self.key, v),
            None => std::env::remove_var(self.key),
        }
    }
}

fn permissive_local_security() -> SecurityConfig {
    let mut sec = SecurityConfig::default();
    sec.ip_allowlist.insert("127.0.0.1".parse().unwrap());
    sec.ws_quota = RateQuota {
        replenish_ms: 1,
        burst_size: 2000,
    };
    sec.api_quota = RateQuota {
        replenish_ms: 1,
        burst_size: 5000,
    };
    sec.max_ws_per_ip = 2048;
    sec
}

async fn start_isolated_hub() -> (BoundHub, tokio::task::JoinHandle<anyhow::Result<()>>) {
    start_hub_with_security(
        HubArgs {
            ws_bind: "127.0.0.1:0".parse().unwrap(),
            stun_bind: "127.0.0.1:0".parse().unwrap(),
            relay_bind: "127.0.0.1:0".parse().unwrap(),
            public_host: "127.0.0.1".into(),
            relay_max_mbps: 1000,
        },
        None,
        permissive_local_security(),
    )
    .await
    .expect("start_hub_with_security must succeed")
}

async fn issue_relay_token(ws_addr: SocketAddr, session_id: &str) -> [u8; 16] {
    let ws_url = format!("ws://{ws_addr}/ws");
    let host_id = DeviceIdentity::generate();
    let viewer_id = DeviceIdentity::generate();

    let (host_tx, mut host_rx) = connect_signaling(&ws_url).await.unwrap();
    let ts = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs();
    let host_sig = host_id.sign(format!("REGISTER:{}:{ts}", host_id.device_id).as_bytes());
    host_tx
        .send(SignalEnvelope::wrap(SignalBody::RegisterHost(RegisterHost {
            device_id: host_id.device_id.clone(),
            public_key: host_id.public_key_bytes().to_vec(),
            hostname: "C4-HOST".into(),
            os_name: "windows".into(),
            timestamp_unix: ts,
            signature: host_sig.to_vec(),
            protocol_version: qlink_proto::control::QLINK_PROTOCOL_VERSION_V3,
        })))
        .await
        .unwrap();

    let reg_deadline = Instant::now() + Duration::from_secs(3);
    while Instant::now() < reg_deadline {
        if let Ok(Some(SignalClientEvent::Message(env))) =
            tokio::time::timeout(Duration::from_millis(500), host_rx.recv()).await
        {
            if matches!(env.body, Some(SignalBody::RegisterAck(ref a)) if a.ok) {
                break;
            }
        }
    }

    let (viewer_tx, mut viewer_rx) = connect_signaling(&ws_url).await.unwrap();
    viewer_tx
        .send(SignalEnvelope::wrap(SignalBody::ConnectRequest(
            ConnectRequest {
                session_id: session_id.to_string(),
                target_device_id: host_id.device_id.clone(),
                viewer_device_id: viewer_id.device_id.clone(),
                viewer_public_key: viewer_id.public_key_bytes().to_vec(),
                candidates: vec![],
                force_relay: true,
                same_account: false,
                protocol_version: qlink_proto::control::QLINK_PROTOCOL_VERSION_V3,
                assist_code_hash: String::new(),
                probe_key: vec![0u8; 32],
                relay_assist: false,
                tools_only: false,
                ..Default::default()
            },
        )))
        .await
        .unwrap();

    let req_deadline = Instant::now() + Duration::from_secs(3);
    while Instant::now() < req_deadline {
        if let Ok(Some(SignalClientEvent::Message(env))) =
            tokio::time::timeout(Duration::from_millis(500), host_rx.recv()).await
        {
            if let Some(SignalBody::ConnectRequest(req)) = env.body {
                host_tx
                    .send(SignalEnvelope::wrap(SignalBody::ConnectResponse(
                        ConnectResponse {
                            session_id: req.session_id,
                            accepted: true,
                            error: String::new(),
                            host_public_key: host_id.public_key_bytes().to_vec(),
                            candidates: vec![],
                            relay_grant: None,
                        },
                    )))
                    .await
                    .unwrap();
                break;
            }
        }
    }

    let resp_deadline = Instant::now() + Duration::from_secs(3);
    while Instant::now() < resp_deadline {
        if let Ok(Some(SignalClientEvent::Message(env))) =
            tokio::time::timeout(Duration::from_millis(500), viewer_rx.recv()).await
        {
            if let Some(SignalBody::ConnectResponse(resp)) = env.body {
                if let Some(g) = resp.relay_grant {
                    assert_eq!(g.session_token.len(), 16);
                    let mut tok = [0u8; 16];
                    tok.copy_from_slice(&g.session_token);
                    return tok;
                }
            }
        }
    }
    panic!("timed out waiting for RelayGrant for session {session_id}");
}

async fn register_udp_peer_and_expect_qad(
    sock: &UdpSocket,
    relay_addr: SocketAddr,
    token: &[u8; 16],
) -> SocketAddr {
    let mut reg_pkt = [0u8; RELAY_HEADER_LEN];
    reg_pkt[0] = MAGIC_RELAY;
    reg_pkt[1..RELAY_HEADER_LEN].copy_from_slice(token);
    sock.send_to(&reg_pkt, relay_addr).await.unwrap();

    let mut buf = [0u8; 128];
    let (n, _) = tokio::time::timeout(Duration::from_secs(2), sock.recv_from(&mut buf))
        .await
        .expect("QAD echo timeout")
        .unwrap();
    assert_eq!(buf[0], MAGIC_RELAY_QAD);
    let (echo_tok, observed) =
        parse_relay_qad_echo(&buf[..n]).expect("must parse valid QAD echo packet");
    assert_eq!(&echo_tok, token);
    observed
}

async fn fetch_health_json(ws_addr: SocketAddr) -> serde_json::Value {
    let mut sock = TcpStream::connect(ws_addr).await.unwrap();
    let req = "GET /health HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n\r\n";
    sock.write_all(req.as_bytes()).await.unwrap();
    let mut raw = Vec::new();
    sock.read_to_end(&mut raw).await.unwrap();
    let text = String::from_utf8_lossy(&raw);
    let body = text.split("\r\n\r\n").nth(1).expect("HTTP body in /health");
    serde_json::from_str(body).expect("valid JSON in /health")
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn c4_gate_high_pps_batch_forwarding_zero_loss_and_throughput() {
    let _env_lock = ENV_TEST_LOCK.lock().await;
    let _g_pure = EnvGuard::set("QLINK_ALLOW_PURE_RELAY", Some("1"));
    let _g_legacy = EnvGuard::set("QLINK_HUB_RELAY_LEGACY_LOOP", None);
    let _g_workers = EnvGuard::set("QLINK_RELAY_WORKERS", Some("4"));
    assert!(!is_hub_relay_legacy_loop());

    let (bound, hub_task) = start_isolated_hub().await;
    let tok1 = issue_relay_token(bound.ws_addr, "c4-gate-pps-1").await;
    let tok2 = issue_relay_token(bound.ws_addr, "c4-gate-pps-2").await;

    let a1 = UdpSocket::bind("127.0.0.1:0").await.unwrap();
    let b1 = UdpSocket::bind("127.0.0.1:0").await.unwrap();
    let a2 = UdpSocket::bind("127.0.0.1:0").await.unwrap();
    let b2 = UdpSocket::bind("127.0.0.1:0").await.unwrap();

    register_udp_peer_and_expect_qad(&a1, bound.relay_addr, &tok1).await;
    register_udp_peer_and_expect_qad(&b1, bound.relay_addr, &tok1).await;
    register_udp_peer_and_expect_qad(&a2, bound.relay_addr, &tok2).await;
    register_udp_peer_and_expect_qad(&b2, bound.relay_addr, &tok2).await;

    const PKTS_PER_SESSION: usize = 1024;
    const PAYLOAD_BYTES: usize = 160;
    let relay_addr = bound.relay_addr;

    let t0 = Instant::now();
    let send_1 = tokio::spawn(async move {
        let mut pkt = vec![0u8; RELAY_HEADER_LEN + PAYLOAD_BYTES];
        pkt[0] = MAGIC_RELAY;
        pkt[1..RELAY_HEADER_LEN].copy_from_slice(&tok1);
        for seq in 0..PKTS_PER_SESSION as u32 {
            pkt[RELAY_HEADER_LEN..RELAY_HEADER_LEN + 4].copy_from_slice(&seq.to_be_bytes());
            a1.send_to(&pkt, relay_addr).await.unwrap();
            if seq % 32 == 31 {
                tokio::time::sleep(Duration::from_micros(200)).await;
            }
        }
        // Exercise MAGIC_ASSIST (0x06) batch forwarding on the same session.
        pkt[0] = MAGIC_ASSIST;
        for seq in 0..8u32 {
            pkt[RELAY_HEADER_LEN..RELAY_HEADER_LEN + 4].copy_from_slice(&(10_000 + seq).to_be_bytes());
            a1.send_to(&pkt, relay_addr).await.unwrap();
        }
    });

    let send_2 = tokio::spawn(async move {
        let mut pkt = vec![0u8; RELAY_HEADER_LEN + PAYLOAD_BYTES];
        pkt[0] = MAGIC_RELAY;
        pkt[1..RELAY_HEADER_LEN].copy_from_slice(&tok2);
        for seq in 0..PKTS_PER_SESSION as u32 {
            pkt[RELAY_HEADER_LEN..RELAY_HEADER_LEN + 4].copy_from_slice(&seq.to_be_bytes());
            a2.send_to(&pkt, relay_addr).await.unwrap();
            if seq % 32 == 31 {
                tokio::time::sleep(Duration::from_micros(200)).await;
            }
        }
    });

    let recv_1 = tokio::spawn(async move {
        let mut seen_relay = vec![false; PKTS_PER_SESSION];
        let mut seen_assist = vec![false; 8];
        let mut relay_count = 0usize;
        let mut assist_count = 0usize;
        let mut buf = [0u8; 2048];
        let deadline = Instant::now() + Duration::from_secs(5);
        while (relay_count < PKTS_PER_SESSION || assist_count < 8) && Instant::now() < deadline {
            if let Ok(Ok((n, _))) =
                tokio::time::timeout(Duration::from_millis(500), b1.recv_from(&mut buf)).await
            {
                assert_eq!(n, RELAY_HEADER_LEN + PAYLOAD_BYTES);
                let seq = u32::from_be_bytes(
                    buf[RELAY_HEADER_LEN..RELAY_HEADER_LEN + 4]
                        .try_into()
                        .unwrap(),
                ) as usize;
                if buf[0] == MAGIC_RELAY && seq < PKTS_PER_SESSION && !seen_relay[seq] {
                    seen_relay[seq] = true;
                    relay_count += 1;
                } else if buf[0] == MAGIC_ASSIST && (10_000..10_008).contains(&seq) {
                    let a_idx = seq - 10_000;
                    if !seen_assist[a_idx] {
                        seen_assist[a_idx] = true;
                        assist_count += 1;
                    }
                }
            }
        }
        (relay_count, assist_count)
    });

    let recv_2 = tokio::spawn(async move {
        let mut seen = vec![false; PKTS_PER_SESSION];
        let mut count = 0usize;
        let mut buf = [0u8; 2048];
        let deadline = Instant::now() + Duration::from_secs(5);
        while count < PKTS_PER_SESSION && Instant::now() < deadline {
            if let Ok(Ok((n, _))) =
                tokio::time::timeout(Duration::from_millis(500), b2.recv_from(&mut buf)).await
            {
                assert_eq!(n, RELAY_HEADER_LEN + PAYLOAD_BYTES);
                let seq = u32::from_be_bytes(
                    buf[RELAY_HEADER_LEN..RELAY_HEADER_LEN + 4]
                        .try_into()
                        .unwrap(),
                ) as usize;
                if buf[0] == MAGIC_RELAY && seq < PKTS_PER_SESSION && !seen[seq] {
                    seen[seq] = true;
                    count += 1;
                }
            }
        }
        count
    });

    send_1.await.unwrap();
    send_2.await.unwrap();
    let (r1_relay, r1_assist) = recv_1.await.unwrap();
    let r2_relay = recv_2.await.unwrap();
    let elapsed = t0.elapsed();

    let total_forwarded = r1_relay + r1_assist + r2_relay;
    let pps = total_forwarded as f64 / elapsed.as_secs_f64().max(1e-6);
    eprintln!(
        "[C4-GATE] forwarded={total_forwarded}/{} elapsed_ms={:.2} pps={pps:.0}",
        PKTS_PER_SESSION * 2 + 8,
        elapsed.as_secs_f64() * 1000.0
    );

    assert_eq!(r1_relay, PKTS_PER_SESSION, "session 1 relay zero loss");
    assert_eq!(r1_assist, 8, "session 1 assist zero loss");
    assert_eq!(r2_relay, PKTS_PER_SESSION, "session 2 relay zero loss");

    let health = fetch_health_json(bound.ws_addr).await;
    let expected_relay_bytes = ((PKTS_PER_SESSION * 2) * (RELAY_HEADER_LEN + PAYLOAD_BYTES)) as u64;
    let expected_assist_bytes = (8 * (RELAY_HEADER_LEN + PAYLOAD_BYTES)) as u64;
    assert_eq!(health["relay_bytes_total"].as_u64(), Some(expected_relay_bytes));
    assert_eq!(health["assist_bytes_total"].as_u64(), Some(expected_assist_bytes));

    hub_task.abort();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn c4_gate_concurrent_roaming_rebind_and_bidirectional_forwarding() {
    let _env_lock = ENV_TEST_LOCK.lock().await;
    let _g_pure = EnvGuard::set("QLINK_ALLOW_PURE_RELAY", Some("1"));
    let _g_legacy = EnvGuard::set("QLINK_HUB_RELAY_LEGACY_LOOP", None);

    let (bound, hub_task) = start_isolated_hub().await;
    let tok = issue_relay_token(bound.ws_addr, "c4-gate-roam").await;

    let sock_a1 = UdpSocket::bind("127.0.0.1:0").await.unwrap();
    let sock_b = UdpSocket::bind("127.0.0.1:0").await.unwrap();

    register_udp_peer_and_expect_qad(&sock_a1, bound.relay_addr, &tok).await;
    register_udp_peer_and_expect_qad(&sock_b, bound.relay_addr, &tok).await;

    // Initial bidirectional packet before roam.
    let mut pkt = vec![0u8; RELAY_HEADER_LEN + 24];
    pkt[0] = MAGIC_RELAY;
    pkt[1..RELAY_HEADER_LEN].copy_from_slice(&tok);
    pkt[RELAY_HEADER_LEN..].copy_from_slice(b"before-roam-from-a1-0000");
    sock_a1.send_to(&pkt, bound.relay_addr).await.unwrap();

    let mut rbuf = [0u8; 256];
    let (n, _) = tokio::time::timeout(Duration::from_secs(2), sock_b.recv_from(&mut rbuf))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(&rbuf[RELAY_HEADER_LEN..n], b"before-roam-from-a1-0000");

    // Simulate NAT port rebind / roaming to sock_a2.
    let sock_a2 = UdpSocket::bind("127.0.0.1:0").await.unwrap();
    let a2_observed = register_udp_peer_and_expect_qad(&sock_a2, bound.relay_addr, &tok).await;
    assert_eq!(a2_observed, sock_a2.local_addr().unwrap());

    // Traffic from B must now route to sock_a2 (NOT sock_a1).
    pkt[RELAY_HEADER_LEN..].copy_from_slice(b"after-roam-from-b-111111");
    sock_b.send_to(&pkt, bound.relay_addr).await.unwrap();
    let (n2, _) = tokio::time::timeout(Duration::from_secs(2), sock_a2.recv_from(&mut rbuf))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(&rbuf[RELAY_HEADER_LEN..n2], b"after-roam-from-b-111111");

    // Stale sock_a1 data packet (non-reg) must be rejected without reaching sock_b.
    pkt[RELAY_HEADER_LEN..].copy_from_slice(b"stale-a1-must-be-dropped");
    sock_a1.send_to(&pkt, bound.relay_addr).await.unwrap();
    let stale_res = tokio::time::timeout(Duration::from_millis(80), sock_b.recv_from(&mut rbuf)).await;
    assert!(stale_res.is_err(), "stale un-rebound endpoint must not forward data");

    // Active sock_a2 forwards cleanly to sock_b.
    pkt[RELAY_HEADER_LEN..].copy_from_slice(b"roamed-a2-forwards-clean");
    sock_a2.send_to(&pkt, bound.relay_addr).await.unwrap();
    let (n3, _) = tokio::time::timeout(Duration::from_secs(2), sock_b.recv_from(&mut rbuf))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(&rbuf[RELAY_HEADER_LEN..n3], b"roamed-a2-forwards-clean");

    hub_task.abort();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn c4_gate_legacy_loop_kill_switch_dynamic_toggle_and_static_no_cache() {
    // Static verification: `is_hub_relay_legacy_loop` must not cache with OnceLock/LazyLock.
    let lib_src = include_str!("../src/lib.rs");
    let fn_start = lib_src
        .find("pub fn is_hub_relay_legacy_loop()")
        .expect("is_hub_relay_legacy_loop must exist in lib.rs");
    let fn_window = &lib_src[fn_start..(fn_start + 500).min(lib_src.len())];
    assert!(
        !fn_window.contains("OnceLock") && !fn_window.contains("LazyLock"),
        "kill-switch must never use OnceLock/LazyLock caching"
    );

    let _env_lock = ENV_TEST_LOCK.lock().await;
    let _g_pure = EnvGuard::set("QLINK_ALLOW_PURE_RELAY", Some("1"));
    let _g = EnvGuard::set("QLINK_HUB_RELAY_LEGACY_LOOP", None);

    assert!(!is_hub_relay_legacy_loop());
    std::env::set_var("QLINK_HUB_RELAY_LEGACY_LOOP", "1");
    assert!(is_hub_relay_legacy_loop());
    std::env::set_var("QLINK_HUB_RELAY_LEGACY_LOOP", "true");
    assert!(is_hub_relay_legacy_loop());
    std::env::set_var("QLINK_HUB_RELAY_LEGACY_LOOP", "ON");
    assert!(is_hub_relay_legacy_loop());
    std::env::set_var("QLINK_HUB_RELAY_LEGACY_LOOP", "0");
    assert!(!is_hub_relay_legacy_loop());
    std::env::set_var("QLINK_HUB_RELAY_LEGACY_LOOP", "false");
    assert!(!is_hub_relay_legacy_loop());
    std::env::remove_var("QLINK_HUB_RELAY_LEGACY_LOOP");
    assert!(!is_hub_relay_legacy_loop());

    // Live runtime toggle while relay workers are running.
    let (bound, hub_task) = start_isolated_hub().await;
    let tok = issue_relay_token(bound.ws_addr, "c4-gate-killswitch").await;
    let a = UdpSocket::bind("127.0.0.1:0").await.unwrap();
    let b = UdpSocket::bind("127.0.0.1:0").await.unwrap();
    register_udp_peer_and_expect_qad(&a, bound.relay_addr, &tok).await;
    register_udp_peer_and_expect_qad(&b, bound.relay_addr, &tok).await;

    let mut pkt = vec![0u8; RELAY_HEADER_LEN + 16];
    pkt[0] = MAGIC_RELAY;
    pkt[1..RELAY_HEADER_LEN].copy_from_slice(&tok);
    let mut rbuf = [0u8; 128];

    // Phase 1: Batch path
    pkt[RELAY_HEADER_LEN..].copy_from_slice(b"phase-batch-0001");
    a.send_to(&pkt, bound.relay_addr).await.unwrap();
    let (n1, _) = tokio::time::timeout(Duration::from_secs(2), b.recv_from(&mut rbuf))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(&rbuf[RELAY_HEADER_LEN..n1], b"phase-batch-0001");

    // Phase 2: Switch live to legacy single-packet loop
    std::env::set_var("QLINK_HUB_RELAY_LEGACY_LOOP", "1");
    assert!(is_hub_relay_legacy_loop());
    for idx in 0..4u8 {
        pkt[RELAY_HEADER_LEN..].copy_from_slice(format!("phase-legacy-00{idx}").as_bytes());
        a.send_to(&pkt, bound.relay_addr).await.unwrap();
        let (n2, _) = tokio::time::timeout(Duration::from_secs(2), b.recv_from(&mut rbuf))
            .await
            .unwrap()
            .unwrap();
        assert_eq!(
            &rbuf[RELAY_HEADER_LEN..n2],
            format!("phase-legacy-00{idx}").as_bytes()
        );
    }

    // Phase 3: Switch back live to batch path
    std::env::set_var("QLINK_HUB_RELAY_LEGACY_LOOP", "0");
    assert!(!is_hub_relay_legacy_loop());
    pkt[RELAY_HEADER_LEN..].copy_from_slice(b"phase-batch-0002");
    a.send_to(&pkt, bound.relay_addr).await.unwrap();
    let (n3, _) = tokio::time::timeout(Duration::from_secs(2), b.recv_from(&mut rbuf))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(&rbuf[RELAY_HEADER_LEN..n3], b"phase-batch-0002");

    hub_task.abort();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn c4_gate_assist_only_bootstrap_cap_preserves_counter_on_reject_and_allows_qad_and_assist() {
    let _env_lock = ENV_TEST_LOCK.lock().await;
    let _g_secs = EnvGuard::set("QLINK_ASSIST_BOOTSTRAP_SECS", None);
    let _g_kib = EnvGuard::set("QLINK_ASSIST_BOOTSTRAP_KIB", None);
    let _g_legacy = EnvGuard::set("QLINK_HUB_RELAY_LEGACY_LOOP", None);

    assert_eq!(qlink_hub::assist_bootstrap_window_ms(), 12_000);
    assert_eq!(qlink_hub::assist_bootstrap_max_bytes(), 128 * 1024);

    let tmp_path = std::env::temp_dir().join(format!(
        "qlink_c4_assist_only_{}_{}.json",
        std::process::id(),
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos()
    ));
    let store = qlink_hub::accounts::AccountStore::open(Some(tmp_path.clone())).unwrap();
    store.set_allow_pure_relay(false).unwrap();
    drop(store);

    let (bound, hub_task) = start_hub_with_security(
        HubArgs {
            ws_bind: "127.0.0.1:0".parse().unwrap(),
            stun_bind: "127.0.0.1:0".parse().unwrap(),
            relay_bind: "127.0.0.1:0".parse().unwrap(),
            public_host: "127.0.0.1".into(),
            relay_max_mbps: 1000,
        },
        Some(tmp_path.clone()),
        permissive_local_security(),
    )
    .await
    .expect("start_hub_with_security must succeed");

    let ws_url = format!("ws://{}/ws", bound.ws_addr);
    let host_id = DeviceIdentity::generate();
    let viewer_id = DeviceIdentity::generate();

    let (host_tx, mut host_rx) = connect_signaling(&ws_url).await.unwrap();
    let ts = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs();
    let host_sig = host_id.sign(format!("REGISTER:{}:{ts}", host_id.device_id).as_bytes());
    host_tx
        .send(SignalEnvelope::wrap(SignalBody::RegisterHost(RegisterHost {
            device_id: host_id.device_id.clone(),
            public_key: host_id.public_key_bytes().to_vec(),
            hostname: "C4-ASSIST-HOST".into(),
            os_name: "windows".into(),
            timestamp_unix: ts,
            signature: host_sig.to_vec(),
            protocol_version: qlink_proto::control::QLINK_PROTOCOL_VERSION_V3,
        })))
        .await
        .unwrap();
    while let Ok(Some(SignalClientEvent::Message(env))) =
        tokio::time::timeout(Duration::from_millis(500), host_rx.recv()).await
    {
        if matches!(env.body, Some(SignalBody::RegisterAck(ref a)) if a.ok) {
            break;
        }
    }

    let (viewer_tx, mut viewer_rx) = connect_signaling(&ws_url).await.unwrap();
    // 1. force_relay=true MUST be rejected when allow_pure_relay=false
    viewer_tx
        .send(SignalEnvelope::wrap(SignalBody::ConnectRequest(
            ConnectRequest {
                session_id: "c4-force-reject".into(),
                target_device_id: host_id.device_id.clone(),
                viewer_device_id: viewer_id.device_id.clone(),
                viewer_public_key: viewer_id.public_key_bytes().to_vec(),
                candidates: vec![],
                force_relay: true,
                same_account: false,
                protocol_version: qlink_proto::control::QLINK_PROTOCOL_VERSION_V3,
                assist_code_hash: String::new(),
                probe_key: vec![0u8; 32],
                relay_assist: false,
                tools_only: false,
                ..Default::default()
            },
        )))
        .await
        .unwrap();
    let reject_resp = tokio::time::timeout(Duration::from_secs(2), viewer_rx.recv())
        .await
        .unwrap()
        .unwrap();
    match reject_resp {
        SignalClientEvent::Message(env) => match env.body {
            Some(SignalBody::ConnectResponse(r)) => {
                assert!(!r.accepted);
                assert!(r.error.contains("维护中"));
            }
            other => panic!("unexpected signaling body: {other:?}"),
        },
        _ => panic!("unexpected non-message signaling event"),
    }

    // 2. Normal request receives assist_only=true RelayGrant
    viewer_tx
        .send(SignalEnvelope::wrap(SignalBody::ConnectRequest(
            ConnectRequest {
                session_id: "c4-assist-budget".into(),
                target_device_id: host_id.device_id.clone(),
                viewer_device_id: viewer_id.device_id.clone(),
                viewer_public_key: viewer_id.public_key_bytes().to_vec(),
                candidates: vec![],
                force_relay: false,
                same_account: false,
                protocol_version: qlink_proto::control::QLINK_PROTOCOL_VERSION_V3,
                assist_code_hash: String::new(),
                probe_key: vec![0u8; 32],
                relay_assist: true,
                tools_only: false,
                ..Default::default()
            },
        )))
        .await
        .unwrap();
    while let Ok(Some(SignalClientEvent::Message(env))) =
        tokio::time::timeout(Duration::from_millis(500), host_rx.recv()).await
    {
        if let Some(SignalBody::ConnectRequest(req)) = env.body {
            host_tx
                .send(SignalEnvelope::wrap(SignalBody::ConnectResponse(
                    ConnectResponse {
                        session_id: req.session_id,
                        accepted: true,
                        error: String::new(),
                        host_public_key: host_id.public_key_bytes().to_vec(),
                        candidates: vec![],
                        relay_grant: None,
                    },
                )))
                .await
                .unwrap();
            break;
        }
    }
    let grant = loop {
        if let Ok(Some(SignalClientEvent::Message(env))) =
            tokio::time::timeout(Duration::from_secs(2), viewer_rx.recv()).await
        {
            if let Some(SignalBody::ConnectResponse(resp)) = env.body {
                let g = resp.relay_grant.expect("assist_only grant must be issued");
                assert!(g.assist_only, "grant must mark assist_only = true");
                break g;
            }
        }
    };
    let tok: [u8; 16] = grant.session_token.try_into().unwrap();

    let sock_a = UdpSocket::bind("127.0.0.1:0").await.unwrap();
    let sock_b = UdpSocket::bind("127.0.0.1:0").await.unwrap();
    register_udp_peer_and_expect_qad(&sock_a, bound.relay_addr, &tok).await;
    register_udp_peer_and_expect_qad(&sock_b, bound.relay_addr, &tok).await;

    // 3. Send 130 * (17 + 983) = 130,000 bytes (< 131,072 cap, leaving 1,072 bytes headroom),
    //    paced within the 800 Kbps (20,000 B / 200ms) assist-data global safety bucket.
    let mut pkt = vec![0u8; RELAY_HEADER_LEN + 983];
    pkt[0] = MAGIC_RELAY;
    pkt[1..RELAY_HEADER_LEN].copy_from_slice(&tok);
    let mut rbuf = [0u8; 2048];
    let mut got_initial = 0usize;
    for seq in 0..130u32 {
        pkt[RELAY_HEADER_LEN..RELAY_HEADER_LEN + 4].copy_from_slice(&seq.to_be_bytes());
        sock_a.send_to(&pkt, bound.relay_addr).await.unwrap();
        // Pace <= 15 packets (15,000 B) per 215ms window (< 20,000 B / 200ms @ 800 Kbps).
        if seq % 15 == 14 {
            while let Ok(Ok(_)) =
                tokio::time::timeout(Duration::from_millis(5), sock_b.recv_from(&mut rbuf)).await
            {
                got_initial += 1;
            }
            tokio::time::sleep(Duration::from_millis(215)).await;
        }
    }
    let dl = Instant::now() + Duration::from_secs(2);
    while got_initial < 130 && Instant::now() < dl {
        if tokio::time::timeout(Duration::from_millis(300), sock_b.recv_from(&mut rbuf))
            .await
            .is_ok_and(|r| r.is_ok())
        {
            got_initial += 1;
        }
    }
    assert_eq!(got_initial, 130);
    // Allow a fresh 200ms 1 Mbps bucket window before testing exact byte-cap rejection.
    tokio::time::sleep(Duration::from_millis(215)).await;

    // 4. Send a 1,400-byte payload packet (1,417B wire -> 130,000 + 1,417 = 131,417 > 131,072).
    //    It MUST be rejected WITHOUT mutating bootstrap_bytes!
    let mut oversize_pkt = vec![0u8; RELAY_HEADER_LEN + 1_400];
    oversize_pkt[0] = MAGIC_RELAY;
    oversize_pkt[1..RELAY_HEADER_LEN].copy_from_slice(&tok);
    oversize_pkt[RELAY_HEADER_LEN..RELAY_HEADER_LEN + 4].copy_from_slice(&999u32.to_be_bytes());
    sock_a.send_to(&oversize_pkt, bound.relay_addr).await.unwrap();
    let rejected = tokio::time::timeout(Duration::from_millis(80), sock_b.recv_from(&mut rbuf)).await;
    assert!(rejected.is_err(), "packet exceeding 128 KiB must be dropped");

    // 5. Immediately follow with a 900-byte payload packet (130,000 + 917 = 130,917 <= 131,072):
    //    Because CAS did not corrupt bootstrap_bytes on rejection, this packet MUST pass!
    let mut fit_pkt = vec![0u8; RELAY_HEADER_LEN + 900];
    fit_pkt[0] = MAGIC_RELAY;
    fit_pkt[1..RELAY_HEADER_LEN].copy_from_slice(&tok);
    fit_pkt[RELAY_HEADER_LEN..RELAY_HEADER_LEN + 4].copy_from_slice(&777u32.to_be_bytes());
    sock_a.send_to(&fit_pkt, bound.relay_addr).await.unwrap();
    let (n_fit, _) = tokio::time::timeout(Duration::from_secs(1), sock_b.recv_from(&mut rbuf))
        .await
        .expect("packet still inside 128 KiB budget must succeed after oversized reject")
        .unwrap();
    assert_eq!(n_fit, RELAY_HEADER_LEN + 900);

    // 6. Exhaust remaining budget (155 bytes left) with another 900-byte packet -> dropped;
    //    then confirm 0x05 QAD and 0x06 MAGIC_ASSIST still work unaffected!
    sock_a.send_to(&fit_pkt, bound.relay_addr).await.unwrap();
    assert!(
        tokio::time::timeout(Duration::from_millis(80), sock_b.recv_from(&mut rbuf))
            .await
            .is_err()
    );
    register_udp_peer_and_expect_qad(&sock_a, bound.relay_addr, &tok).await;

    let mut assist_pkt = vec![0u8; RELAY_HEADER_LEN + 64];
    assist_pkt[0] = MAGIC_ASSIST;
    assist_pkt[1..RELAY_HEADER_LEN].copy_from_slice(&tok);
    assist_pkt[RELAY_HEADER_LEN..RELAY_HEADER_LEN + 8].copy_from_slice(b"ASSIST06");
    sock_a.send_to(&assist_pkt, bound.relay_addr).await.unwrap();
    let (n_assist, _) = tokio::time::timeout(Duration::from_secs(1), sock_b.recv_from(&mut rbuf))
        .await
        .expect("0x06 BGP Assist must stay unaffected after bootstrap cap exhaustion")
        .unwrap();
    assert_eq!(rbuf[0], MAGIC_ASSIST);
    assert_eq!(&rbuf[RELAY_HEADER_LEN..RELAY_HEADER_LEN + 8], b"ASSIST06");
    assert_eq!(n_assist, RELAY_HEADER_LEN + 64);

    let health = fetch_health_json(bound.ws_addr).await;
    assert_eq!(health["allow_pure_relay"], false);
    assert_eq!(health["relay_bytes_total"].as_u64(), Some(0));

    hub_task.abort();
    let _ = std::fs::remove_file(&tmp_path);
}
