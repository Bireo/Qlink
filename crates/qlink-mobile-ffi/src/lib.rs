#![recursion_limit = "256"]

//! Universal C-ABI FFI crate (`qlink-mobile-ffi`) exposing `qlink-core` to:
//! - Android (Kotlin + Jetpack Compose via `libqlink_mobile_ffi.so` + JNI)
//! - iOS (Swift + SwiftUI via `QlinkCore.xcframework` + `include/qlink_mobile.h`)
//!
//! Owns an internal multi-threaded Tokio runtime, performs Free-First 4-Tier connectivity
//! (LAN -> Public IPv6 -> IPv4 P2P -> Backup Relay), reconstructs RS-FEC H.264/H.265 frames
//! in 0 RTT, decodes 48kHz stereo IMA-ADPCM audio into ready-to-play PCM i16 buffers, and
//! provides non-blocking UI-thread-safe input injection.

use qlink_core::viewer::{ViewerConnectOptions, ViewerSession};
use qlink_core::{DeviceIdentity, RouteKind};
use qlink_media::audio::{
    StereoAdpcmEncoder, AUDIO_CHANNELS, AUDIO_SAMPLE_RATE,
};
use qlink_proto::control::{
    AnnotationEvent, AnnotationOp, AnnotationPoint, ClipboardSync, ControlPayload, GamepadState,
    InputEvent, InputKind, KeyEvent, MouseButton, MouseMoveAbs, MouseMoveRel, MouseWheel,
    RequestIdr, TextInput,
};
use std::collections::HashMap;
use std::ffi::{c_char, c_void, CStr, CString};
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tokio::sync::mpsc;

pub const QLINK_STATE_CONNECTING: i32 = 0;
pub const QLINK_STATE_CONNECTED: i32 = 1;
pub const QLINK_STATE_DISCONNECTED: i32 = 2;
pub const QLINK_STATE_ERROR: i32 = 3;

pub const QLINK_ROUTE_LAN_DIRECT: i32 = 0;
pub const QLINK_ROUTE_IPV6_DIRECT: i32 = 1;
pub const QLINK_ROUTE_IPV4_P2P: i32 = 2;
pub const QLINK_ROUTE_RELAY_BACKUP: i32 = 3;

pub type QlinkOnStateFn =
    Option<unsafe extern "C" fn(*mut c_void, i32, *const c_char, *const c_char)>;
pub type QlinkOnVideoFrameFn =
    Option<unsafe extern "C" fn(*mut c_void, u8, bool, u32, u32, *const u8, usize)>;
pub type QlinkOnAudioPcmFn =
    Option<unsafe extern "C" fn(*mut c_void, u32, u16, *const i16, usize)>;
pub type QlinkOnTelemetryFn =
    Option<unsafe extern "C" fn(*mut c_void, f32, f32, f32, u32, i32)>;
pub type QlinkOnEventJsonFn = Option<unsafe extern "C" fn(*mut c_void, *const c_char)>;

#[derive(Clone, Copy)]
struct EventCallbackSlot {
    user_data: usize,
    cb: QlinkOnEventJsonFn,
}

#[repr(C)]
#[derive(Clone, Copy)]
pub struct QlinkCallbacks {
    pub user_data: *mut c_void,
    pub on_state: QlinkOnStateFn,
    pub on_video_frame: QlinkOnVideoFrameFn,
    pub on_audio_pcm: QlinkOnAudioPcmFn,
    pub on_telemetry: QlinkOnTelemetryFn,
}

// Safety: caller guarantees `user_data` and callback pointers remain valid until after `qlink_client_disconnect` / `destroy`.
unsafe impl Send for QlinkCallbacks {}
unsafe impl Sync for QlinkCallbacks {}

enum OutboundCmd {
    Input(InputEvent),
    HostCommand(qlink_proto::control::HostCommand),
    QualityIntent(qlink_proto::control::QualityIntent),
    CodecFallback(qlink_proto::control::CodecFallback),
    Annotation(AnnotationEvent),
    AuthResponse(qlink_proto::control::AuthResponse),
    Clipboard(String),
    MicPcm(Vec<i16>),
    RequestIdr,
    Disconnect,
}

#[derive(Default)]
struct MotionState {
    latest_mouse_abs: Option<(f32, f32)>,
    accum_mouse_rel: (i32, i32),
    latest_gamepad: [Option<GamepadState>; 4],
}

#[derive(Default)]
struct MotionCoalescer {
    state: Mutex<MotionState>,
    notify: tokio::sync::Notify,
}

impl MotionCoalescer {
    fn set_mouse_abs(&self, x: f32, y: f32) {
        if let Ok(mut g) = self.state.lock() {
            g.latest_mouse_abs = Some((x.clamp(0.0, 1.0), y.clamp(0.0, 1.0)));
        }
        self.notify.notify_one();
    }

    fn add_mouse_rel(&self, dx: i32, dy: i32) {
        if dx == 0 && dy == 0 {
            return;
        }
        if let Ok(mut g) = self.state.lock() {
            g.accum_mouse_rel.0 = g.accum_mouse_rel.0.saturating_add(dx);
            g.accum_mouse_rel.1 = g.accum_mouse_rel.1.saturating_add(dy);
        }
        self.notify.notify_one();
    }

    fn set_gamepad(&self, st: GamepadState) {
        let idx = (st.slot as usize).min(3);
        if let Ok(mut g) = self.state.lock() {
            g.latest_gamepad[idx] = Some(st);
        }
        self.notify.notify_one();
    }

    fn drain_mouse(&self) -> (Option<(f32, f32)>, (i32, i32)) {
        if let Ok(mut g) = self.state.lock() {
            let abs = g.latest_mouse_abs.take();
            let rel = std::mem::replace(&mut g.accum_mouse_rel, (0, 0));
            (abs, rel)
        } else {
            (None, (0, 0))
        }
    }

    fn drain_gamepads(&self) -> [Option<GamepadState>; 4] {
        if let Ok(mut g) = self.state.lock() {
            std::mem::take(&mut g.latest_gamepad)
        } else {
            [None, None, None, None]
        }
    }
}

async fn flush_pending_mouse(
    session: &ViewerSession,
    motion: &MotionCoalescer,
    reliable: bool,
    host_supports_fast_mouse: &std::sync::atomic::AtomicBool,
    pending_tail: &mut Option<(u32, f32, f32)>,
    last_reliable_sent: &mut Instant,
) -> anyhow::Result<Option<Duration>> {
    let (mut abs_opt, (rdx, rdy)) = motion.drain_mouse();
    let mut next_tail_delay: Option<Duration> = None;
    // Causal click/wheel guarantee: if the latest move was just sent via unreliable 0-RTT datagram
    // and is still awaiting its 30ms stationary tail flush, promote it onto the reliable stream
    // right before the click/wheel so packet loss or Host queue ordering NEVER causes a stale click!
    if reliable && abs_opt.is_none() {
        if let Some((_tail_seq, tx, ty)) = pending_tail.take() {
            abs_opt = Some((tx, ty));
        }
    }
    if let Some((x, y)) = abs_opt {
        let seq = session.next_mouse_seq();
        if reliable {
            *pending_tail = None;
            *last_reliable_sent = Instant::now();
            session
                .send_input(InputEvent {
                    event: Some(InputKind::MouseAbs(MouseMoveAbs { x, y, seq })),
                })
                .await?;
        } else {
            let can_fast = host_supports_fast_mouse.load(std::sync::atomic::Ordering::Acquire);
            let sent_fast = if can_fast {
                match session.send_mouse_abs_fast_with_seq(seq, x, y) {
                    Ok(()) => true,
                    Err(_) => {
                        host_supports_fast_mouse.store(false, std::sync::atomic::Ordering::Release);
                        false
                    }
                }
            } else {
                false
            };
            if sent_fast {
                // 30ms stationary tail-packet guarantees cursor lands at exact final coordinate on WAN/5G!
                *pending_tail = Some((seq, x, y));
                next_tail_delay = Some(Duration::from_millis(30));
            } else if last_reliable_sent.elapsed() >= Duration::from_millis(16) {
                *pending_tail = None;
                *last_reliable_sent = Instant::now();
                session
                    .send_input(InputEvent {
                        event: Some(InputKind::MouseAbs(MouseMoveAbs { x, y, seq })),
                    })
                    .await?;
            } else {
                *pending_tail = Some((seq, x, y));
                let rem = Duration::from_millis(16).saturating_sub(last_reliable_sent.elapsed());
                next_tail_delay = Some(rem.max(Duration::from_millis(1)));
            }
        }
    }
    if rdx != 0 || rdy != 0 {
        session
            .send_input(InputEvent {
                event: Some(InputKind::MouseRel(MouseMoveRel { dx: rdx, dy: rdy })),
            })
            .await?;
    }
    Ok(next_tail_delay)
}

enum PtyOutbound {
    Write(Vec<u8>),
    Resize(u16, u16),
    Close,
}

struct ActivePtySession {
    tx: mpsc::Sender<PtyOutbound>,
    task: tokio::task::JoinHandle<()>,
}

struct ActiveSession {
    #[allow(dead_code)]
    hub_ws_url: String,
    target_device_id: String,
    #[allow(dead_code)]
    raw_target_device_id: String,
    #[allow(dead_code)]
    force_relay: bool,
    cmd_tx: mpsc::Sender<OutboundCmd>,
    motion: Arc<MotionCoalescer>,
    pending_challenge: Arc<Mutex<Option<qlink_proto::control::AuthChallenge>>>,
    live_cb: Arc<Mutex<Option<QlinkCallbacks>>>,
    live_conn: Arc<Mutex<Option<quinn::Connection>>>,
    live_session_id: Arc<Mutex<Option<String>>>,
    live_path_epoch: Arc<Mutex<Option<Arc<std::sync::atomic::AtomicU64>>>>,
    live_latency: Arc<Mutex<Option<Arc<Mutex<qlink_media::telemetry::SegmentedLatencyTracker>>>>>,
    link_coord: Arc<Mutex<qlink_media::link_coordinator::LinkCoordinator>>,
    task: tokio::task::JoinHandle<()>,
    tx_task: Option<tokio::task::JoinHandle<()>>,
}

struct CachedFileSession {
    target_device_id: String,
    hub_ws_url: String,
    force_relay: bool,
    bound_path_epoch: u64,
    session: ViewerSession,
}

pub const QLINK_CODEC_MASK_H264: u32 = 1 << 0;
pub const QLINK_CODEC_MASK_HEVC: u32 = 1 << 1;

#[derive(Clone, Copy, Debug)]
struct MobileVideoCaps {
    codec_mask: u32,
    max_width: u32,
    max_height: u32,
    max_fps: u32,
}

impl Default for MobileVideoCaps {
    fn default() -> Self {
        Self {
            codec_mask: QLINK_CODEC_MASK_H264,
            max_width: 2560,
            max_height: 1440,
            max_fps: 120,
        }
    }
}

impl MobileVideoCaps {
    fn advertised_codecs(self) -> Vec<i32> {
        let mut out = Vec::with_capacity(2);
        if (self.codec_mask & QLINK_CODEC_MASK_HEVC) != 0 {
            out.push(qlink_proto::control::VideoCodec::H265 as i32);
        }
        out.push(qlink_proto::control::VideoCodec::H264 as i32);
        out
    }

    fn accepts_wire_codec(self, codec: u8) -> bool {
        if codec == qlink_proto::control::VideoCodec::H264 as u8 {
            true
        } else if codec == qlink_proto::control::VideoCodec::H265 as u8 {
            (self.codec_mask & QLINK_CODEC_MASK_HEVC) != 0
        } else {
            false
        }
    }
}

pub struct QlinkClient {
    rt: tokio::runtime::Runtime,
    identity: DeviceIdentity,
    active: Mutex<Option<ActiveSession>>,
    assist_code: Arc<Mutex<Option<String>>>,
    allow_pure_relay: Arc<std::sync::atomic::AtomicBool>,
    video_caps: Arc<Mutex<MobileVideoCaps>>,
    thermal_level: Arc<std::sync::atomic::AtomicU32>,
    /// 0 = SubbandAec3 software DSP, 1 = Native platform hardware DSP passthrough (iOS VoiceProcessingIO / Android AcousticEchoCanceler).
    audio_dsp_mode: Arc<std::sync::atomic::AtomicU32>,
    file_cache: Arc<tokio::sync::Mutex<Option<CachedFileSession>>>,
    event_cb: Arc<std::sync::RwLock<Option<EventCallbackSlot>>>,
    active_pty: Mutex<Option<ActivePtySession>>,
    port_forwards: Mutex<HashMap<u16, qlink_tools::port_forward::PortForwardHandle>>,
    latest_snap: Arc<Mutex<Option<serde_json::Value>>>,
    work_dir: Arc<Mutex<Option<std::path::PathBuf>>>,
    #[allow(dead_code)]
    auto_test_running: Arc<std::sync::atomic::AtomicBool>,
    #[allow(dead_code)]
    auto_test_cancel: Arc<std::sync::atomic::AtomicBool>,
    #[allow(dead_code)]
    auto_test_status: Arc<Mutex<String>>,
}

fn emit_event_json(
    slot: &Arc<std::sync::RwLock<Option<EventCallbackSlot>>>,
    value: &serde_json::Value,
) {
    // Hold the read guard ACROSS the foreign C callback so `qlink_client_set_event_callback(null)`
    // and `qlink_client_destroy` (which take `.write()`) deterministically drain all in-flight
    // event callbacks before caller frees `user_data` (eliminating cross-thread UAF / 0xc0000374).
    let Ok(guard) = slot.read() else {
        return;
    };
    if let Some(EventCallbackSlot {
        user_data,
        cb: Some(f),
    }) = *guard
    {
        if let Ok(c_json) = CString::new(value.to_string()) {
            unsafe {
                f(user_data as *mut c_void, c_json.as_ptr());
            }
        }
    }
}

fn route_code(r: RouteKind) -> i32 {
    match r {
        RouteKind::LanDirect => QLINK_ROUTE_LAN_DIRECT,
        RouteKind::Ipv6Direct => QLINK_ROUTE_IPV6_DIRECT,
        RouteKind::Ipv4P2p => QLINK_ROUTE_IPV4_P2P,
        RouteKind::RelayBackup => QLINK_ROUTE_RELAY_BACKUP,
    }
}

fn with_live_cb<F: FnOnce(&QlinkCallbacks)>(live_cb: &Arc<Mutex<Option<QlinkCallbacks>>>, f: F) {
    if let Ok(guard) = live_cb.lock() {
        if let Some(cb) = guard.as_ref() {
            f(cb);
        }
    }
}

fn emit_state(live_cb: &Arc<Mutex<Option<QlinkCallbacks>>>, code: i32, route: &str, detail: &str) {
    with_live_cb(live_cb, |cb| {
        if let Some(f) = cb.on_state {
            let c_route = CString::new(route).unwrap_or_default();
            let c_detail = CString::new(detail).unwrap_or_default();
            unsafe {
                f(cb.user_data, code, c_route.as_ptr(), c_detail.as_ptr());
            }
        }
    });
}

fn canonical_device_id(raw: &str) -> String {
    raw.chars()
        .filter(|c| c.is_ascii_alphanumeric())
        .map(|c| c.to_ascii_uppercase())
        .collect()
}

unsafe fn read_c_str(ptr: *const c_char) -> Option<String> {
    if ptr.is_null() {
        return None;
    }
    CStr::from_ptr(ptr).to_str().ok().map(str::to_owned)
}

fn stop_active_session(old: ActiveSession) {
    // Synchronously invalidate callback pointers BEFORE aborting task or returning to caller
    // (guarantees zero Use-After-Free on caller `user_data`), while `client.active` lock is NOT held
    // (eliminating any possible AB-BA deadlock if a callback calls `qlink_client_request_idr` etc.!).
    if let Ok(mut cb_guard) = old.live_cb.lock() {
        *cb_guard = None;
    }
    if let Ok(mut conn_guard) = old.live_conn.lock() {
        if let Some(conn) = conn_guard.take() {
            conn.close(0u32.into(), b"client disconnect");
        }
    }
    let _ = old.cmd_tx.try_send(OutboundCmd::Disconnect);
    if let Some(tx_task) = old.tx_task {
        tx_task.abort();
    }
    old.task.abort();
}

fn try_send_cmd(client: &QlinkClient, cmd: OutboundCmd) {
    let tx_opt = {
        let guard = client.active.lock().unwrap_or_else(|e| e.into_inner());
        guard.as_ref().map(|a| a.cmd_tx.clone())
    };
    if let Some(tx) = tx_opt {
        let _ = tx.try_send(cmd);
    }
}

fn with_motion<F: FnOnce(&MotionCoalescer)>(client: *mut QlinkClient, f: F) {
    if client.is_null() {
        return;
    }
    let client = unsafe { &*client };
    let motion_opt = {
        let guard = client.active.lock().unwrap_or_else(|e| e.into_inner());
        guard.as_ref().map(|a| a.motion.clone())
    };
    if let Some(motion) = motion_opt {
        f(&motion);
    }
}

#[no_mangle]
pub unsafe extern "C" fn qlink_client_create(identity_path_utf8: *const c_char) -> *mut QlinkClient {
    let rt = match tokio::runtime::Builder::new_multi_thread()
        .worker_threads(4)
        .enable_all()
        .build()
    {
        Ok(rt) => rt,
        Err(_) => return std::ptr::null_mut(),
    };

    let identity = match read_c_str(identity_path_utf8).filter(|s| !s.is_empty()) {
        Some(path) => match DeviceIdentity::load_or_create(Path::new(&path)) {
            Ok(id) => id,
            Err(_) => DeviceIdentity::generate(),
        },
        None => DeviceIdentity::generate(),
    };

    // Warm public STUN DNS cache asynchronously at client creation so the very first mobile
    // connection starts with 0ms DNS latency instead of cold-resolving on the critical path.
    rt.spawn(async {
        let _ = qlink_net::connector::resolve_stun_pool(
            None,
            qlink_net::connector::DEFAULT_PUBLIC_STUN_HOSTS,
        )
        .await;
    });

    Box::into_raw(Box::new(QlinkClient {
        rt,
        identity,
        active: Mutex::new(None),
        assist_code: Arc::new(Mutex::new(None)),
        allow_pure_relay: Arc::new(std::sync::atomic::AtomicBool::new(true)),
        video_caps: Arc::new(Mutex::new(MobileVideoCaps::default())),
        thermal_level: Arc::new(std::sync::atomic::AtomicU32::new(0)),
        audio_dsp_mode: Arc::new(std::sync::atomic::AtomicU32::new(0)),
        file_cache: Arc::new(tokio::sync::Mutex::new(None)),
        event_cb: Arc::new(std::sync::RwLock::new(None)),
        active_pty: Mutex::new(None),
        port_forwards: Mutex::new(HashMap::new()),
        latest_snap: Arc::new(Mutex::new(None)),
        work_dir: Arc::new(Mutex::new(None)),
        auto_test_running: Arc::new(std::sync::atomic::AtomicBool::new(false)),
        auto_test_cancel: Arc::new(std::sync::atomic::AtomicBool::new(false)),
        auto_test_status: Arc::new(Mutex::new(
            r#"{"running":false,"stage_idx":0,"stage_total":10,"stage_id":"","stage_name":"就绪","progress_pct":0}"#.to_string(),
        )),
    }))
}

/// M-07 / SEC-03: Signs a canonical `/api/devices/bind` Proof-of-Possession JSON payload
/// (`{"public_key_hex":"...","bind_timestamp":...,"bind_signature_hex":"..."}`) using the
/// mobile client's Ed25519 device identity. Returns written length (>0) or -1 on error.
#[no_mangle]
pub unsafe extern "C" fn qlink_client_sign_bind_device_json(
    client: *const QlinkClient,
    account_id_utf8: *const c_char,
    out_buf: *mut c_char,
    out_cap: usize,
) -> i32 {
    if client.is_null() || out_buf.is_null() || out_cap < 16 {
        return -1;
    }
    let client = &*client;
    let Some(account_id) = read_c_str(account_id_utf8).filter(|s| !s.trim().is_empty()) else {
        return -1;
    };
    let ts = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs();
    let msg = qlink_net::identity::canonical_bind_device_message(
        account_id.trim(),
        &client.identity.device_id,
        ts,
    );
    let sig = client.identity.sign(msg.as_bytes());
    let encode_hex = |bytes: &[u8]| -> String {
        let mut s = String::with_capacity(bytes.len() * 2);
        for b in bytes {
            use std::fmt::Write as _;
            let _ = write!(&mut s, "{b:02x}");
        }
        s
    };
    let json = serde_json::json!({
        "public_key_hex": encode_hex(&client.identity.public_key_bytes()),
        "bind_timestamp": ts,
        "bind_signature_hex": encode_hex(&sig),
    })
    .to_string();
    let bytes = json.as_bytes();
    if bytes.len() + 1 > out_cap {
        return -1;
    }
    std::ptr::copy_nonoverlapping(bytes.as_ptr(), out_buf as *mut u8, bytes.len());
    *out_buf.add(bytes.len()) = 0;
    bytes.len() as i32
}

/// M3 OS network change hook for Android (`ConnectivityManager.NetworkCallback`) and
/// iOS (`NWPathMonitor`): immediately wakes Qlink's `netmon` watcher and invalidates relay netcheck cache.
#[no_mangle]
pub unsafe extern "C" fn qlink_client_notify_network_changed() {
    qlink_net::netcheck::invalidate_netcheck_cache();
    let _ = qlink_net::netmon::notify_network_changed(
        qlink_net::netmon::NetworkChangeSource::MobileFfi,
    );
}

/// Configures whether pure server relay fallback and force-relay are permitted (default: true).
#[no_mangle]
pub unsafe extern "C" fn qlink_client_set_allow_pure_relay(client: *mut QlinkClient, allow: bool) {
    if client.is_null() {
        return;
    }
    let client = &*client;
    client
        .allow_pure_relay
        .store(allow, std::sync::atomic::Ordering::Release);
}

/// Pre-supplies or clears (empty/NULL) the remote assistance code for upcoming or active connections.
#[no_mangle]
pub unsafe extern "C" fn qlink_client_set_assist_code(
    client: *mut QlinkClient,
    code_utf8: *const c_char,
) {
    if client.is_null() {
        return;
    }
    let client = &*client;
    let cleaned = read_c_str(code_utf8)
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());
    if let Ok(mut g) = client.assist_code.lock() {
        *g = cleaned;
    }
}

/// Submits an assistance code interactively in response to an `auth_challenge` event.
/// Returns 0 if a pending challenge proof was dispatched immediately, or 1 if stored for next connect, <0 on error.
#[no_mangle]
pub unsafe extern "C" fn qlink_client_submit_assist_code(
    client: *mut QlinkClient,
    code_utf8: *const c_char,
) -> i32 {
    if client.is_null() {
        return -1;
    }
    let Some(code) = read_c_str(code_utf8)
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
    else {
        return -2;
    };
    let client = &*client;
    if let Ok(mut g) = client.assist_code.lock() {
        *g = Some(code.clone());
    }
    let ch_opt = {
        let guard = client.active.lock().unwrap_or_else(|e| e.into_inner());
        guard.as_ref().and_then(|a| {
            a.pending_challenge
                .lock()
                .ok()
                .and_then(|cg| cg.clone())
                .map(|ch| (a.cmd_tx.clone(), ch))
        })
    };
    if let Some((tx, challenge)) = ch_opt {
        let resp = qlink_advanced::assist_auth::answer_challenge(&challenge, &code);
        let _ = tx.try_send(OutboundCmd::AuthResponse(resp));
        0
    } else {
        1
    }
}

#[no_mangle]
pub unsafe extern "C" fn qlink_client_set_event_callback(
    client: *mut QlinkClient,
    user_data: *mut c_void,
    cb: QlinkOnEventJsonFn,
) {
    if client.is_null() {
        return;
    }
    let client = &*client;
    if let Ok(mut guard) = client.event_cb.write() {
        *guard = cb.map(|f| EventCallbackSlot {
            user_data: user_data as usize,
            cb: Some(f),
        });
    }
}

#[no_mangle]
pub unsafe extern "C" fn qlink_client_device_id(
    client: *const QlinkClient,
    out_buf: *mut c_char,
    out_cap: usize,
) -> i32 {
    if client.is_null() || out_buf.is_null() || out_cap == 0 {
        return -1;
    }
    let client = &*client;
    let bytes = client.identity.device_id.as_bytes();
    if bytes.len() + 1 > out_cap {
        return -1;
    }
    std::ptr::copy_nonoverlapping(bytes.as_ptr(), out_buf as *mut u8, bytes.len());
    *out_buf.add(bytes.len()) = 0;
    bytes.len() as i32
}

#[no_mangle]
pub unsafe extern "C" fn qlink_client_connect(
    client: *mut QlinkClient,
    hub_ws_url: *const c_char,
    target_device_id: *const c_char,
    stun_addr_opt: *const c_char,
    force_relay: bool,
    callbacks: QlinkCallbacks,
) -> i32 {
    qlink_client_connect_ex(
        client,
        hub_ws_url,
        target_device_id,
        stun_addr_opt,
        force_relay,
        false,
        callbacks,
    )
}

#[no_mangle]
pub unsafe extern "C" fn qlink_client_connect_ex(
    client: *mut QlinkClient,
    hub_ws_url: *const c_char,
    target_device_id: *const c_char,
    stun_addr_opt: *const c_char,
    force_relay: bool,
    relay_assist: bool,
    callbacks: QlinkCallbacks,
) -> i32 {
    if client.is_null() {
        return -1;
    }
    let client = &*client;
    let Some(hub_ws_url) = read_c_str(hub_ws_url).filter(|s| !s.is_empty()) else {
        return -2;
    };
    let Some(target_device_id) = read_c_str(target_device_id).filter(|s| !s.is_empty()) else {
        return -3;
    };
    let stun_addr_spec = read_c_str(stun_addr_opt).filter(|s| !s.is_empty());

    // Stop any previous session cleanly: release `client.active` lock BEFORE invalidating `live_cb`
    // so an in-flight callback calling `qlink_client_request_idr` / `send_*` can NEVER AB-BA deadlock!
    let prev = {
        let mut guard = client.active.lock().unwrap_or_else(|e| e.into_inner());
        guard.take()
    };
    if let Some(old) = prev {
        stop_active_session(old);
    }

    let (cmd_tx, cmd_rx) = mpsc::channel::<OutboundCmd>(512);
    let motion = Arc::new(MotionCoalescer::default());
    let pending_challenge: Arc<Mutex<Option<qlink_proto::control::AuthChallenge>>> =
        Arc::new(Mutex::new(None));
    let identity = client.identity.clone();
    let live_cb = Arc::new(Mutex::new(Some(callbacks)));
    let live_conn: Arc<Mutex<Option<quinn::Connection>>> = Arc::new(Mutex::new(None));
    let live_session_id: Arc<Mutex<Option<String>>> = Arc::new(Mutex::new(None));
    let live_path_epoch: Arc<Mutex<Option<Arc<std::sync::atomic::AtomicU64>>>> =
        Arc::new(Mutex::new(None));
    let live_latency: Arc<
        Mutex<Option<Arc<Mutex<qlink_media::telemetry::SegmentedLatencyTracker>>>>,
    > = Arc::new(Mutex::new(None));
    let link_coord = Arc::new(Mutex::new(
        qlink_media::link_coordinator::LinkCoordinator::new(
            qlink_media::link_coordinator::RouteBudgetKind::DirectP2p,
            24_000,
        ),
    ));
    let task_cb = live_cb.clone();
    let task_conn = live_conn.clone();
    let task_session_id = live_session_id.clone();
    let task_path_epoch = live_path_epoch.clone();
    let task_latency = live_latency.clone();
    let task_link_coord = link_coord.clone();
    let task_event_cb = client.event_cb.clone();
    let task_latest_snap = client.latest_snap.clone();
    let task_assist_code = client.assist_code.clone();
    let task_video_caps = client.video_caps.clone();
    let task_thermal = client.thermal_level.clone();
    let allow_pure_relay = client
        .allow_pure_relay
        .load(std::sync::atomic::Ordering::Acquire);
    let task_pending_ch = pending_challenge.clone();
    let task_cmd_tx = cmd_tx.clone();
    let task_motion = motion.clone();
    let local_device_id = client.identity.device_id.clone();
    let hub_for_active = hub_ws_url.clone();
    let raw_target_for_active = target_device_id.clone();
    let target_for_active = canonical_device_id(&target_device_id);
    let rt_handle = client.rt.handle().clone();

    let task = client.rt.spawn(async move {
        let cmd_rx_shared = Arc::new(tokio::sync::Mutex::new(cmd_rx));
        let user_disconnected = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let mut reconnect_attempts = 0u32;
        let mut last_route_label: &str = "";

        loop {
            if user_disconnected.load(std::sync::atomic::Ordering::Acquire) {
                break;
            }
            if reconnect_attempts == 0 {
                emit_state(&task_cb, QLINK_STATE_CONNECTING, "", "正在连接服务器...");
            } else {
                emit_state(
                    &task_cb,
                    QLINK_STATE_CONNECTING,
                    "",
                    &format!("网络波动，正在自动重连 ({reconnect_attempts}/5)..."),
                );
            }

            // Resolve STUN hostname (e.g. "stun.miwifi.com:3478") via DNS so mobile P2P never
            // silently drops the caller's STUN server!
            let stun_addr = match stun_addr_spec.as_deref() {
                Some(spec) => qlink_net::connector::resolve_relay_addr(spec).await,
                None => None,
            };
            let effective_relay_assist = relay_assist && !force_relay;
            let session = ViewerSession::connect_with_policy(
                &identity,
                ViewerConnectOptions {
                    hub_ws_url: hub_ws_url.clone(),
                    stun_addr,
                    target_device_id: target_device_id.clone(),
                    force_relay,
                    p2p_grace: Duration::from_millis(4500),
                },
                effective_relay_assist,
                allow_pure_relay,
            )
            .await;

            let mut session = match session {
                Ok(s) => s,
                Err(e) => {
                    let err_low = e.to_string().to_ascii_lowercase();
                    let non_retryable = err_low.contains("rejected")
                        || err_low.contains("unauthorized")
                        || err_low.contains("forbidden")
                        || err_low.contains("403")
                        || err_low.contains("401");
                    if !non_retryable
                        && reconnect_attempts > 0
                        && reconnect_attempts < 5
                        && !user_disconnected.load(std::sync::atomic::Ordering::Acquire)
                    {
                        reconnect_attempts += 1;
                        let base_ms = (500u64.saturating_mul(1u64 << (reconnect_attempts as u32).saturating_sub(1).min(4))).min(8_000);
                        let jitter = 75 + (std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap_or_default().subsec_nanos() as u64 % 51);
                        tokio::time::sleep(Duration::from_millis((base_ms * jitter) / 100)).await;
                        continue;
                    }
                    emit_state(&task_cb, QLINK_STATE_ERROR, "", &e.to_string());
                    return;
                }
            };

            if let Ok(mut g) = task_conn.lock() {
                *g = Some(session.conn.clone());
            }
            if let Ok(mut g) = task_session_id.lock() {
                *g = Some(session.session_id.clone());
            }
            if let Ok(mut g) = task_path_epoch.lock() {
                *g = Some(session.path_epoch_handle());
            }
            if let Ok(mut g) = task_latency.lock() {
                *g = Some(session.latency_tracker());
            }
            let route = session.path.route;
            if let Ok(mut coord) = task_link_coord.lock() {
                let b_route = if route.is_lan() {
                    qlink_media::link_coordinator::RouteBudgetKind::LanDirect
                } else if route.is_relay() {
                    qlink_media::link_coordinator::RouteBudgetKind::RelayBackup
                } else {
                    qlink_media::link_coordinator::RouteBudgetKind::DirectP2p
                };
                coord.set_route(b_route);
            }
            let connected_route_label = if effective_relay_assist && !route.is_relay() {
                format!("{} (中转辅助)", route.label())
            } else {
                route.label().to_string()
            };
            last_route_label = route.label();
            let host_ip_str = session.conn.remote_address().ip().to_string();
            let client_ip_str = session
                .conn
                .local_ip()
                .map(|ip| ip.to_string())
                .unwrap_or_else(|| "auto".into());
            emit_state(&task_cb, QLINK_STATE_CONNECTED, &connected_route_label, &target_device_id);

            let mut video_rx = session.take_video_rx();
            let Some(mut audio_rx) = session.take_audio_rx() else {
                emit_state(&task_cb, QLINK_STATE_ERROR, "", "audio channel unavailable");
                continue;
            };
            let mut ctrl_rx = session.take_control_rx();
            let session = Arc::new(session);

            // M5: Advertise hardware-probed mobile codecs ([H265, H264] when HW HEVC is verified,
            // F3 + F8: Record connected route decision in both dev_telemetry and flight_recorder
            // so mobile diagnostic zips always include route/RTT/peer context.
            {
                let init_rtt_ms = session.conn.rtt().as_secs_f64() * 1000.0;
                let init_remote = session.conn.remote_address().to_string();
                let init_route = session.path.route;
                qlink_media::diagnostics::dev_telemetry().emit(
                    "INFO",
                    "CONNECTED",
                    "net.route",
                    "decision",
                    "ok",
                    0,
                    "",
                    &session.session_id,
                    &serde_json::json!({
                        "route": init_route.label(),
                        "remote_addr": init_remote,
                        "rtt_ms": (init_rtt_ms * 10.0).round() / 10.0,
                        "is_relay": init_route.is_relay(),
                        "relay_assist": effective_relay_assist && !init_route.is_relay(),
                        "path_epoch": session.path_epoch(),
                    })
                    .to_string(),
                );
                qlink_media::diagnostics::record_diag(
                    qlink_media::diagnostics::DiagCategory::PathSwitch,
                    "mobile_session_connected",
                    format!(
                        "route={} remote={} rtt={:.1}ms relay_assist={}",
                        init_route.label(),
                        init_remote,
                        init_rtt_ms,
                        effective_relay_assist && !init_route.is_relay()
                    ),
                );
            }
            // else [H264]) and physical display bounds so Host never overshoots mobile screen pixels.
            {
                let hello_session = session.clone();
                let caps_snap = task_video_caps
                    .lock()
                    .map(|g| *g)
                    .unwrap_or_default();
                rt_handle.spawn(async move {
                    let _ = hello_session
                        .send_control(ControlPayload::Hello(qlink_proto::control::Hello {
                            client_version: "2.0.0-mobile".into(),
                            platform: if cfg!(target_os = "ios") {
                                "ios".into()
                            } else {
                                "android".into()
                            },
                            codecs: caps_snap.advertised_codecs(),
                            supports_444: false,
                            max_fps: caps_snap.max_fps.clamp(30, 144),
                            max_width: caps_snap.max_width.clamp(640, 4096),
                            max_height: caps_snap.max_height.clamp(480, 4096),
                            protocol_version: 2,
                            supports_hw_cursor_passthrough: false,
                            supports_nv12_srv_shader: false,
                            supports_fast_input_v2: true,
                            hevc_444_decode: false,
                            requested_role: qlink_proto::control::SessionRole::Controller as i32,
                            sender_name: "mobile-viewer".into(),
                            supports_opus_audio: true,
                            capabilities: Some(qlink_proto::control::NegotiatedCapabilities {
                                protocol_ver: qlink_proto::capability::UNIFIED_CAP_PROTOCOL_VER,
                                supports_final_frame_ack: false,
                                bulk: Some(qlink_proto::control::BulkCapabilities::default()),
                                requested_preset: qlink_proto::control::CapabilityPreset::Full
                                    as i32,
                                granted_caps_mask: 0,
                                grant_epoch: 0,
                                hw_low_latency_decode: true,
                            }),
                        }))
                        .await;
                });
            }

            // Dedicated high-priority outbound sender task:
            // Completely decoupled from synchronous JNI/Swift video/audio callbacks, with causal
            // latest-motion flushing right before any click/wheel event, negotiated 0-RTT mouse
            // datagrams with 30ms stationary reliable tail flush, and automatic legacy fallback!
            let host_supports_fast_mouse = Arc::new(std::sync::atomic::AtomicBool::new(false));
            let tx_fast_mouse_ok = host_supports_fast_mouse.clone();
            let tx_session = session.clone();
            let tx_local_id = local_device_id.clone();
            let tx_motion = task_motion.clone();
            let tx_cmd_rx = cmd_rx_shared.clone();
            let tx_user_disc = user_disconnected.clone();
            let outbound_task = rt_handle.spawn(async move {
                let mut rx = tx_cmd_rx.lock().await;
                let mut mic_seq = 1u32;
                let mut mic_adpcm = StereoAdpcmEncoder::new();
                let mut clip_seq = 1u64;
                let mut last_clip_sent_at = Instant::now() - Duration::from_secs(2);
                let mut last_clip_hash: u64 = 0;
                let mut last_idr_sent = Instant::now() - Duration::from_secs(2);
                let mut pending_tail: Option<(u32, f32, f32)> = None;
                let mut last_reliable_mouse = Instant::now() - Duration::from_secs(1);
                let tail_sleep = tokio::time::sleep(Duration::from_secs(86400));
                tokio::pin!(tail_sleep);
                loop {
                    tokio::select! {
                        biased;
                        cmd = rx.recv() => {
                            match cmd {
                                Some(OutboundCmd::Input(mut ev)) => {
                                    if let Some(InputKind::MouseAbs(ref mut m)) = ev.event {
                                        m.seq = tx_session.next_mouse_seq();
                                        pending_tail = None;
                                        last_reliable_mouse = Instant::now();
                                    }
                                    if matches!(
                                        ev.event,
                                        Some(InputKind::MouseButton(_)) | Some(InputKind::MouseWheel(_))
                                    ) {
                                        if flush_pending_mouse(
                                            &tx_session,
                                            &tx_motion,
                                            true,
                                            &tx_fast_mouse_ok,
                                            &mut pending_tail,
                                            &mut last_reliable_mouse,
                                        )
                                        .await
                                        .is_err()
                                        {
                                            break;
                                        }
                                    }
                                    if tx_session.send_input(ev).await.is_err() {
                                        break;
                                    }
                                }
                                Some(OutboundCmd::HostCommand(hc)) => {
                                    let _ = tx_session.send_control(ControlPayload::HostCommand(hc)).await;
                                }
                                Some(OutboundCmd::QualityIntent(qi)) => {
                                    let _ = tx_session.send_control(ControlPayload::QualityIntent(qi)).await;
                                }
                                Some(OutboundCmd::CodecFallback(cf)) => {
                                    let _ = tx_session.send_control(ControlPayload::CodecFallback(cf)).await;
                                }
                                Some(OutboundCmd::Annotation(ann)) => {
                                    let _ = tx_session.send_control(ControlPayload::Annotation(ann)).await;
                                }
                                Some(OutboundCmd::AuthResponse(resp)) => {
                                    let _ = tx_session.send_control(ControlPayload::AuthResponse(resp)).await;
                                }
                                Some(OutboundCmd::Clipboard(mut text)) => {
                                    // Guard Stream 0 against UIPasteboard / IME clipboard suggestion storms.
                                    if text.len() > 32 * 1024 {
                                        let mut cut = 32 * 1024;
                                        while cut > 0 && !text.is_char_boundary(cut) {
                                            cut -= 1;
                                        }
                                        text.truncate(cut);
                                    }
                                    let mut h: u64 = 0xcbf29ce484222325;
                                    for b in text.as_bytes() {
                                        h ^= u64::from(*b);
                                        h = h.wrapping_mul(0x100000001b3);
                                    }
                                    if h == last_clip_hash && last_clip_sent_at.elapsed() < Duration::from_millis(500) {
                                        continue;
                                    }
                                    last_clip_hash = h;
                                    last_clip_sent_at = Instant::now();
                                    clip_seq = clip_seq.wrapping_add(1);
                                    let _ = tx_session.send_control(ControlPayload::Clipboard(ClipboardSync {
                                        seq: clip_seq,
                                        text,
                                        source_id: tx_local_id.clone(),
                                    })).await;
                                }
                                Some(OutboundCmd::MicPcm(pcm)) => {
                                    let adpcm = mic_adpcm.encode_packet(&pcm);
                                    let ts_48k = mic_seq.wrapping_mul(960);
                                    let _ = tx_session.send_mic_packet(mic_seq, ts_48k, &adpcm);
                                    mic_seq = mic_seq.wrapping_add(1);
                                }
                                Some(OutboundCmd::RequestIdr) => {
                                    if last_idr_sent.elapsed() >= Duration::from_millis(350) {
                                        last_idr_sent = Instant::now();
                                        let _ = tx_session.send_control(ControlPayload::RequestIdr(RequestIdr {
                                            last_received_frame_id: 0,
                                        })).await;
                                    }
                                }
                                Some(OutboundCmd::Disconnect) | None => {
                                    tx_user_disc.store(true, std::sync::atomic::Ordering::Release);
                                    tx_session.close();
                                    break;
                                }
                            }
                        }
                        _ = &mut tail_sleep, if pending_tail.is_some() => {
                            if let Some((seq, x, y)) = pending_tail.take() {
                                last_reliable_mouse = Instant::now();
                                if tx_session
                                    .send_input(InputEvent {
                                        event: Some(InputKind::MouseAbs(MouseMoveAbs { x, y, seq })),
                                    })
                                    .await
                                    .is_err()
                                {
                                    break;
                                }
                            }
                            tail_sleep.as_mut().reset(tokio::time::Instant::now() + Duration::from_secs(86400));
                        }
                        _ = tx_motion.notify.notified() => {
                            match flush_pending_mouse(
                                &tx_session,
                                &tx_motion,
                                false,
                                &tx_fast_mouse_ok,
                                &mut pending_tail,
                                &mut last_reliable_mouse,
                            )
                            .await
                            {
                                Ok(Some(delay)) => {
                                    tail_sleep.as_mut().reset(tokio::time::Instant::now() + delay);
                                }
                                Ok(None) => {}
                                Err(_) => break,
                            }
                            for gp in tx_motion.drain_gamepads().into_iter().flatten() {
                                if tx_session.send_input(InputEvent { event: Some(InputKind::Gamepad(gp)) }).await.is_err() {
                                    return;
                                }
                            }
                        }
                    }
                }
            });

            let mut stats_tick = tokio::time::interval(Duration::from_millis(500));
            let mut audio_drain_tick = tokio::time::interval(Duration::from_millis(20));
            audio_drain_tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
            let connected_at = Instant::now();
            let mut last_stats = Instant::now();
            let mut last_frame_at: Option<Instant> = None;
            let mut max_frame_gap_ms: f32 = 0.0;
            let mut frames = 0u64;
            let mut bytes = 0u64;
            let mut total_rx_bytes = 0u64;
            let mut fec_rec = 0u32;
            let mut last_capture_mode = "DXGI".to_string();
            let mut last_codec_name = "H264".to_string();
            let mut last_active_w = 0u32;
            let mut last_active_h = 0u32;
            let mut last_active_br = 0u32;
            let mut last_active_fps = 0u32;
            let mut last_encoder_name = String::new();
            let init_qpath = session.conn.stats().path;
            let mut prev_lost_pkts = init_qpath.lost_packets;
            let mut prev_sent_pkts = init_qpath.sent_packets;
            let mut auth_rejected = false;
            let mut audio_rx_dec = qlink_media::audio_jitter::OrderedAudioReceiver::new();

            loop {
                tokio::select! {
                    ctrl = ctrl_rx.recv() => {
                        let Some(msg) = ctrl else { break };
                        match msg.payload {
                            Some(ControlPayload::AuthChallenge(ch)) => {
                                if let Ok(mut g) = task_pending_ch.lock() {
                                    *g = Some(ch.clone());
                                }
                                let preset = task_assist_code.lock().ok().and_then(|g| g.clone());
                                if let Some(code) = preset {
                                    let resp = qlink_advanced::assist_auth::answer_challenge(&ch, &code);
                                    let _ = task_cmd_tx.try_send(OutboundCmd::AuthResponse(resp));
                                } else {
                                    emit_event_json(&task_event_cb, &serde_json::json!({
                                        "type": "auth_challenge",
                                        "required": ch.required,
                                    }));
                                }
                            }
                            Some(ControlPayload::HostStatus(st)) => {
                                host_supports_fast_mouse.store(
                                    st.supports_fast_mouse,
                                    std::sync::atomic::Ordering::Release,
                                );
                                // Enable dedicated high-priority QUIC input stream (`STREAM_INPUT_V2`, prio +10)
                                // so mobile IME text, Backspace/Enter, and touch/mouse NEVER HOL-block behind
                                // Stream 0 clipboard / telemetry / RequestIdr traffic!
                                if (st.supports_fast_input_v2 || st.protocol_version >= 2)
                                    && !session.is_fast_input_v2_active()
                                {
                                    let s_v2 = session.clone();
                                    rt_handle.spawn(async move {
                                        let _ = s_v2.enable_fast_input_v2().await;
                                    });
                                }
                                if st.auth_accepted {
                                    if let Ok(mut g) = task_pending_ch.lock() {
                                        *g = None;
                                    }
                                } else {
                                    auth_rejected = true;
                                    emit_event_json(&task_event_cb, &serde_json::json!({
                                        "type": "auth_rejected",
                                        "message": st.auth_message,
                                    }));
                                }
                                if !st.capture_mode.is_empty() {
                                    last_capture_mode = st.capture_mode.clone();
                                }
                                if !st.codec_name.is_empty() {
                                    last_codec_name = st.codec_name.clone();
                                }
                                if st.active_width > 0 && st.active_height > 0 {
                                    last_active_w = st.active_width;
                                    last_active_h = st.active_height;
                                }
                                if st.active_bitrate_kbps > 0 {
                                    last_active_br = st.active_bitrate_kbps;
                                }
                                if st.active_fps > 0 {
                                    last_active_fps = st.active_fps;
                                }
                                if !st.encoder_name.is_empty() {
                                    last_encoder_name = st.encoder_name.clone();
                                }
                                let displays_val: serde_json::Value = serde_json::from_str(&st.displays_json)
                                    .unwrap_or_else(|_| serde_json::json!([]));
                                emit_event_json(&task_event_cb, &serde_json::json!({
                                    "type": "host_status",
                                    "auth_accepted": st.auth_accepted,
                                    "auth_message": st.auth_message,
                                    "privacy_screen_active": st.privacy_screen_active,
                                    "privacy_mode": st.privacy_mode,
                                    "host_muted": st.host_muted,
                                    "gamepad_driver_ready": st.gamepad_driver_ready,
                                    "active_display": st.active_display,
                                    "capture_mode": last_capture_mode,
                                    "codec_name": last_codec_name,
                                    "displays": displays_val,
                                    "supports_fast_mouse": st.supports_fast_mouse,
                                    "active_fps": last_active_fps,
                                    "active_bitrate_kbps": last_active_br,
                                    "active_width": last_active_w,
                                    "active_height": last_active_h,
                                    "encoder_name": last_encoder_name,
                                    "encoder_hw": st.encoder_hw,
                                    "vdd_status": st.vdd_status,
                                    "vdd_backend": st.vdd_backend,
                                    "vdd_solo_active": st.vdd_solo_active,
                                }));
                            }
                            Some(ControlPayload::Clipboard(clip)) => {
                                if clip.source_id != local_device_id {
                                    emit_event_json(&task_event_cb, &serde_json::json!({
                                        "type": "clipboard",
                                        "text": clip.text,
                                        "seq": clip.seq,
                                    }));
                                }
                            }
                            Some(ControlPayload::Rumble(r)) => {
                                emit_event_json(&task_event_cb, &serde_json::json!({
                                    "type": "rumble",
                                    "slot": r.slot,
                                    "large_motor": r.left_motor,
                                    "small_motor": r.right_motor,
                                }));
                            }
                            Some(ControlPayload::Cursor(c)) => {
                                emit_event_json(&task_event_cb, &serde_json::json!({
                                    "type": "cursor_shape",
                                    "shape_id": c.shape_id,
                                    "visible": c.visible,
                                    "hot_x": c.hot_x,
                                    "hot_y": c.hot_y,
                                    "width": c.width,
                                    "height": c.height,
                                }));
                            }
                            _ => {}
                        }
                    }
                    v = video_rx.recv() => {
                        let Some(first_frame) = v else { break };
                        let mut batch = vec![first_frame];
                        for _ in 0..32 {
                            match video_rx.try_recv() {
                                Ok(next) => {
                                    if next.keyframe {
                                        batch.clear();
                                    }
                                    batch.push(next);
                                }
                                Err(_) => break,
                            }
                        }
                        let caps_now = task_video_caps.lock().map(|g| *g).unwrap_or_default();
                        for frame in batch {
                            if !caps_now.accepts_wire_codec(frame.codec) {
                                // Only pass codecs advertised by this mobile device (H.264, and HEVC when HW probed).
                                let _ = task_cmd_tx.try_send(OutboundCmd::RequestIdr);
                                continue;
                            }
                            frames += 1;
                            let now_f = Instant::now();
                            if let Some(prev_f) = last_frame_at {
                                let gap_ms = now_f.saturating_duration_since(prev_f).as_secs_f32() * 1000.0;
                                if gap_ms > max_frame_gap_ms {
                                    max_frame_gap_ms = gap_ms;
                                }
                            }
                            last_frame_at = Some(now_f);
                            let flen = frame.data.len() as u64;
                            bytes += flen;
                            total_rx_bytes = total_rx_bytes.saturating_add(flen);
                            if frame.recovered_by_fec {
                                fec_rec = fec_rec.saturating_add(1);
                            }
                            LAST_VIDEO_FRAME_ID.store(frame.frame_id, std::sync::atomic::Ordering::Relaxed);
                            LAST_VIDEO_FRAME_FLAGS.store(frame.flags, std::sync::atomic::Ordering::Relaxed);
                            with_live_cb(&task_cb, |cb| {
                                if let Some(f) = cb.on_video_frame {
                                    unsafe {
                                        f(
                                            cb.user_data,
                                            frame.codec,
                                            frame.keyframe,
                                            frame.frame_id,
                                            frame.rtp_ts_90k,
                                            frame.data.as_ptr(),
                                            frame.data.len(),
                                        );
                                    }
                                }
                            });
                        }
                    }
                    a = audio_rx.recv() => {
                        let Some(pkt) = a else { continue };
                        total_rx_bytes = total_rx_bytes.saturating_add(pkt.payload.len() as u64);
                        let now = Instant::now();
                        let playable = audio_rx_dec.push_packet(
                            pkt.kind,
                            pkt.seq,
                            pkt.timestamp_48k,
                            &pkt.payload,
                            now,
                        );
                        if !playable.is_empty() {
                            with_live_cb(&task_cb, |cb| {
                                if let Some(f) = cb.on_audio_pcm {
                                    for chunk in &playable {
                                        unsafe {
                                            f(
                                                cb.user_data,
                                                AUDIO_SAMPLE_RATE,
                                                AUDIO_CHANNELS,
                                                chunk.as_ptr(),
                                                chunk.len(),
                                            );
                                        }
                                    }
                                }
                            });
                        }
                    }
                    _ = audio_drain_tick.tick(), if audio_rx_dec.buffered() > 0 => {
                        let playable = audio_rx_dec.drain_ready(Instant::now());
                        if !playable.is_empty() {
                            with_live_cb(&task_cb, |cb| {
                                if let Some(f) = cb.on_audio_pcm {
                                    for chunk in &playable {
                                        unsafe {
                                            f(
                                                cb.user_data,
                                                AUDIO_SAMPLE_RATE,
                                                AUDIO_CHANNELS,
                                                chunk.as_ptr(),
                                                chunk.len(),
                                            );
                                        }
                                    }
                                }
                            });
                        }
                    }
                    _ = stats_tick.tick() => {
                        let secs = last_stats.elapsed().as_secs_f32();
                        if secs >= 0.45 {
                            if connected_at.elapsed() >= Duration::from_secs(15) {
                                reconnect_attempts = 0;
                            }
                            let rtt_ms = session.conn.rtt().as_secs_f32() * 1000.0;
                            let raw_fps = frames as f32 / secs;
                            let kbps = (bytes as f32 * 8.0) / (secs * 1000.0);
                            let qpath = session.conn.stats().path;
                            let _ = qpath.lost_packets.saturating_sub(prev_lost_pkts);
                            let _ = qpath.sent_packets.saturating_sub(prev_sent_pkts);
                            prev_lost_pkts = qpath.lost_packets;
                            prev_sent_pkts = qpath.sent_packets;
                            let nm = session.net_metrics();
                            // Smooth HUD FPS using the 1.0s sliding window `nm.present_fps` when active
                            // (bounded by `active_fps + 5`), eliminating 0.5s 5G burst whipsaw (`2 <-> 124fps`)!
                            let fps_cap = if last_active_fps > 0 {
                                (last_active_fps + 5) as f32
                            } else {
                                144.0
                            };
                            let fps = if nm.present_fps > 0 && frames > 0 {
                                (nm.present_fps as f32).min(fps_cap)
                            } else {
                                raw_fps.min(fps_cap)
                            };
                            // Use TRUE Host->Viewer downlink shard loss instead of Viewer's tiny uplink ACK stream.
                            let loss_pct = nm.transport_loss_percent;
                            let lat = session
                                .latency_tracker()
                                .lock()
                                .map(|lt| lt.snapshot())
                                .unwrap_or_default();
                            // Report ongoing freeze duration when 0 frames arrived in this tick,
                            // instead of resetting `max_frame_gap_ms` to 0.0 and hiding blackouts!
                            if frames == 0 {
                                if let Some(prev_f) = last_frame_at {
                                    let ongoing_ms = prev_f.elapsed().as_secs_f32() * 1000.0;
                                    if ongoing_ms > max_frame_gap_ms {
                                        max_frame_gap_ms = ongoing_ms;
                                    }
                                }
                            }
                            let bpp = if last_active_w > 0 && last_active_h > 0 && fps > 0.5 {
                                (kbps * 1000.0) / (last_active_w as f32 * last_active_h as f32 * fps)
                            } else {
                                0.0
                            };
                            let frame_delay_ms = rtt_ms + if fps > 1.0 { (1000.0 / fps).min(40.0) * 0.35 } else { 8.0 };
                            with_live_cb(&task_cb, |cb| {
                                if let Some(f) = cb.on_telemetry {
                                    unsafe {
                                        f(
                                            cb.user_data,
                                            rtt_ms,
                                            fps,
                                            kbps,
                                            fec_rec,
                                            route_code(route),
                                        );
                                    }
                                }
                            });
                            if let Ok(mut coord) = task_link_coord.lock() {
                                let kbps_u32 = kbps.max(0.0).round() as u32;
                                let est_bw = if route.is_lan() {
                                    kbps_u32.saturating_mul(3).max(120_000)
                                } else if route.is_relay() {
                                    kbps_u32.saturating_add(3_000).max(8_000)
                                } else if rtt_ms < 45.0 {
                                    kbps_u32.saturating_mul(3).max(60_000)
                                } else {
                                    kbps_u32.saturating_mul(2).max(24_000)
                                };
                                coord.update_delta_rtt(est_bw, kbps_u32, f64::from(rtt_ms), Instant::now());
                            }
                            let th_now = task_thermal.load(std::sync::atomic::Ordering::Relaxed);
                            session.set_thermal_level(th_now);
                            let snap_payload = serde_json::json!({
                                "type": "telemetry_ex",
                                "session_id": session.session_id,
                                "rtt_ms": rtt_ms,
                                "frame_delay_ms": frame_delay_ms,
                                "fps": fps,
                                "rendered_fps": nm.present_fps,
                                "kbps": kbps,
                                "loss_pct": loss_pct,
                                "transport_loss_pct": loss_pct,
                                "fec_unrec_pct": nm.fec_unrecoverable_percent,
                                "fec_unrec_frames": nm.fec_unrecoverable_frames,
                                "local_drop_frames": nm.local_drop_frames,
                                "fec_recovered": fec_rec,
                                "jitter_ms": lat.present_jitter_p99_ms,
                                "cap_p50_ms": lat.cap_p50_ms,
                                "cap_p99_ms": lat.cap_p99_ms,
                                "enc_p50_ms": lat.enc_p50_ms,
                                "enc_p99_ms": lat.enc_p99_ms,
                                "net_fec_p50_ms": lat.net_fec_p50_ms,
                                "net_fec_p99_ms": lat.net_fec_p99_ms,
                                "dec_p50_ms": lat.dec_p50_ms,
                                "dec_p99_ms": lat.dec_p99_ms,
                                "present_p50_ms": lat.present_p50_ms,
                                "present_p99_ms": lat.present_p99_ms,
                                "bytes_rx_total": total_rx_bytes,
                                "connected_secs": connected_at.elapsed().as_secs(),
                                "route_code": route_code(route),
                                "route": if effective_relay_assist && !route.is_relay() {
                                    format!("{} (中转辅助)", route.label())
                                } else {
                                    route.label().to_string()
                                },
                                "path_epoch": session.path_epoch(),
                                "is_relay_only": route.is_relay(),
                                "relay_assisted_p2p": effective_relay_assist && !route.is_relay(),
                                "host_ip": host_ip_str,
                                "client_ip": client_ip_str,
                                "codec": last_codec_name,
                                "capture_mode": last_capture_mode,
                                "active_width": last_active_w,
                                "active_height": last_active_h,
                                "active_bitrate_kbps": last_active_br,
                                "active_fps": last_active_fps,
                                "encoder_name": last_encoder_name,
                                "bpp": bpp,
                                "max_frame_gap_ms": (max_frame_gap_ms * 10.0).round() / 10.0,
                                "fast_input_v2": session.is_fast_input_v2_active(),
                                "cwnd_bytes": qpath.cwnd,
                                "congestion_events": qpath.congestion_events,
                                "mtu": qpath.current_mtu,
                                "thermal_level": th_now,
                            });
                            if let Ok(mut ls) = task_latest_snap.lock() {
                                *ls = Some(snap_payload.clone());
                            }
                            if qlink_media::stage7_log::is_enabled() {
                                qlink_media::stage7_log::record_decision_json(
                                    "viewer_snapshot",
                                    "MobileViewer",
                                    &snap_payload.to_string(),
                                );
                            }
                            qlink_media::diagnostics::dev_telemetry().emit(
                                if loss_pct >= 8.0 || nm.local_drop_frames > 0 || nm.fec_unrecoverable_frames > 0 || max_frame_gap_ms >= 300.0 { "WARN" } else { "INFO" },
                                "CONNECTED",
                                "conn_snapshot",
                                "mobile_1hz",
                                "ok",
                                0,
                                "",
                                &session.session_id,
                                &snap_payload.to_string(),
                            );
                            if max_frame_gap_ms >= 300.0 || nm.fec_unrecoverable_frames > 0 || nm.local_drop_frames > 0 {
                                qlink_media::diagnostics::record_diag(
                                    qlink_media::diagnostics::DiagCategory::Telemetry,
                                    "mobile_stutter_or_drop",
                                    format!(
                                        "gap={:.0}ms fps={:.1} rtt={:.1}ms loss={:.2}% unr={} local_drop={} br={}kbps",
                                        max_frame_gap_ms,
                                        fps,
                                        rtt_ms,
                                        loss_pct,
                                        nm.fec_unrecoverable_frames,
                                        nm.local_drop_frames,
                                        last_active_br
                                    ),
                                );
                            }
                            emit_event_json(&task_event_cb, &snap_payload);
                            frames = 0;
                            bytes = 0;
                            fec_rec = 0;
                            max_frame_gap_ms = 0.0;
                            last_stats = Instant::now();
                        }
                    }
                }
            }

            outbound_task.abort();
            let _ = outbound_task.await;
            if let Ok(mut g) = task_conn.lock() {
                *g = None;
            }
            if let Ok(mut g) = task_session_id.lock() {
                *g = None;
            }
            if let Ok(mut g) = task_latency.lock() {
                *g = None;
            }
            let close_reason_str = session
                .conn
                .close_reason()
                .map(|r| r.to_string())
                .unwrap_or_default();
            let replaced_by_newer = close_reason_str.contains("replaced by newer session");
            let host_kicked = close_reason_str.contains("disconnected by host")
                || close_reason_str.contains("kicked")
                || replaced_by_newer;
            session.close();

            if host_kicked {
                emit_state(
                    &task_cb,
                    QLINK_STATE_DISCONNECTED,
                    last_route_label,
                    if replaced_by_newer {
                        "当前会话已被新连接接管"
                    } else {
                        "被控端已主动断开远控"
                    },
                );
                return;
            }
            if user_disconnected.load(std::sync::atomic::Ordering::Acquire)
                || auth_rejected
                || reconnect_attempts >= 5
            {
                break;
            }
            reconnect_attempts += 1;
            let base_ms = (500u64.saturating_mul(1u64 << (reconnect_attempts as u32).saturating_sub(1).min(4))).min(8_000);
            let jitter = 75 + (std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap_or_default().subsec_nanos() as u64 % 51);
            tokio::time::sleep(Duration::from_millis((base_ms * jitter) / 100)).await;
        }

        emit_state(&task_cb, QLINK_STATE_DISCONNECTED, last_route_label, "Closed");
    });

    let replaced = {
        let mut guard = client.active.lock().unwrap_or_else(|e| e.into_inner());
        guard.replace(ActiveSession {
            hub_ws_url: hub_for_active,
            target_device_id: target_for_active,
            raw_target_device_id: raw_target_for_active,
            force_relay,
            cmd_tx,
            motion,
            pending_challenge,
            live_cb,
            live_conn,
            live_session_id,
            live_path_epoch,
            live_latency,
            link_coord,
            task,
            tx_task: None,
        })
    };
    if let Some(old) = replaced {
        stop_active_session(old);
    }
    0
}

fn push_input(client: *mut QlinkClient, kind: InputKind) {
    if client.is_null() {
        return;
    }
    let client = unsafe { &*client };
    try_send_cmd(client, OutboundCmd::Input(InputEvent { event: Some(kind) }));
}

#[no_mangle]
pub unsafe extern "C" fn qlink_client_send_mouse_abs(client: *mut QlinkClient, x: f32, y: f32) {
    if !x.is_finite() || !y.is_finite() {
        return;
    }
    with_motion(client, |m| m.set_mouse_abs(x, y));
}

#[no_mangle]
pub unsafe extern "C" fn qlink_client_send_mouse_rel(client: *mut QlinkClient, dx: i32, dy: i32) {
    with_motion(client, |m| m.add_mouse_rel(dx, dy));
}

#[no_mangle]
pub unsafe extern "C" fn qlink_client_send_mouse_button(
    client: *mut QlinkClient,
    button: u32,
    pressed: bool,
) {
    push_input(
        client,
        InputKind::MouseButton(MouseButton {
            button,
            pressed,
            input_seq: 0,
        }),
    );
}

#[no_mangle]
pub unsafe extern "C" fn qlink_client_send_mouse_wheel(client: *mut QlinkClient, dx: i32, dy: i32) {
    push_input(client, InputKind::MouseWheel(MouseWheel { dx, dy }));
}

#[no_mangle]
pub unsafe extern "C" fn qlink_client_send_key(
    client: *mut QlinkClient,
    vk_code: u32,
    scan_code: u32,
    pressed: bool,
) {
    push_input(
        client,
        InputKind::Key(KeyEvent {
            vk_code,
            scan_code,
            pressed,
            extended: false,
            input_seq: 0,
        }),
    );
}

#[no_mangle]
pub unsafe extern "C" fn qlink_client_send_text(
    client: *mut QlinkClient,
    utf8_text: *const c_char,
) {
    if let Some(content) = read_c_str(utf8_text).filter(|s| !s.is_empty() && s.len() <= 16 * 1024) {
        push_input(client, InputKind::TextInput(TextInput { content }));
    }
}

#[no_mangle]
pub unsafe extern "C" fn qlink_client_send_gamepad(
    client: *mut QlinkClient,
    slot: u32,
    buttons: u32,
    left_trigger: u32,
    right_trigger: u32,
    left_x: i32,
    left_y: i32,
    right_x: i32,
    right_y: i32,
) {
    with_motion(client, |m| {
        m.set_gamepad(GamepadState {
            slot,
            buttons,
            left_trigger,
            right_trigger,
            left_x,
            left_y,
            right_x,
            right_y,
        });
    });
}

#[no_mangle]
pub unsafe extern "C" fn qlink_client_request_idr(client: *mut QlinkClient) {
    if client.is_null() {
        return;
    }
    let client = &*client;
    try_send_cmd(client, OutboundCmd::RequestIdr);
}

#[no_mangle]
pub unsafe extern "C" fn qlink_client_set_video_caps(
    client: *mut QlinkClient,
    codec_mask: u32,
    max_width: u32,
    max_height: u32,
    max_fps: u32,
) {
    if client.is_null() {
        return;
    }
    let client = &*client;
    if let Ok(mut g) = client.video_caps.lock() {
        g.codec_mask = codec_mask | QLINK_CODEC_MASK_H264;
        if max_width >= 320 {
            g.max_width = max_width.clamp(320, 4096);
        }
        if max_height >= 240 {
            g.max_height = max_height.clamp(240, 4096);
        }
        if max_fps >= 15 {
            g.max_fps = max_fps.clamp(15, 144);
        }
    }
}

#[no_mangle]
pub unsafe extern "C" fn qlink_client_set_quality_intent(
    client: *mut QlinkClient,
    mode: i32,
    manual_bitrate_kbps: u32,
    max_fps: u32,
    manual_scale_pct: u32,
    allow_444: bool,
) {
    if client.is_null() {
        return;
    }
    let client = &*client;
    try_send_cmd(
        client,
        OutboundCmd::QualityIntent(qlink_proto::control::QualityIntent {
            mode: mode.clamp(0, 3),
            manual_bitrate_kbps,
            max_fps,
            manual_scale_pct,
            allow_444,
        }),
    );
}

#[no_mangle]
pub unsafe extern "C" fn qlink_client_report_thermal_state(
    client: *mut QlinkClient,
    thermal_level: u32,
) {
    if client.is_null() {
        return;
    }
    let client = &*client;
    let clamped = thermal_level.min(3);
    client
        .thermal_level
        .store(clamped, std::sync::atomic::Ordering::Release);
    // Under Serious (2) or Critical (3) thermal pressure, fall back audio DSP to native hardware AEC
    // to save mobile CPU power. At Serious (2), use Auto @ 60fps (do NOT send PowerSave which Host
    // clamps to 30fps!); reserve PowerSave 30fps strictly for Critical (3).
    if clamped >= 2 {
        client
            .audio_dsp_mode
            .store(1, std::sync::atomic::Ordering::Release);
        let (mode, cap_fps) = if clamped >= 3 {
            (qlink_proto::control::QualityIntentMode::PowerSave as i32, 30)
        } else {
            (qlink_proto::control::QualityIntentMode::Auto as i32, 60)
        };
        try_send_cmd(
            client,
            OutboundCmd::QualityIntent(qlink_proto::control::QualityIntent {
                mode,
                manual_bitrate_kbps: 0,
                max_fps: cap_fps,
                manual_scale_pct: 100,
                allow_444: false,
            }),
        );
    }
}

/// Selects mobile Audio DSP backend mode (`0 = SubbandAec3`, `1 = NativeHardwarePassthrough`).
#[no_mangle]
pub unsafe extern "C" fn qlink_client_set_audio_dsp_mode(
    client: *mut QlinkClient,
    mode: u32,
) {
    if client.is_null() {
        return;
    }
    (&*client)
        .audio_dsp_mode
        .store(mode.min(1), std::sync::atomic::Ordering::Release);
}

static MOBILE_STAGE7_DIR: std::sync::OnceLock<Mutex<Option<std::path::PathBuf>>> = std::sync::OnceLock::new();
static MOBILE_STAGE7_ROLE: std::sync::OnceLock<Mutex<String>> = std::sync::OnceLock::new();
static MOBILE_STAGE7_ACTIVE: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
static MOBILE_STAGE7_RAW_IP: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
static LAST_VIDEO_FRAME_ID: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
static LAST_VIDEO_FRAME_FLAGS: std::sync::atomic::AtomicU8 = std::sync::atomic::AtomicU8::new(0);

fn mobile_stage7_dir() -> std::path::PathBuf {
    MOBILE_STAGE7_DIR
        .get_or_init(|| Mutex::new(None))
        .lock()
        .ok()
        .and_then(|g| g.clone())
        .unwrap_or_else(|| std::env::temp_dir().join("qlink-mobile-stage7"))
}

fn mobile_stage7_role() -> String {
    MOBILE_STAGE7_ROLE
        .get_or_init(|| {
            Mutex::new(if cfg!(target_os = "ios") {
                "mobile_ios".to_string()
            } else {
                "mobile_android".to_string()
            })
        })
        .lock()
        .map(|g| g.clone())
        .unwrap_or_else(|_| "mobile".to_string())
}

fn apply_mobile_stage7_capture(enabled: bool, raw_ip: bool) -> i32 {
    MOBILE_STAGE7_ACTIVE.store(enabled, std::sync::atomic::Ordering::Release);
    MOBILE_STAGE7_RAW_IP.store(raw_ip, std::sync::atomic::Ordering::Release);
    if enabled {
        let dir = mobile_stage7_dir();
        let role = mobile_stage7_role();
        if std::fs::create_dir_all(&dir).is_err() {
            return -1;
        }
        let pid = std::process::id();
        let _ = qlink_media::perf_trace::enable_to_path(&dir.join(format!("perf_trace_{role}_{pid}.jsonl")));
        let _ = qlink_media::stage7_log::enable_in_dir(&dir, &role);
        let _ = qlink_net::wire_tap::enable_in_dir(&dir, &role, raw_ip);
        0
    } else {
        qlink_media::stage7_log::record_resource_sample_now();
        qlink_media::perf_trace::flush_now();
        qlink_media::stage7_log::flush_now();
        qlink_net::wire_tap::flush_now();
        qlink_media::perf_trace::disable();
        qlink_media::stage7_log::disable();
        qlink_net::wire_tap::disable();
        0
    }
}

/// Enables or disables Stage 7 full-stack capture (`.pcapng` + `wire_events` + `perf_trace` +
/// `sqc_decisions` + 5s OS `sys_resources`) live on Android / iOS Dev builds.
#[no_mangle]
pub unsafe extern "C" fn qlink_client_set_stage7_capture(enabled: bool, raw_ip: bool) -> i32 {
    apply_mobile_stage7_capture(enabled, raw_ip)
}

/// Clears cached Stage 7 capture files (`.pcapng`/`.jsonl`/`.json`) so a fresh mobile run starts clean.
#[no_mangle]
pub unsafe extern "C" fn qlink_client_clear_stage7_capture() -> i32 {
    qlink_media::perf_trace::flush_now();
    qlink_media::stage7_log::flush_now();
    qlink_net::wire_tap::flush_now();
    let dir = mobile_stage7_dir();
    let mut removed: i32 = 0;
    if let Ok(rd) = std::fs::read_dir(&dir) {
        for entry in rd.flatten() {
            let p = entry.path();
            if p.is_file() && std::fs::remove_file(&p).is_ok() {
                removed = removed.saturating_add(1);
            }
        }
    }
    if MOBILE_STAGE7_ACTIVE.load(std::sync::atomic::Ordering::Acquire) {
        let _ = apply_mobile_stage7_capture(
            true,
            MOBILE_STAGE7_RAW_IP.load(std::sync::atomic::Ordering::Acquire),
        );
    }
    removed
}

/// Returns Stage 7 mobile capture status JSON (`enabled`, `dir`, `file_count`, `pcap_count`, `total_bytes`).
#[no_mangle]
pub unsafe extern "C" fn qlink_client_get_stage7_status(
    out_buf: *mut c_char,
    out_cap: usize,
) -> i32 {
    if out_buf.is_null() || out_cap < 2 {
        return -1;
    }
    let dir = mobile_stage7_dir();
    let mut file_count = 0usize;
    let mut pcap_count = 0usize;
    let mut total_bytes = 0u64;
    if let Ok(rd) = std::fs::read_dir(&dir) {
        for entry in rd.flatten() {
            let p = entry.path();
            if let Ok(meta) = std::fs::metadata(&p) {
                if meta.is_file() {
                    file_count += 1;
                    total_bytes = total_bytes.saturating_add(meta.len());
                    if entry.file_name().to_string_lossy().ends_with(".pcapng") {
                        pcap_count += 1;
                    }
                }
            }
        }
    }
    let json = serde_json::json!({
        "enabled": MOBILE_STAGE7_ACTIVE.load(std::sync::atomic::Ordering::Acquire),
        "raw_ip": MOBILE_STAGE7_RAW_IP.load(std::sync::atomic::Ordering::Acquire),
        "dir": dir.to_string_lossy(),
        "file_count": file_count,
        "pcap_count": pcap_count,
        "total_bytes": total_bytes,
    })
    .to_string();
    let bytes = json.as_bytes();
    let mut copy_len = bytes.len().min(out_cap - 1);
    while copy_len > 0 && !json.is_char_boundary(copy_len) {
        copy_len -= 1;
    }
    std::ptr::copy_nonoverlapping(bytes.as_ptr(), out_buf.cast::<u8>(), copy_len);
    *out_buf.add(copy_len) = 0;
    copy_len as i32
}

/// Initializes persistent rotating disk JSONL logging (`5 x 10 MiB`) for `Qlink Dev` / Blackbox
/// and (on Dev channel) automatically enables Stage 7 full-stack capture.
#[no_mangle]
pub unsafe extern "C" fn qlink_client_init_dev_log(
    client: *mut QlinkClient,
    log_dir_utf8: *const c_char,
    platform_utf8: *const c_char,
    is_dev: bool,
) -> i32 {
    let Some(dir) = read_c_str(log_dir_utf8).filter(|s| !s.trim().is_empty()) else {
        return -1;
    };
    if !client.is_null() {
        if let Ok(mut wd) = (&*client).work_dir.lock() {
            *wd = Some(std::path::PathBuf::from(&dir));
        }
    }
    let platform = read_c_str(platform_utf8).unwrap_or_else(|| {
        if cfg!(target_os = "ios") {
            "ios".to_string()
        } else {
            "android".to_string()
        }
    });
    let s7_dir = std::path::Path::new(&dir).join("stage7");
    if let Ok(mut g) = MOBILE_STAGE7_DIR.get_or_init(|| Mutex::new(None)).lock() {
        *g = Some(s7_dir);
    }
    if let Ok(mut g) = MOBILE_STAGE7_ROLE.get_or_init(|| Mutex::new(String::new())).lock() {
        *g = format!("mobile_{platform}");
    }
    // Do NOT unconditionally start heavy continuous Stage-7 per-packet `.pcapng` + JSONL flash
    // capture on normal dev boot (causes sustained mobile overheating). Stage-7 capture is armed
    // on demand via DevMonitor toggle or during AutoTest runs; lightweight flight recorder stays active.
    if is_dev && std::env::var("QLINK_STAGE7_AUTOSTART").ok().as_deref() == Some("1") {
        let _ = apply_mobile_stage7_capture(true, false);
    }
    match qlink_media::diagnostics::dev_telemetry().configure_disk(
        std::path::Path::new(&dir),
        if is_dev { "dev" } else { "prod" },
        &platform,
        is_dev,
    ) {
        Ok(()) => 0,
        Err(_) => -2,
    }
}

/// Records any structured mobile UI/API/FFI/network event (both idle & connected, ok & err).
#[no_mangle]
pub unsafe extern "C" fn qlink_client_log_event(
    client: *mut QlinkClient,
    level_utf8: *const c_char,
    phase_utf8: *const c_char,
    domain_utf8: *const c_char,
    action_utf8: *const c_char,
    outcome_utf8: *const c_char,
    duration_ms: u64,
    trace_id_utf8: *const c_char,
    data_json_utf8: *const c_char,
) -> u64 {
    let level = read_c_str(level_utf8).unwrap_or_else(|| "INFO".into());
    let phase = read_c_str(phase_utf8).unwrap_or_else(|| "IDLE".into());
    let domain = read_c_str(domain_utf8).unwrap_or_else(|| "app".into());
    let action = read_c_str(action_utf8).unwrap_or_default();
    let outcome = read_c_str(outcome_utf8).unwrap_or_else(|| "ok".into());
    let trace_id = read_c_str(trace_id_utf8).unwrap_or_default();
    let data_json = read_c_str(data_json_utf8).unwrap_or_default();
    let sid = if client.is_null() {
        String::new()
    } else {
        (&*client)
            .active
            .lock()
            .ok()
            .and_then(|g| {
                g.as_ref()
                    .and_then(|a| a.live_session_id.lock().ok().and_then(|s| s.clone()))
            })
            .unwrap_or_default()
    };
    qlink_media::diagnostics::dev_telemetry().emit(
        &level,
        &phase,
        &domain,
        &action,
        &outcome,
        duration_ms,
        &trace_id,
        &sid,
        &data_json,
    )
}

/// Drops a high-priority `USER_MARK` anomaly bookmark in the live timeline for fast root-cause slicing.
#[no_mangle]
pub unsafe extern "C" fn qlink_client_mark_anomaly(
    client: *mut QlinkClient,
    note_utf8: *const c_char,
) -> u64 {
    let note = read_c_str(note_utf8).unwrap_or_else(|| "user_marked_anomaly".into());
    let (phase, sid) = if client.is_null() {
        ("IDLE", String::new())
    } else {
        let s = (&*client)
            .active
            .lock()
            .ok()
            .and_then(|g| {
                g.as_ref()
                    .and_then(|a| a.live_session_id.lock().ok().and_then(|s| s.clone()))
            })
            .unwrap_or_default();
        if s.is_empty() {
            ("IDLE", s)
        } else {
            ("CONNECTED", s)
        }
    };
    qlink_media::diagnostics::dev_telemetry().mark_anomaly(&note, phase, &sid)
}

/// Polls live telemetry events & counters since `since_seq` into caller UTF-8 JSON buffer.
/// Returns bytes written (>=0), or negative error code.
#[no_mangle]
pub unsafe extern "C" fn qlink_client_poll_diag_events(
    _client: *mut QlinkClient,
    since_seq: u64,
    out_buf: *mut c_char,
    out_cap: usize,
) -> i32 {
    if out_buf.is_null() || out_cap < 2 {
        return -1;
    }
    let json = qlink_media::diagnostics::dev_telemetry().poll_since_json(since_seq, 200);
    let bytes = json.as_bytes();
    let mut copy_len = bytes.len().min(out_cap - 1);
    while copy_len > 0 && !json.is_char_boundary(copy_len) {
        copy_len -= 1;
    }
    std::ptr::copy_nonoverlapping(bytes.as_ptr(), out_buf.cast::<u8>(), copy_len);
    *out_buf.add(copy_len) = 0;
    copy_len as i32
}

/// Clears the in-memory live Dev monitor ring (persisted disk logs remain untouched).
#[no_mangle]
pub unsafe extern "C" fn qlink_client_clear_diag_events(_client: *mut QlinkClient) {
    qlink_media::diagnostics::dev_telemetry().clear_ring();
}

/// Exports a Deflate-compressed `.qlink-diag.zip` to `out_zip_path_utf8` (`slice_only = true`
/// exports `[mark - 60s, mark + 15s]` anomaly slice; `false` exports full bundle + disk JSONL).
/// Returns written bytes (>0) on success, or negative error code.
#[no_mangle]
pub unsafe extern "C" fn qlink_client_export_diagnostics(
    _client: *mut QlinkClient,
    out_zip_path_utf8: *const c_char,
    slice_only: bool,
) -> i32 {
    let Some(path) = read_c_str(out_zip_path_utf8).filter(|s| !s.trim().is_empty()) else {
        return -1;
    };
    qlink_media::stage7_log::record_resource_sample_now();
    qlink_media::perf_trace::flush_now();
    qlink_media::stage7_log::flush_now();
    qlink_net::wire_tap::flush_now();

    let mut extra_owned: Vec<(String, Vec<u8>)> = Vec::new();
    let s7_dir = mobile_stage7_dir();
    if s7_dir.exists() {
        let mut candidates: Vec<(std::time::SystemTime, String, std::path::PathBuf, u64)> = Vec::new();
        if let Ok(rd) = std::fs::read_dir(&s7_dir) {
            for entry in rd.flatten() {
                let p = entry.path();
                // Use `std::fs::metadata(&p)` (not `entry.metadata()`) to bypass stale Windows NTFS FindNextFileW 0B cache on open files.
                let Ok(meta) = std::fs::metadata(&p) else { continue };
                if !meta.is_file() {
                    continue;
                }
                let Some(name) = p.file_name().and_then(|n| n.to_str()) else { continue };
                if !(name.ends_with(".jsonl") || name.ends_with(".json") || name.ends_with(".pcapng")) {
                    continue;
                }
                let mtime = meta.modified().unwrap_or(std::time::UNIX_EPOCH);
                candidates.push((mtime, name.to_string(), p, meta.len()));
            }
        }
        candidates.sort_by(|a, b| {
            let a_prev = a.1.contains(".prev.");
            let b_prev = b.1.contains(".prev.");
            a_prev.cmp(&b_prev).then_with(|| b.0.cmp(&a.0))
        });
        let mut budget_bytes: u64 = 24 * 1024 * 1024;
        for (_, name, p, _len) in candidates.into_iter().take(16) {
            if budget_bytes < 4096 {
                break;
            }
            if let Ok(mut bytes) = std::fs::read(&p) {
                if bytes.is_empty() {
                    continue;
                }
                if (bytes.len() as u64) > budget_bytes {
                    if name.ends_with(".jsonl") {
                        let keep = (budget_bytes as usize).min(4 * 1024 * 1024);
                        let start = bytes.len().saturating_sub(keep);
                        let nl = bytes[start..]
                            .iter()
                            .position(|&b| b == b'\n')
                            .map(|i| start + i + 1)
                            .unwrap_or(start);
                        bytes = bytes[nl..].to_vec();
                    } else {
                        continue;
                    }
                }
                if bytes.is_empty() {
                    continue;
                }
                budget_bytes = budget_bytes.saturating_sub(bytes.len() as u64);
                extra_owned.push((format!("stage7/{name}"), bytes));
            }
        }
    }
    let extra_refs: Vec<(&str, &[u8])> = extra_owned
        .iter()
        .map(|(k, v)| (k.as_str(), v.as_slice()))
        .collect();
    let zip = qlink_media::diagnostics::dev_telemetry().export_zip_bytes(slice_only, &extra_refs);
    if let Some(parent) = std::path::Path::new(&path).parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    match std::fs::write(&path, &zip) {
        Ok(()) => i32::try_from(zip.len()).unwrap_or(i32::MAX),
        Err(_) => -2,
    }
}

#[cfg(feature = "dev-telemetry")]
fn autotest_pct(vals: &[f64], p: f64) -> f64 {
    if vals.is_empty() {
        return 0.0;
    }
    let mut s = vals.to_vec();
    s.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
    let idx = ((p / 100.0) * (s.len().saturating_sub(1) as f64)).round() as usize;
    s[idx.min(s.len() - 1)]
}

#[cfg(feature = "dev-telemetry")]
fn summarize_autotest_stage(
    stage_id: &str,
    stage_name: &str,
    samples: &[serde_json::Value],
    extra: serde_json::Value,
) -> serde_json::Value {
    let fvec = |k: &str| -> Vec<f64> {
        samples
            .iter()
            .filter_map(|v| v.get(k).and_then(|x| x.as_f64()))
            .collect()
    };
    let rtts = fvec("rtt_ms");
    let fpss = fvec("fps");
    let kbss = fvec("kbps");
    let losses = fvec("transport_loss_pct");
    let caps = fvec("cap_p50_ms");
    let encs = fvec("enc_p50_ms");
    let nets = fvec("net_fec_p50_ms");
    let nets99 = fvec("net_fec_p99_ms");
    let decs = fvec("dec_p50_ms");
    let decs99 = fvec("dec_p99_ms");
    let pres = fvec("present_p50_ms");
    let pres99 = fvec("present_p99_ms");
    let gaps = fvec("max_frame_gap_ms");
    let thermals = fvec("thermal_level");
    let fec_unrec_sum: u64 = samples
        .iter()
        .filter_map(|v| v.get("fec_unrec_frames").and_then(|x| x.as_u64()))
        .sum();
    let local_drop_sum: u64 = samples
        .iter()
        .filter_map(|v| v.get("local_drop_frames").and_then(|x| x.as_u64()))
        .sum();
    let mut codecs: Vec<String> = samples
        .iter()
        .filter_map(|v| v.get("codec").and_then(|x| x.as_str()).map(str::to_owned))
        .filter(|s| !s.is_empty())
        .collect();
    codecs.sort();
    codecs.dedup();
    let mut resolutions: Vec<String> = samples
        .iter()
        .filter_map(|v| {
            let w = v.get("active_width").and_then(|x| x.as_u64()).unwrap_or(0);
            let h = v.get("active_height").and_then(|x| x.as_u64()).unwrap_or(0);
            if w > 0 && h > 0 { Some(format!("{w}x{h}")) } else { None }
        })
        .collect();
    resolutions.sort();
    resolutions.dedup();
    let fast_input_v2 = samples
        .iter()
        .any(|v| v.get("fast_input_v2").and_then(|x| x.as_bool()).unwrap_or(false));
    let fps_p50 = autotest_pct(&fpss, 50.0);
    let fps_min = fpss.iter().copied().fold(f64::INFINITY, f64::min);
    let fps_min = if fps_min.is_finite() { fps_min } else { 0.0 };
    let rtt_p95 = autotest_pct(&rtts, 95.0);
    let max_gap_ms = gaps.iter().copied().fold(0.0_f64, f64::max);
    let thermal_max = thermals.iter().copied().fold(0.0_f64, f64::max) as u64;
    let cwnd_max_bytes: u64 = samples
        .iter()
        .filter_map(|v| v.get("cwnd_bytes").and_then(|x| x.as_u64()))
        .max()
        .unwrap_or(0);
    let cwnd_min_bytes: u64 = samples
        .iter()
        .filter_map(|v| v.get("cwnd_bytes").and_then(|x| x.as_u64()))
        .filter(|&c| c > 0)
        .min()
        .unwrap_or(0);
    let rtt_p50 = autotest_pct(&rtts, 50.0);
    let unique_rx_bytes: std::collections::HashSet<u64> = samples
        .iter()
        .filter_map(|v| v.get("bytes_rx_total").and_then(|x| x.as_u64()))
        .collect();
    let stale_frozen = samples.len() >= 6 && unique_rx_bytes.len() <= 1;
    let is_chaos = stage_id.contains("chaos") || stage_id.contains("64m");
    let is_single_manual_tier = matches!(
        stage_id,
        "T1_baseline_35m_native" | "smooth_5m" | "hd_12m" | "uhd_22m" | "original_35m"
    );
    let gap_limit = if is_chaos { 650.0 } else { 320.0 };
    let mut fail_reasons: Vec<String> = Vec::new();
    if samples.is_empty() {
        fail_reasons.push("no_telemetry_samples".into());
    }
    if stale_frozen {
        fail_reasons.push("stale_or_zero_rx_bytes".into());
    }
    if fps_p50 < 10.0 {
        fail_reasons.push(format!("low_fps_p50:{fps_p50:.1}"));
    }
    if rtt_p95 >= 300.0 || (rtt_p50 > 0.0 && rtt_p95 > (rtt_p50 * 3.0).max(300.0)) {
        fail_reasons.push(format!("high_rtt_p95:{rtt_p95:.1}ms(p50:{rtt_p50:.1}ms)"));
    }
    if max_gap_ms > gap_limit {
        fail_reasons.push(format!("stutter_gap:{max_gap_ms:.0}ms>{gap_limit:.0}ms"));
    }
    if cwnd_max_bytes > 16 * 1024 * 1024 {
        fail_reasons.push(format!(
            "cwnd_bloat:{:.1}MB>16MB",
            cwnd_max_bytes as f64 / (1024.0 * 1024.0)
        ));
    }
    if cwnd_min_bytes > 0 && cwnd_min_bytes < 16 * 1024 {
        fail_reasons.push(format!(
            "cwnd_min_collapse:{:.1}KB<16KB",
            cwnd_min_bytes as f64 / 1024.0
        ));
    }
    if is_single_manual_tier && resolutions.len() > 1 {
        fail_reasons.push(format!(
            "manual_res_unlocked:{}x_resolutions",
            resolutions.len()
        ));
    }
    let passed = fail_reasons.is_empty();
    serde_json::json!({
        "stage_id": stage_id,
        "stage_name": stage_name,
        "samples": samples.len(),
        "cwnd_min_kb": ((cwnd_min_bytes as f64 / 1024.0) * 10.0).round() / 10.0,
        "cwnd_max_mb": ((cwnd_max_bytes as f64 / (1024.0 * 1024.0)) * 100.0).round() / 100.0,
        "manual_res_lock_ok": !(is_single_manual_tier && resolutions.len() > 1),
        "stale_frozen": stale_frozen,
        "rtt_p50_ms": (rtt_p50 * 10.0).round() / 10.0,
        "rtt_p95_ms": (rtt_p95 * 10.0).round() / 10.0,
        "fps_p50": (fps_p50 * 10.0).round() / 10.0,
        "fps_min": (fps_min * 10.0).round() / 10.0,
        "max_frame_gap_ms": (max_gap_ms * 10.0).round() / 10.0,
        "kbps_p50": autotest_pct(&kbss, 50.0).round(),
        "kbps_max": kbss.iter().copied().fold(0.0_f64, f64::max).round(),
        "loss_p95_pct": (autotest_pct(&losses, 95.0) * 100.0).round() / 100.0,
        "fec_unrec_sum": fec_unrec_sum,
        "local_drop_sum": local_drop_sum,
        "cap_p50_ms": (autotest_pct(&caps, 50.0) * 10.0).round() / 10.0,
        "enc_p50_ms": (autotest_pct(&encs, 50.0) * 10.0).round() / 10.0,
        "net_fec_p50_ms": (autotest_pct(&nets, 50.0) * 10.0).round() / 10.0,
        "net_fec_p99_ms": (autotest_pct(&nets99, 95.0) * 10.0).round() / 10.0,
        "dec_p50_ms": (autotest_pct(&decs, 50.0) * 10.0).round() / 10.0,
        "dec_p99_ms": (autotest_pct(&decs99, 95.0) * 10.0).round() / 10.0,
        "present_p50_ms": (autotest_pct(&pres, 50.0) * 10.0).round() / 10.0,
        "present_p99_ms": (autotest_pct(&pres99, 95.0) * 10.0).round() / 10.0,
        "thermal_max": thermal_max,
        "fast_input_v2": fast_input_v2,
        "resolutions": resolutions,
        "codecs": codecs,
        "fail_reasons": fail_reasons,
        "passed": passed,
        "extra": extra,
    })
}

/// Deterministic streaming high-entropy file writer (1 MiB RAM footprint for 64 MiB stress files).
#[cfg(feature = "dev-telemetry")]
fn write_streaming_probe_file(path: &std::path::Path, total_bytes: usize, seed: u8) -> std::io::Result<()> {
    use std::io::Write;
    let mut f = std::fs::File::create(path)?;
    const BUF_SZ: usize = 1024 * 1024;
    let mut buf = vec![0u8; BUF_SZ];
    let mut written = 0usize;
    while written < total_bytes {
        let take = (total_bytes - written).min(BUF_SZ);
        for (i, b) in buf[..take].iter_mut().enumerate() {
            let off = written + i;
            *b = (((off.wrapping_mul(31)) ^ (off >> 8) ^ (off >> 17)) as u8).wrapping_add(seed);
        }
        f.write_all(&buf[..take])?;
        written += take;
    }
    f.flush()?;
    Ok(())
}

/// Deterministic streaming bit-for-bit verifier (1 MiB RAM footprint for 64 MiB downloaded files).
#[cfg(feature = "dev-telemetry")]
fn verify_streaming_probe_file(path: &std::path::Path, expected_bytes: usize, seed: u8) -> bool {
    use std::io::Read;
    let Ok(mut f) = std::fs::File::open(path) else { return false };
    const BUF_SZ: usize = 1024 * 1024;
    let mut buf = vec![0u8; BUF_SZ];
    let mut offset = 0usize;
    loop {
        let Ok(n) = f.read(&mut buf) else { return false };
        if n == 0 {
            break;
        }
        for (i, &got) in buf[..n].iter().enumerate() {
            let off = offset + i;
            let want = (((off.wrapping_mul(31)) ^ (off >> 8) ^ (off >> 17)) as u8).wrapping_add(seed);
            if got != want {
                return false;
            }
        }
        offset += n;
    }
    offset == expected_bytes
}

/// Starts the built-in 14-stage full-feature automated test suite over the active connected session.
/// Automatically tests: Auto baseline, 3M/8M/15M/30M quality ladder, FPS/Intent sweep, H.264<->HEVC
/// hot-switch, 50Hz input+IDR burst, Screen Annotations & Cursor, Host Mute & Clipboard, Real File
/// Transfer (ListDir + 1 MiB Upload + Download + byte verify), Real ConPTY Terminal, Privacy Screen,
/// and Auto stability soak — logging every metric & stage boundary automatically.
#[cfg(feature = "dev-telemetry")]
#[no_mangle]
pub unsafe extern "C" fn qlink_client_start_auto_test(client: *mut QlinkClient) -> i32 {
    use std::sync::atomic::Ordering;
    if client.is_null() {
        return -1;
    }
    let client = &*client;
    let (cmd_tx, motion, sid, hub_ws_url, target_id, force_relay, live_conn_opt, link_coord) = {
        let guard = client.active.lock().unwrap_or_else(|e| e.into_inner());
        let Some(active) = guard.as_ref() else {
            return -1;
        };
        let sid = active
            .live_session_id
            .lock()
            .ok()
            .and_then(|s| s.clone())
            .unwrap_or_default();
        if sid.is_empty() {
            return -1;
        }
        let conn_opt = active
            .live_conn
            .lock()
            .ok()
            .and_then(|c| c.clone())
            .filter(|c| c.close_reason().is_none());
        (
            active.cmd_tx.clone(),
            active.motion.clone(),
            sid,
            active.hub_ws_url.clone(),
            active.raw_target_device_id.clone(),
            active.force_relay,
            conn_opt,
            active.link_coord.clone(),
        )
    };
    if client
        .auto_test_running
        .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
        .is_err()
    {
        return -2;
    }
    client.auto_test_cancel.store(false, Ordering::Release);

    let running_flag = client.auto_test_running.clone();
    let cancel_flag = client.auto_test_cancel.clone();
    let status_slot = client.auto_test_status.clone();
    let latest_snap = client.latest_snap.clone();
    let event_cb = client.event_cb.clone();
    let video_caps = client.video_caps.clone();
    let identity = client.identity.clone();
    let allow_pure_relay = client.allow_pure_relay.load(Ordering::Acquire);
    let preset_code = client.assist_code.lock().ok().and_then(|g| g.clone());
    let work_dir = client
        .work_dir
        .lock()
        .ok()
        .and_then(|g| g.clone())
        .unwrap_or_else(std::env::temp_dir);

    client.rt.spawn(async move {
        const TOTAL_STAGES: u32 = 10;
        let stage7_was_active = qlink_net::wire_tap::is_enabled() || qlink_media::stage7_log::is_enabled();
        if !stage7_was_active {
            let _ = apply_mobile_stage7_capture(true, false);
        }
        let run_id = format!(
            "at4-{}",
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap_or_default()
                .as_millis()
        );
        let suite_started = Instant::now();
        let mut stage_reports: Vec<serde_json::Value> = Vec::with_capacity(TOTAL_STAGES as usize);

        let update_status = |idx: u32, id: &str, name: &str, running: bool, summary: Option<serde_json::Value>| {
            let pct = if !running && idx >= TOTAL_STAGES {
                100
            } else {
                ((idx.saturating_sub(1) * 100) / TOTAL_STAGES).min(99)
            };
            let obj = serde_json::json!({
                "type": if running { "autotest_progress" } else { "autotest_done" },
                "run_id": run_id,
                "suite_version": "v4.1-hell-64m",
                "running": running,
                "stage_idx": idx,
                "stage_total": TOTAL_STAGES,
                "stage_id": id,
                "stage_name": name,
                "progress_pct": pct,
                "summary": summary,
            });
            if let Ok(mut st) = status_slot.lock() {
                *st = obj.to_string();
            }
            emit_event_json(&event_cb, &obj);
        };

        qlink_media::diagnostics::dev_telemetry().emit(
            "INFO",
            "CONNECTED",
            "autotest.suite",
            "suite_start",
            "ok",
            0,
            &run_id,
            &sid,
            &serde_json::json!({ "version": "v4.1-hell-64m", "stages": TOTAL_STAGES, "run_id": run_id }).to_string(),
        );

        async fn sample_window(
            secs: u64,
            wiggle: bool,
            cancel: &std::sync::atomic::AtomicBool,
            motion: &MotionCoalescer,
            latest_snap: &Mutex<Option<serde_json::Value>>,
        ) -> Vec<serde_json::Value> {
            let mut out = Vec::with_capacity((secs * 2) as usize);
            let steps = secs * 4; // 250ms cadence, 500ms telemetry capture
            for step in 0..steps {
                if cancel.load(Ordering::Acquire) {
                    break;
                }
                if wiggle {
                    let dx = if step % 2 == 0 { 24 } else { -24 };
                    let dy = if step % 4 < 2 { 14 } else { -14 };
                    motion.add_mouse_rel(dx, dy);
                }
                tokio::time::sleep(Duration::from_millis(250)).await;
                if step % 2 == 1 {
                    if let Some(v) = latest_snap.lock().ok().and_then(|g| g.clone()) {
                        out.push(v);
                    }
                }
            }
            out
        }

        let send_intent_ex = |mode: i32, br: u32, fps: u32, scale: u32, allow_444: bool| {
            let _ = cmd_tx.try_send(OutboundCmd::QualityIntent(
                qlink_proto::control::QualityIntent {
                    mode,
                    manual_bitrate_kbps: br,
                    max_fps: fps,
                    manual_scale_pct: scale,
                    allow_444,
                },
            ));
        };

        macro_rules! run_stage {
            ($idx:expr, $id:expr, $name:expr, $secs:expr, $wiggle:expr, $extra:expr, $setup:block) => {
                if !cancel_flag.load(Ordering::Acquire) {
                    update_status($idx, $id, $name, true, None);
                    let t0 = Instant::now();
                    qlink_media::diagnostics::dev_telemetry().emit(
                        "INFO",
                        "CONNECTED",
                        "autotest.stage",
                        "stage_start",
                        "ok",
                        0,
                        &run_id,
                        &sid,
                        &serde_json::json!({ "idx": $idx, "stage_id": $id, "stage_name": $name, "extra": $extra }).to_string(),
                    );
                    $setup
                    let samples = sample_window($secs, $wiggle, &cancel_flag, &motion, &latest_snap).await;
                    let rep = summarize_autotest_stage($id, $name, &samples, $extra);
                    let ok = rep.get("passed").and_then(|v| v.as_bool()).unwrap_or(false);
                    qlink_media::diagnostics::dev_telemetry().emit(
                        if ok { "INFO" } else { "WARN" },
                        "CONNECTED",
                        "autotest.stage",
                        "stage_end",
                        if ok { "ok" } else { "warn" },
                        t0.elapsed().as_millis() as u64,
                        &run_id,
                        &sid,
                        &rep.to_string(),
                    );
                    stage_reports.push(rep);
                }
            };
        }

        // T1: Native 35M Original Max-Bitrate Calibration (verifies native 2K/4K unlock + QP=8 + 4:4:4)
        run_stage!(1, "T1_baseline_35m_native", "原画35M满血基准校准", 8, true, serde_json::json!({"preset":"original","target_kbps":35000,"fps":60}), {
            send_intent_ex(0, 35_000, 60, 100, true);
        });

        // T2: Full 4-Tier Quality Ladder Real Differentiation (Smooth 5M/75% -> HD 12M -> UHD 22M -> Original 35M)
        if !cancel_flag.load(Ordering::Acquire) {
            update_status(2, "T2_quality_ladder_full", "五档画质全阶梯真实对比(5M→12M→22M→35M)", true, None);
            let t0 = Instant::now();
            qlink_media::diagnostics::dev_telemetry().emit(
                "INFO", "CONNECTED", "autotest.stage", "stage_start", "ok", 0, &run_id, &sid,
                r#"{"idx":2,"stage_id":"T2_quality_ladder_full","tiers":[5000,12000,22000,35000]}"#,
            );
            let mut all_t2 = Vec::new();
            let mut tier_summaries = Vec::new();
            let mut all_tiers_ok = true;
            for (label, br, scale, allow444) in [
                ("smooth_5m", 5_000u32, 75u32, false),
                ("hd_12m", 12_000, 100, false),
                ("uhd_22m", 22_000, 100, false),
                ("original_35m", 35_000, 100, true),
            ] {
                if cancel_flag.load(Ordering::Acquire) { break; }
                send_intent_ex(0, br, 60, scale, allow444);
                // Let Host reconfigure and emit fresh 500ms telemetry snapshot before checking resolution lock!
                tokio::time::sleep(Duration::from_millis(1000)).await;
                let w = sample_window(5, true, &cancel_flag, &motion, &latest_snap).await;
                let sub = summarize_autotest_stage(label, label, &w, serde_json::json!({"target_kbps":br,"scale":scale}));
                if !sub.get("passed").and_then(|v| v.as_bool()).unwrap_or(false) {
                    all_tiers_ok = false;
                }
                tier_summaries.push(sub);
                all_t2.extend(w);
            }
            let mut rep = summarize_autotest_stage(
                "T2_quality_ladder_full",
                "五档画质全阶梯真实对比(5M→12M→22M→35M)",
                &all_t2,
                serde_json::json!({"tiers": tier_summaries}),
            );
            if !all_tiers_ok {
                if let Some(obj) = rep.as_object_mut() {
                    obj.insert("passed".into(), serde_json::json!(false));
                }
            }
            let ok = rep.get("passed").and_then(|v| v.as_bool()).unwrap_or(false);
            qlink_media::diagnostics::dev_telemetry().emit(
                if ok { "INFO" } else { "WARN" }, "CONNECTED", "autotest.stage", "stage_end",
                if ok { "ok" } else { "warn" }, t0.elapsed().as_millis() as u64, &run_id, &sid, &rep.to_string(),
            );
            stage_reports.push(rep);
        }

        // T3: 4 Scene Intents + FPS Sweep (OfficeText 60 -> Gaming 120 -> PowerSave 30 -> Auto 60)
        if !cancel_flag.load(Ordering::Acquire) {
            update_status(3, "T3_scene_intents_fps", "四大场景意图与帧率验证(办公/电竞120/省电30/智能)", true, None);
            let t0 = Instant::now();
            qlink_media::diagnostics::dev_telemetry().emit(
                "INFO", "CONNECTED", "autotest.stage", "stage_start", "ok", 0, &run_id, &sid,
                r#"{"idx":3,"stage_id":"T3_scene_intents_fps"}"#,
            );
            let mut all_t3 = Vec::new();
            let mut intent_summaries = Vec::new();
            let mut all_intents_ok = true;
            for (label, mode, br, fps) in [
                ("office_60", 1i32, 20_000u32, 60u32),
                ("gaming_120", 2, 25_000, 120),
                ("powersave_30", 3, 8_000, 30),
                ("auto_60", 0, 0, 60),
            ] {
                if cancel_flag.load(Ordering::Acquire) { break; }
                send_intent_ex(mode, br, fps, 100, false);
                tokio::time::sleep(Duration::from_millis(800)).await;
                let w = sample_window(4, mode != 3, &cancel_flag, &motion, &latest_snap).await;
                let sub = summarize_autotest_stage(label, label, &w, serde_json::json!({"mode":mode,"fps":fps}));
                if !sub.get("passed").and_then(|v| v.as_bool()).unwrap_or(false) {
                    all_intents_ok = false;
                }
                intent_summaries.push(sub);
                all_t3.extend(w);
            }
            let mut rep = summarize_autotest_stage(
                "T3_scene_intents_fps",
                "四大场景意图与帧率验证(办公/电竞120/省电30/智能)",
                &all_t3,
                serde_json::json!({"intents": intent_summaries}),
            );
            if !all_intents_ok {
                if let Some(obj) = rep.as_object_mut() {
                    obj.insert("passed".into(), serde_json::json!(false));
                }
            }
            let ok = rep.get("passed").and_then(|v| v.as_bool()).unwrap_or(false);
            qlink_media::diagnostics::dev_telemetry().emit(
                if ok { "INFO" } else { "WARN" }, "CONNECTED", "autotest.stage", "stage_end",
                if ok { "ok" } else { "warn" }, t0.elapsed().as_millis() as u64, &run_id, &sid, &rep.to_string(),
            );
            stage_reports.push(rep);
        }

        // T4: 20x Rapid Chaos Quality / FPS / Intent / Codec Switching Storm (every 600ms!)
        if !cancel_flag.load(Ordering::Acquire) {
            update_status(4, "T4_rapid_chaos_switching", "20次狂暴高频切档风暴(600ms/次+编解码热切)", true, None);
            let t0 = Instant::now();
            let supports_hevc = video_caps.lock().map(|c| (c.codec_mask & QLINK_CODEC_MASK_HEVC) != 0).unwrap_or(false);
            qlink_media::diagnostics::dev_telemetry().emit(
                "INFO", "CONNECTED", "autotest.stage", "stage_start", "ok", 0, &run_id, &sid,
                &serde_json::json!({"idx":4,"stage_id":"T4_rapid_chaos_switching","switches":20,"supports_hevc":supports_hevc}).to_string(),
            );
            let mut s4_samples = Vec::new();
            let chaos_matrix: [(i32, u32, u32, u32, bool); 8] = [
                (0, 5_000, 60, 75, false),
                (0, 35_000, 60, 100, true),
                (1, 22_000, 60, 100, false),
                (2, 28_000, 120, 100, false),
                (3, 6_000, 30, 85, false),
                (0, 12_000, 60, 100, false),
                (2, 35_000, 144, 100, false),
                (0, 0, 60, 100, false),
            ];
            for step in 0..20u32 {
                if cancel_flag.load(Ordering::Acquire) { break; }
                let (m, br, fps, sc, c444) = chaos_matrix[(step as usize) % chaos_matrix.len()];
                send_intent_ex(m, br, fps, sc, c444);
                if step == 8 {
                    let _ = cmd_tx.try_send(OutboundCmd::CodecFallback(qlink_proto::control::CodecFallback {
                        from_codec: qlink_proto::control::VideoCodec::H265 as i32,
                        to_codec: qlink_proto::control::VideoCodec::H264 as i32,
                        reason: "autotest_v3_chaos_h264".into(),
                    }));
                } else if step == 14 && supports_hevc {
                    let _ = cmd_tx.try_send(OutboundCmd::CodecFallback(qlink_proto::control::CodecFallback {
                        from_codec: qlink_proto::control::VideoCodec::H264 as i32,
                        to_codec: qlink_proto::control::VideoCodec::H265 as i32,
                        reason: "autotest_v3_chaos_hevc".into(),
                    }));
                }
                motion.add_mouse_rel(if step % 2 == 0 { 26 } else { -26 }, 0);
                tokio::time::sleep(Duration::from_millis(600)).await;
                if let Some(v) = latest_snap.lock().ok().and_then(|g| g.clone()) {
                    s4_samples.push(v);
                }
            }
            send_intent_ex(0, 30_000, 60, 100, false);
            s4_samples.extend(sample_window(3, true, &cancel_flag, &motion, &latest_snap).await);
            let rep = summarize_autotest_stage(
                "T4_rapid_chaos_switching",
                "20次狂暴高频切档风暴(600ms/次+编解码热切)",
                &s4_samples,
                serde_json::json!({"switches":20,"interval_ms":600,"supports_hevc":supports_hevc}),
            );
            let ok = rep.get("passed").and_then(|v| v.as_bool()).unwrap_or(false);
            qlink_media::diagnostics::dev_telemetry().emit(
                if ok { "INFO" } else { "WARN" }, "CONNECTED", "autotest.stage", "stage_end",
                if ok { "ok" } else { "warn" }, t0.elapsed().as_millis() as u64, &run_id, &sid, &rep.to_string(),
            );
            stage_reports.push(rep);
        }

        // T5: 120Hz Touch/Mouse Storm + FastInputV2 + Clipboard Burst + Annotation under 30M Video
        if !cancel_flag.load(Ordering::Acquire) {
            update_status(5, "T5_ime_input_120hz_storm", "120Hz触控输入风暴+FastInputV2+剪贴板批注并发", true, None);
            let t0 = Instant::now();
            qlink_media::diagnostics::dev_telemetry().emit(
                "INFO", "CONNECTED", "autotest.stage", "stage_start", "ok", 0, &run_id, &sid,
                r#"{"idx":5,"stage_id":"T5_ime_input_120hz_storm","mouse_hz":120}"#,
            );
            send_intent_ex(0, 30_000, 60, 100, false);
            let mut s5_samples = Vec::new();
            // Send 16 KiB clipboard payload + annotation stroke to verify zero Stream-0 HOL blocking of FastInputV2
            let big_clip = format!("QLINK_AT3_{run_id}_") + &"X".repeat(8192);
            let _ = cmd_tx.try_send(OutboundCmd::Clipboard(big_clip));
            let _ = cmd_tx.try_send(OutboundCmd::Annotation(AnnotationEvent {
                op: AnnotationOp::Stroke as i32,
                sender_id: String::new(),
                sender_name: String::new(),
                display_index: 0,
                stroke_id: 9301,
                color_argb: 0xFFFF_3B5C,
                thickness: 4.0,
                ttl_ms: 4000,
                points: vec![
                    AnnotationPoint { x: 0.25, y: 0.25 },
                    AnnotationPoint { x: 0.75, y: 0.25 },
                    AnnotationPoint { x: 0.75, y: 0.75 },
                ],
            }));
            // 960 balanced 120Hz relative mouse pulses (8s, zero net drift) + harmless modifier key taps on FastInputV2
            for step in 0..960u32 {
                if cancel_flag.load(Ordering::Acquire) { break; }
                let angle = (step as f32 / 30.0) * std::f32::consts::TAU;
                let dx = (angle.cos() * 18.0).round() as i32;
                let dy = (angle.sin() * 18.0).round() as i32;
                motion.add_mouse_rel(dx, dy);
                if step % 32 == 0 {
                    // Safe no-op Shift press/release exercises FastInputV2 key queue without typing into user desktop apps
                    let _ = cmd_tx.try_send(OutboundCmd::Input(InputEvent {
                        event: Some(InputKind::Key(KeyEvent { vk_code: 0x10, scan_code: 0, pressed: true, extended: false, input_seq: 0 })),
                    }));
                    let _ = cmd_tx.try_send(OutboundCmd::Input(InputEvent {
                        event: Some(InputKind::Key(KeyEvent { vk_code: 0x10, scan_code: 0, pressed: false, extended: false, input_seq: 0 })),
                    }));
                }
                if step == 300 || step == 600 {
                    let _ = cmd_tx.try_send(OutboundCmd::RequestIdr);
                }
                tokio::time::sleep(Duration::from_millis(8)).await;
                if step % 60 == 59 {
                    if let Some(v) = latest_snap.lock().ok().and_then(|g| g.clone()) {
                        s5_samples.push(v);
                    }
                }
            }
            let _ = cmd_tx.try_send(OutboundCmd::Annotation(AnnotationEvent {
                op: AnnotationOp::ClearSender as i32,
                sender_id: String::new(),
                sender_name: String::new(),
                display_index: 0,
                stroke_id: 0,
                color_argb: 0,
                thickness: 0.0,
                ttl_ms: 0,
                points: Vec::new(),
            }));
            let rep = summarize_autotest_stage(
                "T5_ime_input_120hz_storm",
                "120Hz触控输入风暴+FastInputV2+剪贴板批注并发",
                &s5_samples,
                serde_json::json!({"mouse_events":960,"key_pulses":60,"clip_bytes":8220,"idr_reqs":2}),
            );
            let ok = rep.get("passed").and_then(|v| v.as_bool()).unwrap_or(false);
            qlink_media::diagnostics::dev_telemetry().emit(
                if ok { "INFO" } else { "WARN" }, "CONNECTED", "autotest.stage", "stage_end",
                if ok { "ok" } else { "warn" }, t0.elapsed().as_millis() as u64, &run_id, &sid, &rep.to_string(),
            );
            stage_reports.push(rep);
        }

        // Helper: dial dedicated `qlink-bulk/2` (with BindBulk) or fallback to active `qlink/2` conn
        let mut autotest_bulk_session: Option<ViewerSession> = None;
        let bulk_conn_res: anyhow::Result<(quinn::Connection, &'static str)> = async {
            let default_stun = derive_stun_addr_from_hub(&hub_ws_url);
            match ViewerSession::connect_with_policy_ex(
                &identity,
                ViewerConnectOptions {
                    hub_ws_url: hub_ws_url.clone(),
                    stun_addr: default_stun,
                    target_device_id: target_id.clone(),
                    force_relay,
                    p2p_grace: Duration::from_millis(4000),
                },
                false,
                allow_pure_relay,
                true,
            )
            .await
            {
                Ok(mut s) => {
                    let first_res = tokio::time::timeout(Duration::from_millis(6000), s.recv_control()).await;
                    match first_res {
                        Ok(Some(first)) => {
                            let mut auth_ok = true;
                            match first.payload {
                                Some(ControlPayload::AuthChallenge(ch)) => {
                                    if let Some(code) = preset_code.as_deref().filter(|c| !c.trim().is_empty()) {
                                        let resp = qlink_advanced::assist_auth::answer_challenge(&ch, code);
                                        let _ = s.send_control(ControlPayload::AuthResponse(resp)).await;
                                        match tokio::time::timeout(Duration::from_secs(5), s.recv_control()).await {
                                            Ok(Some(m)) => {
                                                if let Some(ControlPayload::HostStatus(hs)) = m.payload {
                                                    auth_ok = hs.auth_accepted;
                                                }
                                            }
                                            _ => auth_ok = false,
                                        }
                                    } else {
                                        auth_ok = false;
                                    }
                                }
                                Some(ControlPayload::HostStatus(hs)) => {
                                    auth_ok = hs.auth_accepted;
                                }
                                _ => {}
                            }
                            if auth_ok {
                                if s.send_bind_bulk(&identity, &sid).await.is_ok() {
                                    let dl = Instant::now() + Duration::from_secs(2);
                                    while Instant::now() < dl {
                                        let rem = dl.saturating_duration_since(Instant::now());
                                        match tokio::time::timeout(rem, s.recv_control()).await {
                                            Ok(Some(m)) if matches!(m.payload, Some(ControlPayload::HostStatus(_))) => break,
                                            Ok(Some(_)) => continue,
                                            _ => break,
                                        }
                                    }
                                }
                                let c = s.conn.clone();
                                autotest_bulk_session = Some(s);
                                Ok((c, "qlink-bulk/2"))
                            } else if let Some(live) = live_conn_opt.clone() {
                                qlink_media::diagnostics::dev_telemetry().emit(
                                    "WARN", "CONNECTED", "feature.file", "bulk_dial_fallback", "warn",
                                    0, &run_id, &sid, r#"{"reason":"bulk_auth_rejected"}"#,
                                );
                                s.conn.close(0u32.into(), b"autotest bulk auth rejected");
                                Ok((live, "qlink/2-fallback"))
                            } else {
                                anyhow::bail!("qlink-bulk/2 auth rejected")
                            }
                        }
                        other => {
                            let reason = if matches!(other, Ok(None)) {
                                "ctrl_stream_eof"
                            } else {
                                "ctrl_handshake_timeout"
                            };
                            if let Some(live) = live_conn_opt.clone() {
                                qlink_media::diagnostics::dev_telemetry().emit(
                                    "WARN", "CONNECTED", "feature.file", "bulk_dial_fallback", "warn",
                                    0, &run_id, &sid, &serde_json::json!({ "reason": reason }).to_string(),
                                );
                                s.conn.close(0u32.into(), b"autotest bulk fallback");
                                Ok((live, "qlink/2-fallback"))
                            } else {
                                anyhow::bail!("qlink-bulk/2 handshake failed: {reason}")
                            }
                        }
                    }
                }
                Err(e) => {
                    if let Some(live) = live_conn_opt.clone() {
                        qlink_media::diagnostics::dev_telemetry().emit(
                            "WARN", "CONNECTED", "feature.file", "bulk_dial_fallback", "warn",
                            0, &run_id, &sid, &serde_json::json!({ "reason": e.to_string() }).to_string(),
                        );
                        Ok((live, "qlink/2-fallback"))
                    } else {
                        Err(e)
                    }
                }
            }
        }
        .await;

        let mut remote_cleanup_dir: Option<String> = None;

        // T6: Multi-Volume Small-File Burst (32 x 16 KiB) + 8 MiB Bidirectional File Transfer under 22M Video
        if !cancel_flag.load(Ordering::Acquire) {
            update_status(6, "T6_bulk_file_small_and_8m", "多体量文件压测(32×16KB小文件突发 + 8MiB双向)", true, None);
            let t0 = Instant::now();
            send_intent_ex(0, 22_000, 60, 100, false);
            qlink_media::diagnostics::dev_telemetry().emit(
                "INFO", "CONNECTED", "autotest.stage", "stage_start", "ok", 0, &run_id, &sid,
                r#"{"idx":6,"stage_id":"T6_bulk_file_small_and_8m","small_files":32,"mid_mib":8}"#,
            );
            let t6_res: serde_json::Value = match &bulk_conn_res {
                Ok((conn, mode)) => {
                    let drives = tokio::time::timeout(
                        Duration::from_secs(12),
                        qlink_tools::file_transfer::list_remote_dir_with_path(conn, "DRIVES"),
                    ).await;
                    let downloads = tokio::time::timeout(
                        Duration::from_secs(12),
                        qlink_tools::file_transfer::list_remote_dir_with_path(conn, "DOWNLOADS"),
                    ).await;
                    let drives_ok = matches!(drives, Ok(Ok(_)));
                    let (dl_dir_ok, remote_base, dl_err) = match downloads {
                        Ok(Ok((resolved, _))) => (true, resolved, String::new()),
                        Ok(Err(e)) => (false, String::new(), format!("list_downloads_error: {e}")),
                        Err(_) => (false, String::new(), "list_downloads_timeout".to_string()),
                    };
                    let mut small_ok = 0u32;
                    let mut mid_up_ok = false;
                    let mut mid_dn_ok = false;
                    let mut mid_match = false;
                    let mut mid_up_mbps = 0.0_f64;
                    let mut mid_dn_mbps = 0.0_f64;
                    let mut xfer_err = dl_err;

                    if dl_dir_ok {
                        let _ = std::fs::create_dir_all(&work_dir);
                        let sep = if remote_base.ends_with('\\') || remote_base.ends_with('/') { "" } else { "\\" };
                        remote_cleanup_dir = Some(remote_base.clone());
                        let coord_c = link_coord.clone();
                        let is_bulk_alpn = qlink_net::identity::is_bulk_v2_connection(conn);
                        let pacer: qlink_tools::BulkPaceFn = Arc::new(move |bytes: usize| {
                            let now = Instant::now();
                            coord_c.lock().map(|mut c| {
                                let lan_ok = c.route()
                                    == qlink_media::link_coordinator::RouteBudgetKind::LanDirect
                                    && !c.snapshot(now).bulk_paused;
                                if is_bulk_alpn && lan_ok {
                                    Duration::ZERO
                                } else {
                                    c.bulk_pace_delay(bytes, now)
                                }
                            }).unwrap_or(Duration::ZERO)
                        });
                        // 32 x 16 KiB rapid small-file burst (tests stream creation & metadata throughput)
                        let small_local = work_dir.join("qlink_at3_16k.bin");
                        if write_streaming_probe_file(&small_local, 16 * 1024, 0x3A).is_ok() {
                            for i in 0..32u32 {
                                if cancel_flag.load(Ordering::Acquire) { break; }
                                let rsmall = format!("{remote_base}{sep}qlink_at3_s_{i}.bin");
                                if let Ok(Ok(rep)) = tokio::time::timeout(
                                    Duration::from_secs(10),
                                    qlink_tools::file_transfer::upload_file_resumable_paced(conn, &small_local, &rsmall, Some(&pacer), |_, _| {}),
                                ).await {
                                    if rep.total_size == 16 * 1024 { small_ok += 1; }
                                }
                            }
                            let _ = std::fs::remove_file(&small_local);
                        }
                        // 8 MiB medium file bidirectional upload + download + bit-exact verify
                        const MID_SIZE: usize = 8 * 1024 * 1024;
                        let local_up = work_dir.join("qlink_at3_8m_up.bin");
                        let local_dn = work_dir.join("qlink_at3_8m_dn.bin");
                        let rpath = format!("{remote_base}{sep}qlink_at3_8m.bin");
                        if let Err(e) = write_streaming_probe_file(&local_up, MID_SIZE, 0x55) {
                            xfer_err = format!("write_8m_err: {e}");
                        } else {
                            let up_t0 = Instant::now();
                            match tokio::time::timeout(
                                Duration::from_secs(60),
                                qlink_tools::file_transfer::upload_file_resumable_paced(conn, &local_up, &rpath, Some(&pacer), |_, _| {}),
                            ).await {
                                Ok(Ok(rep)) => {
                                    mid_up_ok = rep.total_size as usize == MID_SIZE;
                                    mid_up_mbps = (rep.total_size as f64 / (1024.0 * 1024.0)) / up_t0.elapsed().as_secs_f64().max(0.001);
                                }
                                Ok(Err(e)) => xfer_err = format!("8m_up: {e}"),
                                Err(_) => xfer_err = "8m_up_timeout".into(),
                            }
                            if mid_up_ok {
                                let _ = std::fs::remove_file(&local_dn);
                                let dn_t0 = Instant::now();
                                match tokio::time::timeout(
                                    Duration::from_secs(60),
                                    qlink_tools::file_transfer::download_file_resumable(conn, &rpath, &local_dn, 0, |_, _| {}),
                                ).await {
                                    Ok(Ok(rep)) => {
                                        mid_dn_ok = rep.total_size as usize == MID_SIZE;
                                        mid_dn_mbps = (rep.total_size as f64 / (1024.0 * 1024.0)) / dn_t0.elapsed().as_secs_f64().max(0.001);
                                        mid_match = verify_streaming_probe_file(&local_dn, MID_SIZE, 0x55);
                                    }
                                    Ok(Err(e)) => xfer_err = format!("8m_dn: {e}"),
                                    Err(_) => xfer_err = "8m_dn_timeout".into(),
                                }
                            }
                            let _ = std::fs::remove_file(&local_up);
                            let _ = std::fs::remove_file(&local_dn);
                        }
                    }
                    let passed = drives_ok && dl_dir_ok && small_ok == 32 && mid_up_ok && mid_dn_ok && mid_match;
                    serde_json::json!({
                        "stage_id": "T6_bulk_file_small_and_8m",
                        "stage_name": "多体量文件压测(32×16KB小文件突发 + 8MiB双向)",
                        "bulk_mode": mode,
                        "small_files_ok": small_ok,
                        "mid_8m_upload_mb_per_s": (mid_up_mbps * 100.0).round() / 100.0,
                        "mid_8m_download_mb_per_s": (mid_dn_mbps * 100.0).round() / 100.0,
                        "byte_exact_match": mid_match,
                        "error": xfer_err,
                        "passed": passed,
                    })
                }
                Err(e) => serde_json::json!({
                    "stage_id": "T6_bulk_file_small_and_8m",
                    "stage_name": "多体量文件压测(32×16KB小文件突发 + 8MiB双向)",
                    "error": format!("bulk_conn_failed: {e}"),
                    "passed": false,
                }),
            };
            let ok = t6_res.get("passed").and_then(|v| v.as_bool()).unwrap_or(false);
            qlink_media::diagnostics::dev_telemetry().emit(
                if ok { "INFO" } else { "ERROR" }, "CONNECTED", "autotest.stage", "stage_end",
                if ok { "ok" } else { "err" }, t0.elapsed().as_millis() as u64, &run_id, &sid, &t6_res.to_string(),
            );
            stage_reports.push(t6_res);
        }

        // T7: EXTREME 64 MiB Bidirectional File Stress under 30M Video (128 MiB total bidirectional + streaming bit verify!)
        if !cancel_flag.load(Ordering::Acquire) {
            update_status(7, "T7_bulk_file_64m_extreme", "64MiB超大文件极限双向压测(30M视频并发+全字节校验)", true, None);
            let t0 = Instant::now();
            send_intent_ex(0, 30_000, 60, 100, false);
            qlink_media::diagnostics::dev_telemetry().emit(
                "INFO", "CONNECTED", "autotest.stage", "stage_start", "ok", 0, &run_id, &sid,
                r#"{"idx":7,"stage_id":"T7_bulk_file_64m_extreme","size_mib":64,"bidirectional_mib":128}"#,
            );
            let t7_res: serde_json::Value = match (&bulk_conn_res, &remote_cleanup_dir) {
                (Ok((conn, mode)), Some(remote_base)) => {
                    const BIG_SIZE: usize = 64 * 1024 * 1024; // 64 MiB!
                    let sep = if remote_base.ends_with('\\') || remote_base.ends_with('/') { "" } else { "\\" };
                    let run_tag = &run_id[run_id.len().saturating_sub(6)..];
                    let local_up = work_dir.join(format!("qlink_at3_64m_up_{run_tag}.bin"));
                    let local_dn = work_dir.join(format!("qlink_at3_64m_dn_{run_tag}.bin"));
                    let rpath = format!("{remote_base}{sep}qlink_at3_64m_{run_tag}.bin");
                    let coord_c = link_coord.clone();
                    let is_bulk_alpn = qlink_net::identity::is_bulk_v2_connection(conn);
                    let pacer: qlink_tools::BulkPaceFn = Arc::new(move |bytes: usize| {
                        let now = Instant::now();
                        coord_c.lock().map(|mut c| {
                            let lan_ok = c.route()
                                == qlink_media::link_coordinator::RouteBudgetKind::LanDirect
                                && !c.snapshot(now).bulk_paused;
                            if is_bulk_alpn && lan_ok {
                                Duration::ZERO
                            } else {
                                c.bulk_pace_delay(bytes, now)
                            }
                        }).unwrap_or(Duration::ZERO)
                    });
                    // Spawn concurrent video-health sampler while 64 MiB upload+download runs!
                    let sampler_stop = Arc::new(std::sync::atomic::AtomicBool::new(false));
                    let sampler_stop_c = sampler_stop.clone();
                    let sampler_snap = latest_snap.clone();
                    let sampler_motion = motion.clone();
                    let sampler_task = tokio::spawn(async move {
                        let mut snaps = Vec::new();
                        let mut tick = 0u32;
                        while !sampler_stop_c.load(Ordering::Acquire) {
                            sampler_motion.add_mouse_rel(if tick % 2 == 0 { 16 } else { -16 }, 0);
                            tick = tick.wrapping_add(1);
                            tokio::time::sleep(Duration::from_millis(500)).await;
                            if let Some(v) = sampler_snap.lock().ok().and_then(|g| g.clone()) {
                                snaps.push(v);
                            }
                        }
                        snaps
                    });

                    let mut up_ok = false;
                    let mut dn_ok = false;
                    let mut hash_match = false;
                    let mut up_mbps = 0.0_f64;
                    let mut dn_mbps = 0.0_f64;
                    let mut xfer_err = String::new();

                    let up_path_for_write = local_up.clone();
                    let write_res = tokio::task::spawn_blocking(move || {
                        write_streaming_probe_file(&up_path_for_write, BIG_SIZE, 0x9C)
                    })
                    .await
                    .unwrap_or_else(|e| Err(std::io::Error::other(format!("spawn_blocking join: {e}"))));
                    if let Err(e) = write_res {
                        xfer_err = format!("write_64m_err: {e}");
                    } else {
                        let up_t0 = Instant::now();
                        match tokio::time::timeout(
                            Duration::from_secs(180),
                            qlink_tools::file_transfer::upload_file_resumable_paced(conn, &local_up, &rpath, Some(&pacer), |_, _| {}),
                        ).await {
                            Ok(Ok(rep)) => {
                                up_ok = rep.total_size as usize == BIG_SIZE;
                                up_mbps = (rep.total_size as f64 / (1024.0 * 1024.0)) / up_t0.elapsed().as_secs_f64().max(0.001);
                            }
                            Ok(Err(e)) => xfer_err = format!("64m_up: {e}"),
                            Err(_) => xfer_err = "64m_up_timeout".into(),
                        }
                        // Free 64 MiB flash immediately before starting download so peak disk usage stays 64 MiB!
                        let _ = std::fs::remove_file(&local_up);
                        if up_ok && !cancel_flag.load(Ordering::Acquire) {
                            let _ = std::fs::remove_file(&local_dn);
                            let dn_t0 = Instant::now();
                            match tokio::time::timeout(
                                Duration::from_secs(180),
                                qlink_tools::file_transfer::download_file_resumable(conn, &rpath, &local_dn, 0, |_, _| {}),
                            ).await {
                                Ok(Ok(rep)) => {
                                    dn_ok = rep.total_size as usize == BIG_SIZE;
                                    dn_mbps = (rep.total_size as f64 / (1024.0 * 1024.0)) / dn_t0.elapsed().as_secs_f64().max(0.001);
                                    let dn_path_for_verify = local_dn.clone();
                                    hash_match = tokio::task::spawn_blocking(move || {
                                        verify_streaming_probe_file(&dn_path_for_verify, BIG_SIZE, 0x9C)
                                    })
                                    .await
                                    .unwrap_or(false);
                                }
                                Ok(Err(e)) => xfer_err = format!("64m_dn: {e}"),
                                Err(_) => xfer_err = "64m_dn_timeout".into(),
                            }
                        }
                        let _ = std::fs::remove_file(&local_dn);
                    }
                    sampler_stop.store(true, Ordering::Release);
                    let video_snaps = sampler_task.await.unwrap_or_default();
                    let vid_summary = summarize_autotest_stage("T7_video_under_64m", "64MiB期间视频质量", &video_snaps, serde_json::json!({}));
                    let vid_ok = vid_summary.get("passed").and_then(|v| v.as_bool()).unwrap_or(false);
                    let passed = up_ok && dn_ok && hash_match && vid_ok;
                    serde_json::json!({
                        "stage_id": "T7_bulk_file_64m_extreme",
                        "stage_name": "64MiB超大文件极限双向压测(30M视频并发+全字节校验)",
                        "bulk_mode": mode,
                        "size_mib": 64,
                        "upload_ok": up_ok,
                        "upload_mb_per_s": (up_mbps * 100.0).round() / 100.0,
                        "download_ok": dn_ok,
                        "download_mb_per_s": (dn_mbps * 100.0).round() / 100.0,
                        "byte_exact_match": hash_match,
                        "video_during_64m": vid_summary,
                        "error": xfer_err,
                        "passed": passed,
                    })
                }
                _ => serde_json::json!({
                    "stage_id": "T7_bulk_file_64m_extreme",
                    "stage_name": "64MiB超大文件极限双向压测(30M视频并发+全字节校验)",
                    "error": "bulk_conn_or_downloads_dir_unavailable",
                    "passed": false,
                }),
            };
            let ok = t7_res.get("passed").and_then(|v| v.as_bool()).unwrap_or(false);
            qlink_media::diagnostics::dev_telemetry().emit(
                if ok { "INFO" } else { "ERROR" }, "CONNECTED", "autotest.stage", "stage_end",
                if ok { "ok" } else { "err" }, t0.elapsed().as_millis() as u64, &run_id, &sid, &t7_res.to_string(),
            );
            stage_reports.push(t7_res);
        }

        // T8: ConPTY High-Throughput Output Flood + Ordered IME/Backspace/Enter Sandbox Verification + Remote File Cleanup
        if !cancel_flag.load(Ordering::Acquire) {
            update_status(8, "T8_pty_ime_flood_verify", "ConPTY高频刷屏+退格回车保序回环+清理压测文件", true, None);
            let t0 = Instant::now();
            qlink_media::diagnostics::dev_telemetry().emit(
                "INFO", "CONNECTED", "autotest.stage", "stage_start", "ok", 0, &run_id, &sid,
                r#"{"idx":8,"stage_id":"T8_pty_ime_flood_verify"}"#,
            );
            let t8_res: serde_json::Value = match &bulk_conn_res {
                Ok((conn, mode)) => {
                    let pty_sid = format!("at3-pty-{}", &run_id[run_id.len().saturating_sub(6)..]);
                    match tokio::time::timeout(
                        Duration::from_secs(8),
                        qlink_tools::terminal::RemoteTerminalClient::attach(conn, &pty_sid, 120, 36, None),
                    ).await {
                        Ok(Ok(mut term)) => {
                            let cleanup = if let Some(ref base) = remote_cleanup_dir {
                                let sep = if base.ends_with('\\') || base.ends_with('/') { "" } else { "\\" };
                                format!("del /f /q \"{base}{sep}qlink_at3_*.bin\" \"{base}{sep}qlink_at3_*.qlink-part-*\" 2>nul & ")
                            } else {
                                String::new()
                            };
                            // Exercise high-rate stdout flood (120 lines) + Backspace (`\x08`) + Enter (`\r\n`) ordering inside sandboxed ConPTY!
                            let flood_cmd = format!(
                                "{cleanup}for /L %i in (1,1,120) do @echo QLINK_FLOOD_%i_ABCDEFGHIJKLMNOPQRSTUVWXYZ0123456789\r\n"
                            );
                            let w1 = term.write_input(flood_cmd.as_bytes()).await.is_ok();
                            let resize_ok = term.resize(140, 42).await.is_ok();
                            let mut flood_done = false;
                            let mut ime_sent = false;
                            let mut w2 = false;
                            let mut ime_ok = false;
                            let mut total_out_bytes = 0usize;
                            let mut accum = String::new();
                            let flood_wait_dl = Instant::now() + Duration::from_secs(4);
                            let dl = Instant::now() + Duration::from_secs(12);
                            while Instant::now() < dl && !(flood_done && ime_ok) {
                                if !ime_sent && (flood_done || Instant::now() >= flood_wait_dl) {
                                    ime_sent = true;
                                    // Allow cmd.exe prompt to settle after 120-line flood, then use VT100 DEL (\x7f)
                                    // which Windows ConPTY translates to Backspace rubout reliably.
                                    tokio::time::sleep(Duration::from_millis(250)).await;
                                    let ime_cmd = b"echo QLINK_IME_XX\x7f\x7fOK\r\n";
                                    w2 = term.write_input(ime_cmd).await.is_ok();
                                }
                                let rem = dl.saturating_duration_since(Instant::now()).min(Duration::from_millis(500));
                                match tokio::time::timeout(rem, term.recv_event()).await {
                                    Ok(Ok(Some(qlink_tools::terminal::TerminalEvent::Output(b))))
                                    | Ok(Ok(Some(qlink_tools::terminal::TerminalEvent::Scrollback(b)))) => {
                                        total_out_bytes += b.len();
                                        let s = String::from_utf8_lossy(&b);
                                        let clean = strip_ansi_csi(&s);
                                        accum.push_str(&clean);
                                        if accum.len() > 32768 {
                                            let drain_to = accum.len() - 16384;
                                            let mut cut = drain_to;
                                            while cut < accum.len() && !accum.is_char_boundary(cut) { cut += 1; }
                                            accum.drain(..cut);
                                        }
                                        if accum.contains("QLINK_FLOOD_120") { flood_done = true; }
                                        if accum.contains("QLINK_IME_OK") { ime_ok = true; }
                                    }
                                    Err(_) => continue,
                                    _ => break,
                                }
                            }
                            let _ = term.kill().await;
                            serde_json::json!({
                                "stage_id": "T8_pty_ime_flood_verify",
                                "stage_name": "ConPTY高频刷屏+退格回车保序回环+清理压测文件",
                                "bulk_mode": mode,
                                "write_ok": w1 && w2,
                                "resize_ok": resize_ok,
                                "flood_120_done": flood_done,
                                "ime_backspace_enter_ok": ime_ok,
                                "output_bytes": total_out_bytes,
                                "passed": w1 && w2 && resize_ok && flood_done && ime_ok,
                            })
                        }
                        Ok(Err(e)) => serde_json::json!({
                            "stage_id": "T8_pty_ime_flood_verify",
                            "stage_name": "ConPTY高频刷屏+退格回车保序回环+清理压测文件",
                            "error": e.to_string(),
                            "passed": false,
                        }),
                        Err(_) => serde_json::json!({
                            "stage_id": "T8_pty_ime_flood_verify",
                            "stage_name": "ConPTY高频刷屏+退格回车保序回环+清理压测文件",
                            "error": "pty_attach_timeout",
                            "passed": false,
                        }),
                    }
                }
                Err(e) => serde_json::json!({
                    "stage_id": "T8_pty_ime_flood_verify",
                    "stage_name": "ConPTY高频刷屏+退格回车保序回环+清理压测文件",
                    "error": format!("bulk_conn_failed: {e}"),
                    "passed": false,
                }),
            };
            let ok = t8_res.get("passed").and_then(|v| v.as_bool()).unwrap_or(false);
            qlink_media::diagnostics::dev_telemetry().emit(
                if ok { "INFO" } else { "ERROR" }, "CONNECTED", "autotest.stage", "stage_end",
                if ok { "ok" } else { "err" }, t0.elapsed().as_millis() as u64, &run_id, &sid, &t8_res.to_string(),
            );
            stage_reports.push(t8_res);
        }

        // T9: 20-Second ALL-CHANNELS CHAOS MAX (35M Video + 16 MiB Bulk Upload + 120Hz Input + 1.5s Quality Switch + Annotation!)
        if !cancel_flag.load(Ordering::Acquire) {
            update_status(9, "T9_chaos_max_all_channels", "20秒全通道地狱大满贯(35M视频+16MiB文件+120Hz输入+高频切档)", true, None);
            let t0 = Instant::now();
            qlink_media::diagnostics::dev_telemetry().emit(
                "INFO", "CONNECTED", "autotest.stage", "stage_start", "ok", 0, &run_id, &sid,
                r#"{"idx":9,"stage_id":"T9_chaos_max_all_channels","duration_secs":20}"#,
            );
            // Launch background 16 MiB file upload on `qlink-bulk/2` concurrently with video/input/switching!
            let bulk_bg_handle = if let (Ok((conn, _)), Some(remote_base)) = (&bulk_conn_res, &remote_cleanup_dir) {
                let conn_c = conn.clone();
                let sep = if remote_base.ends_with('\\') || remote_base.ends_with('/') { "" } else { "\\" };
                let run_tag = &run_id[run_id.len().saturating_sub(6)..];
                let rpath = format!("{remote_base}{sep}qlink_at3_chaos16m_{run_tag}.bin");
                let local_p = work_dir.join(format!("qlink_at3_chaos16m_{run_tag}.bin"));
                let coord_c = link_coord.clone();
                let is_bulk_alpn = qlink_net::identity::is_bulk_v2_connection(&conn_c);
                Some(tokio::spawn(async move {
                    const SZ: usize = 16 * 1024 * 1024;
                    let lp_write = local_p.clone();
                    let w_ok = tokio::task::spawn_blocking(move || {
                        write_streaming_probe_file(&lp_write, SZ, 0xCC)
                    })
                    .await
                    .is_ok_and(|r| r.is_ok());
                    if !w_ok {
                        return (false, 0.0_f64);
                    }
                    let pacer: qlink_tools::BulkPaceFn = Arc::new(move |bytes: usize| {
                        let now = Instant::now();
                        coord_c.lock().map(|mut c| {
                            let lan_ok = c.route()
                                == qlink_media::link_coordinator::RouteBudgetKind::LanDirect
                                && !c.snapshot(now).bulk_paused;
                            if is_bulk_alpn && lan_ok { Duration::ZERO } else { c.bulk_pace_delay(bytes, now) }
                        }).unwrap_or(Duration::ZERO)
                    });
                    let bt0 = Instant::now();
                    let ok = matches!(
                        tokio::time::timeout(
                            Duration::from_secs(45),
                            qlink_tools::file_transfer::upload_file_resumable_paced(&conn_c, &local_p, &rpath, Some(&pacer), |_, _| {}),
                        ).await,
                        Ok(Ok(rep)) if rep.total_size as usize == SZ
                    );
                    let mbps = (SZ as f64 / (1024.0 * 1024.0)) / bt0.elapsed().as_secs_f64().max(0.001);
                    let _ = std::fs::remove_file(&local_p);
                    (ok, mbps)
                }))
            } else {
                None
            };

            let mut t9_samples = Vec::new();
            let chaos_start = Instant::now();
            let mut switch_idx = 0u32;
            let mut tick = 0u32;
            while chaos_start.elapsed() < Duration::from_secs(20) && !cancel_flag.load(Ordering::Acquire) {
                // Switch quality/intent/FPS 20 times (every ~1.0s) while bulk file & 120Hz mouse run!
                if tick % 100 == 0 {
                    match switch_idx % 5 {
                        0 => send_intent_ex(0, 35_000, 60, 100, true),
                        1 => send_intent_ex(2, 28_000, 120, 100, false),
                        2 => send_intent_ex(1, 20_000, 60, 100, false),
                        3 => send_intent_ex(0, 12_000, 60, 100, false),
                        _ => send_intent_ex(0, 5_000, 60, 75, false),
                    }
                    switch_idx += 1;
                }
                let angle = (tick as f32 / 25.0) * std::f32::consts::TAU;
                motion.add_mouse_rel((angle.cos() * 20.0).round() as i32, (angle.sin() * 20.0).round() as i32);
                tokio::time::sleep(Duration::from_millis(10)).await;
                tick = tick.wrapping_add(1);
                if tick % 50 == 0 {
                    if let Some(v) = latest_snap.lock().ok().and_then(|g| g.clone()) {
                        t9_samples.push(v);
                    }
                }
            }
            let (bg_bulk_ok, bg_bulk_mbps) = match bulk_bg_handle {
                Some(h) => {
                    if cancel_flag.load(Ordering::Acquire) {
                        h.abort();
                        (false, 0.0)
                    } else {
                        h.await.unwrap_or((false, 0.0))
                    }
                }
                None => (false, 0.0),
            };
            // Clean up all autotest remote probe & partial staging files via ConPTY, then kill PTY cleanly!
            if let (Ok((conn, _)), Some(remote_base)) = (&bulk_conn_res, &remote_cleanup_dir) {
                let sep = if remote_base.ends_with('\\') || remote_base.ends_with('/') { "" } else { "\\" };
                let pty_sid = format!("at3-cln-{}", &run_id[run_id.len().saturating_sub(6)..]);
                if let Ok(Ok(mut term)) = tokio::time::timeout(
                    Duration::from_secs(4),
                    qlink_tools::terminal::RemoteTerminalClient::attach(conn, &pty_sid, 80, 24, None),
                ).await {
                    let cmd = format!(
                        "cmd /c del /f /q \"{remote_base}{sep}qlink_at3_*.bin\" \"{remote_base}{sep}*.qlink-part-*\" 2>nul\r\n"
                    );
                    let _ = term.write_input(cmd.as_bytes()).await;
                    tokio::time::sleep(Duration::from_millis(800)).await;
                    let _ = term.kill().await;
                }
            }
            let mut rep = summarize_autotest_stage(
                "T9_chaos_max_all_channels",
                "20秒全通道地狱大满贯(35M视频+16MiB文件+120Hz输入+高频切档)",
                &t9_samples,
                serde_json::json!({
                    "switches": switch_idx,
                    "concurrent_16m_bulk_ok": bg_bulk_ok,
                    "concurrent_16m_mb_per_s": (bg_bulk_mbps * 100.0).round() / 100.0,
                }),
            );
            if !bg_bulk_ok || bg_bulk_mbps <= 0.0 {
                if let Some(obj) = rep.as_object_mut() {
                    obj.insert("passed".into(), serde_json::json!(false));
                }
            }
            let ok = rep.get("passed").and_then(|v| v.as_bool()).unwrap_or(false);
            qlink_media::diagnostics::dev_telemetry().emit(
                if ok { "INFO" } else { "WARN" }, "CONNECTED", "autotest.stage", "stage_end",
                if ok { "ok" } else { "warn" }, t0.elapsed().as_millis() as u64, &run_id, &sid, &rep.to_string(),
            );
            stage_reports.push(rep);
        }

        if let Some(bs) = autotest_bulk_session.take() {
            bs.close();
        }

        // T10: Post-Chaos Auto-Quality Recovery & Stability Soak (10s)
        run_stage!(10, "T10_recovery_stability_soak", "极限轰炸后自动恢复稳态验收", 10, true, serde_json::json!({"mode":"auto","fps":60}), {
            send_intent_ex(0, 0, 60, 100, false);
        });

        // Guaranteed safety cleanup even if cancelled mid-run
        let _ = cmd_tx.try_send(OutboundCmd::HostCommand(qlink_proto::control::HostCommand {
            action: 2,
            enabled: false,
            arg: String::new(),
        }));
        let _ = cmd_tx.try_send(OutboundCmd::HostCommand(qlink_proto::control::HostCommand {
            action: 3,
            enabled: false,
            arg: String::new(),
        }));
        let _ = cmd_tx.try_send(OutboundCmd::HostCommand(qlink_proto::control::HostCommand {
            action: 14,
            enabled: true,
            arg: String::new(),
        }));
        send_intent_ex(0, 0, 60, 100, false);
        if !stage7_was_active {
            let _ = apply_mobile_stage7_capture(false, false);
        }

        let cancelled = cancel_flag.load(Ordering::Acquire);
        let passed_count = stage_reports
            .iter()
            .filter(|r| r.get("passed").and_then(|v| v.as_bool()).unwrap_or(false))
            .count();
        let suite_summary = serde_json::json!({
            "run_id": run_id,
            "cancelled": cancelled,
            "duration_ms": suite_started.elapsed().as_millis() as u64,
            "stages_completed": stage_reports.len(),
            "stages_passed": passed_count,
            "stages": stage_reports,
        });
        qlink_media::diagnostics::dev_telemetry().emit(
            if cancelled || passed_count < stage_reports.len() { "WARN" } else { "INFO" },
            "CONNECTED",
            "autotest.suite",
            "suite_complete",
            if cancelled { "cancelled" } else { "ok" },
            suite_started.elapsed().as_millis() as u64,
            &run_id,
            &sid,
            &suite_summary.to_string(),
        );
        running_flag.store(false, Ordering::Release);
        update_status(
            TOTAL_STAGES,
            "DONE",
            if cancelled { "已手动停止" } else { "10项全功能极限自测完成" },
            false,
            Some(suite_summary),
        );
    });

    0
}

#[cfg(not(feature = "dev-telemetry"))]
#[no_mangle]
pub unsafe extern "C" fn qlink_client_start_auto_test(_client: *mut QlinkClient) -> i32 {
    -2
}

/// Cancels an in-flight automated test suite (triggers immediate safe cleanup of privacy/mute/quality).
#[no_mangle]
pub unsafe extern "C" fn qlink_client_stop_auto_test(client: *mut QlinkClient) {
    #[cfg(not(feature = "dev-telemetry"))]
    {
        let _ = client;
        return;
    }
    #[cfg(feature = "dev-telemetry")]
    {
        if client.is_null() {
            return;
        }
        (&*client)
            .auto_test_cancel
            .store(true, std::sync::atomic::Ordering::Release);
    }
}

/// Writes the latest AutoTest status JSON into `out_buf`. Returns written bytes or negative error.
#[no_mangle]
pub unsafe extern "C" fn qlink_client_auto_test_status(
    client: *mut QlinkClient,
    out_buf: *mut c_char,
    out_cap: usize,
) -> i32 {
    if client.is_null() || out_buf.is_null() || out_cap < 2 {
        return -1;
    }
    #[cfg(not(feature = "dev-telemetry"))]
    let json = "{}".to_string();
    #[cfg(feature = "dev-telemetry")]
    let json = (&*client)
        .auto_test_status
        .lock()
        .map(|s| s.clone())
        .unwrap_or_else(|_| "{}".to_string());
    let bytes = json.as_bytes();
    let mut copy_len = bytes.len().min(out_cap - 1);
    while copy_len > 0 && !json.is_char_boundary(copy_len) {
        copy_len -= 1;
    }
    std::ptr::copy_nonoverlapping(bytes.as_ptr(), out_buf.cast::<u8>(), copy_len);
    *out_buf.add(copy_len) = 0;
    copy_len as i32
}

#[no_mangle]
pub unsafe extern "C" fn qlink_client_request_codec_fallback(
    client: *mut QlinkClient,
    from_codec: u8,
    to_codec: u8,
    reason_utf8: *const c_char,
) {
    if client.is_null() {
        return;
    }
    let client = &*client;
    // Remove failed HEVC bit locally so reconnects don't re-enter broken HEVC path
    if from_codec == qlink_proto::control::VideoCodec::H265 as u8 {
        if let Ok(mut g) = client.video_caps.lock() {
            g.codec_mask &= !QLINK_CODEC_MASK_HEVC;
        }
    }
    let reason = read_c_str(reason_utf8).unwrap_or_else(|| "mobile_decoder_fallback".into());
    try_send_cmd(
        client,
        OutboundCmd::CodecFallback(qlink_proto::control::CodecFallback {
            from_codec: i32::from(from_codec),
            to_codec: i32::from(to_codec),
            reason,
        }),
    );
}

/// Sends a Phase 4 Host security/utility command from mobile (`1=Lock`, `2=PrivacyScreen`, `3=MuteHost`, `4=SendWol`).
#[no_mangle]
pub unsafe extern "C" fn qlink_client_send_host_command(
    client: *mut QlinkClient,
    action: i32,
    enabled: bool,
    arg_utf8: *const c_char,
) {
    if client.is_null() {
        return;
    }
    let arg = read_c_str(arg_utf8).unwrap_or_default();
    let client = &*client;
    try_send_cmd(
        client,
        OutboundCmd::HostCommand(qlink_proto::control::HostCommand {
            action,
            enabled,
            arg,
        }),
    );
}

/// Sends a screen annotation stroke (works in Watch-Only and Controller modes) with interleaved
/// normalized `[x0, y0, x1, y1, ...]` coordinates (`point_count` points = `point_count * 2` floats).
#[no_mangle]
pub unsafe extern "C" fn qlink_client_send_annotation_stroke(
    client: *mut QlinkClient,
    stroke_id: u64,
    color_argb: u32,
    thickness: f32,
    points_xy: *const f32,
    point_count: usize,
) {
    if client.is_null() || points_xy.is_null() || point_count == 0 {
        return;
    }
    let count = point_count.min(256);
    let raw = std::slice::from_raw_parts(points_xy, count * 2);
    let mut points = Vec::with_capacity(count);
    for i in 0..count {
        let x = raw[i * 2];
        let y = raw[i * 2 + 1];
        if x.is_finite() && y.is_finite() {
            points.push(AnnotationPoint {
                x: x.clamp(0.0, 1.0),
                y: y.clamp(0.0, 1.0),
            });
        }
    }
    if points.is_empty() {
        return;
    }
    let client = &*client;
    try_send_cmd(
        client,
        OutboundCmd::Annotation(AnnotationEvent {
            op: AnnotationOp::Stroke as i32,
            sender_id: String::new(),
            sender_name: String::new(),
            display_index: 0,
            stroke_id,
            color_argb,
            thickness: thickness.clamp(1.0, 24.0),
            ttl_ms: 8000,
            points,
        }),
    );
}

/// Clears all screen annotations drawn by this viewer on the remote Host screen.
#[no_mangle]
pub unsafe extern "C" fn qlink_client_clear_annotations(client: *mut QlinkClient) {
    if client.is_null() {
        return;
    }
    let client = &*client;
    try_send_cmd(
        client,
        OutboundCmd::Annotation(AnnotationEvent {
            op: AnnotationOp::ClearSender as i32,
            sender_id: String::new(),
            sender_name: String::new(),
            display_index: 0,
            stroke_id: 0,
            color_argb: 0,
            thickness: 0.0,
            ttl_ms: 0,
            points: Vec::new(),
        }),
    );
}

unsafe fn write_c_buf(out_buf: *mut c_char, out_cap: usize, text: &str) -> i32 {
    if out_buf.is_null() || out_cap == 0 {
        return -1;
    }
    let bytes = text.as_bytes();
    let mut n = bytes.len().min(out_cap.saturating_sub(1));
    // Never slice mid-UTF-8 codepoint (prevents Android ART CheckJNI NewStringUTF SIGABRT!).
    while n > 0 && !text.is_char_boundary(n) {
        n -= 1;
    }
    std::ptr::copy_nonoverlapping(bytes.as_ptr(), out_buf as *mut u8, n);
    *out_buf.add(n) = 0;
    n as i32
}

fn derive_stun_addr_from_hub(hub_ws_url: &str) -> Option<std::net::SocketAddr> {
    let trimmed = hub_ws_url
        .trim()
        .trim_start_matches("wss://")
        .trim_start_matches("ws://")
        .trim_start_matches("https://")
        .trim_start_matches("http://");
    let host_port = trimmed.split('/').next().unwrap_or("");
    let host = if let Some(rest) = host_port.strip_prefix('[') {
        rest.split(']').next().unwrap_or("")
    } else {
        host_port.split(':').next().unwrap_or("")
    };
    if !host.is_empty() {
        if let Ok(ip) = host.parse::<std::net::IpAddr>() {
            return Some(std::net::SocketAddr::new(ip, 3478));
        }
    }
    "8.156.41.13:3478".parse().ok()
}

fn strip_ansi_csi(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let bytes = s.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == 0x1B && i + 1 < bytes.len() {
            if bytes[i + 1] == b'[' {
                i += 2;
                while i < bytes.len() && !(0x40..=0x7E).contains(&bytes[i]) {
                    i += 1;
                }
                if i < bytes.len() { i += 1; }
                continue;
            } else if bytes[i + 1] == b']' {
                i += 2;
                while i < bytes.len() && bytes[i] != 0x07 {
                    if bytes[i] == 0x1B && i + 1 < bytes.len() && bytes[i + 1] == b'\\' {
                        i += 2;
                        break;
                    }
                    i += 1;
                }
                if i < bytes.len() && bytes[i] == 0x07 { i += 1; }
                continue;
            }
        }
        let ch = s[i..].chars().next().unwrap();
        out.push(ch);
        i += ch.len_utf8();
    }
    out
}

async fn resolve_file_conn(
    client: &QlinkClient,
    hub_ws_url: &str,
    target_device_id: &str,
    force_relay: bool,
) -> anyhow::Result<quinn::Connection> {
    let norm_target = canonical_device_id(target_device_id);
    // Extract active primary session metadata (for Ed25519-signed `BindBulk`, path-migration sync & fallback).
    let (active_primary_sid, active_path_epoch, fallback_live_conn) = client
        .active
        .lock()
        .ok()
        .and_then(|guard| {
            let active = guard.as_ref()?;
            if active.target_device_id != norm_target {
                return None;
            }
            let sid = active.live_session_id.lock().ok().and_then(|g| g.clone());
            let epoch = active
                .live_path_epoch
                .lock()
                .ok()
                .and_then(|g| g.as_ref().map(|a| a.load(std::sync::atomic::Ordering::Acquire)))
                .unwrap_or(0);
            let conn = active
                .live_conn
                .lock()
                .ok()
                .and_then(|g| g.clone())
                .filter(|c| c.close_reason().is_none());
            Some((sid, epoch, conn))
        })
        .unwrap_or((None, 0, None));

    // 1. Reuse cached dedicated `qlink-bulk/2` file-transfer QUIC session if still alive,
    //    matching `(target, hub_ws_url, force_relay, path_epoch)` — NEVER hold `file_cache` mutex
    //    across 15-20s network dials so concurrent disconnect/file/PTY calls never block or leak!
    {
        let mut cache = client.file_cache.lock().await;
        if let Some(cached) = cache.as_ref() {
            if cached.target_device_id == norm_target
                && cached.hub_ws_url == hub_ws_url
                && cached.force_relay == force_relay
                && cached.session.conn.close_reason().is_none()
                && cached.bound_path_epoch == active_path_epoch
            {
                return Ok(cached.session.conn.clone());
            } else if cached.target_device_id == norm_target
                && cached.bound_path_epoch != active_path_epoch
            {
                tracing::info!(
                    old_epoch = cached.bound_path_epoch,
                    new_epoch = active_path_epoch,
                    "Interactive path migrated; smoothly rebuilding qlink-bulk/2 over promoted path"
                );
                let _ = cache.take();
            }
        }
    }

    // 2. Establish a fresh isolated `qlink-bulk/2` session OUTSIDE `file_cache` lock.
    let allow_pure_relay = client
        .allow_pure_relay
        .load(std::sync::atomic::Ordering::Acquire);
    let mut session = match ViewerSession::connect_with_policy_ex(
        &client.identity,
        ViewerConnectOptions {
            hub_ws_url: hub_ws_url.to_string(),
            stun_addr: derive_stun_addr_from_hub(hub_ws_url),
            target_device_id: target_device_id.to_string(),
            force_relay,
            p2p_grace: Duration::from_millis(4500),
        },
        false,
        allow_pure_relay,
        true,
    )
    .await
    {
        Ok(s) => s,
        Err(bulk_err) => {
            if let Some(live) = fallback_live_conn {
                qlink_media::diagnostics::dev_telemetry().emit(
                    "WARN", "CONNECTED", "feature.file", "bulk_dial_fallback", "warn",
                    0, "", "", &serde_json::json!({ "reason": bulk_err.to_string() }).to_string(),
                );
                tracing::warn!(
                    error = %bulk_err,
                    "qlink-bulk/2 dial failed; falling back to active interactive QUIC session"
                );
                return Ok(live);
            }
            return Err(bulk_err);
        }
    };

    let preset_code = client.assist_code.lock().ok().and_then(|g| g.clone());
    let ctrl_wait = if fallback_live_conn.is_some() {
        Duration::from_millis(4000)
    } else {
        Duration::from_secs(8)
    };
    let first = match tokio::time::timeout(ctrl_wait, session.recv_control()).await {
        Ok(Some(msg)) => msg,
        _ => {
            session.conn.close(0u32.into(), b"bulk handshake fallback");
            if let Some(live) = fallback_live_conn {
                tracing::warn!("qlink-bulk/2 control handshake timed out; falling back to active interactive QUIC session");
                return Ok(live);
            }
            anyhow::bail!("等待被控端响应超时，请确认对方在线且已开启被控");
        }
    };
    match first.payload {
        Some(ControlPayload::AuthChallenge(ch)) => {
            let Some(code) = preset_code.filter(|c| !c.trim().is_empty()) else {
                session.conn.close(0u32.into(), b"assist code required");
                anyhow::bail!("对方需要远程协助验证码，请先输入验证码后重试");
            };
            let resp = qlink_advanced::assist_auth::answer_challenge(&ch, &code);
            if let Err(e) = session.send_control(ControlPayload::AuthResponse(resp)).await {
                session.conn.close(0u32.into(), b"auth write failed");
                return Err(e);
            }
            let reply = match tokio::time::timeout(Duration::from_secs(8), session.recv_control()).await {
                Ok(Some(msg)) => msg,
                Ok(None) => {
                    session.conn.close(0u32.into(), b"auth closed");
                    anyhow::bail!("被控端已断开连接");
                }
                Err(_) => {
                    session.conn.close(0u32.into(), b"auth timeout");
                    anyhow::bail!("验证码校验超时");
                }
            };
            if let Some(ControlPayload::HostStatus(st)) = reply.payload {
                if !st.auth_accepted {
                    session.conn.close(0u32.into(), b"auth rejected");
                    anyhow::bail!("Host rejected assistance code: {}", st.auth_message);
                }
            }
        }
        Some(ControlPayload::HostStatus(st)) if !st.auth_accepted => {
            session.conn.close(0u32.into(), b"auth rejected");
            anyhow::bail!("被控端拒绝连接: {}", st.auth_message);
        }
        _ => {}
    }

    if let Some(ref pid) = active_primary_sid {
        if session.send_bind_bulk(&client.identity, pid).await.is_ok() {
            let deadline = Instant::now() + Duration::from_secs(2);
            while Instant::now() < deadline {
                let rem = deadline.saturating_duration_since(Instant::now());
                match tokio::time::timeout(rem, session.recv_control()).await {
                    Ok(Some(msg)) => {
                        if matches!(msg.payload, Some(ControlPayload::HostStatus(_))) {
                            break;
                        }
                    }
                    _ => break,
                }
            }
        }
    }

    let conn = session.conn.clone();
    let mut cache = client.file_cache.lock().await;
    // If another concurrent caller already cached a healthy matching session while we dialed,
    // reuse theirs and close our duplicate cleanly so we never leak connections.
    if let Some(existing) = cache.as_ref() {
        if existing.target_device_id == norm_target
            && existing.hub_ws_url == hub_ws_url
            && existing.force_relay == force_relay
            && existing.session.conn.close_reason().is_none()
            && existing.bound_path_epoch == active_path_epoch
        {
            session.conn.close(0u32.into(), b"duplicate bulk dial");
            return Ok(existing.session.conn.clone());
        }
    }
    *cache = Some(CachedFileSession {
        target_device_id: norm_target,
        hub_ws_url: hub_ws_url.to_string(),
        force_relay,
        bound_path_epoch: active_path_epoch,
        session,
    });
    Ok(conn)
}

fn is_transport_error(err: &anyhow::Error) -> bool {
    let msg = err.to_string().to_ascii_lowercase();
    msg.contains("connection")
        || msg.contains("closed")
        || msg.contains("reset")
        || msg.contains("timed out")
        || msg.contains("open file transfer stream")
        || msg.contains("stopped")
}

async fn invalidate_file_cache_if_matches(client: &QlinkClient, conn: &quinn::Connection) {
    let mut cache = client.file_cache.lock().await;
    if let Some(cached) = cache.as_ref() {
        if cached.session.conn.stable_id() == conn.stable_id() {
            // Evict from cache so future calls redial, WITHOUT hard-closing `conn` if it is still
            // alive (prevents a `file_list` timeout from killing concurrent in-flight 64MiB uploads!).
            let _ = cache.take();
        }
    }
}

/// Lists a remote directory over dedicated QUIC Bi-Stream (`0x03`).
/// Writes UTF-8 JSON `{"path":"...","entries":[...]}` into `out_buf` and returns byte length (>=0),
/// or negative error code with UTF-8 error text in `out_buf`. Call from a background thread.
#[no_mangle]
pub unsafe extern "C" fn qlink_client_file_list(
    client: *mut QlinkClient,
    hub_ws_url: *const c_char,
    target_device_id: *const c_char,
    remote_path: *const c_char,
    force_relay: bool,
    out_buf: *mut c_char,
    out_cap: usize,
) -> i32 {
    if client.is_null() || out_buf.is_null() || out_cap == 0 {
        return -1;
    }
    let client = &*client;
    let Some(hub) = read_c_str(hub_ws_url).filter(|s| !s.is_empty()) else {
        write_c_buf(out_buf, out_cap, "missing hub url");
        return -2;
    };
    let Some(target) = read_c_str(target_device_id).filter(|s| !s.is_empty()) else {
        write_c_buf(out_buf, out_cap, "missing target device id");
        return -3;
    };
    let path = read_c_str(remote_path).unwrap_or_default();

    let t0 = Instant::now();
    let res = client.rt.block_on(async {
        let conn = resolve_file_conn(client, &hub, &target, force_relay).await?;
        let listed = tokio::time::timeout(
            Duration::from_secs(20),
            qlink_tools::file_transfer::list_remote_dir_with_path(&conn, &path),
        )
        .await;
        let (resolved, entries) = match listed {
            Ok(Ok(pair)) => pair,
            Ok(Err(e)) => {
                // Only drop a dedicated cached session when the underlying QUIC transport failed.
                if conn.close_reason().is_some() || is_transport_error(&e) {
                    invalidate_file_cache_if_matches(client, &conn).await;
                }
                return Err(e);
            }
            Err(_) => {
                // Drop a possibly wedged cached session so the next attempt reconnects.
                invalidate_file_cache_if_matches(client, &conn).await;
                anyhow::bail!("读取远程目录超时，请重试");
            }
        };
        let payload = serde_json::json!({
            "path": resolved,
            "entries": entries,
        });
        Ok::<String, anyhow::Error>(payload.to_string())
    });

    match res {
        Ok(json) => {
            qlink_media::diagnostics::dev_telemetry().emit(
                "INFO", "CONNECTED", "feature.file", "file_list", "ok",
                t0.elapsed().as_millis() as u64, "", "",
                &serde_json::json!({ "path": path, "bytes": json.len() }).to_string(),
            );
            write_c_buf(out_buf, out_cap, &json)
        }
        Err(e) => {
            let msg = e.to_string();
            qlink_media::diagnostics::dev_telemetry().emit(
                "ERROR", "CONNECTED", "feature.file", "file_list", "err",
                t0.elapsed().as_millis() as u64, "", "",
                &serde_json::json!({ "path": path, "error": msg }).to_string(),
            );
            write_c_buf(out_buf, out_cap, &msg);
            -4
        }
    }
}

/// Downloads a remote file to `local_path` with resumable BLAKE3 verification.
/// Returns transferred bytes (>= 0) on success, or -1 with UTF-8 error text in `err_buf`.
#[no_mangle]
pub unsafe extern "C" fn qlink_client_file_download(
    client: *mut QlinkClient,
    hub_ws_url: *const c_char,
    target_device_id: *const c_char,
    remote_path: *const c_char,
    local_path: *const c_char,
    force_relay: bool,
    err_buf: *mut c_char,
    err_cap: usize,
) -> i64 {
    if client.is_null() {
        return -1;
    }
    let client = &*client;
    let Some(hub) = read_c_str(hub_ws_url).filter(|s| !s.is_empty()) else {
        write_c_buf(err_buf, err_cap, "missing hub url");
        return -1;
    };
    let Some(target) = read_c_str(target_device_id).filter(|s| !s.is_empty()) else {
        write_c_buf(err_buf, err_cap, "missing target device id");
        return -1;
    };
    let Some(rpath) = read_c_str(remote_path).filter(|s| !s.is_empty()) else {
        write_c_buf(err_buf, err_cap, "missing remote path");
        return -1;
    };
    let Some(lpath) = read_c_str(local_path).filter(|s| !s.is_empty()) else {
        write_c_buf(err_buf, err_cap, "missing local path");
        return -1;
    };

    let t0 = Instant::now();
    let res = client.rt.block_on(async {
        let conn = resolve_file_conn(client, &hub, &target, force_relay).await?;
        let report = match qlink_tools::file_transfer::download_file_resumable(
            &conn,
            &rpath,
            Path::new(&lpath),
            0,
            |_, _| {},
        )
        .await
        {
            Ok(r) => r,
            Err(e) => {
                if conn.close_reason().is_some() || is_transport_error(&e) {
                    invalidate_file_cache_if_matches(client, &conn).await;
                }
                return Err(e);
            }
        };
        Ok::<u64, anyhow::Error>(report.total_size)
    });

    match res {
        Ok(total) => {
            qlink_media::diagnostics::dev_telemetry().emit(
                "INFO", "CONNECTED", "feature.file", "file_download", "ok",
                t0.elapsed().as_millis() as u64, "", "",
                &serde_json::json!({ "bytes": total }).to_string(),
            );
            total as i64
        }
        Err(e) => {
            let msg = e.to_string();
            qlink_media::diagnostics::dev_telemetry().emit(
                "ERROR", "CONNECTED", "feature.file", "file_download", "err",
                t0.elapsed().as_millis() as u64, "", "",
                &serde_json::json!({ "error": msg }).to_string(),
            );
            write_c_buf(err_buf, err_cap, &msg);
            -1
        }
    }
}

/// Uploads `local_path` to `remote_path` on the remote host with resumable BLAKE3 verification.
/// Returns transferred bytes (>= 0) on success, or -1 with UTF-8 error text in `err_buf`.
#[no_mangle]
pub unsafe extern "C" fn qlink_client_file_upload(
    client: *mut QlinkClient,
    hub_ws_url: *const c_char,
    target_device_id: *const c_char,
    local_path: *const c_char,
    remote_path: *const c_char,
    force_relay: bool,
    err_buf: *mut c_char,
    err_cap: usize,
) -> i64 {
    if client.is_null() {
        return -1;
    }
    let client = &*client;
    let Some(hub) = read_c_str(hub_ws_url).filter(|s| !s.is_empty()) else {
        write_c_buf(err_buf, err_cap, "missing hub url");
        return -1;
    };
    let Some(target) = read_c_str(target_device_id).filter(|s| !s.is_empty()) else {
        write_c_buf(err_buf, err_cap, "missing target device id");
        return -1;
    };
    let Some(lpath) = read_c_str(local_path).filter(|s| !s.is_empty()) else {
        write_c_buf(err_buf, err_cap, "missing local path");
        return -1;
    };
    let Some(rpath) = read_c_str(remote_path).filter(|s| !s.is_empty()) else {
        write_c_buf(err_buf, err_cap, "missing remote path");
        return -1;
    };

    let active_coord = client
        .active
        .lock()
        .ok()
        .and_then(|guard| {
            let active = guard.as_ref()?;
            if active.target_device_id != canonical_device_id(&target) {
                return None;
            }
            Some(active.link_coord.clone())
        });
    let t0 = Instant::now();
    let res = client.rt.block_on(async {
        let conn = resolve_file_conn(client, &hub, &target, force_relay).await?;
        let is_bulk_alpn = qlink_net::identity::is_bulk_v2_connection(&conn);
        let upload_pacer: Option<qlink_tools::BulkPaceFn> = active_coord.map(|coord| {
            Arc::new(move |bytes: usize| {
                let now = Instant::now();
                coord
                    .lock()
                    .map(|mut c| {
                        let lan_ok = c.route()
                            == qlink_media::link_coordinator::RouteBudgetKind::LanDirect
                            && !c.snapshot(now).bulk_paused;
                        if is_bulk_alpn && lan_ok {
                            Duration::ZERO
                        } else {
                            c.bulk_pace_delay(bytes, now)
                        }
                    })
                    .unwrap_or(Duration::ZERO)
            }) as qlink_tools::BulkPaceFn
        });
        let report = match qlink_tools::file_transfer::upload_file_resumable_paced(
            &conn,
            Path::new(&lpath),
            &rpath,
            upload_pacer.as_ref(),
            |_, _| {},
        )
        .await
        {
            Ok(r) => r,
            Err(e) => {
                if conn.close_reason().is_some() || is_transport_error(&e) {
                    invalidate_file_cache_if_matches(client, &conn).await;
                }
                return Err(e);
            }
        };
        Ok::<u64, anyhow::Error>(report.total_size)
    });

    match res {
        Ok(total) => {
            qlink_media::diagnostics::dev_telemetry().emit(
                "INFO", "CONNECTED", "feature.file", "file_upload", "ok",
                t0.elapsed().as_millis() as u64, "", "",
                &serde_json::json!({ "bytes": total }).to_string(),
            );
            total as i64
        }
        Err(e) => {
            let msg = e.to_string();
            qlink_media::diagnostics::dev_telemetry().emit(
                "ERROR", "CONNECTED", "feature.file", "file_upload", "err",
                t0.elapsed().as_millis() as u64, "", "",
                &serde_json::json!({ "error": msg }).to_string(),
            );
            write_c_buf(err_buf, err_cap, &msg);
            -1
        }
    }
}

/// Sends UTF-8 text to the remote host clipboard over the active encrypted QUIC control stream.
#[no_mangle]
pub unsafe extern "C" fn qlink_client_send_clipboard(
    client: *mut QlinkClient,
    utf8_text: *const c_char,
) {
    if client.is_null() {
        return;
    }
    let Some(text) = read_c_str(utf8_text) else {
        return;
    };
    let client = &*client;
    try_send_cmd(client, OutboundCmd::Clipboard(text));
}

/// Sends a 48kHz stereo PCM i16 microphone chunk to the remote host (IMA-ADPCM compressed).
#[no_mangle]
pub unsafe extern "C" fn qlink_client_send_mic_pcm(
    client: *mut QlinkClient,
    pcm: *const i16,
    sample_count: usize,
) {
    if client.is_null() || pcm.is_null() || sample_count == 0 || sample_count > 16_384 {
        return;
    }
    let slice = std::slice::from_raw_parts(pcm, sample_count);
    let client = &*client;
    try_send_cmd(client, OutboundCmd::MicPcm(slice.to_vec()));
}

/// Opens or re-attaches a persistent ConPTY remote terminal session over QUIC Bi-Stream (`0x02`).
/// Terminal output arrives asynchronously via `qlink_client_set_event_callback` (`{"type":"pty_output",...}`).
#[no_mangle]
pub unsafe extern "C" fn qlink_client_pty_open(
    client: *mut QlinkClient,
    hub_ws_url: *const c_char,
    target_device_id: *const c_char,
    session_id: *const c_char,
    cols: u16,
    rows: u16,
    force_relay: bool,
) -> i32 {
    if client.is_null() {
        return -1;
    }
    let client = &*client;
    let Some(hub) = read_c_str(hub_ws_url).filter(|s| !s.is_empty()) else {
        return -2;
    };
    let Some(target) = read_c_str(target_device_id).filter(|s| !s.is_empty()) else {
        return -3;
    };
    let sid = read_c_str(session_id)
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "mobile-main".into());

    // Close any prior PTY session
    if let Some(old) = client.active_pty.lock().unwrap_or_else(|e| e.into_inner()).take() {
        let _ = old.tx.try_send(PtyOutbound::Close);
        old.task.abort();
    }

    let (tx, mut rx) = mpsc::channel::<PtyOutbound>(128);
    let event_cb = client.event_cb.clone();
    let cols_c = cols.clamp(40, 240);
    let rows_c = rows.clamp(12, 80);

    // Resolve QUIC connection (reusing active desktop/bulk session, with stale-cache recovery + 10s attach timeout)
    let sid_task = sid.clone();
    let hub_c = hub.clone();
    let target_c = target.clone();
    let conn_first = match client
        .rt
        .block_on(resolve_file_conn(client, &hub, &target, force_relay))
    {
        Ok(c) => c,
        Err(e) => {
            emit_event_json(
                &event_cb,
                &serde_json::json!({
                    "type": "pty_error",
                    "session_id": sid,
                    "error": e.to_string(),
                }),
            );
            return -4;
        }
    };
    let attach_first = client.rt.block_on(async {
        match tokio::time::timeout(
            Duration::from_secs(10),
            qlink_tools::terminal::RemoteTerminalClient::attach(&conn_first, &sid_task, cols_c, rows_c, None),
        )
        .await
        {
            Ok(Ok(t)) => Ok(t),
            first_fail => {
                // Stale cached bulk connection or missing BindBulk capability -> invalidate & retry once
                invalidate_file_cache_if_matches(client, &conn_first).await;
                let fresh_conn = resolve_file_conn(client, &hub_c, &target_c, force_relay).await?;
                match tokio::time::timeout(
                    Duration::from_secs(10),
                    qlink_tools::terminal::RemoteTerminalClient::attach(&fresh_conn, &sid_task, cols_c, rows_c, None),
                )
                .await
                {
                    Ok(Ok(t)) => Ok(t),
                    Ok(Err(e)) => Err(e),
                    Err(_) => Err(anyhow::anyhow!("连接远程终端超时（10s），请确认被控端已允许远程终端")),
                }
                .or_else(|e2| match first_fail {
                    Ok(Err(e1)) => Err(anyhow::anyhow!("{e2} (初次: {e1})")),
                    _ => Err(e2),
                })
            }
        }
    });
    let mut term = match attach_first {
        Ok(t) => t,
        Err(e) => {
            emit_event_json(
                &event_cb,
                &serde_json::json!({
                    "type": "pty_error",
                    "session_id": sid_task,
                    "error": e.to_string(),
                }),
            );
            return -5;
        }
    };

    let task = client.rt.spawn(async move {
        emit_event_json(
            &event_cb,
            &serde_json::json!({
                "type": "pty_ready",
                "session_id": sid_task,
            }),
        );

        loop {
            tokio::select! {
                ev = term.recv_event() => {
                    match ev {
                        Ok(Some(qlink_tools::terminal::TerminalEvent::Scrollback(bytes)))
                        | Ok(Some(qlink_tools::terminal::TerminalEvent::Output(bytes))) => {
                            let text = strip_ansi_csi(&String::from_utf8_lossy(&bytes));
                            emit_event_json(&event_cb, &serde_json::json!({
                                "type": "pty_output",
                                "session_id": sid_task,
                                "data": text,
                            }));
                        }
                        Ok(Some(qlink_tools::terminal::TerminalEvent::Error(err))) => {
                            emit_event_json(&event_cb, &serde_json::json!({
                                "type": "pty_error",
                                "session_id": sid_task,
                                "error": err,
                            }));
                            break;
                        }
                        Ok(Some(qlink_tools::terminal::TerminalEvent::Exited(code))) => {
                            emit_event_json(&event_cb, &serde_json::json!({
                                "type": "pty_exit",
                                "session_id": sid_task,
                                "code": code,
                            }));
                            break;
                        }
                        Ok(None) | Err(_) => {
                            emit_event_json(&event_cb, &serde_json::json!({
                                "type": "pty_exit",
                                "session_id": sid_task,
                                "code": 0,
                            }));
                            break;
                        }
                    }
                }
                cmd = rx.recv() => {
                    match cmd {
                        Some(PtyOutbound::Write(data)) => {
                            if term.write_input(&data).await.is_err() {
                                break;
                            }
                        }
                        Some(PtyOutbound::Resize(c, r)) => {
                            let _ = term.resize(c, r).await;
                        }
                        Some(PtyOutbound::Close) | None => {
                            let _ = term.kill().await;
                            break;
                        }
                    }
                }
            }
        }
    });

    *client.active_pty.lock().unwrap_or_else(|e| e.into_inner()) = Some(ActivePtySession { tx, task });
    0
}

#[no_mangle]
pub unsafe extern "C" fn qlink_client_pty_write(
    client: *mut QlinkClient,
    utf8_data: *const c_char,
) -> i32 {
    if client.is_null() {
        return -1;
    }
    let Some(data) = read_c_str(utf8_data) else {
        return -2;
    };
    let client = &*client;
    if let Some(pty) = client.active_pty.lock().unwrap_or_else(|e| e.into_inner()).as_ref() {
        if pty.tx.try_send(PtyOutbound::Write(data.into_bytes())).is_ok() {
            return 0;
        }
    }
    -3
}

#[no_mangle]
pub unsafe extern "C" fn qlink_client_pty_resize(
    client: *mut QlinkClient,
    cols: u16,
    rows: u16,
) -> i32 {
    if client.is_null() {
        return -1;
    }
    let client = &*client;
    if let Some(pty) = client.active_pty.lock().unwrap_or_else(|e| e.into_inner()).as_ref() {
        if pty
            .tx
            .try_send(PtyOutbound::Resize(cols.clamp(40, 240), rows.clamp(12, 80)))
            .is_ok()
        {
            return 0;
        }
    }
    -2
}

#[no_mangle]
pub unsafe extern "C" fn qlink_client_pty_close(client: *mut QlinkClient) {
    if client.is_null() {
        return;
    }
    let client = &*client;
    if let Some(pty) = client.active_pty.lock().unwrap_or_else(|e| e.into_inner()).take() {
        let _ = pty.tx.try_send(PtyOutbound::Close);
        pty.task.abort();
    }
}

/// Starts a local TCP port forward tunnel (`127.0.0.1:local_port -> remote_host:remote_port`) over QUIC.
/// Returns the actual bound local port (>0) on success, or negative error code with message in `out_buf`.
#[no_mangle]
pub unsafe extern "C" fn qlink_client_port_forward_start(
    client: *mut QlinkClient,
    hub_ws_url: *const c_char,
    target_device_id: *const c_char,
    local_port: u16,
    remote_host: *const c_char,
    remote_port: u16,
    force_relay: bool,
    out_buf: *mut c_char,
    out_cap: usize,
) -> i32 {
    if client.is_null() {
        return -1;
    }
    let client = &*client;
    let Some(hub) = read_c_str(hub_ws_url).filter(|s| !s.is_empty()) else {
        write_c_buf(out_buf, out_cap, "missing hub url");
        return -2;
    };
    let Some(target) = read_c_str(target_device_id).filter(|s| !s.is_empty()) else {
        write_c_buf(out_buf, out_cap, "missing target device id");
        return -3;
    };
    let rhost = read_c_str(remote_host)
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "127.0.0.1".into());
    if remote_port == 0 {
        write_c_buf(out_buf, out_cap, "invalid remote port");
        return -4;
    }

    let bind = SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), local_port);
    let res = client.rt.block_on(async {
        let conn = resolve_file_conn(client, &hub, &target, force_relay).await?;
        qlink_tools::port_forward::start_local_port_forward(conn, bind, rhost, remote_port).await
    });

    match res {
        Ok(handle) => {
            let bound_port = handle.local_addr().port();
            let info = format!("127.0.0.1:{} -> {}", bound_port, handle.remote_target());
            client.port_forwards.lock().unwrap_or_else(|e| e.into_inner()).insert(bound_port, handle);
            write_c_buf(out_buf, out_cap, &info);
            bound_port as i32
        }
        Err(e) => {
            write_c_buf(out_buf, out_cap, &e.to_string());
            -5
        }
    }
}

#[no_mangle]
pub unsafe extern "C" fn qlink_client_port_forward_stop(
    client: *mut QlinkClient,
    local_port: u16,
) -> i32 {
    if client.is_null() {
        return -1;
    }
    let client = &*client;
    if let Some(handle) = client.port_forwards.lock().unwrap_or_else(|e| e.into_inner()).remove(&local_port) {
        handle.stop();
        return 0;
    }
    -2
}

#[no_mangle]
pub unsafe extern "C" fn qlink_client_disconnect(client: *mut QlinkClient) {
    if client.is_null() {
        return;
    }
    let client = &*client;
    // Release `client.active` lock BEFORE calling `stop_active_session` (which locks `live_cb`),
    // eliminating AB-BA deadlock when a callback synchronously invokes `qlink_client_request_idr` etc.!
    let active_opt = {
        let mut guard = client.active.lock().unwrap_or_else(|e| e.into_inner());
        guard.take()
    };
    if let Some(active) = active_opt {
        stop_active_session(active);
    }
    let pty_opt = {
        let mut guard = client.active_pty.lock().unwrap_or_else(|e| e.into_inner());
        guard.take()
    };
    if let Some(pty) = pty_opt {
        let _ = pty.tx.try_send(PtyOutbound::Close);
        pty.task.abort();
    }
    if let Ok(mut cache) = client.file_cache.try_lock() {
        if let Some(stale) = cache.take() {
            stale.session.conn.close(0u32.into(), b"client disconnect");
        }
    }
}

#[no_mangle]
pub unsafe extern "C" fn qlink_client_record_decode_present(
    client: *mut QlinkClient,
    dec_ms: f32,
    present_ms: f32,
) {
    if client.is_null() {
        return;
    }
    let c = &*client;
    let lat_arc = c
        .active
        .lock()
        .ok()
        .and_then(|g| g.as_ref().and_then(|a| a.live_latency.lock().ok().and_then(|l| l.clone())));
    if let Some(tracker) = lat_arc {
        if let Ok(mut lt) = tracker.lock() {
            if dec_ms.is_finite() && dec_ms > 0.0 {
                lt.record_decode_ms(dec_ms.clamp(0.05, 500.0));
            }
            if present_ms.is_finite() && present_ms > 0.0 {
                lt.record_present_ms(present_ms.clamp(0.05, 500.0), None);
            }
        }
    }
    if qlink_media::perf_trace::is_enabled() {
        let now_us = qlink_media::perf_trace::qpc_now_us();
        let fid = LAST_VIDEO_FRAME_ID.load(std::sync::atomic::Ordering::Relaxed);
        let vflags = LAST_VIDEO_FRAME_FLAGS.load(std::sync::atomic::Ordering::Relaxed);
        let trace_fl = u16::from(vflags & qlink_proto::media::FLAG_KEYFRAME != 0)
            | (u16::from(vflags & qlink_proto::media::FLAG_STATIC_KEEPALIVE != 0) << 1);
        if dec_ms.is_finite() && dec_ms > 0.0 {
            let dec_us = (dec_ms.clamp(0.05, 500.0) * 1000.0) as u64;
            qlink_media::perf_trace::record_stage(
                qlink_media::perf_trace::ROLE_VIEWER,
                qlink_media::perf_trace::PerfEventKind::DecodeOut,
                fid,
                now_us,
                now_us.saturating_sub(dec_us),
                dec_us.min(u32::MAX as u64) as u32,
                0,
                0,
                0,
                0,
                trace_fl,
                0,
            );
        }
        if present_ms.is_finite() && present_ms > 0.0 {
            let pres_us = (present_ms.clamp(0.05, 500.0) * 1000.0) as u64;
            qlink_media::perf_trace::record_stage(
                qlink_media::perf_trace::ROLE_VIEWER,
                qlink_media::perf_trace::PerfEventKind::DisplayScanout,
                fid,
                now_us,
                now_us.saturating_sub(pres_us),
                pres_us.min(u32::MAX as u64) as u32,
                0,
                0,
                0,
                0,
                trace_fl,
                0,
            );
        }
    }
}

#[no_mangle]
pub unsafe extern "C" fn qlink_client_destroy(client: *mut QlinkClient) {
    if client.is_null() {
        return;
    }
    {
        let c = &*client;
        if let Ok(mut g) = c.event_cb.write() {
            *g = None;
        }
        if let Ok(mut pf) = c.port_forwards.lock() {
            for (_, h) in pf.drain() {
                h.stop();
            }
        }
    }
    qlink_client_disconnect(client);
    let boxed = Box::from_raw(client);
    // Non-blocking shutdown: safe from Android/iOS UI threads and nested runtimes alike!
    boxed.rt.shutdown_background();
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mobile_video_caps_advertises_and_filters_hevc_and_h264() {
        let mut caps = MobileVideoCaps::default();
        assert_eq!(caps.advertised_codecs(), vec![qlink_proto::control::VideoCodec::H264 as i32]);
        assert!(caps.accepts_wire_codec(qlink_proto::control::VideoCodec::H264 as u8));
        assert!(!caps.accepts_wire_codec(qlink_proto::control::VideoCodec::H265 as u8));

        caps.codec_mask |= QLINK_CODEC_MASK_HEVC;
        assert_eq!(
            caps.advertised_codecs(),
            vec![
                qlink_proto::control::VideoCodec::H265 as i32,
                qlink_proto::control::VideoCodec::H264 as i32,
            ]
        );
        assert!(caps.accepts_wire_codec(qlink_proto::control::VideoCodec::H265 as u8));
    }

    #[test]
    fn event_cb_rwlock_drains_inflight_callback_before_clearing() {
        use std::sync::atomic::{AtomicBool, Ordering};

        struct State {
            entered: AtomicBool,
            finished: AtomicBool,
        }
        unsafe extern "C" fn slow_cb(ud: *mut c_void, _json: *const c_char) {
            let st = &*(ud as *const State);
            st.entered.store(true, Ordering::Release);
            std::thread::sleep(Duration::from_millis(60));
            st.finished.store(true, Ordering::Release);
        }

        let st = Box::new(State {
            entered: AtomicBool::new(false),
            finished: AtomicBool::new(false),
        });
        let ud = &*st as *const State as usize;
        let slot = Arc::new(std::sync::RwLock::new(Some(EventCallbackSlot {
            user_data: ud,
            cb: Some(slow_cb),
        })));
        let slot_bg = slot.clone();
        let handle = std::thread::spawn(move || {
            emit_event_json(&slot_bg, &serde_json::json!({"type": "probe"}));
        });
        while !st.entered.load(Ordering::Acquire) {
            std::thread::sleep(Duration::from_millis(2));
        }
        {
            let mut g = slot.write().unwrap();
            *g = None;
        }
        assert!(
            st.finished.load(Ordering::Acquire),
            "event_cb write lock must drain in-flight callback before returning to caller"
        );
        handle.join().unwrap();
    }

    #[cfg(feature = "dev-telemetry")]
    #[test]
    fn autotest_stage_summary_computes_percentiles_and_pass_verdict() {
        let samples = vec![
            serde_json::json!({
                "rtt_ms": 78.0, "fps": 59.5, "kbps": 8100.0, "transport_loss_pct": 0.2,
                "fec_unrec_frames": 0, "local_drop_frames": 0,
                "cap_p50_ms": 1.8, "enc_p50_ms": 3.2, "net_fec_p50_ms": 40.0,
                "dec_p50_ms": 4.1, "present_p50_ms": 6.0, "codec": "HEVC"
            }),
            serde_json::json!({
                "rtt_ms": 84.0, "fps": 60.0, "kbps": 9200.0, "transport_loss_pct": 0.4,
                "fec_unrec_frames": 1, "local_drop_frames": 0,
                "cap_p50_ms": 2.1, "enc_p50_ms": 3.6, "net_fec_p50_ms": 43.0,
                "dec_p50_ms": 4.5, "present_p50_ms": 6.4, "codec": "HEVC"
            }),
        ];
        let rep = summarize_autotest_stage("S3_hd", "HD 8M", &samples, serde_json::json!({}));
        assert_eq!(rep["passed"], serde_json::json!(true));
        assert_eq!(rep["samples"], serde_json::json!(2));
        assert_eq!(rep["fec_unrec_sum"], serde_json::json!(1));
        assert_eq!(rep["kbps_max"], serde_json::json!(9200.0));
        assert_eq!(rep["codecs"], serde_json::json!(["HEVC"]));
    }

    #[test]
    fn stage7_mobile_ffi_init_capture_and_export_zip_bundles_pcapng_and_traces() {
        let ts = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_micros();
        let dir = std::env::temp_dir().join(format!("qlink_mobile_s7_{}_{ts}", std::process::id()));
        let zip_path = dir.join("mobile_export.qlink-diag.zip");
        let c_dir = std::ffi::CString::new(dir.to_string_lossy().as_ref()).unwrap();
        let c_plat = std::ffi::CString::new("android").unwrap();
        let c_zip = std::ffi::CString::new(zip_path.to_string_lossy().as_ref()).unwrap();

        unsafe {
            assert_eq!(qlink_client_init_dev_log(std::ptr::null_mut(), c_dir.as_ptr(), c_plat.as_ptr(), true), 0);
            assert_eq!(qlink_client_set_stage7_capture(true, false), 0);
            qlink_net::wire_tap::record_wire_packet(
                qlink_net::wire_tap::DIR_TX,
                qlink_net::wire_tap::TRANSPORT_UDP_DIRECT,
                "192.168.1.20:51000".parse().unwrap(),
                "192.168.1.10:52000".parse().unwrap(),
                &[0xC0u8; 40],
                0,
                0,
            );
            qlink_media::stage7_log::record_decision_json(
                "viewer_snapshot",
                "MobileViewer",
                r#"{"route":"lan","fps":60.0,"rtt_ms":4.2}"#,
            );
            let mut status_buf = vec![0i8; 1024];
            let slen = qlink_client_get_stage7_status(status_buf.as_mut_ptr(), status_buf.len());
            assert!(slen > 0);
            let status_str = std::ffi::CStr::from_ptr(status_buf.as_ptr()).to_str().unwrap();
            assert!(status_str.contains("\"enabled\":true"), "got {status_str}");

            let zip_len = qlink_client_export_diagnostics(std::ptr::null_mut(), c_zip.as_ptr(), false);
            assert!(zip_len > 200, "zip_len={zip_len}");
            assert_eq!(qlink_client_set_stage7_capture(false, false), 0);
        }
        let entries: Vec<String> = std::fs::read_dir(dir.join("stage7"))
            .into_iter()
            .flatten()
            .flatten()
            .map(|e| format!("{}({}B)", e.file_name().to_string_lossy(), e.metadata().map(|m| m.len()).unwrap_or(0)))
            .collect();
        let raw_zip = std::fs::read(&zip_path).unwrap();
        let raw_lossy = String::from_utf8_lossy(&raw_zip);
        assert!(
            raw_lossy.contains("stage7/wire_tap_mobile_android_"),
            "pcapng missing in mobile diag zip; stage7_dir={entries:?}; zip_len={}",
            raw_zip.len()
        );
        assert!(raw_lossy.contains("stage7/manifest_mobile_android_"), "manifest missing in mobile diag zip");
        let _ = std::fs::remove_dir_all(&dir);
    }
}
