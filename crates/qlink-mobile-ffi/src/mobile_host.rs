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

use crate::{read_c_str, write_c_buf};
use qlink_advanced::assist_auth::{normalize_code, AssistCodeStore};
use qlink_core::host::{HostAgentConfig, HostAudioSender, HostPeer, HostPeerCloseHandle};
use qlink_core::DeviceIdentity;
use qlink_media::audio::{decode_stereo_adpcm, StereoAdpcmEncoder};
use qlink_media::fec::{FrameMeta, FrameTelemetryV2};
use qlink_proto::control::{
    AnnotationOp, ClipboardSync, ControlMessage, ControlPayload, HostActionKind, HostCommand,
    HostStatus, InputEvent, InputKind, SessionRole,
};
use qlink_proto::media::{MEDIA_AUDIO_ADPCM, MEDIA_AUDIO_OPUS};

const HOST_CAP_CONTROL_INJECT: u32 = 1 << 0;
use std::collections::{HashMap, VecDeque};
use std::ffi::{c_char, c_void, CString};
use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, RwLock};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
use tokio::sync::{mpsc, oneshot};

pub const QLINK_HOST_STATE_STOPPED: i32 = 0;
pub const QLINK_HOST_STATE_STARTING: i32 = 1;
pub const QLINK_HOST_STATE_READY: i32 = 2;
pub const QLINK_HOST_STATE_IN_SESSION: i32 = 3;
pub const QLINK_HOST_STATE_ERROR: i32 = 4;

pub const QLINK_ROLE_CONTROLLER: i32 = 1;
pub const QLINK_ROLE_VIEWER: i32 = 2;

pub const QLINK_DESKTOP_INPUT_MOUSE_ABS: i32 = 1;
pub const QLINK_DESKTOP_INPUT_MOUSE_REL: i32 = 2;
pub const QLINK_DESKTOP_INPUT_MOUSE_BUTTON: i32 = 3;
pub const QLINK_DESKTOP_INPUT_MOUSE_WHEEL: i32 = 4;
pub const QLINK_DESKTOP_INPUT_KEY: i32 = 5;
pub const QLINK_DESKTOP_INPUT_HOST_CMD: i32 = 6;

pub const QLINK_CLIPBOARD_BIDIRECTIONAL: u32 = 0;
pub const QLINK_CLIPBOARD_SEND_ONLY: u32 = 1;
pub const QLINK_CLIPBOARD_RECEIVE_ONLY: u32 = 2;
pub const QLINK_CLIPBOARD_DISABLED: u32 = 3;

fn clipboard_allows_send(mode: u32) -> bool {
    mode == QLINK_CLIPBOARD_BIDIRECTIONAL || mode == QLINK_CLIPBOARD_SEND_ONLY
}

fn clipboard_allows_receive(mode: u32) -> bool {
    mode == QLINK_CLIPBOARD_BIDIRECTIONAL || mode == QLINK_CLIPBOARD_RECEIVE_ONLY
}

fn compute_host_session_caps(
    role: SessionRole,
    allow_remote_assist: bool,
    allow_file_transfer: bool,
    clipboard_mode: u32,
) -> u32 {
    use qlink_proto::capability::{
        CAP_ALL_KNOWN, CAP_CLIPBOARD, CAP_FILE_DOWNLOAD, CAP_FILE_UPLOAD, CAP_VIEW,
    };
    let mut caps = if !allow_remote_assist {
        if allow_file_transfer {
            CAP_FILE_DOWNLOAD | CAP_FILE_UPLOAD
        } else {
            0
        }
    } else if role == SessionRole::Controller {
        CAP_ALL_KNOWN
    } else {
        CAP_VIEW | CAP_FILE_DOWNLOAD
    };
    if !allow_file_transfer {
        caps &= !(CAP_FILE_DOWNLOAD | CAP_FILE_UPLOAD);
    }
    if clipboard_mode == QLINK_CLIPBOARD_DISABLED || !allow_remote_assist {
        caps &= !CAP_CLIPBOARD;
    }
    caps
}

pub type QlinkHostOnDesktopInputFn = Option<
    unsafe extern "C" fn(*mut c_void, i32, f32, f32, i32, i32, bool, *const c_char),
>;

#[derive(Clone, Copy)]
struct DesktopInputCallback {
    user_data: *mut c_void,
    cb: QlinkHostOnDesktopInputFn,
}

unsafe impl Send for DesktopInputCallback {}
unsafe impl Sync for DesktopInputCallback {}

type DesktopInputSlot = Arc<RwLock<Option<DesktopInputCallback>>>;

fn is_desktop_platform(platform: &str) -> bool {
    matches!(platform, "macos" | "darwin" | "windows" | "linux")
}

fn emit_desktop_input(
    slot: &DesktopInputSlot,
    kind: i32,
    f0: f32,
    f1: f32,
    i0: i32,
    i1: i32,
    flag: bool,
    text: Option<&str>,
) -> bool {
    let Ok(guard) = slot.read() else {
        return false;
    };
    let Some(entry) = guard.as_ref() else {
        return false;
    };
    let Some(f) = entry.cb else {
        return false;
    };
    if let Some(t) = text {
        if let Ok(c) = CString::new(t) {
            unsafe { f(entry.user_data, kind, f0, f1, i0, i1, flag, c.as_ptr()) };
        } else {
            unsafe { f(entry.user_data, kind, f0, f1, i0, i1, flag, std::ptr::null()) };
        }
    } else {
        unsafe { f(entry.user_data, kind, f0, f1, i0, i1, flag, std::ptr::null()) };
    }
    true
}

pub type QlinkHostOnStateFn = Option<unsafe extern "C" fn(*mut c_void, i32, *const c_char)>;
pub type QlinkHostOnIncomingRequestFn =
    Option<unsafe extern "C" fn(*mut c_void, *const c_char, *const c_char, *const c_char, bool)>;
pub type QlinkHostOnSessionEventFn = Option<unsafe extern "C" fn(*mut c_void, *const c_char)>;
pub type QlinkHostOnTextInputFn = Option<unsafe extern "C" fn(*mut c_void, *const c_char)>;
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
    pub on_text_input: QlinkHostOnTextInputFn,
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
    codec_name: String,
    displays_json: Option<String>,
    active_display: u32,
}

impl MobileHostStatusSnapshot {
    fn to_host_status(&self, auth_accepted: bool, auth_message: String, role: SessionRole) -> HostStatus {
        let displays_json = self.displays_json.clone().unwrap_or_else(|| {
            serde_json::json!([{
                "index": 0,
                "device_name": "display0",
                "friendly_name": self.device_name,
                "width": self.width,
                "height": self.height,
                "refresh_hz": self.fps.max(60),
                "scale_pct": 200,
                "is_primary": true
            }])
            .to_string()
        });
        HostStatus {
            auth_accepted,
            auth_message,
            displays_json,
            active_display: self.active_display,
            capture_mode: if self.platform == "macos" || self.platform == "darwin" {
                "screencapturekit".to_string()
            } else {
                format!("desktop:{}", self.platform)
            },
            codec_name: if self.codec_name.is_empty() {
                "h264".to_string()
            } else {
                self.codec_name.clone()
            },
            active_fps: self.fps,
            active_bitrate_kbps: self.bitrate_kbps,
            active_width: self.width,
            active_height: self.height,
            encoder_name: if self.platform == "macos" || self.platform == "darwin" {
                "VideoToolbox".to_string()
            } else {
                "Hardware".to_string()
            },
            encoder_hw: true,
            protocol_version: qlink_proto::control::QLINK_PROTOCOL_VERSION_V3,
            supports_fast_input_v2: true,
            assigned_role: role as i32,
            privacy_screen_active: self.privacy_paused,
            supports_fast_mouse: true,
            ..Default::default()
        }
    }
}

struct PendingVideoFrame {
    bytes: Vec<u8>,
    codec: u8,
    keyframe: bool,
    display_index: u8,
    rtp_ts_90k: u32,
    cap_delta_10us: u16,
    enc_delta_10us: u16,
    extra_flags: u8,
}

const VIDEO_QUEUE_MAX_FRAMES: usize = 4;

/// Bounded, reference-chain-preserving FIFO frame queue (1:1 parity with Windows `FrameQueueRx`):
/// - NEVER overwrites a single intermediate P-frame (which would break H.264/HEVC decode chain
///   and cause `FecDecoder` `broken_chain` drops + fake transport loss!).
/// - Assigns `frame_id` ONLY at actual dequeue/send time (zero frame_id gaps on local drops!).
/// - On genuine overflow (`>= 4` queued frames), transitions into clean `dropping` mode, flushes
///   stale P-frames, and requests ONE throttled IDR to resume cleanly with zero latency buildup.
#[derive(Default)]
struct VideoFrameSlot {
    queue: VecDeque<PendingVideoFrame>,
    dropping: bool,
}

struct VideoFrameChannel {
    slot: Mutex<VideoFrameSlot>,
    notify: tokio::sync::Notify,
}

impl VideoFrameChannel {
    fn new() -> Arc<Self> {
        Arc::new(Self {
            slot: Mutex::new(VideoFrameSlot::default()),
            notify: tokio::sync::Notify::new(),
        })
    }

    /// Returns `true` when overflow triggered clean chain-drop and caller should request an IDR.
    fn push(&self, frame: PendingVideoFrame) -> bool {
        let mut request_idr = false;
        if let Ok(mut g) = self.slot.lock() {
            if frame.keyframe {
                // Fresh IDR resets reference chain & immediately flushes any older queued frames.
                g.queue.clear();
                g.dropping = false;
                g.queue.push_back(frame);
            } else if g.dropping {
                // Reference chain is currently broken; drop dependent P-frames until next clean IDR.
                return false;
            } else if g.queue.len() >= VIDEO_QUEUE_MAX_FRAMES {
                // Extreme send backpressure: break cleanly once and ask encoder for a fresh IDR.
                g.queue.clear();
                g.dropping = true;
                request_idr = true;
            } else {
                g.queue.push_back(frame);
            }
        }
        self.notify.notify_one();
        request_idr
    }

    fn mark_dropping(&self) {
        if let Ok(mut g) = self.slot.lock() {
            g.queue.clear();
            g.dropping = true;
        }
    }

    fn pop(&self) -> Option<PendingVideoFrame> {
        let mut g = self.slot.lock().ok()?;
        g.queue.pop_front()
    }
}

// Process-wide sequence: capture receipts cannot be reused after host handle recreation.
static HOST_MEDIA_GENERATIONS: AtomicU64 = AtomicU64::new(0);

fn host_media_scope_matches(current: Option<u64>, requested: u64) -> bool {
    requested != 0 && current == Some(requested)
}

fn canonical_viewer_id(raw: &str) -> String {
    raw.trim().to_ascii_lowercase()
}

struct LiveHostSession {
    session_id: String,
    viewer_device_id: String,
    media_generation: u64,
    scoped_audio_seq: AtomicU32,
    scoped_audio_ts: AtomicU32,
    scoped_audio_encoder: Mutex<StereoAdpcmEncoder>,
    role: SessionRole,
    is_file_only: bool,
    perms: Arc<qlink_tools::SessionToolPermissions>,
    video_queue: Arc<VideoFrameChannel>,
    audio_tx: HostAudioSender,
    control_tx: mpsc::Sender<ControlPayload>,
    close_handle: HostPeerCloseHandle,
}

struct PendingApproval {
    viewer_device_id: String,
    tx: oneshot::Sender<(bool, SessionRole)>,
}

fn evict_live_host_sessions(
    live_session: &RwLock<Option<LiveHostSession>>,
    pending_approvals: &Mutex<HashMap<String, PendingApproval>>,
    viewer_device_id: &str,
) -> usize {
    let target = canonical_viewer_id(viewer_device_id);
    let mut evicted = 0usize;

    if let Ok(mut guard) = live_session.write() {
        let matches = guard.as_ref().is_some_and(|s| {
            target.is_empty() || canonical_viewer_id(&s.viewer_device_id) == target
        });
        if matches {
            if let Some(old) = guard.take() {
                old.video_queue.mark_dropping();
                old.video_queue.notify.notify_waiters();
                old.close_handle.close(b"force_disconnected_by_hub");
                evicted += 1;
            }
        }
    }

    let rejected: Vec<PendingApproval> = if let Ok(mut map) = pending_approvals.lock() {
        let sids: Vec<String> = map
            .iter()
            .filter(|(_, p)| target.is_empty() || canonical_viewer_id(&p.viewer_device_id) == target)
            .map(|(sid, _)| sid.clone())
            .collect();
        sids.into_iter().filter_map(|sid| map.remove(&sid)).collect()
    } else {
        Vec::new()
    };
    evicted += rejected.len();
    for p in rejected {
        let _ = p.tx.send((false, SessionRole::Viewer));
    }

    evicted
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
    audio_seq: AtomicU32,
    audio_encoder: Mutex<StereoAdpcmEncoder>,
    desktop_input_cb: DesktopInputSlot,
    file_root: Arc<Mutex<Option<qlink_tools::file_transfer::FileRootBinding>>>,
    allow_remote_assist: Arc<AtomicBool>,
    allow_file_transfer: Arc<AtomicBool>,
    clipboard_mode: Arc<AtomicU32>,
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

/// New frontends use the generation-tagged event; the C callback is retained
/// for legacy frontends. The receipt is captured by the producing session, not
/// looked up after a delayed callback fires.
fn emit_scoped_encoder_config(
    slot: &Arc<RwLock<Option<QlinkHostCallbacks>>>,
    session_id: &str,
    media_generation: u64,
    bitrate_kbps: u32,
    fps: u32,
    request_idr: bool,
) {
    if media_generation != 0 {
        emit_session_event(slot, &serde_json::json!({
            "type": "encoder_config", "session_id": session_id,
            "host_media_generation": media_generation, "bitrate_kbps": bitrate_kbps,
            "fps": fps, "request_idr": request_idr,
        }));
    }
    with_host_cb(slot, |cb| {
        if let Some(f) = cb.on_encoder_config {
            unsafe { f(cb.user_data, bitrate_kbps, fps, request_idr) };
        }
    });
}

fn sqc_route_from_net(route: qlink_net::connector::RouteKind) -> qlink_media::sqc::SqcRouteKind {
    match route {
        qlink_net::connector::RouteKind::LanDirect => qlink_media::sqc::SqcRouteKind::LanDirect,
        qlink_net::connector::RouteKind::Ipv6Direct
        | qlink_net::connector::RouteKind::Ipv4P2p => qlink_media::sqc::SqcRouteKind::DirectP2p,
        qlink_net::connector::RouteKind::RelayBackup => qlink_media::sqc::SqcRouteKind::RelayBackup,
    }
}

struct MobileSqcEval {
    decision: qlink_media::sqc::SqcDecision,
    single_loop_active: bool,
    wire_budget_for_sender: u32,
}

fn evaluate_mobile_sqc(
    net_sqc: &mut qlink_media::sqc::NetSqc,
    t: &qlink_proto::control::TelemetryFeedback,
    cur_br: u32,
    effective_cap: u32,
    now: Instant,
) -> MobileSqcEval {
    let single_loop_active = !qlink_media::sqc::is_single_loop_cc_disabled();
    let v2_loss = if t.telemetry_schema_ver >= 2 {
        t.transport_loss_percent
    } else {
        t.loss_percent
    };
    let effective_rtt_ms = if t.rtt_ms > 0.0 && t.rtt_ms.is_finite() {
        f64::from(t.rtt_ms)
    } else {
        0.0
    };
    let decision = if single_loop_active
        && t.telemetry_schema_ver >= 2
        && t.feedback_interval_ms > 0
    {
        net_sqc.on_delay_gradient(
            qlink_media::sqc::DelayGradientSample {
                gradient_ms_per_s: t.one_way_delay_gradient_ms,
                queue_delay_ms: f64::from(t.filtered_queue_delay_ms),
                rtt_ms: effective_rtt_ms,
                transport_loss_pct: v2_loss,
                fec_unrec_frames: t.fec_unrecoverable_frames,
                local_drop_frames: t.local_drop_frames,
                actual_bitrate_kbps: cur_br,
                bitrate_ceiling_kbps: effective_cap,
            },
            now,
        )
    } else {
        net_sqc.on_telemetry(
            qlink_media::sqc::TelemetrySampleV2 {
                transport_loss_pct: v2_loss,
                fec_unrec_frames: t.fec_unrecoverable_frames,
                local_drop_frames: t.local_drop_frames,
                rtt_ms: effective_rtt_ms,
                actual_bitrate_kbps: cur_br,
                bitrate_ceiling_kbps: effective_cap,
            },
            now,
        )
    };
    let wire_budget_for_sender = if single_loop_active {
        decision.total_budget_kbps
    } else {
        0
    };
    MobileSqcEval {
        decision,
        single_loop_active,
        wire_budget_for_sender,
    }
}

#[allow(clippy::too_many_arguments)]
fn build_session_started_event(
    session_id: &str,
    viewer_id: &str,
    viewer_name: &str,
    viewer_platform: &str,
    same_account: bool,
    granted_role: SessionRole,
    route_now: qlink_net::connector::RouteKind,
    viewer_max_width: u32,
    viewer_max_height: u32,
    max_fps_cap: u32,
    initial_br_kbps: u32,
    initial_fps: u32,
    negotiated_codec: &str,
    viewer_supports_hevc: bool,
    sliding_rlnc_enabled: bool,
) -> serde_json::Value {
    serde_json::json!({
        "type": "session_started",
        "session_id": session_id,
        "viewer_id": viewer_id,
        "viewer_name": viewer_name,
        "viewer_platform": viewer_platform,
        "same_account": same_account,
        "role": granted_role as i32,
        "route": format!("{:?}", route_now),
        "viewer_max_width": viewer_max_width,
        "viewer_max_height": viewer_max_height,
        "viewer_max_fps": max_fps_cap,
        "initial_bitrate_kbps": initial_br_kbps,
        "initial_fps": initial_fps,
        "preferred_codec": negotiated_codec,
        "viewer_supports_hevc": viewer_supports_hevc,
        "sliding_rlnc_enabled": sliding_rlnc_enabled,
    })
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
    desktop_input_cb: DesktopInputSlot,
    file_root: Arc<Mutex<Option<qlink_tools::file_transfer::FileRootBinding>>>,
    allow_remote_assist: Arc<AtomicBool>,
    allow_file_transfer: Arc<AtomicBool>,
    clipboard_mode: Arc<AtomicU32>,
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

    let is_file_only = hello
        .capabilities
        .as_ref()
        .is_some_and(|c| c.requested_preset == qlink_proto::control::CapabilityPreset::FileOnly as i32);

    if !allow_remote_assist.load(Ordering::Acquire)
        && !(is_file_only && allow_file_transfer.load(Ordering::Acquire))
    {
        let reject = status_snap
            .lock()
            .map(|s| {
                s.to_host_status(
                    false,
                    "Host disabled remote assistance".into(),
                    SessionRole::Viewer,
                )
            })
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
        .map(|s| (s.capabilities & HOST_CAP_CONTROL_INJECT) != 0)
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
            map.insert(
                session_id.clone(),
                PendingApproval {
                    viewer_device_id: peer.viewer_device_id.clone(),
                    tx,
                },
            );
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

    // 4. Full-throttle capability negotiation (aligned with Windows `qlink-host-win`):
    //    - Auto-negotiate HEVC when Viewer advertises HEVC hardware decode (~45% smaller IDRs & sharper motion).
    //    - Auto mode adapts cleanly (8-28 Mbps on LAN, 8-18 Mbps on WAN); Manual/Original/Custom unlocked up to 60 Mbps & 144 FPS.
    let is_desktop = status_snap
        .lock()
        .map(|s| is_desktop_platform(&s.platform))
        .unwrap_or(false);
    let viewer_is_mobile = matches!(
        viewer_platform.to_ascii_lowercase().as_str(),
        "ios" | "android" | "mobile"
    );
    let viewer_supports_hevc = hello
        .codecs
        .iter()
        .any(|&c| c == qlink_proto::control::VideoCodec::H265 as i32);
    let negotiated_codec = if is_desktop && viewer_supports_hevc {
        "hevc".to_string()
    } else {
        "h264".to_string()
    };

    let route_now = peer.current_route();
    let is_lan = route_now == qlink_net::connector::RouteKind::LanDirect;
    let is_relay = route_now == qlink_net::connector::RouteKind::RelayBackup;

    let max_fps_cap: u32 = if is_desktop {
        let hello_fps = if hello.max_fps >= 15 { hello.max_fps } else { 120 };
        hello_fps.clamp(30, 144)
    } else {
        60
    };
    let auto_max_br_kbps: u32 = if !is_desktop {
        12_000
    } else if is_relay {
        8_000
    } else if is_lan {
        if viewer_is_mobile { 24_000 } else { 36_000 }
    } else {
        18_000
    };
    let manual_max_br_kbps: u32 = if !is_desktop {
        12_000
    } else if is_relay {
        10_000
    } else {
        60_000
    };
    let initial_br_kbps: u32 = if !is_desktop {
        4_000
    } else if is_relay {
        3_500
    } else if is_lan {
        if viewer_is_mobile { 12_000 } else { 16_000 }
    } else {
        8_000
    };
    let initial_fps: u32 = if is_desktop {
        let hello_fps = if hello.max_fps >= 15 { hello.max_fps } else { 60 };
        hello_fps.clamp(60, max_fps_cap)
    } else {
        60
    };
    let mut manual_bitrate_cap: Option<u32> = None;

    if let Ok(mut s) = status_snap.lock() {
        s.bitrate_kbps = initial_br_kbps;
        s.fps = initial_fps;
        if is_desktop {
            s.codec_name = negotiated_codec.clone();
        }
    }

    // Send accepted `HostStatus` snapshot with accurate negotiated bitrate/fps/codec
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
    let initial_caps = compute_host_session_caps(
        granted_role,
        allow_remote_assist.load(Ordering::Acquire),
        allow_file_transfer.load(Ordering::Acquire),
        clipboard_mode.load(Ordering::Acquire),
    );
    let perms = qlink_tools::SessionToolPermissions::new_with_caps(
        initial_caps,
        granted_role == SessionRole::Controller,
        peer.viewer_device_id.clone(),
    );
    perms.attach_external_mask(peer.capability_mask());

    let (out_ctrl_tx, mut out_ctrl_rx) = mpsc::channel::<ControlPayload>(64);
    let close_handle = peer.close_handle();
    let video_sender = peer.video_sender();
    video_sender.set_sliding_rlnc_enabled(hello.supports_sliding_rlnc_v1);
    video_sender.set_rate_hints(initial_br_kbps, initial_fps);
    let mut current_sqc_route = route_now;
    let mut net_sqc = qlink_media::sqc::NetSqc::new(
        sqc_route_from_net(route_now),
        initial_br_kbps,
        qlink_media::tuning::TuningProfile::load_from_env(),
    );
    if !qlink_media::sqc::is_single_loop_cc_disabled() {
        video_sender.sync_single_loop_cc_budget(initial_br_kbps);
    }
    let video_queue = VideoFrameChannel::new();
    // Serialize publication with generation allocation. An old capture event
    // cannot borrow the next session's queue, even if the session ID is reused.
    let host_media_generation = {
        let Ok(mut guard) = live_session.write() else { peer.close(); return; };
        let Ok(previous) = HOST_MEDIA_GENERATIONS.fetch_update(
            Ordering::AcqRel, Ordering::Acquire, |v| v.checked_add(1),
        ) else { peer.close(); return; };
        let generation = previous + 1;
        let new_live = LiveHostSession {
            session_id: session_id.clone(),
            viewer_device_id: peer.viewer_device_id.clone(),
            media_generation: generation,
            scoped_audio_seq: AtomicU32::new(1),
            scoped_audio_ts: AtomicU32::new(0),
            scoped_audio_encoder: Mutex::new(StereoAdpcmEncoder::new()),
            role: granted_role, is_file_only, perms: perms.clone(),
            video_queue: video_queue.clone(), audio_tx: peer.audio_sender(),
            control_tx: out_ctrl_tx.clone(), close_handle: close_handle.clone(),
        };
        if let Some(prev) = guard.replace(new_live) {
            prev.close_handle.close(b"kicked: preempted");
        }
        generation
    };

    // Dedicated ordered async video sender task:
    // - Assigns contiguous `frame_id` strictly at dequeue/send time (zero false loss gaps).
    // - Stamps authentic monotonic v2 telemetry (`send_ts_ms_low`, `session_clock_us`, `cap_delta_10us`, `enc_delta_10us`).
    let video_tx_task = {
        let vq = video_queue.clone();
        let vtx = video_sender.clone();
        let cb_v = cb_slot.clone();
        let snap_v = status_snap.clone();
        let sid_v = session_id.clone();
        let live_v = live_session.clone();
        tokio::spawn(async move {
            let mono_origin = Instant::now();
            let mut next_frame_id: u32 = 1;
            let mut last_idr_req = Instant::now() - Duration::from_secs(5);
            loop {
                while let Some(frame) = vq.pop() {
                    if !live_v.read().map(|g| host_media_scope_matches(g.as_ref().map(|s| s.media_generation), host_media_generation)).unwrap_or(false) { return; }
                    let frame_id = next_frame_id;
                    next_frame_id = next_frame_id.wrapping_add(1).max(1);
                    let meta = FrameMeta {
                        frame_id,
                        codec: frame.codec,
                        keyframe: frame.keyframe,
                        display_index: frame.display_index,
                        rtp_ts_90k: frame.rtp_ts_90k,
                        new_frame: true,
                    };
                    let elapsed = mono_origin.elapsed();
                    let v2 = FrameTelemetryV2 {
                        protocol_v2: true,
                        extra_flags: frame.extra_flags,
                        cap_delta_10us: frame.cap_delta_10us,
                        enc_delta_10us: frame.enc_delta_10us,
                        send_ts_ms_low: (elapsed.as_millis() & 0xFFFF) as u16,
                        session_clock_us: (elapsed.as_micros() & 0xFFFF_FFFF) as u32,
                    };
                    match vtx.send_video_frame_v2_paced(&frame.bytes, meta, v2).await {
                        Ok(0) => {
                            // Backlog gate skipped a frame -> switch queue to dropping & request ONE throttled IDR.
                            vq.mark_dropping();
                            if last_idr_req.elapsed() < Duration::from_millis(650) {
                                continue;
                            }
                            last_idr_req = Instant::now();
                            let (br, fps) = snap_v.lock().map(|s| (s.bitrate_kbps, s.fps))
                                .unwrap_or((initial_br_kbps, initial_fps));
                            emit_scoped_encoder_config(&cb_v, &sid_v, host_media_generation, br, fps, true);
                        }
                        Ok(_) => {}
                        Err(_) => return,
                    }
                }
                vq.notify.notified().await;
            }
        })
    };

    emit_host_state(&cb_slot, QLINK_HOST_STATE_IN_SESSION, &viewer_name);
    let mut session_started_evt = build_session_started_event(
        &session_id,
        &peer.viewer_device_id,
        &viewer_name,
        &viewer_platform,
        same_account,
        granted_role,
        route_now,
        hello.max_width,
        hello.max_height,
        max_fps_cap,
        initial_br_kbps,
        initial_fps,
        &negotiated_codec,
        viewer_supports_hevc,
        video_sender.is_sliding_rlnc_enabled(),
    );
    session_started_evt["host_media_generation"] = serde_json::json!(host_media_generation);
    session_started_evt["host_media_view_allowed"] = serde_json::json!(!is_file_only && perms.has_cap(qlink_proto::capability::CAP_VIEW));
    session_started_evt["host_media_audio_allowed"] = serde_json::json!(!is_file_only && perms.has_cap(qlink_proto::capability::CAP_SYSTEM_AUDIO));
    emit_session_event(&cb_slot, &session_started_evt);

    // Ask native encoder for immediate IDR on this session's receipt.
    emit_scoped_encoder_config(&cb_slot, &session_id, host_media_generation, initial_br_kbps, initial_fps, true);

    // Mount unified auxiliary Bi-Stream dispatcher on desktop Host (Input V2 + Audio V2 + File Transfer + Port Forward),
    // and keep lightweight input_v2 acceptor for mobile Host.
    let aux_task = if is_desktop {
        let mut tool_ctx = qlink_tools::ToolHostContext::default().with_session_permissions(perms);
        let binding = file_root.lock().unwrap_or_else(|e| e.into_inner()).clone();
        if let Some(root) = binding {
            tool_ctx = tool_ctx.with_bound_file_root(root);
        }
        qlink_tools::spawn_host_tool_dispatcher_with_media(
            peer.conn.clone(),
            Arc::new(tool_ctx),
            Some(peer.input_v2_handler()),
            Some(peer.audio_v2_handler()),
        )
    } else {
        peer.spawn_input_v2_acceptor()
    };

    let mut fast_mouse_rx = peer.take_fast_mouse_rx();
    let mut fast_input_rx = peer.take_fast_input_rx();
    let mut mic_rx = peer.take_mic_rx();
    let mut opus_dec = qlink_media::audio::OpusStereoDecoder::new().ok();

    let can_inject = granted_role == SessionRole::Controller;

    // 6. Main bidirectional session loop. Replacement makes the old loop
    // ineligible before it can begin handling another command/callback.
    let is_current = || live_session.read().map(|g| host_media_scope_matches(
        g.as_ref().map(|s| s.media_generation), host_media_generation,
    )).unwrap_or(false);
    loop {
        if !is_current() { break; }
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

            Ok(()) = fast_mouse_rx.changed() => {
                if !is_current() { break; }
                if can_inject && allow_remote_assist.load(Ordering::Acquire) {
                    if let Some((_seq, x, y)) = *fast_mouse_rx.borrow_and_update() {
                        let _ = emit_desktop_input(
                            &desktop_input_cb,
                            QLINK_DESKTOP_INPUT_MOUSE_ABS,
                            x.clamp(0.0, 1.0),
                            y.clamp(0.0, 1.0),
                            0,
                            0,
                            false,
                            None,
                        );
                    }
                }
            }

            Some(fast_ev) = fast_input_rx.recv() => {
                if !is_current() { break; }
                if can_inject && allow_remote_assist.load(Ordering::Acquire) {
                    dispatch_input_event(&fast_ev, &cb_slot, &desktop_input_cb);
                }
            }

            Some(mic_dgram) = mic_rx.recv() => {
                if !is_current() { break; }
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
                if !is_current() { break; }
                let Some(msg) = ctrl_opt else {
                    break;
                };
                match msg.payload {
                    Some(ControlPayload::Input(ev)) => {
                        if can_inject && allow_remote_assist.load(Ordering::Acquire) {
                            dispatch_input_event(&ev, &cb_slot, &desktop_input_cb);
                        }
                    }
                    Some(ControlPayload::HostCommand(cmd)) => {
                        handle_host_command(
                            &cmd,
                            can_inject && allow_remote_assist.load(Ordering::Acquire),
                            is_desktop,
                            &status_snap,
                            &cb_slot,
                            &desktop_input_cb,
                            &session_id,
                            host_media_generation,
                        );
                    }
                    Some(ControlPayload::RequestIdr(_)) => {
                        let (br, fps) = status_snap.lock().map(|s| (s.bitrate_kbps, s.fps))
                            .unwrap_or((if is_desktop { 8000 } else { 4000 }, 60));
                        emit_scoped_encoder_config(&cb_slot, &session_id, host_media_generation, br, fps, true);
                    }
                    Some(ControlPayload::QualityIntent(qi)) => {
                        let next_fps = if qi.max_fps >= 15 {
                            qi.max_fps.clamp(15, 144)
                        } else {
                            status_snap.lock().map(|s| s.fps).unwrap_or(initial_fps)
                        };
                        let is_auto = qi.manual_bitrate_kbps == 0;
                        let next_br = if !is_auto {
                            let capped = qi.manual_bitrate_kbps.clamp(1_000, manual_max_br_kbps);
                            manual_bitrate_cap = Some(capped);
                            capped
                        } else {
                            manual_bitrate_cap = None;
                            status_snap
                                .lock()
                                .map(|s| s.bitrate_kbps.clamp(2_000, auto_max_br_kbps))
                                .unwrap_or(initial_br_kbps)
                        };
                        let scale_pct = if qi.manual_scale_pct >= 25 {
                            qi.manual_scale_pct.clamp(25, 100)
                        } else {
                            100
                        };
                        if let Ok(mut s) = status_snap.lock() {
                            s.bitrate_kbps = next_br;
                            s.fps = next_fps;
                        }
                        net_sqc.sync_manual_bitrate(next_br);
                        if !qlink_media::sqc::is_single_loop_cc_disabled() {
                            video_sender.sync_single_loop_cc_budget(next_br);
                        } else {
                            video_sender.sync_single_loop_cc_budget(0);
                        }
                        video_sender.set_rate_hints(next_br, next_fps);
                        emit_session_event(
                            &cb_slot,
                            &serde_json::json!({
                                "type": "quality_intent",
                                "session_id": session_id,
                                "host_media_generation": host_media_generation,
                                "bitrate_kbps": next_br,
                                "fps": next_fps,
                                "scale_pct": scale_pct,
                                "allow_444": qi.allow_444,
                                "is_auto": is_auto,
                            }),
                        );
                        emit_scoped_encoder_config(&cb_slot, &session_id, host_media_generation, next_br, next_fps, false);
                        if let Ok(s) = status_snap.lock() {
                            let st = s.to_host_status(true, "quality_updated".into(), granted_role);
                            let _ = out_ctrl_tx.try_send(ControlPayload::HostStatus(st));
                        }
                    }
                    Some(ControlPayload::CodecFallback(cf)) => {
                        let next_codec = match cf.to_codec {
                            2 => "hevc",
                            _ => "h264",
                        };
                        if let Ok(mut s) = status_snap.lock() {
                            s.codec_name = next_codec.to_string();
                        }
                        emit_session_event(
                            &cb_slot,
                            &serde_json::json!({
                                "type": "codec_switch",
                                "session_id": session_id,
                                "host_media_generation": host_media_generation,
                                "codec": next_codec,
                                "reason": cf.reason,
                            }),
                        );
                        if let Ok(s) = status_snap.lock() {
                            let st = s.to_host_status(true, "codec_fallback".into(), granted_role);
                            let _ = out_ctrl_tx.try_send(ControlPayload::HostStatus(st));
                        }
                    }
                    Some(ControlPayload::Telemetry(t)) => {
                        let effective_cap = manual_bitrate_cap.unwrap_or(auto_max_br_kbps);
                        let (cur_br, cur_fps) = status_snap
                            .lock()
                            .map(|s| (s.bitrate_kbps.max(800), s.fps.clamp(15, 144)))
                            .unwrap_or((initial_br_kbps, initial_fps));
                        let live_route = peer.current_route();
                        if live_route != current_sqc_route {
                            current_sqc_route = live_route;
                            net_sqc.set_route(sqc_route_from_net(live_route));
                        }
                        let sqc_eval = evaluate_mobile_sqc(
                            &mut net_sqc,
                            &t,
                            cur_br,
                            effective_cap,
                            Instant::now(),
                        );
                        if sqc_eval.single_loop_active {
                            peer.set_dynamic_fec_floor(sqc_eval.decision.fec_ratio);
                        } else {
                            peer.set_dynamic_fec_floor(0.0);
                        }
                        video_sender.sync_single_loop_cc_budget(sqc_eval.wire_budget_for_sender);
                        // Hold explicit manual bitrate on healthy links (both LAN and clean direct Wi-Fi/WAN);
                        // only yield under sustained loss and recover promptly back to the manual target.
                        let severe_loss = t.loss_percent >= 3.0 || t.transport_loss_percent >= 5.0;
                        let hold_manual = manual_bitrate_cap.is_some()
                            && ((live_route == qlink_net::connector::RouteKind::LanDirect
                                && t.loss_percent < 1.5
                                && t.transport_loss_percent < 2.5)
                                || (!severe_loss && cur_br >= effective_cap.saturating_sub(400)));
                        let dec = peer.apply_telemetry(
                            t.loss_percent.max(t.transport_loss_percent),
                            if t.rtt_ms > 0.0 { Some(f64::from(t.rtt_ms)) } else { None },
                            effective_cap,
                            cur_br,
                            cur_fps,
                            144,
                            !is_desktop,
                        );
                        let req_idr = peer.take_idr_request();
                        let next_fps = if sqc_eval.single_loop_active
                            && sqc_eval.decision.step_down_operating_point
                            && cur_fps > 30
                        {
                            30
                        } else {
                            cur_fps
                        };
                        if !hold_manual {
                            let target_br = if manual_bitrate_cap.is_some() && !severe_loss && cur_br < effective_cap {
                                let step = ((effective_cap - cur_br) / 2).max(1_000);
                                Some((cur_br + step).min(effective_cap))
                            } else if sqc_eval.single_loop_active {
                                Some(sqc_eval.decision.video_bitrate_kbps)
                            } else {
                                dec.bitrate_kbps
                            };
                            if let Some(next_br) = target_br {
                                let clamped = next_br.clamp(1_200, effective_cap);
                                if clamped.abs_diff(cur_br) >= 400 || next_fps != cur_fps || req_idr {
                                    if let Ok(mut s) = status_snap.lock() {
                                        s.bitrate_kbps = clamped;
                                        s.fps = next_fps;
                                    }
                                    video_sender.set_rate_hints(clamped, next_fps);
                                    if sqc_eval.single_loop_active {
                                        emit_session_event(
                                            &cb_slot,
                                            &serde_json::json!({
                                                "type": "qos_budget",
                                                "session_id": session_id,
                                                "host_media_generation": host_media_generation,
                                                "route": format!("{:?}", live_route),
                                                "bitrate_kbps": clamped,
                                                "fps": next_fps,
                                                "total_budget_kbps": sqc_eval.decision.total_budget_kbps,
                                                "fec_ratio": sqc_eval.decision.fec_ratio,
                                                "sliding_rlnc_enabled": video_sender.is_sliding_rlnc_enabled(),
                                                "single_loop_cc": true,
                                                "reason": sqc_eval.decision.reason,
                                            }),
                                        );
                                    }
                                    emit_scoped_encoder_config(&cb_slot, &session_id, host_media_generation, clamped, next_fps, req_idr);
                                }
                            } else if req_idr {
                                emit_scoped_encoder_config(&cb_slot, &session_id, host_media_generation, cur_br, cur_fps, true);
                            }
                        } else if req_idr {
                            emit_scoped_encoder_config(&cb_slot, &session_id, host_media_generation, cur_br, cur_fps, true);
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
                        if clipboard_allows_receive(clipboard_mode.load(Ordering::Acquire))
                            && clip.source_id != local_device_id
                            && !clip.text.is_empty()
                        {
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

    video_tx_task.abort();
    aux_task.abort();
    peer.close();

    let mut cleared = false;
    if let Ok(mut guard) = live_session.write() {
        if guard.as_ref().is_some_and(|s| s.session_id == session_id && s.media_generation == host_media_generation) {
            *guard = None;
            cleared = true;
        }
    }
    if cleared {
        emit_host_state(&cb_slot, QLINK_HOST_STATE_READY, "session_ended");
        emit_session_event(
            &cb_slot,
            &serde_json::json!({
                "type": "session_ended",
                "session_id": session_id,
                "host_media_generation": host_media_generation,
                "viewer_name": viewer_name,
            }),
        );
    }
}

fn dispatch_input_event(
    ev: &InputEvent,
    cb_slot: &Arc<RwLock<Option<QlinkHostCallbacks>>>,
    desktop_input_cb: &DesktopInputSlot,
) {
    let Some(ref kind) = ev.event else {
        return;
    };
    if let InputKind::TextInput(t) = kind {
        if !t.content.is_empty() {
            with_host_cb(cb_slot, |cb| {
                if let Some(f) = cb.on_text_input {
                    if let Ok(c) = CString::new(t.content.as_str()) {
                        unsafe { f(cb.user_data, c.as_ptr()) };
                    }
                }
            });
        }
        return;
    }

    // Desktop Host mode: forward native mouse/keyboard/wheel events with zero allocation.
    let _ = match kind {
        InputKind::MouseAbs(m) => emit_desktop_input(
            desktop_input_cb,
            QLINK_DESKTOP_INPUT_MOUSE_ABS,
            m.x.clamp(0.0, 1.0),
            m.y.clamp(0.0, 1.0),
            0,
            0,
            false,
            None,
        ),
        InputKind::MouseRel(m) => emit_desktop_input(
            desktop_input_cb,
            QLINK_DESKTOP_INPUT_MOUSE_REL,
            0.0,
            0.0,
            m.dx,
            m.dy,
            false,
            None,
        ),
        InputKind::MouseButton(b) => emit_desktop_input(
            desktop_input_cb,
            QLINK_DESKTOP_INPUT_MOUSE_BUTTON,
            0.0,
            0.0,
            b.button as i32,
            0,
            b.pressed,
            None,
        ),
        InputKind::MouseWheel(w) => emit_desktop_input(
            desktop_input_cb,
            QLINK_DESKTOP_INPUT_MOUSE_WHEEL,
            0.0,
            0.0,
            w.dx,
            w.dy,
            false,
            None,
        ),
        InputKind::Key(k) => emit_desktop_input(
            desktop_input_cb,
            QLINK_DESKTOP_INPUT_KEY,
            0.0,
            0.0,
            k.vk_code as i32,
            k.scan_code as i32,
            k.pressed,
            None,
        ),
        _ => false,
    };
}

fn handle_host_command(
    cmd: &HostCommand,
    can_inject: bool,
    is_desktop: bool,
    status_snap: &Arc<Mutex<MobileHostStatusSnapshot>>,
    cb_slot: &Arc<RwLock<Option<QlinkHostCallbacks>>>,
    desktop_input_cb: &DesktopInputSlot,
    session_id: &str,
    host_media_generation: u64,
) {
    let max_br_kbps: u32 = if is_desktop { 60_000 } else { 16_000 };
    let max_fps_cap: u32 = if is_desktop { 144 } else { 60 };

    if cmd.action == HostActionKind::Unspecified as i32 && cmd.arg.starts_with("quality:") {
        let delta = qlink_proto::quality::parse_quality_command(&cmd.arg);
        let mut next_br = if is_desktop { 12_000u32 } else { 4_000u32 };
        let mut next_fps = 60u32;
        if let Ok(mut s) = status_snap.lock() {
            if let Some(b) = delta.bitrate {
                s.bitrate_kbps = b.clamp(800, max_br_kbps);
            }
            if let Some(f) = delta.fps {
                s.fps = f.clamp(15, max_fps_cap);
            }
            next_br = s.bitrate_kbps;
            next_fps = s.fps;
        }
        emit_session_event(
            cb_slot,
            &serde_json::json!({
                "type": "quality_intent",
                "session_id": session_id,
                "host_media_generation": host_media_generation,
                "bitrate_kbps": next_br,
                "fps": next_fps,
                "scale_pct": 100u32,
                "allow_444": false,
                "is_auto": false,
            }),
        );
        emit_scoped_encoder_config(cb_slot, session_id, host_media_generation, next_br, next_fps, true);
        return;
    }

    if can_inject {
        let _ = emit_desktop_input(
            desktop_input_cb,
            QLINK_DESKTOP_INPUT_HOST_CMD,
            0.0,
            0.0,
            cmd.action,
            0,
            cmd.enabled,
            if cmd.arg.is_empty() { None } else { Some(cmd.arg.as_str()) },
        );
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

    let workers = if is_desktop_platform(&platform) { 4 } else { 2 };
    let Ok(rt) = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(workers)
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
            device_name: if is_desktop_platform(&platform) {
                "Qlink Mac".to_string()
            } else {
                "Qlink Mobile".to_string()
            },
            platform: platform.clone(),
            capabilities: 0,
            width: if is_desktop_platform(&platform) { 1920 } else { 1080 },
            height: if is_desktop_platform(&platform) { 1080 } else { 2400 },
            fps: 60,
            bitrate_kbps: if is_desktop_platform(&platform) { 8000 } else { 4000 },
            rotation: 0,
            privacy_paused: false,
            secure_blocked: false,
            codec_name: "h264".to_string(),
            displays_json: None,
            active_display: 0,
        })),
        live_session: Arc::new(RwLock::new(None)),
        pending_approvals: Arc::new(Mutex::new(HashMap::new())),
        running: Mutex::new(None),
        audio_seq: AtomicU32::new(1),
        audio_encoder: Mutex::new(StereoAdpcmEncoder::new()),
        desktop_input_cb: Arc::new(RwLock::new(None)),
        file_root: Arc::new(Mutex::new(None)),
        allow_remote_assist: Arc::new(AtomicBool::new(true)),
        allow_file_transfer: Arc::new(AtomicBool::new(true)),
        clipboard_mode: Arc::new(AtomicU32::new(QLINK_CLIPBOARD_BIDIRECTIONAL)),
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
    let dcb_power = host.desktop_input_cb.clone();
    let live_session_fd = host.live_session.clone();
    let pending_approvals_fd = host.pending_approvals.clone();
    let agent_task = host.rt.spawn(async move {
        emit_host_state(&cb_agent, QLINK_HOST_STATE_READY, "registered");
        let power_cb: Arc<dyn Fn(String) + Send + Sync> = Arc::new(move |action: String| {
            let act_code = match action.trim().to_ascii_lowercase().as_str() {
                "reboot" | "restart" => HostActionKind::Reboot as i32,
                "shutdown" | "poweroff" => HostActionKind::Shutdown as i32,
                _ => return,
            };
            let _ = emit_desktop_input(
                &dcb_power,
                QLINK_DESKTOP_INPUT_HOST_CMD,
                0.0,
                0.0,
                act_code,
                0,
                true,
                None,
            );
        });
        let force_disconnect_cb: Arc<dyn Fn(qlink_proto::signaling::ForceDisconnect) + Send + Sync> =
            Arc::new(move |fd| {
                let evicted = evict_live_host_sessions(
                    &live_session_fd,
                    &pending_approvals_fd,
                    &fd.viewer_device_id,
                );
                tracing::warn!(
                    reason = %fd.reason,
                    viewer = %fd.viewer_device_id,
                    revoke_control = fd.revoke_control,
                    evicted,
                    "MobileHost applied Hub ForceDisconnect"
                );
            });
        let callbacks = qlink_core::host::HostAgentCallbacks {
            on_remote_power: Some(power_cb),
            on_force_disconnect: Some(force_disconnect_cb),
        };
        if let Err(e) =
            qlink_core::host::run_host_agent_with_callbacks(identity, cfg, peer_tx, callbacks).await
        {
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
    let desktop_cb_accept = host.desktop_input_cb.clone();
    let file_root_accept = host.file_root.clone();
    let allow_assist_accept = host.allow_remote_assist.clone();
    let allow_ft_accept = host.allow_file_transfer.clone();
    let clip_mode_accept = host.clipboard_mode.clone();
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
            let dcb = desktop_cb_accept.clone();
            let fr = file_root_accept.clone();
            let ara = allow_assist_accept.clone();
            let aft = allow_ft_accept.clone();
            let cm = clip_mode_accept.clone();
            rt_handle.spawn(async move {
                handle_host_peer(peer, did, ac, aa, st, ls, pa, cb, dcb, fr, ara, aft, cm).await;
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

/// Current, actually view-authorized Host media receipt. Used only to confirm
/// a session event before capture starts, never to re-label old async buffers.
#[no_mangle]
pub unsafe extern "C" fn qlink_host_media_generation(host: *mut QlinkHost) -> u64 {
    let Some(host) = host.as_ref() else { return 0; };
    host.live_session.read().ok().and_then(|g| g.as_ref().filter(|s| {
        !s.is_file_only && s.perms.has_cap(qlink_proto::capability::CAP_VIEW)
    }).map(|s| s.media_generation)).unwrap_or(0)
}

/// Scope a native captured video frame to the original Host media generation.
/// Zero means no matching permitted view or privacy pause; 1 enqueued;
/// 2 asks for one independent keyframe, negatives are invalid inputs.
#[no_mangle]
pub unsafe extern "C" fn qlink_host_push_video_nalu_v2_for_generation(
    host: *mut QlinkHost, codec: u8, keyframe: bool, rtp_ts_90k: u32,
    rotation_deg: u32, cap_delta_10us: u16, enc_delta_10us: u16,
    extra_flags: u8, data: *const u8, len: usize, media_generation: u64,
) -> i32 {
    if host.is_null() || data.is_null() || len == 0 || len > 64 * 1024 * 1024 {
        return -1;
    }
    if media_generation == 0 { return 0; }
    let host = &*host;
    // Reject stale/unpermitted input before copying. Revalidate after the copy
    // so a slow encoder copy cannot borrow a replacement queue.
    let permitted = |s: &LiveHostSession| {
        host_media_scope_matches(Some(s.media_generation), media_generation)
            && !s.is_file_only && s.perms.has_cap(qlink_proto::capability::CAP_VIEW)
    };
    if !host.live_session.read().map(|g| g.as_ref().is_some_and(&permitted)).unwrap_or(false) {
        return 0;
    }
    let bytes = std::slice::from_raw_parts(data, len).to_vec();
    let Ok(live) = host.live_session.read() else { return 0; };
    let Some(s) = live.as_ref().filter(|s| permitted(s)) else { return 0; };
    // Holding the read lease until bounded enqueue ensures the generation and
    // media queue cannot be replaced during publication.
    let display_index = {
        let Ok(mut status) = host.status.lock() else { return 0; };
        if status.privacy_paused { return 0; }
        status.rotation = rotation_deg % 360;
        status.active_display as u8
    };
    if s.video_queue.push(PendingVideoFrame {
        bytes, codec, keyframe, display_index, rtp_ts_90k,
        cap_delta_10us, enc_delta_10us, extra_flags,
    }) { 2 } else { 1 }
}

/// Scope captured Host system audio to the original permitted live session.
/// Session-local ADPCM state, sequence and sample clock must not cross clients.
#[no_mangle]
pub unsafe extern "C" fn qlink_host_push_audio_pcm_for_generation(
    host: *mut QlinkHost, sample_rate: u32, channels: u16, pcm: *const i16,
    sample_count: usize, media_generation: u64,
) -> i32 {
    if host.is_null() || pcm.is_null() || sample_rate != 48_000 || channels != 2
        || sample_count == 0 || sample_count > 16_384 || sample_count % 2 != 0 {
        return -1;
    }
    let host = &*host;
    let Ok(live) = host.live_session.read() else { return 0; };
    let Some(s) = live.as_ref().filter(|s| {
        host_media_scope_matches(Some(s.media_generation), media_generation)
            && !s.is_file_only && s.perms.has_cap(qlink_proto::capability::CAP_SYSTEM_AUDIO)
    }) else { return 0; };
    let samples = std::slice::from_raw_parts(pcm, sample_count);
    let Ok(mut enc) = s.scoped_audio_encoder.lock() else { return -2; };
    let encoded = enc.encode_packet(samples);
    let seq = s.scoped_audio_seq.fetch_add(1, Ordering::Relaxed);
    let ts_48k = s.scoped_audio_ts.fetch_add((sample_count / 2) as u32, Ordering::Relaxed);
    if s.audio_tx.send_audio_packet(MEDIA_AUDIO_ADPCM, seq, ts_48k, &encoded).is_ok() {
        1
    } else { -3 }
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
    qlink_host_push_video_nalu_v2(
        host,
        codec,
        keyframe,
        rtp_ts_90k,
        rotation_deg,
        0,
        0,
        0,
        data,
        len,
    )
}

#[no_mangle]
pub unsafe extern "C" fn qlink_host_push_video_nalu_v2(
    host: *mut QlinkHost,
    codec: u8,
    keyframe: bool,
    rtp_ts_90k: u32,
    rotation_deg: u32,
    cap_delta_10us: u16,
    enc_delta_10us: u16,
    extra_flags: u8,
    data: *const u8,
    len: usize,
) -> i32 {
    if host.is_null() || data.is_null() || len == 0 {
        return -1;
    }
    let host = &*host;
    let (paused, display_index) = host
        .status
        .lock()
        .map(|mut s| {
            s.rotation = rotation_deg % 360;
            (s.privacy_paused, s.active_display as u8)
        })
        .unwrap_or((false, 0));
    if paused {
        // Privacy mask active: drop real frame cleanly without closing session.
        return 0;
    }

    let video_queue = match host.live_session.read() {
        Ok(g) => g.as_ref().map(|s| s.video_queue.clone()),
        Err(_) => None,
    };
    let Some(vq) = video_queue else {
        return 0;
    };

    let bytes = std::slice::from_raw_parts(data, len).to_vec();
    let overflow_need_idr = vq.push(PendingVideoFrame {
        bytes,
        codec,
        keyframe,
        display_index,
        rtp_ts_90k,
        cap_delta_10us,
        enc_delta_10us,
        extra_flags,
    });
    if overflow_need_idr {
        // Return 2 to signal native encoder that queue overflowed and one clean IDR is needed.
        return 2;
    }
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
    let host = &*host;
    if !clipboard_allows_send(host.clipboard_mode.load(Ordering::Acquire)) {
        return;
    }
    let Some(text) = read_c_str(utf8_text).filter(|s| !s.is_empty()) else {
        return;
    };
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
    if let Ok(mut g) = (&*host).desktop_input_cb.write() {
        *g = None;
    }
    let boxed = Box::from_raw(host);
    boxed.rt.shutdown_background();
}

#[no_mangle]
pub unsafe extern "C" fn qlink_host_set_desktop_input_callback(
    host: *mut QlinkHost,
    user_data: *mut c_void,
    cb: QlinkHostOnDesktopInputFn,
) {
    if host.is_null() {
        return;
    }
    let host = &*host;
    if let Ok(mut g) = host.desktop_input_cb.write() {
        *g = cb.map(|f| DesktopInputCallback {
            user_data,
            cb: Some(f),
        });
    }
}

#[no_mangle]
pub unsafe extern "C" fn qlink_host_set_displays_json(
    host: *mut QlinkHost,
    displays_json_utf8: *const c_char,
    active_display: u32,
) {
    if host.is_null() {
        return;
    }
    let host = &*host;
    let json = read_c_str(displays_json_utf8).filter(|s| !s.trim().is_empty());
    let snap = {
        let Ok(mut s) = host.status.lock() else {
            return;
        };
        s.displays_json = json;
        s.active_display = active_display;
        s.clone()
    };
    if let Ok(guard) = host.live_session.read() {
        if let Some(sess) = guard.as_ref() {
            let st = snap.to_host_status(true, "displays_update".into(), sess.role);
            let _ = sess.control_tx.try_send(ControlPayload::HostStatus(st));
        }
    }
}

#[no_mangle]
pub unsafe extern "C" fn qlink_host_set_codec_name(
    host: *mut QlinkHost,
    codec_utf8: *const c_char,
) {
    if host.is_null() {
        return;
    }
    let Some(codec) = read_c_str(codec_utf8).filter(|s| !s.trim().is_empty()) else {
        return;
    };
    if let Ok(mut s) = (&*host).status.lock() {
        s.codec_name = codec.to_ascii_lowercase();
    }
}

#[no_mangle]
pub unsafe extern "C" fn qlink_host_set_file_root(
    host: *mut QlinkHost,
    root_path_utf8: *const c_char,
) {
    if host.is_null() {
        return;
    }
    // An invalid non-null UTF-8 configuration must not silently remove the
    // existing restriction. A configured but unavailable root stays denied.
    let root = if root_path_utf8.is_null() {
        None
    } else {
        let Some(path) = read_c_str(root_path_utf8) else { return; };
        if path.trim().is_empty() {
            None
        } else {
            Some(qlink_tools::file_transfer::FileRootBinding::bind(std::path::PathBuf::from(path)))
        }
    };
    *(&*host).file_root.lock().unwrap_or_else(|e| e.into_inner()) = root;
}

/// Configures runtime Host security policies:
/// - `allow_remote_assist`: whether incoming remote control sessions & desktop input are permitted
/// - `allow_file_transfer`: whether QUIC file list/download/upload is permitted
/// - `clipboard_mode`: `0=bidirectional`, `1=send_only`, `2=receive_only`, `3=disabled`
#[no_mangle]
pub unsafe extern "C" fn qlink_host_set_policy_flags(
    host: *mut QlinkHost,
    allow_remote_assist: bool,
    allow_file_transfer: bool,
    clipboard_mode: u32,
) {
    if host.is_null() {
        return;
    }
    let host = &*host;
    let mode = clipboard_mode.min(QLINK_CLIPBOARD_DISABLED);
    host.allow_remote_assist
        .store(allow_remote_assist, Ordering::Release);
    host.allow_file_transfer
        .store(allow_file_transfer, Ordering::Release);
    host.clipboard_mode.store(mode, Ordering::Release);

    let kick_handle = if let Ok(guard) = host.live_session.read() {
        if let Some(sess) = guard.as_ref() {
            let new_caps = compute_host_session_caps(
                sess.role,
                allow_remote_assist,
                allow_file_transfer,
                mode,
            );
            let is_ctrl = sess.role == SessionRole::Controller && allow_remote_assist;
            sess.perms.update_capabilities(new_caps, is_ctrl);
            if !allow_remote_assist && (!sess.is_file_only || !allow_file_transfer) {
                Some(sess.close_handle.clone())
            } else {
                None
            }
        } else {
            None
        }
    } else {
        None
    };

    if let Some(close_handle) = kick_handle {
        close_handle.close(b"remote_assist_disabled");
    }
}

const PURE_FILE_HOST_P2P_GRACE_MS: u64 = 3000;

fn pure_file_host_app_version() -> String {
    option_env!("QLINK_APP_VERSION")
        .filter(|s| !s.trim().is_empty())
        .unwrap_or("2.3.2")
        .to_string()
}

struct ActivePureFilePeer {
    id: u64,
    viewer_device_id: String,
    conn: quinn::Connection,
    task: tokio::task::AbortHandle,
}

#[derive(Default)]
struct PureFilePeerRegistry {
    stopped: bool,
    next_id: u64,
    peers: Vec<ActivePureFilePeer>,
}

impl PureFilePeerRegistry {
    fn shutdown_all(&mut self) -> Vec<ActivePureFilePeer> {
        self.stopped = true;
        std::mem::take(&mut self.peers)
    }

    fn evict_for_force_disconnect(&mut self, viewer_device_id: &str) -> Vec<ActivePureFilePeer> {
        let target = canonical_viewer_id(viewer_device_id);
        if target.is_empty() {
            return std::mem::take(&mut self.peers);
        }
        let mut evicted = Vec::new();
        let mut kept = Vec::with_capacity(self.peers.len());
        for p in std::mem::take(&mut self.peers) {
            if canonical_viewer_id(&p.viewer_device_id) == target {
                evicted.push(p);
            } else {
                kept.push(p);
            }
        }
        self.peers = kept;
        evicted
    }
}

/// Lightweight pure-file P2P QUIC host handle for Phone ↔ Phone direct file transfer (C8.1).
/// Strictly sandboxed to `file_root`, zero screen capture, zero audio/input, zero Aliyun file-body relay.
pub(crate) struct PureFileHostHandle {
    hub_ws_url: String,
    file_root: std::path::PathBuf,
    agent_task: tokio::task::JoinHandle<()>,
    accept_task: tokio::task::JoinHandle<()>,
    active_peers: Arc<Mutex<PureFilePeerRegistry>>,
}

impl PureFileHostHandle {
    pub(crate) fn matches(&self, hub_ws_url: &str, file_root: &std::path::Path) -> bool {
        self.hub_ws_url == hub_ws_url
            && self.file_root == file_root
            && !self.agent_task.is_finished()
            && !self.accept_task.is_finished()
    }

    fn shutdown(&self) {
        self.accept_task.abort();
        self.agent_task.abort();
        let active = {
            let mut reg = self.active_peers.lock().unwrap_or_else(|e| e.into_inner());
            reg.shutdown_all()
        };
        for entry in active {
            entry.conn.close(0u32.into(), b"file_host_disabled");
            entry.task.abort();
        }
    }

    pub(crate) fn stop(self) {
        self.shutdown();
    }
}

impl Drop for PureFileHostHandle {
    fn drop(&mut self) {
        self.shutdown();
    }
}

struct AbortOnDrop(tokio::task::JoinHandle<()>);
impl Drop for AbortOnDrop {
    fn drop(&mut self) {
        self.0.abort();
    }
}

async fn handle_pure_file_peer(
    mut peer: HostPeer,
    file_root: qlink_tools::file_transfer::FileRootBinding,
    os_name: String,
) {
    let hello_deadline = tokio::time::Instant::now() + Duration::from_secs(8);
    let mut got_hello = false;
    while !got_hello {
        let rem = hello_deadline.saturating_duration_since(tokio::time::Instant::now());
        if rem.is_zero() {
            peer.close();
            return;
        }
        match tokio::time::timeout(rem, peer.recv_control()).await {
            Ok(Some(msg)) => {
                if matches!(msg.payload, Some(ControlPayload::Hello(_))) {
                    got_hello = true;
                }
            }
            _ => {
                peer.close();
                return;
            }
        }
    }

    let app_version = pure_file_host_app_version();

    // Strictly reject non-tools_only (remote desktop/screen-control) connections so viewers
    // receive an immediate error instead of `auth_accepted: true` followed by a black screen.
    if !qlink_net::identity::is_file_tools_connection(&peer.conn) {
        let _ = peer
            .send_control(ControlMessage {
                seq: 1,
                ts_ms: now_ms(),
                payload: Some(ControlPayload::HostStatus(HostStatus {
                    auth_accepted: false,
                    auth_message: "对方设备当前仅开启纯文件传输，不支持远程控制画面".into(),
                    host_app_version: app_version,
                    host_os_platform: os_name,
                    ..Default::default()
                })),
            })
            .await;
        peer.close();
        return;
    }

    // Strictly require same-account identity for unattended phone-to-phone file sharing.
    if !peer.same_account {
        let _ = peer
            .send_control(ControlMessage {
                seq: 1,
                ts_ms: now_ms(),
                payload: Some(ControlPayload::HostStatus(HostStatus {
                    auth_accepted: false,
                    auth_message: "仅支持同账号设备纯 P2P 文件直连".into(),
                    host_app_version: app_version,
                    host_os_platform: os_name,
                    ..Default::default()
                })),
            })
            .await;
        peer.close();
        return;
    }

    let file_caps = qlink_proto::capability::PRESET_FILE_ONLY;
    let perms = qlink_tools::SessionToolPermissions::new_with_caps(
        file_caps,
        false,
        peer.viewer_device_id.clone(),
    );
    perms.attach_external_mask(peer.capability_mask());

    let mut ctrl_seq: u64 = 1;
    let initial_status = HostStatus {
        auth_accepted: true,
        auth_message: "ok".into(),
        protocol_version: qlink_proto::control::QLINK_PROTOCOL_VERSION_V3,
        assigned_role: SessionRole::Viewer as i32,
        host_app_version: app_version.clone(),
        host_os_platform: os_name.clone(),
        capabilities: Some(qlink_proto::control::NegotiatedCapabilities {
            granted_caps_mask: file_caps,
            grant_epoch: 1,
            ..Default::default()
        }),
        ..Default::default()
    };
    if peer
        .send_control(ControlMessage {
            seq: ctrl_seq,
            ts_ms: now_ms(),
            payload: Some(ControlPayload::HostStatus(initial_status)),
        })
        .await
        .is_err()
    {
        peer.close();
        return;
    }
    ctrl_seq += 1;

    // Pure file-only dispatcher: strictly sandboxed to `file_root`, zero video/audio/input!
    let tool_ctx = qlink_tools::ToolHostContext::default()
        .with_session_permissions(perms)
        .with_bound_file_root(file_root);
    let _aux_guard = AbortOnDrop(qlink_tools::spawn_host_tool_dispatcher_with_media(
        peer.conn.clone(),
        Arc::new(tool_ctx),
        None,
        None,
    ));

    let mut epoch: u64 = 1;
    while let Some(msg) = peer.recv_control().await {
        if matches!(msg.payload, Some(ControlPayload::BindBulk(_))) {
            epoch += 1;
            let _ = peer
                .send_control(ControlMessage {
                    seq: ctrl_seq,
                    ts_ms: now_ms(),
                    payload: Some(ControlPayload::HostStatus(HostStatus {
                        auth_accepted: true,
                        auth_message: "bind_bulk_ok".into(),
                        protocol_version: qlink_proto::control::QLINK_PROTOCOL_VERSION_V3,
                        assigned_role: SessionRole::Viewer as i32,
                        host_app_version: app_version.clone(),
                        host_os_platform: os_name.clone(),
                        capabilities: Some(qlink_proto::control::NegotiatedCapabilities {
                            granted_caps_mask: file_caps,
                            grant_epoch: epoch,
                            ..Default::default()
                        }),
                        ..Default::default()
                    })),
                })
                .await;
            ctrl_seq += 1;
        }
    }
    peer.close();
}

pub(crate) fn start_pure_file_host(
    rt: &tokio::runtime::Handle,
    identity: DeviceIdentity,
    hub_ws_url: String,
    file_root: std::path::PathBuf,
    stun_addr: Option<String>,
    device_name: String,
    os_name: String,
) -> anyhow::Result<PureFileHostHandle> {
    if hub_ws_url.trim().is_empty() {
        anyhow::bail!("missing hub_ws_url");
    }
    if file_root.as_os_str().is_empty() || file_root.to_string_lossy().contains('\0') {
        anyhow::bail!("invalid file_root");
    }
    std::fs::create_dir_all(&file_root)?;
    if !file_root.is_dir() {
        anyhow::bail!("file_root is not a directory");
    }
    // Bind once before starting the host; peers must never reopen a configured
    // pathname that may since have been replaced.
    let root_binding = qlink_tools::file_transfer::FileRootBinding::bind(file_root.clone());
    if !root_binding.is_ready() {
        anyhow::bail!("restricted file root unavailable");
    }
    if let Some(ref stun) = stun_addr {
        tracing::debug!(stun = %stun, "pure_file_host custom stun hint noted");
    }

    let (peer_tx, mut peer_rx) = mpsc::channel::<HostPeer>(16);
    let cfg = HostAgentConfig {
        hub_ws_url: hub_ws_url.clone(),
        hostname: device_name,
        os_name: os_name.clone(),
        p2p_grace: Duration::from_millis(PURE_FILE_HOST_P2P_GRACE_MS),
    };
    let active_peers = Arc::new(Mutex::new(PureFilePeerRegistry::default()));
    let peers_for_fd = Arc::clone(&active_peers);
    let agent_task = rt.spawn(async move {
        let force_disconnect_cb: Arc<dyn Fn(qlink_proto::signaling::ForceDisconnect) + Send + Sync> =
            Arc::new(move |fd| {
                let evicted = {
                    let mut reg = peers_for_fd.lock().unwrap_or_else(|e| e.into_inner());
                    reg.evict_for_force_disconnect(&fd.viewer_device_id)
                };
                let count = evicted.len();
                for entry in evicted {
                    entry.conn.close(0u32.into(), b"force_disconnected_by_hub");
                    entry.task.abort();
                }
                tracing::warn!(
                    reason = %fd.reason,
                    viewer = %fd.viewer_device_id,
                    revoke_control = fd.revoke_control,
                    evicted = count,
                    "PureFileHost applied Hub ForceDisconnect"
                );
            });
        let callbacks = qlink_core::host::HostAgentCallbacks {
            on_remote_power: None,
            on_force_disconnect: Some(force_disconnect_cb),
        };
        if let Err(e) =
            qlink_core::host::run_host_agent_with_callbacks(identity, cfg, peer_tx, callbacks).await
        {
            tracing::warn!(error = %e, "pure_file_host agent exited");
        }
    });

    let peers_for_accept = Arc::clone(&active_peers);
    let root_for_accept = root_binding;
    let os_for_accept = os_name;
    let rt_accept = rt.clone();
    let accept_task = rt.spawn(async move {
        while let Some(peer) = peer_rx.recv().await {
            let viewer_device_id = peer.viewer_device_id.clone();
            let conn = peer.conn.clone();
            let peer_id = {
                let mut reg = peers_for_accept.lock().unwrap_or_else(|e| e.into_inner());
                if reg.stopped {
                    drop(reg);
                    conn.close(0u32.into(), b"file_host_disabled");
                    peer.close();
                    break;
                }
                reg.next_id = reg.next_id.wrapping_add(1);
                reg.next_id
            };
            let root = root_for_accept.clone();
            let os = os_for_accept.clone();
            let peers_cleanup = Arc::clone(&peers_for_accept);
            let handle = rt_accept.spawn(async move {
                struct PeerUnregisterGuard {
                    registry: Arc<Mutex<PureFilePeerRegistry>>,
                    id: u64,
                }
                impl Drop for PeerUnregisterGuard {
                    fn drop(&mut self) {
                        if let Ok(mut reg) = self.registry.lock() {
                            reg.peers.retain(|p| p.id != self.id);
                        }
                    }
                }
                let _unregister = PeerUnregisterGuard {
                    registry: peers_cleanup,
                    id: peer_id,
                };
                handle_pure_file_peer(peer, root, os).await;
            });

            let mut reg = peers_for_accept.lock().unwrap_or_else(|e| e.into_inner());
            if reg.stopped {
                drop(reg);
                handle.abort();
                conn.close(0u32.into(), b"file_host_disabled");
                break;
            }
            reg.peers.retain(|p| !p.task.is_finished());
            reg.peers.push(ActivePureFilePeer {
                id: peer_id,
                viewer_device_id,
                conn,
                task: handle.abort_handle(),
            });
        }
    });

    Ok(PureFileHostHandle {
        hub_ws_url,
        file_root,
        agent_task,
        accept_task,
        active_peers,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::ffi::CStr;

    #[test]
    fn host_media_generation_receipt_rejects_no_session_and_mismatched_generation() {
        assert!(!host_media_scope_matches(None, 1));
        assert!(!host_media_scope_matches(Some(0), 0));
        assert!(!host_media_scope_matches(Some(13), 12));
        assert!(!host_media_scope_matches(Some(13), 14));
        assert!(host_media_scope_matches(Some(13), 13));
        unsafe {
            let platform = CString::new("macos").unwrap();
            let host = qlink_host_create(std::ptr::null(), platform.as_ptr());
            assert!(!host.is_null());
            // No real connection or capture. A stale/missing receipt cannot
            // modify the current Host metadata or enqueue video/audio.
            let orig_rotation = (&*host).status.lock().unwrap().rotation;
            let nalu = [0u8, 0, 0, 1, 0x65];
            let pcm = [0i16, 0, 1, 1];
            assert_eq!(qlink_host_media_generation(host), 0);
            assert_eq!(qlink_host_push_video_nalu_v2_for_generation(
                host, 1, true, 123, 90, 0, 0, 0, nalu.as_ptr(), nalu.len(), 11), 0);
            assert_eq!((&*host).status.lock().unwrap().rotation, orig_rotation);
            assert_eq!(qlink_host_push_audio_pcm_for_generation(host, 48_000, 2, pcm.as_ptr(), pcm.len(), 11), 0);
            assert_eq!(qlink_host_push_audio_pcm_for_generation(host, 44_100, 2, pcm.as_ptr(), pcm.len(), 11), -1);
            assert_eq!(qlink_host_push_video_nalu_v2_for_generation(
                host, 1, true, 123, 90, 0, 0, 0, std::ptr::null(), 1, 11), -1);
            qlink_host_destroy(host);
        }
    }

    #[test]
    fn scoped_host_encoder_event_preserves_generation_and_legacy_callback() {
        #[derive(Default)]
        struct Recorder { events: Vec<serde_json::Value>, legacy: Vec<(u32, u32, bool)> }
        unsafe extern "C" fn event(data: *mut c_void, json: *const c_char) {
            let recorder = &mut *(data as *mut Recorder);
            recorder.events.push(serde_json::from_str(CStr::from_ptr(json).to_str().unwrap()).unwrap());
        }
        unsafe extern "C" fn legacy(data: *mut c_void, br: u32, fps: u32, idr: bool) {
            (&mut *(data as *mut Recorder)).legacy.push((br, fps, idr));
        }
        let mut recorder = Recorder::default();
        let callbacks = QlinkHostCallbacks {
            user_data: &mut recorder as *mut Recorder as *mut c_void,
            on_host_state: None, on_incoming_request: None, on_session_event: Some(event),
            on_text_input: None, on_annotation_json: None, on_clipboard: None,
            on_viewer_audio_pcm: None, on_encoder_config: Some(legacy),
        };
        let slot = Arc::new(RwLock::new(Some(callbacks)));
        emit_scoped_encoder_config(&slot, "old", 21, 8000, 120, true);
        emit_scoped_encoder_config(&slot, "new", 22, 4000, 60, false);
        emit_scoped_encoder_config(&slot, "legacy", 0, 4000, 60, true);
        assert_eq!(recorder.events.len(), 2);
        assert_eq!(recorder.events[0]["session_id"], "old");
        assert_eq!(recorder.events[0]["host_media_generation"], 21);
        assert_eq!(recorder.events[0]["request_idr"], true);
        assert_eq!(recorder.events[1]["session_id"], "new");
        assert_eq!(recorder.events[1]["host_media_generation"], 22);
        assert_eq!(recorder.events[1]["request_idr"], false);
        assert_eq!(recorder.legacy, vec![(8000,120,true),(4000,60,false),(4000,60,true)]);
    }

    #[test]
    fn host_policy_flags_update_state_and_session_caps() {
        let host = unsafe {
            let plat = CString::new("macos").unwrap();
            qlink_host_create(std::ptr::null(), plat.as_ptr())
        };
        assert!(!host.is_null());
        unsafe {
            let h = &*host;
            assert!(h.allow_remote_assist.load(Ordering::Acquire));
            assert!(h.allow_file_transfer.load(Ordering::Acquire));
            assert_eq!(
                h.clipboard_mode.load(Ordering::Acquire),
                QLINK_CLIPBOARD_BIDIRECTIONAL
            );

            qlink_host_set_policy_flags(host, false, false, QLINK_CLIPBOARD_RECEIVE_ONLY);
            assert!(!h.allow_remote_assist.load(Ordering::Acquire));
            assert!(!h.allow_file_transfer.load(Ordering::Acquire));
            assert_eq!(
                h.clipboard_mode.load(Ordering::Acquire),
                QLINK_CLIPBOARD_RECEIVE_ONLY
            );

            // Out-of-range clipboard mode clamps to QLINK_CLIPBOARD_DISABLED (3)
            qlink_host_set_policy_flags(host, true, false, 99);
            assert_eq!(
                h.clipboard_mode.load(Ordering::Acquire),
                QLINK_CLIPBOARD_DISABLED
            );

            qlink_host_destroy(host);
        }

        assert!(clipboard_allows_send(QLINK_CLIPBOARD_BIDIRECTIONAL));
        assert!(clipboard_allows_receive(QLINK_CLIPBOARD_BIDIRECTIONAL));
        assert!(clipboard_allows_send(QLINK_CLIPBOARD_SEND_ONLY));
        assert!(!clipboard_allows_receive(QLINK_CLIPBOARD_SEND_ONLY));
        assert!(!clipboard_allows_send(QLINK_CLIPBOARD_RECEIVE_ONLY));
        assert!(clipboard_allows_receive(QLINK_CLIPBOARD_RECEIVE_ONLY));
        assert!(!clipboard_allows_send(QLINK_CLIPBOARD_DISABLED));
        assert!(!clipboard_allows_receive(QLINK_CLIPBOARD_DISABLED));

        let caps_no_ft = compute_host_session_caps(
            SessionRole::Controller,
            true,
            false,
            QLINK_CLIPBOARD_DISABLED,
        );
        assert_eq!(
            caps_no_ft & qlink_proto::capability::CAP_FILE_DOWNLOAD,
            0
        );
        assert_eq!(caps_no_ft & qlink_proto::capability::CAP_FILE_UPLOAD, 0);
        assert_eq!(caps_no_ft & qlink_proto::capability::CAP_CLIPBOARD, 0);
        assert_ne!(caps_no_ft & qlink_proto::capability::CAP_CONTROL, 0);
    }

    #[test]
    fn disabling_remote_assist_revokes_terminal_port_forward_and_view_caps() {
        unsafe {
            // Null host pointer must be safe no-op
            qlink_host_set_policy_flags(std::ptr::null_mut(), false, false, 0);
        }

        let caps_file_only = compute_host_session_caps(
            SessionRole::Controller,
            false,
            true,
            QLINK_CLIPBOARD_DISABLED,
        );
        assert_eq!(
            caps_file_only & qlink_proto::capability::CAP_CONTROL,
            0,
            "CAP_CONTROL must be revoked when remote assist is disabled"
        );
        assert_eq!(
            caps_file_only & qlink_proto::capability::CAP_TERMINAL,
            0,
            "CAP_TERMINAL must be revoked when remote assist is disabled"
        );
        assert_eq!(
            caps_file_only & qlink_proto::capability::CAP_PORT_FORWARD,
            0,
            "CAP_PORT_FORWARD must be revoked when remote assist is disabled"
        );
        assert_eq!(
            caps_file_only & qlink_proto::capability::CAP_VIEW,
            0,
            "CAP_VIEW must be revoked when remote assist is disabled"
        );
        assert_ne!(
            caps_file_only & qlink_proto::capability::CAP_FILE_DOWNLOAD,
            0
        );
        assert_ne!(
            caps_file_only & qlink_proto::capability::CAP_FILE_UPLOAD,
            0
        );
    }

    #[test]
    fn handle_host_command_forwards_all_desktop_actions_when_can_inject() {
        #[derive(Default)]
        struct Capture {
            events: Mutex<Vec<(i32, i32, bool, String)>>,
        }
        unsafe extern "C" fn on_input(
            ud: *mut c_void,
            kind: i32,
            _f0: f32,
            _f1: f32,
            i0: i32,
            _i1: i32,
            flag: bool,
            text_ptr: *const c_char,
        ) {
            let cap = &*(ud as *const Capture);
            let text = if text_ptr.is_null() {
                String::new()
            } else {
                CStr::from_ptr(text_ptr).to_string_lossy().into_owned()
            };
            cap.events.lock().unwrap().push((kind, i0, flag, text));
        }

        let cap = Box::new(Capture::default());
        let ud = &*cap as *const Capture as *mut c_void;
        let desktop_slot: DesktopInputSlot = Arc::new(RwLock::new(Some(DesktopInputCallback {
            user_data: ud,
            cb: Some(on_input),
        })));
        let cb_slot: Arc<RwLock<Option<QlinkHostCallbacks>>> = Arc::new(RwLock::new(None));
        let status_snap = Arc::new(Mutex::new(MobileHostStatusSnapshot {
            device_name: "Mac".into(),
            platform: "macos".into(),
            capabilities: 0,
            width: 1920,
            height: 1080,
            fps: 60,
            bitrate_kbps: 8000,
            rotation: 0,
            privacy_paused: false,
            secure_blocked: false,
            codec_name: "h264".into(),
            displays_json: None,
            active_display: 0,
        }));

        let actions = [
            (HostActionKind::LockWorkstation, true, ""),
            (HostActionKind::SetPrivacyScreen, true, "tech_grid"),
            (HostActionKind::SetHostMute, true, ""),
            (HostActionKind::SendWol, true, "AA:BB:CC:DD:EE:FF"),
            (HostActionKind::Reboot, true, ""),
            (HostActionKind::Shutdown, true, ""),
            (HostActionKind::TurnOffMonitor, true, ""),
            (HostActionKind::OpenTaskManager, true, ""),
            (HostActionKind::SetRestoreMuteOnExit, true, ""),
            (HostActionKind::SetLockOnExit, true, ""),
            (HostActionKind::SwitchDisplay, true, "1"),
            (HostActionKind::SetResolution, true, "1920x1080@60"),
            (HostActionKind::LaunchApp, true, "/System/Applications/Terminal.app"),
            (HostActionKind::SetCursorVisible, false, ""),
            (HostActionKind::ReleaseAllInput, true, ""),
            (HostActionKind::UnlockSession, true, "secret"),
        ];

        for (act, en, arg) in actions {
            let cmd = HostCommand {
                action: act as i32,
                enabled: en,
                arg: arg.to_string(),
            };
            handle_host_command(&cmd, true, true, &status_snap, &cb_slot, &desktop_slot, "synthetic", 0);
            // When can_inject == false, must NOT forward
            handle_host_command(&cmd, false, true, &status_snap, &cb_slot, &desktop_slot, "synthetic", 0);
        }

        let got = cap.events.lock().unwrap();
        assert_eq!(got.len(), actions.len());
        for (idx, (act, en, arg)) in actions.iter().enumerate() {
            assert_eq!(got[idx].0, QLINK_DESKTOP_INPUT_HOST_CMD);
            assert_eq!(got[idx].1, *act as i32);
            assert_eq!(got[idx].2, *en);
            assert_eq!(got[idx].3, *arg);
        }
    }

    static ENV_GUARD_LOCK: Mutex<()> = Mutex::new(());

    struct EnvVarGuard {
        key: &'static str,
        prev: Option<std::ffi::OsString>,
    }

    impl EnvVarGuard {
        fn set(key: &'static str, val: &str) -> Self {
            let prev = std::env::var_os(key);
            std::env::set_var(key, val);
            Self { key, prev }
        }
        fn remove(key: &'static str) -> Self {
            let prev = std::env::var_os(key);
            std::env::remove_var(key);
            Self { key, prev }
        }
    }

    impl Drop for EnvVarGuard {
        fn drop(&mut self) {
            if let Some(ref v) = self.prev {
                std::env::set_var(self.key, v);
            } else {
                std::env::remove_var(self.key);
            }
        }
    }

    #[test]
    fn net_sqc_single_loop_and_kill_switch_integration() {
        let _lock = ENV_GUARD_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let _cc_clear = EnvVarGuard::remove("QLINK_DISABLE_SINGLE_LOOP_CC");
        let _fec_clear = EnvVarGuard::remove("QLINK_FEC_MODE");

        assert_eq!(
            sqc_route_from_net(qlink_net::connector::RouteKind::LanDirect),
            qlink_media::sqc::SqcRouteKind::LanDirect
        );
        assert_eq!(
            sqc_route_from_net(qlink_net::connector::RouteKind::Ipv4P2p),
            qlink_media::sqc::SqcRouteKind::DirectP2p
        );
        assert_eq!(
            sqc_route_from_net(qlink_net::connector::RouteKind::RelayBackup),
            qlink_media::sqc::SqcRouteKind::RelayBackup
        );

        let mut sqc = qlink_media::sqc::NetSqc::new(
            qlink_media::sqc::SqcRouteKind::DirectP2p,
            12_000,
            qlink_media::tuning::TuningProfile::default(),
        );
        let t0 = Instant::now();
        let sample = qlink_proto::control::TelemetryFeedback {
            rtt_ms: 48.0,
            loss_percent: 3.0,
            transport_loss_percent: 3.0,
            telemetry_schema_ver: 2,
            one_way_delay_gradient_ms: 28.0,
            filtered_queue_delay_ms: 26.0,
            feedback_interval_ms: 40,
            ..Default::default()
        };

        let eval_active = evaluate_mobile_sqc(&mut sqc, &sample, 12_000, 24_000, t0);
        assert!(eval_active.single_loop_active);
        assert_eq!(
            eval_active.wire_budget_for_sender,
            eval_active.decision.total_budget_kbps
        );
        assert!(eval_active.wire_budget_for_sender > 0);
        assert_eq!(
            eval_active.decision.reason,
            "sqc_gradient_asymmetric_backoff"
        );

        // Live toggle QLINK_DISABLE_SINGLE_LOOP_CC=1 (must NOT be OnceLock-cached)
        {
            let _cc_off = EnvVarGuard::set("QLINK_DISABLE_SINGLE_LOOP_CC", "1");
            let eval_disabled = evaluate_mobile_sqc(
                &mut sqc,
                &sample,
                12_000,
                24_000,
                t0 + Duration::from_millis(80),
            );
            assert!(!eval_disabled.single_loop_active);
            assert_eq!(eval_disabled.wire_budget_for_sender, 0);
        }

        // Restoring env immediately re-enables single-loop CC
        let eval_restored = evaluate_mobile_sqc(
            &mut sqc,
            &sample,
            10_000,
            24_000,
            t0 + Duration::from_millis(160),
        );
        assert!(eval_restored.single_loop_active);
        assert!(eval_restored.wire_budget_for_sender > 0);
    }

    #[test]
    fn session_started_event_propagates_sliding_rlnc_and_route() {
        let _lock = ENV_GUARD_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let _fec_clear = EnvVarGuard::remove("QLINK_FEC_MODE");

        assert!(!qlink_proto::media::is_rlnc_disabled());
        let evt_on = build_session_started_event(
            "sid-1",
            "QL-VIEW-1",
            "MacViewer",
            "macos",
            true,
            SessionRole::Controller,
            qlink_net::connector::RouteKind::Ipv6Direct,
            2560,
            1440,
            120,
            16_000,
            120,
            "hevc",
            true,
            true,
        );
        assert_eq!(evt_on["type"], "session_started");
        assert_eq!(evt_on["route"], "Ipv6Direct");
        assert_eq!(evt_on["sliding_rlnc_enabled"], true);
        assert_eq!(evt_on["preferred_codec"], "hevc");

        let evt_off = build_session_started_event(
            "sid-2",
            "QL-VIEW-2",
            "LegacyViewer",
            "android",
            false,
            SessionRole::Viewer,
            qlink_net::connector::RouteKind::RelayBackup,
            1920,
            1080,
            60,
            3_500,
            60,
            "h264",
            false,
            false,
        );
        assert_eq!(evt_off["route"], "RelayBackup");
        assert_eq!(evt_off["sliding_rlnc_enabled"], false);
    }

    #[tokio::test]
    async fn pure_file_host_stop_closes_active_quic_connections_and_aborts_tasks() {
        assert_eq!(PURE_FILE_HOST_P2P_GRACE_MS, 3000);
        let ver = pure_file_host_app_version();
        assert!(!ver.is_empty() && ver != "0.1.0");

        let server_id = qlink_net::identity::DeviceIdentity::generate();
        let client_id = qlink_net::identity::DeviceIdentity::generate();
        let server_cfg = server_id
            .quic_bulk_server_config_with_mtu_and_profile_and_cc(
                Some(client_id.public_key_bytes()),
                1200,
                None,
            )
            .unwrap();
        let client_cfg = client_id
            .quic_bulk_client_config_with_mtu(Some(server_id.public_key_bytes()), 1200)
            .unwrap();
        let server_ep = quinn::Endpoint::server(
            server_cfg,
            "127.0.0.1:0".parse::<std::net::SocketAddr>().unwrap(),
        )
        .unwrap();
        let server_addr = server_ep.local_addr().unwrap();
        let client_ep =
            quinn::Endpoint::client("127.0.0.1:0".parse::<std::net::SocketAddr>().unwrap())
                .unwrap();

        let (server_conn, client_conn) = tokio::join!(
            async { server_ep.accept().await.unwrap().await.unwrap() },
            async {
                client_ep
                    .connect_with(client_cfg, server_addr, "qlink-peer")
                    .unwrap()
                    .await
                    .unwrap()
            }
        );
        assert!(qlink_net::identity::is_file_tools_connection(&server_conn));

        let peer_task = tokio::spawn(async {
            tokio::time::sleep(Duration::from_secs(60)).await;
        });
        let agent_task = tokio::spawn(async {
            tokio::time::sleep(Duration::from_secs(60)).await;
        });
        let accept_task = tokio::spawn(async {
            tokio::time::sleep(Duration::from_secs(60)).await;
        });

        let active_peers = Arc::new(Mutex::new(PureFilePeerRegistry::default()));
        {
            let mut reg = active_peers.lock().unwrap();
            reg.peers.push(ActivePureFilePeer {
                id: 1,
                viewer_device_id: "viewer-test".into(),
                conn: server_conn.clone(),
                task: peer_task.abort_handle(),
            });
        }

        let handle = PureFileHostHandle {
            hub_ws_url: "ws://127.0.0.1:0".into(),
            file_root: std::env::temp_dir(),
            agent_task,
            accept_task,
            active_peers: Arc::clone(&active_peers),
        };
        handle.stop();

        // Peer handler task must be aborted and remote client connection closed with `file_host_disabled`.
        let join_err = peer_task.await.unwrap_err();
        assert!(join_err.is_cancelled());
        let close_reason = tokio::time::timeout(Duration::from_secs(3), client_conn.closed())
            .await
            .expect("client must observe QUIC close promptly after PureFileHostHandle::stop");
        match close_reason {
            quinn::ConnectionError::ApplicationClosed(app) => {
                assert_eq!(app.reason.as_ref(), b"file_host_disabled");
            }
            other => panic!("expected ApplicationClosed(file_host_disabled), got {other:?}"),
        }
        assert!(active_peers.lock().unwrap().stopped);
        assert!(active_peers.lock().unwrap().peers.is_empty());
    }

    #[tokio::test(flavor = "current_thread")]
    async fn force_disconnect_evicts_matching_pure_file_peers_without_stopping_host() {
        let server_id = qlink_core::DeviceIdentity::generate();
        let client_id = qlink_core::DeviceIdentity::generate();
        let server_cfg = server_id
            .quic_bulk_server_config_with_mtu_and_profile_and_cc(
                Some(client_id.public_key_bytes()),
                1200,
                None,
            )
            .unwrap();
        let client_cfg = client_id
            .quic_bulk_client_config_with_mtu(Some(server_id.public_key_bytes()), 1200)
            .unwrap();
        let server_ep = quinn::Endpoint::server(
            server_cfg,
            "127.0.0.1:0".parse::<std::net::SocketAddr>().unwrap(),
        )
        .unwrap();
        let server_addr = server_ep.local_addr().unwrap();
        let client_ep =
            quinn::Endpoint::client("127.0.0.1:0".parse::<std::net::SocketAddr>().unwrap())
                .unwrap();

        let (server_a, _client_a) = tokio::join!(
            async { server_ep.accept().await.unwrap().await.unwrap() },
            async {
                client_ep
                    .connect_with(client_cfg.clone(), server_addr, "qlink-peer")
                    .unwrap()
                    .await
                    .unwrap()
            }
        );
        let (server_b, _client_b) = tokio::join!(
            async { server_ep.accept().await.unwrap().await.unwrap() },
            async {
                client_ep
                    .connect_with(client_cfg, server_addr, "qlink-peer")
                    .unwrap()
                    .await
                    .unwrap()
            }
        );

        let task_a = tokio::spawn(async { tokio::time::sleep(Duration::from_secs(60)).await });
        let task_b = tokio::spawn(async { tokio::time::sleep(Duration::from_secs(60)).await });

        let mut reg = PureFilePeerRegistry::default();
        reg.peers.push(ActivePureFilePeer {
            id: 1,
            viewer_device_id: "DEV-Alpha".into(),
            conn: server_a,
            task: task_a.abort_handle(),
        });
        reg.peers.push(ActivePureFilePeer {
            id: 2,
            viewer_device_id: "DEV-Beta".into(),
            conn: server_b,
            task: task_b.abort_handle(),
        });

        let evicted_alpha = reg.evict_for_force_disconnect(" dev-alpha ");
        assert_eq!(evicted_alpha.len(), 1);
        assert_eq!(evicted_alpha[0].id, 1);
        assert!(!reg.stopped, "ForceDisconnect must keep host alive for new peers");
        assert_eq!(reg.peers.len(), 1);
        assert_eq!(reg.peers[0].id, 2);

        let evicted_all = reg.evict_for_force_disconnect("");
        assert_eq!(evicted_all.len(), 1);
        assert_eq!(evicted_all[0].id, 2);
        assert!(!reg.stopped);
        assert!(reg.peers.is_empty());

        task_a.abort();
        task_b.abort();
    }

    #[test]
    fn evict_live_host_sessions_clears_matching_pending_approvals() {
        let live_session = RwLock::new(None);
        let pending_approvals = Mutex::new(HashMap::new());
        let (tx_a, mut rx_a) = oneshot::channel();
        let (tx_b, mut rx_b) = oneshot::channel();
        {
            let mut map = pending_approvals.lock().unwrap();
            map.insert(
                "sess-a".into(),
                PendingApproval {
                    viewer_device_id: "DEV-A".into(),
                    tx: tx_a,
                },
            );
            map.insert(
                "sess-b".into(),
                PendingApproval {
                    viewer_device_id: "DEV-B".into(),
                    tx: tx_b,
                },
            );
        }

        assert_eq!(
            evict_live_host_sessions(&live_session, &pending_approvals, "dev-a"),
            1
        );
        assert_eq!(rx_a.try_recv().unwrap(), (false, SessionRole::Viewer));
        assert!(rx_b.try_recv().is_err());

        assert_eq!(
            evict_live_host_sessions(&live_session, &pending_approvals, ""),
            1
        );
        assert_eq!(rx_b.try_recv().unwrap(), (false, SessionRole::Viewer));
    }
}
