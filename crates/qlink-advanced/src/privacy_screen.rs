//! Crash-Safe Privacy Screen (防窥隐私屏 + 崩溃自恢复守护).
//!
//! On Windows 10 2004+ / Windows 11:
//! - Spawns a solid-black fullscreen topmost overlay spanning the entire virtual desktop
//!   (`SM_XVIRTUALSCREEN..SM_CXVIRTUALSCREEN`) with `WS_EX_LAYERED | WS_EX_TRANSPARENT`
//!   so remote mouse clicks pass straight through to the real desktop.
//! - Applies `SetWindowDisplayAffinity(hwnd, WDA_EXCLUDEFROMCAPTURE)` so physical bystanders
//!   see an opaque black screen while **DXGI Desktop Duplication captures the real desktop**
//!   transparently for the remote Viewer!
//! - Registers global emergency hotkey **`Ctrl + Alt + Shift + P`** so a physical user at
//!   the desk can dismiss it immediately.
//! - **Crash-Safe Guarantee**: Because the overlay HWND is owned by the host process, any
//!   normal disconnect, `Drop`, or sudden crash causes the Windows kernel to immediately
//!   destroy the overlay — preventing any permanent black-screen lockout!

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

pub struct PrivacyScreen {
    active: Arc<AtomicBool>,
    on_change: std::sync::Mutex<Option<Arc<dyn Fn(bool) + Send + Sync>>>,
    #[cfg(windows)]
    hwnd_raw: std::sync::Mutex<isize>,
    #[cfg(windows)]
    thread: std::sync::Mutex<Option<std::thread::JoinHandle<()>>>,
}

impl Default for PrivacyScreen {
    fn default() -> Self {
        Self::new()
    }
}

impl PrivacyScreen {
    pub fn new() -> Self {
        Self {
            active: Arc::new(AtomicBool::new(false)),
            on_change: std::sync::Mutex::new(None),
            #[cfg(windows)]
            hwnd_raw: std::sync::Mutex::new(0),
            #[cfg(windows)]
            thread: std::sync::Mutex::new(None),
        }
    }

    pub fn active_flag(&self) -> Arc<AtomicBool> {
        self.active.clone()
    }

    /// Registers a state-change observer invoked synchronously whenever privacy screen turns ON or OFF
    /// (including via physical emergency hotkey `Ctrl+Alt+Shift+P`, `VIEW-11`).
    pub fn set_on_state_change(&self, cb: Arc<dyn Fn(bool) + Send + Sync>) {
        if let Ok(mut g) = self.on_change.lock() {
            *g = Some(cb);
        }
    }

    pub fn is_active(&self) -> bool {
        self.active.load(Ordering::Acquire)
    }

    /// Turns the crash-safe privacy curtain ON or OFF idempotently.
    pub fn set_enabled(&self, enable: bool) -> bool {
        if enable {
            self.enable()
        } else {
            self.disable();
            false
        }
    }

    #[cfg(windows)]
    fn enable(&self) -> bool {
        if self.active.load(Ordering::Acquire) {
            return true;
        }
        let active_flag = self.active.clone();
        let on_change = self.on_change.lock().ok().and_then(|g| g.clone());
        let (ready_tx, ready_rx) = std::sync::mpsc::sync_channel::<isize>(1);

        let handle = std::thread::Builder::new()
            .name("qlink-privacy-screen".into())
            .spawn(move || {
                win_privacy::run_privacy_window(active_flag, on_change, ready_tx);
            });

        match handle {
            Ok(h) => {
                let hwnd = ready_rx
                    .recv_timeout(std::time::Duration::from_secs(2))
                    .unwrap_or(0);
                if hwnd != 0 {
                    *self.hwnd_raw.lock().unwrap() = hwnd;
                    *self.thread.lock().unwrap() = Some(h);
                    true
                } else {
                    false
                }
            }
            Err(e) => {
                tracing::warn!(error = %e, "Failed to spawn privacy screen thread");
                false
            }
        }
    }

    #[cfg(windows)]
    pub fn disable(&self) {
        let hwnd = {
            let mut lock = self.hwnd_raw.lock().unwrap();
            let v = *lock;
            *lock = 0;
            v
        };
        if hwnd != 0 {
            win_privacy::close_privacy_window(hwnd);
        }
        if let Some(h) = self.thread.lock().unwrap().take() {
            let _ = h.join();
        }
        let was_active = self.active.swap(false, Ordering::AcqRel);
        if was_active {
            if let Ok(g) = self.on_change.lock() {
                if let Some(ref cb) = *g {
                    cb(false);
                }
            }
        }
    }

    #[cfg(not(windows))]
    fn enable(&self) -> bool {
        let prev = self.active.swap(true, Ordering::AcqRel);
        if !prev {
            if let Ok(g) = self.on_change.lock() {
                if let Some(ref cb) = *g {
                    cb(true);
                }
            }
        }
        true
    }

    #[cfg(not(windows))]
    pub fn disable(&self) {
        let prev = self.active.swap(false, Ordering::AcqRel);
        if prev {
            if let Ok(g) = self.on_change.lock() {
                if let Some(ref cb) = *g {
                    cb(false);
                }
            }
        }
    }
}

impl Drop for PrivacyScreen {
    fn drop(&mut self) {
        self.disable();
    }
}

#[cfg(windows)]
mod win_privacy {
    use std::ffi::c_void;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::Arc;
    use windows::core::{w, PCWSTR};
    use windows::Win32::Foundation::{COLORREF, HWND, LPARAM, LRESULT, WPARAM};
    use windows::Win32::Graphics::Gdi::{GetStockObject, BLACK_BRUSH, HBRUSH};
    use windows::Win32::System::LibraryLoader::GetModuleHandleW;
    use windows::Win32::UI::Input::KeyboardAndMouse::{
        RegisterHotKey, UnregisterHotKey, MOD_ALT, MOD_CONTROL, MOD_SHIFT,
    };
    use windows::Win32::UI::WindowsAndMessaging::{
        CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW, GetMessageW,
        GetSystemMetrics, PostMessageW, PostQuitMessage, RegisterClassW,
        SetLayeredWindowAttributes, SetWindowDisplayAffinity, SetWindowPos, ShowWindow,
        TranslateMessage, HWND_TOPMOST, LWA_ALPHA, MSG, SM_CXVIRTUALSCREEN, SM_CYVIRTUALSCREEN,
        SM_XVIRTUALSCREEN, SM_YVIRTUALSCREEN, SWP_NOACTIVATE, SW_SHOWNOACTIVATE,
        WDA_EXCLUDEFROMCAPTURE, WM_CLOSE, WM_DESTROY, WM_DISPLAYCHANGE, WM_HOTKEY, WNDCLASSW,
        WS_EX_LAYERED, WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW, WS_EX_TOPMOST, WS_EX_TRANSPARENT,
        WS_POPUP,
    };

    const HOTKEY_EMERGENCY_EXIT: i32 = 0x514C; // "QL" Ctrl+Alt+Shift+P
    const HOTKEY_SETTINGS_EXIT: i32 = 0x514D; // Ctrl+Alt+P (default Desktop Settings shortcut)
    const VK_P: u32 = 0x50;

    pub fn close_privacy_window(hwnd_raw: isize) {
        unsafe {
            let hwnd = HWND(hwnd_raw as *mut c_void);
            let _ = PostMessageW(hwnd, WM_CLOSE, WPARAM(0), LPARAM(0));
        }
    }

    pub fn run_privacy_window(
        active_flag: Arc<AtomicBool>,
        on_change: Option<Arc<dyn Fn(bool) + Send + Sync>>,
        ready_tx: std::sync::mpsc::SyncSender<isize>,
    ) {
        unsafe {
            let hinst = GetModuleHandleW(PCWSTR::null()).unwrap_or_default();
            let class_name = w!("QlinkPrivacyScreenWnd");
            let wc = WNDCLASSW {
                lpfnWndProc: Some(privacy_wnd_proc),
                hInstance: hinst.into(),
                hbrBackground: HBRUSH(GetStockObject(BLACK_BRUSH).0),
                lpszClassName: class_name,
                ..Default::default()
            };
            let _ = RegisterClassW(&wc);

            let vx = GetSystemMetrics(SM_XVIRTUALSCREEN);
            let vy = GetSystemMetrics(SM_YVIRTUALSCREEN);
            let vw = GetSystemMetrics(SM_CXVIRTUALSCREEN).max(1);
            let vh = GetSystemMetrics(SM_CYVIRTUALSCREEN).max(1);

            let ex_style = WS_EX_TOPMOST
                | WS_EX_TOOLWINDOW
                | WS_EX_NOACTIVATE
                | WS_EX_LAYERED
                | WS_EX_TRANSPARENT;

            let Ok(hwnd) = CreateWindowExW(
                ex_style,
                class_name,
                w!("Qlink Privacy Screen"),
                WS_POPUP,
                vx,
                vy,
                vw,
                vh,
                HWND::default(),
                None,
                hinst,
                None,
            ) else {
                let _ = ready_tx.send(0);
                return;
            };

            // 100% opaque black on physical screen, while WS_EX_TRANSPARENT passes clicks through
            let _ = SetLayeredWindowAttributes(hwnd, COLORREF(0), 255, LWA_ALPHA);
            // Critical: Exclude this black curtain from DXGI/WGC screen capture so remote Viewer
            // continues seeing the real desktop with zero blackout!
            let affinity_ok = SetWindowDisplayAffinity(hwnd, WDA_EXCLUDEFROMCAPTURE).is_ok();
            // Global emergency dismiss hotkeys: Ctrl + Alt + Shift + P AND Ctrl + Alt + P
            let _ = RegisterHotKey(
                hwnd,
                HOTKEY_EMERGENCY_EXIT,
                MOD_CONTROL | MOD_ALT | MOD_SHIFT,
                VK_P,
            );
            let _ = RegisterHotKey(
                hwnd,
                HOTKEY_SETTINGS_EXIT,
                MOD_CONTROL | MOD_ALT,
                VK_P,
            );
            let _ = ShowWindow(hwnd, SW_SHOWNOACTIVATE);

            active_flag.store(true, Ordering::Release);
            if let Some(ref cb) = on_change {
                cb(true);
            }
            tracing::info!(
                vw,
                vh,
                exclude_from_capture = affinity_ok,
                "Privacy Screen enabled (emergency dismiss: Ctrl+Alt+P / Ctrl+Alt+Shift+P)"
            );
            let _ = ready_tx.send(hwnd.0 as isize);

            let mut msg = MSG::default();
            while GetMessageW(&mut msg, HWND::default(), 0, 0).as_bool() {
                let _ = TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }

            let _ = UnregisterHotKey(hwnd, HOTKEY_EMERGENCY_EXIT);
            let _ = UnregisterHotKey(hwnd, HOTKEY_SETTINGS_EXIT);
            active_flag.store(false, Ordering::Release);
            if let Some(ref cb) = on_change {
                cb(false);
            }
            tracing::info!("Privacy Screen dismissed");
        }
    }

    unsafe extern "system" fn privacy_wnd_proc(
        hwnd: HWND,
        msg: u32,
        wparam: WPARAM,
        lparam: LPARAM,
    ) -> LRESULT {
        match msg {
            WM_DISPLAYCHANGE => {
                // PRIV-04: Re-cover entire virtual desktop immediately on monitor hot-plug / DPI / rotation!
                let vx = GetSystemMetrics(SM_XVIRTUALSCREEN);
                let vy = GetSystemMetrics(SM_YVIRTUALSCREEN);
                let vw = GetSystemMetrics(SM_CXVIRTUALSCREEN).max(1);
                let vh = GetSystemMetrics(SM_CYVIRTUALSCREEN).max(1);
                let _ = SetWindowPos(hwnd, HWND_TOPMOST, vx, vy, vw, vh, SWP_NOACTIVATE);
                LRESULT(0)
            }
            WM_HOTKEY
                if wparam.0 as i32 == HOTKEY_EMERGENCY_EXIT
                    || wparam.0 as i32 == HOTKEY_SETTINGS_EXIT =>
            {
                tracing::warn!("Emergency hotkey pressed; dismissing Privacy Screen");
                let _ = DestroyWindow(hwnd);
                LRESULT(0)
            }
            WM_CLOSE => {
                let _ = DestroyWindow(hwnd);
                LRESULT(0)
            }
            WM_DESTROY => {
                PostQuitMessage(0);
                LRESULT(0)
            }
            _ => DefWindowProcW(hwnd, msg, wparam, lparam),
        }
    }
}
