//! High-level Qlink Virtual Super Display lifecycle manager.
//!
//! Coordinates:
//! - Optimal hardware-encoder GPU LUID selection
//! - Backend hot-plug / hot-reconfiguration (QlinkIdd > ParsecVdd > MttVdd)
//! - CCD convergence polling to resolve the newly added monitor's stable `monitor_uid`
//! - Solo Virtual Display (Hardware Privacy Mode) with strict "light-before-unplug" rollback
//! - Auto-Headless fallback when a host has 0 active physical displays
//! - Emergency restore (`Ctrl+Alt+Shift+P` / `Ctrl+Alt+P`) and session-exit cleanup

use crate::backend::{detect_best_backend, VddBackend};
use crate::ccd_guard::{query_ccd_displays, set_monitor_dpi_scale, CcdTopologyGuard};
use crate::gpu_luid::{select_best_render_gpu, SelectedRenderGpu};
use crate::protocol::{
    ConfigureVirtualDisplayReq, CreateVirtualDisplayReq, VddBackendKind, VddDirtyRectsSnapshot,
    VddStatusKind, VddStatusSnapshot, VirtualDisplayMode, MAX_VIRTUAL_DISPLAYS,
};
use anyhow::{anyhow, bail, Result};
use std::collections::HashSet;
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

#[derive(Debug, Clone)]
pub struct ManagedVirtualDisplay {
    pub slot_id: u32,
    pub edid_serial: u32,
    pub monitor_uid: String,
    pub gdi_device_name: String,
    pub width: u32,
    pub height: u32,
    pub refresh_hz: u32,
    pub scale_pct: u32,
    pub mode: VirtualDisplayMode,
    pub hdr: bool,
    pub auto_destroy_on_exit: bool,
    pub headless_fallback: bool,
}

#[derive(Debug, Clone)]
pub struct CreateOutcome {
    pub display: ManagedVirtualDisplay,
    pub converge_ms: u64,
}

struct ManagerState {
    backend: Option<Arc<dyn VddBackend>>,
    render_gpu: Option<SelectedRenderGpu>,
    displays: Vec<ManagedVirtualDisplay>,
    last_error: Option<String>,
}

pub struct VirtualDisplayManager {
    state: Mutex<ManagerState>,
    ccd_guard: CcdTopologyGuard,
    /// Optional pluggable monitor-discovery hook (used in unit tests to simulate CCD convergence).
    #[cfg(test)]
    mock_discovered_uid: Mutex<Option<String>>,
}

static GLOBAL_VDD_MANAGER: OnceLock<VirtualDisplayManager> = OnceLock::new();

impl VirtualDisplayManager {
    pub fn global() -> &'static Self {
        GLOBAL_VDD_MANAGER.get_or_init(Self::new_auto)
    }

    pub fn new_auto() -> Self {
        let ccd_guard = CcdTopologyGuard::default();
        // Self-heal immediately if a previous host instance crashed while in Solo Virtual Mode.
        ccd_guard.recover_stale_backup_on_startup();
        let render_gpu = select_best_render_gpu();
        let backend = detect_best_backend();
        if let Some(ref b) = backend {
            tracing::info!(
                backend = b.kind().as_str(),
                gpu = render_gpu.as_ref().map(|g| g.name.as_str()).unwrap_or("auto"),
                "Qlink Virtual Super Display backend ready"
            );
        }
        Self {
            state: Mutex::new(ManagerState {
                backend,
                render_gpu,
                displays: Vec::new(),
                last_error: None,
            }),
            ccd_guard,
            #[cfg(test)]
            mock_discovered_uid: Mutex::new(None),
        }
    }

    pub fn with_backend_and_guard(
        backend: Option<Arc<dyn VddBackend>>,
        render_gpu: Option<SelectedRenderGpu>,
        ccd_guard: CcdTopologyGuard,
    ) -> Self {
        Self {
            state: Mutex::new(ManagerState {
                backend,
                render_gpu,
                displays: Vec::new(),
                last_error: None,
            }),
            ccd_guard,
            #[cfg(test)]
            mock_discovered_uid: Mutex::new(None),
        }
    }

    /// Re-probes for newly installed VDD drivers without restarting the host process.
    pub fn refresh_backend(&self) {
        let Ok(mut st) = self.state.lock() else { return };
        if st.backend.as_ref().is_none_or(|b| !b.is_available()) {
            st.backend = detect_best_backend();
        }
        if st.render_gpu.is_none() {
            st.render_gpu = select_best_render_gpu();
        }
    }

    pub fn status_snapshot(&self) -> VddStatusSnapshot {
        let Ok(st) = self.state.lock() else {
            return VddStatusSnapshot::default();
        };
        let backend_kind = st
            .backend
            .as_ref()
            .filter(|b| b.is_available())
            .map(|b| b.kind())
            .unwrap_or(VddBackendKind::None);
        let status = if backend_kind == VddBackendKind::None {
            if st.last_error.is_some() {
                VddStatusKind::Error
            } else {
                VddStatusKind::NotInstalled
            }
        } else if !st.displays.is_empty() {
            VddStatusKind::Active
        } else {
            VddStatusKind::Ready
        };
        VddStatusSnapshot {
            status,
            backend: backend_kind,
            active_count: st.displays.len() as u32,
            solo_mode_active: self.ccd_guard.is_solo_active(),
            render_gpu_name: st
                .render_gpu
                .as_ref()
                .map(|g| g.name.clone())
                .unwrap_or_default(),
            render_gpu_luid: st
                .render_gpu
                .as_ref()
                .map(|g| g.luid_hex())
                .unwrap_or_default(),
            active_monitor_uids: st.displays.iter().map(|d| d.monitor_uid.clone()).collect(),
            last_error: st.last_error.clone(),
        }
    }

    pub fn is_solo_mode_active(&self) -> bool {
        self.ccd_guard.is_solo_active()
    }

    pub fn saved_physical_modes(&self) -> Vec<(String, u32, u32, u32)> {
        self.ccd_guard.saved_physical_modes()
    }

    pub fn managed_monitor_uids(&self) -> HashSet<String> {
        self.state
            .lock()
            .map(|st| st.displays.iter().map(|d| d.monitor_uid.clone()).collect())
            .unwrap_or_default()
    }

    /// Queries the driver's latest DirtyRects / static-frame snapshot for a specific slot.
    /// Returns `Ok(None)` gracefully when the active backend does not support IOCTL `0x805`.
    pub fn query_dirty_rects(&self, slot_id: u32) -> Result<Option<VddDirtyRectsSnapshot>> {
        let backend = {
            let st = self.state.lock().map_err(|_| anyhow!("vdd lock poisoned"))?;
            st.backend.clone()
        };
        let Some(backend) = backend else {
            return Ok(None);
        };
        backend.query_dirty_rects(slot_id)
    }

    /// Queries the DirtyRects / static-frame snapshot for the primary active virtual display.
    /// Returns `None` if no virtual display is active or the backend does not expose `0x805`.
    pub fn query_active_dirty_rects(&self) -> Option<VddDirtyRectsSnapshot> {
        let (backend, slot_id) = {
            let st = self.state.lock().ok()?;
            let backend = st.backend.as_ref().filter(|b| b.is_available())?.clone();
            let slot_id = st.displays.first()?.slot_id;
            (backend, slot_id)
        };
        backend.query_dirty_rects(slot_id).ok().flatten()
    }

    /// 按当前采集显示器的 GDI 设备名（如 `\\.\DISPLAY2`）精确查询对应虚拟屏的 DirtyRects 快照。
    /// - 传入空字符串或物理屏/未匹配的扩展屏名时直接返回 `None`，防止跨屏误读；
    /// - 在 `st.displays` 中按 `eq_ignore_ascii_case` 精确匹配 `gdi_device_name` 后才查询对应 `slot_id`。
    pub fn query_dirty_rects_for_gdi_device(
        &self,
        gdi_device_name: &str,
    ) -> Option<VddDirtyRectsSnapshot> {
        let target = gdi_device_name.trim();
        if target.is_empty() {
            return None;
        }
        let (backend, slot_id) = {
            let st = self.state.lock().ok()?;
            let backend = st.backend.as_ref().filter(|b| b.is_available())?.clone();
            let slot_id = st
                .displays
                .iter()
                .find(|d| {
                    !d.gdi_device_name.is_empty() && d.gdi_device_name.eq_ignore_ascii_case(target)
                })?
                .slot_id;
            (backend, slot_id)
        };
        backend.query_dirty_rects(slot_id).ok().flatten()
    }

    /// Creates a new virtual super display, waits for Windows CCD convergence, optionally applies
    /// DPI scaling, and optionally enters Solo Virtual Mode (Hardware Privacy Screen).
    pub fn create_virtual_display(&self, mut req: CreateVirtualDisplayReq) -> Result<CreateOutcome> {
        req.validate_and_normalize()?;
        let t0 = Instant::now();

        let (backend, render_gpu) = {
            let mut st = self.state.lock().map_err(|_| anyhow!("vdd lock poisoned"))?;
            if st.backend.as_ref().is_none_or(|b| !b.is_available()) {
                st.backend = detect_best_backend();
            }
            if st.displays.len() >= MAX_VIRTUAL_DISPLAYS {
                bail!("maximum of {MAX_VIRTUAL_DISPLAYS} virtual displays already active");
            }
            let Some(ref b) = st.backend else {
                let msg = "未检测到 Qlink 虚拟屏驱动（QlinkSuperDisplay / Parsec VDD / MTT VDD），请先在桌面端「设置 → 虚拟超级屏」一键安装驱动";
                st.last_error = Some(msg.into());
                bail!("{msg}");
            };
            (b.clone(), st.render_gpu.clone())
        };

        let before_uids: HashSet<String> = query_ccd_displays(true)
            .into_iter()
            .map(|e| e.monitor_uid)
            .collect();

        if req.refresh_hz == 0 {
            req.refresh_hz = 60;
        }
        let slot = match backend.add_monitor(&req, render_gpu.as_ref()) {
            Ok(s) => s,
            Err(e) => {
                if let Ok(mut st) = self.state.lock() {
                    st.last_error = Some(e.to_string());
                }
                return Err(e);
            }
        };

        let (monitor_uid, gdi_device_name) = if let Some(existing_uid) = slot.existing_monitor_uid {
            let gdi = query_ccd_displays(true)
                .into_iter()
                .find(|e| e.monitor_uid == existing_uid)
                .map(|e| e.gdi_device_name)
                .unwrap_or_default();
            (existing_uid, gdi)
        } else {
            self.wait_for_new_monitor_uid(&before_uids, slot.slot_id)
        };

        if req.scale_pct >= 100 && !monitor_uid.is_empty() {
            if let Err(e) = set_monitor_dpi_scale(&monitor_uid, req.scale_pct) {
                tracing::debug!(error = %e, uid = %monitor_uid, "Optional virtual monitor DPI scale skipped");
            }
        }

        if req.mode == VirtualDisplayMode::Solo {
            if let Err(e) = self.ccd_guard.enter_solo_mode(&monitor_uid) {
                tracing::warn!(error = %e, "Failed to enter Solo Virtual Mode; keeping Extend mode");
                req.mode = VirtualDisplayMode::Extend;
            }
        }

        let managed = ManagedVirtualDisplay {
            slot_id: slot.slot_id,
            edid_serial: slot.edid_serial,
            monitor_uid,
            gdi_device_name,
            width: req.width,
            height: req.height,
            refresh_hz: req.refresh_hz,
            scale_pct: req.scale_pct,
            mode: req.mode,
            hdr: req.hdr,
            auto_destroy_on_exit: req.auto_destroy_on_exit,
            headless_fallback: false,
        };

        if let Ok(mut st) = self.state.lock() {
            st.last_error = None;
            st.displays.retain(|d| d.monitor_uid != managed.monitor_uid);
            st.displays.push(managed.clone());
        }

        let converge_ms = t0.elapsed().as_millis() as u64;
        tracing::info!(
            slot = managed.slot_id,
            uid = %managed.monitor_uid,
            width = managed.width,
            height = managed.height,
            hz = managed.refresh_hz,
            mode = ?managed.mode,
            converge_ms,
            "Qlink Virtual Super Display active"
        );
        Ok(CreateOutcome {
            display: managed,
            converge_ms,
        })
    }

    /// Hot-reconfigures an existing virtual display (resolution/refresh/DPI/Extend<->Solo) without replug.
    pub fn configure_virtual_display(
        &self,
        req: ConfigureVirtualDisplayReq,
    ) -> Result<ManagedVirtualDisplay> {
        let (backend, mut target) = {
            let st = self.state.lock().map_err(|_| anyhow!("vdd lock poisoned"))?;
            let backend = st
                .backend
                .clone()
                .ok_or_else(|| anyhow!("no active virtual display backend"))?;
            let found = if let Some(ref uid) = req.monitor_uid {
                st.displays.iter().find(|d| &d.monitor_uid == uid).cloned()
            } else {
                st.displays.last().cloned()
            }
            .ok_or_else(|| anyhow!("no matching active virtual display to configure"))?;
            (backend, found)
        };

        let new_w = req.width.unwrap_or(target.width);
        let new_h = req.height.unwrap_or(target.height);
        let new_hz = req.refresh_hz.unwrap_or(target.refresh_hz);
        let new_hdr = req.hdr.unwrap_or(target.hdr);

        if new_w != target.width || new_h != target.height || new_hz != target.refresh_hz || new_hdr != target.hdr {
            backend.update_mode(target.slot_id, new_w, new_h, new_hz, new_hdr)?;
            target.width = new_w;
            target.height = new_h;
            target.refresh_hz = new_hz;
            target.hdr = new_hdr;
        }
        if let Some(scale) = req.scale_pct {
            let _ = set_monitor_dpi_scale(&target.monitor_uid, scale);
            target.scale_pct = scale;
        }
        if let Some(mode) = req.mode {
            match mode {
                VirtualDisplayMode::Solo => {
                    self.ccd_guard.enter_solo_mode(&target.monitor_uid)?;
                    target.mode = VirtualDisplayMode::Solo;
                }
                VirtualDisplayMode::Extend => {
                    if self.ccd_guard.is_solo_active() {
                        let _ = self.ccd_guard.restore_physical_displays();
                    }
                    target.mode = VirtualDisplayMode::Extend;
                }
            }
        }

        if let Ok(mut st) = self.state.lock() {
            if let Some(slot) = st.displays.iter_mut().find(|d| d.monitor_uid == target.monitor_uid) {
                *slot = target.clone();
            }
        }
        Ok(target)
    }

    /// Destroys a virtual display by `monitor_uid`, or all virtual displays when `target == "all"` / empty.
    /// Enforces STRICT "light physical displays BEFORE unplugging virtual display" safety order.
    pub fn destroy_virtual_display(&self, target: &str) -> Result<usize> {
        let trimmed = target.trim();
        let remove_all = trimmed.is_empty() || trimmed.eq_ignore_ascii_case("all");

        let (backend, to_remove, should_restore_physical) = {
            let st = self.state.lock().map_err(|_| anyhow!("vdd lock poisoned"))?;
            let to_remove: Vec<ManagedVirtualDisplay> = if remove_all {
                st.displays.clone()
            } else {
                st.displays
                    .iter()
                    .filter(|d| d.monitor_uid == trimmed || d.gdi_device_name == trimmed)
                    .cloned()
                    .collect()
            };
            let restore_phys = self.ccd_guard.is_solo_active()
                && (remove_all || to_remove.iter().any(|d| d.mode == VirtualDisplayMode::Solo));
            (st.backend.clone(), to_remove, restore_phys)
        };

        // CRITICAL SAFETY ORDER ("先亮后拔"): restore physical monitors BEFORE unplugging virtual monitor!
        if should_restore_physical {
            if let Err(e) = self.ccd_guard.restore_physical_displays() {
                tracing::warn!(error = %e, "restore_physical_displays encountered warning before unplug");
            }
            // Wait 400ms (was 150ms) so DWM & Explorer finish restoring primary monitor geometry/DPI
            // before PnP unplug, preventing half-clipped Windows taskbar (`Shell_TrayWnd`)!
            #[cfg(windows)]
            std::thread::sleep(Duration::from_millis(400));
        }

        let removed_count = to_remove.len();
        if let Some(b) = backend {
            if remove_all {
                let _ = b.remove_all();
            } else {
                for d in &to_remove {
                    let _ = b.remove_monitor(d.slot_id);
                }
            }
        }
        #[cfg(windows)]
        if should_restore_physical {
            std::thread::sleep(Duration::from_millis(200));
            // Force Windows Explorer (`Shell_TrayWnd`) to recalculate primary work area & taskbar height
            // immediately on the first `原生` restore instead of requiring a second toggle!
            unsafe {
                use windows::Win32::UI::WindowsAndMessaging::{
                    SystemParametersInfoW, SPIF_SENDCHANGE, SPI_SETWORKAREA,
                };
                let _ = SystemParametersInfoW(SPI_SETWORKAREA, 0, None, SPIF_SENDCHANGE);
            }
        }

        if let Ok(mut st) = self.state.lock() {
            if remove_all {
                st.displays.clear();
            } else {
                let rm_uids: HashSet<&str> = to_remove.iter().map(|d| d.monitor_uid.as_str()).collect();
                st.displays.retain(|d| !rm_uids.contains(d.monitor_uid.as_str()));
            }
        }
        Ok(removed_count)
    }

    /// Emergency local recovery invoked by physical hotkey (`Ctrl+Alt+Shift+P` / `Ctrl+Alt+P`)
    /// or process shutdown: immediately restores physical screens and unplugs solo virtual displays.
    pub fn emergency_restore(&self) {
        if self.ccd_guard.is_solo_active() {
            tracing::warn!("Emergency virtual-display restore triggered; re-enabling physical monitors");
            let _ = self.destroy_virtual_display("all");
        }
    }

    /// Called when the last remote Viewer session disconnects.
    pub fn on_all_sessions_ended(&self) {
        let auto_uids: Vec<String> = self
            .state
            .lock()
            .map(|st| {
                st.displays
                    .iter()
                    .filter(|d| d.auto_destroy_on_exit || d.mode == VirtualDisplayMode::Solo)
                    .map(|d| d.monitor_uid.clone())
                    .collect()
            })
            .unwrap_or_default();

        if auto_uids.is_empty() && !self.ccd_guard.is_solo_active() {
            return;
        }
        let all_managed = self
            .state
            .lock()
            .map(|st| st.displays.len() == auto_uids.len())
            .unwrap_or(true);
        if all_managed {
            let _ = self.destroy_virtual_display("all");
        } else {
            for uid in auto_uids {
                let _ = self.destroy_virtual_display(&uid);
            }
        }
    }

    /// Auto-Headless fallback: when `qlink-host-win` detects zero active physical monitors
    /// (headless server / lid-closed laptop / turned-off DP monitor), automatically spawns
    /// a virtual display so DXGI zero-copy capture recovers instead of black-screening in GDI.
    pub fn ensure_headless_fallback(&self, width: u32, height: u32, refresh_hz: u32) -> Result<CreateOutcome> {
        {
            let st = self.state.lock().map_err(|_| anyhow!("vdd lock poisoned"))?;
            if let Some(existing) = st.displays.first() {
                return Ok(CreateOutcome {
                    display: existing.clone(),
                    converge_ms: 0,
                });
            }
        }
        let req = CreateVirtualDisplayReq {
            width,
            height,
            refresh_hz,
            scale_pct: 100,
            mode: VirtualDisplayMode::Extend,
            hdr: false,
            auto_destroy_on_exit: true,
        };
        let mut outcome = self.create_virtual_display(req)?;
        outcome.display.headless_fallback = true;
        if let Ok(mut st) = self.state.lock() {
            if let Some(d) = st
                .displays
                .iter_mut()
                .find(|d| d.monitor_uid == outcome.display.monitor_uid)
            {
                d.headless_fallback = true;
            }
        }
        Ok(outcome)
    }

    fn wait_for_new_monitor_uid(&self, before_uids: &HashSet<String>, slot_id: u32) -> (String, String) {
        #[cfg(test)]
        if let Ok(g) = self.mock_discovered_uid.lock() {
            if let Some(ref uid) = *g {
                return (uid.clone(), format!(r"\\.\DISPLAY{}", slot_id + 2));
            }
        }

        let deadline = Instant::now() + Duration::from_millis(2500);
        while Instant::now() < deadline {
            let current = query_ccd_displays(true);
            if let Some(found) = current
                .iter()
                .find(|e| !before_uids.contains(&e.monitor_uid) && (e.is_qlink_vdd || e.is_virtual_hint))
                .or_else(|| current.iter().find(|e| !before_uids.contains(&e.monitor_uid)))
            {
                return (found.monitor_uid.clone(), found.gdi_device_name.clone());
            }
            std::thread::sleep(Duration::from_millis(25));
        }
        // Fallback synthetic UID if OS delayed PnP activation beyond 2.5s.
        (format!("qlink-vdd-slot-{slot_id}"), String::new())
    }

    #[cfg(test)]
    pub fn set_mock_discovered_uid(&self, uid: Option<String>) {
        if let Ok(mut g) = self.mock_discovered_uid.lock() {
            *g = uid;
        }
    }
}

impl Drop for VirtualDisplayManager {
    fn drop(&mut self) {
        let _ = self.destroy_virtual_display("all");
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::backend::CreatedBackendSlot;
    use crate::protocol::QLINK_VDD_DIRTY_FLAG_HAS_RECTS;

    struct MockDirtyBackend {
        snap: VddDirtyRectsSnapshot,
    }

    impl VddBackend for MockDirtyBackend {
        fn kind(&self) -> VddBackendKind {
            VddBackendKind::QlinkIdd
        }
        fn is_available(&self) -> bool {
            true
        }
        fn add_monitor(
            &self,
            _req: &CreateVirtualDisplayReq,
            _gpu: Option<&SelectedRenderGpu>,
        ) -> Result<CreatedBackendSlot> {
            Ok(CreatedBackendSlot {
                slot_id: 0,
                edid_serial: 1000,
                backend: VddBackendKind::QlinkIdd,
                existing_monitor_uid: None,
            })
        }
        fn update_mode(&self, _: u32, _: u32, _: u32, _: u32, _: bool) -> Result<()> {
            Ok(())
        }
        fn remove_monitor(&self, _: u32) -> Result<()> {
            Ok(())
        }
        fn remove_all(&self) -> Result<()> {
            Ok(())
        }
        fn query_dirty_rects(&self, slot_id: u32) -> Result<Option<VddDirtyRectsSnapshot>> {
            let mut s = self.snap;
            s.slot_id = slot_id;
            Ok(Some(s))
        }
    }

    #[test]
    fn query_dirty_rects_for_gdi_device_matches_exact_virtual_display_only() {
        let tmp = std::env::temp_dir().join(format!(
            "qlink_vdd_mgr_gdi_match_{}.json",
            std::process::id()
        ));
        let backend = Arc::new(MockDirtyBackend {
            snap: VddDirtyRectsSnapshot {
                slot_id: 99,
                frame_seq: 7,
                dirty_count: 1,
                flags: QLINK_VDD_DIRTY_FLAG_HAS_RECTS,
                bbox_left: 0,
                bbox_top: 0,
                bbox_right: 192,
                bbox_bottom: 108,
                dirty_area_px: 192 * 108,
                frame_width: 1920,
                frame_height: 1080,
            },
        });
        let mgr = VirtualDisplayManager::with_backend_and_guard(
            Some(backend),
            None,
            CcdTopologyGuard::new(tmp.clone()),
        );

        // 模拟存在 1 块扩展虚拟屏（\\.\DISPLAY2）
        mgr.set_mock_discovered_uid(Some("vdd-extend-0".into()));
        let created = mgr
            .create_virtual_display(CreateVirtualDisplayReq {
                mode: VirtualDisplayMode::Extend,
                ..Default::default()
            })
            .unwrap();
        assert_eq!(created.display.gdi_device_name, r"\\.\DISPLAY2");

        // 空字符串、物理屏 \\.\DISPLAY1、未匹配的扩展屏 \\.\DISPLAY3 必须全部返回 None
        assert!(mgr.query_dirty_rects_for_gdi_device("").is_none());
        assert!(mgr.query_dirty_rects_for_gdi_device("   ").is_none());
        assert!(mgr.query_dirty_rects_for_gdi_device(r"\\.\DISPLAY1").is_none());
        assert!(mgr.query_dirty_rects_for_gdi_device(r"\\.\DISPLAY3").is_none());

        // 仅匹配的虚拟屏 \\.\DISPLAY2（含大小写不敏感）返回 Some(snap)
        let matched = mgr
            .query_dirty_rects_for_gdi_device(r"\\.\DISPLAY2")
            .expect("expected dirty rects for matching virtual display");
        assert_eq!(matched.slot_id, 0);
        assert_eq!(matched.frame_seq, 7);
        assert!(mgr.query_dirty_rects_for_gdi_device(r"\\.\display2").is_some());

        mgr.on_all_sessions_ended();
        let _ = std::fs::remove_file(tmp);
    }
}
