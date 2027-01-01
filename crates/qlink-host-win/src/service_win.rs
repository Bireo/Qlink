//! Lightweight Windows `LOCAL SYSTEM` Service (`QlinkHostService`) for full
//! `WinSta0\Winlogon` Secure Desktop access (Lock Screen capture, mouse/keyboard input,
//! UAC prompts, and Face ID auto-unlock).
//!
//! Architecture (aligned with RustDesk / UU Remote / Microsoft Session 0 guidance):
//! 1. `QlinkHostService` runs in Session 0 under `NT AUTHORITY\LocalSystem`.
//! 2. It queries `WTSGetActiveConsoleSessionId()`, duplicates its own `SYSTEM` token,
//!    binds `TokenSessionId = active_session_id`, and spawns `qlink-host-win.exe` in
//!    that interactive session on `WinSta0\Default` with full `SYSTEM` privileges.
//! 3. When the user locks the PC (`WinSta0\Winlogon`), switches sessions, or logs out,
//!    the interactive `SYSTEM` child can call `OpenInputDesktop(GENERIC_ALL)` +
//!    `SetThreadDesktop` cleanly without `ERROR_ACCESS_DENIED (5)`.

#[cfg(windows)]
use anyhow::{anyhow, Result};

pub const SERVICE_NAME: &str = "QlinkHostService";
pub const SERVICE_DISPLAY_NAME: &str = "Qlink Remote Host Service";
pub const SERVICE_DESCRIPTION: &str =
    "Enables Qlink remote desktop capture, input, and lock-screen unlock across Windows Secure Desktop (Winlogon).";
pub const CONTROL_PIPE_NAME: &str = r"\\.\pipe\QlinkHostControl";
pub const DEFAULT_HUB_WS_URL: &str = "wss://8.156.41.13/ws";
const SERVICE_BOOT_DEPENDENCIES: &[&str] = &["Tcpip", "Dnscache", "NlaSvc"];

#[cfg(windows)]
fn to_wide_null(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

/// Encodes a Win32 double-null-terminated `REG_MULTI_SZ` / `lpDependencies` UTF-16 buffer.
#[cfg(any(windows, test))]
fn to_wide_multi_sz(items: &[&str]) -> Vec<u16> {
    let mut out = Vec::new();
    for item in items {
        if !item.is_empty() {
            out.extend(item.encode_utf16());
            out.push(0);
        }
    }
    out.push(0);
    if out.len() == 1 {
        out.push(0);
    }
    out
}

/// Quotes a single argument according to Win32 `CommandLineToArgvW` rules (handling empty strings,
/// whitespace, embedded quotes, and trailing backslashes).
#[cfg(any(windows, test))]
fn quote_win32_arg(arg: &str) -> String {
    if !arg.is_empty()
        && !arg
            .bytes()
            .any(|b| b == b' ' || b == b'\t' || b == b'"' || b == b'\n' || b == b'\r')
    {
        return arg.to_string();
    }
    quote_win32_always(arg)
}

#[cfg(any(windows, test))]
fn quote_win32_always(arg: &str) -> String {
    let mut out = String::with_capacity(arg.len() + 2);
    out.push('"');
    let mut backslashes = 0usize;
    for ch in arg.chars() {
        match ch {
            '\\' => backslashes += 1,
            '"' => {
                for _ in 0..(backslashes * 2 + 1) {
                    out.push('\\');
                }
                out.push('"');
                backslashes = 0;
            }
            _ => {
                for _ in 0..backslashes {
                    out.push('\\');
                }
                backslashes = 0;
                out.push(ch);
            }
        }
    }
    for _ in 0..(backslashes * 2) {
        out.push('\\');
    }
    out.push('"');
    out
}

/// Parses a Win32 command line into argv tokens following `CommandLineToArgvW` quoting/backslash rules.
#[cfg(any(windows, test))]
fn parse_win32_cmdline(input: &str) -> Vec<String> {
    let mut tokens = Vec::new();
    let chars: Vec<char> = input.chars().collect();
    let mut i = 0usize;
    while i < chars.len() {
        while i < chars.len() && (chars[i] == ' ' || chars[i] == '\t') {
            i += 1;
        }
        if i >= chars.len() {
            break;
        }
        let mut tok = String::new();
        let mut in_quotes = false;
        while i < chars.len() {
            if !in_quotes && (chars[i] == ' ' || chars[i] == '\t') {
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
                        tok.push('\\');
                    }
                    if bs % 2 == 1 {
                        tok.push('"');
                    } else {
                        in_quotes = !in_quotes;
                    }
                    i += 1;
                } else {
                    for _ in 0..bs {
                        tok.push('\\');
                    }
                }
            } else if chars[i] == '"' {
                in_quotes = !in_quotes;
                i += 1;
            } else {
                tok.push(chars[i]);
                i += 1;
            }
        }
        tokens.push(tok);
    }
    tokens
}

/// Extracts preserved service arguments after `--service` from an existing SCM `lpBinaryPathName`
/// when `--hub-url` is already configured (used during bare installer upgrades so existing hub/identity
/// config and auto-start are retained instead of downgraded to unconfigured demand-start).
#[cfg(any(windows, test))]
fn preserve_upgrade_service_args(existing_bin_path: &str) -> Option<Vec<String>> {
    let tokens = parse_win32_cmdline(existing_bin_path);
    if tokens.len() < 2 {
        return None;
    }
    let tail = if let Some(pos) = tokens[1..].iter().position(|t| t == "--service") {
        &tokens[pos + 2..]
    } else {
        &tokens[1..]
    };
    let mut preserved = Vec::new();
    let mut skip_next = false;
    for a in tail {
        if skip_next {
            skip_next = false;
            continue;
        }
        if a == "--install-service" || a == "--uninstall-service" || a == "--service" {
            continue;
        }
        if a == "--service-download-dir" || a == "--service-proxy-url" {
            skip_next = true;
            continue;
        }
        if a.starts_with("--service-download-dir=") || a.starts_with("--service-proxy-url=") {
            continue;
        }
        preserved.push(a.clone());
    }
    let has_hub = preserved
        .iter()
        .any(|a| a == "--hub-url" || a.starts_with("--hub-url="));
    if has_hub {
        Some(preserved)
    } else {
        None
    }
}

/// Checks whether the current process is already running under `NT AUTHORITY\SYSTEM` (SID S-1-5-18).
/// Uses `GetTokenInformation(TokenUser)` + `EqualSid` instead of `CheckTokenMembership` (which fails
/// with `ERROR_NO_IMPERSONATION_TOKEN (1309)` when passed a primary process token).
#[cfg(windows)]
pub fn is_running_as_system() -> bool {
    use windows::Win32::Foundation::{CloseHandle, HANDLE};
    use windows::Win32::Security::{
        CreateWellKnownSid, EqualSid, GetTokenInformation, TokenUser, WinLocalSystemSid, PSID,
        TOKEN_QUERY, TOKEN_USER,
    };
    use windows::Win32::System::Threading::{GetCurrentProcess, OpenProcessToken};

    unsafe {
        let mut token = HANDLE::default();
        if OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token).is_err() {
            return false;
        }
        let mut needed = 0u32;
        let _ = GetTokenInformation(token, TokenUser, None, 0, &mut needed);
        let min_size = std::mem::size_of::<TOKEN_USER>();
        if (needed as usize) < min_size || needed > 4096 {
            let _ = CloseHandle(token);
            return false;
        }
        let words = (needed as usize).div_ceil(std::mem::size_of::<u64>());
        let mut user_buf = vec![0u64; words];
        let buf_bytes = (words * std::mem::size_of::<u64>()) as u32;
        let got_user = GetTokenInformation(
            token,
            TokenUser,
            Some(user_buf.as_mut_ptr() as *mut _),
            buf_bytes,
            &mut needed,
        )
        .is_ok();
        let _ = CloseHandle(token);
        if !got_user || (needed as usize) < min_size {
            return false;
        }
        let token_user = &*(user_buf.as_ptr() as *const TOKEN_USER);
        let mut sid_buf = [0u64; 9];
        let mut sid_size = std::mem::size_of_val(&sid_buf) as u32;
        if CreateWellKnownSid(
            WinLocalSystemSid,
            None,
            PSID(sid_buf.as_mut_ptr() as *mut _),
            &mut sid_size,
        )
        .is_err()
        {
            return false;
        }
        EqualSid(token_user.User.Sid, PSID(sid_buf.as_mut_ptr() as *mut _)).is_ok()
    }
}

#[cfg(not(windows))]
pub fn is_running_as_system() -> bool {
    false
}

/// Ensures Windows Group Policy `SoftwareSASGeneration` allows services to invoke `sas.dll!SendSAS(FALSE)`.
/// Preserves existing Ease-of-Access bit (2 -> 3) while ensuring bit 0 (services = 1) is enabled.
#[cfg(windows)]
pub fn ensure_software_sas_policy() -> Result<()> {
    use std::ffi::c_void;
    const HKEY_LOCAL_MACHINE: isize = -2147483646; // 0x80000002
    const KEY_READ_WRITE: u32 = 0x20019 | 0x20006; // KEY_READ | KEY_WRITE
    const REG_DWORD: u32 = 4;

    #[link(name = "advapi32")]
    extern "system" {
        fn RegCreateKeyExW(
            hkey: isize,
            subkey: *const u16,
            reserved: u32,
            class: *const u16,
            options: u32,
            sam: u32,
            security: *const c_void,
            result: *mut isize,
            disposition: *mut u32,
        ) -> i32;
        fn RegQueryValueExW(
            hkey: isize,
            value_name: *const u16,
            reserved: *const u32,
            val_type: *mut u32,
            data: *mut u8,
            data_len: *mut u32,
        ) -> i32;
        fn RegSetValueExW(
            hkey: isize,
            value_name: *const u16,
            reserved: u32,
            val_type: u32,
            data: *const u8,
            data_len: u32,
        ) -> i32;
        fn RegCloseKey(hkey: isize) -> i32;
    }

    let subkey = to_wide_null(r"SOFTWARE\Microsoft\Windows\CurrentVersion\Policies\System");
    let val_name = to_wide_null("SoftwareSASGeneration");
    unsafe {
        let mut hkey: isize = 0;
        let rc = RegCreateKeyExW(
            HKEY_LOCAL_MACHINE,
            subkey.as_ptr(),
            0,
            std::ptr::null(),
            0,
            KEY_READ_WRITE,
            std::ptr::null(),
            &mut hkey,
            std::ptr::null_mut(),
        );
        if rc != 0 {
            return Err(anyhow!("RegCreateKeyExW(Policies\\System) failed: error {rc}"));
        }
        let mut cur_val: u32 = 0;
        let mut cur_type: u32 = 0;
        let mut cur_len: u32 = std::mem::size_of::<u32>() as u32;
        let qrc = RegQueryValueExW(
            hkey,
            val_name.as_ptr(),
            std::ptr::null(),
            &mut cur_type,
            &mut cur_val as *mut u32 as *mut u8,
            &mut cur_len,
        );
        let desired = if qrc == 0 && cur_type == REG_DWORD && (cur_val & 1) != 0 {
            cur_val
        } else if qrc == 0 && cur_type == REG_DWORD && (cur_val & 2) != 0 {
            3u32
        } else {
            1u32
        };
        let mut set_rc = 0;
        if qrc != 0 || cur_type != REG_DWORD || cur_val != desired {
            set_rc = RegSetValueExW(
                hkey,
                val_name.as_ptr(),
                0,
                REG_DWORD,
                &desired as *const u32 as *const u8,
                std::mem::size_of::<u32>() as u32,
            );
        }
        let _ = RegCloseKey(hkey);
        if set_rc != 0 {
            return Err(anyhow!("RegSetValueExW(SoftwareSASGeneration) failed: error {set_rc}"));
        }
    }
    Ok(())
}

/// Best-effort idempotent Windows Defender Firewall inbound allow rules for Qlink binaries and LAN discovery.
#[cfg(windows)]
pub fn ensure_firewall_rules(host_exe: &std::path::Path) {
    use std::os::windows::process::CommandExt;
    use std::process::{Command, Stdio};
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;

    let run_netsh = |args: &[&str]| {
        let _ = Command::new("netsh")
            .args(args)
            .creation_flags(CREATE_NO_WINDOW)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();
    };
    let ensure_program_rule = |rule_name: &str, program: &std::path::Path| {
        if !program.exists() {
            return;
        }
        let prog_str = program.to_string_lossy().to_string();
        let prog_arg = format!("program={prog_str}");
        let name_arg = format!("name={rule_name}");
        run_netsh(&["advfirewall", "firewall", "delete", "rule", &name_arg]);
        run_netsh(&[
            "advfirewall",
            "firewall",
            "add",
            "rule",
            &name_arg,
            "dir=in",
            "action=allow",
            &prog_arg,
            "enable=yes",
            "profile=any",
        ]);
    };

    ensure_program_rule("Qlink Host Service", host_exe);
    if let Some(bin_dir) = host_exe.parent() {
        ensure_program_rule("Qlink Viewer", &bin_dir.join("qlink-viewer-win.exe"));
        ensure_program_rule("Qlink Desktop", &bin_dir.join("Qlink.exe"));
        if let Some(root_dir) = bin_dir.parent() {
            ensure_program_rule("Qlink Desktop", &root_dir.join("Qlink.exe"));
        }
    }
    run_netsh(&[
        "advfirewall",
        "firewall",
        "delete",
        "rule",
        "name=Qlink LAN Discovery UDP 38443",
    ]);
    run_netsh(&[
        "advfirewall",
        "firewall",
        "add",
        "rule",
        "name=Qlink LAN Discovery UDP 38443",
        "dir=in",
        "action=allow",
        "protocol=UDP",
        "localport=38443",
        "enable=yes",
        "profile=any",
    ]);
}

/// Canonical protected directory under `%ProgramData%\Qlink` (fallback `C:\ProgramData\Qlink`).
pub fn protected_program_data_dir() -> std::path::PathBuf {
    let base = std::env::var_os("ProgramData")
        .filter(|v| !v.is_empty())
        .map(std::path::PathBuf::from)
        .unwrap_or_else(|| std::path::PathBuf::from(r"C:\ProgramData"));
    base.join("Qlink")
}

/// Canonical machine-level identity path shared by `QlinkHostService` (`LOCAL SYSTEM`) and Desktop:
/// `%ProgramData%\Qlink\host-identity.json` (fallback `C:\ProgramData\Qlink\host-identity.json`).
pub fn canonical_machine_identity_path() -> std::path::PathBuf {
    protected_program_data_dir().join("host-identity.json")
}

/// Canonical protected location for `LOCAL SYSTEM` service environment overrides:
/// `%ProgramData%\Qlink\host-service-env.json` (fallback `C:\ProgramData\Qlink\host-service-env.json`).
pub fn protected_service_env_path() -> std::path::PathBuf {
    protected_program_data_dir().join("host-service-env.json")
}

/// Diagnostic boot/session log for `QlinkHostService` Session 0 launcher:
/// `%ProgramData%\Qlink\service-boot.log`.
pub fn service_boot_log_path() -> std::path::PathBuf {
    protected_program_data_dir().join("service-boot.log")
}

#[cfg(any(windows, test))]
pub(crate) fn discover_existing_user_identity_path(
    appdata: Option<&std::path::Path>,
    users_root: Option<&std::path::Path>,
) -> Option<std::path::PathBuf> {
    let mut candidates = Vec::new();
    if let Some(dir) = appdata {
        for app_dir in ["Qlink", "QlinkDev"] {
            candidates.push(
                dir.join("qlink")
                    .join(app_dir)
                    .join("config")
                    .join("host-identity.json"),
            );
        }
    }
    if let Some(root) = users_root {
        if let Ok(entries) = std::fs::read_dir(root) {
            for entry in entries.flatten() {
                let name = entry.file_name();
                let name_lc = name.to_string_lossy().to_ascii_lowercase();
                if matches!(
                    name_lc.as_str(),
                    "public" | "default" | "default user" | "all users"
                ) {
                    continue;
                }
                let profile = entry.path();
                if !profile.is_dir() {
                    continue;
                }
                for app_dir in ["Qlink", "QlinkDev"] {
                    candidates.push(
                        profile
                            .join("AppData")
                            .join("Roaming")
                            .join("qlink")
                            .join(app_dir)
                            .join("config")
                            .join("host-identity.json"),
                    );
                }
            }
        }
    }

    let mut best: Option<(std::time::SystemTime, std::path::PathBuf)> = None;
    for candidate in candidates {
        if read_valid_identity_device_id(&candidate).is_some() {
            let mtime = std::fs::metadata(&candidate)
                .and_then(|m| m.modified())
                .unwrap_or(std::time::SystemTime::UNIX_EPOCH);
            let replace = best
                .as_ref()
                .map(|(best_mtime, _)| mtime >= *best_mtime)
                .unwrap_or(true);
            if replace {
                best = Some((mtime, candidate));
            }
        }
    }
    best.map(|(_, path)| path)
}

#[cfg(any(windows, test))]
pub(crate) fn build_session_child_args(
    extra: &[String],
    machine_id_path: &std::path::Path,
) -> Vec<String> {
    let mut out = Vec::with_capacity(extra.len() + 4);
    let mut has_hub = false;
    let mut has_identity = false;
    let mut skip_next = false;
    for a in extra {
        if skip_next {
            skip_next = false;
            continue;
        }
        if a == "--service" || a == "--install-service" || a == "--uninstall-service" {
            continue;
        }
        if a == "--service-download-dir" || a == "--service-proxy-url" {
            skip_next = true;
            continue;
        }
        if a.starts_with("--service-download-dir=") || a.starts_with("--service-proxy-url=") {
            continue;
        }
        if a == "--hub-url" || a.starts_with("--hub-url=") {
            has_hub = true;
        }
        if a == "--identity" || a.starts_with("--identity=") {
            has_identity = true;
        }
        out.push(a.clone());
    }
    if !has_hub {
        out.push("--hub-url".to_string());
        out.push(DEFAULT_HUB_WS_URL.to_string());
    }
    if !has_identity {
        out.push("--identity".to_string());
        out.push(machine_id_path.to_string_lossy().into_owned());
    }
    out
}

/// Rewrites service CLI args so `--identity` ALWAYS points to `machine_id_path` (never a user profile
/// path under `C:\Users\<Name>\AppData\...`) and `--hub-url` is ALWAYS populated (falling back to
/// `DEFAULT_HUB_WS_URL`). Returns `(rewritten_args, original_identity_source_hint)`.
#[cfg(any(windows, test))]
pub(crate) fn rewrite_args_for_machine_identity(
    args: &[String],
    machine_id_path: &std::path::Path,
) -> (Vec<String>, Option<std::path::PathBuf>) {
    let mut out = Vec::with_capacity(args.len() + 4);
    let mut src_hint: Option<std::path::PathBuf> = None;
    let mut has_hub = false;
    let mut i = 0usize;
    while i < args.len() {
        let a = &args[i];
        if a == "--identity" {
            if let Some(val) = args.get(i + 1) {
                let p = std::path::PathBuf::from(val);
                if !val.trim().is_empty() && !is_path_equal(&p, machine_id_path) && src_hint.is_none() {
                    src_hint = Some(p);
                }
                i += 2;
                continue;
            }
            i += 1;
            continue;
        }
        if let Some(val) = a.strip_prefix("--identity=") {
            let p = std::path::PathBuf::from(val);
            if !val.trim().is_empty() && !is_path_equal(&p, machine_id_path) && src_hint.is_none() {
                src_hint = Some(p);
            }
            i += 1;
            continue;
        }
        if a == "--hub-url" || a.starts_with("--hub-url=") {
            has_hub = true;
        }
        out.push(a.clone());
        i += 1;
    }
    if !has_hub {
        out.push("--hub-url".to_string());
        out.push(DEFAULT_HUB_WS_URL.to_string());
    }
    out.push("--identity".to_string());
    out.push(machine_id_path.to_string_lossy().into_owned());
    (out, src_hint)
}

#[cfg(any(windows, test))]
fn read_valid_identity_device_id(path: &std::path::Path) -> Option<String> {
    if !path.is_file() || path_is_reparse_point(path) {
        return None;
    }
    let raw = std::fs::read_to_string(path).ok()?;
    let val: serde_json::Value = serde_json::from_str(&raw).ok()?;
    let id = val.get("device_id")?.as_str()?.trim();
    if id.is_empty() {
        None
    } else {
        Some(id.to_string())
    }
}

/// Atomically mirrors a valid user-profile `host-identity.json` into the machine-level canonical path
/// (`C:\ProgramData\Qlink\host-identity.json`). Writes a temp file inside `dst_path`'s directory and
/// renames into place so it inherits `ProgramData\Qlink` ACLs cleanly and never leaves partial JSON.
/// Returns `Ok(true)` if mirrored, `Ok(false)` if no copy was needed.
#[cfg(any(windows, test))]
pub(crate) fn mirror_identity_to_machine_path(
    src_hint: Option<&std::path::Path>,
    dst_path: &std::path::Path,
    prefer_src_if_dst_exists: bool,
) -> Result<bool> {
    if path_is_reparse_point(dst_path) {
        return Err(anyhow!(
            "refusing to write machine identity through reparse point '{}'",
            dst_path.display()
        ));
    }
    let Some(src) = src_hint else {
        return Ok(false);
    };
    if is_path_equal(src, dst_path) || path_is_reparse_point(src) {
        return Ok(false);
    }
    let Some(src_id) = read_valid_identity_device_id(src) else {
        return Ok(false);
    };
    let dst_id = read_valid_identity_device_id(dst_path);
    if dst_id.as_deref() == Some(src_id.as_str()) {
        return Ok(false);
    }
    if dst_id.is_some() && !prefer_src_if_dst_exists {
        return Ok(false);
    }
    let bytes = std::fs::read(src)
        .map_err(|e| anyhow!("read source identity '{}': {e}", src.display()))?;
    if let Some(parent) = dst_path.parent() {
        std::fs::create_dir_all(parent)
            .map_err(|e| anyhow!("create machine identity dir '{}': {e}", parent.display()))?;
    }
    let tmp_path = dst_path.with_extension(format!("json.tmp.{}", std::process::id()));
    std::fs::write(&tmp_path, &bytes)
        .map_err(|e| anyhow!("write temp machine identity '{}': {e}", tmp_path.display()))?;
    if std::fs::rename(&tmp_path, dst_path).is_err() {
        // On Windows, `rename` fails if destination already exists; fall back to direct overwrite.
        std::fs::write(dst_path, &bytes)
            .map_err(|e| anyhow!("overwrite machine identity '{}': {e}", dst_path.display()))?;
        let _ = std::fs::remove_file(&tmp_path);
    }
    Ok(true)
}

#[cfg(windows)]
fn path_is_reparse_point(path: &std::path::Path) -> bool {
    const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x0000_0400;
    const INVALID_FILE_ATTRIBUTES: u32 = u32::MAX;
    #[link(name = "kernel32")]
    extern "system" {
        fn GetFileAttributesW(lp_file_name: *const u16) -> u32;
    }
    let wide = to_wide_null(&path.to_string_lossy());
    let attrs = unsafe { GetFileAttributesW(wide.as_ptr()) };
    attrs != INVALID_FILE_ATTRIBUTES && (attrs & FILE_ATTRIBUTE_REPARSE_POINT) != 0
}

#[cfg(not(windows))]
fn path_is_reparse_point(_path: &std::path::Path) -> bool {
    false
}

fn has_reparse_point_in_ancestors(path: &std::path::Path) -> bool {
    for anc in path.ancestors() {
        if anc.as_os_str().is_empty() {
            continue;
        }
        if path_is_reparse_point(anc) {
            return true;
        }
    }
    false
}

fn normalized_win_components(path: &std::path::Path) -> Vec<String> {
    use std::path::Component;
    let mut out = Vec::new();
    for c in path.components() {
        match c {
            Component::Prefix(p) => out.push(p.as_os_str().to_string_lossy().to_ascii_lowercase()),
            Component::RootDir => out.push("\\".to_string()),
            Component::Normal(s) => out.push(s.to_string_lossy().to_ascii_lowercase()),
            Component::CurDir => {}
            Component::ParentDir => out.push("..".to_string()),
        }
    }
    out
}

fn is_path_equal_or_inside(candidate: &std::path::Path, forbidden: &std::path::Path) -> bool {
    let cand = normalized_win_components(candidate);
    let forb = normalized_win_components(forbidden);
    if forb.is_empty() || cand.len() < forb.len() {
        return false;
    }
    cand[..forb.len()] == forb[..]
}

fn is_path_equal(a: &std::path::Path, b: &std::path::Path) -> bool {
    let ca = normalized_win_components(a);
    let cb = normalized_win_components(b);
    !ca.is_empty() && ca == cb
}

fn forbidden_system_roots() -> Vec<std::path::PathBuf> {
    let mut roots = Vec::with_capacity(8);
    let mut push_env_or_default = |env_name: &str, fallback: &str| {
        if let Some(v) = std::env::var_os(env_name).filter(|s| !s.is_empty()) {
            roots.push(std::path::PathBuf::from(v));
        }
        roots.push(std::path::PathBuf::from(fallback));
    };
    push_env_or_default("SystemRoot", r"C:\Windows");
    push_env_or_default("ProgramFiles", r"C:\Program Files");
    push_env_or_default("ProgramFiles(x86)", r"C:\Program Files (x86)");
    push_env_or_default("ProgramData", r"C:\ProgramData");
    roots
}

fn is_root_or_system_dir(dir: &std::path::Path) -> bool {
    if dir.parent().is_none() {
        return true;
    }
    let comps = normalized_win_components(dir);
    if comps.len() <= 2 {
        return true;
    }
    let sys_root = std::env::var_os("SystemRoot")
        .filter(|s| !s.is_empty())
        .map(std::path::PathBuf::from)
        .unwrap_or_else(|| std::path::PathBuf::from(r"C:\Windows"));
    if is_path_equal_or_inside(dir, &sys_root)
        || is_path_equal_or_inside(dir, std::path::Path::new(r"C:\Windows"))
    {
        return true;
    }
    let protected_top_dirs = [
        std::env::var_os("ProgramFiles")
            .filter(|s| !s.is_empty())
            .map(std::path::PathBuf::from)
            .unwrap_or_else(|| std::path::PathBuf::from(r"C:\Program Files")),
        std::path::PathBuf::from(r"C:\Program Files"),
        std::env::var_os("ProgramFiles(x86)")
            .filter(|s| !s.is_empty())
            .map(std::path::PathBuf::from)
            .unwrap_or_else(|| std::path::PathBuf::from(r"C:\Program Files (x86)")),
        std::path::PathBuf::from(r"C:\Program Files (x86)"),
        std::env::var_os("ProgramData")
            .filter(|s| !s.is_empty())
            .map(std::path::PathBuf::from)
            .unwrap_or_else(|| std::path::PathBuf::from(r"C:\ProgramData")),
        std::path::PathBuf::from(r"C:\ProgramData"),
        std::path::PathBuf::from(r"C:\Users"),
    ];
    protected_top_dirs.iter().any(|d| is_path_equal(dir, d))
}

/// Strictly validates a directory override loaded into `LOCAL SYSTEM` (`download_dir` or dev log dir):
/// - Must be an absolute disk path (`C:\...`, no UNC/device prefixes)
/// - Must NOT contain `..`
/// - Must NOT have `FILE_ATTRIBUTE_REPARSE_POINT` on the path or any existing ancestor
/// - Must NOT point inside `%SystemRoot%`, `%ProgramFiles%`, `%ProgramFiles(x86)%`, or `%ProgramData%`
pub(crate) fn validate_service_dir_path(raw: &str) -> Result<String> {
    use std::path::{Component, Path, Prefix};
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.chars().any(|c| c.is_control()) {
        return Err(anyhow!("empty or control-character directory path"));
    }
    if trimmed.split(['\\', '/']).any(|seg| seg == "..") {
        return Err(anyhow!("directory path must not contain '..'"));
    }
    let path = Path::new(trimmed);
    if !path.is_absolute() {
        return Err(anyhow!("directory path must be absolute"));
    }
    let mut comps = path.components();
    match (comps.next(), comps.next()) {
        (Some(Component::Prefix(pre)), Some(Component::RootDir))
            if matches!(pre.kind(), Prefix::Disk(_)) => {}
        _ => {
            return Err(anyhow!(
                "directory path must use a local drive letter prefix (no UNC/device paths)"
            ));
        }
    }
    if path
        .components()
        .any(|c| matches!(c, Component::ParentDir))
    {
        return Err(anyhow!("directory path must not contain parent traversal"));
    }
    for forbidden in forbidden_system_roots() {
        if is_path_equal_or_inside(path, &forbidden) {
            return Err(anyhow!(
                "directory path must not point inside protected system directory '{}'",
                forbidden.display()
            ));
        }
    }
    if has_reparse_point_in_ancestors(path) {
        return Err(anyhow!(
            "directory path or ancestor contains a reparse point / symlink"
        ));
    }
    Ok(trimmed.to_string())
}

/// Strictly validates a proxy URL loaded into `LOCAL SYSTEM`:
/// - Scheme must be `http://`, `https://`, `socks5://`, or `socks5h://`
/// - Zero whitespace or control characters
/// - Non-empty valid host (and valid optional port `1..=65535`)
pub(crate) fn validate_service_proxy_url(raw: &str) -> Result<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(anyhow!("empty proxy_url"));
    }
    if trimmed
        .chars()
        .any(|c| c.is_whitespace() || c.is_control())
    {
        return Err(anyhow!(
            "proxy_url must not contain whitespace or control characters"
        ));
    }
    let lower = trimmed.to_ascii_lowercase();
    let scheme_len = if lower.starts_with("http://") {
        7
    } else if lower.starts_with("https://") {
        8
    } else if lower.starts_with("socks5://") {
        9
    } else if lower.starts_with("socks5h://") {
        10
    } else {
        return Err(anyhow!(
            "proxy_url must start with http://, https://, socks5://, or socks5h://"
        ));
    };
    let after_scheme = &trimmed[scheme_len..];
    let auth_end = after_scheme
        .find(['/', '?', '#'])
        .unwrap_or(after_scheme.len());
    let authority = &after_scheme[..auth_end];
    if authority.is_empty() {
        return Err(anyhow!("proxy_url missing host authority"));
    }
    let hostport = match authority.rfind('@') {
        Some(idx) => &authority[idx + 1..],
        None => authority,
    };
    if hostport.is_empty() {
        return Err(anyhow!("proxy_url missing host"));
    }
    let (host, port_opt) = if let Some(rest) = hostport.strip_prefix('[') {
        let Some(close) = rest.find(']') else {
            return Err(anyhow!("proxy_url has unterminated IPv6 host"));
        };
        let ipv6 = &rest[..close];
        if ipv6.parse::<std::net::Ipv6Addr>().is_err() {
            return Err(anyhow!("proxy_url has invalid IPv6 host"));
        }
        let tail = &rest[close + 1..];
        let port = if tail.is_empty() {
            None
        } else if let Some(p) = tail.strip_prefix(':') {
            Some(p)
        } else {
            return Err(anyhow!("proxy_url has trailing garbage after IPv6 host"));
        };
        (ipv6, port)
    } else if let Some((h, p)) = hostport.split_once(':') {
        if p.contains(':') {
            return Err(anyhow!("proxy_url has malformed host:port"));
        }
        (h, Some(p))
    } else {
        (hostport, None)
    };
    if let Some(p_str) = port_opt {
        let port: u16 = p_str
            .parse()
            .map_err(|_| anyhow!("proxy_url has invalid port"))?;
        if port == 0 {
            return Err(anyhow!("proxy_url port must be non-zero"));
        }
    }
    if !hostport.starts_with('[') {
        if host.is_empty()
            || host.len() > 253
            || host.starts_with('.')
            || host.ends_with('.')
            || host.starts_with('-')
            || host.ends_with('-')
            || host.contains("..")
            || !host
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || c == '.' || c == '-')
        {
            return Err(anyhow!("proxy_url has invalid host"));
        }
    }
    Ok(trimmed.to_string())
}

/// Applies a protected admin-only-write DACL to `dir`:
/// `D:P(A;OICI;FA;;;SY)(A;OICI;FA;;;BA)(A;OICI;FRFX;;;BU)`
/// (SYSTEM & Builtin Administrators: Full Access; Builtin Users: Read+Execute only; inheritance blocked),
/// and resets existing non-reparse children to inherit so files left with an empty `D:PAI` DACL by
/// older v2.3.0 installs self-heal cleanly.
#[cfg(windows)]
pub fn harden_directory_admin_only_write_dacl(dir: &std::path::Path) -> Result<()> {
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
        fn GetLastError() -> u32;
    }

    struct LocalFreeGuard(*mut c_void);
    impl Drop for LocalFreeGuard {
        fn drop(&mut self) {
            if !self.0.is_null() {
                unsafe {
                    let _ = LocalFree(self.0);
                }
            }
        }
    }

    if !dir.is_dir() {
        return Err(anyhow!(
            "cannot harden DACL: '{}' is not an existing directory",
            dir.display()
        ));
    }
    if path_is_reparse_point(dir) {
        return Err(anyhow!(
            "refusing to harden DACL on reparse point / symlink '{}'",
            dir.display()
        ));
    }

    let sddl_w = to_wide_null("D:P(A;OICI;FA;;;SY)(A;OICI;FA;;;BA)(A;OICI;FRFX;;;BU)");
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
            return Err(anyhow!(
                "ConvertStringSecurityDescriptorToSecurityDescriptorW failed: error {}",
                GetLastError()
            ));
        }
        let _sd_guard = LocalFreeGuard(sd);

        let mut dacl_present: i32 = 0;
        let mut p_dacl: *mut c_void = std::ptr::null_mut();
        let mut dacl_defaulted: i32 = 0;
        if GetSecurityDescriptorDacl(sd, &mut dacl_present, &mut p_dacl, &mut dacl_defaulted) == 0
            || dacl_present == 0
            || p_dacl.is_null()
        {
            return Err(anyhow!(
                "GetSecurityDescriptorDacl failed: error {}",
                GetLastError()
            ));
        }

        let rc = SetNamedSecurityInfoW(
            path_w.as_mut_ptr(),
            SE_FILE_OBJECT,
            DACL_SECURITY_INFORMATION | PROTECTED_DACL_SECURITY_INFORMATION,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            p_dacl,
            std::ptr::null_mut(),
        );
        if rc != 0 {
            return Err(anyhow!(
                "SetNamedSecurityInfoW('{}') failed: Win32 error {rc}",
                dir.display()
            ));
        }

        // Unprotect existing non-reparse children so any child previously corrupted to an empty
        // `D:PAI` DACL inherits the parent's `SY:FA / BA:FA / BU:FRFX` ACEs.
        let empty_sddl_w = to_wide_null("D:");
        let mut empty_sd: *mut c_void = std::ptr::null_mut();
        if ConvertStringSecurityDescriptorToSecurityDescriptorW(
            empty_sddl_w.as_ptr(),
            SDDL_REVISION_1,
            &mut empty_sd,
            std::ptr::null_mut(),
        ) != 0
            && !empty_sd.is_null()
        {
            let _empty_guard = LocalFreeGuard(empty_sd);
            let mut empty_present: i32 = 0;
            let mut empty_dacl: *mut c_void = std::ptr::null_mut();
            let mut empty_defaulted: i32 = 0;
            if GetSecurityDescriptorDacl(
                empty_sd,
                &mut empty_present,
                &mut empty_dacl,
                &mut empty_defaulted,
            ) != 0
                && empty_present != 0
                && !empty_dacl.is_null()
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
        }
    }
    Ok(())
}

/// Loads and strictly validates service-mode environment overrides (`download_dir`, `proxy_url`,
/// and in `dev-telemetry` builds only: `dev_log_dir`, `channel`) from `cfg_path`.
pub(crate) fn load_service_env_overrides_from_path(cfg_path: &std::path::Path) {
    if path_is_reparse_point(cfg_path) {
        tracing::warn!(path = %cfg_path.display(), "Refusing to read host-service-env.json through reparse point");
        return;
    }
    let Ok(raw) = std::fs::read_to_string(cfg_path) else {
        return;
    };
    let Ok(val) = serde_json::from_str::<serde_json::Value>(&raw) else {
        return;
    };
    if std::env::var_os("QLINK_DOWNLOAD_DIR").is_none() {
        if let Some(s) = val.get("download_dir").and_then(|v| v.as_str()) {
            match validate_service_dir_path(s) {
                Ok(valid) => std::env::set_var("QLINK_DOWNLOAD_DIR", valid),
                Err(e) => tracing::warn!(error = %e, "Rejected invalid download_dir in host-service-env.json"),
            }
        }
    }
    if std::env::var_os("QLINK_PROXY_URL").is_none() {
        if let Some(s) = val.get("proxy_url").and_then(|v| v.as_str()) {
            match validate_service_proxy_url(s) {
                Ok(valid) => std::env::set_var("QLINK_PROXY_URL", valid),
                Err(e) => tracing::warn!(error = %e, "Rejected invalid proxy_url in host-service-env.json"),
            }
        }
    }
    #[cfg(feature = "dev-telemetry")]
    {
        if std::env::var_os("QLINK_DEV_LOG_DIR").is_none() {
            if let Some(s) = val.get("dev_log_dir").and_then(|v| v.as_str()) {
                match validate_service_dir_path(s) {
                    Ok(valid) => std::env::set_var("QLINK_DEV_LOG_DIR", valid),
                    Err(e) => tracing::warn!(error = %e, "Rejected invalid dev_log_dir in host-service-env.json"),
                }
            }
        }
        if std::env::var_os("QLINK_CHANNEL").is_none() {
            if let Some(s) = val.get("channel").and_then(|v| v.as_str()).map(str::trim) {
                if !s.is_empty()
                    && s.len() <= 32
                    && s.chars()
                        .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
                {
                    std::env::set_var("QLINK_CHANNEL", s);
                } else {
                    tracing::warn!("Rejected invalid channel in host-service-env.json");
                }
            }
        }
    }
}

/// Loads protected service-mode environment overrides without storing secrets in SCM `BINARY_PATH_NAME`.
/// When running as `LOCAL SYSTEM`, reads ONLY from `protected_service_env_path()` (`%ProgramData%\Qlink\host-service-env.json`)
/// and NEVER from user-writable `%LOCALAPPDATA%` alongside `identity.json`.
pub fn load_service_env_overrides(identity_path: &std::path::Path) {
    if is_running_as_system() {
        let protected = protected_service_env_path();
        load_service_env_overrides_from_path(&protected);
        return;
    }
    let Some(dir) = identity_path.parent() else {
        return;
    };
    let cfg_path = dir.join("host-service-env.json");
    load_service_env_overrides_from_path(&cfg_path);
}

#[cfg(windows)]
fn persist_protected_service_env(
    cli_download_dir: Option<&str>,
    cli_proxy_url: Option<&str>,
    identity_arg: Option<&str>,
    configured: bool,
) -> Result<()> {
    let dst_path = protected_service_env_path();
    if path_is_reparse_point(&dst_path) {
        return Err(anyhow!(
            "refusing to write protected service env through reparse point '{}'",
            dst_path.display()
        ));
    }

    if cli_download_dir.is_some() || cli_proxy_url.is_some() {
        let mut obj = serde_json::Map::new();
        if let Some(raw_dir) = cli_download_dir {
            let trimmed = raw_dir.trim();
            if !trimmed.is_empty() {
                let valid = validate_service_dir_path(trimmed)
                    .map_err(|e| anyhow!("invalid --service-download-dir: {e}"))?;
                obj.insert("download_dir".into(), serde_json::Value::String(valid));
            }
        }
        if let Some(raw_proxy) = cli_proxy_url {
            let trimmed = raw_proxy.trim();
            if !trimmed.is_empty() {
                let valid = validate_service_proxy_url(trimmed)
                    .map_err(|e| anyhow!("invalid --service-proxy-url: {e}"))?;
                obj.insert("proxy_url".into(), serde_json::Value::String(valid));
            }
        }
        let raw = serde_json::to_string_pretty(&serde_json::Value::Object(obj))?;
        std::fs::write(&dst_path, raw)
            .map_err(|e| anyhow!("write protected service env '{}': {e}", dst_path.display()))?;
        return Ok(());
    }

    // Fallback when Desktop wrote `host-service-env.json` alongside `--identity` before invoking
    // elevated `--install-service`: migrate ONLY strictly validated fields into ProgramData.
    if configured {
        if let Some(id_str) = identity_arg {
            if let Some(id_dir) = std::path::Path::new(id_str).parent() {
                let src_path = id_dir.join("host-service-env.json");
                if src_path.is_file() && !path_is_reparse_point(&src_path) {
                    let should_copy = match (
                        std::fs::metadata(&src_path).and_then(|m| m.modified()),
                        std::fs::metadata(&dst_path).and_then(|m| m.modified()),
                    ) {
                        (Ok(src_t), Ok(dst_t)) => src_t >= dst_t,
                        (_, Err(_)) => true,
                        _ => false,
                    };
                    if should_copy {
                        if let Ok(raw) = std::fs::read_to_string(&src_path) {
                            if let Ok(val) = serde_json::from_str::<serde_json::Value>(&raw) {
                                let mut obj = serde_json::Map::new();
                                if let Some(s) = val.get("download_dir").and_then(|v| v.as_str()) {
                                    if let Ok(valid) = validate_service_dir_path(s) {
                                        obj.insert(
                                            "download_dir".into(),
                                            serde_json::Value::String(valid),
                                        );
                                    }
                                }
                                if let Some(s) = val.get("proxy_url").and_then(|v| v.as_str()) {
                                    if let Ok(valid) = validate_service_proxy_url(s) {
                                        obj.insert(
                                            "proxy_url".into(),
                                            serde_json::Value::String(valid),
                                        );
                                    }
                                }
                                #[cfg(feature = "dev-telemetry")]
                                {
                                    if let Some(s) =
                                        val.get("dev_log_dir").and_then(|v| v.as_str())
                                    {
                                        if let Ok(valid) = validate_service_dir_path(s) {
                                            obj.insert(
                                                "dev_log_dir".into(),
                                                serde_json::Value::String(valid),
                                            );
                                        }
                                    }
                                    if let Some(s) =
                                        val.get("channel").and_then(|v| v.as_str()).map(str::trim)
                                    {
                                        if !s.is_empty()
                                            && s.len() <= 32
                                            && s.chars().all(|c| {
                                                c.is_ascii_alphanumeric() || c == '-' || c == '_'
                                            })
                                        {
                                            obj.insert(
                                                "channel".into(),
                                                serde_json::Value::String(s.to_string()),
                                            );
                                        }
                                    }
                                }
                                let serialized =
                                    serde_json::to_string_pretty(&serde_json::Value::Object(obj))?;
                                std::fs::write(&dst_path, serialized).map_err(|e| {
                                    anyhow!(
                                        "migrate protected service env '{}': {e}",
                                        dst_path.display()
                                    )
                                })?;
                            }
                        }
                    }
                }
            }
        }
    }
    Ok(())
}

/// Spawns a local Windows Named Pipe JSON-line control server (`\\.\pipe\QlinkHostControl`)
/// restricted to `LOCAL SYSTEM`, `Administrators`, and locally `Interactive` users (`IU`) so
/// `Qlink Desktop` can inspect/disconnect sessions even when Host runs under `QlinkHostService`.
/// Uses `FILE_FLAG_FIRST_PIPE_INSTANCE` on the initial instance to prevent local pre-squatting
/// and overlapped I/O with a 2000ms deadline + `CancelIoEx` to eliminate Slowloris DoS.
#[cfg(windows)]
pub fn spawn_control_pipe_server(
    handler: impl Fn(&str) -> String + Send + Sync + 'static,
) {
    use std::ffi::c_void;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::Arc;
    use std::time::{Duration, Instant};

    const PIPE_ACCESS_DUPLEX: u32 = 0x0000_0003;
    const FILE_FLAG_FIRST_PIPE_INSTANCE: u32 = 0x0008_0000;
    const FILE_FLAG_OVERLAPPED: u32 = 0x4000_0000;
    const PIPE_TYPE_BYTE: u32 = 0x0000_0000;
    const PIPE_READMODE_BYTE: u32 = 0x0000_0000;
    const PIPE_WAIT: u32 = 0x0000_0000;
    const PIPE_REJECT_REMOTE_CLIENTS: u32 = 0x0000_0008;
    const PIPE_UNLIMITED_INSTANCES: u32 = 255;
    const SDDL_REVISION_1: u32 = 1;
    const ERROR_ACCESS_DENIED: u32 = 5;
    const ERROR_PIPE_CONNECTED: u32 = 535;
    const ERROR_IO_PENDING: u32 = 997;
    const WAIT_OBJECT_0: u32 = 0;
    const INFINITE: u32 = 0xFFFF_FFFF;
    const INVALID_HANDLE_VALUE: isize = -1;
    const MAX_CONCURRENT_PIPE_CLIENTS: usize = 8;
    const PIPE_IO_TIMEOUT_MS: u32 = 2_000;

    #[repr(C)]
    struct SecurityAttributes {
        n_length: u32,
        lp_security_descriptor: *mut c_void,
        b_inherit_handle: i32,
    }

    #[repr(C)]
    #[derive(Default)]
    struct Overlapped {
        internal: usize,
        internal_high: usize,
        offset: u32,
        offset_high: u32,
        h_event: isize,
    }

    #[link(name = "advapi32")]
    extern "system" {
        fn ConvertStringSecurityDescriptorToSecurityDescriptorW(
            sddl: *const u16,
            revision: u32,
            sd: *mut *mut c_void,
            sd_size: *mut u32,
        ) -> i32;
    }
    #[link(name = "kernel32")]
    extern "system" {
        fn CreateNamedPipeW(
            name: *const u16,
            open_mode: u32,
            pipe_mode: u32,
            max_instances: u32,
            out_buf: u32,
            in_buf: u32,
            default_timeout: u32,
            sa: *const SecurityAttributes,
        ) -> isize;
        fn ConnectNamedPipe(handle: isize, overlapped: *mut Overlapped) -> i32;
        fn CreateEventW(
            sa: *const c_void,
            manual_reset: i32,
            initial_state: i32,
            name: *const u16,
        ) -> isize;
        fn ResetEvent(handle: isize) -> i32;
        fn WaitForSingleObject(handle: isize, ms: u32) -> u32;
        fn GetOverlappedResult(
            handle: isize,
            overlapped: *mut Overlapped,
            transferred: *mut u32,
            wait: i32,
        ) -> i32;
        fn CancelIoEx(handle: isize, overlapped: *const Overlapped) -> i32;
        fn ReadFile(
            handle: isize,
            buf: *mut u8,
            to_read: u32,
            read: *mut u32,
            overlapped: *mut Overlapped,
        ) -> i32;
        fn WriteFile(
            handle: isize,
            buf: *const u8,
            to_write: u32,
            written: *mut u32,
            overlapped: *mut Overlapped,
        ) -> i32;
        fn DisconnectNamedPipe(handle: isize) -> i32;
        fn CloseHandle(handle: isize) -> i32;
        fn LocalFree(hmem: *mut c_void) -> *mut c_void;
        fn GetLastError() -> u32;
    }

    struct ActiveClientGuard(Arc<AtomicUsize>);
    impl Drop for ActiveClientGuard {
        fn drop(&mut self) {
            self.0.fetch_sub(1, Ordering::AcqRel);
        }
    }

    struct EventHandleGuard(isize);
    impl Drop for EventHandleGuard {
        fn drop(&mut self) {
            if self.0 != 0 && self.0 != INVALID_HANDLE_VALUE {
                unsafe {
                    let _ = CloseHandle(self.0);
                }
            }
        }
    }

    struct PipeHandleGuard {
        handle: isize,
        force_disconnect: bool,
    }
    impl Drop for PipeHandleGuard {
        fn drop(&mut self) {
            if self.handle != 0 && self.handle != INVALID_HANDLE_VALUE {
                unsafe {
                    if self.force_disconnect {
                        let _ = DisconnectNamedPipe(self.handle);
                    }
                    let _ = CloseHandle(self.handle);
                }
            }
        }
    }

    unsafe fn wait_overlapped_with_timeout(
        h: isize,
        ov: &mut Overlapped,
        timeout_ms: u32,
    ) -> Option<usize> {
        if WaitForSingleObject(ov.h_event, timeout_ms) == WAIT_OBJECT_0 {
            let mut transferred = 0u32;
            if GetOverlappedResult(h, ov as *mut Overlapped, &mut transferred, 0) != 0 {
                return Some(transferred as usize);
            }
            return None;
        }
        // Cancel pending IRP and wait for completion BEFORE `ov` / caller buffer leave the stack!
        let _ = CancelIoEx(h, ov as *const Overlapped);
        let mut dummy = 0u32;
        let _ = GetOverlappedResult(h, ov as *mut Overlapped, &mut dummy, 1);
        None
    }

    unsafe fn read_overlapped_timeout(
        h: isize,
        ev: isize,
        buf: &mut [u8],
        timeout_ms: u32,
    ) -> Option<usize> {
        let _ = ResetEvent(ev);
        let mut ov = Overlapped {
            h_event: ev,
            ..Default::default()
        };
        let mut read = 0u32;
        let ok = ReadFile(
            h,
            buf.as_mut_ptr(),
            buf.len() as u32,
            &mut read,
            &mut ov as *mut Overlapped,
        ) != 0;
        if ok {
            return Some(read as usize);
        }
        if GetLastError() != ERROR_IO_PENDING {
            return None;
        }
        wait_overlapped_with_timeout(h, &mut ov, timeout_ms)
    }

    unsafe fn write_overlapped_timeout(
        h: isize,
        ev: isize,
        data: &[u8],
        timeout_ms: u32,
    ) -> Option<usize> {
        let _ = ResetEvent(ev);
        let mut ov = Overlapped {
            h_event: ev,
            ..Default::default()
        };
        let mut written = 0u32;
        let ok = WriteFile(
            h,
            data.as_ptr(),
            data.len() as u32,
            &mut written,
            &mut ov as *mut Overlapped,
        ) != 0;
        if ok {
            return Some(written as usize);
        }
        if GetLastError() != ERROR_IO_PENDING {
            return None;
        }
        wait_overlapped_with_timeout(h, &mut ov, timeout_ms)
    }

    let handler = Arc::new(handler);
    let active_clients = Arc::new(AtomicUsize::new(0));

    let _ = std::thread::Builder::new()
        .name("qlink-host-control-pipe".into())
        .spawn(move || {
            let pipe_w = to_wide_null(CONTROL_PIPE_NAME);
            // Allow LocalSystem (SY), Administrators (BA), and locally logged-in Interactive User (IU) only.
            let sddl_w = to_wide_null("D:(A;;GA;;;SY)(A;;GA;;;BA)(A;;GRGW;;;IU)");
            let mut sd: *mut c_void = std::ptr::null_mut();
            let has_sd = unsafe {
                ConvertStringSecurityDescriptorToSecurityDescriptorW(
                    sddl_w.as_ptr(),
                    SDDL_REVISION_1,
                    &mut sd,
                    std::ptr::null_mut(),
                ) != 0
                    && !sd.is_null()
            };
            if !has_sd {
                tracing::error!("Failed to build SDDL for QlinkHostControl pipe; refusing to expose unprotected pipe");
                return;
            }
            let sa = SecurityAttributes {
                n_length: std::mem::size_of::<SecurityAttributes>() as u32,
                lp_security_descriptor: sd,
                b_inherit_handle: 0,
            };

            let mut first_instance = true;
            loop {
                let open_mode = PIPE_ACCESS_DUPLEX
                    | FILE_FLAG_OVERLAPPED
                    | if first_instance {
                        FILE_FLAG_FIRST_PIPE_INSTANCE
                    } else {
                        0
                    };
                let h = unsafe {
                    CreateNamedPipeW(
                        pipe_w.as_ptr(),
                        open_mode,
                        PIPE_TYPE_BYTE
                            | PIPE_READMODE_BYTE
                            | PIPE_WAIT
                            | PIPE_REJECT_REMOTE_CLIENTS,
                        PIPE_UNLIMITED_INSTANCES,
                        64 * 1024,
                        8 * 1024,
                        PIPE_IO_TIMEOUT_MS,
                        &sa,
                    )
                };
                if h == INVALID_HANDLE_VALUE || h == 0 {
                    let err = unsafe { GetLastError() };
                    if first_instance && err == ERROR_ACCESS_DENIED {
                        tracing::warn!(
                            "CreateNamedPipeW(FILE_FLAG_FIRST_PIPE_INSTANCE) denied on QlinkHostControl (existing instance or pre-squat detected); retrying"
                        );
                    }
                    std::thread::sleep(Duration::from_millis(500));
                    continue;
                }
                first_instance = false;

                let mut pipe_guard = PipeHandleGuard {
                    handle: h,
                    force_disconnect: true,
                };
                let connect_ev = unsafe { CreateEventW(std::ptr::null(), 1, 0, std::ptr::null()) };
                if connect_ev == 0 || connect_ev == INVALID_HANDLE_VALUE {
                    continue;
                }
                let _connect_ev_guard = EventHandleGuard(connect_ev);
                let mut conn_ov = Overlapped {
                    h_event: connect_ev,
                    ..Default::default()
                };
                let connected = unsafe {
                    if ConnectNamedPipe(h, &mut conn_ov as *mut Overlapped) != 0 {
                        true
                    } else {
                        match GetLastError() {
                            ERROR_PIPE_CONNECTED => true,
                            ERROR_IO_PENDING => {
                                if WaitForSingleObject(connect_ev, INFINITE) == WAIT_OBJECT_0 {
                                    let mut transferred = 0u32;
                                    GetOverlappedResult(
                                        h,
                                        &mut conn_ov as *mut Overlapped,
                                        &mut transferred,
                                        0,
                                    ) != 0
                                } else {
                                    let _ = CancelIoEx(h, &conn_ov as *const Overlapped);
                                    let mut dummy = 0u32;
                                    let _ = GetOverlappedResult(
                                        h,
                                        &mut conn_ov as *mut Overlapped,
                                        &mut dummy,
                                        1,
                                    );
                                    false
                                }
                            }
                            _ => false,
                        }
                    }
                };
                if !connected {
                    pipe_guard.force_disconnect = false;
                    continue;
                }

                // Cap concurrent client worker threads to prevent DoS while keeping accept loop non-blocking.
                let prev = active_clients.fetch_add(1, Ordering::AcqRel);
                if prev >= MAX_CONCURRENT_PIPE_CLIENTS {
                    active_clients.fetch_sub(1, Ordering::AcqRel);
                    continue;
                }

                let handler_clone = Arc::clone(&handler);
                let guard = ActiveClientGuard(Arc::clone(&active_clients));
                let _ = std::thread::Builder::new()
                    .name("qlink-pipe-client".into())
                    .spawn(move || {
                        let _active_guard = guard;
                        let mut pipe_guard = pipe_guard;
                        let io_ev =
                            unsafe { CreateEventW(std::ptr::null(), 1, 0, std::ptr::null()) };
                        if io_ev == 0 || io_ev == INVALID_HANDLE_VALUE {
                            return;
                        }
                        let _io_ev_guard = EventHandleGuard(io_ev);

                        let read_deadline = Instant::now() + Duration::from_millis(u64::from(PIPE_IO_TIMEOUT_MS));
                        let mut req = Vec::with_capacity(512);
                        let mut chunk = [0u8; 1024];
                        let mut read_timed_out = false;
                        loop {
                            let rem = read_deadline.saturating_duration_since(Instant::now());
                            if rem.is_zero() {
                                read_timed_out = true;
                                break;
                            }
                            let timeout_ms = rem.as_millis().min(u128::from(PIPE_IO_TIMEOUT_MS)) as u32;
                            let Some(n) = (unsafe {
                                read_overlapped_timeout(
                                    pipe_guard.handle,
                                    io_ev,
                                    &mut chunk,
                                    timeout_ms.max(1),
                                )
                            }) else {
                                read_timed_out = true;
                                break;
                            };
                            if n == 0 {
                                break;
                            }
                            req.extend_from_slice(&chunk[..n]);
                            if req.contains(&b'\n') || req.len() >= 16 * 1024 {
                                break;
                            }
                        }
                        if read_timed_out && !req.contains(&b'\n') {
                            return;
                        }
                        if let Ok(text) = std::str::from_utf8(&req) {
                            let line = text.lines().next().unwrap_or("").trim();
                            if !line.is_empty() {
                                let mut resp = handler_clone(line);
                                if !resp.ends_with('\n') {
                                    resp.push('\n');
                                }
                                let bytes = resp.as_bytes();
                                let write_deadline = Instant::now()
                                    + Duration::from_millis(u64::from(PIPE_IO_TIMEOUT_MS));
                                let mut offset = 0usize;
                                let mut write_ok = true;
                                while offset < bytes.len() {
                                    let rem =
                                        write_deadline.saturating_duration_since(Instant::now());
                                    if rem.is_zero() {
                                        write_ok = false;
                                        break;
                                    }
                                    let timeout_ms =
                                        rem.as_millis().min(u128::from(PIPE_IO_TIMEOUT_MS)) as u32;
                                    let Some(written) = (unsafe {
                                        write_overlapped_timeout(
                                            pipe_guard.handle,
                                            io_ev,
                                            &bytes[offset..],
                                            timeout_ms.max(1),
                                        )
                                    }) else {
                                        write_ok = false;
                                        break;
                                    };
                                    if written == 0 {
                                        write_ok = false;
                                        break;
                                    }
                                    offset += written;
                                }
                                if write_ok {
                                    // Avoid DisconnectNamedPipe discarding unread buffered reply on clean clients;
                                    // CloseHandle lets client finish reading without blocking the server.
                                    pipe_guard.force_disconnect = false;
                                }
                            }
                        }
                    });
            }
            #[allow(unreachable_code)]
            if !sd.is_null() {
                unsafe {
                    let _ = LocalFree(sd);
                }
            }
        });
}

/// Installs (or updates) and starts `QlinkHostService` running as `LOCAL SYSTEM`.
#[cfg(windows)]
pub fn install_and_start_service(extra_args: &[String]) -> Result<()> {
    use windows::core::PCWSTR;
    use windows::Win32::System::Services::*;

    let exe = std::env::current_exe().map_err(|e| anyhow!("resolve current_exe: {e}"))?;
    let exe_str = exe.to_string_lossy();

    // Extract `--service-download-dir`, `--service-proxy-url`, and `--identity` while stripping
    // service-env flags so secrets (e.g. proxy credentials) are NEVER written into SCM BINARY_PATH_NAME.
    let mut cli_download_dir: Option<String> = None;
    let mut cli_proxy_url: Option<String> = None;
    let mut cli_identity: Option<String> = None;
    let mut filtered_args: Vec<String> = Vec::with_capacity(extra_args.len());
    let mut idx = 0usize;
    while idx < extra_args.len() {
        let arg = &extra_args[idx];
        if arg == "--install-service" || arg == "--uninstall-service" || arg == "--service" {
            idx += 1;
            continue;
        }
        if arg == "--service-download-dir" {
            if let Some(val) = extra_args.get(idx + 1) {
                cli_download_dir = Some(val.clone());
                idx += 2;
                continue;
            }
            idx += 1;
            continue;
        }
        if let Some(val) = arg.strip_prefix("--service-download-dir=") {
            cli_download_dir = Some(val.to_string());
            idx += 1;
            continue;
        }
        if arg == "--service-proxy-url" {
            if let Some(val) = extra_args.get(idx + 1) {
                cli_proxy_url = Some(val.clone());
                idx += 2;
                continue;
            }
            idx += 1;
            continue;
        }
        if let Some(val) = arg.strip_prefix("--service-proxy-url=") {
            cli_proxy_url = Some(val.to_string());
            idx += 1;
            continue;
        }
        if arg == "--identity" {
            if let Some(val) = extra_args.get(idx + 1) {
                cli_identity = Some(val.clone());
            }
        } else if let Some(val) = arg.strip_prefix("--identity=") {
            cli_identity = Some(val.to_string());
        }
        filtered_args.push(arg.clone());
        idx += 1;
    }

    // Fail-closed C1/C2 hardening BEFORE registering or starting the LOCAL SYSTEM service:
    // 1. Lock the executable's parent `bin\` directory (when not a root/system dir) to admin/SYSTEM write only.
    if let Some(bin_dir) = exe.parent() {
        if !is_root_or_system_dir(bin_dir) {
            harden_directory_admin_only_write_dacl(bin_dir).map_err(|e| {
                anyhow!(
                    "failed to harden Host binary directory '{}' before installing SYSTEM service: {e}",
                    bin_dir.display()
                )
            })?;
        }
    }
    // 2. Create & lock `%ProgramData%\Qlink` to admin/SYSTEM write only, then persist validated env overrides.
    let protected_env_path = protected_service_env_path();
    let protected_dir = protected_env_path
        .parent()
        .ok_or_else(|| anyhow!("invalid protected service env path"))?;
    std::fs::create_dir_all(protected_dir).map_err(|e| {
        anyhow!(
            "failed to create protected ProgramData dir '{}': {e}",
            protected_dir.display()
        )
    })?;
    harden_directory_admin_only_write_dacl(protected_dir).map_err(|e| {
        anyhow!(
            "failed to harden protected ProgramData dir '{}' before installing SYSTEM service: {e}",
            protected_dir.display()
        )
    })?;

    let build_cmd_line = |svc_args: &[String]| -> String {
        let mut cmd_line = format!("{} --service", quote_win32_always(&exe_str));
        for arg in svc_args {
            if arg != "--install-service" && arg != "--uninstall-service" && arg != "--service" {
                cmd_line.push(' ');
                cmd_line.push_str(&quote_win32_arg(arg));
            }
        }
        cmd_line
    };

    let machine_id_path = canonical_machine_identity_path();
    let deps_w = to_wide_multi_sz(SERVICE_BOOT_DEPENDENCIES);
    let svc_name_w = to_wide_null(SERVICE_NAME);
    let disp_name_w = to_wide_null(SERVICE_DISPLAY_NAME);
    let mut desc_w = to_wide_null(SERVICE_DESCRIPTION);

    let caller_supplied_hub = filtered_args
        .iter()
        .any(|a| a == "--hub-url" || a.starts_with("--hub-url="));
    // Track whether the caller explicitly supplied `--identity <user_path>` (so Desktop's canonical
    // device_id wins during migration into `%ProgramData%\Qlink\host-identity.json`).
    let caller_supplied_identity = cli_identity
        .as_deref()
        .map(std::path::PathBuf::from)
        .filter(|p| !is_path_equal(p, &machine_id_path));

    let (mut effective_args, mut identity_src_hint) =
        rewrite_args_for_machine_identity(&filtered_args, &machine_id_path);
    let mut prefer_src_identity = caller_supplied_identity.is_some();

    unsafe {
        let scm = OpenSCManagerW(PCWSTR::null(), PCWSTR::null(), SC_MANAGER_ALL_ACCESS)
            .map_err(|e| anyhow!("OpenSCManagerW failed (run as Administrator): {e}"))?;

        let existing_svc = OpenServiceW(scm, PCWSTR(svc_name_w.as_ptr()), SERVICE_ALL_ACCESS).ok();

        // On bare installer upgrade (`!caller_supplied_hub`), preserve existing configured SCM args
        // (hub-url, assist-code, quality flags, etc.) while still migrating `--identity` to the
        // canonical machine-level `C:\ProgramData\Qlink\host-identity.json`.
        if !caller_supplied_hub {
            if let Some(existing) = existing_svc {
                let mut needed = 0u32;
                let _ = QueryServiceConfigW(existing, None, 0, &mut needed);
                let min_size = std::mem::size_of::<QUERY_SERVICE_CONFIGW>();
                if (needed as usize) >= min_size && needed <= 65_536 {
                    let words = (needed as usize).div_ceil(std::mem::size_of::<u64>());
                    let mut cfg_buf = vec![0u64; words];
                    let buf_bytes = (words * std::mem::size_of::<u64>()) as u32;
                    if QueryServiceConfigW(
                        existing,
                        Some(cfg_buf.as_mut_ptr() as *mut QUERY_SERVICE_CONFIGW),
                        buf_bytes,
                        &mut needed,
                    )
                    .is_ok()
                        && (needed as usize) >= min_size
                    {
                        let cfg = &*(cfg_buf.as_ptr() as *const QUERY_SERVICE_CONFIGW);
                        if !cfg.lpBinaryPathName.is_null() {
                            let mut len = 0usize;
                            while *cfg.lpBinaryPathName.0.add(len) != 0 && len < 8192 {
                                len += 1;
                            }
                            let existing_bin = String::from_utf16_lossy(
                                std::slice::from_raw_parts(cfg.lpBinaryPathName.0, len),
                            );
                            if let Some(preserved) = preserve_upgrade_service_args(&existing_bin) {
                                let (rewritten, old_id_hint) = rewrite_args_for_machine_identity(
                                    &preserved,
                                    &machine_id_path,
                                );
                                effective_args = rewritten;
                                if identity_src_hint.is_none() {
                                    identity_src_hint = old_id_hint;
                                    prefer_src_identity = false;
                                }
                            }
                        }
                    }
                }
            }
        }

        // If no explicit identity hint was supplied and machine identity does not exist yet,
        // probe standard user-profile `host-identity.json` (both `Qlink` & `QlinkDev`, and all
        // `C:\Users\*` profiles for SYSTEM/UAC installs) so upgrades preserve existing device_id.
        if identity_src_hint.is_none() {
            let appdata = std::env::var_os("APPDATA")
                .filter(|v| !v.is_empty())
                .map(std::path::PathBuf::from);
            let users_root = std::env::var_os("SystemDrive")
                .filter(|v| !v.is_empty())
                .map(|drv| std::path::PathBuf::from(drv).join("Users"))
                .unwrap_or_else(|| std::path::PathBuf::from(r"C:\Users"));
            if let Some(candidate) =
                discover_existing_user_identity_path(appdata.as_deref(), Some(users_root.as_path()))
            {
                identity_src_hint = Some(candidate);
                prefer_src_identity = false;
            }
        }

        // Atomically mirror canonical identity into `%ProgramData%\Qlink\host-identity.json`.
        if let Err(e) = mirror_identity_to_machine_path(
            identity_src_hint.as_deref(),
            &machine_id_path,
            prefer_src_identity,
        ) {
            tracing::warn!(error = %e, "Failed to mirror user identity into ProgramData; continuing with machine identity path");
        }
        // Always persist protected service env overrides (checking old identity dir if migrating).
        let env_migrate_hint = cli_identity
            .as_deref()
            .or_else(|| identity_src_hint.as_deref().and_then(|p| p.to_str()));
        if let Err(e) = persist_protected_service_env(
            cli_download_dir.as_deref(),
            cli_proxy_url.as_deref(),
            env_migrate_hint,
            true,
        ) {
            if let Some(existing) = existing_svc {
                let _ = CloseServiceHandle(existing);
            }
            let _ = CloseServiceHandle(scm);
            return Err(e);
        }
        // Ensure newly mirrored `host-identity.json` inherits `ProgramData\Qlink` `FRFX` ACLs.
        let _ = harden_directory_admin_only_write_dacl(protected_dir);

        let cmd_line = build_cmd_line(&effective_args);
        let bin_path_w = to_wide_null(&cmd_line);
        // Never degrade QlinkHostService to SERVICE_DEMAND_START: a Hub URL is always resolved
        // (caller `--hub-url`, preserved SCM `--hub-url`, or `DEFAULT_HUB_WS_URL`), guaranteeing
        // pre-login automatic boot startup.
        let configured = true;
        let start_type = SERVICE_AUTO_START;

        let svc = match existing_svc {
            Some(existing) => {
                // Stop any currently running/starting service reliably before updating config so
                // StartServiceW restarts the worker with the new binary/arguments cleanly.
                let mut cur_st = SERVICE_STATUS::default();
                if QueryServiceStatus(existing, &mut cur_st).is_ok() {
                    // If currently START_PENDING, wait up to 10s for it to leave START_PENDING
                    // before issuing SERVICE_CONTROL_STOP (SCM rejects STOP during START_PENDING).
                    if cur_st.dwCurrentState == SERVICE_START_PENDING {
                        for _ in 0..50 {
                            std::thread::sleep(std::time::Duration::from_millis(200));
                            if QueryServiceStatus(existing, &mut cur_st).is_ok()
                                && cur_st.dwCurrentState != SERVICE_START_PENDING
                            {
                                break;
                            }
                        }
                        if cur_st.dwCurrentState == SERVICE_START_PENDING {
                            let _ = CloseServiceHandle(existing);
                            let _ = CloseServiceHandle(scm);
                            return Err(anyhow!(
                                "Existing QlinkHostService remained in SERVICE_START_PENDING for 10s; refusing to reconfigure"
                            ));
                        }
                    }

                    if cur_st.dwCurrentState != SERVICE_STOPPED {
                        if cur_st.dwCurrentState != SERVICE_STOP_PENDING {
                            let mut stop_st = SERVICE_STATUS::default();
                            let _ = ControlService(existing, SERVICE_CONTROL_STOP, &mut stop_st);
                        }
                        let mut stopped = false;
                        let mut last_state = cur_st.dwCurrentState;
                        for _ in 0..50 {
                            let mut poll_st = SERVICE_STATUS::default();
                            if QueryServiceStatus(existing, &mut poll_st).is_ok() {
                                last_state = poll_st.dwCurrentState;
                                if poll_st.dwCurrentState == SERVICE_STOPPED {
                                    stopped = true;
                                    break;
                                }
                            }
                            std::thread::sleep(std::time::Duration::from_millis(200));
                        }
                        if !stopped {
                            let _ = CloseServiceHandle(existing);
                            let _ = CloseServiceHandle(scm);
                            return Err(anyhow!(
                                "Existing QlinkHostService did not reach SERVICE_STOPPED within 10s (last_state={}); refusing to reconfigure running service",
                                last_state.0
                            ));
                        }
                    }
                }

                if let Err(e) = ChangeServiceConfigW(
                    existing,
                    SERVICE_WIN32_OWN_PROCESS,
                    start_type,
                    SERVICE_ERROR_NORMAL,
                    PCWSTR(bin_path_w.as_ptr()),
                    PCWSTR::null(),
                    None,
                    PCWSTR(deps_w.as_ptr()),
                    PCWSTR::null(),
                    PCWSTR::null(),
                    PCWSTR(disp_name_w.as_ptr()),
                ) {
                    let _ = CloseServiceHandle(existing);
                    let _ = CloseServiceHandle(scm);
                    return Err(anyhow!("ChangeServiceConfigW failed: {e}"));
                }
                existing
            }
            None => CreateServiceW(
                scm,
                PCWSTR(svc_name_w.as_ptr()),
                PCWSTR(disp_name_w.as_ptr()),
                SERVICE_ALL_ACCESS,
                SERVICE_WIN32_OWN_PROCESS,
                start_type,
                SERVICE_ERROR_NORMAL,
                PCWSTR(bin_path_w.as_ptr()),
                PCWSTR::null(),
                None,
                PCWSTR(deps_w.as_ptr()),
                PCWSTR::null(), // LocalSystem
                PCWSTR::null(),
            )
            .map_err(|e| {
                let _ = CloseServiceHandle(scm);
                anyhow!("CreateServiceW failed: {e}")
            })?,
        };

        let mut sd = SERVICE_DESCRIPTIONW {
            lpDescription: windows::core::PWSTR(desc_w.as_mut_ptr()),
        };
        let _ = ChangeServiceConfig2W(
            svc,
            SERVICE_CONFIG_DESCRIPTION,
            Some(&mut sd as *mut _ as *const _),
        );

        // Configure 3-tier infinite SCM failure auto-restart (3s -> 5s -> 10s, reset 3600s)
        // and apply failure actions even on non-crash non-zero exits.
        let mut actions = [
            SC_ACTION {
                Type: SC_ACTION_RESTART,
                Delay: 3_000,
            },
            SC_ACTION {
                Type: SC_ACTION_RESTART,
                Delay: 5_000,
            },
            SC_ACTION {
                Type: SC_ACTION_RESTART,
                Delay: 10_000,
            },
        ];
        let mut failure_actions = SERVICE_FAILURE_ACTIONSW {
            dwResetPeriod: 3_600,
            lpRebootMsg: windows::core::PWSTR::null(),
            lpCommand: windows::core::PWSTR::null(),
            cActions: actions.len() as u32,
            lpsaActions: actions.as_mut_ptr(),
        };
        if let Err(e) = ChangeServiceConfig2W(
            svc,
            SERVICE_CONFIG_FAILURE_ACTIONS,
            Some(&mut failure_actions as *mut _ as *const _),
        ) {
            tracing::warn!(error = %e, "Failed to configure SCM failure recovery actions");
        }
        let mut failure_flag = SERVICE_FAILURE_ACTIONS_FLAG {
            fFailureActionsOnNonCrashFailures: windows::Win32::Foundation::BOOL(1),
        };
        if let Err(e) = ChangeServiceConfig2W(
            svc,
            SERVICE_CONFIG_FAILURE_ACTIONS_FLAG,
            Some(&mut failure_flag as *mut _ as *const _),
        ) {
            tracing::warn!(error = %e, "Failed to set SERVICE_CONFIG_FAILURE_ACTIONS_FLAG");
        }

        if let Err(e) = ensure_software_sas_policy() {
            tracing::warn!(error = %e, "Failed to set SoftwareSASGeneration policy (Ctrl+Alt+Del SAS may require manual policy)");
        }
        ensure_firewall_rules(&exe);

        if configured {
            if let Err(e) = StartServiceW(svc, None) {
                let _ = CloseServiceHandle(svc);
                let _ = CloseServiceHandle(scm);
                return Err(anyhow!("StartServiceW failed: {e}"));
            }
            let mut running = false;
            let mut last_state = SERVICE_STOPPED;
            for _ in 0..25 {
                let mut st = SERVICE_STATUS::default();
                if QueryServiceStatus(svc, &mut st).is_ok() {
                    last_state = st.dwCurrentState;
                    if st.dwCurrentState == SERVICE_RUNNING {
                        running = true;
                        break;
                    }
                    if st.dwCurrentState == SERVICE_STOPPED {
                        break;
                    }
                }
                std::thread::sleep(std::time::Duration::from_millis(200));
            }
            if !running {
                let _ = CloseServiceHandle(svc);
                let _ = CloseServiceHandle(scm);
                return Err(anyhow!(
                    "QlinkHostService did not reach RUNNING state within 5s (last_state={})",
                    last_state.0
                ));
            }
        }
        let _ = CloseServiceHandle(svc);
        let _ = CloseServiceHandle(scm);
        tracing::info!(service = SERVICE_NAME, configured, bin = %cmd_line, "Configured QlinkHostService (LOCAL SYSTEM, AUTO_START + boot deps + failure recovery)");
    }
    Ok(())
}

/// Stops and removes `QlinkHostService`.
#[cfg(windows)]
pub fn uninstall_service() -> Result<()> {
    use windows::core::PCWSTR;
    use windows::Win32::System::Services::*;

    let svc_name_w = to_wide_null(SERVICE_NAME);
    unsafe {
        let scm = OpenSCManagerW(PCWSTR::null(), PCWSTR::null(), SC_MANAGER_ALL_ACCESS)
            .map_err(|e| anyhow!("OpenSCManagerW failed (run as Administrator): {e}"))?;
        if let Ok(svc) = OpenServiceW(scm, PCWSTR(svc_name_w.as_ptr()), SERVICE_ALL_ACCESS) {
            let mut status = SERVICE_STATUS::default();
            let _ = ControlService(svc, SERVICE_CONTROL_STOP, &mut status);
            std::thread::sleep(std::time::Duration::from_millis(500));
            let _ = DeleteService(svc);
            let _ = CloseServiceHandle(svc);
        }
        let _ = CloseServiceHandle(scm);
    }
    tracing::info!(service = SERVICE_NAME, "Uninstalled QlinkHostService");
    Ok(())
}

/// Queries whether `QlinkHostService` is currently installed and running.
#[cfg(windows)]
pub fn query_service_running() -> bool {
    use windows::core::PCWSTR;
    use windows::Win32::System::Services::*;
    let svc_name_w = to_wide_null(SERVICE_NAME);
    unsafe {
        let Ok(scm) = OpenSCManagerW(PCWSTR::null(), PCWSTR::null(), SC_MANAGER_CONNECT) else {
            return false;
        };
        let running = match OpenServiceW(scm, PCWSTR(svc_name_w.as_ptr()), SERVICE_QUERY_STATUS) {
            Ok(svc) => {
                let mut st = SERVICE_STATUS::default();
                let ok = QueryServiceStatus(svc, &mut st).is_ok()
                    && st.dwCurrentState == SERVICE_RUNNING;
                let _ = CloseServiceHandle(svc);
                ok
            }
            Err(_) => false,
        };
        let _ = CloseServiceHandle(scm);
        running
    }
}

#[cfg(windows)]
mod scm_runtime {
    use super::*;
    use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
    use std::sync::Mutex;
    use std::time::Duration;
    use windows::core::{PCWSTR, PWSTR};
    use windows::Win32::Foundation::{CloseHandle, HANDLE, WAIT_OBJECT_0};
    use windows::Win32::Security::{
        DuplicateTokenEx, SecurityImpersonation, SetTokenInformation, TokenPrimary,
        TokenSessionId, TOKEN_ALL_ACCESS,
    };
    use windows::Win32::System::RemoteDesktop::WTSGetActiveConsoleSessionId;
    use windows::Win32::System::Services::*;
    use windows::Win32::System::Threading::{
        CreateProcessAsUserW, GetCurrentProcess, OpenProcessToken, TerminateProcess,
        WaitForSingleObject, CREATE_NO_WINDOW, PROCESS_INFORMATION, STARTUPINFOW,
    };

    static STOP_FLAG: AtomicBool = AtomicBool::new(false);
    static SESSION_BUMP: AtomicU32 = AtomicU32::new(0);
    static POWER_WAKE_BUMP: AtomicU32 = AtomicU32::new(0);
    static STATUS_HANDLE: Mutex<isize> = Mutex::new(0);
    static FORWARD_ARGS: Mutex<Vec<String>> = Mutex::new(Vec::new());

    fn append_service_boot_log(msg: &str) {
        use std::io::Write;
        let path = service_boot_log_path();
        if let Some(parent) = path.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        if let Ok(meta) = std::fs::metadata(&path) {
            if meta.len() > 256 * 1024 {
                let _ = std::fs::write(&path, b"");
            }
        }
        let ts = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_secs())
            .unwrap_or(0);
        if let Ok(mut f) = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(&path)
        {
            let _ = writeln!(f, "[{ts}] {msg}");
        }
    }

    fn set_service_state(state: SERVICE_STATUS_CURRENT_STATE, wait_hint_ms: u32) {
        let raw = *STATUS_HANDLE.lock().unwrap_or_else(|e| e.into_inner());
        if raw == 0 {
            return;
        }
        let handle = SERVICE_STATUS_HANDLE(raw as *mut _);
        let controls = if state == SERVICE_RUNNING {
            SERVICE_ACCEPT_STOP
                | SERVICE_ACCEPT_SHUTDOWN
                | SERVICE_ACCEPT_SESSIONCHANGE
                | SERVICE_ACCEPT_POWEREVENT
        } else {
            0
        };
        let status = SERVICE_STATUS {
            dwServiceType: SERVICE_WIN32_OWN_PROCESS,
            dwCurrentState: state,
            dwControlsAccepted: controls,
            dwWin32ExitCode: 0,
            dwServiceSpecificExitCode: 0,
            dwCheckPoint: 0,
            dwWaitHint: wait_hint_ms,
        };
        unsafe {
            let _ = SetServiceStatus(handle, &status);
        }
    }

    unsafe extern "system" fn service_ctrl_handler(
        control: u32,
        event_type: u32,
        _event_data: *mut std::ffi::c_void,
        _context: *mut std::ffi::c_void,
    ) -> u32 {
        const WTS_CONSOLE_CONNECT: u32 = 0x1;
        const WTS_SESSION_LOGON: u32 = 0x5;
        const WTS_SESSION_LOCK: u32 = 0x7;
        const WTS_SESSION_UNLOCK: u32 = 0x8;
        match control {
            SERVICE_CONTROL_STOP | SERVICE_CONTROL_SHUTDOWN => {
                STOP_FLAG.store(true, Ordering::Release);
                append_service_boot_log(&format!("ctrl stop/shutdown ({control})"));
                set_service_state(SERVICE_STOP_PENDING, 3000);
                0
            }
            SERVICE_CONTROL_SESSIONCHANGE => {
                let label = match event_type {
                    WTS_CONSOLE_CONNECT => "WTS_CONSOLE_CONNECT",
                    WTS_SESSION_LOGON => "WTS_SESSION_LOGON",
                    WTS_SESSION_LOCK => "WTS_SESSION_LOCK",
                    WTS_SESSION_UNLOCK => "WTS_SESSION_UNLOCK",
                    _ => "WTS_OTHER",
                };
                append_service_boot_log(&format!(
                    "session_change event={label}({event_type})"
                ));
                SESSION_BUMP.fetch_add(1, Ordering::AcqRel);
                0
            }
            SERVICE_CONTROL_POWEREVENT => {
                append_service_boot_log(&format!("power_event type={event_type}"));
                POWER_WAKE_BUMP.fetch_add(1, Ordering::AcqRel);
                SESSION_BUMP.fetch_add(1, Ordering::AcqRel);
                0
            }
            SERVICE_CONTROL_INTERROGATE => 0,
            _ => 120, // ERROR_CALL_NOT_IMPLEMENTED
        }
    }

    fn spawn_child_in_session(session_id: u32) -> Result<HANDLE> {
        let exe = std::env::current_exe().map_err(|e| anyhow!("current_exe: {e}"))?;
        let extra = FORWARD_ARGS.lock().unwrap_or_else(|e| e.into_inner()).clone();
        let machine_id_path = canonical_machine_identity_path();
        let mut cmd = quote_win32_always(&exe.to_string_lossy());
        for a in build_session_child_args(&extra, &machine_id_path) {
            cmd.push(' ');
            cmd.push_str(&quote_win32_arg(&a));
        }

        unsafe {
            let mut my_token = HANDLE::default();
            OpenProcessToken(GetCurrentProcess(), TOKEN_ALL_ACCESS, &mut my_token)
                .map_err(|e| anyhow!("OpenProcessToken: {e}"))?;
            let mut dup_token = HANDLE::default();
            let dup_res = DuplicateTokenEx(
                my_token,
                TOKEN_ALL_ACCESS,
                None,
                SecurityImpersonation,
                TokenPrimary,
                &mut dup_token,
            );
            let _ = CloseHandle(my_token);
            dup_res.map_err(|e| anyhow!("DuplicateTokenEx: {e}"))?;

            let sid = session_id;
            if let Err(e) = SetTokenInformation(
                dup_token,
                TokenSessionId,
                &sid as *const u32 as *const std::ffi::c_void,
                std::mem::size_of::<u32>() as u32,
            ) {
                let _ = CloseHandle(dup_token);
                return Err(anyhow!("SetTokenInformation(TokenSessionId={sid}): {e}"));
            }

            // Pre-login Winlogon robustness: at boot before any user logs on, `winsta0\default`
            // may not yet be accessible; fall back cleanly to `winsta0\winlogon` and then `""`
            // (null lpDesktop so worker threads attach dynamically via `OpenInputDesktop`).
            let desktops = ["winsta0\\default", "winsta0\\winlogon", ""];
            let mut last_err = anyhow!("no desktop candidates attempted");
            for desktop in desktops {
                let mut cmd_w = to_wide_null(&cmd);
                let mut desktop_w = if desktop.is_empty() {
                    Vec::new()
                } else {
                    to_wide_null(desktop)
                };
                let mut si = STARTUPINFOW {
                    cb: std::mem::size_of::<STARTUPINFOW>() as u32,
                    lpDesktop: if desktop_w.is_empty() {
                        PWSTR::null()
                    } else {
                        PWSTR(desktop_w.as_mut_ptr())
                    },
                    ..Default::default()
                };
                let mut pi = PROCESS_INFORMATION::default();
                match CreateProcessAsUserW(
                    dup_token,
                    PCWSTR::null(),
                    PWSTR(cmd_w.as_mut_ptr()),
                    None,
                    None,
                    false,
                    CREATE_NO_WINDOW,
                    None,
                    PCWSTR::null(),
                    &mut si,
                    &mut pi,
                ) {
                    Ok(()) => {
                        let _ = CloseHandle(dup_token);
                        let _ = CloseHandle(pi.hThread);
                        let desk_label = if desktop.is_empty() { "<dynamic>" } else { desktop };
                        append_service_boot_log(&format!(
                            "spawned worker pid={} session={sid} desktop={desk_label}",
                            pi.dwProcessId
                        ));
                        return Ok(pi.hProcess);
                    }
                    Err(e) => {
                        let desk_label = if desktop.is_empty() { "<dynamic>" } else { desktop };
                        append_service_boot_log(&format!(
                            "spawn failed session={sid} desktop={desk_label}: {e}"
                        ));
                        last_err = anyhow!(
                            "CreateProcessAsUserW(session={sid}, desktop={desk_label}): {e}"
                        );
                    }
                }
            }
            let _ = CloseHandle(dup_token);
            Err(last_err)
        }
    }

    unsafe extern "system" fn service_main(_argc: u32, _argv: *mut PWSTR) {
        let svc_name_w = to_wide_null(SERVICE_NAME);
        let Ok(handle) = RegisterServiceCtrlHandlerExW(
            PCWSTR(svc_name_w.as_ptr()),
            Some(service_ctrl_handler),
            None,
        ) else {
            return;
        };
        if let Ok(mut g) = STATUS_HANDLE.lock() {
            *g = handle.0 as isize;
        }
        set_service_state(SERVICE_RUNNING, 0);
        append_service_boot_log("service_main entered SERVICE_RUNNING");

        let mut active_child: Option<(u32, HANDLE)> = None;
        let mut last_session_bump = SESSION_BUMP.load(Ordering::Acquire);
        let mut last_power_bump = POWER_WAKE_BUMP.load(Ordering::Acquire);
        while !STOP_FLAG.load(Ordering::Acquire) {
            let sid = WTSGetActiveConsoleSessionId();
            let valid_sid = sid != 0xFFFF_FFFF;

            // Reap exited child or terminate if active console session changed
            if let Some((child_sid, hproc)) = active_child {
                let exited = WaitForSingleObject(hproc, 0) == WAIT_OBJECT_0;
                if exited || (valid_sid && child_sid != sid) {
                    append_service_boot_log(&format!(
                        "reaping worker child_sid={child_sid} active_sid={sid} exited={exited}"
                    ));
                    if !exited {
                        let _ = TerminateProcess(hproc, 0);
                        let _ = WaitForSingleObject(hproc, 2000);
                    }
                    let _ = CloseHandle(hproc);
                    active_child = None;
                }
            }

            if active_child.is_none() && valid_sid {
                match spawn_child_in_session(sid) {
                    Ok(hproc) => {
                        active_child = Some((sid, hproc));
                    }
                    Err(e) => {
                        append_service_boot_log(&format!(
                            "worker spawn retry in 2s (session={sid}): {e}"
                        ));
                        for _ in 0..20 {
                            if STOP_FLAG.load(Ordering::Acquire) {
                                break;
                            }
                            let cur_sb = SESSION_BUMP.load(Ordering::Acquire);
                            if cur_sb != last_session_bump {
                                last_session_bump = cur_sb;
                                break;
                            }
                            std::thread::sleep(Duration::from_millis(100));
                        }
                        continue;
                    }
                }
            }

            // Sleep up to 500ms, waking immediately on session change or power resume event.
            for _ in 0..5 {
                if STOP_FLAG.load(Ordering::Acquire) {
                    break;
                }
                let cur_sb = SESSION_BUMP.load(Ordering::Acquire);
                let cur_pb = POWER_WAKE_BUMP.load(Ordering::Acquire);
                if cur_sb != last_session_bump || cur_pb != last_power_bump {
                    last_session_bump = cur_sb;
                    last_power_bump = cur_pb;
                    break;
                }
                std::thread::sleep(Duration::from_millis(100));
            }
        }

        if let Some((_, hproc)) = active_child.take() {
            let _ = TerminateProcess(hproc, 0);
            let _ = WaitForSingleObject(hproc, 2000);
            let _ = CloseHandle(hproc);
        }
        append_service_boot_log("service_main exiting SERVICE_STOPPED");
        set_service_state(SERVICE_STOPPED, 0);
    }

    pub fn run_dispatcher(forward_args: Vec<String>) -> Result<()> {
        if let Ok(mut g) = FORWARD_ARGS.lock() {
            *g = forward_args;
        }
        let mut svc_name_w = to_wide_null(SERVICE_NAME);
        let table = [
            SERVICE_TABLE_ENTRYW {
                lpServiceName: PWSTR(svc_name_w.as_mut_ptr()),
                lpServiceProc: Some(service_main),
            },
            SERVICE_TABLE_ENTRYW::default(),
        ];
        unsafe {
            StartServiceCtrlDispatcherW(table.as_ptr())
                .map_err(|e| anyhow!("StartServiceCtrlDispatcherW: {e}"))?;
        }
        Ok(())
    }
}

#[cfg(windows)]
pub fn run_service_dispatcher(forward_args: Vec<String>) -> Result<()> {
    scm_runtime::run_dispatcher(forward_args)
}

#[cfg(test)]
mod tests {
    use super::*;

    static ENV_TEST_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

    #[test]
    fn system_check_and_service_env_overrides_work() {
        let _env_lock = ENV_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        // Under normal developer test runner this returns false without crashing or returning 1309 errors.
        let _ = is_running_as_system();
        let nonce = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos();
        let dir = std::env::temp_dir().join(format!(
            "qlink-svc-env-{}-{}",
            std::process::id(),
            nonce
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let id_path = dir.join("identity.json");
        std::fs::write(
            dir.join("host-service-env.json"),
            r#"{"download_dir":"C:\\QlinkTestDownloads"}"#,
        )
        .unwrap();
        let prev = std::env::var_os("QLINK_DOWNLOAD_DIR");
        std::env::remove_var("QLINK_DOWNLOAD_DIR");
        load_service_env_overrides(&id_path);
        assert_eq!(
            std::env::var("QLINK_DOWNLOAD_DIR").as_deref(),
            Ok("C:\\QlinkTestDownloads")
        );
        if let Some(v) = prev {
            std::env::set_var("QLINK_DOWNLOAD_DIR", v);
        } else {
            std::env::remove_var("QLINK_DOWNLOAD_DIR");
        }
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn quote_parse_and_preserve_upgrade_args_roundtrip() {
        let args = vec![
            "--hub-url".to_string(),
            "wss://hub.qlinkapp.top/ws".to_string(),
            "--identity".to_string(),
            r"C:\Users\张 三\AppData\Local\Qlink\identity.json".to_string(),
            "--weird".to_string(),
            r#"a"b\c\"#.to_string(),
            "--empty".to_string(),
            "".to_string(),
            "--trailing".to_string(),
            r"C:\Dir With Space\".to_string(),
        ];
        let mut cmd = format!(
            "{} --service",
            quote_win32_always(r"C:\Program Files\Qlink\bin\qlink-host-win.exe")
        );
        for a in &args {
            cmd.push(' ');
            cmd.push_str(&quote_win32_arg(a));
        }
        let preserved = preserve_upgrade_service_args(&cmd)
            .expect("must preserve configured args after --service");
        assert_eq!(preserved, args);

        let bare = r#""C:\Program Files\Qlink\bin\qlink-host-win.exe" --service"#;
        assert!(
            preserve_upgrade_service_args(bare).is_none(),
            "bare service without --hub-url must not be treated as configured"
        );
    }

    #[test]
    fn c2_service_env_validation_rejects_traversal_system_dirs_bad_proxy_and_non_dev_log_dir() {
        let _env_lock = ENV_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        // Direct validator checks
        assert!(validate_service_dir_path(r"C:\QlinkDownloads").is_ok());
        assert!(validate_service_dir_path(r"C:\Users\Alice\Downloads\..\Windows").is_err());
        assert!(validate_service_dir_path(r"..\relative").is_err());
        assert!(validate_service_dir_path(r"\\attacker\share\drop").is_err());
        assert!(validate_service_dir_path(r"C:\Windows\System32").is_err());
        assert!(validate_service_dir_path(r"c:/windows/temp").is_err());
        assert!(validate_service_dir_path(r"C:\Program Files\Qlink").is_err());
        assert!(validate_service_dir_path(r"C:\Program Files (x86)\Evil").is_err());
        assert!(validate_service_dir_path(r"C:\ProgramData\Qlink").is_err());

        assert!(validate_service_proxy_url("http://127.0.0.1:7890").is_ok());
        assert!(validate_service_proxy_url("https://proxy.example.com:8443").is_ok());
        assert!(validate_service_proxy_url("socks5://user:pass@10.0.0.2:1080").is_ok());
        assert!(validate_service_proxy_url("socks5h://[::1]:1080").is_ok());
        assert!(validate_service_proxy_url("file:///C:/Windows/win.ini").is_err());
        assert!(validate_service_proxy_url("ftp://127.0.0.1:21").is_err());
        assert!(validate_service_proxy_url("http://").is_err());
        assert!(validate_service_proxy_url("http://bad host:8080").is_err());
        assert!(validate_service_proxy_url("http://127.0.0.1:8080\r\nX-Inject: 1").is_err());
        assert!(validate_service_proxy_url("http://127.0.0.1:0").is_err());

        // End-to-end load_service_env_overrides_from_path check
        let nonce = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos();
        let dir = std::env::temp_dir().join(format!(
            "qlink-svc-c2-{}-{}",
            std::process::id(),
            nonce
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let cfg_path = dir.join("host-service-env.json");

        struct EnvGuard(&'static str, Option<std::ffi::OsString>);
        impl Drop for EnvGuard {
            fn drop(&mut self) {
                if let Some(ref v) = self.1 {
                    std::env::set_var(self.0, v);
                } else {
                    std::env::remove_var(self.0);
                }
            }
        }
        let _g1 = EnvGuard("QLINK_DOWNLOAD_DIR", std::env::var_os("QLINK_DOWNLOAD_DIR"));
        let _g2 = EnvGuard("QLINK_PROXY_URL", std::env::var_os("QLINK_PROXY_URL"));
        let _g3 = EnvGuard("QLINK_DEV_LOG_DIR", std::env::var_os("QLINK_DEV_LOG_DIR"));
        let _g4 = EnvGuard("QLINK_CHANNEL", std::env::var_os("QLINK_CHANNEL"));
        for k in [
            "QLINK_DOWNLOAD_DIR",
            "QLINK_PROXY_URL",
            "QLINK_DEV_LOG_DIR",
            "QLINK_CHANNEL",
        ] {
            std::env::remove_var(k);
        }

        // Malicious payload: traversal, bad scheme, plus dev_log_dir/channel in non-dev build
        std::fs::write(
            &cfg_path,
            r#"{
                "download_dir": "C:\\Windows\\Temp\\..\\System32",
                "proxy_url": "file:///C:/Windows/System32",
                "dev_log_dir": "C:\\QlinkSafeLogs",
                "channel": "dev"
            }"#,
        )
        .unwrap();
        load_service_env_overrides_from_path(&cfg_path);
        assert!(
            std::env::var_os("QLINK_DOWNLOAD_DIR").is_none(),
            "malicious system/traversal download_dir must be rejected"
        );
        assert!(
            std::env::var_os("QLINK_PROXY_URL").is_none(),
            "invalid proxy scheme must be rejected"
        );
        #[cfg(not(feature = "dev-telemetry"))]
        {
            assert!(
                std::env::var_os("QLINK_DEV_LOG_DIR").is_none(),
                "dev_log_dir must NEVER load from host-service-env.json in non-dev builds"
            );
            assert!(
                std::env::var_os("QLINK_CHANNEL").is_none(),
                "channel must NEVER load from host-service-env.json in non-dev builds"
            );
        }

        // Valid payload loads download_dir and proxy_url cleanly
        std::fs::write(
            &cfg_path,
            r#"{
                "download_dir": "C:\\QlinkSafeDownloads",
                "proxy_url": "socks5h://127.0.0.1:1080"
            }"#,
        )
        .unwrap();
        load_service_env_overrides_from_path(&cfg_path);
        assert_eq!(
            std::env::var("QLINK_DOWNLOAD_DIR").as_deref(),
            Ok(r"C:\QlinkSafeDownloads")
        );
        assert_eq!(
            std::env::var("QLINK_PROXY_URL").as_deref(),
            Ok("socks5h://127.0.0.1:1080")
        );

        let _ = std::fs::remove_dir_all(dir);
    }

    #[cfg(windows)]
    #[test]
    fn harden_directory_admin_only_write_dacl_succeeds_and_heals_empty_child_dacl() {
        let dir = std::env::temp_dir().join(format!(
            "qlink-service-dacl-test-{}",
            std::process::id()
        ));
        let _ = std::process::Command::new("icacls")
            .arg(&dir)
            .args(["/reset", "/T", "/Q"])
            .output();
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let child = dir.join("qlink-hub.exe");
        std::fs::write(&child, b"stub").unwrap();

        // Simulate legacy v2.3.0 icacls bug leaving child with an empty protected DACL (`D:P`, 0 ACEs).
        // Set `D:P` directly via Win32 SDDL instead of `icacls /inheritance:r` so explicit
        // user/CREATOR-OWNER ACEs (such as on GitHub Actions `windows-latest`) are also cleared.
        {
            use std::ffi::c_void;
            const SDDL_REVISION_1: u32 = 1;
            const SE_FILE_OBJECT: u32 = 1;
            const DACL_SECURITY_INFORMATION: u32 = 0x0000_0004;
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
            let sddl_w = to_wide_null("D:P");
            let mut child_w = to_wide_null(&child.to_string_lossy());
            unsafe {
                let mut sd: *mut c_void = std::ptr::null_mut();
                assert_ne!(
                    ConvertStringSecurityDescriptorToSecurityDescriptorW(
                        sddl_w.as_ptr(),
                        SDDL_REVISION_1,
                        &mut sd,
                        std::ptr::null_mut(),
                    ),
                    0
                );
                let mut present = 0;
                let mut dacl: *mut c_void = std::ptr::null_mut();
                let mut defaulted = 0;
                assert_ne!(GetSecurityDescriptorDacl(sd, &mut present, &mut dacl, &mut defaulted), 0);
                assert_eq!(
                    SetNamedSecurityInfoW(
                        child_w.as_mut_ptr(),
                        SE_FILE_OBJECT,
                        DACL_SECURITY_INFORMATION | PROTECTED_DACL_SECURITY_INFORMATION,
                        std::ptr::null_mut(),
                        std::ptr::null_mut(),
                        dacl,
                        std::ptr::null_mut(),
                    ),
                    0
                );
                let _ = LocalFree(sd);
            }
        }
        assert!(
            std::fs::read(&child).is_err(),
            "corrupted empty DACL child should be unreadable before self-heal"
        );

        harden_directory_admin_only_write_dacl(&dir)
            .expect("valid FRFX SDDL must succeed on directory");
        assert_eq!(
            std::fs::read(&child).expect("child must inherit readable ACEs after hardening"),
            b"stub"
        );

        let _ = std::process::Command::new("icacls")
            .arg(&dir)
            .args(["/reset", "/T", "/Q"])
            .output();
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn c1_machine_identity_rewrite_and_default_hub_injection() {
        let machine = std::path::PathBuf::from(r"C:\ProgramData\Qlink\host-identity.json");
        let args = vec![
            "--identity".to_string(),
            r"C:\Users\中文用户\AppData\Roaming\qlink\Qlink\config\host-identity.json".to_string(),
            "--fps".to_string(),
            "60".to_string(),
        ];
        let (rewritten, src_hint) = rewrite_args_for_machine_identity(&args, &machine);
        assert_eq!(
            src_hint,
            Some(std::path::PathBuf::from(
                r"C:\Users\中文用户\AppData\Roaming\qlink\Qlink\config\host-identity.json"
            ))
        );
        assert!(rewritten.windows(2).any(|w| w == ["--hub-url", DEFAULT_HUB_WS_URL]));
        assert!(rewritten
            .windows(2)
            .any(|w| w == ["--identity", r"C:\ProgramData\Qlink\host-identity.json"]));
        assert!(!rewritten.iter().any(|a| a.contains("中文用户")));

        // Custom hub URL is preserved without adding duplicate `--hub-url`.
        let custom = vec![
            "--hub-url".to_string(),
            "wss://custom.example.com/ws".to_string(),
            "--identity=C:\\ProgramData\\Qlink\\host-identity.json".to_string(),
        ];
        let (rewritten2, src_hint2) = rewrite_args_for_machine_identity(&custom, &machine);
        assert!(src_hint2.is_none());
        assert_eq!(
            rewritten2.iter().filter(|a| a.as_str() == "--hub-url").count(),
            1
        );
    }

    #[test]
    fn c1_mirror_identity_to_machine_path_atomic_and_respects_existing() {
        let base = std::env::temp_dir().join(format!("qlink-id-mirror-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        std::fs::create_dir_all(&base).unwrap();

        let user_id = base.join("user-host-identity.json");
        let machine_id = base.join("programdata").join("host-identity.json");
        std::fs::write(&user_id, r#"{"device_id":"QLINK-USER-1234","secret":"abc"}"#).unwrap();

        // First mirror populates missing machine identity.
        assert!(mirror_identity_to_machine_path(Some(&user_id), &machine_id, false).unwrap());
        assert_eq!(
            read_valid_identity_device_id(&machine_id).as_deref(),
            Some("QLINK-USER-1234")
        );

        // Second call with same ID is a no-op.
        assert!(!mirror_identity_to_machine_path(Some(&user_id), &machine_id, true).unwrap());

        // Different fallback source does NOT overwrite existing valid machine identity when prefer_src=false.
        let other_id = base.join("other-host-identity.json");
        std::fs::write(&other_id, r#"{"device_id":"QLINK-OTHER-9999"}"#).unwrap();
        assert!(!mirror_identity_to_machine_path(Some(&other_id), &machine_id, false).unwrap());
        assert_eq!(
            read_valid_identity_device_id(&machine_id).as_deref(),
            Some("QLINK-USER-1234")
        );

        // Explicit Desktop canonical identity DOES update machine identity when prefer_src=true.
        assert!(mirror_identity_to_machine_path(Some(&other_id), &machine_id, true).unwrap());
        assert_eq!(
            read_valid_identity_device_id(&machine_id).as_deref(),
            Some("QLINK-OTHER-9999")
        );

        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn c1_to_wide_multi_sz_double_null_terminates_boot_deps() {
        let wide = to_wide_multi_sz(SERVICE_BOOT_DEPENDENCIES);
        assert!(wide.len() >= 2);
        assert_eq!(&wide[wide.len() - 2..], &[0, 0]);
        let parts: Vec<String> = wide[..wide.len() - 1]
            .split(|&c| c == 0)
            .filter(|s| !s.is_empty())
            .map(String::from_utf16_lossy)
            .collect();
        assert_eq!(parts, vec!["Tcpip", "Dnscache", "NlaSvc"]);
    }

    #[test]
    fn discover_existing_user_identity_finds_user_profiles_and_dev_channel() {
        let base = std::env::temp_dir().join(format!(
            "qlink-discover-id-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap_or_default()
                .as_nanos()
        ));
        let _ = std::fs::remove_dir_all(&base);

        // SYSTEM service has no interactive APPDATA Qlink file; must discover user profile identity.
        let system_appdata = base.join("system-appdata");
        let users_root = base.join("Users");
        let public_id = users_root.join(r"Public\AppData\Roaming\qlink\Qlink\config\host-identity.json");
        std::fs::create_dir_all(public_id.parent().unwrap()).unwrap();
        std::fs::write(&public_id, r#"{"device_id":"IGNORED-PUBLIC"}"#).unwrap();

        let rog_id = users_root.join(r"Alice\AppData\Roaming\qlink\QlinkDev\config\host-identity.json");
        std::fs::create_dir_all(rog_id.parent().unwrap()).unwrap();
        std::fs::write(&rog_id, r#"{"device_id":"QLINK-ROG-USER"}"#).unwrap();

        let found = discover_existing_user_identity_path(Some(&system_appdata), Some(&users_root));
        assert_eq!(found.as_deref(), Some(rog_id.as_path()));

        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn build_session_child_args_injects_hub_and_identity_when_omitted() {
        let machine = std::path::PathBuf::from(r"C:\ProgramData\Qlink\host-identity.json");
        let bare = vec![
            "--service".to_string(),
            "--service-download-dir".to_string(),
            r"C:\Downloads".to_string(),
        ];
        let built = build_session_child_args(&bare, &machine);
        assert!(!built.iter().any(|a| a == "--service" || a == "--service-download-dir"));
        assert!(built.windows(2).any(|w| w == ["--hub-url", DEFAULT_HUB_WS_URL]));
        assert!(built
            .windows(2)
            .any(|w| w == ["--identity", r"C:\ProgramData\Qlink\host-identity.json"]));
    }
}
