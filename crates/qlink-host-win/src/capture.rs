//! Windows Full-Frame Desktop Capture:
//!   Primary  : DXGI Desktop Duplication (`IDXGIOutputDuplication` — zero-copy VRAM texture path)
//!   Secondary: Windows Graphics Capture (`WGC` — zero-copy VRAM 60/120/144Hz on Optimus hybrid-GPU
//!              laptops, HDR 10-bit displays, and virtual IDD adapters where DXGI returns 0x887A0004!)
//!   Fallback : Persistent `CreateDIBSection` GDI `BitBlt` (works even under RDP / UAC / locked desktop)

use anyhow::{anyhow, Result};

pub struct CapturedFrame {
    pub width: u32,
    pub height: u32,
    pub stride: usize,
    pub bgra: Vec<u8>,
}

#[cfg(windows)]
fn propagate_device_lost_if_removed(
    stage: &'static str,
    device: &windows::Win32::Graphics::Direct3D11::ID3D11Device,
    err: anyhow::Error,
) -> anyhow::Error {
    if err.downcast_ref::<qlink_win_codec::GpuDeviceLostError>().is_some() {
        return err;
    }
    if let Some(reason) = qlink_win_codec::device_removed_reason(device) {
        if qlink_win_codec::is_dxgi_device_lost_hr(reason) {
            return anyhow!(qlink_win_codec::GpuDeviceLostError {
                stage,
                hr: reason,
                removed_reason: Some(reason),
            });
        }
    }
    err
}

#[cfg(windows)]
fn classify_dxgi_acquire_error(
    stage: &'static str,
    device: &windows::Win32::Graphics::Direct3D11::ID3D11Device,
    e: windows::core::Error,
) -> anyhow::Error {
    if let Some(dev_lost) =
        qlink_win_codec::check_dxgi_device_lost(stage, e.code().0, Some(device))
    {
        return anyhow!(dev_lost);
    }
    anyhow!("DXGI AcquireNextFrame failed: {e}")
}

#[cfg(windows)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DxgiAcquireOutcome {
    /// Desktop pixels changed and were copied straight into the GPU converter's VRAM texture.
    Updated,
    /// Only hardware pointer metadata changed (desktop pixels untouched).
    PointerOnly,
    /// No new desktop frame within `timeout_ms`.
    Timeout,
}

#[cfg(windows)]
pub enum WinCapturer {
    Dxgi(DxgiCapturer),
    Wgc(WgcCapturer),
    Gdi(GdiCapturer),
}

#[cfg(windows)]
impl WinCapturer {
    /// Virtual IDD displays (Parsec VDD, Qlink SuperDisplay, MTT VDD) often return `S_OK` from
    /// `IDXGIOutputDuplication::DuplicateOutput1` on hybrid-GPU laptops while `AcquireNextFrame`
    /// stalls at `DXGI_ERROR_WAIT_TIMEOUT` (0 fps) forever. WGC hooks DWM directly on the primary
    /// hardware GPU (e.g. RTX 3060) for true same-GPU zero-copy NVENC.
    pub fn prefers_wgc_for_display(display_index: u32) -> bool {
        // Microsoft's Windows.Graphics.Capture security model forbids capturing WinSta0\Winlogon
        // (returning stale pre-lock frames or all-black #000000 textures). Always use DXGI/GDI while locked.
        if crate::system_ops::is_workstation_locked() {
            return false;
        }
        let mgr = qlink_vdd::VirtualDisplayManager::global();
        if mgr.is_solo_mode_active() || !mgr.status_snapshot().active_monitor_uids.is_empty() {
            return true;
        }
        crate::system_ops::enumerate_displays()
            .iter()
            .any(|d| d.index == display_index && d.is_virtual)
    }

    pub fn open_wgc_or_gdi(display_index: u32) -> Result<Self> {
        if !crate::system_ops::is_workstation_locked() {
            match WgcCapturer::open(display_index) {
                Ok(wgc) => {
                    tracing::info!(
                        adapter = %wgc.adapter_name,
                        origin = format!("({}, {})", wgc.origin_x, wgc.origin_y),
                        width = wgc.width,
                        height = wgc.height,
                        "Opened zero-copy WGC VRAM capture"
                    );
                    return Ok(Self::Wgc(wgc));
                }
                Err(wgc_err) => {
                    tracing::warn!(
                        wgc_err = %wgc_err,
                        "WGC capture unavailable; falling back to GDI BitBlt capture"
                    );
                }
            }
        }
        let g = GdiCapturer::open_display(display_index)?;
        Ok(Self::Gdi(g))
    }

    /// Resolves the physical primary display index (preferring `is_primary && !is_virtual`,
    /// then first `!is_virtual`, then `is_primary`, then first display, fallback `0`) so
    /// Winlogon lock-screen and first-frame self-heal capture never target an invalid index.
    pub fn primary_physical_display_index() -> u32 {
        let displays = crate::system_ops::enumerate_displays();
        displays
            .iter()
            .find(|d| d.is_primary && !d.is_virtual)
            .or_else(|| displays.iter().find(|d| !d.is_virtual))
            .or_else(|| displays.iter().find(|d| d.is_primary))
            .or_else(|| displays.first())
            .map(|d| d.index)
            .unwrap_or(0)
    }

    pub fn open(display_index: u32) -> Result<Self> {
        let locked = crate::system_ops::is_workstation_locked();
        let effective_display = if locked {
            let phys = Self::primary_physical_display_index();
            if phys != display_index {
                tracing::info!(
                    requested = display_index,
                    effective = phys,
                    "Workstation locked (Winlogon); redirecting capture to physical primary display"
                );
            }
            phys
        } else {
            display_index
        };
        if !locked && Self::prefers_wgc_for_display(effective_display) {
            match WgcCapturer::open(effective_display) {
                Ok(wgc) => {
                    tracing::info!(
                        adapter = %wgc.adapter_name,
                        origin = format!("({}, {})", wgc.origin_x, wgc.origin_y),
                        width = wgc.width,
                        height = wgc.height,
                        display_index = effective_display,
                        "Virtual/VDD display detected; opened zero-copy WGC VRAM capture first!"
                    );
                    return Ok(Self::Wgc(wgc));
                }
                Err(wgc_err) => {
                    tracing::warn!(
                        display_index = effective_display,
                        wgc_err = %wgc_err,
                        "WGC-first failed on virtual display; falling back to DXGI/GDI"
                    );
                }
            }
        }
        match DxgiCapturer::open(effective_display) {
            Ok(d) => {
                tracing::info!(
                    adapter = %d.adapter_name,
                    origin = format!("({}, {})", d.origin_x, d.origin_y),
                    width = d.width,
                    height = d.height,
                    locked,
                    "Opened DXGI Desktop Duplication capture"
                );
                Ok(Self::Dxgi(d))
            }
            Err(dxgi_err) => {
                if !locked {
                    match WgcCapturer::open(effective_display) {
                        Ok(wgc) => {
                            tracing::info!(
                                adapter = %wgc.adapter_name,
                                origin = format!("({}, {})", wgc.origin_x, wgc.origin_y),
                                width = wgc.width,
                                height = wgc.height,
                                dxgi_err = %dxgi_err,
                                "DXGI unavailable (hybrid-GPU/Optimus); opened zero-copy WGC VRAM capture!"
                            );
                            return Ok(Self::Wgc(wgc));
                        }
                        Err(wgc_err) => {
                            tracing::warn!(
                                dxgi_err = %dxgi_err,
                                wgc_err = %wgc_err,
                                "DXGI & WGC capture unavailable; falling back to GDI BitBlt capture"
                            );
                        }
                    }
                } else {
                    tracing::info!(
                        dxgi_err = %dxgi_err,
                        effective_display,
                        "Workstation locked (Winlogon); skipping WGC and falling back directly to GDI BitBlt on physical primary display"
                    );
                }
                let g = GdiCapturer::open_display(effective_display)?;
                tracing::info!(
                    origin = format!("({}, {})", g.origin_x, g.origin_y),
                    width = g.width,
                    height = g.height,
                    effective_display,
                    "Opened persistent DIBSection GDI BitBlt capture"
                );
                Ok(Self::Gdi(g))
            }
        }
    }

    pub fn rect(&self) -> (i32, i32, u32, u32) {
        match self {
            Self::Dxgi(d) => (d.origin_x, d.origin_y, d.width, d.height),
            Self::Wgc(w) => (w.origin_x, w.origin_y, w.width, w.height),
            Self::Gdi(g) => (g.origin_x, g.origin_y, g.width, g.height),
        }
    }

    pub fn d3d11_device(&self) -> Option<&windows::Win32::Graphics::Direct3D11::ID3D11Device> {
        match self {
            Self::Dxgi(d) => Some(&d.device),
            Self::Wgc(w) => Some(&w.device),
            Self::Gdi(_) => None,
        }
    }

    pub fn is_gdi(&self) -> bool {
        matches!(self, Self::Gdi(_))
    }

    /// Hard gate for R7 native hardware cursor passthrough:
    /// - DXGI Desktop Duplication always keeps hardware pointer separate from the desktop texture.
    /// - WGC ONLY omits the cursor when `SetIsCursorCaptureEnabled(false)` returned `Ok(())`!
    ///   (Older Windows 10 builds return `E_NOTIMPL`/`Err`; returning `false` here prevents double cursor!)
    /// - GDI `BitBlt` (without `CAPTUREBLT`) does not bake the hardware mouse cursor.
    pub fn supports_cursor_omission(&self) -> bool {
        match self {
            Self::Dxgi(_) => true,
            Self::Wgc(w) => w.cursor_capture_disabled,
            Self::Gdi(_) => true,
        }
    }

    pub fn mode_label(&self) -> &'static str {
        match self {
            Self::Dxgi(_) => "DXGI",
            Self::Wgc(_) => "WGC",
            Self::Gdi(_) => "GDI",
        }
    }

    /// Detects dead/closed WGC monitors, resized displays, or virtual<->physical topology transitions
    /// so a silent `Timeout` loop can NEVER freeze the stream at 15Hz keepalive forever!
    pub fn check_topology_stale(&self, display_index: u32) -> Option<&'static str> {
        match self {
            Self::Wgc(w) => {
                if !w.is_monitor_alive() {
                    return Some("wgc_monitor_closed_or_resized");
                }
                if let Some((rx, ry, rw, rh)) = GdiCapturer::query_display_rect(display_index) {
                    if (rx, ry, rw as u32, rh as u32) != (w.origin_x, w.origin_y, w.width, w.height) {
                        return Some("wgc_display_rect_changed");
                    }
                }
                None
            }
            Self::Dxgi(d) => {
                if let Some((rx, ry, rw, rh)) = GdiCapturer::query_display_rect(display_index) {
                    if (rx, ry, rw as u32, rh as u32) != (d.origin_x, d.origin_y, d.width, d.height) {
                        return Some("dxgi_display_rect_changed");
                    }
                }
                None
            }
            Self::Gdi(_) => None,
        }
    }

    pub fn last_damage_ratio(&self) -> f32 {
        match self {
            Self::Dxgi(d) => d.last_damage_ratio,
            Self::Wgc(_) | Self::Gdi(_) => 0.25,
        }
    }

    /// Acquires the next desktop frame into CPU BGRA (fallback path).
    pub fn acquire_next(&mut self, timeout_ms: u32) -> Result<Option<CapturedFrame>> {
        match self {
            Self::Dxgi(d) => d.acquire_next(timeout_ms),
            Self::Wgc(w) => w.acquire_next(timeout_ms),
            Self::Gdi(g) => g.capture().map(Some),
        }
    }
}

#[cfg(windows)]
pub struct DxgiCapturer {
    device: windows::Win32::Graphics::Direct3D11::ID3D11Device,
    context: windows::Win32::Graphics::Direct3D11::ID3D11DeviceContext,
    duplication: windows::Win32::Graphics::Dxgi::IDXGIOutputDuplication,
    staging: Option<windows::Win32::Graphics::Direct3D11::ID3D11Texture2D>,
    pub adapter_name: String,
    pub origin_x: i32,
    pub origin_y: i32,
    pub width: u32,
    pub height: u32,
    pub last_damage_ratio: f32,
    is_rotated: bool,
    dirty_rect_buf: Vec<windows::Win32::Foundation::RECT>,
    move_rect_buf: Vec<windows::Win32::Graphics::Dxgi::DXGI_OUTDUPL_MOVE_RECT>,
}

#[cfg(windows)]
impl DxgiCapturer {
    pub fn open(display_index: u32) -> Result<Self> {
        use windows::Win32::Graphics::Dxgi::*;

        unsafe {
            // Hybrid-GPU fix (NVIDIA dGPU + AMD/Intel iGPU laptops, plus virtual IDD adapters):
            // DuplicateOutput returns DXGI_ERROR_UNSUPPORTED (0x887A0004) when the D3D11 device lives on
            // a different adapter than the one scanning out the monitor. Locate the exact adapter+output
            // whose desktop rect matches the GDI display index and create the device ON that adapter.
            let gdi_rect = GdiCapturer::query_display_rect(display_index);
            // Optimus laptops: the dGPU can report the iGPU's panel as a "cross-adapter" output on which
            // duplication always fails with DXGI_ERROR_UNSUPPORTED. Enumerate MINIMUM_POWER first (iGPU
            // owns the panel), then the default order, and try every candidate output until one works.
            let mut candidates: Vec<(IDXGIAdapter1, IDXGIOutput)> = Vec::new();
            let mut flat: Vec<(IDXGIAdapter1, IDXGIOutput)> = Vec::new();
            let mut seen: Vec<(u32, i32)> = Vec::new();
            let mut push = |adapter: &IDXGIAdapter1,
                            candidates: &mut Vec<(IDXGIAdapter1, IDXGIOutput)>,
                            flat: &mut Vec<(IDXGIAdapter1, IDXGIOutput)>,
                            collect_flat: bool| {
                let luid = adapter
                    .GetDesc1()
                    .map(|d| (d.AdapterLuid.LowPart, d.AdapterLuid.HighPart))
                    .unwrap_or((0, 0));
                let dup = seen.contains(&luid);
                if !dup {
                    seen.push(luid);
                }
                let mut oi = 0u32;
                while let Ok(out) = adapter.EnumOutputs(oi) {
                    oi += 1;
                    let Ok(d) = out.GetDesc() else { continue };
                    if !d.AttachedToDesktop.as_bool() {
                        continue;
                    }
                    let r = d.DesktopCoordinates;
                    let rect = (r.left, r.top, r.right - r.left, r.bottom - r.top);
                    if !dup && Some(rect) == gdi_rect {
                        candidates.push((adapter.clone(), out.clone()));
                    }
                    if collect_flat {
                        flat.push((adapter.clone(), out));
                    }
                }
            };
            if let Ok(f6) = CreateDXGIFactory1::<IDXGIFactory6>() {
                let mut ai = 0u32;
                while let Ok(adapter) = f6.EnumAdapterByGpuPreference::<IDXGIAdapter1>(
                    ai,
                    DXGI_GPU_PREFERENCE_MINIMUM_POWER,
                ) {
                    ai += 1;
                    push(&adapter, &mut candidates, &mut flat, false);
                }
            }
            let factory: IDXGIFactory1 = CreateDXGIFactory1()?;
            let mut ai = 0u32;
            while let Ok(adapter) = factory.EnumAdapters1(ai) {
                ai += 1;
                push(&adapter, &mut candidates, &mut flat, true);
            }
            if candidates.is_empty() {
                if let Some(c) = flat.get(display_index as usize).cloned() {
                    candidates.push(c);
                }
            }
            if candidates.is_empty() {
                return Err(anyhow!("no DXGI output for display {display_index}"));
            }
            let mut errors = Vec::new();
            for (adapter, output) in candidates {
                match Self::open_on(&adapter, &output, display_index) {
                    Ok(c) => return Ok(c),
                    Err(e) => errors.push(e.to_string()),
                }
            }
            Err(anyhow!("{}", errors.join(" | ")))
        }
    }

    unsafe fn open_on(
        adapter: &windows::Win32::Graphics::Dxgi::IDXGIAdapter1,
        output: &windows::Win32::Graphics::Dxgi::IDXGIOutput,
        display_index: u32,
    ) -> Result<Self> {
        use windows::core::Interface;
        use windows::Win32::Graphics::Direct3D::*;
        use windows::Win32::Graphics::Direct3D11::*;
        use windows::Win32::Graphics::Dxgi::*;
        {
            let mut device = None;
            let mut context = None;
            let feature_levels = [D3D_FEATURE_LEVEL_11_1, D3D_FEATURE_LEVEL_11_0];
            D3D11CreateDevice(
                adapter,
                D3D_DRIVER_TYPE_UNKNOWN,
                None,
                D3D11_CREATE_DEVICE_BGRA_SUPPORT | D3D11_CREATE_DEVICE_VIDEO_SUPPORT,
                Some(&feature_levels),
                D3D11_SDK_VERSION,
                Some(&mut device),
                None,
                Some(&mut context),
            )
            .map_err(|e| anyhow!("D3D11CreateDevice failed: {e}"))?;

            let device = device.ok_or_else(|| anyhow!("D3D11 device missing"))?;
            let context = context.ok_or_else(|| anyhow!("D3D11 context missing"))?;
            // Required so Media Foundation hardware MFTs can safely share this D3D11 device
            // via IMFDXGIDeviceManager for zero-copy VRAM encoding.
            if let Ok(mt) = device.cast::<ID3D11Multithread>() {
                let _ = mt.SetMultithreadProtected(true);
            }
            let adapter_name = adapter
                .GetDesc1()
                .map(|d| {
                    String::from_utf16_lossy(&d.Description)
                        .trim_end_matches('\0')
                        .to_string()
                })
                .unwrap_or_default();
            let output1: IDXGIOutput1 = output.cast()?;
            let desc = output.GetDesc()?;
            let origin_x = desc.DesktopCoordinates.left;
            let origin_y = desc.DesktopCoordinates.top;
            let width = (desc.DesktopCoordinates.right - desc.DesktopCoordinates.left).max(1) as u32;
            let height =
                (desc.DesktopCoordinates.bottom - desc.DesktopCoordinates.top).max(1) as u32;
            // Prefer IDXGIOutput5::DuplicateOutput1 with explicit BGRA8 so Windows DWM automatically
            // tone-maps HDR/10-bit/WCG displays into 8-bit sRGB BGRA for zero-copy VideoProcessorBlt,
            // falling back to IDXGIOutput1::DuplicateOutput when IDXGIOutput5 is unavailable.
            let duplication = {
                use windows::Win32::UI::HiDpi::{
                    SetThreadDpiAwarenessContext, DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2,
                };
                let prev = SetThreadDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
                let dup1 = output.cast::<IDXGIOutput5>().and_then(|o5| {
                    o5.DuplicateOutput1(
                        &device,
                        0,
                        &[windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_B8G8R8A8_UNORM],
                    )
                });
                if !prev.is_invalid() {
                    SetThreadDpiAwarenessContext(prev);
                }
                match dup1 {
                    Ok(d) => d,
                    Err(e1) => output1.DuplicateOutput(&device).map_err(|e2| {
                        anyhow!(
                            "DXGI DuplicateOutput1 failed (display {display_index}, adapter '{adapter_name}'): {e1}; DuplicateOutput: {e2}"
                        )
                    })?,
                }
            };
            let dupl_desc = duplication.GetDesc();
            let is_rotated = dupl_desc.Rotation
                != windows::Win32::Graphics::Dxgi::Common::DXGI_MODE_ROTATION_IDENTITY;
            tracing::info!(
                adapter = %adapter_name,
                display_index,
                is_rotated,
                "DXGI duplication bound to owning adapter"
            );

            Ok(Self {
                device,
                context,
                duplication,
                staging: None,
                adapter_name,
                origin_x,
                origin_y,
                width,
                height,
                last_damage_ratio: 0.0,
                is_rotated,
                dirty_rect_buf: Vec::with_capacity(64),
                move_rect_buf: Vec::with_capacity(64),
            })
        }
    }

    /// Zero-copy VRAM acquisition: copies the acquired desktop texture directly into `gpu`'s
    /// `clean_desktop` texture on the same D3D11 device and immediately releases the DXGI frame
    /// (<0.1ms lock duration, zero CPU readback!).
    #[cfg_attr(not(test), allow(dead_code))]
    pub fn acquire_to_gpu(
        &mut self,
        timeout_ms: u32,
        gpu: &qlink_win_codec::gpu_convert::GpuConverter,
    ) -> Result<DxgiAcquireOutcome> {
        use windows::core::Interface;
        use windows::Win32::Graphics::Direct3D11::ID3D11Texture2D;
        use windows::Win32::Graphics::Dxgi::*;

        unsafe {
            let mut info = DXGI_OUTDUPL_FRAME_INFO::default();
            let mut resource = None;
            match self
                .duplication
                .AcquireNextFrame(timeout_ms, &mut info, &mut resource)
            {
                Ok(()) => {}
                Err(e) if e.code() == DXGI_ERROR_WAIT_TIMEOUT => {
                    return Ok(DxgiAcquireOutcome::Timeout);
                }
                Err(e) => {
                    return Err(classify_dxgi_acquire_error(
                        "dxgi_acquire_to_gpu",
                        &self.device,
                        e,
                    ));
                }
            }

            let res = (|| -> Result<DxgiAcquireOutcome> {
                // Skip desktop VRAM copy on pure hardware-pointer movement once we already hold
                // a valid clean desktop texture (cursor_overlay handles cursor updates cleanly).
                if info.LastPresentTime == 0
                    && info.TotalMetadataBufferSize == 0
                    && gpu.has_desktop_frame()
                {
                    return Ok(DxgiAcquireOutcome::PointerOnly);
                }
                let resource = resource.ok_or_else(|| anyhow!("missing desktop resource"))?;
                let tex: ID3D11Texture2D = resource.cast()?;
                let _ = gpu.upload_desktop_texture_hdr_aware(&tex, 240.0)?;
                Ok(DxgiAcquireOutcome::Updated)
            })();

            let _ = self.duplication.ReleaseFrame();
            res.map_err(|err| propagate_device_lost_if_removed("dxgi_acquire_to_gpu", &self.device, err))
        }
    }

    /// Phase 3A.3 (R12): Zero-copy VRAM acquisition directly into a 4-slot `VramInputRing`!
    /// Holds the DXGI frame & D3D11 immediate context for `<0.3ms` (typically ~80us) and
    /// immediately returns to VSync capture while the dedicated Encode thread converts & encodes.
    /// Automatically tone-maps Windows HDR 10-bit/FP16 desktops in VRAM via `hdr_converter`.
    pub fn acquire_to_vram_ring(
        &mut self,
        timeout_ms: u32,
        ring: &qlink_win_codec::vram_ring::VramInputRing,
        hdr_converter: &qlink_win_codec::gpu_convert::GpuConverter,
        mut meta: qlink_win_codec::vram_ring::CapturedSlotMeta,
    ) -> Result<DxgiAcquireOutcome> {
        use windows::core::Interface;
        use windows::Win32::Graphics::Direct3D11::ID3D11Texture2D;
        use windows::Win32::Graphics::Dxgi::*;

        meta.clear_dirty_rects();
        unsafe {
            let mut info = DXGI_OUTDUPL_FRAME_INFO::default();
            let mut resource = None;
            match self
                .duplication
                .AcquireNextFrame(timeout_ms, &mut info, &mut resource)
            {
                Ok(()) => {}
                Err(e) if e.code() == DXGI_ERROR_WAIT_TIMEOUT => {
                    return Ok(DxgiAcquireOutcome::Timeout);
                }
                Err(e) => {
                    return Err(classify_dxgi_acquire_error(
                        "dxgi_acquire_to_vram_ring",
                        &self.device,
                        e,
                    ));
                }
            }

            let res = (|| -> Result<DxgiAcquireOutcome> {
                if info.LastPresentTime == 0
                    && info.TotalMetadataBufferSize == 0
                    && ring.has_published_frame()
                {
                    self.last_damage_ratio = 0.0;
                    return Ok(DxgiAcquireOutcome::PointerOnly);
                }
                let damage_ratio = if info.TotalMetadataBufferSize > 0 {
                    let rect_sz = std::mem::size_of::<windows::Win32::Foundation::RECT>() as u32;
                    let max_rects = (info.TotalMetadataBufferSize / rect_sz).clamp(1, 512) as usize;
                    if self.dirty_rect_buf.len() < max_rects {
                        self.dirty_rect_buf.resize(
                            max_rects,
                            windows::Win32::Foundation::RECT::default(),
                        );
                    }
                    let move_sz = std::mem::size_of::<DXGI_OUTDUPL_MOVE_RECT>() as u32;
                    let max_moves = (info.TotalMetadataBufferSize / move_sz).clamp(1, 512) as usize;
                    if self.move_rect_buf.len() < max_moves {
                        self.move_rect_buf
                            .resize(max_moves, DXGI_OUTDUPL_MOVE_RECT::default());
                    }

                    let mut dirty_px: u64 = 0;
                    let mut slot_rects = [qlink_win_codec::vram_ring::DirtyRect::default();
                        qlink_win_codec::vram_ring::MAX_SLOT_DIRTY_RECTS];
                    let mut slot_n = 0usize;
                    let mut got_any_rects = false;
                    let mut more_data_overflow = false;

                    let mut push_rect = |r: windows::Win32::Foundation::RECT| {
                        let w = (i64::from(r.right) - i64::from(r.left)).max(0) as u64;
                        let h = (i64::from(r.bottom) - i64::from(r.top)).max(0) as u64;
                        dirty_px = dirty_px.saturating_add(w.saturating_mul(h));
                        let raw = qlink_win_codec::vram_ring::DirtyRect::new(
                            r.left.max(0) as u32,
                            r.top.max(0) as u32,
                            r.right.max(0) as u32,
                            r.bottom.max(0) as u32,
                        );
                        if let Some(clamped) = raw.clamp_to_bounds(self.width, self.height) {
                            if slot_n < slot_rects.len() {
                                slot_rects[slot_n] = clamped;
                                slot_n += 1;
                            } else {
                                let last = slot_rects.len() - 1;
                                slot_rects[last] = slot_rects[last].union(clamped);
                            }
                        }
                    };

                    let buf_bytes = (self.dirty_rect_buf.len() * rect_sz as usize) as u32;
                    let mut req_bytes = 0u32;
                    match self.duplication.GetFrameDirtyRects(
                        buf_bytes,
                        self.dirty_rect_buf.as_mut_ptr(),
                        &mut req_bytes,
                    ) {
                        Ok(()) if req_bytes > 0 => {
                            got_any_rects = true;
                            let count = (req_bytes as usize / rect_sz as usize)
                                .min(self.dirty_rect_buf.len());
                            for &r in &self.dirty_rect_buf[..count] {
                                push_rect(r);
                            }
                        }
                        Err(e) if e.code() == DXGI_ERROR_MORE_DATA => {
                            more_data_overflow = true;
                        }
                        _ => {}
                    }

                    if !more_data_overflow {
                        let move_buf_bytes = (self.move_rect_buf.len() * move_sz as usize) as u32;
                        let mut move_req_bytes = 0u32;
                        match self.duplication.GetFrameMoveRects(
                            move_buf_bytes,
                            self.move_rect_buf.as_mut_ptr(),
                            &mut move_req_bytes,
                        ) {
                            Ok(()) if move_req_bytes > 0 => {
                                got_any_rects = true;
                                let move_count = (move_req_bytes as usize / move_sz as usize)
                                    .min(self.move_rect_buf.len());
                                for m in &self.move_rect_buf[..move_count] {
                                    push_rect(m.DestinationRect);
                                }
                            }
                            Err(e) if e.code() == DXGI_ERROR_MORE_DATA => {
                                more_data_overflow = true;
                            }
                            _ => {}
                        }
                    }

                    if more_data_overflow {
                        // Overflowed metadata buffer -> treat as full-frame damage and skip ROI cleanly.
                        meta.clear_dirty_rects();
                        1.0
                    } else if got_any_rects {
                        // Rotated outputs misalign DXGI dirty rect coords vs rotated texture; disable ROI cleanly.
                        if self.is_rotated {
                            meta.clear_dirty_rects();
                        } else if slot_n > 0 {
                            meta.set_dirty_rects(&slot_rects[..slot_n], self.width, self.height);
                        }
                        let total_px = u64::from(self.width.max(1)) * u64::from(self.height.max(1));
                        (dirty_px as f32 / total_px as f32).clamp(0.0, 1.0)
                    } else {
                        0.25
                    }
                } else {
                    0.25
                };
                self.last_damage_ratio = damage_ratio;
                let resource = resource.ok_or_else(|| anyhow!("missing desktop resource"))?;
                let tex: ID3D11Texture2D = resource.cast()?;
                ring.publish_with_hdr_fallback(&tex, hdr_converter, 240.0, meta)?;
                Ok(DxgiAcquireOutcome::Updated)
            })();

            let _ = self.duplication.ReleaseFrame();
            res.map_err(|err| propagate_device_lost_if_removed("dxgi_acquire_to_vram_ring", &self.device, err))
        }
    }

    pub fn acquire_next(&mut self, timeout_ms: u32) -> Result<Option<CapturedFrame>> {
        use windows::core::Interface;
        use windows::Win32::Graphics::Direct3D11::*;
        use windows::Win32::Graphics::Dxgi::*;

        unsafe {
            let mut info = DXGI_OUTDUPL_FRAME_INFO::default();
            let mut resource = None;
            match self
                .duplication
                .AcquireNextFrame(timeout_ms, &mut info, &mut resource)
            {
                Ok(()) => {}
                Err(e) if e.code() == DXGI_ERROR_WAIT_TIMEOUT => return Ok(None),
                Err(e) => {
                    return Err(classify_dxgi_acquire_error(
                        "dxgi_acquire_next",
                        &self.device,
                        e,
                    ));
                }
            }

            let res = (|| -> Result<CapturedFrame> {
                let resource = resource.ok_or_else(|| anyhow!("missing desktop resource"))?;
                let tex: ID3D11Texture2D = resource.cast()?;
                let mut desc = D3D11_TEXTURE2D_DESC::default();
                tex.GetDesc(&mut desc);

                if self.staging.is_none() {
                    let mut st_desc = desc;
                    st_desc.Usage = D3D11_USAGE_STAGING;
                    st_desc.BindFlags = 0;
                    st_desc.CPUAccessFlags = D3D11_CPU_ACCESS_READ.0 as u32;
                    st_desc.MiscFlags = 0;
                    let mut st = None;
                    self.device.CreateTexture2D(&st_desc, None, Some(&mut st))?;
                    self.staging = st;
                }
                let staging = self.staging.as_ref().unwrap();
                self.context.CopyResource(staging, &tex);

                let mut mapped = D3D11_MAPPED_SUBRESOURCE::default();
                self.context
                    .Map(staging, 0, D3D11_MAP_READ, 0, Some(&mut mapped))?;
                let row_bytes = (desc.Width as usize) * 4;
                let total_bytes = row_bytes * desc.Height as usize;
                let pitch = mapped.RowPitch as usize;
                // Uninitialized capacity + set_len avoids zeroing 8.3 MB - 33 MB every frame at 60fps!
                let mut bgra: Vec<u8> = Vec::with_capacity(total_bytes);
                let src_base = mapped.pData as *const u8;
                if pitch == row_bytes {
                    std::ptr::copy_nonoverlapping(src_base, bgra.as_mut_ptr(), total_bytes);
                } else {
                    for y in 0..desc.Height as usize {
                        std::ptr::copy_nonoverlapping(
                            src_base.add(y * pitch),
                            bgra.as_mut_ptr().add(y * row_bytes),
                            row_bytes,
                        );
                    }
                }
                bgra.set_len(total_bytes);
                self.context.Unmap(staging, 0);

                Ok(CapturedFrame {
                    width: desc.Width,
                    height: desc.Height,
                    stride: row_bytes,
                    bgra,
                })
            })();

            let _ = self.duplication.ReleaseFrame();
            res.map(Some).map_err(|err| propagate_device_lost_if_removed("dxgi_acquire_next", &self.device, err))
        }
    }
}

/// Zero-copy Windows Graphics Capture (`Windows.Graphics.Capture`) capturer.
///
/// Works natively at 60/120/144 Hz on Optimus hybrid-GPU laptops (AMD/Intel iGPU + NVIDIA dGPU),
/// HDR 10-bit displays, and virtual IDD adapters where `IDXGIOutputDuplication` returns
/// `DXGI_ERROR_UNSUPPORTED (0x887A0004)`. Delivers BGRA8 `ID3D11Texture2D` directly on the
/// hardware GPU device shared with `GpuConverter` and `MfH264Encoder` (zero CPU readback!).
#[cfg(windows)]
pub struct WgcCapturer {
    device: windows::Win32::Graphics::Direct3D11::ID3D11Device,
    context: windows::Win32::Graphics::Direct3D11::ID3D11DeviceContext,
    frame_pool: windows::Graphics::Capture::Direct3D11CaptureFramePool,
    session: windows::Graphics::Capture::GraphicsCaptureSession,
    _item: windows::Graphics::Capture::GraphicsCaptureItem,
    hmon: windows::Win32::Graphics::Gdi::HMONITOR,
    item_closed: std::sync::Arc<std::sync::atomic::AtomicBool>,
    latest_frame: std::sync::Arc<(
        std::sync::Mutex<(
            u64,
            Option<windows::Graphics::Capture::Direct3D11CaptureFrame>,
        )>,
        std::sync::Condvar,
    )>,
    seen_seq: u64,
    frame_token: windows::Foundation::EventRegistrationToken,
    closed_token: windows::Foundation::EventRegistrationToken,
    staging: Option<windows::Win32::Graphics::Direct3D11::ID3D11Texture2D>,
    pub adapter_name: String,
    pub origin_x: i32,
    pub origin_y: i32,
    pub width: u32,
    pub height: u32,
    /// Hard gate (R7): true ONLY when `SetIsCursorCaptureEnabled(false)` succeeded (`Ok(())`).
    pub cursor_capture_disabled: bool,
}

#[cfg(windows)]
impl WgcCapturer {
    fn find_hmonitor(
        display_index: u32,
    ) -> Result<(windows::Win32::Graphics::Gdi::HMONITOR, i32, i32, u32, u32)> {
        use windows::Win32::Foundation::{BOOL, LPARAM, POINT, RECT};
        use windows::Win32::Graphics::Gdi::*;

        let target_rect = GdiCapturer::query_display_rect(display_index);
        struct EnumCtx {
            target: Option<(i32, i32, i32, i32)>,
            found: Vec<(HMONITOR, i32, i32, u32, u32)>,
            exact: Option<(HMONITOR, i32, i32, u32, u32)>,
        }
        unsafe extern "system" fn cb(
            hmon: HMONITOR,
            _hdc: HDC,
            _rc: *mut RECT,
            lparam: LPARAM,
        ) -> BOOL {
            let ctx = &mut *(lparam.0 as *mut EnumCtx);
            let mut info = MONITORINFO {
                cbSize: std::mem::size_of::<MONITORINFO>() as u32,
                ..Default::default()
            };
            if GetMonitorInfoW(hmon, &mut info).as_bool() {
                let r = info.rcMonitor;
                let w = (r.right - r.left).max(1);
                let h = (r.bottom - r.top).max(1);
                let entry = (hmon, r.left, r.top, w as u32, h as u32);
                if ctx.target == Some((r.left, r.top, w, h)) && ctx.exact.is_none() {
                    ctx.exact = Some(entry);
                }
                ctx.found.push(entry);
            }
            BOOL(1)
        }
        let mut ctx = EnumCtx {
            target: target_rect,
            found: Vec::new(),
            exact: None,
        };
        unsafe {
            let _ = EnumDisplayMonitors(
                HDC::default(),
                None,
                Some(cb),
                LPARAM(&mut ctx as *mut EnumCtx as isize),
            );
        }
        if let Some(m) = ctx.exact {
            return Ok(m);
        }
        if let Some(m) = ctx.found.get(display_index as usize).copied() {
            return Ok(m);
        }
        if let Some(m) = ctx.found.first().copied() {
            return Ok(m);
        }
        unsafe {
            let hmon = MonitorFromPoint(POINT { x: 0, y: 0 }, MONITOR_DEFAULTTOPRIMARY);
            if hmon.is_invalid() {
                return Err(anyhow!("no HMONITOR available for WGC"));
            }
            let mut info = MONITORINFO {
                cbSize: std::mem::size_of::<MONITORINFO>() as u32,
                ..Default::default()
            };
            if GetMonitorInfoW(hmon, &mut info).as_bool() {
                let r = info.rcMonitor;
                return Ok((
                    hmon,
                    r.left,
                    r.top,
                    (r.right - r.left).max(1) as u32,
                    (r.bottom - r.top).max(1) as u32,
                ));
            }
        }
        Err(anyhow!("failed to resolve HMONITOR for display {display_index}"))
    }

    pub fn open(display_index: u32) -> Result<Self> {
        use windows::core::{h, Interface};
        use windows::Foundation::TypedEventHandler;
        use windows::Graphics::Capture::{Direct3D11CaptureFramePool, GraphicsCaptureItem};
        use windows::Graphics::DirectX::Direct3D11::IDirect3DDevice;
        use windows::Graphics::DirectX::DirectXPixelFormat;
        use windows::Win32::Graphics::Direct3D::*;
        use windows::Win32::Graphics::Direct3D11::*;
        use windows::Win32::Graphics::Dxgi::IDXGIDevice;
        use windows::Win32::System::WinRT::Direct3D11::CreateDirect3D11DeviceFromDXGIDevice;
        use windows::Win32::System::WinRT::Graphics::Capture::IGraphicsCaptureItemInterop;
        use windows::Win32::System::WinRT::{RoGetActivationFactory, RoInitialize, RO_INIT_MULTITHREADED};

        let (hmon, origin_x, origin_y, width, height) = Self::find_hmonitor(display_index)?;
        unsafe {
            let _ = RoInitialize(RO_INIT_MULTITHREADED);

            let mut device = None;
            let mut context = None;
            let levels = [D3D_FEATURE_LEVEL_11_1, D3D_FEATURE_LEVEL_11_0];
            D3D11CreateDevice(
                None,
                D3D_DRIVER_TYPE_HARDWARE,
                None,
                D3D11_CREATE_DEVICE_BGRA_SUPPORT | D3D11_CREATE_DEVICE_VIDEO_SUPPORT,
                Some(&levels),
                D3D11_SDK_VERSION,
                Some(&mut device),
                None,
                Some(&mut context),
            )
            .map_err(|e| anyhow!("WGC D3D11CreateDevice failed: {e}"))?;
            let device = device.ok_or_else(|| anyhow!("WGC D3D11 device missing"))?;
            let context = context.ok_or_else(|| anyhow!("WGC D3D11 context missing"))?;
            if let Ok(mt) = device.cast::<ID3D11Multithread>() {
                let _ = mt.SetMultithreadProtected(true);
            }
            let dxgi_dev: IDXGIDevice = device.cast()?;
            let adapter_name = dxgi_dev
                .GetAdapter()
                .ok()
                .and_then(|a| a.GetDesc().ok())
                .map(|d| {
                    String::from_utf16_lossy(&d.Description)
                        .trim_end_matches('\0')
                        .to_string()
                })
                .unwrap_or_else(|| "WGC GPU".into());
            let inspectable = CreateDirect3D11DeviceFromDXGIDevice(&dxgi_dev)
                .map_err(|e| anyhow!("CreateDirect3D11DeviceFromDXGIDevice failed: {e}"))?;
            let winrt_dev: IDirect3DDevice = inspectable.cast()?;

            let interop: IGraphicsCaptureItemInterop =
                RoGetActivationFactory(h!("Windows.Graphics.Capture.GraphicsCaptureItem"))
                    .map_err(|e| anyhow!("WGC RoGetActivationFactory failed: {e}"))?;
            let item: GraphicsCaptureItem = interop
                .CreateForMonitor(hmon)
                .map_err(|e| anyhow!("WGC CreateForMonitor failed: {e}"))?;
            let item_size = item
                .Size()
                .map_err(|e| anyhow!("WGC item.Size failed: {e}"))?;
            let cap_w = (item_size.Width.max(2)) as u32;
            let cap_h = (item_size.Height.max(2)) as u32;

            // Use 3 pool buffers + eager FrameArrived draining so WGC NEVER backpressures
            // Windows 11 DWM on 240Hz/360Hz+ hybrid-GPU displays when Mobile streams at 30/60 FPS.
            let frame_pool = Direct3D11CaptureFramePool::CreateFreeThreaded(
                &winrt_dev,
                DirectXPixelFormat::B8G8R8A8UIntNormalized,
                3,
                item_size,
            )
            .map_err(|e| anyhow!("WGC CreateFreeThreaded failed: {e}"))?;
            let session = frame_pool
                .CreateCaptureSession(&item)
                .map_err(|e| anyhow!("WGC CreateCaptureSession failed: {e}"))?;
            // Hide yellow capture border (Win11 / Win10 2104+) & unlock >60Hz WGC capture cadence (Win11 24H2+).
            let _ = session.SetIsBorderRequired(false);
            let _ = session.SetMinUpdateInterval(windows::Foundation::TimeSpan { Duration: 0 });
            let cursor_capture_disabled = match session.SetIsCursorCaptureEnabled(false) {
                Ok(()) => true,
                Err(e) => {
                    tracing::warn!(
                        error = %e,
                        "WGC SetIsCursorCaptureEnabled(false) unsupported on this Windows build; disabling HW cursor omission (R7 gate)"
                    );
                    false
                }
            };

            let latest_frame = std::sync::Arc::new((
                std::sync::Mutex::new((
                    0u64,
                    None::<windows::Graphics::Capture::Direct3D11CaptureFrame>,
                )),
                std::sync::Condvar::new(),
            ));
            let latest_clone = latest_frame.clone();
            let frame_token = frame_pool
                .FrameArrived(&TypedEventHandler::<
                    Direct3D11CaptureFramePool,
                    windows::core::IInspectable,
                >::new(move |sender, _| {
                    if let Some(pool) = sender {
                        let mut newest = None;
                        while let Ok(f) = pool.TryGetNextFrame() {
                            if let Some(prev) = newest.replace(f) {
                                let _ = prev.Close();
                            }
                        }
                        if let Some(fresh) = newest {
                            let (lock, cv) = &*latest_clone;
                            let replaced = if let Ok(mut guard) = lock.lock() {
                                guard.0 = guard.0.wrapping_add(1);
                                let prev = guard.1.replace(fresh);
                                cv.notify_one();
                                prev
                            } else {
                                Some(fresh)
                            };
                            if let Some(prev) = replaced {
                                let _ = prev.Close();
                            }
                        }
                    }
                    Ok(())
                }))
                .map_err(|e| anyhow!("WGC FrameArrived subscribe failed: {e}"))?;

            let item_closed = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
            let closed_flag = item_closed.clone();
            let closed_wake = latest_frame.clone();
            let closed_token = item
                .Closed(&TypedEventHandler::<
                    GraphicsCaptureItem,
                    windows::core::IInspectable,
                >::new(move |_, _| {
                    closed_flag.store(true, std::sync::atomic::Ordering::Release);
                    closed_wake.1.notify_all();
                    Ok(())
                }))
                .map_err(|e| anyhow!("WGC item.Closed subscribe failed: {e}"))?;

            session
                .StartCapture()
                .map_err(|e| anyhow!("WGC StartCapture failed: {e}"))?;

            Ok(Self {
                device,
                context,
                frame_pool,
                session,
                _item: item,
                hmon,
                item_closed,
                latest_frame,
                seen_seq: 0,
                frame_token,
                closed_token,
                staging: None,
                adapter_name,
                origin_x,
                origin_y,
                width: cap_w.max(width.min(cap_w)),
                height: cap_h.max(height.min(cap_h)),
                cursor_capture_disabled,
            })
        }
    }

    pub fn is_monitor_alive(&self) -> bool {
        use windows::Win32::Graphics::Gdi::{GetMonitorInfoW, MONITORINFO};
        if self.item_closed.load(std::sync::atomic::Ordering::Acquire) {
            return false;
        }
        let mut info = MONITORINFO {
            cbSize: std::mem::size_of::<MONITORINFO>() as u32,
            ..Default::default()
        };
        if !unsafe { GetMonitorInfoW(self.hmon, &mut info).as_bool() } {
            return false;
        }
        let r = info.rcMonitor;
        let w = (r.right - r.left).max(1) as u32;
        let h = (r.bottom - r.top).max(1) as u32;
        r.left == self.origin_x && r.top == self.origin_y && w == self.width && h == self.height
    }

    fn drain_latest_frame(
        &mut self,
        timeout_ms: u32,
    ) -> Result<Option<windows::Graphics::Capture::Direct3D11CaptureFrame>> {
        if self.item_closed.load(std::sync::atomic::Ordering::Acquire) {
            return Err(anyhow!(
                "WGC GraphicsCaptureItem closed (display/VDD topology changed)"
            ));
        }
        let (lock, cv) = &*self.latest_frame;
        if let Ok(mut guard) = lock.lock() {
            if let Some(frame) = guard.1.take() {
                self.seen_seq = guard.0;
                return Ok(Some(frame));
            }
            if timeout_ms > 0 {
                let deadline =
                    std::time::Instant::now() + std::time::Duration::from_millis(u64::from(timeout_ms));
                while guard.1.is_none()
                    && !self.item_closed.load(std::sync::atomic::Ordering::Acquire)
                {
                    let Some(rem) = deadline.checked_duration_since(std::time::Instant::now()) else {
                        break;
                    };
                    let (next_guard, res) = cv
                        .wait_timeout(guard, rem)
                        .unwrap_or_else(|e| e.into_inner());
                    guard = next_guard;
                    if res.timed_out() {
                        break;
                    }
                }
                if self.item_closed.load(std::sync::atomic::Ordering::Acquire) {
                    return Err(anyhow!(
                        "WGC GraphicsCaptureItem closed (display/VDD topology changed)"
                    ));
                }
                if let Some(frame) = guard.1.take() {
                    self.seen_seq = guard.0;
                    return Ok(Some(frame));
                }
                self.seen_seq = guard.0;
            }
        }
        Ok(None)
    }

    /// Zero-copy VRAM acquisition directly from WGC's BGRA8 D3D11 surface into `gpu`'s `clean_desktop`!
    #[cfg_attr(not(test), allow(dead_code))]
    pub fn acquire_to_gpu(
        &mut self,
        timeout_ms: u32,
        gpu: &qlink_win_codec::gpu_convert::GpuConverter,
    ) -> Result<DxgiAcquireOutcome> {
        use windows::core::Interface;
        use windows::Win32::Graphics::Direct3D11::ID3D11Texture2D;
        use windows::Win32::System::WinRT::Direct3D11::IDirect3DDxgiInterfaceAccess;

        let Some(frame) = self.drain_latest_frame(timeout_ms)? else {
            return Ok(DxgiAcquireOutcome::Timeout);
        };
        let res = (|| {
            let sz = frame.ContentSize().map_err(|e| anyhow!("WGC ContentSize failed: {e}"))?;
            if sz.Width as u32 != self.width || sz.Height as u32 != self.height {
                return Err(anyhow!(
                    "WGC monitor resized from {}x{} to {}x{}",
                    self.width,
                    self.height,
                    sz.Width,
                    sz.Height
                ));
            }
            let surface = frame.Surface().map_err(|e| anyhow!("WGC Surface failed: {e}"))?;
            let access: IDirect3DDxgiInterfaceAccess = surface
                .cast()
                .map_err(|e| anyhow!("WGC IDirect3DDxgiInterfaceAccess failed: {e}"))?;
            let tex: ID3D11Texture2D = unsafe {
                access
                    .GetInterface()
                    .map_err(|e| anyhow!("WGC GetInterface<ID3D11Texture2D> failed: {e}"))?
            };
            let _ = gpu.upload_desktop_texture_hdr_aware(&tex, 240.0)?;
            Ok(DxgiAcquireOutcome::Updated)
        })();
        let _ = frame.Close();
        res.map_err(|err| propagate_device_lost_if_removed("wgc_acquire_to_gpu", &self.device, err))
    }

    /// Phase 3A.3 (R12): Zero-copy WGC VRAM acquisition directly into a 4-slot `VramInputRing`!
    pub fn acquire_to_vram_ring(
        &mut self,
        timeout_ms: u32,
        ring: &qlink_win_codec::vram_ring::VramInputRing,
        hdr_converter: &qlink_win_codec::gpu_convert::GpuConverter,
        mut meta: qlink_win_codec::vram_ring::CapturedSlotMeta,
    ) -> Result<DxgiAcquireOutcome> {
        use windows::core::Interface;
        use windows::Win32::Graphics::Direct3D11::ID3D11Texture2D;
        use windows::Win32::System::WinRT::Direct3D11::IDirect3DDxgiInterfaceAccess;

        meta.clear_dirty_rects();
        let Some(frame) = self.drain_latest_frame(timeout_ms)? else {
            return Ok(DxgiAcquireOutcome::Timeout);
        };
        let res = (|| {
            let sz = frame.ContentSize().map_err(|e| anyhow!("WGC ContentSize failed: {e}"))?;
            if sz.Width as u32 != self.width || sz.Height as u32 != self.height {
                return Err(anyhow!(
                    "WGC monitor resized from {}x{} to {}x{}",
                    self.width,
                    self.height,
                    sz.Width,
                    sz.Height
                ));
            }
            let surface = frame.Surface().map_err(|e| anyhow!("WGC Surface failed: {e}"))?;
            let access: IDirect3DDxgiInterfaceAccess = surface
                .cast()
                .map_err(|e| anyhow!("WGC IDirect3DDxgiInterfaceAccess failed: {e}"))?;
            let tex: ID3D11Texture2D = unsafe {
                access
                    .GetInterface()
                    .map_err(|e| anyhow!("WGC GetInterface<ID3D11Texture2D> failed: {e}"))?
            };
            ring.publish_with_hdr_fallback(&tex, hdr_converter, 240.0, meta)?;
            Ok(DxgiAcquireOutcome::Updated)
        })();
        let _ = frame.Close();
        res.map_err(|err| propagate_device_lost_if_removed("wgc_acquire_to_vram_ring", &self.device, err))
    }

    pub fn acquire_next(&mut self, timeout_ms: u32) -> Result<Option<CapturedFrame>> {
        use windows::core::Interface;
        use windows::Win32::Graphics::Direct3D11::*;
        use windows::Win32::System::WinRT::Direct3D11::IDirect3DDxgiInterfaceAccess;

        let Some(frame) = self.drain_latest_frame(timeout_ms)? else {
            return Ok(None);
        };
        let res = (|| {
            let surface = frame.Surface().map_err(|e| anyhow!("WGC Surface failed: {e}"))?;
            let access: IDirect3DDxgiInterfaceAccess = surface.cast()?;
            unsafe {
                let tex: ID3D11Texture2D = access.GetInterface()?;
                let mut desc = D3D11_TEXTURE2D_DESC::default();
                tex.GetDesc(&mut desc);
                if self.staging.is_none()
                    || desc.Width != self.width
                    || desc.Height != self.height
                {
                    let mut st_desc = desc;
                    st_desc.Usage = D3D11_USAGE_STAGING;
                    st_desc.BindFlags = 0;
                    st_desc.CPUAccessFlags = D3D11_CPU_ACCESS_READ.0 as u32;
                    st_desc.MiscFlags = 0;
                    let mut st = None;
                    self.device.CreateTexture2D(&st_desc, None, Some(&mut st))?;
                    self.staging = st;
                }
                let staging = self.staging.as_ref().unwrap();
                self.context.CopyResource(staging, &tex);
                let mut mapped = D3D11_MAPPED_SUBRESOURCE::default();
                self.context.Map(staging, 0, D3D11_MAP_READ, 0, Some(&mut mapped))?;
                let row_bytes = (desc.Width as usize) * 4;
                let pitch = mapped.RowPitch as usize;
                let mut bgra = Vec::with_capacity(row_bytes * desc.Height as usize);
                let src_ptr = mapped.pData as *const u8;
                for y in 0..desc.Height as usize {
                    bgra.extend_from_slice(std::slice::from_raw_parts(src_ptr.add(y * pitch), row_bytes));
                }
                self.context.Unmap(staging, 0);
                Ok(Some(CapturedFrame {
                    width: desc.Width,
                    height: desc.Height,
                    stride: row_bytes,
                    bgra,
                }))
            }
        })();
        let _ = frame.Close();
        res.map_err(|err| propagate_device_lost_if_removed("wgc_acquire_next", &self.device, err))
    }
}

#[cfg(windows)]
impl Drop for WgcCapturer {
    fn drop(&mut self) {
        let _ = self._item.RemoveClosed(self.closed_token);
        let _ = self.frame_pool.RemoveFrameArrived(self.frame_token);
        if let Ok(mut guard) = self.latest_frame.0.lock() {
            if let Some(frame) = guard.1.take() {
                let _ = frame.Close();
            }
        }
        let _ = self.session.Close();
        let _ = self.frame_pool.Close();
    }
}

#[cfg(windows)]
struct PersistentDib {
    mem_dc: windows::Win32::Graphics::Gdi::HDC,
    dib_bmp: windows::Win32::Graphics::Gdi::HBITMAP,
    old_obj: windows::Win32::Graphics::Gdi::HGDIOBJ,
    bits_ptr: *mut u8,
    byte_len: usize,
}

#[cfg(windows)]
impl Drop for PersistentDib {
    fn drop(&mut self) {
        use windows::Win32::Graphics::Gdi::*;
        unsafe {
            let _ = SelectObject(self.mem_dc, self.old_obj);
            let _ = DeleteObject(self.dib_bmp);
            let _ = DeleteDC(self.mem_dc);
        }
    }
}

#[cfg(windows)]
pub struct GdiCapturer {
    pub origin_x: i32,
    pub origin_y: i32,
    pub width: u32,
    pub height: u32,
    dib: Option<PersistentDib>,
    last_frame_hash: Option<u64>,
}

#[cfg(windows)]
impl GdiCapturer {
    pub fn query_display_rect(display_index: u32) -> Option<(i32, i32, i32, i32)> {
        use windows::core::PCWSTR;
        use windows::Win32::Graphics::Gdi::{
            EnumDisplayDevicesW, EnumDisplaySettingsW, DEVMODEW, DISPLAY_DEVICEW,
            DISPLAY_DEVICE_ACTIVE, ENUM_CURRENT_SETTINGS,
        };
        unsafe {
            let mut dev_idx = 0u32;
            let mut active_idx = 0u32;
            loop {
                let mut dd = DISPLAY_DEVICEW {
                    cb: std::mem::size_of::<DISPLAY_DEVICEW>() as u32,
                    ..Default::default()
                };
                if !EnumDisplayDevicesW(PCWSTR::null(), dev_idx, &mut dd, 0).as_bool() {
                    break;
                }
                dev_idx += 1;
                if (dd.StateFlags & DISPLAY_DEVICE_ACTIVE) == 0 {
                    continue;
                }
                if active_idx == display_index {
                    let mut dm = DEVMODEW {
                        dmSize: std::mem::size_of::<DEVMODEW>() as u16,
                        ..Default::default()
                    };
                    if EnumDisplaySettingsW(
                        PCWSTR(dd.DeviceName.as_ptr()),
                        ENUM_CURRENT_SETTINGS,
                        &mut dm,
                    )
                    .as_bool()
                    {
                        let pos = dm.Anonymous1.Anonymous2.dmPosition;
                        return Some((
                            pos.x,
                            pos.y,
                            dm.dmPelsWidth.max(2) as i32,
                            dm.dmPelsHeight.max(2) as i32,
                        ));
                    }
                    break;
                }
                active_idx += 1;
            }
        }
        None
    }

    pub fn open_display(display_index: u32) -> Result<Self> {
        use windows::Win32::Graphics::Gdi::*;
        use windows::Win32::UI::WindowsAndMessaging::{GetSystemMetrics, SM_CXSCREEN, SM_CYSCREEN};
        let (origin_x, origin_y, width, height) = match Self::query_display_rect(display_index) {
            Some((x, y, w, h)) => (x, y, w as u32, h as u32),
            None => unsafe {
                (
                    0,
                    0,
                    GetSystemMetrics(SM_CXSCREEN).max(2) as u32,
                    GetSystemMetrics(SM_CYSCREEN).max(2) as u32,
                )
            },
        };
        // Pre-allocate a persistent top-down 32-bit DIBSection so BitBlt writes straight into
        // mapped memory without per-frame CreateCompatibleBitmap + GetDIBits + 15MB zeroing!
        let dib = unsafe {
            let screen_dc = GetDC(None);
            if screen_dc.is_invalid() {
                None
            } else {
                let mem_dc = CreateCompatibleDC(screen_dc);
                let bmi = BITMAPINFO {
                    bmiHeader: BITMAPINFOHEADER {
                        biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                        biWidth: width as i32,
                        biHeight: -(height as i32), // top-down BGRA
                        biPlanes: 1,
                        biBitCount: 32,
                        biCompression: BI_RGB.0,
                        ..Default::default()
                    },
                    ..Default::default()
                };
                let mut bits_ptr: *mut std::ffi::c_void = std::ptr::null_mut();
                let res = CreateDIBSection(
                    mem_dc,
                    &bmi,
                    DIB_RGB_COLORS,
                    &mut bits_ptr,
                    None,
                    0,
                );
                ReleaseDC(None, screen_dc);
                match res {
                    Ok(dib_bmp) if !dib_bmp.is_invalid() && !bits_ptr.is_null() => {
                        let old_obj = SelectObject(mem_dc, dib_bmp);
                        Some(PersistentDib {
                            mem_dc,
                            dib_bmp,
                            old_obj,
                            bits_ptr: bits_ptr as *mut u8,
                            byte_len: (width as usize) * (height as usize) * 4,
                        })
                    }
                    _ => {
                        let _ = DeleteDC(mem_dc);
                        None
                    }
                }
            }
        };
        Ok(Self {
            origin_x,
            origin_y,
            width,
            height,
            dib,
            last_frame_hash: None,
        })
    }

    /// Fast 64-byte-strided FNV-1a fingerprint (<0.15ms on 1440P BGRA) to skip encoding identical
    /// static frames on Winlogon Lock Screen / GDI fallback (cuts 15.6 Mbps static burn by >98%!).
    fn compute_frame_hash(bytes: &[u8]) -> u64 {
        let mut h: u64 = 0xcbf29ce484222325;
        let step = 256usize;
        let mut i = 0usize;
        while i + 8 <= bytes.len() {
            let word = u64::from_ne_bytes([
                bytes[i],
                bytes[i + 1],
                bytes[i + 2],
                bytes[i + 3],
                bytes[i + 4],
                bytes[i + 5],
                bytes[i + 6],
                bytes[i + 7],
            ]);
            h ^= word;
            h = h.wrapping_mul(0x100000001b3);
            i += step;
        }
        h ^ (bytes.len() as u64)
    }

    /// Resets the last-frame change hash so the next `capture_slice_if_changed()` always yields a frame.
    pub fn reset_frame_hash(&mut self) {
        self.last_frame_hash = None;
    }

    /// Fast strided check returning `true` if sampled BGRA pixels are completely black (R=G=B=0).
    /// A black image is valid content and cannot establish capture failure.
    #[cfg(test)]
    pub fn is_bgra_all_black(bytes: &[u8]) -> bool {
        if bytes.len() < 4 {
            return false;
        }
        // Sample ~512 evenly spaced pixels across the buffer (<0.05ms on 4K BGRA).
        let pixel_count = bytes.len() / 4;
        let stride_px = (pixel_count / 512).max(1);
        let mut px = 0usize;
        while px < pixel_count {
            let off = px * 4;
            if (bytes[off] | bytes[off + 1] | bytes[off + 2]) != 0 {
                return false;
            }
            px += stride_px;
        }
        true
    }

    /// Captures into the persistent DIBSection and returns `Ok(Some(slice))` ONLY if pixels
    /// changed since the previous capture (`Ok(None)` on identical static frame).
    pub fn capture_slice_if_changed(&mut self) -> Result<Option<&[u8]>> {
        let hash = {
            let slice = self.capture_slice()?;
            Self::compute_frame_hash(slice)
        };
        if self.last_frame_hash == Some(hash) {
            return Ok(None);
        }
        self.last_frame_hash = Some(hash);
        let Some(ref dib) = self.dib else {
            return Err(anyhow!("persistent DIBSection unavailable"));
        };
        Ok(Some(unsafe {
            std::slice::from_raw_parts(dib.bits_ptr, dib.byte_len)
        }))
    }

    /// Captures directly into the persistent DIBSection and returns a zero-allocation BGRA slice.
    pub fn capture_slice(&mut self) -> Result<&[u8]> {
        use windows::Win32::Graphics::Gdi::*;
        let Some(ref dib) = self.dib else {
            return Err(anyhow!("persistent DIBSection unavailable"));
        };
        unsafe {
            let screen_dc = GetDC(None);
            if screen_dc.is_invalid() {
                return Err(anyhow!("GetDC(NULL) failed"));
            }
            let ok = BitBlt(
                dib.mem_dc,
                0,
                0,
                self.width as i32,
                self.height as i32,
                screen_dc,
                self.origin_x,
                self.origin_y,
                SRCCOPY,
            );
            ReleaseDC(None, screen_dc);
            ok.map_err(|e| anyhow!("GDI BitBlt failed: {e}"))?;
            Ok(std::slice::from_raw_parts(dib.bits_ptr, dib.byte_len))
        }
    }

    pub fn capture(&mut self) -> Result<CapturedFrame> {
        let stride = (self.width as usize) * 4;
        if let Ok(slice) = self.capture_slice() {
            let mut bgra = Vec::with_capacity(slice.len());
            unsafe {
                std::ptr::copy_nonoverlapping(slice.as_ptr(), bgra.as_mut_ptr(), slice.len());
                bgra.set_len(slice.len());
            }
            return Ok(CapturedFrame {
                width: self.width,
                height: self.height,
                stride,
                bgra,
            });
        }
        // Fallback if CreateDIBSection was unavailable
        use windows::Win32::Graphics::Gdi::*;
        unsafe {
            let screen_dc = GetDC(None);
            if screen_dc.is_invalid() {
                return Err(anyhow!("GetDC(NULL) failed"));
            }
            let mem_dc = CreateCompatibleDC(screen_dc);
            let bmp = CreateCompatibleBitmap(screen_dc, self.width as i32, self.height as i32);
            let old = SelectObject(mem_dc, bmp);
            let _ = BitBlt(
                mem_dc,
                0,
                0,
                self.width as i32,
                self.height as i32,
                screen_dc,
                self.origin_x,
                self.origin_y,
                SRCCOPY,
            );
            let mut bmi = BITMAPINFO {
                bmiHeader: BITMAPINFOHEADER {
                    biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                    biWidth: self.width as i32,
                    biHeight: -(self.height as i32), // top-down DIB
                    biPlanes: 1,
                    biBitCount: 32,
                    biCompression: BI_RGB.0,
                    ..Default::default()
                },
                ..Default::default()
            };
            let total = stride * self.height as usize;
            let mut bgra = Vec::with_capacity(total);
            GetDIBits(
                mem_dc,
                bmp,
                0,
                self.height,
                Some(bgra.as_mut_ptr() as *mut _),
                &mut bmi,
                DIB_RGB_COLORS,
            );
            bgra.set_len(total);
            SelectObject(mem_dc, old);
            let _ = DeleteObject(bmp);
            let _ = DeleteDC(mem_dc);
            ReleaseDC(None, screen_dc);
            Ok(CapturedFrame {
                width: self.width,
                height: self.height,
                stride,
                bgra,
            })
        }
    }
}

#[cfg(all(test, windows))]
mod capture_probe_tests {
    use super::*;
    use std::time::Instant;

    #[test]
    fn red_team_probe_dxgi_adapters_and_capture_fps() {
        use windows::Win32::Graphics::Dxgi::*;
        unsafe {
            let f1: IDXGIFactory1 = CreateDXGIFactory1().unwrap();
            let mut ai = 0u32;
            while let Ok(ad) = f1.EnumAdapters1(ai) {
                let d = ad.GetDesc1().unwrap();
                let name = String::from_utf16_lossy(&d.Description)
                    .trim_end_matches('\0')
                    .to_string();
                let mut outs = Vec::new();
                let mut oi = 0u32;
                while let Ok(out) = ad.EnumOutputs(oi) {
                    if let Ok(od) = out.GetDesc() {
                        let r = od.DesktopCoordinates;
                        outs.push(format!(
                            "out#{oi}({}x{}@{},{} attached={})",
                            r.right - r.left,
                            r.bottom - r.top,
                            r.left,
                            r.top,
                            od.AttachedToDesktop.as_bool()
                        ));
                    }
                    oi += 1;
                }
                eprintln!("[DXGI ADAPTER #{ai}] '{name}' outputs={outs:?}");
                ai += 1;
            }
        }
        eprintln!("[GDI RECT display 0] {:?}", GdiCapturer::query_display_rect(0));
        match WinCapturer::open(0) {
            Ok(mut cap) => {
                let (ox, oy, cw, ch) = cap.rect();
                eprintln!(
                    "[WIN CAPTURER OPEN OK] mode={} rect={cw}x{ch}@({ox},{oy}) has_d3d11={}",
                    cap.mode_label(),
                    cap.d3d11_device().is_some()
                );
                if let Some(dev) = cap.d3d11_device() {
                    if let Ok(gpu) = qlink_win_codec::gpu_convert::GpuConverter::new(cw, ch, cw, ch, Some(dev)) {
                        let t0 = Instant::now();
                        let mut got = 0u32;
                        let mut vram_ms = Vec::new();
                        for _ in 0..30 {
                            let ft0 = Instant::now();
                            let r = match &mut cap {
                                WinCapturer::Dxgi(d) => d.acquire_to_gpu(16, &gpu),
                                WinCapturer::Wgc(w) => w.acquire_to_gpu(16, &gpu),
                                WinCapturer::Gdi(_) => break,
                            };
                            if let Ok(DxgiAcquireOutcome::Updated) = r {
                                got += 1;
                                vram_ms.push(ft0.elapsed().as_secs_f64() * 1000.0);
                            }
                        }
                        if !vram_ms.is_empty() {
                            vram_ms.sort_by(|a, b| a.partial_cmp(b).unwrap());
                            let p50 = vram_ms[vram_ms.len() / 2];
                            eprintln!(
                                "[VRAM CAPTURE {} {}x{}] frames={got} p50={p50:.2}ms elapsed={:.2}s",
                                cap.mode_label(),
                                cw,
                                ch,
                                t0.elapsed().as_secs_f64()
                            );
                        }
                    }
                }
            }
            Err(e) => {
                eprintln!("[WIN CAPTURER OPEN FAILED] {e}");
            }
        }
        let mut gdi = GdiCapturer::open_display(0).unwrap();
        let mut times = Vec::with_capacity(30);
        for _ in 0..30 {
            let t0 = Instant::now();
            match gdi.capture_slice() {
                Ok(s) => {
                    assert!(!s.is_empty());
                    times.push(t0.elapsed().as_secs_f64() * 1000.0);
                }
                Err(e) => {
                    eprintln!("[GDI CAPTURE UNAVAILABLE (locked/headless desktop)] {e}");
                    break;
                }
            }
        }
        if !times.is_empty() {
            times.sort_by(|a, b| a.partial_cmp(b).unwrap());
            let p50 = times[times.len() / 2];
            let p95 = times[(times.len() * 95) / 100];
            eprintln!(
                "[GDI CAPTURE {}x{}] p50={p50:.2}ms p95={p95:.2}ms max_fps={:.1}",
                gdi.width,
                gdi.height,
                1000.0 / p50.max(0.1)
            );
        }
    }

    #[test]
    fn dxgi_acquire_error_classification_propagates_device_lost_and_access_lost() {
        use windows::Win32::Graphics::Direct3D::{D3D_DRIVER_TYPE_WARP, D3D_FEATURE_LEVEL_11_0};
        use windows::Win32::Graphics::Direct3D11::{
            D3D11CreateDevice, D3D11_CREATE_DEVICE_FLAG, D3D11_SDK_VERSION,
        };
        let mut device = None;
        let feature_levels = [D3D_FEATURE_LEVEL_11_0];
        unsafe {
            D3D11CreateDevice(
                None,
                D3D_DRIVER_TYPE_WARP,
                None,
                D3D11_CREATE_DEVICE_FLAG(0),
                Some(&feature_levels),
                D3D11_SDK_VERSION,
                Some(&mut device),
                None,
                None,
            )
            .expect("WARP d3d11 device");
        }
        let device = device.expect("WARP d3d11 device handle");
        assert_eq!(qlink_win_codec::device_removed_reason(&device), None);

        let err_removed = classify_dxgi_acquire_error(
            "dxgi_acquire_to_vram_ring",
            &device,
            windows::core::Error::from_hresult(windows::core::HRESULT(
                qlink_win_codec::DXGI_ERROR_DEVICE_REMOVED_HR,
            )),
        );
        let typed = err_removed
            .downcast_ref::<qlink_win_codec::GpuDeviceLostError>()
            .expect("DEVICE_REMOVED must produce GpuDeviceLostError");
        assert_eq!(typed.hr, qlink_win_codec::DXGI_ERROR_DEVICE_REMOVED_HR);

        let err_access = classify_dxgi_acquire_error(
            "dxgi_acquire_to_vram_ring",
            &device,
            windows::core::Error::from_hresult(windows::core::HRESULT(
                qlink_win_codec::DXGI_ERROR_ACCESS_LOST_HR,
            )),
        );
        assert!(
            err_access.to_string().contains("DXGI_ERROR_ACCESS_LOST"),
            "ACCESS_LOST string must remain intact for fast-recover path: {err_access}"
        );
        assert!(err_access
            .downcast_ref::<qlink_win_codec::GpuDeviceLostError>()
            .is_some());
    }
}
