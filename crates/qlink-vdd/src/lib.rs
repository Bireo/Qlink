//! Qlink Virtual Super Display (`qlink-vdd`)
//!
//! Deeply integrated virtual display subsystem for Qlink:
//! - `protocol`: Strict bounds-checked request/config models + C-ABI IOCTL definitions matching
//!   `drivers/qlink-super-display/include/qlink_vdd_ioctl.h`.
//! - `gpu_luid`: Hardware-encoder-first GPU adapter LUID selection for 0-copy VRAM alignment.
//! - `ccd_guard`: Stable `monitor_uid`, DPI scaling, and 4-layer crash-safe Solo Virtual Mode.
//! - `backend`: Dual-track `QlinkIddBackend` + `ParsecVddBackend` / `MttPassiveBackend`.
//! - `manager`: High-level lifecycle manager with headless auto-fallback & emergency recovery.

pub mod backend;
pub mod ccd_guard;
pub mod gpu_luid;
pub mod manager;
pub mod protocol;

pub use ccd_guard::{
    query_active_ccd_by_gdi_name, query_ccd_displays, set_monitor_dpi_scale, CcdDisplayEntry,
    CcdTopologyGuard,
};
pub use gpu_luid::{select_best_render_gpu, SelectedRenderGpu};
pub use manager::{CreateOutcome, ManagedVirtualDisplay, VirtualDisplayManager};
pub use protocol::{
    ConfigureVirtualDisplayReq, CreateVirtualDisplayReq, VddBackendKind, VddDirtyRectsSnapshot,
    VddStatusKind, VddStatusSnapshot, VirtualDisplayMode, IOCTL_QLINK_VDD_GET_DIRTY_RECTS,
    MAX_VIRTUAL_DISPLAYS, QLINK_VDD_DIRTY_FLAG_HAS_RECTS, QLINK_VDD_DIRTY_FLAG_HDR10_ACTIVE,
    QLINK_VDD_DIRTY_FLAG_POINTER_ONLY, QLINK_VDD_DIRTY_FLAG_STATIC_FRAME,
};

#[cfg(test)]
mod tests {
    use super::*;
    use crate::backend::{CreatedBackendSlot, VddBackend};
    use crate::ccd_guard::{SavedPathSpec, SavedTopologyBackup};
    use anyhow::Result;
    use std::sync::{Arc, Mutex};

    struct MockBackend {
        events: Mutex<Vec<String>>,
        next_slot: Mutex<u32>,
        dirty_snapshot: Mutex<Option<VddDirtyRectsSnapshot>>,
    }

    impl MockBackend {
        fn new() -> Self {
            Self {
                events: Mutex::new(Vec::new()),
                next_slot: Mutex::new(0),
                dirty_snapshot: Mutex::new(None),
            }
        }
        fn set_dirty_snapshot(&self, snap: Option<VddDirtyRectsSnapshot>) {
            *self.dirty_snapshot.lock().unwrap() = snap;
        }
        fn take_events(&self) -> Vec<String> {
            self.events.lock().unwrap().drain(..).collect()
        }
    }

    impl VddBackend for MockBackend {
        fn kind(&self) -> VddBackendKind {
            VddBackendKind::QlinkIdd
        }
        fn is_available(&self) -> bool {
            true
        }
        fn add_monitor(
            &self,
            req: &CreateVirtualDisplayReq,
            gpu: Option<&SelectedRenderGpu>,
        ) -> Result<CreatedBackendSlot> {
            let mut s = self.next_slot.lock().unwrap();
            let id = *s;
            *s += 1;
            self.events.lock().unwrap().push(format!(
                "add:{id}:{}x{}@{}:gpu={}",
                req.width,
                req.height,
                req.refresh_hz,
                gpu.map(|g| g.name.as_str()).unwrap_or("none")
            ));
            Ok(CreatedBackendSlot {
                slot_id: id,
                edid_serial: 1000 + id,
                backend: VddBackendKind::QlinkIdd,
                existing_monitor_uid: None,
            })
        }
        fn update_mode(
            &self,
            slot_id: u32,
            width: u32,
            height: u32,
            refresh_hz: u32,
            hdr: bool,
        ) -> Result<()> {
            self.events
                .lock()
                .unwrap()
                .push(format!("update:{slot_id}:{width}x{height}@{refresh_hz}:hdr={hdr}"));
            Ok(())
        }
        fn remove_monitor(&self, slot_id: u32) -> Result<()> {
            self.events.lock().unwrap().push(format!("remove:{slot_id}"));
            Ok(())
        }
        fn remove_all(&self) -> Result<()> {
            self.events.lock().unwrap().push("remove_all".into());
            Ok(())
        }
        fn query_dirty_rects(&self, slot_id: u32) -> Result<Option<VddDirtyRectsSnapshot>> {
            let guard = self.dirty_snapshot.lock().unwrap();
            Ok(guard.map(|mut s| {
                s.slot_id = slot_id;
                s
            }))
        }
    }

    #[test]
    fn create_request_parses_json_and_shorthand_with_even_alignment() {
        let req = CreateVirtualDisplayReq::parse_arg("2556x1179@120:solo").unwrap();
        assert_eq!(req.width, 2556);
        assert_eq!(req.height, 1178); // Even alignment for NV12/HEVC
        assert_eq!(req.refresh_hz, 120);
        assert_eq!(req.mode, VirtualDisplayMode::Solo);

        let json_req = CreateVirtualDisplayReq::parse_arg(
            r#"{"width":2388,"height":1668,"refresh_hz":120,"scale_pct":190,"mode":"extend","hdr":true}"#,
        )
        .unwrap();
        assert_eq!(json_req.width, 2388);
        assert_eq!(json_req.height, 1668);
        assert_eq!(json_req.scale_pct, 200); // Snapped to nearest Windows DPI step
        assert!(json_req.hdr);

        assert!(CreateVirtualDisplayReq::parse_arg("320x240@60").is_err());
        assert!(CreateVirtualDisplayReq::parse_arg("7680x4320@240").is_err()); // Exceeds VRAM ceiling

        // `refresh_hz: 0` inherits the Host physical monitor's high refresh rate (e.g. 165Hz)
        let mut inherit_req = CreateVirtualDisplayReq::parse_arg(
            r#"{"width":2556,"height":1179,"refresh_hz":0,"scale_pct":150,"mode":"extend"}"#,
        )
        .unwrap();
        assert_eq!(inherit_req.refresh_hz, 0);
        inherit_req.resolve_refresh_hz(165);
        assert_eq!(inherit_req.refresh_hz, 165);
    }

    #[test]
    fn gpu_luid_scorer_prefers_nvenc_over_igpu_and_rejects_warp() {
        let warp = gpu_luid::score_adapter(0x1414, "Microsoft Basic Render Driver", 0, true);
        assert!(warp.is_none());
        let nv = gpu_luid::score_adapter(0x10DE, "NVIDIA GeForce RTX 4080", 16384, false).unwrap();
        let intel = gpu_luid::score_adapter(0x8086, "Intel Iris Xe Graphics", 128, false).unwrap();
        let amd = gpu_luid::score_adapter(0x1002, "AMD Radeon RX 7800 XT", 16384, false).unwrap();
        assert!(nv > intel);
        assert!(intel > amd);
    }

    #[test]
    fn ccd_guard_persists_and_recovers_stale_backup_file() {
        let tmp = std::env::temp_dir().join(format!(
            "qlink_vdd_test_{}.json",
            std::process::id()
        ));
        let _ = std::fs::remove_file(&tmp);
        let guard = CcdTopologyGuard::new(tmp.clone());
        let backup = SavedTopologyBackup {
            saved_at_unix_ms: 123456,
            active_physical_uids: vec!["00000000:0000abcd:100".into()],
            saved_paths: vec![SavedPathSpec {
                monitor_uid: "00000000:0000abcd:100".into(),
                adapter_luid_low: 0xabcd,
                adapter_luid_high: 0,
                source_id: 0,
                target_id: 0x100,
                pos_x: 0,
                pos_y: 0,
                width: 2560,
                height: 1440,
                refresh_hz: 144,
            }],
        };
        guard.write_backup_to_disk(&backup).unwrap();
        assert!(tmp.exists());
        let loaded = guard.read_backup_from_disk().unwrap();
        assert_eq!(loaded.saved_paths.len(), 1);
        assert_eq!(loaded.saved_paths[0].width, 2560);
        assert_eq!(loaded.saved_paths[0].refresh_hz, 144);
        // Legacy backups without `refresh_hz` must deserialize cleanly with default 0.
        let legacy_json = r#"{"saved_at_unix_ms":1,"active_physical_uids":["u"],"saved_paths":[{"monitor_uid":"u","adapter_luid_low":1,"adapter_luid_high":0,"source_id":0,"target_id":1,"pos_x":0,"pos_y":0,"width":2560,"height":1440}]}"#;
        let legacy: SavedTopologyBackup = serde_json::from_str(legacy_json).unwrap();
        assert_eq!(legacy.saved_paths[0].refresh_hz, 0);
        guard.clear_backup_file();
        assert!(!tmp.exists());
    }

    #[test]
    fn manager_lifecycle_enforces_max_cap_reconfig_and_session_cleanup() {
        let tmp = std::env::temp_dir().join(format!(
            "qlink_vdd_mgr_{}.json",
            std::process::id()
        ));
        let mock = Arc::new(MockBackend::new());
        let gpu = SelectedRenderGpu {
            luid_low: 0x1234,
            luid_high: 0,
            vendor_id: 0x10DE,
            device_id: 0x2684,
            name: "NVIDIA RTX 4090".into(),
            dedicated_vram_mb: 24576,
        };
        let mgr = VirtualDisplayManager::with_backend_and_guard(
            Some(mock.clone()),
            Some(gpu),
            CcdTopologyGuard::new(tmp),
        );
        assert_eq!(mgr.status_snapshot().status, VddStatusKind::Ready);

        for i in 0..MAX_VIRTUAL_DISPLAYS {
            mgr.set_mock_discovered_uid(Some(format!("vdd-uid-{i}")));
            let res = mgr
                .create_virtual_display(CreateVirtualDisplayReq {
                    width: 1920,
                    height: 1080,
                    refresh_hz: 120,
                    ..Default::default()
                })
                .unwrap();
            assert_eq!(res.display.monitor_uid, format!("vdd-uid-{i}"));
        }
        // 5th virtual display MUST be rejected by hard safety cap.
        mgr.set_mock_discovered_uid(Some("vdd-uid-overflow".into()));
        assert!(mgr.create_virtual_display(CreateVirtualDisplayReq::default()).is_err());

        // Hot reconfigure slot 0 without replug.
        let cfg = mgr
            .configure_virtual_display(ConfigureVirtualDisplayReq {
                monitor_uid: Some("vdd-uid-0".into()),
                width: Some(2560),
                height: Some(1440),
                refresh_hz: Some(144),
                scale_pct: Some(125),
                mode: None,
                hdr: Some(true),
            })
            .unwrap();
        assert_eq!(cfg.width, 2560);
        assert_eq!(cfg.refresh_hz, 144);
        assert!(cfg.hdr);

        // Session exit cleans up all auto_destroy displays.
        mgr.on_all_sessions_ended();
        assert_eq!(mgr.status_snapshot().active_count, 0);
        let events = mock.take_events();
        assert!(events.iter().any(|e| e.contains("gpu=NVIDIA RTX 4090")));
        assert!(events.iter().any(|e| e == "update:0:2560x1440@144:hdr=true"));
        assert!(events.iter().any(|e| e == "remove_all"));
    }

    #[test]
    #[ignore = "Live Windows VDD hardware smoke test (creates & destroys a real virtual display)"]
    fn live_windows_vdd_roundtrip_smoke() {
        let mgr = VirtualDisplayManager::new_auto();
        let before_snap = mgr.status_snapshot();
        println!("BEFORE SNAPSHOT: {:?}", before_snap);
        assert_eq!(before_snap.status, VddStatusKind::Ready, "No active VDD backend detected");
        let before_displays = query_ccd_displays(true);
        println!("BEFORE DISPLAYS ({}): {:?}", before_displays.len(), before_displays);

        let created = mgr
            .create_virtual_display(CreateVirtualDisplayReq {
                width: 1920,
                height: 1080,
                refresh_hz: 60,
                scale_pct: 100,
                mode: VirtualDisplayMode::Extend,
                hdr: false,
                auto_destroy_on_exit: true,
            })
            .expect("create_virtual_display failed");
        println!("CREATED OUTCOME: {:?}", created);

        let mid_displays = query_ccd_displays(true);
        println!("MID DISPLAYS ({}): {:?}", mid_displays.len(), mid_displays);
        assert!(
            mid_displays.len() > before_displays.len(),
            "Expected active display count to increase after virtual display creation"
        );

        let removed = mgr
            .destroy_virtual_display("all")
            .expect("destroy_virtual_display failed");
        println!("REMOVED COUNT: {removed}");
        std::thread::sleep(std::time::Duration::from_millis(600));
        let after_displays = query_ccd_displays(true);
        println!("AFTER DISPLAYS ({}): {:?}", after_displays.len(), after_displays);
        assert_eq!(after_displays.len(), before_displays.len());
    }

    #[test]
    fn ioctl_0x805_c_abi_layout_and_backward_compatibility() {
        use crate::protocol::{
            ctl_code, QlinkVddAddMonitorIn, QlinkVddAddMonitorOut, QlinkVddDirtyRectsIn,
            QlinkVddDirtyRectsOut, QlinkVddDriverInfo, QlinkVddRemoveMonitorIn,
            QlinkVddUpdateModeIn, IOCTL_QLINK_VDD_ADD_MONITOR, IOCTL_QLINK_VDD_GET_DIRTY_RECTS,
            IOCTL_QLINK_VDD_HEARTBEAT, IOCTL_QLINK_VDD_QUERY_INFO,
            IOCTL_QLINK_VDD_REMOVE_MONITOR, IOCTL_QLINK_VDD_UPDATE_MODE,
        };
        use std::mem::{offset_of, size_of};

        // 0x800..0x804 编号与结构体尺寸保持字节级向后兼容
        assert_eq!(IOCTL_QLINK_VDD_QUERY_INFO, ctl_code(0x8000, 0x800, 0, 0));
        assert_eq!(IOCTL_QLINK_VDD_ADD_MONITOR, ctl_code(0x8000, 0x801, 0, 3));
        assert_eq!(IOCTL_QLINK_VDD_REMOVE_MONITOR, ctl_code(0x8000, 0x802, 0, 3));
        assert_eq!(IOCTL_QLINK_VDD_UPDATE_MODE, ctl_code(0x8000, 0x803, 0, 3));
        assert_eq!(IOCTL_QLINK_VDD_HEARTBEAT, ctl_code(0x8000, 0x804, 0, 0));
        assert_eq!(IOCTL_QLINK_VDD_GET_DIRTY_RECTS, ctl_code(0x8000, 0x805, 0, 0));

        assert_eq!(size_of::<QlinkVddDriverInfo>(), 24);
        assert_eq!(size_of::<QlinkVddAddMonitorIn>(), 32);
        assert_eq!(size_of::<QlinkVddAddMonitorOut>(), 16);
        assert_eq!(size_of::<QlinkVddRemoveMonitorIn>(), 8);
        assert_eq!(size_of::<QlinkVddUpdateModeIn>(), 24);

        // 0x805 新增结构体尺寸与字段偏移严格匹配 #pragma pack(4)
        assert_eq!(size_of::<QlinkVddDirtyRectsIn>(), 8);
        assert_eq!(offset_of!(QlinkVddDirtyRectsIn, abi_version), 0);
        assert_eq!(offset_of!(QlinkVddDirtyRectsIn, slot_id), 4);

        assert_eq!(size_of::<QlinkVddDirtyRectsOut>(), 52);
        assert_eq!(offset_of!(QlinkVddDirtyRectsOut, abi_version), 0);
        assert_eq!(offset_of!(QlinkVddDirtyRectsOut, slot_id), 4);
        assert_eq!(offset_of!(QlinkVddDirtyRectsOut, frame_seq), 8);
        assert_eq!(offset_of!(QlinkVddDirtyRectsOut, dirty_count), 16);
        assert_eq!(offset_of!(QlinkVddDirtyRectsOut, flags), 20);
        assert_eq!(offset_of!(QlinkVddDirtyRectsOut, bbox_left), 24);
        assert_eq!(offset_of!(QlinkVddDirtyRectsOut, bbox_top), 28);
        assert_eq!(offset_of!(QlinkVddDirtyRectsOut, bbox_right), 32);
        assert_eq!(offset_of!(QlinkVddDirtyRectsOut, bbox_bottom), 36);
        assert_eq!(offset_of!(QlinkVddDirtyRectsOut, dirty_area_px), 40);
        assert_eq!(offset_of!(QlinkVddDirtyRectsOut, frame_width), 44);
        assert_eq!(offset_of!(QlinkVddDirtyRectsOut, frame_height), 48);
    }

    #[test]
    fn dirty_rects_snapshot_clamps_bounds_and_computes_damage_ratio() {
        use crate::protocol::QlinkVddDirtyRectsOut;

        // 越界矩形应严格裁剪到 [0, 1920] x [0, 1080]，area 裁剪到总像素上限
        let raw_oob = QlinkVddDirtyRectsOut {
            abi_version: 1,
            slot_id: 0,
            frame_seq: 42,
            dirty_count: 3,
            flags: QLINK_VDD_DIRTY_FLAG_HAS_RECTS | QLINK_VDD_DIRTY_FLAG_HDR10_ACTIVE,
            bbox_left: -120,
            bbox_top: -50,
            bbox_right: 2500,
            bbox_bottom: 1400,
            dirty_area_px: 99_999_999,
            frame_width: 1920,
            frame_height: 1080,
        };
        let snap = VddDirtyRectsSnapshot::from_raw(raw_oob);
        assert_eq!(snap.bbox_left, 0);
        assert_eq!(snap.bbox_top, 0);
        assert_eq!(snap.bbox_right, 1920);
        assert_eq!(snap.bbox_bottom, 1080);
        assert_eq!(snap.dirty_area_px, 1920 * 1080);
        assert!(snap.has_rects());
        assert!(snap.is_hdr10_active());
        assert!(!snap.is_static_or_pointer_only());
        assert!((snap.damage_ratio() - 1.0).abs() < 1e-6);

        // 局部 ROI（例如 192x108 = 1% 屏幕）
        let raw_roi = QlinkVddDirtyRectsOut {
            abi_version: 1,
            slot_id: 1,
            frame_seq: 43,
            dirty_count: 1,
            flags: QLINK_VDD_DIRTY_FLAG_HAS_RECTS,
            bbox_left: 100,
            bbox_top: 100,
            bbox_right: 292,
            bbox_bottom: 208,
            dirty_area_px: 192 * 108,
            frame_width: 1920,
            frame_height: 1080,
        };
        let roi = VddDirtyRectsSnapshot::from_raw(raw_roi);
        assert!((roi.damage_ratio() - 0.01).abs() < 1e-5);

        // 反向/空矩形应归零
        let raw_empty = QlinkVddDirtyRectsOut {
            abi_version: 1,
            slot_id: 0,
            frame_seq: 44,
            dirty_count: 2,
            flags: QLINK_VDD_DIRTY_FLAG_HAS_RECTS,
            bbox_left: 500,
            bbox_top: 500,
            bbox_right: 400,
            bbox_bottom: 500,
            dirty_area_px: 1234,
            frame_width: 1920,
            frame_height: 1080,
        };
        let empty = VddDirtyRectsSnapshot::from_raw(raw_empty);
        assert_eq!(empty.dirty_area_px, 0);
        assert_eq!(empty.dirty_count, 0);
        assert!(!empty.has_rects());

        // 静态帧或仅指针移动应返回 damage_ratio == 0.0
        let raw_static = QlinkVddDirtyRectsOut {
            abi_version: 1,
            slot_id: 0,
            frame_seq: 45,
            dirty_count: 0,
            flags: QLINK_VDD_DIRTY_FLAG_STATIC_FRAME | QLINK_VDD_DIRTY_FLAG_POINTER_ONLY,
            bbox_left: 0,
            bbox_top: 0,
            bbox_right: 0,
            bbox_bottom: 0,
            dirty_area_px: 0,
            frame_width: 1920,
            frame_height: 1080,
        };
        let st = VddDirtyRectsSnapshot::from_raw(raw_static);
        assert!(st.is_static_frame());
        assert!(st.is_pointer_only());
        assert!(st.is_static_or_pointer_only());
        assert_eq!(st.damage_ratio(), 0.0);
    }

    #[test]
    fn manager_queries_active_dirty_rects_and_legacy_backend_falls_back_to_none() {
        struct LegacyNoDirtyBackend;
        impl VddBackend for LegacyNoDirtyBackend {
            fn kind(&self) -> VddBackendKind {
                VddBackendKind::ParsecVdd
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
                    edid_serial: 1,
                    backend: VddBackendKind::ParsecVdd,
                    existing_monitor_uid: Some("legacy-uid-0".into()),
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
        }

        // 1. 旧版 / 外部后端默认返回 Ok(None) 不报错
        let legacy_mgr = VirtualDisplayManager::with_backend_and_guard(
            Some(Arc::new(LegacyNoDirtyBackend)),
            None,
            CcdTopologyGuard::new(std::env::temp_dir().join("qlink_vdd_legacy_0x805.json")),
        );
        assert!(legacy_mgr.query_active_dirty_rects().is_none());
        assert!(legacy_mgr.query_dirty_rects(0).unwrap().is_none());

        // 2. QlinkIdd 错误码映射验证：ERROR_INVALID_FUNCTION / ERROR_NOT_SUPPORTED 优雅回落
        assert!(crate::backend::is_legacy_ioctl_hresult(0x8007_0001_u32 as i32));
        assert!(crate::backend::is_legacy_ioctl_hresult(0x8007_0032_u32 as i32));
        assert!(crate::backend::is_legacy_ioctl_hresult(0xC000_0010_u32 as i32));
        assert!(!crate::backend::is_legacy_ioctl_hresult(0x8007_0005_u32 as i32)); // E_ACCESSDENIED 不吞掉

        // 3. 活跃虚拟屏通过 VirtualDisplayManager 暴露 query_active_dirty_rects()
        let tmp = std::env::temp_dir().join(format!("qlink_vdd_dirty_mgr_{}.json", std::process::id()));
        let mock = Arc::new(MockBackend::new());
        let mgr = VirtualDisplayManager::with_backend_and_guard(
            Some(mock.clone()),
            None,
            CcdTopologyGuard::new(tmp),
        );
        // 无活跃显示时返回 None
        assert!(mgr.query_active_dirty_rects().is_none());

        mgr.set_mock_discovered_uid(Some("vdd-dirty-0".into()));
        mgr.create_virtual_display(CreateVirtualDisplayReq::default()).unwrap();
        mock.set_dirty_snapshot(Some(VddDirtyRectsSnapshot {
            slot_id: 99,
            frame_seq: 12,
            dirty_count: 2,
            flags: QLINK_VDD_DIRTY_FLAG_HAS_RECTS,
            bbox_left: 0,
            bbox_top: 0,
            bbox_right: 960,
            bbox_bottom: 540,
            dirty_area_px: 960 * 540,
            frame_width: 1920,
            frame_height: 1080,
        }));
        let active = mgr.query_active_dirty_rects().expect("expected active dirty rects");
        assert_eq!(active.slot_id, 0);
        assert_eq!(active.frame_seq, 12);
        assert!((active.damage_ratio() - 0.25).abs() < 1e-5);
        mgr.on_all_sessions_ended();
    }
}
