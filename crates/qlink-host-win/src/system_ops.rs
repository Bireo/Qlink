//! Modular Windows Host System Operations:
//! - Multi-display enumeration (physical displays + automatic Virtual/Super Display detection)
//! - Safe dynamic resolution switching with strict bounds checking
//! - Monitor power-off (SC_MONITORPOWER), Task Manager, Reboot, Shutdown
//! - Safe quick-launch application execution with shell-injection guard

use anyhow::{anyhow, bail, Result};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::sync::{Mutex, OnceLock};

/// Process-lifetime memory of each display's original `(width, height, refresh_hz)` captured
/// BEFORE Qlink ever changes its mode. Because we use dynamic `CDS_TYPE(0)` (never overwriting
/// Windows Registry via `CDS_UPDATEREGISTRY`), restoring ALWAYS returns cleanly to native mode!
static ORIGINAL_DISPLAY_MODES: OnceLock<Mutex<HashMap<String, (u32, u32, u32)>>> = OnceLock::new();

fn original_modes_map() -> &'static Mutex<HashMap<String, (u32, u32, u32)>> {
    ORIGINAL_DISPLAY_MODES.get_or_init(|| Mutex::new(HashMap::new()))
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct DisplayDescriptor {
    pub index: u32,
    pub device_name: String,
    pub friendly_name: String,
    pub width: u32,
    pub height: u32,
    #[serde(default)]
    pub left: i32,
    #[serde(default)]
    pub top: i32,
    pub refresh_hz: u32,
    pub scale_pct: u32,
    pub is_primary: bool,
    pub is_virtual: bool,
    #[serde(default)]
    pub monitor_uid: String,
    #[serde(default)]
    pub is_qlink_vdd: bool,
    #[serde(default)]
    pub can_destroy: bool,
    #[serde(default)]
    pub adapter_name: String,
    #[serde(default)]
    pub native_width: u32,
    #[serde(default)]
    pub native_height: u32,
    #[serde(default)]
    pub supported_modes: Vec<String>,
}

/// Returns true if the adapter/monitor string matches common Windows virtual display drivers
/// (IddSampleDriver, Parsec VDD, MikeTheTech Virtual Display, UU/Qlink Super Display, etc.).
pub fn detect_virtual_display(adapter_name: &str) -> bool {
    let lower = adapter_name.to_ascii_lowercase();
    lower.contains("virtual")
        || lower.contains("idd")
        || lower.contains("parsec")
        || lower.contains("super")
        || lower.contains("dummy")
        || lower.contains("qlink")
        || lower.contains("indirect display")
}

/// Parses `"display_idx,width,height"` or `"widthxheight"` safely with strict bounds checks.
pub fn parse_resolution_arg(arg: &str) -> Result<(u32, u32, u32)> {
    let trimmed = arg.trim();
    if let Some((idx_s, rest)) = trimmed.split_once(':') {
        let idx: u32 = idx_s.trim().parse().map_err(|_| anyhow!("invalid display index"))?;
        let (w, h) = parse_wh(rest)?;
        return Ok((idx, w, h));
    }
    let parts: Vec<&str> = trimmed.split(',').map(str::trim).collect();
    if parts.len() == 3 {
        let idx: u32 = parts[0].parse().map_err(|_| anyhow!("invalid display index"))?;
        let w: u32 = parts[1].parse().map_err(|_| anyhow!("invalid width"))?;
        let h: u32 = parts[2].parse().map_err(|_| anyhow!("invalid height"))?;
        validate_wh(w, h)?;
        return Ok((idx, w, h));
    }
    let (w, h) = parse_wh(trimmed)?;
    Ok((0, w, h))
}

fn parse_wh(s: &str) -> Result<(u32, u32)> {
    let sep = if s.contains('x') { 'x' } else { 'X' };
    let (ws, hs) = s
        .split_once(sep)
        .ok_or_else(|| anyhow!("expected WIDTHxHEIGHT, got {s}"))?;
    let w: u32 = ws.trim().parse().map_err(|_| anyhow!("invalid width"))?;
    let h: u32 = hs.trim().parse().map_err(|_| anyhow!("invalid height"))?;
    validate_wh(w, h)?;
    Ok((w, h))
}

fn validate_wh(w: u32, h: u32) -> Result<()> {
    if !(640..=7680).contains(&w) || !(480..=4320).contains(&h) {
        bail!("resolution {w}x{h} out of safe bounds (640x480 .. 7680x4320)");
    }
    Ok(())
}

/// Validates a quick-launch target against command-injection metacharacters.
pub fn validate_launch_target(target: &str) -> Result<String> {
    let trimmed = target.trim();
    if trimmed.is_empty() || trimmed.len() > 512 {
        bail!("launch target empty or too long");
    }
    const FORBIDDEN: &[char] = &['&', '|', ';', '<', '>', '`', '$', '\n', '\r', '\0'];
    if trimmed.chars().any(|c| FORBIDDEN.contains(&c)) {
        bail!("launch target contains forbidden shell metacharacters");
    }
    Ok(trimmed.to_string())
}

#[cfg(windows)]
fn enumerate_supported_modes_raw(dev_wide: &[u16]) -> Vec<(u32, u32, u32)> {
    use windows::core::PCWSTR;
    use windows::Win32::Graphics::Gdi::{EnumDisplaySettingsW, DEVMODEW, ENUM_DISPLAY_SETTINGS_MODE};

    // Map (width, height) -> highest supported refresh_hz for 32-bit landscape modes >= 800x600.
    let mut best: HashMap<(u32, u32), u32> = HashMap::new();
    let mut mode_num = 0u32;
    loop {
        let mut dm = DEVMODEW {
            dmSize: std::mem::size_of::<DEVMODEW>() as u16,
            ..Default::default()
        };
        let ok = unsafe {
            EnumDisplaySettingsW(
                PCWSTR(dev_wide.as_ptr()),
                ENUM_DISPLAY_SETTINGS_MODE(mode_num),
                &mut dm,
            )
            .as_bool()
        };
        if !ok {
            break;
        }
        mode_num = mode_num.saturating_add(1);
        if mode_num > 4096 {
            break;
        }
        if dm.dmBitsPerPel < 24 || dm.dmPelsWidth < 800 || dm.dmPelsHeight < 600 {
            continue;
        }
        let hz = dm.dmDisplayFrequency.max(30);
        best.entry((dm.dmPelsWidth, dm.dmPelsHeight))
            .and_modify(|h| {
                if hz > *h {
                    *h = hz;
                }
            })
            .or_insert(hz);
    }
    let mut list: Vec<(u32, u32, u32)> = best
        .into_iter()
        .map(|((w, h), hz)| (w, h, hz))
        .collect();
    list.sort_by(|a, b| (b.0 as u64 * b.1 as u64).cmp(&(a.0 as u64 * a.1 as u64)).then(b.0.cmp(&a.0)));
    list
}

#[cfg(windows)]
pub fn enumerate_displays() -> Vec<DisplayDescriptor> {
    use windows::core::PCWSTR;
    use windows::Win32::Graphics::Gdi::{
        EnumDisplayDevicesW, EnumDisplaySettingsW, DEVMODEW, DISPLAY_DEVICEW,
        DISPLAY_DEVICE_ACTIVE, DISPLAY_DEVICE_PRIMARY_DEVICE, ENUM_CURRENT_SETTINGS,
    };

    let ccd_map = qlink_vdd::query_active_ccd_by_gdi_name();
    let managed_uids = qlink_vdd::VirtualDisplayManager::global().managed_monitor_uids();
    let mut result = Vec::new();
    let mut dev_idx = 0u32;
    let mut active_idx = 0u32;

    loop {
        let mut dd = DISPLAY_DEVICEW {
            cb: std::mem::size_of::<DISPLAY_DEVICEW>() as u32,
            ..Default::default()
        };
        let ok = unsafe { EnumDisplayDevicesW(PCWSTR::null(), dev_idx, &mut dd, 0).as_bool() };
        if !ok {
            break;
        }
        dev_idx += 1;
        if (dd.StateFlags & DISPLAY_DEVICE_ACTIVE) == 0 {
            continue;
        }
        let dev_name = utf16_to_string(&dd.DeviceName);
        let adapter_str = utf16_to_string(&dd.DeviceString);
        let is_primary = (dd.StateFlags & DISPLAY_DEVICE_PRIMARY_DEVICE) != 0;
        let ccd_entry = ccd_map.get(&dev_name);
        let monitor_uid = ccd_entry
            .map(|c| c.monitor_uid.clone())
            .unwrap_or_else(|| dev_name.clone());
        let is_qlink_vdd = ccd_entry.is_some_and(|c| c.is_qlink_vdd)
            || managed_uids.contains(&monitor_uid);
        let can_destroy = managed_uids.contains(&monitor_uid);
        let is_virtual = is_qlink_vdd
            || ccd_entry.is_some_and(|c| c.is_virtual_hint)
            || detect_virtual_display(&adapter_str);

        let mut dm = DEVMODEW {
            dmSize: std::mem::size_of::<DEVMODEW>() as u16,
            ..Default::default()
        };
        let dev_wide: Vec<u16> = dev_name.encode_utf16().chain(std::iter::once(0)).collect();
        let has_mode = unsafe {
            EnumDisplaySettingsW(PCWSTR(dev_wide.as_ptr()), ENUM_CURRENT_SETTINGS, &mut dm)
                .as_bool()
        };
        let (width, height, left, top, refresh_hz) = if has_mode {
            let pos = unsafe { dm.Anonymous1.Anonymous2.dmPosition };
            (
                dm.dmPelsWidth,
                dm.dmPelsHeight,
                pos.x,
                pos.y,
                dm.dmDisplayFrequency.max(30),
            )
        } else {
            (1920, 1080, 0, 0, 60)
        };

        let friendly_name = if is_virtual {
            format!("超级屏 {}", active_idx + 1)
        } else if is_primary {
            format!("主显示器 {}", active_idx + 1)
        } else {
            format!("显示器 {}", active_idx + 1)
        };

        let raw_modes = enumerate_supported_modes_raw(&dev_wide);
        let supported_modes: Vec<String> = raw_modes
            .iter()
            .filter(|(w, h, _)| *w >= *h)
            .take(14)
            .map(|(w, h, _)| format!("{w}x{h}"))
            .collect();
        let (native_width, native_height) = original_modes_map()
            .lock()
            .ok()
            .and_then(|m| m.get(&dev_name).map(|(w, h, _)| (*w, *h)))
            .or_else(|| raw_modes.first().map(|(w, h, _)| (*w, *h)))
            .unwrap_or((width, height));

        result.push(DisplayDescriptor {
            index: active_idx,
            device_name: dev_name,
            friendly_name,
            width,
            height,
            left,
            top,
            refresh_hz,
            scale_pct: 100,
            is_primary,
            is_virtual,
            monitor_uid,
            is_qlink_vdd,
            can_destroy,
            adapter_name: adapter_str,
            native_width,
            native_height,
            supported_modes,
        });
        active_idx += 1;
    }

    if result.is_empty() {
        result.push(DisplayDescriptor {
            index: 0,
            device_name: r"\\.\DISPLAY1".into(),
            friendly_name: "主显示器 1".into(),
            width: 1920,
            height: 1080,
            left: 0,
            top: 0,
            refresh_hz: 60,
            scale_pct: 100,
            is_primary: true,
            is_virtual: false,
            monitor_uid: "fallback-display-0".into(),
            is_qlink_vdd: false,
            can_destroy: false,
            adapter_name: String::new(),
            native_width: 1920,
            native_height: 1080,
            supported_modes: vec!["1920x1080".into()],
        });
    }
    result
}

/// Resolves a stable `monitor_uid` (or GDI device name) to its current 0-based active display index.
pub fn find_display_index_by_uid(uid_or_dev: &str) -> Option<u32> {
    if uid_or_dev.is_empty() {
        return None;
    }
    enumerate_displays()
        .into_iter()
        .find(|d| d.monitor_uid == uid_or_dev || d.device_name == uid_or_dev)
        .map(|d| d.index)
}

#[cfg(not(windows))]
pub fn enumerate_displays() -> Vec<DisplayDescriptor> {
    vec![DisplayDescriptor {
        index: 0,
        device_name: "DISPLAY1".into(),
        friendly_name: "主显示器 1".into(),
        width: 1920,
        height: 1080,
        left: 0,
        top: 0,
        refresh_hz: 60,
        scale_pct: 100,
        is_primary: true,
        is_virtual: false,
        monitor_uid: "fallback-display-0".into(),
        is_qlink_vdd: false,
        can_destroy: false,
        adapter_name: String::new(),
        native_width: 1920,
        native_height: 1080,
        supported_modes: vec!["1920x1080".into()],
    }]
}

#[cfg(windows)]
fn apply_exact_mode(dev_wide: &[u16], target_w: u32, target_h: u32, target_hz: Option<u32>) -> Result<(u32, u32)> {
    use windows::core::PCWSTR;
    use windows::Win32::Graphics::Gdi::{
        ChangeDisplaySettingsExW, EnumDisplaySettingsW, CDS_TYPE, DEVMODEW,
        DISP_CHANGE_SUCCESSFUL, DM_DISPLAYFREQUENCY, DM_PELSHEIGHT, DM_PELSWIDTH,
        ENUM_CURRENT_SETTINGS,
    };

    let mut dm = DEVMODEW {
        dmSize: std::mem::size_of::<DEVMODEW>() as u16,
        ..Default::default()
    };
    let ok = unsafe {
        EnumDisplaySettingsW(PCWSTR(dev_wide.as_ptr()), ENUM_CURRENT_SETTINGS, &mut dm).as_bool()
    };
    if !ok {
        bail!("EnumDisplaySettingsW failed");
    }
    if dm.dmPelsWidth == target_w
        && dm.dmPelsHeight == target_h
        && target_hz.is_none_or(|hz| dm.dmDisplayFrequency == hz)
    {
        return Ok((target_w, target_h));
    }
    dm.dmPelsWidth = target_w;
    dm.dmPelsHeight = target_h;
    dm.dmFields = DM_PELSWIDTH | DM_PELSHEIGHT;
    if let Some(hz) = target_hz {
        dm.dmDisplayFrequency = hz;
        dm.dmFields |= DM_DISPLAYFREQUENCY;
    }
    // CRITICAL: Use dynamic `CDS_TYPE(0)` (NEVER `CDS_UPDATEREGISTRY`!), so we never overwrite
    // the user's Windows Registry resolution and `restore_display_resolution` ALWAYS works!
    let rc = unsafe {
        ChangeDisplaySettingsExW(
            PCWSTR(dev_wide.as_ptr()),
            Some(&dm),
            None,
            CDS_TYPE(0),
            None,
        )
    };
    if rc != DISP_CHANGE_SUCCESSFUL {
        bail!("ChangeDisplaySettingsExW({target_w}x{target_h}) returned status {}", rc.0);
    }
    Ok((target_w, target_h))
}

/// Snapshots all currently active physical displays' native `(width, height, refresh_hz)` into
/// `original_modes_map()` before entering Solo Virtual Display mode so `sr:off` ALWAYS restores
/// both exact resolution AND native high refresh rate (e.g. 2560x1440@144Hz).
pub fn snapshot_physical_display_modes() {
    let displays = enumerate_displays();
    if let Ok(mut orig) = original_modes_map().lock() {
        for d in displays.into_iter().filter(|d| !d.is_virtual && d.width >= 640 && d.height >= 480) {
            orig.entry(d.device_name)
                .or_insert((d.width, d.height, d.refresh_hz.max(60)));
        }
    }
}

/// Returns the Host's active physical primary display refresh rate (e.g. 144/165/240 Hz),
/// falling back to the highest active physical monitor refresh rate or 60 Hz.
pub fn primary_physical_refresh_hz() -> u32 {
    let displays = enumerate_displays();
    displays
        .iter()
        .find(|d| !d.is_virtual && d.is_primary && d.refresh_hz >= 30)
        .or_else(|| {
            displays
                .iter()
                .filter(|d| !d.is_virtual && d.refresh_hz >= 30)
                .max_by_key(|d| d.refresh_hz)
        })
        .map(|d| d.refresh_hz.clamp(60, 600))
        .unwrap_or(60)
}

#[cfg(windows)]
pub fn apply_display_resolution(display_index: u32, width: u32, height: u32) -> Result<(u32, u32)> {
    apply_display_resolution_with_hz(display_index, width, height, None)
}

#[cfg(windows)]
pub fn apply_display_resolution_with_hz(
    display_index: u32,
    width: u32,
    height: u32,
    requested_hz: Option<u32>,
) -> Result<(u32, u32)> {
    validate_wh(width, height)?;
    let displays = enumerate_displays();
    let target = displays
        .iter()
        .find(|d| d.index == display_index)
        .or_else(|| displays.first())
        .ok_or_else(|| anyhow!("no active display found"))?;

    // Save the monitor's original native mode on the very first change so restore NEVER fails.
    let orig_hz = if let Ok(mut orig) = original_modes_map().lock() {
        let entry = orig
            .entry(target.device_name.clone())
            .or_insert((target.width, target.height, target.refresh_hz));
        entry.2.max(target.refresh_hz)
    } else {
        target.refresh_hz
    };
    let prefer_hz = requested_hz
        .filter(|&h| h >= 30)
        .unwrap_or_else(|| orig_hz.max(60));

    let dev_wide: Vec<u16> = target
        .device_name
        .encode_utf16()
        .chain(std::iter::once(0))
        .collect();
    let modes = enumerate_supported_modes_raw(&dev_wide);

    // 1. Exact driver-supported mode: preserve original high refresh rate (or highest valid Hz)
    //    so switching physical resolution NEVER drops a 144/165/240Hz host monitor down to 60Hz!
    if let Some(&(mw, mh, max_hz)) = modes.iter().find(|&&(w, h, _)| w == width && h == height) {
        let try_primary = if requested_hz.is_some() {
            prefer_hz.min(max_hz)
        } else if max_hz >= prefer_hz {
            prefer_hz
        } else {
            max_hz
        };
        let high_res = apply_exact_mode(&dev_wide, mw, mh, Some(try_primary))
            .or_else(|_| apply_exact_mode(&dev_wide, mw, mh, Some(max_hz)));
        if orig_hz >= 120 && max_hz >= 120 && !target.is_virtual && requested_hz.is_none() {
            return high_res;
        }
        return high_res.or_else(|_| apply_exact_mode(&dev_wide, mw, mh, None));
    }

    // 2. Non-standard / phone aspect-ratio request (e.g. 2556x1179): ALWAYS try with preserved
    //    high refresh rate (`Some(prefer_hz)`) BEFORE falling back to driver default!
    if let Ok(applied) = apply_exact_mode(&dev_wide, width, height, Some(prefer_hz))
        .or_else(|_| apply_exact_mode(&dev_wide, width, height, None))
    {
        return Ok(applied);
    }
    // Never silently snap an explicit 2K/3K/4K upsize request back down to a 1080p physical panel
    // and report `Ok`: return a tagged error so Host can auto-switch to a Qlink Virtual Super Display
    // (VDD) or surface a real error message to the Viewer UI!
    let max_supported_w = modes.iter().map(|m| m.0).max().unwrap_or(target.width);
    let max_supported_h = modes.iter().map(|m| m.1).max().unwrap_or(target.height);
    if width > max_supported_w || height > max_supported_h {
        bail!(
            "display_exceeds_edid: requested {width}x{height} exceeds display max {max_supported_w}x{max_supported_h}"
        );
    }
    // Prefer driver modes that sustain the monitor's high refresh rate (>= min(prefer_hz, 120))
    // so snapping never picks a 60Hz-only timing when a high-Hz mode is available.
    let high_hz_floor = prefer_hz.min(120);
    let high_hz_modes: Vec<(u32, u32, u32)> = modes
        .iter()
        .copied()
        .filter(|&(_, _, hz)| hz >= high_hz_floor)
        .collect();
    let pool = if high_hz_modes.is_empty() {
        &modes
    } else {
        &high_hz_modes
    };
    if let Some(&(bw, bh, bhz)) = pool.iter().min_by(|a, b| {
        let req_ar = width as f64 / height.max(1) as f64;
        let req_area = (width as f64) * (height as f64);
        let score = |m: &(u32, u32, u32)| -> f64 {
            let ar = m.0 as f64 / m.1.max(1) as f64;
            let area = (m.0 as f64) * (m.1 as f64);
            ((ar - req_ar).abs() * 2.5) + ((area - req_area).abs() / req_area.max(1.0))
        };
        score(a)
            .partial_cmp(&score(b))
            .unwrap_or(std::cmp::Ordering::Equal)
    }) {
        let pick_hz = if bhz >= prefer_hz { prefer_hz } else { bhz };
        return apply_exact_mode(&dev_wide, bw, bh, Some(pick_hz))
            .or_else(|_| apply_exact_mode(&dev_wide, bw, bh, Some(bhz)))
            .or_else(|_| apply_exact_mode(&dev_wide, bw, bh, None));
    }
    bail!("no compatible display mode found for {width}x{height}")
}

#[cfg(not(windows))]
pub fn apply_display_resolution(_display_index: u32, width: u32, height: u32) -> Result<(u32, u32)> {
    validate_wh(width, height)?;
    Ok((width, height))
}

#[cfg(not(windows))]
pub fn apply_display_resolution_with_hz(
    _display_index: u32,
    width: u32,
    height: u32,
    _requested_hz: Option<u32>,
) -> Result<(u32, u32)> {
    validate_wh(width, height)?;
    Ok((width, height))
}

#[cfg(windows)]
pub fn restore_display_resolution(display_index: u32) -> Result<(u32, u32)> {
    use windows::core::PCWSTR;
    use windows::Win32::Graphics::Gdi::{
        ChangeDisplaySettingsExW, CDS_TYPE, DISP_CHANGE_SUCCESSFUL,
    };
    let displays = enumerate_displays();
    let target = displays
        .iter()
        .find(|d| d.index == display_index)
        .or_else(|| displays.first())
        .ok_or_else(|| anyhow!("no active display found"))?;
    let dev_wide: Vec<u16> = target
        .device_name
        .encode_utf16()
        .chain(std::iter::once(0))
        .collect();
    let saved = original_modes_map()
        .lock()
        .ok()
        .and_then(|mut m| m.remove(&target.device_name))
        .or_else(|| {
            qlink_vdd::VirtualDisplayManager::global()
                .saved_physical_modes()
                .into_iter()
                .find(|(uid, _, _, _)| uid == &target.monitor_uid)
                .map(|(_, w, h, hz)| (w, h, hz.max(60)))
        });
    if let Some((ow, oh, ohz)) = saved {
        if let Ok(res) = apply_exact_mode(&dev_wide, ow, oh, Some(ohz))
            .or_else(|_| apply_exact_mode(&dev_wide, ow, oh, None))
        {
            return Ok(res);
        }
    }
    let rc = unsafe {
        ChangeDisplaySettingsExW(
            PCWSTR(dev_wide.as_ptr()),
            None,
            None,
            CDS_TYPE(0),
            None,
        )
    };
    if rc != DISP_CHANGE_SUCCESSFUL {
        bail!("restore_display_resolution returned status {}", rc.0);
    }
    let refreshed = enumerate_displays();
    let cur = refreshed
        .iter()
        .find(|d| d.device_name == target.device_name)
        .unwrap_or(target);
    // Guard against Windows CCD leaving a high-refresh physical panel (120/144/240Hz) degraded
    // to 60Hz after Solo VDD exit when no prior `apply_display_resolution` entry existed.
    if !cur.is_virtual && cur.refresh_hz <= 60 {
        let modes = enumerate_supported_modes_raw(&dev_wide);
        if let Some(&(_, _, max_hz)) = modes
            .iter()
            .find(|&&(w, h, hz)| w == cur.width && h == cur.height && hz > cur.refresh_hz)
        {
            let _ = apply_exact_mode(&dev_wide, cur.width, cur.height, Some(max_hz));
        }
    }
    Ok((cur.width, cur.height))
}

#[cfg(not(windows))]
pub fn restore_display_resolution(_display_index: u32) -> Result<(u32, u32)> {
    Ok((1920, 1080))
}

/// Restores all displays temporarily resized during remote sessions (0ms no-op if untouched).
pub fn restore_all_modified_displays() {
    let modified: Vec<(String, u32, u32, u32)> = original_modes_map()
        .lock()
        .ok()
        .map(|mut m| {
            m.drain()
                .map(|(k, (w, h, hz))| (k, w, h, hz))
                .collect()
        })
        .unwrap_or_default();
    if modified.is_empty() {
        return;
    }
    #[cfg(windows)]
    for (dev_name, ow, oh, ohz) in modified {
        let dev_wide: Vec<u16> = dev_name.encode_utf16().chain(std::iter::once(0)).collect();
        let _ = apply_exact_mode(&dev_wide, ow, oh, Some(ohz))
            .or_else(|_| apply_exact_mode(&dev_wide, ow, oh, None));
    }
    #[cfg(not(windows))]
    let _ = modified;
}

#[cfg(windows)]
pub fn turn_off_monitor() -> Result<()> {
    use windows::Win32::Foundation::{LPARAM, WPARAM};
    use windows::Win32::UI::WindowsAndMessaging::{PostMessageW, HWND_BROADCAST, WM_SYSCOMMAND};
    const SC_MONITORPOWER: usize = 0xF170;
    unsafe {
        let _ = PostMessageW(HWND_BROADCAST, WM_SYSCOMMAND, WPARAM(SC_MONITORPOWER), LPARAM(2));
    }
    Ok(())
}

#[cfg(not(windows))]
pub fn turn_off_monitor() -> Result<()> {
    Ok(())
}

#[cfg(windows)]
pub fn wake_monitor() {
    use windows::Win32::Foundation::{LPARAM, WPARAM};
    use windows::Win32::UI::Input::KeyboardAndMouse::{
        SendInput, INPUT, INPUT_0, INPUT_MOUSE, MOUSEEVENTF_MOVE, MOUSEINPUT,
    };
    use windows::Win32::UI::WindowsAndMessaging::{PostMessageW, HWND_BROADCAST, WM_SYSCOMMAND};
    const SC_MONITORPOWER: usize = 0xF170;
    unsafe {
        let _ = PostMessageW(
            HWND_BROADCAST,
            WM_SYSCOMMAND,
            WPARAM(SC_MONITORPOWER),
            LPARAM(-1),
        );
        let nudge = INPUT {
            r#type: INPUT_MOUSE,
            Anonymous: INPUT_0 {
                mi: MOUSEINPUT {
                    dx: 0,
                    dy: 0,
                    mouseData: 0,
                    dwFlags: MOUSEEVENTF_MOVE,
                    time: 0,
                    dwExtraInfo: 0,
                },
            },
        };
        let _ = SendInput(&[nudge], std::mem::size_of::<INPUT>() as i32);
    }
}

#[cfg(not(windows))]
pub fn wake_monitor() {}

pub fn open_task_manager() -> Result<()> {
    #[cfg(windows)]
    {
        std::process::Command::new("taskmgr.exe").spawn()?;
    }
    Ok(())
}

pub fn reboot_host() -> Result<()> {
    #[cfg(windows)]
    {
        std::process::Command::new("shutdown.exe")
            .args(["/r", "/t", "2"])
            .spawn()?;
    }
    Ok(())
}

pub fn shutdown_host() -> Result<()> {
    #[cfg(windows)]
    {
        std::process::Command::new("shutdown.exe")
            .args(["/s", "/t", "2"])
            .spawn()?;
    }
    Ok(())
}

pub fn launch_quick_app(target: &str) -> Result<()> {
    let clean = validate_launch_target(target)?;
    #[cfg(windows)]
    {
        use windows::core::{w, PCWSTR};
        use windows::Win32::UI::Shell::ShellExecuteW;
        use windows::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;

        // `ShellExecuteW("open", target)` natively resolves `.lnk` Start Menu shortcuts, `.url`,
        // Windows Registry App Paths (`chrome.exe`, `WeChat.exe`, `Code.exe`), `ms-settings:` URIs,
        // and full executable paths with spaces — whereas `CreateProcess`/`Command::new` fails on
        // `.lnk` shortcuts and non-PATH GUI apps.
        let wide: Vec<u16> = clean.encode_utf16().chain(std::iter::once(0)).collect();
        let ret = unsafe {
            ShellExecuteW(
                None,
                w!("open"),
                PCWSTR(wide.as_ptr()),
                PCWSTR::null(),
                PCWSTR::null(),
                SW_SHOWNORMAL,
            )
        };
        if (ret.0 as isize) <= 32 {
            // Fallback to explorer/direct spawn if ShellExecuteW returned an error code (<= 32)
            if clean.to_ascii_lowercase().starts_with("ms-") && clean.contains(':') {
                std::process::Command::new("explorer.exe")
                    .arg(&clean)
                    .spawn()?;
            } else {
                std::process::Command::new(&clean).spawn()?;
            }
        }
    }
    #[cfg(not(windows))]
    let _ = clean;
    Ok(())
}

#[cfg(windows)]
fn read_policies_system_dword(name: &str) -> Option<u32> {
    const HKEY_LOCAL_MACHINE: isize = -2147483646; // 0x80000002
    const KEY_READ: u32 = 0x20019;
    const REG_DWORD: u32 = 4;

    #[link(name = "advapi32")]
    extern "system" {
        fn RegOpenKeyExW(
            hkey: isize,
            subkey: *const u16,
            options: u32,
            sam: u32,
            result: *mut isize,
        ) -> i32;
        fn RegQueryValueExW(
            hkey: isize,
            value_name: *const u16,
            reserved: *const u32,
            val_type: *mut u32,
            data: *mut u8,
            data_len: *mut u32,
        ) -> i32;
        fn RegCloseKey(hkey: isize) -> i32;
    }

    let subkey: Vec<u16> = r"SOFTWARE\Microsoft\Windows\CurrentVersion\Policies\System"
        .encode_utf16()
        .chain(std::iter::once(0))
        .collect();
    let val_w: Vec<u16> = name.encode_utf16().chain(std::iter::once(0)).collect();
    unsafe {
        let mut hkey: isize = 0;
        if RegOpenKeyExW(HKEY_LOCAL_MACHINE, subkey.as_ptr(), 0, KEY_READ, &mut hkey) != 0 {
            return None;
        }
        let mut val: u32 = 0;
        let mut val_type: u32 = 0;
        let mut len: u32 = std::mem::size_of::<u32>() as u32;
        let rc = RegQueryValueExW(
            hkey,
            val_w.as_ptr(),
            std::ptr::null(),
            &mut val_type,
            &mut val as *mut u32 as *mut u8,
            &mut len,
        );
        let _ = RegCloseKey(hkey);
        if rc == 0 && val_type == REG_DWORD {
            Some(val)
        } else {
            None
        }
    }
}

/// Reads `HKLM\...\Policies\System\SoftwareSASGeneration` (0=disabled, 1=services, 2=ease-of-access, 3=both).
pub fn query_software_sas_policy() -> u32 {
    #[cfg(windows)]
    {
        read_policies_system_dword("SoftwareSASGeneration").unwrap_or(0)
    }
    #[cfg(not(windows))]
    {
        0
    }
}

/// Returns `true` when Windows requires `Ctrl+Alt+Del` before displaying the credential box (`DisableCAD == 0`).
pub fn is_cad_required_for_logon() -> bool {
    #[cfg(windows)]
    {
        read_policies_system_dword("DisableCAD") == Some(0)
    }
    #[cfg(not(windows))]
    {
        false
    }
}

#[cfg(windows)]
fn is_token_ui_access_enabled() -> bool {
    use windows::Win32::Foundation::{CloseHandle, HANDLE};
    use windows::Win32::Security::{GetTokenInformation, TokenUIAccess, TOKEN_QUERY};
    use windows::Win32::System::Threading::{GetCurrentProcess, OpenProcessToken};

    unsafe {
        let mut token = HANDLE::default();
        if OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token).is_err() {
            return false;
        }
        let mut ui_access: u32 = 0;
        let mut ret_len: u32 = 0;
        let ok = GetTokenInformation(
            token,
            TokenUIAccess,
            Some(&mut ui_access as *mut u32 as *mut std::ffi::c_void),
            std::mem::size_of::<u32>() as u32,
            &mut ret_len,
        )
        .is_ok();
        let _ = CloseHandle(token);
        ok && (ret_len as usize) >= std::mem::size_of::<u32>() && ui_access != 0
    }
}

/// Triggers the Windows Secure Attention Sequence (Ctrl+Alt+Del) via `sas.dll!SendSAS`.
/// Verifies `SoftwareSASGeneration` policy and caller privilege (`SYSTEM` or `TokenUIAccess`)
/// before reporting `true` so callers never mistake a kernel-ignored call for success.
pub fn send_ctrl_alt_del() -> bool {
    #[cfg(windows)]
    unsafe {
        use std::sync::OnceLock;
        use windows::core::{s, w};
        use windows::Win32::Foundation::{FreeLibrary, BOOL};
        use windows::Win32::System::LibraryLoader::{
            GetProcAddress, LoadLibraryExW, LOAD_LIBRARY_SEARCH_SYSTEM32,
        };

        let sas_policy = query_software_sas_policy();
        let as_system = crate::service_win::is_running_as_system();
        let ui_access = is_token_ui_access_enabled();
        let can_service_sas = as_system && (sas_policy & 1) != 0;
        let can_user_sas = ui_access && (sas_policy & 2) != 0;
        if !can_service_sas && !can_user_sas {
            tracing::warn!(
                sas_policy,
                as_system,
                ui_access,
                "SendSAS skipped: SoftwareSASGeneration policy or SYSTEM/UIAccess privilege is not enabled"
            );
            return false;
        }

        static SEND_SAS_FN: OnceLock<Option<unsafe extern "system" fn(BOOL)>> = OnceLock::new();
        let Some(&send_sas) = SEND_SAS_FN
            .get_or_init(|| {
                let Ok(hmod) =
                    LoadLibraryExW(w!("sas.dll"), None, LOAD_LIBRARY_SEARCH_SYSTEM32)
                else {
                    return None;
                };
                if let Some(proc) = GetProcAddress(hmod, s!("SendSAS")) {
                    Some(std::mem::transmute::<_, unsafe extern "system" fn(BOOL)>(proc))
                } else {
                    let _ = FreeLibrary(hmod);
                    None
                }
            })
            .as_ref()
        else {
            return false;
        };

        if can_service_sas {
            send_sas(BOOL(0)); // AsUser = FALSE (SYSTEM service)
        } else {
            send_sas(BOOL(1)); // AsUser = TRUE (TokenUIAccess)
        }
        true
    }
    #[cfg(not(windows))]
    {
        false
    }
}

#[cfg(windows)]
fn utf16_to_string(buf: &[u16]) -> String {
    let end = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
    String::from_utf16_lossy(&buf[..end])
}

/// Overwrites sensitive UTF-8 string bytes in-place before dropping.
pub fn zeroize_string(s: &mut String) {
    // SAFETY: filling every byte with 0x00 preserves valid UTF-8.
    unsafe {
        for b in s.as_bytes_mut() {
            std::ptr::write_volatile(b, 0);
        }
    }
    std::sync::atomic::compiler_fence(std::sync::atomic::Ordering::SeqCst);
    s.clear();
}

#[cfg(windows)]
fn zeroize_u16_vec(buf: &mut Vec<u16>) {
    for c in buf.iter_mut() {
        unsafe {
            std::ptr::write_volatile(c, 0);
        }
    }
    std::sync::atomic::compiler_fence(std::sync::atomic::Ordering::SeqCst);
    buf.clear();
}

/// Detects whether the current Windows interactive session is on the Lock Screen
/// (`WTS_SESSIONSTATE_LOCK`, falling back to `Winlogon` desktop check ONLY when
/// `WTSSessionInfoEx` is unavailable/unknown so UAC prompts on an unlocked session
/// are never mistaken for a locked workstation).
#[cfg(windows)]
pub fn is_workstation_locked() -> bool {
    use windows::Win32::Foundation::{ERROR_ACCESS_DENIED, HANDLE};
    use windows::Win32::System::RemoteDesktop::{
        WTSFreeMemory, WTSQuerySessionInformationW, WTSSessionInfoEx, WTSINFOEXW,
        WTS_CURRENT_SERVER_HANDLE, WTS_CURRENT_SESSION, WTS_SESSIONSTATE_LOCK,
        WTS_SESSIONSTATE_UNLOCK,
    };
    use windows::Win32::System::StationsAndDesktops::{
        CloseDesktop, GetUserObjectInformationW, OpenInputDesktop, DESKTOP_CONTROL_FLAGS,
        DESKTOP_READOBJECTS, UOI_NAME,
    };

    unsafe {
        // 1. Authoritative WTS SessionInfoEx lock state (Win8/10/11):
        //    - WTS_SESSIONSTATE_LOCK (0)   -> locked
        //    - WTS_SESSIONSTATE_UNLOCK (1) -> explicitly unlocked (e.g. UAC prompt on Winlogon)
        let mut buf_ptr = windows::core::PWSTR::null();
        let mut bytes_returned = 0u32;
        if WTSQuerySessionInformationW(
            WTS_CURRENT_SERVER_HANDLE,
            WTS_CURRENT_SESSION,
            WTSSessionInfoEx,
            &mut buf_ptr,
            &mut bytes_returned,
        )
        .is_ok()
        {
            let wts_state = if !buf_ptr.0.is_null()
                && (bytes_returned as usize) >= std::mem::size_of::<WTSINFOEXW>()
            {
                let info = &*(buf_ptr.0 as *const WTSINFOEXW);
                if info.Level == 1 {
                    Some(info.Data.WTSInfoExLevel1.SessionFlags)
                } else {
                    None
                }
            } else {
                None
            };
            if !buf_ptr.0.is_null() {
                WTSFreeMemory(buf_ptr.0 as *mut std::ffi::c_void);
            }
            if wts_state == Some(WTS_SESSIONSTATE_LOCK as i32) {
                return true;
            }
            if wts_state == Some(WTS_SESSIONSTATE_UNLOCK as i32) {
                return false;
            }
        }

        // 2. Fallback only when WTSSessionInfoEx is unavailable or reports UNKNOWN.
        match OpenInputDesktop(DESKTOP_CONTROL_FLAGS(0), false, DESKTOP_READOBJECTS) {
            Ok(hdesk) => {
                let mut name_buf = [0u16; 128];
                let mut needed = 0u32;
                let got_name = GetUserObjectInformationW(
                    HANDLE(hdesk.0),
                    UOI_NAME,
                    Some(name_buf.as_mut_ptr() as *mut std::ffi::c_void),
                    (name_buf.len() * std::mem::size_of::<u16>()) as u32,
                    Some(&mut needed),
                )
                .is_ok();
                let _ = CloseDesktop(hdesk);
                if got_name {
                    let desk_name = utf16_to_string(&name_buf);
                    if desk_name.eq_ignore_ascii_case("Winlogon") {
                        return true;
                    }
                }
            }
            Err(e) => {
                if e.code() == ERROR_ACCESS_DENIED.to_hresult() {
                    return true;
                }
            }
        }
    }
    false
}

#[cfg(not(windows))]
pub fn is_workstation_locked() -> bool {
    false
}

/// Maximum closed-loop verification window waiting for Windows to leave the Lock Screen
/// and switch the active input desktop back to `WinSta0\Default` (C1-6: 4.5s).
const UNLOCK_VERIFY_TIMEOUT_MS: u64 = 4_500;
const UNLOCK_VERIFY_POLL_MS: u64 = 150;

/// Returns `true` when the active input desktop is confirmed to be `WinSta0\Default`.
/// Prevents false-positive unlock completion during the brief window where `WTSSessionInfoEx`
/// already reports `WTS_SESSIONSTATE_UNLOCK` while Windows is still switching off `Winlogon`.
#[cfg(windows)]
fn is_input_desktop_default() -> bool {
    use windows::Win32::Foundation::HANDLE;
    use windows::Win32::System::StationsAndDesktops::{
        CloseDesktop, GetUserObjectInformationW, OpenInputDesktop, DESKTOP_CONTROL_FLAGS,
        DESKTOP_READOBJECTS, UOI_NAME,
    };

    unsafe {
        let Ok(hdesk) = OpenInputDesktop(DESKTOP_CONTROL_FLAGS(0), false, DESKTOP_READOBJECTS)
        else {
            return false;
        };
        let mut name_buf = [0u16; 128];
        let mut needed = 0u32;
        let got_name = GetUserObjectInformationW(
            HANDLE(hdesk.0),
            UOI_NAME,
            Some(name_buf.as_mut_ptr() as *mut std::ffi::c_void),
            (name_buf.len() * std::mem::size_of::<u16>()) as u32,
            Some(&mut needed),
        )
        .is_ok();
        let _ = CloseDesktop(hdesk);
        got_name && utf16_to_string(&name_buf).eq_ignore_ascii_case("Default")
    }
}

/// Polls `probe_unlocked` every `poll_interval` up to `timeout`, returning `Ok(())` only when
/// confirmed unlocked or `Err("UNLOCK_STILL_LOCKED: ...")` on timeout.
fn verify_workstation_unlocked_loop<F>(
    timeout: std::time::Duration,
    poll_interval: std::time::Duration,
    mut probe_unlocked: F,
) -> Result<()>
where
    F: FnMut() -> bool,
{
    let deadline = std::time::Instant::now() + timeout;
    while std::time::Instant::now() < deadline {
        if probe_unlocked() {
            return Ok(());
        }
        std::thread::sleep(poll_interval);
    }
    if probe_unlocked() {
        return Ok(());
    }
    Err(anyhow!(
        "UNLOCK_STILL_LOCKED: 已投递解锁凭据但系统仍处于锁屏界面，请确认解锁密码/PIN是否正确或输入框处于焦点"
    ))
}

/// Closed-loop unlock verifier that prefers `WinSta0\Default` desktop confirmation, while falling
/// back to sustained `!is_locked()` if a post-unlock UAC secure desktop briefly takes focus.
fn verify_workstation_unlocked_with_desktop<FLocked, FDefault>(
    timeout: std::time::Duration,
    poll_interval: std::time::Duration,
    uac_stable_grace: std::time::Duration,
    mut is_locked: FLocked,
    mut is_default_desktop: FDefault,
) -> Result<()>
where
    FLocked: FnMut() -> bool,
    FDefault: FnMut() -> bool,
{
    let mut unlocked_since: Option<std::time::Instant> = None;
    let res = verify_workstation_unlocked_loop(timeout, poll_interval, || {
        if is_locked() {
            unlocked_since = None;
            return false;
        }
        if is_default_desktop() {
            return true;
        }
        let since = *unlocked_since.get_or_insert_with(std::time::Instant::now);
        since.elapsed() >= uac_stable_grace
    });
    if res.is_err() && unlocked_since.is_some() && !is_locked() {
        return Ok(());
    }
    res
}

/// Attaches this clean OS thread to the active input desktop (`Winlogon` when running as SYSTEM
/// service) using the progressive access mask (`MAXIMUM_ALLOWED -> 0x01FF -> READ|WRITE|CREATEWINDOW`),
/// wakes the display, dismisses any lock-screen curtain without blindly typing `VK_SPACE` into a
/// focused PIN box, clears stray text, injects the UTF-16 credential + Enter, and verifies unlock.
/// Always zeroizes the password buffer before returning.
#[cfg(windows)]
pub fn unlock_workstation_session(mut password: String) -> Result<()> {
    use std::time::Duration;
    use windows::Win32::Foundation::ERROR_ACCESS_DENIED;
    use windows::Win32::System::Power::{
        SetThreadExecutionState, ES_DISPLAY_REQUIRED, ES_SYSTEM_REQUIRED,
    };
    use windows::Win32::System::StationsAndDesktops::{
        CloseDesktop, GetThreadDesktop, OpenInputDesktop, SetThreadDesktop, DESKTOP_ACCESS_FLAGS,
        DESKTOP_CONTROL_FLAGS, DESKTOP_CREATEWINDOW, DESKTOP_READOBJECTS, DESKTOP_WRITEOBJECTS,
        HDESK,
    };
    use windows::Win32::System::Threading::GetCurrentThreadId;
    use windows::Win32::UI::Input::KeyboardAndMouse::{
        SendInput, INPUT, INPUT_0, INPUT_KEYBOARD, INPUT_MOUSE, KEYBDINPUT, KEYBD_EVENT_FLAGS,
        KEYEVENTF_KEYUP, KEYEVENTF_UNICODE, MOUSEEVENTF_MOVE, MOUSEINPUT, VIRTUAL_KEY, VK_BACK,
        VK_CONTROL, VK_RETURN, VK_SHIFT,
    };
    use windows::Win32::UI::WindowsAndMessaging::{GetForegroundWindow, SetForegroundWindow};

    const ACCESS_MAXIMUM_ALLOWED: u32 = 0x0200_0000;
    const DESKTOP_FULL_ACCESS: u32 = 0x01FF;
    const VK_A: VIRTUAL_KEY = VIRTUAL_KEY(0x41);
    const MAX_UNLOCK_PASSWORD_UTF16_LEN: usize = 256;

    struct DesktopRestoreGuard {
        original: Option<HDESK>,
        attached: Option<HDESK>,
    }

    impl DesktopRestoreGuard {
        fn restore_now(&mut self) {
            unsafe {
                if let Some(hdesk) = self.attached.take() {
                    if let Some(orig) = self.original {
                        let _ = SetThreadDesktop(orig);
                    }
                    let _ = CloseDesktop(hdesk);
                }
            }
        }
    }

    impl Drop for DesktopRestoreGuard {
        fn drop(&mut self) {
            self.restore_now();
        }
    }

    let mut wide: Vec<u16> = password.encode_utf16().collect();
    zeroize_string(&mut password);

    let res = (|| -> Result<()> {
        if wide.is_empty() {
            return Err(anyhow!("empty unlock credential"));
        }
        if wide.len() > MAX_UNLOCK_PASSWORD_UTF16_LEN {
            return Err(anyhow!(
                "unlock credential exceeds maximum length ({MAX_UNLOCK_PASSWORD_UTF16_LEN} UTF-16 code units)"
            ));
        }
        if !is_workstation_locked() {
            return Err(anyhow!("workstation is not locked; refusing to type credential"));
        }

        // 1. Attach this clean OS thread to the active input desktop BEFORE waking or sending input
        //    so no hidden GUI/COM state can trigger `ERROR_BUSY (170)` on `SetThreadDesktop`.
        let mut desktop_guard = unsafe {
            let orig = GetThreadDesktop(GetCurrentThreadId()).ok();
            let open_with = |mask: u32| {
                OpenInputDesktop(
                    DESKTOP_CONTROL_FLAGS(0),
                    false,
                    DESKTOP_ACCESS_FLAGS(mask),
                )
            };
            let hdesk = open_with(ACCESS_MAXIMUM_ALLOWED)
                .or_else(|_| open_with(DESKTOP_FULL_ACCESS))
                .or_else(|_| {
                    open_with(
                        DESKTOP_READOBJECTS.0 | DESKTOP_WRITEOBJECTS.0 | DESKTOP_CREATEWINDOW.0,
                    )
                })
                .map_err(|e| {
                    if e.code() == ERROR_ACCESS_DENIED.to_hresult() {
                        anyhow!(
                            "SECURE_DESKTOP_PRIVILEGE_REQUIRED: Windows denied OpenInputDesktop on Winlogon (requires running QlinkHostService as LOCAL SYSTEM)"
                        )
                    } else {
                        anyhow!(
                            "UNLOCK_DESKTOP_ATTACH_FAILED(0x{:08x}): OpenInputDesktop failed ({e})",
                            e.code().0 as u32
                        )
                    }
                })?;

            if let Err(e) = SetThreadDesktop(hdesk) {
                let _ = CloseDesktop(hdesk);
                return Err(anyhow!(
                    "UNLOCK_DESKTOP_ATTACH_FAILED(0x{:08x}): SetThreadDesktop failed ({e})",
                    e.code().0 as u32
                ));
            }
            DesktopRestoreGuard {
                original: orig,
                attached: Some(hdesk),
            }
        };

        let send_vk = |vk: VIRTUAL_KEY| -> u32 {
            unsafe {
                let pair = [
                    INPUT {
                        r#type: INPUT_KEYBOARD,
                        Anonymous: INPUT_0 {
                            ki: KEYBDINPUT {
                                wVk: vk,
                                wScan: 0,
                                dwFlags: KEYBD_EVENT_FLAGS(0),
                                time: 0,
                                dwExtraInfo: 0,
                            },
                        },
                    },
                    INPUT {
                        r#type: INPUT_KEYBOARD,
                        Anonymous: INPUT_0 {
                            ki: KEYBDINPUT {
                                wVk: vk,
                                wScan: 0,
                                dwFlags: KEYEVENTF_KEYUP,
                                time: 0,
                                dwExtraInfo: 0,
                            },
                        },
                    },
                ];
                SendInput(&pair, std::mem::size_of::<INPUT>() as i32)
            }
        };

        let send_ctrl_a = || -> u32 {
            unsafe {
                let seq = [
                    INPUT {
                        r#type: INPUT_KEYBOARD,
                        Anonymous: INPUT_0 {
                            ki: KEYBDINPUT {
                                wVk: VK_CONTROL,
                                wScan: 0,
                                dwFlags: KEYBD_EVENT_FLAGS(0),
                                time: 0,
                                dwExtraInfo: 0,
                            },
                        },
                    },
                    INPUT {
                        r#type: INPUT_KEYBOARD,
                        Anonymous: INPUT_0 {
                            ki: KEYBDINPUT {
                                wVk: VK_A,
                                wScan: 0,
                                dwFlags: KEYBD_EVENT_FLAGS(0),
                                time: 0,
                                dwExtraInfo: 0,
                            },
                        },
                    },
                    INPUT {
                        r#type: INPUT_KEYBOARD,
                        Anonymous: INPUT_0 {
                            ki: KEYBDINPUT {
                                wVk: VK_A,
                                wScan: 0,
                                dwFlags: KEYEVENTF_KEYUP,
                                time: 0,
                                dwExtraInfo: 0,
                            },
                        },
                    },
                    INPUT {
                        r#type: INPUT_KEYBOARD,
                        Anonymous: INPUT_0 {
                            ki: KEYBDINPUT {
                                wVk: VK_CONTROL,
                                wScan: 0,
                                dwFlags: KEYEVENTF_KEYUP,
                                time: 0,
                                dwExtraInfo: 0,
                            },
                        },
                    },
                ];
                SendInput(&seq, std::mem::size_of::<INPUT>() as i32)
            }
        };

        // 2. Wake display & keep system awake, plus tiny mouse jiggle.
        unsafe {
            let _ = SetThreadExecutionState(ES_DISPLAY_REQUIRED | ES_SYSTEM_REQUIRED);
        }
        wake_monitor();
        unsafe {
            let jiggle = [
                INPUT {
                    r#type: INPUT_MOUSE,
                    Anonymous: INPUT_0 {
                        mi: MOUSEINPUT {
                            dx: 1,
                            dy: 0,
                            mouseData: 0,
                            dwFlags: MOUSEEVENTF_MOVE,
                            time: 0,
                            dwExtraInfo: 0,
                        },
                    },
                },
                INPUT {
                    r#type: INPUT_MOUSE,
                    Anonymous: INPUT_0 {
                        mi: MOUSEINPUT {
                            dx: -1,
                            dy: 0,
                            mouseData: 0,
                            dwFlags: MOUSEEVENTF_MOVE,
                            time: 0,
                            dwExtraInfo: 0,
                        },
                    },
                },
            ];
            let _ = SendInput(&jiggle, std::mem::size_of::<INPUT>() as i32);
        }

        // 3. Dismiss Lock Screen curtain safely WITHOUT blind `VK_SPACE` (which corrupts already-focused PIN boxes).
        //    Track wake/curtain/clear events separately from actual credential injection (`cred_sent`)
        //    so the post-injection 0-event privilege check cannot be masked by prep keystrokes.
        let mut _prep_sent = 0u32;
        if is_cad_required_for_logon() {
            if send_ctrl_alt_del() {
                std::thread::sleep(Duration::from_millis(500));
            } else {
                _prep_sent = _prep_sent.saturating_add(send_vk(VK_SHIFT));
                std::thread::sleep(Duration::from_millis(500));
            }
        } else {
            // Non-character modifier tap lifts the lock-screen spotlight curtain without inserting a character.
            _prep_sent = _prep_sent.saturating_add(send_vk(VK_SHIFT));
            std::thread::sleep(Duration::from_millis(500));
        }

        // Abort before typing if the session already unlocked locally during wake/curtain dismissal.
        if !is_workstation_locked() {
            desktop_guard.restore_now();
            return Ok(());
        }

        // 3.5 Ensure LogonUI foreground window is active so PIN/password box receives keyboard focus
        //     without clicking blindly or injecting stray characters.
        unsafe {
            let mut fg = GetForegroundWindow();
            if fg.0.is_null() {
                _prep_sent = _prep_sent.saturating_add(send_vk(VK_SHIFT));
                std::thread::sleep(Duration::from_millis(200));
                fg = GetForegroundWindow();
            }
            if !fg.0.is_null() {
                let _ = SetForegroundWindow(fg);
                std::thread::sleep(Duration::from_millis(40));
            }
        }

        // 4. Clear any stray characters in the focused PIN/password box before typing credential.
        _prep_sent = _prep_sent.saturating_add(send_ctrl_a());
        std::thread::sleep(Duration::from_millis(30));
        _prep_sent = _prep_sent.saturating_add(send_vk(VK_BACK));
        std::thread::sleep(Duration::from_millis(60));

        // 5. Type each credential character: prefer hardware virtual-key + scan code for ASCII
        //    (Windows 11 LogonUI XAML PIN boxes ignore KEYEVENTF_UNICODE / VK_PACKET!), falling back
        //    to KEYEVENTF_UNICODE only for non-ASCII characters; then press Enter.
        let mut cred_sent = 0u32;
        for &unit in &wide {
            let sent_hw = char::from_u32(unit as u32)
                .filter(|c| c.is_ascii() && !c.is_ascii_control())
                .is_some_and(crate::input::send_ascii_via_vk_scancode);
            if sent_hw {
                cred_sent = cred_sent.saturating_add(2);
            } else {
                unsafe {
                    let pair = [
                        INPUT {
                            r#type: INPUT_KEYBOARD,
                            Anonymous: INPUT_0 {
                                ki: KEYBDINPUT {
                                    wVk: VIRTUAL_KEY(0),
                                    wScan: unit,
                                    dwFlags: KEYEVENTF_UNICODE,
                                    time: 0,
                                    dwExtraInfo: 0,
                                },
                            },
                        },
                        INPUT {
                            r#type: INPUT_KEYBOARD,
                            Anonymous: INPUT_0 {
                                ki: KEYBDINPUT {
                                    wVk: VIRTUAL_KEY(0),
                                    wScan: unit,
                                    dwFlags: KEYEVENTF_UNICODE | KEYEVENTF_KEYUP,
                                    time: 0,
                                    dwExtraInfo: 0,
                                },
                            },
                        },
                    ];
                    cred_sent = cred_sent.saturating_add(SendInput(
                        &pair,
                        std::mem::size_of::<INPUT>() as i32,
                    ));
                }
            }
            std::thread::sleep(Duration::from_millis(15));
        }

        std::thread::sleep(Duration::from_millis(100));
        cred_sent = cred_sent.saturating_add(send_vk(VK_RETURN));

        // 6. Restore original thread desktop & close handle cleanly BEFORE polling unlock result.
        desktop_guard.restore_now();

        if cred_sent == 0 {
            return Err(anyhow!(
                "SECURE_DESKTOP_PRIVILEGE_REQUIRED: SendInput delivered 0 events to Winlogon (requires QlinkHostService as LOCAL SYSTEM)"
            ));
        }

        // 7. Closed-loop verification: wait up to 4.5s for Windows 10/11 to leave lock state
        //    and switch back to `WinSta0\Default` (with UAC grace so a post-unlock secure desktop
        //    never causes a false wrong-password error while `!is_workstation_locked()` holds).
        verify_workstation_unlocked_with_desktop(
            Duration::from_millis(UNLOCK_VERIFY_TIMEOUT_MS),
            Duration::from_millis(UNLOCK_VERIFY_POLL_MS),
            Duration::from_millis(900),
            is_workstation_locked,
            is_input_desktop_default,
        )
    })();

    zeroize_u16_vec(&mut wide);
    res
}

#[cfg(not(windows))]
pub fn unlock_workstation_session(mut password: String) -> Result<()> {
    zeroize_string(&mut password);
    Ok(())
}

/// Real-time kill-switch check (no `OnceLock`) for Host Modern Standby power keepalive.
fn power_keepalive_disabled() -> bool {
    std::env::var("QLINK_DISABLE_POWER_KEEPALIVE")
        .ok()
        .is_some_and(|v| {
            let t = v.trim();
            t == "1" || t.eq_ignore_ascii_case("true") || t.eq_ignore_ascii_case("on")
        })
}

/// Spawns a permanent OS thread that keeps `qlink-host-win` awake and reachable across Windows
/// 10/11 Lock Screen & Modern Standby (S0ix) using `PowerCreateRequest`
/// (`PowerRequestExecutionRequired` + `PowerRequestSystemRequired`), `SetThreadExecutionState`,
/// and a hidden Win32 message window listening for `WM_POWERBROADCAST` & `WM_WTSSESSION_CHANGE`
/// to trigger instant Hub signaling reconnects on resume/unlock.
#[cfg(windows)]
pub fn spawn_host_power_keepalive() {
    if power_keepalive_disabled() {
        tracing::info!("Host power keepalive disabled via QLINK_DISABLE_POWER_KEEPALIVE");
        return;
    }
    let _ = std::thread::Builder::new()
        .name("qlink-power-keepalive".into())
        .spawn(|| {
            use windows::core::{PCWSTR, PWSTR};
            use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, WPARAM};
            use windows::Win32::System::LibraryLoader::GetModuleHandleW;
            use windows::Win32::System::Power::{
                PowerClearRequest, PowerCreateRequest, PowerRequestExecutionRequired,
                PowerRequestSystemRequired, PowerSetRequest, SetThreadExecutionState,
                ES_CONTINUOUS, ES_SYSTEM_REQUIRED,
            };
            use windows::Win32::System::RemoteDesktop::{
                WTSRegisterSessionNotification, WTSUnRegisterSessionNotification,
                NOTIFY_FOR_THIS_SESSION,
            };
            use windows::Win32::System::Threading::{
                POWER_REQUEST_CONTEXT_SIMPLE_STRING, REASON_CONTEXT, REASON_CONTEXT_0,
            };
            use windows::Win32::UI::WindowsAndMessaging::{
                CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW, GetMessageW,
                RegisterClassW, TranslateMessage, HWND_MESSAGE, MSG, PBT_APMRESUMEAUTOMATIC,
                PBT_APMRESUMESUSPEND, PBT_POWERSETTINGCHANGE, WM_POWERBROADCAST,
                WM_WTSSESSION_CHANGE, WNDCLASSW, WTS_SESSION_UNLOCK,
            };

            unsafe extern "system" fn power_wnd_proc(
                hwnd: HWND,
                msg: u32,
                wparam: WPARAM,
                lparam: LPARAM,
            ) -> LRESULT {
                match msg {
                    WM_POWERBROADCAST => {
                        let ev = wparam.0 as u32;
                        if ev == PBT_APMRESUMEAUTOMATIC
                            || ev == PBT_APMRESUMESUSPEND
                            || ev == PBT_POWERSETTINGCHANGE
                        {
                            if !power_keepalive_disabled() {
                                let _ = SetThreadExecutionState(ES_CONTINUOUS | ES_SYSTEM_REQUIRED);
                            }
                            tracing::info!(
                                power_event = ev,
                                "Host received WM_POWERBROADCAST wake/power event; notifying netmon for instant Hub reconnect"
                            );
                            qlink_net::netmon::notify_network_changed(
                                qlink_net::netmon::NetworkChangeSource::OsCallback,
                            );
                        }
                        LRESULT(1)
                    }
                    WM_WTSSESSION_CHANGE => {
                        let ev = wparam.0 as u32;
                        if ev == WTS_SESSION_UNLOCK {
                            tracing::info!(
                                "Host received WTS_SESSION_UNLOCK; triggering netmon connectivity refresh"
                            );
                            qlink_net::netmon::notify_network_changed(
                                qlink_net::netmon::NetworkChangeSource::OsCallback,
                            );
                        }
                        LRESULT(0)
                    }
                    _ => DefWindowProcW(hwnd, msg, wparam, lparam),
                }
            }

            unsafe {
                // 1. Classic thread execution state (held permanently on this dedicated OS thread).
                let _ = SetThreadExecutionState(ES_CONTINUOUS | ES_SYSTEM_REQUIRED);

                // 2. Modern Standby (S0ix) PowerRequest: prevents DAM from freezing Host on screen-off/lock.
                let mut reason_w: Vec<u16> = "Qlink Remote Host online keepalive\0"
                    .encode_utf16()
                    .collect();
                let ctx = REASON_CONTEXT {
                    Version: 0, // POWER_REQUEST_CONTEXT_VERSION
                    Flags: POWER_REQUEST_CONTEXT_SIMPLE_STRING,
                    Reason: REASON_CONTEXT_0 {
                        SimpleReasonString: PWSTR(reason_w.as_mut_ptr()),
                    },
                };
                let power_req = PowerCreateRequest(&ctx).ok();
                if let Some(req) = power_req {
                    let sys_ok = PowerSetRequest(req, PowerRequestSystemRequired).is_ok();
                    let exec_ok = PowerSetRequest(req, PowerRequestExecutionRequired).is_ok();
                    tracing::info!(
                        system_required = sys_ok,
                        execution_required = exec_ok,
                        "Host Modern Standby PowerRequest active"
                    );
                } else {
                    tracing::warn!("PowerCreateRequest unavailable; relying on SetThreadExecutionState");
                }

                // 3. Hidden message-only window to catch WM_POWERBROADCAST & WTS_SESSION_UNLOCK.
                let class_w: Vec<u16> = "QlinkHostPowerKeepAliveWnd\0".encode_utf16().collect();
                let hinst = GetModuleHandleW(None).unwrap_or_default();
                let wc = WNDCLASSW {
                    lpfnWndProc: Some(power_wnd_proc),
                    hInstance: hinst.into(),
                    lpszClassName: PCWSTR(class_w.as_ptr()),
                    ..Default::default()
                };
                let _ = RegisterClassW(&wc);
                let hwnd = CreateWindowExW(
                    Default::default(),
                    PCWSTR(class_w.as_ptr()),
                    PCWSTR::null(),
                    Default::default(),
                    0,
                    0,
                    0,
                    0,
                    HWND_MESSAGE,
                    None,
                    hinst,
                    None,
                )
                .ok();
                if let Some(h) = hwnd {
                    let wts_reg = WTSRegisterSessionNotification(h, NOTIFY_FOR_THIS_SESSION).is_ok();
                    let mut msg = MSG::default();
                    while GetMessageW(&mut msg, None, 0, 0).as_bool() {
                        let _ = TranslateMessage(&msg);
                        DispatchMessageW(&msg);
                    }
                    if wts_reg {
                        let _ = WTSUnRegisterSessionNotification(h);
                    }
                    let _ = DestroyWindow(h);
                } else {
                    // Fallback keepalive park so PowerRequest & ES_CONTINUOUS remain active.
                    loop {
                        std::thread::sleep(std::time::Duration::from_secs(60));
                    }
                }
                if let Some(req) = power_req {
                    let _ = PowerClearRequest(req, PowerRequestExecutionRequired);
                    let _ = PowerClearRequest(req, PowerRequestSystemRequired);
                    let _ = windows::Win32::Foundation::CloseHandle(req);
                }
                let _ = SetThreadExecutionState(ES_CONTINUOUS);
            }
        });
}

#[cfg(not(windows))]
pub fn spawn_host_power_keepalive() {}

/// Parses `"window:toggle_fullscreen:<nx>,<ny>"` (or `"window:toggle_fullscreen:cursor"`).
pub fn parse_fullscreen_window_arg(arg: &str) -> Option<(f32, f32)> {
    let rest = arg.trim().strip_prefix("window:toggle_fullscreen:")?.trim();
    if rest.eq_ignore_ascii_case("cursor") {
        return Some((-1.0, -1.0));
    }
    let (xs, ys) = rest.split_once(',')?;
    let x: f32 = xs.trim().parse().ok()?;
    let y: f32 = ys.trim().parse().ok()?;
    if !x.is_finite() || !y.is_finite() {
        return None;
    }
    if x < 0.0 && y < 0.0 {
        return Some((-1.0, -1.0));
    }
    Some((x.clamp(0.0, 1.0), y.clamp(0.0, 1.0)))
}

/// Authoritatively toggles maximize/fullscreen on the top-level window located at normalized
/// `(nx, ny)` inside `mon_rect` (uses live Win32 `GetCursorPos` when `nx < 0 || ny < 0`,
/// and falls back to current foreground window if hit-test misses).
/// - Standard desktop apps (Chrome/Edge/VS Code/Explorer/Office/WeChat): toggles `SW_MAXIMIZE` / `SW_RESTORE`.
/// - Borderless/exclusive fullscreen games without `WS_MAXIMIZEBOX | WS_THICKFRAME`: sends `Alt+Enter`.
#[cfg(windows)]
pub fn toggle_window_fullscreen_at(nx: f32, ny: f32, mon_rect: Option<(i32, i32, u32, u32)>) -> bool {
    use windows::Win32::Foundation::{HWND, POINT};
    use windows::Win32::UI::Input::KeyboardAndMouse::{
        SendInput, INPUT, INPUT_0, INPUT_KEYBOARD, KEYBDINPUT, KEYBD_EVENT_FLAGS, KEYEVENTF_KEYUP,
        VK_MENU, VK_RETURN,
    };
    use windows::Win32::UI::WindowsAndMessaging::{
        GetAncestor, GetClassNameW, GetCursorPos, GetForegroundWindow, GetSystemMetrics,
        GetWindowLongW, IsZoomed, SetForegroundWindow, ShowWindow, WindowFromPoint, GA_ROOT,
        GWL_STYLE, SM_CXSCREEN, SM_CYSCREEN, SW_MAXIMIZE, SW_RESTORE, WS_MAXIMIZEBOX,
        WS_THICKFRAME,
    };

    unsafe {
        let pt = if nx < 0.0 && ny < 0.0 {
            let mut cur = POINT::default();
            if GetCursorPos(&mut cur).is_ok() {
                cur
            } else {
                POINT { x: 0, y: 0 }
            }
        } else {
            let (mx, my, mw, mh) = mon_rect.unwrap_or_else(|| {
                let pw = GetSystemMetrics(SM_CXSCREEN).max(1) as u32;
                let ph = GetSystemMetrics(SM_CYSCREEN).max(1) as u32;
                (0, 0, pw, ph)
            });
            POINT {
                x: mx + (nx.clamp(0.0, 1.0) * mw.saturating_sub(1) as f32).round() as i32,
                y: my + (ny.clamp(0.0, 1.0) * mh.saturating_sub(1) as f32).round() as i32,
            }
        };

        let is_shell_surface = |hwnd: HWND| -> bool {
            if hwnd.0.is_null() {
                return true;
            }
            let mut cls = [0u16; 64];
            let n = GetClassNameW(hwnd, &mut cls) as usize;
            if n == 0 {
                return false;
            }
            let name = String::from_utf16_lossy(&cls[..n]);
            matches!(
                name.as_str(),
                "Progman" | "WorkerW" | "Shell_TrayWnd" | "Shell_SecondaryTrayWnd"
            )
        };

        let mut target = WindowFromPoint(pt);
        if !target.0.is_null() {
            let root = GetAncestor(target, GA_ROOT);
            if !root.0.is_null() {
                target = root;
            }
        }
        if is_shell_surface(target) {
            let fg = GetForegroundWindow();
            if is_shell_surface(fg) {
                return false;
            }
            target = fg;
        }

        let _ = SetForegroundWindow(target);
        let style = GetWindowLongW(target, GWL_STYLE) as u32;
        let is_resizable_desktop = (style & (WS_MAXIMIZEBOX.0 | WS_THICKFRAME.0)) != 0;
        if is_resizable_desktop {
            let cmd = if IsZoomed(target).as_bool() {
                SW_RESTORE
            } else {
                SW_MAXIMIZE
            };
            let _ = ShowWindow(target, cmd);
            return true;
        }

        // Borderless/exclusive game or console window without maximize/resize styles:
        // allow brief focus settle before sending hardware Alt+Enter toggle.
        std::thread::sleep(std::time::Duration::from_millis(35));
        let seq = [
            INPUT {
                r#type: INPUT_KEYBOARD,
                Anonymous: INPUT_0 {
                    ki: KEYBDINPUT {
                        wVk: VK_MENU,
                        wScan: 0x38,
                        dwFlags: KEYBD_EVENT_FLAGS(0),
                        time: 0,
                        dwExtraInfo: 0,
                    },
                },
            },
            INPUT {
                r#type: INPUT_KEYBOARD,
                Anonymous: INPUT_0 {
                    ki: KEYBDINPUT {
                        wVk: VK_RETURN,
                        wScan: 0x1C,
                        dwFlags: KEYBD_EVENT_FLAGS(0),
                        time: 0,
                        dwExtraInfo: 0,
                    },
                },
            },
            INPUT {
                r#type: INPUT_KEYBOARD,
                Anonymous: INPUT_0 {
                    ki: KEYBDINPUT {
                        wVk: VK_RETURN,
                        wScan: 0x1C,
                        dwFlags: KEYEVENTF_KEYUP,
                        time: 0,
                        dwExtraInfo: 0,
                    },
                },
            },
            INPUT {
                r#type: INPUT_KEYBOARD,
                Anonymous: INPUT_0 {
                    ki: KEYBDINPUT {
                        wVk: VK_MENU,
                        wScan: 0x38,
                        dwFlags: KEYEVENTF_KEYUP,
                        time: 0,
                        dwExtraInfo: 0,
                    },
                },
            },
        ];
        SendInput(&seq, std::mem::size_of::<INPUT>() as i32) > 0
    }
}

#[cfg(not(windows))]
pub fn toggle_window_fullscreen_at(_nx: f32, _ny: f32, _mon_rect: Option<(i32, i32, u32, u32)>) -> bool {
    false
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resolution_parser_enforces_safe_bounds() {
        assert_eq!(parse_resolution_arg("1920x1080").unwrap(), (0, 1920, 1080));
        assert_eq!(parse_resolution_arg("1:2560x1440").unwrap(), (1, 2560, 1440));
        assert_eq!(parse_resolution_arg("0,3840,2160").unwrap(), (0, 3840, 2160));
        assert!(parse_resolution_arg("100x100").is_err());
        assert!(parse_resolution_arg("99999x1080").is_err());
        assert!(parse_resolution_arg("bad").is_err());
    }

    #[test]
    fn launch_target_blocks_shell_injection() {
        assert!(validate_launch_target(r"C:\Windows\notepad.exe").is_ok());
        assert!(validate_launch_target(r"C:\ProgramData\Microsoft\Windows\Start Menu\Programs\Google Chrome.lnk").is_ok());
        assert!(validate_launch_target("calc.exe").is_ok());
        assert!(validate_launch_target("ms-settings:").is_ok());
        assert!(validate_launch_target("calc.exe & whoami").is_err());
        assert!(validate_launch_target("cmd.exe; del /f").is_err());
        assert!(validate_launch_target("foo|bar").is_err());
        assert!(validate_launch_target("").is_err());
    }

    #[test]
    fn virtual_display_detector_recognizes_super_display_drivers() {
        assert!(detect_virtual_display("IddSampleDriver Indirect Display"));
        assert!(detect_virtual_display("Parsec Virtual Display Adapter"));
        assert!(!detect_virtual_display("NVIDIA GeForce RTX 4090"));
    }

    #[test]
    fn zeroize_string_clears_secret_bytes() {
        let mut s = String::from("SuperSecretPin123!");
        zeroize_string(&mut s);
        assert!(s.is_empty());
        // Smoke-check lock detection does not panic on current desktop.
        let _ = is_workstation_locked();
    }

    #[test]
    fn fullscreen_window_arg_parser_clamps_valid_coords_and_rejects_malformed() {
        assert_eq!(
            parse_fullscreen_window_arg("window:toggle_fullscreen:0.5000,0.2500"),
            Some((0.5, 0.25))
        );
        assert_eq!(
            parse_fullscreen_window_arg("window:toggle_fullscreen:1.5,-0.2"),
            Some((1.0, 0.0))
        );
        assert_eq!(
            parse_fullscreen_window_arg("window:toggle_fullscreen:-1.0,-1.0"),
            Some((-1.0, -1.0))
        );
        assert_eq!(
            parse_fullscreen_window_arg("window:toggle_fullscreen:cursor"),
            Some((-1.0, -1.0))
        );
        assert_eq!(parse_fullscreen_window_arg("window:toggle_fullscreen:nan,0.5"), None);
        assert_eq!(parse_fullscreen_window_arg("quality:fps=60"), None);
    }

    #[test]
    fn c1_6_unlock_closed_loop_verifier_enforces_4500ms_budget_and_error_code() {
        assert_eq!(UNLOCK_VERIFY_TIMEOUT_MS, 4_500);
        assert_eq!(UNLOCK_VERIFY_POLL_MS, 150);

        // Transitions to unlocked on 3rd probe -> returns Ok(())
        let mut polls = 0u32;
        let ok = verify_workstation_unlocked_loop(
            std::time::Duration::from_millis(100),
            std::time::Duration::from_millis(5),
            || {
                polls += 1;
                polls >= 3
            },
        );
        assert!(ok.is_ok(), "expected unlock verification to succeed once desktop returns to Default");
        assert_eq!(polls, 3);

        // Remains locked past timeout -> returns exact UNLOCK_STILL_LOCKED error code
        let err = verify_workstation_unlocked_loop(
            std::time::Duration::from_millis(25),
            std::time::Duration::from_millis(5),
            || false,
        )
        .expect_err("still-locked probe must fail with UNLOCK_STILL_LOCKED");
        assert!(
            err.to_string().contains("UNLOCK_STILL_LOCKED"),
            "error must preserve UNLOCK_STILL_LOCKED prefix, got: {err}"
        );

        // Post-unlock UAC desktop switch: !is_locked() holds while desktop stays non-Default -> Ok(())
        let uac_ok = verify_workstation_unlocked_with_desktop(
            std::time::Duration::from_millis(80),
            std::time::Duration::from_millis(5),
            std::time::Duration::from_millis(15),
            || false,
            || false,
        );
        assert!(
            uac_ok.is_ok(),
            "sustained !is_workstation_locked() during post-unlock UAC must not falsely fail"
        );
    }
}
