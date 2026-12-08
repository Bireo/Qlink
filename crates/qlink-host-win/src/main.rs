#![recursion_limit = "256"]

//! Qlink Windows Host Binary (`qlink-host-win`).
//!
//! Full Phase 1.3b Pipeline (100% Pure Rust):
//!   DXGI Desktop Duplication (or GDI fallback) -> Windows Media Foundation H.264
//!   (Hardware NVENC/AMF/QSV -> Software fallback) -> Adaptive RS-FEC -> QUIC Datagrams
//!   + Real-time Win32 `SendInput` keyboard/mouse injection & Governor dynamic bitrate control.

mod capture;
#[cfg(windows)]
mod audio_registry;
mod capture_registry;
#[cfg(windows)]
mod desktop;
mod cursor;
mod input;
mod physical_overlay;
mod session_hub;
mod system_ops;

use anyhow::Result;
use clap::Parser;
use qlink_core::host::{run_host_agent, HostAgentConfig, HostPeer};
use qlink_core::{DeviceIdentity, FrameMeta};
use qlink_media::pipeline::WallClockTimeline;
use qlink_proto::control::{ControlPayload, VideoCodec};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::sync::{mpsc, watch};

#[derive(Parser, Debug)]
#[command(name = "qlink-host-win", about = "Qlink Windows Remote Host (H.264 + QUIC + RS-FEC)")]
struct Args {
    /// Qlink Hub WebSocket signaling URL
    #[arg(long, env = "QLINK_HUB_URL", default_value = "ws://127.0.0.1:9000/ws")]
    hub_url: String,
    /// Path to persistent Ed25519 device identity JSON
    #[arg(long, env = "QLINK_IDENTITY_PATH")]
    identity: Option<PathBuf>,
    /// Grace period for Free LAN/IPv6/P2P before falling back to backup Relay (ms)
    #[arg(long, default_value_t = 4500)]
    p2p_grace_ms: u64,
    /// Target streaming FPS (5..144)
    #[arg(long, default_value_t = 60)]
    fps: u32,
    /// Initial/ceiling bitrate in kbps
    #[arg(long, default_value_t = 8000)]
    bitrate_kbps: u32,
    /// Max encoded width (scales down if display is wider, 0 = native). Default 3840x2160 keeps
    /// 2K/2.5K/4K desktops razor-sharp instead of silently crushing 2560x1600 down to 1728x1080!
    #[arg(long, default_value_t = 3840)]
    max_width: u32,
    /// Max encoded height (scales down if display is taller, 0 = native)
    #[arg(long, default_value_t = 2160)]
    max_height: u32,
    /// Force Windows inbox software H.264 MFT instead of probing GPU hardware MFT first
    #[arg(long, default_value_t = false)]
    software_encoder: bool,
    /// Disable desktop audio streaming (WASAPI Loopback)
    #[arg(long, default_value_t = false)]
    no_audio: bool,
    /// Optional root directory sandboxing remote file transfers (default: unrestricted)
    #[arg(long)]
    file_root: Option<PathBuf>,
    /// Disable bidirectional clipboard synchronization
    #[arg(long, default_value_t = false)]
    no_clipboard: bool,
    /// Clipboard sync direction: bidirectional | send_only | receive_only | disabled
    #[arg(long, default_value = "bidirectional")]
    clipboard_dir: String,
    /// Block syncing high-risk credentials (private keys, JWTs, API tokens) over clipboard
    #[arg(long, default_value_t = false)]
    block_sensitive_clipboard: bool,
    /// Disable QUIC port forwarding (内网穿透)
    #[arg(long, default_value_t = false)]
    no_port_forward: bool,
    /// Disable persistent ConPTY remote terminal
    #[arg(long, default_value_t = false)]
    no_remote_shell: bool,
    /// Disable remote file transfer & directory browser
    #[arg(long, default_value_t = false)]
    no_file_transfer: bool,
    /// Require a specific remote assistance code (verified via salted BLAKE3 challenge-response)
    #[arg(long, env = "QLINK_ASSIST_CODE")]
    assist_code: Option<String>,
    /// Auto-generate a random 6-digit one-time remote assistance code on startup
    #[arg(long, default_value_t = false)]
    random_assist_code: bool,
    /// Auto-enable crash-safe privacy screen (physical monitor curtain, visible to Viewer)
    #[arg(long, default_value_t = false)]
    privacy_screen: bool,
    /// Default privacy screensaver wallpaper ID (e.g. `tech_grid`, `crt_green`, `solid_black`)
    #[arg(long, default_value = "tech_grid")]
    privacy_wallpaper: String,
    /// Auto-mute Host physical speakers while Viewer is connected (auto-restored on disconnect)
    #[arg(long, default_value_t = false)]
    mute_host: bool,
    /// Disable virtual Xbox 360 gamepad forwarding (ViGEmBus)
    #[arg(long, default_value_t = false)]
    no_gamepad: bool,
    /// Disable bidirectional remote microphone playback
    #[arg(long, default_value_t = false)]
    no_mic: bool,
    /// Opt-in overlay/mesh NIC allowlist (e.g. `1` or `easytier,10.126.`); maps to QLINK_ALLOW_OVERLAY_NICS
    #[arg(long, value_name = "SPEC")]
    allow_overlay_nic: Option<String>,
    /// Reject all non-same-account remote assistance connections (only allow own logged-in account devices)
    #[arg(long, default_value_t = false)]
    same_account_only: bool,
    /// Disable automatic congestion bitrate override (keep user-selected fixed bitrate ceiling)
    #[arg(long, default_value_t = false)]
    no_auto_quality: bool,
    /// Require remote assistance code challenge even for same-account peers ("code" connect mode)
    #[arg(long, default_value_t = false)]
    require_assist_code: bool,
    /// Enable JSON-line stdin/stdout IPC for Desktop Host UI (live incoming sessions + force disconnect)
    #[arg(long, default_value_t = false)]
    ipc_stdin: bool,
    /// S1 Host-local capability preset ceiling (`full` | `support` | `view_only` | `file_only`).
    /// Strictly local-only: Hub MUST NOT override or relax. Defaults to `full` so existing
    /// Controllers preserve current behavior while still bounded by local subsystem switches.
    #[arg(long, env = "QLINK_LOCAL_PRESET", default_value = "full")]
    local_preset: String,
    /// S1 Host-local rollback toggle to disable capability matrix (fail-closed if a restricted preset is active).
    #[arg(long, env = "QLINK_DISABLE_CAPABILITY_MATRIX", default_value_t = false)]
    disable_capability_matrix: bool,
    /// S1 Host-local explicit confirmation allowing PRIVACY screen during `support` preset.
    #[arg(long, env = "QLINK_SUPPORT_PRIVACY_CONFIRMED", default_value_t = false)]
    support_privacy_confirmed: bool,
    /// S1 Host-local opt-in allowing unbound standalone `qlink-file/1` sessions (default: rejected).
    #[arg(long, env = "QLINK_ALLOW_STANDALONE_FILE_ONLY", default_value_t = false)]
    allow_standalone_file_only: bool,
    /// Disable automatic Qlink Virtual Super Display fallback on headless hosts (no physical display).
    #[arg(long, env = "QLINK_NO_AUTO_HEADLESS_VDD", default_value_t = false)]
    no_auto_headless_vdd: bool,
}

fn emit_host_sessions_event() {
    let sessions = session_hub::HostSessionHub::global().active_sessions_snapshot();
    if let Ok(json) = serde_json::to_string(&serde_json::json!({
        "type": "sessions",
        "sessions": sessions,
    })) {
        println!("QLINK_HOST_EVENT:{json}");
    }
}

#[cfg(windows)]
fn enable_dpi_and_timer_precision() {
    use std::ffi::c_void;
    use windows::core::s;
    use windows::Win32::System::LibraryLoader::{GetProcAddress, LoadLibraryA};
    unsafe {
        if let Ok(u32_mod) = LoadLibraryA(s!("user32.dll")) {
            if let Some(f) = GetProcAddress(u32_mod, s!("SetProcessDpiAwarenessContext")) {
                type SetCtxFn = unsafe extern "system" fn(*const c_void) -> i32;
                let set_ctx: SetCtxFn = std::mem::transmute(f);
                // DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2 = (DPI_AWARENESS_CONTEXT)-4
                let _ = set_ctx(-4isize as *const c_void);
            } else if let Some(f) = GetProcAddress(u32_mod, s!("SetProcessDPIAware")) {
                type SetAwareFn = unsafe extern "system" fn() -> i32;
                let set_aware: SetAwareFn = std::mem::transmute(f);
                let _ = set_aware();
            }
        }
        qlink_win_codec::timer::disable_win11_timer_and_power_throttling();
    }
}

#[cfg(not(windows))]
fn enable_dpi_and_timer_precision() {}

fn default_identity_path() -> PathBuf {
    let legacy = directories::ProjectDirs::from("io", "qlink", "Qlink")
        .map(|d| d.config_dir().join("host-identity.json"))
        .unwrap_or_else(|| PathBuf::from("qlink-host-identity.json"));
    // SEC-08: When elevated on Windows, store host Ed25519 identity inside ACL-hardened
    // `%ProgramData%\Qlink\secure\host` (SYSTEM + Administrators only) and migrate legacy file.
    if let Some(sec_dir) = qlink_net::identity::elevated_secure_program_data_dir("host") {
        let target = sec_dir.join("host-identity.json");
        if !target.exists() && legacy.exists() {
            if std::fs::copy(&legacy, &target).is_ok() {
                qlink_net::identity::harden_windows_private_path(&target, false);
                let _ = std::fs::remove_file(&legacy);
            }
        }
        return target;
    }
    legacy
}

/// SEC-11: Persistent, redacted local security audit log (`security-audit.jsonl`), always enabled
/// in both `prod` and `dev` channels so remote-control access, file ops, privacy screen, and
/// launch requests leave tamper-resistant forensic evidence on the controlled host.
fn record_security_audit_event(
    event: &str,
    session_id: &str,
    viewer_id: &str,
    same_account: bool,
    detail: &str,
) {
    use std::io::Write as _;
    let audit_dir = qlink_net::identity::elevated_secure_program_data_dir("audit").unwrap_or_else(|| {
        directories::ProjectDirs::from("io", "qlink", "Qlink")
            .map(|p| p.data_local_dir().join("audit"))
            .unwrap_or_else(|| std::env::temp_dir().join("qlink-audit"))
    });
    if std::fs::create_dir_all(&audit_dir).is_err() {
        return;
    }
    let path = audit_dir.join("security-audit.jsonl");
    let created_new = !path.exists();
    if let Ok(meta) = std::fs::metadata(&path) {
        if meta.len() >= 10 * 1024 * 1024 {
            let rotated = audit_dir.join("security-audit.1.jsonl");
            // M-26: On Windows `rename` fails with ERROR_ALREADY_EXISTS if target exists; remove first.
            let _ = std::fs::remove_file(&rotated);
            let _ = std::fs::rename(&path, &rotated);
        }
    }
    let ts_ms = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as u64;
    let clean_detail = qlink_media::diagnostics::redact_sensitive_text(detail);
    let line = serde_json::json!({
        "ts_ms": ts_ms,
        "event": event,
        "session_id": session_id,
        "viewer_device_id": viewer_id,
        "same_account": same_account,
        "detail": clean_detail,
    })
    .to_string();
    if let Ok(mut f) = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(&path)
    {
        let _ = writeln!(f, "{line}");
        if created_new {
            qlink_net::identity::harden_windows_private_path(&path, false);
        }
    }
}

/// SEC-11: Explicit local physical confirmation gate for non-same-account external assistance.
/// Automated headless E2E tests may opt out via `QLINK_AUTO_ACCEPT_ASSIST=1`.
fn confirm_external_assist_locally(viewer_device_id: &str) -> bool {
    if std::env::var("QLINK_AUTO_ACCEPT_ASSIST")
        .ok()
        .is_some_and(|v| v == "1" || v.eq_ignore_ascii_case("true"))
    {
        return true;
    }
    #[cfg(windows)]
    {
        use std::os::windows::ffi::OsStrExt;
        #[link(name = "user32")]
        extern "system" {
            fn MessageBoxW(
                hwnd: *mut std::ffi::c_void,
                text: *const u16,
                caption: *const u16,
                utype: u32,
            ) -> i32;
        }
        const MB_YESNO: u32 = 0x0000_0004;
        const MB_ICONWARNING: u32 = 0x0000_0030;
        const MB_DEFBUTTON2: u32 = 0x0000_0100;
        const MB_SYSTEMMODAL: u32 = 0x0000_1000;
        const MB_SETFOREGROUND: u32 = 0x0001_0000;
        const IDYES: i32 = 6;
        let msg = format!(
            "外部设备 ({viewer_device_id}) 请求远程协助控制您的电脑。\n\n\
             请确认您认识对方且了解操作风险；外部协助默认禁止黑屏/静音暗控。\n\n\
             是否允许本次远程协助连接？"
        );
        let caption = "Qlink 远程协助安全确认";
        let w_msg: Vec<u16> = std::ffi::OsStr::new(&msg).encode_wide().chain(Some(0)).collect();
        let w_cap: Vec<u16> = std::ffi::OsStr::new(caption).encode_wide().chain(Some(0)).collect();
        let res = unsafe {
            MessageBoxW(
                std::ptr::null_mut(),
                w_msg.as_ptr(),
                w_cap.as_ptr(),
                MB_YESNO | MB_ICONWARNING | MB_DEFBUTTON2 | MB_SYSTEMMODAL | MB_SETFOREGROUND,
            )
        };
        res == IDYES
    }
    #[cfg(not(windows))]
    {
        let _ = viewer_device_id;
        true
    }
}

fn fit_dimensions(src_w: u32, src_h: u32, max_w: u32, max_h: u32) -> (u32, u32) {
    let (mut w, mut h) = (src_w, src_h);
    if max_w > 0 && w > max_w {
        h = ((h as u64 * max_w as u64) / w as u64) as u32;
        w = max_w;
    }
    if max_h > 0 && h > max_h {
        w = ((w as u64 * max_h as u64) / h as u64) as u32;
        h = max_h;
    }
    qlink_win_codec::color::align_even(w, h)
}

/// Computes target encode dimensions by applying `scale_pct` (25..=100) to the *actual* captured
/// monitor dimensions (`src_w x src_h`) rather than a hardcoded 3840x2160 ceiling, then bounding
/// by `(max_w, max_h)`. Ensures "Smooth (75%)" truly downscales 1080p/2K/4K displays!
fn compute_scaled_dimensions(
    src_w: u32,
    src_h: u32,
    max_w: u32,
    max_h: u32,
    scale_pct: u32,
) -> (u32, u32) {
    let pct = scale_pct.clamp(25, 100);
    let (base_w, base_h) = fit_dimensions(src_w, src_h, max_w, max_h);
    if pct >= 100 {
        return (base_w, base_h);
    }
    let scaled_w = ((base_w as u64 * pct as u64) / 100).max(640).min(base_w as u64) as u32;
    let scaled_h = ((base_h as u64 * pct as u64) / 100).max(360).min(base_h as u64) as u32;
    qlink_win_codec::color::align_even(scaled_w, scaled_h)
}

use capture_registry::ActiveStreamState;

#[cfg(windows)]
fn host_supported_hw_encoders() -> &'static [qlink_win_codec::codec::VideoCodecKind] {
    static CACHE: std::sync::OnceLock<Vec<qlink_win_codec::codec::VideoCodecKind>> =
        std::sync::OnceLock::new();
    CACHE.get_or_init(|| {
        let probed = qlink_win_codec::codec::probe_supported_hw_encoders();
        tracing::info!(
            codecs = ?probed.iter().map(|c| c.label()).collect::<Vec<_>>(),
            "Probed Host hardware video encoders (AV1 -> HEVC -> H.264 priority)"
        );
        probed
    })
}

/// Shared monotonic mouse sequence comparator supporting u32 wrap-around and legacy `seq == 0`.
fn mouse_seq_accept(last_seq: &mut Option<u32>, seq: u32) -> bool {
    if seq == 0 {
        // Legacy Viewer or unsequenced click-position flush: always accept!
        return true;
    }
    let newer = match *last_seq {
        None => true,
        Some(prev) => seq != prev && seq.wrapping_sub(prev) < 0x8000_0000,
    };
    if newer {
        *last_seq = Some(seq);
    }
    newer
}

/// Dedicated OS thread input injector:
/// - Never stalls the async QUIC control loop on Win32 `SendInput` or desktop switches
/// - Coalesces high-frequency absolute mouse moves in a latest-wins slot (zero dropped latest move!)
/// - Arbitrates both 0-RTT Datagram and reliable control-stream `MouseMoveAbs` via one shared `seq`
///   so late packets NEVER pull the cursor backward!
#[derive(Clone)]
struct InputWorkerHandle {
    state: Arc<(std::sync::Mutex<InputQueueState>, std::sync::Condvar)>,
    join_handle: Arc<std::sync::Mutex<Option<std::thread::JoinHandle<()>>>>,
}

#[derive(Default)]
struct InputQueueState {
    latest_mouse: Option<(u32, f32, f32)>,
    discrete: std::collections::VecDeque<qlink_proto::control::InputEvent>,
    target_monitor: Option<(i32, i32, u32, u32)>,
    release_all: bool,
    closed: bool,
}

impl InputWorkerHandle {
    fn spawn() -> Self {
        let state = Arc::new((
            std::sync::Mutex::new(InputQueueState::default()),
            std::sync::Condvar::new(),
        ));
        let worker_state = state.clone();
        let jh = std::thread::Builder::new()
            .name("qlink-input-worker".into())
            .spawn(move || {
            #[cfg(windows)]
            qlink_win_codec::timer::boost_input_thread_priority();
            // IMPORTANT: Do NOT blindly call `InputDesktop::new()` at thread startup!
            // A fresh Windows thread already inherits the full-access interactive desktop handle;
            // only bind/refresh `InputDesktop` lazily if `SendInput` actually fails (e.g. UAC / lock screen).
            #[cfg(windows)]
            let mut input_desktop: Option<desktop::InputDesktop> = None;
            let mut injector = input::WinInputInjector::default();
            let mut last_mouse_seq: Option<u32> = None;
            let mut last_desktop_refresh = Instant::now() - Duration::from_secs(5);
            let mut last_fail_log = Instant::now() - Duration::from_secs(5);

            loop {
                let (mouse_opt, discrete_ev, mon_opt, do_release_all, closed) = {
                    let (lock, cv) = &*worker_state;
                    let mut st = lock.lock().unwrap_or_else(|e| e.into_inner());
                    while st.latest_mouse.is_none()
                        && st.discrete.is_empty()
                        && !st.release_all
                        && !st.closed
                    {
                        st = cv.wait(st).unwrap_or_else(|e| e.into_inner());
                    }
                    let mon = st.target_monitor.take();
                    let rel_all = std::mem::take(&mut st.release_all);
                    if rel_all {
                        st.discrete.clear();
                        st.latest_mouse = None;
                        (None, None, mon, true, st.closed)
                    } else if let Some(ev) = st.discrete.pop_front() {
                        // Causal ordering: if a click/wheel arrives right after a 0-RTT fast mouse
                        // move, inject the pending latest_mouse BEFORE the button/wheel event so
                        // Windows never clicks at stale cursor coordinates!
                        let pre_mouse = if matches!(
                            ev.event,
                            Some(qlink_proto::control::InputKind::MouseButton(_))
                                | Some(qlink_proto::control::InputKind::MouseWheel(_))
                        ) {
                            st.latest_mouse.take()
                        } else {
                            None
                        };
                        (pre_mouse, Some(ev), mon, false, st.closed)
                    } else {
                        (st.latest_mouse.take(), None, mon, false, st.closed)
                    }
                };
                if let Some(rect) = mon_opt {
                    injector.set_target_monitor(rect);
                }
                if do_release_all {
                    injector.release_all();
                    if closed {
                        break;
                    }
                    continue;
                }
                let mut retry_ev: Option<qlink_proto::control::InputEvent> = None;
                let mut injected_ok = true;
                if let Some((seq, x, y)) = mouse_opt {
                    if mouse_seq_accept(&mut last_mouse_seq, seq) {
                        let ev = qlink_proto::control::InputEvent {
                            event: Some(qlink_proto::control::InputKind::MouseAbs(
                                qlink_proto::control::MouseMoveAbs { x, y, seq },
                            )),
                        };
                        injected_ok = injector.inject(&ev);
                        if !injected_ok {
                            retry_ev = Some(ev);
                        }
                    }
                }
                if let Some(ev) = discrete_ev {
                    let allow = match ev.event {
                        Some(qlink_proto::control::InputKind::MouseAbs(ref m)) => {
                            mouse_seq_accept(&mut last_mouse_seq, m.seq)
                        }
                        _ => true,
                    };
                    if allow {
                        injected_ok = injector.inject(&ev);
                        if !injected_ok {
                            retry_ev = Some(ev);
                        }
                    }
                }
                #[cfg(windows)]
                if !injected_ok {
                    if last_desktop_refresh.elapsed() >= Duration::from_millis(250) {
                        last_desktop_refresh = Instant::now();
                        let refreshed = if let Some(binding) = input_desktop.as_mut() {
                            binding.refresh().is_ok()
                        } else {
                            match desktop::InputDesktop::new() {
                                Ok(b) => {
                                    input_desktop = Some(b);
                                    true
                                }
                                Err(_) => false,
                            }
                        };
                        if refreshed {
                            if let Some(ref ev) = retry_ev {
                                injected_ok = injector.inject(ev);
                            }
                        }
                    }
                    if !injected_ok && last_fail_log.elapsed() >= Duration::from_secs(2) {
                        last_fail_log = Instant::now();
                        let err = std::io::Error::last_os_error();
                        tracing::warn!(
                            os_error = %err,
                            "Win32 SendInput returned 0 (UIPI elevated target window or desktop switch)"
                        );
                    }
                }
                #[cfg(not(windows))]
                let _ = (&retry_ev, &mut last_desktop_refresh, &mut last_fail_log);
                if closed {
                    break;
                }
            }
            injector.release_all();
            })
            .ok();
        Self {
            state,
            join_handle: Arc::new(std::sync::Mutex::new(jh)),
        }
    }

    fn set_monitor(&self, rect: (i32, i32, u32, u32)) {
        if rect.2 == 0 || rect.3 == 0 {
            return;
        }
        let (lock, _) = &*self.state;
        if let Ok(mut st) = lock.lock() {
            st.target_monitor = Some(rect);
        }
    }

    fn push_fast_mouse(&self, seq: u32, x: f32, y: f32) {
        let (lock, cv) = &*self.state;
        if let Ok(mut st) = lock.lock() {
            st.latest_mouse = Some((seq, x, y));
            cv.notify_one();
        }
    }

    fn push_discrete(&self, ev: qlink_proto::control::InputEvent) {
        let (lock, cv) = &*self.state;
        if let Ok(mut st) = lock.lock() {
            // Drop any stale queued fast-mouse if a causal click-position MouseAbs supersedes it
            if matches!(ev.event, Some(qlink_proto::control::InputKind::MouseAbs(_))) {
                st.latest_mouse = None;
            }
            if st.discrete.len() < 256 {
                st.discrete.push_back(ev);
            }
            cv.notify_one();
        }
    }

    fn release_all(&self) {
        let (lock, cv) = &*self.state;
        if let Ok(mut st) = lock.lock() {
            st.release_all = true;
            cv.notify_one();
        }
    }

    fn shutdown(&self) {
        let (lock, cv) = &*self.state;
        if let Ok(mut st) = lock.lock() {
            st.closed = true;
            cv.notify_one();
        }
    }

    /// Stage 6 (QLK-055): Deterministically joins the dedicated Win32 input worker thread on disconnect.
    fn shutdown_and_join(&self) {
        self.shutdown();
        if let Ok(mut slot) = self.join_handle.lock() {
            if let Some(jh) = slot.take() {
                let _ = jh.join();
            }
        }
    }
}

#[derive(Clone, Copy)]
struct StreamConfig {
    fps: u32,
    bitrate_kbps: u32,
    max_width: u32,
    max_height: u32,
    prefer_hw: bool,
    audio_enabled: bool,
    clipboard_enabled: bool,
    clipboard_direction: qlink_tools::clipboard::ClipboardDirection,
    clipboard_block_sensitive: bool,
    privacy_screen: bool,
    mute_host: bool,
    gamepad_enabled: bool,
    mic_enabled: bool,
    auto_quality: bool,
    require_assist_code: bool,
    local_preset: qlink_proto::control::CapabilityPreset,
    capability_matrix_enabled: bool,
    support_privacy_confirmed: bool,
    allow_standalone_file_only: bool,
}

enum MuteCmd {
    SetMute(bool),
    SetRestoreOnExit(bool),
}

fn install_host_crash_panic_hook() {
    let prev = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        if let Some(base) = directories::ProjectDirs::from("io", "qlink", "Qlink") {
            let dir = base.data_local_dir().join("crashes");
            let _ = std::fs::create_dir_all(&dir);
            let ts = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_secs())
                .unwrap_or(0);
            let path = dir.join(format!("host-panic-{ts}.log"));
            let loc = info
                .location()
                .map(|l| format!("{}:{}:{}", l.file(), l.line(), l.column()))
                .unwrap_or_else(|| "unknown".into());
            let body = format!("ts={ts}\ncomponent=qlink-host-win\nlocation={loc}\ninfo={info}\n");
            let _ = std::fs::write(path, body);
        }
        prev(info);
    }));
}

#[tokio::main]
async fn main() -> Result<()> {
    install_host_crash_panic_hook();
    enable_dpi_and_timer_precision();

    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| "qlink_host_win=info,qlink_win_codec=info,qlink_core=info,qlink_net=info".into()),
        )
        .init();

    let args = Args::parse();
    // Stage 7: Initialize lock-free perf_trace, wire_tap (.pcapng), and decision/resource logger if enabled.
    if std::env::var_os("QLINK_STAGE7_ROLE").is_none() {
        std::env::set_var("QLINK_STAGE7_ROLE", "host");
    }
    if std::env::var_os("QLINK_PERF_TRACE_ROLE").is_none() {
        std::env::set_var("QLINK_PERF_TRACE_ROLE", "host");
    }
    if std::env::var_os("QLINK_WIRE_CAPTURE_ROLE").is_none() {
        std::env::set_var("QLINK_WIRE_CAPTURE_ROLE", "host");
    }
    let _ = qlink_media::perf_trace::init_from_env();
    let _ = qlink_media::stage7_log::init_from_env();
    let _ = qlink_net::wire_tap::init_from_env();
    // Initialize persistent rotating JSONL telemetry sink when running in `Qlink Dev` channel or with explicit log dir.
    let dev_channel = cfg!(feature = "dev-telemetry")
        || std::env::var("QLINK_CHANNEL")
            .ok()
            .is_some_and(|v| v.eq_ignore_ascii_case("dev"));
    if dev_channel || std::env::var_os("QLINK_DEV_LOG_DIR").is_some() {
        let log_dir = std::env::var("QLINK_DEV_LOG_DIR")
            .map(PathBuf::from)
            .unwrap_or_else(|_| {
                let app_name = if dev_channel { "QlinkDev" } else { "Qlink" };
                directories::ProjectDirs::from("io", "qlink", app_name)
                    .map(|p| p.data_local_dir().join("logs"))
                    .unwrap_or_else(|| std::env::temp_dir().join("qlink-dev-logs"))
            });
        let _ = qlink_media::diagnostics::dev_telemetry().configure_disk(
            &log_dir,
            "host",
            "win-host",
            dev_channel,
        );
        qlink_media::diagnostics::dev_telemetry().emit(
            "INFO",
            "IDLE",
            "host.lifecycle",
            "host_started",
            "ok",
            0,
            "",
            "",
            &serde_json::json!({ "hub": args.hub_url, "fps": args.fps, "bitrate_kbps": args.bitrate_kbps }).to_string(),
        );
    }
    set_global_privacy_wallpaper(&args.privacy_wallpaper);
    if let Some(ref spec) = args.allow_overlay_nic {
        std::env::set_var("QLINK_ALLOW_OVERLAY_NICS", spec);
    }
    let id_path = args.identity.unwrap_or_else(default_identity_path);
    let identity = DeviceIdentity::load_or_create(&id_path)?;
    let hostname = std::env::var("COMPUTERNAME").unwrap_or_else(|_| "Windows-PC".into());

    let assist_code_display = if let Some(ref code) = args.assist_code {
        Some(code.clone())
    } else if args.random_assist_code {
        Some(qlink_advanced::assist_auth::generate_random_code())
    } else {
        None
    };
    let assist_store = assist_code_display
        .as_deref()
        .map(|c| Arc::new(qlink_advanced::assist_auth::AssistCodeStore::from_code(c)));

    if args.no_auto_headless_vdd {
        std::env::set_var("QLINK_NO_AUTO_HEADLESS_VDD", "1");
    }
    // Initialize Virtual Super Display manager immediately on Host boot so any stale
    // Solo-Virtual-Mode CCD snapshot from a prior crash/power-loss is self-healed at once.
    let vdd_init_snap = qlink_vdd::VirtualDisplayManager::global().status_snapshot();
    tracing::info!(
        vdd_status = vdd_init_snap.status.as_str(),
        vdd_backend = vdd_init_snap.backend.as_str(),
        render_gpu = %vdd_init_snap.render_gpu_name,
        "Qlink Virtual Super Display subsystem initialized"
    );

    let device_id = identity.device_id.clone();
    println!("============================================================");
    println!("  Qlink Windows Host Ready (H.264 + QUIC + RS-FEC + Tools)");
    println!("  Permanent Device ID : {}", device_id);
    if let Some(ref code) = assist_code_display {
        println!("  Assist Auth Code    : {} (Salted BLAKE3 Challenge-Response)", code);
    }
    println!("  Identity File       : {}", id_path.display());
    println!("  Signaling Hub       : {}", args.hub_url);
    println!("============================================================");

    let tool_ctx = Arc::new(qlink_tools::ToolHostContext {
        terminals: Arc::new(qlink_tools::terminal::TerminalRegistry::new()),
        file_root: args.file_root,
        allow_port_forward: !args.no_port_forward,
        allow_remote_shell: !args.no_remote_shell,
        allow_file_transfer: !args.no_file_transfer,
        session_perms: None,
        reject_bulk_on_interactive: false,
        bulk_pacer: None,
    });

    let (peer_tx, mut peer_rx) = mpsc::channel::<HostPeer>(8);
    let cfg = HostAgentConfig {
        hub_ws_url: args.hub_url,
        hostname,
        os_name: std::env::consts::OS.to_string(),
        p2p_grace: Duration::from_millis(args.p2p_grace_ms),
    };

    tokio::spawn(async move {
        let _ = run_host_agent(identity, cfg, peer_tx).await;
    });

    let parsed_preset = match args.local_preset.trim().to_ascii_lowercase().as_str() {
        "view_only" | "viewonly" | "view-only" => qlink_proto::control::CapabilityPreset::ViewOnly,
        "file_only" | "fileonly" | "file-only" => qlink_proto::control::CapabilityPreset::FileOnly,
        "support" | "assist" => qlink_proto::control::CapabilityPreset::Support,
        _ => qlink_proto::control::CapabilityPreset::Full,
    };
    let cap_matrix_env_off = std::env::var("QLINK_CAPABILITY_MATRIX")
        .ok()
        .map(|v| {
            let v = v.trim();
            v == "0" || v.eq_ignore_ascii_case("false") || v.eq_ignore_ascii_case("off")
        })
        .unwrap_or(false);
    let stream_cfg = StreamConfig {
        fps: args.fps.clamp(5, 144),
        bitrate_kbps: args.bitrate_kbps.clamp(500, 50_000),
        max_width: args.max_width,
        max_height: args.max_height,
        prefer_hw: !args.software_encoder,
        audio_enabled: !args.no_audio,
        clipboard_enabled: !args.no_clipboard
            && qlink_tools::clipboard::ClipboardDirection::from_str_lossy(&args.clipboard_dir)
                != qlink_tools::clipboard::ClipboardDirection::Disabled,
        clipboard_direction: if args.no_clipboard {
            qlink_tools::clipboard::ClipboardDirection::Disabled
        } else {
            qlink_tools::clipboard::ClipboardDirection::from_str_lossy(&args.clipboard_dir)
        },
        clipboard_block_sensitive: args.block_sensitive_clipboard,
        privacy_screen: args.privacy_screen,
        mute_host: args.mute_host,
        gamepad_enabled: !args.no_gamepad,
        mic_enabled: !args.no_mic,
        auto_quality: !args.no_auto_quality,
        require_assist_code: args.require_assist_code,
        local_preset: parsed_preset,
        capability_matrix_enabled: !args.disable_capability_matrix && !cap_matrix_env_off,
        support_privacy_confirmed: args.support_privacy_confirmed,
        allow_standalone_file_only: args.allow_standalone_file_only,
    };

    if args.ipc_stdin {
        emit_host_sessions_event();
        std::thread::Builder::new()
            .name("qlink-host-ipc-stdin".into())
            .spawn(|| {
                use std::io::BufRead;
                let stdin = std::io::stdin();
                for line in stdin.lock().lines().map_while(Result::ok) {
                    let trimmed = line.trim();
                    if trimmed.is_empty() {
                        continue;
                    }
                    if let Ok(val) = serde_json::from_str::<serde_json::Value>(trimmed) {
                        match val.get("type").and_then(|v| v.as_str()) {
                            Some("disconnect_all") => {
                                let n = session_hub::HostSessionHub::global().disconnect_all();
                                tracing::info!(disconnected = n, "Host UI requested disconnect_all");
                                emit_host_sessions_event();
                            }
                            Some("disconnect_viewer") => {
                                if let Some(vid) = val.get("viewer_id").and_then(|v| v.as_str()) {
                                    let ok = session_hub::HostSessionHub::global()
                                        .disconnect_viewer(vid.trim());
                                    tracing::info!(viewer = %vid, disconnected = ok, "Host UI requested disconnect_viewer");
                                    emit_host_sessions_event();
                                }
                            }
                            Some("query_sessions") => {
                                emit_host_sessions_event();
                            }
                            Some("shutdown") => {
                                let n = session_hub::HostSessionHub::global().disconnect_all();
                                tracing::info!(disconnected = n, "Host UI requested graceful shutdown");
                                qlink_vdd::VirtualDisplayManager::global().emergency_restore();
                                emit_host_sessions_event();
                                std::thread::sleep(Duration::from_millis(120));
                                std::process::exit(0);
                            }
                            Some("set_privacy_wallpaper") => {
                                if let Some(wp) = val.get("wallpaper").and_then(|v| v.as_str()) {
                                    set_global_privacy_wallpaper(wp);
                                }
                            }
                            Some("flush_stage7") => {
                                qlink_media::stage7_log::record_resource_sample_now();
                                qlink_media::perf_trace::flush_now();
                                qlink_media::stage7_log::flush_now();
                                qlink_net::wire_tap::flush_now();
                            }
                            Some("set_stage7_capture") => {
                                let enabled = val.get("enabled").and_then(|v| v.as_bool()).unwrap_or(false);
                                if enabled {
                                    let dir = val
                                        .get("dir")
                                        .and_then(|v| v.as_str())
                                        .map(std::path::PathBuf::from)
                                        .unwrap_or_else(|| std::env::temp_dir().join("qlink-stage7-capture"));
                                    let raw_ip = val.get("raw_ip").and_then(|v| v.as_bool()).unwrap_or(false);
                                    let pid = std::process::id();
                                    let _ = qlink_media::perf_trace::enable_to_path(
                                        &dir.join(format!("perf_trace_host_{pid}.jsonl")),
                                    );
                                    let _ = qlink_media::stage7_log::enable_in_dir(&dir, "host");
                                    let _ = qlink_net::wire_tap::enable_in_dir(&dir, "host", raw_ip);
                                } else {
                                    qlink_media::perf_trace::flush_now();
                                    qlink_media::stage7_log::flush_now();
                                    qlink_net::wire_tap::flush_now();
                                    qlink_media::perf_trace::disable();
                                    qlink_media::stage7_log::disable();
                                    qlink_net::wire_tap::disable();
                                }
                            }
                            Some("export_diag") => {
                                let target_path = val
                                    .get("path")
                                    .and_then(|v| v.as_str())
                                    .map(str::trim)
                                    .filter(|s| !s.is_empty())
                                    .map(std::path::PathBuf::from)
                                    .unwrap_or_else(default_host_flight_diag_path);
                                if let Some(parent) = target_path.parent() {
                                    let _ = std::fs::create_dir_all(parent);
                                }
                                match qlink_media::diagnostics::flight_recorder().export_to_file(&target_path) {
                                    Ok(bytes) => {
                                        let ev = serde_json::json!({
                                            "type": "diag_exported",
                                            "path": target_path.to_string_lossy(),
                                            "bytes": bytes,
                                        });
                                        println!("QLINK_HOST_EVENT:{ev}");
                                    }
                                    Err(e) => {
                                        tracing::warn!(error = %e, "Failed to export host flight recorder");
                                    }
                                }
                            }
                            _ => {}
                        }
                    }
                }
            })
            .ok();
    }

    // Stage 6 (QLK-055): Process-wide 5s periodic reaper for CaptureRegistry & idle LinkCoordinators.
    if capture_registry::resource_reap_enabled() {
        tokio::spawn(async {
            let mut tick = tokio::time::interval(Duration::from_secs(5));
            tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
            loop {
                tick.tick().await;
                let now = Instant::now();
                let (reaped_d, reaped_r) = capture_registry::CaptureRegistry::global().reap_expired(now);
                let reaped_lc = prune_idle_link_coordinators(now, LINK_COORD_IDLE_TTL);
                if reaped_d > 0 || reaped_r > 0 || reaped_lc > 0 {
                    tracing::debug!(
                        reaped_displays = reaped_d,
                        reaped_renditions = reaped_r,
                        reaped_link_coords = reaped_lc,
                        "Stage 6 periodic resource reaper cleaned idle entries"
                    );
                }
            }
        });
    }

    while let Some(peer) = peer_rx.recv().await {
        tracing::info!(
            session = %peer.session_id,
            viewer = %peer.viewer_device_id,
            route = peer.path.route.label(),
            "Serving connected Viewer"
        );
        tokio::spawn(serve_peer(
            peer,
            stream_cfg,
            device_id.clone(),
            tool_ctx.clone(),
            assist_store.clone(),
            args.same_account_only,
        ));
    }
    Err(anyhow::anyhow!("host agent peer channel closed unexpectedly"))
}

/// Host-wide brute-force guard. `PendingChallenge` already locks a single session after 5
/// failures, but an attacker could simply reconnect; a 6-digit code has only 10^6 values.
/// After `ASSIST_FAIL_LIMIT` failures inside `ASSIST_FAIL_WINDOW`, all code-gated peers are
/// rejected until the window drains. Same-account peers are unaffected (they never hit the gate).
const ASSIST_FAIL_LIMIT: usize = 20;
const ASSIST_FAIL_WINDOW: Duration = Duration::from_secs(600);
static ASSIST_FAILURES: std::sync::Mutex<std::collections::VecDeque<Instant>> =
    std::sync::Mutex::new(std::collections::VecDeque::new());

/// Process-wide Host Physical Overlay Manager (annotations + message popups on real monitor).
fn global_overlay() -> &'static Arc<physical_overlay::PhysicalOverlayManager> {
    static GLOBAL: std::sync::OnceLock<Arc<physical_overlay::PhysicalOverlayManager>> =
        std::sync::OnceLock::new();
    GLOBAL.get_or_init(physical_overlay::PhysicalOverlayManager::new)
}

fn default_host_flight_diag_path() -> std::path::PathBuf {
    let dev_channel = cfg!(feature = "dev-telemetry")
        || std::env::var("QLINK_CHANNEL")
            .ok()
            .is_some_and(|v| v.eq_ignore_ascii_case("dev"));
    let app_name = if dev_channel { "QlinkDev" } else { "Qlink" };
    directories::ProjectDirs::from("io", "qlink", app_name)
        .map(|p| p.data_local_dir().join("diag").join("host-flight.json"))
        .unwrap_or_else(|| std::env::temp_dir().join("qlink-host-flight.json"))
}

fn export_host_flight_diag_best_effort() {
    let path = default_host_flight_diag_path();
    if let Some(parent) = path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    let _ = qlink_media::diagnostics::flight_recorder().export_to_file(&path);
}

fn global_privacy_wallpaper_slot() -> &'static std::sync::Mutex<String> {
    static WALLPAPER: std::sync::OnceLock<std::sync::Mutex<String>> = std::sync::OnceLock::new();
    WALLPAPER.get_or_init(|| {
        std::sync::Mutex::new(
            qlink_advanced::privacy_wallpapers::DEFAULT_PRIVACY_WALLPAPER_ID.to_string(),
        )
    })
}

fn set_global_privacy_wallpaper(raw: &str) -> String {
    let norm = qlink_advanced::privacy_wallpapers::normalize_wallpaper_id(raw).to_string();
    if let Ok(mut g) = global_privacy_wallpaper_slot().lock() {
        *g = norm.clone();
    }
    norm
}

fn get_global_privacy_wallpaper() -> String {
    global_privacy_wallpaper_slot()
        .lock()
        .map(|g| g.clone())
        .unwrap_or_else(|_| {
            qlink_advanced::privacy_wallpapers::DEFAULT_PRIVACY_WALLPAPER_ID.to_string()
        })
}

fn prune_failures(q: &mut std::collections::VecDeque<Instant>, now: Instant) {
    while q.front().is_some_and(|t| now.duration_since(*t) > ASSIST_FAIL_WINDOW) {
        q.pop_front();
    }
}

fn record_assist_failure() {
    let mut q = ASSIST_FAILURES.lock().unwrap_or_else(|e| e.into_inner());
    let now = Instant::now();
    prune_failures(&mut q, now);
    q.push_back(now);
}

fn assist_lockout_active() -> bool {
    let mut q = ASSIST_FAILURES.lock().unwrap_or_else(|e| e.into_inner());
    prune_failures(&mut q, Instant::now());
    q.len() >= ASSIST_FAIL_LIMIT
}

const LINK_COORD_IDLE_TTL: Duration = Duration::from_secs(120);
const LINK_COORD_MAX_ENTRIES: usize = 128;

struct LinkCoordEntry {
    coord: Arc<std::sync::Mutex<qlink_media::link_coordinator::LinkCoordinator>>,
    last_used: Instant,
}

fn link_coordinator_registry() -> &'static std::sync::Mutex<std::collections::HashMap<String, LinkCoordEntry>> {
    use std::collections::HashMap;
    use std::sync::OnceLock;
    static REG: OnceLock<std::sync::Mutex<HashMap<String, LinkCoordEntry>>> = OnceLock::new();
    REG.get_or_init(|| std::sync::Mutex::new(HashMap::new()))
}

/// Stage 6 (QLK-055): Evicts idle per-viewer `LinkCoordinator` entries (no active sessions holding
/// an `Arc` clone) once past `ttl` or above `LINK_COORD_MAX_ENTRIES`.
fn prune_idle_link_coordinators(now: Instant, ttl: Duration) -> usize {
    let mut g = link_coordinator_registry()
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    let before = g.len();
    g.retain(|_, entry| {
        Arc::strong_count(&entry.coord) > 1
            || now.saturating_duration_since(entry.last_used) < ttl
    });
    if g.len() > LINK_COORD_MAX_ENTRIES {
        let mut idle_keys: Vec<(String, Instant)> = g
            .iter()
            .filter(|(_, e)| Arc::strong_count(&e.coord) == 1)
            .map(|(k, e)| (k.clone(), e.last_used))
            .collect();
        idle_keys.sort_by_key(|(_, ts)| *ts);
        let excess = g.len().saturating_sub(LINK_COORD_MAX_ENTRIES);
        for (k, _) in idle_keys.into_iter().take(excess) {
            g.remove(&k);
        }
    }
    before.saturating_sub(g.len())
}

/// Called when a viewer session disconnects: removes the registry entry immediately if no other
/// active interactive or bulk connection for `viewer_device_id` still references it.
fn release_viewer_link_coordinator(viewer_device_id: &str) {
    if !capture_registry::resource_reap_enabled() {
        return;
    }
    let now = Instant::now();
    let mut g = link_coordinator_registry()
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    if let Some(entry) = g.get_mut(viewer_device_id) {
        entry.last_used = now;
        if Arc::strong_count(&entry.coord) == 1 {
            g.remove(viewer_device_id);
        }
    }
}

/// Process-wide per-viewer `LinkCoordinator` registry so interactive `qlink/2` telemetry
/// immediately paces/pauses concurrent `qlink-bulk/2` file transfers for the same viewer.
fn link_coordinator_for_viewer(
    viewer_device_id: &str,
    route: qlink_net::connector::RouteKind,
    initial_bw_kbps: u32,
) -> Arc<std::sync::Mutex<qlink_media::link_coordinator::LinkCoordinator>> {
    let budget_route = if route.is_lan() {
        qlink_media::link_coordinator::RouteBudgetKind::LanDirect
    } else if route.is_relay() {
        qlink_media::link_coordinator::RouteBudgetKind::RelayBackup
    } else {
        qlink_media::link_coordinator::RouteBudgetKind::DirectP2p
    };
    let now = Instant::now();
    let mut g = link_coordinator_registry()
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    if capture_registry::resource_reap_enabled() && g.len() >= LINK_COORD_MAX_ENTRIES {
        g.retain(|_, e| {
            Arc::strong_count(&e.coord) > 1
                || now.saturating_duration_since(e.last_used) < LINK_COORD_IDLE_TTL
        });
    }
    let entry = g
        .entry(viewer_device_id.to_string())
        .and_modify(|e| e.last_used = now)
        .or_insert_with(|| LinkCoordEntry {
            coord: Arc::new(std::sync::Mutex::new(
                qlink_media::link_coordinator::LinkCoordinator::new(budget_route, initial_bw_kbps),
            )),
            last_used: now,
        })
        .coord
        .clone();
    if let Ok(mut coord) = entry.lock() {
        coord.set_route(budget_route);
    }
    entry
}

// Encoded video frames are fanned out zero-copy via `capture_registry::SharedEncodedFrame`.

/// S1: Builds strictly Host-local capability policy from CLI/env switches (Hub MUST NOT relax).
fn load_local_capability_policy(
    cfg: &StreamConfig,
    tool_ctx: &qlink_tools::ToolHostContext,
) -> qlink_proto::capability::HostLocalCapabilityPolicy {
    use qlink_proto::capability::*;

    let mut mask = CAP_ALL_KNOWN;
    if !tool_ctx.allow_remote_shell {
        mask &= !CAP_TERMINAL;
    }
    if !tool_ctx.allow_port_forward {
        mask &= !CAP_PORT_FORWARD;
    }
    if !tool_ctx.allow_file_transfer {
        mask &= !(CAP_FILE_DOWNLOAD | CAP_FILE_UPLOAD);
    }
    if !cfg.clipboard_enabled {
        mask &= !CAP_CLIPBOARD;
    }
    if !cfg.gamepad_enabled {
        mask &= !CAP_GAMEPAD;
    }
    if !cfg.mic_enabled {
        mask &= !CAP_MIC;
    }

    HostLocalCapabilityPolicy {
        capability_matrix_enabled: cfg.capability_matrix_enabled,
        local_preset: cfg.local_preset,
        local_subsystem_mask: mask,
        support_privacy_confirmed: cfg.support_privacy_confirmed,
        allow_standalone_file_only: cfg.allow_standalone_file_only,
        host_supports_final_frame_ack: false,
        host_bulk_caps: qlink_proto::control::BulkCapabilities::default(),
    }
}

async fn serve_peer(
    mut peer: HostPeer,
    cfg: StreamConfig,
    host_device_id: String,
    tool_ctx: Arc<qlink_tools::ToolHostContext>,
    assist_store: Option<Arc<qlink_advanced::assist_auth::AssistCodeStore>>,
    same_account_only: bool,
) {
    let mut ctrl_seq = 1u64;

    // File-transfer workers negotiate `qlink-file/1` during the TLS handshake — i.e. BEFORE
    // `Hello`. That lets us join them as a non-controlling tools session (never preempting an
    // active remote desktop) and skip screen/audio capture entirely.
    let tools_only = qlink_net::identity::is_file_tools_connection(&peer.conn);

    // Security (Anti-Self-Control): a desktop host must NEVER allow controlling itself.
    let canon_id = |s: &str| -> String {
        s.chars()
            .filter(|c| !c.is_whitespace() && *c != '-')
            .flat_map(|c| c.to_uppercase())
            .collect()
    };
    if canon_id(&peer.viewer_device_id) == canon_id(&host_device_id) {
        tracing::warn!(viewer = %peer.viewer_device_id, "Rejected self-control peer at host daemon");
        let _ = peer
            .send_control(qlink_proto::control::ControlMessage {
                seq: ctrl_seq,
                ts_ms: 0,
                payload: Some(ControlPayload::HostStatus(
                    qlink_proto::control::HostStatus {
                        auth_accepted: false,
                        auth_message: "不能远程控制本机设备".into(),
                        ..Default::default()
                    },
                )),
            })
            .await;
        tokio::time::sleep(Duration::from_millis(40)).await;
        peer.close();
        return;
    }

    if !tools_only
        && session_hub::HostSessionHub::global().is_viewer_kicked(&peer.viewer_device_id)
    {
        tracing::info!(
            viewer = %peer.viewer_device_id,
            "Rejected reconnect during 6s host-initiated disconnect cooldown"
        );
        let _ = peer
            .send_control(qlink_proto::control::ControlMessage {
                seq: ctrl_seq,
                ts_ms: 0,
                payload: Some(ControlPayload::HostStatus(
                    qlink_proto::control::HostStatus {
                        auth_accepted: false,
                        auth_message: "被控端已主动断开远控".into(),
                        ..Default::default()
                    },
                )),
            })
            .await;
        peer.conn.close(0u32.into(), b"disconnected by host");
        return;
    }

    // Security (Strict 1-to-1 opt-in via `QLINK_STRICT_EXCLUSIVE=1`):
    // By default v2.0 admits 1 Controller + up to 3 Viewers (`try_join_v2_session`).
    let strict_exclusive_pre = std::env::var("QLINK_STRICT_EXCLUSIVE")
        .ok()
        .is_some_and(|v| v == "1" || v.eq_ignore_ascii_case("true"));
    if strict_exclusive_pre && !(tools_only && peer.same_account) {
        if let Some(active) =
            session_hub::HostSessionHub::global().active_other_viewer(&peer.viewer_device_id)
        {
            tracing::warn!(
                incoming_viewer = %peer.viewer_device_id,
                active_viewer = %active.viewer_device_id,
                "Rejected concurrent viewer (strict 1-to-1 remote control enforced)"
            );
            let _ = peer
                .send_control(qlink_proto::control::ControlMessage {
                    seq: ctrl_seq,
                    ts_ms: 0,
                    payload: Some(ControlPayload::HostStatus(
                        qlink_proto::control::HostStatus {
                            auth_accepted: false,
                            auth_message: format!(
                                "该设备正在被「{}」控制中（仅支持一对一远控）",
                                active.sender_name
                            ),
                            ..Default::default()
                        },
                    )),
                })
                .await;
            peer.close();
            return;
        }
    }

    // Security: when host disables external remote assistance, hard-reject all non-same-account peers
    if same_account_only && !peer.same_account {
        tracing::warn!(viewer = %peer.viewer_device_id, "Rejected non-same-account peer (remote assist disabled)");
        let _ = peer
            .send_control(qlink_proto::control::ControlMessage {
                seq: ctrl_seq,
                ts_ms: 0,
                payload: Some(ControlPayload::HostStatus(
                    qlink_proto::control::HostStatus {
                        auth_accepted: false,
                        auth_message: "Host has disabled remote assistance".into(),
                        privacy_screen_active: false,
                        host_muted: false,
                        gamepad_driver_ready: false,
                        ..Default::default()
                    },
                )),
            })
            .await;
        return;
    }

    // Buffer early non-auth HostCommands (e.g. initial quality/cursor settings sent before AuthChallenge)
    // so remote-assist sessions NEVER lose their startup 2K/4K resolution & bitrate config!
    let mut early_controls: std::collections::VecDeque<qlink_proto::control::ControlMessage> =
        std::collections::VecDeque::new();

    // Phase 4: Zero-plaintext Salted BLAKE3 Remote Assistance Code Challenge-Response gate.
    // Same-account peers (stamped authoritatively by the Hub) never need a code; the code only
    // gates third-party remote assistance. `--require-assist-code` is kept as an explicit CLI opt-in.
    if let Some(store) = assist_store.filter(|_| !peer.same_account || cfg.require_assist_code) {
        if assist_lockout_active() {
            tracing::warn!(viewer = %peer.viewer_device_id, "Rejected Viewer: global assist-code lockout active");
            let _ = peer
                .send_control(qlink_proto::control::ControlMessage {
                    seq: ctrl_seq,
                    ts_ms: 0,
                    payload: Some(ControlPayload::HostStatus(qlink_proto::control::HostStatus {
                        auth_accepted: false,
                        auth_message: "too many failed assistance code attempts; try again later (locked)".into(),
                        ..Default::default()
                    })),
                })
                .await;
            peer.close();
            return;
        }
        let mut challenge = store.begin_challenge();
        let _ = peer
            .send_control(qlink_proto::control::ControlMessage {
                seq: ctrl_seq,
                ts_ms: 0,
                payload: Some(ControlPayload::AuthChallenge(challenge.to_wire())),
            })
            .await;
        ctrl_seq = ctrl_seq.wrapping_add(1);

        let authed = tokio::time::timeout(Duration::from_secs(30), async {
            while let Some(msg) = peer.recv_control().await {
                if let Some(ControlPayload::AuthResponse(resp)) = msg.payload {
                    match challenge.verify(&resp) {
                        Ok(()) => {
                            let _ = peer
                                .send_control(qlink_proto::control::ControlMessage {
                                    seq: ctrl_seq,
                                    ts_ms: 0,
                                    payload: Some(ControlPayload::HostStatus(
                                        qlink_proto::control::HostStatus {
                                            auth_accepted: true,
                                            auth_message: "authenticated".into(),
                                            privacy_screen_active: cfg.privacy_screen,
                                            host_muted: cfg.mute_host,
                                            gamepad_driver_ready: false,
                                            ..Default::default()
                                        },
                                    )),
                                })
                                .await;
                            ctrl_seq = ctrl_seq.wrapping_add(1);
                            return true;
                        }
                        Err(reason) => {
                            record_assist_failure();
                            tracing::warn!(viewer = %peer.viewer_device_id, reason, "Viewer assistance auth rejected");
                            let _ = peer
                                .send_control(qlink_proto::control::ControlMessage {
                                    seq: ctrl_seq,
                                    ts_ms: 0,
                                    payload: Some(ControlPayload::HostStatus(
                                        qlink_proto::control::HostStatus {
                                            auth_accepted: false,
                                            auth_message: reason.into(),
                                            privacy_screen_active: false,
                                            host_muted: false,
                                            gamepad_driver_ready: false,
                                            ..Default::default()
                                        },
                                    )),
                                })
                                .await;
                            ctrl_seq = ctrl_seq.wrapping_add(1);
                            if reason.contains("locked") {
                                return false;
                            }
                        }
                    }
                } else if matches!(
                    msg.payload,
                    Some(
                        ControlPayload::HostCommand(_)
                            | ControlPayload::Hello(_)
                            | ControlPayload::BindBulk(_)
                    )
                ) && early_controls.len() < 16
                {
                    early_controls.push_back(msg);
                }
            }
            false
        })
        .await
        .unwrap_or(false);

        if !authed {
            tracing::warn!(viewer = %peer.viewer_device_id, "Closing unauthenticated Viewer session");
            peer.close();
            return;
        }
        tracing::info!(viewer = %peer.viewer_device_id, "Viewer passed Salted BLAKE3 assistance code auth");
        record_security_audit_event(
            "assist_code_verified",
            &peer.session_id,
            &peer.viewer_device_id,
            peer.same_account,
            "salted blake3 challenge-response passed",
        );

        // SEC-11: External (non-same-account) remote assistance requires explicit local user confirmation.
        if !peer.same_account && !tools_only {
            let vid = peer.viewer_device_id.clone();
            let confirmed = tokio::task::spawn_blocking(move || confirm_external_assist_locally(&vid))
                .await
                .unwrap_or(false);
            if !confirmed {
                tracing::warn!(viewer = %peer.viewer_device_id, "Local user rejected external assistance request");
                record_security_audit_event(
                    "external_assist_rejected_by_local_user",
                    &peer.session_id,
                    &peer.viewer_device_id,
                    false,
                    "local confirmation denied",
                );
                let _ = peer
                    .send_control(qlink_proto::control::ControlMessage {
                        seq: ctrl_seq,
                        ts_ms: 0,
                        payload: Some(ControlPayload::HostStatus(qlink_proto::control::HostStatus {
                            auth_accepted: false,
                            auth_message: "被控端本地用户拒绝了本次外部远程协助请求".into(),
                            ..Default::default()
                        })),
                    })
                    .await;
                peer.close();
                return;
            }
            record_security_audit_event(
                "external_assist_confirmed_by_local_user",
                &peer.session_id,
                &peer.viewer_device_id,
                false,
                "local confirmation approved",
            );
        }
    }

    let _awake = cursor::DisplayAwakeGuard::acquire();
    let overlay_mgr = global_overlay().clone();
    // Phase 4 + VIEW-11: Crash-safe Privacy Screen linked to PhysicalOverlayManager:
    // turning Privacy Screen ON immediately hides physical annotations & popups; turning it OFF
    // (remote command OR physical Ctrl+Alt+Shift+P) replays valid <60s popups and drops expired ones!
    let privacy = qlink_advanced::privacy_screen::PrivacyScreen::new();
    privacy.set_wallpaper(&get_global_privacy_wallpaper());
    {
        let ov_hook = overlay_mgr.clone();
        privacy.set_on_state_change(Arc::new(move |active| {
            ov_hook.set_privacy_active(active);
            // Unified emergency hotkey (Ctrl+Alt+Shift+P / Ctrl+Alt+P): disabling privacy
            // also exits Solo Virtual Display (Hardware Privacy) mode immediately!
            if !active {
                qlink_vdd::VirtualDisplayManager::global().emergency_restore();
            }
        }));
    }
    if cfg.privacy_screen {
        privacy.set_enabled(true);
    }

    // Phase 4: Dedicated thread for Host physical speaker mute-run (skip on tools_only bulk sessions)
    let (mute_tx, mute_rx) = std::sync::mpsc::channel::<MuteCmd>();
    let host_muted_flag = Arc::new(AtomicBool::new(false));
    let mute_thread = if !tools_only {
        let muted_flag = host_muted_flag.clone();
        let initial_mute = cfg.mute_host;
        std::thread::Builder::new()
            .name("qlink-host-mute".into())
            .spawn(move || {
                #[cfg(windows)]
                {
                    // Stage 6 (QLK-055): Lazily acquire COM/WASAPI endpoint volume only when
                    // initial_mute is enabled or a remote SetMute command actually arrives,
                    // avoiding unnecessary per-session COM/RPC handle churn.
                    let mut guard: Option<qlink_win_codec::audio::LocalSpeakerMuteGuard> =
                        if initial_mute {
                            let g = qlink_win_codec::audio::LocalSpeakerMuteGuard::acquire(true).ok();
                            if let Some(ref gd) = g {
                                muted_flag.store(gd.is_muted(), Ordering::Release);
                            }
                            g
                        } else {
                            None
                        };
                    let mut restore_pref = true;
                    while let Ok(cmd) = mute_rx.recv() {
                        match cmd {
                            MuteCmd::SetMute(req_mute) => {
                                if guard.is_none() {
                                    guard = qlink_win_codec::audio::LocalSpeakerMuteGuard::acquire(
                                        req_mute,
                                    )
                                    .ok();
                                    if let Some(ref mut gd) = guard {
                                        gd.set_restore_on_drop(restore_pref);
                                        muted_flag.store(gd.is_muted(), Ordering::Release);
                                    }
                                } else if let Some(ref mut gd) = guard {
                                    if gd.set_muted(req_mute).is_ok() {
                                        muted_flag.store(gd.is_muted(), Ordering::Release);
                                    }
                                }
                            }
                            MuteCmd::SetRestoreOnExit(restore) => {
                                restore_pref = restore;
                                if let Some(ref mut gd) = guard {
                                    gd.set_restore_on_drop(restore);
                                }
                            }
                        }
                    }
                    // `guard` drops here -> restores original physical speaker mute state and calls CoUninitialize!
                }
                #[cfg(not(windows))]
                let _ = (mute_rx, muted_flag, initial_mute);
            })
            .ok()
    } else {
        drop(mute_rx);
        None
    };

    // Phase 4: Dedicated thread for ViGEmBus Virtual Xbox 360 Controller (4 slots + rumble feedback)
    let (rumble_tx, mut rumble_rx) = mpsc::channel::<qlink_proto::control::GamepadRumble>(32);
    let (gamepad_tx, gamepad_rx) = std::sync::mpsc::channel::<qlink_proto::control::GamepadState>();
    let gamepad_ready_flag = Arc::new(AtomicBool::new(false));
    let gamepad_thread = if !tools_only && cfg.gamepad_enabled {
        let ready_flag = gamepad_ready_flag.clone();
        std::thread::Builder::new()
            .name("qlink-host-gamepad".into())
            .spawn(move || {
                let mut hub = qlink_advanced::gamepad::VirtualGamepadHub::open(rumble_tx);
                ready_flag.store(hub.driver_ready(), Ordering::Release);
                while let Ok(st) = gamepad_rx.recv() {
                    hub.submit(&st);
                }
                hub.reset_all();
            })
            .ok()
    } else {
        drop(rumble_tx);
        drop(gamepad_rx);
        None
    };

    // Phase 4 + VIEW-04 + QLK-041: Multi-Viewer & Controller real per-stream voice mixer (`MEDIA_MIC_ADPCM 0x22`)
    let mic_thread = if !tools_only && cfg.mic_enabled {
        let mut mic_rx = peer.take_mic_rx();
        let mic_session_id = peer.session_id.clone();
        std::thread::Builder::new()
            .name("qlink-host-mic".into())
            .spawn(move || {
                while let Some(pkt) = mic_rx.blocking_recv() {
                    if let Some(pcm) = qlink_win_codec::audio::decode_stereo_adpcm(&pkt.payload) {
                        session_hub::MultiVoiceMixer::global().submit_pcm_for(&mic_session_id, &pcm);
                    }
                }
                session_hub::MultiVoiceMixer::global().remove_session(&mic_session_id);
            })
            .ok()
    } else {
        None
    };

    // Dedicated OS thread for Win32 input injection (zero async loop blocking + unified mouse_seq)
    let input_worker = InputWorkerHandle::spawn();
    let stop = Arc::new(AtomicBool::new(false));
    let session_perms = qlink_tools::SessionToolPermissions::new(false);
    session_perms.set_device_id(&peer.viewer_device_id);
    session_perms.attach_external_mask(peer.capability_mask());
    if tools_only && peer.same_account {
        session_perms.set_file_tools(true);
    }

    // S1: Evaluate strictly Host-local capability policy before admitting the session.
    // - Fail-closed rollback (v3.1 #1): rejects if capability_matrix is disabled locally while
    //   a restricted preset (Support / ViewOnly / FileOnly) is active.
    // - Unbound qlink-file/1 default reject (v3.1 #2): file connections that cannot bind to an
    //   authorized active primary session are rejected unless standalone FileOnly is explicitly enabled.
    let local_policy = load_local_capability_policy(&cfg, &tool_ctx);
    let bound_primary = if tools_only {
        session_hub::HostSessionHub::global().active_primary_session_for(&peer.viewer_device_id)
    } else {
        None
    };

    // Join process-wide v2.0 session coordinator:
    // - Default: 1 Controller + up to 3 Viewers (`try_join_v2_session`).
    // - Strict 1-to-1 opt-in via `QLINK_STRICT_EXCLUSIVE=1`.
    let (initial_role_update, mut role_rx) = {
        let demote_input = input_worker.clone();
        let demote_gp = gamepad_tx.clone();
        let gp_enabled = cfg.gamepad_enabled;
        let strict_exclusive = std::env::var("QLINK_STRICT_EXCLUSIVE")
            .ok()
            .is_some_and(|v| v == "1" || v.eq_ignore_ascii_case("true"));
        let on_demote_cb: Arc<dyn Fn() + Send + Sync> = Arc::new(move || {
            demote_input.release_all();
            if gp_enabled {
                let _ = demote_gp.send(qlink_proto::control::GamepadState::default());
            }
        });
        // SEC-06: Restricted presets without CAP_CONTROL (ViewOnly / FileOnly) MUST join as Viewer,
        // never acquiring the Controller lease.
        let requested_join_role = if matches!(
            local_policy.local_preset,
            qlink_proto::control::CapabilityPreset::ViewOnly
                | qlink_proto::control::CapabilityPreset::FileOnly
        ) {
            qlink_proto::control::SessionRole::Viewer
        } else {
            qlink_proto::control::SessionRole::Unspecified
        };
        let join_res = if strict_exclusive {
            session_hub::HostSessionHub::global().try_join_exclusive(
                peer.session_id.clone(),
                peer.viewer_device_id.clone(),
                peer.viewer_device_id.clone(),
                peer.same_account,
                requested_join_role,
                session_perms.clone(),
                on_demote_cb,
                stop.clone(),
                Some(peer.close_handle()),
                tools_only,
            )
        } else {
            session_hub::HostSessionHub::global().try_join_v2_session(
                peer.session_id.clone(),
                peer.viewer_device_id.clone(),
                peer.viewer_device_id.clone(),
                peer.same_account,
                requested_join_role,
                session_perms.clone(),
                on_demote_cb,
                stop.clone(),
                Some(peer.close_handle()),
                tools_only,
            )
        };
        match join_res {
            Ok(pair) => {
                emit_host_sessions_event();
                pair
            }
            Err(active) => {
                tracing::warn!(
                    incoming_viewer = %peer.viewer_device_id,
                    active_viewer = %active.viewer_device_id,
                    strict_exclusive,
                    "Rejected concurrent viewer during session join"
                );
                let _ = peer
                    .send_control(qlink_proto::control::ControlMessage {
                        seq: ctrl_seq,
                        ts_ms: 0,
                        payload: Some(ControlPayload::HostStatus(
                            qlink_proto::control::HostStatus {
                                auth_accepted: false,
                                auth_message: if strict_exclusive {
                                    format!(
                                        "该设备正在被「{}」控制中（已启用一对一独占模式）",
                                        active.sender_name
                                    )
                                } else {
                                    format!(
                                        "该设备并发观看人数已达上限（当前主控：{}）",
                                        active.sender_name
                                    )
                                },
                                ..Default::default()
                            },
                        )),
                    })
                    .await;
                input_worker.shutdown();
                peer.close();
                return;
            }
        }
    };

    // S1 authoritative capability evaluation (Host-local policy, fail-closed on rollback / unbound file conn).
    // Same-account owner devices authenticated by Hub + pinned Ed25519 may open standalone file/tool
    // sessions directly (e.g. mobile "文件" tab or desktop file transfer without remote desktop open);
    // third-party non-same-account unbound file connections remain fail-closed rejected.
    let mut effective_policy = local_policy.clone();
    if peer.same_account && tools_only {
        effective_policy.allow_standalone_file_only = true;
    }
    let initial_assigned_role = qlink_proto::control::SessionRole::try_from(initial_role_update.role)
        .unwrap_or(qlink_proto::control::SessionRole::Viewer);
    let initial_grant = match effective_policy.evaluate_session_grant(
        initial_assigned_role,
        tools_only,
        bound_primary.is_some(),
        bound_primary.as_ref().map(|(_, caps)| *caps),
        None,
    ) {
        Ok(g) => g,
        Err(reject) => {
            qlink_media::diagnostics::dev_telemetry().emit(
                "ERROR",
                "CONNECTING",
                "security.policy",
                "s1_policy_reject",
                "err",
                0,
                "",
                &peer.session_id,
                &serde_json::json!({
                    "viewer": peer.viewer_device_id,
                    "tools_only": tools_only,
                    "same_account": peer.same_account,
                    "bound_primary": bound_primary.is_some(),
                    "reason": reject.message(),
                })
                .to_string(),
            );
            qlink_media::diagnostics::record_diag(
                qlink_media::diagnostics::DiagCategory::Capability,
                "s1_policy_reject",
                format!("viewer={} tools_only={} reason={}", peer.viewer_device_id, tools_only, reject.message()),
            );
            tracing::warn!(
                viewer = %peer.viewer_device_id,
                tools_only,
                reason = reject.message(),
                "S1 Host-local capability policy rejected session (fail-closed)"
            );
            let _ = peer
                .send_control(qlink_proto::control::ControlMessage {
                    seq: ctrl_seq,
                    ts_ms: 0,
                    payload: Some(ControlPayload::HostStatus(
                        qlink_proto::control::HostStatus {
                            auth_accepted: false,
                            auth_message: reject.message().to_string(),
                            ..Default::default()
                        },
                    )),
                })
                .await;
            session_hub::HostSessionHub::global().leave_session(&peer.session_id);
            input_worker.shutdown();
            peer.close();
            return;
        }
    };
    let mut granted_mask = initial_grant.granted_caps_mask;
    if peer.same_account && tools_only {
        // Owner's own devices opening standalone tools (`qlink-bulk/2` from Device List Terminal
        // or Port Forward without an active desktop session) receive Terminal + PortForward caps
        // intersected with the Host's local ceiling switches (`allow_remote_shell` / `allow_port_forward`).
        granted_mask |= (qlink_proto::capability::CAP_TERMINAL
            | qlink_proto::capability::CAP_PORT_FORWARD)
            & effective_policy.host_ceiling_mask();
    }
    // M-01: Pin the Host-local capability ceiling so later role promotion can NEVER exceed policy.
    session_perms.set_ceiling_mask(effective_policy.host_ceiling_mask());
    let _ = session_perms.update_capabilities(
        granted_mask,
        initial_assigned_role == qlink_proto::control::SessionRole::Controller,
    );
    record_security_audit_event(
        "session_admitted",
        &peer.session_id,
        &peer.viewer_device_id,
        peer.same_account,
        &format!(
            "preset={:?} tools_only={} granted_mask=0x{:08x} route={}",
            local_policy.local_preset,
            tools_only,
            granted_mask,
            peer.path.route.label()
        ),
    );
    if !tools_only {
        // SEC-11: Always display an OS-level visible notification on the physical display when controlled.
        let now_ms = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_millis() as u64;
        let _ = overlay_mgr.handle_popup(&qlink_proto::control::MessagePopup {
            message_id: 900_001,
            sender_id: peer.viewer_device_id.clone(),
            sender_name: "Qlink 安全提示".into(),
            text: format!(
                "本机正在被远控（{}，{}）— 按 Ctrl+Alt+Shift+P 退出隐私屏",
                peer.viewer_device_id,
                if peer.same_account { "同账号设备" } else { "外部协助" }
            ),
            display_index: 0,
            sent_unix_ms: now_ms,
        });
    }
    qlink_media::diagnostics::record_diag(
        qlink_media::diagnostics::DiagCategory::PathSwitch,
        "peer_connected",
        format!(
            "viewer={} route={} tools_only={} rtt_ms={:.1}",
            peer.viewer_device_id,
            peer.path.route.label(),
            tools_only,
            peer.conn.rtt().as_secs_f64() * 1000.0
        ),
    );
    // Phase 3 + INP-16 + VIEW-03: Accept auxiliary QUIC Bi-Streams with protocol-layer role enforcement.
    // Viewers are strictly restricted to Download-Only file transfer (`ListDir`/`Stat`/`Download` under
    // `--file-root`) and blocked from file Upload, ConPTY Terminal, and Port Forwarding!
    let viewer_link_coord = link_coordinator_for_viewer(
        &peer.viewer_device_id,
        peer.path.route,
        if peer.path.route.is_lan() {
            100_000
        } else if peer.path.route.is_relay() {
            8_000
        } else {
            30_000
        },
    );
    let bulk_pacer_coord = viewer_link_coord.clone();
    let tool_ctx = {
        let mut owned = (*tool_ctx).clone();
        if peer.same_account && !owned.allow_file_transfer {
            owned.allow_file_transfer = true;
        }
        owned.session_perms = Some(session_perms.clone());
        // v2.0 (§4.3): Prefer isolated `qlink-bulk/2`, while allowing graceful fallback onto the
        // active `qlink/2` session for same-account owners when carrier 5G/CGNAT blocks a second
        // parallel P2P socket (still protected by lowest -10 stream priority + LinkCoordinator pacer).
        // Strict rejection can still be enforced via `QLINK_STRICT_REJECT_BULK_ON_INTERACTIVE=1`.
        owned.reject_bulk_on_interactive = !tools_only
            && (!peer.same_account
                || std::env::var("QLINK_STRICT_REJECT_BULK_ON_INTERACTIVE")
                    .ok()
                    .is_some_and(|v| v == "1" || v.eq_ignore_ascii_case("true")));
        let is_isolated_bulk = tools_only;
        owned.bulk_pacer = Some(Arc::new(move |chunk_bytes: usize| {
            let now = Instant::now();
            bulk_pacer_coord
                .lock()
                .map(|mut c| {
                    // Only bypass bulk pacing on clean LAN Direct. On WAN/5G/Relay, ALWAYS apply
                    // LEDBAT delta-RTT scavenger pacing so 64MiB transfers never build 800ms+ bufferbloat!
                    let lan_unpaused = c.route()
                        == qlink_media::link_coordinator::RouteBudgetKind::LanDirect
                        && !c.snapshot(now).bulk_paused;
                    if is_isolated_bulk && lan_unpaused {
                        Duration::ZERO
                    } else {
                        c.bulk_pace_delay(chunk_bytes, now)
                    }
                })
                .unwrap_or(Duration::ZERO)
        }));
        Arc::new(owned)
    };
    let tool_dispatcher = qlink_tools::spawn_host_tool_dispatcher_with_media(
        peer.conn.clone(),
        tool_ctx,
        Some(peer.input_v2_handler()),
        Some(peer.audio_v2_handler()),
    );
    let mut fast_mouse_rx = peer.take_fast_mouse_rx();
    let mut fast_input_rx = peer.take_fast_input_rx();
    let peer_supports_opus = Arc::new(AtomicBool::new(false));
    let peer_hevc_444_cap = Arc::new(AtomicBool::new(false));
    // Default to 4:2:0 (faster, smaller IDRs, universal DXVA NV12 SRV zero-copy) until Viewer
    // explicitly opts into "真彩 4:4:4" (`quality:chroma=444`).
    let user_allow_444 = Arc::new(AtomicBool::new(false));
    // M4: Centralized TuningProfile + resolution-tiered LAN Auto startup (6M-12M instead of blind 20M)
    // + unified NetSqc & IdrArbiter eliminating multi-writer conflicts.
    let tuning_profile = qlink_media::tuning::TuningProfile::load_from_env();
    let start_kbps = if cfg.auto_quality && peer.path.route.is_lan() {
        tuning_profile.lan_startup_bitrate_kbps(cfg.max_width.min(3840), cfg.max_height.min(2160))
    } else if cfg.auto_quality {
        cfg.bitrate_kbps.min(4_000)
    } else {
        cfg.bitrate_kbps
    };
    let sqc_route = if peer.path.route.is_lan() {
        qlink_media::sqc::SqcRouteKind::LanDirect
    } else if peer.path.route.is_relay() {
        qlink_media::sqc::SqcRouteKind::RelayBackup
    } else {
        qlink_media::sqc::SqcRouteKind::DirectP2p
    };
    let idr_route = if peer.path.route.is_lan() {
        qlink_media::idr::IdrRouteClass::LanDirect
    } else if peer.path.route.is_relay() {
        qlink_media::idr::IdrRouteClass::RelayBackup
    } else {
        qlink_media::idr::IdrRouteClass::DirectP2p
    };
    let net_sqc = Arc::new(std::sync::Mutex::new(qlink_media::sqc::NetSqc::new(
        sqc_route,
        start_kbps,
        tuning_profile.clone(),
    )));
    let idr_arbiter = Arc::new(std::sync::Mutex::new(qlink_media::idr::IdrArbiter::new(
        idr_route,
        tuning_profile.clone(),
    )));
    let net_sqc_tx = net_sqc.clone();
    let _idr_arbiter_tx = idr_arbiter.clone();
    // Converged Single-Owner NetSqc mode (default; set `QLINK_SQC_LEGACY_GOVERNOR=1`
    // for instant zero-recompile rollback to legacy Governor).
    let use_legacy_governor = std::env::var("QLINK_SQC_LEGACY_GOVERNOR")
        .is_ok_and(|v| v == "1" || v.eq_ignore_ascii_case("true"));

    // v2.0 Single-Owner Process-Wide CaptureRegistry & Dual-Rendition Fanout (I1/I2/I3/I6):
    // First subscriber on `(0, tier)` spawns ONE capture+encode producer; subsequent Viewers
    // attach zero-copy via `Arc<SharedEncodedFrame>` without spawning duplicate DXGI/NVENC sessions!
    let mut active_tier = capture_registry::RenditionTier::High;
    let worker_route_lan = peer.path.route.is_lan();
    let worker_route_metered = peer.path.route.is_relay() || peer.path.hotspot_link;
    let (capture_sub_opt, mut producer_ctrl) = if !tools_only {
        let is_ctrl = initial_assigned_role == qlink_proto::control::SessionRole::Controller;
        let reg = capture_registry::CaptureRegistry::global();
        let (tier, init_codec) = if is_ctrl {
            (capture_registry::RenditionTier::High, VideoCodec::H264)
        } else if let Some(high_codec) = reg.active_high_codec(0) {
            (capture_registry::RenditionTier::High, high_codec)
        } else {
            (capture_registry::RenditionTier::High, VideoCodec::H264)
        };
        active_tier = tier;
        match reg.subscribe_with_producer(
            0,
            tier,
            init_codec,
            peer.session_id.clone(),
            is_ctrl,
            || {
                capture_registry::VideoProducerControl::new(
                    cfg.fps,
                    start_kbps,
                    cfg.max_width,
                    cfg.max_height,
                    cfg.auto_quality,
                    cfg.prefer_hw,
                    init_codec,
                )
            },
        ) {
            Ok((sub, ctrl, should_spawn)) => {
                if should_spawn {
                    let reg_bg = reg.clone();
                    let ctrl_bg = ctrl.clone();
                    let cfg_bg = cfg.clone();
                    std::thread::spawn(move || {
                        #[cfg(windows)]
                        run_win_capture_encode_loop(
                            cfg_bg,
                            reg_bg,
                            0,
                            tier,
                            ctrl_bg,
                            worker_route_lan,
                            worker_route_metered,
                        );
                        #[cfg(not(windows))]
                        {
                            let _ = (cfg_bg, worker_route_lan, worker_route_metered);
                            reg_bg.force_release_producer(0, tier, &ctrl_bg);
                        }
                    });
                }
                (Some(sub), ctrl)
            }
            Err(e) => {
                tracing::warn!(error = %e, "CaptureRegistry admission rejected session");
                (
                    None,
                    capture_registry::VideoProducerControl::new(
                        cfg.fps,
                        start_kbps,
                        cfg.max_width,
                        cfg.max_height,
                        cfg.auto_quality,
                        cfg.prefer_hw,
                        VideoCodec::H264,
                    ),
                )
            }
        }
    } else {
        (
            None,
            capture_registry::VideoProducerControl::new(
                cfg.fps,
                start_kbps,
                cfg.max_width,
                cfg.max_height,
                cfg.auto_quality,
                cfg.prefer_hw,
                VideoCodec::H264,
            ),
        )
    };
    let (sub_switch_tx, mut sub_switch_rx) = mpsc::unbounded_channel::<(
        capture_registry::SubscriptionHandle,
        Arc<capture_registry::VideoProducerControl>,
    )>();
    let (tier_migrate_tx, mut tier_migrate_rx) =
        mpsc::unbounded_channel::<capture_registry::RenditionTier>();
    if !tools_only && capture_sub_opt.is_some() {
        capture_registry::CaptureRegistry::global().attach_migration_channel(
            0,
            active_tier,
            &peer.session_id,
            tier_migrate_tx.clone(),
        );
    }

    let mut force_idr_flag = producer_ctrl.force_idr.clone();
    let mut peer_protocol_v2 = producer_ctrl.peer_protocol_v2.clone();
    let mut peer_hw_cursor_passthrough = producer_ctrl.peer_hw_cursor_passthrough.clone();
    let mut resend_cursor_flag = producer_ctrl.resend_cursor.clone();
    let mut negotiated_codec = producer_ctrl.negotiated_codec.clone();
    let mut peer_hevc_444_decode = producer_ctrl.peer_hevc_444_decode.clone();
    let mut target_bitrate = producer_ctrl.target_bitrate.clone();
    let mut target_fps = producer_ctrl.target_fps.clone();
    let mut target_display = producer_ctrl.target_display.clone();
    let mut reload_capture_flag = producer_ctrl.reload_capture.clone();
    let mut force_reconfig_flag = producer_ctrl.force_reconfig.clone();
    let mut active_monitor_rect = producer_ctrl.active_monitor_rect.clone();
    let mut max_encode_w = producer_ctrl.max_encode_w.clone();
    let mut max_encode_h = producer_ctrl.max_encode_h.clone();
    let mut peer_max_w = producer_ctrl.peer_max_w.clone();
    let mut peer_max_h = producer_ctrl.peer_max_h.clone();
    let mut quality_intent_mode = producer_ctrl.quality_intent_mode.clone();
    let mut auto_quality_flag = producer_ctrl.auto_quality.clone();
    let user_fps_ceiling = Arc::new(AtomicU32::new(cfg.fps));
    let user_bitrate_ceiling = Arc::new(AtomicU32::new(cfg.bitrate_kbps));
    let base_bitrate_kbps = Arc::new(AtomicU32::new(start_kbps));
    let high_fidelity_mode = Arc::new(AtomicBool::new(false));
    let lock_on_exit = Arc::new(AtomicBool::new(false));
    let restore_mute_on_exit = Arc::new(AtomicBool::new(true));
    let privacy_mode_val = Arc::new(AtomicU32::new(if cfg.privacy_screen { 2 } else { 0 }));
    let mut show_native_cursor = producer_ctrl.show_native_cursor.clone();
    let mut user_scale_pct = producer_ctrl.user_scale_pct.clone();
    let mut stream_state_rx = producer_ctrl.stream_state_tx.subscribe();
    let mut cursor_rx = producer_ctrl.cursor_tx.subscribe();
    let mut cursor_rx_open = !tools_only;

    // v2.0 Single-Owner Process-Wide WASAPI AudioRegistry:
    // At most ONE WASAPI loopback thread + dual-codec (Opus/ADPCM) zero-copy fanout across all peers!
    let audio_sub_opt = if cfg.audio_enabled && !tools_only {
        let audio_reg = audio_registry::AudioRegistry::global();
        let sub = audio_reg.subscribe(
            peer.session_id.clone(),
            audio_registry::AudioCodecChoice::Adpcm,
        );
        if audio_reg.try_claim_capture_owner() {
            let reg_bg = audio_reg.clone();
            std::thread::spawn(move || {
                #[cfg(windows)]
                run_shared_win_audio_loop(reg_bg);
                #[cfg(not(windows))]
                reg_bg.release_capture_owner();
            });
        }
        Some(sub)
    } else {
        None
    };

    // Dedicated background thread for Win32 clipboard polling so OpenClipboard never stalls input/control!
    let (clip_out_tx, mut clip_out_rx) = mpsc::channel::<qlink_proto::control::ClipboardSync>(4);
    let (clip_in_tx, clip_in_rx) = std::sync::mpsc::channel::<qlink_proto::control::ClipboardSync>();
    let clip_thread = if cfg.clipboard_enabled && !tools_only {
        let clip_stop = stop.clone();
        let clip_dev_id = host_device_id.clone();
        let clip_perms = session_perms.clone();
        let clip_dir = cfg.clipboard_direction;
        let clip_block_sens = cfg.clipboard_block_sensitive;
        std::thread::Builder::new()
            .name("qlink-host-clipboard".into())
            .spawn(move || {
                let mut tracker = qlink_tools::clipboard::ClipboardTracker::new(clip_dev_id);
                tracker.set_direction(clip_dir);
                while !clip_stop.load(Ordering::Acquire) {
                    match clip_in_rx.recv_timeout(Duration::from_millis(250)) {
                        Ok(remote) => {
                            if clip_perms.is_controller()
                                && clip_perms.has_cap(qlink_proto::capability::CAP_CLIPBOARD)
                            {
                                if clip_block_sens
                                    && qlink_tools::clipboard::contains_sensitive_hint(&remote.text)
                                {
                                    tracing::warn!(
                                        "Blocked incoming sensitive clipboard payload on Host"
                                    );
                                } else {
                                    let _ = tracker.apply_remote(&remote);
                                }
                            }
                            continue;
                        }
                        Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => break,
                        Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {}
                    }
                    if clip_stop.load(Ordering::Acquire) {
                        break;
                    }
                    // Confirmed Product Rule + SEC-06: Both Controller role AND CAP_CLIPBOARD required!
                    if clip_perms.is_controller()
                        && clip_perms.has_cap(qlink_proto::capability::CAP_CLIPBOARD)
                    {
                        if let Some(local) = tracker.poll_local_change() {
                            if clip_block_sens
                                && qlink_tools::clipboard::contains_sensitive_hint(&local.text)
                            {
                                tracing::warn!(
                                    "Blocked outgoing sensitive clipboard payload on Host"
                                );
                            } else {
                                let _ = clip_out_tx.try_send(local);
                            }
                        }
                    }
                }
            })
            .ok()
    } else {
        drop(clip_out_tx);
        None
    };
    let mut last_fps_step = Instant::now();
    let mut last_local_step_down = Instant::now() - Duration::from_secs(5);
    let mut fps_down_since: Option<Instant> = None;
    let s2_anti_osc = qlink_media::sqc::anti_osc_enabled();
    let s4_weaknet_adapt = qlink_media::sqc::weaknet_adapt_enabled();
    let (mut last_path_switch_epoch, _) = peer.path_switch_state();
    let mut last_mux_switch_count = peer
        .mux_handle()
        .alias_snapshot()
        .map(|a| a.switch_count)
        .unwrap_or(0);
    let init_host_qpath = peer.conn.stats().path;
    let mut host_dl_prev_sent = init_host_qpath.sent_packets;
    let mut host_dl_prev_lost = init_host_qpath.lost_packets;
    let mut host_dl_win_sent: u64 = 0;
    let mut host_dl_win_lost: u64 = 0;
    let mut host_dl_win_start = Instant::now();
    let mut host_dl_loss_pct: f32 = 0.0;
    let mut host_dl_loss_valid = false;
    let mut host_dl_base_rtt_ms: f64 = 0.0;
    let mut fec_unrec_1s_win: std::collections::VecDeque<(Instant, u32)> =
        std::collections::VecDeque::with_capacity(8);
    let mut fec_boost_until: Option<Instant> = None;
    let mut manual_severe_streak: u8 = 0;
    let mut enc_bytes_win_start = Instant::now();
    let mut prev_total_enc_bytes = capture_registry::CaptureRegistry::global().total_encoded_bytes();
    let mut actual_enc_kbps: u32 = 0;

    // Dedicated async video datagram sender decoupled from control/input loop:
    // receives directly from the capture/encode worker via keyframe-priority FrameQueueRx!
    let video_sender = peer.video_sender();
    video_sender.set_rate_hints(start_kbps, cfg.fps);
    let video_sender_ctrl = video_sender.clone();
    let video_stop = stop.clone();
    let video_disp_idx = target_display.clone();
    let mut video_idr = force_idr_flag.clone();
    let mut video_producer_ctrl = producer_ctrl.clone();
    if let Ok(mut arb) = video_producer_ctrl.idr_arbiter.lock() {
        if initial_assigned_role == qlink_proto::control::SessionRole::Controller {
            arb.set_route(idr_route);
        }
    }
    let video_proto_v2 = peer_protocol_v2.clone();
    let video_target_bitrate = target_bitrate.clone();
    let video_target_fps = target_fps.clone();
    let video_perms = session_perms.clone();
    let video_mux = peer.mux_handle();
    let video_tx_task = tokio::spawn(async move {
        // Tools-only (file-transfer) sessions carry no media: exit immediately so the
        // connection is left entirely to the file stream.
        let Some(mut active_sub) = capture_sub_opt else {
            return;
        };
        if tools_only {
            return;
        }
        let mut timeline = WallClockTimeline::default();
        let mono_origin = Instant::now();
        let mut frame_id = 1u32;
        let mut dropping = false;
        let mut dropping_since: Option<Instant> = None;
        let mut sent_frames = 0u64;
        let mut last_backlog_idr = Instant::now() - Duration::from_secs(5);
        // Separate timer from `last_backlog_idr` so 300ms P-frame IDR watchdogs NEVER starve
        // extreme-queue heartbeat keyframes (fixes 19s livelock observed in 2.1.3-dev logs).
        let mut last_extreme_heartbeat_idr = Instant::now() - Duration::from_secs(5);
        let mut backlog_drop_streak = 0u32;
        let mut clean_pframes_since_drop = 0u32;
        let mut last_local_backoff = Instant::now() - Duration::from_secs(5);
        let mut tx_base_rtt_ms: f64 = 0.0;
        let mut high_q_since: Option<Instant> = None;
        let mut last_tx_path_epoch = video_sender.path_switch_epoch();
        let mut last_tx_mux_switches = video_mux
            .alias_snapshot()
            .map(|a| a.switch_count)
            .unwrap_or(0);
        let mut last_bp_level: u8 = 0;
        let mut bp_drain_tick = tokio::time::interval(Duration::from_millis(25));
        bp_drain_tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        loop {
            let ready = tokio::select! {
                biased;
                Some((new_sub, new_ctrl)) = sub_switch_rx.recv() => {
                    if video_perms.is_controller() && last_bp_level > 0 {
                        video_producer_ctrl
                            .tx_backpressure_level
                            .store(0, Ordering::Relaxed);
                        last_bp_level = 0;
                    }
                    active_sub = new_sub;
                    video_producer_ctrl = new_ctrl;
                    video_idr = video_producer_ctrl.force_idr.clone();
                    dropping = true;
                    dropping_since = Some(Instant::now());
                    video_idr.store(true, Ordering::Release);
                    last_backlog_idr = Instant::now();
                    continue;
                }
                // Break S2.2 encoder deadlock: while `last_bp_level > 0`, poll queue drain every 25ms
                // even when encoder is skipping frames so `tx_backpressure_level` clears immediately
                // once the send buffer drains instead of deadlocking at 0 FPS forever!
                _ = bp_drain_tick.tick(), if last_bp_level > 0 && video_perms.is_controller() => {
                    let q = video_sender.queued_bytes();
                    let lim = video_sender.backlog_limit().max(1);
                    let bp_level = compute_tx_backpressure_level(q, lim);
                    if bp_level != last_bp_level {
                        last_bp_level = bp_level;
                        video_producer_ctrl
                            .tx_backpressure_level
                            .store(bp_level, Ordering::Relaxed);
                    }
                    continue;
                }
                item = active_sub.rx.recv() => {
                    let Some(f) = item else { break };
                    f
                }
            };
            if video_stop.load(Ordering::Acquire) {
                break;
            }
            if !video_perms.has_cap(qlink_proto::capability::CAP_VIEW) {
                continue;
            }
            // Stage 2 S2.2: Publish Controller send-buffer backpressure level to pre-encode stage
            // so heavy network queuing skips raw frames BEFORE wasting GPU encode cycles (slow
            // non-Controller Viewers never throttle the shared rendition producer).
            if video_perms.is_controller() && capture_registry::queue_backpressure_enabled() {
                let q = video_sender.queued_bytes();
                let lim = video_sender.backlog_limit().max(1);
                let bp_level = compute_tx_backpressure_level(q, lim);
                last_bp_level = bp_level;
                video_producer_ctrl
                    .tx_backpressure_level
                    .store(bp_level, Ordering::Relaxed);
            }
            // Detect live path switch (P2P <-> Relay) so stale lower-RTT baseline from the old
            // path never falsely triggers `extreme_queue` on the new path!
            let cur_tx_epoch = video_sender.path_switch_epoch();
            let cur_tx_mux_sw = video_mux
                .alias_snapshot()
                .map(|a| a.switch_count)
                .unwrap_or(last_tx_mux_switches);
            if cur_tx_epoch != last_tx_path_epoch || cur_tx_mux_sw != last_tx_mux_switches {
                last_tx_path_epoch = cur_tx_epoch;
                last_tx_mux_switches = cur_tx_mux_sw;
                tx_base_rtt_ms = 0.0;
                high_q_since = None;
            }
            let age = ready.encoded_at.elapsed();
            if !ready.keyframe && age > Duration::from_millis(90) {
                if !dropping {
                    dropping_since = Some(Instant::now());
                }
                dropping = true;
                qlink_media::metrics::emit_decision_trace(
                    qlink_media::metrics::ControllerSource::BacklogGate,
                    qlink_media::metrics::DecisionParam::FrameDropped,
                    0.0,
                    age.as_secs_f64() * 1000.0,
                    "stale_encode_queue_age_gt_90ms",
                    qlink_media::metrics::DecisionContext {
                        rtt_ms: video_sender.rtt_ms(),
                        queued_bytes: video_sender.queued_bytes(),
                        backlog_limit: video_sender.backlog_limit(),
                        ..Default::default()
                    },
                );
                if last_backlog_idr.elapsed() >= Duration::from_millis(350) {
                    if video_producer_ctrl.request_idr_guarded(
                        video_perms.is_controller(),
                        qlink_media::idr::IdrReason::BacklogDrop,
                        Instant::now(),
                    ) {
                        last_backlog_idr = Instant::now();
                    }
                }
                continue;
            }
            // Real-time per-frame delay-gradient bandwidth guard & queue-drain gate (non-LAN):
            // compute queue severity BEFORE the P-frame IDR watchdog so `extreme_queue` never
            // spams 300ms IDRs that reset `last_backlog_idr` and livelock heartbeat keyframes!
            let tx_rtt_ms = video_sender.rtt_ms();
            if tx_rtt_ms.is_finite() && tx_rtt_ms > 0.0 {
                if tx_base_rtt_ms <= 0.0 || tx_rtt_ms < tx_base_rtt_ms {
                    tx_base_rtt_ms = tx_rtt_ms;
                } else if tx_rtt_ms < tx_base_rtt_ms * 1.5 && tx_base_rtt_ms < 600.0 {
                    // Track physical base RTT up to 600ms (overseas/proxy/satellite) while never
                    // letting multi-second congested queue RTTs poison `tx_base_rtt_ms`!
                    tx_base_rtt_ms = (tx_base_rtt_ms * 0.998 + tx_rtt_ms * 0.002).min(600.0);
                }
            }
            let tx_rtt_q = if tx_base_rtt_ms > 0.0 && tx_rtt_ms.is_finite() {
                (tx_rtt_ms - tx_base_rtt_ms).max(0.0)
            } else {
                0.0
            };
            let (severe_thresh_ms, extreme_thresh_ms) = compute_queue_rtt_thresholds(tx_base_rtt_ms);
            let severe_queue = !video_sender.is_lan() && tx_rtt_q >= severe_thresh_ms;
            let extreme_queue = !video_sender.is_lan() && tx_rtt_q >= extreme_thresh_ms;
            // After a skipped frame, every delta frame references missing data: wait for the IDR.
            // CRITICAL ANTI-DEADLOCK WATCHDOG: Because NVENC uses `NV_ENC_INFINITE_GOPLENGTH`,
            // if an earlier IDR was suppressed by `IdrArbiter` cooldown or itself dropped, Controller
            // keeps re-asserting `video_idr` every 300ms (or 1500ms during extreme queue so NVENC
            // never floods 4x bitrate while draining) while non-Controller obeys global >=1500ms gate.
            if dropping && !ready.keyframe {
                let stuck_ms = dropping_since
                    .map_or(0, |t| t.elapsed().as_millis() as u64);
                let idr_retry_cd = if extreme_queue {
                    Duration::from_millis(1500)
                } else {
                    Duration::from_millis(300)
                };
                if stuck_ms >= 180 && last_backlog_idr.elapsed() >= idr_retry_cd {
                    if video_perms.is_controller() {
                        last_backlog_idr = Instant::now();
                        video_idr.store(true, Ordering::Release);
                    } else if video_producer_ctrl.request_idr_guarded(
                        false,
                        qlink_media::idr::IdrReason::BacklogDrop,
                        Instant::now(),
                    ) {
                        last_backlog_idr = Instant::now();
                    }
                }
                continue;
            }
            if !video_sender.is_lan() {
                if tx_rtt_q >= 110.0 {
                    high_q_since.get_or_insert_with(Instant::now);
                } else if tx_rtt_q < 60.0 {
                    high_q_since = None;
                }
                let sustained_queue = high_q_since
                    .is_some_and(|t| t.elapsed() >= Duration::from_millis(500));
                if video_perms.is_controller() && (severe_queue || sustained_queue) {
                    let min_cd = if severe_queue {
                        Duration::from_millis(900)
                    } else {
                        Duration::from_millis(1400)
                    };
                    if last_local_backoff.elapsed() >= min_cd {
                        last_local_backoff = Instant::now();
                        if let Ok(mut sqc) = net_sqc_tx.lock() {
                            let cur_br = video_target_bitrate.load(Ordering::Relaxed);
                            let dec = sqc.on_send_pressure(tx_rtt_ms, if severe_queue { 3 } else { 0 }, Instant::now());
                            let bounded = dec.video_bitrate_kbps.clamp(1_000, cur_br.max(1_000));
                            if bounded < cur_br {
                                video_target_bitrate.store(bounded, Ordering::Relaxed);
                                video_sender.set_rate_hints(
                                    bounded,
                                    video_target_fps.load(Ordering::Relaxed),
                                );
                            }
                        }
                    }
                }
                // TRUE Queue-Drain Gate:
                // - Under `extreme_queue`, shed delta frames and pace heartbeat keyframes via
                //   independent `last_extreme_heartbeat_idr` (>=1.5s) so the stream always stays
                //   alive and never livelocks while draining the bottleneck FIFO.
                if extreme_queue {
                    if !dropping {
                        dropping_since = Some(Instant::now());
                    }
                    dropping = true;
                    if !(ready.keyframe
                        && last_extreme_heartbeat_idr.elapsed() >= Duration::from_millis(1500))
                    {
                        continue;
                    }
                    last_extreme_heartbeat_idr = Instant::now();
                } else if severe_queue && !ready.keyframe {
                    if !dropping {
                        dropping_since = Some(Instant::now());
                    }
                    dropping = true;
                    continue;
                }
            }
            let meta = FrameMeta {
                codec: ready.codec,
                display_index: video_disp_idx.load(Ordering::Relaxed) as u8,
                frame_id,
                rtp_ts_90k: timeline.stamp(ready.encoded_at),
                keyframe: ready.keyframe,
                new_frame: true,
            };
            let v2 = qlink_media::fec::FrameTelemetryV2 {
                protocol_v2: video_proto_v2.load(Ordering::Acquire),
                extra_flags: ready.extra_flags,
                cap_delta_10us: ready.cap_delta_10us,
                enc_delta_10us: ready.enc_delta_10us,
                send_ts_ms_low: (mono_origin.elapsed().as_millis() & 0xFFFF) as u16,
                session_clock_us: (mono_origin.elapsed().as_micros() & 0xFFFF_FFFF) as u32,
            };
            match video_sender
                .send_video_frame_v2_paced(&ready.data, meta, v2)
                .await
            {
                Ok(0) => {
                    if !dropping {
                        dropping_since = Some(Instant::now());
                    }
                    dropping = true;
                    clean_pframes_since_drop = 0;
                    backlog_drop_streak = backlog_drop_streak.saturating_add(1);
                    let idr_allowed = video_producer_ctrl.request_idr_guarded(
                        video_perms.is_controller(),
                        qlink_media::idr::IdrReason::BacklogDrop,
                        Instant::now(),
                    );
                    // Never starve Controller recovery if `dropping` has already been active >250ms;
                    // non-Controller Viewers remain strictly bounded by global >=1500ms IdrArbiter (QLK-033).
                    if idr_allowed {
                        last_backlog_idr = Instant::now();
                    } else if video_perms.is_controller()
                        && last_backlog_idr.elapsed() >= Duration::from_millis(300)
                    {
                        last_backlog_idr = Instant::now();
                        video_idr.store(true, Ordering::Release);
                    }
                    // M4: Route backlog streak pressure through `NetSqc` (Controller only so slow viewers
                    // never degrade Controller's shared rendition bitrate!).
                    if video_perms.is_controller()
                        && !video_sender.is_lan()
                        && backlog_drop_streak >= 2
                        && last_local_backoff.elapsed() >= Duration::from_millis(800)
                    {
                        last_local_backoff = Instant::now();
                        let streak = backlog_drop_streak;
                        backlog_drop_streak = 0;
                        if let Ok(mut sqc) = net_sqc_tx.lock() {
                            let cur_br = video_target_bitrate.load(Ordering::Relaxed);
                            let dec = sqc.on_send_pressure(video_sender.rtt_ms(), streak, Instant::now());
                            let bounded = dec.video_bitrate_kbps.clamp(800, cur_br.max(800));
                            if bounded < cur_br {
                                video_target_bitrate.store(bounded, Ordering::Relaxed);
                                video_sender.set_rate_hints(
                                    bounded,
                                    video_target_fps.load(Ordering::Relaxed),
                                );
                            }
                        }
                    }
                    // Do not advance `frame_id` when 0 shards were transmitted; otherwise the
                    // viewer's `is_contiguous_next()` observes permanent frame_id holes!
                    continue;
                }
                Ok(_) => {
                    dropping = false;
                    dropping_since = None;
                    if ready.keyframe {
                        last_extreme_heartbeat_idr = Instant::now();
                        video_producer_ctrl.notify_idr_emitted(tx_rtt_ms, Instant::now());
                    }
                    // Require >=15 consecutive clean P-frames (~250ms@60fps) before clearing
                    // `backlog_drop_streak`: a single P1 riding on post-IDR grace must NEVER mask
                    // a chronic `IDR -> P1(grace) -> P2(drop)` overload loop!
                    if !ready.keyframe {
                        clean_pframes_since_drop = clean_pframes_since_drop.saturating_add(1);
                        if clean_pframes_since_drop >= 15 {
                            backlog_drop_streak = 0;
                        }
                    }
                    sent_frames += 1;
                    if sent_frames == 1 || sent_frames % 120 == 0 {
                        tracing::info!(
                            capture_encode_ms = ready.encoded_at.duration_since(ready.capture_started).as_secs_f64() * 1000.0,
                            queue_ms = age.as_secs_f64() * 1000.0,
                            capture_to_send_ms = ready.capture_started.elapsed().as_secs_f64() * 1000.0,
                            "Video pipeline sample (excludes network transit and client display)"
                        );
                    }
                },
                Err(_) => {
                    video_stop.store(true, Ordering::Release);
                    break;
                }
            }
            frame_id = frame_id.wrapping_add(1);
        }
        // Always clear Controller backpressure on session exit so the next session never inherits bp=2!
        if video_perms.is_controller() {
            video_producer_ctrl
                .tx_backpressure_level
                .store(0, Ordering::Relaxed);
        }
    });

    // Dedicated async audio sender decoupled from serve_peer's biased select! loop:
    // uses high-priority (+8) ordered STREAM_AUDIO_V2 when negotiated, falling back to datagrams for legacy Viewers.
    let audio_sender = peer.audio_sender();
    let audio_stop_tx = stop.clone();
    let audio_perms = session_perms.clone();
    let audio_tx_task = tokio::spawn(async move {
        let Some(mut audio_sub) = audio_sub_opt else {
            return;
        };
        while let Some(pkt) = audio_sub.rx.recv().await {
            if audio_stop_tx.load(Ordering::Acquire) {
                break;
            }
            if !audio_perms.has_cap(qlink_proto::capability::CAP_SYSTEM_AUDIO) {
                continue;
            }
            let _ = audio_sender.send_audio_packet(pkt.kind, pkt.seq, pkt.timestamp_48k, &pkt.data);
        }
    });

    let peer_session_id = peer.session_id.clone();
    let cached_displays_json = Arc::new(std::sync::Mutex::new(
        serde_json::to_string(&system_ops::enumerate_displays()).unwrap_or_else(|_| "[]".into()),
    ));
    let build_host_status =
        |st_now: &ActiveStreamState, ctrl: &capture_registry::VideoProducerControl| {
            let displays_json = cached_displays_json
                .lock()
                .map(|g| g.clone())
                .unwrap_or_else(|_| "[]".into());
            let cap_mode = ctrl
                .capture_mode_label
                .lock()
                .map(|g| g.clone())
                .unwrap_or_else(|_| "DXGI".into());
            let role_snap = session_hub::HostSessionHub::global().snapshot_for(&peer_session_id);
            let vdd_snap = qlink_vdd::VirtualDisplayManager::global().status_snapshot();
            qlink_proto::control::HostStatus {
                auth_accepted: true,
                auth_message: "ok".into(),
                privacy_screen_active: privacy.is_active(),
                host_muted: host_muted_flag.load(Ordering::Acquire),
                gamepad_driver_ready: gamepad_ready_flag.load(Ordering::Acquire),
                displays_json,
                active_display: ctrl.target_display.load(Ordering::Relaxed),
                capture_mode: cap_mode,
                codec_name: if st_now.codec_name.is_empty() {
                    "H264".into()
                } else {
                    st_now.codec_name.clone()
                },
                privacy_mode: privacy_mode_val.load(Ordering::Relaxed),
                supports_fast_mouse: true,
                active_fps: st_now.fps,
                active_bitrate_kbps: st_now.bitrate_kbps,
                active_width: st_now.width,
                active_height: st_now.height,
                encoder_name: st_now.encoder_name.clone(),
                encoder_hw: st_now.encoder_hw,
                protocol_version: 2,
                supports_hw_cursor_passthrough: true,
                supports_fast_input_v2: true,
                hw_cursor_omitted_active: ctrl.hw_cursor_omitted_active.load(Ordering::Acquire),
            assigned_role: role_snap.role,
            active_controller_id: role_snap.controller_device_id,
            viewer_count: role_snap.viewer_count,
            privacy_wallpaper: privacy.wallpaper_id(),
            capabilities: Some(qlink_proto::control::NegotiatedCapabilities {
                protocol_ver: qlink_proto::capability::UNIFIED_CAP_PROTOCOL_VER,
                supports_final_frame_ack: false,
                bulk: Some(local_policy.host_bulk_caps),
                requested_preset: local_policy.local_preset as i32,
                granted_caps_mask: session_perms.caps(),
                grant_epoch: session_perms.epoch(),
                hw_low_latency_decode: false,
            }),
            vdd_status: vdd_snap.status.as_str().into(),
            vdd_backend: vdd_snap.backend.as_str().into(),
            vdd_solo_active: vdd_snap.solo_mode_active,
            degradation_notice: ctrl
                .degradation_notice
                .lock()
                .map(|g| g.clone())
                .unwrap_or_default(),
        }
    };

    // Push initial HostStatus & authoritative RoleUpdate immediately on connect
    qlink_media::diagnostics::dev_telemetry().emit(
        "INFO",
        "CONNECTED",
        "session.lifecycle",
        "peer_connected",
        "ok",
        0,
        "",
        &peer.session_id,
        &serde_json::json!({
            "viewer": peer.viewer_device_id,
            "route": peer.path.route.label(),
            "remote_addr": peer.conn.remote_address().to_string(),
            "tools_only": tools_only,
            "rtt_ms": peer.rtt_ms(),
            "hotspot_link": peer.path.hotspot_link,
            "is_ipv6": peer.conn.remote_address().is_ipv6(),
            "won_peer_addr": peer.path.peer_addr.to_string(),
        })
        .to_string(),
    );
    qlink_media::diagnostics::record_diag(
        qlink_media::diagnostics::DiagCategory::PathSwitch,
        "host_peer_connected",
        format!(
            "viewer={} route={} remote={} rtt={:.1}ms tools_only={}",
            peer.viewer_device_id,
            peer.path.route.label(),
            peer.conn.remote_address(),
            peer.rtt_ms(),
            tools_only
        ),
    );
    {
        let st_now = stream_state_rx.borrow().clone();
        let _ = peer
            .send_control(qlink_proto::control::ControlMessage {
                seq: ctrl_seq,
                ts_ms: 0,
                payload: Some(ControlPayload::HostStatus(build_host_status(&st_now, &producer_ctrl))),
            })
            .await;
        ctrl_seq = ctrl_seq.wrapping_add(1);
        let _ = peer
            .send_control(qlink_proto::control::ControlMessage {
                seq: ctrl_seq,
                ts_ms: 0,
                payload: Some(ControlPayload::RoleUpdate(initial_role_update)),
            })
            .await;
        ctrl_seq = ctrl_seq.wrapping_add(1);
    }

    loop {
        if stop.load(Ordering::Acquire) {
            break;
        }
        let next_ctrl = if let Some(early) = early_controls.pop_front() {
            Some(early)
        } else {
            tokio::select! {
                biased;
                Ok(()) = fast_mouse_rx.changed() => {
                    if let Some((seq, mx, my)) = *fast_mouse_rx.borrow_and_update() {
                        if !session_perms.is_controller()
                            || !session_perms.has_cap(qlink_proto::capability::CAP_CONTROL)
                        {
                            session_perms.record_rejected();
                            continue;
                        }
                        if let Ok(rect) = active_monitor_rect.lock() {
                            if rect.2 > 0 && rect.3 > 0 {
                                input_worker.set_monitor(*rect);
                            }
                        }
                        input_worker.push_fast_mouse(seq, mx, my);
                        producer_ctrl.mark_input_activity();
                    }
                    continue;
                }
                Some(fast_ev) = fast_input_rx.recv() => {
                    let is_gamepad = matches!(fast_ev.event, Some(qlink_proto::control::InputKind::Gamepad(_)));
                    let req_cap = if is_gamepad {
                        qlink_proto::capability::CAP_GAMEPAD
                    } else {
                        qlink_proto::capability::CAP_CONTROL
                    };
                    if !session_perms.is_controller() || !session_perms.has_cap(req_cap) {
                        session_perms.record_rejected();
                        tracing::warn!(
                            viewer = %peer.viewer_device_id,
                            rejected_ops = session_perms.rejected_count(),
                            "Blocked Viewer fast-input injection at Host protocol layer (INP-16/SEC-06)"
                        );
                        continue;
                    }
                    if let Some(qlink_proto::control::InputKind::Gamepad(ref g)) = fast_ev.event {
                        if cfg.gamepad_enabled {
                            let _ = gamepad_tx.send(g.clone());
                        }
                    } else {
                        if let Ok(rect) = active_monitor_rect.lock() {
                            if rect.2 > 0 && rect.3 > 0 {
                                input_worker.set_monitor(*rect);
                            }
                        }
                        input_worker.push_discrete(fast_ev);
                        producer_ctrl.mark_input_activity();
                    }
                    continue;
                }
                Some(target_tier) = tier_migrate_rx.recv(), if !tools_only => {
                    // QLK-032: High rendition upgraded to HEVC/AV1 or 4:4:4; seamlessly migrate
                    // this incompatible non-Controller Viewer to Low(H.264) without black screen!
                    if target_tier == capture_registry::RenditionTier::Low
                        && active_tier == capture_registry::RenditionTier::High
                        && !session_perms.is_controller()
                        && capture_registry::tier_auto_migrate_enabled()
                    {
                        let cap_reg = capture_registry::CaptureRegistry::global();
                        cap_reg.unsubscribe(0, capture_registry::RenditionTier::High, &peer.session_id);
                        if let Ok((low_sub, low_ctrl, spawn_low)) = cap_reg.subscribe_with_producer(
                            0,
                            capture_registry::RenditionTier::Low,
                            VideoCodec::H264,
                            peer.session_id.clone(),
                            false,
                            || {
                                capture_registry::VideoProducerControl::new(
                                    cfg.fps.min(60),
                                    start_kbps.min(6_000),
                                    cfg.max_width.min(1920),
                                    cfg.max_height.min(1080),
                                    true,
                                    cfg.prefer_hw,
                                    VideoCodec::H264,
                                )
                            },
                        ) {
                            active_tier = capture_registry::RenditionTier::Low;
                            producer_ctrl = low_ctrl.clone();
                            force_idr_flag = producer_ctrl.force_idr.clone();
                            peer_protocol_v2 = producer_ctrl.peer_protocol_v2.clone();
                            peer_hw_cursor_passthrough = producer_ctrl.peer_hw_cursor_passthrough.clone();
                            resend_cursor_flag = producer_ctrl.resend_cursor.clone();
                            negotiated_codec = producer_ctrl.negotiated_codec.clone();
                            peer_hevc_444_decode = producer_ctrl.peer_hevc_444_decode.clone();
                            target_bitrate = producer_ctrl.target_bitrate.clone();
                            target_fps = producer_ctrl.target_fps.clone();
                            target_display = producer_ctrl.target_display.clone();
                            reload_capture_flag = producer_ctrl.reload_capture.clone();
                            force_reconfig_flag = producer_ctrl.force_reconfig.clone();
                            active_monitor_rect = producer_ctrl.active_monitor_rect.clone();
                            max_encode_w = producer_ctrl.max_encode_w.clone();
                            max_encode_h = producer_ctrl.max_encode_h.clone();
                            peer_max_w = producer_ctrl.peer_max_w.clone();
                            peer_max_h = producer_ctrl.peer_max_h.clone();
                            quality_intent_mode = producer_ctrl.quality_intent_mode.clone();
                            auto_quality_flag = producer_ctrl.auto_quality.clone();
                            show_native_cursor = producer_ctrl.show_native_cursor.clone();
                            user_scale_pct = producer_ctrl.user_scale_pct.clone();
                            stream_state_rx = producer_ctrl.stream_state_tx.subscribe();
                            cursor_rx = producer_ctrl.cursor_tx.subscribe();
                            let _ = sub_switch_tx.send((low_sub, low_ctrl.clone()));
                            if spawn_low {
                                let reg_bg = cap_reg.clone();
                                let ctrl_bg = low_ctrl;
                                let cfg_bg = cfg.clone();
                                std::thread::spawn(move || {
                                    #[cfg(windows)]
                                    run_win_capture_encode_loop(
                                        cfg_bg,
                                        reg_bg,
                                        0,
                                        capture_registry::RenditionTier::Low,
                                        ctrl_bg,
                                        worker_route_lan,
                                        worker_route_metered,
                                    );
                                    #[cfg(not(windows))]
                                    {
                                        let _ = (cfg_bg, worker_route_lan, worker_route_metered);
                                        reg_bg.force_release_producer(
                                            0,
                                            capture_registry::RenditionTier::Low,
                                            &ctrl_bg,
                                        );
                                    }
                                });
                            }
                            force_idr_flag.store(true, Ordering::Release);
                            let st_now = stream_state_rx.borrow().clone();
                            let _ = peer
                                .send_control(qlink_proto::control::ControlMessage {
                                    seq: ctrl_seq,
                                    ts_ms: 0,
                                    payload: Some(ControlPayload::HostStatus(build_host_status(
                                        &st_now,
                                        &producer_ctrl,
                                    ))),
                                })
                                .await;
                            ctrl_seq = ctrl_seq.wrapping_add(1);
                            tracing::info!(
                                session_id = %peer.session_id,
                                "QLK-032: auto-migrated incompatible Viewer from High to Low(H.264)"
                            );
                        }
                    }
                    continue;
                }
                Ok(()) = role_rx.changed() => {
                    let upd = role_rx.borrow_and_update().clone();
                    let _ = peer
                        .send_control(qlink_proto::control::ControlMessage {
                            seq: ctrl_seq,
                            ts_ms: 0,
                            payload: Some(ControlPayload::RoleUpdate(upd)),
                        })
                        .await;
                    ctrl_seq = ctrl_seq.wrapping_add(1);
                    let st_now = stream_state_rx.borrow().clone();
                    let _ = peer
                        .send_control(qlink_proto::control::ControlMessage {
                            seq: ctrl_seq,
                            ts_ms: 0,
                            payload: Some(ControlPayload::HostStatus(build_host_status(&st_now, &producer_ctrl))),
                        })
                        .await;
                    ctrl_seq = ctrl_seq.wrapping_add(1);
                    continue;
                }
                ctrl = peer.recv_control() => ctrl,
                Ok(()) = stream_state_rx.changed() => {
                    let st_now = stream_state_rx.borrow_and_update().clone();
                    let _ = peer
                        .send_control(qlink_proto::control::ControlMessage {
                            seq: ctrl_seq,
                            ts_ms: 0,
                            payload: Some(ControlPayload::HostStatus(build_host_status(&st_now, &producer_ctrl))),
                        })
                        .await;
                    ctrl_seq = ctrl_seq.wrapping_add(1);
                    continue;
                }
                Some(rumble) = rumble_rx.recv() => {
                    if session_perms.is_controller() {
                        let msg = qlink_proto::control::ControlMessage {
                            seq: ctrl_seq,
                            ts_ms: 0,
                            payload: Some(ControlPayload::Rumble(rumble)),
                        };
                        ctrl_seq = ctrl_seq.wrapping_add(1);
                        let _ = peer.send_control(msg).await;
                    }
                    continue;
                }
                res = cursor_rx.recv(), if cursor_rx_open => {
                    match res {
                        Ok(cursor_shape) => {
                            let msg = qlink_proto::control::ControlMessage {
                                seq: ctrl_seq,
                                ts_ms: 0,
                                payload: Some(ControlPayload::Cursor(cursor_shape)),
                            };
                            ctrl_seq = ctrl_seq.wrapping_add(1);
                            let _ = peer.send_control(msg).await;
                        }
                        Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => {}
                        Err(tokio::sync::broadcast::error::RecvError::Closed) => {
                            cursor_rx_open = false;
                        }
                    }
                    continue;
                }
                Some(clip) = clip_out_rx.recv(), if cfg.clipboard_enabled => {
                    // S1: Outbound Host clipboard requires `CAP_CLIPBOARD`.
                    if session_perms.has_cap(qlink_proto::capability::CAP_CLIPBOARD) {
                        let msg = qlink_proto::control::ControlMessage {
                            seq: ctrl_seq,
                            ts_ms: 0,
                            payload: Some(ControlPayload::Clipboard(clip)),
                        };
                        ctrl_seq = ctrl_seq.wrapping_add(1);
                        let _ = peer.send_control(msg).await;
                    }
                    continue;
                }
            }
        };
        let Some(msg) = next_ctrl else { break };
        match msg.payload {
                    Some(ControlPayload::Hello(h)) => {
                        let v2 = true;
                        let cap_reg = capture_registry::CaptureRegistry::global();
                        let can_mutate_producer = session_perms.is_controller()
                            || cap_reg.subscriber_count(0, active_tier) <= 1;
                        let prev_v2 = peer_protocol_v2.load(Ordering::Acquire);
                        let cap_444 = v2 && h.hevc_444_decode;
                        peer_hevc_444_cap.store(cap_444, Ordering::Release);
                        let want_444 = cap_444 && user_allow_444.load(Ordering::Relaxed);
                        let prev_444 = peer_hevc_444_decode.load(Ordering::Acquire);
                        if can_mutate_producer {
                            peer_protocol_v2.store(v2, Ordering::Release);
                            if h.max_width >= 640 && h.max_height >= 360 {
                                let pw = peer_max_w.swap(h.max_width, Ordering::AcqRel);
                                let ph = peer_max_h.swap(h.max_height, Ordering::AcqRel);
                                if pw != h.max_width || ph != h.max_height {
                                    force_reconfig_flag.store(true, Ordering::Release);
                                }
                            }
                            peer_hevc_444_decode.store(want_444, Ordering::Release);
                            peer_hw_cursor_passthrough
                                .store(v2 && h.supports_hw_cursor_passthrough, Ordering::Release);
                        }
                        peer_supports_opus.store(h.supports_opus_audio, Ordering::Release);
                        if !tools_only && cfg.audio_enabled {
                            audio_registry::AudioRegistry::global().update_codec(
                                &peer.session_id,
                                if h.supports_opus_audio {
                                    audio_registry::AudioCodecChoice::Opus
                                } else {
                                    audio_registry::AudioCodecChoice::Adpcm
                                },
                            );
                        }
                        if v2 && h.supports_hw_cursor_passthrough {
                            resend_cursor_flag.store(true, Ordering::Release);
                        }
                        let req_role = qlink_proto::control::SessionRole::try_from(h.requested_role)
                            .unwrap_or(qlink_proto::control::SessionRole::Unspecified);
                        if let Some(role_upd) = session_hub::HostSessionHub::global()
                            .apply_hello_metadata(&peer.session_id, &h.sender_name, req_role)
                        {
                            emit_host_sessions_event();
                            let _ = peer
                                .send_control(qlink_proto::control::ControlMessage {
                                    seq: ctrl_seq,
                                    ts_ms: 0,
                                    payload: Some(ControlPayload::RoleUpdate(role_upd)),
                                })
                                .await;
                            ctrl_seq = ctrl_seq.wrapping_add(1);
                        }
                        // S1: Re-evaluate Host-local capability policy against client's Hello capabilities
                        // (client can only narrow, never widen; run revocation cleanup hooks if narrowed).
                        let live_role = qlink_proto::control::SessionRole::try_from(
                            session_hub::HostSessionHub::global()
                                .snapshot_for(&peer.session_id)
                                .role,
                        )
                        .unwrap_or(qlink_proto::control::SessionRole::Viewer);
                        if let Ok(hello_grant) = local_policy.evaluate_session_grant(
                            live_role,
                            tools_only,
                            bound_primary.is_some(),
                            bound_primary.as_ref().map(|(_, caps)| *caps),
                            h.capabilities.as_ref(),
                        ) {
                            let (_ep, revoked) = session_perms.update_capabilities(
                                hello_grant.granted_caps_mask,
                                live_role == qlink_proto::control::SessionRole::Controller,
                            );
                            if (revoked & qlink_proto::capability::CAP_CONTROL) != 0 {
                                input_worker.release_all();
                            }
                            if (revoked & qlink_proto::capability::CAP_GAMEPAD) != 0
                                && cfg.gamepad_enabled
                            {
                                let _ = gamepad_tx
                                    .send(qlink_proto::control::GamepadState::default());
                            }
                            if (revoked & qlink_proto::capability::CAP_PRIVACY) != 0
                                && privacy.is_active()
                            {
                                privacy.set_enabled(false);
                                privacy_mode_val.store(0, Ordering::Relaxed);
                                let _ = system_ops::wake_monitor();
                            }
                        }
                        #[cfg(windows)]
                        let picked_codec = {
                            let viewer_codecs: Vec<qlink_win_codec::codec::VideoCodecKind> = h
                                .codecs
                                .iter()
                                .filter_map(|&c| {
                                    qlink_win_codec::codec::VideoCodecKind::from_wire_u8(c as u8)
                                })
                                .collect();
                            let viewer_supports_hevc = viewer_codecs
                                .contains(&qlink_win_codec::codec::VideoCodecKind::Hevc);
                            let is_ctrl_live =
                                live_role == qlink_proto::control::SessionRole::Controller;
                            cap_reg.update_subscriber_caps(
                                0,
                                active_tier,
                                &peer.session_id,
                                is_ctrl_live,
                                viewer_supports_hevc,
                                cap_444,
                            );
                            let can_mutate_now = is_ctrl_live
                                || cap_reg.subscriber_count(0, active_tier) <= 1;
                            if can_mutate_now {
                                let best = qlink_win_codec::codec::negotiate_best_codec(
                                    host_supported_hw_encoders(),
                                    &viewer_codecs,
                                );
                                let proto_c = match best {
                                    qlink_win_codec::codec::VideoCodecKind::Hevc => VideoCodec::H265,
                                    qlink_win_codec::codec::VideoCodecKind::Av1 => VideoCodec::Av1,
                                    qlink_win_codec::codec::VideoCodecKind::H264 => VideoCodec::H264,
                                };
                                if active_tier == capture_registry::RenditionTier::High {
                                    let migrated = cap_reg.upgrade_high_and_notify_incompatible(
                                        0,
                                        proto_c,
                                        want_444,
                                        &peer.session_id,
                                    );
                                    if !migrated.is_empty() {
                                        tracing::info!(
                                            codec = best.label(),
                                            chroma_444 = want_444,
                                            migrated_viewers = ?migrated,
                                            "QLK-032: triggered auto-migration of incompatible Viewers to Low(H.264)"
                                        );
                                    }
                                } else {
                                    cap_reg.update_rendition_codec(0, active_tier, proto_c);
                                }
                                let prev = negotiated_codec.swap(best.to_wire_u8(), Ordering::AcqRel);
                                if prev != best.to_wire_u8() || prev_v2 != v2 || prev_444 != want_444 {
                                    force_reconfig_flag.store(true, Ordering::Release);
                                }
                                best.label()
                            } else {
                                // QLK-032: Production call to `choose_tier_for_viewer_caps` — routes
                                // incompatible H.264 / 4:2:0 Viewers seamlessly to Low(H.264) without
                                // degrading Controller's High HEVC/4:4:4 rendition!
                                let (chosen_tier, _chosen_codec) = cap_reg.choose_tier_for_viewer_caps(
                                    0,
                                    false,
                                    viewer_supports_hevc,
                                    cap_444,
                                );
                                if !tools_only
                                    && active_tier == capture_registry::RenditionTier::High
                                    && chosen_tier == capture_registry::RenditionTier::Low
                                {
                                    cap_reg.unsubscribe(0, capture_registry::RenditionTier::High, &peer.session_id);
                                    if let Ok((low_sub, low_ctrl, spawn_low)) = cap_reg.subscribe_with_producer(
                                        0,
                                        capture_registry::RenditionTier::Low,
                                        VideoCodec::H264,
                                        peer.session_id.clone(),
                                        false,
                                        || {
                                            capture_registry::VideoProducerControl::new(
                                                cfg.fps.min(60),
                                                start_kbps.min(6_000),
                                                cfg.max_width.min(1920),
                                                cfg.max_height.min(1080),
                                                true,
                                                cfg.prefer_hw,
                                                VideoCodec::H264,
                                            )
                                        },
                                    ) {
                                        active_tier = capture_registry::RenditionTier::Low;
                                        producer_ctrl = low_ctrl.clone();
                                        force_idr_flag = producer_ctrl.force_idr.clone();
                                        peer_protocol_v2 = producer_ctrl.peer_protocol_v2.clone();
                                        peer_hw_cursor_passthrough = producer_ctrl.peer_hw_cursor_passthrough.clone();
                                        resend_cursor_flag = producer_ctrl.resend_cursor.clone();
                                        negotiated_codec = producer_ctrl.negotiated_codec.clone();
                                        peer_hevc_444_decode = producer_ctrl.peer_hevc_444_decode.clone();
                                        target_bitrate = producer_ctrl.target_bitrate.clone();
                                        target_fps = producer_ctrl.target_fps.clone();
                                        target_display = producer_ctrl.target_display.clone();
                                        reload_capture_flag = producer_ctrl.reload_capture.clone();
                                        force_reconfig_flag = producer_ctrl.force_reconfig.clone();
                                        active_monitor_rect = producer_ctrl.active_monitor_rect.clone();
                                        max_encode_w = producer_ctrl.max_encode_w.clone();
                                        max_encode_h = producer_ctrl.max_encode_h.clone();
                                        peer_max_w = producer_ctrl.peer_max_w.clone();
                                        peer_max_h = producer_ctrl.peer_max_h.clone();
                                        quality_intent_mode = producer_ctrl.quality_intent_mode.clone();
                                        auto_quality_flag = producer_ctrl.auto_quality.clone();
                                        show_native_cursor = producer_ctrl.show_native_cursor.clone();
                                        user_scale_pct = producer_ctrl.user_scale_pct.clone();
                                        stream_state_rx = producer_ctrl.stream_state_tx.subscribe();
                                        cursor_rx = producer_ctrl.cursor_tx.subscribe();
                                        let _ = sub_switch_tx.send((low_sub, low_ctrl.clone()));
                                        if spawn_low {
                                            let reg_bg = cap_reg.clone();
                                            let ctrl_bg = low_ctrl;
                                            let cfg_bg = cfg.clone();
                                            std::thread::spawn(move || {
                                                run_win_capture_encode_loop(
                                                    cfg_bg,
                                                    reg_bg,
                                                    0,
                                                    capture_registry::RenditionTier::Low,
                                                    ctrl_bg,
                                                    worker_route_lan,
                                                    worker_route_metered,
                                                );
                                            });
                                        }
                                    }
                                    "H264"
                                } else {
                                    qlink_win_codec::codec::VideoCodecKind::from_wire_u8(
                                        negotiated_codec.load(Ordering::Acquire),
                                    )
                                    .unwrap_or(qlink_win_codec::codec::VideoCodecKind::H264)
                                    .label()
                                }
                            }
                        };
                        #[cfg(not(windows))]
                        let picked_codec = {
                            if prev_v2 != v2 || prev_444 != want_444 {
                                force_reconfig_flag.store(true, Ordering::Release);
                            }
                            "H264"
                        };
                        force_idr_flag.store(true, Ordering::Release);
                        tracing::info!(
                            client = %h.client_version,
                            platform = %h.platform,
                            protocol_version = h.protocol_version,
                            negotiated_codec = picked_codec,
                            hevc_444_peer = want_444,
                            viewer_codecs = ?h.codecs,
                            hw_cursor = h.supports_hw_cursor_passthrough,
                            nv12_srv = h.supports_nv12_srv_shader,
                            fast_input_v2 = h.supports_fast_input_v2,
                            "Negotiated Viewer capabilities"
                        );
                        let st_now = stream_state_rx.borrow().clone();
                        let _ = peer
                            .send_control(qlink_proto::control::ControlMessage {
                                seq: ctrl_seq,
                                ts_ms: 0,
                                payload: Some(ControlPayload::HostStatus(build_host_status(&st_now, &producer_ctrl))),
                            })
                            .await;
                        ctrl_seq = ctrl_seq.wrapping_add(1);
                    }
                    Some(ControlPayload::Input(ev)) => {
                        if let Some(qlink_proto::control::InputKind::Gamepad(ref g)) = ev.event {
                            if !session_perms.is_controller()
                                || !session_perms.check_cap(
                                    qlink_proto::capability::CAP_GAMEPAD,
                                    None,
                                    "gamepad_input_denied",
                                )
                            {
                                continue;
                            }
                            if cfg.gamepad_enabled {
                                let _ = gamepad_tx.send(g.clone());
                            }
                        } else {
                            if !session_perms.is_controller()
                                || !session_perms.check_cap(
                                    qlink_proto::capability::CAP_CONTROL,
                                    None,
                                    "control_input_denied",
                                )
                            {
                                continue;
                            }
                            if let Ok(rect) = active_monitor_rect.lock() {
                                if rect.2 > 0 && rect.3 > 0 {
                                    input_worker.set_monitor(*rect);
                                }
                            }
                            input_worker.push_discrete(ev);
                            producer_ctrl.mark_input_activity();
                        }
                    }
                    Some(ControlPayload::HostCommand(cmd)) => {
                        use qlink_proto::control::HostActionKind;
                        let action_kind =
                            HostActionKind::try_from(cmd.action).unwrap_or(HostActionKind::Unspecified);
                        let cap_ok = match qlink_proto::capability::required_cap_for_host_action(action_kind) {
                            Some(req_cap) => {
                                session_perms.is_controller()
                                    && session_perms.check_cap(
                                        req_cap,
                                        None,
                                        "host_command_capability_denied",
                                    )
                            }
                            None => {
                                // Unspecified permits:
                                // (1) Controller-only quality/bitrate hints (`M-37`)
                                // (2) Ctrl+Alt+Del (`sys:cad`) gated by `CAP_CTRL_ALT_DEL` (`M-38`)
                                // All other unmapped action IDs are default-denied.
                                if cmd.action == HostActionKind::Unspecified as i32 && cmd.arg == "sys:cad" {
                                    session_perms.check_cap(
                                        qlink_proto::capability::CAP_CTRL_ALT_DEL,
                                        None,
                                        "cad_command_denied",
                                    )
                                } else {
                                    cmd.action == HostActionKind::Unspecified as i32
                                        && session_perms.is_controller()
                                        && (cmd.arg.starts_with("quality:")
                                            || cmd.arg.trim().parse::<u32>().is_ok())
                                        && session_perms.check_cap(
                                            qlink_proto::capability::CAP_VIEW,
                                            None,
                                            "quality_command_view_denied",
                                        )
                                }
                            }
                        };
                        if !cap_ok {
                            continue;
                        }
                        match action_kind {
                            HostActionKind::LockWorkstation => {
                                let _ = qlink_advanced::lock_screen::lock_workstation();
                            }
                            HostActionKind::SetPrivacyScreen => {
                                // SEC-11: Block covert black-screen / privacy-screen activation for external non-same-account assist.
                                if cmd.enabled && !peer.same_account {
                                    tracing::warn!(viewer = %peer.viewer_device_id, "Blocked SetPrivacyScreen for non-same-account external assist (SEC-11)");
                                    record_security_audit_event(
                                        "covert_privacy_screen_blocked",
                                        &peer.session_id,
                                        &peer.viewer_device_id,
                                        false,
                                        "denied SetPrivacyScreen(true) for external assist",
                                    );
                                    continue;
                                }
                                let wp_arg = cmd.arg.trim();
                                if !wp_arg.is_empty() {
                                    let norm = set_global_privacy_wallpaper(wp_arg);
                                    privacy.set_wallpaper(&norm);
                                }
                                privacy.set_enabled(cmd.enabled);
                                privacy_mode_val.store(if cmd.enabled { 2 } else { 0 }, Ordering::Relaxed);
                                if !cmd.enabled {
                                    let _ = system_ops::wake_monitor();
                                }
                                record_security_audit_event(
                                    "set_privacy_screen",
                                    &peer.session_id,
                                    &peer.viewer_device_id,
                                    peer.same_account,
                                    &format!("enabled={}", cmd.enabled),
                                );
                                qlink_media::diagnostics::dev_telemetry().emit(
                                    "INFO",
                                    "CONNECTED",
                                    "feature.control",
                                    "privacy_screen",
                                    "ok",
                                    0,
                                    "",
                                    &peer.session_id,
                                    &serde_json::json!({ "enabled": cmd.enabled, "wallpaper": wp_arg }).to_string(),
                                );
                            }
                            HostActionKind::SetHostMute => {
                                // SEC-11: Block covert physical speaker muting for external non-same-account assist.
                                if cmd.enabled && !peer.same_account {
                                    tracing::warn!(viewer = %peer.viewer_device_id, "Blocked SetHostMute for non-same-account external assist (SEC-11)");
                                    record_security_audit_event(
                                        "covert_mute_blocked",
                                        &peer.session_id,
                                        &peer.viewer_device_id,
                                        false,
                                        "denied SetHostMute(true) for external assist",
                                    );
                                    continue;
                                }
                                let _ = mute_tx.send(MuteCmd::SetMute(cmd.enabled));
                                record_security_audit_event(
                                    "set_host_mute",
                                    &peer.session_id,
                                    &peer.viewer_device_id,
                                    peer.same_account,
                                    &format!("muted={}", cmd.enabled),
                                );
                                qlink_media::diagnostics::dev_telemetry().emit(
                                    "INFO",
                                    "CONNECTED",
                                    "feature.control",
                                    "host_mute",
                                    "ok",
                                    0,
                                    "",
                                    &peer.session_id,
                                    &serde_json::json!({ "muted": cmd.enabled }).to_string(),
                                );
                            }
                            HostActionKind::SendWol => {
                                let (mac, bcast) = match cmd.arg.split_once('@') {
                                    Some((m, a)) => (m, a.parse().ok()),
                                    None => (cmd.arg.as_str(), None),
                                };
                                if let Err(e) = qlink_advanced::wol::send_magic_packet(mac, bcast) {
                                    tracing::warn!(error = %e, arg = %cmd.arg, "Relayed WoL failed");
                                }
                            }
                            HostActionKind::Reboot => {
                                tracing::info!("Executing remote reboot request from Viewer");
                                let _ = system_ops::reboot_host();
                            }
                            HostActionKind::Shutdown => {
                                tracing::info!("Executing remote shutdown request from Viewer");
                                let _ = system_ops::shutdown_host();
                            }
                            HostActionKind::TurnOffMonitor => {
                                if cmd.enabled && !peer.same_account {
                                    tracing::warn!(viewer = %peer.viewer_device_id, "Blocked TurnOffMonitor for non-same-account external assist (SEC-11)");
                                    record_security_audit_event(
                                        "covert_monitor_off_blocked",
                                        &peer.session_id,
                                        &peer.viewer_device_id,
                                        false,
                                        "denied TurnOffMonitor(true) for external assist",
                                    );
                                    continue;
                                }
                                privacy_mode_val.store(if cmd.enabled { 1 } else { 0 }, Ordering::Relaxed);
                                if cmd.enabled {
                                    // Enable crash-safe blank overlay as well so laptop/virtual panels that ignore SC_MONITORPOWER still blank locally
                                    privacy.set_enabled(true);
                                    let _ = system_ops::turn_off_monitor();
                                } else {
                                    privacy.set_enabled(false);
                                    let _ = system_ops::wake_monitor();
                                }
                            }
                            HostActionKind::OpenTaskManager => {
                                let _ = system_ops::open_task_manager();
                            }
                            HostActionKind::SetRestoreMuteOnExit => {
                                restore_mute_on_exit.store(cmd.enabled, Ordering::Relaxed);
                                let _ = mute_tx.send(MuteCmd::SetRestoreOnExit(cmd.enabled));
                            }
                            HostActionKind::SetLockOnExit => {
                                lock_on_exit.store(cmd.enabled, Ordering::Relaxed);
                            }
                            HostActionKind::SwitchDisplay => {
                                if let Ok(idx) = cmd.arg.trim().parse::<u32>() {
                                    let prev = target_display.swap(idx, Ordering::AcqRel);
                                    if prev != idx {
                                        reload_capture_flag.store(true, Ordering::Release);
                                    }
                                    force_idr_flag.store(true, Ordering::Release);
                                    if let Ok(mut g) = cached_displays_json.lock() {
                                        *g = serde_json::to_string(&system_ops::enumerate_displays())
                                            .unwrap_or_else(|_| "[]".into());
                                    }
                                }
                            }
                            HostActionKind::SetResolution => {
                                // Run synchronous Windows `ChangeDisplaySettingsExW` on a blocking thread
                                // so the QUIC control/input/telemetry event loop NEVER stalls 400-1200ms!
                                let trimmed = cmd.arg.trim().to_string();
                                let restore_req = if trimmed.eq_ignore_ascii_case("restore") || trimmed.eq_ignore_ascii_case("follow") {
                                    Some(target_display.load(Ordering::Relaxed))
                                } else if let Some((idx_s, rest)) = trimmed.split_once(':') {
                                    if rest.trim().eq_ignore_ascii_case("restore") || rest.trim().eq_ignore_ascii_case("follow") {
                                        idx_s.trim().parse::<u32>().ok()
                                    } else {
                                        None
                                    }
                                } else {
                                    None
                                };
                                let applied_res = if let Some(idx) = restore_req {
                                    tokio::task::spawn_blocking(move || {
                                        system_ops::restore_display_resolution(idx)
                                            .map(|(w, h)| (idx, w, h, system_ops::enumerate_displays()))
                                    })
                                    .await
                                    .ok()
                                } else {
                                    match system_ops::parse_resolution_arg(&trimmed) {
                                        Ok((idx, w, h)) => {
                                            tokio::task::spawn_blocking(move || {
                                                system_ops::apply_display_resolution(idx, w, h)
                                                    .map(|(aw, ah)| (idx, aw, ah, system_ops::enumerate_displays()))
                                            })
                                            .await
                                            .ok()
                                        }
                                        Err(e) => {
                                            tracing::warn!(error = %e, arg = %cmd.arg, "invalid SetResolution arg");
                                            None
                                        }
                                    }
                                };
                                if let Some(Ok((idx, aw, ah, fresh_displays))) = applied_res {
                                    tracing::info!(display = idx, width = aw, height = ah, "Applied display resolution cleanly");
                                    target_display.store(idx, Ordering::Relaxed);
                                    reload_capture_flag.store(true, Ordering::Release);
                                    force_idr_flag.store(true, Ordering::Release);
                                    let fresh_json = serde_json::to_string(&fresh_displays)
                                        .unwrap_or_else(|_| "[]".into());
                                    if let Ok(mut g) = cached_displays_json.lock() {
                                        *g = fresh_json;
                                    }
                                    // Immediately push FULL HostStatus (never `..Default::default()`, which wipes
                                    // `supports_fast_mouse`, `active_width/height`, `host_muted`, and glitches Viewer UI!).
                                    let st_now = stream_state_rx.borrow().clone();
                                    let _ = peer
                                        .send_control(qlink_proto::control::ControlMessage {
                                            seq: ctrl_seq,
                                            ts_ms: 0,
                                            payload: Some(ControlPayload::HostStatus(
                                                build_host_status(&st_now, &producer_ctrl),
                                            )),
                                        })
                                        .await;
                                    ctrl_seq = ctrl_seq.wrapping_add(1);
                                } else if let Some(Err(e)) = applied_res {
                                    tracing::warn!(error = %e, arg = %cmd.arg, "SetResolution failed");
                                }
                            }
                            HostActionKind::LaunchApp => {
                                record_security_audit_event(
                                    "launch_app",
                                    &peer.session_id,
                                    &peer.viewer_device_id,
                                    peer.same_account,
                                    &format!("target={}", cmd.arg),
                                );
                                if let Err(e) = system_ops::launch_quick_app(&cmd.arg) {
                                    tracing::warn!(error = %e, arg = %cmd.arg, "launch_quick_app rejected/failed");
                                }
                            }
                            HostActionKind::SetCursorVisible => {
                                show_native_cursor.store(cmd.enabled, Ordering::Relaxed);
                            }
                            HostActionKind::ReleaseAllInput => {
                                input_worker.release_all();
                            }
                            HostActionKind::CreateVirtualDisplay => {
                                match qlink_vdd::CreateVirtualDisplayReq::parse_arg(&cmd.arg) {
                                    Ok(mut req) => {
                                        // Solo Virtual Display (Hardware Privacy) requires same_account + CAP_PRIVACY
                                        // in addition to CAP_DISPLAY_SETTINGS (SEC-11).
                                        if req.mode == qlink_vdd::VirtualDisplayMode::Solo
                                            && (!peer.same_account
                                                || !session_perms.check_cap(
                                                    qlink_proto::capability::CAP_PRIVACY,
                                                    None,
                                                    "vdd_solo_privacy_denied",
                                                ))
                                        {
                                            tracing::warn!(
                                                "Solo Virtual Display downgraded to Extend (CAP_PRIVACY not granted)"
                                            );
                                            req.mode = qlink_vdd::VirtualDisplayMode::Extend;
                                        }
                                        let created = tokio::task::spawn_blocking(move || {
                                            let outcome = qlink_vdd::VirtualDisplayManager::global()
                                                .create_virtual_display(req)?;
                                            let displays = system_ops::enumerate_displays();
                                            let new_idx = displays
                                                .iter()
                                                .find(|d| {
                                                    d.monitor_uid == outcome.display.monitor_uid
                                                        || (!outcome.display.gdi_device_name.is_empty()
                                                            && d.device_name == outcome.display.gdi_device_name)
                                                })
                                                .or_else(|| displays.iter().rev().find(|d| d.is_virtual))
                                                .map(|d| d.index)
                                                .unwrap_or(0);
                                            // Ensure Windows applies requested exact mode on backends like Parsec VDD.
                                            let _ = system_ops::apply_display_resolution(
                                                new_idx,
                                                outcome.display.width,
                                                outcome.display.height,
                                            );
                                            let fresh_displays = system_ops::enumerate_displays();
                                            let final_idx = fresh_displays
                                                .iter()
                                                .find(|d| d.monitor_uid == outcome.display.monitor_uid)
                                                .map(|d| d.index)
                                                .unwrap_or(new_idx);
                                            Ok::<_, anyhow::Error>((final_idx, fresh_displays, outcome))
                                        })
                                        .await;
                                        match created {
                                            Ok(Ok((new_idx, fresh_displays, outcome))) => {
                                                tracing::info!(
                                                    uid = %outcome.display.monitor_uid,
                                                    display_idx = new_idx,
                                                    converge_ms = outcome.converge_ms,
                                                    "Switched Host capture to newly created Qlink Virtual Super Display"
                                                );
                                                target_display.store(new_idx, Ordering::Relaxed);
                                                reload_capture_flag.store(true, Ordering::Release);
                                                force_idr_flag.store(true, Ordering::Release);
                                                let fresh_json = serde_json::to_string(&fresh_displays)
                                                    .unwrap_or_else(|_| "[]".into());
                                                if let Ok(mut g) = cached_displays_json.lock() {
                                                    *g = fresh_json;
                                                }
                                                let st_now = stream_state_rx.borrow().clone();
                                                let _ = peer
                                                    .send_control(qlink_proto::control::ControlMessage {
                                                        seq: ctrl_seq,
                                                        ts_ms: 0,
                                                        payload: Some(ControlPayload::HostStatus(
                                                            build_host_status(&st_now, &producer_ctrl),
                                                        )),
                                                    })
                                                    .await;
                                                ctrl_seq = ctrl_seq.wrapping_add(1);
                                            }
                                            Ok(Err(e)) => {
                                                tracing::warn!(error = %e, "CreateVirtualDisplay failed");
                                            }
                                            Err(e) => {
                                                tracing::warn!(error = %e, "CreateVirtualDisplay task join failed");
                                            }
                                        }
                                    }
                                    Err(e) => {
                                        tracing::warn!(error = %e, arg = %cmd.arg, "invalid CreateVirtualDisplay arg");
                                    }
                                }
                            }
                            HostActionKind::DestroyVirtualDisplay => {
                                let target_arg = cmd.arg.trim().to_string();
                                let destroyed = tokio::task::spawn_blocking(move || {
                                    let count = qlink_vdd::VirtualDisplayManager::global()
                                        .destroy_virtual_display(&target_arg)?;
                                    let fresh_displays = system_ops::enumerate_displays();
                                    Ok::<_, anyhow::Error>((count, fresh_displays))
                                })
                                .await;
                                if let Ok(Ok((count, fresh_displays))) = destroyed {
                                    tracing::info!(removed = count, "Destroyed Qlink Virtual Super Display(s)");
                                    let safe_idx = fresh_displays
                                        .iter()
                                        .find(|d| d.is_primary)
                                        .or_else(|| fresh_displays.first())
                                        .map(|d| d.index)
                                        .unwrap_or(0);
                                    target_display.store(safe_idx, Ordering::Relaxed);
                                    reload_capture_flag.store(true, Ordering::Release);
                                    force_idr_flag.store(true, Ordering::Release);
                                    let fresh_json = serde_json::to_string(&fresh_displays)
                                        .unwrap_or_else(|_| "[]".into());
                                    if let Ok(mut g) = cached_displays_json.lock() {
                                        *g = fresh_json;
                                    }
                                    let st_now = stream_state_rx.borrow().clone();
                                    let _ = peer
                                        .send_control(qlink_proto::control::ControlMessage {
                                            seq: ctrl_seq,
                                            ts_ms: 0,
                                            payload: Some(ControlPayload::HostStatus(
                                                build_host_status(&st_now, &producer_ctrl),
                                            )),
                                        })
                                        .await;
                                    ctrl_seq = ctrl_seq.wrapping_add(1);
                                }
                            }
                            HostActionKind::ConfigureVirtualDisplay => {
                                match qlink_vdd::ConfigureVirtualDisplayReq::parse_arg(&cmd.arg) {
                                    Ok(mut req) => {
                                        if req.mode == Some(qlink_vdd::VirtualDisplayMode::Solo)
                                            && (!peer.same_account
                                                || !session_perms.check_cap(
                                                    qlink_proto::capability::CAP_PRIVACY,
                                                    None,
                                                    "vdd_solo_privacy_denied",
                                                ))
                                        {
                                            req.mode = Some(qlink_vdd::VirtualDisplayMode::Extend);
                                        }
                                        let updated = tokio::task::spawn_blocking(move || {
                                            let d = qlink_vdd::VirtualDisplayManager::global()
                                                .configure_virtual_display(req)?;
                                            if let Some(idx) = system_ops::find_display_index_by_uid(&d.monitor_uid) {
                                                let _ = system_ops::apply_display_resolution(idx, d.width, d.height);
                                            }
                                            let fresh_displays = system_ops::enumerate_displays();
                                            let final_idx = fresh_displays
                                                .iter()
                                                .find(|x| x.monitor_uid == d.monitor_uid)
                                                .map(|x| x.index)
                                                .unwrap_or(0);
                                            Ok::<_, anyhow::Error>((final_idx, fresh_displays))
                                        })
                                        .await;
                                        if let Ok(Ok((idx, fresh_displays))) = updated {
                                            target_display.store(idx, Ordering::Relaxed);
                                            reload_capture_flag.store(true, Ordering::Release);
                                            force_idr_flag.store(true, Ordering::Release);
                                            let fresh_json = serde_json::to_string(&fresh_displays)
                                                .unwrap_or_else(|_| "[]".into());
                                            if let Ok(mut g) = cached_displays_json.lock() {
                                                *g = fresh_json;
                                            }
                                            let st_now = stream_state_rx.borrow().clone();
                                            let _ = peer
                                                .send_control(qlink_proto::control::ControlMessage {
                                                    seq: ctrl_seq,
                                                    ts_ms: 0,
                                                    payload: Some(ControlPayload::HostStatus(
                                                        build_host_status(&st_now, &producer_ctrl),
                                                    )),
                                                })
                                                .await;
                                            ctrl_seq = ctrl_seq.wrapping_add(1);
                                        }
                                    }
                                    Err(e) => {
                                        tracing::warn!(error = %e, arg = %cmd.arg, "invalid ConfigureVirtualDisplay arg");
                                    }
                                }
                            }
                            HostActionKind::Unspecified => {
                                // Dynamic quality/FPS/bitrate/auto/scale command from Viewer settings drawer:
                                // e.g. arg = "quality:auto=0,fps=60,bitrate=14000,chroma=420,scale=100"
                                // or shorthand numeric kbps e.g. "8000"
                                if let Some(_rest) = cmd.arg.strip_prefix("quality:") {
                                    // Shared parser: every field is optional, so a Viewer that only
                                    // changed the frame rate sends only `fps=` and the Host leaves
                                    // every other parameter untouched.
                                    let delta = qlink_proto::quality::parse_quality_command(&cmd.arg);
                                    let prev_auto = auto_quality_flag.load(Ordering::Relaxed);
                                    let prev_hf = high_fidelity_mode.load(Ordering::Relaxed);
                                    let _prev_fps = target_fps.load(Ordering::Relaxed);
                                    let prev_scale = user_scale_pct.load(Ordering::Relaxed);
                                    let prev_br = target_bitrate.load(Ordering::Relaxed);
                                    let prev_cap_w = max_encode_w.load(Ordering::Acquire);
                                    let prev_cap_h = max_encode_h.load(Ordering::Acquire);
                                    let mut switched_to_auto = false;
                                    if let Some(is_auto) = delta.auto {
                                        auto_quality_flag.store(is_auto, Ordering::Relaxed);
                                        if is_auto && !prev_auto {
                                            switched_to_auto = true;
                                            let route_init = if peer.path.route.is_lan() {
                                                tuning_profile.lan_startup_bitrate_kbps(
                                                    max_encode_w.load(Ordering::Acquire).min(3840),
                                                    max_encode_h.load(Ordering::Acquire).min(2160),
                                                )
                                            } else if peer.path.route.is_relay() {
                                                3_500
                                            } else {
                                                6_000
                                            };
                                            if let Ok(mut sqc) = net_sqc.lock() {
                                                sqc.sync_manual_bitrate(route_init);
                                            }
                                            base_bitrate_kbps.store(route_init, Ordering::Relaxed);
                                            user_bitrate_ceiling.store(50_000, Ordering::Relaxed);
                                            producer_ctrl.manual_bitrate_ceiling.store(0, Ordering::Relaxed);
                                            target_bitrate.store(route_init, Ordering::Relaxed);
                                            if use_legacy_governor {
                                                peer.on_manual_bitrate_change(route_init);
                                            }
                                        }
                                    }
                                    if let Some(f) = delta.fps {
                                        user_fps_ceiling.store(f, Ordering::Relaxed);
                                        target_fps.store(f, Ordering::Relaxed);
                                        // Never let a stale PowerSave (30fps) intent silently
                                        // clamp an explicit higher FPS selection back down!
                                        let cur_mode = quality_intent_mode.load(Ordering::Acquire);
                                        if cur_mode == qlink_proto::control::QualityIntentMode::PowerSave as u8 && f > 30 {
                                            quality_intent_mode.store(
                                                qlink_proto::control::QualityIntentMode::Auto as u8,
                                                Ordering::Release,
                                            );
                                        }
                                    }
                                    // An explicit bitrate must NEVER pin Auto mode: in Auto the Governor
                                    // owns the bitrate, and honouring an echoed value here is what used
                                    // to lock the session to the startup bitrate.
                                    let mut explicit_bitrate = false;
                                    if let Some(br) = delta.bitrate {
                                        if delta.auto != Some(true) {
                                            explicit_bitrate = true;
                                            base_bitrate_kbps.store(br, Ordering::Relaxed);
                                        }
                                    }
                                    let mut explicit_chroma = false;
                                    if let Some(want_c444) = delta.chroma_444 {
                                        explicit_chroma = true;
                                        high_fidelity_mode.store(want_c444, Ordering::Relaxed);
                                        user_allow_444.store(want_c444, Ordering::Relaxed);
                                        // VID-08 + R13 + QLK-032: toggle HEVC 4:4:4 dynamically while migrating
                                        // any incompatible 4:2:0-only Viewers on High to Low(H.264).
                                        let eff_444 =
                                            want_c444 && peer_hevc_444_cap.load(Ordering::Acquire);
                                        peer_hevc_444_decode.store(eff_444, Ordering::Release);
                                        if active_tier == capture_registry::RenditionTier::High {
                                            let cap_reg = capture_registry::CaptureRegistry::global();
                                            let cur_high = cap_reg
                                                .active_high_codec(0)
                                                .unwrap_or(VideoCodec::H264);
                                            let _ = cap_reg.upgrade_high_and_notify_incompatible(
                                                0,
                                                cur_high,
                                                eff_444,
                                                &peer.session_id,
                                            );
                                        }
                                    }
                                    if let Some(sc) = delta.scale {
                                        user_scale_pct.store(sc, Ordering::Relaxed);
                                    }
                                    let requested_444 = high_fidelity_mode.load(Ordering::Relaxed);
                                    let chroma_changed = explicit_chroma && (requested_444 != prev_hf);
                                    let is_auto = auto_quality_flag.load(Ordering::Relaxed);
                                    if explicit_bitrate || chroma_changed {
                                        let base = base_bitrate_kbps.load(Ordering::Relaxed);
                                        let effective = if requested_444 {
                                            base.saturating_mul(135) / 100
                                        } else {
                                            base
                                        }
                                        .clamp(1000, 50_000);
                                        let route_safe_effective = if peer.path.route.is_relay() {
                                            effective.min(10_000)
                                        } else {
                                            effective
                                        };
                                        user_bitrate_ceiling.store(route_safe_effective, Ordering::Relaxed);
                                        producer_ctrl.manual_bitrate_ceiling.store(route_safe_effective, Ordering::Relaxed);
                                        let is_startup_sync =
                                            peer.session_elapsed() < Duration::from_secs(3);
                                        if !is_auto || !prev_auto || chroma_changed {
                                            // During the initial 3s connect sync on non-LAN, cap the first
                                            // burst to <= 4.5 Mbps (Relay/Hotspot <= 3 Mbps) so startup IDRs
                                            // never flood uplink buffers. After 3s, honor explicit manual
                                            // quality switches immediately on both Desktop and Mobile!
                                            let next_target = if peer.path.route.is_lan() || !is_startup_sync {
                                                route_safe_effective
                                            } else if peer.path.route.is_relay() || peer.path.hotspot_link {
                                                route_safe_effective.min(3_000)
                                            } else {
                                                route_safe_effective.min(4_500)
                                            };
                                            target_bitrate.store(next_target, Ordering::Relaxed);
                                            if !is_startup_sync {
                                                if use_legacy_governor {
                                                    peer.on_manual_bitrate_change(next_target);
                                                }
                                                if let Ok(mut sqc) = net_sqc.lock() {
                                                    sqc.sync_manual_bitrate(next_target);
                                                }
                                            }
                                        } else if peer.path.route.is_lan() {
                                            target_bitrate.fetch_max(route_safe_effective, Ordering::Relaxed);
                                            if let Ok(mut sqc) = net_sqc.lock() {
                                                sqc.sync_manual_bitrate(target_bitrate.load(Ordering::Relaxed));
                                            }
                                        } else if !is_startup_sync && !prev_auto {
                                            let br_sync = target_bitrate.load(Ordering::Relaxed);
                                            if use_legacy_governor {
                                                peer.on_manual_bitrate_change(br_sync);
                                            }
                                            if let Ok(mut sqc) = net_sqc.lock() {
                                                sqc.sync_manual_bitrate(br_sync);
                                            }
                                        }
                                    }
                                    let br_now = target_bitrate.load(Ordering::Relaxed);
                                    let fps_now = target_fps.load(Ordering::Relaxed);
                                    let scale_pct = user_scale_pct.load(Ordering::Relaxed);
                                    // Respect configured resolution ceiling (default 3840x2160) without silently
                                    // overriding explicit CLI `--max-width/--max-height` or triggering a spurious
                                    // encoder rebuild on the Viewer's initial sync!
                                    let (cap_w, cap_h) = (cfg.max_width, cfg.max_height);
                                    max_encode_w.store(cap_w, Ordering::Release);
                                    max_encode_h.store(cap_h, Ordering::Release);
                                    // Avoid redundant encoder rebuild + double/triple IDR burst when Viewer's
                                    // initial `sync_live_session_prefs` echoes already-active stream parameters!
                                    let bitrate_changed = br_now != prev_br || switched_to_auto;
                                    let stream_params_changed = scale_pct != prev_scale
                                        || chroma_changed
                                        || cap_w != prev_cap_w
                                        || cap_h != prev_cap_h;
                                    // Trigger `force_reconfig_flag` on explicit quality/bitrate change too:
                                    // Native NVENC ignores it when `instant_bitrate_reconfig` is true (<1ms),
                                    // while Media Foundation MFTs (which silently ignore `ICodecAPI::SetValue`)
                                    // cleanly rebuild once so Smooth / HD / Original / 4K actually take effect!
                                    if stream_params_changed || bitrate_changed {
                                        force_reconfig_flag.store(true, Ordering::Release);
                                        if stream_params_changed {
                                            force_idr_flag.store(true, Ordering::Release);
                                        }
                                    }
                                    video_sender_ctrl.set_rate_hints(br_now, fps_now);
                                    qlink_media::diagnostics::dev_telemetry().emit(
                                        "INFO",
                                        "CONNECTED",
                                        "media.quality",
                                        "quality_command",
                                        "ok",
                                        0,
                                        "",
                                        &peer.session_id,
                                        &serde_json::json!({
                                            "arg": cmd.arg,
                                            "auto": is_auto,
                                            "fps": fps_now,
                                            "bitrate_kbps": br_now,
                                            "scale_pct": scale_pct,
                                            "chroma_444": requested_444,
                                            "reconfig": stream_params_changed || bitrate_changed,
                                        })
                                        .to_string(),
                                    );
                                    tracing::info!(
                                        auto = is_auto,
                                        fps = fps_now,
                                        bitrate_kbps = br_now,
                                        high_fidelity = requested_444,
                                        scale_pct,
                                        cap_w,
                                        cap_h,
                                        reconfig = stream_params_changed,
                                        "Applied live stream quality update from Viewer"
                                    );
                                } else if cmd.arg.trim().eq_ignore_ascii_case("sys:cad") {
                                    let invoked = system_ops::send_ctrl_alt_del();
                                    tracing::info!(invoked, "Processed remote Ctrl+Alt+Del (SendSAS) request");
                                } else if let Ok(br) = cmd.arg.trim().parse::<u32>() {
                                    let clamped = br.clamp(1000, 50_000);
                                    auto_quality_flag.store(false, Ordering::Relaxed);
                                    base_bitrate_kbps.store(clamped, Ordering::Relaxed);
                                    user_bitrate_ceiling.store(clamped, Ordering::Relaxed);
                                    producer_ctrl.manual_bitrate_ceiling.store(clamped, Ordering::Relaxed);
                                    target_bitrate.store(clamped, Ordering::Relaxed);
                                    if use_legacy_governor {
                                        peer.on_manual_bitrate_change(clamped);
                                    }
                                    if let Ok(mut sqc) = net_sqc.lock() {
                                        sqc.sync_manual_bitrate(clamped);
                                    }
                                    video_sender_ctrl.set_rate_hints(clamped, target_fps.load(Ordering::Relaxed));
                                    force_reconfig_flag.store(true, Ordering::Release);
                                    force_idr_flag.store(true, Ordering::Release);
                                    qlink_media::diagnostics::dev_telemetry().emit(
                                        "INFO",
                                        "CONNECTED",
                                        "media.quality",
                                        "manual_bitrate",
                                        "ok",
                                        0,
                                        "",
                                        &peer.session_id,
                                        &serde_json::json!({ "bitrate_kbps": clamped }).to_string(),
                                    );
                                }
                            }
                        }
                        let st_now = stream_state_rx.borrow().clone();
                        let _ = peer
                            .send_control(qlink_proto::control::ControlMessage {
                                seq: ctrl_seq,
                                ts_ms: 0,
                                payload: Some(ControlPayload::HostStatus(build_host_status(&st_now, &producer_ctrl))),
                            })
                            .await;
                        ctrl_seq = ctrl_seq.wrapping_add(1);
                    }
                    Some(ControlPayload::BindBulk(bb)) => {
                        if !tools_only {
                            tracing::warn!(
                                viewer = %peer.viewer_device_id,
                                "Ignored BindBulk on non-bulk interactive connection"
                            );
                            continue;
                        }
                        if let Some((active_sid, active_caps)) =
                            session_hub::HostSessionHub::global()
                                .active_primary_session_for(&peer.viewer_device_id)
                        {
                            let valid_sid = bb.session_id == active_sid;
                            let sig_ok = qlink_net::identity::extract_peer_ed25519_pubkey(&peer.conn)
                                .is_some_and(|pk| {
                                    qlink_net::identity::verify_bind_bulk_signature(
                                        &pk,
                                        &bb.session_id,
                                        &bb.nonce,
                                        &bb.ed25519_sig,
                                    )
                                });
                            if valid_sid && sig_ok {
                                let bulk_caps = active_caps
                                    & (qlink_proto::capability::CAP_FILE_DOWNLOAD
                                        | qlink_proto::capability::CAP_FILE_UPLOAD
                                        | qlink_proto::capability::CAP_TERMINAL
                                        | qlink_proto::capability::CAP_PORT_FORWARD);
                                session_perms.update_capabilities(bulk_caps, false);
                                tracing::info!(
                                    viewer = %peer.viewer_device_id,
                                    primary_sid = %active_sid,
                                    bulk_caps = format_args!("0x{:04x}", bulk_caps),
                                    "M3 qlink-bulk/2 bound to primary session capability epoch"
                                );
                                let st_now = stream_state_rx.borrow().clone();
                                let _ = peer
                                    .send_control(qlink_proto::control::ControlMessage {
                                        seq: ctrl_seq,
                                        ts_ms: 0,
                                        payload: Some(ControlPayload::HostStatus(
                                            build_host_status(&st_now, &producer_ctrl),
                                        )),
                                    })
                                    .await;
                                ctrl_seq = ctrl_seq.wrapping_add(1);
                            } else {
                                tracing::warn!(
                                    viewer = %peer.viewer_device_id,
                                    claimed_sid = %bb.session_id,
                                    "Rejected invalid BindBulk session binding"
                                );
                            }
                        }
                    }
                    Some(ControlPayload::QualityIntent(qi)) => {
                        if !session_perms.check_cap(
                            qlink_proto::capability::CAP_VIEW,
                            None,
                            "quality_intent_view_denied",
                        ) {
                            continue;
                        }
                        if !session_perms.is_controller()
                            && capture_registry::CaptureRegistry::global().subscriber_count(0, active_tier) > 1
                        {
                            continue;
                        }
                        let qi_mode = qi.mode.clamp(0, 3) as u8;
                        quality_intent_mode.store(qi_mode, Ordering::Release);
                        let is_auto = qi.manual_bitrate_kbps == 0;
                        let prev_auto = auto_quality_flag.swap(is_auto, Ordering::Release);
                        if qi.max_fps >= 15 {
                            let mut f = qi.max_fps.clamp(15, 144);
                            if qi_mode == qlink_proto::control::QualityIntentMode::PowerSave as u8 {
                                f = f.min(30);
                            }
                            user_fps_ceiling.store(f, Ordering::Relaxed);
                            target_fps.store(f, Ordering::Relaxed);
                        } else if qi_mode == qlink_proto::control::QualityIntentMode::PowerSave as u8 {
                            target_fps.store(30, Ordering::Relaxed);
                        }
                        if qi.manual_scale_pct >= 25 {
                            user_scale_pct.store(qi.manual_scale_pct.clamp(25, 100), Ordering::Relaxed);
                        } else if is_auto {
                            user_scale_pct.store(100, Ordering::Relaxed);
                        }
                        // Only enable HEVC 4:4:4 when explicitly requested by Viewer (`qi.allow_444 == true`).
                        // Never silently hijack 32M/45M 4:2:0 presets into 4:4:4!
                        let auto_444 = qi.allow_444;
                        high_fidelity_mode.store(auto_444, Ordering::Relaxed);
                        user_allow_444.store(auto_444, Ordering::Relaxed);
                        let eff_444 = auto_444 && peer_hevc_444_cap.load(Ordering::Acquire);
                        peer_hevc_444_decode.store(eff_444, Ordering::Release);
                        if active_tier == capture_registry::RenditionTier::High {
                            let cap_reg = capture_registry::CaptureRegistry::global();
                            let cur_high =
                                cap_reg.active_high_codec(0).unwrap_or(VideoCodec::H264);
                            let _ = cap_reg.upgrade_high_and_notify_incompatible(
                                0,
                                cur_high,
                                eff_444,
                                &peer.session_id,
                            );
                        }
                        if !is_auto {
                            let br = qi.manual_bitrate_kbps.clamp(1_000, 50_000);
                            base_bitrate_kbps.store(br, Ordering::Relaxed);
                            user_bitrate_ceiling.store(br, Ordering::Relaxed);
                            producer_ctrl.manual_bitrate_ceiling.store(br, Ordering::Relaxed);
                            // On non-LAN startup (<3s), cap initial rate safely to <=4.5 Mbps (Relay <=3 Mbps)
                            // so a saved 35M Original preset NEVER blasts 39 Mbps into a weak 5G uplink on frame 1!
                            // Governor will ramp smoothly up to `user_bitrate_ceiling` as soon as the link proves clean.
                            let is_startup_sync = peer.session_elapsed() < Duration::from_secs(3);
                            let init_br = if peer.path.route.is_lan() || !is_startup_sync {
                                if peer.path.route.is_relay() { br.min(10_000) } else { br }
                            } else if peer.path.route.is_relay() || peer.path.hotspot_link {
                                br.min(3_000)
                            } else {
                                br.min(4_500)
                            };
                            let effective_init = if let Ok(mut sqc) = net_sqc.lock() {
                                sqc.sync_manual_bitrate_respecting_congestion(
                                    init_br,
                                    peer.path.route.is_lan(),
                                )
                            } else {
                                init_br
                            };
                            target_bitrate.store(effective_init, Ordering::Relaxed);
                            if use_legacy_governor {
                                peer.on_manual_bitrate_change(effective_init);
                            }
                            video_sender_ctrl.set_rate_hints(
                                effective_init,
                                target_fps.load(Ordering::Relaxed),
                            );
                        } else {
                            user_bitrate_ceiling.store(50_000, Ordering::Relaxed);
                            producer_ctrl.manual_bitrate_ceiling.store(0, Ordering::Relaxed);
                            // Only reset bitrate & Governor when transitioning FROM manual -> auto.
                            // If already in Auto mode (e.g. user only changed encode scale 100%->75%),
                            // keep the converged bitrate smoothly with zero stutter!
                            if !prev_auto {
                                let route_init = if peer.path.route.is_lan() {
                                    tuning_profile.lan_startup_bitrate_kbps(
                                        max_encode_w.load(Ordering::Acquire).min(3840),
                                        max_encode_h.load(Ordering::Acquire).min(2160),
                                    )
                                } else if peer.path.route.is_relay() {
                                    3_500
                                } else {
                                    6_000
                                };
                                target_bitrate.store(route_init, Ordering::Relaxed);
                                if use_legacy_governor {
                                    peer.on_manual_bitrate_change(route_init);
                                }
                                if let Ok(mut sqc) = net_sqc.lock() {
                                    sqc.sync_manual_bitrate(route_init);
                                }
                                video_sender_ctrl.set_rate_hints(route_init, target_fps.load(Ordering::Relaxed));
                            }
                        }
                        qlink_media::diagnostics::dev_telemetry().emit(
                            "INFO",
                            "CONNECTED",
                            "media.quality",
                            "quality_intent",
                            "ok",
                            0,
                            "",
                            &peer.session_id,
                            &serde_json::json!({
                                "mode": qi.mode,
                                "auto": is_auto,
                                "manual_bitrate_kbps": qi.manual_bitrate_kbps,
                                "max_fps": qi.max_fps,
                                "manual_scale_pct": qi.manual_scale_pct,
                                "allow_444": qi.allow_444,
                            })
                            .to_string(),
                        );
                        force_reconfig_flag.store(true, Ordering::Release);
                    }
                    Some(ControlPayload::CodecFallback(fb)) => {
                        if !session_perms.is_controller()
                            && capture_registry::CaptureRegistry::global().subscriber_count(0, active_tier) > 1
                        {
                            continue;
                        }
                        if let Some(target_c) =
                            qlink_win_codec::codec::VideoCodecKind::from_proto_i32(fb.to_codec)
                        {
                            let prev = negotiated_codec.swap(target_c.to_wire_u8(), Ordering::AcqRel);
                            if prev != target_c.to_wire_u8() {
                                tracing::warn!(
                                    from = fb.from_codec,
                                    to = target_c.label(),
                                    reason = %fb.reason,
                                    "Applied Viewer runtime CodecFallback without reconnect"
                                );
                                qlink_media::diagnostics::dev_telemetry().emit(
                                    "WARN",
                                    "CONNECTED",
                                    "media.codec",
                                    "codec_switch",
                                    "ok",
                                    0,
                                    "",
                                    &peer.session_id,
                                    &serde_json::json!({
                                        "from_codec": fb.from_codec,
                                        "to_codec": target_c.label(),
                                        "reason": fb.reason,
                                    })
                                    .to_string(),
                                );
                                qlink_media::diagnostics::record_diag(
                                    qlink_media::diagnostics::DiagCategory::CodecFallback,
                                    format!("host_switch_to_{}", target_c.label()),
                                    fb.reason,
                                );
                                force_reconfig_flag.store(true, Ordering::Release);
                                force_idr_flag.store(true, Ordering::Release);
                            }
                        }
                    }
                    Some(ControlPayload::RequestIdr(_)) => {
                        // QLK-033: Route all RequestIdr calls through the rendition's shared IdrArbiter.
                        // Controller or Low-tier isolated viewers keep normal low-latency cooldowns;
                        // read-only Viewers sharing High are globally capped to >=1500ms (<=0.67/s).
                        let is_ctrl_or_isolated = session_perms.is_controller()
                            || active_tier == capture_registry::RenditionTier::Low;
                        if producer_ctrl.request_idr_guarded(
                            is_ctrl_or_isolated,
                            qlink_media::idr::IdrReason::ViewerRequest,
                            Instant::now(),
                        ) {
                            qlink_media::metrics::emit_decision_trace(
                                qlink_media::metrics::ControllerSource::IdrLimiter,
                                qlink_media::metrics::DecisionParam::IdrRequested,
                                0.0,
                                1.0,
                                if is_ctrl_or_isolated {
                                    "viewer_request_idr"
                                } else {
                                    "readonly_viewer_request_idr_global_arbiter"
                                },
                                qlink_media::metrics::DecisionContext {
                                    rtt_ms: peer.rtt_ms(),
                                    ..Default::default()
                                },
                            );
                        }
                    }
                    Some(ControlPayload::Telemetry(t)) => {
                        let cur_fps = target_fps.load(Ordering::Relaxed);
                        let fps_cap = user_fps_ceiling.load(Ordering::Relaxed);
                        let is_auto_q = auto_quality_flag.load(Ordering::Relaxed);
                        let user_ceil = user_bitrate_ceiling.load(Ordering::Relaxed);
                        let br_cap = if is_auto_q {
                            50_000 // route ceiling (LAN 40 / direct 24 / relay 12 Mbps) applied in HostPeer
                        } else if peer.path.route.is_relay() {
                            user_ceil.min(10_000)
                        } else {
                            user_ceil
                        };
                        let cur_br = target_bitrate.load(Ordering::Relaxed);
                        let host_rtt_ms = peer.conn.rtt().as_secs_f64() * 1000.0;
                        let effective_rtt_ms = f64::from(t.rtt_ms).max(host_rtt_ms);
                        // M3: Feed live interactive demand & delta-RTT into shared LinkCoordinator so
                        // any concurrent `qlink-bulk/2` file transfer yields via LEDBAT scavenger
                        // pacing immediately when queue delay builds up, keeping >=30% link headroom!
                        if let Ok(mut coord) = viewer_link_coord.lock() {
                            let interactive_use = actual_enc_kbps.max(cur_br);
                            let rtt_q_est = if host_dl_base_rtt_ms > 0.0 {
                                (effective_rtt_ms - host_dl_base_rtt_ms).max(0.0)
                            } else {
                                0.0
                            };
                            let est_bw = if peer.path.route.is_lan() {
                                interactive_use.saturating_mul(3).max(120_000)
                            } else if peer.path.route.is_relay() {
                                interactive_use.saturating_add(3_000).max(8_000)
                            } else if rtt_q_est >= 35.0 || t.transport_loss_percent >= 3.0 {
                                // Queue or loss already present: never invent fake 24 Mbps spare headroom!
                                interactive_use.saturating_add(1_500)
                            } else if effective_rtt_ms < 45.0 {
                                interactive_use.saturating_mul(3).max(60_000)
                            } else if effective_rtt_ms < 120.0 {
                                interactive_use.saturating_mul(2).max(18_000)
                            } else {
                                // Long-haul / cross-region WAN: stay realistic relative to active video rate
                                interactive_use.saturating_add(interactive_use / 2).max(8_000)
                            };
                            coord.update_delta_rtt(est_bw, interactive_use, effective_rtt_ms, Instant::now());
                        }
                        // Measure true encoded wire output bitrate over a 1s window (`actual_enc_kbps`)
                        let now_telem = Instant::now();
                        let cur_total_enc =
                            capture_registry::CaptureRegistry::global().total_encoded_bytes();
                        let enc_dt_s = enc_bytes_win_start.elapsed().as_secs_f64();
                        if enc_dt_s >= 0.95 {
                            let d_bytes = cur_total_enc.saturating_sub(prev_total_enc_bytes);
                            actual_enc_kbps =
                                (((d_bytes as f64) * 8.0) / (enc_dt_s * 1000.0)).round() as u32;
                            prev_total_enc_bytes = cur_total_enc;
                            enc_bytes_win_start = now_telem;
                        }
                        while fec_unrec_1s_win
                            .front()
                            .is_some_and(|(ts, _)| now_telem.saturating_duration_since(*ts) > Duration::from_millis(1050))
                        {
                            fec_unrec_1s_win.pop_front();
                        }
                        fec_unrec_1s_win.push_back((now_telem, t.fec_unrecoverable_frames));
                        let fec_unrec_1s: u32 = fec_unrec_1s_win.iter().map(|(_, c)| *c).sum();

                        // M4: Feed v2.0 3-domain telemetry into converged `NetSqc` first so local
                        // decode drops (`local_drop_frames > 0` with clean transport) NEVER halve
                        // LAN network bitrate or inflate FEC!
                        let qpath = peer.conn.stats().path;
                        let dl_d_sent = qpath.sent_packets.saturating_sub(host_dl_prev_sent);
                        let dl_d_lost = qpath.lost_packets.saturating_sub(host_dl_prev_lost);
                        host_dl_prev_sent = qpath.sent_packets;
                        host_dl_prev_lost = qpath.lost_packets;
                        host_dl_win_sent = host_dl_win_sent.saturating_add(dl_d_sent);
                        host_dl_win_lost = host_dl_win_lost.saturating_add(dl_d_lost);
                        let mut dl_loss_window_fresh = false;
                        if host_dl_win_start.elapsed() >= Duration::from_secs(1) {
                            if host_dl_win_sent >= 50 {
                                host_dl_loss_pct = ((host_dl_win_lost as f32
                                    / host_dl_win_sent as f32)
                                    * 100.0)
                                    .clamp(0.0, 100.0);
                                host_dl_loss_valid = true;
                                dl_loss_window_fresh = true;
                            } else if host_dl_win_sent >= 10 && host_dl_win_lost == 0 {
                                host_dl_loss_pct = 0.0;
                                host_dl_loss_valid = true;
                                dl_loss_window_fresh = true;
                            }
                            host_dl_win_sent = 0;
                            host_dl_win_lost = 0;
                            host_dl_win_start = Instant::now();
                        }
                        if host_rtt_ms > 0.0 && host_rtt_ms.is_finite() {
                            if host_dl_base_rtt_ms <= 0.0 || host_rtt_ms < host_dl_base_rtt_ms {
                                host_dl_base_rtt_ms = host_rtt_ms;
                            } else {
                                host_dl_base_rtt_ms = host_dl_base_rtt_ms * 0.995 + host_rtt_ms * 0.005;
                            }
                        }
                        let viewer_dl_loss = if t.telemetry_schema_ver >= 2 {
                            t.transport_loss_percent
                        } else {
                            t.loss_percent
                        };
                        let rtt_queue_ms = (host_rtt_ms - host_dl_base_rtt_ms).max(0.0);
                        // Prefer Viewer's real 1s sliding-window downlink shard loss (`viewer_dl_loss`)
                        // whenever v2 telemetry has active video packets: Quinn's `qpath.lost_packets`
                        // double-counts reordered/PTO packets on high-RTT links (~2x inflated).
                        let base_dl_loss = if t.telemetry_schema_ver >= 2 && t.received_packets >= 10 {
                            if host_dl_loss_valid {
                                // Cap upward influence of noisy host loss to at most +3% above viewer truth
                                viewer_dl_loss.max(host_dl_loss_pct.min(viewer_dl_loss + 3.0))
                            } else {
                                viewer_dl_loss
                            }
                        } else if host_dl_loss_valid {
                            host_dl_loss_pct
                        } else {
                            viewer_dl_loss
                        };
                        // Stage 4 S4.1: Propagate SwitchPath / unilateral MuxHandle path switches into
                        // single-owner NetSqc so new-path RTT shifts enter `LossRegime::PathSwitch` grace.
                        let (cur_ps_epoch, cur_route_code) = peer.path_switch_state();
                        let mux_snap = peer.mux_handle().alias_snapshot();
                        let cur_mux_switches = mux_snap.as_ref().map(|a| a.switch_count).unwrap_or(last_mux_switch_count);
                        if cur_ps_epoch != last_path_switch_epoch || cur_mux_switches != last_mux_switch_count {
                            last_path_switch_epoch = cur_ps_epoch;
                            last_mux_switch_count = cur_mux_switches;
                            let next_sqc_route = if let Some(ref snap) = mux_snap {
                                match snap.active {
                                    qlink_net::mux::PhysicalTarget::UdpRelay(_)
                                    | qlink_net::mux::PhysicalTarget::WsRelay => {
                                        qlink_media::sqc::SqcRouteKind::RelayBackup
                                    }
                                    qlink_net::mux::PhysicalTarget::Direct(addr) => {
                                        let is_lan_addr = match addr {
                                            std::net::SocketAddr::V4(v4) => {
                                                v4.ip().is_private() || v4.ip().is_loopback()
                                            }
                                            std::net::SocketAddr::V6(v6) => {
                                                v6.ip().is_loopback() || (v6.ip().segments()[0] & 0xfe00) == 0xfc00
                                            }
                                        };
                                        if is_lan_addr || cur_route_code == 0 {
                                            qlink_media::sqc::SqcRouteKind::LanDirect
                                        } else {
                                            qlink_media::sqc::SqcRouteKind::DirectP2p
                                        }
                                    }
                                }
                            } else if cur_route_code == 0 {
                                qlink_media::sqc::SqcRouteKind::LanDirect
                            } else if cur_route_code == 2 {
                                qlink_media::sqc::SqcRouteKind::RelayBackup
                            } else {
                                qlink_media::sqc::SqcRouteKind::DirectP2p
                            };
                            host_dl_base_rtt_ms = 0.0;
                            if !use_legacy_governor {
                                if let Ok(mut sqc) = net_sqc.lock() {
                                    let ps_dec = sqc.on_path_switched(next_sqc_route, now_telem);
                                    peer.set_fec_ratio_authoritative(ps_dec.fec_ratio);
                                    peer.set_fec_adaptive_state(sqc.effective_loss_pct(), sqc.is_congested());
                                    if is_auto_q {
                                        let ps_br = ps_dec.video_bitrate_kbps.clamp(1_000, br_cap.max(1_000));
                                        target_bitrate.store(ps_br, Ordering::Relaxed);
                                        video_sender_ctrl.set_rate_hints(sqc.pacing_wire_kbps().clamp(1_000, br_cap.max(1_000)), cur_fps);
                                    }
                                }
                            }
                        }

                        // Maintain proactive 0-RTT RS-FEC parity on WAN/5G regardless of whether
                        // `fec_unrec_1s` spikes, so cellular/P2P bursts recover in 0ms.
                        // Under Stage 4 (`s4_weaknet_adapt`), let NetSqc + binomial `optimal_parity_shards`
                        // drive smooth loss-proportional FEC (keeping only a light 0.08 WAN floor).
                        let wan_base_fec = if s4_weaknet_adapt {
                            if !peer.path.route.is_lan()
                                && (effective_rtt_ms >= 45.0 || base_dl_loss >= 1.2 || peer.path.hotspot_link)
                            {
                                0.08
                            } else {
                                0.0
                            }
                        } else if !peer.path.route.is_lan()
                            && (effective_rtt_ms >= 45.0 || base_dl_loss >= 1.2 || peer.path.hotspot_link)
                        {
                            0.15
                        } else {
                            0.0
                        };
                        let desired_fec_floor = if fec_unrec_1s >= 2 || base_dl_loss >= 6.0 {
                            fec_boost_until = Some(now_telem + Duration::from_millis(2500));
                            if peer.path.route.is_lan() {
                                0.10
                            } else if s4_weaknet_adapt {
                                0.14
                            } else {
                                0.24
                            }
                        } else if fec_boost_until.is_none_or(|u| now_telem >= u) {
                            fec_boost_until = None;
                            wan_base_fec
                        } else if peer.path.route.is_lan() {
                            0.10
                        } else if s4_weaknet_adapt {
                            0.14
                        } else {
                            0.24
                        };
                        if use_legacy_governor {
                            peer.set_dynamic_fec_floor(desired_fec_floor);
                        } else if let Ok(mut sqc) = net_sqc.lock() {
                            // QLK-034: Feed FEC floor into sole authoritative NetSqc (zero bypass writes).
                            sqc.set_fec_floor(desired_fec_floor);
                        }
                        let raw_dl_loss = if base_dl_loss < 5.0 && rtt_queue_ms < 55.0 && fec_unrec_1s <= 3 {
                            base_dl_loss
                        } else {
                            base_dl_loss.max(t.fec_unrecoverable_percent)
                        };
                        // Prevent feeding the SAME stale 1s `host_dl_loss_pct` 5 times per second into
                        // NetSqc/Governor: only surface loss > 0.8% on the exact tick the 1s window rolls
                        // over (or when real unrecoverable frames / RTT queuing occur).
                        let v2_transport_loss = if fec_unrec_1s <= 3
                            && rtt_queue_ms < 55.0
                            && (raw_dl_loss < 5.5 || !dl_loss_window_fresh)
                        {
                            raw_dl_loss.min(0.8)
                        } else {
                            raw_dl_loss
                        };
                        // Only treat `local_drop_frames` as a true decode/render bottleneck when the
                        // Viewer actually shows elevated decode or present latency (never punish a
                        // sub-millisecond hardware decoder for transient WAN packet-burst clumping!).
                        let genuine_local_decode_drops = if t.local_drop_frames >= 3
                            && (t.dec_p50_ms >= 10.0
                                || t.dec_p99_ms >= 25.0
                                || t.present_p50_ms >= 20.0
                                || (t.dec_p50_ms == 0.0 && t.present_p50_ms == 0.0))
                        {
                            t.local_drop_frames
                        } else {
                            0
                        };
                        let (sqc_dec, sqc_link_clean, sqc_pacing_kbps, sqc_eff_loss, sqc_congested) = match net_sqc.lock() {
                            Ok(mut sqc) => {
                                let d = sqc.on_telemetry(
                                    qlink_media::sqc::TelemetrySampleV2 {
                                        transport_loss_pct: v2_transport_loss,
                                        fec_unrec_frames: if fec_unrec_1s <= 3 && base_dl_loss < 5.0 && rtt_queue_ms < 40.0 {
                                            0
                                        } else {
                                            t.fec_unrecoverable_frames
                                        },
                                        local_drop_frames: genuine_local_decode_drops,
                                        rtt_ms: effective_rtt_ms,
                                        actual_bitrate_kbps: if actual_enc_kbps > 0 { actual_enc_kbps } else { cur_br },
                                        bitrate_ceiling_kbps: br_cap,
                                    },
                                    now_telem,
                                );
                                (
                                    Some(d),
                                    sqc.is_link_clean(),
                                    sqc.pacing_wire_kbps(),
                                    sqc.effective_loss_pct(),
                                    sqc.is_congested(),
                                )
                            }
                            Err(_) => (None, true, cur_br, 0.0, false),
                        };
                        peer.set_fec_adaptive_state(sqc_eff_loss, sqc_congested);
                        producer_ctrl
                            .link_clean
                            .store(sqc_link_clean, Ordering::Relaxed);
                        video_sender_ctrl.set_link_clean(sqc_link_clean);
                        if !session_perms.is_controller()
                            && capture_registry::CaptureRegistry::global().subscriber_count(0, active_tier) > 1
                        {
                            continue;
                        }
                        if let Some(dec) = sqc_dec {
                            let st_snap = stream_state_rx.borrow().clone();
                            let last_enc_bytes = capture_registry::CaptureRegistry::global().last_encoded_bytes();
                            let host_snap = serde_json::json!({
                                "viewer": peer.viewer_device_id,
                                "route": peer.path.route.label(),
                                "remote_addr": peer.conn.remote_address().to_string(),
                                "rtt_ms": effective_rtt_ms,
                                "host_rtt_ms": host_rtt_ms,
                                "viewer_rtt_ms": t.rtt_ms,
                                "transport_loss_pct": v2_transport_loss,
                                "raw_dl_loss_pct": raw_dl_loss,
                                "host_dl_loss_pct": host_dl_loss_pct,
                                "viewer_dl_loss_pct": viewer_dl_loss,
                                "host_dl_sent_pkts": dl_d_sent,
                                "host_dl_lost_pkts": dl_d_lost,
                                "viewer_rx_pkts": t.received_packets,
                                "viewer_fec_rec": t.fec_recovered_packets,
                                "fec_unrec_frames": t.fec_unrecoverable_frames,
                                "local_drop_frames": t.local_drop_frames,
                                "rendered_fps": t.rendered_fps,
                                "jitter_ms": t.jitter_ms,
                                "cap_p50_ms": t.cap_p50_ms,
                                "cap_p99_ms": t.cap_p99_ms,
                                "enc_p50_ms": t.enc_p50_ms,
                                "enc_p99_ms": t.enc_p99_ms,
                                "net_fec_p50_ms": t.net_fec_p50_ms,
                                "net_fec_p99_ms": t.net_fec_p99_ms,
                                "dec_p50_ms": t.dec_p50_ms,
                                "dec_p99_ms": t.dec_p99_ms,
                                "present_p50_ms": t.present_p50_ms,
                                "present_p99_ms": t.present_p99_ms,
                                "bitrate_target_kbps": cur_br,
                                "user_bitrate_ceiling": user_ceil,
                                "auto_quality": is_auto_q,
                                "quality_intent": quality_intent_mode.load(Ordering::Relaxed),
                                "bitrate_video_kbps": dec.video_bitrate_kbps,
                                "actual_enc_kbps": actual_enc_kbps,
                                "fec_unrec_1s": fec_unrec_1s,
                                "total_budget_kbps": dec.total_budget_kbps,
                                "fec_ratio": peer.current_fec_ratio(),
                                "fps": st_snap.fps,
                                "target_fps": cur_fps,
                                "width": st_snap.width,
                                "height": st_snap.height,
                                "codec": st_snap.codec_name,
                                "capture_mode": producer_ctrl
                                    .capture_mode_label
                                    .lock()
                                    .map(|g| g.clone())
                                    .unwrap_or_else(|_| "DXGI".to_string()),
                                "encoder": st_snap.encoder_name,
                                "last_encoded_bytes": last_enc_bytes,
                                "pacer_queued_bytes": video_sender_ctrl.queued_bytes(),
                                "sqc_reason": dec.reason,
                                "step_down": dec.step_down_operating_point,
                                "cwnd_bytes": qpath.cwnd,
                                "congestion_events": qpath.congestion_events,
                                "mtu": qpath.current_mtu,
                                "content_class": producer_ctrl.content_hint.load(Ordering::Relaxed),
                                "tx_backpressure_level": producer_ctrl.tx_backpressure_level.load(Ordering::Relaxed),
                                "path_epoch": peer.path_switch_state().0,
                                "bpp": if st_snap.width > 0 && st_snap.height > 0 && st_snap.fps > 0 {
                                    (dec.video_bitrate_kbps as f64 * 1000.0)
                                        / (st_snap.width as f64 * st_snap.height as f64 * st_snap.fps as f64)
                                } else {
                                    0.0
                                },
                                "sqc_pacing_kbps": sqc_pacing_kbps,
                                "sqc_congested": sqc_congested,
                            });
                            if qlink_media::stage7_log::is_enabled() {
                                qlink_media::stage7_log::record_decision_json(
                                    "sqc_tick",
                                    "NetSqc",
                                    &host_snap.to_string(),
                                );
                            }
                            qlink_media::diagnostics::dev_telemetry().emit(
                                if dec.step_down_operating_point
                                    || base_dl_loss >= 8.0
                                    || rtt_queue_ms >= 80.0
                                    || t.local_drop_frames > 0
                                    || t.fec_unrecoverable_frames > 0
                                {
                                    "WARN"
                                } else {
                                    "INFO"
                                },
                                "CONNECTED",
                                "conn_snapshot",
                                "host_telemetry",
                                "ok",
                                0,
                                "",
                                &peer.session_id,
                                &host_snap.to_string(),
                            );
                            // Rate-limit routine wan_sqc_backoff flight-recorder entries so 5Hz
                            // ticks never evict connection/codec/step-down lifecycle records.
                            let important_diag = dec.step_down_operating_point || genuine_local_decode_drops > 0;
                            if important_diag || (v2_transport_loss >= 3.0 && dl_loss_window_fresh) {
                                qlink_media::diagnostics::record_diag(
                                    if dec.step_down_operating_point {
                                        qlink_media::diagnostics::DiagCategory::Sqc
                                    } else {
                                        qlink_media::diagnostics::DiagCategory::Telemetry
                                    },
                                    dec.reason,
                                    format!(
                                        "loss={:.2}% fec_unrec={} local_drop={} rtt={:.1}ms budget={}kbps fec={:.2}",
                                        v2_transport_loss,
                                        t.fec_unrecoverable_frames,
                                        t.local_drop_frames,
                                        effective_rtt_ms,
                                        dec.total_budget_kbps,
                                        peer.current_fec_ratio()
                                    ),
                                );
                            }
                        }
                        if sqc_dec.is_some_and(|d| d.step_down_operating_point) {
                            let reduced_fps = match cur_fps {
                                f if f > 60 => 60,
                                f if f > 45 => 45,
                                f if f > 30 => 30,
                                f => f,
                            };
                            if reduced_fps < cur_fps && last_local_step_down.elapsed() >= Duration::from_millis(1500) {
                                last_local_step_down = Instant::now();
                                target_fps.store(reduced_fps, Ordering::Relaxed);
                                video_sender_ctrl.set_rate_hints(cur_br, reduced_fps);
                                qlink_media::diagnostics::dev_telemetry().emit(
                                    "WARN",
                                    "CONNECTED",
                                    "media.sqc",
                                    "fps_step_down",
                                    "ok",
                                    0,
                                    "",
                                    &peer.session_id,
                                    &serde_json::json!({
                                        "from_fps": cur_fps,
                                        "to_fps": reduced_fps,
                                        "local_drop_frames": t.local_drop_frames,
                                    })
                                    .to_string(),
                                );
                            }
                            tracing::info!(
                                local_drops = t.local_drop_frames,
                                transport_loss = v2_transport_loss,
                                cur_fps,
                                reduced_fps,
                                "M4 isolated local decode bottleneck: stepped down FPS while keeping network bitrate & FEC intact"
                            );
                            continue;
                        }
                        // Converged Single-Owner NetSqc mode (default; QLK-034).
                        let (decision_kbps, decision_fps) = if !use_legacy_governor {
                            if let Some(dec) = sqc_dec {
                                peer.set_fec_ratio_authoritative(dec.fec_ratio);
                                let fps_hint = if is_auto_q && dec.video_bitrate_kbps <= 1_400 && cur_fps > 30 {
                                    Some(Some(30))
                                } else if dec.video_bitrate_kbps >= 3_000 && sqc_link_clean && cur_fps < fps_cap {
                                    Some(None)
                                } else {
                                    None
                                };
                                (Some(dec.video_bitrate_kbps), fps_hint)
                            } else {
                                (None, None)
                            }
                        } else {
                            let decision = peer.apply_telemetry(
                                v2_transport_loss,
                                Some(effective_rtt_ms),
                                br_cap,
                                cur_br,
                                cur_fps,
                                fps_cap,
                                is_auto_q,
                            );
                            (decision.bitrate_kbps, decision.fps)
                        };
                        if let Some(kbps) = decision_kbps {
                            let raw_manual_severe = fec_unrec_1s >= 8
                                || base_dl_loss >= 10.0
                                || rtt_queue_ms >= 120.0;
                            // Single-owner NetSqc bitrate (v2.1.6-dev): NEVER artificially clamp manual
                            // mode UP to 3,000 kbps against NetSqc's own congestion decision (which caused
                            // 5Hz 877 <-> 3000 oscillation and 365 resolution resizes in 2.1.5-dev!).
                            let clamped = kbps.clamp(800, br_cap.max(800));
                            manual_severe_streak = if raw_manual_severe {
                                manual_severe_streak.saturating_add(1)
                            } else {
                                0
                            };
                            let link_clean_for_ramp = rtt_queue_ms < 55.0
                                && base_dl_loss < 4.5
                                && fec_unrec_1s <= 1
                                && !sqc_congested
                                && video_sender_ctrl.queued_bytes() < 24 * 1024;
                            let allow_manual_adapt = !is_auto_q
                                && ((clamped < cur_br
                                    && (manual_severe_streak >= 2 || sqc_congested))
                                    || (clamped > cur_br && cur_br < br_cap && link_clean_for_ramp));
                            if (is_auto_q && (clamped <= cur_br || link_clean_for_ramp)) || allow_manual_adapt {
                                target_bitrate.store(clamped, Ordering::Relaxed);
                                if use_legacy_governor {
                                    if let Ok(mut sqc) = net_sqc.lock() {
                                        sqc.sync_manual_bitrate(clamped);
                                    }
                                }
                                let pacing_hint = if !use_legacy_governor && qlink_media::pacer::smooth_pacer_enabled() {
                                    sqc_pacing_kbps.clamp(1_000, br_cap.max(1_000))
                                } else {
                                    clamped
                                };
                                video_sender_ctrl.set_rate_hints(pacing_hint, cur_fps);
                                qlink_media::metrics::emit_decision_trace(
                                    qlink_media::metrics::ControllerSource::Governor,
                                    qlink_media::metrics::DecisionParam::BitrateKbps,
                                    f64::from(cur_br),
                                    f64::from(clamped),
                                    if !use_legacy_governor {
                                        "telemetry_sqc_single_owner_bitrate"
                                    } else if is_auto_q {
                                        "telemetry_governor_auto_bitrate"
                                    } else {
                                        "telemetry_governor_manual_guard_bitrate"
                                    },
                                    qlink_media::metrics::DecisionContext {
                                        rtt_ms: effective_rtt_ms,
                                        loss_percent: t.loss_percent,
                                        ..Default::default()
                                    },
                                );
                            }
                        }
                        if let Some(next_fps) = qlink_media::governor::map_fps_decision(
                            decision_fps,
                            cur_fps,
                            fps_cap,
                        ) {
                            // Never let adaptive FPS fight an explicit low-latency LAN session, and never
                            // step UP more than once per 4 s: every FPS change rebuilds the encoder on MF,
                            // and a rebuild emits an IDR. An unthrottled ladder would trade a stutter for
                            // an IDR storm. Down-steps stay immediate because they relieve congestion.
                            let stepping_up = next_fps > cur_fps;
                            let stepping_down = next_fps < cur_fps;
                            // In Manual mode: allow stepping DOWN on severe spikes, AND always allow
                            // stepping BACK UP toward `fps_cap` once link recovers so Manual FPS never
                            // gets permanently trapped at 24-30 FPS!
                            let allow = if is_auto_q {
                                true
                            } else if stepping_up {
                                cur_fps < fps_cap
                                    && !sqc_congested
                                    && rtt_queue_ms < 55.0
                                    && base_dl_loss < 4.5
                            } else {
                                t.loss_percent >= 6.0 || rtt_queue_ms >= 120.0
                            };
                            let fps_up_cd = if s2_anti_osc {
                                Duration::from_secs(6)
                            } else {
                                Duration::from_secs(4)
                            };
                            let down_dwell_ok = if s2_anti_osc && stepping_down {
                                let since = *fps_down_since.get_or_insert_with(Instant::now);
                                since.elapsed() >= Duration::from_secs(2)
                            } else {
                                fps_down_since = None;
                                true
                            };
                            if allow
                                && next_fps != cur_fps
                                && down_dwell_ok
                                && (!stepping_up || last_fps_step.elapsed() >= fps_up_cd)
                            {
                                fps_down_since = None;
                                target_fps.store(next_fps, Ordering::Relaxed);
                                // Re-read the bitrate: the Governor may have moved it earlier in this
                                // same telemetry tick, so `cur_br` can already be stale here.
                                let pacing_br = if !use_legacy_governor && qlink_media::pacer::smooth_pacer_enabled() {
                                    sqc_pacing_kbps
                                } else {
                                    target_bitrate.load(Ordering::Relaxed)
                                };
                                video_sender_ctrl.set_rate_hints(pacing_br, next_fps);
                                qlink_media::metrics::emit_decision_trace(
                                    qlink_media::metrics::ControllerSource::Governor,
                                    qlink_media::metrics::DecisionParam::TargetFps,
                                    f64::from(cur_fps),
                                    f64::from(next_fps),
                                    "telemetry_governor_fps_step",
                                    qlink_media::metrics::DecisionContext {
                                        rtt_ms: effective_rtt_ms,
                                        loss_percent: t.loss_percent,
                                        ..Default::default()
                                    },
                                );
                                last_fps_step = Instant::now();
                                tracing::info!(
                                    viewer = %peer.viewer_device_id,
                                    old = cur_fps,
                                    new = next_fps,
                                    "Governor applied FPS ladder step"
                                );
                            }
                        } else if cur_fps < fps_cap
                            && genuine_local_decode_drops == 0
                            && fec_unrec_1s == 0
                            && rtt_queue_ms < 50.0
                            && last_local_step_down.elapsed() >= Duration::from_secs(6)
                            && last_fps_step.elapsed() >= Duration::from_secs(4)
                        {
                            // Symmetric FPS recovery: once a local decode/thermal step-down clears,
                            // smoothly climb back up the FPS ladder instead of locking at 30 FPS forever!
                            let next_up = match cur_fps {
                                f if f < 30 => 30.min(fps_cap),
                                f if f < 45 => 45.min(fps_cap),
                                f if f < 60 => 60.min(fps_cap),
                                _ => fps_cap,
                            };
                            if next_up > cur_fps {
                                last_fps_step = Instant::now();
                                target_fps.store(next_up, Ordering::Relaxed);
                                video_sender_ctrl.set_rate_hints(
                                    target_bitrate.load(Ordering::Relaxed),
                                    next_up,
                                );
                                qlink_media::diagnostics::dev_telemetry().emit(
                                    "INFO",
                                    "CONNECTED",
                                    "media.sqc",
                                    "fps_step_up",
                                    "ok",
                                    0,
                                    "",
                                    &peer.session_id,
                                    &serde_json::json!({
                                        "from_fps": cur_fps,
                                        "to_fps": next_up,
                                    })
                                    .to_string(),
                                );
                            }
                        }
                    }
                    Some(ControlPayload::Clipboard(clip)) if cfg.clipboard_enabled => {
                        if !session_perms.check_cap(
                            qlink_proto::capability::CAP_CLIPBOARD,
                            None,
                            "clipboard_write_capability_denied",
                        ) {
                            continue;
                        }
                        qlink_media::diagnostics::dev_telemetry().emit(
                            "INFO",
                            "CONNECTED",
                            "feature.clipboard",
                            "clipboard_rx",
                            "ok",
                            0,
                            "",
                            &peer.session_id,
                            &serde_json::json!({ "bytes": clip.text.len() }).to_string(),
                        );
                        let _ = clip_in_tx.send(clip);
                    }
                    Some(ControlPayload::RoleRequest(req)) => {
                        let upd = match session_hub::HostSessionHub::global()
                            .handle_role_request(&peer.session_id, &req)
                        {
                            Ok(u) => u,
                            Err(reason) => {
                                let mut snap = session_hub::HostSessionHub::global()
                                    .snapshot_for(&peer.session_id);
                                snap.reason = format!("rejected: {reason}");
                                snap
                            }
                        };
                        let _ = peer
                            .send_control(qlink_proto::control::ControlMessage {
                                seq: ctrl_seq,
                                ts_ms: 0,
                                payload: Some(ControlPayload::RoleUpdate(upd)),
                            })
                            .await;
                        ctrl_seq = ctrl_seq.wrapping_add(1);
                        let st_now = stream_state_rx.borrow().clone();
                        let _ = peer
                            .send_control(qlink_proto::control::ControlMessage {
                                seq: ctrl_seq,
                                ts_ms: 0,
                                payload: Some(ControlPayload::HostStatus(build_host_status(&st_now, &producer_ctrl))),
                            })
                            .await;
                        ctrl_seq = ctrl_seq.wrapping_add(1);
                    }
                    Some(ControlPayload::Annotation(mut ann)) => {
                        // Allowed for BOTH Controller and Viewer (`VIEW-01`, `DESK-08`)!
                        // Stamp authoritative sender_id from authenticated QUIC peer (anti-spoofing).
                        ann.sender_id = peer.viewer_device_id.clone();
                        overlay_mgr.handle_annotation(&ann);
                    }
                    Some(ControlPayload::Popup(mut pop)) => {
                        // Allowed for BOTH Controller and Viewer (`VIEW-05`, `VIEW-11`)!
                        pop.sender_id = peer.viewer_device_id.clone();
                        let ack = overlay_mgr.handle_popup(&pop);
                        let _ = peer
                            .send_control(qlink_proto::control::ControlMessage {
                                seq: ctrl_seq,
                                ts_ms: 0,
                                payload: Some(ControlPayload::PopupAck(ack)),
                            })
                            .await;
                        ctrl_seq = ctrl_seq.wrapping_add(1);
                    }
                    _ => {}
        }
    }

    stop.store(true, Ordering::Release);
    overlay_mgr.clear_sender(&peer.viewer_device_id);
    if !tools_only {
        capture_registry::CaptureRegistry::global().unsubscribe(0, active_tier, &peer.session_id);
        audio_registry::AudioRegistry::global().unsubscribe(&peer.session_id);
    }
    session_hub::MultiVoiceMixer::global().remove_session(&peer.session_id);
    session_hub::HostSessionHub::global().leave_session(&peer.session_id);
    emit_host_sessions_event();
    if session_hub::HostSessionHub::global()
        .active_sessions_snapshot()
        .is_empty()
    {
        let _ = tokio::task::spawn_blocking(|| {
            // Strict safety order: restore Solo physical displays & unplug auto-destroy virtual
            // displays BEFORE restoring any modified physical display resolutions.
            qlink_vdd::VirtualDisplayManager::global().on_all_sessions_ended();
            system_ops::restore_all_modified_displays();
        })
        .await;
    }
    video_tx_task.abort();
    audio_tx_task.abort();
    tool_dispatcher.abort();
    let _ = tokio::time::timeout(Duration::from_millis(200), tool_dispatcher).await;
    if lock_on_exit.load(Ordering::Relaxed) {
        tracing::info!("Locking Windows workstation on disconnect as requested");
        let _ = qlink_advanced::lock_screen::lock_workstation();
    }
    let _ = restore_mute_on_exit.load(Ordering::Relaxed);
    export_host_flight_diag_best_effort();
    let ended_session_id = peer.session_id.clone();
    let ended_viewer_id = peer.viewer_device_id.clone();
    // Stage 6 (QLK-055): Close peer & drop all channel senders BEFORE joining per-session OS threads
    // so `mute_thread`, `gamepad_thread`, `mic_thread`, `clip_thread`, and `input_worker` exit
    // deterministically and release Win32/WASAPI/ViGEm handles immediately!
    peer.close();
    drop(peer);
    drop(mute_tx);
    drop(gamepad_tx);
    drop(clip_in_tx);
    drop(viewer_link_coord);
    release_viewer_link_coordinator(&ended_viewer_id);
    let _ = tokio::task::spawn_blocking(move || {
        input_worker.shutdown_and_join();
        for (name, jh_opt) in [
            ("mute", mute_thread),
            ("gamepad", gamepad_thread),
            ("mic", mic_thread),
            ("clipboard", clip_thread),
        ] {
            if let Some(jh) = jh_opt {
                if let Err(e) = jh.join() {
                    tracing::warn!(thread = name, err = ?e, "Session worker thread panicked on join");
                }
            }
        }
    })
    .await;
    tracing::info!(session = %ended_session_id, "Viewer session ended; all held keys, threads & physical overlays cleared");
}

#[cfg(windows)]
#[allow(clippy::too_many_arguments)]
fn open_negotiated_video_encoder(
    want_codec: qlink_win_codec::codec::VideoCodecKind,
    enc_w: u32,
    enc_h: u32,
    cur_fps: u32,
    bitrate_kbps: u32,
    prefer_hw: bool,
    dev: Option<&windows::Win32::Graphics::Direct3D11::ID3D11Device>,
    allow_sw_fallback: bool,
    enable_hevc_444: bool,
    is_lan: bool,
) -> anyhow::Result<(Box<dyn qlink_win_codec::codec::VideoEncoder>, u32)> {
    qlink_win_codec::codec::open_best_video_encoder_phase3b(
        want_codec,
        enc_w,
        enc_h,
        cur_fps,
        bitrate_kbps,
        prefer_hw,
        dev,
        allow_sw_fallback,
        enable_hevc_444,
        // Intra-refresh only where a full IDR is genuinely unaffordable: on a low-bpp WAN /
        // relay link a multi-hundred-kilobyte keyframe costs more than a second of wire time
        // and cannot be rescued by FEC or NACK, so it must never be produced at all. On LAN
        // and at healthy bitrates periodic IDRs are fine and intra-refresh would only make
        // fine detail breathe.
        qlink_win_codec::codec::should_enable_intra_refresh(
            enc_w,
            enc_h,
            cur_fps,
            bitrate_kbps,
            is_lan,
        ),
        false,
    )
}

/// Phase 3A.3 (R12) + Phase 3B (R13/R14): Dedicated OS encode thread consuming from a 4-slot `VramInputRing`.
/// Keeps Capture thread D3D11 immediate context lock `< 0.3ms` while overlapping GPU color
/// conversion (`VideoProcessorBlt`, BT.709 Studio) and isolated Native NVENC ULL (or MF HEVC/AV1/H.264).
#[cfg(windows)]
struct VramEncodeWorker {
    ring: Arc<qlink_win_codec::vram_ring::VramInputRing>,
    hdr_converter: qlink_win_codec::gpu_convert::GpuConverter,
    stop_local: Arc<AtomicBool>,
    needs_rebuild: Arc<AtomicBool>,
    vram_fatal: Arc<AtomicBool>,
    pending_resize: Arc<std::sync::Mutex<Option<(u32, u32, u32, u32)>>>,
    can_hot_resize: bool,
    active_codec: qlink_win_codec::codec::VideoCodecKind,
    active_is_hw: bool,
    instant_bitrate_reconfig: bool,
    chroma_444_active: bool,
    applied_fps: u32,
    encoder_name: String,
    zero_copy_active: bool,
    handle: Option<std::thread::JoinHandle<()>>,
}

#[cfg(windows)]
impl VramEncodeWorker {
    #[allow(clippy::too_many_arguments)]
    fn spawn(
        dev: &windows::Win32::Graphics::Direct3D11::ID3D11Device,
        src_w: u32,
        src_h: u32,
        enc_w: u32,
        enc_h: u32,
        cur_fps: u32,
        bitrate_kbps: u32,
        want_codec: qlink_win_codec::codec::VideoCodecKind,
        v2_color: bool,
        peer_hevc_444: bool,
        prefer_hw: bool,
        allow_sw_fallback: bool,
        is_lan: bool,
        capture_reg: Arc<capture_registry::CaptureRegistry>,
        disp_key: u32,
        tier: capture_registry::RenditionTier,
        frame_seq: Arc<AtomicU32>,
        stop_global: Arc<AtomicBool>,
        force_idr: Arc<AtomicBool>,
        target_bitrate: Arc<AtomicU32>,
        target_fps_live: Arc<AtomicU32>,
        target_min_qp: Arc<AtomicU32>,
        target_max_qp: Arc<AtomicU32>,
        tight_vbv_live: Arc<AtomicBool>,
        tx_backpressure_level: Arc<std::sync::atomic::AtomicU8>,
        content_hint_live: Arc<std::sync::atomic::AtomicU8>,
        stream_state_tx: watch::Sender<ActiveStreamState>,
    ) -> anyhow::Result<Self> {
        let color_mode = if v2_color {
            qlink_win_codec::gpu_convert::ColorSpaceMode::Bt709Studio
        } else {
            qlink_win_codec::gpu_convert::ColorSpaceMode::Bt601Studio
        };
        let ring = qlink_win_codec::vram_ring::VramInputRing::new(dev, src_w, src_h)?;
        let hdr_converter = qlink_win_codec::gpu_convert::GpuConverter::new_with_colorspace(
            src_w,
            src_h,
            enc_w,
            enc_h,
            Some(dev),
            color_mode,
        )?;
        let mut encode_gpu = qlink_win_codec::gpu_convert::GpuConverter::new_with_colorspace(
            src_w,
            src_h,
            enc_w,
            enc_h,
            Some(dev),
            color_mode,
        )?;
        // R13 Strict Dual-End Gate: True HEVC 4:4:4 only on 1:1 resolution + HEVC + Viewer `hevc_444_decode == true`!
        let allow_444 = peer_hevc_444
            && want_codec == qlink_win_codec::codec::VideoCodecKind::Hevc
            && src_w == enc_w
            && src_h == enc_h;
        let (mut encoder, applied_fps) = open_negotiated_video_encoder(
            want_codec,
            enc_w,
            enc_h,
            cur_fps,
            bitrate_kbps,
            prefer_hw,
            Some(dev),
            allow_sw_fallback,
            allow_444,
            is_lan,
        )?;
        let active_codec = encoder.codec();
        let active_is_hw = encoder.is_hardware();
        let instant_bitrate_reconfig = encoder.supports_instant_bitrate_reconfigure();
        let chroma_444_active = encoder.is_chroma_444();
        let encoder_name = encoder.name().to_string();
        let zero_copy_active = encoder.is_zero_copy();
        let codec_label = if chroma_444_active {
            "HEVC 4:4:4".to_string()
        } else {
            active_codec.label().to_string()
        };
        let init_state = ActiveStreamState {
            fps: applied_fps.min(cur_fps),
            bitrate_kbps,
            width: enc_w,
            height: enc_h,
            encoder_name: encoder_name.clone(),
            encoder_hw: active_is_hw,
            codec_name: codec_label,
        };
        if *stream_state_tx.borrow() != init_state {
            let _ = stream_state_tx.send(init_state);
        }

        let stop_local = Arc::new(AtomicBool::new(false));
        let needs_rebuild = Arc::new(AtomicBool::new(false));
        let vram_fatal = Arc::new(AtomicBool::new(false));
        let pending_resize: Arc<std::sync::Mutex<Option<(u32, u32, u32, u32)>>> =
            Arc::new(std::sync::Mutex::new(None));
        let can_hot_resize = instant_bitrate_reconfig && !chroma_444_active;
        let ring_for_enc = ring.clone();
        let stop_local_for_enc = stop_local.clone();
        let needs_rebuild_for_enc = needs_rebuild.clone();
        let vram_fatal_for_enc = vram_fatal.clone();
        let pending_resize_for_enc = pending_resize.clone();

        let handle = std::thread::Builder::new()
            .name("qlink-win-encode".into())
            .spawn(move || {
                // Keep heavy NVENC encode at normal OS priority so it never preempts Windows
                // `audiodg.exe` / Realtek 5.33ms APO audio deadlines on ROG laptops.
                let mut gpu_nv12 = Vec::new();
                let mut wait_idr_after_drop = false;
                let mut bp_skip_streak: u32 = 0;
                let mut consecutive_encode_errors: u32 = 0;
                let mut consecutive_empty_zero_copy: u32 = 0;
                let mut cur_enc_w = enc_w;
                let mut cur_enc_h = enc_h;
                let mut cur_enc_fps = cur_fps;
                let mut last_bitrate = bitrate_kbps;
                let mut last_min_qp = target_min_qp.load(Ordering::Relaxed);
                let mut last_max_qp = target_max_qp.load(Ordering::Relaxed);
                let mut last_tight_vbv = tight_vbv_live.load(Ordering::Relaxed);
                let mut last_content_hint = content_hint_live.load(Ordering::Relaxed);
                encoder.set_content_hint(qlink_win_codec::codec::EncoderContentHint::from_u8(
                    last_content_hint,
                ));
                let mut last_enc_fps = cur_fps;
                let mut last_bitrate_rebuild = Instant::now();
                let mut enc_ewma_ms: f64 = 0.0;
                let mut enc_overload_since: Option<Instant> = None;
                let mut last_enc_guard_step = Instant::now() - Duration::from_secs(10);

                while !stop_global.load(Ordering::Relaxed)
                    && !stop_local_for_enc.load(Ordering::Relaxed)
                {
                    let Some(slot) =
                        ring_for_enc.acquire_latest_for_encode(Duration::from_millis(25))
                    else {
                        continue;
                    };

                    // M2: Single-instance NVENC `< 2ms` hot resolution reconfigure without session teardown!
                    if let Some((new_w, new_h, new_fps, new_br)) = pending_resize_for_enc
                        .lock()
                        .ok()
                        .and_then(|mut g| g.take())
                    {
                        let d3d_dev = encode_gpu.device().clone();
                        let new_min_qp = target_min_qp.load(Ordering::Relaxed).clamp(4, 46);
                        let new_max_qp = target_max_qp.load(Ordering::Relaxed).clamp(new_min_qp, 51);
                        match (
                            qlink_win_codec::gpu_convert::GpuConverter::new_with_colorspace(
                                src_w,
                                src_h,
                                new_w,
                                new_h,
                                Some(&d3d_dev),
                                color_mode,
                            ),
                            encoder.reconfigure_resolution(new_w, new_h, new_br, new_min_qp, new_max_qp),
                        ) {
                            (Ok(new_gpu), true) => {
                                encode_gpu = new_gpu;
                                cur_enc_w = new_w;
                                cur_enc_h = new_h;
                                cur_enc_fps = new_fps;
                                last_bitrate = new_br;
                                last_min_qp = new_min_qp;
                                last_max_qp = new_max_qp;
                                last_enc_fps = new_fps;
                                let rep_fps = if instant_bitrate_reconfig {
                                    cur_enc_fps
                                } else {
                                    applied_fps.min(cur_enc_fps)
                                };
                                let st = ActiveStreamState {
                                    fps: rep_fps,
                                    bitrate_kbps: new_br,
                                    width: cur_enc_w,
                                    height: cur_enc_h,
                                    encoder_name: encoder.name().to_string(),
                                    encoder_hw: encoder.is_hardware(),
                                    codec_name: encoder.codec().label().to_string(),
                                };
                                if *stream_state_tx.borrow() != st {
                                    let _ = stream_state_tx.send(st);
                                }
                            }
                            _ => {
                                needs_rebuild_for_enc.store(true, Ordering::Release);
                            }
                        }
                    }

                    let live_fps = target_fps_live.load(Ordering::Relaxed).clamp(5, 144);
                    if live_fps != cur_enc_fps {
                        cur_enc_fps = live_fps;
                    }

                    // Live bitrate + QP + FPS + VBV check inside encode worker (Native NVENC applies in <1ms, zero IDR!).
                    let new_br = target_bitrate.load(Ordering::Relaxed);
                    let new_min_qp = target_min_qp.load(Ordering::Relaxed).clamp(4, 46);
                    let new_max_qp = target_max_qp.load(Ordering::Relaxed).clamp(new_min_qp, 51);
                    let new_tight_vbv = tight_vbv_live.load(Ordering::Relaxed);
                    let new_content_hint = content_hint_live.load(Ordering::Relaxed);
                    if new_content_hint != last_content_hint {
                        last_content_hint = new_content_hint;
                        encoder.set_content_hint(
                            qlink_win_codec::codec::EncoderContentHint::from_u8(new_content_hint),
                        );
                    }
                    if new_br != last_bitrate
                        || new_min_qp != last_min_qp
                        || new_max_qp != last_max_qp
                        || cur_enc_fps != last_enc_fps
                        || new_tight_vbv != last_tight_vbv
                    {
                        let br_changed = new_br != last_bitrate;
                        let instant = encoder.supports_instant_bitrate_reconfigure();
                        let accepted = encoder.set_rate_and_qp(
                            new_br,
                            new_min_qp,
                            new_max_qp,
                            cur_enc_fps,
                            new_tight_vbv,
                        );
                        let delta_ratio = new_br.abs_diff(last_bitrate) as f32
                            / last_bitrate.max(1) as f32;
                        last_bitrate = new_br;
                        last_min_qp = new_min_qp;
                        last_max_qp = new_max_qp;
                        last_enc_fps = cur_enc_fps;
                        last_tight_vbv = new_tight_vbv;
                        // Native NVENC applies rate/QP/FPS in <1ms (`instant == true`).
                        // Media Foundation MFTs (e.g. AMDh265Encoder) return S_OK while ignoring live bitrate
                        // changes; rebuild cleanly with a 3.0s debounce and >=30% threshold so MFT rebuilds
                        // never create a 1.5-second giant-IDR flood storm on weak 5G uplinks!
                        let need_mf_rebuild = br_changed
                            && (!accepted || (!instant && delta_ratio >= 0.30))
                            && last_bitrate_rebuild.elapsed() >= Duration::from_millis(3000);
                        if need_mf_rebuild {
                            last_bitrate_rebuild = Instant::now();
                            needs_rebuild_for_enc.store(true, Ordering::Release);
                        } else {
                            let rep_fps = if instant {
                                cur_enc_fps
                            } else {
                                applied_fps.min(cur_enc_fps)
                            };
                            let st = ActiveStreamState {
                                fps: rep_fps,
                                bitrate_kbps: new_br,
                                width: cur_enc_w,
                                height: cur_enc_h,
                                encoder_name: encoder.name().to_string(),
                                encoder_hw: encoder.is_hardware(),
                                codec_name: if encoder.is_chroma_444() {
                                    "HEVC 4:4:4".to_string()
                                } else {
                                    encoder.codec().label().to_string()
                                },
                            };
                            if *stream_state_tx.borrow() != st {
                                let _ = stream_state_tx.send(st);
                            }
                        }
                    }

                    // Always clear `force_idr` (never short-circuit behind `slot.meta.force_idr`!)
                    let cleared_idr = force_idr.swap(false, Ordering::AcqRel);
                    let do_idr = slot.meta.force_idr || cleared_idr || wait_idr_after_drop;
                    // Stage 2 S2.2: Pre-encode backpressure drop — if Controller send buffer is
                    // >=75% full (`bp_level >= 2`), drop raw non-keyframe BEFORE GPU encode,
                    // capped at `MAX_PRE_ENCODE_BP_SKIP_STREAK` (3) consecutive frames so the
                    // encoder can NEVER starve `video_tx_task` into a 0-FPS deadlock!
                    if should_skip_pre_encode_bp(
                        do_idr,
                        capture_registry::queue_backpressure_enabled(),
                        tx_backpressure_level.load(Ordering::Relaxed),
                        &mut bp_skip_streak,
                    ) {
                        drop(slot);
                        continue;
                    }
                    let capture_started = slot.meta.capture_started;
                    let cap_delta_10us = slot.meta.cap_delta_10us;
                    let mut extra_flags = slot.meta.extra_flags;
                    if encoder.is_chroma_444() {
                        extra_flags |= qlink_proto::media::FLAG_CHROMA_444;
                    }
                    if encoder.is_intra_refresh_active() {
                        extra_flags |= qlink_proto::media::FLAG_INTRA_REFRESH;
                    }
                    let encode_started = Instant::now();
                    let enc_in_qpc_us = if qlink_media::perf_trace::is_enabled() {
                        let now_qpc = qlink_media::perf_trace::qpc_now_us();
                        let total_since_cap_us = capture_started.elapsed().as_micros() as u64;
                        let cap_us = u64::from(cap_delta_10us) * 10;
                        let enc_queue_us = total_since_cap_us.saturating_sub(cap_us);
                        qlink_media::perf_trace::record_stage(
                            qlink_media::perf_trace::ROLE_HOST,
                            qlink_media::perf_trace::PerfEventKind::EncodeEnqueue,
                            frame_seq.load(Ordering::Relaxed),
                            now_qpc,
                            now_qpc.saturating_sub(enc_queue_us),
                            enc_queue_us.min(u32::MAX as u64) as u32,
                            cap_us.min(u32::MAX as u64) as u32,
                            cur_enc_fps,
                            0,
                            0,
                            u16::from(extra_flags),
                            u32::from(encoder.codec().to_wire_u8()),
                        );
                        now_qpc
                    } else {
                        0
                    };

                    let encode_res = if encoder.is_chroma_444() {
                        // Phase 3B True HEVC 4:4:4 zero-subsampling path: ALWAYS feed BGRA8 VRAM -> NVENC ASIC!
                        // (Never route a 4:4:4 ARGB NVENC encoder into the NV12 4:2:0 branch, which rejects NV12.)
                        let res = encoder.encode_bgra_d3d11_texture(slot.texture(), do_idr);
                        drop(slot);
                        res
                    } else {
                        let cursor_opt = if slot.meta.cursor_baked_needed {
                            slot.meta
                                .cursor_patch
                                .as_ref()
                                .map(|(x, y, w, h, buf)| (*x, *y, *w, *h, buf.as_ref()))
                        } else {
                            None
                        };
                        let nv12_res =
                            encode_gpu.render_bgra_texture_to_nv12_surface(slot.texture(), cursor_opt);
                        // Release VRAM input slot back to `Free` right after GPU VideoProcessorBlt is
                        // submitted in-order on the D3D11 command queue!
                        drop(slot);

                        match nv12_res {
                            Ok(nv12_tex) => {
                                if encoder.is_zero_copy() {
                                    match encoder.encode_d3d11_texture(&nv12_tex, do_idr) {
                                        Ok(pkts) => Ok(pkts),
                                        Err(e) => {
                                            tracing::warn!(
                                                error = %e,
                                                encoder = %encoder.name(),
                                                "Zero-copy D3D11 surface encode failed; falling back to compact NV12 readback"
                                            );
                                            encoder.disable_zero_copy();
                                            match encode_gpu.readback_nv12_surface(&nv12_tex, &mut gpu_nv12)
                                            {
                                                Ok(()) => encoder.encode_nv12_buffer(&gpu_nv12, do_idr),
                                                Err(re) => Err(re),
                                            }
                                        }
                                    }
                                } else {
                                    match encode_gpu.readback_nv12_surface(&nv12_tex, &mut gpu_nv12) {
                                        Ok(()) => encoder.encode_nv12_buffer(&gpu_nv12, do_idr),
                                        Err(e) => Err(e),
                                    }
                                }
                            }
                            Err(e) => {
                                tracing::warn!(error = %e, "GPU VideoProcessor render failed in async encode thread");
                                vram_fatal_for_enc.store(true, Ordering::Release);
                                Err(e)
                            }
                        }
                    };

                    match encode_res {
                        Ok(packets) => {
                            let completed_at = Instant::now();
                            let enc_us = completed_at
                                .saturating_duration_since(encode_started)
                                .as_micros() as u64;
                            let enc_delta_10us = qlink_proto::media::us_to_10us(enc_us);
                            // Host-side encode performance-redundancy safety valve (>=30% headroom):
                            // On hybrid-GPU Optimus laptops or weak GPUs, 120/144fps can exceed the
                            // frame budget (e.g., 16.5ms vs 8.33ms), starving capture & triggering
                            // roller-coaster FPS. Step target_fps down smoothly when ewma > 85% budget.
                            let enc_ms = enc_us as f64 / 1000.0;
                            enc_ewma_ms = if enc_ewma_ms <= 0.0 {
                                enc_ms
                            } else {
                                enc_ewma_ms * 0.80 + enc_ms * 0.20
                            };
                            let frame_budget_ms = 1000.0 / (cur_enc_fps.max(15) as f64);
                            if enc_ewma_ms > frame_budget_ms * 0.85 {
                                enc_overload_since.get_or_insert(completed_at);
                                if enc_overload_since.is_some_and(|t| {
                                    completed_at.saturating_duration_since(t) >= Duration::from_millis(1500)
                                }) && completed_at.saturating_duration_since(last_enc_guard_step)
                                    >= Duration::from_secs(3)
                                {
                                    // Target >=30% compute headroom: 1000 / (enc_ewma_ms * 1.35)
                                    let raw_safe = (1000.0 / (enc_ewma_ms * 1.35)).floor() as u32;
                                    let safe_fps = match raw_safe {
                                        f if f >= 120 => 120,
                                        f if f >= 90 => 90,
                                        f if f >= 60 => 60,
                                        f if f >= 45 => 45,
                                        f if f >= 30 => 30,
                                        _ => 24,
                                    };
                                    if safe_fps < cur_enc_fps {
                                        last_enc_guard_step = completed_at;
                                        enc_overload_since = None;
                                        target_fps_live.store(safe_fps, Ordering::Relaxed);
                                        qlink_media::diagnostics::dev_telemetry().emit(
                                            "WARN",
                                            "CONNECTED",
                                            "media.encoder",
                                            "headroom_fps_guard",
                                            "ok",
                                            0,
                                            "",
                                            "",
                                            &serde_json::json!({
                                                "enc_ewma_ms": (enc_ewma_ms * 10.0).round() / 10.0,
                                                "budget_ms": (frame_budget_ms * 10.0).round() / 10.0,
                                                "from_fps": cur_enc_fps,
                                                "to_fps": safe_fps,
                                                "zero_copy": encoder.is_zero_copy(),
                                            })
                                            .to_string(),
                                        );
                                    }
                                }
                            } else if enc_ewma_ms < frame_budget_ms * 0.65 {
                                enc_overload_since = None;
                            }
                            let produced = !packets.is_empty();
                            let wire_codec = encoder.codec().to_wire_u8();
                            for pkt in packets {
                                let keyframe = pkt.keyframe;
                                if wait_idr_after_drop {
                                    if !keyframe {
                                        force_idr.store(true, Ordering::Release);
                                        continue;
                                    }
                                    wait_idr_after_drop = false;
                                }
                                let fid = frame_seq.fetch_add(1, Ordering::Relaxed);
                                if qlink_media::perf_trace::is_enabled() {
                                    let t_out_qpc = qlink_media::perf_trace::qpc_now_us();
                                    let fl = u16::from(keyframe)
                                        | (u16::from(encoder.is_chroma_444()) << 1)
                                        | (u16::from(encoder.is_hardware()) << 2)
                                        | (u16::from(encoder.is_zero_copy()) << 3);
                                    qlink_media::perf_trace::record_stage(
                                        qlink_media::perf_trace::ROLE_HOST,
                                        qlink_media::perf_trace::PerfEventKind::EncodeOut,
                                        fid,
                                        t_out_qpc,
                                        enc_in_qpc_us,
                                        enc_us.min(u32::MAX as u64) as u32,
                                        pkt.data.len().min(u32::MAX as usize) as u32,
                                        new_br,
                                        u32::from(cap_delta_10us) * 10,
                                        0,
                                        fl,
                                        u32::from(wire_codec),
                                    );
                                }
                                let shared = Arc::new(capture_registry::SharedEncodedFrame {
                                    frame_id: fid,
                                    codec: wire_codec,
                                    keyframe,
                                    data: Arc::from(pkt.data),
                                    encoded_at: completed_at,
                                    capture_started,
                                    cap_delta_10us,
                                    enc_delta_10us,
                                    extra_flags,
                                });
                                let _ = capture_reg.fanout_frame(disp_key, tier, shared);
                            }
                            if produced {
                                consecutive_encode_errors = 0;
                                consecutive_empty_zero_copy = 0;
                            } else if encoder.is_zero_copy() {
                                consecutive_empty_zero_copy =
                                    consecutive_empty_zero_copy.saturating_add(1);
                                if consecutive_empty_zero_copy >= 12 {
                                    tracing::warn!(
                                        encoder = %encoder.name(),
                                        "Zero-copy encode produced 12 consecutive empty outputs; switching to compact NV12 readback"
                                    );
                                    encoder.disable_zero_copy();
                                    consecutive_empty_zero_copy = 0;
                                    force_idr.store(true, Ordering::Release);
                                }
                            }
                        }
                        Err(e) => {
                            consecutive_encode_errors = consecutive_encode_errors.saturating_add(1);
                            tracing::warn!(
                                codec = encoder.codec().label(),
                                error = %e,
                                consecutive = consecutive_encode_errors,
                                "Async VRAM encode frame error"
                            );
                            if consecutive_encode_errors >= 3 {
                                let br_now = target_bitrate.load(Ordering::Relaxed);
                                tracing::warn!(
                                    "Async encoder failed 3x consecutively; falling back to software H.264 MFT"
                                );
                                if let Ok(fallback_enc) =
                                    qlink_win_codec::mf_h264::MfH264Encoder::new(
                                        cur_enc_w, cur_enc_h, cur_enc_fps, br_now, false,
                                    )
                                {
                                    let fb_fps = fallback_enc.fps.min(cur_enc_fps);
                                    let st = ActiveStreamState {
                                        fps: fb_fps,
                                        bitrate_kbps: br_now,
                                        width: cur_enc_w,
                                        height: cur_enc_h,
                                        encoder_name: fallback_enc.name.clone(),
                                        encoder_hw: fallback_enc.is_hardware,
                                        codec_name: fallback_enc.codec.label().to_string(),
                                    };
                                    encoder = Box::new(fallback_enc);
                                    last_bitrate = br_now;
                                    consecutive_encode_errors = 0;
                                    force_idr.store(true, Ordering::Release);
                                    if *stream_state_tx.borrow() != st {
                                        let _ = stream_state_tx.send(st);
                                    }
                                }
                            }
                        }
                    }
                }
            })?;

        Ok(Self {
            ring,
            hdr_converter,
            stop_local,
            needs_rebuild,
            vram_fatal,
            pending_resize,
            can_hot_resize,
            active_codec,
            active_is_hw,
            instant_bitrate_reconfig,
            chroma_444_active,
            applied_fps,
            encoder_name,
            zero_copy_active,
            handle: Some(handle),
        })
    }

    fn request_hot_resize(&self, ew: u32, eh: u32, fps: u32, bitrate_kbps: u32) -> bool {
        if !self.can_hot_resize || ew > 3840 || eh > 2160 {
            return false;
        }
        if let Ok(mut g) = self.pending_resize.lock() {
            *g = Some((ew, eh, fps, bitrate_kbps));
            true
        } else {
            false
        }
    }

    fn shutdown_and_join(&mut self) {
        self.stop_local.store(true, Ordering::Release);
        self.ring.shutdown();
        if let Some(h) = self.handle.take() {
            let _ = h.join();
        }
    }
}

#[cfg(windows)]
impl Drop for VramEncodeWorker {
    fn drop(&mut self) {
        self.shutdown_and_join();
    }
}

/// Secondary-consumer `Low Rendition` loop sharing `High`'s single `VramInputRing` via one
/// GPU `CopyResource` per frame (zero duplicate DXGI capture threads — Invariant I1/I2).
#[cfg(windows)]
fn run_shared_ring_low_encode_loop(
    cfg: &StreamConfig,
    capture_reg: &Arc<capture_registry::CaptureRegistry>,
    disp_key: u32,
    ctrl: &Arc<capture_registry::VideoProducerControl>,
    shared_ring: Arc<qlink_win_codec::vram_ring::VramInputRing>,
    route_is_lan: bool,
) {
    use windows::Win32::Graphics::Direct3D11::{
        ID3D11Texture2D, D3D11_BIND_SHADER_RESOURCE, D3D11_TEXTURE2D_DESC, D3D11_USAGE_DEFAULT,
    };
    use windows::Win32::Graphics::Dxgi::Common::{DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_SAMPLE_DESC};

    let (src_w, src_h) = shared_ring.dimensions();
    let (enc_w, enc_h) = fit_dimensions(
        src_w,
        src_h,
        ctrl.max_encode_w.load(Ordering::Relaxed).clamp(640, 1920),
        ctrl.max_encode_h.load(Ordering::Relaxed).clamp(360, 1080),
    );
    let dev = shared_ring.device().clone();
    let desc = D3D11_TEXTURE2D_DESC {
        Width: src_w,
        Height: src_h,
        MipLevels: 1,
        ArraySize: 1,
        Format: DXGI_FORMAT_B8G8R8A8_UNORM,
        SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
        Usage: D3D11_USAGE_DEFAULT,
        BindFlags: D3D11_BIND_SHADER_RESOURCE.0 as u32,
        CPUAccessFlags: 0,
        MiscFlags: 0,
    };
    let mut copy_tex: Option<ID3D11Texture2D> = None;
    if unsafe { dev.CreateTexture2D(&desc, None, Some(&mut copy_tex)) }.is_err() {
        return;
    }
    let Some(copy_tex) = copy_tex else {
        return;
    };
    let Ok(gpu) = qlink_win_codec::gpu_convert::GpuConverter::new_with_colorspace(
        src_w,
        src_h,
        enc_w,
        enc_h,
        Some(&dev),
        qlink_win_codec::gpu_convert::ColorSpaceMode::Bt709Studio,
    ) else {
        return;
    };
    let init_fps = ctrl.target_fps.load(Ordering::Relaxed).clamp(15, 60);
    let init_br = ctrl.target_bitrate.load(Ordering::Relaxed).clamp(1_000, 6_000);
    let Ok((mut encoder, applied_fps)) = open_negotiated_video_encoder(
        qlink_win_codec::codec::VideoCodecKind::H264,
        enc_w,
        enc_h,
        init_fps,
        init_br,
        cfg.prefer_hw,
        Some(&dev),
        true,
        false,
        route_is_lan,
    ) else {
        return;
    };
    let _ = ctrl.stream_state_tx.send(ActiveStreamState {
        fps: applied_fps.min(init_fps),
        bitrate_kbps: init_br,
        width: enc_w,
        height: enc_h,
        encoder_name: encoder.name().to_string(),
        encoder_hw: encoder.is_hardware(),
        codec_name: "H.264".to_string(),
    });

    let mut nv12 = Vec::new();
    let mut last_seq = 0u64;
    let mut last_emit = Instant::now() - Duration::from_secs(1);
    while !ctrl.stop.load(Ordering::Acquire) {
        if !capture_reg.has_subscribers(disp_key, capture_registry::RenditionTier::Low) {
            break;
        }
        let Some((seq, meta)) = shared_ring.snapshot_latest_to_texture(&copy_tex) else {
            break;
        };
        let want_idr = ctrl.force_idr.swap(false, Ordering::AcqRel) || meta.force_idr;
        let fps = ctrl.target_fps.load(Ordering::Relaxed).clamp(10, 30);
        let interval = Duration::from_secs_f64(1.0 / f64::from(fps));
        if seq == last_seq && !want_idr && last_emit.elapsed() < Duration::from_millis(120) {
            std::thread::sleep(Duration::from_millis(8));
            continue;
        }
        if !want_idr && last_emit.elapsed() < interval {
            std::thread::sleep(Duration::from_millis(4));
            continue;
        }
        last_seq = seq;
        let enc_t0 = Instant::now();
        let packets = match gpu.render_bgra_texture_to_nv12_surface(&copy_tex, None) {
            Ok(nv12_tex) => {
                if encoder.is_zero_copy() {
                    encoder
                        .encode_d3d11_texture(&nv12_tex, want_idr)
                        .unwrap_or_default()
                } else if gpu.readback_nv12_surface(&nv12_tex, &mut nv12).is_ok() {
                    encoder
                        .encode_nv12_buffer(&nv12, want_idr)
                        .unwrap_or_default()
                } else {
                    Vec::new()
                }
            }
            Err(_) => Vec::new(),
        };
        for pkt in packets {
            let fid = ctrl.frame_seq.fetch_add(1, Ordering::Relaxed);
            let completed_at = Instant::now();
            let shared = Arc::new(capture_registry::SharedEncodedFrame {
                frame_id: fid,
                codec: encoder.codec().to_wire_u8(),
                data: Arc::from(pkt.data),
                keyframe: pkt.keyframe,
                encoded_at: completed_at,
                capture_started: meta.capture_started,
                extra_flags: meta.extra_flags,
                cap_delta_10us: meta.cap_delta_10us,
                enc_delta_10us: qlink_proto::media::us_to_10us(enc_t0.elapsed().as_micros() as u64),
            });
            let _ = capture_reg.fanout_frame(disp_key, capture_registry::RenditionTier::Low, shared);
            last_emit = completed_at;
        }
    }
}

#[cfg(windows)]
fn run_win_capture_encode_loop(
    cfg: StreamConfig,
    capture_reg: Arc<capture_registry::CaptureRegistry>,
    disp_key: u32,
    tier: capture_registry::RenditionTier,
    ctrl: Arc<capture_registry::VideoProducerControl>,
    route_is_lan: bool,
    route_is_metered: bool,
) {
    use qlink_win_codec::codec::VideoCodecKind;
    use qlink_win_codec::gpu_convert::ColorSpaceMode;

    struct ProducerExitGuard {
        reg: Arc<capture_registry::CaptureRegistry>,
        disp_key: u32,
        tier: capture_registry::RenditionTier,
        ctrl: Arc<capture_registry::VideoProducerControl>,
    }
    impl Drop for ProducerExitGuard {
        fn drop(&mut self) {
            self.ctrl.stop.store(true, Ordering::Release);
            if self.tier == capture_registry::RenditionTier::High {
                self.reg.clear_shared_ring(self.disp_key);
            }
            self.reg
                .force_release_producer(self.disp_key, self.tier, &self.ctrl);
        }
    }
    let _exit_guard = ProducerExitGuard {
        reg: capture_reg.clone(),
        disp_key,
        tier,
        ctrl: ctrl.clone(),
    };

    // Invariant I1/I2 (Shared Single-Capture Dual Rendition):
    // When `Low` spawns while `High` already owns DXGI/WGC capture on `disp_key`, consume frames
    // directly from `High`'s shared `VramInputRing` via single VRAM `CopyResource` (<0.3ms)
    // without spawning a second capture thread! Falls through to own capture only if `High` stops.
    if tier == capture_registry::RenditionTier::Low {
        if let Some(shared_ring) = capture_reg.shared_ring(disp_key) {
            run_shared_ring_low_encode_loop(
                &cfg,
                &capture_reg,
                disp_key,
                &ctrl,
                shared_ring,
                route_is_lan,
            );
            if ctrl.stop.load(Ordering::Acquire) || !capture_reg.has_subscribers(disp_key, tier) {
                return;
            }
        }
    }

    let stop = ctrl.stop.clone();
    let force_idr = ctrl.force_idr.clone();
    let target_bitrate = ctrl.target_bitrate.clone();
    let target_fps = ctrl.target_fps.clone();
    let target_display = ctrl.target_display.clone();
    let reload_capture = ctrl.reload_capture.clone();
    let force_reconfig = ctrl.force_reconfig.clone();
    let capture_mode_label = ctrl.capture_mode_label.clone();
    let active_monitor_rect = ctrl.active_monitor_rect.clone();
    let max_encode_w = ctrl.max_encode_w.clone();
    let max_encode_h = ctrl.max_encode_h.clone();
    let peer_max_w = ctrl.peer_max_w.clone();
    let peer_max_h = ctrl.peer_max_h.clone();
    let auto_quality = ctrl.auto_quality.clone();
    let quality_intent_mode = ctrl.quality_intent_mode.clone();
    let target_min_qp = ctrl.target_min_qp.clone();
    let target_max_qp = ctrl.target_max_qp.clone();
    let tight_vbv = ctrl.tight_vbv.clone();
    let link_clean = ctrl.link_clean.clone();
    let user_scale_pct = ctrl.user_scale_pct.clone();
    let show_native_cursor = ctrl.show_native_cursor.clone();
    let peer_hw_cursor_passthrough = ctrl.peer_hw_cursor_passthrough.clone();
    let hw_cursor_omitted_active = ctrl.hw_cursor_omitted_active.clone();
    let resend_cursor_flag = ctrl.resend_cursor.clone();
    let negotiated_codec = ctrl.negotiated_codec.clone();
    let peer_protocol_v2 = ctrl.peer_protocol_v2.clone();
    let peer_hevc_444_decode = ctrl.peer_hevc_444_decode.clone();
    let cursor_tx = ctrl.cursor_tx.clone();
    let stream_state_tx = ctrl.stream_state_tx.clone();
    let frame_seq = ctrl.frame_seq.clone();
    let tx_backpressure_level = ctrl.tx_backpressure_level.clone();

    let startup_started = Instant::now();
    // Keep desktop capture at normal OS priority so WGC never starves Windows `audiodg.exe`.
    let waiter = qlink_win_codec::timer::HiResWaiter::new();

    // Declared before capture resources so their handles are dropped before desktop restoration.
    let mut input_desktop = desktop::InputDesktop::new().map_err(|e| {
        tracing::warn!(error = %e, "Input desktop binding unavailable; keeping current desktop");
        e
    }).ok();
    let mut active_disp = target_display.load(Ordering::Relaxed);
    let mut capturer = match capture::WinCapturer::open(active_disp) {
        Ok(c) if !c.is_gdi() => c,
        Ok(gdi_cap) => {
            // Auto-Headless Fallback: if we dropped to GDI because the host has 0 active physical
            // monitors (headless server / lid-closed laptop) and a Qlink VDD backend is ready,
            // automatically spawn a virtual super display to restore zero-copy DXGI capture!
            let auto_headless_off = std::env::var("QLINK_NO_AUTO_HEADLESS_VDD")
                .map(|v| v == "1" || v.eq_ignore_ascii_case("true"))
                .unwrap_or(false);
            let no_ccd_displays = qlink_vdd::query_ccd_displays(true).is_empty();
            if !auto_headless_off && no_ccd_displays {
                if let Ok(outcome) =
                    qlink_vdd::VirtualDisplayManager::global().ensure_headless_fallback(1920, 1080, 60)
                {
                    let new_idx = system_ops::find_display_index_by_uid(&outcome.display.monitor_uid)
                        .unwrap_or(0);
                    if let Ok(dxgi_cap) = capture::WinCapturer::open(new_idx) {
                        tracing::info!(
                            uid = %outcome.display.monitor_uid,
                            display = new_idx,
                            "Headless host detected: auto-spawned Qlink Virtual Super Display for zero-copy DXGI!"
                        );
                        active_disp = new_idx;
                        target_display.store(new_idx, Ordering::Relaxed);
                        dxgi_cap
                    } else {
                        gdi_cap
                    }
                } else {
                    gdi_cap
                }
            } else {
                gdi_cap
            }
        }
        Err(e) => {
            // Last-resort headless rescue when even GDI open fails on a completely display-less host.
            let auto_headless_off = std::env::var("QLINK_NO_AUTO_HEADLESS_VDD")
                .map(|v| v == "1" || v.eq_ignore_ascii_case("true"))
                .unwrap_or(false);
            if !auto_headless_off {
                if let Ok(outcome) =
                    qlink_vdd::VirtualDisplayManager::global().ensure_headless_fallback(1920, 1080, 60)
                {
                    let new_idx = system_ops::find_display_index_by_uid(&outcome.display.monitor_uid)
                        .unwrap_or(0);
                    if let Ok(c) = capture::WinCapturer::open(new_idx) {
                        active_disp = new_idx;
                        target_display.store(new_idx, Ordering::Relaxed);
                        c
                    } else {
                        tracing::error!(error = %e, "Failed to open Windows desktop capture even after headless VDD");
                        return;
                    }
                } else {
                    tracing::error!(error = %e, "Failed to open Windows desktop capture");
                    return;
                }
            } else {
                tracing::error!(error = %e, "Failed to open Windows desktop capture");
                return;
            }
        }
    };
    let capture_open_ms = startup_started.elapsed().as_secs_f64() * 1000.0;
    let update_capture_label = |cap: &capture::WinCapturer| {
        if let Ok(mut g) = capture_mode_label.lock() {
            *g = cap.mode_label().into();
        }
    };
    update_capture_label(&capturer);
    let mut cur_rect = capturer.rect();
    if let Ok(mut g) = active_monitor_rect.lock() {
        *g = cur_rect;
    }
    let (src_w, src_h) = (cur_rect.2, cur_rect.3);
    let (mut enc_w, mut enc_h) = compute_scaled_dimensions(
        src_w,
        src_h,
        max_encode_w.load(Ordering::Relaxed),
        max_encode_h.load(Ordering::Relaxed),
        user_scale_pct.load(Ordering::Relaxed),
    );
    let mut enc_fps = target_fps.load(Ordering::Relaxed).clamp(5, 144);
    let init_br = target_bitrate.load(Ordering::Relaxed);
    let mut active_codec = VideoCodecKind::from_wire_u8(negotiated_codec.load(Ordering::Acquire))
        .unwrap_or(VideoCodecKind::H264);
    let mut active_v2_color = peer_protocol_v2.load(Ordering::Acquire);
    let mut active_hevc_444 = peer_hevc_444_decode.load(Ordering::Acquire);

    // Primary Path (Phase 3A.3 R12 + Phase 3B NVENC ULL): Dual-thread 4-slot VramInputRing + async Encode Worker
    // whenever DXGI or WGC capture exposes a D3D11 device!
    let mut vram_worker: Option<VramEncodeWorker> = capturer.d3d11_device().and_then(|dev| {
        match VramEncodeWorker::spawn(
            dev,
            src_w,
            src_h,
            enc_w,
            enc_h,
            enc_fps,
            init_br,
            active_codec,
            active_v2_color,
            active_hevc_444,
            cfg.prefer_hw,
            true,
            route_is_lan,
            capture_reg.clone(),
            disp_key,
            tier,
            frame_seq.clone(),
            stop.clone(),
            force_idr.clone(),
            target_bitrate.clone(),
            target_fps.clone(),
            target_min_qp.clone(),
            target_max_qp.clone(),
            tight_vbv.clone(),
            tx_backpressure_level.clone(),
            ctrl.content_hint.clone(),
            stream_state_tx.clone(),
        ) {
            Ok(w) => {
                if tier == capture_registry::RenditionTier::High {
                    capture_reg.publish_shared_ring(disp_key, w.ring.clone());
                }
                Some(w)
            }
            Err(e) => {
                tracing::warn!(error = %e, "Failed to start dual-thread VramEncodeWorker; falling back to single-thread loop");
                None
            }
        }
    });

    // Fallback Path (GDI or VRAM worker unavailable): single-thread GpuConverter + VideoEncoder
    let mut fallback_gpu: Option<qlink_win_codec::gpu_convert::GpuConverter> = None;
    let mut fallback_encoder: Option<Box<dyn qlink_win_codec::codec::VideoEncoder>> = None;
    let mut fallback_applied_fps = enc_fps;

    let publish_fallback_state = |enc: &dyn qlink_win_codec::codec::VideoEncoder,
                                  actual_fps: u32,
                                  actual_br: u32,
                                  w: u32,
                                  h: u32| {
        let next = ActiveStreamState {
            fps: actual_fps,
            bitrate_kbps: actual_br,
            width: w,
            height: h,
            encoder_name: enc.name().to_string(),
            encoder_hw: enc.is_hardware(),
            codec_name: enc.codec().label().to_string(),
        };
        if *stream_state_tx.borrow() != next {
            let _ = stream_state_tx.send(next);
        }
    };

    if vram_worker.is_none() {
        let color_mode = if active_v2_color {
            ColorSpaceMode::Bt709Studio
        } else {
            ColorSpaceMode::Bt601Studio
        };
        fallback_gpu = qlink_win_codec::gpu_convert::GpuConverter::new_with_colorspace(
            src_w,
            src_h,
            enc_w,
            enc_h,
            capturer.d3d11_device(),
            color_mode,
        )
        .ok();
        let shared_dev = capturer
            .d3d11_device()
            .or_else(|| fallback_gpu.as_ref().map(|g| g.device()));
        match open_negotiated_video_encoder(
            active_codec,
            enc_w,
            enc_h,
            enc_fps,
            init_br,
            cfg.prefer_hw,
            shared_dev,
            true,
            false,
            route_is_lan,
        ) {
            Ok((enc, afps)) => {
                fallback_applied_fps = afps;
                active_codec = enc.codec();
                publish_fallback_state(enc.as_ref(), afps.min(enc_fps), init_br, enc_w, enc_h);
                fallback_encoder = Some(enc);
            }
            Err(e) => {
                tracing::error!(error = %e, "Failed to initialize fallback video encoder");
                return;
            }
        }
    } else if let Some(ref w) = vram_worker {
        active_codec = w.active_codec;
        tracing::info!(
            capture = format!("{src_w}x{src_h}@({}, {})", cur_rect.0, cur_rect.1),
            encode = format!("{enc_w}x{enc_h}@{}fps", w.applied_fps),
            capture_mode = capturer.mode_label(),
            codec = w.active_codec.label(),
            chroma_444 = w.chroma_444_active,
            instant_reconfig = w.instant_bitrate_reconfig,
            encoder = %w.encoder_name,
            hw = w.active_is_hw,
            zero_copy = w.zero_copy_active,
            vram_ring_slots = w.ring.slot_count(),
            capture_open_ms,
            encoder_open_ms = startup_started.elapsed().as_secs_f64() * 1000.0 - capture_open_ms,
            "Phase 3B dual-thread 4-slot VRAM Ring capture->encode pipeline started"
        );
    }

    let mut gpu_nv12 = Vec::new();
    let mut last_bitrate = init_br;
    let mut last_frame: Option<capture::CapturedFrame> = None;
    let mut cursor_overlay = cursor::FrameCursorOverlay::default();
    let mut prev_draw_cursor = show_native_cursor.load(Ordering::Relaxed);
    let mut last_emit = Instant::now() - Duration::from_secs(2);
    let mut last_damage_at = Instant::now();
    let mut last_dxgi_retry = Instant::now();
    let mut cadence = qlink_media::pipeline::FrameCadence::new(Instant::now());
    let mut rate_limiter = qlink_media::pipeline::CaptureRateLimiter::new();
    let mut encode_sqc = qlink_media::sqc::EncodeSqc::new();
    let mut content_probe = qlink_media::operating_point::ContentProbe::new();
    let mut consecutive_encode_errors: u32 = 0;
    let mut consecutive_empty_zero_copy: u32 = 0;
    let mut failed_reconfig: Option<(u32, u32, u32, u8, bool, bool)> = None;
    let mut need_bitrate_reconfig = false;
    let mut last_bitrate_rebuild = Instant::now() - Duration::from_secs(5);
    let mut hdr_vram_disabled = false;
    let mut wait_idr_after_drop = false;
    let mut dxgi_retry_interval = Duration::from_secs(3);
    let mut last_gdi_res_check = Instant::now();

    let rebuild_pipeline = |cap: &capture::WinCapturer,
                            sw: u32,
                            sh: u32,
                            ew: u32,
                            eh: u32,
                            fps: u32,
                            br: u32,
                            want_codec: VideoCodecKind,
                            v2_color: bool,
                            peer_444: bool,
                            allow_sw_fallback: bool,
                            vram_disabled: bool,
                            vram_worker: &mut Option<VramEncodeWorker>,
                            fallback_gpu: &mut Option<qlink_win_codec::gpu_convert::GpuConverter>,
                            fallback_encoder: &mut Option<Box<dyn qlink_win_codec::codec::VideoEncoder>>,
                            fallback_applied_fps: &mut u32| -> bool {
        if let Some(mut old_w) = vram_worker.take() {
            old_w.shutdown_and_join();
        }
        *fallback_encoder = None;
        *fallback_gpu = None;

        if !vram_disabled {
            if let Some(dev) = cap.d3d11_device() {
                match VramEncodeWorker::spawn(
                    dev,
                    sw,
                    sh,
                    ew,
                    eh,
                    fps,
                    br,
                    want_codec,
                    v2_color,
                    peer_444,
                    cfg.prefer_hw,
                    allow_sw_fallback,
                    route_is_lan,
                    capture_reg.clone(),
                    disp_key,
                    tier,
                    frame_seq.clone(),
                    stop.clone(),
                    force_idr.clone(),
                    target_bitrate.clone(),
                    target_fps.clone(),
                    target_min_qp.clone(),
                    target_max_qp.clone(),
                    tight_vbv.clone(),
                    tx_backpressure_level.clone(),
                    ctrl.content_hint.clone(),
                    stream_state_tx.clone(),
                ) {
                    Ok(w) => {
                        *vram_worker = Some(w);
                        return true;
                    }
                    Err(e) => {
                        tracing::warn!(error = %e, "VramEncodeWorker rebuild failed; trying single-thread fallback");
                    }
                }
            }
        }
        let color_mode = if v2_color {
            ColorSpaceMode::Bt709Studio
        } else {
            ColorSpaceMode::Bt601Studio
        };
        if !vram_disabled {
            *fallback_gpu = qlink_win_codec::gpu_convert::GpuConverter::new_with_colorspace(
                sw,
                sh,
                ew,
                eh,
                cap.d3d11_device(),
                color_mode,
            )
            .ok();
        }
        let dev = cap
            .d3d11_device()
            .or_else(|| fallback_gpu.as_ref().map(|g| g.device()));
        match open_negotiated_video_encoder(
            want_codec,
            ew,
            eh,
            fps,
            br,
            cfg.prefer_hw,
            dev,
            allow_sw_fallback,
            false,
            route_is_lan,
        ) {
            Ok((enc, afps)) => {
                *fallback_applied_fps = afps;
                publish_fallback_state(enc.as_ref(), afps.min(fps), br, ew, eh);
                *fallback_encoder = Some(enc);
                true
            }
            Err(e) => {
                tracing::warn!(error = %e, "Fallback encoder rebuild failed");
                false
            }
        }
    };

    let idle_grace = if capture_registry::resource_reap_enabled() {
        capture_registry::RENDITION_GRACE_PERIOD
    } else {
        Duration::from_millis(200)
    };
    let mut empty_since: Option<Instant> = None;
    while !stop.load(Ordering::Relaxed) {
        if capture_reg.has_subscribers(disp_key, tier) {
            empty_since = None;
        } else {
            let started = *empty_since.get_or_insert_with(Instant::now);
            if started.elapsed() >= idle_grace
                && capture_reg.release_producer_if_empty(disp_key, tier, &ctrl)
            {
                stop.store(true, Ordering::Release);
                break;
            }
            waiter.sleep_for(Duration::from_millis(25));
            continue;
        }
        let want_disp = target_display.load(Ordering::Relaxed);
        let cur_fps = target_fps.load(Ordering::Relaxed).clamp(5, 144);
        let want_codec = VideoCodecKind::from_wire_u8(negotiated_codec.load(Ordering::Acquire))
            .unwrap_or(VideoCodecKind::H264);
        let want_v2_color = peer_protocol_v2.load(Ordering::Acquire);
        let want_444 = peer_hevc_444_decode.load(Ordering::Acquire);
        let mut capturer_replaced = false;

        if let Some(ref w) = vram_worker {
            if w.vram_fatal.load(Ordering::Acquire) {
                hdr_vram_disabled = true;
                need_bitrate_reconfig = true;
            }
            if w.needs_rebuild.swap(false, Ordering::AcqRel) {
                need_bitrate_reconfig = true;
            }
        }

        // ANTI-VIDEO-DEATH SELF-HEAL GUARD:
        // `rebuild_pipeline` drops old encoders before creating new ones. If a transient DWM modeset
        // (e.g. SetResolution / ChangeDisplaySettingsExW) caused NVENC/DXGI init to fail leaving BOTH
        // `vram_worker` and `fallback_encoder` as `None`, recover unconditionally so video can NEVER
        // freeze at 0.0 FPS permanently!
        if vram_worker.is_none() && fallback_encoder.is_none() {
            tracing::warn!(
                display = active_disp,
                "Video pipeline has no active encoder after transient modeset/error; auto-recovering!"
            );
            waiter.sleep_for(Duration::from_millis(120));
            failed_reconfig = None;
            hdr_vram_disabled = false;
            if let Ok(fresh_cap) = capture::WinCapturer::open(want_disp) {
                active_disp = want_disp;
                capturer = fresh_cap;
                update_capture_label(&capturer);
                cur_rect = capturer.rect();
                if let Ok(mut g) = active_monitor_rect.lock() {
                    *g = cur_rect;
                }
            }
            let br_now = target_bitrate.load(Ordering::Relaxed);
            let pmw = peer_max_w.load(Ordering::Acquire);
            let pmh = peer_max_h.load(Ordering::Acquire);
            let (eff_mw, eff_mh) = qlink_media::operating_point::effective_max_dimensions(
                cur_rect.2,
                cur_rect.3,
                max_encode_w.load(Ordering::Acquire),
                max_encode_h.load(Ordering::Acquire),
                pmw.max(2560),
                pmh.max(1440),
            );
            let (rec_ew, rec_eh) = compute_scaled_dimensions(
                cur_rect.2,
                cur_rect.3,
                eff_mw,
                eff_mh,
                user_scale_pct.load(Ordering::Acquire),
            );
            if rebuild_pipeline(
                &capturer,
                cur_rect.2,
                cur_rect.3,
                rec_ew,
                rec_eh,
                cur_fps,
                br_now,
                want_codec,
                want_v2_color,
                false,
                true,
                false,
                &mut vram_worker,
                &mut fallback_gpu,
                &mut fallback_encoder,
                &mut fallback_applied_fps,
            ) {
                enc_w = rec_ew;
                enc_h = rec_eh;
                enc_fps = cur_fps;
                active_codec = want_codec;
                active_v2_color = want_v2_color;
                active_hevc_444 = false;
                last_bitrate = br_now;
                consecutive_encode_errors = 0;
                force_idr.store(true, Ordering::Release);
            } else {
                waiter.sleep_for(Duration::from_millis(200));
                continue;
            }
        }

        if want_disp != active_disp || reload_capture.swap(false, Ordering::AcqRel) {
            dxgi_retry_interval = Duration::from_secs(3);
            // Skip redundant DXGI reopen + NVENC teardown when DXGI_ERROR_ACCESS_LOST already
            // fast-recovered onto the exact same display and fresh OS resolution!
            let already_matched = want_disp == active_disp
                && !capturer.is_gdi()
                && vram_worker.is_some()
                && capture::GdiCapturer::query_display_rect(want_disp)
                    .is_some_and(|(rx, ry, rw, rh)| (rx, ry, rw as u32, rh as u32) == cur_rect);
            if !already_matched {
                if let Ok(new_cap) = capture::WinCapturer::open(want_disp) {
                    active_disp = want_disp;
                    capturer = new_cap;
                    capturer_replaced = true;
                }
            }
        } else if capturer.is_gdi() && last_dxgi_retry.elapsed() >= dxgi_retry_interval {
            last_dxgi_retry = Instant::now();
            if let Some(binding) = input_desktop.as_mut() {
                let _ = binding.refresh();
            } else {
                input_desktop = desktop::InputDesktop::new().ok();
            }
            if let Ok(new_dxgi) = capture::DxgiCapturer::open(active_disp) {
                tracing::info!(
                    adapter = %new_dxgi.adapter_name,
                    width = new_dxgi.width,
                    height = new_dxgi.height,
                    "Upgraded capture from GDI back to zero-copy DXGI"
                );
                dxgi_retry_interval = Duration::from_secs(3);
                capturer = capture::WinCapturer::Dxgi(new_dxgi);
                capturer_replaced = true;
            } else if let Ok(new_wgc) = capture::WgcCapturer::open(active_disp) {
                tracing::info!(
                    adapter = %new_wgc.adapter_name,
                    width = new_wgc.width,
                    height = new_wgc.height,
                    "Upgraded capture from GDI to zero-copy WGC VRAM capture"
                );
                dxgi_retry_interval = Duration::from_secs(3);
                capturer = capture::WinCapturer::Wgc(new_wgc);
                capturer_replaced = true;
            } else {
                dxgi_retry_interval = (dxgi_retry_interval * 2).min(Duration::from_secs(8));
            }
        } else if capturer.is_gdi() && last_gdi_res_check.elapsed() >= Duration::from_secs(3) {
            last_gdi_res_check = Instant::now();
            if let Some((rx, ry, rw, rh)) = capture::GdiCapturer::query_display_rect(active_disp) {
                if (rx, ry, rw as u32, rh as u32) != cur_rect {
                    if let Ok(new_gdi) = capture::GdiCapturer::open_display(active_disp) {
                        dxgi_retry_interval = Duration::from_secs(3);
                        capturer = capture::WinCapturer::Gdi(new_gdi);
                        capturer_replaced = true;
                    }
                }
            }
        }

        if capturer_replaced {
            update_capture_label(&capturer);
            cur_rect = capturer.rect();
            if let Ok(mut g) = active_monitor_rect.lock() {
                *g = cur_rect;
            }
            last_frame = None;
            failed_reconfig = None;
            need_bitrate_reconfig = false;
            hdr_vram_disabled = false;
            consecutive_empty_zero_copy = 0;
            let br_now = target_bitrate.load(Ordering::Relaxed);
            let pmw = peer_max_w.load(Ordering::Acquire);
            let pmh = peer_max_h.load(Ordering::Acquire);
            let (eff_pmw, eff_pmh) = if br_now >= 28_000 {
                (pmw.max(3840), pmh.max(2160))
            } else if br_now >= 8_000 {
                (pmw.max(2560), pmh.max(1440))
            } else {
                (pmw, pmh)
            };
            let (eff_mw, eff_mh) = qlink_media::operating_point::effective_max_dimensions(
                cur_rect.2,
                cur_rect.3,
                max_encode_w.load(Ordering::Acquire),
                max_encode_h.load(Ordering::Acquire),
                eff_pmw,
                eff_pmh,
            );
            let (new_ew, new_eh) = compute_scaled_dimensions(
                cur_rect.2,
                cur_rect.3,
                eff_mw,
                eff_mh,
                user_scale_pct.load(Ordering::Acquire),
            );
            if rebuild_pipeline(
                &capturer,
                cur_rect.2,
                cur_rect.3,
                new_ew,
                new_eh,
                cur_fps,
                br_now,
                want_codec,
                want_v2_color,
                want_444,
                true,
                hdr_vram_disabled,
                &mut vram_worker,
                &mut fallback_gpu,
                &mut fallback_encoder,
                &mut fallback_applied_fps,
            ) {
                enc_w = new_ew;
                enc_h = new_eh;
                enc_fps = cur_fps;
                active_codec = want_codec;
                active_v2_color = want_v2_color;
                active_hevc_444 = want_444;
                last_bitrate = br_now;
                consecutive_encode_errors = 0;
            }
            force_idr.store(true, Ordering::Release);
        }

        // Smooth encoder-only resize, FPS resync, codec switch, color-space/4:4:4 switch, or bitrate-rebuild
        let explicit_reconfig = force_reconfig.swap(false, Ordering::AcqRel);
        if explicit_reconfig {
            failed_reconfig = None;
            let has_instant_br = vram_worker
                .as_ref()
                .is_some_and(|w| w.instant_bitrate_reconfig);
            if !has_instant_br && target_bitrate.load(Ordering::Relaxed) != last_bitrate {
                need_bitrate_reconfig = true;
            }
        }
        let (want_ew, want_eh, eff_fps) = {
            let cfg_mw = max_encode_w.load(Ordering::Acquire);
            let cfg_mh = max_encode_h.load(Ordering::Acquire);
            let pmw = peer_max_w.load(Ordering::Acquire);
            let pmh = peer_max_h.load(Ordering::Acquire);
            let sc = user_scale_pct.load(Ordering::Acquire);
            let br_now = target_bitrate.load(Ordering::Relaxed);
            let proto_codec = match want_codec {
                VideoCodecKind::Hevc => qlink_proto::control::VideoCodec::H265,
                VideoCodecKind::Av1 => qlink_proto::control::VideoCodec::Av1,
                VideoCodecKind::H264 => qlink_proto::control::VideoCodec::H264,
            };
            let intent = qlink_proto::control::QualityIntentMode::try_from(
                quality_intent_mode.load(Ordering::Acquire) as i32,
            )
            .unwrap_or(qlink_proto::control::QualityIntentMode::Auto);
            tight_vbv.store(
                !route_is_lan || intent == qlink_proto::control::QualityIntentMode::Gaming,
                Ordering::Relaxed,
            );
            // Fuse explicit scene intent (`OfficeText` / `Gaming`) with ContentProbe so scene presets
            // genuinely govern NVENC AQ/QP/temporal-AQ instead of being overwritten by ContentProbe!
            let cur_content = content_probe.current();
            let hint_u8 = match intent {
                qlink_proto::control::QualityIntentMode::OfficeText => match cur_content {
                    qlink_media::operating_point::ContentClass::Static => 0u8,
                    _ => 1u8,
                },
                // In Gaming mode, still allow Static(0) on completely idle text desktops so IDE/doc
                // screens benefit from crisp low-QP I-frames instead of Motion's softer quantization!
                qlink_proto::control::QualityIntentMode::Gaming => match cur_content {
                    qlink_media::operating_point::ContentClass::Static => 0u8,
                    _ => 2u8,
                },
                _ => match cur_content {
                    qlink_media::operating_point::ContentClass::Static => 0u8,
                    qlink_media::operating_point::ContentClass::OfficeText => 1u8,
                    qlink_media::operating_point::ContentClass::Motion => 2u8,
                },
            };
            ctrl.content_hint.store(hint_u8, Ordering::Relaxed);
            if let Some(ref enc) = fallback_encoder {
                enc.set_content_hint(qlink_win_codec::codec::EncoderContentHint::from_u8(
                    hint_u8,
                ));
            }
            // Strict priority rule (v2.1.6-dev):
            // - ONLY Auto quality mode (`auto_quality == true`) adapts resolution via EncodeSqc
            //   (respecting optional manual scale factor `sc` if < 100).
            // - Manual quality presets have highest priority and strictly lock resolution to the user's
            //   chosen tier (`manual_bitrate_ceiling`), eliminating 365x mid-session resize oscillation!
            if auto_quality.load(Ordering::Relaxed) {
                let s2_cap_opt = qlink_media::pipeline::capture_opt_enabled();
                encode_sqc.set_recent_input_wake(
                    s2_cap_opt && ctrl.input_active_within_ms(1500),
                );
                let is_link_clean = link_clean.load(Ordering::Relaxed);
                let op = encode_sqc.select_operating_point(
                    cur_rect.2,
                    cur_rect.3,
                    cfg_mw,
                    cfg_mh,
                    pmw,
                    pmh,
                    br_now,
                    cur_fps,
                    proto_codec,
                    intent,
                    cur_content,
                    is_link_clean,
                    Instant::now(),
                );
                debug_assert_eq!(encode_sqc.recorder.conflicts(), 0);
                target_min_qp.store(op.min_qp, Ordering::Relaxed);
                target_max_qp.store(op.max_qp, Ordering::Relaxed);
                let (base_w_ref, _) = qlink_media::operating_point::effective_max_dimensions(
                    cur_rect.2, cur_rect.3, cfg_mw, cfg_mh, pmw, pmh,
                );
                let next_notice =
                    qlink_media::operating_point::OperatingPointSelector::format_degradation_notice(
                        base_w_ref,
                        op.width,
                        cur_fps,
                        op.fps,
                        op.tier_index,
                        cur_content,
                        is_link_clean,
                    )
                    .unwrap_or_default();
                let notice_changed = ctrl
                    .degradation_notice
                    .lock()
                    .map(|mut g| {
                        if *g != next_notice {
                            *g = next_notice;
                            true
                        } else {
                            false
                        }
                    })
                    .unwrap_or(false);
                if notice_changed {
                    stream_state_tx.send_modify(|_| {});
                }
                if sc < 100 {
                    let (sw, sh) = compute_scaled_dimensions(op.width, op.height, op.width, op.height, sc);
                    (sw, sh, op.fps)
                } else {
                    (op.width, op.height, op.fps)
                }
            } else {
                // Clear any stale Auto-mode degradation HUD notice when entering Manual mode.
                if let Ok(mut g) = ctrl.degradation_notice.lock() {
                    if !g.is_empty() {
                        g.clear();
                        stream_state_tx.send_modify(|_| {});
                    }
                }
                // Manual quality tiers + Scene Intent strictly lock resolution on `manual_ceil`
                // (never dynamic `br_now`), so congestion never triggers mid-session encoder rebuilds!
                let manual_ceil = ctrl.manual_bitrate_ceiling.load(Ordering::Relaxed).max(br_now);
                let (eff_pmw, eff_pmh) = if manual_ceil >= 28_000
                    || (intent == qlink_proto::control::QualityIntentMode::OfficeText && manual_ceil >= 8_000)
                {
                    (pmw.max(3840), pmh.max(2160))
                } else if manual_ceil >= 8_000 {
                    (pmw.max(2560), pmh.max(1440))
                } else {
                    (pmw, pmh)
                };
                let (mut eff_mw, mut eff_mh) = qlink_media::operating_point::effective_max_dimensions(
                    cur_rect.2, cur_rect.3, cfg_mw, cfg_mh, eff_pmw, eff_pmh,
                );
                let mut manual_fps = cur_fps;
                match intent {
                    qlink_proto::control::QualityIntentMode::PowerSave => {
                        (eff_mw, eff_mh) = qlink_media::operating_point::effective_max_dimensions(
                            eff_mw, eff_mh, 1920, 1080, 0, 0,
                        );
                        manual_fps = manual_fps.min(30);
                    }
                    qlink_proto::control::QualityIntentMode::OfficeText => {
                        // Manual OfficeText strictly honors the user's chosen FPS (highest priority);
                        // never silently clamp manual 60fps down to 24fps on WAN links!
                    }
                    qlink_proto::control::QualityIntentMode::Gaming => {
                        // Gaming: cap resolution at 1080p only if the user's manual preset is < 12M
                        // (locked on `manual_ceil`, never resizing mid-session on congestion!).
                        if !route_is_lan && manual_ceil < 12_000 {
                            (eff_mw, eff_mh) = qlink_media::operating_point::effective_max_dimensions(
                                eff_mw, eff_mh, 1920, 1080, 0, 0,
                            );
                        }
                    }
                    _ => {}
                }
                let (min_qp, max_qp) = qlink_media::operating_point::OperatingPointSelector::qp_bounds_for(
                    proto_codec, br_now, intent,
                );
                target_min_qp.store(min_qp, Ordering::Relaxed);
                target_max_qp.store(max_qp, Ordering::Relaxed);
                let (sw, sh) = compute_scaled_dimensions(cur_rect.2, cur_rect.3, eff_mw, eff_mh, sc);
                (sw, sh, manual_fps)
            }
        };
        let cur_fps = eff_fps.clamp(5, 144);
        let desired_cfg = (
            want_ew,
            want_eh,
            cur_fps,
            want_codec.to_wire_u8(),
            want_v2_color,
            want_444,
        );
        // Decouple routine FPS changes from GPU encoder teardown, EXCEPT when crossing up from
        // <=60fps (NVENC P3 slow preset) into >=90fps (needs P1+ULL to avoid 5.9ms headroom_fps_guard!).
        let need_preset_upgrade = cur_fps >= 90
            && enc_fps < 90
            && vram_worker
                .as_ref()
                .is_some_and(|w| w.instant_bitrate_reconfig);
        let need_cfg_change = (want_ew, want_eh) != (enc_w, enc_h)
            || want_codec != active_codec
            || want_v2_color != active_v2_color
            || want_444 != active_hevc_444
            || need_preset_upgrade;
        if (need_cfg_change && failed_reconfig != Some(desired_cfg)) || need_bitrate_reconfig {
            let was_bitrate_only = need_bitrate_reconfig && !need_cfg_change;
            need_bitrate_reconfig = false;
            let br_now = target_bitrate.load(Ordering::Relaxed);
            let resolution_only_change = (want_ew, want_eh) != (enc_w, enc_h)
                && want_codec == active_codec
                && want_v2_color == active_v2_color
                && want_444 == active_hevc_444
                && !need_preset_upgrade
                && !was_bitrate_only;
            if resolution_only_change
                && vram_worker
                    .as_ref()
                    .is_some_and(|w| w.request_hot_resize(want_ew, want_eh, cur_fps, br_now))
            {
                enc_w = want_ew;
                enc_h = want_eh;
                enc_fps = cur_fps;
                last_bitrate = br_now;
                failed_reconfig = None;
                // NOTE: `reconfigure_resolution` already sets `NV_ENC_RECONFIGURE_PARAMS.flags = resetEncoder | forceIDR`;
                // do NOT set `force_idr` again or NVENC emits 2 back-to-back IDR bursts!
                tracing::info!(
                    encode = format!("{enc_w}x{enc_h}@{enc_fps}fps ({br_now}kbps)"),
                    "M2 NVENC hot resolution reconfigure queued (<2ms, zero pipeline teardown, single IDR)"
                );
            } else {
            let keep_hw_only = cfg.prefer_hw
                && vram_worker
                    .as_ref()
                    .map(|w| w.active_is_hw)
                    .or_else(|| fallback_encoder.as_ref().map(|e| e.is_hardware()))
                    .unwrap_or(false)
                && want_codec == active_codec;
            if rebuild_pipeline(
                &capturer,
                cur_rect.2,
                cur_rect.3,
                want_ew,
                want_eh,
                cur_fps,
                br_now,
                want_codec,
                want_v2_color,
                want_444,
                !keep_hw_only,
                hdr_vram_disabled,
                &mut vram_worker,
                &mut fallback_gpu,
                &mut fallback_encoder,
                &mut fallback_applied_fps,
            ) {
                enc_w = want_ew;
                enc_h = want_eh;
                enc_fps = cur_fps;
                active_codec = want_codec;
                active_v2_color = want_v2_color;
                active_hevc_444 = want_444;
                last_bitrate = br_now;
                last_bitrate_rebuild = Instant::now();
                failed_reconfig = None;
                consecutive_encode_errors = 0;
                consecutive_empty_zero_copy = 0;
                force_idr.store(true, Ordering::Release);
                tracing::info!(
                    encode = format!("{enc_w}x{enc_h}@{enc_fps}fps ({br_now}kbps)"),
                    codec = want_codec.label(),
                    chroma_444 = vram_worker.as_ref().is_some_and(|w| w.chroma_444_active),
                    instant_reconfig = vram_worker.as_ref().is_some_and(|w| w.instant_bitrate_reconfig),
                    v2_bt709 = active_v2_color,
                    dual_thread = vram_worker.is_some(),
                    "Reconfigured Phase 3B video pipeline for live codec/quality/FPS change"
                );
            } else if vram_worker.is_none() && fallback_encoder.is_none() {
                // Never leave pipeline dead after a failed HW-only reconfigure: immediately retry
                // with software fallback allowed (and leave `failed_reconfig = None` for self-heal!).
                failed_reconfig = None;
                let _ = rebuild_pipeline(
                    &capturer,
                    cur_rect.2,
                    cur_rect.3,
                    want_ew,
                    want_eh,
                    cur_fps,
                    br_now,
                    want_codec,
                    want_v2_color,
                    false,
                    true,
                    hdr_vram_disabled,
                    &mut vram_worker,
                    &mut fallback_gpu,
                    &mut fallback_encoder,
                    &mut fallback_applied_fps,
                );
                force_idr.store(true, Ordering::Release);
            } else if !was_bitrate_only {
                failed_reconfig = Some(desired_cfg);
            }
            }
        }

        if cur_fps != enc_fps {
            enc_fps = cur_fps;
            stream_state_tx.send_modify(|st| st.fps = cur_fps);
        }
        let frame_interval = Duration::from_nanos(1_000_000_000 / u64::from(cur_fps));
        if vram_worker.is_none() {
            let new_br = target_bitrate.load(Ordering::Relaxed);
            if new_br != last_bitrate {
                if let Some(ref enc) = fallback_encoder {
                    let instant = enc.supports_instant_bitrate_reconfigure();
                    let accepted = enc.set_bitrate_kbps(new_br);
                    let delta_ratio = new_br.abs_diff(last_bitrate) as f32
                        / last_bitrate.max(1) as f32;
                    last_bitrate = new_br;
                    if (!accepted || (!instant && delta_ratio >= 0.15))
                        && last_bitrate_rebuild.elapsed() >= Duration::from_millis(1500)
                    {
                        last_bitrate_rebuild = Instant::now();
                        need_bitrate_reconfig = true;
                    } else {
                        publish_fallback_state(
                            enc.as_ref(),
                            fallback_applied_fps.min(cur_fps),
                            new_br,
                            enc_w,
                            enc_h,
                        );
                    }
                }
            }
        }

        // M2 Event-Driven Capture:
        // - DXGI/WGC: NO fixed-phase pre-sleep! Only sleep rate-limiter deficit when a 144/240Hz display
        //   exceeds `target_fps`; otherwise block directly inside `AcquireNextFrame(wait_ms)` so screen
        //   changes wake in <0.5ms (eliminating 8-37ms cadence latency!).
        // - GDI fallback: retain fixed-phase `FrameCadence` since synchronous BitBlt never blocks on VSync.
        let s2_cap_opt = qlink_media::pipeline::capture_opt_enabled();
        let input_recent = s2_cap_opt && ctrl.input_active_within_ms(1500);
        let keepalive_iv = qlink_media::pipeline::static_keepalive_interval_interactive(
            last_damage_at.elapsed(),
            route_is_metered,
            input_recent,
            frame_interval,
        );
        let wait_ms = if capturer.is_gdi() {
            let delay = cadence.delay(Instant::now());
            if !delay.is_zero() {
                waiter.sleep_for(delay);
            }
            frame_interval.as_millis().clamp(1, 2) as u32
        } else {
            let deficit = rate_limiter.deficit(Instant::now(), frame_interval);
            if !deficit.is_zero() {
                waiter.sleep_for(deficit);
            }
            let rem_keepalive = keepalive_iv.saturating_sub(last_emit.elapsed());
            // Stage 2 S2.1: Halve idle wakeups on static desktop (>=500ms untouched), but wake
            // immediately (<=4ms poll cap) on authorized remote input for zero-lag first frame!
            let max_wait = if input_recent {
                4
            } else if last_damage_at.elapsed() >= Duration::from_millis(500)
                && !force_idr.load(Ordering::Acquire)
            {
                16
            } else {
                8
            };
            rem_keepalive.as_millis().clamp(1, max_wait) as u32
        };
        let capture_started = Instant::now();

        // Cursor polling & R7 hardware cursor passthrough gate (runs on Capture thread)
        let cursor_changed = cursor_overlay.poll();
        if resend_cursor_flag.swap(false, Ordering::AcqRel) {
            cursor_overlay.force_resend_shape();
        }
        if let Some(shape) = cursor_overlay.take_shape_update() {
            let _ = cursor_tx.send(shape);
        }
        let draw_cursor = show_native_cursor.load(Ordering::Relaxed);
        let cursor_vis_toggled = draw_cursor != prev_draw_cursor;
        prev_draw_cursor = draw_cursor;
        // R7 Hardware Cursor Passthrough: active whenever Viewer supports HW cursor passthrough,
        // capturer omits the cursor from the captured desktop frame (DXGI or WGC with
        // SetIsCursorCaptureEnabled(false)), and current cursor is <=64x64 eligible.
        // Must NOT be gated by `draw_cursor`, because Controller sets `show_native_cursor = false`!
        let hw_cursor_omit = peer_hw_cursor_passthrough.load(Ordering::Acquire)
            && capturer.supports_cursor_omission()
            && cursor_overlay.cursor_eligible_for_hw_passthrough();
        hw_cursor_omitted_active.store(hw_cursor_omit, Ordering::Release);
        let bake_cursor = draw_cursor && !hw_cursor_omit;
        let extra_flags = if hw_cursor_omit {
            qlink_proto::media::FLAG_CURSOR_OMITTED
        } else {
            0
        };

        // =========================================================================
        // PRIMARY PATH (Phase 3A.3 R12): Dual-Thread 4-Slot VRAM Input Ring!
        // Capture thread holds D3D11 lock < 0.3ms and returns immediately to VSync!
        // =========================================================================
        if let (cap @ (capture::WinCapturer::Dxgi(_) | capture::WinCapturer::Wgc(_)), Some(ref worker)) =
            (&mut capturer, &vram_worker)
        {
            let cursor_patch = if bake_cursor {
                cursor_overlay.current_cursor_for_monitor(cur_rect.0, cur_rect.1)
            } else {
                None
            };
            let want_idr = force_idr.load(Ordering::Acquire);
            let meta = qlink_win_codec::vram_ring::CapturedSlotMeta {
                capture_started,
                cap_delta_10us: 0,
                extra_flags,
                hdr_tonemapped: false,
                cursor_baked_needed: bake_cursor,
                cursor_patch: cursor_patch.clone(),
                force_idr: want_idr,
            };
            let vram_res = match cap {
                capture::WinCapturer::Dxgi(dxgi) => {
                    dxgi.acquire_to_vram_ring(wait_ms, &worker.ring, &worker.hdr_converter, meta)
                }
                capture::WinCapturer::Wgc(wgc) => {
                    wgc.acquire_to_vram_ring(wait_ms, &worker.ring, &worker.hdr_converter, meta)
                }
                capture::WinCapturer::Gdi(_) => unreachable!(),
            };
            let cap_delta_10us = qlink_proto::media::us_to_10us(
                capture_started.elapsed().as_micros() as u64,
            );
            match vram_res {
                Ok(capture::DxgiAcquireOutcome::Updated) => {
                    let now = Instant::now();
                    last_damage_at = now;
                    content_probe.observe_with_motion(
                        capturer.last_damage_ratio(),
                        capturer.last_move_ratio(),
                        capture_reg.last_encoded_bytes(),
                        now,
                    );
                    rate_limiter.record_emitted_paced(capture_started, now, frame_interval);
                    cadence.started(capture_started, frame_interval);
                    last_emit = now;
                    continue;
                }
                Ok(capture::DxgiAcquireOutcome::PointerOnly) => {
                    let keepalive_due = last_emit.elapsed() >= keepalive_iv;
                    if (cursor_changed && bake_cursor) || cursor_vis_toggled || want_idr || keepalive_due {
                        let is_pure_keepalive = keepalive_due
                            && !(cursor_changed && bake_cursor)
                            && !cursor_vis_toggled
                            && !want_idr;
                        let reemit_flags = if is_pure_keepalive {
                            extra_flags | qlink_proto::media::FLAG_STATIC_KEEPALIVE
                        } else {
                            extra_flags
                        };
                        let reemit_meta = qlink_win_codec::vram_ring::CapturedSlotMeta {
                            capture_started,
                            cap_delta_10us,
                            extra_flags: reemit_flags,
                            hdr_tonemapped: false,
                            cursor_baked_needed: bake_cursor,
                            cursor_patch,
                            force_idr: want_idr,
                        };
                        if worker.ring.republish_last(reemit_meta) {
                            let now = Instant::now();
                            content_probe.observe(0.0, 1_200, now);
                            if s2_cap_opt {
                                rate_limiter.record_emitted_paced(capture_started, now, frame_interval);
                            } else {
                                rate_limiter.record_emitted(now);
                            }
                            cadence.started(capture_started, frame_interval);
                            last_emit = now;
                        }
                    }
                    continue;
                }
                Ok(capture::DxgiAcquireOutcome::Timeout) => {
                    if !worker.ring.has_published_frame() {
                        if let Ok(mut gdi) = capture::GdiCapturer::open_display(active_disp) {
                            if let Ok(seed) = gdi.capture() {
                                let seed_meta = qlink_win_codec::vram_ring::CapturedSlotMeta {
                                    capture_started,
                                    cap_delta_10us,
                                    extra_flags,
                                    hdr_tonemapped: false,
                                    cursor_baked_needed: bake_cursor,
                                    cursor_patch,
                                    force_idr: true,
                                };
                                if worker
                                    .ring
                                    .publish_bgra_cpu_seed(&seed.bgra, seed.stride, seed_meta)
                                    .is_ok()
                                {
                                    let now = Instant::now();
                                    rate_limiter.record_emitted(now);
                                    cadence.started(capture_started, frame_interval);
                                    last_emit = now;
                                }
                            }
                        }
                    } else {
                        let keepalive_due = last_emit.elapsed() >= keepalive_iv;
                        if (cursor_changed && bake_cursor) || cursor_vis_toggled || want_idr || keepalive_due {
                            let is_pure_keepalive = keepalive_due
                                && !(cursor_changed && bake_cursor)
                                && !cursor_vis_toggled
                                && !want_idr;
                            let reemit_flags = if is_pure_keepalive {
                                extra_flags | qlink_proto::media::FLAG_STATIC_KEEPALIVE
                            } else {
                                extra_flags
                            };
                            let reemit_meta = qlink_win_codec::vram_ring::CapturedSlotMeta {
                                capture_started,
                                cap_delta_10us,
                                extra_flags: reemit_flags,
                                hdr_tonemapped: false,
                                cursor_baked_needed: bake_cursor,
                                cursor_patch,
                                force_idr: want_idr,
                            };
                            if worker.ring.republish_last(reemit_meta) {
                                let now = Instant::now();
                                content_probe.observe(0.0, 1_200, now);
                                if s2_cap_opt {
                                    rate_limiter.record_emitted_paced(capture_started, now, frame_interval);
                                } else {
                                    rate_limiter.record_emitted(now);
                                }
                                cadence.started(capture_started, frame_interval);
                                last_emit = now;
                            }
                        }
                    }
                    continue;
                }
                Err(e) => {
                    let err_msg = e.to_string();
                    tracing::warn!(error = %err_msg, "DXGI/WGC VRAM ring capture interrupted; reopening desktop capture");
                    if let Some(binding) = input_desktop.as_mut() {
                        if let Err(e) = binding.refresh() {
                            tracing::warn!(error = %e, "Input desktop refresh denied/unavailable");
                        }
                    } else {
                        input_desktop = desktop::InputDesktop::new().ok();
                    }
                    let mut reopened: Option<capture::WinCapturer> = None;
                    if err_msg.contains("DXGI_ERROR_ACCESS_LOST") {
                        for delay_ms in [10u64, 20, 40] {
                            waiter.sleep_for(Duration::from_millis(delay_ms));
                            if let Ok(dxgi) = capture::DxgiCapturer::open(active_disp) {
                                tracing::info!(
                                    delay_ms,
                                    adapter = %dxgi.adapter_name,
                                    "Fast-recovered DXGI capture after DXGI_ERROR_ACCESS_LOST"
                                );
                                reopened = Some(capture::WinCapturer::Dxgi(dxgi));
                                break;
                            }
                        }
                    } else {
                        waiter.sleep_for(Duration::from_millis(80));
                    }
                    if reopened.is_none() {
                        reopened = capture::WinCapturer::open(active_disp).ok();
                    }
                    if let Some(new_cap) = reopened {
                        capturer = new_cap;
                        update_capture_label(&capturer);
                        cur_rect = capturer.rect();
                        if let Ok(mut g) = active_monitor_rect.lock() {
                            *g = cur_rect;
                        }
                        last_frame = None;
                        hdr_vram_disabled = false;
                        let br_now = target_bitrate.load(Ordering::Relaxed);
                        let pmw = peer_max_w.load(Ordering::Acquire);
                        let pmh = peer_max_h.load(Ordering::Acquire);
                        let (eff_pmw, eff_pmh) = if br_now >= 28_000 {
                            (pmw.max(3840), pmh.max(2160))
                        } else if br_now >= 8_000 {
                            (pmw.max(2560), pmh.max(1440))
                        } else {
                            (pmw, pmh)
                        };
                        let (eff_mw, eff_mh) = qlink_media::operating_point::effective_max_dimensions(
                            cur_rect.2,
                            cur_rect.3,
                            max_encode_w.load(Ordering::Acquire),
                            max_encode_h.load(Ordering::Acquire),
                            eff_pmw,
                            eff_pmh,
                        );
                        let (new_ew, new_eh) = compute_scaled_dimensions(
                            cur_rect.2,
                            cur_rect.3,
                            eff_mw,
                            eff_mh,
                            user_scale_pct.load(Ordering::Acquire),
                        );
                        if rebuild_pipeline(
                            &capturer,
                            cur_rect.2,
                            cur_rect.3,
                            new_ew,
                            new_eh,
                            cur_fps,
                            br_now,
                            want_codec,
                            want_v2_color,
                            want_444,
                            true,
                            hdr_vram_disabled,
                            &mut vram_worker,
                            &mut fallback_gpu,
                            &mut fallback_encoder,
                            &mut fallback_applied_fps,
                        ) {
                            enc_w = new_ew;
                            enc_h = new_eh;
                            enc_fps = cur_fps;
                            active_codec = want_codec;
                            active_v2_color = want_v2_color;
                            active_hevc_444 = want_444;
                            last_bitrate = br_now;
                            consecutive_encode_errors = 0;
                        }
                        force_idr.store(true, Ordering::Release);
                    }
                    continue;
                }
            }
        }

        // =========================================================================
        // FALLBACK PATH: GDI (UAC / RDP / headless) or single-thread fallback
        // =========================================================================
        let mut used_vram_path = false;
        let captured = match (&mut capturer, fallback_gpu.as_ref()) {
            (capture::WinCapturer::Gdi(gdi), Some(gpu)) => {
                let gdi_stride = (gdi.width as usize) * 4;
                if let Ok(slice) = gdi.capture_slice() {
                    used_vram_path = true;
                    gpu.upload_desktop_bgra(slice, gdi_stride).is_ok()
                } else if let Ok(f) = gdi.capture() {
                    last_frame = Some(f);
                    true
                } else {
                    false
                }
            }
            _ => match capturer.acquire_next(wait_ms) {
                Ok(Some(f)) => {
                    last_frame = Some(f);
                    true
                }
                Ok(None) => {
                    if last_frame.is_none() {
                        if let Ok(mut gdi) = capture::GdiCapturer::open_display(active_disp) {
                            if let Ok(seed) = gdi.capture() {
                                last_frame = Some(seed);
                                true
                            } else {
                                false
                            }
                        } else {
                            false
                        }
                    } else {
                        false
                    }
                }
                Err(e) => {
                    tracing::warn!(error = %e, "Fallback capture interrupted; reopening desktop capture");
                    if let Some(binding) = input_desktop.as_mut() {
                        let _ = binding.refresh();
                    } else {
                        input_desktop = desktop::InputDesktop::new().ok();
                    }
                    waiter.sleep_for(Duration::from_millis(120));
                    if let Ok(new_cap) = capture::WinCapturer::open(active_disp) {
                        capturer = new_cap;
                        update_capture_label(&capturer);
                        cur_rect = capturer.rect();
                        if let Ok(mut g) = active_monitor_rect.lock() {
                            *g = cur_rect;
                        }
                        last_frame = None;
                        failed_reconfig = None;
                        hdr_vram_disabled = false;
                        let br_now = target_bitrate.load(Ordering::Relaxed);
                        let pmw = peer_max_w.load(Ordering::Acquire);
                        let pmh = peer_max_h.load(Ordering::Acquire);
                        let (eff_pmw, eff_pmh) = if br_now >= 28_000 {
                            (pmw.max(3840), pmh.max(2160))
                        } else if br_now >= 8_000 {
                            (pmw.max(2560), pmh.max(1440))
                        } else {
                            (pmw, pmh)
                        };
                        let (eff_mw, eff_mh) = qlink_media::operating_point::effective_max_dimensions(
                            cur_rect.2,
                            cur_rect.3,
                            max_encode_w.load(Ordering::Acquire),
                            max_encode_h.load(Ordering::Acquire),
                            eff_pmw,
                            eff_pmh,
                        );
                        let (new_ew, new_eh) = compute_scaled_dimensions(
                            cur_rect.2,
                            cur_rect.3,
                            eff_mw,
                            eff_mh,
                            user_scale_pct.load(Ordering::Acquire),
                        );
                        if rebuild_pipeline(
                            &capturer,
                            cur_rect.2,
                            cur_rect.3,
                            new_ew,
                            new_eh,
                            cur_fps,
                            br_now,
                            want_codec,
                            want_v2_color,
                            want_444,
                            true,
                            hdr_vram_disabled,
                            &mut vram_worker,
                            &mut fallback_gpu,
                            &mut fallback_encoder,
                            &mut fallback_applied_fps,
                        ) {
                            enc_w = new_ew;
                            enc_h = new_eh;
                            enc_fps = cur_fps;
                            active_codec = want_codec;
                            active_v2_color = want_v2_color;
                            active_hevc_444 = want_444;
                            last_bitrate = br_now;
                            consecutive_encode_errors = 0;
                        }
                        force_idr.store(true, Ordering::Release);
                    }
                    continue;
                }
            },
        };

        let capture_done = Instant::now();
        let cap_delta_10us = qlink_proto::media::us_to_10us(
            capture_done.saturating_duration_since(capture_started).as_micros() as u64,
        );
        let want_idr = force_idr.load(Ordering::Acquire);
        let keepalive_due = last_emit.elapsed() >= keepalive_iv;
        if !captured && !(cursor_changed && bake_cursor) && !want_idr && !keepalive_due {
            continue;
        }
        if used_vram_path {
            if fallback_gpu.as_ref().is_none_or(|g| !g.has_desktop_frame()) {
                continue;
            }
        } else if last_frame.is_none() {
            continue;
        }
        let Some(ref mut encoder) = fallback_encoder else {
            continue;
        };

        let do_idr = force_idr.swap(false, Ordering::AcqRel) || wait_idr_after_drop;
        cadence.started(capture_started, frame_interval);
        let encode_started = Instant::now();
        let encode_res = if used_vram_path {
            let gpu = fallback_gpu.as_ref().unwrap();
            let cursor_opt = if bake_cursor {
                cursor_overlay.current_cursor_for_monitor(cur_rect.0, cur_rect.1)
            } else {
                None
            };
            let cursor_ref = cursor_opt
                .as_ref()
                .map(|(x, y, w, h, buf)| (*x, *y, *w, *h, buf.as_ref()));
            match gpu.render_desktop_to_nv12_surface(cursor_ref) {
                Ok(nv12_tex) => {
                    if encoder.is_zero_copy() {
                        match encoder.encode_d3d11_texture(&nv12_tex, do_idr) {
                            Ok(pkts) => Ok(pkts),
                            Err(e) => {
                                tracing::warn!(
                                    error = %e,
                                    encoder = %encoder.name(),
                                    "Zero-copy D3D11 surface encode failed; falling back to compact NV12 readback"
                                );
                                encoder.disable_zero_copy();
                                match gpu.readback_nv12_surface(&nv12_tex, &mut gpu_nv12) {
                                    Ok(()) => encoder.encode_nv12_buffer(&gpu_nv12, do_idr),
                                    Err(re) => Err(re),
                                }
                            }
                        }
                    } else {
                        match gpu.readback_nv12_surface(&nv12_tex, &mut gpu_nv12) {
                            Ok(()) => encoder.encode_nv12_buffer(&gpu_nv12, do_idr),
                            Err(e) => Err(e),
                        }
                    }
                }
                Err(e) => {
                    tracing::warn!(error = %e, "GPU VideoProcessor render failed; disabling fallback GPU converter");
                    fallback_gpu = None;
                    encoder.disable_zero_copy();
                    Err(e)
                }
            }
        } else {
            let Some(ref mut frame) = last_frame else {
                continue;
            };
            let saved_patch = if bake_cursor {
                cursor_overlay.composite_with_patch(
                    &mut frame.bgra,
                    frame.width,
                    frame.height,
                    frame.stride,
                    cur_rect.0,
                    cur_rect.1,
                )
            } else {
                None
            };
            let res = encoder.encode_bgra(&frame.bgra, frame.width, frame.height, frame.stride, do_idr);
            if let Some(patch) = saved_patch {
                cursor::FrameCursorOverlay::restore_patch(patch, &mut frame.bgra, frame.stride);
            }
            res
        };

        match encode_res {
            Ok(packets) => {
                let completed_at = Instant::now();
                let enc_delta_10us = qlink_proto::media::us_to_10us(
                    completed_at.saturating_duration_since(encode_started).as_micros() as u64,
                );
                let produced = !packets.is_empty();
                let wire_codec = encoder.codec().to_wire_u8();
                for pkt in packets {
                    let keyframe = pkt.keyframe;
                    if wait_idr_after_drop {
                        if !keyframe {
                            force_idr.store(true, Ordering::Release);
                            continue;
                        }
                        wait_idr_after_drop = false;
                    }
                    let fid = frame_seq.fetch_add(1, Ordering::Relaxed);
                    let shared = Arc::new(capture_registry::SharedEncodedFrame {
                        frame_id: fid,
                        codec: wire_codec,
                        keyframe,
                        data: Arc::from(pkt.data),
                        encoded_at: completed_at,
                        capture_started,
                        cap_delta_10us,
                        enc_delta_10us,
                        extra_flags,
                    });
                    let _ = capture_reg.fanout_frame(disp_key, tier, shared);
                }
                if produced {
                    last_emit = completed_at;
                    consecutive_encode_errors = 0;
                    consecutive_empty_zero_copy = 0;
                } else if used_vram_path && encoder.is_zero_copy() {
                    consecutive_empty_zero_copy = consecutive_empty_zero_copy.saturating_add(1);
                    if consecutive_empty_zero_copy >= 5 {
                        tracing::warn!(
                            encoder = %encoder.name(),
                            "Zero-copy D3D11 surface encode produced 5 consecutive empty outputs; falling back to compact NV12 readback"
                        );
                        encoder.disable_zero_copy();
                        consecutive_empty_zero_copy = 0;
                        force_idr.store(true, Ordering::Release);
                    }
                }
            }
            Err(e) => {
                consecutive_encode_errors = consecutive_encode_errors.saturating_add(1);
                tracing::warn!(
                    codec = encoder.codec().label(),
                    error = %e,
                    consecutive = consecutive_encode_errors,
                    "Fallback encode frame error"
                );
                if consecutive_encode_errors >= 3 {
                    let br_now = target_bitrate.load(Ordering::Relaxed);
                    tracing::warn!("Fallback encoder stalled/failed 3x consecutively; falling back to software H.264 MFT");
                    if let Ok(fb_enc) = qlink_win_codec::mf_h264::MfH264Encoder::new(
                        enc_w,
                        enc_h,
                        cur_fps,
                        br_now,
                        false,
                    ) {
                        fallback_applied_fps = fb_enc.fps;
                        publish_fallback_state(&fb_enc, fb_enc.fps.min(cur_fps), br_now, enc_w, enc_h);
                        *encoder = Box::new(fb_enc);
                        enc_fps = cur_fps;
                        last_bitrate = br_now;
                        consecutive_encode_errors = 0;
                        force_idr.store(true, Ordering::Release);
                    }
                }
            }
        }
    }
}

#[cfg(windows)]
fn run_shared_win_audio_loop(reg: Arc<audio_registry::AudioRegistry>) {
    use audio_registry::{AudioCodecChoice, SharedAudioPacket};
    use qlink_win_codec::audio::{
        AudioXorFecEncoder, OpusStereoEncoder, StereoAdpcmEncoder, WasapiLoopback,
        AUDIO_FRAME_SAMPLES,
    };

    struct AudioOwnerGuard {
        reg: Arc<audio_registry::AudioRegistry>,
        released: bool,
    }
    impl Drop for AudioOwnerGuard {
        fn drop(&mut self) {
            if !self.released {
                self.reg.release_capture_owner();
            }
        }
    }
    let mut owner_guard = AudioOwnerGuard {
        reg: reg.clone(),
        released: false,
    };

    let mut loopback = match WasapiLoopback::open() {
        Ok(l) => l,
        Err(e) => {
            tracing::warn!(error = %e, "Desktop audio unavailable (WASAPI Loopback)");
            return;
        }
    };
    let frame_i16 = AUDIO_FRAME_SAMPLES * 2;
    let mut pcm_accum: Vec<i16> = Vec::with_capacity(frame_i16 * 4);
    let mut adpcm = StereoAdpcmEncoder::new();
    let mut opus = OpusStereoEncoder::new().ok();
    let mut opus_fec = AudioXorFecEncoder::new();
    let mut seq = 1u32;
    let mut ts_48k = 0u32;
    let mut silent_tail_frames = 0u32;
    let mut empty_since: Option<Instant> = None;
    let mut disc_win_start = Instant::now();
    let mut disc_win_count: u32 = 0;

    let waiter = qlink_win_codec::timer::HiResWaiter::new();
    qlink_win_codec::timer::boost_media_thread_priority();
    loop {
        let (want_opus, want_adpcm) = reg.active_codec_demands();
        if !want_opus && !want_adpcm {
            let started = *empty_since.get_or_insert_with(Instant::now);
            if started.elapsed() >= Duration::from_millis(500)
                && reg.release_capture_owner_if_empty()
            {
                owner_guard.released = true;
                break;
            }
            waiter.sleep_for(Duration::from_millis(20));
            continue;
        }
        empty_since = None;

        if loopback.drain_samples(&mut pcm_accum).is_err() {
            // Endpoint invalidated (e.g. audio device switch / APO reset): reopen cleanly once.
            waiter.sleep_for(Duration::from_millis(120));
            match WasapiLoopback::open() {
                Ok(fresh) => {
                    loopback = fresh;
                    pcm_accum.clear();
                    adpcm.reset();
                    if let Some(ref mut enc) = opus { enc.reset(); }
                    opus_fec.reset();
                    continue;
                }
                Err(_) => break,
            }
        }
        let disc = loopback.take_discontinuity_count();
        if disc > 0 {
            if disc_win_start.elapsed() >= Duration::from_secs(3) {
                disc_win_start = Instant::now();
                disc_win_count = 0;
            }
            disc_win_count = disc_win_count.saturating_add(disc);
            qlink_media::diagnostics::dev_telemetry().emit(
                "WARN", "CONNECTED", "media.audio", "wasapi_discontinuity", "warn",
                0, "", "", &serde_json::json!({ "count": disc, "win_3s": disc_win_count }).to_string(),
            );
            if disc_win_count >= 4 {
                disc_win_count = 0;
                disc_win_start = Instant::now();
                if let Ok(fresh) = WasapiLoopback::open() {
                    loopback = fresh;
                    pcm_accum.clear();
                    adpcm.reset();
                    if let Some(ref mut enc) = opus { enc.reset(); }
                    opus_fec.reset();
                }
            }
        }
        while pcm_accum.len() >= frame_i16 {
            let chunk: Vec<i16> = pcm_accum.drain(..frame_i16).collect();
            // Keep sending 18 trailing silence frames (~360ms) across natural inter-word speech
            // pauses so receiver never chops sentences, and only reset Opus state once after 1.0s
            // of genuine silence (avoids onset transient pops on every syllable!).
            let silent = chunk.iter().all(|&s| s.unsigned_abs() < 4);
            if silent {
                silent_tail_frames = silent_tail_frames.saturating_add(1);
            } else {
                silent_tail_frames = 0;
            }
            if silent_tail_frames <= 18 {
                let mut need_adpcm = want_adpcm;
                if want_opus {
                    if let Some(ref mut enc) = opus {
                        if let Some(encoded) = enc.encode_packet(&chunk) {
                            let fec_pkt = opus_fec.push(seq, &encoded);
                            let _ = reg.fanout(
                                AudioCodecChoice::Opus,
                                SharedAudioPacket {
                                    kind: qlink_proto::media::MEDIA_AUDIO_OPUS,
                                    seq,
                                    timestamp_48k: ts_48k,
                                    data: Arc::from(encoded),
                                },
                            );
                            if let Some(parity) = fec_pkt {
                                let _ = reg.fanout(
                                    AudioCodecChoice::Opus,
                                    SharedAudioPacket {
                                        kind: qlink_proto::media::MEDIA_AUDIO_OPUS_FEC,
                                        seq,
                                        timestamp_48k: ts_48k,
                                        data: Arc::from(parity),
                                    },
                                );
                            }
                        }
                    } else {
                        need_adpcm = true;
                    }
                }
                if need_adpcm {
                    let encoded = adpcm.encode_packet(&chunk);
                    let pkt = SharedAudioPacket {
                        kind: qlink_proto::media::MEDIA_AUDIO_ADPCM,
                        seq,
                        timestamp_48k: ts_48k,
                        data: Arc::from(encoded),
                    };
                    if want_adpcm {
                        let _ = reg.fanout(AudioCodecChoice::Adpcm, pkt.clone());
                    }
                    if want_opus && opus.is_none() {
                        let _ = reg.fanout(AudioCodecChoice::Opus, pkt);
                    }
                }
            } else if silent_tail_frames == 50 {
                adpcm.reset();
                if let Some(ref mut enc) = opus {
                    enc.reset();
                }
                opus_fec.reset();
            }
            seq = seq.wrapping_add(1);
            ts_48k = ts_48k.wrapping_add(AUDIO_FRAME_SAMPLES as u32);
        }
        waiter.sleep_for(Duration::from_millis(5));
    }
}

const MAX_PRE_ENCODE_BP_SKIP_STREAK: u32 = 3;

#[inline]
fn compute_tx_backpressure_level(queued_bytes: usize, backlog_limit: usize) -> u8 {
    let lim = backlog_limit.max(1);
    if queued_bytes.saturating_mul(4) >= lim.saturating_mul(3) {
        2
    } else if queued_bytes.saturating_mul(2) >= lim {
        1
    } else {
        0
    }
}

#[inline]
fn compute_queue_rtt_thresholds(base_rtt_ms: f64) -> (f64, f64) {
    let base = if base_rtt_ms.is_finite() && base_rtt_ms > 0.0 {
        base_rtt_ms
    } else {
        0.0
    };
    let severe = (base * 0.65).clamp(220.0, 600.0);
    let extreme = (base * 1.15).clamp(350.0, 950.0);
    (severe, extreme)
}

#[inline]
fn should_skip_pre_encode_bp(
    do_idr: bool,
    bp_enabled: bool,
    bp_level: u8,
    skip_streak: &mut u32,
) -> bool {
    if !do_idr && bp_enabled && bp_level >= 2 && *skip_streak < MAX_PRE_ENCODE_BP_SKIP_STREAK {
        *skip_streak += 1;
        true
    } else {
        *skip_streak = 0;
        false
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn red_team_scale_pct_downscales_actual_monitor_not_4k_ceiling() {
        // 1080p monitor at Smooth (75%) MUST actually downscale below 1080p!
        assert_eq!(compute_scaled_dimensions(1920, 1080, 3840, 2160, 75), (1440, 810));
        // 2K monitor at Smooth (75%) MUST downscale cleanly to 1920x1080!
        assert_eq!(compute_scaled_dimensions(2560, 1440, 3840, 2160, 75), (1920, 1080));
        // 4K monitor at 100% stays 4K, at 75% scales to 2880x1620, at 50% scales to 1920x1080
        assert_eq!(compute_scaled_dimensions(3840, 2160, 3840, 2160, 100), (3840, 2160));
        assert_eq!(compute_scaled_dimensions(3840, 2160, 3840, 2160, 75), (2880, 1620));
        assert_eq!(compute_scaled_dimensions(3840, 2160, 3840, 2160, 50), (1920, 1080));
        // Odd/fractional monitor dimensions always align to even H.264 NV12 dimensions
        let (w, h) = compute_scaled_dimensions(2556, 1179, 3840, 2160, 75);
        assert_eq!(w % 2, 0);
        assert_eq!(h % 2, 0);
        assert!(w < 2556 && h < 1179);
    }

    #[test]
    fn red_team_unified_mouse_seq_prevents_stale_packet_cursor_jump_and_keeps_legacy_zero() {
        let mut last = None;
        // Legacy Viewer (seq=0) always accepted without advancing monotonic counter
        assert!(mouse_seq_accept(&mut last, 0));
        assert_eq!(last, None);
        // Strictly newer datagram/reliable packets accepted
        assert!(mouse_seq_accept(&mut last, 10));
        assert!(mouse_seq_accept(&mut last, 15));
        // Late/reordered packet (e.g. delayed reliable or datagram seq=12) MUST be rejected!
        assert!(!mouse_seq_accept(&mut last, 12));
        assert!(!mouse_seq_accept(&mut last, 15));
        // Legacy seq=0 still accepted even after sequenced packets
        assert!(mouse_seq_accept(&mut last, 0));
        // Wrap-around across u32::MAX works cleanly
        let mut wrap = Some(u32::MAX - 2);
        assert!(mouse_seq_accept(&mut wrap, 1));
        assert!(!mouse_seq_accept(&mut wrap, u32::MAX - 1));
    }

    #[test]
    fn s6_qlk055_link_coordinator_evicts_idle_and_input_worker_joins_cleanly() {
        let vid = "QL-S6-EVICT-TEST-0001";
        let coord = link_coordinator_for_viewer(
            vid,
            qlink_net::connector::RouteKind::LanDirect,
            50_000,
        );
        // Active reference must NOT be evicted while held
        let _ = prune_idle_link_coordinators(Instant::now() + Duration::from_secs(300), LINK_COORD_IDLE_TTL);
        assert!(link_coordinator_registry().lock().unwrap().contains_key(vid));

        // Dropping active reference + release immediately removes idle entry
        drop(coord);
        release_viewer_link_coordinator(vid);
        assert!(!link_coordinator_registry().lock().unwrap().contains_key(vid));

        // InputWorkerHandle deterministically joins its OS thread
        let iw = InputWorkerHandle::spawn();
        iw.shutdown_and_join();
        assert!(iw.join_handle.lock().unwrap().is_none());
    }

    #[test]
    fn regression_214_bp_skip_caps_streak_and_queue_thresholds_scale_with_base_rtt() {
        // Pre-encode backpressure drop must skip at most 3 consecutive P-frames then let a probe
        // frame through so encoder can never permanently deadlock at 0 FPS when queue drains.
        let mut streak = 0u32;
        assert!(should_skip_pre_encode_bp(false, true, 2, &mut streak));
        assert!(should_skip_pre_encode_bp(false, true, 2, &mut streak));
        assert!(should_skip_pre_encode_bp(false, true, 2, &mut streak));
        assert!(!should_skip_pre_encode_bp(false, true, 2, &mut streak));
        assert_eq!(streak, 0);
        // Keyframes are never skipped and reset streak
        assert!(should_skip_pre_encode_bp(false, true, 2, &mut streak));
        assert!(!should_skip_pre_encode_bp(true, true, 2, &mut streak));
        assert_eq!(streak, 0);
        // Backpressure level clears cleanly to 0 when queue drains
        assert_eq!(compute_tx_backpressure_level(32, 65_536), 0);
        assert_eq!(compute_tx_backpressure_level(32_768, 65_536), 1);
        assert_eq!(compute_tx_backpressure_level(49_152, 65_536), 2);
        // Queue thresholds scale gracefully on high-RTT VPN/overseas links
        let (s_lan, e_lan) = compute_queue_rtt_thresholds(20.0);
        assert_eq!((s_lan, e_lan), (220.0, 350.0));
        let (s_vpn, e_vpn) = compute_queue_rtt_thresholds(400.0);
        assert!(s_vpn > 220.0 && e_vpn > 400.0);
    }
}
