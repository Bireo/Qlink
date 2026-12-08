//! Dec 8 Max-Pressure Regression & Weak-Net Pipeline Stress Suite:
//! Verifies all P0 fixes end-to-end under real QUIC (`CubicConfig`), real `--file-root`
//! alias + `DirList` absolute round-trip multi-size bidirectional file transfer (`32x16KiB` + `8MiB`
//! + 4-lane parallel download + byte-exact BLAKE3), and `NetSqc` + `FecDecoder` + `MicroPacer`
//! high-frequency preset switching under weak-net impairment!

use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::time::{Duration, Instant};

use qlink_media::fec::{encode_frame, plan_shards_adaptive, FecDecoder, FrameMeta};
use qlink_media::pacer::MicroPacer;
use qlink_media::sqc::{NetSqc, SqcRouteKind, TelemetrySampleV2};
use qlink_media::tuning::TuningProfile;
use qlink_net::identity::DeviceIdentity;
use qlink_tools::file_transfer::{
    download_file_parallel, download_file_resumable, handle_host_stream_with_perms,
    list_remote_dir_with_path, upload_file_resumable,
};

/// 1) Verifies QLK-A01 + QLK-A05 + QLK-A15: Real QUIC (`CubicConfig`) end-to-end file transfer
/// against a Tauri-style `--file-root` Host using `"DESKTOP"` / `"DOWNLOADS"` / `"DRIVES"` aliases,
/// `DirList` absolute path round-trip, 32x16KiB small-file burst, 8 MiB upload + 4-lane parallel
/// download with BLAKE3 verification, AND bounded `cwnd_bytes < 16 MiB`!
#[tokio::test]
async fn dec8_p0_quic_cubic_and_file_root_roundtrip_multi_volume_stress() {
    let tmp_root = std::env::temp_dir().join(format!(
        "qlink_dec8_fileroot_{}",
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    let host_root = tmp_root.join("Downloads_中文测试");
    let client_dir = tmp_root.join("client");
    std::fs::create_dir_all(&host_root).unwrap();
    std::fs::create_dir_all(&client_dir).unwrap();

    let srv_id = DeviceIdentity::generate();
    let cli_id = DeviceIdentity::generate();
    let srv_cfg = srv_id.quic_server_config(None).unwrap();
    let cli_cfg = cli_id.quic_client_config(srv_id.public_key_bytes()).unwrap();

    let srv_ep =
        quinn::Endpoint::server(srv_cfg, SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0))
            .unwrap();
    let srv_addr = srv_ep.local_addr().unwrap();
    let mut cli_ep =
        quinn::Endpoint::client(SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0)).unwrap();
    cli_ep.set_default_client_config(cli_cfg);

    let host_root_c = host_root.clone();
    let srv_task = tokio::spawn(async move {
        let conn = srv_ep.accept().await.unwrap().await.unwrap();
        loop {
            match conn.accept_bi().await {
                Ok((send, mut recv)) => {
                    let root_c = host_root_c.clone();
                    tokio::spawn(async move {
                        let mut tag = [0u8; 1];
                        if recv.read_exact(&mut tag).await.is_ok()
                            && tag[0] == qlink_tools::STREAM_FILE_TRANSFER
                        {
                            let _ =
                                handle_host_stream_with_perms(send, recv, Some(&root_c), None).await;
                        }
                    });
                }
                Err(_) => break,
            }
        }
    });

    let conn = cli_ep.connect(srv_addr, "qlink-host").unwrap().await.unwrap();

    // A) Shortcut aliases MUST succeed under `--file-root` (Dec 8 P0 bug gave os error 3!)
    for alias in ["DESKTOP", "DOWNLOADS", "DOCUMENTS", "DRIVES"] {
        let (resolved, _) = list_remote_dir_with_path(&conn, alias)
            .await
            .unwrap_or_else(|e| panic!("alias {alias} failed under --file-root: {e}"));
        assert!(!resolved.is_empty());
    }

    // B) Use the EXACT absolute path returned by `DirList("DOWNLOADS")` for upload/download!
    let (remote_base, _) = list_remote_dir_with_path(&conn, "DOWNLOADS").await.unwrap();
    let sep = if remote_base.ends_with('\\') || remote_base.ends_with('/') {
        ""
    } else {
        "\\"
    };

    // C) 32 x 16 KiB small-file burst
    let small_local = client_dir.join("small_16k.bin");
    std::fs::write(&small_local, vec![0x5Au8; 16 * 1024]).unwrap();
    for i in 0..32u32 {
        let rpath = format!("{remote_base}{sep}burst_{i:02}.bin");
        upload_file_resumable(&conn, &small_local, &rpath, |_, _| {})
            .await
            .unwrap_or_else(|e| {
                panic!("small file #{i} failed via DirList round-trip path {rpath}: {e}")
            });
    }

    // D) 8 MiB bidirectional upload + single-lane & 4-lane parallel download + bit-exact verify
    let payload_8m: Vec<u8> = (0..(8 * 1024 * 1024))
        .map(|i| ((i * 31 + 17) & 0xFF) as u8)
        .collect();
    let up_8m = client_dir.join("up_8m.bin");
    let dn_8m = client_dir.join("dn_8m.bin");
    let dn_8m_par = client_dir.join("dn_8m_par.bin");
    std::fs::write(&up_8m, &payload_8m).unwrap();
    let remote_8m = format!("{remote_base}{sep}stress_8m.bin");

    let up_rep = upload_file_resumable(&conn, &up_8m, &remote_8m, |_, _| {})
        .await
        .unwrap();
    assert_eq!(up_rep.total_size, payload_8m.len() as u64);

    let dn_rep = download_file_resumable(&conn, &remote_8m, &dn_8m, 0, |_, _| {})
        .await
        .unwrap();
    assert_eq!(dn_rep.chunk_blake3_hex, up_rep.chunk_blake3_hex);
    assert_eq!(std::fs::read(&dn_8m).unwrap(), payload_8m);

    let par_rep = download_file_parallel(&conn, &remote_8m, &dn_8m_par, 4, |_, _| {})
        .await
        .unwrap();
    assert_eq!(par_rep.chunk_blake3_hex, up_rep.chunk_blake3_hex);
    assert_eq!(std::fs::read(&dn_8m_par).unwrap(), payload_8m);

    // E) Verify QUIC Cubic `cwnd` stayed bounded (never 45-934 MB!)
    let cwnd = conn.stats().path.cwnd;
    assert!(
        cwnd < 16 * 1024 * 1024,
        "QUIC cwnd must remain bounded under CubicConfig, got {cwnd} bytes"
    );

    conn.close(0u32.into(), b"done");
    srv_task.abort();
    let _ = std::fs::remove_dir_all(&tmp_root);
}

/// 2) Verifies QLK-A03 + QLK-A04 + QLK-A06: High-frequency preset switching under weak-net 180ms RTT
/// and 8% loss preserves SQC congestion ceiling, emits viable congested IDR FEC (>=10%), paces IDRs
/// smoothly at wire rate, and reassembles 100% of IDRs arriving over ~600ms (> old 520ms cap)!
#[test]
fn dec8_p0_weaknet_high_freq_switching_fec_and_pacer_torture() {
    let mut sqc = NetSqc::new(SqcRouteKind::DirectP2p, 12_000, TuningProfile::default());
    let t0 = Instant::now();

    let _ = sqc.on_telemetry(
        TelemetrySampleV2 {
            transport_loss_pct: 8.0,
            fec_unrec_frames: 2,
            local_drop_frames: 0,
            rtt_ms: 180.0,
            actual_bitrate_kbps: 10_000,
            bitrate_ceiling_kbps: 35_000,
        },
        t0 + Duration::from_secs(1),
    );
    let _ = sqc.on_send_pressure(220.0, 3, t0 + Duration::from_secs(2));
    let congested_budget = sqc.current_budget_kbps();

    // 20 rapid manual switches across Smooth(5M) / HD(12M) / UHD(22M) / Original(35M) on congested WAN
    let tiers = [5_000u32, 12_000, 22_000, 35_000];
    for i in 0..20 {
        let target = tiers[i % tiers.len()];
        let eff = sqc.sync_manual_bitrate_respecting_congestion(target, false);
        assert!(
            eff <= congested_budget.saturating_mul(2).max(6_000),
            "switch #{i} to {target}kbps must not blast congested WAN (eff={eff}, budget={congested_budget})"
        );
    }

    // Verify congested IDR FEC & WAN reassembly survival under deterministic ~8% shard drop over 600ms
    let mut dec = FecDecoder::new();
    dec.set_network_conditions(220.0, 45.0);
    let idr_payload = vec![0xA5u8; 55 * 1024]; // ~55 KiB IDR (k ~= 49)
    let (k, m, _shard_len) = plan_shards_adaptive(idr_payload.len(), 0.8, true, true, 0.14, 1128);
    assert!(
        m >= 5 && (m as f64 / k as f64) >= 0.10,
        "congested IDR FEC too thin: k={k}, m={m}"
    );

    let spread = MicroPacer::compute_spread_window_smooth(
        idr_payload.len(),
        congested_budget.min(1_500),
        30,
        true,
        false,
    );
    assert!(
        spread >= Duration::from_millis(200) && spread <= Duration::from_millis(350),
        "bad IDR spread: {spread:?}"
    );

    let shards = encode_frame(
        &idr_payload,
        FrameMeta {
            codec: 2,
            display_index: 0,
            frame_id: 1,
            rtp_ts_90k: 90_000,
            keyframe: true,
            new_frame: true,
        },
        m as f32 / k as f32,
    )
    .unwrap();
    let mut completed = 0usize;
    let arrival_base = Instant::now();
    for (idx, shard) in shards.into_iter().enumerate() {
        if idx % 13 == 2 && idx < 45 {
            continue; // drop 4 shards (~8% loss)
        }
        let ts = arrival_base + Duration::from_millis((idx as u64) * 11);
        let out = dec.push_datagram(shard, ts);
        completed += out.completed.len();
    }
    assert_eq!(
        completed, 1,
        "55KB congested IDR arriving over ~600ms with 8% loss MUST recover!"
    );
}
