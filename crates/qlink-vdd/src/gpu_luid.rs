//! Optimal hardware-encoder GPU LUID selector for zero-copy VRAM alignment.
//!
//! Ensures `QlinkSuperDisplay` (IddCx) binds its DWM render adapter to the SAME GPU
//! that `qlink-host-win`'s `DxgiCapturer` + `VramEncodeWorker` (NVENC / QSV / AMF) use,
//! eliminating cross-adapter PCIe copies and Microsoft Basic Render Driver (WARP) fallbacks.

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct SelectedRenderGpu {
    pub luid_low: u32,
    pub luid_high: i32,
    pub vendor_id: u32,
    pub device_id: u32,
    pub name: String,
    pub dedicated_vram_mb: u64,
}

impl SelectedRenderGpu {
    pub fn luid_hex(&self) -> String {
        format!("{:08x}:{:08x}", self.luid_high as u32, self.luid_low)
    }
}

/// Scores a WDDM adapter for Qlink zero-copy hardware encoding.
/// Higher is better. Returns `None` for software/WARP adapters.
pub fn score_adapter(vendor_id: u32, name: &str, dedicated_vram_mb: u64, is_software: bool) -> Option<u64> {
    if is_software {
        return None;
    }
    let lower = name.to_ascii_lowercase();
    if lower.contains("microsoft basic") || lower.contains("warp") {
        return None;
    }
    // Prefer discrete NVENC (highest HEVC/AV1/4:4:4 quality & throughput) > Intel QSV > AMD AMF.
    let vendor_bonus: u64 = match vendor_id {
        0x10DE => 300_000, // NVIDIA
        0x8086 => 200_000, // Intel
        0x1002 => 180_000, // AMD
        _ => 50_000,
    };
    let vram_bonus = dedicated_vram_mb.min(65_536);
    Some(vendor_bonus + vram_bonus)
}

#[cfg(windows)]
pub fn select_best_render_gpu() -> Option<SelectedRenderGpu> {
    use windows::Win32::Graphics::Dxgi::{
        CreateDXGIFactory1, IDXGIAdapter1, IDXGIFactory1, IDXGIFactory6,
        DXGI_ADAPTER_FLAG_SOFTWARE, DXGI_GPU_PREFERENCE_HIGH_PERFORMANCE,
    };

    fn inspect_adapter(adapter: &IDXGIAdapter1, best: &mut Option<(u64, SelectedRenderGpu)>) {
        let Ok(desc) = (unsafe { adapter.GetDesc1() }) else {
            return;
        };
        let is_sw = (desc.Flags & (DXGI_ADAPTER_FLAG_SOFTWARE.0 as u32)) != 0;
        let name = String::from_utf16_lossy(&desc.Description)
            .trim_end_matches('\0')
            .to_string();
        let vram_mb = (desc.DedicatedVideoMemory as u64) / (1024 * 1024);
        if let Some(score) = score_adapter(desc.VendorId, &name, vram_mb, is_sw) {
            let cand = SelectedRenderGpu {
                luid_low: desc.AdapterLuid.LowPart,
                luid_high: desc.AdapterLuid.HighPart,
                vendor_id: desc.VendorId,
                device_id: desc.DeviceId,
                name,
                dedicated_vram_mb: vram_mb,
            };
            if best.as_ref().is_none_or(|(bs, _)| score > *bs) {
                *best = Some((score, cand));
            }
        }
    }

    unsafe {
        let mut best: Option<(u64, SelectedRenderGpu)> = None;
        if let Ok(f6) = CreateDXGIFactory1::<IDXGIFactory6>() {
            let mut i = 0u32;
            while let Ok(a) = f6.EnumAdapterByGpuPreference::<IDXGIAdapter1>(
                i,
                DXGI_GPU_PREFERENCE_HIGH_PERFORMANCE,
            ) {
                i += 1;
                inspect_adapter(&a, &mut best);
            }
        }
        if best.is_none() {
            if let Ok(f1) = CreateDXGIFactory1::<IDXGIFactory1>() {
                let mut i = 0u32;
                while let Ok(a) = f1.EnumAdapters1(i) {
                    i += 1;
                    inspect_adapter(&a, &mut best);
                }
            }
        }
        best.map(|(_, gpu)| gpu)
    }
}

#[cfg(not(windows))]
pub fn select_best_render_gpu() -> Option<SelectedRenderGpu> {
    None
}
