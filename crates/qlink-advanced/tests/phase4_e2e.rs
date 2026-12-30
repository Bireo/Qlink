//! End-to-End integration tests for Qlink Phase 4 Game-Grade & Security Suite:
//!   1. Salted BLAKE3 Remote Assistance Code Challenge-Response (wrong code rejected, valid accepted)
//!   2. Bidirectional Remote Microphone (`MEDIA_MIC_ADPCM 0x22`) over QUIC Datagram
//!   3. Gamepad State & Rumble Feedback over Control Stream 0
//!   4. Wake-on-LAN Magic Packet relayed via `HostCommand::SendWol` and verified on real UDP socket

use qlink_advanced::assist_auth::{answer_challenge, AssistCodeStore};
use qlink_advanced::wol::send_magic_packet;
use qlink_core::host::{run_host_agent, HostAgentConfig};
use qlink_core::viewer::{ViewerConnectOptions, ViewerSession};
use qlink_core::DeviceIdentity;
use qlink_hub::{start_hub, HubArgs};
use qlink_media::audio::{decode_stereo_adpcm, encode_stereo_adpcm, AUDIO_FRAME_SAMPLES};
use qlink_proto::control::{
    ControlMessage, ControlPayload, GamepadRumble, GamepadState, HostActionKind, HostCommand,
    HostStatus, InputEvent, InputKind,
};
use std::time::Duration;
use tokio::net::UdpSocket;
use tokio::sync::mpsc;

#[tokio::test]
async fn e2e_phase4_auth_mic_gamepad_and_wol() {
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
            hostname: "Phase4Host".into(),
            os_name: "windows".into(),
            p2p_grace: Duration::from_millis(1200),
        },
        peer_tx,
    ));

    tokio::time::sleep(Duration::from_millis(150)).await;

    let mut viewer = ViewerSession::connect(
        &viewer_id,
        ViewerConnectOptions {
            hub_ws_url,
            stun_addr: Some(bound.stun_addr),
            target_device_id: host_id.device_id.clone(),
            force_relay: false,
            allow_cf_relay: false,
            p2p_grace: Duration::from_millis(1200),
        },
    )
    .await
    .expect("viewer must establish E2EE QUIC connection");

    let mut host_peer = tokio::time::timeout(Duration::from_secs(5), peer_rx.recv())
        .await
        .unwrap()
        .expect("host must accept peer");

    // =========================================================================
    // 1. SALTED BLAKE3 REMOTE ASSISTANCE CODE CHALLENGE-RESPONSE
    // =========================================================================
    let store = AssistCodeStore::from_code("731-904");
    let mut challenge = store.begin_challenge();

    host_peer
        .send_control(ControlMessage {
            seq: 1,
            ts_ms: 0,
            payload: Some(ControlPayload::AuthChallenge(challenge.to_wire())),
        })
        .await
        .unwrap();

    let wire_challenge = match tokio::time::timeout(Duration::from_secs(3), viewer.recv_control())
        .await
        .unwrap()
        .unwrap()
        .payload
    {
        Some(ControlPayload::AuthChallenge(c)) => c,
        other => panic!("expected AuthChallenge, got {other:?}"),
    };

    // Wrong code MUST be rejected
    viewer
        .send_control(ControlPayload::AuthResponse(answer_challenge(
            &wire_challenge,
            "111-222",
        )))
        .await
        .unwrap();
    let bad_resp = tokio::time::timeout(Duration::from_secs(3), async {
        while let Some(m) = host_peer.recv_control().await {
            if let Some(ControlPayload::AuthResponse(r)) = m.payload {
                return Some(r);
            }
        }
        None
    })
    .await
    .unwrap()
    .unwrap();
    assert!(challenge.verify(&bad_resp).is_err());

    // Correct code MUST be accepted
    viewer
        .send_control(ControlPayload::AuthResponse(answer_challenge(
            &wire_challenge,
            "731904",
        )))
        .await
        .unwrap();
    let ok_resp = tokio::time::timeout(Duration::from_secs(3), async {
        while let Some(m) = host_peer.recv_control().await {
            if let Some(ControlPayload::AuthResponse(r)) = m.payload {
                return Some(r);
            }
        }
        None
    })
    .await
    .unwrap()
    .unwrap();
    assert!(challenge.verify(&ok_resp).is_ok());

    host_peer
        .send_control(ControlMessage {
            seq: 2,
            ts_ms: 0,
            payload: Some(ControlPayload::HostStatus(HostStatus {
                auth_accepted: true,
                auth_message: "ok".into(),
                privacy_screen_active: false,
                host_muted: false,
                gamepad_driver_ready: false,
                ..Default::default()
            })),
        })
        .await
        .unwrap();
    let status = tokio::time::timeout(Duration::from_secs(3), viewer.recv_control())
        .await
        .unwrap()
        .unwrap();
    assert!(matches!(
        status.payload,
        Some(ControlPayload::HostStatus(HostStatus {
            auth_accepted: true,
            ..
        }))
    ));

    // =========================================================================
    // 2. BIDIRECTIONAL REMOTE MICROPHONE (`MEDIA_MIC_ADPCM 0x22`)
    // =========================================================================
    let mut mic_pcm = Vec::with_capacity(AUDIO_FRAME_SAMPLES * 2);
    for i in 0..AUDIO_FRAME_SAMPLES {
        let s = (((i as f32) * 0.08).sin() * 14_000.0) as i16;
        mic_pcm.push(s);
        mic_pcm.push(s);
    }
    let adpcm = encode_stereo_adpcm(&mic_pcm);
    viewer.send_mic_packet(42, 96_000, &adpcm).unwrap();

    let rx_mic = tokio::time::timeout(Duration::from_secs(3), host_peer.recv_mic_packet())
        .await
        .unwrap()
        .expect("host must receive bidirectional mic datagram");
    assert_eq!(rx_mic.kind, qlink_proto::media::MEDIA_MIC_ADPCM);
    assert_eq!(rx_mic.seq, 42);
    let decoded_pcm = decode_stereo_adpcm(&rx_mic.payload).expect("valid ADPCM payload");
    assert_eq!(decoded_pcm.len(), AUDIO_FRAME_SAMPLES * 2);

    // =========================================================================
    // 3. GAMEPAD STATE & RUMBLE FEEDBACK ROUND-TRIP
    // =========================================================================
    viewer
        .send_input(InputEvent {
            event: Some(InputKind::Gamepad(GamepadState {
                slot: 0,
                buttons: 0x1000, // A button
                left_trigger: 200,
                right_trigger: 50,
                left_x: 16_000,
                left_y: -8_000,
                right_x: 0,
                right_y: 0,
            })),
        })
        .await
        .unwrap();

    let got_pad = tokio::time::timeout(Duration::from_secs(3), async {
        while let Some(m) = host_peer.recv_control().await {
            if let Some(ControlPayload::Input(InputEvent {
                event: Some(InputKind::Gamepad(g)),
            })) = m.payload
            {
                return Some(g);
            }
        }
        None
    })
    .await
    .unwrap()
    .expect("host must receive GamepadState");
    assert_eq!(got_pad.buttons, 0x1000);
    assert_eq!(got_pad.left_trigger, 200);

    // Host sends rumble motor feedback back to Viewer
    host_peer
        .send_control(ControlMessage {
            seq: 3,
            ts_ms: 0,
            payload: Some(ControlPayload::Rumble(GamepadRumble {
                slot: 0,
                left_motor: 220,
                right_motor: 90,
            })),
        })
        .await
        .unwrap();
    let got_rumble = tokio::time::timeout(Duration::from_secs(3), viewer.recv_control())
        .await
        .unwrap()
        .unwrap();
    match got_rumble.payload {
        Some(ControlPayload::Rumble(r)) => {
            assert_eq!((r.slot, r.left_motor, r.right_motor), (0, 220, 90));
        }
        other => panic!("expected GamepadRumble, got {other:?}"),
    }

    // =========================================================================
    // 4. WAKE-ON-LAN MAGIC PACKET RELAYED VIA `HostCommand::SendWol`
    // =========================================================================
    let wol_sink = UdpSocket::bind("127.0.0.1:0").await.unwrap();
    let wol_port = wol_sink.local_addr().unwrap().port();

    viewer
        .send_control(ControlPayload::HostCommand(HostCommand {
            action: HostActionKind::SendWol as i32,
            enabled: true,
            arg: format!("AA:BB:CC:DD:EE:FF@127.0.0.1:{wol_port}"),
        }))
        .await
        .unwrap();

    let cmd = tokio::time::timeout(Duration::from_secs(3), async {
        while let Some(m) = host_peer.recv_control().await {
            if let Some(ControlPayload::HostCommand(c)) = m.payload {
                return Some(c);
            }
        }
        None
    })
    .await
    .unwrap()
    .unwrap();
    let (mac_str, addr_str) = cmd.arg.split_once('@').unwrap();
    send_magic_packet(mac_str, Some(addr_str.parse().unwrap())).unwrap();

    let mut magic_buf = [0u8; 128];
    let (n, _) = tokio::time::timeout(Duration::from_secs(3), wol_sink.recv_from(&mut magic_buf))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(n, 102);
    assert_eq!(&magic_buf[0..6], &[0xFF; 6]);
    assert_eq!(&magic_buf[6..12], &[0xAA, 0xBB, 0xCC, 0xDD, 0xEE, 0xFF]);

    viewer.close();
    host_peer.close();
    host_agent.abort();
}
