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
            event: Some(InputKind::MouseAbs(MouseMoveAbs { x: 0.42, y: 0.84, seq: 1 })),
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
        if tokio::time::timeout(Duration::from_millis(250), fast_mouse_rx.changed())
            .await
            .is_ok_and(|r| r.is_ok())
        {
            if let Some((seq, fx, fy)) = *fast_mouse_rx.borrow_and_update() {
                assert!(seq > 0, "fast mouse sequence must be non-zero");
                got_fast = Some((fx, fy));
                break;
            }
        }
    }
    let (fx, fy) = got_fast.expect("host must receive 0-RTT fast mouse datagram");
    assert!((fx - 0.25).abs() < 1e-4 && (fy - 0.75).abs() < 1e-4);

    // 6. Verify latest-wins burst fast-mouse delivery + HostStatus capability/active stream round-trip
    for i in 1..=16u32 {
        let p = (i as f32) / 20.0;
        viewer.send_mouse_abs_fast(p, 1.0 - p).unwrap();
    }
    let burst_deadline = tokio::time::Instant::now() + Duration::from_secs(1);
    let mut latest_seen = (0.0f32, 0.0f32);
    while tokio::time::Instant::now() < burst_deadline {
        if tokio::time::timeout(Duration::from_millis(120), fast_mouse_rx.changed())
            .await
            .is_ok_and(|r| r.is_ok())
        {
            if let Some((_, x, y)) = *fast_mouse_rx.borrow_and_update() {
                latest_seen = (x, y);
                if (x - 0.80).abs() < 1e-3 && (y - 0.20).abs() < 1e-3 {
                    break;
                }
            }
        }
    }
    assert!(
        (latest_seen.0 - 0.80).abs() < 1e-3 && (latest_seen.1 - 0.20).abs() < 1e-3,
        "latest-wins watch channel must preserve freshest burst mouse coordinate, got {latest_seen:?}"
    );

    host_peer
        .send_control(qlink_proto::control::ControlMessage {
            seq: 100,
            ts_ms: 0,
            payload: Some(ControlPayload::HostStatus(qlink_proto::control::HostStatus {
                auth_accepted: true,
                auth_message: "ok".into(),
                supports_fast_mouse: true,
                active_fps: 120,
                active_bitrate_kbps: 16_000,
                active_width: 1920,
                active_height: 1080,
                encoder_name: "NVIDIA H.264 Encoder MFT".into(),
                encoder_hw: true,
                ..Default::default()
            })),
        })
        .await
        .unwrap();
    let st_msg = tokio::time::timeout(Duration::from_secs(3), viewer.recv_control())
        .await
        .unwrap()
        .expect("viewer must receive HostStatus");
    match st_msg.payload {
        Some(ControlPayload::HostStatus(st)) => {
            assert!(st.supports_fast_mouse);
            assert_eq!(st.active_fps, 120);
            assert_eq!(st.active_bitrate_kbps, 16_000);
            assert_eq!((st.active_width, st.active_height), (1920, 1080));
            assert!(st.encoder_hw);
        }
        other => panic!("unexpected HostStatus payload: {other:?}"),
    }

    viewer.close();
    host_peer.close();
    host_agent.abort();
}

/// Phase 1 Red-Team Ultra-High-Stress E2E Verification:
/// - v1 `0x10` backward compatibility (R4)
/// - v2 `0x11` 10us segmented telemetry (`>65.5ms` cap_delta_10us zero-overflow R5) + `FLAG_CURSOR_OMITTED | FLAG_BT709_FULL`
/// - `TelemetryFeedback` segmented P50/P99 feedback loop over real E2EE QUIC
/// - Dedicated `Bi-Stream 2 (+10)` + 0-RTT companion datagrams (`0x27`) + RawInput relative mouse (`0x25`)
///   + raw i16 sub-detent trackpad wheel (`0x26`): 600 discrete inputs + 300 motion/wheel datagrams ->
///   asserts 600/600 EXACT strict causal order (0 drop, 0 duplicate, 0 reorder)!
#[tokio::test]
async fn red_team_v2_phase1_ultra_stress_0x11_telemetry_bistream2_ordered_input_and_v1_compat() {
    let (bound, _hub_handle) = start_hub(HubArgs {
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
    let target_device_id = host_id.device_id.clone();

    let (peer_tx, mut peer_rx) = mpsc::channel(4);
    let host_agent = tokio::spawn(run_host_agent(
        host_id,
        HostAgentConfig {
            hub_ws_url: hub_ws_url.clone(),
            hostname: "RedTeam-Phase1-Host".into(),
            os_name: "windows".into(),
            p2p_grace: Duration::from_millis(600),
        },
        peer_tx,
    ));
    tokio::time::sleep(Duration::from_millis(200)).await;

    let mut viewer = ViewerSession::connect(
        &viewer_id,
        ViewerConnectOptions {
            hub_ws_url,
            stun_addr: Some(bound.stun_addr),
            target_device_id,
            force_relay: false,
            p2p_grace: Duration::from_millis(600),
        },
    )
    .await
    .expect("ViewerSession::connect");

    let mut host_peer = tokio::time::timeout(Duration::from_secs(5), peer_rx.recv())
        .await
        .expect("host accept timeout")
        .expect("host peer");

    let input_v2_acceptor = host_peer.spawn_input_v2_acceptor();
    let mut host_fast_input_rx = host_peer.take_fast_input_rx();

    // 1. Verify v1 (0x10) backward compatibility for mobile/v1 viewers (R4)
    let v1_payload = vec![0x55u8; 4096];
    host_peer
        .send_video_frame(
            &v1_payload,
            FrameMeta {
                codec: 1,
                display_index: 0,
                frame_id: 1,
                rtp_ts_90k: 90_000,
                keyframe: true,
                new_frame: true,
            },
        )
        .expect("send v1 frame");
    let got_v1 = tokio::time::timeout(Duration::from_secs(3), viewer.recv_video_frame())
        .await
        .expect("recv v1 timeout")
        .expect("v1 frame");
    assert_eq!(got_v1.frame_id, 1);
    assert!(!got_v1.protocol_v2, "v1 0x10 frame must report protocol_v2=false");
    assert_eq!(got_v1.data.as_ref(), v1_payload.as_slice());

    // 2. Blast 120 v2 (0x11) frames carrying 10us telemetry (>65.5ms cap_delta test R5) + extended flags!
    let cap_120ms = qlink_proto::media::us_to_10us(120_340); // 120.34ms -> 12034 (would overflow u16 us!)
    let enc_2ms = qlink_proto::media::us_to_10us(2_150); // 2.15ms -> 215
    let extra_flags = qlink_proto::media::FLAG_CURSOR_OMITTED | qlink_proto::media::FLAG_BT709_FULL;
    let sender = host_peer.video_sender();
    let v2_send_task = tokio::spawn(async move {
        let mono = std::time::Instant::now();
        for fid in 2u32..=121 {
            let mut payload = vec![(fid & 0xFF) as u8; 3200];
            payload[0] = 0x00;
            payload[1] = 0x00;
            payload[2] = 0x00;
            payload[3] = 0x01;
            let meta = FrameMeta {
                codec: 1,
                display_index: 0,
                frame_id: fid,
                rtp_ts_90k: fid * 750,
                keyframe: fid == 2 || fid % 20 == 0,
                new_frame: true,
            };
            let v2 = qlink_media::fec::FrameTelemetryV2 {
                protocol_v2: true,
                extra_flags,
                cap_delta_10us: cap_120ms,
                enc_delta_10us: enc_2ms,
                send_ts_ms_low: (mono.elapsed().as_millis() & 0xFFFF) as u16,
            };
            sender.send_video_frame_v2_paced(&payload, meta, v2).await.unwrap();
            tokio::time::sleep(Duration::from_millis(8)).await;
        }
    });

    // Simulate Viewer decoding & presenting so segmented tracker populates Dec & Present too!
    let tracker = viewer.latency_tracker();
    let mut v2_received = 0u32;
    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    while v2_received < 120 && tokio::time::Instant::now() < deadline {
        if let Ok(Some(f)) = tokio::time::timeout(Duration::from_millis(200), viewer.recv_video_frame()).await {
            assert!(f.protocol_v2, "v2 0x11 frame must report protocol_v2=true");
            assert_eq!(f.cap_delta_10us, cap_120ms, "cap_delta_10us must preserve 120.34ms without overflow");
            assert_eq!(f.enc_delta_10us, enc_2ms);
            assert_ne!(f.flags & qlink_proto::media::FLAG_CURSOR_OMITTED, 0);
            assert_ne!(f.flags & qlink_proto::media::FLAG_BT709_FULL, 0);
            if let Ok(mut lt) = tracker.lock() {
                lt.record_decode_ms(1.35);
                lt.record_present_ms(0.45, Some(0.32));
            }
            v2_received += 1;
        }
    }
    v2_send_task.await.unwrap();
    assert!(
        v2_received >= 115,
        "expected >=115/120 v2 0x11 frames on LAN loopback, got {v2_received}"
    );

    // Wait for 200ms TelemetryFeedback on Host and verify segmented P50/P99 fields arrived non-zero!
    let mut got_segmented_fb = false;
    let fb_deadline = tokio::time::Instant::now() + Duration::from_secs(2);
    while tokio::time::Instant::now() < fb_deadline {
        if let Ok(Some(msg)) = tokio::time::timeout(Duration::from_millis(250), host_peer.recv_control()).await {
            if let Some(ControlPayload::Telemetry(t)) = msg.payload {
                if t.cap_p50_ms > 100.0 && t.enc_p50_ms > 1.5 && t.dec_p50_ms > 1.0 && t.present_p50_ms > 0.2 {
                    eprintln!(
                        "[RED-TEAM 0x11 TELEMETRY] cap={:.2}/{:.2}ms enc={:.2}/{:.2}ms net_fec={:.2}/{:.2}ms dec={:.2}/{:.2}ms pres={:.2}/{:.2}ms jitter={:.2}ms",
                        t.cap_p50_ms, t.cap_p99_ms, t.enc_p50_ms, t.enc_p99_ms,
                        t.net_fec_p50_ms, t.net_fec_p99_ms, t.dec_p50_ms, t.dec_p99_ms,
                        t.present_p50_ms, t.present_p99_ms, t.jitter_ms
                    );
                    got_segmented_fb = true;
                    break;
                }
            }
        }
    }
    assert!(got_segmented_fb, "Host MUST receive non-zero segmented 10us P50/P99 TelemetryFeedback!");

    // 3. Enable Bi-Stream 2 (+10) + 0-RTT companion datagrams (0x27) + RawInput (0x25) + Trackpad wheel (0x26)!
    viewer.enable_fast_input_v2().await.expect("enable Bi-Stream 2 (+10)");
    assert!(viewer.is_fast_input_v2_active());

    let input_t0 = std::time::Instant::now();
    // Blast 500 discrete key events (alternating extended=true/false) + 100 mouse button events
    // + 100 RawInput relative mouse deltas + 100 sub-detent trackpad wheel ticks!
    for i in 1u32..=500 {
        let vk = 0x41 + (i % 26);
        let ext = i % 3 == 0;
        viewer
            .send_input(qlink_proto::control::InputEvent {
                event: Some(qlink_proto::control::InputKind::Key(
                    qlink_proto::control::KeyEvent {
                        vk_code: vk,
                        scan_code: 0x1E + (i % 10),
                        pressed: i % 2 == 1,
                        extended: ext,
                        input_seq: 0, // stamped automatically by ViewerSession!
                    },
                )),
            })
            .await
            .unwrap();
        if i <= 100 {
            viewer.send_mouse_rel_fast(-13, 27).unwrap();
            viewer.send_wheel_fast(-17, 23).unwrap();
        }
    }
    for i in 1u32..=100 {
        viewer
            .send_input(qlink_proto::control::InputEvent {
                event: Some(qlink_proto::control::InputKind::MouseButton(
                    qlink_proto::control::MouseButton {
                        button: 1 + (i % 3),
                        pressed: i % 2 == 1,
                        input_seq: 0,
                    },
                )),
            })
            .await
            .unwrap();
    }

    let mut discrete_seqs = Vec::with_capacity(600);
    let mut rel_count = 0u32;
    let mut wheel_subdetent_count = 0u32;
    let inp_deadline = tokio::time::Instant::now() + Duration::from_secs(4);
    while (discrete_seqs.len() < 600 || rel_count < 80 || wheel_subdetent_count < 80)
        && tokio::time::Instant::now() < inp_deadline
    {
        match tokio::time::timeout(Duration::from_millis(100), host_fast_input_rx.recv()).await {
            Ok(Some(ev)) => match ev.event {
                Some(qlink_proto::control::InputKind::Key(k)) => {
                    assert_eq!(k.extended, k.input_seq % 3 == 0, "extended flag corrupted at seq {}", k.input_seq);
                    discrete_seqs.push(k.input_seq);
                }
                Some(qlink_proto::control::InputKind::MouseButton(b)) => {
                    discrete_seqs.push(b.input_seq);
                }
                Some(qlink_proto::control::InputKind::MouseRel(r)) => {
                    assert_eq!((r.dx, r.dy), (-13, 27));
                    rel_count += 1;
                }
                Some(qlink_proto::control::InputKind::MouseWheel(w)) => {
                    assert_eq!((w.dx, w.dy), (-17, 23), "sub-detent trackpad wheel truncated!");
                    wheel_subdetent_count += 1;
                }
                _ => {}
            },
            _ => break,
        }
    }
    let input_elapsed_ms = input_t0.elapsed().as_secs_f64() * 1000.0;
    eprintln!(
        "[RED-TEAM BI-STREAM2+0RTT INPUT] discrete={}/600 rel={}/100 subdetent_wheel={}/100 total_elapsed={:.2}ms",
        discrete_seqs.len(),
        rel_count,
        wheel_subdetent_count,
        input_elapsed_ms
    );

    assert_eq!(discrete_seqs.len(), 600, "MUST receive all 600/600 discrete inputs with 0 loss & 0 duplicates!");
    for (idx, &s) in discrete_seqs.iter().enumerate() {
        assert_eq!(s, (idx + 1) as u32, "strict causal ordering violated at index {idx}!");
    }
    assert!(rel_count >= 90, "expected >=90/100 0-RTT RawInput relative mouse datagrams, got {rel_count}");
    assert!(
        wheel_subdetent_count >= 90,
        "expected >=90/100 0-RTT sub-detent wheel datagrams, got {wheel_subdetent_count}"
    );

    input_v2_acceptor.abort();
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

#[tokio::test]
async fn red_team_ultra_stress_relay_assist_fps_latency_quality_churn() {
    use qlink_proto::control::{HostActionKind, HostCommand};
    use std::time::Instant;

    let (bound, _hub_task) = start_hub(HubArgs {
        ws_bind: "127.0.0.1:0".parse().unwrap(),
        stun_bind: "127.0.0.1:0".parse().unwrap(),
        relay_bind: "127.0.0.1:0".parse().unwrap(),
        public_host: "127.0.0.1".into(),
        relay_max_mbps: 200,
    })
    .await
    .unwrap();

    let hub_ws_url = format!("ws://{}/ws", bound.ws_addr);
    let host_id = DeviceIdentity::generate();
    let viewer_id = DeviceIdentity::generate();

    let (peer_tx, mut peer_rx) = mpsc::channel(8);
    let host_agent = tokio::spawn(run_host_agent(
        host_id.clone(),
        HostAgentConfig {
            hub_ws_url: hub_ws_url.clone(),
            hostname: "StressHost".into(),
            os_name: "windows".into(),
            p2p_grace: Duration::from_millis(1200),
        },
        peer_tx,
    ));
    tokio::time::sleep(Duration::from_millis(150)).await;

    // ==================== PHASE 1: Relay-Assisted P2P 144FPS High-Bitrate + Concurrent Input Stress ====================
    let t_conn = Instant::now();
    let mut viewer = ViewerSession::connect_with_relay_assist(
        &viewer_id,
        ViewerConnectOptions {
            hub_ws_url: hub_ws_url.clone(),
            stun_addr: Some(bound.stun_addr),
            target_device_id: host_id.device_id.clone(),
            force_relay: false,
            p2p_grace: Duration::from_millis(1200),
        },
        true,
    )
    .await
    .expect("Relay-Assisted P2P connect must succeed");
    let conn_ms = t_conn.elapsed().as_secs_f64() * 1000.0;
    assert!(!viewer.path.route.is_relay(), "Relay-Assisted P2P must prefer direct/P2P when reachable!");

    let mut host_peer = tokio::time::timeout(Duration::from_secs(5), peer_rx.recv())
        .await
        .unwrap()
        .expect("Host must accept Relay-Assisted P2P session");
    assert_eq!(host_peer.path.route, viewer.path.route);

    let keyframe_payload: Vec<u8> = (0..(64 * 1024)).map(|i| ((i * 31) % 251) as u8).collect();
    let pframe_payload: Vec<u8> = (0..(18 * 1024)).map(|i| ((i * 17) % 251) as u8).collect();
    let total_frames: u32 = 120;

    // Concurrent Host high-FPS paced video emitter + control sink
    let video_sender = host_peer.video_sender();
    video_sender.set_rate_hints(32_000, 144);
    let kf_clone = keyframe_payload.clone();
    let pf_clone = pframe_payload.clone();
    let (send_ts_tx, mut send_ts_rx) = mpsc::channel::<(u32, Instant)>(256);

    let host_vid_task = tokio::spawn(async move {
        let mut total_bytes = 0usize;
        for fid in 1..=total_frames {
            let is_kf = fid == 1 || fid % 30 == 0;
            let data = if is_kf { &kf_clone } else { &pf_clone };
            let _ = send_ts_tx.try_send((fid, Instant::now()));
            let _ = video_sender
                .send_video_frame_paced(
                    data,
                    FrameMeta {
                        codec: 2,
                        display_index: 0,
                        frame_id: fid,
                        rtp_ts_90k: fid * 625, // 144 FPS
                        keyframe: is_kf,
                        new_frame: true,
                    },
                )
                .await;
            total_bytes += data.len();
            tokio::time::sleep(Duration::from_micros(6944)).await; // 144 FPS cadence
        }
        total_bytes
    });

    // Concurrent Host control & 0-RTT fast-mouse collector
    let mut fast_mouse_rx = host_peer.take_fast_mouse_rx();
    let host_ctrl_task = tokio::spawn(async move {
        let mut ctrl_count = 0usize;
        let mut fast_mouse_count = 0usize;
        let deadline = tokio::time::Instant::now() + Duration::from_secs(4);
        loop {
            tokio::select! {
                _ = tokio::time::sleep_until(deadline) => break,
                res = fast_mouse_rx.changed() => {
                    if res.is_ok() {
                        if fast_mouse_rx.borrow_and_update().is_some() {
                            fast_mouse_count += 1;
                        }
                    } else {
                        break;
                    }
                }
                c = host_peer.recv_control() => {
                    if c.is_some() {
                        ctrl_count += 1;
                        if ctrl_count >= 40 { break; }
                    } else {
                        break;
                    }
                }
            }
        }
        (ctrl_count, fast_mouse_count, host_peer)
    });

    // Fire 200 concurrent 0-RTT fast mouse packets + 40 quality/mode/input control packets from Viewer
    let mut video_rx = viewer.take_video_rx();
    for i in 0..200u32 {
        let _ = viewer.send_mouse_abs_fast((i as f32) / 200.0, ((i * 3) % 200) as f32 / 200.0);
    }
    for i in 0..40u32 {
        if i % 4 == 0 {
            let arg = format!("quality:auto=0,fps=144,bitrate=32000,chroma=444,scale={}", if i % 8 == 0 { 100 } else { 85 });
            viewer
                .send_control(ControlPayload::HostCommand(HostCommand {
                    action: HostActionKind::Unspecified as i32,
                    enabled: true,
                    arg,
                }))
                .await
                .unwrap();
        } else {
            viewer
                .send_input(InputEvent {
                    event: Some(InputKind::MouseAbs(MouseMoveAbs {
                        x: (i as f32) / 40.0,
                        y: 0.5,
                        seq: i + 1,
                    })),
                })
                .await
                .unwrap();
        }
    }

    let mut send_map = std::collections::HashMap::new();
    let mut latencies_ms: Vec<f64> = Vec::with_capacity(total_frames as usize);
    let mut rx_frames = 0u32;
    let mut rx_bytes = 0usize;
    let stress_t0 = Instant::now();
    let recv_deadline = tokio::time::Instant::now() + Duration::from_secs(4);
    while rx_frames < total_frames {
        while let Ok((fid, ts)) = send_ts_rx.try_recv() {
            send_map.insert(fid, ts);
        }
        tokio::select! {
            _ = tokio::time::sleep_until(recv_deadline) => break,
            f = video_rx.recv() => {
                let Some(frame) = f else { break };
                rx_frames += 1;
                rx_bytes += frame.data.len();
                while let Ok((fid, ts)) = send_ts_rx.try_recv() {
                    send_map.insert(fid, ts);
                }
                if let Some(sent_at) = send_map.remove(&frame.frame_id) {
                    latencies_ms.push(sent_at.elapsed().as_secs_f64() * 1000.0);
                }
            }
        }
    }
    let elapsed_s = stress_t0.elapsed().as_secs_f64().max(0.001);
    let _sent_bytes = host_vid_task.await.unwrap();
    let (ctrl_rx_cnt, fast_mouse_rx_cnt, host_peer) = host_ctrl_task.await.unwrap();
    latencies_ms.sort_by(|a, b| a.partial_cmp(b).unwrap());
    let p50 = latencies_ms.get(latencies_ms.len() / 2).copied().unwrap_or(0.0);
    let p95 = latencies_ms.get((latencies_ms.len() * 95) / 100).copied().unwrap_or(0.0);
    let max_lat = latencies_ms.last().copied().unwrap_or(0.0);
    let eff_fps = rx_frames as f64 / elapsed_s;
    let eff_mbps = (rx_bytes as f64 * 8.0) / (elapsed_s * 1_000_000.0);
    println!(
        "[ULTRA STRESS P2P-ASSIST] conn={:.1}ms route={} frames={}/{} fps={:.1} throughput={:.1}Mbps lat(p50={:.2}ms p95={:.2}ms max={:.2}ms) ctrl={}/40 fast_mouse={}/200",
        conn_ms,
        viewer.path.route.label(),
        rx_frames,
        total_frames,
        eff_fps,
        eff_mbps,
        p50,
        p95,
        max_lat,
        ctrl_rx_cnt,
        fast_mouse_rx_cnt
    );
    assert!(rx_frames >= 110, "expected >=110/120 high-FPS frames delivered, got {rx_frames}");
    assert_eq!(ctrl_rx_cnt, 40, "all 40 reliable control/quality commands must arrive intact");
    assert!(fast_mouse_rx_cnt > 0, "0-RTT fast mouse datagrams must flow concurrently");
    assert!(p95 < 40.0, "P95 frame latency should stay <40ms, got {p95:.2}ms");
    viewer.close();
    host_peer.close();

    // ==================== PHASE 2: Pure Relay Stress + Red/Yellow HUD Warning Flag Verification ====================
    let t_rel = Instant::now();
    let mut v_relay = ViewerSession::connect(
        &viewer_id,
        ViewerConnectOptions {
            hub_ws_url: hub_ws_url.clone(),
            stun_addr: Some(bound.stun_addr),
            target_device_id: host_id.device_id.clone(),
            force_relay: true,
            p2p_grace: Duration::from_millis(800),
        },
    )
    .await
    .expect("Pure Relay connect must succeed");
    let rel_conn_ms = t_rel.elapsed().as_secs_f64() * 1000.0;
    assert_eq!(v_relay.path.route, RouteKind::RelayBackup);
    assert!(v_relay.path.route.is_relay(), "Pure Relay MUST trigger is_relay() warning flag!");

    let h_relay = tokio::time::timeout(Duration::from_secs(5), peer_rx.recv())
        .await
        .unwrap()
        .expect("Host must accept pure Relay session");
    let rel_vs = h_relay.video_sender();
    let pf_rel = pframe_payload.clone();
    let rel_send_task = tokio::spawn(async move {
        for fid in 1..=60u32 {
            let _ = rel_vs
                .send_video_frame_paced(
                    &pf_rel,
                    FrameMeta {
                        codec: 2,
                        display_index: 0,
                        frame_id: fid,
                        rtp_ts_90k: fid * 1500,
                        keyframe: fid == 1 || fid % 30 == 0,
                        new_frame: true,
                    },
                )
                .await;
            tokio::time::sleep(Duration::from_millis(8)).await;
        }
    });
    let mut rel_rx = 0u32;
    let rel_t0 = Instant::now();
    let rel_deadline = tokio::time::Instant::now() + Duration::from_secs(4);
    while rel_rx < 60 {
        tokio::select! {
            _ = tokio::time::sleep_until(rel_deadline) => break,
            f = v_relay.recv_video_frame() => {
                if f.is_some() { rel_rx += 1; } else { break; }
            }
        }
    }
    let _ = rel_send_task.await;
    let rel_fps = rel_rx as f64 / rel_t0.elapsed().as_secs_f64().max(0.001);
    println!(
        "[ULTRA STRESS PURE-RELAY] conn={:.1}ms route={} is_relay={} frames={}/60 fps={:.1}",
        rel_conn_ms,
        v_relay.path.route.label(),
        v_relay.path.route.is_relay(),
        rel_rx,
        rel_fps
    );
    assert!(rel_rx >= 55, "Pure Relay must deliver >=55/60 frames steadily, got {rel_rx}");
    v_relay.close();
    h_relay.close();

    // ==================== PHASE 3: 5-Cycle Rapid Mode-Switch Reconnect Churn ====================
    let modes = [
        (false, false, false), // Direct
        (false, true, false),  // Relay-Assisted P2P
        (false, false, false), // Direct
        (true, false, true),   // Pure Relay
        (false, true, false),  // Relay-Assisted P2P
    ];
    for (idx, &(force_rel, assist, expect_rel)) in modes.iter().enumerate() {
        let tc = Instant::now();
        let mut vc = ViewerSession::connect_with_relay_assist(
            &viewer_id,
            ViewerConnectOptions {
                hub_ws_url: hub_ws_url.clone(),
                stun_addr: Some(bound.stun_addr),
                target_device_id: host_id.device_id.clone(),
                force_relay: force_rel,
                p2p_grace: Duration::from_millis(800),
            },
            assist,
        )
        .await
        .expect("rapid mode-switch reconnect must succeed");
        let hc = tokio::time::timeout(Duration::from_secs(5), peer_rx.recv())
            .await
            .unwrap()
            .expect("host must accept churn session");
        assert_eq!(vc.path.route.is_relay(), expect_rel, "cycle {idx} relay flag mismatch");
        hc.send_video_frame(
            &pframe_payload[..4096],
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
        let got = tokio::time::timeout(Duration::from_secs(3), vc.recv_video_frame())
            .await
            .unwrap()
            .expect("first frame must arrive after mode switch");
        assert_eq!(got.data.len(), 4096);
        println!(
            "[CHURN CYCLE {}/5] force_relay={} relay_assist={} -> route={} (is_relay={}) first_frame_ready={:.1}ms",
            idx + 1,
            force_rel,
            assist,
            vc.path.route.label(),
            vc.path.route.is_relay(),
            tc.elapsed().as_secs_f64() * 1000.0
        );
        vc.close();
        hc.close();
    }

    host_agent.abort();
}
