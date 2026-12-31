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
    ToggleAutoUnlock,
    UnlockHostNow,
    ToggleMic,
    LaunchExplorer,
    LaunchNotepad,
    LaunchCalc,
    LaunchSettings,
    RebootHost,
    ShutdownHost,
    UpdateHost,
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
    /// Toggle local fullscreen window state via configured shortcut.
    ToggleFullscreen,
    /// Close the viewer window immediately via configured shortcut.
    QuickExit,
}

#[derive(Debug, Clone, Default)]
#[allow(dead_code)]
pub struct ViewerUiState {
    pub view_only: bool,
    pub muted: bool,
    pub host_muted: bool,
    pub lock_on_disconnect: bool,
    pub host_session_locked: bool,
    pub auto_unlock_enabled: bool,
    pub auto_unlock_configured: bool,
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
    pub fps_known: bool,
    pub mbps: f64,
    pub rtt_ms: f64,
    pub frame_delay_ms: f64,
    pub loss_pct: f64,
    pub res_w: u32,
    pub res_h: u32,
    /// Host active physical display dimensions (from `displays_json`), used for accurate hardware cursor scaling.
    pub host_phys_w: u32,
    pub host_phys_h: u32,
    pub fec_frames: u64,
    pub bytes_rx_total: u64,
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

/// Returns true only when the Host reports an installed and operational virtual display driver.
pub(crate) fn is_vdd_available(status: &str) -> bool {
    matches!(status, "ready" | "active")
}

#[cfg(windows)]
mod win_impl {
    use super::{
        is_vdd_available, parse_shortcut_chord, remap_modifier_vk, FastMouseCoalescer,
        ParsedChord, ViewerKeymapConfig, ViewerShortcutAction, ViewerUiState,
    };
    use crate::ui_config::{
        load_viewer_ui_config, save_viewer_ui_config, BarMode, SideEdge, SpringVal, ToolbarItemId,
        ToolbarPreset, TopBarAlign, ViewerUiConfig, SPRING_BAR, SPRING_CRISP, SPRING_SLIDE,
        SPRING_SNAP, SPRING_UI,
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
    const WM_IME_STARTCOMPOSITION_MSG: u32 = 0x010D;
    const WM_IME_ENDCOMPOSITION_MSG: u32 = 0x010E;
    const WM_IME_CHAR_MSG: u32 = 0x0286;
    const TIMER_ANIM: usize = 1;

    #[derive(Clone, Copy, PartialEq, Eq)]
    pub(super) enum HubTab {
        Quick,
        Quality,
        Screen,
        Security,
        Tools,
        Network,
        Layout,
    }

    impl HubTab {
        const ALL: &'static [HubTab] = &[
            HubTab::Quick,
            HubTab::Quality,
            HubTab::Screen,
            HubTab::Security,
            HubTab::Tools,
            HubTab::Network,
            HubTab::Layout,
        ];

        fn index(self) -> usize {
            match self {
                HubTab::Quick => 0,
                HubTab::Quality => 1,
                HubTab::Screen => 2,
                HubTab::Security => 3,
                HubTab::Tools => 4,
                HubTab::Network => 5,
                HubTab::Layout => 6,
            }
        }

        fn label(self) -> &'static str {
            match self {
                HubTab::Quick => "快捷",
                HubTab::Quality => "画质",
                HubTab::Screen => "屏幕",
                HubTab::Security => "安全",
                HubTab::Tools => "工具",
                HubTab::Network => "网络",
                HubTab::Layout => "布局",
            }
        }
    }

    /// Exact logical content height for Control Hub tabs that share the outer vertical scroller.
    pub(super) fn control_hub_body_content_height(
        tab: HubTab,
        view_only: bool,
        host_session_locked: bool,
        auto_unlock_configured: bool,
        dev_telemetry: bool,
        s: f32,
    ) -> f32 {
        let row_h = 38.0 * s;
        match tab {
            HubTab::Quick => {
                let mut h = (56.0 * 2.0 + 8.0 + 12.0) * s;
                if !view_only {
                    h += row_h * 3.0 + 12.0 * s;
                    h += (18.0 + 44.0) * s;
                }
                h += if dev_telemetry {
                    (44.0 + 36.0) * s
                } else {
                    36.0 * s
                };
                h + 4.0 * s
            }
            HubTab::Quality => {
                ((18.0 + 34.0 + 12.0)
                    + (18.0 + 46.0 + 12.0)
                    + (18.0 + 34.0 + 12.0)
                    + 12.0
                    + 36.0
                    + 4.0)
                    * s
                    + row_h * 2.0
            }
            HubTab::Screen => {
                row_h * 2.0
                    + (12.0 + (18.0 + 34.0 + 12.0) + (18.0 + 47.0) + (18.0 + 43.0 + 34.0) + 4.0)
                        * s
            }
            HubTab::Security => {
                let mut h = row_h * 6.0 + 10.0 * s + (row_h + 10.0 * s);
                if host_session_locked && auto_unlock_configured {
                    h += 44.0 * s;
                }
                h + (36.0 + 4.0) * s
            }
            HubTab::Network => (9.0 * 31.0 + 12.0 + 4.0) * s + row_h * 2.0,
            HubTab::Tools | HubTab::Layout => 0.0,
        }
    }

    /// Global single-layer popup state: at most ONE floating surface can be open at any time.
    #[derive(Clone, Copy, PartialEq)]
    enum ActivePopup {
        None,
        /// Compact quick-action capsule expanding from the Floating Ball.
        QuickCapsule,
        /// Single-layer unified flat tabbed Control Hub (uniform size & zero tab-position jump).
        ControlHub(HubTab),
        /// Right-click quick layout & mode switcher menu.
        ContextMenu { x: f32, y: f32 },
    }

    #[derive(Clone, Copy, PartialEq, Eq)]
    enum DragKind {
        None,
        TopBar,
        SideRail,
        Ball,
        ScrollArea,
    }

    #[derive(Clone, Copy, PartialEq, Eq)]
    enum UiHitId {
        None,
        ConnectingExit,
        BarDragHandle,
        BallToggle,
        EdgeRevealTab,
        TopbarTogglePin,
        OpenQualityMicro,
        OpenNetworkMicro,
        ToggleControlHub,
        SelectHubTab(HubTab),
        ToggleSecurityWallpaperView,
        SetBarMode(BarMode),
        SetSideRail(SideEdge),
        SetTopBarAlign(TopBarAlign),
        ApplyPreset(ToolbarPreset),
        ToggleToolbarItem(ToolbarItemId),
        MoveToolbarItemUp(ToolbarItemId),
        MoveToolbarItemDown(ToolbarItemId),
        OpenLayoutTab,
        ClosePopup,
        SelectDisplay(u32),
        NudgeDisconnect,
        NudgeDismiss,
        ToggleFullscreen,
        ToggleViewMode,
        ToggleMute,
        ToggleHostMute,
        ToggleLockOnDisconnect,
        ToggleAutoUnlock,
        UnlockHostNow,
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
        UpdateHost,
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
        Close,
        Pin,
        DragDots,
        Mic,
        Pen,
        MouseLock,
        Desktop,
        UpArrow,
        DownArrow,
        Layout,
        Ball,
        SideLeft,
        SideRight,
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
        /// Persistent UI configuration (mode, dock position, pin state, custom item list).
        cfg: ViewerUiConfig,
        /// Single-layer mutually exclusive popup currently requested open.
        active_popup: ActivePopup,
        /// Retained popup rendered during the smooth exit spring animation until alpha reaches 0.
        render_popup: ActivePopup,
        /// Last selected tab inside the flat Control Hub.
        last_hub_tab: HubTab,
        /// Inline privacy-wallpaper gallery view inside `HubTab::Security` (single surface, no stacking).
        security_wp_open: bool,

        // Restrained liquid-glass springs
        bar_vis: SpringVal,
        hud_vis: SpringVal,
        popup_vis: SpringVal,
        tab_indicator: SpringVal,
        tab_fade: SpringVal,
        bar_x_spring: SpringVal,
        bar_y_spring: SpringVal,
        bar_pos_init: bool,
        ball_x_spring: SpringVal,
        ball_y_spring: SpringVal,
        ball_pos_init: bool,
        ball_tuck_spring: SpringVal,
        first_frame_spring: SpringVal,
        has_seen_frame: bool,
        /// Per-switch weighted liquid springs keyed by switch ID so every toggle glides smoothly.
        switch_springs: Vec<(u32, SpringVal)>,
        /// Smooth 180ms liquid exit transition before posting `WM_CLOSE`.
        closing_started: Option<Instant>,
        close_posted: bool,
        /// Inline micro-shimmer on async direct-execution buttons (auto-clears on state change or 2.6s timeout).
        pending_action: Option<(UiHitId, Instant, u32, String)>,

        // Auto-hide & hover timing
        hover_until: Instant,
        dwell_since: Option<Instant>,
        /// Calm post-retract lockout preventing accidental hide-show bounce loops.
        retrigger_lock_until: Instant,
        last_bar_should_show: bool,
        last_ball_interact: Instant,
        last_anim_tick: Instant,

        // Dragging & magnetic snap
        drag_kind: DragKind,
        drag_moved: bool,
        drag_press_pt: (f32, f32),
        drag_start_anchor: (f32, f32),
        drag_snap_hint: Option<TopBarAlign>,
        /// Free pixel position while actively dragging the floating ball or bar.
        drag_live_pos: Option<(f32, f32)>,

        // Unified smooth scroll state (shared by Wallpaper grid, Layout item list, and Tools tab)
        scroll_y: f32,
        max_scroll: f32,
        scroll_viewport: D2D_RECT_F,
        scroll_press_y: f32,

        // Input / cursor / geometry tracking
        ime_high_surrogate: Option<u16>,
        scale_fill: bool,
        hovered: UiHitId,
        hit_boxes: Vec<HitBox>,
        bar_rect: D2D_RECT_F,
        /// Logical open bounds of TopBar/SideRail maintained even mid-animation for rock-solid hysteresis.
        bar_open_rect: D2D_RECT_F,
        /// Exact bounds of the collapsed slim edge breathing pill for strict anti-misfire triggering.
        edge_tab_rect: D2D_RECT_F,
        popup_rect: D2D_RECT_F,
        ball_rect: D2D_RECT_F,
        quality_anchor: D2D_RECT_F,
        network_anchor: D2D_RECT_F,
        mouse_x: f32,
        mouse_y: f32,
        mouse_in_client: bool,
        mouse_tracking: bool,
        left_down: bool,
        right_down: bool,
        middle_down: bool,
        remote_capture_active: bool,
        last_cursor_paint: Instant,
        cursor_paint_pending: bool,
        ime_composing: bool,
        pending_power_confirm: Option<(UiHitId, Instant)>,
    }

    impl OverlayInteract {
        fn bar_should_show(&self) -> bool {
            if self.cfg.mode == BarMode::FloatingBall {
                return true;
            }
            self.cfg.pinned
                || self.active_popup != ActivePopup::None
                || self.drag_kind != DragKind::None
                || Instant::now() < self.hover_until
        }

        fn open_popup(&mut self, popup: ActivePopup) {
            self.last_anim_tick = Instant::now();
            self.last_ball_interact = Instant::now();
            self.pending_power_confirm = None;
            if popup == ActivePopup::None {
                self.active_popup = ActivePopup::None;
                self.popup_vis.set_target(0.0);
                return;
            }
            let same_surface = self.active_popup == popup;
            if same_surface {
                self.active_popup = ActivePopup::None;
                self.popup_vis.set_target(0.0);
                return;
            }
            let switching_tab_only = matches!(
                (self.active_popup, popup),
                (ActivePopup::ControlHub(_), ActivePopup::ControlHub(_))
            );
            if let ActivePopup::ControlHub(tab) = popup {
                self.last_hub_tab = tab;
                self.tab_indicator.set_target(tab.index() as f32);
                if switching_tab_only {
                    self.tab_fade.snap(0.0);
                    self.tab_fade.set_target(1.0);
                    self.scroll_y = 0.0;
                    if tab != HubTab::Security {
                        self.security_wp_open = false;
                    }
                } else {
                    self.tab_indicator.snap(tab.index() as f32);
                    self.tab_fade.snap(1.0);
                    self.scroll_y = 0.0;
                    self.security_wp_open = false;
                }
            } else {
                self.scroll_y = 0.0;
                self.security_wp_open = false;
            }
            self.active_popup = popup;
            self.render_popup = popup;
            self.popup_vis.set_target(1.0);
        }

        fn close_popup(&mut self) {
            if self.active_popup != ActivePopup::None {
                self.last_anim_tick = Instant::now();
                self.active_popup = ActivePopup::None;
                self.popup_vis.set_target(0.0);
                self.pending_power_confirm = None;
            }
        }

        fn start_closing(&mut self) {
            if self.closing_started.is_none() {
                self.closing_started = Some(Instant::now());
                self.last_anim_tick = Instant::now();
                self.active_popup = ActivePopup::None;
                self.popup_vis.set_target(0.0);
            }
        }

        fn closing_progress(&self) -> f32 {
            let Some(t0) = self.closing_started else {
                return 0.0;
            };
            (t0.elapsed().as_secs_f32() / 0.18).clamp(0.0, 1.0)
        }

        fn trigger_pending_action(&mut self, id: UiHitId, ui: &ViewerUiState) {
            self.pending_action = Some((
                id,
                Instant::now(),
                ui.active_display,
                ui.vdd_status.clone(),
            ));
        }

        fn pending_shimmer_phase(&mut self, ui: &ViewerUiState) -> Option<(UiHitId, f32)> {
            let (id, t0, snap_disp, ref snap_vdd) = self.pending_action.clone()?;
            let elapsed = t0.elapsed().as_secs_f32();
            // Clear cleanly once remote state reflects the change OR after a safe 2.6s cap
            // (so unavailable VDD never leaves a button stuck in loading state!).
            let resolved = match id {
                UiHitId::SelectDisplay(_) | UiHitId::NextScreen | UiHitId::PrevScreen => {
                    ui.active_display != snap_disp && elapsed > 0.12
                }
                UiHitId::VddCreateExtend | UiHitId::VddCreateSolo | UiHitId::VddDestroyAll => {
                    ui.vdd_status != *snap_vdd && elapsed > 0.12
                }
                UiHitId::RequestIdr => elapsed >= 0.65,
                _ => elapsed >= 0.45,
            };
            if resolved || elapsed >= 2.6 {
                self.pending_action = None;
                return None;
            }
            Some((id, elapsed))
        }

        /// Returns smooth [0..1] spring progress for an individual toggle switch key.
        fn switch_progress(&mut self, key: u32, on: bool) -> f32 {
            let target = if on { 1.0 } else { 0.0 };
            if let Some((_, sp)) = self.switch_springs.iter_mut().find(|(k, _)| *k == key) {
                if (sp.target - target).abs() > 0.01 {
                    sp.set_target(target);
                    self.last_anim_tick = Instant::now();
                }
                return sp.value.clamp(0.0, 1.0);
            }
            self.switch_springs.push((key, SpringVal::new(target)));
            target
        }

        fn advance_animations(&mut self, has_video: bool, show_net_hud: bool) -> bool {
            let now = Instant::now();
            let dt = now
                .saturating_duration_since(self.last_anim_tick)
                .as_secs_f32()
                .clamp(0.001, 0.05);
            self.last_anim_tick = now;

            if has_video && !self.has_seen_frame {
                self.has_seen_frame = true;
                self.first_frame_spring.snap(0.0);
                self.first_frame_spring.set_target(1.0);
                // Weighted liquid entrance for the toolbar when first video frame arrives
                self.bar_vis.snap(0.0);
                self.hud_vis.snap(if show_net_hud { 0.0 } else { 0.0 });
            }

            let should_show_bar = self.bar_should_show() && self.closing_started.is_none();
            if self.last_bar_should_show && !should_show_bar && !self.cfg.pinned {
                // Engaging calm post-retract lockout so edge brushes right after hiding never bounce
                self.retrigger_lock_until = now + Duration::from_millis(420);
                self.dwell_since = None;
            }
            self.last_bar_should_show = should_show_bar;

            let target_bar = if should_show_bar { 1.0 } else { 0.0 };
            let target_hud = if show_net_hud && self.closing_started.is_none() { 1.0 } else { 0.0 };
            let target_pop = if self.active_popup != ActivePopup::None && self.closing_started.is_none() {
                1.0
            } else {
                0.0
            };
            let target_tuck = if self.cfg.mode == BarMode::FloatingBall
                && self.active_popup == ActivePopup::None
                && self.drag_kind != DragKind::Ball
                && self.hovered != UiHitId::BallToggle
                && now.saturating_duration_since(self.last_ball_interact) >= Duration::from_millis(3500)
            {
                1.0
            } else {
                0.0
            };

            self.bar_vis.set_target(target_bar);
            self.hud_vis.set_target(target_hud);
            self.popup_vis.set_target(target_pop);
            self.ball_tuck_spring.set_target(target_tuck);

            let mut active = false;
            active |= self.bar_vis.step(dt, SPRING_BAR.0, SPRING_BAR.1);
            active |= self.hud_vis.step(dt, SPRING_BAR.0, SPRING_BAR.1);
            active |= self.popup_vis.step(dt, SPRING_UI.0, SPRING_UI.1);
            active |= self.tab_indicator.step(dt, SPRING_SLIDE.0, SPRING_SLIDE.1);
            active |= self.tab_fade.step(dt, SPRING_CRISP.0, SPRING_CRISP.1);
            active |= self.bar_x_spring.step(dt, SPRING_SNAP.0, SPRING_SNAP.1);
            active |= self.bar_y_spring.step(dt, SPRING_SNAP.0, SPRING_SNAP.1);
            active |= self.ball_x_spring.step(dt, SPRING_SNAP.0, SPRING_SNAP.1);
            active |= self.ball_y_spring.step(dt, SPRING_SNAP.0, SPRING_SNAP.1);
            active |= self.ball_tuck_spring.step(dt, SPRING_BAR.0, SPRING_BAR.1);
            active |= self.first_frame_spring.step(dt, SPRING_CRISP.0, SPRING_CRISP.1);
            for (_, sp) in &mut self.switch_springs {
                active |= sp.step(dt, SPRING_SLIDE.0, SPRING_SLIDE.1);
            }

            if self.active_popup == ActivePopup::None && self.popup_vis.value <= 0.015 {
                self.render_popup = ActivePopup::None;
            }
            if self.closing_started.is_some() || self.pending_action.is_some() || self.dwell_since.is_some() {
                active = true;
            }
            active
        }

        fn is_animating(&self, _view_only: bool) -> bool {
            let now = Instant::now();
            self.bar_vis.is_moving()
                || self.hud_vis.is_moving()
                || self.popup_vis.is_moving()
                || self.tab_indicator.is_moving()
                || self.tab_fade.is_moving()
                || self.bar_x_spring.is_moving()
                || self.bar_y_spring.is_moving()
                || self.ball_x_spring.is_moving()
                || self.ball_y_spring.is_moving()
                || self.ball_tuck_spring.is_moving()
                || self.first_frame_spring.is_moving()
                || self.switch_springs.iter().any(|(_, sp)| sp.is_moving())
                || self.closing_started.is_some()
                || self.pending_action.is_some()
                || self.dwell_since.is_some()
                || (!self.cfg.pinned
                    && self.cfg.mode != BarMode::FloatingBall
                    && self.active_popup == ActivePopup::None
                    && now < self.hover_until)
                || (self.cfg.mode == BarMode::FloatingBall
                    && self.active_popup == ActivePopup::None
                    && self.ball_tuck_spring.value < 0.99
                    && now.saturating_duration_since(self.last_ball_interact)
                        < Duration::from_millis(4200))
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
            let cfg = load_viewer_ui_config();
            let bar_init = if cfg.pinned || cfg.mode == BarMode::FloatingBall { 1.0 } else { 0.0 };
            let hud_init = if cfg.desktop_net_hud { 1.0 } else { 0.0 };
            let now = Instant::now();
            Self {
                cfg,
                active_popup: ActivePopup::None,
                render_popup: ActivePopup::None,
                last_hub_tab: HubTab::Quick,
                security_wp_open: false,
                bar_vis: SpringVal::new(bar_init),
                hud_vis: SpringVal::new(hud_init),
                popup_vis: SpringVal::new(0.0),
                tab_indicator: SpringVal::new(0.0),
                tab_fade: SpringVal::new(1.0),
                bar_x_spring: SpringVal::new(0.0),
                bar_y_spring: SpringVal::new(0.0),
                bar_pos_init: false,
                ball_x_spring: SpringVal::new(0.0),
                ball_y_spring: SpringVal::new(0.0),
                ball_pos_init: false,
                ball_tuck_spring: SpringVal::new(0.0),
                first_frame_spring: SpringVal::new(0.0),
                has_seen_frame: false,
                switch_springs: Vec::with_capacity(32),
                closing_started: None,
                close_posted: false,
                pending_action: None,
                hover_until: now - Duration::from_secs(1),
                dwell_since: None,
                retrigger_lock_until: now - Duration::from_secs(1),
                last_bar_should_show: bar_init > 0.5,
                last_ball_interact: now,
                last_anim_tick: now,
                drag_kind: DragKind::None,
                drag_moved: false,
                drag_press_pt: (0.0, 0.0),
                drag_start_anchor: (0.0, 0.0),
                drag_snap_hint: None,
                drag_live_pos: None,
                scroll_y: 0.0,
                max_scroll: 0.0,
                scroll_viewport: d2d_rect(0.0, 0.0, 0.0, 0.0),
                scroll_press_y: 0.0,
                ime_high_surrogate: None,
                scale_fill: false,
                hovered: UiHitId::None,
                hit_boxes: Vec::with_capacity(96),
                bar_rect: d2d_rect(0.0, 0.0, 0.0, 0.0),
                bar_open_rect: d2d_rect(0.0, 0.0, 0.0, 0.0),
                edge_tab_rect: d2d_rect(0.0, 0.0, 0.0, 0.0),
                popup_rect: d2d_rect(0.0, 0.0, 0.0, 0.0),
                ball_rect: d2d_rect(0.0, 0.0, 0.0, 0.0),
                quality_anchor: d2d_rect(0.0, 0.0, 0.0, 0.0),
                network_anchor: d2d_rect(0.0, 0.0, 0.0, 0.0),
                mouse_x: 0.0,
                mouse_y: 0.0,
                mouse_in_client: false,
                mouse_tracking: false,
                left_down: false,
                right_down: false,
                middle_down: false,
                remote_capture_active: false,
                last_cursor_paint: now - Duration::from_secs(1),
                cursor_paint_pending: false,
                ime_composing: false,
                pending_power_confirm: None,
            }
        }
    }

    struct D2dFonts {
        dpi_bucket: i32,
        #[allow(dead_code)]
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

        unsafe fn try_init_dxgi_target(
            &mut self, hwnd: HWND, w: u32, h: u32, attempt: crate::presenter::PresenterAttempt,
        ) -> bool {
            let Some(ref shared) = self.shared_d3d11 else {
                return false;
            };

            // Phase 1.3 + A4 Primary Path: Dedicated MMCSS D3D11 Single-Pass Presentation Thread
            // (Waitable FLIP_DISCARD + NV12 SRV + Lanczos + CAS + Decoupled Offscreen UI Device/Fences)!
            match crate::presenter::DedicatedPresenter::spawn_for_attempt(
                shared, hwnd, w, h, self.latency.clone(), attempt,
            ) {
                Ok(pres) => {
                    let (d2d_dev, dc) = if pres.has_decoupled_ui_device() {
                        let (Some(u_dev), Some(u_dc)) = (pres.ui_d2d_device(), pres.ui_d2d_dc()) else {
                            return false;
                        };
                        if let Ok(ui_factory) = u_dc.GetFactory() {
                            if let Ok(ui_factory1) = ui_factory.cast::<ID2D1Factory1>() {
                                let stroke_props = D2D1_STROKE_STYLE_PROPERTIES {
                                    startCap: D2D1_CAP_STYLE_ROUND,
                                    endCap: D2D1_CAP_STYLE_ROUND,
                                    dashCap: D2D1_CAP_STYLE_ROUND,
                                    lineJoin: D2D1_LINE_JOIN_ROUND,
                                    miterLimit: 2.0,
                                    dashStyle: D2D1_DASH_STYLE_SOLID,
                                    dashOffset: 0.0,
                                };
                                self.round_stroke = ui_factory.CreateStrokeStyle(&stroke_props, None).ok();
                                self.factory = ui_factory;
                                self.factory1 = ui_factory1;
                            }
                        }
                        (u_dev.clone(), u_dc.clone())
                    } else {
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
                        (d2d_dev, dc)
                    };
                    let Ok(brush) = dc.CreateSolidColorBrush(&rgba(255, 255, 255, 1.0), None) else {
                        return false;
                    };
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
                    self.wp_thumb_bmps.clear();
                    return true;
                }
                Err(e) => {
                    tracing::warn!(
                        error = %e,
                        "Dedicated D3D11 Single-Pass Presenter unavailable; falling back to DXGI+D2D1 SwapChain"
                    );
                }
            }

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
            dc.SetTextAntialiasMode(D2D1_TEXT_ANTIALIAS_MODE_GRAYSCALE);
            let Ok(brush) = dc.CreateSolidColorBrush(&rgba(255, 255, 255, 1.0), None) else {
                return false;
            };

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
            self.wp_thumb_bmps.clear();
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
            let mut attempt = crate::presenter::PresenterAttempt::Configured;
            if let Some(p) = self.presenter.as_ref().filter(|p| !p.is_active()) {
                attempt = crate::presenter::PresenterAttempt::after_failure(p.has_decoupled_ui_device());
                self.invalidate_device();
            }
            unsafe {
                if self.d2d_dc.is_none() && self.rt.is_none() {
                    if !self.try_init_dxgi_target(hwnd, w, h, attempt) {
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
        // Serializes session invalidation with the final GPU/CPU submission.
        video_epoch: Mutex<u64>,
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
        pub fn set_video_epoch(&self, epoch: u64) {
            if let Ok(mut current) = self.state.video_epoch.lock() {
                *current = epoch;
            }
        }

        pub fn present_gpu_for_epoch(&self, epoch: u64, surface: GpuDecodedSurface) -> bool {
            let Ok(current) = self.state.video_epoch.lock() else { return false };
            if epoch == 0 || *current != epoch { return false; }
            self.present_gpu(surface);
            true
        }

        pub fn present_recycle_for_epoch(&self, epoch: u64, width: u32, height: u32, bgra: Vec<u8>) -> (bool, Option<Vec<u8>>) {
            let Ok(current) = self.state.video_epoch.lock() else { return (false, Some(bgra)) };
            if epoch == 0 || *current != epoch { return (false, Some(bgra)); }
            (true, self.present_recycle(width, height, bgra))
        }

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

        pub fn has_active_presenter(&self) -> bool {
            self.state.presenter_submit.lock().ok().is_some_and(|slot| slot.as_ref().is_some_and(|p| p.is_active()))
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
                if matches!(ov.active_popup, ActivePopup::ControlHub(_)) {
                    ov.close_popup();
                } else {
                    let tab = ov.last_hub_tab;
                    ov.open_popup(ActivePopup::ControlHub(tab));
                }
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
                ov.cfg.pinned = !ov.cfg.pinned;
                if !ov.cfg.pinned {
                    ov.close_popup();
                    ov.hover_until = Instant::now() - Duration::from_secs(1);
                }
                save_viewer_ui_config(&ov.cfg);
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
            // A concurrent decode submission cannot interleave with clearing the old surface.
            let _video_gate = self.state.video_epoch.lock().ok();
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
                ui.host_session_locked = g.host_session_locked;
                ui.auto_unlock_enabled = g.auto_unlock_enabled;
                ui.auto_unlock_configured = g.auto_unlock_configured;
                ui.host_phys_w = g.host_phys_w;
                ui.host_phys_h = g.host_phys_h;
                *g = ui;
            }
            let h = self.state.hwnd.load(Ordering::Acquire);
            if h != 0 {
                unsafe {
                    let _ = PostMessageW(HWND(h as *mut _), WM_APP_UI_SYNC, WPARAM(0), LPARAM(0));
                }
            }
        }

        pub fn update_host_physical_res(&self, w: u32, h: u32) {
            if w > 0 && h > 0 {
                if let Ok(mut g) = self.state.ui_state.lock() {
                    g.host_phys_w = w;
                    g.host_phys_h = h;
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

        pub fn update_unlock_state(
            &self,
            host_session_locked: bool,
            auto_unlock_enabled: bool,
            auto_unlock_configured: bool,
        ) {
            if let Ok(mut g) = self.state.ui_state.lock() {
                g.host_session_locked = host_session_locked;
                g.auto_unlock_enabled = auto_unlock_enabled;
                g.auto_unlock_configured = auto_unlock_configured;
            }
            let h = self.state.hwnd.load(Ordering::Acquire);
            if h != 0 {
                unsafe {
                    let _ = PostMessageW(HWND(h as *mut _), WM_APP_UI_SYNC, WPARAM(0), LPARAM(0));
                }
            }
        }

        pub fn set_mic_active(&self, active: bool) {
            if let Ok(mut g) = self.state.ui_state.lock() {
                g.mic_active = active;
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
                "toggleFullscreen" | "toggle_fullscreen" => Some(ViewerShortcutAction::ToggleFullscreen),
                "quickExit" | "quick_exit" => Some(ViewerShortcutAction::QuickExit),
                _ => None,
            };
            if let (Some(act), Some(ch)) = (action, parse_shortcut_chord(tokens)) {
                fn_chords.push((ch, act));
            }
        }

        let interact = OverlayInteract::default();
        let initial_net_hud = interact.cfg.desktop_net_hud;
        let initial_ui = ViewerUiState {
            view_only,
            muted: false,
            clipboard_enabled: true,
            privacy_active: false,
            show_net_hud: initial_net_hud,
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
            video_epoch: Mutex::new(0),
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
            interact: Mutex::new(interact),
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

            // The connected media session owns timer precision, not the window shell.
            state.hwnd.store(hwnd.0 as isize, Ordering::Release);
            let _ = ShowWindow(hwnd, SW_SHOW);
            let _ = SetTimer(hwnd, TIMER_ANIM, 4, None);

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
        if ov.active_popup != ActivePopup::None && pt_in_d2d(ov.popup_rect, x, y) {
            return true;
        }
        if pt_in_d2d(ov.bar_rect, x, y) || pt_in_d2d(ov.ball_rect, x, y) {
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

    /// 同步翻转 `ui_state.show_net_hud`、更新 `ov.cfg.desktop_net_hud` 并持久化写入配置，
    /// 确保工具栏点击与快捷键触发 `ToggleNetHud` 行为完全一致。
    fn toggle_net_hud_state_and_persist(state: &SharedState) {
        let next_hud = if let Ok(mut ui) = state.ui_state.lock() {
            ui.show_net_hud = !ui.show_net_hud;
            ui.show_net_hud
        } else {
            false
        };
        if let Ok(mut ov) = state.interact.lock() {
            ov.cfg.desktop_net_hud = next_hud;
            ov.last_anim_tick = Instant::now();
            save_viewer_ui_config(&ov.cfg);
        }
    }

    fn dispatch_ui_click(hwnd: HWND, state: &SharedState, id: UiHitId) {
        let send_sc = |act: ViewerShortcutAction| {
            let _ = state.shortcut_tx.try_send(act);
        };
        let ui_snap = state.ui_state.lock().map(|u| u.clone()).unwrap_or_default();
        match id {
            UiHitId::None | UiHitId::BarDragHandle => {}
            UiHitId::ConnectingExit | UiHitId::ExitSession => {
                let mut immediate = false;
                if let Ok(mut ov) = state.interact.lock() {
                    if ov.closing_started.is_some() {
                        immediate = true;
                        ov.close_posted = true;
                    } else {
                        ov.start_closing();
                    }
                }
                if immediate {
                    unsafe {
                        let _ = PostMessageW(hwnd, WM_CLOSE, WPARAM(0), LPARAM(0));
                    }
                }
            }
            UiHitId::NudgeDisconnect => unsafe {
                let _ = PostMessageW(hwnd, WM_CLOSE, WPARAM(0), LPARAM(0));
            },
            UiHitId::NudgeDismiss => {
                if let Ok(mut slot) = state.nudge_pill.lock() {
                    *slot = None;
                }
            }
            UiHitId::BallToggle => {
                if let Ok(mut ov) = state.interact.lock() {
                    ov.open_popup(ActivePopup::QuickCapsule);
                }
            }
            UiHitId::TopbarTogglePin => {
                if let Ok(mut ov) = state.interact.lock() {
                    let now = Instant::now();
                    ov.last_anim_tick = now;
                    ov.cfg.pinned = !ov.cfg.pinned;
                    if !ov.cfg.pinned {
                        ov.close_popup();
                        ov.hover_until = now - Duration::from_secs(1);
                        ov.dwell_since = None;
                        ov.retrigger_lock_until = now + Duration::from_millis(600);
                    }
                    save_viewer_ui_config(&ov.cfg);
                }
            }
            UiHitId::EdgeRevealTab => {
                if let Ok(mut ov) = state.interact.lock() {
                    let now = Instant::now();
                    ov.last_anim_tick = now;
                    ov.dwell_since = None;
                    ov.hover_until = now + Duration::from_millis(3200);
                }
            }
            UiHitId::OpenQualityMicro => {
                if let Ok(mut ov) = state.interact.lock() {
                    ov.open_popup(ActivePopup::ControlHub(HubTab::Quality));
                }
            }
            UiHitId::OpenNetworkMicro => {
                if let Ok(mut ov) = state.interact.lock() {
                    ov.open_popup(ActivePopup::ControlHub(HubTab::Network));
                }
            }
            UiHitId::ToggleControlHub => {
                if let Ok(mut ov) = state.interact.lock() {
                    if matches!(ov.active_popup, ActivePopup::ControlHub(_)) {
                        ov.close_popup();
                    } else {
                        let tab = ov.last_hub_tab;
                        ov.open_popup(ActivePopup::ControlHub(tab));
                    }
                }
            }
            UiHitId::SelectHubTab(tab) => {
                if let Ok(mut ov) = state.interact.lock() {
                    if ov.active_popup != ActivePopup::ControlHub(tab) {
                        ov.open_popup(ActivePopup::ControlHub(tab));
                    }
                }
            }
            UiHitId::ToggleSecurityWallpaperView => {
                if let Ok(mut ov) = state.interact.lock() {
                    ov.security_wp_open = !ov.security_wp_open;
                    ov.scroll_y = 0.0;
                    ov.tab_fade.snap(0.0);
                    ov.tab_fade.set_target(1.0);
                    ov.last_anim_tick = Instant::now();
                }
            }
            UiHitId::SetBarMode(mode) => {
                if let Ok(mut ov) = state.interact.lock() {
                    ov.cfg.mode = mode;
                    ov.bar_pos_init = false;
                    ov.ball_pos_init = false;
                    ov.last_ball_interact = Instant::now();
                    ov.last_anim_tick = Instant::now();
                    if matches!(ov.active_popup, ActivePopup::ContextMenu { .. } | ActivePopup::QuickCapsule) {
                        ov.close_popup();
                    }
                    save_viewer_ui_config(&ov.cfg);
                }
            }
            UiHitId::SetSideRail(edge) => {
                if let Ok(mut ov) = state.interact.lock() {
                    ov.cfg.mode = BarMode::SideRail;
                    ov.cfg.side_edge = edge;
                    ov.bar_pos_init = false;
                    ov.last_anim_tick = Instant::now();
                    if matches!(ov.active_popup, ActivePopup::ContextMenu { .. } | ActivePopup::QuickCapsule) {
                        ov.close_popup();
                    }
                    save_viewer_ui_config(&ov.cfg);
                }
            }
            UiHitId::SetTopBarAlign(align) => {
                if let Ok(mut ov) = state.interact.lock() {
                    ov.cfg.mode = BarMode::TopBar;
                    ov.cfg.topbar_align = align;
                    ov.last_anim_tick = Instant::now();
                    if matches!(ov.active_popup, ActivePopup::ContextMenu { .. }) {
                        ov.close_popup();
                    }
                    save_viewer_ui_config(&ov.cfg);
                }
            }
            UiHitId::ApplyPreset(preset) => {
                if let Ok(mut ov) = state.interact.lock() {
                    ov.cfg.apply_preset(preset);
                    ov.last_anim_tick = Instant::now();
                    save_viewer_ui_config(&ov.cfg);
                }
            }
            UiHitId::ToggleToolbarItem(item) => {
                if let Ok(mut ov) = state.interact.lock() {
                    ov.cfg.toggle_item(item);
                    ov.last_anim_tick = Instant::now();
                    save_viewer_ui_config(&ov.cfg);
                }
            }
            UiHitId::MoveToolbarItemUp(item) => {
                if let Ok(mut ov) = state.interact.lock() {
                    if ov.cfg.move_item(item, -1) {
                        ov.last_anim_tick = Instant::now();
                        save_viewer_ui_config(&ov.cfg);
                    }
                }
            }
            UiHitId::MoveToolbarItemDown(item) => {
                if let Ok(mut ov) = state.interact.lock() {
                    if ov.cfg.move_item(item, 1) {
                        ov.last_anim_tick = Instant::now();
                        save_viewer_ui_config(&ov.cfg);
                    }
                }
            }
            UiHitId::OpenLayoutTab => {
                if let Ok(mut ov) = state.interact.lock() {
                    ov.open_popup(ActivePopup::ControlHub(HubTab::Layout));
                }
            }
            UiHitId::ClosePopup => {
                if let Ok(mut ov) = state.interact.lock() {
                    ov.close_popup();
                }
            }
            UiHitId::SelectDisplay(idx) => {
                if let Ok(mut ov) = state.interact.lock() {
                    ov.trigger_pending_action(UiHitId::SelectDisplay(idx), &ui_snap);
                }
                if let Ok(mut ui) = state.ui_state.lock() {
                    ui.active_display = idx;
                }
                send_sc(ViewerShortcutAction::SwitchDisplay(idx));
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
            UiHitId::ToggleAutoUnlock => send_sc(ViewerShortcutAction::ToggleAutoUnlock),
            UiHitId::UnlockHostNow => send_sc(ViewerShortcutAction::UnlockHostNow),
            UiHitId::ToggleMic => send_sc(ViewerShortcutAction::ToggleMic),
            UiHitId::NextScreen => {
                if let Ok(mut ov) = state.interact.lock() {
                    ov.trigger_pending_action(UiHitId::NextScreen, &ui_snap);
                }
                send_sc(ViewerShortcutAction::NextScreen);
            }
            UiHitId::PrevScreen => {
                if let Ok(mut ov) = state.interact.lock() {
                    ov.trigger_pending_action(UiHitId::PrevScreen, &ui_snap);
                }
                send_sc(ViewerShortcutAction::PrevScreen);
            }
            UiHitId::VddCreateExtend => {
                if !is_vdd_available(&ui_snap.vdd_status) {
                    return;
                }
                if let Ok(mut ov) = state.interact.lock() {
                    ov.trigger_pending_action(UiHitId::VddCreateExtend, &ui_snap);
                }
                send_sc(ViewerShortcutAction::CreateVirtualDisplayExtend);
            }
            UiHitId::VddCreateSolo => {
                if !is_vdd_available(&ui_snap.vdd_status) {
                    return;
                }
                if let Ok(mut ov) = state.interact.lock() {
                    ov.trigger_pending_action(UiHitId::VddCreateSolo, &ui_snap);
                }
                send_sc(ViewerShortcutAction::CreateVirtualDisplaySolo);
            }
            UiHitId::VddDestroyAll => {
                if !is_vdd_available(&ui_snap.vdd_status) {
                    return;
                }
                if let Ok(mut ov) = state.interact.lock() {
                    ov.trigger_pending_action(UiHitId::VddDestroyAll, &ui_snap);
                }
                send_sc(ViewerShortcutAction::DestroyVirtualDisplay);
            }
            UiHitId::ToggleClipboard => send_sc(ViewerShortcutAction::ToggleClipboard),
            UiHitId::ToggleNetHud => {
                toggle_net_hud_state_and_persist(state);
                send_sc(ViewerShortcutAction::ToggleNetHud);
            }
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
            UiHitId::RequestIdr => {
                if let Ok(mut ov) = state.interact.lock() {
                    ov.trigger_pending_action(UiHitId::RequestIdr, &ui_snap);
                }
                send_sc(ViewerShortcutAction::RequestIdr);
            }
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
            UiHitId::RebootHost | UiHitId::ShutdownHost | UiHitId::UpdateHost => {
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
                    if let Ok(mut ov) = state.interact.lock() {
                        ov.active_popup = ActivePopup::None;
                    }
                    send_sc(match id {
                        UiHitId::RebootHost => ViewerShortcutAction::RebootHost,
                        UiHitId::ShutdownHost => ViewerShortcutAction::ShutdownHost,
                        _ => ViewerShortcutAction::UpdateHost,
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
            IconKind::Close => {
                let d = r * 0.48;
                rt.DrawLine(d2d_pt(cx - d, cy - d), d2d_pt(cx + d, cy + d), brush, sw * 1.1, st);
                rt.DrawLine(d2d_pt(cx + d, cy - d), d2d_pt(cx - d, cy + d), brush, sw * 1.1, st);
            }
            IconKind::Pin => {
                // Top anchor bar + upward chevron (intuitive pin / auto-hide topbar icon)
                rt.DrawLine(d2d_pt(cx - r * 0.52, cy - r * 0.46), d2d_pt(cx + r * 0.52, cy - r * 0.46), brush, sw * 1.05, st);
                let pts = [
                    (cx - r * 0.44, cy + r * 0.36),
                    (cx, cy - r * 0.12),
                    (cx + r * 0.44, cy + r * 0.36),
                ];
                draw_poly(factory, rt, brush, st, &pts, false, None, Some((color, sw * 1.05)));
            }
            IconKind::DragDots => {
                let dr = (sz * 0.085).max(1.0);
                let dx = sz * 0.16;
                let dy = sz * 0.25;
                for row in [-1.0f32, 0.0, 1.0] {
                    for col in [-1.0f32, 1.0] {
                        rt.FillEllipse(
                            &D2D1_ELLIPSE {
                                point: d2d_pt(cx + col * dx, cy + row * dy),
                                radiusX: dr,
                                radiusY: dr,
                            },
                            brush,
                        );
                    }
                }
            }
            IconKind::Mic => {
                let cap = d2d_rect(cx - r * 0.32, cy - r * 0.76, cx + r * 0.32, cy + r * 0.16);
                stroke_rrect(rt, brush, cap, r * 0.32, color, sw);
                draw_arc_path(factory, rt, brush, st, cx, cy - r * 0.02, r * 0.56, 0.05 * PI, 0.90 * PI, sw, color);
                brush.SetColor(&color);
                rt.DrawLine(d2d_pt(cx, cy + r * 0.54), d2d_pt(cx, cy + r * 0.80), brush, sw, st);
                rt.DrawLine(d2d_pt(cx - r * 0.34, cy + r * 0.80), d2d_pt(cx + r * 0.34, cy + r * 0.80), brush, sw, st);
            }
            IconKind::Pen => {
                let body = [
                    (cx - r * 0.66, cy + r * 0.66),
                    (cx - r * 0.46, cy + r * 0.16),
                    (cx + r * 0.34, cy - r * 0.64),
                    (cx + r * 0.68, cy - r * 0.30),
                    (cx - r * 0.12, cy + r * 0.50),
                ];
                draw_poly(factory, rt, brush, st, &body, true, None, Some((color, sw)));
            }
            IconKind::MouseLock => {
                brush.SetColor(&color);
                rt.DrawEllipse(
                    &D2D1_ELLIPSE {
                        point: d2d_pt(cx, cy),
                        radiusX: r * 0.56,
                        radiusY: r * 0.56,
                    },
                    brush,
                    sw,
                    st,
                );
                rt.DrawLine(d2d_pt(cx - r * 0.84, cy), d2d_pt(cx - r * 0.36, cy), brush, sw, st);
                rt.DrawLine(d2d_pt(cx + r * 0.36, cy), d2d_pt(cx + r * 0.84, cy), brush, sw, st);
                rt.DrawLine(d2d_pt(cx, cy - r * 0.84), d2d_pt(cx, cy - r * 0.36), brush, sw, st);
                rt.DrawLine(d2d_pt(cx, cy + r * 0.36), d2d_pt(cx, cy + r * 0.84), brush, sw, st);
                rt.FillEllipse(
                    &D2D1_ELLIPSE {
                        point: d2d_pt(cx, cy),
                        radiusX: r * 0.14,
                        radiusY: r * 0.14,
                    },
                    brush,
                );
            }
            IconKind::Desktop => {
                let mon = d2d_rect(cx - r * 0.78, cy - r * 0.62, cx + r * 0.78, cy + r * 0.38);
                stroke_rrect(rt, brush, mon, r * 0.18, color, sw);
                brush.SetColor(&color);
                rt.DrawLine(d2d_pt(cx, cy + r * 0.38), d2d_pt(cx, cy + r * 0.70), brush, sw, st);
                rt.DrawLine(d2d_pt(cx - r * 0.38, cy + r * 0.70), d2d_pt(cx + r * 0.38, cy + r * 0.70), brush, sw, st);
            }
            IconKind::UpArrow => {
                let pts = [
                    (cx - r * 0.48, cy + r * 0.22),
                    (cx, cy - r * 0.30),
                    (cx + r * 0.48, cy + r * 0.22),
                ];
                draw_poly(factory, rt, brush, st, &pts, false, None, Some((color, sw * 1.1)));
            }
            IconKind::DownArrow => {
                let pts = [
                    (cx - r * 0.48, cy - r * 0.22),
                    (cx, cy + r * 0.30),
                    (cx + r * 0.48, cy - r * 0.22),
                ];
                draw_poly(factory, rt, brush, st, &pts, false, None, Some((color, sw * 1.1)));
            }
            IconKind::Layout => {
                let frame = d2d_rect(cx - r * 0.76, cy - r * 0.64, cx + r * 0.76, cy + r * 0.64);
                stroke_rrect(rt, brush, frame, r * 0.20, color, sw);
                brush.SetColor(&color);
                rt.DrawLine(d2d_pt(cx - r * 0.76, cy - r * 0.16), d2d_pt(cx + r * 0.76, cy - r * 0.16), brush, sw * 0.9, st);
                rt.DrawLine(d2d_pt(cx - r * 0.12, cy - r * 0.16), d2d_pt(cx - r * 0.12, cy + r * 0.64), brush, sw * 0.9, st);
            }
            IconKind::Ball => {
                brush.SetColor(&color);
                rt.DrawEllipse(
                    &D2D1_ELLIPSE {
                        point: d2d_pt(cx, cy),
                        radiusX: r * 0.70,
                        radiusY: r * 0.70,
                    },
                    brush,
                    sw,
                    st,
                );
                rt.FillEllipse(
                    &D2D1_ELLIPSE {
                        point: d2d_pt(cx, cy),
                        radiusX: r * 0.26,
                        radiusY: r * 0.26,
                    },
                    brush,
                );
            }
            IconKind::SideLeft => {
                let frame = d2d_rect(cx - r * 0.76, cy - r * 0.64, cx + r * 0.76, cy + r * 0.64);
                stroke_rrect(rt, brush, frame, r * 0.20, color, sw);
                fill_rrect(rt, brush, d2d_rect(cx - r * 0.60, cy - r * 0.44, cx - r * 0.24, cy + r * 0.44), r * 0.10, color);
            }
            IconKind::SideRight => {
                let frame = d2d_rect(cx - r * 0.76, cy - r * 0.64, cx + r * 0.76, cy + r * 0.64);
                stroke_rrect(rt, brush, frame, r * 0.20, color, sw);
                fill_rrect(rt, brush, d2d_rect(cx + r * 0.24, cy - r * 0.44, cx + r * 0.60, cy + r * 0.44), r * 0.10, color);
            }
        }
    }

    /// Refined animated Apple/Liquid-Glass pill toggle switch (`progress` in 0.0..=1.0).
    unsafe fn draw_toggle_switch(
        rt: &ID2D1RenderTarget,
        brush: &ID2D1SolidColorBrush,
        rc: D2D_RECT_F,
        progress: f32,
        alpha: f32,
        s: f32,
    ) {
        let p = progress.clamp(0.0, 1.0);
        let a = alpha.clamp(0.0, 1.0);
        let h = rc.bottom - rc.top;
        let w = rc.right - rc.left;
        let r = h * 0.5;

        // Smooth liquid color blend from frosted slate glass (OFF) -> luminous Qlink Blue (ON)
        let track_col = D2D1_COLOR_F {
            r: ((1.0 - p) * 255.0 + p * 10.0) / 255.0,
            g: ((1.0 - p) * 255.0 + p * 132.0) / 255.0,
            b: ((1.0 - p) * 255.0 + p * 255.0) / 255.0,
            a: ((1.0 - p) * 0.14 + p * 0.94) * a,
        };
        fill_rrect(rt, brush, rc, r, track_col);

        // Crisp hairline glass border around track
        let rim_col = D2D1_COLOR_F {
            r: ((1.0 - p) * 255.0 + p * 130.0) / 255.0,
            g: ((1.0 - p) * 255.0 + p * 204.0) / 255.0,
            b: 1.0,
            a: ((1.0 - p) * 0.18 + p * 0.44) * a,
        };
        stroke_rrect(rt, brush, rc, r, rim_col, 0.9 * s);

        // Subtle upper catchlight inside track
        if w > h + 4.0 * s {
            brush.SetColor(&rgba(255, 255, 255, (0.10 + 0.14 * p) * a));
            rt.DrawLine(
                d2d_pt(rc.left + r * 0.85, rc.top + 1.1 * s),
                d2d_pt(rc.right - r * 0.85, rc.top + 1.1 * s),
                brush,
                0.75 * s,
                None,
            );
        }

        // Generously padded pearl-white knob with subtle mid-flight liquid stretch!
        let pad = (h * 0.125).max(2.3 * s);
        let kr = ((h - pad * 2.0) * 0.5).max(3.0 * s);
        let stretch = 1.0 + 0.12 * (4.0 * p * (1.0 - p));
        let rx = kr * stretch;
        let travel = (w - pad * 2.0 - kr * 2.0).max(0.0);
        let kx = rc.left + pad + kr + travel * p;
        let ky = (rc.top + rc.bottom) * 0.5;

        // Subtle contact ring for depth without harsh dark shadow
        brush.SetColor(&rgba(0, 0, 0, 0.14 * a));
        rt.FillEllipse(
            &D2D1_ELLIPSE { point: d2d_pt(kx, ky + 0.6 * s), radiusX: rx + 0.5 * s, radiusY: kr + 0.5 * s },
            brush,
        );
        // Pearl-white luminous knob
        brush.SetColor(&rgba(250, 252, 255, 0.98 * a));
        rt.FillEllipse(
            &D2D1_ELLIPSE { point: d2d_pt(kx, ky), radiusX: rx, radiusY: kr },
            brush,
        );
    }

    /// Cohesive inner translucent card surface with subtle hairline rim (replaces mismatched flat gray boxes).
    unsafe fn draw_glass_card(
        rt: &ID2D1RenderTarget,
        brush: &ID2D1SolidColorBrush,
        rc: D2D_RECT_F,
        radius: f32,
        alpha: f32,
        hovered: bool,
        s: f32,
    ) {
        let a = alpha.clamp(0.0, 1.0);
        fill_rrect(
            rt,
            brush,
            rc,
            radius,
            rgba(255, 255, 255, (if hovered { 0.105 } else { 0.056 }) * a),
        );
        stroke_rrect(
            rt,
            brush,
            rc,
            radius,
            rgba(255, 255, 255, (if hovered { 0.14 } else { 0.085 }) * a),
            0.85 * s,
        );
    }

    /// Refined translucent liquid-glass panel surface with crisp specular top edge and hairline rim.
    /// Intentionally uses ZERO hard-edge black backdrop rectangles so there is never an ugly dark halo.
    unsafe fn draw_glass_surface(
        rt: &ID2D1RenderTarget,
        brush: &ID2D1SolidColorBrush,
        rc: D2D_RECT_F,
        radius: f32,
        alpha: f32,
        elevated: bool,
        s: f32,
    ) {
        let a = alpha.clamp(0.0, 1.0);
        if a <= 0.005 {
            return;
        }
        let base_alpha = if elevated { 0.93 } else { 0.88 };
        fill_rrect(rt, brush, rc, radius, rgba(17, 20, 28, base_alpha * a));
        // Subtle top-edge liquid specular catchlight (clamped cleanly inside top radius)
        let hl_inset = (radius * 0.72).min((rc.right - rc.left) * 0.25);
        if rc.right - rc.left > hl_inset * 2.0 + 4.0 * s {
            brush.SetColor(&rgba(255, 255, 255, 0.16 * a));
            rt.DrawLine(
                d2d_pt(rc.left + hl_inset, rc.top + 0.9 * s),
                d2d_pt(rc.right - hl_inset, rc.top + 0.9 * s),
                brush,
                0.85 * s,
                None,
            );
        }
        stroke_rrect(
            rt,
            brush,
            rc,
            radius,
            rgba(255, 255, 255, (if elevated { 0.15 } else { 0.13 }) * a),
            1.0 * s,
        );
    }

    /// Subtle traveling liquid-light shimmer rendered inside pending async action buttons.
    unsafe fn draw_action_shimmer(
        rt: &ID2D1RenderTarget,
        brush: &ID2D1SolidColorBrush,
        rc: D2D_RECT_F,
        radius: f32,
        elapsed: f32,
        alpha: f32,
    ) {
        let w = (rc.right - rc.left).max(1.0);
        let cycle = (elapsed * 1.45) % 1.0;
        let band_w = (w * 0.42).max(12.0);
        let cx = rc.left - band_w * 0.5 + (w + band_w) * cycle;
        let band = d2d_rect(cx - band_w * 0.5, rc.top, cx + band_w * 0.5, rc.bottom);
        rt.PushAxisAlignedClip(&rc, D2D1_ANTIALIAS_MODE_PER_PRIMITIVE);
        fill_rrect(rt, brush, band, radius * 0.5, rgba(130, 200, 255, 0.24 * alpha));
        rt.PopAxisAlignedClip();
        let pulse = 0.5 + 0.5 * (elapsed * 5.5).sin();
        stroke_rrect(rt, brush, rc, radius, rgba(100, 185, 255, (0.35 + 0.35 * pulse) * alpha), 1.0);
    }

    /// Single source of truth mapping all 31 customizable toolbar items to `(hit_id, icon, active, tooltip)`.
    #[allow(clippy::too_many_arguments)]
    fn direct_item_meta(
        item: ToolbarItemId,
        ui: &ViewerUiState,
        is_fs: bool,
        annotate_on: bool,
        mouse_locked: bool,
        vsync_on: bool,
        scale_fill: bool,
        pinned: bool,
    ) -> (UiHitId, IconKind, bool, &'static str) {
        match item {
            ToolbarItemId::Mute => (
                UiHitId::ToggleMute,
                if ui.muted { IconKind::SpeakerOff } else { IconKind::SpeakerOn },
                !ui.muted,
                if ui.muted { "取消静音" } else { "静音" },
            ),
            ToolbarItemId::Files => (UiHitId::OpenFiles, IconKind::Folder, false, "下载目录"),
            ToolbarItemId::Privacy => (UiHitId::TogglePrivacy, IconKind::Shield, ui.privacy_active, "隐私防窥"),
            ToolbarItemId::Fullscreen => (
                UiHitId::ToggleFullscreen,
                IconKind::Fullscreen,
                is_fs,
                if is_fs { "退出全屏" } else { "全屏" },
            ),
            ToolbarItemId::Clipboard => (UiHitId::ToggleClipboard, IconKind::Clipboard, ui.clipboard_enabled, "剪贴板"),
            ToolbarItemId::Annotate => (UiHitId::ToggleAnnotate, IconKind::Pen, annotate_on, "屏幕批注"),
            ToolbarItemId::ClearAnnotate => (UiHitId::ClearAnnotations, IconKind::Refresh, false, "清除批注"),
            ToolbarItemId::ViewOnly => (UiHitId::ToggleViewMode, IconKind::Eye, ui.view_only, "仅观看"),
            ToolbarItemId::MouseLock => (UiHitId::ToggleMouseLock, IconKind::MouseLock, mouse_locked, "游戏锁鼠"),
            ToolbarItemId::Mic => (UiHitId::ToggleMic, IconKind::Mic, ui.mic_active, "麦克风"),
            ToolbarItemId::HostMute => (UiHitId::ToggleHostMute, IconKind::SpeakerOff, ui.host_muted, "被控静音"),
            ToolbarItemId::RefreshIdr => (UiHitId::RequestIdr, IconKind::Refresh, false, "刷新画面"),
            ToolbarItemId::NetHud => (UiHitId::ToggleNetHud, IconKind::Signal, ui.show_net_hud, "左上角浮窗"),
            ToolbarItemId::ScaleFill => (UiHitId::ToggleScaleFill, IconKind::Displays, scale_fill, "拉伸铺满"),
            ToolbarItemId::Vsync => (UiHitId::ToggleVsync, IconKind::Displays, vsync_on, "垂直同步"),
            ToolbarItemId::RelayAssist => (UiHitId::ToggleRelayAssist, IconKind::Signal, ui.relay_assist, "中转辅助"),
            ToolbarItemId::LockOnDisconnect => (UiHitId::ToggleLockOnDisconnect, IconKind::Lock, ui.lock_on_disconnect, "断开锁屏"),
            ToolbarItemId::AutoUnlock => (UiHitId::ToggleAutoUnlock, IconKind::Lock, ui.auto_unlock_enabled, "自动解锁"),
            ToolbarItemId::ShowDesktop => (UiHitId::ShowDesktop, IconKind::Desktop, false, "显示桌面"),
            ToolbarItemId::ShowAllWindows => (UiHitId::ShowAllWindows, IconKind::Grid, false, "多任务"),
            ToolbarItemId::SwitchWindow => (UiHitId::SwitchWindow, IconKind::Displays, false, "切换窗口"),
            ToolbarItemId::TaskManager => (UiHitId::TaskManager, IconKind::Sliders, false, "任务管理"),
            ToolbarItemId::SendCad => (UiHitId::SendCad, IconKind::Shield, false, "CAD"),
            ToolbarItemId::LockHost => (UiHitId::LockWorkstation, IconKind::Lock, false, "锁定电脑"),
            ToolbarItemId::Minimize => (UiHitId::MinimizeWindow, IconKind::Minimize, false, "最小化"),
            ToolbarItemId::Pin => (
                UiHitId::TopbarTogglePin,
                IconKind::Pin,
                pinned,
                if pinned { "自动隐藏" } else { "固定栏" },
            ),
            ToolbarItemId::Displays => (UiHitId::NextScreen, IconKind::Displays, false, "切换屏幕"),
            ToolbarItemId::VddExtend => (UiHitId::VddCreateExtend, IconKind::Displays, false, "扩展虚屏"),
            ToolbarItemId::VddSolo => (UiHitId::VddCreateSolo, IconKind::Shield, ui.vdd_solo_active, "独占熄屏"),
            ToolbarItemId::NetStats => (UiHitId::OpenNetworkMicro, IconKind::Signal, false, "网络状态"),
            ToolbarItemId::Quality => (UiHitId::OpenQualityMicro, IconKind::QualityHd, false, "画质帧率"),
        }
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

    include!("window_popups.rs");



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
                    if let Some(ref tracker) = renderer.latency {
                        if let Ok(mut tracker) = tracker.lock() {
                            tracker.reset_display_observation();
                        }
                    }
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
                .map(|ov| {
                    matches!(ov.render_popup, ActivePopup::ControlHub(HubTab::Security))
                        && ov.security_wp_open
                })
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

            // In decoupled UI-device mode, UI Direct2D paints on an independent same-adapter D3D11
            // device synchronized via bidirectional GPU fences — ZERO `d3d_ctx_lock` contention!
            // Only acquire `d3d_ctx_lock` when `QLINK_PRESENT_LOCKED_D3D=1` or fallback mode is active.
            let _d3d_ctx_guard = if nv12_shader {
                renderer.presenter.as_ref().and_then(|p| {
                    if p.needs_d3d_ctx_lock() {
                        Some(p.lock_d3d_context())
                    } else {
                        None
                    }
                })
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

            rt.BeginDraw();
            // Offscreen UI texture clears to transparent (alpha=0) when video is active so video shows cleanly underneath!
            if nv12_shader && has_video {
                rt.Clear(Some(&rgba(0, 0, 0, 0.0)));
            } else {
                rt.Clear(Some(&rgba(0, 0, 0, 1.0)));
            }

            let mut ov = state.interact.lock().unwrap_or_else(|e| e.into_inner());
            ov.hit_boxes.clear();
            ov.bar_rect = d2d_rect(0.0, 0.0, 0.0, 0.0);
            ov.popup_rect = d2d_rect(0.0, 0.0, 0.0, 0.0);
            ov.ball_rect = d2d_rect(0.0, 0.0, 0.0, 0.0);

            if !has_video {
                // ==================== Restrained Liquid-Glass Connecting Screen ====================
                let _ = ov.advance_animations(false, false);
                let close_p = ease_out_quint(ov.closing_progress());
                let life_a = (1.0 - close_p).clamp(0.0, 1.0);
                let breathe = 0.5 + 0.5 * (elapsed_sec * 2.1).sin();
                let cx = cw * 0.5;
                let cy = ch * 0.44 - close_p * 12.0 * s;

                // Soft breathing aura rings (pure subtle translucent rings, zero heavy glow)
                let aura_r1 = (24.0 + breathe * 6.0) * s;
                let aura_r2 = (34.0 + breathe * 9.0) * s;
                brush.SetColor(&rgba(10, 132, 255, (0.09 + 0.07 * breathe) * life_a));
                rt.DrawEllipse(
                    &D2D1_ELLIPSE { point: d2d_pt(cx, cy), radiusX: aura_r2, radiusY: aura_r2 },
                    &brush,
                    1.0 * s,
                    None,
                );
                brush.SetColor(&rgba(10, 132, 255, (0.14 + 0.08 * (1.0 - breathe)) * life_a));
                rt.DrawEllipse(
                    &D2D1_ELLIPSE { point: d2d_pt(cx, cy), radiusX: aura_r1, radiusY: aura_r1 },
                    &brush,
                    1.2 * s,
                    None,
                );

                // Fluid orbiting dual arcs
                let r = 17.5 * s;
                let angle = (elapsed_sec * 1.15 * 2.0 * PI) % (2.0 * PI);
                let sweep = (0.68 + 0.16 * breathe) * PI;
                draw_arc_path(&factory, &rt, &brush, st_ref, cx, cy, r, angle, sweep, 2.6 * s, rgba(240, 246, 255, 0.96 * life_a));
                draw_arc_path(&factory, &rt, &brush, st_ref, cx, cy, r, angle + PI, sweep * 0.82, 2.4 * s, rgba(64, 156, 255, 0.92 * life_a));

                // Status glass pill
                let st_w = (status_txt.chars().count() as f32 * 11.8 + 44.0).clamp(156.0, cw - 48.0) * s;
                let st_h = 30.0 * s;
                let st_rc = d2d_rect(cx - st_w * 0.5, cy + aura_r2 + 12.0 * s, cx + st_w * 0.5, cy + aura_r2 + 12.0 * s + st_h);
                draw_glass_surface(&rt, &brush, st_rc, st_h * 0.5, life_a, false, s);
                brush.SetColor(&rgba(64, 156, 255, (0.55 + 0.45 * breathe) * life_a));
                rt.FillEllipse(
                    &D2D1_ELLIPSE {
                        point: d2d_pt(st_rc.left + 15.0 * s, (st_rc.top + st_rc.bottom) * 0.5),
                        radiusX: 3.2 * s,
                        radiusY: 3.2 * s,
                    },
                    &brush,
                );
                draw_text(
                    &rt,
                    &brush,
                    &fonts.status,
                    &status_txt,
                    d2d_rect(st_rc.left + 24.0 * s, st_rc.top, st_rc.right - 12.0 * s, st_rc.bottom),
                    rgba(242, 246, 255, 0.92 * life_a),
                    DWRITE_TEXT_ALIGNMENT_CENTER,
                );

                // Clean glass exit pill
                let btn_w = 136.0 * s;
                let btn_h = 38.0 * s;
                let btn_l = (cw - btn_w) * 0.5;
                let btn_t = (ch - 88.0 * s).max(st_rc.bottom + 28.0 * s);
                let btn_rc = d2d_rect(btn_l, btn_t, btn_l + btn_w, btn_t + btn_h);
                let hovered = ov.hovered == UiHitId::ConnectingExit;
                draw_glass_surface(&rt, &brush, btn_rc, btn_h * 0.5, life_a, hovered, s);
                if hovered {
                    fill_rrect(&rt, &brush, btn_rc, btn_h * 0.5, rgba(255, 255, 255, 0.08 * life_a));
                }
                draw_text(&rt, &brush, &fonts.body_bold, "退出远控", btn_rc, rgba(255, 255, 255, 0.96 * life_a), DWRITE_TEXT_ALIGNMENT_CENTER);
                if close_p < 0.1 {
                    ov.hit_boxes.push(HitBox { rect: btn_rc, id: UiHitId::ConnectingExit });
                }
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

                // ==================== 2. 3-Mode Customizable Liquid-Glass Control Bar ====================
                // Supports TopBar (Left/Center/Right/Custom Drag), SideRail (Left/Right), and
                // Edge-Docked FloatingBall — with ZERO black backdrop shadow, restrained liquid spring
                // animations, and direct-execution customizable buttons.
                let _ = ov.advance_animations(true, ui.show_net_hud);
                let close_p = ease_out_quint(ov.closing_progress());
                let life_a = (1.0 - close_p).clamp(0.0, 1.0);
                let first_fade = ov.first_frame_spring.value.clamp(0.0, 1.0);
                if first_fade < 0.99 {
                    // Smooth cross-fade transition veil from connecting screen into live video
                    fill_rrect(
                        &rt,
                        &brush,
                        d2d_rect(0.0, 0.0, cw, ch),
                        0.0,
                        rgba(8, 10, 14, (1.0 - first_fade) * 0.68),
                    );
                }

                let bar_vis = ov.bar_vis.value.clamp(0.0, 1.0);
                let bar_a = bar_vis * life_a;
                let hud_vis = ov.hud_vis.value.clamp(0.0, 1.0);
                let hud_a = hud_vis * life_a;
                let pop_raw = ov.popup_vis.value.clamp(0.0, 1.0);
                let pop_a = pop_raw * life_a;
                let bar_hovered = ov.hovered;
                let annotate_active_now = state.annotate_mode.load(Ordering::Acquire);
                let mouse_locked_now = state.mouse_locked.load(Ordering::Acquire);
                let vsync_now = state.vsync_enabled.load(Ordering::Acquire);
                let scale_fill_now = ov.scale_fill;
                let pinned_now = ov.cfg.pinned;
                let pending_shimmer = ov.pending_shimmer_phase(&ui);
                let active_popup_now = ov.active_popup;
                let mode_now = ov.cfg.mode;
                let side_edge_now = ov.cfg.side_edge;
                let dwell_prog = ov
                    .dwell_since
                    .map(|t0| (t0.elapsed().as_secs_f32() / 0.24).clamp(0.0, 1.0))
                    .unwrap_or(0.0);

                // When Top-Left Desktop Network HUD is enabled (`ui.show_net_hud`), hide the redundant
                // `NetStats` chip from the toolbar so network telemetry shows cleanly in top-left only!
                let visible_items: Vec<ToolbarItemId> = ov
                    .cfg
                    .enabled_items()
                    .filter(|it| !(ui.view_only && it.controller_only()))
                    .filter(|it| !(ui.show_net_hud && *it == ToolbarItemId::NetStats))
                    .collect();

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
                    format!("{}fps", ui.target_fps)
                };
                let q_chip_txt = format!("{}·{}", q_short, fps_short);
                let rate_txt = if ui.mbps >= 1.0 {
                    format!("{:.1}M", ui.mbps)
                } else {
                    format!("{:.0}K", (ui.mbps * 1000.0).max(0.0))
                };
                let displayed_fps_txt = if !ui.fps_known { "— fps".to_string() } else if ui.fps > 0.0 { format!("≥{:.0}fps", ui.fps) } else { "0fps".to_string() };
                let rtt_txt = if ui.rtt_ms > 0.0 { format!("{:.0}ms", ui.rtt_ms) } else { "— ms".to_string() };
                let net_txt = if ui.is_relay_only {
                    format!("中转 {} · {} · {}", rtt_txt, displayed_fps_txt, rate_txt)
                } else {
                    format!("{} · {} · {}", rtt_txt, displayed_fps_txt, rate_txt)
                };
                let net_dot_col = |a: f32| {
                    if ui.is_relay_only {
                        rgba(255, 180, 0, a)
                    } else if ui.rtt_ms <= 0.0 {
                        rgba(160, 160, 160, a)
                    } else if ui.rtt_ms < 20.0 {
                        rgba(48, 209, 88, a)
                    } else if ui.rtt_ms < 65.0 {
                        rgba(100, 210, 255, a)
                    } else {
                        rgba(255, 159, 10, a)
                    }
                };
                let disp_cnt = ui.display_count.clamp(1, 4);
                let vdd_available = is_vdd_available(&ui.vdd_status);
                let vdd_active = ui.vdd_status == "active";
                let mut topbar_bottom = 12.0 * s;

                match mode_now {
                    BarMode::TopBar => {
                        let bar_h = 38.0 * s;
                        let pad_x = 8.0 * s;
                        let item_h = 26.0 * s;
                        let gap = 4.0 * s;
                        let div_w = 9.0 * s;
                        let drag_w = 16.0 * s;
                        let icon_btn_w = 28.0 * s;
                        let disp_tab_w = 44.0 * s;
                        let vdd_ext_w = 54.0 * s;
                        let vdd_solo_w = 62.0 * s;
                        let vdd_off_w = 50.0 * s;
                        let q_chip_w = 88.0 * s;
                        // Fixed stable width prevents bar horizontal jitter when latency/FPS digits fluctuate!
                        let net_chip_w = if ui.is_relay_only { 174.0 * s } else { 146.0 * s };

                        // Compute exact bar width from enabled items + drag grip + 3 core buttons
                        let mut content_w = drag_w + gap;
                        let mut has_any_custom = false;
                        for &item in &visible_items {
                            has_any_custom = true;
                            content_w += match item {
                                ToolbarItemId::Displays => disp_cnt as f32 * (disp_tab_w + gap),
                                ToolbarItemId::VddExtend => vdd_ext_w + gap,
                                ToolbarItemId::VddSolo => {
                                    vdd_solo_w + gap + if vdd_active { vdd_off_w + gap } else { 0.0 }
                                }
                                ToolbarItemId::NetStats => net_chip_w + gap,
                                ToolbarItemId::Quality => q_chip_w + gap,
                                _ => icon_btn_w + gap,
                            };
                        }
                        if has_any_custom {
                            content_w += div_w;
                        }
                        // Control Hub + Exit stay permanently anchored; all other 31 functions (incl. Pin) are customizable!
                        let core_w = 2.0 * icon_btn_w + gap;
                        let total_w = (pad_x * 2.0 + content_w + core_w)
                            .min((cw - 24.0 * s).max(180.0 * s));

                        let target_x = match ov.cfg.topbar_align {
                            TopBarAlign::Left => 14.0 * s,
                            TopBarAlign::Center => ((cw - total_w) * 0.5).max(12.0 * s),
                            TopBarAlign::Right => (cw - total_w - 14.0 * s).max(12.0 * s),
                            TopBarAlign::Custom => (ov.cfg.custom_x_ratio * cw - total_w * 0.5)
                                .clamp(10.0 * s, (cw - total_w - 10.0 * s).max(10.0 * s)),
                        };
                        let target_y = match ov.cfg.topbar_align {
                            TopBarAlign::Custom => (ov.cfg.custom_y_ratio * ch)
                                .clamp(8.0 * s, (ch - bar_h - 10.0 * s).max(8.0 * s)),
                            _ => 8.0 * s,
                        };
                        if let Some((lx, ly)) = ov.drag_live_pos {
                            if ov.drag_kind == DragKind::TopBar {
                                ov.bar_x_spring.snap(lx.clamp(10.0 * s, (cw - total_w - 10.0 * s).max(10.0 * s)));
                                ov.bar_y_spring.snap(ly.clamp(6.0 * s, (ch - bar_h - 10.0 * s).max(6.0 * s)));
                                ov.bar_pos_init = true;
                            }
                        } else if !ov.bar_pos_init {
                            ov.bar_x_spring.snap(target_x);
                            ov.bar_y_spring.snap(target_y);
                            ov.bar_pos_init = true;
                        } else {
                            ov.bar_x_spring.set_target(target_x);
                            ov.bar_y_spring.set_target(target_y);
                        }

                        let bar_l = ov.bar_x_spring.value.clamp(10.0 * s, (cw - total_w - 10.0 * s).max(10.0 * s));
                        let bar_base_y = ov.bar_y_spring.value.clamp(6.0 * s, (ch - bar_h - 10.0 * s).max(6.0 * s));
                        let slide_y = -(1.0 - ov.bar_vis.value) * (bar_h + 16.0 * s) - close_p * 12.0 * s;
                        let bar_y = bar_base_y + slide_y;
                        topbar_bottom = (bar_y + bar_h).max(12.0 * s);
                        ov.bar_open_rect = d2d_rect(bar_l, bar_base_y, bar_l + total_w, bar_base_y + bar_h);

                        // Magnetic snap guide pill when dragging near top Left / Center / Right
                        if ov.drag_kind == DragKind::TopBar {
                            if let Some(hint) = ov.drag_snap_hint {
                                let gx = match hint {
                                    TopBarAlign::Left => 14.0 * s + 36.0 * s,
                                    TopBarAlign::Right => cw - 14.0 * s - 36.0 * s,
                                    _ => cw * 0.5,
                                };
                                let g_rc = d2d_rect(gx - 30.0 * s, 3.0 * s, gx + 30.0 * s, 7.0 * s);
                                fill_rrect(&rt, &brush, g_rc, 2.0 * s, rgba(10, 132, 255, 0.85));
                            }
                        }

                        // Auto-hide slim breathing handle anchored at bar's chosen X position (with dwell progress feedback)
                        let hw = 76.0 * s;
                        let hh = 5.5 * s;
                        let hx = (bar_l + total_w * 0.5 - hw * 0.5)
                            .clamp(14.0 * s, (cw - hw - 14.0 * s).max(14.0 * s));
                        let hy = 3.0 * s;
                        let hrc = d2d_rect(hx, hy, hx + hw, hy + hh);
                        ov.edge_tab_rect = hrc;
                        let handle_vis = (1.0 - bar_vis).clamp(0.0, 1.0) * life_a;
                        if handle_vis > 0.02 {
                            let hov = bar_hovered == UiHitId::EdgeRevealTab || dwell_prog > 0.01;
                            fill_rrect(
                                &rt,
                                &brush,
                                hrc,
                                hh * 0.5,
                                if hov {
                                    rgba(36, 42, 56, 0.88 * handle_vis)
                                } else {
                                    rgba(22, 26, 36, 0.72 * handle_vis)
                                },
                            );
                            if dwell_prog > 0.01 {
                                let fill_w = (hw * dwell_prog).max(hh);
                                let cx_h = hx + hw * 0.5;
                                fill_rrect(
                                    &rt,
                                    &brush,
                                    d2d_rect(cx_h - fill_w * 0.5, hy, cx_h + fill_w * 0.5, hy + hh),
                                    hh * 0.5,
                                    rgba(10, 132, 255, 0.94 * handle_vis),
                                );
                            }
                            stroke_rrect(
                                &rt,
                                &brush,
                                hrc,
                                hh * 0.5,
                                if hov { rgba(110, 190, 255, 0.52 * handle_vis) } else { rgba(255, 255, 255, 0.22 * handle_vis) },
                                0.8 * s,
                            );
                            if !ov.bar_should_show() {
                                let hit_rc = d2d_rect(hx - 6.0 * s, 0.0, hx + hw + 6.0 * s, 14.0 * s);
                                ov.hit_boxes.push(HitBox { rect: hit_rc, id: UiHitId::EdgeRevealTab });
                            }
                        }

                        if bar_a > 0.01 {
                            let bar_rc = d2d_rect(bar_l, bar_y, bar_l + total_w, bar_y + bar_h);
                            if bar_vis > 0.45 {
                                ov.bar_rect = bar_rc;
                            }
                            // Pure frosted liquid-glass surface — ZERO black backdrop shadow!
                            draw_glass_surface(&rt, &brush, bar_rc, 13.0 * s, bar_a, false, s);

                            let item_y = bar_y + (bar_h - item_h) * 0.5;
                            let mut cx = bar_rc.left + pad_x;
                            let bar_r_limit = bar_rc.right - pad_x;
                            let core_reserve = core_w + 2.0 * s;
                            let custom_limit = (bar_r_limit - core_reserve - div_w).max(cx);

                            let draw_div = |x: f32| {
                                brush.SetColor(&rgba(255, 255, 255, 0.11 * bar_a));
                                rt.DrawLine(d2d_pt(x, bar_y + 9.0 * s), d2d_pt(x, bar_y + bar_h - 9.0 * s), &brush, 0.9 * s, None);
                            };

                            // Drag grip handle
                            let drag_rc = d2d_rect(cx, item_y, cx + drag_w, item_y + item_h);
                            let drag_hov = bar_hovered == UiHitId::BarDragHandle || ov.drag_kind == DragKind::TopBar;
                            draw_vector_icon(
                                &factory,
                                &rt,
                                &brush,
                                st_ref,
                                IconKind::DragDots,
                                (drag_rc.left + drag_rc.right) * 0.5,
                                (drag_rc.top + drag_rc.bottom) * 0.5,
                                13.0 * s,
                                if drag_hov { rgba(236, 242, 255, 0.92 * bar_a) } else { rgba(170, 178, 196, 0.52 * bar_a) },
                            );
                            if bar_vis > 0.5 {
                                ov.hit_boxes.push(HitBox { rect: drag_rc, id: UiHitId::BarDragHandle });
                            }
                            cx += drag_w + gap;

                            let mut hovered_tip: Option<(f32, &str)> = None;
                            let mut drew_any = false;
                            for &item in &visible_items {
                                match item {
                                    ToolbarItemId::Displays => {
                                        for d_idx in 0..disp_cnt {
                                            if cx + disp_tab_w > custom_limit { break; }
                                            let trc = d2d_rect(cx, item_y, cx + disp_tab_w, item_y + item_h);
                                            let active = ui.active_display == d_idx;
                                            let id = UiHitId::SelectDisplay(d_idx);
                                            let hov = bar_hovered == id;
                                            fill_rrect(
                                                &rt,
                                                &brush,
                                                trc,
                                                7.5 * s,
                                                if active {
                                                    rgba(10, 132, 255, 0.92 * bar_a)
                                                } else if hov {
                                                    rgba(255, 255, 255, 0.12 * bar_a)
                                                } else {
                                                    rgba(255, 255, 255, 0.05 * bar_a)
                                                },
                                            );
                                            if let Some((pid, el)) = pending_shimmer {
                                                if pid == id {
                                                    draw_action_shimmer(&rt, &brush, trc, 7.5 * s, el, bar_a);
                                                }
                                            }
                                            let lbl = format!("屏{}", d_idx + 1);
                                            draw_text(
                                                &rt,
                                                &brush,
                                                if active { &fonts.body_bold } else { &fonts.sub },
                                                &lbl,
                                                trc,
                                                if active { rgba(255, 255, 255, bar_a) } else { rgba(226, 232, 244, 0.90 * bar_a) },
                                                DWRITE_TEXT_ALIGNMENT_CENTER,
                                            );
                                            if bar_vis > 0.5 {
                                                ov.hit_boxes.push(HitBox { rect: trc, id });
                                            }
                                            cx += disp_tab_w + gap;
                                            drew_any = true;
                                        }
                                    }
                                    ToolbarItemId::VddExtend => {
                                        if cx + vdd_ext_w <= custom_limit {
                                            let vrc = d2d_rect(cx, item_y, cx + vdd_ext_w, item_y + item_h);
                                            let hov = vdd_available && bar_hovered == UiHitId::VddCreateExtend;
                                            let item_a = if vdd_available { bar_a } else { bar_a * 0.42 };
                                            fill_rrect(
                                                &rt,
                                                &brush,
                                                vrc,
                                                7.5 * s,
                                                if hov { rgba(10, 132, 255, 0.30 * item_a) } else { rgba(255, 255, 255, 0.06 * item_a) },
                                            );
                                            stroke_rrect(&rt, &brush, vrc, 7.5 * s, rgba(96, 172, 255, if hov { 0.70 } else { 0.30 } * item_a), 0.8 * s);
                                            if vdd_available {
                                                if let Some((pid, el)) = pending_shimmer {
                                                    if pid == UiHitId::VddCreateExtend {
                                                        draw_action_shimmer(&rt, &brush, vrc, 7.5 * s, el, bar_a);
                                                    }
                                                }
                                            }
                                            draw_text(
                                                &rt,
                                                &brush,
                                                &fonts.sub,
                                                "+ 虚屏",
                                                vrc,
                                                if vdd_available {
                                                    rgba(154, 206, 255, 0.96 * bar_a)
                                                } else {
                                                    rgba(156, 165, 182, 0.55 * bar_a)
                                                },
                                                DWRITE_TEXT_ALIGNMENT_CENTER,
                                            );
                                            if vdd_available && bar_vis > 0.5 {
                                                ov.hit_boxes.push(HitBox { rect: vrc, id: UiHitId::VddCreateExtend });
                                            }
                                            cx += vdd_ext_w + gap;
                                            drew_any = true;
                                        }
                                    }
                                    ToolbarItemId::VddSolo => {
                                        if cx + vdd_solo_w <= custom_limit {
                                            let src = d2d_rect(cx, item_y, cx + vdd_solo_w, item_y + item_h);
                                            let hov = vdd_available && bar_hovered == UiHitId::VddCreateSolo;
                                            let active = vdd_available && ui.vdd_solo_active;
                                            let item_a = if vdd_available { bar_a } else { bar_a * 0.42 };
                                            fill_rrect(
                                                &rt,
                                                &brush,
                                                src,
                                                7.5 * s,
                                                if active {
                                                    rgba(10, 132, 255, 0.90 * bar_a)
                                                } else if hov {
                                                    rgba(255, 255, 255, 0.12 * bar_a)
                                                } else {
                                                    rgba(255, 255, 255, 0.05 * item_a)
                                                },
                                            );
                                            if vdd_available {
                                                if let Some((pid, el)) = pending_shimmer {
                                                    if pid == UiHitId::VddCreateSolo {
                                                        draw_action_shimmer(&rt, &brush, src, 7.5 * s, el, bar_a);
                                                    }
                                                }
                                            }
                                            draw_text(
                                                &rt,
                                                &brush,
                                                if active { &fonts.body_bold } else { &fonts.sub },
                                                "独占熄屏",
                                                src,
                                                if active {
                                                    rgba(255, 255, 255, bar_a)
                                                } else if vdd_available {
                                                    rgba(226, 232, 244, 0.90 * bar_a)
                                                } else {
                                                    rgba(156, 165, 182, 0.55 * bar_a)
                                                },
                                                DWRITE_TEXT_ALIGNMENT_CENTER,
                                            );
                                            if vdd_available && bar_vis > 0.5 {
                                                ov.hit_boxes.push(HitBox { rect: src, id: UiHitId::VddCreateSolo });
                                            }
                                            cx += vdd_solo_w + gap;
                                            drew_any = true;
                                        }
                                        if vdd_active && cx + vdd_off_w <= custom_limit {
                                            let drc = d2d_rect(cx, item_y, cx + vdd_off_w, item_y + item_h);
                                            let hov = bar_hovered == UiHitId::VddDestroyAll;
                                            fill_rrect(
                                                &rt,
                                                &brush,
                                                drc,
                                                7.5 * s,
                                                if hov { rgba(239, 68, 68, 0.36 * bar_a) } else { rgba(239, 68, 68, 0.16 * bar_a) },
                                            );
                                            if let Some((pid, el)) = pending_shimmer {
                                                if pid == UiHitId::VddDestroyAll {
                                                    draw_action_shimmer(&rt, &brush, drc, 7.5 * s, el, bar_a);
                                                }
                                            }
                                            draw_text(&rt, &brush, &fonts.sub, "关虚屏", drc, rgba(255, 148, 142, 0.96 * bar_a), DWRITE_TEXT_ALIGNMENT_CENTER);
                                            if bar_vis > 0.5 {
                                                ov.hit_boxes.push(HitBox { rect: drc, id: UiHitId::VddDestroyAll });
                                            }
                                            cx += vdd_off_w + gap;
                                            drew_any = true;
                                        }
                                    }
                                    ToolbarItemId::NetStats => {
                                        if cx + net_chip_w <= custom_limit {
                                            let nrc = d2d_rect(cx, item_y, cx + net_chip_w, item_y + item_h);
                                            let net_active = active_popup_now == ActivePopup::ControlHub(HubTab::Network);
                                            let hov = bar_hovered == UiHitId::OpenNetworkMicro;
                                            fill_rrect(
                                                &rt,
                                                &brush,
                                                nrc,
                                                7.5 * s,
                                                if ui.is_relay_only {
                                                    rgba(255, 159, 10, if hov { 0.28 } else { 0.18 } * bar_a)
                                                } else if net_active {
                                                    rgba(10, 132, 255, 0.26 * bar_a)
                                                } else if hov {
                                                    rgba(255, 255, 255, 0.11 * bar_a)
                                                } else {
                                                    rgba(255, 255, 255, 0.045 * bar_a)
                                                },
                                            );
                                            if net_active {
                                                stroke_rrect(&rt, &brush, nrc, 7.5 * s, rgba(10, 132, 255, 0.62 * bar_a), 0.9 * s);
                                            }
                                            brush.SetColor(&net_dot_col(bar_a));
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
                                                if ui.is_relay_only { rgba(255, 214, 10, bar_a) } else { rgba(235, 240, 250, 0.92 * bar_a) },
                                                DWRITE_TEXT_ALIGNMENT_LEADING,
                                            );
                                            ov.network_anchor = nrc;
                                            if bar_vis > 0.5 {
                                                ov.hit_boxes.push(HitBox { rect: nrc, id: UiHitId::OpenNetworkMicro });
                                            }
                                            cx += net_chip_w + gap;
                                            drew_any = true;
                                        }
                                    }
                                    ToolbarItemId::Quality => {
                                        if cx + q_chip_w <= custom_limit {
                                            let qrc = d2d_rect(cx, item_y, cx + q_chip_w, item_y + item_h);
                                            let q_active = active_popup_now == ActivePopup::ControlHub(HubTab::Quality);
                                            let hov = bar_hovered == UiHitId::OpenQualityMicro;
                                            fill_rrect(
                                                &rt,
                                                &brush,
                                                qrc,
                                                7.5 * s,
                                                if q_active {
                                                    rgba(10, 132, 255, 0.92 * bar_a)
                                                } else if hov {
                                                    rgba(255, 255, 255, 0.12 * bar_a)
                                                } else {
                                                    rgba(255, 255, 255, 0.06 * bar_a)
                                                },
                                            );
                                            draw_text(
                                                &rt,
                                                &brush,
                                                if q_active { &fonts.body_bold } else { &fonts.sub },
                                                &q_chip_txt,
                                                qrc,
                                                if q_active { rgba(255, 255, 255, bar_a) } else { rgba(240, 244, 252, 0.95 * bar_a) },
                                                DWRITE_TEXT_ALIGNMENT_CENTER,
                                            );
                                            ov.quality_anchor = qrc;
                                            if bar_vis > 0.5 {
                                                ov.hit_boxes.push(HitBox { rect: qrc, id: UiHitId::OpenQualityMicro });
                                            }
                                            cx += q_chip_w + gap;
                                            drew_any = true;
                                        }
                                    }
                                    other => {
                                        if cx + icon_btn_w <= custom_limit {
                                            let (id, ic, active, tip) = direct_item_meta(
                                                other,
                                                &ui,
                                                is_fs,
                                                annotate_active_now,
                                                mouse_locked_now,
                                                vsync_now,
                                                scale_fill_now,
                                                pinned_now,
                                            );
                                            let brc = d2d_rect(cx, item_y, cx + icon_btn_w, item_y + item_h);
                                            let hov = bar_hovered == id;
                                            if hov && bar_vis > 0.7 && active_popup_now == ActivePopup::None {
                                                hovered_tip = Some(((brc.left + brc.right) * 0.5, tip));
                                            }
                                            let bg = if active {
                                                rgba(10, 132, 255, if hov { 0.36 } else { 0.24 } * bar_a)
                                            } else if hov {
                                                rgba(255, 255, 255, 0.12 * bar_a)
                                            } else {
                                                rgba(0, 0, 0, 0.0)
                                            };
                                            if bg.a > 0.005 {
                                                fill_rrect(&rt, &brush, brc, 7.5 * s, bg);
                                            }
                                            if let Some((pid, el)) = pending_shimmer {
                                                if pid == id {
                                                    draw_action_shimmer(&rt, &brush, brc, 7.5 * s, el, bar_a);
                                                }
                                            }
                                            let col = if active {
                                                rgba(100, 182, 255, bar_a)
                                            } else {
                                                rgba(232, 238, 248, 0.92 * bar_a)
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
                                            if bar_vis > 0.5 {
                                                ov.hit_boxes.push(HitBox { rect: brc, id });
                                            }
                                            cx += icon_btn_w + gap;
                                            drew_any = true;
                                        }
                                    }
                                }
                            }

                            // Divider + Permanently Anchored Controls (Control Hub + Exit)
                            let core_start_x = (bar_r_limit - core_w).max(cx + if drew_any { div_w } else { 0.0 });
                            if drew_any {
                                draw_div(core_start_x - div_w * 0.5);
                            }
                            let hub_open = matches!(active_popup_now, ActivePopup::ControlHub(_));
                            let core_btns = [
                                (UiHitId::ToggleControlHub, IconKind::Sliders, hub_open, false, "控制面板"),
                                (UiHitId::ExitSession, IconKind::Power, false, true, "退出远控"),
                            ];
                            let mut kx = core_start_x;
                            for (id, ic, active, danger, tip) in core_btns {
                                let brc = d2d_rect(kx, item_y, kx + icon_btn_w, item_y + item_h);
                                let hov = bar_hovered == id;
                                if hov && bar_vis > 0.7 && active_popup_now == ActivePopup::None {
                                    hovered_tip = Some(((brc.left + brc.right) * 0.5, tip));
                                }
                                let bg = if danger && hov {
                                    rgba(225, 52, 52, 0.90 * bar_a)
                                } else if active {
                                    rgba(10, 132, 255, if hov { 0.36 } else { 0.24 } * bar_a)
                                } else if hov {
                                    rgba(255, 255, 255, 0.12 * bar_a)
                                } else {
                                    rgba(0, 0, 0, 0.0)
                                };
                                if bg.a > 0.005 {
                                    fill_rrect(&rt, &brush, brc, 7.5 * s, bg);
                                }
                                let col = if danger && hov {
                                    rgba(255, 255, 255, bar_a)
                                } else if danger {
                                    rgba(255, 96, 92, 0.95 * bar_a)
                                } else if active {
                                    rgba(100, 182, 255, bar_a)
                                } else {
                                    rgba(232, 238, 248, 0.92 * bar_a)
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
                                if bar_vis > 0.5 {
                                    ov.hit_boxes.push(HitBox { rect: brc, id });
                                }
                                kx += icon_btn_w + gap;
                            }

                            if let Some((tip_cx, tip_txt)) = hovered_tip {
                                let tw = (tip_txt.chars().count() as f32 * 11.2 + 18.0) * s;
                                let th = 24.0 * s;
                                let tl = (tip_cx - tw * 0.5).clamp(12.0 * s, (cw - tw - 12.0 * s).max(12.0 * s));
                                let flip_up = bar_rc.bottom + th + 12.0 * s > ch;
                                let tt = if flip_up { bar_rc.top - th - 6.0 * s } else { bar_rc.bottom + 6.0 * s };
                                let trc = d2d_rect(tl, tt, tl + tw, tt + th);
                                draw_glass_surface(&rt, &brush, trc, 7.0 * s, bar_a, true, s);
                                draw_text(&rt, &brush, &fonts.sub, tip_txt, trc, rgba(242, 246, 255, 0.96 * bar_a), DWRITE_TEXT_ALIGNMENT_CENTER);
                            }
                        }
                    }
                    BarMode::SideRail => {
                        let rail_w = 44.0 * s;
                        let pad_y = 7.0 * s;
                        let cell_w = 32.0 * s;
                        let cell_h = 26.0 * s;
                        let gap = 3.0 * s;
                        let drag_h = 15.0 * s;
                        let div_h = 8.0 * s;
                        // Control Hub + Exit stay permanently anchored; all other 31 items are customizable!
                        let core_cnt = 2usize;
                        let max_rail_h = (ch - 24.0 * s).max(180.0 * s);
                        let fixed_h = pad_y * 2.0 + drag_h + gap + div_h + core_cnt as f32 * cell_h + (core_cnt as f32 - 1.0) * gap;
                        let max_custom_slots = (((max_rail_h - fixed_h) / (cell_h + gap)).floor().max(0.0)) as usize;
                        let shown_custom = visible_items.len().min(max_custom_slots);
                        let rail_h = fixed_h + shown_custom as f32 * (cell_h + gap);

                        let target_x = match side_edge_now {
                            SideEdge::Left => 8.0 * s,
                            SideEdge::Right => (cw - rail_w - 8.0 * s).max(8.0 * s),
                        };
                        let target_y = (ov.cfg.rail_y_ratio * ch - rail_h * 0.5)
                            .clamp(12.0 * s, (ch - rail_h - 12.0 * s).max(12.0 * s));

                        if let Some((lx, ly)) = ov.drag_live_pos {
                            if ov.drag_kind == DragKind::SideRail {
                                ov.bar_x_spring.snap(lx.clamp(6.0 * s, (cw - rail_w - 6.0 * s).max(6.0 * s)));
                                ov.bar_y_spring.snap(ly.clamp(10.0 * s, (ch - rail_h - 10.0 * s).max(10.0 * s)));
                                ov.bar_pos_init = true;
                            }
                        } else if !ov.bar_pos_init {
                            ov.bar_x_spring.snap(target_x);
                            ov.bar_y_spring.snap(target_y);
                            ov.bar_pos_init = true;
                        } else {
                            ov.bar_x_spring.set_target(target_x);
                            ov.bar_y_spring.set_target(target_y);
                        }

                        let sign = if side_edge_now == SideEdge::Left { -1.0 } else { 1.0 };
                        let slide_x = sign * ((1.0 - ov.bar_vis.value) * (rail_w + 16.0 * s) + close_p * 14.0 * s);
                        let rail_base_l = ov.bar_x_spring.value;
                        let rail_l = rail_base_l + slide_x;
                        let rail_t = ov.bar_y_spring.value.clamp(10.0 * s, (ch - rail_h - 10.0 * s).max(10.0 * s));
                        ov.bar_open_rect = d2d_rect(rail_base_l, rail_t, rail_base_l + rail_w, rail_t + rail_h);

                        // Auto-hide vertical edge breathing tab (with dwell progress feedback)
                        let hw = 5.5 * s;
                        let hh = 68.0 * s;
                        let hx = if side_edge_now == SideEdge::Left { 3.0 * s } else { cw - hw - 3.0 * s };
                        let hy = (rail_t + rail_h * 0.5 - hh * 0.5).clamp(16.0 * s, (ch - hh - 16.0 * s).max(16.0 * s));
                        let hrc = d2d_rect(hx, hy, hx + hw, hy + hh);
                        ov.edge_tab_rect = hrc;
                        let handle_vis = (1.0 - bar_vis).clamp(0.0, 1.0) * life_a;
                        if handle_vis > 0.02 {
                            let hov = bar_hovered == UiHitId::EdgeRevealTab || dwell_prog > 0.01;
                            fill_rrect(
                                &rt,
                                &brush,
                                hrc,
                                hw * 0.5,
                                if hov { rgba(36, 42, 56, 0.88 * handle_vis) } else { rgba(22, 26, 36, 0.72 * handle_vis) },
                            );
                            if dwell_prog > 0.01 {
                                let fill_h = (hh * dwell_prog).max(hw);
                                let cy_h = hy + hh * 0.5;
                                fill_rrect(
                                    &rt,
                                    &brush,
                                    d2d_rect(hx, cy_h - fill_h * 0.5, hx + hw, cy_h + fill_h * 0.5),
                                    hw * 0.5,
                                    rgba(10, 132, 255, 0.94 * handle_vis),
                                );
                            }
                            stroke_rrect(
                                &rt,
                                &brush,
                                hrc,
                                hw * 0.5,
                                if hov { rgba(110, 190, 255, 0.52 * handle_vis) } else { rgba(255, 255, 255, 0.22 * handle_vis) },
                                0.8 * s,
                            );
                            if !ov.bar_should_show() {
                                let hit_rc = if side_edge_now == SideEdge::Left {
                                    d2d_rect(0.0, hy - 6.0 * s, 14.0 * s, hy + hh + 6.0 * s)
                                } else {
                                    d2d_rect(cw - 14.0 * s, hy - 6.0 * s, cw, hy + hh + 6.0 * s)
                                };
                                ov.hit_boxes.push(HitBox { rect: hit_rc, id: UiHitId::EdgeRevealTab });
                            }
                        }

                        if bar_a > 0.01 {
                            let rail_rc = d2d_rect(rail_l, rail_t, rail_l + rail_w, rail_t + rail_h);
                            if bar_vis > 0.45 {
                                ov.bar_rect = rail_rc;
                            }
                            draw_glass_surface(&rt, &brush, rail_rc, 14.0 * s, bar_a, false, s);

                            let ix = rail_rc.left + (rail_w - cell_w) * 0.5;
                            let mut cy = rail_rc.top + pad_y;

                            // Top drag grip
                            let drag_rc = d2d_rect(ix, cy, ix + cell_w, cy + drag_h);
                            let drag_hov = bar_hovered == UiHitId::BarDragHandle || ov.drag_kind == DragKind::SideRail;
                            draw_vector_icon(
                                &factory,
                                &rt,
                                &brush,
                                st_ref,
                                IconKind::DragDots,
                                (drag_rc.left + drag_rc.right) * 0.5,
                                (drag_rc.top + drag_rc.bottom) * 0.5,
                                12.0 * s,
                                if drag_hov { rgba(236, 242, 255, 0.92 * bar_a) } else { rgba(170, 178, 196, 0.52 * bar_a) },
                            );
                            if bar_vis > 0.5 {
                                ov.hit_boxes.push(HitBox { rect: drag_rc, id: UiHitId::BarDragHandle });
                            }
                            cy += drag_h + gap;

                            let mut side_tip: Option<(f32, &str)> = None;
                            for &item in visible_items.iter().take(shown_custom) {
                                let brc = d2d_rect(ix, cy, ix + cell_w, cy + cell_h);
                                match item {
                                    ToolbarItemId::Displays => {
                                        let id = UiHitId::NextScreen;
                                        let hov = bar_hovered == id;
                                        fill_rrect(&rt, &brush, brc, 8.0 * s, if hov { rgba(10, 132, 255, 0.34 * bar_a) } else { rgba(10, 132, 255, 0.22 * bar_a) });
                                        let lbl = if disp_cnt > 1 { format!("{}/{}", ui.active_display + 1, disp_cnt) } else { "屏1".into() };
                                        draw_text(&rt, &brush, &fonts.tile, &lbl, brc, rgba(164, 210, 255, bar_a), DWRITE_TEXT_ALIGNMENT_CENTER);
                                        if hov && active_popup_now == ActivePopup::None { side_tip = Some(((brc.top + brc.bottom) * 0.5, "切换屏幕")); }
                                        if bar_vis > 0.5 { ov.hit_boxes.push(HitBox { rect: brc, id }); }
                                    }
                                    ToolbarItemId::VddExtend => {
                                        let id = UiHitId::VddCreateExtend;
                                        let hov = vdd_available && bar_hovered == id;
                                        let item_a = if vdd_available { bar_a } else { bar_a * 0.42 };
                                        fill_rrect(&rt, &brush, brc, 8.0 * s, if hov { rgba(10, 132, 255, 0.30 * item_a) } else { rgba(255, 255, 255, 0.06 * item_a) });
                                        if vdd_available {
                                            if let Some((pid, el)) = pending_shimmer { if pid == id { draw_action_shimmer(&rt, &brush, brc, 8.0 * s, el, bar_a); } }
                                        }
                                        draw_text(&rt, &brush, &fonts.tile, "+虚", brc, if vdd_available { rgba(154, 206, 255, 0.96 * bar_a) } else { rgba(156, 165, 182, 0.55 * bar_a) }, DWRITE_TEXT_ALIGNMENT_CENTER);
                                        if vdd_available && hov && active_popup_now == ActivePopup::None { side_tip = Some(((brc.top + brc.bottom) * 0.5, "扩展虚拟屏")); }
                                        if vdd_available && bar_vis > 0.5 { ov.hit_boxes.push(HitBox { rect: brc, id }); }
                                    }
                                    ToolbarItemId::VddSolo => {
                                        let id = if vdd_active && ui.vdd_solo_active { UiHitId::VddDestroyAll } else { UiHitId::VddCreateSolo };
                                        let hov = vdd_available && bar_hovered == id;
                                        let active = vdd_available && ui.vdd_solo_active;
                                        let item_a = if vdd_available { bar_a } else { bar_a * 0.42 };
                                        fill_rrect(&rt, &brush, brc, 8.0 * s, if active { rgba(10, 132, 255, 0.88 * bar_a) } else if hov { rgba(255, 255, 255, 0.12 * bar_a) } else { rgba(255, 255, 255, 0.05 * item_a) });
                                        if vdd_available {
                                            if let Some((pid, el)) = pending_shimmer { if pid == id { draw_action_shimmer(&rt, &brush, brc, 8.0 * s, el, bar_a); } }
                                        }
                                        draw_text(&rt, &brush, &fonts.tile, if active { "关虚" } else { "熄屏" }, brc, if active { rgba(255, 255, 255, bar_a) } else if vdd_available { rgba(226, 232, 244, 0.90 * bar_a) } else { rgba(156, 165, 182, 0.55 * bar_a) }, DWRITE_TEXT_ALIGNMENT_CENTER);
                                        if vdd_available && hov && active_popup_now == ActivePopup::None { side_tip = Some(((brc.top + brc.bottom) * 0.5, if active { "关闭虚拟屏" } else { "独占熄屏" })); }
                                        if vdd_available && bar_vis > 0.5 { ov.hit_boxes.push(HitBox { rect: brc, id }); }
                                    }
                                    ToolbarItemId::NetStats => {
                                        let id = UiHitId::OpenNetworkMicro;
                                        let active = active_popup_now == ActivePopup::ControlHub(HubTab::Network);
                                        let hov = bar_hovered == id;
                                        fill_rrect(&rt, &brush, brc, 8.0 * s, if active { rgba(10, 132, 255, 0.28 * bar_a) } else if hov { rgba(255, 255, 255, 0.12 * bar_a) } else { rgba(255, 255, 255, 0.05 * bar_a) });
                                        brush.SetColor(&net_dot_col(bar_a));
                                        rt.FillEllipse(&D2D1_ELLIPSE { point: d2d_pt((brc.left + brc.right) * 0.5, brc.top + 6.0 * s), radiusX: 2.5 * s, radiusY: 2.5 * s }, &brush);
                                        draw_text(&rt, &brush, &fonts.tile, &format!("{:.0}ms", ui.rtt_ms), d2d_rect(brc.left, brc.top + 9.0 * s, brc.right, brc.bottom), rgba(235, 240, 250, 0.92 * bar_a), DWRITE_TEXT_ALIGNMENT_CENTER);
                                        ov.network_anchor = brc;
                                        if hov && active_popup_now == ActivePopup::None { side_tip = Some(((brc.top + brc.bottom) * 0.5, "网络状态")); }
                                        if bar_vis > 0.5 { ov.hit_boxes.push(HitBox { rect: brc, id }); }
                                    }
                                    ToolbarItemId::Quality => {
                                        let id = UiHitId::OpenQualityMicro;
                                        let active = active_popup_now == ActivePopup::ControlHub(HubTab::Quality);
                                        let hov = bar_hovered == id;
                                        fill_rrect(&rt, &brush, brc, 8.0 * s, if active { rgba(10, 132, 255, 0.90 * bar_a) } else if hov { rgba(255, 255, 255, 0.12 * bar_a) } else { rgba(255, 255, 255, 0.06 * bar_a) });
                                        draw_text(&rt, &brush, &fonts.tile, q_short, brc, if active { rgba(255, 255, 255, bar_a) } else { rgba(240, 244, 252, 0.95 * bar_a) }, DWRITE_TEXT_ALIGNMENT_CENTER);
                                        ov.quality_anchor = brc;
                                        if hov && active_popup_now == ActivePopup::None { side_tip = Some(((brc.top + brc.bottom) * 0.5, "画质帧率")); }
                                        if bar_vis > 0.5 { ov.hit_boxes.push(HitBox { rect: brc, id }); }
                                    }
                                    other => {
                                        let (id, ic, active, tip) = direct_item_meta(
                                            other,
                                            &ui,
                                            is_fs,
                                            annotate_active_now,
                                            mouse_locked_now,
                                            vsync_now,
                                            scale_fill_now,
                                            pinned_now,
                                        );
                                        let hov = bar_hovered == id;
                                        if hov && active_popup_now == ActivePopup::None { side_tip = Some(((brc.top + brc.bottom) * 0.5, tip)); }
                                        let bg = if active { rgba(10, 132, 255, if hov { 0.36 } else { 0.24 } * bar_a) } else if hov { rgba(255, 255, 255, 0.12 * bar_a) } else { rgba(0, 0, 0, 0.0) };
                                        if bg.a > 0.005 { fill_rrect(&rt, &brush, brc, 8.0 * s, bg); }
                                        if let Some((pid, el)) = pending_shimmer { if pid == id { draw_action_shimmer(&rt, &brush, brc, 8.0 * s, el, bar_a); } }
                                        let col = if active { rgba(100, 182, 255, bar_a) } else { rgba(232, 238, 248, 0.92 * bar_a) };
                                        draw_vector_icon(&factory, &rt, &brush, st_ref, ic, (brc.left + brc.right) * 0.5, (brc.top + brc.bottom) * 0.5, 13.5 * s, col);
                                        if bar_vis > 0.5 { ov.hit_boxes.push(HitBox { rect: brc, id }); }
                                    }
                                }
                                cy += cell_h + gap;
                            }

                            // Horizontal divider + Permanently Anchored Controls (Control Hub + Exit)
                            brush.SetColor(&rgba(255, 255, 255, 0.11 * bar_a));
                            rt.DrawLine(d2d_pt(rail_rc.left + 9.0 * s, cy + 2.0 * s), d2d_pt(rail_rc.right - 9.0 * s, cy + 2.0 * s), &brush, 0.9 * s, None);
                            cy += div_h;

                            let hub_open = matches!(active_popup_now, ActivePopup::ControlHub(_));
                            let core_btns = [
                                (UiHitId::ToggleControlHub, IconKind::Sliders, hub_open, false, "控制面板"),
                                (UiHitId::ExitSession, IconKind::Power, false, true, "退出远控"),
                            ];
                            for (id, ic, active, danger, tip) in core_btns {
                                let brc = d2d_rect(ix, cy, ix + cell_w, cy + cell_h);
                                let hov = bar_hovered == id;
                                if hov && active_popup_now == ActivePopup::None { side_tip = Some(((brc.top + brc.bottom) * 0.5, tip)); }
                                let bg = if danger && hov { rgba(225, 52, 52, 0.90 * bar_a) } else if active { rgba(10, 132, 255, if hov { 0.36 } else { 0.24 } * bar_a) } else if hov { rgba(255, 255, 255, 0.12 * bar_a) } else { rgba(0, 0, 0, 0.0) };
                                if bg.a > 0.005 { fill_rrect(&rt, &brush, brc, 8.0 * s, bg); }
                                let col = if danger && hov { rgba(255, 255, 255, bar_a) } else if danger { rgba(255, 96, 92, 0.95 * bar_a) } else if active { rgba(100, 182, 255, bar_a) } else { rgba(232, 238, 248, 0.92 * bar_a) };
                                draw_vector_icon(&factory, &rt, &brush, st_ref, ic, (brc.left + brc.right) * 0.5, (brc.top + brc.bottom) * 0.5, 14.0 * s, col);
                                if bar_vis > 0.5 { ov.hit_boxes.push(HitBox { rect: brc, id }); }
                                cy += cell_h + gap;
                            }

                            if let Some((tip_cy, tip_txt)) = side_tip {
                                let tw = (tip_txt.chars().count() as f32 * 11.2 + 18.0) * s;
                                let th = 24.0 * s;
                                let tl = if side_edge_now == SideEdge::Left { rail_rc.right + 8.0 * s } else { rail_rc.left - tw - 8.0 * s };
                                let tt = (tip_cy - th * 0.5).clamp(10.0 * s, (ch - th - 10.0 * s).max(10.0 * s));
                                let trc = d2d_rect(tl, tt, tl + tw, tt + th);
                                draw_glass_surface(&rt, &brush, trc, 7.0 * s, bar_a, true, s);
                                draw_text(&rt, &brush, &fonts.sub, tip_txt, trc, rgba(242, 246, 255, 0.96 * bar_a), DWRITE_TEXT_ALIGNMENT_CENTER);
                            }
                        }
                    }
                    BarMode::FloatingBall => {
                        let r = 21.0 * s;
                        let tuck = ov.ball_tuck_spring.value.clamp(0.0, 1.0);
                        let target_cx = match side_edge_now {
                            SideEdge::Left => 10.0 * s + r - tuck * (r * 0.88),
                            SideEdge::Right => cw - 10.0 * s - r + tuck * (r * 0.88),
                        };
                        let target_cy = (ov.cfg.ball_y_ratio * ch)
                            .clamp(r + 14.0 * s, (ch - r - 14.0 * s).max(r + 14.0 * s));

                        if let Some((lx, ly)) = ov.drag_live_pos {
                            if ov.drag_kind == DragKind::Ball {
                                ov.ball_x_spring.snap(lx.clamp(r + 4.0 * s, (cw - r - 4.0 * s).max(r + 4.0 * s)));
                                ov.ball_y_spring.snap(ly.clamp(r + 8.0 * s, (ch - r - 8.0 * s).max(r + 8.0 * s)));
                                ov.ball_pos_init = true;
                            }
                        } else if !ov.ball_pos_init {
                            ov.ball_x_spring.snap(target_cx);
                            ov.ball_y_spring.snap(target_cy);
                            ov.ball_pos_init = true;
                        } else {
                            ov.ball_x_spring.set_target(target_cx);
                            ov.ball_y_spring.set_target(target_cy);
                        }

                        let bx = ov.ball_x_spring.value;
                        let by = ov.ball_y_spring.value.clamp(r + 8.0 * s, (ch - r - 8.0 * s).max(r + 8.0 * s));
                        let ball_a = (1.0 - tuck * 0.42) * life_a * bar_vis;
                        if ball_a > 0.02 {
                            let brc = d2d_rect(bx - r, by - r, bx + r, by + r);
                            ov.ball_rect = brc;
                            let hov = bar_hovered == UiHitId::BallToggle;
                            let active = active_popup_now != ActivePopup::None;

                            // Clean circular frosted liquid-glass orb (zero dark shadow backdrop!)
                            brush.SetColor(&rgba(17, 20, 28, (if active || hov { 0.93 } else { 0.86 }) * ball_a));
                            rt.FillEllipse(&D2D1_ELLIPSE { point: d2d_pt(bx, by), radiusX: r, radiusY: r }, &brush);
                            // Subtle top specular arc
                            draw_arc_path(
                                &factory,
                                &rt,
                                &brush,
                                st_ref,
                                bx,
                                by,
                                r - 1.2 * s,
                                -0.78 * PI,
                                0.56 * PI,
                                1.0 * s,
                                rgba(255, 255, 255, 0.24 * ball_a),
                            );
                            // Outer glass rim / active Qlink blue accent ring
                            brush.SetColor(&if active {
                                rgba(10, 132, 255, 0.88 * ball_a)
                            } else if hov {
                                rgba(100, 182, 255, 0.60 * ball_a)
                            } else {
                                rgba(255, 255, 255, 0.16 * ball_a)
                            });
                            rt.DrawEllipse(
                                &D2D1_ELLIPSE { point: d2d_pt(bx, by), radiusX: r, radiusY: r },
                                &brush,
                                if active { 1.5 * s } else { 1.0 * s },
                                None,
                            );
                            // Center icon
                            draw_vector_icon(
                                &factory,
                                &rt,
                                &brush,
                                st_ref,
                                if active { IconKind::Close } else { IconKind::Sliders },
                                bx,
                                by,
                                14.5 * s,
                                if active { rgba(110, 190, 255, ball_a) } else { rgba(240, 245, 255, 0.95 * ball_a) },
                            );
                            // Live network status dot on inner-top quadrant
                            let dot_x = if side_edge_now == SideEdge::Left { bx + r * 0.52 } else { bx - r * 0.52 };
                            let dot_y = by - r * 0.52;
                            brush.SetColor(&net_dot_col(ball_a));
                            rt.FillEllipse(
                                &D2D1_ELLIPSE { point: d2d_pt(dot_x, dot_y), radiusX: 3.2 * s, radiusY: 3.2 * s },
                                &brush,
                            );
                            let hit_pad = 6.0 * s;
                            ov.hit_boxes.push(HitBox {
                                rect: d2d_rect(brc.left - hit_pad, brc.top - hit_pad, brc.right + hit_pad, brc.bottom + hit_pad),
                                id: UiHitId::BallToggle,
                            });
                        }
                    }
                }

                // ==================== 2a. Detached Top-Left Desktop Network HUD ====================
                // Shown smoothly in the top-left corner when `桌面显示网络状态` (`ui.show_net_hud`) is ON,
                // while automatically hiding the duplicate telemetry chip inside the floating toolbar!
                if hud_a > 0.015 {
                    let route_short = if ui.is_relay_only { "中转" } else { "直连" };
                    let hud_txt = format!("{} · {} · {} · {}", route_short, rtt_txt, displayed_fps_txt, rate_txt);
                    let hud_w = if ui.is_relay_only { 196.0 * s } else { 190.0 * s };
                    let hud_h = 30.0 * s;
                    let hud_x = if mode_now != BarMode::TopBar && side_edge_now == SideEdge::Left {
                        62.0 * s
                    } else {
                        12.0 * s
                    };
                    let base_hud_y = if mode_now == BarMode::TopBar
                        && bar_vis > 0.25
                        && ov.bar_open_rect.left < hud_x + hud_w + 10.0 * s
                        && ov.bar_open_rect.top < 52.0 * s
                    {
                        topbar_bottom + 8.0 * s
                    } else {
                        10.0 * s
                    };
                    let hud_y = base_hud_y - (1.0 - ov.hud_vis.value) * (hud_h + 14.0 * s) - close_p * 10.0 * s;
                    let hrc = d2d_rect(hud_x, hud_y, hud_x + hud_w, hud_y + hud_h);
                    let net_active = active_popup_now == ActivePopup::ControlHub(HubTab::Network);
                    let hov = bar_hovered == UiHitId::OpenNetworkMicro;
                    draw_glass_surface(&rt, &brush, hrc, 10.0 * s, hud_a, hov || net_active, s);
                    if net_active {
                        stroke_rrect(&rt, &brush, hrc, 10.0 * s, rgba(10, 132, 255, 0.72 * hud_a), 1.0 * s);
                    }
                    brush.SetColor(&net_dot_col(hud_a));
                    rt.FillEllipse(
                        &D2D1_ELLIPSE {
                            point: d2d_pt(hrc.left + 12.0 * s, hrc.top + hud_h * 0.5),
                            radiusX: 3.3 * s,
                            radiusY: 3.3 * s,
                        },
                        &brush,
                    );
                    draw_text(
                        &rt,
                        &brush,
                        &fonts.mono,
                        &hud_txt,
                        d2d_rect(hrc.left + 21.0 * s, hrc.top, hrc.right - 8.0 * s, hrc.bottom),
                        if ui.is_relay_only { rgba(255, 214, 10, hud_a) } else { rgba(238, 243, 252, 0.94 * hud_a) },
                        DWRITE_TEXT_ALIGNMENT_LEADING,
                    );
                    ov.network_anchor = hrc;
                    if hud_vis > 0.45 && life_a > 0.2 {
                        ov.hit_boxes.push(HitBox { rect: hrc, id: UiHitId::OpenNetworkMicro });
                    }
                }

                // ==================== 2b. Watch-Only / Screen Annotation Quick Pill ====================
                if (ui.view_only || annotate_active_now) && active_popup_now == ActivePopup::None && life_a > 0.05 {
                    let pill_h = 30.0 * s;
                    let pill_y = if mode_now == BarMode::TopBar && ov.cfg.topbar_align == TopBarAlign::Right {
                        topbar_bottom + 8.0 * s
                    } else {
                        12.0 * s
                    };
                    let mut right_edge = if mode_now != BarMode::TopBar && side_edge_now == SideEdge::Right {
                        cw - 64.0 * s
                    } else {
                        cw - 14.0 * s
                    };
                    if annotate_active_now {
                        let clr_w = 74.0 * s;
                        let clr_rc = d2d_rect(right_edge - clr_w, pill_y, right_edge, pill_y + pill_h);
                        draw_glass_surface(&rt, &brush, clr_rc, pill_h * 0.5, life_a, ov.hovered == UiHitId::ClearAnnotations, s);
                        if ov.hovered == UiHitId::ClearAnnotations {
                            fill_rrect(&rt, &brush, clr_rc, pill_h * 0.5, rgba(235, 68, 64, 0.72 * life_a));
                        }
                        draw_text(&rt, &brush, &fonts.body, "清除批注", clr_rc, rgba(255, 255, 255, 0.95 * life_a), DWRITE_TEXT_ALIGNMENT_CENTER);
                        ov.hit_boxes.push(HitBox { rect: clr_rc, id: UiHitId::ClearAnnotations });
                        right_edge = clr_rc.left - 8.0 * s;
                    }
                    let ann_w = if annotate_active_now { 104.0 * s } else { 88.0 * s };
                    let ann_rc = d2d_rect(right_edge - ann_w, pill_y, right_edge, pill_y + pill_h);
                    if annotate_active_now {
                        fill_rrect(&rt, &brush, ann_rc, pill_h * 0.5, rgba(10, 132, 255, 0.90 * life_a));
                        stroke_rrect(&rt, &brush, ann_rc, pill_h * 0.5, rgba(120, 190, 255, 0.72 * life_a), 1.0 * s);
                    } else {
                        draw_glass_surface(&rt, &brush, ann_rc, pill_h * 0.5, life_a, ov.hovered == UiHitId::ToggleAnnotate, s);
                    }
                    draw_text(&rt, &brush, &fonts.body_bold, if annotate_active_now { "批注中 · 关闭" } else { "屏幕批注" }, ann_rc, rgba(255, 255, 255, 0.96 * life_a), DWRITE_TEXT_ALIGNMENT_CENTER);
                    ov.hit_boxes.push(HitBox { rect: ann_rc, id: UiHitId::ToggleAnnotate });
                }

                // ==================== 2b. Genuine Control-Request / Status Nudge Banner ====================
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
                    let a = alpha * life_a;
                    let is_control_req = nudge_txt.contains("想控制");
                    let disc_w = if is_control_req { 68.0 * s } else { 0.0 };
                    let close_w = 22.0 * s;
                    let text_w = (nudge_txt.chars().count() as f32 * 11.5 + 28.0) * s;
                    let nw = (text_w + disc_w + close_w + 18.0 * s)
                        .clamp(196.0 * s, (cw - 60.0 * s).max(196.0 * s));
                    let nh = 34.0 * s;
                    let nx = (cw - nw) * 0.5;
                    let ny = topbar_bottom.max(12.0 * s) + 8.0 * s;
                    let nrc = d2d_rect(nx, ny, nx + nw, ny + nh);
                    draw_glass_surface(&rt, &brush, nrc, nh * 0.5, a, true, s);
                    let border_col = if is_control_req { rgba(255, 179, 64, 0.58 * a) } else { rgba(96, 165, 250, 0.45 * a) };
                    stroke_rrect(&rt, &brush, nrc, nh * 0.5, border_col, 1.0 * s);
                    brush.SetColor(&if is_control_req { rgba(255, 159, 10, a) } else { rgba(56, 189, 248, a) });
                    rt.FillEllipse(&D2D1_ELLIPSE { point: d2d_pt(nrc.left + 14.0 * s, nrc.top + nh * 0.5), radiusX: 3.5 * s, radiusY: 3.5 * s }, &brush);
                    let close_rc = d2d_rect(nrc.right - close_w - 6.0 * s, nrc.top + 5.0 * s, nrc.right - 6.0 * s, nrc.bottom - 5.0 * s);
                    let text_r = if is_control_req {
                        let disc_rc = d2d_rect(close_rc.left - disc_w - 6.0 * s, nrc.top + 4.0 * s, close_rc.left - 6.0 * s, nrc.bottom - 4.0 * s);
                        let disc_bg = if ov.hovered == UiHitId::NudgeDisconnect { rgba(255, 69, 58, 0.98 * a) } else { rgba(239, 68, 68, 0.88 * a) };
                        fill_rrect(&rt, &brush, disc_rc, (nh - 8.0 * s) * 0.5, disc_bg);
                        draw_text(&rt, &brush, &fonts.sub, "断开远控", disc_rc, rgba(255, 255, 255, 0.98 * a), DWRITE_TEXT_ALIGNMENT_CENTER);
                        ov.hit_boxes.push(HitBox { rect: disc_rc, id: UiHitId::NudgeDisconnect });
                        disc_rc.left - 8.0 * s
                    } else {
                        close_rc.left - 6.0 * s
                    };
                    draw_text(&rt, &brush, &fonts.body_bold, &nudge_txt, d2d_rect(nrc.left + 24.0 * s, nrc.top, text_r, nrc.bottom), rgba(248, 250, 255, 0.96 * a), DWRITE_TEXT_ALIGNMENT_LEADING);
                    let close_color = if ov.hovered == UiHitId::NudgeDismiss { rgba(255, 255, 255, 0.95 * a) } else { rgba(255, 255, 255, 0.65 * a) };
                    draw_text(&rt, &brush, &fonts.sub, "×", close_rc, close_color, DWRITE_TEXT_ALIGNMENT_CENTER);
                    ov.hit_boxes.push(HitBox { rect: close_rc, id: UiHitId::NudgeDismiss });
                }

                // ==================== 3. Single-Layer Mutually Exclusive Popups ====================
                paint_active_popup(
                    &factory,
                    &rt,
                    &brush,
                    st_ref,
                    fonts,
                    state,
                    &mut ov,
                    &ui,
                    &wp_thumbs,
                    &visible_items,
                    cw,
                    ch,
                    s,
                    is_fs,
                    nv12_shader,
                    dxgi_zc,
                    live_w,
                    live_h,
                    pop_raw,
                    pop_a,
                    topbar_bottom,
                    pending_shimmer,
                );

                // ==================== 4. Smooth Liquid Closing Exit Veil ====================
                if close_p > 0.005 {
                    fill_rrect(
                        &rt,
                        &brush,
                        d2d_rect(0.0, 0.0, cw, ch),
                        0.0,
                        rgba(8, 10, 14, close_p * 0.44),
                    );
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
                } else if let (Some(ref pres), Some(ref dc)) = (&renderer.presenter, &renderer.d2d_dc) {
                    pres.cancel_offscreen_ui_paint(dc);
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
    unsafe fn is_point_in_video_rect(hwnd: HWND, state: &SharedState, x: f32, y: f32) -> bool {
        let mut rc = RECT::default();
        if GetClientRect(hwnd, &mut rc).is_err() {
            return false;
        }
        let cw = (rc.right - rc.left).max(1) as f32;
        let ch = (rc.bottom - rc.top).max(1) as f32;
        let (fw, fh) = state
            .frame
            .lock()
            .map(|fb| (fb.width, fb.height))
            .unwrap_or((0, 0));
        if fw == 0 || fh == 0 {
            return false;
        }
        let fill = state.interact.lock().map(|ov| ov.scale_fill).unwrap_or(false);
        let vr = compute_video_rect(cw, ch, fw, fh, fill);
        pt_in_d2d(vr, x, y)
    }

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
        let (cursor_host_w, cursor_host_h) = state
            .ui_state
            .lock()
            .ok()
            .filter(|u| u.host_phys_w > 0 && u.host_phys_h > 0)
            .map(|u| (u.host_phys_w, u.host_phys_h))
            .unwrap_or((fw, fh));
        let resolved = state.hw_cursor.lock().ok().and_then(|mut hc| {
            hc.resolve_hcursor(vr.right - vr.left, vr.bottom - vr.top, cursor_host_w, cursor_host_h)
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
                        // Top center caption drag strip ONLY while disconnected (never hijack remote browser tabs / close buttons!)
                        if !state.has_frame.load(Ordering::Relaxed) {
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
                            if !is_point_in_video_rect(hwnd, state, mx, my) {
                                // Letterbox/black-bar margin outside remote desktop: show crisp local arrow.
                                state.hw_cursor_active.store(false, Ordering::Release);
                                if let Ok(arrow) = LoadCursorW(None, IDC_ARROW) {
                                    SetCursor(arrow);
                                    return LRESULT(1);
                                }
                            }
                            // Phase 1.2 + R7: Prefer 0ms native Win32 hardware cursor when gated!
                            if apply_native_hw_cursor(hwnd, state, mx, my) {
                                return LRESULT(1);
                            }
                            // Fallback: hide local cursor and render unified Direct2D Virtual Cursor
                            SetCursor(None);
                            return LRESULT(1);
                        } else if hovered == UiHitId::BarDragHandle {
                            if let Ok(sz) = LoadCursorW(None, IDC_SIZEALL) {
                                SetCursor(sz);
                                return LRESULT(1);
                            }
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
                        let (animating, should_close_now, flush_cursor_tail) = state
                            .interact
                            .lock()
                            .map(|mut ov| {
                                let ready_close = ov.closing_started.is_some()
                                    && !ov.close_posted
                                    && ov.closing_progress() >= 1.0;
                                if ready_close {
                                    ov.close_posted = true;
                                }
                                let tail = ov.cursor_paint_pending
                                    && ov.last_cursor_paint.elapsed() >= Duration::from_millis(16);
                                if tail {
                                    ov.cursor_paint_pending = false;
                                    ov.last_cursor_paint = Instant::now();
                                }
                                (ov.is_animating(view_only), ready_close, tail)
                            })
                            .unwrap_or((false, false, false));
                        if should_close_now {
                            let _ = PostMessageW(hwnd, WM_CLOSE, WPARAM(0), LPARAM(0));
                            return LRESULT(0);
                        }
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
                            || flush_cursor_tail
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
                    let in_video = in_client && !over_ui && is_point_in_video_rect(hwnd, state, mx, my);
                    let now_hw = if in_video {
                        apply_native_hw_cursor(hwnd, state, mx, my)
                    } else {
                        false
                    };
                    if was_hw && !now_hw && in_video {
                        SetCursor(None);
                    }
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
            WM_CAPTURECHANGED => {
                if let Some(state) = get_state(hwnd) {
                    let mut release_btns = Vec::new();
                    if let Ok(mut ov) = state.interact.lock() {
                        if ov.remote_capture_active {
                            ov.remote_capture_active = false;
                            if ov.left_down {
                                ov.left_down = false;
                                release_btns.push(1u32);
                            }
                            if ov.right_down {
                                ov.right_down = false;
                                release_btns.push(2u32);
                            }
                            if ov.middle_down {
                                ov.middle_down = false;
                                release_btns.push(3u32);
                            }
                        }
                    }
                    for btn in release_btns {
                        let _ = state.input_tx.try_send(InputEvent {
                            event: Some(InputKind::MouseButton(MouseButton {
                                button: btn,
                                pressed: false,
                                input_seq: 0,
                            })),
                        });
                    }
                }
                return LRESULT(0);
            }
            WM_KILLFOCUS => {
                if let Some(state) = get_state(hwnd) {
                    let was_cap = state
                        .interact
                        .lock()
                        .map(|mut ov| {
                            let c = ov.remote_capture_active;
                            ov.remote_capture_active = false;
                            ov.left_down = false;
                            ov.right_down = false;
                            ov.middle_down = false;
                            c
                        })
                        .unwrap_or(false);
                    if was_cap {
                        let _ = ReleaseCapture();
                    }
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

                        let s = dpi_scale_for(hwnd);
                        let now = Instant::now();

                        // Mode-aware disciplined auto-reveal when unpinned + FloatingBall idle wake
                        match ov.cfg.mode {
                            BarMode::TopBar if !ov.cfg.pinned => {
                                let bar_visible = ov.bar_should_show() || ov.bar_vis.value > 0.12;
                                let tab = ov.edge_tab_rect;
                                let has_tab = (tab.right - tab.left) > 1.0;
                                // Strict trigger ONLY directly over the visible slim edge pill (zero browser-tab misfires!)
                                let in_trigger = has_tab
                                    && now >= ov.retrigger_lock_until
                                    && x >= tab.left - 8.0 * s
                                    && x <= tab.right + 8.0 * s
                                    && y <= 8.0 * s;
                                // Rock-solid hysteresis using logical open bounds (never drops mid-animation!)
                                let op = ov.bar_open_rect;
                                let in_hysteresis = bar_visible
                                    && (op.right - op.left) > 1.0
                                    && x >= op.left - 16.0 * s
                                    && x <= op.right + 16.0 * s
                                    && y >= (op.top - 16.0 * s).max(0.0)
                                    && y <= op.bottom + 18.0 * s;
                                if in_hysteresis {
                                    ov.dwell_since = None;
                                    ov.hover_until = now + Duration::from_millis(650);
                                } else if !bar_visible && in_trigger {
                                    let since = *ov.dwell_since.get_or_insert(now);
                                    need_repaint = true;
                                    if now.saturating_duration_since(since) >= Duration::from_millis(240) {
                                        ov.dwell_since = None;
                                        ov.hover_until = now + Duration::from_millis(1600);
                                        ov.last_anim_tick = now;
                                    }
                                } else {
                                    if ov.dwell_since.take().is_some() {
                                        need_repaint = true;
                                    }
                                }
                            }
                            BarMode::SideRail if !ov.cfg.pinned => {
                                let bar_visible = ov.bar_should_show() || ov.bar_vis.value > 0.12;
                                let tab = ov.edge_tab_rect;
                                let has_tab = (tab.bottom - tab.top) > 1.0;
                                let on_edge = match ov.cfg.side_edge {
                                    SideEdge::Left => x <= 8.0 * s,
                                    SideEdge::Right => x >= cw - 8.0 * s,
                                };
                                let in_trigger = has_tab
                                    && on_edge
                                    && now >= ov.retrigger_lock_until
                                    && y >= tab.top - 8.0 * s
                                    && y <= tab.bottom + 8.0 * s;
                                let op = ov.bar_open_rect;
                                let in_hysteresis = bar_visible
                                    && (op.right - op.left) > 1.0
                                    && x >= op.left - 18.0 * s
                                    && x <= op.right + 18.0 * s
                                    && y >= op.top - 16.0 * s
                                    && y <= op.bottom + 16.0 * s;
                                if in_hysteresis {
                                    ov.dwell_since = None;
                                    ov.hover_until = now + Duration::from_millis(650);
                                } else if !bar_visible && in_trigger {
                                    let since = *ov.dwell_since.get_or_insert(now);
                                    need_repaint = true;
                                    if now.saturating_duration_since(since) >= Duration::from_millis(240) {
                                        ov.dwell_since = None;
                                        ov.hover_until = now + Duration::from_millis(1600);
                                        ov.last_anim_tick = now;
                                    }
                                } else {
                                    if ov.dwell_since.take().is_some() {
                                        need_repaint = true;
                                    }
                                }
                            }
                            BarMode::FloatingBall => {
                                let bx = (ov.ball_rect.left + ov.ball_rect.right) * 0.5;
                                let by = (ov.ball_rect.top + ov.ball_rect.bottom) * 0.5;
                                let dist_sq = (x - bx) * (x - bx) + (y - by) * (y - by);
                                if dist_sq <= (56.0 * s) * (56.0 * s) {
                                    let was_tucked = ov.ball_tuck_spring.value > 0.05;
                                    ov.last_ball_interact = now;
                                    if was_tucked {
                                        ov.last_anim_tick = now;
                                        need_repaint = true;
                                    }
                                }
                            }
                            _ => {}
                        }

                        match ov.drag_kind {
                            DragKind::TopBar => {
                                let dx = x - ov.drag_press_pt.0;
                                let dy = y - ov.drag_press_pt.1;
                                if dx.abs() > 4.0 || dy.abs() > 4.0 {
                                    ov.drag_moved = true;
                                }
                                let bw = (ov.bar_rect.right - ov.bar_rect.left).max(160.0 * s);
                                let nx = (ov.drag_start_anchor.0 + dx).clamp(10.0 * s, (cw - bw - 10.0 * s).max(10.0 * s));
                                let ny = (ov.drag_start_anchor.1 + dy).clamp(6.0 * s, (ch - 48.0 * s).max(6.0 * s));
                                ov.drag_live_pos = Some((nx, ny));
                                ov.drag_snap_hint = if ny <= 46.0 * s {
                                    if nx <= 38.0 * s {
                                        Some(TopBarAlign::Left)
                                    } else if ((nx + bw * 0.5) - cw * 0.5).abs() <= 38.0 * s {
                                        Some(TopBarAlign::Center)
                                    } else if nx + bw >= cw - 38.0 * s {
                                        Some(TopBarAlign::Right)
                                    } else {
                                        None
                                    }
                                } else {
                                    None
                                };
                                handled_by_ui = true;
                                need_repaint = true;
                            }
                            DragKind::SideRail => {
                                let dx = x - ov.drag_press_pt.0;
                                let dy = y - ov.drag_press_pt.1;
                                if dx.abs() > 4.0 || dy.abs() > 4.0 {
                                    ov.drag_moved = true;
                                }
                                let rw = (ov.bar_rect.right - ov.bar_rect.left).max(44.0 * s);
                                let rh = (ov.bar_rect.bottom - ov.bar_rect.top).max(120.0 * s);
                                let nx = (ov.drag_start_anchor.0 + dx).clamp(6.0 * s, (cw - rw - 6.0 * s).max(6.0 * s));
                                let ny = (ov.drag_start_anchor.1 + dy).clamp(10.0 * s, (ch - rh - 10.0 * s).max(10.0 * s));
                                ov.drag_live_pos = Some((nx, ny));
                                ov.cfg.rail_y_ratio = ((ny + rh * 0.5) / ch).clamp(0.12, 0.88);
                                handled_by_ui = true;
                                need_repaint = true;
                            }
                            DragKind::Ball => {
                                let dx = x - ov.drag_press_pt.0;
                                let dy = y - ov.drag_press_pt.1;
                                if dx.abs() > 4.0 || dy.abs() > 4.0 {
                                    ov.drag_moved = true;
                                }
                                ov.drag_live_pos = Some((x, y));
                                ov.last_ball_interact = now;
                                handled_by_ui = true;
                                need_repaint = true;
                            }
                            DragKind::ScrollArea => {
                                let dy = y - ov.drag_press_pt.1;
                                if dy.abs() > 6.0 || (x - ov.drag_press_pt.0).abs() > 6.0 {
                                    ov.drag_moved = true;
                                }
                                if ov.drag_moved {
                                    ov.scroll_y = (ov.scroll_press_y - dy).clamp(0.0, ov.max_scroll);
                                    need_repaint = true;
                                }
                                handled_by_ui = true;
                            }
                            DragKind::None => {
                                let hit = hit_test_ui(&ov, x, y);
                                if hit != ov.hovered {
                                    ov.hovered = hit;
                                    need_repaint = true;
                                }
                                if hit != UiHitId::None
                                    || (ov.active_popup != ActivePopup::None && pt_in_d2d(ov.popup_rect, x, y))
                                    || pt_in_d2d(ov.bar_rect, x, y)
                                    || pt_in_d2d(ov.ball_rect, x, y)
                                {
                                    handled_by_ui = true;
                                }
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
                        if !is_point_in_video_rect(hwnd, state, x, y) {
                            state.hw_cursor_active.store(false, Ordering::Release);
                            if let Ok(arrow) = LoadCursorW(None, IDC_ARROW) {
                                SetCursor(arrow);
                            }
                        } else if !apply_native_hw_cursor(hwnd, state, x, y) {
                            SetCursor(None);
                            if let Ok(mut ov) = state.interact.lock() {
                                if ov.last_cursor_paint.elapsed() >= Duration::from_millis(16) {
                                    ov.last_cursor_paint = Instant::now();
                                    ov.cursor_paint_pending = false;
                                    need_repaint = true;
                                } else {
                                    ov.cursor_paint_pending = true;
                                }
                            }
                        }
                        if let Some((nx, ny)) = client_to_norm(hwnd, state, lparam) {
                            state.fast_mouse.set(nx, ny);
                        }
                    } else if handled_by_ui {
                        state.hw_cursor_active.store(false, Ordering::Release);
                        let (hov, dragging_bar) = state
                            .interact
                            .lock()
                            .map(|ov| {
                                (
                                    ov.hovered,
                                    matches!(ov.drag_kind, DragKind::TopBar | DragKind::SideRail | DragKind::Ball),
                                )
                            })
                            .unwrap_or((UiHitId::None, false));
                        let cur_id = if dragging_bar || hov == UiHitId::BarDragHandle {
                            IDC_SIZEALL
                        } else if hov != UiHitId::None {
                            IDC_HAND
                        } else {
                            IDC_ARROW
                        };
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
                    let mut click_outside_popup = false;
                    let mut swallowed_by_overlay = false;
                    if let Ok(mut ov) = state.interact.lock() {
                        hit = hit_test_ui(&ov, x, y);
                        // Drag Floating Ball (or tap on release to toggle QuickCapsule)
                        if hit == UiHitId::BallToggle {
                            ov.drag_kind = DragKind::Ball;
                            ov.drag_moved = false;
                            ov.drag_press_pt = (x, y);
                            ov.drag_start_anchor = (ov.ball_x_spring.value, ov.ball_y_spring.value);
                            ov.last_ball_interact = Instant::now();
                            let _ = SetCapture(hwnd);
                            return LRESULT(0);
                        }
                        // Drag TopBar or SideRail via grip handle OR empty padding on the bar itself
                        if hit == UiHitId::BarDragHandle
                            || (hit == UiHitId::None && pt_in_d2d(ov.bar_rect, x, y))
                        {
                            ov.close_popup();
                            ov.drag_kind = match ov.cfg.mode {
                                BarMode::SideRail => DragKind::SideRail,
                                _ => DragKind::TopBar,
                            };
                            ov.drag_moved = false;
                            ov.drag_press_pt = (x, y);
                            ov.drag_start_anchor = (ov.bar_rect.left, ov.bar_rect.top);
                            ov.drag_snap_hint = None;
                            let _ = SetCapture(hwnd);
                            return LRESULT(0);
                        }
                        // Drag-scroll inside scrollable popup viewports (Layout items, Tools, Wallpaper grid)
                        if ov.active_popup != ActivePopup::None
                            && ov.max_scroll > 0.5
                            && pt_in_d2d(ov.scroll_viewport, x, y)
                        {
                            ov.drag_kind = DragKind::ScrollArea;
                            ov.drag_moved = false;
                            ov.drag_press_pt = (x, y);
                            ov.scroll_press_y = ov.scroll_y;
                            let _ = SetCapture(hwnd);
                            return LRESULT(0);
                        }
                        if ov.active_popup != ActivePopup::None
                            && !pt_in_d2d(ov.popup_rect, x, y)
                            && !pt_in_d2d(ov.bar_rect, x, y)
                            && !pt_in_d2d(ov.ball_rect, x, y)
                            && hit == UiHitId::None
                        {
                            ov.close_popup();
                            click_outside_popup = true;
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
                    if click_outside_popup {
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
                        if let Ok(mut ov) = state.interact.lock() {
                            ov.remote_capture_active = true;
                        }
                        let _ = SetCapture(hwnd);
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
                    let mut finished_drag = DragKind::None;
                    let mut was_moved = false;
                    let mut tap_hit = UiHitId::None;
                    let mut was_remote_left_down = false;
                    let mut over_ui = false;
                    let mut cr = RECT::default();
                    let _ = GetClientRect(hwnd, &mut cr);
                    let cw = (cr.right - cr.left).max(1) as f32;
                    let ch = (cr.bottom - cr.top).max(1) as f32;
                    if let Ok(mut ov) = state.interact.lock() {
                        was_remote_left_down = ov.left_down;
                        ov.left_down = false;
                        let x = (lparam.0 & 0xFFFF) as i16 as f32;
                        let y = ((lparam.0 >> 16) & 0xFFFF) as i16 as f32;
                        finished_drag = ov.drag_kind;
                        was_moved = ov.drag_moved;
                        if finished_drag != DragKind::None {
                            ov.drag_kind = DragKind::None;
                            ov.drag_moved = false;
                            let live_pos = ov.drag_live_pos.take();
                            let snap_hint = ov.drag_snap_hint.take();
                            ov.last_anim_tick = Instant::now();
                            match finished_drag {
                                DragKind::TopBar => {
                                    if was_moved {
                                        if let Some(align) = snap_hint {
                                            ov.cfg.topbar_align = align;
                                        } else if let Some((lx, ly)) = live_pos {
                                            let bw = (ov.bar_rect.right - ov.bar_rect.left).max(160.0);
                                            ov.cfg.topbar_align = TopBarAlign::Custom;
                                            ov.cfg.custom_x_ratio = ((lx + bw * 0.5) / cw).clamp(0.02, 0.98);
                                            ov.cfg.custom_y_ratio = (ly / ch).clamp(0.0, 0.94);
                                        }
                                        save_viewer_ui_config(&ov.cfg);
                                    }
                                }
                                DragKind::SideRail => {
                                    if was_moved {
                                        ov.cfg.side_edge = if x < cw * 0.5 { SideEdge::Left } else { SideEdge::Right };
                                        if let Some((_, ly)) = live_pos {
                                            let rh = (ov.bar_rect.bottom - ov.bar_rect.top).max(120.0);
                                            ov.cfg.rail_y_ratio = ((ly + rh * 0.5) / ch).clamp(0.12, 0.88);
                                        }
                                        save_viewer_ui_config(&ov.cfg);
                                    }
                                }
                                DragKind::Ball => {
                                    ov.last_ball_interact = Instant::now();
                                    if was_moved {
                                        ov.cfg.side_edge = if x < cw * 0.5 { SideEdge::Left } else { SideEdge::Right };
                                        ov.cfg.ball_y_ratio = (y / ch).clamp(0.10, 0.90);
                                        save_viewer_ui_config(&ov.cfg);
                                    }
                                }
                                DragKind::ScrollArea => {
                                    if !was_moved {
                                        tap_hit = hit_test_ui(&ov, x, y);
                                    }
                                }
                                DragKind::None => {}
                            }
                        }
                        over_ui = is_over_overlay(&ov, x, y);
                    }
                    if finished_drag != DragKind::None {
                        let _ = ReleaseCapture();
                        if finished_drag == DragKind::Ball && !was_moved {
                            dispatch_ui_click(hwnd, state, UiHitId::BallToggle);
                        } else if finished_drag == DragKind::ScrollArea && !was_moved && tap_hit != UiHitId::None {
                            dispatch_ui_click(hwnd, state, tap_hit);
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
                    let release_cap = state
                        .interact
                        .lock()
                        .map(|mut ov| {
                            if ov.remote_capture_active && !ov.left_down && !ov.right_down && !ov.middle_down {
                                ov.remote_capture_active = false;
                                true
                            } else {
                                false
                            }
                        })
                        .unwrap_or(false);
                    if release_cap {
                        let _ = ReleaseCapture();
                    }
                    let view_only = state.ui_state.lock().map(|u| u.view_only).unwrap_or(false);
                    if (was_remote_left_down || !over_ui) && !view_only && state.has_frame.load(Ordering::Relaxed) {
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
                    let mut opened_ctx_menu = false;
                    if let Ok(mut ov) = state.interact.lock() {
                        if button == 2 {
                            ov.right_down = pressed;
                        } else if button == 3 {
                            ov.middle_down = pressed;
                        }
                        over_ui = is_over_overlay(&ov, x, y);
                        // Right-click on TopBar / SideRail / FloatingBall opens quick layout switcher menu!
                        if button == 2
                            && pressed
                            && state.has_frame.load(Ordering::Relaxed)
                            && (pt_in_d2d(ov.bar_rect, x, y) || pt_in_d2d(ov.ball_rect, x, y))
                        {
                            ov.open_popup(ActivePopup::ContextMenu { x, y });
                            opened_ctx_menu = true;
                        } else if button == 2
                            && pressed
                            && matches!(ov.active_popup, ActivePopup::ContextMenu { .. })
                            && !pt_in_d2d(ov.popup_rect, x, y)
                        {
                            ov.close_popup();
                            opened_ctx_menu = true;
                        }
                    }
                    if opened_ctx_menu {
                        let _ = InvalidateRect(hwnd, None, false);
                        return LRESULT(0);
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
                        if pressed {
                            if let Ok(mut ov) = state.interact.lock() {
                                ov.remote_capture_active = true;
                            }
                            let _ = SetCapture(hwnd);
                        } else {
                            let release_cap = state
                                .interact
                                .lock()
                                .map(|mut ov| {
                                    if ov.remote_capture_active && !ov.left_down && !ov.right_down && !ov.middle_down {
                                        ov.remote_capture_active = false;
                                        true
                                    } else {
                                        false
                                    }
                                })
                                .unwrap_or(false);
                            if release_cap {
                                let _ = ReleaseCapture();
                            }
                        }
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
                            && ov.active_popup != ActivePopup::None
                            && ov.max_scroll > 0.5
                            && pt_in_d2d(ov.popup_rect, ov.mouse_x, ov.mouse_y)
                        {
                            let step = (delta as f32 / 120.0) * 56.0;
                            ov.scroll_y = (ov.scroll_y - step).clamp(0.0, ov.max_scroll);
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

                    if pressed && raw_vk == 0x1B {
                        // Close any open local overlay popup on Esc; otherwise forward Esc cleanly to the remote PC!
                        let closed = state
                            .interact
                            .lock()
                            .map(|mut ov| {
                                if ov.active_popup != ActivePopup::None {
                                    ov.close_popup();
                                    true
                                } else {
                                    false
                                }
                            })
                            .unwrap_or(false);
                        if closed {
                            let _ = InvalidateRect(hwnd, None, false);
                            return LRESULT(0);
                        }
                    }

                    if pressed && raw_vk == 0x7A {
                        // F11 toggles fullscreen cleanly (Esc is preserved for the remote PC!)
                        toggle_fullscreen(hwnd, state);
                        return LRESULT(0);
                    }

                    if pressed {
                        for (ch, act) in &state.fn_chords {
                            if ch.vk == raw_vk && ch.ctrl == ctrl && ch.alt == alt && ch.shift == shift && ch.win == win {
                                match *act {
                                    ViewerShortcutAction::ToggleFullscreen => {
                                        toggle_fullscreen(hwnd, state);
                                    }
                                    ViewerShortcutAction::QuickExit => {
                                        let _ = PostMessageW(hwnd, WM_CLOSE, WPARAM(0), LPARAM(0));
                                    }
                                    ViewerShortcutAction::ToggleNetHud => {
                                        toggle_net_hud_state_and_persist(state);
                                        let _ = state.shortcut_tx.try_send(ViewerShortcutAction::ToggleNetHud);
                                        let _ = InvalidateRect(hwnd, None, false);
                                    }
                                    other => {
                                        let _ = state.shortcut_tx.try_send(other);
                                    }
                                }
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
                    if pressed && raw_vk == 0xE5 {
                        if let Ok(mut ov) = state.interact.lock() {
                            ov.ime_composing = true;
                        }
                    }
                    let in_ime = state
                        .interact
                        .lock()
                        .map(|ov| ov.ime_composing)
                        .unwrap_or(false);
                    // Skip IME composition sentinel VK_PROCESSKEY (0xE5), unassigned 0xFF, and
                    // stray WM_KEYUP events emitted while Windows IME composition is active
                    // so system Chinese/CJK/voice IME sessions are never interrupted.
                    if !view_only
                        && state.has_frame.load(Ordering::Relaxed)
                        && raw_vk != 0xE5
                        && raw_vk != 0xFF
                        && !(in_ime && !pressed)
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
            WM_IME_STARTCOMPOSITION_MSG => {
                if let Some(state) = get_state(hwnd) {
                    if let Ok(mut ov) = state.interact.lock() {
                        ov.ime_composing = true;
                    }
                }
                return DefWindowProcW(hwnd, msg, wparam, lparam);
            }
            WM_IME_ENDCOMPOSITION_MSG => {
                if let Some(state) = get_state(hwnd) {
                    if let Ok(mut ov) = state.interact.lock() {
                        ov.ime_composing = false;
                    }
                }
                return DefWindowProcW(hwnd, msg, wparam, lparam);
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

    #[test]
    fn vdd_availability_gate_only_allows_ready_and_active() {
        assert!(is_vdd_available("ready"));
        assert!(is_vdd_available("active"));
        assert!(!is_vdd_available(""));
        assert!(!is_vdd_available("not_installed"));
        assert!(!is_vdd_available("unavailable"));
        assert!(!is_vdd_available("error"));
    }

    #[cfg(windows)]
    #[test]
    fn quick_capsule_disables_vdd_items_when_driver_unavailable() {
        use crate::ui_config::ToolbarItemId;
        for item in [ToolbarItemId::VddExtend, ToolbarItemId::VddSolo] {
            assert!(!win_impl::quick_capsule_item_disabled(item, "ready"));
            assert!(!win_impl::quick_capsule_item_disabled(item, "active"));
            assert!(win_impl::quick_capsule_item_disabled(item, ""));
            assert!(win_impl::quick_capsule_item_disabled(item, "not_installed"));
            assert!(win_impl::quick_capsule_item_disabled(item, "unavailable"));
            assert!(win_impl::quick_capsule_item_disabled(item, "error"));
        }
        assert!(!win_impl::quick_capsule_item_disabled(ToolbarItemId::Fullscreen, "not_installed"));
        assert!(!win_impl::quick_capsule_item_disabled(ToolbarItemId::Fullscreen, ""));
    }

    #[cfg(windows)]
    #[test]
    fn control_hub_tabs_scroll_when_viewport_is_small_or_high_dpi() {
        // Simulated compact/high-DPI viewport (e.g. 220px body height at 1.0x or 1.5x DPI)
        for s in [1.0f32, 1.5f32, 2.0f32] {
            let small_view_h = 200.0 * s;
            let screen_h = win_impl::control_hub_body_content_height(
                win_impl::HubTab::Screen,
                false,
                false,
                false,
                false,
                s,
            );
            let sec_unlock_h = win_impl::control_hub_body_content_height(
                win_impl::HubTab::Security,
                false,
                true,
                true,
                false,
                s,
            );
            let sec_plain_h = win_impl::control_hub_body_content_height(
                win_impl::HubTab::Security,
                false,
                false,
                false,
                false,
                s,
            );
            assert!(
                screen_h > small_view_h,
                "Screen tab with VDD controls must produce positive max_scroll on compact viewports"
            );
            assert!(
                sec_unlock_h > sec_plain_h && sec_unlock_h > small_view_h,
                "Security tab with Auto-Unlock & Unlock-Now must produce positive max_scroll on compact viewports"
            );
            // At standard full 508px popup height (400px body), standard non-dev tabs fit without scrollbar.
            let std_view_h = 400.0 * s;
            assert!(screen_h <= std_view_h);
            assert!(sec_unlock_h <= std_view_h);
        }
    }
}
