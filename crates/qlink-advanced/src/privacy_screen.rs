//! Crash-Safe Privacy Screen (防窥隐私屏 + 多显示器自适应壁纸 + 崩溃自恢复守护).
//!
//! On Windows 10 2004+ / Windows 11:
//! - Spawns a fullscreen topmost overlay spanning the entire virtual desktop
//!   (`SM_XVIRTUALSCREEN..SM_CXVIRTUALSCREEN`) with `WS_EX_LAYERED | WS_EX_TRANSPARENT`
//!   so remote mouse clicks pass straight through to the real desktop.
//! - Applies `SetWindowDisplayAffinity(hwnd, WDA_EXCLUDEFROMCAPTURE)` so physical bystanders
//!   see the user-selected privacy screensaver wallpaper (or pure black) while
//!   **DXGI/WGC captures the real desktop** transparently for the remote Viewer!
//! - Enumerates every physical monitor (`EnumDisplayMonitors`) and applies per-monitor
//!   aspect-fill ("cover") center-crop scaling with `HALFTONE` resampling so 16:9, 16:10,
//!   21:9 ultrawide, 4:3, portrait, 1080p, 2K, 4K, and multi-monitor layouts display cleanly
//!   without stretching or splitting logos across bezels.
//! - Registers global emergency hotkeys **`Ctrl + Alt + P`** and **`Ctrl + Alt + Shift + P`**
//!   so a physical user at the desk can dismiss it immediately.
//! - **Crash-Safe Guarantee**: Because the overlay HWND is owned by the host process, any
//!   normal disconnect, `Drop`, or sudden crash causes the Windows kernel to immediately
//!   destroy the overlay — preventing any permanent screen lockout!

use crate::privacy_wallpapers::{normalize_wallpaper_id, DEFAULT_PRIVACY_WALLPAPER_ID};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

pub struct PrivacyScreen {
    active: Arc<AtomicBool>,
    wallpaper_id: Arc<Mutex<String>>,
    on_change: Mutex<Option<Arc<dyn Fn(bool) + Send + Sync>>>,
    #[cfg(windows)]
    hwnd_raw: Mutex<isize>,
    #[cfg(windows)]
    thread: Mutex<Option<std::thread::JoinHandle<()>>>,
}

impl Default for PrivacyScreen {
    fn default() -> Self {
        Self::new()
    }
}

/// Computes an aspect-fill ("cover") center-crop source rectangle `(sx, sy, sw, sh)`
/// inside an image of `(img_w, img_h)` for a target monitor of `(mon_w, mon_h)`.
pub fn compute_cover_crop(img_w: u32, img_h: u32, mon_w: i32, mon_h: i32) -> (i32, i32, i32, i32) {
    let iw = img_w.max(1) as f64;
    let ih = img_h.max(1) as f64;
    let mw = mon_w.max(1) as f64;
    let mh = mon_h.max(1) as f64;
    let img_aspect = iw / ih;
    let mon_aspect = mw / mh;

    if (img_aspect - mon_aspect).abs() < 0.001 {
        return (0, 0, img_w.max(1) as i32, img_h.max(1) as i32);
    }
    if mon_aspect > img_aspect {
        // Target monitor is wider (e.g., 21:9 / 32:9): keep full width, center-crop height.
        let sw = iw;
        let sh = (iw / mon_aspect).clamp(1.0, ih);
        let sy = ((ih - sh) * 0.5).max(0.0);
        (0, sy.round() as i32, sw.round() as i32, sh.round() as i32)
    } else {
        // Target monitor is taller (e.g., 16:10 / 3:2 / 4:3 / portrait): keep full height, center-crop width.
        let sh = ih;
        let sw = (ih * mon_aspect).clamp(1.0, iw);
        let sx = ((iw - sw) * 0.5).max(0.0);
        (sx.round() as i32, 0, sw.round() as i32, sh.round() as i32)
    }
}

impl PrivacyScreen {
    pub fn new() -> Self {
        Self {
            active: Arc::new(AtomicBool::new(false)),
            wallpaper_id: Arc::new(Mutex::new(DEFAULT_PRIVACY_WALLPAPER_ID.to_string())),
            on_change: Mutex::new(None),
            #[cfg(windows)]
            hwnd_raw: Mutex::new(0),
            #[cfg(windows)]
            thread: Mutex::new(None),
        }
    }

    pub fn active_flag(&self) -> Arc<AtomicBool> {
        self.active.clone()
    }

    /// Returns the normalized active/configured privacy wallpaper ID.
    pub fn wallpaper_id(&self) -> String {
        self.wallpaper_id
            .lock()
            .map(|g| g.clone())
            .unwrap_or_else(|_| DEFAULT_PRIVACY_WALLPAPER_ID.to_string())
    }

    /// Sets the privacy screensaver wallpaper preset ID.
    /// If the privacy screen is currently active on Windows, refreshes the physical screen live.
    pub fn set_wallpaper(&self, id: &str) -> String {
        let norm = normalize_wallpaper_id(id).to_string();
        if let Ok(mut g) = self.wallpaper_id.lock() {
            *g = norm.clone();
        }
        #[cfg(windows)]
        {
            if self.active.load(Ordering::Acquire) {
                let hwnd = self.hwnd_raw.lock().map(|g| *g).unwrap_or(0);
                if hwnd != 0 {
                    win_privacy::refresh_privacy_wallpaper(hwnd);
                }
            }
        }
        norm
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

    /// Atomically updates wallpaper (when provided) and toggles privacy screen state.
    pub fn set_enabled_with_wallpaper(&self, enable: bool, wallpaper: Option<&str>) -> bool {
        if let Some(wp) = wallpaper {
            let trimmed = wp.trim();
            if !trimmed.is_empty() {
                self.set_wallpaper(trimmed);
            }
        }
        self.set_enabled(enable)
    }

    #[cfg(windows)]
    fn enable(&self) -> bool {
        if self.active.load(Ordering::Acquire) {
            return true;
        }
        let active_flag = self.active.clone();
        let wallpaper_id = self.wallpaper_id.clone();
        let on_change = self.on_change.lock().ok().and_then(|g| g.clone());
        let (ready_tx, ready_rx) = std::sync::mpsc::sync_channel::<isize>(1);

        let handle = std::thread::Builder::new()
            .name("qlink-privacy-screen".into())
            .spawn(move || {
                win_privacy::run_privacy_window(active_flag, wallpaper_id, on_change, ready_tx);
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
    use super::compute_cover_crop;
    use crate::privacy_wallpapers::SOLID_BLACK_WALLPAPER_ID;
    use std::ffi::c_void;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::{Arc, Mutex};
    use windows::core::{w, PCWSTR};
    use windows::Win32::Foundation::{BOOL, COLORREF, HWND, LPARAM, LRESULT, RECT, WPARAM};
    use windows::Win32::Graphics::Gdi::{
        BeginPaint, BitBlt, CreateCompatibleDC, CreateDIBSection, DeleteDC, DeleteObject,
        EndPaint, EnumDisplayMonitors, FillRect, GdiFlush, GetDC, GetStockObject, InvalidateRect,
        ReleaseDC, SelectObject, SetBrushOrgEx, SetStretchBltMode, StretchBlt, UpdateWindow,
        BITMAPINFO, BITMAPINFOHEADER, BI_RGB, BLACK_BRUSH, DIB_RGB_COLORS, HALFTONE, HBITMAP,
        HBRUSH, HDC, PAINTSTRUCT, SRCCOPY,
    };
    use windows::Win32::System::LibraryLoader::GetModuleHandleW;
    use windows::Win32::UI::Input::KeyboardAndMouse::{
        RegisterHotKey, UnregisterHotKey, MOD_ALT, MOD_CONTROL, MOD_SHIFT,
    };
    use windows::Win32::UI::WindowsAndMessaging::{
        CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW, GetMessageW,
        GetSystemMetrics, GetWindowLongPtrW, PostMessageW, PostQuitMessage, RegisterClassW,
        SendMessageW, SetLayeredWindowAttributes, SetWindowDisplayAffinity, SetWindowLongPtrW,
        SetWindowPos, ShowWindow, TranslateMessage, GWLP_USERDATA, HWND_BROADCAST, HWND_TOPMOST,
        LWA_ALPHA, MSG, SC_MONITORPOWER, SM_CXVIRTUALSCREEN, SM_CYVIRTUALSCREEN, SM_XVIRTUALSCREEN,
        SM_YVIRTUALSCREEN, SWP_NOACTIVATE, SW_SHOWNOACTIVATE, WDA_EXCLUDEFROMCAPTURE, WM_APP,
        WM_CLOSE, WM_DESTROY, WM_DISPLAYCHANGE, WM_ERASEBKGND, WM_HOTKEY, WM_PAINT, WM_SYSCOMMAND,
        WNDCLASSW, WS_EX_LAYERED, WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW, WS_EX_TOPMOST,
        WS_EX_TRANSPARENT, WS_POPUP,
    };

    const HOTKEY_EMERGENCY_EXIT: i32 = 0x514C; // "QL" Ctrl+Alt+Shift+P
    const HOTKEY_SETTINGS_EXIT: i32 = 0x514D; // Ctrl+Alt+P (default Desktop Settings shortcut)
    const VK_P: u32 = 0x50;
    const WM_APP_REFRESH_WALLPAPER: u32 = WM_APP + 11;

    struct CachedSurface {
        mem_dc: HDC,
        bmp: HBITMAP,
        width: i32,
        height: i32,
        rendered_wp: String,
    }

    impl Drop for CachedSurface {
        fn drop(&mut self) {
            unsafe {
                if !self.mem_dc.0.is_null() {
                    let _ = DeleteDC(self.mem_dc);
                }
                if !self.bmp.0.is_null() {
                    let _ = DeleteObject(self.bmp);
                }
            }
        }
    }

    struct PrivacyWndCtx {
        wallpaper_id: Arc<Mutex<String>>,
        vx: i32,
        vy: i32,
        vw: i32,
        vh: i32,
        cache: Option<CachedSurface>,
    }

    pub fn close_privacy_window(hwnd_raw: isize) {
        unsafe {
            let hwnd = HWND(hwnd_raw as *mut c_void);
            let _ = PostMessageW(hwnd, WM_CLOSE, WPARAM(0), LPARAM(0));
        }
    }

    pub fn refresh_privacy_wallpaper(hwnd_raw: isize) {
        unsafe {
            let hwnd = HWND(hwnd_raw as *mut c_void);
            let _ = PostMessageW(hwnd, WM_APP_REFRESH_WALLPAPER, WPARAM(0), LPARAM(0));
        }
    }

    fn decode_selected_wallpaper(wp_id: &str) -> Option<(u32, u32, Vec<u8>)> {
        if wp_id == SOLID_BLACK_WALLPAPER_ID {
            return None;
        }
        #[cfg(feature = "privacy-wallpapers-full")]
        {
            if let Some(bytes) = crate::privacy_wallpapers::full_wallpaper_jpeg(wp_id) {
                return crate::privacy_wallpapers::decode_image_bgra(bytes);
            }
        }
        // Fallback for non-full crates/tests: try lightweight thumbnail if present
        let meta = crate::privacy_wallpapers::wallpaper_meta(wp_id);
        if !meta.thumb_jpeg.is_empty() {
            return crate::privacy_wallpapers::decode_image_bgra(meta.thumb_jpeg);
        }
        None
    }

    unsafe extern "system" fn collect_monitor_cb(
        _hmon: windows::Win32::Graphics::Gdi::HMONITOR,
        _hdc: HDC,
        rc: *mut RECT,
        lparam: LPARAM,
    ) -> BOOL {
        if !rc.is_null() && lparam.0 != 0 {
            let list = &mut *(lparam.0 as *mut Vec<RECT>);
            list.push(*rc);
        }
        BOOL(1)
    }

    unsafe fn rebuild_cached_surface(ctx: &mut PrivacyWndCtx) {
        let wp_id = ctx
            .wallpaper_id
            .lock()
            .map(|g| g.clone())
            .unwrap_or_default();

        ctx.cache = None;
        let vw = ctx.vw.max(1);
        let vh = ctx.vh.max(1);

        let screen_dc = GetDC(HWND::default());
        let dst_dc = CreateCompatibleDC(screen_dc);
        if dst_dc.0.is_null() {
            let _ = ReleaseDC(HWND::default(), screen_dc);
            return;
        }

        let bmi = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: vw,
                biHeight: -vh, // top-down
                biPlanes: 1,
                biBitCount: 24, // 24bpp BI_RGB has no alpha byte that HALFTONE StretchBlt/DWM layered window can zero out
                biCompression: BI_RGB.0,
                ..Default::default()
            },
            ..Default::default()
        };
        let mut dst_bits: *mut c_void = std::ptr::null_mut();
        let Ok(dst_bmp) = CreateDIBSection(screen_dc, &bmi, DIB_RGB_COLORS, &mut dst_bits, None, 0)
        else {
            let _ = DeleteDC(dst_dc);
            let _ = ReleaseDC(HWND::default(), screen_dc);
            return;
        };
        let old_dst = SelectObject(dst_dc, dst_bmp);

        // Always base-fill pure black first (handles solid_black and any uncovered virtual gaps).
        let full_rc = RECT {
            left: 0,
            top: 0,
            right: vw,
            bottom: vh,
        };
        let _ = FillRect(dst_dc, &full_rc, HBRUSH(GetStockObject(BLACK_BRUSH).0));

        if let Some((img_w, img_h, bgra)) = decode_selected_wallpaper(&wp_id) {
            let src_bmi = BITMAPINFO {
                bmiHeader: BITMAPINFOHEADER {
                    biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                    biWidth: img_w as i32,
                    biHeight: -(img_h as i32), // top-down matching WIC
                    biPlanes: 1,
                    biBitCount: 32,
                    biCompression: BI_RGB.0,
                    ..Default::default()
                },
                ..Default::default()
            };
            let mut src_bits: *mut c_void = std::ptr::null_mut();
            if let Ok(src_bmp) =
                CreateDIBSection(screen_dc, &src_bmi, DIB_RGB_COLORS, &mut src_bits, None, 0)
            {
                if !src_bits.is_null() {
                    let expected = (img_w as usize) * (img_h as usize) * 4;
                    if bgra.len() >= expected {
                        std::ptr::copy_nonoverlapping(bgra.as_ptr(), src_bits as *mut u8, expected);
                    }
                    let _ = GdiFlush();
                    let src_dc = CreateCompatibleDC(screen_dc);
                    if !src_dc.0.is_null() {
                        let old_src = SelectObject(src_dc, src_bmp);
                        let _ = SetStretchBltMode(dst_dc, HALFTONE);
                        let _ = SetBrushOrgEx(dst_dc, 0, 0, None);

                        let mut monitors: Vec<RECT> = Vec::new();
                        let _ = EnumDisplayMonitors(
                            None,
                            None,
                            Some(collect_monitor_cb),
                            LPARAM(&mut monitors as *mut Vec<RECT> as isize),
                        );
                        if monitors.is_empty() {
                            monitors.push(RECT {
                                left: ctx.vx,
                                top: ctx.vy,
                                right: ctx.vx + vw,
                                bottom: ctx.vy + vh,
                            });
                        }

                        for mon in monitors {
                            let mw = (mon.right - mon.left).max(1);
                            let mh = (mon.bottom - mon.top).max(1);
                            let dx = mon.left - ctx.vx;
                            let dy = mon.top - ctx.vy;
                            let (sx, sy, sw, sh) = compute_cover_crop(img_w, img_h, mw, mh);
                            let _ = StretchBlt(
                                dst_dc, dx, dy, mw, mh, src_dc, sx, sy, sw, sh, SRCCOPY,
                            );
                        }

                        let _ = GdiFlush();
                        let _ = SelectObject(src_dc, old_src);
                        let _ = DeleteDC(src_dc);
                    }
                }
                let _ = DeleteObject(src_bmp);
            }
        } else if wp_id != SOLID_BLACK_WALLPAPER_ID {
            tracing::warn!(wallpaper = %wp_id, "Privacy wallpaper decode returned None; showing black fallback");
        }

        let _ = old_dst;
        let _ = ReleaseDC(HWND::default(), screen_dc);
        ctx.cache = Some(CachedSurface {
            mem_dc: dst_dc,
            bmp: dst_bmp,
            width: vw,
            height: vh,
            rendered_wp: wp_id,
        });
    }

    pub fn run_privacy_window(
        active_flag: Arc<AtomicBool>,
        wallpaper_id: Arc<Mutex<String>>,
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

            let mut ctx = Box::new(PrivacyWndCtx {
                wallpaper_id,
                vx,
                vy,
                vw,
                vh,
                cache: None,
            });
            rebuild_cached_surface(&mut ctx);
            let ctx_ptr = Box::into_raw(ctx);
            SetWindowLongPtrW(hwnd, GWLP_USERDATA, ctx_ptr as isize);

            // 100% opaque on physical screen, while WS_EX_TRANSPARENT passes clicks through
            let _ = SetLayeredWindowAttributes(hwnd, COLORREF(0), 255, LWA_ALPHA);
            // Critical: Exclude this privacy curtain from DXGI/WGC screen capture so remote Viewer
            // continues seeing the real desktop with zero blackout!
            let affinity_ok = SetWindowDisplayAffinity(hwnd, WDA_EXCLUDEFROMCAPTURE).is_ok();
            if !affinity_ok {
                // Fail-safe: NEVER display an opaque curtain that DXGI would capture (blinding Viewer).
                // Tear down the overlay and fall back to hardware monitor power-off (`SC_MONITORPOWER`).
                tracing::warn!(
                    "WDA_EXCLUDEFROMCAPTURE rejected by OS/driver; aborting curtain to avoid remote blackout and falling back to monitor power-off"
                );
                let _ = DestroyWindow(hwnd);
                let _ = SendMessageW(
                    HWND_BROADCAST,
                    WM_SYSCOMMAND,
                    WPARAM(SC_MONITORPOWER as usize),
                    LPARAM(2),
                );
                active_flag.store(false, Ordering::Release);
                let _ = ready_tx.send(0);
                return;
            }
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
            let _ = InvalidateRect(hwnd, None, false);
            let _ = UpdateWindow(hwnd);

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
            SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0);
            drop(Box::from_raw(ctx_ptr));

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
            WM_ERASEBKGND => LRESULT(1),
            WM_PAINT => {
                let mut ps = PAINTSTRUCT::default();
                let hdc = BeginPaint(hwnd, &mut ps);
                let ptr = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *mut PrivacyWndCtx;
                if !ptr.is_null() {
                    let ctx = &mut *ptr;
                    let cur_wp = ctx
                        .wallpaper_id
                        .lock()
                        .map(|g| g.clone())
                        .unwrap_or_default();
                    let need_rebuild = match ctx.cache {
                        Some(ref c) => {
                            c.width != ctx.vw || c.height != ctx.vh || c.rendered_wp != cur_wp
                        }
                        None => true,
                    };
                    if need_rebuild {
                        rebuild_cached_surface(ctx);
                    }
                    if let Some(ref c) = ctx.cache {
                        let _ = BitBlt(hdc, 0, 0, c.width, c.height, c.mem_dc, 0, 0, SRCCOPY);
                    } else {
                        let rc = RECT {
                            left: 0,
                            top: 0,
                            right: ctx.vw.max(1),
                            bottom: ctx.vh.max(1),
                        };
                        let _ = FillRect(hdc, &rc, HBRUSH(GetStockObject(BLACK_BRUSH).0));
                    }
                }
                let _ = EndPaint(hwnd, &ps);
                LRESULT(0)
            }
            WM_APP_REFRESH_WALLPAPER => {
                let ptr = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *mut PrivacyWndCtx;
                if !ptr.is_null() {
                    rebuild_cached_surface(&mut *ptr);
                }
                let _ = InvalidateRect(hwnd, None, false);
                LRESULT(0)
            }
            WM_DISPLAYCHANGE => {
                // PRIV-04: Re-cover entire virtual desktop & adapt per-monitor wallpapers immediately on hot-plug/DPI/rotation!
                let vx = GetSystemMetrics(SM_XVIRTUALSCREEN);
                let vy = GetSystemMetrics(SM_YVIRTUALSCREEN);
                let vw = GetSystemMetrics(SM_CXVIRTUALSCREEN).max(1);
                let vh = GetSystemMetrics(SM_CYVIRTUALSCREEN).max(1);
                let _ = SetWindowPos(hwnd, HWND_TOPMOST, vx, vy, vw, vh, SWP_NOACTIVATE);
                let ptr = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *mut PrivacyWndCtx;
                if !ptr.is_null() {
                    let ctx = &mut *ptr;
                    ctx.vx = vx;
                    ctx.vy = vy;
                    ctx.vw = vw;
                    ctx.vh = vh;
                    rebuild_cached_surface(ctx);
                }
                let _ = InvalidateRect(hwnd, None, false);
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cover_crop_adapts_to_various_device_aspect_ratios() {
        // 16:9 image on 16:9 monitor -> full frame
        assert_eq!(compute_cover_crop(2720, 1530, 1920, 1080), (0, 0, 2720, 1530));
        // 16:9 image on 21:9 ultrawide (3440x1440) -> full width, center crop height
        let (sx, sy, sw, sh) = compute_cover_crop(2720, 1530, 3440, 1440);
        assert_eq!(sx, 0);
        assert_eq!(sw, 2720);
        assert!(sy > 0 && sh < 1530);
        // 16:9 image on 16:10 laptop (2560x1600) -> full height, center crop width
        let (sx, sy, sw, sh) = compute_cover_crop(2720, 1530, 2560, 1600);
        assert_eq!(sy, 0);
        assert_eq!(sh, 1530);
        assert!(sx > 0 && sw < 2720);
        // 16:9 image on 9:16 portrait monitor (1080x1920) -> full height, center crop width
        let (sx, sy, sw, sh) = compute_cover_crop(2720, 1530, 1080, 1920);
        assert_eq!(sy, 0);
        assert_eq!(sh, 1530);
        assert!(sx > 800 && sw < 900);
    }
}
