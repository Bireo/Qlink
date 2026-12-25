//! Phase C (Node C2) End-to-End RLNC (`0x12`) & `Hello.supports_sliding_rlnc_v1` Gate Suite.
//!
//! Validates:
//! 1. `Hello.supports_sliding_rlnc_v1` Protobuf backward compatibility & `0x11` fallback (`CAP_ALL_KNOWN` unchanged).
//! 2. Real `HostVideoSender` -> `quinn` QUIC -> `FecDecoder` small P-frame (`k=1..4`) wire redundancy in `8.0%–12.0%`.
//! 3. Real `HostVideoSender` -> `quinn` QUIC -> `FecDecoder` under 5% loss + Markov burst (`>= 99.0%` recovery, `broken_chain <= 1`).
//! 4. Real `HostVideoSender` -> `quinn` QUIC -> `FecDecoder` under 10% loss + 15% reorder + `RTT >= 75ms` `0x24` LTR-NACK 1-RTT roundtrip to `HostPeer`.
//! 5. Real-time `QLINK_FEC_MODE=rs_block` Kill-Switch switching without `OnceLock`/`LazyLock`.

use bytes::Bytes;
use prost::Message;
use qlink_core::host::{compute_lan_auth_mac, HostDirectLanListener, HostPeer};
use qlink_core::stream_io::{read_control, write_control};
use qlink_core::viewer::ViewerSession;
use qlink_core::{DeviceIdentity, FrameMeta};
use qlink_media::fec::{FecDecoder, FrameTelemetryV2};
use qlink_net::identity::local_default_ack_profile;
use qlink_net::mux::{bind_mux_socket, normalize_target, MuxHandle};
use qlink_proto::capability::CAP_ALL_KNOWN;
use qlink_proto::control::{
    AuthResponse, ControlMessage, ControlPayload, Hello, SessionRole, VideoCodec,
};
use qlink_proto::media::{FLAG_RLNC_REPAIR, MEDIA_VIDEO_RLNC_V1, MEDIA_VIDEO_SHARD_V2};
use std::net::Ipv4Addr;
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::sync::mpsc;

static C2_ENV_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

struct FecModeEnvGuard(Option<String>);
impl Drop for FecModeEnvGuard {
    fn drop(&mut self) {
        match &self.0 {
            Some(v) => std::env::set_var("QLINK_FEC_MODE", v),
            None => std::env::remove_var("QLINK_FEC_MODE"),
        }
    }
}

struct LtrEnvGuard(Option<String>);
impl Drop for LtrEnvGuard {
    fn drop(&mut self) {
        match &self.0 {
            Some(v) => std::env::set_var("QLINK_DISABLE_LTR", v),
            None => std::env::remove_var("QLINK_DISABLE_LTR"),
        }
    }
}

fn make_hello(supports_sliding_rlnc_v1: bool) -> Hello {
    Hello {
        client_version: "2.2.5-c2-gate".into(),
        platform: "windows".into(),
        codecs: vec![VideoCodec::H264 as i32],
        supports_444: false,
        max_fps: 120,
        max_width: 1920,
        max_height: 1080,
        protocol_version: 2,
        supports_hw_cursor_passthrough: false,
        supports_nv12_srv_shader: false,
        supports_fast_input_v2: true,
        hevc_444_decode: false,
        requested_role: SessionRole::Controller as i32,
        sender_name: "C2GateViewer".into(),
        supports_opus_audio: false,
        capabilities: None,
        force_takeover: false,
        cellular_network: false,
        supports_sliding_rlnc_v1,
    }
}

struct RawLanPeer {
    conn: quinn::Connection,
    _endpoint: quinn::Endpoint,
    _mux: MuxHandle,
    _ctrl_send_task: tokio::task::JoinHandle<()>,
    _ctrl_recv_task: tokio::task::JoinHandle<()>,
    ctrl_tx: mpsc::Sender<ControlMessage>,
}

impl RawLanPeer {
    async fn send_hello(&self, supports_sliding_rlnc_v1: bool) {
        self.ctrl_tx
            .send(ControlMessage {
                seq: 1,
                ts_ms: 100,
                payload: Some(ControlPayload::Hello(make_hello(supports_sliding_rlnc_v1))),
            })
            .await
            .expect("send Hello");
    }

    async fn recv_n_datagrams(&self, n: usize) -> Vec<Bytes> {
        let mut out = Vec::with_capacity(n);
        for _ in 0..n {
            let pkt = tokio::time::timeout(Duration::from_secs(2), self.conn.read_datagram())
                .await
                .expect("timed out waiting for QUIC video datagram")
                .expect("QUIC connection closed");
            out.push(pkt);
        }
        out
    }
}

async fn setup_direct_lan_raw_pair(
    assist_code: &str,
    supports_sliding_rlnc_v1: bool,
) -> (HostDirectLanListener, HostPeer, RawLanPeer) {
    let host_id = DeviceIdentity::generate();
    let viewer_id = DeviceIdentity::generate();
    let (peer_tx, mut peer_rx) = mpsc::channel(4);
    let listener = HostDirectLanListener::bind(
        host_id,
        0,
        None,
        None,
        Ipv4Addr::LOCALHOST,
        assist_code.to_string(),
        peer_tx,
    )
    .await
    .expect("HostDirectLanListener::bind");
    let target = qlink_net::lan_discovery::parse_direct_lan_target(
        &format!("127.0.0.1:{}", listener.local_quic_addr().port()),
        assist_code,
    )
    .unwrap();

    let (mux_sock, mux_handle, _ch) = bind_mux_socket(0).unwrap();
    let ack_profile = local_default_ack_profile(true);
    let client_cfg = viewer_id
        .quic_client_config_with_mtu_and_profile(None, 1200, ack_profile)
        .unwrap();
    let runtime = quinn::default_runtime().unwrap();
    let mut ep_cfg = quinn::EndpointConfig::default();
    ep_cfg.max_udp_payload_size(1200).unwrap();
    let endpoint =
        quinn::Endpoint::new_with_abstract_socket(ep_cfg, None, Arc::new(mux_sock), runtime)
            .unwrap();
    let remote_norm = normalize_target(mux_handle.local_addr(), target.addr);
    let conn = endpoint
        .connect_with(client_cfg, remote_norm, "qlink.local")
        .unwrap()
        .await
        .unwrap();

    let (mut ctrl_send, mut ctrl_recv) = conn.open_bi().await.unwrap();
    ctrl_send.write_all(&[0x01]).await.unwrap();
    let challenge = read_control(&mut ctrl_recv).await.unwrap().unwrap();
    let nonce = match challenge.payload {
        Some(ControlPayload::AuthChallenge(ch)) => ch.nonce,
        _ => panic!("expected AuthChallenge"),
    };
    let mac = compute_lan_auth_mac(assist_code, &nonce);
    write_control(
        &mut ctrl_send,
        &ControlMessage {
            seq: 0,
            ts_ms: 1,
            payload: Some(ControlPayload::AuthResponse(AuthResponse {
                proof_hex: hex::encode(mac),
            })),
        },
    )
    .await
    .unwrap();

    let (ctrl_tx, mut ctrl_rx) = mpsc::channel::<ControlMessage>(64);
    let send_task = tokio::spawn(async move {
        while let Some(msg) = ctrl_rx.recv().await {
            if write_control(&mut ctrl_send, &msg).await.is_err() {
                break;
            }
        }
    });
    let recv_task = tokio::spawn(async move {
        while let Ok(Some(_)) = read_control(&mut ctrl_recv).await {}
    });

    let host_peer = tokio::time::timeout(Duration::from_secs(3), peer_rx.recv())
        .await
        .unwrap()
        .expect("HostPeer accepted");

    let raw_peer = RawLanPeer {
        conn,
        _endpoint: endpoint,
        _mux: mux_handle,
        _ctrl_send_task: send_task,
        _ctrl_recv_task: recv_task,
        ctrl_tx,
    };
    raw_peer.send_hello(supports_sliding_rlnc_v1).await;

    // Wait briefly for HostPeer control reader to process Hello
    for _ in 0..40 {
        if host_peer.is_sliding_rlnc_enabled() == supports_sliding_rlnc_v1 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }

    (listener, host_peer, raw_peer)
}

#[tokio::test]
async fn c2_hello_supports_sliding_rlnc_v1_protobuf_compat_and_fallback() {
    let _env_lock = C2_ENV_LOCK.lock().unwrap();
    let _fec_guard = FecModeEnvGuard(std::env::var("QLINK_FEC_MODE").ok());
    std::env::remove_var("QLINK_FEC_MODE");

    // 1. CAP_ALL_KNOWN remains strictly 16-bit
    assert_eq!(CAP_ALL_KNOWN, 0xFFFF);

    // 2. Protobuf wire compatibility: legacy Hello (without tag 19) decodes false; new Hello decodes true
    let legacy_msg = ControlMessage {
        seq: 1,
        ts_ms: 10,
        payload: Some(ControlPayload::Hello(make_hello(false))),
    };
    let rlnc_msg = ControlMessage {
        seq: 2,
        ts_ms: 20,
        payload: Some(ControlPayload::Hello(make_hello(true))),
    };
    let legacy_wire = legacy_msg.encode_to_vec();
    let rlnc_wire = rlnc_msg.encode_to_vec();
    assert!(rlnc_wire.len() > legacy_wire.len());

    let dec_legacy = ControlMessage::decode(legacy_wire.as_slice()).unwrap();
    let dec_rlnc = ControlMessage::decode(rlnc_wire.as_slice()).unwrap();
    match (dec_legacy.payload, dec_rlnc.payload) {
        (Some(ControlPayload::Hello(h0)), Some(ControlPayload::Hello(h1))) => {
            assert!(!h0.supports_sliding_rlnc_v1);
            assert!(h1.supports_sliding_rlnc_v1);
        }
        _ => panic!("expected Hello payloads"),
    }

    // 3. Legacy fallback over real QUIC: supports_sliding_rlnc_v1 = false -> 0x11 packets
    let (l1, hp1, raw1) = setup_direct_lan_raw_pair("C2-COMPAT-11", false).await;
    assert!(!hp1.is_sliding_rlnc_enabled());
    let sender1 = hp1.video_sender();
    let n1 = sender1
        .send_video_frame_v2_paced(
            &vec![0x11u8; 2_000],
            FrameMeta {
                codec: 1,
                display_index: 0,
                frame_id: 1,
                rtp_ts_90k: 1000,
                keyframe: true,
                new_frame: true,
            },
            FrameTelemetryV2 {
                protocol_v2: true,
                ..Default::default()
            },
        )
        .await
        .unwrap();
    let pkts1 = raw1.recv_n_datagrams(n1).await;
    assert!(pkts1.iter().all(|p| p[0] == MEDIA_VIDEO_SHARD_V2));
    drop(raw1);
    drop(hp1);
    drop(l1);

    // 4. Real E2E ViewerSession::connect_direct_lan with Hello { supports_sliding_rlnc_v1: true } -> 0x12
    let host_id = DeviceIdentity::generate();
    let viewer_id = DeviceIdentity::generate();
    let (peer_tx, mut peer_rx) = mpsc::channel(4);
    let assist_code = "C2-E2E-12".to_string();
    let listener = HostDirectLanListener::bind(
        host_id,
        0,
        None,
        None,
        Ipv4Addr::LOCALHOST,
        assist_code.clone(),
        peer_tx,
    )
    .await
    .unwrap();
    let target = qlink_net::lan_discovery::parse_direct_lan_target(
        &format!("127.0.0.1:{}", listener.local_quic_addr().port()),
        &assist_code,
    )
    .unwrap();
    let mut viewer = ViewerSession::connect_direct_lan(&viewer_id, target)
        .await
        .unwrap();
    let host_peer = tokio::time::timeout(Duration::from_secs(3), peer_rx.recv())
        .await
        .unwrap()
        .unwrap();
    viewer
        .send_control(ControlPayload::Hello(make_hello(true)))
        .await
        .unwrap();
    for _ in 0..40 {
        if host_peer.is_sliding_rlnc_enabled() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert!(host_peer.is_sliding_rlnc_enabled());
    let sender = host_peer.video_sender();
    let expected = vec![0x5Au8; 3_200];
    sender
        .send_video_frame_v2_paced(
            &expected,
            FrameMeta {
                codec: 1,
                display_index: 0,
                frame_id: 1,
                rtp_ts_90k: 1000,
                keyframe: true,
                new_frame: true,
            },
            FrameTelemetryV2 {
                protocol_v2: true,
                ..Default::default()
            },
        )
        .await
        .unwrap();
    let rx_frame = tokio::time::timeout(Duration::from_secs(2), viewer.recv_video_frame())
        .await
        .unwrap()
        .expect("ViewerSession must decode 0x12 RLNC frame");
    assert_eq!(rx_frame.data.as_ref(), expected.as_slice());

    drop(viewer);
    drop(host_peer);
    drop(listener);
}

#[tokio::test]
async fn c2_host_video_sender_small_pframes_8_to_12_pct_redundancy() {
    let _env_lock = C2_ENV_LOCK.lock().unwrap();
    let _fec_guard = FecModeEnvGuard(std::env::var("QLINK_FEC_MODE").ok());
    std::env::remove_var("QLINK_FEC_MODE");

    let (listener, host_peer, raw) = setup_direct_lan_raw_pair("C2-PFRAME-10", true).await;
    assert!(host_peer.is_sliding_rlnc_enabled());
    host_peer.set_dynamic_fec_floor(0.10);
    let sender = host_peer.video_sender();

    let mut dec = FecDecoder::new();
    let mut source_pkts = 0usize;
    let mut repair_pkts = 0usize;
    let mut completed_frames = 0usize;

    for fid in 1..=100u32 {
        let len = match fid % 4 {
            1 => 900,
            2 => 1900,
            3 => 2900,
            _ => 3900,
        };
        let frame_data: Vec<u8> = (0..len)
            .map(|i| ((i * 23 + fid as usize) & 0xFF) as u8)
            .collect();
        let sent_n = sender
            .send_video_frame_v2_paced(
                &frame_data,
                FrameMeta {
                    codec: 2,
                    display_index: 0,
                    frame_id: fid,
                    rtp_ts_90k: fid * 750,
                    keyframe: false,
                    new_frame: true,
                },
                FrameTelemetryV2 {
                    protocol_v2: true,
                    ..Default::default()
                },
            )
            .await
            .unwrap();
        assert!(sent_n >= 1);
        let pkts = raw.recv_n_datagrams(sent_n).await;
        let now = Instant::now();
        for p in pkts {
            assert_eq!(p[0], MEDIA_VIDEO_RLNC_V1);
            if (p[2] & FLAG_RLNC_REPAIR) != 0 {
                repair_pkts += 1;
            } else {
                source_pkts += 1;
            }
            let out = dec.push_datagram(p, now);
            for f in out.completed {
                assert_eq!(f.frame_id, fid);
                assert_eq!(f.data.len(), len);
                completed_frames += 1;
            }
        }
    }

    let redundancy = repair_pkts as f64 / source_pkts as f64;
    assert!(
        (0.08..=0.12).contains(&redundancy),
        "HostVideoSender 100 small P-frames redundancy must be in 8.0%-12.0%, got {:.2}% ({repair_pkts}/{source_pkts})",
        redundancy * 100.0
    );
    assert_eq!(completed_frames, 100);

    drop(raw);
    drop(host_peer);
    drop(listener);
}

#[tokio::test]
async fn c2_host_video_sender_5pct_markov_burst_recovers_99pct_and_low_broken_chain() {
    let _env_lock = C2_ENV_LOCK.lock().unwrap();
    let _fec_guard = FecModeEnvGuard(std::env::var("QLINK_FEC_MODE").ok());
    std::env::remove_var("QLINK_FEC_MODE");

    let (listener, host_peer, raw) = setup_direct_lan_raw_pair("C2-MARKOV-5", true).await;
    host_peer.set_dynamic_fec_floor(0.35);
    let sender = host_peer.video_sender();

    let mut dec = FecDecoder::new();
    dec.set_rtt_ms(20.0);

    let mut seed: u64 = 0x51A7_C0DE_9001_CAFE;
    let mut next_u64 = || -> u64 {
        seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1);
        seed
    };
    let mut in_bad_state = false;
    let mut sent_pkts = 0usize;
    let mut dropped_pkts = 0usize;
    let mut completed_frames = 0usize;
    let mut broken_chains = 0usize;
    let mut force_next_kf = false;
    let total_frames = 400u32;
    let sim_origin = Instant::now();

    for fid in 1..=total_frames {
        let keyframe = fid % 25 == 1 || force_next_kf;
        force_next_kf = false;
        let frame_len = if keyframe { 16_000 } else { 4_000 };
        let frame_data: Vec<u8> = (0..frame_len)
            .map(|i| ((i * 19 + fid as usize * 7) & 0xFF) as u8)
            .collect();
        let sent_n = sender
            .send_video_frame_v2_paced(
                &frame_data,
                FrameMeta {
                    codec: 2,
                    display_index: 0,
                    frame_id: fid,
                    rtp_ts_90k: fid * 750,
                    keyframe,
                    new_frame: true,
                },
                FrameTelemetryV2 {
                    protocol_v2: true,
                    ..Default::default()
                },
            )
            .await
            .unwrap();
        assert!(sent_n >= 1);
        let pkts = raw.recv_n_datagrams(sent_n).await;
        let sim_now = sim_origin + Duration::from_millis((fid as u64) * 8);

        for pkt in pkts {
            assert_eq!(pkt[0], MEDIA_VIDEO_RLNC_V1);
            sent_pkts += 1;
            let r = (next_u64() >> 32) % 1000;
            if in_bad_state {
                in_bad_state = (next_u64() >> 32) % 1000 >= 780;
                if r < 850 {
                    dropped_pkts += 1;
                    continue;
                }
            } else {
                in_bad_state = (next_u64() >> 32) % 1000 < 22;
                if r < 20 {
                    dropped_pkts += 1;
                    continue;
                }
            }
            let out = dec.push_datagram(pkt, sim_now);
            if out.need_idr {
                broken_chains += 1;
                force_next_kf = true;
            }
            for f in out.completed {
                completed_frames += 1;
                assert!(!f.data.is_empty());
            }
        }
    }
    let exp = dec.expire(sim_origin + Duration::from_millis((total_frames as u64) * 8 + 150));
    if exp.need_idr {
        broken_chains += 1;
    }
    completed_frames += exp.completed.len();

    let loss_rate = dropped_pkts as f64 / sent_pkts as f64;
    let recovery_rate = completed_frames as f64 / total_frames as f64;
    assert!(
        (0.03..=0.08).contains(&loss_rate),
        "Markov loss sanity check: {loss_rate:.3}"
    );
    assert!(
        recovery_rate >= 0.99,
        "HostVideoSender->FecDecoder 5%+Markov burst recovery must be >= 99.0%, got {:.2}% ({completed_frames}/{total_frames})",
        recovery_rate * 100.0
    );
    assert!(
        broken_chains <= 1,
        "broken_chains must be <= 1, got {broken_chains}"
    );

    drop(raw);
    drop(host_peer);
    drop(listener);
}

#[tokio::test]
async fn c2_host_video_sender_10pct_loss_15pct_reorder_and_ltr_1rtt_roundtrip() {
    let _env_lock = C2_ENV_LOCK.lock().unwrap();
    let _fec_guard = FecModeEnvGuard(std::env::var("QLINK_FEC_MODE").ok());
    let _ltr_guard = LtrEnvGuard(std::env::var("QLINK_DISABLE_LTR").ok());
    std::env::remove_var("QLINK_FEC_MODE");
    std::env::remove_var("QLINK_DISABLE_LTR");

    // Part A: Compare real HostVideoSender (0x12 RLNC) vs 0x11 RS under 10% loss + 15% reorder
    let (l_rlnc, hp_rlnc, raw_rlnc) = setup_direct_lan_raw_pair("C2-10PCT-12", true).await;
    hp_rlnc.set_dynamic_fec_floor(0.25);
    let sender_rlnc = hp_rlnc.video_sender();

    let (l_rs, hp_rs, raw_rs) = setup_direct_lan_raw_pair("C2-10PCT-11", false).await;
    hp_rs.set_dynamic_fec_floor(0.25);
    let sender_rs = hp_rs.video_sender();

    let mut dec_rlnc = FecDecoder::new();
    dec_rlnc.set_rtt_ms(30.0);
    let mut dec_rs = FecDecoder::new();
    dec_rs.set_rtt_ms(30.0);

    let mut seed: u64 = 0xDEAD_BEEF_4242_1234;
    let mut next_u64 = || -> u64 {
        seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1);
        seed
    };

    let sim_origin = Instant::now();
    let total_frames = 300u32;
    let mut rlnc_ok = 0usize;
    let mut rs_ok = 0usize;
    let mut rlnc_force_kf = false;
    let mut rs_force_kf = false;

    for fid in 1..=total_frames {
        let kf_rlnc = fid % 25 == 1 || rlnc_force_kf;
        let kf_rs = fid % 25 == 1 || rs_force_kf;
        rlnc_force_kf = false;
        rs_force_kf = false;

        let d_rlnc = vec![(fid & 0xFF) as u8; if kf_rlnc { 14_000 } else { 4_000 }];
        let d_rs = vec![(fid & 0xFF) as u8; if kf_rs { 14_000 } else { 4_000 }];
        let v2 = FrameTelemetryV2 {
            protocol_v2: true,
            ..Default::default()
        };

        let n_rlnc = sender_rlnc
            .send_video_frame_v2_paced(
                &d_rlnc,
                FrameMeta {
                    codec: 2,
                    display_index: 0,
                    frame_id: fid,
                    rtp_ts_90k: fid * 750,
                    keyframe: kf_rlnc,
                    new_frame: true,
                },
                v2,
            )
            .await
            .unwrap();
        let pkts_rlnc = raw_rlnc.recv_n_datagrams(n_rlnc).await;

        let n_rs = sender_rs
            .send_video_frame_v2_paced(
                &d_rs,
                FrameMeta {
                    codec: 2,
                    display_index: 0,
                    frame_id: fid,
                    rtp_ts_90k: fid * 750,
                    keyframe: kf_rs,
                    new_frame: true,
                },
                v2,
            )
            .await
            .unwrap();
        let pkts_rs = raw_rs.recv_n_datagrams(n_rs).await;

        let apply_channel = |pkts: Vec<Bytes>, rng: &mut dyn FnMut() -> u64| -> Vec<Bytes> {
            let mut kept: Vec<Bytes> = pkts
                .into_iter()
                .filter(|_| (rng() >> 32) % 100 >= 10)
                .collect();
            if kept.len() >= 2 && (rng() >> 32) % 100 < 15 {
                let n = kept.len();
                kept.swap(0, n - 1);
            }
            kept
        };

        let sim_now = sim_origin + Duration::from_millis((fid as u64) * 8);
        for p in apply_channel(pkts_rlnc, &mut next_u64) {
            let out = dec_rlnc.push_datagram(p, sim_now);
            if out.need_idr {
                rlnc_force_kf = true;
            }
            rlnc_ok += out.completed.len();
        }
        for p in apply_channel(pkts_rs, &mut next_u64) {
            let out = dec_rs.push_datagram(p, sim_now);
            if out.need_idr {
                rs_force_kf = true;
            }
            rs_ok += out.completed.len();
        }
    }
    rlnc_ok += dec_rlnc
        .expire(sim_origin + Duration::from_millis((total_frames as u64) * 8 + 150))
        .completed
        .len();
    rs_ok += dec_rs
        .expire(sim_origin + Duration::from_millis((total_frames as u64) * 8 + 150))
        .completed
        .len();

    assert!(
        rlnc_ok > rs_ok && rlnc_ok * 100 >= total_frames as usize * 90,
        "0x12 RLNC ({rlnc_ok}/{total_frames}) must outperform 0x11 RS ({rs_ok}/{total_frames}) under 10% loss + 15% reorder"
    );

    drop(raw_rs);
    drop(hp_rs);
    drop(l_rs);

    // Part B: RTT >= 75ms rank deficiency in 0x12 triggers 0x24 NACK_FLAG_INVALIDATE_LTR -> HostPeer ltr_invalidate_rx
    let mut hp_rlnc = hp_rlnc;
    let mut ltr_rx = hp_rlnc.take_ltr_invalidate_rx();
    let _ = hp_rlnc.take_idr_request();
    hp_rlnc.set_dynamic_fec_floor(0.0);
    let sender_ltr = hp_rlnc.video_sender();

    let mut dec_ltr = FecDecoder::new();
    dec_ltr.set_ltr_enabled(true);
    dec_ltr.set_rtt_ms(95.0);
    let t0 = Instant::now();

    // Frame 1: keyframe delivered intact
    let n1 = sender_ltr
        .send_video_frame_v2_paced(
            &vec![0xAA; 2_500],
            FrameMeta {
                codec: 2,
                display_index: 0,
                frame_id: 1,
                rtp_ts_90k: 1000,
                keyframe: true,
                new_frame: true,
            },
            FrameTelemetryV2::default(),
        )
        .await
        .unwrap();
    for p in raw_rlnc.recv_n_datagrams(n1).await {
        dec_ltr.push_datagram(p, t0);
    }

    // Frame 2: drop tail shard (rank deficient)
    let n2 = sender_ltr
        .send_video_frame_v2_paced(
            &vec![0x22; 2_500],
            FrameMeta {
                codec: 2,
                display_index: 0,
                frame_id: 2,
                rtp_ts_90k: 2000,
                keyframe: false,
                new_frame: true,
            },
            FrameTelemetryV2::default(),
        )
        .await
        .unwrap();
    let p2_pkts = raw_rlnc.recv_n_datagrams(n2).await;
    assert!(p2_pkts.len() >= 2);
    dec_ltr.push_datagram(p2_pkts[0].clone(), t0 + Duration::from_millis(8));

    // Frame 3 arrives past reorder_grace -> FecDecoder emits 0x24 NACK_FLAG_INVALIDATE_LTR
    let n3 = sender_ltr
        .send_video_frame_v2_paced(
            &vec![0x33; 1_200],
            FrameMeta {
                codec: 2,
                display_index: 0,
                frame_id: 3,
                rtp_ts_90k: 3000,
                keyframe: false,
                new_frame: true,
            },
            FrameTelemetryV2::default(),
        )
        .await
        .unwrap();
    let p3_pkts = raw_rlnc.recv_n_datagrams(n3).await;
    let mut ltr_nacks = Vec::new();
    for p in p3_pkts {
        let out = dec_ltr.push_datagram(p, t0 + Duration::from_millis(55));
        assert!(!out.need_idr);
        ltr_nacks.extend(out.nack_requests);
    }
    assert_eq!(ltr_nacks.len(), 1);
    assert!(ltr_nacks[0].is_ltr_invalidate());
    assert_eq!(ltr_nacks[0].frame_id, 2);

    // Send 0x24 LTR-NACK over real QUIC back to HostPeer -> must arrive at ltr_invalidate_rx in 1-RTT
    raw_rlnc
        .conn
        .send_datagram(ltr_nacks[0].encode())
        .unwrap();
    let host_bad_fid = tokio::time::timeout(Duration::from_secs(2), ltr_rx.recv())
        .await
        .unwrap()
        .expect("HostPeer must receive 0x24 LTR invalidation");
    assert_eq!(host_bad_fid, 2);

    // Host sends LTR-recovered Frame 5 after wait_floor -> FecDecoder clears broken_chain without IDR!
    let n5 = sender_ltr
        .send_video_frame_v2_paced(
            &vec![0x55; 1_200],
            FrameMeta {
                codec: 2,
                display_index: 0,
                frame_id: 5,
                rtp_ts_90k: 5000,
                keyframe: false,
                new_frame: true,
            },
            FrameTelemetryV2::default(),
        )
        .await
        .unwrap();
    let mut resumed = Vec::new();
    for p in raw_rlnc.recv_n_datagrams(n5).await {
        let out = dec_ltr.push_datagram(p, t0 + Duration::from_millis(160));
        assert!(!out.need_idr);
        resumed.extend(out.completed);
    }
    assert_eq!(resumed.len(), 1);
    assert_eq!(resumed[0].frame_id, 5);
    assert_eq!(resumed[0].data.as_ref(), vec![0x55; 1_200].as_slice());

    drop(raw_rlnc);
    drop(hp_rlnc);
    drop(l_rlnc);
}

#[tokio::test]
async fn c2_kill_switch_qlink_fec_mode_rs_block_realtime_toggle() {
    let _env_lock = C2_ENV_LOCK.lock().unwrap();
    let _fec_guard = FecModeEnvGuard(std::env::var("QLINK_FEC_MODE").ok());
    std::env::remove_var("QLINK_FEC_MODE");

    let (listener, host_peer, raw) = setup_direct_lan_raw_pair("C2-KILLSWITCH", true).await;
    assert!(host_peer.is_sliding_rlnc_enabled());
    let sender = host_peer.video_sender();
    let mut dec = FecDecoder::new();
    let now = Instant::now();

    // Frame 1: default -> 0x12
    let n1 = sender
        .send_video_frame_v2_paced(
            &vec![0x12u8; 2_200],
            FrameMeta {
                codec: 2,
                display_index: 0,
                frame_id: 1,
                rtp_ts_90k: 1000,
                keyframe: true,
                new_frame: true,
            },
            FrameTelemetryV2::default(),
        )
        .await
        .unwrap();
    let p1 = raw.recv_n_datagrams(n1).await;
    assert!(p1.iter().all(|p| p[0] == MEDIA_VIDEO_RLNC_V1));
    let mut got1 = 0;
    for p in p1 {
        got1 += dec.push_datagram(p, now).completed.len();
    }
    assert_eq!(got1, 1);

    // Toggle QLINK_FEC_MODE=rs_block live on the same session -> must immediately emit 0x11!
    std::env::set_var("QLINK_FEC_MODE", "rs_block");
    assert!(!host_peer.is_sliding_rlnc_enabled());
    let n2 = sender
        .send_video_frame_v2_paced(
            &vec![0x11u8; 2_200],
            FrameMeta {
                codec: 2,
                display_index: 0,
                frame_id: 2,
                rtp_ts_90k: 2000,
                keyframe: false,
                new_frame: true,
            },
            FrameTelemetryV2::default(),
        )
        .await
        .unwrap();
    let p2 = raw.recv_n_datagrams(n2).await;
    assert!(p2.iter().all(|p| p[0] == MEDIA_VIDEO_SHARD_V2));
    let mut got2 = 0;
    for p in p2 {
        got2 += dec
            .push_datagram(p, now + Duration::from_millis(8))
            .completed
            .len();
    }
    assert_eq!(got2, 1);

    // Toggle back to rlnc -> must immediately resume 0x12!
    std::env::set_var("QLINK_FEC_MODE", "rlnc");
    assert!(host_peer.is_sliding_rlnc_enabled());
    let n3 = sender
        .send_video_frame_v2_paced(
            &vec![0x34u8; 2_200],
            FrameMeta {
                codec: 2,
                display_index: 0,
                frame_id: 3,
                rtp_ts_90k: 3000,
                keyframe: false,
                new_frame: true,
            },
            FrameTelemetryV2::default(),
        )
        .await
        .unwrap();
    let p3 = raw.recv_n_datagrams(n3).await;
    assert!(p3.iter().all(|p| p[0] == MEDIA_VIDEO_RLNC_V1));
    let mut got3 = 0;
    for p in p3 {
        got3 += dec
            .push_datagram(p, now + Duration::from_millis(16))
            .completed
            .len();
    }
    assert_eq!(got3, 1);

    drop(raw);
    drop(host_peer);
    drop(listener);
}
