//! Red-Team Adversarial Test Suite for Qlink Mobile FFI & Full-Stack Feature Wiring:
//! - RT-1: Null/malformed/oversized C-ABI fuzzing & double-disconnect/destroy safety
//! - RT-2: Live E2E verification of HostStatus (multi-display JSON), Bidirectional Clipboard
//!         (including anti-echo loop suppression), Gamepad Rumble, Mic ADPCM upload,
//!         Extended Telemetry (`telemetry_ex`), Persistent ConPTY Terminal, and QUIC Port Forward!
//! - RT-3: Callback invalidation & rapid reconnect/disconnect race storm (0 UAF / 0 panics)

use qlink_core::host::{run_host_agent, HostAgentConfig};
use qlink_core::DeviceIdentity;
use qlink_hub::{start_hub, HubArgs};
use qlink_mobile_ffi::*;
use qlink_proto::control::{
    ClipboardSync, ControlMessage, ControlPayload, GamepadRumble, HostStatus,
};
use std::ffi::{c_char, c_void, CStr, CString};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::mpsc;

struct RedTeamSink {
    connected: AtomicBool,
    events: Mutex<Vec<serde_json::Value>>,
}

unsafe extern "C" fn rt_on_state(
    ud: *mut c_void,
    code: i32,
    _route: *const c_char,
    _detail: *const c_char,
) {
    let sink = &*(ud as *const RedTeamSink);
    if code == QLINK_STATE_CONNECTED {
        sink.connected.store(true, Ordering::Release);
    }
}

unsafe extern "C" fn rt_on_event_json(ud: *mut c_void, json_ptr: *const c_char) {
    if ud.is_null() || json_ptr.is_null() {
        return;
    }
    let sink = &*(ud as *const RedTeamSink);
    if let Ok(s) = CStr::from_ptr(json_ptr).to_str() {
        if let Ok(v) = serde_json::from_str::<serde_json::Value>(s) {
            sink.events.lock().unwrap().push(v);
        }
    }
}

#[test]
fn rt1_c_abi_null_malformed_and_oversized_fuzz_never_crashes() {
    unsafe {
        // Every API called with NULL client must be a safe no-op or negative error
        qlink_client_set_event_callback(std::ptr::null_mut(), std::ptr::null_mut(), None);
        assert_eq!(qlink_client_device_id(std::ptr::null(), std::ptr::null_mut(), 0), -1);
        qlink_client_send_mouse_abs(std::ptr::null_mut(), f32::NAN, f32::INFINITY);
        qlink_client_send_mouse_rel(std::ptr::null_mut(), i32::MIN, i32::MAX);
        qlink_client_send_mouse_button(std::ptr::null_mut(), 999, true);
        qlink_client_send_mouse_wheel(std::ptr::null_mut(), i32::MAX, i32::MIN);
        qlink_client_send_key(std::ptr::null_mut(), 0xFFFF, 0, true);
        qlink_client_send_text(std::ptr::null_mut(), std::ptr::null());
        qlink_client_send_clipboard(std::ptr::null_mut(), std::ptr::null());
        qlink_client_send_mic_pcm(std::ptr::null_mut(), std::ptr::null(), 0);
        qlink_client_send_host_command(std::ptr::null_mut(), -999, true, std::ptr::null());
        qlink_client_request_idr(std::ptr::null_mut());
        assert!(qlink_client_pty_open(std::ptr::null_mut(), std::ptr::null(), std::ptr::null(), std::ptr::null(), 0, 0, false) < 0);
        assert!(qlink_client_pty_write(std::ptr::null_mut(), std::ptr::null()) < 0);
        assert!(qlink_client_pty_resize(std::ptr::null_mut(), 0, 0) < 0);
        qlink_client_pty_close(std::ptr::null_mut());
        assert!(qlink_client_port_forward_start(std::ptr::null_mut(), std::ptr::null(), std::ptr::null(), 0, std::ptr::null(), 0, false, std::ptr::null_mut(), 0) < 0);
        assert!(qlink_client_port_forward_stop(std::ptr::null_mut(), 0) < 0);
        qlink_client_disconnect(std::ptr::null_mut());
        qlink_client_destroy(std::ptr::null_mut());

        // Valid client receiving adversarial inputs (oversized PCM, empty strings, invalid port, double disconnect)
        let cli = qlink_client_create(std::ptr::null());
        assert!(!cli.is_null());

        let huge_pcm = vec![0i16; 32];
        // Oversized sample_count (> 16384 guard) must be rejected safely without reading past buffer!
        qlink_client_send_mic_pcm(cli, huge_pcm.as_ptr(), 1_000_000);
        qlink_client_send_mic_pcm(cli, std::ptr::null(), 960);

        let empty = CString::new("").unwrap();
        let mut buf = [0 as c_char; 64];
        assert!(qlink_client_port_forward_start(cli, empty.as_ptr(), empty.as_ptr(), 0, empty.as_ptr(), 0, false, buf.as_mut_ptr(), buf.len()) < 0);
        assert!(qlink_client_pty_open(cli, empty.as_ptr(), empty.as_ptr(), empty.as_ptr(), 0, 9999, false) < 0);
        assert!(qlink_client_port_forward_stop(cli, 12345) < 0);

        // Rapid repeated disconnects & callback clearing
        for _ in 0..8 {
            qlink_client_set_event_callback(cli, std::ptr::null_mut(), None);
            qlink_client_disconnect(cli);
        }
        qlink_client_destroy(cli);
    }
}

#[tokio::test]
async fn rt2_full_stack_live_wire_host_status_clipboard_rumble_mic_pty_and_port_forward() {
    let (bound, _hub) = start_hub(HubArgs {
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
    let (peer_tx, mut peer_rx) = mpsc::channel(4);
    let host_task = tokio::spawn(run_host_agent(
        host_id.clone(),
        HostAgentConfig {
            hub_ws_url: hub_ws_url.clone(),
            hostname: "RedTeamHost".into(),
            os_name: "windows".into(),
            p2p_grace: Duration::from_millis(1000),
        },
        peer_tx,
    ));
    tokio::time::sleep(Duration::from_millis(150)).await;

    // Start a real local TCP echo server on Host side to verify real QUIC Port Forward end-to-end
    let echo_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let echo_port = echo_listener.local_addr().unwrap().port();
    let echo_task = tokio::spawn(async move {
        if let Ok((mut sock, _)) = echo_listener.accept().await {
            let mut b = [0u8; 64];
            if let Ok(n) = sock.read(&mut b).await {
                let _ = sock.write_all(&b[..n]).await;
            }
        }
    });

    let sink = Box::new(RedTeamSink {
        connected: AtomicBool::new(false),
        events: Mutex::new(Vec::new()),
    });
    let sink_ptr = &*sink as *const RedTeamSink as *mut c_void;

    let client = unsafe { qlink_client_create(std::ptr::null()) };
    assert!(!client.is_null());

    // Fetch Viewer's device ID to verify anti-echo clipboard filter
    let mut id_buf = [0 as c_char; 64];
    let id_len = unsafe { qlink_client_device_id(client, id_buf.as_mut_ptr(), id_buf.len()) };
    assert!(id_len > 10);
    let viewer_device_id = unsafe { CStr::from_ptr(id_buf.as_ptr()).to_str().unwrap().to_string() };

    unsafe {
        qlink_client_set_event_callback(client, sink_ptr, Some(rt_on_event_json));
        let c_hub = CString::new(hub_ws_url.clone()).unwrap();
        let c_target = CString::new(host_id.device_id.clone()).unwrap();
        let cbs = QlinkCallbacks {
            user_data: sink_ptr,
            on_state: Some(rt_on_state),
            on_video_frame: None,
            on_audio_pcm: None,
            on_telemetry: None,
        };
        assert_eq!(
            qlink_client_connect(client, c_hub.as_ptr(), c_target.as_ptr(), std::ptr::null(), false, cbs),
            0
        );
    }

    let mut host_peer = tokio::time::timeout(Duration::from_secs(8), peer_rx.recv())
        .await
        .expect("host accept timeout")
        .expect("peer channel closed");

    // Attach real Phase 3 ToolHostContext (FileTransfer + Persistent ConPTY + PortForward)
    let tool_ctx = Arc::new(qlink_tools::ToolHostContext::default().with_file_root(std::env::temp_dir()));
    let tool_task = qlink_tools::spawn_host_tool_dispatcher(host_peer.conn.clone(), tool_ctx);

    for _ in 0..50 {
        if sink.connected.load(Ordering::Acquire) {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert!(sink.connected.load(Ordering::Acquire), "Viewer failed to connect");

    // 1. Host sends HostStatus with multi-display JSON + privacy_mode=2
    let displays_json = serde_json::json!([
        {"index":0,"device_name":"DISPLAY1","friendly_name":"主显示器 1","width":2560,"height":1440,"refresh_hz":144,"scale_pct":100,"is_primary":true,"is_virtual":false},
        {"index":1,"device_name":"DISPLAY2","friendly_name":"超级屏 2","width":2556,"height":1179,"refresh_hz":120,"scale_pct":100,"is_primary":false,"is_virtual":true}
    ]).to_string();
    host_peer
        .send_control(ControlMessage {
            seq: 1,
            ts_ms: 0,
            payload: Some(ControlPayload::HostStatus(HostStatus {
                auth_accepted: true,
                auth_message: "ok".into(),
                privacy_screen_active: true,
                host_muted: true,
                gamepad_driver_ready: true,
                displays_json,
                active_display: 1,
                capture_mode: "DXGI".into(),
                codec_name: "H264".into(),
                privacy_mode: 2,
                supports_fast_mouse: true,
                ..Default::default()
            })),
        })
        .await
        .unwrap();

    // 2. Host sends ClipboardSync (real remote) AND an echoed ClipboardSync (same source_id = MUST be suppressed!)
    host_peer
        .send_control(ControlMessage {
            seq: 2,
            ts_ms: 0,
            payload: Some(ControlPayload::Clipboard(ClipboardSync {
                seq: 10,
                text: "QLINK_ECHO_MUST_DROP".into(),
                source_id: viewer_device_id.clone(),
            })),
        })
        .await
        .unwrap();
    host_peer
        .send_control(ControlMessage {
            seq: 3,
            ts_ms: 0,
            payload: Some(ControlPayload::Clipboard(ClipboardSync {
                seq: 11,
                text: "HELLO_FROM_HOST_CLIP".into(),
                source_id: host_id.device_id.clone(),
            })),
        })
        .await
        .unwrap();

    // 3. Host sends GamepadRumble
    host_peer
        .send_control(ControlMessage {
            seq: 4,
            ts_ms: 0,
            payload: Some(ControlPayload::Rumble(GamepadRumble {
                slot: 0,
                left_motor: 200,
                right_motor: 120,
            })),
        })
        .await
        .unwrap();

    // 4. Viewer sends Clipboard, HostCommand (quality + switch display), and Mic PCM!
    let mut mic_rx = host_peer.take_mic_rx();
    unsafe {
        let clip_c = CString::new("CLIP_FROM_MOBILE").unwrap();
        qlink_client_send_clipboard(client, clip_c.as_ptr());

        let q_arg = CString::new("quality:auto=0,fps=90,bitrate=14000,chroma=444").unwrap();
        qlink_client_send_host_command(client, 0, true, q_arg.as_ptr());

        let pcm = vec![1200i16; 960 * 2];
        qlink_client_send_mic_pcm(client, pcm.as_ptr(), pcm.len());
    }

    // Verify Host receives Clipboard + HostCommand + Mic packet
    let mut got_mobile_clip = false;
    let mut got_quality_cmd = false;
    for _ in 0..8 {
        if let Ok(Some(msg)) = tokio::time::timeout(Duration::from_secs(2), host_peer.recv_control()).await {
            match msg.payload {
                Some(ControlPayload::Clipboard(c)) if c.text == "CLIP_FROM_MOBILE" => got_mobile_clip = true,
                Some(ControlPayload::HostCommand(hc)) if hc.arg.contains("bitrate=14000") => got_quality_cmd = true,
                _ => {}
            }
        }
        if got_mobile_clip && got_quality_cmd {
            break;
        }
    }
    assert!(got_mobile_clip, "Host did not receive mobile clipboard");
    assert!(got_quality_cmd, "Host did not receive mobile quality command");

    let mic_pkt = tokio::time::timeout(Duration::from_secs(3), mic_rx.recv())
        .await
        .expect("mic timeout")
        .expect("mic channel closed");
    assert!(!mic_pkt.payload.is_empty(), "Mic ADPCM payload empty");

    // 5. Real QUIC Port Forward over live FFI (blocking FFI call executed on blocking thread pool!)
    let cli_addr = client as usize;
    let hub_clone = hub_ws_url.clone();
    let target_clone = host_id.device_id.clone();
    let bound_local_port = tokio::task::spawn_blocking(move || unsafe {
        let c_hub = CString::new(hub_clone).unwrap();
        let c_target = CString::new(target_clone).unwrap();
        let c_rhost = CString::new("127.0.0.1").unwrap();
        let mut out = [0 as c_char; 256];
        qlink_client_port_forward_start(
            cli_addr as *mut QlinkClient,
            c_hub.as_ptr(),
            c_target.as_ptr(),
            0,
            c_rhost.as_ptr(),
            echo_port,
            false,
            out.as_mut_ptr(),
            out.len(),
        )
    })
    .await
    .unwrap();
    assert!(bound_local_port > 0, "Port forward failed: {bound_local_port}");

    let mut tcp = TcpStream::connect(format!("127.0.0.1:{bound_local_port}")).await.unwrap();
    tcp.write_all(b"QLINK_PF_OK").await.unwrap();
    let mut reply = [0u8; 11];
    tcp.read_exact(&mut reply).await.unwrap();
    assert_eq!(&reply, b"QLINK_PF_OK");
    unsafe {
        assert_eq!(qlink_client_port_forward_stop(client, bound_local_port as u16), 0);
    }

    // 6. Real Persistent ConPTY Terminal over live FFI
    let hub_clone2 = hub_ws_url.clone();
    let target_clone2 = host_id.device_id.clone();
    let pty_rc = tokio::task::spawn_blocking(move || unsafe {
        let c_hub = CString::new(hub_clone2).unwrap();
        let c_target = CString::new(target_clone2).unwrap();
        let c_sid = CString::new("rt-shell").unwrap();
        qlink_client_pty_open(cli_addr as *mut QlinkClient, c_hub.as_ptr(), c_target.as_ptr(), c_sid.as_ptr(), 80, 24, false)
    })
    .await
    .unwrap();
    assert_eq!(pty_rc, 0, "qlink_client_pty_open failed");

    unsafe {
        let cmd = CString::new("echo QLINK_PTY_ALIVE\r\n").unwrap();
        assert_eq!(qlink_client_pty_write(client, cmd.as_ptr()), 0);
        assert_eq!(qlink_client_pty_resize(client, 100, 30), 0);
    }

    // Wait briefly for telemetry_ex (500ms interval) and PTY output to arrive
    tokio::time::sleep(Duration::from_millis(900)).await;

    let events = sink.events.lock().unwrap().clone();
    let has_host_status = events.iter().any(|e| {
        e["type"] == "host_status"
            && e["privacy_mode"] == 2
            && e["displays"].as_array().map(|a| a.len()) == Some(2)
    });
    let has_remote_clip = events
        .iter()
        .any(|e| e["type"] == "clipboard" && e["text"] == "HELLO_FROM_HOST_CLIP");
    let leaked_echo_clip = events
        .iter()
        .any(|e| e["type"] == "clipboard" && e["text"] == "QLINK_ECHO_MUST_DROP");
    let has_rumble = events
        .iter()
        .any(|e| e["type"] == "rumble" && e["large_motor"] == 200 && e["small_motor"] == 120);
    let has_telemetry_ex = events
        .iter()
        .any(|e| e["type"] == "telemetry_ex" && e["codec"] == "H264" && e["capture_mode"] == "DXGI");
    let has_pty_event = events
        .iter()
        .any(|e| e["type"] == "pty_ready" || e["type"] == "pty_output");

    assert!(has_host_status, "Missing host_status with 2 displays in {events:?}");
    assert!(has_remote_clip, "Missing remote clipboard event");
    assert!(!leaked_echo_clip, "Anti-echo clipboard filter failed!");
    assert!(has_rumble, "Missing gamepad rumble event");
    assert!(has_telemetry_ex, "Missing extended telemetry_ex event");
    assert!(has_pty_event, "Missing PTY ready/output event");

    unsafe {
        qlink_client_pty_close(client);
        qlink_client_set_event_callback(client, std::ptr::null_mut(), None);
        qlink_client_disconnect(client);
        qlink_client_destroy(client);
    }
    tool_task.abort();
    echo_task.abort();
    host_task.abort();
}

struct ReentrantDeadlockCtx {
    client: *mut QlinkClient,
    connected: AtomicBool,
    video_frames: std::sync::atomic::AtomicUsize,
}
unsafe impl Send for ReentrantDeadlockCtx {}
unsafe impl Sync for ReentrantDeadlockCtx {}

unsafe extern "C" fn rt4_on_state(
    ud: *mut c_void,
    code: i32,
    _route: *const c_char,
    _detail: *const c_char,
) {
    let ctx = &*(ud as *const ReentrantDeadlockCtx);
    if code == QLINK_STATE_CONNECTED {
        ctx.connected.store(true, Ordering::Release);
        // Re-entrant FFI call from inside on_state callback!
        qlink_client_request_idr(ctx.client);
    }
}

unsafe extern "C" fn rt4_on_video(
    ud: *mut c_void,
    _codec: u8,
    _kf: bool,
    _fid: u32,
    _ts: u32,
    _data: *const u8,
    _len: usize,
) {
    let ctx = &*(ud as *const ReentrantDeadlockCtx);
    ctx.video_frames.fetch_add(1, Ordering::AcqRel);
    // Deliberately stress the exact AB-BA deadlock window:
    // Hold live_cb inside callback while calling back into `client.active` lock + brief delay!
    qlink_client_request_idr(ctx.client);
    qlink_client_send_mouse_abs(ctx.client, 0.5, 0.5);
    std::thread::sleep(Duration::from_millis(2));
}

/// RT-4: Adversarial AB-BA Deadlock & Rapid Reconnect Storm!
/// Previously, calling `qlink_client_request_idr` / `send_mouse_abs` from inside an FFI callback
/// while the UI thread called `qlink_client_disconnect` or `qlink_client_connect` deadlocked
/// (`live_cb` <-> `client.active` lock inversion -> frozen iOS/Android app!).
#[tokio::test]
async fn rt4_reentrant_callback_disconnect_storm_never_deadlocks() {
    let (bound, _hub) = start_hub(HubArgs {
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
    let (peer_tx, mut peer_rx) = mpsc::channel(16);
    let host_task = tokio::spawn(run_host_agent(
        host_id.clone(),
        HostAgentConfig {
            hub_ws_url: hub_ws_url.clone(),
            hostname: "DeadlockStressHost".into(),
            os_name: "windows".into(),
            p2p_grace: Duration::from_millis(800),
        },
        peer_tx,
    ));
    tokio::time::sleep(Duration::from_millis(120)).await;

    // Background Host video blaster for every accepted peer
    let blaster_task = tokio::spawn(async move {
        while let Some(peer) = peer_rx.recv().await {
            tokio::spawn(async move {
                let fake_idr = vec![0x00, 0x00, 0x00, 0x01, 0x67, 0x4D, 0x00, 0x00, 0x00, 0x01, 0x68, 0xEE, 0x00, 0x00, 0x00, 0x01, 0x65, 0x88];
                for fid in 1u32..=40 {
                    let _ = peer.send_video_frame(
                        &fake_idr,
                        qlink_core::FrameMeta {
                            codec: 1,
                            display_index: 0,
                            frame_id: fid,
                            rtp_ts_90k: fid * 1500,
                            keyframe: fid % 5 == 1,
                            new_frame: true,
                        },
                    );
                    tokio::time::sleep(Duration::from_millis(5)).await;
                }
            });
        }
    });

    let client = unsafe { qlink_client_create(std::ptr::null()) };
    assert!(!client.is_null());

    let ctx = Box::new(ReentrantDeadlockCtx {
        client,
        connected: AtomicBool::new(false),
        video_frames: std::sync::atomic::AtomicUsize::new(0),
    });
    let ctx_ptr = &*ctx as *const ReentrantDeadlockCtx as *mut c_void;

    // Run 5 rapid connect -> receive video with re-entrant FFI calls -> disconnect cycles under strict 12s timeout!
    let storm = tokio::time::timeout(Duration::from_secs(12), async {
        let c_hub = CString::new(hub_ws_url.clone()).unwrap();
        let c_target = CString::new(host_id.device_id.clone()).unwrap();
        for cycle in 0..5 {
            ctx.connected.store(false, Ordering::Release);
            let before_frames = ctx.video_frames.load(Ordering::Acquire);
            unsafe {
                let cbs = QlinkCallbacks {
                    user_data: ctx_ptr,
                    on_state: Some(rt4_on_state),
                    on_video_frame: Some(rt4_on_video),
                    on_audio_pcm: None,
                    on_telemetry: None,
                };
                assert_eq!(
                    qlink_client_connect(client, c_hub.as_ptr(), c_target.as_ptr(), std::ptr::null(), false, cbs),
                    0
                );
            }
            for _ in 0..60 {
                if ctx.video_frames.load(Ordering::Acquire) > before_frames {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(25)).await;
            }
            assert!(
                ctx.video_frames.load(Ordering::Acquire) > before_frames,
                "Cycle {cycle}: expected video frames before disconnect"
            );
            // Disconnect right in the middle of active re-entrant video callbacks!
            let cli_addr = client as usize;
            tokio::task::spawn_blocking(move || unsafe {
                qlink_client_disconnect(cli_addr as *mut QlinkClient);
            })
            .await
            .unwrap();
        }
    })
    .await;

    assert!(storm.is_ok(), "RED-TEAM FAILURE: AB-BA deadlock detected during re-entrant callback + disconnect storm!");

    unsafe {
        qlink_client_destroy(client);
    }
    blaster_task.abort();
    host_task.abort();
}

struct StartupFastForwardCtx {
    connected: AtomicBool,
    stall_first: AtomicBool,
    received_fids: Mutex<Vec<(u32, bool)>>,
}

unsafe extern "C" fn rt5_on_state(
    ud: *mut c_void,
    code: i32,
    _route: *const c_char,
    _detail: *const c_char,
) {
    let ctx = &*(ud as *const StartupFastForwardCtx);
    if code == QLINK_STATE_CONNECTED {
        ctx.connected.store(true, Ordering::Release);
    }
}

unsafe extern "C" fn rt5_on_video(
    ud: *mut c_void,
    _codec: u8,
    kf: bool,
    fid: u32,
    _ts: u32,
    _data: *const u8,
    _len: usize,
) {
    let ctx = &*(ud as *const StartupFastForwardCtx);
    ctx.received_fids.lock().unwrap().push((fid, kf));
    if ctx.stall_first.swap(false, Ordering::AcqRel) {
        // Simulate a 140ms mobile decoder hiccup while Host sends frames 2..10 including IDR #8!
        std::thread::sleep(Duration::from_millis(140));
    }
}

/// RT-5: Verifies automatic startup IDR watchdog (without UI nudge) AND keyframe fast-forward
/// catchup after a mobile decoder stall (zero multi-second lag accumulation!).
#[tokio::test]
async fn rt5_auto_startup_idr_watchdog_and_keyframe_fast_forward() {
    let (bound, _hub) = start_hub(HubArgs {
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
    let (peer_tx, mut peer_rx) = mpsc::channel(4);
    let host_task = tokio::spawn(run_host_agent(
        host_id.clone(),
        HostAgentConfig {
            hub_ws_url: hub_ws_url.clone(),
            hostname: "StartupIdrHost".into(),
            os_name: "windows".into(),
            p2p_grace: Duration::from_millis(800),
        },
        peer_tx,
    ));
    tokio::time::sleep(Duration::from_millis(120)).await;

    let ctx = Box::new(StartupFastForwardCtx {
        connected: AtomicBool::new(false),
        stall_first: AtomicBool::new(true),
        received_fids: Mutex::new(Vec::new()),
    });
    let ctx_ptr = &*ctx as *const StartupFastForwardCtx as *mut c_void;
    let client = unsafe { qlink_client_create(std::ptr::null()) };

    unsafe {
        let c_hub = CString::new(hub_ws_url).unwrap();
        let c_target = CString::new(host_id.device_id.clone()).unwrap();
        let cbs = QlinkCallbacks {
            user_data: ctx_ptr,
            on_state: Some(rt5_on_state),
            on_video_frame: Some(rt5_on_video),
            on_audio_pcm: None,
            on_telemetry: None,
        };
        assert_eq!(
            qlink_client_connect(client, c_hub.as_ptr(), c_target.as_ptr(), std::ptr::null(), false, cbs),
            0
        );
    }

    let mut host_peer = tokio::time::timeout(Duration::from_secs(6), peer_rx.recv())
        .await
        .unwrap()
        .unwrap();

    // 1. Verify Viewer automatically sends RequestIdr WITHOUT the UI calling qlink_client_request_idr!
    let got_auto_idr = tokio::time::timeout(Duration::from_secs(2), async {
        while let Some(msg) = host_peer.recv_control().await {
            if matches!(msg.payload, Some(ControlPayload::RequestIdr(_))) {
                return true;
            }
        }
        false
    })
    .await
    .unwrap_or(false);
    assert!(got_auto_idr, "ViewerSession must automatically send startup RequestIdr without UI delay!");

    // 2. Send IDR #1 (triggers 140ms simulated mobile stall), then rapidly blast P#2..P#7 + IDR #8 + P#9
    let payload = vec![0x00, 0x00, 0x00, 0x01, 0x65, 0x42, 0x43, 0x44];
    host_peer.send_video_frame(&payload, qlink_core::FrameMeta {
        codec: 1, display_index: 0, frame_id: 1, rtp_ts_90k: 1500, keyframe: true, new_frame: true,
    }).unwrap();
    tokio::time::sleep(Duration::from_millis(20)).await;
    for fid in 2u32..=9 {
        host_peer.send_video_frame(&payload, qlink_core::FrameMeta {
            codec: 1, display_index: 0, frame_id: fid, rtp_ts_90k: fid * 1500, keyframe: fid == 8, new_frame: true,
        }).unwrap();
    }

    for _ in 0..40 {
        if ctx.received_fids.lock().unwrap().iter().any(|&(fid, _)| fid == 9) {
            break;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }

    let seen = ctx.received_fids.lock().unwrap().clone();
    assert!(seen.iter().any(|&(fid, kf)| fid == 1 && kf), "Must receive initial IDR #1: {seen:?}");
    assert!(seen.iter().any(|&(fid, kf)| fid == 8 && kf), "Must fast-forward to fresh IDR #8: {seen:?}");
    assert!(seen.iter().any(|&(fid, _)| fid == 9), "Must deliver P#9 after IDR #8: {seen:?}");
    // Stale pre-IDR P-frames (#2..#7) queued behind the stall should have been skipped when IDR #8 arrived!
    let stale_p_count = seen.iter().filter(|&&(fid, _)| (2..=7).contains(&fid)).count();
    assert!(
        stale_p_count < 6,
        "Expected keyframe fast-forward to skip stale queued P-frames during mobile stall, got: {seen:?}"
    );

    unsafe {
        qlink_client_disconnect(client);
        qlink_client_destroy(client);
    }
    host_task.abort();
}
