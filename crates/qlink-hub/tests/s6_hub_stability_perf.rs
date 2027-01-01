//! Stage 6 (QLK-047) Isolated Long-Term Stability & Performance Verification:
//! 500 bound devices (each with ~320KB wallpaper + app icons) reconnecting concurrently +
//! concurrent UDP relay traffic while measuring signaling `/health` P50/P95/P99 latency,
//! plus restart persistence verification for account/device/wallpaper/icon integrity.

use qlink_core::DeviceIdentity;
use qlink_hub::accounts::{AccountStore, InstalledAppInfo};
use qlink_hub::security::{RateQuota, SecurityConfig};
use qlink_hub::{start_hub_with_security, HubArgs};
use qlink_net::mux::{MAGIC_RELAY, RELAY_HEADER_LEN};
use qlink_net::signaling::{connect_signaling, SignalClientEvent};
use qlink_proto::signaling::{
    ConnectRequest, ConnectResponse, RegisterHost, SignalBody, SignalEnvelope,
};
use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpStream, UdpSocket};
use tokio::sync::Semaphore;

fn unique_temp_dir(tag: &str) -> PathBuf {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos();
    let dir = std::env::temp_dir().join(format!("qlink_s6_hub_{tag}_{nanos}"));
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

async fn http_health_ms(addr: SocketAddr) -> Option<f64> {
    let t0 = Instant::now();
    let mut sock = TcpStream::connect(addr).await.ok()?;
    let req = "GET /health HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n\r\n";
    sock.write_all(req.as_bytes()).await.ok()?;
    let mut raw = Vec::with_capacity(512);
    sock.read_to_end(&mut raw).await.ok()?;
    let elapsed_ms = t0.elapsed().as_secs_f64() * 1000.0;
    let text = String::from_utf8_lossy(&raw);
    if text.starts_with("HTTP/1.1 200") {
        Some(elapsed_ms)
    } else {
        None
    }
}

fn percentile_f64(sorted: &[f64], p: f64) -> f64 {
    if sorted.is_empty() {
        return 0.0;
    }
    let idx = ((sorted.len() - 1) as f64 * p).round() as usize;
    sorted[idx.min(sorted.len() - 1)]
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn s6_qlk047_500_devices_wallpaper_reconnect_and_udp_relay_health_p99() {
    let measure_only = std::env::var("QLINK_S6_MEASURE_ONLY")
        .ok()
        .is_some_and(|v| v == "1" || v.eq_ignore_ascii_case("true"));
    let reconnect_count: usize = std::env::var("QLINK_S6_RECONNECT_COUNT")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(500);

    let dir = unique_temp_dir("qlk047");
    let store_path = dir.join("accounts.json");

    // 1. Seed 1 account + 1 template bound device via AccountStore, then expand to 500 devices
    //    with realistic ~320KB wallpapers and app icons directly in the legacy accounts.json format
    //    so both pre-fix and post-fix (auto-migration) start from the exact same on-disk dataset!
    let mut identities = Vec::with_capacity(500);
    for _ in 0..500 {
        identities.push(DeviceIdentity::generate());
    }
    let sample_wallpaper = format!("data:image/jpeg;base64,{}", "A".repeat(320_000));
    let sample_icon = format!("data:image/png;base64,{}", "B".repeat(8_000));
    let sample_apps = vec![
        InstalledAppInfo {
            name: "Code".into(),
            target: "C:\\Program Files\\Code\\Code.exe".into(),
            icon: sample_icon.clone(),
        },
        InstalledAppInfo {
            name: "Chrome".into(),
            target: "C:\\Program Files\\Chrome\\chrome.exe".into(),
            icon: sample_icon,
        },
    ];

    let owner_id = {
        let seed_store = AccountStore::open(Some(store_path.clone())).unwrap();
        let (_tok, acc) = seed_store
            .register("s6_owner@qlink.io", "StrongPass!2026", Some("S6Owner"))
            .unwrap();
        seed_store
            .bind_device_full(
                &acc.id,
                &identities[0].device_id,
                "HOST-000",
                "windows",
                Some("Dev-000"),
                Some(true),
                Some("AA:BB:CC:DD:EE:00"),
                Some(&sample_wallpaper),
                None,
                Some(sample_apps.clone()),
            )
            .unwrap();
        acc.id
    };

    // Expand JSON to 500 bound devices in one disk write (~170MB legacy inline accounts.json,
    // explicitly embedding 320KB wallpaper + icons in every device to exercise real legacy migration).
    let raw_seed = std::fs::read_to_string(&store_path).unwrap();
    let mut json_root: serde_json::Value = serde_json::from_str(&raw_seed).unwrap();
    let apps_json = serde_json::to_value(&sample_apps).unwrap();
    let mut template_dev = json_root["devices"][&identities[0].device_id].clone();
    template_dev["wallpaper_b64"] = serde_json::Value::String(sample_wallpaper.clone());
    template_dev["installed_apps"] = apps_json;
    {
        let dev_map = json_root["devices"].as_object_mut().unwrap();
        dev_map.insert(identities[0].device_id.clone(), template_dev.clone());
        for (i, id) in identities.iter().enumerate().skip(1) {
            let mut d = template_dev.clone();
            d["device_id"] = serde_json::Value::String(id.device_id.clone());
            d["short_id"] = serde_json::Value::String(format!("{:09}", 100_000_000 + i));
            d["hostname"] = serde_json::Value::String(format!("HOST-{i:03}"));
            d["alias"] = serde_json::Value::String(format!("Dev-{i:03}"));
            dev_map.insert(id.device_id.clone(), d);
        }
    }
    let _ = std::fs::remove_dir_all(dir.join("device_assets"));
    let seed_bytes = serde_json::to_vec(&json_root).unwrap();
    let seed_file_bytes = seed_bytes.len();
    std::fs::write(&store_path, &seed_bytes).unwrap();
    drop(seed_bytes);
    drop(json_root);

    // 2. Start isolated qlink-hub backed by the 500-device store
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

    let open_t0 = Instant::now();
    let (bound, hub_task) = start_hub_with_security(
        HubArgs {
            ws_bind: "127.0.0.1:0".parse().unwrap(),
            stun_bind: "127.0.0.1:0".parse().unwrap(),
            relay_bind: "127.0.0.1:0".parse().unwrap(),
            public_host: "127.0.0.1".into(),
            relay_max_mbps: 1000,
        },
        Some(store_path.clone()),
        sec,
    )
    .await
    .unwrap();
    let hub_open_ms = open_t0.elapsed().as_secs_f64() * 1000.0;
    let ws_url = format!("ws://{}/ws", bound.ws_addr);

    // Warmup one /health check
    assert!(http_health_ms(bound.ws_addr).await.is_some());

    // 3. Establish 1 real relay grant so UDP relay hot path runs concurrently with reconnect storm
    let host_relay_id = &identities[0];
    let viewer_relay_id = DeviceIdentity::generate();
    let (host_sig_tx, mut host_sig_rx) = connect_signaling(&ws_url).await.unwrap();
    let ts_now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs();
    let host_reg_sig =
        host_relay_id.sign(format!("REGISTER:{}:{ts_now}", host_relay_id.device_id).as_bytes());
    host_sig_tx
        .send(SignalEnvelope::wrap(SignalBody::RegisterHost(RegisterHost {
            device_id: host_relay_id.device_id.clone(),
            public_key: host_relay_id.public_key_bytes().to_vec(),
            hostname: "HOST-000".into(),
            os_name: "windows".into(),
            timestamp_unix: ts_now,
            signature: host_reg_sig.to_vec(),
            protocol_version: qlink_proto::control::QLINK_PROTOCOL_VERSION_V3,
        })))
        .await
        .unwrap();
    // Wait explicitly for RegisterAck before sending ConnectRequest
    let reg_deadline = Instant::now() + Duration::from_secs(3);
    while Instant::now() < reg_deadline {
        if let Ok(Some(SignalClientEvent::Message(env))) =
            tokio::time::timeout(Duration::from_millis(500), host_sig_rx.recv()).await
        {
            if matches!(env.body, Some(SignalBody::RegisterAck(_))) {
                break;
            }
        }
    }

    let (viewer_sig_tx, mut viewer_sig_rx) = connect_signaling(&ws_url).await.unwrap();
    let sess_id = "s6-relay-bench-001".to_string();
    viewer_sig_tx
        .send(SignalEnvelope::wrap(SignalBody::ConnectRequest(
            ConnectRequest {
                session_id: sess_id.clone(),
                target_device_id: host_relay_id.device_id.clone(),
                viewer_device_id: viewer_relay_id.device_id.clone(),
                viewer_public_key: viewer_relay_id.public_key_bytes().to_vec(),
                candidates: vec![],
                force_relay: true,
                same_account: false,
                protocol_version: qlink_proto::control::QLINK_PROTOCOL_VERSION_V3,
                assist_code_hash: String::new(),
                probe_key: vec![],
                relay_assist: false,
                tools_only: false,
                ..Default::default()
            },
        )))
        .await
        .unwrap();

    // Host accepts ConnectRequest so Hub issues RelayGrant in ConnectResponse
    let mut relay_token: Option<[u8; 16]> = None;
    let req_deadline = Instant::now() + Duration::from_secs(3);
    while Instant::now() < req_deadline {
        if let Ok(Some(SignalClientEvent::Message(env))) =
            tokio::time::timeout(Duration::from_millis(500), host_sig_rx.recv()).await
        {
            if let Some(SignalBody::ConnectRequest(req)) = env.body {
                let _ = host_sig_tx
                    .send(SignalEnvelope::wrap(SignalBody::ConnectResponse(
                        ConnectResponse {
                            session_id: req.session_id,
                            accepted: true,
                            error: String::new(),
                            host_public_key: host_relay_id.public_key_bytes().to_vec(),
                            candidates: vec![],
                            relay_grant: None,
                        },
                    )))
                    .await;
                break;
            }
        }
    }
    let deadline = Instant::now() + Duration::from_secs(3);
    while Instant::now() < deadline {
        if let Ok(Some(SignalClientEvent::Message(env))) =
            tokio::time::timeout(Duration::from_millis(500), viewer_sig_rx.recv()).await
        {
            if let Some(SignalBody::ConnectResponse(resp)) = env.body {
                if let Some(g) = resp.relay_grant {
                    if g.session_token.len() == 16 {
                        let mut tok = [0u8; 16];
                        tok.copy_from_slice(&g.session_token);
                        relay_token = Some(tok);
                        break;
                    }
                }
            }
        }
    }

    let stop_bg = Arc::new(AtomicBool::new(false));
    let udp_forwarded = Arc::new(AtomicU64::new(0));

    // 4. Spawn concurrent UDP relay traffic task (hammering `run_relay_server`!)
    let relay_task = if let Some(tok) = relay_token {
        let stop_r = stop_bg.clone();
        let fwd_cnt = udp_forwarded.clone();
        let relay_addr = bound.relay_addr;
        Some(tokio::spawn(async move {
            let sock_a = UdpSocket::bind("127.0.0.1:0").await.unwrap();
            let sock_b = UdpSocket::bind("127.0.0.1:0").await.unwrap();
            let mut reg_pkt = vec![0u8; RELAY_HEADER_LEN];
            reg_pkt[0] = MAGIC_RELAY;
            reg_pkt[1..RELAY_HEADER_LEN].copy_from_slice(&tok);
            let _ = sock_a.send_to(&reg_pkt, relay_addr).await;
            let _ = sock_b.send_to(&reg_pkt, relay_addr).await;

            let mut data_pkt = vec![0x5Au8; RELAY_HEADER_LEN + 256];
            data_pkt[0] = MAGIC_RELAY;
            data_pkt[1..RELAY_HEADER_LEN].copy_from_slice(&tok);

            let recv_stop = stop_r.clone();
            let recv_cnt = fwd_cnt.clone();
            let recv_task = tokio::spawn(async move {
                let mut buf = [0u8; 2048];
                while !recv_stop.load(Ordering::Relaxed) {
                    match tokio::time::timeout(Duration::from_millis(50), sock_b.recv_from(&mut buf))
                        .await
                    {
                        Ok(Ok((n, _))) if n > RELAY_HEADER_LEN => {
                            recv_cnt.fetch_add(1, Ordering::Relaxed);
                        }
                        _ => {}
                    }
                }
            });

            while !stop_r.load(Ordering::Relaxed) {
                for _ in 0..32 {
                    let _ = sock_a.send_to(&data_pkt, relay_addr).await;
                }
                tokio::time::sleep(Duration::from_millis(2)).await;
            }
            let _ = recv_task.await;
        }))
    } else {
        None
    };

    // 5. Spawn independent OS-thread /health probers so client-side latency measurement is never
    //    masked by hub Tokio worker starvation.
    let stop_health = stop_bg.clone();
    let health_addr = bound.ws_addr;
    let health_thread = std::thread::spawn(move || {
        use std::io::{Read, Write};
        let mut worker_handles = Vec::new();
        for _ in 0..4 {
            let st = stop_health.clone();
            worker_handles.push(std::thread::spawn(move || {
                let mut samples = Vec::with_capacity(512);
                while !st.load(Ordering::Relaxed) {
                    let t0 = Instant::now();
                    if let Ok(mut s) = std::net::TcpStream::connect(health_addr) {
                        let _ = s.set_read_timeout(Some(Duration::from_secs(5)));
                        let req =
                            b"GET /health HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n\r\n";
                        if s.write_all(req).is_ok() {
                            let mut buf = Vec::with_capacity(512);
                            if s.read_to_end(&mut buf).is_ok()
                                && buf.starts_with(b"HTTP/1.1 200")
                            {
                                samples.push(t0.elapsed().as_secs_f64() * 1000.0);
                            }
                        }
                    }
                    std::thread::sleep(Duration::from_millis(5));
                }
                samples
            }));
        }
        let mut all = Vec::new();
        for h in worker_handles {
            if let Ok(mut v) = h.join() {
                all.append(&mut v);
            }
        }
        all
    });

    // 6. Execute 500-device concurrent WS reconnect wave (32 concurrent workers)
    let reconnect_t0 = Instant::now();
    let sem = Arc::new(Semaphore::new(32));
    let mut join_set = Vec::with_capacity(reconnect_count);
    let ok_regs = Arc::new(AtomicU64::new(0));
    for i in 0..reconnect_count {
        let permit = sem.clone().acquire_owned().await.unwrap();
        let id = identities[i % identities.len()].clone();
        let url = ws_url.clone();
        let ok_c = ok_regs.clone();
        join_set.push(tokio::spawn(async move {
            let _p = permit;
            if let Ok((tx, mut rx)) = connect_signaling(&url).await {
                let ts = SystemTime::now()
                    .duration_since(UNIX_EPOCH)
                    .unwrap_or_default()
                    .as_secs();
                let sig = id.sign(format!("REGISTER:{}:{ts}", id.device_id).as_bytes());
                let _ = tx
                    .send(SignalEnvelope::wrap(SignalBody::RegisterHost(RegisterHost {
                        device_id: id.device_id.clone(),
                        public_key: id.public_key_bytes().to_vec(),
                        hostname: format!("HOST-{i:03}-R"),
                        os_name: "windows".into(),
                        timestamp_unix: ts,
                        signature: sig.to_vec(),
                        protocol_version: qlink_proto::control::QLINK_PROTOCOL_VERSION_V3,
                    })))
                    .await;
                if let Ok(Some(SignalClientEvent::Message(env))) =
                    tokio::time::timeout(Duration::from_secs(10), rx.recv()).await
                {
                    if let Some(SignalBody::RegisterAck(ack)) = env.body {
                        if ack.ok {
                            ok_c.fetch_add(1, Ordering::Relaxed);
                        }
                    }
                }
            }
        }));
    }
    for j in join_set {
        let _ = j.await;
    }
    let reconnect_total_ms = reconnect_t0.elapsed().as_secs_f64() * 1000.0;

    // Give /health prober 100ms tail to capture any trailing flush jitter
    tokio::time::sleep(Duration::from_millis(100)).await;
    stop_bg.store(true, Ordering::Relaxed);
    let mut health_samples = health_thread.join().unwrap();
    if let Some(rt) = relay_task {
        let _ = rt.await;
    }
    drop(host_sig_tx);
    drop(viewer_sig_tx);
    hub_task.abort();

    health_samples.sort_by(|a, b| a.total_cmp(b));
    let p50 = percentile_f64(&health_samples, 0.50);
    let p95 = percentile_f64(&health_samples, 0.95);
    let p99 = percentile_f64(&health_samples, 0.99);
    let max_ms = health_samples.last().copied().unwrap_or(0.0);
    let core_file_bytes = std::fs::metadata(&store_path).map(|m| m.len()).unwrap_or(0);
    let reg_ok = ok_regs.load(Ordering::Relaxed);
    let udp_fwd = udp_forwarded.load(Ordering::Relaxed);

    eprintln!(
        "[S6-QLK047] reconnects={reg_ok}/{reconnect_count} total_ms={reconnect_total_ms:.1} \
         hub_open_ms={hub_open_ms:.1} seed_json_bytes={seed_file_bytes} core_json_bytes={core_file_bytes} \
         health_n={} health_p50_ms={p50:.2} health_p95_ms={p95:.2} health_p99_ms={p99:.2} health_max_ms={max_ms:.2} \
         udp_forwarded={udp_fwd}",
        health_samples.len()
    );

    // 7. Verify restart persistence: reopening AccountStore restores all 500 devices + wallpapers + icons!
    let reopened = AccountStore::open(Some(store_path.clone())).unwrap();
    let restored = reopened.devices_for_account(&owner_id);
    assert_eq!(restored.len(), 500, "all 500 devices must survive restart");
    let first = restored
        .iter()
        .find(|d| d.device_id == identities[0].device_id)
        .expect("device 0 present after restart");
    assert_eq!(
        first.wallpaper_b64.len(),
        sample_wallpaper.len(),
        "wallpaper must be restored intact after sidecar split + restart"
    );
    assert_eq!(
        first.installed_apps.len(),
        2,
        "installed_apps must be restored intact"
    );
    assert!(
        first.installed_apps[0].icon.len() > 1000,
        "installed_apps icon must be restored intact"
    );

    let _ = std::fs::remove_dir_all(&dir);

    assert_eq!(
        reg_ok as usize, reconnect_count,
        "all {reconnect_count} device reconnects must succeed"
    );
    assert!(!health_samples.is_empty(), "must collect /health samples");

    if !measure_only {
        assert!(
            p99 < 20.0,
            "QLK-047 Gate failed: /health P99={p99:.2}ms >= 20.0ms under {reconnect_count} wallpaper-device reconnects"
        );
    }
}
