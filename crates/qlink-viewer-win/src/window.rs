//! Pure-Rust Hardware-Accelerated Direct2D + DirectWrite Custom Frameless Remote Desktop Viewer.
//!
//! - Per-Monitor DPI v2 aware: razor-sharp ClearType DirectWrite typography & 16x anti-aliased vector UI
//! - GPU-accelerated Direct2D video presentation filling 100% of frameless dark window (NO native white bar)
//! - Exact UU Remote / Mobile-unified floating right action drawer with multi-page navigation stack,
//!   smooth iOS/UU toggle switches, icon quick-tiles, quality/FPS/display/security/shortcuts/network sub-pages
//! - Unified Virtual Mouse engine (same logic & 13 Windows 11 dynamic cursor shapes as Mobile;
//!   hides native host cursor in control mode, restores native host cursor in Watch-Only mode)
//! - Exact pure-black connecting screen with smooth anti-aliased rotating dual-arc spinner & Chinese status

use serde::Deserialize;
use std::collections::HashMap;
use std::sync::Mutex;

/// Lock-free-style latest-coordinate mouse coalescer shared between the Win32 message loop and
/// the async QUIC sender. Eliminates 1000Hz gaming-mouse flooding & QUIC stream HOL blocking!
pub struct FastMouseCoalescer {
    latest: Mutex<Option<(f32, f32)>>,
    pub notify: tokio::sync::Notify,
}

impl Default for FastMouseCoalescer {
    fn default() -> Self {
        Self {
            latest: Mutex::new(None),
            notify: tokio::sync::Notify::new(),
        }
    }
}

impl FastMouseCoalescer {
    pub fn set(&self, x: f32, y: f32) {
        if let Ok(mut g) = self.latest.lock() {
            *g = Some((x, y));
        }
        self.notify.notify_one();
    }

    pub fn take(&self) -> Option<(f32, f32)> {
        self.latest.lock().ok().and_then(|mut g| g.take())
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[allow(dead_code)]
pub enum ViewerShortcutAction {
    ToggleViewMode,
    ToggleMute,
    PrevScreen,
    NextScreen,
    TogglePrivacyScreen,
    ExitPrivacy,
    SendCad,
    ToggleNetHud,
    OpenFiles,
    SwitchWindow,
    ToggleToolbar,
    ToggleFab,
    ToggleAnnotate,
    ToggleClipboard,
    ShowDesktop,
    ShowAllWindows,
    OpenTaskManager,
    LockWorkstation,
    RequestIdr,
    SetQualityAuto,
    SetQualitySmooth,
    SetQualityHd,
    SetQualityOriginal,
    SetFps30,
    SetFps60,
    SetFps120,
    SetFps144,
}

#[derive(Debug, Clone, Default)]
pub struct ViewerUiState {
    pub view_only: bool,
    pub muted: bool,
    pub clipboard_enabled: bool,
    pub privacy_active: bool,
    pub show_net_hud: bool,
    pub display_count: u32,
    pub active_display: u32,
    pub quality_idx: u8, // 0=自动, 1=流畅, 2=高清, 3=原画
    pub target_fps: u32, // 30, 60, 120, 144
    pub route_label: String,
    pub fps: f64,
    pub mbps: f64,
    pub rtt_ms: f64,
    pub frame_delay_ms: f64,
    pub loss_pct: f64,
    pub res_w: u32,
    pub res_h: u32,
    pub fec_frames: u64,
    pub bytes_rx_total: u64,
    pub elapsed_secs: u64,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct MacKeyMapping {
    pub win_key: String,
    pub alt_key: String,
    pub ctrl_key: String,
}

impl Default for MacKeyMapping {
    fn default() -> Self {
        Self {
            win_key: "command".into(),
            alt_key: "option".into(),
            ctrl_key: "control".into(),
        }
    }
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct ViewerKeymapConfig {
    pub local_only_shortcuts: Vec<Vec<String>>,
    pub function_shortcuts: HashMap<String, Vec<String>>,
    pub mac_key_mapping: MacKeyMapping,
    pub target_is_mac: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ParsedChord {
    pub ctrl: bool,
    pub alt: bool,
    pub shift: bool,
    pub win: bool,
    pub vk: u32,
}

pub fn token_to_vk(token: &str) -> Option<u32> {
    let t = token.trim().to_ascii_lowercase();
    if t.len() == 1 {
        let ch = t.as_bytes()[0];
        if ch.is_ascii_lowercase() {
            return Some((ch - b'a' + 0x41) as u32);
        }
        if ch.is_ascii_digit() {
            return Some(ch as u32);
        }
    }
    if let Some(num) = t.strip_prefix('f').and_then(|s| s.parse::<u32>().ok()) {
        if (1..=24).contains(&num) {
            return Some(0x6F + num);
        }
    }
    match t.as_str() {
        "ctrl" | "control" => Some(0x11),
        "alt" | "option" => Some(0x12),
        "shift" => Some(0x10),
        "win" | "meta" | "cmd" | "command" => Some(0x5B),
        "tab" => Some(0x09),
        "enter" | "return" => Some(0x0D),
        "esc" | "escape" => Some(0x1B),
        "space" => Some(0x20),
        "backspace" => Some(0x08),
        "del" | "delete" => Some(0x2E),
        "ins" | "insert" => Some(0x2D),
        "home" => Some(0x24),
        "end" => Some(0x23),
        "pageup" | "pgup" => Some(0x21),
        "pagedown" | "pgdn" => Some(0x22),
        "left" | "arrowleft" => Some(0x25),
        "up" | "arrowup" => Some(0x26),
        "right" | "arrowright" => Some(0x27),
        "down" | "arrowdown" => Some(0x28),
        "printscreen" | "prtsc" => Some(0x2C),
        "-" | "minus" => Some(0xBD),
        "=" | "equal" => Some(0xBB),
        "[" => Some(0xDB),
        "]" => Some(0xDD),
        ";" => Some(0xBA),
        "'" => Some(0xDE),
        "," => Some(0xBC),
        "." => Some(0xBE),
        "/" => Some(0xBF),
        "\\" => Some(0xDC),
        "`" => Some(0xC0),
        _ => None,
    }
}

pub fn parse_shortcut_chord(tokens: &[String]) -> Option<ParsedChord> {
    if tokens.is_empty() {
        return None;
    }
    let mut ctrl = false;
    let mut alt = false;
    let mut shift = false;
    let mut win = false;
    let mut primary = 0u32;
    for tok in tokens {
        match tok.trim().to_ascii_lowercase().as_str() {
            "ctrl" | "control" => ctrl = true,
            "alt" | "option" => alt = true,
            "shift" => shift = true,
            "win" | "meta" | "cmd" | "command" => win = true,
            other => {
                if let Some(vk) = token_to_vk(other) {
                    primary = vk;
                }
            }
        }
    }
    if primary == 0 {
        return None;
    }
    Some(ParsedChord {
        ctrl,
        alt,
        shift,
        win,
        vk: primary,
    })
}

pub fn remap_modifier_vk(vk: u32, cfg: &ViewerKeymapConfig) -> u32 {
    if !cfg.target_is_mac {
        return vk;
    }
    let map_target = |target: &str, right: bool| -> u32 {
        match target.to_ascii_lowercase().as_str() {
            "command" | "cmd" | "win" | "meta" => if right { 0x5C } else { 0x5B },
            "control" | "ctrl" => if right { 0xA3 } else { 0xA2 },
            "option" | "alt" => if right { 0xA5 } else { 0xA4 },
            _ => vk,
        }
    };
    match vk {
        0x5B => map_target(&cfg.mac_key_mapping.win_key, false),
        0x5C => map_target(&cfg.mac_key_mapping.win_key, true),
        0x12 | 0xA4 => map_target(&cfg.mac_key_mapping.alt_key, false),
        0xA5 => map_target(&cfg.mac_key_mapping.alt_key, true),
        0x11 | 0xA2 => map_target(&cfg.mac_key_mapping.ctrl_key, false),
        0xA3 => map_target(&cfg.mac_key_mapping.ctrl_key, true),
        _ => vk,
    }
}

#[cfg(windows)]
mod win_impl {
    use super::{
        parse_shortcut_chord, remap_modifier_vk, FastMouseCoalescer, ParsedChord,
        ViewerKeymapConfig, ViewerShortcutAction, ViewerUiState,
    };
    use qlink_proto::control::{
        CursorShape, InputEvent, InputKind, KeyEvent, MouseButton, MouseMoveAbs, MouseWheel,
    };
    use std::f32::consts::PI;
    use std::sync::atomic::{AtomicBool, AtomicIsize, Ordering};
    use std::sync::{Arc, Mutex};
    use std::time::{Duration, Instant};
    use tokio::sync::mpsc;
    use windows::core::{w, Interface, PCWSTR};
    use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
    use windows::Win32::Graphics::Direct2D::Common::{
        D2D1_ALPHA_MODE_IGNORE, D2D1_COLOR_F, D2D1_FIGURE_BEGIN_FILLED, D2D1_FIGURE_BEGIN_HOLLOW,
        D2D1_FIGURE_END_CLOSED, D2D1_FIGURE_END_OPEN, D2D1_PIXEL_FORMAT, D2D_POINT_2F, D2D_RECT_F,
        D2D_SIZE_U,
    };
    use windows::Win32::Graphics::Direct2D::{
        D2D1CreateFactory, ID2D1Bitmap, ID2D1DeviceContext, ID2D1Factory, ID2D1HwndRenderTarget,
        ID2D1SolidColorBrush, ID2D1StrokeStyle, D2D1_ANTIALIAS_MODE_PER_PRIMITIVE,
        D2D1_BITMAP_INTERPOLATION_MODE_LINEAR, D2D1_BITMAP_INTERPOLATION_MODE_NEAREST_NEIGHBOR,
        D2D1_BITMAP_PROPERTIES, D2D1_CAP_STYLE_ROUND, D2D1_ELLIPSE,
        D2D1_FACTORY_TYPE_SINGLE_THREADED, D2D1_FEATURE_LEVEL_DEFAULT,
        D2D1_HWND_RENDER_TARGET_PROPERTIES, D2D1_INTERPOLATION_MODE_HIGH_QUALITY_CUBIC,
        D2D1_LINE_JOIN_ROUND, D2D1_PRESENT_OPTIONS_IMMEDIATELY, D2D1_RENDER_TARGET_PROPERTIES,
        D2D1_RENDER_TARGET_TYPE_DEFAULT, D2D1_RENDER_TARGET_USAGE_NONE, D2D1_ROUNDED_RECT,
        D2D1_STROKE_STYLE_PROPERTIES, D2D1_TEXT_ANTIALIAS_MODE_CLEARTYPE,
    };
    use windows::Win32::Graphics::DirectWrite::{
        DWriteCreateFactory, IDWriteFactory, IDWriteTextFormat, DWRITE_FACTORY_TYPE_SHARED,
        DWRITE_FONT_STRETCH_NORMAL, DWRITE_FONT_STYLE_NORMAL, DWRITE_FONT_WEIGHT_MEDIUM,
        DWRITE_FONT_WEIGHT_NORMAL, DWRITE_FONT_WEIGHT_SEMI_BOLD,
        DWRITE_PARAGRAPH_ALIGNMENT_CENTER, DWRITE_TEXT_ALIGNMENT_CENTER,
        DWRITE_TEXT_ALIGNMENT_LEADING, DWRITE_TEXT_ALIGNMENT_TRAILING, DWRITE_WORD_WRAPPING_NO_WRAP,
        DWRITE_WORD_WRAPPING_WRAP,
    };
    use windows::Win32::Graphics::Dwm::{
        DwmSetWindowAttribute, DWMWA_USE_IMMERSIVE_DARK_MODE, DWMWA_WINDOW_CORNER_PREFERENCE,
        DWMWCP_ROUND,
    };
    use windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_B8G8R8A8_UNORM;
    use windows::Win32::Graphics::Gdi::{
        BeginPaint, EndPaint, GetMonitorInfoW, InvalidateRect, MonitorFromWindow, PAINTSTRUCT,
        MONITORINFO, MONITOR_DEFAULTTONEAREST,
    };
    use windows::Win32::System::Com::{CoInitializeEx, CoUninitialize, COINIT_APARTMENTTHREADED};
    use windows::Win32::System::LibraryLoader::GetModuleHandleW;
    use windows::Win32::UI::HiDpi::GetDpiForWindow;
    use windows::Win32::UI::Input::KeyboardAndMouse::{
        GetAsyncKeyState, ReleaseCapture, SetCapture, TrackMouseEvent, TME_LEAVE, TRACKMOUSEEVENT,
    };
    use windows::Win32::UI::WindowsAndMessaging::*;

    const WM_APP_FRAME: u32 = WM_APP + 1;
    const WM_APP_TITLE: u32 = WM_APP + 2;
    const WM_APP_CURSOR: u32 = WM_APP + 3;
    const WM_APP_UI_SYNC: u32 = WM_APP + 4;
    const WM_MOUSELEAVE_MSG: u32 = 0x02A3;
    const TIMER_ANIM: usize = 1;

    #[derive(Clone, Copy, PartialEq, Eq)]
    enum DrawerPage {
        Main,
        Quality,
        Screen,
        Security,
        SystemActions,
        Network,
    }

    #[derive(Clone, Copy, PartialEq, Eq)]
    enum UiHitId {
        None,
        ConnectingExit,
        FabToggle,
        RailToggleDrawer,
        RailHide,
        HudToggleCompact,
        DrawerBack,
        DrawerCollapse,
        WatchExit,
        WatchFullscreen,
        NavQuality,
        NavScreen,
        NavSecurity,
        NavSystemActions,
        NavNetwork,
        ToggleFullscreen,
        ToggleViewMode,
        ToggleMute,
        NextScreen,
        PrevScreen,
        ToggleScaleFill,
        ToggleClipboard,
        ToggleNetHud,
        TogglePrivacy,
        OpenFiles,
        RequestIdr,
        MinimizeWindow,
        ExitSession,
        QualityAuto,
        QualitySmooth,
        QualityHd,
        QualityOriginal,
        Fps30,
        Fps60,
        Fps120,
        Fps144,
        ShowAllWindows,
        ShowDesktop,
        TaskManager,
        SendCad,
        SwitchWindow,
        LockWorkstation,
    }

    #[derive(Clone, Copy)]
    enum IconKind {
        Power,
        Fullscreen,
        SpeakerOn,
        SpeakerOff,
        Eye,
        Displays,
        Shield,
        Folder,
        Minimize,
        Refresh,
        Sliders,
        Signal,
        Clipboard,
        QualityHd,
        Grid,
        Lock,
        ChevronRight,
        ChevronLeft,
        Check,
    }

    #[derive(Clone)]
    struct HitBox {
        rect: D2D_RECT_F,
        id: UiHitId,
    }

    #[inline]
    fn rgba(r: u8, g: u8, b: u8, a: f32) -> D2D1_COLOR_F {
        D2D1_COLOR_F {
            r: r as f32 / 255.0,
            g: g as f32 / 255.0,
            b: b as f32 / 255.0,
            a,
        }
    }

    #[inline]
    fn pt_in_d2d(rc: D2D_RECT_F, x: f32, y: f32) -> bool {
        x >= rc.left && x <= rc.right && y >= rc.top && y <= rc.bottom
    }

    #[inline]
    fn d2d_rect(l: f32, t: f32, r: f32, b: f32) -> D2D_RECT_F {
        D2D_RECT_F {
            left: l,
            top: t,
            right: r,
            bottom: b,
        }
    }

    #[inline]
    fn d2d_pt(x: f32, y: f32) -> D2D_POINT_2F {
        D2D_POINT_2F { x, y }
    }

    fn format_bytes_mb(bytes: u64) -> String {
        let mb = bytes as f64 / (1024.0 * 1024.0);
        if mb >= 1024.0 {
            format!("{:.2} GB", mb / 1024.0)
        } else {
            format!("{:.1} MB", mb)
        }
    }

    fn format_duration(secs: u64) -> String {
        format!("{:02}:{:02}:{:02}", secs / 3600, (secs % 3600) / 60, secs % 60)
    }

    struct OverlayInteract {
        sidebar_open: bool,
        rail_hidden: bool,
        page: DrawerPage,
        hud_compact: bool,
        scale_fill: bool,
        fab_y_ratio: f32,
        fab_dragging: bool,
        fab_drag_moved: bool,
        fab_press_pt: (f32, f32),
        fab_press_y_ratio: f32,
        hovered: UiHitId,
        hit_boxes: Vec<HitBox>,
        sidebar_rect: D2D_RECT_F,
        rail_rect: D2D_RECT_F,
        hud_rect: D2D_RECT_F,
        // Virtual Mouse state (unified with Mobile)
        mouse_x: f32,
        mouse_y: f32,
        mouse_in_client: bool,
        mouse_tracking: bool,
        left_down: bool,
        middle_down: bool,
        last_cursor_paint: Instant,
    }

    impl Default for OverlayInteract {
        fn default() -> Self {
            Self {
                sidebar_open: false,
                rail_hidden: false,
                page: DrawerPage::Main,
                hud_compact: false,
                scale_fill: false,
                fab_y_ratio: 0.42,
                fab_dragging: false,
                fab_drag_moved: false,
                fab_press_pt: (0.0, 0.0),
                fab_press_y_ratio: 0.42,
                hovered: UiHitId::None,
                hit_boxes: Vec::with_capacity(56),
                sidebar_rect: d2d_rect(0.0, 0.0, 0.0, 0.0),
                rail_rect: d2d_rect(0.0, 0.0, 0.0, 0.0),
                hud_rect: d2d_rect(0.0, 0.0, 0.0, 0.0),
                mouse_x: 0.0,
                mouse_y: 0.0,
                mouse_in_client: false,
                mouse_tracking: false,
                left_down: false,
                middle_down: false,
                last_cursor_paint: Instant::now() - Duration::from_secs(1),
            }
        }
    }

    struct D2dFonts {
        dpi_bucket: i32,
        title: IDWriteTextFormat,
        section: IDWriteTextFormat,
        body: IDWriteTextFormat,
        body_bold: IDWriteTextFormat,
        sub: IDWriteTextFormat,
        tile: IDWriteTextFormat,
        mono: IDWriteTextFormat,
        status: IDWriteTextFormat,
    }

    struct D2dRenderer {
        factory: ID2D1Factory,
        dwrite: IDWriteFactory,
        round_stroke: Option<ID2D1StrokeStyle>,
        rt: Option<ID2D1HwndRenderTarget>,
        brush: Option<ID2D1SolidColorBrush>,
        video_bmp: Option<ID2D1Bitmap>,
        video_bmp_size: (u32, u32),
        fonts: Option<D2dFonts>,
    }

    impl D2dRenderer {
        fn new() -> Option<Self> {
            unsafe {
                let factory: ID2D1Factory =
                    D2D1CreateFactory(D2D1_FACTORY_TYPE_SINGLE_THREADED, None).ok()?;
                let dwrite: IDWriteFactory = DWriteCreateFactory(DWRITE_FACTORY_TYPE_SHARED).ok()?;
                let stroke_props = D2D1_STROKE_STYLE_PROPERTIES {
                    startCap: D2D1_CAP_STYLE_ROUND,
                    endCap: D2D1_CAP_STYLE_ROUND,
                    dashCap: D2D1_CAP_STYLE_ROUND,
                    lineJoin: D2D1_LINE_JOIN_ROUND,
                    miterLimit: 2.0,
                    ..Default::default()
                };
                let round_stroke = factory.CreateStrokeStyle(&stroke_props, None).ok();
                Some(Self {
                    factory,
                    dwrite,
                    round_stroke,
                    rt: None,
                    brush: None,
                    video_bmp: None,
                    video_bmp_size: (0, 0),
                    fonts: None,
                })
            }
        }

        fn ensure_target(&mut self, hwnd: HWND, w: u32, h: u32) -> bool {
            if w == 0 || h == 0 {
                return false;
            }
            unsafe {
                if self.rt.is_none() {
                    let rt_props = D2D1_RENDER_TARGET_PROPERTIES {
                        r#type: D2D1_RENDER_TARGET_TYPE_DEFAULT,
                        pixelFormat: D2D1_PIXEL_FORMAT {
                            format: DXGI_FORMAT_B8G8R8A8_UNORM,
                            alphaMode: D2D1_ALPHA_MODE_IGNORE,
                        },
                        dpiX: 96.0,
                        dpiY: 96.0,
                        usage: D2D1_RENDER_TARGET_USAGE_NONE,
                        minLevel: D2D1_FEATURE_LEVEL_DEFAULT,
                    };
                    let hwnd_props = D2D1_HWND_RENDER_TARGET_PROPERTIES {
                        hwnd,
                        pixelSize: D2D_SIZE_U { width: w, height: h },
                        presentOptions: D2D1_PRESENT_OPTIONS_IMMEDIATELY,
                    };
                    if let Ok(rt) = self.factory.CreateHwndRenderTarget(&rt_props, &hwnd_props) {
                        rt.SetAntialiasMode(D2D1_ANTIALIAS_MODE_PER_PRIMITIVE);
                        rt.SetTextAntialiasMode(D2D1_TEXT_ANTIALIAS_MODE_CLEARTYPE);
                        let brush = rt.CreateSolidColorBrush(&rgba(255, 255, 255, 1.0), None).ok();
                        self.rt = Some(rt);
                        self.brush = brush;
                        self.video_bmp = None;
                        self.video_bmp_size = (0, 0);
                    }
                }
            }
            self.rt.is_some() && self.brush.is_some()
        }

        fn resize(&mut self, w: u32, h: u32) {
            if w == 0 || h == 0 {
                return;
            }
            unsafe {
                if let Some(ref rt) = self.rt {
                    let _ = rt.Resize(&D2D_SIZE_U { width: w, height: h });
                }
            }
        }

        fn invalidate_device(&mut self) {
            self.video_bmp = None;
            self.video_bmp_size = (0, 0);
            self.brush = None;
            self.rt = None;
        }

        fn ensure_fonts(&mut self, s: f32) {
            let bucket = (s * 100.0).round() as i32;
            if self.fonts.as_ref().is_some_and(|f| f.dpi_bucket == bucket) {
                return;
            }
            let make = |family: PCWSTR, weight, size: f32, wrap: bool| -> Option<IDWriteTextFormat> {
                unsafe {
                    let fmt = self
                        .dwrite
                        .CreateTextFormat(
                            family,
                            None,
                            weight,
                            DWRITE_FONT_STYLE_NORMAL,
                            DWRITE_FONT_STRETCH_NORMAL,
                            size,
                            w!("zh-CN"),
                        )
                        .ok()?;
                    let _ = fmt.SetParagraphAlignment(DWRITE_PARAGRAPH_ALIGNMENT_CENTER);
                    let _ = fmt.SetWordWrapping(if wrap {
                        DWRITE_WORD_WRAPPING_WRAP
                    } else {
                        DWRITE_WORD_WRAPPING_NO_WRAP
                    });
                    Some(fmt)
                }
            };
            let ui_fam = w!("Microsoft YaHei UI");
            let mono_fam = w!("Consolas");
            if let (
                Some(title),
                Some(section),
                Some(body),
                Some(body_bold),
                Some(sub),
                Some(tile),
                Some(mono),
                Some(status),
            ) = (
                make(ui_fam, DWRITE_FONT_WEIGHT_SEMI_BOLD, 14.5 * s, false),
                make(ui_fam, DWRITE_FONT_WEIGHT_SEMI_BOLD, 11.5 * s, false),
                make(ui_fam, DWRITE_FONT_WEIGHT_NORMAL, 12.5 * s, false),
                make(ui_fam, DWRITE_FONT_WEIGHT_SEMI_BOLD, 12.5 * s, false),
                make(ui_fam, DWRITE_FONT_WEIGHT_NORMAL, 11.0 * s, true),
                make(ui_fam, DWRITE_FONT_WEIGHT_MEDIUM, 10.5 * s, false),
                make(mono_fam, DWRITE_FONT_WEIGHT_NORMAL, 11.0 * s, false),
                make(ui_fam, DWRITE_FONT_WEIGHT_MEDIUM, 13.5 * s, false),
            ) {
                self.fonts = Some(D2dFonts {
                    dpi_bucket: bucket,
                    title,
                    section,
                    body,
                    body_bold,
                    sub,
                    tile,
                    mono,
                    status,
                });
            }
        }

        fn upload_video_frame(&mut self, fw: u32, fh: u32, bgra: &[u8]) {
            if fw == 0 || fh == 0 || bgra.len() < (fw as usize * fh as usize * 4) {
                return;
            }
            let Some(ref rt) = self.rt else { return };
            unsafe {
                if self.video_bmp.is_none() || self.video_bmp_size != (fw, fh) {
                    let props = D2D1_BITMAP_PROPERTIES {
                        pixelFormat: D2D1_PIXEL_FORMAT {
                            format: DXGI_FORMAT_B8G8R8A8_UNORM,
                            alphaMode: D2D1_ALPHA_MODE_IGNORE,
                        },
                        dpiX: 96.0,
                        dpiY: 96.0,
                    };
                    if let Ok(bmp) = rt.CreateBitmap(
                        D2D_SIZE_U { width: fw, height: fh },
                        Some(bgra.as_ptr() as *const _),
                        fw * 4,
                        &props,
                    ) {
                        self.video_bmp = Some(bmp);
                        self.video_bmp_size = (fw, fh);
                    }
                } else if let Some(ref bmp) = self.video_bmp {
                    let _ = bmp.CopyFromMemory(None, bgra.as_ptr() as *const _, fw * 4);
                }
            }
        }
    }

    struct FrameBuffer {
        width: u32,
        height: u32,
        bgra: Vec<u8>,
        dirty: bool,
    }

    struct SharedState {
        frame: Mutex<FrameBuffer>,
        title: Mutex<String>,
        connect_status: Mutex<String>,
        nudge_pill: Mutex<Option<(String, Instant)>>,
        has_frame: AtomicBool,
        ui_state: Mutex<ViewerUiState>,
        cursor_shape_id: Mutex<u64>,
        cursor_visible: AtomicBool,
        input_tx: mpsc::Sender<InputEvent>,
        fast_mouse: Arc<FastMouseCoalescer>,
        shortcut_tx: mpsc::Sender<ViewerShortcutAction>,
        keymap: ViewerKeymapConfig,
        local_only_chords: Vec<ParsedChord>,
        fn_chords: Vec<(ParsedChord, ViewerShortcutAction)>,
        fullscreen: AtomicBool,
        saved_rect: Mutex<Option<RECT>>,
        hwnd: AtomicIsize,
        started_at: Instant,
        interact: Mutex<OverlayInteract>,
        d2d: Mutex<Option<D2dRenderer>>,
    }

    #[derive(Clone)]
    pub struct ViewerWindowHandle {
        state: Arc<SharedState>,
    }

    impl ViewerWindowHandle {
        pub fn present(&self, width: u32, height: u32, bgra: Vec<u8>) {
            if let Ok(mut fb) = self.state.frame.lock() {
                fb.width = width;
                fb.height = height;
                fb.bgra = bgra;
                fb.dirty = true;
            }
            self.state.has_frame.store(true, Ordering::Release);
            let h = self.state.hwnd.load(Ordering::Acquire);
            if h != 0 {
                unsafe {
                    let _ = PostMessageW(HWND(h as *mut _), WM_APP_FRAME, WPARAM(0), LPARAM(0));
                }
            }
        }

        pub fn set_title(&self, title: String) {
            if let Ok(mut t) = self.state.title.lock() {
                *t = title;
            }
            let h = self.state.hwnd.load(Ordering::Acquire);
            if h != 0 {
                unsafe {
                    let _ = PostMessageW(HWND(h as *mut _), WM_APP_TITLE, WPARAM(0), LPARAM(0));
                }
            }
        }

        pub fn set_connection_status(&self, status: impl Into<String>) {
            if let Ok(mut s) = self.state.connect_status.lock() {
                *s = status.into();
            }
            let h = self.state.hwnd.load(Ordering::Acquire);
            if h != 0 {
                unsafe {
                    let _ = PostMessageW(HWND(h as *mut _), WM_APP_UI_SYNC, WPARAM(0), LPARAM(0));
                }
            }
        }

        pub fn show_nudge_pill(&self, text: impl Into<String>) {
            if let Ok(mut slot) = self.state.nudge_pill.lock() {
                *slot = Some((text.into(), Instant::now() + Duration::from_secs(6)));
            }
            let h = self.state.hwnd.load(Ordering::Acquire);
            if h != 0 {
                unsafe {
                    let _ = PostMessageW(HWND(h as *mut _), WM_APP_UI_SYNC, WPARAM(0), LPARAM(0));
                }
            }
        }

        pub fn update_ui_state(&self, ui: ViewerUiState) {
            if let Ok(mut g) = self.state.ui_state.lock() {
                *g = ui;
            }
            let h = self.state.hwnd.load(Ordering::Acquire);
            if h != 0 {
                unsafe {
                    let _ = PostMessageW(HWND(h as *mut _), WM_APP_UI_SYNC, WPARAM(0), LPARAM(0));
                }
            }
        }

        pub fn set_cursor(&self, shape: CursorShape) {
            if let Ok(mut id) = self.state.cursor_shape_id.lock() {
                *id = shape.shape_id;
            }
            self.state
                .cursor_visible
                .store(shape.visible, Ordering::Release);
            let h = self.state.hwnd.load(Ordering::Acquire);
            if h != 0 {
                unsafe {
                    let _ = PostMessageW(HWND(h as *mut _), WM_APP_CURSOR, WPARAM(0), LPARAM(0));
                }
            }
        }

        pub fn request_close(&self) {
            let h = self.state.hwnd.load(Ordering::Acquire);
            if h != 0 {
                unsafe {
                    let _ = PostMessageW(HWND(h as *mut _), WM_CLOSE, WPARAM(0), LPARAM(0));
                }
            }
        }
    }

    pub fn spawn_viewer_window(
        initial_title: String,
        initial_status: String,
        view_only: bool,
        input_tx: mpsc::Sender<InputEvent>,
        fast_mouse: Arc<FastMouseCoalescer>,
        shortcut_tx: mpsc::Sender<ViewerShortcutAction>,
        keymap: ViewerKeymapConfig,
        closed_tx: tokio::sync::oneshot::Sender<()>,
    ) -> ViewerWindowHandle {
        let local_only_chords: Vec<ParsedChord> = keymap
            .local_only_shortcuts
            .iter()
            .filter_map(|v| parse_shortcut_chord(v))
            .collect();
        let mut fn_chords = Vec::new();
        for (name, tokens) in &keymap.function_shortcuts {
            let action = match name.as_str() {
                "toggleViewMode" => Some(ViewerShortcutAction::ToggleViewMode),
                "toggleMute" => Some(ViewerShortcutAction::ToggleMute),
                "prevScreen" => Some(ViewerShortcutAction::PrevScreen),
                "nextScreen" => Some(ViewerShortcutAction::NextScreen),
                "togglePrivacyScreen" => Some(ViewerShortcutAction::TogglePrivacyScreen),
                "exitPrivacy" => Some(ViewerShortcutAction::ExitPrivacy),
                "sendCad" => Some(ViewerShortcutAction::SendCad),
                "toggleNetHud" => Some(ViewerShortcutAction::ToggleNetHud),
                "openFiles" => Some(ViewerShortcutAction::OpenFiles),
                "switchWindow" => Some(ViewerShortcutAction::SwitchWindow),
                "toggleToolbar" => Some(ViewerShortcutAction::ToggleToolbar),
                "toggleFab" => Some(ViewerShortcutAction::ToggleFab),
                "toggleAnnotate" => Some(ViewerShortcutAction::ToggleAnnotate),
                _ => None,
            };
            if let (Some(act), Some(ch)) = (action, parse_shortcut_chord(tokens)) {
                fn_chords.push((ch, act));
            }
        }

        let initial_ui = ViewerUiState {
            view_only,
            muted: false,
            clipboard_enabled: true,
            privacy_active: false,
            show_net_hud: true,
            display_count: 1,
            active_display: 0,
            quality_idx: 0,
            target_fps: 60,
            route_label: "智能选路".to_string(),
            ..Default::default()
        };

        let state = Arc::new(SharedState {
            frame: Mutex::new(FrameBuffer {
                width: 0,
                height: 0,
                bgra: Vec::new(),
                dirty: false,
            }),
            title: Mutex::new(initial_title.clone()),
            connect_status: Mutex::new(initial_status),
            nudge_pill: Mutex::new(None),
            has_frame: AtomicBool::new(false),
            ui_state: Mutex::new(initial_ui),
            cursor_shape_id: Mutex::new(0),
            cursor_visible: AtomicBool::new(true),
            input_tx,
            fast_mouse,
            shortcut_tx,
            keymap,
            local_only_chords,
            fn_chords,
            fullscreen: AtomicBool::new(false),
            saved_rect: Mutex::new(None),
            hwnd: AtomicIsize::new(0),
            started_at: Instant::now(),
            interact: Mutex::new(OverlayInteract::default()),
            d2d: Mutex::new(None),
        });

        let thread_state = state.clone();
        std::thread::Builder::new()
            .name("qlink-viewer-d2d".into())
            .spawn(move || {
                run_message_loop(initial_title, thread_state);
                let _ = closed_tx.send(());
            })
            .expect("spawn Win32 Direct2D viewer thread");

        ViewerWindowHandle { state }
    }

    fn dpi_scale_for(hwnd: HWND) -> f32 {
        unsafe {
            let dpi = GetDpiForWindow(hwnd);
            if dpi > 0 {
                (dpi as f32 / 96.0).clamp(1.0, 3.0)
            } else {
                1.0
            }
        }
    }

    fn compute_video_rect(
        cw: f32,
        ch: f32,
        fw: u32,
        fh: u32,
        fill: bool,
    ) -> D2D_RECT_F {
        if fill || fw == 0 || fh == 0 || cw <= 1.0 || ch <= 1.0 {
            return d2d_rect(0.0, 0.0, cw, ch);
        }
        let scale = (cw / fw as f32).min(ch / fh as f32);
        let dw = (fw as f32 * scale).round();
        let dh = (fh as f32 * scale).round();
        let dx = ((cw - dw) * 0.5).floor();
        let dy = ((ch - dh) * 0.5).floor();
        d2d_rect(dx, dy, dx + dw, dy + dh)
    }

    fn run_message_loop(initial_title: String, state: Arc<SharedState>) {
        unsafe {
            let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
            if let Ok(mut g) = state.d2d.lock() {
                *g = D2dRenderer::new();
            }

            let hinst = GetModuleHandleW(None).unwrap_or_default();
            let class_name = w!("QlinkViewerD2DWindowClass");
            let wc = WNDCLASSEXW {
                cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
                style: CS_HREDRAW | CS_VREDRAW | CS_DBLCLKS,
                lpfnWndProc: Some(wnd_proc),
                hInstance: hinst.into(),
                hCursor: LoadCursorW(None, IDC_ARROW).unwrap_or_default(),
                lpszClassName: class_name,
                ..Default::default()
            };
            RegisterClassExW(&wc);

            let title_u16: Vec<u16> = initial_title
                .encode_utf16()
                .chain(std::iter::once(0))
                .collect();
            let state_ptr = Arc::into_raw(state.clone()) as *mut std::ffi::c_void;

            // Default 1280x760 centered on primary monitor, frameless custom window (NO native white titlebar!)
            let scr_w = GetSystemMetrics(SM_CXSCREEN).max(1280);
            let scr_h = GetSystemMetrics(SM_CYSCREEN).max(760);
            let init_w = ((scr_w as f32) * 0.78).clamp(1080.0, 1720.0) as i32;
            let init_h = ((scr_h as f32) * 0.80).clamp(680.0, 1040.0) as i32;
            let init_x = (scr_w - init_w) / 2;
            let init_y = (scr_h - init_h) / 2;

            let style = WS_POPUP | WS_THICKFRAME | WS_MINIMIZEBOX | WS_MAXIMIZEBOX | WS_VISIBLE;
            let hwnd = CreateWindowExW(
                WINDOW_EX_STYLE::default(),
                class_name,
                PCWSTR(title_u16.as_ptr()),
                style,
                init_x,
                init_y,
                init_w,
                init_h,
                None,
                None,
                hinst,
                Some(state_ptr),
            )
            .expect("CreateWindowExW failed");

            let dark_on: i32 = 1;
            let _ = DwmSetWindowAttribute(
                hwnd,
                DWMWA_USE_IMMERSIVE_DARK_MODE,
                &dark_on as *const _ as *const _,
                std::mem::size_of::<i32>() as u32,
            );
            let corner_pref = DWMWCP_ROUND;
            let _ = DwmSetWindowAttribute(
                hwnd,
                DWMWA_WINDOW_CORNER_PREFERENCE,
                &corner_pref as *const _ as *const _,
                std::mem::size_of_val(&corner_pref) as u32,
            );

            state.hwnd.store(hwnd.0 as isize, Ordering::Release);
            let _ = ShowWindow(hwnd, SW_SHOW);
            let _ = SetTimer(hwnd, TIMER_ANIM, 30, None);

            let mut msg = MSG::default();
            while GetMessageW(&mut msg, None, 0, 0).into() {
                let _ = TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }
            let _ = KillTimer(hwnd, TIMER_ANIM);
            state.hwnd.store(0, Ordering::Release);
            if let Ok(mut g) = state.d2d.lock() {
                *g = None;
            }
            let _ = Arc::from_raw(state_ptr as *const SharedState);
            CoUninitialize();
        }
    }

    fn toggle_fullscreen(hwnd: HWND, state: &SharedState) {
        unsafe {
            let going_fs = !state.fullscreen.load(Ordering::Relaxed);
            if going_fs {
                let mut rc = RECT::default();
                let _ = GetWindowRect(hwnd, &mut rc);
                if let Ok(mut g) = state.saved_rect.lock() {
                    *g = Some(rc);
                }
                let mon = MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST);
                let mut mi = MONITORINFO {
                    cbSize: std::mem::size_of::<MONITORINFO>() as u32,
                    ..Default::default()
                };
                if GetMonitorInfoW(mon, &mut mi).as_bool() {
                    let mr = mi.rcMonitor;
                    let _ = SetWindowLongW(hwnd, GWL_STYLE, (WS_POPUP | WS_VISIBLE).0 as i32);
                    let _ = SetWindowPos(
                        hwnd,
                        HWND_TOP,
                        mr.left,
                        mr.top,
                        mr.right - mr.left,
                        mr.bottom - mr.top,
                        SWP_FRAMECHANGED | SWP_NOOWNERZORDER,
                    );
                }
            } else {
                let _ = SetWindowLongW(
                    hwnd,
                    GWL_STYLE,
                    (WS_POPUP | WS_THICKFRAME | WS_MINIMIZEBOX | WS_MAXIMIZEBOX | WS_VISIBLE).0
                        as i32,
                );
                let saved = state.saved_rect.lock().ok().and_then(|g| *g);
                if let Some(rc) = saved {
                    let _ = SetWindowPos(
                        hwnd,
                        HWND_NOTOPMOST,
                        rc.left,
                        rc.top,
                        rc.right - rc.left,
                        rc.bottom - rc.top,
                        SWP_FRAMECHANGED | SWP_NOOWNERZORDER,
                    );
                }
            }
            state.fullscreen.store(going_fs, Ordering::Release);
            let _ = InvalidateRect(hwnd, None, false);
        }
    }

    unsafe fn get_state(hwnd: HWND) -> Option<&'static SharedState> {
        let ptr = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *const SharedState;
        if ptr.is_null() {
            None
        } else {
            Some(&*ptr)
        }
    }

    fn client_to_norm(hwnd: HWND, state: &SharedState, lparam: LPARAM) -> Option<(f32, f32)> {
        let mut rc = RECT::default();
        unsafe {
            let _ = GetClientRect(hwnd, &mut rc);
        }
        let cw = (rc.right - rc.left).max(1) as f32;
        let ch = (rc.bottom - rc.top).max(1) as f32;
        let x = (lparam.0 & 0xFFFF) as i16 as f32;
        let y = ((lparam.0 >> 16) & 0xFFFF) as i16 as f32;
        let (fw, fh) = state
            .frame
            .lock()
            .map(|fb| (fb.width, fb.height))
            .unwrap_or((0, 0));
        let fill = state.interact.lock().map(|i| i.scale_fill).unwrap_or(false);
        let vr = compute_video_rect(cw, ch, fw, fh, fill);
        let vw = (vr.right - vr.left).max(1.0);
        let vh = (vr.bottom - vr.top).max(1.0);
        let nx = ((x - vr.left) / vw).clamp(0.0, 1.0);
        let ny = ((y - vr.top) / vh).clamp(0.0, 1.0);
        Some((nx, ny))
    }

    fn is_over_overlay(ov: &OverlayInteract, x: f32, y: f32) -> bool {
        if ov.sidebar_open && pt_in_d2d(ov.sidebar_rect, x, y) {
            return true;
        }
        if !ov.rail_hidden && pt_in_d2d(ov.rail_rect, x, y) {
            return true;
        }
        if pt_in_d2d(ov.hud_rect, x, y) {
            return true;
        }
        for hb in &ov.hit_boxes {
            if pt_in_d2d(hb.rect, x, y) {
                return true;
            }
        }
        false
    }

    fn hit_test_ui(ov: &OverlayInteract, x: f32, y: f32) -> UiHitId {
        for hb in ov.hit_boxes.iter().rev() {
            if pt_in_d2d(hb.rect, x, y) {
                return hb.id;
            }
        }
        UiHitId::None
    }

    fn dispatch_ui_click(hwnd: HWND, state: &SharedState, id: UiHitId) {
        let send_sc = |act: ViewerShortcutAction| {
            let _ = state.shortcut_tx.try_send(act);
        };
        match id {
            UiHitId::None => {}
            UiHitId::ConnectingExit | UiHitId::WatchExit | UiHitId::ExitSession => unsafe {
                let _ = PostMessageW(hwnd, WM_CLOSE, WPARAM(0), LPARAM(0));
            },
            UiHitId::FabToggle => {
                let view_only = state.ui_state.lock().map(|u| u.view_only).unwrap_or(false);
                if let Ok(mut ov) = state.interact.lock() {
                    if view_only {
                        ov.sidebar_open = true;
                        ov.page = DrawerPage::Main;
                    } else {
                        ov.rail_hidden = false;
                    }
                }
            }
            UiHitId::RailToggleDrawer => {
                if let Ok(mut ov) = state.interact.lock() {
                    ov.sidebar_open = !ov.sidebar_open;
                    ov.page = DrawerPage::Main;
                }
            }
            UiHitId::RailHide => {
                if let Ok(mut ov) = state.interact.lock() {
                    ov.rail_hidden = true;
                    ov.sidebar_open = false;
                    ov.page = DrawerPage::Main;
                }
            }
            UiHitId::HudToggleCompact => {
                if let Ok(mut ov) = state.interact.lock() {
                    ov.hud_compact = !ov.hud_compact;
                }
            }
            UiHitId::DrawerBack => {
                if let Ok(mut ov) = state.interact.lock() {
                    ov.page = DrawerPage::Main;
                }
            }
            UiHitId::DrawerCollapse => {
                if let Ok(mut ov) = state.interact.lock() {
                    ov.sidebar_open = false;
                    ov.page = DrawerPage::Main;
                }
            }
            UiHitId::NavQuality => {
                if let Ok(mut ov) = state.interact.lock() {
                    ov.page = DrawerPage::Quality;
                }
            }
            UiHitId::NavScreen => {
                if let Ok(mut ov) = state.interact.lock() {
                    ov.page = DrawerPage::Screen;
                }
            }
            UiHitId::NavSecurity => {
                if let Ok(mut ov) = state.interact.lock() {
                    ov.page = DrawerPage::Security;
                }
            }
            UiHitId::NavSystemActions => {
                if let Ok(mut ov) = state.interact.lock() {
                    ov.page = DrawerPage::SystemActions;
                }
            }
            UiHitId::NavNetwork => {
                if let Ok(mut ov) = state.interact.lock() {
                    ov.page = DrawerPage::Network;
                }
            }
            UiHitId::WatchFullscreen | UiHitId::ToggleFullscreen => {
                toggle_fullscreen(hwnd, state);
            }
            UiHitId::ToggleScaleFill => {
                if let Ok(mut ov) = state.interact.lock() {
                    ov.scale_fill = !ov.scale_fill;
                }
            }
            UiHitId::ToggleViewMode => send_sc(ViewerShortcutAction::ToggleViewMode),
            UiHitId::ToggleMute => send_sc(ViewerShortcutAction::ToggleMute),
            UiHitId::NextScreen => send_sc(ViewerShortcutAction::NextScreen),
            UiHitId::PrevScreen => send_sc(ViewerShortcutAction::PrevScreen),
            UiHitId::ToggleClipboard => send_sc(ViewerShortcutAction::ToggleClipboard),
            UiHitId::ToggleNetHud => send_sc(ViewerShortcutAction::ToggleNetHud),
            UiHitId::TogglePrivacy => send_sc(ViewerShortcutAction::TogglePrivacyScreen),
            UiHitId::OpenFiles => send_sc(ViewerShortcutAction::OpenFiles),
            UiHitId::RequestIdr => send_sc(ViewerShortcutAction::RequestIdr),
            UiHitId::QualityAuto => send_sc(ViewerShortcutAction::SetQualityAuto),
            UiHitId::QualitySmooth => send_sc(ViewerShortcutAction::SetQualitySmooth),
            UiHitId::QualityHd => send_sc(ViewerShortcutAction::SetQualityHd),
            UiHitId::QualityOriginal => send_sc(ViewerShortcutAction::SetQualityOriginal),
            UiHitId::Fps30 => send_sc(ViewerShortcutAction::SetFps30),
            UiHitId::Fps60 => send_sc(ViewerShortcutAction::SetFps60),
            UiHitId::Fps120 => send_sc(ViewerShortcutAction::SetFps120),
            UiHitId::Fps144 => send_sc(ViewerShortcutAction::SetFps144),
            UiHitId::ShowAllWindows => send_sc(ViewerShortcutAction::ShowAllWindows),
            UiHitId::ShowDesktop => send_sc(ViewerShortcutAction::ShowDesktop),
            UiHitId::TaskManager => send_sc(ViewerShortcutAction::OpenTaskManager),
            UiHitId::SendCad => send_sc(ViewerShortcutAction::SendCad),
            UiHitId::SwitchWindow => send_sc(ViewerShortcutAction::SwitchWindow),
            UiHitId::LockWorkstation => send_sc(ViewerShortcutAction::LockWorkstation),
            UiHitId::MinimizeWindow => unsafe {
                let _ = ShowWindow(hwnd, SW_MINIMIZE);
            },
        }
        unsafe {
            let _ = InvalidateRect(hwnd, None, false);
        }
    }

    // ==================== Direct2D Vector Drawing Helpers ====================

    unsafe fn fill_rrect(
        rt: &ID2D1HwndRenderTarget,
        brush: &ID2D1SolidColorBrush,
        rc: D2D_RECT_F,
        radius: f32,
        color: D2D1_COLOR_F,
    ) {
        brush.SetColor(&color);
        rt.FillRoundedRectangle(
            &D2D1_ROUNDED_RECT {
                rect: rc,
                radiusX: radius,
                radiusY: radius,
            },
            brush,
        );
    }

    unsafe fn stroke_rrect(
        rt: &ID2D1HwndRenderTarget,
        brush: &ID2D1SolidColorBrush,
        rc: D2D_RECT_F,
        radius: f32,
        color: D2D1_COLOR_F,
        width: f32,
    ) {
        brush.SetColor(&color);
        rt.DrawRoundedRectangle(
            &D2D1_ROUNDED_RECT {
                rect: rc,
                radiusX: radius,
                radiusY: radius,
            },
            brush,
            width,
            None,
        );
    }

    unsafe fn draw_text(
        rt: &ID2D1HwndRenderTarget,
        brush: &ID2D1SolidColorBrush,
        fmt: &IDWriteTextFormat,
        text: &str,
        rc: D2D_RECT_F,
        color: D2D1_COLOR_F,
        align: windows::Win32::Graphics::DirectWrite::DWRITE_TEXT_ALIGNMENT,
    ) {
        let _ = fmt.SetTextAlignment(align);
        brush.SetColor(&color);
        let wide: Vec<u16> = text.encode_utf16().collect();
        rt.DrawText(
            &wide,
            fmt,
            &rc,
            brush,
            windows::Win32::Graphics::Direct2D::D2D1_DRAW_TEXT_OPTIONS_CLIP,
            windows::Win32::Graphics::DirectWrite::DWRITE_MEASURING_MODE_NATURAL,
        );
    }

    unsafe fn draw_arc_path(
        factory: &ID2D1Factory,
        rt: &ID2D1HwndRenderTarget,
        brush: &ID2D1SolidColorBrush,
        stroke_style: Option<&ID2D1StrokeStyle>,
        cx: f32,
        cy: f32,
        r: f32,
        start_rad: f32,
        sweep_rad: f32,
        width: f32,
        color: D2D1_COLOR_F,
    ) {
        let Ok(geo) = factory.CreatePathGeometry() else {
            return;
        };
        let Ok(sink) = geo.Open() else { return };
        let steps = 28;
        let x0 = cx + r * start_rad.cos();
        let y0 = cy + r * start_rad.sin();
        sink.BeginFigure(d2d_pt(x0, y0), D2D1_FIGURE_BEGIN_HOLLOW);
        for i in 1..=steps {
            let a = start_rad + sweep_rad * (i as f32 / steps as f32);
            sink.AddLine(d2d_pt(cx + r * a.cos(), cy + r * a.sin()));
        }
        sink.EndFigure(D2D1_FIGURE_END_OPEN);
        let _ = sink.Close();
        brush.SetColor(&color);
        rt.DrawGeometry(&geo, brush, width, stroke_style);
    }

    unsafe fn draw_poly(
        factory: &ID2D1Factory,
        rt: &ID2D1HwndRenderTarget,
        brush: &ID2D1SolidColorBrush,
        stroke_style: Option<&ID2D1StrokeStyle>,
        pts: &[(f32, f32)],
        closed: bool,
        fill_color: Option<D2D1_COLOR_F>,
        stroke_color: Option<(D2D1_COLOR_F, f32)>,
    ) {
        if pts.len() < 2 {
            return;
        }
        let Ok(geo) = factory.CreatePathGeometry() else {
            return;
        };
        let Ok(sink) = geo.Open() else { return };
        sink.BeginFigure(
            d2d_pt(pts[0].0, pts[0].1),
            if fill_color.is_some() {
                D2D1_FIGURE_BEGIN_FILLED
            } else {
                D2D1_FIGURE_BEGIN_HOLLOW
            },
        );
        for &(x, y) in &pts[1..] {
            sink.AddLine(d2d_pt(x, y));
        }
        sink.EndFigure(if closed {
            D2D1_FIGURE_END_CLOSED
        } else {
            D2D1_FIGURE_END_OPEN
        });
        let _ = sink.Close();
        if let Some(fc) = fill_color {
            brush.SetColor(&fc);
            rt.FillGeometry(&geo, brush, None);
        }
        if let Some((sc, sw)) = stroke_color {
            brush.SetColor(&sc);
            rt.DrawGeometry(&geo, brush, sw, stroke_style);
        }
    }

    /// Handcrafted smooth, crisp, anti-aliased Direct2D vector icons matching UU Remote / iOS SF Symbols.
    unsafe fn draw_vector_icon(
        factory: &ID2D1Factory,
        rt: &ID2D1HwndRenderTarget,
        brush: &ID2D1SolidColorBrush,
        st: Option<&ID2D1StrokeStyle>,
        kind: IconKind,
        cx: f32,
        cy: f32,
        sz: f32,
        color: D2D1_COLOR_F,
    ) {
        let r = sz * 0.5;
        let sw = (sz * 0.105).max(1.25);
        brush.SetColor(&color);
        match kind {
            IconKind::Power => {
                draw_arc_path(
                    factory,
                    rt,
                    brush,
                    st,
                    cx,
                    cy + sz * 0.04,
                    r * 0.72,
                    -0.25 * PI,
                    1.50 * PI,
                    sw,
                    color,
                );
                brush.SetColor(&color);
                rt.DrawLine(
                    d2d_pt(cx, cy - r * 0.80),
                    d2d_pt(cx, cy - r * 0.06),
                    brush,
                    sw,
                    st,
                );
            }
            IconKind::Fullscreen => {
                let d = r * 0.74;
                let arm = r * 0.36;
                let corners = [
                    [(cx - d, cy - d + arm), (cx - d, cy - d), (cx - d + arm, cy - d)],
                    [(cx + d - arm, cy - d), (cx + d, cy - d), (cx + d, cy - d + arm)],
                    [(cx - d, cy + d - arm), (cx - d, cy + d), (cx - d + arm, cy + d)],
                    [(cx + d - arm, cy + d), (cx + d, cy + d), (cx + d, cy + d - arm)],
                ];
                for c in corners {
                    draw_poly(factory, rt, brush, st, &c, false, None, Some((color, sw)));
                }
            }
            IconKind::SpeakerOn | IconKind::SpeakerOff => {
                let cone = [
                    (cx - r * 0.72, cy - r * 0.28),
                    (cx - r * 0.34, cy - r * 0.28),
                    (cx + r * 0.06, cy - r * 0.66),
                    (cx + r * 0.06, cy + r * 0.66),
                    (cx - r * 0.34, cy + r * 0.28),
                    (cx - r * 0.72, cy + r * 0.28),
                ];
                draw_poly(factory, rt, brush, st, &cone, true, Some(color), None);
                if matches!(kind, IconKind::SpeakerOn) {
                    draw_arc_path(factory, rt, brush, st, cx + r * 0.14, cy, r * 0.36, -0.34 * PI, 0.68 * PI, sw, color);
                    draw_arc_path(factory, rt, brush, st, cx + r * 0.14, cy, r * 0.64, -0.36 * PI, 0.72 * PI, sw, color);
                } else {
                    brush.SetColor(&color);
                    rt.DrawLine(d2d_pt(cx + r * 0.26, cy - r * 0.26), d2d_pt(cx + r * 0.78, cy + r * 0.26), brush, sw, st);
                    rt.DrawLine(d2d_pt(cx + r * 0.78, cy - r * 0.26), d2d_pt(cx + r * 0.26, cy + r * 0.26), brush, sw, st);
                }
            }
            IconKind::Eye => {
                let top = [
                    (cx - r * 0.84, cy),
                    (cx - r * 0.42, cy - r * 0.46),
                    (cx, cy - r * 0.56),
                    (cx + r * 0.42, cy - r * 0.46),
                    (cx + r * 0.84, cy),
                    (cx + r * 0.42, cy + r * 0.46),
                    (cx, cy + r * 0.56),
                    (cx - r * 0.42, cy + r * 0.46),
                ];
                draw_poly(factory, rt, brush, st, &top, true, None, Some((color, sw)));
                brush.SetColor(&color);
                rt.FillEllipse(
                    &D2D1_ELLIPSE {
                        point: d2d_pt(cx, cy),
                        radiusX: r * 0.25,
                        radiusY: r * 0.25,
                    },
                    brush,
                );
            }
            IconKind::Displays => {
                let back = d2d_rect(cx - r * 0.25, cy - r * 0.66, cx + r * 0.82, cy + r * 0.22);
                stroke_rrect(rt, brush, back, r * 0.18, color, sw * 0.92);
                let front = d2d_rect(cx - r * 0.82, cy - r * 0.30, cx + r * 0.34, cy + r * 0.54);
                stroke_rrect(rt, brush, front, r * 0.18, color, sw);
                brush.SetColor(&color);
                rt.DrawLine(
                    d2d_pt(cx - r * 0.46, cy + r * 0.78),
                    d2d_pt(cx - r * 0.02, cy + r * 0.78),
                    brush,
                    sw,
                    st,
                );
            }
            IconKind::Shield => {
                let sh = [
                    (cx, cy - r * 0.82),
                    (cx + r * 0.70, cy - r * 0.52),
                    (cx + r * 0.62, cy + r * 0.18),
                    (cx, cy + r * 0.84),
                    (cx - r * 0.62, cy + r * 0.18),
                    (cx - r * 0.70, cy - r * 0.52),
                ];
                draw_poly(factory, rt, brush, st, &sh, true, None, Some((color, sw)));
                let ck = [
                    (cx - r * 0.28, cy + r * 0.02),
                    (cx - r * 0.05, cy + r * 0.24),
                    (cx + r * 0.32, cy - r * 0.18),
                ];
                draw_poly(factory, rt, brush, st, &ck, false, None, Some((color, sw * 0.95)));
            }
            IconKind::Folder => {
                let fld = [
                    (cx - r * 0.80, cy - r * 0.54),
                    (cx - r * 0.22, cy - r * 0.54),
                    (cx - r * 0.04, cy - r * 0.32),
                    (cx + r * 0.80, cy - r * 0.32),
                    (cx + r * 0.80, cy + r * 0.64),
                    (cx - r * 0.80, cy + r * 0.64),
                ];
                draw_poly(factory, rt, brush, st, &fld, true, None, Some((color, sw)));
            }
            IconKind::Minimize => {
                let frame = d2d_rect(cx - r * 0.72, cy - r * 0.66, cx + r * 0.72, cy + r * 0.66);
                stroke_rrect(rt, brush, frame, r * 0.26, color, sw * 0.9);
                brush.SetColor(&color);
                rt.DrawLine(
                    d2d_pt(cx - r * 0.34, cy + r * 0.18),
                    d2d_pt(cx + r * 0.34, cy + r * 0.18),
                    brush,
                    sw * 1.1,
                    st,
                );
            }
            IconKind::Refresh => {
                draw_arc_path(factory, rt, brush, st, cx, cy, r * 0.64, -0.35 * PI, 1.62 * PI, sw, color);
                let head = [
                    (cx + r * 0.28, cy - r * 0.78),
                    (cx + r * 0.64, cy - r * 0.42),
                    (cx + r * 0.18, cy - r * 0.34),
                ];
                draw_poly(factory, rt, brush, st, &head, false, None, Some((color, sw)));
            }
            IconKind::Sliders => {
                let ph = sz * 0.28;
                let top_rc = d2d_rect(cx - r * 0.76, cy - r * 0.62, cx + r * 0.76, cy - r * 0.62 + ph);
                let bot_rc = d2d_rect(cx - r * 0.76, cy + r * 0.62 - ph, cx + r * 0.76, cy + r * 0.62);
                stroke_rrect(rt, brush, top_rc, ph * 0.5, color, sw);
                stroke_rrect(rt, brush, bot_rc, ph * 0.5, color, sw);
                brush.SetColor(&color);
                rt.FillEllipse(
                    &D2D1_ELLIPSE {
                        point: d2d_pt(cx - r * 0.42, (top_rc.top + top_rc.bottom) * 0.5),
                        radiusX: ph * 0.26,
                        radiusY: ph * 0.26,
                    },
                    brush,
                );
                rt.FillEllipse(
                    &D2D1_ELLIPSE {
                        point: d2d_pt(cx + r * 0.42, (bot_rc.top + bot_rc.bottom) * 0.5),
                        radiusX: ph * 0.26,
                        radiusY: ph * 0.26,
                    },
                    brush,
                );
            }
            IconKind::Signal => {
                let bw = sz * 0.13;
                let gap = sz * 0.09;
                let start_x = cx - (bw * 4.0 + gap * 3.0) * 0.5;
                let base_y = cy + r * 0.66;
                for i in 0..4 {
                    let bh = sz * (0.24 + i as f32 * 0.16);
                    let x0 = start_x + i as f32 * (bw + gap);
                    fill_rrect(rt, brush, d2d_rect(x0, base_y - bh, x0 + bw, base_y), bw * 0.45, color);
                }
            }
            IconKind::Clipboard => {
                let body = d2d_rect(cx - r * 0.62, cy - r * 0.52, cx + r * 0.62, cy + r * 0.78);
                stroke_rrect(rt, brush, body, r * 0.20, color, sw);
                let clip = d2d_rect(cx - r * 0.30, cy - r * 0.74, cx + r * 0.30, cy - r * 0.36);
                fill_rrect(rt, brush, clip, r * 0.14, color);
            }
            IconKind::QualityHd => {
                let frame = d2d_rect(cx - r * 0.80, cy - r * 0.58, cx + r * 0.80, cy + r * 0.58);
                stroke_rrect(rt, brush, frame, r * 0.22, color, sw);
                brush.SetColor(&color);
                // Crisp inner H + D mini strokes
                rt.DrawLine(d2d_pt(cx - r * 0.44, cy - r * 0.26), d2d_pt(cx - r * 0.44, cy + r * 0.26), brush, sw, st);
                rt.DrawLine(d2d_pt(cx - r * 0.10, cy - r * 0.26), d2d_pt(cx - r * 0.10, cy + r * 0.26), brush, sw, st);
                rt.DrawLine(d2d_pt(cx - r * 0.44, cy), d2d_pt(cx - r * 0.10, cy), brush, sw * 0.9, st);
                let d_rc = d2d_rect(cx + r * 0.12, cy - r * 0.26, cx + r * 0.48, cy + r * 0.26);
                stroke_rrect(rt, brush, d_rc, r * 0.16, color, sw * 0.95);
            }
            IconKind::Grid => {
                let gap = sz * 0.11;
                let cell = (sz * 0.76 - gap) * 0.5;
                let x0 = cx - cell - gap * 0.5;
                let y0 = cy - cell - gap * 0.5;
                for row in 0..2 {
                    for col in 0..2 {
                        let rx = x0 + col as f32 * (cell + gap);
                        let ry = y0 + row as f32 * (cell + gap);
                        stroke_rrect(rt, brush, d2d_rect(rx, ry, rx + cell, ry + cell), cell * 0.28, color, sw);
                    }
                }
            }
            IconKind::Lock => {
                draw_arc_path(factory, rt, brush, st, cx, cy - r * 0.20, r * 0.38, PI, PI, sw, color);
                let body = d2d_rect(cx - r * 0.58, cy - r * 0.12, cx + r * 0.58, cy + r * 0.74);
                stroke_rrect(rt, brush, body, r * 0.20, color, sw);
                brush.SetColor(&color);
                rt.FillEllipse(
                    &D2D1_ELLIPSE {
                        point: d2d_pt(cx, cy + r * 0.30),
                        radiusX: r * 0.12,
                        radiusY: r * 0.12,
                    },
                    brush,
                );
            }
            IconKind::ChevronRight => {
                let pts = [
                    (cx - r * 0.24, cy - r * 0.52),
                    (cx + r * 0.28, cy),
                    (cx - r * 0.24, cy + r * 0.52),
                ];
                draw_poly(factory, rt, brush, st, &pts, false, None, Some((color, sw * 1.05)));
            }
            IconKind::ChevronLeft => {
                let pts = [
                    (cx + r * 0.24, cy - r * 0.52),
                    (cx - r * 0.28, cy),
                    (cx + r * 0.24, cy + r * 0.52),
                ];
                draw_poly(factory, rt, brush, st, &pts, false, None, Some((color, sw * 1.05)));
            }
            IconKind::Check => {
                let pts = [
                    (cx - r * 0.56, cy + r * 0.04),
                    (cx - r * 0.14, cy + r * 0.44),
                    (cx + r * 0.58, cy - r * 0.42),
                ];
                draw_poly(factory, rt, brush, st, &pts, false, None, Some((color, sw * 1.15)));
            }
        }
    }

    /// Smooth iOS / UU Remote pill toggle switch.
    unsafe fn draw_toggle_switch(
        rt: &ID2D1HwndRenderTarget,
        brush: &ID2D1SolidColorBrush,
        rc: D2D_RECT_F,
        on: bool,
    ) {
        let h = rc.bottom - rc.top;
        let bg = if on {
            rgba(0, 122, 255, 1.0)
        } else {
            rgba(74, 78, 92, 1.0)
        };
        fill_rrect(rt, brush, rc, h * 0.5, bg);
        let pad = h * 0.11;
        let kr = (h - pad * 2.0) * 0.5;
        let kx = if on { rc.right - pad - kr } else { rc.left + pad + kr };
        let ky = (rc.top + rc.bottom) * 0.5;
        brush.SetColor(&rgba(255, 255, 255, 0.98));
        rt.FillEllipse(
            &D2D1_ELLIPSE {
                point: d2d_pt(kx, ky),
                radiusX: kr,
                radiusY: kr,
            },
            brush,
        );
    }

    /// Unified Direct2D Virtual Cursor (same 13 Windows 11 dynamic shapes as Mobile, crisp native scale).
    unsafe fn draw_virtual_cursor(
        factory: &ID2D1Factory,
        rt: &ID2D1HwndRenderTarget,
        brush: &ID2D1SolidColorBrush,
        st: Option<&ID2D1StrokeStyle>,
        x: f32,
        y: f32,
        shape_id: u64,
        is_dragging: bool,
        elapsed_sec: f32,
        s: f32,
    ) {
        let spin = (elapsed_sec * 1.2 * 2.0 * PI) % (2.0 * PI);
        let white = rgba(255, 255, 255, 0.98);
        let dark = rgba(12, 14, 18, 0.92);
        let blue = rgba(24, 138, 255, 0.98);

        let draw_arrow = |ox: f32, oy: f32, scale: f32| {
            let k = s * scale;
            let pts = [
                (ox, oy),
                (ox, oy + 14.0 * k),
                (ox + 3.4 * k, oy + 10.8 * k),
                (ox + 5.7 * k, oy + 15.6 * k),
                (ox + 7.4 * k, oy + 14.8 * k),
                (ox + 5.1 * k, oy + 10.0 * k),
                (ox + 9.8 * k, oy + 10.0 * k),
            ];
            let outline = if is_dragging { blue } else { dark };
            draw_poly(factory, rt, brush, st, &pts, true, Some(white), Some((outline, 1.05 * s)));
        };

        match shape_id {
            1 => {
                // Slim Windows 11 I-Beam
                let h = 15.0 * s;
                let cap = 3.0 * s;
                let top = y - h * 0.5;
                let bot = y + h * 0.5;
                for (col, sw) in [(rgba(255, 255, 255, 0.88), 2.6 * s), (dark, 1.15 * s)] {
                    brush.SetColor(&col);
                    rt.DrawLine(d2d_pt(x - cap, top), d2d_pt(x + cap, top), brush, sw, st);
                    rt.DrawLine(d2d_pt(x, top), d2d_pt(x, bot), brush, sw, st);
                    rt.DrawLine(d2d_pt(x - cap, bot), d2d_pt(x + cap, bot), brush, sw, st);
                }
            }
            2 => {
                // Compact pointing hand
                let k = s;
                let pts = [
                    (x, y),
                    (x, y + 7.4 * k),
                    (x - 2.6 * k, y + 6.0 * k),
                    (x - 3.6 * k, y + 7.6 * k),
                    (x + 0.2 * k, y + 13.4 * k),
                    (x + 6.4 * k, y + 13.4 * k),
                    (x + 7.4 * k, y + 7.0 * k),
                    (x + 2.2 * k, y + 5.8 * k),
                    (x + 2.2 * k, y),
                ];
                draw_poly(factory, rt, brush, st, &pts, true, Some(white), Some((dark, 1.05 * s)));
            }
            3 => {
                // Smoothly animated Windows 11 Wait spinner
                let r = 6.2 * s;
                brush.SetColor(&rgba(255, 255, 255, 0.26));
                rt.DrawEllipse(&D2D1_ELLIPSE { point: d2d_pt(x, y), radiusX: r, radiusY: r }, brush, 1.9 * s, None);
                draw_arc_path(factory, rt, brush, st, x, y, r, spin - 0.5 * PI, 1.38 * PI, 2.0 * s, blue);
            }
            4 => {
                // Fine Crosshair
                let arm = 6.8 * s;
                for (col, sw) in [(rgba(255, 255, 255, 0.88), 2.3 * s), (dark, 1.05 * s)] {
                    brush.SetColor(&col);
                    rt.DrawLine(d2d_pt(x, y - arm), d2d_pt(x, y + arm), brush, sw, st);
                    rt.DrawLine(d2d_pt(x - arm, y), d2d_pt(x + arm, y), brush, sw, st);
                }
            }
            5 | 6 | 7 | 8 | 9 => {
                let arm = 6.8 * s;
                let tip = 2.4 * s;
                for (col, sw) in [(rgba(255, 255, 255, 0.88), 2.6 * s), (dark, 1.15 * s)] {
                    brush.SetColor(&col);
                    if shape_id == 5 || shape_id == 9 {
                        rt.DrawLine(d2d_pt(x, y - arm), d2d_pt(x, y + arm), brush, sw, st);
                        rt.DrawLine(d2d_pt(x - tip, y - arm + tip), d2d_pt(x, y - arm), brush, sw, st);
                        rt.DrawLine(d2d_pt(x + tip, y - arm + tip), d2d_pt(x, y - arm), brush, sw, st);
                        rt.DrawLine(d2d_pt(x - tip, y + arm - tip), d2d_pt(x, y + arm), brush, sw, st);
                        rt.DrawLine(d2d_pt(x + tip, y + arm - tip), d2d_pt(x, y + arm), brush, sw, st);
                    }
                    if shape_id == 6 || shape_id == 9 {
                        rt.DrawLine(d2d_pt(x - arm, y), d2d_pt(x + arm, y), brush, sw, st);
                        rt.DrawLine(d2d_pt(x - arm + tip, y - tip), d2d_pt(x - arm, y), brush, sw, st);
                        rt.DrawLine(d2d_pt(x - arm + tip, y + tip), d2d_pt(x - arm, y), brush, sw, st);
                        rt.DrawLine(d2d_pt(x + arm - tip, y - tip), d2d_pt(x + arm, y), brush, sw, st);
                        rt.DrawLine(d2d_pt(x + arm - tip, y + tip), d2d_pt(x + arm, y), brush, sw, st);
                    }
                    if shape_id == 7 {
                        let d = arm * 0.74;
                        rt.DrawLine(d2d_pt(x - d, y - d), d2d_pt(x + d, y + d), brush, sw, st);
                    }
                    if shape_id == 8 {
                        let d = arm * 0.74;
                        rt.DrawLine(d2d_pt(x + d, y - d), d2d_pt(x - d, y + d), brush, sw, st);
                    }
                }
            }
            10 => {
                let r = 6.0 * s;
                let red = rgba(235, 52, 42, 0.96);
                brush.SetColor(&white);
                rt.FillEllipse(&D2D1_ELLIPSE { point: d2d_pt(x, y), radiusX: r, radiusY: r }, brush);
                brush.SetColor(&red);
                rt.DrawEllipse(&D2D1_ELLIPSE { point: d2d_pt(x, y), radiusX: r, radiusY: r }, brush, 1.7 * s, None);
                let d = r * 0.66;
                rt.DrawLine(d2d_pt(x - d, y - d), d2d_pt(x + d, y + d), brush, 1.7 * s, st);
            }
            11 => {
                // AppStarting: compact arrow + animated mini blue spinner
                draw_arrow(x, y, 0.92);
                let r = 4.2 * s;
                let sx = x + 11.5 * s;
                let sy = y + 4.5 * s;
                brush.SetColor(&rgba(255, 255, 255, 0.25));
                rt.DrawEllipse(&D2D1_ELLIPSE { point: d2d_pt(sx, sy), radiusX: r, radiusY: r }, brush, 1.5 * s, None);
                draw_arc_path(factory, rt, brush, st, sx, sy, r, spin - 0.5 * PI, 1.35 * PI, 1.6 * s, blue);
            }
            12 => {
                // Middle-Click Auto-Scroll Compass (native Windows middle-button icon)
                let r = 8.4 * s;
                brush.SetColor(&rgba(255, 255, 255, 0.88));
                rt.FillEllipse(&D2D1_ELLIPSE { point: d2d_pt(x, y), radiusX: r, radiusY: r }, brush);
                brush.SetColor(&rgba(20, 22, 26, 0.72));
                rt.DrawEllipse(&D2D1_ELLIPSE { point: d2d_pt(x, y), radiusX: r, radiusY: r }, brush, 1.0 * s, None);
                rt.FillEllipse(&D2D1_ELLIPSE { point: d2d_pt(x, y), radiusX: 1.5 * s, radiusY: 1.5 * s }, brush);
                let d = r * 0.62;
                let a = 1.8 * s;
                draw_poly(factory, rt, brush, st, &[(x, y - d - a), (x - a, y - d + a * 0.4), (x + a, y - d + a * 0.4)], true, Some(dark), None);
                draw_poly(factory, rt, brush, st, &[(x, y + d + a), (x - a, y + d - a * 0.4), (x + a, y + d - a * 0.4)], true, Some(dark), None);
                draw_poly(factory, rt, brush, st, &[(x - d - a, y), (x - d + a * 0.4, y - a), (x - d + a * 0.4, y + a)], true, Some(dark), None);
                draw_poly(factory, rt, brush, st, &[(x + d + a, y), (x + d - a * 0.4, y - a), (x + d - a * 0.4, y + a)], true, Some(dark), None);
            }
            _ => draw_arrow(x, y, 1.0),
        }
    }

    // ==================== Main Direct2D Paint Pass ====================

    fn paint_window(hwnd: HWND, state: &SharedState) {
        unsafe {
            let mut ps = PAINTSTRUCT::default();
            let _ = BeginPaint(hwnd, &mut ps);

            let mut client = RECT::default();
            let _ = GetClientRect(hwnd, &mut client);
            let cw_u = (client.right - client.left).max(1) as u32;
            let ch_u = (client.bottom - client.top).max(1) as u32;
            let cw = cw_u as f32;
            let ch = ch_u as f32;
            let s = dpi_scale_for(hwnd);

            let Ok(mut d2d_guard) = state.d2d.lock() else {
                let _ = EndPaint(hwnd, &ps);
                return;
            };
            let Some(renderer) = d2d_guard.as_mut() else {
                let _ = EndPaint(hwnd, &ps);
                return;
            };
            if !renderer.ensure_target(hwnd, cw_u, ch_u) {
                let _ = EndPaint(hwnd, &ps);
                return;
            }
            renderer.ensure_fonts(s);

            // Upload latest decoded H.264 BGRA frame to GPU Direct2D bitmap if dirty
            let mut has_video = false;
            let mut fw = 0u32;
            let mut fh = 0u32;
            if let Ok(mut fb) = state.frame.lock() {
                fw = fb.width;
                fh = fb.height;
                has_video = fw > 0 && fh > 0 && !fb.bgra.is_empty();
                if has_video && fb.dirty {
                    renderer.upload_video_frame(fw, fh, &fb.bgra);
                    fb.dirty = false;
                }
            }

            let ui = state.ui_state.lock().map(|g| g.clone()).unwrap_or_default();
            let is_fs = state.fullscreen.load(Ordering::Relaxed);
            let elapsed_sec = state.started_at.elapsed().as_secs_f32();
            let shape_id_host = state.cursor_shape_id.lock().map(|g| *g).unwrap_or(0);
            let status_txt = state
                .connect_status
                .lock()
                .map(|g| g.clone())
                .unwrap_or_else(|_| "正在连接服务器...".into());

            let rt = renderer.rt.as_ref().unwrap().clone();
            let brush = renderer.brush.as_ref().unwrap().clone();
            let factory = renderer.factory.clone();
            let st_ref = renderer.round_stroke.as_ref();
            let Some(ref fonts) = renderer.fonts else {
                let _ = EndPaint(hwnd, &ps);
                return;
            };

            rt.BeginDraw();
            rt.Clear(Some(&rgba(0, 0, 0, 1.0)));

            let mut ov = state.interact.lock().unwrap();
            ov.hit_boxes.clear();
            ov.sidebar_rect = d2d_rect(0.0, 0.0, 0.0, 0.0);
            ov.rail_rect = d2d_rect(0.0, 0.0, 0.0, 0.0);
            ov.hud_rect = d2d_rect(0.0, 0.0, 0.0, 0.0);

            if !has_video {
                // ==================== Pure-Black Anti-Aliased Connecting Screen ====================
                let cx = cw * 0.5;
                let cy = ch * 0.45;
                let r = 17.0 * s;
                let angle = (elapsed_sec * 1.0 * 2.0 * PI) % (2.0 * PI);
                draw_arc_path(&factory, &rt, &brush, st_ref, cx, cy, r, angle, 0.76 * PI, 2.8 * s, rgba(255, 255, 255, 0.96));
                draw_arc_path(&factory, &rt, &brush, st_ref, cx, cy, r, angle + PI, 0.76 * PI, 2.8 * s, rgba(255, 255, 255, 0.96));

                let st_rc = d2d_rect(24.0 * s, cy + r + 14.0 * s, cw - 24.0 * s, cy + r + 40.0 * s);
                draw_text(&rt, &brush, &fonts.status, &status_txt, st_rc, rgba(255, 255, 255, 0.86), DWRITE_TEXT_ALIGNMENT_CENTER);

                let btn_w = 136.0 * s;
                let btn_h = 40.0 * s;
                let btn_l = (cw - btn_w) * 0.5;
                let btn_t = (ch - 88.0 * s).max(cy + r + 64.0 * s);
                let btn_rc = d2d_rect(btn_l, btn_t, btn_l + btn_w, btn_t + btn_h);
                let hovered = ov.hovered == UiHitId::ConnectingExit;
                fill_rrect(&rt, &brush, btn_rc, btn_h * 0.5, if hovered { rgba(74, 76, 84, 1.0) } else { rgba(54, 56, 62, 1.0) });
                draw_text(&rt, &brush, &fonts.body_bold, "退出远控", btn_rc, rgba(255, 255, 255, 0.96), DWRITE_TEXT_ALIGNMENT_CENTER);
                ov.hit_boxes.push(HitBox { rect: btn_rc, id: UiHitId::ConnectingExit });
            } else {
                // ==================== 1. GPU-Sharpened Remote Desktop Video ====================
                let vr = compute_video_rect(cw, ch, fw, fh, ov.scale_fill);
                if let Some(ref bmp) = renderer.video_bmp {
                    let exact_1to1 = ((vr.right - vr.left) - fw as f32).abs() < 1.5
                        && ((vr.bottom - vr.top) - fh as f32).abs() < 1.5;
                    if exact_1to1 {
                        // Pixel-exact 1:1 native presentation: zero bilinear blur on desktop typography!
                        rt.DrawBitmap(
                            bmp,
                            Some(&vr),
                            1.0,
                            D2D1_BITMAP_INTERPOLATION_MODE_NEAREST_NEIGHBOR,
                            None,
                        );
                    } else if let Ok(dc) = rt.cast::<ID2D1DeviceContext>() {
                        // High-Quality Bicubic GPU filter eliminates fuzzy text when scaling between resolutions!
                        dc.DrawBitmap(
                            bmp,
                            Some(&vr),
                            1.0,
                            D2D1_INTERPOLATION_MODE_HIGH_QUALITY_CUBIC,
                            None,
                            None,
                        );
                    } else {
                        rt.DrawBitmap(
                            bmp,
                            Some(&vr),
                            1.0,
                            D2D1_BITMAP_INTERPOLATION_MODE_LINEAR,
                            None,
                        );
                    }
                }

                // ==================== 2. Top-Left Click-to-Toggle Network Telemetry HUD ====================
                if ui.show_net_hud {
                    let m = 12.0 * s;
                    let hud_hov = ov.hovered == UiHitId::HudToggleCompact;
                    let border_col = if hud_hov { rgba(255, 255, 255, 0.24) } else { rgba(255, 255, 255, 0.11) };
                    let dot_col = if ui.rtt_ms < 60.0 { rgba(48, 209, 88, 1.0) } else { rgba(255, 159, 10, 1.0) };
                    if ov.hud_compact {
                        let hw = 144.0 * s;
                        let hh = 26.0 * s;
                        let hrc = d2d_rect(m, m, m + hw, m + hh);
                        fill_rrect(&rt, &brush, hrc, hh * 0.5, rgba(16, 18, 24, 0.76));
                        stroke_rrect(&rt, &brush, hrc, hh * 0.5, border_col, 0.85 * s);
                        brush.SetColor(&dot_col);
                        rt.FillEllipse(&D2D1_ELLIPSE { point: d2d_pt(hrc.left + 12.0 * s, hrc.top + hh * 0.5), radiusX: 3.2 * s, radiusY: 3.2 * s }, &brush);
                        let txt = format!("{:.0}ms · {:.0}fps", ui.rtt_ms, ui.fps);
                        draw_text(&rt, &brush, &fonts.mono, &txt, d2d_rect(hrc.left + 21.0 * s, hrc.top, hrc.right - 8.0 * s, hrc.bottom), rgba(242, 246, 255, 0.94), DWRITE_TEXT_ALIGNMENT_LEADING);
                        ov.hud_rect = hrc;
                        ov.hit_boxes.push(HitBox { rect: hrc, id: UiHitId::HudToggleCompact });
                    } else {
                        let pad_x = 10.0 * s;
                        let pad_y = 7.0 * s;
                        let lh = 15.5 * s;
                        let rate_str = if ui.mbps >= 1.0 {
                            format!("{:.1} Mbps", ui.mbps)
                        } else {
                            format!("{:.0} Kbps", (ui.mbps * 1000.0).max(0.0))
                        };
                        let route_str = if ui.route_label.is_empty() { "直连" } else { &ui.route_label };
                        let lines = [
                            format!("{} · {}", format_duration(ui.elapsed_secs), route_str),
                            format!("{:.0} fps · {}", ui.fps, rate_str),
                            format!("{:.0} ms · {:.0} ms 帧耗", ui.rtt_ms, ui.frame_delay_ms),
                            format!("{:.1}% 丢包 · FEC {}", ui.loss_pct, ui.fec_frames),
                            format!("{}×{} · H.264", ui.res_w.max(fw), ui.res_h.max(fh)),
                            format!("已用流量 {}", format_bytes_mb(ui.bytes_rx_total)),
                        ];
                        let hw = 188.0 * s;
                        let hh = pad_y * 2.0 + lh * lines.len() as f32;
                        let hrc = d2d_rect(m, m, m + hw, m + hh);
                        fill_rrect(&rt, &brush, hrc, 10.0 * s, rgba(16, 18, 24, 0.74));
                        stroke_rrect(&rt, &brush, hrc, 10.0 * s, border_col, 0.85 * s);
                        for (idx, line) in lines.iter().enumerate() {
                            let y0 = hrc.top + pad_y + idx as f32 * lh;
                            let tx_l = if idx == 0 {
                                brush.SetColor(&dot_col);
                                rt.FillEllipse(
                                    &D2D1_ELLIPSE {
                                        point: d2d_pt(hrc.left + pad_x + 3.0 * s, y0 + lh * 0.5),
                                        radiusX: 3.0 * s,
                                        radiusY: 3.0 * s,
                                    },
                                    &brush,
                                );
                                hrc.left + pad_x + 11.0 * s
                            } else {
                                hrc.left + pad_x
                            };
                            let col = if idx == 0 {
                                rgba(244, 247, 255, 0.96)
                            } else if idx == 5 {
                                rgba(182, 194, 214, 0.80)
                            } else {
                                rgba(214, 222, 236, 0.86)
                            };
                            draw_text(
                                &rt,
                                &brush,
                                &fonts.mono,
                                line,
                                d2d_rect(tx_l, y0, hrc.right - pad_x, y0 + lh),
                                col,
                                DWRITE_TEXT_ALIGNMENT_LEADING,
                            );
                        }
                        ov.hud_rect = hrc;
                        ov.hit_boxes.push(HitBox { rect: hrc, id: UiHitId::HudToggleCompact });
                    }
                }

                // ==================== 2b. Compact Top-Center Control Request Capsule ("C 想控制此设备") ====================
                let active_nudge: Option<(String, f32)> = state.nudge_pill.lock().ok().and_then(|mut slot| {
                    if let Some((ref msg, exp)) = *slot {
                        let now = Instant::now();
                        if now < exp {
                            let rem = exp.saturating_duration_since(now).as_secs_f32();
                            let alpha = if rem < 0.6 { (rem / 0.6).clamp(0.0, 1.0) } else { 1.0 };
                            return Some((msg.clone(), alpha));
                        }
                        *slot = None;
                    }
                    None
                });
                if let Some((nudge_txt, alpha)) = active_nudge {
                    let est_w = (nudge_txt.chars().count() as f32 * 11.5 + 42.0) * s;
                    let nw = est_w.clamp(164.0 * s, (cw - 80.0 * s).max(164.0 * s));
                    let nh = 28.0 * s;
                    let nx = (cw - nw) * 0.5;
                    let ny = 12.0 * s;
                    let nrc = d2d_rect(nx, ny, nx + nw, ny + nh);
                    fill_rrect(&rt, &brush, nrc, nh * 0.5, rgba(20, 22, 30, 0.90 * alpha));
                    stroke_rrect(&rt, &brush, nrc, nh * 0.5, rgba(255, 179, 64, 0.55 * alpha), 1.0 * s);
                    brush.SetColor(&rgba(255, 159, 10, alpha));
                    rt.FillEllipse(
                        &D2D1_ELLIPSE {
                            point: d2d_pt(nrc.left + 14.0 * s, nrc.top + nh * 0.5),
                            radiusX: 3.5 * s,
                            radiusY: 3.5 * s,
                        },
                        &brush,
                    );
                    draw_text(
                        &rt,
                        &brush,
                        &fonts.body_bold,
                        &nudge_txt,
                        d2d_rect(nrc.left + 24.0 * s, nrc.top, nrc.right - 12.0 * s, nrc.bottom),
                        rgba(248, 250, 255, 0.96 * alpha),
                        DWRITE_TEXT_ALIGNMENT_LEADING,
                    );
                }

                // ==================== 3. Watch-Only Mode Top-Right Minimal Pills ====================
                if ui.view_only && !ov.sidebar_open {
                    let pill_h = 32.0 * s;
                    let top = 12.0 * s;
                    let exit_w = 72.0 * s;
                    let fs_w = 96.0 * s;
                    let gap = 8.0 * s;
                    let exit_rc = d2d_rect(cw - 14.0 * s - exit_w, top, cw - 14.0 * s, top + pill_h);
                    let fs_rc = d2d_rect(exit_rc.left - gap - fs_w, top, exit_rc.left - gap, top + pill_h);

                    fill_rrect(&rt, &brush, fs_rc, pill_h * 0.5, if ov.hovered == UiHitId::WatchFullscreen { rgba(44, 48, 58, 0.94) } else { rgba(26, 28, 34, 0.84) });
                    stroke_rrect(&rt, &brush, fs_rc, pill_h * 0.5, rgba(255, 255, 255, 0.14), 0.9 * s);
                    draw_vector_icon(&factory, &rt, &brush, st_ref, IconKind::Fullscreen, fs_rc.left + 16.0 * s, fs_rc.top + pill_h * 0.5, 13.0 * s, rgba(255, 255, 255, 0.92));
                    draw_text(&rt, &brush, &fonts.body_bold, if is_fs { "退出全屏" } else { "画面全屏" }, d2d_rect(fs_rc.left + 26.0 * s, fs_rc.top, fs_rc.right - 8.0 * s, fs_rc.bottom), rgba(255, 255, 255, 0.94), DWRITE_TEXT_ALIGNMENT_CENTER);
                    ov.hit_boxes.push(HitBox { rect: fs_rc, id: UiHitId::WatchFullscreen });

                    fill_rrect(&rt, &brush, exit_rc, pill_h * 0.5, if ov.hovered == UiHitId::WatchExit { rgba(226, 56, 56, 0.96) } else { rgba(204, 44, 44, 0.88) });
                    draw_text(&rt, &brush, &fonts.body_bold, "退出", exit_rc, rgba(255, 255, 255, 0.98), DWRITE_TEXT_ALIGNMENT_CENTER);
                    ov.hit_boxes.push(HitBox { rect: exit_rc, id: UiHitId::WatchExit });
                }

                // ==================== 4. Three-State Floating Right Sidebar (Slim Rail / Docked Drawer / Hidden Orb) ====================
                let margin = 12.0 * s;
                let show_slim_rail = !ui.view_only && !ov.rail_hidden;
                let rail_hovered = ov.hovered;
                let sidebar_open_now = ov.sidebar_open;

                if show_slim_rail {
                    // State 1 & 2: Sleek 48dp Floating Right Slim Rail (操作 / 全屏 / 桌面 / 窗口 + 隐藏)
                    let rail_w = 48.0 * s;
                    let rail_pad = 5.0 * s;
                    let item_h = 44.0 * s;
                    let item_gap = 2.0 * s;
                    let div_space = 9.0 * s;
                    let hide_h = 34.0 * s;
                    let rail_h = rail_pad * 2.0 + item_h * 4.0 + item_gap * 3.0 + div_space + hide_h;
                    let rail_r = cw - margin;
                    let rail_l = rail_r - rail_w;
                    let rail_t = ((ch - rail_h) * 0.5).max(margin);
                    let rail_rc = d2d_rect(rail_l, rail_t, rail_r, rail_t + rail_h);
                    ov.rail_rect = rail_rc;

                    fill_rrect(&rt, &brush, d2d_rect(rail_rc.left - 1.5 * s, rail_rc.top + 2.5 * s, rail_rc.right + 1.5 * s, rail_rc.bottom + 4.0 * s), 15.0 * s, rgba(0, 0, 0, 0.30));
                    fill_rrect(&rt, &brush, rail_rc, 14.0 * s, rgba(20, 22, 28, 0.88));
                    stroke_rrect(&rt, &brush, rail_rc, 14.0 * s, rgba(255, 255, 255, 0.13), 0.9 * s);

                    let rail_items = [
                        (UiHitId::RailToggleDrawer, IconKind::Sliders, "操作", sidebar_open_now),
                        (UiHitId::ToggleFullscreen, IconKind::Fullscreen, if is_fs { "还原" } else { "全屏" }, is_fs),
                        (UiHitId::ShowDesktop, IconKind::Displays, "桌面", false),
                        (UiHitId::ShowAllWindows, IconKind::Grid, "窗口", false),
                    ];
                    let mut ry = rail_rc.top + rail_pad;
                    for (id, ic, lbl, active) in rail_items {
                        let irc = d2d_rect(rail_rc.left + 4.0 * s, ry, rail_rc.right - 4.0 * s, ry + item_h);
                        let hov = rail_hovered == id;
                        if active {
                            fill_rrect(&rt, &brush, irc, 10.0 * s, if hov { rgba(0, 122, 255, 0.34) } else { rgba(0, 122, 255, 0.24) });
                            stroke_rrect(&rt, &brush, irc, 10.0 * s, rgba(0, 122, 255, 0.60), 0.9 * s);
                        } else if hov {
                            fill_rrect(&rt, &brush, irc, 10.0 * s, rgba(255, 255, 255, 0.10));
                        }
                        let col = if active { rgba(96, 172, 255, 1.0) } else { rgba(242, 245, 252, 0.94) };
                        draw_vector_icon(&factory, &rt, &brush, st_ref, ic, (irc.left + irc.right) * 0.5, irc.top + 15.5 * s, 15.5 * s, col);
                        draw_text(&rt, &brush, &fonts.tile, lbl, d2d_rect(irc.left, irc.top + 26.5 * s, irc.right, irc.bottom - 2.0 * s), col, DWRITE_TEXT_ALIGNMENT_CENTER);
                        ov.hit_boxes.push(HitBox { rect: irc, id });
                        ry += item_h + item_gap;
                    }

                    // Hairline divider
                    let div_y = ry - item_gap + div_space * 0.5;
                    brush.SetColor(&rgba(255, 255, 255, 0.11));
                    rt.DrawLine(d2d_pt(rail_rc.left + 10.0 * s, div_y), d2d_pt(rail_rc.right - 10.0 * s, div_y), &brush, 0.8 * s, None);

                    // Bottom compact Hide button -> collapses into draggable circular orb
                    let hide_top = ry - item_gap + div_space;
                    let hide_rc = d2d_rect(rail_rc.left + 4.0 * s, hide_top, rail_rc.right - 4.0 * s, hide_top + hide_h);
                    let hide_hov = rail_hovered == UiHitId::RailHide;
                    if hide_hov {
                        fill_rrect(&rt, &brush, hide_rc, 9.0 * s, rgba(255, 255, 255, 0.10));
                    }
                    let hide_col = if hide_hov { rgba(240, 244, 252, 0.96) } else { rgba(164, 172, 188, 0.90) };
                    draw_vector_icon(&factory, &rt, &brush, st_ref, IconKind::ChevronRight, (hide_rc.left + hide_rc.right) * 0.5, hide_rc.top + 11.0 * s, 10.5 * s, hide_col);
                    draw_text(&rt, &brush, &fonts.tile, "隐藏", d2d_rect(hide_rc.left, hide_rc.top + 18.0 * s, hide_rc.right, hide_rc.bottom - 1.0 * s), hide_col, DWRITE_TEXT_ALIGNMENT_CENTER);
                    ov.hit_boxes.push(HitBox { rect: hide_rc, id: UiHitId::RailHide });
                } else if !sidebar_open_now {
                    // State 3 (Hidden OR Watch-Only Mode): Draggable 40dp Circular Floating Orb
                    let orb_d = 40.0 * s;
                    let orb_r = orb_d * 0.5;
                    let cx = cw - 14.0 * s - orb_r;
                    let cy = (ch * ov.fab_y_ratio).clamp(58.0 * s, (ch - 58.0 * s).max(58.0 * s));
                    let orb_rc = d2d_rect(cx - orb_r, cy - orb_r, cx + orb_r, cy + orb_r);
                    let hov = ov.hovered == UiHitId::FabToggle || ov.fab_dragging;
                    brush.SetColor(&if hov { rgba(38, 42, 52, 0.94) } else { rgba(24, 26, 32, 0.82) });
                    rt.FillEllipse(&D2D1_ELLIPSE { point: d2d_pt(cx, cy), radiusX: orb_r, radiusY: orb_r }, &brush);
                    brush.SetColor(&if ov.fab_dragging { rgba(0, 122, 255, 0.9) } else if hov { rgba(255, 255, 255, 0.30) } else { rgba(255, 255, 255, 0.16) });
                    rt.DrawEllipse(&D2D1_ELLIPSE { point: d2d_pt(cx, cy), radiusX: orb_r, radiusY: orb_r }, &brush, if ov.fab_dragging { 1.6 * s } else { 1.0 * s }, None);
                    draw_vector_icon(&factory, &rt, &brush, st_ref, IconKind::Sliders, cx, cy, 17.0 * s, rgba(255, 255, 255, 0.94));
                    ov.hit_boxes.push(HitBox { rect: orb_rc, id: UiHitId::FabToggle });
                }

                if sidebar_open_now {
                    // Adaptive Floating Right UU Remote / Mobile Drawer (docks cleanly beside Slim Rail when visible!)
                    let sb_right = if show_slim_rail { ov.rail_rect.left - 8.0 * s } else { cw - margin };
                    let sb_w = (304.0 * s).min(((sb_right - margin).min(cw * 0.44)).max(244.0 * s));
                    let max_h = (ch - margin * 2.0).max(260.0 * s);
                    let desired_h = match ov.page {
                        DrawerPage::Main => if ui.view_only { 430.0 * s } else { 576.0 * s },
                        DrawerPage::Quality => 388.0 * s,
                        DrawerPage::Screen => 300.0 * s,
                        DrawerPage::Security => 260.0 * s,
                        DrawerPage::SystemActions => 348.0 * s,
                        DrawerPage::Network => 398.0 * s,
                    };
                    let sb_h = desired_h.min(max_h);
                    let sb_t = ((ch - sb_h) * 0.5).max(margin);
                    let sb_rc = d2d_rect(sb_right - sb_w, sb_t, sb_right, sb_t + sb_h);
                    ov.sidebar_rect = sb_rc;

                    // Outer shadow glow + sleek dark glass drawer body
                    fill_rrect(&rt, &brush, d2d_rect(sb_rc.left - 2.0 * s, sb_rc.top + 3.0 * s, sb_rc.right + 2.0 * s, sb_rc.bottom + 5.0 * s), 16.0 * s, rgba(0, 0, 0, 0.34));
                    fill_rrect(&rt, &brush, sb_rc, 14.0 * s, rgba(24, 26, 32, 0.95));
                    stroke_rrect(&rt, &brush, sb_rc, 14.0 * s, rgba(255, 255, 255, 0.11), 1.0 * s);

                    let pad = 12.0 * s;
                    let in_l = sb_rc.left + pad;
                    let in_r = sb_rc.right - pad;
                    let in_w = in_r - in_l;
                    let mut y = sb_rc.top + pad;
                    let bottom_limit = sb_rc.bottom - pad;
                    let card_bg = rgba(36, 38, 46, 0.96);
                    let card_hov = rgba(46, 49, 60, 0.98);
                    let div_col = rgba(255, 255, 255, 0.08);
                    let txt_pri = rgba(244, 246, 250, 0.96);
                    let txt_sec = rgba(154, 162, 178, 0.92);
                    let accent = rgba(0, 122, 255, 1.0);
                    let active_bg = rgba(0, 122, 255, 0.22);

                    let hovered_now = ov.hovered;
                    let cur_page = ov.page;
                    let scale_fill_now = ov.scale_fill;
                    let mut push_hit = |rect: D2D_RECT_F, id: UiHitId| {
                        ov.hit_boxes.push(HitBox { rect, id });
                    };

                    // Collapse button on top-right of drawer header
                    let hdr_h = 28.0 * s;
                    let col_sz = 26.0 * s;
                    let col_rc = d2d_rect(in_r - col_sz, y, in_r, y + col_sz);
                    fill_rrect(&rt, &brush, col_rc, col_sz * 0.5, if hovered_now == UiHitId::DrawerCollapse { card_hov } else { card_bg });
                    draw_vector_icon(&factory, &rt, &brush, st_ref, IconKind::ChevronRight, (col_rc.left + col_rc.right) * 0.5, (col_rc.top + col_rc.bottom) * 0.5, 12.0 * s, txt_pri);
                    push_hit(col_rc, UiHitId::DrawerCollapse);

                    if cur_page == DrawerPage::Main {
                        // Top Traffic & Connection Header (UU Remote / Mobile 1:1!)
                        let dot_col = if ui.rtt_ms < 80.0 { rgba(48, 209, 88, 1.0) } else { rgba(255, 159, 10, 1.0) };
                        brush.SetColor(&dot_col);
                        rt.FillEllipse(&D2D1_ELLIPSE { point: d2d_pt(in_l + 4.0 * s, y + hdr_h * 0.48), radiusX: 3.2 * s, radiusY: 3.2 * s }, &brush);
                        draw_text(&rt, &brush, &fonts.sub, "本次已用流量", d2d_rect(in_l + 12.0 * s, y, in_l + 108.0 * s, y + hdr_h), txt_sec, DWRITE_TEXT_ALIGNMENT_LEADING);
                        let mb_txt = format_bytes_mb(ui.bytes_rx_total);
                        draw_text(&rt, &brush, &fonts.sub, &mb_txt, d2d_rect(in_l + 106.0 * s, y, col_rc.left - 8.0 * s, y + hdr_h), txt_pri, DWRITE_TEXT_ALIGNMENT_TRAILING);
                        y += hdr_h + 8.0 * s;

                        // Quick Action Icon Tiles Grid (Exact UU Remote / Mobile Tile Design!)
                        let tile_gap = 7.0 * s;
                        let tile_w = (in_w - tile_gap * 3.0) / 4.0;
                        let tile_h = 54.0 * s;

                        let draw_tile = |col_i: usize, row_y: f32, id: UiHitId, icon: IconKind, label: &str, active: bool, danger: bool, push_hit: &mut dyn FnMut(D2D_RECT_F, UiHitId)| {
                            let x0 = in_l + col_i as f32 * (tile_w + tile_gap);
                            let rc = d2d_rect(x0, row_y, x0 + tile_w, row_y + tile_h);
                            let hov = hovered_now == id;
                            let bg = if danger && hov {
                                rgba(215, 50, 50, 0.88)
                            } else if active {
                                if hov { rgba(24, 138, 255, 0.34) } else { active_bg }
                            } else if hov {
                                card_hov
                            } else {
                                card_bg
                            };
                            fill_rrect(&rt, &brush, rc, 10.0 * s, bg);
                            if active {
                                stroke_rrect(&rt, &brush, rc, 10.0 * s, rgba(0, 122, 255, 0.65), 1.0 * s);
                            }
                            let ic_col = if danger && hov {
                                rgba(255, 255, 255, 1.0)
                            } else if danger {
                                rgba(255, 86, 82, 0.96)
                            } else if active {
                                rgba(64, 156, 255, 1.0)
                            } else {
                                txt_pri
                            };
                            draw_vector_icon(&factory, &rt, &brush, st_ref, icon, (rc.left + rc.right) * 0.5, rc.top + 19.0 * s, 17.0 * s, ic_col);
                            draw_text(&rt, &brush, &fonts.tile, label, d2d_rect(rc.left + 2.0 * s, rc.top + 33.0 * s, rc.right - 2.0 * s, rc.bottom - 3.0 * s), if active { rgba(96, 172, 255, 1.0) } else { txt_pri }, DWRITE_TEXT_ALIGNMENT_CENTER);
                            push_hit(rc, id);
                        };

                        // Row 1 (always available, incl. Watch-Only): 退出远控 | 画面全屏 | 声音 | 仅观看
                        draw_tile(0, y, UiHitId::ExitSession, IconKind::Power, "退出远控", false, true, &mut push_hit);
                        draw_tile(1, y, UiHitId::ToggleFullscreen, IconKind::Fullscreen, if is_fs { "退出全屏" } else { "画面全屏" }, is_fs, false, &mut push_hit);
                        draw_tile(2, y, UiHitId::ToggleMute, if ui.muted { IconKind::SpeakerOff } else { IconKind::SpeakerOn }, "声音", !ui.muted, false, &mut push_hit);
                        draw_tile(3, y, UiHitId::ToggleViewMode, IconKind::Eye, "仅观看", ui.view_only, false, &mut push_hit);
                        y += tile_h + tile_gap;

                        // Row 2 (hidden in Watch-Only mode): 切换屏幕 | 隐私防窥 | 文件目录 | 最小化
                        if !ui.view_only && y + tile_h <= bottom_limit {
                            let disp_lbl = if ui.display_count > 1 { format!("切屏{}/{}", ui.active_display + 1, ui.display_count) } else { "切换屏幕".into() };
                            draw_tile(0, y, UiHitId::NextScreen, IconKind::Displays, &disp_lbl, false, false, &mut push_hit);
                            draw_tile(1, y, UiHitId::TogglePrivacy, IconKind::Shield, "隐私防窥", ui.privacy_active, false, &mut push_hit);
                            draw_tile(2, y, UiHitId::OpenFiles, IconKind::Folder, "文件目录", false, false, &mut push_hit);
                            draw_tile(3, y, UiHitId::MinimizeWindow, IconKind::Minimize, "最小化", false, false, &mut push_hit);
                            y += tile_h + 12.0 * s;
                        } else {
                            y += 6.0 * s;
                        }

                        // Section 1: 偏好与控制 (Grouped Switch Card — UU Remote / Mobile style)
                        let row_h = 40.0 * s;
                        if !ui.view_only {
                            if y + 18.0 * s + row_h * 3.0 <= bottom_limit {
                                draw_text(&rt, &brush, &fonts.section, "控制与同步", d2d_rect(in_l + 2.0 * s, y, in_r, y + 16.0 * s), txt_sec, DWRITE_TEXT_ALIGNMENT_LEADING);
                                y += 20.0 * s;
                                let card_rc = d2d_rect(in_l, y, in_r, y + row_h * 3.0);
                                fill_rrect(&rt, &brush, card_rc, 11.0 * s, card_bg);

                                let switches = [
                                    (UiHitId::ToggleNetHud, IconKind::Signal, "网络状态浮窗", ui.show_net_hud),
                                    (UiHitId::ToggleClipboard, IconKind::Clipboard, "双向剪贴板同步", ui.clipboard_enabled),
                                    (UiHitId::TogglePrivacy, IconKind::Shield, "被控端隐私黑屏", ui.privacy_active),
                                ];
                                for (i, (id, ic, title, val)) in switches.iter().enumerate() {
                                    let ry = y + i as f32 * row_h;
                                    let rrc = d2d_rect(in_l, ry, in_r, ry + row_h);
                                    if hovered_now == *id {
                                        fill_rrect(&rt, &brush, rrc, 9.0 * s, card_hov);
                                    }
                                    draw_vector_icon(&factory, &rt, &brush, st_ref, *ic, in_l + 18.0 * s, ry + row_h * 0.5, 15.0 * s, txt_sec);
                                    draw_text(&rt, &brush, &fonts.body, title, d2d_rect(in_l + 36.0 * s, ry, in_r - 54.0 * s, ry + row_h), txt_pri, DWRITE_TEXT_ALIGNMENT_LEADING);
                                    let sw_w = 36.0 * s;
                                    let sw_h = 20.0 * s;
                                    draw_toggle_switch(&rt, &brush, d2d_rect(in_r - 12.0 * s - sw_w, ry + (row_h - sw_h) * 0.5, in_r - 12.0 * s, ry + (row_h + sw_h) * 0.5), *val);
                                    if i < switches.len() - 1 {
                                        brush.SetColor(&div_col);
                                        rt.DrawLine(d2d_pt(in_l + 36.0 * s, ry + row_h), d2d_pt(in_r - 10.0 * s, ry + row_h), &brush, 0.8 * s, None);
                                    }
                                    push_hit(rrc, *id);
                                }
                                y += row_h * 3.0 + 12.0 * s;
                            }
                        } else if y + 48.0 * s <= bottom_limit {
                            let info_rc = d2d_rect(in_l, y, in_r, y + 46.0 * s);
                            fill_rrect(&rt, &brush, info_rc, 10.0 * s, rgba(0, 122, 255, 0.12));
                            draw_text(&rt, &brush, &fonts.sub, "当前为仅观看模式，已禁用操控输入；点击上方「仅观看」可恢复操控。", d2d_rect(info_rc.left + 10.0 * s, info_rc.top + 4.0 * s, info_rc.right - 10.0 * s, info_rc.bottom - 4.0 * s), rgba(168, 206, 255, 0.94), DWRITE_TEXT_ALIGNMENT_LEADING);
                            y += 56.0 * s;
                        }

                        // Section 2: Grouped Navigation Rows (Exact UU Remote / Mobile push-stack!)
                        let q_name = match ui.quality_idx {
                            1 => "流畅",
                            2 => "高清",
                            3 => "原画",
                            _ => "自动",
                        };
                        let q_val = format!("{} · {} FPS", q_name, ui.target_fps);
                        let scr_val = format!("{} · {}", if ui.display_count > 1 { format!("屏{}/{}", ui.active_display + 1, ui.display_count) } else { "主屏".into() }, if scale_fill_now { "铺满" } else { "适应" });
                        let net_val = format!("{} · {:.0}ms", if ui.route_label.is_empty() { "直连" } else { &ui.route_label }, ui.rtt_ms);
                        let sec_val = if ui.privacy_active { "隐私屏已开" } else { "正常" };

                        let mut nav_rows: Vec<(UiHitId, IconKind, &str, String)> = vec![
                            (UiHitId::NavQuality, IconKind::QualityHd, "画质", q_val),
                            (UiHitId::NavScreen, IconKind::Displays, "屏幕", scr_val),
                            (UiHitId::NavNetwork, IconKind::Signal, "网络状态", net_val),
                        ];
                        if !ui.view_only {
                            nav_rows.push((UiHitId::NavSecurity, IconKind::Shield, "安全与隐私", sec_val.to_string()));
                            nav_rows.push((UiHitId::NavSystemActions, IconKind::Grid, "系统快捷操作", "Win+D 等".to_string()));
                        }

                        let max_rows = ((bottom_limit - y) / row_h).floor().max(0.0) as usize;
                        let show_cnt = nav_rows.len().min(max_rows);
                        if show_cnt > 0 {
                            let card_rc = d2d_rect(in_l, y, in_r, y + row_h * show_cnt as f32);
                            fill_rrect(&rt, &brush, card_rc, 11.0 * s, card_bg);
                            for (i, (id, ic, title, val)) in nav_rows.iter().take(show_cnt).enumerate() {
                                let ry = y + i as f32 * row_h;
                                let rrc = d2d_rect(in_l, ry, in_r, ry + row_h);
                                if hovered_now == *id {
                                    fill_rrect(&rt, &brush, rrc, 9.0 * s, card_hov);
                                }
                                draw_vector_icon(&factory, &rt, &brush, st_ref, *ic, in_l + 18.0 * s, ry + row_h * 0.5, 15.0 * s, txt_sec);
                                draw_text(&rt, &brush, &fonts.body, title, d2d_rect(in_l + 36.0 * s, ry, in_l + 140.0 * s, ry + row_h), txt_pri, DWRITE_TEXT_ALIGNMENT_LEADING);
                                draw_text(&rt, &brush, &fonts.sub, val, d2d_rect(in_l + 130.0 * s, ry, in_r - 24.0 * s, ry + row_h), txt_sec, DWRITE_TEXT_ALIGNMENT_TRAILING);
                                draw_vector_icon(&factory, &rt, &brush, st_ref, IconKind::ChevronRight, in_r - 13.0 * s, ry + row_h * 0.5, 11.0 * s, txt_sec);
                                if i < show_cnt - 1 {
                                    brush.SetColor(&div_col);
                                    rt.DrawLine(d2d_pt(in_l + 36.0 * s, ry + row_h), d2d_pt(in_r - 10.0 * s, ry + row_h), &brush, 0.8 * s, None);
                                }
                                push_hit(rrc, *id);
                            }
                        }
                    } else {
                        // ==================== Sub-Page Header (< 返回 + Title) ====================
                        let back_rc = d2d_rect(in_l, y, in_l + 60.0 * s, y + hdr_h);
                        draw_vector_icon(&factory, &rt, &brush, st_ref, IconKind::ChevronLeft, in_l + 8.0 * s, y + hdr_h * 0.5, 12.0 * s, accent);
                        draw_text(&rt, &brush, &fonts.body, "返回", d2d_rect(in_l + 16.0 * s, y, back_rc.right, y + hdr_h), accent, DWRITE_TEXT_ALIGNMENT_LEADING);
                        push_hit(back_rc, UiHitId::DrawerBack);

                        let page_title = match cur_page {
                            DrawerPage::Quality => "画质与帧率",
                            DrawerPage::Screen => "屏幕与画面",
                            DrawerPage::Security => "安全与隐私",
                            DrawerPage::SystemActions => "系统快捷操作",
                            DrawerPage::Network => "网络与性能",
                            DrawerPage::Main => "",
                        };
                        draw_text(&rt, &brush, &fonts.title, page_title, d2d_rect(in_l + 60.0 * s, y, col_rc.left - 8.0 * s, y + hdr_h), txt_pri, DWRITE_TEXT_ALIGNMENT_CENTER);
                        y += hdr_h + 12.0 * s;

                        let row_h = 40.0 * s;
                        match cur_page {
                            DrawerPage::Quality => {
                                draw_text(&rt, &brush, &fonts.section, "画质预设", d2d_rect(in_l + 2.0 * s, y, in_r, y + 16.0 * s), txt_sec, DWRITE_TEXT_ALIGNMENT_LEADING);
                                y += 20.0 * s;
                                let q_opts = [
                                    (UiHitId::QualityAuto, "自动画质 (智能高码率)", 0u8),
                                    (UiHitId::QualitySmooth, "流畅优先 (低带宽低延迟)", 1u8),
                                    (UiHitId::QualityHd, "高清画质 (2K 高清锐利)", 2u8),
                                    (UiHitId::QualityOriginal, "原画无损 (原生 2K/4K)", 3u8),
                                ];
                                fill_rrect(&rt, &brush, d2d_rect(in_l, y, in_r, y + row_h * 4.0), 11.0 * s, card_bg);
                                for (i, (id, lbl, idx)) in q_opts.iter().enumerate() {
                                    let ry = y + i as f32 * row_h;
                                    let rrc = d2d_rect(in_l, ry, in_r, ry + row_h);
                                    if hovered_now == *id {
                                        fill_rrect(&rt, &brush, rrc, 9.0 * s, card_hov);
                                    }
                                    let sel = ui.quality_idx == *idx;
                                    draw_text(&rt, &brush, if sel { &fonts.body_bold } else { &fonts.body }, lbl, d2d_rect(in_l + 14.0 * s, ry, in_r - 34.0 * s, ry + row_h), if sel { rgba(82, 166, 255, 1.0) } else { txt_pri }, DWRITE_TEXT_ALIGNMENT_LEADING);
                                    if sel {
                                        draw_vector_icon(&factory, &rt, &brush, st_ref, IconKind::Check, in_r - 18.0 * s, ry + row_h * 0.5, 13.0 * s, accent);
                                    }
                                    if i < 3 {
                                        brush.SetColor(&div_col);
                                        rt.DrawLine(d2d_pt(in_l + 14.0 * s, ry + row_h), d2d_pt(in_r - 10.0 * s, ry + row_h), &brush, 0.8 * s, None);
                                    }
                                    push_hit(rrc, *id);
                                }
                                y += row_h * 4.0 + 14.0 * s;

                                draw_text(&rt, &brush, &fonts.section, "帧率上限", d2d_rect(in_l + 2.0 * s, y, in_r, y + 16.0 * s), txt_sec, DWRITE_TEXT_ALIGNMENT_LEADING);
                                y += 20.0 * s;
                                let seg_h = 34.0 * s;
                                fill_rrect(&rt, &brush, d2d_rect(in_l, y, in_r, y + seg_h), 10.0 * s, card_bg);
                                let fps_opts = [
                                    (UiHitId::Fps30, "30", 30u32),
                                    (UiHitId::Fps60, "60", 60u32),
                                    (UiHitId::Fps120, "120", 120u32),
                                    (UiHitId::Fps144, "144", 144u32),
                                ];
                                let fw = (in_w - 6.0 * s) / 4.0;
                                for (i, (id, lbl, val)) in fps_opts.iter().enumerate() {
                                    let x0 = in_l + 3.0 * s + i as f32 * fw;
                                    let frc = d2d_rect(x0, y + 3.0 * s, x0 + fw, y + seg_h - 3.0 * s);
                                    let sel = ui.target_fps == *val;
                                    if sel {
                                        fill_rrect(&rt, &brush, frc, 8.0 * s, accent);
                                    } else if hovered_now == *id {
                                        fill_rrect(&rt, &brush, frc, 8.0 * s, card_hov);
                                    }
                                    draw_text(&rt, &brush, if sel { &fonts.body_bold } else { &fonts.body }, lbl, frc, if sel { rgba(255, 255, 255, 1.0) } else { txt_pri }, DWRITE_TEXT_ALIGNMENT_CENTER);
                                    push_hit(frc, *id);
                                }
                                y += seg_h + 14.0 * s;

                                let idr_rc = d2d_rect(in_l, y, in_r, y + 36.0 * s);
                                fill_rrect(&rt, &brush, idr_rc, 10.0 * s, if hovered_now == UiHitId::RequestIdr { card_hov } else { card_bg });
                                draw_vector_icon(&factory, &rt, &brush, st_ref, IconKind::Refresh, in_l + 18.0 * s, y + 18.0 * s, 14.0 * s, accent);
                                draw_text(&rt, &brush, &fonts.body, "立即刷新高清关键帧 (IDR)", d2d_rect(in_l + 36.0 * s, y, in_r - 12.0 * s, y + 36.0 * s), txt_pri, DWRITE_TEXT_ALIGNMENT_LEADING);
                                push_hit(idr_rc, UiHitId::RequestIdr);
                            }
                            DrawerPage::Screen => {
                                fill_rrect(&rt, &brush, d2d_rect(in_l, y, in_r, y + row_h * 2.0), 11.0 * s, card_bg);
                                // Row 1: Fullscreen switch
                                let fs_r = d2d_rect(in_l, y, in_r, y + row_h);
                                if hovered_now == UiHitId::ToggleFullscreen { fill_rrect(&rt, &brush, fs_r, 9.0 * s, card_hov); }
                                draw_vector_icon(&factory, &rt, &brush, st_ref, IconKind::Fullscreen, in_l + 18.0 * s, y + row_h * 0.5, 15.0 * s, txt_sec);
                                draw_text(&rt, &brush, &fonts.body, "画面全屏 (F11)", d2d_rect(in_l + 36.0 * s, y, in_r - 56.0 * s, y + row_h), txt_pri, DWRITE_TEXT_ALIGNMENT_LEADING);
                                draw_toggle_switch(&rt, &brush, d2d_rect(in_r - 48.0 * s, y + 10.0 * s, in_r - 12.0 * s, y + 30.0 * s), is_fs);
                                push_hit(fs_r, UiHitId::ToggleFullscreen);
                                brush.SetColor(&div_col);
                                rt.DrawLine(d2d_pt(in_l + 36.0 * s, y + row_h), d2d_pt(in_r - 10.0 * s, y + row_h), &brush, 0.8 * s, None);

                                // Row 2: Scale Fit/Fill switch
                                let sc_r = d2d_rect(in_l, y + row_h, in_r, y + row_h * 2.0);
                                if hovered_now == UiHitId::ToggleScaleFill { fill_rrect(&rt, &brush, sc_r, 9.0 * s, card_hov); }
                                draw_vector_icon(&factory, &rt, &brush, st_ref, IconKind::Displays, in_l + 18.0 * s, y + row_h * 1.5, 15.0 * s, txt_sec);
                                draw_text(&rt, &brush, &fonts.body, "拉伸铺满窗口", d2d_rect(in_l + 36.0 * s, y + row_h, in_r - 56.0 * s, y + row_h * 2.0), txt_pri, DWRITE_TEXT_ALIGNMENT_LEADING);
                                draw_toggle_switch(&rt, &brush, d2d_rect(in_r - 48.0 * s, y + row_h + 10.0 * s, in_r - 12.0 * s, y + row_h + 30.0 * s), scale_fill_now);
                                push_hit(sc_r, UiHitId::ToggleScaleFill);
                                y += row_h * 2.0 + 14.0 * s;

                                draw_text(&rt, &brush, &fonts.section, &format!("远端显示器 ({}/{})", ui.active_display + 1, ui.display_count.max(1)), d2d_rect(in_l + 2.0 * s, y, in_r, y + 16.0 * s), txt_sec, DWRITE_TEXT_ALIGNMENT_LEADING);
                                y += 20.0 * s;
                                let bw = (in_w - 8.0 * s) * 0.5;
                                let prev_rc = d2d_rect(in_l, y, in_l + bw, y + 36.0 * s);
                                let next_rc = d2d_rect(in_l + bw + 8.0 * s, y, in_r, y + 36.0 * s);
                                fill_rrect(&rt, &brush, prev_rc, 10.0 * s, if hovered_now == UiHitId::PrevScreen { card_hov } else { card_bg });
                                fill_rrect(&rt, &brush, next_rc, 10.0 * s, if hovered_now == UiHitId::NextScreen { card_hov } else { card_bg });
                                draw_text(&rt, &brush, &fonts.body, "上一显示器", prev_rc, txt_pri, DWRITE_TEXT_ALIGNMENT_CENTER);
                                draw_text(&rt, &brush, &fonts.body, "下一显示器", next_rc, txt_pri, DWRITE_TEXT_ALIGNMENT_CENTER);
                                push_hit(prev_rc, UiHitId::PrevScreen);
                                push_hit(next_rc, UiHitId::NextScreen);
                            }
                            DrawerPage::Security => {
                                fill_rrect(&rt, &brush, d2d_rect(in_l, y, in_r, y + row_h * 2.0), 11.0 * s, card_bg);
                                let rows = [
                                    (UiHitId::ToggleViewMode, IconKind::Eye, "仅观看模式 (禁止输入)", ui.view_only),
                                    (UiHitId::TogglePrivacy, IconKind::Shield, "被控端隐私黑屏", ui.privacy_active),
                                ];
                                for (i, (id, ic, lbl, val)) in rows.iter().enumerate() {
                                    let ry = y + i as f32 * row_h;
                                    let rrc = d2d_rect(in_l, ry, in_r, ry + row_h);
                                    if hovered_now == *id { fill_rrect(&rt, &brush, rrc, 9.0 * s, card_hov); }
                                    draw_vector_icon(&factory, &rt, &brush, st_ref, *ic, in_l + 18.0 * s, ry + row_h * 0.5, 15.0 * s, txt_sec);
                                    draw_text(&rt, &brush, &fonts.body, lbl, d2d_rect(in_l + 36.0 * s, ry, in_r - 56.0 * s, ry + row_h), txt_pri, DWRITE_TEXT_ALIGNMENT_LEADING);
                                    draw_toggle_switch(&rt, &brush, d2d_rect(in_r - 48.0 * s, ry + 10.0 * s, in_r - 12.0 * s, ry + 30.0 * s), *val);
                                    if i == 0 {
                                        brush.SetColor(&div_col);
                                        rt.DrawLine(d2d_pt(in_l + 36.0 * s, ry + row_h), d2d_pt(in_r - 10.0 * s, ry + row_h), &brush, 0.8 * s, None);
                                    }
                                    push_hit(rrc, *id);
                                }
                                y += row_h * 2.0 + 14.0 * s;
                                let lock_rc = d2d_rect(in_l, y, in_r, y + 38.0 * s);
                                fill_rrect(&rt, &brush, lock_rc, 10.0 * s, if hovered_now == UiHitId::LockWorkstation { card_hov } else { card_bg });
                                draw_vector_icon(&factory, &rt, &brush, st_ref, IconKind::Lock, in_l + 18.0 * s, y + 19.0 * s, 15.0 * s, rgba(255, 159, 10, 1.0));
                                draw_text(&rt, &brush, &fonts.body, "立即锁定远端电脑 (Win+L)", d2d_rect(in_l + 36.0 * s, y, in_r - 12.0 * s, y + 38.0 * s), txt_pri, DWRITE_TEXT_ALIGNMENT_LEADING);
                                push_hit(lock_rc, UiHitId::LockWorkstation);
                            }
                            DrawerPage::SystemActions => {
                                let acts = [
                                    (UiHitId::ShowAllWindows, IconKind::Grid, "展开所有窗口", "Win+Tab"),
                                    (UiHitId::ShowDesktop, IconKind::Displays, "显示桌面", "Win+D"),
                                    (UiHitId::SwitchWindow, IconKind::Displays, "切换应用窗口", "Alt+Tab"),
                                    (UiHitId::TaskManager, IconKind::Sliders, "打开任务管理器", "Ctrl+Shift+Esc"),
                                    (UiHitId::SendCad, IconKind::Shield, "发送安全组合键", "Ctrl+Alt+Del"),
                                    (UiHitId::LockWorkstation, IconKind::Lock, "锁定远端电脑", "Win+L"),
                                ];
                                fill_rrect(&rt, &brush, d2d_rect(in_l, y, in_r, y + row_h * acts.len() as f32), 11.0 * s, card_bg);
                                for (i, (id, ic, lbl, key_hint)) in acts.iter().enumerate() {
                                    let ry = y + i as f32 * row_h;
                                    let rrc = d2d_rect(in_l, ry, in_r, ry + row_h);
                                    if hovered_now == *id { fill_rrect(&rt, &brush, rrc, 9.0 * s, card_hov); }
                                    draw_vector_icon(&factory, &rt, &brush, st_ref, *ic, in_l + 18.0 * s, ry + row_h * 0.5, 15.0 * s, txt_sec);
                                    draw_text(&rt, &brush, &fonts.body, lbl, d2d_rect(in_l + 36.0 * s, ry, in_r - 96.0 * s, ry + row_h), txt_pri, DWRITE_TEXT_ALIGNMENT_LEADING);
                                    draw_text(&rt, &brush, &fonts.sub, key_hint, d2d_rect(in_r - 102.0 * s, ry, in_r - 12.0 * s, ry + row_h), txt_sec, DWRITE_TEXT_ALIGNMENT_TRAILING);
                                    if i < acts.len() - 1 {
                                        brush.SetColor(&div_col);
                                        rt.DrawLine(d2d_pt(in_l + 36.0 * s, ry + row_h), d2d_pt(in_r - 10.0 * s, ry + row_h), &brush, 0.8 * s, None);
                                    }
                                    push_hit(rrc, *id);
                                }
                            }
                            DrawerPage::Network => {
                                let kvs = [
                                    ("连接线路", if ui.route_label.is_empty() { "直连".into() } else { ui.route_label.clone() }),
                                    ("网络延迟", format!("{:.1} ms", ui.rtt_ms)),
                                    ("端到端帧耗", format!("{:.1} ms", ui.frame_delay_ms)),
                                    ("丢包率", format!("{:.1}%", ui.loss_pct)),
                                    ("当前帧率", format!("{:.0} FPS", ui.fps)),
                                    ("实时码率", format!("{:.2} Mbps", ui.mbps)),
                                    ("画面分辨率", format!("{} × {}", ui.res_w.max(fw), ui.res_h.max(fh))),
                                    ("连接时长", format_duration(ui.elapsed_secs)),
                                    ("已用流量", format_bytes_mb(ui.bytes_rx_total)),
                                    ("FEC 恢复", format!("{} 帧", ui.fec_frames)),
                                ];
                                let kh = 27.5 * s;
                                fill_rrect(&rt, &brush, d2d_rect(in_l, y, in_r, y + kh * kvs.len() as f32), 11.0 * s, card_bg);
                                for (i, (k, v)) in kvs.iter().enumerate() {
                                    let ry = y + i as f32 * kh;
                                    draw_text(&rt, &brush, &fonts.sub, k, d2d_rect(in_l + 14.0 * s, ry, in_l + 110.0 * s, ry + kh), txt_sec, DWRITE_TEXT_ALIGNMENT_LEADING);
                                    draw_text(&rt, &brush, &fonts.body_bold, v, d2d_rect(in_l + 108.0 * s, ry, in_r - 14.0 * s, ry + kh), txt_pri, DWRITE_TEXT_ALIGNMENT_TRAILING);
                                    if i < kvs.len() - 1 {
                                        brush.SetColor(&div_col);
                                        rt.DrawLine(d2d_pt(in_l + 14.0 * s, ry + kh), d2d_pt(in_r - 14.0 * s, ry + kh), &brush, 0.7 * s, None);
                                    }
                                }
                                y += kh * kvs.len() as f32 + 12.0 * s;
                                let hud_r = d2d_rect(in_l, y, in_r, y + row_h);
                                fill_rrect(&rt, &brush, hud_r, 11.0 * s, if hovered_now == UiHitId::ToggleNetHud { card_hov } else { card_bg });
                                draw_text(&rt, &brush, &fonts.body, "左上角网络状态浮窗", d2d_rect(in_l + 14.0 * s, y, in_r - 56.0 * s, y + row_h), txt_pri, DWRITE_TEXT_ALIGNMENT_LEADING);
                                draw_toggle_switch(&rt, &brush, d2d_rect(in_r - 48.0 * s, y + 10.0 * s, in_r - 12.0 * s, y + 30.0 * s), ui.show_net_hud);
                                push_hit(hud_r, UiHitId::ToggleNetHud);
                            }
                            DrawerPage::Main => {}
                        }
                    }
                }

                // ==================== 5. Unified Direct2D Virtual Mouse Cursor ====================
                // Active by default on Desktop (matching Mobile)! Hidden in Watch-Only mode or over sidebar/HUD.
                if !ui.view_only
                    && ov.mouse_in_client
                    && !is_over_overlay(&ov, ov.mouse_x, ov.mouse_y)
                    && state.cursor_visible.load(Ordering::Relaxed)
                {
                    let eff_shape = if ov.middle_down { 12 } else { shape_id_host };
                    draw_virtual_cursor(
                        &factory,
                        &rt,
                        &brush,
                        st_ref,
                        ov.mouse_x,
                        ov.mouse_y,
                        eff_shape,
                        ov.left_down,
                        elapsed_sec,
                        s,
                    );
                }
            }

            drop(ov);

            if rt.EndDraw(None, None).is_err() {
                renderer.invalidate_device();
            }
            let _ = EndPaint(hwnd, &ps);
        }
    }

    unsafe extern "system" fn wnd_proc(
        hwnd: HWND,
        msg: u32,
        wparam: WPARAM,
        lparam: LPARAM,
    ) -> LRESULT {
        match msg {
            WM_NCCREATE => {
                let cs = &*(lparam.0 as *const CREATESTRUCTW);
                SetWindowLongPtrW(hwnd, GWLP_USERDATA, cs.lpCreateParams as isize);
                return LRESULT(1);
            }
            WM_NCCALCSIZE => {
                return LRESULT(0);
            }
            WM_ERASEBKGND => {
                return LRESULT(1);
            }
            WM_SIZE => {
                if let Some(state) = get_state(hwnd) {
                    let w = (lparam.0 & 0xFFFF) as u32;
                    let h = ((lparam.0 >> 16) & 0xFFFF) as u32;
                    if let Ok(mut g) = state.d2d.lock() {
                        if let Some(r) = g.as_mut() {
                            r.resize(w, h);
                        }
                    }
                    let _ = InvalidateRect(hwnd, None, false);
                }
                return LRESULT(0);
            }
            WM_NCHITTEST => {
                if let Some(state) = get_state(hwnd) {
                    if !state.fullscreen.load(Ordering::Relaxed) {
                        let mut rc = RECT::default();
                        let _ = GetWindowRect(hwnd, &mut rc);
                        let x = (lparam.0 & 0xFFFF) as i16 as i32;
                        let y = ((lparam.0 >> 16) & 0xFFFF) as i16 as i32;
                        let b = (6.0 * dpi_scale_for(hwnd)) as i32;
                        let on_l = x < rc.left + b;
                        let on_r = x >= rc.right - b;
                        let on_t = y < rc.top + b;
                        let on_b = y >= rc.bottom - b;
                        if on_t && on_l { return LRESULT(HTTOPLEFT as isize); }
                        if on_t && on_r { return LRESULT(HTTOPRIGHT as isize); }
                        if on_b && on_l { return LRESULT(HTBOTTOMLEFT as isize); }
                        if on_b && on_r { return LRESULT(HTBOTTOMRIGHT as isize); }
                        if on_l { return LRESULT(HTLEFT as isize); }
                        if on_r { return LRESULT(HTRIGHT as isize); }
                        if on_t { return LRESULT(HTTOP as isize); }
                        if on_b { return LRESULT(HTBOTTOM as isize); }
                        // Top center caption drag strip when not hovering any UI pill
                        let mut pt = POINT { x, y };
                        let _ = windows::Win32::Graphics::Gdi::ScreenToClient(hwnd, &mut pt);
                        let strip_h = (16.0 * dpi_scale_for(hwnd)) as i32;
                        if pt.y < strip_h {
                            let over_ui = state
                                .interact
                                .lock()
                                .map(|ov| is_over_overlay(&ov, pt.x as f32, pt.y as f32))
                                .unwrap_or(false);
                            if !over_ui {
                                return LRESULT(HTCAPTION as isize);
                            }
                        }
                    }
                }
                return LRESULT(HTCLIENT as isize);
            }
            WM_SETCURSOR => {
                if (lparam.0 & 0xFFFF) == HTCLIENT as isize {
                    if let Some(state) = get_state(hwnd) {
                        let view_only = state.ui_state.lock().map(|u| u.view_only).unwrap_or(false);
                        let has_frame = state.has_frame.load(Ordering::Relaxed);
                        let (in_client, over_ui, hovered) = state
                            .interact
                            .lock()
                            .map(|ov| (ov.mouse_in_client, is_over_overlay(&ov, ov.mouse_x, ov.mouse_y), ov.hovered))
                            .unwrap_or((false, false, UiHitId::None));
                        if has_frame && !view_only && in_client && !over_ui {
                            // Hide native local Win32 cursor — render crisp unified Direct2D Virtual Cursor instead!
                            SetCursor(None);
                            return LRESULT(1);
                        } else if hovered != UiHitId::None {
                            if let Ok(hand) = LoadCursorW(None, IDC_HAND) {
                                SetCursor(hand);
                                return LRESULT(1);
                            }
                        } else if let Ok(arrow) = LoadCursorW(None, IDC_ARROW) {
                            SetCursor(arrow);
                            return LRESULT(1);
                        }
                    }
                }
                return DefWindowProcW(hwnd, msg, wparam, lparam);
            }
            WM_TIMER => {
                if wparam.0 == TIMER_ANIM {
                    if let Some(state) = get_state(hwnd) {
                        let has_frame = state.has_frame.load(Ordering::Relaxed);
                        let shape_id = state.cursor_shape_id.lock().map(|g| *g).unwrap_or(0);
                        // Tick smooth animation during connecting OR while animated Wait(3)/AppStarting(11) cursor is shown
                        if !has_frame || shape_id == 3 || shape_id == 11 {
                            let _ = InvalidateRect(hwnd, None, false);
                        }
                    }
                }
                return LRESULT(0);
            }
            WM_APP_FRAME | WM_APP_UI_SYNC | WM_APP_CURSOR => {
                let _ = InvalidateRect(hwnd, None, false);
                return LRESULT(0);
            }
            WM_APP_TITLE => {
                if let Some(state) = get_state(hwnd) {
                    if let Ok(t) = state.title.lock() {
                        let wide: Vec<u16> = t.encode_utf16().chain(std::iter::once(0)).collect();
                        let _ = SetWindowTextW(hwnd, PCWSTR(wide.as_ptr()));
                    }
                }
                return LRESULT(0);
            }
            WM_PAINT => {
                if let Some(state) = get_state(hwnd) {
                    paint_window(hwnd, state);
                }
                return LRESULT(0);
            }
            WM_MOUSELEAVE_MSG => {
                if let Some(state) = get_state(hwnd) {
                    if let Ok(mut ov) = state.interact.lock() {
                        ov.mouse_in_client = false;
                        ov.mouse_tracking = false;
                        ov.hovered = UiHitId::None;
                    }
                    let _ = InvalidateRect(hwnd, None, false);
                }
                return LRESULT(0);
            }
            WM_MOUSEMOVE => {
                if let Some(state) = get_state(hwnd) {
                    let x = (lparam.0 & 0xFFFF) as i16 as f32;
                    let y = ((lparam.0 >> 16) & 0xFFFF) as i16 as f32;
                    let mut rc = RECT::default();
                    let _ = GetClientRect(hwnd, &mut rc);
                    let ch = (rc.bottom - rc.top).max(1) as f32;

                    let mut handled_by_ui = false;
                    let mut need_repaint = false;
                    if let Ok(mut ov) = state.interact.lock() {
                        if !ov.mouse_tracking {
                            let mut tme = TRACKMOUSEEVENT {
                                cbSize: std::mem::size_of::<TRACKMOUSEEVENT>() as u32,
                                dwFlags: TME_LEAVE,
                                hwndTrack: hwnd,
                                dwHoverTime: 0,
                            };
                            let _ = TrackMouseEvent(&mut tme);
                            ov.mouse_tracking = true;
                        }
                        ov.mouse_x = x;
                        ov.mouse_y = y;
                        ov.mouse_in_client = true;

                        if ov.fab_dragging {
                            let dy = y - ov.fab_press_pt.1;
                            if dy.abs() > 4.0 || (x - ov.fab_press_pt.0).abs() > 4.0 {
                                ov.fab_drag_moved = true;
                            }
                            ov.fab_y_ratio = (ov.fab_press_y_ratio + dy / ch).clamp(0.10, 0.90);
                            handled_by_ui = true;
                            need_repaint = true;
                        } else {
                            let hit = hit_test_ui(&ov, x, y);
                            if hit != ov.hovered {
                                ov.hovered = hit;
                                need_repaint = true;
                            }
                            if hit != UiHitId::None
                                || (ov.sidebar_open && pt_in_d2d(ov.sidebar_rect, x, y))
                                || (!ov.rail_hidden && pt_in_d2d(ov.rail_rect, x, y))
                            {
                                handled_by_ui = true;
                            }
                        }
                    }

                    // Coalesced 0-RTT mouse transport + <=125Hz cursor repaint cap!
                    // Eliminates 1000Hz gaming-mouse UI thread starvation & QUIC control-stream HOL blocking.
                    let view_only = state.ui_state.lock().map(|u| u.view_only).unwrap_or(false);
                    if !handled_by_ui && !view_only && state.has_frame.load(Ordering::Relaxed) {
                        SetCursor(None);
                        if let Ok(mut ov) = state.interact.lock() {
                            if ov.last_cursor_paint.elapsed() >= Duration::from_millis(8) {
                                ov.last_cursor_paint = Instant::now();
                                need_repaint = true;
                            }
                        }
                        if let Some((nx, ny)) = client_to_norm(hwnd, state, lparam) {
                            state.fast_mouse.set(nx, ny);
                        }
                    } else if handled_by_ui {
                        let hov = state.interact.lock().map(|ov| ov.hovered).unwrap_or(UiHitId::None);
                        let cur_id = if hov != UiHitId::None { IDC_HAND } else { IDC_ARROW };
                        if let Ok(cur) = LoadCursorW(None, cur_id) {
                            SetCursor(cur);
                        }
                    }
                    if need_repaint {
                        let _ = InvalidateRect(hwnd, None, false);
                    }
                }
                return LRESULT(0);
            }
            WM_LBUTTONDOWN | WM_LBUTTONDBLCLK => {
                if let Some(state) = get_state(hwnd) {
                    let x = (lparam.0 & 0xFFFF) as i16 as f32;
                    let y = ((lparam.0 >> 16) & 0xFFFF) as i16 as f32;
                    let mut hit = UiHitId::None;
                    let mut click_outside_sidebar = false;
                    let mut swallowed_by_overlay = false;
                    if let Ok(mut ov) = state.interact.lock() {
                        hit = hit_test_ui(&ov, x, y);
                        if hit == UiHitId::FabToggle {
                            ov.fab_dragging = true;
                            ov.fab_drag_moved = false;
                            ov.fab_press_pt = (x, y);
                            ov.fab_press_y_ratio = ov.fab_y_ratio;
                            let _ = SetCapture(hwnd);
                            return LRESULT(0);
                        }
                        if ov.sidebar_open
                            && !pt_in_d2d(ov.sidebar_rect, x, y)
                            && !(!ov.rail_hidden && pt_in_d2d(ov.rail_rect, x, y))
                            && hit == UiHitId::None
                        {
                            ov.sidebar_open = false;
                            ov.page = DrawerPage::Main;
                            click_outside_sidebar = true;
                        } else if hit == UiHitId::None {
                            if is_over_overlay(&ov, x, y) {
                                swallowed_by_overlay = true;
                            } else {
                                ov.left_down = true;
                            }
                        }
                    }
                    if hit != UiHitId::None {
                        dispatch_ui_click(hwnd, state, hit);
                        return LRESULT(0);
                    }
                    if click_outside_sidebar {
                        let _ = InvalidateRect(hwnd, None, false);
                        return LRESULT(0);
                    }
                    if swallowed_by_overlay {
                        return LRESULT(0);
                    }
                    let view_only = state.ui_state.lock().map(|u| u.view_only).unwrap_or(false);
                    if !view_only && state.has_frame.load(Ordering::Relaxed) {
                        if let Some((nx, ny)) = client_to_norm(hwnd, state, lparam) {
                            let _ = state.fast_mouse.take();
                            let _ = state.input_tx.try_send(InputEvent {
                                event: Some(InputKind::MouseAbs(MouseMoveAbs { x: nx, y: ny })),
                            });
                        }
                        let _ = state.input_tx.try_send(InputEvent {
                            event: Some(InputKind::MouseButton(MouseButton { button: 1, pressed: true })),
                        });
                        let _ = InvalidateRect(hwnd, None, false);
                    }
                }
                return LRESULT(0);
            }
            WM_LBUTTONUP => {
                if let Some(state) = get_state(hwnd) {
                    let mut was_fab = false;
                    let mut was_moved = false;
                    let mut was_remote_left_down = false;
                    let mut over_ui = false;
                    if let Ok(mut ov) = state.interact.lock() {
                        was_remote_left_down = ov.left_down;
                        ov.left_down = false;
                        if ov.fab_dragging {
                            was_fab = true;
                            was_moved = ov.fab_drag_moved;
                            ov.fab_dragging = false;
                            ov.fab_drag_moved = false;
                        }
                        let x = (lparam.0 & 0xFFFF) as i16 as f32;
                        let y = ((lparam.0 >> 16) & 0xFFFF) as i16 as f32;
                        over_ui = is_over_overlay(&ov, x, y);
                    }
                    if was_fab {
                        let _ = ReleaseCapture();
                        if !was_moved {
                            dispatch_ui_click(hwnd, state, UiHitId::FabToggle);
                        } else {
                            let _ = InvalidateRect(hwnd, None, false);
                        }
                        return LRESULT(0);
                    }
                    let view_only = state.ui_state.lock().map(|u| u.view_only).unwrap_or(false);
                    if (was_remote_left_down || !over_ui) && !view_only && state.has_frame.load(Ordering::Relaxed) {
                        let _ = state.input_tx.try_send(InputEvent {
                            event: Some(InputKind::MouseButton(MouseButton { button: 1, pressed: false })),
                        });
                        let _ = InvalidateRect(hwnd, None, false);
                    }
                }
                return LRESULT(0);
            }
            WM_RBUTTONDOWN | WM_RBUTTONDBLCLK | WM_RBUTTONUP | WM_MBUTTONDOWN | WM_MBUTTONUP => {
                if let Some(state) = get_state(hwnd) {
                    let x = (lparam.0 & 0xFFFF) as i16 as f32;
                    let y = ((lparam.0 >> 16) & 0xFFFF) as i16 as f32;
                    let (button, pressed) = match msg {
                        WM_RBUTTONDOWN | WM_RBUTTONDBLCLK => (2, true),
                        WM_RBUTTONUP => (2, false),
                        WM_MBUTTONDOWN => (3, true),
                        _ => (3, false),
                    };
                    let mut over_ui = false;
                    if let Ok(mut ov) = state.interact.lock() {
                        if button == 3 {
                            ov.middle_down = pressed;
                        }
                        over_ui = is_over_overlay(&ov, x, y);
                    }
                    let view_only = state.ui_state.lock().map(|u| u.view_only).unwrap_or(false);
                    // Always deliver button-up releases so dragging over HUD/rail never sticks a remote button
                    if (!pressed || !over_ui) && !view_only && state.has_frame.load(Ordering::Relaxed) {
                        if !over_ui {
                            if let Some((nx, ny)) = client_to_norm(hwnd, state, lparam) {
                                let _ = state.fast_mouse.take();
                                let _ = state.input_tx.try_send(InputEvent {
                                    event: Some(InputKind::MouseAbs(MouseMoveAbs { x: nx, y: ny })),
                                });
                            }
                        }
                        let _ = state.input_tx.try_send(InputEvent {
                            event: Some(InputKind::MouseButton(MouseButton { button, pressed })),
                        });
                        let _ = InvalidateRect(hwnd, None, false);
                    }
                }
                return LRESULT(0);
            }
            WM_MOUSEWHEEL => {
                if let Some(state) = get_state(hwnd) {
                    let over_ui = state
                        .interact
                        .lock()
                        .map(|ov| is_over_overlay(&ov, ov.mouse_x, ov.mouse_y))
                        .unwrap_or(false);
                    let view_only = state.ui_state.lock().map(|u| u.view_only).unwrap_or(false);
                    if !over_ui && !view_only && state.has_frame.load(Ordering::Relaxed) {
                        let delta = ((wparam.0 >> 16) & 0xFFFF) as i16 as i32;
                        let _ = state.input_tx.try_send(InputEvent {
                            event: Some(InputKind::MouseWheel(MouseWheel { dx: 0, dy: delta })),
                        });
                    }
                }
                return LRESULT(0);
            }
            WM_KEYDOWN | WM_SYSKEYDOWN | WM_KEYUP | WM_SYSKEYUP => {
                if let Some(state) = get_state(hwnd) {
                    let pressed = matches!(msg, WM_KEYDOWN | WM_SYSKEYDOWN);
                    let raw_vk = wparam.0 as u32;
                    let scan = ((lparam.0 >> 16) & 0xFF) as u32;
                    let ctrl = (GetAsyncKeyState(0x11) as u16 & 0x8000) != 0;
                    let alt = (GetAsyncKeyState(0x12) as u16 & 0x8000) != 0;
                    let shift = (GetAsyncKeyState(0x10) as u16 & 0x8000) != 0;
                    let win = ((GetAsyncKeyState(0x5B) as u16 & 0x8000) != 0)
                        || ((GetAsyncKeyState(0x5C) as u16 & 0x8000) != 0);

                    if pressed && raw_vk == 0x7A {
                        // F11 toggles fullscreen cleanly (Esc is preserved for the remote PC!)
                        toggle_fullscreen(hwnd, state);
                        return LRESULT(0);
                    }

                    if pressed {
                        for (ch, act) in &state.fn_chords {
                            if ch.vk == raw_vk && ch.ctrl == ctrl && ch.alt == alt && ch.shift == shift && ch.win == win {
                                let _ = state.shortcut_tx.try_send(*act);
                                return LRESULT(0);
                            }
                        }
                        for ch in &state.local_only_chords {
                            if ch.vk == raw_vk && ch.ctrl == ctrl && ch.alt == alt && ch.shift == shift && ch.win == win {
                                return DefWindowProcW(hwnd, msg, wparam, lparam);
                            }
                        }
                    }

                    let view_only = state.ui_state.lock().map(|u| u.view_only).unwrap_or(false);
                    if !view_only && state.has_frame.load(Ordering::Relaxed) {
                        let vk = remap_modifier_vk(raw_vk, &state.keymap);
                        let _ = state.input_tx.try_send(InputEvent {
                            event: Some(InputKind::Key(KeyEvent { vk_code: vk, scan_code: scan, pressed })),
                        });
                    }
                }
                return LRESULT(0);
            }
            WM_DESTROY => {
                PostQuitMessage(0);
                return LRESULT(0);
            }
            _ => {}
        }
        DefWindowProcW(hwnd, msg, wparam, lparam)
    }
}

#[cfg(windows)]
pub use win_impl::{spawn_viewer_window, ViewerWindowHandle};

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_desktop_shortcut_chords_and_mac_remap() {
        let chord = parse_shortcut_chord(&["Ctrl".into(), "Alt".into(), "F".into()]).unwrap();
        assert!(chord.ctrl && chord.alt && !chord.shift && !chord.win);
        assert_eq!(chord.vk, 0x46);

        let cfg = ViewerKeymapConfig {
            target_is_mac: true,
            mac_key_mapping: MacKeyMapping {
                win_key: "command".into(),
                alt_key: "option".into(),
                ctrl_key: "control".into(),
            },
            ..Default::default()
        };
        assert_eq!(remap_modifier_vk(0x5B, &cfg), 0x5B);
        assert_eq!(remap_modifier_vk(0x11, &cfg), 0xA2);
    }
}
