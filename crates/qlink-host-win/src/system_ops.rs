//! Modular Windows Host System Operations:
//! - Multi-display enumeration (physical displays + automatic Virtual/Super Display detection)
//! - Safe dynamic resolution switching with strict bounds checking
//! - Monitor power-off (SC_MONITORPOWER), Task Manager, Reboot, Shutdown
//! - Safe quick-launch application execution with shell-injection guard

use anyhow::{anyhow, bail, Result};
use serde::{Deserialize, Serialize};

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
pub fn enumerate_displays() -> Vec<DisplayDescriptor> {
    use windows::core::PCWSTR;
    use windows::Win32::Graphics::Gdi::{
        EnumDisplayDevicesW, EnumDisplaySettingsW, DEVMODEW, DISPLAY_DEVICEW,
        DISPLAY_DEVICE_ACTIVE, DISPLAY_DEVICE_PRIMARY_DEVICE, ENUM_CURRENT_SETTINGS,
    };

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
        let is_virtual = detect_virtual_display(&adapter_str);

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
        });
    }
    result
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
    }]
}

#[cfg(windows)]
pub fn apply_display_resolution(display_index: u32, width: u32, height: u32) -> Result<()> {
    use windows::core::PCWSTR;
    use windows::Win32::Graphics::Gdi::{
        ChangeDisplaySettingsExW, EnumDisplaySettingsW, CDS_UPDATEREGISTRY, DEVMODEW,
        DISP_CHANGE_SUCCESSFUL, DM_PELSHEIGHT, DM_PELSWIDTH, ENUM_CURRENT_SETTINGS,
    };

    validate_wh(width, height)?;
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
    let mut dm = DEVMODEW {
        dmSize: std::mem::size_of::<DEVMODEW>() as u16,
        ..Default::default()
    };
    let ok = unsafe {
        EnumDisplaySettingsW(PCWSTR(dev_wide.as_ptr()), ENUM_CURRENT_SETTINGS, &mut dm).as_bool()
    };
    if !ok {
        bail!("EnumDisplaySettingsW failed for {}", target.device_name);
    }
    dm.dmPelsWidth = width;
    dm.dmPelsHeight = height;
    dm.dmFields = DM_PELSWIDTH | DM_PELSHEIGHT;

    let rc = unsafe {
        ChangeDisplaySettingsExW(
            PCWSTR(dev_wide.as_ptr()),
            Some(&dm),
            None,
            CDS_UPDATEREGISTRY,
            None,
        )
    };
    if rc != DISP_CHANGE_SUCCESSFUL {
        bail!("ChangeDisplaySettingsExW returned status {}", rc.0);
    }
    Ok(())
}

#[cfg(not(windows))]
pub fn apply_display_resolution(_display_index: u32, width: u32, height: u32) -> Result<()> {
    validate_wh(width, height)?;
    Ok(())
}

#[cfg(windows)]
pub fn restore_display_resolution(display_index: u32) -> Result<()> {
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
    Ok(())
}

#[cfg(not(windows))]
pub fn restore_display_resolution(_display_index: u32) -> Result<()> {
    Ok(())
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
        // URI schemes like `ms-settings:` cannot be started directly via CreateProcess;
        // launch them cleanly through `explorer.exe` with the URI as a single argv argument.
        if clean.to_ascii_lowercase().starts_with("ms-") && clean.contains(':') {
            std::process::Command::new("explorer.exe")
                .arg(&clean)
                .spawn()?;
        } else {
            std::process::Command::new(&clean).spawn()?;
        }
    }
    #[cfg(not(windows))]
    let _ = clean;
    Ok(())
}

/// Triggers the Windows Secure Attention Sequence (Ctrl+Alt+Del) via `sas.dll!SendSAS(FALSE)`.
/// Note: Windows kernel requires either running as a Windows Service (SYSTEM) or UIAccess +
/// `SoftwareSASGeneration` group policy; returns `Ok(true)` if `SendSAS` was invoked.
pub fn send_ctrl_alt_del() -> bool {
    #[cfg(windows)]
    unsafe {
        use windows::core::{s, w};
        use windows::Win32::System::LibraryLoader::{GetProcAddress, LoadLibraryW};
        let Ok(hmod) = LoadLibraryW(w!("sas.dll")) else {
            return false;
        };
        if let Some(proc) = GetProcAddress(hmod, s!("SendSAS")) {
            let send_sas: unsafe extern "system" fn(windows::Win32::Foundation::BOOL) =
                std::mem::transmute(proc);
            send_sas(windows::Win32::Foundation::BOOL(0)); // AsUser = FALSE (service/elevated)
            send_sas(windows::Win32::Foundation::BOOL(1)); // AsUser = TRUE (interactive UIAccess)
            return true;
        }
        false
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
}
