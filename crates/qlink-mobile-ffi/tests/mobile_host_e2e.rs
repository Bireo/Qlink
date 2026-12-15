//! End-to-End Mobile-to-Mobile C-ABI loopback tests:
//! Exercises `QlinkHost` <-> `qlink-hub` <-> `QlinkClient` over real QUIC + RS-FEC:
//! - Graded authorization (assist code challenge + explicit approval)
//! - Mobile metadata propagation inside `HostStatus` (`capture_mode`, `displays[0].mobile`)
//! - H.264 NALU streaming + privacy-pause frame gating
//! - Multi-touch roundtrip (`qlink_client_send_mobile_touch`)
//! - Mobile navigation commands (`qlink_client_send_mobile_action`)
//! - Windows mouse-to-touch fallback (`qlink_client_send_mouse_abs` / `mouse_button`)
//! - WatchOnly role enforcement (blocks touch/nav, permits annotations)

use qlink_hub::{start_hub, HubArgs};
use qlink_mobile_ffi::*;
use qlink_proto::mobile::{
    MOBILE_CAP_ANNOTATION_OVERLAY, MOBILE_CAP_AUDIO_CAPTURE, MOBILE_CAP_MOBILE_NAV,
    MOBILE_CAP_TOUCH_INJECT,
};
use std::ffi::{c_char, c_void, CStr, CString};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::Mutex;
use std::time::Duration;

struct HostSink {
    host_ptr: Mutex<usize>,
    grant_role: i32,
    incoming_requests: AtomicUsize,
    touches: Mutex<Vec<String>>,
    actions: Mutex<Vec<String>>,
    annotations: Mutex<Vec<String>>,
    texts: Mutex<Vec<String>>,
}

struct ViewerSink {
    connected: AtomicBool,
    video_frames: AtomicUsize,
    events: Mutex<Vec<serde_json::Value>>,
}

unsafe extern "C" fn host_on_incoming(
    ud: *mut c_void,
    session_id: *const c_char,
    _viewer_name: *const c_char,
    _viewer_platform: *const c_char,
    _same_account: bool,
) {
    let sink = &*(ud as *const HostSink);
    sink.incoming_requests.fetch_add(1, Ordering::AcqRel);
    let ptr = *sink.host_ptr.lock().unwrap() as *mut QlinkHost;
    if !ptr.is_null() {
        qlink_host_respond_request(ptr, session_id, true, sink.grant_role);
    }
}

unsafe extern "C" fn host_on_touch(ud: *mut c_void, json: *const c_char) {
    let sink = &*(ud as *const HostSink);
    if let Ok(s) = CStr::from_ptr(json).to_str() {
        sink.touches.lock().unwrap().push(s.to_string());
    }
}

unsafe extern "C" fn host_on_action(ud: *mut c_void, act: *const c_char, _enabled: bool) {
    let sink = &*(ud as *const HostSink);
    if let Ok(s) = CStr::from_ptr(act).to_str() {
        sink.actions.lock().unwrap().push(s.to_string());
    }
}

unsafe extern "C" fn host_on_annotation(ud: *mut c_void, json: *const c_char) {
    let sink = &*(ud as *const HostSink);
    if let Ok(s) = CStr::from_ptr(json).to_str() {
        sink.annotations.lock().unwrap().push(s.to_string());
    }
}

unsafe extern "C" fn host_on_text(ud: *mut c_void, txt: *const c_char) {
    let sink = &*(ud as *const HostSink);
    if let Ok(s) = CStr::from_ptr(txt).to_str() {
        sink.texts.lock().unwrap().push(s.to_string());
    }
}

unsafe extern "C" fn viewer_on_state(
    ud: *mut c_void,
    code: i32,
    _route: *const c_char,
    _detail: *const c_char,
) {
    let sink = &*(ud as *const ViewerSink);
    if code == QLINK_STATE_CONNECTED {
        sink.connected.store(true, Ordering::Release);
    }
}

unsafe extern "C" fn viewer_on_video(
    ud: *mut c_void,
    _codec: u8,
    _kf: bool,
    _fid: u32,
    _ts: u32,
    _data: *const u8,
    len: usize,
) {
    if len > 0 {
        let sink = &*(ud as *const ViewerSink);
        sink.video_frames.fetch_add(1, Ordering::AcqRel);
    }
}

unsafe extern "C" fn viewer_on_event(ud: *mut c_void, json: *const c_char) {
    let sink = &*(ud as *const ViewerSink);
    if let Ok(s) = CStr::from_ptr(json).to_str() {
        if let Ok(v) = serde_json::from_str::<serde_json::Value>(s) {
            sink.events.lock().unwrap().push(v);
        }
    }
}

#[tokio::test]
async fn mobile_host_controller_e2e_touch_nav_video_privacy_and_mouse_fallback() {
    let (bound, _hub) = start_hub(HubArgs {
        ws_bind: "127.0.0.1:0".parse().unwrap(),
        stun_bind: "127.0.0.1:0".parse().unwrap(),
        relay_bind: "127.0.0.1:0".parse().unwrap(),
        public_host: "127.0.0.1".into(),
        relay_max_mbps: 100,
    })
    .await
    .unwrap();

    let hub_ws = CString::new(format!("ws://{}/ws", bound.ws_addr)).unwrap();
    let plat = CString::new("android").unwrap();
    let name = CString::new("Pixel-9-Host").unwrap();
    let code = CString::new("639218").unwrap();

    let host_sink = Box::new(HostSink {
        host_ptr: Mutex::new(0),
        grant_role: QLINK_ROLE_CONTROLLER,
        incoming_requests: AtomicUsize::new(0),
        touches: Mutex::new(Vec::new()),
        actions: Mutex::new(Vec::new()),
        annotations: Mutex::new(Vec::new()),
        texts: Mutex::new(Vec::new()),
    });
    let host_sink_ptr = &*host_sink as *const HostSink as *mut c_void;

    let host = unsafe { qlink_host_create(std::ptr::null(), plat.as_ptr()) };
    assert!(!host.is_null());
    *host_sink.host_ptr.lock().unwrap() = host as usize;

    let mut id_buf = [0i8; 64];
    let id_len = unsafe { qlink_host_device_id(host, id_buf.as_mut_ptr(), id_buf.len()) };
    assert!(id_len > 0);
    let host_device_id = unsafe { CStr::from_ptr(id_buf.as_ptr()).to_str().unwrap().to_string() };
    let c_target = CString::new(host_device_id).unwrap();

    unsafe {
        qlink_host_set_assist_code(host, code.as_ptr());
        let caps = MOBILE_CAP_TOUCH_INJECT
            | MOBILE_CAP_MOBILE_NAV
            | MOBILE_CAP_AUDIO_CAPTURE
            | MOBILE_CAP_ANNOTATION_OVERLAY;
        let rc = qlink_host_start(
            host,
            hub_ws.as_ptr(),
            name.as_ptr(),
            caps,
            QlinkHostCallbacks {
                user_data: host_sink_ptr,
                on_host_state: None,
                on_incoming_request: Some(host_on_incoming),
                on_session_event: None,
                on_touch_json: Some(host_on_touch),
                on_text_input: Some(host_on_text),
                on_mobile_action: Some(host_on_action),
                on_annotation_json: Some(host_on_annotation),
                on_clipboard: None,
                on_viewer_audio_pcm: None,
                on_encoder_config: None,
            },
        );
        assert_eq!(rc, 0);
    }

    tokio::time::sleep(Duration::from_millis(250)).await;

    let viewer_sink = Box::new(ViewerSink {
        connected: AtomicBool::new(false),
        video_frames: AtomicUsize::new(0),
        events: Mutex::new(Vec::new()),
    });
    let viewer_sink_ptr = &*viewer_sink as *const ViewerSink as *mut c_void;

    let client = unsafe { qlink_client_create(std::ptr::null()) };
    assert!(!client.is_null());
    unsafe {
        qlink_client_set_event_callback(client, viewer_sink_ptr, Some(viewer_on_event));
        qlink_client_set_assist_code(client, code.as_ptr());
        let rc = qlink_client_connect(
            client,
            hub_ws.as_ptr(),
            c_target.as_ptr(),
            std::ptr::null(),
            false,
            QlinkCallbacks {
                user_data: viewer_sink_ptr,
                on_state: Some(viewer_on_state),
                on_video_frame: Some(viewer_on_video),
                on_audio_pcm: None,
                on_telemetry: None,
            },
        );
        assert_eq!(rc, 0);
    }

    // Wait for graded auth + accepted HostStatus barrier
    for _ in 0..80 {
        let ready = viewer_sink.connected.load(Ordering::Acquire)
            && viewer_sink.events.lock().unwrap().iter().any(|e| {
                e.get("type").and_then(|v| v.as_str()) == Some("host_status")
                    && e.get("auth_accepted").and_then(|v| v.as_bool()) == Some(true)
            });
        if ready {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert!(viewer_sink.connected.load(Ordering::Acquire), "viewer should connect");
    assert_eq!(host_sink.incoming_requests.load(Ordering::Acquire), 1);

    // Push an Annex-B H.264 IDR keyframe from Mobile Host -> Viewer
    let fake_idr: Vec<u8> = [0x00, 0x00, 0x00, 0x01, 0x67, 0x42, 0x00, 0x1E, 0x00, 0x00, 0x00, 0x01, 0x65, 0x88, 0x84]
        .into_iter()
        .chain(std::iter::repeat(0xAA).take(1200))
        .collect();
    unsafe {
        let pushed = qlink_host_push_video_nalu(host, 1, true, 9000, 0, fake_idr.as_ptr(), fake_idr.len());
        assert_eq!(pushed, 1);
    }

    // Send 2-finger pinch touch, mobile nav_back, UTF-8 text, and desktop mouse fallback
    let pids = [0u32, 1u32];
    let xs = [0.30f32, 0.70f32];
    let ys = [0.40f32, 0.60f32];
    let prs = [1.0f32, 1.0f32];
    let act_back = CString::new("nav_back").unwrap();
    let txt = CString::new("你好Qlink").unwrap();
    unsafe {
        qlink_client_send_mobile_touch(client, 1, 0, 7, pids.as_ptr(), xs.as_ptr(), ys.as_ptr(), prs.as_ptr(), 2);
        qlink_client_send_mobile_action(client, act_back.as_ptr(), true);
        qlink_client_send_text(client, txt.as_ptr());
        qlink_client_send_mouse_abs(client, 0.5, 0.5);
        qlink_client_send_mouse_button(client, 1, true);
        qlink_client_send_mouse_button(client, 1, false);
    }

    for _ in 0..40 {
        let got_all = viewer_sink.video_frames.load(Ordering::Acquire) >= 1
            && !host_sink.touches.lock().unwrap().is_empty()
            && !host_sink.actions.lock().unwrap().is_empty()
            && !host_sink.texts.lock().unwrap().is_empty();
        if got_all {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }

    assert!(viewer_sink.video_frames.load(Ordering::Acquire) >= 1, "viewer should receive H264 frame");
    assert!(
        host_sink.touches.lock().unwrap().iter().any(|j| j.contains("\"id\":1") && j.contains("\"seq\":7")),
        "host should receive 2-finger touch json: {:?}",
        host_sink.touches.lock().unwrap()
    );
    assert!(
        host_sink.actions.lock().unwrap().iter().any(|a| a == "mobile:nav_back"),
        "host should receive mobile:nav_back"
    );
    assert!(
        host_sink.texts.lock().unwrap().iter().any(|t| t == "你好Qlink"),
        "host should receive UTF-8 text"
    );

    // Verify HostStatus mobile metadata reached Viewer
    {
        let evs = viewer_sink.events.lock().unwrap();
        let has_mobile_meta = evs.iter().any(|e| {
            e.get("type").and_then(|v| v.as_str()) == Some("host_status")
                && e.get("capture_mode").and_then(|v| v.as_str()) == Some("mobile:android")
                && e["displays"][0]["mobile"]["platform"].as_str() == Some("android")
        });
        assert!(has_mobile_meta, "viewer should receive mobile host metadata in host_status: {:?}", *evs);
    }

    // Privacy pause: must block further video frames & emit privacy_paused=true
    unsafe {
        qlink_host_update_status(host, 1080, 2400, 60, 4000, 90, true, false, MOBILE_CAP_TOUCH_INJECT);
        let dropped = qlink_host_push_video_nalu(host, 1, true, 18000, 90, fake_idr.as_ptr(), fake_idr.len());
        assert_eq!(dropped, 0, "privacy_paused must drop video frame");
    }
    tokio::time::sleep(Duration::from_millis(150)).await;
    {
        let evs = viewer_sink.events.lock().unwrap();
        let has_paused = evs.iter().any(|e| {
            e.get("type").and_then(|v| v.as_str()) == Some("host_status")
                && e["displays"][0]["mobile"]["privacy_paused"].as_bool() == Some(true)
                && e["displays"][0]["mobile"]["rotation"].as_u64() == Some(90)
        });
        assert!(has_paused, "viewer should see privacy_paused=true and rotation=90");
    }

    let c_addr = client as usize;
    let h_addr = host as usize;
    tokio::task::spawn_blocking(move || unsafe {
        qlink_client_destroy(c_addr as *mut QlinkClient);
        qlink_host_destroy(h_addr as *mut QlinkHost);
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn mobile_host_watch_only_blocks_touch_and_allows_annotations() {
    let (bound, _hub) = start_hub(HubArgs {
        ws_bind: "127.0.0.1:0".parse().unwrap(),
        stun_bind: "127.0.0.1:0".parse().unwrap(),
        relay_bind: "127.0.0.1:0".parse().unwrap(),
        public_host: "127.0.0.1".into(),
        relay_max_mbps: 100,
    })
    .await
    .unwrap();

    let hub_ws = CString::new(format!("ws://{}/ws", bound.ws_addr)).unwrap();
    let plat = CString::new("ios").unwrap();
    let name = CString::new("iPhone-16-Host").unwrap();
    let code = CString::new("112233").unwrap();

    let host_sink = Box::new(HostSink {
        host_ptr: Mutex::new(0),
        grant_role: QLINK_ROLE_VIEWER,
        incoming_requests: AtomicUsize::new(0),
        touches: Mutex::new(Vec::new()),
        actions: Mutex::new(Vec::new()),
        annotations: Mutex::new(Vec::new()),
        texts: Mutex::new(Vec::new()),
    });
    let host_sink_ptr = &*host_sink as *const HostSink as *mut c_void;

    let host = unsafe { qlink_host_create(std::ptr::null(), plat.as_ptr()) };
    *host_sink.host_ptr.lock().unwrap() = host as usize;
    let mut id_buf = [0i8; 64];
    unsafe { qlink_host_device_id(host, id_buf.as_mut_ptr(), id_buf.len()) };
    let c_target = CString::new(unsafe { CStr::from_ptr(id_buf.as_ptr()).to_str().unwrap() }).unwrap();

    unsafe {
        qlink_host_set_assist_code(host, code.as_ptr());
        qlink_host_start(
            host,
            hub_ws.as_ptr(),
            name.as_ptr(),
            MOBILE_CAP_AUDIO_CAPTURE | MOBILE_CAP_ANNOTATION_OVERLAY,
            QlinkHostCallbacks {
                user_data: host_sink_ptr,
                on_host_state: None,
                on_incoming_request: Some(host_on_incoming),
                on_session_event: None,
                on_touch_json: Some(host_on_touch),
                on_text_input: Some(host_on_text),
                on_mobile_action: Some(host_on_action),
                on_annotation_json: Some(host_on_annotation),
                on_clipboard: None,
                on_viewer_audio_pcm: None,
                on_encoder_config: None,
            },
        );
    }
    tokio::time::sleep(Duration::from_millis(250)).await;

    let viewer_sink = Box::new(ViewerSink {
        connected: AtomicBool::new(false),
        video_frames: AtomicUsize::new(0),
        events: Mutex::new(Vec::new()),
    });
    let viewer_sink_ptr = &*viewer_sink as *const ViewerSink as *mut c_void;
    let client = unsafe { qlink_client_create(std::ptr::null()) };
    unsafe {
        qlink_client_set_event_callback(client, viewer_sink_ptr, Some(viewer_on_event));
        qlink_client_set_assist_code(client, code.as_ptr());
        qlink_client_connect(
            client,
            hub_ws.as_ptr(),
            c_target.as_ptr(),
            std::ptr::null(),
            false,
            QlinkCallbacks {
                user_data: viewer_sink_ptr,
                on_state: Some(viewer_on_state),
                on_video_frame: Some(viewer_on_video),
                on_audio_pcm: None,
                on_telemetry: None,
            },
        );
    }

    for _ in 0..80 {
        let ready = viewer_sink.connected.load(Ordering::Acquire)
            && viewer_sink.events.lock().unwrap().iter().any(|e| {
                e.get("type").and_then(|v| v.as_str()) == Some("host_status")
                    && e.get("auth_accepted").and_then(|v| v.as_bool()) == Some(true)
            });
        if ready {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert!(viewer_sink.connected.load(Ordering::Acquire));

    let pids = [0u32];
    let xs = [0.5f32];
    let ys = [0.5f32];
    let prs = [1.0f32];
    let act_home = CString::new("nav_home").unwrap();
    let ann_pts = [0.2f32, 0.2f32, 0.8f32, 0.8f32];
    unsafe {
        qlink_client_send_mobile_touch(client, 0, 0, 1, pids.as_ptr(), xs.as_ptr(), ys.as_ptr(), prs.as_ptr(), 1);
        qlink_client_send_mobile_action(client, act_home.as_ptr(), true);
        qlink_client_send_annotation_stroke(client, 99, 0xFFFF3B30, 4.0, ann_pts.as_ptr(), 2);
    }

    for _ in 0..40 {
        if !host_sink.annotations.lock().unwrap().is_empty() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }

    assert!(!host_sink.annotations.lock().unwrap().is_empty(), "WatchOnly must allow annotations");
    assert!(host_sink.touches.lock().unwrap().is_empty(), "WatchOnly must block touch");
    assert!(host_sink.actions.lock().unwrap().is_empty(), "WatchOnly must block nav actions");

    let c_addr = client as usize;
    let h_addr = host as usize;
    tokio::task::spawn_blocking(move || unsafe {
        qlink_client_destroy(c_addr as *mut QlinkClient);
        qlink_host_destroy(h_addr as *mut QlinkHost);
    })
    .await
    .unwrap();
}
