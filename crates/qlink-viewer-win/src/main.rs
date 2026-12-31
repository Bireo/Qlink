//! Qlink Windows Viewer Binary (`qlink-viewer-win`).
//!
//! Full Phase 1.3b Pipeline (100% Pure Rust):
//!   Connect via Free-First 4-Tier QUIC (LAN -> Public IPv6 -> IPv4 P2P -> Backup Relay)
//!   -> Adaptive RS-FEC 0-RTT Reassembly -> BatchDecodeScheduler (<=8 units / 4ms budget)
//!   -> Windows Media Foundation Low-Latency H.264 Decoder -> Native Win32 Interactive GUI Window
//!   + Real-time Mouse / Wheel / Keyboard Remote Control & Live HUD Title Bar.

#[cfg(feature = "dev-telemetry")]
mod autotest;
mod decode_session;
mod hw_cursor;
#[cfg(windows)]
mod presenter;
mod ui_config;
mod window;

use anyhow::Result;
use clap::Parser;
use qlink_core::viewer::{ViewerConnectOptions, ViewerSession};
use qlink_core::{DeviceIdentity, ReconstructedFrame};
use qlink_media::pipeline::BatchDecodeScheduler;
#[cfg(not(windows))]
use qlink_proto::control::VideoCodec;
use qlink_proto::control::{ControlPayload, InputEvent, RequestIdr};
use std::net::SocketAddr;
use std::path::PathBuf;
use std::time::{Duration, Instant};
use tokio::sync::{mpsc, oneshot};

#[derive(Parser, Debug)]
#[command(name = "qlink-viewer-win", about = "Qlink Windows Remote Viewer (H.264 + QUIC + RS-FEC)")]
struct Args {
    /// Target Host Permanent Device ID (e.g. QL-ABCD-EFGH-IJKL-MNOP). Optional only for standalone --wol.
    #[arg(long)]
    target: Option<String>,
    /// Qlink Hub WebSocket signaling URL
    #[arg(long, env = "QLINK_HUB_URL", default_value = "ws://127.0.0.1:9000/ws")]
    hub_url: String,
    /// Optional STUN server address for IPv4 NAT discovery
    #[arg(long, env = "QLINK_STUN_ADDR")]
    stun: Option<SocketAddr>,
    /// Force backup Relay instead of Free LAN/IPv6/P2P (for testing relay path)
    #[arg(long, default_value_t = false)]
    force_relay: bool,
    /// Run without opening the Win32 desktop GUI window (CLI telemetry only)
    #[arg(long, default_value_t = false)]
    headless: bool,
    /// Disable local desktop audio playback (WASAPI Render)
    #[arg(long, default_value_t = false)]
    no_audio: bool,
    /// Path to persistent Viewer identity JSON
    #[arg(long)]
    identity: Option<PathBuf>,
    /// Disable bidirectional clipboard synchronization
    #[arg(long, default_value_t = false)]
    no_clipboard: bool,
    /// Clipboard sync direction: bidirectional | send_only | receive_only | disabled
    #[arg(long, default_value = "bidirectional")]
    clipboard_dir: String,
    /// Block syncing high-risk credentials (private keys, JWTs, API tokens) over clipboard
    #[arg(long, default_value_t = false)]
    block_sensitive_clipboard: bool,
    /// QUIC port forward spec LOCAL_PORT:REMOTE_HOST:REMOTE_PORT (repeatable)
    #[arg(long = "forward", value_name = "SPEC")]
    forwards: Vec<String>,
    /// One-shot efficiency tool: list remote directory and exit
    #[arg(long, value_name = "REMOTE_DIR")]
    ls: Option<String>,
    /// One-shot efficiency tool: resumable download from remote path (requires --local)
    #[arg(long, value_name = "REMOTE_PATH")]
    download: Option<String>,
    /// One-shot efficiency tool: resumable upload from local path (requires --remote)
    #[arg(long, value_name = "LOCAL_PATH")]
    upload: Option<PathBuf>,
    /// Local path destination for --download
    #[arg(long, value_name = "LOCAL_PATH")]
    local: Option<PathBuf>,
    /// Remote path destination for --upload
    #[arg(long, value_name = "REMOTE_PATH")]
    remote: Option<String>,
    /// Interactive persistent ConPTY remote terminal session ID (survives disconnect!)
    #[arg(long, value_name = "SESSION_ID")]
    shell: Option<String>,
    /// Remote assistance code to answer Host's salted BLAKE3 challenge
    #[arg(long, env = "QLINK_ASSIST_CODE")]
    assist_code: Option<String>,
    /// Stream local microphone audio to Host over QUIC datagram (bidirectional voice)
    #[arg(long, default_value_t = false)]
    mic: bool,
    /// Enable local Windows XInput gamepad polling (125Hz) & force-feedback rumble
    #[arg(long, default_value_t = false)]
    gamepad: bool,
    /// Request Host to enable crash-safe privacy screen on connect
    #[arg(long, default_value_t = false)]
    privacy_screen: bool,
    /// Preferred privacy screensaver wallpaper ID sent to Host (e.g. `tech_grid`, `crt_green`, `solid_black`)
    #[arg(long, default_value = "tech_grid")]
    privacy_wallpaper: String,
    /// Request Host to mute physical speakers on connect
    #[arg(long, default_value_t = false)]
    mute_host: bool,
    /// One-shot security command: lock remote Windows desktop and exit
    #[arg(long, default_value_t = false)]
    lock_host: bool,
    /// Send Wake-on-LAN Magic Packet (`MAC` or `MAC@IP:PORT`; local if no --target, relayed via Host if --target set)
    #[arg(long, value_name = "MAC")]
    wol: Option<String>,
    /// Grace period for Free LAN/IPv6/UPnP/P2P punching before falling back to backup Relay (ms)
    #[arg(long, default_value_t = 4500)]
    p2p_grace_ms: u64,
    /// Run standalone P2P & NAT connectivity diagnostics (NAT type, UPnP, STUN RTT, IPv6, Overlay NICs) and exit
    #[arg(long, default_value_t = false)]
    net_diag: bool,
    /// Opt-in overlay/mesh NIC allowlist (e.g. `1` or `easytier,10.126.`); maps to QLINK_ALLOW_OVERLAY_NICS
    #[arg(long, value_name = "SPEC")]
    allow_overlay_nic: Option<String>,
    /// View-only (watch) mode: receive remote screen & audio without sending mouse/keyboard/gamepad input
    #[arg(long, default_value_t = false)]
    view_only: bool,
    /// Optional Desktop Settings keymap JSON (localOnlyShortcuts, functionShortcuts, macKeyMapping)
    #[arg(long, env = "QLINK_VIEWER_KEYMAP_JSON")]
    keymap_json: Option<String>,
    /// Preferred target streaming FPS requested from Host on connect (15..144)
    #[arg(long, default_value_t = 60)]
    fps: u32,
    /// Preferred target bitrate ceiling in kbps requested from Host on connect (1000..50000)
    #[arg(long, default_value_t = 20000)]
    bitrate_kbps: u32,
    /// Disable automatic congestion quality mode on connect (honor fixed bitrate ceiling)
    #[arg(long, default_value_t = false)]
    no_auto_quality: bool,
    /// v2.0 Quality Intent Mode (`auto`, `office_text`, `gaming`, `power_save`)
    #[arg(long, default_value = "auto")]
    quality_intent: String,
    /// Read JSON control notifications (e.g. control-request nudges) from parent process via stdin
    #[arg(long, default_value_t = false)]
    ipc_stdin: bool,
    /// One-shot physical-screen message popup sent to Host (works in both Controller and Viewer mode!)
    #[arg(long, value_name = "TEXT")]
    send_popup: Option<String>,
    /// Disallow pure server relay fallback & forced relay (server maintenance policy; keeps P2P assist punching)
    #[arg(long, default_value_t = false)]
    disallow_pure_relay: bool,
    /// Explicitly preempt an active controller on the same account (one-shot on initial connect)
    #[arg(long, default_value_t = false)]
    force_takeover: bool,
    /// Persistent file-transfer IPC worker: stay connected and serve newline-delimited JSON
    /// requests (`ls` / `download` / `upload`) on stdin until EOF. Used by the Desktop app so
    /// repeated file operations reuse ONE authenticated QUIC session instead of paying a fresh
    /// 4.5s hole-punch + handshake per operation.
    #[arg(long, default_value_t = false)]
    file_ipc: bool,
    /// Run the 10-stage v3.0 PC-to-PC extreme-stress AutoTest suite automatically once connected (Dev only)
    #[cfg(feature = "dev-telemetry")]
    #[arg(long, default_value_t = false)]
    autotest: bool,
}

#[cfg(windows)]
fn enable_dpi_awareness() {
    use std::ffi::c_void;
    use windows::core::s;
    use windows::Win32::System::LibraryLoader::{GetProcAddress, LoadLibraryA};
    unsafe {
        if let Ok(u32_mod) = LoadLibraryA(s!("user32.dll")) {
            if let Some(f) = GetProcAddress(u32_mod, s!("SetProcessDpiAwarenessContext")) {
                type SetCtxFn = unsafe extern "system" fn(*const c_void) -> i32;
                let set_ctx: SetCtxFn = std::mem::transmute(f);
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
    directories::ProjectDirs::from("io", "qlink", "Qlink")
        .map(|d| d.config_dir().join("viewer-identity.json"))
        .unwrap_or_else(|| PathBuf::from("qlink-viewer-identity.json"))
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
struct SavedDeviceQuality {
    quality_idx: u8,
    target_fps_sel: u32,
    #[serde(default)]
    custom_bitrate_kbps: u32,
}

fn device_quality_store_path() -> PathBuf {
    directories::ProjectDirs::from("io", "qlink", "Qlink")
        .map(|d| d.data_local_dir().join("device_quality.json"))
        .unwrap_or_else(|| PathBuf::from("device_quality.json"))
}

fn load_device_quality(target_device_id: &str) -> Option<SavedDeviceQuality> {
    let key = target_device_id.trim();
    if key.is_empty() {
        return None;
    }
    let raw = std::fs::read_to_string(device_quality_store_path()).ok()?;
    let map: std::collections::HashMap<String, SavedDeviceQuality> =
        serde_json::from_str(&raw).ok()?;
    map.get(key).cloned()
}

fn save_device_quality(target_device_id: &str, entry: SavedDeviceQuality) {
    let key = target_device_id.trim();
    if key.is_empty() {
        return;
    }
    let path = device_quality_store_path();
    if let Some(parent) = path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    let mut map: std::collections::HashMap<String, SavedDeviceQuality> =
        std::fs::read_to_string(&path)
            .ok()
            .and_then(|raw| serde_json::from_str(&raw).ok())
            .unwrap_or_default();
    map.insert(key.to_string(), entry);
    if let Ok(json) = serde_json::to_string_pretty(&map) {
        let tmp = path.with_extension("json.tmp");
        if std::fs::write(&tmp, &json).is_ok() && std::fs::rename(&tmp, &path).is_err() {
            let _ = std::fs::write(&path, &json);
            let _ = std::fs::remove_file(&tmp);
        }
    }
}

#[cfg(windows)]
mod win_dpapi {
    use std::ffi::c_void;

    #[repr(C)]
    struct DataBlob {
        cb_data: u32,
        pb_data: *mut u8,
    }

    #[link(name = "crypt32")]
    extern "system" {
        fn CryptUnprotectData(
            p_data_in: *const DataBlob,
            ppsz_data_descr: *mut *mut u16,
            p_optional_entropy: *const DataBlob,
            pv_reserved: *mut c_void,
            p_prompt_struct: *const c_void,
            dw_flags: u32,
            p_data_out: *mut DataBlob,
        ) -> i32;
    }

    #[link(name = "kernel32")]
    extern "system" {
        fn LocalFree(hmem: *mut c_void) -> *mut c_void;
    }

    const CRYPTPROTECT_UI_FORBIDDEN: u32 = 0x01;

    pub fn unprotect(cipher: &[u8]) -> Result<Vec<u8>, String> {
        let mut input = cipher.to_vec();
        let in_blob = DataBlob {
            cb_data: u32::try_from(input.len()).map_err(|_| "payload too large".to_string())?,
            pb_data: input.as_mut_ptr(),
        };
        let mut out_blob = DataBlob {
            cb_data: 0,
            pb_data: std::ptr::null_mut(),
        };
        let ok = unsafe {
            CryptUnprotectData(
                &in_blob,
                std::ptr::null_mut(),
                std::ptr::null(),
                std::ptr::null_mut(),
                std::ptr::null(),
                CRYPTPROTECT_UI_FORBIDDEN,
                &mut out_blob,
            )
        };
        if ok == 0 || out_blob.pb_data.is_null() {
            return Err("DPAPI CryptUnprotectData failed".into());
        }
        let result = unsafe {
            let slice = std::slice::from_raw_parts_mut(out_blob.pb_data, out_blob.cb_data as usize);
            let copy = slice.to_vec();
            slice.fill(0);
            LocalFree(out_blob.pb_data as *mut c_void);
            copy
        };
        Ok(result)
    }
}

#[derive(Debug, Clone, Default, serde::Serialize, serde::Deserialize)]
struct SavedDeviceUnlock {
    #[serde(default)]
    enabled: bool,
    #[serde(default)]
    password_dpapi_b64: String,
    #[serde(flatten)]
    extra: serde_json::Map<String, serde_json::Value>,
}

fn device_unlock_store_path() -> PathBuf {
    directories::ProjectDirs::from("io", "qlink", "Qlink")
        .map(|d| d.data_local_dir().join("device_unlock.json"))
        .unwrap_or_else(|| PathBuf::from("device_unlock.json"))
}

fn canonical_device_key(id: &str) -> String {
    id.chars()
        .filter(|c| !c.is_whitespace() && *c != '-')
        .map(|c| c.to_ascii_lowercase())
        .collect()
}

/// Returns `(enabled, password_configured, decrypted_password_if_any)` for `target_device_id`.
fn load_device_unlock(target_device_id: &str) -> (bool, bool, Option<String>) {
    let key = target_device_id.trim();
    if key.is_empty() {
        return (false, false, None);
    }
    let Ok(raw) = std::fs::read_to_string(device_unlock_store_path()) else {
        return (false, false, None);
    };
    let Ok(map) = serde_json::from_str::<std::collections::HashMap<String, SavedDeviceUnlock>>(&raw)
    else {
        return (false, false, None);
    };
    let entry = map.get(key).or_else(|| {
        let target_canon = canonical_device_key(key);
        map.iter()
            .find(|(k, _)| canonical_device_key(k) == target_canon)
            .map(|(_, v)| v)
    });
    let Some(entry) = entry else {
        return (false, false, None);
    };
    let b64 = entry.password_dpapi_b64.trim();
    if b64.is_empty() {
        return (entry.enabled, false, None);
    }
    #[cfg(windows)]
    {
        let Ok(cipher) = data_encoding::BASE64.decode(b64.as_bytes()) else {
            return (entry.enabled, false, None);
        };
        match win_dpapi::unprotect(&cipher) {
            Ok(mut plain) => {
                let pwd = String::from_utf8(plain.clone()).ok();
                plain.fill(0);
                let configured = pwd.as_deref().is_some_and(|s| !s.is_empty());
                (entry.enabled, configured, pwd.filter(|s| !s.is_empty()))
            }
            Err(e) => {
                tracing::warn!(error = %e, "Failed to decrypt device_unlock.json DPAPI credential");
                (entry.enabled, false, None)
            }
        }
    }
    #[cfg(not(windows))]
    {
        (entry.enabled, false, None)
    }
}

fn set_device_unlock_enabled(target_device_id: &str, enabled: bool) -> bool {
    let key = target_device_id.trim();
    if key.is_empty() {
        return false;
    }
    let path = device_unlock_store_path();
    let Ok(raw) = std::fs::read_to_string(&path) else {
        return false;
    };
    let Ok(mut map) =
        serde_json::from_str::<std::collections::HashMap<String, SavedDeviceUnlock>>(&raw)
    else {
        return false;
    };
    let matched_key = if map.contains_key(key) {
        Some(key.to_string())
    } else {
        let target_canon = canonical_device_key(key);
        map.keys()
            .find(|k| canonical_device_key(k) == target_canon)
            .cloned()
    };
    let Some(actual_key) = matched_key else {
        return false;
    };
    if let Some(entry) = map.get_mut(&actual_key) {
        entry.enabled = enabled;
    }
    if let Ok(json) = serde_json::to_string_pretty(&map) {
        let tmp = path.with_extension("json.tmp");
        if std::fs::write(&tmp, &json).is_ok() && std::fs::rename(&tmp, &path).is_err() {
            let _ = std::fs::write(&path, &json);
            let _ = std::fs::remove_file(&tmp);
        }
        true
    } else {
        false
    }
}

fn parse_cli_quality_intent(raw: &str) -> Option<qlink_proto::control::QualityIntentMode> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "office_text" | "office-text" | "office" => {
            Some(qlink_proto::control::QualityIntentMode::OfficeText)
        }
        "gaming" | "game" => Some(qlink_proto::control::QualityIntentMode::Gaming),
        "power_save" | "power-save" | "powersave" => {
            Some(qlink_proto::control::QualityIntentMode::PowerSave)
        }
        "auto" => Some(qlink_proto::control::QualityIntentMode::Auto),
        _ => None,
    }
}

fn build_viewer_quality_intent(
    quality_idx: u8,
    target_fps: u32,
    init_bitrate: u32,
    true_color_444: bool,
    scale_pct: u32,
    cli_intent: Option<qlink_proto::control::QualityIntentMode>,
) -> qlink_proto::control::QualityIntent {
    let (is_auto, br) = match quality_idx {
        1 => (false, 6_000),
        2 => (false, 14_000),
        3 => (false, 24_000),
        4 => (false, 40_000),
        5 => (false, 60_000),
        _ => (true, init_bitrate),
    };
    let sc = scale_pct.clamp(50, 100);
    let mode = cli_intent.unwrap_or(qlink_proto::control::QualityIntentMode::Auto);
    qlink_proto::control::QualityIntent {
        mode: mode as i32,
        manual_bitrate_kbps: if is_auto { 0 } else { br },
        max_fps: target_fps,
        manual_scale_pct: sc,
        allow_444: true_color_444,
    }
}

/// Resolves HUD end-to-end frame latency (ms) consistently with segmented pipeline telemetry.
/// Uses `snap.total_p50_ms` when available (>0.5ms), otherwise the exact sum of the 5 segments
/// (`cap + enc + net_fec + dec + present`), falling back to `fallback_ms` only before samples arrive.
fn resolve_hud_frame_delay_ms(
    snap: &qlink_media::telemetry::LatencySnapshot,
    fallback_ms: f64,
) -> f64 {
    if snap.total_p50_ms > 0.5 {
        return f64::from(snap.total_p50_ms);
    }
    let seg_sum = f64::from(
        snap.cap_p50_ms
            + snap.enc_p50_ms
            + snap.net_fec_p50_ms
            + snap.dec_p50_ms
            + snap.present_p50_ms,
    );
    if seg_sum > 0.5 {
        seg_sum
    } else {
        fallback_ms
    }
}

/// Resolves HUD FPS from true DXGI-confirmed `displayed` presents when >0, falling back cleanly
/// to `submitted`, then `decoded` / window decoded FPS (or `rx_fps` in headless mode).
fn resolve_control_feedback_fps(
    headless: bool,
    rx_fps: f64,
    decoded_window_fps: f64,
    rates: qlink_media::telemetry::FrameRates,
) -> f64 {
    if headless {
        return rx_fps;
    }
    if rates.displayed > 0 {
        f64::from(rates.displayed)
    } else if rates.submitted > 0 {
        f64::from(rates.submitted)
    } else if rates.decoded > 0 {
        f64::from(rates.decoded)
    } else {
        decoded_window_fps
    }
}

fn resolve_display_fps(
    headless: bool,
    rx_fps: f64,
    rates: qlink_media::telemetry::FrameRates,
    observed: bool,
) -> Option<f64> {
    if headless { Some(rx_fps) }
    else if observed && (rates.displayed > 0 || rates.submitted == 0) { Some(f64::from(rates.displayed)) }
    else { None }
}

/// Builds the bidirectional `HostCommand` control message instructing Host to enable or disable
/// downstream `0x06` BGP Assist mirroring (`"assist:on"` / `"assist:off"`).
fn build_relay_assist_host_command(enabled: bool) -> qlink_proto::control::HostCommand {
    qlink_proto::control::HostCommand {
        action: qlink_proto::control::HostActionKind::Unspecified as i32,
        enabled,
        arg: if enabled { "assist:on" } else { "assist:off" }.to_string(),
    }
}

/// Computes the effective relay-assist toggle state shown in Viewer UI, staying synced when
/// launched with `--force-relay`.
fn effective_relay_assist_ui(cli_force_relay_active: bool, relay_assist_session: bool) -> bool {
    cli_force_relay_active || relay_assist_session
}

/// Applies a user `ToggleRelayAssist` click to `(cli_force_relay_active, relay_assist_session)`.
/// Returns `true` when a reconnect is required (exiting `--force-relay` back to direct-first).
fn apply_toggle_relay_assist(
    cli_force_relay_active: &mut bool,
    relay_assist_session: &mut bool,
) -> bool {
    if *cli_force_relay_active {
        *cli_force_relay_active = false;
        *relay_assist_session = false;
        true
    } else {
        *relay_assist_session = !*relay_assist_session;
        false
    }
}

#[tokio::main]
async fn main() -> Result<()> {
    enable_dpi_awareness();

    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| "qlink_viewer_win=info,qlink_win_codec=info,qlink_core=info,qlink_net=info".into()),
        )
        .init();

    let args = Args::parse();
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
            "viewer",
            "win-viewer",
            dev_channel,
        );
    }

    if let Some(ref spec) = args.allow_overlay_nic {
        std::env::set_var("QLINK_ALLOW_OVERLAY_NICS", spec);
    }

    // Standalone P2P & NAT diagnostic tool (no --target needed!)
    if args.net_diag {
        let report = qlink_net::diag::run_network_diagnostics(args.stun).await?;
        println!("{}", report.format_human());
        return Ok(());
    }

    // Standalone local LAN Wake-on-LAN (no --target needed!)
    if args.target.is_none() {
        if let Some(ref wol_arg) = args.wol {
            let (mac, bcast) = match wol_arg.split_once('@') {
                Some((m, a)) => (m, Some(a.parse::<SocketAddr>()?)),
                None => (wol_arg.as_str(), None),
            };
            qlink_advanced::wol::send_magic_packet(mac, bcast)?;
            println!("Wake-on-LAN Magic Packet sent to {wol_arg}");
            return Ok(());
        }
        anyhow::bail!("--target <DEVICE_ID> is required (unless using standalone --wol <MAC> or --net-diag)");
    }
    let target = args.target.clone().unwrap();

    let id_path = args.identity.unwrap_or_else(default_identity_path);
    let identity = DeviceIdentity::load_or_create(&id_path)?;

    let is_one_shot_cli = args.lock_host
        || args.wol.is_some()
        || args.send_popup.is_some()
        || args.ls.is_some()
        || args.download.is_some()
        || args.upload.is_some()
        || args.shell.is_some()
        || args.file_ipc;

    let (input_tx, mut input_rx) = mpsc::channel::<InputEvent>(256);
    let fast_mouse = std::sync::Arc::new(window::FastMouseCoalescer::default());
    let (fast_rel_tx, mut fast_rel_rx) = mpsc::channel::<(i32, i32)>(256);
    let (fast_wheel_tx, mut fast_wheel_rx) = mpsc::channel::<(i16, i16)>(128);
    let (closed_tx, mut closed_rx) = oneshot::channel::<()>();
    let (shortcut_tx, mut shortcut_rx) = mpsc::channel::<window::ViewerShortcutAction>(32);
    let (annotation_tx, mut annotation_rx) = mpsc::channel::<qlink_proto::control::AnnotationEvent>(64);
    let active_latency_slot: std::sync::Arc<
        std::sync::Mutex<Option<std::sync::Arc<std::sync::Mutex<qlink_media::telemetry::SegmentedLatencyTracker>>>>,
    > = std::sync::Arc::new(std::sync::Mutex::new(None));

    let keymap_cfg: window::ViewerKeymapConfig = args
        .keymap_json
        .as_deref()
        .and_then(|s| serde_json::from_str(s).ok())
        .unwrap_or_default();

    // Create ONE multithread-protected D3D11 device shared by DXVA H.264 Decoder and Direct2D 1.1
    // DXGI SwapChain renderer -> true VRAM-to-VRAM zero-copy rendering for 2K/4K @ 144 FPS!
    #[cfg(windows)]
    let shared_d3d11 = if !args.headless && !is_one_shot_cli {
        match qlink_win_codec::mf_h264::create_shared_video_d3d11_device() {
            Ok(d) => Some(d),
            Err(e) => {
                tracing::warn!(error = %e, "Shared D3D11 device unavailable; falling back to D2D CPU bitmap");
                None
            }
        }
    } else {
        None
    };

    // Spawn the custom frameless dark window IMMEDIATELY so the user sees the Req-2
    // pure-black connecting animation ("优化连接路径" + "退出远控") while QUIC/P2P connects!
    #[cfg(windows)]
    let gui = if !args.headless && !is_one_shot_cli {
        Some(window::spawn_viewer_window(
            format!("Qlink — {}", target),
            "正在连接服务器...".to_string(),
            args.view_only,
            input_tx.clone(),
            fast_mouse.clone(),
            fast_rel_tx.clone(),
            fast_wheel_tx.clone(),
            shortcut_tx.clone(),
            annotation_tx.clone(),
            keymap_cfg,
            shared_d3d11.clone(),
            None,
            closed_tx,
        ))
    } else {
        drop(closed_tx);
        None
    };

    // Dedicated background thread for Windows clipboard polling so Win32 OpenClipboard
    // contention (e.g. Office / WeChat / Chrome holding clipboard) NEVER stalls the Tokio
    // video/input event loop or causes QUIC keepalive timeouts!
    let clipboard_direction = if args.no_clipboard {
        qlink_tools::clipboard::ClipboardDirection::Disabled
    } else {
        qlink_tools::clipboard::ClipboardDirection::from_str_lossy(&args.clipboard_dir)
    };
    let clipboard_block_sensitive = args.block_sensitive_clipboard;
    let clipboard_enabled_flag = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(
        !args.no_clipboard && clipboard_direction != qlink_tools::clipboard::ClipboardDirection::Disabled,
    ));
    let view_only_flag = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(args.view_only));
    let (local_clip_tx, mut local_clip_rx) = mpsc::channel::<qlink_proto::control::ClipboardSync>(8);
    let (remote_clip_tx, remote_clip_rx) = std::sync::mpsc::channel::<qlink_proto::control::ClipboardSync>();
    if !is_one_shot_cli && !args.headless {
        let clip_dev_id = identity.device_id.clone();
        let clip_en = clipboard_enabled_flag.clone();
        let clip_vo = view_only_flag.clone();
        std::thread::Builder::new()
            .name("qlink-clipboard".into())
            .spawn(move || {
                let mut tracker = qlink_tools::clipboard::ClipboardTracker::new(&clip_dev_id);
                tracker.set_direction(clipboard_direction);
                loop {
                    while let Ok(remote) = remote_clip_rx.try_recv() {
                        if clip_en.load(std::sync::atomic::Ordering::Relaxed) {
                            if clipboard_block_sensitive
                                && qlink_tools::clipboard::contains_sensitive_hint(&remote.text)
                            {
                                tracing::warn!("Blocked incoming sensitive clipboard payload on Viewer");
                                continue;
                            }
                            let _ = tracker.apply_remote(&remote);
                        }
                    }
                    if clip_en.load(std::sync::atomic::Ordering::Relaxed)
                        && !clip_vo.load(std::sync::atomic::Ordering::Relaxed)
                    {
                        if let Some(clip) = tracker.poll_local_change() {
                            if clipboard_block_sensitive
                                && qlink_tools::clipboard::contains_sensitive_hint(&clip.text)
                            {
                                tracing::warn!("Blocked outgoing sensitive clipboard payload on Viewer");
                            } else {
                                let _ = local_clip_tx.try_send(clip);
                            }
                        }
                    }
                    std::thread::sleep(Duration::from_millis(280));
                }
            })
            .ok();
    } else {
        drop(remote_clip_rx);
    }

    // Shared A/V sync clock (audio_pts_us, audio_wall_us) so video presentation stays within ±45ms of audio.
    let av_audio_clock = std::sync::Arc::new(std::sync::Mutex::new(None::<decode_session::AudioClockReceipt>));
    let av_clock_origin = std::sync::Arc::new(qlink_media::av_sync::SessionClock::new());
    let is_lan_route_live = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));

    // Session-scoped "中转优化辅助" toggle: defaults OFF (silent fast warm-start still runs on
    // hard NAT and exits Aliyun immediately upon P2P promotion; toggling ON enables persistent 0x06 BGP Assist).
    let mut relay_assist_session = false;
    let mut cli_force_relay_active = args.force_relay;
    let mut reconnect_attempts: u32 = 0;

    // Persistent GUI preferences across auto-reconnects / relay-assist switches
    let local_audio_muted = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(args.no_audio));
    let local_mic_enabled = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(args.mic));
    let mut clipboard_enabled = !args.no_clipboard;
    let mut live_view_only = args.view_only;
    let mut current_lease_epoch: u64 = 0;
    let mut show_net_hud = ui_config::load_viewer_ui_config().desktop_net_hud;
    let mut host_display_count = 1u32;
    let mut host_active_display = 0u32;
    let mut host_privacy_active = args.privacy_screen;
    let mut host_privacy_wallpaper =
        qlink_advanced::privacy_wallpapers::normalize_wallpaper_id(&args.privacy_wallpaper)
            .to_string();
    let mut host_muted_active = args.mute_host;
    let mut lock_on_disconnect = false;
    let (mut auto_unlock_enabled, mut auto_unlock_configured, _) = if !is_one_shot_cli {
        load_device_unlock(&target)
    } else {
        (false, false, None)
    };
    #[cfg(windows)]
    if let Some(ref w) = gui {
        w.update_unlock_state(false, auto_unlock_enabled, auto_unlock_configured);
    }
    let saved_device_quality = if !is_one_shot_cli {
        load_device_quality(&target)
    } else {
        None
    };
    let init_fps = saved_device_quality
        .as_ref()
        .map(|s| qlink_proto::quality::normalize_target_fps(s.target_fps_sel))
        .unwrap_or_else(|| qlink_proto::quality::normalize_target_fps(args.fps));
    let mut custom_bitrate_kbps = saved_device_quality
        .as_ref()
        .filter(|s| s.custom_bitrate_kbps >= 1000)
        .map(|s| s.custom_bitrate_kbps.clamp(1000, qlink_proto::quality::MAX_BITRATE_KBPS))
        .unwrap_or_else(|| args.bitrate_kbps.clamp(1000, qlink_proto::quality::MAX_BITRATE_KBPS));
    let init_bitrate = custom_bitrate_kbps;
    let init_auto = !args.no_auto_quality;
    let mut quality_idx = saved_device_quality
        .as_ref()
        .map(|s| s.quality_idx.min(5))
        .unwrap_or_else(|| {
            if init_auto {
                0u8
            } else if init_bitrate <= 8_000 {
                1u8
            } else if init_bitrate <= 18_000 {
                2u8
            } else if init_bitrate <= 30_000 {
                3u8
            } else if init_bitrate <= 48_000 {
                4u8
            } else {
                5u8
            }
        });
    let cli_intent_mode = parse_cli_quality_intent(&args.quality_intent);
    let mut target_fps_sel = init_fps;
    #[cfg(windows)]
    if target_fps_sel > 60 {
        if let Some(ref w) = gui {
            w.set_vsync(false);
        }
    }
    let mut true_color_444 = false;
    let mut scale_pct_sel: u32 = if quality_idx == 1 { 75 } else { 100 };

    #[cfg(feature = "dev-telemetry")]
    let (autotest_trig_tx, autotest_trig_rx_inner) = tokio::sync::mpsc::channel::<bool>(8);
    #[cfg(feature = "dev-telemetry")]
    let mut autotest_trig_rx_opt = Some(autotest_trig_rx_inner);
    #[cfg(not(feature = "dev-telemetry"))]
    let mut autotest_trig_rx_opt: Option<tokio::sync::mpsc::Receiver<bool>> = None;
    // Optional parent IPC stdin reader (receives compact nudge capsule prompts & Dev PC autotest triggers).
    // IMPORTANT: MUST use a plain OS thread (NOT `tokio::io::stdin()` / `spawn_blocking`!), because
    // `tokio::io::stdin()` blocks inside Win32 `ReadFile` forever and prevents `#[tokio::main]` from
    // exiting while the parent keeps `child.stdin` open, creating a zombie viewer & stuck "被控中"!
    #[cfg(windows)]
    if args.ipc_stdin {
        let gui_ipc = gui.clone();
        #[cfg(feature = "dev-telemetry")]
        let at_tx_ipc = autotest_trig_tx.clone();
        let _ = std::thread::Builder::new()
            .name("qlink-ipc-stdin".into())
            .spawn(move || {
                use std::io::BufRead;
                let stdin = std::io::stdin();
                let mut reader = std::io::BufReader::new(stdin.lock());
                let mut line = String::new();
                while reader.read_line(&mut line).map(|n| n > 0).unwrap_or(false) {
                    let trimmed = line.trim();
                    if !trimmed.is_empty() {
                        if let Ok(val) = serde_json::from_str::<serde_json::Value>(trimmed) {
                            match val.get("type").and_then(|v| v.as_str()) {
                                Some("nudge") => {
                                    if let Some(ref g) = gui_ipc {
                                        let from = val
                                            .get("from_name")
                                            .and_then(|v| v.as_str())
                                            .unwrap_or("另一台设备");
                                        g.show_nudge_pill(format!("{from} 想控制此设备"));
                                    }
                                }
                                #[cfg(feature = "dev-telemetry")]
                                Some("start_autotest") => {
                                    let _ = at_tx_ipc.try_send(true);
                                }
                                #[cfg(feature = "dev-telemetry")]
                                Some("cancel_autotest") => {
                                    let _ = at_tx_ipc.try_send(false);
                                }
                                _ => {}
                            }
                        }
                    }
                    line.clear();
                }
            });
    }

    // Phase 4: Local Windows XInput controller polling (125Hz) & rumble feedback
    let (rumble_tx, rumble_rx) = std::sync::mpsc::channel::<qlink_proto::control::GamepadRumble>();
    if args.gamepad && !args.view_only {
        let pad_input_tx = input_tx.clone();
        std::thread::spawn(move || {
            let mut xinput = qlink_advanced::gamepad::XInputControllerHost::open();
            loop {
                while let Ok(r) = rumble_rx.try_recv() {
                    xinput.set_rumble(&r);
                }
                for st in xinput.poll_changes() {
                    let _ = pad_input_tx.try_send(InputEvent {
                        event: Some(qlink_proto::control::InputKind::Gamepad(st)),
                    });
                }
                std::thread::sleep(Duration::from_millis(8));
            }
        });
    } else {
        drop(rumble_rx);
    }

    // Phase 4: Bidirectional remote microphone capture (Viewer -> Host `MEDIA_MIC_ADPCM 0x22`)
    // Node B4: Isolated pure-Rust PBFDAF AEC3 + Wait-Free SPSC worker (live kill-switch `QLINK_AUDIO_AEC=legacy_nlms`).
    let mut audio_dsp: Option<qlink_media::audio_dsp::IsolatedAudioDspWorker> =
        if !args.no_audio && !args.headless && !is_one_shot_cli {
            Some(qlink_media::audio_dsp::IsolatedAudioDspWorker::spawn(Box::new(
                qlink_media::audio_dsp::AdaptiveAec3Backend::new(true, true),
            )))
        } else {
            None
        };
    let mut audio_dsp_render: Option<qlink_media::audio_dsp::SpscRenderRefProducer> =
        audio_dsp.as_mut().and_then(|d| d.take_render_ref_producer());
    let (mic_tx, mut mic_rx) = mpsc::channel::<(u32, u32, Vec<u8>)>(8);
    if !is_one_shot_cli && !args.headless {
        let mic_flag = local_mic_enabled.clone();
        let vo_flag = view_only_flag.clone();
        let dsp_for_mic = audio_dsp;
        #[cfg(windows)]
        let gui_for_mic = gui.clone();
        std::thread::spawn(move || {
            #[cfg(windows)]
            {
                let _mmcss_guard = qlink_win_codec::timer::MmcssGuard::enter("Pro Audio");
                use qlink_win_codec::audio::{
                    StereoAdpcmEncoder, WasapiMicCapture, AUDIO_FRAME_SAMPLES,
                };
                let mut cap: Option<WasapiMicCapture> = None;
                let mut pcm_buf: Vec<i16> = Vec::with_capacity(AUDIO_FRAME_SAMPLES * 4);
                let mut mic_adpcm = StereoAdpcmEncoder::new();
                let frame_samples = AUDIO_FRAME_SAMPLES * 2;
                let mut seq = 1u32;
                let mut ts_48k = 0u32;
                let mut last_mic_settings_open: Option<Instant> = None;
                let mut reopen_retries_left: u8 = 0;
                loop {
                    if !mic_flag.load(std::sync::atomic::Ordering::Relaxed)
                        || vo_flag.load(std::sync::atomic::Ordering::Relaxed)
                    {
                        cap = None;
                        reopen_retries_left = 0;
                        pcm_buf.clear();
                        mic_adpcm.reset();
                        if let Some(ref d) = dsp_for_mic {
                            d.reset();
                        }
                        std::thread::sleep(Duration::from_millis(60));
                        continue;
                    }
                    if cap.is_none() {
                        match WasapiMicCapture::open() {
                            Ok(c) => {
                                cap = Some(c);
                                reopen_retries_left = 0;
                            }
                            Err(e) => {
                                let err_text = format!("{e:#}");
                                let is_denied = err_text.contains("0x80070005")
                                    || err_text.contains("80070005")
                                    || err_text.to_ascii_lowercase().contains("access is denied")
                                    || err_text.contains("拒绝访问");
                                if !is_denied && reopen_retries_left > 0 {
                                    reopen_retries_left -= 1;
                                    tracing::warn!(
                                        error = %err_text,
                                        retries_left = reopen_retries_left,
                                        "WASAPI microphone auto-reopen failed transiently; retrying"
                                    );
                                    std::thread::sleep(Duration::from_millis(250));
                                    continue;
                                }
                                tracing::warn!(error = %err_text, is_denied, "Local microphone unavailable (WASAPI)");
                                mic_flag.store(false, std::sync::atomic::Ordering::Relaxed);
                                if let Some(ref g) = gui_for_mic {
                                    g.set_mic_active(false);
                                    if is_denied {
                                        g.show_nudge_pill(
                                            "麦克风权限被系统阻止，正在打开 Windows 隐私设置（请允许桌面应用访问麦克风）".to_string(),
                                        );
                                        if last_mic_settings_open
                                            .is_none_or(|t| t.elapsed() >= Duration::from_secs(10))
                                        {
                                            last_mic_settings_open = Some(Instant::now());
                                            let _ = std::thread::Builder::new()
                                                .name("mic-privacy-settings".into())
                                                .spawn(|| {
                                                    use windows::core::w;
                                                    use windows::Win32::System::Com::{
                                                        CoInitializeEx, CoUninitialize,
                                                        COINIT_APARTMENTTHREADED,
                                                    };
                                                    use windows::Win32::UI::Shell::ShellExecuteW;
                                                    use windows::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;
                                                    unsafe {
                                                        let hr = CoInitializeEx(
                                                            None,
                                                            COINIT_APARTMENTTHREADED,
                                                        );
                                                        let _ = ShellExecuteW(
                                                            None,
                                                            w!("open"),
                                                            w!("ms-settings:privacy-microphone"),
                                                            None,
                                                            None,
                                                            SW_SHOWNORMAL,
                                                        );
                                                        if hr.is_ok() {
                                                            CoUninitialize();
                                                        }
                                                    }
                                                });
                                        }
                                    } else {
                                        g.show_nudge_pill("未检测到可用麦克风设备，无法开启语音".to_string());
                                    }
                                }
                                std::thread::sleep(Duration::from_millis(200));
                                continue;
                            }
                        }
                    }
                    let mut mic_invalidated = false;
                    if let Some(ref c) = cap {
                        if let Err(e) = c.drain_samples(&mut pcm_buf) {
                            tracing::warn!(
                                error = %format!("{e:#}"),
                                "WASAPI microphone capture invalidated/failed; dropping device and scheduling auto-reopen"
                            );
                            mic_invalidated = true;
                        } else {
                            while pcm_buf.len() >= frame_samples {
                                let mut frame: Vec<i16> = pcm_buf.drain(..frame_samples).collect();
                                if let Some(ref d) = dsp_for_mic {
                                    // 10ms (480-sample mono) PBFDAF AEC3 via Wait-Free SPSC fixed-frame ring (0 heap alloc).
                                    let chunk_pairs = qlink_media::audio_dsp::DSP_FRAME_SAMPLES_48K;
                                    let mut clean_stereo = Vec::with_capacity(frame.len());
                                    let mut failed = false;
                                    for slice in frame.chunks_exact(chunk_pairs * 2) {
                                        let mut mono_frame = qlink_media::audio_dsp::DspAudioFrame::new();
                                        for (i, lr) in slice.chunks_exact(2).enumerate() {
                                            mono_frame.samples[i] =
                                                ((i32::from(lr[0]) + i32::from(lr[1])) / 2) as i16;
                                        }
                                        mono_frame.len = chunk_pairs as u16;
                                        if let Some(out_frame) = d
                                            .process_mic_frame_sync(mono_frame, Duration::from_millis(8))
                                        {
                                            for &s in out_frame.as_slice() {
                                                clean_stereo.push(s);
                                                clean_stereo.push(s);
                                            }
                                            continue;
                                        }
                                        failed = true;
                                        break;
                                    }
                                    if !failed && clean_stereo.len() == frame.len() {
                                        frame = clean_stereo;
                                    }
                                }
                                let encoded = mic_adpcm.encode_packet(&frame);
                                let _ = mic_tx.try_send((seq, ts_48k, encoded));
                                seq = seq.wrapping_add(1);
                                ts_48k = ts_48k.wrapping_add(AUDIO_FRAME_SAMPLES as u32);
                            }
                        }
                    }
                    if mic_invalidated {
                        cap = None;
                        pcm_buf.clear();
                        mic_adpcm.reset();
                        if let Some(ref d) = dsp_for_mic {
                            d.reset();
                        }
                        reopen_retries_left = 4;
                        std::thread::sleep(Duration::from_millis(250));
                        continue;
                    }
                    std::thread::sleep(Duration::from_millis(5));
                }
            }
            #[cfg(not(windows))]
            let _ = (mic_tx, mic_flag, vo_flag, dsp_for_mic);
        });
    } else {
        drop(mic_tx);
    }

    drop(input_tx);
    drop(fast_rel_tx);
    drop(fast_wheel_tx);
    drop(shortcut_tx);

    // Dedicated OS thread for GPU DXVA Media Foundation decoding with 8-slot keyframe-priority queue
    let decode_enabled = !is_one_shot_cli && !args.headless;
    let (dec_in_tx, mut dec_in_rx) = qlink_media::pipeline::frame_queue::<(u64, ReconstructedFrame)>(decode_session::RECEIVE_BURST);
    let (idr_req_tx, mut idr_req_rx) = mpsc::channel::<(u64, u32)>(8);
    let (hud_res_tx, mut hud_res_rx) = mpsc::channel::<(u64, (u32, u32))>(8);
    let dec_ms_tenths = std::sync::Arc::new(std::sync::atomic::AtomicU32::new(0));
    let dec_ms_tenths_for_dec = dec_ms_tenths.clone();
    let decoded_frames_counter = std::sync::Arc::new(std::sync::atomic::AtomicU64::new(0));
    let decoded_frames_for_dec = decoded_frames_counter.clone();
    let decode_epoch = std::sync::Arc::new(std::sync::atomic::AtomicU64::new(0));
    let live_epoch_for_dec = decode_epoch.clone();
    let latency_slot_for_dec = active_latency_slot.clone();
    let av_audio_clock_for_dec = av_audio_clock.clone();
    let muted_for_phase = local_audio_muted.clone();
    let av_clock_for_dec = av_clock_origin.clone();
    let is_lan_for_dec = is_lan_route_live.clone();
    #[cfg(windows)]
    let gui_for_dec = gui.clone();
    #[cfg(windows)]
    let shared_d3d11_for_dec = shared_d3d11.clone();
    if decode_enabled {
        std::thread::spawn(move || {
            #[cfg(windows)]
            qlink_win_codec::timer::boost_media_thread_priority();
            #[cfg(windows)]
            let mut decoder: Option<Box<dyn qlink_win_codec::codec::VideoDecoder>> =
                match qlink_win_codec::codec::open_video_decoder_for_codec(
                    qlink_win_codec::codec::VideoCodecKind::H264,
                    shared_d3d11_for_dec.as_ref(),
                ) {
                    Ok(d) => Some(d),
                    Err(e) => {
                        tracing::error!(error = %e, "Failed to initialize default H.264 decoder");
                        None
                    }
                };
            let mut scheduler = BatchDecodeScheduler::<ReconstructedFrame>::default();
            let mut waiting_keyframe = true;
            let mut last_kf_idr_req = Instant::now() - Duration::from_secs(2);
            let mut fed_since_output: u32 = 0;
            let mut last_output_at = Instant::now();
            let mut zero_copy_stalls: u32 = 0;
            let mut force_cpu_decode = false;
            let mut last_size = (0u32, 0u32);
            let mut video_clock = decode_session::Unwrap32::default();
            let mut use_video_microseconds: Option<bool> = None;
            let mut consecutive_av_drops: u32 = 0;
            #[cfg(windows)]
            let mut recycle_bgra: Option<Vec<u8>> = None;

            let Ok(rt_dec) = tokio::runtime::Builder::new_current_thread().build() else {
                tracing::error!("Failed to build decode wakeup runtime");
                return;
            };
            let mut active_decode_epoch = 0;
            let mut pending_first: Option<(u64, ReconstructedFrame)> = None;
            loop {
                let Some((incoming_epoch, first)) = pending_first.take().or_else(|| rt_dec.block_on(dec_in_rx.recv())) else { break };
                if incoming_epoch != live_epoch_for_dec.load(std::sync::atomic::Ordering::Acquire) {
                    continue;
                }
                if active_decode_epoch != incoming_epoch {
                    active_decode_epoch = incoming_epoch;
                    waiting_keyframe = true;
                    fed_since_output = 0;
                    last_output_at = Instant::now();
                    scheduler.clear();
                    video_clock = decode_session::Unwrap32::default();
                    use_video_microseconds = None;
                    last_size = (0, 0);
                    zero_copy_stalls = 0;
                    consecutive_av_drops = 0;
                    #[cfg(windows)]
                    if let Some(dec) = decoder.as_mut() {
                        dec.flush();
                    }
                }
                let mut overflowed = false;
                let mut push_checked = |unit: ReconstructedFrame| {
                    let is_kf = unit.keyframe;
                    // Keep the contiguous dependent frames AFTER a queued recovery IDR.
                    if !decode_session::can_buffer(waiting_keyframe, scheduler.front_is_keyframe(), is_kf) {
                        if last_kf_idr_req.elapsed() >= Duration::from_millis(350) {
                            last_kf_idr_req = Instant::now();
                            let _ = idr_req_tx.try_send((active_decode_epoch, unit.frame_id));
                        }
                        return;
                    }
                    if scheduler.push_unit(unit, is_kf) {
                        overflowed = true;
                    }
                };
                push_checked(first);
                for _ in 1..decode_session::RECEIVE_BURST {
                    let Ok((epoch, more)) = dec_in_rx.try_recv() else { break };
                    match decode_session::classify(epoch, active_decode_epoch, live_epoch_for_dec.load(std::sync::atomic::Ordering::Acquire)) {
                        decode_session::Ingress::Stale => continue,
                        decode_session::Ingress::Current => push_checked(more),
                        decode_session::Ingress::Next => { pending_first = Some((epoch, more)); break; }
                    }
                }
                if active_decode_epoch != live_epoch_for_dec.load(std::sync::atomic::Ordering::Acquire) {
                    scheduler.clear();
                    continue;
                }
                if overflowed && !scheduler.front_is_keyframe() {
                    waiting_keyframe = true;
                    fed_since_output = 0;
                    scheduler.clear();
                    #[cfg(windows)]
                    if let Some(dec) = decoder.as_mut() {
                        dec.flush();
                    }
                    if last_kf_idr_req.elapsed() >= Duration::from_millis(250) {
                        last_kf_idr_req = Instant::now();
                        let _ = idr_req_tx.try_send((active_decode_epoch, 0));
                    }
                }

                #[cfg(windows)]
                {
                    loop {
                        // A continually refilling input queue must not starve decode/present.
                        for _ in 0..decode_session::RECEIVE_BURST {
                            let Ok((epoch, more)) = dec_in_rx.try_recv() else { break };
                            match decode_session::classify(epoch, active_decode_epoch, live_epoch_for_dec.load(std::sync::atomic::Ordering::Acquire)) {
                                decode_session::Ingress::Stale => continue,
                                decode_session::Ingress::Next => { pending_first = Some((epoch, more)); break; }
                                decode_session::Ingress::Current => {}
                            }
                            if !decode_session::can_buffer(waiting_keyframe, scheduler.front_is_keyframe(), more.keyframe) {
                                if last_kf_idr_req.elapsed() >= Duration::from_millis(350) {
                                    last_kf_idr_req = Instant::now();
                                    let _ = idr_req_tx.try_send((active_decode_epoch, more.frame_id));
                                }
                            } else {
                                let is_kf = more.keyframe;
                                if scheduler.push_unit(more, is_kf) && !scheduler.front_is_keyframe() {
                                    waiting_keyframe = true;
                                    fed_since_output = 0;
                                    scheduler.clear();
                                    if let Some(dec) = decoder.as_mut() {
                                        dec.flush();
                                    }
                                    if last_kf_idr_req.elapsed() >= Duration::from_millis(250) {
                                        last_kf_idr_req = Instant::now();
                                        let _ = idr_req_tx.try_send((active_decode_epoch, 0));
                                    }
                                }
                            }
                        }
                        if active_decode_epoch != live_epoch_for_dec.load(std::sync::atomic::Ordering::Acquire) {
                            scheduler.clear();
                            break;
                        }
                        if scheduler.is_empty() {
                            break;
                        }
                        let newest = scheduler.drain_tick(|unit| {
                        if active_decode_epoch != live_epoch_for_dec.load(std::sync::atomic::Ordering::Acquire) {
                            return None;
                        }
                        let Some(incoming_codec) =
                            qlink_win_codec::codec::VideoCodecKind::from_wire_u8(unit.codec)
                        else {
                            return None;
                        };
                        let need_switch = decoder
                            .as_ref()
                            .is_none_or(|d| d.codec() != incoming_codec);
                        if need_switch {
                            tracing::info!(
                                codec = incoming_codec.label(),
                                "Hot-switching hardware video decoder to match negotiated Host codec"
                            );
                            match qlink_win_codec::codec::open_video_decoder_for_codec(
                                incoming_codec,
                                if force_cpu_decode { None } else { shared_d3d11_for_dec.as_ref() },
                            ) {
                                Ok(new_dec) => {
                                    decoder = Some(new_dec);
                                    waiting_keyframe = true;
                                    fed_since_output = 0;
                                    last_output_at = Instant::now();
                                }
                                Err(e) => {
                                    tracing::error!(
                                        codec = incoming_codec.label(),
                                        error = %e,
                                        "Failed to hot-switch decoder for incoming codec"
                                    );
                                    return None;
                                }
                            }
                        }
                        let dec = decoder.as_mut()?;
                        if waiting_keyframe {
                            if !unit.keyframe {
                                // Actively re-request IDR every 350ms while waiting for a keyframe so
                                // infinite-GOP / Intra-Refresh Hosts NEVER leave Viewer frozen at high FPS!
                                if last_kf_idr_req.elapsed() >= Duration::from_millis(350) {
                                    last_kf_idr_req = Instant::now();
                                    let _ = idr_req_tx.try_send((active_decode_epoch, unit.frame_id));
                                }
                                return None;
                            }
                            waiting_keyframe = false;
                            fed_since_output = 0;
                            last_output_at = Instant::now();
                        }
                        let dec_t0 = Instant::now();
                        let micros = *use_video_microseconds.get_or_insert(unit.protocol_v2 && unit.session_clock_us != 0);
                        let timestamp = if micros { unit.session_clock_us } else { unit.rtp_ts_90k };
                        let candidate_pts_us = video_clock.push(timestamp).map(|ticks| {
                            if micros { ticks } else { ticks.saturating_mul(1_000_000) / 90_000 }
                        }).unwrap_or(0);
                        let frame_flags = unit.flags;
                        let cursor_omitted = (frame_flags & qlink_proto::media::FLAG_CURSOR_OMITTED) != 0;
                        if let Some(ref w) = gui_for_dec {
                            w.set_host_cursor_omitted(cursor_omitted);
                            // Prefer 3-slot NV12 SRV ring when Single-Pass HLSL Presenter is active;
                            // automatically select legacy 3-slot BGRA ring on D2D-only fallback!
                            let prefer_nv12 = w.is_nv12_shader_active() || last_size == (0, 0);
                            dec.set_prefer_nv12_srv(prefer_nv12);
                        }
                        let use_zero_copy = !force_cpu_decode
                            && shared_d3d11_for_dec.is_some()
                            && gui_for_dec.as_ref().is_some_and(|w| w.is_dxgi_zero_copy() || last_size == (0, 0));
                        let decoded_opt = if use_zero_copy {
                            match dec.decode_annex_b_zero_copy(&unit.data, unit.rtp_ts_90k, &mut recycle_bgra) {
                                Ok(pics) => {
                                    let dec_ms = dec_t0.elapsed().as_secs_f32() * 1000.0;
                                    let ms_tenths = (dec_ms * 10.0).round().clamp(1.0, 5000.0) as u32;
                                    let prev = dec_ms_tenths_for_dec.load(std::sync::atomic::Ordering::Relaxed);
                                    let smooth = if prev == 0 { ms_tenths } else { (prev * 3 + ms_tenths) / 4 };
                                    dec_ms_tenths_for_dec.store(smooth, std::sync::atomic::Ordering::Relaxed);
                                    if let Ok(slot) = latency_slot_for_dec.lock() {
                                        if live_epoch_for_dec.load(std::sync::atomic::Ordering::Acquire) == active_decode_epoch {
                                            if let Some(ref lt) = *slot {
                                                if let Ok(mut g) = lt.lock() {
                                                    g.record_decode_ms(dec_ms);
                                                }
                                            }
                                        }
                                    }
                                    pics.into_iter().last().map(|out| match out {
                                        qlink_win_codec::mf_h264::DecodedOutput::Gpu(s) => {
                                            qlink_win_codec::mf_h264::DecodedOutput::Gpu(
                                                s.with_color_info(frame_flags, unit.protocol_v2),
                                            )
                                        }
                                        cpu => cpu,
                                    })
                                }
                                Err(e) => {
                                    tracing::warn!(codec = incoming_codec.label(), error = %e, "Zero-copy decode error; requesting IDR");
                                    waiting_keyframe = true;
                                    dec.flush();
                                    last_kf_idr_req = Instant::now();
                                    let _ = idr_req_tx.try_send((active_decode_epoch, unit.frame_id));
                                    None
                                }
                            }
                        } else {
                            match dec.decode_annex_b_with_recycle(&unit.data, unit.rtp_ts_90k, &mut recycle_bgra) {
                                Ok(pics) => {
                                    let dec_ms = dec_t0.elapsed().as_secs_f32() * 1000.0;
                                    let ms_tenths = (dec_ms * 10.0).round().clamp(1.0, 5000.0) as u32;
                                    let prev = dec_ms_tenths_for_dec.load(std::sync::atomic::Ordering::Relaxed);
                                    let smooth = if prev == 0 { ms_tenths } else { (prev * 3 + ms_tenths) / 4 };
                                    dec_ms_tenths_for_dec.store(smooth, std::sync::atomic::Ordering::Relaxed);
                                    // 软解回退路径同步写入分段延迟遥测，保证 HUD 与分段统计真实准确
                                    if let Ok(slot) = latency_slot_for_dec.lock() {
                                        if live_epoch_for_dec.load(std::sync::atomic::Ordering::Acquire) == active_decode_epoch {
                                            if let Some(ref lt) = *slot {
                                                if let Ok(mut g) = lt.lock() {
                                                    g.record_decode_ms(dec_ms);
                                                }
                                            }
                                        }
                                    }
                                    pics.into_iter().last().map(qlink_win_codec::mf_h264::DecodedOutput::Cpu)
                                }
                                Err(e) => {
                                    tracing::warn!(codec = incoming_codec.label(), error = %e, "Decode error; requesting IDR");
                                    waiting_keyframe = true;
                                    dec.flush();
                                    last_kf_idr_req = Instant::now();
                                    let _ = idr_req_tx.try_send((active_decode_epoch, unit.frame_id));
                                    None
                                }
                            }
                        };

                        if decoded_opt.is_some() {
                            fed_since_output = 0;
                            zero_copy_stalls = 0;
                            last_output_at = Instant::now();
                        } else {
                            fed_since_output = fed_since_output.saturating_add(1);
                            let stalled_elapsed = last_output_at.elapsed();
                            let decoder_stalled = (fed_since_output >= 6
                                && stalled_elapsed >= Duration::from_millis(1200))
                                || (fed_since_output >= 2
                                    && stalled_elapsed >= Duration::from_millis(2200));
                            if decoder_stalled {
                                tracing::warn!(
                                    codec = incoming_codec.label(),
                                    fed_since_output,
                                    elapsed_ms = stalled_elapsed.as_millis() as u64,
                                    use_zero_copy,
                                    "Decoder produced 0 outputs; flushing & requesting fresh IDR"
                                );
                                dec.flush();
                                waiting_keyframe = true;
                                fed_since_output = 0;
                                last_output_at = Instant::now();
                                last_kf_idr_req = Instant::now();
                                let _ = idr_req_tx.try_send((active_decode_epoch, unit.frame_id));
                                if use_zero_copy {
                                    zero_copy_stalls = zero_copy_stalls.saturating_add(1);
                                    if zero_copy_stalls >= 3 {
                                        tracing::warn!(
                                            codec = incoming_codec.label(),
                                            "Zero-copy DXVA decoder stalled repeated times; falling back to CPU decode path"
                                        );
                                        force_cpu_decode = true;
                                        decoder = qlink_win_codec::codec::open_video_decoder_for_codec(
                                            incoming_codec,
                                            None,
                                        )
                                        .ok();
                                    }
                                }
                            }
                        }
                        decode_session::PhaseCandidate::from_decode(decoded_opt, candidate_pts_us)
                    });
                    if active_decode_epoch != live_epoch_for_dec.load(std::sync::atomic::Ordering::Acquire) {
                        scheduler.clear();
                        break;
                    }
                    if let Some(decode_session::PhaseCandidate { picture: out, input_us: candidate_pts_us }) = newest {
                        // A late candidate may yield to a queued one. This heuristic uses
                        // enqueue timing, not speaker/display clocks; it never holds video.
                        let est_audio_us = av_audio_clock_for_dec.lock().ok().and_then(|receipt| {
                            (*receipt).and_then(|sample| decode_session::estimate_audio_us(sample, active_decode_epoch, av_clock_for_dec.now_us()))
                        });
                        if !is_lan_for_dec.load(std::sync::atomic::Ordering::Relaxed)
                            && !muted_for_phase.load(std::sync::atomic::Ordering::Relaxed)
                            && candidate_pts_us > 0
                        {
                            if let Some(est_audio_us) = est_audio_us {
                            match qlink_media::av_sync::evaluate_av_sync(candidate_pts_us, est_audio_us) {
                                qlink_media::av_sync::AvSyncAction::DropLateVideo
                                    if !dec_in_rx.is_empty() && consecutive_av_drops < 2 =>
                                {
                                    consecutive_av_drops += 1;
                                    continue;
                                }
                                _ => {}
                            }
                            }
                        }
                        consecutive_av_drops = 0;
                        if active_decode_epoch != live_epoch_for_dec.load(std::sync::atomic::Ordering::Acquire) {
                            scheduler.clear();
                            break;
                        }
                        let sz = out.dimensions();
                        if sz != last_size {
                            last_size = sz;
                            let _ = hud_res_tx.try_send((active_decode_epoch, last_size));
                        }
                        let accepted = match out {
                            qlink_win_codec::mf_h264::DecodedOutput::Gpu(surf) => {
                                if let Some(ref w) = gui_for_dec {
                                    w.present_gpu_for_epoch(active_decode_epoch, surf)
                                } else { true }
                            }
                            qlink_win_codec::mf_h264::DecodedOutput::Cpu(pic) => {
                                if let Some(ref w) = gui_for_dec {
                                    let (accepted, old_buf) = w.present_recycle_for_epoch(active_decode_epoch, pic.width, pic.height, pic.bgra);
                                    if let Some(old_buf) = old_buf { recycle_bgra = Some(old_buf); }
                                    accepted
                                } else {
                                    recycle_bgra = Some(pic.bgra);
                                    true
                                }
                            }
                        };
                        if accepted && active_decode_epoch == live_epoch_for_dec.load(std::sync::atomic::Ordering::Acquire) {
                            decoded_frames_for_dec.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                        }
                    }
                    if scheduler.is_empty() {
                        break;
                    }
                }
            }
            }
        });
    }

    let mut remote_update = decode_session::RemoteUpdateTracker::default();
    'session_loop: loop {
    #[cfg(windows)]
    let mut video_timing = qlink_win_codec::timer::MediaTimingActivity::default();
    // Bind queued frame and decoder feedback to this transport session.
    let session_decode_epoch = decode_epoch.fetch_add(1, std::sync::atomic::Ordering::AcqRel).wrapping_add(1);
    dec_in_tx.require_idr();
    #[cfg(windows)]
    if let Some(ref w) = gui { w.set_video_epoch(session_decode_epoch); }
    if let Ok(mut receipt) = av_audio_clock.lock() {
        *receipt = None;
    }
    println!("Connecting to {} via {} (relay_assist={}, force_relay={}) ...", target, args.hub_url, relay_assist_session, cli_force_relay_active);
    let is_bulk_cli = args.file_ipc
        || args.ls.is_some()
        || args.download.is_some()
        || args.upload.is_some()
        || args.shell.is_some();
    let connect_fut = ViewerSession::connect_with_policy_ex(
        &identity,
        ViewerConnectOptions {
            hub_ws_url: args.hub_url.clone(),
            stun_addr: args.stun,
            target_device_id: target.clone(),
            force_relay: cli_force_relay_active,
            allow_cf_relay: false,
            p2p_grace: Duration::from_millis(args.p2p_grace_ms),
        },
        relay_assist_session,
        !args.disallow_pure_relay,
        is_bulk_cli,
    );

    let mut session = if !args.headless && !is_one_shot_cli {
        tokio::select! {
            _ = &mut closed_rx => {
                tracing::info!("Viewer window closed during connection");
                return Ok(());
            }
            res = connect_fut => {
                match res {
                    Ok(s) => s,
                    Err(e) => {
                        if reconnect_attempts > 0 && reconnect_attempts < 6 {
                            reconnect_attempts += 1;
                            #[cfg(windows)]
                            if let Some(ref w) = gui {
                                w.set_video_epoch(0);
                                w.clear_frame_for_reconnect(format!("网络切换/波动，正在自动重连 ({reconnect_attempts}/6)..."));
                            }
                            let wait_ms = if reconnect_attempts <= 2 { 450 } else { 900 };
                            tokio::time::sleep(Duration::from_millis(wait_ms)).await;
                            continue 'session_loop;
                        }
                        #[cfg(windows)]
                        if let Some(ref w) = gui {
                            w.set_connection_status(format!("连接失败: {}", e));
                            tokio::time::sleep(Duration::from_secs(2)).await;
                            w.request_close();
                        }
                        return Err(e);
                    }
                }
            }
        }
    } else {
        connect_fut.await?
    };

    is_lan_route_live.store(
        session.current_route_live().is_lan(),
        std::sync::atomic::Ordering::Relaxed,
    );
    let route_label = session.current_route_label();
    let session_latency = session.latency_tracker();
    if let Ok(mut slot) = active_latency_slot.lock() {
        *slot = Some(session_latency.clone());
    }
    #[cfg(windows)]
    if let Some(ref w) = gui {
        w.set_latency_tracker(session_latency.clone());
        w.set_connection_status("正在加载桌面画面...");
        // Auto-disable VSync on direct routes (LAN/P2P) or >60 FPS to avoid 4-16ms VBlank latency
        // and false decode-drop telemetry; users can still manually enable VSync anytime in Quality.
        if !session.current_route_live().is_relay() || target_fps_sel > 60 {
            w.set_vsync(false);
        }
    }
    // Phase 1.1 + 1.2 + 1.4 + 3A.2 + 3B: Advertise v2.2 capabilities, probed HW codecs (AV1 -> HEVC -> H.264),
    // and strictly verified DXVA HEVC 4:4:4 hardware decode gate (R13) in `Hello`!
    #[cfg(windows)]
    let (advertised_codecs, hevc_444_hw_decode): (Vec<i32>, bool) = (
        qlink_win_codec::codec::probe_supported_hw_decoders()
            .into_iter()
            .map(|c| c.to_wire_u8() as i32)
            .collect(),
        qlink_win_codec::codec::probe_hevc_444_hw_decode(shared_d3d11.as_ref()),
    );
    #[cfg(not(windows))]
    let (advertised_codecs, hevc_444_hw_decode): (Vec<i32>, bool) =
        (vec![VideoCodec::H264 as i32], false);
    let sender_display_name = std::env::var("COMPUTERNAME")
        .ok()
        .filter(|s| !s.trim().is_empty())
        .unwrap_or_else(|| identity.device_id.clone());
    let _ = session
        .send_control(ControlPayload::Hello(qlink_proto::control::Hello {
            client_version: "2.3.2".into(),
            platform: "windows".into(),
            codecs: advertised_codecs,
            supports_444: hevc_444_hw_decode,
            max_fps: 240,
            max_width: 3840,
            max_height: 2160,
            protocol_version: 2,
            supports_hw_cursor_passthrough: true,
            supports_nv12_srv_shader: true,
            supports_fast_input_v2: true,
            hevc_444_decode: hevc_444_hw_decode,
            requested_role: if live_view_only || args.file_ipc {
                qlink_proto::control::SessionRole::Viewer as i32
            } else {
                qlink_proto::control::SessionRole::Controller as i32
            },
            sender_name: sender_display_name,
            // shortcut: mousiki v0.2.1 pure-Rust Opus has 8.3 dB metallic speech distortion;
            // use 36.3 dB stateful Stereo ADPCM over +8 STREAM_AUDIO_V2 until official C libopus is bundled.
            supports_opus_audio: false,
            capabilities: Some(qlink_proto::control::NegotiatedCapabilities {
                protocol_ver: qlink_proto::capability::UNIFIED_CAP_PROTOCOL_VER,
                supports_final_frame_ack: false,
                bulk: Some(qlink_proto::control::BulkCapabilities::default()),
                requested_preset: if args.file_ipc {
                    qlink_proto::control::CapabilityPreset::FileOnly as i32
                } else if live_view_only {
                    qlink_proto::control::CapabilityPreset::ViewOnly as i32
                } else {
                    qlink_proto::control::CapabilityPreset::Full as i32
                },
                granted_caps_mask: 0,
                grant_epoch: 0,
                hw_low_latency_decode: true,
            }),
            force_takeover: args.force_takeover && reconnect_attempts == 0,
            cellular_network: false,
            supports_sliding_rlnc_v1: !qlink_proto::media::is_rlnc_disabled(),
        }))
        .await;
    println!("============================================================");
    println!("  CONNECTED TO  : {}", target);
    println!("  ROUTE         : {}", route_label);
    println!("  PEER ADDR     : {}", session.path.peer_addr);
    println!("  QUIC RTT      : {:.2} ms", session.conn.rtt().as_secs_f64() * 1000.0);
    println!("============================================================");

    // For one-shot CLI subcommands that don't enter the event loop, wait for the Host's first
    // control message: `AuthChallenge` (code-gated assist) or the initial `HostStatus`
    // (same-account). Tool streams are only served after it, so a short guess causes hangs.
    // Interactive GUI sessions handle AuthChallenge asynchronously in the main select! loop.
    if is_one_shot_cli {
        let first = tokio::time::timeout(Duration::from_secs(8), session.recv_control())
            .await
            .map_err(|_| anyhow::anyhow!("等待被控端响应超时"))?
            .ok_or_else(|| anyhow::anyhow!("被控端已断开连接"))?;
        match first.payload {
            Some(ControlPayload::AuthChallenge(challenge)) => {
                let Some(code) = args.assist_code.as_deref().filter(|c| !c.trim().is_empty()) else {
                    anyhow::bail!("对方需要远程协助验证码");
                };
                let resp = qlink_advanced::assist_auth::answer_challenge(&challenge, code);
                session.send_control(ControlPayload::AuthResponse(resp)).await?;
                let reply = tokio::time::timeout(Duration::from_secs(8), session.recv_control())
                    .await
                    .map_err(|_| anyhow::anyhow!("验证码校验超时"))?
                    .ok_or_else(|| anyhow::anyhow!("被控端已断开连接"))?;
                if let Some(ControlPayload::HostStatus(st)) = reply.payload {
                    if !st.auth_accepted {
                        anyhow::bail!("Host rejected assistance code: {}", st.auth_message);
                    }
                    println!("  ASSIST AUTH   : Verified (Salted BLAKE3)");
                }
            }
            Some(ControlPayload::HostStatus(st)) if !st.auth_accepted => {
                anyhow::bail!("被控端拒绝连接: {}", st.auth_message);
            }
            _ => {}
        }
    }

    // One-shot Phase 4 security commands (--lock-host / relayed --wol)
    if args.lock_host {
        session
            .send_control(ControlPayload::HostCommand(qlink_proto::control::HostCommand {
                action: qlink_proto::control::HostActionKind::LockWorkstation as i32,
                enabled: true,
                arg: String::new(),
            }))
            .await?;
        tokio::time::sleep(Duration::from_millis(200)).await;
        println!("Sent LockWorkStation command to {target}");
        session.close();
        return Ok(());
    }
    if let Some(ref wol_arg) = args.wol {
        session
            .send_control(ControlPayload::HostCommand(qlink_proto::control::HostCommand {
                action: qlink_proto::control::HostActionKind::SendWol as i32,
                enabled: true,
                arg: wol_arg.clone(),
            }))
            .await?;
        tokio::time::sleep(Duration::from_millis(200)).await;
        println!("Relayed Wake-on-LAN ({wol_arg}) through Host {target}");
        session.close();
        return Ok(());
    }
    if let Some(ref popup_text) = args.send_popup {
        let sender_name = std::env::var("COMPUTERNAME")
            .ok()
            .filter(|s| !s.trim().is_empty())
            .unwrap_or_else(|| identity.device_id.clone());
        let msg_id = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_millis() as u64;
        session
            .send_control(ControlPayload::Popup(qlink_proto::control::MessagePopup {
                message_id: msg_id,
                sender_id: identity.device_id.clone(),
                sender_name,
                text: popup_text.clone(),
                display_index: 0,
                sent_unix_ms: msg_id,
            }))
            .await?;
        let ack_deadline = Instant::now() + Duration::from_secs(3);
        while Instant::now() < ack_deadline {
            if let Ok(Some(msg)) =
                tokio::time::timeout(Duration::from_millis(300), session.recv_control()).await
            {
                if let Some(ControlPayload::PopupAck(ack)) = msg.payload {
                    if ack.message_id == msg_id {
                        println!(
                            "PopupAck: displayed={} deferred_privacy={} reason={}",
                            ack.displayed, ack.deferred_privacy, ack.reason
                        );
                        break;
                    }
                }
            }
        }
        session.close();
        return Ok(());
    }
    if args.privacy_screen {
        let _ = session
            .send_control(ControlPayload::HostCommand(qlink_proto::control::HostCommand {
                action: qlink_proto::control::HostActionKind::SetPrivacyScreen as i32,
                enabled: true,
                arg: String::new(),
            }))
            .await;
    }
    if args.mute_host {
        let _ = session
            .send_control(ControlPayload::HostCommand(qlink_proto::control::HostCommand {
                action: qlink_proto::control::HostActionKind::SetHostMute as i32,
                enabled: true,
                arg: String::new(),
            }))
            .await;
    }

    // Persistent file-transfer IPC worker (Desktop App): keep this ONE authenticated QUIC
    // session alive and serve `ls` / `download` / `upload` requests from stdin until EOF.
    if args.file_ipc {
        run_file_ipc_server(&session).await?;
        session.close();
        return Ok(());
    }

    // One-shot Phase 3 CLI efficiency modes (--ls / --download / --upload / --shell)
    if let Some(ref remote_dir) = args.ls {
        let entries = tokio::time::timeout(
            Duration::from_secs(20),
            qlink_tools::file_transfer::list_remote_dir(&session.conn, remote_dir),
        )
        .await
        .map_err(|_| anyhow::anyhow!("读取远程目录超时，请重试"))??;
        for e in entries {
            let kind = if e.is_dir { "<DIR>" } else { "     " };
            println!("{kind}  {:>12}  {}", e.size, e.name);
        }
        session.close();
        return Ok(());
    }
    if let Some(ref remote_path) = args.download {
        let local_path = args
            .local
            .as_deref()
            .ok_or_else(|| anyhow::anyhow!("--download requires --local <PATH>"))?;
        let report = qlink_tools::file_transfer::download_file_resumable(
            &session.conn,
            remote_path,
            local_path,
            0,
            |done, total| {
                let pct = if total > 0 { done as f64 * 100.0 / total as f64 } else { 100.0 };
                eprint!("\rDownloading {done}/{total} bytes ({pct:.1}%)");
            },
        )
        .await?;
        eprintln!();
        println!(
            "Download complete: {} bytes transferred (resumed from {}), BLAKE3={}",
            report.transferred_bytes, report.resumed_from_offset, report.chunk_blake3_hex
        );
        session.close();
        return Ok(());
    }
    if let Some(ref local_path) = args.upload {
        let remote_path = args
            .remote
            .as_deref()
            .ok_or_else(|| anyhow::anyhow!("--upload requires --remote <PATH>"))?;
        let report = qlink_tools::file_transfer::upload_file_resumable(
            &session.conn,
            local_path,
            remote_path,
            |done, total| {
                let pct = if total > 0 { done as f64 * 100.0 / total as f64 } else { 100.0 };
                eprint!("\rUploading {done}/{total} bytes ({pct:.1}%)");
            },
        )
        .await?;
        eprintln!();
        println!(
            "Upload complete: {} bytes transferred (resumed from {}), BLAKE3={}",
            report.transferred_bytes, report.resumed_from_offset, report.chunk_blake3_hex
        );
        session.close();
        return Ok(());
    }
    if let Some(ref shell_id) = args.shell {
        run_interactive_remote_shell(&session, shell_id).await?;
        session.close();
        return Ok(());
    }

    // Start any requested QUIC Port Forwards (内网穿透) on isolated `qlink-bulk/2` (Cubic)
    // bound via Ed25519 `BindBulk` so bulk TCP tunnels never starve interactive video/input!
    let mut active_forwards = Vec::new();
    let mut _bulk_forward_session: Option<ViewerSession> = None;
    if !args.forwards.is_empty() {
        let fwd_conn = match ViewerSession::connect_bulk_bound(
            &identity,
            ViewerConnectOptions {
                hub_ws_url: args.hub_url.clone(),
                stun_addr: args.stun,
                target_device_id: target.clone(),
                force_relay: cli_force_relay_active,
                allow_cf_relay: false,
                p2p_grace: Duration::from_millis(args.p2p_grace_ms),
            },
            !args.disallow_pure_relay,
            Some(&session.session_id),
        )
        .await
        {
            Ok(bulk_sess) => {
                let c = bulk_sess.conn.clone();
                _bulk_forward_session = Some(bulk_sess);
                c
            }
            Err(e) => {
                tracing::warn!(error = %e, "qlink-bulk/2 port-forward dial failed; falling back to primary connection");
                session.conn.clone()
            }
        };
        for spec in &args.forwards {
            let (bind, rhost, rport) = qlink_tools::port_forward::parse_forward_spec(spec)?;
            let handle =
                qlink_tools::port_forward::start_local_port_forward(fwd_conn.clone(), bind, rhost, rport)
                    .await?;
            println!(
                "  PORT FORWARD  : {} -> {} (via E2EE qlink-bulk/2)",
                handle.local_addr(),
                handle.remote_target()
            );
            active_forwards.push(handle);
        }
    }

    // Dedicated OS thread for WASAPI audio playback (48kHz stereo Opus/ADPCM + M3 ppm drift compensation)
    if !args.no_audio && !args.headless {
        if let Some(mut audio_rx) = session.take_audio_rx() {
            let muted_flag = local_audio_muted.clone();
            let mut dsp_for_play = audio_dsp_render.take();
            let av_clock_pub = av_audio_clock.clone();
            let audio_live_epoch = decode_epoch.clone();
            let av_clk_play = av_clock_origin.clone();
            std::thread::spawn(move || {
                #[cfg(windows)]
                {
                    use qlink_win_codec::audio::WasapiPlayer;
                    let player = match WasapiPlayer::open() {
                        Ok(p) => p,
                        Err(e) => {
                            tracing::warn!(error = %e, "Local audio playback unavailable (WASAPI)");
                            return;
                        }
                    };
                    let _mmcss_guard = qlink_win_codec::timer::MmcssGuard::enter("Pro Audio");
                    // Decode Opus/ADPCM strictly in sequence order after XOR-FEC recovery & jitter
                    // buffering so stateful Opus MDCT state never corrupts on reordered datagrams.
                    let mut audio_rx_dec = qlink_media::audio_jitter::OrderedAudioReceiver::new();
                    let mut drift_resampler = qlink_media::av_sync::DriftAdaptiveResampler::new();
                    let mut resampled_buf = Vec::<i16>::with_capacity(2048);
                    let mut sync_anchor: Option<(u64, u64)> = None;
                    let mut audio_clock = decode_session::Unwrap32::default();
                    let Ok(rt_aud) = tokio::runtime::Builder::new_current_thread()
                        .enable_time()
                        .build()
                    else {
                        return;
                    };
                    rt_aud.block_on(async move {
                        let mut audio_timing = qlink_win_codec::timer::MediaTimingActivity::default();
                        let mut idle_tick = tokio::time::interval(std::time::Duration::from_millis(500));
                        idle_tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
                        let mut drain_tick =
                            tokio::time::interval(std::time::Duration::from_millis(20));
                        drain_tick
                            .set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
                        loop {
                            if audio_live_epoch.load(std::sync::atomic::Ordering::Acquire) != session_decode_epoch { break; }
                            let (playable, enqueue_tick) = tokio::select! {
                                _ = idle_tick.tick(), if audio_timing.is_active() => {
                                    audio_timing.check_quiet();
                                    continue;
                                }
                                maybe = audio_rx.recv() => {
                                    let Some(pkt) = maybe else { break; };
                                    let tick = match pkt.kind {
                                        qlink_proto::media::MEDIA_AUDIO_OPUS | qlink_proto::media::MEDIA_AUDIO_ADPCM => audio_clock.push(pkt.timestamp_48k),
                                        _ => None,
                                    };
                                    let buffered = audio_rx_dec.buffered();
                                    let repairs = (audio_rx_dec.fec_recovered_frames(), audio_rx_dec.plc_frames());
                                    let now = std::time::Instant::now();
                                    let frames = audio_rx_dec.push_packet(
                                        pkt.kind,
                                        pkt.seq,
                                        pkt.timestamp_48k,
                                        &pkt.payload,
                                        now,
                                    );
                                    let changed = repairs != (audio_rx_dec.fec_recovered_frames(), audio_rx_dec.plc_frames());
                                    let stamp = decode_session::attributable_audio_tick(tick, buffered, frames.len(), changed);
                                    (frames, stamp)
                                }
                                _ = drain_tick.tick(), if audio_rx_dec.buffered() > 0 => {
                                    let frames = audio_rx_dec.drain_ready(std::time::Instant::now());
                                    (frames, None)
                                }
                            };
                            if audio_live_epoch.load(std::sync::atomic::Ordering::Acquire) != session_decode_epoch { break; }
                            if muted_flag.load(std::sync::atomic::Ordering::Relaxed) {
                                audio_timing.clear();
                                continue;
                            }
                            // Measure TRUE WASAPI render ring occupancy against the ~45ms target
                            // cushion (instead of `OrderedAudioReceiver::buffer_error_ms()` which
                            // is permanently negative after draining in-order frames and previously
                            // pegged the resampler at -500 ppm!).
                            if !playable.is_empty() {
                                let render_buf_ms = player.buffered_ms();
                                if render_buf_ms > 5.0 {
                                    drift_resampler.update_from_buffer_error_ms(render_buf_ms - 45.0);
                                }
                            }
                            for chunk in playable {
                                if audio_live_epoch.load(std::sync::atomic::Ordering::Acquire) != session_decode_epoch { break; }
                                drift_resampler.process_stereo(&chunk, &mut resampled_buf);
                                let queued = player.write_samples_counted(&resampled_buf).unwrap_or(0);
                                let stamp = decode_session::accepted_audio_tick(enqueue_tick, resampled_buf.len(), queued);
                                if stamp.is_none() {
                                    if let Ok(mut receipt) = av_clock_pub.lock() {
                                        if audio_live_epoch.load(std::sync::atomic::Ordering::Acquire) == session_decode_epoch {
                                            *receipt = None;
                                        }
                                    }
                                }
                                if queued == 0 { continue; }
                                audio_timing.observe();
                                let queued_samples = (queued as usize * 2).min(resampled_buf.len());
                                if let Some(ref mut d) = dsp_for_play {
                                    let aec_n = qlink_media::audio_dsp::DSP_FRAME_SAMPLES_48K;
                                    for slice in resampled_buf[..queued_samples].chunks_exact(aec_n * 2) {
                                        let mut mono_frame = qlink_media::audio_dsp::DspAudioFrame::new();
                                        for (i, lr) in slice.chunks_exact(2).enumerate() {
                                            mono_frame.samples[i] =
                                                ((i32::from(lr[0]) + i32::from(lr[1])) / 2) as i16;
                                        }
                                        mono_frame.len = aec_n as u16;
                                        let _ = d.try_feed_render_ref_frame(mono_frame);
                                    }
                                }
                                let wall_us = av_clk_play.now_us();
                                let Some(ticks) = stamp else { continue };
                                let media_us = qlink_media::av_sync::SessionClock::samples_48k_to_us(ticks);
                                let (wall0, media0) = *sync_anchor.get_or_insert((wall_us, media_us));
                                let rel_audio_us = media_us.saturating_sub(media0);
                                if let Ok(mut receipt) = av_clock_pub.lock() {
                                    if audio_live_epoch.load(std::sync::atomic::Ordering::Acquire) == session_decode_epoch
                                        && !muted_flag.load(std::sync::atomic::Ordering::Relaxed) {
                                        *receipt = Some(decode_session::AudioClockReceipt {
                                            epoch: session_decode_epoch, pts_us: media_us, wall_us,
                                        });
                                    }
                                }
                                if matches!(
                                    qlink_media::av_sync::evaluate_av_sync(
                                        wall_us.saturating_sub(wall0),
                                        rel_audio_us
                                    ),
                                    qlink_media::av_sync::AvSyncAction::ResyncClock
                                ) {
                                    sync_anchor = Some((wall_us, media_us));
                                }
                            }
                        }
                    });
                }
                #[cfg(not(windows))]
                let _ = (&mut audio_rx, muted_flag, dsp_for_play);
            });
        }
    }

    let mut video_rx = session.take_video_rx();
    let mut control_rx = session.take_control_rx();
    let session = std::sync::Arc::new(session);
    let mut startup_prefs_sent = false;
    let session_started = Instant::now();
    let mut last_idr_sent = Instant::now() - Duration::from_secs(2);
    let mut user_closed_window = false;
    let mut switch_relay_requested = false;
    let mut auth_rejected_fatal = false;
    let mut capture_failure: Option<&'static str> = None;
    let mut current_host_version = String::new();
    let mut frames = 0u64;
    let mut dropped_frames = 0u64;
    let mut last_frame_id: Option<u32> = None;
    let mut fec_frames = 0u64;
    let mut bytes = 0u64;
    let mut total_bytes_rx = 0u64;
    let mut last_fps = 0.0_f64;
    let mut last_mbps = 0.0_f64;
    let mut last_rtt = 0.0_f64;
    let mut last_frame_delay = 0.0_f64;
    let mut last_loss_pct = 0.0_f64;
    let mut current_res = (0u32, 0u32);
    let mut host_encoder_name = String::new();
    let mut active_codec_label = "H.264".to_string();
    let mut host_encoder_hw = false;
    let mut last_report = Instant::now();
    let mut hud_tick = tokio::time::interval(Duration::from_millis(500));

    let autotest_running = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    let autotest_running_for_ui = autotest_running.clone();

    // Helper to sync live UI snapshot to the custom floating right sidebar immediately
    let push_ui = |gui_opt: &Option<window::ViewerWindowHandle>,
                   view_only: bool,
                   muted: bool,
                   host_muted: bool,
                   lock_disc: bool,
                   mic_on: bool,
                   clip: bool,
                   privacy: bool,
                   privacy_wp: &str,
                   net_hud: bool,
                   disp_cnt: u32,
                   active_disp: u32,
                   q_idx: u8,
                   t_fps: u32,
                   tc444: bool,
                   scale_pct: u32,
                   relay_assist: bool,
                   fps: f64,
                   mbps: f64,
                   rtt_ms: f64,
                   frame_delay_ms: f64,
                   loss_pct: f64,
                   res: (u32, u32),
                   fec: u64,
                   rx_total: u64,
                   enc_name: &str,
                   enc_hw: bool| {
        #[cfg(windows)]
        if let Some(ref w) = gui_opt {
            let (snap, rates, observed) = session_latency
                .lock()
                .map(|lt| (lt.snapshot(), lt.frame_rates(), lt.has_display_observation()))
                .unwrap_or_default();
            let resolved_frame_delay = resolve_hud_frame_delay_ms(&snap, frame_delay_ms);
            let resolved_fps = resolve_display_fps(false, fps, rates, observed && w.has_active_presenter());
            w.update_ui_state(window::ViewerUiState {
                view_only,
                muted,
                host_muted,
                lock_on_disconnect: lock_disc,
                mic_active: mic_on,
                clipboard_enabled: clip,
                privacy_active: privacy,
                privacy_wallpaper: privacy_wp.to_string(),
                show_net_hud: net_hud,
                display_count: disp_cnt,
                active_display: active_disp,
                quality_idx: q_idx,
                target_fps: t_fps,
                true_color_444: tc444,
                scale_pct,
                relay_assist,
                is_relay_only: session.current_route_live().is_relay(),
                route_label: session.current_route_label(),
                fps: resolved_fps.unwrap_or_default(),
                fps_known: resolved_fps.is_some(),
                mbps,
                rtt_ms,
                frame_delay_ms: resolved_frame_delay,
                loss_pct,
                res_w: res.0,
                res_h: res.1,
                fec_frames: fec,
                bytes_rx_total: rx_total,
                elapsed_secs: session_started.elapsed().as_secs(),
                host_encoder: enc_name.to_string(),
                host_encoder_hw: enc_hw,
                cap_p50_ms: snap.cap_p50_ms,
                cap_p99_ms: snap.cap_p99_ms,
                enc_p50_ms: snap.enc_p50_ms,
                enc_p99_ms: snap.enc_p99_ms,
                net_fec_p50_ms: snap.net_fec_p50_ms,
                net_fec_p99_ms: snap.net_fec_p99_ms,
                dec_p50_ms: snap.dec_p50_ms,
                dec_p99_ms: snap.dec_p99_ms,
                present_p50_ms: snap.present_p50_ms,
                present_p99_ms: snap.present_p99_ms,
                present_jitter_p99_ms: snap.present_jitter_p99_ms,
                hw_cursor_active: w.is_hw_cursor_active(),
                mouse_locked: w.is_mouse_locked(),
                autotest_running: autotest_running_for_ui.load(std::sync::atomic::Ordering::Acquire),
                disallow_pure_relay: args.disallow_pure_relay,
                ..Default::default()
            });
        }
    };

    /// Unified PC-to-PC quality/FPS/scale/chroma control dispatch.
    /// Sends ONE authoritative `QualityIntent` so 4:4:4 bitrate boost and UHD/Original QP tiers
    /// (18M->QP10, 28M->4K/QP8) take effect cleanly without Gaming QP14 clamping or double-message clobber!
    async fn send_viewer_quality(
        sess: &ViewerSession,
        quality_idx: u8,
        target_fps: u32,
        init_bitrate: u32,
        true_color_444: bool,
        scale_pct: u32,
        cli_intent: Option<qlink_proto::control::QualityIntentMode>,
    ) {
        let intent = build_viewer_quality_intent(
            quality_idx,
            target_fps,
            init_bitrate,
            true_color_444,
            scale_pct,
            cli_intent,
        );
        let _ = sess.send_control(ControlPayload::QualityIntent(intent)).await;
    }

    #[allow(clippy::too_many_arguments)]
    async fn sync_live_session_prefs(
        sess: &ViewerSession,
        view_only: bool,
        quality_idx: u8,
        target_fps: u32,
        init_bitrate: u32,
        true_color_444: bool,
        scale_pct: u32,
        cli_intent: Option<qlink_proto::control::QualityIntentMode>,
        privacy_active: bool,
        privacy_wallpaper: &str,
        host_muted: bool,
        lock_on_exit: bool,
        relay_assist: bool,
    ) {
        let _ = sess
            .send_control(ControlPayload::HostCommand(qlink_proto::control::HostCommand {
                action: qlink_proto::control::HostActionKind::SetCursorVisible as i32,
                enabled: view_only,
                arg: String::new(),
            }))
            .await;
        send_viewer_quality(sess, quality_idx, target_fps, init_bitrate, true_color_444, scale_pct, cli_intent).await;
        if privacy_active {
            let _ = sess
                .send_control(ControlPayload::HostCommand(qlink_proto::control::HostCommand {
                    action: qlink_proto::control::HostActionKind::SetPrivacyScreen as i32,
                    enabled: true,
                    arg: privacy_wallpaper.to_string(),
                }))
                .await;
        }
        if host_muted {
            let _ = sess
                .send_control(ControlPayload::HostCommand(qlink_proto::control::HostCommand {
                    action: qlink_proto::control::HostActionKind::SetHostMute as i32,
                    enabled: true,
                    arg: String::new(),
                }))
                .await;
        }
        if lock_on_exit {
            let _ = sess
                .send_control(ControlPayload::HostCommand(qlink_proto::control::HostCommand {
                    action: qlink_proto::control::HostActionKind::SetLockOnExit as i32,
                    enabled: true,
                    arg: String::new(),
                }))
                .await;
        }
        if relay_assist {
            let _ = sess
                .send_control(ControlPayload::HostCommand(build_relay_assist_host_command(true)))
                .await;
        }
    }

    let host_fast_mouse_flag = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    let host_fast_input_v2_flag = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    // Adaptive 0x23 fast-mouse rate cap: 250Hz (4ms) on LAN/low-RTT Direct, 125Hz (8ms) on WAN/Relay.
    // Eliminates 1000Hz gaming-mouse UDP storms without sacrificing desktop precision.
    let mouse_pace_us = std::sync::Arc::new(std::sync::atomic::AtomicU32::new(
        if session.current_route_live().is_lan() { 4_000 } else { 8_000 },
    ));
    let (input_stop_tx, mut input_stop_rx) = tokio::sync::watch::channel(false);
    let outbound_input_handle = {
        let sess_in = session.clone();
        let fast_mouse_in = fast_mouse.clone();
        let view_only_in = view_only_flag.clone();
        let fast_mouse_ok_in = host_fast_mouse_flag.clone();
        let fast_v2_ok_in = host_fast_input_v2_flag.clone();
        let pace_us_in = mouse_pace_us.clone();
        tokio::spawn(async move {
            let mut pending_tail_mouse: Option<(u32, f32, f32)> = None;
            let mut last_reliable_mouse_sent = Instant::now() - Duration::from_secs(1);
            let mut last_fast_mouse_sent = Instant::now() - Duration::from_secs(1);
            let mut fast_mouse_deferred = false;
            let tail_sleep = tokio::time::sleep(Duration::from_secs(86400));
            tokio::pin!(tail_sleep);
            let pace_sleep = tokio::time::sleep(Duration::from_secs(86400));
            tokio::pin!(pace_sleep);

            loop {
                tokio::select! {
                    biased;
                    _ = input_stop_rx.changed() => {
                        if *input_stop_rx.borrow() {
                            break;
                        }
                    }
                    Some(mut ev) = input_rx.recv() => {
                        if view_only_in.load(std::sync::atomic::Ordering::Acquire) {
                            continue;
                        }
                        if let Some(qlink_proto::control::InputKind::MouseAbs(ref mut m)) = ev.event {
                            m.seq = sess_in.next_mouse_seq();
                            pending_tail_mouse = None;
                            fast_mouse_deferred = false;
                            last_reliable_mouse_sent = Instant::now();
                        }
                        if matches!(
                            ev.event,
                            Some(qlink_proto::control::InputKind::MouseButton(_))
                                | Some(qlink_proto::control::InputKind::MouseWheel(_))
                        ) {
                            let flush_pt = fast_mouse_in
                                .take()
                                .or_else(|| pending_tail_mouse.take().map(|(_, x, y)| (x, y)));
                            fast_mouse_deferred = false;
                            if let Some((mx, my)) = flush_pt {
                                let seq = sess_in.next_mouse_seq();
                                pending_tail_mouse = None;
                                last_reliable_mouse_sent = Instant::now();
                                let _ = sess_in
                                    .send_input(InputEvent {
                                        event: Some(qlink_proto::control::InputKind::MouseAbs(
                                            qlink_proto::control::MouseMoveAbs { x: mx, y: my, seq },
                                        )),
                                    })
                                    .await;
                            }
                        }
                        if sess_in.send_input(ev).await.is_err() {
                            break;
                        }
                    }
                    Some((dx, dy)) = fast_rel_rx.recv() => {
                        if view_only_in.load(std::sync::atomic::Ordering::Acquire) {
                            continue;
                        }
                        if fast_v2_ok_in.load(std::sync::atomic::Ordering::Acquire) {
                            let _ = sess_in.send_mouse_rel_fast(dx, dy);
                        } else {
                            let _ = sess_in.send_input(InputEvent {
                                event: Some(qlink_proto::control::InputKind::MouseRel(
                                    qlink_proto::control::MouseMoveRel { dx, dy },
                                )),
                            }).await;
                        }
                    }
                    Some((dx, dy)) = fast_wheel_rx.recv() => {
                        if view_only_in.load(std::sync::atomic::Ordering::Acquire) {
                            continue;
                        }
                        if fast_v2_ok_in.load(std::sync::atomic::Ordering::Acquire) {
                            let _ = sess_in.send_wheel_fast(dx, dy);
                        } else {
                            let _ = sess_in.send_input(InputEvent {
                                event: Some(qlink_proto::control::InputKind::MouseWheel(
                                    qlink_proto::control::MouseWheel { dx: dx as i32, dy: dy as i32 },
                                )),
                            }).await;
                        }
                    }
                    _ = &mut pace_sleep, if fast_mouse_deferred => {
                        fast_mouse_deferred = false;
                        pace_sleep.as_mut().reset(tokio::time::Instant::now() + Duration::from_secs(86400));
                        if view_only_in.load(std::sync::atomic::Ordering::Acquire) {
                            let _ = fast_mouse_in.take();
                            continue;
                        }
                        if let Some((mx, my)) = fast_mouse_in.take() {
                            let seq = sess_in.next_mouse_seq();
                            last_fast_mouse_sent = Instant::now();
                            let sent_dgram = if fast_mouse_ok_in.load(std::sync::atomic::Ordering::Acquire) {
                                match sess_in.send_mouse_abs_fast_with_seq(seq, mx, my) {
                                    Ok(()) => true,
                                    Err(e) => {
                                        tracing::warn!(error = %e, "Fast mouse datagram failed; falling back to reliable control stream");
                                        fast_mouse_ok_in.store(false, std::sync::atomic::Ordering::Release);
                                        false
                                    }
                                }
                            } else {
                                false
                            };
                            if sent_dgram {
                                pending_tail_mouse = Some((seq, mx, my));
                                tail_sleep.as_mut().reset(tokio::time::Instant::now() + Duration::from_millis(30));
                            } else if last_reliable_mouse_sent.elapsed() >= Duration::from_millis(16) {
                                pending_tail_mouse = None;
                                last_reliable_mouse_sent = Instant::now();
                                let _ = sess_in.send_input(InputEvent {
                                    event: Some(qlink_proto::control::InputKind::MouseAbs(
                                        qlink_proto::control::MouseMoveAbs { x: mx, y: my, seq },
                                    )),
                                }).await;
                            } else {
                                pending_tail_mouse = Some((seq, mx, my));
                                let rem = Duration::from_millis(16).saturating_sub(last_reliable_mouse_sent.elapsed());
                                tail_sleep.as_mut().reset(tokio::time::Instant::now() + rem);
                            }
                        }
                    }
                    _ = fast_mouse_in.notify.notified() => {
                        if view_only_in.load(std::sync::atomic::Ordering::Acquire) {
                            let _ = fast_mouse_in.take();
                            continue;
                        }
                        let min_gap = Duration::from_micros(pace_us_in.load(std::sync::atomic::Ordering::Relaxed) as u64);
                        let elapsed = last_fast_mouse_sent.elapsed();
                        if elapsed < min_gap {
                            if !fast_mouse_deferred {
                                fast_mouse_deferred = true;
                                pace_sleep.as_mut().reset(tokio::time::Instant::now() + (min_gap - elapsed));
                            }
                            continue;
                        }
                        fast_mouse_deferred = false;
                        if let Some((mx, my)) = fast_mouse_in.take() {
                            let seq = sess_in.next_mouse_seq();
                            last_fast_mouse_sent = Instant::now();
                            let sent_dgram = if fast_mouse_ok_in.load(std::sync::atomic::Ordering::Acquire) {
                                match sess_in.send_mouse_abs_fast_with_seq(seq, mx, my) {
                                    Ok(()) => true,
                                    Err(e) => {
                                        tracing::warn!(error = %e, "Fast mouse datagram failed; falling back to reliable control stream");
                                        fast_mouse_ok_in.store(false, std::sync::atomic::Ordering::Release);
                                        false
                                    }
                                }
                            } else {
                                false
                            };
                            if sent_dgram {
                                pending_tail_mouse = Some((seq, mx, my));
                                tail_sleep.as_mut().reset(tokio::time::Instant::now() + Duration::from_millis(30));
                            } else if last_reliable_mouse_sent.elapsed() >= Duration::from_millis(16) {
                                pending_tail_mouse = None;
                                last_reliable_mouse_sent = Instant::now();
                                let _ = sess_in.send_input(InputEvent {
                                    event: Some(qlink_proto::control::InputKind::MouseAbs(
                                        qlink_proto::control::MouseMoveAbs { x: mx, y: my, seq },
                                    )),
                                }).await;
                            } else {
                                pending_tail_mouse = Some((seq, mx, my));
                                let rem = Duration::from_millis(16).saturating_sub(last_reliable_mouse_sent.elapsed());
                                tail_sleep.as_mut().reset(tokio::time::Instant::now() + rem);
                            }
                        }
                    }
                    _ = &mut tail_sleep, if pending_tail_mouse.is_some() => {
                        if !view_only_in.load(std::sync::atomic::Ordering::Acquire) {
                            if let Some((seq, mx, my)) = pending_tail_mouse.take() {
                                let _ = sess_in
                                    .send_input(InputEvent {
                                        event: Some(qlink_proto::control::InputKind::MouseAbs(
                                            qlink_proto::control::MouseMoveAbs { x: mx, y: my, seq },
                                        )),
                                    })
                                    .await;
                                last_reliable_mouse_sent = Instant::now();
                            }
                        } else {
                            pending_tail_mouse = None;
                        }
                        tail_sleep.as_mut().reset(tokio::time::Instant::now() + Duration::from_secs(86400));
                    }
                }
            }
            (input_rx, fast_rel_rx, fast_wheel_rx)
        })
    };

    #[cfg(feature = "dev-telemetry")]
    let (autotest_cmd_tx, autotest_cmd_rx_inner) =
        tokio::sync::mpsc::channel::<autotest::AutoTestCmd>(256);
    #[cfg(feature = "dev-telemetry")]
    let mut autotest_cmd_rx_opt = Some(autotest_cmd_rx_inner);
    #[cfg(not(feature = "dev-telemetry"))]
    let mut autotest_cmd_rx_opt: Option<tokio::sync::mpsc::Receiver<()>> = None;

    async fn recv_dev_opt<T>(opt: &mut Option<tokio::sync::mpsc::Receiver<T>>) -> Option<T> {
        match opt {
            Some(rx) => rx.recv().await,
            None => std::future::pending().await,
        }
    }
    #[cfg(feature = "dev-telemetry")]
    let latest_viewer_snap = std::sync::Arc::new(std::sync::Mutex::new(None::<serde_json::Value>));
    #[cfg(feature = "dev-telemetry")]
    let pc_link_coord = std::sync::Arc::new(std::sync::Mutex::new(
        qlink_media::link_coordinator::LinkCoordinator::new(
            if session.path.route.is_lan() {
                qlink_media::link_coordinator::RouteBudgetKind::LanDirect
            } else if session.path.route.is_relay() {
                qlink_media::link_coordinator::RouteBudgetKind::RelayBackup
            } else {
                qlink_media::link_coordinator::RouteBudgetKind::DirectP2p
            },
            if session.path.route.is_lan() { 100_000 } else { 30_000 },
        ),
    ));
    #[cfg(feature = "dev-telemetry")]
    let autotest_cancel = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    #[cfg(feature = "dev-telemetry")]
    let mut autotest_handle: Option<tokio::task::JoinHandle<()>> = None;
    #[cfg(feature = "dev-telemetry")]
    if args.autotest {
        let _ = autotest_trig_tx.try_send(true);
    }

    // Push initial connected route & `is_relay_only` warning to HUD immediately (0ms, before first 500ms tick!)
    let mut host_session_locked = false;
    let mut unlock_sent_for_episode = false;
    #[cfg(windows)]
    if let Some(ref w) = gui {
        w.update_unlock_state(host_session_locked, auto_unlock_enabled, auto_unlock_configured);
    }
    push_ui(
        &gui,
        live_view_only,
        local_audio_muted.load(std::sync::atomic::Ordering::Relaxed),
        host_muted_active,
        lock_on_disconnect,
        local_mic_enabled.load(std::sync::atomic::Ordering::Relaxed),
        clipboard_enabled,
        host_privacy_active,
        &host_privacy_wallpaper,
        show_net_hud,
        host_display_count,
        host_active_display,
        quality_idx,
        target_fps_sel,
        true_color_444,
        scale_pct_sel,
        effective_relay_assist_ui(cli_force_relay_active, relay_assist_session),
        last_fps,
        last_mbps,
        session.conn.rtt().as_secs_f64() * 1000.0,
        last_frame_delay,
        last_loss_pct,
        current_res,
        fec_frames,
        total_bytes_rx,
        &host_encoder_name,
        host_encoder_hw,
    );

    loop {
        tokio::select! {
            biased;
            _ = &mut closed_rx, if !args.headless => {
                tracing::info!("Viewer window closed by user");
                user_closed_window = true;
                break;
            }
            Some(want_start) = recv_dev_opt(&mut autotest_trig_rx_opt) => {
                #[cfg(not(feature = "dev-telemetry"))]
                let _ = want_start;
                #[cfg(feature = "dev-telemetry")]
                {
                if want_start {
                    if let Some(h) = autotest_handle.take() {
                        autotest_cancel.store(true, std::sync::atomic::Ordering::Release);
                        h.abort();
                    }
                    autotest_cancel.store(false, std::sync::atomic::Ordering::Release);
                    autotest_running.store(true, std::sync::atomic::Ordering::Release);
                    let gui_at = gui.clone();
                    let at_run_done = autotest_running.clone();
                    let ctx = autotest::PcAutoTestContext {
                        identity: identity.clone(),
                        hub_ws_url: args.hub_url.clone(),
                        stun_addr: args.stun,
                        target_device_id: target.clone(),
                        force_relay: args.force_relay,
                        allow_pure_relay: !args.disallow_pure_relay,
                        assist_code: args.assist_code.clone(),
                        session_id: session.session_id.clone(),
                        live_conn: session.conn.clone(),
                        cmd_tx: autotest_cmd_tx.clone(),
                        latest_snap: latest_viewer_snap.clone(),
                        link_coord: pc_link_coord.clone(),
                        cancel: autotest_cancel.clone(),
                        on_status: std::sync::Arc::new(move |msg: String| {
                            tracing::info!(autotest = %msg, "PC AutoTest status");
                            #[cfg(windows)]
                            if let Some(ref w) = gui_at {
                                w.show_nudge_pill(msg);
                            }
                        }),
                    };
                    autotest_handle = Some(tokio::spawn(async move {
                        autotest::run_pc_autotest(ctx).await;
                        at_run_done.store(false, std::sync::atomic::Ordering::Release);
                    }));
                } else {
                    autotest_cancel.store(true, std::sync::atomic::Ordering::Release);
                    autotest_running.store(false, std::sync::atomic::Ordering::Release);
                    if let Some(h) = autotest_handle.take() {
                        h.abort();
                    }
                    #[cfg(windows)]
                    if let Some(ref w) = gui {
                        w.show_nudge_pill("已停止 PC 端全功能自测");
                    }
                }
                push_ui(
                    &gui,
                    live_view_only,
                    local_audio_muted.load(std::sync::atomic::Ordering::Relaxed),
                    host_muted_active,
                    lock_on_disconnect,
                    local_mic_enabled.load(std::sync::atomic::Ordering::Relaxed),
                    clipboard_enabled,
                    host_privacy_active,
                    &host_privacy_wallpaper,
                    show_net_hud,
                    host_display_count,
                    host_active_display,
                    quality_idx,
                    target_fps_sel,
                    true_color_444,
                    scale_pct_sel,
                    effective_relay_assist_ui(cli_force_relay_active, relay_assist_session),
                    last_fps,
                    last_mbps,
                    last_rtt,
                    last_frame_delay,
                    last_loss_pct,
                    current_res,
                    fec_frames,
                    total_bytes_rx,
                    &host_encoder_name,
                    host_encoder_hw,
                );
                }
            }
            Some(at_cmd) = recv_dev_opt(&mut autotest_cmd_rx_opt) => {
                #[cfg(not(feature = "dev-telemetry"))]
                let _ = at_cmd;
                #[cfg(feature = "dev-telemetry")]
                match at_cmd {
                    autotest::AutoTestCmd::Control(payload) => {
                        let _ = session.send_control(payload).await;
                    }
                    autotest::AutoTestCmd::Input(ev) => {
                        if !live_view_only {
                            if let Some(qlink_proto::control::InputKind::MouseRel(ref m)) = ev.event {
                                if host_fast_input_v2_flag.load(std::sync::atomic::Ordering::Acquire) {
                                    let _ = session.send_mouse_rel_fast(m.dx, m.dy);
                                } else {
                                    let _ = session.send_input(ev).await;
                                }
                            } else {
                                let _ = session.send_input(ev).await;
                            }
                        }
                    }
                }
            }
            Some(clip) = local_clip_rx.recv(), if clipboard_enabled && !live_view_only => {
                let _ = session.send_control(ControlPayload::Clipboard(clip)).await;
            }
            Some((mseq, mts, mpayload)) = mic_rx.recv() => {
                let _ = session.send_mic_packet(mseq, mts, &mpayload);
            }
            Some(act) = shortcut_rx.recv() => {
                use qlink_proto::control::{HostActionKind, HostCommand, InputKind, KeyEvent};
                use window::ViewerShortcutAction;
                match act {
                    ViewerShortcutAction::ToggleViewMode => {
                        let want_view_only = !live_view_only;
                        if want_view_only {
                            // INP-17: release all held keys/buttons BEFORE switching to Viewer mode (0 stuck keys!)
                            let _ = session.send_control(ControlPayload::HostCommand(HostCommand {
                                action: HostActionKind::ReleaseAllInput as i32,
                                enabled: true,
                                arg: String::new(),
                            })).await;
                            let _ = session.send_control(ControlPayload::HostCommand(HostCommand {
                                action: HostActionKind::SetCursorVisible as i32,
                                enabled: true,
                                arg: String::new(),
                            })).await;
                            live_view_only = true;
                            view_only_flag.store(true, std::sync::atomic::Ordering::Release);
                            let _ = session.send_control(ControlPayload::RoleRequest(
                                qlink_proto::control::ControlRoleRequest {
                                    claim: false,
                                    release: true,
                                    expected_epoch: current_lease_epoch,
                                    lease_token: String::new(),
                                },
                            )).await;
                        } else {
                            // Claim control from Host arbiter; Host's authoritative RoleUpdate will confirm!
                            let _ = session.send_control(ControlPayload::RoleRequest(
                                qlink_proto::control::ControlRoleRequest {
                                    claim: true,
                                    release: false,
                                    expected_epoch: current_lease_epoch,
                                    lease_token: String::new(),
                                },
                            )).await;
                        }
                    }
                    ViewerShortcutAction::ToggleMute => {
                        let prev = local_audio_muted.load(std::sync::atomic::Ordering::Relaxed);
                        local_audio_muted.store(!prev, std::sync::atomic::Ordering::Relaxed);
                        if let Ok(mut receipt) = av_audio_clock.lock() { *receipt = None; }
                    }
                    ViewerShortcutAction::ToggleClipboard => {
                        clipboard_enabled = !clipboard_enabled;
                        clipboard_enabled_flag.store(clipboard_enabled, std::sync::atomic::Ordering::Relaxed);
                    }
                    ViewerShortcutAction::PrevScreen => {
                        let cnt = host_display_count.max(1);
                        let next = (host_active_display + cnt - 1) % cnt;
                        host_active_display = next;
                        let _ = session.send_control(ControlPayload::HostCommand(HostCommand {
                            action: HostActionKind::SwitchDisplay as i32,
                            enabled: true,
                            arg: next.to_string(),
                        })).await;
                    }
                    ViewerShortcutAction::NextScreen => {
                        let cnt = host_display_count.max(1);
                        let next = (host_active_display + 1) % cnt;
                        host_active_display = next;
                        let _ = session.send_control(ControlPayload::HostCommand(HostCommand {
                            action: HostActionKind::SwitchDisplay as i32,
                            enabled: true,
                            arg: next.to_string(),
                        })).await;
                    }
                    ViewerShortcutAction::SwitchDisplay(idx) => {
                        let cnt = host_display_count.max(1);
                        let target_disp = idx.min(cnt - 1);
                        host_active_display = target_disp;
                        let _ = session.send_control(ControlPayload::HostCommand(HostCommand {
                            action: HostActionKind::SwitchDisplay as i32,
                            enabled: true,
                            arg: target_disp.to_string(),
                        })).await;
                    }
                    ViewerShortcutAction::CreateVirtualDisplayExtend
                    | ViewerShortcutAction::CreateVirtualDisplaySolo => {
                        let is_solo = matches!(act, ViewerShortcutAction::CreateVirtualDisplaySolo);
                        #[cfg(windows)]
                        let (req_w, req_h) = unsafe {
                            use windows::Win32::UI::WindowsAndMessaging::{GetSystemMetrics, SM_CXSCREEN, SM_CYSCREEN};
                            let w = (GetSystemMetrics(SM_CXSCREEN).max(1280) as u32) & !1;
                            let h = (GetSystemMetrics(SM_CYSCREEN).max(720) as u32) & !1;
                            (w, h)
                        };
                        #[cfg(not(windows))]
                        let (req_w, req_h) = (1920u32, 1080u32);
                        let req_fps = if target_fps_sel >= qlink_proto::quality::UNLIMITED_FPS {
                            144
                        } else {
                            target_fps_sel.clamp(30, 240)
                        };
                        let payload = serde_json::json!({
                            "width": req_w,
                            "height": req_h,
                            "refresh_hz": req_fps,
                            "scale_pct": 100,
                            "mode": if is_solo { "solo" } else { "extend" },
                            "hdr": false,
                            "auto_destroy_on_exit": true,
                        })
                        .to_string();
                        let _ = session.send_control(ControlPayload::HostCommand(HostCommand {
                            action: HostActionKind::CreateVirtualDisplay as i32,
                            enabled: true,
                            arg: payload,
                        })).await;
                    }
                    ViewerShortcutAction::DestroyVirtualDisplay => {
                        let _ = session.send_control(ControlPayload::HostCommand(HostCommand {
                            action: HostActionKind::DestroyVirtualDisplay as i32,
                            enabled: false,
                            arg: "all".to_string(),
                        })).await;
                    }
                    ViewerShortcutAction::TogglePrivacyScreen => {
                        host_privacy_active = !host_privacy_active;
                        let _ = session.send_control(ControlPayload::HostCommand(HostCommand {
                            action: HostActionKind::SetPrivacyScreen as i32,
                            enabled: host_privacy_active,
                            arg: if host_privacy_active {
                                host_privacy_wallpaper.clone()
                            } else {
                                String::new()
                            },
                        })).await;
                    }
                    ViewerShortcutAction::ExitPrivacy => {
                        host_privacy_active = false;
                        let _ = session.send_control(ControlPayload::HostCommand(HostCommand {
                            action: HostActionKind::SetPrivacyScreen as i32,
                            enabled: false,
                            arg: String::new(),
                        })).await;
                    }
                    ViewerShortcutAction::SelectPrivacyWallpaper(wp_id) => {
                        host_privacy_wallpaper =
                            qlink_advanced::privacy_wallpapers::normalize_wallpaper_id(wp_id)
                                .to_string();
                        host_privacy_active = true;
                        let _ = session.send_control(ControlPayload::HostCommand(HostCommand {
                            action: HostActionKind::SetPrivacyScreen as i32,
                            enabled: true,
                            arg: host_privacy_wallpaper.clone(),
                        })).await;
                    }
                    ViewerShortcutAction::SendCad => {
                        if !live_view_only {
                            let _ = session.send_control(ControlPayload::HostCommand(HostCommand {
                                action: HostActionKind::Unspecified as i32,
                                enabled: true,
                                arg: "sys:cad".to_string(),
                            })).await;
                        }
                    }
                    ViewerShortcutAction::ShowAllWindows => {
                        if !live_view_only {
                            for (vk, down) in [(0x5Bu32, true), (0x09, true), (0x09, false), (0x5B, false)] {
                                let _ = session.send_input(InputEvent {
                                    event: Some(InputKind::Key(KeyEvent { vk_code: vk, scan_code: 0, pressed: down, extended: vk == 0x5B, input_seq: 0 })),
                                }).await;
                            }
                        }
                    }
                    ViewerShortcutAction::ShowDesktop => {
                        if !live_view_only {
                            for (vk, down) in [(0x5Bu32, true), (0x44, true), (0x44, false), (0x5B, false)] {
                                let _ = session.send_input(InputEvent {
                                    event: Some(InputKind::Key(KeyEvent { vk_code: vk, scan_code: 0, pressed: down, extended: vk == 0x5B, input_seq: 0 })),
                                }).await;
                            }
                        }
                    }
                    ViewerShortcutAction::OpenTaskManager => {
                        if !live_view_only {
                            let _ = session.send_control(ControlPayload::HostCommand(HostCommand {
                                action: HostActionKind::OpenTaskManager as i32,
                                enabled: true,
                                arg: String::new(),
                            })).await;
                        }
                    }
                    ViewerShortcutAction::LockWorkstation => {
                        if !live_view_only {
                            let _ = session.send_control(ControlPayload::HostCommand(HostCommand {
                                action: HostActionKind::LockWorkstation as i32,
                                enabled: true,
                                arg: String::new(),
                            })).await;
                        }
                    }
                    ViewerShortcutAction::SetQualityAuto
                    | ViewerShortcutAction::SetQualitySmooth
                    | ViewerShortcutAction::SetQualityHd
                    | ViewerShortcutAction::SetQualityUhd
                    | ViewerShortcutAction::SetQualityOriginal
                    | ViewerShortcutAction::SetQuality4k => {
                        let (idx, default_scale) = match act {
                            ViewerShortcutAction::SetQualityAuto => (0, 100),
                            ViewerShortcutAction::SetQualitySmooth => (1, 75),
                            ViewerShortcutAction::SetQualityHd => (2, 100),
                            ViewerShortcutAction::SetQualityUhd => (3, 100),
                            ViewerShortcutAction::SetQualityOriginal => (4, 100),
                            _ => (5, 100),
                        };
                        quality_idx = idx;
                        scale_pct_sel = default_scale;
                        custom_bitrate_kbps = match quality_idx {
                            1 => 6_000,
                            2 => 14_000,
                            3 => 24_000,
                            4 => 40_000,
                            5 => 60_000,
                            _ => init_bitrate,
                        };
                        let target_bg = target.clone();
                        let entry_bg = SavedDeviceQuality {
                            quality_idx,
                            target_fps_sel,
                            custom_bitrate_kbps,
                        };
                        tokio::task::spawn_blocking(move || save_device_quality(&target_bg, entry_bg));
                        send_viewer_quality(
                            &session,
                            quality_idx,
                            target_fps_sel,
                            custom_bitrate_kbps,
                            true_color_444,
                            scale_pct_sel,
                            cli_intent_mode,
                        )
                        .await;
                    }
                    ViewerShortcutAction::SetFps30
                    | ViewerShortcutAction::SetFps60
                    | ViewerShortcutAction::SetFps90
                    | ViewerShortcutAction::SetFps120
                    | ViewerShortcutAction::SetFps144
                    | ViewerShortcutAction::SetFpsUnlimited => {
                        target_fps_sel = match act {
                            ViewerShortcutAction::SetFps30 => 30,
                            ViewerShortcutAction::SetFps90 => 90,
                            ViewerShortcutAction::SetFps120 => 120,
                            ViewerShortcutAction::SetFps144 => 144,
                            ViewerShortcutAction::SetFpsUnlimited => qlink_proto::quality::UNLIMITED_FPS,
                            _ => 60,
                        };
                        #[cfg(windows)]
                        if target_fps_sel > 60 {
                            if let Some(ref w) = gui {
                                w.set_vsync(false);
                            }
                        }
                        let target_bg = target.clone();
                        let entry_bg = SavedDeviceQuality {
                            quality_idx,
                            target_fps_sel,
                            custom_bitrate_kbps,
                        };
                        tokio::task::spawn_blocking(move || save_device_quality(&target_bg, entry_bg));
                        send_viewer_quality(
                            &session,
                            quality_idx,
                            target_fps_sel,
                            custom_bitrate_kbps,
                            true_color_444,
                            scale_pct_sel,
                            cli_intent_mode,
                        )
                        .await;
                    }
                    ViewerShortcutAction::ToggleTrueColor
                    | ViewerShortcutAction::SetColorStandard
                    | ViewerShortcutAction::SetColorTrue444 => {
                        true_color_444 = match act {
                            ViewerShortcutAction::SetColorStandard => false,
                            ViewerShortcutAction::SetColorTrue444 => true,
                            _ => !true_color_444,
                        };
                        send_viewer_quality(
                            &session,
                            quality_idx,
                            target_fps_sel,
                            custom_bitrate_kbps,
                            true_color_444,
                            scale_pct_sel,
                            cli_intent_mode,
                        )
                        .await;
                    }
                    ViewerShortcutAction::ToggleRelayAssist => {
                        if apply_toggle_relay_assist(
                            &mut cli_force_relay_active,
                            &mut relay_assist_session,
                        ) {
                            switch_relay_requested = true;
                            push_ui(
                                &gui,
                                live_view_only,
                                local_audio_muted.load(std::sync::atomic::Ordering::Relaxed),
                                host_muted_active,
                                lock_on_disconnect,
                                local_mic_enabled.load(std::sync::atomic::Ordering::Relaxed),
                                clipboard_enabled,
                                host_privacy_active,
                                &host_privacy_wallpaper,
                                show_net_hud,
                                host_display_count,
                                host_active_display,
                                quality_idx,
                                target_fps_sel,
                                true_color_444,
                                scale_pct_sel,
                                effective_relay_assist_ui(
                                    cli_force_relay_active,
                                    relay_assist_session,
                                ),
                                last_fps,
                                last_mbps,
                                last_rtt,
                                last_frame_delay,
                                last_loss_pct,
                                current_res,
                                fec_frames,
                                total_bytes_rx,
                                &host_encoder_name,
                                host_encoder_hw,
                            );
                            #[cfg(windows)]
                            if let Some(ref w) = gui {
                                w.set_video_epoch(0);
                                w.clear_frame_for_reconnect("正在切换回常规直连模式...");
                            }
                            break;
                        }
                        session.set_bgp_assist_opt_in(relay_assist_session);
                        let _ = session
                            .send_control(ControlPayload::HostCommand(
                                build_relay_assist_host_command(relay_assist_session),
                            ))
                            .await;
                        tracing::info!(
                            relay_assist = relay_assist_session,
                            "Hot-toggled BGP relay assist opt-in (viewer + host) without disconnect"
                        );
                        #[cfg(windows)]
                        if let Some(ref w) = gui {
                            w.show_nudge_pill(if relay_assist_session {
                                "已开启中转辅助优化"
                            } else {
                                "已关闭中转辅助优化"
                            });
                        }
                    }
                    ViewerShortcutAction::SetScale100
                    | ViewerShortcutAction::SetScale85
                    | ViewerShortcutAction::SetScale75
                    | ViewerShortcutAction::SetScale50 => {
                        scale_pct_sel = match act {
                            ViewerShortcutAction::SetScale85 => 85,
                            ViewerShortcutAction::SetScale75 => 75,
                            ViewerShortcutAction::SetScale50 => 50,
                            _ => 100,
                        };
                        send_viewer_quality(
                            &session,
                            quality_idx,
                            target_fps_sel,
                            custom_bitrate_kbps,
                            true_color_444,
                            scale_pct_sel,
                            cli_intent_mode,
                        )
                        .await;
                    }
                    ViewerShortcutAction::ToggleHostMute => {
                        host_muted_active = !host_muted_active;
                        let _ = session.send_control(ControlPayload::HostCommand(HostCommand {
                            action: HostActionKind::SetHostMute as i32,
                            enabled: host_muted_active,
                            arg: String::new(),
                        })).await;
                    }
                    ViewerShortcutAction::ToggleLockOnDisconnect => {
                        lock_on_disconnect = !lock_on_disconnect;
                        let _ = session.send_control(ControlPayload::HostCommand(HostCommand {
                            action: HostActionKind::SetLockOnExit as i32,
                            enabled: lock_on_disconnect,
                            arg: String::new(),
                        })).await;
                    }
                    ViewerShortcutAction::ToggleAutoUnlock => {
                        let t_bg = target.clone();
                        let (cur_en, cfg_ok, _) = tokio::task::spawn_blocking(move || load_device_unlock(&t_bg))
                            .await
                            .unwrap_or((false, false, None));
                        auto_unlock_configured = cfg_ok;
                        if !cfg_ok {
                            auto_unlock_enabled = false;
                            #[cfg(windows)]
                            if let Some(ref w) = gui {
                                w.update_unlock_state(host_session_locked, false, false);
                                w.show_nudge_pill("请先在主界面设备设置中配置解锁密码");
                            }
                        } else {
                            let next_en = !cur_en;
                            let t_bg2 = target.clone();
                            let saved_ok = tokio::task::spawn_blocking(move || set_device_unlock_enabled(&t_bg2, next_en))
                                .await
                                .unwrap_or(false);
                            if saved_ok {
                                auto_unlock_enabled = next_en;
                            }
                            #[cfg(windows)]
                            if let Some(ref w) = gui {
                                w.update_unlock_state(
                                    host_session_locked,
                                    auto_unlock_enabled,
                                    auto_unlock_configured,
                                );
                                w.show_nudge_pill(if auto_unlock_enabled {
                                    "已开启自动解锁被控端"
                                } else {
                                    "已关闭自动解锁被控端"
                                });
                            }
                        }
                    }
                    ViewerShortcutAction::UnlockHostNow => {
                        if !live_view_only {
                            let t_bg = target.clone();
                            let (en, cfg_ok, maybe_pwd) = tokio::task::spawn_blocking(move || load_device_unlock(&t_bg))
                                .await
                                .unwrap_or((false, false, None));
                            auto_unlock_enabled = en;
                            auto_unlock_configured = cfg_ok;
                            if let Some(pwd) = maybe_pwd.filter(|s| !s.is_empty()) {
                                unlock_sent_for_episode = true;
                                let _ = session
                                    .send_control(ControlPayload::HostCommand(HostCommand {
                                        action: HostActionKind::UnlockSession as i32,
                                        enabled: true,
                                        arg: pwd,
                                    }))
                                    .await;
                                #[cfg(windows)]
                                if let Some(ref w) = gui {
                                    w.update_unlock_state(
                                        host_session_locked,
                                        auto_unlock_enabled,
                                        auto_unlock_configured,
                                    );
                                    w.show_nudge_pill("已发送锁屏解锁指令");
                                }
                            } else {
                                #[cfg(windows)]
                                if let Some(ref w) = gui {
                                    w.update_unlock_state(host_session_locked, en, false);
                                    w.show_nudge_pill("未配置该设备的解锁密码");
                                }
                            }
                        }
                    }
                    ViewerShortcutAction::ToggleMic => {
                        let next = !local_mic_enabled.load(std::sync::atomic::Ordering::Relaxed);
                        local_mic_enabled.store(next, std::sync::atomic::Ordering::Relaxed);
                    }
                    ViewerShortcutAction::LaunchExplorer
                    | ViewerShortcutAction::LaunchNotepad
                    | ViewerShortcutAction::LaunchCalc
                    | ViewerShortcutAction::LaunchSettings => {
                        if !live_view_only {
                            let app_cmd = match act {
                                ViewerShortcutAction::LaunchExplorer => "explorer.exe",
                                ViewerShortcutAction::LaunchNotepad => "notepad.exe",
                                ViewerShortcutAction::LaunchCalc => "calc.exe",
                                _ => "ms-settings:",
                            };
                            let _ = session.send_control(ControlPayload::HostCommand(HostCommand {
                                action: HostActionKind::LaunchApp as i32,
                                enabled: true,
                                arg: app_cmd.to_string(),
                            })).await;
                        }
                    }
                    ViewerShortcutAction::RebootHost => {
                        if !live_view_only {
                            let _ = session.send_control(ControlPayload::HostCommand(HostCommand {
                                action: HostActionKind::Reboot as i32,
                                enabled: true,
                                arg: String::new(),
                            })).await;
                        }
                    }
                    ViewerShortcutAction::ShutdownHost => {
                        if !live_view_only {
                            let _ = session.send_control(ControlPayload::HostCommand(HostCommand {
                                action: HostActionKind::Shutdown as i32,
                                enabled: true,
                                arg: String::new(),
                            })).await;
                        }
                    }
                    ViewerShortcutAction::UpdateHost => {
                        if !live_view_only && !remote_update.active() {
                            let sent = session.send_control(ControlPayload::HostCommand(HostCommand {
                                action: HostActionKind::UpdateHost as i32,
                                enabled: true,
                                arg: String::new(),
                            })).await.is_ok();
                            if sent {
                                remote_update.begin(session_decode_epoch, &current_host_version, Instant::now());
                            }
                            #[cfg(windows)]
                            if let Some(ref w) = gui {
                                if sent { w.clear_frame_for_reconnect("正在向被控端请求更新..."); }
                                else { w.show_nudge_pill("更新指令未送达"); }
                            }
                        }
                    }
                    ViewerShortcutAction::RequestIdr => {
                        last_idr_sent = Instant::now();
                        let _ = session.send_control(ControlPayload::RequestIdr(RequestIdr {
                            last_received_frame_id: 0,
                        })).await;
                    }
                    ViewerShortcutAction::ToggleNetHud => {
                        show_net_hud = !show_net_hud;
                    }
                    ViewerShortcutAction::OpenFiles => {
                        let dir = std::env::var("QLINK_DOWNLOAD_DIR")
                            .ok()
                            .filter(|s| !s.trim().is_empty())
                            .map(PathBuf::from)
                            .unwrap_or_else(|| {
                                directories::UserDirs::new()
                                    .and_then(|u| u.download_dir().map(|d| d.join("Qlink")))
                                    .unwrap_or_else(|| PathBuf::from("."))
                            });
                        let _ = std::fs::create_dir_all(&dir);
                        #[cfg(windows)]
                        let _ = std::process::Command::new("explorer.exe").arg(dir).spawn();
                    }
                    ViewerShortcutAction::SwitchWindow => {
                        if !live_view_only {
                            for (vk, down) in [(0x12u32, true), (0x09, true), (0x09, false), (0x12, false)] {
                                let _ = session.send_input(InputEvent {
                                    event: Some(InputKind::Key(KeyEvent { vk_code: vk, scan_code: 0, pressed: down, extended: false, input_seq: 0 })),
                                }).await;
                            }
                        }
                    }
                    ViewerShortcutAction::ToggleToolbar => {
                        #[cfg(windows)]
                        if let Some(ref w) = gui {
                            w.toggle_sidebar();
                        }
                    }
                    ViewerShortcutAction::ToggleFab => {
                        #[cfg(windows)]
                        if let Some(ref w) = gui {
                            w.toggle_floating_rail();
                        }
                    }
                    ViewerShortcutAction::ToggleAnnotate => {
                        #[cfg(windows)]
                        if let Some(ref w) = gui {
                            let _ = w.toggle_annotate_mode();
                        }
                    }
                    ViewerShortcutAction::ReleaseAllInput => {
                        if !live_view_only {
                            let _ = session.send_control(ControlPayload::HostCommand(HostCommand {
                                action: HostActionKind::ReleaseAllInput as i32,
                                enabled: true,
                                arg: String::new(),
                            })).await;
                        }
                    }
                    ViewerShortcutAction::ToggleMouseLock => {
                        #[cfg(windows)]
                        if let Some(ref w) = gui {
                            w.toggle_mouse_lock();
                        }
                    }
                    ViewerShortcutAction::ToggleAutoTest => {
                        #[cfg(feature = "dev-telemetry")]
                        {
                            let currently_running = autotest_running.load(std::sync::atomic::Ordering::Acquire);
                            let _ = autotest_trig_tx.try_send(!currently_running);
                        }
                    }
                    ViewerShortcutAction::ToggleFullscreen => {}
                    ViewerShortcutAction::QuickExit => {
                        #[cfg(windows)]
                        if let Some(ref w) = gui {
                            w.request_close();
                        }
                    }
                }
                push_ui(
                    &gui,
                    live_view_only,
                    local_audio_muted.load(std::sync::atomic::Ordering::Relaxed),
                    host_muted_active,
                    lock_on_disconnect,
                    local_mic_enabled.load(std::sync::atomic::Ordering::Relaxed),
                    clipboard_enabled,
                    host_privacy_active,
                    &host_privacy_wallpaper,
                    show_net_hud,
                    host_display_count,
                    host_active_display,
                    quality_idx,
                    target_fps_sel,
                    true_color_444,
                    scale_pct_sel,
                    effective_relay_assist_ui(cli_force_relay_active, relay_assist_session),
                    last_fps,
                    last_mbps,
                    last_rtt,
                    last_frame_delay,
                    last_loss_pct,
                    current_res,
                    fec_frames,
                    total_bytes_rx,
                    &host_encoder_name,
                    host_encoder_hw,
                );
            }
            Some(mut ann) = annotation_rx.recv() => {
                // Live physical-screen annotations are explicitly permitted for BOTH Controller and Viewer!
                ann.sender_id = identity.device_id.clone();
                if ann.sender_name.is_empty() {
                    ann.sender_name = std::env::var("COMPUTERNAME")
                        .ok()
                        .filter(|s| !s.trim().is_empty())
                        .unwrap_or_else(|| identity.device_id.clone());
                }
                let _ = session.send_control(ControlPayload::Annotation(ann)).await;
            }
            Some((request_epoch, last_id)) = idr_req_rx.recv() => {
                if request_epoch == session_decode_epoch && last_idr_sent.elapsed() >= Duration::from_millis(350) {
                    last_idr_sent = Instant::now();
                    let _ = session.send_control(ControlPayload::RequestIdr(RequestIdr {
                        last_received_frame_id: last_id,
                    })).await;
                }
            }
            Some((resolution_epoch, res)) = hud_res_rx.recv() => {
                if resolution_epoch == session_decode_epoch { current_res = res; }
            }
            ctrl = control_rx.recv() => {
                let Some(msg) = ctrl else { break };
                match msg.payload {
                    Some(ControlPayload::Cursor(shape)) => {
                        #[cfg(windows)]
                        if let Some(ref w) = gui {
                            w.set_cursor(shape);
                        }
                    }
                    Some(ControlPayload::Clipboard(clip)) if clipboard_enabled && !live_view_only => {
                        let _ = remote_clip_tx.send(clip);
                    }
                    Some(ControlPayload::RoleUpdate(upd)) => {
                        current_lease_epoch = upd.lease_epoch;
                        let assigned_viewer = upd.role == qlink_proto::control::SessionRole::Viewer as i32;
                        let role_changed = assigned_viewer != live_view_only;
                        live_view_only = assigned_viewer;
                        view_only_flag.store(live_view_only, std::sync::atomic::Ordering::Release);
                        tracing::info!(
                            role = if live_view_only { "Viewer" } else { "Controller" },
                            controller = %upd.controller_device_id,
                            viewers = upd.viewer_count,
                            epoch = upd.lease_epoch,
                            reason = %upd.reason,
                            "Synced authoritative session role from Host"
                        );
                        #[cfg(windows)]
                        if let Some(ref w) = gui {
                            if upd.reason.starts_with("rejected:") {
                                w.show_nudge_pill(format!("控制权申请被拒绝: {}", upd.reason));
                            } else if role_changed {
                                if live_view_only {
                                    w.unlock_mouse_if_locked();
                                    w.show_nudge_pill("当前为仅观看模式（支持标注/只读下载/弹窗）");
                                } else {
                                    w.show_nudge_pill("已获得主控权");
                                }
                            }
                        }
                        if !live_view_only && role_changed {
                            let _ = session.send_control(ControlPayload::HostCommand(
                                qlink_proto::control::HostCommand {
                                    action: qlink_proto::control::HostActionKind::SetCursorVisible as i32,
                                    enabled: false,
                                    arg: String::new(),
                                },
                            )).await;
                        }
                        push_ui(
                            &gui,
                            live_view_only,
                            local_audio_muted.load(std::sync::atomic::Ordering::Relaxed),
                            host_muted_active,
                            lock_on_disconnect,
                            local_mic_enabled.load(std::sync::atomic::Ordering::Relaxed),
                            clipboard_enabled,
                            host_privacy_active,
                            &host_privacy_wallpaper,
                            show_net_hud,
                            host_display_count,
                            host_active_display,
                            quality_idx,
                            target_fps_sel,
                            true_color_444,
                            scale_pct_sel,
                            effective_relay_assist_ui(cli_force_relay_active, relay_assist_session),
                            last_fps,
                            last_mbps,
                            last_rtt,
                            last_frame_delay,
                            last_loss_pct,
                            current_res,
                            fec_frames,
                            total_bytes_rx,
                            &host_encoder_name,
                            host_encoder_hw,
                        );
                    }
                    Some(ControlPayload::PopupAck(ack)) => {
                        tracing::info!(
                            message_id = ack.message_id,
                            displayed = ack.displayed,
                            deferred_privacy = ack.deferred_privacy,
                            reason = %ack.reason,
                            "Received Host physical popup acknowledgement"
                        );
                        #[cfg(windows)]
                        if ack.deferred_privacy {
                            if let Some(ref w) = gui {
                                w.show_nudge_pill("对方已开启隐私屏，消息将在退出隐私屏后60秒内补显");
                            }
                        }
                    }
                    Some(ControlPayload::Rumble(r)) if args.gamepad => {
                        let _ = rumble_tx.send(r);
                    }
                    Some(ControlPayload::AuthChallenge(challenge)) => {
                        if let Some(ref code) = args.assist_code {
                            let resp = qlink_advanced::assist_auth::answer_challenge(&challenge, code);
                            let _ = session.send_control(ControlPayload::AuthResponse(resp)).await;
                        } else {
                            tracing::error!("Host requires --assist-code for this session!");
                            #[cfg(windows)]
                            if let Some(ref w) = gui {
                                w.set_connection_status("对方需要远程协助验证码，请在主界面输入安全码后连接");
                                tokio::time::sleep(Duration::from_secs(3)).await;
                            }
                            auth_rejected_fatal = true;
                            break;
                        }
                    }
                    Some(ControlPayload::HostStatus(st)) => {
                        if !st.auth_accepted {
                            tracing::error!(reason = %st.auth_message, "Host rejected session auth");
                            #[cfg(windows)]
                            if let Some(ref w) = gui {
                                w.set_connection_status(format!("被控端拒绝连接: {}", st.auth_message));
                                tokio::time::sleep(Duration::from_secs(3)).await;
                            }
                            auth_rejected_fatal = true;
                            break;
                        }
                        if !st.host_app_version.is_empty() {
                            current_host_version = st.host_app_version.clone();
                            if remote_update.confirm_reconnected_version(session_decode_epoch, &current_host_version) {
                                #[cfg(windows)]
                                if let Some(ref w) = gui { w.show_nudge_pill("被控端更新版本已核验"); }
                            }
                        }
                        let failure = decode_session::capture_failure_message(&st.capture_blocked_reason);
                        if failure != capture_failure {
                            capture_failure = failure;
                            #[cfg(windows)]
                            if let Some(ref w) = gui {
                                if let Some(message) = capture_failure {
                                    w.clear_frame_for_reconnect(message);
                                } else {
                                    w.set_connection_status("正在加载桌面画面...");
                                }
                            }
                        }
                        if st.auth_message.starts_with("host_update:") {
                            let parts: Vec<&str> = st.auth_message.splitn(4, ':').collect();
                            let phase = parts.get(1).copied().unwrap_or("");
                            let raw_pct = parts.get(2).and_then(|s| s.parse::<f64>().ok()).filter(|p| p.is_finite()).unwrap_or(0.0);
                            let pct = raw_pct.clamp(0.0, 100.0);
                            let detail = parts.get(3).copied().unwrap_or("");
                            if remote_update.observe(session_decode_epoch, phase, pct, detail, Instant::now()) {
                            #[cfg(windows)]
                            if let Some(ref w) = gui {
                                match phase {
                                    "checking" => w.clear_frame_for_reconnect("正在检查被控端最新版本..."),
                                    "up_to_date" => {
                                        w.set_video_epoch(session_decode_epoch);
                                        w.show_nudge_pill(if detail.is_empty() {
                                            "被控端已是最新版本".to_string()
                                        } else {
                                            format!("被控端已是最新版本 v{detail}")
                                        });
                                        let _ = session.send_control(ControlPayload::RequestIdr(RequestIdr {
                                            last_received_frame_id: 0,
                                        })).await;
                                    }
                                    "downloading" => w.clear_frame_for_reconnect(if detail.is_empty() {
                                        format!("正在下载被控端更新 ({pct}%)")
                                    } else {
                                        format!("正在下载被控端更新 v{detail} ({pct}%)")
                                    }),
                                    "verifying" => w.clear_frame_for_reconnect("正在校验安装包完整性..."),
                                    "installing" => {
                                        w.set_video_epoch(0);
                                        w.clear_frame_for_reconnect(if detail.is_empty() {
                                            "正在安装被控端更新...".to_string()
                                        } else {
                                            format!("正在安装被控端更新 v{detail}...")
                                        });
                                    }
                                    "restarting" => {
                                        w.set_video_epoch(0);
                                        w.clear_frame_for_reconnect("被控端重启中，完成后自动恢复连接...");
                                    }
                                    "error" => {
                                        w.set_video_epoch(session_decode_epoch);
                                        w.show_nudge_pill(if detail.is_empty() {
                                            "被控端更新失败".to_string()
                                        } else {
                                            format!("被控端更新失败：{detail}")
                                        });
                                        let _ = session.send_control(ControlPayload::RequestIdr(RequestIdr {
                                            last_received_frame_id: 0,
                                        })).await;
                                    }
                                    _ => {}
                                }
                            }
                            }
                        } else if let Some(message) = decode_session::input_handoff_message(&st.auth_message) {
                            #[cfg(windows)]
                            if let Some(ref w) = gui {
                                w.show_nudge_pill(message);
                            }
                        } else if let Some(err_reason) = st.auth_message.strip_prefix("resolution_error:") {
                            #[cfg(windows)]
                            if let Some(ref w) = gui {
                                w.show_nudge_pill(err_reason.trim().to_string());
                            }
                        } else if let Some(err_reason) = st.auth_message.strip_prefix("unlock_failed:") {
                            #[cfg(windows)]
                            if let Some(ref w) = gui {
                                let detail = err_reason.trim();
                                let msg = if detail.contains("SECURE_DESKTOP_PRIVILEGE_REQUIRED") {
                                    "自动解锁失败：被控端需开启「系统服务 (QlinkHostService)」权限才能在锁屏界面输入密码，请在被控端设置中一键开启".to_string()
                                } else if detail.contains("UNLOCK_STILL_LOCKED") {
                                    "自动解锁失败：已投递解锁凭据但电脑仍处于锁屏，请检查密码/PIN 是否正确或当前输入框焦点".to_string()
                                } else if detail.contains("empty unlock credential") {
                                    "自动解锁失败：尚未为该设备设置解锁密码".to_string()
                                } else if detail.contains("not locked") {
                                    "远程电脑当前未锁屏，无需自动解锁".to_string()
                                } else {
                                    format!("自动解锁失败：{detail}")
                                };
                                w.show_nudge_pill(msg);
                            }
                        }
                        if !startup_prefs_sent {
                            startup_prefs_sent = true;
                            sync_live_session_prefs(
                                &session,
                                live_view_only,
                                quality_idx,
                                target_fps_sel,
                                init_bitrate,
                                true_color_444,
                                scale_pct_sel,
                                cli_intent_mode,
                                host_privacy_active,
                                &host_privacy_wallpaper,
                                host_muted_active,
                                lock_on_disconnect,
                                relay_assist_session,
                            )
                            .await;
                        }
                        host_fast_mouse_flag.store(st.supports_fast_mouse, std::sync::atomic::Ordering::Release);
                        let host_v2 = st.supports_fast_input_v2 || st.protocol_version >= 2;
                        host_fast_input_v2_flag.store(host_v2, std::sync::atomic::Ordering::Release);
                        if host_v2 && !session.is_fast_input_v2_active() {
                            match session.enable_fast_input_v2().await {
                                Ok(()) => tracing::info!("Opened dedicated high-priority QUIC Bi-Stream 2 (+10) + 0-RTT ordered input channel"),
                                Err(e) => tracing::warn!(error = %e, "Failed to open Bi-Stream 2 input channel; staying on Control Stream 0"),
                            }
                        }
                        host_active_display = st.active_display;
                        host_privacy_active = st.privacy_screen_active;
                        if !st.privacy_wallpaper.trim().is_empty() {
                            host_privacy_wallpaper =
                                qlink_advanced::privacy_wallpapers::normalize_wallpaper_id(
                                    &st.privacy_wallpaper,
                                )
                                .to_string();
                        }
                        host_muted_active = st.host_muted;
                        if !st.encoder_name.is_empty() {
                            host_encoder_name = st.encoder_name.clone();
                            host_encoder_hw = st.encoder_hw;
                        }
                        if !st.codec_name.is_empty() {
                            active_codec_label = st.codec_name.clone();
                        }
                        if st.active_width > 0 && st.active_height > 0 {
                            current_res = (st.active_width, st.active_height);
                        }
                        if st.active_fps > 0 {
                            tracing::info!(
                                active_fps = st.active_fps,
                                active_bitrate_kbps = st.active_bitrate_kbps,
                                active_res = format!("{}x{}", st.active_width, st.active_height),
                                encoder = %st.encoder_name,
                                hw = st.encoder_hw,
                                fast_mouse = st.supports_fast_mouse,
                                "Synced Host active stream state"
                            );
                        }
                        if let Ok(arr) = serde_json::from_str::<Vec<serde_json::Value>>(&st.displays_json) {
                            if !arr.is_empty() {
                                host_display_count = arr.len() as u32;
                                let active_item = arr
                                    .iter()
                                    .find(|d| d.get("index").and_then(|v| v.as_u64()) == Some(st.active_display as u64))
                                    .or_else(|| arr.get(st.active_display as usize))
                                    .or_else(|| arr.first());
                                if let Some(item) = active_item {
                                    let pw = item.get("width").and_then(|v| v.as_u64()).unwrap_or(0) as u32;
                                    let ph = item.get("height").and_then(|v| v.as_u64()).unwrap_or(0) as u32;
                                    #[cfg(windows)]
                                    if pw > 0 && ph > 0 {
                                        if let Some(ref w) = gui {
                                            w.update_host_physical_res(pw, ph);
                                        }
                                    }
                                }
                            }
                        }
                        if !st.vdd_status.is_empty() {
                            #[cfg(windows)]
                            if let Some(ref w) = gui {
                                w.update_vdd_state(
                                    st.vdd_status.clone(),
                                    st.vdd_backend.clone(),
                                    st.vdd_solo_active,
                                );
                            }
                        }
                        let prev_locked = host_session_locked;
                        host_session_locked = st.session_locked;
                        if !st.session_locked {
                            unlock_sent_for_episode = false;
                        } else if !live_view_only && !unlock_sent_for_episode {
                            let t_bg = target.clone();
                            let (en, cfg_ok, maybe_pwd) = tokio::task::spawn_blocking(move || load_device_unlock(&t_bg))
                                .await
                                .unwrap_or((false, false, None));
                            auto_unlock_enabled = en;
                            auto_unlock_configured = cfg_ok;
                            if en {
                                if let Some(pwd) = maybe_pwd.filter(|s| !s.is_empty()) {
                                    unlock_sent_for_episode = true;
                                    let _ = session
                                        .send_control(ControlPayload::HostCommand(
                                            qlink_proto::control::HostCommand {
                                                action: qlink_proto::control::HostActionKind::UnlockSession
                                                    as i32,
                                                enabled: true,
                                                arg: pwd,
                                            },
                                        ))
                                        .await;
                                    #[cfg(windows)]
                                    if let Some(ref w) = gui {
                                        w.show_nudge_pill("已自动发送锁屏解锁");
                                    }
                                }
                            }
                        } else if prev_locked != host_session_locked {
                            let t_bg = target.clone();
                            let (en, cfg_ok, _) = tokio::task::spawn_blocking(move || load_device_unlock(&t_bg))
                                .await
                                .unwrap_or((false, false, None));
                            auto_unlock_enabled = en;
                            auto_unlock_configured = cfg_ok;
                        }
                        #[cfg(windows)]
                        if let Some(ref w) = gui {
                            w.update_unlock_state(
                                host_session_locked,
                                auto_unlock_enabled,
                                auto_unlock_configured,
                            );
                        }
                    }
                    _ => {}
                }
            }
            frame = video_rx.recv() => {
                let Some(frame) = frame else { break };
                #[cfg(windows)]
                if decode_enabled {
                    video_timing.observe();
                }
                if let Some(prev_id) = last_frame_id {
                    let diff = frame.frame_id.wrapping_sub(prev_id);
                    if diff > 1 && diff < 300 {
                        dropped_frames = dropped_frames.saturating_add((diff - 1) as u64);
                    }
                }
                last_frame_id = Some(frame.frame_id);
                frames += 1;
                let flen = frame.data.len() as u64;
                bytes += flen;
                total_bytes_rx = total_bytes_rx.saturating_add(flen);
                if frame.recovered_by_fec {
                    fec_frames += 1;
                }
                let fid = frame.frame_id;
                let keyframe = frame.keyframe;
                active_codec_label = match frame.codec {
                    2 => "HEVC".to_string(),
                    3 => "AV1".to_string(),
                    _ => "H.264".to_string(),
                };
                if decode_enabled && matches!(
                    dec_in_tx.push((session_decode_epoch, frame), keyframe),
                    qlink_media::pipeline::PushOutcome::Overflow
                ) {
                    session.record_local_drop();
                    if last_idr_sent.elapsed() >= Duration::from_millis(600) {
                        last_idr_sent = Instant::now();
                        let _ = session
                            .send_control(ControlPayload::RequestIdr(RequestIdr {
                                last_received_frame_id: fid,
                            }))
                            .await;
                    }
                }
            }
            _ = hud_tick.tick() => {
                #[cfg(windows)]
                video_timing.check_quiet();
                if remote_update.expire(Instant::now()) {
                    #[cfg(windows)]
                    if let Some(ref w) = gui {
                        w.set_video_epoch(session_decode_epoch);
                        w.show_nudge_pill("被控端更新结果未确认");
                    }
                }
                let secs = last_report.elapsed().as_secs_f64();
                if secs >= 0.5 {
                    if session_started.elapsed() >= Duration::from_secs(15) {
                        reconnect_attempts = 0;
                    }
                    let (lat_snap, lat_rates, mut display_observed) = session_latency
                        .lock()
                        .map(|lt| (lt.snapshot(), lt.frame_rates(), lt.has_display_observation()))
                        .unwrap_or_default();
                    #[cfg(windows)]
                    {
                        display_observed = display_observed && gui.as_ref().is_some_and(|w| w.has_active_presenter());
                    }
                    let decoded_in_window = decoded_frames_counter.swap(0, std::sync::atomic::Ordering::Relaxed);
                    let rx_fps = frames as f64 / secs;
                    let decoded_window_fps = decoded_in_window as f64 / secs;
                    let fps = resolve_control_feedback_fps(args.headless, rx_fps, decoded_window_fps, lat_rates);
                    let shown_fps = resolve_display_fps(args.headless, rx_fps, lat_rates, display_observed);
                    let mbps = (bytes as f64 * 8.0) / (secs * 1_000_000.0);
                    let rtt = session.conn.rtt().as_secs_f64() * 1000.0;
                    mouse_pace_us.store(
                        if !session.current_route_live().is_relay() && rtt < 25.0 { 4_000 } else { 8_000 },
                        std::sync::atomic::Ordering::Relaxed,
                    );
                    let dec_ms = dec_ms_tenths.load(std::sync::atomic::Ordering::Relaxed) as f64 / 10.0;
                    let frame_delay = resolve_hud_frame_delay_ms(&lat_snap, (rtt * 0.5) + dec_ms);
                    // v2.0 unified HUD loss metric: true window-delta transport packet loss (matching Mobile/UU),
                    // strictly isolated from local frame drops!
                    let nm = session.net_metrics();
                    let loss_pct = f64::from(nm.transport_loss_percent);
                    let qpath = session.conn.stats().path;
                    // 0-FPS Stall Auto-Recovery Watchdog for PC Viewer (network switch / lost IDR)
                    if frames == 0
                        && capture_failure.is_none()
                        && session_started.elapsed() >= Duration::from_millis(2000)
                        && last_idr_sent.elapsed() >= Duration::from_millis(1500)
                    {
                        last_idr_sent = Instant::now();
                        let _ = session
                            .send_control(ControlPayload::RequestIdr(RequestIdr {
                                last_received_frame_id: 0,
                            }))
                            .await;
                    }
                    let viewer_snap = serde_json::json!({
                        "route": session.path.route.label(),
                        "path_epoch": session.path_epoch(),
                        "remote_addr": session.conn.remote_address().to_string(),
                        "rtt_ms": rtt,
                        "dec_ms": dec_ms,
                        "frame_delay_ms": frame_delay,
                        "total_p50_ms": lat_snap.total_p50_ms,
                        "fps": shown_fps,
                        "fps_source": if args.headless { "received" } else if shown_fps.is_some() { "dxgi_confirmed_min" } else { "unknown" },
                        "displayed_fps": resolve_display_fps(false, rx_fps, lat_rates, display_observed),
                        "submitted_fps": lat_rates.submitted,
                        "decoded_fps": lat_rates.decoded,
                        "rx_fps": rx_fps,
                        "mbps": mbps,
                        "transport_loss_pct": loss_pct,
                        "fec_unrec_pct": nm.fec_unrecoverable_percent,
                        "confirmed_missing_shards_total": nm.shard_totals.confirmed_missing,
                        "expired_missing_shards_total": nm.shard_totals.expired_missing,
                        "unverified_shards_total": nm.shard_totals.unverified,
                        "unknown_frame_gaps_total": nm.shard_totals.unknown_frame_gaps,
                        "local_drop_frames": nm.local_drop_frames,
                        "fec_frames": fec_frames,
                        "dropped_frames": dropped_frames,
                        "codec": active_codec_label,
                        "cwnd_bytes": qpath.cwnd,
                        "congestion_events": qpath.congestion_events,
                        "mtu": qpath.current_mtu,
                        "uptime_s": session_started.elapsed().as_secs(),
                    });
                    #[cfg(feature = "dev-telemetry")]
                    if let Ok(mut snap_g) = latest_viewer_snap.lock() {
                        *snap_g = Some(viewer_snap.clone());
                    }
                    #[cfg(feature = "dev-telemetry")]
                    if let Ok(mut coord) = pc_link_coord.lock() {
                        let kbps_u32 = (mbps * 1000.0).max(0.0).round() as u32;
                        let est_bw = if session.path.route.is_lan() {
                            kbps_u32.saturating_mul(3).max(120_000)
                        } else if session.path.route.is_relay() {
                            kbps_u32.saturating_add(3_000).max(8_000)
                        } else if rtt < 45.0 {
                            kbps_u32.saturating_mul(3).max(60_000)
                        } else {
                            kbps_u32.saturating_mul(2).max(24_000)
                        };
                        coord.update_delta_rtt(est_bw, kbps_u32, rtt, Instant::now());
                    }
                    qlink_media::diagnostics::dev_telemetry().emit(
                        if loss_pct >= 2.0 || nm.local_drop_frames > 0 { "WARN" } else { "INFO" },
                        "CONNECTED",
                        "conn_snapshot",
                        "viewer_hud",
                        "ok",
                        0,
                        "",
                        &session.session_id,
                        &viewer_snap.to_string(),
                    );
                    last_fps = fps;
                    last_mbps = mbps;
                    last_rtt = rtt;
                    last_frame_delay = frame_delay;
                    last_loss_pct = loss_pct;
                    let mode_tag = if live_view_only { " [观看模式]" } else { "" };
                    let mute_tag = if local_audio_muted.load(std::sync::atomic::Ordering::Relaxed) { " [静音]" } else { "" };
                    let live_route_now = session.current_route_live();
                    is_lan_route_live.store(
                        live_route_now.is_lan(),
                        std::sync::atomic::Ordering::Relaxed,
                    );
                    let live_route_label = session.current_route_label();
                    let live_is_relay_only = live_route_now.is_relay();
                    let relay_tag = if live_is_relay_only { " [⚠纯中转]" } else { "" };
                    let fps_label = shown_fps.map(|value| {
                        if args.headless { format!("RX {:.1} FPS", value) } else if value > 0.0 { format!("≥{:.1} FPS", value) } else { "0 FPS".to_string() }
                    }).unwrap_or_else(|| "— FPS".to_string());
                    let hud = if show_net_hud {
                        format!(
                            "Qlink — {} [{}]{}{}{} | {}x{} | {} | {:.2} Mbps | RTT {:.1}ms | 丢包 {:.1}% | 丢帧 {} | FEC {} | {}",
                            target, live_route_label, relay_tag, mode_tag, mute_tag, current_res.0, current_res.1, fps_label, mbps, rtt, loss_pct, dropped_frames, fec_frames, active_codec_label
                        )
                    } else {
                        format!("Qlink — {}{}{}", target, mode_tag, mute_tag)
                    };
                    #[cfg(windows)]
                    if let Some(ref w) = gui {
                        w.set_title(hud.clone());
                    }
                    push_ui(
                        &gui,
                        live_view_only,
                        local_audio_muted.load(std::sync::atomic::Ordering::Relaxed),
                        host_muted_active,
                        lock_on_disconnect,
                        local_mic_enabled.load(std::sync::atomic::Ordering::Relaxed),
                        clipboard_enabled,
                        host_privacy_active,
                        &host_privacy_wallpaper,
                        show_net_hud,
                        host_display_count,
                        host_active_display,
                        quality_idx,
                        target_fps_sel,
                        true_color_444,
                        scale_pct_sel,
                        effective_relay_assist_ui(cli_force_relay_active, relay_assist_session),
                        fps,
                        mbps,
                        rtt,
                        frame_delay,
                        loss_pct,
                        current_res,
                        fec_frames,
                        total_bytes_rx,
                        &host_encoder_name,
                        host_encoder_hw,
                    );
                    if args.headless {
                        println!("[HUD] {hud}");
                    }
                    frames = 0;
                    dropped_frames = 0;
                    fec_frames = 0;
                    bytes = 0;
                    last_report = Instant::now();
                }
            }
        }
    }

    #[cfg(windows)]
    drop(video_timing);
    let _ = input_stop_tx.send(true);
    if let Ok((rx_in, rx_rel, rx_wh)) = outbound_input_handle.await {
        input_rx = rx_in;
        fast_rel_rx = rx_rel;
        fast_wheel_rx = rx_wh;
    } else {
        break 'session_loop;
    }

    #[cfg(feature = "dev-telemetry")]
    {
        autotest_cancel.store(true, std::sync::atomic::Ordering::Release);
        if let Some(h) = autotest_handle.take() {
            h.abort();
        }
    }
    drop(active_forwards);
    let close_reason_str = session
        .conn
        .close_reason()
        .map(|r| r.to_string())
        .unwrap_or_default();
    let host_kicked = close_reason_str.contains("disconnected by host")
        || close_reason_str.contains("kicked");
    session.close();
    #[cfg(windows)]
    if let Some(ref w) = gui {
        w.unlock_mouse_if_locked();
        if host_kicked {
            let kick_msg = if close_reason_str.contains("preempted") {
                "控制权已被其他设备接管"
            } else {
                "被控端已主动断开远控"
            };
            w.show_nudge_pill(kick_msg);
        }
    }

    if host_kicked {
        tracing::info!("Session terminated by Host disconnect; exiting without auto-reconnect");
        break 'session_loop;
    }

    if switch_relay_requested && !user_closed_window {
        reconnect_attempts = 0;
        tokio::time::sleep(Duration::from_millis(200)).await;
        continue 'session_loop;
    }

    if !user_closed_window && !auth_rejected_fatal && !args.headless && reconnect_attempts < 6 {
        reconnect_attempts += 1;
        #[cfg(windows)]
        if let Some(ref w) = gui {
            w.set_video_epoch(0);
                                w.clear_frame_for_reconnect(format!("网络切换或连接中断，正在自动重连 ({reconnect_attempts}/6)..."));
        }
        let wait_ms = if reconnect_attempts <= 2 { 350 } else { 800 };
        tokio::time::sleep(Duration::from_millis(wait_ms)).await;
        continue 'session_loop;
    }

    break 'session_loop;
    }

    // Flush Viewer 5-minute FlightRecorder ring so Desktop one-click diagnostics captures both ends.
    if let Some(dirs) = directories::ProjectDirs::from("io", "qlink", "Qlink") {
        let diag_dir = dirs.data_local_dir().join("diag");
        if std::fs::create_dir_all(&diag_dir).is_ok() {
            let _ = qlink_media::diagnostics::flight_recorder()
                .export_to_file(&diag_dir.join("viewer-flight.json"));
        }
    }
    #[cfg(windows)]
    if let Some(w) = gui {
        w.request_close();
    }
    // Brief grace so QUIC CONNECTION_CLOSE reaches Host cleanly, then exit deterministically
    // so detached OS threads (clipboard / stdin IPC / WASAPI / XInput) can NEVER leave a zombie process!
    if !is_one_shot_cli && !args.headless {
        tokio::time::sleep(Duration::from_millis(60)).await;
        std::process::exit(0);
    }
    Ok(())
}

#[derive(serde::Deserialize)]
struct FileIpcRequest {
    #[serde(default)]
    id: u64,
    op: String,
    #[serde(default)]
    path: String,
    #[serde(default)]
    remote: String,
    #[serde(default)]
    local: String,
    /// Opaque client tag echoed back on every progress event (used by the Desktop UI to
    /// correlate a progress stream with the card that started it).
    #[serde(default)]
    tag: String,
}

/// Writes one newline-delimited JSON object to stdout and flushes immediately.
/// The Desktop App reads these lines from the child process pipe.
fn ipc_emit(value: serde_json::Value) {
    use std::io::Write as _;
    let mut out = std::io::stdout().lock();
    let _ = serde_json::to_writer(&mut out, &value);
    let _ = out.write_all(b"\n");
    let _ = out.flush();
}

/// Throttles progress events to ≤8/s (plus the final 100% tick) so a 1 GB transfer never
/// floods the parent process pipe with 16k JSON lines.
struct IpcProgress {
    id: u64,
    tag: String,
    last_emit: Instant,
}

impl IpcProgress {
    fn new(id: u64, tag: &str) -> Self {
        Self {
            id,
            tag: tag.to_string(),
            last_emit: Instant::now(),
        }
    }

    fn tick(&mut self, done: u64, total: u64) {
        let finished = total > 0 && done >= total;
        if finished || self.last_emit.elapsed() >= Duration::from_millis(120) {
            self.last_emit = Instant::now();
            ipc_emit(serde_json::json!({
                "id": self.id,
                "event": "progress",
                "tag": self.tag,
                "done": done,
                "total": total,
            }));
        }
    }
}

async fn handle_file_ipc_request(
    session: &ViewerSession,
    req: &FileIpcRequest,
) -> Result<serde_json::Value> {
    match req.op.as_str() {
        "ping" => Ok(serde_json::json!({ "ok": true })),
        "ls" => {
            let entries = tokio::time::timeout(
                Duration::from_secs(20),
                qlink_tools::file_transfer::list_remote_dir(&session.conn, &req.path),
            )
            .await
            .map_err(|_| anyhow::anyhow!("读取远程目录超时，请重试"))??;
            Ok(serde_json::json!({ "path": req.path, "entries": entries }))
        }
        "download" => {
            if req.remote.is_empty() || req.local.is_empty() {
                anyhow::bail!("download requires `remote` and `local`");
            }
            let mut progress = IpcProgress::new(req.id, &req.tag);
            let report = qlink_tools::file_transfer::download_file_resumable(
                &session.conn,
                &req.remote,
                std::path::Path::new(&req.local),
                0,
                |done, total| progress.tick(done, total),
            )
            .await?;
            Ok(serde_json::json!({
                "transferred": report.transferred_bytes,
                "resumed_from": report.resumed_from_offset,
                "total": report.total_size,
                "blake3": report.chunk_blake3_hex,
            }))
        }
        "upload" => {
            if req.remote.is_empty() || req.local.is_empty() {
                anyhow::bail!("upload requires `local` and `remote`");
            }
            let mut progress = IpcProgress::new(req.id, &req.tag);
            let report = qlink_tools::file_transfer::upload_file_resumable(
                &session.conn,
                std::path::Path::new(&req.local),
                &req.remote,
                |done, total| progress.tick(done, total),
            )
            .await?;
            Ok(serde_json::json!({
                "transferred": report.transferred_bytes,
                "resumed_from": report.resumed_from_offset,
                "total": report.total_size,
                "blake3": report.chunk_blake3_hex,
            }))
        }
        other => anyhow::bail!("unknown file ipc op: {other}"),
    }
}

/// Serves newline-delimited JSON file requests over stdin until EOF / `{"op":"shutdown"}`.
/// Requests are handled sequentially: the Desktop UI is the only client and it serializes
/// transfers per target, so one in-flight operation at a time is exactly what we want.
async fn run_file_ipc_server(session: &ViewerSession) -> Result<()> {
    use tokio::io::AsyncBufReadExt;

    ipc_emit(serde_json::json!({
        "id": 0u64,
        "event": "ready",
        "route": session.path.route.label(),
        "rtt_ms": session.conn.rtt().as_secs_f64() * 1000.0,
    }));

    let mut lines = tokio::io::BufReader::new(tokio::io::stdin()).lines();
    while let Some(line) = lines.next_line().await? {
        let line = line.trim();
        if line.is_empty() {
            continue;
        }
        let req: FileIpcRequest = match serde_json::from_str(line) {
            Ok(r) => r,
            Err(e) => {
                ipc_emit(serde_json::json!({
                    "id": 0u64,
                    "event": "error",
                    "message": format!("bad request json: {e}"),
                }));
                continue;
            }
        };
        if req.op == "shutdown" {
            ipc_emit(serde_json::json!({ "id": req.id, "event": "done", "result": { "ok": true } }));
            break;
        }
        // If the QUIC session died (host restart / network change), exit so the parent
        // observes EOF, drops the cached worker and transparently reconnects on the next op.
        if session.conn.close_reason().is_some() {
            ipc_emit(serde_json::json!({
                "id": req.id,
                "event": "error",
                "message": "QUIC 会话已断开，请重试",
            }));
            break;
        }
        match handle_file_ipc_request(session, &req).await {
            Ok(result) => ipc_emit(serde_json::json!({
                "id": req.id,
                "event": "done",
                "result": result,
            })),
            Err(e) => ipc_emit(serde_json::json!({
                "id": req.id,
                "event": "error",
                "message": e.to_string(),
            })),
        }
    }
    Ok(())
}

async fn run_interactive_remote_shell(session: &ViewerSession, session_id: &str) -> Result<()> {
    use qlink_tools::terminal::{RemoteTerminalClient, TerminalEvent};
    use std::io::Write;

    let mut term = RemoteTerminalClient::attach(&session.conn, session_id, 120, 32, None).await?;
    println!(
        "[Qlink Shell] Attached session='{}' pid={} backend={} resumed={} (type '.detach' to keep alive, '.kill' to terminate)",
        term.info.session_id, term.info.pid, term.info.backend, term.info.resumed
    );

    let (line_tx, mut line_rx) = mpsc::channel::<String>(32);
    std::thread::spawn(move || {
        let stdin = std::io::stdin();
        let mut line = String::new();
        while stdin.read_line(&mut line).map(|n| n > 0).unwrap_or(false) {
            let owned = std::mem::take(&mut line);
            if line_tx.blocking_send(owned).is_err() {
                break;
            }
        }
    });

    loop {
        tokio::select! {
            ev = term.recv_event() => {
                match ev? {
                    Some(TerminalEvent::Scrollback(bytes)) | Some(TerminalEvent::Output(bytes)) => {
                        let mut stdout = std::io::stdout().lock();
                        let _ = stdout.write_all(&bytes);
                        let _ = stdout.flush();
                    }
                    Some(TerminalEvent::Exited(code)) => {
                        println!("\n[Qlink Shell] Remote process exited with code {code}");
                        break;
                    }
                    Some(TerminalEvent::Error(e)) => {
                        eprintln!("\n[Qlink Shell Error] {e}");
                        break;
                    }
                    None => break,
                }
            }
            Some(line) = line_rx.recv() => {
                let trimmed = line.trim();
                if trimmed == ".detach" {
                    term.detach().await?;
                    println!("[Qlink Shell] Detached (remote session kept alive).");
                    break;
                }
                if trimmed == ".kill" {
                    term.kill().await?;
                    println!("[Qlink Shell] Remote session killed.");
                    break;
                }
                term.write_input(line.as_bytes()).await?;
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use qlink_media::telemetry::{FrameRates, LatencySnapshot};
    use qlink_proto::control::QualityIntentMode;

    #[test]
    fn cli_quality_intent_parses_and_wires_into_payload() {
        assert_eq!(
            parse_cli_quality_intent("office_text"),
            Some(QualityIntentMode::OfficeText)
        );
        assert_eq!(
            parse_cli_quality_intent("  GAMING "),
            Some(QualityIntentMode::Gaming)
        );
        assert_eq!(
            parse_cli_quality_intent("power_save"),
            Some(QualityIntentMode::PowerSave)
        );
        assert_eq!(
            parse_cli_quality_intent("auto"),
            Some(QualityIntentMode::Auto)
        );
        assert_eq!(parse_cli_quality_intent("unknown"), None);

        let office_auto =
            build_viewer_quality_intent(0, 60, 20_000, true, 100, Some(QualityIntentMode::OfficeText));
        assert_eq!(office_auto.mode, QualityIntentMode::OfficeText as i32);
        assert_eq!(office_auto.manual_bitrate_kbps, 0);
        assert_eq!(office_auto.max_fps, 60);
        assert_eq!(office_auto.manual_scale_pct, 100);
        assert!(office_auto.allow_444);

        let gaming_manual =
            build_viewer_quality_intent(4, 144, 20_000, false, 30, Some(QualityIntentMode::Gaming));
        assert_eq!(gaming_manual.mode, QualityIntentMode::Gaming as i32);
        assert_eq!(gaming_manual.manual_bitrate_kbps, 40_000);
        assert_eq!(gaming_manual.max_fps, 144);
        assert_eq!(gaming_manual.manual_scale_pct, 50);
        assert!(!gaming_manual.allow_444);

        let default_mode = build_viewer_quality_intent(2, 90, 20_000, false, 85, None);
        assert_eq!(default_mode.mode, QualityIntentMode::Auto as i32);
        assert_eq!(default_mode.manual_bitrate_kbps, 14_000);
        assert_eq!(default_mode.manual_scale_pct, 85);
    }

    #[test]
    fn hud_frame_delay_prefers_total_p50_then_segmented_sum_then_fallback() {
        let with_total = LatencySnapshot {
            cap_p50_ms: 2.0,
            enc_p50_ms: 3.0,
            net_fec_p50_ms: 4.0,
            dec_p50_ms: 1.5,
            present_p50_ms: 1.0,
            total_p50_ms: 12.25,
            ..Default::default()
        };
        assert!((resolve_hud_frame_delay_ms(&with_total, 99.0) - 12.25).abs() < 1e-4);

        let segments_only = LatencySnapshot {
            cap_p50_ms: 2.0,
            enc_p50_ms: 3.0,
            net_fec_p50_ms: 4.0,
            dec_p50_ms: 1.5,
            present_p50_ms: 1.0,
            total_p50_ms: 0.0,
            ..Default::default()
        };
        assert!((resolve_hud_frame_delay_ms(&segments_only, 99.0) - 11.5).abs() < 1e-4);

        let empty = LatencySnapshot::default();
        assert!((resolve_hud_frame_delay_ms(&empty, 7.5) - 7.5).abs() < 1e-4);
    }

    #[test]
    fn jitter_reorder_plays_every_chunk_without_relabeling_the_batch() {
        use qlink_media::{audio::encode_stereo_adpcm, audio_jitter::OrderedAudioReceiver};
        use qlink_proto::media::MEDIA_AUDIO_ADPCM;
        let t = Instant::now();
        let mut rx = OrderedAudioReceiver::new();
        let pcm = vec![0_i16; 960 * 2];
        let packet = encode_stereo_adpcm(&pcm);
        assert!(rx.push_packet(MEDIA_AUDIO_ADPCM, 10, 0, &packet, t).is_empty());
        assert_eq!(rx.drain_ready(t + Duration::from_millis(25)).len(), 1);
        let later = t + Duration::from_millis(26);
        assert!(rx.push_packet(MEDIA_AUDIO_ADPCM, 12, 1920, &packet, later).is_empty());
        let before = rx.buffered();
        let frames = rx.push_packet(MEDIA_AUDIO_ADPCM, 11, 960, &packet, later);
        assert_eq!(frames.len(), 2);
        assert_eq!(decode_session::attributable_audio_tick(Some(960), before, frames.len(), false), None);
        let before = rx.buffered();
        let frames = rx.push_packet(MEDIA_AUDIO_ADPCM, 13, 2880, &packet, later);
        assert_eq!(frames.len(), 1);
        assert_eq!(decode_session::attributable_audio_tick(Some(2880), before, frames.len(), false), Some(2880));
    }

    #[test]
    fn no_output_decoder_input_does_not_retime_the_previous_picture() {
        let mut scheduler = BatchDecodeScheduler::default();
        for (pts, picture) in [(10, Some(1_u8)), (20, Some(2)), (30, None)] {
            assert!(!scheduler.push((pts, picture)));
        }
        let mut last = None;
        while !scheduler.is_empty() {
            if let Some(candidate) = scheduler.drain_tick(|(pts, picture)| decode_session::PhaseCandidate::from_decode(picture, pts)) {
                last = Some((candidate.picture, candidate.input_us));
            }
        }
        assert_eq!(last, Some((2, 20)));
    }

    #[test]
    fn hud_never_substitutes_decode_or_receive_for_display_measurement() {
        let rates = FrameRates { displayed: 0, submitted: 60, decoded: 90, ..Default::default() };
        assert_eq!(resolve_display_fps(false, 120.0, rates, false), None);
        assert_eq!(resolve_display_fps(false, 120.0, rates, true), None);
        assert_eq!(resolve_display_fps(false, 120.0, FrameRates::default(), true), Some(0.0));
        assert_eq!(resolve_display_fps(true, 120.0, rates, false), Some(120.0));
        let rates = FrameRates { displayed: 59, ..rates };
        assert_eq!(resolve_display_fps(false, 120.0, rates, true), Some(59.0));
    }

    #[test]
    fn control_feedback_prefers_dxgi_displayed_then_submitted_then_decoded() {
        let displayed = FrameRates {
            decoded: 62,
            submitted: 61,
            displayed: 59,
            merged: 0,
            decode_p95_ms: 1.2,
        };
        assert_eq!(resolve_control_feedback_fps(false, 63.0, 62.0, displayed), 59.0);
        assert_eq!(resolve_control_feedback_fps(true, 63.0, 62.0, displayed), 63.0);

        let submitted_only = FrameRates {
            decoded: 62,
            submitted: 58,
            displayed: 0,
            ..Default::default()
        };
        assert_eq!(resolve_control_feedback_fps(false, 63.0, 62.0, submitted_only), 58.0);

        let decoded_only = FrameRates {
            decoded: 55,
            submitted: 0,
            displayed: 0,
            ..Default::default()
        };
        assert_eq!(resolve_control_feedback_fps(false, 63.0, 55.0, decoded_only), 55.0);

        assert_eq!(
            resolve_control_feedback_fps(false, 63.0, 48.5, FrameRates::default()),
            48.5
        );
    }

    #[test]
    fn recovery_gop_batch_preserves_contiguous_reference_chain() {
        // Real scheduler, deterministic synthetic access units with explicit reference IDs.
        // The old intake gate rejected P-frames until the queued IDR was decoded.
        fn run(legacy: bool) -> (usize, usize) {
            let mut scheduler = BatchDecodeScheduler::<(u32, bool)>::default();
            for id in 0..8 {
                let key = id == 0;
                let accepted = if legacy { key } else {
                    decode_session::can_buffer(true, scheduler.front_is_keyframe(), key)
                };
                if accepted { assert!(!scheduler.push_unit((id, key), key)); }
            }
            let mut reference = None;
            let mut decoded = 0;
            let mut broken = 0;
            while !scheduler.is_empty() {
                let _ = scheduler.drain_tick(|(id, key)| {
                    if key || reference == Some(id - 1) {
                        reference = Some(id); decoded += 1; Some(id)
                    } else {
                        broken += 1; None
                    }
                });
            }
            assert!(!scheduler.push_unit((8, false), false));
            let _ = scheduler.drain_tick(|(id, _)| {
                if reference == Some(id - 1) {
                    decoded += 1; Some(id)
                } else { broken += 1; None }
            });
            (decoded, broken)
        }
        assert_eq!(run(true), (1, 1)); // original source gate loses the reference chain
        assert_eq!(run(false), (9, 0)); // no valid dependent picture omitted on intake
    }

    #[test]
    fn toggle_relay_assist_host_command_and_force_relay_transitions() {
        let on_cmd = build_relay_assist_host_command(true);
        assert_eq!(
            on_cmd.action,
            qlink_proto::control::HostActionKind::Unspecified as i32
        );
        assert!(on_cmd.enabled);
        assert_eq!(on_cmd.arg, "assist:on");

        let off_cmd = build_relay_assist_host_command(false);
        assert_eq!(
            off_cmd.action,
            qlink_proto::control::HostActionKind::Unspecified as i32
        );
        assert!(!off_cmd.enabled);
        assert_eq!(off_cmd.arg, "assist:off");

        // When launched with `--force-relay`, UI must reflect active relay assist (`true`),
        // and clicking ToggleRelayAssist turns off both flags and requests reconnect to direct-first.
        let mut cli_force_relay = true;
        let mut relay_assist = false;
        assert!(effective_relay_assist_ui(cli_force_relay, relay_assist));
        assert!(apply_toggle_relay_assist(&mut cli_force_relay, &mut relay_assist));
        assert!(!cli_force_relay);
        assert!(!relay_assist);
        assert!(!effective_relay_assist_ui(cli_force_relay, relay_assist));

        // Subsequent toggles hot-toggle `relay_assist` in place without reconnecting.
        assert!(!apply_toggle_relay_assist(&mut cli_force_relay, &mut relay_assist));
        assert!(!cli_force_relay);
        assert!(relay_assist);
        assert!(effective_relay_assist_ui(cli_force_relay, relay_assist));

        assert!(!apply_toggle_relay_assist(&mut cli_force_relay, &mut relay_assist));
        assert!(!cli_force_relay);
        assert!(!relay_assist);
        assert!(!effective_relay_assist_ui(cli_force_relay, relay_assist));
    }
}
