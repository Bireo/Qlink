//! End-to-End integration tests:
//! Boots a real `qlink-hub` (Signaling + STUN + Backup Relay), a real Host, and a real Viewer,
//! verifying BOTH:
//!   1. Free LAN Direct E2EE QUIC + RS-FEC video frame delivery + Control Input round-trip
//!   2. Backup Relay (`force_relay = true`) E2EE QUIC + RS-FEC video frame + Control Input

use qlink_core::host::{run_host_agent, HostAgentConfig};
use qlink_core::viewer::{ViewerConnectOptions, ViewerSession};
use qlink_core::{DeviceIdentity, FrameMeta, RouteKind};
use qlink_hub::{start_hub, HubArgs};
use qlink_proto::control::{ControlPayload, InputEvent, InputKind, MouseMoveAbs};
use std::time::Duration;
use tokio::sync::mpsc;

async fn run_e2e(force_relay: bool, expected_route: RouteKind) {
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
            hostname: "TestHost".into(),
            os_name: "windows".into(),
            p2p_grace: Duration::from_millis(1200),
        },
        peer_tx,
    ));

    // Give host a moment to complete WS registration with Hub
    tokio::time::sleep(Duration::from_millis(150)).await;

    let mut viewer = ViewerSession::connect(
        &viewer_id,
        ViewerConnectOptions {
            hub_ws_url,
            stun_addr: Some(bound.stun_addr),
            target_device_id: host_id.device_id.clone(),
            force_relay,
            p2p_grace: Duration::from_millis(1200),
        },
    )
    .await
    .expect("viewer must establish E2EE QUIC connection");

    assert_eq!(viewer.path.route, expected_route);

    let mut host_peer = tokio::time::timeout(Duration::from_secs(5), peer_rx.recv())
        .await
        .unwrap()
        .expect("host must accept peer");
    assert_eq!(host_peer.viewer_device_id, viewer_id.device_id);
    assert_eq!(host_peer.path.route, expected_route);

    // 1. Test Viewer -> Host Control Input round-trip over QUIC Stream 0
    viewer
        .send_input(InputEvent {
            event: Some(InputKind::MouseAbs(MouseMoveAbs { x: 0.42, y: 0.84 })),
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
    .expect("host must receive input");
    match got_input.event {
        Some(InputKind::MouseAbs(m)) => {
            assert!((m.x - 0.42).abs() < 1e-4);
            assert!((m.y - 0.84).abs() < 1e-4);
        }
        other => panic!("unexpected input event: {other:?}"),
    }

    // 2. Test Host -> Viewer multi-shard RS-FEC Video Frame over QUIC Unreliable Datagrams
    let synthetic_frame: Vec<u8> = (0..12_345).map(|i| ((i * 19 + 7) % 253) as u8).collect();
    host_peer
        .send_video_frame(
            &synthetic_frame,
            FrameMeta {
                codec: 2,
                display_index: 0,
                frame_id: 7,
                rtp_ts_90k: 90_000,
                keyframe: true,
                new_frame: true,
            },
        )
        .unwrap();

    let rx_frame = tokio::time::timeout(Duration::from_secs(3), viewer.recv_video_frame())
        .await
        .unwrap()
        .expect("viewer must reconstruct FEC video frame");
    assert_eq!(rx_frame.frame_id, 7);
    assert!(rx_frame.keyframe);
    assert_eq!(rx_frame.data.as_ref(), synthetic_frame.as_slice());

    // 3. Test Host -> Viewer Audio Datagram (48kHz IMA-ADPCM)
    let audio_payload = vec![0x5Au8; 968];
    host_peer
        .send_audio_packet(qlink_proto::media::MEDIA_AUDIO_ADPCM, 11, 48_000, &audio_payload)
        .unwrap();
    let rx_audio = tokio::time::timeout(Duration::from_secs(3), viewer.recv_audio_packet())
        .await
        .unwrap()
        .expect("viewer must receive audio datagram");
    assert_eq!(rx_audio.kind, qlink_proto::media::MEDIA_AUDIO_ADPCM);
    assert_eq!(rx_audio.seq, 11);
    assert_eq!(rx_audio.payload.as_ref(), audio_payload.as_slice());

    // 4. Test Host -> Viewer Hardware Cursor Shape Control Message
    host_peer
        .send_control(qlink_proto::control::ControlMessage {
            seq: 99,
            ts_ms: 0,
            payload: Some(ControlPayload::Cursor(qlink_proto::control::CursorShape {
                shape_id: 12345,
                width: 16,
                height: 16,
                hot_x: 1,
                hot_y: 1,
                visible: true,
                rgba_or_png: vec![255u8; 16 * 16 * 4],
            })),
        })
        .await
        .unwrap();
    let rx_ctrl = tokio::time::timeout(Duration::from_secs(3), viewer.recv_control())
        .await
        .unwrap()
        .expect("viewer must receive cursor shape");
    match rx_ctrl.payload {
        Some(ControlPayload::Cursor(c)) => {
            assert_eq!(c.shape_id, 12345);
            assert_eq!((c.width, c.height), (16, 16));
        }
        other => panic!("unexpected viewer control payload: {other:?}"),
    }

    // 5. Verify 0-RTT unreliable FastMouseDatagram (`0x23`) roundtrip over QUIC Datagrams!
    let mut fast_mouse_rx = host_peer.take_fast_mouse_rx();
    let mut got_fast = None;
    for _ in 0..3 {
        viewer.send_mouse_abs_fast(0.25, 0.75).unwrap();
        if let Ok(Some(pos)) = tokio::time::timeout(Duration::from_millis(250), fast_mouse_rx.recv()).await {
            got_fast = Some(pos);
            break;
        }
    }
    let (fx, fy) = got_fast.expect("host must receive 0-RTT fast mouse datagram");
    assert!((fx - 0.25).abs() < 1e-4 && (fy - 0.75).abs() < 1e-4);

    viewer.close();
    host_peer.close();
    host_agent.abort();
}

#[tokio::test]
async fn e2e_free_lan_direct_quic_and_fec() {
    run_e2e(false, RouteKind::LanDirect).await;
}

#[tokio::test]
async fn e2e_backup_relay_e2ee_quic_and_fec() {
    run_e2e(true, RouteKind::RelayBackup).await;
}

#[tokio::test]
#[ignore]
async fn live_cf_hub_direct_and_ws_relay_e2e() {
    let hub_ws = "wss://typeflow.l.cd/api/qlink/ws".to_string();
    let host_id = DeviceIdentity::generate();
    let viewer_id = DeviceIdentity::generate();

    let (peer_tx, mut peer_rx) = mpsc::channel(4);
    let host_task = tokio::spawn(run_host_agent(
        host_id.clone(),
        HostAgentConfig {
            hub_ws_url: hub_ws.clone(),
            hostname: "LiveTestHost".into(),
            os_name: "windows".into(),
            p2p_grace: Duration::from_millis(2500),
        },
        peer_tx,
    ));
    tokio::time::sleep(Duration::from_millis(1200)).await;

    // 1. Live Direct / P2P over real Cloudflare Hub + China STUN
    let t0 = std::time::Instant::now();
    let mut viewer_direct = ViewerSession::connect(
        &viewer_id,
        ViewerConnectOptions {
            hub_ws_url: hub_ws.clone(),
            stun_addr: None,
            target_device_id: host_id.device_id.clone(),
            force_relay: false,
            p2p_grace: Duration::from_millis(2500),
        },
    )
    .await
    .expect("live direct/P2P over Cloudflare Hub must succeed");
    let host_direct = tokio::time::timeout(Duration::from_secs(5), peer_rx.recv())
        .await
        .unwrap()
        .expect("host must accept direct viewer");
    println!(
        "[LIVE DIRECT] route={} rtt={:.1}ms elapsed={}ms",
        viewer_direct.path.route.label(),
        viewer_direct.path.rtt_ms,
        t0.elapsed().as_millis()
    );
    let payload: Vec<u8> = (0..8192).map(|i| (i % 251) as u8).collect();
    host_direct
        .send_video_frame(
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
        .unwrap();
    let got = tokio::time::timeout(Duration::from_secs(4), viewer_direct.recv_video_frame())
        .await
        .unwrap()
        .expect("viewer must receive direct video frame");
    assert_eq!(got.data.as_ref(), payload.as_slice());
    viewer_direct.close();
    host_direct.close();

    // 2. Live WebSocket Relay Tunnel (`force_relay: true`, ZERO UDP relay grant!) over real Cloudflare Hub!
    let t1 = std::time::Instant::now();
    let mut viewer_relay = ViewerSession::connect(
        &viewer_id,
        ViewerConnectOptions {
            hub_ws_url: hub_ws.clone(),
            stun_addr: None,
            target_device_id: host_id.device_id.clone(),
            force_relay: true,
            p2p_grace: Duration::from_millis(2500),
        },
    )
    .await
    .expect("live Cloudflare WebSocket Relay Tunnel MUST succeed even with force_relay=true!");
    let host_relay = tokio::time::timeout(Duration::from_secs(5), peer_rx.recv())
        .await
        .unwrap()
        .expect("host must accept WS-relayed viewer");
    println!(
        "[LIVE WS-RELAY] route={} elapsed={}ms",
        viewer_relay.path.route.label(),
        t1.elapsed().as_millis()
    );
    assert_eq!(viewer_relay.path.route, RouteKind::RelayBackup);
    host_relay
        .send_video_frame(
            &payload,
            FrameMeta {
                codec: 2,
                display_index: 0,
                frame_id: 2,
                rtp_ts_90k: 180_000,
                keyframe: true,
                new_frame: true,
            },
        )
        .unwrap();
    let got_relay = tokio::time::timeout(Duration::from_secs(5), viewer_relay.recv_video_frame())
        .await
        .unwrap()
        .expect("viewer must receive RS-FEC video frame through Cloudflare WS Relay Tunnel!");
    assert_eq!(got_relay.data.as_ref(), payload.as_slice());
    viewer_relay.close();
    host_relay.close();
    host_task.abort();
}
