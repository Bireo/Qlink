use qlink_net::identity::DeviceIdentity;
use qlink_net::nic::gather_physical_candidates;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::io::{BufRead, BufReader, Write as _};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, ChildStdout, Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tauri::{AppHandle, Emitter, Manager, RunEvent, State};

#[cfg(windows)]
use std::os::windows::process::CommandExt;

#[cfg(windows)]
const CREATE_NO_WINDOW: u32 = 0x0800_0000;
#[cfg(windows)]
const CREATE_NEW_CONSOLE: u32 = 0x0000_0010;

/// Compile-time 3-channel isolation (`prod` vs `dev` / `Qlink Dev` vs `lab` / `Qlink Lab` local experimental beta):
/// 100% isolated install/data dir, mutex, autostart task, tray, logs & updates.
const IS_LAB_CHANNEL: bool = cfg!(feature = "lab-channel");
const IS_DEV_CHANNEL: bool = cfg!(feature = "dev-telemetry") && !IS_LAB_CHANNEL;
const ENABLE_DEV_TELEMETRY: bool = cfg!(feature = "dev-telemetry");
const CHANNEL_STR: &str = if IS_LAB_CHANNEL {
    "lab"
} else if IS_DEV_CHANNEL {
    "dev"
} else {
    "prod"
};
const APP_DIR_NAME: &str = if IS_LAB_CHANNEL {
    "QlinkLab"
} else if IS_DEV_CHANNEL {
    "QlinkDev"
} else {
    "Qlink"
};
const AUTOSTART_TASK_NAME: &str = if IS_LAB_CHANNEL {
    "QlinkLabAutoStart"
} else if IS_DEV_CHANNEL {
    "QlinkDevAutoStart"
} else {
    "QlinkAutoStart"
};
const AUTOSTART_REG_VALUE: &str = if IS_LAB_CHANNEL {
    "QlinkLab"
} else if IS_DEV_CHANNEL {
    "QlinkDev"
} else {
    "Qlink"
};
const SINGLE_INSTANCE_MUTEX: &str = if IS_LAB_CHANNEL {
    "Local\\QlinkDesktopLabSingleInstance\0"
} else if IS_DEV_CHANNEL {
    "Local\\QlinkDesktopDevSingleInstance\0"
} else {
    "Local\\QlinkDesktopV2SingleInstance\0"
};
#[cfg(windows)]
const SINGLE_INSTANCE_WAKE_EVENT: &str = if IS_LAB_CHANNEL {
    "Local\\QlinkDesktopLabWakeEvent\0"
} else if IS_DEV_CHANNEL {
    "Local\\QlinkDesktopDevWakeEvent\0"
} else {
    "Local\\QlinkDesktopV2WakeEvent\0"
};
#[cfg(windows)]
const WM_QLINK_SHOW_MAIN: u32 = 0x0501; // WM_USER + 0x101
const DEFAULT_HUB_HTTP: &str = "https://8.156.41.13";
static MAIN_CHROME_APPLIED: AtomicBool = AtomicBool::new(false);
static MAIN_APP_HANDLE: std::sync::OnceLock<AppHandle> = std::sync::OnceLock::new();
static MAIN_THEME_PREF: std::sync::OnceLock<Mutex<Option<(bool, bool)>>> =
    std::sync::OnceLock::new();

fn main_theme_pref_slot() -> &'static Mutex<Option<(bool, bool)>> {
    MAIN_THEME_PREF.get_or_init(|| Mutex::new(None))
}
const MAIN_WINDOW_TITLE: &str = if IS_LAB_CHANNEL {
    "Qlink Lab 内测实验版\0"
} else if IS_DEV_CHANNEL {
    "Qlink Dev\0"
} else {
    "Qlink\0"
};
const UPDATES_DIR_NAME: &str = if IS_LAB_CHANNEL {
    "QlinkLabUpdates"
} else if IS_DEV_CHANNEL {
    "QlinkDevUpdates"
} else {
    "QlinkUpdates"
};

fn dev_logs_dir() -> PathBuf {
    directories::ProjectDirs::from("io", "qlink", APP_DIR_NAME)
        .map(|p| p.data_local_dir().join("logs"))
        .unwrap_or_else(|| {
            std::env::temp_dir().join(if IS_LAB_CHANNEL {
                "qlink-lab-logs"
            } else if IS_DEV_CHANNEL {
                "qlink-dev-logs"
            } else {
                "qlink-logs"
            })
        })
}

fn lock_unpoisoned<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

#[derive(Clone, Debug, Serialize, Deserialize)]
struct IncomingHostSession {
    session_id: String,
    viewer_device_id: String,
    sender_name: String,
    same_account: bool,
    connected_at_ms: u64,
}

fn canonical_device_id(raw: &str) -> String {
    raw.chars()
        .filter(|c| !c.is_whitespace() && *c != '-')
        .flat_map(|c| c.to_uppercase())
        .collect()
}

fn is_self_target_id(local_device_id: &str, local_short_id: &str, target_id: &str) -> bool {
    let t = canonical_device_id(target_id);
    if t.is_empty() {
        return false;
    }
    if t == canonical_device_id(local_device_id) {
        return true;
    }
    let short_c = canonical_device_id(local_short_id);
    !short_c.is_empty() && t == short_c
}

fn ensure_not_self_target(state: &AppState, target_id: &str) -> Result<(), String> {
    let short_id = lock_unpoisoned(&state.local_short_id).clone();
    if is_self_target_id(&state.identity.device_id, &short_id, target_id) {
        return Err("不能远程控制本机设备".into());
    }
    Ok(())
}

#[derive(Clone, Debug, Serialize, Deserialize)]
struct PendingUpdateTask {
    manifest: serde_json::Value,
    current_version: String,
    dark: bool,
}

type FileWorkerPending = Arc<Mutex<HashMap<u64, tokio::sync::oneshot::Sender<serde_json::Value>>>>;

/// One long-lived `qlink-viewer-win --file-ipc` companion process per target device.
/// It keeps a single authenticated QUIC session open and serves `ls` / `download` /
/// `upload` requests over newline-delimited JSON on stdin, so repeated file operations
/// no longer pay a fresh hole-punch + QUIC/TLS handshake (previously up to 4.5 s each).
struct FileWorker {
    child: Child,
    stdin: Arc<Mutex<ChildStdin>>,
    pending: FileWorkerPending,
    next_id: u64,
    last_used: Instant,
    alive: Arc<AtomicBool>,
}

struct AppState {
    identity: DeviceIdentity,
    identity_path: PathBuf,
    local_short_id: Mutex<String>,
    assist_code: Mutex<String>,
    host_proc: Arc<Mutex<Option<Child>>>,
    host_spawn_lock: Arc<Mutex<()>>,
    host_desired: Arc<AtomicBool>,
    host_explicitly_stopped: Arc<AtomicBool>,
    host_gen: Arc<AtomicU64>,
    host_last_opts: Arc<Mutex<Option<HostLaunchOptions>>>,
    incoming_sessions: Arc<Mutex<Vec<IncomingHostSession>>>,
    hub_proc: Mutex<Option<Child>>,
    viewer_procs: Mutex<std::collections::HashMap<String, Child>>,
    prevent_sleep: Mutex<bool>,
    close_action: Mutex<String>,
    pending_update: Mutex<Option<PendingUpdateTask>>,
    update_cancel: Arc<AtomicBool>,
    file_session_cache: Mutex<HashMap<String, FileWorker>>,
}

#[derive(Serialize)]
struct ProxyTestReport {
    ok: bool,
    latency_ms: u64,
    detail: String,
}

#[derive(Serialize)]
struct LocalDeviceInfo {
    device_id: String,
    hostname: String,
    os_name: String,
    lan_ips: Vec<String>,
    identity_path: String,
    host_running: bool,
    local_hub_running: bool,
    assist_code: String,
    prevent_sleep: bool,
}

#[derive(Serialize)]
struct SignedRequestHeaders {
    timestamp: String,
    nonce: String,
    device_id: String,
    pubkey_hex: String,
    signature_hex: String,
}

fn build_signed_request_headers(
    identity: &DeviceIdentity,
    method: &str,
    path: &str,
    body_sha256: &str,
) -> Result<SignedRequestHeaders, String> {
    let m = method.trim().to_ascii_uppercase();
    if !matches!(m.as_str(), "GET" | "POST" | "PUT" | "PATCH" | "DELETE" | "HEAD" | "OPTIONS") {
        return Err("非法 HTTP 方法".into());
    }
    let p = path.trim();
    if !p.starts_with('/') || p.len() > 1024 || p.chars().any(|c| c.is_control()) {
        return Err("非法 API 路径".into());
    }
    let body_hash = body_sha256.trim().to_ascii_lowercase();
    if body_hash.len() != 64 || !body_hash.chars().all(|c| c.is_ascii_hexdigit()) {
        return Err("非法请求体 SHA-256 摘要".into());
    }
    let ts = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_err(|_| "系统时间异常".to_string())?
        .as_secs()
        .to_string();
    let mut nonce_bytes = [0u8; 16];
    rand::RngCore::fill_bytes(&mut rand::rngs::OsRng, &mut nonce_bytes);
    let nonce = hex::encode(nonce_bytes);
    let canonical = format!("QLINK-SIG-V1\n{m}\n{p}\n{ts}\n{nonce}\n{body_hash}");
    let sig = identity.sign(canonical.as_bytes());
    Ok(SignedRequestHeaders {
        timestamp: ts,
        nonce,
        device_id: identity.device_id.clone(),
        pubkey_hex: hex::encode(identity.public_key_bytes()),
        signature_hex: hex::encode(sig),
    })
}

#[tauri::command]
fn sign_api_request(
    state: State<'_, AppState>,
    method: String,
    path: String,
    body_sha256: String,
) -> Result<SignedRequestHeaders, String> {
    build_signed_request_headers(&state.identity, &method, &path, &body_sha256)
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
struct HostLaunchOptions {
    hub_ws_url: String,
    assist_code: Option<String>,
    auto_quality: Option<bool>,
    fps: u32,
    bitrate_kbps: u32,
    privacy_screen: bool,
    privacy_wallpaper: Option<String>,
    mute_host: bool,
    clipboard: bool,
    clipboard_dir: Option<String>,
    clipboard_block_sensitive: Option<bool>,
    gamepad: bool,
    software_encoder: bool,
    file_transfer: Option<bool>,
    allow_remote_assist: Option<bool>,
    require_assist_code: Option<bool>,
    download_dir: Option<String>,
    proxy_url: Option<String>,
    auto_headless_vdd: Option<bool>,
}

#[derive(Deserialize)]
struct ViewerLaunchOptions {
    hub_ws_url: String,
    target_device_id: String,
    assist_code: Option<String>,
    force_relay: Option<bool>,
    disallow_pure_relay: Option<bool>,
    gamepad: Option<bool>,
    mic: Option<bool>,
    privacy_screen: Option<bool>,
    privacy_wallpaper: Option<String>,
    mute_host: Option<bool>,
    no_clipboard: Option<bool>,
    clipboard_dir: Option<String>,
    clipboard_block_sensitive: Option<bool>,
    view_only: Option<bool>,
    forwards: Option<Vec<String>>,
    keymap_json: Option<String>,
    download_dir: Option<String>,
    proxy_url: Option<String>,
    fps: Option<u32>,
    bitrate_kbps: Option<u32>,
    auto_quality: Option<bool>,
    #[serde(default)]
    force_takeover: Option<bool>,
    // 保留该字段用于向后兼容旧版前端载荷（场景意图已在底层收口为 Auto 携带码率/FPS/缩放/4:4:4）
    #[serde(default)]
    #[allow(dead_code)]
    quality_intent: Option<String>,
}

/// Process-lifetime Windows Job Object (`JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE`) so daemon sidecars
/// (`qlink-host-win.exe` / `qlink-hub.exe`) are automatically terminated by the Windows kernel if
/// `qlink-desktop.exe` exits or is closed by an NSIS installer upgrade (zero orphaned file locks!).
#[cfg(windows)]
fn assign_child_to_kill_job(child: &Child) {
    use std::ffi::c_void;
    use std::os::windows::io::AsRawHandle;
    use std::sync::OnceLock;

    #[repr(C)]
    #[derive(Default)]
    struct IoCounters {
        read_op: u64,
        write_op: u64,
        other_op: u64,
        read_bytes: u64,
        write_bytes: u64,
        other_bytes: u64,
    }
    #[repr(C)]
    #[derive(Default)]
    struct JobObjectBasicLimitInfo {
        per_process_user_time: i64,
        per_job_user_time: i64,
        limit_flags: u32,
        min_ws: usize,
        max_ws: usize,
        active_process_limit: u32,
        affinity: usize,
        priority_class: u32,
        scheduling_class: u32,
    }
    #[repr(C)]
    #[derive(Default)]
    struct JobObjectExtendedLimitInfo {
        basic: JobObjectBasicLimitInfo,
        io: IoCounters,
        process_mem_limit: usize,
        job_mem_limit: usize,
        peak_process_mem: usize,
        peak_job_mem: usize,
    }
    #[link(name = "kernel32")]
    extern "system" {
        fn CreateJobObjectW(attrs: *const c_void, name: *const u16) -> *mut c_void;
        fn SetInformationJobObject(
            job: *mut c_void,
            info_class: u32,
            info: *const c_void,
            len: u32,
        ) -> i32;
        fn AssignProcessToJobObject(job: *mut c_void, process: *mut c_void) -> i32;
    }

    const JOB_OBJECT_EXTENDED_LIMIT_INFORMATION: u32 = 9;
    const JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE: u32 = 0x2000;

    static JOB_HANDLE: OnceLock<usize> = OnceLock::new();
    let job = *JOB_HANDLE.get_or_init(|| unsafe {
        let h = CreateJobObjectW(std::ptr::null(), std::ptr::null());
        if h.is_null() {
            return 0;
        }
        let mut info = JobObjectExtendedLimitInfo::default();
        info.basic.limit_flags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
        let _ = SetInformationJobObject(
            h,
            JOB_OBJECT_EXTENDED_LIMIT_INFORMATION,
            &info as *const _ as *const c_void,
            std::mem::size_of::<JobObjectExtendedLimitInfo>() as u32,
        );
        h as usize
    });
    if job != 0 {
        unsafe {
            let _ = AssignProcessToJobObject(job as *mut c_void, child.as_raw_handle());
        }
    }
}

#[cfg(not(windows))]
fn assign_child_to_kill_job(_child: &Child) {}

#[derive(Serialize)]
struct RemoteDirEntry {
    name: String,
    is_dir: bool,
    size: u64,
}

fn default_identity_path() -> PathBuf {
    directories::ProjectDirs::from("io", "qlink", APP_DIR_NAME)
        .map(|d| d.config_dir().join("host-identity.json"))
        .unwrap_or_else(|| PathBuf::from("qlink-host-identity.json"))
}

fn default_hub_data_path() -> PathBuf {
    directories::ProjectDirs::from("io", "qlink", APP_DIR_NAME)
        .map(|d| d.data_local_dir().join("qlink-hub-data.json"))
        .unwrap_or_else(|| PathBuf::from("qlink-hub-data.json"))
}

fn is_child_alive(slot: &Mutex<Option<Child>>) -> bool {
    let mut guard = lock_unpoisoned(slot);
    if let Some(child) = guard.as_mut() {
        match child.try_wait() {
            Ok(None) => return true,
            _ => {
                *guard = None;
                return false;
            }
        }
    }
    false
}

fn kill_child(slot: &Mutex<Option<Child>>) {
    let mut guard = lock_unpoisoned(slot);
    if let Some(mut child) = guard.take() {
        let _ = child.kill();
        let _ = child.wait();
    }
}

fn resolve_companion_bin(app: &AppHandle, base_name: &str) -> Result<PathBuf, String> {
    let file_name = if cfg!(windows) && !base_name.ends_with(".exe") {
        format!("{base_name}.exe")
    } else {
        base_name.to_string()
    };

    let mut candidates: Vec<PathBuf> = Vec::new();
    if let Ok(res_dir) = app.path().resource_dir() {
        candidates.push(res_dir.join("bin").join(&file_name));
        candidates.push(res_dir.join(&file_name));
    }
    if let Ok(exe) = std::env::current_exe() {
        if let Some(dir) = exe.parent() {
            candidates.push(dir.join("bin").join(&file_name));
            candidates.push(dir.join(&file_name));
        }
    }
    if let Ok(target_dir) = std::env::var("CARGO_TARGET_DIR") {
        candidates.push(PathBuf::from(&target_dir).join("release").join(&file_name));
        candidates.push(PathBuf::from(&target_dir).join("debug").join(&file_name));
    }
    candidates.push(PathBuf::from(r"D:\Tool\qlink-target\release").join(&file_name));
    candidates.push(PathBuf::from(r"D:\Tool\qlink-target\debug").join(&file_name));

    for path in candidates {
        if path.exists() {
            return Ok(path);
        }
    }
    Err(format!(
        "找不到内置核心程序 {file_name}，请先运行 build-release.ps1 或重新安装完整安装包"
    ))
}

fn hidden_cmd(bin: &PathBuf) -> Command {
    let mut cmd = Command::new(bin);
    cmd.stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    #[cfg(windows)]
    cmd.creation_flags(CREATE_NO_WINDOW);
    cmd
}

#[derive(Serialize, Clone)]
struct SystemProfile {
    cpu: String,
    gpu: String,
    ram_gb: u32,
    os_version: String,
    screen: String,
    lan_ip: String,
    wallpaper_b64: String,
}

static CACHED_PROFILE: std::sync::OnceLock<SystemProfile> = std::sync::OnceLock::new();

#[cfg(windows)]
#[repr(C)]
struct DevModeW {
    dm_device_name: [u16; 32],
    dm_spec_version: u16,
    dm_driver_version: u16,
    dm_size: u16,
    dm_driver_extra: u16,
    dm_fields: u32,
    dm_position_x: i32,
    dm_position_y: i32,
    dm_display_orientation: u32,
    dm_display_fixed_output: u32,
    dm_color: i16,
    dm_duplex: i16,
    dm_y_resolution: i16,
    dm_tt_option: i16,
    dm_collate: i16,
    dm_form_name: [u16; 32],
    dm_log_pixels: u16,
    dm_bits_per_pel: u32,
    dm_pels_width: u32,
    dm_pels_height: u32,
    dm_display_flags: u32,
    dm_display_frequency: u32,
    dm_icm_method: u32,
    dm_icm_intent: u32,
    dm_media_type: u32,
    dm_dither_type: u32,
    dm_reserved1: u32,
    dm_reserved2: u32,
    dm_panning_width: u32,
    dm_panning_height: u32,
}

/// Live primary display resolution & refresh rate via Win32 `EnumDisplaySettingsW` (<0.1ms).
/// Avoids WMI `Win32_VideoController.CurrentRefreshRate` which notoriously reports stale `60Hz`
/// on 120Hz/144Hz/240Hz and hybrid-GPU laptops.
#[cfg(windows)]
fn query_live_primary_display_screen() -> Option<String> {
    const ENUM_CURRENT_SETTINGS: u32 = u32::MAX;
    #[link(name = "user32")]
    extern "system" {
        fn EnumDisplaySettingsW(
            device_name: *const u16,
            mode_num: u32,
            dev_mode: *mut DevModeW,
        ) -> i32;
    }

    let mut dm: DevModeW = unsafe { std::mem::zeroed() };
    dm.dm_size = std::mem::size_of::<DevModeW>() as u16;
    let ok = unsafe { EnumDisplaySettingsW(std::ptr::null(), ENUM_CURRENT_SETTINGS, &mut dm) };
    if ok != 0 && dm.dm_pels_width > 0 && dm.dm_pels_height > 0 {
        if dm.dm_display_frequency > 1 {
            return Some(format!(
                "{} x {} @ {}Hz",
                dm.dm_pels_width, dm.dm_pels_height, dm.dm_display_frequency
            ));
        }
        return Some(format!("{} x {}", dm.dm_pels_width, dm.dm_pels_height));
    }
    None
}

#[cfg(windows)]
fn collect_windows_profile() -> SystemProfile {
    let lan_ip = gather_physical_candidates(0)
        .into_iter()
        .find(|c| c.kind == 1)
        .map(|c| c.addr.split(':').next().unwrap_or(&c.addr).to_string())
        .unwrap_or_default();
    let live_screen = query_live_primary_display_screen().unwrap_or_default();

    // Single fast hidden PowerShell call using built-in .NET/WMI/System.Drawing (zero extra deps!)
    let ps_script = r#"
[Console]::OutputEncoding = [System.Text.Encoding]::UTF8
$ErrorActionPreference = 'SilentlyContinue'
$cpu = (Get-ItemProperty 'HKLM:\HARDWARE\DESCRIPTION\System\CentralProcessor\0').ProcessorNameString
if ($cpu) { $cpu = ($cpu -replace '\s+', ' ').Trim() }
$gpus = @(Get-CimInstance Win32_VideoController | Select-Object -ExpandProperty Name | Where-Object { $_ -and $_ -notmatch 'Virtual|Parsec|Oray|DisplayLink' })
$gpu = ($gpus | Where-Object { $_ -match 'NVIDIA|RTX|GTX|Radeon|RX' } | Select-Object -First 1)
if (-not $gpu) { $gpu = ($gpus | Select-Object -First 1) }
$cs = Get-CimInstance Win32_ComputerSystem
$rawRam = if ($cs.TotalPhysicalMemory) { [math]::Ceiling($cs.TotalPhysicalMemory / 1GB) } else { 0 }
$ram = if ($rawRam -ge 62 -and $rawRam -le 64) { 64 } elseif ($rawRam -ge 30 -and $rawRam -le 32) { 32 } elseif ($rawRam -ge 15 -and $rawRam -le 16) { 16 } elseif ($rawRam -ge 7 -and $rawRam -le 8) { 8 } else { [int]$rawRam }
$cv = Get-ItemProperty 'HKLM:\SOFTWARE\Microsoft\Windows NT\CurrentVersion'
$prod = if ([int]$cv.CurrentBuildNumber -ge 22000) { 'Windows 11' } else { 'Windows 10' }
$dispVer = if ($cv.DisplayVersion) { $cv.DisplayVersion } else { $cv.ReleaseId }
$osVer = "$prod $dispVer".Trim()

$wpB64 = ''
$wpPath = (Get-ItemProperty 'HKCU:\Control Panel\Desktop').WallPaper
if (-not $wpPath -or -not (Test-Path $wpPath)) {
  $wpPath = Join-Path $env:APPDATA 'Microsoft\Windows\Themes\TranscodedWallpaper'
}
if ($wpPath -and (Test-Path $wpPath)) {
  Add-Type -AssemblyName System.Drawing
  $src = [System.Drawing.Image]::FromFile($wpPath)
  $tw = 480; $th = 270
  $bmp = New-Object System.Drawing.Bitmap($tw, $th)
  $g = [System.Drawing.Graphics]::FromImage($bmp)
  $g.InterpolationMode = [System.Drawing.Drawing2D.InterpolationMode]::HighQualityBicubic
  $scale = [math]::Max($tw / $src.Width, $th / $src.Height)
  $sw = [int]($src.Width * $scale); $sh = [int]($src.Height * $scale)
  $ox = [int](($tw - $sw) / 2); $oy = [int](($th - $sh) / 2)
  $g.DrawImage($src, $ox, $oy, $sw, $sh)
  $ms = New-Object System.IO.MemoryStream
  $codec = [System.Drawing.Imaging.ImageCodecInfo]::GetImageEncoders() | Where-Object { $_.MimeType -eq 'image/jpeg' } | Select-Object -First 1
  $ep = New-Object System.Drawing.Imaging.EncoderParameters(1)
  $ep.Param[0] = New-Object System.Drawing.Imaging.EncoderParameter([System.Drawing.Imaging.Encoder]::Quality, [long]68)
  $bmp.Save($ms, $codec, $ep)
  $wpB64 = 'data:image/jpeg;base64,' + [Convert]::ToBase64String($ms.ToArray())
  $g.Dispose(); $bmp.Dispose(); $src.Dispose(); $ms.Dispose()
}
@{ cpu = "$cpu"; gpu = "$gpu"; ram_gb = $ram; os_version = "$osVer"; wallpaper_b64 = "$wpB64" } | ConvertTo-Json -Compress
"#;

    let mut cmd = Command::new("powershell");
    cmd.creation_flags(CREATE_NO_WINDOW);
    cmd.args(["-NoProfile", "-NonInteractive", "-WindowStyle", "Hidden", "-Command", ps_script]);
    if let Ok(out) = cmd.output() {
        if out.status.success() {
            if let Ok(v) = serde_json::from_slice::<serde_json::Value>(&out.stdout) {
                return SystemProfile {
                    cpu: v["cpu"].as_str().unwrap_or("").to_string(),
                    gpu: v["gpu"].as_str().unwrap_or("").to_string(),
                    ram_gb: v["ram_gb"].as_u64().unwrap_or(0) as u32,
                    os_version: v["os_version"].as_str().unwrap_or("Windows").to_string(),
                    screen: live_screen,
                    lan_ip,
                    wallpaper_b64: v["wallpaper_b64"].as_str().unwrap_or("").to_string(),
                };
            }
        }
    }
    SystemProfile {
        cpu: String::new(),
        gpu: String::new(),
        ram_gb: 0,
        os_version: "Windows".into(),
        screen: live_screen,
        lan_ip,
        wallpaper_b64: String::new(),
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
struct InstalledDesktopApp {
    name: String,
    target: String,
    icon: String,
}

#[cfg(windows)]
static CACHED_APPS: std::sync::OnceLock<Vec<InstalledDesktopApp>> = std::sync::OnceLock::new();

#[cfg(windows)]
fn scan_windows_desktop_apps() -> Vec<InstalledDesktopApp> {
    use std::os::windows::process::CommandExt;
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    let ps = r#"
$ErrorActionPreference = 'SilentlyContinue'
Add-Type -AssemblyName System.Drawing
$wsh = New-Object -ComObject WScript.Shell
$roots = @(
  "$env:ProgramData\Microsoft\Windows\Start Menu\Programs",
  "$env:APPDATA\Microsoft\Windows\Start Menu\Programs",
  [Environment]::GetFolderPath('Desktop'),
  [Environment]::GetFolderPath('CommonDesktopDirectory')
) | Where-Object { $_ -and (Test-Path $_) }
$seen = @{}
$items = New-Object System.Collections.ArrayList
foreach ($root in $roots) {
  Get-ChildItem -Path $root -Filter '*.lnk' -Recurse -ErrorAction SilentlyContinue | ForEach-Object {
    $name = [IO.Path]::GetFileNameWithoutExtension($_.Name).Trim()
    if (-not $name -or $name -match '(?i)(uninstall|卸载|readme|help|manual|website|license|documentation|changelog)') { return }
    $key = $name.ToLowerInvariant()
    if ($seen.ContainsKey($key)) { return }
    try {
      $sc = $wsh.CreateShortcut($_.FullName)
      $target = $sc.TargetPath
      if (-not $target -or -not (Test-Path $target)) { return }
      if (-not ($target.ToLowerInvariant().EndsWith('.exe'))) { return }
      $seen[$key] = $true
      $iconB64 = ''
      try {
        $ico = [System.Drawing.Icon]::ExtractAssociatedIcon($target)
        if ($ico) {
          $bmp = New-Object System.Drawing.Bitmap(32, 32)
          $g = [System.Drawing.Graphics]::FromImage($bmp)
          $g.InterpolationMode = [System.Drawing.Drawing2D.InterpolationMode]::HighQualityBicubic
          $g.DrawImage($ico.ToBitmap(), 0, 0, 32, 32)
          $g.Dispose()
          $ms = New-Object System.IO.MemoryStream
          $bmp.Save($ms, [System.Drawing.Imaging.ImageFormat]::Png)
          $b64 = [Convert]::ToBase64String($ms.ToArray())
          if ($b64.Length -le 7600) { $iconB64 = 'data:image/png;base64,' + $b64 }
          $ms.Dispose(); $bmp.Dispose(); $ico.Dispose()
        }
      } catch {}
      [void]$items.Add([PSCustomObject]@{ name = $name; target = $target; icon = $iconB64 })
    } catch {}
  }
}
$sorted = $items | Sort-Object name | Select-Object -First 80
[Console]::OutputEncoding = [System.Text.Encoding]::UTF8
ConvertTo-Json -InputObject @($sorted) -Compress
"#;
    let out = Command::new("powershell.exe")
        .args(["-NoProfile", "-NonInteractive", "-WindowStyle", "Hidden", "-Command", ps])
        .creation_flags(CREATE_NO_WINDOW)
        .output();
    if let Ok(o) = out {
        if o.status.success() {
            let txt = String::from_utf8_lossy(&o.stdout);
            let trimmed = txt.trim();
            if let Ok(apps) = serde_json::from_str::<Vec<InstalledDesktopApp>>(trimmed) {
                return apps;
            }
        }
    }
    Vec::new()
}

#[tauri::command]
async fn list_installed_desktop_apps() -> Vec<InstalledDesktopApp> {
    #[cfg(windows)]
    {
        return tauri::async_runtime::spawn_blocking(|| {
            CACHED_APPS.get_or_init(scan_windows_desktop_apps).clone()
        })
        .await
        .unwrap_or_default();
    }
    #[cfg(not(windows))]
    {
        Vec::new()
    }
}

#[tauri::command]
fn launch_local_desktop_app(target: String) -> Result<(), String> {
    let trimmed = target.trim();
    if trimmed.is_empty() || trimmed.len() > 260 {
        return Err("无效的应用路径".into());
    }
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        let path = std::path::Path::new(trimmed);
        if path.exists() {
            Command::new(path)
                .spawn()
                .map_err(|e| format!("启动应用失败: {e}"))?;
            return Ok(());
        }
        Command::new("cmd.exe")
            .args(["/C", "start", "", trimmed])
            .creation_flags(CREATE_NO_WINDOW)
            .spawn()
            .map_err(|e| format!("启动应用失败: {e}"))?;
        Ok(())
    }
    #[cfg(not(windows))]
    {
        let _ = trimmed;
        Err("当前系统暂不支持直接启动桌面应用".into())
    }
}

#[tauri::command]
async fn get_system_profile() -> SystemProfile {
    #[cfg(windows)]
    {
        return tauri::async_runtime::spawn_blocking(|| {
            let mut profile = CACHED_PROFILE.get_or_init(collect_windows_profile).clone();
            if let Some(live_screen) = query_live_primary_display_screen() {
                profile.screen = live_screen;
            }
            profile
        })
        .await
        .unwrap_or_else(|_| SystemProfile {
            cpu: String::new(),
            gpu: String::new(),
            ram_gb: 0,
            os_version: "Windows".into(),
            screen: query_live_primary_display_screen().unwrap_or_default(),
            lan_ip: String::new(),
            wallpaper_b64: String::new(),
        });
    }
    #[cfg(not(windows))]
    {
        SystemProfile {
            cpu: String::new(),
            gpu: String::new(),
            ram_gb: 0,
            os_version: std::env::consts::OS.to_string(),
            screen: String::new(),
            lan_ip: String::new(),
            wallpaper_b64: String::new(),
        }
    }
}

#[tauri::command]
fn get_local_device_info(state: State<'_, AppState>) -> LocalDeviceInfo {
    let hostname = std::env::var("COMPUTERNAME")
        .or_else(|_| std::env::var("HOSTNAME"))
        .unwrap_or_else(|_| "Windows-PC".into());
    let lan_ips: Vec<String> = gather_physical_candidates(0)
        .into_iter()
        .filter(|c| c.kind == 1) // CandidateKind::LanIpv4
        .map(|c| c.addr.split(':').next().unwrap_or(&c.addr).to_string())
        .collect();

    LocalDeviceInfo {
        device_id: state.identity.device_id.clone(),
        hostname,
        os_name: std::env::consts::OS.to_string(),
        lan_ips,
        identity_path: state.identity_path.to_string_lossy().into_owned(),
        host_running: is_child_alive(&state.host_proc) || query_host_service_status().running,
        local_hub_running: is_child_alive(&state.hub_proc),
        assist_code: lock_unpoisoned(&state.assist_code).clone(),
        prevent_sleep: *lock_unpoisoned(&state.prevent_sleep),
    }
}

#[tauri::command]
fn refresh_assist_code(state: State<'_, AppState>) -> String {
    let next = qlink_advanced::assist_auth::generate_random_code();
    *lock_unpoisoned(&state.assist_code) = next.clone();
    persist_assist_code(&next);
    next
}

#[tauri::command]
fn set_assist_code(state: State<'_, AppState>, code: String) -> Result<String, String> {
    let cleaned = validate_assist_code(&code)?;
    *lock_unpoisoned(&state.assist_code) = cleaned.clone();
    persist_assist_code(&cleaned);
    Ok(cleaned)
}

fn assist_code_path() -> PathBuf {
    default_identity_path().with_file_name("assist-code.txt")
}

/// Loads the persisted assistance code so it survives restarts and app updates
/// (stored next to the device identity in the per-user config dir, not in the
/// install dir or WebView storage, both of which can be wiped by an updater).
fn load_or_create_assist_code() -> String {
    let path = assist_code_path();
    if let Ok(raw) = std::fs::read_to_string(&path) {
        if let Ok(code) = validate_assist_code(&raw) {
            return code;
        }
    }
    let code = qlink_advanced::assist_auth::generate_random_code();
    persist_assist_code(&code);
    code
}

fn persist_assist_code(code: &str) {
    let path = assist_code_path();
    if let Some(dir) = path.parent() {
        let _ = std::fs::create_dir_all(dir);
    }
    let tmp = path.with_extension("tmp");
    if std::fs::write(&tmp, code).is_ok() {
        let _ = std::fs::rename(&tmp, &path);
    }
}

fn validate_ws_url(url: &str) -> Result<&str, String> {
    let trimmed = url.trim();
    if trimmed.len() > 512
        || !(trimmed.starts_with("ws://") || trimmed.starts_with("wss://"))
        || trimmed.chars().any(|c| c.is_control() || c.is_whitespace())
    {
        return Err("无效的服务器地址".into());
    }
    let after_scheme = trimmed
        .strip_prefix("wss://")
        .or_else(|| trimmed.strip_prefix("ws://"))
        .unwrap_or("");
    let host_part = after_scheme.split('/').next().unwrap_or("");
    if host_part.is_empty() || host_part.starts_with('-') {
        return Err("无效的服务器主机名".into());
    }
    Ok(trimmed)
}

fn validate_device_id(raw: &str) -> Result<String, String> {
    let cleaned = raw.trim();
    if cleaned.is_empty()
        || cleaned.len() > 64
        || cleaned.starts_with('-')
        || !cleaned
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
    {
        return Err("无效的设备 ID 格式".into());
    }
    Ok(cleaned.to_string())
}

fn validate_session_id(raw: &str) -> Result<String, String> {
    let cleaned = raw.trim();
    if cleaned.is_empty() {
        return Ok("main".to_string());
    }
    if cleaned.len() > 32
        || cleaned.starts_with('-')
        || !cleaned
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
    {
        return Err("无效的终端会话名称".into());
    }
    Ok(cleaned.to_string())
}

/// Accepts human formats such as `511-523` / ` 511 523 ` (the format produced by
/// `generate_random_code`) and returns the canonical form used for hashing:
/// dashes/whitespace stripped, ASCII uppercase, 4~16 alphanumerics.
fn validate_assist_code(raw: &str) -> Result<String, String> {
    if raw.len() > 64 {
        return Err("安全码需为 4~16 位字母或数字".into());
    }
    let cleaned = qlink_advanced::assist_auth::normalize_code(raw);
    if cleaned.len() < 4
        || cleaned.len() > 16
        || !cleaned.chars().all(|c| c.is_ascii_alphanumeric())
    {
        return Err("安全码需为 4~16 位字母或数字".into());
    }
    Ok(cleaned)
}

fn validate_optional_assist_code(raw: &Option<String>) -> Result<Option<String>, String> {
    match raw {
        Some(c) if !c.trim().is_empty() => Ok(Some(validate_assist_code(c)?)),
        _ => Ok(None),
    }
}

fn validate_forward_spec(spec: &str) -> Result<String, String> {
    let cleaned = spec.trim();
    if cleaned.is_empty()
        || cleaned.len() > 128
        || cleaned.starts_with('-')
        || cleaned.chars().any(|c| c.is_control() || c.is_whitespace())
    {
        return Err("无效的端口映射规则".into());
    }
    let parts: Vec<&str> = cleaned.split(':').collect();
    if parts.len() != 3 {
        return Err("端口映射规则格式应为 本地端口:远端主机:远端端口".into());
    }
    let local_port: u16 = parts[0]
        .parse()
        .map_err(|_| "无效的本地端口号".to_string())?;
    let remote_port: u16 = parts[2]
        .parse()
        .map_err(|_| "无效的远端端口号".to_string())?;
    if local_port == 0 || remote_port == 0 {
        return Err("端口号必须在 1~65535 之间".into());
    }
    let host = parts[1];
    if host.is_empty()
        || host.starts_with('-')
        || !host
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '.' || c == '-')
    {
        return Err("无效的远端映射主机地址".into());
    }
    Ok(cleaned.to_string())
}

fn validate_path_arg(raw: &str, label: &str) -> Result<String, String> {
    let cleaned = raw.trim();
    if cleaned.is_empty()
        || cleaned.len() > 1024
        || cleaned.starts_with('-')
        || cleaned.chars().any(|c| c.is_control())
    {
        return Err(format!("无效的{label}"));
    }
    Ok(cleaned.to_string())
}

fn validate_public_host(raw: &str) -> Result<String, String> {
    let cleaned = raw.trim();
    if cleaned.is_empty()
        || cleaned.len() > 253
        || cleaned.starts_with('-')
        || !cleaned
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | ':'))
    {
        return Err("无效的公网/局域网主机地址".into());
    }
    Ok(cleaned.to_string())
}

fn validate_mac_spec(raw: &str) -> Result<String, String> {
    let cleaned = raw.trim();
    if cleaned.is_empty()
        || cleaned.len() > 64
        || cleaned.starts_with('-')
        || cleaned.chars().any(|c| c.is_control() || c.is_whitespace())
    {
        return Err("无效的 MAC 地址格式".into());
    }
    let (mac_part, target_opt) = match cleaned.split_once('@') {
        Some((m, t)) => (m, Some(t)),
        None => (cleaned, None),
    };
    let octets: Vec<&str> = if mac_part.contains(':') {
        mac_part.split(':').collect()
    } else if mac_part.contains('-') {
        mac_part.split('-').collect()
    } else {
        return Err("MAC 地址应为 XX:XX:XX:XX:XX:XX 格式".into());
    };
    if octets.len() != 6
        || !octets
            .iter()
            .all(|o| o.len() == 2 && o.chars().all(|c| c.is_ascii_hexdigit()))
    {
        return Err("MAC 地址应为 6 组两位十六进制数".into());
    }
    if let Some(target) = target_opt {
        if target.is_empty()
            || !target
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | ':' | '-'))
        {
            return Err("无效的 WoL 目标地址".into());
        }
    }
    Ok(cleaned.to_string())
}

#[cfg(windows)]
static PREVENT_SLEEP_TX: std::sync::OnceLock<std::sync::mpsc::Sender<bool>> =
    std::sync::OnceLock::new();

#[cfg(windows)]
fn run_windows_prevent_sleep_loop(rx: std::sync::mpsc::Receiver<bool>) {
    use std::ffi::c_void;
    use std::sync::mpsc::RecvTimeoutError;

    const ES_CONTINUOUS: u32 = 0x8000_0000;
    const ES_SYSTEM_REQUIRED: u32 = 0x0000_0001;
    const POWER_REQUEST_CONTEXT_VERSION: u32 = 0;
    const POWER_REQUEST_CONTEXT_SIMPLE_STRING: u32 = 0x0000_0001;
    const POWER_REQUEST_SYSTEM_REQUIRED: i32 = 1;
    const POWER_REQUEST_EXECUTION_REQUIRED: i32 = 3;
    const INVALID_HANDLE: *mut c_void = (-1isize) as *mut c_void;

    #[repr(C)]
    #[derive(Copy, Clone)]
    #[allow(dead_code)]
    struct ReasonContextDetailed {
        localized_reason_module: *mut c_void,
        localized_reason_id: u32,
        reason_string_count: u32,
        reason_strings: *mut *mut u16,
    }

    #[repr(C)]
    #[allow(dead_code)]
    union ReasonContextUnion {
        detailed: ReasonContextDetailed,
        simple_reason_string: *mut u16,
    }

    #[repr(C)]
    struct ReasonContext {
        version: u32,
        flags: u32,
        reason: ReasonContextUnion,
    }

    type PowerCreateRequestFn = unsafe extern "system" fn(*const ReasonContext) -> *mut c_void;
    type PowerSetRequestFn = unsafe extern "system" fn(*mut c_void, i32) -> i32;
    type PowerClearRequestFn = unsafe extern "system" fn(*mut c_void, i32) -> i32;

    #[link(name = "kernel32")]
    extern "system" {
        fn SetThreadExecutionState(es_flags: u32) -> u32;
        fn GetModuleHandleW(lp_module_name: *const u16) -> *mut c_void;
        fn GetProcAddress(h_module: *mut c_void, lp_proc_name: *const u8) -> *const c_void;
        fn CloseHandle(h_object: *mut c_void) -> i32;
    }

    // Dynamically load kernel32 PowerRequest APIs so power assertions persist across S3 and S0ix.
    let (power_create, power_set, power_clear): (
        Option<PowerCreateRequestFn>,
        Option<PowerSetRequestFn>,
        Option<PowerClearRequestFn>,
    ) = unsafe {
        let k32_name: Vec<u16> = "kernel32.dll\0".encode_utf16().collect();
        let hmod = GetModuleHandleW(k32_name.as_ptr());
        if hmod.is_null() {
            (None, None, None)
        } else {
            let p_create = GetProcAddress(hmod, b"PowerCreateRequest\0".as_ptr());
            let p_set = GetProcAddress(hmod, b"PowerSetRequest\0".as_ptr());
            let p_clear = GetProcAddress(hmod, b"PowerClearRequest\0".as_ptr());
            (
                if p_create.is_null() {
                    None
                } else {
                    Some(std::mem::transmute::<*const c_void, PowerCreateRequestFn>(
                        p_create,
                    ))
                },
                if p_set.is_null() {
                    None
                } else {
                    Some(std::mem::transmute::<*const c_void, PowerSetRequestFn>(
                        p_set,
                    ))
                },
                if p_clear.is_null() {
                    None
                } else {
                    Some(std::mem::transmute::<*const c_void, PowerClearRequestFn>(
                        p_clear,
                    ))
                },
            )
        }
    };

    let mut active = false;
    let mut power_req: *mut c_void = std::ptr::null_mut();
    let mut exec_req_set = false;
    let mut reason_utf16: Vec<u16> = "Qlink remote host keep-awake\0".encode_utf16().collect();

    let clear_power_req = |req: &mut *mut c_void, exec_set: &mut bool| {
        if !req.is_null() && *req != INVALID_HANDLE {
            unsafe {
                if let Some(clear_fn) = power_clear {
                    let _ = clear_fn(*req, POWER_REQUEST_SYSTEM_REQUIRED);
                    if *exec_set {
                        let _ = clear_fn(*req, POWER_REQUEST_EXECUTION_REQUIRED);
                    }
                }
                let _ = CloseHandle(*req);
            }
        }
        *req = std::ptr::null_mut();
        *exec_set = false;
    };

    let apply_state = |enable: bool,
                       active_flag: &mut bool,
                       req: &mut *mut c_void,
                       exec_set: &mut bool,
                       reason_buf: &mut Vec<u16>| {
        if enable {
            unsafe {
                let _ = SetThreadExecutionState(ES_CONTINUOUS | ES_SYSTEM_REQUIRED);
            }
            if !*active_flag {
                if let (Some(create_fn), Some(set_fn)) = (power_create, power_set) {
                    let ctx = ReasonContext {
                        version: POWER_REQUEST_CONTEXT_VERSION,
                        flags: POWER_REQUEST_CONTEXT_SIMPLE_STRING,
                        reason: ReasonContextUnion {
                            simple_reason_string: reason_buf.as_mut_ptr(),
                        },
                    };
                    unsafe {
                        let h = create_fn(&ctx);
                        if !h.is_null() && h != INVALID_HANDLE {
                            let _ = set_fn(h, POWER_REQUEST_SYSTEM_REQUIRED);
                            *exec_set = set_fn(h, POWER_REQUEST_EXECUTION_REQUIRED) != 0;
                            *req = h;
                        }
                    }
                }
            }
            *active_flag = true;
        } else {
            if *active_flag || !req.is_null() {
                clear_power_req(req, exec_set);
                unsafe {
                    let _ = SetThreadExecutionState(ES_CONTINUOUS);
                }
            }
            *active_flag = false;
        }
    };

    loop {
        let next_msg = if active {
            match rx.recv_timeout(Duration::from_secs(30)) {
                Ok(v) => Some(v),
                Err(RecvTimeoutError::Timeout) => {
                    unsafe {
                        let _ = SetThreadExecutionState(ES_CONTINUOUS | ES_SYSTEM_REQUIRED);
                    }
                    continue;
                }
                Err(RecvTimeoutError::Disconnected) => None,
            }
        } else {
            rx.recv().ok()
        };
        match next_msg {
            Some(enable) => apply_state(
                enable,
                &mut active,
                &mut power_req,
                &mut exec_req_set,
                &mut reason_utf16,
            ),
            None => {
                apply_state(
                    false,
                    &mut active,
                    &mut power_req,
                    &mut exec_req_set,
                    &mut reason_utf16,
                );
                break;
            }
        }
    }
}

fn prevent_sleep_pref_path() -> PathBuf {
    directories::ProjectDirs::from("io", "qlink", APP_DIR_NAME)
        .map(|p| p.data_local_dir().join("prevent-sleep.json"))
        .unwrap_or_else(|| std::env::temp_dir().join("qlink-prevent-sleep.json"))
}

fn load_prevent_sleep_pref() -> bool {
    let path = prevent_sleep_pref_path();
    std::fs::read_to_string(&path)
        .ok()
        .and_then(|raw| serde_json::from_str::<bool>(raw.trim()).ok())
        .unwrap_or(true)
}

fn save_prevent_sleep_pref(enabled: bool) {
    let path = prevent_sleep_pref_path();
    if let Some(parent) = path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    let _ = std::fs::write(&path, if enabled { "true" } else { "false" });
}

fn apply_windows_prevent_sleep(enabled: bool) {
    #[cfg(windows)]
    {
        if !enabled {
            if let Some(tx) = PREVENT_SLEEP_TX.get() {
                let _ = tx.send(false);
            }
            return;
        }
        let tx = PREVENT_SLEEP_TX.get_or_init(|| {
            let (tx, rx) = std::sync::mpsc::channel::<bool>();
            let _ = std::thread::Builder::new()
                .name("qlink-prevent-sleep".into())
                .spawn(move || run_windows_prevent_sleep_loop(rx));
            tx
        });
        let _ = tx.send(true);
    }
    #[cfg(not(windows))]
    {
        let _ = enabled;
    }
}

#[tauri::command]
fn set_prevent_sleep(state: State<'_, AppState>, enabled: bool) -> Result<bool, String> {
    apply_windows_prevent_sleep(enabled);
    *lock_unpoisoned(&state.prevent_sleep) = enabled;
    save_prevent_sleep_pref(enabled);
    Ok(enabled)
}

fn validate_close_action_value(raw: &str) -> Result<&'static str, String> {
    match raw.trim() {
        "minimize" => Ok("minimize"),
        "quit" => Ok("quit"),
        _ => Err("无效的窗口关闭策略".into()),
    }
}

#[tauri::command]
fn set_close_action(state: State<'_, AppState>, action: String) -> Result<(), String> {
    let valid = validate_close_action_value(&action)?;
    *lock_unpoisoned(&state.close_action) = valid.to_string();
    Ok(())
}

fn parse_validated_proxy_host_port(url: &str) -> Result<(String, u16), String> {
    let cleaned = url.trim();
    if cleaned.is_empty()
        || cleaned.len() > 384
        || cleaned.chars().any(|c| c.is_control() || c.is_whitespace())
    {
        return Err("无效的代理地址格式".into());
    }
    let rest = cleaned
        .strip_prefix("http://")
        .or_else(|| cleaned.strip_prefix("socks5://"))
        .ok_or_else(|| "代理仅支持 http:// 或 socks5:// 协议".to_string())?;
    let host_port = match rest.rfind('@') {
        Some(idx) => &rest[idx + 1..],
        None => rest,
    };
    let host_port = host_port.split('/').next().unwrap_or(host_port);
    let (host, port_s) = if let Some(stripped) = host_port.strip_prefix('[') {
        let end = stripped
            .find("]:")
            .ok_or_else(|| "IPv6 代理地址需包含端口".to_string())?;
        (&stripped[..end], &stripped[end + 2..])
    } else {
        host_port
            .rsplit_once(':')
            .ok_or_else(|| "代理地址需包含端口".to_string())?
    };
    if host.is_empty()
        || host.len() > 253
        || host.starts_with('-')
        || !host
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | ':'))
    {
        return Err("代理主机名包含非法字符".into());
    }
    let port: u16 = port_s.parse().map_err(|_| "代理端口无效".to_string())?;
    if port == 0 {
        return Err("代理端口不能为 0".into());
    }
    Ok((host.to_string(), port))
}

fn validate_optional_proxy_url(raw: &Option<String>) -> Result<Option<String>, String> {
    match raw {
        None => Ok(None),
        Some(s) if s.trim().is_empty() => Ok(None),
        Some(s) => {
            let _ = parse_validated_proxy_host_port(s)?;
            Ok(Some(s.trim().to_string()))
        }
    }
}

fn validate_optional_keymap_json(raw: &Option<String>) -> Result<Option<String>, String> {
    match raw {
        None => Ok(None),
        Some(s) if s.trim().is_empty() => Ok(None),
        Some(s) => {
            let trimmed = s.trim();
            if trimmed.len() > 16_384 || trimmed.contains('\0') {
                return Err("快捷键配置体积或字符非法".into());
            }
            let val: serde_json::Value =
                serde_json::from_str(trimmed).map_err(|_| "快捷键配置 JSON 无效".to_string())?;
            if !val.is_object() {
                return Err("快捷键配置根节点必须为对象".into());
            }
            Ok(Some(trimmed.to_string()))
        }
    }
}

fn ensure_safe_user_folder(raw: &str) -> Result<PathBuf, String> {
    let pb = validate_local_folder_for_open(raw)?;
    if !pb.exists() {
        let lower = pb.to_string_lossy().replace('/', "\\").to_ascii_lowercase();
        if lower.starts_with(r"c:\windows")
            || lower.starts_with(r"c:\program files")
            || lower.starts_with(r"c:\system volume information")
        {
            return Err("不允许在系统受保护目录下创建文件夹".into());
        }
        std::fs::create_dir_all(&pb).map_err(|e| format!("无法创建下载目录: {e}"))?;
    }
    Ok(pb)
}

#[tauri::command]
fn ensure_local_folder(path: String) -> Result<String, String> {
    let pb = ensure_safe_user_folder(&path)?;
    Ok(pb.to_string_lossy().into_owned())
}

#[tauri::command]
fn get_default_download_dir() -> String {
    let dir = directories::UserDirs::new()
        .and_then(|u| u.download_dir().map(|d| d.join("Qlink")))
        .unwrap_or_else(|| PathBuf::from(r"C:\Users\Public\Downloads\Qlink"));
    dir.to_string_lossy().into_owned()
}

fn validate_local_folder_for_open(raw: &str) -> Result<PathBuf, String> {
    let cleaned = raw.trim();
    if cleaned.is_empty()
        || cleaned.len() > 512
        || cleaned.starts_with('-')
        || cleaned.chars().any(|c| c.is_control())
    {
        return Err("无效的目录路径".into());
    }
    let lower = cleaned.to_ascii_lowercase();
    // Reject URI schemes & Windows shell namespace handlers
    if lower.contains("://")
        || lower.starts_with("shell:")
        || lower.starts_with("ms-")
        || lower.starts_with("\\\\")
    {
        return Err("不允许打开非本地目录路径".into());
    }
    let pb = PathBuf::from(cleaned);
    if !pb.is_absolute() {
        return Err("请输入绝对目录路径".into());
    }
    if pb
        .components()
        .any(|c| matches!(c, std::path::Component::ParentDir))
    {
        return Err("目录路径不允许包含上级跳转 (..)".into());
    }
    Ok(pb)
}

fn sanitize_remote_entry_name(name: &str) -> Option<String> {
    let trimmed = name.trim();
    if trimmed.is_empty()
        || trimmed == "."
        || trimmed == ".."
        || trimmed.contains('/')
        || trimmed.contains('\\')
        || trimmed.contains("..")
        || trimmed.chars().any(|c| c.is_control())
    {
        return None;
    }
    Some(trimmed.to_string())
}

#[tauri::command]
fn open_local_folder(path: String) -> Result<(), String> {
    let pb = ensure_safe_user_folder(&path)?;
    let canonical = pb
        .canonicalize()
        .map_err(|e| format!("无法解析目录路径: {e}"))?;
    if !canonical.is_dir() {
        return Err("目标路径不是文件夹".into());
    }
    // Strip Windows extended-length prefix \\?\ for explorer.exe
    let display_path = canonical.to_string_lossy();
    let explorer_target = display_path.strip_prefix(r"\\?\").unwrap_or(&display_path);
    #[cfg(windows)]
    {
        Command::new("explorer.exe")
            .arg(explorer_target)
            .spawn()
            .map_err(|e| format!("无法打开资源管理器: {e}"))?;
    }
    #[cfg(not(windows))]
    {
        let _ = explorer_target;
    }
    Ok(())
}

#[derive(serde::Serialize)]
struct LocalDirResult {
    path: String,
    entries: Vec<RemoteDirEntry>,
}

#[tauri::command]
fn list_local_dir(local_dir: String) -> Result<LocalDirResult, String> {
    let trimmed = local_dir.trim();
    if trimmed.contains('\0') || trimmed.chars().any(|c| c.is_control()) {
        return Err("本地目录路径包含非法字符".into());
    }

    let upper = trimmed.to_ascii_uppercase();
    if upper == "DRIVES" {
        let mut entries = Vec::new();
        #[cfg(windows)]
        {
            for letter in b'A'..=b'Z' {
                let root = format!("{}:\\", letter as char);
                if std::path::Path::new(&root).exists() {
                    entries.push(RemoteDirEntry {
                        name: root,
                        is_dir: true,
                        size: 0,
                    });
                }
            }
        }
        #[cfg(not(windows))]
        {
            entries.push(RemoteDirEntry {
                name: "/".into(),
                is_dir: true,
                size: 0,
            });
        }
        return Ok(LocalDirResult {
            path: "DRIVES".into(),
            entries,
        });
    }

    let target: PathBuf = match upper.as_str() {
        "" | "DOWNLOADS" => directories::UserDirs::new()
            .and_then(|u| u.download_dir().map(|p| p.to_path_buf()))
            .or_else(|| directories::UserDirs::new().map(|u| u.home_dir().to_path_buf()))
            .unwrap_or_else(|| PathBuf::from(".")),
        "DESKTOP" => directories::UserDirs::new()
            .and_then(|u| u.desktop_dir().map(|p| p.to_path_buf()))
            .or_else(|| directories::UserDirs::new().map(|u| u.home_dir().to_path_buf()))
            .unwrap_or_else(|| PathBuf::from(".")),
        "DOCUMENTS" => directories::UserDirs::new()
            .and_then(|u| u.document_dir().map(|p| p.to_path_buf()))
            .or_else(|| directories::UserDirs::new().map(|u| u.home_dir().to_path_buf()))
            .unwrap_or_else(|| PathBuf::from(".")),
        "~" | "HOME" => directories::UserDirs::new()
            .map(|u| u.home_dir().to_path_buf())
            .unwrap_or_else(|| PathBuf::from(".")),
        _ => validate_local_folder_for_open(trimmed)?,
    };

    if !target.exists() || !target.is_dir() {
        return Err(format!("目录不存在或无法访问：{}", target.to_string_lossy()));
    }

    let rd = std::fs::read_dir(&target).map_err(|e| format!("读取本地目录失败: {e}"))?;
    let mut entries = Vec::new();
    for item in rd.flatten() {
        let name = item.file_name().to_string_lossy().to_string();
        if name.is_empty() || name.starts_with("desktop.ini") {
            continue;
        }
        let meta = match item.metadata() {
            Ok(m) => m,
            Err(_) => continue,
        };
        entries.push(RemoteDirEntry {
            name,
            is_dir: meta.is_dir(),
            size: if meta.is_dir() { 0 } else { meta.len() },
        });
    }
    entries.sort_by(|a, b| {
        b.is_dir
            .cmp(&a.is_dir)
            .then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase()))
    });

    Ok(LocalDirResult {
        path: target.to_string_lossy().to_string(),
        entries,
    })
}

#[tauri::command]
async fn pick_local_files() -> Result<Vec<String>, String> {
    #[cfg(windows)]
    {
        tauri::async_runtime::spawn_blocking(|| {
            let ps = r#"
[Console]::OutputEncoding = [System.Text.Encoding]::UTF8
Add-Type -AssemblyName System.Windows.Forms
$dlg = New-Object System.Windows.Forms.OpenFileDialog
$dlg.Title = '选择要传输的文件'
$dlg.Multiselect = $true
$dlg.Filter = '所有文件 (*.*)|*.*'
if ($dlg.ShowDialog() -eq [System.Windows.Forms.DialogResult]::OK) {
  $dlg.FileNames | ConvertTo-Json -Compress
} else {
  '[]'
}
"#;
            let mut cmd = Command::new("powershell");
            cmd.creation_flags(CREATE_NO_WINDOW);
            cmd.args([
                "-NoProfile",
                "-NonInteractive",
                "-STA",
                "-WindowStyle",
                "Hidden",
                "-Command",
                ps,
            ]);
            let out = cmd.output().map_err(|e| format!("无法打开文件选择框: {e}"))?;
            if !out.status.success() {
                return Err("打开文件选择框失败".into());
            }
            let text = String::from_utf8_lossy(&out.stdout).trim().to_string();
            if text.is_empty() || text == "[]" {
                return Ok(Vec::new());
            }
            if let Ok(arr) = serde_json::from_str::<Vec<String>>(&text) {
                Ok(arr)
            } else if let Ok(single) = serde_json::from_str::<String>(&text) {
                Ok(vec![single])
            } else {
                Ok(Vec::new())
            }
        })
        .await
        .map_err(|e| format!("文件选择任务异常: {e}"))?
    }
    #[cfg(not(windows))]
    {
        Ok(Vec::new())
    }
}

#[tauri::command]
async fn get_local_mac_addresses() -> Vec<String> {
    #[cfg(windows)]
    {
        tauri::async_runtime::spawn_blocking(|| {
            let ps = r#"[Console]::OutputEncoding=[System.Text.Encoding]::UTF8; @(Get-NetAdapter -Physical -ErrorAction SilentlyContinue | Where-Object { $_.MacAddress } | ForEach-Object { "$($_.Name)|$($_.MacAddress -replace '-',':')|$($_.Status)" }) -join "`n""#;
            let mut cmd = Command::new("powershell");
            cmd.creation_flags(CREATE_NO_WINDOW);
            cmd.args(["-NoProfile", "-NonInteractive", "-WindowStyle", "Hidden", "-Command", ps]);
            if let Ok(out) = cmd.output() {
                if out.status.success() {
                    return String::from_utf8_lossy(&out.stdout)
                        .lines()
                        .map(|s| s.trim().to_string())
                        .filter(|s| !s.is_empty())
                        .collect();
                }
            }
            Vec::new()
        })
        .await
        .unwrap_or_default()
    }
    #[cfg(not(windows))]
    {
        Vec::new()
    }
}

#[tauri::command]
fn hide_to_tray(window: tauri::WebviewWindow) {
    let _ = window.set_skip_taskbar(true);
    let _ = window.hide();
}

#[tauri::command]
fn toggle_window_visibility(app: AppHandle) -> Result<bool, String> {
    if let Some(win) = app.get_webview_window("main") {
        let visible = win.is_visible().unwrap_or(true);
        if visible {
            let _ = win.set_skip_taskbar(true);
            win.hide().map_err(|e| format!("隐藏窗口失败: {e}"))?;
            return Ok(false);
        } else {
            show_and_focus_main_window(&app);
            return Ok(true);
        }
    }
    Ok(true)
}

#[cfg_attr(not(windows), allow(dead_code))]
fn escape_xml_text(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len() + 16);
    for ch in raw.chars() {
        match ch {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&apos;"),
            _ => out.push(ch),
        }
    }
    out
}

#[cfg_attr(not(windows), allow(dead_code))]
fn build_autostart_task_xml(exe_path: &std::path::Path) -> String {
    let escaped_exe = escape_xml_text(&exe_path.to_string_lossy());
    format!(
        concat!(
            "<?xml version=\"1.0\" encoding=\"UTF-16\"?>\r\n",
            "<Task version=\"1.2\" xmlns=\"http://schemas.microsoft.com/windows/2004/02/mit/task\">\r\n",
            "  <Triggers>\r\n",
            "    <LogonTrigger>\r\n",
            "      <Enabled>true</Enabled>\r\n",
            "    </LogonTrigger>\r\n",
            "  </Triggers>\r\n",
            "  <Principals>\r\n",
            "    <Principal id=\"Author\">\r\n",
            "      <LogonType>InteractiveToken</LogonType>\r\n",
            "      <RunLevel>HighestAvailable</RunLevel>\r\n",
            "    </Principal>\r\n",
            "  </Principals>\r\n",
            "  <Settings>\r\n",
            "    <MultipleInstancesPolicy>IgnoreNew</MultipleInstancesPolicy>\r\n",
            "    <DisallowStartIfOnBatteries>false</DisallowStartIfOnBatteries>\r\n",
            "    <StopIfGoingOnBatteries>false</StopIfGoingOnBatteries>\r\n",
            "    <AllowHardTerminate>true</AllowHardTerminate>\r\n",
            "    <StartWhenAvailable>true</StartWhenAvailable>\r\n",
            "    <RunOnlyIfNetworkAvailable>false</RunOnlyIfNetworkAvailable>\r\n",
            "    <AllowStartOnDemand>true</AllowStartOnDemand>\r\n",
            "    <Enabled>true</Enabled>\r\n",
            "    <Hidden>false</Hidden>\r\n",
            "    <ExecutionTimeLimit>PT0S</ExecutionTimeLimit>\r\n",
            "  </Settings>\r\n",
            "  <Actions Context=\"Author\">\r\n",
            "    <Exec>\r\n",
            "      <Command>{}</Command>\r\n",
            "      <Arguments>--autostart</Arguments>\r\n",
            "    </Exec>\r\n",
            "  </Actions>\r\n",
            "</Task>\r\n"
        ),
        escaped_exe
    )
}

#[cfg_attr(not(windows), allow(dead_code))]
fn encode_utf16le_with_bom(text: &str) -> Vec<u8> {
    let mut out = Vec::with_capacity(2 + text.len() * 2);
    out.extend_from_slice(&[0xFF, 0xFE]);
    for unit in text.encode_utf16() {
        out.extend_from_slice(&unit.to_le_bytes());
    }
    out
}

#[cfg_attr(not(windows), allow(dead_code))]
fn decode_schtasks_output(bytes: &[u8]) -> String {
    if bytes.len() >= 2 && bytes[0] == 0xFF && bytes[1] == 0xFE {
        let units: Vec<u16> = bytes[2..]
            .chunks_exact(2)
            .map(|c| u16::from_le_bytes([c[0], c[1]]))
            .collect();
        return String::from_utf16_lossy(&units);
    }
    if bytes.len() >= 4 && bytes[1] == 0 && bytes[3] == 0 {
        let units: Vec<u16> = bytes
            .chunks_exact(2)
            .map(|c| u16::from_le_bytes([c[0], c[1]]))
            .collect();
        return String::from_utf16_lossy(&units);
    }
    String::from_utf8_lossy(bytes).into_owned()
}

#[cfg_attr(not(windows), allow(dead_code))]
fn is_autostart_xml_disabled(xml: &str) -> bool {
    xml.to_ascii_lowercase().contains("<enabled>false</enabled>")
}

#[cfg_attr(not(windows), allow(dead_code))]
fn autostart_xml_needs_upgrade(xml: &str) -> bool {
    xml.contains("DisallowStartIfOnBatteries>true")
        || xml.contains("StopIfGoingOnBatteries>true")
        || xml.contains("PT72H")
        || !xml.contains("--autostart")
}

#[tauri::command]
fn get_autostart() -> bool {
    #[cfg(windows)]
    {
        let mut task_cmd = Command::new("schtasks");
        task_cmd.creation_flags(CREATE_NO_WINDOW);
        task_cmd.args(["/Query", "/TN", AUTOSTART_TASK_NAME, "/XML"]);
        if let Ok(out) = task_cmd.output() {
            if out.status.success() {
                let xml = decode_schtasks_output(&out.stdout);
                return !is_autostart_xml_disabled(&xml);
            }
        }
        false
    }
    #[cfg(not(windows))]
    {
        false
    }
}

#[tauri::command]
fn set_autostart(enabled: bool) -> Result<(), String> {
    #[cfg(windows)]
    {
        // Always clean legacy HKCU\Run entry first (Windows silently blocks requireAdministrator exes in HKCU\Run).
        let mut del_reg = Command::new("reg");
        del_reg.creation_flags(CREATE_NO_WINDOW);
        del_reg.args([
            "delete",
            r"HKCU\Software\Microsoft\Windows\CurrentVersion\Run",
            "/v",
            AUTOSTART_REG_VALUE,
            "/f",
        ]);
        let _ = del_reg.output();

        if enabled {
            let exe = std::env::current_exe().map_err(|e| format!("无法获取程序路径: {e}"))?;
            let xml = build_autostart_task_xml(&exe);
            let xml_bytes = encode_utf16le_with_bom(&xml);
            let stamp = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0);
            let tmp_xml = std::env::temp_dir().join(format!(
                "qlink-autostart-{}-{}.xml",
                std::process::id(),
                stamp
            ));
            std::fs::write(&tmp_xml, &xml_bytes)
                .map_err(|e| format!("写入开机启动任务配置失败: {e}"))?;

            let mut task_cmd = Command::new("schtasks");
            task_cmd.creation_flags(CREATE_NO_WINDOW);
            task_cmd
                .arg("/Create")
                .arg("/TN")
                .arg(AUTOSTART_TASK_NAME)
                .arg("/XML")
                .arg(&tmp_xml)
                .arg("/F");
            let task_res = task_cmd.output();
            let _ = std::fs::remove_file(&tmp_xml);

            let task_out =
                task_res.map_err(|e| format!("创建高权限开机启动任务失败: {e}"))?;
            if !task_out.status.success() {
                return Err(format_command_failure(
                    &task_out,
                    "创建高权限开机启动任务失败（请以管理员权限运行后重试）",
                ));
            }
        } else {
            let mut del_task = Command::new("schtasks");
            del_task.creation_flags(CREATE_NO_WINDOW);
            del_task.args(["/Delete", "/TN", AUTOSTART_TASK_NAME, "/F"]);
            let _ = del_task.output();
        }
        Ok(())
    }
    #[cfg(not(windows))]
    {
        let _ = enabled;
        Ok(())
    }
}

/// Automatically upgrades an existing legacy `QlinkAutoStart` task/Run entry (missing `--autostart`,
/// battery-restricted, or 72h-limited) in place to the standard Task Scheduler v1.2 XML definition.
fn ensure_autostart_uses_silent_flag() {
    #[cfg(windows)]
    {
        let mut q = Command::new("schtasks");
        q.creation_flags(CREATE_NO_WINDOW);
        q.args(["/Query", "/TN", AUTOSTART_TASK_NAME, "/XML"]);
        if let Ok(out) = q.output() {
            if out.status.success() {
                let xml = decode_schtasks_output(&out.stdout);
                if !is_autostart_xml_disabled(&xml) && autostart_xml_needs_upgrade(&xml) {
                    let _ = set_autostart(true);
                }
                return;
            }
        }
        let mut r = Command::new("reg");
        r.creation_flags(CREATE_NO_WINDOW);
        r.args([
            "query",
            r"HKCU\Software\Microsoft\Windows\CurrentVersion\Run",
            "/v",
            AUTOSTART_REG_VALUE,
        ]);
        if let Ok(out) = r.output() {
            if out.status.success() {
                let _ = set_autostart(true);
            }
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
struct PersistedAuthSession {
    token: String,
    user: serde_json::Value,
    #[serde(default)]
    hub_http: String,
    #[serde(default)]
    saved_at_unix: u64,
}

fn auth_session_store_path() -> PathBuf {
    directories::ProjectDirs::from("io", "qlink", APP_DIR_NAME)
        .map(|p| p.data_local_dir().join("auth-session.dpapi"))
        .unwrap_or_else(|| std::env::temp_dir().join("qlink-auth-session.dpapi"))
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
        fn CryptProtectData(
            p_data_in: *const DataBlob,
            sz_data_descr: *const u16,
            p_optional_entropy: *const DataBlob,
            pv_reserved: *mut c_void,
            p_prompt_struct: *const c_void,
            dw_flags: u32,
            p_data_out: *mut DataBlob,
        ) -> i32;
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

    pub fn protect(plain: &[u8]) -> Result<Vec<u8>, String> {
        let mut input = plain.to_vec();
        let in_blob = DataBlob {
            cb_data: u32::try_from(input.len()).map_err(|_| "payload too large".to_string())?,
            pb_data: input.as_mut_ptr(),
        };
        let mut out_blob = DataBlob {
            cb_data: 0,
            pb_data: std::ptr::null_mut(),
        };
        let ok = unsafe {
            CryptProtectData(
                &in_blob,
                std::ptr::null(),
                std::ptr::null(),
                std::ptr::null_mut(),
                std::ptr::null(),
                CRYPTPROTECT_UI_FORBIDDEN,
                &mut out_blob,
            )
        };
        if ok == 0 || out_blob.pb_data.is_null() {
            return Err("DPAPI CryptProtectData failed".into());
        }
        let result = unsafe {
            std::slice::from_raw_parts(out_blob.pb_data, out_blob.cb_data as usize).to_vec()
        };
        unsafe {
            LocalFree(out_blob.pb_data as *mut c_void);
        }
        Ok(result)
    }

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
            std::slice::from_raw_parts(out_blob.pb_data, out_blob.cb_data as usize).to_vec()
        };
        unsafe {
            LocalFree(out_blob.pb_data as *mut c_void);
        }
        Ok(result)
    }
}

#[tauri::command]
fn save_auth_session(
    token: String,
    user: serde_json::Value,
    hub_http: Option<String>,
) -> Result<(), String> {
    let trimmed = token.trim();
    if trimmed.is_empty() {
        return clear_auth_session();
    }
    let path = auth_session_store_path();
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).map_err(|e| format!("创建登录态目录失败: {e}"))?;
    }
    let record = PersistedAuthSession {
        token: trimmed.to_string(),
        user,
        hub_http: hub_http.unwrap_or_default(),
        saved_at_unix: std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_secs(),
    };
    let plain = serde_json::to_vec(&record).map_err(|e| format!("序列化登录态失败: {e}"))?;
    #[cfg(windows)]
    let stored = win_dpapi::protect(&plain)?;
    #[cfg(not(windows))]
    let stored = plain;
    let tmp = path.with_extension("dpapi.tmp");
    {
        let mut f = std::fs::File::create(&tmp).map_err(|e| format!("写入登录态失败: {e}"))?;
        f.write_all(&stored).map_err(|e| format!("写入登录态失败: {e}"))?;
        let _ = f.sync_all();
    }
    if std::fs::rename(&tmp, &path).is_err() {
        let _ = std::fs::remove_file(&path);
        std::fs::rename(&tmp, &path).map_err(|e| format!("落盘登录态失败: {e}"))?;
    }
    Ok(())
}

#[tauri::command]
fn load_auth_session() -> Option<PersistedAuthSession> {
    let path = auth_session_store_path();
    let raw = std::fs::read(&path).ok()?;
    if raw.is_empty() {
        return None;
    }
    #[cfg(windows)]
    let plain = win_dpapi::unprotect(&raw).ok()?;
    #[cfg(not(windows))]
    let plain = raw;
    let parsed: PersistedAuthSession = serde_json::from_slice(&plain).ok()?;
    if parsed.token.trim().is_empty() {
        return None;
    }
    Some(parsed)
}

#[tauri::command]
fn clear_auth_session() -> Result<(), String> {
    let path = auth_session_store_path();
    let _ = std::fs::remove_file(&path);
    let _ = std::fs::remove_file(path.with_extension("dpapi.tmp"));
    Ok(())
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
struct PersistedDeviceUnlockEntry {
    #[serde(default)]
    enabled: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    password_dpapi_b64: Option<String>,
}

#[derive(Clone, Debug, Serialize)]
struct DeviceUnlockConfigResponse {
    enabled: bool,
    has_password: bool,
}

static DEVICE_UNLOCK_IO_LOCK: Mutex<()> = Mutex::new(());

fn device_unlock_store_path() -> PathBuf {
    // Shared with `crates/qlink-viewer-win` (`%LOCALAPPDATA%\qlink\Qlink\data\device_unlock.json`).
    directories::ProjectDirs::from("io", "qlink", "Qlink")
        .map(|d| d.data_local_dir().join("device_unlock.json"))
        .unwrap_or_else(|| std::env::temp_dir().join("qlink-device-unlock.json"))
}

fn load_device_unlock_map(
    path: &std::path::Path,
) -> std::collections::BTreeMap<String, PersistedDeviceUnlockEntry> {
    std::fs::read_to_string(path)
        .ok()
        .and_then(|raw| serde_json::from_str(&raw).ok())
        .unwrap_or_default()
}

fn get_device_unlock_config_at(
    path: &std::path::Path,
    device_id: &str,
) -> Result<DeviceUnlockConfigResponse, String> {
    let id = validate_device_id(device_id)?;
    let _guard = lock_unpoisoned(&DEVICE_UNLOCK_IO_LOCK);
    let map = load_device_unlock_map(path);
    if let Some(entry) = map.get(&id) {
        let has_password = entry
            .password_dpapi_b64
            .as_deref()
            .map(|s| !s.trim().is_empty())
            .unwrap_or(false);
        Ok(DeviceUnlockConfigResponse {
            enabled: entry.enabled,
            has_password,
        })
    } else {
        Ok(DeviceUnlockConfigResponse {
            enabled: false,
            has_password: false,
        })
    }
}

fn set_device_unlock_config_at(
    path: &std::path::Path,
    device_id: &str,
    enabled: bool,
    password: Option<String>,
) -> Result<(), String> {
    use base64::Engine as _;

    let id = validate_device_id(device_id)?;
    let _guard = lock_unpoisoned(&DEVICE_UNLOCK_IO_LOCK);
    let mut map = load_device_unlock_map(path);
    let entry = map.entry(id.clone()).or_default();
    entry.enabled = enabled;

    match password {
        None => {}
        Some(pw) if pw.is_empty() => {
            entry.password_dpapi_b64 = None;
        }
        Some(pw) => {
            if pw.len() > 256 {
                return Err("解锁密码长度不能超过 256 字符".into());
            }
            #[cfg(windows)]
            let protected = win_dpapi::protect(pw.as_bytes())?;
            #[cfg(not(windows))]
            let protected = pw.as_bytes().to_vec();
            let b64 = base64::engine::general_purpose::STANDARD.encode(&protected);
            entry.password_dpapi_b64 = Some(b64);
        }
    }

    if !entry.enabled && entry.password_dpapi_b64.is_none() {
        map.remove(&id);
    }

    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).map_err(|e| format!("创建自动解锁配置目录失败: {e}"))?;
    }
    let payload =
        serde_json::to_vec_pretty(&map).map_err(|e| format!("序列化自动解锁配置失败: {e}"))?;
    let tmp = path.with_extension("json.tmp");
    {
        let mut f =
            std::fs::File::create(&tmp).map_err(|e| format!("写入自动解锁配置失败: {e}"))?;
        f.write_all(&payload)
            .map_err(|e| format!("写入自动解锁配置失败: {e}"))?;
        let _ = f.sync_all();
    }
    if std::fs::rename(&tmp, path).is_err() {
        let _ = std::fs::remove_file(path);
        std::fs::rename(&tmp, path).map_err(|e| format!("落盘自动解锁配置失败: {e}"))?;
    }
    Ok(())
}

#[tauri::command]
fn get_device_unlock_config(device_id: String) -> Result<DeviceUnlockConfigResponse, String> {
    let path = device_unlock_store_path();
    get_device_unlock_config_at(&path, &device_id)
}

#[tauri::command]
fn set_device_unlock_config(
    device_id: String,
    enabled: bool,
    password: Option<String>,
) -> Result<(), String> {
    let path = device_unlock_store_path();
    set_device_unlock_config_at(&path, &device_id, enabled, password)
}

fn show_and_focus_main_window(app: &AppHandle) {
    if let Some(win) = app.get_webview_window("main") {
        let _ = win.set_skip_taskbar(false);

        #[cfg(windows)]
        let raw_hwnd_opt: Option<*mut std::ffi::c_void> = win.hwnd().ok().and_then(|h| {
            let ptr = h.0 as *mut std::ffi::c_void;
            if ptr.is_null() { None } else { Some(ptr) }
        });

        #[cfg(windows)]
        if let Some(raw_hwnd) = raw_hwnd_opt {
            const SW_SHOW: i32 = 5;
            const SW_RESTORE: i32 = 9;
            #[link(name = "user32")]
            extern "system" {
                fn IsIconic(hwnd: *mut std::ffi::c_void) -> i32;
                fn ShowWindow(hwnd: *mut std::ffi::c_void, cmd_show: i32) -> i32;
            }
            unsafe {
                if IsIconic(raw_hwnd) != 0 {
                    let _ = ShowWindow(raw_hwnd, SW_RESTORE);
                } else {
                    let _ = ShowWindow(raw_hwnd, SW_SHOW);
                }
            }
        }

        let _ = win.show();
        if win.is_minimized().unwrap_or(false) {
            let _ = win.unminimize();
        }

        // Bypass Windows foreground lock cleanly
        let _ = win.set_always_on_top(true);
        let _ = win.set_focus();
        let _ = win.set_always_on_top(false);

        #[cfg(windows)]
        if let Some(raw_hwnd) = raw_hwnd_opt {
            #[link(name = "user32")]
            extern "system" {
                fn GetForegroundWindow() -> *mut std::ffi::c_void;
                fn GetWindowThreadProcessId(hwnd: *mut std::ffi::c_void, process_id: *mut u32) -> u32;
                fn AttachThreadInput(id_attach: u32, id_attach_to: u32, attach: i32) -> i32;
                fn BringWindowToTop(hwnd: *mut std::ffi::c_void) -> i32;
                fn SetForegroundWindow(hwnd: *mut std::ffi::c_void) -> i32;
            }
            #[link(name = "kernel32")]
            extern "system" {
                fn GetCurrentThreadId() -> u32;
            }
            unsafe {
                let fg = GetForegroundWindow();
                let cur_tid = GetCurrentThreadId();
                let fg_tid = if !fg.is_null() {
                    GetWindowThreadProcessId(fg, std::ptr::null_mut())
                } else {
                    0
                };
                let attached = fg_tid != 0
                    && fg_tid != cur_tid
                    && AttachThreadInput(fg_tid, cur_tid, 1) != 0;
                let _ = BringWindowToTop(raw_hwnd);
                let _ = SetForegroundWindow(raw_hwnd);
                if attached {
                    let _ = AttachThreadInput(fg_tid, cur_tid, 0);
                }
            }
        }

        if !MAIN_CHROME_APPLIED.swap(true, Ordering::AcqRel) {
            let (dark, follow) = lock_unpoisoned(main_theme_pref_slot())
                .unwrap_or_else(|| (detect_os_dark_theme(), true));
            apply_window_theme_chrome(&win, dark, follow);
        }
    }
}

fn setup_system_tray(app: &tauri::App) -> tauri::Result<()> {
    use tauri::menu::{Menu, MenuItem};
    use tauri::tray::{MouseButton, MouseButtonState, TrayIconBuilder, TrayIconEvent};

    let show_item = MenuItem::with_id(
        app,
        "tray_show",
        if IS_LAB_CHANNEL {
            "显示 Qlink Lab"
        } else if IS_DEV_CHANNEL {
            "显示 Qlink Dev"
        } else {
            "显示主界面"
        },
        true,
        None::<&str>,
    )?;
    let quit_item = MenuItem::with_id(
        app,
        "tray_quit",
        if IS_LAB_CHANNEL {
            "退出 Qlink Lab"
        } else if IS_DEV_CHANNEL {
            "退出 Qlink Dev"
        } else {
            "退出 Qlink"
        },
        true,
        None::<&str>,
    )?;
    let menu = Menu::with_items(app, &[&show_item, &quit_item])?;

    let mut builder = TrayIconBuilder::with_id(if IS_LAB_CHANNEL {
        "qlink-lab-tray"
    } else if IS_DEV_CHANNEL {
        "qlink-dev-tray"
    } else {
        "qlink-main-tray"
    })
        .menu(&menu)
        .tooltip(if IS_LAB_CHANNEL {
            "Qlink Lab 内测实验版（仅本地运行中）"
        } else if IS_DEV_CHANNEL {
            "Qlink Dev 开发者测试版（实时监测运行中）"
        } else {
            "Qlink 远程协助（后台运行中）"
        })
        .show_menu_on_left_click(false)
        .on_menu_event(|app_handle, event| match event.id().as_ref() {
            "tray_show" => show_and_focus_main_window(app_handle),
            "tray_quit" => app_handle.exit(0),
            _ => {}
        })
        .on_tray_icon_event(|tray, event| match event {
            TrayIconEvent::Click {
                button: MouseButton::Left,
                button_state: MouseButtonState::Up,
                ..
            }
            | TrayIconEvent::DoubleClick {
                button: MouseButton::Left,
                ..
            } => {
                show_and_focus_main_window(tray.app_handle());
            }
            _ => {}
        });
    if let Some(icon) = app.default_window_icon().cloned() {
        builder = builder.icon(icon);
    }
    let _ = builder.build(app)?;
    Ok(())
}

#[cfg(windows)]
mod win_chrome {
    use std::ffi::c_void;
    use std::sync::atomic::{AtomicBool, AtomicIsize, Ordering};

    #[repr(C)]
    struct WinRect {
        left: i32,
        top: i32,
        right: i32,
        bottom: i32,
    }

    #[repr(C)]
    struct DwmMargins {
        cx_left_width: i32,
        cx_right_width: i32,
        cy_top_height: i32,
        cy_bottom_height: i32,
    }

    type WndProcFn = unsafe extern "system" fn(*mut c_void, u32, usize, isize) -> isize;

    #[link(name = "dwmapi")]
    extern "system" {
        fn DwmSetWindowAttribute(
            hwnd: *mut c_void,
            dw_attribute: u32,
            pv_attribute: *const c_void,
            cb_attribute: u32,
        ) -> i32;
        fn DwmExtendFrameIntoClientArea(hwnd: *mut c_void, p_mar_inset: *const DwmMargins) -> i32;
    }

    #[link(name = "gdi32")]
    extern "system" {
        fn CreateSolidBrush(color: u32) -> *mut c_void;
    }

    #[link(name = "user32")]
    extern "system" {
        fn GetWindowLongPtrW(hwnd: *mut c_void, n_index: i32) -> isize;
        fn SetWindowLongPtrW(hwnd: *mut c_void, n_index: i32, dw_new_long: isize) -> isize;
        fn SetClassLongPtrW(hwnd: *mut c_void, n_index: i32, dw_new_long: isize) -> isize;
        fn CallWindowProcW(
            lp_prev_wnd_func: WndProcFn,
            hwnd: *mut c_void,
            msg: u32,
            wparam: usize,
            lparam: isize,
        ) -> isize;
        fn DefWindowProcW(hwnd: *mut c_void, msg: u32, wparam: usize, lparam: isize) -> isize;
        fn EnumChildWindows(
            hwnd_parent: *mut c_void,
            lp_enum_func: unsafe extern "system" fn(*mut c_void, isize) -> i32,
            lparam: isize,
        ) -> i32;
        fn GetClientRect(hwnd: *mut c_void, lp_rect: *mut WinRect) -> i32;
        fn FillRect(hdc: *mut c_void, lprc: *const WinRect, hbr: *mut c_void) -> i32;
        fn IsZoomed(hwnd: *mut c_void) -> i32;
        fn SetWindowPos(
            hwnd: *mut c_void,
            hwnd_insert_after: *mut c_void,
            x: i32,
            y: i32,
            cx: i32,
            cy: i32,
            u_flags: u32,
        ) -> i32;
        fn RedrawWindow(
            hwnd: *mut c_void,
            lprc_update: *const c_void,
            hrgn_update: *mut c_void,
            flags: u32,
        ) -> i32;
    }

    // COLORREF = 0x00BBGGRR: dark #14161b -> 0x001b1614, light #f5f6f8 -> 0x00f8f6f5
    const COLORREF_DARK_BG: u32 = 0x001b_1614;
    const COLORREF_LIGHT_BG: u32 = 0x00f8_f6f5;
    const COLORREF_LIGHT_BORDER: u32 = 0x00e4_dfe0;
    const DWMWA_COLOR_NONE: u32 = 0xFFFF_FFFE;

    const GWL_EXSTYLE: i32 = -20;
    const GWLP_WNDPROC: i32 = -4;
    const GCLP_HBRBACKGROUND: i32 = -10;

    const WS_EX_WINDOWEDGE: isize = 0x0000_0100;
    const WS_EX_CLIENTEDGE: isize = 0x0000_0200;
    const WS_EX_STATICEDGE: isize = 0x0002_0000;

    const WM_SIZE: u32 = 0x0005;
    const WM_ERASEBKGND: u32 = 0x0014;
    const WM_NCCALCSIZE: u32 = 0x0083;
    const WM_NCPAINT: u32 = 0x0085;
    const WM_NCACTIVATE: u32 = 0x0086;
    const SIZE_MAXIMIZED: usize = 2;

    const SWP_NOSIZE: u32 = 0x0001;
    const SWP_NOMOVE: u32 = 0x0002;
    const SWP_NOZORDER: u32 = 0x0004;
    const SWP_NOACTIVATE: u32 = 0x0010;
    const SWP_FRAMECHANGED: u32 = 0x0020;

    const RDW_INVALIDATE: u32 = 0x0001;
    const RDW_ERASE: u32 = 0x0004;
    const RDW_ALLCHILDREN: u32 = 0x0080;
    const RDW_UPDATENOW: u32 = 0x0100;
    const RDW_FRAME: u32 = 0x0400;

    static IS_DARK: AtomicBool = AtomicBool::new(true);
    static DARK_BRUSH: AtomicIsize = AtomicIsize::new(0);
    static LIGHT_BRUSH: AtomicIsize = AtomicIsize::new(0);
    static ORIG_WNDPROCS: std::sync::OnceLock<
        std::sync::Mutex<std::collections::HashMap<isize, isize>>,
    > = std::sync::OnceLock::new();

    fn orig_wndproc_map() -> &'static std::sync::Mutex<std::collections::HashMap<isize, isize>> {
        ORIG_WNDPROCS.get_or_init(|| std::sync::Mutex::new(std::collections::HashMap::new()))
    }

    unsafe fn theme_brush(dark: bool) -> *mut c_void {
        let slot = if dark { &DARK_BRUSH } else { &LIGHT_BRUSH };
        let existing = slot.load(Ordering::Acquire);
        if existing != 0 {
            return existing as *mut c_void;
        }
        let created = CreateSolidBrush(if dark {
            COLORREF_DARK_BG
        } else {
            COLORREF_LIGHT_BG
        });
        if !created.is_null() {
            slot.store(created as isize, Ordering::Release);
        }
        created
    }

    unsafe extern "system" fn paint_child_bg_proc(child_hwnd: *mut c_void, lparam: isize) -> i32 {
        if lparam != 0 {
            SetClassLongPtrW(child_hwnd, GCLP_HBRBACKGROUND, lparam);
        }
        1
    }

    unsafe extern "system" fn frameless_wndproc(
        hwnd: *mut c_void,
        msg: u32,
        wparam: usize,
        lparam: isize,
    ) -> isize {
        let orig_ptr = orig_wndproc_map()
            .lock()
            .ok()
            .and_then(|m| m.get(&(hwnd as isize)).copied())
            .unwrap_or(0);
        let call_orig = |wp: usize, lp: isize| -> isize {
            if orig_ptr != 0 {
                let orig: WndProcFn = std::mem::transmute(orig_ptr);
                CallWindowProcW(orig, hwnd, msg, wp, lp)
            } else {
                DefWindowProcW(hwnd, msg, wp, lp)
            }
        };

        match msg {
            WM_NCCALCSIZE => {
                // Maximized windows delegate to tao so client_rect clamps cleanly to monitor rcWork;
                // Restored/normal windows force 0px non-client area on all 4 edges (eliminating white rim).
                if IsZoomed(hwnd) != 0 {
                    call_orig(wparam, lparam)
                } else {
                    0
                }
            }
            WM_NCPAINT => 0,
            WM_NCACTIVATE => {
                // lParam = -1 preserves tao focus tracking while preventing Win32 non-client border repaint
                call_orig(wparam, -1)
            }
            WM_ERASEBKGND => {
                let brush = theme_brush(IS_DARK.load(Ordering::Acquire));
                if !brush.is_null() && wparam != 0 {
                    let mut rc = WinRect {
                        left: 0,
                        top: 0,
                        right: 0,
                        bottom: 0,
                    };
                    if GetClientRect(hwnd, &mut rc) != 0 {
                        FillRect(wparam as *mut c_void, &rc, brush);
                        return 1;
                    }
                }
                call_orig(wparam, lparam)
            }
            WM_SIZE => {
                // Square corners when maximized; hardware DWM rounded corners when restored
                let corner_pref: u32 = if wparam == SIZE_MAXIMIZED { 1 } else { 2 };
                let _ = DwmSetWindowAttribute(
                    hwnd,
                    33,
                    &corner_pref as *const _ as *const c_void,
                    4,
                );
                call_orig(wparam, lparam)
            }
            super::WM_QLINK_SHOW_MAIN => {
                if let Some(app) = super::MAIN_APP_HANDLE.get() {
                    super::show_and_focus_main_window(app);
                }
                0
            }
            _ => call_orig(wparam, lparam),
        }
    }

    pub fn apply(win: &tauri::WebviewWindow, dark: bool) {
        IS_DARK.store(dark, Ordering::Release);
        let Ok(hwnd) = win.hwnd() else {
            return;
        };
        let raw_hwnd = hwnd.0 as *mut c_void;
        if raw_hwnd.is_null() {
            return;
        }

        unsafe {
            // 1. Strip classic Win32 raised/sunken border styles that cause white non-client bevels
            let ex_style = GetWindowLongPtrW(raw_hwnd, GWL_EXSTYLE);
            let clean_ex = ex_style & !(WS_EX_WINDOWEDGE | WS_EX_CLIENTEDGE | WS_EX_STATICEDGE);
            if clean_ex != ex_style {
                SetWindowLongPtrW(raw_hwnd, GWL_EXSTYLE, clean_ex);
            }

            // 2. Install zero-nonclient WndProc subclass once per HWND
            let hwnd_key = raw_hwnd as isize;
            let already = orig_wndproc_map()
                .lock()
                .ok()
                .map(|m| m.contains_key(&hwnd_key))
                .unwrap_or(false);
            if !already {
                let prev = SetWindowLongPtrW(
                    raw_hwnd,
                    GWLP_WNDPROC,
                    frameless_wndproc as *const () as usize as isize,
                );
                if prev != 0 {
                    if let Ok(mut map) = orig_wndproc_map().lock() {
                        map.insert(hwnd_key, prev);
                    }
                }
            }

            // 3. Synchronize Win32 & WebView2 child background brushes
            let brush = theme_brush(dark);
            if !brush.is_null() {
                SetClassLongPtrW(raw_hwnd, GCLP_HBRBACKGROUND, brush as isize);
                EnumChildWindows(raw_hwnd, paint_child_bg_proc, brush as isize);
            }

            // 4. Configure DWM shadow, rounded corners, and zero outer rim in dark mode
            let ncrp_enabled: i32 = 2; // DWMNCRP_ENABLED
            let use_dark: i32 = if dark { 1 } else { 0 };
            let corner_pref: u32 = if IsZoomed(raw_hwnd) != 0 { 1 } else { 2 };
            let bg_colorref: u32 = if dark {
                COLORREF_DARK_BG
            } else {
                COLORREF_LIGHT_BG
            };
            let border_color: u32 = if dark {
                DWMWA_COLOR_NONE
            } else {
                COLORREF_LIGHT_BORDER
            };
            let margins = DwmMargins {
                cx_left_width: 0,
                cx_right_width: 0,
                cy_top_height: 0,
                cy_bottom_height: 1,
            };

            let _ = DwmSetWindowAttribute(raw_hwnd, 2, &ncrp_enabled as *const _ as *const _, 4);
            let _ = DwmExtendFrameIntoClientArea(raw_hwnd, &margins);
            let _ = DwmSetWindowAttribute(raw_hwnd, 20, &use_dark as *const _ as *const _, 4);
            let _ = DwmSetWindowAttribute(raw_hwnd, 33, &corner_pref as *const _ as *const _, 4);
            let _ = DwmSetWindowAttribute(raw_hwnd, 34, &border_color as *const _ as *const _, 4);
            let _ = DwmSetWindowAttribute(raw_hwnd, 35, &bg_colorref as *const _ as *const _, 4);

            let _ = SetWindowPos(
                raw_hwnd,
                std::ptr::null_mut(),
                0,
                0,
                0,
                0,
                SWP_NOMOVE | SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE | SWP_FRAMECHANGED,
            );
            let _ = RedrawWindow(
                raw_hwnd,
                std::ptr::null(),
                std::ptr::null_mut(),
                RDW_INVALIDATE | RDW_ERASE | RDW_FRAME | RDW_UPDATENOW | RDW_ALLCHILDREN,
            );
        }
    }
}

#[cfg(windows)]
fn detect_os_dark_theme() -> bool {
    use std::ffi::c_void;

    #[link(name = "advapi32")]
    extern "system" {
        fn RegGetValueW(
            hkey: isize,
            lp_sub_key: *const u16,
            lp_value: *const u16,
            dw_flags: u32,
            pdw_type: *mut u32,
            pv_data: *mut c_void,
            pcb_data: *mut u32,
        ) -> i32;
    }

    const HKEY_CURRENT_USER: isize = 0x8000_0001u32 as i32 as isize;
    const RRF_RT_REG_DWORD: u32 = 0x0000_0010;
    let subkey: Vec<u16> = "Software\\Microsoft\\Windows\\CurrentVersion\\Themes\\Personalize\0"
        .encode_utf16()
        .collect();
    let value: Vec<u16> = "AppsUseLightTheme\0".encode_utf16().collect();
    let mut data: u32 = 1;
    let mut size: u32 = std::mem::size_of::<u32>() as u32;
    let status = unsafe {
        RegGetValueW(
            HKEY_CURRENT_USER,
            subkey.as_ptr(),
            value.as_ptr(),
            RRF_RT_REG_DWORD,
            std::ptr::null_mut(),
            &mut data as *mut u32 as *mut c_void,
            &mut size,
        )
    };
    status == 0 && data == 0
}

#[cfg(not(windows))]
fn detect_os_dark_theme() -> bool {
    false
}

#[cfg(windows)]
fn apply_dwm_chrome(win: &tauri::WebviewWindow, dark: bool) {
    win_chrome::apply(win, dark);
}

static ICON_LIGHT_RGBA: &[u8] = include_bytes!("../icons/icon-light-64.rgba");
static ICON_DARK_RGBA: &[u8] = include_bytes!("../icons/icon-dark-64.rgba");

fn apply_window_theme_chrome(win: &tauri::WebviewWindow, dark: bool, follow_system: bool) {
    let bg = if dark {
        tauri::window::Color(20, 22, 27, 255)
    } else {
        tauri::window::Color(245, 246, 248, 255)
    };
    let _ = win.set_theme(if follow_system {
        None
    } else if dark {
        Some(tauri::Theme::Dark)
    } else {
        Some(tauri::Theme::Light)
    });
    let _ = win.set_background_color(Some(bg));
    let icon_bytes = if dark { ICON_DARK_RGBA } else { ICON_LIGHT_RGBA };
    let _ = win.set_icon(tauri::image::Image::new(icon_bytes, 64, 64));
    #[cfg(windows)]
    apply_dwm_chrome(win, dark);
}

#[tauri::command]
fn get_system_dark_theme() -> bool {
    detect_os_dark_theme()
}

#[tauri::command]
fn set_window_theme_bg(
    app: AppHandle,
    dark: bool,
    follow_system: Option<bool>,
) -> Result<bool, String> {
    let follow = follow_system.unwrap_or(false);
    let actual_dark = if follow { detect_os_dark_theme() } else { dark };
    *lock_unpoisoned(main_theme_pref_slot()) = Some((actual_dark, follow));
    if let Some(win) = app.get_webview_window("main") {
        // Avoid triggering DWM/RedrawWindow on a hidden silent-autostart window;
        // `show_and_focus_main_window` will apply this recorded theme on first show.
        if win.is_visible().unwrap_or(false) {
            apply_window_theme_chrome(&win, actual_dark, follow);
            MAIN_CHROME_APPLIED.store(true, Ordering::Release);
        }
    }
    Ok(actual_dark)
}

#[tauri::command]
fn set_window_compact(app: AppHandle, compact: bool) -> Result<(), String> {
    let _ = compact;
    if let Some(win) = app.get_webview_window("main") {
        let size = tauri::LogicalSize::new(920.0, 680.0);
        win.set_size(tauri::Size::Logical(size))
            .map_err(|e| format!("调整窗口尺寸失败: {e}"))?;
    }
    Ok(())
}

#[tauri::command]
fn start_local_hub(
    app: AppHandle,
    state: State<'_, AppState>,
    public_host: Option<String>,
) -> Result<String, String> {
    let lan_ip = match public_host.filter(|s| !s.trim().is_empty()) {
        Some(h) => validate_public_host(&h)?,
        None => gather_physical_candidates(0)
            .into_iter()
            .find(|c| c.kind == 1) // CandidateKind::LanIpv4
            .map(|c| c.addr.split(':').next().unwrap_or(&c.addr).to_string())
            .unwrap_or_else(|| "127.0.0.1".into()),
    };

    if is_child_alive(&state.hub_proc) {
        return Ok(format!("http://127.0.0.1:9000"));
    }

    let bin = resolve_companion_bin(&app, "qlink-hub")?;
    let data_file = default_hub_data_path();
    let mut cmd = hidden_cmd(&bin);
    cmd.env("QLINK_HUB_DATA_FILE", &data_file)
        .arg("--ws-bind")
        .arg("0.0.0.0:9000")
        .arg("--public-host")
        .arg(&lan_ip);

    let child = cmd
        .spawn()
        .map_err(|e| format!("启动内置 Qlink Hub 失败: {e}"))?;
    *lock_unpoisoned(&state.hub_proc) = Some(child);
    // Give Hub a brief moment to bind TCP :9000
    std::thread::sleep(std::time::Duration::from_millis(260));
    Ok("http://127.0.0.1:9000".to_string())
}

#[tauri::command]
fn stop_local_hub(state: State<'_, AppState>) {
    kill_child(&state.hub_proc);
}

const HOST_SERVICE_NAME: &str = "QlinkHostService";
const HOST_CONTROL_PIPE_NAME: &str = r"\\.\pipe\QlinkHostControl";

#[derive(Serialize, Clone, Debug, PartialEq, Eq)]
struct HostServiceStatus {
    installed: bool,
    running: bool,
    state: String,
    service_name: String,
}

#[derive(Serialize, Clone, Debug)]
struct WindowsSystemReadiness {
    is_windows: bool,
    is_elevated: bool,
    host_service: HostServiceStatus,
    host_running_as_system: bool,
    sas_policy_enabled: bool,
    firewall_rule_present: bool,
    vdd_installed: bool,
    vdd_status: String,
    rollback_available: bool,
    rollback_version: Option<String>,
}

#[cfg(windows)]
fn win_to_wide_null(s: &str) -> Vec<u16> {
    use std::os::windows::ffi::OsStrExt;
    std::ffi::OsStr::new(s)
        .encode_wide()
        .chain(std::iter::once(0))
        .collect()
}

#[cfg(windows)]
fn is_current_process_elevated() -> bool {
    use std::ffi::c_void;
    const TOKEN_QUERY: u32 = 0x0008;
    const TOKEN_ELEVATION_CLASS: u32 = 20;
    #[link(name = "kernel32")]
    extern "system" {
        fn GetCurrentProcess() -> *mut c_void;
        fn CloseHandle(h_object: *mut c_void) -> i32;
    }
    #[link(name = "advapi32")]
    extern "system" {
        fn OpenProcessToken(proc: *mut c_void, access: u32, token: *mut *mut c_void) -> i32;
        fn GetTokenInformation(
            token: *mut c_void,
            class: u32,
            info: *mut c_void,
            len: u32,
            ret_len: *mut u32,
        ) -> i32;
    }
    unsafe {
        let mut token: *mut c_void = std::ptr::null_mut();
        if OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token) == 0 {
            return false;
        }
        let mut elevated: u32 = 0;
        let mut ret_len: u32 = 0;
        let ok = GetTokenInformation(
            token,
            TOKEN_ELEVATION_CLASS,
            &mut elevated as *mut u32 as *mut c_void,
            std::mem::size_of::<u32>() as u32,
            &mut ret_len,
        ) != 0;
        let _ = CloseHandle(token);
        ok && elevated != 0
    }
}

#[cfg(not(windows))]
fn is_current_process_elevated() -> bool {
    false
}

#[cfg(windows)]
fn query_software_sas_policy_enabled() -> bool {
    const HKEY_LOCAL_MACHINE: isize = -2147483646;
    const KEY_READ: u32 = 0x20019;
    const REG_DWORD: u32 = 4;
    #[link(name = "advapi32")]
    extern "system" {
        fn RegOpenKeyExW(
            hkey: isize,
            subkey: *const u16,
            options: u32,
            sam: u32,
            result: *mut isize,
        ) -> i32;
        fn RegQueryValueExW(
            hkey: isize,
            value_name: *const u16,
            reserved: *const u32,
            val_type: *mut u32,
            data: *mut u8,
            data_len: *mut u32,
        ) -> i32;
        fn RegCloseKey(hkey: isize) -> i32;
    }
    let subkey = win_to_wide_null(r"SOFTWARE\Microsoft\Windows\CurrentVersion\Policies\System");
    let val_name = win_to_wide_null("SoftwareSASGeneration");
    unsafe {
        let mut hkey: isize = 0;
        if RegOpenKeyExW(HKEY_LOCAL_MACHINE, subkey.as_ptr(), 0, KEY_READ, &mut hkey) != 0 {
            return false;
        }
        let mut val: u32 = 0;
        let mut val_type: u32 = 0;
        let mut len: u32 = std::mem::size_of::<u32>() as u32;
        let rc = RegQueryValueExW(
            hkey,
            val_name.as_ptr(),
            std::ptr::null(),
            &mut val_type,
            &mut val as *mut u32 as *mut u8,
            &mut len,
        );
        let _ = RegCloseKey(hkey);
        rc == 0 && val_type == REG_DWORD && (val & 1) != 0
    }
}

#[cfg(not(windows))]
fn query_software_sas_policy_enabled() -> bool {
    false
}

#[cfg(windows)]
fn query_qlink_firewall_rule_present() -> bool {
    Command::new("netsh")
        .creation_flags(CREATE_NO_WINDOW)
        .args([
            "advfirewall",
            "firewall",
            "show",
            "rule",
            "name=Qlink Host Service",
        ])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .map(|s| s.success())
        .unwrap_or(false)
}

#[cfg(not(windows))]
fn query_qlink_firewall_rule_present() -> bool {
    false
}

#[cfg(windows)]
fn send_host_pipe_command(req_json: &str) -> Option<serde_json::Value> {
    use std::io::{BufRead, BufReader, Read, Write};
    const ERROR_FILE_NOT_FOUND: i32 = 2;
    const ERROR_PIPE_BUSY: i32 = 231;
    const MAX_PIPE_RESPONSE_BYTES: u64 = 4 * 1024 * 1024;
    #[link(name = "kernel32")]
    extern "system" {
        fn WaitNamedPipeW(name: *const u16, timeout_ms: u32) -> i32;
    }
    let pipe_w = win_to_wide_null(HOST_CONTROL_PIPE_NAME);
    let mut file_opt = None;
    for attempt in 0..4 {
        unsafe {
            let _ = WaitNamedPipeW(pipe_w.as_ptr(), 250);
        }
        match std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .open(HOST_CONTROL_PIPE_NAME)
        {
            Ok(f) => {
                file_opt = Some(f);
                break;
            }
            Err(e)
                if attempt < 3
                    && matches!(
                        e.raw_os_error(),
                        Some(ERROR_PIPE_BUSY | ERROR_FILE_NOT_FOUND)
                    ) =>
            {
                std::thread::sleep(Duration::from_millis(25));
            }
            Err(_) => return None,
        }
    }
    let mut file = file_opt?;
    writeln!(file, "{req_json}").ok()?;
    file.flush().ok()?;
    let mut line = String::new();
    let mut reader = BufReader::new(file.take(MAX_PIPE_RESPONSE_BYTES));
    if reader.read_line(&mut line).ok()? == 0 {
        return None;
    }
    serde_json::from_str::<serde_json::Value>(line.trim()).ok()
}

#[cfg(not(windows))]
fn send_host_pipe_command(_req_json: &str) -> Option<serde_json::Value> {
    None
}

#[cfg(windows)]
fn run_elevated_and_wait(exe: &Path, args: &[String]) -> Result<(), String> {
    use std::ffi::c_void;
    const SEE_MASK_NOCLOSEPROCESS: u32 = 0x0000_0040;
    const SW_HIDE: i32 = 0;
    const WAIT_OBJECT_0: u32 = 0;

    #[repr(C)]
    struct ShellExecuteInfoW {
        cb_size: u32,
        f_mask: u32,
        hwnd: *mut c_void,
        lp_verb: *const u16,
        lp_file: *const u16,
        lp_parameters: *const u16,
        lp_directory: *const u16,
        n_show: i32,
        h_inst_app: isize,
        lp_id_list: *mut c_void,
        lp_class: *const u16,
        hkey_class: isize,
        dw_hot_key: u32,
        h_icon_or_monitor: *mut c_void,
        h_process: *mut c_void,
    }
    #[link(name = "shell32")]
    extern "system" {
        fn ShellExecuteExW(info: *mut ShellExecuteInfoW) -> i32;
    }
    #[link(name = "ole32")]
    extern "system" {
        fn CoInitializeEx(pv_reserved: *mut c_void, dw_co_init: u32) -> i32;
        fn CoUninitialize();
    }
    #[link(name = "user32")]
    extern "system" {
        fn GetForegroundWindow() -> *mut c_void;
        fn GetWindowThreadProcessId(hwnd: *mut c_void, lpdw_process_id: *mut u32) -> u32;
    }
    #[link(name = "kernel32")]
    extern "system" {
        fn GetCurrentProcessId() -> u32;
        fn WaitForSingleObject(handle: *mut c_void, millis: u32) -> u32;
        fn GetExitCodeProcess(handle: *mut c_void, code: *mut u32) -> i32;
        fn CloseHandle(h_object: *mut c_void) -> i32;
    }

    let quote_arg = |a: &str| -> String {
        if !a.is_empty() && !a.bytes().any(|b| b == b' ' || b == b'\t' || b == b'"') {
            return a.to_string();
        }
        let mut out = String::from("\"");
        let mut bs = 0usize;
        for ch in a.chars() {
            match ch {
                '\\' => bs += 1,
                '"' => {
                    out.extend(std::iter::repeat('\\').take(bs * 2 + 1));
                    out.push('"');
                    bs = 0;
                }
                _ => {
                    out.extend(std::iter::repeat('\\').take(bs));
                    bs = 0;
                    out.push(ch);
                }
            }
        }
        out.extend(std::iter::repeat('\\').take(bs * 2));
        out.push('"');
        out
    };

    let verb = win_to_wide_null("runas");
    let file = win_to_wide_null(&exe.to_string_lossy());
    let params_str = args.iter().map(|a| quote_arg(a)).collect::<Vec<_>>().join(" ");
    let params = win_to_wide_null(&params_str);
    // Use our own foreground HWND if active so UAC prompts reliably surface above the app window.
    let parent_hwnd = unsafe {
        let fg = GetForegroundWindow();
        let mut pid: u32 = 0;
        if !fg.is_null() {
            GetWindowThreadProcessId(fg, &mut pid);
        }
        if pid == GetCurrentProcessId() {
            fg
        } else {
            std::ptr::null_mut()
        }
    };
    const COINIT_APARTMENTTHREADED: u32 = 0x2;
    let co_hr = unsafe { CoInitializeEx(std::ptr::null_mut(), COINIT_APARTMENTTHREADED) };
    let mut info = ShellExecuteInfoW {
        cb_size: std::mem::size_of::<ShellExecuteInfoW>() as u32,
        f_mask: SEE_MASK_NOCLOSEPROCESS,
        hwnd: parent_hwnd,
        lp_verb: verb.as_ptr(),
        lp_file: file.as_ptr(),
        lp_parameters: params.as_ptr(),
        lp_directory: std::ptr::null(),
        n_show: SW_HIDE,
        h_inst_app: 0,
        lp_id_list: std::ptr::null_mut(),
        lp_class: std::ptr::null(),
        hkey_class: 0,
        dw_hot_key: 0,
        h_icon_or_monitor: std::ptr::null_mut(),
        h_process: std::ptr::null_mut(),
    };
    let ok = unsafe { ShellExecuteExW(&mut info) != 0 };
    if co_hr == 0 || co_hr == 1 {
        unsafe { CoUninitialize() };
    }
    if !ok {
        return Err("需要管理员权限以配置 QlinkHostService（UAC 提权已取消或被拒绝）".into());
    }
    if !info.h_process.is_null() {
        let wait = unsafe { WaitForSingleObject(info.h_process, 15_000) };
        let mut exit_code: u32 = 1;
        let got_code = unsafe { GetExitCodeProcess(info.h_process, &mut exit_code) != 0 };
        unsafe {
            let _ = CloseHandle(info.h_process);
        }
        if wait != WAIT_OBJECT_0 {
            return Err("管理员配置 QlinkHostService 超时".into());
        }
        if got_code && exit_code != 0 {
            return Err(format!("配置 QlinkHostService 返回错误码 {exit_code}"));
        }
    }
    Ok(())
}

fn host_service_program_data_dir() -> PathBuf {
    std::env::var_os("ProgramData")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(r"C:\ProgramData"))
        .join("Qlink")
}

/// Hardens the DACL on a protected directory (such as `%ProgramData%\Qlink`) so only
/// `LOCAL SYSTEM` (`SY`) and `Administrators` (`BA`) can modify files while standard `Users` (`BU`)
/// have read/execute only, and resets non-reparse children to inherit cleanly.
#[cfg(windows)]
fn harden_protected_dir_dacl(dir: &Path) -> bool {
    use std::ffi::c_void;
    use std::os::windows::fs::MetadataExt;
    const SDDL_REVISION_1: u32 = 1;
    const SE_FILE_OBJECT: u32 = 1;
    const DACL_SECURITY_INFORMATION: u32 = 0x0000_0004;
    const UNPROTECTED_DACL_SECURITY_INFORMATION: u32 = 0x2000_0000;
    const PROTECTED_DACL_SECURITY_INFORMATION: u32 = 0x8000_0000;
    const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x0400;
    const ERROR_SUCCESS: u32 = 0;

    #[link(name = "advapi32")]
    extern "system" {
        fn ConvertStringSecurityDescriptorToSecurityDescriptorW(
            string_security_descriptor: *const u16,
            string_sd_revision: u32,
            security_descriptor: *mut *mut c_void,
            security_descriptor_size: *mut u32,
        ) -> i32;
        fn GetSecurityDescriptorDacl(
            security_descriptor: *mut c_void,
            dacl_present: *mut i32,
            dacl: *mut *mut c_void,
            dacl_defaulted: *mut i32,
        ) -> i32;
        fn SetNamedSecurityInfoW(
            object_name: *mut u16,
            object_type: u32,
            security_info: u32,
            owner: *mut c_void,
            group: *mut c_void,
            dacl: *mut c_void,
            sacl: *mut c_void,
        ) -> u32;
    }
    #[link(name = "kernel32")]
    extern "system" {
        fn LocalFree(hmem: *mut c_void) -> *mut c_void;
    }

    let is_reparse = |p: &Path| {
        std::fs::symlink_metadata(p)
            .map(|m| (m.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT) != 0)
            .unwrap_or(false)
    };
    if is_reparse(dir) {
        return false;
    }

    let sddl_w = win_to_wide_null("D:P(A;OICI;FA;;;SY)(A;OICI;FA;;;BA)(A;OICI;FRFX;;;BU)");
    let mut path_w = win_to_wide_null(&dir.to_string_lossy());
    let mut sd: *mut c_void = std::ptr::null_mut();
    let native_ok = unsafe {
        if ConvertStringSecurityDescriptorToSecurityDescriptorW(
            sddl_w.as_ptr(),
            SDDL_REVISION_1,
            &mut sd,
            std::ptr::null_mut(),
        ) != 0
            && !sd.is_null()
        {
            let mut dacl_present: i32 = 0;
            let mut dacl: *mut c_void = std::ptr::null_mut();
            let mut dacl_defaulted: i32 = 0;
            let ok = if GetSecurityDescriptorDacl(
                sd,
                &mut dacl_present,
                &mut dacl,
                &mut dacl_defaulted,
            ) != 0
                && dacl_present != 0
                && !dacl.is_null()
            {
                SetNamedSecurityInfoW(
                    path_w.as_mut_ptr(),
                    SE_FILE_OBJECT,
                    DACL_SECURITY_INFORMATION | PROTECTED_DACL_SECURITY_INFORMATION,
                    std::ptr::null_mut(),
                    std::ptr::null_mut(),
                    dacl,
                    std::ptr::null_mut(),
                ) == ERROR_SUCCESS
            } else {
                false
            };
            let _ = LocalFree(sd);
            ok
        } else {
            false
        }
    };
    if native_ok {
        // Unprotect existing children so files left with empty `D:PAI` by v2.3.0 re-inherit cleanly.
        let empty_w = win_to_wide_null("D:");
        let mut empty_sd: *mut c_void = std::ptr::null_mut();
        unsafe {
            if ConvertStringSecurityDescriptorToSecurityDescriptorW(
                empty_w.as_ptr(),
                SDDL_REVISION_1,
                &mut empty_sd,
                std::ptr::null_mut(),
            ) != 0
                && !empty_sd.is_null()
            {
                let mut present: i32 = 0;
                let mut empty_dacl: *mut c_void = std::ptr::null_mut();
                let mut defaulted: i32 = 0;
                if GetSecurityDescriptorDacl(empty_sd, &mut present, &mut empty_dacl, &mut defaulted)
                    != 0
                    && present != 0
                    && !empty_dacl.is_null()
                {
                    let mut stack = vec![dir.to_path_buf()];
                    while let Some(curr) = stack.pop() {
                        if let Ok(entries) = std::fs::read_dir(&curr) {
                            for entry in entries.flatten() {
                                let child = entry.path();
                                if is_reparse(&child) {
                                    continue;
                                }
                                let mut child_w = win_to_wide_null(&child.to_string_lossy());
                                let _ = SetNamedSecurityInfoW(
                                    child_w.as_mut_ptr(),
                                    SE_FILE_OBJECT,
                                    DACL_SECURITY_INFORMATION
                                        | UNPROTECTED_DACL_SECURITY_INFORMATION,
                                    std::ptr::null_mut(),
                                    std::ptr::null_mut(),
                                    empty_dacl,
                                    std::ptr::null_mut(),
                                );
                                if child.is_dir() {
                                    stack.push(child);
                                }
                            }
                        }
                    }
                }
                let _ = LocalFree(empty_sd);
            }
        }
        return true;
    }
    let dir_ok = Command::new("icacls")
        .creation_flags(CREATE_NO_WINDOW)
        .arg(dir)
        .args([
            "/inheritance:r",
            "/grant:r",
            "*S-1-5-18:(OI)(CI)F",
            "/grant:r",
            "*S-1-5-32-544:(OI)(CI)F",
            "/grant:r",
            "*S-1-5-32-545:(OI)(CI)RX",
            "/C",
        ])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .map(|s| s.success())
        .unwrap_or(false);
    if dir_ok {
        if let Ok(entries) = std::fs::read_dir(dir) {
            for entry in entries.flatten() {
                let child = entry.path();
                if is_reparse(&child) {
                    continue;
                }
                let _ = Command::new("icacls")
                    .creation_flags(CREATE_NO_WINDOW)
                    .arg(&child)
                    .args(["/reset", "/T", "/C"])
                    .stdin(Stdio::null())
                    .stdout(Stdio::null())
                    .stderr(Stdio::null())
                    .status();
            }
        }
    }
    dir_ok
}

fn build_host_service_env_payload(
    opts: &HostLaunchOptions,
) -> Result<serde_json::Map<String, serde_json::Value>, String> {
    let proxy_url = validate_optional_proxy_url(&opts.proxy_url)?;
    let download_dir = match opts.download_dir.as_deref() {
        Some(raw) if !raw.trim().is_empty() => Some(ensure_safe_user_folder(raw)?),
        _ => None,
    };
    let mut obj = serde_json::Map::new();
    if let Some(dir_pb) = download_dir {
        obj.insert(
            "download_dir".into(),
            serde_json::Value::String(dir_pb.to_string_lossy().into_owned()),
        );
    }
    if let Some(proxy) = proxy_url {
        obj.insert("proxy_url".into(), serde_json::Value::String(proxy));
    }
    if ENABLE_DEV_TELEMETRY {
        obj.insert("channel".into(), serde_json::Value::String(CHANNEL_STR.into()));
        obj.insert(
            "dev_log_dir".into(),
            serde_json::Value::String(dev_logs_dir().to_string_lossy().into_owned()),
        );
    }
    Ok(obj)
}

fn write_host_service_env_file(identity_path: &Path, opts: &HostLaunchOptions) -> Result<(), String> {
    let obj = build_host_service_env_payload(opts)?;
    // Never write `host-service-env.json` to user-writable `%LOCALAPPDATA%`; only write to the
    // admin-protected `%ProgramData%\Qlink\host-service-env.json` when running elevated.
    if !is_current_process_elevated() {
        return Ok(());
    }
    let dir = host_service_program_data_dir();
    std::fs::create_dir_all(&dir).map_err(|e| format!("创建服务配置目录失败: {e}"))?;
    #[cfg(windows)]
    {
        let _ = harden_protected_dir_dacl(&dir);
    }
    let cfg_path = dir.join("host-service-env.json");
    let raw = serde_json::to_string_pretty(&serde_json::Value::Object(obj))
        .map_err(|e| format!("序列化服务环境配置失败: {e}"))?;
    std::fs::write(&cfg_path, raw).map_err(|e| format!("写入服务环境配置失败: {e}"))?;
    if let Some(id_dir) = identity_path.parent() {
        if id_dir != dir {
            let _ = std::fs::remove_file(id_dir.join("host-service-env.json"));
        }
    }
    Ok(())
}

#[cfg(test)]
fn parse_sc_query_output(success: bool, stdout: &str) -> HostServiceStatus {
    if !success {
        return HostServiceStatus {
            installed: false,
            running: false,
            state: "NOT_INSTALLED".into(),
            service_name: HOST_SERVICE_NAME.into(),
        };
    }
    let upper = stdout.to_ascii_uppercase();
    let state = if upper.contains("RUNNING") {
        "RUNNING"
    } else if upper.contains("START_PENDING") {
        "START_PENDING"
    } else if upper.contains("STOP_PENDING") {
        "STOP_PENDING"
    } else if upper.contains("STOPPED") {
        "STOPPED"
    } else if upper.contains("PAUSED") {
        "PAUSED"
    } else if upper.contains("PAUSE_PENDING") {
        "PAUSE_PENDING"
    } else if upper.contains("CONTINUE_PENDING") {
        "CONTINUE_PENDING"
    } else {
        "UNKNOWN"
    };
    HostServiceStatus {
        installed: true,
        running: state == "RUNNING",
        state: state.into(),
        service_name: HOST_SERVICE_NAME.into(),
    }
}

#[cfg(test)]
fn parse_sc_qc_bin_path(stdout: &str) -> Option<String> {
    for line in stdout.lines() {
        let trimmed = line.trim();
        if trimmed.to_ascii_uppercase().starts_with("BINARY_PATH_NAME") {
            if let Some((_, val)) = trimmed.split_once(':') {
                let v = val.trim();
                if !v.is_empty() {
                    return Some(v.to_string());
                }
            }
        }
    }
    None
}

fn query_host_service_status() -> HostServiceStatus {
    #[cfg(windows)]
    {
        const SC_MANAGER_CONNECT: u32 = 0x0001;
        const SERVICE_QUERY_STATUS: u32 = 0x0004;
        #[repr(C)]
        #[derive(Default)]
        struct ServiceStatus {
            dw_service_type: u32,
            dw_current_state: u32,
            dw_controls_accepted: u32,
            dw_win32_exit_code: u32,
            dw_service_specific_exit_code: u32,
            dw_check_point: u32,
            dw_wait_hint: u32,
        }
        #[link(name = "advapi32")]
        extern "system" {
            fn OpenSCManagerW(machine: *const u16, db: *const u16, access: u32) -> isize;
            fn OpenServiceW(scm: isize, name: *const u16, access: u32) -> isize;
            fn QueryServiceStatus(svc: isize, status: *mut ServiceStatus) -> i32;
            fn CloseServiceHandle(handle: isize) -> i32;
        }
        let svc_w = win_to_wide_null(HOST_SERVICE_NAME);
        unsafe {
            let scm = OpenSCManagerW(std::ptr::null(), std::ptr::null(), SC_MANAGER_CONNECT);
            if scm != 0 {
                let svc = OpenServiceW(scm, svc_w.as_ptr(), SERVICE_QUERY_STATUS);
                if svc == 0 {
                    let _ = CloseServiceHandle(scm);
                    return HostServiceStatus {
                        installed: false,
                        running: false,
                        state: "NOT_INSTALLED".into(),
                        service_name: HOST_SERVICE_NAME.into(),
                    };
                }
                let mut st = ServiceStatus::default();
                let ok = QueryServiceStatus(svc, &mut st) != 0;
                let _ = CloseServiceHandle(svc);
                let _ = CloseServiceHandle(scm);
                if ok {
                    let state = match st.dw_current_state {
                        1 => "STOPPED",
                        2 => "START_PENDING",
                        3 => "STOP_PENDING",
                        4 => "RUNNING",
                        5 => "CONTINUE_PENDING",
                        6 => "PAUSE_PENDING",
                        7 => "PAUSED",
                        _ => "UNKNOWN",
                    };
                    return HostServiceStatus {
                        installed: true,
                        running: st.dw_current_state == 4,
                        state: state.into(),
                        service_name: HOST_SERVICE_NAME.into(),
                    };
                }
            }
        }
    }
    HostServiceStatus {
        installed: false,
        running: false,
        state: "NOT_INSTALLED".into(),
        service_name: HOST_SERVICE_NAME.into(),
    }
}

fn split_cmd_line_tokens(input: &str) -> Vec<String> {
    let mut tokens = Vec::new();
    let chars: Vec<char> = input.chars().collect();
    let mut i = 0usize;
    while i < chars.len() {
        while i < chars.len() && chars[i].is_whitespace() {
            i += 1;
        }
        if i >= chars.len() {
            break;
        }
        let mut cur = String::new();
        let mut in_quotes = false;
        while i < chars.len() {
            if !in_quotes && chars[i].is_whitespace() {
                break;
            }
            if chars[i] == '\\' {
                let mut bs = 0usize;
                while i < chars.len() && chars[i] == '\\' {
                    bs += 1;
                    i += 1;
                }
                if i < chars.len() && chars[i] == '"' {
                    for _ in 0..(bs / 2) {
                        cur.push('\\');
                    }
                    if bs % 2 == 1 {
                        cur.push('"');
                    } else {
                        in_quotes = !in_quotes;
                    }
                    i += 1;
                } else {
                    for _ in 0..bs {
                        cur.push('\\');
                    }
                }
            } else if chars[i] == '"' {
                in_quotes = !in_quotes;
                i += 1;
            } else {
                cur.push(chars[i]);
                i += 1;
            }
        }
        tokens.push(cur);
    }
    tokens
}

fn normalize_win_path_for_cmp(raw: &str) -> String {
    let trimmed = raw.trim().trim_matches('"').trim();
    let without_prefix = if let Some(unc) = trimmed.strip_prefix(r"\\?\UNC\") {
        format!(r"\\{unc}")
    } else if let Some(rest) = trimmed.strip_prefix(r"\\?\") {
        rest.to_string()
    } else {
        trimmed.to_string()
    };
    without_prefix.replace('/', r"\")
}

fn host_service_bin_path_matches_args(
    bin_path: &str,
    expected_bin: &Path,
    desired_args: &[String],
) -> bool {
    let tokens = split_cmd_line_tokens(bin_path);
    if tokens.len() < 2 {
        return false;
    }
    let actual_exe = normalize_win_path_for_cmp(&tokens[0]);
    let expected_exe = normalize_win_path_for_cmp(&expected_bin.to_string_lossy());
    if !actual_exe.eq_ignore_ascii_case(&expected_exe) {
        return false;
    }
    let mut actual = &tokens[1..];
    if actual.first().map(|s| s.as_str()) == Some("--service") {
        actual = &actual[1..];
    }
    if actual.len() != desired_args.len() {
        return false;
    }
    for i in 0..desired_args.len() {
        let is_identity_val = i > 0 && desired_args[i - 1] == "--identity";
        let eq = if is_identity_val {
            actual[i].eq_ignore_ascii_case(&desired_args[i])
        } else {
            actual[i] == desired_args[i]
        };
        if !eq {
            return false;
        }
    }
    true
}

/// Reads `QlinkHostService` binary path via native Win32 `QueryServiceConfigW` (UTF-16),
/// avoiding GBK/ANSI mojibake from `sc qc` on Chinese Windows usernames.
#[cfg(windows)]
fn query_host_service_bin_path() -> Option<String> {
    const SC_MANAGER_CONNECT: u32 = 0x0001;
    const SERVICE_QUERY_CONFIG: u32 = 0x0001;
    #[repr(C)]
    struct QueryServiceConfigWStruct {
        dw_service_type: u32,
        dw_start_type: u32,
        dw_error_control: u32,
        lp_binary_path_name: *const u16,
        lp_load_order_group: *const u16,
        dw_tag_id: u32,
        lp_dependencies: *const u16,
        lp_service_start_name: *const u16,
        lp_display_name: *const u16,
    }
    #[link(name = "advapi32")]
    extern "system" {
        fn OpenSCManagerW(machine: *const u16, db: *const u16, access: u32) -> isize;
        fn OpenServiceW(scm: isize, name: *const u16, access: u32) -> isize;
        fn QueryServiceConfigW(
            svc: isize,
            buf: *mut u8,
            buf_size: u32,
            bytes_needed: *mut u32,
        ) -> i32;
        fn CloseServiceHandle(handle: isize) -> i32;
    }
    let svc_w = win_to_wide_null(HOST_SERVICE_NAME);
    unsafe {
        let scm = OpenSCManagerW(std::ptr::null(), std::ptr::null(), SC_MANAGER_CONNECT);
        if scm == 0 {
            return None;
        }
        let svc = OpenServiceW(scm, svc_w.as_ptr(), SERVICE_QUERY_CONFIG);
        if svc == 0 {
            let _ = CloseServiceHandle(scm);
            return None;
        }
        let mut needed: u32 = 0;
        let _ = QueryServiceConfigW(svc, std::ptr::null_mut(), 0, &mut needed);
        let min_size = std::mem::size_of::<QueryServiceConfigWStruct>();
        let result = if (needed as usize) >= min_size && needed <= 65_536 {
            let words = (needed as usize).div_ceil(std::mem::size_of::<u64>());
            let mut buf = vec![0u64; words];
            let buf_bytes = (words * std::mem::size_of::<u64>()) as u32;
            if QueryServiceConfigW(svc, buf.as_mut_ptr() as *mut u8, buf_bytes, &mut needed) != 0
                && (needed as usize) >= min_size
            {
                let cfg = &*(buf.as_ptr() as *const QueryServiceConfigWStruct);
                if !cfg.lp_binary_path_name.is_null() {
                    let mut len = 0usize;
                    while *cfg.lp_binary_path_name.add(len) != 0 && len < 8192 {
                        len += 1;
                    }
                    let slice = std::slice::from_raw_parts(cfg.lp_binary_path_name, len);
                    let s = String::from_utf16_lossy(slice).trim().to_string();
                    if !s.is_empty() { Some(s) } else { None }
                } else {
                    None
                }
            } else {
                None
            }
        } else {
            None
        };
        let _ = CloseServiceHandle(svc);
        let _ = CloseServiceHandle(scm);
        result
    }
}

#[cfg(not(windows))]
fn query_host_service_bin_path() -> Option<String> {
    None
}

fn stop_host_service_best_effort() {
    #[cfg(windows)]
    {
        let mut cmd = Command::new("sc");
        cmd.creation_flags(CREATE_NO_WINDOW)
            .args(["stop", HOST_SERVICE_NAME])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        if !cmd.status().map(|s| s.success()).unwrap_or(false) {
            return;
        }
        // Wait up to 4.0s for SCM to transition cleanly out of RUNNING/STOP_PENDING so restart/uninstall
        // never races with the old worker holding `identity.json`.
        for _ in 0..20 {
            let st = query_host_service_status();
            if !st.installed || st.state == "STOPPED" {
                break;
            }
            std::thread::sleep(Duration::from_millis(200));
        }
    }
}

fn append_host_launch_args(
    cmd: &mut Command,
    identity_path: &Path,
    fallback_assist_code: &str,
    opts: &HostLaunchOptions,
    include_env: bool,
) -> Result<(), String> {
    let ws_url = validate_ws_url(&opts.hub_ws_url)?;
    let assist_code = validate_optional_assist_code(&opts.assist_code)?;
    let proxy_url = validate_optional_proxy_url(&opts.proxy_url)?;
    let download_dir = match opts.download_dir.as_deref() {
        Some(raw) if !raw.trim().is_empty() => Some(ensure_safe_user_folder(raw)?),
        _ => None,
    };

    let host_fps_arg = if opts.fps == 0 || opts.fps >= 241 { 999 } else { opts.fps.clamp(5, 240) };
    cmd.arg("--hub-url")
        .arg(ws_url)
        .arg("--identity")
        .arg(identity_path)
        .arg("--fps")
        .arg(host_fps_arg.to_string())
        .arg("--bitrate-kbps")
        .arg(opts.bitrate_kbps.clamp(500, 100_000).to_string());

    if let Some(code) = assist_code {
        cmd.arg("--assist-code").arg(code);
    } else if !fallback_assist_code.is_empty() {
        cmd.arg("--assist-code").arg(fallback_assist_code);
    }
    if opts.auto_quality == Some(false) {
        cmd.arg("--no-auto-quality");
    }
    if opts.allow_remote_assist == Some(false) {
        cmd.arg("--same-account-only");
    }
    if opts.require_assist_code == Some(true) {
        cmd.arg("--require-assist-code");
    }
    if opts.privacy_screen {
        cmd.arg("--privacy-screen");
    }
    if opts.auto_headless_vdd == Some(false) {
        cmd.arg("--no-auto-headless-vdd");
    }
    if let Some(ref wp) = opts.privacy_wallpaper {
        let trimmed = wp.trim();
        if !trimmed.is_empty() && trimmed.chars().all(|c| c.is_ascii_alphanumeric() || c == '_') {
            cmd.arg("--privacy-wallpaper").arg(trimmed);
        }
    }
    if opts.mute_host {
        cmd.arg("--mute-host");
    }
    if !opts.clipboard {
        cmd.arg("--no-clipboard");
    }
    if let Some(ref cdir) = opts.clipboard_dir {
        let norm = match cdir.trim() {
            "send_only" => "send_only",
            "receive_only" => "receive_only",
            "disabled" => "disabled",
            _ => "bidirectional",
        };
        cmd.arg("--clipboard-dir").arg(norm);
    }
    if opts.clipboard_block_sensitive.unwrap_or(false) {
        cmd.arg("--block-sensitive-clipboard");
    }
    if !opts.gamepad {
        cmd.arg("--no-gamepad");
    }
    if opts.software_encoder {
        cmd.arg("--software-encoder");
    }
    if opts.file_transfer == Some(false) {
        cmd.arg("--no-file-transfer");
    }
    if include_env {
        if let Some(dir_pb) = download_dir {
            cmd.env("QLINK_DOWNLOAD_DIR", dir_pb);
        }
        if let Some(proxy) = proxy_url {
            cmd.env("QLINK_PROXY_URL", proxy);
        }
        if ENABLE_DEV_TELEMETRY {
            cmd.env("QLINK_CHANNEL", CHANNEL_STR);
            cmd.env("QLINK_DEV_LOG_DIR", dev_logs_dir());
        }
    }
    Ok(())
}

fn install_host_service_with_opts(
    app: &AppHandle,
    identity_path: &Path,
    fallback_assist_code: &str,
    opts: Option<&HostLaunchOptions>,
    allow_uac: bool,
) -> Result<HostServiceStatus, String> {
    #[cfg(not(windows))]
    {
        let _ = (app, identity_path, fallback_assist_code, opts, allow_uac);
        return Err("当前系统不支持 Windows 服务管理".into());
    }
    #[cfg(windows)]
    {
        let bin = resolve_companion_bin(app, "qlink-host-win")?;
        if let Some(host_opts) = opts {
            let _ = write_host_service_env_file(identity_path, host_opts);
        }
        let mut probe_cmd = Command::new(&bin);
        probe_cmd.arg("--install-service");
        if let Some(host_opts) = opts {
            append_host_launch_args(&mut probe_cmd, identity_path, fallback_assist_code, host_opts, false)?;
        } else {
            probe_cmd.arg("--identity").arg(identity_path);
        }
        let args: Vec<String> = probe_cmd
            .get_args()
            .map(|a| a.to_string_lossy().into_owned())
            .collect();

        if is_current_process_elevated() {
            let mut cmd = Command::new(&bin);
            cmd.creation_flags(CREATE_NO_WINDOW)
                .stdin(Stdio::null())
                .args(&args);
            let out = cmd
                .output()
                .map_err(|e| format!("安装 QlinkHostService 失败: {e}"))?;
            if !out.status.success() {
                let stderr = String::from_utf8_lossy(&out.stderr).trim().to_string();
                let stdout = String::from_utf8_lossy(&out.stdout).trim().to_string();
                let detail = if !stderr.is_empty() { stderr } else { stdout };
                return Err(if detail.is_empty() {
                    "安装 QlinkHostService 失败，请确认已以管理员权限运行".into()
                } else {
                    format!("安装 QlinkHostService 失败: {detail}")
                });
            }
        } else if allow_uac {
            // `qlink-host-win --install-service` stops any running service before updating config & restarting,
            // keeping repair/apply to a single UAC prompt.
            run_elevated_and_wait(&bin, &args)?;
        } else {
            return Err("当前桌面端未以管理员权限运行，无法静默配置 QlinkHostService".into());
        }

        // Poll START_PENDING -> RUNNING up to 5s before deciding whether service takeover succeeded.
        let mut st = query_host_service_status();
        if opts.is_some() {
            for _ in 0..25 {
                if st.running || st.state == "STOPPED" || !st.installed {
                    break;
                }
                std::thread::sleep(Duration::from_millis(200));
                st = query_host_service_status();
            }
            if !st.running {
                return Err(format!(
                    "QlinkHostService 配置完成但未能进入运行态（当前状态：{}）",
                    st.state
                ));
            }
        }
        Ok(st)
    }
}

#[tauri::command]
fn get_host_service_status() -> HostServiceStatus {
    query_host_service_status()
}

#[tauri::command]
async fn get_windows_system_readiness() -> Result<WindowsSystemReadiness, String> {
    tokio::task::spawn_blocking(|| {
        let host_service = query_host_service_status();
        let host_running_as_system = if host_service.running {
            send_host_pipe_command(r#"{"type":"ping"}"#)
                .and_then(|v| v.get("running_as_system").and_then(|b| b.as_bool()))
                .unwrap_or(false)
        } else {
            false
        };
        let vdd = qlink_vdd::VirtualDisplayManager::global().status_snapshot();
        let vdd_status = serde_json::to_value(&vdd.status)
            .ok()
            .and_then(|v| v.as_str().map(str::to_string))
            .unwrap_or_else(|| format!("{:?}", vdd.status).to_ascii_lowercase());
        let vdd_installed = matches!(vdd_status.as_str(), "ready" | "active");
        let rollback = get_rollback_slot();
        let rollback_version = rollback
            .as_ref()
            .and_then(|v| v.get("previous_version").and_then(|s| s.as_str()))
            .map(str::to_string);
        WindowsSystemReadiness {
            is_windows: cfg!(windows),
            is_elevated: is_current_process_elevated(),
            host_service,
            host_running_as_system,
            sas_policy_enabled: query_software_sas_policy_enabled(),
            firewall_rule_present: query_qlink_firewall_rule_present(),
            vdd_installed,
            vdd_status,
            rollback_available: rollback.is_some(),
            rollback_version,
        }
    })
    .await
    .map_err(|e| format!("检测系统就绪状态失败: {e}"))
}

#[tauri::command]
fn open_windows_mic_privacy_settings() -> Result<(), String> {
    #[cfg(windows)]
    {
        use std::ffi::c_void;
        const COINIT_APARTMENTTHREADED: u32 = 0x2;
        #[link(name = "ole32")]
        extern "system" {
            fn CoInitializeEx(pv_reserved: *mut c_void, dw_co_init: u32) -> i32;
            fn CoUninitialize();
        }
        #[link(name = "shell32")]
        extern "system" {
            fn ShellExecuteW(
                hwnd: *mut c_void,
                lp_operation: *const u16,
                lp_file: *const u16,
                lp_parameters: *const u16,
                lp_directory: *const u16,
                n_show_cmd: i32,
            ) -> isize;
        }
        let handle = std::thread::Builder::new()
            .name("qlink-mic-privacy-sta".into())
            .spawn(|| -> Result<(), String> {
                let op = win_to_wide_null("open");
                let uri = win_to_wide_null("ms-settings:privacy-microphone");
                let res = unsafe {
                    let hr = CoInitializeEx(std::ptr::null_mut(), COINIT_APARTMENTTHREADED);
                    let r = ShellExecuteW(
                        std::ptr::null_mut(),
                        op.as_ptr(),
                        uri.as_ptr(),
                        std::ptr::null(),
                        std::ptr::null(),
                        1,
                    );
                    if hr >= 0 {
                        CoUninitialize();
                    }
                    r
                };
                if res <= 32 {
                    return Err(format!("打开 Windows 麦克风隐私设置失败 (code {res})"));
                }
                Ok(())
            })
            .map_err(|e| format!("启动麦克风隐私设置线程失败: {e}"))?;
        handle
            .join()
            .map_err(|_| "打开 Windows 麦克风隐私设置线程异常退出".to_string())?
    }
    #[cfg(not(windows))]
    {
        Err("当前系统不支持 Windows 隐私设置深链".into())
    }
}

#[tauri::command]
async fn install_host_service(
    app: AppHandle,
    state: State<'_, AppState>,
    opts: Option<HostLaunchOptions>,
) -> Result<HostServiceStatus, String> {
    let fallback_code = lock_unpoisoned(&state.assist_code).clone();
    let effective_opts = opts
        .or_else(|| lock_unpoisoned(&state.host_last_opts).clone())
        .or_else(|| load_host_autoboot_config().opts)
        .or_else(|| {
            load_auth_session().map(|s| default_autoboot_host_opts(&s.hub_http, &fallback_code))
        })
        .map(|o| normalize_host_opts(o, &fallback_code));

    // Bump generation BEFORE killing user-session host so the stdout watchdog thread does NOT
    // respawn a user-session host while the UAC prompt is open.
    state.host_gen.fetch_add(1, Ordering::AcqRel);
    kill_child(&state.host_proc);
    let identity_path = state.identity_path.clone();
    let host_proc = state.host_proc.clone();
    let host_gen = state.host_gen.clone();
    let host_spawn_lock = state.host_spawn_lock.clone();
    let status = tokio::task::spawn_blocking(move || {
        let res = install_host_service_with_opts(
            &app,
            &identity_path,
            &fallback_code,
            effective_opts.as_ref(),
            true,
        );
        if res.is_ok() {
            host_gen.fetch_add(1, Ordering::AcqRel);
            let _guard = lock_unpoisoned(&host_spawn_lock);
            kill_child(&host_proc);
        }
        res
    })
    .await
    .map_err(|e| format!("配置 QlinkHostService 异常: {e}"))??;
    Ok(status)
}

#[tauri::command]
async fn uninstall_host_service(app: AppHandle) -> Result<HostServiceStatus, String> {
    #[cfg(not(windows))]
    {
        let _ = app;
        return Err("当前系统不支持 Windows 服务管理".into());
    }
    #[cfg(windows)]
    {
        tokio::task::spawn_blocking(move || {
            if is_current_process_elevated() {
                if let Ok(bin) = resolve_companion_bin(&app, "qlink-host-win") {
                    let mut cmd = hidden_cmd(&bin);
                    cmd.arg("--uninstall-service");
                    let _ = cmd.status();
                }
                if query_host_service_status().installed {
                    stop_host_service_best_effort();
                    let mut del = Command::new("sc");
                    del.creation_flags(CREATE_NO_WINDOW)
                        .args(["delete", HOST_SERVICE_NAME])
                        .stdin(Stdio::null())
                        .stdout(Stdio::null())
                        .stderr(Stdio::null());
                    let _ = del.status();
                    std::thread::sleep(Duration::from_millis(250));
                }
            } else {
                if let Ok(bin) = resolve_companion_bin(&app, "qlink-host-win") {
                    run_elevated_and_wait(&bin, &["--uninstall-service".into()])?;
                } else {
                    run_elevated_and_wait(
                        Path::new("sc.exe"),
                        &["delete".into(), HOST_SERVICE_NAME.into()],
                    )?;
                }
                std::thread::sleep(Duration::from_millis(300));
            }
            let st = query_host_service_status();
            if st.installed {
                return Err("卸载 QlinkHostService 失败，请确认已以管理员权限运行".into());
            }
            Ok(st)
        })
        .await
        .map_err(|e| format!("卸载 QlinkHostService 异常: {e}"))?
    }
}

#[allow(clippy::too_many_arguments)]
fn spawn_host_child_supervised_locked(
    _spawn_guard: &std::sync::MutexGuard<'_, ()>,
    app: &AppHandle,
    identity_path: &PathBuf,
    fallback_assist_code: &str,
    host_proc: &Arc<Mutex<Option<Child>>>,
    host_spawn_lock: &Arc<Mutex<()>>,
    host_desired: &Arc<AtomicBool>,
    host_gen: &Arc<AtomicU64>,
    host_last_opts: &Arc<Mutex<Option<HostLaunchOptions>>>,
    incoming_sessions: &Arc<Mutex<Vec<IncomingHostSession>>>,
    opts: &HostLaunchOptions,
    my_gen: u64,
    restart_attempt: u32,
) -> Result<(), String> {
    if !host_desired.load(Ordering::Acquire) || host_gen.load(Ordering::Acquire) != my_gen {
        return Ok(());
    }
    let bin = resolve_companion_bin(app, "qlink-host-win")?;
    // Take over via `QlinkHostService` (LOCAL SYSTEM) whenever already running, starting,
    // installed (even `STOPPED` after installer bare registration — breaks the install-takeover
    // deadlock!), or when Desktop itself is elevated.
    let mut svc_status = query_host_service_status();
    if svc_status.state == "START_PENDING" {
        for _ in 0..25 {
            std::thread::sleep(Duration::from_millis(200));
            if !host_desired.load(Ordering::Acquire) || host_gen.load(Ordering::Acquire) != my_gen {
                return Ok(());
            }
            svc_status = query_host_service_status();
            if svc_status.running || !svc_status.installed || svc_status.state != "START_PENDING" {
                break;
            }
        }
    }
    if !host_desired.load(Ordering::Acquire) || host_gen.load(Ordering::Acquire) != my_gen {
        return Ok(());
    }
    if svc_status.running || svc_status.installed || is_current_process_elevated() {
        let _ = write_host_service_env_file(identity_path, opts);
        let desired_args = {
            let mut probe_cmd = Command::new("qlink-host-win");
            append_host_launch_args(&mut probe_cmd, identity_path, fallback_assist_code, opts, false)?;
            probe_cmd
                .get_args()
                .map(|a| a.to_string_lossy().into_owned())
                .collect::<Vec<_>>()
        };
        if svc_status.running {
            let bin_path = query_host_service_bin_path().unwrap_or_default();
            if host_service_bin_path_matches_args(&bin_path, &bin, &desired_args) {
                kill_child(host_proc);
                return Ok(());
            }
        }
        if let Ok(st) = install_host_service_with_opts(app, identity_path, fallback_assist_code, Some(opts), false) {
            if st.running {
                kill_child(host_proc);
                return Ok(());
            }
        }
        // CRITICAL: Never double-spawn a user-session host when `QlinkHostService` is already
        // running (e.g., Desktop is non-elevated so silent reconfigure could not run).
        if svc_status.running || query_host_service_status().running {
            kill_child(host_proc);
            eprintln!(
                "[qlink-desktop] WARN: QlinkHostService is running with different configuration and Desktop is non-elevated; skipping user-session host spawn to avoid double-host conflict. Click '修复/应用服务配置' (UAC) in Settings to apply changes."
            );
            return Ok(());
        }
    }

    if !host_desired.load(Ordering::Acquire) || host_gen.load(Ordering::Acquire) != my_gen {
        return Ok(());
    }
    let mut cmd = hidden_cmd(&bin);
    append_host_launch_args(&mut cmd, identity_path, fallback_assist_code, opts, true)?;
    kill_child(host_proc);

    cmd.arg("--ipc-stdin")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped());

    let mut child = cmd
        .spawn()
        .map_err(|e| format!("启动本机被控核心失败: {e}"))?;
    assign_child_to_kill_job(&child);
    lock_unpoisoned(incoming_sessions).clear();
    let _ = app.emit("host-incoming-sessions", Vec::<IncomingHostSession>::new());
    let spawned_at = Instant::now();
    if let Some(stdout) = child.stdout.take() {
        let sessions_arc = incoming_sessions.clone();
        let app_clone = app.clone();
        let id_path = identity_path.clone();
        let fallback_code = fallback_assist_code.to_string();
        let hp_arc = host_proc.clone();
        let spawn_lock_arc = host_spawn_lock.clone();
        let desired_arc = host_desired.clone();
        let gen_arc = host_gen.clone();
        let opts_arc = host_last_opts.clone();
        std::thread::Builder::new()
            .name("qlink-host-stdout".into())
            .spawn(move || {
                use std::io::BufRead;
                for line in std::io::BufReader::new(stdout).lines().map_while(Result::ok) {
                    if let Some(payload) = line.strip_prefix("QLINK_HOST_EVENT:") {
                        if let Ok(val) = serde_json::from_str::<serde_json::Value>(payload) {
                            if val.get("type").and_then(|t| t.as_str()) == Some("sessions") {
                                if let Some(arr) = val.get("sessions") {
                                    if let Ok(list) = serde_json::from_value::<Vec<IncomingHostSession>>(arr.clone()) {
                                        *lock_unpoisoned(&sessions_arc) = list.clone();
                                        let _ = app_clone.emit("host-incoming-sessions", list);
                                    }
                                }
                            }
                        }
                    }
                }
                lock_unpoisoned(&sessions_arc).clear();
                let _ = app_clone.emit("host-incoming-sessions", Vec::<IncomingHostSession>::new());

                // Automatic watchdog: if qlink-host-win.exe crashed or exited unexpectedly while
                // still desired (and not superseded by a newer start/stop), respawn with backoff!
                if !desired_arc.load(Ordering::Acquire) || gen_arc.load(Ordering::Acquire) != my_gen {
                    return;
                }
                let next_attempt = if spawned_at.elapsed() >= Duration::from_secs(30) {
                    0
                } else {
                    restart_attempt.saturating_add(1)
                };
                let backoff_ms: u64 = match next_attempt {
                    0 => 1_500,
                    1 => 3_000,
                    2 => 6_000,
                    _ => 15_000,
                };
                std::thread::sleep(Duration::from_millis(backoff_ms));
                let guard = lock_unpoisoned(&spawn_lock_arc);
                if !desired_arc.load(Ordering::Acquire)
                    || gen_arc.load(Ordering::Acquire) != my_gen
                    || is_child_alive(&hp_arc)
                {
                    return;
                }
                let Some(saved_opts) = lock_unpoisoned(&opts_arc).clone() else {
                    return;
                };
                let new_gen = gen_arc.fetch_add(1, Ordering::AcqRel).wrapping_add(1);
                let _ = spawn_host_child_supervised_locked(
                    &guard,
                    &app_clone,
                    &id_path,
                    &fallback_code,
                    &hp_arc,
                    &spawn_lock_arc,
                    &desired_arc,
                    &gen_arc,
                    &opts_arc,
                    &sessions_arc,
                    &saved_opts,
                    new_gen,
                    next_attempt,
                );
            })
            .ok();
    }
    *lock_unpoisoned(host_proc) = Some(child);
    if !host_desired.load(Ordering::Acquire) || host_gen.load(Ordering::Acquire) != my_gen {
        kill_child(host_proc);
    }
    Ok(())
}

#[derive(Clone, Debug, Serialize, Deserialize)]
struct PersistedHostAutoboot {
    #[serde(default = "default_true_flag")]
    allow_host: bool,
    #[serde(default)]
    opts: Option<HostLaunchOptions>,
}

fn default_true_flag() -> bool {
    true
}

impl Default for PersistedHostAutoboot {
    fn default() -> Self {
        Self {
            allow_host: true,
            opts: None,
        }
    }
}

fn host_autoboot_config_path() -> PathBuf {
    directories::ProjectDirs::from("io", "qlink", APP_DIR_NAME)
        .map(|p| p.data_local_dir().join("host-autoboot.json"))
        .unwrap_or_else(|| std::env::temp_dir().join("qlink-host-autoboot.json"))
}

fn load_host_autoboot_config() -> PersistedHostAutoboot {
    let path = host_autoboot_config_path();
    std::fs::read_to_string(&path)
        .ok()
        .and_then(|raw| serde_json::from_str::<PersistedHostAutoboot>(&raw).ok())
        .unwrap_or_default()
}

fn save_host_autoboot_config(allow_host: bool, opts: Option<HostLaunchOptions>) {
    let path = host_autoboot_config_path();
    if let Some(parent) = path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    let record = PersistedHostAutoboot { allow_host, opts };
    if let Ok(json) = serde_json::to_string_pretty(&record) {
        let tmp = path.with_extension("json.tmp");
        if std::fs::write(&tmp, &json).is_ok() && std::fs::rename(&tmp, &path).is_err() {
            let _ = std::fs::write(&path, &json);
            let _ = std::fs::remove_file(&tmp);
        }
    }
}

fn http_to_ws_url(http_base: &str) -> String {
    let raw = http_base.trim().trim_end_matches('/');
    let base = if raw.is_empty() { DEFAULT_HUB_HTTP } else { raw };
    if base.starts_with("wss://") || base.starts_with("ws://") {
        if base.ends_with("/ws") {
            base.to_string()
        } else {
            format!("{base}/ws")
        }
    } else if let Some(rest) = base.strip_prefix("https://") {
        format!("wss://{rest}/ws")
    } else if let Some(rest) = base.strip_prefix("http://") {
        format!("ws://{rest}/ws")
    } else {
        format!("wss://{base}/ws")
    }
}

fn default_autoboot_host_opts(hub_http: &str, assist_code: &str) -> HostLaunchOptions {
    HostLaunchOptions {
        hub_ws_url: http_to_ws_url(hub_http),
        assist_code: if assist_code.trim().is_empty() {
            None
        } else {
            Some(assist_code.trim().to_string())
        },
        auto_quality: Some(true),
        fps: 60,
        bitrate_kbps: 14_000,
        privacy_screen: false,
        privacy_wallpaper: Some("tech_grid".to_string()),
        mute_host: false,
        clipboard: true,
        clipboard_dir: Some("bidirectional".to_string()),
        clipboard_block_sensitive: Some(false),
        gamepad: true,
        software_encoder: false,
        file_transfer: Some(true),
        allow_remote_assist: Some(true),
        require_assist_code: Some(false),
        download_dir: None,
        proxy_url: None,
        auto_headless_vdd: Some(true),
    }
}

fn normalize_host_opts(mut opts: HostLaunchOptions, fallback_assist_code: &str) -> HostLaunchOptions {
    opts.hub_ws_url = opts.hub_ws_url.trim().to_string();
    let code = opts
        .assist_code
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .or_else(|| {
            let fb = fallback_assist_code.trim();
            if fb.is_empty() { None } else { Some(fb) }
        })
        .map(str::to_string);
    opts.assist_code = code;
    opts
}

#[tauri::command]
fn start_host_daemon(
    app: AppHandle,
    state: State<'_, AppState>,
    opts: HostLaunchOptions,
) -> Result<(), String> {
    state.host_explicitly_stopped.store(false, Ordering::Release);
    let fallback_code = lock_unpoisoned(&state.assist_code).clone();
    let normalized = normalize_host_opts(opts, &fallback_code);
    save_host_autoboot_config(true, Some(normalized.clone()));

    let spawn_guard = lock_unpoisoned(&state.host_spawn_lock);
    // Idempotent guard under spawn lock: if native autoboot or an earlier React mount already
    // started the host with identical options and the process is alive, keep it untouched.
    if state.host_desired.load(Ordering::Acquire) && is_child_alive(&state.host_proc) {
        if lock_unpoisoned(&state.host_last_opts).as_ref() == Some(&normalized) {
            return Ok(());
        }
    }

    state.host_desired.store(true, Ordering::Release);
    *lock_unpoisoned(&state.host_last_opts) = Some(normalized.clone());
    let my_gen = state.host_gen.fetch_add(1, Ordering::AcqRel).wrapping_add(1);
    spawn_host_child_supervised_locked(
        &spawn_guard,
        &app,
        &state.identity_path,
        &fallback_code,
        &state.host_proc,
        &state.host_spawn_lock,
        &state.host_desired,
        &state.host_gen,
        &state.host_last_opts,
        &state.incoming_sessions,
        &normalized,
        my_gen,
        0,
    )
}

#[tauri::command]
async fn stop_host_daemon(app: AppHandle, state: State<'_, AppState>) -> Result<(), String> {
    state.host_explicitly_stopped.store(true, Ordering::Release);
    state.host_desired.store(false, Ordering::Release);
    state.host_gen.fetch_add(1, Ordering::AcqRel);
    let last_opts = lock_unpoisoned(&state.host_last_opts).clone();
    save_host_autoboot_config(false, last_opts);
    kill_child(&state.host_proc);
    lock_unpoisoned(&state.incoming_sessions).clear();
    let _ = app.emit("host-incoming-sessions", Vec::<IncomingHostSession>::new());
    let still_running = tokio::task::spawn_blocking(|| {
        if query_host_service_status().running {
            stop_host_service_best_effort();
            query_host_service_status().running
        } else {
            false
        }
    })
    .await
    .map_err(|e| format!("停止本机被控服务异常: {e}"))?;
    if still_running {
        return Err(
            "需要管理员权限才能停止 QlinkHostService 系统服务，请在设置页点击卸载或以管理员身份运行"
                .into(),
        );
    }
    Ok(())
}

#[tauri::command]
fn set_local_short_id(state: State<'_, AppState>, short_id: String) {
    *lock_unpoisoned(&state.local_short_id) = short_id.trim().to_string();
}

#[tauri::command]
fn get_incoming_host_sessions(state: State<'_, AppState>) -> Vec<IncomingHostSession> {
    let host_alive = {
        let mut hp = lock_unpoisoned(&state.host_proc);
        match hp.as_mut() {
            Some(ch) => matches!(ch.try_wait(), Ok(None)),
            None => false,
        }
    };
    if host_alive {
        return lock_unpoisoned(&state.incoming_sessions).clone();
    }
    if query_host_service_status().running {
        if let Some(resp) = send_host_pipe_command(r#"{"type":"query_sessions"}"#) {
            if let Some(arr) = resp.get("sessions") {
                if let Ok(list) = serde_json::from_value::<Vec<IncomingHostSession>>(arr.clone()) {
                    *lock_unpoisoned(&state.incoming_sessions) = list.clone();
                    return list;
                }
            }
        }
    }
    lock_unpoisoned(&state.incoming_sessions).clear();
    Vec::new()
}

#[tauri::command]
fn disconnect_incoming_control(
    app: AppHandle,
    state: State<'_, AppState>,
    viewer_device_id: Option<String>,
) -> Result<bool, String> {
    use std::io::Write;
    let cmd_json = match viewer_device_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        Some(vid) => serde_json::json!({ "type": "disconnect_viewer", "viewer_id": vid }).to_string(),
        None => serde_json::json!({ "type": "disconnect_all" }).to_string(),
    };
    let sent_via_child = {
        let mut hp = lock_unpoisoned(&state.host_proc);
        if let Some(child) = hp.as_mut() {
            if matches!(child.try_wait(), Ok(None)) {
                if let Some(ref mut stdin) = child.stdin {
                    writeln!(stdin, "{cmd_json}").map_err(|e| format!("发送断开远控指令失败: {e}"))?;
                    let _ = stdin.flush();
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
    };
    let sent = if sent_via_child {
        true
    } else if query_host_service_status().running {
        send_host_pipe_command(&cmd_json).is_some()
    } else {
        false
    };
    let remaining: Vec<IncomingHostSession> = {
        let mut list = lock_unpoisoned(&state.incoming_sessions);
        if sent {
            match viewer_device_id
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                Some(vid) => list.retain(|s| s.viewer_device_id != vid),
                None => list.clear(),
            }
        } else {
            list.clear();
        }
        list.clone()
    };
    let _ = app.emit("host-incoming-sessions", remaining);
    Ok(sent)
}

fn has_active_incoming_control(state: &AppState) -> Option<String> {
    let host_alive = {
        let mut hp = lock_unpoisoned(&state.host_proc);
        match hp.as_mut() {
            Some(ch) => matches!(ch.try_wait(), Ok(None)),
            None => false,
        }
    };
    if !host_alive {
        if query_host_service_status().running {
            if let Some(resp) = send_host_pipe_command(r#"{"type":"query_sessions"}"#) {
                if let Some(arr) = resp.get("sessions") {
                    if let Ok(list) = serde_json::from_value::<Vec<IncomingHostSession>>(arr.clone()) {
                        *lock_unpoisoned(&state.incoming_sessions) = list;
                    }
                }
            } else {
                lock_unpoisoned(&state.incoming_sessions).clear();
                return None;
            }
        } else {
            lock_unpoisoned(&state.incoming_sessions).clear();
            return None;
        }
    }
    let sessions = lock_unpoisoned(&state.incoming_sessions);
    sessions.first().map(|s| {
        let name = s.sender_name.trim();
        if name.is_empty() {
            s.viewer_device_id.clone()
        } else {
            name.to_string()
        }
    })
}

/// Local hard guard enforcing:
/// 1. Anti-chaining (`A -> B` forbids `B -> C`): when this PC is being controlled, NO outgoing
///    remote desktop / terminal / file / lock / relay-WoL actions are allowed.
/// 2. Strict single-session outgoing control (even when the active viewer window is minimized):
///    forbids starting a 2nd viewer window or operating any OTHER target device `C` while controlling `B`.
fn ensure_remote_control_allowed(
    state: &AppState,
    target_id: &str,
    allow_same_active_target: bool,
) -> Result<(), String> {
    if let Some(controller) = has_active_incoming_control(state) {
        return Err(format!(
            "本机正在被「{controller}」远程控制中，禁止在被控期间操控其他设备"
        ));
    }
    let mut procs = lock_unpoisoned(&state.viewer_procs);
    procs.retain(|_, ch| matches!(ch.try_wait(), Ok(None)));
    if !procs.is_empty() {
        let same_target_only = allow_same_active_target
            && procs.len() == 1
            && procs.keys().any(|k| k.eq_ignore_ascii_case(target_id));
        if !same_target_only {
            return Err(
                "当前已有正在进行的远程控制会话（含最小化窗口），请先退出当前远控后再操控其他设备"
                    .into(),
            );
        }
    }
    Ok(())
}

#[tauri::command]
fn launch_viewer(
    app: AppHandle,
    state: State<'_, AppState>,
    opts: ViewerLaunchOptions,
) -> Result<(), String> {
    let ws_url = validate_ws_url(&opts.hub_ws_url)?;
    let target_id = validate_device_id(&opts.target_device_id)?;
    ensure_not_self_target(&state, &target_id)?;
    ensure_remote_control_allowed(&state, &target_id, false)?;
    let assist_code = validate_optional_assist_code(&opts.assist_code)?;
    let keymap_json = validate_optional_keymap_json(&opts.keymap_json)?;
    let proxy_url = validate_optional_proxy_url(&opts.proxy_url)?;
    let download_dir = match opts.download_dir.as_deref() {
        Some(raw) if !raw.trim().is_empty() => Some(ensure_safe_user_folder(raw)?),
        _ => None,
    };
    let bin = resolve_companion_bin(&app, "qlink-viewer-win")?;
    let mut cmd = hidden_cmd(&bin);
    // Use the exact same permanent Device ID so Hub recognizes same-account zero-friction trust!
    cmd.arg("--hub-url")
        .arg(ws_url)
        .arg("--identity")
        .arg(&state.identity_path)
        .arg("--target")
        .arg(&target_id);

    if let Some(code) = assist_code {
        cmd.arg("--assist-code").arg(code);
    }
    let disallow_pure_relay = opts.disallow_pure_relay.unwrap_or(false);
    if disallow_pure_relay {
        cmd.arg("--disallow-pure-relay");
    } else if opts.force_relay.unwrap_or(false) {
        cmd.arg("--force-relay");
    }
    if opts.gamepad.unwrap_or(false) {
        cmd.arg("--gamepad");
    }
    if opts.mic.unwrap_or(false) {
        cmd.arg("--mic");
    }
    if opts.privacy_screen.unwrap_or(false) {
        cmd.arg("--privacy-screen");
    }
    if let Some(ref wp) = opts.privacy_wallpaper {
        let trimmed = wp.trim();
        if !trimmed.is_empty() && trimmed.chars().all(|c| c.is_ascii_alphanumeric() || c == '_') {
            cmd.arg("--privacy-wallpaper").arg(trimmed);
        }
    }
    if opts.mute_host.unwrap_or(false) {
        cmd.arg("--mute-host");
    }
    if opts.no_clipboard.unwrap_or(false) {
        cmd.arg("--no-clipboard");
    }
    if let Some(ref cdir) = opts.clipboard_dir {
        let norm = match cdir.trim() {
            "send_only" => "send_only",
            "receive_only" => "receive_only",
            "disabled" => "disabled",
            _ => "bidirectional",
        };
        cmd.arg("--clipboard-dir").arg(norm);
    }
    if opts.clipboard_block_sensitive.unwrap_or(false) {
        cmd.arg("--block-sensitive-clipboard");
    }
    if opts.view_only.unwrap_or(false) {
        cmd.arg("--view-only");
    }
    if let Some(fps) = opts.fps {
        let viewer_fps_arg = if fps == 0 || fps >= 241 { 999 } else { fps.clamp(15, 240) };
        cmd.arg("--fps").arg(viewer_fps_arg.to_string());
    }
    if let Some(br) = opts.bitrate_kbps {
        cmd.arg("--bitrate-kbps")
            .arg(br.clamp(1000, 100_000).to_string());
    }
    if opts.auto_quality == Some(false) {
        cmd.arg("--no-auto-quality");
    }
    if opts.force_takeover == Some(true) {
        cmd.arg("--force-takeover");
    }
    if let Some(forwards) = opts.forwards {
        for spec in forwards {
            if !spec.trim().is_empty() {
                let valid = validate_forward_spec(&spec)?;
                cmd.arg("--forward").arg(valid);
            }
        }
    }
    if let Some(km) = keymap_json {
        cmd.env("QLINK_VIEWER_KEYMAP_JSON", km);
    }
    if let Some(dir_pb) = download_dir {
        cmd.env("QLINK_DOWNLOAD_DIR", dir_pb);
    }
    if let Some(proxy) = proxy_url {
        cmd.env("QLINK_PROXY_URL", proxy);
    }
    if ENABLE_DEV_TELEMETRY {
        cmd.env("QLINK_CHANNEL", CHANNEL_STR);
        cmd.env("QLINK_DEV_LOG_DIR", dev_logs_dir());
    }

    cmd.arg("--ipc-stdin").stdin(Stdio::piped());
    let child = cmd
        .spawn()
        .map_err(|e| format!("启动远控窗口失败: {e}"))?;
    {
        let mut procs = lock_unpoisoned(&state.viewer_procs);
        procs.retain(|_, ch| matches!(ch.try_wait(), Ok(None)));
        if let Some(mut prev) = procs.remove(&target_id) {
            let _ = prev.kill();
            let _ = prev.wait();
        }
        procs.insert(target_id, child);
    }
    Ok(())
}

#[tauri::command]
fn get_active_viewer_targets(state: State<'_, AppState>) -> Vec<String> {
    let mut procs = lock_unpoisoned(&state.viewer_procs);
    procs.retain(|_, ch| matches!(ch.try_wait(), Ok(None)));
    procs.keys().cloned().collect()
}

#[tauri::command]
fn notify_viewer_nudge(
    state: State<'_, AppState>,
    target_device_id: String,
    from_name: String,
) -> Result<bool, String> {
    use std::io::Write;
    let target_id = target_device_id.trim();
    let mut procs = lock_unpoisoned(&state.viewer_procs);
    procs.retain(|_, ch| matches!(ch.try_wait(), Ok(None)));
    if let Some(child) = procs.get_mut(target_id) {
        if let Some(ref mut stdin) = child.stdin {
            let line = serde_json::json!({
                "type": "nudge",
                "from_name": from_name.trim(),
            })
            .to_string();
            let _ = writeln!(stdin, "{line}");
            let _ = stdin.flush();
            return Ok(true);
        }
    }
    Ok(false)
}

#[tauri::command]
fn start_viewer_autotest(
    state: State<'_, AppState>,
    target_device_id: Option<String>,
) -> Result<usize, String> {
    #[cfg(not(feature = "dev-telemetry"))]
    {
        let _ = (state, target_device_id);
        return Err("autotest is only available in Qlink Dev builds".to_string());
    }
    #[cfg(feature = "dev-telemetry")]
    {
        use std::io::Write;
        let mut procs = lock_unpoisoned(&state.viewer_procs);
        procs.retain(|_, ch| matches!(ch.try_wait(), Ok(None)));
        let want = target_device_id
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty());
        let mut sent = 0usize;
        let line = serde_json::json!({ "type": "start_autotest" }).to_string();
        for (tid, child) in procs.iter_mut() {
            if want.is_some_and(|w| w != tid) {
                continue;
            }
            if let Some(ref mut stdin) = child.stdin {
                if writeln!(stdin, "{line}").is_ok() {
                    let _ = stdin.flush();
                    sent += 1;
                }
            }
        }
        Ok(sent)
    }
}

#[tauri::command]
fn cancel_viewer_autotest(
    state: State<'_, AppState>,
    target_device_id: Option<String>,
) -> Result<usize, String> {
    #[cfg(not(feature = "dev-telemetry"))]
    {
        let _ = (state, target_device_id);
        return Err("autotest is only available in Qlink Dev builds".to_string());
    }
    #[cfg(feature = "dev-telemetry")]
    {
        use std::io::Write;
        let mut procs = lock_unpoisoned(&state.viewer_procs);
        procs.retain(|_, ch| matches!(ch.try_wait(), Ok(None)));
        let want = target_device_id
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty());
        let mut sent = 0usize;
        let line = serde_json::json!({ "type": "cancel_autotest" }).to_string();
        for (tid, child) in procs.iter_mut() {
            if want.is_some_and(|w| w != tid) {
                continue;
            }
            if let Some(ref mut stdin) = child.stdin {
                if writeln!(stdin, "{line}").is_ok() {
                    let _ = stdin.flush();
                    sent += 1;
                }
            }
        }
        Ok(sent)
    }
}

#[tauri::command]
fn launch_remote_shell(
    app: AppHandle,
    state: State<'_, AppState>,
    hub_ws_url: String,
    target_device_id: String,
    session_id: String,
    assist_code: Option<String>,
    proxy_url: Option<String>,
) -> Result<(), String> {
    let ws_url = validate_ws_url(&hub_ws_url)?;
    let target_id = validate_device_id(&target_device_id)?;
    ensure_not_self_target(&state, &target_id)?;
    ensure_remote_control_allowed(&state, &target_id, true)?;
    let safe_session = validate_session_id(&session_id)?;
    let safe_code = validate_optional_assist_code(&assist_code)?;
    let safe_proxy = validate_optional_proxy_url(&proxy_url)?;
    let bin = resolve_companion_bin(&app, "qlink-viewer-win")?;

    // Security: spawn companion binary directly with CREATE_NEW_CONSOLE (zero cmd.exe shell interpolation!)
    let mut cmd = Command::new(&bin);
    #[cfg(windows)]
    cmd.creation_flags(CREATE_NEW_CONSOLE);
    cmd.arg("--hub-url")
        .arg(ws_url)
        .arg("--identity")
        .arg(&state.identity_path)
        .arg("--target")
        .arg(&target_id)
        .arg("--shell")
        .arg(&safe_session);
    if let Some(code) = safe_code {
        cmd.arg("--assist-code").arg(code);
    }
    if let Some(proxy) = safe_proxy {
        cmd.env("QLINK_PROXY_URL", proxy);
    }
    cmd.spawn()
        .map_err(|e| format!("启动远程终端失败: {e}"))?;
    Ok(())
}

/// Idle file workers are reaped after this long so an abandoned transfer session never
/// holds a controller lease (and the target device) forever.
const FILE_WORKER_IDLE_TTL: Duration = Duration::from_secs(300);

fn spawn_file_worker_stderr(stderr: std::process::ChildStderr, tail: Arc<Mutex<String>>) {
    std::thread::spawn(move || {
        let reader = BufReader::new(stderr);
        for line in reader.lines().map_while(Result::ok) {
            let mut buf = lock_unpoisoned(&tail);
            if buf.len() > 3072 {
                buf.clear();
            }
            buf.push_str(&line);
            buf.push('\n');
        }
    });
}

fn spawn_file_worker_reader(
    app: AppHandle,
    stdout: ChildStdout,
    pending: FileWorkerPending,
    alive: Arc<AtomicBool>,
    stderr_tail: Arc<Mutex<String>>,
) {
    std::thread::spawn(move || {
        let reader = BufReader::new(stdout);
        for line in reader.lines() {
            let Ok(line) = line else { break };
            if line.trim().is_empty() {
                continue;
            }
            let Ok(value) = serde_json::from_str::<serde_json::Value>(&line) else {
                continue;
            };
            match value.get("event").and_then(|v| v.as_str()).unwrap_or_default() {
                // Progress is forwarded straight to the WebView so the transfer card can show
                // live bytes/rate without the command having to return early.
                "progress" => {
                    let _ = app.emit("file-transfer-progress", &value);
                }
                "done" | "error" => {
                    let id = value.get("id").and_then(|v| v.as_u64()).unwrap_or(0);
                    if let Some(tx) = lock_unpoisoned(&pending).remove(&id) {
                        let _ = tx.send(value);
                    }
                }
                _ => {}
            }
        }
        alive.store(false, Ordering::Release);
        let detail = lock_unpoisoned(&stderr_tail).trim().to_string();
        let message = if detail.is_empty() {
            "文件传输服务已退出".to_string()
        } else {
            format!("文件传输服务已退出: {detail}")
        };
        for (_, tx) in lock_unpoisoned(&pending).drain() {
            let _ = tx.send(serde_json::json!({ "event": "error", "message": message }));
        }
    });
}

fn spawn_file_worker(
    app: &AppHandle,
    state: &AppState,
    target_id: &str,
    hub_ws_url: &str,
    assist_code: Option<&str>,
    proxy_url: Option<&str>,
) -> Result<FileWorker, String> {
    let bin = resolve_companion_bin(app, "qlink-viewer-win")?;
    let mut cmd = Command::new(&bin);
    #[cfg(windows)]
    cmd.creation_flags(CREATE_NO_WINDOW);
    cmd.arg("--hub-url")
        .arg(hub_ws_url)
        .arg("--identity")
        .arg(&state.identity_path)
        .arg("--target")
        .arg(target_id)
        .arg("--file-ipc");
    if let Some(code) = assist_code {
        cmd.arg("--assist-code").arg(code);
    }
    if let Some(proxy) = proxy_url {
        cmd.env("QLINK_PROXY_URL", proxy);
    }
    cmd.stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let mut child = cmd.spawn().map_err(|e| format!("启动文件传输服务失败: {e}"))?;
    let stdin = child
        .stdin
        .take()
        .ok_or_else(|| "无法获取文件服务 stdin".to_string())?;
    let stdout = child
        .stdout
        .take()
        .ok_or_else(|| "无法获取文件服务 stdout".to_string())?;
    let stderr = child.stderr.take();
    let pending: FileWorkerPending = Arc::new(Mutex::new(HashMap::new()));
    let alive = Arc::new(AtomicBool::new(true));
    let stderr_tail = Arc::new(Mutex::new(String::new()));
    if let Some(stderr) = stderr {
        spawn_file_worker_stderr(stderr, stderr_tail.clone());
    }
    spawn_file_worker_reader(
        app.clone(),
        stdout,
        pending.clone(),
        alive.clone(),
        stderr_tail.clone(),
    );
    Ok(FileWorker {
        child,
        stdin: Arc::new(Mutex::new(stdin)),
        pending,
        next_id: 1,
        last_used: Instant::now(),
        alive,
    })
}

fn acquire_file_worker(
    app: &AppHandle,
    state: &AppState,
    target_id: &str,
    hub_ws_url: &str,
    assist_code: Option<&str>,
    proxy_url: Option<&str>,
) -> Result<(Arc<Mutex<ChildStdin>>, FileWorkerPending, u64), String> {
    let mut cache = lock_unpoisoned(&state.file_session_cache);
    let stale: Vec<String> = cache
        .iter()
        .filter(|(_, w)| {
            !w.alive.load(Ordering::Acquire) || w.last_used.elapsed() > FILE_WORKER_IDLE_TTL
        })
        .map(|(k, _)| k.clone())
        .collect();
    for key in stale {
        if let Some(mut worker) = cache.remove(&key) {
            let _ = worker.child.kill();
            let _ = worker.child.wait();
        }
    }
    if !cache.contains_key(target_id) {
        let worker = spawn_file_worker(app, state, target_id, hub_ws_url, assist_code, proxy_url)?;
        cache.insert(target_id.to_string(), worker);
    }
    let worker = cache.get_mut(target_id).expect("file worker inserted above");
    worker.last_used = Instant::now();
    let id = worker.next_id;
    worker.next_id = worker.next_id.wrapping_add(1);
    Ok((worker.stdin.clone(), worker.pending.clone(), id))
}

fn drop_file_worker(state: &AppState, target_id: &str) {
    let mut cache = lock_unpoisoned(&state.file_session_cache);
    if let Some(mut worker) = cache.remove(target_id) {
        let _ = worker.child.kill();
        let _ = worker.child.wait();
    }
}

/// Sends one request to the persistent file worker and awaits its matching `done`/`error`
/// response. Progress events arrive out-of-band via the `file-transfer-progress` Tauri event.
#[allow(clippy::too_many_arguments)]
async fn file_worker_call(
    app: &AppHandle,
    state: &AppState,
    hub_ws_url: &str,
    target_id: &str,
    assist_code: Option<&str>,
    proxy_url: Option<&str>,
    op: &str,
    path: &str,
    remote: &str,
    local: &str,
    tag: &str,
    timeout: Duration,
) -> Result<serde_json::Value, String> {
    let (stdin, pending, id) =
        acquire_file_worker(app, state, target_id, hub_ws_url, assist_code, proxy_url)?;
    let (tx, rx) = tokio::sync::oneshot::channel();
    lock_unpoisoned(&pending).insert(id, tx);
    let request = serde_json::json!({
        "id": id,
        "op": op,
        "path": path,
        "remote": remote,
        "local": local,
        "tag": tag,
    });
    {
        let mut sink = lock_unpoisoned(&stdin);
        if writeln!(sink, "{request}")
            .and_then(|_| sink.flush())
            .is_err()
        {
            lock_unpoisoned(&pending).remove(&id);
            drop(sink);
            drop_file_worker(state, target_id);
            return Err("文件传输服务写入失败（进程已退出）".to_string());
        }
    }
    let response = match tokio::time::timeout(timeout, rx).await {
        Ok(Ok(value)) => value,
        Ok(Err(_)) => {
            drop_file_worker(state, target_id);
            return Err("文件传输服务意外退出".to_string());
        }
        Err(_) => {
            lock_unpoisoned(&pending).remove(&id);
            drop_file_worker(state, target_id);
            return Err("文件传输超时，请重试".to_string());
        }
    };
    match response
        .get("event")
        .and_then(|v| v.as_str())
        .unwrap_or_default()
    {
        "done" => Ok(response
            .get("result")
            .cloned()
            .unwrap_or(serde_json::Value::Null)),
        "error" => Err(response
            .get("message")
            .and_then(|v| v.as_str())
            .unwrap_or("文件传输失败")
            .to_string()),
        _ => Err("文件传输服务返回未知响应".to_string()),
    }
}

fn format_command_failure(output: &std::process::Output, fallback: &str) -> String {
    let stderr = String::from_utf8_lossy(&output.stderr).trim().to_string();
    if !stderr.is_empty() {
        return stderr;
    }
    let stdout = String::from_utf8_lossy(&output.stdout).trim().to_string();
    if !stdout.is_empty() {
        return stdout;
    }
    format!("{fallback} (退出码: {:?})", output.status.code())
}

#[tauri::command]
async fn remote_list_dir(
    app: AppHandle,
    state: State<'_, AppState>,
    hub_ws_url: String,
    target_device_id: String,
    remote_dir: String,
    assist_code: Option<String>,
    proxy_url: Option<String>,
) -> Result<Vec<RemoteDirEntry>, String> {
    let ws_url = validate_ws_url(&hub_ws_url)?.to_string();
    let target_id = validate_device_id(&target_device_id)?;
    ensure_not_self_target(&state, &target_id)?;
    ensure_remote_control_allowed(&state, &target_id, true)?;
    let safe_dir = validate_path_arg(&remote_dir, "远端目录路径")?;
    let safe_code = validate_optional_assist_code(&assist_code)?;
    let safe_proxy = validate_optional_proxy_url(&proxy_url)?;

    let result = file_worker_call(
        &app,
        state.inner(),
        &ws_url,
        &target_id,
        safe_code.as_deref(),
        safe_proxy.as_deref(),
        "ls",
        &safe_dir,
        "",
        "",
        &format!("ls:{safe_dir}"),
        Duration::from_secs(30),
    )
    .await?;

    let mut entries = Vec::new();
    if let Some(list) = result.get("entries").and_then(|v| v.as_array()) {
        for entry in list {
            let Some(name) = entry.get("name").and_then(|v| v.as_str()) else {
                continue;
            };
            let Some(safe_name) = sanitize_remote_entry_name(name) else {
                continue;
            };
            let is_dir = entry
                .get("is_dir")
                .and_then(|v| v.as_bool())
                .unwrap_or(false);
            let size = entry.get("size").and_then(|v| v.as_u64()).unwrap_or(0);
            entries.push(RemoteDirEntry {
                name: safe_name,
                is_dir,
                size,
            });
        }
    }
    Ok(entries)
}

#[tauri::command]
async fn remote_download_file(
    app: AppHandle,
    state: State<'_, AppState>,
    hub_ws_url: String,
    target_device_id: String,
    remote_path: String,
    local_path: String,
    assist_code: Option<String>,
    proxy_url: Option<String>,
    tag: Option<String>,
) -> Result<String, String> {
    let ws_url = validate_ws_url(&hub_ws_url)?.to_string();
    let target_id = validate_device_id(&target_device_id)?;
    ensure_not_self_target(&state, &target_id)?;
    ensure_remote_control_allowed(&state, &target_id, true)?;
    let safe_remote = validate_path_arg(&remote_path, "远端文件路径")?;
    let safe_local = validate_path_arg(&local_path, "本地文件路径")?;
    let safe_code = validate_optional_assist_code(&assist_code)?;
    let safe_proxy = validate_optional_proxy_url(&proxy_url)?;
    let worker_tag = tag
        .map(|t| {
            t.chars()
                .filter(|c| !c.is_control())
                .take(128)
                .collect::<String>()
        })
        .filter(|t| !t.is_empty())
        .unwrap_or_else(|| format!("download:{safe_remote}"));

    let result = file_worker_call(
        &app,
        state.inner(),
        &ws_url,
        &target_id,
        safe_code.as_deref(),
        safe_proxy.as_deref(),
        "download",
        "",
        &safe_remote,
        &safe_local,
        &worker_tag,
        Duration::from_secs(30 * 60),
    )
    .await?;

    let transferred = result
        .get("transferred")
        .and_then(|v| v.as_u64())
        .unwrap_or(0);
    let resumed = result
        .get("resumed_from")
        .and_then(|v| v.as_u64())
        .unwrap_or(0);
    Ok(format!(
        "下载完成: {} 字节（断点续传自 {}）",
        transferred, resumed
    ))
}

#[tauri::command]
async fn remote_upload_file(
    app: AppHandle,
    state: State<'_, AppState>,
    hub_ws_url: String,
    target_device_id: String,
    local_path: String,
    remote_path: String,
    assist_code: Option<String>,
    proxy_url: Option<String>,
    tag: Option<String>,
) -> Result<String, String> {
    let ws_url = validate_ws_url(&hub_ws_url)?.to_string();
    let target_id = validate_device_id(&target_device_id)?;
    ensure_not_self_target(&state, &target_id)?;
    ensure_remote_control_allowed(&state, &target_id, true)?;
    let safe_local = validate_path_arg(&local_path, "本地文件路径")?;
    let safe_remote = validate_path_arg(&remote_path, "远端文件路径")?;
    let safe_code = validate_optional_assist_code(&assist_code)?;
    let safe_proxy = validate_optional_proxy_url(&proxy_url)?;
    let worker_tag = tag
        .map(|t| {
            t.chars()
                .filter(|c| !c.is_control())
                .take(128)
                .collect::<String>()
        })
        .filter(|t| !t.is_empty())
        .unwrap_or_else(|| format!("upload:{safe_remote}"));

    let result = file_worker_call(
        &app,
        state.inner(),
        &ws_url,
        &target_id,
        safe_code.as_deref(),
        safe_proxy.as_deref(),
        "upload",
        "",
        &safe_remote,
        &safe_local,
        &worker_tag,
        Duration::from_secs(30 * 60),
    )
    .await?;

    let transferred = result
        .get("transferred")
        .and_then(|v| v.as_u64())
        .unwrap_or(0);
    let resumed = result
        .get("resumed_from")
        .and_then(|v| v.as_u64())
        .unwrap_or(0);
    Ok(format!(
        "上传完成: {} 字节（断点续传自 {}）",
        transferred, resumed
    ))
}

fn normalize_mobile_hub_url(raw: &str) -> Result<String, String> {
    let trimmed = raw.trim().trim_end_matches('/');
    if trimmed.is_empty()
        || trimmed.len() > 512
        || trimmed.chars().any(|c| c.is_control() || c.is_whitespace())
    {
        return Err("无效的 Hub 服务地址".into());
    }
    if !(trimmed.starts_with("https://") || trimmed.starts_with("http://")) {
        return Err("Hub 服务地址必须以 http:// 或 https:// 开头".into());
    }
    Ok(trimmed.to_string())
}

fn validate_bearer_token(raw: &str) -> Result<String, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty()
        || trimmed.len() > 4096
        || trimmed.chars().any(|c| c.is_control() || c.is_whitespace())
    {
        return Err("登录凭证无效，请重新登录".into());
    }
    Ok(trimmed.to_string())
}

fn url_encode_component(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    for b in raw.as_bytes() {
        let unreserved = matches!(b, b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~');
        if unreserved {
            out.push(*b as char);
        } else {
            out.push('%');
            const HEX: &[u8; 16] = b"0123456789ABCDEF";
            out.push(HEX[(b >> 4) as usize] as char);
            out.push(HEX[(b & 0x0F) as usize] as char);
        }
    }
    out
}

fn extract_hub_error_msg(status_code: u32, body: &[u8]) -> String {
    if let Ok(val) = serde_json::from_slice::<serde_json::Value>(body) {
        if let Some(msg) = val
            .get("error")
            .and_then(|v| v.as_str())
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            return msg.to_string();
        }
    }
    let text = String::from_utf8_lossy(body).trim().to_string();
    if !text.is_empty() && text.len() <= 240 {
        return format!("HTTP {status_code}: {text}");
    }
    format!("请求失败 (HTTP {status_code})")
}

#[cfg(windows)]
mod winhttp_mobile {
    use super::*;
    use std::ffi::c_void;
    use std::io::Read;

    #[repr(C)]
    struct UrlComponentsW {
        dw_struct_size: u32,
        lpsz_scheme: *mut u16,
        dw_scheme_length: u32,
        n_scheme: i32,
        lpsz_host_name: *mut u16,
        dw_host_name_length: u32,
        n_port: u16,
        lpsz_user_name: *mut u16,
        dw_user_name_length: u32,
        lpsz_password: *mut u16,
        dw_password_length: u32,
        lpsz_url_path: *mut u16,
        dw_url_path_length: u32,
        lpsz_extra_info: *mut u16,
        dw_extra_info_length: u32,
    }

    #[link(name = "winhttp")]
    extern "system" {
        fn WinHttpOpen(
            agent: *const u16,
            access_type: u32,
            proxy: *const u16,
            proxy_bypass: *const u16,
            flags: u32,
        ) -> *mut c_void;
        fn WinHttpSetTimeouts(
            handle: *mut c_void,
            resolve_timeout: i32,
            connect_timeout: i32,
            send_timeout: i32,
            receive_timeout: i32,
        ) -> i32;
        fn WinHttpCrackUrl(
            url: *const u16,
            url_len: u32,
            flags: u32,
            components: *mut UrlComponentsW,
        ) -> i32;
        fn WinHttpConnect(
            session: *mut c_void,
            server_name: *const u16,
            server_port: u16,
            reserved: u32,
        ) -> *mut c_void;
        fn WinHttpOpenRequest(
            connect: *mut c_void,
            verb: *const u16,
            object_name: *const u16,
            version: *const u16,
            referrer: *const u16,
            accept_types: *const *const u16,
            flags: u32,
        ) -> *mut c_void;
        fn WinHttpSendRequest(
            request: *mut c_void,
            headers: *const u16,
            headers_len: u32,
            optional: *const c_void,
            optional_len: u32,
            total_len: u32,
            context: usize,
        ) -> i32;
        fn WinHttpWriteData(
            request: *mut c_void,
            buffer: *const c_void,
            bytes_to_write: u32,
            bytes_written: *mut u32,
        ) -> i32;
        fn WinHttpReceiveResponse(request: *mut c_void, reserved: *mut c_void) -> i32;
        fn WinHttpQueryHeaders(
            request: *mut c_void,
            info_level: u32,
            name: *const u16,
            buffer: *mut c_void,
            buffer_len: *mut u32,
            index: *mut u32,
        ) -> i32;
        fn WinHttpReadData(
            request: *mut c_void,
            buffer: *mut c_void,
            bytes_to_read: u32,
            bytes_read: *mut u32,
        ) -> i32;
        fn WinHttpCloseHandle(handle: *mut c_void) -> i32;
    }

    struct WinHttpGuard(*mut c_void);
    impl Drop for WinHttpGuard {
        fn drop(&mut self) {
            if !self.0.is_null() {
                unsafe {
                    WinHttpCloseHandle(self.0);
                }
            }
        }
    }

    const WINHTTP_ACCESS_TYPE_DEFAULT_PROXY: u32 = 0;
    const WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY: u32 = 4;
    const WINHTTP_FLAG_SECURE: u32 = 0x0080_0000;
    const INTERNET_SCHEME_HTTPS: i32 = 2;
    const WINHTTP_QUERY_CONTENT_LENGTH: u32 = 5;
    const WINHTTP_QUERY_STATUS_CODE: u32 = 19;
    const WINHTTP_QUERY_FLAG_NUMBER: u32 = 0x2000_0000;

    fn open_request(
        verb: &str,
        url: &str,
    ) -> Result<(WinHttpGuard, WinHttpGuard, WinHttpGuard), String> {
        let url_w: Vec<u16> = url.encode_utf16().chain(std::iter::once(0)).collect();
        let mut host_buf = vec![0u16; 512];
        let mut path_buf = vec![0u16; 4096];
        let mut extra_buf = vec![0u16; 8192];
        let mut comps = UrlComponentsW {
            dw_struct_size: std::mem::size_of::<UrlComponentsW>() as u32,
            lpsz_scheme: std::ptr::null_mut(),
            dw_scheme_length: 0,
            n_scheme: 0,
            lpsz_host_name: host_buf.as_mut_ptr(),
            dw_host_name_length: host_buf.len() as u32,
            n_port: 0,
            lpsz_user_name: std::ptr::null_mut(),
            dw_user_name_length: 0,
            lpsz_password: std::ptr::null_mut(),
            dw_password_length: 0,
            lpsz_url_path: path_buf.as_mut_ptr(),
            dw_url_path_length: path_buf.len() as u32,
            lpsz_extra_info: extra_buf.as_mut_ptr(),
            dw_extra_info_length: extra_buf.len() as u32,
        };
        if unsafe { WinHttpCrackUrl(url_w.as_ptr(), 0, 0, &mut comps) } == 0 {
            return Err("无效的传输请求地址".into());
        }
        let host_w: Vec<u16> = host_buf[..comps.dw_host_name_length as usize]
            .iter()
            .copied()
            .chain(std::iter::once(0))
            .collect();
        let mut object_w: Vec<u16> = path_buf[..comps.dw_url_path_length as usize].to_vec();
        if comps.dw_extra_info_length > 0 {
            object_w.extend_from_slice(&extra_buf[..comps.dw_extra_info_length as usize]);
        }
        if object_w.is_empty() {
            object_w.push(b'/' as u16);
        }
        object_w.push(0);

        let agent_w: Vec<u16> = "Qlink-Desktop/2.1\0".encode_utf16().collect();
        let mut h_session = unsafe {
            WinHttpOpen(
                agent_w.as_ptr(),
                WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY,
                std::ptr::null(),
                std::ptr::null(),
                0,
            )
        };
        if h_session.is_null() {
            h_session = unsafe {
                WinHttpOpen(
                    agent_w.as_ptr(),
                    WINHTTP_ACCESS_TYPE_DEFAULT_PROXY,
                    std::ptr::null(),
                    std::ptr::null(),
                    0,
                )
            };
        }
        if h_session.is_null() {
            return Err("初始化系统网络组件失败".into());
        }
        let session = WinHttpGuard(h_session);
        unsafe {
            WinHttpSetTimeouts(h_session, 10_000, 15_000, 120_000, 120_000);
        }

        let h_conn = unsafe { WinHttpConnect(h_session, host_w.as_ptr(), comps.n_port, 0) };
        if h_conn.is_null() {
            return Err("无法连接 Hub 服务器".into());
        }
        let conn = WinHttpGuard(h_conn);

        let verb_w: Vec<u16> = verb.encode_utf16().chain(std::iter::once(0)).collect();
        let req_flags = if comps.n_scheme == INTERNET_SCHEME_HTTPS {
            WINHTTP_FLAG_SECURE
        } else {
            0
        };
        let h_req = unsafe {
            WinHttpOpenRequest(
                h_conn,
                verb_w.as_ptr(),
                object_w.as_ptr(),
                std::ptr::null(),
                std::ptr::null(),
                std::ptr::null(),
                req_flags,
            )
        };
        if h_req.is_null() {
            return Err("创建 HTTP 传输请求失败".into());
        }
        Ok((session, conn, WinHttpGuard(h_req)))
    }

    fn query_status_code(h_req: *mut c_void) -> u32 {
        let mut status_code: u32 = 0;
        let mut status_sz: u32 = std::mem::size_of::<u32>() as u32;
        unsafe {
            WinHttpQueryHeaders(
                h_req,
                WINHTTP_QUERY_STATUS_CODE | WINHTTP_QUERY_FLAG_NUMBER,
                std::ptr::null(),
                &mut status_code as *mut u32 as *mut c_void,
                &mut status_sz,
                std::ptr::null_mut(),
            );
        }
        status_code
    }

    fn query_content_length(h_req: *mut c_void) -> u64 {
        let mut cl_buf = [0u16; 64];
        let mut cl_sz = (cl_buf.len() * 2) as u32;
        if unsafe {
            WinHttpQueryHeaders(
                h_req,
                WINHTTP_QUERY_CONTENT_LENGTH,
                std::ptr::null(),
                cl_buf.as_mut_ptr() as *mut c_void,
                &mut cl_sz,
                std::ptr::null_mut(),
            )
        } != 0
        {
            let n = (cl_sz as usize / 2).min(cl_buf.len());
            String::from_utf16_lossy(&cl_buf[..n])
                .trim_matches('\0')
                .trim()
                .parse::<u64>()
                .unwrap_or(0)
        } else {
            0
        }
    }

    fn read_small_body(h_req: *mut c_void, limit: usize) -> Vec<u8> {
        let mut out = Vec::new();
        let mut buf = [0u8; 8192];
        while out.len() < limit {
            let mut n: u32 = 0;
            let to_read = buf.len().min(limit - out.len()) as u32;
            let ok = unsafe {
                WinHttpReadData(h_req, buf.as_mut_ptr() as *mut c_void, to_read, &mut n)
            };
            if ok == 0 || n == 0 {
                break;
            }
            out.extend_from_slice(&buf[..n as usize]);
        }
        out
    }

    pub fn download_to_file(
        app: &AppHandle,
        url: &str,
        token: &str,
        dest_path: &std::path::Path,
        tag: Option<&str>,
    ) -> Result<u64, String> {
        if let Some(parent) = dest_path.parent() {
            if !parent.as_os_str().is_empty() {
                std::fs::create_dir_all(parent)
                    .map_err(|e| format!("创建本地保存目录失败: {e}"))?;
            }
        }
        let (_session, _conn, req) = open_request("GET", url)?;
        let headers_w: Vec<u16> = format!("Authorization: Bearer {token}\r\n")
            .encode_utf16()
            .chain(std::iter::once(0))
            .collect();
        if unsafe {
            WinHttpSendRequest(
                req.0,
                headers_w.as_ptr(),
                u32::MAX,
                std::ptr::null(),
                0,
                0,
                0,
            )
        } == 0
        {
            return Err(format!(
                "连接 Hub 失败 ({})",
                std::io::Error::last_os_error()
            ));
        }
        if unsafe { WinHttpReceiveResponse(req.0, std::ptr::null_mut()) } == 0 {
            return Err(format!(
                "等待手机文件响应超时 ({})",
                std::io::Error::last_os_error()
            ));
        }
        let status = query_status_code(req.0);
        if !(200..300).contains(&status) {
            let err_body = read_small_body(req.0, 64 * 1024);
            return Err(extract_hub_error_msg(status, &err_body));
        }

        let total = query_content_length(req.0);
        let part_path = PathBuf::from(format!("{}.qlinkpart", dest_path.display()));
        let mut file = std::fs::File::create(&part_path)
            .map_err(|e| format!("创建临时下载文件失败: {e}"))?;
        let mut buf = vec![0u8; 64 * 1024];
        let mut received: u64 = 0;
        let mut last_emit = Instant::now() - Duration::from_millis(200);

        loop {
            let mut bytes_read: u32 = 0;
            let ok = unsafe {
                WinHttpReadData(
                    req.0,
                    buf.as_mut_ptr() as *mut c_void,
                    buf.len() as u32,
                    &mut bytes_read,
                )
            };
            if ok == 0 {
                drop(file);
                let _ = std::fs::remove_file(&part_path);
                return Err(format!("下载中断 ({})", std::io::Error::last_os_error()));
            }
            if bytes_read == 0 {
                break;
            }
            if let Err(e) = file.write_all(&buf[..bytes_read as usize]) {
                drop(file);
                let _ = std::fs::remove_file(&part_path);
                return Err(format!("写入本地文件失败: {e}"));
            }
            received += bytes_read as u64;
            if let Some(t) = tag {
                if last_emit.elapsed() >= Duration::from_millis(100) {
                    last_emit = Instant::now();
                    let _ = app.emit(
                        "file-transfer-progress",
                        serde_json::json!({ "tag": t, "done": received, "total": total }),
                    );
                }
            }
        }
        if let Err(e) = file.flush() {
            drop(file);
            let _ = std::fs::remove_file(&part_path);
            return Err(format!("刷新本地文件失败: {e}"));
        }
        drop(file);
        if let Err(e) = std::fs::rename(&part_path, dest_path) {
            let _ = std::fs::remove_file(&part_path);
            return Err(format!("保存目标文件失败: {e}"));
        }
        if let Some(t) = tag {
            let _ = app.emit(
                "file-transfer-progress",
                serde_json::json!({ "tag": t, "done": received, "total": total.max(received) }),
            );
        }
        Ok(received)
    }

    pub fn upload_from_file(
        app: &AppHandle,
        url: &str,
        token: &str,
        local_path: &std::path::Path,
        tag: Option<&str>,
    ) -> Result<u64, String> {
        let mut file =
            std::fs::File::open(local_path).map_err(|e| format!("打开本地文件失败: {e}"))?;
        let file_len = file
            .metadata()
            .map_err(|e| format!("读取本地文件信息失败: {e}"))?
            .len();

        let (_session, _conn, req) = open_request("POST", url)?;
        let (headers_str, total_len_arg) = if file_len < u32::MAX as u64 {
            (
                format!(
                    "Authorization: Bearer {token}\r\nContent-Type: application/octet-stream\r\n"
                ),
                file_len as u32,
            )
        } else {
            (
                format!(
                    "Authorization: Bearer {token}\r\nContent-Type: application/octet-stream\r\nContent-Length: {file_len}\r\n"
                ),
                u32::MAX,
            )
        };
        let headers_w: Vec<u16> = headers_str
            .encode_utf16()
            .chain(std::iter::once(0))
            .collect();

        if unsafe {
            WinHttpSendRequest(
                req.0,
                headers_w.as_ptr(),
                u32::MAX,
                std::ptr::null(),
                0,
                total_len_arg,
                0,
            )
        } == 0
        {
            return Err(format!(
                "发起上传请求失败 ({})",
                std::io::Error::last_os_error()
            ));
        }

        let mut buf = vec![0u8; 64 * 1024];
        let mut sent: u64 = 0;
        let mut last_emit = Instant::now() - Duration::from_millis(200);
        loop {
            let n = file
                .read(&mut buf)
                .map_err(|e| format!("读取本地文件失败: {e}"))?;
            if n == 0 {
                break;
            }
            let mut offset = 0usize;
            while offset < n {
                let mut written: u32 = 0;
                let ok = unsafe {
                    WinHttpWriteData(
                        req.0,
                        buf[offset..n].as_ptr() as *const c_void,
                        (n - offset) as u32,
                        &mut written,
                    )
                };
                if ok == 0 || written == 0 {
                    return Err(format!(
                        "上传数据中断 ({})",
                        std::io::Error::last_os_error()
                    ));
                }
                offset += written as usize;
                sent += written as u64;
            }
            if let Some(t) = tag {
                if last_emit.elapsed() >= Duration::from_millis(100) {
                    last_emit = Instant::now();
                    let _ = app.emit(
                        "file-transfer-progress",
                        serde_json::json!({ "tag": t, "done": sent, "total": file_len }),
                    );
                }
            }
        }

        if unsafe { WinHttpReceiveResponse(req.0, std::ptr::null_mut()) } == 0 {
            return Err(format!(
                "等待手机保存响应超时 ({})",
                std::io::Error::last_os_error()
            ));
        }
        let status = query_status_code(req.0);
        let resp_body = read_small_body(req.0, 64 * 1024);
        if !(200..300).contains(&status) {
            return Err(extract_hub_error_msg(status, &resp_body));
        }

        let reported = serde_json::from_slice::<serde_json::Value>(&resp_body)
            .ok()
            .and_then(|v| v.get("bytes").and_then(|b| b.as_u64()))
            .unwrap_or(sent);
        if let Some(t) = tag {
            let _ = app.emit(
                "file-transfer-progress",
                serde_json::json!({ "tag": t, "done": file_len, "total": file_len }),
            );
        }
        Ok(reported)
    }
}

#[tauri::command]
#[allow(clippy::too_many_arguments)]
async fn mobile_download_file(
    app: AppHandle,
    state: State<'_, AppState>,
    hub_http: String,
    token: String,
    target_device_id: String,
    remote_path: String,
    local_save_path: String,
    tag: Option<String>,
) -> Result<u64, String> {
    let base = normalize_mobile_hub_url(&hub_http)?;
    let bearer = validate_bearer_token(&token)?;
    let target_id = validate_device_id(&target_device_id)?;
    ensure_not_self_target(&state, &target_id)?;
    let safe_remote = validate_path_arg(&remote_path, "手机文件路径")?;
    let safe_local = validate_path_arg(&local_save_path, "本地保存路径")?;
    let progress_tag = tag
        .map(|t| t.chars().filter(|c| !c.is_control()).take(128).collect::<String>())
        .filter(|t| !t.is_empty());

    let url = format!(
        "{base}/api/mobile-files/download?target_device_id={}&path={}",
        url_encode_component(&target_id),
        url_encode_component(&safe_remote),
    );
    let dest = PathBuf::from(safe_local);

    tokio::task::spawn_blocking(move || {
        #[cfg(windows)]
        {
            winhttp_mobile::download_to_file(&app, &url, &bearer, &dest, progress_tag.as_deref())
        }
        #[cfg(not(windows))]
        {
            let _ = (&app, &url, &bearer, &dest, &progress_tag);
            Err("当前平台暂不支持手机文件桥接下载".into())
        }
    })
    .await
    .map_err(|e| format!("下载线程异常: {e}"))?
}

#[tauri::command]
#[allow(clippy::too_many_arguments)]
async fn mobile_upload_file(
    app: AppHandle,
    state: State<'_, AppState>,
    hub_http: String,
    token: String,
    target_device_id: String,
    remote_dir: String,
    local_file_path: String,
    tag: Option<String>,
) -> Result<u64, String> {
    let base = normalize_mobile_hub_url(&hub_http)?;
    let bearer = validate_bearer_token(&token)?;
    let target_id = validate_device_id(&target_device_id)?;
    ensure_not_self_target(&state, &target_id)?;
    let safe_dir = remote_dir.trim().to_string();
    if safe_dir.len() > 4096 || safe_dir.chars().any(|c| c.is_control()) {
        return Err("手机目标目录包含非法字符".into());
    }
    let safe_local = validate_path_arg(&local_file_path, "本地文件路径")?;
    let local_path = PathBuf::from(&safe_local);
    let file_name = local_path
        .file_name()
        .and_then(|s| s.to_str())
        .map(str::trim)
        .filter(|s| !s.is_empty() && *s != "." && *s != "..")
        .ok_or_else(|| "无效的本地文件名".to_string())?
        .to_string();
    let progress_tag = tag
        .map(|t| t.chars().filter(|c| !c.is_control()).take(128).collect::<String>())
        .filter(|t| !t.is_empty());

    let url = format!(
        "{base}/api/mobile-files/upload?target_device_id={}&dir={}&name={}",
        url_encode_component(&target_id),
        url_encode_component(&safe_dir),
        url_encode_component(&file_name),
    );

    tokio::task::spawn_blocking(move || {
        #[cfg(windows)]
        {
            winhttp_mobile::upload_from_file(
                &app,
                &url,
                &bearer,
                &local_path,
                progress_tag.as_deref(),
            )
        }
        #[cfg(not(windows))]
        {
            let _ = (&app, &url, &bearer, &local_path, &progress_tag);
            Err("当前平台暂不支持手机文件桥接上传".into())
        }
    })
    .await
    .map_err(|e| format!("上传线程异常: {e}"))?
}

#[tauri::command]
async fn remote_lock_host(
    app: AppHandle,
    state: State<'_, AppState>,
    hub_ws_url: String,
    target_device_id: String,
    assist_code: Option<String>,
    proxy_url: Option<String>,
) -> Result<(), String> {
    let ws_url = validate_ws_url(&hub_ws_url)?.to_string();
    let target_id = validate_device_id(&target_device_id)?;
    ensure_not_self_target(&state, &target_id)?;
    ensure_remote_control_allowed(&state, &target_id, true)?;
    let safe_code = validate_optional_assist_code(&assist_code)?;
    let safe_proxy = validate_optional_proxy_url(&proxy_url)?;
    let bin = resolve_companion_bin(&app, "qlink-viewer-win")?;
    let identity_path = state.identity_path.clone();

    tauri::async_runtime::spawn_blocking(move || {
        let mut cmd = Command::new(&bin);
        #[cfg(windows)]
        cmd.creation_flags(CREATE_NO_WINDOW);
        cmd.arg("--hub-url")
            .arg(&ws_url)
            .arg("--identity")
            .arg(&identity_path)
            .arg("--target")
            .arg(&target_id)
            .arg("--lock-host");
        if let Some(code) = safe_code {
            cmd.arg("--assist-code").arg(code);
        }
        if let Some(proxy) = safe_proxy {
            cmd.env("QLINK_PROXY_URL", proxy);
        }
        let output = cmd.output().map_err(|e| format!("发送锁屏指令失败: {e}"))?;
        if !output.status.success() {
            return Err(format_command_failure(&output, "发送锁屏指令失败"));
        }
        Ok(())
    })
    .await
    .map_err(|e| format!("后台任务异常: {e}"))?
}

#[tauri::command]
async fn send_wol(
    app: AppHandle,
    state: State<'_, AppState>,
    mac: String,
    hub_ws_url: Option<String>,
    relay_device_id: Option<String>,
    proxy_url: Option<String>,
) -> Result<(), String> {
    let safe_mac = validate_mac_spec(&mac)?;
    let safe_proxy = validate_optional_proxy_url(&proxy_url)?;
    if let Some(controller) = has_active_incoming_control(&state) {
        return Err(format!(
            "本机正在被「{controller}」远程控制中，禁止在被控期间操控其他设备"
        ));
    }
    if let (Some(ws), Some(target)) = (hub_ws_url, relay_device_id) {
        let valid_ws = validate_ws_url(&ws)?.to_string();
        let valid_target = validate_device_id(&target)?;
        ensure_remote_control_allowed(&state, &valid_target, true)?;
        let bin = resolve_companion_bin(&app, "qlink-viewer-win")?;
        let identity_path = state.identity_path.clone();
        tauri::async_runtime::spawn_blocking(move || {
            let mut cmd = Command::new(&bin);
            #[cfg(windows)]
            cmd.creation_flags(CREATE_NO_WINDOW);
            cmd.arg("--hub-url")
                .arg(&valid_ws)
                .arg("--identity")
                .arg(&identity_path)
                .arg("--target")
                .arg(&valid_target)
                .arg("--wol")
                .arg(&safe_mac);
            if let Some(proxy) = safe_proxy {
                cmd.env("QLINK_PROXY_URL", proxy);
            }
            let output = cmd.output().map_err(|e| format!("中继 WoL 唤醒失败: {e}"))?;
            if !output.status.success() {
                return Err(format_command_failure(&output, "中继 WoL 唤醒失败"));
            }
            Ok(())
        })
        .await
        .map_err(|e| format!("后台任务异常: {e}"))?
    } else {
        tauri::async_runtime::spawn_blocking(move || {
            qlink_advanced::wol::send_magic_packet(&safe_mac, None)
                .map(|_| ())
                .map_err(|e| e.to_string())
        })
        .await
        .map_err(|e| format!("后台任务异常: {e}"))?
    }
}

#[cfg(windows)]
fn acquire_single_instance_or_focus(started_silently: bool) -> Option<*mut std::ffi::c_void> {
    // Allow isolated test launches when WEBVIEW2_USER_DATA_FOLDER is explicitly overridden
    if std::env::var_os("WEBVIEW2_USER_DATA_FOLDER").is_some() {
        return Some(std::ptr::null_mut());
    }
    const ERROR_ALREADY_EXISTS: u32 = 183;
    const ASFW_ANY: u32 = 0xFFFF_FFFF;
    const EVENT_MODIFY_STATE: u32 = 0x0002;
    const SW_SHOW: i32 = 5;
    const SW_RESTORE: i32 = 9;
    #[link(name = "kernel32")]
    extern "system" {
        fn CreateMutexW(
            attrs: *const std::ffi::c_void,
            initial_owner: i32,
            name: *const u16,
        ) -> *mut std::ffi::c_void;
        fn GetLastError() -> u32;
        fn OpenEventW(desired_access: u32, inherit: i32, name: *const u16) -> *mut std::ffi::c_void;
        fn SetEvent(handle: *mut std::ffi::c_void) -> i32;
        fn CloseHandle(handle: *mut std::ffi::c_void) -> i32;
    }
    #[link(name = "user32")]
    extern "system" {
        fn AllowSetForegroundWindow(process_id: u32) -> i32;
        fn FindWindowW(class_name: *const u16, window_name: *const u16) -> *mut std::ffi::c_void;
        fn IsIconic(hwnd: *mut std::ffi::c_void) -> i32;
        fn PostMessageW(hwnd: *mut std::ffi::c_void, msg: u32, wparam: usize, lparam: isize) -> i32;
        fn ShowWindow(hwnd: *mut std::ffi::c_void, cmd_show: i32) -> i32;
        fn SetForegroundWindow(hwnd: *mut std::ffi::c_void) -> i32;
    }
    let name: Vec<u16> = SINGLE_INSTANCE_MUTEX
        .encode_utf16()
        .collect();
    unsafe {
        let handle = CreateMutexW(std::ptr::null(), 1, name.as_ptr());
        if !handle.is_null() && GetLastError() == ERROR_ALREADY_EXISTS {
            if !started_silently {
                let _ = AllowSetForegroundWindow(ASFW_ANY);

                // Signal the existing instance's wake listener so it runs full show_and_focus_main_window
                // (clears skip_taskbar, applies theme chrome on first show, and restores foreground focus).
                let ev_name: Vec<u16> = SINGLE_INSTANCE_WAKE_EVENT.encode_utf16().collect();
                let ev = OpenEventW(EVENT_MODIFY_STATE, 0, ev_name.as_ptr());
                if !ev.is_null() {
                    let _ = SetEvent(ev);
                    let _ = CloseHandle(ev);
                }

                // Also locate hidden/visible window directly via FindWindowW and send WM_QLINK_SHOW_MAIN + fallback show/focus.
                let title: Vec<u16> = MAIN_WINDOW_TITLE.encode_utf16().collect();
                let hwnd = FindWindowW(std::ptr::null(), title.as_ptr());
                if !hwnd.is_null() {
                    let _ = PostMessageW(hwnd, WM_QLINK_SHOW_MAIN, 0, 0);
                    if IsIconic(hwnd) != 0 {
                        let _ = ShowWindow(hwnd, SW_RESTORE);
                    } else {
                        let _ = ShowWindow(hwnd, SW_SHOW);
                    }
                    let _ = SetForegroundWindow(hwnd);
                }
            }
            return None;
        }
        Some(handle)
    }
}

#[cfg(windows)]
fn spawn_single_instance_wake_listener(app: AppHandle) {
    const INFINITE: u32 = 0xFFFF_FFFF;
    const WAIT_OBJECT_0: u32 = 0;
    #[link(name = "kernel32")]
    extern "system" {
        fn CreateEventW(
            attrs: *const std::ffi::c_void,
            manual_reset: i32,
            initial_state: i32,
            name: *const u16,
        ) -> *mut std::ffi::c_void;
        fn WaitForSingleObject(handle: *mut std::ffi::c_void, millis: u32) -> u32;
    }
    let _ = std::thread::Builder::new()
        .name("qlink-single-instance-wake".into())
        .spawn(move || {
            let ev_name: Vec<u16> = SINGLE_INSTANCE_WAKE_EVENT.encode_utf16().collect();
            let ev = unsafe { CreateEventW(std::ptr::null(), 0, 0, ev_name.as_ptr()) };
            if ev.is_null() {
                return;
            }
            loop {
                let wait_res = unsafe { WaitForSingleObject(ev, INFINITE) };
                if wait_res != WAIT_OBJECT_0 {
                    break;
                }
                let app_ui = app.clone();
                let _ = app.run_on_main_thread(move || {
                    show_and_focus_main_window(&app_ui);
                });
            }
        });
}

fn probe_proxy_tcp(proxy_url: &str) -> Result<(u64, String), String> {
    use std::io::{Read, Write};
    use std::net::{TcpStream, ToSocketAddrs};
    use std::time::{Duration, Instant};

    let (host, port) = parse_validated_proxy_host_port(proxy_url)?;
    let is_socks5 = proxy_url.trim().starts_with("socks5://");
    let addr_spec = if host.contains(':') {
        format!("[{host}]:{port}")
    } else {
        format!("{host}:{port}")
    };
    let start = Instant::now();
    let sock_addr = addr_spec
        .to_socket_addrs()
        .map_err(|e| format!("无法解析代理地址 {addr_spec}: {e}"))?
        .next()
        .ok_or_else(|| format!("代理地址 {addr_spec} 无可用 IP"))?;

    let mut stream = TcpStream::connect_timeout(&sock_addr, Duration::from_millis(2800))
        .map_err(|e| format!("无法连接代理 {addr_spec}: {e}"))?;
    let _ = stream.set_read_timeout(Some(Duration::from_millis(2200)));
    let _ = stream.set_write_timeout(Some(Duration::from_millis(2200)));

    if is_socks5 {
        // RFC 1928 greeting offering No-Auth (0x00) and User/Pass (0x02)
        stream
            .write_all(&[0x05, 0x02, 0x00, 0x02])
            .map_err(|e| format!("SOCKS5 握手发送失败: {e}"))?;
        let mut reply = [0u8; 2];
        stream
            .read_exact(&mut reply)
            .map_err(|e| format!("SOCKS5 握手响应超时或非 SOCKS5 端口: {e}"))?;
        if reply[0] != 0x05 || reply[1] == 0xFF {
            return Err("代理端口拒绝 SOCKS5 协议或认证方式不匹配".into());
        }
    }
    let rtt = start.elapsed().as_millis() as u64;
    let proto = if is_socks5 { "SOCKS5" } else { "HTTP" };
    Ok((rtt, format!("{proto} 代理 {addr_spec} 连通正常 ({rtt} ms)")))
}

#[tauri::command]
async fn test_proxy_connectivity(
    proxy_url: String,
    target_http_url: Option<String>,
) -> Result<ProxyTestReport, String> {
    let _ = target_http_url;
    let valid = validate_optional_proxy_url(&Some(proxy_url))?
        .ok_or_else(|| "请输入有效的代理地址".to_string())?;
    let res = tauri::async_runtime::spawn_blocking(move || probe_proxy_tcp(&valid))
        .await
        .map_err(|e| format!("代理检测任务异常: {e}"))?;
    match res {
        Ok((latency_ms, detail)) => Ok(ProxyTestReport {
            ok: true,
            latency_ms,
            detail,
        }),
        Err(detail) => Ok(ProxyTestReport {
            ok: false,
            latency_ms: 0,
            detail,
        }),
    }
}

#[tauri::command]
async fn run_network_diag(
    proxy_url: Option<String>,
) -> Result<qlink_net::diag::NetworkDiagReport, String> {
    let safe_proxy = validate_optional_proxy_url(&proxy_url)?;
    let mut report = qlink_net::diag::run_network_diagnostics(None)
        .await
        .map_err(|e| format!("网络诊断失败: {e}"))?;
    if let Some(proxy) = safe_proxy {
        if let Ok(res) = tauri::async_runtime::spawn_blocking(move || probe_proxy_tcp(&proxy)).await
        {
            match res {
                Ok((_, detail)) => report.recommendations.insert(0, format!("代理状态：{detail}")),
                Err(err) => report
                    .recommendations
                    .insert(0, format!("代理异常：{err}（请检查代理设置）")),
            }
        }
    }
    Ok(report)
}

const APP_VERSION: &str = match option_env!("QLINK_BUILD_VERSION") {
    Some(v) => v,
    None => env!("CARGO_PKG_VERSION"),
};

#[tauri::command]
fn get_app_channel() -> serde_json::Value {
    serde_json::json!({
        "channel": CHANNEL_STR,
        "is_dev": ENABLE_DEV_TELEMETRY,
        "is_lab": IS_LAB_CHANNEL,
        "local_only": IS_LAB_CHANNEL,
        "version": APP_VERSION,
        "app_name": APP_DIR_NAME,
        "log_dir": dev_logs_dir().to_string_lossy(),
    })
}

#[tauri::command]
#[allow(clippy::too_many_arguments)]
fn dev_log_event(
    level: String,
    phase: String,
    domain: String,
    action: String,
    outcome: String,
    duration_ms: Option<u64>,
    trace_id: Option<String>,
    session_id: Option<String>,
    data_json: Option<String>,
) -> u64 {
    qlink_media::diagnostics::dev_telemetry().emit(
        &level,
        &phase,
        &domain,
        &action,
        &outcome,
        duration_ms.unwrap_or(0),
        trace_id.as_deref().unwrap_or(""),
        session_id.as_deref().unwrap_or(""),
        data_json.as_deref().unwrap_or(""),
    )
}

#[tauri::command]
fn dev_mark_anomaly(note: Option<String>, phase: Option<String>, session_id: Option<String>) -> u64 {
    qlink_media::diagnostics::dev_telemetry().mark_anomaly(
        note.as_deref().unwrap_or("用户标记异常"),
        phase.as_deref().unwrap_or("IDLE"),
        session_id.as_deref().unwrap_or(""),
    )
}

fn read_latest_jsonl_tail(dir: &std::path::Path, prefix: &str, max_lines: usize) -> Vec<serde_json::Value> {
    let Ok(rd) = std::fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut files: Vec<(std::time::SystemTime, PathBuf)> = rd
        .flatten()
        .filter_map(|ent| {
            let p = ent.path();
            let name = p.file_name()?.to_str()?;
            if name.starts_with(prefix) && name.ends_with(".jsonl") {
                Some((ent.metadata().ok()?.modified().ok()?, p))
            } else {
                None
            }
        })
        .collect();
    files.sort_by_key(|(t, _)| *t);
    let Some((_, latest)) = files.pop() else {
        return Vec::new();
    };
    let Ok(text) = std::fs::read_to_string(&latest) else {
        return Vec::new();
    };
    let lines: Vec<&str> = text.lines().collect();
    let start = lines.len().saturating_sub(max_lines);
    lines[start..]
        .iter()
        .filter_map(|l| serde_json::from_str::<serde_json::Value>(l).ok())
        .collect()
}

#[tauri::command]
fn dev_poll_events(since_seq: Option<u64>, limit: Option<usize>) -> serde_json::Value {
    let raw = qlink_media::diagnostics::dev_telemetry()
        .poll_since_json(since_seq.unwrap_or(0), limit.unwrap_or(150));
    let mut val: serde_json::Value =
        serde_json::from_str(&raw).unwrap_or_else(|_| serde_json::json!({ "events": [] }));
    let ldir = dev_logs_dir();
    let host_tail = read_latest_jsonl_tail(&ldir, "host-", 12);
    let viewer_tail = read_latest_jsonl_tail(&ldir, "viewer-", 12);
    let latest_host_snap = host_tail
        .iter()
        .rev()
        .find(|v| v.get("domain").and_then(|d| d.as_str()) == Some("conn_snapshot"))
        .cloned()
        .unwrap_or(serde_json::Value::Null);
    let latest_viewer_snap = viewer_tail
        .iter()
        .rev()
        .find(|v| v.get("domain").and_then(|d| d.as_str()) == Some("conn_snapshot"))
        .cloned()
        .unwrap_or(serde_json::Value::Null);
    if let Some(obj) = val.as_object_mut() {
        obj.insert("latest_host_snapshot".into(), latest_host_snap);
        obj.insert("latest_viewer_snapshot".into(), latest_viewer_snap);
    }
    val
}

#[tauri::command]
fn dev_clear_events() {
    qlink_media::diagnostics::dev_telemetry().clear_ring();
}

#[tauri::command]
async fn dev_export_zip_bundle(
    state: State<'_, AppState>,
    slice_only: Option<bool>,
    save_to_downloads: Option<bool>,
    proxy_url: Option<String>,
) -> Result<serde_json::Value, String> {
    use base64::Engine as _;
    let _ = validate_optional_proxy_url(&proxy_url)?;
    let slice = slice_only.unwrap_or(false);
    let ts_secs = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs();
    let ldir = dev_logs_dir();
    let mut extra_owned: Vec<(String, Vec<u8>)> = Vec::new();
    for prefix in ["host-", "viewer-"] {
        let items = read_latest_jsonl_tail(&ldir, prefix, if slice { 120 } else { 4000 });
        if !items.is_empty() {
            let mut buf = String::new();
            for item in items {
                buf.push_str(&item.to_string());
                buf.push('\n');
            }
            extra_owned.push((format!("{prefix}latest.jsonl"), buf.into_bytes()));
        }
    }
    let net_report = qlink_net::diag::run_network_diagnostics(None).await.ok();
    let summary = serde_json::json!({
        "schema": "qlink-dev-diag-v2",
        "channel": CHANNEL_STR,
        "slice_only": slice,
        "exported_at_unix": ts_secs,
        "client_version": env!("CARGO_PKG_VERSION"),
        "device_id": state.identity.device_id,
        "network_diag": net_report,
    })
    .to_string();
    extra_owned.push(("summary.json".to_string(), summary.into_bytes()));
    let extra_refs: Vec<(&str, &[u8])> = extra_owned
        .iter()
        .map(|(k, v)| (k.as_str(), v.as_slice()))
        .collect();
    let zip_bytes = qlink_media::diagnostics::dev_telemetry().export_zip_bytes(slice, &extra_refs);
    let mut saved_path = String::new();
    if save_to_downloads.unwrap_or(true) {
        let out_dir = ensure_safe_user_folder(&get_default_download_dir())?;
        let tag = if slice { "slice" } else { "full" };
        let out_path = out_dir.join(format!("qlink-dev-diag-{tag}-{ts_secs}.qlink-diag.zip"));
        std::fs::write(&out_path, &zip_bytes).map_err(|e| format!("写入诊断包失败: {e}"))?;
        saved_path = out_path.to_string_lossy().to_string();
    }
    let b64 = if !save_to_downloads.unwrap_or(true) {
        Some(base64::engine::general_purpose::STANDARD.encode(&zip_bytes))
    } else {
        None
    };
    Ok(serde_json::json!({
        "path": saved_path,
        "bytes": zip_bytes.len(),
        "slice_only": slice,
        "zip_base64": b64,
    }))
}

#[tauri::command]
async fn export_diagnostics_bundle(
    state: State<'_, AppState>,
    proxy_url: Option<String>,
) -> Result<serde_json::Value, String> {
    use std::io::Write;
    let _ = validate_optional_proxy_url(&proxy_url)?;
    let host_flight_path = directories::ProjectDirs::from("io", "qlink", APP_DIR_NAME)
        .map(|p| p.data_local_dir().join("diag").join("host-flight.json"))
        .unwrap_or_else(|| std::env::temp_dir().join("qlink-host-flight.json"));

    let mut host_running = false;
    let mut child_ipc_requested = false;
    let export_cmd = serde_json::json!({
        "type": "export_diag",
        "path": host_flight_path.to_string_lossy(),
    })
    .to_string();
    {
        let mut hp = lock_unpoisoned(&state.host_proc);
        if let Some(child) = hp.as_mut() {
            if matches!(child.try_wait(), Ok(None)) {
                host_running = true;
                child_ipc_requested = true;
                if let Some(ref mut stdin) = child.stdin {
                    let _ = writeln!(stdin, "{export_cmd}");
                    let _ = stdin.flush();
                }
            }
        }
    }
    if !host_running {
        let pipe_resp = tokio::task::spawn_blocking(|| {
            if query_host_service_status().running {
                send_host_pipe_command(r#"{"type":"export_diag"}"#)
            } else {
                None
            }
        })
        .await
        .ok()
        .flatten();
        if let Some(resp) = pipe_resp {
            host_running = true;
            if let Some(diag_json) = resp.get("diag_json").and_then(|v| v.as_str()) {
                if diag_json.len() <= 4 * 1024 * 1024 {
                    if let Some(parent) = host_flight_path.parent() {
                        let _ = std::fs::create_dir_all(parent);
                    }
                    let _ = std::fs::write(&host_flight_path, diag_json.as_bytes());
                }
            }
        }
    }
    if child_ipc_requested {
        tokio::time::sleep(Duration::from_millis(160)).await;
    }

    let host_flight: serde_json::Value = std::fs::read(&host_flight_path)
        .ok()
        .filter(|b| b.len() <= 4 * 1024 * 1024)
        .and_then(|b| serde_json::from_slice(&b).ok())
        .unwrap_or(serde_json::Value::Null);
    let host_events = host_flight
        .get("event_count")
        .and_then(|v| v.as_u64())
        .unwrap_or(0);

    let viewer_flight_path = directories::ProjectDirs::from("io", "qlink", APP_DIR_NAME)
        .map(|p| p.data_local_dir().join("diag").join("viewer-flight.json"))
        .unwrap_or_else(|| std::env::temp_dir().join("qlink-viewer-flight.json"));
    let viewer_flight: serde_json::Value = std::fs::read(&viewer_flight_path)
        .ok()
        .filter(|b| b.len() <= 4 * 1024 * 1024)
        .and_then(|b| serde_json::from_slice(&b).ok())
        .unwrap_or(serde_json::Value::Null);
    let viewer_events = viewer_flight
        .get("event_count")
        .and_then(|v| v.as_u64())
        .unwrap_or(0);

    let net_report = qlink_net::diag::run_network_diagnostics(None).await.ok();
    let active_viewers = {
        let mut procs = lock_unpoisoned(&state.viewer_procs);
        procs.retain(|_, ch| matches!(ch.try_wait(), Ok(None)));
        procs.len()
    };
    let incoming_sessions = lock_unpoisoned(&state.incoming_sessions).len();
    let local_hub_running = is_child_alive(&state.hub_proc);
    let ts_secs = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs();

    let out_dir = ensure_safe_user_folder(&get_default_download_dir())?;
    let out_path = out_dir.join(format!("qlink-diag-{ts_secs}.qlink-diag.zip"));
    let summary_json = qlink_media::diagnostics::redact_sensitive_text(
        &serde_json::to_string_pretty(&serde_json::json!({
            "schema": "qlink-diag-bundle-v2",
            "redacted": true,
            "exported_at_unix": ts_secs,
            "client_version": env!("CARGO_PKG_VERSION"),
            "runtime": {
                "host_running": host_running,
                "local_hub_running": local_hub_running,
                "active_viewers": active_viewers,
                "incoming_sessions": incoming_sessions,
            },
            "network_diag": net_report,
        }))
        .map_err(|e| format!("序列化诊断摘要失败: {e}"))?,
    );
    let host_json = qlink_media::diagnostics::redact_sensitive_text(
        &serde_json::to_string_pretty(&host_flight).unwrap_or_else(|_| "null".to_string()),
    );
    let viewer_json = qlink_media::diagnostics::redact_sensitive_text(
        &serde_json::to_string_pretty(&viewer_flight).unwrap_or_else(|_| "null".to_string()),
    );
    let zip_bytes = qlink_media::diagnostics::build_zip_archive(&[
        ("summary.json", summary_json.as_bytes()),
        ("host-flight.json", host_json.as_bytes()),
        ("viewer-flight.json", viewer_json.as_bytes()),
    ]);
    std::fs::write(&out_path, &zip_bytes).map_err(|e| format!("写入诊断包失败: {e}"))?;
    Ok(serde_json::json!({
        "path": out_path.to_string_lossy(),
        "bytes": zip_bytes.len(),
        "host_events": host_events,
        "viewer_events": viewer_events,
    }))
}

const GITHUB_REPO_PREFIX: &str = "https://github.com/Bireo/Qlink/";
const GITHUB_API_REPO_PREFIX: &str = "https://api.github.com/repos/Bireo/Qlink/";
const GITHUB_MIRROR_PREFIXES: &[&str] = &[
    "https://edgeone.gh-proxy.org/",
    "https://ghproxy.net/",
    "https://v6.gh-proxy.org/",
    "https://gh-proxy.org/",
    "https://gh-proxy.com/",
    "https://hk.gh-proxy.org/",
];

const UPDATE_MANIFEST_RACE_TIMEOUT_MS: i32 = 12_000;
const UPDATE_PROBE_TIMEOUT_MS: i32 = 2_500;
const UPDATE_PROBE_BYTES: usize = 64 * 1024;
const UPDATE_DIRECT_FAST_THRESHOLD_MS: u64 = 450;
const UPDATE_SLOW_GRACE_SECS: f64 = 6.0;
const UPDATE_SLOW_WINDOW_SECS: f64 = 5.0;
const UPDATE_SLOW_MIN_WINDOW_SECS: f64 = 4.5;
const UPDATE_SLOW_THRESHOLD_BPS: u64 = 150 * 1024; // 150 KiB/s (153_600 B/s)
const ROUTE_SLOW_FALLBACK_ERR: &str = "ROUTE_SLOW_FALLBACK";

fn is_canonical_github_repo_url(url: &str) -> bool {
    url.starts_with(GITHUB_REPO_PREFIX) && url.len() > GITHUB_REPO_PREFIX.len()
}

fn is_allowed_github_release_or_mirror_url(url: &str) -> bool {
    let trimmed = url.trim();
    if trimmed.is_empty()
        || trimmed.chars().any(|c| c.is_whitespace() || c.is_control())
        || trimmed.contains("..")
        || trimmed.contains('@')
        || trimmed.contains('\\')
        || trimmed.contains("/downloads/")
    {
        return false;
    }
    if is_canonical_github_repo_url(trimmed)
        || (trimmed.starts_with(GITHUB_API_REPO_PREFIX)
            && trimmed.len() > GITHUB_API_REPO_PREFIX.len())
    {
        return true;
    }
    for prefix in GITHUB_MIRROR_PREFIXES {
        if let Some(rest) = trimmed.strip_prefix(prefix) {
            if is_canonical_github_repo_url(rest) {
                return true;
            }
        }
    }
    false
}

fn is_allowed_update_download_url(url: &str) -> bool {
    let trimmed = url.trim();
    if is_allowed_github_release_or_mirror_url(trimmed) {
        return true;
    }
    if trimmed.chars().any(|c| c.is_whitespace() || c.is_control()) || trimmed.contains("..") {
        return false;
    }
    trimmed.starts_with("http://127.0.0.1:")
        || trimmed.starts_with("http://127.0.0.1/")
        || trimmed.starts_with("http://localhost:")
        || trimmed.starts_with("http://localhost/")
}

fn expand_github_urls_with_mirrors(urls: &[String]) -> Vec<String> {
    let mut out = Vec::new();
    let mut push_unique = |candidate: String| {
        if !candidate.is_empty() && !out.iter().any(|existing| existing == &candidate) {
            out.push(candidate);
        }
    };
    for raw in urls {
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            continue;
        }
        push_unique(trimmed.to_string());
        if is_canonical_github_repo_url(trimmed) {
            for prefix in GITHUB_MIRROR_PREFIXES {
                push_unique(format!("{prefix}{trimmed}"));
            }
        }
    }
    out
}

fn is_rejected_installer_content_type(content_type: Option<&str>) -> bool {
    let Some(ct) = content_type else {
        return false;
    };
    let lower = ct.to_ascii_lowercase();
    lower.contains("text/html")
        || lower.contains("application/json")
        || lower.contains("application/xhtml+xml")
}

fn validate_update_manifest_body(url: &str, body: &str) -> Result<(), String> {
    let trimmed = body.trim();
    if trimmed.is_empty() {
        return Err("更新清单内容为空".into());
    }
    let val: serde_json::Value =
        serde_json::from_str(trimmed).map_err(|_| "更新清单不是有效 JSON".to_string())?;
    let Some(obj) = val.as_object() else {
        return Err("更新清单格式无效".into());
    };
    if url.starts_with(GITHUB_API_REPO_PREFIX) {
        let tag = obj
            .get("tag_name")
            .and_then(|v| v.as_str())
            .map(str::trim)
            .unwrap_or("");
        if tag.is_empty() {
            return Err("GitHub Release API 缺少 tag_name".into());
        }
        return Ok(());
    }
    let version = obj
        .get("version")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .unwrap_or("");
    if version.is_empty() {
        return Err("更新清单缺少有效的 version 字段".into());
    }
    if let Some(win_val) = obj.get("windows") {
        if let Some(win_url_val) = win_val.get("url") {
            if !win_url_val.is_null() {
                let Some(win_url) = win_url_val.as_str() else {
                    return Err("更新清单 windows.url 格式无效".into());
                };
                let win_url = win_url.trim();
                if !is_canonical_github_repo_url(win_url)
                    || !is_allowed_github_release_or_mirror_url(win_url)
                {
                    return Err("更新清单 windows.url 非官方 GitHub 地址".into());
                }
            }
        }
    }
    Ok(())
}

fn order_download_routes_from_probes(
    expanded: &[String],
    primary_direct: Option<&str>,
    probe_results: &[(String, Duration)],
) -> Vec<String> {
    let mut ordered = Vec::with_capacity(expanded.len());
    let mut push_unique = |candidate: String| {
        if !candidate.is_empty() && !ordered.iter().any(|u| u == &candidate) {
            ordered.push(candidate);
        }
    };

    let mut direct_hit: Option<(String, Duration)> = None;
    let mut mirror_hits: Vec<(String, Duration)> = Vec::new();
    for (url, dur) in probe_results {
        if primary_direct.is_some_and(|d| d == url.as_str()) {
            direct_hit = Some((url.clone(), *dur));
        } else {
            mirror_hits.push((url.clone(), *dur));
        }
    }
    mirror_hits.sort_by_key(|(_, d)| *d);

    let direct_is_fast = direct_hit
        .as_ref()
        .is_some_and(|(_, d)| *d <= Duration::from_millis(UPDATE_DIRECT_FAST_THRESHOLD_MS));

    if direct_is_fast {
        if let Some((direct_url, _)) = direct_hit {
            push_unique(direct_url);
        }
        for (url, _) in mirror_hits {
            push_unique(url);
        }
    } else {
        let mut all_hits = mirror_hits;
        if let Some(direct) = direct_hit {
            all_hits.push(direct);
        }
        all_hits.sort_by_key(|(_, d)| *d);
        for (url, _) in all_hits {
            push_unique(url);
        }
    }

    if let Some(direct) = primary_direct {
        for prefix in GITHUB_MIRROR_PREFIXES {
            let mirror = format!("{prefix}{direct}");
            if expanded.iter().any(|u| u == &mirror) {
                push_unique(mirror);
            }
        }
        // Always keep canonical Direct GitHub in the fallback chain.
        push_unique(direct.to_string());
    }

    for url in expanded {
        push_unique(url.clone());
    }
    ordered
}

fn is_safe_update_installer_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 80
        && (name.starts_with("Qlink_") || name.starts_with("Qlink-Dev_"))
        && name.ends_with(".exe")
        && name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-'))
}

#[derive(Clone, Serialize)]
struct UpdateDownloadProgress {
    received: u64,
    total: u64,
    speed_bps: u64,
}

#[cfg(windows)]
mod winhttp_updater {
    use super::*;
    use std::ffi::c_void;

    #[repr(C)]
    struct UrlComponentsW {
        dw_struct_size: u32,
        lpsz_scheme: *mut u16,
        dw_scheme_length: u32,
        n_scheme: i32,
        lpsz_host_name: *mut u16,
        dw_host_name_length: u32,
        n_port: u16,
        lpsz_user_name: *mut u16,
        dw_user_name_length: u32,
        lpsz_password: *mut u16,
        dw_password_length: u32,
        lpsz_url_path: *mut u16,
        dw_url_path_length: u32,
        lpsz_extra_info: *mut u16,
        dw_extra_info_length: u32,
    }

    #[link(name = "winhttp")]
    extern "system" {
        fn WinHttpOpen(
            agent: *const u16,
            access_type: u32,
            proxy: *const u16,
            proxy_bypass: *const u16,
            flags: u32,
        ) -> *mut c_void;
        fn WinHttpSetTimeouts(
            handle: *mut c_void,
            resolve_timeout: i32,
            connect_timeout: i32,
            send_timeout: i32,
            receive_timeout: i32,
        ) -> i32;
        fn WinHttpCrackUrl(
            url: *const u16,
            url_len: u32,
            flags: u32,
            components: *mut UrlComponentsW,
        ) -> i32;
        fn WinHttpConnect(
            session: *mut c_void,
            server_name: *const u16,
            server_port: u16,
            reserved: u32,
        ) -> *mut c_void;
        fn WinHttpOpenRequest(
            connect: *mut c_void,
            verb: *const u16,
            object_name: *const u16,
            version: *const u16,
            referrer: *const u16,
            accept_types: *const *const u16,
            flags: u32,
        ) -> *mut c_void;
        fn WinHttpSendRequest(
            request: *mut c_void,
            headers: *const u16,
            headers_len: u32,
            optional: *const c_void,
            optional_len: u32,
            total_len: u32,
            context: usize,
        ) -> i32;
        fn WinHttpReceiveResponse(request: *mut c_void, reserved: *mut c_void) -> i32;
        fn WinHttpQueryHeaders(
            request: *mut c_void,
            info_level: u32,
            name: *const u16,
            buffer: *mut c_void,
            buffer_len: *mut u32,
            index: *mut u32,
        ) -> i32;
        fn WinHttpReadData(
            request: *mut c_void,
            buffer: *mut c_void,
            bytes_to_read: u32,
            bytes_read: *mut u32,
        ) -> i32;
        fn WinHttpCloseHandle(handle: *mut c_void) -> i32;
        fn WinHttpGetIEProxyConfigForCurrentUser(
            proxy_config: *mut WinHttpCurrentUserIeProxyConfig,
        ) -> i32;
    }

    #[link(name = "kernel32")]
    extern "system" {
        fn GlobalFree(hmem: *mut c_void) -> *mut c_void;
    }

    #[repr(C)]
    struct WinHttpCurrentUserIeProxyConfig {
        f_auto_detect: i32,
        lpsz_auto_config_url: *mut u16,
        lpsz_proxy: *mut u16,
        lpsz_proxy_bypass: *mut u16,
    }

    impl Drop for WinHttpCurrentUserIeProxyConfig {
        fn drop(&mut self) {
            unsafe {
                if !self.lpsz_auto_config_url.is_null() {
                    GlobalFree(self.lpsz_auto_config_url as *mut c_void);
                }
                if !self.lpsz_proxy.is_null() {
                    GlobalFree(self.lpsz_proxy as *mut c_void);
                }
                if !self.lpsz_proxy_bypass.is_null() {
                    GlobalFree(self.lpsz_proxy_bypass as *mut c_void);
                }
            }
        }
    }

    fn read_wide_z(ptr: *const u16) -> Option<Vec<u16>> {
        if ptr.is_null() {
            return None;
        }
        let mut len = 0usize;
        unsafe {
            while *ptr.add(len) != 0 && len < 4096 {
                len += 1;
            }
            if len == 0 {
                return None;
            }
            let mut out = std::slice::from_raw_parts(ptr, len).to_vec();
            out.push(0);
            Some(out)
        }
    }

    struct WinHttpGuard(*mut c_void);
    impl Drop for WinHttpGuard {
        fn drop(&mut self) {
            if !self.0.is_null() {
                unsafe {
                    WinHttpCloseHandle(self.0);
                }
            }
        }
    }

    struct OpenedRequest {
        _session: WinHttpGuard,
        _conn: WinHttpGuard,
        req: WinHttpGuard,
        status_code: u32,
    }

    const WINHTTP_ACCESS_TYPE_NO_PROXY: u32 = 1;
    const WINHTTP_ACCESS_TYPE_NAMED_PROXY: u32 = 3;
    const WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY: u32 = 4;
    const WINHTTP_FLAG_SECURE: u32 = 0x0080_0000;
    const INTERNET_SCHEME_HTTPS: i32 = 2;
    const WINHTTP_QUERY_CONTENT_TYPE: u32 = 1;
    const WINHTTP_QUERY_CONTENT_LENGTH: u32 = 5;
    const WINHTTP_QUERY_STATUS_CODE: u32 = 19;
    const WINHTTP_QUERY_FLAG_NUMBER: u32 = 0x2000_0000;

    fn open_and_send(
        url: &str,
        extra_headers: Option<&str>,
        timeouts: (i32, i32, i32, i32),
    ) -> Result<OpenedRequest, String> {
        let url_w: Vec<u16> = url.encode_utf16().chain(std::iter::once(0)).collect();
        let mut host_buf = vec![0u16; 512];
        let mut path_buf = vec![0u16; 2048];
        let mut extra_buf = vec![0u16; 2048];
        let mut comps = UrlComponentsW {
            dw_struct_size: std::mem::size_of::<UrlComponentsW>() as u32,
            lpsz_scheme: std::ptr::null_mut(),
            dw_scheme_length: 0,
            n_scheme: 0,
            lpsz_host_name: host_buf.as_mut_ptr(),
            dw_host_name_length: host_buf.len() as u32,
            n_port: 0,
            lpsz_user_name: std::ptr::null_mut(),
            dw_user_name_length: 0,
            lpsz_password: std::ptr::null_mut(),
            dw_password_length: 0,
            lpsz_url_path: path_buf.as_mut_ptr(),
            dw_url_path_length: path_buf.len() as u32,
            lpsz_extra_info: extra_buf.as_mut_ptr(),
            dw_extra_info_length: extra_buf.len() as u32,
        };
        if unsafe { WinHttpCrackUrl(url_w.as_ptr(), 0, 0, &mut comps) } == 0 {
            return Err("无效的更新地址".into());
        }
        let host_w: Vec<u16> = host_buf[..comps.dw_host_name_length as usize]
            .iter()
            .copied()
            .chain(std::iter::once(0))
            .collect();
        let mut object_w: Vec<u16> = path_buf[..comps.dw_url_path_length as usize].to_vec();
        if comps.dw_extra_info_length > 0 {
            object_w.extend_from_slice(&extra_buf[..comps.dw_extra_info_length as usize]);
        }
        if object_w.is_empty() {
            object_w.push(b'/' as u16);
        }
        object_w.push(0);

        let agent_w: Vec<u16> = "Qlink-Updater/2.3\0".encode_utf16().collect();
        let verb_w: Vec<u16> = "GET\0".encode_utf16().collect();
        let req_flags = if comps.n_scheme == INTERNET_SCHEME_HTTPS {
            WINHTTP_FLAG_SECURE
        } else {
            0
        };
        let headers_w: Option<Vec<u16>> =
            extra_headers.map(|h| h.encode_utf16().chain(std::iter::once(0)).collect());
        let (headers_ptr, headers_len) = match &headers_w {
            Some(w) => (w.as_ptr(), w.len().saturating_sub(1) as u32),
            None => (std::ptr::null(), 0u32),
        };

        // Inspect the current user's WinINET/Windows system proxy directly to avoid 4-8s WPAD stalls
        // when no proxy is configured, honor explicit proxies (e.g. Clash/Mihomo), and split the
        // timeout budget across attempts so fallback NEVER starves past the race deadline.
        let mut ie_cfg = WinHttpCurrentUserIeProxyConfig {
            f_auto_detect: 0,
            lpsz_auto_config_url: std::ptr::null_mut(),
            lpsz_proxy: std::ptr::null_mut(),
            lpsz_proxy_bypass: std::ptr::null_mut(),
        };
        let has_ie_cfg = unsafe { WinHttpGetIEProxyConfigForCurrentUser(&mut ie_cfg) != 0 };
        let named_proxy = if has_ie_cfg {
            read_wide_z(ie_cfg.lpsz_proxy)
        } else {
            None
        };
        let named_bypass = if has_ie_cfg {
            read_wide_z(ie_cfg.lpsz_proxy_bypass)
        } else {
            None
        };
        let has_pac = has_ie_cfg && read_wide_z(ie_cfg.lpsz_auto_config_url).is_some();
        let has_wpad = has_ie_cfg && ie_cfg.f_auto_detect != 0;

        enum ProxyAttempt {
            Named,
            NoProxy,
            AutoProxy,
        }
        let mut attempts: Vec<ProxyAttempt> = Vec::with_capacity(3);
        if named_proxy.is_some() {
            attempts.push(ProxyAttempt::Named);
            attempts.push(ProxyAttempt::NoProxy);
        } else if has_pac {
            attempts.push(ProxyAttempt::AutoProxy);
            attempts.push(ProxyAttempt::NoProxy);
        } else {
            attempts.push(ProxyAttempt::NoProxy);
            if has_wpad {
                attempts.push(ProxyAttempt::AutoProxy);
            }
        }
        let attempt_count = attempts.len().max(1) as i32;
        let split_timeout = |ms: i32| -> i32 {
            if attempt_count <= 1 {
                ms
            } else {
                (ms / attempt_count).max(1_200)
            }
        };
        let per_timeouts = (
            split_timeout(timeouts.0),
            split_timeout(timeouts.1),
            split_timeout(timeouts.2),
            split_timeout(timeouts.3),
        );

        let mut last_err = String::from("连接更新服务器失败");
        for (idx, attempt) in attempts.iter().enumerate() {
            let (access_type, proxy_ptr, bypass_ptr) = match attempt {
                ProxyAttempt::Named => (
                    WINHTTP_ACCESS_TYPE_NAMED_PROXY,
                    named_proxy.as_ref().map_or(std::ptr::null(), |v| v.as_ptr()),
                    named_bypass.as_ref().map_or(std::ptr::null(), |v| v.as_ptr()),
                ),
                ProxyAttempt::NoProxy => (
                    WINHTTP_ACCESS_TYPE_NO_PROXY,
                    std::ptr::null(),
                    std::ptr::null(),
                ),
                ProxyAttempt::AutoProxy => (
                    WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY,
                    std::ptr::null(),
                    std::ptr::null(),
                ),
            };
            let h_session = unsafe {
                WinHttpOpen(agent_w.as_ptr(), access_type, proxy_ptr, bypass_ptr, 0)
            };
            if h_session.is_null() {
                last_err = "初始化系统网络组件失败".into();
                continue;
            }
            let session_guard = WinHttpGuard(h_session);
            unsafe {
                WinHttpSetTimeouts(
                    h_session,
                    per_timeouts.0,
                    per_timeouts.1,
                    per_timeouts.2,
                    per_timeouts.3,
                );
            }

            let h_conn = unsafe { WinHttpConnect(h_session, host_w.as_ptr(), comps.n_port, 0) };
            if h_conn.is_null() {
                last_err = "无法连接更新服务器".into();
                continue;
            }
            let conn_guard = WinHttpGuard(h_conn);

            let h_req = unsafe {
                WinHttpOpenRequest(
                    h_conn,
                    verb_w.as_ptr(),
                    object_w.as_ptr(),
                    std::ptr::null(),
                    std::ptr::null(),
                    std::ptr::null(),
                    req_flags,
                )
            };
            if h_req.is_null() {
                last_err = "创建更新请求失败".into();
                continue;
            }
            let req_guard = WinHttpGuard(h_req);

            if unsafe {
                WinHttpSendRequest(
                    h_req,
                    headers_ptr,
                    headers_len,
                    std::ptr::null(),
                    0,
                    0,
                    0,
                )
            } == 0
            {
                last_err = format!("连接更新服务器失败 ({})", std::io::Error::last_os_error());
                continue;
            }
            if unsafe { WinHttpReceiveResponse(h_req, std::ptr::null_mut()) } == 0 {
                last_err = format!(
                    "等待更新服务器响应超时 ({})",
                    std::io::Error::last_os_error()
                );
                continue;
            }

            let mut status_code: u32 = 0;
            let mut status_sz: u32 = std::mem::size_of::<u32>() as u32;
            unsafe {
                WinHttpQueryHeaders(
                    h_req,
                    WINHTTP_QUERY_STATUS_CODE | WINHTTP_QUERY_FLAG_NUMBER,
                    std::ptr::null(),
                    &mut status_code as *mut u32 as *mut c_void,
                    &mut status_sz,
                    std::ptr::null_mut(),
                );
            }

            // If an explicit/PAC proxy returns a proxy gateway error (407/502/503) and a direct
            // fallback attempt remains, retry directly via NO_PROXY instead of failing immediately.
            let is_proxy_attempt = !matches!(attempt, ProxyAttempt::NoProxy);
            if is_proxy_attempt
                && idx + 1 < attempts.len()
                && matches!(status_code, 407 | 502 | 503)
            {
                last_err = format!("代理返回异常状态 (HTTP {status_code})");
                continue;
            }

            return Ok(OpenedRequest {
                _session: session_guard,
                _conn: conn_guard,
                req: req_guard,
                status_code,
            });
        }
        Err(last_err)
    }

    fn query_header_string(h_req: *mut c_void, info_level: u32) -> Option<String> {
        let mut buf = [0u16; 256];
        let mut sz = (buf.len() * 2) as u32;
        let ok = unsafe {
            WinHttpQueryHeaders(
                h_req,
                info_level,
                std::ptr::null(),
                buf.as_mut_ptr() as *mut c_void,
                &mut sz,
                std::ptr::null_mut(),
            )
        };
        if ok == 0 {
            return None;
        }
        let n = (sz as usize / 2).min(buf.len());
        Some(
            String::from_utf16_lossy(&buf[..n])
                .trim_matches('\0')
                .trim()
                .to_string(),
        )
    }

    pub(super) fn get_text(url: &str, max_bytes: usize, timeout_ms: i32) -> Result<String, String> {
        let opened = open_and_send(
            url,
            Some("Accept: application/json\r\n"),
            (timeout_ms, timeout_ms, timeout_ms, timeout_ms),
        )?;
        if opened.status_code != 200 {
            return Err(format!("更新源返回异常状态 (HTTP {})", opened.status_code));
        }

        let mut out = Vec::new();
        let mut buf = [0u8; 16 * 1024];
        loop {
            let mut bytes_read: u32 = 0;
            let ok = unsafe {
                WinHttpReadData(
                    opened.req.0,
                    buf.as_mut_ptr() as *mut c_void,
                    buf.len() as u32,
                    &mut bytes_read,
                )
            };
            if ok == 0 {
                return Err(format!(
                    "读取更新清单失败 ({})",
                    std::io::Error::last_os_error()
                ));
            }
            if bytes_read == 0 {
                break;
            }
            if out.len().saturating_add(bytes_read as usize) > max_bytes {
                return Err("更新清单体积异常".into());
            }
            out.extend_from_slice(&buf[..bytes_read as usize]);
        }
        String::from_utf8(out).map_err(|_| "更新清单编码无效".to_string())
    }

    pub(super) fn probe_range_64k(url: &str, cancel: &AtomicBool) -> Result<Duration, String> {
        let started = Instant::now();
        let deadline = Duration::from_millis(UPDATE_PROBE_TIMEOUT_MS as u64);
        let opened = open_and_send(
            url,
            Some("Range: bytes=0-65535\r\n"),
            (
                UPDATE_PROBE_TIMEOUT_MS,
                UPDATE_PROBE_TIMEOUT_MS,
                UPDATE_PROBE_TIMEOUT_MS,
                UPDATE_PROBE_TIMEOUT_MS,
            ),
        )?;
        if opened.status_code != 200 && opened.status_code != 206 {
            return Err(format!("探测失败 (HTTP {})", opened.status_code));
        }
        let ct = query_header_string(opened.req.0, WINHTTP_QUERY_CONTENT_TYPE);
        if is_rejected_installer_content_type(ct.as_deref()) {
            return Err("探测返回非二进制内容".into());
        }

        let mut buf = [0u8; 16 * 1024];
        let mut total_read: usize = 0;
        while total_read < UPDATE_PROBE_BYTES {
            if cancel.load(Ordering::Acquire) {
                return Err("已取消更新".into());
            }
            if started.elapsed() > deadline {
                return Err("探测超时".into());
            }
            let remaining = (UPDATE_PROBE_BYTES - total_read).min(buf.len());
            let mut bytes_read: u32 = 0;
            let ok = unsafe {
                WinHttpReadData(
                    opened.req.0,
                    buf.as_mut_ptr() as *mut c_void,
                    remaining as u32,
                    &mut bytes_read,
                )
            };
            if ok == 0 {
                return Err("探测读取中断".into());
            }
            if bytes_read == 0 {
                break;
            }
            total_read += bytes_read as usize;
        }
        if total_read == 0 {
            return Err("探测返回空内容".into());
        }
        Ok(started.elapsed())
    }

    pub(super) fn download_to_file(
        app: &AppHandle,
        url: &str,
        target_path: &std::path::Path,
        expected_size: u64,
        cancel: &AtomicBool,
        has_fallback: bool,
    ) -> Result<u64, String> {
        let recv_timeout_ms = if has_fallback { 12_000 } else { 30_000 };
        let opened = open_and_send(url, None, (10_000, 12_000, 15_000, recv_timeout_ms))?;
        if opened.status_code != 200 && opened.status_code != 206 {
            return Err(format!("下载更新包失败 (HTTP {})", opened.status_code));
        }
        let ct = query_header_string(opened.req.0, WINHTTP_QUERY_CONTENT_TYPE);
        if is_rejected_installer_content_type(ct.as_deref()) {
            return Err(format!(
                "更新源返回了非安装包内容 ({})",
                ct.unwrap_or_default()
            ));
        }

        let header_len = query_header_string(opened.req.0, WINHTTP_QUERY_CONTENT_LENGTH)
            .and_then(|s| s.parse::<u64>().ok())
            .unwrap_or(0);
        let total = if header_len > 0 {
            header_len
        } else {
            expected_size
        };

        let mut file =
            std::fs::File::create(target_path).map_err(|e| format!("创建临时安装包失败: {e}"))?;
        let mut buf = vec![0u8; 64 * 1024];
        let mut received: u64 = 0;
        let started = Instant::now();
        let mut last_emit = Instant::now() - Duration::from_millis(200);
        let mut speed_samples: std::collections::VecDeque<(Instant, u64)> =
            std::collections::VecDeque::with_capacity(32);
        speed_samples.push_back((started, 0));

        loop {
            if cancel.load(Ordering::Acquire) {
                drop(file);
                let _ = std::fs::remove_file(target_path);
                return Err("已取消更新".into());
            }
            let mut bytes_read: u32 = 0;
            let ok = unsafe {
                WinHttpReadData(
                    opened.req.0,
                    buf.as_mut_ptr() as *mut c_void,
                    buf.len() as u32,
                    &mut bytes_read,
                )
            };
            if ok == 0 {
                drop(file);
                let _ = std::fs::remove_file(target_path);
                return Err(format!("下载中断 ({})", std::io::Error::last_os_error()));
            }
            if bytes_read == 0 {
                break;
            }
            file.write_all(&buf[..bytes_read as usize])
                .map_err(|e| format!("写入更新包失败: {e}"))?;
            received += bytes_read as u64;

            let now = Instant::now();
            if speed_samples
                .back()
                .map(|(t, _)| now.duration_since(*t) >= Duration::from_millis(200))
                .unwrap_or(true)
            {
                speed_samples.push_back((now, received));
            }
            while speed_samples.len() > 2
                && now.duration_since(speed_samples[1].0)
                    >= Duration::from_secs_f64(UPDATE_SLOW_WINDOW_SECS)
            {
                speed_samples.pop_front();
            }

            let elapsed_secs = now.duration_since(started).as_secs_f64();
            let (win_secs, win_bps) = speed_samples
                .front()
                .map(|&(old_t, old_bytes)| {
                    let ws = now.duration_since(old_t).as_secs_f64();
                    let bps = if ws >= 0.5 {
                        (received.saturating_sub(old_bytes) as f64 / ws) as u64
                    } else {
                        (received as f64 / elapsed_secs.max(0.05)) as u64
                    };
                    (ws, bps)
                })
                .unwrap_or((0.0, (received as f64 / elapsed_secs.max(0.05)) as u64));

            if has_fallback
                && elapsed_secs >= UPDATE_SLOW_GRACE_SECS
                && win_secs >= UPDATE_SLOW_MIN_WINDOW_SECS
                && win_bps < UPDATE_SLOW_THRESHOLD_BPS
            {
                drop(file);
                let _ = std::fs::remove_file(target_path);
                return Err(ROUTE_SLOW_FALLBACK_ERR.into());
            }

            if last_emit.elapsed() >= Duration::from_millis(80) {
                last_emit = now;
                let _ = app.emit_to(
                    "updater",
                    "update-download-progress",
                    UpdateDownloadProgress {
                        received,
                        total,
                        speed_bps: win_bps,
                    },
                );
            }
        }

        file.flush().map_err(|e| format!("刷新安装包失败: {e}"))?;
        if received < 128 * 1024 {
            drop(file);
            let _ = std::fs::remove_file(target_path);
            return Err("下载的安装包数据不完整".into());
        }
        let elapsed = started.elapsed().as_secs_f64().max(0.05);
        let _ = app.emit_to(
            "updater",
            "update-download-progress",
            UpdateDownloadProgress {
                received,
                total: total.max(received),
                speed_bps: (received as f64 / elapsed) as u64,
            },
        );
        Ok(received)
    }
}

#[cfg(windows)]
fn winhttp_download_to_file(
    app: &AppHandle,
    url: &str,
    target_path: &std::path::Path,
    expected_size: u64,
    cancel: &AtomicBool,
    has_fallback: bool,
) -> Result<u64, String> {
    winhttp_updater::download_to_file(app, url, target_path, expected_size, cancel, has_fallback)
}

#[cfg(windows)]
fn winhttp_get_text(url: &str, max_bytes: usize) -> Result<String, String> {
    winhttp_updater::get_text(url, max_bytes, UPDATE_MANIFEST_RACE_TIMEOUT_MS)
}

#[cfg(windows)]
fn race_fetch_manifest_urls(candidates: Vec<String>) -> Result<String, String> {
    if candidates.is_empty() {
        return Err("无法连接 GitHub 更新源".into());
    }
    if candidates.len() == 1 {
        let url = &candidates[0];
        let body = winhttp_get_text(url, 256 * 1024)?;
        validate_update_manifest_body(url, &body)?;
        return Ok(body);
    }

    let total = candidates.len();
    let (tx, rx) = std::sync::mpsc::channel::<Result<String, String>>();
    for url in candidates {
        let tx = tx.clone();
        std::thread::spawn(move || {
            let res = winhttp_get_text(&url, 256 * 1024).and_then(|body| {
                validate_update_manifest_body(&url, &body)?;
                Ok(body)
            });
            let _ = tx.send(res);
        });
    }
    drop(tx);

    let deadline =
        Instant::now() + Duration::from_millis((UPDATE_MANIFEST_RACE_TIMEOUT_MS as u64) + 1_000);
    let mut last_err = String::from("无法连接 GitHub 更新源");
    for _ in 0..total {
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            break;
        }
        match rx.recv_timeout(remaining) {
            Ok(Ok(body)) => return Ok(body),
            Ok(Err(e)) => last_err = e,
            Err(_) => break,
        }
    }
    Err(last_err)
}

#[cfg(windows)]
fn probe_and_order_download_urls(expanded: Vec<String>, cancel: &Arc<AtomicBool>) -> Vec<String> {
    let primary_direct = expanded
        .iter()
        .find(|u| is_canonical_github_repo_url(u))
        .cloned();
    let Some(direct_url) = primary_direct else {
        return expanded;
    };

    let mut probe_targets = vec![direct_url.clone()];
    for prefix in GITHUB_MIRROR_PREFIXES.iter().take(3) {
        let mirror = format!("{prefix}{direct_url}");
        if expanded.iter().any(|u| u == &mirror) {
            probe_targets.push(mirror);
        }
    }

    let total = probe_targets.len();
    let (tx, rx) = std::sync::mpsc::channel::<(String, Result<Duration, String>)>();
    for url in probe_targets {
        let tx = tx.clone();
        let cancel_flag = cancel.clone();
        std::thread::spawn(move || {
            let res = winhttp_updater::probe_range_64k(&url, &cancel_flag);
            let _ = tx.send((url, res));
        });
    }
    drop(tx);

    let deadline = Instant::now() + Duration::from_millis((UPDATE_PROBE_TIMEOUT_MS as u64) + 150);
    let mut hits: Vec<(String, Duration)> = Vec::new();
    for _ in 0..total {
        if cancel.load(Ordering::Acquire) {
            break;
        }
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            break;
        }
        match rx.recv_timeout(remaining) {
            Ok((url, Ok(dur))) => {
                let fast_direct = url == direct_url
                    && dur <= Duration::from_millis(UPDATE_DIRECT_FAST_THRESHOLD_MS);
                hits.push((url, dur));
                if fast_direct {
                    break;
                }
            }
            Ok((_, Err(_))) => {}
            Err(_) => break,
        }
    }

    order_download_routes_from_probes(&expanded, Some(&direct_url), &hits)
}

#[tauri::command]
async fn fetch_update_manifest(urls: Vec<String>) -> Result<String, String> {
    let valid_urls: Vec<String> = urls
        .into_iter()
        .map(|u| u.trim().to_string())
        .filter(|u| is_allowed_github_release_or_mirror_url(u))
        .collect();
    if valid_urls.is_empty() {
        return Err("未提供有效的官方 GitHub 更新源".into());
    }
    let expanded = expand_github_urls_with_mirrors(&valid_urls);
    tokio::task::spawn_blocking(move || {
        #[cfg(windows)]
        {
            race_fetch_manifest_urls(expanded)
        }
        #[cfg(not(windows))]
        {
            let _ = expanded;
            Err("当前平台请使用浏览器拉取更新清单".into())
        }
    })
    .await
    .map_err(|e| format!("检查更新线程异常: {e}"))?
}

#[tauri::command]
async fn download_update_file(
    app: AppHandle,
    state: State<'_, AppState>,
    urls: Vec<String>,
    file_name: String,
    expected_size: Option<u64>,
) -> Result<u64, String> {
    let trimmed = file_name.trim().to_string();
    if !is_safe_update_installer_name(&trimmed) {
        return Err("无效的安装包文件名".into());
    }
    let valid_urls: Vec<String> = urls
        .into_iter()
        .map(|u| u.trim().to_string())
        .filter(|u| is_allowed_update_download_url(u))
        .collect();
    if valid_urls.is_empty() {
        return Err("未提供有效的官方 GitHub 更新地址".into());
    }
    let expanded_urls = expand_github_urls_with_mirrors(&valid_urls);

    let dir = std::env::temp_dir().join(UPDATES_DIR_NAME);
    std::fs::create_dir_all(&dir).map_err(|e| format!("创建更新目录失败: {e}"))?;
    let target = dir.join(&trimmed);
    let cancel = state.update_cancel.clone();
    cancel.store(false, Ordering::Release);
    let exp_size = expected_size.unwrap_or(0);

    tokio::task::spawn_blocking(move || {
        #[cfg(windows)]
        {
            let ordered_urls = probe_and_order_download_urls(expanded_urls, &cancel);
            let total_routes = ordered_urls.len();
            let mut last_err = String::from("下载更新包失败");
            for (idx, url) in ordered_urls.into_iter().enumerate() {
                if cancel.load(Ordering::Acquire) {
                    return Err("已取消更新".into());
                }
                let has_fallback = idx + 1 < total_routes;
                match winhttp_download_to_file(&app, &url, &target, exp_size, &cancel, has_fallback)
                {
                    Ok(n) => return Ok(n),
                    Err(e) => {
                        if cancel.load(Ordering::Acquire) {
                            return Err("已取消更新".into());
                        }
                        if e != ROUTE_SLOW_FALLBACK_ERR {
                            last_err = e;
                        }
                    }
                }
            }
            Err(last_err)
        }
        #[cfg(not(windows))]
        {
            let _ = (&app, &expanded_urls, &target, exp_size, &cancel);
            Err("当前平台不支持原生更新下载".into())
        }
    })
    .await
    .map_err(|e| format!("下载线程异常: {e}"))?
}

#[tauri::command]
fn open_external_url(url: String) -> Result<(), String> {
    let trimmed = url.trim();
    if !trimmed.starts_with("https://") {
        return Err("仅允许打开 HTTPS 链接".into());
    }
    #[cfg(windows)]
    {
        Command::new("cmd")
            .args(["/C", "start", "", trimmed])
            .creation_flags(CREATE_NO_WINDOW)
            .spawn()
            .map_err(|e| format!("打开浏览器失败: {e}"))?;
    }
    Ok(())
}

#[tauri::command]
fn begin_update_download(file_name: String) -> Result<String, String> {
    let trimmed = file_name.trim();
    if !is_safe_update_installer_name(trimmed) {
        return Err("无效的安装包文件名".into());
    }
    let dir = std::env::temp_dir().join(UPDATES_DIR_NAME);
    std::fs::create_dir_all(&dir).map_err(|e| format!("创建更新目录失败: {e}"))?;
    let target = dir.join(trimmed);
    std::fs::File::create(&target).map_err(|e| format!("创建临时安装包失败: {e}"))?;
    Ok(trimmed.to_string())
}

#[tauri::command]
fn append_update_chunk(file_name: String, chunk_base64: String) -> Result<u64, String> {
    use base64::Engine as _;
    use std::io::Write as _;
    if !is_safe_update_installer_name(&file_name) {
        return Err("无效的安装包文件名".into());
    }
    let bytes = base64::engine::general_purpose::STANDARD
        .decode(chunk_base64.trim())
        .map_err(|_| "更新数据块解码失败".to_string())?;
    let target = std::env::temp_dir().join(UPDATES_DIR_NAME).join(&file_name);
    let mut f = std::fs::OpenOptions::new()
        .append(true)
        .open(&target)
        .map_err(|e| format!("写入更新包失败: {e}"))?;
    f.write_all(&bytes)
        .map_err(|e| format!("写入更新包失败: {e}"))?;
    Ok(f.metadata().map(|m| m.len()).unwrap_or(0))
}

#[cfg(windows)]
fn apply_transparent_rounded_region(win: &tauri::WebviewWindow, radius_dip: f64) {
    use std::ffi::c_void;

    #[link(name = "dwmapi")]
    extern "system" {
        fn DwmSetWindowAttribute(
            hwnd: *mut c_void,
            dw_attribute: u32,
            pv_attribute: *const c_void,
            cb_attribute: u32,
        ) -> i32;
    }
    #[link(name = "gdi32")]
    extern "system" {
        fn CreateRoundRectRgn(
            x1: i32,
            y1: i32,
            x2: i32,
            y2: i32,
            w: i32,
            h: i32,
        ) -> *mut c_void;
        fn DeleteObject(ho: *mut c_void) -> i32;
    }
    #[link(name = "user32")]
    extern "system" {
        fn SetWindowRgn(hwnd: *mut c_void, hrgn: *mut c_void, redraw: i32) -> i32;
    }

    const DWMWA_WINDOW_CORNER_PREFERENCE: u32 = 33;
    const DWMWA_BORDER_COLOR: u32 = 34;
    const DWMWCP_DONOTROUND: u32 = 1;
    const DWMWA_COLOR_NONE: u32 = 0xFFFF_FFFE;

    let Ok(hwnd) = win.hwnd() else {
        return;
    };
    let raw_hwnd = hwnd.0 as *mut c_void;
    if raw_hwnd.is_null() {
        return;
    }

    unsafe {
        let _ = DwmSetWindowAttribute(
            raw_hwnd,
            DWMWA_WINDOW_CORNER_PREFERENCE,
            &DWMWCP_DONOTROUND as *const u32 as *const c_void,
            4,
        );
        let _ = DwmSetWindowAttribute(
            raw_hwnd,
            DWMWA_BORDER_COLOR,
            &DWMWA_COLOR_NONE as *const u32 as *const c_void,
            4,
        );
    }

    let Ok(size) = win.inner_size() else {
        return;
    };
    let w = size.width as i32;
    let h = size.height as i32;
    if w <= 0 || h <= 0 {
        return;
    }
    let scale = win.scale_factor().unwrap_or(1.0);
    let radius_px = (radius_dip * scale).round().max(0.0) as i32;
    let diameter = radius_px * 2;
    unsafe {
        let rgn = CreateRoundRectRgn(0, 0, w + 1, h + 1, diameter, diameter);
        if !rgn.is_null() {
            // Windows takes ownership of `rgn` when SetWindowRgn succeeds; only free on failure.
            if SetWindowRgn(raw_hwnd, rgn, 1) == 0 {
                let _ = DeleteObject(rgn);
            }
        }
    }
}

#[cfg(not(windows))]
fn apply_transparent_rounded_region(_win: &tauri::WebviewWindow, _radius_dip: f64) {}

fn reveal_updater_and_hide_main(app: &AppHandle) {
    if let Some(win) = app.get_webview_window("updater") {
        apply_transparent_rounded_region(&win, 20.0);
        let _ = win.show();
        if win.is_minimized().unwrap_or(false) {
            let _ = win.unminimize();
        }
        let _ = win.set_focus();
        if let Some(main_win) = app.get_webview_window("main") {
            let _ = main_win.set_skip_taskbar(true);
            let _ = main_win.hide();
        }
    }
}

#[tauri::command]
fn show_updater_window(app: AppHandle) {
    reveal_updater_and_hide_main(&app);
}

// NOTE: must be `async` — creating a WebviewWindow inside a *synchronous* Tauri command deadlocks
// on Windows (the command runs on the main/event-loop thread that `build()` waits on), which left
// the main window hidden and the updater window never shown ("auto-update does nothing").
#[tauri::command]
async fn launch_standalone_updater(
    app: AppHandle,
    state: State<'_, AppState>,
    manifest: serde_json::Value,
    current_version: String,
    dark: bool,
) -> Result<(), String> {
    *lock_unpoisoned(&state.pending_update) = Some(PendingUpdateTask {
        manifest,
        current_version,
        dark,
    });

    if let Some(existing) = app.get_webview_window("updater") {
        let icon_bytes = if dark { ICON_DARK_RGBA } else { ICON_LIGHT_RGBA };
        let _ = existing.set_icon(tauri::image::Image::new(icon_bytes, 64, 64));
        let _ = existing.set_theme(Some(if dark {
            tauri::Theme::Dark
        } else {
            tauri::Theme::Light
        }));
        let _ = existing.set_background_color(Some(tauri::window::Color(0, 0, 0, 0)));
        apply_transparent_rounded_region(&existing, 20.0);
        reveal_updater_and_hide_main(&app);
        return Ok(());
    }

    let theme_param = if dark { "dark" } else { "light" };
    let url = tauri::WebviewUrl::App(
        format!("index.html?mode=updater&theme={theme_param}").into(),
    );
    let win = tauri::WebviewWindowBuilder::new(&app, "updater", url)
        .title("Qlink 更新")
        .inner_size(376.0, 192.0)
        .min_inner_size(376.0, 192.0)
        .max_inner_size(376.0, 192.0)
        .resizable(false)
        .maximizable(false)
        .decorations(false)
        .transparent(true)
        .shadow(false)
        .background_color(tauri::window::Color(0, 0, 0, 0))
        .center()
        .visible(false)
        .build()
        .map_err(|e| {
            *lock_unpoisoned(&state.pending_update) = None;
            format!("创建独立更新窗口失败: {e}")
        })?;

    let icon_bytes = if dark { ICON_DARK_RGBA } else { ICON_LIGHT_RGBA };
    let _ = win.set_icon(tauri::image::Image::new(icon_bytes, 64, 64));
    let _ = win.set_theme(Some(if dark {
        tauri::Theme::Dark
    } else {
        tauri::Theme::Light
    }));
    let _ = win.set_background_color(Some(tauri::window::Color(0, 0, 0, 0)));
    apply_transparent_rounded_region(&win, 20.0);

    // Keep the updater window hidden until the frontend signals first paint via `show_updater_window`
    // (preventing white/gray WebView2 flash), with a 600ms Rust fallback timer so it can never stay invisible.
    let fallback_app = app.clone();
    std::thread::spawn(move || {
        std::thread::sleep(Duration::from_millis(600));
        if let Some(w) = fallback_app.get_webview_window("updater") {
            if !w.is_visible().unwrap_or(false) {
                let ui_app = fallback_app.clone();
                let _ = fallback_app.run_on_main_thread(move || {
                    reveal_updater_and_hide_main(&ui_app);
                });
            }
        }
    });
    Ok(())
}

#[tauri::command]
fn get_pending_update_task(app: AppHandle, state: State<'_, AppState>) -> Option<PendingUpdateTask> {
    let task = lock_unpoisoned(&state.pending_update).clone();
    if task.is_some() {
        if let Some(w) = app.get_webview_window("updater") {
            if !w.is_visible().unwrap_or(false) {
                let reveal_app = app.clone();
                std::thread::spawn(move || {
                    std::thread::sleep(Duration::from_millis(80));
                    if let Some(u) = reveal_app.get_webview_window("updater") {
                        if !u.is_visible().unwrap_or(false) {
                            let ui_app = reveal_app.clone();
                            let _ = reveal_app.run_on_main_thread(move || {
                                reveal_updater_and_hide_main(&ui_app);
                            });
                        }
                    }
                });
            }
        }
    }
    task
}

#[tauri::command]
async fn cancel_updater_and_restore_main(
    app: AppHandle,
    state: State<'_, AppState>,
) -> Result<(), String> {
    state.update_cancel.store(true, Ordering::Release);
    *lock_unpoisoned(&state.pending_update) = None;
    show_and_focus_main_window(&app);
    if let Some(updater_win) = app.get_webview_window("updater") {
        let _ = updater_win.destroy();
    }
    Ok(())
}

fn verify_windows_authenticode(path: &std::path::Path, require_signed: bool) -> Result<(), String> {
    #[cfg(windows)]
    {
        use std::ffi::c_void;
        use std::os::windows::ffi::OsStrExt;

        #[repr(C)]
        struct Guid {
            data1: u32,
            data2: u16,
            data3: u16,
            data4: [u8; 8],
        }
        #[repr(C)]
        struct WinTrustFileInfo {
            cb_struct: u32,
            pcwsz_file_path: *const u16,
            h_file: *mut c_void,
            pg_known_subject: *mut Guid,
        }
        #[repr(C)]
        struct WinTrustData {
            cb_struct: u32,
            p_policy_callback_data: *mut c_void,
            p_sip_client_data: *mut c_void,
            dw_ui_choice: u32,
            fdw_revocation_checks: u32,
            dw_union_choice: u32,
            p_file: *mut WinTrustFileInfo,
            dw_state_action: u32,
            h_wvt_state_data: *mut c_void,
            pwsz_url_reference: *mut u16,
            dw_prov_flags: u32,
            dw_ui_context: u32,
            p_signature_settings: *mut c_void,
        }
        #[link(name = "wintrust")]
        extern "system" {
            fn WinVerifyTrust(
                hwnd: *mut c_void,
                pg_action_id: *mut Guid,
                p_wvt_data: *mut c_void,
            ) -> i32;
        }
        const WTD_UI_NONE: u32 = 2;
        const WTD_REVOKE_NONE: u32 = 0;
        const WTD_CHOICE_FILE: u32 = 1;
        const WTD_STATEACTION_VERIFY: u32 = 1;
        const WTD_STATEACTION_CLOSE: u32 = 2;
        const TRUST_E_NOSIGNATURE: i32 = 0x800B_0100u32 as i32;
        const TRUST_E_SUBJECT_FORM_UNKNOWN: i32 = 0x800B_0003u32 as i32;
        const TRUST_E_PROVIDER_UNKNOWN: i32 = 0x800B_0001u32 as i32;

        let mut wide: Vec<u16> = path.as_os_str().encode_wide().chain(Some(0)).collect();
        let mut file_info = WinTrustFileInfo {
            cb_struct: std::mem::size_of::<WinTrustFileInfo>() as u32,
            pcwsz_file_path: wide.as_mut_ptr(),
            h_file: std::ptr::null_mut(),
            pg_known_subject: std::ptr::null_mut(),
        };
        let mut action_guid = Guid {
            data1: 0x00AA_C56B,
            data2: 0xCD44,
            data3: 0x11D0,
            data4: [0x8C, 0xC2, 0x00, 0xC0, 0x4F, 0xC2, 0x95, 0xEE],
        };
        let mut wtd = WinTrustData {
            cb_struct: std::mem::size_of::<WinTrustData>() as u32,
            p_policy_callback_data: std::ptr::null_mut(),
            p_sip_client_data: std::ptr::null_mut(),
            dw_ui_choice: WTD_UI_NONE,
            fdw_revocation_checks: WTD_REVOKE_NONE,
            dw_union_choice: WTD_CHOICE_FILE,
            p_file: &mut file_info,
            dw_state_action: WTD_STATEACTION_VERIFY,
            h_wvt_state_data: std::ptr::null_mut(),
            pwsz_url_reference: std::ptr::null_mut(),
            dw_prov_flags: 0,
            dw_ui_context: 0,
            p_signature_settings: std::ptr::null_mut(),
        };
        let status = unsafe {
            let st = WinVerifyTrust(
                (-1isize) as *mut c_void,
                &mut action_guid,
                (&mut wtd as *mut WinTrustData).cast(),
            );
            wtd.dw_state_action = WTD_STATEACTION_CLOSE;
            let _ = WinVerifyTrust(
                (-1isize) as *mut c_void,
                &mut action_guid,
                (&mut wtd as *mut WinTrustData).cast(),
            );
            st
        };
        if status == 0 {
            return Ok(());
        }
        let unsigned = matches!(
            status,
            TRUST_E_NOSIGNATURE | TRUST_E_SUBJECT_FORM_UNKNOWN | TRUST_E_PROVIDER_UNKNOWN
        );
        if unsigned && !require_signed {
            return Ok(());
        }
        Err(format!(
            "安装包 Windows Authenticode 数字签名校验失败 (0x{:08X})，已拒绝执行",
            status as u32
        ))
    }
    #[cfg(not(windows))]
    {
        let _ = (path, require_signed);
        Ok(())
    }
}

fn rollback_updates_dir() -> PathBuf {
    if let Some(local_app) = std::env::var_os("LOCALAPPDATA") {
        if !local_app.is_empty() {
            return PathBuf::from(local_app).join(APP_DIR_NAME).join("updates");
        }
    }
    directories::ProjectDirs::from("io", "qlink", APP_DIR_NAME)
        .map(|p| p.data_local_dir().join("updates"))
        .unwrap_or_else(|| std::env::temp_dir().join(UPDATES_DIR_NAME))
}

fn rollback_backup_root_dir() -> PathBuf {
    rollback_updates_dir().join("backup")
}

fn rollback_slot_path() -> PathBuf {
    rollback_updates_dir().join("rollback-slot.json")
}

fn strip_win_verbatim_prefix(p: &Path) -> PathBuf {
    let s = p.to_string_lossy();
    if let Some(unc) = s.strip_prefix(r"\\?\UNC\") {
        PathBuf::from(format!(r"\\{unc}"))
    } else if let Some(rest) = s.strip_prefix(r"\\?\") {
        PathBuf::from(rest)
    } else {
        p.to_path_buf()
    }
}

fn validate_rollback_paths(
    backup_raw: &str,
    prev_exe_raw: &str,
    current_exe: &Path,
    backup_root: &Path,
) -> Result<(PathBuf, PathBuf), String> {
    let backup = backup_raw.trim();
    let prev_exe = prev_exe_raw.trim();
    if backup.is_empty() || backup.chars().any(|c| c.is_control()) {
        return Err("无效的回滚备份路径".into());
    }
    if prev_exe.is_empty() || prev_exe.chars().any(|c| c.is_control()) {
        return Err("无效的回滚目标路径".into());
    }
    let backup_pb = PathBuf::from(backup);
    let prev_pb = PathBuf::from(prev_exe);
    if backup_pb
        .components()
        .any(|c| matches!(c, std::path::Component::ParentDir))
        || prev_pb
            .components()
            .any(|c| matches!(c, std::path::Component::ParentDir))
    {
        return Err("回滚路径包含非法父目录跳转，已拒绝执行".into());
    }
    let canon_current = std::fs::canonicalize(current_exe)
        .map_err(|e| format!("无法解析当前程序路径: {e}"))?;
    let canon_prev = std::fs::canonicalize(&prev_pb)
        .map_err(|_| "回滚目标路径不存在，已拒绝执行".to_string())?;
    if canon_prev != canon_current {
        return Err("回滚目标路径与当前运行程序不一致，已拒绝执行".into());
    }
    let canon_root = std::fs::canonicalize(backup_root)
        .map_err(|_| "回滚备份目录不存在，无法回滚".to_string())?;
    let canon_backup = std::fs::canonicalize(&backup_pb)
        .map_err(|_| "备份文件已不存在，无法回滚".to_string())?;
    if !canon_backup.is_file() || !canon_backup.starts_with(&canon_root) || canon_backup == canon_root
    {
        return Err("回滚备份文件不在受信任的更新备份目录内，已拒绝执行".into());
    }
    Ok((canon_backup, canon_prev))
}

#[tauri::command]
fn rollback_to_previous_version(app: AppHandle) -> Result<String, String> {
    let slot = get_rollback_slot().ok_or_else(|| "当前没有可回滚的备份版本".to_string())?;
    let backup = slot
        .get("backup_exe")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| "未找到旧版本备份文件".to_string())?;
    let prev_exe = slot
        .get("previous_exe")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| "未找到目标安装路径".to_string())?;
    let prev_ver = slot
        .get("previous_version")
        .and_then(|v| v.as_str())
        .unwrap_or("previous")
        .to_string();
    let current_exe = std::env::current_exe().map_err(|e| format!("无法获取当前程序路径: {e}"))?;
    let (canon_backup, canon_prev) =
        validate_rollback_paths(backup, prev_exe, &current_exe, &rollback_backup_root_dir())?;

    let self_is_signed = verify_windows_authenticode(&canon_prev, true).is_ok();
    let force_strict = std::env::var("QLINK_REQUIRE_AUTHENTICODE")
        .ok()
        .is_some_and(|v| v == "1" || v.eq_ignore_ascii_case("true"));
    let require_authenticode = self_is_signed || force_strict;
    verify_windows_authenticode(&canon_backup, require_authenticode)?;

    #[cfg(windows)]
    {
        // Spawn a detached PowerShell swapper that waits for this process to exit, atomically
        // restores the backed-up previous exe, clears rollback-slot.json, and relaunches it.
        // All paths are passed exclusively via environment variables (zero string interpolation)
        // to eliminate ASCII and Unicode quote PowerShell injection.
        let pid = std::process::id();
        let slot_path = rollback_slot_path();
        let ps = format!(
            "Wait-Process -Id {pid} -ErrorAction SilentlyContinue; Start-Sleep -Milliseconds 300; \
             Copy-Item -LiteralPath $env:QLINK_RB_SRC -Destination $env:QLINK_RB_DST -Force; \
             Remove-Item -LiteralPath $env:QLINK_RB_SLOT -Force -ErrorAction SilentlyContinue; \
             Start-Process -FilePath $env:QLINK_RB_DST"
        );
        let mut cmd = Command::new("powershell");
        cmd.creation_flags(CREATE_NO_WINDOW)
            .env("QLINK_RB_SRC", strip_win_verbatim_prefix(&canon_backup))
            .env("QLINK_RB_DST", strip_win_verbatim_prefix(&canon_prev))
            .env("QLINK_RB_SLOT", strip_win_verbatim_prefix(&slot_path))
            .args(["-NoProfile", "-WindowStyle", "Hidden", "-Command", &ps]);
        cmd.spawn().map_err(|e| format!("启动回滚任务失败: {e}"))?;
        let handle = app.clone();
        std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(250));
            handle.exit(0);
        });
    }
    #[cfg(not(windows))]
    {
        let _ = (app, canon_backup, canon_prev);
    }
    Ok(prev_ver)
}

#[tauri::command]
fn get_rollback_slot() -> Option<serde_json::Value> {
    let path = rollback_slot_path();
    let raw = std::fs::read_to_string(path).ok()?;
    serde_json::from_str(&raw).ok()
}

fn reconcile_rollback_slot_on_startup() {
    let path = rollback_slot_path();
    let Ok(raw) = std::fs::read_to_string(&path) else {
        return;
    };
    let Ok(val) = serde_json::from_str::<serde_json::Value>(&raw) else {
        let _ = std::fs::remove_file(&path);
        return;
    };
    let target_ver = val
        .get("target_version")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .trim();
    if target_ver == env!("CARGO_PKG_VERSION") {
        let _ = std::fs::remove_file(&path);
    }
}

#[tauri::command]
fn commit_and_launch_update(
    app: AppHandle,
    state: State<'_, AppState>,
    file_name: String,
    expected_sha256: Option<String>,
    dark: Option<bool>,
    manifest_version: Option<String>,
    manifest_min_version: Option<String>,
    manifest_sig_hex: Option<String>,
) -> Result<(), String> {
    use sha2::{Digest as _, Sha256};
    if !is_safe_update_installer_name(&file_name) {
        return Err("无效的安装包文件名".into());
    }
    let target = std::env::temp_dir().join(UPDATES_DIR_NAME).join(&file_name);
    let bytes = std::fs::read(&target).map_err(|e| format!("读取安装包失败: {e}"))?;
    if bytes.len() < 100_000 {
        let _ = std::fs::remove_file(&target);
        return Err("下载的安装包不完整，请重试".into());
    }
    let actual_sha = hex::encode(Sha256::digest(&bytes));
    if let Some(exp) = expected_sha256
        .as_deref()
        .map(str::trim)
        .filter(|s| s.len() == 64)
    {
        if !actual_sha.eq_ignore_ascii_case(exp) {
            let _ = std::fs::remove_file(&target);
            return Err("安装包 SHA-256 校验失败，已中止更新".into());
        }
    }
    // v2.0 Supply-Chain Gate 1: verify offline Ed25519 root signature whenever embedded or env pubkey is set.
    let configured_root_pk = std::env::var("QLINK_UPDATE_ROOT_PUBKEY")
        .ok()
        .filter(|s| !s.trim().is_empty())
        .or_else(|| option_env!("QLINK_UPDATE_ROOT_PUBKEY").map(|s| s.to_string()));
    if let Some(pk_hex) = configured_root_pk {
        let pk_bytes = hex::decode(pk_hex.trim())
            .ok()
            .and_then(|v| <[u8; 32]>::try_from(v).ok())
            .ok_or_else(|| "更新根公钥配置无效".to_string())?;
        let sig_hex = manifest_sig_hex
            .as_deref()
            .filter(|s| !s.trim().is_empty())
            .ok_or_else(|| {
                let _ = std::fs::remove_file(&target);
                "更新清单缺少离线 Ed25519 签名，已拒绝执行".to_string()
            })?;
        let ver = manifest_version.as_deref().unwrap_or("");
        let min_ver = manifest_min_version.as_deref().unwrap_or("2.0.0");
        if !qlink_net::identity::verify_signed_update_manifest(
            ver,
            &file_name,
            &actual_sha,
            min_ver,
            sig_hex,
            &pk_bytes,
        ) {
            let _ = std::fs::remove_file(&target);
            return Err("更新清单离线 Ed25519 签名验证失败，已删除可疑安装包".into());
        }
    }
    // v2.0 Supply-Chain Gate 2: Self-consistent Windows Authenticode parity gate (`WinVerifyTrust`).
    // - Always rejects tampered, corrupt, or revoked signatures unconditionally.
    // - Only enforces `require_signed` when the currently running binary is itself Authenticode-signed
    //   (or `QLINK_REQUIRE_AUTHENTICODE=1` is explicitly forced), preventing false `0x800B0100`
    //   (`TRUST_E_NOSIGNATURE`) failures on unsigned builds already verified by HTTPS + SHA-256.
    let self_is_signed = std::env::current_exe()
        .ok()
        .is_some_and(|cur| verify_windows_authenticode(&cur, true).is_ok());
    let force_strict = std::env::var("QLINK_REQUIRE_AUTHENTICODE")
        .ok()
        .is_some_and(|v| v == "1" || v.eq_ignore_ascii_case("true"));
    let require_authenticode = self_is_signed || force_strict;
    if let Err(reason) = verify_windows_authenticode(&target, require_authenticode) {
        let _ = std::fs::remove_file(&target);
        return Err(reason);
    }
    // Record real A/B rollback slot + backup current binary inside user-local updates dir
    // (`%LOCALAPPDATA%\<APP_DIR_NAME>\updates`) rather than shared `%TEMP%`.
    if let Ok(exe_path) = std::env::current_exe() {
        let backup_dir = rollback_backup_root_dir().join(env!("CARGO_PKG_VERSION"));
        let _ = std::fs::create_dir_all(&backup_dir);
        let backup_exe = backup_dir.join("Qlink.exe");
        let backup_ok = std::fs::copy(&exe_path, &backup_exe).is_ok();
        let rollback_meta = rollback_slot_path();
        if let Some(parent) = rollback_meta.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        let _ = std::fs::write(
            &rollback_meta,
            serde_json::json!({
                "previous_exe": exe_path.to_string_lossy(),
                "backup_exe": if backup_ok { backup_exe.to_string_lossy().to_string() } else { String::new() },
                "previous_version": env!("CARGO_PKG_VERSION"),
                "target_version": manifest_version.as_deref().unwrap_or(""),
                "target_installer": file_name,
                "target_sha256": actual_sha,
            })
            .to_string(),
        );
    }

    // Stop helper daemons & viewer windows so unified installer can overwrite cleanly without file locks
    state.host_desired.store(false, Ordering::Release);
    state.host_gen.fetch_add(1, Ordering::AcqRel);
    kill_child(&state.host_proc);
    kill_child(&state.hub_proc);
    {
        let mut procs = lock_unpoisoned(&state.viewer_procs);
        for (_, mut ch) in procs.drain() {
            let _ = ch.kill();
            let _ = ch.wait();
        }
    }

    let updater_pos = app
        .get_webview_window("updater")
        .and_then(|w| w.outer_position().ok());
    let install_dir = std::env::current_exe()
        .ok()
        .and_then(|p| p.parent().map(PathBuf::from));
    let resolved_dark = dark.unwrap_or_else(|| {
        lock_unpoisoned(&state.pending_update)
            .as_ref()
            .map(|t| t.dark)
            .unwrap_or(false)
    });

    #[cfg(windows)]
    {
        // Launch unified Qlink Setup/Updater in seamless --update mode at the exact same screen coordinates
        let mut launch_args: Vec<String> = vec![
            "--update".to_string(),
            "--relaunch".to_string(),
            "--wait-pid".to_string(),
            std::process::id().to_string(),
            "--theme".to_string(),
            if resolved_dark { "dark" } else { "light" }.to_string(),
        ];
        if let Some(dir) = install_dir {
            launch_args.push("--install-dir".to_string());
            launch_args.push(dir.to_string_lossy().to_string());
        }
        if let Some(pos) = updater_pos {
            launch_args.push("--x".to_string());
            launch_args.push(pos.x.to_string());
            launch_args.push("--y".to_string());
            launch_args.push(pos.y.to_string());
        }
        let mut cmd = Command::new(&target);
        cmd.args(&launch_args)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        if let Err(e) = cmd.spawn() {
            // Fallback to ShellExecuteW("runas") if CreateProcessW fails with ERROR_ELEVATION_REQUIRED (740)
            if e.raw_os_error() == Some(740) {
                use std::ffi::{c_void, OsStr};
                use std::os::windows::ffi::OsStrExt;
                #[link(name = "shell32")]
                extern "system" {
                    fn ShellExecuteW(
                        hwnd: *mut c_void,
                        lp_operation: *const u16,
                        lp_file: *const u16,
                        lp_parameters: *const u16,
                        lp_directory: *const u16,
                        n_show_cmd: i32,
                    ) -> isize;
                }
                let quote_arg = |a: &str| -> String {
                    if !a.is_empty() && !a.bytes().any(|b| b == b' ' || b == b'\t' || b == b'"') {
                        return a.to_string();
                    }
                    let mut out = String::from("\"");
                    let mut bs = 0usize;
                    for ch in a.chars() {
                        match ch {
                            '\\' => bs += 1,
                            '"' => {
                                out.extend(std::iter::repeat('\\').take(bs * 2 + 1));
                                out.push('"');
                                bs = 0;
                            }
                            _ => {
                                out.extend(std::iter::repeat('\\').take(bs));
                                bs = 0;
                                out.push(ch);
                            }
                        }
                    }
                    out.extend(std::iter::repeat('\\').take(bs * 2));
                    out.push('"');
                    out
                };
                let to_wide = |s: &str| -> Vec<u16> {
                    OsStr::new(s).encode_wide().chain(std::iter::once(0)).collect()
                };
                let params_str = launch_args
                    .iter()
                    .map(|a| quote_arg(a))
                    .collect::<Vec<_>>()
                    .join(" ");
                let verb = to_wide("runas");
                let file = to_wide(&target.to_string_lossy());
                let params = to_wide(&params_str);
                let res = unsafe {
                    ShellExecuteW(
                        std::ptr::null_mut(),
                        verb.as_ptr(),
                        file.as_ptr(),
                        params.as_ptr(),
                        std::ptr::null(),
                        1,
                    )
                };
                if res <= 32 {
                    return Err(format!("启动安装程序失败: 提权被拒绝或取消 (code {res})"));
                }
            } else {
                return Err(format!("启动安装程序失败: {e}"));
            }
        }
    }

    let handle = app.clone();
    std::thread::spawn(move || {
        std::thread::sleep(std::time::Duration::from_millis(380));
        handle.exit(0);
    });
    Ok(())
}

#[cfg_attr(mobile, tauri::mobile_entry_point)]
#[tauri::command]
fn get_vdd_status() -> Result<qlink_vdd::VddStatusSnapshot, String> {
    let mgr = qlink_vdd::VirtualDisplayManager::global();
    mgr.refresh_backend();
    Ok(mgr.status_snapshot())
}

#[tauri::command]
fn emergency_restore_vdd() -> Result<(), String> {
    qlink_vdd::VirtualDisplayManager::global().emergency_restore();
    Ok(())
}

pub fn run() {
    let started_silently = std::env::args().any(|a| {
        matches!(
            a.as_str(),
            "--autostart" | "--minimized" | "--silent" | "--background"
        )
    });

    #[cfg(windows)]
    let _single_instance_guard = match acquire_single_instance_or_focus(started_silently) {
        Some(h) => h,
        None => return,
    };

    let identity_path = default_identity_path();
    let identity = DeviceIdentity::load_or_create(&identity_path)
        .unwrap_or_else(|_| DeviceIdentity::generate());
    let assist_code = load_or_create_assist_code();
    let initial_prevent_sleep = load_prevent_sleep_pref();
    let state = AppState {
        identity,
        identity_path,
        local_short_id: Mutex::new(String::new()),
        assist_code: Mutex::new(assist_code),
        host_proc: Arc::new(Mutex::new(None)),
        host_spawn_lock: Arc::new(Mutex::new(())),
        host_desired: Arc::new(AtomicBool::new(false)),
        host_explicitly_stopped: Arc::new(AtomicBool::new(false)),
        host_gen: Arc::new(AtomicU64::new(0)),
        host_last_opts: Arc::new(Mutex::new(None)),
        incoming_sessions: Arc::new(Mutex::new(Vec::new())),
        hub_proc: Mutex::new(None),
        viewer_procs: Mutex::new(std::collections::HashMap::new()),
        prevent_sleep: Mutex::new(initial_prevent_sleep),
        close_action: Mutex::new("minimize".to_string()),
        pending_update: Mutex::new(None),
        update_cancel: Arc::new(AtomicBool::new(false)),
        file_session_cache: Mutex::new(HashMap::new()),
    };

    let app = tauri::Builder::default()
        .manage(state)
        .setup(move |app| {
            reconcile_rollback_slot_on_startup();
            ensure_autostart_uses_silent_flag();
            if initial_prevent_sleep {
                apply_windows_prevent_sleep(true);
            }
            if ENABLE_DEV_TELEMETRY {
                let _ = qlink_media::diagnostics::dev_telemetry().configure_disk(
                    &dev_logs_dir(),
                    "desktop",
                    if IS_LAB_CHANNEL { "win-desktop-lab" } else { "win-desktop" },
                    true,
                );
                qlink_media::diagnostics::dev_telemetry().emit(
                    "INFO",
                    "IDLE",
                    "app.lifecycle",
                    if started_silently { "desktop_autostart_silent" } else { "desktop_started" },
                    "ok",
                    0,
                    "",
                    "",
                    &serde_json::json!({ "version": APP_VERSION, "channel": CHANNEL_STR }).to_string(),
                );
            }
            if let Err(e) = setup_system_tray(app) {
                eprintln!("[qlink] system tray init warning: {e}");
            }
            let _ = MAIN_APP_HANDLE.set(app.handle().clone());
            #[cfg(windows)]
            spawn_single_instance_wake_listener(app.handle().clone());

            if let Some(win) = app.get_webview_window("main") {
                if started_silently {
                    let _ = win.set_skip_taskbar(true);
                    let _ = win.hide();
                } else {
                    let os_dark = detect_os_dark_theme();
                    apply_window_theme_chrome(&win, os_dark, true);
                    MAIN_CHROME_APPLIED.store(true, Ordering::Release);
                    show_and_focus_main_window(&app.handle());
                }
            }

            // Native Rust Host Auto-Boot on Startup: bring `qlink-host-win.exe` online immediately
            // even during silent logon autostart without waiting for the hidden WebView2 React tree.
            // Retries at 0/2/5/10s and then polls gently every 15s until Host is running or stopped.
            let autoboot_app = app.handle().clone();
            let _ = std::thread::Builder::new()
                .name("qlink-native-host-autoboot".into())
                .spawn(move || {
                    const INITIAL_DELAYS: [u64; 4] = [0, 2, 5, 10];
                    let mut attempt: usize = 0;
                    loop {
                        let delay_secs = INITIAL_DELAYS.get(attempt).copied().unwrap_or(15);
                        attempt = attempt.saturating_add(1);
                        if delay_secs > 0 {
                            std::thread::sleep(Duration::from_secs(delay_secs));
                        }
                        let st = autoboot_app.state::<AppState>();
                        if st.host_explicitly_stopped.load(Ordering::Acquire) {
                            return;
                        }
                        if st.host_desired.load(Ordering::Acquire) && is_child_alive(&st.host_proc) {
                            return;
                        }
                        let Some(session) = load_auth_session() else {
                            continue;
                        };
                        let cfg = load_host_autoboot_config();
                        if !cfg.allow_host {
                            continue;
                        }
                        let _ = DeviceIdentity::load_or_create(&st.identity_path);
                        let fallback_code = lock_unpoisoned(&st.assist_code).clone();
                        let raw_opts = cfg
                            .opts
                            .filter(|o| validate_ws_url(&o.hub_ws_url).is_ok())
                            .unwrap_or_else(|| {
                                default_autoboot_host_opts(&session.hub_http, &fallback_code)
                            });
                        let normalized = normalize_host_opts(raw_opts, &fallback_code);
                        let spawn_guard = lock_unpoisoned(&st.host_spawn_lock);
                        if st.host_explicitly_stopped.load(Ordering::Acquire)
                            || (st.host_desired.load(Ordering::Acquire)
                                && is_child_alive(&st.host_proc))
                        {
                            return;
                        }
                        st.host_desired.store(true, Ordering::Release);
                        *lock_unpoisoned(&st.host_last_opts) = Some(normalized.clone());
                        let my_gen = st.host_gen.fetch_add(1, Ordering::AcqRel).wrapping_add(1);
                        match spawn_host_child_supervised_locked(
                            &spawn_guard,
                            &autoboot_app,
                            &st.identity_path,
                            &fallback_code,
                            &st.host_proc,
                            &st.host_spawn_lock,
                            &st.host_desired,
                            &st.host_gen,
                            &st.host_last_opts,
                            &st.incoming_sessions,
                            &normalized,
                            my_gen,
                            0,
                        ) {
                            Ok(()) => return,
                            Err(e) => {
                                eprintln!(
                                    "[qlink] native host autoboot attempt failed (retry in next backoff): {e}"
                                );
                            }
                        }
                    }
                });
            Ok(())
        })
        .on_window_event(|window, event| {
            match event {
                tauri::WindowEvent::Resized(_) | tauri::WindowEvent::ScaleFactorChanged { .. }
                    if window.label() == "updater" =>
                {
                    if let Some(u) = window.app_handle().get_webview_window("updater") {
                        apply_transparent_rounded_region(&u, 20.0);
                    }
                }
                tauri::WindowEvent::ThemeChanged(_) if window.label() == "main" => {
                    let os_dark = detect_os_dark_theme();
                    let _ = window.emit("system-theme-changed", os_dark);
                }
                tauri::WindowEvent::CloseRequested { api, .. } => {
                    if window.label() == "main" {
                        let st = window.state::<AppState>();
                        if lock_unpoisoned(&st.close_action).as_str() == "minimize" {
                            api.prevent_close();
                            let _ = window.set_skip_taskbar(true);
                            let _ = window.hide();
                        }
                    } else if window.label() == "updater" {
                        let st = window.state::<AppState>();
                        *lock_unpoisoned(&st.pending_update) = None;
                        show_and_focus_main_window(window.app_handle());
                    }
                }
                _ => {}
            }
        })
        .invoke_handler(tauri::generate_handler![
            get_local_device_info,
            get_system_profile,
            list_installed_desktop_apps,
            launch_local_desktop_app,
            refresh_assist_code,
            set_assist_code,
            get_autostart,
            set_autostart,
            save_auth_session,
            load_auth_session,
            clear_auth_session,
            get_device_unlock_config,
            set_device_unlock_config,
            set_prevent_sleep,
            set_close_action,
            get_default_download_dir,
            ensure_local_folder,
            open_local_folder,
            list_local_dir,
            pick_local_files,
            get_local_mac_addresses,
            hide_to_tray,
            toggle_window_visibility,
            set_window_compact,
            get_system_dark_theme,
            set_window_theme_bg,
            start_local_hub,
            stop_local_hub,
            start_host_daemon,
            stop_host_daemon,
            get_host_service_status,
            get_windows_system_readiness,
            open_windows_mic_privacy_settings,
            install_host_service,
            uninstall_host_service,
            get_vdd_status,
            emergency_restore_vdd,
            set_local_short_id,
            get_incoming_host_sessions,
            disconnect_incoming_control,
            launch_viewer,
            get_active_viewer_targets,
            notify_viewer_nudge,
            start_viewer_autotest,
            cancel_viewer_autotest,
            launch_remote_shell,
            remote_list_dir,
            remote_download_file,
            remote_upload_file,
            mobile_download_file,
            mobile_upload_file,
            remote_lock_host,
            send_wol,
            test_proxy_connectivity,
            run_network_diag,
            export_diagnostics_bundle,
            get_app_channel,
            dev_log_event,
            dev_mark_anomaly,
            dev_poll_events,
            dev_clear_events,
            dev_export_zip_bundle,
            sign_api_request,
            fetch_update_manifest,
            download_update_file,
            open_external_url,
            begin_update_download,
            append_update_chunk,
            launch_standalone_updater,
            show_updater_window,
            get_pending_update_task,
            get_rollback_slot,
            rollback_to_previous_version,
            cancel_updater_and_restore_main,
            commit_and_launch_update,
        ])
        .build(tauri::generate_context!())
        .expect("error while building Qlink Tauri 2 application");

    app.run(|app_handle, event| {
        if let RunEvent::Exit = event {
            apply_windows_prevent_sleep(false);
            let st = app_handle.state::<AppState>();
            st.host_desired.store(false, Ordering::Release);
            st.host_gen.fetch_add(1, Ordering::AcqRel);
            kill_child(&st.host_proc);
            kill_child(&st.hub_proc);
            let mut procs = lock_unpoisoned(&st.viewer_procs);
            for (_, mut ch) in procs.drain() {
                let _ = ch.kill();
                let _ = ch.wait();
            }
            let mut file_workers = lock_unpoisoned(&st.file_session_cache);
            for (_, mut worker) in file_workers.drain() {
                let _ = worker.child.kill();
                let _ = worker.child.wait();
            }
        }
    });
}

#[cfg(test)]
mod red_team_tests {
    use super::*;

    #[test]
    fn red_team_rejects_ws_url_injection() {
        assert!(validate_ws_url("wss://typeflow.l.cd/api/qlink/ws").is_ok());
        assert!(validate_ws_url("ws://127.0.0.1:9000/ws").is_ok());
        assert!(validate_ws_url("http://evil.com/ws").is_err());
        assert!(validate_ws_url("javascript:alert(1)").is_err());
        assert!(validate_ws_url("ws://127.0.0.1:9000/ws & calc.exe").is_err());
        assert!(validate_ws_url("ws://127.0.0.1:9000/ws\ncalc.exe").is_err());
        assert!(validate_ws_url("ws://-flag/ws").is_err());
        assert!(validate_ws_url("ws://").is_err());
    }

    #[test]
    fn red_team_rejects_command_and_flag_injection_in_device_id() {
        assert!(validate_device_id("QL-ABCD-EFGH-IJKL-MNOP").is_ok());
        assert!(validate_device_id("842602123").is_ok());
        assert!(validate_device_id("dev_01").is_ok());
        // Command injection payloads (previously exploitable via cmd.exe /C start)
        assert!(validate_device_id("842602123 & calc.exe").is_err());
        assert!(validate_device_id("842602123|whoami").is_err());
        assert!(validate_device_id("842602123\" & notepad & \"").is_err());
        assert!(validate_device_id("%COMSPEC%").is_err());
        // CLI flag injection payloads
        assert!(validate_device_id("--headless").is_err());
        assert!(validate_device_id("-f").is_err());
        assert!(validate_device_id("").is_err());
    }

    #[test]
    fn red_team_rejects_session_and_assist_code_injection() {
        assert_eq!(validate_session_id("").unwrap(), "main");
        assert_eq!(validate_session_id("work-01").unwrap(), "work-01");
        assert!(validate_session_id("--upload").is_err());
        assert!(validate_session_id("main && calc").is_err());
        assert!(validate_assist_code("A1B2C3").is_ok());
        assert!(validate_assist_code("abc").is_err());
        // Dashes are stripped, so a leading "--" can never reach argv as a flag.
        assert_eq!(validate_assist_code("--flag").unwrap(), "FLAG");
        assert!(validate_assist_code("1234&calc").is_err());
        // Generated codes use the `XXX-XXX` format and must validate (regression:
        // toggling "允许同账号控制" failed with "安全码需为 4~16 位字母或数字").
        for _ in 0..50 {
            let code = qlink_advanced::assist_auth::generate_random_code();
            let ok = validate_assist_code(&code).unwrap();
            assert_eq!(ok.len(), 6);
            assert!(!ok.contains('-'));
        }
        assert_eq!(validate_assist_code(" 511-523 ").unwrap(), "511523");
        assert!(validate_assist_code(&"1".repeat(65)).is_err());
    }

    #[test]
    fn red_team_rejects_malicious_forward_specs() {
        assert!(validate_forward_spec("18080:127.0.0.1:8080").is_ok());
        assert!(validate_forward_spec("3389:localhost:3389").is_ok());
        assert!(validate_forward_spec("0:127.0.0.1:8080").is_err());
        assert!(validate_forward_spec("18080:127.0.0.1:0").is_err());
        assert!(validate_forward_spec("70000:127.0.0.1:80").is_err());
        assert!(validate_forward_spec("--force-relay").is_err());
        assert!(validate_forward_spec("18080:127.0.0.1:80;calc").is_err());
        assert!(validate_forward_spec("18080:-evil:80").is_err());
    }

    #[test]
    fn red_team_rejects_malicious_mac_and_folder_paths() {
        assert!(validate_mac_spec("AA:BB:CC:DD:EE:FF").is_ok());
        assert!(validate_mac_spec("aa-bb-cc-dd-ee-ff@192.168.1.255:9").is_ok());
        assert!(validate_mac_spec("--headless").is_err());
        assert!(validate_mac_spec("AA:BB:CC:DD:EE:FF & calc").is_err());
        assert!(validate_mac_spec("not-a-mac").is_err());

        assert!(validate_local_folder_for_open(r"C:\Users\Public\Downloads").is_ok());
        assert!(validate_local_folder_for_open("shell:AppsFolder").is_err());
        assert!(validate_local_folder_for_open("ms-msdt:/id").is_err());
        assert!(validate_local_folder_for_open("https://evil.com").is_err());
        assert!(validate_local_folder_for_open(r"\\attacker\share\payload").is_err());
        assert!(validate_local_folder_for_open("--flag").is_err());
        assert!(validate_local_folder_for_open("relative/path").is_err());
        assert!(validate_local_folder_for_open(r"C:\Users\Public\..\..\Windows\System32").is_err());
        assert!(validate_path_arg("-flag", "路径").is_err());
        assert!(validate_path_arg("C:\\a\0b", "路径").is_err());

        // Remote filename traversal (Zip-Slip) defense
        assert_eq!(sanitize_remote_entry_name("report.pdf").as_deref(), Some("report.pdf"));
        assert!(sanitize_remote_entry_name(r"..\..\Windows\System32\evil.dll").is_none());
        assert!(sanitize_remote_entry_name("../evil.sh").is_none());
        assert!(sanitize_remote_entry_name("..").is_none());
        assert!(sanitize_remote_entry_name("dir/subfile").is_none());
        assert!(sanitize_remote_entry_name("bad\0name").is_none());
    }

    #[test]
    fn red_team_validates_proxy_keymap_and_close_action() {
        assert!(validate_optional_proxy_url(&None).unwrap().is_none());
        assert_eq!(
            validate_optional_proxy_url(&Some("http://127.0.0.1:7890".into())).unwrap(),
            Some("http://127.0.0.1:7890".into())
        );
        assert_eq!(
            validate_optional_proxy_url(&Some("socks5://user:p%40ss@127.0.0.1:1080".into())).unwrap(),
            Some("socks5://user:p%40ss@127.0.0.1:1080".into())
        );
        assert!(validate_optional_proxy_url(&Some("ftp://127.0.0.1:21".into())).is_err());
        assert!(validate_optional_proxy_url(&Some("http://-evil:7890".into())).is_err());
        assert!(validate_optional_proxy_url(&Some("http://127.0.0.1:0".into())).is_err());
        assert!(validate_optional_proxy_url(&Some("http://127.0.0.1:7890\r\nX:1".into())).is_err());

        assert!(validate_optional_keymap_json(&Some(r#"{"localOnlyShortcuts":[]}"#.into())).is_ok());
        assert!(validate_optional_keymap_json(&Some("[1,2,3]".into())).is_err());
        assert!(validate_optional_keymap_json(&Some("{bad".into())).is_err());
        assert!(validate_optional_keymap_json(&Some("{\"a\":\"\0\"}".into())).is_err());

        assert_eq!(validate_close_action_value("minimize").unwrap(), "minimize");
        assert_eq!(validate_close_action_value("quit").unwrap(), "quit");
        assert!(validate_close_action_value("exec").is_err());

        assert!(ensure_safe_user_folder(r"C:\Windows\System32\QlinkEvil").is_err());
    }

    #[test]
    fn red_team_blocks_self_control_by_device_id_and_short_id() {
        let local_dev = "QLK-ABCD-1234-EFGH";
        let local_short = "123456789";
        assert!(is_self_target_id(local_dev, local_short, "QLK-ABCD-1234-EFGH"));
        assert!(is_self_target_id(local_dev, local_short, "qlk abcd-1234 efgh"));
        assert!(is_self_target_id(local_dev, local_short, "123 456 789"));
        assert!(is_self_target_id(local_dev, local_short, "123-456-789"));
        assert!(!is_self_target_id(local_dev, local_short, "QLK-OTHER-9999-ZZZZ"));
        assert!(!is_self_target_id(local_dev, local_short, "987654321"));
    }

    #[test]
    fn red_team_api_request_signer_verifies_ed25519_and_rejects_smuggling() {
        let id = DeviceIdentity::generate();
        let empty_sha = "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855";
        let signed = build_signed_request_headers(&id, "post", "/api/auth/login", empty_sha)
            .expect("valid request must sign");
        assert_eq!(signed.device_id, id.device_id);
        assert_eq!(signed.nonce.len(), 32);
        assert_eq!(signed.pubkey_hex.len(), 64);
        assert_eq!(signed.signature_hex.len(), 128);
        let canonical = format!(
            "QLINK-SIG-V1\nPOST\n/api/auth/login\n{}\n{}\n{}",
            signed.timestamp, signed.nonce, empty_sha
        );
        let pub_bytes = hex::decode(&signed.pubkey_hex).unwrap();
        let sig_bytes = hex::decode(&signed.signature_hex).unwrap();
        assert!(qlink_net::identity::verify_ed25519(
            &pub_bytes,
            canonical.as_bytes(),
            &sig_bytes
        ));

        // Reject method injection, CRLF path smuggling, and malformed body hash
        assert!(build_signed_request_headers(&id, "TRACE", "/api/auth/login", empty_sha).is_err());
        assert!(build_signed_request_headers(&id, "GET", "/api/x\r\nEvil: 1", empty_sha).is_err());
        assert!(build_signed_request_headers(&id, "GET", "http://evil.com", empty_sha).is_err());
        assert!(build_signed_request_headers(&id, "GET", "/api/auth/me", "not-a-sha256").is_err());
    }

    #[cfg(windows)]
    #[test]
    fn windows_dpapi_auth_session_roundtrip() {
        let secret = br#"{"token":"QLT1.test.payload","user":{"id":"u1"}}"#;
        let enc = win_dpapi::protect(secret).expect("DPAPI protect must succeed");
        assert_ne!(enc.as_slice(), secret);
        let dec = win_dpapi::unprotect(&enc).expect("DPAPI unprotect must succeed");
        assert_eq!(dec.as_slice(), secret);
    }

    #[cfg(windows)]
    #[test]
    fn windows_dpapi_device_unlock_config_roundtrip() {
        use base64::Engine as _;

        let path = std::env::temp_dir().join(format!(
            "qlink-test-device-unlock-{}.json",
            std::process::id()
        ));
        let _ = std::fs::remove_file(&path);

        assert!(get_device_unlock_config_at(&path, "../bad").is_err());

        let init = get_device_unlock_config_at(&path, "dev-win-01").unwrap();
        assert!(!init.enabled && !init.has_password);

        set_device_unlock_config_at(&path, "dev-win-01", true, Some("S3cr3t!Pass".into())).unwrap();
        let saved = get_device_unlock_config_at(&path, "dev-win-01").unwrap();
        assert!(saved.enabled && saved.has_password);

        // Verify stored file uses DPAPI base64 and decrypts cleanly back to original password.
        let map = load_device_unlock_map(&path);
        let b64 = map
            .get("dev-win-01")
            .and_then(|e| e.password_dpapi_b64.as_deref())
            .expect("password_dpapi_b64 must be stored");
        let raw = base64::engine::general_purpose::STANDARD.decode(b64).unwrap();
        let plain = win_dpapi::unprotect(&raw).unwrap();
        assert_eq!(plain, b"S3cr3t!Pass");

        // Passing password: None preserves existing password while toggling enabled.
        set_device_unlock_config_at(&path, "dev-win-01", false, None).unwrap();
        let toggled = get_device_unlock_config_at(&path, "dev-win-01").unwrap();
        assert!(!toggled.enabled && toggled.has_password);

        // Passing Some("") clears the saved password.
        set_device_unlock_config_at(&path, "dev-win-01", false, Some(String::new())).unwrap();
        let cleared = get_device_unlock_config_at(&path, "dev-win-01").unwrap();
        assert!(!cleared.enabled && !cleared.has_password);

        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn mobile_file_bridge_url_and_error_helpers() {
        assert_eq!(url_encode_component("Download/测试 1+2.txt"), "Download%2F%E6%B5%8B%E8%AF%95%201%2B2.txt");
        assert_eq!(normalize_mobile_hub_url("https://hub.example.com/").unwrap(), "https://hub.example.com");
        assert!(normalize_mobile_hub_url("ftp://evil.com").is_err());
        assert!(normalize_mobile_hub_url("https://evil.com\r\nX: 1").is_err());
        assert!(validate_bearer_token("tok\r\nEvil: 1").is_err());
        assert_eq!(
            extract_hub_error_msg(400, r#"{"error":"手机不在线"}"#.as_bytes()),
            "手机不在线"
        );
    }

    #[test]
    fn native_autoboot_url_and_opts_normalization() {
        assert_eq!(http_to_ws_url(""), "wss://8.156.41.13/ws");
        assert_eq!(http_to_ws_url("https://hub.example.com/"), "wss://hub.example.com/ws");
        assert_eq!(http_to_ws_url("http://127.0.0.1:9000"), "ws://127.0.0.1:9000/ws");
        assert_eq!(http_to_ws_url("wss://hub.example.com/ws"), "wss://hub.example.com/ws");
        let a = normalize_host_opts(default_autoboot_host_opts("https://8.156.41.13", ""), "123456");
        let b = normalize_host_opts(default_autoboot_host_opts("https://8.156.41.13/", "123456"), "999999");
        assert_eq!(a, b);
    }

    #[test]
    fn autostart_task_xml_escapes_and_enforces_battery_timeout_and_args() {
        let path = std::path::Path::new(r#"C:\Program Files\Qlink & Test <1>\'app'"\qlink.exe"#);
        let xml = build_autostart_task_xml(path);
        assert!(xml.contains("<Command>C:\\Program Files\\Qlink &amp; Test &lt;1&gt;\\&apos;app&apos;&quot;\\qlink.exe</Command>"));
        assert!(xml.contains("<Arguments>--autostart</Arguments>"));
        assert!(!xml.contains("<Command>\""));
        assert!(xml.contains("<DisallowStartIfOnBatteries>false</DisallowStartIfOnBatteries>"));
        assert!(xml.contains("<StopIfGoingOnBatteries>false</StopIfGoingOnBatteries>"));
        assert!(xml.contains("<ExecutionTimeLimit>PT0S</ExecutionTimeLimit>"));
        assert!(xml.contains("<AllowStartOnDemand>true</AllowStartOnDemand>"));
        assert!(xml.contains("<MultipleInstancesPolicy>IgnoreNew</MultipleInstancesPolicy>"));
        assert!(xml.contains("<StartWhenAvailable>true</StartWhenAvailable>"));
        assert!(xml.contains("<LogonType>InteractiveToken</LogonType>"));
        assert!(xml.contains("<RunLevel>HighestAvailable</RunLevel>"));

        let utf16 = encode_utf16le_with_bom(&xml);
        assert_eq!(&utf16[..2], &[0xFF, 0xFE]);
        assert_eq!(decode_schtasks_output(&utf16), xml);

        assert!(!is_autostart_xml_disabled(&xml));
        assert!(!autostart_xml_needs_upgrade(&xml));
        assert!(autostart_xml_needs_upgrade("<DisallowStartIfOnBatteries>true</DisallowStartIfOnBatteries> --autostart"));
        assert!(autostart_xml_needs_upgrade("<StopIfGoingOnBatteries>true</StopIfGoingOnBatteries> --autostart"));
        assert!(autostart_xml_needs_upgrade("<ExecutionTimeLimit>PT72H</ExecutionTimeLimit> --autostart"));
        assert!(autostart_xml_needs_upgrade("<Command>C:\\Qlink\\qlink.exe</Command>"));
    }

    #[cfg(windows)]
    #[test]
    fn windows_devmodew_layout_and_live_screen_query() {
        assert_eq!(std::mem::size_of::<DevModeW>(), 220);
        if let Some(screen) = query_live_primary_display_screen() {
            assert!(screen.contains(" x "), "unexpected screen format: {screen}");
        }
    }

    #[test]
    fn host_service_sc_query_and_qc_parsers() {
        let en_running = "SERVICE_NAME: QlinkHostService\n        TYPE               : 10  WIN32_OWN_PROCESS\n        STATE              : 4  RUNNING\n";
        let st = parse_sc_query_output(true, en_running);
        assert!(st.installed && st.running && st.state == "RUNNING");

        let zh_running = "SERVICE_NAME: QlinkHostService\n        状态               : 4  RUNNING\n";
        let st_zh = parse_sc_query_output(true, zh_running);
        assert!(st_zh.installed && st_zh.running && st_zh.state == "RUNNING");

        let stopped = "SERVICE_NAME: QlinkHostService\n        STATE              : 1  STOPPED\n";
        let st_stop = parse_sc_query_output(true, stopped);
        assert!(st_stop.installed && !st_stop.running && st_stop.state == "STOPPED");

        let missing = parse_sc_query_output(false, "[SC] EnumQueryServicesStatus:OpenService FAILED 1060");
        assert!(!missing.installed && !missing.running && missing.state == "NOT_INSTALLED");

        let qc = "SERVICE_NAME: QlinkHostService\n        BINARY_PATH_NAME   : \"C:\\Program Files\\Qlink\\bin\\qlink-host-win.exe\" --service --hub-url wss://example.com/ws --identity C:\\id.json\n";
        let bp = parse_sc_qc_bin_path(qc).expect("must parse BINARY_PATH_NAME");
        assert!(bp.contains("--hub-url") && bp.contains("--identity"));
        let desired = vec![
            "--hub-url".to_string(),
            "wss://example.com/ws".to_string(),
            "--identity".to_string(),
            "c:\\id.json".to_string(),
        ];
        let expected_bin = Path::new(r"C:\Program Files\Qlink\bin\qlink-host-win.exe");
        let prefixed_bin = Path::new(r"\\?\C:\program files\qlink\bin\qlink-host-win.exe");
        let other_bin = Path::new(r"D:\QlinkOld\bin\qlink-host-win.exe");
        assert!(host_service_bin_path_matches_args(&bp, expected_bin, &desired));
        assert!(host_service_bin_path_matches_args(&bp, prefixed_bin, &desired));
        assert!(!host_service_bin_path_matches_args(&bp, other_bin, &desired));
        let mut changed = desired.clone();
        changed.push("--privacy-screen".to_string());
        assert!(!host_service_bin_path_matches_args(&bp, expected_bin, &changed));
    }

    #[test]
    fn rollback_slot_path_validation_rejects_traversal_and_non_current_exe() {
        let base = std::env::temp_dir().join(format!(
            "qlink-rollback-validation-test-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&base);
        let backup_root = base.join("updates").join("backup");
        let backup_ver = backup_root.join("2.2.8");
        let evil_sibling = base.join("updates").join("backup_evil");
        std::fs::create_dir_all(&backup_ver).unwrap();
        std::fs::create_dir_all(&evil_sibling).unwrap();

        let current_exe = base.join("Qlink.exe");
        let other_exe = base.join("OtherTarget.exe");
        let valid_backup = backup_ver.join("Qlink.exe");
        let sibling_backup = evil_sibling.join("Qlink.exe");
        let outside_backup = base.join("evil.exe");
        std::fs::write(&current_exe, b"cur").unwrap();
        std::fs::write(&other_exe, b"other").unwrap();
        std::fs::write(&valid_backup, b"bak").unwrap();
        std::fs::write(&sibling_backup, b"sib").unwrap();
        std::fs::write(&outside_backup, b"out").unwrap();

        // Valid rollback: backup inside backup_root targeting exact current_exe.
        let ok = validate_rollback_paths(
            &valid_backup.to_string_lossy(),
            &current_exe.to_string_lossy(),
            &current_exe,
            &backup_root,
        );
        assert!(ok.is_ok(), "valid rollback paths should pass: {ok:?}");

        // Reject overwriting a file other than current_exe.
        assert!(validate_rollback_paths(
            &valid_backup.to_string_lossy(),
            &other_exe.to_string_lossy(),
            &current_exe,
            &backup_root,
        )
        .is_err());

        // Reject `..` traversal even when it resolves back inside backup_root or outside.
        let traversal = format!(
            "{}\\..\\..\\evil.exe",
            backup_ver.to_string_lossy()
        );
        assert!(validate_rollback_paths(
            &traversal,
            &current_exe.to_string_lossy(),
            &current_exe,
            &backup_root,
        )
        .is_err());

        // Reject sibling directory sharing string prefix (`backup_evil` vs `backup`).
        assert!(validate_rollback_paths(
            &sibling_backup.to_string_lossy(),
            &current_exe.to_string_lossy(),
            &current_exe,
            &backup_root,
        )
        .is_err());

        // Reject arbitrary file outside backup_root.
        assert!(validate_rollback_paths(
            &outside_backup.to_string_lossy(),
            &current_exe.to_string_lossy(),
            &current_exe,
            &backup_root,
        )
        .is_err());

        // Confirm rollback-slot.json is stored under LOCALAPPDATA (not %TEMP%) when LOCALAPPDATA is set.
        if std::env::var_os("LOCALAPPDATA").is_some() {
            let slot_p = rollback_slot_path();
            assert!(!slot_p.starts_with(std::env::temp_dir()));
            assert!(slot_p.ends_with(Path::new("updates").join("rollback-slot.json")));
        }

        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn host_service_env_payload_validates_fields_and_guards_non_dev() {
        let mut opts = default_autoboot_host_opts("wss://8.156.41.13/ws", "123456");
        opts.proxy_url = Some("http://127.0.0.1:7890".into());
        let map = build_host_service_env_payload(&opts).expect("valid proxy should pass");
        assert_eq!(
            map.get("proxy_url").and_then(|v| v.as_str()),
            Some("http://127.0.0.1:7890")
        );
        if !ENABLE_DEV_TELEMETRY {
            assert!(!map.contains_key("dev_log_dir"));
            assert!(!map.contains_key("channel"));
        }

        let mut bad = opts;
        bad.proxy_url = Some("javascript:alert(1)".into());
        assert!(build_host_service_env_payload(&bad).is_err());
    }

    #[test]
    fn update_mirror_allowlist_accepts_official_and_verified_mirrors_and_rejects_untrusted() {
        let canonical_manifest =
            "https://github.com/Bireo/Qlink/releases/latest/download/update-manifest.json";
        let canonical_installer =
            "https://github.com/Bireo/Qlink/releases/download/v2.3.0/Qlink_2.3.0_x64-setup.exe";
        let api_latest = "https://api.github.com/repos/Bireo/Qlink/releases/latest";

        assert!(is_allowed_github_release_or_mirror_url(canonical_manifest));
        assert!(is_allowed_github_release_or_mirror_url(canonical_installer));
        assert!(is_allowed_github_release_or_mirror_url(api_latest));

        for prefix in GITHUB_MIRROR_PREFIXES {
            let mirrored = format!("{prefix}{canonical_installer}");
            assert!(
                is_allowed_github_release_or_mirror_url(&mirrored),
                "verified mirror should be allowed: {mirrored}"
            );
        }

        // Reject evil mirrors, Aliyun /downloads/, other repos, path traversal, and userinfo smuggling.
        let rejected = [
            "https://evil-mirror.example.com/https://github.com/Bireo/Qlink/releases/download/v2.3.0/Qlink_2.3.0_x64-setup.exe",
            "https://8.156.41.13/downloads/Qlink_2.3.0_x64-setup.exe",
            "https://qlinkapp.top/downloads/Qlink_2.3.0_x64-setup.exe",
            "https://github.com/OtherUser/Qlink/releases/download/v2.3.0/Qlink_2.3.0_x64-setup.exe",
            "https://github.com/Bireo/Qlink/releases/download/../../evil/Qlink.exe",
            "https://edgeone.gh-proxy.org/https://evil.com/Qlink.exe",
            "https://edgeone.gh-proxy.org/https://github.com/Bireo/Qlink/downloads/Qlink.exe",
            "https://github.com/Bireo/Qlink/",
            "http://github.com/Bireo/Qlink/releases/latest/download/update-manifest.json",
            "https://github.com/Bireo/Qlink/foo@evil.com/Qlink.exe",
        ];
        for bad_url in rejected {
            assert!(
                !is_allowed_github_release_or_mirror_url(bad_url),
                "untrusted url must be rejected: {bad_url}"
            );
        }

        // Localhost allowed for update download tests, but host-prefix spoofing rejected.
        assert!(is_allowed_update_download_url(
            "http://127.0.0.1:8080/Qlink_2.3.0_x64-setup.exe"
        ));
        assert!(!is_allowed_update_download_url(
            "http://localhost.evil.com/Qlink_2.3.0_x64-setup.exe"
        ));
        assert!(!is_allowed_update_download_url(
            "https://8.156.41.13/downloads/Qlink_2.3.0_x64-setup.exe"
        ));
    }

    #[test]
    fn expand_github_urls_with_mirrors_deduplicates_and_preserves_order() {
        let installer =
            "https://github.com/Bireo/Qlink/releases/download/v2.3.0/Qlink_2.3.0_x64-setup.exe"
                .to_string();
        let pre_mirrored = format!("{}{}", GITHUB_MIRROR_PREFIXES[0], installer);
        let expanded = expand_github_urls_with_mirrors(&[
            installer.clone(),
            installer.clone(),
            pre_mirrored.clone(),
        ]);

        assert_eq!(expanded.len(), 1 + GITHUB_MIRROR_PREFIXES.len());
        assert_eq!(expanded[0], installer);
        for (i, prefix) in GITHUB_MIRROR_PREFIXES.iter().enumerate() {
            assert_eq!(expanded[i + 1], format!("{prefix}{installer}"));
        }

        // Non-repo URLs (GitHub API / localhost) are kept verbatim without mirror prefixes.
        let api = "https://api.github.com/repos/Bireo/Qlink/releases/latest".to_string();
        assert_eq!(expand_github_urls_with_mirrors(&[api.clone()]), vec![api]);
    }

    #[test]
    fn validate_update_manifest_body_and_probe_route_ordering() {
        let manifest_url =
            "https://edgeone.gh-proxy.org/https://github.com/Bireo/Qlink/releases/latest/download/update-manifest.json";
        let valid_json = r#"{"version":"2.3.0","windows":{"url":"https://github.com/Bireo/Qlink/releases/download/v2.3.0/Qlink_2.3.0_x64-setup.exe"}}"#;
        assert!(validate_update_manifest_body(manifest_url, valid_json).is_ok());

        // Reject HTML error page, missing version, or tampered windows.url.
        assert!(validate_update_manifest_body(manifest_url, "<html>502 Bad Gateway</html>").is_err());
        assert!(validate_update_manifest_body(manifest_url, r#"{"version":""}"#).is_err());
        assert!(validate_update_manifest_body(
            manifest_url,
            r#"{"version":"2.3.0","windows":{"url":"https://8.156.41.13/downloads/Qlink.exe"}}"#
        )
        .is_err());
        assert!(validate_update_manifest_body(
            manifest_url,
            r#"{"version":"2.3.0","windows":{"url":"https://evil.com/Qlink.exe"}}"#
        )
        .is_err());

        // Direct GitHub <= 450ms stays #1.
        let direct =
            "https://github.com/Bireo/Qlink/releases/download/v2.3.0/Qlink_2.3.0_x64-setup.exe"
                .to_string();
        let expanded = expand_github_urls_with_mirrors(&[direct.clone()]);
        let m0 = format!("{}{}", GITHUB_MIRROR_PREFIXES[0], direct);
        let m1 = format!("{}{}", GITHUB_MIRROR_PREFIXES[1], direct);
        let fast_direct_order = order_download_routes_from_probes(
            &expanded,
            Some(&direct),
            &[
                (m0.clone(), Duration::from_millis(180)),
                (direct.clone(), Duration::from_millis(320)),
            ],
        );
        assert_eq!(fast_direct_order[0], direct);
        assert_eq!(fast_direct_order[1], m0);

        // When Direct fails probe, fastest mirrors go first and Direct stays in fallback list.
        let china_order = order_download_routes_from_probes(
            &expanded,
            Some(&direct),
            &[
                (m1.clone(), Duration::from_millis(260)),
                (m0.clone(), Duration::from_millis(410)),
            ],
        );
        assert_eq!(china_order[0], m1);
        assert_eq!(china_order[1], m0);
        assert!(china_order.contains(&direct));
        assert_eq!(china_order.len(), expanded.len());
    }
}
