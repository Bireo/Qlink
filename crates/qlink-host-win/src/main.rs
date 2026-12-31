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
mod host_status_truth;
#[cfg(windows)]
mod low_rendition_gate;
#[cfg(windows)]
mod desktop;
mod cursor;
mod input;
mod input_injection_lease;
mod physical_overlay;
mod remote_update;
#[cfg(windows)]
mod service_win;
mod session_hub;
mod system_ops;

use anyhow::Result;
use clap::Parser;
use qlink_core::host::{run_host_agent_with_power, HostAgentConfig, HostPeer};
use qlink_core::{DeviceIdentity, FrameMeta};
use qlink_media::pipeline::WallClockTimeline;
use qlink_proto::control::{ControlPayload, VideoCodec};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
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
    /// Run as Windows `LOCAL SYSTEM` Service (`QlinkHostService`, invoked by SCM).
    #[arg(long, default_value_t = false)]
    service: bool,
    /// Install & start `QlinkHostService` (`LOCAL SYSTEM`) for Winlogon lock-screen control, then exit.
    #[arg(long, default_value_t = false)]
    install_service: bool,
    /// Stop & uninstall `QlinkHostService`, then exit.
    #[arg(long, default_value_t = false)]
    uninstall_service: bool,
    /// Validated download directory persisted to `%ProgramData%\Qlink\host-service-env.json` during `--install-service`.
    #[arg(long)]
    service_download_dir: Option<String>,
    /// Validated proxy URL persisted to `%ProgramData%\Qlink\host-service-env.json` during `--install-service`.
    #[arg(long)]
    service_proxy_url: Option<String>,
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
/// Node B3：Host `video_tx_task` 收到 `0x24` LTR-NACK 后的分流决策：
/// - 单 Viewer (`total_subs <= 1`) 且 `!is_ltr_disabled()` 且在 `wire_ts_ring` 查得 `bad_ts` -> 压入编码器 `pending_ltr_invalidate` 队列走局部零 IDR 自愈；
/// - 多 Viewer (`total_subs > 1`)、实时开关关闭或映射环未命中 -> 退回 `IdrArbiter`。
fn route_ltr_invalidate(
    bad_wire_fid: u32,
    total_subs: usize,
    wire_ts_ring: &std::collections::VecDeque<(u32, u64)>,
    video_ltr_queue: &Arc<std::sync::Mutex<std::collections::VecDeque<u64>>>,
    idr_arbiter_tx: &Arc<std::sync::Mutex<qlink_media::idr::IdrArbiter>>,
    video_idr: &Arc<AtomicBool>,
) -> bool {
    let mapped_ts = wire_ts_ring
        .iter()
        .rev()
        .find(|&&(fid, _)| fid == bad_wire_fid)
        .map(|&(_, ts)| ts);
    if !qlink_proto::media::is_ltr_disabled() && total_subs <= 1 {
        if let Some(bad_ts) = mapped_ts {
            capture_registry::VideoProducerControl::push_ltr_invalidate_into(
                video_ltr_queue,
                bad_ts,
            );
            return true;
        }
    }
    let idr_allowed = idr_arbiter_tx.lock().ok().is_some_and(|mut a| {
        a.request(qlink_media::idr::IdrReason::ViewerRequest, Instant::now())
    });
    if idr_allowed {
        video_idr.store(true, Ordering::Release);
    }
    false
}

/// Evaluates whether an incoming `RequestIdr` qualifies for `IdrReason::Reconfigure` fast-path:
/// granted (throttled at >=180ms) if `last_received_frame_id == 0`, within first 5s of session,
/// <= 3 video frames sent so far, or within 2.5s of a `Hello`/`CodecFallback` codec reconfig.
fn should_grant_startup_reconfigure_idr(
    last_received_frame_id: u32,
    session_elapsed: Duration,
    sent_frames: u64,
    last_codec_reconfig_at: Option<Instant>,
    last_first_frame_idr_at: Option<Instant>,
    now: Instant,
) -> bool {
    let recent_codec_reconfig = last_codec_reconfig_at
        .is_some_and(|t| now.saturating_duration_since(t) <= Duration::from_millis(2500));
    let eligible = last_received_frame_id == 0
        || session_elapsed <= Duration::from_secs(5)
        || sent_frames <= 3
        || recent_codec_reconfig;
    eligible
        && last_first_frame_idr_at
            .is_none_or(|t| now.saturating_duration_since(t) >= Duration::from_millis(180))
}

/// Filters pre-negotiation stale codec frames in `video_tx_task`:
/// whenever `codec_epoch` advances or `ready.codec != expected_codec`, drops the stale frame,
/// arms `dropping = true` so subsequent frames wait for a fresh keyframe, and triggers `force_idr`.
fn filter_stale_codec_frame(
    ready_codec: u8,
    expected_codec: u8,
    cur_codec_epoch: u64,
    last_codec_epoch: &mut u64,
    dropping: &mut bool,
    dropping_since: &mut Option<Instant>,
    force_idr: &AtomicBool,
) -> bool {
    if cur_codec_epoch != *last_codec_epoch {
        *last_codec_epoch = cur_codec_epoch;
        if !*dropping {
            *dropping_since = Some(Instant::now());
        }
        *dropping = true;
        force_idr.store(true, Ordering::Release);
    }
    if ready_codec != expected_codec {
        if !*dropping {
            *dropping_since = Some(Instant::now());
        }
        *dropping = true;
        force_idr.store(true, Ordering::Release);
        return true;
    }
    false
}

fn enable_dpi_awareness() {
    use std::ffi::c_void;
    use windows::core::{s, w};
    use windows::Win32::System::LibraryLoader::{
        GetProcAddress, LoadLibraryExW, LOAD_LIBRARY_SEARCH_SYSTEM32,
    };
    unsafe {
        if let Ok(u32_mod) =
            LoadLibraryExW(w!("user32.dll"), None, LOAD_LIBRARY_SEARCH_SYSTEM32)
        {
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
    }
}

#[cfg(not(windows))]
fn enable_dpi_awareness() {}

fn default_identity_path() -> PathBuf {
    #[cfg(windows)]
    {
        let machine = service_win::canonical_machine_identity_path();
        if service_win::is_running_as_system() || machine.is_file() {
            return machine;
        }
    }
    directories::ProjectDirs::from("io", "qlink", "Qlink")
        .map(|d| d.config_dir().join("host-identity.json"))
        .unwrap_or_else(|| PathBuf::from("qlink-host-identity.json"))
}

static DESKTOP_BLOCKED_REASON: std::sync::OnceLock<std::sync::Mutex<String>> =
    std::sync::OnceLock::new();

fn set_desktop_blocked_reason(reason: &str) {
    let slot = DESKTOP_BLOCKED_REASON.get_or_init(|| std::sync::Mutex::new(String::new()));
    if let Ok(mut g) = slot.lock() {
        if g.as_str() != reason {
            *g = reason.to_string();
        }
    }
}

fn current_desktop_blocked_reason() -> String {
    DESKTOP_BLOCKED_REASON
        .get()
        .and_then(|m| m.lock().ok())
        .map(|g| g.clone())
        .unwrap_or_default()
}

/// Returns true when a Win32 desktop/capture error indicates `ERROR_ACCESS_DENIED (5)` on Winlogon.
#[cfg(any(windows, test))]
fn is_winlogon_access_denied(err_text: &str) -> bool {
    let lower = err_text.to_ascii_lowercase();
    lower.contains("0x80070005")
        || lower.contains("os error 5")
        || lower.contains("access is denied")
        || lower.contains("error_access_denied")
        || lower.contains("拒绝访问")
}

/// Exponential backoff duration (`1s -> 2s -> 5s`) for all-path black-frame recovery watchdog.
/// Removes the legacy `recoveries < 3` hard cap so prolonged desktop/DWM stalls always recover.
fn black_frame_backoff_duration(recovery_attempt: u32) -> Duration {
    match recovery_attempt {
        0 | 1 => Duration::from_secs(1),
        2 => Duration::from_secs(2),
        _ => Duration::from_secs(5),
    }
}

const FIRST_FRAME_SELF_HEAL_TIMEOUT: Duration = Duration::from_millis(2500);
const FIRST_FRAME_DIAG_BLOCKED_TIMEOUT: Duration = Duration::from_millis(3000);
const FIRST_FRAME_TIMEOUT_REASON_PREFIX: &str = "first_frame_timeout:";


#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum FirstFrameWatchdogAction {
    None,
    ClearBlockedReason,
    TriggerPhysicalGdiSwFallback,
    ReportDiagnosticBlocked,
}

#[derive(Debug, Default)]
struct FirstFrameWatchdog {
    first_valid_frame_emitted: bool,
    no_frame_since: Option<Instant>,
    zero_frame_fallback_attempted: bool,
    sw_fallback_active: bool,
    zero_frame_fallback_at: Option<Instant>,
    diagnostic_reported: bool,
}

impl FirstFrameWatchdog {
    fn reset(&mut self) {
        self.first_valid_frame_emitted = false;
        self.no_frame_since = None;
        self.zero_frame_fallback_attempted = false;
        self.sw_fallback_active = false;
        self.zero_frame_fallback_at = None;
        self.diagnostic_reported = false;
    }

    fn reset_for_display_switch(&mut self) {
        self.reset();
    }

    fn clear_sw_fallback(&mut self) {
        self.sw_fallback_active = false;
    }

    fn on_valid_frame_emitted(&mut self) -> FirstFrameWatchdogAction {
        let should_clear = !self.first_valid_frame_emitted
            || self.diagnostic_reported
            || self.no_frame_since.is_some();
        self.first_valid_frame_emitted = true;
        self.no_frame_since = None;
        self.diagnostic_reported = false;
        if should_clear {
            FirstFrameWatchdogAction::ClearBlockedReason
        } else {
            FirstFrameWatchdogAction::None
        }
    }

    fn poll(
        &mut self,
        now: Instant,
        has_subscribers: bool,
        lock_or_desktop_blocked: bool,
    ) -> FirstFrameWatchdogAction {
        if !has_subscribers {
            self.reset();
            return FirstFrameWatchdogAction::None;
        }
        if self.first_valid_frame_emitted {
            return FirstFrameWatchdogAction::None;
        }
        if lock_or_desktop_blocked {
            // Pause zero-frame self-heal while Winlogon/desktop-permission block is active so we
            // never mis-trigger fallback or overwrite `winlogon_requires_service`.
            self.no_frame_since = None;
            // If fallback was already attempted, its diagnostic countdown
            // must not include time blocked by the lock screen.
            if !self.diagnostic_reported {
                self.zero_frame_fallback_at = None;
            }
            return FirstFrameWatchdogAction::None;
        }
        let since = *self.no_frame_since.get_or_insert(now);
        if !self.zero_frame_fallback_attempted {
            if now.saturating_duration_since(since) >= FIRST_FRAME_SELF_HEAL_TIMEOUT {
                self.zero_frame_fallback_attempted = true;
                self.sw_fallback_active = true;
                self.zero_frame_fallback_at = Some(now);
                return FirstFrameWatchdogAction::TriggerPhysicalGdiSwFallback;
            }
            return FirstFrameWatchdogAction::None;
        }
        if !self.diagnostic_reported {
            // After a blocked interval allow a full fresh diagnostic window.
            let fallback_at = *self.zero_frame_fallback_at.get_or_insert(now);
            if now.saturating_duration_since(fallback_at) >= FIRST_FRAME_DIAG_BLOCKED_TIMEOUT {
                self.diagnostic_reported = true;
                return FirstFrameWatchdogAction::ReportDiagnosticBlocked;
            }
        }
        FirstFrameWatchdogAction::None
    }
}

#[cfg(any(windows, test))]
fn format_first_frame_blocked_reason(
    active_disp: u32,
    capture_mode: &str,
    encoder_name: &str,
    has_active_encoder: bool,
) -> String {
    if !has_active_encoder {
        format!(
            "{FIRST_FRAME_TIMEOUT_REASON_PREFIX}no_encoder:display={active_disp}:capture={capture_mode}"
        )
    } else {
        format!(
            "{FIRST_FRAME_TIMEOUT_REASON_PREFIX}zero_frames_after_gdi_sw_fallback:display={active_disp}:capture={capture_mode}:encoder={encoder_name}"
        )
    }
}

/// Populates C2 HostStatus metadata fields (tags 32–36) consistently on every status broadcast.
fn populate_host_status_metadata(
    hs: &mut qlink_proto::control::HostStatus,
    producer: &host_status_truth::FirstFrameDiagnostic,
) {
    hs.host_app_version = remote_update::current_app_version().to_string();
    hs.host_os_platform = "windows".to_string();
    hs.host_running_as_system = {
        #[cfg(windows)]
        {
            service_win::is_running_as_system()
        }
        #[cfg(not(windows))]
        {
            false
        }
    };
    hs.last_update_result = remote_update::read_last_update_result();
    hs.capture_blocked_reason = host_status_truth::active_capture_reason(
        &current_desktop_blocked_reason(), producer,
    );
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

/// 融合采集器上报的 `damage_ratio` 与虚拟屏驱动 IOCTL `0x805` DirtyRects 快照。
/// 返回 `(fused_damage_ratio, vdd_static_or_pointer_only)`：
/// - 对 `capturer_ratio` 与 `snap.damage_ratio()` 均执行 `is_finite()` + `[0.0, 1.0]` 限幅，防止 `NaN`/`Inf` 污染上层探测；
/// - 驱动确认 `STATIC_FRAME` 或 `POINTER_ONLY` 时返回 `(0.0, true)`；
/// - 存在有效脏矩形（`dirty_count > 0` 且帧尺寸有效）时采用精确的 `snap.damage_ratio()`；
/// - 无虚拟屏或旧驱动不支持 `0x805`（`None`）时 100% 保持已清洗的 `safe_cap`。
#[inline]
fn fuse_vdd_dirty_damage_ratio(
    capturer_ratio: f32,
    vdd_dirty: Option<&qlink_vdd::VddDirtyRectsSnapshot>,
) -> (f32, bool) {
    let safe_cap = if capturer_ratio.is_finite() {
        capturer_ratio.clamp(0.0, 1.0)
    } else {
        0.0
    };
    match vdd_dirty {
        Some(snap) if snap.is_static_or_pointer_only() => (0.0, true),
        Some(snap) if snap.dirty_count > 0 => {
            let fused = if snap.frame_width > 0 && snap.frame_height > 0 {
                let dr = snap.damage_ratio();
                if dr.is_finite() {
                    dr.clamp(0.0, 1.0)
                } else {
                    safe_cap
                }
            } else {
                safe_cap
            };
            (fused, false)
        }
        Some(_) | None => (safe_cap, false),
    }
}

/// 按当前实际采集显示器的 GDI 设备名查询对应的虚拟屏 IOCTL `0x805` DirtyRects 快照：
/// - 若已取得 `cur_gdi_name`，仅精确匹配该虚拟屏设备，物理屏或未匹配屏直接返回 `None`；
/// - 若某些采集路径无法取得 `gdi_device_name`，仅在 Solo 独占虚拟屏模式时允许回退查询单虚拟屏，扩展屏模式绝不跨屏误读。
#[inline]
fn query_vdd_dirty_rects_for_capture_with_solo(
    mgr: &qlink_vdd::VirtualDisplayManager,
    cur_gdi_name: Option<&str>,
    solo_mode_active: bool,
) -> Option<qlink_vdd::VddDirtyRectsSnapshot> {
    if let Some(gdi_name) = cur_gdi_name.filter(|s| !s.trim().is_empty()) {
        mgr.query_dirty_rects_for_gdi_device(gdi_name)
    } else if solo_mode_active {
        mgr.query_active_dirty_rects()
    } else {
        None
    }
}

#[inline]
fn query_vdd_dirty_rects_for_capture(
    mgr: &qlink_vdd::VirtualDisplayManager,
    cur_gdi_name: Option<&str>,
) -> Option<qlink_vdd::VddDirtyRectsSnapshot> {
    query_vdd_dirty_rects_for_capture_with_solo(mgr, cur_gdi_name, mgr.is_solo_mode_active())
}

/// 解析当前采集器对应的 Windows GDI 设备名（如 `\\.\DISPLAY1`、`\\.\DISPLAY2`），
/// 优先匹配 `(display_index, rect)` 双一致的活动显示器，其次匹配桌面矩形一致的活动显示器。
#[cfg(windows)]
fn resolve_capture_gdi_device_name(
    display_index: u32,
    rect: (i32, i32, u32, u32),
) -> Option<String> {
    use windows::core::PCWSTR;
    use windows::Win32::Graphics::Gdi::{
        EnumDisplayDevicesW, EnumDisplaySettingsW, DEVMODEW, DISPLAY_DEVICEW,
        DISPLAY_DEVICE_ACTIVE, ENUM_CURRENT_SETTINGS,
    };

    let mut active_idx = 0u32;
    let mut dev_idx = 0u32;
    let mut by_index: Option<String> = None;
    let mut by_rect: Option<String> = None;

    unsafe {
        loop {
            let mut dd = DISPLAY_DEVICEW {
                cb: std::mem::size_of::<DISPLAY_DEVICEW>() as u32,
                ..Default::default()
            };
            if !EnumDisplayDevicesW(PCWSTR::null(), dev_idx, &mut dd, 0).as_bool() {
                break;
            }
            dev_idx += 1;
            if (dd.StateFlags & DISPLAY_DEVICE_ACTIVE) == 0 {
                continue;
            }
            let end = dd
                .DeviceName
                .iter()
                .position(|&c| c == 0)
                .unwrap_or(dd.DeviceName.len());
            let dev_name = String::from_utf16_lossy(&dd.DeviceName[..end]);

            let mut dm = DEVMODEW {
                dmSize: std::mem::size_of::<DEVMODEW>() as u16,
                ..Default::default()
            };
            let rect_matches = EnumDisplaySettingsW(
                PCWSTR(dd.DeviceName.as_ptr()),
                ENUM_CURRENT_SETTINGS,
                &mut dm,
            )
            .as_bool()
                && {
                    let pos = dm.Anonymous1.Anonymous2.dmPosition;
                    (
                        pos.x,
                        pos.y,
                        dm.dmPelsWidth.max(2),
                        dm.dmPelsHeight.max(2),
                    ) == rect
                };

            if active_idx == display_index {
                if rect_matches {
                    return Some(dev_name);
                }
                by_index = Some(dev_name);
            } else if rect_matches && by_rect.is_none() {
                by_rect = Some(dev_name);
            }

            active_idx += 1;
        }
    }

    by_rect.or(by_index)
}

/// Computes target encode dimensions strictly without artificial post-capture upscaling:
/// - `scale_pct < 100` (Smooth 75%): downscales native monitor (`1920x1080 -> 1440x810`).
/// - `scale_pct >= 100` (Auto / HD / UHD / Original / 4K): strictly 1:1 native monitor resolution
///   bounded by `(max_w, max_h)` — NEVER bilinear-upscales 1080p into blurry 1440p/1800p/2160p!
///   When the Host display itself is 2K or 4K, encodes native 2K/4K automatically.
fn compute_tier_encode_dimensions(
    src_w: u32,
    src_h: u32,
    max_w: u32,
    max_h: u32,
    scale_pct: u32,
    manual_tier_kbps: u32,
) -> (u32, u32) {
    let eff_scale = if manual_tier_kbps > 0 && manual_tier_kbps <= 8_000 {
        scale_pct.min(75)
    } else {
        scale_pct
    };
    let (w, h) = compute_scaled_dimensions(src_w, src_h, max_w, max_h, eff_scale);
    // Snap Smooth/downscaled 16:9 outputs to clean standard hardware-friendly targets
    // (1920x1080, 1600x900, 1280x720) instead of non-8-aligned `1440x810` or `1920x1072`,
    // while never upscaling explicit small scales like 50% (960x540).
    if eff_scale < 100 && src_h > 0 {
        let aspect = (src_w as f64) / (src_h as f64);
        if (aspect - (16.0 / 9.0)).abs() <= 0.04 {
            let cap_w = if max_w > 0 { src_w.min(max_w) } else { src_w };
            let cap_h = if max_h > 0 { src_h.min(max_h) } else { src_h };
            if w >= 1840 && cap_w >= 1920 && cap_h >= 1080 {
                return (1920, 1080);
            } else if w >= 1400 && cap_w >= 1600 && cap_h >= 900 {
                return (1600, 900);
            } else if w >= 1100 && cap_w >= 1280 && cap_h >= 720 {
                return (1280, 720);
            }
        }
    }
    (w, h)
}

#[inline]
fn effective_fps_cap(base_fps: u32, peer_max_fps: u32, thermal_fps_cap: u32) -> u32 {
    let mut cap = if base_fps >= qlink_proto::quality::UNLIMITED_FPS {
        240
    } else {
        base_fps.clamp(5, 240)
    };
    if peer_max_fps >= 30 {
        cap = cap.min(peer_max_fps.clamp(30, 240));
    }
    if thermal_fps_cap >= 15 {
        cap = cap.min(thermal_fps_cap);
    }
    cap
}

#[inline]
fn effective_fps_with_headroom(
    base_fps: u32,
    peer_max_fps: u32,
    thermal_fps_cap: u32,
    headroom_fps_cap: u32,
) -> u32 {
    let cap = effective_fps_cap(base_fps, peer_max_fps, thermal_fps_cap);
    if headroom_fps_cap >= 15 {
        cap.min(headroom_fps_cap)
    } else {
        cap
    }
}

#[inline]
fn should_reconf_rate_and_qp(
    instant: bool,
    new_br: u32,
    last_br: u32,
    new_min_qp: u32,
    last_min_qp: u32,
    new_max_qp: u32,
    last_max_qp: u32,
    cur_enc_fps: u32,
    last_enc_fps: u32,
    rc_fps: u32,
    last_rc_fps: u32,
    new_tight_vbv: bool,
    last_tight_vbv: bool,
) -> bool {
    if instant {
        new_br != last_br
            || new_min_qp != last_min_qp
            || new_max_qp != last_max_qp
            || cur_enc_fps != last_enc_fps
            || rc_fps != last_rc_fps
            || new_tight_vbv != last_tight_vbv
    } else {
        new_br != last_br || new_min_qp != last_min_qp
    }
}

fn solo_encode_size(rect: (u32, u32), cfg: (u32, u32), peer: (u32, u32)) -> (u32, u32) {
    let cap = |value: u32, limit| if value == 0 { limit } else { value.min(limit) };
    qlink_media::operating_point::effective_max_dimensions(
        rect.0, rect.1, cap(cfg.0, 3840), cap(cfg.1, 2160), peer.0, peer.1,
    )
}

#[test]
fn solo_display_honors_decoder_and_user_caps() {
    assert_eq!(solo_encode_size((3840, 2160), (0, 0), (1920, 1080)), (1920, 1080));
    assert_eq!(solo_encode_size((3840, 2160), (1280, 720), (0, 0)), (1280, 720));
}


fn compute_tier_peer_bounds(
    eff_tier_br: u32,
    pmw: u32,
    pmh: u32,
    is_mobile: bool,
) -> (u32, u32) {
    let mobile_hw_4k = pmw >= 3840 && pmh >= 2160;
    let (tier_w, tier_h) = if eff_tier_br >= 34_000 {
        if !is_mobile || mobile_hw_4k {
            (3840, 2160)
        } else {
            (2560, 1440)
        }
    } else if eff_tier_br >= 20_000 {
        // UHD (20-33 Mbps): cap ALL mobile clients at 2K (2560x1440) regardless of mobile_hw_4k,
        // while desktop clients unlock native 4K (3840x2160).
        if !is_mobile {
            (3840, 2160)
        } else {
            (2560, 1440)
        }
    } else if eff_tier_br >= 11_000 {
        // HD (11-19 Mbps): true 1:1 native up to 2K (2560x1440).
        (2560, 1440)
    } else {
        (1920, 1080)
    };
    // Hard-cap by peer hardware decoder limits whenever advertised; default to safe 1080p if unknown (0).
    let cap_w = if pmw > 0 { tier_w.min(pmw) } else { tier_w.min(1920) };
    let cap_h = if pmh > 0 { tier_h.min(pmh) } else { tier_h.min(1080) };
    (cap_w, cap_h)
}

fn headroom_step_down(cur_enc_fps: u32, enc_ewma_ms: f64) -> u32 {
    const STEP_DOWN_LADDER: [u32; 8] = [240, 165, 144, 120, 90, 60, 45, 30];
    let raw_safe = (1000.0 / (enc_ewma_ms.max(0.1) * 1.10)).floor() as u32;
    STEP_DOWN_LADDER
        .iter()
        .copied()
        .find(|&f| f < cur_enc_fps && f <= raw_safe)
        .unwrap_or_else(|| {
            STEP_DOWN_LADDER
                .iter()
                .copied()
                .find(|&f| f < cur_enc_fps)
                .unwrap_or(30)
        })
}

fn headroom_step_up(
    cur_enc_fps: u32,
    saved_fps: u32,
    peer_max_fps: u32,
    thermal_fps_cap: u32,
) -> Option<(u32, u32)> {
    const RECOVERY_LADDER: [u32; 8] = [30, 45, 60, 90, 120, 144, 165, 240];
    let max_recoverable = effective_fps_cap(saved_fps, peer_max_fps, thermal_fps_cap);
    if cur_enc_fps >= max_recoverable {
        return None;
    }
    let next_up = RECOVERY_LADDER
        .iter()
        .copied()
        .find(|&f| f > cur_enc_fps)
        .unwrap_or(max_recoverable)
        .min(max_recoverable);
    if next_up > cur_enc_fps {
        Some((next_up, max_recoverable))
    } else {
        None
    }
}

fn wifi_jitter_transport_loss(
    is_lan: bool,
    fec_unrec_1s: u32,
    base_dl_loss: f32,
    rtt_queue_ms: f64,
    _fec_unrec_pct: f32,
) -> (bool, f32, bool) {
    let wireless_random_loss_only = rtt_queue_ms < (if is_lan { 35.0 } else { 45.0 })
        && fec_unrec_1s <= 1
        && base_dl_loss <= 8.0;
    // Strictly isolate transport shard loss (`base_dl_loss`) from frame-level `fec_unrec_pct`:
    // never overwrite 1% real shard loss with 20% synthetic `N/30` frame-drop percentage!
    let v2_transport_loss = if wireless_random_loss_only {
        0.0
    } else if base_dl_loss <= 6.0
        && rtt_queue_ms < (if is_lan { 35.0 } else { 45.0 })
        && fec_unrec_1s <= 2
    {
        base_dl_loss.min(2.0)
    } else {
        base_dl_loss
    };
    let link_currently_clean = rtt_queue_ms < 45.0
        && fec_unrec_1s <= 1
        && (wireless_random_loss_only || base_dl_loss < 5.0);
    (wireless_random_loss_only, v2_transport_loss, link_currently_clean)
}

fn manual_tier_floor_kbps(br_cap: u32, is_lan: bool, is_relay: bool, extreme_collapse: bool) -> u32 {
    if is_relay || extreme_collapse {
        2_000
    } else if !is_lan {
        // Plan A (Soft-Cap Learning on 5G/WAN P2P): preserve target resolution & 45-60fps
        // smoothness by allowing smooth rate adaptation down to real physical link capacity
        // instead of deadlocking 24M/40M into an 8M cellular pipe!
        2_500.min(br_cap)
    } else if br_cap >= 50_000 {
        24_000
    } else if br_cap >= 34_000 {
        18_000
    } else if br_cap >= 28_000 {
        16_000
    } else if br_cap >= 20_000 {
        14_000
    } else if br_cap >= 11_000 {
        8_000
    } else {
        2_500.min(br_cap)
    }
}

/// Applies route-aware bitrate ceiling to manual quality tiers:
/// - LAN & Direct P2P: unlocks full requested tier up to 60 Mbps (`MAX_BITRATE_KBPS`).
/// - Relay: caps to `AUTO_CEILING_KBPS` (16 Mbps).
fn route_manual_bitrate_cap(route: qlink_net::connector::RouteKind, requested_kbps: u32) -> u32 {
    let req = requested_kbps.clamp(1_000, qlink_proto::quality::MAX_BITRATE_KBPS);
    if route.is_relay() {
        req.min(qlink_media::governor::AUTO_CEILING_KBPS)
    } else {
        req
    }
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
    perms: Arc<qlink_tools::SessionToolPermissions>,
    diagnostic: Arc<std::sync::atomic::AtomicU8>,
    worker_id: u64,
}

// Only the primary session scope owns this guard. Copies of the callback
// handle never shut down their worker merely by being dropped.
struct InputWorkerSessionGuard(InputWorkerHandle);
impl Drop for InputWorkerSessionGuard {
    fn drop(&mut self) { self.0.shutdown(); }
}

fn input_permission_epoch(perms: &qlink_tools::SessionToolPermissions) -> Option<u64> {
    let epoch = perms.epoch();
    if perms.is_controller() && perms.has_cap(qlink_proto::capability::CAP_CONTROL)
        && perms.epoch() == epoch
    {
        Some(epoch)
    } else {
        None
    }
}

#[derive(Default)]
struct InputQueueState {
    latest_mouse: Option<(u32, f32, f32)>,
    queued_buttons: u32,
    discrete: std::collections::VecDeque<qlink_proto::control::InputEvent>,
    touch_frames: std::collections::VecDeque<qlink_proto::media::FastTouchDatagram>,
    target_monitor: Option<(i32, i32, u32, u32)>,
    release_all: bool,
    release_blocked: bool,
    closed: bool,
    generation: u64,
    cap_epoch: Option<u64>,
}

struct InputBatch {
    mouse_opt: Option<(u32, f32, f32)>,
    discrete_ev: Option<qlink_proto::control::InputEvent>,
    touch_ev: Option<qlink_proto::media::FastTouchDatagram>,
    mon_opt: Option<(i32, i32, u32, u32)>,
    do_release_all: bool,
    closed: bool,
    generation: u64,
    cap_epoch: Option<u64>,
}

impl InputQueueState {
    fn request_release(&mut self, close: bool) {
        self.closed |= close;
        self.generation = self.generation.wrapping_add(1);
        self.cap_epoch = None;
        self.latest_mouse = None;
        self.discrete.clear();
        self.touch_frames.clear();
        self.queued_buttons = 0;
        self.target_monitor = None;
        self.release_all = true;
    }

    fn prepare_enqueue(&mut self, epoch: u64) -> bool {
        if self.closed || self.release_blocked { return false; }
        if self.cap_epoch.is_some_and(|prev| prev != epoch) {
            self.request_release(false);
        }
        self.cap_epoch = Some(epoch);
        true
    }

    fn has_work(&self) -> bool {
        self.closed || self.release_all || self.latest_mouse.is_some()
            || !self.discrete.is_empty() || !self.touch_frames.is_empty()
    }

    fn take_batch(&mut self) -> InputBatch {
        if self.closed {
            // The closed state is itself terminal; never remove an old input,
            // even if a release flag was previously consumed.
            self.discrete.clear();
            self.touch_frames.clear();
            self.latest_mouse = None;
            self.queued_buttons = 0;
            self.target_monitor = None;
            self.release_all = true;
        }
        let release = std::mem::take(&mut self.release_all);
        let mut batch = InputBatch {
            mouse_opt: None, discrete_ev: None, touch_ev: None, mon_opt: None,
            do_release_all: release, closed: self.closed, generation: self.generation,
            cap_epoch: self.cap_epoch,
        };
        if release {
            // request_release already discarded the previous generation.
            // Inputs accepted in the new generation wait behind the release.
            return batch;
        }
        batch.mon_opt = self.target_monitor.take();
        if let Some(tf) = self.touch_frames.pop_front() {
            batch.touch_ev = Some(tf);
        } else if let Some(ev) = self.discrete.pop_front() {
            // Preserve causal latest mouse position before a click/wheel.
            if matches!(ev.event, Some(qlink_proto::control::InputKind::MouseButton(_))
                | Some(qlink_proto::control::InputKind::MouseWheel(_)))
            {
                batch.mouse_opt = self.latest_mouse.take();
            }
            batch.discrete_ev = Some(ev);
        } else {
            batch.mouse_opt = self.latest_mouse.take();
        }
        batch
    }

    fn batch_is_current(&self, generation: u64, cap_epoch: Option<u64>) -> bool {
        !self.closed && !self.release_all && !self.release_blocked && self.generation == generation
            && cap_epoch.is_some() && self.cap_epoch == cap_epoch
    }

    fn enqueue_discrete(&mut self, ev: qlink_proto::control::InputEvent) {
        use qlink_proto::control::InputKind;
        if self.closed { return; }
        if matches!(ev.event, Some(InputKind::MouseAbs(_))) {
            self.latest_mouse = None;
            // Only coalesce adjacent hover positions under pressure. A button,
            // wheel, key or relative movement is a causal boundary. Preserve drags.
            if self.queued_buttons == 0 && self.discrete.len() >= 32
                && matches!(self.discrete.back().and_then(|e| e.event.as_ref()), Some(InputKind::MouseAbs(_)))
            {
                self.discrete.pop_back();
            }
        }
        if self.discrete.len() >= 256 {
            // During a sustained drag (>256 queued events), overwrite the tail MouseAbs so
            // the final drop/release coordinate is never lost, without reordering button boundaries.
            if matches!(&ev.event, Some(InputKind::MouseAbs(_))) {
                if let Some(back) = self.discrete.back_mut() {
                    if matches!(back.event, Some(InputKind::MouseAbs(_))) {
                        *back = ev;
                    }
                }
                return;
            }
            // Reserve a bounded tail for releases so a full motion queue cannot
            // strand a modifier or drag. Preserve all already accepted events.
            let release = matches!(&ev.event, Some(InputKind::MouseButton(b)) if !b.pressed)
                || matches!(&ev.event, Some(InputKind::Key(k)) if !k.pressed);
            if !release { return; }
            if self.discrete.len() >= 288 {
                self.request_release(false);
                return;
            }
        }
        if let Some(InputKind::MouseButton(b)) = &ev.event {
            let bit = 1u32 << b.button.min(31);
            if b.pressed { self.queued_buttons |= bit; } else { self.queued_buttons &= !bit; }
        }
        self.discrete.push_back(ev);
    }
}

#[cfg(windows)]
fn refresh_worker_input_desktop(binding: &mut Option<desktop::InputDesktop>, last: &mut Instant) -> bool {
    if last.elapsed() < Duration::from_millis(250) { return false; }
    *last = Instant::now();
    if let Some(current) = binding.as_mut() {
        current.refresh().is_ok()
    } else {
        match desktop::InputDesktop::new() {
            Ok(new_binding) => { *binding = Some(new_binding); true }
            Err(_) => false,
        }
    }
}

impl InputWorkerHandle {
    fn spawn(perms: Arc<qlink_tools::SessionToolPermissions>) -> Self {
        let state = Arc::new((
            std::sync::Mutex::new(InputQueueState::default()),
            std::sync::Condvar::new(),
        ));
        let worker_state = state.clone();
        let worker_perms = perms.clone();
        let lease = input_injection_lease::InputInjectionLease::global();
        let worker_id = lease.allocate();
        let diagnostic = Arc::new(std::sync::atomic::AtomicU8::new(
            input_injection_lease::DeliveryDiagnostic::Clear as u8,
        ));
        let worker_diagnostic = diagnostic.clone();
        std::thread::spawn(move || {
            #[cfg(windows)]
            qlink_win_codec::timer::boost_media_thread_priority();
            // IMPORTANT: Never create any HWND or GUI hook before `SetThreadDesktop` (avoids
            // `ERROR_BUSY (170)`). Bind `InputDesktop` immediately when starting on a locked
            // Winlogon desktop as `LOCAL SYSTEM`, or lazily on first `SendInput` failure.
            #[cfg(windows)]
            let mut input_desktop: Option<desktop::InputDesktop> =
                if system_ops::is_workstation_locked() && service_win::is_running_as_system() {
                    desktop::InputDesktop::new().ok()
                } else {
                    None
                };
            let mut injector = input::WinInputInjector::default();
            let mut last_mouse_seq: Option<u32> = None;
            let mut last_desktop_refresh = Instant::now() - Duration::from_secs(5);
            let mut last_fail_log = Instant::now() - Duration::from_secs(5);
            let mut last_handoff_log = Instant::now() - Duration::from_secs(5);
            let mut last_release_log = Instant::now() - Duration::from_secs(5);
            let mut owns_lease = false;

            loop {
                let InputBatch {
                    mouse_opt, discrete_ev, touch_ev, mon_opt, do_release_all,
                    closed, generation, cap_epoch,
                } = {
                    let (lock, cv) = &*worker_state;
                    let mut st = lock.lock().unwrap_or_else(|e| e.into_inner());
                    loop {
                        if st.cap_epoch.is_some()
                            && input_permission_epoch(&worker_perms) != st.cap_epoch
                        {
                            // Role/capability revocation must not rely solely on a delayed callback.
                            st.request_release(false);
                        }
                        if st.has_work() {
                            break;
                        }
                        if owns_lease {
                            // A control owner with held keys may otherwise sleep indefinitely
                            // if a role is revoked without a release callback.
                            let (guard, _) = cv.wait_timeout(st, Duration::from_millis(50))
                                .unwrap_or_else(|e| e.into_inner());
                            st = guard;
                        } else {
                            st = cv.wait(st).unwrap_or_else(|e| e.into_inner());
                        }
                    }
                    st.take_batch()
                };
                if do_release_all {
                    if owns_lease {
                        use input_injection_lease::ReleaseOutcome;
                        let outcome = lease.release_owned(worker_id, || injector.release_all());
                        match outcome {
                            ReleaseOutcome::Released => {
                                owns_lease = false;
                                worker_diagnostic.store(input_injection_lease::DeliveryDiagnostic::Clear as u8, Ordering::Release);
                                let (lock, _) = &*worker_state;
                                lock.lock().unwrap_or_else(|e| e.into_inner()).release_blocked = false;
                            }
                            ReleaseOutcome::NotOwner => {
                                // No late old release may touch the new owner.
                                owns_lease = false;
                                worker_diagnostic.store(input_injection_lease::DeliveryDiagnostic::Clear as u8, Ordering::Release);
                                tracing::warn!("Input release skipped for an expired owner");
                            }
                            ReleaseOutcome::Pending | ReleaseOutcome::Panicked => {
                                worker_diagnostic.store(input_injection_lease::DeliveryDiagnostic::ReleasePending as u8, Ordering::Release);
                                // Old held-state is retained; fail closed rather than
                                // allowing a new controller to inherit stale contacts.
                                {
                                    let (lock, _) = &*worker_state;
                                    let mut st = lock.lock().unwrap_or_else(|e| e.into_inner());
                                    st.release_blocked = true;
                                    st.request_release(closed);
                                }
                                #[cfg(windows)]
                                let _ = refresh_worker_input_desktop(&mut input_desktop, &mut last_desktop_refresh);
                                if last_release_log.elapsed() >= Duration::from_secs(2) {
                                    last_release_log = Instant::now();
                                    tracing::warn!(?outcome, "Input release not confirmed; new input withheld until the old owner can release");
                                }
                                // One retry every 250ms on this OS worker. Do not
                                // block async controls or release without evidence.
                                std::thread::sleep(Duration::from_millis(250));
                                continue;
                            }
                        }
                    }
                    if closed { break; }
                    continue;
                }
                let batch_current = || {
                    if input_permission_epoch(&worker_perms) != cap_epoch {
                        return false;
                    }
                    let (lock, _) = &*worker_state;
                    lock.lock().unwrap_or_else(|e| e.into_inner())
                        .batch_is_current(generation, cap_epoch)
                };
                if !batch_current() { continue; }

                if !owns_lease {
                    // Only this dedicated input worker waits, never the async
                    // session or UI. Do not execute an old click after a long
                    // handoff delay; new input can retry once the old owner releases.
                    let deadline = Instant::now() + Duration::from_millis(250);
                    while batch_current() && Instant::now() < deadline {
                        let wait = deadline.saturating_duration_since(Instant::now())
                            .min(Duration::from_millis(20));
                        if lease.wait_acquire(worker_id, wait) {
                            owns_lease = true;
                            worker_diagnostic.store(input_injection_lease::DeliveryDiagnostic::Clear as u8, Ordering::Release);
                            break;
                        }
                    }
                    if !owns_lease {
                        if batch_current() {
                            worker_diagnostic.store(input_injection_lease::DeliveryDiagnostic::HandoffPending as u8, Ordering::Release);
                            let (lock, _) = &*worker_state;
                            let mut st = lock.lock().unwrap_or_else(|e| e.into_inner());
                            if st.batch_is_current(generation, cap_epoch) {
                                st.request_release(false);
                            }
                            if last_handoff_log.elapsed() >= Duration::from_secs(2) {
                                last_handoff_log = Instant::now();
                                tracing::warn!("Input handoff awaiting previous owner release; expired input discarded");
                            }
                        }
                        continue;
                    }
                }
                if !batch_current() { continue; }
                if let Some(rect) = mon_opt {
                    injector.set_target_monitor(rect);
                }
                let request_batch_release = || {
                    let (lock, _) = &*worker_state;
                    let mut st = lock.lock().unwrap_or_else(|e| e.into_inner());
                    if st.batch_is_current(generation, cap_epoch) {
                        st.request_release(false);
                    }
                };
                if let Some(tf) = touch_ev {
                    if !batch_current() { continue; }
                    let mut ok = injector.inject_touch_frame(&tf);
                    #[cfg(windows)]
                    if !ok && batch_current()
                        && refresh_worker_input_desktop(&mut input_desktop, &mut last_desktop_refresh)
                        && batch_current()
                    {
                        ok = injector.inject_touch_frame(&tf);
                    }
                    if !ok {
                        request_batch_release();
                        if last_fail_log.elapsed() >= Duration::from_secs(2) {
                            last_fail_log = Instant::now();
                            tracing::warn!("Native touch input was not confirmed; stale input discarded and release requested");
                        }
                    }
                    continue;
                }

                let mut inject_event = |injector: &mut input::WinInputInjector,
                                        ev: &qlink_proto::control::InputEvent| {
                    if !batch_current() { return input::InjectionOutcome::Failed; }
                    let mut outcome = injector.inject(ev);
                    #[cfg(windows)]
                    if outcome == input::InjectionOutcome::Failed && batch_current()
                        && refresh_worker_input_desktop(&mut input_desktop, &mut last_desktop_refresh)
                        && batch_current()
                    {
                        outcome = injector.inject(ev);
                    }
                    if outcome != input::InjectionOutcome::Complete && last_fail_log.elapsed() >= Duration::from_secs(2) {
                        last_fail_log = Instant::now();
                        tracing::warn!(?outcome, "Host input not fully accepted; partial events will not be replayed");
                    }
                    outcome
                };
                if let Some((seq, x, y)) = mouse_opt {
                    if batch_current() && mouse_seq_accept(&mut last_mouse_seq, seq) {
                        let ev = qlink_proto::control::InputEvent {
                            event: Some(qlink_proto::control::InputKind::MouseAbs(
                                qlink_proto::control::MouseMoveAbs { x, y, seq },
                            )),
                        };
                        if inject_event(&mut injector, &ev) != input::InjectionOutcome::Complete {
                            // A queued click must not happen at the previous
                            // cursor coordinates if its preceding move failed.
                            request_batch_release();
                            continue;
                        }
                    }
                }
                if let Some(ev) = discrete_ev {
                    if !batch_current() { continue; }
                    let allow = match ev.event {
                        Some(qlink_proto::control::InputKind::MouseAbs(ref m)) =>
                            mouse_seq_accept(&mut last_mouse_seq, m.seq),
                        _ => true,
                    };
                    if allow && inject_event(&mut injector, &ev) != input::InjectionOutcome::Complete {
                        request_batch_release();
                    }
                }
                #[cfg(not(windows))]
                let _ = &mut last_desktop_refresh;
            }
            // Terminal exit is reached only after the owner release was
            // confirmed, or if this worker never held the input lease.
            debug_assert!(!owns_lease);
        });
        Self { state, perms, diagnostic, worker_id }
    }

    fn delivery_diagnostic(&self) -> input_injection_lease::DeliveryDiagnostic {
        use input_injection_lease::{DeliveryDiagnostic, InputInjectionLease};
        let current = self.diagnostic.load(Ordering::Acquire);
        // If the previous worker has now finished release, this expired
        // input stays discarded, but the user can submit new input.
        if current == DeliveryDiagnostic::HandoffPending as u8
            && InputInjectionLease::global().can_claim(self.worker_id)
        {
            let _ = self.diagnostic.compare_exchange(
                current, DeliveryDiagnostic::Clear as u8, Ordering::AcqRel, Ordering::Acquire,
            );
        }
        DeliveryDiagnostic::from_raw(self.diagnostic.load(Ordering::Acquire))
    }

    fn set_monitor(&self, rect: (i32, i32, u32, u32)) {
        if rect.2 == 0 || rect.3 == 0 {
            return;
        }
        let Some(epoch) = input_permission_epoch(&self.perms) else { return; };
        let (lock, _) = &*self.state;
        if let Ok(mut st) = lock.lock() {
            if st.prepare_enqueue(epoch) {
                st.target_monitor = Some(rect);
            }
        }
    }

    fn push_fast_mouse(&self, seq: u32, x: f32, y: f32) {
        let Some(epoch) = input_permission_epoch(&self.perms) else { return; };
        let (lock, cv) = &*self.state;
        if let Ok(mut st) = lock.lock() {
            if st.prepare_enqueue(epoch) {
                st.latest_mouse = Some((seq, x, y));
                cv.notify_one();
            }
        }
    }

    fn push_discrete(&self, ev: qlink_proto::control::InputEvent) {
        let Some(epoch) = input_permission_epoch(&self.perms) else { return; };
        let (lock, cv) = &*self.state;
        if let Ok(mut st) = lock.lock() {
            if st.prepare_enqueue(epoch) {
                st.enqueue_discrete(ev);
                cv.notify_one();
            }
        }
    }

    fn push_touch(&self, tf: qlink_proto::media::FastTouchDatagram) {
        let Some(epoch) = input_permission_epoch(&self.perms) else { return; };
        let (lock, cv) = &*self.state;
        if let Ok(mut st) = lock.lock() {
            if st.prepare_enqueue(epoch) {
                if st.touch_frames.len() < 128 {
                    st.touch_frames.push_back(tf);
                }
                cv.notify_one();
            }
        }
    }

    fn release_all(&self) {
        let (lock, cv) = &*self.state;
        if let Ok(mut st) = lock.lock() {
            if !st.closed {
                st.request_release(false);
                cv.notify_one();
            }
        }
    }

    fn shutdown(&self) {
        let (lock, cv) = &*self.state;
        if let Ok(mut st) = lock.lock() {
            if !st.closed {
                st.request_release(true);
                cv.notify_one();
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

#[tokio::main]
async fn main() -> Result<()> {
    enable_dpi_awareness();

    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| "qlink_host_win=info,qlink_win_codec=info,qlink_core=info,qlink_net=info".into()),
        )
        .init();

    let args = Args::parse();
    #[cfg(windows)]
    {
        if args.install_service {
            let _ = (&args.service_download_dir, &args.service_proxy_url);
            let raw_args: Vec<String> = std::env::args().skip(1).collect();
            service_win::install_and_start_service(&raw_args)?;
            return Ok(());
        }
        if args.uninstall_service {
            service_win::uninstall_service()?;
            return Ok(());
        }
        if args.service {
            let raw_args: Vec<String> = std::env::args().skip(1).collect();
            service_win::run_service_dispatcher(raw_args)?;
            return Ok(());
        }
        if service_win::is_running_as_system() {
            service_win::load_service_env_overrides(&service_win::protected_service_env_path());
        } else if let Some(ref id_path) = args.identity {
            service_win::load_service_env_overrides(id_path);
        }
        tracing::info!(
            running_as_system = service_win::is_running_as_system(),
            service_running = service_win::query_service_running(),
            sas_policy = system_ops::query_software_sas_policy(),
            "Windows Host privilege context initialized"
        );
    }
    // Keep Host alive across Windows 10/11 Modern Standby (S0ix) lock/screen-off & wake quickly on resume.
    system_ops::spawn_host_power_keepalive();
    // Elevate Host process priority to ABOVE_NORMAL (beats normal 3D games & video players without
    // interfering with Windows `audiodg.exe` realtime Pro Audio scheduling).
    unsafe {
        let _ = windows::Win32::System::Threading::SetPriorityClass(
            windows::Win32::System::Threading::GetCurrentProcess(),
            windows::Win32::System::Threading::ABOVE_NORMAL_PRIORITY_CLASS,
        );
    }
    // Initialize persistent rotating JSONL telemetry sink when running in `Qlink Dev` channel or with explicit log dir.
    // Never honor untrusted env-based dev log dirs when running as LOCAL SYSTEM in non-dev builds.
    let allow_env_dev_telemetry = cfg!(feature = "dev-telemetry") || !{
        #[cfg(windows)]
        {
            service_win::is_running_as_system()
        }
        #[cfg(not(windows))]
        {
            false
        }
    };
    let dev_channel = cfg!(feature = "dev-telemetry")
        || (allow_env_dev_telemetry
            && std::env::var("QLINK_CHANNEL")
                .ok()
                .is_some_and(|v| v.eq_ignore_ascii_case("dev")));
    let dev_log_env = if allow_env_dev_telemetry {
        std::env::var("QLINK_DEV_LOG_DIR").ok()
    } else {
        None
    };
    if dev_channel || dev_log_env.is_some() {
        let log_dir = dev_log_env
            .map(PathBuf::from)
            .unwrap_or_else(|| {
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

    let mut tool_ctx = qlink_tools::ToolHostContext {
        terminals: Arc::new(qlink_tools::terminal::TerminalRegistry::new()),
        file_root: None,
        file_scope: None,
        allow_port_forward: !args.no_port_forward,
        allow_remote_shell: !args.no_remote_shell,
        allow_file_transfer: !args.no_file_transfer,
        session_perms: None,
        reject_bulk_on_interactive: false,
        bulk_pacer: None,
    };
    if let Some(root) = args.file_root {
        tool_ctx = tool_ctx.with_file_root(root);
    }
    let tool_ctx = Arc::new(tool_ctx);

    let (peer_tx, mut peer_rx) = mpsc::channel::<HostPeer>(8);
    let cfg = HostAgentConfig {
        hub_ws_url: args.hub_url,
        hostname,
        os_name: std::env::consts::OS.to_string(),
        p2p_grace: Duration::from_millis(args.p2p_grace_ms),
    };

    let allow_remote_power = !matches!(
        args.local_preset.trim().to_ascii_lowercase().as_str(),
        "view_only" | "viewonly" | "view-only" | "file_only" | "fileonly" | "file-only"
    );
    let power_cb: Option<Arc<dyn Fn(String) + Send + Sync>> = Some(Arc::new(move |action: String| {
        if !allow_remote_power {
            tracing::warn!(action = %action, "Ignored out-of-band RemotePower due to restricted local_preset");
            return;
        }
        std::thread::spawn(move || match action.as_str() {
            "reboot" => {
                tracing::info!("Executing out-of-band remote reboot via Hub signaling");
                let _ = system_ops::reboot_host();
            }
            "shutdown" => {
                tracing::info!("Executing out-of-band remote shutdown via Hub signaling");
                let _ = system_ops::shutdown_host();
            }
            _ => {}
        });
    }));
    tokio::spawn(async move {
        let _ = run_host_agent_with_power(identity, cfg, peer_tx, power_cb).await;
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
        fps: qlink_proto::quality::normalize_target_fps(args.fps),
        bitrate_kbps: args.bitrate_kbps.clamp(500, qlink_proto::quality::MAX_BITRATE_KBPS),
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

    #[cfg(windows)]
    service_win::spawn_control_pipe_server(|trimmed| {
        if let Ok(val) = serde_json::from_str::<serde_json::Value>(trimmed) {
            match val.get("type").and_then(|v| v.as_str()) {
                Some("ping") => {
                    return serde_json::json!({
                        "type": "pong",
                        "running_as_system": service_win::is_running_as_system(),
                        "service_running": service_win::query_service_running(),
                        "sas_policy": system_ops::query_software_sas_policy(),
                        "pid": std::process::id(),
                    })
                    .to_string();
                }
                Some("disconnect_all") => {
                    let n = session_hub::HostSessionHub::global().disconnect_all();
                    tracing::info!(disconnected = n, "Host pipe IPC requested disconnect_all");
                    emit_host_sessions_event();
                    let sessions = session_hub::HostSessionHub::global().active_sessions_snapshot();
                    return serde_json::json!({ "type": "sessions", "sessions": sessions, "ok": true }).to_string();
                }
                Some("disconnect_viewer") => {
                    if let Some(vid) = val.get("viewer_id").and_then(|v| v.as_str()) {
                        let ok = session_hub::HostSessionHub::global().disconnect_viewer(vid.trim());
                        tracing::info!(viewer = %vid, disconnected = ok, "Host pipe IPC requested disconnect_viewer");
                        emit_host_sessions_event();
                        let sessions = session_hub::HostSessionHub::global().active_sessions_snapshot();
                        return serde_json::json!({ "type": "sessions", "sessions": sessions, "ok": ok }).to_string();
                    }
                }
                Some("query_sessions") => {
                    let sessions = session_hub::HostSessionHub::global().active_sessions_snapshot();
                    return serde_json::json!({ "type": "sessions", "sessions": sessions }).to_string();
                }
                Some("set_privacy_wallpaper") => {
                    if let Some(wp) = val.get("wallpaper").and_then(|v| v.as_str()) {
                        set_global_privacy_wallpaper(wp);
                        return serde_json::json!({ "type": "ok" }).to_string();
                    }
                }
                Some("export_diag") => {
                    // SECURITY: Never write to a client-supplied path from the SYSTEM control pipe.
                    // Return the redacted flight-recorder JSON inline so Desktop writes it as the current user.
                    let exp_flags = record_exp_flag_snapshot_to_flight_recorder("export_diag_pipe");
                    let diag_json = qlink_media::diagnostics::flight_recorder().export_json();
                    let bytes = diag_json.len();
                    return serde_json::json!({
                        "type": "diag_exported",
                        "ok": true,
                        "bytes": bytes,
                        "diag_json": diag_json,
                        "exp_flag_triggers": exp_flags,
                    })
                    .to_string();
                }
                _ => {}
            }
        }
        serde_json::json!({ "type": "error", "error": "invalid_command" }).to_string()
    });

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
                            Some("set_privacy_wallpaper") => {
                                if let Some(wp) = val.get("wallpaper").and_then(|v| v.as_str()) {
                                    set_global_privacy_wallpaper(wp);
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
                                let exp_flags =
                                    record_exp_flag_snapshot_to_flight_recorder("export_diag_stdin");
                                match qlink_media::diagnostics::flight_recorder().export_to_file(&target_path) {
                                    Ok(bytes) => {
                                        let ev = serde_json::json!({
                                            "type": "diag_exported",
                                            "path": target_path.to_string_lossy(),
                                            "bytes": bytes,
                                            "exp_flag_triggers": exp_flags,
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
    Ok(())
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

fn record_exp_flag_snapshot_to_flight_recorder(
    context: &str,
) -> qlink_proto::exp_flags::ExpFlagTriggerSnapshot {
    let snap = qlink_proto::exp_flags::ExpFlagTriggerSnapshot::capture();
    let detail = serde_json::json!({
        "context": context,
        "exp_flag_triggers": snap,
    })
    .to_string();
    qlink_media::diagnostics::record_diag(
        qlink_media::diagnostics::DiagCategory::Telemetry,
        "exp_flag_triggers",
        detail,
    );
    snap
}

fn export_host_flight_diag_best_effort() {
    let _ = record_exp_flag_snapshot_to_flight_recorder("host_flight_export");
    let path = default_host_flight_diag_path();
    if let Some(parent) = path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    let _ = qlink_media::diagnostics::flight_recorder().export_to_file(&path);
}

/// P1.3 helper for `QLINK_FRAME_AGE`: only fires `ExpFlag::FrameAge` when the flag-gated
/// dynamic age-limit branch computes a tighter limit strictly `< 180ms`.
#[inline]
fn resolve_video_frame_age_limit(
    age_trial: bool,
    is_keyframe: bool,
    dropping: bool,
    age: Duration,
    is_lan: bool,
    is_auto_quality: bool,
    dynamic_limit: impl FnOnce() -> Duration,
) -> Duration {
    const DEFAULT_LIMIT: Duration = Duration::from_millis(180);
    if age_trial
        && !is_keyframe
        && !dropping
        && age >= Duration::from_millis(90)
        && !is_lan
        && is_auto_quality
    {
        let limit = dynamic_limit();
        if limit < DEFAULT_LIMIT {
            qlink_proto::exp_flags::record_exp_flag_trigger(
                qlink_proto::exp_flags::ExpFlag::FrameAge,
            );
        }
        limit
    } else {
        DEFAULT_LIMIT
    }
}

/// P1.3 helper for `QLINK_STRICT_WIRE_BUDGET`: only fires `ExpFlag::StrictWireBudget` when
/// the strict WAN Auto wire-budget actually applies (`strict && !plan.constrained && plan.video_kbps >= 1200`).
#[inline]
#[allow(clippy::too_many_arguments)]
fn compute_strict_wire_budget_decision(
    budget_trial: bool,
    is_auto_q: bool,
    is_lan: bool,
    sqc_total_budget_kbps: Option<u32>,
    wire_window: &qlink_media::feedback::WireWindow,
    final_enc_br: u32,
    min_cc_wire: u32,
    overhead_ratio: f32,
) -> (qlink_media::feedback::WirePlan, u32, bool) {
    let total = sqc_total_budget_kbps.unwrap_or(min_cc_wire);
    let strict = budget_trial && is_auto_q && !is_lan && sqc_total_budget_kbps.is_some();
    let plan_budget = if strict {
        wire_window.video_budget(total)
    } else {
        total
    };
    let plan = qlink_media::feedback::WirePlan::new(plan_budget, final_enc_br, overhead_ratio);
    let apply = strict && !plan.constrained && plan.video_kbps >= 1200;
    if apply {
        qlink_proto::exp_flags::record_exp_flag_trigger(
            qlink_proto::exp_flags::ExpFlag::StrictWireBudget,
        );
    }
    let synced_cc = if apply { total } else { total.max(min_cc_wire) };
    (plan, synced_cc, apply)
}

/// P1.3 + P2.1 helper: routes ALL capture outcomes (`Updated`, `PointerOnly`, `Timeout`)
/// through `observe_video` whenever `QLINK_NORMALIZE_CONTENT=1` so `PointerOnly`/`Timeout`
/// never bypass `observe_video`'s 250ms exit hysteresis.
#[cfg(windows)]
#[allow(clippy::too_many_arguments)]
fn observe_capture_content_probe(
    content_probe: &mut qlink_media::operating_point::ContentProbe,
    normalize_content: bool,
    damage_ratio: f32,
    observed_bytes: usize,
    encode_size: (u32, u32),
    frame_interval: Duration,
    active_codec: qlink_win_codec::codec::VideoCodecKind,
    now: Instant,
) -> qlink_media::operating_point::ContentClass {
    if normalize_content {
        let prev = content_probe.current();
        let codec = match active_codec {
            qlink_win_codec::codec::VideoCodecKind::Hevc => qlink_proto::control::VideoCodec::H265,
            qlink_win_codec::codec::VideoCodecKind::Av1 => qlink_proto::control::VideoCodec::Av1,
            qlink_win_codec::codec::VideoCodecKind::H264 => qlink_proto::control::VideoCodec::H264,
        };
        let cls = content_probe.observe_video(
            damage_ratio,
            observed_bytes,
            encode_size,
            frame_interval,
            codec,
            now,
        );
        // Count trigger only when observe_video actively evaluates non-static/non-noop frames.
        if observed_bytes > 0
            && (damage_ratio > 0.0005
                || prev != qlink_media::operating_point::ContentClass::Static
                || cls != qlink_media::operating_point::ContentClass::Static)
        {
            qlink_proto::exp_flags::record_exp_flag_trigger(
                qlink_proto::exp_flags::ExpFlag::NormalizeContent,
            );
        }
        cls
    } else {
        content_probe.observe(damage_ratio, observed_bytes, now)
    }
}

/// P2.3: Designates a single active `Low`-tier telemetry/`QualityIntent` owner per display
/// with deterministic FIFO failover on disconnect or promotion to `High`, eliminating
/// 2-spectator telemetry deadlocks and `QualityIntent` contention.
#[derive(Default)]
struct LowTierOwnerRegistry {
    by_display: std::sync::Mutex<std::collections::HashMap<u32, std::collections::VecDeque<String>>>,
}

impl LowTierOwnerRegistry {
    fn global() -> &'static Self {
        static GLOBAL: std::sync::OnceLock<LowTierOwnerRegistry> = std::sync::OnceLock::new();
        GLOBAL.get_or_init(Self::default)
    }

    fn join(&self, display_index: u32, session_id: &str) -> bool {
        let mut map = self.by_display.lock().unwrap_or_else(|e| e.into_inner());
        let q = map.entry(display_index).or_default();
        if !q.iter().any(|s| s == session_id) {
            q.push_back(session_id.to_string());
        }
        q.front().is_some_and(|s| s == session_id)
    }

    fn leave(&self, display_index: u32, session_id: &str) -> Option<String> {
        let mut map = self.by_display.lock().unwrap_or_else(|e| e.into_inner());
        let q = map.get_mut(&display_index)?;
        q.retain(|s| s != session_id);
        let next = q.front().cloned();
        if q.is_empty() {
            map.remove(&display_index);
        }
        next
    }

    fn is_owner(&self, display_index: u32, session_id: &str) -> bool {
        let map = self.by_display.lock().unwrap_or_else(|e| e.into_inner());
        map.get(&display_index)
            .and_then(|q| q.front())
            .is_some_and(|s| s == session_id)
    }

    #[cfg(test)]
    fn current_owner(&self, display_index: u32) -> Option<String> {
        let map = self.by_display.lock().unwrap_or_else(|e| e.into_inner());
        map.get(&display_index).and_then(|q| q.front().cloned())
    }
}

/// RAII membership guard for `LowTierOwnerRegistry`: automatically calls `leave()` on drop so
/// admission rejection, early return, or panic can never leak a front owner!
struct LowTierOwnerGuard<'a> {
    registry: &'a LowTierOwnerRegistry,
    display_index: u32,
    session_id: String,
}

impl<'a> LowTierOwnerGuard<'a> {
    fn join(
        registry: &'a LowTierOwnerRegistry,
        display_index: u32,
        session_id: String,
    ) -> (Self, bool) {
        let is_owner = registry.join(display_index, &session_id);
        (
            Self {
                registry,
                display_index,
                session_id,
            },
            is_owner,
        )
    }
}

impl Drop for LowTierOwnerGuard<'_> {
    fn drop(&mut self) {
        let _ = self.registry.leave(self.display_index, &self.session_id);
    }
}

/// Returns `true` iff this session is authorized to mutate the shared `VideoProducerControl`
/// for `tier` (`High`: Controller or sole subscriber; `Low`: designated `Low` owner).
#[inline]
fn is_tier_producer_owner(
    tier: capture_registry::RenditionTier,
    is_controller: bool,
    high_subscriber_count: usize,
    is_low_owner: bool,
) -> bool {
    match tier {
        capture_registry::RenditionTier::High => is_controller || high_subscriber_count <= 1,
        capture_registry::RenditionTier::Low => is_low_owner,
    }
}

/// P2.3: Rendition tier transition triggered by a control handoff / role change.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum TierTransitionAction {
    Stay,
    PromoteLowToHigh,
    DemoteHighToLow,
}

#[inline]
fn decide_tier_transition_on_role_change(
    tools_only: bool,
    current_tier: capture_registry::RenditionTier,
    new_role: qlink_proto::control::SessionRole,
    high_subscriber_count: usize,
    high_codec_supported_by_viewer: bool,
) -> TierTransitionAction {
    if tools_only {
        return TierTransitionAction::Stay;
    }
    match (current_tier, new_role) {
        (capture_registry::RenditionTier::Low, qlink_proto::control::SessionRole::Controller) => {
            TierTransitionAction::PromoteLowToHigh
        }
        (capture_registry::RenditionTier::High, qlink_proto::control::SessionRole::Viewer)
            if !high_codec_supported_by_viewer || high_subscriber_count > 1 =>
        {
            TierTransitionAction::DemoteHighToLow
        }
        _ => TierTransitionAction::Stay,
    }
}

/// P2.3: Dynamic `(min_qp, max_qp)` for `run_shared_ring_low_encode_loop` with `max_qp`
/// strictly in `38..=46` driven by bitrate, link cleanliness, weak-link pressure, and VBV mode.
fn compute_low_rendition_qp_bounds(
    bitrate_kbps: u32,
    link_clean: bool,
    weak_level: qlink_media::weak_link::Level,
    tight_vbv: bool,
) -> (u32, u32) {
    let (base_min, base_max) = if bitrate_kbps >= 8_500 {
        (10u32, 38u32)
    } else if bitrate_kbps >= 6_000 {
        (12, 40)
    } else if bitrate_kbps >= 3_500 {
        (13, 42)
    } else if bitrate_kbps >= 1_800 {
        (14, 44)
    } else {
        (16, 46)
    };
    let mut max_qp = base_max;
    if !link_clean {
        max_qp = max_qp.saturating_add(2);
    }
    if tight_vbv {
        max_qp = max_qp.saturating_add(1);
    }
    match weak_level {
        qlink_media::weak_link::Level::Normal => {}
        qlink_media::weak_link::Level::Reduced => max_qp = max_qp.max(44),
        qlink_media::weak_link::Level::Emergency => max_qp = 46,
    }
    let max_qp = max_qp.clamp(38, 46);
    let min_qp = base_min.min(max_qp.saturating_sub(4));
    (min_qp, max_qp)
}

/// P2.3: Dynamic resolution selector for `run_shared_ring_low_encode_loop` respecting Low's
/// 1080p ceiling, the Low owner's viewport/decoder bounds, user scale, link budget, and weak-link level.
#[allow(clippy::too_many_arguments)]
fn compute_low_rendition_dimensions(
    src_w: u32,
    src_h: u32,
    cfg_max_w: u32,
    cfg_max_h: u32,
    peer_max_w: u32,
    peer_max_h: u32,
    user_scale_pct: u32,
    bitrate_kbps: u32,
    fps: u32,
    codec: qlink_proto::control::VideoCodec,
    quality_intent: qlink_proto::control::QualityIntentMode,
    auto_quality: bool,
    link_clean: bool,
    weak_limit: qlink_media::weak_link::Level,
    encode_sqc: &mut qlink_media::sqc::EncodeSqc,
    now: Instant,
) -> (u32, u32) {
    let low_cap_w = if cfg_max_w > 0 { cfg_max_w.min(1920) } else { 1920 };
    let low_cap_h = if cfg_max_h > 0 { cfg_max_h.min(1080) } else { 1080 };
    let eff_peer_w = if peer_max_w >= 320 { peer_max_w.min(1920) } else { 1920 };
    let eff_peer_h = if peer_max_h >= 240 { peer_max_h.min(1080) } else { 1080 };
    let (raw_w, raw_h) = if auto_quality && user_scale_pct >= 100 {
        let op = encode_sqc.select_operating_point(
            src_w,
            src_h,
            low_cap_w,
            low_cap_h,
            eff_peer_w,
            eff_peer_h,
            bitrate_kbps,
            fps.clamp(10, 60),
            codec,
            quality_intent,
            qlink_media::operating_point::ContentClass::OfficeText,
            link_clean,
            now,
        );
        weak_limit.dimensions(op.width, op.height)
    } else {
        let ceil_w = low_cap_w.min(eff_peer_w);
        let ceil_h = low_cap_h.min(eff_peer_h);
        let (sw, sh) = compute_tier_encode_dimensions(
            src_w,
            src_h,
            ceil_w,
            ceil_h,
            user_scale_pct.clamp(25, 100),
            bitrate_kbps,
        );
        weak_limit.dimensions(sw, sh)
    };
    let even_w = (raw_w.min(low_cap_w).min(eff_peer_w) & !1).max(320);
    let even_h = (raw_h.min(low_cap_h).min(eff_peer_h) & !1).max(240);
    (even_w, even_h)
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

/// Process-wide per-viewer `LinkCoordinator` registry so interactive `qlink/2` telemetry
/// immediately paces/pauses concurrent `qlink-bulk/2` file transfers for the same viewer.
fn link_coordinator_for_viewer(
    viewer_device_id: &str,
    route: qlink_net::connector::RouteKind,
    initial_bw_kbps: u32,
) -> Arc<std::sync::Mutex<qlink_media::link_coordinator::LinkCoordinator>> {
    use std::collections::HashMap;
    use std::sync::OnceLock;
    static REG: OnceLock<
        std::sync::Mutex<
            HashMap<String, Arc<std::sync::Mutex<qlink_media::link_coordinator::LinkCoordinator>>>,
        >,
    > = OnceLock::new();
    let budget_route = if route.is_lan() {
        qlink_media::link_coordinator::RouteBudgetKind::LanDirect
    } else if route.is_relay() {
        qlink_media::link_coordinator::RouteBudgetKind::RelayBackup
    } else {
        qlink_media::link_coordinator::RouteBudgetKind::DirectP2p
    };
    let map = REG.get_or_init(|| std::sync::Mutex::new(HashMap::new()));
    let mut g = map.lock().unwrap_or_else(|e| e.into_inner());
    let entry = g
        .entry(viewer_device_id.to_string())
        .or_insert_with(|| {
            Arc::new(std::sync::Mutex::new(
                qlink_media::link_coordinator::LinkCoordinator::new(budget_route, initial_bw_kbps),
            ))
        })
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

    // Security (Strict 1-to-1 exclusive remote control by default — zero multi-viewer overhead):
    // Non-same-account peers can never preempt an active controller, so fast-reject them before auth.
    // Same-account peers proceed to peek `Hello.force_takeover` below so explicit takeover works atomically.
    let allow_multi_viewer = std::env::var("QLINK_ALLOW_MULTI_VIEWER")
        .ok()
        .is_some_and(|v| v == "1" || v.eq_ignore_ascii_case("true"));
    let strict_exclusive_pre = !allow_multi_viewer;
    if strict_exclusive_pre && !tools_only && !peer.same_account {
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
                            | ControlPayload::QualityIntent(_)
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

    // Phase 4: Dedicated thread for Host physical speaker mute-run (auto-restores original mute on exit when enabled!)
    let (mute_tx, mute_rx) = std::sync::mpsc::channel::<MuteCmd>();
    let host_muted_flag = Arc::new(AtomicBool::new(false));
    {
        let muted_flag = host_muted_flag.clone();
        let initial_mute = cfg.mute_host;
        std::thread::spawn(move || {
            #[cfg(windows)]
            {
                if let Ok(mut guard) = qlink_win_codec::audio::LocalSpeakerMuteGuard::acquire(initial_mute) {
                    muted_flag.store(guard.is_muted(), Ordering::Release);
                    while let Ok(cmd) = mute_rx.recv() {
                        match cmd {
                            MuteCmd::SetMute(req_mute) => {
                                if guard.set_muted(req_mute).is_ok() {
                                    muted_flag.store(guard.is_muted(), Ordering::Release);
                                }
                            }
                            MuteCmd::SetRestoreOnExit(restore) => {
                                guard.set_restore_on_drop(restore);
                            }
                        }
                    }
                    // `guard` drops here -> restores original physical speaker mute state if restore_on_drop is true!
                }
            }
            #[cfg(not(windows))]
            let _ = (mute_rx, muted_flag, initial_mute);
        });
    }

    // Phase 4: Dedicated thread for ViGEmBus Virtual Xbox 360 Controller (4 slots + rumble feedback)
    let (rumble_tx, mut rumble_rx) = mpsc::channel::<qlink_proto::control::GamepadRumble>(32);
    let (gamepad_tx, gamepad_rx) = std::sync::mpsc::channel::<qlink_proto::control::GamepadState>();
    let gamepad_ready_flag = Arc::new(AtomicBool::new(false));
    if cfg.gamepad_enabled {
        let ready_flag = gamepad_ready_flag.clone();
        std::thread::spawn(move || {
            let mut hub = qlink_advanced::gamepad::VirtualGamepadHub::open(rumble_tx);
            ready_flag.store(hub.driver_ready(), Ordering::Release);
            while let Ok(st) = gamepad_rx.recv() {
                hub.submit(&st);
            }
            hub.reset_all();
        });
    } else {
        drop(rumble_tx);
        drop(gamepad_rx);
    }

    // Phase 4 + VIEW-04: Multi-Viewer & Controller shared voice mixer (`MEDIA_MIC_ADPCM 0x22`)
    if cfg.mic_enabled {
        let mut mic_rx = peer.take_mic_rx();
        std::thread::spawn(move || {
            let _mmcss_guard = qlink_win_codec::timer::MmcssGuard::enter("Pro Audio");
            while let Some(pkt) = mic_rx.blocking_recv() {
                if let Some(pcm) = qlink_win_codec::audio::decode_stereo_adpcm(&pkt.payload) {
                    session_hub::MultiVoiceMixer::global().submit_pcm(&pcm);
                }
            }
        });
    }

    // Dedicated OS thread for Win32 input injection (zero async loop blocking + unified mouse_seq)
    let stop = Arc::new(AtomicBool::new(false));
    let session_perms = qlink_tools::SessionToolPermissions::new(false);
    let input_worker = InputWorkerHandle::spawn(session_perms.clone());
    let _input_worker_session_guard = InputWorkerSessionGuard(input_worker.clone());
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

    // Peek initial `Hello` (preserving all buffered messages in `early_controls`) so Host knows
    // both human-readable `sender_name` and explicit same-account `force_takeover` BEFORE joining!
    let mut hello_sender_name = peer.viewer_device_id.clone();
    let mut hello_force_takeover = false;
    if !tools_only {
        let mut found_hello = false;
        for msg in &early_controls {
            if let Some(ControlPayload::Hello(ref h)) = msg.payload {
                if !h.sender_name.trim().is_empty() {
                    hello_sender_name = h.sender_name.trim().chars().take(64).collect();
                }
                hello_force_takeover = h.force_takeover;
                found_hello = true;
                break;
            }
        }
        if !found_hello {
            let _ = tokio::time::timeout(Duration::from_millis(1200), async {
                for _ in 0..8 {
                    let Some(msg) = peer.recv_control().await else {
                        break;
                    };
                    let is_hello = if let Some(ControlPayload::Hello(ref h)) = msg.payload {
                        if !h.sender_name.trim().is_empty() {
                            hello_sender_name = h.sender_name.trim().chars().take(64).collect();
                        }
                        hello_force_takeover = h.force_takeover;
                        true
                    } else {
                        false
                    };
                    early_controls.push_back(msg);
                    if is_hello {
                        break;
                    }
                }
            })
            .await;
        }
    }

    // Join process-wide session coordinator:
    // - Default: Strict 1-to-1 exclusive control (`try_join_exclusive_or_preempt`) with atomic
    //   same-account `force_takeover` (zero concurrent encoders / zero performance overhead!).
    // - Multi-viewer opt-in only via `QLINK_ALLOW_MULTI_VIEWER=1`.
    let (initial_role_update, mut role_rx) = {
        let demote_input = input_worker.clone();
        let demote_gp = gamepad_tx.clone();
        let gp_enabled = cfg.gamepad_enabled;
        let strict_exclusive = !allow_multi_viewer;
        let on_demote_cb: Arc<dyn Fn() + Send + Sync> = Arc::new(move || {
            demote_input.release_all();
            if gp_enabled {
                let _ = demote_gp.send(qlink_proto::control::GamepadState::default());
            }
        });
        let join_res = if strict_exclusive {
            session_hub::HostSessionHub::global().try_join_exclusive_or_preempt(
                peer.session_id.clone(),
                peer.viewer_device_id.clone(),
                hello_sender_name.clone(),
                peer.same_account,
                qlink_proto::control::SessionRole::Unspecified,
                session_perms.clone(),
                on_demote_cb,
                stop.clone(),
                Some(peer.close_handle()),
                tools_only,
                hello_force_takeover,
            )
        } else {
            session_hub::HostSessionHub::global().try_join_v2_session(
                peer.session_id.clone(),
                peer.viewer_device_id.clone(),
                hello_sender_name.clone(),
                peer.same_account,
                qlink_proto::control::SessionRole::Unspecified,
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
            input_worker.shutdown();
            session_hub::HostSessionHub::global().leave_session(&peer.session_id);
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
    let _ = session_perms.update_capabilities(
        granted_mask,
        initial_assigned_role == qlink_proto::control::SessionRole::Controller,
    );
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
    let peer_is_cellular = Arc::new(AtomicBool::new(false));
    let peer_hevc_444_cap = Arc::new(AtomicBool::new(false));
    // Default to 4:2:0 (faster, smaller IDRs, universal DXVA NV12 SRV zero-copy) until Viewer
    // explicitly opts into "真彩 4:4:4" (`quality:chroma=444`).
    let user_allow_444 = Arc::new(AtomicBool::new(false));
    // M4: Centralized TuningProfile + resolution-tiered LAN Auto startup (6M-12M instead of blind 20M)
    // + unified NetSqc & IdrArbiter eliminating multi-writer conflicts.
    let tuning_profile = qlink_media::tuning::TuningProfile::load_from_env();
    let is_weak_cellular_start =
        !peer.path.route.is_lan() && (peer.path.hotspot_link || peer.path.rtt_ms >= 65.0);
    let start_kbps = if cfg.auto_quality && peer.path.route.is_lan() {
        tuning_profile.lan_startup_bitrate_kbps(cfg.max_width.min(3840), cfg.max_height.min(2160))
    } else if cfg.auto_quality && is_weak_cellular_start {
        // 5G/cellular readable startup (5 Mbps): crisp frame-1 desktop text without RLC bloat
        cfg.bitrate_kbps.min(5_000)
    } else if cfg.auto_quality {
        cfg.bitrate_kbps.min(8_000)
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
    let idr_arbiter_tx = idr_arbiter.clone();

    // v2.0 Single-Owner Process-Wide CaptureRegistry & Dual-Rendition Fanout (I1/I2/I3/I6):
    // - Controller owns `High` (up to 4K / 144fps / 50Mbps) with zero-copy single-capture path.
    // - Concurrent secondary/viewer clients route to independent `Low` rendition (capped at
    //   1080p60 / 10Mbps) sharing `High`'s VRAM ring so multi-device sessions NEVER interlock FPS/quality!
    const LOW_RENDITION_MAX_W: u32 = 1920;
    const LOW_RENDITION_MAX_H: u32 = 1080;
    const LOW_RENDITION_MAX_FPS: u32 = 60;
    const LOW_RENDITION_MAX_BITRATE_KBPS: u32 = 10_000;

    let mut active_tier = capture_registry::RenditionTier::High;
    let mut low_owner_guard: Option<LowTierOwnerGuard<'static>> = None;
    let worker_route_lan = peer.path.route.is_lan();
    let worker_route_metered = peer.path.route.is_relay() || peer.path.hotspot_link;
    let (capture_sub_opt, mut producer_ctrl) = if !tools_only {
        let is_ctrl = initial_assigned_role == qlink_proto::control::SessionRole::Controller;
        let reg = capture_registry::CaptureRegistry::global();
        let (tier, init_codec, tier_fps, tier_br, tier_mw, tier_mh) = if is_ctrl
            || reg.subscriber_count(0, capture_registry::RenditionTier::High) == 0
        {
            (
                capture_registry::RenditionTier::High,
                VideoCodec::H264,
                cfg.fps,
                start_kbps,
                cfg.max_width,
                cfg.max_height,
            )
        } else {
            (
                capture_registry::RenditionTier::Low,
                VideoCodec::H264,
                cfg.fps.min(LOW_RENDITION_MAX_FPS),
                start_kbps.min(LOW_RENDITION_MAX_BITRATE_KBPS),
                cfg.max_width.min(LOW_RENDITION_MAX_W),
                cfg.max_height.min(LOW_RENDITION_MAX_H),
            )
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
                    tier_fps,
                    tier_br,
                    tier_mw,
                    tier_mh,
                    cfg.auto_quality,
                    cfg.prefer_hw,
                    init_codec,
                )
            },
        ) {
            Ok((sub, ctrl, should_spawn)) => {
                if tier == capture_registry::RenditionTier::Low {
                    let (guard, _) = LowTierOwnerGuard::join(
                        LowTierOwnerRegistry::global(),
                        0,
                        peer.session_id.clone(),
                    );
                    let _ = low_owner_guard.replace(guard);
                }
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
                } else if is_ctrl {
                    // Reset per-session FPS/thermal/mobile overrides when a new Controller attaches
                    // to a still-live producer so a previous Mobile session's FPS cap never leaks.
                    ctrl.target_fps.store(tier_fps, Ordering::Relaxed);
                    ctrl.thermal_fps_cap.store(0, Ordering::Release);
                    ctrl.peer_max_fps.store(0, Ordering::Release);
                    ctrl.headroom_fps_cap.store(0, Ordering::Release);
                    ctrl.user_fps_epoch.fetch_add(1, Ordering::Release);
                    ctrl.peer_is_mobile.store(false, Ordering::Release);
                    ctrl.force_reconfig.store(true, Ordering::Release);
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
    let (sub_switch_tx, mut sub_switch_rx) =
        mpsc::unbounded_channel::<(
            capture_registry::SubscriptionHandle,
            Arc<capture_registry::VideoProducerControl>,
        )>();

    let mut peer_hello_max_w: u32 = 0;
    let mut peer_hello_max_h: u32 = 0;
    let mut peer_hello_max_fps: u32 = 0;
    let mut peer_hello_is_mobile = false;
    let mut peer_hello_hw_cursor = false;
    #[cfg(windows)]
    let mut peer_hello_codecs: Vec<qlink_win_codec::codec::VideoCodecKind> = Vec::new();
    let mut last_observed_role = initial_assigned_role;
    let mut was_low_owner = active_tier == capture_registry::RenditionTier::Low
        && LowTierOwnerRegistry::global().is_owner(0, &peer.session_id);
    let mut pending_handoff_demote_to_low = false;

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
    if cfg.clipboard_enabled && !tools_only {
        let clip_stop = stop.clone();
        let clip_dev_id = host_device_id.clone();
        let clip_perms = session_perms.clone();
        let clip_dir = cfg.clipboard_direction;
        let clip_block_sens = cfg.clipboard_block_sensitive;
        std::thread::spawn(move || {
            let mut tracker = qlink_tools::clipboard::ClipboardTracker::new(clip_dev_id);
            tracker.set_direction(clip_dir);
            while !clip_stop.load(Ordering::Acquire) {
                while let Ok(remote) = clip_in_rx.try_recv() {
                    if clip_perms.is_controller() {
                        if clip_block_sens && qlink_tools::clipboard::contains_sensitive_hint(&remote.text) {
                            tracing::warn!("Blocked incoming sensitive clipboard payload on Host");
                            continue;
                        }
                        let _ = tracker.apply_remote(&remote);
                    }
                }
                // Confirmed Product Rule: Viewers are strictly forbidden from reading OR writing Host clipboard!
                if clip_perms.is_controller() {
                    if let Some(local) = tracker.poll_local_change() {
                        if clip_block_sens && qlink_tools::clipboard::contains_sensitive_hint(&local.text) {
                            tracing::warn!("Blocked outgoing sensitive clipboard payload on Host");
                        } else {
                            let _ = clip_out_tx.try_send(local);
                        }
                    }
                }
                std::thread::sleep(Duration::from_millis(250));
            }
        });
    } else {
        drop(clip_out_tx);
    }
    let mut last_fps_step = Instant::now();
    let mut last_local_step_down = Instant::now() - Duration::from_secs(5);
    let init_host_qpath = peer.conn.stats().path;
    let mut host_dl_prev_sent = init_host_qpath.sent_packets;
    let mut host_dl_prev_lost = init_host_qpath.lost_packets;
    let mut host_dl_win_sent: u64 = 0;
    let mut host_dl_win_lost: u64 = 0;
    let mut host_dl_win_start = Instant::now();
    let mut host_dl_loss_pct: f32 = 0.0;
    let mut host_dl_loss_valid = false;
    let mut host_dl_base_rtt_ms: f64 = 0.0;
    let mut host_dl_base_rtt_at = Instant::now();
    let mut host_dl_win_min_rtt_ms: f64 = f64::MAX;
    let mut host_dl_win_start_rtt = Instant::now();
    let mut last_synced_route = peer.current_route();
    let mut last_synced_path_epoch = peer.path_epoch();
    let session_started_at = Instant::now();
    let mut last_first_frame_idr_at: Option<Instant> = None;
    let mut last_codec_reconfig_at: Option<Instant> = None;
    let video_sent_frames = Arc::new(std::sync::atomic::AtomicU64::new(0));
    let video_sent_frames_tx = video_sent_frames.clone();
    let mut fec_unrec_1s_win: std::collections::VecDeque<(Instant, u32)> =
        std::collections::VecDeque::with_capacity(8);
    let mut decode_pressure = qlink_media::feedback::DecodePressure::default();
    let budget_trial = std::env::var("QLINK_STRICT_WIRE_BUDGET").is_ok_and(|v| v == "1");
    let age_trial = std::env::var("QLINK_FRAME_AGE").is_ok_and(|v| v == "1");
    let mut wire_window = qlink_media::feedback::WireWindow::default();
    let mut feedback_epoch = 0u64;
    let mut burst_protection = qlink_media::feedback::BurstProtection::default();
    let mut weak_link = qlink_media::weak_link::WeakLink::default();
    let mut manual_severe_streak: u8 = 0;
    let mut manual_congestion_ceil: Option<(u32, Instant)> = None;
    let mut last_manual_ramp = Instant::now() - Duration::from_secs(5);
    let mut enc_bytes_win_start = Instant::now();
    let mut packet_overhead = 0.0f32;
    let mut actual_enc_kbps: u32 = 0;

    // Dedicated async video datagram sender decoupled from control/input loop:
    // receives directly from the capture/encode worker via keyframe-priority FrameQueueRx!
    let video_sender = peer.video_sender();
    video_sender.set_rate_hints(start_kbps, cfg.fps);
    let video_sender_ctrl = video_sender.clone();
    let video_stop = stop.clone();
    let mut video_disp_idx = target_display.clone();
    let mut video_idr = force_idr_flag.clone();
    let mut video_negotiated_codec = negotiated_codec.clone();
    let mut video_codec_epoch = producer_ctrl.codec_epoch.clone();
    let mut video_proto_v2 = peer_protocol_v2.clone();
    let mut video_target_bitrate = target_bitrate.clone();
    let mut video_manual_tier = producer_ctrl.manual_tier_kbps.clone();
    let mut video_auto_flag = auto_quality_flag.clone();
    let mut video_target_fps = target_fps.clone();
    let video_perms = session_perms.clone();
    let video_paused = Arc::new(AtomicBool::new(false));
    let video_paused_tx = video_paused.clone();
    let mut ltr_invalidate_rx = peer.take_ltr_invalidate_rx();
    let mut video_ltr_queue = producer_ctrl.pending_ltr_invalidate.clone();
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
        video_sender.set_wire_clock_origin(mono_origin);
        let mut frame_id = 1u32;
        let mut wire_ts_ring: std::collections::VecDeque<(u32, u64)> =
            std::collections::VecDeque::with_capacity(128);
        let mut ltr_rx_open = true;
        let mut dropping = false;
        let mut dropping_since: Option<Instant> = None;
        let mut last_codec_epoch = video_codec_epoch.load(Ordering::Acquire);
        let mut sent_frames = 0u64;
        let mut last_backlog_idr = Instant::now() - Duration::from_secs(5);
        let mut backlog_drop_streak = 0u32;
        let mut last_local_backoff = Instant::now() - Duration::from_secs(5);
        let mut tx_base_rtt_ms: f64 = 0.0;
        let mut tx_base_rtt_at = Instant::now();
        let mut tx_win_min_rtt_ms: f64 = f64::MAX;
        let mut tx_win_start = Instant::now();
        let mut tx_empty_high_rtt_since: Option<Instant> = None;
        let mut last_tx_route = video_sender.current_route();
        let mut high_q_since: Option<Instant> = None;
        macro_rules! apply_sub_switch {
            ($new_sub:expr, $new_ctrl:expr) => {{
                active_sub = $new_sub;
                video_disp_idx = $new_ctrl.target_display.clone();
                video_idr = $new_ctrl.force_idr.clone();
                video_ltr_queue = $new_ctrl.pending_ltr_invalidate.clone();
                video_negotiated_codec = $new_ctrl.negotiated_codec.clone();
                video_codec_epoch = $new_ctrl.codec_epoch.clone();
                video_proto_v2 = $new_ctrl.peer_protocol_v2.clone();
                video_target_bitrate = $new_ctrl.target_bitrate.clone();
                video_manual_tier = $new_ctrl.manual_tier_kbps.clone();
                video_auto_flag = $new_ctrl.auto_quality.clone();
                video_target_fps = $new_ctrl.target_fps.clone();
                last_codec_epoch = video_codec_epoch.load(Ordering::Acquire);
                wire_ts_ring.clear();
                dropping = true;
                dropping_since = Some(Instant::now());
                video_idr.store(true, Ordering::Release);
                last_backlog_idr = Instant::now();
            }};
        }
        loop {
            let ready = tokio::select! {
                biased;
                Some((new_sub, new_ctrl)) = sub_switch_rx.recv() => {
                    apply_sub_switch!(new_sub, new_ctrl);
                    continue;
                }
                res = ltr_invalidate_rx.recv(), if ltr_rx_open => {
                    let Some(bad_wire_fid) = res else {
                        ltr_rx_open = false;
                        continue;
                    };
                    let total_subs = capture_registry::CaptureRegistry::global().total_subscriber_count();
                    route_ltr_invalidate(
                        bad_wire_fid,
                        total_subs,
                        &wire_ts_ring,
                        &video_ltr_queue,
                        &idr_arbiter_tx,
                        &video_idr,
                    );
                    continue;
                }
                item = active_sub.rx.recv() => {
                    match item {
                        Some(f) => f,
                        None => {
                            let mut switched = false;
                            while let Ok((next_sub, next_ctrl)) = sub_switch_rx.try_recv() {
                                apply_sub_switch!(next_sub, next_ctrl);
                                switched = true;
                            }
                            if switched {
                                continue;
                            }
                            break;
                        }
                    }
                }
            };
            if video_stop.load(Ordering::Acquire) {
                break;
            }
            if video_paused_tx.load(Ordering::Acquire) {
                dropping = true;
                continue;
            }
            if !video_perms.has_cap(qlink_proto::capability::CAP_VIEW) {
                continue;
            }
            if filter_stale_codec_frame(
                ready.codec,
                video_negotiated_codec.load(Ordering::Acquire),
                video_codec_epoch.load(Ordering::Acquire),
                &mut last_codec_epoch,
                &mut dropping,
                &mut dropping_since,
                &video_idr,
            ) {
                continue;
            }
            let age = ready.encoded_at.elapsed();
            let age_limit = resolve_video_frame_age_limit(
                age_trial,
                ready.keyframe,
                dropping,
                age,
                video_sender.is_lan(),
                video_auto_flag.load(Ordering::Relaxed),
                || video_sender.frame_age_limit(),
            );
            if !ready.keyframe && age > age_limit {
                if !dropping {
                    dropping_since = Some(Instant::now());
                }
                dropping = true;
                qlink_media::metrics::emit_decision_trace(
                    qlink_media::metrics::ControllerSource::BacklogGate,
                    qlink_media::metrics::DecisionParam::FrameDropped,
                    0.0,
                    age.as_secs_f64() * 1000.0,
                    "stale_encode_queue_age_limit",
                    qlink_media::metrics::DecisionContext {
                        rtt_ms: video_sender.rtt_ms(),
                        queued_bytes: video_sender.queued_bytes(),
                        backlog_limit: video_sender.backlog_limit(),
                        ..Default::default()
                    },
                );
                if last_backlog_idr.elapsed() >= Duration::from_millis(350) {
                    last_backlog_idr = Instant::now();
                    video_idr.store(true, Ordering::Release);
                }
                continue;
            }
            // After a skipped frame, every delta frame references missing data: wait for the IDR.
            // CRITICAL ANTI-DEADLOCK WATCHDOG: Because NVENC uses `NV_ENC_INFINITE_GOPLENGTH`,
            // if an earlier IDR was suppressed by `IdrArbiter` cooldown or itself dropped, we MUST
            // keep re-asserting `video_idr` every 300ms until a keyframe arrives and clears `dropping`!
            if dropping && !ready.keyframe {
                let stuck_ms = dropping_since
                    .map_or(0, |t| t.elapsed().as_millis() as u64);
                let (stuck_gate, retry_cd) = if video_sender.is_lan() {
                    (80u64, Duration::from_millis(100))
                } else {
                    (180u64, Duration::from_millis(300))
                };
                if stuck_ms >= stuck_gate && last_backlog_idr.elapsed() >= retry_cd {
                    last_backlog_idr = Instant::now();
                    video_idr.store(true, Ordering::Release);
                }
                continue;
            }
            // Real-time per-frame delay-gradient bandwidth guard & queue-drain gate (non-LAN):
            // QUIC datagrams are not cwnd-gated like streams, so pushing 12-35 Mbps into a weak
            // Wi-Fi/5G uplink builds 1000ms+ AP/ONT FIFO queues before 200ms telemetry reacts.
            // Measure `rtt_q = host_rtt - base_rtt` on every frame and shed P-frames + step down
            // immediately whenever real queuing delay builds up (manual mode still recovers back
            // toward user_ceil once the queue drains!).
            let live_tx_route = video_sender.current_route();
            if live_tx_route != last_tx_route {
                let promoted_from_relay = last_tx_route.is_relay() && !live_tx_route.is_relay();
                last_tx_route = live_tx_route;
                tx_base_rtt_ms = 0.0;
                tx_base_rtt_at = Instant::now();
                tx_win_min_rtt_ms = f64::MAX;
                tx_win_start = Instant::now();
                tx_empty_high_rtt_since = None;
                high_q_since = None;
                // P1: When warm-start Relay hot-promotes to Direct P2P, immediately restore
                // the user's selected UHD/Original/4K manual bitrate instead of slowly ramping
                // from 4 Mbps over 30 seconds!
                if promoted_from_relay && !video_auto_flag.load(Ordering::Relaxed) {
                    let raw_tier = video_manual_tier.load(Ordering::Acquire);
                    let want_tier = if raw_tier > 0 {
                        route_manual_bitrate_cap(live_tx_route, raw_tier)
                    } else {
                        0
                    };
                    if want_tier > video_target_bitrate.load(Ordering::Relaxed) {
                        video_target_bitrate.store(want_tier, Ordering::Relaxed);
                        if let Ok(mut sqc) = net_sqc_tx.lock() {
                            sqc.sync_manual_bitrate(want_tier);
                        }
                        video_sender.set_rate_hints(
                            want_tier,
                            video_target_fps.load(Ordering::Relaxed),
                        );
                        tracing::info!(
                            bitrate_kbps = want_tier,
                            route = live_tx_route.label(),
                            "Restored full manual quality tier immediately after Relay -> Direct P2P promotion"
                        );
                    }
                }
                video_idr.store(true, Ordering::Release);
            }
            let tx_rtt_ms = video_sender.rtt_ms();
            if tx_rtt_ms.is_finite() && tx_rtt_ms > 0.0 {
                // True 10s windowed-minimum baseline (prevents permanent 0-FPS lockout when
                // roaming from 20ms Wi-Fi -> 240ms 5G/Relay, while still rejecting brief spikes!).
                tx_win_min_rtt_ms = tx_win_min_rtt_ms.min(tx_rtt_ms);
                if tx_base_rtt_ms <= 0.0 || tx_rtt_ms <= tx_base_rtt_ms {
                    tx_base_rtt_ms = tx_rtt_ms;
                    tx_base_rtt_at = Instant::now();
                    tx_empty_high_rtt_since = None;
                } else if tx_win_start.elapsed() >= Duration::from_secs(10) {
                    if tx_win_min_rtt_ms.is_finite() && tx_win_min_rtt_ms < 600.0 {
                        // Adopt sustained higher physical path RTT (e.g. Wi-Fi -> 5G handoff)
                        tx_base_rtt_ms = tx_win_min_rtt_ms.min(600.0);
                        tx_base_rtt_at = Instant::now();
                    }
                    tx_win_min_rtt_ms = tx_rtt_ms;
                    tx_win_start = Instant::now();
                } else if tx_base_rtt_at.elapsed() >= Duration::from_secs(10)
                    && tx_rtt_ms < (tx_base_rtt_ms + 35.0).min(600.0)
                {
                    tx_base_rtt_ms = tx_rtt_ms.min(600.0);
                    tx_base_rtt_at = Instant::now();
                }
                // Fast physical-RTT shift detector: if local QUIC send buffer is empty (0 queued)
                // yet RTT stays >= +120ms above old baseline for 800ms, the physical network changed!
                if video_sender.queued_bytes() == 0 && tx_rtt_ms - tx_base_rtt_ms >= 120.0 {
                    let s = *tx_empty_high_rtt_since.get_or_insert_with(Instant::now);
                    if s.elapsed() >= Duration::from_millis(800) {
                        tx_base_rtt_ms = tx_rtt_ms.min(600.0);
                        tx_base_rtt_at = Instant::now();
                        tx_empty_high_rtt_since = None;
                        high_q_since = None;
                        video_idr.store(true, Ordering::Release);
                    }
                } else {
                    tx_empty_high_rtt_since = None;
                }
            }
            let tx_rtt_q = if tx_base_rtt_ms > 0.0 && tx_rtt_ms.is_finite() {
                (tx_rtt_ms - tx_base_rtt_ms).max(0.0)
            } else {
                0.0
            };
            let is_wireless_lan = video_sender.is_wireless_lan();
            if !video_sender.is_lan() || is_wireless_lan {
                // Surgical delay-gradient guard (wired Gigabit LAN <2.5ms stays 100% uncapped;
                // shared/dorm Wi-Fi LAN & WAN/5G/Relay protect against bufferbloat & 100-1000ms spikes).
                let is_low_rtt_p2p = is_wireless_lan
                    || (!live_tx_route.is_relay()
                        && tx_base_rtt_ms > 0.0
                        && tx_base_rtt_ms <= 35.0);
                let high_q_thresh = if is_wireless_lan {
                    45.0
                } else if is_low_rtt_p2p {
                    85.0
                } else {
                    55.0
                };
                let high_q_hold = if is_wireless_lan {
                    Duration::from_millis(600)
                } else if is_low_rtt_p2p {
                    Duration::from_millis(1000)
                } else {
                    Duration::from_millis(600)
                };
                if tx_rtt_q >= high_q_thresh {
                    high_q_since.get_or_insert_with(Instant::now);
                } else if tx_rtt_q < 25.0 {
                    high_q_since = None;
                }
                let severe_queue = tx_rtt_q >= if is_wireless_lan {
                    95.0
                } else if is_low_rtt_p2p {
                    170.0
                } else {
                    140.0
                };
                let extreme_queue = tx_rtt_q >= if is_wireless_lan { 180.0 } else { 280.0 };
                let sustained_queue = high_q_since
                    .is_some_and(|t| t.elapsed() >= high_q_hold);
                if video_perms.is_controller() && (severe_queue || sustained_queue) {
                    let min_cd = if severe_queue {
                        Duration::from_millis(650)
                    } else {
                        Duration::from_millis(900)
                    };
                    if last_local_backoff.elapsed() >= min_cd {
                        last_local_backoff = Instant::now();
                        if let Ok(mut sqc) = net_sqc_tx.lock() {
                            let cur_br = video_target_bitrate.load(Ordering::Relaxed);
                            let _ = sqc.on_send_pressure(tx_rtt_ms, 0, Instant::now());
                            let scale_num = if extreme_queue {
                                78u32
                            } else if severe_queue {
                                84u32
                            } else {
                                88u32
                            };
                            let is_auto_tx = video_auto_flag.load(Ordering::Relaxed);
                            let want_tier = video_manual_tier.load(Ordering::Acquire);
                            let floor_kbps = if is_auto_tx {
                                if extreme_queue {
                                    qlink_media::governor::FLOOR_KBPS
                                } else {
                                    qlink_media::governor::auto_readability_floor_for(
                                        is_wireless_lan,
                                        !live_tx_route.is_relay(),
                                    )
                                }
                            } else if extreme_queue || live_tx_route.is_relay() {
                                2_000u32
                            } else if is_wireless_lan {
                                6_000u32
                            } else if want_tier >= 34_000 {
                                12_000u32
                            } else if want_tier >= 20_000 {
                                8_000u32
                            } else {
                                4_000u32
                            };
                            let target_cut = ((cur_br as u64 * scale_num as u64) / 100) as u32;
                            let bounded = target_cut.max(floor_kbps);
                            if bounded < cur_br {
                                sqc.sync_manual_bitrate(bounded);
                                video_target_bitrate.store(bounded, Ordering::Relaxed);
                                video_sender.set_rate_hints(
                                    bounded,
                                    video_target_fps.load(Ordering::Relaxed),
                                );
                                if !qlink_media::sqc::is_single_loop_cc_disabled() {
                                    let cc_wire = ((bounded as u64 * 135) / 100).clamp(bounded as u64, 150_000) as u32;
                                    video_sender.sync_single_loop_cc_budget(cc_wire);
                                }
                            }
                        }
                    }
                }
                // Non-deadlocking Queue-Drain Gate:
                // Never starve the link to 0 FPS (which freezes QUIC SRTT decay!). Under extreme
                // standing queue, throttle down to a clean survival cadence (~10fps keyframes/deltas
                // every 100ms) so queues drain rapidly while keeping ACKs & video alive!
                if extreme_queue {
                    if !ready.keyframe && last_backlog_idr.elapsed() < Duration::from_millis(120) {
                        if !dropping {
                            dropping_since = Some(Instant::now());
                        }
                        dropping = true;
                        continue;
                    }
                    if !ready.keyframe {
                        // Request one fresh keyframe every 350ms to clear `dropping` cleanly
                        if dropping && last_backlog_idr.elapsed() >= Duration::from_millis(350) {
                            last_backlog_idr = Instant::now();
                            video_idr.store(true, Ordering::Release);
                        }
                        if dropping {
                            continue;
                        }
                    }
                    last_backlog_idr = Instant::now();
                } else if severe_queue && !ready.keyframe && last_backlog_idr.elapsed() < Duration::from_millis(75) {
                    if !dropping {
                        dropping_since = Some(Instant::now());
                    }
                    dropping = true;
                    if dropping_since.is_some_and(|t| t.elapsed() >= Duration::from_millis(350))
                        && last_backlog_idr.elapsed() >= Duration::from_millis(350)
                    {
                        last_backlog_idr = Instant::now();
                        video_idr.store(true, Ordering::Release);
                    }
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
                    backlog_drop_streak = backlog_drop_streak.saturating_add(1);
                    let lan_fast_cd = if video_sender.is_lan()
                        && video_sender.queued_bytes() <= video_sender.backlog_limit() / 2
                    {
                        Duration::from_millis(100)
                    } else {
                        Duration::from_millis(350)
                    };
                    let (idr_allowed, fallback_cooldown) = idr_arbiter_tx
                        .lock()
                        .ok()
                        .map(|mut a| {
                            let cd = a.cooldown().max(lan_fast_cd);
                            let ok = a.request(qlink_media::idr::IdrReason::BacklogDrop, Instant::now());
                            (ok, cd)
                        })
                        .unwrap_or((false, lan_fast_cd));
                    // Respect route-aware IDR cooldown (100ms on drained LAN, >=350ms on WAN/Relay).
                    if idr_allowed || last_backlog_idr.elapsed() >= fallback_cooldown {
                        last_backlog_idr = Instant::now();
                        video_idr.store(true, Ordering::Release);
                    }
                    // M4: Route backlog streak pressure through `NetSqc` on BOTH non-LAN and
                    // congested wireless LAN (Controller only) so blasting 40M/60M into a 25M dorm
                    // Wi-Fi AP steps down smoothly instead of looping 6-12 FPS backlog drops!
                    let need_streak = if is_wireless_lan { 2 } else { 3 };
                    let backoff_cd = if is_wireless_lan {
                        Duration::from_millis(600)
                    } else {
                        Duration::from_millis(800)
                    };
                    if video_perms.is_controller()
                        && (!video_sender.is_lan() || is_wireless_lan)
                        && backlog_drop_streak >= need_streak
                        && last_local_backoff.elapsed() >= backoff_cd
                    {
                        last_local_backoff = Instant::now();
                        let streak = backlog_drop_streak;
                        backlog_drop_streak = 0;
                        if let Ok(mut sqc) = net_sqc_tx.lock() {
                            let cur_br = video_target_bitrate.load(Ordering::Relaxed);
                            let dec = sqc.on_send_pressure(video_sender.rtt_ms(), streak, Instant::now());
                            let wireless_cut = ((cur_br as u64 * 82) / 100).max(6_000) as u32;
                            let bounded = if is_wireless_lan {
                                wireless_cut.min(cur_br)
                            } else {
                                dec.video_bitrate_kbps.max((cur_br * 3 / 4).max(1_000))
                            };
                            if bounded < cur_br {
                                sqc.sync_manual_bitrate(bounded);
                                video_target_bitrate.store(bounded, Ordering::Relaxed);
                                video_sender.set_rate_hints(
                                    bounded,
                                    video_target_fps.load(Ordering::Relaxed),
                                );
                                if !qlink_media::sqc::is_single_loop_cc_disabled() {
                                    let cc_wire = ((bounded as u64 * 135) / 100).clamp(bounded as u64, 150_000) as u32;
                                    video_sender.sync_single_loop_cc_budget(cc_wire);
                                }
                            }
                        }
                    }
                }
                Ok(_) => {
                    if ready.encode_timestamp > 0 {
                        if wire_ts_ring.len() >= 128 {
                            wire_ts_ring.pop_front();
                        }
                        wire_ts_ring.push_back((frame_id, ready.encode_timestamp));
                    }
                    if meta.keyframe {
                        if let Ok(mut a) = idr_arbiter_tx.lock() {
                            a.on_idr_sent(tx_rtt_ms, Instant::now());
                        }
                    }
                    dropping = false;
                    dropping_since = None;
                    backlog_drop_streak = 0;
                    sent_frames += 1;
                    video_sent_frames_tx.store(sent_frames, Ordering::Relaxed);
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
            // Active video status reflects only what the encoder/pipeline
            // actually published, not a pending user request.
            let (rep_w, rep_h, rep_enc_name, rep_encoder_hw) =
                host_status_truth::active_video_receipt(
                    st_now.width, st_now.height, &st_now.encoder_name, st_now.encoder_hw,
                );
            let mut hs = qlink_proto::control::HostStatus {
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
                active_width: rep_w,
                active_height: rep_h,
                encoder_name: rep_enc_name,
                encoder_hw: rep_encoder_hw,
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
                session_locked: system_ops::is_workstation_locked(),
                supports_relay_rollback: true,
                ..Default::default()
            };
            populate_host_status_metadata(&mut hs, &ctrl.first_frame_diagnostic);
            hs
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
    let (mut last_session_locked, mut last_capture_blocked_reason) = {
        let st_now = stream_state_rx.borrow().clone();
        let initial_hs = build_host_status(&st_now, &producer_ctrl);
        let locked_now = initial_hs.session_locked;
        let blocked_now = initial_hs.capture_blocked_reason.clone();
        let _ = peer
            .send_control(qlink_proto::control::ControlMessage {
                seq: ctrl_seq,
                ts_ms: 0,
                payload: Some(ControlPayload::HostStatus(initial_hs)),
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
        (locked_now, blocked_now)
    };

    let mut last_input_diagnostic = input_injection_lease::DeliveryDiagnostic::Clear;
    let mut lock_poll_interval = tokio::time::interval(Duration::from_secs(1));
    lock_poll_interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    lock_poll_interval.tick().await;
    let mut fast_touch_rx = peer.take_fast_touch_rx();
    let unlock_in_progress = Arc::new(AtomicBool::new(false));
    let (host_status_msg_tx, mut host_status_msg_rx) = mpsc::unbounded_channel::<String>();
    let _ = host_status_msg_tx.send(if service_win::is_running_as_system() {
        "sys_service:1".to_string()
    } else {
        "sys_service:0".to_string()
    });
    let mut last_pushed_stream_dims: (u32, u32) = {
        let st = stream_state_rx.borrow();
        (st.width, st.height)
    };

    macro_rules! switch_session_tier {
        ($target_tier:expr, $reason_label:expr) => {{
            let target_tier: capture_registry::RenditionTier = $target_tier;
            if !tools_only && active_tier != target_tier {
                let cap_reg = capture_registry::CaptureRegistry::global();
                let is_ctrl_now = session_perms.is_controller();
                let (tier_fps, tier_br, tier_mw, tier_mh, tier_auto) = match target_tier {
                    capture_registry::RenditionTier::High => (
                        cfg.fps,
                        start_kbps,
                        cfg.max_width,
                        cfg.max_height,
                        cfg.auto_quality,
                    ),
                    capture_registry::RenditionTier::Low => (
                        cfg.fps.min(LOW_RENDITION_MAX_FPS),
                        start_kbps.min(LOW_RENDITION_MAX_BITRATE_KBPS),
                        cfg.max_width.min(LOW_RENDITION_MAX_W),
                        cfg.max_height.min(LOW_RENDITION_MAX_H),
                        true,
                    ),
                };
                if let Ok((new_sub, new_ctrl, should_spawn)) = cap_reg.subscribe_with_producer(
                    0,
                    target_tier,
                    VideoCodec::H264,
                    peer.session_id.clone(),
                    is_ctrl_now,
                    || {
                        capture_registry::VideoProducerControl::new(
                            tier_fps,
                            tier_br,
                            tier_mw,
                            tier_mh,
                            tier_auto,
                            cfg.prefer_hw,
                            VideoCodec::H264,
                        )
                    },
                ) {
                    // C3: Do NOT prematurely unsubscribe `prev_tier` before `video_tx_task` receives
                    // `(new_sub, producer_ctrl)`. Dropping the previous `active_sub` inside
                    // `video_tx_task` calls `unsubscribe_if_matches` with zero blackout race window!
                    let prev_tier = active_tier;
                    if prev_tier == capture_registry::RenditionTier::Low {
                        let _ = low_owner_guard.take();
                        was_low_owner = false;
                    }
                    active_tier = target_tier;
                    if target_tier == capture_registry::RenditionTier::Low {
                        let (guard, is_owner) = LowTierOwnerGuard::join(
                            LowTierOwnerRegistry::global(),
                            0,
                            peer.session_id.clone(),
                        );
                        let _ = low_owner_guard.replace(guard);
                        was_low_owner = is_owner;
                    }
                    producer_ctrl = new_ctrl.clone();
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
                    last_codec_reconfig_at = Some(Instant::now());

                    let owns_new_tier = is_tier_producer_owner(
                        target_tier,
                        is_ctrl_now,
                        cap_reg.subscriber_count(0, target_tier),
                        was_low_owner,
                    );
                    if owns_new_tier {
                        producer_ctrl
                            .peer_is_mobile
                            .store(peer_hello_is_mobile, Ordering::Release);
                        if !peer_hello_is_mobile {
                            producer_ctrl.thermal_fps_cap.store(0, Ordering::Release);
                        }
                        producer_ctrl
                            .peer_max_fps
                            .store(peer_hello_max_fps, Ordering::Release);
                        if peer_hello_max_w >= 640 && peer_hello_max_h >= 360 {
                            peer_max_w.store(peer_hello_max_w, Ordering::Release);
                            peer_max_h.store(peer_hello_max_h, Ordering::Release);
                        }
                        if target_tier == capture_registry::RenditionTier::High {
                            max_encode_w.store(cfg.max_width, Ordering::Release);
                            max_encode_h.store(cfg.max_height, Ordering::Release);
                            producer_ctrl.thermal_fps_cap.store(0, Ordering::Release);
                            producer_ctrl.headroom_fps_cap.store(0, Ordering::Release);
                            producer_ctrl.user_fps_epoch.fetch_add(1, Ordering::Release);
                            let want_fps = user_fps_ceiling
                                .load(Ordering::Relaxed)
                                .clamp(15, qlink_proto::quality::UNLIMITED_FPS);
                            target_fps.store(want_fps, Ordering::Relaxed);
                            if target_bitrate.load(Ordering::Relaxed) < start_kbps {
                                target_bitrate.store(start_kbps, Ordering::Relaxed);
                            }
                            peer_hw_cursor_passthrough
                                .store(peer_hello_hw_cursor, Ordering::Release);
                            #[cfg(windows)]
                            if !peer_hello_codecs.is_empty() {
                                let best = qlink_win_codec::codec::negotiate_best_codec(
                                    host_supported_hw_encoders(),
                                    &peer_hello_codecs,
                                );
                                let proto_c = match best {
                                    qlink_win_codec::codec::VideoCodecKind::Hevc => VideoCodec::H265,
                                    qlink_win_codec::codec::VideoCodecKind::Av1 => VideoCodec::Av1,
                                    qlink_win_codec::codec::VideoCodecKind::H264 => VideoCodec::H264,
                                };
                                cap_reg.update_rendition_codec(0, target_tier, proto_c);
                                let prev_c = negotiated_codec.swap(best.to_wire_u8(), Ordering::AcqRel);
                                if prev_c != best.to_wire_u8() {
                                    producer_ctrl.codec_epoch.fetch_add(1, Ordering::AcqRel);
                                }
                            }
                            video_sender_ctrl.set_rate_hints(
                                target_bitrate.load(Ordering::Relaxed),
                                want_fps,
                            );
                        }
                        force_reconfig_flag.store(true, Ordering::Release);
                    }
                    force_idr_flag.store(true, Ordering::Release);
                    let _ = sub_switch_tx.send((new_sub, producer_ctrl.clone()));
                    if should_spawn {
                        let reg_bg = cap_reg.clone();
                        let ctrl_bg = new_ctrl;
                        let cfg_bg = cfg.clone();
                        std::thread::spawn(move || {
                            #[cfg(windows)]
                            run_win_capture_encode_loop(
                                cfg_bg,
                                reg_bg,
                                0,
                                target_tier,
                                ctrl_bg,
                                worker_route_lan,
                                worker_route_metered,
                            );
                            #[cfg(not(windows))]
                            {
                                let _ = (cfg_bg, worker_route_lan, worker_route_metered);
                                reg_bg.force_release_producer(0, target_tier, &ctrl_bg);
                            }
                        });
                    }
                    tracing::info!(
                        session = %peer.session_id,
                        viewer = %peer.viewer_device_id,
                        from = ?prev_tier,
                        to = ?target_tier,
                        reason = $reason_label,
                        "Switched viewer rendition tier"
                    );
                }
            }
        }};
    }

    macro_rules! rebalance_tier_for_role {
        ($upd:expr) => {{
            let new_role = qlink_proto::control::SessionRole::try_from($upd.role)
                .unwrap_or(qlink_proto::control::SessionRole::Viewer);
            let cap_reg = capture_registry::CaptureRegistry::global();
            let high_subs = cap_reg.subscriber_count(0, capture_registry::RenditionTier::High);
            #[cfg(windows)]
            let high_codec_ok = match cap_reg.active_high_codec(0) {
                Some(VideoCodec::H265) => {
                    peer_hello_codecs.is_empty()
                        || peer_hello_codecs
                            .contains(&qlink_win_codec::codec::VideoCodecKind::Hevc)
                }
                Some(VideoCodec::Av1) => {
                    peer_hello_codecs.is_empty()
                        || peer_hello_codecs.contains(&qlink_win_codec::codec::VideoCodecKind::Av1)
                }
                _ => true,
            };
            #[cfg(not(windows))]
            let high_codec_ok = true;
            match decide_tier_transition_on_role_change(
                tools_only,
                active_tier,
                new_role,
                high_subs,
                high_codec_ok,
            ) {
                TierTransitionAction::PromoteLowToHigh => {
                    pending_handoff_demote_to_low = false;
                    switch_session_tier!(
                        capture_registry::RenditionTier::High,
                        "control_handoff_promote"
                    );
                }
                TierTransitionAction::DemoteHighToLow => {
                    pending_handoff_demote_to_low = false;
                    switch_session_tier!(
                        capture_registry::RenditionTier::Low,
                        "control_handoff_demote"
                    );
                }
                TierTransitionAction::Stay => {
                    if last_observed_role == qlink_proto::control::SessionRole::Controller
                        && new_role == qlink_proto::control::SessionRole::Viewer
                        && !$upd.controller_device_id.is_empty()
                        && active_tier == capture_registry::RenditionTier::High
                    {
                        pending_handoff_demote_to_low = true;
                    } else if new_role == qlink_proto::control::SessionRole::Controller {
                        pending_handoff_demote_to_low = false;
                    }
                }
            }
            last_observed_role = new_role;
        }};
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
                        if !session_perms.is_controller() {
                            session_perms.record_rejected();
                            continue;
                        }
                        if let Ok(rect) = active_monitor_rect.lock() {
                            if rect.2 > 0 && rect.3 > 0 {
                                input_worker.set_monitor(*rect);
                            }
                        }
                        input_worker.push_fast_mouse(seq, mx, my);
                    }
                    continue;
                }
                Some(fast_touch) = fast_touch_rx.recv() => {
                    if !session_perms.is_controller() {
                        session_perms.record_rejected();
                        continue;
                    }
                    if let Ok(rect) = active_monitor_rect.lock() {
                        if rect.2 > 0 && rect.3 > 0 {
                            input_worker.set_monitor(*rect);
                        }
                    }
                    input_worker.push_touch(fast_touch);
                    continue;
                }
                Some(fast_ev) = fast_input_rx.recv() => {
                    if !session_perms.is_controller() {
                        session_perms.record_rejected();
                        tracing::warn!(
                            viewer = %peer.viewer_device_id,
                            rejected_ops = session_perms.rejected_count(),
                            "Blocked Viewer fast-input injection at Host protocol layer (INP-16)"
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
                    }
                    continue;
                }
                Ok(()) = role_rx.changed() => {
                    let upd = role_rx.borrow_and_update().clone();
                    rebalance_tier_for_role!(upd);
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
                    // Refresh displays list off-reactor whenever stream resolution changes (e.g. VDD enter/exit)
                    // so HostStatus pushed to clients never carries stale virtual-display entries!
                    if (st_now.width, st_now.height) != last_pushed_stream_dims {
                        last_pushed_stream_dims = (st_now.width, st_now.height);
                        if let Ok(fresh_ds) = tokio::task::spawn_blocking(system_ops::enumerate_displays).await {
                            if let Ok(fresh_json) = serde_json::to_string(&fresh_ds) {
                                if let Ok(mut g) = cached_displays_json.lock() {
                                    *g = fresh_json;
                                }
                            }
                        }
                    }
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
                Some(custom_msg) = host_status_msg_rx.recv() => {
                    let st_now = stream_state_rx.borrow().clone();
                    let mut hs = build_host_status(&st_now, &producer_ctrl);
                    if custom_msg == "unlock_ok" {
                        hs.session_locked = false;
                        reload_capture_flag.store(true, Ordering::Release);
                        force_idr_flag.store(true, Ordering::Release);
                    }
                    hs.auth_message = custom_msg;
                    let _ = peer
                        .send_control(qlink_proto::control::ControlMessage {
                            seq: ctrl_seq,
                            ts_ms: 0,
                            payload: Some(ControlPayload::HostStatus(hs)),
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
                        Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => {
                            // Never stay stuck on a stale visible=false after broadcast lag.
                            resend_cursor_flag.store(true, Ordering::Release);
                        }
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
                _ = lock_poll_interval.tick() => {
                    if pending_handoff_demote_to_low
                        && !session_perms.is_controller()
                        && active_tier == capture_registry::RenditionTier::High
                        && capture_registry::CaptureRegistry::global()
                            .subscriber_count(0, capture_registry::RenditionTier::High)
                            > 1
                    {
                        pending_handoff_demote_to_low = false;
                        switch_session_tier!(
                            capture_registry::RenditionTier::Low,
                            "deferred_control_handoff_demote_tick"
                        );
                    }
                    let now_locked = system_ops::is_workstation_locked();
                    let cur_blocked = host_status_truth::active_capture_reason(
                        &current_desktop_blocked_reason(), &producer_ctrl.first_frame_diagnostic,
                    );
                    if now_locked != last_session_locked {
                        last_session_locked = now_locked;
                        if !now_locked {
                            set_desktop_blocked_reason("");
                        }
                        tracing::info!(
                            session_locked = now_locked,
                            "Host workstation lock-screen state transitioned; reloading capture desktop"
                        );
                        // Immediately trigger capture thread to rebind onto WinSta0\Winlogon (or back
                        // to WinSta0\Default) and send fresh IDR so lock screen appears in <300ms!
                        reload_capture_flag.store(true, Ordering::Release);
                        force_idr_flag.store(true, Ordering::Release);
                        if !now_locked {
                            // Unlock transition (Winlogon -> Default): two-stage verification at
                            // 300ms + 900ms so any zombie black-screen surface after DWM desktop
                            // teardown is caught and rebuilt immediately!
                            let rc_flag = reload_capture_flag.clone();
                            let idr_flag = force_idr_flag.clone();
                            let idr_bytes_ref = producer_ctrl.last_idr_bytes.clone();
                            tokio::spawn(async move {
                                tokio::time::sleep(Duration::from_millis(300)).await;
                                rc_flag.store(true, Ordering::Release);
                                idr_flag.store(true, Ordering::Release);
                                tokio::time::sleep(Duration::from_millis(600)).await;
                                let idr_sz = idr_bytes_ref.load(Ordering::Acquire);
                                if idr_sz == 0 || idr_sz <= 4_096 {
                                    tracing::warn!(
                                        idr_bytes = idr_sz,
                                        "Post-unlock 900ms stage-2 check detected tiny/missing IDR; forcing second capture reload"
                                    );
                                    rc_flag.store(true, Ordering::Release);
                                    idr_flag.store(true, Ordering::Release);
                                }
                            });
                        }
                        let st_now = stream_state_rx.borrow().clone();
                        let hs = build_host_status(&st_now, &producer_ctrl);
                        last_capture_blocked_reason = hs.capture_blocked_reason.clone();
                        let _ = peer
                            .send_control(qlink_proto::control::ControlMessage {
                                seq: ctrl_seq,
                                ts_ms: 0,
                                payload: Some(ControlPayload::HostStatus(hs)),
                            })
                            .await;
                        ctrl_seq = ctrl_seq.wrapping_add(1);
                    } else if cur_blocked != last_capture_blocked_reason {
                        last_capture_blocked_reason = cur_blocked;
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
                    }
                    // This is a separate post-authentication status event,
                    // not an override of any authorization or capture error.
                    // Emit only on ownership barrier transitions.
                    let input_diag = input_worker.delivery_diagnostic();
                    if let Some(message) = input_diag.transition_message(last_input_diagnostic) {
                        last_input_diagnostic = input_diag;
                        let st_now = stream_state_rx.borrow().clone();
                        let mut hs = build_host_status(&st_now, &producer_ctrl);
                        hs.auth_message = message.into();
                        let _ = peer.send_control(qlink_proto::control::ControlMessage {
                            seq: ctrl_seq, ts_ms: 0, payload: Some(ControlPayload::HostStatus(hs)),
                        }).await;
                        ctrl_seq = ctrl_seq.wrapping_add(1);
                    }
                    continue;
                }
            }
        };
        let Some(msg) = next_ctrl else { break };
        match msg.payload {
                    Some(ControlPayload::Hello(h)) => {
                        let v2 = true;
                        peer.set_sliding_rlnc_enabled(h.supports_sliding_rlnc_v1);
                        let cap_reg = capture_registry::CaptureRegistry::global();
                        peer_hello_is_mobile = matches!(
                            h.platform.to_ascii_lowercase().as_str(),
                            "android" | "ios"
                        );
                        peer_hello_max_fps = if h.max_fps >= 30 {
                            h.max_fps.clamp(30, 240)
                        } else {
                            0
                        };
                        if h.max_width >= 640 && h.max_height >= 360 {
                            peer_hello_max_w = h.max_width;
                            peer_hello_max_h = h.max_height;
                        }
                        peer_hello_hw_cursor = v2 && h.supports_hw_cursor_passthrough;
                        let is_low_owner_now = active_tier == capture_registry::RenditionTier::Low
                            && LowTierOwnerRegistry::global().is_owner(0, &peer.session_id);
                        let can_mutate_producer = is_tier_producer_owner(
                            active_tier,
                            session_perms.is_controller(),
                            cap_reg.subscriber_count(0, active_tier),
                            is_low_owner_now,
                        );
                        let prev_v2 = peer_protocol_v2.load(Ordering::Acquire);
                        let cap_444 = v2 && h.hevc_444_decode;
                        peer_hevc_444_cap.store(cap_444, Ordering::Release);
                        let want_444 = cap_444 && user_allow_444.load(Ordering::Relaxed);
                        let prev_444 = peer_hevc_444_decode.load(Ordering::Acquire);
                        if can_mutate_producer {
                            let is_mobile = peer_hello_is_mobile;
                            producer_ctrl.peer_is_mobile.store(is_mobile, Ordering::Release);
                            if !is_mobile {
                                producer_ctrl.thermal_fps_cap.store(0, Ordering::Release);
                            }
                            let next_peer_fps = peer_hello_max_fps;
                            let prev_peer_fps = producer_ctrl
                                .peer_max_fps
                                .swap(next_peer_fps, Ordering::AcqRel);
                            if prev_peer_fps != next_peer_fps {
                                force_reconfig_flag.store(true, Ordering::Release);
                            }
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
                        let is_cellular_now = h.cellular_network;
                        peer_is_cellular.store(is_cellular_now, Ordering::Release);
                        if is_cellular_now && !peer.current_route().is_lan() {
                            peer.set_dynamic_fec_floor(0.06);
                            tracing::info!("Viewer reported active 4G/5G cellular link: enabled real cellular FEC/jitter profile");
                        }
                        // shortcut: mousiki v0.2.1 pure-Rust Opus has 8.3 dB metallic speech distortion;
                        // force 36.3 dB stateful Stereo ADPCM over +8 STREAM_AUDIO_V2 until official C libopus is bundled.
                        let use_opus = false && h.supports_opus_audio;
                        peer_supports_opus.store(use_opus, Ordering::Release);
                        if !tools_only && cfg.audio_enabled {
                            audio_registry::AudioRegistry::global().update_codec(
                                &peer.session_id,
                                if use_opus {
                                    audio_registry::AudioCodecChoice::Opus
                                } else {
                                    audio_registry::AudioCodecChoice::Adpcm
                                },
                            );
                        }
                        // Always emit initial CursorShape on Hello so Windows, macOS, iOS & Android
                        // receive the active pointer state immediately after connect/reconnect.
                        resend_cursor_flag.store(true, Ordering::Release);
                        let req_role = qlink_proto::control::SessionRole::try_from(h.requested_role)
                            .unwrap_or(qlink_proto::control::SessionRole::Unspecified);
                        if let Some(role_upd) = session_hub::HostSessionHub::global()
                            .apply_hello_metadata(&peer.session_id, &h.sender_name, req_role)
                        {
                            rebalance_tier_for_role!(role_upd);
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
                            peer_hello_codecs = viewer_codecs.clone();
                            let viewer_supports_hevc = viewer_codecs
                                .contains(&qlink_win_codec::codec::VideoCodecKind::Hevc);
                            let is_low_owner_now = active_tier == capture_registry::RenditionTier::Low
                                && LowTierOwnerRegistry::global().is_owner(0, &peer.session_id);
                            let can_mutate_now = is_tier_producer_owner(
                                active_tier,
                                live_role == qlink_proto::control::SessionRole::Controller,
                                cap_reg.subscriber_count(0, active_tier),
                                is_low_owner_now,
                            );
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
                                cap_reg.update_rendition_codec(0, active_tier, proto_c);
                                let prev = negotiated_codec.swap(best.to_wire_u8(), Ordering::AcqRel);
                                if prev != best.to_wire_u8() {
                                    producer_ctrl.codec_epoch.fetch_add(1, Ordering::AcqRel);
                                    last_codec_reconfig_at = Some(Instant::now());
                                    force_reconfig_flag.store(true, Ordering::Release);
                                    force_idr_flag.store(true, Ordering::Release);
                                } else if prev_v2 != v2 || prev_444 != want_444 {
                                    force_reconfig_flag.store(true, Ordering::Release);
                                }
                                best.label()
                            } else {
                                // Non-controller Viewer joining a live High HEVC/AV1 stream without HEVC
                                // support seamlessly shifts to Low(H.264) without degrading Controller!
                                let high_is_hevc = matches!(
                                    cap_reg.active_high_codec(0),
                                    Some(VideoCodec::H265 | VideoCodec::Av1)
                                );
                                if !tools_only
                                    && active_tier == capture_registry::RenditionTier::High
                                    && high_is_hevc
                                    && !viewer_supports_hevc
                                {
                                    switch_session_tier!(
                                        capture_registry::RenditionTier::Low,
                                        "hevc_unsupported_fallback"
                                    );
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
                                // Unspecified permits quality/bitrate viewer hints (CAP_VIEW) and
                                // remote Ctrl+Alt+Del ("sys:cad", strictly gated by CAP_CTRL_ALT_DEL);
                                // all other unmapped action IDs remain default-denied.
                                let trimmed = cmd.arg.trim();
                                cmd.action == HostActionKind::Unspecified as i32
                                    && if trimmed.eq_ignore_ascii_case("sys:cad") {
                                        session_perms.is_controller()
                                            && session_perms.check_cap(
                                                qlink_proto::capability::CAP_CTRL_ALT_DEL,
                                                None,
                                                "ctrl_alt_del_capability_denied",
                                            )
                                    } else if trimmed.starts_with("window:toggle_fullscreen:") {
                                        session_perms.is_controller()
                                            && session_perms.check_cap(
                                                qlink_proto::capability::CAP_CONTROL,
                                                None,
                                                "window_fullscreen_input_denied",
                                            )
                                    } else {
                                        (cmd.arg.starts_with("quality:")
                                            || trimmed.eq_ignore_ascii_case("video:pause")
                                            || trimmed.eq_ignore_ascii_case("video:resume")
                                            || trimmed.parse::<u32>().is_ok())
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
                                let _ = mute_tx.send(MuteCmd::SetMute(cmd.enabled));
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
                                let low_trimmed = trimmed.to_ascii_lowercase();
                                let restore_req = if low_trimmed == "restore"
                                    || low_trimmed == "follow"
                                    || low_trimmed == "sr:off"
                                {
                                    Some(target_display.load(Ordering::Relaxed))
                                } else if let Some((idx_s, rest)) = trimmed.split_once(':') {
                                    let rest_l = rest.trim().to_ascii_lowercase();
                                    if rest_l == "restore" || rest_l == "follow" || rest_l == "off" {
                                        idx_s.trim().parse::<u32>().ok()
                                    } else {
                                        None
                                    }
                                } else {
                                    None
                                };
                                // Explicit pure-VRAM GPU Spatial Super-Resolution commands (`sr:2k` / `sr:4k` / `sr:WxH`):
                                // Zero 6s black screen, zero 60Hz VDD downgrade, zero Windows chime, <15ms ON/OFF!
                                let explicit_sr_dims: Option<(u32, u32)> = if low_trimmed == "sr:2k" {
                                    Some((2560, 1440))
                                } else if low_trimmed == "sr:4k" {
                                    Some((3840, 2160))
                                } else if let Some(rest) = low_trimmed.strip_prefix("sr:") {
                                    rest.split_once('x').and_then(|(ws, hs)| {
                                        let w = ws.trim().parse::<u32>().ok()?;
                                        let h = hs.trim().parse::<u32>().ok()?;
                                        Some((w, h))
                                    })
                                } else {
                                    None
                                };
                                let applied_res = if let Some(idx) = restore_req {
                                    // Instantly disable GPU Super-Resolution AND cleanly exit any Solo VDD
                                    // back to the native physical display ("先亮物理屏再拔虚拟屏", zero DPI mutation),
                                    // polling until Windows PnP/DWM finishes removing the virtual monitor!
                                    let had_sr = producer_ctrl.super_res_target.swap(0, Ordering::AcqRel) != 0;
                                    let mgr = qlink_vdd::VirtualDisplayManager::global();
                                    let had_vdd_hint = mgr.is_solo_mode_active()
                                        || !mgr.status_snapshot().active_monitor_uids.is_empty();
                                    let saved_phys_modes = mgr.saved_physical_modes();
                                    let restore_status_tx = host_status_msg_tx.clone();
                                    if had_vdd_hint {
                                        let _ = restore_status_tx.send("sr_progress:restoring".into());
                                    }
                                    tokio::task::spawn_blocking(move || {
                                        let had_vdd = had_vdd_hint
                                            || system_ops::enumerate_displays().iter().any(|d| d.is_virtual);
                                        if had_vdd && !had_vdd_hint {
                                            let _ = restore_status_tx.send("sr_progress:restoring".into());
                                        }
                                        if had_vdd {
                                            let _ = qlink_vdd::VirtualDisplayManager::global().destroy_virtual_display("all");
                                            // Poll up to 4.5s until ALL virtual displays are gone AND
                                            // physical display enumeration is stable for 2 consecutive ticks
                                            // (prevents racing Explorer taskbar/DPI recalculation!).
                                            let mut stable_ticks = 0u32;
                                            for _attempt in 0..22u32 {
                                                std::thread::sleep(Duration::from_millis(200));
                                                let ds = system_ops::enumerate_displays();
                                                let any_virt = ds.iter().any(|d| d.is_virtual);
                                                let any_phys = ds.iter().any(|d| !d.is_virtual && d.width >= 640);
                                                if !any_virt && any_phys {
                                                    stable_ticks += 1;
                                                    if stable_ticks >= 2 {
                                                        break;
                                                    }
                                                } else {
                                                    stable_ticks = 0;
                                                }
                                            }
                                        }
                                        let displays_now = system_ops::enumerate_displays();
                                        let restore_idx = displays_now
                                            .iter()
                                            .find(|d| d.index == idx && !d.is_virtual)
                                            .or_else(|| displays_now.iter().find(|d| !d.is_virtual && d.is_primary))
                                            .or_else(|| displays_now.iter().find(|d| !d.is_virtual))
                                            .map(|d| d.index)
                                            .unwrap_or(0);
                                        if had_sr && !had_vdd {
                                            // Fast path: disabling GPU Spatial SR needs zero OS display mode reset!
                                            let cur = displays_now
                                                .iter()
                                                .find(|d| d.index == restore_idx)
                                                .map(|d| (d.width, d.height))
                                                .unwrap_or((1920, 1080));
                                            return Ok((restore_idx, cur.0, cur.1, displays_now, true));
                                        }
                                        // Only invoke ChangeDisplaySettingsExW if physical display is NOT
                                        // already at its saved pre-VDD resolution/Hz — avoids double modeset
                                        // slamming Shell_TrayWnd and clipping the Windows taskbar in half!
                                        let phys_cur = displays_now
                                            .iter()
                                            .find(|d| d.index == restore_idx && !d.is_virtual);
                                        let target_saved = phys_cur.and_then(|phys| {
                                            saved_phys_modes
                                                .iter()
                                                .find(|(uid, _, _, _)| uid == &phys.monitor_uid)
                                                .or_else(|| saved_phys_modes.first())
                                                .cloned()
                                        });
                                        let already_matched = match (phys_cur, target_saved.as_ref()) {
                                            (Some(p), Some((_, sw, sh, shz))) => {
                                                p.width == *sw
                                                    && p.height == *sh
                                                    && (*shz <= 60 || p.refresh_hz >= shz.saturating_sub(5))
                                            }
                                            _ => false,
                                        };
                                        let mut res = if had_vdd && already_matched {
                                            let cur = phys_cur.map(|d| (d.width, d.height)).unwrap_or((1920, 1080));
                                            Ok(cur)
                                        } else {
                                            system_ops::restore_display_resolution(restore_idx)
                                                .or_else(|_| {
                                                    let cur = displays_now
                                                        .iter()
                                                        .find(|d| d.index == restore_idx)
                                                        .map(|d| (d.width, d.height))
                                                        .unwrap_or((1920, 1080));
                                                    Ok(cur)
                                                })
                                        };
                                        if had_vdd && !already_matched {
                                            let after_ds = system_ops::enumerate_displays();
                                            if let Some(phys) = after_ds.iter().find(|d| d.index == restore_idx && !d.is_virtual) {
                                                if let Some((_, sw, sh, shz)) = target_saved {
                                                    let want_hz = shz.max(60);
                                                    if phys.width != sw || phys.height != sh || (want_hz > 60 && phys.refresh_hz < want_hz.saturating_sub(5)) {
                                                        if let Ok((aw, ah)) = system_ops::apply_display_resolution_with_hz(restore_idx, sw, sh, Some(want_hz)) {
                                                            res = Ok((aw, ah));
                                                            std::thread::sleep(Duration::from_millis(250));
                                                        }
                                                    }
                                                }
                                            }
                                        }
                                        #[cfg(windows)]
                                        if had_vdd {
                                            unsafe {
                                                use windows::Win32::UI::WindowsAndMessaging::{
                                                    SystemParametersInfoW, SPIF_SENDCHANGE, SPI_SETWORKAREA,
                                                };
                                                let _ = SystemParametersInfoW(SPI_SETWORKAREA, 0, None, SPIF_SENDCHANGE);
                                            }
                                        }
                                        res.map(|(w, h)| (restore_idx, w, h, system_ops::enumerate_displays(), had_sr && !had_vdd))
                                    })
                                    .await
                                    .ok()
                                } else if let Some((req_w, req_h)) = explicit_sr_dims {
                                    let sr_slot = producer_ctrl.super_res_target.clone();
                                    let sr_status_tx = host_status_msg_tx.clone();
                                    let (w, h) = (req_w.clamp(1280, 3840), req_h.clamp(720, 2160));
                                    tokio::task::spawn_blocking(move || {
                                        // Explicit `sr:2k` / `sr:4k` ALWAYS engages true Solo Virtual Display
                                        // (`scale_pct = 100`, dedicated WGC virtual screen, zero physical DPI
                                        // scaling), matching 4K and 4K->2K transitions identically even on a
                                        // native 2560x1440 physical monitor!
                                        activate_solo_vdd_super_res(w, h, &sr_slot, &sr_status_tx)
                                    })
                                    .await
                                    .ok()
                                } else {
                                    match system_ops::parse_resolution_arg(&trimmed) {
                                        Ok((idx, w, h)) => {
                                            let sr_slot = producer_ctrl.super_res_target.clone();
                                            let sr_status_tx = host_status_msg_tx.clone();
                                            tokio::task::spawn_blocking(move || {
                                                let mgr = qlink_vdd::VirtualDisplayManager::global();
                                                let in_solo_vdd = mgr.is_solo_mode_active()
                                                    || !mgr.status_snapshot().active_monitor_uids.is_empty();
                                                if in_solo_vdd && w <= 2560 && h <= 1440 {
                                                    sr_slot.store(0, Ordering::Release);
                                                    let _ = mgr.destroy_virtual_display("all");
                                                    std::thread::sleep(Duration::from_millis(250));
                                                    let displays_now = system_ops::enumerate_displays();
                                                    let phys_idx = displays_now
                                                        .iter()
                                                        .find(|d| !d.is_virtual && d.is_primary)
                                                        .or_else(|| displays_now.iter().find(|d| !d.is_virtual))
                                                        .map(|d| d.index)
                                                        .unwrap_or(0);
                                                    match system_ops::apply_display_resolution(phys_idx, w, h) {
                                                        Ok((aw, ah)) => {
                                                            return Ok((phys_idx, aw, ah, system_ops::enumerate_displays(), false));
                                                        }
                                                        Err(e) if e.to_string().contains("display_exceeds_edid") => {
                                                            return activate_solo_vdd_super_res(w, h, &sr_slot, &sr_status_tx);
                                                        }
                                                        Err(_) => {
                                                            let (aw, ah) = system_ops::restore_display_resolution(phys_idx).unwrap_or((w, h));
                                                            return Ok((phys_idx, aw, ah, system_ops::enumerate_displays(), false));
                                                        }
                                                    }
                                                }
                                                let had_sr_before = sr_slot.load(Ordering::Acquire) != 0;
                                                match system_ops::apply_display_resolution(idx, w, h) {
                                                    Ok((aw, ah)) => {
                                                        sr_slot.store(0, Ordering::Release);
                                                        Ok((idx, aw, ah, system_ops::enumerate_displays(), had_sr_before))
                                                    }
                                                    Err(e) if e.to_string().contains("display_exceeds_edid") => {
                                                        activate_solo_vdd_super_res(w, h, &sr_slot, &sr_status_tx)
                                                    }
                                                    Err(e) => Err(e),
                                                }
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
                                // Drain any stale buffered `sr_progress:creating/switching` messages queued
                                // while `spawn_blocking` ran so they NEVER arrive AFTER `encoding`/`ready`
                                // and overwrite the mobile client's confirmed Super-Res state!
                                while host_status_msg_rx.try_recv().is_ok() {}
                                if let Some(Ok((idx, aw, ah, fresh_displays, sr_toggled))) = applied_res {
                                    tracing::info!(display = idx, width = aw, height = ah, sr_toggled, "Applied display resolution cleanly");
                                    target_display.store(idx, Ordering::Relaxed);
                                    // Unconditionally clear transient FPS throttles (4K headroom cap, Governor
                                    // FPS step-down, SQC cap) whenever entering or exiting Super-Res / changing
                                    // resolution so FPS NEVER stays stuck at 15/30/45/60Hz!
                                    let restored_fps = user_fps_ceiling.load(Ordering::Relaxed);
                                    target_fps.store(restored_fps, Ordering::Relaxed);
                                    producer_ctrl.headroom_fps_cap.store(0, Ordering::Release);
                                    producer_ctrl.user_fps_epoch.fetch_add(1, Ordering::Release);
                                    peer.on_manual_fps_reset();
                                    video_sender_ctrl.set_rate_hints(
                                        target_bitrate.load(Ordering::Relaxed),
                                        restored_fps,
                                    );
                                    if sr_toggled {
                                        producer_ctrl.force_reconfig.store(true, Ordering::Release);
                                    } else {
                                        reload_capture_flag.store(true, Ordering::Release);
                                        producer_ctrl.force_reconfig.store(true, Ordering::Release);
                                    }
                                    force_idr_flag.store(true, Ordering::Release);
                                    let fresh_json = serde_json::to_string(&fresh_displays)
                                        .unwrap_or_else(|_| "[]".into());
                                    if let Ok(mut g) = cached_displays_json.lock() {
                                        *g = fresh_json;
                                    }
                                    let st_now = stream_state_rx.borrow().clone();
                                    let mut hs = build_host_status(&st_now, &producer_ctrl);
                                    // The display mode succeeded; the capture/encoder may still be
                                    // rebuilding. Never overwrite the real stream receipt or declare
                                    // Super-Res ready based solely on display topology/request flags.
                                    hs.auth_message = host_status_truth::resolution_confirmation_status(
                                        st_now.width, st_now.height, &st_now.encoder_name,
                                        aw, ah, restore_req.is_some(),
                                    ).into();
                                    let _ = peer
                                        .send_control(qlink_proto::control::ControlMessage {
                                            seq: ctrl_seq,
                                            ts_ms: 0,
                                            payload: Some(ControlPayload::HostStatus(hs)),
                                        })
                                        .await;
                                    ctrl_seq = ctrl_seq.wrapping_add(1);
                                } else if let Some(Err(e)) = applied_res {
                                    tracing::warn!(error = %e, arg = %cmd.arg, "SetResolution failed");
                                    let st_now = stream_state_rx.borrow().clone();
                                    let mut hs = build_host_status(&st_now, &producer_ctrl);
                                    hs.auth_message = format!("resolution_error:{e}");
                                    let _ = peer
                                        .send_control(qlink_proto::control::ControlMessage {
                                            seq: ctrl_seq,
                                            ts_ms: 0,
                                            payload: Some(ControlPayload::HostStatus(hs)),
                                        })
                                        .await;
                                    ctrl_seq = ctrl_seq.wrapping_add(1);
                                }
                            }
                            HostActionKind::LaunchApp => {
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
                                        // Solo Virtual Display (Hardware Privacy) requires CAP_PRIVACY
                                        // in addition to CAP_DISPLAY_SETTINGS.
                                        if req.mode == qlink_vdd::VirtualDisplayMode::Solo
                                            && !session_perms.check_cap(
                                                qlink_proto::capability::CAP_PRIVACY,
                                                None,
                                                "vdd_solo_privacy_denied",
                                            )
                                        {
                                            tracing::warn!(
                                                "Solo Virtual Display downgraded to Extend (CAP_PRIVACY not granted)"
                                            );
                                            req.mode = qlink_vdd::VirtualDisplayMode::Extend;
                                        }
                                        // Inherit Host physical primary monitor's high refresh rate when
                                        // client requested `refresh_hz == 0` (mobile Super Display default).
                                        let host_phys_hz = system_ops::primary_physical_refresh_hz();
                                        req.resolve_refresh_hz(host_phys_hz);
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
                                            // Ensure Windows applies requested exact mode + inherited high refresh rate!
                                            let _ = system_ops::apply_display_resolution_with_hz(
                                                new_idx,
                                                outcome.display.width,
                                                outcome.display.height,
                                                Some(outcome.display.refresh_hz),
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
                                            && !session_perms.check_cap(
                                                qlink_proto::capability::CAP_PRIVACY,
                                                None,
                                                "vdd_solo_privacy_denied",
                                            )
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
                            HostActionKind::UnlockSession => {
                                struct ZeroizeOnDrop(String);
                                impl Drop for ZeroizeOnDrop {
                                    fn drop(&mut self) {
                                        system_ops::zeroize_string(&mut self.0);
                                    }
                                }
                                let pwd = ZeroizeOnDrop(cmd.arg);
                                if !session_perms.check_cap(
                                    qlink_proto::capability::CAP_CONTROL,
                                    None,
                                    "unlock_session_input_denied",
                                ) {
                                    continue;
                                }
                                if pwd.0.is_empty() {
                                    tracing::warn!("Ignored UnlockSession with empty credential");
                                    continue;
                                }
                                if !system_ops::is_workstation_locked() {
                                    tracing::warn!("Ignored UnlockSession: workstation is not locked");
                                    qlink_media::diagnostics::dev_telemetry().emit(
                                        "WARN",
                                        "CONNECTED",
                                        "security.unlock",
                                        "unlock_ignored_not_locked",
                                        "ignored",
                                        0,
                                        "",
                                        &peer.session_id,
                                        "{}",
                                    );
                                    let _ = host_status_msg_tx.send("unlock_ok".to_string());
                                    continue;
                                }
                                if unlock_in_progress
                                    .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
                                    .is_err()
                                {
                                    tracing::info!("Skipped overlapping UnlockSession while another unlock is in progress");
                                    continue;
                                }
                                let flag = unlock_in_progress.clone();
                                let unlock_status_tx = host_status_msg_tx.clone();
                                // Spawn a dedicated clean OS thread (never a reused `spawn_blocking`
                                // thread that may carry COM STA/hidden windows causing ERROR_BUSY 170).
                                if let Err(e) = std::thread::Builder::new()
                                    .name("qlink-unlock-winlogon".into())
                                    .spawn(move || {
                                        let mut pwd = pwd;
                                        let raw_pwd = std::mem::take(&mut pwd.0);
                                        let res = system_ops::unlock_workstation_session(raw_pwd);
                                        flag.store(false, Ordering::Release);
                                        if let Err(err) = res {
                                            tracing::warn!(error = %err, "UnlockSession failed");
                                            let _ = unlock_status_tx.send(format!("unlock_failed:{err}"));
                                        } else {
                                            tracing::info!("UnlockSession verified workstation unlocked");
                                            let _ = unlock_status_tx.send("unlock_ok".to_string());
                                        }
                                    })
                                {
                                    unlock_in_progress.store(false, Ordering::Release);
                                    tracing::warn!(error = %e, "Failed to spawn dedicated unlock thread");
                                    let _ = host_status_msg_tx.send(format!("unlock_failed:spawn_thread:{e}"));
                                }
                            }
                            HostActionKind::UpdateHost => {
                                let force = cmd.arg.trim().eq_ignore_ascii_case("force");
                                tracing::info!(force, "Received remote UpdateHost request from controller");
                                remote_update::spawn_remote_update(host_status_msg_tx.clone(), force);
                            }
                            HostActionKind::Unspecified => {
                                let trimmed_u = cmd.arg.trim();
                                if trimmed_u.eq_ignore_ascii_case("video:pause") {
                                    video_paused.store(true, Ordering::Release);
                                    tracing::info!("Viewer entered background: paused outbound video streaming (zero data burn)");
                                    continue;
                                }
                                if trimmed_u.eq_ignore_ascii_case("video:resume") {
                                    video_paused.store(false, Ordering::Release);
                                    force_idr_flag.store(true, Ordering::Release);
                                    tracing::info!("Viewer returned to foreground: resumed video streaming + triggered IDR");
                                    continue;
                                }
                                if let Some((nx, ny)) = system_ops::parse_fullscreen_window_arg(trimmed_u) {
                                    let mon = active_monitor_rect
                                        .lock()
                                        .ok()
                                        .map(|g| *g)
                                        .filter(|r| r.2 > 0 && r.3 > 0);
                                    let ok = system_ops::toggle_window_fullscreen_at(nx, ny, mon);
                                    tracing::info!(nx, ny, ok, "Executed native Win32 window fullscreen/maximize toggle");
                                    continue;
                                }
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
                                        if is_auto {
                                            producer_ctrl.manual_tier_kbps.store(0, Ordering::Release);
                                        }
                                        if is_auto && !prev_auto {
                                            switched_to_auto = true;
                                            let live_route_now = peer.current_route();
                                            let route_init = if live_route_now.is_lan() {
                                                tuning_profile.lan_startup_bitrate_kbps(
                                                    max_encode_w.load(Ordering::Acquire).min(3840),
                                                    max_encode_h.load(Ordering::Acquire).min(2160),
                                                )
                                            } else if live_route_now.is_relay() {
                                                // Strict <=1 Mbps bootstrap relay ceiling while awaiting P2P promotion!
                                                1_000
                                            } else {
                                                8_000
                                            };
                                            if let Ok(mut sqc) = net_sqc.lock() {
                                                sqc.sync_manual_bitrate(route_init);
                                            }
                                            base_bitrate_kbps.store(route_init, Ordering::Relaxed);
                                            user_bitrate_ceiling.store(qlink_proto::quality::MAX_BITRATE_KBPS, Ordering::Relaxed);
                                            target_bitrate.store(route_init, Ordering::Relaxed);
                                            peer.on_manual_bitrate_change(route_init);
                                        }
                                    }
                                    if let Some(f) = delta.fps {
                                        let prev_user = user_fps_ceiling.swap(f, Ordering::Relaxed);
                                        let prev_target = target_fps.swap(f, Ordering::Relaxed);
                                        if f != prev_user || f != prev_target {
                                            producer_ctrl.user_fps_epoch.fetch_add(1, Ordering::Release);
                                            producer_ctrl.headroom_fps_cap.store(0, Ordering::Release);
                                            force_reconfig_flag.store(true, Ordering::Release);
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
                                        // VID-08 + R13: toggle HEVC 4:4:4 dynamically while preserving dual-end HW gate
                                        let eff_444 =
                                            want_c444 && peer_hevc_444_cap.load(Ordering::Acquire);
                                        peer_hevc_444_decode.store(eff_444, Ordering::Release);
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
                                        .clamp(1000, qlink_proto::quality::MAX_BITRATE_KBPS);
                                        let live_route_cmd = peer.current_route();
                                        let route_safe_effective =
                                            route_manual_bitrate_cap(live_route_cmd, effective);
                                        user_bitrate_ceiling.store(route_safe_effective, Ordering::Relaxed);
                                        if !is_auto {
                                            // Keep requested tier (`effective`) in `manual_tier_kbps` so
                                            // GPU tier upscaling (2K/4K) matches the user's selected tier.
                                            producer_ctrl
                                                .manual_tier_kbps
                                                .store(effective, Ordering::Release);
                                        }
                                        let is_startup_sync =
                                            peer.session_elapsed() < Duration::from_secs(3);
                                        if !is_auto || !prev_auto || chroma_changed {
                                            manual_congestion_ceil = None;
                                            let next_target = if live_route_cmd.is_lan() {
                                                route_safe_effective
                                            } else if live_route_cmd.is_relay() {
                                                route_safe_effective.min(12_000)
                                            } else if peer.path.hotspot_link {
                                                route_safe_effective.min(24_000)
                                            } else {
                                                // Honor full selected manual quality tier on Direct IPv6/P2P
                                                // instead of silently capping 40M/60M down to 24M!
                                                route_safe_effective
                                            };
                                            target_bitrate.store(next_target, Ordering::Relaxed);
                                            if !is_startup_sync {
                                                peer.on_manual_bitrate_change(next_target);
                                                if let Ok(mut sqc) = net_sqc.lock() {
                                                    sqc.sync_manual_bitrate(next_target);
                                                }
                                            }
                                        } else if live_route_cmd.is_lan() {
                                            target_bitrate.fetch_max(route_safe_effective, Ordering::Relaxed);
                                            if let Ok(mut sqc) = net_sqc.lock() {
                                                sqc.sync_manual_bitrate(target_bitrate.load(Ordering::Relaxed));
                                            }
                                        } else if !is_startup_sync && !prev_auto {
                                            let br_sync = target_bitrate.load(Ordering::Relaxed);
                                            peer.on_manual_bitrate_change(br_sync);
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
                                        video_sender_ctrl.flush_pacer_stale();
                                        force_reconfig_flag.store(true, Ordering::Release);
                                        if stream_params_changed || br_now < prev_br {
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
                                } else if cmd.arg.trim().eq_ignore_ascii_case("assist:on") {
                                    peer.set_bgp_assist_opt_in(true);
                                    tracing::info!(viewer = %peer.viewer_device_id, "Hot-enabled 0x06 BGP Assist side-channel");
                                } else if cmd.arg.trim().eq_ignore_ascii_case("assist:off") {
                                    peer.set_bgp_assist_opt_in(false);
                                    tracing::info!(viewer = %peer.viewer_device_id, "Hot-disabled 0x06 BGP Assist side-channel");
                                } else if cmd.arg.trim().eq_ignore_ascii_case("sys:cad") {
                                    let invoked = system_ops::send_ctrl_alt_del();
                                    tracing::info!(invoked, "Processed remote Ctrl+Alt+Del (SendSAS) request");
                                } else if let Ok(br) = cmd.arg.trim().parse::<u32>() {
                                    let clamped = br.clamp(1000, qlink_proto::quality::MAX_BITRATE_KBPS);
                                    auto_quality_flag.store(false, Ordering::Relaxed);
                                    base_bitrate_kbps.store(clamped, Ordering::Relaxed);
                                    user_bitrate_ceiling.store(clamped, Ordering::Relaxed);
                                    target_bitrate.store(clamped, Ordering::Relaxed);
                                    peer.on_manual_bitrate_change(clamped);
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
                        let mut st_now = stream_state_rx.borrow().clone();
                        st_now.fps = effective_fps_with_headroom(
                            target_fps.load(Ordering::Relaxed),
                            producer_ctrl.peer_max_fps.load(Ordering::Acquire),
                            producer_ctrl.thermal_fps_cap.load(Ordering::Acquire),
                            producer_ctrl.headroom_fps_cap.load(Ordering::Acquire),
                        );
                        st_now.bitrate_kbps = target_bitrate.load(Ordering::Relaxed);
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
                                let mut bulk_caps = active_caps
                                    & (qlink_proto::capability::CAP_FILE_DOWNLOAD
                                        | qlink_proto::capability::CAP_FILE_UPLOAD
                                        | qlink_proto::capability::CAP_TERMINAL
                                        | qlink_proto::capability::CAP_PORT_FORWARD);
                                if peer.same_account {
                                    // Never strip owner Terminal/PortForward caps when binding qlink-bulk/2
                                    // to an active desktop session whose preset didn't pre-set them.
                                    bulk_caps |= (qlink_proto::capability::CAP_TERMINAL
                                        | qlink_proto::capability::CAP_PORT_FORWARD)
                                        & effective_policy.host_ceiling_mask();
                                }
                                session_perms.update_capabilities(bulk_caps, false);
                                tracing::info!(
                                    viewer = %peer.viewer_device_id,
                                    primary_sid = %active_sid,
                                    bulk_caps = format_args!("0x{:04x}", bulk_caps),
                                    "M3 qlink-bulk/2 bound to primary session capability epoch"
                                );
                                let st_now = stream_state_rx.borrow().clone();
                                let mut hs = build_host_status(&st_now, &producer_ctrl);
                                hs.auth_message = "bind_bulk_ok".to_string();
                                let _ = peer
                                    .send_control(qlink_proto::control::ControlMessage {
                                        seq: ctrl_seq,
                                        ts_ms: 0,
                                        payload: Some(ControlPayload::HostStatus(hs)),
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
                        let is_low_tier = active_tier == capture_registry::RenditionTier::Low;
                        let is_low_owner_now = is_low_tier
                            && LowTierOwnerRegistry::global().is_owner(0, &peer.session_id);
                        if !is_tier_producer_owner(
                            active_tier,
                            session_perms.is_controller(),
                            capture_registry::CaptureRegistry::global().subscriber_count(0, active_tier),
                            is_low_owner_now,
                        ) {
                            continue;
                        }
                        let tier_max_fps = if is_low_tier { 60 } else { qlink_proto::quality::UNLIMITED_FPS };
                        let tier_max_br = if is_low_tier { 10_000 } else { qlink_proto::quality::MAX_BITRATE_KBPS };
                        // Scene Intent removed: normalize mode to Auto(0) while preserving manual bitrate/FPS/scale/444.
                        let requested_intent = qlink_proto::control::QualityIntentMode::try_from(qi.mode)
                            .unwrap_or(qlink_proto::control::QualityIntentMode::Auto);
                        quality_intent_mode.store(
                            requested_intent as u8,
                            Ordering::Release,
                        );
                        let is_auto = qi.manual_bitrate_kbps == 0;
                        let prev_auto = auto_quality_flag.swap(is_auto, Ordering::Release);
                        if qi.max_fps == 0 || qi.max_fps >= 15 {
                            let f = if is_low_tier {
                                qlink_proto::quality::normalize_target_fps(qi.max_fps).min(60)
                            } else {
                                qlink_proto::quality::normalize_target_fps(qi.max_fps).min(tier_max_fps)
                            };
                            let prev_user = user_fps_ceiling.swap(f, Ordering::Relaxed);
                            let live_target_fps = target_fps.load(Ordering::Relaxed);
                            let live_headroom = producer_ctrl.headroom_fps_cap.load(Ordering::Acquire);
                            // ALWAYS recover FPS whenever user changed FPS OR any transient guard
                            // (4K headroom cap, Governor, SQC) had lowered live FPS below `f`!
                            if f != prev_user || live_target_fps != f || live_headroom != 0 {
                                target_fps.store(f, Ordering::Relaxed);
                                producer_ctrl.user_fps_epoch.fetch_add(1, Ordering::Release);
                                producer_ctrl.headroom_fps_cap.store(0, Ordering::Release);
                                peer.on_manual_fps_reset();
                                video_sender_ctrl.set_rate_hints(target_bitrate.load(Ordering::Relaxed), f);
                                force_reconfig_flag.store(true, Ordering::Release);
                            }
                        }
                        if qi.manual_scale_pct >= 25 {
                            user_scale_pct.store(qi.manual_scale_pct.clamp(25, 100), Ordering::Relaxed);
                        } else if is_auto {
                            user_scale_pct.store(100, Ordering::Relaxed);
                        }
                        max_encode_w.store(cfg.max_width, Ordering::Release);
                        max_encode_h.store(cfg.max_height, Ordering::Release);
                        // Only enable HEVC 4:4:4 when explicitly requested by Viewer (`qi.allow_444 == true`).
                        // Never silently hijack 32M/45M 4:2:0 presets into 4:4:4!
                        let auto_444 = qi.allow_444 && !is_low_tier;
                        high_fidelity_mode.store(auto_444, Ordering::Relaxed);
                        user_allow_444.store(auto_444, Ordering::Relaxed);
                        let actual_444 = auto_444 && peer_hevc_444_cap.load(Ordering::Acquire);
                        peer_hevc_444_decode.store(actual_444, Ordering::Release);
                        if !is_auto {
                            let raw_br = qi.manual_bitrate_kbps.clamp(1_000, tier_max_br);
                            // Apply +35% chroma overhead when true HEVC 4:4:4 is active on desktop.
                            let br = if actual_444 {
                                (raw_br.saturating_mul(135) / 100).clamp(1_000, tier_max_br)
                            } else {
                                raw_br
                            };
                            let prev_br_live = target_bitrate.load(Ordering::Relaxed);
                            let prev_tier = producer_ctrl.manual_tier_kbps.load(Ordering::Acquire);
                            let qi_route = peer.current_route();
                            let route_capped = route_manual_bitrate_cap(qi_route, br);
                            base_bitrate_kbps.store(br, Ordering::Relaxed);
                            user_bitrate_ceiling.store(route_capped, Ordering::Relaxed);
                            producer_ctrl.manual_tier_kbps.store(br, Ordering::Release);
                            // On LAN, jump straight to the requested manual tier (up to 60 Mbps).
                            // On WAN/5G P2P, enforce route-aware ceiling (16M/20M/24M) with smooth head-start.
                            manual_congestion_ceil = None;
                            let is_startup_sync = peer.session_elapsed() < Duration::from_secs(3);
                            let healthy_p2p = !qi_route.is_relay() && peer.rtt_ms() <= 50.0;
                            let init_br = if qi_route.is_lan() || healthy_p2p {
                                // Honor full user-selected manual bitrate immediately on LAN and healthy P2P!
                                route_capped
                            } else if qi_route.is_relay() {
                                route_capped
                            } else if is_startup_sync {
                                if peer.path.hotspot_link {
                                    route_capped.min(20_000)
                                } else {
                                    route_capped.min(36_000)
                                }
                            } else if route_capped > prev_br_live {
                                let safe_jump = prev_br_live
                                    .max(24_000)
                                    .saturating_mul(3)
                                    / 2;
                                route_capped.min(safe_jump.max(40_000))
                            } else {
                                route_capped
                            };
                            target_bitrate.store(init_br, Ordering::Relaxed);
                            peer.on_manual_bitrate_change(init_br);
                            if let Ok(mut sqc) = net_sqc.lock() {
                                sqc.sync_manual_bitrate(init_br);
                            }
                            video_sender_ctrl.set_rate_hints(init_br, target_fps.load(Ordering::Relaxed));
                            if !qlink_media::sqc::is_single_loop_cc_disabled() {
                                let cc_wire = ((init_br as u64 * 135) / 100).clamp(init_br as u64, 150_000) as u32;
                                peer.sync_single_loop_cc_budget(cc_wire);
                            }
                            if !is_startup_sync || br != prev_tier || init_br != prev_br_live {
                                // Trigger clean MFT rebuild on AMD/Intel encoders when bitrate/tier changes
                                force_reconfig_flag.store(true, Ordering::Release);
                                if !is_startup_sync {
                                    force_idr_flag.store(true, Ordering::Release);
                                }
                            }
                        } else {
                            user_bitrate_ceiling.store(qlink_proto::quality::MAX_BITRATE_KBPS, Ordering::Relaxed);
                            producer_ctrl.manual_tier_kbps.store(0, Ordering::Release);
                            // Only reset bitrate & Governor when transitioning FROM manual -> auto.
                            // If already in Auto mode (e.g. user only changed encode scale 100%->75%),
                            // keep the converged bitrate smoothly with zero stutter!
                            if !prev_auto {
                                let live_route_now = peer.current_route();
                                let route_init = if live_route_now.is_lan() {
                                    tuning_profile.lan_startup_bitrate_kbps(
                                        max_encode_w.load(Ordering::Acquire).min(3840),
                                        max_encode_h.load(Ordering::Acquire).min(2160),
                                    )
                                } else if live_route_now.is_relay() {
                                    5_000
                                } else {
                                    12_000
                                };
                                target_bitrate.store(route_init, Ordering::Relaxed);
                                peer.on_manual_bitrate_change(route_init);
                                if let Ok(mut sqc) = net_sqc.lock() {
                                    sqc.sync_manual_bitrate(route_init);
                                }
                                video_sender_ctrl.set_rate_hints(route_init, target_fps.load(Ordering::Relaxed));
                            }
                        }
                        // Push updated HostStatus right away so client HUD & quality controls stay in sync!
                        {
                            let mut st_now = stream_state_rx.borrow().clone();
                            st_now.fps = effective_fps_with_headroom(
                                target_fps.load(Ordering::Relaxed),
                                producer_ctrl.peer_max_fps.load(Ordering::Acquire),
                                producer_ctrl.thermal_fps_cap.load(Ordering::Acquire),
                                producer_ctrl.headroom_fps_cap.load(Ordering::Acquire),
                            );
                            st_now.bitrate_kbps = target_bitrate.load(Ordering::Relaxed);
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
                    }
                    Some(ControlPayload::CodecFallback(fb)) => {
                        let is_low_owner_now = active_tier == capture_registry::RenditionTier::Low
                            && LowTierOwnerRegistry::global().is_owner(0, &peer.session_id);
                        if !is_tier_producer_owner(
                            active_tier,
                            session_perms.is_controller(),
                            capture_registry::CaptureRegistry::global().subscriber_count(0, active_tier),
                            is_low_owner_now,
                        ) {
                            continue;
                        }
                        if let Some(target_c) =
                            qlink_win_codec::codec::VideoCodecKind::from_proto_i32(fb.to_codec)
                        {
                            let prev = negotiated_codec.swap(target_c.to_wire_u8(), Ordering::AcqRel);
                            if prev != target_c.to_wire_u8() {
                                let proto_c = match target_c {
                                    qlink_win_codec::codec::VideoCodecKind::Hevc => VideoCodec::H265,
                                    qlink_win_codec::codec::VideoCodecKind::Av1 => VideoCodec::Av1,
                                    qlink_win_codec::codec::VideoCodecKind::H264 => VideoCodec::H264,
                                };
                                capture_registry::CaptureRegistry::global()
                                    .update_rendition_codec(0, active_tier, proto_c);
                                producer_ctrl.codec_epoch.fetch_add(1, Ordering::AcqRel);
                                last_codec_reconfig_at = Some(Instant::now());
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
                    Some(ControlPayload::RequestIdr(req_idr)) => {
                        // Grant Reconfigure fast-path (>=180ms throttle) during startup (<=5s or
                        // <=3 sent frames), when last_received_frame_id == 0, or within 2.5s of a
                        // Hello/CodecFallback codec reconfiguration; steady-state requests always go
                        // through route-aware ViewerRequest cooldown.
                        let now = Instant::now();
                        let startup_first_frame = should_grant_startup_reconfigure_idr(
                            req_idr.last_received_frame_id,
                            session_started_at.elapsed(),
                            video_sent_frames.load(Ordering::Relaxed),
                            last_codec_reconfig_at,
                            last_first_frame_idr_at,
                            now,
                        );
                        let reason = if startup_first_frame {
                            qlink_media::idr::IdrReason::Reconfigure
                        } else {
                            qlink_media::idr::IdrReason::ViewerRequest
                        };
                        let allowed = idr_arbiter
                            .lock()
                            .ok()
                            .is_some_and(|mut a| a.request(reason, now));
                        if allowed {
                            if startup_first_frame {
                                last_first_frame_idr_at = Some(now);
                            }
                            force_idr_flag.store(true, Ordering::Release);
                            qlink_media::metrics::emit_decision_trace(
                                qlink_media::metrics::ControllerSource::IdrLimiter,
                                qlink_media::metrics::DecisionParam::IdrRequested,
                                0.0,
                                1.0,
                                "viewer_request_idr",
                                qlink_media::metrics::DecisionContext {
                                    rtt_ms: peer.rtt_ms(),
                                    ..Default::default()
                                },
                            );
                        }
                    }
                    Some(ControlPayload::Telemetry(t)) => {
                        let now_telem = Instant::now();
                        // Drop stale previous-epoch telemetry BEFORE touching LinkCoordinator or any controller.
                        if t.display_window_ms > 0 && t.path_epoch < feedback_epoch {
                            continue;
                        }
                        let live_route = peer.current_route();
                        let cur_path_epoch = peer.path_epoch();
                        let host_path_changed =
                            live_route != last_synced_route || cur_path_epoch != last_synced_path_epoch;
                        let viewer_epoch_advanced =
                            t.display_window_ms > 0 && t.path_epoch > feedback_epoch;
                        if host_path_changed || viewer_epoch_advanced {
                            if viewer_epoch_advanced {
                                feedback_epoch = t.path_epoch;
                            }
                            let qpath_reset = peer.conn.stats().path;
                            weak_link = Default::default();
                            wire_window = Default::default();
                            fec_unrec_1s_win.clear();
                            burst_protection = Default::default();
                            video_sender_ctrl.take_media_window();
                            packet_overhead = 0.0;
                            actual_enc_kbps = 0;
                            enc_bytes_win_start = now_telem;
                            decode_pressure = Default::default();
                            host_dl_base_rtt_ms = 0.0;
                            host_dl_base_rtt_at = now_telem;
                            host_dl_win_min_rtt_ms = f64::MAX;
                            host_dl_win_start_rtt = now_telem;
                            host_dl_loss_pct = 0.0;
                            host_dl_loss_valid = false;
                            host_dl_win_sent = 0;
                            host_dl_win_lost = 0;
                            host_dl_win_start = now_telem;
                            host_dl_prev_sent = qpath_reset.sent_packets;
                            host_dl_prev_lost = qpath_reset.lost_packets;
                            if host_path_changed {
                                last_synced_route = live_route;
                                let (idr_cls, sqc_cls, coord_cls) = if live_route.is_lan() {
                                    (
                                        qlink_media::idr::IdrRouteClass::LanDirect,
                                        qlink_media::sqc::SqcRouteKind::LanDirect,
                                        qlink_media::link_coordinator::RouteBudgetKind::LanDirect,
                                    )
                                } else if live_route.is_relay() {
                                    (
                                        qlink_media::idr::IdrRouteClass::RelayBackup,
                                        qlink_media::sqc::SqcRouteKind::RelayBackup,
                                        qlink_media::link_coordinator::RouteBudgetKind::RelayBackup,
                                    )
                                } else {
                                    (
                                        qlink_media::idr::IdrRouteClass::DirectP2p,
                                        qlink_media::sqc::SqcRouteKind::DirectP2p,
                                        qlink_media::link_coordinator::RouteBudgetKind::DirectP2p,
                                    )
                                };
                                if let Ok(mut a) = idr_arbiter.lock() {
                                    a.set_route(idr_cls);
                                }
                                if let Ok(mut sqc) = net_sqc.lock() {
                                    sqc.set_route(sqc_cls);
                                    sqc.reset_path_baseline();
                                }
                                if let Ok(mut coord) = viewer_link_coord.lock() {
                                    coord.set_route(coord_cls);
                                    coord.reset_baseline();
                                }
                                let _ = peer.reset_path_cc_and_gso();
                                last_synced_path_epoch = peer.path_epoch();
                                manual_congestion_ceil = None;
                                force_idr_flag.store(true, Ordering::Release);
                                if !viewer_epoch_advanced {
                                    // Skip feeding pre-switch old-route telemetry into freshly reset controllers.
                                    continue;
                                }
                            } else {
                                if let Ok(mut sqc) = net_sqc.lock() {
                                    sqc.reset_path_baseline();
                                }
                                if let Ok(mut coord) = viewer_link_coord.lock() {
                                    coord.reset_baseline();
                                }
                            }
                        }
                        let cur_fps = target_fps.load(Ordering::Relaxed);
                        let is_low_tier_telem = active_tier == capture_registry::RenditionTier::Low;
                        let fps_cap = if is_low_tier_telem {
                            user_fps_ceiling.load(Ordering::Relaxed).min(LOW_RENDITION_MAX_FPS)
                        } else {
                            user_fps_ceiling.load(Ordering::Relaxed)
                        };
                        let is_auto_q = auto_quality_flag.load(Ordering::Relaxed);
                        let user_ceil = user_bitrate_ceiling.load(Ordering::Relaxed);
                        let br_cap = {
                            let raw_cap = if is_auto_q {
                                qlink_proto::quality::MAX_BITRATE_KBPS // route ceiling (LAN 60 / direct 35 / relay 16 Mbps) applied in HostPeer
                            } else {
                                let req_tier = producer_ctrl.manual_tier_kbps.load(Ordering::Acquire);
                                let base_req = if req_tier > 0 { req_tier } else { user_ceil };
                                route_manual_bitrate_cap(live_route, base_req)
                            };
                            if is_low_tier_telem {
                                raw_cap.min(LOW_RENDITION_MAX_BITRATE_KBPS)
                            } else {
                                raw_cap
                            }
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
                            let est_bw = if live_route.is_lan() {
                                interactive_use.saturating_mul(3).max(120_000)
                            } else if live_route.is_relay() {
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
                            coord.update_delta_rtt(est_bw, interactive_use, effective_rtt_ms, now_telem);
                        }
                        // Measure session-specific admitted encoder output over a 1s window (`actual_enc_kbps`)
                        let enc_dt_s = enc_bytes_win_start.elapsed().as_secs_f64();
                        if enc_dt_s >= 0.95 {
                            let (source, packetized) = video_sender_ctrl.take_media_window();
                            wire_window.sample(peer.conn.stats().udp_tx.bytes,
                                video_sender_ctrl.pending_video_bytes(), packetized,
                                now_telem.saturating_duration_since(enc_bytes_win_start));
                            actual_enc_kbps = (source as f64 * 8.0 / (enc_dt_s * 1000.0)).round() as u32;
                            // Include parity rounding, route-specific floors and shard headers.
                            // Sparse keepalives are not representative of the next motion window.
                            packet_overhead = if source >= 32 * 1024 {
                                (packetized as f32 / source as f32 - 1.0).clamp(0.0, 1.0)
                            } else { 0.0 };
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
                            } else {
                                // Small window (<50 pkts with non-zero lost): never latch stale high loss!
                                host_dl_loss_pct *= 0.5;
                                host_dl_loss_valid = false;
                            }
                            host_dl_win_sent = 0;
                            host_dl_win_lost = 0;
                            host_dl_win_start = Instant::now();
                        }
                        if host_rtt_ms > 0.0 && host_rtt_ms.is_finite() {
                            // 10s windowed-min baseline: adopts genuine physical RTT shifts on Wi-Fi <-> 5G
                            // handoffs while never letting brief bufferbloat spikes mask real congestion!
                            host_dl_win_min_rtt_ms = host_dl_win_min_rtt_ms.min(host_rtt_ms);
                            if host_dl_base_rtt_ms <= 0.0 || host_rtt_ms <= host_dl_base_rtt_ms {
                                host_dl_base_rtt_ms = host_rtt_ms;
                                host_dl_base_rtt_at = Instant::now();
                            } else if host_dl_win_start_rtt.elapsed() >= Duration::from_secs(10) {
                                if host_dl_win_min_rtt_ms.is_finite() && host_dl_win_min_rtt_ms < 600.0 {
                                    host_dl_base_rtt_ms = host_dl_win_min_rtt_ms.min(600.0);
                                    host_dl_base_rtt_at = Instant::now();
                                }
                                host_dl_win_min_rtt_ms = host_rtt_ms;
                                host_dl_win_start_rtt = Instant::now();
                            } else if host_dl_base_rtt_at.elapsed() >= Duration::from_secs(10)
                                && host_dl_loss_pct < 1.0
                                && host_rtt_ms < (host_dl_base_rtt_ms * 1.25).min(600.0)
                            {
                                host_dl_base_rtt_ms = host_rtt_ms.min(600.0);
                                host_dl_base_rtt_at = Instant::now();
                            }
                        }
                        let viewer_dl_loss = if t.telemetry_schema_ver >= 2 {
                            t.transport_loss_percent
                        } else {
                            t.loss_percent
                        };
                        let rtt_queue_ms = (host_rtt_ms - host_dl_base_rtt_ms).max(0.0);
                        // Trust Viewer's real 1s sliding-window downlink shard loss (`viewer_dl_loss`)
                        // whenever v2 telemetry has active video packets in its 1s window (`transport_sent_packets`),
                        // NOT just the tiny 25ms `received_packets` slice! Prevents falling back to
                        // Quinn's inflated `host_dl_loss_pct` (60%-87% false loss with `fec_unrec=0`).
                        let base_dl_loss = if t.telemetry_schema_ver >= 2
                            && (t.transport_sent_packets >= 10 || t.received_packets >= 10)
                        {
                            viewer_dl_loss
                        } else if host_dl_loss_valid {
                            host_dl_loss_pct
                        } else {
                            viewer_dl_loss
                        };
                        // Adaptive zero-waste RS-FEC across LAN Wi-Fi/hotspot and WAN/5G:
                        // Wired LAN (<1.5% loss) pays 0% FEC; Wi-Fi / hotspot LAN seeing 2-5% random
                        // wireless drops gets light 6-10% 0-RTT FEC so frames recover without bitrate collapse!
                        let wan_base_fec = if live_route.is_lan() {
                            if base_dl_loss >= 3.0 {
                                0.10
                            } else if base_dl_loss >= 1.5 {
                                0.06
                            } else {
                                0.0
                            }
                        } else if base_dl_loss >= 4.0 {
                            0.18
                        } else if base_dl_loss >= 2.0 {
                            0.12
                        } else if base_dl_loss >= 1.0 {
                            0.08
                        } else if peer_is_cellular.load(Ordering::Relaxed)
                            || peer.path.hotspot_link
                            || effective_rtt_ms >= 55.0
                        {
                            0.04
                        } else {
                            0.0
                        };
                        // Separate random wireless loss from real congestion on BOTH Wi-Fi LAN/hotspot
                        // AND WAN/5G P2P: when queuing delay is low and RS-FEC absorbs drops (`fec_unrec <= 1`),
                        // keep congestion loss at 0.0 so a 5ms Wi-Fi hotspot never collapses from 100M to 6M!
                        let _ = dl_loss_window_fresh;
                        let (_wireless_random_loss_only, v2_transport_loss, link_currently_clean) =
                            wifi_jitter_transport_loss(
                                live_route.is_lan(),
                                fec_unrec_1s,
                                base_dl_loss,
                                rtt_queue_ms,
                                t.fec_unrecoverable_percent,
                            );
                        // Only treat `local_drop_frames` as a true decode/render bottleneck when the
                        // Viewer actually shows elevated decode or present latency (never punish a
                        // sub-millisecond hardware decoder for transient WAN packet-burst clumping!).
                        let genuine_local_decode_drops = if t.display_window_ms > 0 {
                            u32::from(decode_pressure.observe(&t, now_telem))
                        } else if (t.local_drop_frames >= 3
                            && (t.dec_p50_ms >= 10.0
                                || t.dec_p99_ms >= 25.0
                                || t.present_p50_ms >= 20.0))
                            || (t.local_drop_frames >= 6
                                && t.dec_p50_ms == 0.0
                                && t.present_p50_ms == 0.0)
                        {
                            t.local_drop_frames
                        } else {
                            0
                        };
                        let sqc_fec_unrec = if fec_unrec_1s <= 3 && base_dl_loss < 5.0 && rtt_queue_ms < 40.0 {
                            0
                        } else {
                            t.fec_unrecoverable_frames
                        };
                        let transit_queue_ms = if t.net_fec_p50_ms.is_finite() && t.net_fec_p50_ms > 0.0 {
                            (f64::from(t.net_fec_p50_ms) - effective_rtt_ms * 0.5).max(0.0)
                        } else {
                            0.0
                        };
                        let combined_queue_ms = f64::from(t.filtered_queue_delay_ms)
                            .max(rtt_queue_ms)
                            .max(transit_queue_ms);
                        let is_wireless_lan_telem = live_route.is_lan()
                            && (peer.path.hotspot_link || effective_rtt_ms >= 2.5);
                        let viewer_delivery_kbps: u32 = if t.telemetry_schema_ver >= 2
                            && t.feedback_interval_ms > 0
                            && t.rx_bytes_delta > 0
                        {
                            (((t.rx_bytes_delta as u64) * 8) / u64::from(t.feedback_interval_ms))
                                .min(150_000) as u32
                        } else {
                            0
                        };
                        let sqc_dec = net_sqc.lock().ok().map(|mut sqc| {
                            if viewer_delivery_kbps >= 400 && genuine_local_decode_drops == 0
                                && (t.display_window_ms == 0 || t.rx_fps >= 15)
                            {
                                sqc.observe_delivery_window(viewer_delivery_kbps, t.feedback_interval_ms);
                            }
                            if !qlink_media::sqc::is_single_loop_cc_disabled()
                                && t.telemetry_schema_ver >= 2
                                && t.feedback_interval_ms > 0
                            {
                                sqc.on_delay_gradient(
                                    qlink_media::sqc::DelayGradientSample {
                                        gradient_ms_per_s: t.one_way_delay_gradient_ms,
                                        queue_delay_ms: combined_queue_ms,
                                        rtt_ms: effective_rtt_ms,
                                        transport_loss_pct: v2_transport_loss,
                                        fec_unrec_frames: sqc_fec_unrec,
                                        local_drop_frames: genuine_local_decode_drops,
                                        actual_bitrate_kbps: cur_br,
                                        bitrate_ceiling_kbps: br_cap,
                                    },
                                    now_telem,
                                )
                            } else {
                                sqc.on_telemetry(
                                    qlink_media::sqc::TelemetrySampleV2 {
                                        transport_loss_pct: v2_transport_loss,
                                        fec_unrec_frames: sqc_fec_unrec,
                                        local_drop_frames: genuine_local_decode_drops,
                                        rtt_ms: effective_rtt_ms,
                                        actual_bitrate_kbps: cur_br,
                                        bitrate_ceiling_kbps: br_cap,
                                    },
                                    now_telem,
                                )
                            }
                        });
                        let cap_reg = capture_registry::CaptureRegistry::global();
                        if pending_handoff_demote_to_low
                            && !session_perms.is_controller()
                            && active_tier == capture_registry::RenditionTier::High
                            && cap_reg.subscriber_count(0, capture_registry::RenditionTier::High) > 1
                        {
                            pending_handoff_demote_to_low = false;
                            switch_session_tier!(
                                capture_registry::RenditionTier::Low,
                                "deferred_control_handoff_demote"
                            );
                        }
                        let controller = session_perms.is_controller();
                        let is_low_owner_now = active_tier == capture_registry::RenditionTier::Low
                            && LowTierOwnerRegistry::global().is_owner(0, &peer.session_id);
                        // Failover sync: if this viewer just became the elected Low-tier owner
                        // after the previous owner left/promoted, immediately apply its decode bounds!
                        if active_tier == capture_registry::RenditionTier::Low
                            && is_low_owner_now
                            && !was_low_owner
                        {
                            was_low_owner = true;
                            producer_ctrl
                                .peer_is_mobile
                                .store(peer_hello_is_mobile, Ordering::Release);
                            if !peer_hello_is_mobile {
                                producer_ctrl.thermal_fps_cap.store(0, Ordering::Release);
                            }
                            producer_ctrl
                                .peer_max_fps
                                .store(peer_hello_max_fps, Ordering::Release);
                            if peer_hello_max_w >= 640 && peer_hello_max_h >= 360 {
                                peer_max_w.store(peer_hello_max_w, Ordering::Release);
                                peer_max_h.store(peer_hello_max_h, Ordering::Release);
                            }
                            force_reconfig_flag.store(true, Ordering::Release);
                        }
                        let high_subs = if active_tier == capture_registry::RenditionTier::High {
                            cap_reg.subscriber_count(0, capture_registry::RenditionTier::High)
                        } else {
                            0
                        };
                        let tier_owner = is_tier_producer_owner(
                            active_tier,
                            controller,
                            high_subs,
                            is_low_owner_now,
                        );
                        // Keep raw loss for FEC. Promote only when the actual display and
                        // the post-parity controller budget support a higher tier.
                        let mut observe_weak_link = || weak_link.observe_with_delivery(
                            now_telem,
                            is_auto_q && !live_route.is_lan() && t.telemetry_schema_ver >= 2,
                            t.fec_unrecoverable_frames,
                            viewer_dl_loss,
                            combined_queue_ms,
                            t.transport_sent_packets >= 10,
                            qlink_media::weak_link::Delivery {
                                measured_fps: (t.display_window_ms > 0).then_some((t.rx_fps, t.displayed_fps)),
                                stalled: genuine_local_decode_drops != 0 || t.dependency_drops != 0 || t.thermal_level >= 2,
                                video_budget_kbps: sqc_dec.map(|decision| decision.video_bitrate_kbps),
                                delay_gradient_ms_per_s: t.one_way_delay_gradient_ms,
                            },
                        );
                        if !tier_owner {
                            // P2.3: Non-owner viewers sharing High (or secondary viewers on Low) MUST
                            // still run their own HostPeer CC / pacing / dynamic FEC loop independently
                            // without mutating the shared `producer_ctrl`!
                            let local_limit = observe_weak_link();
                            let prev_fec = peer.current_fec_ratio().clamp(0.0, 0.50);
                            let local_floor = burst_protection.floor(
                                now_telem,
                                wan_base_fec,
                                live_route.is_lan(),
                                base_dl_loss,
                                fec_unrec_1s,
                                t.fec_unrecoverable_frames > 0,
                                combined_queue_ms,
                            );
                            let local_floor = local_limit.parity(local_floor, combined_queue_ms);
                            peer.set_dynamic_fec_floor(local_floor);
                            let cap_fec = prev_fec.max(local_floor).clamp(0.0, 0.50);
                            let wire_cur_br =
                                ((f64::from(cur_br) * (1.0 + f64::from(prev_fec))).round() as u32)
                                    .clamp(500, 130_000);
                            let wire_br_cap =
                                ((f64::from(br_cap) * (1.0 + f64::from(cap_fec))).round() as u32)
                                    .clamp(500, 130_000);
                            let _ = peer.apply_telemetry(
                                v2_transport_loss,
                                Some(effective_rtt_ms),
                                wire_br_cap,
                                wire_cur_br,
                                cur_fps,
                                fps_cap,
                                is_auto_q,
                            );
                            if qlink_media::sqc::is_single_loop_cc_disabled() {
                                peer.sync_single_loop_cc_budget(0);
                            } else {
                                let live_fec = peer.current_fec_ratio().clamp(0.0, 0.50);
                                let min_cc_wire = ((f64::from(cur_br)
                                    * (1.0 + f64::from(live_fec))
                                    * 1.35)
                                    .round() as u32)
                                    .clamp(cur_br, 150_000);
                                let total = sqc_dec.map_or(min_cc_wire, |d| d.total_budget_kbps);
                                peer.sync_single_loop_cc_budget(total.max(min_cc_wire));
                            }
                            video_sender_ctrl.set_rate_hints(cur_br, cur_fps);
                            continue;
                        }
                        if !producer_ctrl.apply_viewer_feedback(
                            true,
                            1,
                            t.thermal_level,
                            link_currently_clean && !(is_wireless_lan_telem && transit_queue_ms >= 35.0),
                        ) {
                            continue;
                        }
                        let limit = observe_weak_link();
                        if let Ok(mut guard) = producer_ctrl.weak_limit.lock() {
                            *guard = (limit != qlink_media::weak_link::Level::Normal)
                                .then_some((now_telem, limit));
                        }
                        if let Some(dec) = sqc_dec {
                            let st_snap = stream_state_rx.borrow().clone();
                            let last_enc_bytes = capture_registry::CaptureRegistry::global().last_encoded_bytes();
                            let host_snap = serde_json::json!({
                                "viewer": peer.viewer_device_id,
                                "route": live_route.label(),
                                "remote_addr": peer.conn.remote_address().to_string(),
                                "rtt_ms": effective_rtt_ms,
                                "host_rtt_ms": host_rtt_ms,
                                "viewer_rtt_ms": t.rtt_ms,
                                "transport_loss_pct": v2_transport_loss,
                                "raw_dl_loss_pct": base_dl_loss,
                                "host_dl_loss_pct": host_dl_loss_pct,
                                "viewer_dl_loss_pct": viewer_dl_loss,
                                "host_dl_sent_pkts": dl_d_sent,
                                "host_dl_lost_pkts": dl_d_lost,
                                "viewer_rx_pkts": t.received_packets,
                                "viewer_fec_rec": t.fec_recovered_packets,
                                "fec_unrec_frames": t.fec_unrecoverable_frames,
                                "local_drop_frames": t.local_drop_frames,
                                "rendered_fps": (t.rendered_fps > 0).then_some(t.rendered_fps),
                                "weak_link": format!("{limit:?}"),
                                "rx_fps": t.rx_fps,
                                "decoded_fps": t.decoded_fps,
                                "submitted_fps": t.submitted_fps,
                                "displayed_fps": (t.displayed_fps > 0).then_some(t.displayed_fps),
                                "merged_outputs": t.merged_outputs,
                                "dependency_drops": t.dependency_drops,
                                "confirmed_missing_shards": t.confirmed_missing_shards,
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
                                "packet_overhead_ratio": packet_overhead,
                                "quic_tx_kbps": wire_window.udp_kbps,
                                "non_video_and_transport_kbps": wire_window.extra_kbps,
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
                                "quic_queued_bytes": video_sender_ctrl.queued_bytes(),
                                "pending_video_bytes": video_sender_ctrl.pending_video_bytes(),
                                "sqc_reason": dec.reason,
                                "step_down": dec.step_down_operating_point,
                                "cwnd_bytes": qpath.cwnd,
                                "congestion_events": qpath.congestion_events,
                                "mtu": qpath.current_mtu,
                                "exp_flag_triggers": qlink_proto::exp_flags::ExpFlagTriggerSnapshot::capture(),
                            });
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
                            let is_local_decode_step =
                                dec.reason == "local_decode_bottleneck_step_down";
                            let important_diag = is_local_decode_step || genuine_local_decode_drops > 0;
                            if important_diag || (v2_transport_loss >= 3.0 && dl_loss_window_fresh) {
                                qlink_media::diagnostics::record_diag(
                                    if is_local_decode_step {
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
                        if sqc_dec.is_some_and(|d| d.reason == "local_decode_bottleneck_step_down") {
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
                        // Single Total Wire Budget invariant: feed Governor the total wire rate
                        // (`video * (1 + active_fec)`) and divide back by `(1 + next_fec)` ONCE at the
                        // output boundary — eliminates the compounding -40%..-63% recursive FEC collapse!
                        // Snapshot before changing the floor: new parity was not on the previous flight.
                        let prev_fec = peer.current_fec_ratio().clamp(0.0, 0.50);
                        let floor = burst_protection.floor(now_telem, wan_base_fec, live_route.is_lan(),
                            base_dl_loss, fec_unrec_1s, t.fec_unrecoverable_frames > 0, combined_queue_ms);
                        let floor = limit.parity(floor, combined_queue_ms);
                        peer.set_dynamic_fec_floor(floor);
                        let cap_fec = prev_fec.max(floor).clamp(0.0, 0.50);
                        let wire_cur_br = ((f64::from(cur_br) * (1.0 + f64::from(prev_fec))).round() as u32)
                            .clamp(500, 130_000);
                        let wire_br_cap = ((f64::from(br_cap) * (1.0 + f64::from(cap_fec))).round() as u32)
                            .clamp(500, 130_000);
                        let decision = peer.apply_telemetry(
                            v2_transport_loss,
                            Some(effective_rtt_ms),
                            wire_br_cap,
                            wire_cur_br,
                            cur_fps,
                            fps_cap,
                            is_auto_q,
                        );
                        // In Auto Quality mode, follow Governor while enforcing route readability floor.
                        // In Manual Quality mode, protect tier floors (4K>=24M, Original>=18M, UHD>=12M,
                        // HD>=6M, Smooth>=2.5M) except under extreme sustained collapse or pure Relay,
                        // and guarantee fast post-startup convergence all the way up to `br_cap`!
                        // Unified Auto/Manual queue-aware adaptation:
                        // When single-loop `NetSqc` detects sustained send/transit queue buildup
                        // (e.g. dorm Wi-Fi `net_fec_p50_ms` >= 40ms with 0% Viewer loss), apply its
                        // smooth rate reduction directly to the encoder so Auto never freezes at
                        // 8fps/138ms and Manual learns a soft wireless ceiling instead of stalling!
                        let mut sqc_applied_backoff = false;
                        if let Some(dec) = sqc_dec {
                            let is_probe_rtt_phase = matches!(
                                dec.reason,
                                "sqc_probe_rtt_drain"
                                    | "sqc_probe_rtt_observe"
                                    | "sqc_probe_rtt_queue_cleared"
                                    | "sqc_probe_rtt_restored"
                            );
                            let fec_collapse_softcap = !is_auto_q
                                && !live_route.is_lan()
                                && (fec_unrec_1s >= 2 || combined_queue_ms >= 50.0);
                            if !qlink_media::sqc::is_single_loop_cc_disabled() && is_probe_rtt_phase {
                                let probe_floor = if matches!(
                                    dec.reason,
                                    "sqc_probe_rtt_drain" | "sqc_probe_rtt_observe"
                                ) {
                                    1_450
                                } else if is_auto_q {
                                    qlink_media::governor::auto_readability_floor_for(
                                        live_route.is_lan(),
                                        !live_route.is_relay(),
                                    )
                                } else {
                                    manual_tier_floor_kbps(
                                        br_cap,
                                        live_route.is_lan(),
                                        live_route.is_relay(),
                                        false,
                                    )
                                };
                                let next_br =
                                    dec.video_bitrate_kbps.clamp(probe_floor, br_cap.max(probe_floor));
                                if next_br != cur_br {
                                    target_bitrate.store(next_br, Ordering::Relaxed);
                                    video_sender_ctrl.set_rate_hints(next_br, cur_fps);
                                }
                                if dec.reason == "sqc_probe_rtt_queue_cleared" {
                                    peer.on_manual_hold(next_br);
                                    if !is_auto_q {
                                        manual_congestion_ceil = Some((next_br, now_telem));
                                        last_manual_ramp = now_telem;
                                    }
                                }
                                sqc_applied_backoff = true;
                            } else if !qlink_media::sqc::is_single_loop_cc_disabled()
                                && (dec.reason == "sqc_gradient_asymmetric_backoff"
                                    || fec_collapse_softcap)
                            {
                                let sqc_floor = if is_auto_q {
                                    qlink_media::governor::auto_readability_floor_for(
                                        live_route.is_lan(),
                                        !live_route.is_relay(),
                                    )
                                } else if is_wireless_lan_telem && combined_queue_ms >= 55.0 {
                                    6_000
                                } else {
                                    manual_tier_floor_kbps(
                                        br_cap,
                                        live_route.is_lan(),
                                        live_route.is_relay(),
                                        combined_queue_ms >= 180.0,
                                    )
                                };
                                let allow_sqc_cut = is_auto_q
                                    || combined_queue_ms >= 50.0
                                    || fec_collapse_softcap
                                    || live_route.is_relay();
                                let delivery_anchor = net_sqc
                                    .lock()
                                    .ok()
                                    .map(|s| s.delivery_rate_ema_kbps())
                                    .unwrap_or(0);
                                let desired_br = if fec_collapse_softcap && delivery_anchor >= 2_500 {
                                    let soft_cap = ((delivery_anchor as u64 * 90) / 100) as u32;
                                    let gentle_cut = ((cur_br as u64 * 82) / 100) as u32;
                                    dec.video_bitrate_kbps.max(soft_cap).min(gentle_cut)
                                } else if fec_collapse_softcap {
                                    ((cur_br as u64 * 80) / 100) as u32
                                } else {
                                    dec.video_bitrate_kbps
                                };
                                if allow_sqc_cut && desired_br < cur_br {
                                    let next_br = desired_br.clamp(sqc_floor, br_cap.max(sqc_floor));
                                    if next_br < cur_br {
                                        target_bitrate.store(next_br, Ordering::Relaxed);
                                        peer.on_manual_hold(next_br);
                                        video_sender_ctrl.set_rate_hints(next_br, cur_fps);
                                        if !is_auto_q {
                                            let safe_ceil = ((cur_br as u64 * 90) / 100)
                                                .max(next_br as u64) as u32;
                                            manual_congestion_ceil = Some((safe_ceil, now_telem));
                                            last_manual_ramp = now_telem;
                                        }
                                        sqc_applied_backoff = true;
                                    }
                                }
                            }
                        }
                        if sqc_applied_backoff {
                            // Skip Governor override on the same tick so NetSqc and encoder stay unified.
                        } else if let Some(wire_kbps) = decision.bitrate_kbps {
                            let raw_manual_severe = fec_unrec_1s >= 8
                                || (fec_unrec_1s >= 2
                                    && (base_dl_loss >= 10.0 || combined_queue_ms >= 130.0))
                                || base_dl_loss >= 14.0
                                || combined_queue_ms >= 140.0;
                            let extreme_collapse = (fec_unrec_1s >= 4 || manual_severe_streak >= 3)
                                && (base_dl_loss >= 18.0 || combined_queue_ms >= 220.0);
                            let manual_floor = manual_tier_floor_kbps(
                                br_cap,
                                live_route.is_lan(),
                                live_route.is_relay(),
                                extreme_collapse,
                            );
                            let auto_floor = if extreme_collapse {
                                qlink_media::governor::FLOOR_KBPS
                            } else {
                                qlink_media::governor::auto_readability_floor_for(
                                    live_route.is_lan(),
                                    !live_route.is_relay(),
                                )
                            };
                            let min_allowed = if is_auto_q { auto_floor } else { manual_floor };
                            let next_fec = peer.current_fec_ratio().clamp(0.0, 0.50);
                            let video_kbps = if next_fec >= 0.05 {
                                ((f64::from(wire_kbps) / (1.0 + f64::from(next_fec))).round() as u32)
                                    .max(min_allowed)
                            } else {
                                wire_kbps
                            };
                            let clamped = video_kbps.clamp(min_allowed, br_cap.max(min_allowed));
                            manual_severe_streak = if raw_manual_severe {
                                manual_severe_streak.saturating_add(1)
                            } else {
                                0
                            };
                            let link_clean_for_ramp = link_currently_clean;
                            let allow_manual_adapt = !is_auto_q
                                && ((clamped < cur_br
                                    && (manual_severe_streak >= 3
                                        || live_route.is_relay()))
                                    || (clamped > cur_br && cur_br < br_cap && link_clean_for_ramp));
                            if !is_auto_q && clamped < cur_br && !allow_manual_adapt {
                                peer.on_manual_hold(wire_cur_br);
                            }
                            // +-6% anti-flutter deadzone eliminates bitrate/clarity breathing on stable links.
                            let rel_delta = (cur_br.abs_diff(clamped) as f64) / (cur_br.max(1) as f64);
                            let jitter_noop = !extreme_collapse
                                && rel_delta < 0.06
                                && clamped != br_cap;
                            if !jitter_noop
                                && ((is_auto_q && (clamped <= cur_br || link_clean_for_ramp)) || allow_manual_adapt)
                            {
                                // Record congestion ceiling when backing off on non-LAN so manual ramp-up
                                // settles smoothly without locking below target for 15s!
                                if !is_auto_q && !live_route.is_lan() && clamped < cur_br {
                                    let safe_ceil = ((cur_br as u64 * 92) / 100)
                                        .max(clamped as u64) as u32;
                                    manual_congestion_ceil = Some((safe_ceil, now_telem));
                                    last_manual_ramp = now_telem;
                                }
                                target_bitrate.store(clamped, Ordering::Relaxed);
                                if let Ok(mut sqc) = net_sqc.lock() {
                                    sqc.sync_manual_bitrate(clamped);
                                }
                                video_sender_ctrl.set_rate_hints(clamped, cur_fps);
                                qlink_media::metrics::emit_decision_trace(
                                    qlink_media::metrics::ControllerSource::Governor,
                                    qlink_media::metrics::DecisionParam::BitrateKbps,
                                    f64::from(cur_br),
                                    f64::from(clamped),
                                    if is_auto_q {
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
                        } else if !is_auto_q
                            && cur_br < br_cap
                            && link_currently_clean
                            && peer.session_elapsed() >= Duration::from_secs(2)
                        {
                            // Smooth congestion-aware recovery: hold steady below a recent P2P congestion
                            // ceiling for 15s (eliminates "stable then unstable" sawtooth!) and pace steps
                            // at +15% every 800ms (LAN: 400ms) instead of slamming +35% every 200ms!
                            let ramp_interval = if live_route.is_lan() {
                                Duration::from_millis(300)
                            } else {
                                Duration::from_millis(450)
                            };
                            if let Some((ceil_kbps, since)) = manual_congestion_ceil {
                                let clean_fast = fec_unrec_1s == 0 && rtt_queue_ms < 30.0;
                                let ceil_step_ms = if clean_fast { 1200 } else { 1800 };
                                if since.elapsed() >= Duration::from_millis(ceil_step_ms)
                                    && rtt_queue_ms < 45.0
                                    && fec_unrec_1s <= 1
                                {
                                    // Clear/lift congestion ceiling rapidly once link is clean
                                    let pct = if clean_fast { 125 } else { 120 };
                                    let probed = ((ceil_kbps as u64 * pct) / 100).min(br_cap as u64) as u32;
                                    manual_congestion_ceil = if probed >= br_cap {
                                        None
                                    } else {
                                        Some((probed, now_telem))
                                    };
                                }
                            }
                            let eff_aim = if live_route.is_lan() && !is_wireless_lan_telem {
                                br_cap
                            } else {
                                manual_congestion_ceil
                                    .map_or(br_cap, |(c, _)| c.min(br_cap))
                            };
                            if cur_br < eff_aim && last_manual_ramp.elapsed() >= ramp_interval {
                                let max_step = if live_route.is_lan() { 16_000 } else { 10_000 };
                                let step = ((cur_br as u64 * 25) / 100)
                                    .clamp(2_000, max_step);
                                let next_br = (cur_br as u64 + step).min(eff_aim as u64) as u32;
                                if next_br > cur_br {
                                    last_manual_ramp = now_telem;
                                    target_bitrate.store(next_br, Ordering::Relaxed);
                                    peer.on_manual_hold(next_br);
                                    if let Ok(mut sqc) = net_sqc.lock() {
                                        sqc.sync_manual_bitrate(next_br);
                                    }
                                    video_sender_ctrl.set_rate_hints(next_br, cur_fps);
                                }
                            }
                        }
                        if limit != qlink_media::weak_link::Level::Normal {
                            let kbps = limit.video_kbps(target_bitrate.load(Ordering::Relaxed));
                            target_bitrate.store(kbps, Ordering::Relaxed);
                            video_sender_ctrl.set_rate_hints(kbps, limit.fps(cur_fps));
                        }
                        // Single-Loop CC Invariant (eliminates Split-Brain):
                        // QUIC `MediaFriendlyCc` pacing budget MUST ALWAYS >= live encoder bitrate
                        // * (1 + fec_ratio) * 1.35 so QUIC cwnd NEVER starves the active encoder!
                        {
                            if qlink_media::sqc::is_single_loop_cc_disabled() {
                                peer.sync_single_loop_cc_budget(0);
                            } else {
                                let final_enc_br = target_bitrate.load(Ordering::Relaxed);
                                let live_fec = peer.current_fec_ratio().clamp(0.0, 0.50);
                                let min_cc_wire = ((f64::from(final_enc_br)
                                    * (1.0 + f64::from(live_fec))
                                    * 1.35)
                                    .round() as u32)
                                    .clamp(final_enc_br, 150_000);
                                let (plan, synced_cc, apply) = compute_strict_wire_budget_decision(
                                    budget_trial,
                                    is_auto_q,
                                    live_route.is_lan(),
                                    sqc_dec.map(|d| d.total_budget_kbps),
                                    &wire_window,
                                    final_enc_br,
                                    min_cc_wire,
                                    live_fec.max(packet_overhead),
                                );
                                if apply && plan.video_kbps < final_enc_br {
                                    target_bitrate.store(plan.video_kbps, Ordering::Relaxed);
                                    video_sender_ctrl.set_rate_hints(plan.video_kbps, target_fps.load(Ordering::Relaxed));
                                }
                                peer.sync_single_loop_cc_budget(synced_cc);
                                tracing::trace!(feedback_epoch, final_enc_br, live_fec, ?plan, synced_cc, apply, "media budget decision");
                            }
                        }
                        // Keep the requested FPS intact. The producer applies the temporary cap.
                        if limit != qlink_media::weak_link::Level::Normal { continue; }
                        // Apply the Governor's FPS decision. Without this, the FPS ladder is dead code:
                        // once the bitrate bottoms out at FLOOR_KBPS the ladder is the only remaining
                        // lever, and dropping it means the link stays at a frame rate it cannot carry.
                        let eff_fps_cap = effective_fps_cap(
                            fps_cap,
                            producer_ctrl.peer_max_fps.load(Ordering::Acquire),
                            producer_ctrl.thermal_fps_cap.load(Ordering::Acquire),
                        );
                        let headroom_cap = producer_ctrl.headroom_fps_cap.load(Ordering::Acquire);
                        let telemetry_fps_cap = if headroom_cap > 0 {
                            eff_fps_cap.min(headroom_cap)
                        } else {
                            eff_fps_cap
                        };
                        if let Some(next_fps) = qlink_media::governor::map_fps_decision(
                            decision.fps,
                            cur_fps,
                            telemetry_fps_cap,
                        ) {
                            let stepping_up = next_fps > cur_fps;
                            // On LAN/Direct or clean lossless WAN (0% loss & no severe queue),
                            // never crush FPS below 30 (prevents 220ms VPN from collapsing to 3-7fps).
                            let clamped_next_fps = if !stepping_up
                                && ((live_route.is_lan() && t.loss_percent < 18.0)
                                    || (t.loss_percent < 0.5 && rtt_queue_ms < 80.0))
                            {
                                next_fps.max(30)
                            } else {
                                next_fps
                            };
                            // CRITICAL: In Manual mode, NEVER block stepping UP back toward `fps_cap`
                            // once the link is clean — otherwise any transient drop locks FPS low forever!
                            let allow = if is_auto_q {
                                true
                            } else if stepping_up {
                                link_currently_clean && genuine_local_decode_drops == 0
                            } else {
                                t.loss_percent >= 8.0 || rtt_queue_ms >= 140.0
                            };
                            let up_cd = if live_route.is_lan() {
                                Duration::from_millis(1500)
                            } else {
                                Duration::from_secs(3)
                            };
                            if allow
                                && !sqc_dec.is_some_and(|d| d.reason == "local_decode_bottleneck_step_down")
                                && (!stepping_up || decode_pressure.can_raise_fps(now_telem))
                                && clamped_next_fps != cur_fps
                                && (!stepping_up || last_fps_step.elapsed() >= up_cd)
                            {
                                target_fps.store(clamped_next_fps, Ordering::Relaxed);
                                // Re-read the bitrate: the Governor may have moved it earlier in this
                                // same telemetry tick, so `cur_br` can already be stale here.
                                video_sender_ctrl.set_rate_hints(
                                    target_bitrate.load(Ordering::Relaxed),
                                    clamped_next_fps,
                                );
                                qlink_media::metrics::emit_decision_trace(
                                    qlink_media::metrics::ControllerSource::Governor,
                                    qlink_media::metrics::DecisionParam::TargetFps,
                                    f64::from(cur_fps),
                                    f64::from(clamped_next_fps),
                                    "telemetry_governor_fps_step",
                                    qlink_media::metrics::DecisionContext {
                                        rtt_ms: effective_rtt_ms,
                                        loss_percent: t.loss_percent,
                                        ..Default::default()
                                    },
                                );
                                if stepping_up {
                                    last_fps_step = Instant::now();
                                }
                                tracing::info!(
                                    viewer = %peer.viewer_device_id,
                                    old = cur_fps,
                                    new = clamped_next_fps,
                                    "Governor applied FPS ladder step"
                                );
                            }
                        } else if cur_fps < telemetry_fps_cap
                            && genuine_local_decode_drops == 0
                            && fec_unrec_1s == 0
                            && rtt_queue_ms < 50.0
                            && last_local_step_down.elapsed() >= Duration::from_secs(3)
                            && last_fps_step.elapsed() >= Duration::from_secs(2)
                        {
                            // Symmetric FPS recovery: once a local decode/thermal step-down clears,
                            // smoothly climb back up the FPS ladder instead of locking at 30 FPS forever!
                            let next_up = match cur_fps {
                                f if f < 30 => 30.min(telemetry_fps_cap),
                                f if f < 45 => 45.min(telemetry_fps_cap),
                                f if f < 60 => 60.min(telemetry_fps_cap),
                                _ => telemetry_fps_cap,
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
                            Ok(u) => {
                                rebalance_tier_for_role!(u);
                                u
                            }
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
        let _ = low_owner_guard.take();
        let cap_reg = capture_registry::CaptureRegistry::global();
        cap_reg.unsubscribe(0, capture_registry::RenditionTier::High, &peer.session_id);
        cap_reg.unsubscribe(0, capture_registry::RenditionTier::Low, &peer.session_id);
        audio_registry::AudioRegistry::global().unsubscribe(&peer.session_id);
    }
    // Invalidate queued input before relinquishing the controller slot or
    // waiting on potentially slow display restoration.
    input_worker.shutdown();
    session_hub::HostSessionHub::global().leave_session(&peer.session_id);
    emit_host_sessions_event();
    if session_hub::HostSessionHub::global()
        .active_sessions_snapshot()
        .is_empty()
    {
        producer_ctrl.super_res_target.store(0, Ordering::Release);
        producer_ctrl
            .peer_hw_cursor_passthrough
            .store(false, Ordering::Release);
        producer_ctrl
            .show_native_cursor
            .store(true, Ordering::Release);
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
    if lock_on_exit.load(Ordering::Relaxed) {
        tracing::info!("Locking Windows workstation on disconnect as requested");
        let _ = qlink_advanced::lock_screen::lock_workstation();
    }
    let _ = restore_mute_on_exit.load(Ordering::Relaxed);
    let exp_flag_summary = qlink_proto::exp_flags::ExpFlagTriggerSnapshot::capture();
    qlink_media::diagnostics::dev_telemetry().emit(
        "INFO",
        "DISCONNECTED",
        "session",
        "session_summary",
        "ok",
        session_started_at.elapsed().as_millis() as u64,
        "",
        &peer.session_id,
        &serde_json::json!({
            "viewer": peer.viewer_device_id,
            "duration_ms": session_started_at.elapsed().as_millis() as u64,
            "sent_frames": video_sent_frames.load(Ordering::Relaxed),
            "exp_flag_triggers": exp_flag_summary,
        })
        .to_string(),
    );
    export_host_flight_diag_best_effort();
    peer.close();
    tracing::info!(session = %peer.session_id, "Viewer session ended; all held keys & physical overlays cleared");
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

/// Node B2：NVENC 异步槽位池（严格限制 `in_flight < max_slots <= 3`，在 `GpuConverter::render_*` 之前预占）。
#[cfg(windows)]
struct AsyncSlotPoolState {
    in_flight: usize,
    max_slots: usize,
    draining: bool,
}

#[cfg(windows)]
struct AsyncSlotPool {
    state: std::sync::Mutex<AsyncSlotPoolState>,
    cv: std::sync::Condvar,
}

#[cfg(windows)]
struct AsyncSlotPermit {
    pool: Arc<AsyncSlotPool>,
    armed: bool,
}

#[cfg(windows)]
impl AsyncSlotPermit {
    fn disarm(mut self) {
        self.armed = false;
    }
}

#[cfg(windows)]
impl Drop for AsyncSlotPermit {
    fn drop(&mut self) {
        if self.armed {
            self.pool.release_slot();
        }
    }
}

#[cfg(windows)]
impl AsyncSlotPool {
    fn new(max_slots: usize) -> Arc<Self> {
        Arc::new(Self {
            state: std::sync::Mutex::new(AsyncSlotPoolState {
                in_flight: 0,
                max_slots: max_slots.max(1),
                draining: false,
            }),
            cv: std::sync::Condvar::new(),
        })
    }

    fn reserve_slot(
        self: &Arc<Self>,
        stop_local: &AtomicBool,
        stop_global: &AtomicBool,
    ) -> Option<AsyncSlotPermit> {
        let mut guard = self.state.lock().ok()?;
        while guard.draining || guard.in_flight >= guard.max_slots {
            if stop_local.load(Ordering::Relaxed) || stop_global.load(Ordering::Relaxed) {
                return None;
            }
            let (g, _) = self.cv.wait_timeout(guard, Duration::from_millis(20)).ok()?;
            guard = g;
        }
        if stop_local.load(Ordering::Relaxed) || stop_global.load(Ordering::Relaxed) {
            return None;
        }
        guard.in_flight += 1;
        Some(AsyncSlotPermit {
            pool: self.clone(),
            armed: true,
        })
    }

    fn release_slot(&self) {
        if let Ok(mut guard) = self.state.lock() {
            guard.in_flight = guard.in_flight.saturating_sub(1);
            self.cv.notify_all();
        }
    }

    fn drain_all(&self) {
        if let Ok(mut guard) = self.state.lock() {
            guard.draining = true;
            while guard.in_flight > 0 {
                let Ok((g, _)) = self.cv.wait_timeout(guard, Duration::from_millis(50)) else {
                    return;
                };
                guard = g;
            }
            guard.draining = false;
            self.cv.notify_all();
        }
    }

    fn in_flight_count(&self) -> usize {
        self.state.lock().map(|g| g.in_flight).unwrap_or(0)
    }

    fn notify_all(&self) {
        self.cv.notify_all();
    }
}

#[cfg(windows)]
struct ReapJob {
    slot_idx: usize,
    event_handle: usize,
    encode_started: Instant,
    capture_started: Instant,
    cap_delta_10us: u16,
    extra_flags: u8,
    do_idr: bool,
    wire_codec: u8,
    zero_copy: bool,
}

#[cfg(windows)]
struct PostEncodeState {
    wait_idr_after_drop: bool,
    consecutive_encode_errors: u32,
    consecutive_empty_zero_copy: u32,
    last_seen_user_fps_epoch: u64,
    enc_ewma_ms: f64,
    enc_overload_since: Option<Instant>,
    enc_recovery_since: Option<Instant>,
    guard_saved_fps: Option<u32>,
    last_guard_applied_fps: Option<u32>,
    last_enc_guard_step: Instant,
    cur_enc_fps: u32,
}

#[cfg(windows)]
impl PostEncodeState {
    fn reset_ewma_on_resize(&mut self, cur_enc_fps: u32) {
        self.enc_ewma_ms = 0.0;
        self.enc_overload_since = None;
        self.enc_recovery_since = None;
        self.guard_saved_fps = None;
        self.last_guard_applied_fps = None;
        self.cur_enc_fps = cur_enc_fps;
    }
}

#[cfg(windows)]
struct PostEncodeFanoutCtx {
    state: std::sync::Mutex<PostEncodeState>,
    fallback_to_mf_requested: AtomicBool,
    disable_zero_copy_requested: AtomicBool,
    capture_reg: Arc<capture_registry::CaptureRegistry>,
    disp_key: u32,
    tier: capture_registry::RenditionTier,
    frame_seq: Arc<AtomicU32>,
    force_idr: Arc<AtomicBool>,
    target_fps_live: Arc<AtomicU32>,
    peer_max_fps_live: Arc<AtomicU32>,
    thermal_fps_cap_live: Arc<AtomicU32>,
    user_fps_epoch_live: Arc<AtomicU64>,
    headroom_fps_cap_live: Arc<AtomicU32>,
    stream_state_tx: watch::Sender<ActiveStreamState>,
    instant_bitrate_reconfig: bool,
    applied_fps: u32,
}

#[cfg(windows)]
impl PostEncodeFanoutCtx {
    #[allow(clippy::too_many_arguments)]
    fn handle_packets(
        &self,
        packets: Vec<qlink_win_codec::mf_h264::EncodedPacket>,
        encode_started: Instant,
        capture_started: Instant,
        cap_delta_10us: u16,
        extra_flags: u8,
        do_idr: bool,
        wire_codec: u8,
        zero_copy: bool,
    ) {
        let completed_at = Instant::now();
        let enc_us = completed_at
            .saturating_duration_since(encode_started)
            .as_micros() as u64;
        let enc_delta_10us = qlink_proto::media::us_to_10us(enc_us);
        let Ok(mut st) = self.state.lock() else {
            return;
        };

        let cur_user_fps_epoch = self.user_fps_epoch_live.load(Ordering::Acquire);
        if cur_user_fps_epoch != st.last_seen_user_fps_epoch {
            st.last_seen_user_fps_epoch = cur_user_fps_epoch;
            st.enc_overload_since = None;
            st.enc_recovery_since = None;
            st.guard_saved_fps = None;
            st.last_guard_applied_fps = None;
            st.enc_ewma_ms = 0.0;
            self.headroom_fps_cap_live.store(0, Ordering::Release);
            st.cur_enc_fps = effective_fps_cap(
                self.target_fps_live.load(Ordering::Relaxed),
                self.peer_max_fps_live.load(Ordering::Acquire),
                self.thermal_fps_cap_live.load(Ordering::Acquire),
            );
        }
        let has_keyframe = do_idr || packets.iter().any(|p| p.keyframe);
        if !has_keyframe {
            let enc_ms = enc_us as f64 / 1000.0;
            st.enc_ewma_ms = if st.enc_ewma_ms <= 0.0 {
                enc_ms
            } else {
                st.enc_ewma_ms * 0.80 + enc_ms * 0.20
            };
        }
        let raw_target_live = self.target_fps_live.load(Ordering::Relaxed);
        let peer_cap_live = self.peer_max_fps_live.load(Ordering::Acquire);
        let is_unlimited_live =
            raw_target_live >= qlink_proto::quality::UNLIMITED_FPS && peer_cap_live < 30;
        let frame_budget_ms = 1000.0 / (st.cur_enc_fps.max(15) as f64);
        if !is_unlimited_live
            && st.enc_ewma_ms > 0.0
            && st.enc_ewma_ms > frame_budget_ms * 1.15
        {
            st.enc_recovery_since = None;
            st.enc_overload_since.get_or_insert(completed_at);
            if st.enc_overload_since.is_some_and(|t| {
                completed_at.saturating_duration_since(t) >= Duration::from_millis(4000)
            }) && completed_at.saturating_duration_since(st.last_enc_guard_step)
                >= Duration::from_secs(4)
            {
                let safe_fps = headroom_step_down(st.cur_enc_fps, st.enc_ewma_ms);
                if safe_fps < st.cur_enc_fps {
                    let from_fps = st.cur_enc_fps;
                    let unthrottled_fps =
                        effective_fps_cap(raw_target_live, peer_cap_live, 0);
                    st.guard_saved_fps.get_or_insert(unthrottled_fps);
                    st.last_guard_applied_fps = Some(safe_fps);
                    st.last_enc_guard_step = completed_at;
                    st.enc_overload_since = None;
                    st.cur_enc_fps = safe_fps;
                    self.headroom_fps_cap_live.store(safe_fps, Ordering::Release);
                    let rep_fps = if self.instant_bitrate_reconfig {
                        safe_fps
                    } else {
                        self.applied_fps.min(safe_fps)
                    };
                    self.stream_state_tx.send_if_modified(|s| {
                        if s.fps != rep_fps {
                            s.fps = rep_fps;
                            true
                        } else {
                            false
                        }
                    });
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
                            "enc_ewma_ms": (st.enc_ewma_ms * 10.0).round() / 10.0,
                            "budget_ms": (frame_budget_ms * 10.0).round() / 10.0,
                            "from_fps": from_fps,
                            "to_fps": safe_fps,
                            "saved_fps": st.guard_saved_fps,
                            "zero_copy": zero_copy,
                        })
                        .to_string(),
                    );
                }
            }
        } else {
            if st.enc_ewma_ms > 0.0 && st.enc_ewma_ms < frame_budget_ms * 0.70 {
                st.enc_overload_since = None;
            }
            if let Some(saved_fps) = st.guard_saved_fps {
                let peer_cap = self.peer_max_fps_live.load(Ordering::Acquire);
                let therm_cap = self.thermal_fps_cap_live.load(Ordering::Acquire);
                if let Some((next_up, max_recoverable)) =
                    headroom_step_up(st.cur_enc_fps, saved_fps, peer_cap, therm_cap)
                {
                    let next_budget_ms = 1000.0 / (next_up.max(15) as f64);
                    if st.enc_ewma_ms > 0.0 && st.enc_ewma_ms < next_budget_ms * 0.78 {
                        st.enc_recovery_since.get_or_insert(completed_at);
                        if st.enc_recovery_since.is_some_and(|t| {
                            completed_at.saturating_duration_since(t) >= Duration::from_millis(2500)
                        }) && completed_at.saturating_duration_since(st.last_enc_guard_step)
                            >= Duration::from_millis(2500)
                        {
                            st.last_enc_guard_step = completed_at;
                            st.enc_recovery_since = None;
                            if next_up >= max_recoverable {
                                st.guard_saved_fps = None;
                                st.last_guard_applied_fps = None;
                                self.headroom_fps_cap_live.store(0, Ordering::Release);
                            } else {
                                st.last_guard_applied_fps = Some(next_up);
                                self.headroom_fps_cap_live.store(next_up, Ordering::Release);
                            }
                            st.cur_enc_fps = next_up;
                            let rep_fps = if self.instant_bitrate_reconfig {
                                next_up
                            } else {
                                self.applied_fps.min(next_up)
                            };
                            self.stream_state_tx.send_if_modified(|s| {
                                if s.fps != rep_fps {
                                    s.fps = rep_fps;
                                    true
                                } else {
                                    false
                                }
                            });
                        }
                    } else {
                        st.enc_recovery_since = None;
                    }
                } else {
                    let max_rec = effective_fps_cap(saved_fps, peer_cap, therm_cap);
                    if st.cur_enc_fps >= max_rec {
                        st.guard_saved_fps = None;
                        st.last_guard_applied_fps = None;
                        st.enc_recovery_since = None;
                        self.headroom_fps_cap_live.store(0, Ordering::Release);
                    }
                }
                let _ = st.last_guard_applied_fps;
            }
        }

        let produced = !packets.is_empty();
        for pkt in packets {
            let keyframe = pkt.keyframe;
            if st.wait_idr_after_drop {
                if !keyframe {
                    self.force_idr.store(true, Ordering::Release);
                    continue;
                }
                st.wait_idr_after_drop = false;
            }
            let fid = self.frame_seq.fetch_add(1, Ordering::Relaxed);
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
                encode_timestamp: pkt.encode_timestamp,
            });
            let _ = self.capture_reg.fanout_frame(self.disp_key, self.tier, shared);
        }
        if produced {
            st.consecutive_encode_errors = 0;
            st.consecutive_empty_zero_copy = 0;
        } else if zero_copy {
            st.consecutive_empty_zero_copy = st.consecutive_empty_zero_copy.saturating_add(1);
            if st.consecutive_empty_zero_copy >= 12 {
                st.consecutive_empty_zero_copy = 0;
                self.disable_zero_copy_requested.store(true, Ordering::Release);
                self.force_idr.store(true, Ordering::Release);
            }
        }
    }

    fn handle_error(&self, codec_label: &str, err: &anyhow::Error) {
        let Ok(mut st) = self.state.lock() else {
            return;
        };
        st.consecutive_encode_errors = st.consecutive_encode_errors.saturating_add(1);
        tracing::warn!(
            codec = codec_label,
            error = %err,
            consecutive = st.consecutive_encode_errors,
            "Async VRAM encode frame error"
        );
        if st.consecutive_encode_errors >= 3 {
            st.consecutive_encode_errors = 0;
            self.fallback_to_mf_requested.store(true, Ordering::Release);
        }
    }
}

#[cfg(windows)]
struct ReaperSlotGuard {
    pool: Arc<AsyncSlotPool>,
}

#[cfg(windows)]
impl Drop for ReaperSlotGuard {
    fn drop(&mut self) {
        // 严格在 `finish_async_slot` 与 `handle_packets`/`handle_error` 全部落定后释放槽位，
        // 防止 `drain_all()` 提前返回导致 `frame_seq` 与扇出乱序。
        self.pool.release_slot();
    }
}

#[cfg(windows)]
fn spawn_nvenc_bitstream_reaper(
    reaper_enc: Arc<std::sync::Mutex<Box<dyn qlink_win_codec::codec::VideoEncoder>>>,
    reaper_pool: Arc<AsyncSlotPool>,
    reaper_post: Arc<PostEncodeFanoutCtx>,
    reaper_q: Arc<(std::sync::Mutex<std::collections::VecDeque<ReapJob>>, std::sync::Condvar)>,
    reaper_stop: Arc<AtomicBool>,
) -> anyhow::Result<std::thread::JoinHandle<()>> {
    Ok(std::thread::Builder::new()
        .name("qlink-nvenc-reaper".into())
        .spawn(move || {
            // 绑定 MMCSS "Games"，锁外执行 WaitForSingleObject 后持短 session_lock 取流扇出。
            let _mmcss_guard = qlink_win_codec::timer::MmcssGuard::enter("Games");
            'reaper_loop: loop {
                let job = {
                    let (ref lock, ref cv) = *reaper_q;
                    let Ok(mut q) = lock.lock() else {
                        break;
                    };
                    while q.is_empty() && !reaper_stop.load(Ordering::Acquire) {
                        let Ok((g, _)) = cv.wait_timeout(q, Duration::from_millis(50)) else {
                            break 'reaper_loop;
                        };
                        q = g;
                    }
                    match q.pop_front() {
                        Some(j) => j,
                        None => {
                            if reaper_stop.load(Ordering::Acquire) {
                                break;
                            }
                            continue;
                        }
                    }
                };

                let _slot_guard = ReaperSlotGuard {
                    pool: reaper_pool.clone(),
                };
                let wait_rc = unsafe {
                    windows::Win32::System::Threading::WaitForSingleObject(
                        windows::Win32::Foundation::HANDLE(job.event_handle as *mut std::ffi::c_void),
                        2000,
                    )
                };
                if wait_rc == windows::Win32::Foundation::WAIT_OBJECT_0 {
                    let finish_res = {
                        let Ok(mut enc) = reaper_enc.lock() else {
                            break;
                        };
                        enc.finish_async_slot(job.slot_idx)
                    };
                    match finish_res {
                        Ok(packets) => {
                            reaper_post.handle_packets(
                                packets,
                                job.encode_started,
                                job.capture_started,
                                job.cap_delta_10us,
                                job.extra_flags,
                                job.do_idr,
                                job.wire_codec,
                                job.zero_copy,
                            );
                        }
                        Err(e) => {
                            reaper_post.handle_error("NVENC-Async", &e);
                        }
                    }
                } else {
                    if let Ok(mut enc) = reaper_enc.lock() {
                        enc.abort_async_slot(job.slot_idx);
                    }
                    reaper_post.handle_error(
                        "NVENC-Async",
                        &anyhow::anyhow!(
                            "NvencBitstreamReaper WaitForSingleObject failed/timed out: 0x{:x}",
                            wait_rc.0
                        ),
                    );
                }
            }
        })?)
}

/// C4-1: Computes resolution-adaptive `(enter_bytes, exit_bytes)` thresholds for WGC byte-fallback
/// static-desktop detection, scaling proportionally to `pixels / (1920 * 1080)` (clamped `0.5x..=4.0x`)
/// with a `2.5x` Schmitt Trigger hysteresis band (`exit = enter * 5 / 2`) so high-res virtual displays
/// (`2556x1179`, `1440P`, `4K` where static WGC deltas are 4–12 KB) never oscillate 36–91 fps.
fn adaptive_static_delta_thresholds(enc_w: u32, enc_h: u32) -> (usize, usize) {
    const BASE_1080P_PIXELS: f64 = (1920 * 1080) as f64;
    const BASE_ENTER_1080P_BYTES: f64 = 8_000.0;
    let pixels = (u64::from(enc_w.max(1)) * u64::from(enc_h.max(1))) as f64;
    let scale = (pixels / BASE_1080P_PIXELS).clamp(0.5, 4.0);
    let enter = (BASE_ENTER_1080P_BYTES * scale).round() as usize;
    let exit = (enter * 5) / 2;
    (enter, exit)
}

/// C4-1: Unified static-desktop gate supporting both:
/// 1. GPU 64x36 block-diff gating (1 clean post-motion settle frame, then immediate NVENC skip at
///    1–2 Hz keepalive; 0ms instant wakeup on `dirty_blocks >= 1` or any control/cursor event).
/// 2. Resolution-adaptive Schmitt Trigger hysteresis byte-fallback (when GPU diff is unavailable).
#[derive(Debug, Default)]
struct StaticDesktopGate {
    low_delta_since: Option<Instant>,
    in_static: bool,
    consecutive_zero_dirty: u32,
}

impl StaticDesktopGate {
    fn reset(&mut self) {
        self.low_delta_since = None;
        self.in_static = false;
        self.consecutive_zero_dirty = 0;
    }

    /// Evaluates GPU 64x36 dirty-block count. Returns `true` when consecutive zero-dirty frames
    /// confirm the desktop is truly static and NVENC encoding can be skipped until keepalive.
    fn evaluate_gpu_diff(&mut self, dirty_blocks: u32, force_active: bool) -> bool {
        if force_active || dirty_blocks > 0 {
            self.reset();
            return false;
        }
        self.consecutive_zero_dirty = self.consecutive_zero_dirty.saturating_add(1);
        if self.consecutive_zero_dirty >= 2 {
            self.in_static = true;
            true
        } else {
            false
        }
    }

    /// Evaluates GPU 64x36 dirty-block count alongside whether the sample came from exact
    /// synchronous readback (`was_static == true`) vs. 1-frame-lagged async ping-pong readback
    /// (`was_static == false`).
    ///
    /// Returns `(is_static, should_skip)` where `should_skip` is ONLY true when `was_static` was
    /// already `true` (so the current frame itself was synchronously confirmed to have 0 dirty
    /// blocks) and `!keepalive_due`. This guarantees the transition frame is never dropped due to
    /// 1-frame async ping-pong lag.
    fn evaluate_gpu_diff_and_skip(
        &mut self,
        was_static: bool,
        dirty_blocks: u32,
        force_active: bool,
        keepalive_due: bool,
    ) -> (bool, bool) {
        let is_static = self.evaluate_gpu_diff(dirty_blocks, force_active);
        let should_skip = was_static && is_static && !keepalive_due;
        (is_static, should_skip)
    }

    /// Fallback byte-based Schmitt Trigger hysteresis when GPU 64x36 diff is unavailable.
    /// Enters static after `delta_bytes <= enter_th` sustained for `>= 600ms` (with valid IDR),
    /// and remains static until `delta_bytes > exit_th` (`2.5 * enter_th`) or `force_active`.
    fn evaluate_bytes_hysteresis(
        &mut self,
        now: Instant,
        enc_w: u32,
        enc_h: u32,
        idr_bytes: usize,
        delta_bytes: usize,
        force_active: bool,
    ) -> bool {
        if force_active || idr_bytes < 4_000 {
            self.reset();
            return false;
        }
        let (enter_th, exit_th) = adaptive_static_delta_thresholds(enc_w, enc_h);
        if self.in_static {
            if delta_bytes > exit_th {
                self.reset();
                false
            } else {
                true
            }
        } else if delta_bytes > 0 && delta_bytes <= enter_th {
            let since = *self.low_delta_since.get_or_insert(now);
            if now.saturating_duration_since(since) >= Duration::from_millis(600) {
                self.in_static = true;
                true
            } else {
                false
            }
        } else {
            if delta_bytes > enter_th {
                self.low_delta_since = None;
            }
            false
        }
    }
}

/// C4-2: Single-Source-of-Truth frame cursor ownership decision.
/// Invariant: `cursor_omitted == (capturer_omits_cursor && !bake_cursor)` holds unconditionally,
/// so `FLAG_CURSOR_OMITTED` NEVER lies about whether the encoded video frame contains a cursor.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct FrameCursorOwnership {
    /// Whether Host should composite the cursor bitmap into the video frame before encoding.
    bake_cursor: bool,
    /// Whether the encoded video frame is guaranteed to contain NO cursor pixels
    /// (maps 1:1 to `FLAG_CURSOR_OMITTED` and `HostStatus.hw_cursor_omitted_active`).
    cursor_omitted: bool,
}

fn resolve_frame_cursor_ownership(
    draw_cursor: bool,
    hw_wanted: bool,
    capturer_omits_cursor: bool,
    hw_eligible: bool,
) -> FrameCursorOwnership {
    if !capturer_omits_cursor {
        // Capture backend (e.g. legacy Win10 WGC where SetIsCursorCaptureEnabled(false) failed)
        // already baked the OS cursor into the desktop texture. Never double-bake and NEVER lie
        // by setting FLAG_CURSOR_OMITTED.
        return FrameCursorOwnership {
            bake_cursor: false,
            cursor_omitted: false,
        };
    }
    if !draw_cursor {
        // Client explicitly hid the Host cursor (e.g. mobile virtual cursor / touch mode):
        // NEVER let oversize (>64x64) high-DPI cursors force-bake into the video frame!
        return FrameCursorOwnership {
            bake_cursor: false,
            cursor_omitted: true,
        };
    }
    if hw_wanted && hw_eligible {
        // R7 HW cursor passthrough active: omit from video, viewer draws HW sprite.
        FrameCursorOwnership {
            bake_cursor: false,
            cursor_omitted: true,
        }
    } else {
        // Viewer explicitly wants Host native cursor (`draw_cursor == true`) and HW sprite
        // passthrough is unavailable or cursor exceeds 64x64: bake into video and clear flag.
        FrameCursorOwnership {
            bake_cursor: true,
            cursor_omitted: false,
        }
    }
}

/// Phase 3A.3 (R12) + Phase 3B (R13/R14): Dedicated OS encode thread consuming from a 4-slot `VramInputRing`.
/// Keeps Capture thread D3D11 immediate context lock `< 0.3ms` while overlapping GPU color
/// conversion (`VideoProcessorBlt`, BT.709 Studio) and isolated Native NVENC ULL (or MF HEVC/AV1/H.264).
#[cfg(windows)]
struct VramEncodeWorker {
    ring: Arc<qlink_win_codec::vram_ring::VramInputRing>,
    hdr_converter: qlink_win_codec::gpu_convert::GpuConverter,
    slot_pool: Arc<AsyncSlotPool>,
    stop_local: Arc<AtomicBool>,
    needs_rebuild: Arc<AtomicBool>,
    vram_fatal: Arc<AtomicBool>,
    gpu_dirty_blocks: Arc<AtomicU32>,
    gpu_static_active: Arc<AtomicBool>,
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
        is_metered: bool,
        capture_reg: Arc<capture_registry::CaptureRegistry>,
        disp_key: u32,
        tier: capture_registry::RenditionTier,
        frame_seq: Arc<AtomicU32>,
        stop_global: Arc<AtomicBool>,
        force_idr: Arc<AtomicBool>,
        target_bitrate: Arc<AtomicU32>,
        target_fps_live: Arc<AtomicU32>,
        peer_max_fps_live: Arc<AtomicU32>,
        thermal_fps_cap_live: Arc<AtomicU32>,
        user_fps_epoch_live: Arc<AtomicU64>,
        headroom_fps_cap_live: Arc<AtomicU32>,
        target_min_qp: Arc<AtomicU32>,
        target_max_qp: Arc<AtomicU32>,
        tight_vbv_live: Arc<AtomicBool>,
        stream_state_tx: watch::Sender<ActiveStreamState>,
        pending_ltr_invalidate: Arc<std::sync::Mutex<std::collections::VecDeque<u64>>>,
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
        // Hybrid-GPU zero-copy handoff (AMD/Intel iGPU 300Hz panel -> NVIDIA RTX dGPU NVENC):
        // When encoder runs on a dedicated dGPU, transfer 1080p BGRA via DXGI `SHARED_NTHANDLE | KEYEDMUTEX`
        // and run `BGRA -> NV12` + NVENC 100% on the dGPU so the panel-owning iGPU NEVER executes
        // VideoProcessorBlt or blocking `Map(READ)` (zero 300Hz DWM stutter!).
        let mut cross_bridge: Option<qlink_win_codec::gpu_convert::CrossAdapterBridge> = None;
        let mut encode_gpu = if !encoder.is_zero_copy() {
            if let Some(enc_dev) = encoder.encoder_d3d11_device() {
                match (
                    qlink_win_codec::gpu_convert::CrossAdapterBridge::new(dev, &enc_dev, src_w, src_h),
                    qlink_win_codec::gpu_convert::GpuConverter::new_with_colorspace(
                        src_w,
                        src_h,
                        enc_w,
                        enc_h,
                        Some(&enc_dev),
                        color_mode,
                    ),
                ) {
                    (Ok(bridge), Ok(dgpu_conv)) => {
                        tracing::info!(
                            src = format!("{src_w}x{src_h}"),
                            enc = format!("{enc_w}x{enc_h}"),
                            encoder = %encoder.name(),
                            chroma_444 = encoder.is_chroma_444(),
                            "Hybrid-GPU DXGI Cross-Adapter zero-copy bridge active (iGPU <0.2ms copy -> dGPU NVENC)"
                        );
                        cross_bridge = Some(bridge);
                        dgpu_conv
                    }
                    (bridge_res, conv_res) => {
                        tracing::info!(
                            bridge_err = ?bridge_res.err(),
                            conv_err = ?conv_res.err(),
                            "Cross-adapter shared handle unavailable; using non-blocking DO_NOT_WAIT pipelined NV12 fallback"
                        );
                        if encoder.is_chroma_444() {
                            // Cross-adapter 4:4:4 requires a dGPU BGRA surface via CrossAdapterBridge;
                            // gracefully reopen in 4:2:0 so we never feed an iGPU texture into a dGPU encoder.
                            if let Ok((enc420, _)) = open_negotiated_video_encoder(
                                want_codec,
                                enc_w,
                                enc_h,
                                cur_fps,
                                bitrate_kbps,
                                prefer_hw,
                                Some(dev),
                                allow_sw_fallback,
                                false,
                                is_lan,
                            ) {
                                encoder = enc420;
                            }
                        }
                        qlink_win_codec::gpu_convert::GpuConverter::new_with_colorspace(
                            src_w,
                            src_h,
                            enc_w,
                            enc_h,
                            Some(dev),
                            color_mode,
                        )?
                    }
                }
            } else {
                qlink_win_codec::gpu_convert::GpuConverter::new_with_colorspace(
                    src_w,
                    src_h,
                    enc_w,
                    enc_h,
                    Some(dev),
                    color_mode,
                )?
            }
        } else {
            qlink_win_codec::gpu_convert::GpuConverter::new_with_colorspace(
                src_w,
                src_h,
                enc_w,
                enc_h,
                Some(dev),
                color_mode,
            )?
        };
        let active_codec = encoder.codec();
        let active_is_hw = encoder.is_hardware();
        let instant_bitrate_reconfig = encoder.supports_instant_bitrate_reconfigure();
        let chroma_444_active = encoder.is_chroma_444();
        let encoder_name = match encode_gpu.super_res_label() {
            Some(sr) => format!("{} + {}", encoder.name(), sr),
            None => encoder.name().to_string(),
        };
        let zero_copy_active = encoder.is_zero_copy() || cross_bridge.is_some();
        let codec_label = if chroma_444_active {
            "HEVC 4:4:4".to_string()
        } else {
            active_codec.label().to_string()
        };
        headroom_fps_cap_live.store(0, Ordering::Release);
        let init_fps_eff = effective_fps_cap(
            cur_fps,
            peer_max_fps_live.load(Ordering::Acquire),
            thermal_fps_cap_live.load(Ordering::Acquire),
        );
        let init_state = ActiveStreamState {
            fps: applied_fps.min(init_fps_eff),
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
        let gpu_dirty_blocks = Arc::new(AtomicU32::new(u32::MAX));
        let gpu_static_active = Arc::new(AtomicBool::new(false));
        let pending_resize: Arc<std::sync::Mutex<Option<(u32, u32, u32, u32)>>> =
            Arc::new(std::sync::Mutex::new(None));
        let can_hot_resize = instant_bitrate_reconfig && !chroma_444_active;
        let slot_pool = AsyncSlotPool::new(qlink_win_codec::nvenc::NVENC_ASYNC_SLOTS);
        encoder.set_external_async_reaper(true);
        let encoder_shared: Arc<std::sync::Mutex<Box<dyn qlink_win_codec::codec::VideoEncoder>>> =
            Arc::new(std::sync::Mutex::new(encoder));
        let post_ctx = Arc::new(PostEncodeFanoutCtx {
            state: std::sync::Mutex::new(PostEncodeState {
                wait_idr_after_drop: false,
                consecutive_encode_errors: 0,
                consecutive_empty_zero_copy: 0,
                last_seen_user_fps_epoch: user_fps_epoch_live.load(Ordering::Acquire),
                enc_ewma_ms: 0.0,
                enc_overload_since: None,
                enc_recovery_since: None,
                guard_saved_fps: None,
                last_guard_applied_fps: None,
                last_enc_guard_step: Instant::now() - Duration::from_secs(10),
                cur_enc_fps: init_fps_eff,
            }),
            fallback_to_mf_requested: AtomicBool::new(false),
            disable_zero_copy_requested: AtomicBool::new(false),
            capture_reg,
            disp_key,
            tier,
            frame_seq,
            force_idr: force_idr.clone(),
            target_fps_live: target_fps_live.clone(),
            peer_max_fps_live: peer_max_fps_live.clone(),
            thermal_fps_cap_live: thermal_fps_cap_live.clone(),
            user_fps_epoch_live,
            headroom_fps_cap_live: headroom_fps_cap_live.clone(),
            stream_state_tx: stream_state_tx.clone(),
            instant_bitrate_reconfig,
            applied_fps,
        });

        let reap_queue: Arc<(std::sync::Mutex<std::collections::VecDeque<ReapJob>>, std::sync::Condvar)> =
            Arc::new((
                std::sync::Mutex::new(std::collections::VecDeque::with_capacity(4)),
                std::sync::Condvar::new(),
            ));
        let stop_reaper = Arc::new(AtomicBool::new(false));

        let mut reaper_handle = Some(spawn_nvenc_bitstream_reaper(
            encoder_shared.clone(),
            slot_pool.clone(),
            post_ctx.clone(),
            reap_queue.clone(),
            stop_reaper.clone(),
        )?);

        let ring_for_enc = ring.clone();
        let stop_local_for_enc = stop_local.clone();
        let needs_rebuild_for_enc = needs_rebuild.clone();
        let vram_fatal_for_enc = vram_fatal.clone();
        let gpu_dirty_blocks_for_enc = gpu_dirty_blocks.clone();
        let gpu_static_active_for_enc = gpu_static_active.clone();
        let pending_resize_for_enc = pending_resize.clone();
        let slot_pool_for_enc = slot_pool.clone();

        let handle = std::thread::Builder::new()
            .name("qlink-win-encode".into())
            .spawn(move || {
                // Register with MMCSS "Games" (below "Pro Audio" so `audiodg.exe` / audio threads keep priority).
                let _mmcss_guard = qlink_win_codec::timer::MmcssGuard::enter("Games");
                let mut gpu_nv12 = Vec::new();
                let mut cur_enc_w = enc_w;
                let mut cur_enc_h = enc_h;
                let mut cur_enc_fps = init_fps_eff;
                let mut last_bitrate = bitrate_kbps;
                let mut last_min_qp = target_min_qp.load(Ordering::Relaxed);
                let mut last_max_qp = target_max_qp.load(Ordering::Relaxed);
                // Hardware is created with normal VBV. Do not mark the requested
                // tight mode as applied until set_rate_and_qp has accepted it.
                let mut last_tight_vbv = false;
                let mut last_enc_fps = init_fps_eff;
                let mut last_rc_fps = init_fps_eff;
                let mut actual_fps_win_start = Instant::now();
                let mut actual_fps_win_frames: u32 = 0;
                let mut measured_rc_fps: u32 = init_fps_eff;
                let mut last_bitrate_rebuild = Instant::now() - Duration::from_secs(5);
                let mut async_tag_seq: u64 = 0;
                let mut gpu_static_gate = StaticDesktopGate::default();
                let mut has_encoded_any_frame = false;
                let mut last_encoded_at = Instant::now() - Duration::from_secs(2);
                let mut last_encoded_cursor_sig: Option<(i32, i32, u32, u32, usize)> = None;
                let mut last_encoded_extra_flags: u8 = 0;
                let gpu_keepalive_iv = if !is_lan || is_metered {
                    Duration::from_millis(1000)
                } else {
                    Duration::from_millis(500)
                };

                while !stop_global.load(Ordering::Relaxed)
                    && !stop_local_for_enc.load(Ordering::Relaxed)
                {
                    if post_ctx.disable_zero_copy_requested.swap(false, Ordering::AcqRel) {
                        slot_pool_for_enc.drain_all();
                        if let Ok(mut enc) = encoder_shared.lock() {
                            tracing::warn!(
                                encoder = %enc.name(),
                                "Zero-copy encode produced 12 consecutive empty outputs; switching to compact NV12 readback"
                            );
                            enc.disable_zero_copy();
                        }
                    }
                    if post_ctx.fallback_to_mf_requested.swap(false, Ordering::AcqRel) {
                        slot_pool_for_enc.drain_all();
                        let br_now = target_bitrate.load(Ordering::Relaxed);
                        tracing::warn!(
                            "Async encoder failed 3x consecutively; falling back to software H.264 MFT"
                        );
                        if let Ok(fallback_enc) = qlink_win_codec::mf_h264::MfH264Encoder::new(
                            cur_enc_w,
                            cur_enc_h,
                            cur_fps,
                            br_now,
                            false,
                        ) {
                            let fb_fps = fallback_enc.fps.min(cur_fps);
                            let st = ActiveStreamState {
                                fps: fb_fps,
                                bitrate_kbps: br_now,
                                width: cur_enc_w,
                                height: cur_enc_h,
                                encoder_name: fallback_enc.name.clone(),
                                encoder_hw: fallback_enc.is_hardware,
                                codec_name: fallback_enc.codec.label().to_string(),
                            };
                            if let Ok(mut enc) = encoder_shared.lock() {
                                *enc = Box::new(fallback_enc);
                            }
                            last_bitrate = br_now;
                            force_idr.store(true, Ordering::Release);
                            if *stream_state_tx.borrow() != st {
                                let _ = stream_state_tx.send(st);
                            }
                        }
                    }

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
                        // 先排空全部在飞异步槽（未持有 session_lock），再安全热重配分辨率。
                        slot_pool_for_enc.drain_all();
                        let d3d_dev = encode_gpu.device().clone();
                        let new_min_qp = target_min_qp.load(Ordering::Relaxed).clamp(1, 46);
                        let new_max_qp = target_max_qp.load(Ordering::Relaxed).clamp(new_min_qp, 51);
                        let new_gpu_res = qlink_win_codec::gpu_convert::GpuConverter::new_with_colorspace(
                            src_w,
                            src_h,
                            new_w,
                            new_h,
                            Some(&d3d_dev),
                            color_mode,
                        );
                        let reconf_res = encoder_shared.lock().ok().and_then(|mut enc| {
                            if enc.reconfigure_resolution(new_w, new_h, new_br, new_min_qp, new_max_qp) {
                                Some((enc.name().to_string(), enc.is_hardware(), enc.codec().label().to_string()))
                            } else {
                                None
                            }
                        });
                        match (new_gpu_res, reconf_res) {
                            (Ok(new_gpu), Some((enc_name_raw, enc_hw, codec_lbl))) => {
                                encode_gpu = new_gpu;
                                gpu_static_gate.reset();
                                has_encoded_any_frame = false;
                                gpu_dirty_blocks_for_enc.store(u32::MAX, Ordering::Release);
                                gpu_static_active_for_enc.store(false, Ordering::Release);
                                cur_enc_w = new_w;
                                cur_enc_h = new_h;
                                cur_enc_fps = new_fps;
                                last_bitrate = new_br;
                                last_min_qp = new_min_qp;
                                last_max_qp = new_max_qp;
                                last_enc_fps = new_fps;
                                if let Ok(mut pst) = post_ctx.state.lock() {
                                    pst.reset_ewma_on_resize(new_fps);
                                }
                                headroom_fps_cap_live.store(0, Ordering::Release);
                                let rep_fps = if instant_bitrate_reconfig {
                                    cur_enc_fps
                                } else {
                                    applied_fps.min(cur_enc_fps)
                                };
                                let enc_label = match encode_gpu.super_res_label() {
                                    Some(sr) => format!("{enc_name_raw} + {sr}"),
                                    None => enc_name_raw,
                                };
                                let st = ActiveStreamState {
                                    fps: rep_fps,
                                    bitrate_kbps: new_br,
                                    width: cur_enc_w,
                                    height: cur_enc_h,
                                    encoder_name: enc_label,
                                    encoder_hw: enc_hw,
                                    codec_name: codec_lbl,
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

                    let raw_live_fps = target_fps_live.load(Ordering::Relaxed);
                    let live_fps = effective_fps_with_headroom(
                        raw_live_fps,
                        peer_max_fps_live.load(Ordering::Acquire),
                        thermal_fps_cap_live.load(Ordering::Acquire),
                        headroom_fps_cap_live.load(Ordering::Acquire),
                    );
                    if live_fps != cur_enc_fps {
                        cur_enc_fps = live_fps;
                        if let Ok(mut pst) = post_ctx.state.lock() {
                            pst.cur_enc_fps = cur_enc_fps;
                        }
                    }

                    // Anchor NVENC RC framerate strictly to target `cur_enc_fps` instead of volatile
                    // `measured_rc_fps`: feeding temporary congestion-induced 15-30fps back into
                    // `frameRateNum` inflated per-frame byte budget 3-6x and triggered `drain_all +
                    // resetEncoder|forceIDR` storms!
                    let _ = (&mut actual_fps_win_start, &mut actual_fps_win_frames, &mut measured_rc_fps);
                    let rc_fps = cur_enc_fps.clamp(15, 240);

                    let new_br = target_bitrate.load(Ordering::Relaxed);
                    let new_min_qp = target_min_qp.load(Ordering::Relaxed).clamp(1, 46);
                    let new_max_qp = target_max_qp.load(Ordering::Relaxed).clamp(new_min_qp, 51);
                    let new_tight_vbv = tight_vbv_live.load(Ordering::Relaxed);
                    let (instant, slice_needs_sync) = encoder_shared
                        .lock()
                        .map(|e| (e.supports_instant_bitrate_reconfigure(), e.needs_slice_reconfigure()))
                        .unwrap_or((false, false));
                    if slice_needs_sync
                        || should_reconf_rate_and_qp(
                            instant,
                            new_br,
                            last_bitrate,
                            new_min_qp,
                            last_min_qp,
                            new_max_qp,
                            last_max_qp,
                            cur_enc_fps,
                            last_enc_fps,
                            rc_fps,
                            last_rc_fps,
                            new_tight_vbv,
                            last_tight_vbv,
                        )
                    {
                        // 先在 encoder_shared 锁外排空所有 Reaper 在飞帧，再短暂持锁更新码率/QP/切片。
                        slot_pool_for_enc.drain_all();
                        let br_changed = new_br != last_bitrate;
                        let (accepted, enc_info, drained_after_rc) = {
                            let Ok(mut enc) = encoder_shared.lock() else {
                                break;
                            };
                            let ok = enc.set_rate_and_qp(
                                new_br,
                                new_min_qp,
                                new_max_qp,
                                rc_fps,
                                new_tight_vbv,
                            );
                            let drained = enc.take_drained_async_outputs();
                            let info = (
                                enc.name().to_string(),
                                enc.is_hardware(),
                                if enc.is_chroma_444() {
                                    "HEVC 4:4:4".to_string()
                                } else {
                                    enc.codec().label().to_string()
                                },
                                enc.codec().to_wire_u8(),
                                enc.is_zero_copy(),
                            );
                            (ok, info, drained)
                        };
                        for (_, d_pkts) in drained_after_rc {
                            post_ctx.handle_packets(
                                d_pkts,
                                Instant::now(),
                                slot.meta.capture_started,
                                slot.meta.cap_delta_10us,
                                slot.meta.extra_flags,
                                false,
                                enc_info.3,
                                enc_info.4,
                            );
                        }
                        let delta_ratio = new_br.abs_diff(last_bitrate) as f32
                            / last_bitrate.max(1) as f32;
                        let need_mf_rebuild = !accepted
                            || (br_changed
                                && !instant
                                && delta_ratio >= 0.15
                                && last_bitrate_rebuild.elapsed() >= Duration::from_millis(1500));
                        if accepted || need_mf_rebuild {
                            last_bitrate = new_br;
                            last_min_qp = new_min_qp;
                            last_max_qp = new_max_qp;
                            last_enc_fps = cur_enc_fps;
                            last_rc_fps = rc_fps;
                            last_tight_vbv = new_tight_vbv;
                        }
                        if need_mf_rebuild {
                            last_bitrate_rebuild = Instant::now();
                            needs_rebuild_for_enc.store(true, Ordering::Release);
                        } else {
                            let rep_fps = if instant {
                                cur_enc_fps
                            } else {
                                applied_fps.min(cur_enc_fps)
                            };
                            let enc_label = match encode_gpu.super_res_label() {
                                Some(sr) => format!("{} + {}", enc_info.0, sr),
                                None => enc_info.0,
                            };
                            let st = ActiveStreamState {
                                fps: rep_fps,
                                bitrate_kbps: new_br,
                                width: cur_enc_w,
                                height: cur_enc_h,
                                encoder_name: enc_label,
                                encoder_hw: enc_info.1,
                                codec_name: enc_info.2,
                            };
                            if *stream_state_tx.borrow() != st {
                                let _ = stream_state_tx.send(st);
                            }
                        }
                    }

                    let cleared_idr = force_idr.swap(false, Ordering::AcqRel);
                    let mut ltr_fallback_idr = false;
                    let mut ltr_invalidated_ok = false;
                    let pending_bad_ts = pending_ltr_invalidate
                        .lock()
                        .ok()
                        .and_then(|mut q| q.pop_front());
                    if let Some(bad_ts) = pending_bad_ts {
                        let single_viewer = post_ctx.capture_reg.total_subscriber_count() <= 1;
                        if single_viewer && !qlink_win_codec::nvenc::is_ltr_disabled() {
                            slot_pool_for_enc.drain_all();
                            let (ok, drained_after_ltr) = encoder_shared
                                .lock()
                                .ok()
                                .map(|mut enc| {
                                    let res = enc.supports_ltr() && enc.invalidate_ref_frame(bad_ts);
                                    let drained = enc.take_drained_async_outputs();
                                    let wc = enc.codec().to_wire_u8();
                                    let zc = enc.is_zero_copy();
                                    (res, (drained, wc, zc))
                                })
                                .unwrap_or((false, (Vec::new(), 1, false)));
                            for (_, d_pkts) in drained_after_ltr.0 {
                                post_ctx.handle_packets(
                                    d_pkts,
                                    Instant::now(),
                                    slot.meta.capture_started,
                                    slot.meta.cap_delta_10us,
                                    slot.meta.extra_flags,
                                    false,
                                    drained_after_ltr.1,
                                    drained_after_ltr.2,
                                );
                            }
                            if ok {
                                ltr_invalidated_ok = true;
                            } else {
                                ltr_fallback_idr = true;
                            }
                        } else {
                            ltr_fallback_idr = true;
                        }
                    }
                    let wait_idr = post_ctx
                        .state
                        .lock()
                        .map(|s| s.wait_idr_after_drop)
                        .unwrap_or(false);
                    let do_idr = slot.meta.force_idr || cleared_idr || wait_idr || ltr_fallback_idr;
                    let capture_started = slot.meta.capture_started;
                    let cap_delta_10us = slot.meta.cap_delta_10us;
                    let slot_dirty_rects = slot.meta.dirty_rects;
                    let slot_dirty_count = (slot.meta.dirty_rect_count as usize)
                        .min(qlink_win_codec::vram_ring::MAX_SLOT_DIRTY_RECTS);
                    let slot_dirty_src = (slot.meta.dirty_src_w, slot.meta.dirty_src_h);
                    let mut extra_flags = slot.meta.extra_flags;
                    if ltr_invalidated_ok && !do_idr {
                        extra_flags |= qlink_proto::media::FLAG_LTR_RECOVERY;
                    }
                    // 在 encoder_shared 锁外快照本帧 `QLINK_DISABLE_NVENC_ASYNC` 状态，
                    // 该帧后续不再重复采样引发半途状态翻脸。
                    let async_disabled_snapshot = qlink_win_codec::nvenc::is_nvenc_async_disabled();
                    let (enc_async_hw, enc_is_444, enc_is_ir, enc_is_zero_copy, wire_codec, enc_label_err) = {
                        let Ok(enc) = encoder_shared.lock() else {
                            break;
                        };
                        (
                            enc.is_async_initialized_hw(),
                            enc.is_chroma_444(),
                            enc.is_intra_refresh_active(),
                            enc.is_zero_copy(),
                            enc.codec().to_wire_u8(),
                            enc.codec().label().to_string(),
                        )
                    };
                    let use_async = enc_async_hw && !async_disabled_snapshot;
                    if enc_is_444 {
                        extra_flags |= qlink_proto::media::FLAG_CHROMA_444;
                    }
                    if enc_is_ir {
                        extra_flags |= qlink_proto::media::FLAG_INTRA_REFRESH;
                    }
                    let encode_started = Instant::now();
                    let cur_cursor_sig: Option<(i32, i32, u32, u32, usize)> =
                        if slot.meta.cursor_baked_needed {
                            slot.meta
                                .cursor_patch
                                .as_ref()
                                .map(|(x, y, w, h, buf)| (*x, *y, *w, *h, Arc::as_ptr(buf) as *const u8 as usize))
                        } else {
                            None
                        };
                    let force_encode = !has_encoded_any_frame
                        || do_idr
                        || ltr_invalidated_ok
                        || cur_cursor_sig != last_encoded_cursor_sig
                        || extra_flags != last_encoded_extra_flags;
                    // Leave 25ms jitter margin so Capture `last_emit` keepalives are never dropped
                    // by encode-side `last_encoded_at` slightly lagging capture timestamp.
                    let gpu_keepalive_due = last_encoded_at.elapsed()
                        >= gpu_keepalive_iv.saturating_sub(Duration::from_millis(25));

                    #[allow(clippy::too_many_arguments)]
                    let teardown_cross_bridge = |reason: &str,
                                                 err: &anyhow::Error,
                                                 cross_bridge: &mut Option<qlink_win_codec::gpu_convert::CrossAdapterBridge>,
                                                 gpu_static_gate: &mut StaticDesktopGate,
                                                 has_encoded_any_frame: &mut bool,
                                                 encode_gpu: &mut qlink_win_codec::gpu_convert::GpuConverter|
                     -> bool {
                        tracing::warn!(error = %err, "{reason}");
                        *cross_bridge = None;
                        gpu_static_gate.reset();
                        *has_encoded_any_frame = false;
                        encode_gpu.reset_frame_diff_history();
                        gpu_dirty_blocks_for_enc.store(u32::MAX, Ordering::Relaxed);
                        gpu_static_active_for_enc.store(false, Ordering::Relaxed);
                        match qlink_win_codec::gpu_convert::GpuConverter::new_with_colorspace(
                            src_w,
                            src_h,
                            cur_enc_w,
                            cur_enc_h,
                            Some(ring_for_enc.device()),
                            color_mode,
                        ) {
                            Ok(igpu_conv) => {
                                *encode_gpu = igpu_conv;
                                true
                            }
                            Err(conv_err) => {
                                tracing::error!(
                                    error = %conv_err,
                                    "Failed to recreate iGPU GpuConverter after cross-adapter teardown; aborting VRAM worker to prevent cross-device texture mismatch"
                                );
                                vram_fatal_for_enc.store(true, Ordering::Release);
                                false
                            }
                        }
                    };

                    // C4-1: Same-GPU 64x36 VRAM block-diff static gate (runs BEFORE NVENC slot
                    // reservation / VideoProcessorBlt / NVENC encode). Uses non-blocking ping-pong
                    // in active motion (!was_static) and exact sync readback in static mode (0ms wakeup).
                    if cross_bridge.is_none() {
                        if let Some((f, v)) = slot.fence_sync() {
                            encode_gpu.wait_gpu_fence(f, v);
                        }
                        let was_static = gpu_static_gate.in_static;
                        match encode_gpu.detect_frame_diff_64x36(
                            slot.texture(),
                            qlink_win_codec::gpu_convert::DEFAULT_FRAME_DIFF_DEADBAND,
                            !was_static,
                        ) {
                            Ok(dirty_opt) => {
                                let dirty_blocks = dirty_opt.unwrap_or(1);
                                gpu_dirty_blocks_for_enc.store(dirty_blocks, Ordering::Release);
                                let (is_static, should_skip) = gpu_static_gate
                                    .evaluate_gpu_diff_and_skip(
                                        was_static,
                                        dirty_blocks,
                                        force_encode,
                                        gpu_keepalive_due,
                                    );
                                gpu_static_active_for_enc
                                    .store(was_static && is_static, Ordering::Release);
                                if should_skip {
                                    drop(slot);
                                    continue;
                                }
                            }
                            Err(_) => {
                                gpu_dirty_blocks_for_enc.store(u32::MAX, Ordering::Release);
                                gpu_static_active_for_enc.store(false, Ordering::Release);
                            }
                        }
                    }

                    // Node B2：4:4:4 / 跨卡 dgpu_bgra 路径或非异步路径始终先排空并走帧级同步编码（Interface A）。
                    if use_async && !enc_is_444 && (cross_bridge.is_some() || enc_is_zero_copy) {
                        // 硬约束：必须在调用 `GpuConverter::render_*` 之前先等待/预占空闲 NVENC 异步槽！
                        let Some(permit) =
                            slot_pool_for_enc.reserve_slot(&stop_local_for_enc, &stop_global)
                        else {
                            drop(slot);
                            break;
                        };

                        // B1: 在同设备或跨卡桥接路径上将 `VramInputRing` 生产者围栏同步至 GPU 端队列。
                        if let Some((f, v)) = slot.fence_sync() {
                            encode_gpu.wait_gpu_fence(f, v);
                        }
                        if let Some(ref bridge) = cross_bridge {
                            slot.wait_on_context(bridge.src_context());
                        }

                        let cursor_opt = if slot.meta.cursor_baked_needed {
                            slot.meta
                                .cursor_patch
                                .as_ref()
                                .map(|(x, y, w, h, buf)| (*x, *y, *w, *h, buf.as_ref()))
                        } else {
                            None
                        };

                        let mut cross_static_skipped = false;
                        let mut cross_teardown_fatal = false;
                        let nv12_res = if let Some(ref bridge) = cross_bridge {
                            let r = bridge.with_transferred_bgra(slot.texture(), |dgpu_bgra| {
                                let was_static = gpu_static_gate.in_static;
                                match encode_gpu.detect_frame_diff_64x36(
                                    dgpu_bgra,
                                    qlink_win_codec::gpu_convert::DEFAULT_FRAME_DIFF_DEADBAND,
                                    !was_static,
                                ) {
                                    Ok(dirty_opt) => {
                                        let dirty_blocks = dirty_opt.unwrap_or(1);
                                        gpu_dirty_blocks_for_enc
                                            .store(dirty_blocks, Ordering::Release);
                                        let (is_static, should_skip) = gpu_static_gate
                                            .evaluate_gpu_diff_and_skip(
                                                was_static,
                                                dirty_blocks,
                                                force_encode,
                                                gpu_keepalive_due,
                                            );
                                        gpu_static_active_for_enc
                                            .store(was_static && is_static, Ordering::Release);
                                        if should_skip {
                                            cross_static_skipped = true;
                                            return Ok(None);
                                        }
                                    }
                                    Err(_) => {
                                        gpu_dirty_blocks_for_enc
                                            .store(u32::MAX, Ordering::Release);
                                        gpu_static_active_for_enc
                                            .store(false, Ordering::Release);
                                    }
                                }
                                encode_gpu
                                    .render_bgra_texture_to_nv12_surface(dgpu_bgra, cursor_opt)
                                    .map(Some)
                            });
                            drop(slot);
                            if let Err(ref e) = r {
                                if !teardown_cross_bridge(
                                    "Cross-adapter DXGI shared transfer failed; switching to non-blocking pipelined readback",
                                    e,
                                    &mut cross_bridge,
                                    &mut gpu_static_gate,
                                    &mut has_encoded_any_frame,
                                    &mut encode_gpu,
                                ) {
                                    cross_teardown_fatal = true;
                                }
                            }
                            r
                        } else {
                            let r = encode_gpu
                                .render_bgra_texture_to_nv12_surface(slot.texture(), cursor_opt)
                                .map(Some);
                            drop(slot);
                            if let Err(ref e) = r {
                                tracing::warn!(error = %e, "GPU VideoProcessor render failed in async encode thread");
                                vram_fatal_for_enc.store(true, Ordering::Release);
                            }
                            r
                        };

                        if cross_teardown_fatal {
                            drop(permit);
                            break;
                        }
                        if cross_static_skipped {
                            drop(permit);
                            continue;
                        }

                        match nv12_res {
                            Ok(Some(nv12_tex)) => {
                                async_tag_seq = async_tag_seq.wrapping_add(1);
                                let submit_res = {
                                    let Ok(mut enc) = encoder_shared.lock() else {
                                        break;
                                    };
                                    enc.set_next_frame_dirty_rects(
                                        &slot_dirty_rects[..slot_dirty_count],
                                        slot_dirty_src.0,
                                        slot_dirty_src.1,
                                    );
                                    enc.submit_d3d11_async(&nv12_tex, do_idr, async_tag_seq)
                                };
                                match submit_res {
                                    Ok(qlink_win_codec::codec::AsyncSubmitOutcome::Pending {
                                        slot_idx,
                                        event_handle,
                                        reaped,
                                        ..
                                    }) => {
                                        has_encoded_any_frame = true;
                                        last_encoded_at = Instant::now();
                                        last_encoded_cursor_sig = cur_cursor_sig;
                                        last_encoded_extra_flags = extra_flags;
                                        if let Some((_, r_pkts)) = reaped {
                                            post_ctx.handle_packets(
                                                r_pkts,
                                                encode_started,
                                                capture_started,
                                                cap_delta_10us,
                                                extra_flags,
                                                do_idr,
                                                wire_codec,
                                                enc_is_zero_copy,
                                            );
                                        }
                                        let (ref lock, ref cv) = *reap_queue;
                                        if let Ok(mut q) = lock.lock() {
                                            permit.disarm();
                                            q.push_back(ReapJob {
                                                slot_idx,
                                                event_handle,
                                                encode_started,
                                                capture_started,
                                                cap_delta_10us,
                                                extra_flags,
                                                do_idr,
                                                wire_codec,
                                                zero_copy: enc_is_zero_copy,
                                            });
                                            cv.notify_one();
                                        } else {
                                            drop(permit);
                                        }
                                    }
                                    Ok(qlink_win_codec::codec::AsyncSubmitOutcome::Immediate(packets)) => {
                                        drop(permit);
                                        if !packets.is_empty() {
                                            has_encoded_any_frame = true;
                                            last_encoded_at = Instant::now();
                                            last_encoded_cursor_sig = cur_cursor_sig;
                                            last_encoded_extra_flags = extra_flags;
                                        }
                                        post_ctx.handle_packets(
                                            packets,
                                            encode_started,
                                            capture_started,
                                            cap_delta_10us,
                                            extra_flags,
                                            do_idr,
                                            wire_codec,
                                            enc_is_zero_copy,
                                        );
                                    }
                                    Ok(qlink_win_codec::codec::AsyncSubmitOutcome::NeedMoreInput) => {
                                        drop(permit);
                                    }
                                    Err(e) => {
                                        drop(permit);
                                        let mut teardown_fatal = false;
                                        if cross_bridge.is_some()
                                            && !teardown_cross_bridge(
                                                "Cross-adapter dGPU zero-copy async encode failed; switching to non-blocking pipelined readback",
                                                &e,
                                                &mut cross_bridge,
                                                &mut gpu_static_gate,
                                                &mut has_encoded_any_frame,
                                                &mut encode_gpu,
                                            )
                                        {
                                            teardown_fatal = true;
                                        }
                                        post_ctx.handle_error(&enc_label_err, &e);
                                        if teardown_fatal {
                                            break;
                                        }
                                    }
                                }
                            }
                            Ok(None) => {
                                drop(permit);
                            }
                            Err(e) => {
                                drop(permit);
                                post_ctx.handle_error(&enc_label_err, &e);
                            }
                        }
                        continue;
                    }

                    // 同步安全回退路径（4:4:4 经 CrossAdapterBridge 直送 dgpu_bgra / QLINK_DISABLE_NVENC_ASYNC=1 / MF）：
                    if slot_pool_for_enc.in_flight_count() > 0 {
                        slot_pool_for_enc.drain_all();
                    }
                    if let Some((f, v)) = slot.fence_sync() {
                        encode_gpu.wait_gpu_fence(f, v);
                    }
                    if let Some(ref bridge) = cross_bridge {
                        slot.wait_on_context(bridge.src_context());
                    }

                    let mut sync_cross_static_skipped = false;
                    let mut sync_cross_teardown_fatal = false;
                    let encode_res = if enc_is_444 {
                        let res = if let Some(ref bridge) = cross_bridge {
                            bridge.with_transferred_bgra(slot.texture(), |dgpu_bgra| {
                                let was_static = gpu_static_gate.in_static;
                                match encode_gpu.detect_frame_diff_64x36(
                                    dgpu_bgra,
                                    qlink_win_codec::gpu_convert::DEFAULT_FRAME_DIFF_DEADBAND,
                                    !was_static,
                                ) {
                                    Ok(dirty_opt) => {
                                        let dirty_blocks = dirty_opt.unwrap_or(1);
                                        gpu_dirty_blocks_for_enc
                                            .store(dirty_blocks, Ordering::Release);
                                        let (is_static, should_skip) = gpu_static_gate
                                            .evaluate_gpu_diff_and_skip(
                                                was_static,
                                                dirty_blocks,
                                                force_encode,
                                                gpu_keepalive_due,
                                            );
                                        gpu_static_active_for_enc
                                            .store(was_static && is_static, Ordering::Release);
                                        if should_skip {
                                            sync_cross_static_skipped = true;
                                            return Ok(Vec::new());
                                        }
                                    }
                                    Err(_) => {
                                        gpu_dirty_blocks_for_enc
                                            .store(u32::MAX, Ordering::Release);
                                        gpu_static_active_for_enc
                                            .store(false, Ordering::Release);
                                    }
                                }
                                let mut enc = encoder_shared
                                    .lock()
                                    .map_err(|_| anyhow::anyhow!("encoder mutex poisoned"))?;
                                enc.set_next_frame_dirty_rects(
                                    &slot_dirty_rects[..slot_dirty_count],
                                    slot_dirty_src.0,
                                    slot_dirty_src.1,
                                );
                                enc.encode_bgra_d3d11_texture(dgpu_bgra, do_idr)
                            })
                        } else {
                            encoder_shared
                                .lock()
                                .map_err(|_| anyhow::anyhow!("encoder mutex poisoned"))
                                .and_then(|mut enc| {
                                    enc.set_next_frame_dirty_rects(
                                        &slot_dirty_rects[..slot_dirty_count],
                                        slot_dirty_src.0,
                                        slot_dirty_src.1,
                                    );
                                    enc.encode_bgra_d3d11_texture(slot.texture(), do_idr)
                                })
                        };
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
                        if let Some(ref bridge) = cross_bridge {
                            let xfer_res = bridge.with_transferred_bgra(slot.texture(), |dgpu_bgra| {
                                let was_static = gpu_static_gate.in_static;
                                match encode_gpu.detect_frame_diff_64x36(
                                    dgpu_bgra,
                                    qlink_win_codec::gpu_convert::DEFAULT_FRAME_DIFF_DEADBAND,
                                    !was_static,
                                ) {
                                    Ok(dirty_opt) => {
                                        let dirty_blocks = dirty_opt.unwrap_or(1);
                                        gpu_dirty_blocks_for_enc
                                            .store(dirty_blocks, Ordering::Release);
                                        let (is_static, should_skip) = gpu_static_gate
                                            .evaluate_gpu_diff_and_skip(
                                                was_static,
                                                dirty_blocks,
                                                force_encode,
                                                gpu_keepalive_due,
                                            );
                                        gpu_static_active_for_enc
                                            .store(was_static && is_static, Ordering::Release);
                                        if should_skip {
                                            sync_cross_static_skipped = true;
                                            return Ok(None);
                                        }
                                    }
                                    Err(_) => {
                                        gpu_dirty_blocks_for_enc
                                            .store(u32::MAX, Ordering::Release);
                                        gpu_static_active_for_enc
                                            .store(false, Ordering::Release);
                                    }
                                }
                                encode_gpu
                                    .render_bgra_texture_to_nv12_surface(dgpu_bgra, cursor_opt)
                                    .map(Some)
                            });
                            drop(slot);
                            match xfer_res {
                                Ok(None) => Ok(Vec::new()),
                                Ok(Some(dgpu_nv12)) => {
                                    let enc_res = encoder_shared
                                        .lock()
                                        .map_err(|_| anyhow::anyhow!("encoder mutex poisoned"))
                                        .and_then(|mut enc| {
                                            enc.set_next_frame_dirty_rects(
                                                &slot_dirty_rects[..slot_dirty_count],
                                                slot_dirty_src.0,
                                                slot_dirty_src.1,
                                            );
                                            enc.encode_d3d11_texture(&dgpu_nv12, do_idr)
                                        });
                                    if let Err(ref e) = enc_res {
                                        if !teardown_cross_bridge(
                                            "Cross-adapter dGPU zero-copy encode failed; switching to non-blocking pipelined readback",
                                            e,
                                            &mut cross_bridge,
                                            &mut gpu_static_gate,
                                            &mut has_encoded_any_frame,
                                            &mut encode_gpu,
                                        ) {
                                            sync_cross_teardown_fatal = true;
                                        }
                                    }
                                    enc_res
                                }
                                Err(e) => {
                                    if !teardown_cross_bridge(
                                        "Cross-adapter DXGI shared transfer failed; switching to non-blocking pipelined readback",
                                        &e,
                                        &mut cross_bridge,
                                        &mut gpu_static_gate,
                                        &mut has_encoded_any_frame,
                                        &mut encode_gpu,
                                    ) {
                                        sync_cross_teardown_fatal = true;
                                    }
                                    Err(e)
                                }
                            }
                        } else {
                            let nv12_res =
                                encode_gpu.render_bgra_texture_to_nv12_surface(slot.texture(), cursor_opt);
                            drop(slot);

                            match nv12_res {
                                Ok(nv12_tex) => {
                                    if enc_is_zero_copy {
                                        let enc_res = encoder_shared
                                            .lock()
                                            .map_err(|_| anyhow::anyhow!("encoder mutex poisoned"))
                                            .and_then(|mut enc| {
                                                enc.set_next_frame_dirty_rects(
                                                    &slot_dirty_rects[..slot_dirty_count],
                                                    slot_dirty_src.0,
                                                    slot_dirty_src.1,
                                                );
                                                enc.encode_d3d11_texture(&nv12_tex, do_idr)
                                            });
                                        match enc_res {
                                            Ok(pkts) => Ok(pkts),
                                            Err(e) => {
                                                tracing::warn!(
                                                    error = %e,
                                                    "Zero-copy D3D11 surface encode failed; falling back to compact NV12 readback"
                                                );
                                                if let Ok(mut enc) = encoder_shared.lock() {
                                                    enc.disable_zero_copy();
                                                }
                                                match encode_gpu.readback_nv12_surface_pipelined(
                                                    &nv12_tex,
                                                    &mut gpu_nv12,
                                                    do_idr,
                                                ) {
                                                    Ok(()) => encoder_shared
                                                        .lock()
                                                        .map_err(|_| anyhow::anyhow!("encoder mutex poisoned"))
                                                        .and_then(|mut enc| enc.encode_nv12_buffer(&gpu_nv12, do_idr)),
                                                    Err(re) => Err(re),
                                                }
                                            }
                                        }
                                    } else {
                                        let low_lat_sync = do_idr;
                                        match encode_gpu.readback_nv12_surface_pipelined(
                                            &nv12_tex,
                                            &mut gpu_nv12,
                                            low_lat_sync,
                                        ) {
                                            Ok(()) => encoder_shared
                                                .lock()
                                                .map_err(|_| anyhow::anyhow!("encoder mutex poisoned"))
                                                .and_then(|mut enc| enc.encode_nv12_buffer(&gpu_nv12, do_idr)),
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
                        }
                    };

                    if sync_cross_teardown_fatal {
                        break;
                    }
                    if sync_cross_static_skipped {
                        continue;
                    }

                    match encode_res {
                        Ok(packets) => {
                            if !packets.is_empty() {
                                has_encoded_any_frame = true;
                                last_encoded_at = Instant::now();
                                last_encoded_cursor_sig = cur_cursor_sig;
                                last_encoded_extra_flags = extra_flags;
                            }
                            post_ctx.handle_packets(
                                packets,
                                encode_started,
                                capture_started,
                                cap_delta_10us,
                                extra_flags,
                                do_idr,
                                wire_codec,
                                enc_is_zero_copy,
                            );
                        }
                        Err(e) => {
                            post_ctx.handle_error(&enc_label_err, &e);
                        }
                    }
                }

                // 退出前先安全通知 Reaper 排空并 join，确保 0 线程与句柄残留。
                {
                    let (ref lock, ref cv) = *reap_queue;
                    if let Ok(_q) = lock.lock() {
                        stop_reaper.store(true, Ordering::Release);
                        cv.notify_all();
                    }
                }
                if let Some(rh) = reaper_handle.take() {
                    let _ = rh.join();
                }
            })?;

        Ok(Self {
            ring,
            hdr_converter,
            slot_pool,
            stop_local,
            needs_rebuild,
            vram_fatal,
            gpu_dirty_blocks,
            gpu_static_active,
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
        self.slot_pool.notify_all();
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

    let _mmcss_guard = qlink_win_codec::timer::MmcssGuard::enter("Games");
    let (src_w, src_h) = shared_ring.dimensions();
    let mut encode_sqc = qlink_media::sqc::EncodeSqc::new();
    let init_fps = ctrl.low_rendition_fps();
    let init_limit = ctrl.current_weak_limit();
    let init_br = init_limit.video_kbps(ctrl.target_bitrate.load(Ordering::Relaxed).clamp(800, 10_000));
    let mut active_low_codec = qlink_win_codec::codec::VideoCodecKind::from_wire_u8(
        ctrl.negotiated_codec.load(Ordering::Acquire),
    )
    .unwrap_or(qlink_win_codec::codec::VideoCodecKind::H264);
    let to_proto_codec = |c: qlink_win_codec::codec::VideoCodecKind| match c {
        qlink_win_codec::codec::VideoCodecKind::Hevc => qlink_proto::control::VideoCodec::H265,
        qlink_win_codec::codec::VideoCodecKind::Av1 => qlink_proto::control::VideoCodec::Av1,
        qlink_win_codec::codec::VideoCodecKind::H264 => qlink_proto::control::VideoCodec::H264,
    };
    let init_clean = ctrl.link_clean.load(Ordering::Relaxed);
    let init_tight_vbv = !init_clean || !route_is_lan;
    // Low Rendition independent dynamic ceiling: respects Low owner's viewport/decode bounds
    // and link budget (capped at 1080p @ 60fps / 10 Mbps), never interlocking High!
    let init_intent = qlink_proto::control::QualityIntentMode::try_from(i32::from(
        ctrl.quality_intent_mode.load(Ordering::Acquire),
    ))
    .unwrap_or(qlink_proto::control::QualityIntentMode::Auto);
    let (mut enc_w, mut enc_h) = compute_low_rendition_dimensions(
        src_w,
        src_h,
        ctrl.max_encode_w.load(Ordering::Relaxed),
        ctrl.max_encode_h.load(Ordering::Relaxed),
        ctrl.peer_max_w.load(Ordering::Acquire),
        ctrl.peer_max_h.load(Ordering::Acquire),
        ctrl.user_scale_pct.load(Ordering::Acquire),
        init_br,
        init_fps,
        to_proto_codec(active_low_codec),
        init_intent,
        ctrl.auto_quality.load(Ordering::Relaxed),
        init_clean,
        init_limit,
        &mut encode_sqc,
        Instant::now(),
    );
    let (mut last_min_qp, mut last_max_qp) =
        compute_low_rendition_qp_bounds(init_br, init_clean, init_limit, init_tight_vbv);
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
    let Ok(mut gpu) = qlink_win_codec::gpu_convert::GpuConverter::new_with_colorspace(
        src_w,
        src_h,
        enc_w,
        enc_h,
        Some(&dev),
        qlink_win_codec::gpu_convert::ColorSpaceMode::Bt709Studio,
    ) else {
        return;
    };
    let Ok((mut encoder, mut applied_fps)) = open_negotiated_video_encoder(
        active_low_codec,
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
    let _ = encoder.set_rate_and_qp(init_br, last_min_qp, last_max_qp, init_fps, init_tight_vbv);
    let _ = ctrl.stream_state_tx.send(ActiveStreamState {
        fps: applied_fps.min(init_fps),
        bitrate_kbps: init_br,
        width: enc_w,
        height: enc_h,
        encoder_name: encoder.name().to_string(),
        encoder_hw: encoder.is_hardware(),
        codec_name: encoder.codec().label().to_string(),
    });

    let mut nv12 = Vec::new();
    let mut last_seq = 0u64;
    let mut low_idr_gate = low_rendition_gate::LowRenditionIdrGate::default();
    let mut last_br = init_br;
    let mut last_fps = init_fps;
    let mut last_tight_vbv = init_tight_vbv;
    let mut last_resize_at = Instant::now() - Duration::from_secs(5);
    let mut last_emit = Instant::now() - Duration::from_secs(1);
    while !ctrl.stop.load(Ordering::Acquire) {
        if !capture_reg.has_subscribers(disp_key, capture_registry::RenditionTier::Low) {
            break;
        }
        let meta = match shared_ring.snapshot_latest_to_texture(&copy_tex) {
            qlink_win_codec::vram_ring::SnapshotLatestOutcome::Copied(m) => m,
            qlink_win_codec::vram_ring::SnapshotLatestOutcome::Empty => {
                std::thread::sleep(Duration::from_millis(8));
                continue;
            }
            qlink_win_codec::vram_ring::SnapshotLatestOutcome::Shutdown => break,
        };
        let seq = meta.ring_seq;
        let mut want_idr = low_idr_gate.needs_idr(
            seq, meta.force_idr, ctrl.force_idr.swap(false, Ordering::AcqRel),
        );
        let limit = ctrl.current_weak_limit();
        let fps = ctrl.low_rendition_fps();
        let br = limit.video_kbps(ctrl.target_bitrate.load(Ordering::Relaxed).clamp(800, 10_000));
        let link_clean = ctrl.link_clean.load(Ordering::Relaxed);
        let tight_vbv = !link_clean || !route_is_lan;
        let want_codec = qlink_win_codec::codec::VideoCodecKind::from_wire_u8(
            ctrl.negotiated_codec.load(Ordering::Acquire),
        )
        .unwrap_or(qlink_win_codec::codec::VideoCodecKind::H264);
        let (want_min_qp, want_max_qp) =
            compute_low_rendition_qp_bounds(br, link_clean, limit, tight_vbv);
        let low_intent = qlink_proto::control::QualityIntentMode::try_from(i32::from(
            ctrl.quality_intent_mode.load(Ordering::Acquire),
        ))
        .unwrap_or(qlink_proto::control::QualityIntentMode::Auto);
        let (want_w, want_h) = compute_low_rendition_dimensions(
            src_w,
            src_h,
            ctrl.max_encode_w.load(Ordering::Relaxed),
            ctrl.max_encode_h.load(Ordering::Relaxed),
            ctrl.peer_max_w.load(Ordering::Acquire),
            ctrl.peer_max_h.load(Ordering::Acquire),
            ctrl.user_scale_pct.load(Ordering::Acquire),
            br,
            fps,
            to_proto_codec(want_codec),
            low_intent,
            ctrl.auto_quality.load(Ordering::Relaxed),
            link_clean,
            limit,
            &mut encode_sqc,
            Instant::now(),
        );
        let forced_reconf = ctrl.force_reconfig.swap(false, Ordering::AcqRel);
        let codec_changed = want_codec != active_low_codec;
        let dims_changed = (want_w, want_h) != (enc_w, enc_h)
            && (forced_reconf || last_resize_at.elapsed() >= Duration::from_millis(800));
        if codec_changed || dims_changed {
            let gpu_ok = if (want_w, want_h) != (enc_w, enc_h) {
                qlink_win_codec::gpu_convert::GpuConverter::new_with_colorspace(
                    src_w,
                    src_h,
                    want_w,
                    want_h,
                    Some(&dev),
                    qlink_win_codec::gpu_convert::ColorSpaceMode::Bt709Studio,
                )
                .ok()
            } else {
                None
            };
            let hot_ok = !codec_changed
                && ((want_w, want_h) == (enc_w, enc_h) || gpu_ok.is_some())
                && encoder.reconfigure_resolution(want_w, want_h, br, want_min_qp, want_max_qp);
            if hot_ok {
                if let Some(new_gpu) = gpu_ok {
                    gpu = new_gpu;
                }
                enc_w = want_w;
                enc_h = want_h;
                last_br = br;
                last_fps = fps;
                last_min_qp = want_min_qp;
                last_max_qp = want_max_qp;
                last_tight_vbv = tight_vbv;
                last_resize_at = Instant::now();
                want_idr = true;
                let _ = encoder.set_rate_and_qp(br, want_min_qp, want_max_qp, fps, tight_vbv);
                let _ = ctrl.stream_state_tx.send(ActiveStreamState {
                    fps: applied_fps.min(fps),
                    bitrate_kbps: br,
                    width: enc_w,
                    height: enc_h,
                    encoder_name: encoder.name().to_string(),
                    encoder_hw: encoder.is_hardware(),
                    codec_name: encoder.codec().label().to_string(),
                });
            } else if (want_w, want_h) == (enc_w, enc_h) || gpu_ok.is_some() {
                if let Ok((new_enc, new_afps)) = open_negotiated_video_encoder(
                    want_codec,
                    want_w,
                    want_h,
                    fps,
                    br,
                    cfg.prefer_hw,
                    Some(&dev),
                    true,
                    false,
                    route_is_lan,
                ) {
                    if let Some(new_gpu) = gpu_ok {
                        gpu = new_gpu;
                    }
                    encoder = new_enc;
                    applied_fps = new_afps;
                    active_low_codec = want_codec;
                    enc_w = want_w;
                    enc_h = want_h;
                    last_br = br;
                    last_fps = fps;
                    last_min_qp = want_min_qp;
                    last_max_qp = want_max_qp;
                    last_tight_vbv = tight_vbv;
                    last_resize_at = Instant::now();
                    want_idr = true;
                    let _ = encoder.set_rate_and_qp(br, want_min_qp, want_max_qp, fps, tight_vbv);
                    let _ = ctrl.stream_state_tx.send(ActiveStreamState {
                        fps: applied_fps.min(fps),
                        bitrate_kbps: br,
                        width: enc_w,
                        height: enc_h,
                        encoder_name: encoder.name().to_string(),
                        encoder_hw: encoder.is_hardware(),
                        codec_name: encoder.codec().label().to_string(),
                    });
                }
            }
        } else if br != last_br
            || fps != last_fps
            || want_min_qp != last_min_qp
            || want_max_qp != last_max_qp
            || tight_vbv != last_tight_vbv
        {
            let _ = encoder.set_rate_and_qp(br, want_min_qp, want_max_qp, fps, tight_vbv);
            let state_changed = br != last_br || fps != last_fps;
            last_br = br;
            last_fps = fps;
            last_min_qp = want_min_qp;
            last_max_qp = want_max_qp;
            last_tight_vbv = tight_vbv;
            if state_changed {
                let _ = ctrl.stream_state_tx.send(ActiveStreamState {
                    fps: applied_fps.min(fps),
                    bitrate_kbps: br,
                    width: enc_w,
                    height: enc_h,
                    encoder_name: encoder.name().to_string(),
                    encoder_hw: encoder.is_hardware(),
                    codec_name: encoder.codec().label().to_string(),
                });
            }
        }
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
                    encoder.set_next_frame_dirty_rects(
                        meta.dirty_rects_slice(),
                        meta.dirty_src_w,
                        meta.dirty_src_h,
                    );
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
        let emitted_keyframe = packets.iter().any(|pkt| pkt.keyframe && !pkt.data.is_empty());
        low_idr_gate.finish_attempt(seq, meta.force_idr, want_idr, emitted_keyframe);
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
                encode_timestamp: pkt.encode_timestamp,
            });
            let _ = capture_reg.fanout_frame(disp_key, capture_registry::RenditionTier::Low, shared);
            last_emit = completed_at;
        }
        if want_idr && !emitted_keyframe {
            // The pending request is retained. Bound retry polling when the
            // encoder has not produced a keyframe, without changing pacing
            // limits for successful frames or introducing GPU waits.
            std::thread::sleep(Duration::from_millis(8));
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
            self.ctrl.first_frame_diagnostic.clear_on_exit();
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
    let _media_timing = qlink_win_codec::timer::MediaTimingGuard::enter();

    // Invariant I1/I2 (Shared Single-Capture Dual Rendition):
    // When `Low` spawns while `High` already owns DXGI/WGC capture on `disp_key`, consume frames
    // directly from `High`'s shared `VramInputRing` via single VRAM `CopyResource` (<0.3ms)
    // without spawning a second capture thread! Falls through to own capture only if `High` stops.
    if tier == capture_registry::RenditionTier::Low {
        loop {
            let Some(shared_ring) = capture_reg.shared_ring(disp_key) else {
                break;
            };
            run_shared_ring_low_encode_loop(
                &cfg,
                &capture_reg,
                disp_key,
                &ctrl,
                shared_ring.clone(),
                route_is_lan,
            );
            if ctrl.stop.load(Ordering::Acquire) || !capture_reg.has_subscribers(disp_key, tier) {
                return;
            }
            // If `High` just rebuilt its `VramInputRing`, re-attach cleanly instead of spawning
            // a duplicate DXGI capture thread.
            let mut reattached = false;
            for _ in 0..20 {
                if let Some(next_ring) = capture_reg.shared_ring(disp_key) {
                    if !Arc::ptr_eq(&shared_ring, &next_ring) {
                        reattached = true;
                        break;
                    }
                } else {
                    break;
                }
                if ctrl.stop.load(Ordering::Acquire)
                    || !capture_reg.has_subscribers(disp_key, tier)
                {
                    return;
                }
                std::thread::sleep(Duration::from_millis(15));
            }
            if !reattached {
                break;
            }
        }
    }

    let stop = ctrl.stop.clone();
    let force_idr = ctrl.force_idr.clone();
    let pending_ltr_invalidate = ctrl.pending_ltr_invalidate.clone();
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
    let peer_max_fps = ctrl.peer_max_fps.clone();
    let user_fps_epoch = ctrl.user_fps_epoch.clone();
    let headroom_fps_cap = ctrl.headroom_fps_cap.clone();
    let peer_is_mobile = ctrl.peer_is_mobile.clone();
    let auto_quality = ctrl.auto_quality.clone();
    let manual_tier_kbps = ctrl.manual_tier_kbps.clone();
    let thermal_fps_cap = ctrl.thermal_fps_cap.clone();
    let link_clean_flag = ctrl.link_clean.clone();
    let delta_frame_bytes = ctrl.delta_frame_bytes.clone();
    let last_idr_bytes = ctrl.last_idr_bytes.clone();
    let normalize_content = std::env::var("QLINK_NORMALIZE_CONTENT").is_ok_and(|v| v == "1");
    let quality_intent_mode = ctrl.quality_intent_mode.clone();
    let target_min_qp = ctrl.target_min_qp.clone();
    let target_max_qp = ctrl.target_max_qp.clone();
    let tight_vbv = ctrl.tight_vbv.clone();
    let user_scale_pct = ctrl.user_scale_pct.clone();
    let super_res_target = ctrl.super_res_target.clone();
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

    let startup_started = Instant::now();
    // Register capture loop with MMCSS "Games" (falls back to ABOVE_NORMAL if disabled/unavailable,
    // staying below "Pro Audio" realtime audio threads).
    let _mmcss_guard = qlink_win_codec::timer::MmcssGuard::enter("Games");
    let waiter = qlink_win_codec::timer::HiResWaiter::new();

    // Declared before capture resources (and before any HWND/GUI hook) so SetThreadDesktop never
    // fails with ERROR_BUSY (170) and handles drop before desktop restoration.
    let mut input_desktop = match desktop::InputDesktop::new() {
        Ok(binding) => {
            if !system_ops::is_workstation_locked() {
                set_desktop_blocked_reason("");
            }
            Some(binding)
        }
        Err(e) => {
            let err_s = e.to_string();
            if system_ops::is_workstation_locked()
                && !service_win::is_running_as_system()
                && is_winlogon_access_denied(&err_s)
            {
                tracing::warn!(
                    error = %err_s,
                    "Winlogon OpenInputDesktop denied without LOCAL SYSTEM service; flagging winlogon_requires_service"
                );
                set_desktop_blocked_reason("winlogon_requires_service");
            } else {
                tracing::warn!(error = %err_s, "Input desktop binding unavailable; keeping current desktop");
            }
            None
        }
    };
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
                        ctrl.first_frame_diagnostic.report_start_failure(
                            new_idx, host_status_truth::ProducerStartStage::CaptureOpen,
                        );
                        return;
                    }
                } else {
                    tracing::error!(error = %e, "Failed to open Windows desktop capture");
                    ctrl.first_frame_diagnostic.report_start_failure(
                        active_disp, host_status_truth::ProducerStartStage::CaptureOpen,
                    );
                    return;
                }
            } else {
                tracing::error!(error = %e, "Failed to open Windows desktop capture");
                ctrl.first_frame_diagnostic.report_start_failure(
                    active_disp, host_status_truth::ProducerStartStage::CaptureOpen,
                );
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
    let mut capturer_opened_at = Instant::now();
    let mut capturer_delivered_real_frame = false;
    let mut cur_rect = capturer.rect();
    if let Ok(mut g) = active_monitor_rect.lock() {
        *g = cur_rect;
    }
    let mut cur_gdi_name = resolve_capture_gdi_device_name(active_disp, cur_rect);
    let (src_w, src_h) = (cur_rect.2, cur_rect.3);
    let (mut enc_w, mut enc_h) = compute_scaled_dimensions(
        src_w,
        src_h,
        max_encode_w.load(Ordering::Relaxed),
        max_encode_h.load(Ordering::Relaxed),
        user_scale_pct.load(Ordering::Relaxed),
    );
    let raw_init_fps = target_fps.load(Ordering::Relaxed);
    let mut enc_fps = effective_fps_cap(
        raw_init_fps,
        peer_max_fps.load(Ordering::Acquire),
        thermal_fps_cap.load(Ordering::Acquire),
    );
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
            route_is_metered,
            capture_reg.clone(),
            disp_key,
            tier,
            frame_seq.clone(),
            stop.clone(),
            force_idr.clone(),
            target_bitrate.clone(),
            target_fps.clone(),
            peer_max_fps.clone(),
            thermal_fps_cap.clone(),
            user_fps_epoch.clone(),
            headroom_fps_cap.clone(),
            target_min_qp.clone(),
            target_max_qp.clone(),
            tight_vbv.clone(),
            stream_state_tx.clone(),
            pending_ltr_invalidate.clone(),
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
                ctrl.first_frame_diagnostic.report_start_failure(
                    active_disp, host_status_truth::ProducerStartStage::EncoderOpen,
                );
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
    let mut prev_cursor_omitted = false;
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
    let mut last_topo_check = Instant::now();
    let mut wgc_zero_frame_retries: u32 = 0;
    let mut black_idr_since: Option<Instant> = None;
    let mut black_recoveries: u32 = 0;
    let mut force_dxgi_reload = false;
    let mut wgc_static_gate = StaticDesktopGate::default();
    let mut last_republish_at = Instant::now() - Duration::from_secs(2);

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
                            prefer_hw: bool,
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
                    prefer_hw,
                    allow_sw_fallback,
                    route_is_lan,
                    route_is_metered,
                    capture_reg.clone(),
                    disp_key,
                    tier,
                    frame_seq.clone(),
                    stop.clone(),
                    force_idr.clone(),
                    target_bitrate.clone(),
                    target_fps.clone(),
                    peer_max_fps.clone(),
                    thermal_fps_cap.clone(),
                    user_fps_epoch.clone(),
                    headroom_fps_cap.clone(),
                    target_min_qp.clone(),
                    target_max_qp.clone(),
                    tight_vbv.clone(),
                    stream_state_tx.clone(),
                    pending_ltr_invalidate.clone(),
                ) {
                    Ok(w) => {
                        if tier == capture_registry::RenditionTier::High {
                            capture_reg.publish_shared_ring(disp_key, w.ring.clone());
                        }
                        *vram_worker = Some(w);
                        return true;
                    }
                    Err(e) => {
                        tracing::warn!(error = %e, "VramEncodeWorker rebuild failed; trying single-thread fallback");
                    }
                }
            }
        }
        if tier == capture_registry::RenditionTier::High {
            capture_reg.clear_shared_ring(disp_key);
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
        let dev = if vram_disabled {
            None
        } else {
            cap.d3d11_device()
                .or_else(|| fallback_gpu.as_ref().map(|g| g.device()))
        };
        match open_negotiated_video_encoder(
            want_codec,
            ew,
            eh,
            fps,
            br,
            prefer_hw,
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

    let mut empty_since: Option<Instant> = None;
    let mut manual_low_br_since: Option<Instant> = None;
    let mut manual_tier_fallback_active = false;
    let mut first_frame_wd = FirstFrameWatchdog::default();
    let mut baseline_frame_seq = frame_seq.load(Ordering::Acquire);
    while !stop.load(Ordering::Relaxed) {
        let has_direct_subscribers = capture_reg.has_subscribers(disp_key, tier);
        if has_direct_subscribers {
            empty_since = None;
        } else {
            first_frame_wd.reset();
            hdr_vram_disabled = false;
            dxgi_retry_interval = Duration::from_secs(3);
            ctrl.first_frame_diagnostic.clear();
            baseline_frame_seq = frame_seq.load(Ordering::Acquire);
            let started = *empty_since.get_or_insert_with(Instant::now);
            if started.elapsed() >= Duration::from_millis(200)
                && capture_reg.release_producer_if_empty(disp_key, tier, &ctrl)
            {
                stop.store(true, Ordering::Release);
                break;
            }
            // Keep feeding the shared VRAM ring during High's empty grace window while Low still has subscribers.
            let low_consuming_shared_ring = tier == capture_registry::RenditionTier::High
                && capture_reg.has_subscribers(disp_key, capture_registry::RenditionTier::Low);
            if !low_consuming_shared_ring {
                waiter.sleep_for(Duration::from_millis(15));
                continue;
            }
        }

        if has_direct_subscribers {
            let cur_frame_seq = frame_seq.load(Ordering::Acquire);
            if cur_frame_seq != baseline_frame_seq {
                baseline_frame_seq = cur_frame_seq;
                if first_frame_wd.on_valid_frame_emitted()
                    == FirstFrameWatchdogAction::ClearBlockedReason
                {
                    ctrl.first_frame_diagnostic.clear();
                    if !system_ops::is_workstation_locked() {
                        set_desktop_blocked_reason("");
                    }
                }
            }
            let lock_or_desktop_blocked =
                (system_ops::is_workstation_locked() && !service_win::is_running_as_system())
                    || current_desktop_blocked_reason() == "winlogon_requires_service";
            match first_frame_wd.poll(Instant::now(), true, lock_or_desktop_blocked) {
                FirstFrameWatchdogAction::None | FirstFrameWatchdogAction::ClearBlockedReason => {}
                FirstFrameWatchdogAction::TriggerPhysicalGdiSwFallback => {
                    let phys_disp = capture::WinCapturer::primary_physical_display_index();
                    tracing::warn!(
                        prev_display = active_disp,
                        physical_primary = phys_disp,
                        prev_capture = capturer.mode_label(),
                        "No valid encoded frame emitted for 2.5s; self-healing to physical primary + GDI + SW encoder"
                    );
                    if let Some(binding) = input_desktop.as_mut() {
                        let _ = binding.refresh();
                    } else {
                        input_desktop = desktop::InputDesktop::new().ok();
                    }
                    reload_capture.store(false, Ordering::Release);
                    let gdi_res = capture::GdiCapturer::open_display(phys_disp)
                        .map(capture::WinCapturer::Gdi)
                        .or_else(|_| capture::WinCapturer::open(phys_disp));
                    if let Ok(new_cap) = gdi_res {
                        active_disp = phys_disp;
                        target_display.store(phys_disp, Ordering::Relaxed);
                        capturer = new_cap;
                        capturer_opened_at = Instant::now();
                        capturer_delivered_real_frame = false;
                        wgc_zero_frame_retries = 0;
                        black_idr_since = None;
                        wgc_static_gate.reset();
                        last_idr_bytes.store(0, Ordering::Release);
                        headroom_fps_cap.store(0, Ordering::Release);
                        user_fps_epoch.fetch_add(1, Ordering::Release);
                        update_capture_label(&capturer);
                        cur_rect = capturer.rect();
                        if let Ok(mut g) = active_monitor_rect.lock() {
                            *g = cur_rect;
                        }
                        cur_gdi_name = resolve_capture_gdi_device_name(active_disp, cur_rect);
                        last_frame = None;
                    }
                    failed_reconfig = None;
                    need_bitrate_reconfig = false;
                    hdr_vram_disabled = true;
                    consecutive_empty_zero_copy = 0;
                    last_dxgi_retry = Instant::now();
                    dxgi_retry_interval = Duration::from_secs(30);

                    let br_now = target_bitrate.load(Ordering::Relaxed);
                    let weak_limit = ctrl.current_weak_limit();
                    let raw_target_fps = weak_limit.fps(target_fps.load(Ordering::Relaxed));
                    let fallback_fps = effective_fps_cap(
                        raw_target_fps,
                        peer_max_fps.load(Ordering::Acquire),
                        thermal_fps_cap.load(Ordering::Acquire),
                    );
                    let pmw = peer_max_w.load(Ordering::Acquire);
                    let pmh = peer_max_h.load(Ordering::Acquire);
                    let (eff_pmw, eff_pmh) = effective_peer_bounds_for_stream(
                        pmw,
                        pmh,
                        br_now,
                        cur_rect.2,
                        cur_rect.3,
                        peer_is_mobile.load(Ordering::Acquire),
                    );
                    let (eff_mw, eff_mh) = qlink_media::operating_point::effective_max_dimensions(
                        cur_rect.2,
                        cur_rect.3,
                        max_encode_w.load(Ordering::Acquire),
                        max_encode_h.load(Ordering::Acquire),
                        eff_pmw,
                        eff_pmh,
                    );
                    let (fb_ew, fb_eh) = compute_scaled_dimensions(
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
                        fb_ew,
                        fb_eh,
                        fallback_fps,
                        br_now,
                        VideoCodecKind::H264,
                        active_v2_color,
                        false,
                        false,
                        true,
                        true,
                        &mut vram_worker,
                        &mut fallback_gpu,
                        &mut fallback_encoder,
                        &mut fallback_applied_fps,
                    ) {
                        enc_w = fb_ew;
                        enc_h = fb_eh;
                        enc_fps = fallback_fps;
                        active_codec = VideoCodecKind::H264;
                        active_hevc_444 = false;
                        last_bitrate = br_now;
                        consecutive_encode_errors = 0;
                    }
                    force_idr.store(true, Ordering::Release);
                }
                FirstFrameWatchdogAction::ReportDiagnosticBlocked => {
                    let enc_name = vram_worker
                        .as_ref()
                        .map(|w| w.encoder_name.as_str())
                        .or_else(|| fallback_encoder.as_ref().map(|e| e.name()))
                        .unwrap_or("none");
                    let has_enc = vram_worker.is_some() || fallback_encoder.is_some();
                    let reason = format_first_frame_blocked_reason(
                        active_disp,
                        capturer.mode_label(),
                        enc_name,
                        has_enc,
                    );
                    tracing::error!(
                        display = active_disp,
                        capture = capturer.mode_label(),
                        encoder = enc_name,
                        reason = %reason,
                        "Still 0 valid encoded frames 3.0s after physical-primary GDI+SW self-heal; reporting HostStatus.capture_blocked_reason"
                    );
                    ctrl.first_frame_diagnostic.report(&reason);
                }
            }
        }

        let want_disp = target_display.load(Ordering::Relaxed);
        let display_switched = want_disp != active_disp;
        let explicit_reload = reload_capture.swap(false, Ordering::AcqRel);
        if display_switched {
            // Re-arm watchdog and release any prior SW/GDI lock when switching displays so
            // switching onto a broken virtual display auto-recovers back to physical primary
            // instead of stalling forever, while healthy displays immediately get HW/zero-copy.
            first_frame_wd.reset_for_display_switch();
            ctrl.first_frame_diagnostic.clear();
            baseline_frame_seq = frame_seq.load(Ordering::Acquire);
            hdr_vram_disabled = false;
            dxgi_retry_interval = Duration::from_secs(3);
        } else if explicit_reload {
            first_frame_wd.clear_sw_fallback();
            hdr_vram_disabled = false;
            dxgi_retry_interval = Duration::from_secs(3);
        }

        let sw_fallback_active = first_frame_wd.sw_fallback_active;
        let prefer_hw_now = cfg.prefer_hw && !sw_fallback_active;
        let vram_disabled_now = hdr_vram_disabled || sw_fallback_active;
        let weak_limit = ctrl.current_weak_limit();
        let raw_target_fps = weak_limit.fps(target_fps.load(Ordering::Relaxed));
        let unlimited_fps_mode = raw_target_fps >= qlink_proto::quality::UNLIMITED_FPS;
        let cur_fps = effective_fps_cap(
            raw_target_fps,
            peer_max_fps.load(Ordering::Acquire),
            thermal_fps_cap.load(Ordering::Acquire),
        );
        let want_codec = if sw_fallback_active {
            active_codec
        } else {
            VideoCodecKind::from_wire_u8(negotiated_codec.load(Ordering::Acquire))
                .unwrap_or(VideoCodecKind::H264)
        };
        let want_v2_color = peer_protocol_v2.load(Ordering::Acquire);
        let want_444 = if sw_fallback_active {
            false
        } else {
            peer_hevc_444_decode.load(Ordering::Acquire)
        };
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
            if !sw_fallback_active {
                hdr_vram_disabled = false;
            }
            let reopen_res = if sw_fallback_active {
                capture::GdiCapturer::open_display(want_disp)
                    .map(capture::WinCapturer::Gdi)
                    .or_else(|_| capture::WinCapturer::open(want_disp))
            } else {
                capture::WinCapturer::open(want_disp)
            };
            if let Ok(fresh_cap) = reopen_res {
                active_disp = want_disp;
                capturer = fresh_cap;
                capturer_opened_at = Instant::now();
                capturer_delivered_real_frame = false;
                update_capture_label(&capturer);
                cur_rect = capturer.rect();
                if let Ok(mut g) = active_monitor_rect.lock() {
                    *g = cur_rect;
                }
                cur_gdi_name = resolve_capture_gdi_device_name(active_disp, cur_rect);
            }
            let br_now = target_bitrate.load(Ordering::Relaxed);
            let pmw = peer_max_w.load(Ordering::Acquire);
            let pmh = peer_max_h.load(Ordering::Acquire);
            let (eff_pmw, eff_pmh) = effective_peer_bounds_for_stream(
                pmw,
                pmh,
                br_now,
                cur_rect.2,
                cur_rect.3,
                peer_is_mobile.load(Ordering::Acquire),
            );
            let (eff_mw, eff_mh) = qlink_media::operating_point::effective_max_dimensions(
                cur_rect.2,
                cur_rect.3,
                max_encode_w.load(Ordering::Acquire),
                max_encode_h.load(Ordering::Acquire),
                eff_pmw,
                eff_pmh,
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
                prefer_hw_now,
                true,
                vram_disabled_now,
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
                if explicit_reload {
                    reload_capture.store(true, Ordering::Release);
                }
                waiter.sleep_for(Duration::from_millis(200));
                continue;
            }
        }

        if want_disp != active_disp || explicit_reload {
            dxgi_retry_interval = Duration::from_secs(3);
            // Refresh desktop binding first so lock-screen transitions (`WinSta0\Winlogon`)
            // rebind cleanly before opening DXGI/WGC/GDI!
            let desk_res = if let Some(binding) = input_desktop.as_mut() {
                binding.refresh()
            } else {
                match desktop::InputDesktop::new() {
                    Ok(b) => {
                        input_desktop = Some(b);
                        Ok(())
                    }
                    Err(e) => Err(e),
                }
            };
            if let Err(ref e) = desk_res {
                if system_ops::is_workstation_locked()
                    && !service_win::is_running_as_system()
                    && is_winlogon_access_denied(&e.to_string())
                {
                    set_desktop_blocked_reason("winlogon_requires_service");
                }
            } else if !system_ops::is_workstation_locked() && !first_frame_wd.diagnostic_reported {
                set_desktop_blocked_reason("");
            }
            // Always reopen capturer on explicit display/VDD/resolution reload so switching between
            // a 2560x1440 physical DXGI monitor and a 2560x1440 Solo Virtual Display (WGC) NEVER
            // gets skipped by identical `cur_rect` dimensions!
            let prefer_dxgi_now = std::mem::take(&mut force_dxgi_reload);
            let reopened = if prefer_dxgi_now {
                capture::DxgiCapturer::open(want_disp)
                    .map(capture::WinCapturer::Dxgi)
                    .or_else(|_| capture::WinCapturer::open(want_disp))
            } else {
                capture::WinCapturer::open(want_disp)
            };
            if let Ok(new_cap) = reopened {
                active_disp = want_disp;
                capturer = new_cap;
                capturer_replaced = true;
            } else if explicit_reload {
                // Never silently drop a failed explicit reload during DWM modeset: re-arm for next tick!
                if prefer_dxgi_now {
                    force_dxgi_reload = true;
                }
                reload_capture.store(true, Ordering::Release);
                waiter.sleep_for(Duration::from_millis(80));
                continue;
            }
        } else if capturer.is_gdi()
            && !sw_fallback_active
            && last_dxgi_retry.elapsed() >= dxgi_retry_interval
        {
            last_dxgi_retry = Instant::now();
            if let Some(binding) = input_desktop.as_mut() {
                let _ = binding.refresh();
            } else {
                input_desktop = desktop::InputDesktop::new().ok();
            }
            if capture::WinCapturer::prefers_wgc_for_display(active_disp) {
                if let Ok(new_wgc) = capture::WgcCapturer::open(active_disp) {
                    tracing::info!(
                        adapter = %new_wgc.adapter_name,
                        width = new_wgc.width,
                        height = new_wgc.height,
                        "Upgraded virtual-display capture from GDI to zero-copy WGC"
                    );
                    dxgi_retry_interval = Duration::from_secs(3);
                    capturer = capture::WinCapturer::Wgc(new_wgc);
                    capturer_replaced = true;
                } else {
                    dxgi_retry_interval = (dxgi_retry_interval * 3).min(Duration::from_secs(60));
                }
            } else if let Ok(new_dxgi) = capture::DxgiCapturer::open(active_disp) {
                tracing::info!(
                    adapter = %new_dxgi.adapter_name,
                    width = new_dxgi.width,
                    height = new_dxgi.height,
                    "Upgraded capture from GDI back to zero-copy DXGI"
                );
                dxgi_retry_interval = Duration::from_secs(3);
                capturer = capture::WinCapturer::Dxgi(new_dxgi);
                capturer_replaced = true;
            } else if !system_ops::is_workstation_locked() {
                if let Ok(new_wgc) = capture::WgcCapturer::open(active_disp) {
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
                    dxgi_retry_interval = (dxgi_retry_interval * 3).min(Duration::from_secs(60));
                }
            } else {
                dxgi_retry_interval = (dxgi_retry_interval * 3).min(Duration::from_secs(60));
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
            capturer_opened_at = Instant::now();
            capturer_delivered_real_frame = false;
            wgc_zero_frame_retries = 0;
            black_idr_since = None;
            wgc_static_gate.reset();
            last_idr_bytes.store(0, Ordering::Release);
            headroom_fps_cap.store(0, Ordering::Release);
            user_fps_epoch.fetch_add(1, Ordering::Release);
            update_capture_label(&capturer);
            cur_rect = capturer.rect();
            if let Ok(mut g) = active_monitor_rect.lock() {
                *g = cur_rect;
            }
            cur_gdi_name = resolve_capture_gdi_device_name(active_disp, cur_rect);
            last_frame = None;
            failed_reconfig = None;
            need_bitrate_reconfig = false;
            hdr_vram_disabled = false;
            consecutive_empty_zero_copy = 0;
            let br_now = target_bitrate.load(Ordering::Relaxed);
            let pmw = peer_max_w.load(Ordering::Acquire);
            let pmh = peer_max_h.load(Ordering::Acquire);
            let user_tier_br = manual_tier_kbps.load(Ordering::Acquire);
            let eff_tier_br = if user_tier_br > 0 { user_tier_br.max(br_now) } else { br_now };
            let (new_ew, new_eh) = if qlink_vdd::VirtualDisplayManager::global().is_solo_mode_active()
                && user_scale_pct.load(Ordering::Acquire) >= 100
            {
                solo_encode_size((cur_rect.2, cur_rect.3), (max_encode_w.load(Ordering::Acquire), max_encode_h.load(Ordering::Acquire)), (pmw, pmh))
            } else {
                let (eff_pmw, eff_pmh) = compute_tier_peer_bounds(
                    eff_tier_br,
                    pmw,
                    pmh,
                    peer_is_mobile.load(Ordering::Acquire),
                );
                let min_nonzero = |a: u32, b: u32| match (a, b) {
                    (0, x) | (x, 0) => x,
                    (x, y) => x.min(y),
                };
                let tier_ceil_w = min_nonzero(max_encode_w.load(Ordering::Acquire), eff_pmw);
                let tier_ceil_h = min_nonzero(max_encode_h.load(Ordering::Acquire), eff_pmh);
                compute_tier_encode_dimensions(
                    cur_rect.2,
                    cur_rect.3,
                    tier_ceil_w,
                    tier_ceil_h,
                    user_scale_pct.load(Ordering::Acquire),
                    eff_tier_br,
                )
            };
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
                prefer_hw_now,
                true,
                vram_disabled_now,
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
            if display_switched {
                // Re-sync baseline after old pipeline teardown so trailing frames from the
                // previous display cannot disarm the fresh watchdog for the newly selected display.
                baseline_frame_seq = frame_seq.load(Ordering::Acquire);
            }
        }

        // Smooth encoder-only resize, FPS resync, codec switch, color-space/4:4:4 switch, or bitrate-rebuild
        let explicit_reconfig = force_reconfig.swap(false, Ordering::AcqRel);
        if explicit_reconfig {
            failed_reconfig = None;
            let has_instant_br = vram_worker
                .as_ref()
                .is_some_and(|w| w.instant_bitrate_reconfig);
            if !has_instant_br {
                // Media Foundation MFTs (AMD/Intel) often ignore live SetValue bitrate/FPS updates;
                // force a clean rebuild on explicit user QualityIntent switches.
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
                i32::from(quality_intent_mode.load(Ordering::Acquire))
            ).unwrap_or(qlink_proto::control::QualityIntentMode::Auto);
            tight_vbv.store(
                !link_clean_flag.load(Ordering::Relaxed) || !route_is_lan,
                Ordering::Relaxed,
            );
            let vdd_solo_active = qlink_vdd::VirtualDisplayManager::global().is_solo_mode_active();
            if vdd_solo_active && sc >= 100 {
                // Keep solo displays at native size up to the negotiated decoder and user caps.
                let (sw, sh) = solo_encode_size((cur_rect.2, cur_rect.3), (cfg_mw, cfg_mh), (pmw, pmh));
                let user_tier_br = manual_tier_kbps.load(Ordering::Acquire);
                let qp_br = if user_tier_br > 0 {
                    user_tier_br.max(br_now)
                } else {
                    br_now.max(24_000)
                };
                let (min_qp, max_qp) = qlink_media::operating_point::OperatingPointSelector::qp_bounds_for(
                    proto_codec,
                    qp_br,
                    intent,
                );
                target_min_qp.store(min_qp, Ordering::Relaxed);
                target_max_qp.store(max_qp, Ordering::Relaxed);
                (sw, sh, cur_fps)
            } else if auto_quality.load(Ordering::Relaxed) && sc >= 100 {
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
                    content_probe.current(),
                    link_clean_flag.load(Ordering::Relaxed),
                    Instant::now(),
                );
                debug_assert_eq!(encode_sqc.recorder.conflicts(), 0);
                target_min_qp.store(op.min_qp, Ordering::Relaxed);
                target_max_qp.store(op.max_qp, Ordering::Relaxed);
                let (w, h) = weak_limit.dimensions(op.width, op.height);
                (w, h, weak_limit.fps(op.fps))
            } else {
                // Manual quality tiers + Scene Intent truly differentiate resolution, QP, and FPS:
                // Hysteresis guard: only fall back from `manual_tier_kbps` if `br_now < 3.0 Mbps`
                // continuously for >= 6s (recover at >= 5.0 Mbps), so transient WAN dips NEVER
                // revoke 2K/4K resolution or inflate minQP into an IDR storm!
                let user_tier_br = manual_tier_kbps.load(Ordering::Acquire);
                if user_tier_br > 0 && br_now < 3_000 {
                    let started = *manual_low_br_since.get_or_insert_with(Instant::now);
                    if started.elapsed() >= Duration::from_secs(6) {
                        manual_tier_fallback_active = true;
                    }
                } else {
                    manual_low_br_since = None;
                    if br_now >= 5_000 || user_tier_br == 0 {
                        manual_tier_fallback_active = false;
                    }
                }
                let eff_tier_br = if user_tier_br > 0 && !manual_tier_fallback_active {
                    user_tier_br.max(br_now)
                } else {
                    br_now
                };
                // - Smooth (<=7M / scale 75): scaled >=720p readability floor
                // - HD (>=11M): unlocks native Host 2K (up to 2560x1440) + minQP=10
                // - UHD (>=20M), Original (>=34M), 4K (>=50M):
                //   * Desktop clients unlock full native 4K (3840x2160).
                //   * Mobile clients unlock native 4K whenever their Hello hardware decoder probe
                //     advertised >=3840x2160 (Original/4K/UHD), otherwise crisp native 2K (2560x1440)!
                let is_mobile = peer_is_mobile.load(Ordering::Acquire);
                let (eff_pmw, eff_pmh) = compute_tier_peer_bounds(
                    eff_tier_br,
                    pmw,
                    pmh,
                    is_mobile,
                );
                let min_nonzero = |a: u32, b: u32| match (a, b) {
                    (0, x) | (x, 0) => x,
                    (x, y) => x.min(y),
                };
                let tier_ceil_w = min_nonzero(cfg_mw, eff_pmw);
                let tier_ceil_h = min_nonzero(cfg_mh, eff_pmh);
                let (min_qp, max_qp) = qlink_media::operating_point::OperatingPointSelector::qp_bounds_for(
                    proto_codec, eff_tier_br, intent,
                );
                target_min_qp.store(min_qp, Ordering::Relaxed);
                target_max_qp.store(max_qp, Ordering::Relaxed);
                let (sw, sh) = compute_tier_encode_dimensions(
                    cur_rect.2,
                    cur_rect.3,
                    tier_ceil_w,
                    tier_ceil_h,
                    sc,
                    eff_tier_br,
                );
                (sw, sh, cur_fps)
            }
        };
        // Apply explicit GPU Super-Resolution target (2560x1440 / 3840x2160) on top of native
        // capture dimensions so `GpuConverter` engages discrete-GPU-priority HLSL NIS/FSR1/XeSS + RCAS!
        // Never silently shrink an explicit 4K Super-Res request back down to 2K due to default mobile caps.
        let (want_ew, want_eh) = {
            let sr_packed = super_res_target.load(Ordering::Acquire);
            if sr_packed != 0 {
                let raw_w = (sr_packed >> 32) as u32;
                let raw_h = (sr_packed & 0xFFFF_FFFF) as u32;
                let cw = raw_w.clamp(1280, 3840);
                let ch = raw_h.clamp(720, 2160);
                qlink_win_codec::color::align_even(cw, ch)
            } else {
                (want_ew, want_eh)
            }
        };
        let therm_cap = thermal_fps_cap.load(Ordering::Acquire);
        let peer_fps_cap = peer_max_fps.load(Ordering::Acquire);
        let headroom_cap = headroom_fps_cap.load(Ordering::Acquire);
        let base_fps_input = if unlimited_fps_mode {
            qlink_proto::quality::UNLIMITED_FPS
        } else {
            eff_fps
        };
        // Compare against non-headroom base FPS in `need_cfg_change` so `headroom_fps_guard`
        // step-downs NEVER tear down/rebuild an MF MFT encoder (zero black flash)!
        let base_cur_fps = effective_fps_cap(base_fps_input, peer_fps_cap, therm_cap);
        let paced_fps = effective_fps_with_headroom(
            base_fps_input,
            peer_fps_cap,
            therm_cap,
            headroom_cap,
        );
        let desired_cfg = (
            want_ew,
            want_eh,
            base_cur_fps,
            want_codec.to_wire_u8(),
            want_v2_color,
            want_444,
        );
        let has_instant_br = vram_worker
            .as_ref()
            .is_some_and(|w| w.instant_bitrate_reconfig)
            || (vram_worker.is_none()
                && fallback_encoder
                    .as_ref()
                    .is_some_and(|e| e.supports_instant_bitrate_reconfigure()));
        // Decouple FPS changes from full GPU encoder teardown on instant-reconfigure encoders (NVENC);
        // Media Foundation MFTs rebuild cleanly on base FPS change so `MF_MT_FRAME_RATE` & `sample_duration` update.
        let need_cfg_change = (want_ew, want_eh) != (enc_w, enc_h)
            || want_codec != active_codec
            || want_v2_color != active_v2_color
            || want_444 != active_hevc_444
            || (base_cur_fps != enc_fps && !has_instant_br);
        if (need_cfg_change && failed_reconfig != Some(desired_cfg)) || need_bitrate_reconfig {
            let was_bitrate_only = need_bitrate_reconfig && !need_cfg_change;
            need_bitrate_reconfig = false;
            let br_now = target_bitrate.load(Ordering::Relaxed);
            let resolution_only_change = (want_ew, want_eh) != (enc_w, enc_h)
                && want_codec == active_codec
                && want_v2_color == active_v2_color
                && want_444 == active_hevc_444
                && !was_bitrate_only;
            if resolution_only_change
                && vram_worker
                    .as_ref()
                    .is_some_and(|w| w.request_hot_resize(want_ew, want_eh, base_cur_fps, br_now))
            {
                enc_w = want_ew;
                enc_h = want_eh;
                enc_fps = base_cur_fps;
                last_bitrate = br_now;
                failed_reconfig = None;
                // NOTE: `reconfigure_resolution` already sets `NV_ENC_RECONFIGURE_PARAMS.flags = resetEncoder | forceIDR`;
                // do NOT set `force_idr` again or NVENC emits 2 back-to-back IDR bursts!
                tracing::info!(
                    encode = format!("{enc_w}x{enc_h}@{enc_fps}fps ({br_now}kbps)"),
                    "M2 NVENC hot resolution reconfigure queued (<2ms, zero pipeline teardown, single IDR)"
                );
            } else {
            let keep_hw_only = prefer_hw_now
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
                base_cur_fps,
                br_now,
                want_codec,
                want_v2_color,
                want_444,
                prefer_hw_now,
                !keep_hw_only,
                vram_disabled_now,
                &mut vram_worker,
                &mut fallback_gpu,
                &mut fallback_encoder,
                &mut fallback_applied_fps,
            ) {
                enc_w = want_ew;
                enc_h = want_eh;
                enc_fps = base_cur_fps;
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
                    base_cur_fps,
                    br_now,
                    want_codec,
                    want_v2_color,
                    false,
                    prefer_hw_now,
                    true,
                    vram_disabled_now,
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

        if base_cur_fps != enc_fps {
            enc_fps = base_cur_fps;
        }
        let cur_fps = paced_fps;
        if vram_worker.is_none() {
            let rep_fps = fallback_applied_fps.min(cur_fps);
            stream_state_tx.send_if_modified(|st| {
                if st.fps != rep_fps {
                    st.fps = rep_fps;
                    true
                } else {
                    false
                }
            });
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
                    let need_rebuild_now = !accepted
                        || (!instant
                            && delta_ratio >= 0.15
                            && last_bitrate_rebuild.elapsed() >= Duration::from_millis(1500));
                    if accepted || need_rebuild_now {
                        last_bitrate = new_br;
                    }
                    if need_rebuild_now {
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
        let keepalive_iv = qlink_media::pipeline::static_keepalive_interval(
            last_damage_at.elapsed(),
            route_is_metered,
        );
        let wait_ms = if capturer.is_gdi() {
            let delay = cadence.delay(Instant::now());
            if !delay.is_zero() {
                waiter.sleep_for(delay);
            }
            frame_interval.as_millis().clamp(1, 2) as u32
        } else {
            // In PC-to-PC Unlimited FPS mode, bypass the software CaptureRateLimiter sleep completely
            // so DXGI/WGC wakes instantaneously on every native monitor VSync/damage frame (165/240/360Hz+)!
            if !unlimited_fps_mode {
                let deficit = rate_limiter.deficit(Instant::now(), frame_interval);
                if !deficit.is_zero() {
                    waiter.sleep_for(deficit);
                }
            }
            let rem_keepalive = keepalive_iv.saturating_sub(last_emit.elapsed());
            // Halve idle capture-thread wakeups on static desktop (>=500ms untouched) while
            // DXGI/WGC AcquireNextFrame still wakes in <0.5ms the instant any pixel changes.
            let has_pending_ltr_now = pending_ltr_invalidate
                .lock()
                .is_ok_and(|q| !q.is_empty());
            let max_wait = if last_damage_at.elapsed() >= Duration::from_millis(500)
                && !force_idr.load(Ordering::Acquire)
                && !has_pending_ltr_now
            {
                16
            } else if enc_fps >= 90 {
                4
            } else {
                8
            };
            rem_keepalive.as_millis().clamp(1, max_wait) as u32
        };
        let capture_started = Instant::now();

        let draw_cursor = show_native_cursor.load(Ordering::Relaxed);
        let hw_wanted = peer_hw_cursor_passthrough.load(Ordering::Acquire);
        // Cursor polling & R7 hardware cursor passthrough gate (runs on Capture thread).
        // Keep headless/VDD fallback enabled for HW-cursor controllers too so virtual displays
        // never emit visible=false before a genuine OS cursor appears.
        let cursor_changed = cursor_overlay.poll_with_fallback(draw_cursor || hw_wanted);
        if resend_cursor_flag.swap(false, Ordering::AcqRel) {
            cursor_overlay.force_resend_shape();
        }
        if let Some(shape) = cursor_overlay.take_shape_update() {
            let _ = cursor_tx.send(shape);
        }
        // C4-2: Frame-level Single-Source-of-Truth cursor ownership contract:
        // - If client explicitly hid Host cursor (`!draw_cursor`, e.g. mobile virtual cursor),
        //   NEVER allow oversize (>64x64) fallback to force-bake the OS cursor into video!
        // - `FLAG_CURSOR_OMITTED` is 100% synchronized with `(capturer_omits_cursor && !bake_cursor)`:
        //   if the capture backend forces cursor baking (legacy WGC), NEVER lie by setting the flag!
        let hw_eligible = cursor_overlay.cursor_eligible_for_hw_passthrough();
        let cursor_ownership = resolve_frame_cursor_ownership(
            draw_cursor,
            hw_wanted,
            capturer.supports_cursor_omission(),
            hw_eligible,
        );
        let cursor_vis_toggled = draw_cursor != prev_draw_cursor
            || cursor_ownership.cursor_omitted != prev_cursor_omitted;
        prev_draw_cursor = draw_cursor;
        prev_cursor_omitted = cursor_ownership.cursor_omitted;
        hw_cursor_omitted_active.store(cursor_ownership.cursor_omitted, Ordering::Release);
        let bake_cursor = cursor_ownership.bake_cursor;
        let extra_flags = if cursor_ownership.cursor_omitted {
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
                ..Default::default()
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
                    let was_first_frame = !capturer_delivered_real_frame;
                    capturer_delivered_real_frame = true;
                    wgc_zero_frame_retries = 0;
                    let now = Instant::now();
                    // D2 IOCTL 0x805：仅按当前采集显示器 GDI 设备名精确匹配虚拟屏脏矩形；扩展屏模式绝不跨屏误读
                    let vdd_dirty = query_vdd_dirty_rects_for_capture(
                        qlink_vdd::VirtualDisplayManager::global(),
                        cur_gdi_name.as_deref(),
                    );
                    let (mut damage_ratio, mut vdd_static_or_pointer_only) =
                        fuse_vdd_dirty_damage_ratio(capturer.last_damage_ratio(), vdd_dirty.as_ref());
                    let cur_delta_bytes = delta_frame_bytes.load(Ordering::Acquire);
                    let cur_idr_bytes = last_idr_bytes.load(Ordering::Acquire);

                    // All-Path Black-Frame Watchdog (WGC + DXGI):
                    // A real desktop IDR compresses to >=15KB, whereas a zombie all-black #000000
                    // surface compresses its IDR to <=4KB. Uses exponential backoff (1s -> 2s -> 5s)
                    // with NO `recoveries < 3` hard cap so prolonged Winlogon/DWM stalls always heal.
                    let locked_now = system_ops::is_workstation_locked();
                    if (!locked_now || service_win::is_running_as_system())
                        && capturer_opened_at.elapsed() >= Duration::from_millis(900)
                        && cur_idr_bytes > 0
                        && cur_idr_bytes <= 4_096
                        && cur_delta_bytes <= 512
                    {
                        let since = *black_idr_since.get_or_insert(now);
                        let backoff = black_frame_backoff_duration(black_recoveries);
                        if since.elapsed() >= backoff {
                            black_recoveries = black_recoveries.saturating_add(1);
                            black_idr_since = None;
                            tracing::warn!(
                                capture = capturer.mode_label(),
                                idr_bytes = cur_idr_bytes,
                                delta_bytes = cur_delta_bytes,
                                recovery_attempt = black_recoveries,
                                backoff_ms = backoff.as_millis() as u64,
                                "All-path black-frame watchdog detected tiny IDR (<=4KB); refreshing InputDesktop & rebuilding capturer+encoder"
                            );
                            if let Some(binding) = input_desktop.as_mut() {
                                let _ = binding.refresh();
                            } else {
                                input_desktop = desktop::InputDesktop::new().ok();
                            }
                            if matches!(capturer, capture::WinCapturer::Wgc(_)) && black_recoveries >= 2 {
                                force_dxgi_reload = true;
                            }
                            reload_capture.store(true, Ordering::Release);
                            force_idr.store(true, Ordering::Release);
                            continue;
                        }
                    } else if locked_now
                        && !service_win::is_running_as_system()
                        && cur_idr_bytes > 0
                        && cur_idr_bytes <= 4_096
                    {
                        set_desktop_blocked_reason("winlogon_requires_service");
                    } else {
                        black_idr_since = None;
                        if cur_idr_bytes > 8_000 {
                            black_recoveries = 0;
                            set_desktop_blocked_reason("");
                        }
                    }

                    let has_pending_ltr = pending_ltr_invalidate
                        .lock()
                        .is_ok_and(|q| !q.is_empty());
                    let force_active_now = was_first_frame
                        || (cursor_changed && bake_cursor)
                        || cursor_vis_toggled
                        || want_idr
                        || has_pending_ltr;

                    // C4-1: Static-Desktop Gate combining GPU 64x36 VRAM block-diff (primary,
                    // 0 full-frame readback, skips NVENC directly in VramEncodeWorker to 1-2 Hz)
                    // with resolution-adaptive Schmitt Trigger byte-hysteresis fallback (replaces
                    // the broken fixed 2.8KB threshold that failed on 2556x1179 / 1440P VDDs).
                    let gpu_dirty_now = worker.gpu_dirty_blocks.load(Ordering::Acquire);
                    let gpu_diff_active = gpu_dirty_now != u32::MAX;
                    let mut byte_fallback_static = false;
                    if gpu_diff_active {
                        wgc_static_gate.reset();
                        if !force_active_now
                            && worker.gpu_static_active.load(Ordering::Acquire)
                            && gpu_dirty_now == 0
                        {
                            vdd_static_or_pointer_only = true;
                            damage_ratio = 0.0;
                        }
                    } else if matches!(capturer, capture::WinCapturer::Wgc(_)) && vdd_dirty.is_none()
                    {
                        if wgc_static_gate.evaluate_bytes_hysteresis(
                            now,
                            enc_w,
                            enc_h,
                            cur_idr_bytes,
                            cur_delta_bytes,
                            force_active_now,
                        ) {
                            vdd_static_or_pointer_only = true;
                            damage_ratio = 0.0;
                            byte_fallback_static = true;
                        }
                    } else {
                        wgc_static_gate.reset();
                    }

                    let keepalive_due = last_emit.elapsed() >= keepalive_iv;
                    if was_first_frame || !vdd_static_or_pointer_only {
                        last_damage_at = now;
                    }
                    // When GPU 64x36 diff is active, keep capture polling at `frame_interval`
                    // (0ms wakeup latency on next VSync!) because `VramEncodeWorker` already skips
                    // identical frames at zero NVENC cost. Only pace the capture loop when falling
                    // back to byte-only hysteresis.
                    let pace_interval = if byte_fallback_static && !force_active_now {
                        keepalive_iv
                    } else {
                        frame_interval
                    };
                    // 若 0x805 或 WGC 静态门控确认当前屏为静态/仅指针且无光标/IDR/保活/LTR 刚需，
                    // 以 0.0 与低字节基准喂给 ContentProbe，避免 WGC 固定 0.25 导致高活动误判
                    let observed_bytes = if !was_first_frame
                        && vdd_static_or_pointer_only
                        && !(cursor_changed && bake_cursor)
                        && !cursor_vis_toggled
                        && !want_idr
                        && !keepalive_due
                        && !has_pending_ltr
                    {
                        1_200
                    } else {
                        cur_delta_bytes
                    };
                    observe_capture_content_probe(
                        &mut content_probe,
                        normalize_content,
                        damage_ratio,
                        observed_bytes,
                        (enc_w, enc_h),
                        pace_interval,
                        active_codec,
                        now,
                    );
                    rate_limiter.record_emitted_with_interval(now, pace_interval);
                    cadence.started(capture_started, pace_interval);
                    last_emit = now;
                    continue;
                }
                Ok(capture::DxgiAcquireOutcome::PointerOnly) => {
                    let keepalive_due = last_emit.elapsed() >= keepalive_iv;
                    let has_pending_ltr = pending_ltr_invalidate
                        .lock()
                        .is_ok_and(|q| !q.is_empty());
                    let cursor_republish = (cursor_changed && bake_cursor) || cursor_vis_toggled;
                    let control_republish = (want_idr || has_pending_ltr)
                        && last_republish_at.elapsed() >= Duration::from_millis(120);
                    if cursor_republish || control_republish || keepalive_due {
                        let reemit_meta = qlink_win_codec::vram_ring::CapturedSlotMeta {
                            capture_started,
                            cap_delta_10us,
                            extra_flags,
                            hdr_tonemapped: false,
                            cursor_baked_needed: bake_cursor,
                            cursor_patch,
                            force_idr: want_idr,
                            ..Default::default()
                        };
                        if worker.ring.republish_last(reemit_meta) {
                            let now = Instant::now();
                            let republish_pace = if cursor_republish {
                                frame_interval
                            } else {
                                keepalive_iv
                            };
                            observe_capture_content_probe(
                                &mut content_probe,
                                normalize_content,
                                0.0,
                                1_200,
                                (enc_w, enc_h),
                                republish_pace,
                                active_codec,
                                now,
                            );
                            rate_limiter.record_emitted_with_interval(now, republish_pace);
                            cadence.started(capture_started, republish_pace);
                            last_emit = now;
                            last_republish_at = now;
                        }
                    }
                    continue;
                }
                Ok(capture::DxgiAcquireOutcome::Timeout) => {
                    // Universal Topology-Stale Watchdog (runs for BOTH DXGI & WGC even after frames were
                    // delivered): detects dead/closed WGC virtual monitors or monitor resize on `sr:off`
                    // so the stream NEVER gets trapped re-encoding a frozen frame at 15Hz keepalive!
                    if last_topo_check.elapsed() >= Duration::from_millis(500) {
                        last_topo_check = Instant::now();
                        if let Some(reason) = capturer.check_topology_stale(active_disp) {
                            tracing::warn!(
                                display = active_disp,
                                reason,
                                capture = capturer.mode_label(),
                                "Capture topology became stale during timeout; triggering immediate reopen"
                            );
                            reload_capture.store(true, Ordering::Release);
                            continue;
                        }
                    }
                    // Post-Modeset Dead-Capture Watchdog (both DXGI and WGC):
                    // 1. If 0 real frames arrived within 1.2s of open -> recover backend.
                    // 2. Even if 1 transitional modeset frame arrived (`capturer_delivered_real_frame`),
                    //    if we are within 5s of open AND `last_damage_at` has been frozen >=1.8s on a
                    //    freshly reopened capturer -> force reopen once (kills the 28s `sr:off` freeze!).
                    let post_modeset_stuck = matches!(capturer, capture::WinCapturer::Wgc(_))
                        && capturer_opened_at.elapsed() >= Duration::from_millis(1800)
                        && capturer_opened_at.elapsed() <= Duration::from_millis(5000)
                        && last_damage_at.elapsed() >= Duration::from_millis(1800)
                        && wgc_zero_frame_retries == 0;
                    if (!capturer_delivered_real_frame
                        && capturer_opened_at.elapsed() >= Duration::from_millis(1200))
                        || post_modeset_stuck
                    {
                        let was_wgc = matches!(capturer, capture::WinCapturer::Wgc(_));
                        tracing::warn!(
                            display = active_disp,
                            width = cur_rect.2,
                            height = cur_rect.3,
                            capture = capturer.mode_label(),
                            "Capture delivered 0 real frames for 1200ms; auto-recovering capture backend"
                        );
                        qlink_media::diagnostics::dev_telemetry().emit(
                            "WARN",
                            "CONNECTED",
                            "media.capture",
                            if was_wgc { "wgc_zero_frame_reopen" } else { "dxgi_zero_frame_fallback_wgc" },
                            "ok",
                            1200,
                            "",
                            "",
                            &serde_json::json!({
                                "display": active_disp,
                                "width": cur_rect.2,
                                "height": cur_rect.3,
                            }).to_string(),
                        );
                        let recovered = if was_wgc {
                            wgc_zero_frame_retries = wgc_zero_frame_retries.saturating_add(1);
                            if wgc_zero_frame_retries == 1 {
                                // First WGC stall (e.g. transitional monitor right after sr:off): retry open once.
                                capture::WinCapturer::open(active_disp)
                                    .or_else(|_| capture::GdiCapturer::open_display(active_disp).map(capture::WinCapturer::Gdi))
                            } else {
                                // Repeated WGC 0-frame stall: fall back cleanly to DXGI/GDI instead of looping WGC!
                                capture::DxgiCapturer::open(active_disp)
                                    .map(capture::WinCapturer::Dxgi)
                                    .or_else(|_| capture::GdiCapturer::open_display(active_disp).map(capture::WinCapturer::Gdi))
                            }
                        } else {
                            capture::WinCapturer::open_wgc_or_gdi(active_disp)
                        };
                        if let Ok(new_cap) = recovered {
                            capturer = new_cap;
                            capturer_opened_at = Instant::now();
                            capturer_delivered_real_frame = false;
                            headroom_fps_cap.store(0, Ordering::Release);
                            user_fps_epoch.fetch_add(1, Ordering::Release);
                            update_capture_label(&capturer);
                            cur_rect = capturer.rect();
                            if let Ok(mut g) = active_monitor_rect.lock() {
                                *g = cur_rect;
                            }
                            cur_gdi_name = resolve_capture_gdi_device_name(active_disp, cur_rect);
                            last_frame = None;
                            failed_reconfig = None;
                            hdr_vram_disabled = false;
                            let br_now = target_bitrate.load(Ordering::Relaxed);
                            let pmw = peer_max_w.load(Ordering::Acquire);
                            let pmh = peer_max_h.load(Ordering::Acquire);
                            let user_tier_br = manual_tier_kbps.load(Ordering::Acquire);
                            let eff_tier_br = if user_tier_br > 0 { user_tier_br.max(br_now) } else { br_now };
                            let (new_ew, new_eh) = if qlink_vdd::VirtualDisplayManager::global().is_solo_mode_active()
                                && user_scale_pct.load(Ordering::Acquire) >= 100
                            {
                                solo_encode_size((cur_rect.2, cur_rect.3), (max_encode_w.load(Ordering::Acquire), max_encode_h.load(Ordering::Acquire)), (pmw, pmh))
                            } else {
                                let (eff_pmw, eff_pmh) = compute_tier_peer_bounds(
                                    eff_tier_br,
                                    pmw,
                                    pmh,
                                    peer_is_mobile.load(Ordering::Acquire),
                                );
                                let min_nonzero = |a: u32, b: u32| match (a, b) {
                                    (0, x) | (x, 0) => x,
                                    (x, y) => x.min(y),
                                };
                                let tier_ceil_w = min_nonzero(max_encode_w.load(Ordering::Acquire), eff_pmw);
                                let tier_ceil_h = min_nonzero(max_encode_h.load(Ordering::Acquire), eff_pmh);
                                compute_tier_encode_dimensions(
                                    cur_rect.2,
                                    cur_rect.3,
                                    tier_ceil_w,
                                    tier_ceil_h,
                                    user_scale_pct.load(Ordering::Acquire),
                                    eff_tier_br,
                                )
                            };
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
                                prefer_hw_now,
                                true,
                                vram_disabled_now,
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
                            continue;
                        }
                    }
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
                                    ..Default::default()
                                };
                                if worker
                                    .ring
                                    .publish_bgra_cpu_seed(&seed.bgra, seed.stride, seed_meta)
                                    .is_ok()
                                {
                                    let now = Instant::now();
                                    rate_limiter.record_emitted_with_interval(now, frame_interval);
                                    cadence.started(capture_started, frame_interval);
                                    last_emit = now;
                                }
                            }
                        }
                    } else {
                        // Honest static FPS telemetry: when the capturer has NOT yet produced any
                        // real frame (e.g. stalled on lock screen or post-modeset), NEVER republish
                        // stale frozen frames at 90fps — cap to honest <=2fps keepalive!
                        let stale_frozen_cap = keepalive_iv.max(Duration::from_millis(500));
                        let keepalive_due = if capturer_delivered_real_frame {
                            last_emit.elapsed() >= keepalive_iv
                        } else {
                            last_emit.elapsed() >= stale_frozen_cap
                        };
                        let has_pending_ltr = pending_ltr_invalidate
                            .lock()
                            .is_ok_and(|q| !q.is_empty());
                        let cursor_republish = capturer_delivered_real_frame
                            && ((cursor_changed && bake_cursor) || cursor_vis_toggled);
                        let control_republish = capturer_delivered_real_frame
                            && (want_idr || has_pending_ltr)
                            && last_republish_at.elapsed() >= Duration::from_millis(120);
                        if cursor_republish || control_republish || keepalive_due {
                            let reemit_meta = qlink_win_codec::vram_ring::CapturedSlotMeta {
                                capture_started,
                                cap_delta_10us,
                                extra_flags,
                                hdr_tonemapped: false,
                                cursor_baked_needed: bake_cursor,
                                cursor_patch,
                                force_idr: want_idr,
                                ..Default::default()
                            };
                            if worker.ring.republish_last(reemit_meta) {
                                let now = Instant::now();
                                let republish_pace = if cursor_republish {
                                    frame_interval
                                } else if capturer_delivered_real_frame {
                                    keepalive_iv
                                } else {
                                    stale_frozen_cap
                                };
                                observe_capture_content_probe(
                                    &mut content_probe,
                                    normalize_content,
                                    0.0,
                                    1_200,
                                    (enc_w, enc_h),
                                    republish_pace,
                                    active_codec,
                                    now,
                                );
                                rate_limiter.record_emitted_with_interval(now, republish_pace);
                                cadence.started(capture_started, republish_pace);
                                last_emit = now;
                                last_republish_at = now;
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
                    if err_msg.contains("DXGI_ERROR_ACCESS_LOST")
                        && !capture::WinCapturer::prefers_wgc_for_display(active_disp)
                    {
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
                        capturer_opened_at = Instant::now();
                        capturer_delivered_real_frame = false;
                        update_capture_label(&capturer);
                        cur_rect = capturer.rect();
                        if let Ok(mut g) = active_monitor_rect.lock() {
                            *g = cur_rect;
                        }
                        cur_gdi_name = resolve_capture_gdi_device_name(active_disp, cur_rect);
                        last_frame = None;
                        hdr_vram_disabled = false;
                        let br_now = target_bitrate.load(Ordering::Relaxed);
                        let pmw = peer_max_w.load(Ordering::Acquire);
                        let pmh = peer_max_h.load(Ordering::Acquire);
                        let (eff_pmw, eff_pmh) = effective_peer_bounds_for_stream(
                            pmw,
                            pmh,
                            br_now,
                            cur_rect.2,
                            cur_rect.3,
                            peer_is_mobile.load(Ordering::Acquire),
                        );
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
                            prefer_hw_now,
                            true,
                            vram_disabled_now,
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
        // FALLBACK PATH: GDI (UAC / RDP / Winlogon / headless) or single-thread fallback
        // =========================================================================
        let mut used_vram_path = false;
        let mut gdi_frame_all_black = false;
        let mut drop_fallback_gpu = false;
        let captured = match (&mut capturer, fallback_gpu.as_ref()) {
            (capture::WinCapturer::Gdi(gdi), Some(gpu)) => {
                let gdi_w = gdi.width;
                let gdi_h = gdi.height;
                let gdi_stride = (gdi_w as usize) * 4;
                // Skip encoding identical static GDI frames (cuts Winlogon static lock-screen
                // runaway from 15.6 Mbps @ 60fps down to <0.15 Mbps keepalive!)
                match gdi.capture_slice_if_changed() {
                    Ok(Some(slice)) => {
                        gdi_frame_all_black = capture::GdiCapturer::is_bgra_all_black(slice);
                        if gpu.upload_desktop_bgra(slice, gdi_stride).is_ok() {
                            used_vram_path = true;
                            true
                        } else {
                            // CRITICAL C1.2 FIX: Under Winlogon, GPU upload can fail while GDI
                            // BitBlt succeeded! Never drop the frame with `continue` — immediately
                            // drop `fallback_gpu` and hand the captured BGRA frame to CPU encode!
                            tracing::warn!(
                                "GDI fallback_gpu upload failed (Winlogon/D3D11 lost); switching immediately to CPU BGRA->NV12 encode"
                            );
                            drop_fallback_gpu = true;
                            last_frame = Some(capture::CapturedFrame {
                                width: gdi_w,
                                height: gdi_h,
                                stride: gdi_stride,
                                bgra: slice.to_vec(),
                            });
                            used_vram_path = false;
                            true
                        }
                    }
                    Ok(None) => {
                        if gpu.has_desktop_frame() {
                            used_vram_path = true;
                            false
                        } else {
                            // Previous upload never populated GPU surface: reset hash and capture
                            // directly into CPU `last_frame` so lock screen NEVER hangs 0 frames!
                            gdi.reset_frame_hash();
                            if let Ok(f) = gdi.capture() {
                                gdi_frame_all_black = capture::GdiCapturer::is_bgra_all_black(&f.bgra);
                                last_frame = Some(f);
                                drop_fallback_gpu = true;
                                used_vram_path = false;
                                true
                            } else {
                                false
                            }
                        }
                    }
                    Err(_) => {
                        if let Ok(f) = gdi.capture() {
                            gdi_frame_all_black = capture::GdiCapturer::is_bgra_all_black(&f.bgra);
                            last_frame = Some(f);
                            true
                        } else {
                            false
                        }
                    }
                }
            }
            (capture::WinCapturer::Gdi(gdi), None) => {
                let gdi_w = gdi.width;
                let gdi_h = gdi.height;
                let gdi_stride = (gdi_w as usize) * 4;
                // Static-frame dedup for GDI + CPU/SW fallback (e.g. Winlogon or post-watchdog
                // fallback): avoid burning full-FPS CPU SW encode when screen pixels are unchanged.
                match gdi.capture_slice_if_changed() {
                    Ok(Some(slice)) => {
                        gdi_frame_all_black = capture::GdiCapturer::is_bgra_all_black(slice);
                        last_frame = Some(capture::CapturedFrame {
                            width: gdi_w,
                            height: gdi_h,
                            stride: gdi_stride,
                            bgra: slice.to_vec(),
                        });
                        true
                    }
                    Ok(None) => {
                        if last_frame.is_some() {
                            false
                        } else {
                            gdi.reset_frame_hash();
                            if let Ok(f) = gdi.capture() {
                                gdi_frame_all_black =
                                    capture::GdiCapturer::is_bgra_all_black(&f.bgra);
                                last_frame = Some(f);
                                true
                            } else {
                                false
                            }
                        }
                    }
                    Err(_) => {
                        if let Ok(f) = gdi.capture() {
                            gdi_frame_all_black = capture::GdiCapturer::is_bgra_all_black(&f.bgra);
                            last_frame = Some(f);
                            true
                        } else {
                            false
                        }
                    }
                }
            }
            _ => match capturer.acquire_next(wait_ms) {
                Ok(Some(f)) => {
                    gdi_frame_all_black = capture::GdiCapturer::is_bgra_all_black(&f.bgra);
                    last_frame = Some(f);
                    true
                }
                Ok(None) => {
                    if last_frame.is_none() {
                        if let Ok(mut gdi) = capture::GdiCapturer::open_display(active_disp) {
                            if let Ok(seed) = gdi.capture() {
                                gdi_frame_all_black =
                                    capture::GdiCapturer::is_bgra_all_black(&seed.bgra);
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
                        cur_gdi_name = resolve_capture_gdi_device_name(active_disp, cur_rect);
                        last_frame = None;
                        failed_reconfig = None;
                        hdr_vram_disabled = false;
                        let br_now = target_bitrate.load(Ordering::Relaxed);
                        let pmw = peer_max_w.load(Ordering::Acquire);
                        let pmh = peer_max_h.load(Ordering::Acquire);
                        let (eff_pmw, eff_pmh) = effective_peer_bounds_for_stream(
                            pmw,
                            pmh,
                            br_now,
                            cur_rect.2,
                            cur_rect.3,
                            peer_is_mobile.load(Ordering::Acquire),
                        );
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
                            prefer_hw_now,
                            true,
                            vram_disabled_now,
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

        if drop_fallback_gpu {
            fallback_gpu = None;
            if let Some(ref mut enc) = fallback_encoder {
                enc.disable_zero_copy();
            }
        }

        // All-path black-frame & Winlogon access-denied watchdog for GDI / fallback capture:
        // When `black_idr_since` is already armed, consecutive identical black frames return
        // `Ok(None)` (`captured == false`) from hash-dedup; still evaluate the backoff timer
        // unconditionally so recovery fires on time without waiting for `keepalive_iv`.
        let locked_now = system_ops::is_workstation_locked();
        if captured && !gdi_frame_all_black {
            black_idr_since = None;
            black_recoveries = 0;
            if !first_frame_wd.diagnostic_reported {
                set_desktop_blocked_reason("");
            }
        } else if (captured && gdi_frame_all_black) || black_idr_since.is_some() {
            if locked_now && !service_win::is_running_as_system() {
                set_desktop_blocked_reason("winlogon_requires_service");
                black_idr_since = None;
            } else {
                let now = Instant::now();
                let since = *black_idr_since.get_or_insert(now);
                let backoff = black_frame_backoff_duration(black_recoveries);
                if since.elapsed() >= backoff {
                    black_recoveries = black_recoveries.saturating_add(1);
                    black_idr_since = None;
                    tracing::warn!(
                        capture = capturer.mode_label(),
                        locked = locked_now,
                        recovery_attempt = black_recoveries,
                        backoff_ms = backoff.as_millis() as u64,
                        "GDI/fallback black-frame watchdog sampled all-zero pixels; refreshing InputDesktop & rebuilding capturer"
                    );
                    if let Some(binding) = input_desktop.as_mut() {
                        let _ = binding.refresh();
                    } else {
                        input_desktop = desktop::InputDesktop::new().ok();
                    }
                    reload_capture.store(true, Ordering::Release);
                    force_idr.store(true, Ordering::Release);
                    continue;
                }
            }
        }

        let capture_done = Instant::now();
        let cap_delta_10us = qlink_proto::media::us_to_10us(
            capture_done.saturating_duration_since(capture_started).as_micros() as u64,
        );
        let want_idr = force_idr.load(Ordering::Acquire);
        let has_pending_ltr = pending_ltr_invalidate
            .lock()
            .is_ok_and(|q| !q.is_empty());
        let keepalive_due = last_emit.elapsed() >= keepalive_iv;
        if !captured
            && !(cursor_changed && bake_cursor)
            && !want_idr
            && !has_pending_ltr
            && !keepalive_due
        {
            continue;
        }
        if used_vram_path {
            if fallback_gpu.as_ref().is_none_or(|g| !g.has_desktop_frame()) {
                // Never stall forever with 0 frames when GPU surface is missing: grab CPU frame
                // immediately if GDI is active so lock screen renders in <500ms.
                if let capture::WinCapturer::Gdi(ref mut gdi) = capturer {
                    gdi.reset_frame_hash();
                    if let Ok(f) = gdi.capture() {
                        last_frame = Some(f);
                        used_vram_path = false;
                        fallback_gpu = None;
                    } else {
                        continue;
                    }
                } else {
                    continue;
                }
            }
        } else if last_frame.is_none() {
            continue;
        }
        let Some(ref mut encoder) = fallback_encoder else {
            continue;
        };

        let mut ltr_fallback_idr = false;
        let mut ltr_invalidated_ok = false;
        let pending_bad_ts = pending_ltr_invalidate
            .lock()
            .ok()
            .and_then(|mut q| q.pop_front());
        if let Some(bad_ts) = pending_bad_ts {
            let single_viewer = capture_reg.total_subscriber_count() <= 1;
            if single_viewer && !qlink_win_codec::nvenc::is_ltr_disabled() {
                if encoder.supports_ltr() && encoder.invalidate_ref_frame(bad_ts) {
                    ltr_invalidated_ok = true;
                } else {
                    ltr_fallback_idr = true;
                }
            } else {
                ltr_fallback_idr = true;
            }
        }
        let do_idr = force_idr.swap(false, Ordering::AcqRel) || wait_idr_after_drop || ltr_fallback_idr;
        let frame_extra_flags = if ltr_invalidated_ok && !do_idr {
            extra_flags | qlink_proto::media::FLAG_LTR_RECOVERY
        } else {
            extra_flags
        };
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
                    tracing::warn!(error = %e, "GPU VideoProcessor render failed; disabling fallback GPU converter and retrying CPU encode");
                    fallback_gpu = None;
                    encoder.disable_zero_copy();
                    if let capture::WinCapturer::Gdi(ref mut gdi) = capturer {
                        gdi.reset_frame_hash();
                        if let Ok(f) = gdi.capture() {
                            last_frame = Some(f);
                        }
                    }
                    if let Some(ref frame) = last_frame {
                        encoder.encode_bgra(&frame.bgra, frame.width, frame.height, frame.stride, do_idr)
                    } else {
                        Err(e)
                    }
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
                    let pkt_len = pkt.data.len();
                    if keyframe {
                        last_idr_bytes.store(pkt_len, Ordering::Release);
                    } else {
                        delta_frame_bytes.store(pkt_len, Ordering::Release);
                    }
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
                        extra_flags: if keyframe { extra_flags } else { frame_extra_flags },
                        encode_timestamp: pkt.encode_timestamp,
                    });
                    let _ = capture_reg.fanout_frame(disp_key, tier, shared);
                }
                if produced {
                    capturer_delivered_real_frame = true;
                    last_emit = completed_at;
                    consecutive_encode_errors = 0;
                    consecutive_empty_zero_copy = 0;
                    // Also check encoded IDR size for GDI all-path black-frame watchdog:
                    let cur_idr_sz = last_idr_bytes.load(Ordering::Acquire);
                    if (!locked_now || service_win::is_running_as_system())
                        && capturer_opened_at.elapsed() >= Duration::from_millis(900)
                        && cur_idr_sz > 0
                        && cur_idr_sz <= 4_096
                        && delta_frame_bytes.load(Ordering::Acquire) <= 512
                    {
                        let since = *black_idr_since.get_or_insert(completed_at);
                        let backoff = black_frame_backoff_duration(black_recoveries);
                        if since.elapsed() >= backoff {
                            black_recoveries = black_recoveries.saturating_add(1);
                            black_idr_since = None;
                            tracing::warn!(
                                idr_bytes = cur_idr_sz,
                                recovery_attempt = black_recoveries,
                                "GDI/fallback encoded tiny IDR (<=4KB); refreshing InputDesktop & rebuilding capturer+encoder"
                            );
                            if let Some(binding) = input_desktop.as_mut() {
                                let _ = binding.refresh();
                            } else {
                                input_desktop = desktop::InputDesktop::new().ok();
                            }
                            reload_capture.store(true, Ordering::Release);
                            force_idr.store(true, Ordering::Release);
                        }
                    } else if cur_idr_sz > 8_000 {
                        black_idr_since = None;
                        black_recoveries = 0;
                        set_desktop_blocked_reason("");
                    }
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
                // On lock screen or CPU-only fallback (`fallback_gpu.is_none()`), immediately swap
                // to software H.264 MFT on the 1st error so the initial lock-screen frame arrives <500ms!
                let sw_threshold = if locked_now || fallback_gpu.is_none() { 1 } else { 3 };
                if consecutive_encode_errors >= sw_threshold {
                    let br_now = target_bitrate.load(Ordering::Relaxed);
                    tracing::warn!(
                        threshold = sw_threshold,
                        "Fallback encoder failed; switching to CPU BGRA->NV12 software H.264 encoder"
                    );
                    fallback_gpu = None;
                    if let Ok(mut fb_enc) = qlink_win_codec::mf_h264::MfH264Encoder::new(
                        enc_w,
                        enc_h,
                        cur_fps,
                        br_now,
                        false,
                    ) {
                        fallback_applied_fps = fb_enc.fps;
                        publish_fallback_state(&fb_enc, fb_enc.fps.min(cur_fps), br_now, enc_w, enc_h);
                        // Encode the waiting `last_frame` right away so lock screen never waits another tick!
                        if let Some(ref frame) = last_frame {
                            if let Ok(pkts) = fb_enc.encode_bgra(&frame.bgra, frame.width, frame.height, frame.stride, true) {
                                let now = Instant::now();
                                let wc = fb_enc.codec.to_wire_u8();
                                for pkt in pkts {
                                    if pkt.keyframe {
                                        last_idr_bytes.store(pkt.data.len(), Ordering::Release);
                                    }
                                    let fid = frame_seq.fetch_add(1, Ordering::Relaxed);
                                    let shared = Arc::new(capture_registry::SharedEncodedFrame {
                                        frame_id: fid,
                                        codec: wc,
                                        keyframe: pkt.keyframe,
                                        data: Arc::from(pkt.data),
                                        encoded_at: now,
                                        capture_started,
                                        cap_delta_10us,
                                        enc_delta_10us: 0,
                                        extra_flags,
                                        encode_timestamp: pkt.encode_timestamp,
                                    });
                                    let _ = capture_reg.fanout_frame(disp_key, tier, shared);
                                }
                                capturer_delivered_real_frame = true;
                                last_emit = now;
                            }
                        }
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
    let mut adpcm_fec = AudioXorFecEncoder::with_group_size(2);
    let mut opus = OpusStereoEncoder::new().ok();
    // 2+1 low-latency Opus XOR-FEC: recovers ANY single lost packet within 1 frame (20ms) instead of
    // waiting 3 frames (60-75ms), eliminating silence-chop underruns on Wi-Fi/5G jitter!
    let mut opus_fec = AudioXorFecEncoder::with_group_size(2);
    let mut seq = 1u32;
    let mut ts_48k = 0u32;
    let mut silent_tail_frames = 0u32;
    let mut empty_since: Option<Instant> = None;
    let mut disc_win_start = Instant::now();
    let mut disc_win_count: u32 = 0;

    let waiter = qlink_win_codec::timer::HiResWaiter::new();
    let _mmcss_guard = qlink_win_codec::timer::MmcssGuard::enter("Pro Audio");
    let _media_timing = qlink_win_codec::timer::MediaTimingGuard::enter();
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
            // Endpoint invalidated (e.g. VDD Super-Res display switch / HDMI audio reset / APO reload):
            // retry with progressive backoff up to 30 times (~8s) instead of killing audio permanently!
            const REOPEN_DELAYS_MS: [u64; 6] = [50, 80, 120, 200, 350, 500];
            let mut reopened = None;
            for attempt in 0..30usize {
                let wait_ms = REOPEN_DELAYS_MS[attempt.min(REOPEN_DELAYS_MS.len() - 1)];
                waiter.sleep_for(Duration::from_millis(wait_ms));
                let (w_opus, w_adpcm) = reg.active_codec_demands();
                if !w_opus && !w_adpcm {
                    break;
                }
                if let Ok(fresh) = WasapiLoopback::open() {
                    tracing::info!(attempt = attempt + 1, "WASAPI Loopback recovered after audio endpoint reset");
                    reopened = Some(fresh);
                    break;
                }
            }
            match reopened {
                Some(fresh) => {
                    loopback = fresh;
                    pcm_accum.clear();
                    adpcm.reset();
                    adpcm_fec.reset();
                    if let Some(ref mut enc) = opus { enc.reset(); }
                    opus_fec.reset();
                    reg.reset_dsp();
                    continue;
                }
                None => break,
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
                    adpcm_fec.reset();
                    if let Some(ref mut enc) = opus { enc.reset(); }
                    opus_fec.reset();
                }
            }
        }
        while pcm_accum.len() >= frame_i16 {
            let mut chunk: Vec<i16> = pcm_accum.drain(..frame_i16).collect();
            // Host 双向全双工 AEC3：仅当远端 Viewer 语音在最近 1500ms 内活跃时按 Mid/Side 保立体声剥离回声；
            // 远端无人连麦时 100% 旁路直通（0 音色损失、0 CPU 开销）。
            let _ = reg.process_loopback_stereo_20ms(&mut chunk);
            // Send 15 trailing silence frames (~300ms) before pausing transmission so natural
            // speech/scene gaps never cut out or trigger Opus encoder/decoder MDCT state desync!
            let silent = chunk.iter().all(|&s| s.unsigned_abs() < 4);
            if silent {
                silent_tail_frames = silent_tail_frames.saturating_add(1);
            } else {
                silent_tail_frames = 0;
            }
            if silent_tail_frames <= 15 {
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
                    let adpcm_fec_pkt = adpcm_fec.push(seq, &encoded);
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
                    if let Some(parity) = adpcm_fec_pkt {
                        let fec_pkt = SharedAudioPacket {
                            kind: qlink_proto::media::MEDIA_AUDIO_ADPCM_FEC,
                            seq,
                            timestamp_48k: ts_48k,
                            data: Arc::from(parity),
                        };
                        if want_adpcm {
                            let _ = reg.fanout(AudioCodecChoice::Adpcm, fec_pkt.clone());
                        }
                        if want_opus && opus.is_none() {
                            let _ = reg.fanout(AudioCodecChoice::Opus, fec_pkt);
                        }
                    }
                }
                // Advance `seq` ONLY when an actual packet is emitted so silence pauses never
                // create artificial sequence gaps or trigger false Viewer PLC/resync drops!
                seq = seq.wrapping_add(1);
            } else {
                // Keep Opus encoder MDCT state warm across silence pauses (only reset on WASAPI
                // device reopen); clear XOR-FEC group so stale silence doesn't mix with new speech.
                adpcm.reset();
                adpcm_fec.reset();
                opus_fec.reset();
            }
            ts_48k = ts_48k.wrapping_add(AUDIO_FRAME_SAMPLES as u32);
        }
        waiter.sleep_for(Duration::from_millis(5));
    }
}

fn effective_peer_bounds_for_stream(
    pmw: u32,
    pmh: u32,
    br_now: u32,
    cur_w: u32,
    cur_h: u32,
    is_mobile: bool,
) -> (u32, u32) {
    if qlink_vdd::VirtualDisplayManager::global().is_solo_mode_active() {
        let solo_w = cur_w.min(3840);
        let solo_h = cur_h.min(2160);
        return (
            if pmw > 0 { solo_w.min(pmw) } else { solo_w },
            if pmh > 0 { solo_h.min(pmh) } else { solo_h },
        );
    }
    compute_tier_peer_bounds(br_now, pmw, pmh, is_mobile)
}

fn activate_solo_vdd_super_res(
    w: u32,
    h: u32,
    sr_slot: &std::sync::atomic::AtomicU64,
    status_tx: &mpsc::UnboundedSender<String>,
) -> anyhow::Result<(u32, u32, u32, Vec<system_ops::DisplayDescriptor>, bool)> {
    // Snapshot native physical display resolutions + high refresh rates BEFORE entering Solo VDD
    // so `sr:off` ALWAYS restores exact native resolution AND original refresh rate (e.g. 144Hz)!
    system_ops::snapshot_physical_display_modes();
    let mgr = qlink_vdd::VirtualDisplayManager::global();
    mgr.refresh_backend();
    let snap = mgr.status_snapshot();
    if snap.backend == qlink_vdd::VddBackendKind::None {
        anyhow::bail!("未检测到虚拟超级屏驱动（Parsec VDD / Qlink VDD），请在桌面端设置安装驱动后重试");
    }

    let host_phys_hz = system_ops::primary_physical_refresh_hz();
    let vdd_hz = if w >= 3840 {
        60
    } else {
        host_phys_hz.clamp(60, 120)
    };

    let _ = status_tx.send(format!("sr_progress:creating:{w}x{h}"));
    let vdd_res = if let Some(existing_uid) = snap.active_monitor_uids.first() {
        let cfg_req = qlink_vdd::ConfigureVirtualDisplayReq {
            monitor_uid: Some(existing_uid.clone()),
            width: Some(w),
            height: Some(h),
            refresh_hz: Some(vdd_hz),
            scale_pct: Some(100), // Keep explicit 100% DPI on VDD reuse too (prevents sticky 4K->2K DPI bloat!)
            mode: Some(qlink_vdd::VirtualDisplayMode::Solo),
            hdr: None,
        };
        mgr.configure_virtual_display(cfg_req)
            .map(|d| (d.monitor_uid, d.gdi_device_name))
    } else {
        let req = qlink_vdd::CreateVirtualDisplayReq {
            width: w,
            height: h,
            refresh_hz: vdd_hz,
            scale_pct: 100, // Strict 100% — NEVER touch physical DPI scaling!
            mode: qlink_vdd::VirtualDisplayMode::Solo,
            hdr: false,
            auto_destroy_on_exit: true,
        };
        mgr.create_virtual_display(req)
            .map(|o| (o.display.monitor_uid, o.display.gdi_device_name))
    };

    let (uid, gdi_name) = vdd_res.map_err(|e| anyhow::anyhow!("创建虚拟超级屏失败: {e}"))?;
    let _ = status_tx.send(format!("sr_progress:switching:{w}x{h}"));

    let min_w = w.saturating_sub(16);
    let min_h = h.saturating_sub(16);
    let mut last_err = String::new();
    let mut last_max_w = 0u32;
    let mut last_max_h = 0u32;

    // Poll up to 4.5s (18 * 250ms) so Windows DWM/CCD finishes publishing Parsec/Qlink VDD modes
    // (especially 3840x2160 which frequently arrives 500-2500ms after Solo topology activation).
    for attempt in 0..18u32 {
        std::thread::sleep(Duration::from_millis(250));
        let displays = system_ops::enumerate_displays();
        let Some(v_disp) = displays
            .iter()
            .find(|d| {
                d.is_virtual
                    && (d.monitor_uid == uid || (!gdi_name.is_empty() && d.device_name == gdi_name))
            })
            .or_else(|| displays.iter().find(|d| d.is_virtual))
        else {
            last_err = format!("waiting for virtual display (attempt {attempt})");
            continue;
        };

        for mode_s in &v_disp.supported_modes {
            if let Some((mw_s, mh_s)) = mode_s.split_once('x') {
                if let (Ok(mw), Ok(mh)) = (mw_s.parse::<u32>(), mh_s.parse::<u32>()) {
                    if (mw as u64) * (mh as u64) > (last_max_w as u64) * (last_max_h as u64) {
                        last_max_w = mw;
                        last_max_h = mh;
                    }
                }
            }
        }

        let v_idx = v_disp.index;
        let high_hz_try = if w >= 3840 {
            Some(host_phys_hz.clamp(60, 120))
        } else {
            Some(vdd_hz)
        };
        let apply_res = system_ops::apply_display_resolution_with_hz(v_idx, w, h, high_hz_try)
            .or_else(|_| system_ops::apply_display_resolution_with_hz(v_idx, w, h, Some(vdd_hz)))
            .or_else(|_| system_ops::apply_display_resolution_with_hz(v_idx, w, h, Some(60)))
            .or_else(|_| system_ops::apply_display_resolution_with_hz(v_idx, w, h, None));
        match apply_res {
            Ok((aw, ah)) if aw >= min_w && ah >= min_h => {
                // Re-enumerate to confirm Windows actually committed the requested dimensions.
                let fresh = system_ops::enumerate_displays();
                if let Some(confirmed) = fresh
                    .iter()
                    .find(|d| d.is_virtual && d.width >= min_w && d.height >= min_h)
                {
                    let final_idx = confirmed.index;
                    let final_w = confirmed.width;
                    let final_h = confirmed.height;
                    sr_slot.store(0, Ordering::Release);
                    // A VDD mode is now installed, but it has not necessarily
                    // produced a new encoded frame yet. Report progress only.
                    let _ = status_tx.send(format!("sr_progress:encoding:{final_w}x{final_h}"));
                    tracing::info!(
                        req_w = w,
                        req_h = h,
                        vdd_idx = final_idx,
                        applied_w = final_w,
                        applied_h = final_h,
                        vdd_hz,
                        attempt,
                        "Activated TRUE native Solo Virtual Display super-resolution"
                    );
                    qlink_media::diagnostics::dev_telemetry().emit(
                        "INFO",
                        "CONNECTED",
                        "display.super_res",
                        "vdd_solo_activated",
                        "ok",
                        0,
                        "",
                        "",
                        &serde_json::json!({
                            "req_w": w, "req_h": h,
                            "applied_w": final_w, "applied_h": final_h,
                            "vdd_idx": final_idx, "vdd_hz": vdd_hz,
                            "attempt": attempt,
                        })
                        .to_string(),
                    );
                    return Ok((final_idx, final_w, final_h, fresh, false));
                }
                last_err = format!("OS has not yet committed {aw}x{ah}");
            }
            Ok((aw, ah)) => {
                last_err = format!("driver snapped {w}x{h} to {aw}x{ah}");
            }
            Err(e) => {
                last_err = e.to_string();
            }
        }
    }

    tracing::warn!(
        req_w = w,
        req_h = h,
        last_max_w,
        last_max_h,
        error = %last_err,
        "Solo Virtual Display failed to converge at requested resolution; restoring physical display"
    );
    let _ = mgr.destroy_virtual_display("all");
    std::thread::sleep(Duration::from_millis(250));
    if last_max_w > 0 && (w > last_max_w || h > last_max_h) {
        anyhow::bail!(
            "虚拟超级屏驱动未提供 {w}x{h} 模式（当前最高 {last_max_w}x{last_max_h}），请在桌面端更新虚拟屏驱动或在 Parsec VDD 中添加 4K 分辨率"
        );
    }
    anyhow::bail!("虚拟超级屏未能切换到 {w}x{h}（{last_err}），已自动恢复物理显示器")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn input_primary_scope_drop_closes_only_its_worker_and_normal_close_is_idempotent() {
        let make_handle = |worker_id| InputWorkerHandle {
            state: Arc::new((std::sync::Mutex::new(InputQueueState::default()), std::sync::Condvar::new())),
            perms: qlink_tools::SessionToolPermissions::new(true),
            diagnostic: Arc::new(std::sync::atomic::AtomicU8::new(0)),
            worker_id,
        };
        let old = make_handle(10);
        let next = make_handle(11);
        drop(old.clone()); // Ordinary callback handle clone is not the primary guard.
        assert!(!old.state.0.lock().unwrap().closed);
        {
            let _primary = InputWorkerSessionGuard(old.clone());
            let mut st = old.state.0.lock().unwrap();
            assert!(st.prepare_enqueue(1));
            st.latest_mouse = Some((1,0.5,0.5));
        } // Aborted/dropped primary future follows this same Drop path.
        let mut st = old.state.0.lock().unwrap();
        assert!(st.closed && st.release_all && st.latest_mouse.is_none());
        let generation = st.generation;
        assert!(st.take_batch().do_release_all);
        drop(st);
        old.shutdown(); // Normal cleanup or late duplicate callback.
        old.release_all(); // Late demote callback cannot reopen the queue.
        let st = old.state.0.lock().unwrap();
        assert_eq!(st.generation, generation);
        assert!(!st.release_all);
        assert!(!next.state.0.lock().unwrap().closed);
    }

    #[test]
    fn input_shutdown_discards_touch_discrete_hover_and_invalidates_inflight_generation() {
        use qlink_proto::control::{InputEvent, InputKind, MouseButton};
        let mut st = InputQueueState::default();
        assert!(st.prepare_enqueue(7));
        st.target_monitor = Some((0,0,1920,1080));
        st.latest_mouse = Some((10,0.5,0.5));
        st.enqueue_discrete(InputEvent { event: Some(InputKind::MouseButton(MouseButton { button: 1, pressed: true, input_seq: 0 })) });
        st.touch_frames.push_back(qlink_proto::media::FastTouchDatagram { seq: 4, contacts: Vec::new() });
        let old_generation = st.generation;
        let old_receipt = st.cap_epoch;
        st.request_release(true);
        assert!(!st.batch_is_current(old_generation, old_receipt));
        assert!(st.discrete.is_empty() && st.touch_frames.is_empty() && st.latest_mouse.is_none());
        assert!(!st.prepare_enqueue(8));
        // Even direct queue callers cannot append to a terminal worker.
        st.enqueue_discrete(InputEvent { event: Some(InputKind::MouseButton(MouseButton { button: 1, pressed: true, input_seq: 0 })) });
        let batch = st.take_batch();
        assert!(batch.closed && batch.do_release_all);
        assert!(batch.discrete_ev.is_none() && batch.touch_ev.is_none() && batch.mouse_opt.is_none() && batch.mon_opt.is_none());
    }

    #[test]
    fn input_release_precedes_new_generation_without_reordering_its_click() {
        use qlink_proto::control::{InputEvent, InputKind, MouseButton};
        let mut st = InputQueueState::default();
        assert!(st.prepare_enqueue(7));
        st.latest_mouse = Some((10,0.1,0.1));
        let old = st.take_batch();
        st.request_release(false);
        assert!(!st.batch_is_current(old.generation, old.cap_epoch));
        assert!(st.prepare_enqueue(7));
        st.target_monitor = Some((0,0,1920,1080));
        st.latest_mouse = Some((11,0.9,0.8));
        st.enqueue_discrete(InputEvent { event: Some(InputKind::MouseButton(MouseButton { button: 1, pressed: true, input_seq: 0 })) });
        let release = st.take_batch();
        assert!(release.do_release_all && !release.closed);
        assert!(release.mouse_opt.is_none() && release.discrete_ev.is_none() && release.mon_opt.is_none());
        let click = st.take_batch();
        assert!(!click.do_release_all);
        assert_eq!(click.mouse_opt, Some((11,0.9,0.8)));
        assert_eq!(click.mon_opt, Some((0,0,1920,1080)));
        assert!(matches!(click.discrete_ev.unwrap().event, Some(InputKind::MouseButton(_))));
        assert!(st.batch_is_current(click.generation, click.cap_epoch));
    }

    #[test]
    fn input_permission_epoch_change_flushes_old_batch_and_revocation_cannot_replay() {
        let perms = qlink_tools::SessionToolPermissions::new(true);
        let epoch = input_permission_epoch(&perms).unwrap();
        let mut st = InputQueueState::default();
        assert!(st.prepare_enqueue(epoch));
        st.latest_mouse = Some((1,0.1,0.1));
        let old = st.take_batch();
        perms.set_controller(false);
        assert_eq!(input_permission_epoch(&perms), None);
        perms.set_controller(true);
        let next = input_permission_epoch(&perms).unwrap();
        assert_ne!(next, epoch);
        assert!(st.prepare_enqueue(next));
        st.touch_frames.push_back(qlink_proto::media::FastTouchDatagram { seq: 2, contacts: Vec::new() });
        assert!(!st.batch_is_current(old.generation, old.cap_epoch));
        assert!(st.take_batch().do_release_all);
        let touch = st.take_batch();
        assert!(touch.touch_ev.is_some());
        assert!(st.batch_is_current(touch.generation, touch.cap_epoch));
    }

    #[test]
    fn input_shutdown_generation_and_owner_lease_prevent_late_old_release() {
        let gate = input_injection_lease::InputInjectionLease::default();
        let old = gate.allocate();
        let next = gate.allocate();
        assert!(gate.wait_acquire(old, Duration::ZERO));
        let mut st = InputQueueState::default();
        assert!(st.prepare_enqueue(1));
        st.latest_mouse = Some((1,0.1,0.1));
        let pending = st.take_batch();
        st.request_release(true);
        assert!(!st.batch_is_current(pending.generation, pending.cap_epoch));
        assert!(st.take_batch().do_release_all);
        assert!(!gate.wait_acquire(next, Duration::ZERO));
        let mut releases = 0;
        assert_eq!(gate.release_owned(old, || { releases += 1; true }), input_injection_lease::ReleaseOutcome::Released);
        assert!(gate.wait_acquire(next, Duration::ZERO));
        assert_eq!(gate.release_owned(old, || { releases += 1; true }), input_injection_lease::ReleaseOutcome::NotOwner);
        assert_eq!(releases, 1);
        assert!(gate.wait_acquire(next, Duration::ZERO));
    }

    #[test]
    fn interaction_backlog_keeps_click_position_and_drag_sequence() {
        use qlink_proto::control::{InputEvent, InputKind, MouseButton, MouseMoveAbs};
        let mut state = InputQueueState::default();
        let pos = |seq| InputEvent { event: Some(InputKind::MouseAbs(MouseMoveAbs {
            seq, x: 0.5, y: 0.5,
        })) };
        let button = |pressed| InputEvent { event: Some(InputKind::MouseButton(MouseButton {
            button: 1, pressed, input_seq: 0,
        })) };
        for seq in 1..=300 { state.enqueue_discrete(pos(seq)); }
        assert_eq!(state.discrete.len(), 32);
        assert_eq!(state.discrete.back(), Some(&pos(300)));
        for ev in [button(true), pos(301), pos(302), button(false), pos(303)] {
            state.enqueue_discrete(ev);
        }
        assert_eq!(state.discrete.len(), 37);
        assert_eq!(state.discrete[33], pos(301));
        assert_eq!(state.discrete[34], pos(302));
        assert_eq!(state.discrete[35], button(false));
        state.enqueue_discrete(button(true));
        for seq in 304..=530 { state.enqueue_discrete(pos(seq)); }
        // Long drag (>256 queued events) must keep the latest endpoint before release!
        assert_eq!(state.discrete.back(), Some(&pos(530)));
        state.enqueue_discrete(button(false));
        assert_eq!(state.discrete.back(), Some(&button(false)));
        assert_eq!(state.discrete.get(state.discrete.len() - 2), Some(&pos(530)));
        assert!(!state.release_all);
        for _ in 0..32 { state.enqueue_discrete(button(false)); }
        assert!(state.release_all);
    }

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
    fn tier_encode_dimensions_preserves_native_resolution_without_upscaling() {
        assert_eq!(compute_tier_encode_dimensions(1920, 1080, 3840, 2160, 75, 6_000), (1600, 900));
        assert_eq!(compute_tier_encode_dimensions(2560, 1440, 3840, 2160, 75, 6_000), (1920, 1080));
        assert_eq!(compute_tier_encode_dimensions(1920, 1080, 3840, 2160, 100, 14_000), (1920, 1080));
        assert_eq!(compute_tier_encode_dimensions(1920, 1080, 3840, 2160, 100, 24_000), (1920, 1080));
        assert_eq!(compute_tier_encode_dimensions(1920, 1080, 3840, 2160, 100, 60_000), (1920, 1080));
        // Downscales 4K source cleanly to 2K-only decoder ceiling
        assert_eq!(compute_tier_encode_dimensions(3840, 2160, 2560, 1440, 100, 60_000), (2560, 1440));
    }

    #[test]
    fn route_manual_bitrate_cap_enforces_lan_and_p2p_full_range() {
        use qlink_net::connector::RouteKind;
        assert_eq!(route_manual_bitrate_cap(RouteKind::LanDirect, 100_000), 100_000);
        assert_eq!(route_manual_bitrate_cap(RouteKind::LanDirect, 60_000), 60_000);
        assert_eq!(route_manual_bitrate_cap(RouteKind::Ipv6Direct, 60_000), 60_000);
        assert_eq!(route_manual_bitrate_cap(RouteKind::Ipv6Direct, 40_000), 40_000);
        assert_eq!(route_manual_bitrate_cap(RouteKind::Ipv4P2p, 24_000), 24_000);
        assert_eq!(route_manual_bitrate_cap(RouteKind::RelayBackup, 60_000), qlink_media::governor::AUTO_CEILING_KBPS);
    }

    #[test]
    fn r23_quality_tier_bounds_and_smooth_downscale() {
        // Smooth (<=8M) auto-downscales to standard 16:9 (1600x900 from 1080p, 1920x1080 from 1440p) and respects manual 50%
        assert_eq!(compute_tier_encode_dimensions(1920, 1080, 3840, 2160, 100, 6_000), (1600, 900));
        assert_eq!(compute_tier_encode_dimensions(1920, 1080, 3840, 2160, 50, 6_000), (960, 540));

        // HD (11-19M): up to 2K (2560x1440), strictly hard-capped by peer decoder ceiling
        assert_eq!(compute_tier_peer_bounds(14_000, 3840, 2160, true), (2560, 1440));
        assert_eq!(compute_tier_peer_bounds(14_000, 2556, 1179, true), (2556, 1179));
        assert_eq!(compute_tier_peer_bounds(14_000, 1920, 1080, true), (1920, 1080));

        // UHD (20-33M): caps ALL mobile clients at 2K (even 4K-capable mobile), unlocks 4K on desktop
        assert_eq!(compute_tier_peer_bounds(24_000, 3840, 2160, true), (2560, 1440));
        assert_eq!(compute_tier_peer_bounds(24_000, 3840, 2160, false), (3840, 2160));
        assert_eq!(effective_peer_bounds_for_stream(3840, 2160, 28_000, 3840, 2160, true), (2560, 1440));

        // Original (34-49M) / 4K (>=50M): unlocks 4K for 4K-capable peer, never exceeds decoder cap; 0 defaults to 1080p
        assert_eq!(compute_tier_peer_bounds(40_000, 3840, 2160, true), (3840, 2160));
        assert_eq!(compute_tier_peer_bounds(60_000, 2556, 1179, true), (2556, 1179));
        assert_eq!(compute_tier_peer_bounds(60_000, 0, 0, true), (1920, 1080));
        assert_eq!(compute_tier_peer_bounds(6_000, 0, 0, false), (1920, 1080));
    }

    #[test]
    fn r24_effective_fps_cap_and_headroom_ladder() {
        assert_eq!(effective_fps_cap(144, 120, 0), 120);
        assert_eq!(effective_fps_cap(144, 120, 60), 60);
        assert_eq!(effective_fps_cap(144, 0, 0), 144);
        assert_eq!(effective_fps_cap(qlink_proto::quality::UNLIMITED_FPS, 120, 0), 120);

        assert_eq!(headroom_step_down(144, 9.5), 90);
        assert_eq!(headroom_step_down(144, 12.0), 60);
        assert_eq!(headroom_step_down(60, 35.0), 45);
        assert_eq!(headroom_step_down(30, 50.0), 30);

        assert_eq!(headroom_step_up(45, 120, 120, 0), Some((60, 120)));
        assert_eq!(headroom_step_up(60, 120, 120, 60), None);
        assert_eq!(headroom_step_up(90, 144, 120, 0), Some((120, 120)));
    }

    #[test]
    fn r25_wifi_fec_jitter_protects_manual_floors() {
        // Wi-Fi hotspot with 5% random loss fully absorbed by RS-FEC (fec_unrec_1s=0, rtt_queue=15ms)
        let (random_only, loss, clean) = wifi_jitter_transport_loss(true, 0, 5.0, 15.0, 0.0);
        assert!(random_only && loss == 0.0 && clean);

        // LAN manual tier floors never collapse to 2M on transient Wi-Fi jitter
        assert_eq!(manual_tier_floor_kbps(60_000, true, false, false), 24_000);
        assert_eq!(manual_tier_floor_kbps(40_000, true, false, false), 18_000);
        assert_eq!(manual_tier_floor_kbps(24_000, true, false, false), 14_000);
        assert_eq!(manual_tier_floor_kbps(14_000, true, false, false), 8_000);

        // 5G/WAN P2P (Plan A Soft-Cap Learning): allow smooth adaptation down to 2.5 Mbps
        // so selecting 24M/40M on an 8 Mbps cellular link never triggers 0-FPS IDR deadlock!
        assert_eq!(manual_tier_floor_kbps(40_000, false, false, false), 2_500);
        assert_eq!(manual_tier_floor_kbps(24_000, false, false, false), 2_500);

        // WAN P2P with 5% FEC-absorbed loss and bounded queue delay must also stay clean
        let (wan_random_only, wan_loss, wan_clean) =
            wifi_jitter_transport_loss(false, 0, 5.0, 18.0, 0.0);
        assert!(wan_random_only && wan_loss == 0.0 && wan_clean);

        // 1.2% real shard loss with 20% synthetic N/30 fec_unrec_pct must NEVER amplify into 20% transport loss
        let (_, no_amp_loss, _) = wifi_jitter_transport_loss(false, 6, 1.2, 12.0, 20.0);
        assert!(
            no_amp_loss <= 1.25,
            "fec_unrec_pct must never overwrite real 1.2% shard loss with 20% fake loss, got {no_amp_loss}"
        );

        // Genuine congestion (fec_unrec_1s > 1 or high queue delay) must surface transport loss
        let (cong_random, cong_loss, cong_clean) =
            wifi_jitter_transport_loss(false, 4, 8.0, 95.0, 4.0);
        assert!(!cong_random && cong_loss >= 8.0 && !cong_clean);
    }

    #[test]
    fn r24_headroom_and_peer_max_fps_edge_cases() {
        // peer_max_fps=120 caps UNLIMITED_FPS(1000) and 144Hz cleanly
        assert_eq!(effective_fps_cap(qlink_proto::quality::UNLIMITED_FPS, 120, 0), 120);
        assert_eq!(effective_fps_cap(144, 120, 0), 120);
        // thermal_fps_cap=60 takes precedence over 120Hz peer ceiling
        assert_eq!(effective_fps_cap(144, 120, 60), 60);
        // Invalid/low peer_max_fps < 30 is ignored (unbounded)
        assert_eq!(effective_fps_cap(144, 24, 0), 144);
        // Step-down from 120 when thermal=0 and ewma=10ms -> 90; recovery stops at thermal cap when active
        assert_eq!(headroom_step_down(120, 10.0), 90);
        assert_eq!(headroom_step_up(45, 120, 120, 60), Some((60, 60)));
        assert_eq!(headroom_step_up(45, 120, 120, 0), Some((60, 120)));

        // Headroom cap only narrows effective_fps_with_headroom while leaving base effective_fps_cap intact
        assert_eq!(effective_fps_cap(120, 120, 0), 120);
        assert_eq!(effective_fps_with_headroom(120, 120, 0, 45), 45);
        assert_eq!(effective_fps_with_headroom(120, 120, 60, 90), 60);
        assert_eq!(effective_fps_with_headroom(120, 120, 0, 0), 120);

        // Non-instant MF MFT ignores rc_fps/enc_fps/tight_vbv/max_qp jitter when bitrate & min_qp unchanged
        assert!(!should_reconf_rate_and_qp(
            false, 14_000, 14_000, 4, 4, 20, 18, 60, 120, 45, 60, true, false
        ));
        assert!(should_reconf_rate_and_qp(
            false, 24_000, 14_000, 4, 4, 18, 18, 60, 60, 60, 60, false, false
        ));
        assert!(should_reconf_rate_and_qp(
            true, 14_000, 14_000, 4, 4, 18, 18, 60, 60, 45, 60, false, false
        ));
    }

    #[test]
    fn b3_host_ltr_routing_multi_viewer_and_kill_switch_fallback() {
        static ENV_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());
        let _lock = ENV_LOCK.lock().unwrap();
        let prev = std::env::var("QLINK_DISABLE_LTR").ok();
        std::env::remove_var("QLINK_DISABLE_LTR");
        struct Reset(Option<String>);
        impl Drop for Reset {
            fn drop(&mut self) {
                match &self.0 {
                    Some(v) => std::env::set_var("QLINK_DISABLE_LTR", v),
                    None => std::env::remove_var("QLINK_DISABLE_LTR"),
                }
            }
        }
        let _reset = Reset(prev);

        let mut ring = std::collections::VecDeque::with_capacity(128);
        ring.push_back((10, 1001));
        ring.push_back((11, 1002));
        let ltr_q = Arc::new(std::sync::Mutex::new(std::collections::VecDeque::new()));
        let arbiter = Arc::new(std::sync::Mutex::new(qlink_media::idr::IdrArbiter::new(
            qlink_media::idr::IdrRouteClass::LanDirect,
            Default::default(),
        )));
        let force_idr = Arc::new(AtomicBool::new(false));

        // 1. 单 Viewer (total_subs == 1) + 映射命中 -> 走 LTR 局部失效队列，不设 force_idr
        assert!(route_ltr_invalidate(10, 1, &ring, &ltr_q, &arbiter, &force_idr));
        assert!(!force_idr.load(Ordering::Acquire));
        assert_eq!(ltr_q.lock().unwrap().pop_front(), Some(1001));

        // 2. 多 Viewer (total_subs == 2) -> 退回 IdrArbiter 并触发 force_idr
        assert!(!route_ltr_invalidate(11, 2, &ring, &ltr_q, &arbiter, &force_idr));
        assert!(force_idr.swap(false, Ordering::AcqRel));
        assert!(ltr_q.lock().unwrap().is_empty());

        // 3. QLINK_DISABLE_LTR=1 实时开关 -> 单 Viewer 亦立即退回 IdrArbiter
        let arbiter_ks = Arc::new(std::sync::Mutex::new(qlink_media::idr::IdrArbiter::new(
            qlink_media::idr::IdrRouteClass::LanDirect,
            Default::default(),
        )));
        std::env::set_var("QLINK_DISABLE_LTR", "1");
        assert!(!route_ltr_invalidate(11, 1, &ring, &ltr_q, &arbiter_ks, &force_idr));
        assert!(force_idr.swap(false, Ordering::AcqRel));
        assert!(ltr_q.lock().unwrap().is_empty());

        // 4. 实时切回 QLINK_DISABLE_LTR=0 -> 恢复 LTR 局部失效路由
        std::env::set_var("QLINK_DISABLE_LTR", "0");
        assert!(route_ltr_invalidate(11, 1, &ring, &ltr_q, &arbiter, &force_idr));
        assert!(!force_idr.load(Ordering::Acquire));
        assert_eq!(ltr_q.lock().unwrap().pop_front(), Some(1002));
    }

    #[cfg(windows)]
    #[test]
    fn regression_b2_reaper_slice_and_async_hot_flip_zero_timeout_zero_fallback() {
        use qlink_win_codec::codec::{VideoCodecKind, VideoEncoder};
        use qlink_win_codec::gpu_convert::GpuConverter;
        use qlink_win_codec::nvenc::{
            create_nvidia_d3d11_device, is_nvenc_async_disabled, probe_nvenc_driver_version,
            NvencChromaMode, NvencEncoder, NvencEncoderOptions, NVENC_ASYNC_SLOTS,
        };

        static ENV_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());
        let _lock = ENV_LOCK.lock().unwrap();
        struct EnvGuard(Option<String>, Option<String>);
        impl Drop for EnvGuard {
            fn drop(&mut self) {
                match &self.0 {
                    Some(v) => std::env::set_var("QLINK_NVENC_SLICES", v),
                    None => std::env::remove_var("QLINK_NVENC_SLICES"),
                }
                match &self.1 {
                    Some(v) => std::env::set_var("QLINK_DISABLE_NVENC_ASYNC", v),
                    None => std::env::remove_var("QLINK_DISABLE_NVENC_ASYNC"),
                }
            }
        }
        let _env = EnvGuard(
            std::env::var("QLINK_NVENC_SLICES").ok(),
            std::env::var("QLINK_DISABLE_NVENC_ASYNC").ok(),
        );
        std::env::remove_var("QLINK_NVENC_SLICES");
        std::env::remove_var("QLINK_DISABLE_NVENC_ASYNC");

        if probe_nvenc_driver_version().is_none() {
            return;
        }
        let Some(dev) = create_nvidia_d3d11_device() else {
            return;
        };
        let gpu = GpuConverter::new_bt709(1920, 1080, 1920, 1080, Some(&dev)).unwrap();
        let bgra = vec![0x6Au8; 1920 * 1080 * 4];
        gpu.upload_desktop_bgra(&bgra, 1920 * 4).unwrap();
        let nv12 = gpu.render_desktop_to_nv12_surface(None).unwrap();

        let mut enc = NvencEncoder::new_on_d3d11(
            &dev,
            NvencEncoderOptions {
                codec: VideoCodecKind::Hevc,
                width: 1920,
                height: 1080,
                max_width: 1920,
                max_height: 1080,
                fps: 60,
                bitrate_kbps: 16_000,
                chroma: NvencChromaMode::Yuv420,
                full_range_bt709: false,
                enable_intra_refresh: true,
                enable_spatial_aq: true,
            },
        )
        .unwrap();
        enc.set_external_async_reaper(true);

        let capture_reg = Arc::new(capture_registry::CaptureRegistry::new());
        let (mut sub, _ctrl, _) = capture_reg
            .subscribe_with_producer(
                0,
                capture_registry::RenditionTier::High,
                qlink_proto::control::VideoCodec::H265,
                "b2-hotflip-viewer".into(),
                true,
                || {
                    capture_registry::VideoProducerControl::new(
                        60,
                        16_000,
                        1920,
                        1080,
                        false,
                        true,
                        qlink_proto::control::VideoCodec::H265,
                    )
                },
            )
            .unwrap();
        let frame_seq = Arc::new(AtomicU32::new(1));
        let force_idr = Arc::new(AtomicBool::new(false));
        let target_fps = Arc::new(AtomicU32::new(60));
        let peer_max_fps = Arc::new(AtomicU32::new(60));
        let thermal_fps = Arc::new(AtomicU32::new(0));
        let user_fps_epoch = Arc::new(AtomicU64::new(0));
        let headroom_fps = Arc::new(AtomicU32::new(0));
        let (st_tx, _st_rx) = watch::channel(ActiveStreamState {
            fps: 60,
            bitrate_kbps: 16_000,
            width: 1920,
            height: 1080,
            encoder_name: enc.name().to_string(),
            encoder_hw: true,
            codec_name: "HEVC".into(),
        });
        let slot_pool = AsyncSlotPool::new(NVENC_ASYNC_SLOTS);
        let encoder_shared: Arc<std::sync::Mutex<Box<dyn VideoEncoder>>> =
            Arc::new(std::sync::Mutex::new(Box::new(enc)));
        let post_ctx = Arc::new(PostEncodeFanoutCtx {
            state: std::sync::Mutex::new(PostEncodeState {
                wait_idr_after_drop: false,
                consecutive_encode_errors: 0,
                consecutive_empty_zero_copy: 0,
                last_seen_user_fps_epoch: 0,
                enc_ewma_ms: 0.0,
                enc_overload_since: None,
                enc_recovery_since: None,
                guard_saved_fps: None,
                last_guard_applied_fps: None,
                last_enc_guard_step: Instant::now() - Duration::from_secs(10),
                cur_enc_fps: 60,
            }),
            fallback_to_mf_requested: AtomicBool::new(false),
            disable_zero_copy_requested: AtomicBool::new(false),
            capture_reg: capture_reg.clone(),
            disp_key: 0,
            tier: capture_registry::RenditionTier::High,
            frame_seq: frame_seq.clone(),
            force_idr,
            target_fps_live: target_fps,
            peer_max_fps_live: peer_max_fps,
            thermal_fps_cap_live: thermal_fps,
            user_fps_epoch_live: user_fps_epoch,
            headroom_fps_cap_live: headroom_fps,
            stream_state_tx: st_tx,
            instant_bitrate_reconfig: true,
            applied_fps: 60,
        });
        let reap_queue = Arc::new((
            std::sync::Mutex::new(std::collections::VecDeque::with_capacity(4)),
            std::sync::Condvar::new(),
        ));
        let stop_reaper = Arc::new(AtomicBool::new(false));
        let reaper_handle = spawn_nvenc_bitstream_reaper(
            encoder_shared.clone(),
            slot_pool.clone(),
            post_ctx.clone(),
            reap_queue.clone(),
            stop_reaper.clone(),
        )
        .unwrap();

        let stop_local = AtomicBool::new(false);
        let stop_global = AtomicBool::new(false);
        let rx_stop = Arc::new(AtomicBool::new(false));
        let rx_stop_c = rx_stop.clone();
        let rx_thread = std::thread::spawn(move || {
            let mut ids = Vec::with_capacity(36);
            while !rx_stop_c.load(Ordering::Acquire) {
                while let Ok(frame) = sub.rx.try_recv() {
                    ids.push(frame.frame_id);
                }
                std::thread::sleep(Duration::from_millis(1));
            }
            while let Ok(frame) = sub.rx.try_recv() {
                ids.push(frame.frame_id);
            }
            ids
        });
        let flip_stop = Arc::new(AtomicBool::new(false));
        let flip_stop_c = flip_stop.clone();
        // 并发高频翻转 QLINK_NVENC_SLICES (4 <-> 1) 与 QLINK_DISABLE_NVENC_ASYNC (0 <-> 1)
        let flipper = std::thread::spawn(move || {
            let mut k = 0u32;
            while !flip_stop_c.load(Ordering::Relaxed) {
                if k % 2 == 0 {
                    std::env::set_var("QLINK_NVENC_SLICES", "1");
                } else {
                    std::env::set_var("QLINK_NVENC_SLICES", "0");
                }
                if k % 3 == 0 {
                    std::env::set_var("QLINK_DISABLE_NVENC_ASYNC", "1");
                } else {
                    std::env::set_var("QLINK_DISABLE_NVENC_ASYNC", "0");
                }
                k = k.wrapping_add(1);
                std::thread::sleep(Duration::from_millis(2));
            }
        });

        let started = Instant::now();
        for f in 0..36u64 {
            let slice_needs_sync = encoder_shared
                .lock()
                .map(|e| e.needs_slice_reconfigure())
                .unwrap_or(false);
            if slice_needs_sync {
                slot_pool.drain_all();
                let enc = encoder_shared.lock().unwrap();
                assert!(enc.set_rate_and_qp(16_000, 4, 24, 60, false));
            }

            let async_disabled_snapshot = is_nvenc_async_disabled();
            let (enc_async_hw, wire_codec) = {
                let enc = encoder_shared.lock().unwrap();
                (enc.is_async_initialized_hw(), enc.codec().to_wire_u8())
            };
            let use_async = enc_async_hw && !async_disabled_snapshot;
            let enc_started = Instant::now();
            if use_async {
                let permit = slot_pool.reserve_slot(&stop_local, &stop_global).unwrap();
                let outcome = encoder_shared
                    .lock()
                    .unwrap()
                    .submit_d3d11_async(&nv12, f == 0, f + 1)
                    .unwrap();
                match outcome {
                    qlink_win_codec::codec::AsyncSubmitOutcome::Pending {
                        slot_idx,
                        event_handle,
                        ..
                    } => {
                        let (ref lock, ref cv) = *reap_queue;
                        let mut q = lock.lock().unwrap();
                        permit.disarm();
                        q.push_back(ReapJob {
                            slot_idx,
                            event_handle,
                            encode_started: enc_started,
                            capture_started: enc_started,
                            cap_delta_10us: 10,
                            extra_flags: 0,
                            do_idr: f == 0,
                            wire_codec,
                            zero_copy: true,
                        });
                        cv.notify_one();
                    }
                    qlink_win_codec::codec::AsyncSubmitOutcome::Immediate(pkts) => {
                        drop(permit);
                        post_ctx.handle_packets(
                            pkts,
                            enc_started,
                            enc_started,
                            10,
                            0,
                            f == 0,
                            wire_codec,
                            true,
                        );
                    }
                    qlink_win_codec::codec::AsyncSubmitOutcome::NeedMoreInput => drop(permit),
                }
            } else {
                if slot_pool.in_flight_count() > 0 {
                    slot_pool.drain_all();
                }
                let pkts = encoder_shared
                    .lock()
                    .unwrap()
                    .encode_d3d11_texture(&nv12, f == 0)
                    .unwrap();
                post_ctx.handle_packets(
                    pkts,
                    enc_started,
                    enc_started,
                    10,
                    0,
                    f == 0,
                    wire_codec,
                    true,
                );
            }
        }
        flip_stop.store(true, Ordering::Release);
        flipper.join().unwrap();
        slot_pool.drain_all();
        {
            let (ref lock, ref cv) = *reap_queue;
            let _g = lock.lock().unwrap();
            stop_reaper.store(true, Ordering::Release);
            cv.notify_all();
        }
        reaper_handle.join().unwrap();

        let elapsed = started.elapsed();
        let mf_fallback = post_ctx.fallback_to_mf_requested.load(Ordering::Acquire);
        rx_stop.store(true, Ordering::Release);
        let received_ids = rx_thread.join().unwrap();
        assert!(
            !mf_fallback,
            "must NOT trigger software MFT fallback during concurrent slice/async hot-flip"
        );
        assert!(
            elapsed < Duration::from_millis(1500),
            "concurrent slice/async hot-flip must not hit 2s WaitForSingleObject timeouts (took {:?})",
            elapsed
        );
        assert_eq!(received_ids.len(), 36, "all 36 frames must be delivered");
        assert!(
            received_ids.windows(2).all(|w| w[0] < w[1]),
            "frame_id must be strictly monotonic: {:?}",
            received_ids
        );
    }

    #[cfg(windows)]
    #[test]
    fn regression_b2_async_to_sync_30_rounds_strictly_monotonic_frame_seq() {
        use qlink_win_codec::codec::{VideoCodecKind, VideoEncoder};
        use qlink_win_codec::gpu_convert::GpuConverter;
        use qlink_win_codec::nvenc::{
            create_nvidia_d3d11_device, probe_nvenc_driver_version, NvencChromaMode, NvencEncoder,
            NvencEncoderOptions, NVENC_ASYNC_SLOTS,
        };

        if probe_nvenc_driver_version().is_none() {
            return;
        }
        let Some(dev) = create_nvidia_d3d11_device() else {
            return;
        };
        let gpu = GpuConverter::new_bt709(1280, 720, 1280, 720, Some(&dev)).unwrap();
        let bgra = vec![0x55u8; 1280 * 720 * 4];
        gpu.upload_desktop_bgra(&bgra, 1280 * 4).unwrap();
        let nv12 = gpu.render_desktop_to_nv12_surface(None).unwrap();

        let mut enc = NvencEncoder::new_on_d3d11(
            &dev,
            NvencEncoderOptions {
                codec: VideoCodecKind::H264,
                width: 1280,
                height: 720,
                max_width: 1280,
                max_height: 720,
                fps: 60,
                bitrate_kbps: 10_000,
                chroma: NvencChromaMode::Yuv420,
                full_range_bt709: false,
                enable_intra_refresh: false,
                enable_spatial_aq: true,
            },
        )
        .unwrap();
        if !enc.is_async_initialized_hw() {
            return;
        }
        enc.set_external_async_reaper(true);

        let capture_reg = Arc::new(capture_registry::CaptureRegistry::new());
        let (mut sub, _ctrl, _) = capture_reg
            .subscribe_with_producer(
                0,
                capture_registry::RenditionTier::High,
                qlink_proto::control::VideoCodec::H264,
                "b2-monotonic-viewer".into(),
                true,
                || {
                    capture_registry::VideoProducerControl::new(
                        60,
                        10_000,
                        1280,
                        720,
                        false,
                        true,
                        qlink_proto::control::VideoCodec::H264,
                    )
                },
            )
            .unwrap();
        let frame_seq = Arc::new(AtomicU32::new(100));
        let force_idr = Arc::new(AtomicBool::new(false));
        let (st_tx, _) = watch::channel(ActiveStreamState {
            fps: 60,
            bitrate_kbps: 10_000,
            width: 1280,
            height: 720,
            encoder_name: enc.name().to_string(),
            encoder_hw: true,
            codec_name: "H264".into(),
        });
        let slot_pool = AsyncSlotPool::new(NVENC_ASYNC_SLOTS);
        let encoder_shared: Arc<std::sync::Mutex<Box<dyn VideoEncoder>>> =
            Arc::new(std::sync::Mutex::new(Box::new(enc)));
        let post_ctx = Arc::new(PostEncodeFanoutCtx {
            state: std::sync::Mutex::new(PostEncodeState {
                wait_idr_after_drop: false,
                consecutive_encode_errors: 0,
                consecutive_empty_zero_copy: 0,
                last_seen_user_fps_epoch: 0,
                enc_ewma_ms: 0.0,
                enc_overload_since: None,
                enc_recovery_since: None,
                guard_saved_fps: None,
                last_guard_applied_fps: None,
                last_enc_guard_step: Instant::now() - Duration::from_secs(10),
                cur_enc_fps: 60,
            }),
            fallback_to_mf_requested: AtomicBool::new(false),
            disable_zero_copy_requested: AtomicBool::new(false),
            capture_reg: capture_reg.clone(),
            disp_key: 0,
            tier: capture_registry::RenditionTier::High,
            frame_seq,
            force_idr,
            target_fps_live: Arc::new(AtomicU32::new(60)),
            peer_max_fps_live: Arc::new(AtomicU32::new(60)),
            thermal_fps_cap_live: Arc::new(AtomicU32::new(0)),
            user_fps_epoch_live: Arc::new(AtomicU64::new(0)),
            headroom_fps_cap_live: Arc::new(AtomicU32::new(0)),
            stream_state_tx: st_tx,
            instant_bitrate_reconfig: true,
            applied_fps: 60,
        });
        let reap_queue = Arc::new((
            std::sync::Mutex::new(std::collections::VecDeque::with_capacity(4)),
            std::sync::Condvar::new(),
        ));
        let stop_reaper = Arc::new(AtomicBool::new(false));
        let reaper_handle = spawn_nvenc_bitstream_reaper(
            encoder_shared.clone(),
            slot_pool.clone(),
            post_ctx.clone(),
            reap_queue.clone(),
            stop_reaper.clone(),
        )
        .unwrap();

        let stop_local = AtomicBool::new(false);
        let stop_global = AtomicBool::new(false);
        let rx_stop = Arc::new(AtomicBool::new(false));
        let rx_stop_c = rx_stop.clone();
        let rx_thread = std::thread::spawn(move || {
            let mut ids = Vec::with_capacity(90);
            while !rx_stop_c.load(Ordering::Acquire) {
                while let Ok(frame) = sub.rx.try_recv() {
                    ids.push(frame.frame_id);
                }
                std::thread::sleep(Duration::from_millis(1));
            }
            while let Ok(frame) = sub.rx.try_recv() {
                ids.push(frame.frame_id);
            }
            ids
        });
        for r in 0..30u64 {
            // 每轮先提交 2 帧异步帧到 Reaper，再立即 drain_all() + 同步帧编码，复现并校验 F2 修复
            for sub_i in 0..2u64 {
                let permit = slot_pool.reserve_slot(&stop_local, &stop_global).unwrap();
                let outcome = encoder_shared
                    .lock()
                    .unwrap()
                    .submit_d3d11_async(&nv12, r == 0 && sub_i == 0, r * 3 + sub_i)
                    .unwrap();
                let qlink_win_codec::codec::AsyncSubmitOutcome::Pending {
                    slot_idx,
                    event_handle,
                    ..
                } = outcome
                else {
                    panic!("expected Pending");
                };
                let (ref lock, ref cv) = *reap_queue;
                let mut q = lock.lock().unwrap();
                permit.disarm();
                q.push_back(ReapJob {
                    slot_idx,
                    event_handle,
                    encode_started: Instant::now(),
                    capture_started: Instant::now(),
                    cap_delta_10us: 10,
                    extra_flags: 0,
                    do_idr: r == 0 && sub_i == 0,
                    wire_codec: 1,
                    zero_copy: true,
                });
                cv.notify_one();
            }
            slot_pool.drain_all();
            let pkts = encoder_shared
                .lock()
                .unwrap()
                .encode_d3d11_texture(&nv12, false)
                .unwrap();
            post_ctx.handle_packets(pkts, Instant::now(), Instant::now(), 10, 0, false, 1, true);
        }

        {
            let (ref lock, ref cv) = *reap_queue;
            let _g = lock.lock().unwrap();
            stop_reaper.store(true, Ordering::Release);
            cv.notify_all();
        }
        reaper_handle.join().unwrap();

        rx_stop.store(true, Ordering::Release);
        let ids = rx_thread.join().unwrap();
        assert_eq!(ids.len(), 90, "expected 30 rounds * 3 frames = 90 frames");
        assert!(
            ids.windows(2).all(|w| w[0] < w[1]),
            "30-round async->sync transition must yield 0 frame_id reorders: {:?}",
            ids
        );
    }

    #[test]
    fn d2_fuse_vdd_dirty_damage_ratio_handles_none_static_and_partial_rects() {
        use qlink_vdd::{
            VddDirtyRectsSnapshot, QLINK_VDD_DIRTY_FLAG_HAS_RECTS,
            QLINK_VDD_DIRTY_FLAG_POINTER_ONLY, QLINK_VDD_DIRTY_FLAG_STATIC_FRAME,
        };

        // 1. None（无虚拟屏或旧驱动不支持 0x805）：100% 回退保留 capturer_ratio
        assert_eq!(fuse_vdd_dirty_damage_ratio(0.25, None), (0.25, false));
        assert_eq!(fuse_vdd_dirty_damage_ratio(0.0, None), (0.0, false));

        // 2. STATIC_FRAME / POINTER_ONLY：强制归零并标记 static_or_pointer_only = true
        let static_snap = VddDirtyRectsSnapshot {
            slot_id: 0,
            frame_seq: 10,
            dirty_count: 0,
            flags: QLINK_VDD_DIRTY_FLAG_STATIC_FRAME,
            frame_width: 1920,
            frame_height: 1080,
            ..Default::default()
        };
        assert_eq!(
            fuse_vdd_dirty_damage_ratio(0.25, Some(&static_snap)),
            (0.0, true)
        );

        let ptr_snap = VddDirtyRectsSnapshot {
            slot_id: 0,
            frame_seq: 11,
            dirty_count: 1,
            flags: QLINK_VDD_DIRTY_FLAG_POINTER_ONLY,
            dirty_area_px: 4096,
            frame_width: 1920,
            frame_height: 1080,
            ..Default::default()
        };
        assert_eq!(
            fuse_vdd_dirty_damage_ratio(0.25, Some(&ptr_snap)),
            (0.0, true)
        );

        // 3. 局部脏矩形（HAS_RECTS + dirty_count > 0）：采用精确面积占比而非 WGC 固定 0.25
        let partial_snap = VddDirtyRectsSnapshot {
            slot_id: 0,
            frame_seq: 12,
            dirty_count: 2,
            flags: QLINK_VDD_DIRTY_FLAG_HAS_RECTS,
            bbox_left: 0,
            bbox_top: 0,
            bbox_right: 320,
            bbox_bottom: 180,
            dirty_area_px: 192 * 108, // 1920x1080 的 1% = 0.01
            frame_width: 1920,
            frame_height: 1080,
        };
        let (ratio, is_static) = fuse_vdd_dirty_damage_ratio(0.25, Some(&partial_snap));
        assert!(!is_static);
        assert!((ratio - 0.01).abs() < 1e-5, "expected 0.01, got {ratio}");

        // 4. NaN / Infinity / 越界输入防护：绝不向 content_probe.observe 透传非有限值或越界值
        let (nan_ratio, nan_static) = fuse_vdd_dirty_damage_ratio(f32::NAN, None);
        assert!(!nan_static);
        assert!(nan_ratio.is_finite());
        assert_eq!(nan_ratio, 0.0);

        let (inf_ratio, inf_static) = fuse_vdd_dirty_damage_ratio(f32::INFINITY, None);
        assert!(!inf_static);
        assert!(inf_ratio.is_finite());
        assert_eq!(inf_ratio, 0.0);

        let (neg_inf_ratio, _) = fuse_vdd_dirty_damage_ratio(f32::NEG_INFINITY, None);
        assert!(neg_inf_ratio.is_finite());
        assert_eq!(neg_inf_ratio, 0.0);

        assert_eq!(fuse_vdd_dirty_damage_ratio(1.5, None), (1.0, false));
        assert_eq!(fuse_vdd_dirty_damage_ratio(-0.5, None), (0.0, false));

        // 帧尺寸无效时回退到 safe_cap，同样过滤 NaN / Infinity
        let invalid_dim_snap = VddDirtyRectsSnapshot {
            slot_id: 0,
            frame_seq: 13,
            dirty_count: 1,
            flags: QLINK_VDD_DIRTY_FLAG_HAS_RECTS,
            frame_width: 0,
            frame_height: 0,
            ..Default::default()
        };
        assert_eq!(
            fuse_vdd_dirty_damage_ratio(f32::NAN, Some(&invalid_dim_snap)),
            (0.0, false)
        );
        assert_eq!(
            fuse_vdd_dirty_damage_ratio(f32::INFINITY, Some(&invalid_dim_snap)),
            (0.0, false)
        );

        // 5. 扩展屏模式下无法取得 GDI 设备名时绝不跨屏回退查询
        let tmp = std::env::temp_dir().join(format!("qlink_host_win_vdd_guard_{}.json", std::process::id()));
        let empty_mgr = qlink_vdd::VirtualDisplayManager::with_backend_and_guard(
            None,
            None,
            qlink_vdd::CcdTopologyGuard::new(tmp.clone()),
        );
        assert!(query_vdd_dirty_rects_for_capture_with_solo(&empty_mgr, None, false).is_none());
        assert!(query_vdd_dirty_rects_for_capture_with_solo(&empty_mgr, Some(r"\\.\DISPLAY1"), false).is_none());
        let _ = std::fs::remove_file(tmp);
    }

    #[test]
    fn request_idr_startup_and_codec_fallback_fast_path_handles_frame1_drop() {
        let t0 = Instant::now();
        // 1. Frame-1 drop (last_received_frame_id == 1) within 5s -> Reconfigure fast-path!
        assert!(should_grant_startup_reconfigure_idr(
            1,
            Duration::from_millis(450),
            1,
            None,
            None,
            t0,
        ));
        // 2. Throttle <180ms suppresses duplicate Reconfigure fast-path
        assert!(!should_grant_startup_reconfigure_idr(
            0,
            Duration::from_millis(500),
            1,
            None,
            Some(t0),
            t0 + Duration::from_millis(100),
        ));
        assert!(should_grant_startup_reconfigure_idr(
            1,
            Duration::from_millis(600),
            2,
            None,
            Some(t0),
            t0 + Duration::from_millis(180),
        ));
        // 3. video_sent_frames <= 3 even after 5s -> Reconfigure fast-path
        assert!(should_grant_startup_reconfigure_idr(
            2,
            Duration::from_secs(7),
            3,
            None,
            None,
            t0,
        ));
        // 4. Steady-state (>5s, >3 frames, no recent codec reconfig, frame_id > 0) -> ViewerRequest
        assert!(!should_grant_startup_reconfigure_idr(
            42,
            Duration::from_secs(12),
            60,
            None,
            None,
            t0,
        ));
        // 5. After CodecFallback / Hello codec reconfig within 2.5s -> Reconfigure fast-path!
        assert!(should_grant_startup_reconfigure_idr(
            42,
            Duration::from_secs(12),
            60,
            Some(t0),
            None,
            t0 + Duration::from_millis(1200),
        ));
        assert!(!should_grant_startup_reconfigure_idr(
            42,
            Duration::from_secs(12),
            60,
            Some(t0),
            None,
            t0 + Duration::from_millis(2600),
        ));
    }

    #[test]
    fn stale_codec_frame_filter_drops_pre_negotiation_frames_and_waits_for_idr() {
        let reg = Arc::new(capture_registry::CaptureRegistry::new());
        let (mut sub, ctrl, _) = reg
            .subscribe_with_producer(
                0,
                capture_registry::RenditionTier::High,
                VideoCodec::H264,
                "stale-filter-test".into(),
                true,
                || {
                    capture_registry::VideoProducerControl::new(
                        60,
                        12_000,
                        1920,
                        1080,
                        true,
                        true,
                        VideoCodec::H264,
                    )
                },
            )
            .unwrap();

        // Queue pre-Hello H.264 IDR + P-frame in subscriber queue
        let now = Instant::now();
        for (fid, kf) in [(1, true), (2, false)] {
            let f = Arc::new(capture_registry::SharedEncodedFrame {
                frame_id: fid,
                codec: VideoCodec::H264 as u8,
                keyframe: kf,
                data: Arc::from(b"h264".as_slice()),
                encoded_at: now,
                capture_started: now,
                cap_delta_10us: 5,
                enc_delta_10us: 5,
                extra_flags: 0,
                encode_timestamp: 0,
            });
            reg.fanout_frame(0, capture_registry::RenditionTier::High, f);
        }

        // Hello / CodecFallback switches negotiated_codec H264 -> H265 and bumps codec_epoch
        ctrl.negotiated_codec
            .store(VideoCodec::H265 as u8, Ordering::Release);
        ctrl.codec_epoch.fetch_add(1, Ordering::AcqRel);
        ctrl.force_idr.store(false, Ordering::Release);

        let mut last_epoch = 0u64;
        let mut dropping = false;
        let mut dropping_since = None;

        // Both queued H.264 frames MUST be filtered out and arm `force_idr` + `dropping`
        while let Ok(ready) = sub.rx.try_recv() {
            let dropped = filter_stale_codec_frame(
                ready.codec,
                ctrl.negotiated_codec.load(Ordering::Acquire),
                ctrl.codec_epoch.load(Ordering::Acquire),
                &mut last_epoch,
                &mut dropping,
                &mut dropping_since,
                &ctrl.force_idr,
            );
            assert!(dropped, "stale H.264 frame {} must be dropped after H.265 negotiation", ready.frame_id);
        }
        assert!(dropping);
        assert!(ctrl.force_idr.load(Ordering::Acquire));

        // New H.265 IDR passes filter cleanly and clears `dropping`
        assert!(!filter_stale_codec_frame(
            VideoCodec::H265 as u8,
            ctrl.negotiated_codec.load(Ordering::Acquire),
            ctrl.codec_epoch.load(Ordering::Acquire),
            &mut last_epoch,
            &mut dropping,
            &mut dropping_since,
            &ctrl.force_idr,
        ));
    }

    #[test]
    fn exp_flag_strict_wire_budget() {
        use qlink_proto::exp_flags::{exp_flag_trigger_count, ExpFlag};

        let wire_win = qlink_media::feedback::WireWindow::default();
        let before = exp_flag_trigger_count(ExpFlag::StrictWireBudget);
        let (_plan_off, synced_off, apply_off) = compute_strict_wire_budget_decision(
            false,
            true,
            false,
            Some(8_000),
            &wire_win,
            6_000,
            9_000,
            0.12,
        );
        let delta_off = exp_flag_trigger_count(ExpFlag::StrictWireBudget).saturating_sub(before);
        assert_eq!(delta_off, 0, "disabled QLINK_STRICT_WIRE_BUDGET must not trigger");
        assert!(!apply_off);
        assert_eq!(synced_off, 9_000);

        // When strict is enabled but `apply` is false (below 1200 kbps floor), counter must NOT trigger!
        let before_floor = exp_flag_trigger_count(ExpFlag::StrictWireBudget);
        let (_plan_floor, _synced_floor, apply_floor) = compute_strict_wire_budget_decision(
            true,
            true,
            false,
            Some(800),
            &wire_win,
            600,
            900,
            0.12,
        );
        assert!(!apply_floor);
        assert_eq!(
            exp_flag_trigger_count(ExpFlag::StrictWireBudget).saturating_sub(before_floor),
            0,
            "non-applied strict wire budget must not increment trigger counter"
        );

        let before_on = exp_flag_trigger_count(ExpFlag::StrictWireBudget);
        let (plan_on, synced_on, apply_on) = compute_strict_wire_budget_decision(
            true,
            true,
            false,
            Some(8_000),
            &wire_win,
            7_500,
            10_500,
            0.12,
        );
        assert!(
            exp_flag_trigger_count(ExpFlag::StrictWireBudget).saturating_sub(before_on) > 0,
            "enabled applied QLINK_STRICT_WIRE_BUDGET must increment trigger counter"
        );
        assert!(apply_on);
        assert_eq!(synced_on, 8_000);
        assert!(plan_on.video_kbps < 7_500);

        // Honest env-var-gated probe output for Test-QlinkPerformance.ps1
        let env_enabled = std::env::var("QLINK_STRICT_WIRE_BUDGET").is_ok_and(|v| v == "1");
        let before_env = exp_flag_trigger_count(ExpFlag::StrictWireBudget);
        let _ = compute_strict_wire_budget_decision(
            env_enabled,
            true,
            false,
            Some(8_000),
            &wire_win,
            7_500,
            10_500,
            0.12,
        );
        let delta = exp_flag_trigger_count(ExpFlag::StrictWireBudget).saturating_sub(before_env);
        println!("EXP_FLAG_TRIGGER:QLINK_STRICT_WIRE_BUDGET={delta}");
        if env_enabled {
            assert!(delta > 0, "QLINK_STRICT_WIRE_BUDGET=1 must report delta > 0");
        } else {
            assert_eq!(delta, 0, "QLINK_STRICT_WIRE_BUDGET!=1 must report delta == 0");
        }
    }

    #[test]
    fn exp_flag_frame_age() {
        use qlink_proto::exp_flags::{exp_flag_trigger_count, ExpFlag};

        let before = exp_flag_trigger_count(ExpFlag::FrameAge);
        let limit_off = resolve_video_frame_age_limit(
            false,
            false,
            false,
            Duration::from_millis(120),
            false,
            true,
            || Duration::from_millis(110),
        );
        let delta_off = exp_flag_trigger_count(ExpFlag::FrameAge).saturating_sub(before);
        assert_eq!(delta_off, 0, "disabled QLINK_FRAME_AGE must not trigger");
        assert_eq!(limit_off, Duration::from_millis(180));

        // When dynamic limit is >= 180ms (no tightening vs default), counter must NOT trigger!
        let before_noop = exp_flag_trigger_count(ExpFlag::FrameAge);
        let limit_noop = resolve_video_frame_age_limit(
            true,
            false,
            false,
            Duration::from_millis(120),
            false,
            true,
            || Duration::from_millis(180),
        );
        assert_eq!(limit_noop, Duration::from_millis(180));
        assert_eq!(
            exp_flag_trigger_count(ExpFlag::FrameAge).saturating_sub(before_noop),
            0,
            "unchanged 180ms frame age limit must not increment trigger counter"
        );

        let before_on = exp_flag_trigger_count(ExpFlag::FrameAge);
        let limit_on = resolve_video_frame_age_limit(
            true,
            false,
            false,
            Duration::from_millis(120),
            false,
            true,
            || Duration::from_millis(105),
        );
        assert!(
            exp_flag_trigger_count(ExpFlag::FrameAge).saturating_sub(before_on) > 0,
            "enabled tighter QLINK_FRAME_AGE must increment trigger counter"
        );
        assert_eq!(limit_on, Duration::from_millis(105));

        // Honest env-var-gated probe output for Test-QlinkPerformance.ps1
        let env_enabled = std::env::var("QLINK_FRAME_AGE").is_ok_and(|v| v == "1");
        let before_env = exp_flag_trigger_count(ExpFlag::FrameAge);
        let _ = resolve_video_frame_age_limit(
            env_enabled,
            false,
            false,
            Duration::from_millis(120),
            false,
            true,
            || Duration::from_millis(105),
        );
        let delta = exp_flag_trigger_count(ExpFlag::FrameAge).saturating_sub(before_env);
        println!("EXP_FLAG_TRIGGER:QLINK_FRAME_AGE={delta}");
        if env_enabled {
            assert!(delta > 0, "QLINK_FRAME_AGE=1 must report delta > 0");
        } else {
            assert_eq!(delta, 0, "QLINK_FRAME_AGE!=1 must report delta == 0");
        }
    }

    #[cfg(windows)]
    #[test]
    fn exp_flag_normalize_content_and_pointer_only_timeout_exit_hysteresis() {
        use qlink_media::operating_point::{ContentClass, ContentProbe};
        use qlink_proto::exp_flags::{exp_flag_trigger_count, ExpFlag};
        use qlink_win_codec::codec::VideoCodecKind;

        let t0 = Instant::now();
        let frame_iv = Duration::from_millis(16);

        // Disabled normalize_content must not trigger counter
        let mut probe_off = ContentProbe::new();
        let before_off = exp_flag_trigger_count(ExpFlag::NormalizeContent);
        let _ = observe_capture_content_probe(
            &mut probe_off,
            false,
            0.5,
            60_000,
            (1920, 1080),
            frame_iv,
            VideoCodecKind::H264,
            t0,
        );
        assert_eq!(
            exp_flag_trigger_count(ExpFlag::NormalizeContent).saturating_sub(before_off),
            0
        );

        // Enabled normalize_content: drive into Motion (EMA warm-up + >=80ms dwell), then feed
        // PointerOnly/Timeout low-byte ticks (0.0, 1_200) inside and beyond the 250ms exit hysteresis!
        let mut probe = ContentProbe::new();
        let mut raw_bypass_probe = ContentProbe::new();
        let before_on = exp_flag_trigger_count(ExpFlag::NormalizeContent);
        for i in 0..=15u64 {
            let ts = t0 + Duration::from_millis(i * 16);
            let _ = observe_capture_content_probe(
                &mut probe,
                true,
                0.25,
                60_000,
                (1920, 1080),
                frame_iv,
                VideoCodecKind::H264,
                ts,
            );
            let _ = observe_capture_content_probe(
                &mut raw_bypass_probe,
                true,
                0.25,
                60_000,
                (1920, 1080),
                frame_iv,
                VideoCodecKind::H264,
                ts,
            );
        }
        let last_video_ms = 15 * 16; // 240ms
        assert_eq!(
            probe.current(),
            ContentClass::Motion,
            "sustained high-byte video frames must enter Motion after >=80ms dwell"
        );

        // Simulated PointerOnly / Timeout keepalive ticks inside 250ms exit hysteresis window:
        // by dt=67ms EMA decays below 45KB (candidate=OfficeText), yet observe_video MUST hold
        // Motion until >=250ms after the last Motion-candidate tick (+16ms -> exits at >=+266ms).
        for dt in [16u64, 67, 134, 200, 260] {
            let ts = t0 + Duration::from_millis(last_video_ms + dt);
            let cls = observe_capture_content_probe(
                &mut probe,
                true,
                0.0,
                1_200,
                (1920, 1080),
                frame_iv,
                VideoCodecKind::H264,
                ts,
            );
            let _ = raw_bypass_probe.observe(0.0, 1_200, ts);
            assert_eq!(
                cls,
                ContentClass::Motion,
                "PointerOnly/Timeout at +{dt}ms after last video must respect 250ms exit hysteresis"
            );
        }
        // Sanity check: bypassing observe_video via raw observe() WOULD have dropped out early!
        assert_eq!(
            raw_bypass_probe.current(),
            ContentClass::OfficeText,
            "direct observe() bypasses 250ms exit hysteresis, proving the fix is exercised"
        );

        // Once >=250ms has elapsed since the last Motion-candidate tick (+270ms > +16ms+250ms),
        // PointerOnly/Timeout cleanly exits Motion into OfficeText!
        let exit_ms = last_video_ms + 270;
        let after_hysteresis = observe_capture_content_probe(
            &mut probe,
            true,
            0.0,
            1_200,
            (1920, 1080),
            frame_iv,
            VideoCodecKind::H264,
            t0 + Duration::from_millis(exit_ms),
        );
        assert_eq!(
            after_hysteresis,
            ContentClass::OfficeText,
            "PointerOnly/Timeout past 250ms hysteresis must cleanly exit Motion into OfficeText"
        );

        // Continuing static ticks past 2s idle settles cleanly into Static!
        let mut final_cls = after_hysteresis;
        for step in 1..=12u64 {
            final_cls = observe_capture_content_probe(
                &mut probe,
                true,
                0.0,
                1_200,
                (1920, 1080),
                frame_iv,
                VideoCodecKind::H264,
                t0 + Duration::from_millis(exit_ms + step * 200),
            );
        }
        assert_eq!(final_cls, ContentClass::Static);

        let unit_delta = exp_flag_trigger_count(ExpFlag::NormalizeContent).saturating_sub(before_on);
        assert!(unit_delta > 0);

        // Static idle no-op tick must NOT increment NormalizeContent trigger counter
        let before_static = exp_flag_trigger_count(ExpFlag::NormalizeContent);
        let static_noop = observe_capture_content_probe(
            &mut probe,
            true,
            0.0,
            0,
            (1920, 1080),
            frame_iv,
            VideoCodecKind::H264,
            t0 + Duration::from_millis(exit_ms + 3_000),
        );
        assert_eq!(static_noop, ContentClass::Static);
        assert_eq!(
            exp_flag_trigger_count(ExpFlag::NormalizeContent).saturating_sub(before_static),
            0,
            "pure static zero-byte tick must not increment NormalizeContent trigger counter"
        );

        // Honest env-var-gated probe output for Test-QlinkPerformance.ps1
        let env_enabled = std::env::var("QLINK_NORMALIZE_CONTENT").is_ok_and(|v| v == "1");
        let mut env_probe = ContentProbe::new();
        let before_env = exp_flag_trigger_count(ExpFlag::NormalizeContent);
        let _ = observe_capture_content_probe(
            &mut env_probe,
            env_enabled,
            0.35,
            60_000,
            (1920, 1080),
            frame_iv,
            VideoCodecKind::H264,
            t0,
        );
        let delta = exp_flag_trigger_count(ExpFlag::NormalizeContent).saturating_sub(before_env);
        println!("EXP_FLAG_TRIGGER:QLINK_NORMALIZE_CONTENT={delta}");
        if env_enabled {
            assert!(delta > 0, "QLINK_NORMALIZE_CONTENT=1 must report delta > 0");
        } else {
            assert_eq!(delta, 0, "QLINK_NORMALIZE_CONTENT!=1 must report delta == 0");
        }
    }

    #[test]
    fn h5_low_tier_owner_guard_drops_on_scope_exit_and_panic() {
        let reg = LowTierOwnerRegistry::default();
        let (_g2, is_owner_2);
        {
            let (_g1, is_owner_1) = LowTierOwnerGuard::join(&reg, 0, "viewer-1".into());
            assert!(is_owner_1);
            let joined = LowTierOwnerGuard::join(&reg, 0, "viewer-2".into());
            _g2 = joined.0;
            is_owner_2 = joined.1;
            assert!(!is_owner_2);
            assert_eq!(reg.current_owner(0).as_deref(), Some("viewer-1"));
        }
        // Dropping `_g1` automatically promoted `viewer-2`
        assert_eq!(reg.current_owner(0).as_deref(), Some("viewer-2"));
        drop(_g2);
        assert_eq!(reg.current_owner(0), None);

        // Even under a panic while holding the front guard, Drop must release ownership cleanly
        let (_g_tail, _) = {
            let panic_res = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                let (_g_panic, is_front) = LowTierOwnerGuard::join(&reg, 0, "panicking-front".into());
                assert!(is_front);
                panic!("simulated early panic");
            }));
            assert!(panic_res.is_err());
            assert_eq!(reg.current_owner(0), None);
            LowTierOwnerGuard::join(&reg, 0, "survivor".into())
        };
        assert_eq!(reg.current_owner(0).as_deref(), Some("survivor"));
    }

    #[test]
    fn p23_low_tier_owner_election_and_failover() {
        let reg = LowTierOwnerRegistry::default();
        assert!(reg.join(0, "viewer-a"));
        assert!(!reg.join(0, "viewer-b"));
        assert!(!reg.join(0, "viewer-c"));
        assert_eq!(reg.current_owner(0).as_deref(), Some("viewer-a"));

        // Exactly one Low spectator owns telemetry & QualityIntent (no 2-spectator deadlock or fight)
        assert!(is_tier_producer_owner(
            capture_registry::RenditionTier::Low,
            false,
            0,
            reg.is_owner(0, "viewer-a"),
        ));
        assert!(!is_tier_producer_owner(
            capture_registry::RenditionTier::Low,
            false,
            0,
            reg.is_owner(0, "viewer-b"),
        ));
        // Shared-High non-controller viewer cannot mutate High producer
        assert!(!is_tier_producer_owner(
            capture_registry::RenditionTier::High,
            false,
            2,
            false,
        ));
        // High controller always owns High producer
        assert!(is_tier_producer_owner(
            capture_registry::RenditionTier::High,
            true,
            2,
            false,
        ));

        // Failover: when viewer-a leaves, viewer-b is immediately elected owner
        assert_eq!(reg.leave(0, "viewer-a").as_deref(), Some("viewer-b"));
        assert!(reg.is_owner(0, "viewer-b"));
        assert!(!reg.is_owner(0, "viewer-c"));

        // Middle disconnect does not disturb current owner
        assert_eq!(reg.leave(0, "viewer-c").as_deref(), Some("viewer-b"));
        assert!(reg.is_owner(0, "viewer-b"));

        // Last viewer leaves -> no owner left
        assert_eq!(reg.leave(0, "viewer-b"), None);
        assert_eq!(reg.current_owner(0), None);
    }

    #[test]
    fn p23_control_handoff_promotes_low_to_high_and_safely_demotes_shared_high() {
        use capture_registry::RenditionTier;
        use qlink_proto::control::SessionRole;

        // Low-tier viewer becoming Controller MUST immediately promote Low -> High!
        assert_eq!(
            decide_tier_transition_on_role_change(false, RenditionTier::Low, SessionRole::Controller, 1, true),
            TierTransitionAction::PromoteLowToHigh
        );
        // Former Controller demoted to Viewer while High already has >1 sub demotes High -> Low cleanly
        assert_eq!(
            decide_tier_transition_on_role_change(false, RenditionTier::High, SessionRole::Viewer, 2, true),
            TierTransitionAction::DemoteHighToLow
        );
        // Former Controller demoted while still sole High sub stays briefly so High never drops to 0 subs
        assert_eq!(
            decide_tier_transition_on_role_change(false, RenditionTier::High, SessionRole::Viewer, 1, true),
            TierTransitionAction::Stay
        );
        // Non-controller Viewer whose decoder lacks High's codec shifts to Low immediately
        assert_eq!(
            decide_tier_transition_on_role_change(false, RenditionTier::High, SessionRole::Viewer, 1, false),
            TierTransitionAction::DemoteHighToLow
        );
        // Tools-only sessions never switch rendition tier
        assert_eq!(
            decide_tier_transition_on_role_change(true, RenditionTier::Low, SessionRole::Controller, 1, true),
            TierTransitionAction::Stay
        );
    }

    #[test]
    fn p23_low_rendition_dynamic_max_qp_and_resolution_scaling() {
        use qlink_media::weak_link::Level;

        // Dynamic max_qp strictly within 38..=46 and responds to bitrate + link/queue pressure
        let (min_clean, max_clean) = compute_low_rendition_qp_bounds(10_000, true, Level::Normal, false);
        let (min_mid, max_mid) = compute_low_rendition_qp_bounds(4_000, true, Level::Normal, true);
        let (_min_lossy, max_lossy) = compute_low_rendition_qp_bounds(4_000, false, Level::Normal, true);
        let (_min_reduced, max_reduced) = compute_low_rendition_qp_bounds(1_500, false, Level::Reduced, true);
        let (min_emerg, max_emerg) = compute_low_rendition_qp_bounds(500, false, Level::Emergency, true);

        for (mn, mx) in [
            (min_clean, max_clean),
            (min_mid, max_mid),
            (_min_lossy, max_lossy),
            (_min_reduced, max_reduced),
            (min_emerg, max_emerg),
        ] {
            assert!(mn < mx);
            assert!(
                (38..=46).contains(&mx),
                "Low rendition max_qp must be in 38..=46 (not hardcoded 34), got {mx}"
            );
        }
        assert!(max_clean < max_mid);
        assert!(max_mid < max_lossy);
        assert!(max_reduced >= 44);
        assert_eq!(max_emerg, 46);

        // Dynamic resolution respects Low owner's viewport/decode bounds & bandwidth/weak-link pressure
        let mut sqc = qlink_media::sqc::EncodeSqc::new();
        let t0 = Instant::now();
        // High-bandwidth clean LAN with 1080p peer ceiling -> 1920x1080 from 4K source
        let (w_hi, h_hi) = compute_low_rendition_dimensions(
            3840,
            2160,
            1920,
            1080,
            1920,
            1080,
            100,
            10_000,
            60,
            VideoCodec::H264,
            qlink_proto::control::QualityIntentMode::Auto,
            true,
            true,
            Level::Normal,
            &mut sqc,
            t0,
        );
        assert_eq!((w_hi, h_hi), (1920, 1080));

        // Low owner with 1280x720 decoder/viewport bound MUST stay <= 1280x720
        let mut sqc_bound = qlink_media::sqc::EncodeSqc::new();
        let (w_cap, h_cap) = compute_low_rendition_dimensions(
            2560,
            1440,
            1920,
            1080,
            1280,
            720,
            100,
            8_000,
            60,
            VideoCodec::H264,
            qlink_proto::control::QualityIntentMode::OfficeText,
            true,
            true,
            Level::Normal,
            &mut sqc_bound,
            t0,
        );
        assert!(w_cap <= 1280 && h_cap <= 720, "must honor Low owner viewport bound, got {w_cap}x{h_cap}");
        assert_eq!(w_cap % 2, 0);
        assert_eq!(h_cap % 2, 0);

        // Weak-link Reduced & Emergency scale down cleanly below 1080p
        let mut sqc_weak = qlink_media::sqc::EncodeSqc::new();
        let (w_red, h_red) = compute_low_rendition_dimensions(
            1920,
            1080,
            1920,
            1080,
            1920,
            1080,
            100,
            1_500,
            24,
            VideoCodec::H264,
            qlink_proto::control::QualityIntentMode::Auto,
            true,
            false,
            Level::Reduced,
            &mut sqc_weak,
            t0,
        );
        let (w_em, h_em) = compute_low_rendition_dimensions(
            1920,
            1080,
            1920,
            1080,
            1920,
            1080,
            100,
            500,
            20,
            VideoCodec::H264,
            qlink_proto::control::QualityIntentMode::Auto,
            true,
            false,
            Level::Emergency,
            &mut sqc_weak,
            t0 + Duration::from_secs(3),
        );
        assert!(h_red <= 720 && h_red < 1080, "Reduced must scale down <=720p, got {w_red}x{h_red}");
        assert!(h_em <= 480 && h_em < h_red, "Emergency must scale down <=480p, got {w_em}x{h_em}");
        assert_eq!(w_em % 2, 0);
        assert_eq!(h_em % 2, 0);
    }

    #[test]
    fn c1_c2_host_status_metadata_and_black_frame_backoff() {
        // Exponential backoff progression (1s -> 2s -> 5s, no hard cap at 3)
        assert_eq!(black_frame_backoff_duration(0), Duration::from_secs(1));
        assert_eq!(black_frame_backoff_duration(1), Duration::from_secs(1));
        assert_eq!(black_frame_backoff_duration(2), Duration::from_secs(2));
        assert_eq!(black_frame_backoff_duration(3), Duration::from_secs(5));
        assert_eq!(black_frame_backoff_duration(10), Duration::from_secs(5));

        // Access-denied detection for Winlogon
        assert!(is_winlogon_access_denied("OpenInputDesktop failed: Access is denied. (0x80070005)"));
        assert!(is_winlogon_access_denied("os error 5"));
        assert!(!is_winlogon_access_denied("DXGI_ERROR_WAIT_TIMEOUT"));

        // HostStatus tags 32–36 population
        let producer = host_status_truth::FirstFrameDiagnostic::default();
        set_desktop_blocked_reason("winlogon_requires_service");
        // Clearing first-frame timeout MUST NOT wipe lock-screen/service-permission reasons.
        producer.report("first_frame_timeout:zero_frames_after_gdi_sw_fallback:display=0");
        producer.clear();
        let mut hs = qlink_proto::control::HostStatus::default();
        populate_host_status_metadata(&mut hs, &producer);
        assert_eq!(hs.host_app_version, remote_update::current_app_version());
        assert_eq!(hs.host_os_platform, "windows");
        assert_eq!(hs.capture_blocked_reason, "winlogon_requires_service");
        set_desktop_blocked_reason("");
        producer.report("first_frame_timeout:zero_frames_after_gdi_sw_fallback:display=0");
        populate_host_status_metadata(&mut hs, &producer);
        assert_eq!(hs.capture_blocked_reason, "first_frame_timeout:zero_frames_after_gdi_sw_fallback:display=0");
        producer.clear();
        populate_host_status_metadata(&mut hs, &producer);
        assert_eq!(hs.capture_blocked_reason, "");

        // GDI all-black pixel sampling helper
        #[cfg(windows)]
        {
            let black = vec![0u8; 64 * 64 * 4];
            assert!(capture::GdiCapturer::is_bgra_all_black(&black));
            let mut non_black = black.clone();
            non_black[384] = 0x20;
            assert!(!capture::GdiCapturer::is_bgra_all_black(&non_black));
        }
    }

    #[test]
    fn c4_adaptive_schmitt_trigger_and_gpu_static_gate() {
        // 1. Resolution-adaptive thresholds scale cleanly with pixels/(1920*1080) and keep 2.5x hysteresis
        let (enter_720, exit_720) = adaptive_static_delta_thresholds(1280, 720);
        let (enter_1080, exit_1080) = adaptive_static_delta_thresholds(1920, 1080);
        let (enter_vdd, exit_vdd) = adaptive_static_delta_thresholds(2556, 1179);
        let (enter_1440, exit_1440) = adaptive_static_delta_thresholds(2560, 1440);
        let (enter_4k, exit_4k) = adaptive_static_delta_thresholds(3840, 2160);

        assert_eq!((enter_720, exit_720), (4_000, 10_000));
        assert_eq!((enter_1080, exit_1080), (8_000, 20_000));
        assert!(
            enter_vdd >= 11_000 && enter_vdd <= 12_500,
            "2556x1179 VDD enter threshold must accommodate 4-12KB static deltas, got {enter_vdd}"
        );
        assert_eq!(exit_vdd, (enter_vdd * 5) / 2);
        assert!(enter_1440 > enter_vdd && enter_4k > enter_1440);
        assert_eq!(exit_1440, (enter_1440 * 5) / 2);
        assert_eq!(exit_4k, (enter_4k * 5) / 2);

        // 2. Schmitt Trigger byte-hysteresis eliminates 36-91fps sawtooth around threshold
        let mut gate = StaticDesktopGate::default();
        let t0 = Instant::now();
        // 9.5KB static WGC delta on 2556x1179 (previously broke 2.8KB hard cap!)
        assert!(!gate.evaluate_bytes_hysteresis(t0, 2556, 1179, 45_000, 9_500, false));
        assert!(!gate.evaluate_bytes_hysteresis(
            t0 + Duration::from_millis(500),
            2556,
            1179,
            45_000,
            10_500,
            false
        ));
        // Sustained >=600ms <= enter_vdd -> enters static
        assert!(gate.evaluate_bytes_hysteresis(
            t0 + Duration::from_millis(650),
            2556,
            1179,
            45_000,
            10_800,
            false
        ));
        // Fluctuations between enter_vdd (~11.6KB) and exit_vdd (~29KB) STAY static (no sawtooth!)
        assert!(gate.evaluate_bytes_hysteresis(
            t0 + Duration::from_millis(700),
            2556,
            1179,
            45_000,
            18_000,
            false
        ));
        assert!(gate.evaluate_bytes_hysteresis(
            t0 + Duration::from_millis(750),
            2556,
            1179,
            45_000,
            exit_vdd,
            false
        ));
        // Real motion exceeding exit_vdd (>29KB) -> exits static immediately
        assert!(!gate.evaluate_bytes_hysteresis(
            t0 + Duration::from_millis(800),
            2556,
            1179,
            45_000,
            exit_vdd + 1,
            false
        ));

        // 3. GPU 64x36 diff gate: 1 crisp settle frame, then skip; 0ms wakeup on >=1 dirty block
        let mut gpu_gate = StaticDesktopGate::default();
        assert!(!gpu_gate.evaluate_gpu_diff(12, false)); // active motion
        assert!(!gpu_gate.evaluate_gpu_diff(0, false));  // 1st zero-dirty -> crisp settle frame
        assert!(gpu_gate.evaluate_gpu_diff(0, false));   // 2nd zero-dirty -> skip NVENC!
        assert!(gpu_gate.evaluate_gpu_diff(0, false));   // stays static
        assert!(!gpu_gate.evaluate_gpu_diff(1, false));  // >=1 dirty block -> 0ms instant wakeup!
        assert!(!gpu_gate.evaluate_gpu_diff(0, false));  // needs 2 consecutive zeros again
        assert!(gpu_gate.evaluate_gpu_diff(0, false));
        assert!(!gpu_gate.evaluate_gpu_diff(0, true));   // force_active (IDR/cursor) -> instant wakeup!
    }

    #[test]
    fn c4_single_source_cursor_ownership_high_dpi_and_omission_truth() {
        // Exhaustively verify Single-Source-of-Truth invariant across all 16 combinations:
        // `cursor_omitted` MUST equal `(capturer_omits_cursor && !bake_cursor)`.
        for draw_cursor in [false, true] {
            for hw_wanted in [false, true] {
                for capturer_omits_cursor in [false, true] {
                    for hw_eligible in [false, true] {
                        let own = resolve_frame_cursor_ownership(
                            draw_cursor,
                            hw_wanted,
                            capturer_omits_cursor,
                            hw_eligible,
                        );
                        assert_eq!(
                            own.cursor_omitted,
                            capturer_omits_cursor && !own.bake_cursor,
                            "Single-Source-of-Truth violated for draw={draw_cursor} hw={hw_wanted} cap_omit={capturer_omits_cursor} eligible={hw_eligible}: {own:?}"
                        );
                    }
                }
            }
        }

        // Critical C4-2 regression: mobile/virtual-cursor viewer hides Host cursor (`draw_cursor = false`),
        // high-DPI Windows cursor exceeds 64x64 (`hw_eligible = false`), capturer omits cursor (`true`):
        // MUST NOT force-bake oversize cursor AND MUST set FLAG_CURSOR_OMITTED!
        let mobile_hidpi = resolve_frame_cursor_ownership(false, true, true, false);
        assert_eq!(
            mobile_hidpi,
            FrameCursorOwnership {
                bake_cursor: false,
                cursor_omitted: true,
            }
        );

        // Legacy Win10 WGC where `SetIsCursorCaptureEnabled(false)` failed (`capturer_omits_cursor = false`):
        // driver already baked cursor -> MUST NOT double-bake AND MUST clear FLAG_CURSOR_OMITTED (never lie!).
        let legacy_wgc_hidden = resolve_frame_cursor_ownership(false, true, false, true);
        assert_eq!(
            legacy_wgc_hidden,
            FrameCursorOwnership {
                bake_cursor: false,
                cursor_omitted: false,
            }
        );

        // Desktop viewer explicitly requesting native cursor (`draw_cursor = true`) with >64x64 custom cursor:
        // bakes into VRAM and honestly clears FLAG_CURSOR_OMITTED so viewer never double-draws.
        let desktop_oversize = resolve_frame_cursor_ownership(true, true, true, false);
        assert_eq!(
            desktop_oversize,
            FrameCursorOwnership {
                bake_cursor: true,
                cursor_omitted: false,
            }
        );

        // Standard R7 HW cursor passthrough (`draw_cursor = true, hw_wanted = true, cap_omit = true, eligible = true`):
        let desktop_hw = resolve_frame_cursor_ownership(true, true, true, true);
        assert_eq!(
            desktop_hw,
            FrameCursorOwnership {
                bake_cursor: false,
                cursor_omitted: true,
            }
        );
    }

    #[test]
    fn first_frame_watchdog_normal_emit_resets_and_prevents_fallback() {
        let t0 = Instant::now();
        let mut wd = FirstFrameWatchdog::default();

        assert_eq!(wd.poll(t0, true, false), FirstFrameWatchdogAction::None);
        assert_eq!(wd.no_frame_since, Some(t0));
        assert!(!wd.first_valid_frame_emitted);

        assert_eq!(
            wd.poll(t0 + Duration::from_millis(1200), true, false),
            FirstFrameWatchdogAction::None
        );

        // Valid encoded frame arrives before 2.5s -> marks emitted & requests clearing blocked reason.
        assert_eq!(
            wd.on_valid_frame_emitted(),
            FirstFrameWatchdogAction::ClearBlockedReason
        );
        assert!(wd.first_valid_frame_emitted);
        assert_eq!(wd.no_frame_since, None);
        assert!(!wd.zero_frame_fallback_attempted);

        // Subsequent polls well past 2.5s / 5.5s must remain silent.
        assert_eq!(
            wd.poll(t0 + Duration::from_secs(10), true, false),
            FirstFrameWatchdogAction::None
        );
        assert!(!wd.zero_frame_fallback_attempted);
    }

    #[test]
    fn first_frame_watchdog_does_not_misfire_when_lock_or_desktop_blocked() {
        let t0 = Instant::now();
        let mut wd = FirstFrameWatchdog::default();

        // Blocked by lock screen / Winlogon permission from t=0 to t=6s -> must never trigger fallback.
        assert_eq!(wd.poll(t0, true, true), FirstFrameWatchdogAction::None);
        assert_eq!(wd.no_frame_since, None);
        assert_eq!(
            wd.poll(t0 + Duration::from_secs(6), true, true),
            FirstFrameWatchdogAction::None
        );
        assert!(!wd.zero_frame_fallback_attempted);
        assert!(!wd.diagnostic_reported);

        // Once unlocked at t=6s, watchdog starts a fresh 2.5s window rather than firing immediately.
        let unlock_at = t0 + Duration::from_secs(6);
        assert_eq!(wd.poll(unlock_at, true, false), FirstFrameWatchdogAction::None);
        assert_eq!(wd.no_frame_since, Some(unlock_at));
        assert_eq!(
            wd.poll(unlock_at + Duration::from_millis(2499), true, false),
            FirstFrameWatchdogAction::None
        );
        assert_eq!(
            wd.poll(unlock_at + Duration::from_millis(2500), true, false),
            FirstFrameWatchdogAction::TriggerPhysicalGdiSwFallback
        );
    }

    #[test]
    fn first_frame_watchdog_pauses_diagnostic_if_locked_after_fallback() {
        let t0 = Instant::now();
        let mut wd = FirstFrameWatchdog::default();
        assert_eq!(wd.poll(t0, true, false), FirstFrameWatchdogAction::None);
        assert_eq!(wd.poll(t0 + Duration::from_millis(2500), true, false),
                   FirstFrameWatchdogAction::TriggerPhysicalGdiSwFallback);
        assert_eq!(wd.poll(t0 + Duration::from_secs(3), true, true), FirstFrameWatchdogAction::None);
        assert_eq!(wd.poll(t0 + Duration::from_secs(20), true, true), FirstFrameWatchdogAction::None);
        let unlock = t0 + Duration::from_secs(21);
        assert_eq!(wd.poll(unlock, true, false), FirstFrameWatchdogAction::None);
        assert_eq!(wd.poll(unlock + Duration::from_millis(2999), true, false), FirstFrameWatchdogAction::None);
        assert_eq!(wd.poll(unlock + Duration::from_secs(3), true, false),
                   FirstFrameWatchdogAction::ReportDiagnosticBlocked);
    }

    #[test]
    fn first_frame_watchdog_triggers_fallback_once_at_2_5s_and_reports_diag_after_3_0s() {
        let t0 = Instant::now();
        let mut wd = FirstFrameWatchdog::default();

        assert_eq!(wd.poll(t0, true, false), FirstFrameWatchdogAction::None);
        assert_eq!(
            wd.poll(t0 + Duration::from_millis(2499), true, false),
            FirstFrameWatchdogAction::None
        );

        // At 2.5s: trigger physical primary + GDI + SW fallback exactly once.
        let t_fallback = t0 + Duration::from_millis(2500);
        assert_eq!(
            wd.poll(t_fallback, true, false),
            FirstFrameWatchdogAction::TriggerPhysicalGdiSwFallback
        );
        assert!(wd.zero_frame_fallback_attempted);
        assert_eq!(wd.zero_frame_fallback_at, Some(t_fallback));

        // Polling between 2.5s and 5.499s must NOT re-trigger fallback or report diagnostic early.
        assert_eq!(
            wd.poll(t_fallback + Duration::from_millis(500), true, false),
            FirstFrameWatchdogAction::None
        );
        assert_eq!(
            wd.poll(t_fallback + Duration::from_millis(2999), true, false),
            FirstFrameWatchdogAction::None
        );

        // At fallback + 3.0s: report diagnostic blocked reason once.
        let t_diag = t_fallback + Duration::from_millis(3000);
        assert_eq!(
            wd.poll(t_diag, true, false),
            FirstFrameWatchdogAction::ReportDiagnosticBlocked
        );
        assert!(wd.diagnostic_reported);
        assert_eq!(
            wd.poll(t_diag + Duration::from_secs(5), true, false),
            FirstFrameWatchdogAction::None
        );

        // Verify diagnostic reason formatting cleanly (without mutating the global
        // DESKTOP_BLOCKED_REASON static tested concurrently by c1_c2_host_status_metadata).
        let reason = format_first_frame_blocked_reason(0, "gdi", "mf_h264_sw", true);
        assert!(reason.starts_with(FIRST_FRAME_TIMEOUT_REASON_PREFIX));
        assert!(reason.contains("display=0"));
        assert!(reason.contains("capture=gdi"));
        assert!(reason.contains("encoder=mf_h264_sw"));
        let no_enc_reason = format_first_frame_blocked_reason(1, "gdi", "none", false);
        assert!(no_enc_reason.starts_with(FIRST_FRAME_TIMEOUT_REASON_PREFIX));
        assert!(no_enc_reason.contains("no_encoder"));

        // Late frame recovery clears diagnostic state.
        assert_eq!(
            wd.on_valid_frame_emitted(),
            FirstFrameWatchdogAction::ClearBlockedReason
        );
        assert!(wd.first_valid_frame_emitted);
        assert!(!wd.diagnostic_reported);
    }

    #[test]
    fn first_frame_watchdog_resets_completely_when_no_subscribers() {
        let t0 = Instant::now();
        let mut wd = FirstFrameWatchdog::default();

        assert_eq!(wd.poll(t0, true, false), FirstFrameWatchdogAction::None);
        assert_eq!(
            wd.poll(t0 + Duration::from_millis(2500), true, false),
            FirstFrameWatchdogAction::TriggerPhysicalGdiSwFallback
        );
        assert_eq!(
            wd.poll(t0 + Duration::from_millis(5500), true, false),
            FirstFrameWatchdogAction::ReportDiagnosticBlocked
        );
        assert!(wd.zero_frame_fallback_attempted);
        assert!(wd.diagnostic_reported);

        // All subscribers leave -> every watchdog field resets to zero/default.
        assert_eq!(
            wd.poll(t0 + Duration::from_millis(5600), false, false),
            FirstFrameWatchdogAction::None
        );
        assert!(!wd.first_valid_frame_emitted);
        assert_eq!(wd.no_frame_since, None);
        assert!(!wd.zero_frame_fallback_attempted);
        assert_eq!(wd.zero_frame_fallback_at, None);
        assert!(!wd.diagnostic_reported);

        // Next subscriber gets a clean 2.5s budget.
        let t_next = t0 + Duration::from_secs(10);
        assert_eq!(wd.poll(t_next, true, false), FirstFrameWatchdogAction::None);
        assert_eq!(
            wd.poll(t_next + Duration::from_millis(2500), true, false),
            FirstFrameWatchdogAction::TriggerPhysicalGdiSwFallback
        );
    }

    #[test]
    fn first_frame_timeout_clear_only_clears_producer_and_preserves_other_reasons() {
        let producer = host_status_truth::FirstFrameDiagnostic::default();
        let reason = format_first_frame_blocked_reason(0, "gdi", "mf_h264_sw", true);
        producer.report(&reason);
        assert_eq!(host_status_truth::active_capture_reason("", &producer), reason);
        producer.clear();
        assert_eq!(host_status_truth::active_capture_reason("", &producer), "");
        assert_eq!(host_status_truth::active_capture_reason("winlogon_requires_service", &producer), "winlogon_requires_service");
    }

    #[test]
    fn p0_1_async_gpu_diff_never_drops_transition_frame_after_single_zero_dirty() {
        let mut gate = StaticDesktopGate::default();

        // Active motion: async non-blocking mode (`was_static == false`)
        let was_static = gate.in_static;
        assert!(!was_static);
        assert_eq!(
            gate.evaluate_gpu_diff_and_skip(was_static, 10, false, false),
            (false, false)
        );

        // Frame N-1: 1st zero-dirty sample from async readback -> still active, encoded
        let was_static = gate.in_static;
        assert!(!was_static);
        assert_eq!(
            gate.evaluate_gpu_diff_and_skip(was_static, 0, false, false),
            (false, false)
        );
        assert!(!gate.in_static);

        // Frame N: REAL CHANGE right after 1 zero-dirty sample!
        // Because `was_static == false`, `detect_frame_diff_64x36(..., !was_static)` used async
        // ping-pong readback which still reflects Frame N-1 (0 dirty). Gate flips `in_static = true`
        // so Frame N+1 switches to sync readback, MUST NOT drop Frame N (`should_skip == false`)!
        let was_static = gate.in_static;
        assert!(!was_static);
        let (is_static, should_skip) =
            gate.evaluate_gpu_diff_and_skip(was_static, 0, false, false);
        assert!(is_static);
        assert!(
            !should_skip,
            "transition frame with lagged async diff must never be skipped"
        );
        assert!(gate.in_static);

        // Frame N+1 (desktop truly stayed static): `was_static == true` -> sync readback confirms
        // 0 dirty on current frame -> NOW safe to skip!
        let was_static = gate.in_static;
        assert!(was_static);
        assert_eq!(
            gate.evaluate_gpu_diff_and_skip(was_static, 0, false, false),
            (true, true)
        );
        // Keepalive due overrides skip even in confirmed static state
        assert_eq!(
            gate.evaluate_gpu_diff_and_skip(gate.in_static, 0, false, true),
            (true, false)
        );

        // Frame N+2 (change detected via sync readback): exits static immediately and encodes
        assert_eq!(
            gate.evaluate_gpu_diff_and_skip(gate.in_static, 1, false, false),
            (false, false)
        );
        assert!(!gate.in_static);
    }

    #[test]
    fn first_frame_watchdog_decouples_sw_fallback_and_rearms_on_display_switch() {
        let t0 = Instant::now();
        let mut wd = FirstFrameWatchdog::default();

        // Trigger GDI+SW fallback after 2.5s of 0 frames
        assert_eq!(wd.poll(t0, true, false), FirstFrameWatchdogAction::None);
        assert_eq!(
            wd.poll(t0 + Duration::from_millis(2500), true, false),
            FirstFrameWatchdogAction::TriggerPhysicalGdiSwFallback
        );
        assert!(wd.zero_frame_fallback_attempted);
        assert!(wd.sw_fallback_active);

        // Explicit reload unlocks SW fallback without re-triggering fallback loop on same output
        wd.clear_sw_fallback();
        assert!(!wd.sw_fallback_active);
        assert!(wd.zero_frame_fallback_attempted);
        assert_eq!(
            wd.poll(t0 + Duration::from_millis(3000), true, false),
            FirstFrameWatchdogAction::None
        );

        // Normal frames arrive on healthy display -> watchdog disarmed
        assert_eq!(
            wd.on_valid_frame_emitted(),
            FirstFrameWatchdogAction::ClearBlockedReason
        );
        assert!(wd.first_valid_frame_emitted);

        // Mid-session switch onto a broken virtual display: `reset_for_display_switch()` must
        // clear SW lock and re-arm the 2.5s watchdog so it auto-recovers back to physical primary.
        wd.reset_for_display_switch();
        assert!(!wd.first_valid_frame_emitted);
        assert!(!wd.zero_frame_fallback_attempted);
        assert!(!wd.sw_fallback_active);
        assert!(!wd.diagnostic_reported);

        let t_sw = t0 + Duration::from_secs(20);
        assert_eq!(wd.poll(t_sw, true, false), FirstFrameWatchdogAction::None);
        assert_eq!(
            wd.poll(t_sw + Duration::from_millis(2499), true, false),
            FirstFrameWatchdogAction::None
        );
        assert_eq!(
            wd.poll(t_sw + Duration::from_millis(2500), true, false),
            FirstFrameWatchdogAction::TriggerPhysicalGdiSwFallback
        );
        assert!(wd.sw_fallback_active);

        // Subscribers disconnect -> clears both fallback lock and attempted flag
        assert_eq!(
            wd.poll(t_sw + Duration::from_secs(3), false, false),
            FirstFrameWatchdogAction::None
        );
        assert!(!wd.sw_fallback_active);
        assert!(!wd.zero_frame_fallback_attempted);
    }
}
