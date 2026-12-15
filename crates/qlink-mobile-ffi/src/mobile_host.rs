//! Mobile Host C-ABI engine (`QlinkHost`) + Viewer-side Mobile-to-Mobile input helpers.
//!
//! Strictly additive module designed to coexist with desktop Host development without
//! modifying `qlink-proto/src/control.rs` or `qlink_mobile.h`:
//! - Reuses `qlink_core::host::{run_host_agent, HostPeer, HostVideoSender, HostAudioSender}`.
//! - Enforces graded authorization (same-account fast connect vs assist-code challenge +
//!   explicit user approval with `Controller` / `Viewer` role selection).
//! - Enforces `WatchOnly` role isolation at the Host layer (drops touch/text/nav inputs).
//! - Translates legacy desktop `MouseAbs`/`MouseButton`/`MouseWheel` inputs into normalized
//!   touch gestures so Windows Desktop Qlink controls Android phones seamlessly.

use crate::{read_c_str, try_send_cmd, write_c_buf, OutboundCmd, QlinkClient};
use qlink_advanced::assist_auth::{normalize_code, AssistCodeStore};
use qlink_core::host::{
    run_host_agent, HostAgentConfig, HostAudioSender, HostPeer, HostPeerCloseHandle,
    HostVideoSender,
};
use qlink_core::DeviceIdentity;
use qlink_media::audio::{decode_stereo_adpcm, StereoAdpcmEncoder};
use qlink_media::fec::FrameMeta;
use qlink_proto::control::{
    AnnotationOp, ClipboardSync, ControlMessage, ControlPayload, HostActionKind, HostCommand,
    HostStatus, InputEvent, InputKind, SessionRole,
};
use qlink_proto::media::{MEDIA_AUDIO_ADPCM, MEDIA_AUDIO_OPUS};
use qlink_proto::mobile::{
    encode_mobile_touch_arg, parse_mobile_touch_arg, MobileHostAction, MobileHostMeta,
    MobileTouchAction, MobileTouchEvent, MobileTouchPointer, MOBILE_CAP_TOUCH_INJECT,
};
use std::collections::HashMap;
use std::ffi::{c_char, c_void, CString};
use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{Arc, Mutex, RwLock};
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use tokio::sync::{mpsc, oneshot};

pub const QLINK_HOST_STATE_STOPPED: i32 = 0;
pub const QLINK_HOST_STATE_STARTING: i32 = 1;
pub const QLINK_HOST_STATE_READY: i32 = 2;
pub const QLINK_HOST_STATE_IN_SESSION: i32 = 3;
pub const QLINK_HOST_STATE_ERROR: i32 = 4;

pub const QLINK_ROLE_CONTROLLER: i32 = 1;
pub const QLINK_ROLE_VIEWER: i32 = 2;

pub type QlinkHostOnStateFn = Option<unsafe extern "C" fn(*mut c_void, i32, *const c_char)>;
pub type QlinkHostOnIncomingRequestFn =
    Option<unsafe extern "C" fn(*mut c_void, *const c_char, *const c_char, *const c_char, bool)>;
pub type QlinkHostOnSessionEventFn = Option<unsafe extern "C" fn(*mut c_void, *const c_char)>;
pub type QlinkHostOnTouchJsonFn = Option<unsafe extern "C" fn(*mut c_void, *const c_char)>;
pub type QlinkHostOnTextInputFn = Option<unsafe extern "C" fn(*mut c_void, *const c_char)>;
pub type QlinkHostOnMobileActionFn =
    Option<unsafe extern "C" fn(*mut c_void, *const c_char, bool)>;
pub type QlinkHostOnAnnotationJsonFn = Option<unsafe extern "C" fn(*mut c_void, *const c_char)>;
pub type QlinkHostOnClipboardFn = Option<unsafe extern "C" fn(*mut c_void, *const c_char)>;
pub type QlinkHostOnViewerAudioPcmFn =
    Option<unsafe extern "C" fn(*mut c_void, u32, u16, *const i16, usize)>;
pub type QlinkHostOnEncoderConfigFn = Option<unsafe extern "C" fn(*mut c_void, u32, u32, bool)>;

#[repr(C)]
#[derive(Clone, Copy)]
pub struct QlinkHostCallbacks {
    pub user_data: *mut c_void,
    pub on_host_state: QlinkHostOnStateFn,
    pub on_incoming_request: QlinkHostOnIncomingRequestFn,
    pub on_session_event: QlinkHostOnSessionEventFn,
    pub on_touch_json: QlinkHostOnTouchJsonFn,
    pub on_text_input: QlinkHostOnTextInputFn,
    pub on_mobile_action: QlinkHostOnMobileActionFn,
    pub on_annotation_json: QlinkHostOnAnnotationJsonFn,
    pub on_clipboard: QlinkHostOnClipboardFn,
    pub on_viewer_audio_pcm: QlinkHostOnViewerAudioPcmFn,
    pub on_encoder_config: QlinkHostOnEncoderConfigFn,
}

unsafe impl Send for QlinkHostCallbacks {}
unsafe impl Sync for QlinkHostCallbacks {}

#[derive(Clone)]
struct MobileHostStatusSnapshot {
    device_name: String,
    platform: String,
    capabilities: u32,
    width: u32,
    height: u32,
    fps: u32,
    bitrate_kbps: u32,
    rotation: u32,
    privacy_paused: bool,
    secure_blocked: bool,
}

impl MobileHostStatusSnapshot {
    fn to_host_status(&self, auth_accepted: bool, auth_message: String, role: SessionRole) -> HostStatus {
        let meta = MobileHostMeta {
            platform: self.platform.clone(),
            capabilities: self.capabilities,
            rotation: self.rotation,
            privacy_paused: self.privacy_paused,
            secure_blocked: self.secure_blocked,
        };
        let displays = serde_json::json!([{
            "index": 0,
            "name": self.device_name,
            "width": self.width,
            "height": self.height,
            "primary": true,
            "mobile": meta,
        }]);
        HostStatus {
            auth_accepted,
            auth_message,
            displays_json: displays.to_string(),
            active_display: 0,
            capture_mode: format!("mobile:{}", self.platform),
            codec_name: "h264".to_string(),
            active_fps: self.fps,
            active_bitrate_kbps: self.bitrate_kbps,
            active_width: self.width,
            active_height: self.height,
            encoder_name: if self.platform == "ios" {
                "VideoToolbox".to_string()
            } else {
                "MediaCodec".to_string()
            },
            encoder_hw: true,
            protocol_version: qlink_proto::control::QLINK_PROTOCOL_VERSION_V3,
            supports_fast_input_v2: true,
            assigned_role: role as i32,
            ..Default::default()
        }
    }
}

struct LiveHostSession {
    session_id: String,
    role: SessionRole,
    video_tx: HostVideoSender,
    audio_tx: HostAudioSender,
    control_tx: mpsc::Sender<ControlPayload>,
    close_handle: HostPeerCloseHandle,
}

struct PendingApproval {
    tx: oneshot::Sender<(bool, SessionRole)>,
}

struct RunningHost {
    agent_task: tokio::task::JoinHandle<()>,
    accept_task: tokio::task::JoinHandle<()>,
    live_cb: Arc<RwLock<Option<QlinkHostCallbacks>>>,
}

pub struct QlinkHost {
    rt: tokio::runtime::Runtime,
    identity: DeviceIdentity,
    platform: String,
    assist_code: Arc<Mutex<Option<String>>>,
    same_account_auto_approve: Arc<AtomicBool>,
    status: Arc<Mutex<MobileHostStatusSnapshot>>,
    live_session: Arc<RwLock<Option<LiveHostSession>>>,
    pending_approvals: Arc<Mutex<HashMap<String, PendingApproval>>>,
    running: Mutex<Option<RunningHost>>,
    frame_seq: AtomicU32,
    audio_seq: AtomicU32,
    audio_encoder: Mutex<StereoAdpcmEncoder>,
}

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as u64
}

fn with_host_cb<F: FnOnce(&QlinkHostCallbacks)>(
    slot: &Arc<RwLock<Option<QlinkHostCallbacks>>>,
    f: F,
) {
    let Ok(guard) = slot.read() else {
        return;
    };
    if let Some(cb) = guard.as_ref() {
        f(cb);
    }
}

fn emit_host_state(slot: &Arc<RwLock<Option<QlinkHostCallbacks>>>, code: i32, detail: &str) {
    with_host_cb(slot, |cb| {
        if let Some(f) = cb.on_host_state {
            if let Ok(c) = CString::new(detail) {
                unsafe { f(cb.user_data, code, c.as_ptr()) };
            }
        }
    });
}

fn emit_session_event(
    slot: &Arc<RwLock<Option<QlinkHostCallbacks>>>,
    value: &serde_json::Value,
) {
    with_host_cb(slot, |cb| {
        if let Some(f) = cb.on_session_event {
            if let Ok(c) = CString::new(value.to_string()) {
                unsafe { f(cb.user_data, c.as_ptr()) };
            }
        }
    });
}

fn emit_touch_event(slot: &Arc<RwLock<Option<QlinkHostCallbacks>>>, ev: &MobileTouchEvent) {
    if let Ok(json) = serde_json::to_string(ev) {
        with_host_cb(slot, |cb| {
            if let Some(f) = cb.on_touch_json {
                if let Ok(c) = CString::new(json) {
                    unsafe { f(cb.user_data, c.as_ptr()) };
                }
            }
        });
    }
}

/// Bridges legacy desktop mouse inputs (`MouseAbs` / `MouseButton` / `MouseWheel`)
/// into synthetic single-finger touch gestures so Windows Desktop Qlink can control Android.
#[derive(Default)]
struct MouseToTouchBridge {
    last_x: f32,
    last_y: f32,
    left_down: bool,
    seq: u32,
}

impl MouseToTouchBridge {
    fn handle_input(&mut self, kind: &InputKind) -> Option<MobileTouchEvent> {
        match kind {
            InputKind::MouseAbs(m) => {
                self.last_x = m.x.clamp(0.0, 1.0);
                self.last_y = m.y.clamp(0.0, 1.0);
                if self.left_down {
                    self.seq = self.seq.wrapping_add(1);
                    Some(MobileTouchEvent {
                        action: MobileTouchAction::Move,
                        action_index: 0,
                        seq: self.seq,
                        pointers: vec![MobileTouchPointer {
                            id: 0,
                            x: self.last_x,
                            y: self.last_y,
                            pressure: 1.0,
                        }],
                    })
                } else {
                    None
                }
            }
            InputKind::MouseButton(b) if b.button == 1 => {
                self.left_down = b.pressed;
                self.seq = self.seq.wrapping_add(1);
                Some(MobileTouchEvent {
                    action: if b.pressed {
                        MobileTouchAction::Down
                    } else {
                        MobileTouchAction::Up
                    },
                    action_index: 0,
                    seq: self.seq,
                    pointers: vec![MobileTouchPointer {
                        id: 0,
                        x: self.last_x,
                        y: self.last_y,
                        pressure: if b.pressed { 1.0 } else { 0.0 },
                    }],
                })
            }
            _ => None,
        }
    }
}

async fn handle_host_peer(
    mut peer: HostPeer,
    local_device_id: String,
    assist_code: Arc<Mutex<Option<String>>>,
    same_account_auto_approve: Arc<AtomicBool>,
    status_snap: Arc<Mutex<MobileHostStatusSnapshot>>,
    live_session: Arc<RwLock<Option<LiveHostSession>>>,
    pending_approvals: Arc<Mutex<HashMap<String, PendingApproval>>>,
    cb_slot: Arc<RwLock<Option<QlinkHostCallbacks>>>,
) {
    let session_id = peer.session_id.clone();
    let same_account = peer.same_account;
    let mut ctrl_seq: u64 = 1;

    // 1. Read initial Viewer `Hello` within 8s (ignore any premature telemetry/IDR)
    let hello_deadline = tokio::time::Instant::now() + Duration::from_secs(8);
    let hello = loop {
        let rem = hello_deadline.saturating_duration_since(tokio::time::Instant::now());
        if rem.is_zero() {
            peer.close();
            return;
        }
        match tokio::time::timeout(rem, peer.recv_control()).await {
            Ok(Some(msg)) => match msg.payload {
                Some(ControlPayload::Hello(h)) => break h,
                Some(ControlPayload::Telemetry(_)) | Some(ControlPayload::RequestIdr(_)) => continue,
                _ => continue,
            },
            _ => {
                peer.close();
                return;
            }
        }
    };

    let viewer_name = if hello.sender_name.trim().is_empty() {
        peer.viewer_device_id.clone()
    } else {
        hello.sender_name.clone()
    };
    let viewer_platform = if hello.platform.trim().is_empty() {
        "unknown".to_string()
    } else {
        hello.platform.clone()
    };

    // 2. Cryptographic assist-code verification for non-same-account peers
    if !same_account {
        let configured_code = assist_code
            .lock()
            .ok()
            .and_then(|g| g.clone())
            .map(|s| normalize_code(&s))
            .filter(|s| !s.is_empty());

        let Some(code) = configured_code else {
            let reject = status_snap
                .lock()
                .map(|s| s.to_host_status(false, "被控手机未设置协助码".into(), SessionRole::Viewer))
                .unwrap_or_default();
            let _ = peer
                .send_control(ControlMessage {
                    seq: ctrl_seq,
                    ts_ms: now_ms(),
                    payload: Some(ControlPayload::HostStatus(reject)),
                })
                .await;
            peer.close();
            return;
        };

        let store = AssistCodeStore::from_code(&code);
        let mut pending = store.begin_challenge();
        let _ = peer
            .send_control(ControlMessage {
                seq: ctrl_seq,
                ts_ms: now_ms(),
                payload: Some(ControlPayload::AuthChallenge(pending.to_wire())),
            })
            .await;
        ctrl_seq += 1;

        let auth_deadline = tokio::time::Instant::now() + Duration::from_secs(25);
        let verified = loop {
            let rem = auth_deadline.saturating_duration_since(tokio::time::Instant::now());
            if rem.is_zero() {
                break false;
            }
            match tokio::time::timeout(rem, peer.recv_control()).await {
                Ok(Some(msg)) => match msg.payload {
                    Some(ControlPayload::AuthResponse(resp)) => break pending.verify(&resp).is_ok(),
                    _ => continue,
                },
                _ => break false,
            }
        };

        if !verified {
            let reject = status_snap
                .lock()
                .map(|s| s.to_host_status(false, "协助验证码错误".into(), SessionRole::Viewer))
                .unwrap_or_default();
            let _ = peer
                .send_control(ControlMessage {
                    seq: ctrl_seq,
                    ts_ms: now_ms(),
                    payload: Some(ControlPayload::HostStatus(reject)),
                })
                .await;
            peer.close();
            return;
        }
    }

    // 3. Graded user approval:
    //    - Same-account + auto_approve=true -> immediate approval
    //    - Otherwise -> notify host UI via `on_incoming_request` and await manual choice (30s)
    let host_can_control = status_snap
        .lock()
        .map(|s| (s.capabilities & MOBILE_CAP_TOUCH_INJECT) != 0)
        .unwrap_or(false);
    let requested_watch_only = hello.requested_role == SessionRole::Viewer as i32;

    let granted_role = if same_account && same_account_auto_approve.load(Ordering::Acquire) {
        if host_can_control && !requested_watch_only {
            SessionRole::Controller
        } else {
            SessionRole::Viewer
        }
    } else {
        let (tx, rx) = oneshot::channel();
        if let Ok(mut map) = pending_approvals.lock() {
            map.insert(session_id.clone(), PendingApproval { tx });
        }
        with_host_cb(&cb_slot, |cb| {
            if let Some(f) = cb.on_incoming_request {
                if let (Ok(c_sid), Ok(c_name), Ok(c_plat)) = (
                    CString::new(session_id.as_str()),
                    CString::new(viewer_name.as_str()),
                    CString::new(viewer_platform.as_str()),
                ) {
                    unsafe {
                        f(
                            cb.user_data,
                            c_sid.as_ptr(),
                            c_name.as_ptr(),
                            c_plat.as_ptr(),
                            same_account,
                        );
                    }
                }
            }
        });

        let decision = tokio::time::timeout(Duration::from_secs(30), rx).await;
        if let Ok(mut map) = pending_approvals.lock() {
            map.remove(&session_id);
        }
        match decision {
            Ok(Ok((true, role))) => {
                if role == SessionRole::Controller && host_can_control && !requested_watch_only {
                    SessionRole::Controller
                } else {
                    SessionRole::Viewer
                }
            }
            _ => {
                let reject = status_snap
                    .lock()
                    .map(|s| s.to_host_status(false, "对方已拒绝本次远控请求".into(), SessionRole::Viewer))
                    .unwrap_or_default();
                let _ = peer
                    .send_control(ControlMessage {
                        seq: ctrl_seq,
                        ts_ms: now_ms(),
                        payload: Some(ControlPayload::HostStatus(reject)),
                    })
                    .await;
                peer.close();
                return;
            }
        }
    };

    // 4. Send accepted `HostStatus` snapshot with mobile platform/capabilities metadata
    let accepted_status = status_snap
        .lock()
        .map(|s| s.to_host_status(true, "ok".into(), granted_role))
        .unwrap_or_default();
    if peer
        .send_control(ControlMessage {
            seq: ctrl_seq,
            ts_ms: now_ms(),
            payload: Some(ControlPayload::HostStatus(accepted_status)),
        })
        .await
        .is_err()
    {
        peer.close();
        return;
    }
    ctrl_seq += 1;

    // 5. Register active session (preempting any previous session cleanly)
    let (out_ctrl_tx, mut out_ctrl_rx) = mpsc::channel::<ControlPayload>(64);
    let close_handle = peer.close_handle();
    let new_live = LiveHostSession {
        session_id: session_id.clone(),
        role: granted_role,
        video_tx: peer.video_sender(),
        audio_tx: peer.audio_sender(),
        control_tx: out_ctrl_tx,
        close_handle: close_handle.clone(),
    };
    if let Ok(mut guard) = live_session.write() {
        if let Some(prev) = guard.replace(new_live) {
            prev.close_handle.close(b"preempted");
        }
    }

    emit_host_state(&cb_slot, QLINK_HOST_STATE_IN_SESSION, &viewer_name);
    emit_session_event(
        &cb_slot,
        &serde_json::json!({
            "type": "session_started",
            "session_id": session_id,
            "viewer_id": peer.viewer_device_id,
            "viewer_name": viewer_name,
            "viewer_platform": viewer_platform,
            "same_account": same_account,
            "role": granted_role as i32,
            "route": format!("{:?}", peer.current_route()),
        }),
    );

    // Ask native encoder for immediate IDR keyframe
    with_host_cb(&cb_slot, |cb| {
        if let Some(f) = cb.on_encoder_config {
            let (br, fps) = status_snap
                .lock()
                .map(|s| (s.bitrate_kbps, s.fps))
                .unwrap_or((4000, 60));
            unsafe { f(cb.user_data, br, fps, true) };
        }
    });

    // Spawn dedicated high-priority input_v2 stream acceptor
    let input_v2_task = peer.spawn_input_v2_acceptor();
    let mut fast_input_rx = peer.take_fast_input_rx();
    let mut mic_rx = peer.take_mic_rx();
    let mut mouse_bridge = MouseToTouchBridge::default();
    let mut opus_dec = qlink_media::audio::OpusStereoDecoder::new().ok();

    let can_inject = granted_role == SessionRole::Controller;

    // 6. Main bidirectional session loop
    loop {
        tokio::select! {
            biased;

            Some(out_payload) = out_ctrl_rx.recv() => {
                if peer.send_control(ControlMessage {
                    seq: ctrl_seq,
                    ts_ms: now_ms(),
                    payload: Some(out_payload),
                }).await.is_err() {
                    break;
                }
                ctrl_seq += 1;
            }

            Some(fast_ev) = fast_input_rx.recv() => {
                if can_inject {
                    dispatch_input_event(&fast_ev, &mut mouse_bridge, &cb_slot);
                }
            }

            Some(mic_dgram) = mic_rx.recv() => {
                let pcm_opt = match mic_dgram.kind {
                    MEDIA_AUDIO_ADPCM => decode_stereo_adpcm(&mic_dgram.payload),
                    MEDIA_AUDIO_OPUS => opus_dec.as_mut().and_then(|d| d.decode_packet(&mic_dgram.payload)),
                    _ => None,
                };
                if let Some(pcm) = pcm_opt {
                    with_host_cb(&cb_slot, |cb| {
                        if let Some(f) = cb.on_viewer_audio_pcm {
                            unsafe {
                                f(cb.user_data, 48_000, 2, pcm.as_ptr(), pcm.len());
                            }
                        }
                    });
                }
            }

            ctrl_opt = peer.recv_control() => {
                let Some(msg) = ctrl_opt else {
                    break;
                };
                match msg.payload {
                    Some(ControlPayload::Input(ev)) => {
                        if can_inject {
                            dispatch_input_event(&ev, &mut mouse_bridge, &cb_slot);
                        }
                    }
                    Some(ControlPayload::HostCommand(cmd)) => {
                        handle_host_command(&cmd, can_inject, &status_snap, &cb_slot);
                    }
                    Some(ControlPayload::RequestIdr(_)) => {
                        with_host_cb(&cb_slot, |cb| {
                            if let Some(f) = cb.on_encoder_config {
                                let (br, fps) = status_snap
                                    .lock()
                                    .map(|s| (s.bitrate_kbps, s.fps))
                                    .unwrap_or((4000, 60));
                                unsafe { f(cb.user_data, br, fps, true) };
                            }
                        });
                    }
                    Some(ControlPayload::Telemetry(t)) => {
                        let (cur_br, cur_fps) = status_snap
                            .lock()
                            .map(|s| (s.bitrate_kbps.max(800), s.fps.clamp(15, 60)))
                            .unwrap_or((4000, 60));
                        let dec = peer.apply_telemetry(
                            t.loss_percent,
                            if t.rtt_ms > 0.0 { Some(f64::from(t.rtt_ms)) } else { None },
                            12_000,
                            cur_br,
                            cur_fps,
                            60,
                            true,
                        );
                        let req_idr = peer.take_idr_request();
                        if let Some(next_br) = dec.bitrate_kbps {
                            if let Ok(mut s) = status_snap.lock() {
                                s.bitrate_kbps = next_br.clamp(600, 12_000);
                            }
                            with_host_cb(&cb_slot, |cb| {
                                if let Some(f) = cb.on_encoder_config {
                                    unsafe { f(cb.user_data, next_br.clamp(600, 12_000), cur_fps, req_idr) };
                                }
                            });
                        } else if req_idr {
                            with_host_cb(&cb_slot, |cb| {
                                if let Some(f) = cb.on_encoder_config {
                                    unsafe { f(cb.user_data, cur_br, cur_fps, true) };
                                }
                            });
                        }
                    }
                    Some(ControlPayload::Annotation(ann)) => {
                        let op_str = match AnnotationOp::try_from(ann.op).unwrap_or(AnnotationOp::Stroke) {
                            AnnotationOp::Unspecified | AnnotationOp::Stroke => "stroke",
                            AnnotationOp::Undo => "undo",
                            AnnotationOp::ClearSender => "clear_sender",
                            AnnotationOp::ClearAll => "clear",
                        };
                        let pts: Vec<[f32; 2]> = ann.points.iter().map(|p| [p.x, p.y]).collect();
                        let val = serde_json::json!({
                            "op": op_str,
                            "stroke_id": ann.stroke_id,
                            "color_argb": ann.color_argb,
                            "thickness": ann.thickness,
                            "sender_name": ann.sender_name,
                            "points": pts,
                        });
                        with_host_cb(&cb_slot, |cb| {
                            if let Some(f) = cb.on_annotation_json {
                                if let Ok(c) = CString::new(val.to_string()) {
                                    unsafe { f(cb.user_data, c.as_ptr()) };
                                }
                            }
                        });
                    }
                    Some(ControlPayload::Clipboard(clip)) => {
                        if clip.source_id != local_device_id && !clip.text.is_empty() {
                            with_host_cb(&cb_slot, |cb| {
                                if let Some(f) = cb.on_clipboard {
                                    if let Ok(c) = CString::new(clip.text) {
                                        unsafe { f(cb.user_data, c.as_ptr()) };
                                    }
                                }
                            });
                        }
                    }
                    _ => {}
                }
            }
        }
    }

    input_v2_task.abort();
    peer.close();

    let mut cleared = false;
    if let Ok(mut guard) = live_session.write() {
        if guard.as_ref().is_some_and(|s| s.session_id == session_id) {
            *guard = None;
            cleared = true;
        }
    }
    if cleared {
        emit_host_state(&cb_slot, QLINK_HOST_STATE_READY, "session_ended");
    }
    emit_session_event(
        &cb_slot,
        &serde_json::json!({
            "type": "session_ended",
            "session_id": session_id,
            "viewer_name": viewer_name,
        }),
    );
}

fn dispatch_input_event(
    ev: &InputEvent,
    mouse_bridge: &mut MouseToTouchBridge,
    cb_slot: &Arc<RwLock<Option<QlinkHostCallbacks>>>,
) {
    let Some(ref kind) = ev.event else {
        return;
    };
    match kind {
        InputKind::TextInput(t) => {
            if !t.content.is_empty() {
                with_host_cb(cb_slot, |cb| {
                    if let Some(f) = cb.on_text_input {
                        if let Ok(c) = CString::new(t.content.as_str()) {
                            unsafe { f(cb.user_data, c.as_ptr()) };
                        }
                    }
                });
            }
        }
        InputKind::Key(k) if k.pressed => {
            // Map common desktop keys (Esc -> Back, Home/Win -> Home, Backspace/Enter -> text/nav)
            let action = match k.vk_code {
                0x1B => Some("mobile:nav_back"), // VK_ESCAPE
                0x5B | 0x5C => Some("mobile:nav_home"), // VK_LWIN / VK_RWIN
                0x08 => Some("mobile:key_backspace"),
                0x0D => Some("mobile:key_enter"),
                _ => None,
            };
            if let Some(act) = action {
                with_host_cb(cb_slot, |cb| {
                    if let Some(f) = cb.on_mobile_action {
                        if let Ok(c) = CString::new(act) {
                            unsafe { f(cb.user_data, c.as_ptr(), true) };
                        }
                    }
                });
            }
        }
        InputKind::MouseWheel(w) if w.dy != 0 => {
            // Translate desktop scroll wheel into a short vertical swipe event hint for Android Host
            let act = if w.dy > 0 {
                "mobile:scroll_up"
            } else {
                "mobile:scroll_down"
            };
            with_host_cb(cb_slot, |cb| {
                if let Some(f) = cb.on_mobile_action {
                    if let Ok(c) = CString::new(act) {
                        unsafe { f(cb.user_data, c.as_ptr(), true) };
                    }
                }
            });
        }
        other => {
            if let Some(touch) = mouse_bridge.handle_input(other) {
                emit_touch_event(cb_slot, &touch);
            }
        }
    }
}

fn handle_host_command(
    cmd: &HostCommand,
    can_inject: bool,
    status_snap: &Arc<Mutex<MobileHostStatusSnapshot>>,
    cb_slot: &Arc<RwLock<Option<QlinkHostCallbacks>>>,
) {
    if cmd.action == HostActionKind::Unspecified as i32 {
        if let Some(touch) = parse_mobile_touch_arg(&cmd.arg) {
            if can_inject {
                emit_touch_event(cb_slot, &touch);
            }
            return;
        }
        if let Some(act) = MobileHostAction::parse_wire_arg(&cmd.arg) {
            if can_inject {
                let wire = act.to_wire_arg();
                with_host_cb(cb_slot, |cb| {
                    if let Some(f) = cb.on_mobile_action {
                        if let Ok(c) = CString::new(wire) {
                            unsafe { f(cb.user_data, c.as_ptr(), cmd.enabled) };
                        }
                    }
                });
            }
            return;
        }
        if cmd.arg.starts_with("quality:") {
            let delta = qlink_proto::quality::parse_quality_command(&cmd.arg);
            let mut next_br = 4000u32;
            let mut next_fps = 60u32;
            if let Ok(mut s) = status_snap.lock() {
                if let Some(b) = delta.bitrate {
                    s.bitrate_kbps = b.clamp(600, 12_000);
                }
                if let Some(f) = delta.fps {
                    s.fps = f.clamp(15, 60);
                }
                next_br = s.bitrate_kbps;
                next_fps = s.fps;
            }
            with_host_cb(cb_slot, |cb| {
                if let Some(f) = cb.on_encoder_config {
                    unsafe { f(cb.user_data, next_br, next_fps, false) };
                }
            });
        }
        return;
    }

    if can_inject && cmd.action == HostActionKind::LockWorkstation as i32 {
        with_host_cb(cb_slot, |cb| {
            if let Some(f) = cb.on_mobile_action {
                if let Ok(c) = CString::new("mobile:lock") {
                    unsafe { f(cb.user_data, c.as_ptr(), true) };
                }
            }
        });
    }
}

#[no_mangle]
pub unsafe extern "C" fn qlink_host_create(
    identity_path_utf8: *const c_char,
    platform_utf8: *const c_char,
) -> *mut QlinkHost {
    let identity = match read_c_str(identity_path_utf8) {
        Some(p) if !p.is_empty() => {
            DeviceIdentity::load_or_create(Path::new(&p)).unwrap_or_else(|_| DeviceIdentity::generate())
        }
        _ => DeviceIdentity::generate(),
    };
    let platform = read_c_str(platform_utf8)
        .filter(|s| !s.trim().is_empty())
        .unwrap_or_else(|| "android".to_string())
        .to_ascii_lowercase();

    let Ok(rt) = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
    else {
        return std::ptr::null_mut();
    };

    Box::into_raw(Box::new(QlinkHost {
        rt,
        identity,
        platform: platform.clone(),
        assist_code: Arc::new(Mutex::new(None)),
        same_account_auto_approve: Arc::new(AtomicBool::new(true)),
        status: Arc::new(Mutex::new(MobileHostStatusSnapshot {
            device_name: "Qlink Mobile".to_string(),
            platform,
            capabilities: 0,
            width: 1080,
            height: 2400,
            fps: 60,
            bitrate_kbps: 4000,
            rotation: 0,
            privacy_paused: false,
            secure_blocked: false,
        })),
        live_session: Arc::new(RwLock::new(None)),
        pending_approvals: Arc::new(Mutex::new(HashMap::new())),
        running: Mutex::new(None),
        frame_seq: AtomicU32::new(1),
        audio_seq: AtomicU32::new(1),
        audio_encoder: Mutex::new(StereoAdpcmEncoder::new()),
    }))
}

#[no_mangle]
pub unsafe extern "C" fn qlink_host_device_id(
    host: *const QlinkHost,
    out_buf: *mut c_char,
    out_cap: usize,
) -> i32 {
    if host.is_null() {
        return -1;
    }
    let host = &*host;
    write_c_buf(out_buf, out_cap, &host.identity.device_id)
}

#[no_mangle]
pub unsafe extern "C" fn qlink_host_set_assist_code(
    host: *mut QlinkHost,
    code_utf8: *const c_char,
) {
    if host.is_null() {
        return;
    }
    let host = &*host;
    let code = read_c_str(code_utf8)
        .map(|s| normalize_code(&s))
        .filter(|s| !s.is_empty());
    if let Ok(mut g) = host.assist_code.lock() {
        *g = code;
    }
}

#[no_mangle]
pub unsafe extern "C" fn qlink_host_set_same_account_auto_approve(
    host: *mut QlinkHost,
    allow: bool,
) {
    if host.is_null() {
        return;
    }
    (&*host)
        .same_account_auto_approve
        .store(allow, Ordering::Release);
}

#[no_mangle]
pub unsafe extern "C" fn qlink_host_start(
    host: *mut QlinkHost,
    hub_ws_url: *const c_char,
    device_name_utf8: *const c_char,
    capabilities_mask: u32,
    callbacks: QlinkHostCallbacks,
) -> i32 {
    if host.is_null() {
        return -1;
    }
    let Some(hub_url) = read_c_str(hub_ws_url).filter(|s| !s.trim().is_empty()) else {
        return -2;
    };
    let host = &*host;
    let device_name = read_c_str(device_name_utf8)
        .filter(|s| !s.trim().is_empty())
        .unwrap_or_else(|| "Qlink Mobile".to_string());

    // Stop any existing host loop first
    qlink_host_stop(host as *const QlinkHost as *mut QlinkHost);

    if let Ok(mut s) = host.status.lock() {
        s.device_name = device_name.clone();
        s.capabilities = capabilities_mask;
        s.privacy_paused = false;
        s.secure_blocked = false;
    }

    let live_cb = Arc::new(RwLock::new(Some(callbacks)));
    emit_host_state(&live_cb, QLINK_HOST_STATE_STARTING, "connecting_hub");

    let (peer_tx, mut peer_rx) = mpsc::channel::<HostPeer>(8);
    let identity = host.identity.clone();
    let cfg = HostAgentConfig {
        hub_ws_url: hub_url,
        hostname: device_name,
        os_name: host.platform.clone(),
        p2p_grace: Duration::from_millis(1200),
    };

    let cb_agent = live_cb.clone();
    let agent_task = host.rt.spawn(async move {
        emit_host_state(&cb_agent, QLINK_HOST_STATE_READY, "registered");
        if let Err(e) = run_host_agent(identity, cfg, peer_tx).await {
            emit_host_state(&cb_agent, QLINK_HOST_STATE_ERROR, &e.to_string());
        }
    });

    let local_device_id = host.identity.device_id.clone();
    let assist_code = host.assist_code.clone();
    let auto_approve = host.same_account_auto_approve.clone();
    let status_snap = host.status.clone();
    let live_session = host.live_session.clone();
    let pending_approvals = host.pending_approvals.clone();
    let cb_accept = live_cb.clone();
    let rt_handle = host.rt.handle().clone();

    let accept_task = host.rt.spawn(async move {
        while let Some(peer) = peer_rx.recv().await {
            let did = local_device_id.clone();
            let ac = assist_code.clone();
            let aa = auto_approve.clone();
            let st = status_snap.clone();
            let ls = live_session.clone();
            let pa = pending_approvals.clone();
            let cb = cb_accept.clone();
            rt_handle.spawn(async move {
                handle_host_peer(peer, did, ac, aa, st, ls, pa, cb).await;
            });
        }
    });

    if let Ok(mut g) = host.running.lock() {
        *g = Some(RunningHost {
            agent_task,
            accept_task,
            live_cb,
        });
    }
    0
}

#[no_mangle]
pub unsafe extern "C" fn qlink_host_respond_request(
    host: *mut QlinkHost,
    session_id_utf8: *const c_char,
    accept: bool,
    granted_role: i32,
) -> i32 {
    if host.is_null() {
        return -1;
    }
    let Some(sid) = read_c_str(session_id_utf8).filter(|s| !s.is_empty()) else {
        return -2;
    };
    let host = &*host;
    let pending = host
        .pending_approvals
        .lock()
        .ok()
        .and_then(|mut map| map.remove(&sid));
    let Some(p) = pending else {
        return -3;
    };
    let role = if granted_role == QLINK_ROLE_CONTROLLER {
        SessionRole::Controller
    } else {
        SessionRole::Viewer
    };
    if p.tx.send((accept, role)).is_ok() {
        0
    } else {
        -4
    }
}

#[no_mangle]
pub unsafe extern "C" fn qlink_host_push_video_nalu(
    host: *mut QlinkHost,
    codec: u8,
    keyframe: bool,
    rtp_ts_90k: u32,
    rotation_deg: u32,
    data: *const u8,
    len: usize,
) -> i32 {
    if host.is_null() || data.is_null() || len == 0 {
        return -1;
    }
    let host = &*host;
    let paused = host
        .status
        .lock()
        .map(|mut s| {
            s.rotation = rotation_deg % 360;
            s.privacy_paused
        })
        .unwrap_or(false);
    if paused {
        // Privacy mask active: drop real frame cleanly without closing session.
        return 0;
    }

    let video_tx = match host.live_session.read() {
        Ok(g) => g.as_ref().map(|s| s.video_tx.clone()),
        Err(_) => None,
    };
    let Some(vtx) = video_tx else {
        return 0;
    };

    let bytes = std::slice::from_raw_parts(data, len).to_vec();
    let frame_id = host.frame_seq.fetch_add(1, Ordering::Relaxed);
    let meta = FrameMeta {
        frame_id,
        codec,
        keyframe,
        display_index: 0,
        rtp_ts_90k,
        new_frame: true,
    };
    host.rt.spawn(async move {
        let _ = vtx.send_video_frame_paced(&bytes, meta).await;
    });
    1
}

#[no_mangle]
pub unsafe extern "C" fn qlink_host_push_audio_pcm(
    host: *mut QlinkHost,
    _sample_rate: u32,
    _channels: u16,
    pcm: *const i16,
    sample_count: usize,
) -> i32 {
    if host.is_null() || pcm.is_null() || sample_count == 0 {
        return -1;
    }
    let host = &*host;
    let audio_tx = match host.live_session.read() {
        Ok(g) => g.as_ref().map(|s| s.audio_tx.clone()),
        Err(_) => None,
    };
    let Some(atx) = audio_tx else {
        return 0;
    };

    let samples = std::slice::from_raw_parts(pcm, sample_count);
    let encoded = {
        let Ok(mut enc) = host.audio_encoder.lock() else {
            return -2;
        };
        enc.encode_packet(samples)
    };
    let seq = host.audio_seq.fetch_add(1, Ordering::Relaxed);
    let ts_48k = seq.wrapping_mul((sample_count / 2) as u32);
    if atx
        .send_audio_packet(MEDIA_AUDIO_ADPCM, seq, ts_48k, &encoded)
        .is_ok()
    {
        1
    } else {
        -3
    }
}

#[no_mangle]
pub unsafe extern "C" fn qlink_host_send_clipboard(
    host: *mut QlinkHost,
    utf8_text: *const c_char,
) {
    if host.is_null() {
        return;
    }
    let Some(text) = read_c_str(utf8_text).filter(|s| !s.is_empty()) else {
        return;
    };
    let host = &*host;
    let ctrl_tx = host
        .live_session
        .read()
        .ok()
        .and_then(|g| g.as_ref().map(|s| s.control_tx.clone()));
    if let Some(tx) = ctrl_tx {
        let _ = tx.try_send(ControlPayload::Clipboard(ClipboardSync {
            seq: now_ms(),
            text,
            source_id: host.identity.device_id.clone(),
        }));
    }
}

#[no_mangle]
pub unsafe extern "C" fn qlink_host_update_status(
    host: *mut QlinkHost,
    width: u32,
    height: u32,
    fps: u32,
    bitrate_kbps: u32,
    rotation_deg: u32,
    privacy_paused: bool,
    secure_blocked: bool,
    capabilities_mask: u32,
) {
    if host.is_null() {
        return;
    }
    let host = &*host;
    let snap = {
        let Ok(mut s) = host.status.lock() else {
            return;
        };
        if width > 0 && height > 0 {
            s.width = width;
            s.height = height;
        }
        if fps > 0 {
            s.fps = fps;
        }
        if bitrate_kbps > 0 {
            s.bitrate_kbps = bitrate_kbps;
        }
        s.rotation = rotation_deg % 360;
        s.privacy_paused = privacy_paused;
        s.secure_blocked = secure_blocked;
        s.capabilities = capabilities_mask;
        s.clone()
    };

    if let Ok(guard) = host.live_session.read() {
        if let Some(sess) = guard.as_ref() {
            let st = snap.to_host_status(true, "status_update".into(), sess.role);
            let _ = sess.control_tx.try_send(ControlPayload::HostStatus(st));
        }
    }
}

#[no_mangle]
pub unsafe extern "C" fn qlink_host_kick_session(
    host: *mut QlinkHost,
    session_id_utf8: *const c_char,
) {
    if host.is_null() {
        return;
    }
    let host = &*host;
    let target = read_c_str(session_id_utf8).filter(|s| !s.is_empty());
    if let Ok(mut guard) = host.live_session.write() {
        let should_kick = match (&target, guard.as_ref()) {
            (None, Some(_)) => true,
            (Some(t), Some(s)) => &s.session_id == t,
            _ => false,
        };
        if should_kick {
            if let Some(sess) = guard.take() {
                sess.close_handle.close(b"kicked_by_mobile_host");
            }
        }
    }
}

#[no_mangle]
pub unsafe extern "C" fn qlink_host_stop(host: *mut QlinkHost) {
    if host.is_null() {
        return;
    }
    let host = &*host;
    qlink_host_kick_session(host as *const QlinkHost as *mut QlinkHost, std::ptr::null());
    if let Ok(mut map) = host.pending_approvals.lock() {
        map.clear();
    }
    if let Ok(mut g) = host.running.lock() {
        if let Some(r) = g.take() {
            r.agent_task.abort();
            r.accept_task.abort();
            if let Ok(mut cb) = r.live_cb.write() {
                *cb = None;
            }
        }
    }
}

#[no_mangle]
pub unsafe extern "C" fn qlink_host_destroy(host: *mut QlinkHost) {
    if host.is_null() {
        return;
    }
    qlink_host_stop(host);
    drop(Box::from_raw(host));
}

/* ---- Viewer-side Mobile-to-Mobile Helpers ---- */

#[no_mangle]
pub unsafe extern "C" fn qlink_client_send_mobile_touch(
    client: *mut QlinkClient,
    action: u8,
    action_index: u32,
    seq: u32,
    pointer_ids: *const u32,
    xs: *const f32,
    ys: *const f32,
    pressures: *const f32,
    pointer_count: usize,
) {
    if client.is_null()
        || pointer_ids.is_null()
        || xs.is_null()
        || ys.is_null()
        || pointer_count == 0
    {
        return;
    }
    let Some(act) = MobileTouchAction::from_u8(action) else {
        return;
    };
    let n = pointer_count.min(10);
    let ids = std::slice::from_raw_parts(pointer_ids, n);
    let x_slice = std::slice::from_raw_parts(xs, n);
    let y_slice = std::slice::from_raw_parts(ys, n);
    let p_slice = if pressures.is_null() {
        None
    } else {
        Some(std::slice::from_raw_parts(pressures, n))
    };

    let mut pointers = Vec::with_capacity(n);
    for i in 0..n {
        if !x_slice[i].is_finite() || !y_slice[i].is_finite() {
            continue;
        }
        pointers.push(MobileTouchPointer {
            id: ids[i],
            x: x_slice[i].clamp(0.0, 1.0),
            y: y_slice[i].clamp(0.0, 1.0),
            pressure: p_slice.map(|p| p[i]).unwrap_or(1.0).clamp(0.0, 1.0),
        });
    }
    if pointers.is_empty() {
        return;
    }

    let wire_arg = encode_mobile_touch_arg(&MobileTouchEvent {
        action: act,
        action_index,
        seq,
        pointers,
    });
    try_send_cmd(
        &*client,
        OutboundCmd::HostCommand(HostCommand {
            action: HostActionKind::Unspecified as i32,
            enabled: true,
            arg: wire_arg,
        }),
    );
}

#[no_mangle]
pub unsafe extern "C" fn qlink_client_send_mobile_action(
    client: *mut QlinkClient,
    action_name_utf8: *const c_char,
    enabled: bool,
) {
    if client.is_null() {
        return;
    }
    let Some(name) = read_c_str(action_name_utf8).filter(|s| !s.trim().is_empty()) else {
        return;
    };
    let wire_arg = if name.starts_with("mobile:") {
        name
    } else {
        format!("mobile:{}", name.trim())
    };
    try_send_cmd(
        &*client,
        OutboundCmd::HostCommand(HostCommand {
            action: HostActionKind::Unspecified as i32,
            enabled,
            arg: wire_arg,
        }),
    );
}
