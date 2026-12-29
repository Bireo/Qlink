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

#[cfg(windows)]
#[allow(dead_code)]
mod win_chrome {
    use super::*;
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

    #[link(name = "user32")]
    extern "system" {
        fn GetWindowLongPtrW(hwnd: *mut c_void, index: i32) -> isize;
        fn SetWindowLongPtrW(hwnd: *mut c_void, index: i32, new_long: isize) -> isize;
        fn SetClassLongPtrW(hwnd: *mut c_void, index: i32, new_long: isize) -> usize;
        fn CallWindowProcW(
            prev: WndProcFn,
            hwnd: *mut c_void,
            msg: u32,
            wparam: usize,
            lparam: isize,
        ) -> isize;
        fn DefWindowProcW(hwnd: *mut c_void, msg: u32, wparam: usize, lparam: isize) -> isize;
        fn GetClientRect(hwnd: *mut c_void, rect: *mut WinRect) -> i32;
        fn FillRect(hdc: *mut c_void, rect: *const WinRect, hbr: *mut c_void) -> i32;
        fn SetWindowPos(
            hwnd: *mut c_void,
            insert_after: *mut c_void,
            x: i32,
            y: i32,
            cx: i32,
            cy: i32,
            flags: u32,
        ) -> i32;
        fn RedrawWindow(
            hwnd: *mut c_void,
            update_rect: *const WinRect,
            update_rgn: *mut c_void,
            flags: u32,
        ) -> i32;
        fn EnumChildWindows(
            parent: *mut c_void,
            cb: unsafe extern "system" fn(*mut c_void, isize) -> i32,
            lparam: isize,
        ) -> i32;
    }

    #[link(name = "gdi32")]
    extern "system" {
        fn CreateSolidBrush(color: u32) -> *mut c_void;
    }

    #[link(name = "dwmapi")]
    extern "system" {
        fn DwmSetWindowAttribute(
            hwnd: *mut c_void,
            attribute: u32,
            pv_attribute: *const c_void,
            cb_attribute: u32,
        ) -> i32;
        fn DwmExtendFrameIntoClientArea(hwnd: *mut c_void, margins: *const DwmMargins) -> i32;
    }

    const GWL_EXSTYLE: i32 = -20;
    const GWLP_WNDPROC: i32 = -4;
    const GCLP_HBRBACKGROUND: i32 = -10;
    const WS_EX_WINDOWEDGE: isize = 0x0000_0100;
    const WS_EX_CLIENTEDGE: isize = 0x0000_0200;
    const WS_EX_STATICEDGE: isize = 0x0002_0000;
    const WM_ERASEBKGND: u32 = 0x0014;
    const WM_NCCALCSIZE: u32 = 0x0083;
    const WM_NCPAINT: u32 = 0x0085;
    const WM_NCACTIVATE: u32 = 0x0086;

    const COLORREF_DARK_BG: u32 = 0x0026_1B16;
    const COLORREF_LIGHT_BG: u32 = 0x00FF_FBF8;
    const COLORREF_LIGHT_BORDER: u32 = 0x00E4_DDD6;
    const DWMWA_COLOR_NONE: u32 = 0xFFFF_FFFE;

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

    static IS_DARK: AtomicBool = AtomicBool::new(false);
    static DARK_BRUSH: AtomicIsize = AtomicIsize::new(0);
    static LIGHT_BRUSH: AtomicIsize = AtomicIsize::new(0);
    static SUBCLASSED_HWND: AtomicIsize = AtomicIsize::new(0);
    static ORIG_WNDPROC: AtomicIsize = AtomicIsize::new(0);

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
        let orig_ptr = ORIG_WNDPROC.load(Ordering::Acquire);
        let call_orig = |wp: usize, lp: isize| -> isize {
            if orig_ptr != 0 {
                let orig: WndProcFn = std::mem::transmute(orig_ptr);
                CallWindowProcW(orig, hwnd, msg, wp, lp)
            } else {
                DefWindowProcW(hwnd, msg, wp, lp)
            }
        };

        match msg {
            WM_NCCALCSIZE => 0,
            WM_NCPAINT => 0,
            WM_NCACTIVATE => call_orig(wparam, -1),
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
            let ex_style = GetWindowLongPtrW(raw_hwnd, GWL_EXSTYLE);
            let clean_ex = ex_style & !(WS_EX_WINDOWEDGE | WS_EX_CLIENTEDGE | WS_EX_STATICEDGE);
            if clean_ex != ex_style {
                SetWindowLongPtrW(raw_hwnd, GWL_EXSTYLE, clean_ex);
            }

            if SUBCLASSED_HWND
                .compare_exchange(0, raw_hwnd as isize, Ordering::AcqRel, Ordering::Acquire)
                .is_ok()
            {
                let prev = SetWindowLongPtrW(
                    raw_hwnd,
                    GWLP_WNDPROC,
                    frameless_wndproc as *const () as usize as isize,
                );
                if prev != 0 {
                    ORIG_WNDPROC.store(prev, Ordering::Release);
                }
            }

            let brush = theme_brush(dark);
            if !brush.is_null() {
                SetClassLongPtrW(raw_hwnd, GCLP_HBRBACKGROUND, brush as isize);
                EnumChildWindows(raw_hwnd, paint_child_bg_proc, brush as isize);
            }

            let ncrp_enabled: i32 = 2;
            let use_dark: i32 = if dark { 1 } else { 0 };
            let corner_pref: u32 = 2; // DWMWCP_ROUND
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
    let mut probe_dir = target.to_path_buf();
    while !probe_dir.exists() {
        match probe_dir.parent() {
            Some(parent) if !parent.as_os_str().is_empty() => probe_dir = parent.to_path_buf(),
            _ => return false,
        }
    }
    let probe_file = probe_dir.join(format!(".qlink_probe_{}.tmp", std::process::id()));
    match fs::File::create(&probe_file) {
        Ok(_) => {
            let _ = fs::remove_file(&probe_file);
            false
        }
        Err(e) => e.kind() == std::io::ErrorKind::PermissionDenied,
    }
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
        if let Ok(st) = cmd.status() {
            if st.success() {
                std::thread::sleep(std::time::Duration::from_millis(300));
            }
        }
    }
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
#[cfg(windows)]
fn harden_service_path_dacl(path: &Path, is_dir: bool) -> bool {
    const SDDL_REVISION_1: u32 = 1;
    const SE_FILE_OBJECT: u32 = 1;
    const DACL_SECURITY_INFORMATION: u32 = 0x0000_0004;
    const PROTECTED_DACL_SECURITY_INFORMATION: u32 = 0x8000_0000;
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

    let sddl = if is_dir {
        "D:P(A;OICI;FA;;;SY)(A;OICI;FA;;;BA)(A;OICI;RX;;;BU)"
    } else {
        "D:P(A;;FA;;;SY)(A;;FA;;;BA)(A;;RX;;;BU)"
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
        return true;
    }
    let mut cmd = Command::new("icacls");
    cmd.arg(path).arg("/inheritance:r");
    if is_dir {
        cmd.args([
            "/grant:r",
            "*S-1-5-18:(OI)(CI)F",
            "*S-1-5-32-544:(OI)(CI)F",
            "*S-1-5-32-545:(OI)(CI)RX",
            "/T",
            "/C",
        ]);
    } else {
        cmd.args([
            "/grant:r",
            "*S-1-5-18:F",
            "*S-1-5-32-544:F",
            "*S-1-5-32-545:RX",
            "/C",
        ]);
    }
    cmd.creation_flags(CREATE_NO_WINDOW)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .map(|s| s.success())
        .unwrap_or(false)
}

/// Best-effort install & start `QlinkHostService` (`LOCAL SYSTEM`) for Winlogon lock-screen
/// capture/input/auto-unlock, plus `SoftwareSASGeneration` policy and Windows Firewall allow rules.
/// Skips silently when not elevated so portable/non-admin installs succeed cleanly.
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
            let mut cmd = Command::new(&host_bin);
            cmd.arg("--install-service")
                .creation_flags(CREATE_NO_WINDOW)
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null());
            if cmd.status().map(|s| s.success()).unwrap_or(false) {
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

pub fn stop_qlink_processes() {
    #[cfg(windows)]
    {
        stop_host_service();
        for image in [
            "Qlink.exe",
            "qlink-desktop.exe",
            "qlink-host-win.exe",
            "qlink-hub.exe",
            "qlink-viewer-win.exe",
        ] {
            let mut cmd = Command::new("taskkill");
            cmd.args(["/F", "/T", "/IM", image])
                .creation_flags(CREATE_NO_WINDOW)
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null());
            let _ = cmd.status();
        }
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

pub fn launch_installed_qlink(exe_path: &Path) -> Result<(), String> {
    if !exe_path.exists() {
        return Err(format!("找不到 Qlink 主程序: {}", exe_path.display()));
    }
    #[cfg(windows)]
    {
        // Launch cleanly detached; ShellExecuteW handles bringing the newly launched app to foreground
        let open = to_wide("open");
        let file = to_wide_path(exe_path);
        let dir = exe_path
            .parent()
            .map(to_wide_path)
            .unwrap_or_else(|| vec![0]);
        let res = unsafe {
            ShellExecuteW(
                std::ptr::null_mut(),
                open.as_ptr(),
                file.as_ptr(),
                std::ptr::null(),
                if dir.len() > 1 {
                    dir.as_ptr()
                } else {
                    std::ptr::null()
                },
                1,
            )
        };
        if res <= 32 {
            // Fallback to Command::new
            Command::new(exe_path)
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .spawn()
                .map_err(|e| format!("启动 Qlink 失败: {e}"))?;
        }
        Ok(())
    }
    #[cfg(not(windows))]
    {
        Command::new(exe_path)
            .spawn()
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
}
