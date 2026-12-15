//! Persistent UI layout configuration, customizable toolbar items, presets,
//! and critically-damped liquid spring interpolation for `qlink-viewer-win`.

use serde::{Deserialize, Serialize};
use std::path::PathBuf;

/// Primary presentation mode of the floating control bar.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BarMode {
    /// Horizontal floating capsule bar at top (left / center / right / custom dragged position).
    TopBar,
    /// Vertical floating tool rail docked to the left or right screen edge.
    SideRail,
    /// Compact edge-docked floating ball that auto-tucks when idle and expands a quick capsule on click.
    FloatingBall,
}

impl Default for BarMode {
    fn default() -> Self {
        Self::TopBar
    }
}

/// Horizontal/free placement preset for `BarMode::TopBar`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TopBarAlign {
    Left,
    Center,
    Right,
    Custom,
}

impl Default for TopBarAlign {
    fn default() -> Self {
        Self::Center
    }
}

/// Docked screen side for `BarMode::SideRail` and `BarMode::FloatingBall`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SideEdge {
    Left,
    Right,
}

impl Default for SideEdge {
    fn default() -> Self {
        Self::Right
    }
}

/// One-click curated presets for toolbar content.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ToolbarPreset {
    Standard,
    Minimal,
    Gaming,
    Office,
}

/// Customizable items that can be toggled on/off and reordered on the floating bar / side rail / ball capsule.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ToolbarItemId {
    Displays,
    VddExtend,
    VddSolo,
    NetStats,
    Quality,
    Mute,
    Files,
    Privacy,
    Fullscreen,
    Clipboard,
    Annotate,
    ClearAnnotate,
    ViewOnly,
    MouseLock,
    Mic,
    HostMute,
    RefreshIdr,
    NetHud,
    ScaleFill,
    Vsync,
    RelayAssist,
    LockOnDisconnect,
    AutoUnlock,
    ShowDesktop,
    ShowAllWindows,
    SwitchWindow,
    TaskManager,
    SendCad,
    LockHost,
    Minimize,
    Pin,
}

impl ToolbarItemId {
    pub const ALL: &'static [ToolbarItemId] = &[
        Self::Displays,
        Self::VddExtend,
        Self::VddSolo,
        Self::NetStats,
        Self::Quality,
        Self::Mute,
        Self::Files,
        Self::Privacy,
        Self::Fullscreen,
        Self::Clipboard,
        Self::Annotate,
        Self::ClearAnnotate,
        Self::ViewOnly,
        Self::MouseLock,
        Self::Mic,
        Self::HostMute,
        Self::RefreshIdr,
        Self::NetHud,
        Self::ScaleFill,
        Self::Vsync,
        Self::RelayAssist,
        Self::LockOnDisconnect,
        Self::AutoUnlock,
        Self::ShowDesktop,
        Self::ShowAllWindows,
        Self::SwitchWindow,
        Self::TaskManager,
        Self::SendCad,
        Self::LockHost,
        Self::Minimize,
        Self::Pin,
    ];

    pub fn label(self) -> &'static str {
        match self {
            Self::Displays => "切换屏幕",
            Self::VddExtend => "扩展虚屏",
            Self::VddSolo => "独占熄屏",
            Self::NetStats => "网络状态",
            Self::Quality => "画质帧率",
            Self::Mute => "声音静音",
            Self::Files => "下载目录",
            Self::Privacy => "隐私防窥",
            Self::Fullscreen => "画面全屏",
            Self::Clipboard => "剪贴板",
            Self::Annotate => "屏幕批注",
            Self::ClearAnnotate => "清除批注",
            Self::ViewOnly => "仅观看",
            Self::MouseLock => "游戏锁鼠",
            Self::Mic => "麦克风",
            Self::HostMute => "被控静音",
            Self::RefreshIdr => "刷新画面",
            Self::NetHud => "左上角浮窗",
            Self::ScaleFill => "拉伸铺满",
            Self::Vsync => "垂直同步",
            Self::RelayAssist => "中转辅助",
            Self::LockOnDisconnect => "断开锁屏",
            Self::AutoUnlock => "自动解锁",
            Self::ShowDesktop => "显示桌面",
            Self::ShowAllWindows => "多任务",
            Self::SwitchWindow => "切换窗口",
            Self::TaskManager => "任务管理",
            Self::SendCad => "CAD",
            Self::LockHost => "锁定电脑",
            Self::Minimize => "最小化",
            Self::Pin => "自动隐藏",
        }
    }

    pub fn short_label(self) -> &'static str {
        match self {
            Self::Displays => "切屏",
            Self::VddExtend => "+虚屏",
            Self::VddSolo => "熄屏",
            Self::NetStats => "网络",
            Self::Quality => "画质",
            Self::Mute => "声音",
            Self::Files => "文件",
            Self::Privacy => "防窥",
            Self::Fullscreen => "全屏",
            Self::Clipboard => "剪贴",
            Self::Annotate => "批注",
            Self::ClearAnnotate => "清批",
            Self::ViewOnly => "仅看",
            Self::MouseLock => "锁鼠",
            Self::Mic => "麦",
            Self::HostMute => "端静",
            Self::RefreshIdr => "刷新",
            Self::NetHud => "浮窗",
            Self::ScaleFill => "铺满",
            Self::Vsync => "同步",
            Self::RelayAssist => "中转",
            Self::LockOnDisconnect => "断锁",
            Self::AutoUnlock => "解锁",
            Self::ShowDesktop => "桌面",
            Self::ShowAllWindows => "多窗",
            Self::SwitchWindow => "切窗",
            Self::TaskManager => "任务",
            Self::SendCad => "CAD",
            Self::LockHost => "锁屏",
            Self::Minimize => "最小",
            Self::Pin => "固定",
        }
    }

    /// Whether this item is hidden when the session is in View-Only mode.
    pub fn controller_only(self) -> bool {
        matches!(
            self,
            Self::Displays
                | Self::VddExtend
                | Self::VddSolo
                | Self::Files
                | Self::Privacy
                | Self::Clipboard
                | Self::MouseLock
                | Self::Mic
                | Self::HostMute
                | Self::LockOnDisconnect
                | Self::AutoUnlock
                | Self::ShowDesktop
                | Self::ShowAllWindows
                | Self::SwitchWindow
                | Self::TaskManager
                | Self::SendCad
                | Self::LockHost
        )
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ToolbarItemEntry {
    pub id: ToolbarItemId,
    pub enabled: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct ViewerUiConfig {
    pub version: u32,
    pub mode: BarMode,
    pub topbar_align: TopBarAlign,
    /// Normalized [0..1] X anchor of topbar center when `topbar_align == Custom`.
    pub custom_x_ratio: f32,
    /// Normalized [0..1] Y anchor of topbar top when `topbar_align == Custom`.
    pub custom_y_ratio: f32,
    /// Docked edge for `SideRail` and `FloatingBall`.
    pub side_edge: SideEdge,
    /// Normalized [0.12..0.88] vertical center ratio of `SideRail`.
    pub rail_y_ratio: f32,
    /// Normalized [0.10..0.90] vertical center ratio of `FloatingBall`.
    pub ball_y_ratio: f32,
    /// Whether `TopBar` / `SideRail` stays pinned (`true`) or auto-hides to an edge breathing tab (`false`).
    pub pinned: bool,
    /// Whether network telemetry is shown as a detached top-left desktop HUD (and hidden inside toolbar).
    pub desktop_net_hud: bool,
    /// Ordered customizable toolbar items with per-item enabled toggle.
    pub items: Vec<ToolbarItemEntry>,
}

impl Default for ViewerUiConfig {
    fn default() -> Self {
        let mut cfg = Self {
            version: 1,
            mode: BarMode::TopBar,
            topbar_align: TopBarAlign::Center,
            custom_x_ratio: 0.5,
            custom_y_ratio: 0.015,
            side_edge: SideEdge::Right,
            rail_y_ratio: 0.48,
            ball_y_ratio: 0.42,
            pinned: true,
            desktop_net_hud: false,
            items: Vec::new(),
        };
        cfg.apply_preset(ToolbarPreset::Standard);
        cfg
    }
}

impl ViewerUiConfig {
    /// Ensures all known `ToolbarItemId`s exist exactly once and numeric ratios are safely clamped.
    pub fn normalize(&mut self) {
        let prev_ver = self.version;
        self.version = 2;
        self.custom_x_ratio = self.custom_x_ratio.clamp(0.02, 0.98);
        self.custom_y_ratio = self.custom_y_ratio.clamp(0.0, 0.94);
        self.rail_y_ratio = self.rail_y_ratio.clamp(0.12, 0.88);
        self.ball_y_ratio = self.ball_y_ratio.clamp(0.10, 0.90);

        let mut seen = std::collections::HashSet::with_capacity(ToolbarItemId::ALL.len());
        self.items.retain(|e| seen.insert(e.id));
        for &id in ToolbarItemId::ALL {
            if !seen.contains(&id) {
                // Upgrade smoothly from v1 configs: keep Pin visible by default
                let default_on = prev_ver < 2 && matches!(id, ToolbarItemId::Pin);
                self.items.push(ToolbarItemEntry { id, enabled: default_on });
            }
        }
    }

    /// Applies one of the curated presets, preserving every item in the master list.
    pub fn apply_preset(&mut self, preset: ToolbarPreset) {
        let enabled_order: &[ToolbarItemId] = match preset {
            ToolbarPreset::Standard => &[
                ToolbarItemId::Displays,
                ToolbarItemId::VddExtend,
                ToolbarItemId::VddSolo,
                ToolbarItemId::NetStats,
                ToolbarItemId::Quality,
                ToolbarItemId::Mute,
                ToolbarItemId::Files,
                ToolbarItemId::Privacy,
                ToolbarItemId::Fullscreen,
                ToolbarItemId::Pin,
            ],
            ToolbarPreset::Minimal => &[
                ToolbarItemId::Displays,
                ToolbarItemId::NetStats,
                ToolbarItemId::Quality,
                ToolbarItemId::Mute,
                ToolbarItemId::Fullscreen,
                ToolbarItemId::Pin,
            ],
            ToolbarPreset::Gaming => &[
                ToolbarItemId::NetStats,
                ToolbarItemId::Quality,
                ToolbarItemId::MouseLock,
                ToolbarItemId::Mute,
                ToolbarItemId::RefreshIdr,
                ToolbarItemId::Fullscreen,
                ToolbarItemId::Pin,
            ],
            ToolbarPreset::Office => &[
                ToolbarItemId::Displays,
                ToolbarItemId::NetStats,
                ToolbarItemId::Quality,
                ToolbarItemId::Mute,
                ToolbarItemId::Files,
                ToolbarItemId::Clipboard,
                ToolbarItemId::Privacy,
                ToolbarItemId::Annotate,
                ToolbarItemId::ShowDesktop,
                ToolbarItemId::Fullscreen,
                ToolbarItemId::Pin,
            ],
        };

        let mut next = Vec::with_capacity(ToolbarItemId::ALL.len());
        for &id in enabled_order {
            next.push(ToolbarItemEntry { id, enabled: true });
        }
        for &id in ToolbarItemId::ALL {
            if !enabled_order.contains(&id) {
                next.push(ToolbarItemEntry { id, enabled: false });
            }
        }
        self.items = next;
    }

    pub fn active_preset(&self) -> Option<ToolbarPreset> {
        for preset in [
            ToolbarPreset::Standard,
            ToolbarPreset::Minimal,
            ToolbarPreset::Gaming,
            ToolbarPreset::Office,
        ] {
            let mut probe = Self::default();
            probe.apply_preset(preset);
            let cur_enabled: Vec<ToolbarItemId> = self.enabled_items().collect();
            let probe_enabled: Vec<ToolbarItemId> = probe.enabled_items().collect();
            if cur_enabled == probe_enabled {
                return Some(preset);
            }
        }
        None
    }

    pub fn enabled_items(&self) -> impl Iterator<Item = ToolbarItemId> + '_ {
        self.items.iter().filter(|e| e.enabled).map(|e| e.id)
    }

    pub fn toggle_item(&mut self, id: ToolbarItemId) {
        if let Some(entry) = self.items.iter_mut().find(|e| e.id == id) {
            entry.enabled = !entry.enabled;
        }
    }

    pub fn move_item(&mut self, id: ToolbarItemId, delta: isize) -> bool {
        let Some(idx) = self.items.iter().position(|e| e.id == id) else {
            return false;
        };
        let target = idx as isize + delta;
        if target < 0 || target >= self.items.len() as isize {
            return false;
        }
        self.items.swap(idx, target as usize);
        true
    }
}

pub fn viewer_ui_config_path() -> Option<PathBuf> {
    directories::ProjectDirs::from("io", "qlink", "Qlink")
        .map(|d| d.data_local_dir().join("viewer_ui.json"))
}

pub fn load_viewer_ui_config() -> ViewerUiConfig {
    let Some(path) = viewer_ui_config_path() else {
        return ViewerUiConfig::default();
    };
    let Ok(raw) = std::fs::read_to_string(&path) else {
        return ViewerUiConfig::default();
    };
    match serde_json::from_str::<ViewerUiConfig>(&raw) {
        Ok(mut cfg) => {
            cfg.normalize();
            cfg
        }
        Err(_) => ViewerUiConfig::default(),
    }
}

pub fn save_viewer_ui_config(cfg: &ViewerUiConfig) {
    let Some(path) = viewer_ui_config_path() else {
        return;
    };
    if let Some(parent) = path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    let Ok(json) = serde_json::to_string_pretty(cfg) else {
        return;
    };
    let tmp = path.with_extension("json.tmp");
    if std::fs::write(&tmp, &json).is_ok() {
        if std::fs::rename(&tmp, &path).is_err() {
            let _ = std::fs::write(&path, &json);
            let _ = std::fs::remove_file(&tmp);
        }
    }
}

/// Critically-damped / subtly-underdamped spring scalar for restrained liquid-glass motion.
/// Sub-stepped semi-implicit Euler guarantees unconditional numerical stability across 30Hz–240Hz.
#[derive(Debug, Clone, Copy)]
pub struct SpringVal {
    pub value: f32,
    pub velocity: f32,
    pub target: f32,
}

impl SpringVal {
    pub const fn new(initial: f32) -> Self {
        Self {
            value: initial,
            velocity: 0.0,
            target: initial,
        }
    }

    pub fn snap(&mut self, v: f32) {
        self.value = v;
        self.target = v;
        self.velocity = 0.0;
    }

    pub fn set_target(&mut self, t: f32) {
        self.target = t;
    }

    /// Advances the spring by `dt` seconds. Returns `true` if still in motion.
    pub fn step(&mut self, dt: f32, stiffness: f32, damping: f32) -> bool {
        let mut rem = dt.clamp(0.0, 0.06);
        const MAX_SUBSTEP: f32 = 0.008;
        while rem > 1e-6 {
            let h = rem.min(MAX_SUBSTEP);
            let disp = self.value - self.target;
            let accel = -stiffness * disp - damping * self.velocity;
            self.velocity += accel * h;
            self.value += self.velocity * h;
            rem -= h;
        }
        let settled = (self.value - self.target).abs() < 0.0015 && self.velocity.abs() < 0.008;
        if settled {
            let moved = (self.value - self.target).abs() > 1e-6;
            self.value = self.target;
            self.velocity = 0.0;
            moved
        } else {
            true
        }
    }

    pub fn is_moving(&self) -> bool {
        (self.value - self.target).abs() >= 0.0015 || self.velocity.abs() >= 0.008
    }
}

/// Weighted liquid-glass spring presets: natural ease-in acceleration from rest,
/// subtle physical mass/inertia, and velvety damped deceleration without jelly bounce.
pub const SPRING_BAR: (f32, f32) = (145.0, 22.8);
pub const SPRING_UI: (f32, f32) = (195.0, 26.5);
pub const SPRING_SNAP: (f32, f32) = (160.0, 23.0);
pub const SPRING_SLIDE: (f32, f32) = (240.0, 29.0);
pub const SPRING_CRISP: (f32, f32) = (220.0, 29.0);

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn config_normalize_deduplicates_and_backfills_all_items() {
        let mut cfg = ViewerUiConfig {
            custom_x_ratio: 5.0,
            rail_y_ratio: -1.0,
            items: vec![
                ToolbarItemEntry { id: ToolbarItemId::Mute, enabled: true },
                ToolbarItemEntry { id: ToolbarItemId::Mute, enabled: false },
            ],
            ..ViewerUiConfig::default()
        };
        cfg.normalize();
        assert_eq!(cfg.items.len(), ToolbarItemId::ALL.len());
        assert_eq!(cfg.items[0].id, ToolbarItemId::Mute);
        assert!(cfg.items[0].enabled);
        assert!((cfg.custom_x_ratio - 0.98).abs() < 1e-6);
        assert!((cfg.rail_y_ratio - 0.12).abs() < 1e-6);
    }

    #[test]
    fn preset_and_reorder_preserve_item_integrity() {
        let mut cfg = ViewerUiConfig::default();
        assert_eq!(cfg.active_preset(), Some(ToolbarPreset::Standard));
        cfg.apply_preset(ToolbarPreset::Gaming);
        assert_eq!(cfg.active_preset(), Some(ToolbarPreset::Gaming));
        assert_eq!(cfg.items.len(), ToolbarItemId::ALL.len());

        let first = cfg.items[0].id;
        assert!(!cfg.move_item(first, -1));
        assert!(cfg.move_item(first, 1));
        assert_eq!(cfg.items[1].id, first);
    }

    #[test]
    fn spring_converges_cleanly_without_overshoot_explosion() {
        for &(k, c) in &[SPRING_BAR, SPRING_UI, SPRING_SNAP, SPRING_SLIDE, SPRING_CRISP] {
            let mut sp = SpringVal::new(0.0);
            sp.set_target(1.0);
            let mut peak = 0.0f32;
            for _ in 0..120 {
                sp.step(1.0 / 60.0, k, c);
                peak = peak.max(sp.value);
            }
            assert!((sp.value - 1.0).abs() < 0.005, "spring ({k},{c}) should settle at target, got {}", sp.value);
            assert!(peak < 1.05, "restrained weighted spring must not wildly overshoot, peak={peak}");
        }
    }
}
