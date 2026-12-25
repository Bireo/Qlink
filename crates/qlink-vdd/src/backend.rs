//! Virtual Display Driver Backend abstraction (`VddBackend`) with dual-track implementations:
//! 1. `QlinkIddBackend`: talks directly to `QlinkSuperDisplay.dll` (UMDF 2.0 IddCx) via
//!    handle-bound IOCTLs so process crash triggers `EvtFileClose` -> instant auto-unplug.
//! 2. `ExternalVddBackend`: zero-wait compatibility with already-installed Parsec VDD or
//!    MTT Virtual Display Driver / IddSampleDriver.

use crate::gpu_luid::SelectedRenderGpu;
use crate::protocol::{
    CreateVirtualDisplayReq, VddBackendKind, VddDirtyRectsSnapshot, IOCTL_QLINK_VDD_ADD_MONITOR,
    IOCTL_QLINK_VDD_GET_DIRTY_RECTS, IOCTL_QLINK_VDD_HEARTBEAT, IOCTL_QLINK_VDD_QUERY_INFO,
    IOCTL_QLINK_VDD_REMOVE_MONITOR, IOCTL_QLINK_VDD_UPDATE_MODE, QLINK_VDD_ABI_VERSION,
    QLINK_VDD_DOS_DEVICE_PATH, QLINK_VDD_SLOT_ALL, QlinkVddAddMonitorIn, QlinkVddAddMonitorOut,
    QlinkVddDirtyRectsIn, QlinkVddDirtyRectsOut, QlinkVddDriverInfo, QlinkVddRemoveMonitorIn,
    QlinkVddUpdateModeIn,
};
use anyhow::{anyhow, bail, Result};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

#[derive(Debug, Clone)]
pub struct CreatedBackendSlot {
    pub slot_id: u32,
    pub edid_serial: u32,
    pub backend: VddBackendKind,
    /// Set when the backend reuses an already-present external virtual display (e.g. MTT VDD).
    pub existing_monitor_uid: Option<String>,
}

pub trait VddBackend: Send + Sync {
    fn kind(&self) -> VddBackendKind;
    fn is_available(&self) -> bool;
    fn add_monitor(
        &self,
        req: &CreateVirtualDisplayReq,
        gpu: Option<&SelectedRenderGpu>,
    ) -> Result<CreatedBackendSlot>;
    fn update_mode(
        &self,
        slot_id: u32,
        width: u32,
        height: u32,
        refresh_hz: u32,
        hdr: bool,
    ) -> Result<()>;
    fn remove_monitor(&self, slot_id: u32) -> Result<()>;
    fn remove_all(&self) -> Result<()>;
    fn query_dirty_rects(&self, _slot_id: u32) -> Result<Option<VddDirtyRectsSnapshot>> {
        Ok(None)
    }
}

/// Probes the host and returns the highest-priority available VDD backend:
/// `QlinkIddBackend` > `ParsecVddBackend` > `MttPassiveBackend`.
pub fn detect_best_backend() -> Option<Arc<dyn VddBackend>> {
    #[cfg(windows)]
    {
        if let Ok(b) = QlinkIddBackend::open() {
            return Some(Arc::new(b));
        }
        if let Ok(b) = ParsecVddBackend::open() {
            return Some(Arc::new(b));
        }
        if let Some(b) = MttPassiveBackend::detect() {
            return Some(Arc::new(b));
        }
    }
    None
}

// ---------------------------------------------------------------------------
// 1. Qlink Super Display Native UMDF 2.0 IddCx Backend (Handle-Bound Crash-Safe)
// ---------------------------------------------------------------------------

#[cfg(windows)]
pub struct QlinkIddBackend {
    handle: Mutex<isize>,
    stop_hb: Arc<AtomicBool>,
}

#[cfg(windows)]
impl QlinkIddBackend {
    pub fn open() -> Result<Self> {
        let h = win_ioctl::open_device_path(QLINK_VDD_DOS_DEVICE_PATH)
            .or_else(|_| win_ioctl::open_qlink_interface_guid())?;
        let mut info = QlinkVddDriverInfo::default();
        win_ioctl::ioctl_out(h, IOCTL_QLINK_VDD_QUERY_INFO, &mut info)?;
        if info.abi_version != QLINK_VDD_ABI_VERSION {
            win_ioctl::close_handle(h);
            bail!(
                "QlinkSuperDisplay ABI mismatch: driver={}, host={}",
                info.abi_version,
                QLINK_VDD_ABI_VERSION
            );
        }
        let stop_hb = Arc::new(AtomicBool::new(false));
        let hb_stop = stop_hb.clone();
        let raw_h = h;
        let _ = std::thread::Builder::new()
            .name("qlink-vdd-heartbeat".into())
            .spawn(move || {
                while !hb_stop.load(Ordering::Acquire) {
                    std::thread::sleep(std::time::Duration::from_secs(2));
                    if hb_stop.load(Ordering::Acquire) {
                        break;
                    }
                    let _ = win_ioctl::ioctl_ping(raw_h, IOCTL_QLINK_VDD_HEARTBEAT);
                }
            });
        Ok(Self {
            handle: Mutex::new(h),
            stop_hb,
        })
    }
}

#[cfg(windows)]
impl Drop for QlinkIddBackend {
    fn drop(&mut self) {
        self.stop_hb.store(true, Ordering::Release);
        if let Ok(mut g) = self.handle.lock() {
            if *g != 0 {
                // Closing the handle triggers `EvtFileClose` in `QlinkSuperDisplay.dll`,
                // guaranteeing OS-level automatic unplug of every virtual monitor.
                win_ioctl::close_handle(*g);
                *g = 0;
            }
        }
    }
}

#[cfg(windows)]
impl VddBackend for QlinkIddBackend {
    fn kind(&self) -> VddBackendKind {
        VddBackendKind::QlinkIdd
    }

    fn is_available(&self) -> bool {
        self.handle.lock().map(|g| *g != 0).unwrap_or(false)
    }

    fn add_monitor(
        &self,
        req: &CreateVirtualDisplayReq,
        gpu: Option<&SelectedRenderGpu>,
    ) -> Result<CreatedBackendSlot> {
        let h = *self.handle.lock().map_err(|_| anyhow!("vdd handle poisoned"))?;
        if h == 0 {
            bail!("QlinkSuperDisplay handle closed");
        }
        let input = QlinkVddAddMonitorIn {
            abi_version: QLINK_VDD_ABI_VERSION,
            width: req.width,
            height: req.height,
            refresh_hz: req.refresh_hz,
            hdr10: u32::from(req.hdr),
            render_luid_low: gpu.map(|g| g.luid_low).unwrap_or(0),
            render_luid_high: gpu.map(|g| g.luid_high).unwrap_or(0),
            flags: 0,
        };
        let mut output = QlinkVddAddMonitorOut::default();
        win_ioctl::ioctl_in_out(h, IOCTL_QLINK_VDD_ADD_MONITOR, &input, &mut output)?;
        Ok(CreatedBackendSlot {
            slot_id: output.slot_id,
            edid_serial: output.edid_serial,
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
        let h = *self.handle.lock().map_err(|_| anyhow!("vdd handle poisoned"))?;
        if h == 0 {
            bail!("QlinkSuperDisplay handle closed");
        }
        let input = QlinkVddUpdateModeIn {
            abi_version: QLINK_VDD_ABI_VERSION,
            slot_id,
            width,
            height,
            refresh_hz,
            hdr10: u32::from(hdr),
        };
        win_ioctl::ioctl_in(h, IOCTL_QLINK_VDD_UPDATE_MODE, &input)
    }

    fn remove_monitor(&self, slot_id: u32) -> Result<()> {
        let h = *self.handle.lock().map_err(|_| anyhow!("vdd handle poisoned"))?;
        if h == 0 {
            return Ok(());
        }
        let input = QlinkVddRemoveMonitorIn {
            abi_version: QLINK_VDD_ABI_VERSION,
            slot_id,
        };
        win_ioctl::ioctl_in(h, IOCTL_QLINK_VDD_REMOVE_MONITOR, &input)
    }

    fn remove_all(&self) -> Result<()> {
        self.remove_monitor(QLINK_VDD_SLOT_ALL)
    }

    fn query_dirty_rects(&self, slot_id: u32) -> Result<Option<VddDirtyRectsSnapshot>> {
        let h = *self.handle.lock().map_err(|_| anyhow!("vdd handle poisoned"))?;
        if h == 0 {
            return Ok(None);
        }
        let input = QlinkVddDirtyRectsIn {
            abi_version: QLINK_VDD_ABI_VERSION,
            slot_id,
        };
        let mut output = QlinkVddDirtyRectsOut::default();
        match win_ioctl::ioctl_in_out(h, IOCTL_QLINK_VDD_GET_DIRTY_RECTS, &input, &mut output) {
            Ok(()) => {
                if output.abi_version != QLINK_VDD_ABI_VERSION {
                    return Ok(None);
                }
                Ok(Some(VddDirtyRectsSnapshot::from_raw(output)))
            }
            Err(err) => {
                if win_ioctl::is_unsupported_or_missing_slot_error(&err) {
                    Ok(None)
                } else {
                    Err(err)
                }
            }
        }
    }
}

// ---------------------------------------------------------------------------
// 2. External Compatibility Backend A: Pre-installed Parsec VDD (Zero-Wait Track)
// ---------------------------------------------------------------------------

#[cfg(windows)]
pub struct ParsecVddBackend {
    handle: Mutex<isize>,
    stop_ping: Arc<AtomicBool>,
    slots: Mutex<Vec<u32>>,
}

#[cfg(windows)]
impl ParsecVddBackend {
    // Public Parsec VDD IOCTL codes (`FILE_DEVICE_UNKNOWN = 0x22`, `METHOD_BUFFERED = 0`, `FILE_ANY_ACCESS = 0`).
    const IOCTL_ADD: u32 = 0x0022_E004;
    const IOCTL_REMOVE: u32 = 0x0022_A008;
    const IOCTL_UPDATE: u32 = 0x0022_A00C;

    pub fn open() -> Result<Self> {
        let h = win_ioctl::open_parsec_interface_guid()?;
        let stop_ping = Arc::new(AtomicBool::new(false));
        let stop_bg = stop_ping.clone();
        let raw_h = h;
        // Parsec VDD requires periodic IOCTL_UPDATE pings; if the host crashes,
        // pings stop and the driver automatically unplugs all monitors within ~1s.
        let _ = std::thread::Builder::new()
            .name("qlink-parsec-vdd-ping".into())
            .spawn(move || {
                let empty = [0u8; 32];
                while !stop_bg.load(Ordering::Acquire) {
                    let _ = win_ioctl::ioctl_raw_in(raw_h, Self::IOCTL_UPDATE, &empty);
                    std::thread::sleep(std::time::Duration::from_millis(100));
                }
            });
        Ok(Self {
            handle: Mutex::new(h),
            stop_ping,
            slots: Mutex::new(Vec::new()),
        })
    }
}

#[cfg(windows)]
impl Drop for ParsecVddBackend {
    fn drop(&mut self) {
        let _ = self.remove_all();
        self.stop_ping.store(true, Ordering::Release);
        if let Ok(mut g) = self.handle.lock() {
            if *g != 0 {
                win_ioctl::close_handle(*g);
                *g = 0;
            }
        }
    }
}

#[cfg(windows)]
impl VddBackend for ParsecVddBackend {
    fn kind(&self) -> VddBackendKind {
        VddBackendKind::ParsecVdd
    }

    fn is_available(&self) -> bool {
        self.handle.lock().map(|g| *g != 0).unwrap_or(false)
    }

    fn add_monitor(
        &self,
        _req: &CreateVirtualDisplayReq,
        _gpu: Option<&SelectedRenderGpu>,
    ) -> Result<CreatedBackendSlot> {
        let h = *self.handle.lock().map_err(|_| anyhow!("parsec handle poisoned"))?;
        let input = [0u8; 32];
        let mut out_idx: i32 = -1;
        win_ioctl::ioctl_in_out(h, Self::IOCTL_ADD, &input, &mut out_idx)?;
        if out_idx < 0 {
            bail!("Parsec VDD IOCTL_ADD returned invalid display slot {out_idx}");
        }
        let slot_id = out_idx as u32;
        if let Ok(mut s) = self.slots.lock() {
            s.push(slot_id);
        }
        Ok(CreatedBackendSlot {
            slot_id,
            edid_serial: 0,
            backend: VddBackendKind::ParsecVdd,
            existing_monitor_uid: None,
        })
    }

    fn update_mode(
        &self,
        _slot_id: u32,
        _width: u32,
        _height: u32,
        _refresh_hz: u32,
        _hdr: bool,
    ) -> Result<()> {
        // Parsec VDD resolution changes are applied via ChangeDisplaySettingsExW at the manager layer.
        Ok(())
    }

    fn remove_monitor(&self, slot_id: u32) -> Result<()> {
        let h = *self.handle.lock().map_err(|_| anyhow!("parsec handle poisoned"))?;
        let mut buf = [0u8; 32];
        let be = (slot_id as u16).to_be_bytes();
        buf[1] = be[0];
        buf[2] = be[1];
        win_ioctl::ioctl_raw_in(h, Self::IOCTL_REMOVE, &buf)?;
        if let Ok(mut s) = self.slots.lock() {
            s.retain(|&id| id != slot_id);
        }
        Ok(())
    }

    fn remove_all(&self) -> Result<()> {
        let ids: Vec<u32> = self
            .slots
            .lock()
            .map(|g| g.clone())
            .unwrap_or_default();
        for id in ids {
            let _ = self.remove_monitor(id);
        }
        Ok(())
    }
}

// ---------------------------------------------------------------------------
// 3. External Compatibility Backend B: Existing MTT / IddSampleDriver Virtual Display
// ---------------------------------------------------------------------------

#[cfg(windows)]
pub struct MttPassiveBackend {
    monitor_uid: String,
}

#[cfg(windows)]
impl MttPassiveBackend {
    pub fn detect() -> Option<Self> {
        let entries = crate::ccd_guard::query_ccd_displays(true);
        let found = entries
            .into_iter()
            .find(|e| e.is_virtual_hint && !e.is_qlink_vdd)?;
        Some(Self {
            monitor_uid: found.monitor_uid,
        })
    }
}

#[cfg(windows)]
impl VddBackend for MttPassiveBackend {
    fn kind(&self) -> VddBackendKind {
        VddBackendKind::MttVdd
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
            edid_serial: 0,
            backend: VddBackendKind::MttVdd,
            existing_monitor_uid: Some(self.monitor_uid.clone()),
        })
    }

    fn update_mode(
        &self,
        _slot_id: u32,
        _width: u32,
        _height: u32,
        _refresh_hz: u32,
        _hdr: bool,
    ) -> Result<()> {
        Ok(())
    }

    fn remove_monitor(&self, _slot_id: u32) -> Result<()> {
        // Passive backend does not own driver lifetime; topology guard still restores physical screens.
        Ok(())
    }

    fn remove_all(&self) -> Result<()> {
        Ok(())
    }
}

#[cfg(windows)]
mod win_ioctl {
    use super::*;
    use crate::protocol::{
        QLINK_VDD_INTERFACE_GUID_DATA1, QLINK_VDD_INTERFACE_GUID_DATA2,
        QLINK_VDD_INTERFACE_GUID_DATA3, QLINK_VDD_INTERFACE_GUID_DATA4,
    };
    use std::ffi::c_void;
    use windows::core::{GUID, PCWSTR};
    use windows::Win32::Devices::DeviceAndDriverInstallation::{
        SetupDiDestroyDeviceInfoList, SetupDiEnumDeviceInterfaces, SetupDiGetClassDevsW,
        SetupDiGetDeviceInterfaceDetailW, DIGCF_DEVICEINTERFACE, DIGCF_PRESENT,
        SP_DEVICE_INTERFACE_DATA, SP_DEVICE_INTERFACE_DETAIL_DATA_W,
    };
    use windows::Win32::Foundation::{CloseHandle, GENERIC_READ, GENERIC_WRITE, HANDLE, INVALID_HANDLE_VALUE};
    use windows::Win32::Storage::FileSystem::{
        CreateFileW, FILE_ATTRIBUTE_NORMAL, FILE_SHARE_READ, FILE_SHARE_WRITE, OPEN_EXISTING,
    };
    use windows::Win32::System::IO::DeviceIoControl;

    pub fn open_device_path(path: &str) -> Result<isize> {
        let wide: Vec<u16> = path.encode_utf16().chain(std::iter::once(0)).collect();
        let h = unsafe {
            CreateFileW(
                PCWSTR(wide.as_ptr()),
                GENERIC_READ.0 | GENERIC_WRITE.0,
                FILE_SHARE_READ | FILE_SHARE_WRITE,
                None,
                OPEN_EXISTING,
                FILE_ATTRIBUTE_NORMAL,
                None,
            )
        }?;
        if h == INVALID_HANDLE_VALUE {
            bail!("CreateFileW('{path}') returned INVALID_HANDLE_VALUE");
        }
        Ok(h.0 as isize)
    }

    pub fn open_qlink_interface_guid() -> Result<isize> {
        let guid = GUID::from_values(
            QLINK_VDD_INTERFACE_GUID_DATA1,
            QLINK_VDD_INTERFACE_GUID_DATA2,
            QLINK_VDD_INTERFACE_GUID_DATA3,
            QLINK_VDD_INTERFACE_GUID_DATA4,
        );
        open_first_device_interface(&guid)
    }

    pub fn open_parsec_interface_guid() -> Result<isize> {
        // Parsec VDD device interface GUID: {00b41627-04c4-429e-a26e-0265cf50c8fa}
        let guid = GUID::from_values(
            0x00b4_1627,
            0x04c4,
            0x429e,
            [0xa2, 0x6e, 0x02, 0x65, 0xcf, 0x50, 0xc8, 0xfa],
        );
        open_first_device_interface(&guid)
    }

    fn open_first_device_interface(guid: &GUID) -> Result<isize> {
        unsafe {
            let dev_info = SetupDiGetClassDevsW(
                Some(guid),
                None,
                None,
                DIGCF_PRESENT | DIGCF_DEVICEINTERFACE,
            )?;
            let mut iface_data = SP_DEVICE_INTERFACE_DATA {
                cbSize: std::mem::size_of::<SP_DEVICE_INTERFACE_DATA>() as u32,
                ..Default::default()
            };
            let ok = SetupDiEnumDeviceInterfaces(dev_info, None, guid, 0, &mut iface_data);
            if ok.is_err() {
                let _ = SetupDiDestroyDeviceInfoList(dev_info);
                bail!("no active device interface found for GUID");
            }
            let mut required = 0u32;
            let _ = SetupDiGetDeviceInterfaceDetailW(
                dev_info,
                &iface_data,
                None,
                0,
                Some(&mut required),
                None,
            );
            if required == 0 {
                let _ = SetupDiDestroyDeviceInfoList(dev_info);
                bail!("SetupDiGetDeviceInterfaceDetailW returned 0 size");
            }
            let mut buf = vec![0u8; required as usize];
            let detail = buf.as_mut_ptr() as *mut SP_DEVICE_INTERFACE_DETAIL_DATA_W;
            (*detail).cbSize = std::mem::size_of::<SP_DEVICE_INTERFACE_DETAIL_DATA_W>() as u32;
            let res = SetupDiGetDeviceInterfaceDetailW(
                dev_info,
                &iface_data,
                Some(detail),
                required,
                None,
                None,
            );
            let _ = SetupDiDestroyDeviceInfoList(dev_info);
            res?;
            let path_ptr = &(*detail).DevicePath as *const u16;
            let mut len = 0usize;
            while *path_ptr.add(len) != 0 {
                len += 1;
            }
            let path = String::from_utf16_lossy(std::slice::from_raw_parts(path_ptr, len));
            open_device_path(&path)
        }
    }

    pub fn close_handle(raw: isize) {
        if raw != 0 {
            unsafe {
                let _ = CloseHandle(HANDLE(raw as *mut c_void));
            }
        }
    }

    pub fn ioctl_ping(raw: isize, code: u32) -> Result<()> {
        let mut bytes = 0u32;
        unsafe {
            DeviceIoControl(
                HANDLE(raw as *mut c_void),
                code,
                None,
                0,
                None,
                0,
                Some(&mut bytes),
                None,
            )?;
        }
        Ok(())
    }

    pub fn ioctl_out<O>(raw: isize, code: u32, output: &mut O) -> Result<()> {
        let mut bytes = 0u32;
        unsafe {
            DeviceIoControl(
                HANDLE(raw as *mut c_void),
                code,
                None,
                0,
                Some(output as *mut O as *mut c_void),
                std::mem::size_of::<O>() as u32,
                Some(&mut bytes),
                None,
            )?;
        }
        Ok(())
    }

    pub fn ioctl_in<I>(raw: isize, code: u32, input: &I) -> Result<()> {
        let mut bytes = 0u32;
        unsafe {
            DeviceIoControl(
                HANDLE(raw as *mut c_void),
                code,
                Some(input as *const I as *const c_void),
                std::mem::size_of::<I>() as u32,
                None,
                0,
                Some(&mut bytes),
                None,
            )?;
        }
        Ok(())
    }

    pub fn ioctl_raw_in(raw: isize, code: u32, input: &[u8]) -> Result<()> {
        let mut bytes = 0u32;
        unsafe {
            DeviceIoControl(
                HANDLE(raw as *mut c_void),
                code,
                Some(input.as_ptr() as *const c_void),
                input.len() as u32,
                None,
                0,
                Some(&mut bytes),
                None,
            )?;
        }
        Ok(())
    }

    pub fn ioctl_in_out<I, O>(raw: isize, code: u32, input: &I, output: &mut O) -> Result<()> {
        let mut bytes = 0u32;
        unsafe {
            DeviceIoControl(
                HANDLE(raw as *mut c_void),
                code,
                Some(input as *const I as *const c_void),
                std::mem::size_of::<I>() as u32,
                Some(output as *mut O as *mut c_void),
                std::mem::size_of::<O>() as u32,
                Some(&mut bytes),
                None,
            )?;
        }
        Ok(())
    }

    /// 旧版驱动不支持 `0x805`（`ERROR_INVALID_FUNCTION` / `ERROR_NOT_SUPPORTED` /
    /// `STATUS_INVALID_DEVICE_REQUEST`）或 slot 已拔除（`ERROR_NOT_FOUND`）时优雅回落 `Ok(None)`。
    pub fn is_unsupported_or_missing_slot_error(err: &anyhow::Error) -> bool {
        if let Some(win_err) = err.downcast_ref::<windows::core::Error>() {
            return is_legacy_ioctl_hresult(win_err.code().0);
        }
        false
    }
}

/// Pure helper (platform-agnostic for unit testing) checking Win32/NTSTATUS codes for unsupported `0x805`.
pub(crate) fn is_legacy_ioctl_hresult(hresult: i32) -> bool {
    const HRESULT_ERROR_INVALID_FUNCTION: i32 = 0x8007_0001_u32 as i32;
    const HRESULT_ERROR_NOT_SUPPORTED: i32 = 0x8007_0032_u32 as i32;
    const HRESULT_ERROR_INVALID_PARAMETER: i32 = 0x8007_0057_u32 as i32;
    const HRESULT_ERROR_NOT_FOUND: i32 = 0x8007_0490_u32 as i32;
    const NT_STATUS_INVALID_DEVICE_REQUEST: i32 = 0xC000_0010_u32 as i32;
    matches!(
        hresult,
        HRESULT_ERROR_INVALID_FUNCTION
            | HRESULT_ERROR_NOT_SUPPORTED
            | HRESULT_ERROR_INVALID_PARAMETER
            | HRESULT_ERROR_NOT_FOUND
            | NT_STATUS_INVALID_DEVICE_REQUEST
    )
}
