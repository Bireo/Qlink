//! Independent Black-Box Acceptance Tests for R1, R2, and R4 (`Qlink v2.2.8` Gate 1).
//!
//! Verifies observable end-to-end behavior against `ORIGINAL_REQUEST.md` and `SPEC.md`:
//! 1. R1 Fast-Connect: sub-second (`< 1000ms`) direct P2P connect + control/input/video roundtrip
//!    over IPv4, IPv6 (`[::1]`), and Dual-Stack Hub endpoints.
//! 2. R2 Assisted-Punching (`allow_pure_relay = false`): forces `assist_only` bootstrap on real
//!    `qlink-hub`, verifies `relay_bytes_total == 0`, bootstrap traffic `<= 40 KiB` (within
//!    `128 KiB / 12s`), clean `SwitchPath` + `SwitchPathAck` promotion, `assist_bootstrap_only`
//!    cleared, and real bidirectional control + video frame delivery post-promotion.
//! 3. R4 Sustained Multi-Frame Video + Audio + Input Roundtrip under RLNC (`0x12`) + Dynamic
//!    Kill-Switch responsiveness & static `OnceLock`/`LazyLock` audit across core modules and
//!    all `QLINK_*` Kill-Switches.

use qlink_core::host::{run_host_agent, HostAgentConfig, HostDirectLanListener};
use qlink_core::viewer::{ViewerConnectOptions, ViewerSession};
use qlink_core::{DeviceIdentity, FrameMeta, RouteKind};
use qlink_hub::{start_hub, start_hub_with_store, HubArgs};
use qlink_media::fec::FrameTelemetryV2;
use qlink_net::lan_discovery::parse_direct_lan_target;
use qlink_proto::control::{
    ControlMessage, ControlPayload, CursorShape, Hello, InputEvent, InputKind, KeyEvent,
    MouseMoveAbs, SessionRole, VideoCodec,
};
use qlink_proto::media::MEDIA_AUDIO_ADPCM;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use std::path::PathBuf;
use std::sync::Mutex;
use std::time::{Duration, Instant};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::sync::mpsc;

static ACCEPTANCE_ENV_LOCK: Mutex<()> = Mutex::new(());

struct EnvGuard {
    key: &'static str,
    prev: Option<String>,
}

impl EnvGuard {
    fn set(key: &'static str, val: Option<&str>) -> Self {
        let prev = std::env::var(key).ok();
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

async fn fetch_hub_health_json(ws_addr: SocketAddr) -> serde_json::Value {
    let mut sock = tokio::net::TcpStream::connect(ws_addr).await.unwrap();
    let host_hdr = if ws_addr.is_ipv6() {
        format!("[{}]:{}", ws_addr.ip(), ws_addr.port())
    } else {
        ws_addr.to_string()
    };
    let req = format!("GET /health HTTP/1.1\r\nHost: {host_hdr}\r\nConnection: close\r\n\r\n");
    sock.write_all(req.as_bytes()).await.unwrap();
    let mut raw = Vec::new();
    sock.read_to_end(&mut raw).await.unwrap();
    let text = String::from_utf8_lossy(&raw);
    let body = text.split("\r\n\r\n").nth(1).expect("HTTP body in /health");
    serde_json::from_str(body).expect("valid JSON in /health")
}

async fn verify_bidirectional_control_input_and_video(
    viewer: &mut ViewerSession,
    host_peer: &mut qlink_core::host::HostPeer,
    frame_id: u32,
) {
    // 1. Viewer -> Host reliable InputEvent over QUIC Stream 0
    viewer
        .send_input(InputEvent {
            event: Some(InputKind::MouseAbs(MouseMoveAbs {
                x: 0.37,
                y: 0.63,
                seq: frame_id,
            })),
        })
        .await
        .unwrap();
    let got_input = tokio::time::timeout(Duration::from_secs(3), async {
        while let Some(msg) = host_peer.recv_control().await {
            if let Some(ControlPayload::Input(ev)) = msg.payload {
                return Some(ev);
            }
        }
        None
    })
    .await
    .unwrap()
    .expect("host must receive Viewer InputEvent");
    match got_input.event {
        Some(InputKind::MouseAbs(m)) => {
            assert!((m.x - 0.37).abs() < 1e-4);
            assert!((m.y - 0.63).abs() < 1e-4);
        }
        other => panic!("unexpected input event: {other:?}"),
    }

    // 2. Host -> Viewer control message
    host_peer
        .send_control(ControlMessage {
            seq: frame_id as u64,
            ts_ms: 0,
            payload: Some(ControlPayload::Cursor(CursorShape {
                shape_id: (500 + frame_id) as u64,
                width: 8,
                height: 8,
                hot_x: 1,
                hot_y: 1,
                visible: true,
                rgba_or_png: vec![0xAAu8; 8 * 8 * 4],
            })),
        })
        .await
        .unwrap();
    let got_ctrl = tokio::time::timeout(Duration::from_secs(3), async {
        while let Some(msg) = viewer.recv_control().await {
            if let Some(ControlPayload::Cursor(c)) = msg.payload {
                return Some(c);
            }
        }
        None
    })
    .await
    .unwrap()
    .expect("viewer must receive Host CursorShape control message");
    assert_eq!(got_ctrl.shape_id, (500 + frame_id) as u64);

    // 3. Host -> Viewer multi-shard FEC video frame
    let payload: Vec<u8> = (0..14_336).map(|i| ((i * 31 + 13) % 251) as u8).collect();
    host_peer
        .video_sender()
        .send_video_frame_paced(
            &payload,
            FrameMeta {
                codec: 2,
                display_index: 0,
                frame_id,
                rtp_ts_90k: frame_id * 1500,
                keyframe: true,
                new_frame: true,
            },
        )
        .await
        .unwrap();
    let rx_frame = tokio::time::timeout(Duration::from_secs(3), viewer.recv_video_frame())
        .await
        .unwrap()
        .expect("viewer must reconstruct multi-shard video frame");
    assert_eq!(rx_frame.frame_id, frame_id);
    assert!(rx_frame.keyframe);
    assert_eq!(rx_frame.data.as_ref(), payload.as_slice());
}

#[tokio::test]
async fn r1_fast_connect_ipv4_direct_p2p_under_1000ms() {
    let (bound, _hub_task) = start_hub(HubArgs {
        ws_bind: "127.0.0.1:0".parse().unwrap(),
        stun_bind: "127.0.0.1:0".parse().unwrap(),
        relay_bind: "127.0.0.1:0".parse().unwrap(),
        public_host: "127.0.0.1".into(),
        relay_max_mbps: 100,
    })
    .await
    .unwrap();

    let hub_ws_url = format!("ws://{}/ws", bound.ws_addr);
    let host_id = DeviceIdentity::generate();
    let viewer_id = DeviceIdentity::generate();

    let (peer_tx, mut peer_rx) = mpsc::channel(4);
    let host_agent = tokio::spawn(run_host_agent(
        host_id.clone(),
        HostAgentConfig {
            hub_ws_url: hub_ws_url.clone(),
            hostname: "R1-IPv4-Host".into(),
            os_name: "windows".into(),
            p2p_grace: Duration::from_millis(1200),
        },
        peer_tx,
    ));
    tokio::time::sleep(Duration::from_millis(150)).await;

    let t0 = Instant::now();
    let mut viewer = ViewerSession::connect_with_policy_and_stage(
        &viewer_id,
        ViewerConnectOptions {
            hub_ws_url,
            stun_addr: Some(bound.stun_addr),
            target_device_id: host_id.device_id.clone(),
            force_relay: false,
            allow_cf_relay: false,
            p2p_grace: Duration::from_millis(1200),
        },
        false,
        false,
        false,
        None,
    )
    .await
    .expect("R1 IPv4 direct P2P connect must succeed");
    let connect_ms = t0.elapsed().as_secs_f64() * 1000.0;
    println!("[R1 IPv4] connect_ms={connect_ms:.2} route={:?}", viewer.path.route);

    assert!(
        connect_ms < 1000.0,
        "R1 IPv4 fast-connect must complete < 1000ms, took {connect_ms:.2}ms"
    );
    assert_ne!(viewer.path.route, RouteKind::RelayBackup);

    let mut host_peer = tokio::time::timeout(Duration::from_secs(3), peer_rx.recv())
        .await
        .unwrap()
        .expect("host must accept peer");
    assert_ne!(host_peer.path.route, RouteKind::RelayBackup);

    verify_bidirectional_control_input_and_video(&mut viewer, &mut host_peer, 1).await;

    viewer.close();
    host_peer.close();
    host_agent.abort();
}

#[tokio::test]
async fn r1_fast_connect_ipv6_loopback_and_dual_stack_under_1000ms() {
    // Part A: Zero-Hub Direct IPv6 `[::1]` E2EE QUIC connect + roundtrip
    let host_id = DeviceIdentity::generate();
    let viewer_id = DeviceIdentity::generate();
    let (peer_tx, mut peer_rx) = mpsc::channel(4);
    let listener = HostDirectLanListener::bind(
        host_id,
        0,
        None,
        None,
        Ipv4Addr::LOCALHOST,
        "R1V6ACC".into(),
        peer_tx,
    )
    .await
    .expect("HostDirectLanListener::bind dual-stack socket");

    let target_v6_str = format!("[::1]:{}", listener.local_quic_addr().port());
    let target_v6 = parse_direct_lan_target(&target_v6_str, "R1V6ACC")
        .expect("parse_direct_lan_target must accept IPv6 [::1]");
    assert!(target_v6.addr.is_ipv6());

    let t0_v6 = Instant::now();
    let mut viewer_v6 = ViewerSession::connect_direct_lan(&viewer_id, target_v6)
        .await
        .expect("ViewerSession::connect_direct_lan over IPv6 [::1] must succeed");
    let direct_v6_ms = t0_v6.elapsed().as_secs_f64() * 1000.0;
    println!("[R1 IPv6 Direct] connect_ms={direct_v6_ms:.2} route={:?}", viewer_v6.path.route);
    assert!(
        direct_v6_ms < 1000.0,
        "R1 IPv6 direct connect must complete < 1000ms, took {direct_v6_ms:.2}ms"
    );
    assert_eq!(viewer_v6.path.route, RouteKind::LanDirect);

    let mut host_v6 = tokio::time::timeout(Duration::from_secs(3), peer_rx.recv())
        .await
        .unwrap()
        .expect("host must accept IPv6 peer");
    verify_bidirectional_control_input_and_video(&mut viewer_v6, &mut host_v6, 10).await;
    viewer_v6.close();
    host_v6.close();
    drop(listener);

    // Part B: IPv6 `[::1]` Hub WS Signaling + IPv6 STUN + Direct P2P connect
    let (bound_v6, _hub_v6_task) = start_hub(HubArgs {
        ws_bind: "[::1]:0".parse().unwrap(),
        stun_bind: "[::1]:0".parse().unwrap(),
        relay_bind: "[::1]:0".parse().unwrap(),
        public_host: "::1".into(),
        relay_max_mbps: 100,
    })
    .await
    .expect("start_hub on [::1]:0 must succeed");

    let ws_v6_url = format!("ws://[{}]:{}/ws", bound_v6.ws_addr.ip(), bound_v6.ws_addr.port());
    let host2_id = DeviceIdentity::generate();
    let viewer2_id = DeviceIdentity::generate();
    let (peer2_tx, mut peer2_rx) = mpsc::channel(4);
    let host2_agent = tokio::spawn(run_host_agent(
        host2_id.clone(),
        HostAgentConfig {
            hub_ws_url: ws_v6_url.clone(),
            hostname: "R1-IPv6-Hub-Host".into(),
            os_name: "windows".into(),
            p2p_grace: Duration::from_millis(1200),
        },
        peer2_tx,
    ));
    tokio::time::sleep(Duration::from_millis(150)).await;

    let t0_hub_v6 = Instant::now();
    let mut viewer2 = ViewerSession::connect_with_policy_and_stage(
        &viewer2_id,
        ViewerConnectOptions {
            hub_ws_url: ws_v6_url,
            stun_addr: Some(bound_v6.stun_addr),
            target_device_id: host2_id.device_id.clone(),
            force_relay: false,
            allow_cf_relay: false,
            p2p_grace: Duration::from_millis(1200),
        },
        false,
        false,
        false,
        None,
    )
    .await
    .expect("R1 Hub-signaled IPv6 [::1] connect must succeed");
    let hub_v6_ms = t0_hub_v6.elapsed().as_secs_f64() * 1000.0;
    println!("[R1 IPv6 Hub] connect_ms={hub_v6_ms:.2} route={:?}", viewer2.path.route);
    assert!(
        hub_v6_ms < 1000.0,
        "R1 IPv6 Hub-signaled fast-connect must complete < 1000ms, took {hub_v6_ms:.2}ms"
    );
    assert_ne!(viewer2.path.route, RouteKind::RelayBackup);

    let mut host2 = tokio::time::timeout(Duration::from_secs(3), peer2_rx.recv())
        .await
        .unwrap()
        .expect("host2 must accept IPv6 Hub peer");
    verify_bidirectional_control_input_and_video(&mut viewer2, &mut host2, 11).await;
    viewer2.close();
    host2.close();
    host2_agent.abort();

    // Part C: Dual-stack wildcard Hub (`0.0.0.0:0` -> `[::]:port` UDP STUN/Relay) + IPv6 STUN probe target
    let (bound_ds, _hub_ds_task) = start_hub(HubArgs {
        ws_bind: "127.0.0.1:0".parse().unwrap(),
        stun_bind: "0.0.0.0:0".parse().unwrap(),
        relay_bind: "0.0.0.0:0".parse().unwrap(),
        public_host: "127.0.0.1".into(),
        relay_max_mbps: 100,
    })
    .await
    .expect("start_hub dual-stack wildcard must succeed");

    let ds_ws_url = format!("ws://{}/ws", bound_ds.ws_addr);
    let stun_v6_loopback = SocketAddr::new(IpAddr::V6(Ipv6Addr::LOCALHOST), bound_ds.stun_addr.port());
    let host3_id = DeviceIdentity::generate();
    let viewer3_id = DeviceIdentity::generate();
    let (peer3_tx, mut peer3_rx) = mpsc::channel(4);
    let host3_agent = tokio::spawn(run_host_agent(
        host3_id.clone(),
        HostAgentConfig {
            hub_ws_url: ds_ws_url.clone(),
            hostname: "R1-DualStack-Host".into(),
            os_name: "windows".into(),
            p2p_grace: Duration::from_millis(1200),
        },
        peer3_tx,
    ));
    tokio::time::sleep(Duration::from_millis(150)).await;

    let t0_ds = Instant::now();
    let mut viewer3 = ViewerSession::connect_with_policy_and_stage(
        &viewer3_id,
        ViewerConnectOptions {
            hub_ws_url: ds_ws_url,
            stun_addr: Some(stun_v6_loopback),
            target_device_id: host3_id.device_id.clone(),
            force_relay: false,
            allow_cf_relay: false,
            p2p_grace: Duration::from_millis(1200),
        },
        false,
        false,
        false,
        None,
    )
    .await
    .expect("R1 Dual-Stack (IPv4 WS + IPv6 STUN on dual-stack Hub socket) must succeed");
    let ds_ms = t0_ds.elapsed().as_secs_f64() * 1000.0;
    println!("[R1 Dual-Stack] connect_ms={ds_ms:.2} route={:?}", viewer3.path.route);
    assert!(
        ds_ms < 1000.0,
        "R1 Dual-Stack fast-connect must complete < 1000ms, took {ds_ms:.2}ms"
    );
    assert_ne!(viewer3.path.route, RouteKind::RelayBackup);

    let mut host3 = tokio::time::timeout(Duration::from_secs(3), peer3_rx.recv())
        .await
        .unwrap()
        .expect("host3 must accept dual-stack peer");
    verify_bidirectional_control_input_and_video(&mut viewer3, &mut host3, 12).await;
    viewer3.close();
    host3.close();
    host3_agent.abort();
}

#[tokio::test]
async fn r2_assisted_punch_allow_pure_relay_false_promotes_and_streams_cleanly() {
    let tmp_path = std::env::temp_dir().join(format!(
        "qlink_r2_accept_{}_{}.json",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos()
    ));
    let store = qlink_hub::accounts::AccountStore::open(Some(tmp_path.clone())).unwrap();
    store.set_allow_pure_relay(false).unwrap();
    drop(store);

    let (bound, _hub_task) = start_hub_with_store(
        HubArgs {
            ws_bind: "127.0.0.1:0".parse().unwrap(),
            stun_bind: "127.0.0.1:0".parse().unwrap(),
            relay_bind: "127.0.0.1:0".parse().unwrap(),
            public_host: "127.0.0.1".into(),
            relay_max_mbps: 100,
        },
        Some(tmp_path.clone()),
    )
    .await
    .unwrap();

    let hub_ws_url = format!("ws://{}/ws", bound.ws_addr);
    let host_id = DeviceIdentity::generate();
    let viewer_id = DeviceIdentity::generate();

    // Verify force_relay=true is strictly rejected when allow_pure_relay=false
    let force_err = ViewerSession::connect_with_policy_and_stage(
        &viewer_id,
        ViewerConnectOptions {
            hub_ws_url: hub_ws_url.clone(),
            stun_addr: Some(bound.stun_addr),
            target_device_id: host_id.device_id.clone(),
            force_relay: true,
            allow_cf_relay: false,
            p2p_grace: Duration::from_millis(500),
        },
        false,
        false,
        false,
        None,
    )
    .await
    .err()
    .expect("force_relay=true must fail when allow_pure_relay=false");
    assert!(force_err.to_string().contains("维护中"));

    // Force Phase 0 into assist_only bootstrap (p2p_grace = ZERO) on Host & Viewer
    let (peer_tx, mut peer_rx) = mpsc::channel(4);
    let host_agent = tokio::spawn(run_host_agent(
        host_id.clone(),
        HostAgentConfig {
            hub_ws_url: hub_ws_url.clone(),
            hostname: "R2-Assist-Host".into(),
            os_name: "windows".into(),
            p2p_grace: Duration::ZERO,
        },
        peer_tx,
    ));
    tokio::time::sleep(Duration::from_millis(150)).await;

    let (ready_tx, ready_rx) = tokio::sync::oneshot::channel();
    tokio::spawn(async move {
        if let Ok(Some(hp)) = tokio::time::timeout(Duration::from_secs(5), peer_rx.recv()).await {
            if hp.path.route == RouteKind::RelayBackup {
                // While Host is still in assist_bootstrap_only on Relay, video frames MUST be gated (0 sent)
                let pre_sent = hp
                    .video_sender()
                    .send_video_frame_paced(
                        &vec![0x11u8; 18 * 1024],
                        FrameMeta {
                            codec: 2,
                            display_index: 0,
                            frame_id: 901,
                            rtp_ts_90k: 0,
                            keyframe: true,
                            new_frame: true,
                        },
                    )
                    .await
                    .unwrap();
                assert_eq!(
                    pre_sent, 0,
                    "Host must suppress video over Hub while assist_bootstrap_only == true"
                );
            }
            let _ = ready_tx.send(hp);
        }
    });

    let t0 = Instant::now();
    let mut viewer = ViewerSession::connect_with_policy_and_stage(
        &viewer_id,
        ViewerConnectOptions {
            hub_ws_url,
            stun_addr: Some(bound.stun_addr),
            target_device_id: host_id.device_id.clone(),
            force_relay: false,
            allow_cf_relay: false,
            p2p_grace: Duration::ZERO,
        },
        false,
        false,
        false,
        None,
    )
    .await
    .expect("R2 assist_bootstrap_only must promote cleanly via SwitchPath + SwitchPathAck");
    let promo_ms = t0.elapsed().as_secs_f64() * 1000.0;

    assert!(promo_ms < 6000.0, "R2 promotion must complete < 6s, took {promo_ms:.2}ms");
    assert_ne!(viewer.path.route, RouteKind::RelayBackup);
    assert!(
        viewer.mux_handle().relay_route().is_none(),
        "Viewer must release Hub relay_route after SwitchPathAck"
    );

    let mut host_peer = tokio::time::timeout(Duration::from_secs(3), ready_rx)
        .await
        .unwrap()
        .expect("HostPeer must be accepted");

    let rel_dl = Instant::now() + Duration::from_millis(800);
    while Instant::now() < rel_dl {
        if host_peer.mux_handle().relay_route().is_none()
            && host_peer.current_route() != RouteKind::RelayBackup
        {
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert_ne!(host_peer.current_route(), RouteKind::RelayBackup);
    assert!(host_peer.mux_handle().relay_route().is_none());

    let health = fetch_hub_health_json(bound.ws_addr).await;
    let relay_bytes_total = health["relay_bytes_total"].as_u64().unwrap_or(u64::MAX);
    let assist_bytes_total = health["assist_bytes_total"].as_u64().unwrap_or(u64::MAX);
    println!(
        "[R2 Assist] promo_ms={promo_ms:.2} relay_bytes_total={relay_bytes_total} assist_bytes_total={assist_bytes_total}"
    );
    assert_eq!(health["allow_pure_relay"], false);
    assert_eq!(relay_bytes_total, 0, "Hub relay_bytes_total must remain 0");
    assert!(
        assist_bytes_total <= 40 * 1024,
        "bootstrap assist_bytes_total must stay <= 40 KiB (got {assist_bytes_total})"
    );

    // Post-promotion: bidirectional input + control + video frame MUST succeed!
    verify_bidirectional_control_input_and_video(&mut viewer, &mut host_peer, 21).await;

    viewer.close();
    host_peer.close();
    host_agent.abort();
    let _ = std::fs::remove_file(&tmp_path);
}

#[tokio::test]
async fn r4_sustained_rlnc_video_audio_input_and_dynamic_kill_switches() {
    let _env_lock = ACCEPTANCE_ENV_LOCK.lock().unwrap();
    let _g_fec = EnvGuard::set("QLINK_FEC_MODE", None);
    let _g_ltr = EnvGuard::set("QLINK_DISABLE_LTR", None);

    let (bound, _hub_task) = start_hub(HubArgs {
        ws_bind: "127.0.0.1:0".parse().unwrap(),
        stun_bind: "127.0.0.1:0".parse().unwrap(),
        relay_bind: "127.0.0.1:0".parse().unwrap(),
        public_host: "127.0.0.1".into(),
        relay_max_mbps: 100,
    })
    .await
    .unwrap();

    let hub_ws_url = format!("ws://{}/ws", bound.ws_addr);
    let host_id = DeviceIdentity::generate();
    let viewer_id = DeviceIdentity::generate();
    let (peer_tx, mut peer_rx) = mpsc::channel(4);
    let host_agent = tokio::spawn(run_host_agent(
        host_id.clone(),
        HostAgentConfig {
            hub_ws_url: hub_ws_url.clone(),
            hostname: "R4-Sustained-Host".into(),
            os_name: "windows".into(),
            p2p_grace: Duration::from_millis(1200),
        },
        peer_tx,
    ));
    tokio::time::sleep(Duration::from_millis(150)).await;

    let mut viewer = ViewerSession::connect_with_policy_and_stage(
        &viewer_id,
        ViewerConnectOptions {
            hub_ws_url,
            stun_addr: Some(bound.stun_addr),
            target_device_id: host_id.device_id.clone(),
            force_relay: false,
            allow_cf_relay: false,
            p2p_grace: Duration::from_millis(1200),
        },
        false,
        false,
        false,
        None,
    )
    .await
    .expect("R4 direct connect must succeed");

    let mut host_peer = tokio::time::timeout(Duration::from_secs(3), peer_rx.recv())
        .await
        .unwrap()
        .expect("host must accept peer");

    // Negotiate Sliding RLNC v1 via Hello
    viewer
        .send_control(ControlPayload::Hello(Hello {
            client_version: "2.2.8-r4-accept".into(),
            platform: "windows".into(),
            codecs: vec![VideoCodec::H265 as i32, VideoCodec::H264 as i32],
            supports_444: false,
            max_fps: 120,
            max_width: 2560,
            max_height: 1440,
            protocol_version: 2,
            supports_hw_cursor_passthrough: true,
            supports_nv12_srv_shader: false,
            supports_fast_input_v2: true,
            hevc_444_decode: false,
            requested_role: SessionRole::Controller as i32,
            sender_name: "R4AcceptanceViewer".into(),
            supports_opus_audio: false,
            capabilities: None,
            force_takeover: false,
            cellular_network: false,
            supports_sliding_rlnc_v1: true,
        }))
        .await
        .unwrap();

    let hello_dl = Instant::now() + Duration::from_secs(2);
    while Instant::now() < hello_dl && !host_peer.is_sliding_rlnc_enabled() {
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert!(
        host_peer.is_sliding_rlnc_enabled(),
        "HostPeer must negotiate Sliding RLNC v1 on Hello"
    );

    // Sustained 30 multi-shard frames (IDRs + P-frames) + 20 audio datagrams + 20 inputs + fast mouse
    let sender = host_peer.video_sender();
    let mut video_rx = viewer.take_video_rx();
    let mut audio_rx = viewer.take_audio_rx().expect("viewer audio_rx");
    let mut fast_mouse_rx = host_peer.take_fast_mouse_rx();

    for i in 1..=20u32 {
        viewer
            .send_input(InputEvent {
                event: Some(InputKind::Key(KeyEvent {
                    vk_code: 0x41 + (i % 26),
                    scan_code: 0x1E,
                    pressed: i % 2 == 1,
                    extended: false,
                    input_seq: 0,
                })),
            })
            .await
            .unwrap();
    }
    viewer.send_mouse_abs_fast(0.75, 0.25).unwrap();

    let mut received_keys = 0u32;
    let input_dl = Instant::now() + Duration::from_secs(3);
    while received_keys < 20 && Instant::now() < input_dl {
        if let Ok(Some(msg)) =
            tokio::time::timeout(Duration::from_millis(300), host_peer.recv_control()).await
        {
            if let Some(ControlPayload::Input(ev)) = msg.payload {
                if let Some(InputKind::Key(k)) = ev.event {
                    received_keys += 1;
                    assert_eq!(k.vk_code, 0x41 + (received_keys % 26));
                }
            }
        }
    }
    assert_eq!(received_keys, 20, "all 20 ordered inputs must arrive");

    let fm = tokio::time::timeout(Duration::from_secs(1), fast_mouse_rx.changed()).await;
    assert!(fm.is_ok(), "fast mouse datagram must arrive");

    for fid in 1..=30u32 {
        let is_kf = fid == 1 || fid == 16;
        let size = if is_kf { 22_000 } else { 6_500 };
        let frame_bytes: Vec<u8> = (0..size)
            .map(|idx| ((idx * 17 + fid as usize) % 247) as u8)
            .collect();
        sender
            .send_video_frame_v2_paced(
                &frame_bytes,
                FrameMeta {
                    codec: 2,
                    display_index: 0,
                    frame_id: fid,
                    rtp_ts_90k: fid * 1500,
                    keyframe: is_kf,
                    new_frame: true,
                },
                FrameTelemetryV2 {
                    protocol_v2: true,
                    cap_delta_10us: 50,
                    enc_delta_10us: 120,
                    send_ts_ms_low: (fid as u16) * 8,
                    session_clock_us: (fid as u32) * 8_333,
                    ..Default::default()
                },
            )
            .await
            .unwrap();

        let got = tokio::time::timeout(Duration::from_secs(3), video_rx.recv())
            .await
            .unwrap()
            .expect("sustained RLNC video frame must reconstruct");
        assert_eq!(got.frame_id, fid);
        assert_eq!(got.data.as_ref(), frame_bytes.as_slice());

        if fid <= 20 {
            let audio = vec![(fid as u8).wrapping_mul(11); 480];
            host_peer
                .send_audio_packet(MEDIA_AUDIO_ADPCM, fid, fid * 960, &audio)
                .unwrap();
            let got_a = tokio::time::timeout(Duration::from_secs(2), audio_rx.recv())
                .await
                .unwrap()
                .expect("audio datagram must arrive");
            assert_eq!(got_a.seq, fid);
            assert_eq!(got_a.payload.as_ref(), audio.as_slice());
        }
    }

    // Dynamic Kill-Switch check: live toggle QLINK_FEC_MODE & QLINK_DISABLE_LTR without restart
    std::env::set_var("QLINK_FEC_MODE", "rs_block");
    assert!(
        !host_peer.is_sliding_rlnc_enabled(),
        "QLINK_FEC_MODE=rs_block must disable RLNC dynamically in real time"
    );
    std::env::set_var("QLINK_FEC_MODE", "rlnc");
    assert!(
        host_peer.is_sliding_rlnc_enabled(),
        "QLINK_FEC_MODE=rlnc must re-enable RLNC dynamically in real time"
    );
    std::env::set_var("QLINK_DISABLE_LTR", "1");
    assert!(qlink_proto::media::is_ltr_disabled());
    std::env::set_var("QLINK_DISABLE_LTR", "0");
    assert!(!qlink_proto::media::is_ltr_disabled());

    println!("[R4 Sustained] 30/30 RLNC video frames + 20/20 audio + 20/20 inputs + live Kill-Switches PASS");

    viewer.close();
    host_peer.close();
    host_agent.abort();
}

#[test]
fn r4_static_audit_zero_oncelock_lazylock_in_core_and_env_killswitches() {
    let manifest_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let workspace_root = manifest_dir.parent().unwrap().parent().unwrap();

    // 1. Strict zero OnceLock / LazyLock in core transport/session/CC/SQC production code
    let strict_files = [
        "crates/qlink-core/src/host.rs",
        "crates/qlink-core/src/viewer.rs",
        "crates/qlink-net/src/congestion_cc.rs",
        "crates/qlink-media/src/sqc.rs",
        "crates/qlink-media/src/link_coordinator.rs",
    ];
    for rel in strict_files {
        let src = std::fs::read_to_string(workspace_root.join(rel)).unwrap();
        let prod = src.split("#[cfg(test)]").next().unwrap_or(&src);
        let code_only: String = prod
            .lines()
            .filter(|l| !l.trim_start().starts_with("//"))
            .collect::<Vec<_>>()
            .join("\n");
        assert!(
            !code_only.contains("OnceLock") && !code_only.contains("LazyLock"),
            "{rel} production code must contain ZERO OnceLock/LazyLock"
        );
    }

    // 2. Every `QLINK_*` Kill-Switch reader in `crates/*/src/**/*.rs` must never cache via OnceLock/LazyLock
    let crates_dir = workspace_root.join("crates");
    let mut kill_switch_sites = 0usize;
    let mut stack = vec![crates_dir];
    while let Some(dir) = stack.pop() {
        for entry in std::fs::read_dir(&dir).unwrap() {
            let entry = entry.unwrap();
            let p = entry.path();
            if p.is_dir() {
                stack.push(p);
            } else if p.extension().and_then(|e| e.to_str()) == Some("rs")
                && p.components().any(|c| c.as_os_str() == "src")
            {
                let content = std::fs::read_to_string(&p).unwrap();
                let prod = content.split("#[cfg(test)]").next().unwrap_or(&content);
                let lines: Vec<&str> = prod.lines().collect();
                for (idx, line) in lines.iter().enumerate() {
                    let t = line.trim_start();
                    if t.starts_with("//") {
                        continue;
                    }
                    if t.contains("\"QLINK_")
                        && !t.contains("\"QLINK_CHANNEL\"")
                        && !t.contains("\"QLINK_APP_VERSION\"")
                        && (t.contains("var(") || t.contains("var_os("))
                    {
                        kill_switch_sites += 1;
                        // Ensure the env var read is NOT inside a OnceLock::get_or_init(...) or
                        // LazyLock::new(...) initializer, and no `static ... OnceLock<bool/u.../String>`
                        // caches a Kill-Switch in the immediately surrounding lines.
                        let lo = idx.saturating_sub(3);
                        let hi = (idx + 2).min(lines.len());
                        let immediate: String = lines[lo..hi]
                            .iter()
                            .filter(|l| !l.trim_start().starts_with("//"))
                            .copied()
                            .collect::<Vec<_>>()
                            .join("\n");
                        assert!(
                            !immediate.contains("get_or_init")
                                && !immediate.contains("LazyLock::new")
                                && !immediate.contains("OnceLock<bool>")
                                && !immediate.contains("OnceLock<String>")
                                && !immediate.contains("OnceLock<u"),
                            "{}:{} caches QLINK_* env var inside OnceLock/LazyLock",
                            p.display(),
                            idx + 1
                        );
                    }
                }
            }
        }
    }
    assert!(
        kill_switch_sites >= 10,
        "expected >= 10 dynamic QLINK_* env kill-switch sites, found {kill_switch_sites}"
    );
    println!("[R4 Static Audit] 5 core files zero-OnceLock + {kill_switch_sites} QLINK_* env readers clean");
}
