//! Shared protocol types, validation guards, and C-ABI IOCTL definitions for `QlinkSuperDisplay`.
//!
//! Every `#[repr(C)]` struct and IOCTL code in this module matches
//! `drivers/qlink-super-display/include/qlink_vdd_ioctl.h` byte-for-byte.

use anyhow::{bail, Result};
use serde::{Deserialize, Serialize};

/// Hard safety cap: maximum concurrent Qlink-managed virtual displays per host.
pub const MAX_VIRTUAL_DISPLAYS: usize = 4;

/// Allowed virtual display resolution and refresh-rate bounds.
pub const MIN_WIDTH: u32 = 640;
pub const MAX_WIDTH: u32 = 7680;
pub const MIN_HEIGHT: u32 = 480;
pub const MAX_HEIGHT: u32 = 4320;
pub const MIN_REFRESH_HZ: u32 = 30;
pub const MAX_REFRESH_HZ: u32 = 240;

/// Symbolic link exposed by the Qlink UMDF 2.0 IddCx driver (`QlinkSuperDisplay.dll`).
pub const QLINK_VDD_DOS_DEVICE_PATH: &str = r"\\.\QlinkSuperDisplay";

/// Device Interface GUID for `QlinkSuperDisplay`: `{7A94E3B1-5C42-4D88-9F1A-2B6E8C3D4A01}`.
pub const QLINK_VDD_INTERFACE_GUID_DATA1: u32 = 0x7A94_E3B1;
pub const QLINK_VDD_INTERFACE_GUID_DATA2: u16 = 0x5C42;
pub const QLINK_VDD_INTERFACE_GUID_DATA3: u16 = 0x4D88;
pub const QLINK_VDD_INTERFACE_GUID_DATA4: [u8; 8] = [0x9F, 0x1A, 0x2B, 0x6E, 0x8C, 0x3D, 0x4A, 0x01];

/// Windows CTL_CODE helper: `((DeviceType) << 16) | ((Access) << 14) | ((Function) << 2) | (Method)`.
pub const fn ctl_code(device_type: u32, function: u32, method: u32, access: u32) -> u32 {
    (device_type << 16) | (access << 14) | (function << 2) | method
}

const FILE_DEVICE_QLINK_VDD: u32 = 0x8000;
const METHOD_BUFFERED: u32 = 0;
const FILE_READ_ACCESS: u32 = 1;
const FILE_WRITE_ACCESS: u32 = 2;
const FILE_ANY_ACCESS: u32 = 0;

pub const IOCTL_QLINK_VDD_QUERY_INFO: u32 =
    ctl_code(FILE_DEVICE_QLINK_VDD, 0x800, METHOD_BUFFERED, FILE_ANY_ACCESS);
pub const IOCTL_QLINK_VDD_ADD_MONITOR: u32 = ctl_code(
    FILE_DEVICE_QLINK_VDD,
    0x801,
    METHOD_BUFFERED,
    FILE_READ_ACCESS | FILE_WRITE_ACCESS,
);
pub const IOCTL_QLINK_VDD_REMOVE_MONITOR: u32 = ctl_code(
    FILE_DEVICE_QLINK_VDD,
    0x802,
    METHOD_BUFFERED,
    FILE_READ_ACCESS | FILE_WRITE_ACCESS,
);
pub const IOCTL_QLINK_VDD_UPDATE_MODE: u32 = ctl_code(
    FILE_DEVICE_QLINK_VDD,
    0x803,
    METHOD_BUFFERED,
    FILE_READ_ACCESS | FILE_WRITE_ACCESS,
);
pub const IOCTL_QLINK_VDD_HEARTBEAT: u32 =
    ctl_code(FILE_DEVICE_QLINK_VDD, 0x804, METHOD_BUFFERED, FILE_ANY_ACCESS);
pub const IOCTL_QLINK_VDD_GET_DIRTY_RECTS: u32 =
    ctl_code(FILE_DEVICE_QLINK_VDD, 0x805, METHOD_BUFFERED, FILE_ANY_ACCESS);

pub const QLINK_VDD_DIRTY_FLAG_HAS_RECTS: u32 = 1 << 0;
pub const QLINK_VDD_DIRTY_FLAG_STATIC_FRAME: u32 = 1 << 1;
pub const QLINK_VDD_DIRTY_FLAG_POINTER_ONLY: u32 = 1 << 2;
pub const QLINK_VDD_DIRTY_FLAG_HDR10_ACTIVE: u32 = 1 << 3;

pub const QLINK_VDD_ABI_VERSION: u32 = 1;
pub const QLINK_VDD_SLOT_ALL: u32 = 0xFFFF_FFFF;

#[repr(C)]
#[derive(Debug, Clone, Copy, Default)]
pub struct QlinkVddDriverInfo {
    pub abi_version: u32,
    pub max_monitors: u32,
    pub active_monitors: u32,
    pub supports_hdr10: u32,
    pub supports_render_luid: u32,
    pub driver_build: u32,
}

#[repr(C)]
#[derive(Debug, Clone, Copy, Default)]
pub struct QlinkVddAddMonitorIn {
    pub abi_version: u32,
    pub width: u32,
    pub height: u32,
    pub refresh_hz: u32,
    pub hdr10: u32,
    pub render_luid_low: u32,
    pub render_luid_high: i32,
    pub flags: u32,
}

#[repr(C)]
#[derive(Debug, Clone, Copy, Default)]
pub struct QlinkVddAddMonitorOut {
    pub slot_id: u32,
    pub edid_serial: u32,
    pub bound_luid_low: u32,
    pub bound_luid_high: i32,
}

#[repr(C)]
#[derive(Debug, Clone, Copy, Default)]
pub struct QlinkVddRemoveMonitorIn {
    pub abi_version: u32,
    pub slot_id: u32,
}

#[repr(C)]
#[derive(Debug, Clone, Copy, Default)]
pub struct QlinkVddUpdateModeIn {
    pub abi_version: u32,
    pub slot_id: u32,
    pub width: u32,
    pub height: u32,
    pub refresh_hz: u32,
    pub hdr10: u32,
}

#[repr(C)]
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct QlinkVddDirtyRectsIn {
    pub abi_version: u32,
    pub slot_id: u32,
}

#[repr(C, packed(4))]
#[derive(Clone, Copy, Default, PartialEq, Eq)]
pub struct QlinkVddDirtyRectsOut {
    pub abi_version: u32,
    pub slot_id: u32,
    pub frame_seq: u64,
    pub dirty_count: u32,
    pub flags: u32,
    pub bbox_left: i32,
    pub bbox_top: i32,
    pub bbox_right: i32,
    pub bbox_bottom: i32,
    pub dirty_area_px: u32,
    pub frame_width: u32,
    pub frame_height: u32,
}

impl std::fmt::Debug for QlinkVddDirtyRectsOut {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let abi_version = self.abi_version;
        let slot_id = self.slot_id;
        let frame_seq = self.frame_seq;
        let dirty_count = self.dirty_count;
        let flags = self.flags;
        let bbox_left = self.bbox_left;
        let bbox_top = self.bbox_top;
        let bbox_right = self.bbox_right;
        let bbox_bottom = self.bbox_bottom;
        let dirty_area_px = self.dirty_area_px;
        let frame_width = self.frame_width;
        let frame_height = self.frame_height;
        f.debug_struct("QlinkVddDirtyRectsOut")
            .field("abi_version", &abi_version)
            .field("slot_id", &slot_id)
            .field("frame_seq", &frame_seq)
            .field("dirty_count", &dirty_count)
            .field("flags", &flags)
            .field("bbox_left", &bbox_left)
            .field("bbox_top", &bbox_top)
            .field("bbox_right", &bbox_right)
            .field("bbox_bottom", &bbox_bottom)
            .field("dirty_area_px", &dirty_area_px)
            .field("frame_width", &frame_width)
            .field("frame_height", &frame_height)
            .finish()
    }
}

/// Safe, boundary-clipped snapshot of the latest VDD frame DirtyRects telemetry.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct VddDirtyRectsSnapshot {
    pub slot_id: u32,
    pub frame_seq: u64,
    pub dirty_count: u32,
    pub flags: u32,
    pub bbox_left: i32,
    pub bbox_top: i32,
    pub bbox_right: i32,
    pub bbox_bottom: i32,
    pub dirty_area_px: u32,
    pub frame_width: u32,
    pub frame_height: u32,
}

impl VddDirtyRectsSnapshot {
    /// Converts a raw C-ABI `QlinkVddDirtyRectsOut` into a bounds-clamped snapshot.
    pub fn from_raw(raw: QlinkVddDirtyRectsOut) -> Self {
        let max_w = raw.frame_width.min(i32::MAX as u32) as i32;
        let max_h = raw.frame_height.min(i32::MAX as u32) as i32;
        let mut left = raw.bbox_left.clamp(0, max_w);
        let mut top = raw.bbox_top.clamp(0, max_h);
        let mut right = raw.bbox_right.clamp(0, max_w);
        let mut bottom = raw.bbox_bottom.clamp(0, max_h);

        if right <= left || bottom <= top {
            left = 0;
            top = 0;
            right = 0;
            bottom = 0;
        }

        let total_px = (raw.frame_width as u64)
            .saturating_mul(raw.frame_height as u64)
            .min(u32::MAX as u64) as u32;
        let dirty_area_px = if right > left && bottom > top {
            raw.dirty_area_px.min(total_px)
        } else {
            0
        };
        let dirty_count = if dirty_area_px > 0 { raw.dirty_count } else { 0 };

        Self {
            slot_id: raw.slot_id,
            frame_seq: raw.frame_seq,
            dirty_count,
            flags: raw.flags,
            bbox_left: left,
            bbox_top: top,
            bbox_right: right,
            bbox_bottom: bottom,
            dirty_area_px,
            frame_width: raw.frame_width,
            frame_height: raw.frame_height,
        }
    }

    pub fn has_rects(&self) -> bool {
        (self.flags & QLINK_VDD_DIRTY_FLAG_HAS_RECTS) != 0
            && self.dirty_area_px > 0
            && self.bbox_right > self.bbox_left
            && self.bbox_bottom > self.bbox_top
    }

    pub fn is_static_frame(&self) -> bool {
        (self.flags & QLINK_VDD_DIRTY_FLAG_STATIC_FRAME) != 0
    }

    pub fn is_pointer_only(&self) -> bool {
        (self.flags & QLINK_VDD_DIRTY_FLAG_POINTER_ONLY) != 0
    }

    pub fn is_hdr10_active(&self) -> bool {
        (self.flags & QLINK_VDD_DIRTY_FLAG_HDR10_ACTIVE) != 0
    }

    /// Returns `true` when the driver reports an unchanged desktop (`STATIC_FRAME`)
    /// or hardware-cursor-only movement (`POINTER_ONLY`).
    pub fn is_static_or_pointer_only(&self) -> bool {
        (self.flags & (QLINK_VDD_DIRTY_FLAG_STATIC_FRAME | QLINK_VDD_DIRTY_FLAG_POINTER_ONLY)) != 0
    }

    /// Returns the fraction of screen pixels dirtied in `[0.0, 1.0]`.
    pub fn damage_ratio(&self) -> f32 {
        if self.is_static_or_pointer_only() {
            return 0.0;
        }
        let total = (self.frame_width as u64).saturating_mul(self.frame_height as u64);
        if total == 0 {
            return 0.0;
        }
        ((self.dirty_area_px as f64) / (total as f64)).clamp(0.0, 1.0) as f32
    }
}

/// Virtual display topology mode requested by Controller or Host policy.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum VirtualDisplayMode {
    /// Extend desktop alongside physical monitors.
    #[default]
    Extend,
    /// Solo virtual monitor (Hardware Privacy Mode): logically disconnect physical outputs
    /// after the virtual monitor is verified active, with 4-layer crash-safe rollback.
    Solo,
}

/// Control-channel payload for `HostActionKind::CreateVirtualDisplay`.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct CreateVirtualDisplayReq {
    #[serde(default = "default_width")]
    pub width: u32,
    #[serde(default = "default_height")]
    pub height: u32,
    #[serde(default = "default_refresh")]
    pub refresh_hz: u32,
    #[serde(default = "default_scale")]
    pub scale_pct: u32,
    #[serde(default)]
    pub mode: VirtualDisplayMode,
    #[serde(default)]
    pub hdr: bool,
    #[serde(default = "default_true")]
    pub auto_destroy_on_exit: bool,
}

fn default_width() -> u32 {
    1920
}
fn default_height() -> u32 {
    1080
}
fn default_refresh() -> u32 {
    60
}
fn default_scale() -> u32 {
    100
}
fn default_true() -> bool {
    true
}

impl Default for CreateVirtualDisplayReq {
    fn default() -> Self {
        Self {
            width: 1920,
            height: 1080,
            refresh_hz: 60,
            scale_pct: 100,
            mode: VirtualDisplayMode::Extend,
            hdr: false,
            auto_destroy_on_exit: true,
        }
    }
}

impl CreateVirtualDisplayReq {
    /// Parses JSON or shorthand strings like `"2556x1179@120:solo"` or `"extend"` / `"solo"`.
    pub fn parse_arg(arg: &str) -> Result<Self> {
        let trimmed = arg.trim();
        if trimmed.is_empty() {
            return Ok(Self::default());
        }
        if trimmed.starts_with('{') {
            let mut req: Self = serde_json::from_str(trimmed)?;
            req.validate_and_normalize()?;
            return Ok(req);
        }
        let mut req = Self::default();
        let lower = trimmed.to_ascii_lowercase();
        if lower == "solo" || lower == "privacy" {
            req.mode = VirtualDisplayMode::Solo;
            return Ok(req);
        }
        if lower == "extend" {
            req.mode = VirtualDisplayMode::Extend;
            return Ok(req);
        }
        // Shorthand: `WIDTHxHEIGHT[@HZ][:solo|:extend]`
        let (wh_hz, mode_part) = match lower.split_once(':') {
            Some((a, b)) => (a, Some(b)),
            None => (lower.as_str(), None),
        };
        if let Some(m) = mode_part {
            req.mode = match m.trim() {
                "solo" | "privacy" => VirtualDisplayMode::Solo,
                "extend" => VirtualDisplayMode::Extend,
                other => bail!("unknown virtual display mode '{other}'"),
            };
        }
        let (wh_part, hz_part) = match wh_hz.split_once('@') {
            Some((a, b)) => (a, Some(b)),
            None => (wh_hz, None),
        };
        if let Some((w_s, h_s)) = wh_part.split_once('x') {
            req.width = w_s.trim().parse()?;
            req.height = h_s.trim().parse()?;
        }
        if let Some(hz_s) = hz_part {
            req.refresh_hz = hz_s.trim().parse()?;
        }
        req.validate_and_normalize()?;
        Ok(req)
    }

    pub fn validate_and_normalize(&mut self) -> Result<()> {
        // `refresh_hz == 0` is a valid sentinel meaning "inherit Host physical primary monitor's high refresh rate".
        let check_hz = if self.refresh_hz == 0 { 60 } else { self.refresh_hz };
        validate_mode_bounds(self.width, self.height, check_hz)?;
        // Enforce even dimensions for NV12 / HEVC / H.264 hardware encoder compatibility.
        self.width &= !1;
        self.height &= !1;
        self.scale_pct = clamp_dpi_scale(self.scale_pct);
        Ok(())
    }

    /// Resolves `refresh_hz == 0` by inheriting the Host physical primary monitor's refresh rate
    /// (clamped to `60..=240 Hz` and bounded by safe VRAM pixel throughput).
    pub fn resolve_refresh_hz(&mut self, host_physical_hz: u32) {
        if self.refresh_hz == 0 {
            let mut target = host_physical_hz.clamp(60, MAX_REFRESH_HZ);
            while target > 60 && validate_mode_bounds(self.width, self.height, target).is_err() {
                target = match target {
                    h if h > 165 => 165,
                    h if h > 144 => 144,
                    h if h > 120 => 120,
                    h if h > 90 => 90,
                    _ => 60,
                };
            }
            self.refresh_hz = target;
        }
    }
}

/// Control-channel payload for `HostActionKind::ConfigureVirtualDisplay`.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ConfigureVirtualDisplayReq {
    #[serde(default)]
    pub monitor_uid: Option<String>,
    #[serde(default)]
    pub width: Option<u32>,
    #[serde(default)]
    pub height: Option<u32>,
    #[serde(default)]
    pub refresh_hz: Option<u32>,
    #[serde(default)]
    pub scale_pct: Option<u32>,
    #[serde(default)]
    pub mode: Option<VirtualDisplayMode>,
    #[serde(default)]
    pub hdr: Option<bool>,
}

impl ConfigureVirtualDisplayReq {
    pub fn parse_arg(arg: &str) -> Result<Self> {
        let trimmed = arg.trim();
        if trimmed.is_empty() {
            bail!("empty ConfigureVirtualDisplay payload");
        }
        if trimmed.eq_ignore_ascii_case("solo") {
            return Ok(Self {
                monitor_uid: None,
                width: None,
                height: None,
                refresh_hz: None,
                scale_pct: None,
                mode: Some(VirtualDisplayMode::Solo),
                hdr: None,
            });
        }
        if trimmed.eq_ignore_ascii_case("extend") {
            return Ok(Self {
                monitor_uid: None,
                width: None,
                height: None,
                refresh_hz: None,
                scale_pct: None,
                mode: Some(VirtualDisplayMode::Extend),
                hdr: None,
            });
        }
        let mut req: Self = serde_json::from_str(trimmed)?;
        if let (Some(w), Some(h)) = (req.width, req.height) {
            validate_mode_bounds(w, h, req.refresh_hz.unwrap_or(60))?;
            req.width = Some(w & !1);
            req.height = Some(h & !1);
        } else if let Some(hz) = req.refresh_hz {
            if !(MIN_REFRESH_HZ..=MAX_REFRESH_HZ).contains(&hz) {
                bail!("refresh rate {hz}Hz out of bounds ({MIN_REFRESH_HZ}..={MAX_REFRESH_HZ})");
            }
        }
        if let Some(s) = req.scale_pct {
            req.scale_pct = Some(clamp_dpi_scale(s));
        }
        Ok(req)
    }
}

pub fn validate_mode_bounds(width: u32, height: u32, refresh_hz: u32) -> Result<()> {
    if !(MIN_WIDTH..=MAX_WIDTH).contains(&width) || !(MIN_HEIGHT..=MAX_HEIGHT).contains(&height) {
        bail!(
            "virtual display resolution {width}x{height} out of safe bounds ({MIN_WIDTH}x{MIN_HEIGHT}..={MAX_WIDTH}x{MAX_HEIGHT})"
        );
    }
    if !(MIN_REFRESH_HZ..=MAX_REFRESH_HZ).contains(&refresh_hz) {
        bail!(
            "virtual display refresh {refresh_hz}Hz out of safe bounds ({MIN_REFRESH_HZ}..={MAX_REFRESH_HZ})"
        );
    }
    // Cap pixel clock / bandwidth equivalent (8K@60 or 4K@240) to prevent DWM VRAM exhaustion.
    let pixels_per_sec = (width as u64)
        .saturating_mul(height as u64)
        .saturating_mul(refresh_hz as u64);
    const MAX_PIXELS_PER_SEC: u64 = 7680 * 4320 * 60 + 1;
    if pixels_per_sec > MAX_PIXELS_PER_SEC {
        bail!(
            "virtual display pixel throughput {width}x{height}@{refresh_hz}Hz exceeds safe VRAM ceiling"
        );
    }
    Ok(())
}

/// Snaps requested DPI scale percentage to the closest Windows standard scaling step.
pub fn clamp_dpi_scale(pct: u32) -> u32 {
    const STEPS: [u32; 9] = [100, 125, 150, 175, 200, 225, 250, 300, 350];
    *STEPS
        .iter()
        .min_by_key(|&&s| s.abs_diff(pct))
        .unwrap_or(&100)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum VddStatusKind {
    NotInstalled,
    Ready,
    Active,
    Error,
}

impl VddStatusKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::NotInstalled => "not_installed",
            Self::Ready => "ready",
            Self::Active => "active",
            Self::Error => "error",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum VddBackendKind {
    QlinkIdd,
    ParsecVdd,
    MttVdd,
    None,
}

impl VddBackendKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::QlinkIdd => "qlink-idd",
            Self::ParsecVdd => "parsec-vdd",
            Self::MttVdd => "mtt-vdd",
            Self::None => "none",
        }
    }
}

/// Authoritative status snapshot published in `HostStatus` and Desktop IPC.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct VddStatusSnapshot {
    pub status: VddStatusKind,
    pub backend: VddBackendKind,
    pub active_count: u32,
    pub solo_mode_active: bool,
    pub render_gpu_name: String,
    pub render_gpu_luid: String,
    pub active_monitor_uids: Vec<String>,
    pub last_error: Option<String>,
}

impl Default for VddStatusSnapshot {
    fn default() -> Self {
        Self {
            status: VddStatusKind::NotInstalled,
            backend: VddBackendKind::None,
            active_count: 0,
            solo_mode_active: false,
            render_gpu_name: String::new(),
            render_gpu_luid: String::new(),
            active_monitor_uids: Vec::new(),
            last_error: None,
        }
    }
}
