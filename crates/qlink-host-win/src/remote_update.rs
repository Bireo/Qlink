//! Remote one-click Host self-updater triggered by an authorized controller (`HostActionKind::UpdateHost`).
//!
//! Hard Rule 1 compliance: ALWAYS fetches manifest and Windows installer directly from
//! GitHub Releases (`https://github.com/Bireo/Qlink/releases/latest/download/...`).
//! Never downloads installers from Aliyun or any third-party mirror.

use std::sync::atomic::{AtomicBool, Ordering};
use tokio::sync::mpsc;

pub const UPDATE_MANIFEST_URL: &str =
    "https://github.com/Bireo/Qlink/releases/latest/download/update-manifest.json";
const RELEASES_BASE_URL: &str = "https://github.com/Bireo/Qlink/releases/latest/download/";

static UPDATE_IN_PROGRESS: AtomicBool = AtomicBool::new(false);

/// Reads the real Qlink desktop app version embedded from `apps/desktop/package.json`
/// so Host update comparisons never use the workspace crate placeholder `0.1.0`.
pub fn current_app_version() -> &'static str {
    static VER: std::sync::OnceLock<String> = std::sync::OnceLock::new();
    VER.get_or_init(|| {
        if let Ok(env_v) = std::env::var("QLINK_APP_VERSION") {
            let trimmed = env_v.trim().trim_start_matches(['v', 'V']);
            if !trimmed.is_empty() {
                return trimmed.to_string();
            }
        }
        let pkg_json = include_str!("../../../apps/desktop/package.json");
        if let Ok(v) = serde_json::from_str::<serde_json::Value>(pkg_json) {
            if let Some(s) = v.get("version").and_then(|x| x.as_str()) {
                let trimmed = s.trim().trim_start_matches(['v', 'V']);
                if !trimmed.is_empty() {
                    return trimmed.to_string();
                }
            }
        }
        "2.2.8".to_string()
    })
    .as_str()
}

/// Parses `"2.2.4"` / `"v2.2.4-dev1"` into `(major, minor, patch, is_prerelease)`.
fn parse_semver(raw: &str) -> Option<(u64, u64, u64, bool)> {
    let trimmed = raw.trim().trim_start_matches(['v', 'V']);
    let (core, pre) = match trimmed.split_once('-') {
        Some((c, p)) => (c, !p.is_empty()),
        None => (trimmed, false),
    };
    let mut parts = core.split('.');
    let major = parts.next()?.parse::<u64>().ok()?;
    let minor = parts.next().unwrap_or("0").parse::<u64>().ok()?;
    let patch = parts.next().unwrap_or("0").parse::<u64>().ok()?;
    Some((major, minor, patch, pre))
}

/// Returns `true` when `remote` is strictly newer than `current`.
pub fn is_newer_version(current: &str, remote: &str) -> bool {
    match (parse_semver(current), parse_semver(remote)) {
        (Some((cm, cn, cp, cpre)), Some((rm, rn, rp, rpre))) => {
            if (rm, rn, rp) != (cm, cn, cp) {
                (rm, rn, rp) > (cm, cn, cp)
            } else {
                // Release beats pre-release of the same triple.
                cpre && !rpre
            }
        }
        _ => false,
    }
}

fn is_safe_installer_name(name: &str) -> bool {
    let trimmed = name.trim();
    if trimmed.is_empty() || trimmed.len() > 128 {
        return false;
    }
    if trimmed.contains('/') || trimmed.contains('\\') || trimmed.contains("..") {
        return false;
    }
    trimmed.ends_with(".exe")
        && trimmed
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
}

fn is_allowed_github_url(url: &str) -> bool {
    url.starts_with("https://github.com/Bireo/Qlink/")
        || url.starts_with("https://objects.githubusercontent.com/")
        || url.starts_with("https://release-assets.githubusercontent.com/")
}

fn send_phase(tx: &mpsc::UnboundedSender<String>, phase: &str, pct: u32, detail: &str) {
    let clean_detail = detail.replace(['\r', '\n'], " ");
    let _ = tx.send(format!("host_update:{phase}:{pct}:{clean_detail}"));
}

#[derive(Debug)]
struct WindowsUpdateAsset {
    version: String,
    file_name: String,
    url: String,
    sha256: Option<String>,
    size: u64,
}

fn parse_manifest(json_bytes: &[u8]) -> Result<WindowsUpdateAsset, String> {
    let root: serde_json::Value =
        serde_json::from_slice(json_bytes).map_err(|e| format!("更新清单解析失败: {e}"))?;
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

    let (file_name, url, sha256, size) = if let Some(obj) = win {
        let f = obj
            .get("fileName")
            .or_else(|| obj.get("file_name"))
            .or_else(|| obj.get("filename"))
            .and_then(|v| v.as_str())
            .map(str::trim)
            .unwrap_or("");
        let u = obj
            .get("url")
            .and_then(|v| v.as_str())
            .map(str::trim)
            .unwrap_or("");
        let sha = obj
            .get("sha256")
            .and_then(|v| v.as_str())
            .map(|s| s.trim().to_string())
            .filter(|s| s.len() == 64);
        let sz = obj.get("size").and_then(|v| v.as_u64()).unwrap_or(0);
        let derived_file = if !f.is_empty() {
            f.to_string()
        } else if let Some(last) = u.rsplit('/').next().filter(|s| !s.is_empty()) {
            last.to_string()
        } else {
            format!("Qlink_{version}_x64-setup.exe")
        };
        let derived_url = if !u.is_empty() {
            u.to_string()
        } else {
            format!("{RELEASES_BASE_URL}{derived_file}")
        };
        (derived_file, derived_url, sha, sz)
    } else {
        let f = format!("Qlink_{version}_x64-setup.exe");
        let u = format!("{RELEASES_BASE_URL}{f}");
        (f, u, None, 0)
    };

    if !is_safe_installer_name(&file_name) {
        return Err("更新清单中的安装包文件名无效".into());
    }
    if !is_allowed_github_url(&url) {
        return Err("拒绝从非官方 GitHub Releases 源下载更新包".into());
    }
    Ok(WindowsUpdateAsset {
        version,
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
        let res = run_remote_update_sync(&status_tx, force);
        if let Err(err) = res {
            tracing::warn!(error = %err, "Remote host update failed");
            send_phase(&status_tx, "error", 0, &err);
            UPDATE_IN_PROGRESS.store(false, Ordering::Release);
        }
        // On success, keep UPDATE_IN_PROGRESS = true while the installer stops & restarts us.
    });
}

#[cfg(windows)]
fn run_remote_update_sync(
    status_tx: &mpsc::UnboundedSender<String>,
    force: bool,
) -> Result<(), String> {
    use sha2::{Digest as _, Sha256};
    use std::io::Write;
    use std::process::{Command, Stdio};

    let cur_ver = current_app_version();
    send_phase(status_tx, "checking", 2, cur_ver);

    let manifest_bytes = winhttp_get_bytes(UPDATE_MANIFEST_URL, 256 * 1024)?;
    let asset = parse_manifest(&manifest_bytes)?;
    tracing::info!(
        current = cur_ver,
        remote = %asset.version,
        file = %asset.file_name,
        force,
        "Remote host update manifest fetched"
    );

    if !force && !is_newer_version(cur_ver, &asset.version) {
        send_phase(status_tx, "up_to_date", 100, cur_ver);
        UPDATE_IN_PROGRESS.store(false, Ordering::Release);
        return Ok(());
    }

    let updates_dir = std::env::temp_dir().join("qlink-updates");
    let _ = std::fs::create_dir_all(&updates_dir);
    let target = updates_dir.join(&asset.file_name);

    send_phase(status_tx, "downloading", 5, &asset.version);
    let mut last_pct: u32 = 5;
    let mut file =
        std::fs::File::create(&target).map_err(|e| format!("创建临时安装包失败: {e}"))?;
    let mut hasher = Sha256::new();
    let total_downloaded = winhttp_download_stream(&asset.url, asset.size, |chunk, received, total| {
        if let Err(e) = file.write_all(chunk) {
            return Err(format!("写入更新包失败: {e}"));
        }
        hasher.update(chunk);
        if total > 0 {
            let pct = 5 + ((received.saturating_mul(84)) / total).min(84) as u32;
            if pct >= last_pct + 2 || pct == 89 {
                last_pct = pct;
                send_phase(status_tx, "downloading", pct, &asset.version);
            }
        }
        Ok(())
    })?;
    drop(file);

    if total_downloaded < 100_000 {
        let _ = std::fs::remove_file(&target);
        return Err("下载的安装包不完整，请重试".into());
    }

    send_phase(status_tx, "verifying", 92, &asset.version);
    let actual_sha = hex::encode(hasher.finalize());
    if let Some(ref exp) = asset.sha256 {
        if !actual_sha.eq_ignore_ascii_case(exp) {
            let _ = std::fs::remove_file(&target);
            return Err("安装包 SHA-256 校验失败，已中止更新".into());
        }
    }

    send_phase(status_tx, "installing", 96, &asset.version);
    // `qlink-host-win.exe` is typically located in `<install_dir>\bin\qlink-host-win.exe`.
    // Resolve the actual directory containing `Qlink.exe` so we never install into `...\bin\`.
    let install_dir = resolve_qlink_install_dir();
    let mut launch_args: Vec<String> = vec![
        "--update".to_string(),
        "--relaunch".to_string(),
    ];
    if let Some(dir) = install_dir {
        launch_args.push("--install-dir".to_string());
        launch_args.push(dir.to_string_lossy().to_string());
    }

    send_phase(status_tx, "restarting", 98, &asset.version);
    // Give QUIC control stream a moment to flush `restarting` before setup stops Qlink processes.
    std::thread::sleep(std::time::Duration::from_millis(550));

    let mut cmd = Command::new(&target);
    cmd.args(&launch_args)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    if let Err(e) = cmd.spawn() {
        if e.raw_os_error() == Some(740) {
            shell_execute_runas(&target, &launch_args)?;
        } else {
            return Err(format!("启动更新安装程序失败: {e}"));
        }
    }
    Ok(())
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
) -> Result<(), String> {
    UPDATE_IN_PROGRESS.store(false, Ordering::Release);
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

#[cfg(windows)]
fn winhttp_get_bytes(url: &str, max_bytes: usize) -> Result<Vec<u8>, String> {
    let mut out = Vec::new();
    winhttp_download_stream(url, 0, |chunk, _, _| {
        if out.len().saturating_add(chunk.len()) > max_bytes {
            return Err("更新清单体积异常".into());
        }
        out.extend_from_slice(chunk);
        Ok(())
    })?;
    Ok(out)
}

#[cfg(windows)]
fn winhttp_download_stream<F>(url: &str, expected_size: u64, mut on_chunk: F) -> Result<u64, String>
where
    F: FnMut(&[u8], u64, u64) -> Result<(), String>,
{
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
        return Err("无效的更新下载地址".into());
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

    let agent_w: Vec<u16> = "Qlink-Host-Updater/2.2\0".encode_utf16().collect();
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
    let _session_guard = WinHttpGuard(h_session);
    unsafe {
        WinHttpSetTimeouts(h_session, 10_000, 15_000, 30_000, 60_000);
    }

    let h_conn = unsafe { WinHttpConnect(h_session, host_w.as_ptr(), comps.n_port, 0) };
    if h_conn.is_null() {
        return Err("无法连接 GitHub 更新服务器".into());
    }
    let _conn_guard = WinHttpGuard(h_conn);

    let verb_w: Vec<u16> = "GET\0".encode_utf16().collect();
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
        return Err("创建下载请求失败".into());
    }
    let _req_guard = WinHttpGuard(h_req);

    if unsafe {
        WinHttpSendRequest(
            h_req,
            std::ptr::null(),
            0,
            std::ptr::null(),
            0,
            0,
            0,
        )
    } == 0
    {
        return Err(format!(
            "连接 GitHub 失败 ({})",
            std::io::Error::last_os_error()
        ));
    }
    if unsafe { WinHttpReceiveResponse(h_req, std::ptr::null_mut()) } == 0 {
        return Err(format!(
            "等待更新服务器响应超时 ({})",
            std::io::Error::last_os_error()
        ));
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
    if status_code != 200 && status_code != 206 {
        return Err(format!("下载更新失败 (HTTP {status_code})"));
    }

    let mut cl_buf = [0u16; 64];
    let mut cl_sz = (cl_buf.len() * 2) as u32;
    let header_len = if unsafe {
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
    };
    let total = if header_len > 0 { header_len } else { expected_size };

    let mut buf = vec![0u8; 64 * 1024];
    let mut received: u64 = 0;
    loop {
        let mut bytes_read: u32 = 0;
        let ok = unsafe {
            WinHttpReadData(
                h_req,
                buf.as_mut_ptr() as *mut c_void,
                buf.len() as u32,
                &mut bytes_read,
            )
        };
        if ok == 0 {
            return Err(format!(
                "下载中断 ({})",
                std::io::Error::last_os_error()
            ));
        }
        if bytes_read == 0 {
            break;
        }
        received = received.saturating_add(bytes_read as u64);
        on_chunk(&buf[..bytes_read as usize], received, total)?;
    }
    Ok(received)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn semver_comparison_works() {
        assert!(is_newer_version("2.2.3", "2.2.4"));
        assert!(is_newer_version("2.2.3", "v2.3.0"));
        assert!(is_newer_version("2.2.3-dev1", "2.2.3"));
        assert!(!is_newer_version("2.2.3", "2.2.3"));
        assert!(!is_newer_version("2.2.4", "2.2.3"));
        assert!(!is_newer_version("2.2.3", "2.2.3-dev2"));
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
        assert!(parse_semver(v).is_some(), "invalid embedded version: {v}");
        assert_ne!(v, "0.1.0");
    }
}
