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
    SwitchDisplay(u32),
    TogglePrivacyScreen,
    ExitPrivacy,
    SelectPrivacyWallpaper(&'static str),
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
    SetQualityUhd,
    SetQualityOriginal,
    SetQuality4k,
    SetFps30,
    SetFps60,
    SetFps90,
    SetFps120,
    SetFps144,
    SetFpsUnlimited,
    ToggleTrueColor,
    SetColorStandard,
    SetColorTrue444,
    ToggleRelayAssist,
    SetScale100,
    SetScale85,
    SetScale75,
    SetScale50,
    ToggleHostMute,
    ToggleLockOnDisconnect,
    ToggleMic,
    LaunchExplorer,
    LaunchNotepad,
    LaunchCalc,
    LaunchSettings,
    RebootHost,
    ShutdownHost,
    /// Release all held keys/buttons on Host (Viewer focus loss / escape hotkey).
    ReleaseAllInput,
    /// Toggle RawInput mouse lock mode for Fullscreen Exclusive Games (escaped via Ctrl+Alt+Shift).
    ToggleMouseLock,
    /// Create a Qlink Virtual Super Display in Extend mode matching local screen resolution/FPS.
    CreateVirtualDisplayExtend,
    /// Create a Qlink Virtual Super Display in Solo mode (Hardware Privacy — turns off remote physical screens).
    CreateVirtualDisplaySolo,
    /// Destroy active Qlink Virtual Super Display(s) and restore remote physical screens.
    DestroyVirtualDisplay,
    /// Toggle Dev PC-to-PC 10-Stage Extreme-Stress AutoTest directly from Viewer floating sidebar.
    ToggleAutoTest,
}

#[derive(Debug, Clone, Default)]
pub struct ViewerUiState {
    pub view_only: bool,
    pub muted: bool,
    pub host_muted: bool,
    pub lock_on_disconnect: bool,
    pub mic_active: bool,
    pub clipboard_enabled: bool,
    pub privacy_active: bool,
    pub privacy_wallpaper: String,
    pub show_net_hud: bool,
    pub display_count: u32,
    pub active_display: u32,
    pub vdd_status: String,
    pub vdd_backend: String,
    pub vdd_solo_active: bool,
    pub quality_idx: u8, // 0=自动, 1=流畅, 2=高清, 3=超清, 4=原画, 5=4K
    pub target_fps: u32, // 30, 60, 90, 120, 144, 999(无限制)
    pub true_color_444: bool,
    pub scale_pct: u32,  // 100, 85, 75, 50
    pub relay_assist: bool,
    pub disallow_pure_relay: bool,
    pub is_relay_only: bool,
    pub route_label: String,
    pub fps: f64,
    pub mbps: f64,
    pub rtt_ms: f64,
    #[allow(dead_code)]
    pub frame_delay_ms: f64,
    pub loss_pct: f64,
    pub res_w: u32,
    pub res_h: u32,
    pub fec_frames: u64,
    pub bytes_rx_total: u64,
    #[allow(dead_code)]
    pub elapsed_secs: u64,
    pub host_encoder: String,
    pub host_encoder_hw: bool,
    /// v2.2 10us-resolution segmented latency P50/P99 (ms)
    pub cap_p50_ms: f32,
    pub cap_p99_ms: f32,
    pub enc_p50_ms: f32,
    pub enc_p99_ms: f32,
    pub net_fec_p50_ms: f32,
    pub net_fec_p99_ms: f32,
    pub dec_p50_ms: f32,
    pub dec_p99_ms: f32,
    pub present_p50_ms: f32,
    pub present_p99_ms: f32,
    pub present_jitter_p99_ms: f32,
    pub hw_cursor_active: bool,
    pub mouse_locked: bool,
    pub autotest_running: bool,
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
        "left" | "arrowleft" | "←" => Some(0x25),
        "up" | "arrowup" | "↑" => Some(0x26),
        "right" | "arrowright" | "→" => Some(0x27),
        "down" | "arrowdown" | "↓" => Some(0x28),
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
        TextInput,
    };
    use qlink_win_codec::mf_h264::{GpuDecodedSurface, SharedD3d11Device};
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
        D2D1CreateFactory, ID2D1Bitmap, ID2D1Bitmap1, ID2D1Device, ID2D1DeviceContext,
        ID2D1Factory, ID2D1Factory1, ID2D1HwndRenderTarget, ID2D1RenderTarget,
        ID2D1SolidColorBrush, ID2D1StrokeStyle, D2D1_ANTIALIAS_MODE_PER_PRIMITIVE,
        D2D1_BITMAP_INTERPOLATION_MODE_LINEAR, D2D1_BITMAP_INTERPOLATION_MODE_NEAREST_NEIGHBOR,
        D2D1_BITMAP_OPTIONS_CANNOT_DRAW, D2D1_BITMAP_OPTIONS_NONE, D2D1_BITMAP_OPTIONS_TARGET,
        D2D1_BITMAP_PROPERTIES, D2D1_BITMAP_PROPERTIES1, D2D1_CAP_STYLE_ROUND,
        D2D1_DASH_STYLE_SOLID, D2D1_DEVICE_CONTEXT_OPTIONS_NONE, D2D1_ELLIPSE,
        D2D1_FACTORY_TYPE_MULTI_THREADED, D2D1_FEATURE_LEVEL_DEFAULT,
        D2D1_HWND_RENDER_TARGET_PROPERTIES, D2D1_INTERPOLATION_MODE_HIGH_QUALITY_CUBIC,
        D2D1_LINE_JOIN_ROUND, D2D1_PRESENT_OPTIONS_IMMEDIATELY, D2D1_RENDER_TARGET_PROPERTIES,
        D2D1_RENDER_TARGET_TYPE_DEFAULT, D2D1_RENDER_TARGET_USAGE_NONE, D2D1_ROUNDED_RECT,
        D2D1_STROKE_STYLE_PROPERTIES, D2D1_TEXT_ANTIALIAS_MODE_GRAYSCALE,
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
    use windows::Win32::Graphics::Dxgi::Common::{
        DXGI_ALPHA_MODE_IGNORE, DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_SAMPLE_DESC,
    };
    use windows::Win32::Graphics::Dxgi::{
        IDXGIDevice, IDXGIFactory2, IDXGISurface, IDXGISwapChain1, DXGI_MWA_NO_ALT_ENTER,
        DXGI_PRESENT, DXGI_PRESENT_ALLOW_TEARING, DXGI_SCALING_STRETCH, DXGI_SWAP_CHAIN_DESC1,
        DXGI_SWAP_CHAIN_FLAG, DXGI_SWAP_CHAIN_FLAG_ALLOW_TEARING, DXGI_SWAP_EFFECT_FLIP_DISCARD,
        DXGI_USAGE_RENDER_TARGET_OUTPUT,
    };
    use windows::Win32::Graphics::Gdi::{
        BeginPaint, EndPaint, GetMonitorInfoW, InvalidateRect, MonitorFromWindow, PAINTSTRUCT,
        MONITORINFO, MONITOR_DEFAULTTONEAREST,
    };
    use windows::Win32::System::Com::{CoInitializeEx, CoUninitialize, COINIT_APARTMENTTHREADED};
    use windows::Win32::System::LibraryLoader::GetModuleHandleW;
    use windows::Win32::UI::HiDpi::GetDpiForWindow;
    use windows::Win32::UI::Input::KeyboardAndMouse::{
        GetAsyncKeyState, ReleaseCapture, SetCapture, SetFocus, TrackMouseEvent, TME_LEAVE,
        TRACKMOUSEEVENT,
    };
    use windows::Win32::UI::WindowsAndMessaging::*;

    const WM_APP_FRAME: u32 = WM_APP + 1;
    const WM_APP_TITLE: u32 = WM_APP + 2;
    const WM_APP_CURSOR: u32 = WM_APP + 3;
    const WM_APP_UI_SYNC: u32 = WM_APP + 4;
    const WM_APP_TOGGLE_LOCK: u32 = WM_APP + 5;
    const WM_MOUSELEAVE_MSG: u32 = 0x02A3;
    const WM_MOUSEHWHEEL_MSG: u32 = 0x020E;
    const WM_IME_CHAR_MSG: u32 = 0x0286;
    const TIMER_ANIM: usize = 1;

    #[derive(Clone, Copy, PartialEq, Eq)]
    enum DrawerPage {
        Main,
        Quality,
        Screen,
        Peripherals,
        Security,
        PrivacyWallpaper,
        Tools,
        More,
        SystemActions,
        Network,
    }

    #[derive(Clone, Copy, PartialEq, Eq)]
    enum UiHitId {
        None,
        ConnectingExit,
        FabToggle,
        RailToggleDrawer,
        #[allow(dead_code)]
        RailHide,
        TopbarTogglePin,
        TopbarHoverHandle,
        TopbarOpenQuality,
        TopbarOpenNetwork,
        SelectDisplay(u32),
        #[allow(dead_code)]
        HudToggleCompact,
        NudgeDisconnect,
        NudgeDismiss,
        DrawerBack,
        DrawerCollapse,
        NavQuality,
        NavScreen,
        NavPeripherals,
        NavSecurity,
        NavPrivacyWallpaper,
        NavTools,
        NavMore,
        NavSystemActions,
        NavNetwork,
        ToggleFullscreen,
        ToggleViewMode,
        ToggleMute,
        ToggleHostMute,
        ToggleLockOnDisconnect,
        ToggleMic,
        NextScreen,
        PrevScreen,
        VddCreateExtend,
        VddCreateSolo,
        VddDestroyAll,
        ToggleScaleFill,
        Scale100,
        Scale85,
        Scale75,
        Scale50,
        ToggleClipboard,
        ToggleNetHud,
        TogglePrivacy,
        SelectPrivacyWallpaper(usize),
        ColorStandard,
        ColorTrue444,
        ToggleRelayAssist,
        OpenFiles,
        LaunchExplorer,
        LaunchNotepad,
        LaunchCalc,
        LaunchSettings,
        RequestIdr,
        MinimizeWindow,
        ExitSession,
        QualityAuto,
        QualitySmooth,
        QualityHd,
        QualityUhd,
        QualityOriginal,
        Quality4k,
        ToggleVsync,
        ToggleAnnotate,
        ClearAnnotations,
        ToggleMouseLock,
        Fps30,
        Fps60,
        Fps90,
        Fps120,
        Fps144,
        FpsUnlimited,
        ShowAllWindows,
        ShowDesktop,
        TaskManager,
        SendCad,
        SwitchWindow,
        LockWorkstation,
        RebootHost,
        ShutdownHost,
        ToggleAutoTest,
    }

    #[derive(Clone, Copy)]
    #[allow(dead_code)]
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

    #[allow(dead_code)]
    fn format_duration(secs: u64) -> String {
        format!("{:02}:{:02}:{:02}", secs / 3600, (secs % 3600) / 60, secs % 60)
    }

    struct OverlayInteract {
        sidebar_open: bool,
        rail_hidden: bool,
        /// UU-style Top Bar pinned state (`true` = always visible at top, `false` = auto-hide to slim tab).
        topbar_pinned: bool,
        /// Smooth 120Hz animation progress [0.0..1.0]: 1.0 = UU-style Top Bar revealed, 0.0 = collapsed handle.
        topbar_anim: f32,
        /// Smooth 120Hz hover-reveal grace timestamp when unpinned.
        topbar_hover_until: Instant,
        /// Dwell timestamp for centered top-edge hover reveal (prevents browser-tab misfires).
        topbar_dwell_since: Option<Instant>,
        page: DrawerPage,
        /// Legacy field kept for compatibility with shortcut hooks.
        rail_anim: f32,
        /// Smooth 120Hz animation progress [0.0..1.0]: 1.0 = top-anchored popover expanded, 0.0 = hidden.
        sidebar_anim: f32,
        /// Smooth 120Hz page transition progress [0.0..1.0] inside the popover.
        page_anim: f32,
        last_anim_tick: Instant,
        ime_high_surrogate: Option<u16>,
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
        topbar_rect: D2D_RECT_F,
        hud_rect: D2D_RECT_F,
        // Virtual Mouse state (unified with Mobile)
        mouse_x: f32,
        mouse_y: f32,
        mouse_in_client: bool,
        mouse_tracking: bool,
        left_down: bool,
        middle_down: bool,
        last_cursor_paint: Instant,
        pending_power_confirm: Option<(UiHitId, Instant)>,
        wp_scroll_y: f32,
        wp_max_scroll: f32,
        wp_viewport_rect: D2D_RECT_F,
        wp_dragging: bool,
        wp_drag_moved: bool,
        wp_press_pt: (f32, f32),
        wp_press_scroll_y: f32,
    }

    impl OverlayInteract {
        fn topbar_should_show(&self) -> bool {
            self.topbar_pinned
                || self.sidebar_open
                || Instant::now() < self.topbar_hover_until
        }

        fn advance_animations(&mut self, _view_only: bool) -> bool {
            let now = Instant::now();
            let dt = now
                .saturating_duration_since(self.last_anim_tick)
                .as_secs_f32()
                .clamp(0.0, 0.05);
            self.last_anim_tick = now;

            let target_bar = if self.topbar_should_show() { 1.0 } else { 0.0 };
            let target_sb = if self.sidebar_open { 1.0 } else { 0.0 };

            let step_toward = |cur: &mut f32, target: f32, dur_sec: f32| -> bool {
                let diff = target - *cur;
                if diff.abs() < 0.003 {
                    let changed = (*cur - target).abs() > 1e-6;
                    *cur = target;
                    changed
                } else {
                    let step = (dt / dur_sec).max(0.012);
                    if diff > 0.0 {
                        *cur = (*cur + step).min(target);
                    } else {
                        *cur = (*cur - step).max(target);
                    }
                    true
                }
            };

            let mut active = false;
            active |= step_toward(&mut self.topbar_anim, target_bar, 0.22);
            active |= step_toward(&mut self.sidebar_anim, target_sb, 0.20);
            active |= step_toward(&mut self.page_anim, 1.0, 0.16);
            self.rail_anim = self.topbar_anim;
            active
        }

        fn is_animating(&self, _view_only: bool) -> bool {
            let target_bar = if self.topbar_should_show() { 1.0 } else { 0.0 };
            let target_sb = if self.sidebar_open { 1.0 } else { 0.0 };
            (self.topbar_anim - target_bar).abs() > 0.002
                || (self.sidebar_anim - target_sb).abs() > 0.002
                || (self.page_anim - 1.0).abs() > 0.002
                || (!self.topbar_pinned && !self.sidebar_open && Instant::now() < self.topbar_hover_until)
        }
    }

    #[inline]
    fn ease_out_quint(t: f32) -> f32 {
        let u = 1.0 - t.clamp(0.0, 1.0);
        1.0 - u * u * u * u * u
    }

    #[allow(dead_code)]
    #[inline]
    fn ease_out_cubic(t: f32) -> f32 {
        ease_out_quint(t)
    }

    impl Default for OverlayInteract {
        fn default() -> Self {
            Self {
                sidebar_open: false,
                rail_hidden: false,
                topbar_pinned: true,
                topbar_anim: 1.0,
                topbar_hover_until: Instant::now() - Duration::from_secs(1),
                topbar_dwell_since: None,
                page: DrawerPage::Main,
                rail_anim: 1.0,
                sidebar_anim: 0.0,
                page_anim: 1.0,
                last_anim_tick: Instant::now(),
                ime_high_surrogate: None,
                hud_compact: false,
                scale_fill: false,
                fab_y_ratio: 0.42,
                fab_dragging: false,
                fab_drag_moved: false,
                fab_press_pt: (0.0, 0.0),
                fab_press_y_ratio: 0.42,
                hovered: UiHitId::None,
                hit_boxes: Vec::with_capacity(64),
                sidebar_rect: d2d_rect(0.0, 0.0, 0.0, 0.0),
                rail_rect: d2d_rect(0.0, 0.0, 0.0, 0.0),
                topbar_rect: d2d_rect(0.0, 0.0, 0.0, 0.0),
                hud_rect: d2d_rect(0.0, 0.0, 0.0, 0.0),
                mouse_x: 0.0,
                mouse_y: 0.0,
                mouse_in_client: false,
                mouse_tracking: false,
                left_down: false,
                middle_down: false,
                last_cursor_paint: Instant::now() - Duration::from_secs(1),
                pending_power_confirm: None,
                wp_scroll_y: 0.0,
                wp_max_scroll: 0.0,
                wp_viewport_rect: d2d_rect(0.0, 0.0, 0.0, 0.0),
                wp_dragging: false,
                wp_drag_moved: false,
                wp_press_pt: (0.0, 0.0),
                wp_press_scroll_y: 0.0,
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
        factory1: ID2D1Factory1,
        dwrite: IDWriteFactory,
        round_stroke: Option<ID2D1StrokeStyle>,
        shared_d3d11: Option<SharedD3d11Device>,
        latency: Option<Arc<Mutex<qlink_media::telemetry::SegmentedLatencyTracker>>>,
        // v2.2 Primary Path (Phase 1.3): Dedicated MMCSS D3D11 Single-Pass Presentation Thread
        // (Waitable FLIP_DISCARD + NV12 SRV + Lanczos + CAS + Offscreen Transparent UI Texture)
        presenter: Option<crate::presenter::DedicatedPresenter>,
        // Secondary DXGI 1.1 + Direct2D 1.1 Zero-Copy GPU SwapChain pipeline (fallback if shader compiler missing)
        d2d_device: Option<ID2D1Device>,
        d2d_dc: Option<ID2D1DeviceContext>,
        swap_chain: Option<IDXGISwapChain1>,
        swap_target: Option<ID2D1Bitmap1>,
        swap_allow_tearing: bool,
        swap_size: (u32, u32),
        gpu_bmp_cache: Vec<(usize, ID2D1Bitmap1)>,
        active_gpu_bmp: Option<ID2D1Bitmap1>,
        // Legacy fallback path (ID2D1HwndRenderTarget + CPU BGRA bitmap)
        rt: Option<ID2D1HwndRenderTarget>,
        brush: Option<ID2D1SolidColorBrush>,
        video_bmp: Option<ID2D1Bitmap>,
        video_bmp_size: (u32, u32),
        wp_thumb_bmps: Vec<Option<ID2D1Bitmap>>,
        fonts: Option<D2dFonts>,
    }

    impl D2dRenderer {
        fn new(
            shared_d3d11: Option<SharedD3d11Device>,
            latency: Option<Arc<Mutex<qlink_media::telemetry::SegmentedLatencyTracker>>>,
        ) -> Option<Self> {
            unsafe {
                let factory1: ID2D1Factory1 =
                    D2D1CreateFactory(D2D1_FACTORY_TYPE_MULTI_THREADED, None).ok()?;
                let factory: ID2D1Factory = factory1.cast().ok()?;
                let dwrite: IDWriteFactory = DWriteCreateFactory(DWRITE_FACTORY_TYPE_SHARED).ok()?;
                let stroke_props = D2D1_STROKE_STYLE_PROPERTIES {
                    startCap: D2D1_CAP_STYLE_ROUND,
                    endCap: D2D1_CAP_STYLE_ROUND,
                    dashCap: D2D1_CAP_STYLE_ROUND,
                    lineJoin: D2D1_LINE_JOIN_ROUND,
                    miterLimit: 2.0,
                    dashStyle: D2D1_DASH_STYLE_SOLID,
                    dashOffset: 0.0,
                };
                let round_stroke = factory.CreateStrokeStyle(&stroke_props, None).ok();
                Some(Self {
                    factory,
                    factory1,
                    dwrite,
                    round_stroke,
                    shared_d3d11,
                    latency,
                    presenter: None,
                    d2d_device: None,
                    d2d_dc: None,
                    swap_chain: None,
                    swap_target: None,
                    swap_allow_tearing: false,
                    swap_size: (0, 0),
                    gpu_bmp_cache: Vec::with_capacity(4),
                    active_gpu_bmp: None,
                    rt: None,
                    brush: None,
                    video_bmp: None,
                    video_bmp_size: (0, 0),
                    wp_thumb_bmps: Vec::new(),
                    fonts: None,
                })
            }
        }

        fn is_nv12_shader_presenter(&self) -> bool {
            self.presenter.as_ref().is_some_and(|p| p.is_active()) && self.d2d_dc.is_some()
        }

        fn is_dxgi_zero_copy(&self) -> bool {
            self.is_nv12_shader_presenter() || (self.d2d_dc.is_some() && self.swap_chain.is_some())
        }

        fn has_video_bitmap(&self) -> bool {
            self.active_gpu_bmp.is_some() || self.video_bmp.is_some()
        }

        fn render_target(&self) -> Option<ID2D1RenderTarget> {
            if let Some(ref dc) = self.d2d_dc {
                dc.cast::<ID2D1RenderTarget>().ok()
            } else if let Some(ref rt) = self.rt {
                rt.cast::<ID2D1RenderTarget>().ok()
            } else {
                None
            }
        }

        unsafe fn bind_swapchain_backbuffer(&mut self) -> bool {
            let (Some(ref dc), Some(ref sc)) = (&self.d2d_dc, &self.swap_chain) else {
                return false;
            };
            let Ok(backbuf) = sc.GetBuffer::<IDXGISurface>(0) else {
                return false;
            };
            let props = D2D1_BITMAP_PROPERTIES1 {
                pixelFormat: D2D1_PIXEL_FORMAT {
                    format: DXGI_FORMAT_B8G8R8A8_UNORM,
                    alphaMode: D2D1_ALPHA_MODE_IGNORE,
                },
                dpiX: 96.0,
                dpiY: 96.0,
                bitmapOptions: D2D1_BITMAP_OPTIONS_TARGET | D2D1_BITMAP_OPTIONS_CANNOT_DRAW,
                colorContext: std::mem::ManuallyDrop::new(None),
            };
            let Ok(target_bmp) = dc.CreateBitmapFromDxgiSurface(&backbuf, Some(&props)) else {
                return false;
            };
            dc.SetTarget(&target_bmp);
            self.swap_target = Some(target_bmp);
            true
        }

        unsafe fn try_init_dxgi_target(&mut self, hwnd: HWND, w: u32, h: u32) -> bool {
            let Some(ref shared) = self.shared_d3d11 else {
                return false;
            };
            let d3d = shared.device();
            let Ok(dxgi_dev) = d3d.cast::<IDXGIDevice>() else {
                return false;
            };
            let Ok(d2d_dev) = self.factory1.CreateDevice(&dxgi_dev) else {
                return false;
            };
            let Ok(dc) = d2d_dev.CreateDeviceContext(D2D1_DEVICE_CONTEXT_OPTIONS_NONE) else {
                return false;
            };
            dc.SetDpi(96.0, 96.0);
            dc.SetAntialiasMode(D2D1_ANTIALIAS_MODE_PER_PRIMITIVE);
            // Grayscale text AA is required for transparent premultiplied offscreen UI textures!
            dc.SetTextAntialiasMode(D2D1_TEXT_ANTIALIAS_MODE_GRAYSCALE);
            let Ok(brush) = dc.CreateSolidColorBrush(&rgba(255, 255, 255, 1.0), None) else {
                return false;
            };

            // Phase 1.3 Primary Path: Dedicated MMCSS D3D11 Single-Pass Presentation Thread
            // (Waitable FLIP_DISCARD + NV12 SRV + Lanczos + CAS + Offscreen Transparent UI Texture)!
            match crate::presenter::DedicatedPresenter::spawn(
                shared,
                hwnd,
                w,
                h,
                self.latency.clone(),
            ) {
                Ok(pres) => {
                    self.d2d_device = Some(d2d_dev);
                    self.d2d_dc = Some(dc);
                    self.presenter = Some(pres);
                    self.swap_chain = None;
                    self.swap_target = None;
                    self.swap_size = (w, h);
                    self.brush = Some(brush);
                    self.gpu_bmp_cache.clear();
                    self.active_gpu_bmp = None;
                    self.video_bmp = None;
                    self.video_bmp_size = (0, 0);
                    return true;
                }
                Err(e) => {
                    tracing::warn!(
                        error = %e,
                        "Dedicated D3D11 Single-Pass Presenter unavailable; falling back to DXGI+D2D1 SwapChain"
                    );
                }
            }

            let Ok(adapter) = dxgi_dev.GetAdapter() else {
                return false;
            };
            let Ok(dxgi_factory2) = adapter.GetParent::<IDXGIFactory2>() else {
                return false;
            };
            let _ = dxgi_factory2.MakeWindowAssociation(hwnd, DXGI_MWA_NO_ALT_ENTER);

            // Keep DWM-composed FLIP_DISCARD without ALLOW_TEARING on fallback swapchain too
            // to eliminate windowed flicker and tearing.
            let allow_tearing = false;

            let desc = DXGI_SWAP_CHAIN_DESC1 {
                Width: w,
                Height: h,
                Format: DXGI_FORMAT_B8G8R8A8_UNORM,
                Stereo: false.into(),
                SampleDesc: DXGI_SAMPLE_DESC {
                    Count: 1,
                    Quality: 0,
                },
                BufferUsage: DXGI_USAGE_RENDER_TARGET_OUTPUT,
                BufferCount: 2,
                Scaling: DXGI_SCALING_STRETCH,
                SwapEffect: DXGI_SWAP_EFFECT_FLIP_DISCARD,
                AlphaMode: DXGI_ALPHA_MODE_IGNORE,
                Flags: if allow_tearing {
                    DXGI_SWAP_CHAIN_FLAG_ALLOW_TEARING.0 as u32
                } else {
                    0
                },
            };
            let Ok(sc) = dxgi_factory2.CreateSwapChainForHwnd(d3d, hwnd, &desc, None, None) else {
                return false;
            };
            self.d2d_device = Some(d2d_dev);
            self.d2d_dc = Some(dc);
            self.swap_chain = Some(sc);
            self.swap_allow_tearing = allow_tearing;
            self.swap_size = (w, h);
            self.brush = Some(brush);
            self.gpu_bmp_cache.clear();
            self.active_gpu_bmp = None;
            self.video_bmp = None;
            self.video_bmp_size = (0, 0);
            if !self.bind_swapchain_backbuffer() {
                self.invalidate_device();
                return false;
            }
            tracing::info!(
                width = w,
                height = h,
                allow_tearing,
                "PC Viewer DXGI 1.1 + Direct2D 1.1 Zero-Copy SwapChain active"
            );
            true
        }

        fn ensure_target(&mut self, hwnd: HWND, w: u32, h: u32) -> bool {
            if w == 0 || h == 0 {
                return false;
            }
            unsafe {
                if self.d2d_dc.is_none() && self.rt.is_none() {
                    if !self.try_init_dxgi_target(hwnd, w, h) {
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
                            rt.SetTextAntialiasMode(D2D1_TEXT_ANTIALIAS_MODE_GRAYSCALE);
                            let brush = rt.CreateSolidColorBrush(&rgba(255, 255, 255, 1.0), None).ok();
                            self.rt = Some(rt);
                            self.brush = brush;
                            self.video_bmp = None;
                            self.video_bmp_size = (0, 0);
                        }
                    }
                } else if self.d2d_dc.is_some() && self.swap_size != (w, h) {
                    self.resize(w, h);
                }
            }
            (self.d2d_dc.is_some() || self.rt.is_some()) && self.brush.is_some()
        }

        fn resize(&mut self, w: u32, h: u32) {
            if w == 0 || h == 0 {
                return;
            }
            if let Some(ref pres) = self.presenter {
                if pres.resize(w, h) {
                    self.swap_size = (w, h);
                } else {
                    self.invalidate_device();
                }
                return;
            }
            unsafe {
                if self.d2d_dc.is_some() && self.swap_chain.is_some() {
                    if self.swap_size == (w, h) && self.swap_target.is_some() {
                        return;
                    }
                    if let Some(ref dc) = self.d2d_dc {
                        dc.SetTarget(None);
                    }
                    self.swap_target = None;
                    let flags = if self.swap_allow_tearing {
                        DXGI_SWAP_CHAIN_FLAG_ALLOW_TEARING
                    } else {
                        DXGI_SWAP_CHAIN_FLAG(0)
                    };
                    let ok = self
                        .swap_chain
                        .as_ref()
                        .is_some_and(|sc| {
                            sc.ResizeBuffers(0, w, h, DXGI_FORMAT_B8G8R8A8_UNORM, flags)
                                .is_ok()
                        });
                    if ok && self.bind_swapchain_backbuffer() {
                        self.swap_size = (w, h);
                    } else {
                        self.invalidate_device();
                    }
                    return;
                }
                if let Some(ref rt) = self.rt {
                    let _ = rt.Resize(&D2D_SIZE_U { width: w, height: h });
                }
            }
        }

        fn invalidate_device(&mut self) {
            unsafe {
                if let Some(ref dc) = self.d2d_dc {
                    dc.SetTarget(None);
                }
            }
            self.presenter = None;
            self.gpu_bmp_cache.clear();
            self.active_gpu_bmp = None;
            self.swap_target = None;
            self.swap_chain = None;
            self.d2d_dc = None;
            self.d2d_device = None;
            self.swap_size = (0, 0);
            self.video_bmp = None;
            self.video_bmp_size = (0, 0);
            self.wp_thumb_bmps.clear();
            self.brush = None;
            self.rt = None;
        }

        fn end_draw_and_present(&mut self, rt: &ID2D1RenderTarget, vsync: bool) {
            unsafe {
                if rt.EndDraw(None, None).is_err() {
                    self.invalidate_device();
                    return;
                }
                if let Some(ref sc) = self.swap_chain {
                    let sync_interval = if vsync { 1 } else { 0 };
                    let flags = if !vsync && self.swap_allow_tearing {
                        DXGI_PRESENT_ALLOW_TEARING
                    } else {
                        DXGI_PRESENT(0)
                    };
                    if sc.Present(sync_interval, flags).is_err() {
                        self.invalidate_device();
                    }
                }
            }
        }

        /// Zero-copy VRAM binding: wraps the decoder's `ID3D11Texture2D` directly into a cached
        /// `ID2D1Bitmap1` (O(1) pointer hit after the 3 ring slots warm up — 0 bytes copied!).
        fn bind_gpu_surface(&mut self, surf: &GpuDecodedSurface) -> bool {
            let Some(ref dc) = self.d2d_dc else {
                return false;
            };
            if self.video_bmp_size != (surf.width, surf.height) {
                self.gpu_bmp_cache.clear();
                self.active_gpu_bmp = None;
                self.video_bmp = None;
                self.video_bmp_size = (surf.width, surf.height);
            }
            let ptr = surf.raw_ptr();
            if let Some((_, bmp)) = self.gpu_bmp_cache.iter().find(|(k, _)| *k == ptr) {
                self.active_gpu_bmp = Some(bmp.clone());
                return true;
            }
            unsafe {
                let Ok(dxgi_surf) = surf.texture().cast::<IDXGISurface>() else {
                    return false;
                };
                let props = D2D1_BITMAP_PROPERTIES1 {
                    pixelFormat: D2D1_PIXEL_FORMAT {
                        format: DXGI_FORMAT_B8G8R8A8_UNORM,
                        alphaMode: D2D1_ALPHA_MODE_IGNORE,
                    },
                    dpiX: 96.0,
                    dpiY: 96.0,
                    bitmapOptions: D2D1_BITMAP_OPTIONS_NONE,
                    colorContext: std::mem::ManuallyDrop::new(None),
                };
                let Ok(bmp) = dc.CreateBitmapFromDxgiSurface(&dxgi_surf, Some(&props)) else {
                    return false;
                };
                if self.gpu_bmp_cache.len() >= 6 {
                    self.gpu_bmp_cache.remove(0);
                }
                self.gpu_bmp_cache.push((ptr, bmp.clone()));
                self.active_gpu_bmp = Some(bmp);
                true
            }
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
            let Some(rt) = self.render_target() else {
                return;
            };
            self.active_gpu_bmp = None;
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

        fn ensure_wallpaper_thumbs(&mut self) {
            if !self.wp_thumb_bmps.is_empty() {
                return;
            }
            let Some(rt) = self.render_target() else {
                return;
            };
            let props = D2D1_BITMAP_PROPERTIES {
                pixelFormat: D2D1_PIXEL_FORMAT {
                    format: DXGI_FORMAT_B8G8R8A8_UNORM,
                    alphaMode: D2D1_ALPHA_MODE_IGNORE,
                },
                dpiX: 96.0,
                dpiY: 96.0,
            };
            for item in qlink_advanced::privacy_wallpapers::PRIVACY_WALLPAPERS {
                if item.thumb_jpeg.is_empty() {
                    self.wp_thumb_bmps.push(None);
                    continue;
                }
                let bmp_opt = qlink_advanced::privacy_wallpapers::decode_image_bgra(item.thumb_jpeg)
                    .and_then(|(w, h, bgra)| unsafe {
                        rt.CreateBitmap(
                            D2D_SIZE_U { width: w, height: h },
                            Some(bgra.as_ptr() as *const _),
                            w * 4,
                            &props,
                        )
                        .ok()
                    });
                self.wp_thumb_bmps.push(bmp_opt);
            }
        }
    }

    struct FrameBuffer {
        width: u32,
        height: u32,
        gpu_surface: Option<GpuDecodedSurface>,
        bgra: Vec<u8>,
        dirty: bool,
    }

    const MAX_LOCAL_ANN_POINTS: usize = 1024;
    const ANN_FLUSH_INTERVAL: Duration = Duration::from_millis(25);
    const ANN_LOCAL_BRIDGE_TTL: Duration = Duration::from_millis(450);

    struct AnnotateDrawState {
        drawing: bool,
        stroke_id: u64,
        current_pts: Vec<(f32, f32)>,
        sent_len: usize,
        last_flush: Instant,
        /// Recently finished strokes kept briefly so local 0ms ink bridges seamlessly into the Host video frame.
        recent_strokes: Vec<(Vec<(f32, f32)>, Instant)>,
    }

    impl Default for AnnotateDrawState {
        fn default() -> Self {
            Self {
                drawing: false,
                stroke_id: 0,
                current_pts: Vec::with_capacity(128),
                sent_len: 0,
                last_flush: Instant::now() - Duration::from_secs(1),
                recent_strokes: Vec::new(),
            }
        }
    }

    fn flush_annotation_delta(state: &SharedState, force: bool) {
        let payload = state.annotate_draw.lock().ok().and_then(|mut ann| {
            if ann.stroke_id == 0 || ann.sent_len >= ann.current_pts.len() {
                return None;
            }
            let unsent = ann.current_pts.len() - ann.sent_len;
            if !force && unsent < 12 && ann.last_flush.elapsed() < ANN_FLUSH_INTERVAL {
                return None;
            }
            let delta: Vec<qlink_proto::control::AnnotationPoint> = ann.current_pts[ann.sent_len..]
                .iter()
                .map(|&(px, py)| qlink_proto::control::AnnotationPoint { x: px, y: py })
                .collect();
            let sid = ann.stroke_id;
            ann.sent_len = ann.current_pts.len();
            ann.last_flush = Instant::now();
            Some((sid, delta))
        });
        if let Some((sid, points)) = payload {
            let disp = state.ui_state.lock().map(|u| u.active_display).unwrap_or(0);
            let _ = state.annotation_tx.try_send(qlink_proto::control::AnnotationEvent {
                op: qlink_proto::control::AnnotationOp::Stroke as i32,
                sender_id: String::new(),
                sender_name: String::new(),
                display_index: disp,
                stroke_id: sid,
                color_argb: 0xFFFF_3B5C,
                thickness: 4.0,
                ttl_ms: 8000,
                points,
            });
        }
    }

    struct SharedState {
        frame: Mutex<FrameBuffer>,
        title: Mutex<String>,
        connect_status: Mutex<String>,
        nudge_pill: Mutex<Option<(String, Instant)>>,
        has_frame: AtomicBool,
        dxgi_zero_copy_active: AtomicBool,
        nv12_shader_active: AtomicBool,
        ui_state: Mutex<ViewerUiState>,
        cursor_shape_id: Mutex<u64>,
        cursor_visible: AtomicBool,
        /// True when Host is sending `FLAG_CURSOR_OMITTED` in `0x11` headers (R7 gate passed).
        host_cursor_omitted: AtomicBool,
        /// True when Viewer is actively rendering a native Win32 hardware `HCURSOR` (0ms lag).
        hw_cursor_active: AtomicBool,
        hw_cursor: Mutex<crate::hw_cursor::win::HwCursorCache>,
        raw_input_lock: Mutex<crate::hw_cursor::win::RawInputLockGuard>,
        mouse_locked: AtomicBool,
        input_tx: mpsc::Sender<InputEvent>,
        fast_mouse: Arc<FastMouseCoalescer>,
        fast_rel_tx: mpsc::Sender<(i32, i32)>,
        fast_wheel_tx: mpsc::Sender<(i16, i16)>,
        shortcut_tx: mpsc::Sender<ViewerShortcutAction>,
        annotation_tx: mpsc::Sender<qlink_proto::control::AnnotationEvent>,
        annotate_mode: AtomicBool,
        annotate_stroke_id: std::sync::atomic::AtomicU64,
        annotate_draw: Mutex<AnnotateDrawState>,
        keymap: ViewerKeymapConfig,
        local_only_chords: Vec<ParsedChord>,
        fn_chords: Vec<(ParsedChord, ViewerShortcutAction)>,
        fullscreen: AtomicBool,
        vsync_enabled: AtomicBool,
        saved_rect: Mutex<Option<RECT>>,
        hwnd: AtomicIsize,
        started_at: Instant,
        interact: Mutex<OverlayInteract>,
        presenter_submit: Mutex<Option<crate::presenter::PresenterSubmitHandle>>,
        d2d: Mutex<Option<D2dRenderer>>,
    }

    #[derive(Clone)]
    pub struct ViewerWindowHandle {
        state: Arc<SharedState>,
    }

    impl ViewerWindowHandle {
        #[allow(dead_code)]
        pub fn present(&self, width: u32, height: u32, bgra: Vec<u8>) {
            let _ = self.present_recycle(width, height, bgra);
        }

        /// Zero-copy VRAM presentation: submits decoded `GpuDecodedSurface` (`Nv12` SRV or `Bgra`)
        /// directly to the dedicated MMCSS D3D11 Presentation Thread (0ms `WM_PAINT` wait!).
        pub fn present_gpu(&self, surface: GpuDecodedSurface) {
            let scale_fill = self
                .state
                .interact
                .lock()
                .map(|ov| ov.scale_fill)
                .unwrap_or(false);
            let was_has_frame = self.state.has_frame.swap(true, Ordering::AcqRel);
            if let Ok(mut fb) = self.state.frame.lock() {
                fb.width = surface.width;
                fb.height = surface.height;
                if !self.state.nv12_shader_active.load(Ordering::Acquire) {
                    fb.gpu_surface = Some(surface.clone());
                    fb.bgra.clear();
                    fb.dirty = true;
                }
            }
            let submitted_to_presenter = if let Ok(slot) = self.state.presenter_submit.lock() {
                if let Some(ref pres) = *slot {
                    if pres.is_active() {
                        pres.submit_gpu_surface(surface, scale_fill);
                        true
                    } else {
                        false
                    }
                } else {
                    false
                }
            } else {
                false
            };

            // Only wake WM_PAINT on the VERY FIRST frame transition (to clear Connecting Spinner
            // off the offscreen UI layer) OR when running on the legacy D2D fallback path!
            if !submitted_to_presenter || !was_has_frame {
                let h = self.state.hwnd.load(Ordering::Acquire);
                if h != 0 {
                    unsafe {
                        let _ = PostMessageW(HWND(h as *mut _), WM_APP_FRAME, WPARAM(0), LPARAM(0));
                    }
                }
            }
        }

        /// Swaps a newly decoded BGRA frame into the dedicated presenter (or legacy buffer),
        /// returning the previous `Vec<u8>` for zero-allocation recycling.
        pub fn present_recycle(&self, width: u32, height: u32, bgra: Vec<u8>) -> Option<Vec<u8>> {
            let scale_fill = self
                .state
                .interact
                .lock()
                .map(|ov| ov.scale_fill)
                .unwrap_or(false);
            let was_has_frame = self.state.has_frame.swap(true, Ordering::AcqRel);
            if let Ok(slot) = self.state.presenter_submit.lock() {
                if let Some(ref pres) = *slot {
                    if pres.is_active() {
                        if let Ok(mut fb) = self.state.frame.lock() {
                            fb.width = width;
                            fb.height = height;
                        }
                        let old = pres.submit_cpu_bgra(width, height, bgra, scale_fill);
                        if !was_has_frame {
                            let h = self.state.hwnd.load(Ordering::Acquire);
                            if h != 0 {
                                unsafe {
                                    let _ = PostMessageW(HWND(h as *mut _), WM_APP_FRAME, WPARAM(0), LPARAM(0));
                                }
                            }
                        }
                        return old;
                    }
                }
            }
            let recycled = if let Ok(mut fb) = self.state.frame.lock() {
                fb.width = width;
                fb.height = height;
                fb.gpu_surface = None;
                let old = std::mem::replace(&mut fb.bgra, bgra);
                fb.dirty = true;
                if old.capacity() > 0 { Some(old) } else { None }
            } else {
                None
            };
            let h = self.state.hwnd.load(Ordering::Acquire);
            if h != 0 {
                unsafe {
                    let _ = PostMessageW(HWND(h as *mut _), WM_APP_FRAME, WPARAM(0), LPARAM(0));
                }
            }
            recycled
        }

        pub fn is_dxgi_zero_copy(&self) -> bool {
            self.state.dxgi_zero_copy_active.load(Ordering::Acquire)
        }

        pub fn is_nv12_shader_active(&self) -> bool {
            self.state.nv12_shader_active.load(Ordering::Acquire)
        }

        pub fn is_hw_cursor_active(&self) -> bool {
            self.state.hw_cursor_active.load(Ordering::Acquire)
        }

        pub fn is_mouse_locked(&self) -> bool {
            self.state.mouse_locked.load(Ordering::Acquire)
        }

        pub fn set_host_cursor_omitted(&self, omitted: bool) {
            let prev = self
                .state
                .host_cursor_omitted
                .swap(omitted, Ordering::AcqRel);
            if prev != omitted {
                let h = self.state.hwnd.load(Ordering::Acquire);
                if h != 0 {
                    unsafe {
                        let _ = PostMessageW(HWND(h as *mut _), WM_APP_CURSOR, WPARAM(0), LPARAM(0));
                    }
                }
            }
        }

        pub fn toggle_mouse_lock(&self) {
            let h = self.state.hwnd.load(Ordering::Acquire);
            if h != 0 {
                unsafe {
                    let _ = PostMessageW(HWND(h as *mut _), WM_APP_TOGGLE_LOCK, WPARAM(0), LPARAM(0));
                }
            }
        }

        pub fn unlock_mouse_if_locked(&self) {
            if let Ok(mut guard) = self.state.raw_input_lock.lock() {
                guard.unlock();
            }
            self.state.mouse_locked.store(false, Ordering::Release);
        }

        /// Toggles live physical-screen annotation drawing mode (works in BOTH Controller & Viewer mode!).
        pub fn toggle_annotate_mode(&self) -> bool {
            let next = !self.state.annotate_mode.load(Ordering::Acquire);
            self.state.annotate_mode.store(next, Ordering::Release);
            if !next {
                if let Ok(mut ann) = self.state.annotate_draw.lock() {
                    ann.drawing = false;
                    ann.current_pts.clear();
                    ann.sent_len = 0;
                    ann.recent_strokes.clear();
                }
            }
            let h = self.state.hwnd.load(Ordering::Acquire);
            if h != 0 {
                unsafe {
                    let _ = PostMessageW(HWND(h as *mut _), WM_APP_UI_SYNC, WPARAM(0), LPARAM(0));
                }
            }
            next
        }

        pub fn set_latency_tracker(
            &self,
            tracker: Arc<Mutex<qlink_media::telemetry::SegmentedLatencyTracker>>,
        ) {
            if let Ok(mut d2d) = self.state.d2d.lock() {
                if let Some(ref mut r) = *d2d {
                    r.latency = Some(tracker.clone());
                    if let Some(ref pres) = r.presenter {
                        pres.set_latency_tracker(tracker);
                    }
                }
            }
        }

        pub fn toggle_sidebar(&self) {
            if let Ok(mut ov) = self.state.interact.lock() {
                ov.sidebar_open = !ov.sidebar_open;
                ov.page = DrawerPage::Main;
                ov.pending_power_confirm = None;
            }
            let h = self.state.hwnd.load(Ordering::Acquire);
            if h != 0 {
                unsafe {
                    let _ = PostMessageW(HWND(h as *mut _), WM_APP_UI_SYNC, WPARAM(0), LPARAM(0));
                }
            }
        }

        pub fn set_vsync(&self, enabled: bool) {
            self.state.vsync_enabled.store(enabled, Ordering::Release);
            if let Ok(d2d) = self.state.d2d.lock() {
                if let Some(ref r) = *d2d {
                    if let Some(ref p) = r.presenter {
                        p.set_vsync(enabled);
                    }
                }
            }
            let h = self.state.hwnd.load(Ordering::Acquire);
            if h != 0 {
                unsafe {
                    let _ = PostMessageW(HWND(h as *mut _), WM_APP_UI_SYNC, WPARAM(0), LPARAM(0));
                }
            }
        }

        pub fn toggle_floating_rail(&self) {
            if let Ok(mut ov) = self.state.interact.lock() {
                ov.last_anim_tick = Instant::now();
                ov.topbar_pinned = !ov.topbar_pinned;
                if !ov.topbar_pinned {
                    ov.sidebar_open = false;
                }
            }
            let h = self.state.hwnd.load(Ordering::Acquire);
            if h != 0 {
                unsafe {
                    let _ = PostMessageW(HWND(h as *mut _), WM_APP_UI_SYNC, WPARAM(0), LPARAM(0));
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

        pub fn clear_frame_for_reconnect(&self, status: impl Into<String>) {
            self.unlock_mouse_if_locked();
            self.state.host_cursor_omitted.store(false, Ordering::Release);
            self.state.hw_cursor_active.store(false, Ordering::Release);
            if let Ok(slot) = self.state.presenter_submit.lock() {
                if let Some(ref pres) = *slot {
                    pres.clear_video();
                }
            }
            if let Ok(mut fb) = self.state.frame.lock() {
                fb.width = 0;
                fb.height = 0;
                fb.gpu_surface = None;
                fb.bgra.clear();
                fb.dirty = false;
            }
            self.state.has_frame.store(false, Ordering::Release);
            self.set_connection_status(status);
        }

        pub fn show_nudge_pill(&self, text: impl Into<String>) {
            if let Ok(mut slot) = self.state.nudge_pill.lock() {
                *slot = Some((text.into(), Instant::now() + Duration::from_secs(12)));
            }
            let h = self.state.hwnd.load(Ordering::Acquire);
            if h != 0 {
                unsafe {
                    let _ = PostMessageW(HWND(h as *mut _), WM_APP_UI_SYNC, WPARAM(0), LPARAM(0));
                }
            }
        }

        pub fn update_ui_state(&self, mut ui: ViewerUiState) {
            if let Ok(mut g) = self.state.ui_state.lock() {
                if ui.vdd_status.is_empty() {
                    ui.vdd_status = g.vdd_status.clone();
                    ui.vdd_backend = g.vdd_backend.clone();
                    ui.vdd_solo_active = g.vdd_solo_active;
                }
                *g = ui;
            }
            let h = self.state.hwnd.load(Ordering::Acquire);
            if h != 0 {
                unsafe {
                    let _ = PostMessageW(HWND(h as *mut _), WM_APP_UI_SYNC, WPARAM(0), LPARAM(0));
                }
            }
        }

        pub fn update_vdd_state(&self, status: String, backend: String, solo_active: bool) {
            if let Ok(mut g) = self.state.ui_state.lock() {
                g.vdd_status = status;
                g.vdd_backend = backend;
                g.vdd_solo_active = solo_active;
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
            if let Ok(mut hc) = self.state.hw_cursor.lock() {
                hc.update_shape(shape);
            }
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

    #[allow(clippy::too_many_arguments)]
    pub fn spawn_viewer_window(
        initial_title: String,
        initial_status: String,
        view_only: bool,
        input_tx: mpsc::Sender<InputEvent>,
        fast_mouse: Arc<FastMouseCoalescer>,
        fast_rel_tx: mpsc::Sender<(i32, i32)>,
        fast_wheel_tx: mpsc::Sender<(i16, i16)>,
        shortcut_tx: mpsc::Sender<ViewerShortcutAction>,
        annotation_tx: mpsc::Sender<qlink_proto::control::AnnotationEvent>,
        keymap: ViewerKeymapConfig,
        shared_d3d11: Option<SharedD3d11Device>,
        latency: Option<Arc<Mutex<qlink_media::telemetry::SegmentedLatencyTracker>>>,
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
                "toggleViewMode" | "toggle_view_mode" => Some(ViewerShortcutAction::ToggleViewMode),
                "toggleMute" | "toggle_mute" => Some(ViewerShortcutAction::ToggleMute),
                "prevScreen" | "prev_screen" => Some(ViewerShortcutAction::PrevScreen),
                "nextScreen" | "next_screen" => Some(ViewerShortcutAction::NextScreen),
                "togglePrivacyScreen" | "toggle_privacy_screen" => Some(ViewerShortcutAction::TogglePrivacyScreen),
                "exitPrivacy" | "exit_privacy" => Some(ViewerShortcutAction::ExitPrivacy),
                "sendCad" | "send_cad" => Some(ViewerShortcutAction::SendCad),
                "toggleNetHud" | "toggle_net_hud" => Some(ViewerShortcutAction::ToggleNetHud),
                "openFiles" | "open_files" => Some(ViewerShortcutAction::OpenFiles),
                "switchWindow" | "switch_window" => Some(ViewerShortcutAction::SwitchWindow),
                "toggleToolbar" | "toggle_toolbar" => Some(ViewerShortcutAction::ToggleToolbar),
                "toggleFab" | "toggle_fab" => Some(ViewerShortcutAction::ToggleFab),
                "toggleAnnotate" | "toggle_annotate" => Some(ViewerShortcutAction::ToggleAnnotate),
                "unlockMouse" | "unlock_mouse" => Some(ViewerShortcutAction::ToggleMouseLock),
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
                gpu_surface: None,
                bgra: Vec::new(),
                dirty: false,
            }),
            title: Mutex::new(initial_title.clone()),
            connect_status: Mutex::new(initial_status),
            nudge_pill: Mutex::new(None),
            has_frame: AtomicBool::new(false),
            dxgi_zero_copy_active: AtomicBool::new(false),
            nv12_shader_active: AtomicBool::new(false),
            ui_state: Mutex::new(initial_ui),
            cursor_shape_id: Mutex::new(0),
            cursor_visible: AtomicBool::new(true),
            host_cursor_omitted: AtomicBool::new(false),
            hw_cursor_active: AtomicBool::new(false),
            hw_cursor: Mutex::new(crate::hw_cursor::win::HwCursorCache::default()),
            raw_input_lock: Mutex::new(crate::hw_cursor::win::RawInputLockGuard::default()),
            mouse_locked: AtomicBool::new(false),
            input_tx,
            fast_mouse,
            fast_rel_tx,
            fast_wheel_tx,
            shortcut_tx,
            annotation_tx,
            annotate_mode: AtomicBool::new(false),
            annotate_stroke_id: std::sync::atomic::AtomicU64::new(0),
            annotate_draw: Mutex::new(AnnotateDrawState::default()),
            keymap,
            local_only_chords,
            fn_chords,
            fullscreen: AtomicBool::new(false),
            vsync_enabled: AtomicBool::new(true),
            saved_rect: Mutex::new(None),
            hwnd: AtomicIsize::new(0),
            started_at: Instant::now(),
            interact: Mutex::new(OverlayInteract::default()),
            presenter_submit: Mutex::new(None),
            d2d: Mutex::new(None),
        });

        let thread_state = state.clone();
        std::thread::Builder::new()
            .name("qlink-viewer-d2d".into())
            .spawn(move || {
                run_message_loop(initial_title, thread_state, shared_d3d11, latency);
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

    fn run_message_loop(
        initial_title: String,
        state: Arc<SharedState>,
        shared_d3d11: Option<SharedD3d11Device>,
        latency: Option<Arc<Mutex<qlink_media::telemetry::SegmentedLatencyTracker>>>,
    ) {
        unsafe {
            let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
            if let Ok(mut g) = state.d2d.lock() {
                *g = D2dRenderer::new(shared_d3d11, latency);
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
            let _ = SetTimer(hwnd, TIMER_ANIM, 8, None);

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
        if pt_in_d2d(ov.topbar_rect, x, y) {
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
            UiHitId::ConnectingExit | UiHitId::ExitSession | UiHitId::NudgeDisconnect => unsafe {
                let _ = PostMessageW(hwnd, WM_CLOSE, WPARAM(0), LPARAM(0));
            },
            UiHitId::NudgeDismiss => {
                if let Ok(mut slot) = state.nudge_pill.lock() {
                    *slot = None;
                }
            }
            UiHitId::FabToggle => {
                let view_only = state.ui_state.lock().map(|u| u.view_only).unwrap_or(false);
                if let Ok(mut ov) = state.interact.lock() {
                    ov.last_anim_tick = Instant::now();
                    if view_only {
                        ov.sidebar_open = true;
                        ov.page = DrawerPage::Main;
                    } else {
                        ov.rail_hidden = false;
                    }
                }
            }
            UiHitId::TopbarTogglePin => {
                if let Ok(mut ov) = state.interact.lock() {
                    ov.last_anim_tick = Instant::now();
                    ov.topbar_pinned = !ov.topbar_pinned;
                    if !ov.topbar_pinned {
                        ov.sidebar_open = false;
                        ov.topbar_hover_until = Instant::now() - Duration::from_secs(1);
                    }
                }
            }
            UiHitId::TopbarHoverHandle => {
                if let Ok(mut ov) = state.interact.lock() {
                    ov.last_anim_tick = Instant::now();
                    ov.topbar_hover_until = Instant::now() + Duration::from_secs(4);
                }
            }
            UiHitId::TopbarOpenQuality => {
                if let Ok(mut ov) = state.interact.lock() {
                    ov.last_anim_tick = Instant::now();
                    if ov.sidebar_open && ov.page == DrawerPage::Quality {
                        ov.sidebar_open = false;
                    } else {
                        ov.sidebar_open = true;
                        ov.page = DrawerPage::Quality;
                        ov.page_anim = 0.0;
                    }
                    ov.pending_power_confirm = None;
                }
            }
            UiHitId::TopbarOpenNetwork => {
                if let Ok(mut ov) = state.interact.lock() {
                    ov.last_anim_tick = Instant::now();
                    if ov.sidebar_open && ov.page == DrawerPage::Network {
                        ov.sidebar_open = false;
                    } else {
                        ov.sidebar_open = true;
                        ov.page = DrawerPage::Network;
                        ov.page_anim = 0.0;
                    }
                    ov.pending_power_confirm = None;
                }
            }
            UiHitId::SelectDisplay(idx) => {
                if let Ok(mut ui) = state.ui_state.lock() {
                    ui.active_display = idx;
                }
                send_sc(ViewerShortcutAction::SwitchDisplay(idx));
            }
            UiHitId::RailToggleDrawer => {
                if let Ok(mut ov) = state.interact.lock() {
                    ov.last_anim_tick = Instant::now();
                    if ov.sidebar_open && ov.page == DrawerPage::Main {
                        ov.sidebar_open = false;
                    } else {
                        ov.sidebar_open = true;
                        ov.page = DrawerPage::Main;
                        ov.page_anim = 0.0;
                    }
                    ov.pending_power_confirm = None;
                }
            }
            UiHitId::RailHide => {
                if let Ok(mut ov) = state.interact.lock() {
                    ov.last_anim_tick = Instant::now();
                    ov.rail_hidden = true;
                    ov.sidebar_open = false;
                    ov.page = DrawerPage::Main;
                    ov.pending_power_confirm = None;
                }
            }
            UiHitId::HudToggleCompact => {
                if let Ok(mut ov) = state.interact.lock() {
                    ov.hud_compact = !ov.hud_compact;
                }
            }
            UiHitId::DrawerBack => {
                if let Ok(mut ov) = state.interact.lock() {
                    ov.last_anim_tick = Instant::now();
                    ov.page = match ov.page {
                        DrawerPage::Network => DrawerPage::More,
                        DrawerPage::PrivacyWallpaper => DrawerPage::Security,
                        _ => DrawerPage::Main,
                    };
                    ov.page_anim = 0.0;
                    ov.pending_power_confirm = None;
                }
            }
            UiHitId::DrawerCollapse => {
                if let Ok(mut ov) = state.interact.lock() {
                    ov.last_anim_tick = Instant::now();
                    ov.sidebar_open = false;
                    ov.page = DrawerPage::Main;
                    ov.pending_power_confirm = None;
                }
            }
            UiHitId::NavQuality => {
                if let Ok(mut ov) = state.interact.lock() {
                    ov.last_anim_tick = Instant::now();
                    ov.page = DrawerPage::Quality;
                    ov.page_anim = 0.0;
                }
            }
            UiHitId::NavScreen => {
                if let Ok(mut ov) = state.interact.lock() {
                    ov.last_anim_tick = Instant::now();
                    ov.page = DrawerPage::Screen;
                    ov.page_anim = 0.0;
                }
            }
            UiHitId::NavPeripherals => {
                if let Ok(mut ov) = state.interact.lock() {
                    ov.last_anim_tick = Instant::now();
                    ov.page = DrawerPage::Peripherals;
                    ov.page_anim = 0.0;
                }
            }
            UiHitId::NavSecurity => {
                if let Ok(mut ov) = state.interact.lock() {
                    ov.last_anim_tick = Instant::now();
                    ov.page = DrawerPage::Security;
                    ov.page_anim = 0.0;
                }
            }
            UiHitId::NavPrivacyWallpaper => {
                if let Ok(mut ov) = state.interact.lock() {
                    ov.last_anim_tick = Instant::now();
                    ov.page = DrawerPage::PrivacyWallpaper;
                    ov.page_anim = 0.0;
                    ov.wp_scroll_y = 0.0;
                }
            }
            UiHitId::NavTools => {
                if let Ok(mut ov) = state.interact.lock() {
                    ov.last_anim_tick = Instant::now();
                    ov.page = DrawerPage::Tools;
                    ov.page_anim = 0.0;
                }
            }
            UiHitId::NavMore => {
                if let Ok(mut ov) = state.interact.lock() {
                    ov.last_anim_tick = Instant::now();
                    ov.page = DrawerPage::More;
                    ov.page_anim = 0.0;
                }
            }
            UiHitId::NavSystemActions => {
                if let Ok(mut ov) = state.interact.lock() {
                    ov.last_anim_tick = Instant::now();
                    ov.page = DrawerPage::SystemActions;
                    ov.page_anim = 0.0;
                }
            }
            UiHitId::NavNetwork => {
                if let Ok(mut ov) = state.interact.lock() {
                    ov.last_anim_tick = Instant::now();
                    ov.page = DrawerPage::Network;
                    ov.page_anim = 0.0;
                }
            }
            UiHitId::ToggleFullscreen => {
                toggle_fullscreen(hwnd, state);
            }
            UiHitId::ToggleScaleFill => {
                let next_fill = if let Ok(mut ov) = state.interact.lock() {
                    ov.scale_fill = !ov.scale_fill;
                    ov.scale_fill
                } else {
                    false
                };
                if let Ok(d2d) = state.d2d.lock() {
                    if let Some(ref r) = *d2d {
                        if let Some(ref pres) = r.presenter {
                            pres.set_scale_fill(next_fill);
                        }
                    }
                }
            }
            UiHitId::Scale100 => send_sc(ViewerShortcutAction::SetScale100),
            UiHitId::Scale85 => send_sc(ViewerShortcutAction::SetScale85),
            UiHitId::Scale75 => send_sc(ViewerShortcutAction::SetScale75),
            UiHitId::Scale50 => send_sc(ViewerShortcutAction::SetScale50),
            UiHitId::ToggleViewMode => send_sc(ViewerShortcutAction::ToggleViewMode),
            UiHitId::ToggleMute => send_sc(ViewerShortcutAction::ToggleMute),
            UiHitId::ToggleHostMute => send_sc(ViewerShortcutAction::ToggleHostMute),
            UiHitId::ToggleLockOnDisconnect => send_sc(ViewerShortcutAction::ToggleLockOnDisconnect),
            UiHitId::ToggleMic => send_sc(ViewerShortcutAction::ToggleMic),
            UiHitId::NextScreen => send_sc(ViewerShortcutAction::NextScreen),
            UiHitId::PrevScreen => send_sc(ViewerShortcutAction::PrevScreen),
            UiHitId::VddCreateExtend => send_sc(ViewerShortcutAction::CreateVirtualDisplayExtend),
            UiHitId::VddCreateSolo => send_sc(ViewerShortcutAction::CreateVirtualDisplaySolo),
            UiHitId::VddDestroyAll => send_sc(ViewerShortcutAction::DestroyVirtualDisplay),
            UiHitId::ToggleClipboard => send_sc(ViewerShortcutAction::ToggleClipboard),
            UiHitId::ToggleNetHud => send_sc(ViewerShortcutAction::ToggleNetHud),
            UiHitId::ToggleAutoTest => send_sc(ViewerShortcutAction::ToggleAutoTest),
            UiHitId::TogglePrivacy => send_sc(ViewerShortcutAction::TogglePrivacyScreen),
            UiHitId::SelectPrivacyWallpaper(idx) => {
                if let Some(meta) = qlink_advanced::privacy_wallpapers::PRIVACY_WALLPAPERS.get(idx) {
                    if let Ok(mut ui) = state.ui_state.lock() {
                        ui.privacy_wallpaper = meta.id.to_string();
                        ui.privacy_active = true;
                    }
                    send_sc(ViewerShortcutAction::SelectPrivacyWallpaper(meta.id));
                }
            }
            UiHitId::ColorStandard => send_sc(ViewerShortcutAction::SetColorStandard),
            UiHitId::ColorTrue444 => send_sc(ViewerShortcutAction::SetColorTrue444),
            UiHitId::ToggleRelayAssist => send_sc(ViewerShortcutAction::ToggleRelayAssist),
            UiHitId::OpenFiles => send_sc(ViewerShortcutAction::OpenFiles),
            UiHitId::LaunchExplorer => send_sc(ViewerShortcutAction::LaunchExplorer),
            UiHitId::LaunchNotepad => send_sc(ViewerShortcutAction::LaunchNotepad),
            UiHitId::LaunchCalc => send_sc(ViewerShortcutAction::LaunchCalc),
            UiHitId::LaunchSettings => send_sc(ViewerShortcutAction::LaunchSettings),
            UiHitId::RequestIdr => send_sc(ViewerShortcutAction::RequestIdr),
            UiHitId::QualityAuto => {
                if let Ok(mut ui) = state.ui_state.lock() { ui.quality_idx = 0; ui.scale_pct = 100; }
                send_sc(ViewerShortcutAction::SetQualityAuto);
            }
            UiHitId::QualitySmooth => {
                if let Ok(mut ui) = state.ui_state.lock() { ui.quality_idx = 1; ui.scale_pct = 75; }
                send_sc(ViewerShortcutAction::SetQualitySmooth);
            }
            UiHitId::QualityHd => {
                if let Ok(mut ui) = state.ui_state.lock() { ui.quality_idx = 2; ui.scale_pct = 100; }
                send_sc(ViewerShortcutAction::SetQualityHd);
            }
            UiHitId::QualityUhd => {
                if let Ok(mut ui) = state.ui_state.lock() { ui.quality_idx = 3; ui.scale_pct = 100; }
                send_sc(ViewerShortcutAction::SetQualityUhd);
            }
            UiHitId::QualityOriginal => {
                if let Ok(mut ui) = state.ui_state.lock() { ui.quality_idx = 4; ui.scale_pct = 100; }
                send_sc(ViewerShortcutAction::SetQualityOriginal);
            }
            UiHitId::Quality4k => {
                if let Ok(mut ui) = state.ui_state.lock() { ui.quality_idx = 5; ui.scale_pct = 100; }
                send_sc(ViewerShortcutAction::SetQuality4k);
            }
            UiHitId::ToggleVsync => {
                let next = !state.vsync_enabled.load(Ordering::Acquire);
                state.vsync_enabled.store(next, Ordering::Release);
                if let Ok(d2d) = state.d2d.lock() {
                    if let Some(ref r) = *d2d {
                        if let Some(ref p) = r.presenter {
                            p.set_vsync(next);
                        }
                    }
                }
            }
            UiHitId::ToggleAnnotate => send_sc(ViewerShortcutAction::ToggleAnnotate),
            UiHitId::ClearAnnotations => {
                if let Ok(mut ann) = state.annotate_draw.lock() {
                    ann.drawing = false;
                    ann.current_pts.clear();
                    ann.sent_len = 0;
                    ann.recent_strokes.clear();
                }
                let disp = state.ui_state.lock().map(|u| u.active_display).unwrap_or(0);
                let _ = state.annotation_tx.try_send(qlink_proto::control::AnnotationEvent {
                    op: qlink_proto::control::AnnotationOp::ClearSender as i32,
                    sender_id: String::new(),
                    sender_name: String::new(),
                    display_index: disp,
                    stroke_id: 0,
                    color_argb: 0,
                    thickness: 0.0,
                    ttl_ms: 0,
                    points: Vec::new(),
                });
            }
            UiHitId::ToggleMouseLock => unsafe {
                let _ = PostMessageW(hwnd, WM_APP_TOGGLE_LOCK, WPARAM(0), LPARAM(0));
            },
            UiHitId::Fps30 => {
                if let Ok(mut ui) = state.ui_state.lock() { ui.target_fps = 30; }
                send_sc(ViewerShortcutAction::SetFps30);
            }
            UiHitId::Fps60 => {
                if let Ok(mut ui) = state.ui_state.lock() { ui.target_fps = 60; }
                send_sc(ViewerShortcutAction::SetFps60);
            }
            UiHitId::Fps90 => {
                if let Ok(mut ui) = state.ui_state.lock() { ui.target_fps = 90; }
                send_sc(ViewerShortcutAction::SetFps90);
            }
            UiHitId::Fps120 => {
                if let Ok(mut ui) = state.ui_state.lock() { ui.target_fps = 120; }
                send_sc(ViewerShortcutAction::SetFps120);
            }
            UiHitId::Fps144 => {
                if let Ok(mut ui) = state.ui_state.lock() { ui.target_fps = 144; }
                send_sc(ViewerShortcutAction::SetFps144);
            }
            UiHitId::FpsUnlimited => {
                if let Ok(mut ui) = state.ui_state.lock() { ui.target_fps = qlink_proto::quality::UNLIMITED_FPS; }
                send_sc(ViewerShortcutAction::SetFpsUnlimited);
            }
            UiHitId::ShowAllWindows => send_sc(ViewerShortcutAction::ShowAllWindows),
            UiHitId::ShowDesktop => send_sc(ViewerShortcutAction::ShowDesktop),
            UiHitId::TaskManager => send_sc(ViewerShortcutAction::OpenTaskManager),
            UiHitId::SendCad => send_sc(ViewerShortcutAction::SendCad),
            UiHitId::SwitchWindow => send_sc(ViewerShortcutAction::SwitchWindow),
            UiHitId::LockWorkstation => send_sc(ViewerShortcutAction::LockWorkstation),
            UiHitId::RebootHost | UiHitId::ShutdownHost => {
                let mut confirmed = false;
                if let Ok(mut ov) = state.interact.lock() {
                    let now = Instant::now();
                    if let Some((prev_id, exp)) = ov.pending_power_confirm {
                        if prev_id == id && now < exp {
                            confirmed = true;
                            ov.pending_power_confirm = None;
                        } else {
                            ov.pending_power_confirm = Some((id, now + Duration::from_secs(5)));
                        }
                    } else {
                        ov.pending_power_confirm = Some((id, now + Duration::from_secs(5)));
                    }
                }
                if confirmed {
                    send_sc(if id == UiHitId::RebootHost {
                        ViewerShortcutAction::RebootHost
                    } else {
                        ViewerShortcutAction::ShutdownHost
                    });
                }
            }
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
        rt: &ID2D1RenderTarget,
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
        rt: &ID2D1RenderTarget,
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
        rt: &ID2D1RenderTarget,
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
        rt: &ID2D1RenderTarget,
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
        rt: &ID2D1RenderTarget,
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
        rt: &ID2D1RenderTarget,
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
        rt: &ID2D1RenderTarget,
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
        rt: &ID2D1RenderTarget,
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
                if let Ok(mut ps_slot) = state.presenter_submit.lock() {
                    *ps_slot = None;
                }
                let _ = EndPaint(hwnd, &ps);
                return;
            }
            if let Ok(mut ps_slot) = state.presenter_submit.lock() {
                let next_handle = renderer.presenter.as_ref().map(|p| p.submit_handle());
                let replaced = match (&*ps_slot, &next_handle) {
                    (None, Some(_)) | (Some(_), None) => {
                        *ps_slot = next_handle;
                        true
                    }
                    (Some(cur), Some(_)) if !cur.is_active() => {
                        *ps_slot = next_handle;
                        true
                    }
                    _ => false,
                };
                if replaced {
                    if let Some(ref p) = renderer.presenter {
                        p.set_vsync(state.vsync_enabled.load(Ordering::Acquire));
                    }
                }
            }
            let dxgi_zc = renderer.is_dxgi_zero_copy();
            let nv12_shader = renderer.is_nv12_shader_presenter();
            state.dxgi_zero_copy_active.store(dxgi_zc, Ordering::Release);
            state.nv12_shader_active.store(nv12_shader, Ordering::Release);
            renderer.ensure_fonts(s);
            let need_wp_thumbs = state
                .interact
                .lock()
                .map(|ov| ov.sidebar_open && ov.page == DrawerPage::PrivacyWallpaper)
                .unwrap_or(false);
            if need_wp_thumbs {
                renderer.ensure_wallpaper_thumbs();
            }
            let wp_thumbs = if need_wp_thumbs {
                renderer.wp_thumb_bmps.clone()
            } else {
                Vec::new()
            };

            // Zero-contention frame swap:
            // - When Dedicated D3D11 Single-Pass Presenter is active (`nv12_shader == true`), video
            //   frames bypass WM_PAINT completely (submitted straight to the MMCSS Present thread!),
            //   so `paint_window` paints ONLY the cached offscreen transparent UI layer! (R2)
            // - On legacy D2D fallback, upload/bind video surface directly to D2D.
            let mut has_video = false;
            let mut fw = 0u32;
            let mut fh = 0u32;
            let mut gpu_surf_to_bind: Option<GpuDecodedSurface> = None;
            let mut upload_buf: Option<Vec<u8>> = None;
            if let Ok(mut fb) = state.frame.lock() {
                fw = fb.width;
                fh = fb.height;
                has_video = state.has_frame.load(Ordering::Acquire)
                    && fw > 0
                    && fh > 0
                    && (nv12_shader
                        || fb.gpu_surface.is_some()
                        || !fb.bgra.is_empty()
                        || renderer.has_video_bitmap());
                if !nv12_shader && fb.dirty && fw > 0 && fh > 0 {
                    if let Some(ref surf) = fb.gpu_surface {
                        gpu_surf_to_bind = Some(surf.clone());
                        fb.dirty = false;
                    } else if !fb.bgra.is_empty() {
                        upload_buf = Some(std::mem::take(&mut fb.bgra));
                        fb.dirty = false;
                    }
                }
            }
            if let Some(ref surf) = gpu_surf_to_bind {
                let _ = renderer.bind_gpu_surface(surf);
            } else if let Some(bgra) = upload_buf {
                renderer.upload_video_frame(fw, fh, &bgra);
                // Return buffer to slot if no newer frame arrived, preserving zero-alloc recycling!
                if let Ok(mut fb) = state.frame.lock() {
                    if fb.bgra.capacity() == 0 && fb.gpu_surface.is_none() {
                        fb.bgra = bgra;
                    }
                }
            }
            let (live_w, live_h) = if fw > 0 && fh > 0 {
                (fw, fh)
            } else {
                let u = state.ui_state.lock().map(|g| (g.res_w, g.res_h)).unwrap_or((0, 0));
                u
            };

            let ui = state.ui_state.lock().map(|g| g.clone()).unwrap_or_default();
            let is_fs = state.fullscreen.load(Ordering::Relaxed);
            let elapsed_sec = state.started_at.elapsed().as_secs_f32();
            let shape_id_host = state.cursor_shape_id.lock().map(|g| *g).unwrap_or(0);
            let status_txt = state
                .connect_status
                .lock()
                .map(|g| g.clone())
                .unwrap_or_else(|_| "正在连接服务器...".into());

            // In Single-Pass Presenter mode, serialize D2D commands strictly against the Present thread's
            // shared D3D11 Immediate Context (eliminating GPU state corruption, missing icon strokes & flicker!),
            // then bind the offscreen transparent UI texture as D2D target.
            let _d3d_ctx_guard = if nv12_shader {
                renderer.presenter.as_ref().map(|p| p.lock_d3d_context())
            } else {
                None
            };
            if nv12_shader {
                let bound = match (&renderer.presenter, &renderer.d2d_dc) {
                    (Some(pres), Some(dc)) => pres.begin_offscreen_ui_paint(dc),
                    _ => false,
                };
                if !bound {
                    drop(_d3d_ctx_guard);
                    let _ = EndPaint(hwnd, &ps);
                    return;
                }
            }

            let (Some(rt), Some(brush)) = (renderer.render_target(), renderer.brush.clone()) else {
                let _ = EndPaint(hwnd, &ps);
                return;
            };
            let factory = renderer.factory.clone();
            let st_ref = renderer.round_stroke.as_ref();
            let Some(ref fonts) = renderer.fonts else {
                let _ = EndPaint(hwnd, &ps);
                return;
            };

            rt.BeginDraw();
            // Offscreen UI texture clears to transparent (alpha=0) when video is active so video shows cleanly underneath!
            if nv12_shader && has_video {
                rt.Clear(Some(&rgba(0, 0, 0, 0.0)));
            } else {
                rt.Clear(Some(&rgba(0, 0, 0, 1.0)));
            }

            let mut ov = state.interact.lock().unwrap_or_else(|e| e.into_inner());
            ov.hit_boxes.clear();
            ov.sidebar_rect = d2d_rect(0.0, 0.0, 0.0, 0.0);
            ov.rail_rect = d2d_rect(0.0, 0.0, 0.0, 0.0);
            ov.topbar_rect = d2d_rect(0.0, 0.0, 0.0, 0.0);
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
                // When Dedicated Single-Pass D3D11 Presenter is active, video + Lanczos + CAS
                // are rendered directly by the MMCSS Presentation Thread (zero D2D video draw here!).
                if !nv12_shader {
                let vr = compute_video_rect(cw, ch, fw, fh, ov.scale_fill);
                let active_bmp: Option<ID2D1Bitmap> = renderer
                    .active_gpu_bmp
                    .as_ref()
                    .and_then(|b| b.cast::<ID2D1Bitmap>().ok())
                    .or_else(|| renderer.video_bmp.clone());
                if let Some(ref bmp) = active_bmp {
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
                }

                // ==================== 1b. Zero-Latency Local Annotation Ink Preview ====================
                // Renders active + just-finished strokes locally at 0ms while incremental deltas stream
                // cleanly to the Host physical overlay at ~33Hz without stalling DWM/DXGI!
                let local_ann_snap: Vec<Vec<(f32, f32)>> = state
                    .annotate_draw
                    .lock()
                    .map(|mut ann| {
                        let now = Instant::now();
                        ann.recent_strokes
                            .retain(|(_, ts)| now.saturating_duration_since(*ts) < ANN_LOCAL_BRIDGE_TTL);
                        let mut out: Vec<Vec<(f32, f32)>> =
                            ann.recent_strokes.iter().map(|(pts, _)| pts.clone()).collect();
                        if !ann.current_pts.is_empty() {
                            out.push(ann.current_pts.clone());
                        }
                        out
                    })
                    .unwrap_or_default();
                if !local_ann_snap.is_empty() {
                    let vr = compute_video_rect(cw, ch, fw, fh, ov.scale_fill);
                    let vw_f = (vr.right - vr.left).max(1.0);
                    let vh_f = (vr.bottom - vr.top).max(1.0);
                    let stroke_col = rgba(255, 59, 92, 0.96);
                    let stroke_w = (4.0 * s).clamp(2.5, 8.0);
                    let mut screen_pts: Vec<(f32, f32)> = Vec::new();
                    for pts in &local_ann_snap {
                        screen_pts.clear();
                        screen_pts.extend(
                            pts.iter()
                                .map(|&(nx, ny)| (vr.left + nx * vw_f, vr.top + ny * vh_f)),
                        );
                        if screen_pts.len() == 1 {
                            let (px, py) = screen_pts[0];
                            brush.SetColor(&stroke_col);
                            rt.FillEllipse(
                                &D2D1_ELLIPSE {
                                    point: d2d_pt(px, py),
                                    radiusX: stroke_w * 0.5,
                                    radiusY: stroke_w * 0.5,
                                },
                                &brush,
                            );
                        } else if screen_pts.len() >= 2 {
                            draw_poly(
                                &factory,
                                &rt,
                                &brush,
                                st_ref,
                                &screen_pts,
                                false,
                                None,
                                Some((stroke_col, stroke_w)),
                            );
                        }
                    }
                }

                // ==================== 2. UU-Style Top Bar & Virtual Screen Switcher ====================
                // Replaces the old clipped top-left HUD, mid-right floating vertical dock, and
                // intrusive toast popups with a sleek, spring-animated top session bar featuring
                // direct monitor/virtual-screen switching, inline telemetry, and quality/FPS controls!
                let margin = 10.0 * s;
                let _ = ov.advance_animations(ui.view_only);
                let bar_ease = ease_out_quint(ov.topbar_anim);
                let sb_ease = ease_out_quint(ov.sidebar_anim);
                let page_ease = ease_out_quint(ov.page_anim);
                let sidebar_open_now = ov.sidebar_open;
                let draw_sidebar_now = ov.sidebar_open || sb_ease > 0.01;
                let bar_hovered = ov.hovered;

                let bar_h = 38.0 * s;
                let bar_y_open = 8.0 * s;
                let bar_y = bar_y_open - (1.0 - bar_ease) * (bar_h + 14.0 * s);
                let topbar_bottom = bar_y + bar_h;

                // Collapsed auto-hide hover tab at top center (only when unpinned & collapsed)
                let handle_vis = (1.0 - bar_ease).clamp(0.0, 1.0);
                if handle_vis > 0.02 {
                    let hw = 104.0 * s;
                    let hh = 7.0 * s;
                    let hx = (cw - hw) * 0.5;
                    let hy = 3.0 * s;
                    let hrc = d2d_rect(hx, hy, hx + hw, hy + hh);
                    let hov = bar_hovered == UiHitId::TopbarHoverHandle;
                    fill_rrect(
                        &rt,
                        &brush,
                        hrc,
                        hh * 0.5,
                        if hov { rgba(48, 134, 255, 0.92 * handle_vis) } else { rgba(22, 26, 36, 0.78 * handle_vis) },
                    );
                    stroke_rrect(&rt, &brush, hrc, hh * 0.5, rgba(255, 255, 255, 0.24 * handle_vis), 0.8 * s);
                    if !ov.topbar_should_show() {
                        let hit_rc = d2d_rect(hx - 14.0 * s, 0.0, hx + hw + 14.0 * s, 18.0 * s);
                        ov.hit_boxes.push(HitBox { rect: hit_rc, id: UiHitId::TopbarHoverHandle });
                    }
                }

                // Expanded UU-Style Top Bar
                if bar_ease > 0.01 {
                    let pad_x = 8.0 * s;
                    let item_h = 26.0 * s;
                    let item_y = bar_y + (bar_h - item_h) * 0.5;
                    let gap = 4.0 * s;
                    let div_w = 9.0 * s;

                    let disp_cnt = ui.display_count.clamp(1, 4);
                    let disp_tab_w = 46.0 * s;
                    let vdd_active = ui.vdd_status == "active";
                    let vdd_ext_w = 56.0 * s;
                    let vdd_solo_w = 64.0 * s;
                    let vdd_off_w = if vdd_active { 52.0 * s } else { 0.0 };

                    let q_short = match ui.quality_idx {
                        1 => "流畅",
                        2 => "高清",
                        3 => "超清",
                        4 => "原画",
                        5 => "4K",
                        _ => "自动",
                    };
                    let fps_short = if ui.target_fps >= qlink_proto::quality::UNLIMITED_FPS {
                        "无限制".to_string()
                    } else {
                        format!("{}Hz", ui.target_fps)
                    };
                    let q_chip_txt = format!("{}·{}", q_short, fps_short);
                    let q_chip_w = (q_chip_txt.chars().count() as f32 * 7.8 + 22.0).max(84.0) * s;

                    let rate_txt = if ui.mbps >= 1.0 {
                        format!("{:.1}M", ui.mbps)
                    } else {
                        format!("{:.0}K", (ui.mbps * 1000.0).max(0.0))
                    };
                    let net_txt = if ui.is_relay_only {
                        format!("中转 {:.0}ms · {:.0}fps", ui.rtt_ms, ui.fps)
                    } else {
                        format!("{:.0}ms · {:.0}fps · {}", ui.rtt_ms, ui.fps, rate_txt)
                    };
                    let net_chip_w = (net_txt.chars().count() as f32 * 6.5 + 24.0).max(122.0) * s;

                    let icon_btn_w = 28.0 * s;
                    let right_btns = if ui.view_only { 5 } else { 7 };

                    let screen_group_w = if ui.view_only {
                        0.0
                    } else {
                        disp_cnt as f32 * (disp_tab_w + gap)
                            + vdd_ext_w + gap
                            + vdd_solo_w
                            + if vdd_active { gap + vdd_off_w } else { 0.0 }
                            + div_w
                    };
                    let total_w = (pad_x * 2.0
                        + screen_group_w
                        + net_chip_w + gap
                        + q_chip_w
                        + div_w
                        + right_btns as f32 * icon_btn_w + (right_btns - 1) as f32 * gap)
                        .min((cw - 24.0 * s).max(320.0 * s));

                    let bar_l = ((cw - total_w) * 0.5).max(12.0 * s);
                    let bar_rc = d2d_rect(bar_l, bar_y, bar_l + total_w, bar_y + bar_h);
                    if bar_ease > 0.5 {
                        ov.topbar_rect = bar_rc;
                    }

                    // Soft elevation shadow + translucent glass pill
                    fill_rrect(
                        &rt,
                        &brush,
                        d2d_rect(bar_rc.left - 2.0 * s, bar_rc.top + 3.0 * s, bar_rc.right + 2.0 * s, bar_rc.bottom + 6.0 * s),
                        14.0 * s,
                        rgba(0, 0, 0, 0.36 * bar_ease),
                    );
                    fill_rrect(&rt, &brush, bar_rc, 12.0 * s, rgba(16, 19, 27, 0.90 * bar_ease));
                    stroke_rrect(&rt, &brush, bar_rc, 12.0 * s, rgba(255, 255, 255, 0.14 * bar_ease), 1.0 * s);

                    let mut cx = bar_rc.left + pad_x;
                    let bar_r_limit = bar_rc.right - pad_x;
                    let draw_div = |x: f32| {
                        brush.SetColor(&rgba(255, 255, 255, 0.11 * bar_ease));
                        rt.DrawLine(d2d_pt(x, bar_y + 9.0 * s), d2d_pt(x, bar_y + bar_h - 9.0 * s), &brush, 0.9 * s, None);
                    };

                    // Segment 1: UU-style Monitor & Virtual Screen Switcher Tabs
                    if !ui.view_only {
                        for d_idx in 0..disp_cnt {
                            if cx + disp_tab_w > bar_r_limit { break; }
                            let trc = d2d_rect(cx, item_y, cx + disp_tab_w, item_y + item_h);
                            let active = ui.active_display == d_idx;
                            let id = UiHitId::SelectDisplay(d_idx);
                            let hov = bar_hovered == id;
                            if active {
                                fill_rrect(&rt, &brush, trc, 7.0 * s, rgba(10, 132, 255, 0.92 * bar_ease));
                            } else if hov {
                                fill_rrect(&rt, &brush, trc, 7.0 * s, rgba(255, 255, 255, 0.11 * bar_ease));
                            } else {
                                fill_rrect(&rt, &brush, trc, 7.0 * s, rgba(255, 255, 255, 0.05 * bar_ease));
                            }
                            let lbl = format!("屏{}", d_idx + 1);
                            draw_text(
                                &rt,
                                &brush,
                                if active { &fonts.body_bold } else { &fonts.sub },
                                &lbl,
                                trc,
                                if active { rgba(255, 255, 255, bar_ease) } else { rgba(226, 232, 244, 0.90 * bar_ease) },
                                DWRITE_TEXT_ALIGNMENT_CENTER,
                            );
                            if bar_ease > 0.5 {
                                ov.hit_boxes.push(HitBox { rect: trc, id });
                            }
                            cx += disp_tab_w + gap;
                        }

                        // + 虚屏 (Extend Virtual Super Display)
                        if cx + vdd_ext_w <= bar_r_limit {
                            let vrc = d2d_rect(cx, item_y, cx + vdd_ext_w, item_y + item_h);
                            let hov = bar_hovered == UiHitId::VddCreateExtend;
                            fill_rrect(
                                &rt,
                                &brush,
                                vrc,
                                7.0 * s,
                                if hov { rgba(10, 132, 255, 0.30 * bar_ease) } else { rgba(255, 255, 255, 0.06 * bar_ease) },
                            );
                            stroke_rrect(&rt, &brush, vrc, 7.0 * s, rgba(96, 172, 255, if hov { 0.70 } else { 0.30 } * bar_ease), 0.8 * s);
                            draw_text(&rt, &brush, &fonts.sub, "+ 虚屏", vrc, rgba(154, 206, 255, 0.96 * bar_ease), DWRITE_TEXT_ALIGNMENT_CENTER);
                            if bar_ease > 0.5 {
                                ov.hit_boxes.push(HitBox { rect: vrc, id: UiHitId::VddCreateExtend });
                            }
                            cx += vdd_ext_w + gap;
                        }

                        // 独占熄屏 (Solo Virtual Display)
                        if cx + vdd_solo_w <= bar_r_limit {
                            let src = d2d_rect(cx, item_y, cx + vdd_solo_w, item_y + item_h);
                            let hov = bar_hovered == UiHitId::VddCreateSolo;
                            let active = ui.vdd_solo_active;
                            fill_rrect(
                                &rt,
                                &brush,
                                src,
                                7.0 * s,
                                if active {
                                    rgba(10, 132, 255, 0.90 * bar_ease)
                                } else if hov {
                                    rgba(255, 255, 255, 0.12 * bar_ease)
                                } else {
                                    rgba(255, 255, 255, 0.05 * bar_ease)
                                },
                            );
                            draw_text(
                                &rt,
                                &brush,
                                if active { &fonts.body_bold } else { &fonts.sub },
                                "独占熄屏",
                                src,
                                if active { rgba(255, 255, 255, bar_ease) } else { rgba(226, 232, 244, 0.90 * bar_ease) },
                                DWRITE_TEXT_ALIGNMENT_CENTER,
                            );
                            if bar_ease > 0.5 {
                                ov.hit_boxes.push(HitBox { rect: src, id: UiHitId::VddCreateSolo });
                            }
                            cx += vdd_solo_w + gap;
                        }

                        // 关虚屏 (Destroy VDD — only shown when active)
                        if vdd_active && cx + vdd_off_w <= bar_r_limit {
                            let drc = d2d_rect(cx, item_y, cx + vdd_off_w, item_y + item_h);
                            let hov = bar_hovered == UiHitId::VddDestroyAll;
                            fill_rrect(
                                &rt,
                                &brush,
                                drc,
                                7.0 * s,
                                if hov { rgba(239, 68, 68, 0.36 * bar_ease) } else { rgba(239, 68, 68, 0.16 * bar_ease) },
                            );
                            draw_text(&rt, &brush, &fonts.sub, "关虚屏", drc, rgba(255, 148, 142, 0.96 * bar_ease), DWRITE_TEXT_ALIGNMENT_CENTER);
                            if bar_ease > 0.5 {
                                ov.hit_boxes.push(HitBox { rect: drc, id: UiHitId::VddDestroyAll });
                            }
                            cx += vdd_off_w + gap;
                        }

                        draw_div(cx + (div_w - gap) * 0.5);
                        cx += div_w - gap;
                    }

                    // Segment 2: Inline Live Telemetry Chip + Quality/FPS Chip
                    if cx + net_chip_w <= bar_r_limit {
                        let nrc = d2d_rect(cx, item_y, cx + net_chip_w, item_y + item_h);
                        let net_active = sidebar_open_now && ov.page == DrawerPage::Network;
                        let hov = bar_hovered == UiHitId::TopbarOpenNetwork;
                        fill_rrect(
                            &rt,
                            &brush,
                            nrc,
                            7.0 * s,
                            if ui.is_relay_only {
                                rgba(255, 159, 10, if hov { 0.28 } else { 0.18 } * bar_ease)
                            } else if net_active {
                                rgba(10, 132, 255, 0.24 * bar_ease)
                            } else if hov {
                                rgba(255, 255, 255, 0.10 * bar_ease)
                            } else {
                                rgba(255, 255, 255, 0.04 * bar_ease)
                            },
                        );
                        let dot_col = if ui.is_relay_only {
                            rgba(255, 180, 0, bar_ease)
                        } else if ui.rtt_ms < 20.0 {
                            rgba(48, 209, 88, bar_ease)
                        } else if ui.rtt_ms < 65.0 {
                            rgba(100, 210, 255, bar_ease)
                        } else {
                            rgba(255, 159, 10, bar_ease)
                        };
                        brush.SetColor(&dot_col);
                        rt.FillEllipse(
                            &D2D1_ELLIPSE {
                                point: d2d_pt(nrc.left + 9.0 * s, nrc.top + item_h * 0.5),
                                radiusX: 3.1 * s,
                                radiusY: 3.1 * s,
                            },
                            &brush,
                        );
                        draw_text(
                            &rt,
                            &brush,
                            &fonts.mono,
                            &net_txt,
                            d2d_rect(nrc.left + 16.0 * s, nrc.top, nrc.right - 5.0 * s, nrc.bottom),
                            if ui.is_relay_only { rgba(255, 214, 10, bar_ease) } else { rgba(235, 240, 250, 0.92 * bar_ease) },
                            DWRITE_TEXT_ALIGNMENT_LEADING,
                        );
                        if bar_ease > 0.5 {
                            ov.hit_boxes.push(HitBox { rect: nrc, id: UiHitId::TopbarOpenNetwork });
                        }
                        cx += net_chip_w + gap;
                    }

                    if cx + q_chip_w <= bar_r_limit {
                        let qrc = d2d_rect(cx, item_y, cx + q_chip_w, item_y + item_h);
                        let q_active = sidebar_open_now && ov.page == DrawerPage::Quality;
                        let hov = bar_hovered == UiHitId::TopbarOpenQuality;
                        fill_rrect(
                            &rt,
                            &brush,
                            qrc,
                            7.0 * s,
                            if q_active {
                                rgba(10, 132, 255, 0.90 * bar_ease)
                            } else if hov {
                                rgba(255, 255, 255, 0.12 * bar_ease)
                            } else {
                                rgba(255, 255, 255, 0.06 * bar_ease)
                            },
                        );
                        draw_text(
                            &rt,
                            &brush,
                            if q_active { &fonts.body_bold } else { &fonts.sub },
                            &q_chip_txt,
                            qrc,
                            if q_active { rgba(255, 255, 255, bar_ease) } else { rgba(240, 244, 252, 0.95 * bar_ease) },
                            DWRITE_TEXT_ALIGNMENT_CENTER,
                        );
                        if bar_ease > 0.5 {
                            ov.hit_boxes.push(HitBox { rect: qrc, id: UiHitId::TopbarOpenQuality });
                        }
                        cx += q_chip_w + gap;
                    }

                    draw_div(cx + (div_w - gap) * 0.5);
                    cx += div_w - gap;

                    // Segment 3: Quick Action Icon Buttons (Mute, Files, Privacy, Fullscreen, More, Pin, Exit)
                    let mut icon_list: Vec<(UiHitId, IconKind, bool, bool)> = vec![
                        (UiHitId::ToggleMute, if ui.muted { IconKind::SpeakerOff } else { IconKind::SpeakerOn }, !ui.muted, false),
                    ];
                    if !ui.view_only {
                        icon_list.push((UiHitId::OpenFiles, IconKind::Folder, false, false));
                        icon_list.push((UiHitId::TogglePrivacy, IconKind::Shield, ui.privacy_active, false));
                    }
                    icon_list.push((UiHitId::ToggleFullscreen, IconKind::Fullscreen, is_fs, false));
                    icon_list.push((UiHitId::RailToggleDrawer, IconKind::Sliders, sidebar_open_now && ov.page == DrawerPage::Main, false));
                    icon_list.push((UiHitId::TopbarTogglePin, IconKind::Minimize, !ov.topbar_pinned, false));
                    icon_list.push((UiHitId::ExitSession, IconKind::Power, false, true));

                    for (id, ic, active, danger) in icon_list {
                        if cx + icon_btn_w > bar_r_limit + 2.0 * s { break; }
                        let brc = d2d_rect(cx, item_y, cx + icon_btn_w, item_y + item_h);
                        let hov = bar_hovered == id;
                        let bg = if danger && hov {
                            rgba(225, 52, 52, 0.90 * bar_ease)
                        } else if active {
                            rgba(10, 132, 255, if hov { 0.36 } else { 0.24 } * bar_ease)
                        } else if hov {
                            rgba(255, 255, 255, 0.12 * bar_ease)
                        } else {
                            rgba(0, 0, 0, 0.0)
                        };
                        if bg.a > 0.005 {
                            fill_rrect(&rt, &brush, brc, 7.0 * s, bg);
                        }
                        let col = if danger && hov {
                            rgba(255, 255, 255, bar_ease)
                        } else if danger {
                            rgba(255, 96, 92, 0.95 * bar_ease)
                        } else if active {
                            rgba(100, 182, 255, bar_ease)
                        } else {
                            rgba(232, 238, 248, 0.92 * bar_ease)
                        };
                        draw_vector_icon(
                            &factory,
                            &rt,
                            &brush,
                            st_ref,
                            ic,
                            (brc.left + brc.right) * 0.5,
                            (brc.top + brc.bottom) * 0.5,
                            14.0 * s,
                            col,
                        );
                        if bar_ease > 0.5 {
                            ov.hit_boxes.push(HitBox { rect: brc, id });
                        }
                        cx += icon_btn_w + gap;
                    }
                }

                // ==================== 2a. Watch-Only / Screen Annotation Quick Pill ====================
                let annotate_active_now = state.annotate_mode.load(Ordering::Acquire);
                if (ui.view_only || annotate_active_now) && !ov.sidebar_open {
                    let pill_h = 30.0 * s;
                    let pill_y = 12.0 * s;
                    let mut right_edge = cw - 14.0 * s;
                    if annotate_active_now {
                        let clr_w = 74.0 * s;
                        let clr_rc = d2d_rect(right_edge - clr_w, pill_y, right_edge, pill_y + pill_h);
                        fill_rrect(
                            &rt,
                            &brush,
                            clr_rc,
                            pill_h * 0.5,
                            if ov.hovered == UiHitId::ClearAnnotations {
                                rgba(235, 68, 64, 0.92)
                            } else {
                                rgba(36, 38, 46, 0.88)
                            },
                        );
                        stroke_rrect(&rt, &brush, clr_rc, pill_h * 0.5, rgba(255, 255, 255, 0.14), 1.0 * s);
                        draw_text(&rt, &brush, &fonts.body, "清除批注", clr_rc, rgba(255, 255, 255, 0.95), DWRITE_TEXT_ALIGNMENT_CENTER);
                        ov.hit_boxes.push(HitBox { rect: clr_rc, id: UiHitId::ClearAnnotations });
                        right_edge = clr_rc.left - 8.0 * s;
                    }
                    let ann_w = if annotate_active_now { 104.0 * s } else { 88.0 * s };
                    let ann_rc = d2d_rect(right_edge - ann_w, pill_y, right_edge, pill_y + pill_h);
                    fill_rrect(
                        &rt,
                        &brush,
                        ann_rc,
                        pill_h * 0.5,
                        if annotate_active_now {
                            rgba(0, 122, 255, 0.92)
                        } else if ov.hovered == UiHitId::ToggleAnnotate {
                            rgba(46, 50, 62, 0.92)
                        } else {
                            rgba(24, 26, 33, 0.86)
                        },
                    );
                    stroke_rrect(
                        &rt,
                        &brush,
                        ann_rc,
                        pill_h * 0.5,
                        if annotate_active_now { rgba(120, 190, 255, 0.72) } else { rgba(255, 255, 255, 0.14) },
                        1.0 * s,
                    );
                    draw_text(&rt, &brush, &fonts.body_bold, if annotate_active_now { "批注中 · 关闭" } else { "屏幕批注" }, ann_rc, rgba(255, 255, 255, 0.96), DWRITE_TEXT_ALIGNMENT_CENTER);
                    ov.hit_boxes.push(HitBox { rect: ann_rc, id: UiHitId::ToggleAnnotate });
                }

                // ==================== 2b. Genuine Control-Request Nudge Banner (ONLY for incoming "X 想控制此设备") ====================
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
                    let disc_w = 68.0 * s;
                    let close_w = 22.0 * s;
                    let text_w = (nudge_txt.chars().count() as f32 * 11.5 + 28.0) * s;
                    let nw = (text_w + disc_w + close_w + 18.0 * s)
                        .clamp(248.0 * s, (cw - 60.0 * s).max(248.0 * s));
                    let nh = 34.0 * s;
                    let nx = (cw - nw) * 0.5;
                    let ny = topbar_bottom.max(12.0 * s) + 8.0 * s;
                    let nrc = d2d_rect(nx, ny, nx + nw, ny + nh);
                    fill_rrect(&rt, &brush, nrc, nh * 0.5, rgba(20, 22, 30, 0.94 * alpha));
                    stroke_rrect(&rt, &brush, nrc, nh * 0.5, rgba(255, 179, 64, 0.58 * alpha), 1.0 * s);
                    brush.SetColor(&rgba(255, 159, 10, alpha));
                    rt.FillEllipse(
                        &D2D1_ELLIPSE {
                            point: d2d_pt(nrc.left + 14.0 * s, nrc.top + nh * 0.5),
                            radiusX: 3.5 * s,
                            radiusY: 3.5 * s,
                        },
                        &brush,
                    );
                    let close_rc = d2d_rect(nrc.right - close_w - 6.0 * s, nrc.top + 5.0 * s, nrc.right - 6.0 * s, nrc.bottom - 5.0 * s);
                    let disc_rc = d2d_rect(close_rc.left - disc_w - 6.0 * s, nrc.top + 4.0 * s, close_rc.left - 6.0 * s, nrc.bottom - 4.0 * s);
                    draw_text(&rt, &brush, &fonts.body_bold, &nudge_txt, d2d_rect(nrc.left + 24.0 * s, nrc.top, disc_rc.left - 8.0 * s, nrc.bottom), rgba(248, 250, 255, 0.96 * alpha), DWRITE_TEXT_ALIGNMENT_LEADING);
                    let disc_bg = if ov.hovered == UiHitId::NudgeDisconnect { rgba(255, 69, 58, 0.98 * alpha) } else { rgba(239, 68, 68, 0.88 * alpha) };
                    fill_rrect(&rt, &brush, disc_rc, (nh - 8.0 * s) * 0.5, disc_bg);
                    draw_text(&rt, &brush, &fonts.sub, "断开远控", disc_rc, rgba(255, 255, 255, 0.98 * alpha), DWRITE_TEXT_ALIGNMENT_CENTER);
                    ov.hit_boxes.push(HitBox { rect: disc_rc, id: UiHitId::NudgeDisconnect });
                    let close_color = if ov.hovered == UiHitId::NudgeDismiss { rgba(255, 255, 255, 0.95 * alpha) } else { rgba(255, 255, 255, 0.65 * alpha) };
                    draw_text(&rt, &brush, &fonts.sub, "×", close_rc, close_color, DWRITE_TEXT_ALIGNMENT_CENTER);
                    ov.hit_boxes.push(HitBox { rect: close_rc, id: UiHitId::NudgeDismiss });
                }

                // ==================== 3. Top-Anchored Spring-Animated Control Popover ====================
                if draw_sidebar_now {
                    let sb_w = (368.0 * s).min((cw - margin * 2.0).max(280.0 * s));
                    let top_anchor = topbar_bottom.max(12.0 * s) + 8.0 * s;
                    let max_h = (ch - top_anchor - margin).max(260.0 * s);
                    let desired_h = match ov.page {
                        DrawerPage::Main => if ui.view_only { 386.0 * s } else { 576.0 * s },
                        DrawerPage::Quality => 436.0 * s,
                        DrawerPage::Screen => 410.0 * s,
                        DrawerPage::Peripherals => 232.0 * s,
                        DrawerPage::Security => 388.0 * s,
                        DrawerPage::PrivacyWallpaper => 560.0 * s,
                        DrawerPage::Tools => 352.0 * s,
                        DrawerPage::More => 196.0 * s,
                        DrawerPage::SystemActions => 396.0 * s,
                        DrawerPage::Network => 436.0 * s,
                    };
                    let sb_h = desired_h.min(max_h);
                    let sb_l = ((cw - sb_w) * 0.5).max(margin);
                    let sb_slide_y = (1.0 - sb_ease) * (-16.0 * s);
                    let sb_t = top_anchor + sb_slide_y;
                    let sb_rc = d2d_rect(sb_l, sb_t, sb_l + sb_w, sb_t + sb_h);
                    if sidebar_open_now {
                        ov.sidebar_rect = d2d_rect(sb_l, top_anchor, sb_l + sb_w, top_anchor + sb_h);
                    }
                    let clip_rc = d2d_rect(sb_l - 8.0 * s, top_anchor - 4.0 * s, sb_l + sb_w + 8.0 * s, ch);
                    rt.PushAxisAlignedClip(&clip_rc, D2D1_ANTIALIAS_MODE_PER_PRIMITIVE);

                    // Outer elevation shadow + crisp dark glass popover card
                    fill_rrect(&rt, &brush, d2d_rect(sb_rc.left - 3.0 * s, sb_rc.top + 4.0 * s, sb_rc.right + 3.0 * s, sb_rc.bottom + 9.0 * s), 16.0 * s, rgba(0, 0, 0, 0.40 * sb_ease));
                    fill_rrect(&rt, &brush, sb_rc, 14.0 * s, rgba(20, 23, 31, 0.96 * sb_ease));
                    stroke_rrect(&rt, &brush, sb_rc, 14.0 * s, rgba(255, 255, 255, 0.13 * sb_ease), 1.0 * s);

                    let pad = 12.0 * s;
                    let page_shift = (1.0 - page_ease) * 14.0 * s;
                    let in_l = sb_rc.left + pad + page_shift;
                    let in_r = sb_rc.right - pad + page_shift;
                    let in_w = in_r - in_l;
                    let mut y = sb_rc.top + pad;
                    let bottom_limit = sb_rc.bottom - pad;
                    let ui_a = sb_ease * (0.35 + 0.65 * page_ease);
                    let card_bg = rgba(36, 38, 46, 0.96 * ui_a);
                    let card_hov = rgba(46, 49, 60, 0.98 * ui_a);
                    let div_col = rgba(255, 255, 255, 0.08 * ui_a);
                    let txt_pri = rgba(244, 246, 250, 0.96 * ui_a);
                    let txt_sec = rgba(154, 162, 178, 0.92 * ui_a);
                    let accent = rgba(0, 122, 255, ui_a);
                    let active_bg = rgba(0, 122, 255, 0.22 * ui_a);

                    let hovered_now = ov.hovered;
                    let cur_page = ov.page;
                    let scale_fill_now = ov.scale_fill;
                    let mut next_wp_viewport = ov.wp_viewport_rect;
                    let mut next_wp_max_scroll = ov.wp_max_scroll;
                    let initial_wp_scroll_y = ov.wp_scroll_y;
                    let now_for_confirm = Instant::now();
                    let pending_power = ov
                        .pending_power_confirm
                        .and_then(|(pid, exp)| if now_for_confirm < exp { Some(pid) } else { None });
                    if pending_power.is_none() {
                        ov.pending_power_confirm = None;
                    }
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

                        // Row 2: Controller shows 切换屏幕 | 隐私防窥 | 文件目录 | 最小化;
                        // Watch-Only shows 屏幕批注 | 清除批注 | 文件目录 | 最小化!
                        if !ui.view_only && y + tile_h <= bottom_limit {
                            let disp_lbl = if ui.display_count > 1 { format!("切屏{}/{}", ui.active_display + 1, ui.display_count) } else { "切换屏幕".into() };
                            draw_tile(0, y, UiHitId::NextScreen, IconKind::Displays, &disp_lbl, false, false, &mut push_hit);
                            draw_tile(1, y, UiHitId::TogglePrivacy, IconKind::Shield, "隐私防窥", ui.privacy_active, false, &mut push_hit);
                            draw_tile(2, y, UiHitId::OpenFiles, IconKind::Folder, "文件目录", false, false, &mut push_hit);
                            draw_tile(3, y, UiHitId::MinimizeWindow, IconKind::Minimize, "最小化", false, false, &mut push_hit);
                            y += tile_h + 12.0 * s;
                        } else if ui.view_only && y + tile_h <= bottom_limit {
                            let ann_on = state.annotate_mode.load(Ordering::Acquire);
                            draw_tile(0, y, UiHitId::ToggleAnnotate, IconKind::Sliders, if ann_on { "关闭批注" } else { "屏幕批注" }, ann_on, false, &mut push_hit);
                            draw_tile(1, y, UiHitId::ClearAnnotations, IconKind::Refresh, "清除批注", false, false, &mut push_hit);
                            draw_tile(2, y, UiHitId::OpenFiles, IconKind::Folder, "文件目录", false, false, &mut push_hit);
                            draw_tile(3, y, UiHitId::MinimizeWindow, IconKind::Minimize, "最小化", false, false, &mut push_hit);
                            y += tile_h + 12.0 * s;
                        } else {
                            y += 6.0 * s;
                        }

                        // Section 1: 偏好与控制 (2-row compact card so all 6 nav rows + SystemActions NEVER clip!)
                        let row_h = 40.0 * s;
                        if !ui.view_only {
                            if y + 18.0 * s + row_h * 2.0 <= bottom_limit {
                                draw_text(&rt, &brush, &fonts.section, "控制与同步", d2d_rect(in_l + 2.0 * s, y, in_r, y + 16.0 * s), txt_sec, DWRITE_TEXT_ALIGNMENT_LEADING);
                                y += 20.0 * s;
                                let card_rc = d2d_rect(in_l, y, in_r, y + row_h * 2.0);
                                fill_rrect(&rt, &brush, card_rc, 11.0 * s, card_bg);

                                let switches = [
                                    (UiHitId::ToggleNetHud, IconKind::Signal, "网络状态浮窗", ui.show_net_hud),
                                    (UiHitId::ToggleClipboard, IconKind::Clipboard, "双向剪贴板同步", ui.clipboard_enabled),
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
                                y += row_h * 2.0 + 10.0 * s;
                            }
                        } else if y + 48.0 * s <= bottom_limit {
                            let info_rc = d2d_rect(in_l, y, in_r, y + 46.0 * s);
                            fill_rrect(&rt, &brush, info_rc, 10.0 * s, rgba(0, 122, 255, 0.12));
                            draw_text(&rt, &brush, &fonts.sub, "当前为仅观看模式，已禁用操控输入；点击上方「仅观看」可恢复操控。", d2d_rect(info_rc.left + 10.0 * s, info_rc.top + 4.0 * s, info_rc.right - 10.0 * s, info_rc.bottom - 4.0 * s), rgba(168, 206, 255, 0.94), DWRITE_TEXT_ALIGNMENT_LEADING);
                            y += 56.0 * s;
                        }

                        // Section 2: Grouped Navigation Rows (Exact Mobile 1:1 push-stack!)
                        let q_name = match ui.quality_idx {
                            1 => "流畅",
                            2 => "高清",
                            3 => "超清",
                            4 => "原画",
                            5 => "4K",
                            _ => "自动",
                        };
                        let q_fps_txt = if ui.target_fps >= qlink_proto::quality::UNLIMITED_FPS {
                            "无限制".to_string()
                        } else {
                            format!("{} FPS", ui.target_fps)
                        };
                        let q_val = format!("{} · {}", q_name, q_fps_txt);
                        let scr_val = format!("{} · {}%", if ui.display_count > 1 { format!("屏{}/{}", ui.active_display + 1, ui.display_count) } else { "主屏".into() }, ui.scale_pct.max(50));
                        let periph_val = if ui.mic_active { "麦克风开" } else { "外设" };
                        let sec_val = if ui.privacy_active { "防窥已开" } else { "安全" };
                        let more_val = format!("{:.0} ms", ui.rtt_ms);

                        let mut nav_rows: Vec<(UiHitId, IconKind, &str, String)> = vec![
                            (UiHitId::NavQuality, IconKind::QualityHd, "画质", q_val),
                            (UiHitId::NavScreen, IconKind::Displays, "屏幕", scr_val),
                        ];
                        if !ui.view_only {
                            nav_rows.push((UiHitId::NavPeripherals, IconKind::Sliders, "外设", periph_val.to_string()));
                            nav_rows.push((UiHitId::NavSecurity, IconKind::Shield, "安全", sec_val.to_string()));
                            nav_rows.push((UiHitId::NavTools, IconKind::Folder, "工具", "快捷打开".to_string()));
                        }
                        nav_rows.push((UiHitId::NavMore, IconKind::Signal, "更多", more_val));

                        let sys_card_reserve = if !ui.view_only {
                            if cfg!(feature = "dev-telemetry") {
                                row_h * 2.0 + 18.0 * s
                            } else {
                                row_h + 10.0 * s
                            }
                        } else {
                            0.0
                        };
                        let max_rows = (((bottom_limit - sys_card_reserve) - y) / row_h).floor().max(0.0) as usize;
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
                            y += row_h * show_cnt as f32 + 8.0 * s;
                        }
                        if !ui.view_only && y + row_h <= bottom_limit {
                            let sys_rc = d2d_rect(in_l, y, in_r, y + row_h);
                            fill_rrect(&rt, &brush, sys_rc, 11.0 * s, if hovered_now == UiHitId::NavSystemActions { card_hov } else { card_bg });
                            draw_vector_icon(&factory, &rt, &brush, st_ref, IconKind::Grid, in_l + 18.0 * s, y + row_h * 0.5, 15.0 * s, txt_sec);
                            draw_text(&rt, &brush, &fonts.body, "系统快捷操作", d2d_rect(in_l + 36.0 * s, y, in_r - 24.0 * s, y + row_h), txt_pri, DWRITE_TEXT_ALIGNMENT_LEADING);
                            draw_vector_icon(&factory, &rt, &brush, st_ref, IconKind::ChevronRight, in_r - 13.0 * s, y + row_h * 0.5, 11.0 * s, txt_sec);
                            push_hit(sys_rc, UiHitId::NavSystemActions);
                            y += row_h + 8.0 * s;
                        }
                        if cfg!(feature = "dev-telemetry") && y + row_h <= bottom_limit {
                            let at_rc = d2d_rect(in_l, y, in_r, y + row_h);
                            let at_bg = if ui.autotest_running {
                                if hovered_now == UiHitId::ToggleAutoTest { rgba(220, 38, 38, 0.52) } else { rgba(220, 38, 38, 0.34) }
                            } else if hovered_now == UiHitId::ToggleAutoTest {
                                rgba(2, 132, 199, 0.45)
                            } else {
                                rgba(2, 132, 199, 0.24)
                            };
                            fill_rrect(&rt, &brush, at_rc, 11.0 * s, at_bg);
                            stroke_rrect(
                                &rt,
                                &brush,
                                at_rc,
                                11.0 * s,
                                if ui.autotest_running { rgba(248, 113, 113, 0.72) } else { rgba(56, 189, 248, 0.65) },
                                1.0 * s,
                            );
                            draw_vector_icon(
                                &factory,
                                &rt,
                                &brush,
                                st_ref,
                                IconKind::Refresh,
                                in_l + 18.0 * s,
                                y + row_h * 0.5,
                                15.0 * s,
                                if ui.autotest_running { rgba(254, 202, 202, 1.0) } else { rgba(125, 211, 252, 1.0) },
                            );
                            let at_lbl = if ui.autotest_running {
                                "停止 PC 端全功能自测"
                            } else {
                                "Dev 一键全功能自测 (10阶段)"
                            };
                            draw_text(
                                &rt,
                                &brush,
                                &fonts.body_bold,
                                at_lbl,
                                d2d_rect(in_l + 36.0 * s, y, in_r - 12.0 * s, y + row_h),
                                rgba(248, 250, 252, 1.0),
                                DWRITE_TEXT_ALIGNMENT_LEADING,
                            );
                            push_hit(at_rc, UiHitId::ToggleAutoTest);
                        }
                    } else {
                        // ==================== Sub-Page Header (< 返回 + Title) ====================
                        let back_rc = d2d_rect(in_l, y, in_l + 60.0 * s, y + hdr_h);
                        draw_vector_icon(&factory, &rt, &brush, st_ref, IconKind::ChevronLeft, in_l + 8.0 * s, y + hdr_h * 0.5, 12.0 * s, accent);
                        draw_text(&rt, &brush, &fonts.body, "返回", d2d_rect(in_l + 16.0 * s, y, back_rc.right, y + hdr_h), accent, DWRITE_TEXT_ALIGNMENT_LEADING);
                        push_hit(back_rc, UiHitId::DrawerBack);

                        let page_title = match cur_page {
                            DrawerPage::Quality => "画质",
                            DrawerPage::Screen => "屏幕",
                            DrawerPage::Peripherals => "外设",
                            DrawerPage::Security => "安全",
                            DrawerPage::PrivacyWallpaper => "隐私屏保",
                            DrawerPage::Tools => "工具",
                            DrawerPage::More => "更多",
                            DrawerPage::SystemActions => "系统快捷操作",
                            DrawerPage::Network => "网络状态",
                            DrawerPage::Main => "",
                        };
                        draw_text(&rt, &brush, &fonts.title, page_title, d2d_rect(in_l + 60.0 * s, y, col_rc.left - 8.0 * s, y + hdr_h), txt_pri, DWRITE_TEXT_ALIGNMENT_CENTER);
                        y += hdr_h + 12.0 * s;

                        let row_h = 40.0 * s;
                        match cur_page {
                            DrawerPage::Quality => {
                                draw_text(&rt, &brush, &fonts.section, "帧率与画面", d2d_rect(in_l + 2.0 * s, y, in_r, y + 16.0 * s), txt_sec, DWRITE_TEXT_ALIGNMENT_LEADING);
                                y += 20.0 * s;
                                let seg_h = 34.0 * s;
                                fill_rrect(&rt, &brush, d2d_rect(in_l, y, in_r, y + seg_h), 10.0 * s, card_bg);
                                let fps_opts = [
                                    (UiHitId::Fps30, "30", 30u32),
                                    (UiHitId::Fps60, "60", 60u32),
                                    (UiHitId::Fps90, "90", 90u32),
                                    (UiHitId::Fps120, "120", 120u32),
                                    (UiHitId::Fps144, "144", 144u32),
                                    (UiHitId::FpsUnlimited, "无限制", qlink_proto::quality::UNLIMITED_FPS),
                                ];
                                let fw_seg = (in_w - 6.0 * s) / fps_opts.len() as f32;
                                for (i, (id, lbl, val)) in fps_opts.iter().enumerate() {
                                    let x0 = in_l + 3.0 * s + i as f32 * fw_seg;
                                    let frc = d2d_rect(x0, y + 3.0 * s, x0 + fw_seg, y + seg_h - 3.0 * s);
                                    let sel = if *val >= qlink_proto::quality::UNLIMITED_FPS {
                                        ui.target_fps >= qlink_proto::quality::UNLIMITED_FPS
                                    } else {
                                        ui.target_fps == *val
                                    };
                                    if sel {
                                        fill_rrect(&rt, &brush, frc, 8.0 * s, accent);
                                    } else if hovered_now == *id {
                                        fill_rrect(&rt, &brush, frc, 8.0 * s, card_hov);
                                    }
                                    draw_text(&rt, &brush, if sel { &fonts.body_bold } else { &fonts.sub }, lbl, frc, if sel { rgba(255, 255, 255, 1.0) } else { txt_pri }, DWRITE_TEXT_ALIGNMENT_CENTER);
                                    push_hit(frc, *id);
                                }
                                y += seg_h + 10.0 * s;

                                // Quality Preset Segmented Bar (6 wide slots inside 368px popover: 自动 / 流畅 / 高清 / 超清 / 原画 / 4K)
                                let q_seg_h = 46.0 * s;
                                fill_rrect(&rt, &brush, d2d_rect(in_l, y, in_r, y + q_seg_h), 10.0 * s, card_bg);
                                let q_opts = [
                                    (UiHitId::QualityAuto, "自动", "智能", 0u8),
                                    (UiHitId::QualitySmooth, "流畅", "5M", 1u8),
                                    (UiHitId::QualityHd, "高清", "12M", 2u8),
                                    (UiHitId::QualityUhd, "超清", "22M", 3u8),
                                    (UiHitId::QualityOriginal, "原画", "35M", 4u8),
                                    (UiHitId::Quality4k, "4K", "55M", 5u8),
                                ];
                                let qw_seg = (in_w - 6.0 * s) / q_opts.len() as f32;
                                for (i, (id, lbl, sub, idx)) in q_opts.iter().enumerate() {
                                    let x0 = in_l + 3.0 * s + i as f32 * qw_seg;
                                    let qrc = d2d_rect(x0, y + 3.0 * s, x0 + qw_seg, y + q_seg_h - 3.0 * s);
                                    let sel = ui.quality_idx == *idx;
                                    if sel {
                                        fill_rrect(&rt, &brush, qrc, 8.0 * s, accent);
                                    } else if hovered_now == *id {
                                        fill_rrect(&rt, &brush, qrc, 8.0 * s, card_hov);
                                    }
                                    draw_text(&rt, &brush, if sel { &fonts.body_bold } else { &fonts.body }, lbl, d2d_rect(qrc.left, qrc.top + 4.0 * s, qrc.right, qrc.top + 23.0 * s), if sel { rgba(255, 255, 255, 1.0) } else { txt_pri }, DWRITE_TEXT_ALIGNMENT_CENTER);
                                    draw_text(&rt, &brush, &fonts.tile, sub, d2d_rect(qrc.left, qrc.top + 22.0 * s, qrc.right, qrc.bottom - 2.0 * s), if sel { rgba(235, 245, 255, 0.90) } else { txt_sec }, DWRITE_TEXT_ALIGNMENT_CENTER);
                                    push_hit(qrc, *id);
                                }
                                y += q_seg_h + 6.0 * s;

                                let est_mb_min: u32 = match ui.quality_idx {
                                    1 => 38,
                                    2 => 90,
                                    3 => 165,
                                    4 => 263,
                                    5 => 412,
                                    _ => 95,
                                };
                                draw_text(&rt, &brush, &fonts.sub, &format!("使用流量时，预估消耗：{} MB/分钟", est_mb_min), d2d_rect(in_l + 4.0 * s, y, in_r, y + 18.0 * s), txt_sec, DWRITE_TEXT_ALIGNMENT_LEADING);
                                y += 20.0 * s;

                                // True Color 4:4:4 Segmented Bar (常规 / 真彩 — independent left/right hit boxes!)
                                fill_rrect(&rt, &brush, d2d_rect(in_l, y, in_r, y + seg_h), 10.0 * s, card_bg);
                                let half_w = (in_w - 6.0 * s) * 0.5;
                                let c0 = d2d_rect(in_l + 3.0 * s, y + 3.0 * s, in_l + 3.0 * s + half_w, y + seg_h - 3.0 * s);
                                let c1 = d2d_rect(in_l + 3.0 * s + half_w, y + 3.0 * s, in_r - 3.0 * s, y + seg_h - 3.0 * s);
                                if !ui.true_color_444 {
                                    fill_rrect(&rt, &brush, c0, 8.0 * s, accent);
                                    if hovered_now == UiHitId::ColorTrue444 { fill_rrect(&rt, &brush, c1, 8.0 * s, card_hov); }
                                } else {
                                    fill_rrect(&rt, &brush, c1, 8.0 * s, accent);
                                    if hovered_now == UiHitId::ColorStandard { fill_rrect(&rt, &brush, c0, 8.0 * s, card_hov); }
                                }
                                draw_text(&rt, &brush, &fonts.body_bold, "常规", c0, if !ui.true_color_444 { rgba(255, 255, 255, 1.0) } else { txt_pri }, DWRITE_TEXT_ALIGNMENT_CENTER);
                                draw_text(&rt, &brush, &fonts.body_bold, "真彩 (4:4:4)", c1, if ui.true_color_444 { rgba(255, 255, 255, 1.0) } else { txt_pri }, DWRITE_TEXT_ALIGNMENT_CENTER);
                                push_hit(c0, UiHitId::ColorStandard);
                                push_hit(c1, UiHitId::ColorTrue444);
                                y += seg_h + 8.0 * s;

                                // VSync Toggle Card (default ON: locks Present to display VBlank, zero tearing & jitter)
                                let vsync_on = state.vsync_enabled.load(Ordering::Acquire);
                                let vsync_h = 38.0 * s;
                                let vsync_rc = d2d_rect(in_l, y, in_r, y + vsync_h);
                                fill_rrect(&rt, &brush, vsync_rc, 10.0 * s, if hovered_now == UiHitId::ToggleVsync { card_hov } else { card_bg });
                                draw_vector_icon(&factory, &rt, &brush, st_ref, IconKind::QualityHd, in_l + 18.0 * s, y + vsync_h * 0.5, 14.0 * s, if vsync_on { accent } else { txt_sec });
                                draw_text(&rt, &brush, &fonts.body, "垂直同步 (稳帧防撕裂)", d2d_rect(in_l + 36.0 * s, y, in_r - 56.0 * s, y + vsync_h), txt_pri, DWRITE_TEXT_ALIGNMENT_LEADING);
                                draw_toggle_switch(&rt, &brush, d2d_rect(in_r - 48.0 * s, y + 9.0 * s, in_r - 12.0 * s, y + 29.0 * s), vsync_on);
                                push_hit(vsync_rc, UiHitId::ToggleVsync);
                                y += vsync_h + 8.0 * s;

                                // Relay-Assisted P2P Optimization Card (Session-only, auto-resets on exit!)
                                // Uses wrap-enabled `fonts.sub` so the 2-line subtitle NEVER clips horizontally!
                                let relay_h = 68.0 * s;
                                let relay_rc = d2d_rect(in_l, y, in_r, y + relay_h);
                                fill_rrect(&rt, &brush, relay_rc, 11.0 * s, if hovered_now == UiHitId::ToggleRelayAssist { card_hov } else { card_bg });
                                if ui.relay_assist {
                                    stroke_rrect(&rt, &brush, relay_rc, 11.0 * s, if ui.is_relay_only { rgba(255, 180, 0, 0.72) } else { rgba(0, 122, 255, 0.65) }, 1.0 * s);
                                }
                                draw_vector_icon(&factory, &rt, &brush, st_ref, IconKind::Signal, in_l + 18.0 * s, y + 18.0 * s, 15.0 * s, if ui.is_relay_only { rgba(255, 180, 0, 1.0) } else if ui.relay_assist { accent } else { txt_sec });
                                draw_text(&rt, &brush, &fonts.body_bold, "使用中转改善网络", d2d_rect(in_l + 36.0 * s, y + 6.0 * s, in_r - 56.0 * s, y + 26.0 * s), txt_pri, DWRITE_TEXT_ALIGNMENT_LEADING);
                                draw_toggle_switch(&rt, &brush, d2d_rect(in_r - 48.0 * s, y + 8.0 * s, in_r - 12.0 * s, y + 28.0 * s), ui.relay_assist);
                                let assist_sub = if ui.disallow_pure_relay {
                                    "优先辅助P2P打洞提速；中转服务维护中，暂不切纯中转（仅本局生效）"
                                } else {
                                    "优先辅助P2P打洞提速，P2P不可用时切纯中转（仅本局生效）"
                                };
                                draw_text(&rt, &brush, &fonts.sub, assist_sub, d2d_rect(in_l + 12.0 * s, y + 28.0 * s, in_r - 12.0 * s, y + relay_h - 4.0 * s), txt_sec, DWRITE_TEXT_ALIGNMENT_LEADING);
                                push_hit(relay_rc, UiHitId::ToggleRelayAssist);
                                y += relay_h + 8.0 * s;

                                if y + 36.0 * s <= bottom_limit {
                                    let idr_rc = d2d_rect(in_l, y, in_r, y + 36.0 * s);
                                    fill_rrect(&rt, &brush, idr_rc, 10.0 * s, if hovered_now == UiHitId::RequestIdr { card_hov } else { card_bg });
                                    draw_vector_icon(&factory, &rt, &brush, st_ref, IconKind::Refresh, in_l + 18.0 * s, y + 18.0 * s, 14.0 * s, accent);
                                    draw_text(&rt, &brush, &fonts.body, "立即刷新高清关键帧 (IDR)", d2d_rect(in_l + 36.0 * s, y, in_r - 12.0 * s, y + 36.0 * s), txt_pri, DWRITE_TEXT_ALIGNMENT_LEADING);
                                    push_hit(idr_rc, UiHitId::RequestIdr);
                                }
                            }
                            DrawerPage::Screen => {
                                fill_rrect(&rt, &brush, d2d_rect(in_l, y, in_r, y + row_h * 2.0), 11.0 * s, card_bg);
                                let fs_r = d2d_rect(in_l, y, in_r, y + row_h);
                                if hovered_now == UiHitId::ToggleFullscreen { fill_rrect(&rt, &brush, fs_r, 9.0 * s, card_hov); }
                                draw_vector_icon(&factory, &rt, &brush, st_ref, IconKind::Fullscreen, in_l + 18.0 * s, y + row_h * 0.5, 15.0 * s, txt_sec);
                                draw_text(&rt, &brush, &fonts.body, "画面全屏 (F11)", d2d_rect(in_l + 36.0 * s, y, in_r - 56.0 * s, y + row_h), txt_pri, DWRITE_TEXT_ALIGNMENT_LEADING);
                                draw_toggle_switch(&rt, &brush, d2d_rect(in_r - 48.0 * s, y + 10.0 * s, in_r - 12.0 * s, y + 30.0 * s), is_fs);
                                push_hit(fs_r, UiHitId::ToggleFullscreen);
                                brush.SetColor(&div_col);
                                rt.DrawLine(d2d_pt(in_l + 36.0 * s, y + row_h), d2d_pt(in_r - 10.0 * s, y + row_h), &brush, 0.8 * s, None);

                                let sc_r = d2d_rect(in_l, y + row_h, in_r, y + row_h * 2.0);
                                if hovered_now == UiHitId::ToggleScaleFill { fill_rrect(&rt, &brush, sc_r, 9.0 * s, card_hov); }
                                draw_vector_icon(&factory, &rt, &brush, st_ref, IconKind::Displays, in_l + 18.0 * s, y + row_h * 1.5, 15.0 * s, txt_sec);
                                draw_text(&rt, &brush, &fonts.body, "拉伸铺满窗口", d2d_rect(in_l + 36.0 * s, y + row_h, in_r - 56.0 * s, y + row_h * 2.0), txt_pri, DWRITE_TEXT_ALIGNMENT_LEADING);
                                draw_toggle_switch(&rt, &brush, d2d_rect(in_r - 48.0 * s, y + row_h + 10.0 * s, in_r - 12.0 * s, y + row_h + 30.0 * s), scale_fill_now);
                                push_hit(sc_r, UiHitId::ToggleScaleFill);
                                y += row_h * 2.0 + 12.0 * s;

                                draw_text(&rt, &brush, &fonts.section, "编码画面缩放", d2d_rect(in_l + 2.0 * s, y, in_r, y + 16.0 * s), txt_sec, DWRITE_TEXT_ALIGNMENT_LEADING);
                                y += 20.0 * s;
                                let seg_h = 34.0 * s;
                                fill_rrect(&rt, &brush, d2d_rect(in_l, y, in_r, y + seg_h), 10.0 * s, card_bg);
                                let scale_opts = [
                                    (UiHitId::Scale100, "100%", 100u32),
                                    (UiHitId::Scale85, "85%", 85u32),
                                    (UiHitId::Scale75, "75%", 75u32),
                                    (UiHitId::Scale50, "50%", 50u32),
                                ];
                                let sw_seg = (in_w - 6.0 * s) / 4.0;
                                for (i, (id, lbl, pct)) in scale_opts.iter().enumerate() {
                                    let x0 = in_l + 3.0 * s + i as f32 * sw_seg;
                                    let src = d2d_rect(x0, y + 3.0 * s, x0 + sw_seg, y + seg_h - 3.0 * s);
                                    let sel = ui.scale_pct == *pct || (ui.scale_pct == 0 && *pct == 100);
                                    if sel { fill_rrect(&rt, &brush, src, 8.0 * s, accent); }
                                    else if hovered_now == *id { fill_rrect(&rt, &brush, src, 8.0 * s, card_hov); }
                                    draw_text(&rt, &brush, if sel { &fonts.body_bold } else { &fonts.body }, lbl, src, if sel { rgba(255, 255, 255, 1.0) } else { txt_pri }, DWRITE_TEXT_ALIGNMENT_CENTER);
                                    push_hit(src, *id);
                                }
                                y += seg_h + 12.0 * s;

                                draw_text(&rt, &brush, &fonts.section, &format!("多显示屏管理 ({}/{})", ui.active_display + 1, ui.display_count.max(1)), d2d_rect(in_l + 2.0 * s, y, in_r, y + 16.0 * s), txt_sec, DWRITE_TEXT_ALIGNMENT_LEADING);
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
                                y += 36.0 * s + 12.0 * s;

                                let vdd_label = match ui.vdd_status.as_str() {
                                    "active" if ui.vdd_solo_active => format!("虚拟超级屏 · 独占熄屏 ({})", ui.vdd_backend),
                                    "active" => format!("虚拟超级屏 · 运行中 ({})", ui.vdd_backend),
                                    "ready" => format!("虚拟超级屏 · 就绪 ({})", ui.vdd_backend),
                                    "error" => "虚拟超级屏 · 异常".to_string(),
                                    _ => "虚拟超级屏 · 未装驱动".to_string(),
                                };
                                draw_text(&rt, &brush, &fonts.section, &vdd_label, d2d_rect(in_l + 2.0 * s, y, in_r, y + 16.0 * s), txt_sec, DWRITE_TEXT_ALIGNMENT_LEADING);
                                y += 20.0 * s;
                                let vdd_ext_rc = d2d_rect(in_l, y, in_l + bw, y + 36.0 * s);
                                let vdd_solo_rc = d2d_rect(in_l + bw + 8.0 * s, y, in_r, y + 36.0 * s);
                                fill_rrect(&rt, &brush, vdd_ext_rc, 10.0 * s, if hovered_now == UiHitId::VddCreateExtend { card_hov } else { card_bg });
                                fill_rrect(&rt, &brush, vdd_solo_rc, 10.0 * s, if ui.vdd_solo_active { accent } else if hovered_now == UiHitId::VddCreateSolo { card_hov } else { card_bg });
                                draw_text(&rt, &brush, &fonts.body, "+ 扩展超级屏", vdd_ext_rc, txt_pri, DWRITE_TEXT_ALIGNMENT_CENTER);
                                draw_text(&rt, &brush, if ui.vdd_solo_active { &fonts.body_bold } else { &fonts.body }, "独占熄屏防窥", vdd_solo_rc, if ui.vdd_solo_active { rgba(255, 255, 255, 1.0) } else { txt_pri }, DWRITE_TEXT_ALIGNMENT_CENTER);
                                push_hit(vdd_ext_rc, UiHitId::VddCreateExtend);
                                push_hit(vdd_solo_rc, UiHitId::VddCreateSolo);
                                y += 36.0 * s + 8.0 * s;
                                let vdd_off_rc = d2d_rect(in_l, y, in_r, y + 34.0 * s);
                                fill_rrect(&rt, &brush, vdd_off_rc, 10.0 * s, if hovered_now == UiHitId::VddDestroyAll { card_hov } else { card_bg });
                                draw_text(&rt, &brush, &fonts.body, "关闭虚拟屏 / 恢复实体屏", vdd_off_rc, txt_sec, DWRITE_TEXT_ALIGNMENT_CENTER);
                                push_hit(vdd_off_rc, UiHitId::VddDestroyAll);
                            }
                            DrawerPage::Peripherals => {
                                let mouse_locked_now = state.mouse_locked.load(Ordering::Acquire);
                                let ann_on_now = state.annotate_mode.load(Ordering::Acquire);
                                fill_rrect(&rt, &brush, d2d_rect(in_l, y, in_r, y + row_h * 4.0), 11.0 * s, card_bg);
                                let mic_r = d2d_rect(in_l, y, in_r, y + row_h);
                                if hovered_now == UiHitId::ToggleMic { fill_rrect(&rt, &brush, mic_r, 9.0 * s, card_hov); }
                                draw_vector_icon(&factory, &rt, &brush, st_ref, IconKind::SpeakerOn, in_l + 18.0 * s, y + row_h * 0.5, 15.0 * s, txt_sec);
                                draw_text(&rt, &brush, &fonts.body, "实时麦克风传声", d2d_rect(in_l + 36.0 * s, y, in_r - 56.0 * s, y + row_h), txt_pri, DWRITE_TEXT_ALIGNMENT_LEADING);
                                draw_toggle_switch(&rt, &brush, d2d_rect(in_r - 48.0 * s, y + 10.0 * s, in_r - 12.0 * s, y + 30.0 * s), ui.mic_active);
                                push_hit(mic_r, UiHitId::ToggleMic);
                                brush.SetColor(&div_col);
                                rt.DrawLine(d2d_pt(in_l + 36.0 * s, y + row_h), d2d_pt(in_r - 10.0 * s, y + row_h), &brush, 0.8 * s, None);

                                let lock_y = y + row_h;
                                let lock_r = d2d_rect(in_l, lock_y, in_r, lock_y + row_h);
                                if hovered_now == UiHitId::ToggleMouseLock { fill_rrect(&rt, &brush, lock_r, 9.0 * s, card_hov); }
                                draw_vector_icon(&factory, &rt, &brush, st_ref, IconKind::Sliders, in_l + 18.0 * s, lock_y + row_h * 0.5, 15.0 * s, if mouse_locked_now { accent } else { txt_sec });
                                draw_text(&rt, &brush, &fonts.body, "游戏鼠标锁定 (Ctrl+Alt+L)", d2d_rect(in_l + 36.0 * s, lock_y, in_r - 56.0 * s, lock_y + row_h), txt_pri, DWRITE_TEXT_ALIGNMENT_LEADING);
                                draw_toggle_switch(&rt, &brush, d2d_rect(in_r - 48.0 * s, lock_y + 10.0 * s, in_r - 12.0 * s, lock_y + 30.0 * s), mouse_locked_now);
                                push_hit(lock_r, UiHitId::ToggleMouseLock);
                                brush.SetColor(&div_col);
                                rt.DrawLine(d2d_pt(in_l + 36.0 * s, lock_y + row_h), d2d_pt(in_r - 10.0 * s, lock_y + row_h), &brush, 0.8 * s, None);

                                let ann_y = y + row_h * 2.0;
                                let ann_r = d2d_rect(in_l, ann_y, in_r, ann_y + row_h);
                                if hovered_now == UiHitId::ToggleAnnotate { fill_rrect(&rt, &brush, ann_r, 9.0 * s, card_hov); }
                                draw_vector_icon(&factory, &rt, &brush, st_ref, IconKind::Eye, in_l + 18.0 * s, ann_y + row_h * 0.5, 15.0 * s, if ann_on_now { accent } else { txt_sec });
                                draw_text(&rt, &brush, &fonts.body, "屏幕批注画笔 (右键清除)", d2d_rect(in_l + 36.0 * s, ann_y, in_r - 56.0 * s, ann_y + row_h), txt_pri, DWRITE_TEXT_ALIGNMENT_LEADING);
                                draw_toggle_switch(&rt, &brush, d2d_rect(in_r - 48.0 * s, ann_y + 10.0 * s, in_r - 12.0 * s, ann_y + 30.0 * s), ann_on_now);
                                push_hit(ann_r, UiHitId::ToggleAnnotate);
                                brush.SetColor(&div_col);
                                rt.DrawLine(d2d_pt(in_l + 36.0 * s, ann_y + row_h), d2d_pt(in_r - 10.0 * s, ann_y + row_h), &brush, 0.8 * s, None);

                                let gp_y = y + row_h * 3.0;
                                draw_vector_icon(&factory, &rt, &brush, st_ref, IconKind::Sliders, in_l + 18.0 * s, gp_y + row_h * 0.5, 15.0 * s, txt_sec);
                                draw_text(&rt, &brush, &fonts.body, "键鼠与手柄直通", d2d_rect(in_l + 36.0 * s, gp_y, in_r - 80.0 * s, gp_y + row_h), txt_pri, DWRITE_TEXT_ALIGNMENT_LEADING);
                                draw_text(&rt, &brush, &fonts.sub, "已就绪", d2d_rect(in_r - 78.0 * s, gp_y, in_r - 12.0 * s, gp_y + row_h), rgba(48, 209, 88, 0.95), DWRITE_TEXT_ALIGNMENT_TRAILING);
                            }
                            DrawerPage::Security => {
                                let rows = [
                                    (UiHitId::ToggleLockOnDisconnect, IconKind::Lock, "远控结束后，被控端锁屏", ui.lock_on_disconnect),
                                    (UiHitId::ToggleHostMute, IconKind::SpeakerOff, "被控端静音运行", ui.host_muted),
                                    (UiHitId::TogglePrivacy, IconKind::Shield, "被控端防窥模式 (黑屏)", ui.privacy_active),
                                    (UiHitId::ToggleClipboard, IconKind::Clipboard, "同步剪贴板", ui.clipboard_enabled),
                                    (UiHitId::ToggleViewMode, IconKind::Eye, "仅观看模式 (禁止输入)", ui.view_only),
                                ];
                                fill_rrect(&rt, &brush, d2d_rect(in_l, y, in_r, y + row_h * rows.len() as f32), 11.0 * s, card_bg);
                                for (i, (id, ic, lbl, val)) in rows.iter().enumerate() {
                                    let ry = y + i as f32 * row_h;
                                    let rrc = d2d_rect(in_l, ry, in_r, ry + row_h);
                                    if hovered_now == *id { fill_rrect(&rt, &brush, rrc, 9.0 * s, card_hov); }
                                    draw_vector_icon(&factory, &rt, &brush, st_ref, *ic, in_l + 18.0 * s, ry + row_h * 0.5, 15.0 * s, txt_sec);
                                    draw_text(&rt, &brush, &fonts.body, lbl, d2d_rect(in_l + 36.0 * s, ry, in_r - 56.0 * s, ry + row_h), txt_pri, DWRITE_TEXT_ALIGNMENT_LEADING);
                                    draw_toggle_switch(&rt, &brush, d2d_rect(in_r - 48.0 * s, ry + 10.0 * s, in_r - 12.0 * s, ry + 30.0 * s), *val);
                                    if i < rows.len() - 1 {
                                        brush.SetColor(&div_col);
                                        rt.DrawLine(d2d_pt(in_l + 36.0 * s, ry + row_h), d2d_pt(in_r - 10.0 * s, ry + row_h), &brush, 0.8 * s, None);
                                    }
                                    push_hit(rrc, *id);
                                }
                                y += row_h * rows.len() as f32 + 10.0 * s;
                                let wp_meta = qlink_advanced::privacy_wallpapers::wallpaper_meta(&ui.privacy_wallpaper);
                                let wp_nav_rc = d2d_rect(in_l, y, in_r, y + row_h);
                                fill_rrect(&rt, &brush, wp_nav_rc, 11.0 * s, if hovered_now == UiHitId::NavPrivacyWallpaper { card_hov } else { card_bg });
                                draw_vector_icon(&factory, &rt, &brush, st_ref, IconKind::Shield, in_l + 18.0 * s, y + row_h * 0.5, 15.0 * s, accent);
                                draw_text(&rt, &brush, &fonts.body, "隐私屏保壁纸", d2d_rect(in_l + 36.0 * s, y, in_l + 150.0 * s, y + row_h), txt_pri, DWRITE_TEXT_ALIGNMENT_LEADING);
                                draw_text(&rt, &brush, &fonts.sub, wp_meta.label, d2d_rect(in_l + 145.0 * s, y, in_r - 24.0 * s, y + row_h), accent, DWRITE_TEXT_ALIGNMENT_TRAILING);
                                draw_vector_icon(&factory, &rt, &brush, st_ref, IconKind::ChevronRight, in_r - 13.0 * s, y + row_h * 0.5, 11.0 * s, txt_sec);
                                push_hit(wp_nav_rc, UiHitId::NavPrivacyWallpaper);
                                y += row_h + 10.0 * s;
                                if y + 38.0 * s <= bottom_limit {
                                    let lock_rc = d2d_rect(in_l, y, in_r, y + 38.0 * s);
                                    fill_rrect(&rt, &brush, lock_rc, 10.0 * s, if hovered_now == UiHitId::LockWorkstation { card_hov } else { card_bg });
                                    draw_vector_icon(&factory, &rt, &brush, st_ref, IconKind::Lock, in_l + 18.0 * s, y + 19.0 * s, 15.0 * s, rgba(255, 159, 10, 1.0));
                                    draw_text(&rt, &brush, &fonts.body, "立即锁定远端电脑 (Win+L)", d2d_rect(in_l + 36.0 * s, y, in_r - 12.0 * s, y + 38.0 * s), txt_pri, DWRITE_TEXT_ALIGNMENT_LEADING);
                                    push_hit(lock_rc, UiHitId::LockWorkstation);
                                }
                            }
                            DrawerPage::PrivacyWallpaper => {
                                let cur_wp = qlink_advanced::privacy_wallpapers::normalize_wallpaper_id(&ui.privacy_wallpaper);
                                let cur_meta = qlink_advanced::privacy_wallpapers::wallpaper_meta(cur_wp);

                                // Top Switch Card matching Security / Screen cards
                                let sw_rc = d2d_rect(in_l, y, in_r, y + row_h);
                                fill_rrect(&rt, &brush, sw_rc, 11.0 * s, if hovered_now == UiHitId::TogglePrivacy { card_hov } else { card_bg });
                                draw_vector_icon(&factory, &rt, &brush, st_ref, IconKind::Shield, in_l + 18.0 * s, y + row_h * 0.5, 15.0 * s, if ui.privacy_active { accent } else { txt_sec });
                                draw_text(&rt, &brush, &fonts.body, "开启防窥隐私屏", d2d_rect(in_l + 36.0 * s, y, in_r - 56.0 * s, y + row_h), txt_pri, DWRITE_TEXT_ALIGNMENT_LEADING);
                                draw_toggle_switch(&rt, &brush, d2d_rect(in_r - 48.0 * s, y + 10.0 * s, in_r - 12.0 * s, y + 30.0 * s), ui.privacy_active);
                                push_hit(sw_rc, UiHitId::TogglePrivacy);
                                y += row_h + 10.0 * s;

                                draw_text(&rt, &brush, &fonts.section, "选择屏保壁纸", d2d_rect(in_l + 2.0 * s, y, in_l + 130.0 * s, y + 16.0 * s), txt_sec, DWRITE_TEXT_ALIGNMENT_LEADING);
                                draw_text(&rt, &brush, &fonts.sub, cur_meta.label, d2d_rect(in_l + 120.0 * s, y, in_r - 2.0 * s, y + 16.0 * s), accent, DWRITE_TEXT_ALIGNMENT_TRAILING);
                                y += 20.0 * s;

                                let grid_top = y;
                                let grid_bottom = bottom_limit.max(grid_top + 40.0 * s);
                                let view_h = (grid_bottom - grid_top).max(1.0);
                                let grid_vp = d2d_rect(in_l, grid_top, in_r, grid_bottom);
                                next_wp_viewport = grid_vp;

                                let col_gap = 8.0 * s;
                                let row_gap = 8.0 * s;
                                let sb_track_w = 5.0 * s;
                                let grid_w = (in_w - sb_track_w - 3.0 * s).max(120.0 * s);
                                let card_w = (grid_w - col_gap) * 0.5;
                                let thumb_pad = 4.0 * s;
                                let thumb_w = (card_w - thumb_pad * 2.0).max(40.0 * s);
                                let thumb_h = thumb_w * 9.0 / 16.0;
                                let lbl_h = 22.0 * s;
                                let card_h = thumb_pad + thumb_h + lbl_h;
                                let row_count = (qlink_advanced::privacy_wallpapers::PRIVACY_WALLPAPERS.len() + 1) / 2;
                                let content_h = if row_count > 0 {
                                    row_count as f32 * card_h + (row_count - 1) as f32 * row_gap
                                } else {
                                    0.0
                                };
                                let max_scroll = (content_h - view_h).max(0.0);
                                next_wp_max_scroll = max_scroll;
                                let scroll_y = initial_wp_scroll_y.clamp(0.0, max_scroll);

                                rt.PushAxisAlignedClip(&grid_vp, D2D1_ANTIALIAS_MODE_PER_PRIMITIVE);
                                for (idx, item) in qlink_advanced::privacy_wallpapers::PRIVACY_WALLPAPERS.iter().enumerate() {
                                    let row_i = idx / 2;
                                    let col_i = idx % 2;
                                    let cx0 = in_l + col_i as f32 * (card_w + col_gap);
                                    let cy0 = grid_top + row_i as f32 * (card_h + row_gap) - scroll_y;
                                    let card_rc = d2d_rect(cx0, cy0, cx0 + card_w, cy0 + card_h);
                                    if card_rc.bottom < grid_top || card_rc.top > grid_bottom {
                                        continue;
                                    }

                                    let hit_id = UiHitId::SelectPrivacyWallpaper(idx);
                                    let sel = item.id == cur_wp;
                                    let hov = hovered_now == hit_id;
                                    let bg = if sel {
                                        if hov { rgba(24, 138, 255, 0.34 * ui_a) } else { active_bg }
                                    } else if hov {
                                        card_hov
                                    } else {
                                        card_bg
                                    };
                                    fill_rrect(&rt, &brush, card_rc, 10.0 * s, bg);

                                    let thumb_rc = d2d_rect(
                                        cx0 + thumb_pad,
                                        cy0 + thumb_pad,
                                        cx0 + card_w - thumb_pad,
                                        cy0 + thumb_pad + thumb_h,
                                    );
                                    if let Some(Some(bmp)) = wp_thumbs.get(idx) {
                                        rt.DrawBitmap(
                                            bmp,
                                            Some(&thumb_rc),
                                            ui_a,
                                            D2D1_BITMAP_INTERPOLATION_MODE_LINEAR,
                                            None,
                                        );
                                    } else {
                                        fill_rrect(&rt, &brush, thumb_rc, 6.0 * s, rgba(6, 8, 12, ui_a));
                                        draw_vector_icon(
                                            &factory,
                                            &rt,
                                            &brush,
                                            st_ref,
                                            IconKind::Lock,
                                            (thumb_rc.left + thumb_rc.right) * 0.5,
                                            (thumb_rc.top + thumb_rc.bottom) * 0.5,
                                            13.0 * s,
                                            rgba(164, 172, 188, 0.72 * ui_a),
                                        );
                                    }
                                    stroke_rrect(
                                        &rt,
                                        &brush,
                                        thumb_rc,
                                        6.0 * s,
                                        if sel { rgba(0, 122, 255, 0.85 * ui_a) } else { rgba(255, 255, 255, 0.12 * ui_a) },
                                        if sel { 1.4 * s } else { 0.8 * s },
                                    );

                                    if sel {
                                        stroke_rrect(&rt, &brush, card_rc, 10.0 * s, rgba(0, 122, 255, 0.78 * ui_a), 1.3 * s);
                                        let chk_r = 7.5 * s;
                                        let chk_x = thumb_rc.right - chk_r - 3.0 * s;
                                        let chk_y = thumb_rc.top + chk_r + 3.0 * s;
                                        brush.SetColor(&rgba(0, 122, 255, 0.96 * ui_a));
                                        rt.FillEllipse(&D2D1_ELLIPSE { point: d2d_pt(chk_x, chk_y), radiusX: chk_r, radiusY: chk_r }, &brush);
                                        draw_vector_icon(&factory, &rt, &brush, st_ref, IconKind::Check, chk_x, chk_y, 7.0 * s, rgba(255, 255, 255, ui_a));
                                    }

                                    let lbl_rc = d2d_rect(cx0 + 3.0 * s, thumb_rc.bottom + 1.0 * s, cx0 + card_w - 3.0 * s, card_rc.bottom - 1.0 * s);
                                    draw_text(
                                        &rt,
                                        &brush,
                                        if sel { &fonts.body_bold } else { &fonts.tile },
                                        item.label,
                                        lbl_rc,
                                        if sel { rgba(96, 172, 255, ui_a) } else { txt_pri },
                                        DWRITE_TEXT_ALIGNMENT_CENTER,
                                    );

                                    let hit_top = card_rc.top.max(grid_top);
                                    let hit_bot = card_rc.bottom.min(grid_bottom);
                                    if hit_bot > hit_top + 4.0 * s {
                                        push_hit(d2d_rect(card_rc.left, hit_top, card_rc.right, hit_bot), hit_id);
                                    }
                                }
                                rt.PopAxisAlignedClip();

                                if max_scroll > 1.0 {
                                    let track_x = in_r - sb_track_w;
                                    let thumb_bar_h = (view_h * (view_h / content_h)).clamp(24.0 * s, view_h * 0.85);
                                    let bar_y = grid_top + (scroll_y / max_scroll) * (view_h - thumb_bar_h);
                                    fill_rrect(
                                        &rt,
                                        &brush,
                                        d2d_rect(track_x + 1.0 * s, bar_y, in_r - 1.0 * s, bar_y + thumb_bar_h),
                                        2.0 * s,
                                        rgba(255, 255, 255, 0.24 * ui_a),
                                    );
                                }
                            }
                            DrawerPage::Tools => {
                                let files_rc = d2d_rect(in_l, y, in_r, y + row_h);
                                fill_rrect(&rt, &brush, files_rc, 11.0 * s, if hovered_now == UiHitId::OpenFiles { card_hov } else { card_bg });
                                draw_vector_icon(&factory, &rt, &brush, st_ref, IconKind::Folder, in_l + 18.0 * s, y + row_h * 0.5, 15.0 * s, accent);
                                draw_text(&rt, &brush, &fonts.body, "打开本机下载目录", d2d_rect(in_l + 36.0 * s, y, in_r - 24.0 * s, y + row_h), txt_pri, DWRITE_TEXT_ALIGNMENT_LEADING);
                                draw_vector_icon(&factory, &rt, &brush, st_ref, IconKind::ChevronRight, in_r - 13.0 * s, y + row_h * 0.5, 11.0 * s, txt_sec);
                                push_hit(files_rc, UiHitId::OpenFiles);
                                y += row_h + 14.0 * s;

                                draw_text(&rt, &brush, &fonts.section, "被控电脑快捷打开", d2d_rect(in_l + 2.0 * s, y, in_r, y + 16.0 * s), txt_sec, DWRITE_TEXT_ALIGNMENT_LEADING);
                                y += 20.0 * s;
                                let quick_apps = [
                                    (UiHitId::LaunchExplorer, IconKind::Folder, "资源管理器"),
                                    (UiHitId::LaunchNotepad, IconKind::Clipboard, "记事本"),
                                    (UiHitId::LaunchCalc, IconKind::Grid, "计算器"),
                                    (UiHitId::TaskManager, IconKind::Sliders, "任务管理器"),
                                    (UiHitId::LaunchSettings, IconKind::Displays, "系统设置"),
                                ];
                                fill_rrect(&rt, &brush, d2d_rect(in_l, y, in_r, y + row_h * quick_apps.len() as f32), 11.0 * s, card_bg);
                                for (i, (id, ic, lbl)) in quick_apps.iter().enumerate() {
                                    let ry = y + i as f32 * row_h;
                                    let rrc = d2d_rect(in_l, ry, in_r, ry + row_h);
                                    if hovered_now == *id { fill_rrect(&rt, &brush, rrc, 9.0 * s, card_hov); }
                                    draw_vector_icon(&factory, &rt, &brush, st_ref, *ic, in_l + 18.0 * s, ry + row_h * 0.5, 15.0 * s, txt_sec);
                                    draw_text(&rt, &brush, &fonts.body, lbl, d2d_rect(in_l + 36.0 * s, ry, in_r - 24.0 * s, ry + row_h), txt_pri, DWRITE_TEXT_ALIGNMENT_LEADING);
                                    draw_vector_icon(&factory, &rt, &brush, st_ref, IconKind::ChevronRight, in_r - 13.0 * s, ry + row_h * 0.5, 11.0 * s, txt_sec);
                                    if i < quick_apps.len() - 1 {
                                        brush.SetColor(&div_col);
                                        rt.DrawLine(d2d_pt(in_l + 36.0 * s, ry + row_h), d2d_pt(in_r - 10.0 * s, ry + row_h), &brush, 0.8 * s, None);
                                    }
                                    push_hit(rrc, *id);
                                }
                            }
                            DrawerPage::More => {
                                fill_rrect(&rt, &brush, d2d_rect(in_l, y, in_r, y + row_h * 2.0), 11.0 * s, card_bg);
                                let net_r = d2d_rect(in_l, y, in_r, y + row_h);
                                if hovered_now == UiHitId::NavNetwork { fill_rrect(&rt, &brush, net_r, 9.0 * s, card_hov); }
                                draw_vector_icon(&factory, &rt, &brush, st_ref, IconKind::Signal, in_l + 18.0 * s, y + row_h * 0.5, 15.0 * s, txt_sec);
                                draw_text(&rt, &brush, &fonts.body, "网络状态", d2d_rect(in_l + 36.0 * s, y, in_r - 86.0 * s, y + row_h), txt_pri, DWRITE_TEXT_ALIGNMENT_LEADING);
                                draw_text(&rt, &brush, &fonts.sub, &format!("{:.0} ms", ui.rtt_ms), d2d_rect(in_r - 84.0 * s, y, in_r - 24.0 * s, y + row_h), if ui.is_relay_only { rgba(255, 180, 0, 1.0) } else { txt_sec }, DWRITE_TEXT_ALIGNMENT_TRAILING);
                                draw_vector_icon(&factory, &rt, &brush, st_ref, IconKind::ChevronRight, in_r - 13.0 * s, y + row_h * 0.5, 11.0 * s, txt_sec);
                                push_hit(net_r, UiHitId::NavNetwork);
                                brush.SetColor(&div_col);
                                rt.DrawLine(d2d_pt(in_l + 36.0 * s, y + row_h), d2d_pt(in_r - 10.0 * s, y + row_h), &brush, 0.8 * s, None);

                                let hud_r = d2d_rect(in_l, y + row_h, in_r, y + row_h * 2.0);
                                if hovered_now == UiHitId::ToggleNetHud { fill_rrect(&rt, &brush, hud_r, 9.0 * s, card_hov); }
                                draw_vector_icon(&factory, &rt, &brush, st_ref, IconKind::Displays, in_l + 18.0 * s, y + row_h * 1.5, 15.0 * s, txt_sec);
                                draw_text(&rt, &brush, &fonts.body, "桌面显示网络状态", d2d_rect(in_l + 36.0 * s, y + row_h, in_r - 56.0 * s, y + row_h * 2.0), txt_pri, DWRITE_TEXT_ALIGNMENT_LEADING);
                                draw_toggle_switch(&rt, &brush, d2d_rect(in_r - 48.0 * s, y + row_h + 10.0 * s, in_r - 12.0 * s, y + row_h + 30.0 * s), ui.show_net_hud);
                                push_hit(hud_r, UiHitId::ToggleNetHud);

                                if cfg!(feature = "dev-telemetry") {
                                    let at_y = y + row_h * 2.0 + 12.0 * s;
                                    let at_r = d2d_rect(in_l, at_y, in_r, at_y + row_h);
                                    let at_bg = if ui.autotest_running {
                                        if hovered_now == UiHitId::ToggleAutoTest { rgba(220, 38, 38, 0.52) } else { rgba(220, 38, 38, 0.34) }
                                    } else if hovered_now == UiHitId::ToggleAutoTest {
                                        rgba(2, 132, 199, 0.45)
                                    } else {
                                        rgba(2, 132, 199, 0.24)
                                    };
                                    fill_rrect(&rt, &brush, at_r, 11.0 * s, at_bg);
                                    stroke_rrect(&rt, &brush, at_r, 11.0 * s, if ui.autotest_running { rgba(248, 113, 113, 0.72) } else { rgba(56, 189, 248, 0.65) }, 1.0 * s);
                                    draw_vector_icon(&factory, &rt, &brush, st_ref, IconKind::Refresh, in_l + 18.0 * s, at_y + row_h * 0.5, 15.0 * s, if ui.autotest_running { rgba(254, 202, 202, 1.0) } else { rgba(125, 211, 252, 1.0) });
                                    draw_text(&rt, &brush, &fonts.body_bold, if ui.autotest_running { "停止 PC 端全功能自测" } else { "Dev 一键全功能自测 (10阶段)" }, d2d_rect(in_l + 36.0 * s, at_y, in_r - 12.0 * s, at_y + row_h), rgba(248, 250, 252, 1.0), DWRITE_TEXT_ALIGNMENT_LEADING);
                                    push_hit(at_r, UiHitId::ToggleAutoTest);
                                }
                            }
                            DrawerPage::SystemActions => {
                                let acts = [
                                    (UiHitId::LockWorkstation, IconKind::Lock, "锁定桌面", "Win+L"),
                                    (UiHitId::RebootHost, IconKind::Refresh, if pending_power == Some(UiHitId::RebootHost) { "再次点击确认重启" } else { "重启电脑" }, if pending_power == Some(UiHitId::RebootHost) { "确认执行" } else { "远程重启" }),
                                    (UiHitId::ShutdownHost, IconKind::Power, if pending_power == Some(UiHitId::ShutdownHost) { "再次点击确认关机" } else { "关机" }, if pending_power == Some(UiHitId::ShutdownHost) { "确认执行" } else { "远程关机" }),
                                    (UiHitId::TaskManager, IconKind::Sliders, "任务管理器", "Ctrl+Shift+Esc"),
                                    (UiHitId::SendCad, IconKind::Shield, "发送安全组合键", "Ctrl+Alt+Del"),
                                    (UiHitId::ShowAllWindows, IconKind::Grid, "展开所有窗口", "Win+Tab"),
                                    (UiHitId::ShowDesktop, IconKind::Displays, "显示桌面", "Win+D"),
                                    (UiHitId::SwitchWindow, IconKind::Displays, "切换应用窗口", "Alt+Tab"),
                                ];
                                fill_rrect(&rt, &brush, d2d_rect(in_l, y, in_r, y + row_h * acts.len() as f32), 11.0 * s, card_bg);
                                for (i, (id, ic, lbl, key_hint)) in acts.iter().enumerate() {
                                    let ry = y + i as f32 * row_h;
                                    let rrc = d2d_rect(in_l, ry, in_r, ry + row_h);
                                    let armed = pending_power == Some(*id);
                                    if armed {
                                        fill_rrect(&rt, &brush, rrc, 9.0 * s, rgba(215, 48, 48, 0.34));
                                    } else if hovered_now == *id {
                                        fill_rrect(&rt, &brush, rrc, 9.0 * s, card_hov);
                                    }
                                    let ic_col = if armed || *id == UiHitId::ShutdownHost { rgba(255, 86, 82, 0.98) } else { txt_sec };
                                    let lbl_col = if armed { rgba(255, 130, 120, 1.0) } else { txt_pri };
                                    draw_vector_icon(&factory, &rt, &brush, st_ref, *ic, in_l + 18.0 * s, ry + row_h * 0.5, 15.0 * s, ic_col);
                                    draw_text(&rt, &brush, if armed { &fonts.body_bold } else { &fonts.body }, lbl, d2d_rect(in_l + 36.0 * s, ry, in_r - 96.0 * s, ry + row_h), lbl_col, DWRITE_TEXT_ALIGNMENT_LEADING);
                                    draw_text(&rt, &brush, &fonts.sub, key_hint, d2d_rect(in_r - 102.0 * s, ry, in_r - 12.0 * s, ry + row_h), if armed { rgba(255, 130, 120, 0.96) } else { txt_sec }, DWRITE_TEXT_ALIGNMENT_TRAILING);
                                    if i < acts.len() - 1 {
                                        brush.SetColor(&div_col);
                                        rt.DrawLine(d2d_pt(in_l + 36.0 * s, ry + row_h), d2d_pt(in_r - 10.0 * s, ry + row_h), &brush, 0.8 * s, None);
                                    }
                                    push_hit(rrc, *id);
                                }
                            }
                            DrawerPage::Network => {
                                let enc_tag = if ui.host_encoder.is_empty() {
                                    "H.264".to_string()
                                } else if ui.host_encoder_hw {
                                    "硬件编码".to_string()
                                } else {
                                    "软件编码".to_string()
                                };
                                let pipe_label = if nv12_shader {
                                    format!("{} · NV12+CAS", if ui.host_encoder_hw { "硬编" } else { "H.264" })
                                } else if dxgi_zc {
                                    format!("{} · DXGI", enc_tag)
                                } else {
                                    format!("{} · D2D", enc_tag)
                                };
                                let kvs = [
                                    ("连接线路", if ui.route_label.is_empty() { "直连".into() } else { ui.route_label.clone() }),
                                    ("编解码管线", pipe_label),
                                    ("网络延迟", format!("{:.1} ms", ui.rtt_ms)),
                                    ("采集 Cap", format!("{:.1} / {:.1} ms", ui.cap_p50_ms, ui.cap_p99_ms)),
                                    ("编码 Enc", format!("{:.1} / {:.1} ms", ui.enc_p50_ms, ui.enc_p99_ms)),
                                    ("网络+FEC", format!("{:.1} / {:.1} ms", ui.net_fec_p50_ms, ui.net_fec_p99_ms)),
                                    ("解码 Dec", format!("{:.1} / {:.1} ms", ui.dec_p50_ms, ui.dec_p99_ms)),
                                    ("呈现 Pres", format!("{:.1}/{:.1}ms ±{:.1}", ui.present_p50_ms, ui.present_p99_ms, ui.present_jitter_p99_ms)),
                                    ("光标模式", if ui.mouse_locked { "锁鼠 (C+A+S退出)".into() } else if ui.hw_cursor_active { "硬件光标 (0ms)".into() } else { "D2D 虚拟光标".into() }),
                                    ("丢包率", format!("{:.1}% · FEC {}", ui.loss_pct, ui.fec_frames)),
                                    ("当前帧率", format!("{:.0} FPS · {:.1}M", ui.fps, ui.mbps)),
                                    ("画面分辨率", format!("{}×{} · {}", live_w, live_h, format_bytes_mb(ui.bytes_rx_total))),
                                ];
                                let kh = 24.5 * s;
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
                    rt.PopAxisAlignedClip();
                    ov.wp_viewport_rect = next_wp_viewport;
                    ov.wp_max_scroll = next_wp_max_scroll;
                    ov.wp_scroll_y = ov.wp_scroll_y.clamp(0.0, next_wp_max_scroll);
                }

                // ==================== 5. Unified Direct2D Virtual Mouse Cursor (Fallback Only!) ====================
                // Phase 1.2 + R7: Completely skipped when Native Win32 Hardware Cursor Passthrough is active (0ms lag)!
                let hw_cur_on = state.hw_cursor_active.load(Ordering::Acquire);
                let mouse_locked = state.mouse_locked.load(Ordering::Acquire);
                if !ui.view_only
                    && !hw_cur_on
                    && !mouse_locked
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

            if nv12_shader {
                let end_ok = rt.EndDraw(None, None).is_ok();
                if end_ok {
                    if let (Some(ref pres), Some(ref dc)) = (&renderer.presenter, &renderer.d2d_dc) {
                        pres.end_offscreen_ui_paint(dc);
                    }
                }
                drop(_d3d_ctx_guard);
                if !end_ok {
                    renderer.invalidate_device();
                }
            } else {
                drop(_d3d_ctx_guard);
                let vsync_on = state.vsync_enabled.load(Ordering::Acquire);
                renderer.end_draw_and_present(&rt, vsync_on);
            }
            let _ = EndPaint(hwnd, &ps);
        }
    }

    /// Phase 1.2 + R7: Applies native Win32 hardware `HCURSOR` (0ms visual lag) ONLY when
    /// pointer is inside `video_rect`, not over UI, not view-only, not RawInput-locked, and
    /// Host confirmed cursor omission (`FLAG_CURSOR_OMITTED`). Returns `true` if HW cursor active.
    unsafe fn apply_native_hw_cursor(hwnd: HWND, state: &SharedState, x: f32, y: f32) -> bool {
        if !state.host_cursor_omitted.load(Ordering::Acquire)
            || state.mouse_locked.load(Ordering::Acquire)
            || !state.has_frame.load(Ordering::Acquire)
        {
            state.hw_cursor_active.store(false, Ordering::Release);
            return false;
        }
        let view_only = state.ui_state.lock().map(|u| u.view_only).unwrap_or(false);
        if view_only {
            state.hw_cursor_active.store(false, Ordering::Release);
            return false;
        }
        let mut rc = RECT::default();
        let _ = GetClientRect(hwnd, &mut rc);
        let cw = (rc.right - rc.left).max(1) as f32;
        let ch = (rc.bottom - rc.top).max(1) as f32;
        let (fw, fh) = state
            .frame
            .lock()
            .map(|fb| (fb.width, fb.height))
            .unwrap_or((0, 0));
        if fw == 0 || fh == 0 {
            state.hw_cursor_active.store(false, Ordering::Release);
            return false;
        }
        let fill = state.interact.lock().map(|ov| ov.scale_fill).unwrap_or(false);
        let vr = compute_video_rect(cw, ch, fw, fh, fill);
        if !pt_in_d2d(vr, x, y) {
            state.hw_cursor_active.store(false, Ordering::Release);
            return false;
        }
        let resolved = state.hw_cursor.lock().ok().and_then(|mut hc| {
            hc.resolve_hcursor(vr.right - vr.left, vr.bottom - vr.top, fw, fh)
        });
        match resolved {
            Some(opt_hc) => {
                if let Some(hc) = opt_hc {
                    SetCursor(hc);
                } else {
                    SetCursor(None);
                }
                state.hw_cursor_active.store(true, Ordering::Release);
                true
            }
            None => {
                // Oversized cursor (>64x64) or creation error: smooth fallback!
                state.hw_cursor_active.store(false, Ordering::Release);
                false
            }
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
                        let (in_client, over_ui, hovered, mx, my) = state
                            .interact
                            .lock()
                            .map(|ov| {
                                (
                                    ov.mouse_in_client,
                                    is_over_overlay(&ov, ov.mouse_x, ov.mouse_y),
                                    ov.hovered,
                                    ov.mouse_x,
                                    ov.mouse_y,
                                )
                            })
                            .unwrap_or((false, false, UiHitId::None, 0.0, 0.0));
                        if state.mouse_locked.load(Ordering::Acquire) {
                            SetCursor(None);
                            return LRESULT(1);
                        }
                        if has_frame && !view_only && in_client && !over_ui {
                            // Phase 1.2 + R7: Prefer 0ms native Win32 hardware cursor when gated!
                            if apply_native_hw_cursor(hwnd, state, mx, my) {
                                return LRESULT(1);
                            }
                            // Fallback: hide local cursor and render unified Direct2D Virtual Cursor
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
                        let hw_cur = state.hw_cursor_active.load(Ordering::Acquire);
                        let view_only = state.ui_state.lock().map(|u| u.view_only).unwrap_or(false);
                        let animating = state
                            .interact
                            .lock()
                            .map(|ov| ov.is_animating(view_only))
                            .unwrap_or(false);
                        // Flush any throttled annotation deltas & retire expired local bridge strokes
                        flush_annotation_delta(state, false);
                        let ann_pruned = state
                            .annotate_draw
                            .lock()
                            .map(|mut ann| {
                                let before = ann.recent_strokes.len();
                                if before == 0 {
                                    return false;
                                }
                                let now = Instant::now();
                                ann.recent_strokes.retain(|(_, ts)| {
                                    now.saturating_duration_since(*ts) < ANN_LOCAL_BRIDGE_TTL
                                });
                                ann.recent_strokes.len() != before
                            })
                            .unwrap_or(false);
                        // Tick smooth 60Hz animation during connecting, toolbar/drawer transitions,
                        // local annotation fade-out, OR while animated virtual cursor is shown
                        if !has_frame
                            || animating
                            || ann_pruned
                            || (!hw_cur && (shape_id == 3 || shape_id == 11))
                        {
                            let _ = InvalidateRect(hwnd, None, false);
                        }
                    }
                }
                return LRESULT(0);
            }
            WM_APP_FRAME | WM_APP_UI_SYNC => {
                let _ = InvalidateRect(hwnd, None, false);
                return LRESULT(0);
            }
            WM_APP_CURSOR => {
                if let Some(state) = get_state(hwnd) {
                    let (in_client, over_ui, mx, my) = state
                        .interact
                        .lock()
                        .map(|ov| {
                            (
                                ov.mouse_in_client,
                                is_over_overlay(&ov, ov.mouse_x, ov.mouse_y),
                                ov.mouse_x,
                                ov.mouse_y,
                            )
                        })
                        .unwrap_or((false, false, 0.0, 0.0));
                    let was_hw = state.hw_cursor_active.load(Ordering::Acquire);
                    let now_hw = if in_client && !over_ui {
                        apply_native_hw_cursor(hwnd, state, mx, my)
                    } else {
                        false
                    };
                    // Repaint UI only when virtual cursor fallback is active or transitioning modes!
                    if !now_hw || !was_hw {
                        let _ = InvalidateRect(hwnd, None, false);
                    }
                }
                return LRESULT(0);
            }
            WM_APP_TOGGLE_LOCK => {
                if let Some(state) = get_state(hwnd) {
                    let currently_locked = state.mouse_locked.load(Ordering::Acquire);
                    if currently_locked {
                        if let Ok(mut g) = state.raw_input_lock.lock() {
                            g.unlock();
                        }
                        state.mouse_locked.store(false, Ordering::Release);
                        let _ = state.shortcut_tx.try_send(ViewerShortcutAction::ReleaseAllInput);
                        if let Ok(mut slot) = state.nudge_pill.lock() {
                            *slot = Some((
                                "已释放游戏锁鼠模式".to_string(),
                                Instant::now() + Duration::from_secs(3),
                            ));
                        }
                    } else if state.has_frame.load(Ordering::Acquire) {
                        let mut cr = RECT::default();
                        let _ = GetClientRect(hwnd, &mut cr);
                        let mut tl = POINT { x: cr.left, y: cr.top };
                        let mut br = POINT { x: cr.right, y: cr.bottom };
                        let _ = windows::Win32::Graphics::Gdi::ClientToScreen(hwnd, &mut tl);
                        let _ = windows::Win32::Graphics::Gdi::ClientToScreen(hwnd, &mut br);
                        let screen_rc = RECT {
                            left: tl.x,
                            top: tl.y,
                            right: br.x,
                            bottom: br.y,
                        };
                        let locked = state
                            .raw_input_lock
                            .lock()
                            .map(|mut g| g.lock(hwnd, screen_rc))
                            .unwrap_or(false);
                        state.mouse_locked.store(locked, Ordering::Release);
                        if locked {
                            if let Ok(mut slot) = state.nudge_pill.lock() {
                                *slot = Some((
                                    "游戏锁鼠已开启 · 按 Ctrl+Alt+Shift 随时退出".to_string(),
                                    Instant::now() + Duration::from_secs(5),
                                ));
                            }
                        }
                    }
                    let _ = InvalidateRect(hwnd, None, false);
                }
                return LRESULT(0);
            }
            WM_INPUT => {
                if let Some(state) = get_state(hwnd) {
                    if state.mouse_locked.load(Ordering::Acquire)
                        && state.has_frame.load(Ordering::Acquire)
                    {
                        let view_only = state.ui_state.lock().map(|u| u.view_only).unwrap_or(false);
                        if !view_only {
                            if let Some((dx, dy)) =
                                crate::hw_cursor::win::RawInputLockGuard::decode_wm_input_mouse(
                                    lparam.0,
                                )
                            {
                                let _ = state.fast_rel_tx.try_send((dx, dy));
                            }
                        }
                    }
                }
                return DefWindowProcW(hwnd, msg, wparam, lparam);
            }
            WM_KILLFOCUS => {
                if let Some(state) = get_state(hwnd) {
                    // R8 + Remote Office Typing: focus loss ALWAYS unlocks mouse & releases all remote keys!
                    if state.mouse_locked.swap(false, Ordering::AcqRel) {
                        if let Ok(mut g) = state.raw_input_lock.lock() {
                            g.unlock();
                        }
                    }
                    let _ = state.shortcut_tx.try_send(ViewerShortcutAction::ReleaseAllInput);
                    let _ = InvalidateRect(hwnd, None, false);
                }
                return LRESULT(0);
            }
            WM_ACTIVATEAPP => {
                if wparam.0 == 0 {
                    if let Some(state) = get_state(hwnd) {
                        if state.mouse_locked.swap(false, Ordering::AcqRel) {
                            if let Ok(mut g) = state.raw_input_lock.lock() {
                                g.unlock();
                            }
                        }
                        let _ = state.shortcut_tx.try_send(ViewerShortcutAction::ReleaseAllInput);
                    }
                }
                return DefWindowProcW(hwnd, msg, wparam, lparam);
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
                    let cw = (rc.right - rc.left).max(1) as f32;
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

                        // Auto-reveal unpinned UU-style Top Bar only on centered 360px x 6px dwell (>=120ms)
                        // or while hovering expanded bar (+14px vertical hysteresis), avoiding browser-tab misfires!
                        if !ov.topbar_pinned {
                            let now = Instant::now();
                            let bar_visible = now < ov.topbar_hover_until || ov.topbar_anim > 0.15;
                            let in_center_trigger = y <= 6.0 && (x - cw * 0.5).abs() <= 180.0;
                            let in_bar_hysteresis = bar_visible
                                && x >= ov.topbar_rect.left - 10.0
                                && x <= ov.topbar_rect.right + 10.0
                                && y <= ov.topbar_rect.bottom + 14.0;
                            if in_bar_hysteresis {
                                ov.topbar_dwell_since = None;
                                ov.topbar_hover_until = now + Duration::from_millis(350);
                            } else if in_center_trigger {
                                let since = *ov.topbar_dwell_since.get_or_insert(now);
                                if now.saturating_duration_since(since) >= Duration::from_millis(120) {
                                    let was_hidden = now >= ov.topbar_hover_until;
                                    ov.topbar_hover_until = now + Duration::from_millis(1200);
                                    if was_hidden {
                                        ov.last_anim_tick = now;
                                        need_repaint = true;
                                    }
                                }
                            } else {
                                ov.topbar_dwell_since = None;
                            }
                        }
                        if ov.fab_dragging {
                            let dy = y - ov.fab_press_pt.1;
                            if dy.abs() > 4.0 || (x - ov.fab_press_pt.0).abs() > 4.0 {
                                ov.fab_drag_moved = true;
                            }
                            ov.fab_y_ratio = (ov.fab_press_y_ratio + dy / ch).clamp(0.10, 0.90);
                            handled_by_ui = true;
                            need_repaint = true;
                        } else if ov.wp_dragging {
                            let dy = y - ov.wp_press_pt.1;
                            if dy.abs() > 6.0 || (x - ov.wp_press_pt.0).abs() > 6.0 {
                                ov.wp_drag_moved = true;
                            }
                            ov.wp_scroll_y = (ov.wp_press_scroll_y - dy).clamp(0.0, ov.wp_max_scroll);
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
                                || pt_in_d2d(ov.topbar_rect, x, y)
                            {
                                handled_by_ui = true;
                            }
                        }
                    }

                    // Coalesced 0-RTT mouse transport + gated 0ms native Win32 HW cursor passthrough!
                    // When annotate_mode is active (works in BOTH Controller & Viewer mode!), dragging
                    // left mouse records normalized points and streams strokes to Host's physical screen.
                    let annotate_on = state.annotate_mode.load(Ordering::Acquire);
                    let view_only = state.ui_state.lock().map(|u| u.view_only).unwrap_or(false);
                    if annotate_on && !handled_by_ui && state.has_frame.load(Ordering::Relaxed) {
                        state.hw_cursor_active.store(false, Ordering::Release);
                        if let Ok(cur) = LoadCursorW(None, IDC_CROSS) {
                            SetCursor(cur);
                        }
                        let mut added_pt = false;
                        if let Some((nx, ny)) = client_to_norm(hwnd, state, lparam) {
                            if let Ok(mut ann) = state.annotate_draw.lock() {
                                if ann.drawing {
                                    let push_it = ann.current_pts.last().is_none_or(|&(lx, ly)| {
                                        let dx = nx - lx;
                                        let dy = ny - ly;
                                        dx * dx + dy * dy >= 0.0035 * 0.0035
                                    });
                                    if push_it && ann.current_pts.len() < MAX_LOCAL_ANN_POINTS {
                                        ann.current_pts.push((nx, ny));
                                        added_pt = true;
                                    }
                                }
                            }
                        }
                        if added_pt {
                            flush_annotation_delta(state, false);
                            need_repaint = true;
                        }
                    } else if state.mouse_locked.load(Ordering::Acquire) {
                        // RawInput WM_INPUT handles relative deltas while locked; keep local cursor hidden.
                        SetCursor(None);
                    } else if !handled_by_ui && !view_only && state.has_frame.load(Ordering::Relaxed) {
                        if !apply_native_hw_cursor(hwnd, state, x, y) {
                            SetCursor(None);
                            if let Ok(mut ov) = state.interact.lock() {
                                if ov.last_cursor_paint.elapsed() >= Duration::from_millis(16) {
                                    ov.last_cursor_paint = Instant::now();
                                    need_repaint = true;
                                }
                            }
                        }
                        if let Some((nx, ny)) = client_to_norm(hwnd, state, lparam) {
                            state.fast_mouse.set(nx, ny);
                        }
                    } else if handled_by_ui {
                        state.hw_cursor_active.store(false, Ordering::Release);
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
                            && ov.page == DrawerPage::PrivacyWallpaper
                            && ov.wp_max_scroll > 0.5
                            && pt_in_d2d(ov.wp_viewport_rect, x, y)
                        {
                            ov.wp_dragging = true;
                            ov.wp_drag_moved = false;
                            ov.wp_press_pt = (x, y);
                            ov.wp_press_scroll_y = ov.wp_scroll_y;
                            let _ = SetCapture(hwnd);
                            return LRESULT(0);
                        }
                        if ov.sidebar_open
                            && !pt_in_d2d(ov.sidebar_rect, x, y)
                            && !pt_in_d2d(ov.topbar_rect, x, y)
                            && hit == UiHitId::None
                        {
                            ov.sidebar_open = false;
                            ov.page = DrawerPage::Main;
                            ov.last_anim_tick = Instant::now();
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
                    let _ = SetFocus(hwnd);
                    if state.annotate_mode.load(Ordering::Acquire) && state.has_frame.load(Ordering::Relaxed) {
                        if let Some((nx, ny)) = client_to_norm(hwnd, state, lparam) {
                            let sid = state
                                .annotate_stroke_id
                                .fetch_add(1, Ordering::AcqRel)
                                .wrapping_add(1);
                            if let Ok(mut ann) = state.annotate_draw.lock() {
                                ann.drawing = true;
                                ann.stroke_id = sid;
                                ann.current_pts.clear();
                                ann.current_pts.push((nx, ny));
                                ann.sent_len = 0;
                            }
                            let _ = SetCapture(hwnd);
                            flush_annotation_delta(state, true);
                            let _ = InvalidateRect(hwnd, None, false);
                        }
                        return LRESULT(0);
                    }
                    let view_only = state.ui_state.lock().map(|u| u.view_only).unwrap_or(false);
                    if !view_only && state.has_frame.load(Ordering::Relaxed) {
                        if !state.mouse_locked.load(Ordering::Acquire) {
                            if let Some((nx, ny)) = client_to_norm(hwnd, state, lparam) {
                                let _ = state.fast_mouse.take();
                                let _ = state.input_tx.try_send(InputEvent {
                                    event: Some(InputKind::MouseAbs(MouseMoveAbs { x: nx, y: ny, seq: 0 })),
                                });
                            }
                        }
                        let _ = state.input_tx.try_send(InputEvent {
                            event: Some(InputKind::MouseButton(MouseButton {
                                button: 1,
                                pressed: true,
                                input_seq: 0,
                            })),
                        });
                        if !state.hw_cursor_active.load(Ordering::Acquire) {
                            let _ = InvalidateRect(hwnd, None, false);
                        }
                    }
                }
                return LRESULT(0);
            }
            WM_LBUTTONUP => {
                if let Some(state) = get_state(hwnd) {
                    let mut was_fab = false;
                    let mut was_moved = false;
                    let mut was_wp_drag = false;
                    let mut wp_moved = false;
                    let mut wp_tap_hit = UiHitId::None;
                    let mut was_remote_left_down = false;
                    let mut over_ui = false;
                    if let Ok(mut ov) = state.interact.lock() {
                        was_remote_left_down = ov.left_down;
                        ov.left_down = false;
                        let x = (lparam.0 & 0xFFFF) as i16 as f32;
                        let y = ((lparam.0 >> 16) & 0xFFFF) as i16 as f32;
                        if ov.fab_dragging {
                            was_fab = true;
                            was_moved = ov.fab_drag_moved;
                            ov.fab_dragging = false;
                            ov.fab_drag_moved = false;
                        }
                        if ov.wp_dragging {
                            was_wp_drag = true;
                            wp_moved = ov.wp_drag_moved;
                            ov.wp_dragging = false;
                            ov.wp_drag_moved = false;
                            if !wp_moved {
                                wp_tap_hit = hit_test_ui(&ov, x, y);
                            }
                        }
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
                    if was_wp_drag {
                        let _ = ReleaseCapture();
                        if !wp_moved && wp_tap_hit != UiHitId::None {
                            dispatch_ui_click(hwnd, state, wp_tap_hit);
                        } else {
                            let _ = InvalidateRect(hwnd, None, false);
                        }
                        return LRESULT(0);
                    }
                    if state.annotate_mode.load(Ordering::Acquire) {
                        flush_annotation_delta(state, true);
                        let was_drawing = state
                            .annotate_draw
                            .lock()
                            .map(|mut ann| {
                                let d = ann.drawing;
                                ann.drawing = false;
                                if !ann.current_pts.is_empty() {
                                    let finished = std::mem::take(&mut ann.current_pts);
                                    ann.recent_strokes.push((finished, Instant::now()));
                                }
                                ann.sent_len = 0;
                                d
                            })
                            .unwrap_or(false);
                        if was_drawing {
                            let _ = ReleaseCapture();
                            let _ = InvalidateRect(hwnd, None, false);
                        }
                        return LRESULT(0);
                    }
                    let view_only = state.ui_state.lock().map(|u| u.view_only).unwrap_or(false);
                    if (was_remote_left_down || !over_ui) && !view_only && state.has_frame.load(Ordering::Relaxed) {
                        let _ = state.input_tx.try_send(InputEvent {
                            event: Some(InputKind::MouseButton(MouseButton {
                                button: 1,
                                pressed: false,
                                input_seq: 0,
                            })),
                        });
                        if !state.hw_cursor_active.load(Ordering::Acquire) {
                            let _ = InvalidateRect(hwnd, None, false);
                        }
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
                    if state.annotate_mode.load(Ordering::Acquire) && button == 2 && pressed && !over_ui {
                        if let Ok(mut ann) = state.annotate_draw.lock() {
                            ann.drawing = false;
                            ann.current_pts.clear();
                            ann.sent_len = 0;
                            ann.recent_strokes.clear();
                        }
                        let disp = state.ui_state.lock().map(|u| u.active_display).unwrap_or(0);
                        let _ = state.annotation_tx.try_send(qlink_proto::control::AnnotationEvent {
                            op: qlink_proto::control::AnnotationOp::ClearSender as i32,
                            sender_id: String::new(),
                            sender_name: String::new(),
                            display_index: disp,
                            stroke_id: 0,
                            color_argb: 0,
                            thickness: 0.0,
                            ttl_ms: 0,
                            points: Vec::new(),
                        });
                        let _ = InvalidateRect(hwnd, None, false);
                        return LRESULT(0);
                    }
                    let view_only = state.ui_state.lock().map(|u| u.view_only).unwrap_or(false);
                    // Always deliver button-up releases so dragging over HUD/rail never sticks a remote button
                    if (!pressed || !over_ui) && !view_only && state.has_frame.load(Ordering::Relaxed) {
                        if !over_ui && !state.mouse_locked.load(Ordering::Acquire) {
                            if let Some((nx, ny)) = client_to_norm(hwnd, state, lparam) {
                                let _ = state.fast_mouse.take();
                                let _ = state.input_tx.try_send(InputEvent {
                                    event: Some(InputKind::MouseAbs(MouseMoveAbs { x: nx, y: ny, seq: 0 })),
                                });
                            }
                        }
                        let _ = state.input_tx.try_send(InputEvent {
                            event: Some(InputKind::MouseButton(MouseButton {
                                button,
                                pressed,
                                input_seq: 0,
                            })),
                        });
                        if !state.hw_cursor_active.load(Ordering::Acquire) {
                            let _ = InvalidateRect(hwnd, None, false);
                        }
                    }
                }
                return LRESULT(0);
            }
            WM_MOUSEWHEEL | WM_MOUSEHWHEEL_MSG => {
                if let Some(state) = get_state(hwnd) {
                    let delta = ((wparam.0 >> 16) & 0xFFFF) as i16;
                    let mut scrolled_drawer = false;
                    let mut over_ui = false;
                    if let Ok(mut ov) = state.interact.lock() {
                        if msg == WM_MOUSEWHEEL
                            && delta != 0
                            && ov.sidebar_open
                            && ov.page == DrawerPage::PrivacyWallpaper
                            && ov.wp_max_scroll > 0.5
                            && pt_in_d2d(ov.sidebar_rect, ov.mouse_x, ov.mouse_y)
                        {
                            let step = (delta as f32 / 120.0) * 56.0;
                            ov.wp_scroll_y = (ov.wp_scroll_y - step).clamp(0.0, ov.wp_max_scroll);
                            scrolled_drawer = true;
                        }
                        over_ui = is_over_overlay(&ov, ov.mouse_x, ov.mouse_y);
                    }
                    if scrolled_drawer {
                        let _ = InvalidateRect(hwnd, None, false);
                        return LRESULT(0);
                    }
                    let view_only = state.ui_state.lock().map(|u| u.view_only).unwrap_or(false);
                    if !over_ui && !view_only && state.has_frame.load(Ordering::Relaxed) {
                        // Phase 1.4 Trackpad Gestures: preserve exact raw i16 sub-detent WHEEL_DELTA
                        // for both vertical (WM_MOUSEWHEEL) & horizontal (WM_MOUSEHWHEEL) gestures!
                        if delta != 0 {
                            let (dx, dy) = if msg == WM_MOUSEHWHEEL_MSG {
                                (delta, 0i16)
                            } else {
                                (0i16, delta)
                            };
                            if state.fast_wheel_tx.try_send((dx, dy)).is_err() {
                                let _ = state.input_tx.try_send(InputEvent {
                                    event: Some(InputKind::MouseWheel(MouseWheel {
                                        dx: dx as i32,
                                        dy: dy as i32,
                                    })),
                                });
                            }
                        }
                    }
                }
                return LRESULT(0);
            }
            WM_KEYDOWN | WM_SYSKEYDOWN | WM_KEYUP | WM_SYSKEYUP => {
                if let Some(state) = get_state(hwnd) {
                    let pressed = matches!(msg, WM_KEYDOWN | WM_SYSKEYDOWN);
                    let raw_vk = wparam.0 as u32;
                    let scan = ((lparam.0 >> 16) & 0xFF) as u32;
                    let extended = ((lparam.0 >> 24) & 1) != 0;
                    let ctrl = (GetAsyncKeyState(0x11) as u16 & 0x8000) != 0;
                    let alt = (GetAsyncKeyState(0x12) as u16 & 0x8000) != 0;
                    let shift = (GetAsyncKeyState(0x10) as u16 & 0x8000) != 0;
                    let win = ((GetAsyncKeyState(0x5B) as u16 & 0x8000) != 0)
                        || ((GetAsyncKeyState(0x5C) as u16 & 0x8000) != 0);

                    // R8 Hard Escape Hotkey: `Ctrl+Alt+Shift` ALWAYS unlocks RawInput mouse lock & releases held keys!
                    if pressed && ctrl && alt && shift {
                        if state.mouse_locked.swap(false, Ordering::AcqRel) {
                            if let Ok(mut g) = state.raw_input_lock.lock() {
                                g.unlock();
                            }
                            let _ = state.shortcut_tx.try_send(ViewerShortcutAction::ReleaseAllInput);
                            if let Ok(mut slot) = state.nudge_pill.lock() {
                                *slot = Some((
                                    "已通过 Ctrl+Alt+Shift 释放鼠标锁定与按键".to_string(),
                                    Instant::now() + Duration::from_secs(4),
                                ));
                            }
                            let _ = InvalidateRect(hwnd, None, false);
                            return LRESULT(0);
                        }
                    }

                    // Ctrl+Alt+L toggles Fullscreen-Game RawInput Mouse Lock cleanly
                    if pressed && ctrl && alt && !shift && !win && raw_vk == 0x4C {
                        let _ = PostMessageW(hwnd, WM_APP_TOGGLE_LOCK, WPARAM(0), LPARAM(0));
                        return LRESULT(0);
                    }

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
                    // Skip IME composition sentinel VK_PROCESSKEY (0xE5) and unassigned 0xFF;
                    // committed Unicode / CJK characters arrive via WM_CHAR / WM_IME_CHAR below.
                    if !view_only
                        && state.has_frame.load(Ordering::Relaxed)
                        && raw_vk != 0xE5
                        && raw_vk != 0xFF
                    {
                        let vk = remap_modifier_vk(raw_vk, &state.keymap);
                        let _ = state.input_tx.try_send(InputEvent {
                            event: Some(InputKind::Key(KeyEvent {
                                vk_code: vk,
                                scan_code: scan,
                                pressed,
                                extended,
                                input_seq: 0,
                            })),
                        });
                    }
                }
                return LRESULT(0);
            }
            WM_CHAR | WM_IME_CHAR_MSG => {
                if let Some(state) = get_state(hwnd) {
                    let view_only = state.ui_state.lock().map(|u| u.view_only).unwrap_or(false);
                    if !view_only && state.has_frame.load(Ordering::Relaxed) {
                        let unit = (wparam.0 & 0xFFFF) as u16;
                        let mut emit_char: Option<char> = None;
                        if (0xD800..=0xDBFF).contains(&unit) {
                            if let Ok(mut ov) = state.interact.lock() {
                                ov.ime_high_surrogate = Some(unit);
                            }
                        } else if (0xDC00..=0xDFFF).contains(&unit) {
                            let hi = state
                                .interact
                                .lock()
                                .ok()
                                .and_then(|mut ov| ov.ime_high_surrogate.take());
                            if let Some(h) = hi {
                                let cp = 0x10000
                                    + (((h as u32 - 0xD800) << 10) | (unit as u32 - 0xDC00));
                                emit_char = char::from_u32(cp);
                            }
                        } else {
                            if let Ok(mut ov) = state.interact.lock() {
                                ov.ime_high_surrogate = None;
                            }
                            emit_char = char::from_u32(unit as u32);
                        }
                        // For normal WM_CHAR, only forward non-ASCII (>= 0x80) so regular ASCII
                        // keys already sent via WM_KEYDOWN are never duplicated. For WM_IME_CHAR,
                        // forward any printable IME-committed character (>= 0x20) since WM_KEYDOWN
                        // was VK_PROCESSKEY (0xE5).
                        if let Some(ch) = emit_char {
                            let should_send = if msg == WM_IME_CHAR_MSG {
                                (ch as u32) >= 0x20
                            } else {
                                (ch as u32) >= 0x80
                            };
                            if should_send {
                                let _ = state.input_tx.try_send(InputEvent {
                                    event: Some(InputKind::TextInput(TextInput {
                                        content: ch.to_string(),
                                    })),
                                });
                            }
                        }
                    }
                }
                return LRESULT(0);
            }
            WM_CLOSE => {
                // Hide window BEFORE dropping DXGI SwapChain so Windows DWM plays a clean fade
                // with the last rendered frame instead of flashing a black D3D surface on teardown.
                let _ = windows::Win32::UI::WindowsAndMessaging::ShowWindow(
                    hwnd,
                    windows::Win32::UI::WindowsAndMessaging::SW_HIDE,
                );
                if let Some(state) = get_state(hwnd) {
                    if let Ok(mut g) = state.raw_input_lock.lock() {
                        g.unlock();
                    }
                    state.mouse_locked.store(false, Ordering::Release);
                    if let Ok(mut ps_slot) = state.presenter_submit.lock() {
                        *ps_slot = None;
                    }
                    // Stop DedicatedPresenter cleanly BEFORE DestroyWindow so DXGI Present()
                    // never races with HWND teardown!
                    if let Ok(mut d2d) = state.d2d.lock() {
                        *d2d = None;
                    }
                }
                let _ = windows::Win32::UI::WindowsAndMessaging::DestroyWindow(hwnd);
                return LRESULT(0);
            }
            WM_DESTROY => {
                if let Some(state) = get_state(hwnd) {
                    if let Ok(mut g) = state.raw_input_lock.lock() {
                        g.unlock();
                    }
                    state.mouse_locked.store(false, Ordering::Release);
                    if let Ok(mut ps_slot) = state.presenter_submit.lock() {
                        *ps_slot = None;
                    }
                    // Deterministically stop DedicatedPresenter & release IDXGISwapChain1 BEFORE HWND teardown!
                    if let Ok(mut d2d) = state.d2d.lock() {
                        *d2d = None;
                    }
                }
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

    #[cfg(windows)]
    #[test]
    fn red_team_dxgi_zero_copy_d2d_binds_and_draws_2k_decoded_surface_on_real_gpu() {
        use qlink_win_codec::gpu_convert::GpuConverter;
        use qlink_win_codec::mf_h264::{
            create_shared_video_d3d11_device, DecodedOutput, MfH264Decoder, MfH264Encoder,
        };
        use std::time::Instant;
        use windows::core::Interface;
        use windows::Win32::Graphics::Direct2D::Common::{
            D2D1_ALPHA_MODE_IGNORE, D2D1_PIXEL_FORMAT, D2D_RECT_F,
        };
        use windows::Win32::Graphics::Direct2D::{
            D2D1CreateFactory, ID2D1Bitmap, ID2D1DeviceContext, ID2D1Factory1,
            D2D1_BITMAP_OPTIONS_CANNOT_DRAW, D2D1_BITMAP_OPTIONS_NONE, D2D1_BITMAP_OPTIONS_TARGET,
            D2D1_BITMAP_PROPERTIES1, D2D1_DEVICE_CONTEXT_OPTIONS_NONE,
            D2D1_FACTORY_TYPE_SINGLE_THREADED, D2D1_INTERPOLATION_MODE_HIGH_QUALITY_CUBIC,
        };
        use windows::Win32::Graphics::Direct3D11::{
            D3D11_BIND_RENDER_TARGET, D3D11_TEXTURE2D_DESC, D3D11_USAGE_DEFAULT,
        };
        use windows::Win32::Graphics::Dxgi::Common::{
            DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_SAMPLE_DESC,
        };
        use windows::Win32::Graphics::Dxgi::{IDXGIDevice, IDXGISurface};

        let shared = create_shared_video_d3d11_device().expect("shared D3D11 device");
        let w = 2560u32;
        let h = 1440u32;
        let conv = GpuConverter::new(w, h, w, h, None).expect("GpuConverter 2K");
        let mut enc = MfH264Encoder::new_with_device(
            w,
            h,
            120,
            24_000,
            true,
            Some(conv.device()),
        )
        .expect("NVENC 2K");
        let mut dec = MfH264Decoder::new_with_d3d11(Some(&shared)).expect("DXVA shared decoder");
        // Explicitly test the legacy BGRA fallback path here (v2.2 NV12 SRV + Single-Pass Shader is tested below!)
        dec.set_prefer_nv12_srv(false);
        assert!(dec.is_hardware, "DXVA hardware decoder must attach to shared D3D11 device");

        // Build real Direct2D 1.1 Device + DeviceContext + Offscreen VRAM Target on the EXACT SAME D3D11 device!
        unsafe {
            let factory1: ID2D1Factory1 =
                D2D1CreateFactory(D2D1_FACTORY_TYPE_SINGLE_THREADED, None).expect("D2D1Factory1");
            let dxgi_dev: IDXGIDevice = shared.device().cast().expect("IDXGIDevice");
            let d2d_dev = factory1.CreateDevice(&dxgi_dev).expect("ID2D1Device");
            let dc: ID2D1DeviceContext = d2d_dev
                .CreateDeviceContext(D2D1_DEVICE_CONTEXT_OPTIONS_NONE)
                .expect("ID2D1DeviceContext");
            dc.SetDpi(96.0, 96.0);

            let rt_desc = D3D11_TEXTURE2D_DESC {
                Width: 1920,
                Height: 1080,
                MipLevels: 1,
                ArraySize: 1,
                Format: DXGI_FORMAT_B8G8R8A8_UNORM,
                SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
                Usage: D3D11_USAGE_DEFAULT,
                BindFlags: D3D11_BIND_RENDER_TARGET.0 as u32,
                CPUAccessFlags: 0,
                MiscFlags: 0,
            };
            let mut rt_tex = None;
            shared
                .device()
                .CreateTexture2D(&rt_desc, None, Some(&mut rt_tex))
                .expect("CreateTexture2D target");
            let rt_surf: IDXGISurface = rt_tex.unwrap().cast().expect("IDXGISurface target");
            let rt_props = D2D1_BITMAP_PROPERTIES1 {
                pixelFormat: D2D1_PIXEL_FORMAT {
                    format: DXGI_FORMAT_B8G8R8A8_UNORM,
                    alphaMode: D2D1_ALPHA_MODE_IGNORE,
                },
                dpiX: 96.0,
                dpiY: 96.0,
                bitmapOptions: D2D1_BITMAP_OPTIONS_TARGET | D2D1_BITMAP_OPTIONS_CANNOT_DRAW,
                colorContext: std::mem::ManuallyDrop::new(None),
            };
            let target_bmp = dc
                .CreateBitmapFromDxgiSurface(&rt_surf, Some(&rt_props))
                .expect("D2D target bitmap");
            dc.SetTarget(&target_bmp);

            let mut bgra = vec![0u8; (w * h * 4) as usize];
            for (i, px) in bgra.chunks_exact_mut(4).enumerate() {
                px[0] = (i % 251) as u8;
                px[1] = ((i / 256) % 251) as u8;
                px[2] = 64;
                px[3] = 255;
            }
            conv.upload_desktop_bgra(&bgra, (w * 4) as usize).unwrap();

            let mut recycle = None;
            let mut gpu_frames = 0u32;
            let mut unique_ptrs = std::collections::HashSet::new();
            let mut draw_ms = Vec::new();
            let dst_rc = D2D_RECT_F {
                left: 0.0,
                top: 0.0,
                right: 1920.0,
                bottom: 1080.0,
            };

            // Warmup + 60 zero-copy 2K frames bound & drawn by Direct2D 1.1!
            for idx in 0..64u32 {
                let nv12 = conv.render_desktop_to_nv12_surface(None).unwrap();
                let pkts = enc.encode_d3d11_texture(&nv12, idx == 0).unwrap();
                for pkt in pkts {
                    let t0 = Instant::now();
                    let outs = dec
                        .decode_annex_b_zero_copy(&pkt.data, idx * 750, &mut recycle)
                        .unwrap();
                    for out in outs {
                        match out {
                            DecodedOutput::Gpu(surf) => {
                                assert_eq!((surf.width, surf.height), (w, h));
                                unique_ptrs.insert(surf.raw_ptr());
                                let src_surf: IDXGISurface =
                                    surf.texture().cast().expect("IDXGISurface src");
                                let src_props = D2D1_BITMAP_PROPERTIES1 {
                                    pixelFormat: D2D1_PIXEL_FORMAT {
                                        format: DXGI_FORMAT_B8G8R8A8_UNORM,
                                        alphaMode: D2D1_ALPHA_MODE_IGNORE,
                                    },
                                    dpiX: 96.0,
                                    dpiY: 96.0,
                                    bitmapOptions: D2D1_BITMAP_OPTIONS_NONE,
                                    colorContext: std::mem::ManuallyDrop::new(None),
                                };
                                let bmp1 = dc
                                    .CreateBitmapFromDxgiSurface(&src_surf, Some(&src_props))
                                    .expect("D2D1 zero-copy CreateBitmapFromDxgiSurface MUST succeed!");
                                let bmp: ID2D1Bitmap = bmp1.cast().unwrap();
                                dc.BeginDraw();
                                dc.DrawBitmap(
                                    &bmp,
                                    Some(&dst_rc),
                                    1.0,
                                    D2D1_INTERPOLATION_MODE_HIGH_QUALITY_CUBIC,
                                    None,
                                    None,
                                );
                                dc.EndDraw(None, None).expect("D2D1 EndDraw S_OK");
                                if idx >= 4 {
                                    draw_ms.push(t0.elapsed().as_secs_f64() * 1000.0);
                                }
                                gpu_frames += 1;
                            }
                            DecodedOutput::Cpu(_) => {
                                panic!("expected zero-copy GPU surface on hardware DXVA!");
                            }
                        }
                    }
                }
            }

            draw_ms.sort_by(|a, b| a.partial_cmp(b).unwrap());
            let p50 = draw_ms[draw_ms.len() / 2];
            let p95 = draw_ms[(draw_ms.len() * 95) / 100];
            println!(
                "[RED-TEAM D2D1.1 ZERO-COPY 2K] frames={} ring_slots={} decode+bind+draw_p50={:.2}ms p95={:.2}ms max_fps={:.0}",
                gpu_frames,
                unique_ptrs.len(),
                p50,
                p95,
                1000.0 / p50.max(0.05)
            );
            assert!(gpu_frames >= 55, "expected >=55 zero-copy GPU frames, got {gpu_frames}");
            assert!(
                unique_ptrs.len() <= 3,
                "3-slot VRAM ring must never allocate unbounded textures, got {} unique ptrs",
                unique_ptrs.len()
            );
            assert!(
                p50 < 6.8,
                "2K zero-copy decode+D2D draw p50 should clear 144Hz budget (<6.8ms), got {p50:.2}ms"
            );
        }
    }
}
