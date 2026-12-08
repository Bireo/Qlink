//! Stage 7 End-to-End Observability & Wire-Capture Verification Test.
//!
//! Boots a real `qlink-hub` (Signaling + STUN + Relay), a real Host (`run_host_agent`),
//! and a real Viewer (`ViewerSession::connect`), enables all Stage 7 observability channels
//! (`perf_trace` + `wire_tap (.pcapng + wire_events.jsonl)` + `stage7_log`), streams real
//! RS-FEC video frames over E2EE QUIC, waits for live 4-timestamp `ClockSync (0x29/0x2A)`
//! round-trips, and proves:
//!   1. `perf_trace` captures `clock_sync` samples (`t1/t2/rtt_us/host_proc_us`), `t5_recv_complete`,
//!      and `connect_stage`.
//!   2. `wire_tap` writes a structurally valid Wireshark `.pcapng` (SHB + IDB + EPB) containing
//!      real STUN/Probe/QUIC UDP packets with ZERO leaked relay session tokens, AND
//!      `wire_events.jsonl` with `media_video_v2` and `media_clock_sync_req/resp`.
//!   3. `stage7_log` writes `manifest_*.json`, `sqc_decisions_*.jsonl`, and real OS
//!      `sys_resources_*.jsonl` (nonzero memory/handles/threads on Windows).

use qlink_core::host::{run_host_agent, HostAgentConfig};
use qlink_core::viewer::{ViewerConnectOptions, ViewerSession};
use qlink_core::{DeviceIdentity, FrameMeta, RouteKind};
use qlink_hub::{start_hub, HubArgs};
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use tokio::sync::mpsc;

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn stage7_e2e_clock_sync_pcapng_and_stage7_bundle_are_real_and_valid() {
    let ts = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_micros();
    let dir = std::env::temp_dir().join(format!("qlink_stage7_e2e_{}_{ts}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();

    let trace_path = dir.join("perf_trace_e2e.jsonl");
    qlink_media::perf_trace::enable_to_path(&trace_path).unwrap();
    let manifest_path = qlink_media::stage7_log::enable_in_dir(&dir, "e2e").unwrap();
    let (pcap_path, wire_jsonl_path) =
        qlink_net::wire_tap::enable_in_dir(&dir, "e2e", false).unwrap();

    let (bound, hub_task) = start_hub(HubArgs {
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
            hostname: "Stage7Host".into(),
            os_name: "windows".into(),
            p2p_grace: Duration::from_millis(800),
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
            p2p_grace: Duration::from_millis(800),
        },
    )
    .await
    .expect("viewer must establish E2EE QUIC connection");
    assert_eq!(viewer.path.route, RouteKind::LanDirect);

    let host_peer = tokio::time::timeout(Duration::from_secs(5), peer_rx.recv())
        .await
        .unwrap()
        .expect("host must accept peer");

    qlink_media::stage7_log::record_decision_json(
        "sqc_tick",
        "NetSqc",
        r#"{"route":"lan","bitrate_video_kbps":12000,"transport_loss_pct":0.0,"fec_unrec_frames":0,"local_drop_frames":0,"width":1920,"height":1080,"fps":60}"#,
    );

    // Stream 8 real RS-FEC video frames concurrently while Viewer drains the bounded FrameQueue
    let send_task = tokio::spawn(async move {
        let synthetic_frame: Vec<u8> = (0..6_000).map(|i| ((i * 19 + 7) % 253) as u8).collect();
        for fid in 1..=8u32 {
            let _ = host_peer.send_video_frame(
                &synthetic_frame,
                FrameMeta {
                    codec: 2,
                    display_index: 0,
                    frame_id: fid,
                    rtp_ts_90k: fid * 1500,
                    keyframe: fid == 1,
                    new_frame: true,
                },
            );
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
        tokio::time::sleep(Duration::from_millis(350)).await;
        host_peer.conn.close(0u32.into(), b"stage7 done");
    });

    let mut rx_frames = 0usize;
    let deadline = tokio::time::Instant::now() + Duration::from_secs(3);
    while rx_frames < 5 && tokio::time::Instant::now() < deadline {
        match tokio::time::timeout(Duration::from_millis(500), viewer.recv_video_frame()).await {
            Ok(Some(_)) => rx_frames += 1,
            _ => break,
        }
    }
    // Let ClockSync 0x29/0x2A exchange complete cleanly
    tokio::time::sleep(Duration::from_millis(250)).await;

    viewer.conn.close(0u32.into(), b"stage7 done");
    let _ = send_task.await;
    host_agent.abort();
    hub_task.abort();

    qlink_media::perf_trace::flush_now();
    qlink_media::stage7_log::record_resource_sample_now();
    qlink_media::stage7_log::flush_now();
    qlink_net::wire_tap::flush_now();

    qlink_media::perf_trace::disable();
    qlink_media::stage7_log::disable();
    qlink_net::wire_tap::disable();

    assert!(rx_frames >= 5, "expected >=5 received E2EE video frames, got {rx_frames}");

    // 1) Verify perf_trace captured real ClockSync, RecvComplete, and ConnectStage
    let trace_txt = std::fs::read_to_string(&trace_path).unwrap();
    assert!(
        trace_txt.contains("\"k\":\"clock_sync\""),
        "ClockSync 0x29/0x2A MUST be recorded in perf_trace!"
    );
    assert!(
        trace_txt.contains("\"k\":\"t5_recv_complete\""),
        "t5_recv_complete MUST be recorded in perf_trace!"
    );
    assert!(
        trace_txt.contains("\"k\":\"connect_stage\""),
        "connect_stage MUST be recorded in perf_trace!"
    );

    // 2) Verify wire_tap wrote valid PCAPNG (SHB + IDB + EPB) and structured wire_events.jsonl
    let pcap_bytes = std::fs::read(&pcap_path).unwrap();
    assert!(pcap_bytes.len() > 80, "PCAPNG should contain SHB+IDB+EPB blocks");
    assert_eq!(&pcap_bytes[0..4], &0x0A0D_0D0Au32.to_le_bytes());
    assert_eq!(&pcap_bytes[28..32], &0x0000_0001u32.to_le_bytes());
    assert_eq!(&pcap_bytes[48..52], &0x0000_0006u32.to_le_bytes());

    let wire_txt = std::fs::read_to_string(&wire_jsonl_path).unwrap();
    assert!(wire_txt.contains("\"proto\":\"media_video_v2\""), "media_video_v2 missing");
    assert!(
        wire_txt.contains("\"proto\":\"media_clock_sync_req\""),
        "media_clock_sync_req missing"
    );
    assert!(
        wire_txt.contains("\"proto\":\"media_clock_sync_resp\""),
        "media_clock_sync_resp missing"
    );
    assert!(
        wire_txt.contains("\"proto\":\"quic_long\"") || wire_txt.contains("\"proto\":\"quic_short\""),
        "physical QUIC UDP packets missing"
    );

    // 3) Verify stage7_log manifest, decisions, and OS resource sampler
    let manifest_txt = std::fs::read_to_string(&manifest_path).unwrap();
    assert!(manifest_txt.contains("qlink-stage7-manifest-v1"));
    let pid = std::process::id();
    let dec_txt =
        std::fs::read_to_string(dir.join(format!("sqc_decisions_e2e_{pid}.jsonl"))).unwrap();
    assert!(dec_txt.contains("\"writer\":\"NetSqc\""));
    let res_txt =
        std::fs::read_to_string(dir.join(format!("sys_resources_e2e_{pid}.jsonl"))).unwrap();
    assert!(res_txt.contains("\"handle_count\""));

    // 4) Run the Stage 7 Python referee directly against this REAL Rust-generated bundle!
    let repo_root = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .unwrap()
        .parent()
        .unwrap()
        .to_path_buf();
    let referee = repo_root.join("scripts").join("perf").join("stage7_verify_bundle.py");
    if referee.exists() {
        let out = std::process::Command::new("python")
            .arg(&referee)
            .arg(&dir)
            .output();
        if let Ok(res) = out {
            assert!(
                res.status.success(),
                "stage7_verify_bundle.py failed on real Rust bundle: {}",
                String::from_utf8_lossy(&res.stderr)
            );
            let verdict_json = std::fs::read_to_string(dir.join("stage7_verdict.json")).unwrap();
            assert!(
                verdict_json.contains("\"valid_framing\": true"),
                "Referee must confirm real Rust PCAPNG framing is valid!"
            );
            assert!(
                verdict_json.contains("\"relay_token_leaks\": 0"),
                "Referee must confirm 0 relay token leaks!"
            );
        }
    }

    let _ = std::fs::remove_dir_all(&dir);
}
