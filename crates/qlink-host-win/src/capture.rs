//! Windows Full-Frame Desktop Capture:
//!   Primary : DXGI Desktop Duplication (`IDXGIOutputDuplication` — zero-copy VRAM texture path)
//!   Fallback: Persistent `CreateDIBSection` GDI `BitBlt` (works even under RDP / UAC / VM without DXGI DD)

use anyhow::{anyhow, Result};

pub struct CapturedFrame {
    pub width: u32,
    pub height: u32,
    pub stride: usize,
    pub bgra: Vec<u8>,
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
    Gdi(GdiCapturer),
}

#[cfg(windows)]
impl WinCapturer {
    pub fn open(display_index: u32) -> Result<Self> {
        match DxgiCapturer::open(display_index) {
            Ok(d) => {
                tracing::info!(
                    adapter = %d.adapter_name,
                    origin = format!("({}, {})", d.origin_x, d.origin_y),
                    width = d.width,
                    height = d.height,
                    "Opened DXGI Desktop Duplication capture"
                );
                Ok(Self::Dxgi(d))
            }
            Err(e) => {
                tracing::warn!(error = %e, "DXGI capture unavailable; falling back to GDI BitBlt capture");
                let g = GdiCapturer::open_display(display_index)?;
                tracing::info!(
                    origin = format!("({}, {})", g.origin_x, g.origin_y),
                    width = g.width,
                    height = g.height,
                    "Opened persistent DIBSection GDI BitBlt capture"
                );
                Ok(Self::Gdi(g))
            }
        }
    }

    pub fn rect(&self) -> (i32, i32, u32, u32) {
        match self {
            Self::Dxgi(d) => (d.origin_x, d.origin_y, d.width, d.height),
            Self::Gdi(g) => (g.origin_x, g.origin_y, g.width, g.height),
        }
    }

    pub fn d3d11_device(&self) -> Option<&windows::Win32::Graphics::Direct3D11::ID3D11Device> {
        match self {
            Self::Dxgi(d) => Some(&d.device),
            Self::Gdi(_) => None,
        }
    }

    pub fn is_gdi(&self) -> bool {
        matches!(self, Self::Gdi(_))
    }

    /// Acquires the next desktop frame into CPU BGRA (fallback path).
    pub fn acquire_next(&mut self, timeout_ms: u32) -> Result<Option<CapturedFrame>> {
        match self {
            Self::Dxgi(d) => d.acquire_next(timeout_ms),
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
            tracing::info!(
                adapter = %adapter_name,
                display_index,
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
            })
        }
    }

    /// Zero-copy VRAM acquisition: copies the acquired desktop texture directly into `gpu`'s
    /// `clean_desktop` texture on the same D3D11 device and immediately releases the DXGI frame
    /// (<0.1ms lock duration, zero CPU readback!).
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
                Err(e) => return Err(anyhow!("DXGI AcquireNextFrame failed: {e}")),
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
                gpu.upload_desktop_texture(&tex)?;
                Ok(DxgiAcquireOutcome::Updated)
            })();

            let _ = self.duplication.ReleaseFrame();
            res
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
                Err(e) => return Err(anyhow!("DXGI AcquireNextFrame failed: {e}")),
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
            res.map(Some)
        }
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
        })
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
