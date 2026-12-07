//! M0 Real-UDP NAT Matrix Simulator & Transport Benchmark Suite (`nat_matrix_bench`).
//!
//! Uses 100% real loopback kernel `tokio::net::UdpSocket`s and real `quinn` QUIC connections
//! (zero mocked transport state) to produce reproducible Before-vs-After engineering measurements.
//!
//! Run with:
//! `cargo test -p qlink-net --test nat_matrix_bench -- --nocapture`

use qlink_net::birthday::{
    run_bg_birthday_easy_sprayer, run_bg_birthday_hard_opener, BgBirthdayConfig,
};
use qlink_net::connector::{
    build_probe, build_symmetric_prediction_ports, verify_probe,
};
use qlink_net::identity::DeviceIdentity;
use qlink_net::migration::{
    run_p2p_promotion_probe_burst_ex, spawn_probe_responder, MigrationAction, PathMigrationConfig,
    PathMigrationController,
};
use qlink_net::mux::{
    bind_mux_socket, build_relay_qad_echo, unwrap_v4_mapped, PhysicalTarget, RelayRoute,
    MAGIC_RELAY, RELAY_HEADER_LEN, RELAY_VIRTUAL_PEER_V4,
};
use rand::rngs::StdRng;
use rand::{Rng, RngCore, SeedableRng};
use std::collections::HashSet;
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::net::UdpSocket;
use tokio::sync::Mutex;

const PROBE_PING: u8 = 0x01;
const PROBE_PONG: u8 = 0x02;

/// Simulated NAT router policies enforced on real loopback UDP sockets.
#[allow(dead_code)]
#[derive(Clone, Copy, Debug)]
enum SimNatPolicy {
    /// Endpoint-Independent Mapping + Port-Restricted Filtering (classic home router Cone NAT).
    PortRestrictedCone,
    /// Endpoint-Dependent Mapping with fixed sequential stride (domestic ISP CGNAT).
    SeqSymmetric { stride: u16 },
    /// Endpoint-Dependent Mapping with uniform random ports in `1024..=65535` (strict enterprise/5G NAT).
    RandSymmetric,
}

/// Real UDP socket NAT router that enforces filtering (drops unsolicited inbound packets unless
/// the internal peer has first sent an outbound packet to that exact remote `(ip, port)`).
#[allow(dead_code)]
struct SimPortRestrictedNode {
    wan_addr: SocketAddr,
    allowed_peers: Arc<Mutex<HashSet<SocketAddr>>>,
    _task: tokio::task::JoinHandle<()>,
}

impl SimPortRestrictedNode {
    /// Binds a real WAN UDP socket at `preferred_port` (or OS ephemeral if `None`) and forwards
    /// packets between `inner_peer` and remote peers strictly enforcing Port-Restricted filtering.
    async fn spawn(
        inner_peer: SocketAddr,
        preferred_port: Option<u16>,
    ) -> std::io::Result<Self> {
        let bind_addr = SocketAddr::new(
            IpAddr::V4(Ipv4Addr::LOCALHOST),
            preferred_port.unwrap_or(0),
        );
        let wan_sock = Arc::new(UdpSocket::bind(bind_addr).await?);
        let wan_addr = wan_sock.local_addr()?;
        let allowed_peers: Arc<Mutex<HashSet<SocketAddr>>> = Arc::new(Mutex::new(HashSet::new()));
        let allowed_bg = allowed_peers.clone();
        let sock_bg = wan_sock.clone();

        let task = tokio::spawn(async move {
            let mut buf = [0u8; 2048];
            loop {
                let Ok((n, from_raw)) = sock_bg.recv_from(&mut buf).await else {
                    break;
                };
                let from = unwrap_v4_mapped(from_raw);
                if from == inner_peer {
                    // Outbound envelope: first 2 bytes = destination localhost port (u16 BE)
                    // followed by actual UDP payload.
                    if n < 3 {
                        continue;
                    }
                    let dst_port = u16::from_be_bytes([buf[0], buf[1]]);
                    let dst = SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), dst_port);
                    allowed_bg.lock().await.insert(dst);
                    let _ = sock_bg.send_to(&buf[2..n], dst).await;
                } else {
                    // Inbound from external WAN: enforce Port-Restricted filter!
                    if allowed_bg.lock().await.contains(&from) {
                        // Deliver to inner peer prefixed with 2-byte source port
                        let mut fwd = Vec::with_capacity(2 + n);
                        fwd.extend_from_slice(&from.port().to_be_bytes());
                        fwd.extend_from_slice(&buf[..n]);
                        let _ = sock_bg.send_to(&fwd, inner_peer).await;
                    }
                }
            }
        });

        Ok(Self {
            wan_addr,
            allowed_peers,
            _task: task,
        })
    }

    async fn allow_outbound_to(&self, remote: SocketAddr) {
        self.allowed_peers.lock().await.insert(remote);
    }
}

/// Spawns a real loopback UDP relay server matching `qlink-hub`'s `[0x03 | 16B token | payload]` wire format.
async fn spawn_test_udp_relay(token: [u8; 16]) -> (SocketAddr, tokio::task::JoinHandle<()>) {
    let sock = UdpSocket::bind("127.0.0.1:0").await.unwrap();
    let addr = sock.local_addr().unwrap();
    let handle = tokio::spawn(async move {
        let mut buf = [0u8; 2048];
        let mut peers: [Option<SocketAddr>; 2] = [None, None];
        loop {
            let Ok((n, from)) = sock.recv_from(&mut buf).await else {
                break;
            };
            if n < RELAY_HEADER_LEN || buf[0] != MAGIC_RELAY {
                continue;
            }
            if &buf[1..RELAY_HEADER_LEN] != token.as_slice() {
                continue;
            }
            let target = if peers[0] == Some(from) {
                peers[1]
            } else if peers[1] == Some(from) {
                peers[0]
            } else if peers[0].is_none() {
                peers[0] = Some(from);
                peers[1]
            } else if peers[1].is_none() {
                peers[1] = Some(from);
                peers[0]
            } else {
                continue;
            };
            if n == RELAY_HEADER_LEN {
                let qad = build_relay_qad_echo(&token, unwrap_v4_mapped(from));
                let _ = sock.send_to(&qad, from).await;
                continue;
            }
            if let Some(peer) = target {
                let _ = sock.send_to(&buf[..n], peer).await;
            }
        }
    });
    (addr, handle)
}

/// Binds `count` real UDP sockets on uniformly random ports across `1024..=65535` (or sequential stride)
/// to faithfully mirror a 64,512-port CGNAT mapping space without Windows's narrow ephemeral bias.
async fn bind_sim_nat_wan_sockets(
    policy: SimNatPolicy,
    count: usize,
    rng: &mut StdRng,
) -> Vec<(Arc<UdpSocket>, u16)> {
    let mut out = Vec::with_capacity(count);
    let mut used = HashSet::with_capacity(count * 2);

    match policy {
        SimNatPolicy::PortRestrictedCone => {
            if let Ok(sock) = UdpSocket::bind("127.0.0.1:0").await {
                let p = sock.local_addr().unwrap().port();
                out.push((Arc::new(sock), p));
            }
        }
        SimNatPolicy::SeqSymmetric { stride } => {
            // Pick a random base port in 20000..=45000 where sequential stride ports are free
            for _attempt in 0..200 {
                let base: u16 = rng.gen_range(20000..=45000);
                out.clear();
                let mut ok = true;
                for i in 0..count {
                    let p = base.saturating_add((i as u16).saturating_mul(stride));
                    if let Ok(sock) =
                        UdpSocket::bind(SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), p)).await
                    {
                        out.push((Arc::new(sock), p));
                    } else {
                        ok = false;
                        break;
                    }
                }
                if ok && out.len() == count {
                    break;
                }
            }
        }
        SimNatPolicy::RandSymmetric => {
            let mut attempts = 0usize;
            while out.len() < count && attempts < count * 20 {
                attempts += 1;
                let p: u16 = rng.gen_range(1024..=65535);
                if !used.insert(p) {
                    continue;
                }
                if let Ok(sock) =
                    UdpSocket::bind(SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), p)).await
                {
                    out.push((Arc::new(sock), p));
                }
            }
        }
    }
    out
}

/// Real-UDP benchmark of Easy(Cone) <-> Hard(RandSymmetric) collision under exact socket & spray parameters.
/// Uses real kernel UDP sockets bound across the full 1024..=65535 space on localhost.
async fn run_real_udp_birthday_trial(
    hard_sockets: usize,
    easy_spray_ports: usize,
    probe_key: [u8; 32],
    seed: u64,
    spray_range: (u16, u16),
) -> (bool, Duration, usize) {
    let mut rng = StdRng::seed_from_u64(seed);
    let started = Instant::now();

    // Easy side: 1 fixed UDP socket
    let easy_sock = Arc::new(UdpSocket::bind("127.0.0.1:0").await.unwrap());
    let easy_addr = easy_sock.local_addr().unwrap();

    // Hard side: `hard_sockets` real UDP sockets distributed uniformly across 1024..=65535
    let hard_socks = bind_sim_nat_wan_sockets(SimNatPolicy::RandSymmetric, hard_sockets, &mut rng).await;
    assert_eq!(
        hard_socks.len(),
        hard_sockets,
        "must bind requested number of real WAN sockets"
    );

    // Track exact NAT Port-Restricted filter: Hard sockets open pinhole to `easy_addr`
    let (hit_tx, mut hit_rx) = tokio::sync::mpsc::channel::<(u16, [u8; 8])>(16);
    let mut hard_tasks = Vec::with_capacity(hard_socks.len());

    for (sock, port) in &hard_socks {
        let mut nonce = [0u8; 8];
        rng.fill_bytes(&mut nonce);
        // Hard side punches Easy side's known public address to open pinhole
        let ping = build_probe(PROBE_PING, nonce, &probe_key);
        let _ = sock.send_to(&ping, easy_addr).await;

        let s = sock.clone();
        let tx = hit_tx.clone();
        let p = *port;
        hard_tasks.push(tokio::spawn(async move {
            let mut buf = [0u8; 128];
            loop {
                match s.recv_from(&mut buf).await {
                    Ok((n, from_raw)) => {
                        let from = unwrap_v4_mapped(from_raw);
                        if from != easy_addr {
                            continue;
                        }
                        if let Some((kind, rx_nonce)) = verify_probe(&buf[..n], &probe_key) {
                            if kind == PROBE_PING {
                                let pong = build_probe(PROBE_PONG, rx_nonce, &probe_key);
                                let _ = s.send_to(&pong, easy_addr).await;
                                let _ = tx.try_send((p, rx_nonce));
                                break;
                            }
                        }
                    }
                    Err(e) => {
                        #[cfg(windows)]
                        if e.raw_os_error() == Some(10054) {
                            continue;
                        }
                        break;
                    }
                }
            }
        }));
    }

    // Easy side sprays `easy_spray_ports` distinct random ports in `spray_range`
    let mut sprayed: HashSet<u16> = HashSet::with_capacity(easy_spray_ports);
    let mut pending_nonces: HashSet<[u8; 8]> = HashSet::with_capacity(easy_spray_ports);
    let mut sent = 0usize;
    let mut won = false;
    let mut recv_buf = [0u8; 128];

    // Send in batches of 32 and poll for PONG immediately (zero wasted packets after hit!)
    while sent < easy_spray_ports && !won {
        for _ in 0..32 {
            if sent >= easy_spray_ports {
                break;
            }
            let p: u16 = loop {
                let cand = rng.gen_range(spray_range.0..=spray_range.1);
                if cand != easy_addr.port() && sprayed.insert(cand) {
                    break cand;
                }
            };
            let mut nonce = [0u8; 8];
            rng.fill_bytes(&mut nonce);
            pending_nonces.insert(nonce);
            let ping = build_probe(PROBE_PING, nonce, &probe_key);
            let dst = SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), p);
            let _ = easy_sock.send_to(&ping, dst).await;
            sent += 1;
        }

        // Drain any replies for up to 2ms
        let drain_until = tokio::time::Instant::now() + Duration::from_millis(2);
        while tokio::time::Instant::now() < drain_until {
            let rem = drain_until.saturating_duration_since(tokio::time::Instant::now());
            match tokio::time::timeout(rem, easy_sock.recv_from(&mut recv_buf)).await {
                Ok(Ok((n, _from))) => {
                    if let Some((kind, rx_nonce)) = verify_probe(&recv_buf[..n], &probe_key) {
                        if kind == PROBE_PONG && pending_nonces.contains(&rx_nonce) {
                            won = true;
                            break;
                        }
                    }
                }
                Ok(Err(_)) => continue,
                Err(_) => break,
            }
        }
    }

    // Final brief drain for last batch in-flight PONG
    if !won {
        let drain_until = tokio::time::Instant::now() + Duration::from_millis(15);
        while tokio::time::Instant::now() < drain_until {
            let rem = drain_until.saturating_duration_since(tokio::time::Instant::now());
            match tokio::time::timeout(rem, easy_sock.recv_from(&mut recv_buf)).await {
                Ok(Ok((n, _from))) => {
                    if let Some((kind, rx_nonce)) = verify_probe(&recv_buf[..n], &probe_key) {
                        if kind == PROBE_PONG && pending_nonces.contains(&rx_nonce) {
                            won = true;
                            break;
                        }
                    }
                }
                Ok(Err(_)) => continue,
                Err(_) => break,
            }
        }
    }

    let _ = hit_rx.try_recv();
    for t in hard_tasks {
        t.abort();
    }
    (won, started.elapsed(), sent)
}

#[tokio::test]
async fn m0_baseline_nat_matrix_and_mux_bench() {
    let probe_key = [0x42u8; 32];
    println!("\n======================================================================");
    println!("  Qlink M0 Real-UDP NAT Matrix & Transport Benchmark (REAL KERNEL UDP)");
    println!("======================================================================");

    // ------------------------------------------------------------------
    // 1) Sequential Symmetric NAT (stride=+2) via build_symmetric_prediction_ports
    // ------------------------------------------------------------------
    let mut seq_rng = StdRng::seed_from_u64(20261206);
    let seq_trials = 20usize;
    let mut seq_wins = 0usize;
    let mut seq_times_ms = Vec::with_capacity(seq_trials);

    for t in 0..seq_trials {
        let t0 = Instant::now();
        let socks = bind_sim_nat_wan_sockets(SimNatPolicy::SeqSymmetric { stride: 2 }, 3, &mut seq_rng).await;
        assert_eq!(socks.len(), 3, "failed to bind 3 sequential test sockets");
        // First 2 ports observed by 2 STUN servers; 3rd port is the actual port allocated for peer!
        let stun1 = SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), socks[0].1);
        let stun2 = SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), socks[1].1);
        let actual_sock = socks[2].0.clone();
        let preds = build_symmetric_prediction_ports(&[stun1, stun2], Some(2));

        let easy = UdpSocket::bind("127.0.0.1:0").await.unwrap();
        let easy_addr = easy.local_addr().unwrap();
        // Hard side sends outbound to easy to open pinhole
        let _ = actual_sock
            .send_to(&build_probe(PROBE_PING, [t as u8; 8], &probe_key), easy_addr)
            .await;

        let responder = tokio::spawn(async move {
            let mut b = [0u8; 128];
            while let Ok((n, from_raw)) = actual_sock.recv_from(&mut b).await {
                if let Some((PROBE_PING, nonce)) = verify_probe(&b[..n], &probe_key) {
                    let _ = actual_sock
                        .send_to(&build_probe(PROBE_PONG, nonce, &probe_key), from_raw)
                        .await;
                    break;
                }
            }
        });

        let nonce = [0xAA, t as u8, 1, 2, 3, 4, 5, 6];
        let ping = build_probe(PROBE_PING, nonce, &probe_key);
        for &cand in preds.iter().take(24) {
            let _ = easy.send_to(&ping, cand).await;
        }
        let mut rbuf = [0u8; 128];
        let deadline = tokio::time::Instant::now() + Duration::from_millis(80);
        let mut hit = false;
        while tokio::time::Instant::now() < deadline {
            let rem = deadline.saturating_duration_since(tokio::time::Instant::now());
            match tokio::time::timeout(rem, easy.recv_from(&mut rbuf)).await {
                Ok(Ok((n, _))) => {
                    if let Some((PROBE_PONG, rx_n)) = verify_probe(&rbuf[..n], &probe_key) {
                        if rx_n == nonce {
                            hit = true;
                            break;
                        }
                    }
                }
                _ => break,
            }
        }
        responder.abort();
        if hit {
            seq_wins += 1;
            seq_times_ms.push(t0.elapsed().as_secs_f64() * 1000.0);
        }
    }
    println!(
        "[NAT-1] Cone <-> SeqSymmetric (stride=+2, 24 pred probes): {}/{} ({:.1}%)",
        seq_wins,
        seq_trials,
        seq_wins as f64 * 100.0 / seq_trials as f64
    );

    // ------------------------------------------------------------------
    // 2) Random Symmetric NAT (N=64,512) under current dev.7 CF background promotion
    //    (single-socket 24-port stride prediction -> cannot hit random port)
    // ------------------------------------------------------------------
    let rand_trials = 20usize;
    let mut bg_dev7_wins = 0usize;
    for t in 0..rand_trials {
        let mut r = StdRng::seed_from_u64(1000 + t as u64);
        let socks = bind_sim_nat_wan_sockets(SimNatPolicy::RandSymmetric, 2, &mut r).await;
        let fake_stun_port = SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), socks[0].1);
        let actual_sock = socks[1].0.clone();

        let (_mux_sock, mux, mut ch) = bind_mux_socket(0).unwrap();
        let easy_addr = SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), mux.local_addr().port());
        let _ = actual_sock
            .send_to(&build_probe(PROBE_PING, [1; 8], &probe_key), easy_addr)
            .await;

        let resp = tokio::spawn(async move {
            let mut b = [0u8; 128];
            while let Ok((n, from_raw)) = actual_sock.recv_from(&mut b).await {
                if let Some((PROBE_PING, nonce)) = verify_probe(&b[..n], &probe_key) {
                    let _ = actual_sock
                        .send_to(&build_probe(PROBE_PONG, nonce, &probe_key), from_raw)
                        .await;
                }
            }
        });

        let mut ctrl = PathMigrationController::new(PathMigrationConfig::default());
        let res = run_p2p_promotion_probe_burst_ex(
            &mux,
            &mut ch.probe_rx,
            &probe_key,
            &[fake_stun_port],
            &mut ctrl,
            Duration::from_millis(25),
            true,
        )
        .await;
        resp.abort();
        if res.is_some() {
            bg_dev7_wins += 1;
        }
    }
    println!(
        "[NAT-2] Cone <-> RandSymmetric (N=64512) dev.7 BG promotion (single-sock 24 pred): {}/{} ({:.1}%)",
        bg_dev7_wins,
        rand_trials,
        bg_dev7_wins as f64 * 100.0 / rand_trials as f64
    );

    // ------------------------------------------------------------------
    // 3) Random Symmetric NAT (N=64,512) Real-UDP Birthday Attack:
    //    dev.7 (96 sockets x 1200 spray in 10240..=65000) vs dev.8 target (256 x 1536 in 1024..=65535)
    // ------------------------------------------------------------------
    let b_trials = 25usize;
    let mut dev7_wins = 0usize;
    let mut dev7_sent_total = 0usize;
    for t in 0..b_trials {
        let (won, _dur, sent) =
            run_real_udp_birthday_trial(96, 1200, probe_key, 5000 + t as u64, (10240, 65000)).await;
        if won {
            dev7_wins += 1;
        }
        dev7_sent_total += sent;
    }
    println!(
        "[NAT-3A] Cone <-> RandSymmetric (N=64512) dev.7 Birthday (96x1200, 10240..65000): {}/{} ({:.1}%), avg_probes={}",
        dev7_wins,
        b_trials,
        dev7_wins as f64 * 100.0 / b_trials as f64,
        dev7_sent_total / b_trials
    );

    let mut dev8_wins = 0usize;
    let mut dev8_sent_total = 0usize;
    for t in 0..b_trials {
        let (won, _dur, sent) =
            run_real_udp_birthday_trial(256, 1536, probe_key, 5000 + t as u64, (1024, 65535)).await;
        if won {
            dev8_wins += 1;
        }
        dev8_sent_total += sent;
    }
    println!(
        "[NAT-3B] Cone <-> RandSymmetric (N=64512) dev.8 Target (256x1536, 1024..65535):  {}/{} ({:.1}%), avg_probes={}",
        dev8_wins,
        b_trials,
        dev8_wins as f64 * 100.0 / b_trials as f64,
        dev8_sent_total / b_trials
    );

    // ------------------------------------------------------------------
    // 4) Real QUIC + MuxUdpSocket UDP Relay Throughput & Relay -> Direct Promotion Gap
    // ------------------------------------------------------------------
    let token = [0x99u8; 16];
    let (relay_addr, relay_task) = spawn_test_udp_relay(token).await;

    let host_id = DeviceIdentity::generate();
    let viewer_id = DeviceIdentity::generate();

    let (h_mux_sock, h_mux, h_ch) = bind_mux_socket(0).unwrap();
    let (v_mux_sock, v_mux, mut v_ch) = bind_mux_socket(0).unwrap();

    let host_direct_addr = SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), h_mux.local_addr().port());

    let h_relay = RelayRoute {
        server_addr: relay_addr,
        session_token: token,
        virtual_peer: RELAY_VIRTUAL_PEER_V4,
    };
    let v_relay = h_relay.clone();

    h_mux.set_logical_peer_alias(
        RELAY_VIRTUAL_PEER_V4,
        PhysicalTarget::UdpRelay(h_relay.clone()),
        Some(h_relay.clone()),
    );
    v_mux.set_logical_peer_alias(
        RELAY_VIRTUAL_PEER_V4,
        PhysicalTarget::UdpRelay(v_relay.clone()),
        Some(v_relay.clone()),
    );
    h_mux.register_with_relay(relay_addr, token).await.unwrap();
    v_mux.register_with_relay(relay_addr, token).await.unwrap();

    let _host_probe_resp = spawn_probe_responder(h_mux.clone(), h_ch.probe_rx, probe_key);

    let runtime = Arc::new(quinn::TokioRuntime);
    let h_ep = quinn::Endpoint::new_with_abstract_socket(
        quinn::EndpointConfig::default(),
        Some(host_id.quic_server_config(Some(viewer_id.public_key_bytes())).unwrap()),
        Arc::new(h_mux_sock),
        runtime.clone(),
    )
    .unwrap();
    let mut v_ep = quinn::Endpoint::new_with_abstract_socket(
        quinn::EndpointConfig::default(),
        None,
        Arc::new(v_mux_sock),
        runtime,
    )
    .unwrap();
    v_ep.set_default_client_config(
        viewer_id
            .quic_client_config(host_id.public_key_bytes())
            .unwrap(),
    );

    let hs_start = Instant::now();
    let accept_fut = async { h_ep.accept().await.unwrap().await.unwrap() };
    let connect_fut = async {
        v_ep.connect(RELAY_VIRTUAL_PEER_V4, "qlink.host")
            .unwrap()
            .await
            .unwrap()
    };
    let (h_conn, v_conn) = tokio::join!(accept_fut, connect_fut);
    let quic_relay_hs_ms = hs_start.elapsed().as_secs_f64() * 1000.0;

    // Throughput benchmark over UDP Relay: send 2000 x 1100B QUIC datagrams
    let total_pkts = 2000usize;
    let payload = bytes::Bytes::from(vec![0x5Au8; 1100]);
    let v_rx_conn = v_conn.clone();
    let recv_task = tokio::spawn(async move {
        let mut rx = 0usize;
        let deadline = tokio::time::Instant::now() + Duration::from_secs(3);
        while rx < total_pkts && tokio::time::Instant::now() < deadline {
            match tokio::time::timeout(Duration::from_millis(200), v_rx_conn.read_datagram()).await {
                Ok(Ok(_)) => rx += 1,
                _ => break,
            }
        }
        rx
    });

    let tx_start = Instant::now();
    for _ in 0..total_pkts {
        let _ = h_conn.send_datagram(payload.clone());
    }
    let rx_relay = recv_task.await.unwrap();
    let relay_elapsed = tx_start.elapsed();
    let relay_pps = rx_relay as f64 / relay_elapsed.as_secs_f64().max(0.0001);
    let relay_mbps = (rx_relay * 1100 * 8) as f64 / (relay_elapsed.as_secs_f64().max(0.0001) * 1_000_000.0);

    // Promote Relay -> Direct P2P live via PathMigrationController
    let prom_start = Instant::now();
    let mut ctrl = PathMigrationController::new(PathMigrationConfig::default());
    let promoted = run_p2p_promotion_probe_burst_ex(
        &v_mux,
        &mut v_ch.probe_rx,
        &probe_key,
        &[host_direct_addr],
        &mut ctrl,
        Duration::from_millis(150),
        false,
    )
    .await;
    assert!(promoted.is_some(), "live Relay -> Direct promotion must succeed");
    let prom_ms = prom_start.elapsed().as_secs_f64() * 1000.0;

    // Host flips outbound alias to Direct too (simulating SwitchPath control message)
    let v_direct_addr = SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), v_mux.local_addr().port());
    h_mux.switch_alias_with_dual_send(
        PhysicalTarget::Direct(v_direct_addr),
        Duration::from_millis(200),
    );

    // Direct throughput benchmark: 2000 x 1100B QUIC datagrams
    let v_rx_conn2 = v_conn.clone();
    let recv_task2 = tokio::spawn(async move {
        let mut rx = 0usize;
        let deadline = tokio::time::Instant::now() + Duration::from_secs(3);
        while rx < total_pkts && tokio::time::Instant::now() < deadline {
            match tokio::time::timeout(Duration::from_millis(200), v_rx_conn2.read_datagram()).await {
                Ok(Ok(_)) => rx += 1,
                _ => break,
            }
        }
        rx
    });
    let tx_start2 = Instant::now();
    for _ in 0..total_pkts {
        let _ = h_conn.send_datagram(payload.clone());
    }
    let rx_direct = recv_task2.await.unwrap();
    let direct_elapsed = tx_start2.elapsed();
    let direct_pps = rx_direct as f64 / direct_elapsed.as_secs_f64().max(0.0001);
    let direct_mbps =
        (rx_direct * 1100 * 8) as f64 / (direct_elapsed.as_secs_f64().max(0.0001) * 1_000_000.0);

    // Verify PortRestricted filtering helper compiles & runs cleanly
    let _pr_check = SimPortRestrictedNode::spawn(v_direct_addr, None).await.unwrap();
    _pr_check.allow_outbound_to(host_direct_addr).await;

    // Verify M4 Relay QAD observed-address echo populated automatically from 17B registration!
    tokio::time::sleep(Duration::from_millis(20)).await;
    assert!(
        v_mux.relay_observed_addr().is_some(),
        "M4 Relay QAD echo must populate relay_observed_addr() on registration"
    );

    // M1+M2 End-to-End Live Dual-Socket Background Birthday Promotion over active QUIC session!
    // Switch back to Relay first, then run real background HardOpener (Host) + EasySprayer (Viewer)
    // and verify: (a) direct_slot promotes cleanly, (b) relay_slot stays untouched, (c) QUIC flows with 0 reconnects!
    let host_orig_relay_local = h_mux.relay_local_addr();
    h_mux.switch_alias_with_dual_send(PhysicalTarget::UdpRelay(h_relay.clone()), Duration::ZERO);
    v_mux.switch_alias_with_dual_send(PhysicalTarget::UdpRelay(v_relay.clone()), Duration::ZERO);

    let bg_start = Instant::now();
    let v_easy_for_bg = SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), v_mux.local_addr().port());
    let bg_cfg = BgBirthdayConfig {
        hard_sockets: 64,
        easy_spray_ports: 256,
        pacing_pps: 2000,
        confirm_wins: 2,
        timeout: Duration::from_secs(3),
        round_seed: 20261207,
        port_min: 1024,
        port_max: 65535,
    };
    let (h_bg_win, v_bg_win) = tokio::join!(
        run_bg_birthday_hard_opener(h_mux.clone(), probe_key, vec![v_easy_for_bg], bg_cfg.clone(), None),
        run_bg_birthday_easy_sprayer(
            v_mux.clone(),
            &mut v_ch.probe_rx,
            probe_key,
            Ipv4Addr::LOCALHOST,
            &[],
            None,
            bg_cfg,
            None,
        )
    );
    let h_win = h_bg_win.expect("M2 HardOpener must win live background birthday");
    let v_win = v_bg_win.expect("M2 EasySprayer must win live background birthday");
    assert!(h_mux.has_dedicated_direct_socket());
    assert_eq!(h_mux.relay_local_addr(), host_orig_relay_local);
    let bg_prom_ms = bg_start.elapsed().as_secs_f64() * 1000.0;

    // Hot-cutover both sides with 200ms true Dual-Socket overlap (direct_slot + relay_slot)
    h_mux.switch_alias_with_dual_send(
        PhysicalTarget::Direct(h_win.peer_addr),
        Duration::from_millis(200),
    );
    v_mux.switch_alias_with_dual_send(
        PhysicalTarget::Direct(v_win.peer_addr),
        Duration::from_millis(200),
    );

    // Send 100 QUIC datagrams right across the live dual-socket birthday cutover
    let v_rx_conn3 = v_conn.clone();
    let recv_task3 = tokio::spawn(async move {
        let mut rx = 0usize;
        let deadline = tokio::time::Instant::now() + Duration::from_secs(2);
        while rx < 100 && tokio::time::Instant::now() < deadline {
            match tokio::time::timeout(Duration::from_millis(150), v_rx_conn3.read_datagram()).await {
                Ok(Ok(_)) => rx += 1,
                _ => break,
            }
        }
        rx
    });
    for _ in 0..100 {
        let _ = h_conn.send_datagram(payload.clone());
    }
    let rx_post_bg = recv_task3.await.unwrap();
    assert!(
        rx_post_bg >= 95,
        "live QUIC datagrams must survive dual-socket birthday cutover, got {rx_post_bg}/100"
    );

    // Simulate a real Direct blackhole AFTER the 200ms dual-send overlap finishes, and verify
    // unilateral blackhole self-rescue STILL works via the preserved `relay_slot`!
    h_mux.switch_alias_with_dual_send(
        PhysicalTarget::Direct(SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 1)),
        Duration::ZERO,
    );
    tokio::time::sleep(Duration::from_millis(250)).await;
    v_mux.mark_outbound_tx();
    tokio::time::sleep(Duration::from_millis(450)).await;
    let rescue = ctrl.evaluate_health_with_rtt(&v_mux, 5.0);
    assert!(
        matches!(rescue, MigrationAction::UnilateralRelayRescue { .. }),
        "expected unilateral relay rescue after >400ms LAN silence, got {rescue:?}"
    );

    println!(
        "[MUX-1] QUIC over UDP Relay handshake: {:.2} ms (QAD observed={:?})",
        quic_relay_hs_ms,
        v_mux.relay_observed_addr()
    );
    println!(
        "[MUX-2] UDP Relay datagram burst: rx={}/{} in {:.2}ms ({:.0} pps, {:.1} Mbps)",
        rx_relay,
        total_pkts,
        relay_elapsed.as_secs_f64() * 1000.0,
        relay_pps,
        relay_mbps
    );
    println!(
        "[MUX-3] Live Relay -> Direct hot promotion: {:.2} ms (0 reconnects)",
        prom_ms
    );
    println!(
        "[MUX-4] Direct P2P datagram burst: rx={}/{} in {:.2}ms ({:.0} pps, {:.1} Mbps)",
        rx_direct,
        total_pkts,
        direct_elapsed.as_secs_f64() * 1000.0,
        direct_pps,
        direct_mbps
    );
    println!(
        "[MUX-5] M1+M2 Live Dual-Socket BG Birthday promotion: {:.2} ms (relay_slot preserved=true, post-cutover rx={}/100)",
        bg_prom_ms,
        rx_post_bg
    );
    println!("======================================================================\n");

    relay_task.abort();
}
