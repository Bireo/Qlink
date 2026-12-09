use qlink_net::identity::DeviceIdentity;
use qlink_net::nic::gather_physical_candidates;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::io::{BufRead, BufReader, Write as _};
use std::path::PathBuf;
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
    host_manual_stop: Arc<AtomicBool>,
    host_generation: Arc<AtomicU64>,
    incoming_sessions: Arc<Mutex<Vec<IncomingHostSession>>>,
    hub_proc: Mutex<Option<Child>>,
    viewer_procs: Mutex<std::collections::HashMap<String, Child>>,
    prevent_sleep: Mutex<bool>,
    close_action: Mutex<String>,
    pending_update: Mutex<Option<PendingUpdateTask>>,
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

#[tauri::command]
fn security_devtool_triggered(app: AppHandle, reason: String) {
    let sanitized: String = reason
        .chars()
        .filter(|c| !c.is_control())
        .take(128)
        .collect();
    eprintln!("[QLINK-SECURITY] DevTools/tampering detected: {sanitized}");
    #[cfg(not(debug_assertions))]
    {
        if let Some(win) = app.get_webview_window("main") {
            let _ = win.hide();
        }
        app.exit(43);
    }
    #[cfg(debug_assertions)]
    {
        let _ = app;
    }
}

#[derive(Clone, Deserialize)]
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
    disable_telemetry: Option<bool>,
    #[serde(default)]
    allow_tun_bypass: Option<bool>,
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
    quality_intent: Option<String>,
    disable_telemetry: Option<bool>,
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
    let legacy = directories::ProjectDirs::from("io", "qlink", APP_DIR_NAME)
        .map(|d| d.config_dir().join("host-identity.json"))
        .unwrap_or_else(|| PathBuf::from("qlink-host-identity.json"));
    // SEC-08: When elevated on Windows, store host identity & assist code inside ACL-hardened
    // `%ProgramData%\Qlink\secure\<app>` (SYSTEM + Administrators only) and migrate legacy files.
    if let Some(sec_dir) = qlink_net::identity::elevated_secure_program_data_dir(APP_DIR_NAME) {
        let target = sec_dir.join("host-identity.json");
        if !target.exists() && legacy.exists() {
            if std::fs::copy(&legacy, &target).is_ok() {
                qlink_net::identity::harden_windows_private_path(&target, false);
                let _ = std::fs::remove_file(&legacy);
            }
        }
        let legacy_code = legacy.with_file_name("assist-code.txt");
        let target_code = sec_dir.join("assist-code.txt");
        if !target_code.exists() && legacy_code.exists() {
            if std::fs::copy(&legacy_code, &target_code).is_ok() {
                qlink_net::identity::harden_windows_private_path(&target_code, false);
                let _ = std::fs::remove_file(&legacy_code);
            }
        }
        return target;
    }
    legacy
}

/// SEC-09: Protected staging/rollback directory (never shared `%TEMP%` when elevated).
fn secure_updates_dir() -> PathBuf {
    if let Some(sec_dir) = qlink_net::identity::elevated_secure_program_data_dir(UPDATES_DIR_NAME) {
        return sec_dir;
    }
    let dir = directories::ProjectDirs::from("io", "qlink", APP_DIR_NAME)
        .map(|d| d.data_local_dir().join(UPDATES_DIR_NAME))
        .unwrap_or_else(|| std::env::temp_dir().join(UPDATES_DIR_NAME));
    let _ = std::fs::create_dir_all(&dir);
    dir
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

/// M-14: Requests graceful Host teardown (`shutdown` IPC so physical displays/resolutions/audio restore cleanly)
/// and falls back to `kill()` only if the process does not exit within 1200 ms.
fn graceful_stop_host_child(slot: &Mutex<Option<Child>>) {
    let mut child_opt = lock_unpoisoned(slot).take();
    let Some(mut child) = child_opt.take() else {
        return;
    };
    if matches!(child.try_wait(), Ok(None)) {
        if let Some(stdin) = child.stdin.as_mut() {
            let _ = stdin.write_all(b"{\"type\":\"shutdown\"}\n");
            let _ = stdin.flush();
        }
        let deadline = Instant::now() + Duration::from_millis(1200);
        while Instant::now() < deadline {
            if !matches!(child.try_wait(), Ok(None)) {
                return;
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        let _ = child.kill();
        let _ = child.wait();
    }
}

fn crashes_dir() -> PathBuf {
    let dir = directories::ProjectDirs::from("io", "qlink", APP_DIR_NAME)
        .map(|d| d.data_local_dir().join("crashes"))
        .unwrap_or_else(|| std::env::temp_dir().join("qlink-crashes"));
    let _ = std::fs::create_dir_all(&dir);
    dir
}

fn install_desktop_crash_panic_hook() {
    let prev = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        let dir = crashes_dir();
        let ts = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_secs())
            .unwrap_or(0);
        let loc = info
            .location()
            .map(|l| format!("{}:{}:{}", l.file(), l.line(), l.column()))
            .unwrap_or_else(|| "unknown".into());
        let body = format!("ts={ts}\ncomponent=qlink-desktop\nlocation={loc}\ninfo={info}\n");
        let _ = std::fs::write(dir.join(format!("desktop-panic-{ts}.log")), body);
        prev(info);
    }));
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
    // M-02: Never trust external `CARGO_TARGET_DIR` or developer-local drive paths in release builds!
    #[cfg(debug_assertions)]
    if let Ok(target_dir) = std::env::var("CARGO_TARGET_DIR") {
        candidates.push(PathBuf::from(&target_dir).join("release").join(&file_name));
        candidates.push(PathBuf::from(&target_dir).join("debug").join(&file_name));
    }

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
fn collect_windows_profile() -> SystemProfile {
    let lan_ip = gather_physical_candidates(0)
        .into_iter()
        .find(|c| c.kind == 1)
        .map(|c| c.addr.split(':').next().unwrap_or(&c.addr).to_string())
        .unwrap_or_default();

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
$vc = Get-CimInstance Win32_VideoController | Where-Object { $_.CurrentHorizontalResolution -gt 0 } | Select-Object -First 1
$screen = if ($vc) { "$($vc.CurrentHorizontalResolution) x $($vc.CurrentVerticalResolution) @ $($vc.CurrentRefreshRate)Hz" } else { '' }

$wpB64 = ''
$wpPath = (Get-ItemProperty 'HKCU:\Control Panel\Desktop').WallPaper
if (-not $wpPath -or -not (Test-Path $wpPath)) {
  $wpPath = Join-Path $env:APPDATA 'Microsoft\Windows\Themes\TranscodedWallpaper'
}
if ($wpPath -and (Test-Path $wpPath)) {
  Add-Type -AssemblyName System.Drawing
  $src = [System.Drawing.Image]::FromFile($wpPath)
  $tw = 768; $th = 432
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
  $ep.Param[0] = New-Object System.Drawing.Imaging.EncoderParameter([System.Drawing.Imaging.Encoder]::Quality, [long]82)
  $bmp.Save($ms, $codec, $ep)
  $wpB64 = 'data:image/jpeg;base64,' + [Convert]::ToBase64String($ms.ToArray())
  $g.Dispose(); $bmp.Dispose(); $src.Dispose(); $ms.Dispose()
}
@{ cpu = "$cpu"; gpu = "$gpu"; ram_gb = $ram; os_version = "$osVer"; screen = "$screen"; wallpaper_b64 = "$wpB64" } | ConvertTo-Json -Compress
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
                    screen: v["screen"].as_str().unwrap_or("").to_string(),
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
        screen: String::new(),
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
        let path = std::path::Path::new(trimmed);
        // M-02: Never fall back to `cmd.exe /C start` shell execution.
        if !path.is_file() {
            return Err("目标应用文件不存在或不可直接启动".into());
        }
        Command::new(path)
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
            CACHED_PROFILE.get_or_init(collect_windows_profile).clone()
        })
        .await
        .unwrap_or_else(|_| SystemProfile {
            cpu: String::new(),
            gpu: String::new(),
            ram_gb: 0,
            os_version: "Windows".into(),
            screen: String::new(),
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
        host_running: is_child_alive(&state.host_proc),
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
        qlink_net::identity::harden_windows_private_path(dir, true);
    }
    let tmp = path.with_extension("tmp");
    if std::fs::write(&tmp, code).is_ok() {
        let _ = std::fs::rename(&tmp, &path);
        qlink_net::identity::harden_windows_private_path(&path, false);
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

fn apply_windows_prevent_sleep(enabled: bool) {
    #[cfg(windows)]
    {
        const ES_CONTINUOUS: u32 = 0x8000_0000;
        const ES_SYSTEM_REQUIRED: u32 = 0x0000_0001;
        extern "system" {
            fn SetThreadExecutionState(es_flags: u32) -> u32;
        }
        let flags = if enabled {
            ES_CONTINUOUS | ES_SYSTEM_REQUIRED
        } else {
            ES_CONTINUOUS
        };
        unsafe {
            let _ = SetThreadExecutionState(flags);
        }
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
fn toggle_window_visibility(app: AppHandle) -> Result<bool, String> {
    if let Some(win) = app.get_webview_window("main") {
        let visible = win.is_visible().unwrap_or(true);
        if visible {
            win.hide().map_err(|e| format!("隐藏窗口失败: {e}"))?;
            return Ok(false);
        } else {
            let _ = win.unminimize();
            win.show().map_err(|e| format!("显示窗口失败: {e}"))?;
            let _ = win.set_focus();
            return Ok(true);
        }
    }
    Ok(true)
}

#[tauri::command]
fn get_autostart() -> bool {
    #[cfg(windows)]
    {
        let mut task_cmd = Command::new("schtasks");
        task_cmd.creation_flags(CREATE_NO_WINDOW);
        task_cmd.args(["/Query", "/TN", AUTOSTART_TASK_NAME]);
        if task_cmd.output().map(|o| o.status.success()).unwrap_or(false) {
            return true;
        }
        let mut cmd = Command::new("reg");
        cmd.creation_flags(CREATE_NO_WINDOW);
        cmd.args([
            "query",
            r"HKCU\Software\Microsoft\Windows\CurrentVersion\Run",
            "/v",
            AUTOSTART_REG_VALUE,
        ]);
        return cmd.output().map(|o| o.status.success()).unwrap_or(false);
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
            let tr = format!("\"{}\" --autostart", exe.to_string_lossy());
            let mut task_cmd = Command::new("schtasks");
            task_cmd.creation_flags(CREATE_NO_WINDOW);
            task_cmd.args([
                "/Create",
                "/TN",
                AUTOSTART_TASK_NAME,
                "/SC",
                "ONLOGON",
                "/RL",
                "HIGHEST",
                "/F",
                "/TR",
                &tr,
            ]);
            let task_out = task_cmd
                .output()
                .map_err(|e| format!("创建高权限开机启动任务失败: {e}"))?;
            if !task_out.status.success() {
                // Fallback to HKCU\Run if schtasks is unavailable
                let mut cmd = Command::new("reg");
                cmd.creation_flags(CREATE_NO_WINDOW);
                cmd.args([
                    "add",
                    r"HKCU\Software\Microsoft\Windows\CurrentVersion\Run",
                    "/v",
                    AUTOSTART_REG_VALUE,
                    "/t",
                    "REG_SZ",
                    "/d",
                    &tr,
                    "/f",
                ]);
                let out = cmd.output().map_err(|e| format!("更新开机启动失败: {e}"))?;
                if !out.status.success() {
                    return Err("无法写入开机启动项".into());
                }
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

/// Automatically upgrades an existing legacy `QlinkAutoStart` task/Run entry (created without
/// `--autostart`) so upgrading users also get silent background tray boot without toggling settings.
fn ensure_autostart_uses_silent_flag() {
    #[cfg(windows)]
    {
        let mut q = Command::new("schtasks");
        q.creation_flags(CREATE_NO_WINDOW);
        q.args(["/Query", "/TN", AUTOSTART_TASK_NAME, "/FO", "LIST", "/V"]);
        if let Ok(out) = q.output() {
            if out.status.success() {
                let text = String::from_utf8_lossy(&out.stdout);
                if !text.contains("--autostart") {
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
                let text = String::from_utf8_lossy(&out.stdout);
                if !text.contains("--autostart") {
                    let _ = set_autostart(true);
                }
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

fn show_and_focus_main_window(app: &AppHandle) {
    if let Some(win) = app.get_webview_window("main") {
        let _ = win.unminimize();
        let _ = win.show();
        let _ = win.set_focus();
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
        .on_tray_icon_event(|tray, event| {
            if let TrayIconEvent::Click {
                button: MouseButton::Left,
                button_state: MouseButtonState::Up,
                ..
            } = event
            {
                show_and_focus_main_window(tray.app_handle());
            }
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
    if let Some(win) = app.get_webview_window("main") {
        apply_window_theme_chrome(&win, actual_dark, follow);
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

fn build_host_command(
    bin: &PathBuf,
    identity_path: &PathBuf,
    fallback_assist_code: &str,
    opts: &HostLaunchOptions,
) -> Result<Command, String> {
    let ws_url = validate_ws_url(&opts.hub_ws_url)?;
    let assist_code = validate_optional_assist_code(&opts.assist_code)?;
    let proxy_url = validate_optional_proxy_url(&opts.proxy_url)?;
    let download_dir = match opts.download_dir.as_deref() {
        Some(raw) if !raw.trim().is_empty() => Some(ensure_safe_user_folder(raw)?),
        _ => None,
    };

    let mut cmd = hidden_cmd(bin);
    cmd.arg("--hub-url")
        .arg(ws_url)
        .arg("--identity")
        .arg(identity_path)
        .arg("--fps")
        .arg(opts.fps.clamp(5, 144).to_string())
        .arg("--bitrate-kbps")
        .arg(opts.bitrate_kbps.clamp(500, 50_000).to_string());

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
    // SEC-07: Always scope elevated `qlink-host-win` file transfer to an explicit `--file-root`
    let effective_file_root = download_dir.clone().unwrap_or_else(|| {
        std::env::var_os("USERPROFILE")
            .or_else(|| std::env::var_os("HOME"))
            .map(PathBuf::from)
            .map(|h| {
                let dl = h.join("Downloads");
                if dl.exists() { dl } else { h }
            })
            .unwrap_or_else(|| std::env::temp_dir().join("QlinkFiles"))
    });
    let _ = std::fs::create_dir_all(&effective_file_root);
    cmd.arg("--file-root").arg(&effective_file_root);
    if let Some(dir_pb) = download_dir {
        cmd.env("QLINK_DOWNLOAD_DIR", dir_pb);
    }
    if let Some(proxy) = proxy_url {
        cmd.env("QLINK_PROXY_URL", proxy);
    }
    if opts.disable_telemetry.unwrap_or(false) {
        cmd.env("QLINK_DISABLE_TELEMETRY", "1");
    }
    // Bypass local Clash/Mihomo Fake-IP TUN on desktop Host by default unless user explicitly opted out,
    // preventing domestic P2P UDP from tromboning through overseas proxy exits (260-505ms base RTT).
    let allow_tun = opts.allow_tun_bypass.unwrap_or(true);
    cmd.env("QLINK_ALLOW_TUN_BYPASS", if allow_tun { "1" } else { "0" });
    if ENABLE_DEV_TELEMETRY {
        cmd.env("QLINK_CHANNEL", CHANNEL_STR);
        cmd.env("QLINK_DEV_LOG_DIR", dev_logs_dir());
    }
    apply_stage7_capture_env(&mut cmd, "host");

    cmd.arg("--ipc-stdin")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    Ok(cmd)
}

#[tauri::command]
fn start_host_daemon(
    app: AppHandle,
    state: State<'_, AppState>,
    opts: HostLaunchOptions,
) -> Result<(), String> {
    state.host_manual_stop.store(false, Ordering::Release);
    let my_gen = state.host_generation.fetch_add(1, Ordering::AcqRel) + 1;
    graceful_stop_host_child(&state.host_proc);

    let bin = resolve_companion_bin(&app, "qlink-host-win")?;
    let fallback_code = lock_unpoisoned(&state.assist_code).clone();
    let mut cmd = build_host_command(&bin, &state.identity_path, &fallback_code, &opts)?;

    let mut child = cmd
        .spawn()
        .map_err(|e| format!("启动本机被控核心失败: {e}"))?;
    assign_child_to_kill_job(&child);
    lock_unpoisoned(&state.incoming_sessions).clear();
    let _ = app.emit("host-incoming-sessions", Vec::<IncomingHostSession>::new());

    let stdout_opt = child.stdout.take();
    let stderr_opt = child.stderr.take();
    *lock_unpoisoned(&state.host_proc) = Some(child);

    // M-12: Host stdout reader + stderr capture + bounded crash supervisor auto-restart.
    let sessions_arc = state.incoming_sessions.clone();
    let host_proc_arc = state.host_proc.clone();
    let manual_stop_arc = state.host_manual_stop.clone();
    let gen_arc = state.host_generation.clone();
    let identity_path = state.identity_path.clone();
    let app_clone = app.clone();
    let opts_clone = opts;

    std::thread::Builder::new()
        .name("qlink-host-supervisor".into())
        .spawn(move || {
            let mut cur_stdout = stdout_opt;
            let mut cur_stderr = stderr_opt;
            let mut restart_window_start = Instant::now();
            let mut restarts_in_window: u32 = 0;

            loop {
                let stderr_tail = Arc::new(Mutex::new(String::new()));
                let stderr_handle = cur_stderr.take().map(|stderr| {
                    let tail_ref = stderr_tail.clone();
                    std::thread::Builder::new()
                        .name("qlink-host-stderr".into())
                        .spawn(move || {
                            use std::io::Read;
                            let mut buf = [0u8; 1024];
                            let mut r = stderr;
                            let mut ring = String::new();
                            while let Ok(n) = r.read(&mut buf) {
                                if n == 0 {
                                    break;
                                }
                                ring.push_str(&String::from_utf8_lossy(&buf[..n]));
                                if ring.len() > 4096 {
                                    let mut cut = ring.len() - 4096;
                                    while cut < ring.len() && !ring.is_char_boundary(cut) {
                                        cut += 1;
                                    }
                                    ring.drain(..cut);
                                }
                            }
                            *lock_unpoisoned(&tail_ref) = ring;
                        })
                        .ok()
                });

                if let Some(stdout) = cur_stdout.take() {
                    for line in BufReader::new(stdout).lines().map_while(Result::ok) {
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
                }
                if let Some(Some(h)) = stderr_handle {
                    let _ = h.join();
                }

                lock_unpoisoned(&sessions_arc).clear();
                let _ = app_clone.emit("host-incoming-sessions", Vec::<IncomingHostSession>::new());

                if manual_stop_arc.load(Ordering::Acquire) || gen_arc.load(Ordering::Acquire) != my_gen {
                    break;
                }

                let exit_code = {
                    let mut guard = lock_unpoisoned(&host_proc_arc);
                    if let Some(mut ch) = guard.take() {
                        match ch.try_wait() {
                            Ok(Some(status)) => status.code(),
                            Ok(None) => {
                                // Ensure old daemon fully terminates before respawning to prevent
                                // two `qlink-host-win` processes racing on the same device_id!
                                let _ = ch.kill();
                                ch.wait().ok().and_then(|s| s.code())
                            }
                            Err(_) => Some(-1),
                        }
                    } else {
                        Some(-1)
                    }
                };
                if manual_stop_arc.load(Ordering::Acquire) || gen_arc.load(Ordering::Acquire) != my_gen {
                    break;
                }

                let tail = lock_unpoisoned(&stderr_tail).clone();
                let ts = std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .map(|d| d.as_secs())
                    .unwrap_or(0);
                let _ = std::fs::write(
                    crashes_dir().join(format!("host-exit-{ts}.log")),
                    format!("ts={ts}\nexit_code={exit_code:?}\nstderr_tail:\n{tail}\n"),
                );

                if restart_window_start.elapsed() > Duration::from_secs(120) {
                    restart_window_start = Instant::now();
                    restarts_in_window = 0;
                }
                restarts_in_window = restarts_in_window.saturating_add(1);
                // Never permanently abandon host supervision on transient GPU TDR / wake bursts:
                // escalate to capped 30s backoff so the PC ALWAYS self-heals back online!
                let backoff_secs = if restarts_in_window <= 3 {
                    (1u64 << (restarts_in_window - 1)).min(6)
                } else {
                    30
                };
                let _ = app_clone.emit(
                    "host-crashed",
                    serde_json::json!({ "restarted": true, "attempt": restarts_in_window, "backoff_secs": backoff_secs, "exit_code": exit_code }),
                );
                std::thread::sleep(Duration::from_secs(backoff_secs));
                if manual_stop_arc.load(Ordering::Acquire) || gen_arc.load(Ordering::Acquire) != my_gen {
                    break;
                }

                let Ok(mut next_cmd) = build_host_command(&bin, &identity_path, &fallback_code, &opts_clone) else {
                    break;
                };
                match next_cmd.spawn() {
                    Ok(mut next_child) => {
                        assign_child_to_kill_job(&next_child);
                        cur_stdout = next_child.stdout.take();
                        cur_stderr = next_child.stderr.take();
                        let mut guard = lock_unpoisoned(&host_proc_arc);
                        if manual_stop_arc.load(Ordering::Acquire) || gen_arc.load(Ordering::Acquire) != my_gen {
                            let _ = next_child.kill();
                            let _ = next_child.wait();
                            break;
                        }
                        *guard = Some(next_child);
                    }
                    Err(_) => break,
                }
            }
        })
        .ok();
    Ok(())
}

#[tauri::command]
fn stop_host_daemon(app: AppHandle, state: State<'_, AppState>) {
    state.host_manual_stop.store(true, Ordering::Release);
    state.host_generation.fetch_add(1, Ordering::AcqRel);
    graceful_stop_host_child(&state.host_proc);
    lock_unpoisoned(&state.incoming_sessions).clear();
    let _ = app.emit("host-incoming-sessions", Vec::<IncomingHostSession>::new());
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
    if !host_alive {
        lock_unpoisoned(&state.incoming_sessions).clear();
        return Vec::new();
    }
    lock_unpoisoned(&state.incoming_sessions).clone()
}

#[tauri::command]
fn disconnect_incoming_control(
    app: AppHandle,
    state: State<'_, AppState>,
    viewer_device_id: Option<String>,
) -> Result<bool, String> {
    use std::io::Write;
    let mut hp = lock_unpoisoned(&state.host_proc);
    let Some(child) = hp.as_mut() else {
        lock_unpoisoned(&state.incoming_sessions).clear();
        let _ = app.emit("host-incoming-sessions", Vec::<IncomingHostSession>::new());
        return Ok(false);
    };
    if !matches!(child.try_wait(), Ok(None)) {
        lock_unpoisoned(&state.incoming_sessions).clear();
        let _ = app.emit("host-incoming-sessions", Vec::<IncomingHostSession>::new());
        return Ok(false);
    }
    let cmd_json = match viewer_device_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        Some(vid) => serde_json::json!({ "type": "disconnect_viewer", "viewer_id": vid }).to_string(),
        None => serde_json::json!({ "type": "disconnect_all" }).to_string(),
    };
    if let Some(ref mut stdin) = child.stdin {
        writeln!(stdin, "{cmd_json}").map_err(|e| format!("发送断开远控指令失败: {e}"))?;
        let _ = stdin.flush();
        // Optimistically clear local incoming_sessions snapshot so the Desktop UI reflects the
        // disconnect immediately without racing `qlink-host-win` stdout propagation.
        let remaining: Vec<IncomingHostSession> = {
            let mut list = lock_unpoisoned(&state.incoming_sessions);
            match viewer_device_id
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                Some(vid) => list.retain(|s| s.viewer_device_id != vid),
                None => list.clear(),
            }
            list.clone()
        };
        let _ = app.emit("host-incoming-sessions", remaining);
        return Ok(true);
    }
    Ok(false)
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
        lock_unpoisoned(&state.incoming_sessions).clear();
        return None;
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
        cmd.arg("--fps").arg(fps.clamp(15, 144).to_string());
    }
    if let Some(br) = opts.bitrate_kbps {
        cmd.arg("--bitrate-kbps")
            .arg(br.clamp(1000, 50_000).to_string());
    }
    if opts.auto_quality == Some(false) {
        cmd.arg("--no-auto-quality");
    }
    if let Some(ref intent) = opts.quality_intent {
        let norm = match intent.trim() {
            "office_text" => "office_text",
            "gaming" => "gaming",
            "power_save" => "power_save",
            _ => "auto",
        };
        cmd.arg("--quality-intent").arg(norm);
        cmd.env("QLINK_QUALITY_INTENT", norm);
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
    if opts.disable_telemetry.unwrap_or(false) {
        cmd.env("QLINK_DISABLE_TELEMETRY", "1");
    }
    if ENABLE_DEV_TELEMETRY {
        cmd.env("QLINK_CHANNEL", CHANNEL_STR);
        cmd.env("QLINK_DEV_LOG_DIR", dev_logs_dir());
    }
    apply_stage7_capture_env(&mut cmd, "viewer");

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
    const SW_SHOW: i32 = 5;
    const SW_RESTORE: i32 = 9;
    extern "system" {
        fn CreateMutexW(
            attrs: *const std::ffi::c_void,
            initial_owner: i32,
            name: *const u16,
        ) -> *mut std::ffi::c_void;
        fn GetLastError() -> u32;
        fn FindWindowW(class_name: *const u16, window_name: *const u16) -> *mut std::ffi::c_void;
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
                let title: Vec<u16> = MAIN_WINDOW_TITLE.encode_utf16().collect();
                let hwnd = FindWindowW(std::ptr::null(), title.as_ptr());
                if !hwnd.is_null() {
                    ShowWindow(hwnd, SW_SHOW);
                    ShowWindow(hwnd, SW_RESTORE);
                    SetForegroundWindow(hwnd);
                }
            }
            return None;
        }
        Some(handle)
    }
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

// Enabled out-of-the-box in Qlink Dev / Lab builds; strictly OFF by default in Prod builds.
static STAGE7_CAPTURE_ACTIVE: AtomicBool = AtomicBool::new(ENABLE_DEV_TELEMETRY);
static STAGE7_CAPTURE_RAW_IP: AtomicBool = AtomicBool::new(false);

fn broadcast_stage7_ipc(state: &AppState, cmd_json: &str) {
    {
        let mut hp = lock_unpoisoned(&state.host_proc);
        if let Some(child) = hp.as_mut() {
            if matches!(child.try_wait(), Ok(None)) {
                if let Some(ref mut stdin) = child.stdin {
                    let _ = writeln!(stdin, "{cmd_json}");
                    let _ = stdin.flush();
                }
            }
        }
    }
    {
        let mut vps = lock_unpoisoned(&state.viewer_procs);
        for child in vps.values_mut() {
            if matches!(child.try_wait(), Ok(None)) {
                if let Some(ref mut stdin) = child.stdin {
                    let _ = writeln!(stdin, "{cmd_json}");
                    let _ = stdin.flush();
                }
            }
        }
    }
}

fn stage7_capture_dir() -> PathBuf {
    std::env::var("QLINK_STAGE7_DIR")
        .or_else(|_| std::env::var("QLINK_PERF_TRACE_DIR"))
        .map(PathBuf::from)
        .unwrap_or_else(|_| dev_logs_dir().join("stage7"))
}

fn env_is_truthy(name: &str) -> bool {
    std::env::var(name).ok().is_some_and(|v| {
        let t = v.trim();
        t == "1"
            || t.eq_ignore_ascii_case("true")
            || t.eq_ignore_ascii_case("yes")
            || t.eq_ignore_ascii_case("on")
    })
}

fn apply_stage7_capture_env(cmd: &mut Command, role: &str) {
    let active = STAGE7_CAPTURE_ACTIVE.load(Ordering::Acquire)
        || env_is_truthy("QLINK_STAGE7_CAPTURE")
        || env_is_truthy("QLINK_PERF_TRACE")
        || env_is_truthy("QLINK_WIRE_CAPTURE");
    if active {
        let dir = stage7_capture_dir();
        let _ = std::fs::create_dir_all(&dir);
        cmd.env("QLINK_STAGE7_CAPTURE", "1");
        cmd.env("QLINK_STAGE7_DIR", &dir);
        cmd.env("QLINK_STAGE7_ROLE", role);
        cmd.env("QLINK_PERF_TRACE", "1");
        cmd.env("QLINK_PERF_TRACE_DIR", &dir);
        cmd.env("QLINK_PERF_TRACE_ROLE", role);
        cmd.env("QLINK_WIRE_CAPTURE", "1");
        cmd.env("QLINK_WIRE_CAPTURE_DIR", &dir);
        cmd.env("QLINK_WIRE_CAPTURE_ROLE", role);
        if STAGE7_CAPTURE_RAW_IP.load(Ordering::Acquire) || env_is_truthy("QLINK_WIRE_CAPTURE_RAW_IP") {
            cmd.env("QLINK_WIRE_CAPTURE_RAW_IP", "1");
        }
    }
    // Forward explicit Stage 0-6 tuning & rollback switches from parent environment so GUI dual-machine A/B works.
    for (k, v) in std::env::vars() {
        let is_forwardable = k.starts_with("QLINK_S2_")
            || k.starts_with("QLINK_S4_")
            || k.starts_with("QLINK_S5_")
            || k.starts_with("QLINK_S6_")
            || matches!(
                k.as_str(),
                "QLINK_PERF_FORCE_VENDOR"
                    | "QLINK_DEGRADE_ORDER"
                    | "QLINK_SQC_LEGACY_GOVERNOR"
                    | "QLINK_NACK_POLICY_LEGACY"
                    | "QLINK_CONTENT_ADAPTIVE_ENC"
                    | "QLINK_UNIFIED_COLOR_SCALE"
                    | "QLINK_RENDER_PACER"
                    | "QLINK_LEGACY_DECODE_QUEUE"
                    | "QLINK_ALLOW_TUN_BYPASS"
                    | "QLINK_DISABLE_VIEWER_IDR_ARBITER"
                    | "QLINK_TIER_AUTO_MIGRATE"
            );
        if is_forwardable {
            cmd.env(k, v);
        }
    }
}

#[tauri::command]
fn set_stage7_capture(
    state: State<'_, AppState>,
    enabled: bool,
    raw_ip: Option<bool>,
) -> Result<serde_json::Value, String> {
    STAGE7_CAPTURE_ACTIVE.store(enabled, Ordering::Release);
    if let Some(r) = raw_ip {
        STAGE7_CAPTURE_RAW_IP.store(r, Ordering::Release);
    }
    let dir = stage7_capture_dir();
    if enabled {
        std::fs::create_dir_all(&dir).map_err(|e| format!("创建 Stage 7 采集目录失败: {e}"))?;
    }
    let raw = STAGE7_CAPTURE_RAW_IP.load(Ordering::Acquire);
    let ipc = serde_json::json!({
        "type": "set_stage7_capture",
        "enabled": enabled,
        "dir": dir.to_string_lossy(),
        "raw_ip": raw,
    })
    .to_string();
    broadcast_stage7_ipc(&state, &ipc);
    Ok(serde_json::json!({
        "enabled": enabled,
        "raw_ip": raw,
        "dir": dir.to_string_lossy(),
    }))
}

#[tauri::command]
fn clear_stage7_capture(state: State<'_, AppState>) -> Result<serde_json::Value, String> {
    broadcast_stage7_ipc(&state, r#"{"type":"flush_stage7"}"#);
    let dir = stage7_capture_dir();
    let mut removed = 0usize;
    if let Ok(rd) = std::fs::read_dir(&dir) {
        for entry in rd.flatten() {
            let p = entry.path();
            if p.is_file() && std::fs::remove_file(&p).is_ok() {
                removed += 1;
            }
        }
    }
    Ok(serde_json::json!({
        "removed": removed,
        "dir": dir.to_string_lossy(),
    }))
}

#[tauri::command]
fn get_stage7_capture_status() -> serde_json::Value {
    let dir = stage7_capture_dir();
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
    serde_json::json!({
        "enabled": STAGE7_CAPTURE_ACTIVE.load(Ordering::Acquire) || env_is_truthy("QLINK_STAGE7_CAPTURE"),
        "raw_ip": STAGE7_CAPTURE_RAW_IP.load(Ordering::Acquire) || env_is_truthy("QLINK_WIRE_CAPTURE_RAW_IP"),
        "dir": dir.to_string_lossy(),
        "file_count": file_count,
        "pcap_count": pcap_count,
        "total_bytes": total_bytes,
    })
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
    // Include recent panic/crash logs from dev & legacy crash directories so crashes are never invisible in ZIPs.
    let mut crash_dirs = vec![ldir.join("crashes")];
    if let Some(parent) = ldir.parent() {
        crash_dirs.push(parent.join("crashes"));
    }
    if let Some(prod_base) = directories::ProjectDirs::from("io", "qlink", "Qlink") {
        let legacy_dir = prod_base.data_local_dir().join("crashes");
        if !crash_dirs.contains(&legacy_dir) {
            crash_dirs.push(legacy_dir);
        }
    }
    let mut crash_files: Vec<(std::time::SystemTime, String, PathBuf)> = Vec::new();
    for cdir in crash_dirs {
        if let Ok(rd) = std::fs::read_dir(&cdir) {
            for entry in rd.flatten() {
                let p = entry.path();
                let Ok(meta) = std::fs::metadata(&p) else { continue };
                if !meta.is_file() || meta.len() == 0 || meta.len() > 512 * 1024 {
                    continue;
                }
                let Some(name) = p.file_name().and_then(|n| n.to_str()) else { continue };
                if name.ends_with(".log") || name.ends_with(".txt") {
                    crash_files.push((
                        meta.modified().unwrap_or(std::time::UNIX_EPOCH),
                        name.to_string(),
                        p,
                    ));
                }
            }
        }
    }
    crash_files.sort_by(|a, b| b.0.cmp(&a.0));
    let mut seen_crash_names = std::collections::HashSet::new();
    for (_, name, p) in crash_files.into_iter().take(12) {
        if seen_crash_names.insert(name.clone()) {
            if let Ok(bytes) = std::fs::read(&p) {
                extra_owned.push((format!("crashes/{name}"), bytes));
            }
        }
    }
    // Flush live Host & Viewer Stage 7 buffers (.pcapng / perf_trace / sqc_decisions / sys_resources) before zipping!
    broadcast_stage7_ipc(&state, r#"{"type":"flush_stage7"}"#);
    tokio::time::sleep(Duration::from_millis(120)).await;
    let s7_dir = stage7_capture_dir();
    let mut stage7_bundled: Vec<String> = Vec::new();
    if s7_dir.exists() {
        let mut candidates: Vec<(std::time::SystemTime, String, PathBuf, u64)> = Vec::new();
        if let Ok(rd) = std::fs::read_dir(&s7_dir) {
            for entry in rd.flatten() {
                let path = entry.path();
                // Use `std::fs::metadata(&path)` to bypass stale Windows NTFS directory-entry 0B cache on open files.
                let Ok(meta) = std::fs::metadata(&path) else { continue };
                if !meta.is_file() {
                    continue;
                }
                let Some(name) = path.file_name().and_then(|n| n.to_str()) else {
                    continue;
                };
                let ok_ext = name.ends_with(".jsonl")
                    || name.ends_with(".json")
                    || name.ends_with(".pcapng")
                    || name.ends_with(".txt");
                if !ok_ext {
                    continue;
                }
                let mtime = meta.modified().unwrap_or(std::time::UNIX_EPOCH);
                candidates.push((mtime, name.to_string(), path, meta.len()));
            }
        }
        // Prioritize active files over `.prev.` rotated archives, newest first; cap at 16 files / 32 MiB.
        candidates.sort_by(|a, b| {
            let a_prev = a.1.contains(".prev.");
            let b_prev = b.1.contains(".prev.");
            a_prev.cmp(&b_prev).then_with(|| b.0.cmp(&a.0))
        });
        let mut budget_bytes: u64 = 32 * 1024 * 1024;
        for (_, name, path, _len) in candidates.into_iter().take(16) {
            if budget_bytes < 4096 {
                break;
            }
            if let Ok(mut bytes) = std::fs::read(&path) {
                if bytes.is_empty() {
                    continue;
                }
                if (bytes.len() as u64) > budget_bytes {
                    if name.ends_with(".jsonl") {
                        // Keep newest tail of oversized JSONL aligned on newline instead of dropping it silently.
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
                let zip_name = format!("stage7/{name}");
                stage7_bundled.push(zip_name.clone());
                extra_owned.push((zip_name, bytes));
            }
        }
    }
    let net_report = qlink_net::diag::run_network_diagnostics(None).await.ok();
    let summary = serde_json::json!({
        "schema": "qlink-dev-diag-v3",
        "channel": CHANNEL_STR,
        "slice_only": slice,
        "exported_at_unix": ts_secs,
        "client_version": env!("CARGO_PKG_VERSION"),
        "device_id": state.identity.device_id,
        "stage7_capture_dir": s7_dir.to_string_lossy(),
        "stage7_files": stage7_bundled,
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
    {
        let mut hp = lock_unpoisoned(&state.host_proc);
        if let Some(child) = hp.as_mut() {
            if matches!(child.try_wait(), Ok(None)) {
                host_running = true;
                if let Some(ref mut stdin) = child.stdin {
                    let cmd = serde_json::json!({
                        "type": "export_diag",
                        "path": host_flight_path.to_string_lossy(),
                    })
                    .to_string();
                    let _ = writeln!(stdin, "{cmd}");
                    let _ = stdin.flush();
                }
            }
        }
    }
    if host_running {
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

#[tauri::command]
fn begin_update_download(file_name: String) -> Result<String, String> {
    let trimmed = file_name.trim();
    if trimmed.is_empty()
        || trimmed.len() > 80
        || !trimmed.starts_with("Qlink_")
        || !trimmed.ends_with(".exe")
        || !trimmed
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-'))
    {
        return Err("无效的安装包文件名".into());
    }
    let dir = secure_updates_dir();
    std::fs::create_dir_all(&dir).map_err(|e| format!("创建更新目录失败: {e}"))?;
    let target = dir.join(trimmed);
    std::fs::File::create(&target).map_err(|e| format!("创建临时安装包失败: {e}"))?;
    qlink_net::identity::harden_windows_private_path(&target, false);
    Ok(trimmed.to_string())
}

#[tauri::command]
fn append_update_chunk(file_name: String, chunk_base64: String) -> Result<u64, String> {
    use base64::Engine as _;
    use std::io::Write as _;
    if (!file_name.starts_with("Qlink_") && !file_name.starts_with("Qlink-Dev_"))
        || !file_name.ends_with(".exe")
        || !file_name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-'))
    {
        return Err("无效的安装包文件名".into());
    }
    let bytes = base64::engine::general_purpose::STANDARD
        .decode(chunk_base64.trim())
        .map_err(|_| "更新数据块解码失败".to_string())?;
    let target = secure_updates_dir().join(&file_name);
    let mut f = std::fs::OpenOptions::new()
        .append(true)
        .open(&target)
        .map_err(|e| format!("写入更新包失败: {e}"))?;
    f.write_all(&bytes)
        .map_err(|e| format!("写入更新包失败: {e}"))?;
    Ok(f.metadata().map(|m| m.len()).unwrap_or(0))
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
        apply_window_theme_chrome(&existing, dark, false);
        let _ = existing.show();
        let _ = existing.unminimize();
        let _ = existing.set_focus();
        if let Some(main_win) = app.get_webview_window("main") {
            let _ = main_win.hide();
        }
        return Ok(());
    }

    let theme_param = if dark { "dark" } else { "light" };
    let url = tauri::WebviewUrl::App(
        format!("index.html?mode=updater&theme={theme_param}").into(),
    );
    let win = tauri::WebviewWindowBuilder::new(&app, "updater", url)
        .title("Qlink 更新")
        .inner_size(440.0, 280.0)
        .min_inner_size(440.0, 280.0)
        .max_inner_size(440.0, 280.0)
        .resizable(false)
        .maximizable(false)
        .decorations(false)
        .shadow(false)
        .center()
        .visible(false)
        .build()
        .map_err(|e| {
            *lock_unpoisoned(&state.pending_update) = None;
            format!("创建独立更新窗口失败: {e}")
        })?;

    apply_window_theme_chrome(&win, dark, false);
    let _ = win.show();
    let _ = win.set_focus();
    // Hide the main window ONLY after the updater mini-window really exists, so a failure can
    // never leave the user with no visible window.
    if let Some(main_win) = app.get_webview_window("main") {
        let _ = main_win.hide();
    }
    Ok(())
}

#[tauri::command]
fn get_pending_update_task(state: State<'_, AppState>) -> Option<PendingUpdateTask> {
    lock_unpoisoned(&state.pending_update).clone()
}

#[tauri::command]
async fn cancel_updater_and_restore_main(
    app: AppHandle,
    state: State<'_, AppState>,
) -> Result<(), String> {
    *lock_unpoisoned(&state.pending_update) = None;
    if let Some(main_win) = app.get_webview_window("main") {
        let _ = main_win.show();
        let _ = main_win.unminimize();
        let _ = main_win.set_focus();
    }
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

/// Self-consistent Authenticode requirement for OTA & A/B rollback:
/// - Debug builds: opt-in via `QLINK_REQUIRE_AUTHENTICODE=1`.
/// - Release builds: fail-closed (`true`) whenever the currently running binary itself carries a
///   valid trusted Authenticode signature (blocks signed -> unsigned downgrade attacks). When the
///   running binary itself is unsigned (e.g. Dev channel / pre-EV-cert builds), `WinVerifyTrust`
///   still runs with `require_signed = false` so any forged/corrupted signature is ALWAYS rejected
///   while clean unsigned builds are verified via mandatory HTTPS + exact SHA-256 (+ Ed25519 root key).
fn should_require_authenticode() -> bool {
    if cfg!(debug_assertions) {
        return std::env::var("QLINK_REQUIRE_AUTHENTICODE")
            .ok()
            .is_some_and(|v| v == "1" || v.eq_ignore_ascii_case("true"));
    }
    std::env::current_exe()
        .ok()
        .is_some_and(|exe| verify_windows_authenticode(&exe, true).is_ok())
}

#[tauri::command]
fn rollback_to_previous_version(app: AppHandle) -> Result<String, String> {
    use sha2::{Digest as _, Sha256};
    let slot = get_rollback_slot().ok_or_else(|| "当前没有可回滚的备份版本".to_string())?;
    let backup = slot
        .get("backup_exe")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| "未找到旧版本备份文件".to_string())?;
    let expected_backup_sha = slot
        .get("backup_sha256")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| s.len() == 64 && s.bytes().all(|b| b.is_ascii_hexdigit()))
        .ok_or_else(|| "回滚元数据缺少合法 SHA-256 摘要，已拒绝回滚".to_string())?;
    let prev_ver = slot
        .get("previous_version")
        .and_then(|v| v.as_str())
        .unwrap_or("previous")
        .to_string();

    // SEC-09: Enforce strict containment inside protected `secure_updates_dir()/backup`,
    // match destination strictly to `current_exe()`, verify SHA-256 and Authenticode before execution!
    let updates_dir = secure_updates_dir();
    let backup_root = std::fs::canonicalize(updates_dir.join("backup"))
        .map_err(|_| "回滚备份目录无效".to_string())?;
    let backup_canon = std::fs::canonicalize(PathBuf::from(backup))
        .map_err(|_| "备份文件已不存在，无法回滚".to_string())?;
    if !backup_canon.starts_with(&backup_root) {
        return Err("备份文件路径越界，已拒绝执行回滚".into());
    }
    let current_exe = std::env::current_exe()
        .and_then(std::fs::canonicalize)
        .map_err(|e| format!("无法解析当前程序路径: {e}"))?;
    let backup_bytes = std::fs::read(&backup_canon)
        .map_err(|e| format!("读取备份文件失败: {e}"))?;
    let actual_backup_sha = hex::encode(Sha256::digest(&backup_bytes));
    if !actual_backup_sha.eq_ignore_ascii_case(expected_backup_sha) {
        return Err("回滚备份文件 SHA-256 校验失败，已拒绝回滚".into());
    }
    let require_auth = should_require_authenticode();
    verify_windows_authenticode(&backup_canon, require_auth)?;

    #[cfg(windows)]
    {
        let pid = std::process::id();
        let slot_path = updates_dir.join("rollback-slot.json");
        let backup_str = backup_canon.to_string_lossy().to_string();
        let dest_str = current_exe.to_string_lossy().to_string();
        let ps = format!(
            "Wait-Process -Id {pid} -ErrorAction SilentlyContinue; Start-Sleep -Milliseconds 300; \
             Copy-Item -LiteralPath '{}' -Destination '{}' -Force; \
             Remove-Item -LiteralPath '{}' -Force -ErrorAction SilentlyContinue; \
             Start-Process -FilePath '{}'",
            backup_str.replace('\'', "''"),
            dest_str.replace('\'', "''"),
            slot_path.to_string_lossy().replace('\'', "''"),
            dest_str.replace('\'', "''"),
        );
        let mut cmd = Command::new("powershell");
        cmd.creation_flags(CREATE_NO_WINDOW)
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
        let _ = (app, current_exe);
    }
    Ok(prev_ver)
}

#[tauri::command]
fn get_rollback_slot() -> Option<serde_json::Value> {
    let path = secure_updates_dir().join("rollback-slot.json");
    let raw = std::fs::read_to_string(path).ok()?;
    serde_json::from_str(&raw).ok()
}

fn reconcile_rollback_slot_on_startup() {
    let path = secure_updates_dir().join("rollback-slot.json");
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
    if target_ver == APP_VERSION || target_ver == env!("CARGO_PKG_VERSION") {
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
    if (!file_name.starts_with("Qlink_") && !file_name.starts_with("Qlink-Dev_"))
        || !file_name.ends_with(".exe")
        || !file_name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-'))
    {
        return Err("无效的安装包文件名".into());
    }
    let updates_dir = secure_updates_dir();
    let target = updates_dir.join(&file_name);
    let bytes = std::fs::read(&target).map_err(|e| format!("读取安装包失败: {e}"))?;
    if bytes.len() < 100_000 {
        let _ = std::fs::remove_file(&target);
        return Err("下载的安装包不完整，请重试".into());
    }
    // SEC-10: Fail-Closed SHA-256 requirement — never accept empty/missing checksum!
    let exp = expected_sha256
        .as_deref()
        .map(str::trim)
        .filter(|s| s.len() == 64 && s.bytes().all(|b| b.is_ascii_hexdigit()))
        .ok_or_else(|| {
            let _ = std::fs::remove_file(&target);
            "更新清单缺少有效 SHA-256 摘要，已拒绝执行（Fail-Closed）".to_string()
        })?;
    let actual_sha = hex::encode(Sha256::digest(&bytes));
    if !actual_sha.eq_ignore_ascii_case(exp) {
        let _ = std::fs::remove_file(&target);
        return Err("安装包 SHA-256 校验失败，已中止更新".into());
    }
    // SEC-10 / SEC-16 Supply-Chain Gate 1: Compile-time embedded root pubkey ALWAYS takes precedence;
    // runtime env var override is restricted strictly to debug builds!
    let configured_root_pk = option_env!("QLINK_UPDATE_ROOT_PUBKEY")
        .filter(|s| !s.trim().is_empty())
        .map(|s| s.to_string())
        .or_else(|| {
            #[cfg(debug_assertions)]
            {
                std::env::var("QLINK_UPDATE_ROOT_PUBKEY")
                    .ok()
                    .filter(|s| !s.trim().is_empty())
            }
            #[cfg(not(debug_assertions))]
            {
                None
            }
        });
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
    // SEC-10 Supply-Chain Gate 2: Windows Authenticode verification (fail-closed parity with current_exe).
    let require_authenticode = should_require_authenticode();
    if let Err(reason) = verify_windows_authenticode(&target, require_authenticode) {
        let _ = std::fs::remove_file(&target);
        return Err(reason);
    }
    // Record real A/B rollback slot + backup current binary inside ACL-hardened `secure_updates_dir()`.
    if let Ok(exe_path) = std::env::current_exe() {
        let backup_dir = updates_dir.join("backup").join(APP_VERSION);
        let _ = std::fs::create_dir_all(&backup_dir);
        qlink_net::identity::harden_windows_private_path(&backup_dir, true);
        let backup_exe = backup_dir.join("Qlink.exe");
        let backup_sha = if std::fs::copy(&exe_path, &backup_exe).is_ok() {
            qlink_net::identity::harden_windows_private_path(&backup_exe, false);
            std::fs::read(&backup_exe)
                .ok()
                .map(|b| hex::encode(Sha256::digest(&b)))
                .unwrap_or_default()
        } else {
            String::new()
        };
        let rollback_meta = updates_dir.join("rollback-slot.json");
        let _ = std::fs::write(
            &rollback_meta,
            serde_json::json!({
                "previous_exe": exe_path.to_string_lossy(),
                "backup_exe": if !backup_sha.is_empty() { backup_exe.to_string_lossy().to_string() } else { String::new() },
                "backup_sha256": backup_sha,
                "previous_version": APP_VERSION,
                "target_version": manifest_version.as_deref().unwrap_or(""),
                "target_installer": file_name,
                "target_sha256": actual_sha,
            })
            .to_string(),
        );
        qlink_net::identity::harden_windows_private_path(&rollback_meta, false);
    }

    // Stop helper daemons & viewer windows so unified installer can overwrite cleanly without file locks.
    // Signal supervisor stop BEFORE killing host_proc so it never respawns mid-update!
    state.host_manual_stop.store(true, Ordering::Release);
    state.host_generation.fetch_add(1, Ordering::AcqRel);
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
    install_desktop_crash_panic_hook();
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
    let state = AppState {
        identity,
        identity_path,
        local_short_id: Mutex::new(String::new()),
        assist_code: Mutex::new(assist_code),
        host_proc: Arc::new(Mutex::new(None)),
        host_manual_stop: Arc::new(AtomicBool::new(false)),
        host_generation: Arc::new(AtomicU64::new(0)),
        incoming_sessions: Arc::new(Mutex::new(Vec::new())),
        hub_proc: Mutex::new(None),
        viewer_procs: Mutex::new(std::collections::HashMap::new()),
        prevent_sleep: Mutex::new(false),
        close_action: Mutex::new("minimize".to_string()),
        pending_update: Mutex::new(None),
        file_session_cache: Mutex::new(HashMap::new()),
    };

    let app = tauri::Builder::default()
        .manage(state)
        .setup(move |app| {
            reconcile_rollback_slot_on_startup();
            ensure_autostart_uses_silent_flag();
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
            if let Some(win) = app.get_webview_window("main") {
                let os_dark = detect_os_dark_theme();
                apply_window_theme_chrome(&win, os_dark, true);
                if !started_silently {
                    let _ = win.show();
                    let _ = win.set_focus();
                }
            }
            Ok(())
        })
        .on_window_event(|window, event| {
            match event {
                tauri::WindowEvent::ThemeChanged(_) if window.label() == "main" => {
                    let os_dark = detect_os_dark_theme();
                    let _ = window.emit("system-theme-changed", os_dark);
                }
                tauri::WindowEvent::CloseRequested { api, .. } => {
                    if window.label() == "main" {
                        let st = window.state::<AppState>();
                        if lock_unpoisoned(&st.close_action).as_str() == "minimize" {
                            api.prevent_close();
                            let _ = window.hide();
                        }
                    } else if window.label() == "updater" {
                        let st = window.state::<AppState>();
                        *lock_unpoisoned(&st.pending_update) = None;
                        if let Some(main_win) = window.app_handle().get_webview_window("main") {
                            let _ = main_win.show();
                            let _ = main_win.unminimize();
                            let _ = main_win.set_focus();
                        }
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
            set_prevent_sleep,
            set_close_action,
            get_default_download_dir,
            ensure_local_folder,
            open_local_folder,
            list_local_dir,
            pick_local_files,
            get_local_mac_addresses,
            toggle_window_visibility,
            set_window_compact,
            get_system_dark_theme,
            set_window_theme_bg,
            start_local_hub,
            stop_local_hub,
            start_host_daemon,
            stop_host_daemon,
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
            set_stage7_capture,
            clear_stage7_capture,
            get_stage7_capture_status,
            sign_api_request,
            security_devtool_triggered,
            begin_update_download,
            append_update_chunk,
            launch_standalone_updater,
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
            st.host_manual_stop.store(true, Ordering::Release);
            st.host_generation.fetch_add(1, Ordering::AcqRel);
            graceful_stop_host_child(&st.host_proc);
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
}
