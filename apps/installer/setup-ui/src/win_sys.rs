use std::ffi::OsStr;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

#[cfg(windows)]
use std::ffi::c_void;
#[cfg(windows)]
use std::os::windows::ffi::OsStrExt;
#[cfg(windows)]
use std::os::windows::process::CommandExt;

#[cfg(windows)]
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

#[cfg(windows)]
fn to_wide(s: &str) -> Vec<u16> {
    OsStr::new(s)
        .encode_wide()
        .chain(std::iter::once(0))
        .collect()
}

#[cfg(windows)]
fn to_wide_path(p: &Path) -> Vec<u16> {
    p.as_os_str()
        .encode_wide()
        .chain(std::iter::once(0))
        .collect()
}

static ICON_LIGHT_RGBA: &[u8] = include_bytes!("../../icons/icon-light-64.rgba");
static ICON_DARK_RGBA: &[u8] = include_bytes!("../../icons/icon-dark-64.rgba");

pub fn apply_window_theme_chrome(win: &tauri::WebviewWindow, dark: bool) {
    let _ = win.set_theme(Some(if dark {
        tauri::Theme::Dark
    } else {
        tauri::Theme::Light
    }));
    // Keep WebView2 + Win32 host strictly transparent so the 20px CSS rounded card has zero gray backdrop.
    let _ = win.set_background_color(Some(tauri::window::Color(0, 0, 0, 0)));
    let icon_bytes = if dark { ICON_DARK_RGBA } else { ICON_LIGHT_RGBA };
    let _ = win.set_icon(tauri::image::Image::new(icon_bytes, 64, 64));
}

#[cfg(windows)]
pub fn apply_transparent_rounded_region(win: &tauri::WebviewWindow, radius_dip: f64) {
    #[link(name = "dwmapi")]
    extern "system" {
        fn DwmSetWindowAttribute(
            hwnd: *mut c_void,
            attribute: u32,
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
pub fn apply_transparent_rounded_region(_win: &tauri::WebviewWindow, _radius_dip: f64) {}

#[cfg(windows)]
const HKEY_CURRENT_USER: isize = 0x8000_0001u32 as isize;
#[cfg(windows)]
const HKEY_LOCAL_MACHINE: isize = 0x8000_0002u32 as isize;
#[cfg(windows)]
const KEY_WRITE: u32 = 0x20006;
#[cfg(windows)]
const REG_SZ: u32 = 1;
#[cfg(windows)]
const REG_DWORD: u32 = 4;
#[cfg(windows)]
const RRF_RT_REG_SZ: u32 = 0x0000_0002;
#[cfg(windows)]
const RRF_RT_REG_DWORD: u32 = 0x0000_0010;

#[cfg(windows)]
#[link(name = "advapi32")]
extern "system" {
    fn RegGetValueW(
        hkey: isize,
        sub_key: *const u16,
        value: *const u16,
        flags: u32,
        pdw_type: *mut u32,
        pv_data: *mut c_void,
        pcb_data: *mut u32,
    ) -> i32;
    fn RegCreateKeyExW(
        hkey: isize,
        sub_key: *const u16,
        reserved: u32,
        class: *const u16,
        options: u32,
        sam_desired: u32,
        security_attributes: *const c_void,
        phk_result: *mut isize,
        disposition: *mut u32,
    ) -> i32;
    fn RegSetValueExW(
        hkey: isize,
        value_name: *const u16,
        reserved: u32,
        dw_type: u32,
        data: *const u8,
        cb_data: u32,
    ) -> i32;
    fn RegDeleteValueW(hkey: isize, value_name: *const u16) -> i32;
    fn RegDeleteTreeW(hkey: isize, sub_key: *const u16) -> i32;
    fn RegCloseKey(hkey: isize) -> i32;
    fn OpenProcessToken(process: *mut c_void, access: u32, token: *mut *mut c_void) -> i32;
    fn GetTokenInformation(
        token: *mut c_void,
        info_class: u32,
        info: *mut c_void,
        info_len: u32,
        ret_len: *mut u32,
    ) -> i32;
}

#[cfg(windows)]
#[link(name = "kernel32")]
extern "system" {
    fn GetCurrentProcess() -> *mut c_void;
    fn CloseHandle(handle: *mut c_void) -> i32;
    fn OpenProcess(access: u32, inherit: i32, pid: u32) -> *mut c_void;
    fn WaitForSingleObject(handle: *mut c_void, millis: u32) -> u32;
    fn GetDiskFreeSpaceExW(
        dir_name: *const u16,
        free_bytes_available: *mut u64,
        total_bytes: *mut u64,
        total_free_bytes: *mut u64,
    ) -> i32;
}

#[cfg(windows)]
#[link(name = "shell32")]
extern "system" {
    fn ShellExecuteW(
        hwnd: *mut c_void,
        operation: *const u16,
        file: *const u16,
        parameters: *const u16,
        directory: *const u16,
        show_cmd: i32,
    ) -> isize;
    fn SHChangeNotify(event_id: i32, flags: u32, item1: *const c_void, item2: *const c_void);
}

#[cfg(windows)]
fn reg_read_string(root: isize, sub_key: &str, value_name: &str) -> Option<String> {
    let sub = to_wide(sub_key);
    let val = to_wide(value_name);
    let mut size: u32 = 0;
    let st = unsafe {
        RegGetValueW(
            root,
            sub.as_ptr(),
            val.as_ptr(),
            RRF_RT_REG_SZ,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            &mut size,
        )
    };
    if st != 0 || size < 2 {
        return None;
    }
    let mut buf = vec![0u16; (size as usize + 1) / 2];
    let st2 = unsafe {
        RegGetValueW(
            root,
            sub.as_ptr(),
            val.as_ptr(),
            RRF_RT_REG_SZ,
            std::ptr::null_mut(),
            buf.as_mut_ptr() as *mut c_void,
            &mut size,
        )
    };
    if st2 != 0 {
        return None;
    }
    let end = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
    let s = String::from_utf16_lossy(&buf[..end]).trim().to_string();
    if s.is_empty() {
        None
    } else {
        Some(s)
    }
}

#[cfg(windows)]
fn reg_read_dword(root: isize, sub_key: &str, value_name: &str) -> Option<u32> {
    let sub = to_wide(sub_key);
    let val = to_wide(value_name);
    let mut out: u32 = 0;
    let mut size: u32 = 4;
    let st = unsafe {
        RegGetValueW(
            root,
            sub.as_ptr(),
            val.as_ptr(),
            RRF_RT_REG_DWORD,
            std::ptr::null_mut(),
            &mut out as *mut u32 as *mut c_void,
            &mut size,
        )
    };
    if st == 0 {
        Some(out)
    } else {
        None
    }
}

#[cfg(windows)]
fn reg_set_string(hkey: isize, name: &str, val: &str) {
    let wn = to_wide(name);
    let wv = to_wide(val);
    unsafe {
        let _ = RegSetValueExW(
            hkey,
            wn.as_ptr(),
            0,
            REG_SZ,
            wv.as_ptr() as *const u8,
            (wv.len() * 2) as u32,
        );
    }
}

#[cfg(windows)]
fn reg_set_dword(hkey: isize, name: &str, val: u32) {
    let wn = to_wide(name);
    let bytes = val.to_le_bytes();
    unsafe {
        let _ = RegSetValueExW(hkey, wn.as_ptr(), 0, REG_DWORD, bytes.as_ptr(), 4);
    }
}

pub fn detect_windows_dark_theme() -> bool {
    #[cfg(windows)]
    {
        reg_read_dword(
            HKEY_CURRENT_USER,
            r"Software\Microsoft\Windows\CurrentVersion\Themes\Personalize",
            "AppsUseLightTheme",
        )
        .map(|v| v == 0)
        .unwrap_or(false)
    }
    #[cfg(not(windows))]
    {
        false
    }
}

pub fn is_process_elevated() -> bool {
    #[cfg(windows)]
    unsafe {
        let mut token: *mut c_void = std::ptr::null_mut();
        const TOKEN_QUERY: u32 = 0x0008;
        if OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token) == 0 || token.is_null() {
            return false;
        }
        let mut elevated: u32 = 0;
        let mut ret_len: u32 = 0;
        // TokenElevation = 20
        let ok = GetTokenInformation(
            token,
            20,
            &mut elevated as *mut u32 as *mut c_void,
            4,
            &mut ret_len,
        );
        CloseHandle(token);
        ok != 0 && elevated != 0
    }
    #[cfg(not(windows))]
    {
        false
    }
}

/// Checks whether the current process is running under `NT AUTHORITY\SYSTEM` (SID `S-1-5-18`).
pub fn is_running_as_system() -> bool {
    #[cfg(windows)]
    unsafe {
        const TOKEN_QUERY: u32 = 0x0008;
        const TOKEN_USER_CLASS: u32 = 1;
        const WIN_LOCAL_SYSTEM_SID: u32 = 22;

        #[repr(C)]
        struct SidAndAttributes {
            sid: *mut c_void,
            attributes: u32,
        }
        #[repr(C)]
        struct TokenUser {
            user: SidAndAttributes,
        }

        #[link(name = "advapi32")]
        extern "system" {
            fn CreateWellKnownSid(
                well_known_sid_type: u32,
                domain_sid: *mut c_void,
                sid: *mut c_void,
                cb_sid: *mut u32,
            ) -> i32;
            fn EqualSid(sid1: *mut c_void, sid2: *mut c_void) -> i32;
        }

        let mut token: *mut c_void = std::ptr::null_mut();
        if OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token) == 0 || token.is_null() {
            return false;
        }
        let mut needed: u32 = 0;
        let _ = GetTokenInformation(
            token,
            TOKEN_USER_CLASS,
            std::ptr::null_mut(),
            0,
            &mut needed,
        );
        let min_size = std::mem::size_of::<TokenUser>();
        if (needed as usize) < min_size || needed > 4096 {
            let _ = CloseHandle(token);
            return false;
        }
        let words = (needed as usize).div_ceil(std::mem::size_of::<u64>());
        let mut user_buf = vec![0u64; words];
        let buf_bytes = (words * std::mem::size_of::<u64>()) as u32;
        let ok = GetTokenInformation(
            token,
            TOKEN_USER_CLASS,
            user_buf.as_mut_ptr() as *mut c_void,
            buf_bytes,
            &mut needed,
        );
        let _ = CloseHandle(token);
        if ok == 0 || (needed as usize) < min_size {
            return false;
        }
        let token_user = &*(user_buf.as_ptr() as *const TokenUser);
        if token_user.user.sid.is_null() {
            return false;
        }
        let mut sid_buf = [0u64; 9];
        let mut sid_size = std::mem::size_of_val(&sid_buf) as u32;
        if CreateWellKnownSid(
            WIN_LOCAL_SYSTEM_SID,
            std::ptr::null_mut(),
            sid_buf.as_mut_ptr() as *mut c_void,
            &mut sid_size,
        ) == 0
        {
            return false;
        }
        EqualSid(token_user.user.sid, sid_buf.as_mut_ptr() as *mut c_void) != 0
    }
    #[cfg(not(windows))]
    {
        false
    }
}

const IS_LAB_CHANNEL: bool = cfg!(feature = "lab-channel");
const IS_DEV_CHANNEL: bool = cfg!(feature = "dev-channel") && !IS_LAB_CHANNEL;
const APP_FOLDER_NAME: &str = if IS_LAB_CHANNEL {
    "QlinkLab"
} else if IS_DEV_CHANNEL {
    "QlinkDev"
} else {
    "Qlink"
};
const APP_DISPLAY_NAME: &str = if IS_LAB_CHANNEL {
    "Qlink Lab"
} else if IS_DEV_CHANNEL {
    "Qlink Dev"
} else {
    "Qlink"
};
const SHORTCUT_FILE_NAME: &str = if IS_LAB_CHANNEL {
    "Qlink Lab.lnk"
} else if IS_DEV_CHANNEL {
    "Qlink Dev.lnk"
} else {
    "Qlink.lnk"
};
const AUTOSTART_TASK_NAME: &str = if IS_LAB_CHANNEL {
    "QlinkLabAutoStart"
} else if IS_DEV_CHANNEL {
    "QlinkDevAutoStart"
} else {
    "QlinkAutoStart"
};
const AUTOSTART_REG_NAME: &str = if IS_LAB_CHANNEL {
    "QlinkLab"
} else if IS_DEV_CHANNEL {
    "QlinkDev"
} else {
    "Qlink"
};
const UNINSTALL_REG_KEY: &str = if IS_LAB_CHANNEL {
    r"Software\Microsoft\Windows\CurrentVersion\Uninstall\QlinkLab"
} else if IS_DEV_CHANNEL {
    r"Software\Microsoft\Windows\CurrentVersion\Uninstall\QlinkDev"
} else {
    r"Software\Microsoft\Windows\CurrentVersion\Uninstall\Qlink"
};

pub fn default_install_dir() -> PathBuf {
    if let Ok(local_app) = std::env::var("LOCALAPPDATA") {
        let p = PathBuf::from(local_app).join(APP_FOLDER_NAME);
        return p;
    }
    PathBuf::from(if IS_LAB_CHANNEL {
        r"C:\QlinkLab"
    } else if IS_DEV_CHANNEL {
        r"C:\QlinkDev"
    } else {
        r"C:\Qlink"
    })
}

#[derive(Clone, Debug)]
pub struct ExistingInstall {
    pub install_dir: PathBuf,
    pub version: Option<String>,
}

pub fn detect_existing_install() -> Option<ExistingInstall> {
    #[cfg(windows)]
    {
        for root in [HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE] {
            for sub in [
                UNINSTALL_REG_KEY,
                if IS_LAB_CHANNEL {
                    r"Software\Microsoft\Windows\CurrentVersion\Uninstall\{QlinkLab}"
                } else if IS_DEV_CHANNEL {
                    r"Software\Microsoft\Windows\CurrentVersion\Uninstall\{QlinkDev}"
                } else {
                    r"Software\Microsoft\Windows\CurrentVersion\Uninstall\{Qlink}"
                },
            ] {
                if let Some(loc) = reg_read_string(root, sub, "InstallLocation") {
                    let p = PathBuf::from(loc.trim_matches('"'));
                    if p.exists() {
                        let ver = reg_read_string(root, sub, "DisplayVersion");
                        return Some(ExistingInstall {
                            install_dir: p,
                            version: ver,
                        });
                    }
                }
            }
        }
    }
    let def = default_install_dir();
    if def.join("Qlink.exe").exists() || def.join("qlink-desktop.exe").exists() {
        return Some(ExistingInstall {
            install_dir: def,
            version: None,
        });
    }
    None
}

pub fn dir_requires_elevation(target: &Path) -> bool {
    if is_process_elevated() {
        return false;
    }
    let probe_writable = |dir: &Path| -> bool {
        let probe_file = dir.join(format!(".qlink_probe_{}.tmp", std::process::id()));
        match fs::File::create(&probe_file) {
            Ok(_) => {
                let _ = fs::remove_file(&probe_file);
                false
            }
            Err(e) => e.kind() == std::io::ErrorKind::PermissionDenied,
        }
    };
    let mut probe_dir = target.to_path_buf();
    while !probe_dir.exists() {
        match probe_dir.parent() {
            Some(parent) if !parent.as_os_str().is_empty() => probe_dir = parent.to_path_buf(),
            _ => return false,
        }
    }
    if probe_writable(&probe_dir) {
        return true;
    }
    let bin_dir = target.join("bin");
    if bin_dir.is_dir() && probe_writable(&bin_dir) {
        return true;
    }
    false
}

pub fn get_disk_free_bytes(target: &Path) -> Option<u64> {
    #[cfg(windows)]
    {
        let mut probe = target.to_path_buf();
        while !probe.exists() {
            match probe.parent() {
                Some(p) if !p.as_os_str().is_empty() => probe = p.to_path_buf(),
                _ => break,
            }
        }
        let w = to_wide_path(&probe);
        let mut avail: u64 = 0;
        let mut total: u64 = 0;
        let mut free: u64 = 0;
        let ok = unsafe { GetDiskFreeSpaceExW(w.as_ptr(), &mut avail, &mut total, &mut free) };
        if ok != 0 {
            Some(avail)
        } else {
            None
        }
    }
    #[cfg(not(windows))]
    {
        let _ = target;
        None
    }
}

fn quote_win_arg(arg: &str) -> String {
    if !arg.is_empty() && !arg.bytes().any(|b| b == b' ' || b == b'\t' || b == b'"') {
        return arg.to_string();
    }
    let mut out = String::from("\"");
    let mut bs = 0usize;
    for ch in arg.chars() {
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
    // Win32 CommandLineToArgvW treats `\"` as an escaped quote, so trailing backslashes
    // immediately preceding the closing `"` must be doubled.
    out.extend(std::iter::repeat('\\').take(bs * 2));
    out.push('"');
    out
}

pub fn relaunch_elevated(exe_path: &Path, args: &[String]) -> Result<(), String> {
    #[cfg(windows)]
    {
        let verb = to_wide("runas");
        let file = to_wide_path(exe_path);
        let joined = args
            .iter()
            .map(|a| quote_win_arg(a))
            .collect::<Vec<_>>()
            .join(" ");
        let params = to_wide(&joined);
        let res = unsafe {
            ShellExecuteW(
                std::ptr::null_mut(),
                verb.as_ptr(),
                file.as_ptr(),
                params.as_ptr(),
                std::ptr::null(),
                1, // SW_SHOWNORMAL
            )
        };
        if res <= 32 {
            return Err("已取消管理员权限授权，安装未继续".into());
        }
        Ok(())
    }
    #[cfg(not(windows))]
    {
        let _ = (exe_path, args);
        Err("当前系统不支持 UAC 提权".into())
    }
}

pub fn wait_for_pid_exit(pid: u32, timeout_ms: u32) {
    #[cfg(windows)]
    unsafe {
        const SYNCHRONIZE: u32 = 0x0010_0000;
        let h = OpenProcess(SYNCHRONIZE, 0, pid);
        if !h.is_null() {
            let _ = WaitForSingleObject(h, timeout_ms);
            CloseHandle(h);
        }
    }
    #[cfg(not(windows))]
    {
        let _ = (pid, timeout_ms);
    }
}

pub const HOST_SERVICE_NAME: &str = "QlinkHostService";

fn resolve_host_bin_in_dir(install_dir: &Path) -> Option<PathBuf> {
    let bin_sub = install_dir.join("bin").join("qlink-host-win.exe");
    if bin_sub.exists() {
        return Some(bin_sub);
    }
    let flat = install_dir.join("qlink-host-win.exe");
    if flat.exists() {
        return Some(flat);
    }
    None
}

pub fn stop_host_service() {
    #[cfg(windows)]
    {
        let mut cmd = Command::new("sc");
        cmd.args(["stop", HOST_SERVICE_NAME])
            .creation_flags(CREATE_NO_WINDOW)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        let _ = cmd.status();
        // Wait up to 5.0s for SCM to reach STOPPED so binary replacement never hits sharing violations.
        for _ in 0..25 {
            let mut q = Command::new("sc");
            q.args(["query", HOST_SERVICE_NAME])
                .creation_flags(CREATE_NO_WINDOW)
                .stdin(Stdio::null())
                .stderr(Stdio::null());
            let Ok(out) = q.output() else {
                break;
            };
            if !out.status.success() {
                break;
            }
            let text = String::from_utf8_lossy(&out.stdout);
            if text.contains("1  STOPPED") || text.contains(": 1 ") {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(200));
        }
    }
}

/// Canonical machine-level ProgramData directory (`%ProgramData%\Qlink`).
pub fn program_data_qlink_dir() -> PathBuf {
    let base = std::env::var_os("ProgramData")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(r"C:\ProgramData"));
    base.join("Qlink")
}

/// Canonical machine-level device identity path (`%ProgramData%\Qlink\host-identity.json`),
/// shared by `QlinkHostService` (pre-login Session 0) and Desktop so pre-login boot always
/// comes online with the same `device_id`.
pub fn canonical_machine_identity_path() -> PathBuf {
    program_data_qlink_dir().join("host-identity.json")
}

/// Path storing the compact JSON outcome of the last headless self-update.
pub fn last_update_result_path() -> PathBuf {
    program_data_qlink_dir().join("last-update-result.json")
}

/// Atomically writes `last-update-result.json` so `HostStatus.last_update_result` reports the
/// real outcome to remote controllers after reconnect.
pub fn write_last_update_result(ok: bool, version: &str, detail: &str) {
    let path = last_update_result_path();
    if let Some(parent) = path.parent() {
        let _ = fs::create_dir_all(parent);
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
    if let Ok(text) = serde_json::to_string(&payload) {
        let tmp = path.with_extension("json.tmp");
        if fs::write(&tmp, text.as_bytes()).is_ok() {
            if fs::rename(&tmp, &path).is_err() {
                let _ = fs::write(&path, text.as_bytes());
                let _ = fs::remove_file(&tmp);
            }
        }
    }
}

/// Mirrors a user-profile `host-identity.json` into `%ProgramData%\Qlink\host-identity.json`
/// (atomic write + rename) if the machine-level file does not yet exist, preserving the device ID.
pub fn mirror_identity_to_machine_path(user_identity: Option<&Path>) -> PathBuf {
    let dst = canonical_machine_identity_path();
    if let Some(parent) = dst.parent() {
        let _ = fs::create_dir_all(parent);
    }
    if !dst.is_file() {
        if let Some(src) = user_identity.filter(|p| p.is_file()) {
            if let Ok(bytes) = fs::read(src) {
                if !bytes.is_empty() {
                    let tmp = dst.with_extension("json.tmp");
                    if fs::write(&tmp, &bytes).is_ok() {
                        if fs::rename(&tmp, &dst).is_err() {
                            let _ = fs::write(&dst, &bytes);
                            let _ = fs::remove_file(&tmp);
                        }
                    }
                }
            }
        }
    }
    dst
}

/// Ensures Windows `SoftwareSASGeneration` policy allows SYSTEM services to call `SendSAS(FALSE)`.
#[cfg(windows)]
fn ensure_software_sas_policy() {
    use std::ffi::c_void;
    const HKEY_LOCAL_MACHINE: isize = -2147483646;
    const KEY_READ_WRITE: u32 = 0x20019 | 0x20006;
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
    let subkey: Vec<u16> = r"SOFTWARE\Microsoft\Windows\CurrentVersion\Policies\System"
        .encode_utf16()
        .chain(std::iter::once(0))
        .collect();
    let val_name: Vec<u16> = "SoftwareSASGeneration"
        .encode_utf16()
        .chain(std::iter::once(0))
        .collect();
    unsafe {
        let mut hkey: isize = 0;
        if RegCreateKeyExW(
            HKEY_LOCAL_MACHINE,
            subkey.as_ptr(),
            0,
            std::ptr::null(),
            0,
            KEY_READ_WRITE,
            std::ptr::null(),
            &mut hkey,
            std::ptr::null_mut(),
        ) != 0
        {
            return;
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
        if qrc != 0 || cur_type != REG_DWORD || cur_val != desired {
            let _ = RegSetValueExW(
                hkey,
                val_name.as_ptr(),
                0,
                REG_DWORD,
                &desired as *const u32 as *const u8,
                std::mem::size_of::<u32>() as u32,
            );
        }
        let _ = RegCloseKey(hkey);
    }
}

/// Best-effort idempotent Windows Firewall inbound allow rules for installed Qlink binaries + LAN discovery.
#[cfg(windows)]
fn ensure_firewall_rules(install_dir: &Path) {
    let run_netsh = |args: &[&str]| {
        let _ = Command::new("netsh")
            .args(args)
            .creation_flags(CREATE_NO_WINDOW)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();
    };
    let ensure_prog = |rule_name: &str, prog: PathBuf| {
        if !prog.exists() {
            return;
        }
        let name_arg = format!("name={rule_name}");
        let prog_arg = format!("program={}", prog.to_string_lossy());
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
    if let Some(host_bin) = resolve_host_bin_in_dir(install_dir) {
        ensure_prog("Qlink Host Service", host_bin);
    }
    ensure_prog("Qlink Desktop", install_dir.join("Qlink.exe"));
    let viewer_sub = install_dir.join("bin").join("qlink-viewer-win.exe");
    ensure_prog(
        "Qlink Viewer",
        if viewer_sub.exists() {
            viewer_sub
        } else {
            install_dir.join("qlink-viewer-win.exe")
        },
    );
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

/// Hardens the DACL on a service-executable directory or file so only `LOCAL SYSTEM` (`SY`) and
/// `Administrators` (`BA`) have full access, while standard `Users` (`BU`) have read/execute only
/// (preventing non-admin binary replacement or `sas.dll` sideloading).
/// For directories, existing non-reparse children are also unprotected so they cleanly inherit the
/// directory's ACEs (self-healing files left with an empty `D:PAI` DACL by v2.3.0).
#[cfg(windows)]
fn harden_service_path_dacl(path: &Path, is_dir: bool) -> bool {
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
        fs::symlink_metadata(p)
            .map(|m| (m.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT) != 0)
            .unwrap_or(false)
    };
    if is_reparse(path) {
        return false;
    }

    let sddl = if is_dir {
        "D:P(A;OICI;FA;;;SY)(A;OICI;FA;;;BA)(A;OICI;FRFX;;;BU)"
    } else {
        "D:P(A;;FA;;;SY)(A;;FA;;;BA)(A;;FRFX;;;BU)"
    };
    let sddl_w = to_wide(sddl);
    let mut path_w = to_wide_path(path);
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
        if is_dir {
            let empty_w = to_wide("D:");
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
                    if GetSecurityDescriptorDacl(
                        empty_sd,
                        &mut present,
                        &mut empty_dacl,
                        &mut defaulted,
                    ) != 0
                        && present != 0
                        && !empty_dacl.is_null()
                    {
                        let mut stack = vec![path.to_path_buf()];
                        while let Some(curr) = stack.pop() {
                            if let Ok(entries) = fs::read_dir(&curr) {
                                for entry in entries.flatten() {
                                    let child = entry.path();
                                    if is_reparse(&child) {
                                        continue;
                                    }
                                    let mut child_w = to_wide_path(&child);
                                    let rc = SetNamedSecurityInfoW(
                                        child_w.as_mut_ptr(),
                                        SE_FILE_OBJECT,
                                        DACL_SECURITY_INFORMATION
                                            | UNPROTECTED_DACL_SECURITY_INFORMATION,
                                        std::ptr::null_mut(),
                                        std::ptr::null_mut(),
                                        empty_dacl,
                                        std::ptr::null_mut(),
                                    );
                                    if rc != ERROR_SUCCESS {
                                        let _ = Command::new("icacls")
                                            .arg(&child)
                                            .args(["/reset", "/C"])
                                            .creation_flags(CREATE_NO_WINDOW)
                                            .stdin(Stdio::null())
                                            .stdout(Stdio::null())
                                            .stderr(Stdio::null())
                                            .status();
                                    }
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
        }
        return true;
    }
    let mut cmd = Command::new("icacls");
    cmd.arg(path).arg("/inheritance:r");
    if is_dir {
        cmd.args([
            "/grant:r",
            "*S-1-5-18:(OI)(CI)F",
            "/grant:r",
            "*S-1-5-32-544:(OI)(CI)F",
            "/grant:r",
            "*S-1-5-32-545:(OI)(CI)RX",
            "/C",
        ]);
    } else {
        cmd.args([
            "/grant:r",
            "*S-1-5-18:F",
            "/grant:r",
            "*S-1-5-32-544:F",
            "/grant:r",
            "*S-1-5-32-545:RX",
            "/C",
        ]);
    }
    let ok = cmd
        .creation_flags(CREATE_NO_WINDOW)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .map(|s| s.success())
        .unwrap_or(false);
    if ok && is_dir {
        if let Ok(entries) = fs::read_dir(path) {
            for entry in entries.flatten() {
                let child = entry.path();
                if is_reparse(&child) {
                    continue;
                }
                let _ = Command::new("icacls")
                    .arg(&child)
                    .args(["/reset", "/T", "/C"])
                    .creation_flags(CREATE_NO_WINDOW)
                    .stdin(Stdio::null())
                    .stdout(Stdio::null())
                    .stderr(Stdio::null())
                    .status();
            }
        }
    }
    ok
}

/// Repairs broken empty-DACL (`D:PAI`) files in `<install_dir>\bin` and `%ProgramData%\Qlink` left
/// behind by v2.3.0 installs so upgrades and uninstalls can overwrite or remove files without hitting
/// `ERROR_ACCESS_DENIED (os error 5)`.
pub fn repair_install_dir_acls(install_dir: &Path) {
    #[cfg(windows)]
    {
        if !is_process_elevated() {
            return;
        }
        let bin_dir = install_dir.join("bin");
        if bin_dir.is_dir() {
            let _ = harden_service_path_dacl(&bin_dir, true);
        }
        if let Some(program_data) = std::env::var_os("ProgramData") {
            let pd_dir = PathBuf::from(program_data).join("Qlink");
            if pd_dir.is_dir() {
                let _ = harden_service_path_dacl(&pd_dir, true);
            }
        }
    }
    #[cfg(not(windows))]
    {
        let _ = install_dir;
    }
}

/// Best-effort install & start `QlinkHostService` (`LOCAL SYSTEM`) for Winlogon lock-screen
/// capture/input/auto-unlock, plus `SoftwareSASGeneration` policy and Windows Firewall allow rules.
/// Skips silently when not elevated so portable/non-admin installs succeed cleanly.
#[cfg(windows)]
fn is_systemprofile_appdata(path: &Path) -> bool {
    let lower = path.to_string_lossy().to_ascii_lowercase();
    lower.contains(r"\systemprofile\") || lower.ends_with(r"\systemprofile")
}

/// Scans `<users_root>\*\AppData\Roaming\qlink\Qlink\config\host-identity.json` and returns the
/// most recently modified non-empty identity file, skipping built-in system/default profiles.
fn find_latest_user_identity_under(users_root: &Path) -> Option<PathBuf> {
    let entries = fs::read_dir(users_root).ok()?;
    let mut best: Option<(std::time::SystemTime, PathBuf)> = None;
    for entry in entries.flatten() {
        let user_dir = entry.path();
        if !user_dir.is_dir() {
            continue;
        }
        let name = entry.file_name();
        let name_lower = name.to_string_lossy().to_ascii_lowercase();
        if matches!(
            name_lower.as_str(),
            "public" | "default" | "default user" | "all users"
        ) {
            continue;
        }
        let cand = user_dir
            .join("AppData")
            .join("Roaming")
            .join("qlink")
            .join("Qlink")
            .join("config")
            .join("host-identity.json");
        let Ok(meta) = fs::metadata(&cand) else {
            continue;
        };
        if !meta.is_file() || meta.len() == 0 {
            continue;
        }
        let mtime = meta.modified().unwrap_or(std::time::UNIX_EPOCH);
        if best.as_ref().is_none_or(|(best_t, _)| mtime > *best_t) {
            best = Some((mtime, cand));
        }
    }
    best.map(|(_, p)| p)
}

#[cfg(windows)]
fn active_console_user_roaming_appdata() -> Option<PathBuf> {
    use std::os::windows::ffi::OsStringExt;

    #[repr(C)]
    struct Guid {
        data1: u32,
        data2: u16,
        data3: u16,
        data4: [u8; 8],
    }

    // FOLDERID_RoamingAppData = {3EB685DB-65F9-4CF6-A03A-E3EF65729F3D}
    const FOLDERID_ROAMING_APPDATA: Guid = Guid {
        data1: 0x3EB6_85DB,
        data2: 0x65F9,
        data3: 0x4CF6,
        data4: [0xA0, 0x3A, 0xE3, 0xEF, 0x65, 0x72, 0x9F, 0x3D],
    };

    #[link(name = "kernel32")]
    extern "system" {
        fn WTSGetActiveConsoleSessionId() -> u32;
    }
    #[link(name = "wtsapi32")]
    extern "system" {
        fn WTSQueryUserToken(session_id: u32, token: *mut *mut c_void) -> i32;
    }
    #[link(name = "shell32")]
    extern "system" {
        fn SHGetKnownFolderPath(
            rfid: *const Guid,
            dw_flags: u32,
            h_token: *mut c_void,
            ppsz_path: *mut *mut u16,
        ) -> i32;
    }
    #[link(name = "ole32")]
    extern "system" {
        fn CoTaskMemFree(pv: *mut c_void);
    }

    unsafe {
        let active_sid = WTSGetActiveConsoleSessionId();
        if active_sid == 0 || active_sid == 0xFFFF_FFFF {
            return None;
        }
        let mut user_token: *mut c_void = std::ptr::null_mut();
        if WTSQueryUserToken(active_sid, &mut user_token) == 0 || user_token.is_null() {
            return None;
        }
        let mut raw_path: *mut u16 = std::ptr::null_mut();
        let hr = SHGetKnownFolderPath(
            &FOLDERID_ROAMING_APPDATA,
            0,
            user_token,
            &mut raw_path,
        );
        let _ = CloseHandle(user_token);
        if hr != 0 || raw_path.is_null() {
            if !raw_path.is_null() {
                CoTaskMemFree(raw_path as *mut c_void);
            }
            return None;
        }
        let mut len = 0usize;
        while *raw_path.add(len) != 0 {
            len += 1;
        }
        let slice = std::slice::from_raw_parts(raw_path, len);
        let path = PathBuf::from(std::ffi::OsString::from_wide(slice));
        CoTaskMemFree(raw_path as *mut c_void);
        Some(path)
    }
}

#[cfg(windows)]
fn resolve_user_identity_candidate() -> Option<PathBuf> {
    let from_appdata = std::env::var_os("APPDATA").map(PathBuf::from);
    let in_session0 = current_process_session_id() == Some(0)
        || from_appdata
            .as_deref()
            .is_some_and(is_systemprofile_appdata);

    if !in_session0 {
        if let Some(ref appdata) = from_appdata {
            let cand = appdata
                .join("qlink")
                .join("Qlink")
                .join("config")
                .join("host-identity.json");
            if cand.is_file() {
                return Some(cand);
            }
        }
    }

    // Session 0 headless update (APPDATA points to systemprofile): query active console user's
    // Roaming AppData first, then fall back to scanning `<SystemDrive>\Users\*` so legacy
    // per-user `host-identity.json` is preserved without `device_id` drift.
    if let Some(roaming) = active_console_user_roaming_appdata() {
        let cand = roaming
            .join("qlink")
            .join("Qlink")
            .join("config")
            .join("host-identity.json");
        if cand.is_file() {
            return Some(cand);
        }
    }

    let sys_drive = std::env::var("SystemDrive")
        .ok()
        .filter(|s| !s.trim().is_empty())
        .unwrap_or_else(|| "C:".to_string());
    let users_root = PathBuf::from(format!("{sys_drive}\\Users"));
    if let Some(found) = find_latest_user_identity_under(&users_root) {
        return Some(found);
    }

    from_appdata.map(|appdata| {
        appdata
            .join("qlink")
            .join("Qlink")
            .join("config")
            .join("host-identity.json")
    })
}

pub fn install_host_service(install_dir: &Path) -> bool {
    #[cfg(windows)]
    {
        if !is_process_elevated() {
            return false;
        }
        let bin_dir = install_dir.join("bin");
        if bin_dir.is_dir() {
            let _ = harden_service_path_dacl(&bin_dir, true);
        }
        if let Some(host_bin) = resolve_host_bin_in_dir(install_dir) {
            if let Some(parent) = host_bin.parent() {
                if parent != bin_dir {
                    let _ = harden_service_path_dacl(parent, true);
                }
            }
            let _ = harden_service_path_dacl(&host_bin, false);
            let machine_id_path = if canonical_machine_identity_path().is_file() {
                canonical_machine_identity_path()
            } else {
                let user_id_candidate = resolve_user_identity_candidate();
                mirror_identity_to_machine_path(user_id_candidate.as_deref())
            };
            let pd_dir = program_data_qlink_dir();
            if pd_dir.is_dir() {
                let _ = harden_service_path_dacl(&pd_dir, true);
            }

            let mut cmd = Command::new(&host_bin);
            cmd.arg("--install-service");
            // On upgrades where `QlinkHostService` already has a custom `--hub-url` configured,
            // omit `--hub-url` so `service_win::preserve_upgrade_service_args` preserves the user's
            // existing Hub settings while migrating `--identity` to `%ProgramData%\Qlink\host-identity.json`.
            // On fresh or unconfigured installs, pass the default Hub URL + machine identity so the
            // service immediately registers as `SERVICE_AUTO_START` under SYSTEM with boot network deps.
            let already_configured = Command::new("sc.exe")
                .args(["qc", "QlinkHostService"])
                .creation_flags(CREATE_NO_WINDOW)
                .output()
                .ok()
                .filter(|o| o.status.success())
                .is_some_and(|o| String::from_utf8_lossy(&o.stdout).contains("--hub-url"));
            if !already_configured {
                cmd.arg("--hub-url").arg("wss://8.156.41.13/ws");
            }
            cmd.arg("--identity").arg(&machine_id_path);
            cmd.creation_flags(CREATE_NO_WINDOW)
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null());
            if cmd.status().map(|s| s.success()).unwrap_or(false) {
                // Defense-in-depth: ensure AUTO_START, boot network dependencies, and 3-tier restart.
                let _ = Command::new("sc.exe")
                    .args(["config", HOST_SERVICE_NAME, "start=", "auto", "depend=", "Tcpip/Dnscache/NlaSvc"])
                    .creation_flags(CREATE_NO_WINDOW)
                    .stdin(Stdio::null())
                    .stdout(Stdio::null())
                    .stderr(Stdio::null())
                    .status();
                let _ = Command::new("sc.exe")
                    .args([
                        "failure",
                        HOST_SERVICE_NAME,
                        "reset=",
                        "3600",
                        "actions=",
                        "restart/3000/restart/5000/restart/10000",
                    ])
                    .creation_flags(CREATE_NO_WINDOW)
                    .stdin(Stdio::null())
                    .stdout(Stdio::null())
                    .stderr(Stdio::null())
                    .status();
                return true;
            }
        }
        // Fallback: apply SAS policy & firewall rules directly only if `--install-service` failed or exe is missing.
        ensure_software_sas_policy();
        ensure_firewall_rules(install_dir);
        false
    }
    #[cfg(not(windows))]
    {
        let _ = install_dir;
        false
    }
}

/// Best-effort stop & remove `QlinkHostService` during uninstall.
pub fn uninstall_host_service(install_dir: Option<&Path>) {
    #[cfg(windows)]
    {
        if let Some(dir) = install_dir {
            if let Some(host_bin) = resolve_host_bin_in_dir(dir) {
                let mut cmd = Command::new(&host_bin);
                cmd.arg("--uninstall-service")
                    .creation_flags(CREATE_NO_WINDOW)
                    .stdin(Stdio::null())
                    .stdout(Stdio::null())
                    .stderr(Stdio::null());
                let _ = cmd.status();
            }
        }
        stop_host_service();
        let mut del = Command::new("sc");
        del.args(["delete", HOST_SERVICE_NAME])
            .creation_flags(CREATE_NO_WINDOW)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        let _ = del.status();
    }
    #[cfg(not(windows))]
    {
        let _ = install_dir;
    }
}

#[cfg(windows)]
#[repr(C)]
struct ProcessEntry32W {
    dw_size: u32,
    cnt_usage: u32,
    th32_process_id: u32,
    th32_default_heap_id: usize,
    th32_module_id: u32,
    cnt_threads: u32,
    th32_parent_process_id: u32,
    pc_pri_class_base: i32,
    dw_flags: u32,
    sz_exe_file: [u16; 260],
}

const TARGET_IMAGES: &[&str] = &[
    "Qlink.exe",
    "qlink-desktop.exe",
    "qlink-host-win.exe",
    "qlink-hub.exe",
    "qlink-viewer-win.exe",
];

fn collect_protected_pids(
    self_pid: u32,
    entries: &[(u32, u32, String)],
) -> std::collections::HashSet<u32> {
    let info_map: std::collections::HashMap<u32, (u32, &str)> = entries
        .iter()
        .map(|(pid, ppid, name)| (*pid, (*ppid, name.as_str())))
        .collect();
    let mut protected = std::collections::HashSet::new();
    let mut visited = std::collections::HashSet::new();
    let mut cur = self_pid;
    for _ in 0..64 {
        if cur == 0 || !visited.insert(cur) {
            break;
        }
        let is_target_qlink = info_map.get(&cur).is_some_and(|(_, name)| {
            TARGET_IMAGES
                .iter()
                .any(|img| name.eq_ignore_ascii_case(img))
        });
        // Always protect self and non-target ancestors (e.g. `Qlink-setup.exe`),
        // but never protect target Qlink binaries (`qlink-host-win.exe`, `Qlink.exe`) being replaced.
        if cur == self_pid || !is_target_qlink {
            protected.insert(cur);
        }
        match info_map.get(&cur).map(|(ppid, _)| *ppid) {
            Some(ppid) if ppid != 0 => cur = ppid,
            _ => break,
        }
    }
    protected
}

#[cfg(windows)]
fn snapshot_process_entries() -> Vec<(u32, u32, String)> {
    const TH32CS_SNAPPROCESS: u32 = 0x0000_0002;
    const INVALID_HANDLE_VALUE: isize = -1;

    #[link(name = "kernel32")]
    extern "system" {
        fn CreateToolhelp32Snapshot(dw_flags: u32, th32_process_id: u32) -> *mut c_void;
        fn Process32FirstW(h_snapshot: *mut c_void, lppe: *mut ProcessEntry32W) -> i32;
        fn Process32NextW(h_snapshot: *mut c_void, lppe: *mut ProcessEntry32W) -> i32;
    }

    let mut out = Vec::new();
    unsafe {
        let snap = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0);
        if snap.is_null() || snap as isize == INVALID_HANDLE_VALUE {
            return out;
        }
        let mut pe: ProcessEntry32W = std::mem::zeroed();
        pe.dw_size = std::mem::size_of::<ProcessEntry32W>() as u32;
        if Process32FirstW(snap, &mut pe) != 0 {
            loop {
                let end = pe
                    .sz_exe_file
                    .iter()
                    .position(|&c| c == 0)
                    .unwrap_or(pe.sz_exe_file.len());
                let name = String::from_utf16_lossy(&pe.sz_exe_file[..end]);
                out.push((pe.th32_process_id, pe.th32_parent_process_id, name));
                if Process32NextW(snap, &mut pe) == 0 {
                    break;
                }
            }
        }
        let _ = CloseHandle(snap);
    }
    out
}

#[cfg(windows)]
fn is_any_image_running(images: &[&str]) -> bool {
    let entries = snapshot_process_entries();
    let protected = collect_protected_pids(std::process::id(), &entries);
    entries.iter().any(|(pid, _, name)| {
        !protected.contains(pid)
            && images.iter().any(|img| name.eq_ignore_ascii_case(img))
    })
}

#[cfg(windows)]
fn signal_desktop_graceful_exit_event() {
    const EVENT_MODIFY_STATE: u32 = 0x0002;
    #[link(name = "kernel32")]
    extern "system" {
        fn OpenEventW(desired_access: u32, inherit: i32, name: *const u16) -> *mut c_void;
        fn SetEvent(handle: *mut c_void) -> i32;
        fn WTSGetActiveConsoleSessionId() -> u32;
    }

    let mut names = vec![
        r"Global\QlinkDesktopGracefulExit".to_string(),
        r"Local\QlinkDesktopGracefulExit".to_string(),
    ];
    let active_sid = unsafe { WTSGetActiveConsoleSessionId() };
    if active_sid != 0 && active_sid != 0xFFFF_FFFF {
        names.push(format!(r"Session\{active_sid}\QlinkDesktopGracefulExit"));
    }

    for name in names {
        let wide = to_wide(&name);
        unsafe {
            let h = OpenEventW(EVENT_MODIFY_STATE, 0, wide.as_ptr());
            if !h.is_null() {
                let _ = SetEvent(h);
                let _ = CloseHandle(h);
            }
        }
    }
}

/// Signals running `Qlink.exe` / `qlink-desktop.exe` instances across sessions via the named
/// Win32 graceful-exit event (with gentle non-forced `taskkill /IM` fallback for older builds),
/// waiting up to 2.5s so Tauri cleanly removes its system tray icon before force termination.
#[cfg(windows)]
fn request_graceful_desktop_close() {
    signal_desktop_graceful_exit_event();
    for image in ["Qlink.exe", "qlink-desktop.exe"] {
        let _ = Command::new("taskkill")
            .args(["/IM", image])
            .creation_flags(CREATE_NO_WINDOW)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();
    }
    // Wait up to 2.5s for graceful exit & tray icon cleanup before falling back to hard kill.
    for _ in 0..10 {
        if !is_any_image_running(&["Qlink.exe", "qlink-desktop.exe"]) {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(250));
    }
}

/// Matches a `msedgewebview2.exe` command line belonging to Qlink Desktop (`io.qlink.desktop`,
/// including `.dev`/`.lab` channels), case-insensitively and across `/` or `\` path separators,
/// while strictly excluding other applications (and the installer's own `io.qlink.setup`).
fn is_qlink_webview2_cmdline(cmdline: &str) -> bool {
    let normalized = cmdline.replace('/', "\\").to_ascii_lowercase();
    const NEEDLE: &str = "io.qlink.desktop";
    let bytes = normalized.as_bytes();
    let mut search_from = 0usize;
    while let Some(rel) = normalized[search_from..].find(NEEDLE) {
        let start = search_from + rel;
        let end = start + NEEDLE.len();
        let valid_prefix = start == 0
            || matches!(bytes[start - 1], b'\\' | b'"' | b'=' | b' ' | b'\t');
        let tail = &bytes[end..];
        let valid_suffix = tail.is_empty()
            || matches!(tail[0], b'\\' | b'"' | b' ' | b'\t')
            || (tail.starts_with(b".dev")
                && (tail.len() == 4 || matches!(tail[4], b'\\' | b'"' | b' ' | b'\t')))
            || (tail.starts_with(b".lab")
                && (tail.len() == 4 || matches!(tail[4], b'\\' | b'"' | b' ' | b'\t')));
        if valid_prefix && valid_suffix {
            return true;
        }
        search_from = start + 1;
    }
    false
}

#[cfg(windows)]
struct WinHandleGuard(*mut c_void);

#[cfg(windows)]
impl WinHandleGuard {
    fn new(handle: *mut c_void) -> Option<Self> {
        if handle.is_null() || handle as isize == -1 {
            None
        } else {
            Some(Self(handle))
        }
    }

    fn raw(&self) -> *mut c_void {
        self.0
    }
}

#[cfg(windows)]
impl Drop for WinHandleGuard {
    fn drop(&mut self) {
        if !self.0.is_null() && self.0 as isize != -1 {
            unsafe {
                let _ = CloseHandle(self.0);
            }
        }
    }
}

#[cfg(windows)]
struct WinEnvBlockGuard(*mut c_void);

#[cfg(windows)]
impl WinEnvBlockGuard {
    fn new(env_block: *mut c_void) -> Option<Self> {
        if env_block.is_null() {
            None
        } else {
            Some(Self(env_block))
        }
    }

    fn raw(&self) -> *mut c_void {
        self.0
    }
}

#[cfg(windows)]
impl Drop for WinEnvBlockGuard {
    fn drop(&mut self) {
        #[link(name = "userenv")]
        extern "system" {
            fn DestroyEnvironmentBlock(environment: *mut c_void) -> i32;
        }
        if !self.0.is_null() {
            unsafe {
                let _ = DestroyEnvironmentBlock(self.0);
            }
        }
    }
}

#[cfg(windows)]
fn query_process_command_line_from_handle(handle: *mut c_void) -> Option<String> {
    const PROCESS_COMMAND_LINE_INFORMATION: u32 = 60;
    const STATUS_BUFFER_OVERFLOW: i32 = 0x8000_0005u32 as i32;
    const STATUS_INFO_LENGTH_MISMATCH: i32 = 0xC000_0004u32 as i32;
    const STATUS_BUFFER_TOO_SMALL: i32 = 0xC000_0023u32 as i32;
    const MAX_CMDLINE_BUF_BYTES: usize = 68 * 1024;

    #[repr(C)]
    struct UnicodeString {
        length: u16,
        maximum_length: u16,
        buffer: *const u16,
    }

    #[link(name = "ntdll")]
    extern "system" {
        fn NtQueryInformationProcess(
            process_handle: *mut c_void,
            process_information_class: u32,
            process_information: *mut c_void,
            process_information_length: u32,
            return_length: *mut u32,
        ) -> i32;
    }

    let word_size = std::mem::size_of::<usize>();
    let mut words: Vec<usize> = vec![0; 128];
    for _ in 0..2 {
        let buf_bytes = words.len() * word_size;
        let mut ret_len: u32 = 0;
        let status = unsafe {
            NtQueryInformationProcess(
                handle,
                PROCESS_COMMAND_LINE_INFORMATION,
                words.as_mut_ptr() as *mut c_void,
                buf_bytes as u32,
                &mut ret_len,
            )
        };
        if status >= 0 {
            if buf_bytes < std::mem::size_of::<UnicodeString>() {
                return None;
            }
            let us = unsafe { std::ptr::read(words.as_ptr() as *const UnicodeString) };
            let str_len_bytes = us.length as usize;
            if us.buffer.is_null() || str_len_bytes == 0 || str_len_bytes % 2 != 0 {
                return None;
            }
            let buf_start = words.as_ptr() as usize;
            let buf_end = buf_start + buf_bytes;
            let str_start = us.buffer as usize;
            if str_start % std::mem::align_of::<u16>() != 0
                || str_start < buf_start
                || str_start
                    .checked_add(str_len_bytes)
                    .map_or(true, |end| end > buf_end)
            {
                return None;
            }
            let slice = unsafe { std::slice::from_raw_parts(us.buffer, str_len_bytes / 2) };
            return Some(String::from_utf16_lossy(slice));
        }
        if matches!(
            status,
            STATUS_INFO_LENGTH_MISMATCH | STATUS_BUFFER_TOO_SMALL | STATUS_BUFFER_OVERFLOW
        ) && ret_len > 0
        {
            let needed = (ret_len as usize).min(MAX_CMDLINE_BUF_BYTES);
            if needed <= buf_bytes {
                break;
            }
            words.resize((needed + word_size - 1) / word_size, 0);
            continue;
        }
        break;
    }
    None
}

#[cfg(windows)]
fn query_process_command_line(pid: u32) -> Option<String> {
    const PROCESS_QUERY_LIMITED_INFORMATION: u32 = 0x1000;
    let guard = unsafe { WinHandleGuard::new(OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid)) }?;
    query_process_command_line_from_handle(guard.raw())
}

#[cfg(windows)]
fn find_qlink_webview2_pids() -> Vec<u32> {
    let entries = snapshot_process_entries();
    let protected = collect_protected_pids(std::process::id(), &entries);
    let mut pids = Vec::new();
    for (pid, _, name) in entries {
        if protected.contains(&pid) {
            continue;
        }
        if !name.eq_ignore_ascii_case("msedgewebview2.exe") {
            continue;
        }
        if let Some(cmdline) = query_process_command_line(pid) {
            if is_qlink_webview2_cmdline(&cmdline) {
                pids.push(pid);
            }
        }
    }
    pids
}

/// Polls up to 2.0s (100ms interval) for Qlink Desktop's WebView2 subprocesses to release the
/// `io.qlink.desktop` user-data-dir lock after `Qlink.exe` exits. Only if residual Qlink WebView2
/// processes remain after the timeout are they terminated, strictly filtered by command line.
#[cfg(windows)]
fn wait_and_cleanup_qlink_webview2_processes() {
    const PROCESS_TERMINATE: u32 = 0x0001;
    const PROCESS_QUERY_LIMITED_INFORMATION: u32 = 0x1000;
    const SYNCHRONIZE: u32 = 0x0010_0000;
    const POLL_INTERVAL_MS: u64 = 100;
    const MAX_POLL_ATTEMPTS: usize = 20;

    #[link(name = "kernel32")]
    extern "system" {
        fn TerminateProcess(process: *mut c_void, exit_code: u32) -> i32;
    }

    for _ in 0..MAX_POLL_ATTEMPTS {
        if find_qlink_webview2_pids().is_empty() {
            return;
        }
        std::thread::sleep(std::time::Duration::from_millis(POLL_INTERVAL_MS));
    }

    let residual = find_qlink_webview2_pids();
    for pid in residual {
        unsafe {
            let mut has_sync = true;
            let mut guard = WinHandleGuard::new(OpenProcess(
                PROCESS_QUERY_LIMITED_INFORMATION | PROCESS_TERMINATE | SYNCHRONIZE,
                0,
                pid,
            ));
            if guard.is_none() {
                has_sync = false;
                guard = WinHandleGuard::new(OpenProcess(
                    PROCESS_QUERY_LIMITED_INFORMATION | PROCESS_TERMINATE,
                    0,
                    pid,
                ));
            }
            let Some(guard) = guard else {
                continue;
            };
            // Re-verify command line on the opened handle to eliminate any PID-reuse risk.
            let still_qlink_wv2 = query_process_command_line_from_handle(guard.raw())
                .map(|cmd| is_qlink_webview2_cmdline(&cmd))
                .unwrap_or(false);
            if !still_qlink_wv2 {
                continue;
            }
            let _ = TerminateProcess(guard.raw(), 1);
            if has_sync {
                let _ = WaitForSingleObject(guard.raw(), 1500);
            }
        }
    }
}

pub fn stop_qlink_processes() {
    #[cfg(windows)]
    {
        const PROCESS_TERMINATE: u32 = 0x0001;
        const SYNCHRONIZE: u32 = 0x0010_0000;

        #[link(name = "kernel32")]
        extern "system" {
            fn OpenProcess(desired_access: u32, inherit: i32, pid: u32) -> *mut c_void;
            fn TerminateProcess(process: *mut c_void, exit_code: u32) -> i32;
            fn WaitForSingleObject(handle: *mut c_void, millis: u32) -> u32;
        }

        request_graceful_desktop_close();
        stop_host_service();

        // Enumerate via Toolhelp snapshot and terminate matching Qlink processes individually,
        // NEVER using `taskkill /T`, protecting self and non-target ancestors (`Qlink-setup.exe`)
        // while still terminating target Qlink binaries (`qlink-host-win.exe` / `Qlink.exe`)
        // even if they spawned this detached updater.
        let entries = snapshot_process_entries();
        let protected = collect_protected_pids(std::process::id(), &entries);
        for (pid, _, name) in entries {
            if protected.contains(&pid) {
                continue;
            }
            if !TARGET_IMAGES.iter().any(|img| name.eq_ignore_ascii_case(img)) {
                continue;
            }
            unsafe {
                let mut handle = OpenProcess(PROCESS_TERMINATE | SYNCHRONIZE, 0, pid);
                let has_sync = !handle.is_null();
                if handle.is_null() {
                    handle = OpenProcess(PROCESS_TERMINATE, 0, pid);
                }
                if !handle.is_null() {
                    let _ = TerminateProcess(handle, 1);
                    if has_sync {
                        let _ = WaitForSingleObject(handle, 3000);
                    }
                    let _ = CloseHandle(handle);
                }
            }
        }

        wait_and_cleanup_qlink_webview2_processes();
    }
}

pub fn is_system_program_dir(dir: &Path) -> bool {
    let lower = dir.to_string_lossy().to_ascii_lowercase();
    lower.contains(r"\program files") || lower.contains(r"\windows\")
}

pub fn desktop_shortcut_path(all_users: bool) -> Option<PathBuf> {
    if all_users {
        if let Ok(pub_dir) = std::env::var("PUBLIC") {
            return Some(PathBuf::from(pub_dir).join("Desktop").join(SHORTCUT_FILE_NAME));
        }
    }
    if let Ok(profile) = std::env::var("USERPROFILE") {
        return Some(PathBuf::from(profile).join("Desktop").join(SHORTCUT_FILE_NAME));
    }
    None
}

pub fn start_menu_shortcut_path(all_users: bool) -> Option<PathBuf> {
    let rel = format!(r"Microsoft\Windows\Start Menu\Programs\{APP_FOLDER_NAME}\{SHORTCUT_FILE_NAME}");
    if all_users {
        if let Ok(prog_data) = std::env::var("ProgramData") {
            return Some(PathBuf::from(prog_data).join(&rel));
        }
    }
    if let Ok(appdata) = std::env::var("APPDATA") {
        return Some(PathBuf::from(appdata).join(&rel));
    }
    None
}

pub fn create_shortcut(
    lnk_path: &Path,
    target_exe: &Path,
    working_dir: &Path,
    description: &str,
) -> Result<(), String> {
    #[cfg(windows)]
    {
        if let Some(parent) = lnk_path.parent() {
            fs::create_dir_all(parent).map_err(|e| format!("创建快捷方式目录失败: {e}"))?;
        }
        let ps_script = "$w = New-Object -ComObject WScript.Shell; \
            $s = $w.CreateShortcut($env:QLINK_LNK); \
            $s.TargetPath = $env:QLINK_TARGET; \
            $s.WorkingDirectory = $env:QLINK_WORKDIR; \
            $s.IconLocation = ($env:QLINK_TARGET + ',0'); \
            $s.Description = $env:QLINK_DESC; \
            $s.Save()";
        let mut cmd = Command::new("powershell");
        cmd.args([
            "-NoProfile",
            "-NonInteractive",
            "-ExecutionPolicy",
            "Bypass",
            "-Command",
            ps_script,
        ])
        .env("QLINK_LNK", lnk_path)
        .env("QLINK_TARGET", target_exe)
        .env("QLINK_WORKDIR", working_dir)
        .env("QLINK_DESC", description)
        .creation_flags(CREATE_NO_WINDOW)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
        let st = cmd.status().map_err(|e| format!("创建快捷方式失败: {e}"))?;
        if !st.success() {
            return Err("写入系统快捷方式失败".into());
        }
    }
    Ok(())
}

pub fn remove_shortcuts() {
    for all_users in [false, true] {
        if let Some(desk) = desktop_shortcut_path(all_users) {
            let _ = fs::remove_file(desk);
        }
        if let Some(sm) = start_menu_shortcut_path(all_users) {
            let _ = fs::remove_file(&sm);
            if let Some(parent) = sm.parent() {
                let _ = fs::remove_dir(parent);
            }
        }
    }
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
fn build_autostart_task_xml(exe_path: &Path) -> String {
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

pub fn has_existing_autostart() -> bool {
    #[cfg(windows)]
    {
        let mut task_cmd = Command::new("schtasks");
        task_cmd.creation_flags(CREATE_NO_WINDOW);
        task_cmd.args(["/Query", "/TN", AUTOSTART_TASK_NAME, "/XML"]);
        if let Ok(out) = task_cmd.output() {
            if out.status.success() {
                let xml = decode_schtasks_output(&out.stdout);
                return !xml.to_ascii_lowercase().contains("<enabled>false</enabled>");
            }
        }
        false
    }
    #[cfg(not(windows))]
    {
        false
    }
}

pub fn set_autostart_registry(exe_path: &Path, enabled: bool) {
    #[cfg(windows)]
    {
        // Always clean legacy HKCU\Run entry (Windows blocks requireAdministrator exes in HKCU\Run)
        unsafe {
            let sub = to_wide(r"Software\Microsoft\Windows\CurrentVersion\Run");
            let mut hkey: isize = 0;
            let st = RegCreateKeyExW(
                HKEY_CURRENT_USER,
                sub.as_ptr(),
                0,
                std::ptr::null(),
                0,
                KEY_WRITE,
                std::ptr::null(),
                &mut hkey,
                std::ptr::null_mut(),
            );
            if st == 0 && hkey != 0 {
                let vn = to_wide(AUTOSTART_REG_NAME);
                let _ = RegDeleteValueW(hkey, vn.as_ptr());
                RegCloseKey(hkey);
            }
        }
        if enabled {
            let xml = build_autostart_task_xml(exe_path);
            let xml_bytes = encode_utf16le_with_bom(&xml);
            let stamp = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0);
            let tmp_xml = std::env::temp_dir().join(format!(
                "qlink-setup-autostart-{}-{}.xml",
                std::process::id(),
                stamp
            ));
            if fs::write(&tmp_xml, &xml_bytes).is_ok() {
                let mut task_cmd = Command::new("schtasks");
                task_cmd.creation_flags(CREATE_NO_WINDOW);
                task_cmd
                    .arg("/Create")
                    .arg("/TN")
                    .arg(AUTOSTART_TASK_NAME)
                    .arg("/XML")
                    .arg(&tmp_xml)
                    .arg("/F");
                let _ = task_cmd.output();
                let _ = fs::remove_file(&tmp_xml);
            }
        } else {
            let mut del_task = Command::new("schtasks");
            del_task.creation_flags(CREATE_NO_WINDOW);
            del_task.args(["/Delete", "/TN", AUTOSTART_TASK_NAME, "/F"]);
            let _ = del_task.output();
        }
    }
    #[cfg(not(windows))]
    {
        let _ = (exe_path, enabled);
    }
}

pub fn write_uninstall_registry(
    use_hklm: bool,
    install_dir: &Path,
    version: &str,
    estimated_kb: u32,
    exe_path: &Path,
    uninstaller_path: &Path,
) {
    #[cfg(windows)]
    unsafe {
        let root = if use_hklm {
            HKEY_LOCAL_MACHINE
        } else {
            HKEY_CURRENT_USER
        };
        let sub = to_wide(UNINSTALL_REG_KEY);
        let mut hkey: isize = 0;
        let st = RegCreateKeyExW(
            root,
            sub.as_ptr(),
            0,
            std::ptr::null(),
            0,
            KEY_WRITE,
            std::ptr::null(),
            &mut hkey,
            std::ptr::null_mut(),
        );
        if st == 0 && hkey != 0 {
            let install_str = install_dir.to_string_lossy().to_string();
            let icon_str = format!("{},0", exe_path.display());
            let uninst_cmd = format!(
                "\"{}\" --uninstall --install-dir \"{}\"",
                uninstaller_path.display(),
                install_str
            );
            reg_set_string(hkey, "DisplayName", APP_DISPLAY_NAME);
            reg_set_string(hkey, "DisplayVersion", version);
            reg_set_string(hkey, "Publisher", "Qlink");
            reg_set_string(hkey, "DisplayIcon", &icon_str);
            reg_set_string(hkey, "InstallLocation", &install_str);
            reg_set_string(hkey, "UninstallString", &uninst_cmd);
            reg_set_string(hkey, "QuietUninstallString", &uninst_cmd);
            reg_set_dword(hkey, "EstimatedSize", estimated_kb.max(1024));
            reg_set_dword(hkey, "NoModify", 1);
            reg_set_dword(hkey, "NoRepair", 1);
            RegCloseKey(hkey);
        }
    }
    #[cfg(not(windows))]
    {
        let _ = (use_hklm, install_dir, version, estimated_kb, exe_path, uninstaller_path);
    }
}

pub fn remove_uninstall_registry() {
    #[cfg(windows)]
    unsafe {
        let sub = to_wide(r"Software\Microsoft\Windows\CurrentVersion\Uninstall\Qlink");
        let _ = RegDeleteTreeW(HKEY_CURRENT_USER, sub.as_ptr());
        let _ = RegDeleteTreeW(HKEY_LOCAL_MACHINE, sub.as_ptr());
    }
}

pub fn refresh_shell_icons() {
    #[cfg(windows)]
    unsafe {
        SHChangeNotify(0x0800_0000, 0, std::ptr::null(), std::ptr::null());
    }
}

#[cfg(windows)]
fn current_process_session_id() -> Option<u32> {
    #[link(name = "kernel32")]
    extern "system" {
        fn GetCurrentProcessId() -> u32;
        fn ProcessIdToSessionId(pid: u32, session_id: *mut u32) -> i32;
    }
    let mut sid: u32 = 0;
    let ok = unsafe { ProcessIdToSessionId(GetCurrentProcessId(), &mut sid) };
    if ok != 0 { Some(sid) } else { None }
}

/// Builds an explicitly quoted Windows command line for launching `exe_path` via
/// `CreateProcessWithTokenW` / `CreateProcessAsUserW` (escaping embedded quotes and trailing
/// backslashes per Win32 rules), optionally appending `--minimized`.
fn build_deelevated_command_line(exe_path: &Path, minimized: bool) -> String {
    let raw = exe_path.to_string_lossy();
    let mut out = String::with_capacity(raw.len() + if minimized { 14 } else { 2 });
    out.push('"');
    let mut bs = 0usize;
    for ch in raw.chars() {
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
    if minimized {
        out.push_str(" --minimized");
    }
    out
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum LaunchStrategy {
    /// Session 0 or `LOCAL SYSTEM` (even in Session 1): MUST only launch via
    /// `WTSQueryUserToken + CreateProcessAsUserW` under the active user token, never as SYSTEM.
    ActiveUserSessionOnly,
    /// Interactive elevated non-SYSTEM installer: de-elevate via `explorer.exe`, with direct fallback.
    DeelevatedOrDirect,
    /// Interactive standard-privilege user installer: launch directly.
    Direct,
}

fn select_qlink_launch_strategy(
    session_id: Option<u32>,
    running_as_system: bool,
    elevated: bool,
) -> LaunchStrategy {
    if session_id == Some(0) || running_as_system {
        LaunchStrategy::ActiveUserSessionOnly
    } else if elevated {
        LaunchStrategy::DeelevatedOrDirect
    } else {
        LaunchStrategy::Direct
    }
}

#[cfg(windows)]
#[repr(C)]
struct StartupInfoW {
    cb: u32,
    lp_reserved: *mut u16,
    lp_desktop: *mut u16,
    lp_title: *mut u16,
    dw_x: u32,
    dw_y: u32,
    dw_x_size: u32,
    dw_y_size: u32,
    dw_x_count_chars: u32,
    dw_y_count_chars: u32,
    dw_fill_attribute: u32,
    dw_flags: u32,
    w_show_window: u16,
    cb_reserved2: u16,
    lp_reserved2: *mut u8,
    h_std_input: *mut c_void,
    h_std_output: *mut c_void,
    h_std_error: *mut c_void,
}

#[cfg(windows)]
#[repr(C)]
struct ProcessInformation {
    h_process: *mut c_void,
    h_thread: *mut c_void,
    dw_process_id: u32,
    dw_thread_id: u32,
}

/// Launches `exe_path` in the active interactive user desktop session (Session 1+) when invoked
/// from a Session 0 `LOCAL SYSTEM` headless updater. Never launches GUI into Session 0.
#[cfg(windows)]
fn launch_in_active_user_session(exe_path: &Path) -> Result<(), String> {
    const CREATE_UNICODE_ENVIRONMENT: u32 = 0x0000_0400;
    const TOKEN_ALL_ACCESS: u32 = 0x000F_01FF;
    const SECURITY_IMPERSONATION: u32 = 2;
    const TOKEN_PRIMARY: u32 = 1;

    #[link(name = "kernel32")]
    extern "system" {
        fn WTSGetActiveConsoleSessionId() -> u32;
    }
    #[link(name = "wtsapi32")]
    extern "system" {
        fn WTSQueryUserToken(session_id: u32, token: *mut *mut c_void) -> i32;
    }
    #[link(name = "advapi32")]
    extern "system" {
        fn DuplicateTokenEx(
            existing_token: *mut c_void,
            desired_access: u32,
            token_attributes: *const c_void,
            impersonation_level: u32,
            token_type: u32,
            new_token: *mut *mut c_void,
        ) -> i32;
        fn CreateProcessAsUserW(
            token: *mut c_void,
            application_name: *const u16,
            command_line: *mut u16,
            process_attributes: *const c_void,
            thread_attributes: *const c_void,
            inherit_handles: i32,
            creation_flags: u32,
            environment: *mut c_void,
            current_directory: *const u16,
            startup_info: *const StartupInfoW,
            process_info: *mut ProcessInformation,
        ) -> i32;
    }
    #[link(name = "userenv")]
    extern "system" {
        fn CreateEnvironmentBlock(
            environment: *mut *mut c_void,
            token: *mut c_void,
            inherit: i32,
        ) -> i32;
        fn DestroyEnvironmentBlock(environment: *mut c_void) -> i32;
    }

    unsafe {
        let active_sid = WTSGetActiveConsoleSessionId();
        if active_sid == 0 || active_sid == 0xFFFF_FFFF {
            // Pre-login console (no interactive user logged in yet): QlinkHostService is already
            // running under SYSTEM, so cleanly skip launching the user-session GUI.
            eprintln!(
                "[qlink-setup] no active interactive console session (sid={active_sid:#x}), skipping GUI relaunch"
            );
            return Ok(());
        }
        let mut user_token: *mut c_void = std::ptr::null_mut();
        if WTSQueryUserToken(active_sid, &mut user_token) == 0 || user_token.is_null() {
            // No user logged into the console yet (lock/login screen) — not an error.
            eprintln!(
                "[qlink-setup] WTSQueryUserToken unavailable for session {active_sid} (pre-login/lock screen), skipping GUI relaunch"
            );
            return Ok(());
        }
        let mut primary_token: *mut c_void = std::ptr::null_mut();
        let dup_ok = DuplicateTokenEx(
            user_token,
            TOKEN_ALL_ACCESS,
            std::ptr::null(),
            SECURITY_IMPERSONATION,
            TOKEN_PRIMARY,
            &mut primary_token,
        );
        let _ = CloseHandle(user_token);
        if dup_ok == 0 || primary_token.is_null() {
            return Err("DuplicateTokenEx 失败，无法在用户会话重启 Qlink".into());
        }

        let mut env_block: *mut c_void = std::ptr::null_mut();
        let env_ok = CreateEnvironmentBlock(&mut env_block, primary_token, 0);
        let mut desktop = to_wide(r"winsta0\default");
        let app = to_wide_path(exe_path);
        let mut cmdline = to_wide(&build_deelevated_command_line(exe_path, true));
        let dir = exe_path.parent().map(to_wide_path);

        let si = StartupInfoW {
            cb: std::mem::size_of::<StartupInfoW>() as u32,
            lp_reserved: std::ptr::null_mut(),
            lp_desktop: desktop.as_mut_ptr(),
            lp_title: std::ptr::null_mut(),
            dw_x: 0,
            dw_y: 0,
            dw_x_size: 0,
            dw_y_size: 0,
            dw_x_count_chars: 0,
            dw_y_count_chars: 0,
            dw_fill_attribute: 0,
            dw_flags: 0,
            w_show_window: 0,
            cb_reserved2: 0,
            lp_reserved2: std::ptr::null_mut(),
            h_std_input: std::ptr::null_mut(),
            h_std_output: std::ptr::null_mut(),
            h_std_error: std::ptr::null_mut(),
        };
        let mut pi = ProcessInformation {
            h_process: std::ptr::null_mut(),
            h_thread: std::ptr::null_mut(),
            dw_process_id: 0,
            dw_thread_id: 0,
        };
        let flags = if env_ok != 0 && !env_block.is_null() {
            CREATE_UNICODE_ENVIRONMENT
        } else {
            0
        };
        let created = CreateProcessAsUserW(
            primary_token,
            app.as_ptr(),
            cmdline.as_mut_ptr(),
            std::ptr::null(),
            std::ptr::null(),
            0,
            flags,
            if env_ok != 0 { env_block } else { std::ptr::null_mut() },
            dir.as_ref().map_or(std::ptr::null(), |d| d.as_ptr()),
            &si,
            &mut pi,
        );
        if env_ok != 0 && !env_block.is_null() {
            let _ = DestroyEnvironmentBlock(env_block);
        }
        let _ = CloseHandle(primary_token);
        if created != 0 {
            if !pi.h_thread.is_null() {
                let _ = CloseHandle(pi.h_thread);
            }
            if !pi.h_process.is_null() {
                let _ = CloseHandle(pi.h_process);
            }
            Ok(())
        } else {
            Err("CreateProcessAsUserW 在交互会话拉起 Qlink 失败".into())
        }
    }
}

/// De-elevates from an elevated interactive installer to the standard Medium-IL user token
/// borrowed from `explorer.exe` (`GetShellWindow`), so `Qlink.exe` and its WebView2 user-data-dir
/// do not launch elevated (which causes WebView2 profile/GPU black-screen conflicts after update).
#[cfg(windows)]
fn launch_deelevated_via_explorer(exe_path: &Path, minimized: bool) -> Result<(), String> {
    const PROCESS_QUERY_LIMITED_INFORMATION: u32 = 0x1000;
    const TOKEN_ASSIGN_PRIMARY: u32 = 0x0001;
    const TOKEN_DUPLICATE: u32 = 0x0002;
    const TOKEN_QUERY: u32 = 0x0008;
    const TOKEN_ADJUST_DEFAULT: u32 = 0x0080;
    const TOKEN_ADJUST_SESSIONID: u32 = 0x0100;
    const SECURITY_IMPERSONATION: u32 = 2;
    const TOKEN_PRIMARY: u32 = 1;
    const LOGON_WITH_PROFILE: u32 = 0x0000_0001;
    const CREATE_UNICODE_ENVIRONMENT: u32 = 0x0000_0400;
    const STARTF_USESHOWWINDOW: u32 = 0x0000_0001;
    const SW_SHOWNORMAL: u16 = 1;
    const SW_SHOWMINNOACTIVE: u16 = 7;

    #[link(name = "user32")]
    extern "system" {
        fn GetShellWindow() -> *mut c_void;
        fn GetWindowThreadProcessId(hwnd: *mut c_void, process_id: *mut u32) -> u32;
    }
    #[link(name = "kernel32")]
    extern "system" {
        fn GetLastError() -> u32;
    }
    #[link(name = "advapi32")]
    extern "system" {
        fn DuplicateTokenEx(
            existing_token: *mut c_void,
            desired_access: u32,
            token_attributes: *const c_void,
            impersonation_level: u32,
            token_type: u32,
            new_token: *mut *mut c_void,
        ) -> i32;
        fn CreateProcessWithTokenW(
            token: *mut c_void,
            logon_flags: u32,
            application_name: *const u16,
            command_line: *mut u16,
            creation_flags: u32,
            environment: *mut c_void,
            current_directory: *const u16,
            startup_info: *const StartupInfoW,
            process_info: *mut ProcessInformation,
        ) -> i32;
    }
    #[link(name = "userenv")]
    extern "system" {
        fn CreateEnvironmentBlock(
            environment: *mut *mut c_void,
            token: *mut c_void,
            inherit: i32,
        ) -> i32;
    }

    unsafe {
        let shell_hwnd = GetShellWindow();
        if shell_hwnd.is_null() {
            return Err("GetShellWindow 返回空句柄".into());
        }
        let mut shell_pid: u32 = 0;
        let _ = GetWindowThreadProcessId(shell_hwnd, &mut shell_pid);
        if shell_pid == 0 {
            return Err("无法解析 explorer.exe PID".into());
        }

        let shell_proc = WinHandleGuard::new(OpenProcess(
            PROCESS_QUERY_LIMITED_INFORMATION,
            0,
            shell_pid,
        ))
        .ok_or_else(|| {
            format!(
                "OpenProcess(explorer pid={shell_pid}) 失败: err={}",
                GetLastError()
            )
        })?;

        let mut raw_shell_token: *mut c_void = std::ptr::null_mut();
        if OpenProcessToken(
            shell_proc.raw(),
            TOKEN_DUPLICATE | TOKEN_QUERY,
            &mut raw_shell_token,
        ) == 0
        {
            return Err(format!(
                "OpenProcessToken(explorer) 失败: err={}",
                GetLastError()
            ));
        }
        let shell_token = WinHandleGuard::new(raw_shell_token)
            .ok_or_else(|| "OpenProcessToken(explorer) 返回空令牌".to_string())?;

        let mut raw_primary_token: *mut c_void = std::ptr::null_mut();
        let desired_access = TOKEN_ASSIGN_PRIMARY
            | TOKEN_DUPLICATE
            | TOKEN_QUERY
            | TOKEN_ADJUST_DEFAULT
            | TOKEN_ADJUST_SESSIONID;
        if DuplicateTokenEx(
            shell_token.raw(),
            desired_access,
            std::ptr::null(),
            SECURITY_IMPERSONATION,
            TOKEN_PRIMARY,
            &mut raw_primary_token,
        ) == 0
        {
            return Err(format!(
                "DuplicateTokenEx(explorer) 失败: err={}",
                GetLastError()
            ));
        }
        let primary_token = WinHandleGuard::new(raw_primary_token)
            .ok_or_else(|| "DuplicateTokenEx(explorer) 返回空令牌".to_string())?;

        let mut raw_env_block: *mut c_void = std::ptr::null_mut();
        let env_guard = if CreateEnvironmentBlock(&mut raw_env_block, primary_token.raw(), 0) != 0 {
            WinEnvBlockGuard::new(raw_env_block)
        } else {
            None
        };

        let app = to_wide_path(exe_path);
        let mut cmdline = to_wide(&build_deelevated_command_line(exe_path, minimized));
        let dir = exe_path
            .parent()
            .map(to_wide_path)
            .filter(|d| d.len() > 1);

        let si = StartupInfoW {
            cb: std::mem::size_of::<StartupInfoW>() as u32,
            lp_reserved: std::ptr::null_mut(),
            lp_desktop: std::ptr::null_mut(),
            lp_title: std::ptr::null_mut(),
            dw_x: 0,
            dw_y: 0,
            dw_x_size: 0,
            dw_y_size: 0,
            dw_x_count_chars: 0,
            dw_y_count_chars: 0,
            dw_fill_attribute: 0,
            dw_flags: STARTF_USESHOWWINDOW,
            w_show_window: if minimized {
                SW_SHOWMINNOACTIVE
            } else {
                SW_SHOWNORMAL
            },
            cb_reserved2: 0,
            lp_reserved2: std::ptr::null_mut(),
            h_std_input: std::ptr::null_mut(),
            h_std_output: std::ptr::null_mut(),
            h_std_error: std::ptr::null_mut(),
        };
        let mut pi = ProcessInformation {
            h_process: std::ptr::null_mut(),
            h_thread: std::ptr::null_mut(),
            dw_process_id: 0,
            dw_thread_id: 0,
        };
        let creation_flags = if env_guard.is_some() {
            CREATE_UNICODE_ENVIRONMENT
        } else {
            0
        };
        let env_ptr = env_guard
            .as_ref()
            .map_or(std::ptr::null_mut(), |g| g.raw());
        let created = CreateProcessWithTokenW(
            primary_token.raw(),
            LOGON_WITH_PROFILE,
            app.as_ptr(),
            cmdline.as_mut_ptr(),
            creation_flags,
            env_ptr,
            dir.as_ref().map_or(std::ptr::null(), |d| d.as_ptr()),
            &si,
            &mut pi,
        );
        let _proc_guard = WinHandleGuard::new(pi.h_process);
        let _thread_guard = WinHandleGuard::new(pi.h_thread);
        if created != 0 {
            Ok(())
        } else {
            Err(format!(
                "CreateProcessWithTokenW 降权拉起 Qlink 失败: err={}",
                GetLastError()
            ))
        }
    }
}

pub fn launch_installed_qlink(exe_path: &Path, minimized: bool) -> Result<(), String> {
    if !exe_path.exists() {
        return Err(format!("找不到 Qlink 主程序: {}", exe_path.display()));
    }
    #[cfg(windows)]
    {
        match select_qlink_launch_strategy(
            current_process_session_id(),
            is_running_as_system(),
            is_process_elevated(),
        ) {
            LaunchStrategy::ActiveUserSessionOnly => {
                // NEVER fall through to ShellExecuteW or Command::new as LOCAL SYSTEM.
                return launch_in_active_user_session(exe_path);
            }
            LaunchStrategy::DeelevatedOrDirect => {
                match launch_deelevated_via_explorer(exe_path, minimized) {
                    Ok(()) => return Ok(()),
                    Err(e) => {
                        eprintln!(
                            "[qlink-setup] de-elevated launch via explorer failed, falling back to ShellExecuteW: {e}"
                        );
                    }
                }
            }
            LaunchStrategy::Direct => {}
        }
        // Launch cleanly detached; ShellExecuteW handles bringing the newly launched app to foreground
        let open = to_wide("open");
        let file = to_wide_path(exe_path);
        let params = if minimized {
            Some(to_wide("--minimized"))
        } else {
            None
        };
        let dir = exe_path
            .parent()
            .map(to_wide_path)
            .unwrap_or_else(|| vec![0]);
        let show_cmd = if minimized { 7 } else { 1 };
        let res = unsafe {
            ShellExecuteW(
                std::ptr::null_mut(),
                open.as_ptr(),
                file.as_ptr(),
                params.as_ref().map_or(std::ptr::null(), |p| p.as_ptr()),
                if dir.len() > 1 {
                    dir.as_ptr()
                } else {
                    std::ptr::null()
                },
                show_cmd,
            )
        };
        if res <= 32 {
            // Fallback to Command::new
            let mut cmd = Command::new(exe_path);
            if minimized {
                cmd.arg("--minimized");
            }
            cmd.stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .spawn()
                .map_err(|e| format!("启动 Qlink 失败: {e}"))?;
        }
        Ok(())
    }
    #[cfg(not(windows))]
    {
        let mut cmd = Command::new(exe_path);
        if minimized {
            cmd.arg("--minimized");
        }
        cmd.spawn()
            .map_err(|e| format!("启动 Qlink 失败: {e}"))?;
        Ok(())
    }
}

pub fn remove_user_data_dirs() {
    if let Some(proj) = directories::ProjectDirs::from("io", "qlink", "Qlink") {
        let _ = fs::remove_dir_all(proj.config_dir());
        let _ = fs::remove_dir_all(proj.data_dir());
        let _ = fs::remove_dir_all(proj.data_local_dir());
    }
    if let Ok(local) = std::env::var("LOCALAPPDATA") {
        let _ = fs::remove_dir_all(PathBuf::from(local).join("io.qlink.desktop"));
    }
}

#[cfg(test)]
mod autostart_xml_tests {
    use super::*;

    #[test]
    fn installer_autostart_xml_escapes_and_sets_safe_task_settings() {
        let xml = build_autostart_task_xml(Path::new(r#"C:\Program Files\Qlink & Co <v2>\qlink.exe"#));
        assert!(xml.contains("<Command>C:\\Program Files\\Qlink &amp; Co &lt;v2&gt;\\qlink.exe</Command>"));
        assert!(xml.contains("<Arguments>--autostart</Arguments>"));
        assert!(xml.contains("<DisallowStartIfOnBatteries>false</DisallowStartIfOnBatteries>"));
        assert!(xml.contains("<StopIfGoingOnBatteries>false</StopIfGoingOnBatteries>"));
        assert!(xml.contains("<ExecutionTimeLimit>PT0S</ExecutionTimeLimit>"));
        assert!(xml.contains("<AllowStartOnDemand>true</AllowStartOnDemand>"));
        assert!(xml.contains("<MultipleInstancesPolicy>IgnoreNew</MultipleInstancesPolicy>"));
        assert!(xml.contains("<StartWhenAvailable>true</StartWhenAvailable>"));
        let utf16 = encode_utf16le_with_bom(&xml);
        assert_eq!(&utf16[..2], &[0xFF, 0xFE]);
        assert_eq!(decode_schtasks_output(&utf16), xml);
    }

    #[test]
    fn resolve_host_bin_prefers_bin_subdir_and_falls_back_to_flat() {
        let base = std::env::temp_dir().join(format!(
            "qlink-setup-host-bin-test-{}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&base);
        fs::create_dir_all(&base).unwrap();
        assert!(resolve_host_bin_in_dir(&base).is_none());

        let flat = base.join("qlink-host-win.exe");
        fs::write(&flat, b"").unwrap();
        assert_eq!(resolve_host_bin_in_dir(&base).as_deref(), Some(flat.as_path()));

        let bin_dir = base.join("bin");
        fs::create_dir_all(&bin_dir).unwrap();
        let nested = bin_dir.join("qlink-host-win.exe");
        fs::write(&nested, b"").unwrap();
        assert_eq!(resolve_host_bin_in_dir(&base).as_deref(), Some(nested.as_path()));

        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn quote_win_arg_doubles_trailing_backslashes_and_escapes_quotes() {
        assert_eq!(quote_win_arg("simple"), "simple");
        assert_eq!(quote_win_arg(""), "\"\"");
        assert_eq!(
            quote_win_arg(r"C:\Program Files\Qlink\"),
            r#""C:\Program Files\Qlink\\""#
        );
        assert_eq!(quote_win_arg(r#"a\"b"#), r#""a\\\"b""#);
        assert_eq!(quote_win_arg(r"foo bar\\"), r#""foo bar\\\\""#);
        assert_eq!(quote_win_arg(r#"foo"bar"#), r#""foo\"bar""#);
    }

    #[cfg(windows)]
    #[test]
    fn harden_service_path_dacl_heals_corrupted_empty_child_dacl() {
        let base = std::env::temp_dir().join(format!(
            "qlink-setup-dacl-test-{}",
            std::process::id()
        ));
        let _ = Command::new("icacls")
            .arg(&base)
            .args(["/reset", "/T", "/Q"])
            .output();
        let _ = fs::remove_dir_all(&base);
        let bin_dir = base.join("bin");
        fs::create_dir_all(&bin_dir).unwrap();
        let hub_exe = bin_dir.join("qlink-hub.exe");
        fs::write(&hub_exe, b"hub").unwrap();

        // Simulate legacy v2.3.0 bug: child left with empty protected DACL (`D:P`, 0 ACEs).
        // Set `D:P` directly via Win32 SDDL so explicit user/CREATOR-OWNER ACEs are also cleared.
        {
            use std::ffi::c_void;
            use std::os::windows::ffi::OsStrExt;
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
                    sd: *mut c_void,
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
            let sddl_w: Vec<u16> = "D:P".encode_utf16().chain(std::iter::once(0)).collect();
            let mut child_w: Vec<u16> = hub_exe
                .as_os_str()
                .encode_wide()
                .chain(std::iter::once(0))
                .collect();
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
            fs::read(&hub_exe).is_err(),
            "corrupted empty DACL child should fail access before repair"
        );

        assert!(
            harden_service_path_dacl(&bin_dir, true),
            "harden_service_path_dacl must succeed with valid FRFX SDDL"
        );
        assert_eq!(
            fs::read(&hub_exe).expect("child must inherit readable ACEs after self-heal"),
            b"hub"
        );
        if is_process_elevated() {
            fs::write(&hub_exe, b"hub-updated").expect("elevated overwrite must succeed");
        }

        let _ = Command::new("icacls")
            .arg(&base)
            .args(["/reset", "/T", "/Q"])
            .output();
        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn collect_protected_pids_protects_setup_ancestors_but_not_target_qlink_ancestors() {
        let entries = vec![
            (100, 4, "qlink-host-win.exe".to_string()),
            (200, 100, "Qlink-setup.exe".to_string()),
            (300, 200, "qlink-setup-ui.exe".to_string()),
            (400, 1, "Qlink.exe".to_string()),
            (500, 1, "qlink-viewer-win.exe".to_string()),
        ];
        let protected = collect_protected_pids(300, &entries);
        assert!(protected.contains(&300), "self_pid must stay protected");
        assert!(protected.contains(&200), "Qlink-setup.exe ancestor must stay protected");
        assert!(
            !protected.contains(&100),
            "target qlink-host-win.exe ancestor must NOT be protected so non-service host can be replaced"
        );
        assert!(protected.contains(&4), "non-target grandparent must stay protected");
        assert!(!protected.contains(&400));
        assert!(!protected.contains(&500));

        // Guard against PID reuse cycles.
        let cyclic = vec![
            (10, 20, "a.exe".to_string()),
            (20, 10, "b.exe".to_string()),
        ];
        let cyc_prot = collect_protected_pids(10, &cyclic);
        assert_eq!(cyc_prot.len(), 2);
        assert!(cyc_prot.contains(&10) && cyc_prot.contains(&20));
    }

    #[cfg(windows)]
    #[test]
    fn process_entry_32w_matches_win32_abi_size() {
        #[cfg(target_pointer_width = "64")]
        assert_eq!(std::mem::size_of::<ProcessEntry32W>(), 568);
        #[cfg(target_pointer_width = "32")]
        assert_eq!(std::mem::size_of::<ProcessEntry32W>(), 556);
    }

    #[test]
    fn find_latest_user_identity_under_skips_system_profiles_and_picks_newest() {
        let base = std::env::temp_dir().join(format!(
            "qlink-user-id-scan-{}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&base);
        let pub_id = base.join("Public").join(r"AppData\Roaming\qlink\Qlink\config\host-identity.json");
        let empty_id = base.join("Bob").join(r"AppData\Roaming\qlink\Qlink\config\host-identity.json");
        let alice_id = base.join("Alice").join(r"AppData\Roaming\qlink\Qlink\config\host-identity.json");
        fs::create_dir_all(pub_id.parent().unwrap()).unwrap();
        fs::create_dir_all(empty_id.parent().unwrap()).unwrap();
        fs::create_dir_all(alice_id.parent().unwrap()).unwrap();
        fs::write(&pub_id, b"{\"device_id\":\"pub\"}").unwrap();
        fs::write(&empty_id, b"").unwrap();
        fs::write(&alice_id, b"{\"device_id\":\"alice\"}").unwrap();

        let found = find_latest_user_identity_under(&base);
        assert_eq!(found.as_deref(), Some(alice_id.as_path()));
        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn is_qlink_webview2_cmdline_matches_only_qlink_desktop_profiles() {
        assert!(is_qlink_webview2_cmdline(
            r#""C:\Program Files (x86)\Microsoft\EdgeWebView\Application\131.0\msedgewebview2.exe" --user-data-dir="C:\Users\Alice\AppData\Local\io.qlink.desktop\EBWebView" --noerrdialogs"#
        ));
        // Case-insensitive and forward-slash path separators
        assert!(is_qlink_webview2_cmdline(
            r#"msedgewebview2.exe --user-data-dir=C:/Users/Alice/AppData/Local/IO.QLINK.DESKTOP/EBWebView"#
        ));
        // Dev/Lab desktop channel profiles
        assert!(is_qlink_webview2_cmdline(
            r#"msedgewebview2.exe --user-data-dir="C:\Users\Alice\AppData\Local\io.qlink.desktop.dev\EBWebView""#
        ));
        assert!(is_qlink_webview2_cmdline(
            r#"msedgewebview2.exe --user-data-dir="C:\Users\Alice\AppData\Local\io.qlink.desktop.lab\EBWebView""#
        ));
        // Must NOT match installer's own WebView2 or unrelated apps
        assert!(!is_qlink_webview2_cmdline(
            r#"msedgewebview2.exe --user-data-dir="C:\Users\Alice\AppData\Local\io.qlink.setup\EBWebView""#
        ));
        assert!(!is_qlink_webview2_cmdline(
            r#"msedgewebview2.exe --user-data-dir="C:\Users\Alice\AppData\Local\Microsoft\EdgeWebView\User Data""#
        ));
        assert!(!is_qlink_webview2_cmdline(
            r#"msedgewebview2.exe --user-data-dir="C:\Users\Alice\AppData\Local\other.io.qlink.desktop\EBWebView""#
        ));
        assert!(!is_qlink_webview2_cmdline(
            r#"msedgewebview2.exe --user-data-dir="C:\Users\Alice\AppData\Local\io.qlink.desktop.other\EBWebView""#
        ));
    }

    #[test]
    fn build_deelevated_command_line_always_quotes_escapes_and_handles_minimized() {
        assert_eq!(
            build_deelevated_command_line(Path::new(r"C:\Qlink\Qlink.exe"), false),
            r#""C:\Qlink\Qlink.exe""#
        );
        assert_eq!(
            build_deelevated_command_line(Path::new(r"C:\Qlink\Qlink.exe"), true),
            r#""C:\Qlink\Qlink.exe" --minimized"#
        );
        assert_eq!(
            build_deelevated_command_line(Path::new(r"C:\Program Files\Qlink\Qlink.exe"), false),
            r#""C:\Program Files\Qlink\Qlink.exe""#
        );
        assert_eq!(
            build_deelevated_command_line(Path::new(r"C:\Program Files\Qlink\Qlink.exe"), true),
            r#""C:\Program Files\Qlink\Qlink.exe" --minimized"#
        );
        assert_eq!(
            build_deelevated_command_line(Path::new(r"C:\Program Files\Qlink\"), false),
            r#""C:\Program Files\Qlink\\""#
        );
        assert_eq!(
            build_deelevated_command_line(Path::new(r#"C:\Qlink "v2"\Qlink.exe"#), true),
            r#""C:\Qlink \"v2\"\Qlink.exe" --minimized"#
        );
    }

    #[test]
    fn launch_strategy_never_allows_system_direct_or_explorer_fallback() {
        // Session 0 (SYSTEM or non-SYSTEM) -> ActiveUserSessionOnly
        assert_eq!(
            select_qlink_launch_strategy(Some(0), true, true),
            LaunchStrategy::ActiveUserSessionOnly
        );
        assert_eq!(
            select_qlink_launch_strategy(Some(0), false, true),
            LaunchStrategy::ActiveUserSessionOnly
        );
        // Session 1+ running as LOCAL SYSTEM (e.g. spawned by interactive Session 1 SYSTEM host)
        // MUST still use ActiveUserSessionOnly and NEVER fall back to ShellExecuteW as SYSTEM.
        assert_eq!(
            select_qlink_launch_strategy(Some(1), true, true),
            LaunchStrategy::ActiveUserSessionOnly
        );
        assert_eq!(
            select_qlink_launch_strategy(Some(2), true, false),
            LaunchStrategy::ActiveUserSessionOnly
        );
        // Non-SYSTEM elevated in Session 1 -> DeelevatedOrDirect
        assert_eq!(
            select_qlink_launch_strategy(Some(1), false, true),
            LaunchStrategy::DeelevatedOrDirect
        );
        // Non-SYSTEM standard user in Session 1 -> Direct
        assert_eq!(
            select_qlink_launch_strategy(Some(1), false, false),
            LaunchStrategy::Direct
        );
    }

    #[cfg(windows)]
    #[test]
    fn query_process_command_line_reads_current_process() {
        let cmd = query_process_command_line(std::process::id())
            .expect("NtQueryInformationProcess(ProcessCommandLineInformation) must succeed for self");
        assert!(!cmd.trim().is_empty());
    }
}
