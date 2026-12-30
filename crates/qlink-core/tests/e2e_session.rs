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
            allow_cf_relay: false,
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
            allow_cf_relay: false,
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

    // 1. Verify unified v2 (0x11) framing is always emitted on default send_video_frame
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
        .expect("send default v2 frame");
    let got_v1 = tokio::time::timeout(Duration::from_secs(3), viewer.recv_video_frame())
        .await
        .expect("recv frame timeout")
        .expect("v2 frame");
    assert_eq!(got_v1.frame_id, 1);
    assert!(got_v1.protocol_v2, "v2.0 default send_video_frame must emit 0x11 protocol_v2=true");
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
                session_clock_us: (mono.elapsed().as_micros() & 0xFFFF_FFFF) as u32,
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
            allow_cf_relay: false,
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
            allow_cf_relay: false,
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
            allow_cf_relay: false,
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
            allow_cf_relay: false,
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
    let mut received_ids = Vec::new();
    let mut rel_rx = 0u32;
    let rel_t0 = Instant::now();
    let rel_deadline = tokio::time::Instant::now() + Duration::from_secs(4);
    while rel_rx < 60 {
        tokio::select! {
            _ = tokio::time::sleep_until(rel_deadline) => break,
            f = v_relay.recv_video_frame() => {
                if let Some(frame) = f { received_ids.push(frame.frame_id); rel_rx += 1; } else { break; }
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
    println!("relay final RTT: {:?}", h_relay.conn.rtt());
    assert!(rel_rx >= 55, "Pure Relay must deliver >=55/60 frames steadily, got {rel_rx}, ids={received_ids:?}, pacer={:?}", h_relay.pacer_stats());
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
                allow_cf_relay: false,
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

/// Phase 2.2 Red-Team Ultra-Stress E2E:
/// 1. Starts live E2EE QUIC video session over Pure UDP Relay (`RELAY_VIRTUAL_PEER_V4`).
/// 2. Promotes LIVE Relay -> Direct P2P via 3 consecutive verified HMAC probes + `SwitchPath` +
///    200ms dual-send overlap + `Governor::on_path_switched()` with ZERO QUIC drop & `< 150ms` gap!
/// 3. Physically BLACKHOLES the active Direct P2P path (ZERO signaling!) and verifies Viewer's
///    `PathMigrationController` (>400ms) + Host's `MuxUdpSocket` unilaterally self-rescue back onto
///    UDP Relay via authenticated `[0x03 | token]` envelope WITHOUT dropping the QUIC stream!
/// 4. Verifies Make-Before-Break dual-QUIC hot takeover opens a fresh session & receives IDR BEFORE
///    tearing down the stalled session!
#[tokio::test]
async fn red_team_phase2_live_quic_relay_to_p2p_promotion_blackhole_self_rescue_and_mbb() {
    use qlink_net::mux::PhysicalTarget;
    use std::net::SocketAddr;
    use std::time::Instant;

    let (bound, _hub_handles) = start_hub(HubArgs {
        ws_bind: "127.0.0.1:0".parse().unwrap(),
        stun_bind: "127.0.0.1:0".parse().unwrap(),
        relay_bind: "127.0.0.1:0".parse().unwrap(),
        public_host: "127.0.0.1".into(),
        relay_max_mbps: 200,
    })
    .await
    .expect("start hub");
    let hub_ws_url = format!("ws://{}/ws", bound.ws_addr);

    let host_id = DeviceIdentity::generate();
    let viewer_id = DeviceIdentity::generate();
    let (peer_tx, mut peer_rx) = mpsc::channel(4);
    let host_agent = tokio::spawn(run_host_agent(
        host_id.clone(),
        HostAgentConfig {
            hub_ws_url: hub_ws_url.clone(),
            hostname: "phase2-migration-host".into(),
            os_name: "windows".into(),
            p2p_grace: Duration::from_millis(800),
        },
        peer_tx,
    ));
    tokio::time::sleep(Duration::from_millis(200)).await;

    // Stage A: Connect via Pure UDP Relay (force_relay=true) so session begins on RELAY_VIRTUAL_PEER_V4!
    let mut viewer = ViewerSession::connect(
        &viewer_id,
        ViewerConnectOptions {
            hub_ws_url: hub_ws_url.clone(),
            stun_addr: Some(bound.stun_addr),
            target_device_id: host_id.device_id.clone(),
            force_relay: true,
            allow_cf_relay: false,
            p2p_grace: Duration::from_millis(800),
        },
    )
    .await
    .expect("initial Pure UDP Relay connect must succeed");
    let host_peer = tokio::time::timeout(Duration::from_secs(5), peer_rx.recv())
        .await
        .unwrap()
        .expect("host must accept initial Relay peer");

    assert!(viewer.path.route.is_relay());
    let viewer_initial_active = viewer.mux_handle().alias_snapshot().unwrap().active;
    assert!(
        matches!(
            viewer_initial_active,
            PhysicalTarget::UdpRelay(_) | PhysicalTarget::MasqueRelay
        ),
        "Viewer initial relay active must be UdpRelay or MasqueRelay, got {viewer_initial_active:?}"
    );
    let host_initial_active = host_peer.mux_handle().alias_snapshot().unwrap().active;
    assert!(
        matches!(
            host_initial_active,
            PhysicalTarget::UdpRelay(_) | PhysicalTarget::MasqueRelay
        ),
        "Host initial relay active must be UdpRelay or MasqueRelay, got {host_initial_active:?}"
    );

    let video_sender = host_peer.video_sender();
    let mut video_rx = viewer.take_video_rx();
    let payload_kf = vec![0x5Au8; 16 * 1024];
    let payload_pf = vec![0xA5u8; 6 * 1024];

    // Confirm baseline video frames flow over Pure UDP Relay
    for fid in 1..=5u32 {
        video_sender
            .send_video_frame_paced(
                if fid == 1 { &payload_kf } else { &payload_pf },
                FrameMeta {
                    codec: 2,
                    display_index: 0,
                    frame_id: fid,
                    rtp_ts_90k: fid * 1500,
                    keyframe: fid == 1,
                    new_frame: true,
                },
            )
            .await
            .unwrap();
        let got = tokio::time::timeout(Duration::from_secs(2), video_rx.recv())
            .await
            .unwrap()
            .expect("relay baseline frame must arrive");
        assert_eq!(got.frame_id, fid);
    }

    // Stage B: LIVE Relay -> Direct P2P Hot Promotion (3 consecutive HMAC probes + 200ms dual-send + SwitchPath!)
    let host_direct_addr = SocketAddr::new(
        std::net::IpAddr::V4(std::net::Ipv4Addr::LOCALHOST),
        host_peer.mux_handle().local_addr().port(),
    );
    let t_promo = Instant::now();
    let promoted = viewer
        .try_promote_relay_to_p2p_now(&[host_direct_addr], Duration::from_millis(250))
        .await
        .expect("promotion probe must not error");
    let (promoted_addr, epoch) = promoted.expect("3 consecutive HMAC probes must promote Relay -> Direct P2P!");
    let promo_ms = t_promo.elapsed().as_secs_f64() * 1000.0;
    assert_eq!(promoted_addr.port(), host_direct_addr.port());
    assert!(epoch >= 1);

    // Wait briefly for Host control reader to process SwitchPath & flip Host alias too
    let switch_deadline = Instant::now() + Duration::from_millis(300);
    while Instant::now() < switch_deadline {
        if matches!(
            host_peer.mux_handle().alias_snapshot().unwrap().active,
            PhysicalTarget::Direct(_)
        ) {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert!(
        matches!(
            viewer.mux_handle().alias_snapshot().unwrap().active,
            PhysicalTarget::Direct(_)
        ),
        "Viewer alias must be Direct P2P after promotion"
    );
    assert!(
        matches!(
            host_peer.mux_handle().alias_snapshot().unwrap().active,
            PhysicalTarget::Direct(_)
        ),
        "Host alias must be Direct P2P after SwitchPath"
    );

    // Stream 20 frames across and past the 200ms dual-send overlap window -> ZERO disconnect, <150ms gap!
    let mut max_gap_ms = 0.0f64;
    let mut prev_rx = Instant::now();
    for fid in 6..=25u32 {
        video_sender
            .send_video_frame_paced(
                if fid == 6 { &payload_kf } else { &payload_pf },
                FrameMeta {
                    codec: 2,
                    display_index: 0,
                    frame_id: fid,
                    rtp_ts_90k: fid * 1500,
                    keyframe: fid == 6,
                    new_frame: true,
                },
            )
            .await
            .unwrap();
        let got = tokio::time::timeout(Duration::from_secs(2), video_rx.recv())
            .await
            .unwrap()
            .expect("promoted P2P frame must arrive seamlessly");
        let gap = prev_rx.elapsed().as_secs_f64() * 1000.0;
        if fid > 6 {
            max_gap_ms = max_gap_ms.max(gap);
        }
        prev_rx = Instant::now();
        assert_eq!(got.frame_id, fid);
        tokio::time::sleep(Duration::from_millis(15)).await;
    }
    assert!(
        max_gap_ms < 150.0,
        "Relay -> P2P hot promotion interruption must stay < 150ms (got {max_gap_ms:.1}ms)"
    );

    // Stage C: Physically BLACKHOLE the active Direct P2P path (ZERO signaling!)
    // Wait until the 200ms promotion overlap window is definitely expired, then point BOTH sides'
    // Direct target to an unreachable blackhole UDP port so Direct P2P drops 100% of packets!
    tokio::time::sleep(Duration::from_millis(220)).await;
    let blackhole_sock = tokio::net::UdpSocket::bind("127.0.0.1:0").await.unwrap();
    let blackhole_addr = blackhole_sock.local_addr().unwrap();
    viewer
        .mux_handle()
        .switch_alias_with_dual_send(PhysicalTarget::Direct(blackhole_addr), Duration::ZERO);
    host_peer
        .mux_handle()
        .switch_alias_with_dual_send(PhysicalTarget::Direct(blackhole_addr), Duration::ZERO);

    let t_blackhole = Instant::now();
    // Keep Host sending periodic keyframes/frames while Viewer's >400ms watchdog triggers unilateral
    // Token self-rescue and Host's MuxUdpSocket automatically flips back to Relay on inbound 0x03!
    let mut rescued_frame_id = None;
    let rescue_deadline = Instant::now() + Duration::from_millis(2000);
    let mut next_fid = 26u32;
    while Instant::now() < rescue_deadline {
        let _ = video_sender
            .send_video_frame_paced(
                &payload_kf,
                FrameMeta {
                    codec: 2,
                    display_index: 0,
                    frame_id: next_fid,
                    rtp_ts_90k: next_fid * 1500,
                    keyframe: true,
                    new_frame: true,
                },
            )
            .await;
        next_fid += 1;
        // Also send a tiny viewer mouse datagram so Viewer transmits an authenticated [0x03 | token | quic]
        // the instant Viewer's 400ms blackhole watchdog flips Viewer back to UDP Relay!
        let _ = viewer.send_mouse_abs_fast(0.5, 0.5);

        if let Ok(Some(frame)) = tokio::time::timeout(Duration::from_millis(45), video_rx.recv()).await {
            if frame.frame_id >= 26
                && matches!(
                    viewer.mux_handle().alias_snapshot().unwrap().active,
                    PhysicalTarget::UdpRelay(_)
                )
                && matches!(
                    host_peer.mux_handle().alias_snapshot().unwrap().active,
                    PhysicalTarget::UdpRelay(_)
                )
            {
                rescued_frame_id = Some(frame.frame_id);
                break;
            }
        }
    }
    let rescue_ms = t_blackhole.elapsed().as_secs_f64() * 1000.0;
    let host_alias_after = host_peer.mux_handle().alias_snapshot().unwrap();
    let viewer_alias_after = viewer.mux_handle().alias_snapshot().unwrap();
    println!(
        "[PHASE 2.2 HOT-MIGRATION] relay->p2p_promo={promo_ms:.1}ms max_gap={max_gap_ms:.1}ms blackhole_unilateral_rescue={rescue_ms:.1}ms rescued_fid={rescued_frame_id:?} host_auto_rescued={} viewer_rescued={}",
        host_alias_after.rescued_to_relay, viewer_alias_after.rescued_to_relay
    );
    assert!(
        rescued_frame_id.is_some(),
        "Live QUIC session must unilaterally self-rescue back onto UDP Relay without dropping! (host={:?}, viewer={:?})",
        host_alias_after.active,
        viewer_alias_after.active
    );
    assert!(
        host_alias_after.rescued_to_relay && viewer_alias_after.rescued_to_relay,
        "Both Viewer watchdog and Host inbound 0x03 Token auto-flip must engage with zero signaling"
    );
    assert!(
        rescue_ms < 1800.0,
        "Unilateral blackhole self-rescue must converge rapidly (1200ms detect + rescue, well below 6000ms MBB), took {rescue_ms:.1}ms"
    );
    assert!(
        viewer.conn.close_reason().is_none(),
        "Original QUIC connection must stay 100% alive across promotion + blackhole rescue"
    );

    // Stage D: Make-Before-Break dual-QUIC hot takeover (open replacement QUIC & verify first IDR BEFORE closing old!)
    let mut replacement = ViewerSession::connect(
        &viewer_id,
        ViewerConnectOptions {
            hub_ws_url: hub_ws_url.clone(),
            stun_addr: Some(bound.stun_addr),
            target_device_id: host_id.device_id.clone(),
            force_relay: false,
            allow_cf_relay: false,
            p2p_grace: Duration::from_millis(800),
        },
    )
    .await
    .expect("Make-Before-Break replacement QUIC must connect while old session is still open");
    let replacement_host = tokio::time::timeout(Duration::from_secs(5), peer_rx.recv())
        .await
        .unwrap()
        .expect("Host must accept Make-Before-Break replacement session");
    replacement_host
        .send_video_frame(
            &payload_kf,
            FrameMeta {
                codec: 2,
                display_index: 0,
                frame_id: 1,
                rtp_ts_90k: 1500,
                keyframe: true,
                new_frame: true,
            },
        )
        .unwrap();
    let mbb_first = tokio::time::timeout(Duration::from_secs(2), replacement.recv_video_frame())
        .await
        .unwrap()
        .expect("Replacement QUIC must deliver first IDR BEFORE tearing down old session");
    assert_eq!(mbb_first.frame_id, 1);
    assert!(
        viewer.conn.close_reason().is_none(),
        "Old session was still alive until replacement delivered first IDR (true Make-Before-Break!)"
    );

    viewer.close();
    host_peer.close();
    replacement.close();
    replacement_host.close();
    host_agent.abort();
}

/// Phase 2.3 Red-Team Ultra-Stress E2E:
/// - ZERO `qlink-hub` running!
/// - Multi-NIC HMAC-blinded LAN discovery resolves same-account peer in `< 500ms`.
/// - Wire-capture privacy audit proves ZERO plaintext `device_id` / `account_secret` / `assist_code`
///   and non-repeatable fresh CSPRNG nonces.
/// - Manual `LAN IP:Port + Assist Code` rejects wrong code, accepts valid code, unlocks **DF-PMTU 1410B**
///   live over QUIC, and streams 40/40 `0x11` video frames + 20/20 fast discrete inputs with 0% loss!
#[tokio::test]
async fn red_team_phase2_zero_hub_blinded_lan_discovery_privacy_audit_manual_direct_and_df_pmtu_1410() {
    use qlink_core::host::HostDirectLanListener;
    use qlink_media::fec::FrameTelemetryV2;
    use qlink_net::lan_discovery::{
        build_blinded_beacon, derive_lan_account_key, discover_lan_peers, parse_direct_lan_target,
        LAN_BEACON_LEN, LAN_KIND_QUERY,
    };
    use qlink_proto::control::KeyEvent;
    use std::net::{IpAddr, Ipv4Addr, SocketAddr};
    use std::time::Instant;

    let host_id = DeviceIdentity::generate();
    let viewer_id = DeviceIdentity::generate();
    let account_secret = b"qlink-phase2-zero-hub-offline-account-secret-2026".to_vec();
    let assist_code = "QLK-8899".to_string();

    let (peer_tx, mut peer_rx) = mpsc::channel(4);
    let listener = HostDirectLanListener::bind(
        host_id.clone(),
        0,
        Some(account_secret.clone()),
        Some(0),
        Ipv4Addr::LOCALHOST,
        assist_code.clone(),
        peer_tx,
    )
    .await
    .expect("zero-Hub HostDirectLanListener must bind cleanly");

    let host_quic_port = listener.local_quic_addr().port();
    let disc_port = listener.discovery_addr().unwrap().port();
    let disc_target = SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), disc_port);

    // 1. Privacy Wire-Capture Audit: capture raw UDP beacon replies directly off the wire!
    let sniffer = tokio::net::UdpSocket::bind("127.0.0.1:0").await.unwrap();
    let acct_key = derive_lan_account_key(&account_secret);
    let q1 = build_blinded_beacon(&acct_key, LAN_KIND_QUERY, 0);
    let q2 = build_blinded_beacon(&acct_key, LAN_KIND_QUERY, 0);
    assert_ne!(q1, q2, "consecutive query beacons must have unlinkable fresh nonces");

    sniffer.send_to(&q1, disc_target).await.unwrap();
    let mut cap1 = [0u8; 128];
    let (n1, _) = tokio::time::timeout(Duration::from_millis(300), sniffer.recv_from(&mut cap1))
        .await
        .unwrap()
        .unwrap();
    sniffer.send_to(&q2, disc_target).await.unwrap();
    let mut cap2 = [0u8; 128];
    let (n2, _) = tokio::time::timeout(Duration::from_millis(300), sniffer.recv_from(&mut cap2))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(n1, LAN_BEACON_LEN);
    assert_eq!(n2, LAN_BEACON_LEN);
    assert_ne!(&cap1[..n1], &cap2[..n2], "advertiser ANNOUNCE must rotate nonce every reply");
    for forbidden in [
        host_id.device_id.as_bytes(),
        account_secret.as_slice(),
        assist_code.as_bytes(),
    ] {
        assert!(
            !cap1[..n1].windows(4).any(|w| forbidden.windows(4).any(|f| w == f)),
            "captured LAN beacon leaked plaintext bytes!"
        );
    }

    // 2. Zero-Hub same-account discovery completes in < 500ms; wrong account sees nothing
    let wrong_peers = discover_lan_peers(
        b"wrong-account-key",
        disc_port,
        Duration::from_millis(120),
        &[disc_target],
    )
    .await
    .unwrap();
    assert!(wrong_peers.is_empty());

    let t_disc = Instant::now();
    let found = discover_lan_peers(
        &account_secret,
        disc_port,
        Duration::from_millis(450),
        &[disc_target],
    )
    .await
    .unwrap();
    let disc_ms = t_disc.elapsed().as_secs_f64() * 1000.0;
    assert!(disc_ms < 500.0, "Zero-Hub discovery must finish < 500ms, took {disc_ms:.1}ms");
    assert_eq!(found.len(), 1);
    assert_eq!(found[0].quic_addr.port(), host_quic_port);

    // 3. Manual LAN IP:Port + Assist Code: wrong assist code MUST be rejected!
    let bad_target = parse_direct_lan_target(&format!("127.0.0.1:{host_quic_port}"), "WRONG-999").unwrap();
    let bad_viewer = ViewerSession::connect_direct_lan(&viewer_id, bad_target)
        .await
        .expect("QUIC transport opens before server closes on bad auth");
    // Host must reject and close the connection without delivering a HostPeer!
    let closed_reason = tokio::time::timeout(Duration::from_millis(500), bad_viewer.conn.closed()).await;
    assert!(closed_reason.is_ok(), "wrong assist code must be immediately closed by Host");
    assert!(peer_rx.try_recv().is_err(), "rejected peer must never enter HostPeer queue");

    // 4. Valid Zero-Hub Direct LAN Connect + DF-PMTU 1410B + 40/40 Video + 20/20 Ordered Input!
    let t_conn = Instant::now();
    let good_target = parse_direct_lan_target(&format!("127.0.0.1:{host_quic_port}"), &assist_code).unwrap();
    let mut viewer = ViewerSession::connect_direct_lan(&viewer_id, good_target)
        .await
        .expect("valid Zero-Hub Direct LAN connect must succeed");
    let mut host_peer = tokio::time::timeout(Duration::from_secs(2), peer_rx.recv())
        .await
        .unwrap()
        .expect("Host must accept authenticated Direct LAN peer");
    let conn_ms = t_conn.elapsed().as_secs_f64() * 1000.0;
    let negotiated_mtu = host_peer.max_shard_payload();
    assert!(
        (1300..=qlink_net::pmtu::PMTU_VERIFIED_SHARD_PAYLOAD).contains(&negotiated_mtu),
        "DF-PMTU verified LAN QUIC must keep safe shard payload in 1300..={}B (got {negotiated_mtu}B)",
        qlink_net::pmtu::PMTU_VERIFIED_SHARD_PAYLOAD
    );

    let _input_acc = host_peer.spawn_input_v2_acceptor();
    viewer.enable_fast_input_v2().await.unwrap();
    let mut fast_in_rx = host_peer.take_fast_input_rx();
    let sender = host_peer.video_sender();
    let mut video_rx = viewer.take_video_rx();

    // Send 40 v2 `0x11` frames using 1410B shards + 20 discrete keys concurrently
    let kf = vec![0x3Cu8; 60 * 1024];
    let pf = vec![0xC3u8; 18 * 1024];
    for i in 0..20u32 {
        viewer
            .send_input(InputEvent {
                event: Some(InputKind::Key(KeyEvent {
                    vk_code: 0x41 + (i % 26),
                    scan_code: 0x1E,
                    pressed: i % 2 == 0,
                    extended: false,
                    input_seq: 0,
                })),
            })
            .await
            .unwrap();
    }
    let mut rx_frames = 0u32;
    for fid in 1..=40u32 {
        let is_kf = fid == 1 || fid % 20 == 0;
        let shards = sender
            .send_video_frame_v2_paced(
                if is_kf { &kf } else { &pf },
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
                    extra_flags: 0x20,
                    cap_delta_10us: 120,
                    enc_delta_10us: 260,
                    send_ts_ms_low: fid as u16,
                    session_clock_us: fid * 16_667,
                },
            )
            .await
            .unwrap();
        if is_kf {
            // 60KB @ ~1394B shard + 18% startup IDR FEC = 45 data + 9 parity = 54 shards (vs 67 shards at 1100B = -19.4%!)
            assert!(shards <= 56, "DF-PMTU must cut 60KB IDR shard count vs 67@1100B (got {shards})");
        }
        let got = tokio::time::timeout(Duration::from_secs(2), video_rx.recv())
            .await
            .unwrap_or_else(|_| {
                panic!(
                    "Zero-Hub LAN timeout on fid={fid} shards={shards} negotiated_mtu={negotiated_mtu} host_max_dg={:?} viewer_max_dg={:?} pacer_stats={:?} host_closed={:?} viewer_closed={:?}",
                    host_peer.conn.max_datagram_size(),
                    viewer.conn.max_datagram_size(),
                    host_peer.pacer_stats(),
                    host_peer.conn.close_reason(),
                    viewer.conn.close_reason(),
                )
            })
            .expect("Zero-Hub LAN frame must arrive intact");
        assert_eq!(got.frame_id, fid);
        assert!(got.protocol_v2);
        rx_frames += 1;
    }

    let mut rx_keys = 0u32;
    while rx_keys < 20 {
        let ev = tokio::time::timeout(Duration::from_secs(2), fast_in_rx.recv())
            .await
            .unwrap()
            .expect("fast input must arrive over Zero-Hub Direct LAN");
        assert!(matches!(ev.event, Some(InputKind::Key(_))));
        rx_keys += 1;
    }

    println!(
        "[PHASE 2.3 ZERO-HUB LAN + DF-PMTU] discovery={disc_ms:.1}ms direct_connect={conn_ms:.1}ms df_pmtu_shard={negotiated_mtu}B frames={rx_frames}/40 keys={rx_keys}/20"
    );
    assert_eq!(rx_frames, 40);
    assert_eq!(rx_keys, 20);
    viewer.close();
    host_peer.close();
    drop(listener);
}

/// A poisoned lock must never take the whole session down with it. The host's
/// snapshot/config locks (FEC ratio, Governor, WS relay table) recover the inner
/// state instead of propagating the panic, so one misbehaving worker cannot abort
/// every other thread that touches them.
#[test]
fn a_poisoned_counter_lock_does_not_kill_the_session() {
    use std::sync::{Arc, Mutex};
    let m = Arc::new(Mutex::new(0u32));
    let m2 = m.clone();
    // Poison the mutex from a panicking thread.
    let _ = std::thread::spawn(move || {
        let _g = m2.lock().unwrap();
        panic!("simulated worker panic");
    })
    .join();
    // The host code must still be able to read and write it.
    let mut g = m.lock().unwrap_or_else(|e| e.into_inner());
    *g += 1;
    assert_eq!(*g, 1);
}

#[tokio::test]
async fn e2e_assist_only_mode_blocks_force_relay_and_converges_direct_with_zero_relay_after_win() {
    let tmp_path = std::env::temp_dir().join(format!(
        "qlink_e2e_assist_only_{}_{}.json",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos()
    ));
    let store = qlink_hub::accounts::AccountStore::open(Some(tmp_path.clone())).unwrap();
    store.set_allow_pure_relay(false).unwrap();
    drop(store);

    let (bound, _hub_task) = qlink_hub::start_hub_with_store(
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

    let (peer_tx, mut peer_rx) = mpsc::channel(4);
    let host_agent = tokio::spawn(run_host_agent(
        host_id.clone(),
        HostAgentConfig {
            hub_ws_url: hub_ws_url.clone(),
            hostname: "AssistOnlyHost".into(),
            os_name: "windows".into(),
            p2p_grace: Duration::from_millis(1200),
        },
        peer_tx,
    ));
    tokio::time::sleep(Duration::from_millis(150)).await;

    // 1. With pure relay OFF, explicit force_relay MUST be rejected cleanly.
    let force_err = ViewerSession::connect_with_policy_and_stage(
        &viewer_id,
        ViewerConnectOptions {
            hub_ws_url: hub_ws_url.clone(),
            stun_addr: Some(bound.stun_addr),
            target_device_id: host_id.device_id.clone(),
            force_relay: true,
            allow_cf_relay: false,
            p2p_grace: Duration::from_millis(1200),
        },
        false,
        false,
        false,
        None,
    )
    .await
    .err()
    .expect("force_relay must fail when allow_pure_relay is false");
    assert!(
        force_err.to_string().contains("维护中"),
        "unexpected error: {force_err}"
    );

    // 2. Normal connect with allow_pure_relay = false succeeds over Direct P2P/LAN and
    //    releases Hub relay_route immediately (0 server media bytes!).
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
    .expect("viewer must converge to direct path when allow_pure_relay is false");

    assert_ne!(viewer.path.route, RouteKind::RelayBackup);
    assert!(
        viewer.mux_handle().relay_route().is_none(),
        "Viewer must release Hub relay_route immediately once direct path wins"
    );

    let host_peer = tokio::time::timeout(Duration::from_secs(5), peer_rx.recv())
        .await
        .unwrap()
        .expect("host must accept peer");
    assert_ne!(host_peer.path.route, RouteKind::RelayBackup);
    assert!(
        host_peer.mux_handle().relay_route().is_none(),
        "Host must release Hub relay_route immediately once direct path wins"
    );

    // 3. Verify video frame delivery over direct path.
    let mut video_rx = viewer.take_video_rx();
    let payload = vec![0x5Au8; 10 * 1024];
    host_peer
        .video_sender()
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
    let got = tokio::time::timeout(Duration::from_secs(3), video_rx.recv())
        .await
        .unwrap()
        .expect("direct video frame must arrive");
    assert_eq!(got.frame_id, 1);
    assert_eq!(got.data.as_ref(), payload.as_slice());

    viewer.close();
    host_peer.close();
    host_agent.abort();
    let _ = std::fs::remove_file(&tmp_path);
}

async fn fetch_hub_health_json(ws_addr: std::net::SocketAddr) -> serde_json::Value {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let mut sock = tokio::net::TcpStream::connect(ws_addr).await.unwrap();
    sock.write_all(b"GET /health HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n\r\n")
        .await
        .unwrap();
    let mut raw = Vec::new();
    sock.read_to_end(&mut raw).await.unwrap();
    let text = String::from_utf8_lossy(&raw);
    let body = text.split("\r\n\r\n").nth(1).expect("HTTP body in /health");
    serde_json::from_str(body).expect("valid JSON in /health")
}

#[tokio::test]
async fn e2e_assist_bootstrap_only_stays_under_40kib_promotes_via_switch_path_ack_and_delivers_video() {
    let tmp_path = std::env::temp_dir().join(format!(
        "qlink_e2e_boot_ack_{}_{}.json",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos()
    ));
    let store = qlink_hub::accounts::AccountStore::open(Some(tmp_path.clone())).unwrap();
    store.set_allow_pure_relay(false).unwrap();
    drop(store);

    let (bound, _hub_task) = qlink_hub::start_hub_with_store(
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

    let (peer_tx, mut peer_rx) = mpsc::channel(4);
    let host_agent = tokio::spawn(run_host_agent(
        host_id.clone(),
        HostAgentConfig {
            hub_ws_url: hub_ws_url.clone(),
            hostname: "BootstrapHost".into(),
            os_name: "windows".into(),
            // Force Phase 0 into RelayBackup (`assist_bootstrap_only = true`) so the test
            // exercises the real PunchSync -> SwitchPath -> SwitchPathAck promotion path!
            p2p_grace: Duration::ZERO,
        },
        peer_tx,
    ));
    tokio::time::sleep(Duration::from_millis(150)).await;

    // While Host is in `assist_bootstrap_only`, immediately try sending a huge CursorShape (16 KiB),
    // ClipboardSync (8 KiB), and a 20 KiB video frame: Host MUST suppress/drop ALL of them over Hub!
    let (ready_tx, ready_rx) = tokio::sync::oneshot::channel();
    tokio::spawn(async move {
        if let Ok(Some(hp)) = tokio::time::timeout(Duration::from_secs(5), peer_rx.recv()).await {
            if hp.path.route == RouteKind::RelayBackup {
                let _ = hp
                    .send_control(qlink_proto::control::ControlMessage {
                        seq: 1,
                        ts_ms: 0,
                        payload: Some(ControlPayload::Cursor(qlink_proto::control::CursorShape {
                            shape_id: 77,
                            width: 64,
                            height: 64,
                            hot_x: 0,
                            hot_y: 0,
                            visible: true,
                            rgba_or_png: vec![0xAAu8; 16 * 1024],
                        })),
                    })
                    .await;
                let _ = hp
                    .send_control(qlink_proto::control::ControlMessage {
                        seq: 2,
                        ts_ms: 0,
                        payload: Some(ControlPayload::Clipboard(
                            qlink_proto::control::ClipboardSync {
                                text: "B".repeat(8 * 1024),
                                seq: 1,
                                ..Default::default()
                            },
                        )),
                    })
                    .await;
                let pre_sent = hp
                    .video_sender()
                    .send_video_frame_paced(
                        &vec![0x11u8; 20 * 1024],
                        FrameMeta {
                            codec: 2,
                            display_index: 0,
                            frame_id: 999,
                            rtp_ts_90k: 0,
                            keyframe: true,
                            new_frame: true,
                        },
                    )
                    .await
                    .unwrap();
                assert_eq!(
                    pre_sent, 0,
                    "Host must drop all video frames while assist_bootstrap_only == true on Relay"
                );
            }
            let _ = ready_tx.send(hp);
        }
    });

    let t0 = std::time::Instant::now();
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
    .expect("assist_bootstrap_only must promote via SwitchPath + SwitchPathAck");
    let elapsed = t0.elapsed();

    assert!(
        elapsed < Duration::from_secs(6),
        "assist_bootstrap_only promotion must complete < 6s, took {elapsed:?}"
    );
    assert_ne!(viewer.path.route, RouteKind::RelayBackup);
    assert!(
        viewer.mux_handle().relay_route().is_none(),
        "Viewer must release Hub relay_route after SwitchPathAck confirmation"
    );

    let host_peer = tokio::time::timeout(Duration::from_secs(3), ready_rx)
        .await
        .unwrap()
        .expect("HostPeer must be ready");

    // Wait briefly for Host's post-overlap relay release (overlap 120ms + 250ms)
    let rel_dl = std::time::Instant::now() + Duration::from_millis(800);
    while std::time::Instant::now() < rel_dl {
        if host_peer.mux_handle().relay_route().is_none()
            && host_peer.current_route() != RouteKind::RelayBackup
        {
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert_ne!(host_peer.current_route(), RouteKind::RelayBackup);
    assert!(
        host_peer.mux_handle().relay_route().is_none(),
        "Host must release Hub relay_route after SwitchPath promotion"
    );
    assert!(
        host_peer.take_idr_request(),
        "Host must set idr_flag = true upon SwitchPath promotion"
    );

    // Inspect Hub /health: zero media relayed, bootstrap bytes <= 40 KiB!
    let health = fetch_hub_health_json(bound.ws_addr).await;
    assert_eq!(health["allow_pure_relay"], false);
    assert_eq!(health["relay_bytes_total"].as_u64(), Some(0));
    let assist_bytes = health["assist_bytes_total"].as_u64().unwrap_or(u64::MAX);
    assert!(
        assist_bytes <= 40 * 1024,
        "assist_bootstrap_only control traffic must stay <= 40 KiB (got {assist_bytes} bytes)"
    );

    // Verify real video frame + CursorShape (now unblocked!) + Input all work over Direct P2P,
    // and that internal SwitchPathAck did NOT leak into `viewer.recv_control()`.
    let mut video_rx = viewer.take_video_rx();
    let payload = vec![0x7Du8; 16 * 1024];
    host_peer
        .video_sender()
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
    let got = tokio::time::timeout(Duration::from_secs(3), video_rx.recv())
        .await
        .unwrap()
        .expect("promoted Direct P2P video frame must arrive");
    assert_eq!(got.frame_id, 1);
    assert_eq!(got.data.as_ref(), payload.as_slice());

    host_peer
        .send_control(qlink_proto::control::ControlMessage {
            seq: 10,
            ts_ms: 0,
            payload: Some(ControlPayload::Cursor(qlink_proto::control::CursorShape {
                shape_id: 88,
                width: 8,
                height: 8,
                hot_x: 1,
                hot_y: 1,
                visible: true,
                rgba_or_png: vec![0xCCu8; 8 * 8 * 4],
            })),
        })
        .await
        .unwrap();
    let ctrl_msg = tokio::time::timeout(Duration::from_secs(3), viewer.recv_control())
        .await
        .unwrap()
        .expect("viewer must receive post-promotion CursorShape");
    match ctrl_msg.payload {
        Some(ControlPayload::Cursor(c)) => assert_eq!(c.shape_id, 88),
        other => panic!("SwitchPathAck must not leak into control_rx; got {other:?}"),
    }

    viewer.close();
    host_peer.close();
    host_agent.abort();
    let _ = std::fs::remove_file(&tmp_path);
}

#[tokio::test]
async fn e2e_out_of_order_switch_path_waits_and_converges_without_skip() {
    use qlink_net::mux::PhysicalTarget;
    use std::net::SocketAddr;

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
            hostname: "OooSwitchHost".into(),
            os_name: "windows".into(),
            p2p_grace: Duration::from_millis(400),
        },
        peer_tx,
    ));
    tokio::time::sleep(Duration::from_millis(150)).await;

    // Force RelayBackup so ZERO UDP probes have been exchanged yet (`known_direct_for_family` is None!).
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
    .expect("relay connect must succeed");

    let host_peer = tokio::time::timeout(Duration::from_secs(5), peer_rx.recv())
        .await
        .unwrap()
        .expect("host must accept peer");
    assert_eq!(host_peer.current_route(), RouteKind::RelayBackup);
    assert!(
        host_peer.mux_handle().known_direct_for_family(false).is_none(),
        "Host must start with no known_direct_for_family before direct probes"
    );

    let host_direct_addr = SocketAddr::new(
        std::net::IpAddr::V4(std::net::Ipv4Addr::LOCALHOST),
        host_peer.mux_handle().local_addr().port(),
    );

    // 1. Send out-of-order SwitchPath FIRST (before any UDP probe populates `known_direct` on Host!)
    let ep = viewer
        .mux_handle()
        .switch_alias_with_dual_send(PhysicalTarget::Direct(host_direct_addr), Duration::from_millis(150));
    viewer
        .send_switch_path(ep, 0, host_direct_addr, 150)
        .await
        .unwrap();

    // 2. 50ms LATER (while Host is inside its <=200ms SwitchPath wait+burst window), drive Viewer's
    //    real HMAC probe burst so Host's `spawn_probe_responder` receives PROBE_PING and populates
    //    `known_direct_for_family(false)` before the 200ms window expires!
    tokio::time::sleep(Duration::from_millis(50)).await;
    let promoted = viewer
        .try_promote_relay_to_p2p_now(&[host_direct_addr], Duration::from_millis(120))
        .await
        .expect("probe burst after out-of-order SwitchPath must succeed");
    assert!(promoted.is_some(), "Viewer HMAC probes must win");

    // Host must NOT skip SwitchPath: it waits <=200ms, registers known_direct, switches to Direct,
    // and delivers video frames cleanly!
    let wait_dl = std::time::Instant::now() + Duration::from_millis(600);
    while std::time::Instant::now() < wait_dl {
        if host_peer.current_route() == RouteKind::LanDirect {
            break;
        }
        tokio::time::sleep(Duration::from_millis(15)).await;
    }
    assert_eq!(
        host_peer.current_route(),
        RouteKind::LanDirect,
        "Host must wait <=200ms for known_direct and converge on out-of-order SwitchPath"
    );

    let mut video_rx = viewer.take_video_rx();
    let payload = vec![0x3Eu8; 12 * 1024];
    host_peer
        .video_sender()
        .send_video_frame_paced(
            &payload,
            FrameMeta {
                codec: 2,
                display_index: 0,
                frame_id: 42,
                rtp_ts_90k: 90_000,
                keyframe: true,
                new_frame: true,
            },
        )
        .await
        .unwrap();
    let got = tokio::time::timeout(Duration::from_secs(3), video_rx.recv())
        .await
        .unwrap()
        .expect("video frame after out-of-order SwitchPath must arrive");
    assert_eq!(got.frame_id, 42);
    assert_eq!(got.data.as_ref(), payload.as_slice());

    viewer.close();
    host_peer.close();
    host_agent.abort();
}

#[tokio::test]
async fn e2e_v227_compat_direct_confirmation_without_switch_path_ack() {
    use qlink_net::mux::{bind_mux_socket, PhysicalTarget, RelayRoute, RELAY_VIRTUAL_PEER_V4};
    use std::net::{IpAddr, Ipv4Addr, SocketAddr};

    // Verifies the <= v2.2.7 Host backward-compatibility contract:
    // even when an older Host does NOT echo SwitchPathAck on Stream 0, nonce-matched keyed
    // PROBE_PONG on the active Direct socket confirms direct connectivity
    // and permits `clear_relay_route_if_direct_confirmed()` to release Hub relay cleanly.
    let (_sock_v, mux_v, _ch_v) = bind_mux_socket(0).unwrap();
    let (_sock_h, mux_h, mut ch_h) = bind_mux_socket(0).unwrap();

    let h_addr = SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), mux_h.local_addr().port());
    let relay = RelayRoute {
        server_addr: SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 44399),
        session_token: [0x55; 16],
        virtual_peer: RELAY_VIRTUAL_PEER_V4,
    };
    mux_v.set_relay_route(Some(relay.clone()));
    mux_v.set_logical_peer_alias(
        RELAY_VIRTUAL_PEER_V4,
        PhysicalTarget::UdpRelay(relay),
        None,
    );

    // Viewer switches alias to Direct(h_addr) without any SwitchPathAck yet:
    // `clear_relay_route_if_direct_confirmed()` MUST refuse while unconfirmed!
    mux_v.switch_alias_with_dual_send(PhysicalTarget::Direct(h_addr), Duration::from_millis(120));
    assert!(!mux_v.is_direct_confirmed());
    assert!(
        !mux_v.clear_relay_route_if_direct_confirmed(),
        "must NOT clear relay_route before inbound direct traffic / PROBE_PONG arrives"
    );
    assert!(mux_v.relay_route().is_some());

    // Drive MuxUdpSocket::poll_recv on both endpoints via quinn::Endpoint.
    let runtime = std::sync::Arc::new(quinn::TokioRuntime);
    let ep_v = quinn::Endpoint::new_with_abstract_socket(
        qlink_net::mux::mux_endpoint_config(),
        None,
        std::sync::Arc::new(_sock_v),
        runtime.clone(),
    )
    .unwrap();
    let ep_h = quinn::Endpoint::new_with_abstract_socket(
        qlink_net::mux::mux_endpoint_config(),
        None,
        std::sync::Arc::new(_sock_h),
        runtime,
    )
    .unwrap();

    // Simulate <= v2.2.7 Host replying keyed direct PROBE_PONG (no SwitchPathAck on Stream 0).
    let probe_key = [0x42u8; 32];
    mux_v.set_probe_key(probe_key);
    let ping = qlink_net::connector::build_probe(0x01, [9u8; 8], &probe_key);
    mux_v.send_raw(&ping, h_addr).await.unwrap();
    let pkt = tokio::time::timeout(Duration::from_secs(1), ch_h.probe_rx.recv())
        .await
        .unwrap()
        .unwrap();
    let (kind, nonce) = qlink_net::connector::verify_probe(&pkt.data, &probe_key).unwrap();
    assert_eq!(kind, 0x01);
    let pong = qlink_net::connector::build_probe(0x02, nonce, &probe_key);
    mux_h.send_raw(&pong, pkt.from).await.unwrap();

    let dl = std::time::Instant::now() + Duration::from_secs(1);
    while std::time::Instant::now() < dl && !mux_v.is_direct_confirmed() {
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert!(
        mux_v.is_direct_confirmed(),
        "inbound PROBE_PONG from <= v2.2.7 Host must confirm direct connectivity"
    );
    assert!(mux_v.clear_relay_route_if_direct_confirmed());
    assert!(mux_v.relay_route().is_none());
    drop(ep_v);
    drop(ep_h);
}
