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

pub mod mobile_host;
pub use mobile_host::*;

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
    MouseButtonAt {
        x: f32,
        y: f32,
        button: u32,
        pressed: bool,
    },
    WheelFast(i16, i16),
    TouchFast(Vec<qlink_proto::media::TouchContact>),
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
    fn queue_positioned_button(
        &self,
        tx: &mpsc::Sender<OutboundCmd>,
        x: f32,
        y: f32,
        button: u32,
        pressed: bool,
    ) {
        // Queue the anchor before a new move can replace it. A buffered hover
        // from before this button must never replay after it.
        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        let cmd = OutboundCmd::MouseButtonAt { x, y, button, pressed };
        if tx.try_send(cmd).is_ok() {
            state.latest_mouse_abs = None;
        }
    }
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
    live_local_drops: Arc<Mutex<Option<Arc<std::sync::atomic::AtomicU32>>>>,
    link_coord: Arc<Mutex<qlink_media::link_coordinator::LinkCoordinator>>,
    task: tokio::task::JoinHandle<()>,
    tx_task: Option<tokio::task::JoinHandle<()>>,
}

const FILE_CONN_P2P_GRACE: Duration = Duration::from_millis(3000);

fn file_conn_pool_key(norm_target: &str, force_relay: bool) -> String {
    format!("{norm_target}|{}", if force_relay { 1 } else { 0 })
}

struct CachedFileSession {
    target_device_id: String,
    bound_path_epoch: u64,
    session: ViewerSession,
}

struct InFlightSlot<C: Clone> {
    id: u64,
    tx: Arc<tokio::sync::watch::Sender<Option<Result<C, String>>>>,
}

struct FileConnPoolInner<C: Clone, S> {
    next_flight_id: u64,
    disconnect_gen: u64,
    sessions: HashMap<String, S>,
    in_flight: HashMap<String, InFlightSlot<C>>,
}

struct FileConnPool<C: Clone, S> {
    inner: Mutex<FileConnPoolInner<C, S>>,
}

enum AcquireStep<C: Clone> {
    Hit(C),
    Wait(tokio::sync::watch::Receiver<Option<Result<C, String>>>),
    Leader {
        id: u64,
        start_gen: u64,
        tx: Arc<tokio::sync::watch::Sender<Option<Result<C, String>>>>,
    },
}

struct InFlightLeaderGuard<'a, C: Clone, S> {
    pool: &'a FileConnPool<C, S>,
    key: String,
    id: u64,
    start_gen: u64,
    tx: Option<Arc<tokio::sync::watch::Sender<Option<Result<C, String>>>>>,
    finished: bool,
}

impl<'a, C: Clone, S> InFlightLeaderGuard<'a, C, S> {
    fn complete(
        mut self,
        result: Result<(C, Option<S>), String>,
    ) -> (Result<C, String>, Option<S>) {
        self.finished = true;
        let (ret, replaced) = {
            let mut g = self.pool.inner.lock().unwrap_or_else(|e| e.into_inner());
            if g.in_flight.get(&self.key).is_some_and(|slot| slot.id == self.id) {
                g.in_flight.remove(&self.key);
            }
            if g.disconnect_gen != self.start_gen {
                // Client disconnected while dial was in flight: never cache zombie session;
                // return it in `replaced` so caller closes it immediately outside the lock.
                let stale = match result {
                    Ok((_, maybe_session)) => maybe_session,
                    Err(_) => None,
                };
                (Err("client disconnected".to_string()), stale)
            } else {
                match result {
                    Ok((conn, maybe_session)) => {
                        let old = maybe_session.and_then(|s| g.sessions.insert(self.key.clone(), s));
                        (Ok(conn), old)
                    }
                    Err(err) => (Err(err), None),
                }
            }
        };
        if let Some(tx) = self.tx.take() {
            let _ = tx.send(Some(ret.clone()));
        }
        (ret, replaced)
    }
}

impl<C: Clone, S> Drop for InFlightLeaderGuard<'_, C, S> {
    fn drop(&mut self) {
        if self.finished {
            return;
        }
        // Leader cancelled or panicked: synchronously remove slot and wake waiters.
        let disconnected = {
            let mut g = self.pool.inner.lock().unwrap_or_else(|e| e.into_inner());
            if g.in_flight.get(&self.key).is_some_and(|slot| slot.id == self.id) {
                g.in_flight.remove(&self.key);
            }
            g.disconnect_gen != self.start_gen
        };
        if let Some(tx) = self.tx.take() {
            if tx.borrow().is_none() {
                let reason = if disconnected {
                    "client disconnected"
                } else {
                    "file connection dial cancelled"
                };
                let _ = tx.send(Some(Err(reason.to_string())));
            }
        }
    }
}

async fn wait_in_flight<C: Clone>(
    mut rx: tokio::sync::watch::Receiver<Option<Result<C, String>>>,
) -> anyhow::Result<C> {
    loop {
        if let Some(res) = rx.borrow().clone() {
            return res.map_err(anyhow::Error::msg);
        }
        if rx.changed().await.is_err() {
            anyhow::bail!("file connection dial cancelled");
        }
    }
}

impl<C: Clone, S> FileConnPool<C, S> {
    fn new() -> Self {
        Self {
            inner: Mutex::new(FileConnPoolInner {
                next_flight_id: 0,
                disconnect_gen: 0,
                sessions: HashMap::new(),
                in_flight: HashMap::new(),
            }),
        }
    }

    fn begin_acquire<Check>(&self, key: &str, check_cached: Check) -> (AcquireStep<C>, Option<S>)
    where
        Check: Fn(&S) -> Option<C>,
    {
        let mut g = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        let mut evicted = None;
        if let Some(cached) = g.sessions.get(key) {
            if let Some(conn) = check_cached(cached) {
                return (AcquireStep::Hit(conn), None);
            }
            evicted = g.sessions.remove(key);
        }
        if let Some(slot) = g.in_flight.get(key) {
            return (AcquireStep::Wait(slot.tx.subscribe()), evicted);
        }
        g.next_flight_id = g.next_flight_id.wrapping_add(1);
        let id = g.next_flight_id;
        let start_gen = g.disconnect_gen;
        let (tx, _rx) = tokio::sync::watch::channel(None);
        let tx = Arc::new(tx);
        g.in_flight
            .insert(key.to_string(), InFlightSlot { id, tx: tx.clone() });
        (AcquireStep::Leader { id, start_gen, tx }, evicted)
    }

    async fn get_or_dial<Check, Evict, Dial, Fut>(
        &self,
        key: &str,
        check_cached: Check,
        on_evict: Evict,
        dial: Dial,
    ) -> anyhow::Result<C>
    where
        Check: Fn(&S) -> Option<C>,
        Evict: Fn(S),
        Dial: FnOnce() -> Fut,
        Fut: std::future::Future<Output = anyhow::Result<(C, Option<S>)>>,
    {
        let (step, evicted) = self.begin_acquire(key, check_cached);
        if let Some(old) = evicted {
            on_evict(old);
        }
        match step {
            AcquireStep::Hit(conn) => Ok(conn),
            AcquireStep::Wait(rx) => wait_in_flight(rx).await,
            AcquireStep::Leader { id, start_gen, tx } => {
                let guard = InFlightLeaderGuard {
                    pool: self,
                    key: key.to_string(),
                    id,
                    start_gen,
                    tx: Some(tx),
                    finished: false,
                };
                let dial_res = dial().await;
                let (ret, replaced) = match dial_res {
                    Ok(pair) => guard.complete(Ok(pair)),
                    Err(e) => guard.complete(Err(e.to_string())),
                };
                if let Some(old) = replaced {
                    on_evict(old);
                }
                ret.map_err(anyhow::Error::msg)
            }
        }
    }

    fn invalidate_if<Pred>(&self, pred: Pred) -> Vec<S>
    where
        Pred: Fn(&S) -> bool,
    {
        let mut g = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        let keys: Vec<String> = g
            .sessions
            .iter()
            .filter_map(|(k, v)| pred(v).then(|| k.clone()))
            .collect();
        let mut removed = Vec::with_capacity(keys.len());
        for k in keys {
            if let Some(v) = g.sessions.remove(&k) {
                removed.push(v);
            }
        }
        removed
    }

    fn drain_all_sessions(&self) -> Vec<S> {
        let (drained_sessions, drained_flights) = {
            let mut g = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            g.disconnect_gen = g.disconnect_gen.wrapping_add(1);
            let sessions: Vec<S> = g.sessions.drain().map(|(_, v)| v).collect();
            let flights: Vec<_> = g.in_flight.drain().map(|(_, slot)| slot.tx).collect();
            (sessions, flights)
        };
        for tx in drained_flights {
            let _ = tx.send(Some(Err("client disconnected".to_string())));
        }
        drained_sessions
    }

    #[cfg(test)]
    fn in_flight_len(&self) -> usize {
        self.inner
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .in_flight
            .len()
    }

    #[cfg(test)]
    fn sessions_len(&self) -> usize {
        self.inner
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .sessions
            .len()
    }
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
            max_width: 3840,
            max_height: 2160,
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
    telemetry_data_dir: Option<std::path::PathBuf>,
    active: Mutex<Option<ActiveSession>>,
    assist_code: Arc<Mutex<Option<String>>>,
    allow_pure_relay: Arc<std::sync::atomic::AtomicBool>,
    allow_cf_relay: Arc<std::sync::atomic::AtomicBool>,
    cellular_network: Arc<std::sync::atomic::AtomicBool>,
    force_takeover: Arc<std::sync::atomic::AtomicBool>,
    sender_name: Arc<Mutex<String>>,
    video_caps: Arc<Mutex<MobileVideoCaps>>,
    thermal_level: Arc<std::sync::atomic::AtomicU32>,
    live_thermal: Arc<Mutex<Option<Arc<std::sync::atomic::AtomicU32>>>>,
    /// 0 = SubbandAec3 software DSP, 1 = Native platform hardware DSP passthrough (iOS VoiceProcessingIO / Android AcousticEchoCanceler).
    audio_dsp_mode: Arc<std::sync::atomic::AtomicU32>,
    file_cache: Arc<FileConnPool<quinn::Connection, CachedFileSession>>,
    file_transfer_cancel: Arc<std::sync::atomic::AtomicBool>,
    file_host: Mutex<Option<mobile_host::PureFileHostHandle>>,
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

    let identity_path = read_c_str(identity_path_utf8).filter(|s| !s.is_empty());
    let telemetry_data_dir = identity_path.as_deref()
        .and_then(|path| Path::new(path).parent())
        .filter(|path| !path.as_os_str().is_empty())
        .map(Path::to_path_buf);
    let identity = match identity_path {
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
        telemetry_data_dir,
        active: Mutex::new(None),
        assist_code: Arc::new(Mutex::new(None)),
        allow_pure_relay: Arc::new(std::sync::atomic::AtomicBool::new(false)),
        allow_cf_relay: Arc::new(std::sync::atomic::AtomicBool::new(false)),
        cellular_network: Arc::new(std::sync::atomic::AtomicBool::new(false)),
        force_takeover: Arc::new(std::sync::atomic::AtomicBool::new(false)),
        sender_name: Arc::new(Mutex::new(
            if cfg!(target_os = "ios") {
                "iPhone".to_string()
            } else if cfg!(target_os = "macos") {
                "Mac".to_string()
            } else {
                "Android".to_string()
            },
        )),
        video_caps: Arc::new(Mutex::new(MobileVideoCaps::default())),
        thermal_level: Arc::new(std::sync::atomic::AtomicU32::new(0)),
        live_thermal: Arc::new(Mutex::new(None)),
        audio_dsp_mode: Arc::new(std::sync::atomic::AtomicU32::new(0)),
        file_cache: Arc::new(FileConnPool::new()),
        file_transfer_cancel: Arc::new(std::sync::atomic::AtomicBool::new(false)),
        file_host: Mutex::new(None),
        event_cb: Arc::new(std::sync::RwLock::new(None)),
        active_pty: Mutex::new(None),
        port_forwards: Mutex::new(HashMap::new()),
        latest_snap: Arc::new(Mutex::new(None)),
        work_dir: Arc::new(Mutex::new(None)),
        auto_test_running: Arc::new(std::sync::atomic::AtomicBool::new(false)),
        auto_test_cancel: Arc::new(std::sync::atomic::AtomicBool::new(false)),
        auto_test_status: Arc::new(Mutex::new(
            r#"{"running":false,"stage_idx":0,"stage_total":14,"stage_id":"","stage_name":"就绪","progress_pct":0}"#.to_string(),
        )),
    }))
}

/// M3 OS network change hook for Android (`ConnectivityManager.NetworkCallback`) and
/// iOS (`NWPathMonitor`): immediately wakes Qlink's `netmon` watcher and invalidates relay netcheck cache.
#[no_mangle]
pub unsafe extern "C" fn qlink_client_notify_network_changed() {
    let _ = qlink_net::netmon::notify_network_changed(
        qlink_net::netmon::NetworkChangeSource::MobileFfi,
    );
}

/// Configures whether pure server relay fallback and force-relay are permitted (default: false).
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

/// Configures whether zero-Aliyun Cloudflare edge relay escalation is permitted (default: false).
#[no_mangle]
pub unsafe extern "C" fn qlink_client_set_allow_cf_relay(client: *mut QlinkClient, allow: bool) {
    if client.is_null() {
        return;
    }
    let client = &*client;
    client
        .allow_cf_relay
        .store(allow, std::sync::atomic::Ordering::Release);
}

/// Reports whether the device is currently on a 4G/5G cellular network so Host uses real cellular tuning.
#[no_mangle]
pub unsafe extern "C" fn qlink_client_set_cellular_network(
    client: *mut QlinkClient,
    is_cellular: bool,
) {
    if client.is_null() {
        return;
    }
    let client = &*client;
    client
        .cellular_network
        .store(is_cellular, std::sync::atomic::Ordering::Release);
}

/// Arms a one-shot same-account takeover flag sent in the next `Hello` handshake.
#[no_mangle]
pub unsafe extern "C" fn qlink_client_set_force_takeover(client: *mut QlinkClient, enable: bool) {
    if client.is_null() {
        return;
    }
    let client = &*client;
    client
        .force_takeover
        .store(enable, std::sync::atomic::Ordering::Release);
}

/// Sets the human-readable device name sent in `Hello.sender_name` (shown when Host is busy).
#[no_mangle]
pub unsafe extern "C" fn qlink_client_set_sender_name(
    client: *mut QlinkClient,
    name_utf8: *const c_char,
) {
    if client.is_null() {
        return;
    }
    let client = &*client;
    if let Some(name) = read_c_str(name_utf8) {
        let trimmed = name.trim();
        if !trimmed.is_empty() {
            if let Ok(mut g) = client.sender_name.lock() {
                *g = trimmed.chars().take(64).collect();
            }
        }
    }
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

/// Signs SEC-03 Ed25519 Proof-of-Possession payload for `POST /api/devices/bind`.
#[no_mangle]
pub unsafe extern "C" fn qlink_client_sign_bind_pop(
    client: *const QlinkClient,
    account_id_utf8: *const c_char,
    out_json_buf: *mut c_char,
    out_cap: usize,
) -> i32 {
    if client.is_null() || account_id_utf8.is_null() || out_json_buf.is_null() || out_cap == 0 {
        return -1;
    }
    let Some(account_id) = read_c_str(account_id_utf8).map(|s| s.trim().to_string()).filter(|s| !s.is_empty()) else {
        return -2;
    };
    let client = &*client;
    let ts = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs();
    let msg = qlink_net::identity::canonical_bind_device_message(
        &account_id,
        &client.identity.device_id,
        ts,
    );
    let pk = client.identity.public_key_bytes();
    let sig = client.identity.sign(msg.as_bytes());
    let to_hex = |slice: &[u8]| -> String {
        let mut s = String::with_capacity(slice.len() * 2);
        for &b in slice {
            use std::fmt::Write as _;
            let _ = write!(&mut s, "{b:02x}");
        }
        s
    };
    let payload = serde_json::json!({
        "public_key_hex": to_hex(&pk),
        "bind_timestamp": ts,
        "bind_signature_hex": to_hex(&sig),
    })
    .to_string();
    let bytes = payload.as_bytes();
    if bytes.len() + 1 > out_cap {
        return -3;
    }
    std::ptr::copy_nonoverlapping(bytes.as_ptr(), out_json_buf as *mut u8, bytes.len());
    *out_json_buf.add(bytes.len()) = 0;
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
    let live_local_drops: Arc<Mutex<Option<Arc<std::sync::atomic::AtomicU32>>>> =
        Arc::new(Mutex::new(None));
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
    let task_local_drops = live_local_drops.clone();
    let task_link_coord = link_coord.clone();
    let task_event_cb = client.event_cb.clone();
    let task_latest_snap = client.latest_snap.clone();
    let task_assist_code = client.assist_code.clone();
    let task_video_caps = client.video_caps.clone();
    let task_thermal = client.thermal_level.clone();
    let task_live_thermal = client.live_thermal.clone();
    let allow_pure_relay = client
        .allow_pure_relay
        .load(std::sync::atomic::Ordering::Acquire);
    let task_allow_cf_relay = client.allow_cf_relay.clone();
    let task_cellular = client.cellular_network.clone();
    let task_force_takeover = client.force_takeover.clone();
    let task_sender_name = client.sender_name.clone();
    let task_pending_ch = pending_challenge.clone();
    let task_cmd_tx = cmd_tx.clone();
    let task_motion = motion.clone();
    let local_device_id = client.identity.device_id.clone();
    let hub_for_active = hub_ws_url.clone();
    let raw_target_for_active = target_device_id.clone();
    let target_for_active = canonical_device_id(&target_device_id);
    let rt_handle = client.rt.handle().clone();

    let telemetry_data_dir = client.telemetry_data_dir.clone();
    let task = client.rt.spawn(async move {
        let attempt = qlink_core::viewer::ViewerConnectAttempt::new(
            &hub_ws_url,
            task_cellular.load(std::sync::atomic::Ordering::Acquire),
            force_relay,
            telemetry_data_dir.as_deref(),
        );
        let cmd_rx_shared = Arc::new(tokio::sync::Mutex::new(cmd_rx));
        let user_disconnected = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let mut reconnect_attempts = 0u32;
        let mut last_route_label: &str = "";

        loop {
            if user_disconnected.load(std::sync::atomic::Ordering::Acquire) {
                break;
            }
            if reconnect_attempts == 0 {
                emit_state(&task_cb, QLINK_STATE_CONNECTING, "", "连接信令服务...");
            } else {
                emit_state(
                    &task_cb,
                    QLINK_STATE_CONNECTING,
                    "",
                    &format!("网络波动，自动重连 ({reconnect_attempts}/5)..."),
                );
            }

            // Keep explicit user/CLI STUN override if provided; otherwise pass `None` so `ViewerSession`
            // runs `derive_hub_stun_addrs` dual-stack IPv4+IPv6 STUN resolution instead of collapsing
            // mobile/macOS connections to an IPv4-only single address.
            let stun_addr = resolve_viewer_stun_override(stun_addr_spec.as_deref()).await;
            // User's explicit "中转优化辅助" toggle controls persistent `0x06` BGP Assist only;
            // connection-time hole-punch assist runs automatically and releases once P2P wins.
            let effective_relay_assist = relay_assist && !force_relay;
            let stage_cb_live = task_cb.clone();
            let stage_attempt = reconnect_attempts;
            let stage_cb: qlink_core::viewer::StageCallback = Arc::new(move |stage: &'static str| {
                if stage_attempt == 0 {
                    emit_state(&stage_cb_live, QLINK_STATE_CONNECTING, "", stage);
                } else {
                    emit_state(
                        &stage_cb_live,
                        QLINK_STATE_CONNECTING,
                        "",
                        &format!("重连({stage_attempt}/5) · {stage}"),
                    );
                }
            });
            let session = ViewerSession::connect_for_attempt(
                &identity,
                ViewerConnectOptions {
                    hub_ws_url: hub_ws_url.clone(),
                    stun_addr,
                    target_device_id: target_device_id.clone(),
                    force_relay,
                    allow_cf_relay: task_allow_cf_relay
                        .load(std::sync::atomic::Ordering::Acquire),
                    p2p_grace: Duration::from_millis(4500),
                },
                effective_relay_assist,
                allow_pure_relay,
                false,
                Some(stage_cb),
                task_cellular.load(std::sync::atomic::Ordering::Acquire),
                &attempt,
            )
            .await;

            let mut session = match session {
                Ok(s) => s,
                Err(e) => {
                    // Exponential backoff across up to 5 attempts so Android/iOS Wi-Fi<->5G
                    // interface transitions have time to acquire IP/DNS without burning retries in 0.5s!
                    const BACKOFF_MS: [u64; 5] = [300, 800, 1500, 2500, 4000];
                    if reconnect_attempts > 0
                        && reconnect_attempts < 5
                        && !user_disconnected.load(std::sync::atomic::Ordering::Acquire)
                    {
                        let idx = (reconnect_attempts as usize).saturating_sub(1).min(BACKOFF_MS.len() - 1);
                        reconnect_attempts += 1;
                        tokio::time::sleep(Duration::from_millis(BACKOFF_MS[idx])).await;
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
            if let Ok(mut g) = task_local_drops.lock() {
                *g = Some(session.local_drop_counter());
            }
            let session_thermal = session.thermal_level_handle();
            if let Ok(mut g) = task_live_thermal.lock() {
                session_thermal.store(
                    task_thermal.load(std::sync::atomic::Ordering::Acquire),
                    std::sync::atomic::Ordering::Release,
                );
                *g = Some(session_thermal);
            }
            let mut active_route = session.path.route;
            if let Ok(mut coord) = task_link_coord.lock() {
                let b_route = if active_route.is_lan() {
                    qlink_media::link_coordinator::RouteBudgetKind::LanDirect
                } else if active_route.is_relay() {
                    qlink_media::link_coordinator::RouteBudgetKind::RelayBackup
                } else {
                    qlink_media::link_coordinator::RouteBudgetKind::DirectP2p
                };
                coord.set_route(b_route);
            }
            let connected_route_label = session.current_route_label();
            last_route_label = session.current_route_live().label();
            emit_state(&task_cb, QLINK_STATE_CONNECTED, &connected_route_label, &target_device_id);

            let mut video_rx = session.take_video_rx();
            let mut audio_rx = session.take_audio_rx().unwrap();
            let mut ctrl_rx = session.take_control_rx();
            let session = Arc::new(session);
            let exp_flags_start = qlink_proto::exp_flags::ExpFlagTriggerSnapshot::capture();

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
                let takeover_now =
                    task_force_takeover.swap(false, std::sync::atomic::Ordering::AcqRel);
                let cellular_now =
                    task_cellular.load(std::sync::atomic::Ordering::Acquire);
                let sender_name_now = task_sender_name
                    .lock()
                    .ok()
                    .filter(|s| !s.trim().is_empty())
                    .map(|s| s.clone())
                    .unwrap_or_else(|| {
                        if cfg!(target_os = "macos") {
                            "Mac".into()
                        } else if cfg!(target_os = "ios") {
                            "iPhone".into()
                        } else {
                            "Android".into()
                        }
                    });
                rt_handle.spawn(async move {
                    let _ = hello_session
                        .send_control(ControlPayload::Hello(qlink_proto::control::Hello {
                            client_version: if cfg!(target_os = "macos") {
                                "2.3.2-macos".into()
                            } else {
                                "2.3.2-mobile".into()
                            },
                            platform: if cfg!(target_os = "macos") {
                                "macos".into()
                            } else if cfg!(target_os = "ios") {
                                "ios".into()
                            } else {
                                "android".into()
                            },
                            codecs: caps_snap.advertised_codecs(),
                            supports_444: false,
                            max_fps: caps_snap.max_fps.clamp(30, 165),
                            max_width: caps_snap.max_width.clamp(640, 4096),
                            max_height: caps_snap.max_height.clamp(480, 4096),
                            protocol_version: 2,
                            supports_hw_cursor_passthrough: false,
                            supports_nv12_srv_shader: false,
                            supports_fast_input_v2: true,
                            hevc_444_decode: false,
                            requested_role: qlink_proto::control::SessionRole::Controller as i32,
                            sender_name: sender_name_now,
                            // shortcut: mousiki v0.2.1 pure-Rust Opus has 8.3 dB metallic speech distortion;
                            // use 36.3 dB stateful Stereo ADPCM over +8 STREAM_AUDIO_V2 until official C libopus is bundled.
                            supports_opus_audio: false,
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
                            force_takeover: takeover_now,
                            cellular_network: cellular_now,
                            supports_sliding_rlnc_v1: !qlink_proto::media::is_rlnc_disabled(),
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
            let last_rx_video_frame_id = Arc::new(std::sync::atomic::AtomicU32::new(0));
            let tx_last_rx_frame_id = last_rx_video_frame_id.clone();
            let tx_session = session.clone();
            let tx_local_id = local_device_id.clone();
            let tx_motion = task_motion.clone();
            let tx_cmd_rx = cmd_rx_shared.clone();
            let tx_user_disc = user_disconnected.clone();
            let outbound_task = rt_handle.spawn(async move {
                let mut rx = tx_cmd_rx.lock().await;
                let mut mic_seq = 1u32;
                let mut mic_ts_48k = 0u32;
                let mut mic_pcm_buf: Vec<i16> = Vec::with_capacity(960 * 2 * 4);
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
                                Some(OutboundCmd::MouseButtonAt { x, y, button, pressed }) => {
                                    // Atomic click-at-position: bypasses `MotionCoalescer` overwrite
                                    // race so drag-start `LEFTDOWN` ALWAYS lands at the exact touch anchor!
                                    let cx = x.clamp(0.0, 1.0);
                                    let cy = y.clamp(0.0, 1.0);
                                    let seq = tx_session.next_mouse_seq();
                                    pending_tail = None;
                                    last_reliable_mouse = Instant::now();
                                    if tx_session
                                        .send_input(InputEvent {
                                            event: Some(InputKind::MouseAbs(MouseMoveAbs {
                                                x: cx,
                                                y: cy,
                                                seq,
                                            })),
                                        })
                                        .await
                                        .is_err()
                                    {
                                        break;
                                    }
                                    if tx_session
                                        .send_input(InputEvent {
                                            event: Some(InputKind::MouseButton(MouseButton {
                                                button,
                                                pressed,
                                                input_seq: 0,
                                            })),
                                        })
                                        .await
                                        .is_err()
                                    {
                                        break;
                                    }
                                }
                                Some(OutboundCmd::WheelFast(dx, dy)) => {
                                    // Flush latest cursor position fast (non-blocking) before 0-RTT wheel!
                                    let _ = flush_pending_mouse(
                                        &tx_session,
                                        &tx_motion,
                                        false,
                                        &tx_fast_mouse_ok,
                                        &mut pending_tail,
                                        &mut last_reliable_mouse,
                                    )
                                    .await;
                                    if tx_session.send_wheel_fast(dx, dy).is_err() {
                                        let _ = tx_session
                                            .send_input(InputEvent {
                                                event: Some(InputKind::MouseWheel(MouseWheel {
                                                    dx: i32::from(dx),
                                                    dy: i32::from(dy),
                                                })),
                                            })
                                            .await;
                                    }
                                }
                                Some(OutboundCmd::TouchFast(contacts)) => {
                                    let _ = tx_session.send_touch_fast(contacts);
                                }
                                Some(OutboundCmd::HostCommand(hc)) => {
                                    let trimmed = hc.arg.trim();
                                    if trimmed.eq_ignore_ascii_case("assist:on") {
                                        tx_session.set_bgp_assist_opt_in(true);
                                    } else if trimmed.eq_ignore_ascii_case("assist:off") {
                                        tx_session.set_bgp_assist_opt_in(false);
                                    }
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
                                    // Slice arbitrary OS capture buffers (e.g. iOS 4096-4800 frames)
                                    // into fixed 20ms (960 stereo frames = 1920 i16 samples) chunks
                                    // so every ADPCM packet stays <= 977B (safely below QUIC MTU).
                                    const MIC_CHUNK_SAMPLES: usize = 960 * 2;
                                    const MIC_MAX_BACKLOG_SAMPLES: usize = MIC_CHUNK_SAMPLES * 6;
                                    mic_pcm_buf.extend_from_slice(&pcm);
                                    if mic_pcm_buf.len() > MIC_MAX_BACKLOG_SAMPLES {
                                        let drop_n = mic_pcm_buf.len() - MIC_MAX_BACKLOG_SAMPLES;
                                        let aligned = drop_n - (drop_n % 2);
                                        mic_pcm_buf.drain(..aligned);
                                    }
                                    while mic_pcm_buf.len() >= MIC_CHUNK_SAMPLES {
                                        let chunk: Vec<i16> =
                                            mic_pcm_buf.drain(..MIC_CHUNK_SAMPLES).collect();
                                        let adpcm = mic_adpcm.encode_packet(&chunk);
                                        let _ = tx_session.send_mic_packet(mic_seq, mic_ts_48k, &adpcm);
                                        mic_seq = mic_seq.wrapping_add(1);
                                        mic_ts_48k = mic_ts_48k.wrapping_add(960);
                                    }
                                }
                                Some(OutboundCmd::RequestIdr) => {
                                    if last_idr_sent.elapsed() >= Duration::from_millis(350) {
                                        last_idr_sent = Instant::now();
                                        let last_fid = tx_last_rx_frame_id
                                            .load(std::sync::atomic::Ordering::Acquire);
                                        let _ = tx_session.send_control(ControlPayload::RequestIdr(RequestIdr {
                                            last_received_frame_id: last_fid,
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
            let mut hud_ema_fps: f32 = 0.0;
            let mut hud_ema_kbps: f32 = 0.0;
            let mut audio_drain_tick = tokio::time::interval(Duration::from_millis(10));
            audio_drain_tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
            let connected_at = Instant::now();
            let mut first_frame_at: Option<Instant> = None;
            let mut last_stats = Instant::now();
            let mut last_frame_at: Option<Instant> = None;
            let mut last_stall_idr_at = Instant::now() - Duration::from_secs(5);
            let mut max_frame_gap_ms: f32 = 0.0;
            let mut frames = 0u64;
            let mut bytes = 0u64;
            let mut total_rx_bytes = 0u64;
            let mut video_bytes_rx_total = 0u64;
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
            let mut last_emitted_cursor_omitted: Option<bool> = None;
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
                                    "session_locked": st.session_locked,
                                    "host_app_version": st.host_app_version,
                                    "host_os_platform": st.host_os_platform,
                                    "host_running_as_system": st.host_running_as_system,
                                    "last_update_result": st.last_update_result,
                                    "capture_blocked_reason": st.capture_blocked_reason,
                                    "hw_cursor_omitted_active": st.hw_cursor_omitted_active,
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
                            let cursor_omitted =
                                (frame.flags & qlink_proto::media::FLAG_CURSOR_OMITTED) != 0;
                            if last_emitted_cursor_omitted != Some(cursor_omitted) {
                                last_emitted_cursor_omitted = Some(cursor_omitted);
                                emit_event_json(&task_event_cb, &serde_json::json!({
                                    "type": "cursor_omitted_state",
                                    "cursor_omitted": cursor_omitted,
                                }));
                            }
                            last_rx_video_frame_id
                                .store(frame.frame_id, std::sync::atomic::Ordering::Release);
                            frames += 1;
                            let now_f = Instant::now();
                            if first_frame_at.is_none() {
                                first_frame_at = Some(now_f);
                            }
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
                            video_bytes_rx_total = video_bytes_rx_total.saturating_add(flen);
                            if frame.recovered_by_fec {
                                fec_rec = fec_rec.saturating_add(1);
                            }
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
                            // 0-FPS Stall Auto-Recovery Watchdog: brisk 600ms first-frame recovery
                            // and 1000ms mid-session stall recovery so mobile never stalls at 0 FPS!
                            let stalled = frames == 0
                                && last_frame_at.map_or(
                                    connected_at.elapsed() >= Duration::from_millis(600),
                                    |t| t.elapsed() >= Duration::from_millis(1000),
                                );
                            if stalled && last_stall_idr_at.elapsed() >= Duration::from_millis(900) {
                                last_stall_idr_at = Instant::now();
                                let _ = task_cmd_tx.try_send(OutboundCmd::RequestIdr);
                            }
                            let raw_kbps = (bytes as f32 * 8.0) / (secs * 1000.0);
                            // Smooth 500ms bucket metrics with EMA so single 200KB IDRs don't create false ±3 Mbps HUD spikes.
                            if hud_ema_fps <= 0.01 {
                                hud_ema_fps = raw_fps;
                            } else {
                                hud_ema_fps = hud_ema_fps * 0.60 + raw_fps * 0.40;
                            }
                            if hud_ema_kbps <= 0.01 {
                                hud_ema_kbps = raw_kbps;
                            } else {
                                hud_ema_kbps = hud_ema_kbps * 0.65 + raw_kbps * 0.35;
                            }
                            let fps = hud_ema_fps;
                            let kbps = hud_ema_kbps;
                            let qpath = session.conn.stats().path;
                            let _ = qpath.lost_packets.saturating_sub(prev_lost_pkts);
                            let _ = qpath.sent_packets.saturating_sub(prev_sent_pkts);
                            prev_lost_pkts = qpath.lost_packets;
                            prev_sent_pkts = qpath.sent_packets;
                            let nm = session.net_metrics();
                            // Use TRUE Host->Viewer downlink shard loss instead of Viewer's tiny uplink ACK stream.
                            let loss_pct = nm.transport_loss_percent;
                            let lat = session
                                .latency_tracker()
                                .lock()
                                .map(|lt| lt.snapshot())
                                .unwrap_or_default();
                            let bpp = if last_active_w > 0 && last_active_h > 0 && fps > 0.5 {
                                (kbps * 1000.0) / (last_active_w as f32 * last_active_h as f32 * fps)
                            } else {
                                0.0
                            };
                            // Report true segmented one-way pipeline latency (cap + enc + net/FEC + dec + present)
                            // aligned with the HUD component breakdown instead of mismatched synthetic fallbacks.
                            let seg_sum_ms = lat.cap_p50_ms
                                + lat.enc_p50_ms
                                + lat.net_fec_p50_ms
                                + lat.dec_p50_ms
                                + lat.present_p50_ms;
                            let frame_delay_ms = if lat.total_p50_ms > 0.5 {
                                lat.total_p50_ms
                            } else if seg_sum_ms > 0.5 {
                                seg_sum_ms
                            } else {
                                (rtt_ms * 0.5)
                                    + lat.dec_p50_ms.max(4.0)
                                    + if fps > 1.0 { (1000.0 / fps).min(40.0) * 0.35 } else { 6.0 }
                            };
                            let live_route = session.current_route_live();
                            let live_host_ip = session
                                .conn
                                .remote_address()
                                .ip()
                                .to_canonical()
                                .to_string();
                            let live_client_ip = session
                                .mux_handle()
                                .relay_observed_addr()
                                .map(|sa| sa.ip().to_canonical().to_string())
                                .or_else(|| {
                                    session
                                        .conn
                                        .local_ip()
                                        .map(|ip| ip.to_canonical().to_string())
                                })
                                .or_else(|| {
                                    qlink_net::nic::probe_route_local_ips()
                                        .into_iter()
                                        .next()
                                        .map(|ip| ip.to_canonical().to_string())
                                })
                                .unwrap_or_else(|| "auto".into());
                            if live_route != active_route {
                                active_route = live_route;
                                last_route_label = live_route.label();
                                if let Ok(mut coord) = task_link_coord.lock() {
                                    let b_route = if live_route.is_lan() {
                                        qlink_media::link_coordinator::RouteBudgetKind::LanDirect
                                    } else if live_route.is_relay() {
                                        qlink_media::link_coordinator::RouteBudgetKind::RelayBackup
                                    } else {
                                        qlink_media::link_coordinator::RouteBudgetKind::DirectP2p
                                    };
                                    coord.set_route(b_route);
                                }
                            }
                            with_live_cb(&task_cb, |cb| {
                                if let Some(f) = cb.on_telemetry {
                                    unsafe {
                                        f(
                                            cb.user_data,
                                            rtt_ms,
                                            fps,
                                            kbps,
                                            fec_rec,
                                            route_code(live_route),
                                        );
                                    }
                                }
                            });
                            if let Ok(mut coord) = task_link_coord.lock() {
                                let kbps_u32 = kbps.max(0.0).round() as u32;
                                let est_bw = if live_route.is_lan() {
                                    kbps_u32.saturating_mul(3).max(120_000)
                                } else if live_route.is_relay() {
                                    kbps_u32.saturating_add(3_000).max(8_000)
                                } else if rtt_ms < 45.0 {
                                    kbps_u32.saturating_mul(3).max(60_000)
                                } else {
                                    kbps_u32.saturating_mul(2).max(24_000)
                                };
                                coord.update_delta_rtt(est_bw, kbps_u32, f64::from(rtt_ms), Instant::now());
                            }
                            let snap_payload = serde_json::json!({
                                "type": "telemetry_ex",
                                "session_id": session.session_id,
                                "rtt_ms": rtt_ms,
                                "frame_delay_ms": frame_delay_ms,
                                "fps": fps,
                                "rx_fps": nm.rx_fps,
                                "decoded_fps": nm.frame_rates.decoded,
                                "submitted_fps": nm.frame_rates.submitted,
                                "rendered_fps": (nm.frame_rates.displayed > 0).then_some(nm.frame_rates.displayed),
                                "merged_outputs": nm.frame_rates.merged,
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
                                "video_bytes_rx_total": video_bytes_rx_total,
                                "connected_secs": first_frame_at.map_or(0, |t| t.elapsed().as_secs()),
                                "route_code": route_code(live_route),
                                "route": session.current_route_label(),
                                "path_epoch": session.path_epoch(),
                                "is_relay_only": live_route.is_relay(),
                                "relay_assisted_p2p": session.is_bgp_assist_active(),
                                "host_ip": live_host_ip,
                                "client_ip": live_client_ip,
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
                                "thermal_level": task_thermal.load(std::sync::atomic::Ordering::Relaxed),
                                "exp_flag_triggers": qlink_proto::exp_flags::ExpFlagTriggerSnapshot::capture().delta_since(exp_flags_start),
                            });
                            if let Ok(mut ls) = task_latest_snap.lock() {
                                *ls = Some(snap_payload.clone());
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
            if let Ok(mut g) = task_live_thermal.lock() {
                *g = None;
            }
            let close_reason_str = session
                .conn
                .close_reason()
                .map(|r| r.to_string())
                .unwrap_or_default();
            let host_kicked = close_reason_str.contains("disconnected by host")
                || close_reason_str.contains("kicked")
                || close_reason_str.contains("preempted");
            qlink_media::diagnostics::dev_telemetry().emit(
                "INFO",
                "DISCONNECTED",
                "session.summary",
                "session_end",
                "ok",
                0,
                "",
                &session.session_id,
                &serde_json::json!({
                    "route": last_route_label,
                    "close_reason": close_reason_str,
                    "exp_flag_triggers": qlink_proto::exp_flags::ExpFlagTriggerSnapshot::capture().delta_since(exp_flags_start),
                })
                .to_string(),
            );
            session.close();

            if host_kicked {
                let kick_msg = if close_reason_str.contains("preempted") {
                    "控制权已被其他设备接管"
                } else {
                    "被控端已主动断开远控"
                };
                emit_state(
                    &task_cb,
                    QLINK_STATE_DISCONNECTED,
                    last_route_label,
                    kick_msg,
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
            const DISCONNECT_BACKOFF_MS: [u64; 5] = [300, 800, 1500, 2500, 4000];
            let wait_ms = DISCONNECT_BACKOFF_MS
                [(reconnect_attempts as usize).saturating_sub(1).min(DISCONNECT_BACKOFF_MS.len() - 1)];
            tokio::time::sleep(Duration::from_millis(wait_ms)).await;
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
            live_local_drops,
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

/// Pencil strokes need ordered intermediate samples, unlike hover motion.
/// Reserve space for button-up/control messages under backpressure.
#[no_mangle]
pub unsafe extern "C" fn qlink_client_send_pen_sample(client: *mut QlinkClient, x: f32, y: f32) {
    if client.is_null() || !x.is_finite() || !y.is_finite() {
        return;
    }
    let client = &*client;
    let active = client.active.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(session) = active.as_ref() {
        if session.cmd_tx.capacity() > 32 {
            let _ = session.cmd_tx.try_send(OutboundCmd::Input(InputEvent {
                event: Some(InputKind::MouseAbs(MouseMoveAbs {
                    x: x.clamp(0.0, 1.0),
                    y: y.clamp(0.0, 1.0),
                    seq: 0, // Assigned by the ordered input writer.
                })),
            }));
        }
    }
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

/// Atomically moves the remote cursor to `(x, y)` and sends `MouseButton(button, pressed)` in strict
/// causal order without `MotionCoalescer` overwrite races (eliminates 8pt/8dp drag-start anchor drift).
#[no_mangle]
pub unsafe extern "C" fn qlink_client_send_mouse_button_at(
    client: *mut QlinkClient,
    x: f32,
    y: f32,
    button: u32,
    pressed: bool,
) {
    if client.is_null() || !x.is_finite() || !y.is_finite() {
        return;
    }
    let client = &*client;
    let active = client.active.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(session) = active.as_ref() {
        session.motion.queue_positioned_button(&session.cmd_tx, x, y, button, pressed);
    }
}

#[no_mangle]
pub unsafe extern "C" fn qlink_client_send_mouse_wheel(client: *mut QlinkClient, dx: i32, dy: i32) {
    if client.is_null() || (dx == 0 && dy == 0) {
        return;
    }
    let client = &*client;
    let cdx = dx.clamp(i32::from(i16::MIN), i32::from(i16::MAX)) as i16;
    let cdy = dy.clamp(i32::from(i16::MIN), i32::from(i16::MAX)) as i16;
    try_send_cmd(client, OutboundCmd::WheelFast(cdx, cdy));
}

/// Sends a 0-RTT native multi-touch frame (`0x2A`) with up to 5 simultaneous touch contacts.
/// `phases`: 1=Down, 2=Move, 3=Up, 4=Cancel.
#[no_mangle]
pub unsafe extern "C" fn qlink_client_send_touch_frame(
    client: *mut QlinkClient,
    count: usize,
    pointer_ids: *const u32,
    phases: *const u8,
    xs: *const f32,
    ys: *const f32,
) {
    if client.is_null()
        || count == 0
        || pointer_ids.is_null()
        || phases.is_null()
        || xs.is_null()
        || ys.is_null()
    {
        return;
    }
    let n = count.min(qlink_proto::media::MAX_FAST_TOUCH_CONTACTS);
    let ids = std::slice::from_raw_parts(pointer_ids, n);
    let phs = std::slice::from_raw_parts(phases, n);
    let x_arr = std::slice::from_raw_parts(xs, n);
    let y_arr = std::slice::from_raw_parts(ys, n);
    let mut contacts = Vec::with_capacity(n);
    for i in 0..n {
        let Some(phase) = qlink_proto::media::TouchContactPhase::from_u8(phs[i]) else {
            continue;
        };
        if !x_arr[i].is_finite() || !y_arr[i].is_finite() {
            continue;
        }
        contacts.push(qlink_proto::media::TouchContact {
            pointer_id: ids[i],
            phase,
            x: x_arr[i].clamp(0.0, 1.0),
            y: y_arr[i].clamp(0.0, 1.0),
        });
    }
    if contacts.is_empty() {
        return;
    }
    let client = &*client;
    try_send_cmd(client, OutboundCmd::TouchFast(contacts));
}

/// Suspends or resumes remote host video streaming while the mobile app is backgrounded
/// (reduces background data burn from ~79 MB/min to <50 KB/min while preserving session keepalive).
#[no_mangle]
pub unsafe extern "C" fn qlink_client_set_video_paused(client: *mut QlinkClient, paused: bool) {
    if client.is_null() {
        return;
    }
    let client = &*client;
    try_send_cmd(
        client,
        OutboundCmd::HostCommand(qlink_proto::control::HostCommand {
            action: qlink_proto::control::HostActionKind::Unspecified as i32,
            enabled: !paused,
            arg: if paused {
                "video:pause".to_string()
            } else {
                "video:resume".to_string()
            },
        }),
    );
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

const TEXT_INPUT_LIMIT: usize = 128 * 1024;

fn queue_text(tx: &mpsc::Sender<OutboundCmd>, text: &str) -> bool {
    if text.is_empty() || text.len() > TEXT_INPUT_LIMIT {
        return false;
    }
    // Reserve the entire paste before enqueueing its first character. Split on
    // Unicode boundaries and keep CRLF together for older desktop receivers.
    let mut chunks = Vec::new();
    let mut rest = text;
    while !rest.is_empty() {
        let mut end = rest.len().min(4096);
        while !rest.is_char_boundary(end) {
            end -= 1;
        }
        if rest[..end].ends_with('\r') && rest[end..].starts_with('\n') {
            end -= 1;
        }
        chunks.push(&rest[..end]);
        rest = &rest[end..];
    }
    let Ok(permits) = tx.try_reserve_many(chunks.len()) else {
        return false;
    };
    for (permit, part) in permits.zip(chunks) {
        permit.send(OutboundCmd::Input(InputEvent {
            event: Some(InputKind::TextInput(TextInput { content: part.to_owned() })),
        }));
    }
    true
}

#[no_mangle]
pub unsafe extern "C" fn qlink_client_try_send_text(
    client: *mut QlinkClient,
    utf8_text: *const c_char,
) -> i32 {
    if client.is_null() || utf8_text.is_null() {
        return 0;
    }
    let Ok(text) = CStr::from_ptr(utf8_text).to_str() else {
        return 0;
    };
    if text.len() > TEXT_INPUT_LIMIT {
        return -1;
    }
    let active = (*client).active.lock().unwrap_or_else(|e| e.into_inner());
    i32::from(active.as_ref().is_some_and(|s| queue_text(&s.cmd_tx, text)))
}

#[no_mangle]
pub unsafe extern "C" fn qlink_client_send_text(
    client: *mut QlinkClient,
    utf8_text: *const c_char,
) {
    let _ = qlink_client_try_send_text(client, utf8_text);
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
            g.max_fps = max_fps.clamp(15, 165);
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
    if let Ok(g) = client.live_thermal.lock() {
        if let Some(ref th) = *g {
            th.store(clamped, std::sync::atomic::Ordering::Release);
        }
    }
    // Under Serious (2) or Critical (3) thermal pressure, switch audio DSP to native hardware AEC
    // to reduce mobile CPU load, and let Host apply a reversible soft FPS cap via Telemetry
    // `thermal_level` WITHOUT clobbering the user's explicit UHD/Original/4K quality tier!
    if clamped >= 2 {
        client
            .audio_dsp_mode
            .store(1, std::sync::atomic::Ordering::Release);
    } else if clamped == 0 {
        client
            .audio_dsp_mode
            .store(0, std::sync::atomic::Ordering::Release);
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

/// Initializes persistent rotating disk JSONL logging (`5 x 10 MiB`) for `Qlink Dev` / Blackbox.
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
        } else if cfg!(target_os = "macos") {
            "macos".to_string()
        } else {
            "android".to_string()
        }
    });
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
    let copy_len = bytes.len().min(out_cap - 1);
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
    let zip = qlink_media::diagnostics::dev_telemetry().export_zip_bytes(slice_only, &[]);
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
    exp_flags_start: qlink_proto::exp_flags::ExpFlagTriggerSnapshot,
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
    let is_chaos = stage_id.contains("chaos") || stage_id.contains("64m");
    let gap_limit = if is_chaos { 650.0 } else { 320.0 };
    let mut fail_reasons: Vec<String> = Vec::new();
    if samples.is_empty() {
        fail_reasons.push("no_telemetry_samples".into());
    }
    if fps_p50 < 10.0 {
        fail_reasons.push(format!("low_fps_p50:{fps_p50:.1}"));
    }
    if rtt_p95 >= 300.0 {
        fail_reasons.push(format!("high_rtt_p95:{rtt_p95:.1}ms"));
    }
    if max_gap_ms > gap_limit {
        fail_reasons.push(format!("stutter_gap:{max_gap_ms:.0}ms>{gap_limit:.0}ms"));
    }
    let passed = fail_reasons.is_empty();
    serde_json::json!({
        "stage_id": stage_id,
        "stage_name": stage_name,
        "samples": samples.len(),
        "rtt_p50_ms": (autotest_pct(&rtts, 50.0) * 10.0).round() / 10.0,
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
        "exp_flag_triggers": qlink_proto::exp_flags::ExpFlagTriggerSnapshot::capture().delta_since(exp_flags_start),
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
    let allow_cf_relay = client.allow_cf_relay.load(Ordering::Acquire);
    let preset_code = client.assist_code.lock().ok().and_then(|g| g.clone());
    let work_dir = client
        .work_dir
        .lock()
        .ok()
        .and_then(|g| g.clone())
        .unwrap_or_else(std::env::temp_dir);

    client.rt.spawn(async move {
        const TOTAL_STAGES: u32 = 10;
        let run_id = format!(
            "at3-{}",
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap_or_default()
                .as_millis()
        );
        let suite_started = Instant::now();
        let suite_exp_flags_start = qlink_proto::exp_flags::ExpFlagTriggerSnapshot::capture();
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
                "suite_version": "v3.0-chaos-64m",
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
            &serde_json::json!({ "version": "v3.0-chaos-64m", "stages": TOTAL_STAGES, "run_id": run_id }).to_string(),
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
                    let stage_exp_flags_start = qlink_proto::exp_flags::ExpFlagTriggerSnapshot::capture();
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
                    let rep = summarize_autotest_stage($id, $name, &samples, $extra, stage_exp_flags_start);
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
            let stage_exp_flags_start = qlink_proto::exp_flags::ExpFlagTriggerSnapshot::capture();
            qlink_media::diagnostics::dev_telemetry().emit(
                "INFO", "CONNECTED", "autotest.stage", "stage_start", "ok", 0, &run_id, &sid,
                r#"{"idx":2,"stage_id":"T2_quality_ladder_full","tiers":[5000,12000,22000,35000]}"#,
            );
            let mut all_t2 = Vec::new();
            let mut tier_summaries = Vec::new();
            for (label, br, scale, allow444) in [
                ("smooth_5m", 5_000u32, 75u32, false),
                ("hd_12m", 12_000, 100, false),
                ("uhd_22m", 22_000, 100, false),
                ("original_35m", 35_000, 100, true),
            ] {
                if cancel_flag.load(Ordering::Acquire) { break; }
                let sub_exp_flags_start = qlink_proto::exp_flags::ExpFlagTriggerSnapshot::capture();
                send_intent_ex(0, br, 60, scale, allow444);
                let w = sample_window(5, true, &cancel_flag, &motion, &latest_snap).await;
                let sub = summarize_autotest_stage(label, label, &w, serde_json::json!({"target_kbps":br,"scale":scale}), sub_exp_flags_start);
                tier_summaries.push(sub);
                all_t2.extend(w);
            }
            let rep = summarize_autotest_stage(
                "T2_quality_ladder_full",
                "五档画质全阶梯真实对比(5M→12M→22M→35M)",
                &all_t2,
                serde_json::json!({"tiers": tier_summaries}),
                stage_exp_flags_start,
            );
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
            let stage_exp_flags_start = qlink_proto::exp_flags::ExpFlagTriggerSnapshot::capture();
            qlink_media::diagnostics::dev_telemetry().emit(
                "INFO", "CONNECTED", "autotest.stage", "stage_start", "ok", 0, &run_id, &sid,
                r#"{"idx":3,"stage_id":"T3_scene_intents_fps"}"#,
            );
            let mut all_t3 = Vec::new();
            let mut intent_summaries = Vec::new();
            for (label, mode, br, fps) in [
                ("office_60", 1i32, 20_000u32, 60u32),
                ("gaming_120", 2, 25_000, 120),
                ("powersave_30", 3, 8_000, 30),
                ("auto_60", 0, 0, 60),
            ] {
                if cancel_flag.load(Ordering::Acquire) { break; }
                let sub_exp_flags_start = qlink_proto::exp_flags::ExpFlagTriggerSnapshot::capture();
                send_intent_ex(mode, br, fps, 100, false);
                let w = sample_window(4, mode != 3, &cancel_flag, &motion, &latest_snap).await;
                intent_summaries.push(summarize_autotest_stage(label, label, &w, serde_json::json!({"mode":mode,"fps":fps}), sub_exp_flags_start));
                all_t3.extend(w);
            }
            let rep = summarize_autotest_stage(
                "T3_scene_intents_fps",
                "四大场景意图与帧率验证(办公/电竞120/省电30/智能)",
                &all_t3,
                serde_json::json!({"intents": intent_summaries}),
                stage_exp_flags_start,
            );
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
            let stage_exp_flags_start = qlink_proto::exp_flags::ExpFlagTriggerSnapshot::capture();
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
                stage_exp_flags_start,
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
            let stage_exp_flags_start = qlink_proto::exp_flags::ExpFlagTriggerSnapshot::capture();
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
                stage_exp_flags_start,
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
            match ViewerSession::connect_with_policy_ex(
                &identity,
                ViewerConnectOptions {
                    hub_ws_url: hub_ws_url.clone(),
                    stun_addr: None,
                    target_device_id: target_id.clone(),
                    force_relay,
                    allow_cf_relay,
                    p2p_grace: Duration::from_millis(4000),
                },
                false,
                allow_pure_relay,
                true,
            )
            .await
            {
                Ok(mut s) => {
                    if let Ok(Some(first)) = tokio::time::timeout(Duration::from_millis(4500), s.recv_control()).await {
                        let mut early_rejected: Option<String> = None;
                        let (seen_initial_hs, initial_epoch) = match first.payload {
                            Some(ControlPayload::AuthChallenge(ch)) => {
                                if let Some(code) = preset_code.as_deref().filter(|c| !c.trim().is_empty()) {
                                    let resp = qlink_advanced::assist_auth::answer_challenge(&ch, code);
                                    let _ = s.send_control(ControlPayload::AuthResponse(resp)).await;
                                    if let Ok(Some(reply)) = tokio::time::timeout(Duration::from_secs(5), s.recv_control()).await {
                                        if let Some(ControlPayload::HostStatus(st)) = reply.payload {
                                            if !st.auth_accepted {
                                                early_rejected = Some(st.auth_message);
                                                (false, None)
                                            } else if st.auth_message != "authenticated" {
                                                (true, st.capabilities.as_ref().map(|c| c.grant_epoch))
                                            } else {
                                                (false, None)
                                            }
                                        } else {
                                            (false, None)
                                        }
                                    } else {
                                        (false, None)
                                    }
                                } else {
                                    (false, None)
                                }
                            }
                            Some(ControlPayload::HostStatus(st)) => {
                                if !st.auth_accepted {
                                    early_rejected = Some(st.auth_message);
                                    (false, None)
                                } else {
                                    (true, st.capabilities.as_ref().map(|c| c.grant_epoch))
                                }
                            }
                            _ => (false, None),
                        };
                        let mut rejected_reason = early_rejected;
                        if rejected_reason.is_none() && s.send_bind_bulk(&identity, &sid).await.is_ok() {
                            let mut barrier = BindBulkBarrierState::new(seen_initial_hs, initial_epoch);
                            let dl = Instant::now() + Duration::from_secs(2);
                            while Instant::now() < dl {
                                let rem = dl.saturating_duration_since(Instant::now());
                                match tokio::time::timeout(rem, s.recv_control()).await {
                                    Ok(Some(m)) => {
                                        if let Some(ControlPayload::HostStatus(ref st)) = m.payload {
                                            match barrier.on_host_status(st) {
                                                BindBulkBarrierDecision::Continue => continue,
                                                BindBulkBarrierDecision::Confirmed => break,
                                                BindBulkBarrierDecision::Rejected(reason) => {
                                                    rejected_reason = Some(reason);
                                                    break;
                                                }
                                            }
                                        }
                                    }
                                    _ => break,
                                }
                            }
                        }
                        if let Some(reason) = rejected_reason {
                            s.conn.close(0u32.into(), b"bulk bind rejected");
                            if let Some(live) = live_conn_opt.clone() {
                                qlink_media::diagnostics::dev_telemetry().emit(
                                    "WARN", "CONNECTED", "feature.file", "bulk_dial_fallback", "warn",
                                    0, &run_id, &sid, &serde_json::json!({ "reason": reason }).to_string(),
                                );
                                Ok((live, "qlink/2-fallback"))
                            } else {
                                anyhow::bail!("被控端拒绝连接: {reason}")
                            }
                        } else {
                            let c = s.conn.clone();
                            autotest_bulk_session = Some(s);
                            Ok((c, "qlink-bulk/2"))
                        }
                    } else if let Some(live) = live_conn_opt.clone() {
                        qlink_media::diagnostics::dev_telemetry().emit(
                            "WARN", "CONNECTED", "feature.file", "bulk_dial_fallback", "warn",
                            0, &run_id, &sid, r#"{"reason":"ctrl_handshake_timeout"}"#,
                        );
                        s.conn.close(0u32.into(), b"autotest bulk fallback");
                        Ok((live, "qlink/2-fallback"))
                    } else {
                        anyhow::bail!("qlink-bulk/2 handshake timeout")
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
                    let (dl_dir_ok, remote_base) = match downloads {
                        Ok(Ok((resolved, _))) => (true, resolved),
                        _ => (false, String::new()),
                    };
                    let mut small_ok = 0u32;
                    let mut mid_up_ok = false;
                    let mut mid_dn_ok = false;
                    let mut mid_match = false;
                    let mut mid_up_mbps = 0.0_f64;
                    let mut mid_dn_mbps = 0.0_f64;
                    let mut xfer_err = String::new();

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
                    let local_up = work_dir.join("qlink_at3_64m_up.bin");
                    let local_dn = work_dir.join("qlink_at3_64m_dn.bin");
                    let rpath = format!("{remote_base}{sep}qlink_at3_64m.bin");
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
                    let stage_exp_flags_start = qlink_proto::exp_flags::ExpFlagTriggerSnapshot::capture();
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

                    if let Err(e) = write_streaming_probe_file(&local_up, BIG_SIZE, 0x9C) {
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
                                    hash_match = verify_streaming_probe_file(&local_dn, BIG_SIZE, 0x9C);
                                }
                                Ok(Err(e)) => xfer_err = format!("64m_dn: {e}"),
                                Err(_) => xfer_err = "64m_dn_timeout".into(),
                            }
                        }
                        let _ = std::fs::remove_file(&local_up);
                        let _ = std::fs::remove_file(&local_dn);
                    }
                    sampler_stop.store(true, Ordering::Release);
                    let video_snaps = sampler_task.await.unwrap_or_default();
                    let vid_summary = summarize_autotest_stage("T7_video_under_64m", "64MiB期间视频质量", &video_snaps, serde_json::json!({}), stage_exp_flags_start);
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
                            let _ = term.detach().await;
                            serde_json::json!({
                                "stage_id": "T8_pty_ime_flood_verify",
                                "stage_name": "ConPTY高频刷屏+退格回车保序回环+清理压测文件",
                                "bulk_mode": mode,
                                "write_ok": w1 && w2,
                                "resize_ok": resize_ok,
                                "flood_120_done": flood_done,
                                "ime_backspace_enter_ok": ime_ok,
                                "output_bytes": total_out_bytes,
                                "passed": w1 && w2 && resize_ok && ime_ok,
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
            let stage_exp_flags_start = qlink_proto::exp_flags::ExpFlagTriggerSnapshot::capture();
            qlink_media::diagnostics::dev_telemetry().emit(
                "INFO", "CONNECTED", "autotest.stage", "stage_start", "ok", 0, &run_id, &sid,
                r#"{"idx":9,"stage_id":"T9_chaos_max_all_channels","duration_secs":20}"#,
            );
            // Launch background 16 MiB file upload on `qlink-bulk/2` concurrently with video/input/switching!
            let bulk_bg_handle = if let (Ok((conn, _)), Some(remote_base)) = (&bulk_conn_res, &remote_cleanup_dir) {
                let conn_c = conn.clone();
                let sep = if remote_base.ends_with('\\') || remote_base.ends_with('/') { "" } else { "\\" };
                let rpath = format!("{remote_base}{sep}qlink_at3_chaos16m.bin");
                let local_p = work_dir.join("qlink_at3_chaos16m.bin");
                let coord_c = link_coord.clone();
                let is_bulk_alpn = qlink_net::identity::is_bulk_v2_connection(&conn_c);
                Some(tokio::spawn(async move {
                    const SZ: usize = 16 * 1024 * 1024;
                    if write_streaming_probe_file(&local_p, SZ, 0xCC).is_err() {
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
                // Switch quality/intent/FPS every 1.5s while bulk file & 120Hz mouse run!
                if tick % 150 == 0 {
                    match switch_idx % 4 {
                        0 => send_intent_ex(0, 35_000, 60, 100, true),
                        1 => send_intent_ex(2, 28_000, 120, 100, false),
                        2 => send_intent_ex(1, 20_000, 60, 100, false),
                        _ => send_intent_ex(0, 12_000, 60, 100, false),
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
                Some(h) => h.await.unwrap_or((false, 0.0)),
                None => (true, 0.0),
            };
            // Clean up chaos16m remote file via quick ConPTY command if available
            if let (Ok((conn, _)), Some(remote_base)) = (&bulk_conn_res, &remote_cleanup_dir) {
                let sep = if remote_base.ends_with('\\') || remote_base.ends_with('/') { "" } else { "\\" };
                let pty_sid = format!("at3-cln-{}", &run_id[run_id.len().saturating_sub(6)..]);
                if let Ok(Ok(mut term)) = tokio::time::timeout(
                    Duration::from_secs(4),
                    qlink_tools::terminal::RemoteTerminalClient::attach(conn, &pty_sid, 80, 24, None),
                ).await {
                    // Use `cmd /c del` so cleanup succeeds under BOTH PowerShell and cmd.exe,
                    // and allow enough time on high-RTT links before detaching the PTY.
                    let cmd = format!("cmd /c del /f /q \"{remote_base}{sep}qlink_at3_*.bin\" 2>nul\r\n");
                    let _ = term.write_input(cmd.as_bytes()).await;
                    tokio::time::sleep(Duration::from_millis(800)).await;
                    let _ = term.detach().await;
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
                stage_exp_flags_start,
            );
            if !bg_bulk_ok {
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
            "exp_flag_triggers": qlink_proto::exp_flags::ExpFlagTriggerSnapshot::capture().delta_since(suite_exp_flags_start),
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
            if cancelled { "已手动停止" } else { "14项全功能自测完成" },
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
    let copy_len = bytes.len().min(out_cap - 1);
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

/// Sends a Phase 4 Host security/utility command from mobile (`1=Lock`, `2=PrivacyScreen`, `3=MuteHost`, `4=SendWol`, ..., `19=UnlockSession`, `20=UpdateHost`).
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
    let resolved_action = match action {
        19 => qlink_proto::control::HostActionKind::UnlockSession as i32,
        20 => qlink_proto::control::HostActionKind::UpdateHost as i32,
        other => qlink_proto::control::HostActionKind::try_from(other)
            .map(|k| k as i32)
            .unwrap_or(other),
    };
    let arg = read_c_str(arg_utf8).unwrap_or_default();
    let client = &*client;
    try_send_cmd(
        client,
        OutboundCmd::HostCommand(qlink_proto::control::HostCommand {
            action: resolved_action,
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

fn floor_utf8_boundary(s: &str, max_bytes: usize) -> usize {
    if max_bytes >= s.len() {
        return s.len();
    }
    let mut n = max_bytes;
    while n > 0 && !s.is_char_boundary(n) {
        n -= 1;
    }
    n
}

unsafe fn write_c_buf(out_buf: *mut c_char, out_cap: usize, text: &str) -> i32 {
    if out_buf.is_null() || out_cap == 0 {
        return -1;
    }
    let n = floor_utf8_boundary(text, out_cap.saturating_sub(1));
    std::ptr::copy_nonoverlapping(text.as_bytes().as_ptr(), out_buf as *mut u8, n);
    *out_buf.add(n) = 0;
    n as i32
}

fn alloc_c_string(text: &str) -> *mut c_char {
    let sanitized = if text.as_bytes().contains(&0) {
        std::borrow::Cow::Owned(text.replace('\0', ""))
    } else {
        std::borrow::Cow::Borrowed(text)
    };
    CString::new(sanitized.as_ref())
        .map(CString::into_raw)
        .unwrap_or(std::ptr::null_mut())
}

/// Frees a heap-allocated UTF-8 C string returned by dynamic-length Qlink FFI functions
/// (such as `qlink_client_list_dir_page`). Safe to call with NULL.
#[no_mangle]
pub unsafe extern "C" fn qlink_string_free(ptr: *mut c_char) {
    if !ptr.is_null() {
        drop(CString::from_raw(ptr));
    }
}

fn classify_file_list_error_kind(msg: &str) -> &'static str {
    let lower = msg.to_ascii_lowercase();
    if lower.contains("超时") || lower.contains("timeout") || lower.contains("timed out") {
        "timeout"
    } else if lower.contains("permission")
        || lower.contains("access is denied")
        || lower.contains("denied")
        || lower.contains("拒绝")
        || lower.contains("权限")
    {
        "permission_denied"
    } else if lower.contains("not found")
        || lower.contains("cannot find")
        || lower.contains("no such file")
        || lower.contains("找不到")
        || lower.contains("不存在")
    {
        "not_found"
    } else {
        "io_error"
    }
}

fn friendly_error_for_kind(kind: &str) -> &'static str {
    match kind {
        "permission_denied" => "无访问权限（需管理员或系统服务）",
        "not_found" => "路径不存在或已被移除",
        "timeout" => "读取超时，点击重试",
        "io_error" => "读取目录失败，请重试",
        _ => "",
    }
}

async fn resolve_viewer_stun_override(
    stun_addr_spec: Option<&str>,
) -> Option<std::net::SocketAddr> {
    let spec = stun_addr_spec?.trim();
    if spec.is_empty() {
        return None;
    }
    qlink_net::connector::resolve_relay_addr(spec).await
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

#[derive(Debug, Clone, PartialEq, Eq)]
enum BindBulkBarrierDecision {
    Continue,
    Confirmed,
    Rejected(String),
}

#[derive(Debug, Clone)]
struct BindBulkBarrierState {
    seen_initial_hs: bool,
    initial_epoch: Option<u64>,
}

impl BindBulkBarrierState {
    fn new(seen_initial_hs: bool, initial_epoch: Option<u64>) -> Self {
        Self {
            seen_initial_hs,
            initial_epoch,
        }
    }

    fn on_host_status(&mut self, st: &qlink_proto::control::HostStatus) -> BindBulkBarrierDecision {
        if !st.auth_accepted {
            return BindBulkBarrierDecision::Rejected(st.auth_message.clone());
        }
        if st.auth_message == "bind_bulk_ok" {
            return BindBulkBarrierDecision::Confirmed;
        }
        if st.auth_message == "authenticated" {
            return BindBulkBarrierDecision::Continue;
        }
        let epoch_advanced = st
            .capabilities
            .as_ref()
            .is_some_and(|c| self.initial_epoch.is_some_and(|e| c.grant_epoch > e));
        if !self.seen_initial_hs {
            self.seen_initial_hs = true;
            self.initial_epoch = st.capabilities.as_ref().map(|c| c.grant_epoch);
            return BindBulkBarrierDecision::Continue;
        }
        let no_epoch_metadata = self.initial_epoch.is_none() || st.capabilities.is_none();
        if epoch_advanced || (no_epoch_metadata && st.auth_message != "authenticated") {
            return BindBulkBarrierDecision::Confirmed;
        }
        BindBulkBarrierDecision::Continue
    }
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

    // 1. Short-lock cache lookup + per-`(norm_target, force_relay)` singleflight coalescing:
    //    - Healthy cached `qlink-bulk/2` with matching path epoch returns immediately without blocking.
    //    - Concurrent callers for the same `(target, force_relay)` coalesce onto the leader's dial
    //      (protected by RAII Drop Guard against errors, cancellation, disconnect, or panics).
    //    - Distinct targets or relay modes dial concurrently with zero cross-key lock contention.
    let pool_key = file_conn_pool_key(&norm_target, force_relay);
    let norm_target_check = norm_target.clone();
    let norm_target_store = norm_target.clone();
    client
        .file_cache
        .get_or_dial(
            &pool_key,
            |cached| {
                if cached.target_device_id == norm_target_check
                    && cached.session.conn.close_reason().is_none()
                    && cached.bound_path_epoch == active_path_epoch
                {
                    Some(cached.session.conn.clone())
                } else {
                    if cached.target_device_id == norm_target_check
                        && cached.bound_path_epoch != active_path_epoch
                    {
                        tracing::info!(
                            old_epoch = cached.bound_path_epoch,
                            new_epoch = active_path_epoch,
                            "Interactive path migrated; smoothly rebuilding qlink-bulk/2 over promoted path"
                        );
                    }
                    None
                }
            },
            |old| {
                old.session.conn.close(0u32.into(), b"bulk path migration");
            },
            || async move {
                // 2. Establish a fresh isolated `qlink-bulk/2` (Cubic, tools_only=true) session (zero Host capture!)
                //    and send Ed25519-signed `BindBulk` AFTER Host auth completes so capability upgrade is deterministic.
                let allow_pure_relay = client
                    .allow_pure_relay
                    .load(std::sync::atomic::Ordering::Acquire);
                let allow_cf_relay = client
                    .allow_cf_relay
                    .load(std::sync::atomic::Ordering::Acquire);
                let mut session = match ViewerSession::connect_with_policy_ex(
                    &client.identity,
                    ViewerConnectOptions {
                        hub_ws_url: hub_ws_url.to_string(),
                        stun_addr: None,
                        target_device_id: target_device_id.to_string(),
                        force_relay,
                        allow_cf_relay,
                        p2p_grace: FILE_CONN_P2P_GRACE,
                    },
                    true,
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
                            return Ok((live, None));
                        }
                        return Err(bulk_err);
                    }
                };

                // The Host's first control message is deterministic: either `AuthChallenge` (code-gated
                // third-party assist) or the initial `HostStatus` snapshot (same-account / already allowed).
                // If a busy/minimal host does not service a second bulk peer within 4.0s and an active live
                // connection already exists, gracefully fall back to `fallback_live_conn`.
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
                            return Ok((live, None));
                        }
                        anyhow::bail!("等待被控端响应超时，请确认对方在线且已开启被控");
                    }
                };
                let (seen_initial_hs, initial_epoch) = match first.payload {
                    Some(ControlPayload::AuthChallenge(ch)) => {
                        let Some(code) = preset_code.filter(|c| !c.trim().is_empty()) else {
                            session.conn.close(0u32.into(), b"assist code required");
                            anyhow::bail!("对方需要远程协助验证码，请先输入验证码后重试");
                        };
                        let resp = qlink_advanced::assist_auth::answer_challenge(&ch, &code);
                        session.send_control(ControlPayload::AuthResponse(resp)).await?;
                        let reply = tokio::time::timeout(Duration::from_secs(8), session.recv_control())
                            .await
                            .map_err(|_| anyhow::anyhow!("验证码校验超时"))?
                            .ok_or_else(|| anyhow::anyhow!("被控端已断开连接"))?;
                        if let Some(ControlPayload::HostStatus(st)) = reply.payload {
                            if !st.auth_accepted {
                                anyhow::bail!("Host rejected assistance code: {}", st.auth_message);
                            }
                            if st.auth_message != "authenticated" {
                                (true, st.capabilities.as_ref().map(|c| c.grant_epoch))
                            } else {
                                (false, None)
                            }
                        } else {
                            (false, None)
                        }
                    }
                    Some(ControlPayload::HostStatus(st)) => {
                        if !st.auth_accepted {
                            anyhow::bail!("被控端拒绝连接: {}", st.auth_message);
                        }
                        (true, st.capabilities.as_ref().map(|c| c.grant_epoch))
                    }
                    _ => (false, None),
                };

                // M3: Bind this `qlink-bulk/2` session to the active primary interactive session's capability
                // epoch via Ed25519 signature and wait for the Host's `HostStatus` acknowledgement barrier.
                if let Some(ref pid) = active_primary_sid {
                    if session.send_bind_bulk(&client.identity, pid).await.is_ok() {
                        let mut barrier = BindBulkBarrierState::new(seen_initial_hs, initial_epoch);
                        let mut rejected_reason: Option<String> = None;
                        let deadline = Instant::now() + Duration::from_secs(2);
                        while Instant::now() < deadline {
                            let rem = deadline.saturating_duration_since(Instant::now());
                            match tokio::time::timeout(rem, session.recv_control()).await {
                                Ok(Some(msg)) => {
                                    if let Some(ControlPayload::HostStatus(ref st)) = msg.payload {
                                        match barrier.on_host_status(st) {
                                            BindBulkBarrierDecision::Continue => continue,
                                            BindBulkBarrierDecision::Confirmed => break,
                                            BindBulkBarrierDecision::Rejected(reason) => {
                                                rejected_reason = Some(reason);
                                                break;
                                            }
                                        }
                                    }
                                }
                                _ => break,
                            }
                        }
                        if let Some(reason) = rejected_reason {
                            session.conn.close(0u32.into(), b"bulk bind rejected");
                            anyhow::bail!("被控端拒绝连接: {reason}");
                        }
                    }
                }

                let conn = session.conn.clone();
                Ok((
                    conn,
                    Some(CachedFileSession {
                        target_device_id: norm_target_store,
                        bound_path_epoch: active_path_epoch,
                        session,
                    }),
                ))
            },
        )
        .await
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
    // Scans both direct (`|0`) and pure-relay (`|1`) pool keys for this connection's stable_id
    // (and any sibling key sharing the same target whose connection is already closed).
    let stable_id = conn.stable_id();
    let evicted = client.file_cache.invalidate_if(|cached| {
        cached.session.conn.stable_id() == stable_id
            || cached.session.conn.close_reason().is_some()
    });
    for stale in evicted {
        stale.session.conn.close(0u32.into(), b"file session reset");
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
            let required = json.len().saturating_add(1);
            if required > out_cap {
                // Never silently truncate JSON mid-string or mid-UTF-8; signal exact required size!
                *out_buf = 0;
                return -(required.min(i32::MAX as usize) as i32);
            }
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

/// Paginated remote directory listing (`ListDirPage`) returning a heap-allocated UTF-8 JSON C string
/// with ZERO fixed buffer truncation (caller MUST free the returned pointer via `qlink_string_free`).
#[no_mangle]
pub unsafe extern "C" fn qlink_client_list_dir_page(
    client: *mut QlinkClient,
    hub_ws_url: *const c_char,
    target_device_id: *const c_char,
    remote_path: *const c_char,
    cursor: u32,
    limit: u32,
    query_utf8: *const c_char,
    force_relay: bool,
) -> *mut c_char {
    let make_err = |path: &str, kind: &str, msg: &str| -> *mut c_char {
        let payload = serde_json::json!({
            "path": path,
            "entries": [],
            "total_count": 0,
            "next_cursor": 0,
            "has_more": false,
            "skipped_count": 0,
            "error_kind": kind,
            "error": msg,
        });
        alloc_c_string(&payload.to_string())
    };
    if client.is_null() {
        return make_err("", "io_error", "invalid client handle");
    }
    let client = &*client;
    let Some(hub) = read_c_str(hub_ws_url).filter(|s| !s.trim().is_empty()) else {
        return make_err("", "io_error", "missing hub url");
    };
    let Some(target) = read_c_str(target_device_id).filter(|s| !s.trim().is_empty()) else {
        return make_err("", "io_error", "missing target device id");
    };
    let path = read_c_str(remote_path).unwrap_or_default();
    let query = read_c_str(query_utf8).unwrap_or_default();
    let t0 = Instant::now();

    let res = client.rt.block_on(async {
        let conn = resolve_file_conn(client, &hub, &target, force_relay)
            .await
            .map_err(|e| {
                let msg = e.to_string();
                let kind = classify_file_list_error_kind(&msg);
                (msg, kind)
            })?;
        let listed = tokio::time::timeout(
            Duration::from_secs(20),
            qlink_tools::file_transfer::list_remote_dir_page(&conn, &path, cursor, limit, &query),
        )
        .await;
        match listed {
            Ok(Ok(page)) => Ok(page),
            Ok(Err(e)) => {
                if conn.close_reason().is_some() || is_transport_error(&e) {
                    invalidate_file_cache_if_matches(client, &conn).await;
                }
                Err((e.to_string(), classify_file_list_error_kind(&e.to_string())))
            }
            Err(_) => {
                invalidate_file_cache_if_matches(client, &conn).await;
                Err(("读取超时，点击重试".to_string(), "timeout"))
            }
        }
    });

    match res {
        Ok(page) => {
            let err_text = if page.error_kind.is_empty() {
                None
            } else {
                Some(friendly_error_for_kind(&page.error_kind))
            };
            let mut obj = serde_json::json!({
                "path": page.path,
                "entries": page.entries,
                "total_count": page.total_count,
                "next_cursor": page.next_cursor,
                "has_more": page.has_more,
                "skipped_count": page.skipped_count,
                "error_kind": page.error_kind,
            });
            if let Some(msg) = err_text {
                if !msg.is_empty() {
                    obj["error"] = serde_json::Value::String(msg.to_string());
                }
            }
            let json = obj.to_string();
            qlink_media::diagnostics::dev_telemetry().emit(
                "INFO", "CONNECTED", "feature.file", "list_dir_page", "ok",
                t0.elapsed().as_millis() as u64, "", "",
                &serde_json::json!({
                    "path": path,
                    "cursor": cursor,
                    "count": page.entries.len(),
                    "total": page.total_count,
                    "skipped": page.skipped_count,
                    "bytes": json.len()
                }).to_string(),
            );
            alloc_c_string(&json)
        }
        Err((msg, kind)) => {
            qlink_media::diagnostics::dev_telemetry().emit(
                "ERROR", "CONNECTED", "feature.file", "list_dir_page", "err",
                t0.elapsed().as_millis() as u64, "", "",
                &serde_json::json!({ "path": path, "error_kind": kind, "error": msg }).to_string(),
            );
            make_err(&path, kind, &msg)
        }
    }
}

/// Starts a lightweight pure-file P2P QUIC host sandboxed strictly to `file_root` (C8.1).
/// Zero video capture, zero screen recording, zero Aliyun HTTP file-body relay.
/// Returns 0 on success or negative error code (`-1` null client, `-2` missing hub, `-3` missing root, `-4` start error).
#[no_mangle]
pub unsafe extern "C" fn qlink_client_enable_file_host(
    client: *mut QlinkClient,
    hub_url: *const c_char,
    file_root: *const c_char,
    stun_addr: *const c_char,
) -> i32 {
    if client.is_null() {
        return -1;
    }
    let Some(hub) = read_c_str(hub_url)
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
    else {
        return -2;
    };
    let Some(root_str) = read_c_str(file_root)
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
    else {
        return -3;
    };
    let stun = read_c_str(stun_addr)
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());
    let root_path = std::path::PathBuf::from(&root_str);
    let client = &*client;

    if let Ok(g) = client.file_host.lock() {
        if let Some(existing) = g.as_ref() {
            if existing.matches(&hub, &root_path) {
                return 0;
            }
        }
    }

    qlink_client_disable_file_host(client as *const QlinkClient as *mut QlinkClient);

    let device_name = client
        .sender_name
        .lock()
        .ok()
        .map(|s| s.clone())
        .filter(|s| !s.trim().is_empty())
        .unwrap_or_else(|| "Qlink Mobile".to_string());
    let os_name = if cfg!(target_os = "ios") {
        "ios"
    } else if cfg!(target_os = "android") {
        "android"
    } else if cfg!(target_os = "macos") {
        "macos"
    } else {
        "windows"
    }
    .to_string();

    match mobile_host::start_pure_file_host(
        client.rt.handle(),
        client.identity.clone(),
        hub,
        root_path,
        stun,
        device_name,
        os_name,
    ) {
        Ok(handle) => {
            if let Ok(mut g) = client.file_host.lock() {
                *g = Some(handle);
            }
            0
        }
        Err(e) => {
            tracing::warn!(error = %e, "qlink_client_enable_file_host failed");
            -4
        }
    }
}

/// Stops the pure-file P2P QUIC host if running.
#[no_mangle]
pub unsafe extern "C" fn qlink_client_disable_file_host(client: *mut QlinkClient) {
    if client.is_null() {
        return;
    }
    let client = &*client;
    if let Ok(mut g) = client.file_host.lock() {
        if let Some(old) = g.take() {
            old.stop();
        }
    }
}

/// Downloads a remote file to `local_path` with resumable BLAKE3 verification.
/// Requests cooperative pause on any in-flight `qlink_client_file_download` / `qlink_client_file_upload`.
/// Partial data is flushed to disk so calling download/upload again resumes via BLAKE3 prefix verification.
#[no_mangle]
pub unsafe extern "C" fn qlink_client_file_pause(client: *mut QlinkClient) {
    if client.is_null() {
        return;
    }
    let client = &*client;
    client
        .file_transfer_cancel
        .store(true, std::sync::atomic::Ordering::Release);
}

/// Returns transferred bytes (>= 0) on success, -2 when paused (partial preserved), or -1 with UTF-8 error text in `err_buf`.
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

    client
        .file_transfer_cancel
        .store(false, std::sync::atomic::Ordering::Release);
    let cancel_flag = client.file_transfer_cancel.clone();
    let event_cb = client.event_cb.clone();
    let display_name = rpath
        .rsplit(['\\', '/'])
        .next()
        .filter(|s| !s.is_empty())
        .unwrap_or(&rpath)
        .to_string();
    let t0 = Instant::now();
    let mut last_emit = Instant::now() - Duration::from_secs(1);
    let mut last_done_bytes = 0u64;
    let mut last_total_bytes = 0u64;
    let mut initial_offset: Option<u64> = None;

    let res = client.rt.block_on(async {
        let conn = resolve_file_conn(client, &hub, &target, force_relay).await?;
        let report = match qlink_tools::file_transfer::download_file_resumable_cancellable(
            &conn,
            &rpath,
            Path::new(&lpath),
            0,
            Some(&cancel_flag),
            |done, total| {
                let first = initial_offset.is_none();
                let base_off = *initial_offset.get_or_insert(done);
                last_done_bytes = done;
                last_total_bytes = total;
                let now = Instant::now();
                if first || done >= total || now.saturating_duration_since(last_emit) >= Duration::from_millis(80) {
                    last_emit = now;
                    let elapsed = now.saturating_duration_since(t0).as_secs_f64().max(0.05);
                    let speed_bps = (done.saturating_sub(base_off) as f64 / elapsed) as u64;
                    emit_event_json(
                        &event_cb,
                        &serde_json::json!({
                            "type": "file_progress",
                            "direction": "download",
                            "name": display_name,
                            "remote_path": rpath,
                            "local_path": lpath,
                            "done_bytes": done,
                            "total_bytes": total,
                            "speed_bps": speed_bps,
                            "resumed_from": base_off,
                            "state": "running",
                        }),
                    );
                }
            },
        )
        .await
        {
            Ok(r) => r,
            Err(e) => {
                if !e.to_string().contains(qlink_tools::file_transfer::TRANSFER_PAUSED_ERR)
                    && (conn.close_reason().is_some() || is_transport_error(&e))
                {
                    invalidate_file_cache_if_matches(client, &conn).await;
                }
                return Err(e);
            }
        };
        Ok::<u64, anyhow::Error>(report.total_size)
    });

    match res {
        Ok(total) => {
            emit_event_json(
                &event_cb,
                &serde_json::json!({
                    "type": "file_progress",
                    "direction": "download",
                    "name": display_name,
                    "remote_path": rpath,
                    "local_path": lpath,
                    "done_bytes": total,
                    "total_bytes": total,
                    "speed_bps": 0,
                    "resumed_from": initial_offset.unwrap_or(0),
                    "state": "done",
                }),
            );
            qlink_media::diagnostics::dev_telemetry().emit(
                "INFO", "CONNECTED", "feature.file", "file_download", "ok",
                t0.elapsed().as_millis() as u64, "", "",
                &serde_json::json!({ "bytes": total }).to_string(),
            );
            total as i64
        }
        Err(e) => {
            let msg = e.to_string();
            if msg.contains(qlink_tools::file_transfer::TRANSFER_PAUSED_ERR) {
                emit_event_json(
                    &event_cb,
                    &serde_json::json!({
                        "type": "file_progress",
                        "direction": "download",
                        "name": display_name,
                        "remote_path": rpath,
                        "local_path": lpath,
                        "done_bytes": last_done_bytes,
                        "total_bytes": last_total_bytes,
                        "speed_bps": 0,
                        "resumed_from": initial_offset.unwrap_or(0),
                        "state": "paused",
                    }),
                );
                write_c_buf(err_buf, err_cap, "PAUSED");
                return -2;
            }
            emit_event_json(
                &event_cb,
                &serde_json::json!({
                    "type": "file_progress",
                    "direction": "download",
                    "name": display_name,
                    "remote_path": rpath,
                    "local_path": lpath,
                    "done_bytes": last_done_bytes,
                    "total_bytes": last_total_bytes,
                    "speed_bps": 0,
                    "resumed_from": initial_offset.unwrap_or(0),
                    "state": "error",
                    "error": msg,
                }),
            );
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
/// Returns transferred bytes (>= 0) on success, -2 when paused, or -1 with UTF-8 error text in `err_buf`.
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

    client
        .file_transfer_cancel
        .store(false, std::sync::atomic::Ordering::Release);
    let cancel_flag = client.file_transfer_cancel.clone();
    let event_cb = client.event_cb.clone();
    let display_name = rpath
        .rsplit(['\\', '/'])
        .next()
        .filter(|s| !s.is_empty())
        .unwrap_or(&rpath)
        .to_string();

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
    let mut last_emit = Instant::now() - Duration::from_secs(1);
    let mut last_done_bytes = 0u64;
    let mut last_total_bytes = 0u64;
    let mut initial_offset: Option<u64> = None;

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
        let report = match qlink_tools::file_transfer::upload_file_resumable_paced_cancellable(
            &conn,
            Path::new(&lpath),
            &rpath,
            upload_pacer.as_ref(),
            Some(&cancel_flag),
            |done, total| {
                let first = initial_offset.is_none();
                let base_off = *initial_offset.get_or_insert(done);
                last_done_bytes = done;
                last_total_bytes = total;
                let now = Instant::now();
                if first || done >= total || now.saturating_duration_since(last_emit) >= Duration::from_millis(80) {
                    last_emit = now;
                    let elapsed = now.saturating_duration_since(t0).as_secs_f64().max(0.05);
                    let speed_bps = (done.saturating_sub(base_off) as f64 / elapsed) as u64;
                    emit_event_json(
                        &event_cb,
                        &serde_json::json!({
                            "type": "file_progress",
                            "direction": "upload",
                            "name": display_name,
                            "remote_path": rpath,
                            "local_path": lpath,
                            "done_bytes": done,
                            "total_bytes": total,
                            "speed_bps": speed_bps,
                            "resumed_from": base_off,
                            "state": "running",
                        }),
                    );
                }
            },
        )
        .await
        {
            Ok(r) => r,
            Err(e) => {
                if !e.to_string().contains(qlink_tools::file_transfer::TRANSFER_PAUSED_ERR)
                    && (conn.close_reason().is_some() || is_transport_error(&e))
                {
                    invalidate_file_cache_if_matches(client, &conn).await;
                }
                return Err(e);
            }
        };
        Ok::<u64, anyhow::Error>(report.total_size)
    });

    match res {
        Ok(total) => {
            emit_event_json(
                &event_cb,
                &serde_json::json!({
                    "type": "file_progress",
                    "direction": "upload",
                    "name": display_name,
                    "remote_path": rpath,
                    "local_path": lpath,
                    "done_bytes": total,
                    "total_bytes": total,
                    "speed_bps": 0,
                    "resumed_from": initial_offset.unwrap_or(0),
                    "state": "done",
                }),
            );
            qlink_media::diagnostics::dev_telemetry().emit(
                "INFO", "CONNECTED", "feature.file", "file_upload", "ok",
                t0.elapsed().as_millis() as u64, "", "",
                &serde_json::json!({ "bytes": total }).to_string(),
            );
            total as i64
        }
        Err(e) => {
            let msg = e.to_string();
            if msg.contains(qlink_tools::file_transfer::TRANSFER_PAUSED_ERR) {
                emit_event_json(
                    &event_cb,
                    &serde_json::json!({
                        "type": "file_progress",
                        "direction": "upload",
                        "name": display_name,
                        "remote_path": rpath,
                        "local_path": lpath,
                        "done_bytes": last_done_bytes,
                        "total_bytes": last_total_bytes,
                        "speed_bps": 0,
                        "resumed_from": initial_offset.unwrap_or(0),
                        "state": "paused",
                    }),
                );
                write_c_buf(err_buf, err_cap, "PAUSED");
                return -2;
            }
            emit_event_json(
                &event_cb,
                &serde_json::json!({
                    "type": "file_progress",
                    "direction": "upload",
                    "name": display_name,
                    "remote_path": rpath,
                    "local_path": lpath,
                    "done_bytes": last_done_bytes,
                    "total_bytes": last_total_bytes,
                    "speed_bps": 0,
                    "resumed_from": initial_offset.unwrap_or(0),
                    "state": "error",
                    "error": msg,
                }),
            );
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
    if let Some(old) = client.active_pty.lock().unwrap().take() {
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
                            let _ = term.detach().await;
                            break;
                        }
                    }
                }
            }
        }
    });

    *client.active_pty.lock().unwrap() = Some(ActivePtySession { tx, task });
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
    if let Some(pty) = client.active_pty.lock().unwrap().as_ref() {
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
    if let Some(pty) = client.active_pty.lock().unwrap().as_ref() {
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
    if let Some(pty) = client.active_pty.lock().unwrap().take() {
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
            client.port_forwards.lock().unwrap().insert(bound_port, handle);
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
    if let Some(handle) = client.port_forwards.lock().unwrap().remove(&local_port) {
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
    for stale in client.file_cache.drain_all_sessions() {
        stale.session.conn.close(0u32.into(), b"client disconnect");
    }
}

/// Decoder output events: 1 native render callback, 2 merged output, 3 decoded without timing.
#[no_mangle]
pub unsafe extern "C" fn qlink_client_record_output(client: *mut QlinkClient, event: u32, age_ns: u64) {
    let Some(client) = client.as_ref() else { return; };
    let tracker = client.active.lock().ok().and_then(|g| {
        g.as_ref()?.live_latency.lock().ok()?.clone()
    });
    if let Some(tracker) = tracker {
        if let Ok(mut lt) = tracker.lock() {
            match event {
                1 => lt.record_displayed(Duration::from_nanos(age_ns)),
                2 => lt.record_merged_output(),
                3 => lt.record_decoded_output(),
                _ => {}
            }
        }
    }
}
/// Records decoder timing and surface submission timing when available.
#[no_mangle]
pub unsafe extern "C" fn qlink_client_record_decode_present(
    client: *mut QlinkClient,
    dec_ms: f32,
    submit_ms: f32,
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
            if submit_ms.is_finite() && submit_ms > 0.0 {
                lt.record_present_ms(submit_ms.clamp(0.05, 500.0), None);
            }
        }
    }
}

#[no_mangle]
pub unsafe extern "C" fn qlink_client_record_local_drop(client: *mut QlinkClient, count: u32) {
    if client.is_null() {
        return;
    }
    let c = &*client;
    let drops_arc = c.active.lock().ok().and_then(|g| {
        g.as_ref()
            .and_then(|a| a.live_local_drops.lock().ok().and_then(|d| d.clone()))
    });
    if let Some(counter) = drops_arc {
        counter.fetch_add(count.max(1), std::sync::atomic::Ordering::Relaxed);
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
    qlink_client_disable_file_host(client);
    qlink_client_disconnect(client);
    let boxed = Box::from_raw(client);
    // Non-blocking shutdown: safe from Android/iOS UI threads and nested runtimes alike!
    boxed.rt.shutdown_background();
}

static PROXY_ENV_LOCK: Mutex<()> = Mutex::new(());

fn write_c_json_checked(out_buf: *mut c_char, out_cap: usize, json: &str) -> i32 {
    if out_buf.is_null() || out_cap == 0 {
        return -1;
    }
    let bytes = json.as_bytes();
    if bytes.len() + 1 > out_cap {
        return -3;
    }
    unsafe {
        std::ptr::copy_nonoverlapping(bytes.as_ptr(), out_buf as *mut u8, bytes.len());
        *out_buf.add(bytes.len()) = 0;
    }
    bytes.len() as i32
}

/// Runs standalone P2P & NAT connectivity diagnostics (`qlink_net::diag::run_network_diagnostics`)
/// and writes the serialized `NetworkDiagReport` JSON into `out_buf`.
/// Returns byte length (>= 0) on success, or negative error code.
#[no_mangle]
pub unsafe extern "C" fn qlink_net_run_diagnostics(
    hub_ws_url: *const c_char,
    stun_addr_opt: *const c_char,
    out_buf: *mut c_char,
    out_cap: usize,
) -> i32 {
    if out_buf.is_null() || out_cap == 0 {
        return -1;
    }
    let hub_spec = read_c_str(hub_ws_url)
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());
    let stun_spec = read_c_str(stun_addr_opt)
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());

    let Ok(rt) = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
    else {
        write_c_buf(out_buf, out_cap, "failed to create diagnostics runtime");
        return -2;
    };

    let res = rt.block_on(async {
        let stun_override = if let Some(ref spec) = stun_spec {
            match spec.parse::<SocketAddr>() {
                Ok(sa) => Some(sa),
                Err(_) => qlink_net::connector::resolve_relay_addr(spec).await,
            }
        } else if let Some(ref hub) = hub_spec {
            let derived = qlink_net::diag::parse_telemetry_endpoint(hub).map(|(_, host, _, _)| {
                if host.contains(':') && !host.starts_with('[') {
                    format!("[{host}]:3478")
                } else {
                    format!("{host}:3478")
                }
            });
            match derived {
                Some(spec) => qlink_net::connector::resolve_relay_addr(&spec).await,
                None => None,
            }
        } else {
            None
        };
        qlink_net::diag::run_network_diagnostics(stun_override).await
    });
    rt.shutdown_background();

    match res {
        Ok(report) => match serde_json::to_string(&report) {
            Ok(json) => write_c_json_checked(out_buf, out_cap, &json),
            Err(e) => {
                write_c_buf(out_buf, out_cap, &e.to_string());
                -2
            }
        },
        Err(e) => {
            write_c_buf(out_buf, out_cap, &e.to_string());
            -2
        }
    }
}

#[derive(Default)]
struct LocalNicAccum {
    mac: Option<String>,
    ips: Vec<String>,
}

fn collect_local_macs_json() -> String {
    // 非 Apple/Linux 平台（如 Windows/Android）不填充该 map，屏蔽 unused_mut 警告
    #[cfg_attr(not(any(target_vendor = "apple", target_os = "linux")), allow(unused_mut))]
    let mut map: std::collections::BTreeMap<String, LocalNicAccum> =
        std::collections::BTreeMap::new();

    #[cfg(target_vendor = "apple")]
    {
        #[repr(C)]
        struct IfAddrs {
            ifa_next: *mut IfAddrs,
            ifa_name: *mut c_char,
            ifa_flags: u32,
            ifa_addr: *mut SockAddr,
            ifa_netmask: *mut SockAddr,
            ifa_dstaddr: *mut SockAddr,
            ifa_data: *mut c_void,
        }
        #[repr(C)]
        struct SockAddr {
            sa_len: u8,
            sa_family: u8,
            sa_data: [c_char; 14],
        }
        #[repr(C)]
        struct SockAddrDl {
            sdl_len: u8,
            sdl_family: u8,
            sdl_index: u16,
            sdl_type: u8,
            sdl_nlen: u8,
            sdl_alen: u8,
            sdl_slen: u8,
            sdl_data: [c_char; 12],
        }
        #[repr(C)]
        struct SockAddrIn {
            sin_len: u8,
            sin_family: u8,
            sin_port: u16,
            sin_addr: [u8; 4],
            sin_zero: [c_char; 8],
        }
        #[repr(C)]
        struct SockAddrIn6 {
            sin6_len: u8,
            sin6_family: u8,
            sin6_port: u16,
            sin6_flowinfo: u32,
            sin6_addr: [u8; 16],
            sin6_scope_id: u32,
        }
        extern "C" {
            fn getifaddrs(ifap: *mut *mut IfAddrs) -> i32;
            fn freeifaddrs(ifa: *mut IfAddrs);
        }
        const AF_INET: u8 = 2;
        const AF_INET6: u8 = 30;
        const AF_LINK: u8 = 18;
        const IFF_LOOPBACK: u32 = 0x8;

        let mut head: *mut IfAddrs = std::ptr::null_mut();
        if unsafe { getifaddrs(&mut head) } == 0 && !head.is_null() {
            let mut cur = head;
            while !cur.is_null() {
                unsafe {
                    let ifa = &*cur;
                    if (ifa.ifa_flags & IFF_LOOPBACK) == 0
                        && !ifa.ifa_name.is_null()
                        && !ifa.ifa_addr.is_null()
                    {
                        if let Ok(name) = CStr::from_ptr(ifa.ifa_name).to_str() {
                            let name = name.trim().to_string();
                            if !name.is_empty() {
                                let sa = &*ifa.ifa_addr;
                                let entry = map.entry(name).or_default();
                                match sa.sa_family {
                                    AF_LINK if usize::from(sa.sa_len) >= std::mem::size_of::<SockAddrDl>() => {
                                        let sdl = &*(ifa.ifa_addr as *const SockAddrDl);
                                        let needed = 8usize + usize::from(sdl.sdl_nlen) + 6usize;
                                        if sdl.sdl_alen == 6 && usize::from(sdl.sdl_len) >= needed {
                                            let base = sdl.sdl_data.as_ptr() as *const u8;
                                            let mac = std::slice::from_raw_parts(
                                                base.add(usize::from(sdl.sdl_nlen)),
                                                6,
                                            );
                                            if mac.iter().any(|&b| b != 0) && entry.mac.is_none() {
                                                entry.mac = Some(format!(
                                                    "{:02X}:{:02X}:{:02X}:{:02X}:{:02X}:{:02X}",
                                                    mac[0], mac[1], mac[2], mac[3], mac[4], mac[5]
                                                ));
                                            }
                                        }
                                    }
                                    AF_INET if usize::from(sa.sa_len) >= std::mem::size_of::<SockAddrIn>() => {
                                        let sin = &*(ifa.ifa_addr as *const SockAddrIn);
                                        let ip = Ipv4Addr::from(sin.sin_addr);
                                        if !ip.is_loopback() && !ip.is_unspecified() {
                                            let s = ip.to_string();
                                            if !entry.ips.contains(&s) {
                                                entry.ips.push(s);
                                            }
                                        }
                                    }
                                    AF_INET6 if usize::from(sa.sa_len) >= std::mem::size_of::<SockAddrIn6>() => {
                                        let sin6 = &*(ifa.ifa_addr as *const SockAddrIn6);
                                        let ip = std::net::Ipv6Addr::from(sin6.sin6_addr);
                                        if !ip.is_loopback()
                                            && !ip.is_unspecified()
                                            && (ip.segments()[0] & 0xffc0) != 0xfe80
                                        {
                                            let s = ip.to_string();
                                            if !entry.ips.contains(&s) {
                                                entry.ips.push(s);
                                            }
                                        }
                                    }
                                    _ => {}
                                }
                            }
                        }
                    }
                    cur = ifa.ifa_next;
                }
            }
            unsafe { freeifaddrs(head) };
        }
    }

    #[cfg(target_os = "linux")]
    {
        if let Ok(rd) = std::fs::read_dir("/sys/class/net") {
            for ent in rd.flatten() {
                let name = ent.file_name().to_string_lossy().into_owned();
                if name == "lo" {
                    continue;
                }
                if let Ok(addr_raw) = std::fs::read_to_string(ent.path().join("address")) {
                    let mac = addr_raw.trim().to_ascii_uppercase();
                    if mac.len() == 17 && mac != "00:00:00:00:00:00" {
                        map.entry(name).or_default().mac = Some(mac);
                    }
                }
            }
        }
    }

    let mut list: Vec<serde_json::Value> = map
        .into_iter()
        .filter_map(|(name, acc)| {
            let mac = acc.mac?;
            let is_physical = qlink_net::nic::is_physical_interface(&name);
            let primary_ip = acc
                .ips
                .iter()
                .find(|ip| ip.parse::<Ipv4Addr>().is_ok())
                .cloned()
                .or_else(|| acc.ips.first().cloned())
                .unwrap_or_default();
            Some(serde_json::json!({
                "name": name,
                "mac": mac,
                "ip": primary_ip,
                "ips": acc.ips,
                "is_physical": is_physical,
            }))
        })
        .collect();

    list.sort_by(|a, b| {
        let ap = a["is_physical"].as_bool().unwrap_or(false);
        let bp = b["is_physical"].as_bool().unwrap_or(false);
        let a_has_ip = !a["ip"].as_str().unwrap_or("").is_empty();
        let b_has_ip = !b["ip"].as_str().unwrap_or("").is_empty();
        bp.cmp(&ap)
            .then_with(|| b_has_ip.cmp(&a_has_ip))
            .then_with(|| a["name"].as_str().cmp(&b["name"].as_str()))
    });

    serde_json::Value::Array(list).to_string()
}

/// Enumerates local network interfaces with MAC & IP addresses as a JSON array into `out_buf`.
/// Returns byte length (>= 0) on success, or negative error code.
#[no_mangle]
pub unsafe extern "C" fn qlink_net_get_local_macs(
    out_buf: *mut c_char,
    out_cap: usize,
) -> i32 {
    if out_buf.is_null() || out_cap == 0 {
        return -1;
    }
    let json = collect_local_macs_json();
    write_c_json_checked(out_buf, out_cap, &json)
}

/// Sends an IEEE 802.3 Wake-on-LAN Magic Packet (`qlink_advanced::wol::send_magic_packet`).
/// `broadcast_ip_opt` may be NULL/empty (defaults to `255.255.255.255:9`), an IP (defaults to port 9),
/// or an explicit `ip:port`. Returns 0 on success, or negative error code with message in `err_buf`.
#[no_mangle]
pub unsafe extern "C" fn qlink_net_send_wol(
    mac_utf8: *const c_char,
    broadcast_ip_opt: *const c_char,
    err_buf: *mut c_char,
    err_cap: usize,
) -> i32 {
    let Some(mac) = read_c_str(mac_utf8)
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
    else {
        write_c_buf(err_buf, err_cap, "missing mac address");
        return -1;
    };

    let broadcast_addr = if broadcast_ip_opt.is_null() {
        None
    } else {
        let raw_bytes = CStr::from_ptr(broadcast_ip_opt).to_bytes();
        if raw_bytes.is_empty() {
            None
        } else {
            let Ok(raw_str) = std::str::from_utf8(raw_bytes) else {
                write_c_buf(err_buf, err_cap, "invalid UTF-8 broadcast address");
                return -2;
            };
            let spec = raw_str.trim();
            if spec.is_empty() {
                None
            } else if let Ok(sa) = spec.parse::<SocketAddr>() {
                Some(sa)
            } else if let Ok(ip) = spec.parse::<IpAddr>() {
                Some(SocketAddr::new(ip, 9))
            } else {
                write_c_buf(err_buf, err_cap, "invalid broadcast address");
                return -2;
            }
        }
    };

    match qlink_advanced::wol::send_magic_packet(&mac, broadcast_addr) {
        Ok(_) => 0,
        Err(e) => {
            write_c_buf(err_buf, err_cap, &e.to_string());
            -3
        }
    }
}

/// Atomically sets or clears (NULL/empty) the process-wide `QLINK_PROXY_URL` environment variable
/// under a process-level mutex so concurrent signaling/diagnostics calls never race.
#[no_mangle]
pub unsafe extern "C" fn qlink_net_set_proxy_url(proxy_url_utf8: *const c_char) {
    let _guard = PROXY_ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    match read_c_str(proxy_url_utf8)
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
    {
        Some(url) => std::env::set_var("QLINK_PROXY_URL", url),
        None => std::env::remove_var("QLINK_PROXY_URL"),
    }
}

fn base64_encode_str(input: &[u8]) -> String {
    const TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(((input.len() + 2) / 3) * 4);
    for chunk in input.chunks(3) {
        let b0 = chunk[0];
        let b1 = if chunk.len() > 1 { chunk[1] } else { 0 };
        let b2 = if chunk.len() > 2 { chunk[2] } else { 0 };
        out.push(TABLE[(b0 >> 2) as usize] as char);
        out.push(TABLE[(((b0 & 0x03) << 4) | (b1 >> 4)) as usize] as char);
        if chunk.len() > 1 {
            out.push(TABLE[(((b1 & 0x0F) << 2) | (b2 >> 6)) as usize] as char);
        } else {
            out.push('=');
        }
        if chunk.len() > 2 {
            out.push(TABLE[(b2 & 0x3F) as usize] as char);
        } else {
            out.push('=');
        }
    }
    out
}

fn percent_decode_str(raw: &str) -> String {
    let bytes = raw.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' && i + 2 < bytes.len() {
            let hi = (bytes[i + 1] as char).to_digit(16);
            let lo = (bytes[i + 2] as char).to_digit(16);
            if let (Some(h), Some(l)) = (hi, lo) {
                out.push(((h << 4) | l) as u8);
                i += 3;
                continue;
            }
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8(out).unwrap_or_else(|_| raw.to_string())
}

#[derive(Debug, Clone)]
struct ProxyEndpointSpec {
    scheme: String,
    host: String,
    port: u16,
    auth: Option<(String, String)>,
}

fn parse_proxy_spec(raw: &str) -> Result<ProxyEndpointSpec, String> {
    if raw.chars().any(|c| c.is_control()) {
        return Err("代理地址包含非法控制字符".to_string());
    }
    let trimmed = raw.trim();
    let (scheme, rest) = trimmed
        .split_once("://")
        .ok_or_else(|| "代理地址缺少协议前缀（仅支持 http:// 或 socks5://）".to_string())?;
    let scheme_lc = scheme.to_ascii_lowercase();
    if scheme_lc != "http" && scheme_lc != "socks5" {
        return Err(format!("不支持的代理协议: {scheme_lc}"));
    }
    let authority = rest.split('/').next().unwrap_or(rest);
    let (auth, host_port) = match authority.rsplit_once('@') {
        Some((creds, hp)) => {
            let pair = match creds.split_once(':') {
                Some((u, p)) => (percent_decode_str(u), percent_decode_str(p)),
                None => (percent_decode_str(creds), String::new()),
            };
            if pair.0.chars().any(|c| c.is_control()) || pair.1.chars().any(|c| c.is_control()) {
                return Err("代理认证凭据包含非法控制字符".to_string());
            }
            (Some(pair), hp)
        }
        None => (None, authority),
    };
    let (host, port_s) = if let Some(stripped) = host_port.strip_prefix('[') {
        let (v6, after) = stripped
            .split_once(']')
            .ok_or_else(|| "IPv6 代理地址格式无效".to_string())?;
        let p = after
            .strip_prefix(':')
            .ok_or_else(|| "代理地址缺少端口号".to_string())?;
        (v6.to_string(), p)
    } else {
        let (h, p) = host_port
            .rsplit_once(':')
            .ok_or_else(|| "代理地址缺少端口号".to_string())?;
        (h.to_string(), p)
    };
    let port: u16 = port_s
        .parse()
        .ok()
        .filter(|&p| p > 0)
        .ok_or_else(|| "代理端口号无效".to_string())?;
    if host.is_empty() || host.chars().any(|c| c.is_control() || c.is_whitespace()) {
        return Err("代理主机名无效".to_string());
    }
    Ok(ProxyEndpointSpec {
        scheme: scheme_lc,
        host,
        port,
        auth,
    })
}

fn parse_target_ws_host_port(raw_target: &str) -> Option<(String, u16)> {
    if raw_target.chars().any(|c| c.is_control()) {
        return None;
    }
    let trimmed = raw_target.trim();
    if trimmed.is_empty() {
        return None;
    }
    let (default_port, rest) = if let Some((scheme, after)) = trimmed.split_once("://") {
        if scheme.chars().any(|c| c.is_control() || c.is_whitespace()) {
            return None;
        }
        let dp = if scheme.eq_ignore_ascii_case("wss") || scheme.eq_ignore_ascii_case("https") {
            443
        } else {
            80
        };
        (dp, after)
    } else {
        (443, trimmed)
    };
    let authority = rest.split(['/', '?']).next()?;
    let authority = authority.rsplit_once('@').map(|(_, hp)| hp).unwrap_or(authority);
    if authority.is_empty() {
        return None;
    }
    let (host, port) = if let Some(stripped) = authority.strip_prefix('[') {
        let (v6, after) = stripped.split_once(']')?;
        let port = if after.is_empty() {
            default_port
        } else if let Some(p_str) = after.strip_prefix(':') {
            p_str.parse::<u16>().ok().filter(|&p| p > 0)?
        } else {
            return None;
        };
        (v6.to_string(), port)
    } else {
        match authority.rsplit_once(':') {
            Some((h, p)) if !h.is_empty() => {
                let port = p.parse::<u16>().ok().filter(|&v| v > 0)?;
                (h.to_string(), port)
            }
            Some(_) => return None,
            None => (authority.to_string(), default_port),
        }
    };
    if host.is_empty()
        || host
            .chars()
            .any(|c| c.is_control() || c.is_whitespace() || matches!(c, '\\' | '@'))
    {
        return None;
    }
    Some((host, port))
}

async fn test_proxy_handshake(
    proxy: &ProxyEndpointSpec,
    target: Option<&(String, u16)>,
) -> Result<(u64, String), String> {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    let started = Instant::now();
    let proxy_addr = if proxy.host.contains(':') {
        format!("[{}]:{}", proxy.host, proxy.port)
    } else {
        format!("{}:{}", proxy.host, proxy.port)
    };

    let mut tcp = tokio::net::TcpStream::connect((proxy.host.as_str(), proxy.port))
        .await
        .map_err(|e| format!("无法连接代理 {proxy_addr}: {e}"))?;
    let _ = tcp.set_nodelay(true);

    if proxy.scheme == "http" {
        if let Some((thost, tport)) = target {
            let target_authority = if thost.contains(':') {
                format!("[{thost}]:{tport}")
            } else {
                format!("{thost}:{tport}")
            };
            let auth_hdr = if let Some((ref u, ref p)) = proxy.auth {
                let b64 = base64_encode_str(format!("{u}:{p}").as_bytes());
                format!("Proxy-Authorization: Basic {b64}\r\n")
            } else {
                String::new()
            };
            let req = format!(
                "CONNECT {target_authority} HTTP/1.1\r\nHost: {target_authority}\r\n{auth_hdr}Proxy-Connection: Keep-Alive\r\n\r\n"
            );
            tcp.write_all(req.as_bytes())
                .await
                .map_err(|e| format!("HTTP CONNECT 发送失败: {e}"))?;
            let mut buf = Vec::with_capacity(512);
            let mut byte = [0u8; 1];
            while buf.len() < 8192 {
                tcp.read_exact(&mut byte)
                    .await
                    .map_err(|e| format!("HTTP CONNECT 响应超时或断开: {e}"))?;
                buf.push(byte[0]);
                if buf.ends_with(b"\r\n\r\n") {
                    break;
                }
            }
            let head = String::from_utf8_lossy(&buf);
            let first_line = head.lines().next().unwrap_or("");
            let status_ok = first_line.starts_with("HTTP/1.")
                && first_line.split_whitespace().nth(1) == Some("200");
            if !status_ok {
                return Err(format!("HTTP 代理 CONNECT 被拒绝: {first_line}"));
            }
            let rtt = started.elapsed().as_millis() as u64;
            return Ok((
                rtt,
                format!("HTTP CONNECT {proxy_addr} -> {target_authority} 握手成功 ({rtt} ms)"),
            ));
        }
        let rtt = started.elapsed().as_millis() as u64;
        return Ok((rtt, format!("HTTP 代理 {proxy_addr} TCP 连通正常 ({rtt} ms)")));
    }

    // RFC 1928 SOCKS5 greeting + optional auth + optional CONNECT
    let use_auth = proxy
        .auth
        .as_ref()
        .is_some_and(|(u, _)| !u.is_empty() && u.len() <= 255);
    if use_auth {
        tcp.write_all(&[0x05, 0x02, 0x00, 0x02])
            .await
            .map_err(|e| format!("SOCKS5 握手发送失败: {e}"))?;
    } else {
        tcp.write_all(&[0x05, 0x01, 0x00])
            .await
            .map_err(|e| format!("SOCKS5 握手发送失败: {e}"))?;
    }
    let mut method_resp = [0u8; 2];
    tcp.read_exact(&mut method_resp)
        .await
        .map_err(|e| format!("SOCKS5 握手响应超时或非 SOCKS5 端口: {e}"))?;
    if method_resp[0] != 0x05 {
        return Err("SOCKS5 协议版本无效".into());
    }
    if method_resp[1] == 0x02 {
        let (u, p) = proxy
            .auth
            .as_ref()
            .ok_or_else(|| "SOCKS5 代理需要用户名与密码认证".to_string())?;
        if u.len() > 255 || p.len() > 255 {
            return Err("SOCKS5 认证凭据过长".into());
        }
        let mut auth_pkt = Vec::with_capacity(3 + u.len() + p.len());
        auth_pkt.push(0x01);
        auth_pkt.push(u.len() as u8);
        auth_pkt.extend_from_slice(u.as_bytes());
        auth_pkt.push(p.len() as u8);
        auth_pkt.extend_from_slice(p.as_bytes());
        tcp.write_all(&auth_pkt)
            .await
            .map_err(|e| format!("SOCKS5 认证发送失败: {e}"))?;
        let mut auth_resp = [0u8; 2];
        tcp.read_exact(&mut auth_resp)
            .await
            .map_err(|e| format!("SOCKS5 认证响应失败: {e}"))?;
        if auth_resp[1] != 0x00 {
            return Err("SOCKS5 用户名或密码认证失败".into());
        }
    } else if method_resp[1] != 0x00 {
        return Err("SOCKS5 代理拒绝认证方式".into());
    }

    if let Some((thost, tport)) = target {
        let hb = thost.as_bytes();
        if hb.len() > 255 {
            return Err("目标主机名过长".into());
        }
        let mut cmd = Vec::with_capacity(7 + hb.len());
        cmd.extend_from_slice(&[0x05, 0x01, 0x00, 0x03, hb.len() as u8]);
        cmd.extend_from_slice(hb);
        cmd.extend_from_slice(&tport.to_be_bytes());
        tcp.write_all(&cmd)
            .await
            .map_err(|e| format!("SOCKS5 CONNECT 发送失败: {e}"))?;
        let mut hdr = [0u8; 4];
        tcp.read_exact(&mut hdr)
            .await
            .map_err(|e| format!("SOCKS5 CONNECT 响应失败: {e}"))?;
        if hdr[1] != 0x00 {
            return Err(format!("SOCKS5 CONNECT 失败 (code={})", hdr[1]));
        }
        match hdr[3] {
            0x01 => {
                let mut skip = [0u8; 6];
                let _ = tcp.read_exact(&mut skip).await;
            }
            0x03 => {
                let mut dlen = [0u8; 1];
                if tcp.read_exact(&mut dlen).await.is_ok() {
                    let mut skip = vec![0u8; dlen[0] as usize + 2];
                    let _ = tcp.read_exact(&mut skip).await;
                }
            }
            0x04 => {
                let mut skip = [0u8; 18];
                let _ = tcp.read_exact(&mut skip).await;
            }
            _ => return Err("未知 SOCKS5 ATYP".into()),
        }
        let rtt = started.elapsed().as_millis() as u64;
        return Ok((
            rtt,
            format!("SOCKS5 {proxy_addr} -> {thost}:{tport} 握手成功 ({rtt} ms)"),
        ));
    }

    let rtt = started.elapsed().as_millis() as u64;
    Ok((rtt, format!("SOCKS5 代理 {proxy_addr} 握手成功 ({rtt} ms)")))
}

/// Tests HTTP CONNECT or SOCKS5 proxy handshake latency and reachability to `target_ws_url_utf8`.
/// Writes JSON `{"ok":bool,"latency_ms":u64,"scheme":"...","proxy":"...","target":"...","detail":"..."}`
/// into `out_buf`. Returns byte length (>= 0) on JSON output, or negative error code.
#[no_mangle]
pub unsafe extern "C" fn qlink_net_test_proxy(
    proxy_url_utf8: *const c_char,
    target_ws_url_utf8: *const c_char,
    out_buf: *mut c_char,
    out_cap: usize,
) -> i32 {
    if out_buf.is_null() || out_cap == 0 {
        return -1;
    }
    let Some(proxy_raw) = read_c_str(proxy_url_utf8)
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
    else {
        let json = serde_json::json!({
            "ok": false,
            "latency_ms": 0,
            "scheme": "",
            "proxy": "",
            "target": "",
            "detail": "请输入代理地址",
        })
        .to_string();
        let rc = write_c_json_checked(out_buf, out_cap, &json);
        return if rc < 0 { rc } else { -2 };
    };

    let proxy = match parse_proxy_spec(&proxy_raw) {
        Ok(p) => p,
        Err(msg) => {
            let json = serde_json::json!({
                "ok": false,
                "latency_ms": 0,
                "scheme": "",
                "proxy": proxy_raw,
                "target": "",
                "detail": msg,
            })
            .to_string();
            let rc = write_c_json_checked(out_buf, out_cap, &json);
            return if rc < 0 { rc } else { -2 };
        }
    };

    let proxy_str = format!("{}:{}", proxy.host, proxy.port);
    let target = if target_ws_url_utf8.is_null() {
        None
    } else {
        let raw_bytes = CStr::from_ptr(target_ws_url_utf8).to_bytes();
        if raw_bytes.is_empty() {
            None
        } else {
            let Ok(raw_target) = std::str::from_utf8(raw_bytes) else {
                let json = serde_json::json!({
                    "ok": false,
                    "latency_ms": 0,
                    "scheme": proxy.scheme,
                    "proxy": proxy_str,
                    "target": "",
                    "detail": "目标地址 UTF-8 编码无效",
                })
                .to_string();
                let rc = write_c_json_checked(out_buf, out_cap, &json);
                return if rc < 0 { rc } else { -2 };
            };
            if raw_target.trim().is_empty() {
                None
            } else {
                match parse_target_ws_host_port(raw_target) {
                    Some(parsed) => Some(parsed),
                    None => {
                        let json = serde_json::json!({
                            "ok": false,
                            "latency_ms": 0,
                            "scheme": proxy.scheme,
                            "proxy": proxy_str,
                            "target": "",
                            "detail": "目标地址无效或包含非法控制字符",
                        })
                        .to_string();
                        let rc = write_c_json_checked(out_buf, out_cap, &json);
                        return if rc < 0 { rc } else { -2 };
                    }
                }
            }
        }
    };
    let target_str = target
        .as_ref()
        .map(|(h, p)| format!("{h}:{p}"))
        .unwrap_or_default();

    let Ok(rt) = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
    else {
        return -2;
    };

    let outcome = rt.block_on(async {
        match tokio::time::timeout(
            Duration::from_secs(4),
            test_proxy_handshake(&proxy, target.as_ref()),
        )
        .await
        {
            Ok(res) => res,
            Err(_) => Err("代理握手超时 (4s)".to_string()),
        }
    });
    rt.shutdown_background();

    let payload = match outcome {
        Ok((latency_ms, detail)) => serde_json::json!({
            "ok": true,
            "latency_ms": latency_ms,
            "scheme": proxy.scheme,
            "proxy": proxy_str,
            "target": target_str,
            "detail": detail,
        }),
        Err(detail) => serde_json::json!({
            "ok": false,
            "latency_ms": 0,
            "scheme": proxy.scheme,
            "proxy": proxy_str,
            "target": target_str,
            "detail": detail,
        }),
    };
    write_c_json_checked(out_buf, out_cap, &payload.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn paste_preserves_utf8_and_crlf_across_input_frames() {
        let (tx, mut rx) = mpsc::channel(64);
        let text = format!("{}\r\n{}😀{}", "x".repeat(4095), "中".repeat(1364), "好".repeat(7000));
        assert!(queue_text(&tx, &text));
        let mut result = String::new();
        while let Ok(cmd) = rx.try_recv() {
            let OutboundCmd::Input(InputEvent { event: Some(InputKind::TextInput(chunk)) }) = cmd
            else { panic!("expected text") };
            assert!(chunk.content.len() <= 4096);
            assert!(!chunk.content.ends_with('\r'));
            result.push_str(&chunk.content);
        }
        assert_eq!(result, text);
    }

    #[test]
    fn paste_rejects_busy_or_oversize_without_a_partial_prefix() {
        let (tx, mut rx) = mpsc::channel(2);
        assert!(!queue_text(&tx, &"a".repeat(8193)));
        assert!(!queue_text(&tx, &"a".repeat(TEXT_INPUT_LIMIT + 1)));
        assert!(!queue_text(&tx, ""));
        assert!(rx.try_recv().is_err());
        assert!(queue_text(&tx, "ok"));
    }

    #[test]
    fn positioned_click_supersedes_only_motion_from_before_its_anchor() {
        let motion = MotionCoalescer::default();
        let (tx, mut rx) = mpsc::channel(2);
        motion.set_mouse_abs(0.1, 0.2);
        motion.queue_positioned_button(&tx, 0.4, 0.5, 1, true);
        assert_eq!(motion.drain_mouse().0, None);
        motion.set_mouse_abs(0.6, 0.7);
        assert_eq!(motion.drain_mouse().0, Some((0.6, 0.7)));
        motion.queue_positioned_button(&tx, 0.6, 0.7, 1, false);
        for expected in [true, false] {
            let OutboundCmd::MouseButtonAt { pressed, .. } = rx.try_recv().unwrap() else {
                panic!("button order changed");
            };
            assert_eq!(pressed, expected);
        }
    }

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
        let exp_flags_start = qlink_proto::exp_flags::ExpFlagTriggerSnapshot::capture();
        qlink_proto::exp_flags::record_exp_flag_trigger(
            qlink_proto::exp_flags::ExpFlag::OutputDeadline,
        );
        let rep = summarize_autotest_stage("S3_hd", "HD 8M", &samples, serde_json::json!({}), exp_flags_start);
        assert_eq!(rep["passed"], serde_json::json!(true));
        assert_eq!(rep["samples"], serde_json::json!(2));
        assert_eq!(rep["fec_unrec_sum"], serde_json::json!(1));
        assert_eq!(rep["kbps_max"], serde_json::json!(9200.0));
        assert_eq!(rep["codecs"], serde_json::json!(["HEVC"]));
        assert!(rep["exp_flag_triggers"]["QLINK_OUTPUT_DEADLINE"].as_u64().unwrap_or(0) >= 1);
    }

    #[test]
    fn sign_bind_pop_verifies_with_hub_sec03_validator() {
        let client = unsafe { qlink_client_create(std::ptr::null()) };
        assert!(!client.is_null());
        let mut id_buf = [0 as c_char; 64];
        let id_len = unsafe { qlink_client_device_id(client, id_buf.as_mut_ptr(), id_buf.len()) };
        assert!(id_len > 0);
        let dev_id = unsafe { CStr::from_ptr(id_buf.as_ptr()) }.to_str().unwrap().to_string();

        let acc = std::ffi::CString::new("acc-test-123").unwrap();
        let mut pop_buf = [0 as c_char; 1024];
        let pop_len = unsafe {
            qlink_client_sign_bind_pop(client, acc.as_ptr(), pop_buf.as_mut_ptr(), pop_buf.len())
        };
        assert!(pop_len > 0);
        let pop_json = unsafe { CStr::from_ptr(pop_buf.as_ptr()) }.to_str().unwrap();
        let v: serde_json::Value = serde_json::from_str(pop_json).unwrap();
        let pk_hex = v["public_key_hex"].as_str().unwrap();
        let sig_hex = v["bind_signature_hex"].as_str().unwrap();
        let ts = v["bind_timestamp"].as_u64().unwrap();
        let decode_hex = |s: &str| -> Vec<u8> {
            (0..s.len())
                .step_by(2)
                .map(|i| u8::from_str_radix(&s[i..i + 2], 16).unwrap())
                .collect()
        };
        let pk = decode_hex(pk_hex);
        let sig = decode_hex(sig_hex);
        assert!(qlink_net::identity::verify_bind_device_pop(
            "acc-test-123",
            &dev_id,
            &pk,
            ts,
            &sig,
            ts
        ));
        unsafe { qlink_client_destroy(client) };
    }

    #[test]
    fn default_sender_name_matches_target_os() {
        let client = unsafe { qlink_client_create(std::ptr::null()) };
        assert!(!client.is_null());
        let expected = if cfg!(target_os = "ios") {
            "iPhone"
        } else if cfg!(target_os = "macos") {
            "Mac"
        } else {
            "Android"
        };
        let actual = unsafe { (&*client).sender_name.lock().unwrap().clone() };
        assert_eq!(actual, expected);
        unsafe { qlink_client_destroy(client) };
    }

    static ENV_TEST_MUTEX: Mutex<()> = Mutex::new(());

    #[test]
    fn set_proxy_url_serializes_and_clears_env() {
        let _env_guard = ENV_TEST_MUTEX.lock().unwrap();
        let url = CString::new("http://127.0.0.1:7890").unwrap();
        unsafe { qlink_net_set_proxy_url(url.as_ptr()) };
        assert_eq!(
            std::env::var("QLINK_PROXY_URL").ok().as_deref(),
            Some("http://127.0.0.1:7890")
        );

        let empty = CString::new("").unwrap();
        unsafe { qlink_net_set_proxy_url(empty.as_ptr()) };
        assert!(std::env::var("QLINK_PROXY_URL").is_err());

        unsafe { qlink_net_set_proxy_url(std::ptr::null()) };
        assert!(std::env::var("QLINK_PROXY_URL").is_err());
    }

    #[test]
    fn c_abi_net_boundary_truncation_null_utf8_and_concurrency_probes() {
        // 1. qlink_net_get_local_macs buffer/null boundaries
        unsafe {
            assert_eq!(qlink_net_get_local_macs(std::ptr::null_mut(), 0), -1);
            assert_eq!(qlink_net_get_local_macs(std::ptr::null_mut(), 1024), -1);
            let mut one = [0x5Au8 as c_char; 1];
            assert_eq!(qlink_net_get_local_macs(one.as_mut_ptr(), 0), -1);
            assert_eq!(one[0] as u8, 0x5A, "out_cap==0 must not write to out_buf");
            assert_eq!(qlink_net_get_local_macs(one.as_mut_ptr(), 1), -3);
            let mut tiny = [0 as c_char; 2];
            // Even empty JSON array "[]" needs 3 bytes including NUL
            let rc_tiny = qlink_net_get_local_macs(tiny.as_mut_ptr(), tiny.len());
            assert_eq!(rc_tiny, -3);
        }

        // 2. qlink_net_run_diagnostics null / zero / tiny capacity boundaries
        unsafe {
            assert_eq!(
                qlink_net_run_diagnostics(std::ptr::null(), std::ptr::null(), std::ptr::null_mut(), 0),
                -1
            );
            let mut tiny = [0 as c_char; 1];
            assert_eq!(
                qlink_net_run_diagnostics(std::ptr::null(), std::ptr::null(), tiny.as_mut_ptr(), 0),
                -1
            );
            let local_stun = CString::new("127.0.0.1:1").unwrap();
            assert_eq!(
                qlink_net_run_diagnostics(std::ptr::null(), local_stun.as_ptr(), tiny.as_mut_ptr(), 1),
                -3
            );
            let bad_utf8: [u8; 3] = [0xFF, 0xFE, 0x00];
            let mut diag_buf = [0 as c_char; 32 * 1024];
            let rc_diag = qlink_net_run_diagnostics(
                bad_utf8.as_ptr() as *const c_char,
                local_stun.as_ptr(),
                diag_buf.as_mut_ptr(),
                diag_buf.len(),
            );
            assert!(rc_diag > 0, "diagnostics with explicit local stun must succeed, got {rc_diag}");
            let diag_json: serde_json::Value = serde_json::from_str(
                CStr::from_ptr(diag_buf.as_ptr()).to_str().unwrap(),
            )
            .unwrap();
            assert!(diag_json["nat_type"].is_string());
            assert!(diag_json["p2p_verdict"].is_string());
        }

        // 3. qlink_net_send_wol null / invalid UTF-8 / truncation / invalid MAC & broadcast
        unsafe {
            let bad_utf8: [u8; 3] = [0xFF, 0xFE, 0x00];
            assert_eq!(
                qlink_net_send_wol(std::ptr::null(), std::ptr::null(), std::ptr::null_mut(), 0),
                -1
            );
            let mut cap1 = [0x7Fu8 as c_char; 1];
            assert_eq!(
                qlink_net_send_wol(bad_utf8.as_ptr() as *const c_char, std::ptr::null(), cap1.as_mut_ptr(), 1),
                -1
            );
            assert_eq!(cap1[0], 0, "cap==1 must write NUL terminator");

            let mac_ok = CString::new("AA:BB:CC:DD:EE:FF").unwrap();
            let bad_bcast = CString::new("not-an-ip-address").unwrap();
            let mut trunc_err = [0 as c_char; 8];
            assert_eq!(
                qlink_net_send_wol(mac_ok.as_ptr(), bad_bcast.as_ptr(), trunc_err.as_mut_ptr(), trunc_err.len()),
                -2
            );
            let err_str = CStr::from_ptr(trunc_err.as_ptr()).to_str().unwrap();
            assert!(err_str.len() <= 7);

            for bad_m in ["GG:HH:II:JJ:KK:LL", "AA:BB:CC", "AA:BB:CC:DD:EE:FF:00", ""] {
                let cm = CString::new(bad_m).unwrap();
                let mut ebuf = [0 as c_char; 128];
                assert!(
                    qlink_net_send_wol(cm.as_ptr(), std::ptr::null(), ebuf.as_mut_ptr(), ebuf.len()) < 0,
                    "invalid MAC {bad_m:?} must fail"
                );
            }
        }

        // 4. qlink_net_test_proxy boundary, scheme & ultra-long URL probes
        unsafe {
            assert_eq!(
                qlink_net_test_proxy(std::ptr::null(), std::ptr::null(), std::ptr::null_mut(), 0),
                -1
            );
            let mut tiny = [0 as c_char; 1];
            assert_eq!(
                qlink_net_test_proxy(std::ptr::null(), std::ptr::null(), tiny.as_mut_ptr(), 0),
                -1
            );
            assert_eq!(
                qlink_net_test_proxy(std::ptr::null(), std::ptr::null(), tiny.as_mut_ptr(), 1),
                -3
            );

            let mut out = [0 as c_char; 4096];
            let target = CString::new("wss://hub.example.com/ws").unwrap();
            let bad_urls = [
                "socks4://127.0.0.1:1080",
                "https://127.0.0.1:443",
                "http://127.0.0.1",
                "http://127.0.0.1:0",
                "http://127.0.0.1:70000",
                "http://[::1",
                "socks5://:1080",
                "   ",
            ];
            for u in bad_urls {
                let cu = CString::new(u).unwrap();
                let rc = qlink_net_test_proxy(cu.as_ptr(), target.as_ptr(), out.as_mut_ptr(), out.len());
                assert!(rc < 0, "invalid proxy URL {u:?} must return negative code, got {rc}");
            }

            // Ultra-long invalid URL into small buffer must return -3 without panic/overflow
            let huge = CString::new(format!("ftp://{}:21", "a".repeat(16384))).unwrap();
            let mut small = [0 as c_char; 64];
            assert_eq!(
                qlink_net_test_proxy(huge.as_ptr(), target.as_ptr(), small.as_mut_ptr(), small.len()),
                -3
            );
        }

        // 5. Concurrent PROXY_ENV_LOCK stress across 8 writer threads and 4 reader threads
        {
            let _env_guard = ENV_TEST_MUTEX.lock().unwrap();
            let mut writers = Vec::new();
            for tid in 0..8usize {
                writers.push(std::thread::spawn(move || {
                    let bad_utf8: [u8; 3] = [0xFF, 0xFE, 0x00];
                    for i in 0..150usize {
                        unsafe {
                            match (tid + i) % 4 {
                                0 => {
                                    let u = CString::new(format!("http://127.0.0.1:{}", 7000 + (i % 100))).unwrap();
                                    qlink_net_set_proxy_url(u.as_ptr());
                                }
                                1 => {
                                    let u = CString::new(format!("socks5://127.0.0.1:{}", 1080 + (i % 50))).unwrap();
                                    qlink_net_set_proxy_url(u.as_ptr());
                                }
                                2 => qlink_net_set_proxy_url(std::ptr::null()),
                                _ => qlink_net_set_proxy_url(bad_utf8.as_ptr() as *const c_char),
                            }
                        }
                    }
                }));
            }
            for _ in 0..4usize {
                writers.push(std::thread::spawn(|| {
                    for _ in 0..150usize {
                        let _ = std::env::var("QLINK_PROXY_URL");
                    }
                }));
            }
            for h in writers {
                h.join().unwrap();
            }
            unsafe { qlink_net_set_proxy_url(std::ptr::null()) };
        }
    }

    #[test]
    fn send_wol_rejects_non_utf8_broadcast_address() {
        unsafe {
            let mac_ok = CString::new("AA:BB:CC:DD:EE:FF").unwrap();
            let bad_utf8: [u8; 3] = [0xFF, 0xFE, 0x00];
            let mut ebuf = [0 as c_char; 128];
            let rc = qlink_net_send_wol(
                mac_ok.as_ptr(),
                bad_utf8.as_ptr() as *const c_char,
                ebuf.as_mut_ptr(),
                ebuf.len(),
            );
            let msg = CStr::from_ptr(ebuf.as_ptr()).to_string_lossy().into_owned();
            assert_eq!(
                rc, -2,
                "invalid UTF-8 broadcast_ip_opt must return -2 invalid broadcast address rather than falling back to 255.255.255.255:9 (got rc={rc}, msg={msg:?})"
            );
        }
    }

    #[test]
    fn test_proxy_rejects_crlf_injection_in_target_url() {
        use std::io::{Read, Write};
        use std::net::TcpListener;

        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let (tx_req, rx_req) = std::sync::mpsc::channel::<String>();
        let srv = std::thread::spawn(move || {
            if let Ok((mut s, _)) = listener.accept() {
                let mut buf = [0u8; 1024];
                let n = s.read(&mut buf).unwrap_or(0);
                let _ = tx_req.send(String::from_utf8_lossy(&buf[..n]).into_owned());
                let _ = s.write_all(b"HTTP/1.1 400 Bad Request\r\n\r\n");
            }
        });
        let proxy_u = CString::new(format!("http://127.0.0.1:{}", addr.port())).unwrap();
        let evil_target = CString::new("wss://hub.example.com\r\nX-Injected-Header: pwned/ws").unwrap();
        let mut out = [0 as c_char; 4096];
        unsafe {
            let _ = qlink_net_test_proxy(proxy_u.as_ptr(), evil_target.as_ptr(), out.as_mut_ptr(), out.len());
        }
        // Connect once to unblock accept() if test_proxy rejected before connecting
        let _ = std::net::TcpStream::connect(addr);
        srv.join().unwrap();
        let sent_req = rx_req.recv().unwrap_or_default();
        assert!(
            !sent_req.contains("X-Injected-Header:"),
            "CRLF injection allowed into HTTP CONNECT request: {sent_req:?}"
        );
    }

    #[test]
    fn get_local_macs_returns_valid_json_array() {
        let mut buf = [0 as c_char; 16 * 1024];
        let n = unsafe { qlink_net_get_local_macs(buf.as_mut_ptr(), buf.len()) };
        assert!(n >= 2, "expected JSON array byte length >= 2, got {n}");
        let json_str = unsafe { CStr::from_ptr(buf.as_ptr()) }.to_str().unwrap();
        let val: serde_json::Value = serde_json::from_str(json_str).unwrap();
        let arr = val.as_array().expect("must be JSON array");
        for item in arr {
            assert!(item["name"].is_string());
            assert!(item["mac"].is_string());
            assert!(item["is_physical"].is_boolean());
        }
    }

    #[test]
    fn send_wol_validates_and_dispatches_magic_packet() {
        let sock = std::net::UdpSocket::bind("127.0.0.1:0").unwrap();
        sock.set_read_timeout(Some(Duration::from_secs(2))).unwrap();
        let addr = sock.local_addr().unwrap();

        let mac = CString::new("AA:BB:CC:DD:EE:FF").unwrap();
        let bcast = CString::new(addr.to_string()).unwrap();
        let mut err = [0 as c_char; 256];
        let rc = unsafe {
            qlink_net_send_wol(mac.as_ptr(), bcast.as_ptr(), err.as_mut_ptr(), err.len())
        };
        assert_eq!(rc, 0);

        let mut pkt = [0u8; 256];
        let (n, _) = sock.recv_from(&mut pkt).unwrap();
        assert_eq!(n, 102);
        assert_eq!(&pkt[..6], &[0xFF; 6]);
        assert_eq!(&pkt[6..12], &[0xAA, 0xBB, 0xCC, 0xDD, 0xEE, 0xFF]);

        let bad_mac = CString::new("not-a-mac").unwrap();
        let bad_rc = unsafe {
            qlink_net_send_wol(bad_mac.as_ptr(), std::ptr::null(), err.as_mut_ptr(), err.len())
        };
        assert!(bad_rc < 0);
    }

    #[test]
    fn test_proxy_verifies_http_connect_and_socks5_handshakes() {
        use std::io::{Read, Write};
        use std::net::TcpListener;

        // 1. Mock HTTP CONNECT proxy
        let http_listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let http_addr = http_listener.local_addr().unwrap();
        let http_srv = std::thread::spawn(move || {
            if let Ok((mut stream, _)) = http_listener.accept() {
                let mut buf = [0u8; 512];
                let _ = stream.read(&mut buf);
                let _ = stream.write_all(b"HTTP/1.1 200 Connection Established\r\n\r\n");
            }
        });

        let http_proxy = CString::new(format!("http://127.0.0.1:{}", http_addr.port())).unwrap();
        let target_ws = CString::new("wss://hub.example.com/ws").unwrap();
        let mut out = [0 as c_char; 2048];
        let n_http = unsafe {
            qlink_net_test_proxy(
                http_proxy.as_ptr(),
                target_ws.as_ptr(),
                out.as_mut_ptr(),
                out.len(),
            )
        };
        assert!(n_http > 0);
        let v_http: serde_json::Value = serde_json::from_str(
            unsafe { CStr::from_ptr(out.as_ptr()) }.to_str().unwrap(),
        )
        .unwrap();
        assert_eq!(v_http["ok"], serde_json::json!(true));
        assert_eq!(v_http["scheme"], serde_json::json!("http"));
        http_srv.join().unwrap();

        // 2. Mock SOCKS5 proxy
        let socks_listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let socks_addr = socks_listener.local_addr().unwrap();
        let socks_srv = std::thread::spawn(move || {
            if let Ok((mut stream, _)) = socks_listener.accept() {
                let mut greet = [0u8; 4];
                let _ = stream.read(&mut greet);
                let _ = stream.write_all(&[0x05, 0x00]);
                let mut req = [0u8; 256];
                let _ = stream.read(&mut req);
                let _ = stream.write_all(&[0x05, 0x00, 0x00, 0x01, 127, 0, 0, 1, 0, 80]);
            }
        });

        let socks_proxy =
            CString::new(format!("socks5://127.0.0.1:{}", socks_addr.port())).unwrap();
        let n_socks = unsafe {
            qlink_net_test_proxy(
                socks_proxy.as_ptr(),
                target_ws.as_ptr(),
                out.as_mut_ptr(),
                out.len(),
            )
        };
        assert!(n_socks > 0);
        let v_socks: serde_json::Value = serde_json::from_str(
            unsafe { CStr::from_ptr(out.as_ptr()) }.to_str().unwrap(),
        )
        .unwrap();
        assert_eq!(v_socks["ok"], serde_json::json!(true));
        assert_eq!(v_socks["scheme"], serde_json::json!("socks5"));
        socks_srv.join().unwrap();

        // 3. Invalid proxy returns negative error code with structured JSON
        let bad_proxy = CString::new("ftp://invalid").unwrap();
        let bad_rc = unsafe {
            qlink_net_test_proxy(
                bad_proxy.as_ptr(),
                target_ws.as_ptr(),
                out.as_mut_ptr(),
                out.len(),
            )
        };
        assert!(bad_rc < 0);
    }

    #[test]
    fn r24_thermal_state_propagates_before_connect_and_across_reconnects() {
        let dir = std::env::temp_dir().join(format!(
            "qlink_thermal_test_{}",
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let path = CString::new(dir.to_string_lossy().as_ref()).unwrap();
        unsafe {
            let client = qlink_client_create(path.as_ptr());
            assert!(!client.is_null());

            // 1. Report thermal=2 BEFORE connect -> stored on client.thermal_level, DSP mode -> 1
            qlink_client_report_thermal_state(client, 2);
            assert_eq!((&*client).thermal_level.load(std::sync::atomic::Ordering::Acquire), 2);
            assert_eq!((&*client).audio_dsp_mode.load(std::sync::atomic::Ordering::Acquire), 1);

            // 2. Simulate session 1 connect binding thermal_level_handle
            let session1_thermal = Arc::new(std::sync::atomic::AtomicU32::new(0));
            session1_thermal.store(
                (&*client).thermal_level.load(std::sync::atomic::Ordering::Acquire),
                std::sync::atomic::Ordering::Release,
            );
            *(&*client).live_thermal.lock().unwrap() = Some(session1_thermal.clone());
            assert_eq!(session1_thermal.load(std::sync::atomic::Ordering::Acquire), 2);

            // 3. Live thermal transition -> 99 (must clamp to 3) propagates to active session
            qlink_client_report_thermal_state(client, 99);
            assert_eq!(session1_thermal.load(std::sync::atomic::Ordering::Acquire), 3);

            // 4. Simulate disconnect -> reconnect: session 2 inherits thermal=3 and receives live updates -> 0
            *(&*client).live_thermal.lock().unwrap() = None;
            let session2_thermal = Arc::new(std::sync::atomic::AtomicU32::new(0));
            session2_thermal.store(
                (&*client).thermal_level.load(std::sync::atomic::Ordering::Acquire),
                std::sync::atomic::Ordering::Release,
            );
            *(&*client).live_thermal.lock().unwrap() = Some(session2_thermal.clone());
            assert_eq!(session2_thermal.load(std::sync::atomic::Ordering::Acquire), 3);

            qlink_client_report_thermal_state(client, 0);
            assert_eq!(session2_thermal.load(std::sync::atomic::Ordering::Acquire), 0);
            assert_eq!((&*client).audio_dsp_mode.load(std::sync::atomic::Ordering::Acquire), 0);

            qlink_client_destroy(client);
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn bind_bulk_barrier_waits_past_initial_hs_and_handles_legacy_or_reject() {
        use qlink_proto::control::{HostStatus, NegotiatedCapabilities};

        let make_hs = |accepted: bool, msg: &str, caps_mask: u32, epoch: u64| HostStatus {
            auth_accepted: accepted,
            auth_message: msg.to_string(),
            capabilities: Some(NegotiatedCapabilities {
                granted_caps_mask: caps_mask,
                grant_epoch: epoch,
                ..Default::default()
            }),
            ..Default::default()
        };

        // 1. AuthChallenge flow: initial_hs ("ok", 0x0030, epoch=1) and any redundant same-epoch "ok"
        //    must NOT release prematurely; "bind_bulk_ok" (0x00f0, epoch=2) confirms.
        let mut barrier = BindBulkBarrierState::new(false, None);
        assert_eq!(
            barrier.on_host_status(&make_hs(true, "authenticated", 0, 0)),
            BindBulkBarrierDecision::Continue
        );
        assert_eq!(
            barrier.on_host_status(&make_hs(true, "ok", 0x0030, 1)),
            BindBulkBarrierDecision::Continue
        );
        assert!(barrier.seen_initial_hs);
        assert_eq!(barrier.initial_epoch, Some(1));
        assert_eq!(
            barrier.on_host_status(&make_hs(true, "ok", 0x0030, 1)),
            BindBulkBarrierDecision::Continue
        );
        assert_eq!(
            barrier.on_host_status(&make_hs(true, "bind_bulk_ok", 0x00f0, 2)),
            BindBulkBarrierDecision::Confirmed
        );

        // 2. Legacy Host (no "bind_bulk_ok") under AuthChallenge: same-epoch "ok" stays Continue,
        //    epoch increment (epoch=2) confirms.
        let mut legacy = BindBulkBarrierState::new(false, None);
        assert_eq!(
            legacy.on_host_status(&make_hs(true, "ok", 0x0030, 1)),
            BindBulkBarrierDecision::Continue
        );
        assert_eq!(
            legacy.on_host_status(&make_hs(true, "ok", 0x0030, 1)),
            BindBulkBarrierDecision::Continue
        );
        assert_eq!(
            legacy.on_host_status(&make_hs(true, "ok", 0x00f0, 2)),
            BindBulkBarrierDecision::Confirmed
        );

        // 3. Direct HostStatus flow (seen_initial_hs = true) ignores same-epoch "ok" and confirms on epoch=2.
        let mut direct = BindBulkBarrierState::new(true, Some(1));
        assert_eq!(
            direct.on_host_status(&make_hs(true, "ok", 0x0030, 1)),
            BindBulkBarrierDecision::Continue
        );
        assert_eq!(
            direct.on_host_status(&make_hs(true, "ok", 0x00f0, 2)),
            BindBulkBarrierDecision::Confirmed
        );

        // 4. Host rejection (!auth_accepted) immediately aborts regardless of seen_initial_hs.
        let mut reject_early = BindBulkBarrierState::new(false, None);
        assert_eq!(
            reject_early.on_host_status(&make_hs(false, "invalid_signature", 0, 0)),
            BindBulkBarrierDecision::Rejected("invalid_signature".to_string())
        );
    }

    #[test]
    fn stun_override_propagates_none_for_dual_stack_and_resolves_explicit_specs() {
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        rt.block_on(async {
            assert_eq!(resolve_viewer_stun_override(None).await, None);
            assert_eq!(resolve_viewer_stun_override(Some("")).await, None);
            assert_eq!(resolve_viewer_stun_override(Some("   ")).await, None);
            assert_eq!(
                resolve_viewer_stun_override(Some("127.0.0.1:3478")).await,
                Some("127.0.0.1:3478".parse().unwrap())
            );
            assert_eq!(
                resolve_viewer_stun_override(Some("[::1]:3478")).await,
                Some("[::1]:3478".parse().unwrap())
            );
            let opts = ViewerConnectOptions {
                hub_ws_url: "wss://hub.qlinkapp.top/ws".to_string(),
                stun_addr: resolve_viewer_stun_override(None).await,
                target_device_id: "QL-TEST".to_string(),
                force_relay: false,
                allow_cf_relay: false,
                p2p_grace: Duration::from_millis(4500),
            };
            assert!(
                opts.stun_addr.is_none(),
                "default mobile/macOS connect options must keep stun_addr = None so ViewerSession uses dual-stack derive_hub_stun_addrs"
            );
        });
    }

    #[test]
    fn dynamic_string_ffi_handles_over_600kib_json_without_truncation_and_utf8_safe_buf() {
        // 1. Verify >600 KiB directory JSON survives alloc_c_string -> CStr -> qlink_string_free intact
        let entries: Vec<serde_json::Value> = (0..6500)
            .map(|i| {
                serde_json::json!({
                    "name": format!("文档_报告_{i:05}_测试文件名.pdf"),
                    "is_dir": false,
                    "size": 1024 * (i as u64 + 1),
                    "modified_unix_s": 1_735_000_000u64,
                })
            })
            .collect();
        let big_json = serde_json::json!({
            "path": r"C:\Users\Alice\Documents",
            "entries": entries,
            "total_count": 6500,
            "next_cursor": 6500,
            "has_more": false,
            "skipped_count": 2,
            "error_kind": "",
        })
        .to_string();
        assert!(
            big_json.len() > 600 * 1024,
            "payload must exceed legacy 512 KiB buffer cap, got {} bytes",
            big_json.len()
        );

        unsafe {
            let ptr = alloc_c_string(&big_json);
            assert!(!ptr.is_null());
            let roundtrip = CStr::from_ptr(ptr).to_str().expect("valid UTF-8");
            assert_eq!(roundtrip.len(), big_json.len());
            let parsed: serde_json::Value = serde_json::from_str(roundtrip).expect("valid JSON");
            assert_eq!(parsed["entries"].as_array().unwrap().len(), 6500);
            assert_eq!(parsed["skipped_count"], 2);
            qlink_string_free(ptr);
            qlink_string_free(std::ptr::null_mut());

            // 2. Verify write_c_buf never cuts mid-UTF-8 multi-byte character
            let mut small = [0 as c_char; 8]; // max 7 bytes + NUL; "中文测试" is 12 bytes (3 bytes/char)
            let written = write_c_buf(small.as_mut_ptr(), small.len(), "中文测试");
            assert_eq!(written, 6, "must floor to 2 complete 3-byte Chinese chars");
            assert_eq!(CStr::from_ptr(small.as_ptr()).to_str().unwrap(), "中文");
        }
    }

    #[test]
    fn enable_file_host_validates_inputs_and_toggles_cleanly() {
        let uniq = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let root = std::env::temp_dir().join(format!("qlink-file-host-test-{uniq}"));
        let client = unsafe { qlink_client_create(std::ptr::null()) };
        assert!(!client.is_null());

        unsafe {
            let hub = CString::new("ws://127.0.0.1:1/ws").unwrap();
            let root_c = CString::new(root.to_string_lossy().as_ref()).unwrap();
            let empty = CString::new("").unwrap();

            assert_eq!(
                qlink_client_enable_file_host(std::ptr::null_mut(), hub.as_ptr(), root_c.as_ptr(), std::ptr::null()),
                -1
            );
            assert_eq!(
                qlink_client_enable_file_host(client, empty.as_ptr(), root_c.as_ptr(), std::ptr::null()),
                -2
            );
            assert_eq!(
                qlink_client_enable_file_host(client, hub.as_ptr(), empty.as_ptr(), std::ptr::null()),
                -3
            );
            assert_eq!(
                qlink_client_enable_file_host(client, hub.as_ptr(), root_c.as_ptr(), std::ptr::null()),
                0
            );
            assert!(root.is_dir(), "enable_file_host must create sandbox directory");
            // Calling again with identical parameters is idempotent
            assert_eq!(
                qlink_client_enable_file_host(client, hub.as_ptr(), root_c.as_ptr(), std::ptr::null()),
                0
            );

            qlink_client_disable_file_host(client);
            qlink_client_destroy(client);
        }
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn file_conn_p2p_grace_is_3000ms_and_singleflight_coalesces_same_target() {
        assert_eq!(FILE_CONN_P2P_GRACE, Duration::from_millis(3000));

        let rt = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(4)
            .enable_all()
            .build()
            .unwrap();
        rt.block_on(async {
            let pool: Arc<FileConnPool<Arc<usize>, Arc<usize>>> = Arc::new(FileConnPool::new());
            let dial_calls = Arc::new(std::sync::atomic::AtomicUsize::new(0));
            let dial_started = Arc::new(tokio::sync::Notify::new());
            let release_dial = Arc::new(tokio::sync::Notify::new());

            let mut handles = Vec::new();
            for _ in 0..8 {
                let pool = pool.clone();
                let dial_calls = dial_calls.clone();
                let dial_started = dial_started.clone();
                let release_dial = release_dial.clone();
                handles.push(tokio::spawn(async move {
                    pool.get_or_dial(
                        "QL-SAME-TARGET",
                        |cached| Some(cached.clone()),
                        |_| {},
                        || async move {
                            let id = dial_calls.fetch_add(1, std::sync::atomic::Ordering::SeqCst) + 1;
                            dial_started.notify_one();
                            release_dial.notified().await;
                            let conn = Arc::new(id);
                            Ok((conn.clone(), Some(conn)))
                        },
                    )
                    .await
                    .unwrap()
                }));
            }

            dial_started.notified().await;
            tokio::time::sleep(Duration::from_millis(30)).await;
            assert_eq!(
                dial_calls.load(std::sync::atomic::Ordering::SeqCst),
                1,
                "only one leader dial may run for concurrent same-target callers"
            );
            release_dial.notify_one();

            let mut results = Vec::new();
            for h in handles {
                results.push(h.await.unwrap());
            }
            assert_eq!(dial_calls.load(std::sync::atomic::Ordering::SeqCst), 1);
            assert_eq!(pool.in_flight_len(), 0);
            for conn in &results {
                assert!(Arc::ptr_eq(&results[0], conn));
                assert_eq!(**conn, 1);
            }

            // Subsequent call hits cache directly with zero extra dial.
            let cached = pool
                .get_or_dial(
                    "QL-SAME-TARGET",
                    |c| Some(c.clone()),
                    |_| {},
                    || async { panic!("cache hit must not dial") },
                )
                .await
                .unwrap();
            assert!(Arc::ptr_eq(&results[0], &cached));
        });
    }

    #[test]
    fn file_conn_pool_cleans_slot_after_error_and_cancellation() {
        let rt = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .build()
            .unwrap();
        rt.block_on(async {
            let pool: Arc<FileConnPool<Arc<usize>, Arc<usize>>> = Arc::new(FileConnPool::new());
            let dial_calls = Arc::new(std::sync::atomic::AtomicUsize::new(0));

            // 1. Leader returns Err -> slot cleaned, next request succeeds.
            let err = pool
                .get_or_dial(
                    "QL-RETRY",
                    |c| Some(c.clone()),
                    |_| {},
                    || async {
                        dial_calls.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                        anyhow::bail!("simulated dial failure")
                    },
                )
                .await
                .unwrap_err();
            assert!(err.to_string().contains("simulated dial failure"));
            assert_eq!(pool.in_flight_len(), 0);

            // 2. Leader future is cancelled while a waiter is attached -> Drop guard removes slot
            //    and wakes the waiter without hanging; subsequent caller dials cleanly.
            let leader_entered = Arc::new(tokio::sync::Notify::new());
            let leader_entered_c = leader_entered.clone();
            let pool_leader = pool.clone();
            let dial_calls_c = dial_calls.clone();
            let leader_task = tokio::spawn(async move {
                pool_leader
                    .get_or_dial(
                        "QL-RETRY",
                        |c| Some(c.clone()),
                        |_| {},
                        || async move {
                            dial_calls_c.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                            leader_entered_c.notify_one();
                            std::future::pending::<anyhow::Result<(Arc<usize>, Option<Arc<usize>>)>>().await
                        },
                    )
                    .await
            });
            leader_entered.notified().await;

            let pool_waiter = pool.clone();
            let waiter_task = tokio::spawn(async move {
                pool_waiter
                    .get_or_dial(
                        "QL-RETRY",
                        |c| Some(c.clone()),
                        |_| {},
                        || async { panic!("waiter must not start second dial") },
                    )
                    .await
            });
            tokio::time::sleep(Duration::from_millis(20)).await;
            assert_eq!(pool.in_flight_len(), 1);

            // Cancel leader!
            leader_task.abort();
            let _ = leader_task.await;

            let waiter_res = tokio::time::timeout(Duration::from_secs(2), waiter_task)
                .await
                .expect("waiter must wake promptly when leader is cancelled")
                .unwrap();
            assert!(waiter_res.is_err());
            assert_eq!(
                pool.in_flight_len(),
                0,
                "RAII Drop guard must clean up in_flight slot after leader cancellation"
            );

            // Next request cleanly dials and caches.
            let ok_conn = pool
                .get_or_dial(
                    "QL-RETRY",
                    |c| Some(c.clone()),
                    |_| {},
                    || async {
                        let n = dial_calls.fetch_add(1, std::sync::atomic::Ordering::SeqCst) + 1;
                        let c = Arc::new(n);
                        Ok((c.clone(), Some(c)))
                    },
                )
                .await
                .unwrap();
            assert_eq!(*ok_conn, 3);
            assert_eq!(pool.in_flight_len(), 0);
        });
    }

    #[test]
    fn file_conn_pool_dials_distinct_targets_in_parallel() {
        let rt = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .build()
            .unwrap();
        rt.block_on(async {
            let pool: Arc<FileConnPool<Arc<String>, Arc<String>>> = Arc::new(FileConnPool::new());
            // A 2-party barrier inside the dial closures can ONLY complete if both targets
            // enter `dial()` concurrently without blocking on a shared mutex.
            let barrier = Arc::new(tokio::sync::Barrier::new(2));

            let p1 = pool.clone();
            let b1 = barrier.clone();
            let t1 = tokio::spawn(async move {
                p1.get_or_dial(
                    "QL-TARGET-A",
                    |c| Some(c.clone()),
                    |_| {},
                    || async move {
                        b1.wait().await;
                        let c = Arc::new("conn-A".to_string());
                        Ok((c.clone(), Some(c)))
                    },
                )
                .await
                .unwrap()
            });

            let p2 = pool.clone();
            let b2 = barrier.clone();
            let t2 = tokio::spawn(async move {
                p2.get_or_dial(
                    "QL-TARGET-B",
                    |c| Some(c.clone()),
                    |_| {},
                    || async move {
                        b2.wait().await;
                        let c = Arc::new("conn-B".to_string());
                        Ok((c.clone(), Some(c)))
                    },
                )
                .await
                .unwrap()
            });

            let (r1, r2) = tokio::time::timeout(Duration::from_secs(2), async {
                (t1.await.unwrap(), t2.await.unwrap())
            })
            .await
            .expect("distinct targets must dial concurrently without lock contention");

            assert_eq!(r1.as_str(), "conn-A");
            assert_eq!(r2.as_str(), "conn-B");
            assert_eq!(pool.in_flight_len(), 0);
        });
    }

    #[test]
    fn file_conn_pool_disconnect_during_dial_evicts_stale_session_and_does_not_cache() {
        let rt = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .build()
            .unwrap();
        rt.block_on(async {
            let pool: Arc<FileConnPool<Arc<String>, Arc<String>>> = Arc::new(FileConnPool::new());
            let dial_entered = Arc::new(tokio::sync::Notify::new());
            let release_dial = Arc::new(tokio::sync::Notify::new());
            let evicted = Arc::new(Mutex::new(Vec::<String>::new()));

            let key = file_conn_pool_key("QL-DISC", false);

            // Start leader dial and block it inside network I/O.
            let p_leader = pool.clone();
            let k_leader = key.clone();
            let entered_c = dial_entered.clone();
            let release_c = release_dial.clone();
            let evicted_c = evicted.clone();
            let leader = tokio::spawn(async move {
                p_leader
                    .get_or_dial(
                        &k_leader,
                        |c| Some(c.clone()),
                        |stale| {
                            evicted_c.lock().unwrap().push((*stale).clone());
                        },
                        || async move {
                            entered_c.notify_one();
                            release_c.notified().await;
                            let conn = Arc::new("zombie-conn".to_string());
                            Ok((conn.clone(), Some(conn)))
                        },
                    )
                    .await
            });
            dial_entered.notified().await;

            // Attach a concurrent waiter on the same key.
            let p_waiter = pool.clone();
            let k_waiter = key.clone();
            let waiter = tokio::spawn(async move {
                p_waiter
                    .get_or_dial(
                        &k_waiter,
                        |c| Some(c.clone()),
                        |_| {},
                        || async { panic!("waiter must not dial") },
                    )
                    .await
            });
            tokio::time::sleep(Duration::from_millis(20)).await;
            assert_eq!(pool.in_flight_len(), 1);

            // Disconnect while dial is in flight: bumps disconnect_gen and wakes waiter immediately.
            let drained = pool.drain_all_sessions();
            assert!(drained.is_empty());
            assert_eq!(pool.in_flight_len(), 0);

            let waiter_res = tokio::time::timeout(Duration::from_secs(2), waiter)
                .await
                .expect("waiter must wake immediately on disconnect")
                .unwrap();
            assert!(
                waiter_res
                    .unwrap_err()
                    .to_string()
                    .contains("client disconnected")
            );

            // Now let the stale leader dial finish: it MUST NOT cache `zombie-conn`,
            // MUST evict it via `on_evict`, and MUST return Err.
            release_dial.notify_one();
            let leader_res = leader.await.unwrap();
            assert!(
                leader_res
                    .unwrap_err()
                    .to_string()
                    .contains("client disconnected")
            );
            assert_eq!(pool.sessions_len(), 0);
            assert_eq!(pool.in_flight_len(), 0);
            assert_eq!(evicted.lock().unwrap().as_slice(), &["zombie-conn"]);
        });
    }

    #[test]
    fn file_conn_pool_isolates_force_relay_modes_for_same_target() {
        let rt = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .build()
            .unwrap();
        rt.block_on(async {
            let pool: Arc<FileConnPool<Arc<String>, Arc<String>>> = Arc::new(FileConnPool::new());
            let direct_key = file_conn_pool_key("QL-SAME", false);
            let relay_key = file_conn_pool_key("QL-SAME", true);
            assert_ne!(direct_key, relay_key);

            let barrier = Arc::new(tokio::sync::Barrier::new(2));
            let p1 = pool.clone();
            let k1 = direct_key.clone();
            let b1 = barrier.clone();
            let t_direct = tokio::spawn(async move {
                p1.get_or_dial(
                    &k1,
                    |c| Some(c.clone()),
                    |_| {},
                    || async move {
                        b1.wait().await;
                        let c = Arc::new("direct-session".to_string());
                        Ok((c.clone(), Some(c)))
                    },
                )
                .await
                .unwrap()
            });

            let p2 = pool.clone();
            let k2 = relay_key.clone();
            let b2 = barrier.clone();
            let t_relay = tokio::spawn(async move {
                p2.get_or_dial(
                    &k2,
                    |c| Some(c.clone()),
                    |_| {},
                    || async move {
                        b2.wait().await;
                        let c = Arc::new("relay-session".to_string());
                        Ok((c.clone(), Some(c)))
                    },
                )
                .await
                .unwrap()
            });

            let (c_direct, c_relay) = tokio::time::timeout(Duration::from_secs(2), async {
                (t_direct.await.unwrap(), t_relay.await.unwrap())
            })
            .await
            .expect("direct and force_relay dials for same target must not block each other");
            assert_eq!(c_direct.as_str(), "direct-session");
            assert_eq!(c_relay.as_str(), "relay-session");
            assert_eq!(pool.sessions_len(), 2);

            // Cache hits remain isolated per force_relay flag.
            let hit_direct = pool
                .get_or_dial(
                    &direct_key,
                    |c| Some(c.clone()),
                    |_| {},
                    || async { panic!("direct cache hit must not redial") },
                )
                .await
                .unwrap();
            let hit_relay = pool
                .get_or_dial(
                    &relay_key,
                    |c| Some(c.clone()),
                    |_| {},
                    || async { panic!("relay cache hit must not redial") },
                )
                .await
                .unwrap();
            assert_eq!(hit_direct.as_str(), "direct-session");
            assert_eq!(hit_relay.as_str(), "relay-session");

            // Invalidating direct session leaves relay session intact; invalidating relay cleans it too.
            let removed_direct = pool.invalidate_if(|s| s.as_str() == "direct-session");
            assert_eq!(removed_direct.len(), 1);
            assert_eq!(pool.sessions_len(), 1);
            let removed_relay = pool.invalidate_if(|s| s.as_str() == "relay-session");
            assert_eq!(removed_relay.len(), 1);
            assert_eq!(pool.sessions_len(), 0);
        });
    }

    #[test]
    fn client_create_defaults_allow_pure_relay_to_fail_closed() {
        let client = unsafe { qlink_client_create(std::ptr::null()) };
        assert!(!client.is_null());
        unsafe {
            assert!(
                !(*client)
                    .allow_pure_relay
                    .load(std::sync::atomic::Ordering::Acquire),
                "QlinkClient must start fail-closed (allow_pure_relay = false)"
            );
            qlink_client_set_allow_pure_relay(client, true);
            assert!(
                (*client)
                    .allow_pure_relay
                    .load(std::sync::atomic::Ordering::Acquire)
            );
            qlink_client_set_allow_pure_relay(client, false);
            assert!(
                !(*client)
                    .allow_pure_relay
                    .load(std::sync::atomic::Ordering::Acquire)
            );
            assert!(
                !(*client)
                    .allow_cf_relay
                    .load(std::sync::atomic::Ordering::Acquire),
                "QlinkClient must start fail-closed (allow_cf_relay = false)"
            );
            qlink_client_set_allow_cf_relay(std::ptr::null_mut(), true);
            qlink_client_set_allow_cf_relay(client, true);
            assert!(
                (*client)
                    .allow_cf_relay
                    .load(std::sync::atomic::Ordering::Acquire)
            );
            qlink_client_set_allow_cf_relay(client, false);
            assert!(
                !(*client)
                    .allow_cf_relay
                    .load(std::sync::atomic::Ordering::Acquire)
            );
            qlink_client_destroy(client);
        }
    }
}
