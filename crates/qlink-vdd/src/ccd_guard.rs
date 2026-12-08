//! Windows CCD (`QueryDisplayConfig` / `SetDisplayConfig`) Topology Guard & Monitor UID Engine.
//!
//! Responsibilities:
//! 1. Compute stable `monitor_uid` (`"{luid_hi:08x}:{luid_lo:08x}:{target_id}"`) for every
//!    active display so display hot-plug never scrambles target selection.
//! 2. Enter Solo Virtual Mode (Hardware Privacy Screen): snapshot all physical display paths
//!    to memory + disk (`display_topology_backup.json`), verify the target virtual display is
//!    already active, then logically disconnect physical outputs WITHOUT writing to the
//!    persistent Windows display database (no `SDC_SAVE_TO_DATABASE`).
//! 3. Restore physical displays strictly BEFORE unplugging any virtual monitor ("先亮后拔"),
//!    and automatically recover stale crash snapshots on host startup.

use anyhow::{anyhow, bail, Result};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Mutex;

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct CcdDisplayEntry {
    pub monitor_uid: String,
    pub gdi_device_name: String,
    pub friendly_name: String,
    pub adapter_luid_low: u32,
    pub adapter_luid_high: i32,
    pub source_id: u32,
    pub target_id: u32,
    pub is_active: bool,
    pub is_virtual_hint: bool,
    pub is_qlink_vdd: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SavedTopologyBackup {
    pub saved_at_unix_ms: u64,
    pub active_physical_uids: Vec<String>,
    /// Serialized raw CCD path/mode counts & path descriptors for deterministic restore.
    pub saved_paths: Vec<SavedPathSpec>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct SavedPathSpec {
    pub monitor_uid: String,
    pub adapter_luid_low: u32,
    pub adapter_luid_high: i32,
    pub source_id: u32,
    pub target_id: u32,
    pub pos_x: i32,
    pub pos_y: i32,
    pub width: u32,
    pub height: u32,
}

pub fn format_monitor_uid(luid_high: i32, luid_low: u32, target_id: u32) -> String {
    format!("{:08x}:{:08x}:{:x}", luid_high as u32, luid_low, target_id)
}

pub fn is_qlink_vdd_name(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    lower.contains("qlink") && (lower.contains("super") || lower.contains("virtual") || lower.contains("vdd") || lower.contains("display"))
}

pub fn is_virtual_name_hint(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    lower.contains("virtual")
        || lower.contains("idd")
        || lower.contains("parsec")
        || lower.contains("super")
        || lower.contains("dummy")
        || lower.contains("qlink")
        || lower.contains("indirect display")
        || lower.contains("sudovda")
}

/// Crash-safe CCD topology guard supporting Solo Virtual Mode & disk-backed self-healing.
pub struct CcdTopologyGuard {
    backup_path: PathBuf,
    in_memory_backup: Mutex<Option<SavedTopologyBackup>>,
    solo_active: Mutex<bool>,
}

impl Default for CcdTopologyGuard {
    fn default() -> Self {
        Self::new(default_backup_path())
    }
}

pub fn default_backup_path() -> PathBuf {
    // Prefer ProgramData when writable (SYSTEM service / elevated), fall back to user local data dir.
    #[cfg(windows)]
    {
        if let Ok(pd) = std::env::var("ProgramData") {
            let dir = PathBuf::from(pd).join("Qlink").join("secure");
            if std::fs::create_dir_all(&dir).is_ok() {
                harden_ccd_path(&dir, true);
                let probe = dir.join(".vdd_write_probe");
                if std::fs::write(&probe, b"ok").is_ok() {
                    let _ = std::fs::remove_file(&probe);
                    return dir.join("display_topology_backup.json");
                }
            }
        }
    }
    if let Some(proj) = directories::ProjectDirs::from("io", "qlink", "Qlink") {
        let dir = proj.data_local_dir();
        let _ = std::fs::create_dir_all(dir);
        return dir.join("display_topology_backup.json");
    }
    std::env::temp_dir().join("qlink_display_topology_backup.json")
}

fn is_qlink_secure_dir(dir: &std::path::Path) -> bool {
    let lower = dir.to_string_lossy().to_ascii_lowercase();
    lower.contains("\\qlink\\secure") || lower.contains("/qlink/secure")
}

#[cfg(windows)]
fn is_ccd_elevated() -> bool {
    use std::ffi::c_void;
    #[repr(C)]
    struct TokenElevation {
        token_is_elevated: u32,
    }
    #[link(name = "kernel32")]
    extern "system" {
        fn GetCurrentProcess() -> *mut c_void;
        fn CloseHandle(h: *mut c_void) -> i32;
    }
    #[link(name = "advapi32")]
    extern "system" {
        fn OpenProcessToken(proc_h: *mut c_void, access: u32, tok: *mut *mut c_void) -> i32;
        fn GetTokenInformation(
            tok: *mut c_void,
            class: u32,
            info: *mut c_void,
            len: u32,
            ret_len: *mut u32,
        ) -> i32;
    }
    let mut tok: *mut c_void = std::ptr::null_mut();
    if unsafe { OpenProcessToken(GetCurrentProcess(), 0x0008, &mut tok) } == 0 || tok.is_null() {
        return false;
    }
    let mut elev = TokenElevation { token_is_elevated: 0 };
    let mut ret_len = 0u32;
    let ok = unsafe {
        GetTokenInformation(
            tok,
            20,
            (&mut elev as *mut TokenElevation).cast(),
            std::mem::size_of::<TokenElevation>() as u32,
            &mut ret_len,
        )
    };
    unsafe { CloseHandle(tok); }
    ok != 0 && elev.token_is_elevated != 0
}

#[cfg(windows)]
fn harden_ccd_path(path: &std::path::Path, is_dir: bool) {
    use std::os::windows::process::CommandExt;
    if !is_ccd_elevated() {
        return;
    }
    if is_dir && !is_qlink_secure_dir(path) {
        return;
    }
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    let sys_grant = if is_dir { "*S-1-5-18:(OI)(CI)F" } else { "*S-1-5-18:F" };
    let adm_grant = if is_dir { "*S-1-5-32-544:(OI)(CI)F" } else { "*S-1-5-32-544:F" };
    let _ = std::process::Command::new("icacls")
        .creation_flags(CREATE_NO_WINDOW)
        .arg(path)
        .args(["/inheritance:r", "/grant:r", sys_grant, "/grant:r", adm_grant, "/Q"])
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status();
}

#[cfg(not(windows))]
fn harden_ccd_path(_path: &std::path::Path, _is_dir: bool) {}

impl CcdTopologyGuard {
    pub fn new(backup_path: PathBuf) -> Self {
        Self {
            backup_path,
            in_memory_backup: Mutex::new(None),
            solo_active: Mutex::new(false),
        }
    }

    pub fn backup_path(&self) -> &PathBuf {
        &self.backup_path
    }

    pub fn is_solo_active(&self) -> bool {
        self.solo_active.lock().map(|g| *g).unwrap_or(false)
    }

    pub fn write_backup_to_disk(&self, backup: &SavedTopologyBackup) -> Result<()> {
        if let Some(parent) = self.backup_path.parent() {
            let _ = std::fs::create_dir_all(parent);
            if is_qlink_secure_dir(parent) {
                harden_ccd_path(parent, true);
            }
        }
        let tmp = self.backup_path.with_extension("json.tmp");
        let bytes = serde_json::to_vec_pretty(backup)?;
        std::fs::write(&tmp, bytes)?;
        std::fs::rename(&tmp, &self.backup_path)?;
        if self.backup_path.parent().is_some_and(is_qlink_secure_dir) {
            harden_ccd_path(&self.backup_path, false);
        }
        Ok(())
    }

    pub fn read_backup_from_disk(&self) -> Option<SavedTopologyBackup> {
        let data = std::fs::read(&self.backup_path).ok()?;
        serde_json::from_slice(&data).ok()
    }

    pub fn clear_backup_file(&self) {
        let _ = std::fs::remove_file(&self.backup_path);
    }

    /// Startup self-healing: if a stale topology snapshot exists from an unclean crash/power-loss,
    /// immediately restore physical displays and remove the stale backup file.
    pub fn recover_stale_backup_on_startup(&self) -> bool {
        let Some(backup) = self.read_backup_from_disk() else {
            return false;
        };
        tracing::warn!(
            saved_paths = backup.saved_paths.len(),
            path = %self.backup_path.display(),
            "Found stale solo-display topology backup from previous crash; restoring physical displays"
        );
        if let Ok(mut g) = self.in_memory_backup.lock() {
            *g = Some(backup);
        }
        let _ = self.restore_physical_displays();
        true
    }

    /// Saves physical display snapshot and switches Windows topology to Solo Virtual Display.
    /// Safety invariant: `virtual_monitor_uid` MUST already be Active before physical outputs
    /// are logically disconnected.
    pub fn enter_solo_mode(&self, virtual_monitor_uid: &str) -> Result<()> {
        if virtual_monitor_uid.trim().is_empty() {
            bail!("virtual_monitor_uid cannot be empty for solo mode");
        }
        #[cfg(windows)]
        {
            win_ccd::enter_solo_mode_win(self, virtual_monitor_uid)
        }
        #[cfg(not(windows))]
        {
            let backup = SavedTopologyBackup {
                saved_at_unix_ms: now_unix_ms(),
                active_physical_uids: vec!["mock-physical-0".into()],
                saved_paths: Vec::new(),
            };
            if let Ok(mut g) = self.in_memory_backup.lock() {
                if g.is_none() {
                    let _ = self.write_backup_to_disk(&backup);
                    *g = Some(backup);
                }
            }
            if let Ok(mut s) = self.solo_active.lock() {
                *s = true;
            }
            Ok(())
        }
    }

    /// Restores physical displays strictly BEFORE any virtual display is unplugged ("先亮后拔").
    pub fn restore_physical_displays(&self) -> Result<()> {
        let backup = self
            .in_memory_backup
            .lock()
            .ok()
            .and_then(|mut g| g.take())
            .or_else(|| self.read_backup_from_disk());

        #[cfg(windows)]
        let res = win_ccd::restore_physical_displays_win(backup.as_ref());
        #[cfg(not(windows))]
        let res: Result<()> = {
            let _ = backup;
            Ok(())
        };

        if let Ok(mut s) = self.solo_active.lock() {
            *s = false;
        }
        self.clear_backup_file();
        res
    }
}

/// Queries all active CCD display entries keyed by GDI device name (`\\.\DISPLAY1`, ...).
pub fn query_active_ccd_by_gdi_name() -> HashMap<String, CcdDisplayEntry> {
    query_ccd_displays(true)
        .into_iter()
        .filter(|e| !e.gdi_device_name.is_empty())
        .map(|e| (e.gdi_device_name.clone(), e))
        .collect()
}

/// Enumerates Windows CCD displays (`active_only = true` for `QDC_ONLY_ACTIVE_PATHS`).
pub fn query_ccd_displays(active_only: bool) -> Vec<CcdDisplayEntry> {
    #[cfg(windows)]
    {
        win_ccd::query_ccd_displays_win(active_only)
    }
    #[cfg(not(windows))]
    {
        let _ = active_only;
        Vec::new()
    }
}

/// Sets Windows per-monitor DPI scaling (`100`..=`350`) for a display by `monitor_uid`.
/// Uses the official undocumented-but-stable `DISPLAYCONFIG_DEVICE_INFO_SET_DPI_SCALE` (-4)
/// relative-index API safely bounded to valid Windows steps.
pub fn set_monitor_dpi_scale(monitor_uid: &str, scale_pct: u32) -> Result<()> {
    #[cfg(windows)]
    {
        win_ccd::set_monitor_dpi_scale_win(monitor_uid, scale_pct)
    }
    #[cfg(not(windows))]
    {
        let _ = (monitor_uid, scale_pct);
        Ok(())
    }
}

fn now_unix_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

#[cfg(windows)]
mod win_ccd {
    use super::*;
    use windows::Win32::Devices::Display::{
        DisplayConfigGetDeviceInfo, DisplayConfigSetDeviceInfo, GetDisplayConfigBufferSizes,
        QueryDisplayConfig, SetDisplayConfig, DISPLAYCONFIG_DEVICE_INFO_GET_SOURCE_NAME,
        DISPLAYCONFIG_DEVICE_INFO_GET_TARGET_NAME, DISPLAYCONFIG_DEVICE_INFO_HEADER,
        DISPLAYCONFIG_DEVICE_INFO_TYPE, DISPLAYCONFIG_MODE_INFO,
        DISPLAYCONFIG_MODE_INFO_TYPE_SOURCE, DISPLAYCONFIG_PATH_INFO,
        DISPLAYCONFIG_SOURCE_DEVICE_NAME, DISPLAYCONFIG_TARGET_DEVICE_NAME, QDC_ALL_PATHS,
        QDC_ONLY_ACTIVE_PATHS, SDC_ALLOW_CHANGES, SDC_APPLY, SDC_TOPOLOGY_EXTEND,
        SDC_USE_SUPPLIED_DISPLAY_CONFIG,
    };
    use windows::Win32::Foundation::{ERROR_SUCCESS, LUID};

    const DISPLAYCONFIG_PATH_ACTIVE: u32 = 0x0000_0001;

    fn utf16_slice_to_string(buf: &[u16]) -> String {
        let end = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
        String::from_utf16_lossy(&buf[..end])
    }

    fn fetch_raw_ccd(active_only: bool) -> Result<(Vec<DISPLAYCONFIG_PATH_INFO>, Vec<DISPLAYCONFIG_MODE_INFO>)> {
        let flags = if active_only {
            QDC_ONLY_ACTIVE_PATHS
        } else {
            QDC_ALL_PATHS
        };
        let mut path_count = 0u32;
        let mut mode_count = 0u32;
        let rc = unsafe { GetDisplayConfigBufferSizes(flags, &mut path_count, &mut mode_count) };
        if rc != ERROR_SUCCESS {
            bail!("GetDisplayConfigBufferSizes failed: {:?}", rc);
        }
        let mut paths = vec![DISPLAYCONFIG_PATH_INFO::default(); path_count as usize];
        let mut modes = vec![DISPLAYCONFIG_MODE_INFO::default(); mode_count as usize];
        let rc = unsafe {
            QueryDisplayConfig(
                flags,
                &mut path_count,
                paths.as_mut_ptr(),
                &mut mode_count,
                modes.as_mut_ptr(),
                None,
            )
        };
        if rc != ERROR_SUCCESS {
            bail!("QueryDisplayConfig failed: {:?}", rc);
        }
        paths.truncate(path_count as usize);
        modes.truncate(mode_count as usize);
        Ok((paths, modes))
    }

    fn get_source_gdi_name(adapter_id: LUID, source_id: u32) -> String {
        let mut req = DISPLAYCONFIG_SOURCE_DEVICE_NAME {
            header: DISPLAYCONFIG_DEVICE_INFO_HEADER {
                r#type: DISPLAYCONFIG_DEVICE_INFO_GET_SOURCE_NAME,
                size: std::mem::size_of::<DISPLAYCONFIG_SOURCE_DEVICE_NAME>() as u32,
                adapterId: adapter_id,
                id: source_id,
            },
            viewGdiDeviceName: [0; 32],
        };
        let rc = unsafe { DisplayConfigGetDeviceInfo(&mut req.header) };
        if rc == 0 {
            utf16_slice_to_string(&req.viewGdiDeviceName)
        } else {
            String::new()
        }
    }

    fn get_target_friendly_name(adapter_id: LUID, target_id: u32) -> (String, String) {
        let mut req = DISPLAYCONFIG_TARGET_DEVICE_NAME::default();
        req.header = DISPLAYCONFIG_DEVICE_INFO_HEADER {
            r#type: DISPLAYCONFIG_DEVICE_INFO_GET_TARGET_NAME,
            size: std::mem::size_of::<DISPLAYCONFIG_TARGET_DEVICE_NAME>() as u32,
            adapterId: adapter_id,
            id: target_id,
        };
        let rc = unsafe { DisplayConfigGetDeviceInfo(&mut req.header) };
        if rc == 0 {
            let friendly = utf16_slice_to_string(&req.monitorFriendlyDeviceName);
            let dev_path = utf16_slice_to_string(&req.monitorDevicePath);
            (friendly, dev_path)
        } else {
            (String::new(), String::new())
        }
    }

    pub(super) fn query_ccd_displays_win(active_only: bool) -> Vec<CcdDisplayEntry> {
        let Ok((paths, _modes)) = fetch_raw_ccd(active_only) else {
            return Vec::new();
        };
        let mut out = Vec::with_capacity(paths.len());
        let mut seen = std::collections::HashSet::new();
        for p in &paths {
            let is_active = (p.flags & DISPLAYCONFIG_PATH_ACTIVE) != 0;
            if active_only && !is_active {
                continue;
            }
            let uid = format_monitor_uid(
                p.targetInfo.adapterId.HighPart,
                p.targetInfo.adapterId.LowPart,
                p.targetInfo.id,
            );
            if !seen.insert(uid.clone()) {
                continue;
            }
            let gdi_name = get_source_gdi_name(p.sourceInfo.adapterId, p.sourceInfo.id);
            let (friendly, dev_path) =
                get_target_friendly_name(p.targetInfo.adapterId, p.targetInfo.id);
            let combined = format!("{friendly} {dev_path}");
            out.push(CcdDisplayEntry {
                monitor_uid: uid,
                gdi_device_name: gdi_name,
                friendly_name: friendly,
                adapter_luid_low: p.targetInfo.adapterId.LowPart,
                adapter_luid_high: p.targetInfo.adapterId.HighPart,
                source_id: p.sourceInfo.id,
                target_id: p.targetInfo.id,
                is_active,
                is_virtual_hint: is_virtual_name_hint(&combined),
                is_qlink_vdd: is_qlink_vdd_name(&combined),
            });
        }
        out
    }

    pub(super) fn enter_solo_mode_win(
        guard: &CcdTopologyGuard,
        virtual_monitor_uid: &str,
    ) -> Result<()> {
        let (active_paths, active_modes) = fetch_raw_ccd(true)?;

        // Safety gate: verify the target virtual monitor is ALREADY active before touching physical outputs.
        let mut target_virtual_path: Option<DISPLAYCONFIG_PATH_INFO> = None;
        let mut physical_specs: Vec<SavedPathSpec> = Vec::new();
        let mut physical_uids: Vec<String> = Vec::new();

        for p in &active_paths {
            let uid = format_monitor_uid(
                p.targetInfo.adapterId.HighPart,
                p.targetInfo.adapterId.LowPart,
                p.targetInfo.id,
            );
            if uid == virtual_monitor_uid {
                target_virtual_path = Some(*p);
            } else {
                let (pos_x, pos_y, width, height) = active_modes
                    .iter()
                    .find(|m| {
                        m.infoType == DISPLAYCONFIG_MODE_INFO_TYPE_SOURCE
                            && m.adapterId.LowPart == p.sourceInfo.adapterId.LowPart
                            && m.adapterId.HighPart == p.sourceInfo.adapterId.HighPart
                            && m.id == p.sourceInfo.id
                    })
                    .map(|m| unsafe {
                        let s = m.Anonymous.sourceMode;
                        (s.position.x, s.position.y, s.width, s.height)
                    })
                    .unwrap_or((0, 0, 1920, 1080));
                physical_uids.push(uid.clone());
                physical_specs.push(SavedPathSpec {
                    monitor_uid: uid,
                    adapter_luid_low: p.targetInfo.adapterId.LowPart,
                    adapter_luid_high: p.targetInfo.adapterId.HighPart,
                    source_id: p.sourceInfo.id,
                    target_id: p.targetInfo.id,
                    pos_x,
                    pos_y,
                    width,
                    height,
                });
            }
        }

        let Some(mut vpath) = target_virtual_path else {
            bail!(
                "solo mode aborted: virtual monitor '{virtual_monitor_uid}' is not active in CCD"
            );
        };

        // If no physical monitors are active (already headless/solo), nothing to disconnect.
        if physical_specs.is_empty() {
            if let Ok(mut s) = guard.solo_active.lock() {
                *s = true;
            }
            return Ok(());
        }

        // Persist topology snapshot BEFORE mutating SetDisplayConfig.
        let backup = SavedTopologyBackup {
            saved_at_unix_ms: now_unix_ms(),
            active_physical_uids: physical_uids,
            saved_paths: physical_specs,
        };
        if let Ok(mut g) = guard.in_memory_backup.lock() {
            if g.is_none() {
                guard.write_backup_to_disk(&backup)?;
                *g = Some(backup);
            }
        }

        // Build solo path: keep only the virtual monitor active, reset its source origin to (0,0)
        // so it cleanly becomes the sole primary display without stale mode indices.
        vpath.flags |= DISPLAYCONFIG_PATH_ACTIVE;
        vpath.sourceInfo.Anonymous.modeInfoIdx = 0xFFFF_FFFF;
        vpath.targetInfo.Anonymous.modeInfoIdx = 0xFFFF_FFFF;

        let solo_paths = [vpath];
        // CRITICAL: Never pass SDC_SAVE_TO_DATABASE so Windows registry topology stays untouched!
        let rc = unsafe {
            SetDisplayConfig(
                Some(&solo_paths),
                None,
                SDC_APPLY | SDC_USE_SUPPLIED_DISPLAY_CONFIG | SDC_ALLOW_CHANGES,
            )
        };
        if rc != 0 {
            bail!("SetDisplayConfig(solo virtual) failed with error code {rc}");
        }
        if let Ok(mut s) = guard.solo_active.lock() {
            *s = true;
        }
        tracing::info!(
            virtual_uid = %virtual_monitor_uid,
            "Entered Solo Virtual Display (Hardware Privacy) mode cleanly"
        );
        Ok(())
    }

    pub(super) fn restore_physical_displays_win(backup: Option<&SavedTopologyBackup>) -> Result<()> {
        if let Some(bk) = backup {
            if !bk.saved_paths.is_empty() {
                if let Ok((all_paths, _all_modes)) = fetch_raw_ccd(false) {
                    let mut restore_paths: Vec<DISPLAYCONFIG_PATH_INFO> = Vec::new();
                    for spec in &bk.saved_paths {
                        if let Some(found) = all_paths.iter().find(|p| {
                            p.targetInfo.adapterId.LowPart == spec.adapter_luid_low
                                && p.targetInfo.adapterId.HighPart == spec.adapter_luid_high
                                && p.targetInfo.id == spec.target_id
                                && p.targetInfo.targetAvailable.as_bool()
                        }) {
                            let mut p = *found;
                            p.flags |= DISPLAYCONFIG_PATH_ACTIVE;
                            p.sourceInfo.Anonymous.modeInfoIdx = 0xFFFF_FFFF;
                            p.targetInfo.Anonymous.modeInfoIdx = 0xFFFF_FFFF;
                            restore_paths.push(p);
                        }
                    }
                    if !restore_paths.is_empty() {
                        let rc = unsafe {
                            SetDisplayConfig(
                                Some(&restore_paths),
                                None,
                                SDC_APPLY | SDC_USE_SUPPLIED_DISPLAY_CONFIG | SDC_ALLOW_CHANGES,
                            )
                        };
                        if rc == 0 {
                            tracing::info!(
                                restored = restore_paths.len(),
                                "Restored physical display topology from CCD snapshot"
                            );
                            return Ok(());
                        }
                        tracing::warn!(
                            rc,
                            "Snapshot SetDisplayConfig failed; falling back to SDC_TOPOLOGY_EXTEND"
                        );
                    }
                }
            }
        }

        // Guaranteed fallback: ask Windows CCD to extend across all connected physical monitors.
        let rc = unsafe { SetDisplayConfig(None, None, SDC_APPLY | SDC_TOPOLOGY_EXTEND | SDC_ALLOW_CHANGES) };
        if rc != 0 {
            return Err(anyhow!(
                "SetDisplayConfig(SDC_TOPOLOGY_EXTEND fallback) returned {rc}"
            ));
        }
        Ok(())
    }

    #[repr(C)]
    struct DisplayConfigGetDpiScale {
        header: DISPLAYCONFIG_DEVICE_INFO_HEADER,
        min_scale_rel: i32,
        cur_scale_rel: i32,
        max_scale_rel: i32,
    }

    #[repr(C)]
    struct DisplayConfigSetDpiScale {
        header: DISPLAYCONFIG_DEVICE_INFO_HEADER,
        scale_rel: i32,
    }

    pub(super) fn set_monitor_dpi_scale_win(monitor_uid: &str, scale_pct: u32) -> Result<()> {
        const STEPS: [u32; 12] = [100, 125, 150, 175, 200, 225, 250, 300, 350, 400, 450, 500];
        let entries = query_ccd_displays_win(true);
        let entry = entries
            .into_iter()
            .find(|e| e.monitor_uid == monitor_uid)
            .ok_or_else(|| anyhow!("monitor '{monitor_uid}' not found for DPI scaling"))?;
        let adapter_id = LUID {
            LowPart: entry.adapter_luid_low,
            HighPart: entry.adapter_luid_high,
        };
        let mut get_req = DisplayConfigGetDpiScale {
            header: DISPLAYCONFIG_DEVICE_INFO_HEADER {
                r#type: DISPLAYCONFIG_DEVICE_INFO_TYPE(-3),
                size: std::mem::size_of::<DisplayConfigGetDpiScale>() as u32,
                adapterId: adapter_id,
                id: entry.source_id,
            },
            min_scale_rel: 0,
            cur_scale_rel: 0,
            max_scale_rel: 0,
        };
        let rc = unsafe { DisplayConfigGetDeviceInfo(&mut get_req.header) };
        if rc != 0 {
            bail!("DisplayConfigGetDeviceInfo(GET_DPI_SCALE) failed: {rc}");
        }
        // `min_scale_rel` is the negative offset of 100% relative to Windows' recommended scale.
        let rec_idx = (-get_req.min_scale_rel).clamp(0, (STEPS.len() - 1) as i32) as usize;
        let target_idx = STEPS
            .iter()
            .enumerate()
            .min_by_key(|(_, &s)| s.abs_diff(scale_pct))
            .map(|(i, _)| i)
            .unwrap_or(0);
        let rel = (target_idx as i32 - rec_idx as i32)
            .clamp(get_req.min_scale_rel, get_req.max_scale_rel);
        let mut set_req = DisplayConfigSetDpiScale {
            header: DISPLAYCONFIG_DEVICE_INFO_HEADER {
                r#type: DISPLAYCONFIG_DEVICE_INFO_TYPE(-4),
                size: std::mem::size_of::<DisplayConfigSetDpiScale>() as u32,
                adapterId: adapter_id,
                id: entry.source_id,
            },
            scale_rel: rel,
        };
        let rc = unsafe { DisplayConfigSetDeviceInfo(&mut set_req.header) };
        if rc != 0 {
            bail!("DisplayConfigSetDeviceInfo(SET_DPI_SCALE) failed: {rc}");
        }
        Ok(())
    }
}
