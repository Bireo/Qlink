//! Remote one-click Host self-updater triggered by an authorized controller (`HostActionKind::UpdateHost`).
//!
//! Uses the same GitHub Releases transport, source validation, and release
//! authorization as the desktop updater. No mirror, API, or hub fallback.

use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;
use tokio::sync::mpsc;
use qlink_net::update_trust::{self, ReleaseChannel, ReleasePlatform, ReleaseProof, VerifiedUpdate};

static UPDATE_IN_PROGRESS: AtomicBool = AtomicBool::new(false);

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum RemoteUpdateOutcome {
    UpToDate,
    Restarting,
}

struct UpdateInProgressGuard {
    armed_for_restart: bool,
}

impl UpdateInProgressGuard {
    fn new() -> Self {
        Self {
            armed_for_restart: false,
        }
    }

    fn arm_restart(&mut self) {
        self.armed_for_restart = true;
    }
}

impl Drop for UpdateInProgressGuard {
    fn drop(&mut self) {
        if !self.armed_for_restart {
            UPDATE_IN_PROGRESS.store(false, Ordering::Release);
        }
    }
}

#[cfg(windows)]
fn path_is_reparse_point(path: &std::path::Path) -> bool {
    use std::os::windows::fs::MetadataExt;
    const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x0400;
    std::fs::symlink_metadata(path)
        .map(|m| (m.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT) != 0)
        .unwrap_or(false)
}

#[cfg(not(windows))]
fn path_is_reparse_point(_path: &std::path::Path) -> bool {
    false
}

fn has_reparse_point_in_ancestors(path: &std::path::Path) -> bool {
    for anc in path.ancestors() {
        if anc.as_os_str().is_empty() {
            break;
        }
        if path_is_reparse_point(anc) {
            return true;
        }
    }
    false
}

#[cfg(windows)]
fn to_wide_null(s: &str) -> Vec<u16> {
    use std::os::windows::ffi::OsStrExt;
    std::ffi::OsStr::new(s)
        .encode_wide()
        .chain(std::iter::once(0))
        .collect()
}

#[cfg(windows)]
fn current_user_sid_string() -> Result<String, String> {
    use std::ffi::c_void;
    use windows::Win32::Foundation::{CloseHandle, HANDLE};
    use windows::Win32::Security::{GetTokenInformation, TokenUser, TOKEN_QUERY, TOKEN_USER};
    use windows::Win32::System::Threading::{GetCurrentProcess, OpenProcessToken};

    #[link(name = "advapi32")]
    extern "system" {
        fn ConvertSidToStringSidW(sid: *mut c_void, string_sid: *mut *mut u16) -> i32;
    }
    #[link(name = "kernel32")]
    extern "system" {
        fn LocalFree(hmem: *mut c_void) -> *mut c_void;
    }

    unsafe {
        let mut token = HANDLE::default();
        OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token)
            .map_err(|e| format!("无法获取当前进程令牌: {e}"))?;
        let mut needed = 0u32;
        let _ = GetTokenInformation(token, TokenUser, None, 0, &mut needed);
        if needed == 0 {
            let _ = CloseHandle(token);
            return Err("无法查询当前用户 SID 长度".into());
        }
        let mut buf = vec![0u8; needed as usize];
        let ok = GetTokenInformation(
            token,
            TokenUser,
            Some(buf.as_mut_ptr().cast()),
            needed,
            &mut needed,
        );
        let _ = CloseHandle(token);
        ok.map_err(|e| format!("无法读取当前用户 SID: {e}"))?;
        let token_user = &*(buf.as_ptr().cast::<TOKEN_USER>());
        let mut wide_sid: *mut u16 = std::ptr::null_mut();
        if ConvertSidToStringSidW(token_user.User.Sid.0, &mut wide_sid) == 0 || wide_sid.is_null() {
            return Err("无法转换当前用户 SID".into());
        }
        let mut len = 0usize;
        while *wide_sid.add(len) != 0 {
            len += 1;
        }
        let sid_str = String::from_utf16_lossy(std::slice::from_raw_parts(wide_sid, len));
        let _ = LocalFree(wide_sid.cast());
        if sid_str.trim().is_empty() {
            return Err("当前用户 SID 为空".into());
        }
        Ok(sid_str)
    }
}

#[cfg(windows)]
fn harden_user_local_dir_dacl(dir: &std::path::Path) -> Result<(), String> {
    use std::ffi::c_void;
    const SDDL_REVISION_1: u32 = 1;
    const SE_FILE_OBJECT: u32 = 1;
    const DACL_SECURITY_INFORMATION: u32 = 0x0000_0004;
    const UNPROTECTED_DACL_SECURITY_INFORMATION: u32 = 0x2000_0000;
    const PROTECTED_DACL_SECURITY_INFORMATION: u32 = 0x8000_0000;

    #[link(name = "advapi32")]
    extern "system" {
        fn ConvertStringSecurityDescriptorToSecurityDescriptorW(
            sddl: *const u16,
            revision: u32,
            sd: *mut *mut c_void,
            sd_size: *mut u32,
        ) -> i32;
        fn GetSecurityDescriptorDacl(
            sd: *const c_void,
            dacl_present: *mut i32,
            dacl: *mut *mut c_void,
            dacl_defaulted: *mut i32,
        ) -> i32;
        fn SetNamedSecurityInfoW(
            object_name: *mut u16,
            object_type: u32,
            security_info: u32,
            psid_owner: *mut c_void,
            psid_group: *mut c_void,
            pdacl: *mut c_void,
            psacl: *mut c_void,
        ) -> u32;
    }
    #[link(name = "kernel32")]
    extern "system" {
        fn LocalFree(hmem: *mut c_void) -> *mut c_void;
    }

    if !dir.is_dir() || has_reparse_point_in_ancestors(dir) {
        return Err(format!("拒绝在不安全或符号链接更新目录上应用 DACL: {}", dir.display()));
    }
    let user_sid = current_user_sid_string()?;
    let sddl = format!("D:P(A;OICI;FA;;;SY)(A;OICI;FA;;;BA)(A;OICI;FA;;;{user_sid})");
    let sddl_w = to_wide_null(&sddl);
    let mut path_w = to_wide_null(&dir.to_string_lossy());
    unsafe {
        let mut sd: *mut c_void = std::ptr::null_mut();
        if ConvertStringSecurityDescriptorToSecurityDescriptorW(
            sddl_w.as_ptr(),
            SDDL_REVISION_1,
            &mut sd,
            std::ptr::null_mut(),
        ) == 0
            || sd.is_null()
        {
            return Err("构建用户更新目录安全描述符失败".into());
        }
        let mut present = 0i32;
        let mut p_dacl: *mut c_void = std::ptr::null_mut();
        let mut defaulted = 0i32;
        let ok = GetSecurityDescriptorDacl(sd, &mut present, &mut p_dacl, &mut defaulted) != 0
            && present != 0
            && !p_dacl.is_null()
            && SetNamedSecurityInfoW(
                path_w.as_mut_ptr(),
                SE_FILE_OBJECT,
                DACL_SECURITY_INFORMATION | PROTECTED_DACL_SECURITY_INFORMATION,
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                p_dacl,
                std::ptr::null_mut(),
            ) == 0;
        let _ = LocalFree(sd);
        if !ok {
            return Err(format!("设置用户更新目录 DACL 失败: {}", dir.display()));
        }

        let empty_w = to_wide_null("D:");
        let mut empty_sd: *mut c_void = std::ptr::null_mut();
        if ConvertStringSecurityDescriptorToSecurityDescriptorW(
            empty_w.as_ptr(),
            SDDL_REVISION_1,
            &mut empty_sd,
            std::ptr::null_mut(),
        ) != 0
            && !empty_sd.is_null()
        {
            let mut ep = 0i32;
            let mut ed: *mut c_void = std::ptr::null_mut();
            let mut edef = 0i32;
            if GetSecurityDescriptorDacl(empty_sd, &mut ep, &mut ed, &mut edef) != 0
                && ep != 0
                && !ed.is_null()
            {
                let mut stack = vec![dir.to_path_buf()];
                while let Some(curr) = stack.pop() {
                    if let Ok(entries) = std::fs::read_dir(&curr) {
                        for entry in entries.flatten() {
                            let child = entry.path();
                            if path_is_reparse_point(&child) {
                                continue;
                            }
                            let mut child_w = to_wide_null(&child.to_string_lossy());
                            let _ = SetNamedSecurityInfoW(
                                child_w.as_mut_ptr(),
                                SE_FILE_OBJECT,
                                DACL_SECURITY_INFORMATION | UNPROTECTED_DACL_SECURITY_INFORMATION,
                                std::ptr::null_mut(),
                                std::ptr::null_mut(),
                                ed,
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
    Ok(())
}

fn resolve_user_updates_dir_from(
    local_app_data: Option<std::ffi::OsString>,
    project_local_dir: Option<std::path::PathBuf>,
) -> Result<std::path::PathBuf, String> {
    if let Some(dir) = local_app_data
        .filter(|v| !v.is_empty())
        .map(std::path::PathBuf::from)
    {
        return Ok(dir.join("Qlink").join("updates"));
    }
    if let Some(dir) = project_local_dir {
        return Ok(dir.join("updates"));
    }
    Err("无法解析受信任的用户本地更新目录 (LOCALAPPDATA 缺失)".into())
}

#[cfg(windows)]
fn resolve_secure_updates_staging_dir() -> Result<std::path::PathBuf, String> {
    let admin_mode = crate::service_win::is_running_as_system() || is_current_process_elevated();
    let dir = if admin_mode {
        let base = crate::service_win::protected_program_data_dir();
        if has_reparse_point_in_ancestors(&base) {
            return Err("受保护的程序数据目录包含符号链接/重解析点，已拒绝更新".into());
        }
        std::fs::create_dir_all(&base).map_err(|e| format!("创建程序数据目录失败: {e}"))?;
        let _ = crate::service_win::harden_directory_admin_only_write_dacl(&base);
        base.join("updates")
    } else {
        let project_local =
            directories::ProjectDirs::from("io", "qlink", "Qlink").map(|p| p.data_local_dir().to_path_buf());
        resolve_user_updates_dir_from(std::env::var_os("LOCALAPPDATA"), project_local)?
    };
    if has_reparse_point_in_ancestors(&dir) {
        return Err("更新暂存目录或其父路径包含符号链接/重解析点，已拒绝执行".into());
    }
    std::fs::create_dir_all(&dir).map_err(|e| format!("无法创建受保护的更新目录: {e}"))?;
    if path_is_reparse_point(&dir) {
        return Err("更新暂存目录为符号链接/重解析点，已拒绝执行".into());
    }
    if admin_mode {
        crate::service_win::harden_directory_admin_only_write_dacl(&dir)
            .map_err(|e| format!("加固系统更新目录 DACL 失败: {e}"))?;
    } else {
        harden_user_local_dir_dacl(&dir)?;
    }
    Ok(dir)
}

fn write_last_update_result_to(
    path: &std::path::Path,
    ok: bool,
    version: &str,
    detail: &str,
) -> Result<(), String> {
    if has_reparse_point_in_ancestors(path) {
        return Err("更新结果路径包含重解析点，拒绝写入".into());
    }
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).map_err(|e| format!("创建更新结果目录失败: {e}"))?;
        if path_is_reparse_point(parent) {
            return Err("更新结果父目录为重解析点，拒绝写入".into());
        }
    }
    let ts = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    let payload = serde_json::json!({
        "ok": ok,
        "version": version,
        "detail": detail,
        "ts": ts,
    });
    let text = serde_json::to_string(&payload).map_err(|e| format!("序列化更新结果失败: {e}"))?;
    let tmp = path.with_extension("json.tmp");
    if path_is_reparse_point(&tmp) || path_is_reparse_point(path) {
        return Err("更新结果目标文件为重解析点，拒绝写入".into());
    }
    std::fs::write(&tmp, text.as_bytes()).map_err(|e| format!("写入更新结果失败: {e}"))?;
    if std::fs::rename(&tmp, path).is_err() {
        std::fs::write(path, text.as_bytes()).map_err(|e| format!("写入更新结果失败: {e}"))?;
        let _ = std::fs::remove_file(&tmp);
    }
    Ok(())
}

/// Canonical machine-level path storing the transactional result of the last headless self-update:
/// `%ProgramData%\Qlink\last-update-result.json`.
pub fn last_update_result_path() -> std::path::PathBuf {
    let base = std::env::var_os("ProgramData")
        .filter(|v| !v.is_empty())
        .map(std::path::PathBuf::from)
        .unwrap_or_else(|| std::path::PathBuf::from(r"C:\ProgramData"));
    base.join("Qlink").join("last-update-result.json")
}

/// Reads and compacts a `last-update-result.json` file (returns `""` if missing, oversized, or invalid JSON).
pub fn read_last_update_result_from(path: &std::path::Path) -> String {
    let Ok(meta) = std::fs::metadata(path) else {
        return String::new();
    };
    if !meta.is_file() || meta.len() == 0 || meta.len() > 8192 {
        return String::new();
    }
    let Ok(raw) = std::fs::read_to_string(path) else {
        return String::new();
    };
    let Ok(val) = serde_json::from_str::<serde_json::Value>(&raw) else {
        return String::new();
    };
    if !val.is_object() {
        return String::new();
    }
    serde_json::to_string(&val).unwrap_or_default()
}

/// Reads the compact JSON summary from `C:\ProgramData\Qlink\last-update-result.json` (if present).
pub fn read_last_update_result() -> String {
    read_last_update_result_from(&last_update_result_path())
}

/// Builds headless transactional update CLI arguments for the downloaded setup executable.
fn build_headless_update_args(
    install_dir: Option<&std::path::Path>,
    expected_version: &str,
    expected_sha256: Option<&str>,
) -> Vec<String> {
    let mut args = vec![
        "--headless-update".to_string(),
        "--relaunch".to_string(),
    ];
    if let Some(dir) = install_dir {
        args.push("--install-dir".to_string());
        args.push(dir.to_string_lossy().to_string());
    }
    if !expected_version.trim().is_empty() {
        args.push("--expected-version".to_string());
        args.push(expected_version.trim().to_string());
    }
    if let Some(sha) = expected_sha256.map(str::trim).filter(|s| s.len() == 64) {
        args.push("--sha256".to_string());
        args.push(sha.to_string());
    }
    args
}

#[cfg(windows)]
fn is_current_process_elevated() -> bool {
    use windows::Win32::Foundation::{CloseHandle, HANDLE};
    use windows::Win32::Security::{
        GetTokenInformation, TokenElevation, TOKEN_ELEVATION, TOKEN_QUERY,
    };
    use windows::Win32::System::Threading::{GetCurrentProcess, OpenProcessToken};
    unsafe {
        let mut token = HANDLE::default();
        if OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token).is_err() {
            return false;
        }
        let mut elev = TOKEN_ELEVATION::default();
        let mut ret_len = 0u32;
        let ok = GetTokenInformation(
            token,
            TokenElevation,
            Some(&mut elev as *mut _ as *mut _),
            std::mem::size_of::<TOKEN_ELEVATION>() as u32,
            &mut ret_len,
        )
        .is_ok();
        let _ = CloseHandle(token);
        ok && elev.TokenIsElevated != 0
    }
}

/// Verifies that the current Host process has permission to update `install_dir` without hitting
/// a headless UAC dead-end (either `LOCAL SYSTEM`, elevated Admin, or user-writable portable dir).
#[cfg(windows)]
fn check_update_write_permission(install_dir: Option<&std::path::Path>) -> Result<(), String> {
    if crate::service_win::is_running_as_system() || is_current_process_elevated() {
        return Ok(());
    }
    let Some(dir) = install_dir else {
        return Err(
            "当前被控端未以系统服务(LOCAL SYSTEM)或管理员权限运行，无法静默更新；请先在被控端设置页安装并启用系统服务".into(),
        );
    };
    let probe = dir.join(format!(".qlink-update-probe-{}", std::process::id()));
    match std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&probe)
    {
        Ok(f) => {
            drop(f);
            let _ = std::fs::remove_file(&probe);
            Ok(())
        }
        Err(_) => Err(format!(
            "当前被控端未以系统服务(LOCAL SYSTEM)或管理员权限运行，无权写入安装目录 ({})；请先在被控端设置页安装并启用系统服务后再远端更新",
            dir.display()
        )),
    }
}

/// Reads the real Qlink desktop app version embedded from `apps/desktop/package.json`
/// so Host update comparisons never use the workspace crate placeholder `0.1.0`.
pub fn current_app_version() -> &'static str {
    // Only build metadata may identify an installed version. Runtime
    // environment changes cannot override the comparison or downgrade checks.
    static VER: std::sync::OnceLock<String> = std::sync::OnceLock::new();
    VER.get_or_init(|| {
        let pkg_json = include_str!("../../../apps/desktop/package.json");
        let pkg = serde_json::from_str::<serde_json::Value>(pkg_json).ok();
        option_env!("QLINK_APP_VERSION")
            .filter(|v| !v.trim().is_empty())
            .or_else(|| pkg.as_ref()?.get("version")?.as_str())
            .unwrap_or_default()
            .trim()
            .trim_start_matches(['v', 'V'])
            .to_owned()
    })
    .as_str()
}

fn send_phase(tx: &mpsc::UnboundedSender<String>, phase: &str, pct: u32, detail: &str) {
    let clean_detail = detail.replace(['\r', '\n'], " ");
    let _ = tx.send(format!("host_update:{phase}:{pct}:{clean_detail}"));
}

#[derive(Debug)]
struct WindowsUpdateAsset {
    version: String,
    manifest_version: String,
    min_version: String,
    signature_hex: String,
    file_name: String,
    url: String,
    sha256: Option<String>,
    size: u64,
}

// The security comparison uses the embedded release version rather than an
// arbitrary runtime override or the UI's requested version.
fn trusted_current_release() -> String {
    let raw = current_app_version().to_owned();
    if cfg!(feature = "dev-telemetry") && !raw.contains("-dev") { format!("{raw}-dev") } else { raw }
}

fn release_proof<'a>(asset: &'a WindowsUpdateAsset, current: &'a str) -> ReleaseProof<'a> {
    ReleaseProof { platform: ReleasePlatform::Windows,
        channel: if cfg!(feature = "dev-telemetry") { ReleaseChannel::Dev } else { ReleaseChannel::Prod },
        current_version: current, manifest_version: &asset.manifest_version, min_version: &asset.min_version,
        file_name: &asset.file_name, source_url: &asset.url, sha256: asset.sha256.as_deref().unwrap_or(""),
        size: asset.size, signature_hex: &asset.signature_hex, release_root_hex: update_trust::embedded_release_root() }
}

fn parse_manifest(json_bytes: &[u8]) -> Result<WindowsUpdateAsset, String> {
    let root: serde_json::Value =
        serde_json::from_slice(json_bytes).map_err(|e| format!("更新清单解析失败: {e}"))?;
    let manifest_version = root.get("version").and_then(|v| v.as_str()).unwrap_or("").trim().to_owned();
    let version = root
        .get("version")
        .and_then(|v| v.as_str())
        .map(|s| s.trim().trim_start_matches(['v', 'V']).to_string())
        .filter(|s| !s.is_empty())
        .ok_or_else(|| "更新清单缺少版本号".to_string())?;

    let win = root
        .get("platforms")
        .and_then(|p| p.get("windows").or_else(|| p.get("windows-x86_64")))
        .or_else(|| root.get("windows"));

    let min_version = root.get("min_version").and_then(|v| v.as_str()).unwrap_or("").trim().to_owned();
    let signature_hex = win.and_then(|v| v.get("ed25519_sig")).and_then(|v| v.as_str())
        .or_else(|| root.get("ed25519_sig").and_then(|v| v.as_str())).unwrap_or("").trim().to_owned();
    let obj = win.ok_or(update_trust::MANUAL_UPDATE)?;
    let url = obj.get("url").and_then(|v| v.as_str()).unwrap_or("").to_owned();
    let file_name = obj.get("fileName")
        .or_else(|| obj.get("file_name"))
        .or_else(|| obj.get("filename"))
        .and_then(|v| v.as_str())
        .or_else(|| url.rsplit('/').next())
        .unwrap_or("")
        .to_owned();
    if !update_trust::official_windows_asset(&manifest_version, &file_name, &url) {
        return Err(update_trust::MANUAL_UPDATE.into());
    }
    let sha256 = obj.get("sha256").and_then(|v| v.as_str()).map(str::to_owned);
    let size = obj.get("size").and_then(|v| v.as_u64()).unwrap_or(0);
    Ok(WindowsUpdateAsset {
        version,
        manifest_version,
        min_version,
        signature_hex,
        file_name,
        url,
        sha256,
        size,
    })
}

/// Starts a background remote host update if one is not already running.
/// Emits structured `host_update:<phase>:<pct>:<detail>` messages to `status_tx`.
pub fn spawn_remote_update(status_tx: mpsc::UnboundedSender<String>, force: bool) {
    if UPDATE_IN_PROGRESS
        .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
        .is_err()
    {
        send_phase(&status_tx, "downloading", 10, "被控端正在更新中");
        return;
    }

    tokio::task::spawn_blocking(move || {
        let mut guard = UpdateInProgressGuard::new();
        let mut target_version = String::new();
        match run_remote_update_sync(&status_tx, force, &mut target_version) {
            Ok(RemoteUpdateOutcome::Restarting) => {
                guard.arm_restart();
            }
            Ok(RemoteUpdateOutcome::UpToDate) => {}
            Err(err) => {
                tracing::warn!(error = %err, version = %target_version, "Remote host update failed");
                send_phase(&status_tx, "error", 0, &err);
                let ver_label = if target_version.is_empty() {
                    current_app_version()
                } else {
                    target_version.as_str()
                };
                let _ = write_last_update_result_to(
                    &last_update_result_path(),
                    false,
                    ver_label,
                    &err,
                );
            }
        }
    });
}

#[cfg(windows)]
fn fetch_manifest(current: &str) -> Result<WindowsUpdateAsset, String> {
    if update_trust::embedded_release_root().is_none() {
        return Err(update_trust::MANUAL_UPDATE.to_owned());
    }
    let body = qlink_net::update_http::fetch_manifest()?;
    let asset = parse_manifest(body.as_bytes())?;
    update_trust::verify_release_metadata(release_proof(&asset, current))?;
    Ok(asset)
}

#[cfg(windows)]
fn updater_spawn_flag_attempts() -> [u32; 3] {
    const DETACHED_PROCESS: u32 = 0x0000_0008;
    const CREATE_NEW_PROCESS_GROUP: u32 = 0x0000_0200;
    const CREATE_BREAKAWAY_FROM_JOB: u32 = 0x0100_0000;
    [
        DETACHED_PROCESS | CREATE_NEW_PROCESS_GROUP | CREATE_BREAKAWAY_FROM_JOB,
        DETACHED_PROCESS | CREATE_NEW_PROCESS_GROUP,
        CREATE_NEW_PROCESS_GROUP,
    ]
}

#[cfg(windows)]
fn spawn_detached_updater(
    target: &std::path::Path,
    launch_args: &[String],
) -> std::io::Result<std::process::Child> {
    use std::os::windows::process::CommandExt;
    use std::process::{Command, Stdio};

    const ERROR_ELEVATION_REQUIRED: i32 = 740;

    let mut last_err = None;
    for flags in updater_spawn_flag_attempts() {
        let mut cmd = Command::new(target);
        cmd.args(launch_args)
            .creation_flags(flags)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        match cmd.spawn() {
            Ok(child) => return Ok(child),
            Err(e) => {
                if e.raw_os_error() == Some(ERROR_ELEVATION_REQUIRED) {
                    return Err(e);
                }
                tracing::debug!(
                    flags = format_args!("0x{flags:08x}"),
                    error = %e,
                    "Detached updater spawn attempt failed; trying fallback creation flags"
                );
                last_err = Some(e);
            }
        }
    }
    Err(last_err.unwrap_or_else(|| std::io::Error::other("spawn detached updater failed")))
}

#[cfg(windows)]
fn hold_verified_installer(path: &std::path::Path, proof: &VerifiedUpdate) -> Result<std::fs::File, String> {
    use std::io::Read;
    use std::os::windows::fs::OpenOptionsExt;
    use sha2::{Digest, Sha256};
    let mut file = std::fs::OpenOptions::new().read(true).share_mode(1).open(path)
        .map_err(|_| update_trust::MANUAL_UPDATE.to_string())?;
    let size = file.metadata().map_err(|_| update_trust::MANUAL_UPDATE.to_string())?.len();
    if size != proof.size { return Err(update_trust::MANUAL_UPDATE.to_string()); }
    let mut hash = Sha256::new();
    let mut buf = [0u8; 64 * 1024];
    loop {
        let count = file.read(&mut buf).map_err(|_| update_trust::MANUAL_UPDATE.to_string())?;
        if count == 0 { break; }
        hash.update(&buf[..count]);
    }
    update_trust::check_release_bytes(proof, size, &hex::encode(hash.finalize()))?;
    Ok(file)
}

#[cfg(windows)]
fn verify_detached_child_alive(child: &mut std::process::Child) -> Result<(), String> {
    match child.try_wait() {
        Ok(Some(status)) if !status.success() => Err(format!(
            "更新安装程序启动后立即异常退出 (exit={:?})",
            status.code()
        )),
        Ok(_) => Ok(()),
        Err(e) => {
            tracing::warn!(error = %e, "Failed to poll updater child status after spawn");
            Ok(())
        }
    }
}

#[cfg(windows)]
fn run_remote_update_sync(
    status_tx: &mpsc::UnboundedSender<String>,
    force: bool,
    target_version: &mut String,
) -> Result<RemoteUpdateOutcome, String> {
    let trusted_current = trusted_current_release();
    let cur_ver = trusted_current.as_str();
    send_phase(status_tx, "checking", 2, cur_ver);
    let asset = fetch_manifest(cur_ver)?;
    *target_version = asset.version.clone();
    tracing::info!(
        current = cur_ver,
        remote = %asset.version,
        file = %asset.file_name,
        force,
        "Remote host update manifest fetched"
    );

    // Force is not a release authorization or a downgrade/reinstall bypass.
    if !update_trust::release_is_strictly_newer(cur_ver, &asset.version) {
        send_phase(status_tx, "up_to_date", 100, cur_ver);
        return Ok(RemoteUpdateOutcome::UpToDate);
    }
    let proof = update_trust::authorize_release(release_proof(&asset, cur_ver))?;
    // Do not touch the installation directory until proof has been accepted.
    let install_dir = resolve_qlink_install_dir();
    check_update_write_permission(install_dir.as_deref())?;

    let updates_dir = resolve_secure_updates_staging_dir()?;
    if let Ok(entries) = std::fs::read_dir(&updates_dir) {
        for entry in entries.flatten() {
            let p = entry.path();
            if p.extension().is_some_and(|ext| ext == "part") && !path_is_reparse_point(&p) {
                let _ = std::fs::remove_file(&p);
            }
        }
    }
    let target = updates_dir.join(&asset.file_name);
    if path_is_reparse_point(&target) {
        return Err(update_trust::MANUAL_UPDATE.into());
    }

    send_phase(status_tx, "downloading", 5, &asset.version);
    qlink_net::update_http::download_installer(
        &proof, &target, &AtomicBool::new(false), |received, _| {
            let pct = 5 + (received * 85 / proof.size) as u32;
            send_phase(status_tx, "downloading", pct, &asset.version);
        },
    )?;

    send_phase(status_tx, "verifying", 92, &asset.version);
    let _installer_guard = hold_verified_installer(&target, &proof)?;
    update_trust::verify_signed_windows_image(&target)?;

    send_phase(status_tx, "installing", 96, &asset.version);
    // `qlink-host-win.exe` is typically located in `<install_dir>\bin\qlink-host-win.exe`.
    // Resolve the actual directory containing `Qlink.exe` so we never install into `...\bin\`.
    let launch_args = build_headless_update_args(
        install_dir.as_deref(),
        &asset.version,
        Some(proof.sha256.as_str()),
    );

    // Spawn the headless transactional updater FIRST, detached from qlink-host-win's process
    // tree/job so stopping the host service never kills the updater, and verify it stays alive
    // (or exits 0) BEFORE emitting `host_update:restarting:98` or allowing Host exit.
    let mut spawned_child = match spawn_detached_updater(&target, &launch_args) {
        Ok(mut child) => {
            std::thread::sleep(Duration::from_millis(300));
            verify_detached_child_alive(&mut child)?;
            Some(child)
        }
        Err(e) => {
            if e.raw_os_error() == Some(740) && !crate::service_win::is_running_as_system() {
                shell_execute_runas(&target, &launch_args)?;
                None
            } else {
                return Err(format!("启动更新安装程序失败: {e}"));
            }
        }
    };

    send_phase(status_tx, "restarting", 98, &asset.version);
    // Give QUIC control stream a moment to flush `restarting` before setup stops Qlink processes.
    std::thread::sleep(Duration::from_millis(350));
    if let Some(ref mut child) = spawned_child {
        verify_detached_child_alive(child)?;
    }

    if !crate::service_win::is_running_as_system() {
        // Non-service elevated/portable host is not stopped by `sc stop QlinkHostService`;
        // verify one more time after 800ms that the detached updater did not fail before exiting.
        let tx_clone = status_tx.clone();
        let ver_clone = asset.version.clone();
        std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(800));
            if let Some(ref mut child) = spawned_child {
                if let Err(err) = verify_detached_child_alive(child) {
                    tracing::warn!(error = %err, version = %ver_clone, "Detached updater failed before host exit; keeping host alive");
                    send_phase(&tx_clone, "error", 0, &err);
                    let _ = write_last_update_result_to(
                        &last_update_result_path(),
                        false,
                        &ver_clone,
                        &err,
                    );
                    UPDATE_IN_PROGRESS.store(false, Ordering::Release);
                    return;
                }
            }
            std::process::exit(0);
        });
    }
    Ok(RemoteUpdateOutcome::Restarting)
}

#[cfg(windows)]
fn resolve_qlink_install_dir() -> Option<std::path::PathBuf> {
    let exe = std::env::current_exe().ok()?;
    let parent = exe.parent()?;
    if parent.join("Qlink.exe").exists() {
        return Some(parent.to_path_buf());
    }
    if let Some(grand) = parent.parent() {
        if grand.join("Qlink.exe").exists()
            || parent
                .file_name()
                .is_some_and(|n| n.to_string_lossy().eq_ignore_ascii_case("bin"))
        {
            return Some(grand.to_path_buf());
        }
    }
    None
}

#[cfg(not(windows))]
fn run_remote_update_sync(
    _status_tx: &mpsc::UnboundedSender<String>,
    _force: bool,
    _target_version: &mut String,
) -> Result<RemoteUpdateOutcome, String> {
    Err("当前平台暂不支持远端一键更新".into())
}

#[cfg(windows)]
fn shell_execute_runas(exe: &std::path::Path, args: &[String]) -> Result<(), String> {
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
    let verb_w: Vec<u16> = OsStr::new("runas").encode_wide().chain(Some(0)).collect();
    let file_w: Vec<u16> = exe.as_os_str().encode_wide().chain(Some(0)).collect();
    let params = args
        .iter()
        .map(|a| quote_arg(a))
        .collect::<Vec<_>>()
        .join(" ");
    let params_w: Vec<u16> = OsStr::new(&params).encode_wide().chain(Some(0)).collect();
    let rc = unsafe {
        ShellExecuteW(
            std::ptr::null_mut(),
            verb_w.as_ptr(),
            file_w.as_ptr(),
            params_w.as_ptr(),
            std::ptr::null(),
            1,
        )
    };
    if rc <= 32 {
        return Err(format!("需要管理员权限启动更新程序 (code {rc})"));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn signed_update_manifest_host_gate_preserves_valid_and_rejects_missing_proof() {
        // Public half/signature of an offline synthetic fixture, not production trust.
        let root = "62a611b472d89b0e5fc93c069b9f700b4c552d55bc0e87b56008ef17b6b2bebe";
        let sig = "a10741123780d5b85ab0a69de9db8c84f5b4666714f3580ac95da6f120eaab9b40f39fd7b4bb4e2440ace75667ad94e6de7b820d08bda5fbe2f7b07c2c114d01";
        let mut doc = serde_json::json!({"version":"2.4.0","min_version":"2.0.0","platforms":{"windows":{
            "fileName":"Qlink_2.4.0_x64-setup.exe","url":"https://github.com/Bireo/Qlink/releases/download/v2.4.0/Qlink_2.4.0_x64-setup.exe",
            "sha256":"a".repeat(64),"size":123456,"ed25519_sig":sig}}});
        let asset = parse_manifest(&serde_json::to_vec(&doc).unwrap()).unwrap();
        let mut authorized = release_proof(&asset, "2.3.2");
        authorized.channel = ReleaseChannel::Prod;
        authorized.release_root_hex = Some(root);
        let verified = update_trust::authorize_release(authorized).unwrap();
        assert_eq!(verified.size,123456);
        let mut blocked = release_proof(&asset, "2.4.0");
        blocked.channel = ReleaseChannel::Prod;
        blocked.release_root_hex = Some(root);
        assert!(update_trust::authorize_release(blocked).is_err());
        doc["platforms"]["windows"].as_object_mut().unwrap().remove("sha256");
        let legacy = parse_manifest(&serde_json::to_vec(&doc).unwrap()).unwrap();
        let mut blocked = release_proof(&legacy, "2.3.2");
        blocked.channel = ReleaseChannel::Prod;
        blocked.release_root_hex = Some(root);
        assert!(update_trust::authorize_release(blocked).is_err());
    }

    #[test]
    fn semver_comparison_works() {
        use qlink_net::update_trust::release_is_strictly_newer as newer;
        assert!(newer("2.2.3", "2.2.4"));
        assert!(newer("2.2.3", "v2.3.0"));
        assert!(newer("2.2.3-dev1", "2.2.3-dev2"));
        assert!(!newer("2.2.3-dev1", "2.2.3"));
        assert!(!newer("2.2.3", "2.2.3"));
        assert!(!newer("2.2.4", "2.2.3"));
        assert!(!newer("2.2.3", "2.2.4-dev2"));
        assert!(!newer("2.2.3", "2.3.0.1"));
    }

    #[test]
    fn manifest_enforces_github_url_and_safe_filename() {
        let ok_json = br#"{
            "version": "2.2.4",
            "platforms": {
                "windows": {
                    "fileName": "Qlink_2.2.4_x64-setup.exe",
                    "url": "https://github.com/Bireo/Qlink/releases/download/v2.2.4/Qlink_2.2.4_x64-setup.exe",
                    "sha256": "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
                    "size": 12345678
                }
            }
        }"#;
        let parsed = parse_manifest(ok_json).expect("valid manifest");
        assert_eq!(parsed.version, "2.2.4");
        assert_eq!(parsed.file_name, "Qlink_2.2.4_x64-setup.exe");

        let bad_json = br#"{
            "version": "2.2.4",
            "platforms": {
                "windows": {
                    "fileName": "Qlink_2.2.4_x64-setup.exe",
                    "url": "https://8.156.41.13/downloads/Qlink_2.2.4_x64-setup.exe"
                }
            }
        }"#;
        assert!(parse_manifest(bad_json).is_err());

        let traversal = br#"{
            "version": "2.2.4",
            "platforms": {
                "windows": {
                    "fileName": "..\\evil.exe",
                    "url": "https://github.com/Bireo/Qlink/releases/download/v2.2.4/evil.exe"
                }
            }
        }"#;
        assert!(parse_manifest(traversal).is_err());
    }

    #[test]
    fn embedded_version_matches_package_json() {
        let v = current_app_version();
        let pkg: serde_json::Value = serde_json::from_str(include_str!(
            "../../../apps/desktop/package.json"
        )).unwrap();
        let expected = option_env!("QLINK_APP_VERSION")
            .filter(|v| !v.trim().is_empty())
            .unwrap_or_else(|| pkg["version"].as_str().unwrap());
        assert_eq!(v, expected.trim().trim_start_matches(['v', 'V']));
        assert!(!v.is_empty());
        assert_ne!(v, "0.1.0");
    }

    #[test]
    fn manifest_requires_explicit_asset_and_source() {
        for json in [
            r#"{"version":"2.3.0"}"#,
            r#"{"version":"2.3.0","windows":{"fileName":"Qlink_2.3.0_x64-setup.exe"}}"#,
            r#"{"tag_name":"v2.3.0","assets":[]}"#,
        ] {
            assert!(parse_manifest(json.as_bytes()).is_err());
        }
    }

    #[test]
    fn official_latest_and_tagged_urls_bind_to_the_same_file() {
        let file = "Qlink_2.3.0_x64-setup.exe";
        for path in ["latest/download", "download/v2.3.0"] {
            let url = format!("https://github.com/Bireo/Qlink/releases/{path}/{file}");
            let doc = serde_json::json!({"version": "v2.3.0", "windows": {"url": url}});
            let parsed = parse_manifest(doc.to_string().as_bytes()).unwrap();
            assert_eq!(parsed.file_name, file);
            assert_eq!(parsed.url, url);
        }
    }

    #[test]
    fn manifest_rejects_mirror_and_non_canonical_urls() {
        let mirror_manifest = br#"{
            "version": "2.3.0",
            "platforms": {
                "windows": {
                    "fileName": "Qlink_2.3.0_x64-setup.exe",
                    "url": "https://edgeone.gh-proxy.org/https://github.com/Bireo/Qlink/releases/download/v2.3.0/Qlink_2.3.0_x64-setup.exe"
                }
            }
        }"#;
        assert!(parse_manifest(mirror_manifest).is_err());

        let non_repo_cdn = br#"{
            "version": "2.3.0",
            "platforms": {
                "windows": {
                    "fileName": "Qlink_2.3.0_x64-setup.exe",
                    "url": "https://objects.githubusercontent.com/attacker/Qlink_2.3.0_x64-setup.exe"
                }
            }
        }"#;
        assert!(parse_manifest(non_repo_cdn).is_err());

        let html_error_page = b"<!DOCTYPE html><html><body>502 Bad Gateway</body></html>";
        assert!(parse_manifest(html_error_page).is_err());
    }

    #[test]
    fn wrong_artifact_version_or_channel_rejected_before_downloading() {
        let file = "Qlink_2.3.0_x64-setup.exe";
        for tag in ["v2.3.1", "v2.3.0-dev1", "latest"] {
            let url = format!("https://github.com/Bireo/Qlink/releases/download/{tag}/{file}");
            assert!(!update_trust::official_windows_asset("2.3.0", file, &url));
        }
    }

    #[test]
    fn dev_installer_requires_exact_dev_release_tag() {
        let file = "Qlink-Dev_2.3.0-dev2_x64-setup.exe";
        let url = format!("https://github.com/Bireo/Qlink/releases/download/v2.3.0-dev2/{file}");
        assert!(update_trust::official_windows_asset("2.3.0-dev2", file, &url));
        assert!(!update_trust::official_windows_asset("2.3.0-dev2", file,
            &format!("https://github.com/Bireo/Qlink/releases/latest/download/{file}")));
    }

    #[test]
    fn manifest_aliases_are_bound_to_the_windows_artifact() {
        let url = "https://github.com/Bireo/Qlink/releases/latest/download/Qlink_2.3.0_x64-setup.exe";
        let mut doc = serde_json::json!({"version": "2.3.0",
            "platforms": {"windows-x86_64": {"file_name": "Qlink_2.3.0_x64-setup.exe", "url": url}}});
        assert!(parse_manifest(doc.to_string().as_bytes()).is_ok());
        doc["platforms"]["windows-x86_64"]["file_name"] = serde_json::json!("Qlink_2.3.1_x64-setup.exe");
        assert!(parse_manifest(doc.to_string().as_bytes()).is_err());
    }

    #[test]
    fn c2_last_update_result_read_compacts_valid_json_and_ignores_invalid() {
        let dir = std::env::temp_dir().join(format!("qlink-upd-res-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();

        let missing = dir.join("missing.json");
        assert_eq!(read_last_update_result_from(&missing), "");

        let valid = dir.join("last-update-result.json");
        std::fs::write(&valid, "{\n  \"ok\": true,\n  \"version\": \"2.3.2\",\n  \"ts\": 1735523952\n}").unwrap();
        let compact = read_last_update_result_from(&valid);
        assert!(compact.contains("\"ok\":true"));
        assert!(compact.contains("\"version\":\"2.3.2\""));
        assert!(!compact.contains('\n'));

        let bad = dir.join("bad.json");
        std::fs::write(&bad, "not-json").unwrap();
        assert_eq!(read_last_update_result_from(&bad), "");

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn c2_build_headless_update_args_includes_required_flags() {
        let sha = "a".repeat(64);
        let dir = std::path::PathBuf::from(r"C:\Program Files\Qlink");
        let args = build_headless_update_args(Some(&dir), "2.3.2", Some(&sha));
        assert!(args.contains(&"--headless-update".to_string()));
        assert!(args.contains(&"--relaunch".to_string()));
        assert!(args.windows(2).any(|w| w == ["--install-dir", r"C:\Program Files\Qlink"]));
        assert!(args.windows(2).any(|w| w == ["--expected-version", "2.3.2"]));
        assert!(args.windows(2).any(|w| w == ["--sha256", sha.as_str()]));
    }

    #[cfg(windows)]
    #[test]
    fn detached_updater_spawn_flags_order_and_exclusivity() {
        const DETACHED_PROCESS: u32 = 0x0000_0008;
        const CREATE_NEW_PROCESS_GROUP: u32 = 0x0000_0200;
        const CREATE_BREAKAWAY_FROM_JOB: u32 = 0x0100_0000;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;

        let attempts = updater_spawn_flag_attempts();
        assert_eq!(
            attempts[0],
            DETACHED_PROCESS | CREATE_NEW_PROCESS_GROUP | CREATE_BREAKAWAY_FROM_JOB
        );
        assert_eq!(attempts[1], DETACHED_PROCESS | CREATE_NEW_PROCESS_GROUP);
        assert_eq!(attempts[2], CREATE_NEW_PROCESS_GROUP);
        // DETACHED_PROCESS must never be combined with CREATE_NO_WINDOW on Win32.
        for f in attempts {
            assert_eq!(f & CREATE_NO_WINDOW, 0);
        }
    }

    #[test]
    fn user_updates_staging_dir_fails_closed_without_localappdata_and_never_uses_temp() {
        let missing = resolve_user_updates_dir_from(None, None);
        assert!(missing.is_err());

        let local_root = std::path::PathBuf::from(r"C:\Users\Alice\AppData\Local");
        let resolved =
            resolve_user_updates_dir_from(Some(local_root.as_os_str().to_os_string()), None)
                .unwrap();
        assert_eq!(resolved, local_root.join("Qlink").join("updates"));
        assert!(!resolved.starts_with(std::env::temp_dir()));
    }

    #[test]
    fn update_in_progress_guard_clears_flag_unless_armed_for_restart() {
        UPDATE_IN_PROGRESS.store(true, Ordering::Release);
        {
            let _guard = UpdateInProgressGuard::new();
        }
        assert!(!UPDATE_IN_PROGRESS.load(Ordering::Acquire));

        UPDATE_IN_PROGRESS.store(true, Ordering::Release);
        {
            let mut guard = UpdateInProgressGuard::new();
            guard.arm_restart();
        }
        assert!(UPDATE_IN_PROGRESS.load(Ordering::Acquire));
        UPDATE_IN_PROGRESS.store(false, Ordering::Release);
    }

    #[test]
    fn write_last_update_result_overwrites_stale_success_with_failure() {
        let dir = std::env::temp_dir().join(format!("qlink-upd-write-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let path = dir.join("last-update-result.json");

        write_last_update_result_to(&path, true, "2.3.0", "ok").unwrap();
        assert!(read_last_update_result_from(&path).contains("\"ok\":true"));

        write_last_update_result_to(&path, false, "2.3.2", "下载超时").unwrap();
        let compact = read_last_update_result_from(&path);
        assert!(compact.contains("\"ok\":false"));
        assert!(compact.contains("\"version\":\"2.3.2\""));
        assert!(compact.contains("下载超时"));

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[cfg(windows)]
    #[test]
    fn failing_detached_updater_child_is_rejected_and_harden_dacl_works() {
        let mut child = std::process::Command::new("cmd.exe")
            .args(["/C", "exit /B 1"])
            .spawn()
            .unwrap();
        let _ = child.wait();
        let err = verify_detached_child_alive(&mut child).unwrap_err();
        assert!(err.contains("异常退出"));

        let dir = std::env::temp_dir().join(format!("qlink-dacl-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        harden_user_local_dir_dacl(&dir).unwrap();
        let _ = std::fs::remove_dir_all(&dir);
    }
}
