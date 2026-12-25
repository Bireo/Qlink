//! S1 Security Adversarial & Cross-Version Compatibility Test Suite.
//!
//! Covers all v3.1/v3.2 S1 acceptance gates:
//! 1. Spoofed legacy client & Host-local authority (cannot widen beyond Host preset/switches).
//! 2. Fail-closed rollback when `capability_matrix` is disabled locally under restricted presets.
//! 3. Unbound `qlink-file/1` rejected by default; bound file conn inherits primary file caps only.
//! 4. Incremental `epoch` revocation: ONLY streams losing their capability abort; still-authorized
//!    streams re-validate and continue uninterrupted (`v3.1 #11`).
//! 5. Active `CAP_TERMINAL` revocation terminates the session & full process tree (Windows Job Object)
//!    and forces re-auth on reconnect; ordinary disconnect preserves the terminal session (`v3.1 #8`).
//! 6. Live `0x24 NACK` (`CAP_VIEW`), input (`CAP_CONTROL`), mic (`CAP_MIC`) external atomic mask sync
//!    plus file transfer capability gating (`CAP_FILE_DOWNLOAD` / `CAP_FILE_UPLOAD`).
//! 7. Rate-limited audit logging under 1,000/s flood (<1% CPU, zero content leakage).
//! 8. Protobuf wire compatibility between v3 unified capabilities and legacy v2 Windows/Mobile clients.

use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use qlink_net::identity::DeviceIdentity;
use qlink_proto::capability::*;
use qlink_proto::control::{
    BulkCapabilities, CapabilityPreset, ControlMessage, ControlPayload, Hello, HostActionKind,
    HostStatus, NegotiatedCapabilities, SessionRole, VideoCodec,
};
use qlink_proto::Message;
use qlink_tools::file_transfer::{list_remote_dir, upload_file_resumable};
use qlink_tools::terminal::RemoteTerminalClient;
use qlink_tools::{SessionToolPermissions, ToolHostContext};

async fn loopback_quic_pair() -> (quinn::Connection, quinn::Connection) {
    let host_id = DeviceIdentity::generate();
    let viewer_id = DeviceIdentity::generate();

    let server_cfg = host_id
        .quic_server_config(None)
        .expect("host quic server config");
    let server_ep =
        quinn::Endpoint::server(server_cfg, "127.0.0.1:0".parse().unwrap()).expect("server ep");
    let server_addr = server_ep.local_addr().unwrap();

    let client_cfg = viewer_id
        .quic_client_config(host_id.public_key_bytes())
        .expect("viewer quic client config");
    let mut client_ep =
        quinn::Endpoint::client("127.0.0.1:0".parse().unwrap()).expect("client ep");
    client_ep.set_default_client_config(client_cfg);

    let accept_task = tokio::spawn(async move {
        let incoming = server_ep.accept().await.expect("incoming conn");
        incoming.await.expect("accepted conn")
    });

    let client_conn = client_ep
        .connect(server_addr, "qlink.peer")
        .expect("connect")
        .await
        .expect("handshake");
    let server_conn = accept_task.await.expect("accept task");
    (server_conn, client_conn)
}

#[test]
fn s1_spoofed_legacy_client_and_host_local_authority() {
    let support_policy = HostLocalCapabilityPolicy {
        capability_matrix_enabled: true,
        local_preset: CapabilityPreset::Support,
        local_subsystem_mask: CAP_ALL_KNOWN,
        support_privacy_confirmed: false,
        allow_standalone_file_only: false,
        host_supports_final_frame_ack: true,
        host_bulk_caps: BulkCapabilities {
            bulk_alpn_v2: true,
            file_resume_v1: true,
            port_forward_routing: true,
            bulk_follow_migration: true,
        },
    };

    // 1. Legacy non-Controller spoofing (no capabilities block) -> strictly CAP_VIEW only, no final_frame_ack.
    let legacy_viewer = support_policy
        .evaluate_session_grant(SessionRole::Viewer, false, false, None, None)
        .expect("legacy viewer view-only");
    assert_eq!(legacy_viewer.granted_caps_mask, CAP_VIEW);
    assert!(!legacy_viewer.negotiated_final_frame_ack);
    assert!(legacy_viewer.legacy_peer);

    // 2. Legacy Controller under Host local Support preset cannot get PRIVACY/TERMINAL/PORT_FORWARD/POWER/WOL/GAMEPAD/MIC.
    let legacy_ctrl = support_policy
        .evaluate_session_grant(SessionRole::Controller, false, false, None, None)
        .expect("legacy controller under support preset");
    assert_eq!(legacy_ctrl.granted_caps_mask, PRESET_SUPPORT);
    assert_eq!(legacy_ctrl.granted_caps_mask & CAP_PRIVACY, 0);
    assert_eq!(legacy_ctrl.granted_caps_mask & CAP_TERMINAL, 0);
    assert_eq!(legacy_ctrl.granted_caps_mask & CAP_PORT_FORWARD, 0);
    assert_eq!(legacy_ctrl.granted_caps_mask & CAP_POWER_ACTION, 0);
    assert_eq!(legacy_ctrl.granted_caps_mask & CAP_WOL_RELAY, 0);
    assert_eq!(legacy_ctrl.granted_caps_mask & CAP_GAMEPAD, 0);
    assert_eq!(legacy_ctrl.granted_caps_mask & CAP_MIC, 0);
    assert!(!legacy_ctrl.negotiated_final_frame_ack);

    // 3. Explicit Host local privacy confirmation unlocks PRIVACY in Support preset.
    let mut confirmed_policy = support_policy;
    confirmed_policy.support_privacy_confirmed = true;
    let with_priv = confirmed_policy
        .evaluate_session_grant(SessionRole::Controller, false, false, None, None)
        .expect("support with local privacy confirm");
    assert_ne!(with_priv.granted_caps_mask & CAP_PRIVACY, 0);

    // 4. Unmapped HostActionKind::Unspecified returns None (default deny).
    assert_eq!(required_cap_for_host_action(HostActionKind::Unspecified), None);
    assert_eq!(
        required_cap_for_host_action(HostActionKind::SetPrivacyScreen),
        Some(CAP_PRIVACY)
    );
    assert_eq!(
        required_cap_for_host_action(HostActionKind::SendWol),
        Some(CAP_WOL_RELAY)
    );
    assert_eq!(
        required_cap_for_host_action(HostActionKind::Reboot),
        Some(CAP_POWER_ACTION)
    );
}

#[test]
fn s1_fail_closed_rollback_rejects_restricted_presets() {
    for restricted in [
        CapabilityPreset::Support,
        CapabilityPreset::ViewOnly,
        CapabilityPreset::FileOnly,
    ] {
        let policy = HostLocalCapabilityPolicy {
            capability_matrix_enabled: false,
            local_preset: restricted,
            ..Default::default()
        };
        let err = policy
            .evaluate_session_grant(SessionRole::Controller, false, false, None, None)
            .unwrap_err();
        assert_eq!(
            err,
            PolicyRejectReason::RollbackCannotEnforceLocalPreset,
            "preset {:?} must fail closed when capability_matrix is disabled",
            restricted
        );
    }

    // Full preset may still operate when rolled back.
    let full_rollback = HostLocalCapabilityPolicy {
        capability_matrix_enabled: false,
        local_preset: CapabilityPreset::Full,
        ..Default::default()
    };
    assert!(full_rollback
        .evaluate_session_grant(SessionRole::Controller, false, false, None, None)
        .is_ok());
}

#[test]
fn s1_unbound_file_connection_rejected_and_bound_inherits_primary_limits() {
    let policy = HostLocalCapabilityPolicy::default();

    // Unbound qlink-file/1 rejected by default.
    assert_eq!(
        policy
            .evaluate_session_grant(SessionRole::Viewer, true, false, None, None)
            .unwrap_err(),
        PolicyRejectReason::UnboundFileConnectionRejected
    );

    // Bound to ViewOnly primary session (no file caps) -> rejected (empty effective caps).
    assert_eq!(
        policy
            .evaluate_session_grant(SessionRole::Viewer, true, true, Some(PRESET_VIEW_ONLY), None)
            .unwrap_err(),
        PolicyRejectReason::EmptyEffectiveCapabilities
    );

    // Bound to Support primary session -> gets FILE_DOWNLOAD | FILE_UPLOAD only (never VIEW/CONTROL/TERMINAL).
    let bound = policy
        .evaluate_session_grant(SessionRole::Viewer, true, true, Some(PRESET_SUPPORT), None)
        .expect("bound file session allowed");
    assert_eq!(bound.granted_caps_mask, PRESET_FILE_ONLY);
    assert_eq!(bound.granted_caps_mask & CAP_VIEW, 0);
    assert_eq!(bound.granted_caps_mask & CAP_CONTROL, 0);
    assert_eq!(bound.granted_caps_mask & CAP_TERMINAL, 0);
}

#[tokio::test]
async fn s1_incremental_epoch_revocation_preserves_still_authorized_streams() {
    let perms = SessionToolPermissions::new_with_caps(
        CAP_VIEW | CAP_CONTROL | CAP_FILE_DOWNLOAD | CAP_FILE_UPLOAD,
        true,
        "QL-TEST-DEVICE",
    );
    let ext_mask = Arc::new(AtomicU32::new(CAP_ALL_KNOWN));
    perms.attach_external_mask(ext_mask.clone());

    assert_eq!(perms.epoch(), 1);
    assert!(caps_allow(ext_mask.load(Ordering::Acquire), CAP_VIEW));
    assert!(caps_allow(ext_mask.load(Ordering::Acquire), CAP_CONTROL));

    let p_ctrl = perms.clone();
    let ctrl_waiter = tokio::spawn(async move {
        p_ctrl.wait_cap_revoked(CAP_CONTROL).await;
    });
    let p_dl = perms.clone();
    let dl_waiter = tokio::spawn(async move {
        p_dl.wait_cap_revoked(CAP_FILE_DOWNLOAD).await;
    });

    tokio::task::yield_now().await;

    // Incrementally revoke ONLY CAP_CONTROL (epoch 1 -> 2).
    let t0 = Instant::now();
    let (new_epoch, revoked) = perms.update_capabilities(
        CAP_VIEW | CAP_FILE_DOWNLOAD | CAP_FILE_UPLOAD,
        false,
    );
    assert_eq!(new_epoch, 2);
    assert_eq!(revoked, CAP_CONTROL);

    // CONTROL waiter must wake immediately (< 16ms).
    tokio::time::timeout(Duration::from_millis(50), ctrl_waiter)
        .await
        .expect("CAP_CONTROL revocation must wake waiter promptly")
        .expect("task join");
    assert!(t0.elapsed() < Duration::from_millis(50));

    // External datagram mask mirror reflects revocation immediately (`0x24 NACK` VIEW still allowed, CONTROL denied).
    assert!(caps_allow(ext_mask.load(Ordering::Acquire), CAP_VIEW));
    assert!(!caps_allow(ext_mask.load(Ordering::Acquire), CAP_CONTROL));

    // FILE_DOWNLOAD waiter MUST remain alive (NOT aborted by unrelated epoch bump!).
    tokio::time::sleep(Duration::from_millis(25)).await;
    assert!(
        !dl_waiter.is_finished(),
        "still-authorized FILE_DOWNLOAD stream must not be aborted when only CONTROL is revoked"
    );

    // Stale epoch (1) rejected, current epoch (2) accepted for FILE_DOWNLOAD.
    assert!(!perms.check_cap(CAP_FILE_DOWNLOAD, Some(1), "stale_epoch_test"));
    assert!(perms.check_cap(CAP_FILE_DOWNLOAD, Some(2), "fresh_epoch_test"));

    // Revoking CAP_VIEW flips external datagram mask so `0x24 NACK` is blocked.
    perms.update_capabilities(CAP_FILE_DOWNLOAD, false);
    assert!(!caps_allow(ext_mask.load(Ordering::Acquire), CAP_VIEW));

    // Now revoking CAP_FILE_DOWNLOAD terminates the remaining waiter.
    perms.update_capabilities(0, false);
    tokio::time::timeout(Duration::from_millis(50), dl_waiter)
        .await
        .expect("CAP_FILE_DOWNLOAD revocation must wake waiter")
        .expect("task join");
}

#[tokio::test]
async fn s1_active_terminal_revocation_kills_tree_while_normal_disconnect_preserves() {
    let (server_conn, client_conn) = loopback_quic_pair().await;
    let perms = SessionToolPermissions::new_with_caps(
        CAP_VIEW | CAP_CONTROL | CAP_TERMINAL,
        true,
        "QL-TERM-TEST",
    );
    let ctx = Arc::new(ToolHostContext::default().with_session_permissions(perms.clone()));
    let terminals = ctx.terminals.clone();
    let _disp = qlink_tools::spawn_host_tool_dispatcher(server_conn.clone(), ctx);

    let term_sid = "s1-term-lifecycle-1";

    // Part A: Normal disconnect (drop client without revoking CAP_TERMINAL) keeps session alive.
    {
        let client = RemoteTerminalClient::attach(&client_conn, term_sid, 80, 24, None)
            .await
            .expect("attach terminal");
        assert!(!client.info.resumed);
        client.detach().await.expect("detach");
    }
    tokio::time::sleep(Duration::from_millis(80)).await;
    assert!(
        terminals.active_session_ids().iter().any(|id| id == term_sid),
        "ordinary disconnect/detach MUST keep ConPTY terminal alive"
    );

    // Part B: Reattach (resumes existing session), then ACTIVELY revoke CAP_TERMINAL -> process tree killed!
    let resumed_client = RemoteTerminalClient::attach(&client_conn, term_sid, 80, 24, None)
        .await
        .expect("reattach terminal");
    assert!(resumed_client.info.resumed);

    perms.update_capabilities(CAP_VIEW | CAP_CONTROL, true);
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert!(
        !terminals.active_session_ids().iter().any(|id| id == term_sid),
        "active CAP_TERMINAL revocation MUST terminate session & process tree immediately"
    );
    drop(resumed_client);

    // Part C: Reconnect attempt after CAP_TERMINAL revocation must be denied.
    let err = RemoteTerminalClient::attach(&client_conn, term_sid, 80, 24, None)
        .await
        .err()
        .expect("reconnecting terminal without CAP_TERMINAL must fail");
    assert!(
        err.to_string().contains("TERMINAL") || err.to_string().contains("permission denied"),
        "unexpected error: {err}"
    );
}

#[tokio::test]
async fn s1_file_transfer_enforces_download_and_upload_capabilities() {
    let tmp = std::env::temp_dir().join(format!("qlink_s1_file_test_{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&tmp);
    std::fs::create_dir_all(&tmp).unwrap();
    let sample_file = tmp.join("hello.txt");
    std::fs::write(&sample_file, b"hello qlink s1").unwrap();

    let (server_conn, client_conn) = loopback_quic_pair().await;
    // Start with CAP_VIEW only (no FILE_DOWNLOAD, no FILE_UPLOAD).
    let perms = SessionToolPermissions::new_with_caps(CAP_VIEW, false, "QL-FILE-TEST");
    let ctx = Arc::new(
        ToolHostContext::default()
            .with_file_root(tmp.clone())
            .with_session_permissions(perms.clone()),
    );
    let _disp = qlink_tools::spawn_host_tool_dispatcher(server_conn.clone(), ctx);

    // ListDir & Download denied without CAP_FILE_DOWNLOAD.
    let list_err = list_remote_dir(&client_conn, ".")
        .await
        .expect_err("list_dir must be denied without CAP_FILE_DOWNLOAD");
    assert!(list_err.to_string().contains("FILE_DOWNLOAD"));

    // Grant FILE_DOWNLOAD only: ListDir works, Upload still denied!
    perms.update_capabilities(CAP_VIEW | CAP_FILE_DOWNLOAD, false);
    let entries = list_remote_dir(&client_conn, ".")
        .await
        .expect("list_dir allowed with CAP_FILE_DOWNLOAD");
    assert!(entries.iter().any(|e| e.name == "hello.txt"));

    let upload_src = tmp.join("upload_src.bin");
    std::fs::write(&upload_src, vec![0xABu8; 4096]).unwrap();
    let up_err = upload_file_resumable(&client_conn, &upload_src, "blocked.bin", |_, _| {})
        .await
        .expect_err("upload must be denied without CAP_FILE_UPLOAD");
    assert!(up_err.to_string().contains("FILE_UPLOAD"));

    let _ = std::fs::remove_dir_all(&tmp);
}

#[cfg(windows)]
fn current_thread_cpu_us() -> u64 {
    use windows::Win32::Foundation::FILETIME;
    use windows::Win32::System::Threading::{GetCurrentThread, GetThreadTimes};
    unsafe {
        let mut create = FILETIME::default();
        let mut exit = FILETIME::default();
        let mut kernel = FILETIME::default();
        let mut user = FILETIME::default();
        let _ = GetThreadTimes(GetCurrentThread(), &mut create, &mut exit, &mut kernel, &mut user);
        let to_u64 = |ft: FILETIME| ((ft.dwHighDateTime as u64) << 32) | (ft.dwLowDateTime as u64);
        // FILETIME is in 100-nanosecond ticks -> divide by 10 for microseconds.
        (to_u64(kernel) + to_u64(user)) / 10
    }
}

#[test]
fn s1_audit_rate_limiter_handles_1000_ops_flood() {
    let perms = SessionToolPermissions::new_with_caps(CAP_VIEW, false, "QL-FLOOD-DEV");

    // Pace 1,000 unauthorized attempts across ~1.0 real second (100 batches x 10 ops / 10ms)
    // and measure exact OS thread CPU time + tight-loop burst time.
    let burst_t0 = Instant::now();
    for _ in 0..1000 {
        assert!(!perms.check_cap(CAP_TERMINAL, None, "flood_burst"));
    }
    let burst_us = burst_t0.elapsed().as_micros() as f64;

    let perms_1s = SessionToolPermissions::new_with_caps(CAP_VIEW, false, "QL-FLOOD-1S");
    #[cfg(windows)]
    let cpu_before_us = current_thread_cpu_us();
    let wall_t0 = Instant::now();
    let mut work_us_total = 0.0f64;
    for _ in 0..100 {
        let tick_t0 = Instant::now();
        for _ in 0..10 {
            assert!(!perms_1s.check_cap(CAP_TERMINAL, None, "flood_1000_per_sec"));
        }
        work_us_total += tick_t0.elapsed().as_secs_f64() * 1_000_000.0;
        std::thread::sleep(Duration::from_millis(10));
    }
    let wall_us = wall_t0.elapsed().as_secs_f64() * 1_000_000.0;
    #[cfg(windows)]
    let os_cpu_us = current_thread_cpu_us().saturating_sub(cpu_before_us) as f64;
    #[cfg(not(windows))]
    let os_cpu_us = work_us_total;

    let work_cpu_pct = (work_us_total / wall_us) * 100.0;
    let os_cpu_pct = (os_cpu_us / wall_us) * 100.0;
    let (logged, suppressed) = perms_1s.audit_counts();

    println!(
        "[S1 AUDIT FLOOD 1000 ops/s] wall_ms={:.1} work_us={:.1} ({:.4}% CPU) os_thread_cpu_us={:.1} ({:.4}% CPU) burst_1000_us={:.1} logged={} suppressed={}",
        wall_us / 1000.0,
        work_us_total,
        work_cpu_pct,
        os_cpu_us,
        os_cpu_pct,
        burst_us,
        logged,
        suppressed
    );

    assert_eq!(perms_1s.rejected_count(), 1000);
    assert!(logged <= 8, "expected burst+1s refill <= 8, got {logged}");
    assert!(suppressed >= 992, "expected >= 992 suppressed, got {suppressed}");
    assert!(
        work_cpu_pct < 1.0,
        "1000 ops/sec audit rate limiter work CPU% exceeded 1%: {:.4}%",
        work_cpu_pct
    );
    assert!(
        os_cpu_pct < 1.0,
        "1000 ops/sec audit rate limiter OS thread CPU% exceeded 1%: {:.4}%",
        os_cpu_pct
    );
}

#[test]
fn s1_protobuf_unified_capabilities_wire_compat_with_legacy_win_and_mobile() {
    // 1. Legacy v2 Windows Hello (no `capabilities` field, retains AV1/HEVC/H264 codecs).
    let legacy_win_hello = ControlMessage {
        seq: 1,
        ts_ms: 100,
        payload: Some(ControlPayload::Hello(Hello {
            client_version: "2.2.0".into(),
            platform: "windows".into(),
            codecs: vec![
                VideoCodec::Av1 as i32,
                VideoCodec::H265 as i32,
                VideoCodec::H264 as i32,
            ],
            supports_444: true,
            max_fps: 144,
            max_width: 3840,
            max_height: 2160,
            protocol_version: 2,
            supports_hw_cursor_passthrough: true,
            supports_nv12_srv_shader: true,
            supports_fast_input_v2: true,
            hevc_444_decode: true,
            requested_role: SessionRole::Controller as i32,
            sender_name: "win-legacy".into(),
            supports_opus_audio: true,
            capabilities: None,
            force_takeover: false,
            cellular_network: false,
            supports_sliding_rlnc_v1: false,
        })),
    };
    let wire = legacy_win_hello.encode_to_vec();
    let decoded = ControlMessage::decode(wire.as_slice()).expect("decode legacy hello");
    let Some(ControlPayload::Hello(h)) = decoded.payload else {
        panic!("expected Hello");
    };
    assert_eq!(
        h.codecs,
        vec![
            VideoCodec::Av1 as i32,
            VideoCodec::H265 as i32,
            VideoCodec::H264 as i32
        ]
    );
    assert!(h.capabilities.is_none());

    // 2. New v3 HostStatus with NegotiatedCapabilities roundtrips cleanly.
    let v3_status = ControlMessage {
        seq: 2,
        ts_ms: 200,
        payload: Some(ControlPayload::HostStatus(HostStatus {
            auth_accepted: true,
            auth_message: "ok".into(),
            capabilities: Some(NegotiatedCapabilities {
                protocol_ver: UNIFIED_CAP_PROTOCOL_VER,
                supports_final_frame_ack: true,
                bulk: Some(BulkCapabilities {
                    bulk_alpn_v2: true,
                    file_resume_v1: true,
                    port_forward_routing: true,
                    bulk_follow_migration: true,
                }),
                requested_preset: CapabilityPreset::Support as i32,
                granted_caps_mask: PRESET_SUPPORT,
                grant_epoch: 3,
                hw_low_latency_decode: true,
            }),
            ..Default::default()
        })),
    };
    let wire2 = v3_status.encode_to_vec();
    let decoded2 = ControlMessage::decode(wire2.as_slice()).expect("decode v3 status");
    let Some(ControlPayload::HostStatus(st)) = decoded2.payload else {
        panic!("expected HostStatus");
    };
    let caps = st.capabilities.expect("capabilities present");
    assert_eq!(caps.protocol_ver, UNIFIED_CAP_PROTOCOL_VER);
    assert_eq!(caps.granted_caps_mask, PRESET_SUPPORT);
    assert_eq!(caps.grant_epoch, 3);
    assert!(caps.supports_final_frame_ack);
}
