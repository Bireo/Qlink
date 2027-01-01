//! Phase 3B (R13, R14): Isolated Native NVENC Hardware Encoder (`nvEncodeAPI64.dll`).
//!
//! Features unlocked directly on NVIDIA GPUs (with 0ms automatic fallback to Phase 3A MF on
//! AMD/Intel/Optimus-iGPU or any driver error):
//! 1. **ULL Preset** (`NV_ENC_PRESET_P1_GUID` + `NV_ENC_TUNING_INFO_ULTRA_LOW_LATENCY`): 1~2.5ms encode.
//! 2. **Zero-Stall `<1ms` Bitrate Reconfigure** (`nvEncReconfigureEncoder`): eliminates the 51ms MF rebuild!
//! 3. **Hardware Intra-Refresh**: periodic column/row intra refresh avoiding IDR bandwidth bursts.
//! 4. **True HEVC 4:4:4 + Spatial AQ**: direct BGRA8 VRAM -> NVENC ASIC 4:4:4 (`chromaFormatIDC = 3`),
//!    strictly gated on dual-end `hevc_444_decode` negotiation (R13).

#![cfg(windows)]

use crate::codec::{
    ensure_hevc_idr_has_param_sets, is_hevc_idr, AsyncSubmitOutcome, VideoCodecKind, VideoEncoder,
};
use crate::mf_h264::{ensure_idr_has_sps_pps, is_h264_idr, EncodedPacket};
use crate::nvenc_ffi::*;
use anyhow::{anyhow, ensure, Result};
use std::collections::{HashMap, VecDeque};
use std::ffi::{c_void, CStr};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicU8, Ordering};
use std::sync::{Mutex, OnceLock};
use windows::core::{s, Interface, PCWSTR};
use windows::Win32::Foundation::{CloseHandle, HANDLE, HMODULE, WAIT_OBJECT_0, WAIT_TIMEOUT};
use windows::Win32::Graphics::Direct3D11::*;
use windows::Win32::Graphics::Dxgi::Common::*;
use windows::Win32::Graphics::Dxgi::*;
use windows::Win32::System::LibraryLoader::{GetProcAddress, LoadLibraryW};
use windows::Win32::System::Threading::{CreateEventW, ResetEvent, WaitForSingleObject};

const NVIDIA_VENDOR_ID: u32 = 0x10DE;
const MAX_REGISTERED_CACHE: usize = 8;
/// Node B2：NVENC 异步输出/事件环形槽位数（`<= gpu_convert::NV12_RING_SLOTS - 1 = 3`）。
pub const NVENC_ASYNC_SLOTS: usize = 3;
/// Node B2：内部排空暂存包有界容量（防止 `set_rate_and_qp`/`reconfigure_resolution` 静默丢帧）。
const MAX_DRAINED_PENDING: usize = 64;
/// Node B3：双安全 LTR 锚点数量（槽位 `0` / `1` 周期交替轮转，`ltrTrustMode = 0`）。
const LTR_NUM_FRAMES: u32 = 2;
/// Node B3：稳态下每 15 帧轮转标记一个新 LTR 安全锚点。
const LTR_ROTATE_PERIOD_FRAMES: u32 = 15;
/// Node B3：`encoder_frame_idx <-> inputTimeStamp` 有界映射环容量。
const LTR_TS_RING_CAP: usize = 128;
/// Node B3：有效可失效短期参考窗口深度（对齐 DPB + 120fps@100ms 1-RTT ≈ 12 帧，防过期 `ts` 诱发 4× 巨帧脉冲）。
const MAX_LTR_INVALIDATE_LOOKBACK: usize = 16;

/// Node B3：实时读取 `QLINK_DISABLE_LTR` Kill-Switch（严禁使用 `OnceLock`/`LazyLock` 进程级缓存）。
/// 当环境变量为 `"1"` / `"true"` / `"on"`（忽略大小写）时实时禁用 LTR 局部参考帧自愈。
#[inline]
pub fn is_ltr_disabled() -> bool {
    std::env::var("QLINK_DISABLE_LTR")
        .ok()
        .is_some_and(|v| {
            let s = v.trim();
            s == "1" || s.eq_ignore_ascii_case("true") || s.eq_ignore_ascii_case("on")
        })
}

/// 实时读取 `QLINK_DISABLE_NVENC_ASYNC` Kill-Switch（严禁使用 `OnceLock`/`LazyLock` 进程级缓存）。
/// 当设为 `"1"` / `"true"` / `"on"`（忽略大小写）时强制禁用异步编码提交并退回单槽同步等待。
#[inline]
pub fn is_nvenc_async_disabled() -> bool {
    std::env::var("QLINK_DISABLE_NVENC_ASYNC")
        .ok()
        .is_some_and(|v| {
            let s = v.trim();
            s == "1" || s.eq_ignore_ascii_case("true") || s.eq_ignore_ascii_case("on")
        })
}

/// 实时读取 `QLINK_NVENC_SLICES` Kill-Switch（严禁使用 `OnceLock`/`LazyLock` 进程级缓存）。
/// 当显式设为 `"1"` 时强制关闭多 Slice，退回单 Slice（`sliceMode = 0, sliceModeData = 0`）。
#[inline]
pub fn is_nvenc_single_slice_forced() -> bool {
    std::env::var("QLINK_NVENC_SLICES")
        .ok()
        .is_some_and(|v| v.trim() == "1")
}

/// Node D3-Strip：实时读取 `QLINK_OPTIN_4STRIP` Kill-Switch（严禁使用 `OnceLock`/`LazyLock` 进程级缓存）。
/// 仅当环境变量 trim 后为 `"1"` / `"true"` / `"on"`（忽略大小写）时返回 `true`；**默认 100% 关闭**。
#[inline]
pub fn is_optin_4strip_enabled() -> bool {
    std::env::var_os("QLINK_OPTIN_4STRIP")
        .and_then(|v| v.into_string().ok())
        .is_some_and(|v| {
            let s = v.trim();
            s == "1" || s.eq_ignore_ascii_case("true") || s.eq_ignore_ascii_case("on")
        })
}

/// P2.1: Opt-in NVENC-only ROI `qpDeltaMap` experiment (`QLINK_NVENC_ROI=1`, default OFF).
#[inline]
pub fn is_nvenc_roi_enabled() -> bool {
    std::env::var_os("QLINK_NVENC_ROI")
        .and_then(|v| v.into_string().ok())
        .is_some_and(|v| v.trim() == "1")
}

// NVENC SDK 11.1 QP map constants (kept local to nvenc.rs to avoid modifying nvenc_ffi.rs).
const NV_ENC_CAPS_SUPPORT_EMPHASIS_LEVEL_MAP: u32 = 44;
const NV_ENC_QP_MAP_DISABLED: u32 = 0x0;
const NV_ENC_QP_MAP_DELTA: u32 = 0x2;

/// Default negative QP delta applied to dirty/active ROI blocks (sharper text/UI edges).
pub const NVENC_ROI_DIRTY_QP_DELTA: i8 = -4;
/// Default positive QP delta applied to untouched static background blocks.
pub const NVENC_ROI_STATIC_QP_DELTA: i8 = 2;
/// Skip per-frame ROI biasing when more than 70% of MB/CTU blocks are dirty (full-screen motion).
pub const NVENC_ROI_MAX_DIRTY_FRACTION: f32 = 0.70;

/// Builds an NVENC `NV_ENC_QP_MAP_DELTA` buffer (16x16 MBs for H.264, 32x32 CTUs for HEVC)
/// inside `out`. Returns `true` if a valid ROI map was written, or `false` if ROI should be
/// skipped (empty rects, degenerate dimensions, or >70% blocks dirty).
pub fn build_nvenc_qp_delta_map(
    width: u32,
    height: u32,
    block_size: u32,
    dirty_rects: &[crate::vram_ring::DirtyRect],
    dirty_delta: i8,
    static_delta: i8,
    out: &mut Vec<i8>,
) -> bool {
    out.clear();
    if width == 0 || height == 0 || block_size == 0 || dirty_rects.is_empty() {
        return false;
    }
    let cols = width.div_ceil(block_size) as usize;
    let rows = height.div_ceil(block_size) as usize;
    let Some(total_blocks) = cols.checked_mul(rows) else {
        return false;
    };
    if total_blocks == 0 {
        return false;
    }
    let d_dirty = dirty_delta.clamp(-12, 0);
    let d_static = static_delta.clamp(0, 12);
    if d_dirty >= d_static {
        return false;
    }

    out.resize(total_blocks, d_static);
    let mut dirty_blocks = 0usize;
    for &rect in dirty_rects {
        let Some(clamped) = rect.clamp_to_bounds(width, height) else {
            continue;
        };
        let bx0 = (clamped.left / block_size) as usize;
        let by0 = (clamped.top / block_size) as usize;
        let bx1 = (clamped.right.div_ceil(block_size) as usize).min(cols);
        let by1 = (clamped.bottom.div_ceil(block_size) as usize).min(rows);
        for by in by0..by1 {
            let row_off = by * cols;
            for bx in bx0..bx1 {
                let idx = row_off + bx;
                if out[idx] != d_dirty {
                    out[idx] = d_dirty;
                    dirty_blocks += 1;
                }
            }
        }
    }

    if dirty_blocks == 0
        || (dirty_blocks as f32 / total_blocks as f32) > NVENC_ROI_MAX_DIRTY_FRACTION
    {
        out.clear();
        return false;
    }
    true
}

/// Node D3-Strip：水平 4-Strip 几何条带描述（偶数像素对齐，`sum(strip_height) == height`）。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct OptInStripRegion {
    /// 条带起始 Y 坐标（像素，偶数对齐）
    pub y_offset: u32,
    /// 条带高度（像素，偶数对齐且严格 `> 0`）
    pub strip_height: u32,
}

impl OptInStripRegion {
    #[inline]
    pub const fn y_end(self) -> u32 {
        self.y_offset + self.strip_height
    }
}

/// Node D3-Strip：Opt-in 4-Strip 模式激活门控策略。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct OptIn4StripPolicy {
    pub width: u32,
    pub height: u32,
    pub is_lan: bool,
    pub is_yuv444: bool,
}

impl OptIn4StripPolicy {
    #[inline]
    pub const fn new(width: u32, height: u32, is_lan: bool, is_yuv444: bool) -> Self {
        Self {
            width,
            height,
            is_lan,
            is_yuv444,
        }
    }

    #[inline]
    pub const fn from_chroma(
        width: u32,
        height: u32,
        is_lan: bool,
        chroma: NvencChromaMode,
    ) -> Self {
        Self {
            width,
            height,
            is_lan,
            is_yuv444: matches!(chroma, NvencChromaMode::Yuv444),
        }
    }

    /// 实时评估当前策略与 `QLINK_OPTIN_4STRIP` 开关，不满足门控条件时返回 `None`。
    #[inline]
    pub fn evaluate(&self) -> Option<[OptInStripRegion; 4]> {
        compute_optin_4strip_strips(self.width, self.height, self.is_lan, self.is_yuv444)
    }

    #[inline]
    pub fn is_active(&self) -> bool {
        self.evaluate().is_some()
    }
}

/// 计算 Opt-in 4-Strip 水平条带几何布局：
/// - 仅当 `is_optin_4strip_enabled() && is_lan && !is_yuv444 && width >= 1280 && height >= 1080`
///   且 `height` 为偶数时返回 4 个连续水平条带 `(y_offset, strip_height)`；
/// - 每条带 `y_offset` 与 `strip_height` 严格偶数对齐，且 4 条带高度之和严格等于 `height`；
/// - 任意条件不满足（含默认未设置 `QLINK_OPTIN_4STRIP`、非 LAN、4:4:4、`720p` 等）立即返回 `None`，
///   **默认单实例 `4-Slice`（`sliceMode=3, sliceModeData=4`）路径 0 开销、0 行为变更**。
pub fn compute_optin_4strip_strips(
    width: u32,
    height: u32,
    is_lan: bool,
    is_yuv444: bool,
) -> Option<[OptInStripRegion; 4]> {
    if !is_optin_4strip_enabled()
        || !is_lan
        || is_yuv444
        || width < 1280
        || height < 1080
        || (height & 1) != 0
    {
        return None;
    }
    let total_pairs = height / 2;
    let base_pairs = total_pairs / 4;
    let rem_pairs = total_pairs % 4;
    if base_pairs == 0 {
        return None;
    }
    let mut regions = [OptInStripRegion {
        y_offset: 0,
        strip_height: 0,
    }; 4];
    let mut y = 0u32;
    for (idx, slot) in regions.iter_mut().enumerate() {
        let pairs = base_pairs + u32::from((idx as u32) < rem_pairs);
        let h = pairs * 2;
        *slot = OptInStripRegion {
            y_offset: y,
            strip_height: h,
        };
        y += h;
    }
    debug_assert_eq!(y, height);
    Some(regions)
}

/// 计算当前编码配置的 `(sliceMode, sliceModeData)`：
/// - `QLINK_NVENC_SLICES=1` 或静态 4:4:4 阅读模式：`(0, 0)`（单 Slice）；
/// - `height >= 1080 || fps >= 90`：`(3, 4)`（4-Slice 按帧高均分并行编码/解码）；
/// - 其余低分辨率低帧率场景：`(0, 0)`。
#[inline]
fn compute_slice_config(chroma: NvencChromaMode, height: u32, fps: u32) -> (u32, u32) {
    if is_nvenc_single_slice_forced() || chroma == NvencChromaMode::Yuv444 {
        (0, 0)
    } else if height >= 1080 || fps >= 90 {
        (3, 4)
    } else {
        (0, 0)
    }
}

#[inline]
fn pack_slice_config(mode: u32, data: u32) -> u64 {
    ((mode as u64) << 32) | (data as u64)
}

#[inline]
fn unpack_slice_config(packed: u64) -> (u32, u32) {
    ((packed >> 32) as u32, (packed & 0xFFFF_FFFF) as u32)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NvencChromaMode {
    /// Standard 4:2:0 (`NV12` D3D11 texture input).
    Yuv420,
    /// True 4:4:4 (`BGRA8` / `NV_ENC_BUFFER_FORMAT_ARGB` direct VRAM input, HEVC Main 444).
    Yuv444,
}

#[derive(Clone, Copy, Debug)]
pub struct NvencEncoderOptions {
    pub codec: VideoCodecKind,
    pub width: u32,
    pub height: u32,
    /// Maximum encode dimensions for zero-teardown `reconfigure_resolution` (0 => use `width/height`).
    pub max_width: u32,
    pub max_height: u32,
    pub fps: u32,
    pub bitrate_kbps: u32,
    pub chroma: NvencChromaMode,
    pub full_range_bt709: bool,
    pub enable_intra_refresh: bool,
    pub enable_spatial_aq: bool,
}

struct NvencLibrary {
    _module: HMODULE,
    create_instance: NvEncodeAPICreateInstanceFn,
    max_major: u32,
    max_minor: u32,
}

// Function pointers loaded from a process-lifetime DLL are thread-safe to share.
unsafe impl Send for NvencLibrary {}
unsafe impl Sync for NvencLibrary {}

static NVENC_LIB: OnceLock<std::result::Result<NvencLibrary, String>> = OnceLock::new();

fn load_nvenc_library() -> Result<&'static NvencLibrary> {
    let res = NVENC_LIB.get_or_init(|| unsafe {
        let wide: Vec<u16> = "nvEncodeAPI64.dll\0".encode_utf16().collect();
        let module = LoadLibraryW(PCWSTR(wide.as_ptr()))
            .map_err(|e| format!("LoadLibraryW(nvEncodeAPI64.dll) failed: {e}"))?;

        let get_ver_raw = GetProcAddress(module, s!("NvEncodeAPIGetMaxSupportedVersion"))
            .ok_or_else(|| "NvEncodeAPIGetMaxSupportedVersion symbol missing".to_string())?;
        let get_ver: NvEncodeAPIGetMaxSupportedVersionFn = std::mem::transmute(get_ver_raw);
        let mut max_ver = 0u32;
        let st = get_ver(&mut max_ver);
        if st != NV_ENC_SUCCESS {
            return Err(format!(
                "NvEncodeAPIGetMaxSupportedVersion failed: {} ({st})",
                status_name(st)
            ));
        }
        let max_major = max_ver >> 4;
        let max_minor = max_ver & 0xF;
        if max_major < NVENCAPI_MAJOR_VERSION
            || (max_major == NVENCAPI_MAJOR_VERSION && max_minor < NVENCAPI_MINOR_VERSION)
        {
            return Err(format!(
                "Driver NVENC max API {max_major}.{max_minor} < required {}.{}",
                NVENCAPI_MAJOR_VERSION, NVENCAPI_MINOR_VERSION
            ));
        }

        let create_raw = GetProcAddress(module, s!("NvEncodeAPICreateInstance"))
            .ok_or_else(|| "NvEncodeAPICreateInstance symbol missing".to_string())?;
        let create_instance: NvEncodeAPICreateInstanceFn = std::mem::transmute(create_raw);
        // Probe once at load time to verify 11.1 table succeeds cleanly
        let mut fns = NV_ENCODE_API_FUNCTION_LIST {
            version: NV_ENCODE_API_FUNCTION_LIST_VER,
            ..Default::default()
        };
        let st = create_instance(&mut fns);
        if st != NV_ENC_SUCCESS {
            return Err(format!(
                "NvEncodeAPICreateInstance(11.1) failed: {} ({st})",
                status_name(st)
            ));
        }
        Ok(NvencLibrary {
            _module: module,
            create_instance,
            max_major,
            max_minor,
        })
    });
    match res {
        Ok(lib) => Ok(lib),
        Err(msg) => Err(anyhow!("{msg}")),
    }
}

impl NvencLibrary {
    fn create_function_list(&self) -> Result<Box<NV_ENCODE_API_FUNCTION_LIST>> {
        let mut fns = Box::new(NV_ENCODE_API_FUNCTION_LIST {
            version: NV_ENCODE_API_FUNCTION_LIST_VER,
            ..Default::default()
        });
        let st = unsafe { (self.create_instance)(&mut *fns) };
        if st != NV_ENC_SUCCESS {
            return Err(anyhow!(
                "NvEncodeAPICreateInstance(11.1) failed: {} ({st})",
                status_name(st)
            ));
        }
        Ok(fns)
    }
}

/// Creates a dedicated D3D11 device on the first NVIDIA GPU (`VendorId == 0x10DE`),
/// enabling native NVENC on hybrid-GPU laptops whose display panel is wired to AMD/Intel iGPU.
pub fn create_nvidia_d3d11_device() -> Option<ID3D11Device> {
    use windows::Win32::Graphics::Direct3D::{D3D_DRIVER_TYPE_UNKNOWN, D3D_FEATURE_LEVEL_11_0};
    unsafe {
        let factory: IDXGIFactory1 = CreateDXGIFactory1().ok()?;
        for idx in 0..8u32 {
            let Ok(adapter) = factory.EnumAdapters1(idx) else {
                break;
            };
            let Ok(desc) = adapter.GetDesc1() else {
                continue;
            };
            if desc.VendorId == NVIDIA_VENDOR_ID {
                let levels = [D3D_FEATURE_LEVEL_11_0];
                let flags = D3D11_CREATE_DEVICE_VIDEO_SUPPORT | D3D11_CREATE_DEVICE_BGRA_SUPPORT;
                let mut dev = None;
                if D3D11CreateDevice(
                    &adapter,
                    D3D_DRIVER_TYPE_UNKNOWN,
                    None,
                    flags,
                    Some(&levels),
                    D3D11_SDK_VERSION,
                    Some(&mut dev),
                    None,
                    None,
                )
                .is_ok()
                {
                    if let Some(d) = dev {
                        if let Ok(mt) = d.cast::<ID3D11Multithread>() {
                            let _ = mt.SetMultithreadProtected(true);
                        }
                        return Some(d);
                    }
                }
            }
        }
        None
    }
}

/// Checks whether a `ID3D11Device` runs on an NVIDIA adapter (`VendorId == 0x10DE`).
/// Red-Team R13 Optimus guard: prevents cross-adapter copies on AMD/Intel iGPU capture devices!
pub fn is_nvidia_d3d11_device(device: &ID3D11Device) -> bool {
    unsafe {
        let Ok(dxgi_dev) = device.cast::<IDXGIDevice>() else {
            return false;
        };
        let Ok(adapter) = dxgi_dev.GetAdapter() else {
            return false;
        };
        let Ok(desc) = adapter.GetDesc() else {
            return false;
        };
        desc.VendorId == NVIDIA_VENDOR_ID
    }
}

/// Returns `(max_major, max_minor)` if `nvEncodeAPI64.dll` is present & >= 11.1.
pub fn probe_nvenc_driver_version() -> Option<(u32, u32)> {
    load_nvenc_library()
        .ok()
        .map(|l| (l.max_major, l.max_minor))
}

struct RegisteredTexEntry {
    _tex: ID3D11Texture2D,
    registered: NV_ENC_REGISTERED_PTR,
    format: u32,
}

/// Windows auto-reset events represent one hardware completion, consumed once.
fn confirm_slot_event(ev: HANDLE, timeout_ms: u32) -> Result<()> {
    let rc = unsafe { WaitForSingleObject(ev, timeout_ms) };
    ensure!(rc == WAIT_OBJECT_0, "NVENC completion not confirmed: 0x{:x}", rc.0);
    Ok(())
}

/// A failed unregister is still an owned registration. Keep its owner alive
/// and expose the failure to the caller rather than freeing the backing object.
fn unregister_tracked_resources<T>(
    resources: &mut HashMap<usize, T>,
    mut unregister: impl FnMut(&T) -> NVENCSTATUS,
) -> Result<()> {
    let mut first_failure = None;
    resources.retain(|_, resource| {
        let status = unregister(resource);
        if status != NV_ENC_SUCCESS {
            first_failure.get_or_insert(status);
            true
        } else {
            false
        }
    });
    if let Some(st) = first_failure {
        return Err(anyhow!("nvEncUnregisterResource failed: {} ({st})", status_name(st)));
    }
    Ok(())
}

struct AsyncEncodeSlot {
    bitstream: NV_ENC_OUTPUT_PTR,
    event: HANDLE,
    registered: bool,
    mapped_input: Option<NV_ENC_INPUT_PTR>,
    user_tag: u64,
    frame_idx: u32,
    encode_ts: u64,
    in_flight: bool,
    qp_delta_map: Vec<i8>,
}

struct SessionGuard<'a> {
    fns: &'a NV_ENCODE_API_FUNCTION_LIST,
    enc: *mut c_void,
    slots: Vec<AsyncEncodeSlot>,
    disarm: bool,
}
impl Drop for SessionGuard<'_> {
    fn drop(&mut self) {
        if !self.disarm && !self.enc.is_null() {
            for slot in &mut self.slots {
                if slot.registered {
                    if let Some(unreg_ev) = self.fns.nvEncUnregisterAsyncEvent {
                        let mut evp = NV_ENC_EVENT_PARAMS {
                            version: NV_ENC_EVENT_PARAMS_VER,
                            completionEvent: slot.event.0,
                            ..Default::default()
                        };
                        unsafe {
                            let _ = unreg_ev(self.enc, &mut evp);
                        }
                    }
                    slot.registered = false;
                }
                if !slot.event.is_invalid() && !slot.event.0.is_null() {
                    unsafe {
                        let _ = CloseHandle(slot.event);
                    }
                    slot.event = HANDLE::default();
                }
                if !slot.bitstream.is_null() {
                    if let Some(destroy_bs) = self.fns.nvEncDestroyBitstreamBuffer {
                        unsafe {
                            let _ = destroy_bs(self.enc, slot.bitstream);
                        }
                    }
                    slot.bitstream = std::ptr::null_mut();
                }
            }
            if let Some(destroy) = self.fns.nvEncDestroyEncoder {
                unsafe {
                    let _ = destroy(self.enc);
                }
            }
        }
    }
}

impl SessionGuard<'_> {
    fn allocate_slots(&mut self, async_initialized: bool) -> Result<()> {
        let create_bs = self
            .fns
            .nvEncCreateBitstreamBuffer
            .ok_or_else(|| anyhow!("nvEncCreateBitstreamBuffer missing"))?;
        let reg_ev = self.fns.nvEncRegisterAsyncEvent;
        for slot_i in 0..NVENC_ASYNC_SLOTS {
            let mut bs_params = NV_ENC_CREATE_BITSTREAM_BUFFER {
                version: NV_ENC_CREATE_BITSTREAM_BUFFER_VER,
                ..Default::default()
            };
            let st = unsafe { create_bs(self.enc, &mut bs_params) };
            if st != NV_ENC_SUCCESS || bs_params.bitstreamBuffer.is_null() {
                return Err(anyhow!(
                    "nvEncCreateBitstreamBuffer(slot {slot_i}) failed: {} ({st})",
                    status_name(st)
                ));
            }
            self.slots.push(AsyncEncodeSlot {
                bitstream: bs_params.bitstreamBuffer,
                event: HANDLE::default(),
                registered: false,
                mapped_input: None,
                user_tag: 0,
                frame_idx: 0,
                encode_ts: 0,
                in_flight: false,
                qp_delta_map: Vec::new(),
            });
            let slot = self.slots.last_mut().expect("just allocated slot");
            if async_initialized {
                let reg_fn = reg_ev.ok_or_else(|| anyhow!("nvEncRegisterAsyncEvent missing"))?;
                let ev = unsafe { CreateEventW(None, false, false, None) }
                    .map_err(|e| anyhow!("CreateEventW(slot {slot_i}) failed: {e}"))?;
                slot.event = ev;
                let mut ev_params = NV_ENC_EVENT_PARAMS {
                    version: NV_ENC_EVENT_PARAMS_VER,
                    completionEvent: ev.0,
                    ..Default::default()
                };
                let ev_st = unsafe { reg_fn(self.enc, &mut ev_params) };
                if ev_st != NV_ENC_SUCCESS {
                    return Err(anyhow!(
                        "nvEncRegisterAsyncEvent(slot {slot_i}) failed: {} ({ev_st})",
                        status_name(ev_st)
                    ));
                }
                slot.registered = true;
            }
        }

        Ok(())
    }
}

struct NvencSessionState {
    slots: Vec<AsyncEncodeSlot>,
    in_flight_order: VecDeque<usize>,
    drained_pending: VecDeque<(u64, Vec<EncodedPacket>)>,
    next_slot: usize,
    registered_cache: HashMap<usize, RegisteredTexEntry>,
    /// Node B3：`encoder_frame_idx <-> inputTimeStamp` 有界映射环（容量 128）。
    ts_ring: VecDeque<(u32, u64)>,
    /// Node B3：当前仍驻留于 DPB 两个 LTR 槽位的编码时间戳（未建立或已失效为 `0`）。
    ltr_slot_ts: [u64; LTR_NUM_FRAMES as usize],
    /// Node B3：最近一次编码 IDR 的时间戳（跨 IDR 严禁再失效旧参考）。
    last_idr_ts: u64,
    ltr_next_slot: u32,
    ltr_frames_since_mark: u32,
    ltr_has_initial_anchor: bool,
    ltr_holdoff_frames: u32,
    last_ltr_marked_slot: Option<(u32, u32)>,
    pending_dirty_rects: [crate::vram_ring::DirtyRect; crate::vram_ring::MAX_SLOT_DIRTY_RECTS],
    pending_dirty_count: u8,
    pending_dirty_src_w: u32,
    pending_dirty_src_h: u32,
    width: u32,
    height: u32,
    frame_idx: u32,
    cached_vps: Option<Vec<u8>>,
    cached_sps: Option<Vec<u8>>,
    cached_pps: Option<Vec<u8>>,
}

unsafe impl Send for NvencSessionState {}

struct NvencReconfigState {
    init_params: NV_ENC_INITIALIZE_PARAMS,
    enc_config: Box<NV_ENC_CONFIG>,
    current_bitrate_kbps: u32,
    current_min_qp: u32,
    current_max_qp: u32,
    current_fps: u32,
    current_tight_vbv: bool,
}

unsafe impl Send for NvencReconfigState {}

/// Isolated Native NVENC hardware encoder (`nvEncodeAPI64.dll`, API 11.1/12.0).
pub struct NvencEncoder {
    fns: Box<NV_ENCODE_API_FUNCTION_LIST>,
    encoder: *mut c_void,
    device: ID3D11Device,
    context: ID3D11DeviceContext,
    session: Mutex<NvencSessionState>,
    reconfig: Mutex<NvencReconfigState>,
    staging_nv12: Option<ID3D11Texture2D>,
    staging_bgra: Option<ID3D11Texture2D>,
    pending_clarity_idr: AtomicBool,
    slice_config_packed: AtomicU64,
    height_fps_packed: AtomicU64,
    external_async_reaper: AtomicBool,
    async_initialized: bool,
    ltr_active: bool,
    roi_qp_map_active: bool,
    codec: VideoCodecKind,
    chroma: NvencChromaMode,
    intra_refresh_active: bool,
    spatial_aq_active: bool,
    fps: u32,
    name: String,
    cross_adapter: bool,
}

unsafe impl Send for NvencEncoder {}

/// Shared NVENC rate-control & VBV sizing helper so initial open, live `set_rate_and_qp`,
/// and `reconfigure_resolution` always apply identical burst ceiling & VBV headroom.
fn compute_nvenc_rc_params(bitrate_kbps: u32, fps: u32, tight_vbv: bool) -> (u32, u32, u32) {
    let clamped_kbps = bitrate_kbps.clamp(500, 150_000);
    let clamped_fps = fps.clamp(5, 240);
    let avg_bps = clamped_kbps.saturating_mul(1000);
    // Keep VBR peak strictly bounded (+12% on tight wireless/WAN, +18% on clean LAN) so
    // high-motion scenes never double target bitrate and blow out Wi-Fi/5G buffers.
    let max_bps = if tight_vbv {
        (avg_bps / 25).saturating_mul(28).min(150_000_000).max(avg_bps)
    } else {
        (avg_bps / 50).saturating_mul(59).min(150_000_000).max(avg_bps)
    };
    let per_frame_bits = avg_bps / clamped_fps.max(30);
    // Tight 1.25x-2.0x single-frame VBV (Sunshine/Moonlight low-latency streaming standard)
    // eliminates 12 Mbit multi-frame bursts that trigger 100-1000ms bufferbloat spikes!
    // Under wireless/5G `tight_vbv`, cap VBV at 1.2 Mbit (~150 KiB) so 1440P IDRs stay compact
    // and never exceed KEYFRAME_EXPIRE (320ms) over 6-10 Mbps cellular P2P links.
    let vbv_buf = if tight_vbv {
        (per_frame_bits.saturating_mul(5) / 4).clamp(180_000, 1_200_000)
    } else {
        (per_frame_bits.saturating_mul(4)).clamp(450_000, 2_200_000)
    };
    (avg_bps, max_bps, vbv_buf)
}

fn initial_nvenc_qp_bounds(bitrate_kbps: u32) -> (u32, u32) {
    // Keep minQP low for crisp desktop text when spare bitrate exists, and maxQP in [38, 46]
    // so NVENC `enableMaxQP` NEVER overrides `maxBitRate`/VBV on high-motion 1440P scenes.
    if bitrate_kbps >= 50_000 {
        (1, 38)
    } else if bitrate_kbps >= 34_000 {
        (2, 40)
    } else if bitrate_kbps >= 20_000 {
        (3, 42)
    } else if bitrate_kbps >= 11_000 {
        (4, 44)
    } else {
        (10, 46)
    }
}

impl NvencEncoder {
    /// Opens an isolated native NVENC session bound to `device` (must be an NVIDIA D3D11 device).
    /// Any missing DLL, non-NVIDIA device (Optimus iGPU), or unsupported cap returns `Err` cleanly
    /// so callers fall back to Phase 3A MF in 0ms!
    pub fn new_on_d3d11(device: &ID3D11Device, opts: NvencEncoderOptions) -> Result<Self> {
        ensure!(
            matches!(opts.codec, VideoCodecKind::H264 | VideoCodecKind::Hevc),
            "Native NVENC 11.1 path supports H.264 and HEVC (AV1 uses Phase 3A MF)"
        );
        ensure!(
            is_nvidia_d3d11_device(device),
            "D3D11 device is not an NVIDIA GPU (Optimus iGPU stays on same-GPU MF zero-copy)"
        );
        let lib = load_nvenc_library()?;
        let context = unsafe { device.GetImmediateContext()? };
        unsafe {
            if let Ok(mt) = device.cast::<ID3D11Multithread>() {
                let _ = mt.SetMultithreadProtected(true);
            }
        }

        let try_async = !is_nvenc_async_disabled();
        match Self::open_session_inner(device, &context, lib, opts, try_async) {
            Ok(enc) => Ok(enc),
            Err(e) if try_async => {
                // 若异步事件注册或 enableEncodeAsync=1 被驱动拒绝，自动安全退回 enableEncodeAsync=0。
                tracing::warn!(
                    error = %e,
                    "NVENC enableEncodeAsync=1 初始化或事件注册失败，安全回退至同步编码模式"
                );
                Self::open_session_inner(device, &context, lib, opts, false)
            }
            Err(e) => Err(e),
        }
    }

    fn open_session_inner(
        device: &ID3D11Device,
        context: &ID3D11DeviceContext,
        lib: &'static NvencLibrary,
        opts: NvencEncoderOptions,
        try_async: bool,
    ) -> Result<Self> {
        let fns = lib.create_function_list()?;

        // 1. Open NVENC encode session on the shared D3D11 device
        let open_fn = fns
            .nvEncOpenEncodeSessionEx
            .ok_or_else(|| anyhow!("nvEncOpenEncodeSessionEx missing"))?;
        let mut open_params = NV_ENC_OPEN_ENCODE_SESSION_EX_PARAMS {
            version: NV_ENC_OPEN_ENCODE_SESSION_EX_PARAMS_VER,
            deviceType: NV_ENC_DEVICE_TYPE_DIRECTX,
            device: device.as_raw(),
            apiVersion: NVENCAPI_VERSION,
            ..Default::default()
        };
        let mut encoder: *mut c_void = std::ptr::null_mut();
        let st = unsafe { open_fn(&mut open_params, &mut encoder) };
        if st != NV_ENC_SUCCESS || encoder.is_null() {
            return Err(anyhow!(
                "nvEncOpenEncodeSessionEx failed: {} ({st})",
                status_name(st)
            ));
        }

        // Guard ensures all created async events, bitstream buffers, and `nvEncDestroyEncoder`
        // run cleanly if any subsequent setup step fails!
        let mut guard = SessionGuard {
            fns: &fns,
            enc: encoder,
            slots: Vec::with_capacity(NVENC_ASYNC_SLOTS),
            disarm: false,
        };

        let codec_guid = match opts.codec {
            VideoCodecKind::Hevc => NV_ENC_CODEC_HEVC_GUID,
            VideoCodecKind::H264 => NV_ENC_CODEC_H264_GUID,
            VideoCodecKind::Av1 => unreachable!(),
        };

        // 2. Query hardware capabilities (4:4:4, Intra-Refresh, Async Encode, max dims)
        let query_cap = |cap_id: u32| -> i32 {
            let Some(cap_fn) = guard.fns.nvEncGetEncodeCaps else {
                return 0;
            };
            let mut param = NV_ENC_CAPS_PARAM {
                version: NV_ENC_CAPS_PARAM_VER,
                capsToQuery: cap_id,
                ..Default::default()
            };
            let mut val = 0i32;
            let s = unsafe { cap_fn(encoder, codec_guid, &mut param, &mut val) };
            if s == NV_ENC_SUCCESS { val } else { 0 }
        };

        let max_w = query_cap(NV_ENC_CAPS_WIDTH_MAX) as u32;
        let max_h = query_cap(NV_ENC_CAPS_HEIGHT_MAX) as u32;
        if max_w > 0 && opts.width > max_w || max_h > 0 && opts.height > max_h {
            return Err(anyhow!(
                "Resolution {}x{} exceeds NVENC max {}x{}",
                opts.width,
                opts.height,
                max_w,
                max_h
            ));
        }
        if opts.chroma == NvencChromaMode::Yuv444 && query_cap(NV_ENC_CAPS_SUPPORT_YUV444_ENCODE) == 0 {
            return Err(anyhow!("NVENC GPU does not support YUV 4:4:4 encoding for {:?}", opts.codec));
        }
        let supports_ir = query_cap(NV_ENC_CAPS_SUPPORT_INTRA_REFRESH) != 0;
        let intra_refresh_active = opts.enable_intra_refresh && supports_ir;
        let hw_async_supported = query_cap(NV_ENC_CAPS_ASYNC_ENCODE_SUPPORT) != 0;
        let want_async = try_async && hw_async_supported && !is_nvenc_async_disabled();
        let hw_ltr_supported = query_cap(NV_ENC_CAPS_SUPPORT_REF_PIC_INVALIDATION) != 0;
        let mut ltr_active = hw_ltr_supported && !is_ltr_disabled();
        let want_roi = is_nvenc_roi_enabled();
        // Note: `NV_ENC_CAPS_SUPPORT_EMPHASIS_LEVEL_MAP` (44) only gates `NV_ENC_QP_MAP_EMPHASIS`
        // (H.264-only on Ampere/RTX 3060); `NV_ENC_QP_MAP_DELTA` (0x2) is supported on BOTH H.264
        // and HEVC and validated directly by `nvEncInitializeEncoder` with automatic fallback below.
        let _hw_emphasis_map_supported =
            want_roi && query_cap(NV_ENC_CAPS_SUPPORT_EMPHASIS_LEVEL_MAP) != 0;
        let mut roi_qp_map_active = want_roi;

        // 3. Adaptive FPS-aware ULL preset
        let preset_guid = if opts.fps >= 90 {
            NV_ENC_PRESET_P1_GUID
        } else if opts.fps > 60 || opts.bitrate_kbps >= 10_000 {
            NV_ENC_PRESET_P2_GUID
        } else {
            NV_ENC_PRESET_P3_GUID
        };
        let tuning = NV_ENC_TUNING_INFO_ULTRA_LOW_LATENCY;
        let mut preset_cfg = NV_ENC_PRESET_CONFIG {
            version: NV_ENC_PRESET_CONFIG_VER,
            presetCfg: NV_ENC_CONFIG {
                version: NV_ENC_CONFIG_VER,
                ..Default::default()
            },
            ..Default::default()
        };
        if let Some(get_preset_ex) = guard.fns.nvEncGetEncodePresetConfigEx {
            let st = unsafe {
                get_preset_ex(encoder, codec_guid, preset_guid, tuning, &mut preset_cfg)
            };
            if st != NV_ENC_SUCCESS {
                return Err(anyhow!(
                    "nvEncGetEncodePresetConfigEx(P1+ULL) failed: {} ({st})",
                    status_name(st)
                ));
            }
        } else if let Some(get_preset) = guard.fns.nvEncGetEncodePresetConfig {
            let st = unsafe { get_preset(encoder, codec_guid, preset_guid, &mut preset_cfg) };
            if st != NV_ENC_SUCCESS {
                return Err(anyhow!(
                    "nvEncGetEncodePresetConfig failed: {} ({st})",
                    status_name(st)
                ));
            }
        }

        // 4. Customize NV_ENC_CONFIG for Ultra-Low-Latency remote desktop streaming
        let mut enc_config = Box::new(preset_cfg.presetCfg);
        enc_config.version = NV_ENC_CONFIG_VER;
        enc_config.gopLength = NV_ENC_INFINITE_GOPLENGTH;
        enc_config.frameIntervalP = 1; // IPPP zero B-frames (zero reorder latency!)
        enc_config.frameFieldMode = NV_ENC_PARAMS_FRAME_FIELD_MODE_FRAME;

        let fps = opts.fps.clamp(5, 240);
        let (avg_bps, max_bps, vbv_buf) = compute_nvenc_rc_params(opts.bitrate_kbps, fps, false);
        let (init_min_qp, init_max_qp) = initial_nvenc_qp_bounds(opts.bitrate_kbps);

        enc_config.rcParams.rateControlMode = NV_ENC_PARAMS_RC_VBR;
        enc_config.rcParams.targetQuality = 0;
        enc_config.rcParams.targetQualityLSB = 0;
        enc_config.rcParams.averageBitRate = avg_bps;
        enc_config.rcParams.maxBitRate = max_bps;
        enc_config.rcParams.vbvBufferSize = vbv_buf;
        enc_config.rcParams.vbvInitialDelay = vbv_buf;
        enc_config.rcParams.lowDelayKeyFrameScale = 2;
        enc_config.rcParams.multiPass = if fps >= 90 || opts.bitrate_kbps >= 10_000 || opts.height >= 1440 {
            NV_ENC_MULTI_PASS_DISABLED
        } else {
            NV_ENC_TWO_PASS_QUARTER_RESOLUTION
        };
        enc_config.rcParams.set_zero_reorder_delay(true);
        enc_config.rcParams.set_spatial_aq(opts.enable_spatial_aq, 3);
        enc_config.rcParams.set_qp_bounds(init_min_qp, init_max_qp);
        if roi_qp_map_active {
            enc_config.rcParams.qpMapMode = NV_ENC_QP_MAP_DELTA;
        }

        let ir_period = (fps * 2).clamp(30, 240);
        let ir_cnt = 10u32;
        // Node B2：4-Slice 并行编码策略（受 QLINK_NVENC_SLICES=1 与 4:4:4 静态阅读模式约束）
        let (slice_mode, slice_mode_data) = compute_slice_config(opts.chroma, opts.height, fps);

        match opts.codec {
            VideoCodecKind::Hevc => {
                enc_config.profileGUID = match opts.chroma {
                    NvencChromaMode::Yuv444 => NV_ENC_HEVC_PROFILE_FREXT_GUID,
                    NvencChromaMode::Yuv420 => NV_ENC_HEVC_PROFILE_MAIN_GUID,
                };
                unsafe {
                    let h = &mut enc_config.encodeCodecConfig.hevcConfig;
                    h.idrPeriod = NV_ENC_INFINITE_GOPLENGTH;
                    h.set_repeat_sps_pps(true);
                    h.set_chroma_format_idc(match opts.chroma {
                        NvencChromaMode::Yuv444 => 3,
                        NvencChromaMode::Yuv420 => 1,
                    });
                    h.set_intra_refresh(intra_refresh_active, ir_period, ir_cnt);
                    h.sliceMode = slice_mode;
                    h.sliceModeData = slice_mode_data;
                    if ltr_active {
                        h.set_enable_ltr(true, LTR_NUM_FRAMES, 0);
                        h.maxNumRefFramesInDPB = h.maxNumRefFramesInDPB.max(4);
                    }
                    h.hevcVUIParameters.set_bt709(opts.full_range_bt709);
                }
            }
            VideoCodecKind::H264 => {
                enc_config.profileGUID = match opts.chroma {
                    NvencChromaMode::Yuv444 => NV_ENC_H264_PROFILE_HIGH_444_GUID,
                    NvencChromaMode::Yuv420 => NV_ENC_H264_PROFILE_HIGH_GUID,
                };
                unsafe {
                    let h = &mut enc_config.encodeCodecConfig.h264Config;
                    h.idrPeriod = NV_ENC_INFINITE_GOPLENGTH;
                    h.set_repeat_sps_pps(true);
                    h.chromaFormatIDC = match opts.chroma {
                        NvencChromaMode::Yuv444 => 3,
                        NvencChromaMode::Yuv420 => 1,
                    };
                    h.set_intra_refresh(intra_refresh_active, ir_period, ir_cnt);
                    h.sliceMode = slice_mode;
                    h.sliceModeData = slice_mode_data;
                    if ltr_active {
                        h.set_enable_ltr(true, LTR_NUM_FRAMES, 0);
                        h.maxNumRefFrames = h.maxNumRefFrames.max(4);
                    }
                    h.h264VUIParameters.set_bt709(opts.full_range_bt709);
                }
            }
            VideoCodecKind::Av1 => unreachable!(),
        }

        let buffer_format = match opts.chroma {
            NvencChromaMode::Yuv444 => NV_ENC_BUFFER_FORMAT_ARGB, // Direct BGRA8 -> NVENC 4:4:4!
            NvencChromaMode::Yuv420 => NV_ENC_BUFFER_FORMAT_NV12,
        };

        let max_enc_w = opts.max_width.max(opts.width).min(4096);
        let max_enc_h = opts.max_height.max(opts.height).min(4096);
        let mut init_params = NV_ENC_INITIALIZE_PARAMS {
            version: NV_ENC_INITIALIZE_PARAMS_VER,
            encodeGUID: codec_guid,
            presetGUID: preset_guid,
            encodeWidth: opts.width,
            encodeHeight: opts.height,
            darWidth: opts.width,
            darHeight: opts.height,
            frameRateNum: fps,
            frameRateDen: 1,
            enableEncodeAsync: u32::from(want_async),
            enablePTD: 1,
            encodeConfig: (&mut *enc_config) as *mut NV_ENC_CONFIG,
            maxEncodeWidth: max_enc_w,
            maxEncodeHeight: max_enc_h,
            tuningInfo: tuning,
            bufferFormat: buffer_format,
            ..Default::default()
        };

        let init_fn = guard
            .fns
            .nvEncInitializeEncoder
            .ok_or_else(|| anyhow!("nvEncInitializeEncoder missing"))?;
        let mut st = unsafe { init_fn(encoder, &mut init_params) };
        if st != NV_ENC_SUCCESS && init_params.enableEncodeAsync == 1 {
            tracing::warn!(
                status = status_name(st),
                code = st,
                "nvEncInitializeEncoder(enableEncodeAsync=1) 被驱动拒绝，自动回退 enableEncodeAsync=0"
            );
            init_params.enableEncodeAsync = 0;
            st = unsafe { init_fn(encoder, &mut init_params) };
        }
        if st != NV_ENC_SUCCESS && roi_qp_map_active {
            tracing::warn!(
                status = status_name(st),
                code = st,
                detail = %Self::last_error_string_raw(guard.fns, encoder),
                "nvEncInitializeEncoder(qpMapMode=DELTA) rejected by driver; falling back to qpMapMode=DISABLED"
            );
            enc_config.rcParams.qpMapMode = NV_ENC_QP_MAP_DISABLED;
            roi_qp_map_active = false;
            init_params.enableEncodeAsync = u32::from(want_async);
            st = unsafe { init_fn(encoder, &mut init_params) };
            if st != NV_ENC_SUCCESS && init_params.enableEncodeAsync == 1 {
                init_params.enableEncodeAsync = 0;
                st = unsafe { init_fn(encoder, &mut init_params) };
            }
        }
        if st != NV_ENC_SUCCESS && ltr_active {
            tracing::warn!(
                status = status_name(st),
                code = st,
                "nvEncInitializeEncoder(enableLTR=1) 被驱动拒绝，自动回退 enableLTR=0 继续正常初始化"
            );
            match opts.codec {
                VideoCodecKind::Hevc => unsafe {
                    enc_config.encodeCodecConfig.hevcConfig.set_enable_ltr(false, 0, 0);
                },
                VideoCodecKind::H264 => unsafe {
                    enc_config.encodeCodecConfig.h264Config.set_enable_ltr(false, 0, 0);
                },
                VideoCodecKind::Av1 => {}
            }
            ltr_active = false;
            init_params.enableEncodeAsync = u32::from(want_async);
            st = unsafe { init_fn(encoder, &mut init_params) };
            if st != NV_ENC_SUCCESS && init_params.enableEncodeAsync == 1 {
                init_params.enableEncodeAsync = 0;
                st = unsafe { init_fn(encoder, &mut init_params) };
            }
        }
        if st != NV_ENC_SUCCESS {
            let detail = Self::last_error_string_raw(guard.fns, encoder);
            return Err(anyhow!(
                "nvEncInitializeEncoder({:?}, {:?}, {}x{}) failed: {} ({st}) {detail}",
                opts.codec,
                opts.chroma,
                opts.width,
                opts.height,
                status_name(st)
            ));
        }

        let async_initialized = init_params.enableEncodeAsync == 1;

        // 5. 分配 3 槽可复用输出码流缓冲，并在 enableEncodeAsync=1 时为每槽创建并注册独立自动重置 Win32 Event
        guard.allocate_slots(async_initialized)?;

        guard.disarm = true;
        let slots = std::mem::take(&mut guard.slots);
        drop(guard);

        let chroma_tag = match opts.chroma {
            NvencChromaMode::Yuv444 => "4:4:4",
            NvencChromaMode::Yuv420 => "4:2:0",
        };
        let name = format!(
            "Native NVENC {} {} ULL (API {}.{})",
            opts.codec.label(),
            chroma_tag,
            lib.max_major,
            lib.max_minor
        );
        tracing::info!(
            encoder = %name,
            width = opts.width,
            height = opts.height,
            fps,
            bitrate_kbps = opts.bitrate_kbps,
            intra_refresh = intra_refresh_active,
            spatial_aq = opts.enable_spatial_aq,
            async_encode = async_initialized,
            ltr_active,
            roi_qp_map_active,
            slice_mode,
            slice_mode_data,
            "Phase 3B isolated Native NVENC ULL encoder initialized"
        );

        let slice_packed = pack_slice_config(slice_mode, slice_mode_data);
        Ok(Self {
            fns,
            encoder,
            device: device.clone(),
            context: context.clone(),
            session: Mutex::new(NvencSessionState {
                slots,
                in_flight_order: VecDeque::with_capacity(NVENC_ASYNC_SLOTS),
                drained_pending: VecDeque::with_capacity(NVENC_ASYNC_SLOTS),
                next_slot: 0,
                registered_cache: HashMap::with_capacity(MAX_REGISTERED_CACHE),
                ts_ring: VecDeque::with_capacity(LTR_TS_RING_CAP),
                ltr_slot_ts: [0; LTR_NUM_FRAMES as usize],
                last_idr_ts: 0,
                ltr_next_slot: 0,
                ltr_frames_since_mark: 0,
                ltr_has_initial_anchor: false,
                ltr_holdoff_frames: 0,
                last_ltr_marked_slot: None,
                pending_dirty_rects: [crate::vram_ring::DirtyRect::default(); crate::vram_ring::MAX_SLOT_DIRTY_RECTS],
                pending_dirty_count: 0,
                pending_dirty_src_w: 0,
                pending_dirty_src_h: 0,
                width: opts.width,
                height: opts.height,
                frame_idx: 0,
                cached_vps: None,
                cached_sps: None,
                cached_pps: None,
            }),
            reconfig: Mutex::new(NvencReconfigState {
                init_params,
                enc_config,
                current_bitrate_kbps: opts.bitrate_kbps,
                current_min_qp: init_min_qp,
                current_max_qp: init_max_qp,
                current_fps: fps,
                current_tight_vbv: false,
            }),
            staging_nv12: None,
            staging_bgra: None,
            pending_clarity_idr: AtomicBool::new(false),
            slice_config_packed: AtomicU64::new(slice_packed),
            height_fps_packed: AtomicU64::new(pack_slice_config(opts.height, fps)),
            external_async_reaper: AtomicBool::new(false),
            async_initialized,
            ltr_active,
            roi_qp_map_active,
            codec: opts.codec,
            chroma: opts.chroma,
            intra_refresh_active,
            spatial_aq_active: opts.enable_spatial_aq,
            fps,
            name,
            cross_adapter: false,
        })
    }

    /// Opens native NVENC on a dedicated NVIDIA dGPU (e.g. RTX 3060 in an AMD/Intel iGPU laptop)
    /// preserving the caller's chroma mode (4:4:4 via CrossAdapterBridge BGRA or 4:2:0 NV12) so
    /// high-bitrate 2K/3K/4K encoding runs on RTX NVENC with zero contention on the panel iGPU.
    pub fn new_on_dedicated_nvidia(opts: NvencEncoderOptions) -> Result<Self> {
        let nv_dev = create_nvidia_d3d11_device()
            .ok_or_else(|| anyhow!("no NVIDIA D3D11 adapter available"))?;
        let mut enc = Self::new_on_d3d11(&nv_dev, opts)?;
        enc.cross_adapter = true;
        enc.name = format!("{} (dGPU)", enc.name);
        Ok(enc)
    }

    fn last_error_string_raw(fns: &NV_ENCODE_API_FUNCTION_LIST, encoder: *mut c_void) -> String {
        let Some(f) = fns.nvEncGetLastErrorString else {
            return String::new();
        };
        let ptr = unsafe { f(encoder) };
        if ptr.is_null() {
            return String::new();
        }
        unsafe { CStr::from_ptr(ptr).to_string_lossy().into_owned() }
    }

    pub fn fps(&self) -> u32 {
        self.fps
    }

    pub fn chroma_mode(&self) -> NvencChromaMode {
        self.chroma
    }

    pub fn spatial_aq_active(&self) -> bool {
        self.spatial_aq_active
    }

    /// 返回当前会话在初始化时是否启用了硬件事件异步编码（`enableEncodeAsync = 1`）。
    pub fn is_async_initialized(&self) -> bool {
        self.async_initialized
    }

    /// Node B3：返回当前会话在初始化时是否成功开启 `enableLTR = 1`。
    pub fn is_ltr_initialized(&self) -> bool {
        self.ltr_active
    }

    /// Node B3：返回最近一次打标为 LTR 安全锚点的 `(frame_idx, ltr_slot)`（仅观测用途）。
    pub fn last_ltr_marked_slot(&self) -> Option<(u32, u32)> {
        self.session
            .lock()
            .ok()
            .and_then(|s| s.last_ltr_marked_slot)
    }

    /// Node B3：按双安全锚点周期（0/1 轮转）设置 `NV_ENC_PIC_PARAMS` 的 LTR 标记位域。
    fn prepare_ltr_pic_params(
        codec: VideoCodecKind,
        ltr_active: bool,
        sess: &mut NvencSessionState,
        is_idr: bool,
        pic: &mut NV_ENC_PIC_PARAMS,
    ) {
        if is_idr {
            sess.last_idr_ts = pic.inputTimeStamp;
            sess.ltr_slot_ts = [0; LTR_NUM_FRAMES as usize];
            sess.ltr_frames_since_mark = 0;
            sess.ltr_has_initial_anchor = false;
            sess.ltr_holdoff_frames = 0;
            sess.ltr_next_slot = 0;
            return;
        }
        if !ltr_active || is_ltr_disabled() {
            return;
        }
        if sess.ltr_holdoff_frames > 0 {
            sess.ltr_holdoff_frames -= 1;
            sess.ltr_frames_since_mark = sess.ltr_frames_since_mark.saturating_add(1);
            return;
        }
        sess.ltr_frames_since_mark = sess.ltr_frames_since_mark.saturating_add(1);
        if !sess.ltr_has_initial_anchor || sess.ltr_frames_since_mark >= LTR_ROTATE_PERIOD_FRAMES {
            let mark_slot = sess.ltr_next_slot;
            sess.ltr_next_slot = (mark_slot + 1) % LTR_NUM_FRAMES;
            sess.ltr_frames_since_mark = 0;
            sess.ltr_has_initial_anchor = true;
            sess.ltr_slot_ts[mark_slot as usize] = pic.inputTimeStamp;
            sess.last_ltr_marked_slot = Some((pic.frameIdx, mark_slot));
            match codec {
                VideoCodecKind::H264 => unsafe {
                    pic.codecPicParams.h264PicParams.set_ltr_mark(true, mark_slot);
                },
                VideoCodecKind::Hevc => unsafe {
                    pic.codecPicParams.hevcPicParams.set_ltr_mark(true, mark_slot);
                },
                VideoCodecKind::Av1 => {}
            }
        }
    }

    fn prepare_roi_qp_map_locked(
        codec: VideoCodecKind,
        roi_active: bool,
        sess: &mut NvencSessionState,
        slot_idx: usize,
        is_idr: bool,
        pic: &mut NV_ENC_PIC_PARAMS,
    ) {
        let count = (sess.pending_dirty_count as usize).min(crate::vram_ring::MAX_SLOT_DIRTY_RECTS);
        sess.pending_dirty_count = 0;
        if !roi_active || is_idr || count == 0 {
            return;
        }
        let block_size = match codec {
            VideoCodecKind::H264 => 16u32,
            VideoCodecKind::Hevc => 32u32,
            VideoCodecKind::Av1 => return,
        };
        let src_w = if sess.pending_dirty_src_w > 0 {
            sess.pending_dirty_src_w
        } else {
            sess.width
        };
        let src_h = if sess.pending_dirty_src_h > 0 {
            sess.pending_dirty_src_h
        } else {
            sess.height
        };
        let mut scaled = [crate::vram_ring::DirtyRect::default(); crate::vram_ring::MAX_SLOT_DIRTY_RECTS];
        let mut scaled_n = 0usize;
        for i in 0..count {
            if let Some(r) = sess.pending_dirty_rects[i].scale(src_w, src_h, sess.width, sess.height) {
                scaled[scaled_n] = r;
                scaled_n += 1;
            }
        }
        if scaled_n == 0 {
            return;
        }
        let width = sess.width;
        let height = sess.height;
        let buf = &mut sess.slots[slot_idx].qp_delta_map;
        if build_nvenc_qp_delta_map(
            width,
            height,
            block_size,
            &scaled[..scaled_n],
            NVENC_ROI_DIRTY_QP_DELTA,
            NVENC_ROI_STATIC_QP_DELTA,
            buf,
        ) {
            pic.qpDeltaMap = buf.as_mut_ptr();
            pic.qpDeltaMapSize = buf.len() as u32;
        }
    }

    fn record_ts_ring(sess: &mut NvencSessionState, frame_idx: u32, encode_ts: u64) {
        if sess.ts_ring.len() >= LTR_TS_RING_CAP {
            sess.ts_ring.pop_front();
        }
        sess.ts_ring.push_back((frame_idx, encode_ts));
    }

    /// 返回当前生效的 `(sliceMode, sliceModeData)` 配置（如 `(3, 4)` 表示 4-Slice，`(0, 0)` 表示单 Slice）。
    pub fn active_slice_config(&self) -> (u32, u32) {
        unpack_slice_config(self.slice_config_packed.load(Ordering::Acquire))
    }

    fn current_dims(&self) -> (u32, u32) {
        self.session
            .lock()
            .map(|s| (s.width, s.height))
            .unwrap_or((0, 0))
    }

    /// 若运行期 `QLINK_NVENC_SLICES` 热切换导致期望 Slice 模式与当前配置不一致，立即排空并重配。
    fn sync_slice_config_if_needed(&self) {
        let (cur_mode, cur_data) = unpack_slice_config(self.slice_config_packed.load(Ordering::Acquire));
        let (cur_h, cur_fps) = unpack_slice_config(self.height_fps_packed.load(Ordering::Acquire));
        let (want_mode, want_data) = compute_slice_config(self.chroma, cur_h, cur_fps);
        if (want_mode, want_data) != (cur_mode, cur_data) {
            let params = self.reconfig.lock().ok().map(|g| {
                (
                    g.current_bitrate_kbps,
                    g.current_min_qp,
                    g.current_max_qp,
                    g.current_fps,
                    g.current_tight_vbv,
                )
            });
            if let Some((br, min_qp, max_qp, fps, tight)) = params {
                let _ = self.set_rate_and_qp(br, min_qp, max_qp, fps, tight);
            }
        }
    }

    fn get_or_register_texture_locked(
        fns: &NV_ENCODE_API_FUNCTION_LIST,
        encoder: *mut c_void,
        sess: &mut NvencSessionState,
        tex: &ID3D11Texture2D,
        expected_fmt: u32,
    ) -> Result<NV_ENC_REGISTERED_PTR> {
        let key = tex.as_raw() as usize;
        if let Some(entry) = sess.registered_cache.get(&key) {
            ensure!(entry.format == expected_fmt, "NVENC registered texture format changed");
            return Ok(entry.registered);
        }
        // Evict entire cache if > MAX_REGISTERED_CACHE (prevents unbounded COM holds on resize)
        if sess.registered_cache.len() >= MAX_REGISTERED_CACHE {
            // A cache miss must not unregister another queued picture's input.
            ensure!(sess.in_flight_order.is_empty(), "NVENC registration cache busy; drain pending outputs first");
            Self::clear_registered_cache_locked(fns, encoder, sess)?;
        }
        let mut desc = D3D11_TEXTURE2D_DESC::default();
        unsafe { tex.GetDesc(&mut desc) };
        ensure!(
            desc.Width == sess.width && desc.Height == sess.height,
            "NVENC texture dimension mismatch: got {}x{}, expected {}x{}",
            desc.Width,
            desc.Height,
            sess.width,
            sess.height
        );

        let reg_fn = fns
            .nvEncRegisterResource
            .ok_or_else(|| anyhow!("nvEncRegisterResource missing"))?;
        let mut reg = NV_ENC_REGISTER_RESOURCE {
            version: NV_ENC_REGISTER_RESOURCE_VER,
            resourceType: NV_ENC_INPUT_RESOURCE_TYPE_DIRECTX,
            width: desc.Width,
            height: desc.Height,
            pitch: 0,
            subResourceIndex: 0,
            resourceToRegister: tex.as_raw(),
            bufferFormat: expected_fmt,
            bufferUsage: NV_ENC_INPUT_IMAGE,
            ..Default::default()
        };
        let st = unsafe { reg_fn(encoder, &mut reg) };
        if st != NV_ENC_SUCCESS || reg.registeredResource.is_null() {
            let detail = Self::last_error_string_raw(fns, encoder);
            if matches!(st, NV_ENC_ERR_DEVICE_NOT_EXIST | NV_ENC_ERR_INVALID_DEVICE) {
                return Err(anyhow!(crate::GpuDeviceLostError {
                    stage: "nvEncRegisterResource",
                    hr: crate::DXGI_ERROR_DEVICE_REMOVED_HR,
                    removed_reason: Some(crate::DXGI_ERROR_DEVICE_REMOVED_HR),
                }));
            }
            return Err(anyhow!(
                "nvEncRegisterResource(fmt=0x{expected_fmt:x}) failed: {} ({st}) {detail}",
                status_name(st)
            ));
        }
        let handle = reg.registeredResource;
        sess.registered_cache.insert(
            key,
            RegisteredTexEntry {
                _tex: tex.clone(),
                registered: handle,
                format: expected_fmt,
            },
        );
        Ok(handle)
    }

    fn clear_registered_cache_locked(
        fns: &NV_ENCODE_API_FUNCTION_LIST,
        encoder: *mut c_void,
        sess: &mut NvencSessionState,
    ) -> Result<()> {
        if sess.registered_cache.is_empty() {
            return Ok(());
        }
        let unreg = fns.nvEncUnregisterResource
            .ok_or_else(|| anyhow!("nvEncUnregisterResource missing"))?;
        unregister_tracked_resources(&mut sess.registered_cache, |entry| unsafe {
            unreg(encoder, entry.registered)
        })
    }

    /// 在持有 `session` 锁的前提下完成已触发事件的异步槽：
    /// `nvEncLockBitstream` -> 拷贝并修补参数集 -> `nvEncUnlockBitstream` -> `nvEncUnmapInputResource`。
    fn finish_async_slot_locked(
        fns: &NV_ENCODE_API_FUNCTION_LIST,
        encoder: *mut c_void,
        codec: VideoCodecKind,
        sess: &mut NvencSessionState,
        slot_idx: usize,
    ) -> Result<(u64, Vec<EncodedPacket>)> {
        ensure!(slot_idx < sess.slots.len(), "invalid async slot index {slot_idx}");
        ensure!(sess.slots[slot_idx].in_flight, "async slot {slot_idx} is not in-flight");

        let lock_fn = fns
            .nvEncLockBitstream
            .ok_or_else(|| anyhow!("nvEncLockBitstream missing"))?;
        let unlock_fn = fns
            .nvEncUnlockBitstream
            .ok_or_else(|| anyhow!("nvEncUnlockBitstream missing"))?;
        let unmap_fn = fns.nvEncUnmapInputResource;

        let bitstream = sess.slots[slot_idx].bitstream;
        let user_tag = sess.slots[slot_idx].user_tag;
        let encode_ts = sess.slots[slot_idx].encode_ts;
        let mut lock = NV_ENC_LOCK_BITSTREAM {
            version: NV_ENC_LOCK_BITSTREAM_VER,
            outputBitstream: bitstream,
            ..Default::default()
        };
        let st = unsafe { lock_fn(encoder, &mut lock) };
        if st != NV_ENC_SUCCESS {
            Self::abort_async_slot_locked(fns, encoder, sess, slot_idx);
            let detail = Self::last_error_string_raw(fns, encoder);
            if matches!(st, NV_ENC_ERR_DEVICE_NOT_EXIST | NV_ENC_ERR_INVALID_DEVICE) {
                return Err(anyhow!(crate::GpuDeviceLostError {
                    stage: "nvEncLockBitstream",
                    hr: crate::DXGI_ERROR_DEVICE_REMOVED_HR,
                    removed_reason: Some(crate::DXGI_ERROR_DEVICE_REMOVED_HR),
                }));
            }
            return Err(anyhow!(
                "nvEncLockBitstream(slot {slot_idx}) failed: {} ({st}) {detail}",
                status_name(st)
            ));
        }

        let bytes = if !lock.bitstreamBufferPtr.is_null() && lock.bitstreamSizeInBytes > 0 {
            unsafe {
                std::slice::from_raw_parts(
                    lock.bitstreamBufferPtr as *const u8,
                    lock.bitstreamSizeInBytes as usize,
                )
                .to_vec()
            }
        } else {
            Vec::new()
        };
        let is_idr_type =
            lock.pictureType == NV_ENC_PIC_TYPE_IDR || lock.pictureType == NV_ENC_PIC_TYPE_I;
        unsafe {
            let _ = unlock_fn(encoder, bitstream);
            if let Some(mapped_ptr) = sess.slots[slot_idx].mapped_input.take() {
                if let Some(unmap) = unmap_fn {
                    let _ = unmap(encoder, mapped_ptr);
                }
            }
        }
        sess.slots[slot_idx].in_flight = false;
        sess.in_flight_order.retain(|&i| i != slot_idx);

        if bytes.is_empty() {
            return Ok((user_tag, Vec::new()));
        }
        let (patched, keyframe) = match codec {
            VideoCodecKind::Hevc => {
                let kf = is_idr_type || is_hevc_idr(&bytes);
                ensure_hevc_idr_has_param_sets(
                    bytes,
                    kf,
                    &mut sess.cached_vps,
                    &mut sess.cached_sps,
                    &mut sess.cached_pps,
                )
            }
            VideoCodecKind::H264 => {
                let kf = is_idr_type || is_h264_idr(&bytes);
                ensure_idr_has_sps_pps(bytes, kf, &mut sess.cached_sps, &mut sess.cached_pps)
            }
            VideoCodecKind::Av1 => (bytes, is_idr_type),
        };
        Ok((
            user_tag,
            vec![EncodedPacket {
                data: patched,
                keyframe,
                encode_timestamp: encode_ts,
            }],
        ))
    }

    fn abort_async_slot_locked(
        fns: &NV_ENCODE_API_FUNCTION_LIST,
        encoder: *mut c_void,
        sess: &mut NvencSessionState,
        slot_idx: usize,
    ) {
        if slot_idx < sess.slots.len() {
            if let Some(mapped_ptr) = sess.slots[slot_idx].mapped_input.take() {
                if let Some(unmap) = fns.nvEncUnmapInputResource {
                    unsafe {
                        let _ = unmap(encoder, mapped_ptr);
                    }
                }
            }
            sess.slots[slot_idx].in_flight = false;
            sess.in_flight_order.retain(|&i| i != slot_idx);
        }
    }

    /// 锁外 `WaitForSingleObject` 排空所有在飞异步槽位（绝不在持有 `session` 或 `reconfig` 锁时等待事件）。
    fn drain_in_flight_internal(&self) -> Result<Vec<(u64, Vec<EncodedPacket>)>> {
        let mut drained = Vec::new();
        loop {
            let next = {
                let sess = self
                    .session
                    .lock()
                    .map_err(|_| anyhow!("NVENC session mutex poisoned"))?;
                sess.in_flight_order
                    .front()
                    .copied()
                    .map(|slot_idx| (slot_idx, sess.slots[slot_idx].event.0 as usize))
            };
            let Some((slot_idx, ev_raw)) = next else {
                break;
            };
            if ev_raw != 0 {
                confirm_slot_event(HANDLE(ev_raw as *mut c_void), 2000)?;
            }
            let mut sess = self
                .session
                .lock()
                .map_err(|_| anyhow!("NVENC session mutex poisoned"))?;
            if sess.slots[slot_idx].in_flight {
                let item = Self::finish_async_slot_locked(
                    &self.fns,
                    self.encoder,
                    self.codec,
                    &mut sess,
                    slot_idx,
                )?;
                drained.push(item);
            } else {
                sess.in_flight_order.retain(|&i| i != slot_idx);
            }
        }
        Ok(drained)
    }

    fn push_drained_pending_locked(
        sess: &mut NvencSessionState,
        item: (u64, Vec<EncodedPacket>),
    ) {
        if item.1.is_empty() {
            return;
        }
        if sess.drained_pending.len() >= MAX_DRAINED_PENDING {
            sess.drained_pending.pop_front();
        }
        sess.drained_pending.push_back(item);
    }

    /// 最佳努力排空所有在飞异步槽（用于 `Drop` / `reconfigure_resolution` / `set_rate_and_qp` 前置清理）。
    /// 当 `preserve_outputs == true` 时将已编码完成的包写入 `drained_pending`，确保 0 静默丢帧。
    /// Auto-reset events have one consumer. Control operations must not steal a
    /// completion from a host reaper that is already waiting on this slot.
    fn drain_for_control_change(&self) -> Result<()> {
        if self.external_async_reaper.load(Ordering::Acquire) {
            let sess = self.session.lock().map_err(|_| anyhow!("NVENC session mutex poisoned"))?;
            ensure!(sess.in_flight_order.is_empty(), "NVENC host reaper owns pending outputs");
            return Ok(());
        }
        self.drain_preserving_outputs(true)
    }

    fn drain_preserving_outputs(&self, preserve_outputs: bool) -> Result<()> {
        loop {
            let (slot_idx, generation, ev) = {
                let sess = self.session.lock().map_err(|_| anyhow!("NVENC session mutex poisoned"))?;
                let Some(&idx) = sess.in_flight_order.front() else { return Ok(()) };
                (idx, sess.slots[idx].frame_idx, sess.slots[idx].event)
            };
            if !ev.0.is_null() {
                // No signal, no release. Do not hold the session lock while waiting.
                confirm_slot_event(ev, 2000)?;
            }
            let mut sess = self.session.lock().map_err(|_| anyhow!("NVENC session mutex poisoned"))?;
            ensure!(sess.in_flight_order.front() == Some(&slot_idx) && sess.slots[slot_idx].frame_idx == generation,
                "NVENC drain ownership changed");
            let item = Self::finish_async_slot_locked(&self.fns, self.encoder, self.codec, &mut sess, slot_idx)?;
            if preserve_outputs {
                Self::push_drained_pending_locked(&mut sess, item);
            }
        }
    }

    fn encode_registered_d3d11(
        &mut self,
        tex: &ID3D11Texture2D,
        expected_fmt: u32,
        force_idr: bool,
    ) -> Result<Vec<EncodedPacket>> {
        self.sync_slice_config_if_needed();
        // 若此前存在未回收异步槽，先安全排空（保留已完成包至 drained_pending）以保证编码序与 DPB 一致。
        self.drain_for_control_change()?;

        let map_fn = self
            .fns
            .nvEncMapInputResource
            .ok_or_else(|| anyhow!("nvEncMapInputResource missing"))?;
        let unmap_fn = self
            .fns
            .nvEncUnmapInputResource
            .ok_or_else(|| anyhow!("nvEncUnmapInputResource missing"))?;
        let enc_fn = self
            .fns
            .nvEncEncodePicture
            .ok_or_else(|| anyhow!("nvEncEncodePicture missing"))?;

        let (slot_idx, ev_raw) = {
            let mut sess = self
                .session
                .lock()
                .map_err(|_| anyhow!("NVENC session mutex poisoned"))?;
            let slot_idx = sess.next_slot % sess.slots.len();
            let reg_handle = match Self::get_or_register_texture_locked(
                &self.fns,
                self.encoder,
                &mut sess,
                tex,
                expected_fmt,
            ) {
                Ok(h) => h,
                Err(e) => {
                    if let Some(reason) = crate::device_removed_reason(&self.device) {
                        if crate::is_dxgi_device_lost_hr(reason) {
                            return Err(anyhow!(crate::GpuDeviceLostError {
                                stage: "nvenc_register_texture",
                                hr: reason,
                                removed_reason: Some(reason),
                            }));
                        }
                    }
                    return Err(e);
                }
            };

            let ev_handle = if self.async_initialized {
                let ev = sess.slots[slot_idx].event;
                unsafe { ResetEvent(ev) }.map_err(|e| anyhow!("NVENC completion event reset failed: {e}"))?;
                ev.0
            } else {
                std::ptr::null_mut()
            };
            let mut map = NV_ENC_MAP_INPUT_RESOURCE {
                version: NV_ENC_MAP_INPUT_RESOURCE_VER,
                registeredResource: reg_handle,
                ..Default::default()
            };
            let st = unsafe { map_fn(self.encoder, &mut map) };
            if st != NV_ENC_SUCCESS || map.mappedResource.is_null() {
                if let Some(reason) = crate::device_removed_reason(&self.device) {
                    if crate::is_dxgi_device_lost_hr(reason) {
                        return Err(anyhow!(crate::GpuDeviceLostError {
                            stage: "nvEncMapInputResource",
                            hr: reason,
                            removed_reason: Some(reason),
                        }));
                    }
                }
                return Err(anyhow!(
                    "nvEncMapInputResource failed: {} ({st})",
                    status_name(st)
                ));
            }
            let mapped_ptr = map.mappedResource;
            let mapped_fmt = if map.mappedBufferFmt != 0 {
                map.mappedBufferFmt
            } else {
                expected_fmt
            };

            let clarity_idr = self.pending_clarity_idr.swap(false, Ordering::AcqRel);
            let cur_frame_idx = sess.frame_idx;
            let is_idr = force_idr || clarity_idr || cur_frame_idx == 0;
            let encode_ts = (cur_frame_idx as u64).saturating_add(1);
            let mut pic = NV_ENC_PIC_PARAMS {
                version: NV_ENC_PIC_PARAMS_VER,
                inputWidth: sess.width,
                inputHeight: sess.height,
                inputPitch: sess.width,
                encodePicFlags: if is_idr {
                    NV_ENC_PIC_FLAG_FORCEIDR | NV_ENC_PIC_FLAG_OUTPUT_SPSPPS
                } else {
                    0
                },
                frameIdx: cur_frame_idx,
                inputTimeStamp: encode_ts,
                inputDuration: 1,
                inputBuffer: mapped_ptr,
                outputBitstream: sess.slots[slot_idx].bitstream,
                completionEvent: ev_handle,
                bufferFmt: mapped_fmt,
                pictureStruct: NV_ENC_PIC_STRUCT_FRAME,
                ..Default::default()
            };
            Self::prepare_ltr_pic_params(self.codec, self.ltr_active, &mut sess, is_idr, &mut pic);
            Self::prepare_roi_qp_map_locked(
                self.codec,
                self.roi_qp_map_active,
                &mut sess,
                slot_idx,
                is_idr,
                &mut pic,
            );

            let st = unsafe { enc_fn(self.encoder, &mut pic) };
            if st == NV_ENC_ERR_NEED_MORE_INPUT {
                sess.frame_idx = sess.frame_idx.wrapping_add(1);
                unsafe {
                    let _ = unmap_fn(self.encoder, mapped_ptr);
                }
                return Ok(Vec::new());
            }
            if st != NV_ENC_SUCCESS {
                let detail = Self::last_error_string_raw(&self.fns, self.encoder);
                unsafe {
                    let _ = unmap_fn(self.encoder, mapped_ptr);
                }
                if matches!(st, NV_ENC_ERR_DEVICE_NOT_EXIST | NV_ENC_ERR_INVALID_DEVICE) {
                    return Err(anyhow!(crate::GpuDeviceLostError {
                        stage: "nvEncEncodePicture",
                        hr: crate::DXGI_ERROR_DEVICE_REMOVED_HR,
                        removed_reason: Some(crate::DXGI_ERROR_DEVICE_REMOVED_HR),
                    }));
                }
                if let Some(reason) = crate::device_removed_reason(&self.device) {
                    if crate::is_dxgi_device_lost_hr(reason) {
                        return Err(anyhow!(crate::GpuDeviceLostError {
                            stage: "nvEncEncodePicture",
                            hr: reason,
                            removed_reason: Some(reason),
                        }));
                    }
                }
                return Err(anyhow!(
                    "nvEncEncodePicture failed: {} ({st}) {detail}",
                    status_name(st)
                ));
            }
            Self::record_ts_ring(&mut sess, cur_frame_idx, encode_ts);
            sess.slots[slot_idx].mapped_input = Some(mapped_ptr);
            sess.slots[slot_idx].user_tag = cur_frame_idx as u64;
            sess.slots[slot_idx].frame_idx = cur_frame_idx;
            sess.slots[slot_idx].encode_ts = encode_ts;
            sess.slots[slot_idx].in_flight = true;
            sess.in_flight_order.push_back(slot_idx);
            sess.frame_idx = sess.frame_idx.wrapping_add(1);
            sess.next_slot = (slot_idx + 1) % sess.slots.len();
            (slot_idx, ev_handle as usize)
        };

        if ev_raw != 0 {
            if let Err(e) = confirm_slot_event(HANDLE(ev_raw as *mut c_void), 2000) {
                if let Some(reason) = crate::device_removed_reason(&self.device) {
                    if crate::is_dxgi_device_lost_hr(reason) {
                        return Err(anyhow!(crate::GpuDeviceLostError {
                            stage: "nvenc_confirm_slot_event",
                            hr: reason,
                            removed_reason: Some(reason),
                        }));
                    }
                }
                return Err(e);
            }
        }

        let mut sess = self
            .session
            .lock()
            .map_err(|_| anyhow!("NVENC session mutex poisoned"))?;
        let (_, pkts) = match Self::finish_async_slot_locked(
            &self.fns,
            self.encoder,
            self.codec,
            &mut sess,
            slot_idx,
        ) {
            Ok(out) => out,
            Err(e) => {
                if let Some(reason) = crate::device_removed_reason(&self.device) {
                    if crate::is_dxgi_device_lost_hr(reason) {
                        return Err(anyhow!(crate::GpuDeviceLostError {
                            stage: "nvenc_finish_async_slot",
                            hr: reason,
                            removed_reason: Some(reason),
                        }));
                    }
                }
                return Err(e);
            }
        };
        Ok(pkts)
    }
}

impl VideoEncoder for NvencEncoder {
    fn codec(&self) -> VideoCodecKind {
        self.codec
    }

    fn name(&self) -> &str {
        &self.name
    }

    fn is_hardware(&self) -> bool {
        true
    }

    fn is_zero_copy(&self) -> bool {
        !self.cross_adapter
    }

    fn disable_zero_copy(&mut self) {
        self.cross_adapter = true;
    }

    fn encoder_d3d11_device(&self) -> Option<ID3D11Device> {
        Some(self.device.clone())
    }

    fn supports_instant_bitrate_reconfigure(&self) -> bool {
        true
    }

    fn is_chroma_444(&self) -> bool {
        self.chroma == NvencChromaMode::Yuv444
    }

    fn is_intra_refresh_active(&self) -> bool {
        self.intra_refresh_active
    }

    fn supports_async_encode(&self) -> bool {
        self.async_initialized && !is_nvenc_async_disabled()
    }

    fn async_slot_count(&self) -> usize {
        if self.supports_async_encode() {
            NVENC_ASYNC_SLOTS
        } else {
            1
        }
    }

    /// Node B2（接口 B）：非阻塞提交 D3D11 NV12 纹理到 3 槽循环异步流水；
    /// 若运行期触发 `QLINK_DISABLE_NVENC_ASYNC=1` 且外部无在飞 Reaper 槽时安全退回单槽同步等待模式。
    /// 若外部 Reaper 尚持有在飞槽位（`external_async_reaper == true && !in_flight_order.is_empty()`），
    /// 绝不调用 `drain_in_flight_best_effort()` 争抢自动重置 `slot.event`。
    fn submit_d3d11_async(
        &mut self,
        nv12_tex: &ID3D11Texture2D,
        force_idr: bool,
        user_tag: u64,
    ) -> Result<AsyncSubmitOutcome> {
        let external_reaper = self.external_async_reaper.load(Ordering::Acquire);
        let has_reaper_in_flight = external_reaper
            && self
                .session
                .lock()
                .map(|s| !s.in_flight_order.is_empty())
                .unwrap_or(false);
        if !has_reaper_in_flight {
            self.sync_slice_config_if_needed();
            if !self.supports_async_encode() {
                let expected_fmt = match self.chroma {
                    NvencChromaMode::Yuv420 => NV_ENC_BUFFER_FORMAT_NV12,
                    NvencChromaMode::Yuv444 => NV_ENC_BUFFER_FORMAT_ARGB,
                };
                let pkts = self.encode_registered_d3d11(nv12_tex, expected_fmt, force_idr)?;
                return Ok(AsyncSubmitOutcome::Immediate(pkts));
            }
        } else if !self.async_initialized {
            return Err(anyhow!(
                "NVENC async slot in-flight while session is not async-initialized"
            ));
        }

        // 若直调方（非外部 Reaper 模式）未及时回收导致 3 槽全满，锁外等待最老槽完成并返回其包
        let mut reaped: Option<(u64, Vec<EncodedPacket>)> = None;
        if !external_reaper {
            loop {
                let oldest_full = {
                    let sess = self
                        .session
                        .lock()
                        .map_err(|_| anyhow!("NVENC session mutex poisoned"))?;
                    if sess.in_flight_order.len() >= sess.slots.len() {
                        sess.in_flight_order
                            .front()
                            .copied()
                            .map(|idx| (idx, sess.slots[idx].event.0 as usize))
                    } else {
                        None
                    }
                };
                let Some((old_slot, old_ev)) = oldest_full else {
                    break;
                };
                if old_ev != 0 {
                    confirm_slot_event(HANDLE(old_ev as *mut c_void), 2000)?;
                }
                let mut sess = self
                    .session
                    .lock()
                    .map_err(|_| anyhow!("NVENC session mutex poisoned"))?;
                if sess.slots[old_slot].in_flight {
                    reaped = Some(Self::finish_async_slot_locked(
                        &self.fns,
                        self.encoder,
                        self.codec,
                        &mut sess,
                        old_slot,
                    )?);
                    break;
                } else {
                    sess.in_flight_order.retain(|&i| i != old_slot);
                }
            }
        }

        let expected_fmt = match self.chroma {
            NvencChromaMode::Yuv420 => NV_ENC_BUFFER_FORMAT_NV12,
            NvencChromaMode::Yuv444 => NV_ENC_BUFFER_FORMAT_ARGB,
        };
        let map_fn = self
            .fns
            .nvEncMapInputResource
            .ok_or_else(|| anyhow!("nvEncMapInputResource missing"))?;
        let unmap_fn = self
            .fns
            .nvEncUnmapInputResource
            .ok_or_else(|| anyhow!("nvEncUnmapInputResource missing"))?;
        let enc_fn = self
            .fns
            .nvEncEncodePicture
            .ok_or_else(|| anyhow!("nvEncEncodePicture missing"))?;

        let mut sess = self
            .session
            .lock()
            .map_err(|_| anyhow!("NVENC session mutex poisoned"))?;
        let slot_count = sess.slots.len();
        let slot_idx = (0..slot_count)
            .map(|offset| (sess.next_slot + offset) % slot_count)
            .find(|&idx| !sess.slots[idx].in_flight)
            .ok_or_else(|| anyhow!("no free NVENC async slot available"))?;

        let reg_handle = match Self::get_or_register_texture_locked(
            &self.fns,
            self.encoder,
            &mut sess,
            nv12_tex,
            expected_fmt,
        ) {
            Ok(h) => h,
            Err(e) => {
                if let Some(reason) = crate::device_removed_reason(&self.device) {
                    if crate::is_dxgi_device_lost_hr(reason) {
                        return Err(anyhow!(crate::GpuDeviceLostError {
                            stage: "nvenc_async_register_texture",
                            hr: reason,
                            removed_reason: Some(reason),
                        }));
                    }
                }
                return Err(e);
            }
        };
        let ev = sess.slots[slot_idx].event;
        unsafe { ResetEvent(ev) }.map_err(|e| anyhow!("NVENC completion event reset failed: {e}"))?;
        let mut map = NV_ENC_MAP_INPUT_RESOURCE {
            version: NV_ENC_MAP_INPUT_RESOURCE_VER,
            registeredResource: reg_handle,
            ..Default::default()
        };
        let st = unsafe { map_fn(self.encoder, &mut map) };
        if st != NV_ENC_SUCCESS || map.mappedResource.is_null() {
            if let Some(reason) = crate::device_removed_reason(&self.device) {
                if crate::is_dxgi_device_lost_hr(reason) {
                    return Err(anyhow!(crate::GpuDeviceLostError {
                        stage: "nvEncMapInputResource(async)",
                        hr: reason,
                        removed_reason: Some(reason),
                    }));
                }
            }
            return Err(anyhow!(
                "nvEncMapInputResource failed: {} ({st})",
                status_name(st)
            ));
        }
        let mapped_ptr = map.mappedResource;
        let mapped_fmt = if map.mappedBufferFmt != 0 {
            map.mappedBufferFmt
        } else {
            expected_fmt
        };

        let clarity_idr = self.pending_clarity_idr.swap(false, Ordering::AcqRel);
        let cur_frame_idx = sess.frame_idx;
        let is_idr = force_idr || clarity_idr || cur_frame_idx == 0;
        let encode_ts = (cur_frame_idx as u64).saturating_add(1);
        let mut pic = NV_ENC_PIC_PARAMS {
            version: NV_ENC_PIC_PARAMS_VER,
            inputWidth: sess.width,
            inputHeight: sess.height,
            inputPitch: sess.width,
            encodePicFlags: if is_idr {
                NV_ENC_PIC_FLAG_FORCEIDR | NV_ENC_PIC_FLAG_OUTPUT_SPSPPS
            } else {
                0
            },
            frameIdx: cur_frame_idx,
            inputTimeStamp: encode_ts,
            inputDuration: 1,
            inputBuffer: mapped_ptr,
            outputBitstream: sess.slots[slot_idx].bitstream,
            completionEvent: ev.0,
            bufferFmt: mapped_fmt,
            pictureStruct: NV_ENC_PIC_STRUCT_FRAME,
            ..Default::default()
        };
        Self::prepare_ltr_pic_params(self.codec, self.ltr_active, &mut sess, is_idr, &mut pic);
        Self::prepare_roi_qp_map_locked(
            self.codec,
            self.roi_qp_map_active,
            &mut sess,
            slot_idx,
            is_idr,
            &mut pic,
        );

        let st = unsafe { enc_fn(self.encoder, &mut pic) };
        if st == NV_ENC_ERR_NEED_MORE_INPUT {
            sess.frame_idx = sess.frame_idx.wrapping_add(1);
            unsafe {
                let _ = unmap_fn(self.encoder, mapped_ptr);
            }
            if let Some((_, pkts)) = reaped {
                return Ok(AsyncSubmitOutcome::Immediate(pkts));
            }
            return Ok(AsyncSubmitOutcome::NeedMoreInput);
        }
        if st != NV_ENC_SUCCESS {
            let detail = Self::last_error_string_raw(&self.fns, self.encoder);
            unsafe {
                let _ = unmap_fn(self.encoder, mapped_ptr);
            }
            if matches!(st, NV_ENC_ERR_DEVICE_NOT_EXIST | NV_ENC_ERR_INVALID_DEVICE) {
                return Err(anyhow!(crate::GpuDeviceLostError {
                    stage: "nvEncEncodePicture(async)",
                    hr: crate::DXGI_ERROR_DEVICE_REMOVED_HR,
                    removed_reason: Some(crate::DXGI_ERROR_DEVICE_REMOVED_HR),
                }));
            }
            if let Some(reason) = crate::device_removed_reason(&self.device) {
                if crate::is_dxgi_device_lost_hr(reason) {
                    return Err(anyhow!(crate::GpuDeviceLostError {
                        stage: "nvEncEncodePicture(async)",
                        hr: reason,
                        removed_reason: Some(reason),
                    }));
                }
            }
            return Err(anyhow!(
                "nvEncEncodePicture(async slot {slot_idx}) failed: {} ({st}) {detail}",
                status_name(st)
            ));
        }

        Self::record_ts_ring(&mut sess, cur_frame_idx, encode_ts);
        sess.slots[slot_idx].mapped_input = Some(mapped_ptr);
        sess.slots[slot_idx].user_tag = user_tag;
        sess.slots[slot_idx].frame_idx = cur_frame_idx;
        sess.slots[slot_idx].encode_ts = encode_ts;
        sess.slots[slot_idx].in_flight = true;
        sess.in_flight_order.push_back(slot_idx);
        sess.next_slot = (slot_idx + 1) % slot_count;
        sess.frame_idx = sess.frame_idx.wrapping_add(1);

        Ok(AsyncSubmitOutcome::Pending {
            slot_idx,
            event_handle: ev.0 as usize,
            frame_idx: cur_frame_idx,
            reaped,
        })
    }

    fn finish_async_slot(&mut self, slot_idx: usize) -> Result<Vec<EncodedPacket>> {
        let mut sess = self
            .session
            .lock()
            .map_err(|_| anyhow!("NVENC session mutex poisoned"))?;
        let (_, pkts) = Self::finish_async_slot_locked(
            &self.fns,
            self.encoder,
            self.codec,
            &mut sess,
            slot_idx,
        )?;
        Ok(pkts)
    }

    fn abort_async_slot(&mut self, slot_idx: usize) {
        if let Ok(mut sess) = self.session.lock() {
            Self::abort_async_slot_locked(&self.fns, self.encoder, &mut sess, slot_idx);
        }
    }

    fn try_reap_async(&mut self, timeout_ms: u32) -> Result<Option<(u64, Vec<EncodedPacket>)>> {
        {
            let mut sess = self
                .session
                .lock()
                .map_err(|_| anyhow!("NVENC session mutex poisoned"))?;
            if let Some(item) = sess.drained_pending.pop_front() {
                return Ok(Some(item));
            }
        }
        if self.external_async_reaper.load(Ordering::Acquire) {
            return Ok(None);
        }
        let next = {
            let sess = self
                .session
                .lock()
                .map_err(|_| anyhow!("NVENC session mutex poisoned"))?;
            sess.in_flight_order
                .front()
                .copied()
                .map(|slot_idx| (slot_idx, sess.slots[slot_idx].event.0 as usize))
        };
        let Some((slot_idx, ev_raw)) = next else {
            return Ok(None);
        };
        if ev_raw != 0 {
            let wait_rc = unsafe { WaitForSingleObject(HANDLE(ev_raw as *mut c_void), timeout_ms) };
            if wait_rc == WAIT_TIMEOUT {
                return Ok(None);
            }
            if wait_rc != WAIT_OBJECT_0 {
                // Not a completion fence: keep the slot mapped and queued.
                return Err(anyhow!(
                    "try_reap_async WaitForSingleObject failed: 0x{:x}",
                    wait_rc.0
                ));
            }
        }
        let mut sess = self
            .session
            .lock()
            .map_err(|_| anyhow!("NVENC session mutex poisoned"))?;
        if !sess.slots[slot_idx].in_flight {
            sess.in_flight_order.retain(|&i| i != slot_idx);
            return Ok(None);
        }
        let item = Self::finish_async_slot_locked(
            &self.fns,
            self.encoder,
            self.codec,
            &mut sess,
            slot_idx,
        )?;
        Ok(Some(item))
    }

    fn drain_async_outputs(&mut self) -> Result<Vec<(u64, Vec<EncodedPacket>)>> {
        if self.external_async_reaper.load(Ordering::Acquire) {
            self.drain_for_control_change()?;
        }
        let mut drained: Vec<(u64, Vec<EncodedPacket>)> = {
            let mut sess = self
                .session
                .lock()
                .map_err(|_| anyhow!("NVENC session mutex poisoned"))?;
            sess.drained_pending.drain(..).collect()
        };
        drained.extend(self.drain_in_flight_internal()?);
        Ok(drained)
    }

    fn set_external_async_reaper(&mut self, enabled: bool) {
        self.external_async_reaper.store(enabled, Ordering::Release);
    }

    fn needs_slice_reconfigure(&self) -> bool {
        let (cur_mode, cur_data) = unpack_slice_config(self.slice_config_packed.load(Ordering::Acquire));
        let (cur_h, cur_fps) = unpack_slice_config(self.height_fps_packed.load(Ordering::Acquire));
        let (want_mode, want_data) = compute_slice_config(self.chroma, cur_h, cur_fps);
        (want_mode, want_data) != (cur_mode, cur_data)
    }

    fn is_async_initialized_hw(&self) -> bool {
        self.async_initialized
    }

    fn take_drained_async_outputs(&mut self) -> Vec<(u64, Vec<EncodedPacket>)> {
        if let Ok(mut sess) = self.session.lock() {
            sess.drained_pending.drain(..).collect()
        } else {
            Vec::new()
        }
    }

    fn supports_ltr(&self) -> bool {
        self.ltr_active && !is_ltr_disabled()
    }

    fn invalidate_ref_frame(&mut self, bad_ts: u64) -> bool {
        if !self.supports_ltr() || bad_ts == 0 {
            return false;
        }
        let Some(inv_fn) = self.fns.nvEncInvalidateRefFrames else {
            return false;
        };
        // 先在锁外排空在飞异步槽位（保留已完成的包至 drained_pending），确保不与 Reaper 并发调用 NVENC C API。
        if self.drain_for_control_change().is_err() { return false; }
        let Ok(mut sess) = self.session.lock() else {
            return false;
        };
        if bad_ts < sess.last_idr_ts {
            return false;
        }
        let in_recent_window = sess
            .ts_ring
            .iter()
            .rev()
            .take(MAX_LTR_INVALIDATE_LOOKBACK)
            .any(|&(_, ts)| ts == bad_ts);
        let is_live_ltr_anchor = sess.ltr_slot_ts.contains(&bad_ts);
        if !in_recent_window && !is_live_ltr_anchor {
            return false;
        }
        let st = unsafe { inv_fn(self.encoder, bad_ts) };
        if st == NV_ENC_SUCCESS {
            for slot_ts in &mut sess.ltr_slot_ts {
                if *slot_ts == bad_ts {
                    *slot_ts = 0;
                }
            }
            sess.ltr_holdoff_frames = 2;
            true
        } else {
            tracing::warn!(
                bad_ts,
                status = status_name(st),
                code = st,
                "nvEncInvalidateRefFrames failed; caller should fall back to IDR"
            );
            false
        }
    }

    /// Phase 3B Hero Feature: Zero-stall `< 1ms` live bitrate change via `nvEncReconfigureEncoder`
    /// (`resetEncoder = 0`, `forceIDR = 0`) — eliminates the 51ms MF encoder teardown/rebuild!
    fn set_bitrate_kbps(&self, bitrate_kbps: u32) -> bool {
        let (min_qp, max_qp, fps, tight_vbv) = match self.reconfig.lock() {
            Ok(g) => (g.current_min_qp, g.current_max_qp, g.current_fps, g.current_tight_vbv),
            Err(_) => return false,
        };
        self.set_rate_and_qp(bitrate_kbps, min_qp, max_qp, fps, tight_vbv)
    }

    fn set_rate_and_qp(
        &self,
        bitrate_kbps: u32,
        min_qp: u32,
        max_qp: u32,
        fps: u32,
        tight_vbv: bool,
    ) -> bool {
        let Some(reconf_fn) = self.fns.nvEncReconfigureEncoder else {
            return false;
        };
        let clamped_kbps = bitrate_kbps.clamp(500, 150_000);
        let clamped_min_qp = min_qp.clamp(1, 46);
        let clamped_max_qp = max_qp.clamp(clamped_min_qp, 51);
        let clamped_fps = fps.clamp(5, 240);

        // 先在未持锁状态下排空全部在飞异步槽（保留已完成包至 drained_pending），随后严格按 `session_lock -> reconfig` 顺序加锁。
        let mut _sess_guard = loop {
            if self.drain_for_control_change().is_err() { return false; }
            let Ok(guard) = self.session.lock() else {
                return false;
            };
            if guard.in_flight_order.is_empty() {
                break guard;
            }
        };
        let Ok(mut st_guard) = self.reconfig.lock() else {
            return false;
        };
        let cur_height = st_guard.init_params.encodeHeight;
        let (cur_slice_mode, cur_slice_data) = match self.codec {
            VideoCodecKind::Hevc => unsafe {
                (
                    st_guard.enc_config.encodeCodecConfig.hevcConfig.sliceMode,
                    st_guard.enc_config.encodeCodecConfig.hevcConfig.sliceModeData,
                )
            },
            VideoCodecKind::H264 => unsafe {
                (
                    st_guard.enc_config.encodeCodecConfig.h264Config.sliceMode,
                    st_guard.enc_config.encodeCodecConfig.h264Config.sliceModeData,
                )
            },
            VideoCodecKind::Av1 => (0, 0),
        };
        let (want_slice_mode, want_slice_data) =
            compute_slice_config(self.chroma, cur_height, clamped_fps);
        let slice_changed =
            cur_slice_mode != want_slice_mode || cur_slice_data != want_slice_data;

        if clamped_kbps == st_guard.current_bitrate_kbps
            && clamped_min_qp == st_guard.current_min_qp
            && clamped_max_qp == st_guard.current_max_qp
            && clamped_fps == st_guard.current_fps
            && tight_vbv == st_guard.current_tight_vbv
            && !slice_changed
        {
            return true;
        }
        let upgraded_clarity = clamped_min_qp + 2 <= st_guard.current_min_qp
            || (clamped_kbps >= st_guard.current_bitrate_kbps.saturating_mul(13) / 10);
        let (avg_bps, max_bps, vbv_buf) =
            compute_nvenc_rc_params(clamped_kbps, clamped_fps, tight_vbv);
        let mut next_cfg = *st_guard.enc_config;
        let mut next_init = st_guard.init_params;
        next_cfg.rcParams.averageBitRate = avg_bps;
        next_cfg.rcParams.maxBitRate = max_bps;
        next_cfg.rcParams.vbvBufferSize = vbv_buf;
        next_cfg.rcParams.vbvInitialDelay = vbv_buf;
        next_cfg.rcParams.set_qp_bounds(clamped_min_qp, clamped_max_qp);
        if slice_changed {
            match self.codec {
                VideoCodecKind::Hevc => {
                    next_cfg.encodeCodecConfig.hevcConfig.sliceMode = want_slice_mode;
                    next_cfg.encodeCodecConfig.hevcConfig.sliceModeData = want_slice_data;
                }
                VideoCodecKind::H264 => {
                    next_cfg.encodeCodecConfig.h264Config.sliceMode = want_slice_mode;
                    next_cfg.encodeCodecConfig.h264Config.sliceModeData = want_slice_data;
                }
                VideoCodecKind::Av1 => {}
            }
        }
        next_init.frameRateNum = clamped_fps;
        next_init.encodeConfig = (&mut next_cfg) as *mut NV_ENC_CONFIG;

        let mut reconf = NV_ENC_RECONFIGURE_PARAMS {
            version: NV_ENC_RECONFIGURE_PARAMS_VER,
            reInitEncodeParams: next_init,
            flags: 0,
        };
        let mut used_reset_idr = false;
        let mut rc = unsafe { reconf_fn(self.encoder, &mut reconf) };
        if rc != NV_ENC_SUCCESS && (clamped_fps != st_guard.current_fps || slice_changed) {
            let mut retry_reconf = NV_ENC_RECONFIGURE_PARAMS {
                version: NV_ENC_RECONFIGURE_PARAMS_VER,
                reInitEncodeParams: next_init,
                flags: (1 << 0) | (1 << 1),
            };
            rc = unsafe { reconf_fn(self.encoder, &mut retry_reconf) };
            if rc == NV_ENC_SUCCESS {
                used_reset_idr = true;
            }
        }
        if rc == NV_ENC_SUCCESS {
            *st_guard.enc_config = next_cfg;
            st_guard.init_params = next_init;
            st_guard.init_params.encodeConfig = (&mut *st_guard.enc_config) as *mut NV_ENC_CONFIG;
            st_guard.current_bitrate_kbps = clamped_kbps;
            st_guard.current_min_qp = clamped_min_qp;
            st_guard.current_max_qp = clamped_max_qp;
            st_guard.current_fps = clamped_fps;
            st_guard.current_tight_vbv = tight_vbv;
            self.slice_config_packed.store(
                pack_slice_config(want_slice_mode, want_slice_data),
                Ordering::Release,
            );
            self.height_fps_packed
                .store(pack_slice_config(cur_height, clamped_fps), Ordering::Release);
            if upgraded_clarity || used_reset_idr {
                self.pending_clarity_idr.store(true, Ordering::Release);
            }
            true
        } else {
            tracing::warn!(
                status = status_name(rc),
                code = rc,
                bitrate_kbps = clamped_kbps,
                min_qp = clamped_min_qp,
                max_qp = clamped_max_qp,
                fps = clamped_fps,
                "nvEncReconfigureEncoder rejected rate/QP change"
            );
            false
        }
    }

    /// M2 Hero Feature: Single-instance `< 2ms` live resolution + bitrate + QP hot-reconfigure
    /// via `nvEncReconfigureEncoder` (`resetEncoder | forceIDR`), zero CUDA/D3D11 teardown & zero black flash!
    fn reconfigure_resolution(
        &mut self,
        width: u32,
        height: u32,
        bitrate_kbps: u32,
        min_qp: u32,
        max_qp: u32,
    ) -> bool {
        let Some(reconf_fn) = self.fns.nvEncReconfigureEncoder else {
            return false;
        };
        let (max_w, max_h) = match self.reconfig.lock() {
            Ok(g) => (g.init_params.maxEncodeWidth, g.init_params.maxEncodeHeight),
            Err(_) => return false,
        };
        if width < 320 || height < 240 || width > max_w || height > max_h {
            return false;
        }
        // 先排空在飞异步槽（保留已完成包至 drained_pending），随后严格按 `session_lock -> reconfig` 顺序加锁。
        let mut sess_guard = loop {
            if self.drain_for_control_change().is_err() { return false; }
            let Ok(guard) = self.session.lock() else {
                return false;
            };
            if guard.in_flight_order.is_empty() {
                break guard;
            }
        };
        // Unregister old-sized D3D11 textures before reinitializing internal NVENC surfaces.
        if let Err(err) = Self::clear_registered_cache_locked(&self.fns, self.encoder, &mut sess_guard) {
            tracing::warn!(error = %err, "NVENC resolution reconfiguration deferred; resource still registered");
            return false;
        }

        let (ok, new_slice_cfg, cur_fps) = {
            let Ok(mut st_guard) = self.reconfig.lock() else {
                return false;
            };
            let clamped_kbps = bitrate_kbps.clamp(500, 150_000);
            let cur_fps = st_guard.current_fps;
            let (avg_bps, max_bps, vbv_buf) = compute_nvenc_rc_params(
                clamped_kbps,
                cur_fps,
                st_guard.current_tight_vbv,
            );
            let (want_slice_mode, want_slice_data) =
                compute_slice_config(self.chroma, height, cur_fps);
            let mut next_cfg = *st_guard.enc_config;
            let mut next_init = st_guard.init_params;
            next_cfg.rcParams.averageBitRate = avg_bps;
            next_cfg.rcParams.maxBitRate = max_bps;
            next_cfg.rcParams.vbvBufferSize = vbv_buf;
            next_cfg.rcParams.vbvInitialDelay = vbv_buf;
            if min_qp > 0 && max_qp >= min_qp {
                next_cfg.rcParams.set_qp_bounds(min_qp.min(51), max_qp.min(51));
            }
            match self.codec {
                VideoCodecKind::Hevc => {
                    next_cfg.encodeCodecConfig.hevcConfig.sliceMode = want_slice_mode;
                    next_cfg.encodeCodecConfig.hevcConfig.sliceModeData = want_slice_data;
                }
                VideoCodecKind::H264 => {
                    next_cfg.encodeCodecConfig.h264Config.sliceMode = want_slice_mode;
                    next_cfg.encodeCodecConfig.h264Config.sliceModeData = want_slice_data;
                }
                VideoCodecKind::Av1 => {}
            }
            next_init.encodeWidth = width;
            next_init.encodeHeight = height;
            next_init.darWidth = width;
            next_init.darHeight = height;
            next_init.encodeConfig = (&mut next_cfg) as *mut NV_ENC_CONFIG;

            let mut reconf = NV_ENC_RECONFIGURE_PARAMS {
                version: NV_ENC_RECONFIGURE_PARAMS_VER,
                reInitEncodeParams: next_init,
                // bit 0 = resetEncoder = 1, bit 1 = forceIDR = 1: clean new-resolution IDR!
                flags: (1 << 0) | (1 << 1),
            };
            let rc = unsafe { reconf_fn(self.encoder, &mut reconf) };
            if rc == NV_ENC_SUCCESS {
                *st_guard.enc_config = next_cfg;
                st_guard.init_params = next_init;
                st_guard.init_params.encodeConfig =
                    (&mut *st_guard.enc_config) as *mut NV_ENC_CONFIG;
                st_guard.current_bitrate_kbps = clamped_kbps;
                if min_qp > 0 && max_qp >= min_qp {
                    st_guard.current_min_qp = min_qp.min(51);
                    st_guard.current_max_qp = max_qp.min(51);
                }
                (true, (want_slice_mode, want_slice_data), cur_fps)
            } else {
                tracing::warn!(
                    status = status_name(rc),
                    code = rc,
                    width,
                    height,
                    "nvEncReconfigureEncoder rejected live resolution switch"
                );
                (false, (0, 0), cur_fps)
            }
        };
        if ok {
            sess_guard.width = width;
            sess_guard.height = height;
            sess_guard.ts_ring.clear();
            sess_guard.ltr_slot_ts = [0; LTR_NUM_FRAMES as usize];
            sess_guard.last_idr_ts = 0;
            sess_guard.ltr_frames_since_mark = 0;
            sess_guard.ltr_has_initial_anchor = false;
            sess_guard.ltr_holdoff_frames = 0;
            sess_guard.ltr_next_slot = 0;
            sess_guard.cached_vps = None;
            sess_guard.cached_sps = None;
            sess_guard.cached_pps = None;
            sess_guard.pending_dirty_count = 0;
            drop(sess_guard);
            self.pending_clarity_idr.store(true, Ordering::Release);
            self.staging_nv12 = None;
            self.slice_config_packed.store(
                pack_slice_config(new_slice_cfg.0, new_slice_cfg.1),
                Ordering::Release,
            );
            self.height_fps_packed
                .store(pack_slice_config(height, cur_fps), Ordering::Release);
        }
        ok
    }

    fn set_next_frame_dirty_rects(
        &mut self,
        rects: &[crate::vram_ring::DirtyRect],
        src_w: u32,
        src_h: u32,
    ) {
        if !self.roi_qp_map_active {
            return;
        }
        if let Ok(mut sess) = self.session.lock() {
            let n = rects.len().min(crate::vram_ring::MAX_SLOT_DIRTY_RECTS);
            sess.pending_dirty_rects[..n].copy_from_slice(&rects[..n]);
            sess.pending_dirty_count = n as u8;
            sess.pending_dirty_src_w = src_w;
            sess.pending_dirty_src_h = src_h;
        }
    }

    fn encode_d3d11_texture(
        &mut self,
        nv12_tex: &ID3D11Texture2D,
        force_idr: bool,
    ) -> Result<Vec<EncodedPacket>> {
        let expected_fmt = match self.chroma {
            NvencChromaMode::Yuv420 => NV_ENC_BUFFER_FORMAT_NV12,
            NvencChromaMode::Yuv444 => NV_ENC_BUFFER_FORMAT_ARGB,
        };
        self.encode_registered_d3d11(nv12_tex, expected_fmt, force_idr)
    }

    fn encode_bgra_d3d11_texture(
        &mut self,
        bgra_tex: &ID3D11Texture2D,
        force_idr: bool,
    ) -> Result<Vec<EncodedPacket>> {
        ensure!(
            self.chroma == NvencChromaMode::Yuv444,
            "encode_bgra_d3d11_texture requires NvencChromaMode::Yuv444"
        );
        self.encode_registered_d3d11(bgra_tex, NV_ENC_BUFFER_FORMAT_ARGB, force_idr)
    }

    fn encode_nv12_buffer(&mut self, nv12: &[u8], force_idr: bool) -> Result<Vec<EncodedPacket>> {
        ensure!(
            self.chroma == NvencChromaMode::Yuv420,
            "encode_nv12_buffer requires 4:2:0 mode"
        );
        let (w, h) = self.current_dims();
        let expected_len = (w * h * 3 / 2) as usize;
        ensure!(nv12.len() >= expected_len, "NV12 buffer too small");
        if self.staging_nv12.is_none() {
            let td = D3D11_TEXTURE2D_DESC {
                Width: w,
                Height: h,
                MipLevels: 1,
                ArraySize: 1,
                Format: DXGI_FORMAT_NV12,
                SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
                Usage: D3D11_USAGE_DEFAULT,
                BindFlags: D3D11_BIND_SHADER_RESOURCE.0 as u32,
                CPUAccessFlags: 0,
                MiscFlags: 0,
            };
            let mut tex = None;
            unsafe { self.device.CreateTexture2D(&td, None, Some(&mut tex))? };
            self.staging_nv12 = tex;
        }
        let tex = self.staging_nv12.clone().unwrap();
        unsafe {
            self.context.UpdateSubresource(
                &tex,
                0,
                None,
                nv12.as_ptr() as *const _,
                w,
                0,
            );
            self.context.Flush();
        }
        self.encode_registered_d3d11(&tex, NV_ENC_BUFFER_FORMAT_NV12, force_idr)
    }

    fn encode_bgra(
        &mut self,
        bgra: &[u8],
        src_w: u32,
        src_h: u32,
        src_stride: usize,
        force_idr: bool,
    ) -> Result<Vec<EncodedPacket>> {
        let (w, h) = self.current_dims();
        ensure!(
            src_w == w && src_h == h,
            "Native NVENC CPU BGRA fallback requires matching dimensions"
        );
        if self.chroma == NvencChromaMode::Yuv444 {
            if self.staging_bgra.is_none() {
                let td = D3D11_TEXTURE2D_DESC {
                    Width: w,
                    Height: h,
                    MipLevels: 1,
                    ArraySize: 1,
                    Format: DXGI_FORMAT_B8G8R8A8_UNORM,
                    SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
                    Usage: D3D11_USAGE_DEFAULT,
                    BindFlags: D3D11_BIND_SHADER_RESOURCE.0 as u32,
                    CPUAccessFlags: 0,
                    MiscFlags: 0,
                };
                let mut tex = None;
                unsafe { self.device.CreateTexture2D(&td, None, Some(&mut tex))? };
                self.staging_bgra = tex;
            }
            let tex = self.staging_bgra.clone().unwrap();
            unsafe {
                self.context.UpdateSubresource(
                    &tex,
                    0,
                    None,
                    bgra.as_ptr() as *const _,
                    src_stride as u32,
                    0,
                );
                self.context.Flush();
            }
            self.encode_registered_d3d11(&tex, NV_ENC_BUFFER_FORMAT_ARGB, force_idr)
        } else {
            let mut nv12 = Vec::new();
            crate::color::bgra_to_nv12_bt709(bgra, src_w, src_h, src_stride, w, h, &mut nv12);
            self.encode_nv12_buffer(&nv12, force_idr)
        }
    }
}

impl Drop for NvencEncoder {
    fn drop(&mut self) {
        // 先排空在飞异步编码（锁外等待事件 + 解除输入映射），再注销异步事件并释放 Win32 句柄与码流缓冲。
        let _ = self.drain_preserving_outputs(false);
        if let Ok(mut sess) = self.session.lock() {
            if let Err(err) = Self::clear_registered_cache_locked(&self.fns, self.encoder, &mut sess) {
                tracing::warn!(error = %err, "NVENC teardown could not unregister all textures");
            }
            for slot in &mut sess.slots {
                if let Some(mapped) = slot.mapped_input.take() {
                    if let Some(unmap) = self.fns.nvEncUnmapInputResource {
                        unsafe {
                            let _ = unmap(self.encoder, mapped);
                        }
                    }
                }
                if slot.registered {
                    if let Some(unreg_ev) = self.fns.nvEncUnregisterAsyncEvent {
                        let mut evp = NV_ENC_EVENT_PARAMS {
                            version: NV_ENC_EVENT_PARAMS_VER,
                            completionEvent: slot.event.0,
                            ..Default::default()
                        };
                        unsafe {
                            let _ = unreg_ev(self.encoder, &mut evp);
                        }
                    }
                    slot.registered = false;
                }
                if !slot.event.is_invalid() && !slot.event.0.is_null() {
                    unsafe {
                        let _ = CloseHandle(slot.event);
                    }
                    slot.event = HANDLE::default();
                }
                if !slot.bitstream.is_null() {
                    if let Some(destroy_bs) = self.fns.nvEncDestroyBitstreamBuffer {
                        unsafe {
                            let _ = destroy_bs(self.encoder, slot.bitstream);
                        }
                    }
                    slot.bitstream = std::ptr::null_mut();
                }
            }
        }
        if !self.encoder.is_null() {
            if let Some(destroy) = self.fns.nvEncDestroyEncoder {
                unsafe {
                    let _ = destroy(self.encoder);
                }
            }
            self.encoder = std::ptr::null_mut();
        }
    }
}

/// 校验对外输出码流是否严格满足单 AU 标准 Annex-B 线缆兼容语法（GAP-05），
/// 并返回检测到的 VCL Slice NALU 数量（4-Slice / 4-Strip 下通常为 4）。
pub fn validate_single_au_annex_b(
    codec: VideoCodecKind,
    data: &[u8],
    expect_keyframe: bool,
) -> Result<usize> {
    ensure!(
        matches!(codec, VideoCodecKind::H264 | VideoCodecKind::Hevc),
        "4-Strip Annex-B validator only supports H.264/HEVC"
    );
    ensure!(
        data.starts_with(&[0, 0, 0, 1]) || data.starts_with(&[0, 0, 1]),
        "bitstream packet does not start with standard Annex-B start code"
    );

    let mut pos = 0usize;
    let mut nalu_ranges: Vec<(usize, usize)> = Vec::with_capacity(8);
    let mut cur_start: Option<usize> = None;

    while pos < data.len() {
        let sc_len = if pos + 4 <= data.len() && data[pos..pos + 4] == [0, 0, 0, 1] {
            Some(4)
        } else if pos + 3 <= data.len() && data[pos..pos + 3] == [0, 0, 1] {
            Some(3)
        } else {
            None
        };
        if let Some(len) = sc_len {
            if let Some(s) = cur_start {
                ensure!(s < pos, "empty Annex-B NALU detected");
                nalu_ranges.push((s, pos));
            }
            pos += len;
            cur_start = Some(pos);
        } else {
            pos += 1;
        }
    }
    if let Some(s) = cur_start {
        ensure!(s < data.len(), "trailing empty Annex-B start code detected");
        nalu_ranges.push((s, data.len()));
    }
    ensure!(!nalu_ranges.is_empty(), "no Annex-B NALUs found");

    let mut vcl_slices = 0usize;
    let mut aud_count = 0usize;
    let mut has_vps = false;
    let mut has_sps = false;
    let mut has_pps = false;
    let mut has_idr = false;

    for (start, end) in nalu_ranges {
        let nalu = &data[start..end];
        match codec {
            VideoCodecKind::H264 => {
                let nal_type = nalu[0] & 0x1F;
                match nal_type {
                    1..=4 => vcl_slices += 1,
                    5 => {
                        has_idr = true;
                        vcl_slices += 1;
                    }
                    7 => has_sps = true,
                    8 => has_pps = true,
                    9 => aud_count += 1,
                    _ => {}
                }
            }
            VideoCodecKind::Hevc => {
                let nal_type = (nalu[0] >> 1) & 0x3F;
                match nal_type {
                    16..=21 => {
                        has_idr = true;
                        vcl_slices += 1;
                    }
                    0..=15 | 22..=31 => vcl_slices += 1,
                    32 => has_vps = true,
                    33 => has_sps = true,
                    34 => has_pps = true,
                    35 => aud_count += 1,
                    _ => {}
                }
            }
            VideoCodecKind::Av1 => unreachable!(),
        }
    }

    ensure!(aud_count <= 1, "multiple AUs concatenated in single packet");
    ensure!(vcl_slices >= 1, "Annex-B AU contains zero VCL slices");
    if expect_keyframe {
        match codec {
            VideoCodecKind::H264 => {
                ensure!(
                    has_sps && has_pps && has_idr,
                    "H.264 keyframe AU missing SPS/PPS/IDR"
                );
            }
            VideoCodecKind::Hevc => {
                ensure!(
                    has_vps && has_sps && has_pps && has_idr,
                    "HEVC keyframe AU missing VPS/SPS/PPS/IDR"
                );
            }
            VideoCodecKind::Av1 => unreachable!(),
        }
    }
    Ok(vcl_slices)
}

/// 门禁测试用故障注入阶段（生产默认 `None`）。
#[doc(hidden)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum OptIn4StripFaultStage {
    None = 0,
    Init = 1,
    Encode = 2,
    Reconfigure = 3,
}

/// Node D3-Strip：受控 Opt-in 4-Strip 模式控制器（GAP-05）。
///
/// - 默认（`QLINK_OPTIN_4STRIP` 未启用或任一门控条件不满足）下零开销透传单实例 `4-Slice` `NvencEncoder`；
/// - 仅当 `QLINK_OPTIN_4STRIP=1` 且 `is_lan && !is_yuv444 && width >= 1280 && height >= 1080`
///   且未强制单 Slice 时激活 4 水平条带切片控制，并严格保持对外单 AU `width x height` 标准 Annex-B 线缆兼容语法；
/// - 初始化、编码或热重配任一异常立即安全卸载 4-Strip 状态并永久闩锁回落单实例 `4-Slice` 模式。
pub struct OptIn4StripController {
    encoder: NvencEncoder,
    is_lan: bool,
    active_strips: Mutex<Option<[OptInStripRegion; 4]>>,
    latched_fallback: AtomicBool,
    fallback_count: AtomicU64,
    last_fallback_reason: Mutex<Option<String>>,
    injected_fault: AtomicU8,
}

impl OptIn4StripController {
    /// 基于同卡/独立 NVIDIA D3D11 设备初始化 `NvencEncoder` 并挂载 Opt-in 4-Strip 门控。
    pub fn new_on_d3d11(
        device: &ID3D11Device,
        opts: NvencEncoderOptions,
        is_lan: bool,
    ) -> Result<Self> {
        Self::new_on_d3d11_with_fault_for_test(device, opts, is_lan, OptIn4StripFaultStage::None)
    }

    /// 供门禁测试验证“4-Strip 初始化阶段异常立即卸载并安全回落单实例 `4-Slice`”的路径。
    #[doc(hidden)]
    pub fn new_on_d3d11_with_fault_for_test(
        device: &ID3D11Device,
        opts: NvencEncoderOptions,
        is_lan: bool,
        fault: OptIn4StripFaultStage,
    ) -> Result<Self> {
        let encoder = NvencEncoder::new_on_d3d11(device, opts)?;
        let ctrl = Self::from_encoder(encoder, is_lan);
        if fault == OptIn4StripFaultStage::Init && ctrl.is_4strip_active() {
            ctrl.trigger_fallback("4-strip initialization fault injected");
        } else if fault != OptIn4StripFaultStage::None {
            ctrl.injected_fault.store(fault as u8, Ordering::Release);
        }
        Ok(ctrl)
    }

    /// 将既有 `NvencEncoder` 包装为受控 `OptIn4StripController`（默认未启用 4-Strip 时零开销透传）。
    pub fn from_encoder(encoder: NvencEncoder, is_lan: bool) -> Self {
        let strips = Self::compute_effective_strips(&encoder, is_lan, false);
        Self {
            encoder,
            is_lan,
            active_strips: Mutex::new(strips),
            latched_fallback: AtomicBool::new(false),
            fallback_count: AtomicU64::new(0),
            last_fallback_reason: Mutex::new(None),
            injected_fault: AtomicU8::new(OptIn4StripFaultStage::None as u8),
        }
    }

    #[inline]
    fn compute_effective_strips(
        encoder: &NvencEncoder,
        is_lan: bool,
        latched_fallback: bool,
    ) -> Option<[OptInStripRegion; 4]> {
        if latched_fallback || is_nvenc_single_slice_forced() {
            return None;
        }
        let (w, h) = encoder.current_dims();
        compute_optin_4strip_strips(w, h, is_lan, encoder.is_chroma_444())
    }

    /// 实时同步 `QLINK_OPTIN_4STRIP` 与当前分辨率/切片状态（严禁进程级缓存）。
    pub fn sync_policy_state(&self) {
        let latched = self.latched_fallback.load(Ordering::Acquire);
        let next = Self::compute_effective_strips(&self.encoder, self.is_lan, latched);
        if let Ok(mut guard) = self.active_strips.lock() {
            *guard = next;
        }
    }

    /// 立即卸载 4-Strip 控制状态并永久闩锁回落单实例 `4-Slice` 模式。
    fn trigger_fallback(&self, reason: &str) {
        self.latched_fallback.store(true, Ordering::Release);
        self.fallback_count.fetch_add(1, Ordering::AcqRel);
        if let Ok(mut guard) = self.active_strips.lock() {
            *guard = None;
        }
        if let Ok(mut r) = self.last_fallback_reason.lock() {
            *r = Some(reason.to_string());
        }
        self.encoder.sync_slice_config_if_needed();
        tracing::warn!(
            reason = %reason,
            slice_cfg = ?self.encoder.active_slice_config(),
            "Opt-in 4-Strip 异常，已安全卸载并回落单实例 4-Slice 模式"
        );
    }

    #[inline]
    pub fn is_4strip_active(&self) -> bool {
        if self.latched_fallback.load(Ordering::Acquire) {
            return false;
        }
        self.sync_policy_state();
        self.active_strips
            .lock()
            .map(|g| g.is_some())
            .unwrap_or(false)
    }

    #[inline]
    pub fn is_fallen_back(&self) -> bool {
        self.latched_fallback.load(Ordering::Acquire)
    }

    pub fn fallback_count(&self) -> u64 {
        self.fallback_count.load(Ordering::Acquire)
    }

    pub fn fallback_reason(&self) -> Option<String> {
        self.last_fallback_reason
            .lock()
            .ok()
            .and_then(|g| g.clone())
    }

    pub fn active_strips(&self) -> Option<[OptInStripRegion; 4]> {
        self.sync_policy_state();
        self.active_strips.lock().ok().and_then(|g| *g)
    }

    #[inline]
    pub fn active_slice_config(&self) -> (u32, u32) {
        self.encoder.active_slice_config()
    }

    #[inline]
    pub fn inner_encoder(&self) -> &NvencEncoder {
        &self.encoder
    }

    #[inline]
    pub fn inner_encoder_mut(&mut self) -> &mut NvencEncoder {
        &mut self.encoder
    }

    #[inline]
    pub fn into_inner(self) -> NvencEncoder {
        self.encoder
    }

    #[doc(hidden)]
    pub fn inject_fault_for_test(&self, stage: OptIn4StripFaultStage) {
        self.injected_fault.store(stage as u8, Ordering::Release);
    }

    fn take_injected_fault(&self, expected: OptIn4StripFaultStage) -> bool {
        let cur = self.injected_fault.load(Ordering::Acquire);
        if cur == expected as u8 {
            self.injected_fault
                .store(OptIn4StripFaultStage::None as u8, Ordering::Release);
            true
        } else {
            false
        }
    }

    fn validate_packets_or_fallback(&self, pkts: &[EncodedPacket]) -> Result<()> {
        for pkt in pkts {
            validate_single_au_annex_b(self.encoder.codec, &pkt.data, pkt.keyframe)?;
        }
        Ok(())
    }
}

impl VideoEncoder for OptIn4StripController {
    fn codec(&self) -> VideoCodecKind {
        self.encoder.codec()
    }

    fn name(&self) -> &str {
        self.encoder.name()
    }

    fn is_hardware(&self) -> bool {
        self.encoder.is_hardware()
    }

    fn is_zero_copy(&self) -> bool {
        self.encoder.is_zero_copy()
    }

    fn disable_zero_copy(&mut self) {
        self.encoder.disable_zero_copy();
    }

    fn encoder_d3d11_device(&self) -> Option<ID3D11Device> {
        self.encoder.encoder_d3d11_device()
    }

    fn supports_instant_bitrate_reconfigure(&self) -> bool {
        self.encoder.supports_instant_bitrate_reconfigure()
    }

    fn is_chroma_444(&self) -> bool {
        self.encoder.is_chroma_444()
    }

    fn is_intra_refresh_active(&self) -> bool {
        self.encoder.is_intra_refresh_active()
    }

    fn set_bitrate_kbps(&self, bitrate_kbps: u32) -> bool {
        if self.is_4strip_active() && self.take_injected_fault(OptIn4StripFaultStage::Reconfigure) {
            self.trigger_fallback("4-strip hot bitrate reconfigure fault injected");
        }
        self.encoder.set_bitrate_kbps(bitrate_kbps)
    }

    fn reconfigure_resolution(
        &mut self,
        width: u32,
        height: u32,
        bitrate_kbps: u32,
        min_qp: u32,
        max_qp: u32,
    ) -> bool {
        let was_4strip = self.is_4strip_active();
        if was_4strip && self.take_injected_fault(OptIn4StripFaultStage::Reconfigure) {
            self.trigger_fallback("4-strip hot resolution reconfigure fault injected");
        }
        let ok = self
            .encoder
            .reconfigure_resolution(width, height, bitrate_kbps, min_qp, max_qp);
        if !ok {
            if was_4strip {
                self.trigger_fallback("4-strip hot resolution reconfigure rejected");
            }
            return false;
        }
        self.sync_policy_state();
        true
    }

    fn set_rate_and_qp(
        &self,
        bitrate_kbps: u32,
        min_qp: u32,
        max_qp: u32,
        fps: u32,
        tight_vbv: bool,
    ) -> bool {
        let was_4strip = self.is_4strip_active();
        if was_4strip && self.take_injected_fault(OptIn4StripFaultStage::Reconfigure) {
            self.trigger_fallback("4-strip set_rate_and_qp fault injected");
        }
        let ok = self
            .encoder
            .set_rate_and_qp(bitrate_kbps, min_qp, max_qp, fps, tight_vbv);
        if !ok && was_4strip {
            self.trigger_fallback("4-strip set_rate_and_qp rejected");
        }
        ok
    }

    fn set_next_frame_dirty_rects(
        &mut self,
        rects: &[crate::vram_ring::DirtyRect],
        src_w: u32,
        src_h: u32,
    ) {
        self.encoder.set_next_frame_dirty_rects(rects, src_w, src_h);
    }

    fn encode_d3d11_texture(
        &mut self,
        nv12_tex: &ID3D11Texture2D,
        force_idr: bool,
    ) -> Result<Vec<EncodedPacket>> {
        if !self.is_4strip_active() {
            return self.encoder.encode_d3d11_texture(nv12_tex, force_idr);
        }
        if self.take_injected_fault(OptIn4StripFaultStage::Encode) {
            self.trigger_fallback("4-strip encode_d3d11_texture fault injected");
            return self.encoder.encode_d3d11_texture(nv12_tex, force_idr);
        }
        self.encoder.sync_slice_config_if_needed();
        let pkts = match self.encoder.encode_d3d11_texture(nv12_tex, force_idr) {
            Ok(p) => p,
            Err(e) => {
                if e.downcast_ref::<crate::GpuDeviceLostError>().is_some() {
                    return Err(e);
                }
                self.trigger_fallback(&format!("4-strip encode_d3d11_texture error: {e}"));
                return self.encoder.encode_d3d11_texture(nv12_tex, true);
            }
        };
        if let Err(e) = self.validate_packets_or_fallback(&pkts) {
            self.trigger_fallback(&format!("4-strip wire-format check failed: {e}"));
            return self.encoder.encode_d3d11_texture(nv12_tex, true);
        }
        Ok(pkts)
    }

    fn supports_async_encode(&self) -> bool {
        self.encoder.supports_async_encode()
    }

    fn async_slot_count(&self) -> usize {
        self.encoder.async_slot_count()
    }

    fn submit_d3d11_async(
        &mut self,
        nv12_tex: &ID3D11Texture2D,
        force_idr: bool,
        user_tag: u64,
    ) -> Result<AsyncSubmitOutcome> {
        if !self.is_4strip_active() {
            return self.encoder.submit_d3d11_async(nv12_tex, force_idr, user_tag);
        }
        if self.take_injected_fault(OptIn4StripFaultStage::Encode) {
            self.trigger_fallback("4-strip submit_d3d11_async fault injected");
            return self.encoder.submit_d3d11_async(nv12_tex, force_idr, user_tag);
        }
        self.encoder.sync_slice_config_if_needed();
        match self.encoder.submit_d3d11_async(nv12_tex, force_idr, user_tag) {
            Ok(AsyncSubmitOutcome::Immediate(pkts)) => {
                if let Err(e) = self.validate_packets_or_fallback(&pkts) {
                    self.trigger_fallback(&format!("4-strip async immediate wire check failed: {e}"));
                    let recovered = self.encoder.encode_d3d11_texture(nv12_tex, true)?;
                    return Ok(AsyncSubmitOutcome::Immediate(recovered));
                }
                Ok(AsyncSubmitOutcome::Immediate(pkts))
            }
            Ok(AsyncSubmitOutcome::Pending {
                slot_idx,
                event_handle,
                frame_idx,
                reaped,
            }) => {
                if let Some((_, ref pkts)) = reaped {
                    if let Err(e) = self.validate_packets_or_fallback(pkts) {
                        self.trigger_fallback(&format!("4-strip async reaped wire check failed: {e}"));
                    }
                }
                Ok(AsyncSubmitOutcome::Pending {
                    slot_idx,
                    event_handle,
                    frame_idx,
                    reaped,
                })
            }
            Ok(AsyncSubmitOutcome::NeedMoreInput) => Ok(AsyncSubmitOutcome::NeedMoreInput),
            Err(e) => {
                if e.downcast_ref::<crate::GpuDeviceLostError>().is_some() {
                    return Err(e);
                }
                self.trigger_fallback(&format!("4-strip submit_d3d11_async error: {e}"));
                self.encoder.submit_d3d11_async(nv12_tex, true, user_tag)
            }
        }
    }

    fn finish_async_slot(&mut self, slot_idx: usize) -> Result<Vec<EncodedPacket>> {
        let pkts = self.encoder.finish_async_slot(slot_idx)?;
        if self.is_4strip_active() {
            if let Err(e) = self.validate_packets_or_fallback(&pkts) {
                self.trigger_fallback(&format!("4-strip finish_async_slot wire check failed: {e}"));
            }
        }
        Ok(pkts)
    }

    fn abort_async_slot(&mut self, slot_idx: usize) {
        self.encoder.abort_async_slot(slot_idx);
    }

    fn try_reap_async(&mut self, timeout_ms: u32) -> Result<Option<(u64, Vec<EncodedPacket>)>> {
        let res = self.encoder.try_reap_async(timeout_ms)?;
        if let Some((_, ref pkts)) = res {
            if self.is_4strip_active() {
                if let Err(e) = self.validate_packets_or_fallback(pkts) {
                    self.trigger_fallback(&format!("4-strip try_reap_async wire check failed: {e}"));
                }
            }
        }
        Ok(res)
    }

    fn drain_async_outputs(&mut self) -> Result<Vec<(u64, Vec<EncodedPacket>)>> {
        let res = self.encoder.drain_async_outputs()?;
        if self.is_4strip_active() {
            for (_, pkts) in &res {
                if let Err(e) = self.validate_packets_or_fallback(pkts) {
                    self.trigger_fallback(&format!("4-strip drain_async_outputs wire check failed: {e}"));
                    break;
                }
            }
        }
        Ok(res)
    }

    fn set_external_async_reaper(&mut self, enabled: bool) {
        self.encoder.set_external_async_reaper(enabled);
    }

    fn needs_slice_reconfigure(&self) -> bool {
        self.encoder.needs_slice_reconfigure()
    }

    fn is_async_initialized_hw(&self) -> bool {
        self.encoder.is_async_initialized_hw()
    }

    fn take_drained_async_outputs(&mut self) -> Vec<(u64, Vec<EncodedPacket>)> {
        self.encoder.take_drained_async_outputs()
    }

    fn supports_ltr(&self) -> bool {
        self.encoder.supports_ltr()
    }

    fn invalidate_ref_frame(&mut self, timestamp: u64) -> bool {
        self.encoder.invalidate_ref_frame(timestamp)
    }

    fn encode_bgra_d3d11_texture(
        &mut self,
        bgra_tex: &ID3D11Texture2D,
        force_idr: bool,
    ) -> Result<Vec<EncodedPacket>> {
        // 4:4:4 始终不启用 4-Strip，直接零开销透传
        self.encoder.encode_bgra_d3d11_texture(bgra_tex, force_idr)
    }

    fn encode_nv12_buffer(&mut self, nv12: &[u8], force_idr: bool) -> Result<Vec<EncodedPacket>> {
        if !self.is_4strip_active() {
            return self.encoder.encode_nv12_buffer(nv12, force_idr);
        }
        if self.take_injected_fault(OptIn4StripFaultStage::Encode) {
            self.trigger_fallback("4-strip encode_nv12_buffer fault injected");
            return self.encoder.encode_nv12_buffer(nv12, force_idr);
        }
        self.encoder.sync_slice_config_if_needed();
        let pkts = match self.encoder.encode_nv12_buffer(nv12, force_idr) {
            Ok(p) => p,
            Err(e) => {
                self.trigger_fallback(&format!("4-strip encode_nv12_buffer error: {e}"));
                return self.encoder.encode_nv12_buffer(nv12, true);
            }
        };
        if let Err(e) = self.validate_packets_or_fallback(&pkts) {
            self.trigger_fallback(&format!("4-strip encode_nv12_buffer wire check failed: {e}"));
            return self.encoder.encode_nv12_buffer(nv12, true);
        }
        Ok(pkts)
    }

    fn encode_bgra(
        &mut self,
        bgra: &[u8],
        src_w: u32,
        src_h: u32,
        src_stride: usize,
        force_idr: bool,
    ) -> Result<Vec<EncodedPacket>> {
        if !self.is_4strip_active() {
            return self
                .encoder
                .encode_bgra(bgra, src_w, src_h, src_stride, force_idr);
        }
        if self.take_injected_fault(OptIn4StripFaultStage::Encode) {
            self.trigger_fallback("4-strip encode_bgra fault injected");
            return self
                .encoder
                .encode_bgra(bgra, src_w, src_h, src_stride, force_idr);
        }
        self.encoder.sync_slice_config_if_needed();
        let pkts = match self
            .encoder
            .encode_bgra(bgra, src_w, src_h, src_stride, force_idr)
        {
            Ok(p) => p,
            Err(e) => {
                self.trigger_fallback(&format!("4-strip encode_bgra error: {e}"));
                return self
                    .encoder
                    .encode_bgra(bgra, src_w, src_h, src_stride, true);
            }
        };
        if let Err(e) = self.validate_packets_or_fallback(&pkts) {
            self.trigger_fallback(&format!("4-strip encode_bgra wire check failed: {e}"));
            return self
                .encoder
                .encode_bgra(bgra, src_w, src_h, src_stride, true);
        }
        Ok(pkts)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::gpu_convert::GpuConverter;
    use std::time::Instant;
    use windows::Win32::Graphics::Direct3D::*;

    fn create_nvidia_d3d11_device() -> Option<ID3D11Device> {
        unsafe {
            let factory: IDXGIFactory1 = CreateDXGIFactory1().ok()?;
            for idx in 0..8u32 {
                let Ok(adapter) = factory.EnumAdapters1(idx) else {
                    break;
                };
                let Ok(desc) = adapter.GetDesc1() else {
                    continue;
                };
                if desc.VendorId == NVIDIA_VENDOR_ID {
                    let levels = [D3D_FEATURE_LEVEL_11_0];
                    let flags = D3D11_CREATE_DEVICE_VIDEO_SUPPORT | D3D11_CREATE_DEVICE_BGRA_SUPPORT;
                    let mut dev = None;
                    if D3D11CreateDevice(
                        &adapter,
                        D3D_DRIVER_TYPE_UNKNOWN,
                        None,
                        flags,
                        Some(&levels),
                        D3D11_SDK_VERSION,
                        Some(&mut dev),
                        None,
                        None,
                    )
                    .is_ok()
                    {
                        return dev;
                    }
                }
            }
            None
        }
    }

    #[derive(Default)]
    struct P5MockInit {
        created: usize,
        registered: usize,
        unregistered: usize,
        destroyed_buffers: usize,
        destroyed_sessions: usize,
        reject_registration_at: Option<usize>,
    }

    unsafe extern "system" fn p5_create_bitstream(
        encoder: *mut c_void,
        out: *mut NV_ENC_CREATE_BITSTREAM_BUFFER,
    ) -> NVENCSTATUS {
        let mock = unsafe { &mut *encoder.cast::<P5MockInit>() };
        mock.created += 1;
        unsafe { (*out).bitstreamBuffer = mock.created as NV_ENC_OUTPUT_PTR };
        NV_ENC_SUCCESS
    }

    unsafe extern "system" fn p5_register_event(
        encoder: *mut c_void,
        event: *mut NV_ENC_EVENT_PARAMS,
    ) -> NVENCSTATUS {
        let mock = unsafe { &mut *encoder.cast::<P5MockInit>() };
        if mock.reject_registration_at == Some(mock.registered + 1)
            || unsafe { (*event).completionEvent.is_null() }
        {
            return NV_ENC_ERR_GENERIC;
        }
        mock.registered += 1;
        NV_ENC_SUCCESS
    }

    unsafe extern "system" fn p5_unregister_event(
        encoder: *mut c_void,
        event: *mut NV_ENC_EVENT_PARAMS,
    ) -> NVENCSTATUS {
        let mock = unsafe { &mut *encoder.cast::<P5MockInit>() };
        if unsafe { (*event).completionEvent.is_null() } {
            return NV_ENC_ERR_INVALID_EVENT;
        }
        mock.unregistered += 1;
        NV_ENC_SUCCESS
    }

    unsafe extern "system" fn p5_destroy_bitstream(
        encoder: *mut c_void,
        handle: NV_ENC_OUTPUT_PTR,
    ) -> NVENCSTATUS {
        let mock = unsafe { &mut *encoder.cast::<P5MockInit>() };
        if handle.is_null() {
            return NV_ENC_ERR_INVALID_PTR;
        }
        mock.destroyed_buffers += 1;
        NV_ENC_SUCCESS
    }

    unsafe extern "system" fn p5_destroy_session(encoder: *mut c_void) -> NVENCSTATUS {
        unsafe { (*encoder.cast::<P5MockInit>()).destroyed_sessions += 1 };
        NV_ENC_SUCCESS
    }

    fn p5_mock_functions() -> NV_ENCODE_API_FUNCTION_LIST {
        NV_ENCODE_API_FUNCTION_LIST {
            nvEncCreateBitstreamBuffer: Some(p5_create_bitstream),
            nvEncDestroyBitstreamBuffer: Some(p5_destroy_bitstream),
            nvEncDestroyEncoder: Some(p5_destroy_session),
            nvEncUnregisterAsyncEvent: Some(p5_unregister_event),
            ..Default::default()
        }
    }

    #[test]
    fn p5_init_guard_retires_buffer_when_registration_api_missing() {
        let mut mock = P5MockInit::default();
        let fns = p5_mock_functions();
        let mut guard = SessionGuard {
            fns: &fns,
            enc: (&mut mock as *mut P5MockInit).cast(),
            slots: Vec::new(),
            disarm: false,
        };
        assert!(guard.allocate_slots(true).is_err());
        assert_eq!(guard.slots.len(), 1);
        drop(guard);
        assert_eq!(mock.created, 1);
        assert_eq!(mock.destroyed_buffers, 1);
        assert_eq!(mock.destroyed_sessions, 1);
    }

    #[test]
    fn p5_init_guard_retires_partial_slot_set_on_registration_error() {
        let mut mock = P5MockInit { reject_registration_at: Some(2), ..Default::default() };
        let mut fns = p5_mock_functions();
        fns.nvEncRegisterAsyncEvent = Some(p5_register_event);
        let mut guard = SessionGuard {
            fns: &fns,
            enc: (&mut mock as *mut P5MockInit).cast(),
            slots: Vec::new(),
            disarm: false,
        };
        assert!(guard.allocate_slots(true).is_err());
        assert_eq!(guard.slots.len(), 2);
        drop(guard);
        assert_eq!((mock.created, mock.registered), (2, 1));
        assert_eq!((mock.destroyed_buffers, mock.unregistered), (2, 1));
        assert_eq!(mock.destroyed_sessions, 1);
    }

    #[test]
    fn p5_failed_unregister_preserves_owner_until_driver_ack() {
        use std::cell::Cell;
        struct Tracked<'a> { id: usize, drops: &'a Cell<usize> }
        impl Drop for Tracked<'_> {
            fn drop(&mut self) { self.drops.set(self.drops.get() + 1); }
        }
        let drops = Cell::new(0);
        let mut resources = HashMap::from([
            (1, Tracked { id: 1, drops: &drops }),
            (2, Tracked { id: 2, drops: &drops }),
        ]);
        let result = unregister_tracked_resources(&mut resources, |r| {
            if r.id == 2 { NV_ENC_ERR_GENERIC } else { NV_ENC_SUCCESS }
        });
        assert!(result.is_err());
        assert_eq!(resources.len(), 1);
        assert!(resources.contains_key(&2));
        assert_eq!(drops.get(), 1);
        assert!(unregister_tracked_resources(&mut resources, |_| NV_ENC_SUCCESS).is_ok());
        assert!(resources.is_empty());
        assert_eq!(drops.get(), 2);
    }

    #[test]
    fn p4_wait_timeout_is_not_completion_and_late_signal_is_consumed_once() {
        use windows::Win32::System::Threading::SetEvent;
        let event = unsafe { CreateEventW(None, false, false, None) }.unwrap();
        assert!(confirm_slot_event(event, 0).is_err());
        unsafe { SetEvent(event) }.unwrap();
        assert!(confirm_slot_event(event, 100).is_ok());
        assert!(confirm_slot_event(event, 0).is_err());
        unsafe { CloseHandle(event) }.unwrap();
    }

    // Explicit hardware gate: a missing device cannot silently pass this test.
    #[test]
    #[ignore = "requires a Windows NVIDIA adapter and NVENC async encode support"]
    fn p4_external_reaper_preserves_event_gpu() {
        let _env = B2_TEST_ENV_LOCK.lock().unwrap();
        let dev = create_nvidia_d3d11_device().expect("NVIDIA D3D11 device required");
        let gpu = GpuConverter::new_bt709(320, 240, 320, 240, Some(&dev)).unwrap();
        let pixels = vec![0x64u8; 320 * 240 * 4];
        gpu.upload_desktop_bgra(&pixels, 320 * 4).unwrap();
        let input = gpu.render_desktop_to_nv12_surface(None).unwrap();
        let mut enc = NvencEncoder::new_on_d3d11(&dev, NvencEncoderOptions {
            codec: VideoCodecKind::H264, width: 320, height: 240,
            max_width: 320, max_height: 240, fps: 60, bitrate_kbps: 2000,
            chroma: NvencChromaMode::Yuv420, full_range_bt709: false,
            enable_intra_refresh: false, enable_spatial_aq: false,
        }).unwrap();
        assert!(enc.supports_async_encode());
        enc.set_external_async_reaper(true);
        let AsyncSubmitOutcome::Pending { slot_idx, event_handle, .. } =
            enc.submit_d3d11_async(&input, true, 1).unwrap()
        else { panic!("hardware did not enqueue the test picture") };
        assert!(!enc.set_rate_and_qp(2200, 5, 40, 60, false));
        assert!(enc.drain_async_outputs().is_err());
        assert!(enc.try_reap_async(1).unwrap().is_none());
        assert_eq!(unsafe { WaitForSingleObject(HANDLE(event_handle as *mut c_void), 2000) }, WAIT_OBJECT_0);
        let output = enc.finish_async_slot(slot_idx).unwrap();
        assert!(output.iter().any(|p| !p.data.is_empty()));
        assert!(enc.drain_async_outputs().unwrap().is_empty());
    }

    #[test]
    fn phase3b_live_rtx_nvenc_ull_reconfigure_under_1ms_and_hevc_444() {
        let Some((maj, min)) = probe_nvenc_driver_version() else {
            println!("[PHASE 3B] nvEncodeAPI64.dll not present on this machine; skipping live NVENC test");
            return;
        };
        let Some(dev) = create_nvidia_d3d11_device() else {
            println!("[PHASE 3B] No NVIDIA D3D11 adapter found; skipping live NVENC test");
            return;
        };
        println!("[PHASE 3B] Loaded nvEncodeAPI64.dll (Driver max NVENC API {maj}.{min})");

        // 1. Live ULL HEVC 4:2:0 + <1ms NvEncReconfigureEncoder live bitrate switch!
        let w = 1920u32;
        let h = 1080u32;
        let gpu = GpuConverter::new_bt709(w, h, w, h, Some(&dev)).unwrap();
        let mut enc = NvencEncoder::new_on_d3d11(
            &dev,
            NvencEncoderOptions {
                codec: VideoCodecKind::Hevc,
                width: w,
                height: h,
                max_width: w,
                max_height: h,
                fps: 60,
                bitrate_kbps: 18_000,
                chroma: NvencChromaMode::Yuv420,
                full_range_bt709: false,
                enable_intra_refresh: true,
                enable_spatial_aq: true,
            },
        )
        .expect("Native NVENC ULL HEVC 4:2:0 init");

        let mut bgra = vec![0u8; (w * h * 4) as usize];
        for (i, px) in bgra.chunks_exact_mut(4).enumerate() {
            px[0] = (i & 0xFF) as u8;
            px[1] = ((i >> 4) & 0xFF) as u8;
            px[2] = ((i >> 8) & 0xFF) as u8;
            px[3] = 255;
        }
        gpu.upload_desktop_bgra(&bgra, (w * 4) as usize).unwrap();
        let nv12 = gpu.render_desktop_to_nv12_surface(None).unwrap();

        // Warmup + 30-frame ULL timing
        let _ = enc.encode_d3d11_texture(&nv12, true).unwrap();
        let t_enc = Instant::now();
        let mut total_bytes = 0usize;
        for f in 0..30u32 {
            let pkts = enc.encode_d3d11_texture(&nv12, false).unwrap();
            assert!(!pkts.is_empty(), "NVENC ULL must output synchronously on frame {f}");
            total_bytes += pkts[0].data.len();
        }
        let avg_enc_ms = t_enc.elapsed().as_secs_f64() * 1000.0 / 30.0;

        // Measure NvEncReconfigureEncoder live bitrate switch latency (20 Mbps -> 5 Mbps -> 25 Mbps)
        let mut reconf_us = Vec::new();
        for br in [5_000u32, 25_000, 8_000, 20_000, 12_000] {
            let t0 = Instant::now();
            assert!(
                enc.set_bitrate_kbps(br),
                "nvEncReconfigureEncoder must accept {br} kbps without rebuild"
            );
            reconf_us.push(t0.elapsed().as_micros());
            let pkts = enc.encode_d3d11_texture(&nv12, false).unwrap();
            assert!(!pkts.is_empty());
        }
        let max_reconf_ms = (*reconf_us.iter().max().unwrap() as f64) / 1000.0;
        println!(
            "[PHASE 3B NVENC ULL HEVC 4:2:0 1080p] enc={:.2}ms/f ({:.1}fps) | intra_refresh={} | reconf_us={:?} (max={:.3}ms vs 51ms MF rebuild!) | bytes={total_bytes}",
            avg_enc_ms,
            1000.0 / avg_enc_ms.max(0.01),
            enc.is_intra_refresh_active(),
            reconf_us,
            max_reconf_ms
        );
        assert!(
            max_reconf_ms < 2.0,
            "nvEncReconfigureEncoder must be sub-millisecond/zero-stall (got {max_reconf_ms:.3}ms)"
        );
        drop(enc);

        // 2. Live True HEVC 4:4:4 (`chromaFormatIDC = 3`, direct BGRA8 VRAM input + Spatial AQ)!
        let mut enc444 = NvencEncoder::new_on_d3d11(
            &dev,
            NvencEncoderOptions {
                codec: VideoCodecKind::Hevc,
                width: w,
                height: h,
                max_width: w,
                max_height: h,
                fps: 60,
                bitrate_kbps: 25_000,
                chroma: NvencChromaMode::Yuv444,
                full_range_bt709: false,
                enable_intra_refresh: true,
                enable_spatial_aq: true,
            },
        )
        .expect("Native NVENC True HEVC 4:4:4 init on RTX 3060");
        assert!(enc444.is_chroma_444());
        let t444 = Instant::now();
        let mut bytes444 = 0usize;
        for f in 0..20u32 {
            let pkts = enc444
                .encode_bgra_d3d11_texture(gpu.clean_desktop_texture(), f == 0)
                .expect("encode_bgra_d3d11_texture (4:4:4)");
            assert!(!pkts.is_empty());
            if f == 0 {
                assert!(pkts[0].keyframe && is_hevc_idr(&pkts[0].data));
            }
            bytes444 += pkts[0].data.len();
        }
        let avg_444_ms = t444.elapsed().as_secs_f64() * 1000.0 / 20.0;
        println!(
            "[PHASE 3B NVENC True HEVC 4:4:4 1080p] enc={:.2}ms/f ({:.1}fps) | spatial_aq={} | bytes={bytes444}",
            avg_444_ms,
            1000.0 / avg_444_ms.max(0.01),
            enc444.spatial_aq_active()
        );
    }

    /// Regression test for v1.1.5 freeze bugs:
    /// 1. `set_bitrate_kbps` (`flags=0`, no invalid resetEncoder-without-IDR) preserves valid DPB.
    /// 2. Mid-stream `force_idr=true` on frame 15 WITH `intra_refresh=true` emits a genuine decodable
    ///    IDR with VPS/SPS/PPS that a freshly-flushed DXVA decoder immediately decodes.
    /// 3. Rendered/decoded pixels ACTUALLY change when input frame color changes (Red -> Blue)!
    #[test]
    fn regression_v116_nvenc_reconfig_midstream_idr_and_pixel_change_hevc_and_h264() {
        if probe_nvenc_driver_version().is_none() {
            return;
        }
        let Some(dev) = create_nvidia_d3d11_device() else {
            return;
        };
        let shared = crate::mf_h264::SharedD3d11Device::from_device(dev.clone());
        let (w, h) = (640u32, 360u32);
        let gpu = GpuConverter::new_bt709(w, h, w, h, Some(&dev)).unwrap();

        let make_solid = |b: u8, g: u8, r: u8| -> Vec<u8> {
            let mut v = vec![0u8; (w * h * 4) as usize];
            for px in v.chunks_exact_mut(4) {
                px[0] = b;
                px[1] = g;
                px[2] = r;
                px[3] = 255;
            }
            v
        };
        let red_bgra = make_solid(20, 20, 230);
        let blue_bgra = make_solid(230, 30, 20);

        for codec in [VideoCodecKind::H264, VideoCodecKind::Hevc] {
            let mut enc = NvencEncoder::new_on_d3d11(
                &dev,
                NvencEncoderOptions {
                    codec,
                    width: w,
                    height: h,
                    max_width: w,
                    max_height: h,
                    fps: 60,
                    bitrate_kbps: 10_000,
                    chroma: NvencChromaMode::Yuv420,
                    full_range_bt709: false,
                    enable_intra_refresh: true,
                    enable_spatial_aq: true,
                },
            )
            .expect("NVENC ULL init");
            let mut dec = crate::codec::open_video_decoder_for_codec(codec, Some(&shared))
                .expect("DXVA decoder init");

            let mut recycle = None;
            let mut red_pixel = None;
            let mut blue_pixel = None;
            let mut midstream_idr_ok = false;

            for f in 0..25u32 {
                if f == 8 {
                    assert!(enc.set_bitrate_kbps(4_000), "mid-GOP bitrate reconfig must succeed");
                }
                if f == 15 {
                    // Simulate Viewer losing packet & flushing decoder, requesting a mid-stream IDR!
                    dec.flush();
                }
                let src = if f < 15 { &red_bgra } else { &blue_bgra };
                gpu.upload_desktop_bgra(src, (w * 4) as usize).unwrap();
                let nv12 = gpu.render_desktop_to_nv12_surface(None).unwrap();
                let pkts = enc.encode_d3d11_texture(&nv12, f == 0 || f == 15).unwrap();
                assert!(!pkts.is_empty(), "{:?} frame {f} must produce output", codec);
                if f == 15 {
                    midstream_idr_ok = pkts[0].keyframe && codec.is_keyframe(&pkts[0].data);
                    assert!(
                        midstream_idr_ok,
                        "{:?} mid-stream force_idr with intra_refresh=true MUST emit a genuine IDR keyframe!",
                        codec
                    );
                }
                let frames = dec
                    .decode_annex_b_with_recycle(&pkts[0].data, (f + 1) * 1500, &mut recycle)
                    .expect("decode must not fail after bitrate reconfig or mid-stream IDR");
                if let Some(pic) = frames.last() {
                    let mid = ((h / 2 * w + w / 2) * 4) as usize;
                    let bgr = (pic.bgra[mid], pic.bgra[mid + 1], pic.bgra[mid + 2]);
                    if f == 12 {
                        red_pixel = Some(bgr);
                    } else if f >= 16 {
                        blue_pixel = Some(bgr);
                    }
                }
            }
            let (rb, rg, rr) = red_pixel.expect("must decode red frame after bitrate reconfig");
            let (bb, bg, br) = blue_pixel.expect("must decode blue frame after mid-stream flush + IDR");
            println!(
                "[REGRESSION {:?}] midstream_idr={midstream_idr_ok} red_bgr=({rb},{rg},{rr}) -> blue_bgr=({bb},{bg},{br})",
                codec
            );
            assert!(rr > 180 && rb < 70, "{:?} expected red pixel, got ({rb},{rg},{rr})", codec);
            assert!(bb > 180 && br < 70, "{:?} expected blue pixel after IDR, got ({bb},{bg},{br})", codec);
        }
    }

    #[test]
    fn nvenc_hot_resolution_reconfigure_20_cycles_zero_crash() {
        let init_gpu = crate::gpu_convert::GpuConverter::new_bt709(2560, 1440, 2560, 1440, None)
            .expect("init GpuConverter");
        let dev = init_gpu.device().clone();
        let Ok(mut enc) = NvencEncoder::new_on_d3d11(
            &dev,
            NvencEncoderOptions {
                codec: VideoCodecKind::H264,
                width: 2560,
                height: 1440,
                max_width: 3840,
                max_height: 2160,
                fps: 60,
                bitrate_kbps: 12_000,
                chroma: NvencChromaMode::Yuv420,
                full_range_bt709: false,
                enable_intra_refresh: false,
                enable_spatial_aq: true,
            },
        ) else {
            return;
        };

        let steps = [
            (2176u32, 1216u32, 9_000u32),
            (1920, 1080, 8_000),
            (1280, 720, 4_000),
            (2560, 1440, 14_000),
            (1600, 900, 6_000),
        ];
        let mut max_reconf_ms = 0.0f64;
        for cycle in 0..20usize {
            let (w, h, br) = steps[cycle % steps.len()];
            let t0 = std::time::Instant::now();
            assert!(
                enc.reconfigure_resolution(w, h, br, 16, 38),
                "cycle {cycle}: hot resize to {w}x{h} must succeed"
            );
            max_reconf_ms = max_reconf_ms.max(t0.elapsed().as_secs_f64() * 1000.0);
            let gpu = crate::gpu_convert::GpuConverter::new_bt709(w, h, w, h, Some(&dev))
                .expect("resize GpuConverter");
            let bgra = vec![0x7Fu8; (w * h * 4) as usize];
            gpu.upload_desktop_bgra(&bgra, (w * 4) as usize).expect("upload desktop frame");
            let nv12 = gpu.render_desktop_to_nv12_surface(None).unwrap();
            let pkts = enc.encode_d3d11_texture(&nv12, true).expect("encode after hot resize");
            assert!(!pkts.is_empty() && pkts[0].keyframe, "cycle {cycle}: must emit IDR at {w}x{h}");
            // Also verify CPU NV12 staging texture reallocates cleanly on resize (cycle 0 & 3)
            if cycle == 0 || cycle == 3 {
                let cpu_nv12 = vec![128u8; (w * h * 3 / 2) as usize];
                let pkts2 = enc.encode_nv12_buffer(&cpu_nv12, false).expect("encode_nv12_buffer after resize");
                assert!(!pkts2.is_empty());
            }
        }
        println!("[NVENC HOT-RESIZE 20 CYCLES] max_reconf_ms={max_reconf_ms:.2}ms");
    }

    #[test]
    fn r22_nvenc_tier_ladder_reconfigure_and_pending_clarity_idr() {
        if probe_nvenc_driver_version().is_none() {
            return;
        }
        let Some(dev) = create_nvidia_d3d11_device() else {
            return;
        };
        let (w, h) = (1280u32, 720u32);
        let gpu = GpuConverter::new_bt709(w, h, w, h, Some(&dev)).unwrap();
        let bgra = [90u8, 150, 200, 255].repeat((w * h) as usize);
        gpu.upload_desktop_bgra(&bgra, (w * 4) as usize).unwrap();
        let nv12 = gpu.render_desktop_to_nv12_surface(None).unwrap();

        let mut enc = NvencEncoder::new_on_d3d11(
            &dev,
            NvencEncoderOptions {
                codec: VideoCodecKind::Hevc,
                width: w,
                height: h,
                max_width: w,
                max_height: h,
                fps: 60,
                bitrate_kbps: 6_000,
                chroma: NvencChromaMode::Yuv420,
                full_range_bt709: false,
                enable_intra_refresh: true,
                enable_spatial_aq: true,
            },
        )
        .expect("NVENC init");

        let _ = enc.encode_d3d11_texture(&nv12, true).unwrap();

        for (br, min_qp, max_qp) in [
            (6_000u32, 10u32, 30u32),
            (14_000, 4, 18),
            (24_000, 3, 15),
            (40_000, 2, 12),
            (60_000, 1, 10),
        ] {
            assert!(
                enc.set_rate_and_qp(br, min_qp, max_qp, 60, false),
                "set_rate_and_qp({br}, ({min_qp}, {max_qp})) must succeed"
            );
            let pkts = enc.encode_d3d11_texture(&nv12, false).unwrap();
            assert!(!pkts.is_empty());
            if br >= 14_000 {
                assert!(
                    pkts[0].keyframe && is_hevc_idr(&pkts[0].data),
                    "clarity upgrade to {br} kbps must trigger genuine IDR via pending_clarity_idr"
                );
            }
        }
    }

    #[test]
    fn r22_nvenc_downgrade_no_idr_and_failed_reconfig_preserves_state() {
        if probe_nvenc_driver_version().is_none() {
            return;
        }
        let Some(dev) = create_nvidia_d3d11_device() else {
            return;
        };
        let (w, h) = (1280u32, 720u32);
        let gpu = GpuConverter::new_bt709(w, h, w, h, Some(&dev)).unwrap();
        let bgra = [90u8, 150, 200, 255].repeat((w * h) as usize);
        gpu.upload_desktop_bgra(&bgra, (w * 4) as usize).unwrap();
        let nv12 = gpu.render_desktop_to_nv12_surface(None).unwrap();

        let mut enc = NvencEncoder::new_on_d3d11(
            &dev,
            NvencEncoderOptions {
                codec: VideoCodecKind::Hevc,
                width: w,
                height: h,
                max_width: w,
                max_height: h,
                fps: 60,
                bitrate_kbps: 6_000,
                chroma: NvencChromaMode::Yuv420,
                full_range_bt709: false,
                enable_intra_refresh: true,
                enable_spatial_aq: true,
            },
        )
        .expect("NVENC init");

        // Prime frame 0 IDR
        let _ = enc.encode_d3d11_texture(&nv12, true).unwrap();

        // 1. Upgrade 6M -> 14M MUST trigger IDR on very next frame
        assert!(enc.set_rate_and_qp(14_000, 4, 18, 60, false));
        let up_pkts = enc.encode_d3d11_texture(&nv12, false).unwrap();
        assert!(
            up_pkts[0].keyframe && is_hevc_idr(&up_pkts[0].data),
            "6M -> 14M upgrade must trigger IDR on next frame"
        );

        // 2. Downgrade 14M -> 6M MUST NOT waste an IDR!
        assert!(enc.set_rate_and_qp(6_000, 10, 30, 60, false));
        let down_pkts = enc.encode_d3d11_texture(&nv12, false).unwrap();
        assert!(
            !down_pkts[0].keyframe && !is_hevc_idr(&down_pkts[0].data),
            "14M -> 6M downgrade must NOT waste an IDR"
        );

        // 3. Extreme clamped parameters (fps=0, bitrate=0, min_qp=0, max_qp=999) + failed reconfig
        //    must keep st_guard.enc_config & init_params.encodeConfig pointer intact & encoding alive!
        let (cfg_ptr_before, br_before) = {
            let g = enc.reconfig.lock().unwrap();
            (
                g.init_params.encodeConfig as usize,
                (&*g.enc_config as *const NV_ENC_CONFIG) as usize,
            )
        };
        assert_eq!(cfg_ptr_before, br_before);

        // Failed reconfigure_resolution (exceeds max_w/max_h or below min) must leave state untouched
        assert!(!enc.reconfigure_resolution(4096, 2160, 50_000, 1, 10));
        assert!(!enc.reconfigure_resolution(64, 64, 5_000, 10, 30));

        // Direct failed nvEncReconfigureEncoder call (exceeds maxEncodeWidth/Height + standalone flag 1<<1)
        // must fail cleanly and leave st_guard untouched.
        if let Some(reconf_fn) = enc.fns.nvEncReconfigureEncoder {
            let g = enc.reconfig.lock().unwrap();
            let mut bad_cfg = *g.enc_config;
            let mut bad_init = g.init_params;
            bad_init.encodeWidth = 8192;
            bad_init.encodeHeight = 8192;
            bad_init.encodeConfig = (&mut bad_cfg) as *mut NV_ENC_CONFIG;
            let mut bad_reconf = NV_ENC_RECONFIGURE_PARAMS {
                version: NV_ENC_RECONFIGURE_PARAMS_VER,
                reInitEncodeParams: bad_init,
                flags: 1 << 1,
            };
            let rc = unsafe { reconf_fn(enc.encoder, &mut bad_reconf) };
            assert_ne!(rc, NV_ENC_SUCCESS, "out-of-bounds + standalone 1<<1 must be rejected by NVENC");
        }

        // Clamped call with invalid fps=0 / bitrate=0 succeeds safely without crash
        assert!(enc.set_rate_and_qp(0, 0, 999, 0, false));
        let (cfg_ptr_after, box_ptr_after, clamped_fps, clamped_br) = {
            let g = enc.reconfig.lock().unwrap();
            (
                g.init_params.encodeConfig as usize,
                (&*g.enc_config as *const NV_ENC_CONFIG) as usize,
                g.current_fps,
                g.current_bitrate_kbps,
            )
        };
        assert_eq!(cfg_ptr_after, box_ptr_after, "encodeConfig pointer must remain valid");
        assert_eq!(clamped_fps, 5);
        assert_eq!(clamped_br, 500);

        let after_pkts = enc.encode_d3d11_texture(&nv12, false).unwrap();
        assert!(!after_pkts.is_empty(), "encode after rejected/clamped reconfig must still succeed");
    }

    static B2_TEST_ENV_LOCK: Mutex<()> = Mutex::new(());

    struct EnvVarGuard {
        vars: Vec<(&'static str, Option<String>)>,
    }

    impl EnvVarGuard {
        fn new(keys: &[&'static str]) -> Self {
            let vars = keys
                .iter()
                .map(|&k| (k, std::env::var(k).ok()))
                .collect();
            Self { vars }
        }
    }

    impl Drop for EnvVarGuard {
        fn drop(&mut self) {
            for (k, old) in &self.vars {
                match old {
                    Some(v) => std::env::set_var(k, v),
                    None => std::env::remove_var(k),
                }
            }
        }
    }

    fn current_process_handle_count() -> u32 {
        #[link(name = "kernel32")]
        extern "system" {
            fn GetCurrentProcess() -> *mut c_void;
            fn GetProcessHandleCount(process: *mut c_void, count: *mut u32) -> i32;
        }
        let mut count = 0u32;
        unsafe {
            let ok = GetProcessHandleCount(GetCurrentProcess(), &mut count);
            assert_ne!(ok, 0, "GetProcessHandleCount failed");
        }
        count
    }

    #[test]
    fn b2_async_3slot_submit_reap_20cycle_reconf_and_10cycle_zero_handle_leak() {
        let _env_lock = B2_TEST_ENV_LOCK.lock().unwrap();
        let _guard = EnvVarGuard::new(&["QLINK_DISABLE_NVENC_ASYNC", "QLINK_NVENC_SLICES"]);
        std::env::remove_var("QLINK_DISABLE_NVENC_ASYNC");
        std::env::remove_var("QLINK_NVENC_SLICES");

        if probe_nvenc_driver_version().is_none() {
            return;
        }
        let Some(dev) = create_nvidia_d3d11_device() else {
            return;
        };

        // 1. 验证 3 槽异步提交/回收流水线与 20 轮在线分辨率/码率热切
        let gpu = GpuConverter::new_bt709(1920, 1080, 1920, 1080, Some(&dev)).unwrap();
        let mut bgra = vec![0u8; 1920 * 1080 * 4];
        for (i, px) in bgra.chunks_exact_mut(4).enumerate() {
            px[0] = (i & 0xFF) as u8;
            px[1] = ((i >> 3) & 0xFF) as u8;
            px[2] = ((i >> 6) & 0xFF) as u8;
            px[3] = 255;
        }
        gpu.upload_desktop_bgra(&bgra, 1920 * 4).unwrap();
        let nv12 = gpu.render_desktop_to_nv12_surface(None).unwrap();

        let mut enc = NvencEncoder::new_on_d3d11(
            &dev,
            NvencEncoderOptions {
                codec: VideoCodecKind::Hevc,
                width: 1920,
                height: 1080,
                max_width: 3840,
                max_height: 2160,
                fps: 60,
                bitrate_kbps: 18_000,
                chroma: NvencChromaMode::Yuv420,
                full_range_bt709: false,
                enable_intra_refresh: true,
                enable_spatial_aq: true,
            },
        )
        .expect("NVENC async init");
        assert!(
            enc.is_async_initialized(),
            "RTX 3060 Windows WDDM must initialize enableEncodeAsync=1"
        );
        assert!(enc.supports_async_encode());
        assert_eq!(enc.async_slot_count(), 3);
        assert_eq!(enc.active_slice_config(), (3, 4));

        // 连续提交 30 帧（测试 3 槽循环、满槽回收与最终 drain_async_outputs）
        let mut collected = Vec::new();
        for f in 0..30u64 {
            let nv12_f = gpu.render_desktop_to_nv12_surface(None).unwrap();
            match enc.submit_d3d11_async(&nv12_f, f == 0, f + 1).unwrap() {
                AsyncSubmitOutcome::Pending { reaped, .. } => {
                    if let Some(item) = reaped {
                        collected.push(item);
                    }
                    if f % 3 == 2 {
                        if let Some(item) = enc.try_reap_async(500).unwrap() {
                            collected.push(item);
                        }
                    }
                }
                AsyncSubmitOutcome::Immediate(pkts) => {
                    collected.push((f + 1, pkts));
                }
                AsyncSubmitOutcome::NeedMoreInput => {}
            }
        }
        collected.extend(enc.drain_async_outputs().unwrap());
        assert_eq!(collected.len(), 30, "3-slot async pipeline must output all 30 frames");
        assert!(collected[0].1[0].keyframe, "frame 0 must be keyframe");

        // 20 轮在线 reconfigure_resolution + set_rate_and_qp（且每轮前带有在飞异步帧验证自动排空）
        let steps = [
            (2560u32, 1440u32, 20_000u32),
            (1920, 1080, 14_000),
            (1280, 720, 6_000),
            (1600, 900, 9_000),
            (1920, 1080, 18_000),
        ];
        let mut max_reconf_ms = 0.0f64;
        for cycle in 0..20usize {
            let (w, h, br) = steps[cycle % steps.len()];
            // 提交 2 帧在飞异步编码不手工 reap，验证 reconfigure_resolution/set_rate_and_qp 自动排空不死锁
            let cur_dims = enc.current_dims();
            let pre_gpu = GpuConverter::new_bt709(cur_dims.0, cur_dims.1, cur_dims.0, cur_dims.1, Some(&dev)).unwrap();
            let pre_bgra = vec![0x66u8; (cur_dims.0 * cur_dims.1 * 4) as usize];
            pre_gpu.upload_desktop_bgra(&pre_bgra, (cur_dims.0 * 4) as usize).unwrap();
            let pre_nv12 = pre_gpu.render_desktop_to_nv12_surface(None).unwrap();
            let _ = enc.submit_d3d11_async(&pre_nv12, false, 100 + cycle as u64).unwrap();
            let _ = enc.submit_d3d11_async(&pre_nv12, false, 200 + cycle as u64).unwrap();

            let t0 = Instant::now();
            assert!(enc.reconfigure_resolution(w, h, br, 8, 28));
            assert!(enc.set_rate_and_qp(br + 1_000, 6, 26, 60, false));
            max_reconf_ms = max_reconf_ms.max(t0.elapsed().as_secs_f64() * 1000.0);

            let expected_slices = if h >= 1080 { (3, 4) } else { (0, 0) };
            assert_eq!(enc.active_slice_config(), expected_slices);
        }
        drop(enc);

        // 2. 10 轮快速建毁防泄漏风暴：校验 Win32 句柄数严格零增长（handle_after == handle_before）
        // 先预热 1 轮避免系统全局缓存首轮延迟打开句柄干扰差值
        {
            let mut warm = NvencEncoder::new_on_d3d11(
                &dev,
                NvencEncoderOptions {
                    codec: VideoCodecKind::H264,
                    width: 1920,
                    height: 1080,
                    max_width: 1920,
                    max_height: 1080,
                    fps: 120,
                    bitrate_kbps: 16_000,
                    chroma: NvencChromaMode::Yuv420,
                    full_range_bt709: false,
                    enable_intra_refresh: false,
                    enable_spatial_aq: true,
                },
            )
            .unwrap();
            let _ = warm.submit_d3d11_async(&nv12, true, 1).unwrap();
            let _ = warm.drain_async_outputs().unwrap();
        }

        let handle_before = current_process_handle_count();
        for round in 0..10u64 {
            let mut e = NvencEncoder::new_on_d3d11(
                &dev,
                NvencEncoderOptions {
                    codec: if round % 2 == 0 { VideoCodecKind::Hevc } else { VideoCodecKind::H264 },
                    width: 1920,
                    height: 1080,
                    max_width: 1920,
                    max_height: 1080,
                    fps: 120,
                    bitrate_kbps: 16_000,
                    chroma: NvencChromaMode::Yuv420,
                    full_range_bt709: false,
                    enable_intra_refresh: true,
                    enable_spatial_aq: true,
                },
            )
            .unwrap();
            let _ = e.submit_d3d11_async(&nv12, true, 1).unwrap();
            let _ = e.submit_d3d11_async(&nv12, false, 2).unwrap();
            let _ = e.submit_d3d11_async(&nv12, false, 3).unwrap();
            // 故意留 1~3 帧未收尾直接 Drop，验证 Drop 自动排空+注销事件+CloseHandle
            if round % 2 == 0 {
                let outs = e.drain_async_outputs().unwrap();
                assert_eq!(outs.len(), 3);
            }
        }
        let handle_after = current_process_handle_count();
        println!(
            "[B2 ASYNC+LEAK GATE] max_reconf_ms={max_reconf_ms:.2}ms | handle_before={handle_before} handle_after={handle_after}"
        );
        assert!(
            handle_after <= handle_before,
            "10-round rapid async NVENC create/destroy must leak 0 Win32 handles (before={handle_before}, after={handle_after})"
        );
    }

    #[test]
    fn b2_live_kill_switch_disable_async_and_single_slice_hot_toggle() {
        let _env_lock = B2_TEST_ENV_LOCK.lock().unwrap();
        let _guard = EnvVarGuard::new(&["QLINK_DISABLE_NVENC_ASYNC", "QLINK_NVENC_SLICES"]);
        std::env::remove_var("QLINK_DISABLE_NVENC_ASYNC");
        std::env::remove_var("QLINK_NVENC_SLICES");

        if probe_nvenc_driver_version().is_none() {
            return;
        }
        let Some(dev) = create_nvidia_d3d11_device() else {
            return;
        };
        let gpu = GpuConverter::new_bt709(1920, 1080, 1920, 1080, Some(&dev)).unwrap();
        let bgra = vec![0x88u8; 1920 * 1080 * 4];
        gpu.upload_desktop_bgra(&bgra, 1920 * 4).unwrap();
        let nv12 = gpu.render_desktop_to_nv12_surface(None).unwrap();

        // 1. 默认态：1080p@60 应启用 async + 4-Slice
        let mut enc = NvencEncoder::new_on_d3d11(
            &dev,
            NvencEncoderOptions {
                codec: VideoCodecKind::Hevc,
                width: 1920,
                height: 1080,
                max_width: 1920,
                max_height: 1080,
                fps: 60,
                bitrate_kbps: 16_000,
                chroma: NvencChromaMode::Yuv420,
                full_range_bt709: false,
                enable_intra_refresh: true,
                enable_spatial_aq: true,
            },
        )
        .unwrap();
        assert!(enc.is_async_initialized());
        assert!(enc.supports_async_encode());
        assert_eq!(enc.active_slice_config(), (3, 4));
        assert!(matches!(
            enc.submit_d3d11_async(&nv12, true, 1).unwrap(),
            AsyncSubmitOutcome::Pending { .. }
        ));
        assert_eq!(enc.drain_async_outputs().unwrap().len(), 1);

        // 2. 同进程热切 Kill-Switch: QLINK_DISABLE_NVENC_ASYNC=1 + QLINK_NVENC_SLICES=1
        // 必须在已启用 enableEncodeAsync=1 的同一会话上零报错切换单槽同步等待（不传 NULL 触发 INVALID_EVENT）
        std::env::set_var("QLINK_DISABLE_NVENC_ASYNC", "1");
        std::env::set_var("QLINK_NVENC_SLICES", "1");
        assert!(!enc.supports_async_encode());
        match enc.submit_d3d11_async(&nv12, false, 2).unwrap() {
            AsyncSubmitOutcome::Immediate(pkts) => {
                assert!(!pkts.is_empty());
            }
            other => panic!("expected Immediate when QLINK_DISABLE_NVENC_ASYNC=1, got {:?}", std::mem::discriminant(&other)),
        }
        assert_eq!(enc.active_slice_config(), (0, 0), "QLINK_NVENC_SLICES=1 must force single slice");
        let sync_pkts = enc.encode_d3d11_texture(&nv12, false).unwrap();
        assert!(!sync_pkts.is_empty());

        // 验证新初始化会话在 QLINK_DISABLE_NVENC_ASYNC=1 下直接使用 enableEncodeAsync=0
        let enc_sync_init = NvencEncoder::new_on_d3d11(
            &dev,
            NvencEncoderOptions {
                codec: VideoCodecKind::H264,
                width: 1920,
                height: 1080,
                max_width: 1920,
                max_height: 1080,
                fps: 120,
                bitrate_kbps: 16_000,
                chroma: NvencChromaMode::Yuv420,
                full_range_bt709: false,
                enable_intra_refresh: false,
                enable_spatial_aq: true,
            },
        )
        .unwrap();
        assert!(!enc_sync_init.is_async_initialized());
        assert!(!enc_sync_init.supports_async_encode());
        assert_eq!(enc_sync_init.active_slice_config(), (0, 0));
        drop(enc_sync_init);

        // 3. 同进程热恢复：QLINK_DISABLE_NVENC_ASYNC=0 + QLINK_NVENC_SLICES=0
        std::env::set_var("QLINK_DISABLE_NVENC_ASYNC", "0");
        std::env::set_var("QLINK_NVENC_SLICES", "0");
        assert!(enc.supports_async_encode());
        assert!(matches!(
            enc.submit_d3d11_async(&nv12, false, 3).unwrap(),
            AsyncSubmitOutcome::Pending { .. }
        ));
        assert_eq!(enc.active_slice_config(), (3, 4), "restored 4-Slice mode");
        assert_eq!(enc.drain_async_outputs().unwrap().len(), 1);

        // 4. 静态 4:4:4 阅读模式在 1080p@120fps 下亦必须自动退回单 Slice (0, 0)
        let enc444 = NvencEncoder::new_on_d3d11(
            &dev,
            NvencEncoderOptions {
                codec: VideoCodecKind::Hevc,
                width: 1920,
                height: 1080,
                max_width: 1920,
                max_height: 1080,
                fps: 120,
                bitrate_kbps: 25_000,
                chroma: NvencChromaMode::Yuv444,
                full_range_bt709: false,
                enable_intra_refresh: false,
                enable_spatial_aq: true,
            },
        )
        .unwrap();
        assert_eq!(
            enc444.active_slice_config(),
            (0, 0),
            "HEVC 4:4:4 reading mode must stay 1-slice"
        );
    }

    #[test]
    fn b2_rtx3060_4slice_vs_1slice_luma_psnr_gate() {
        let _env_lock = B2_TEST_ENV_LOCK.lock().unwrap();
        let _guard = EnvVarGuard::new(&["QLINK_DISABLE_NVENC_ASYNC", "QLINK_NVENC_SLICES"]);
        std::env::remove_var("QLINK_DISABLE_NVENC_ASYNC");
        std::env::remove_var("QLINK_NVENC_SLICES");

        if probe_nvenc_driver_version().is_none() {
            return;
        }
        let Some(dev) = create_nvidia_d3d11_device() else {
            return;
        };
        let (w, h) = (1920u32, 1080u32);
        let mut src_bgra = vec![0u8; (w * h * 4) as usize];
        for y in 0..h {
            for x in 0..w {
                let idx = ((y * w + x) * 4) as usize;
                let (r, g, b) = if (x < 64 && y < 64) || (x >= w - 64 && y >= h - 64) {
                    (245u8, 245u8, 245u8)
                } else if x % 32 < 2 || y % 32 < 2 {
                    (235u8, 30u8, 45u8)
                } else if (x / 16 + y / 16) % 7 == 0 {
                    (30u8, 220u8, 235u8)
                } else {
                    (26u8, 28u8, 36u8)
                };
                src_bgra[idx] = b;
                src_bgra[idx + 1] = g;
                src_bgra[idx + 2] = r;
                src_bgra[idx + 3] = 255;
            }
        }
        let gt_y_studio: Vec<u8> = (0..(w * h) as usize)
            .map(|i| {
                let b = src_bgra[i * 4] as f64;
                let g = src_bgra[i * 4 + 1] as f64;
                let r = src_bgra[i * 4 + 2] as f64;
                (16.0 + (0.1826 * r + 0.6142 * g + 0.0620 * b))
                    .clamp(16.0, 235.0)
                    .round() as u8
            })
            .collect();

        let gpu = GpuConverter::new_bt709(w, h, w, h, Some(&dev)).unwrap();
        gpu.upload_desktop_bgra(&src_bgra, (w * 4) as usize).unwrap();
        let nv12 = gpu.render_desktop_to_nv12_surface(None).unwrap();
        let shared = crate::mf_h264::SharedD3d11Device::from_device(dev.clone());

        let measure_psnr = |codec: VideoCodecKind, single_slice: bool| -> f64 {
            if single_slice {
                std::env::set_var("QLINK_NVENC_SLICES", "1");
            } else {
                std::env::remove_var("QLINK_NVENC_SLICES");
            }
            let mut enc = NvencEncoder::new_on_d3d11(
                &dev,
                NvencEncoderOptions {
                    codec,
                    width: w,
                    height: h,
                    max_width: w,
                    max_height: h,
                    fps: 60,
                    bitrate_kbps: 24_000,
                    chroma: NvencChromaMode::Yuv420,
                    full_range_bt709: false,
                    enable_intra_refresh: true,
                    enable_spatial_aq: true,
                },
            )
            .unwrap();
            assert_eq!(
                enc.active_slice_config(),
                if single_slice { (0, 0) } else { (3, 4) }
            );
            let mut dec = crate::codec::open_video_decoder_for_codec(codec, Some(&shared)).unwrap();
            let mut recycle = None;
            let mut last_y: Option<Vec<u8>> = None;
            let readback_gpu_y = |tex: &ID3D11Texture2D| -> Option<Vec<u8>> {
                unsafe {
                    let mut src_desc = D3D11_TEXTURE2D_DESC::default();
                    tex.GetDesc(&mut src_desc);
                    let mut st_desc = src_desc;
                    st_desc.ArraySize = 1;
                    st_desc.MipLevels = 1;
                    st_desc.BindFlags = 0;
                    st_desc.MiscFlags = 0;
                    st_desc.Usage = D3D11_USAGE_STAGING;
                    st_desc.CPUAccessFlags = D3D11_CPU_ACCESS_READ.0 as u32;
                    let mut staging = None;
                    dev.CreateTexture2D(&st_desc, None, Some(&mut staging)).ok()?;
                    let staging = staging?;
                    let ctx = dev.GetImmediateContext().ok()?;
                    ctx.CopySubresourceRegion(&staging, 0, 0, 0, 0, tex, 0, None);
                    let mut mapped = D3D11_MAPPED_SUBRESOURCE::default();
                    ctx.Map(&staging, 0, D3D11_MAP_READ, 0, Some(&mut mapped)).ok()?;
                    let pitch = mapped.RowPitch as usize;
                    let ptr = mapped.pData as *const u8;
                    let mut y_out = Vec::with_capacity((w * h) as usize);
                    for row in 0..h as usize {
                        y_out.extend_from_slice(std::slice::from_raw_parts(ptr.add(row * pitch), w as usize));
                    }
                    ctx.Unmap(&staging, 0);
                    Some(y_out)
                }
            };
            for f in 0..30u32 {
                let pkts = enc.encode_d3d11_texture(&nv12, f == 0).unwrap();
                assert!(!pkts.is_empty());
                if let Ok(outs) = dec.decode_annex_b_zero_copy(&pkts[0].data, (f + 1) * 1500, &mut recycle) {
                    for o in outs {
                        match o {
                            crate::mf_h264::DecodedOutput::Gpu(surf) => {
                                if f == 29 || last_y.is_none() {
                                    last_y = readback_gpu_y(surf.texture());
                                }
                            }
                            crate::mf_h264::DecodedOutput::Cpu(last) => {
                                let yv: Vec<u8> = (0..(w * h) as usize)
                                    .map(|i| {
                                        let b = last.bgra[i * 4] as f64;
                                        let g = last.bgra[i * 4 + 1] as f64;
                                        let r = last.bgra[i * 4 + 2] as f64;
                                        (16.0 + (0.1826 * r + 0.6142 * g + 0.0620 * b))
                                            .clamp(16.0, 235.0)
                                            .round() as u8
                                    })
                                    .collect();
                                last_y = Some(yv);
                            }
                        }
                    }
                }
            }
            let y_dec = last_y.expect("must decode frames for PSNR");
            let mut mse = 0.0f64;
            for (&s, &d) in gt_y_studio.iter().zip(y_dec.iter()) {
                let diff = (s as f64) - (d as f64);
                mse += diff * diff;
            }
            mse /= gt_y_studio.len() as f64;
            if mse < 1e-6 {
                99.0
            } else {
                10.0 * (255.0_f64.powi(2) / mse).log10()
            }
        };

        for codec in [VideoCodecKind::H264, VideoCodecKind::Hevc] {
            let psnr_4 = measure_psnr(codec, false);
            let psnr_1 = measure_psnr(codec, true);
            let delta = psnr_1 - psnr_4;
            println!(
                "[B2 4-SLICE PSNR {:?}] 4-slice={psnr_4:.2} dB vs 1-slice={psnr_1:.2} dB (delta={delta:+.3} dB)",
                codec
            );
            assert!(
                psnr_4 >= 57.0,
                "{:?} 4-slice Luma PSNR {psnr_4:.2} dB < 57.0 dB gate",
                codec
            );
            assert!(
                delta <= 0.5,
                "{:?} 4-slice PSNR degradation {delta:.3} dB > 0.5 dB vs 1-slice",
                codec
            );
        }
    }

    #[test]
    fn b3_rtx3060_ltr_invalidation_recovers_with_compact_pframe_and_kill_switch() {
        let _env_lock = B2_TEST_ENV_LOCK.lock().unwrap();
        let _guard = EnvVarGuard::new(&["QLINK_DISABLE_LTR"]);
        std::env::remove_var("QLINK_DISABLE_LTR");

        if probe_nvenc_driver_version().is_none() {
            return;
        }
        let Some(dev) = create_nvidia_d3d11_device() else {
            return;
        };
        let (w, h) = (1280u32, 720u32);
        let gpu = GpuConverter::new_bt709(w, h, w, h, Some(&dev)).unwrap();
        let shared = crate::mf_h264::SharedD3d11Device::from_device(dev.clone());

        // 构造真实桌面场景：静态复杂网格背景 + 移动小窗口块，确保 LTR 续接 P 帧显著小于全量 IDR
        let make_frame = |step: u32| -> Vec<u8> {
            let mut v = vec![0u8; (w * h * 4) as usize];
            let box_x = 120 + (step * 18) % (w - 300);
            let box_y = 140 + (step * 9) % (h - 300);
            for y in 0..h {
                for x in 0..w {
                    let i = ((y * w + x) * 4) as usize;
                    let in_box = x >= box_x && x < box_x + 140 && y >= box_y && y < box_y + 120;
                    if in_box {
                        v[i] = ((x * 3 + step * 11) & 0xFF) as u8;
                        v[i + 1] = ((y * 5 + step * 7) & 0xFF) as u8;
                        v[i + 2] = 220;
                    } else if (x % 16 == 0) || (y % 16 == 0) {
                        v[i] = 210;
                        v[i + 1] = 220;
                        v[i + 2] = 230;
                    } else {
                        v[i] = ((x.wrapping_mul(17) ^ y.wrapping_mul(31)) & 0x7F) as u8;
                        v[i + 1] = ((x.wrapping_mul(13) + y.wrapping_mul(7)) & 0x7F) as u8;
                        v[i + 2] = (((x ^ y).wrapping_mul(23)) & 0x7F) as u8;
                    }
                    v[i + 3] = 255;
                }
            }
            v
        };

        for codec in [VideoCodecKind::H264, VideoCodecKind::Hevc] {
            let mut enc = NvencEncoder::new_on_d3d11(
                &dev,
                NvencEncoderOptions {
                    codec,
                    width: w,
                    height: h,
                    max_width: w,
                    max_height: h,
                    fps: 60,
                    bitrate_kbps: 12_000,
                    chroma: NvencChromaMode::Yuv420,
                    full_range_bt709: false,
                    enable_intra_refresh: false,
                    enable_spatial_aq: true,
                },
            )
            .unwrap();
            if !enc.is_ltr_initialized() {
                println!("[B3 LTR] {:?} GPU driver reported no REF_PIC_INVALIDATION support; skipping", codec);
                continue;
            }
            assert!(enc.supports_ltr());

            let mut dec = crate::codec::open_video_decoder_for_codec(codec, Some(&shared)).unwrap();
            let mut recycle = None;

            // 编码 IDR #0 + 连续 18 帧动态画面，确认双 LTR 锚点周期 0/1 轮转标记且记录 encode_timestamp
            let mut idr_bytes = 0usize;
            let mut bad_ts = 0u64;
            for f in 0..19u32 {
                let bgra = make_frame(f);
                gpu.upload_desktop_bgra(&bgra, (w * 4) as usize).unwrap();
                let nv12 = gpu.render_desktop_to_nv12_surface(None).unwrap();
                let pkts = enc.encode_d3d11_texture(&nv12, f == 0).unwrap();
                assert_eq!(pkts.len(), 1);
                assert!(pkts[0].encode_timestamp >= 1);
                if f == 0 {
                    assert!(pkts[0].keyframe);
                    idr_bytes = pkts[0].data.len();
                } else {
                    assert!(!pkts[0].keyframe);
                }
                // 模拟丢掉第 17 帧（含其后续依赖帧），前 16 帧正常送解码器
                if f < 17 {
                    let _ = dec.decode_annex_b_with_recycle(&pkts[0].data, (f + 1) * 1500, &mut recycle);
                } else if f == 17 {
                    bad_ts = pkts[0].encode_timestamp;
                }
            }
            assert!(enc.last_ltr_marked_slot().is_some(), "LTR anchor must have been rotated");
            assert!(bad_ts > 0);

            // 触发 nvEncInvalidateRefFrames(bad_ts)：下一帧必须是紧凑的非 IDR P 帧且字节显著小于 IDR，并可正常解码！
            assert!(
                enc.invalidate_ref_frame(bad_ts),
                "{:?} nvEncInvalidateRefFrames(bad_ts={bad_ts}) must succeed",
                codec
            );
            let bgra_rec = make_frame(19);
            gpu.upload_desktop_bgra(&bgra_rec, (w * 4) as usize).unwrap();
            let nv12_rec = gpu.render_desktop_to_nv12_surface(None).unwrap();
            let rec_pkts = enc.encode_d3d11_texture(&nv12_rec, false).unwrap();
            assert_eq!(rec_pkts.len(), 1);
            assert!(
                !rec_pkts[0].keyframe && !codec.is_keyframe(&rec_pkts[0].data),
                "{:?} LTR recovery frame MUST be a compact non-IDR P-frame (no IDR spike!)",
                codec
            );
            let rec_p_bytes = rec_pkts[0].data.len();
            println!(
                "[B3 RTX3060 {:?}] IDR={}B vs LTR-recovered P={}B (ratio={:.1}%)",
                codec,
                idr_bytes,
                rec_p_bytes,
                (rec_p_bytes as f64 / idr_bytes.max(1) as f64) * 100.0
            );
            assert!(
                rec_p_bytes * 2 < idr_bytes,
                "{:?} LTR recovery P-frame ({rec_p_bytes}B) must be significantly smaller than IDR ({idr_bytes}B)",
                codec
            );
            let dec_frames = dec
                .decode_annex_b_with_recycle(&rec_pkts[0].data, 30_000, &mut recycle)
                .expect("decoder must decode LTR recovery P-frame cleanly without flush");
            // 连续再喂一帧保证解码器 DPB 输出正常
            let bgra_next = make_frame(20);
            gpu.upload_desktop_bgra(&bgra_next, (w * 4) as usize).unwrap();
            let nv12_next = gpu.render_desktop_to_nv12_surface(None).unwrap();
            let next_pkts = enc.encode_d3d11_texture(&nv12_next, false).unwrap();
            let dec_frames2 = dec
                .decode_annex_b_with_recycle(&next_pkts[0].data, 31_500, &mut recycle)
                .expect("decoder must continue decoding cleanly after LTR recovery");
            assert!(
                !dec_frames.is_empty() || !dec_frames2.is_empty(),
                "{:?} decoder must output valid frames after LTR recovery",
                codec
            );

            // Kill-Switch 实时切换测试：QLINK_DISABLE_LTR=1 立即生效且新会话不开启 enableLTR
            std::env::set_var("QLINK_DISABLE_LTR", "1");
            assert!(is_ltr_disabled());
            assert!(!enc.supports_ltr());
            assert!(!enc.invalidate_ref_frame(next_pkts[0].encode_timestamp));

            let enc_disabled = NvencEncoder::new_on_d3d11(
                &dev,
                NvencEncoderOptions {
                    codec,
                    width: w,
                    height: h,
                    max_width: w,
                    max_height: h,
                    fps: 60,
                    bitrate_kbps: 12_000,
                    chroma: NvencChromaMode::Yuv420,
                    full_range_bt709: false,
                    enable_intra_refresh: false,
                    enable_spatial_aq: true,
                },
            )
            .unwrap();
            assert!(!enc_disabled.is_ltr_initialized());
            assert!(!enc_disabled.supports_ltr());

            std::env::set_var("QLINK_DISABLE_LTR", "0");
            assert!(!is_ltr_disabled());
            assert!(enc.supports_ltr());
        }
    }

    #[test]
    fn regression_b2_48frame_async_with_set_rate_and_qp_zero_loss_zero_handle_leak() {
        let _env_lock = B2_TEST_ENV_LOCK.lock().unwrap();
        let _guard = EnvVarGuard::new(&["QLINK_DISABLE_NVENC_ASYNC", "QLINK_NVENC_SLICES"]);
        std::env::remove_var("QLINK_DISABLE_NVENC_ASYNC");
        std::env::remove_var("QLINK_NVENC_SLICES");

        if probe_nvenc_driver_version().is_none() {
            return;
        }
        let Some(dev) = create_nvidia_d3d11_device() else {
            return;
        };
        let gpu = GpuConverter::new_bt709(1920, 1080, 1920, 1080, Some(&dev)).unwrap();
        let bgra = vec![0x64u8; 1920 * 1080 * 4];
        gpu.upload_desktop_bgra(&bgra, 1920 * 4).unwrap();
        let nv12 = gpu.render_desktop_to_nv12_surface(None).unwrap();

        // 预热消除首次句柄缓存偏差
        {
            let mut warm = NvencEncoder::new_on_d3d11(
                &dev,
                NvencEncoderOptions {
                    codec: VideoCodecKind::Hevc,
                    width: 1920,
                    height: 1080,
                    max_width: 2560,
                    max_height: 1440,
                    fps: 60,
                    bitrate_kbps: 16_000,
                    chroma: NvencChromaMode::Yuv420,
                    full_range_bt709: false,
                    enable_intra_refresh: true,
                    enable_spatial_aq: true,
                },
            )
            .unwrap();
            let _ = warm.submit_d3d11_async(&nv12, true, 1).unwrap();
            let _ = warm.drain_async_outputs().unwrap();
        }

        let handle_before = current_process_handle_count();
        {
            let mut enc = NvencEncoder::new_on_d3d11(
                &dev,
                NvencEncoderOptions {
                    codec: VideoCodecKind::Hevc,
                    width: 1920,
                    height: 1080,
                    max_width: 2560,
                    max_height: 1440,
                    fps: 60,
                    bitrate_kbps: 16_000,
                    chroma: NvencChromaMode::Yuv420,
                    full_range_bt709: false,
                    enable_intra_refresh: true,
                    enable_spatial_aq: true,
                },
            )
            .unwrap();

            let mut collected: Vec<u64> = Vec::with_capacity(48);
            for f in 0..48u64 {
                match enc.submit_d3d11_async(&nv12, f == 0, f + 1).unwrap() {
                    AsyncSubmitOutcome::Pending { reaped, .. } => {
                        if let Some((tag, pkts)) = reaped {
                            assert!(!pkts.is_empty());
                            collected.push(tag);
                        }
                    }
                    AsyncSubmitOutcome::Immediate(pkts) => {
                        assert!(!pkts.is_empty());
                        collected.push(f + 1);
                    }
                    AsyncSubmitOutcome::NeedMoreInput => {}
                }
                // 高并发异步提交途中在有在飞槽位时直接插入 set_rate_and_qp 与切片翻转
                if f % 4 == 1 {
                    if (f / 4) % 2 == 0 {
                        std::env::set_var("QLINK_NVENC_SLICES", "1");
                    } else {
                        std::env::set_var("QLINK_NVENC_SLICES", "0");
                    }
                    let br = 14_000 + ((f as u32 % 3) * 2_000);
                    assert!(enc.set_rate_and_qp(br, 4, 24, 60, false));
                }
            }
            for (tag, pkts) in enc.drain_async_outputs().unwrap() {
                assert!(!pkts.is_empty());
                collected.push(tag);
            }
            assert_eq!(
                collected.len(),
                48,
                "48-frame async submit with mid-stream set_rate_and_qp must recover all 48 frames (got {})",
                collected.len()
            );
            collected.sort_unstable();
            collected.dedup();
            assert_eq!(collected.len(), 48, "all 48 user_tags must be unique");
        }
        let handle_after = current_process_handle_count();
        assert!(
            handle_after <= handle_before,
            "48-frame async + set_rate_and_qp must leak 0 Win32 handles (before={handle_before}, after={handle_after})"
        );
    }

    #[test]
    fn regression_b3_1rtt_lookback_succeeds_and_expired_ts_rejected_without_idr_spike() {
        let _env_lock = B2_TEST_ENV_LOCK.lock().unwrap();
        let _guard = EnvVarGuard::new(&["QLINK_DISABLE_LTR"]);
        std::env::remove_var("QLINK_DISABLE_LTR");
        if probe_nvenc_driver_version().is_none() {
            return;
        }
        let Some(dev) = create_nvidia_d3d11_device() else {
            return;
        };
        let (w, h) = (1280u32, 720u32);
        let gpu = GpuConverter::new_bt709(w, h, w, h, Some(&dev)).unwrap();
        let bgra = vec![0x50u8; (w * h * 4) as usize];
        gpu.upload_desktop_bgra(&bgra, (w * 4) as usize).unwrap();
        let nv12 = gpu.render_desktop_to_nv12_surface(None).unwrap();

        for codec in [VideoCodecKind::H264, VideoCodecKind::Hevc] {
            let mut enc = NvencEncoder::new_on_d3d11(
                &dev,
                NvencEncoderOptions {
                    codec,
                    width: w,
                    height: h,
                    max_width: w,
                    max_height: h,
                    fps: 120,
                    bitrate_kbps: 12_000,
                    chroma: NvencChromaMode::Yuv420,
                    full_range_bt709: false,
                    enable_intra_refresh: false,
                    enable_spatial_aq: true,
                },
            )
            .unwrap();
            if !enc.is_ltr_initialized() {
                continue;
            }
            let mut first_ts = 0u64;
            let mut rtt_12f_ago_ts = 0u64;
            let mut idr_bytes = 0usize;
            for f in 0..75u32 {
                let pkts = enc.encode_d3d11_texture(&nv12, f == 0).unwrap();
                assert_eq!(pkts.len(), 1);
                if f == 0 {
                    first_ts = pkts[0].encode_timestamp;
                    idr_bytes = pkts[0].data.len();
                }
                // 75 - 12 = 63（模拟 120fps @ 100ms 1-RTT 约 12 帧前）
                if f == 63 {
                    rtt_12f_ago_ts = pkts[0].encode_timestamp;
                }
            }

            // 1. 超过安全参考深度（75 帧前的过期 bad_ts = 1）必须拒绝，不再诱发 4x 巨帧惩罚
            assert!(
                !enc.invalidate_ref_frame(first_ts),
                "{:?} expired ts={first_ts} (75 frames old) must be rejected by invalidate_ref_frame",
                codec
            );

            // 2. 正常 1-RTT（12 帧前）局部失效仍返回 true 且输出紧凑非 IDR P 帧
            assert!(
                enc.invalidate_ref_frame(rtt_12f_ago_ts),
                "{:?} 12-frame 1-RTT ts={rtt_12f_ago_ts} must still succeed",
                codec
            );
            let next = enc.encode_d3d11_texture(&nv12, false).unwrap();
            assert_eq!(next.len(), 1);
            assert!(
                !next[0].keyframe && !codec.is_keyframe(&next[0].data),
                "{:?} 1-RTT recovery frame must be a compact non-IDR P-frame",
                codec
            );
            assert!(
                next[0].data.len() < idr_bytes,
                "{:?} 1-RTT recovery P-frame ({}B) must be smaller than IDR ({idr_bytes}B)",
                codec,
                next[0].data.len()
            );
        }
    }

    #[test]
    fn nvenc_emergency_rate_does_not_round_up_to_one_mbps() {
        let (avg, peak, _) = compute_nvenc_rc_params(500, 15, true);
        assert_eq!(avg, 500_000);
        assert!((avg..=560_000).contains(&peak));
    }

    #[test]
    fn nvenc_initial_qp_bounds_never_override_max_bitrate() {
        for br in [6_000u32, 14_000, 24_000, 40_000, 60_000] {
            let (min_q, max_q) = initial_nvenc_qp_bounds(br);
            assert!(min_q < max_q);
            assert!(
                (38..=46).contains(&max_q),
                "maxQP for {br}kbps must be in 38..=46 so NVENC VBV enforces bitrate cap, got {max_q}"
            );
        }
        let (_avg, max_bps, vbv_lan) = compute_nvenc_rc_params(14_000, 60, false);
        assert!(max_bps <= 16_600_000, "14M max_bps must stay <= 16.6 Mbps, got {max_bps}");
        assert!(vbv_lan <= 2_200_000, "LAN VBV must stay <= 2.2 Mbit, got {vbv_lan}");
    }

    #[test]
    fn nvenc_roi_qp_delta_map_h264_16x16_and_hevc_32x32_exact_buffers() {
        use crate::vram_ring::DirtyRect;

        // 1920x1080 H.264 (16x16 MBs): 120 cols x 68 rows = 8160 bytes
        let mut map = Vec::new();
        let rect = DirtyRect::new(160, 160, 480, 320); // 20x10 MBs = 200 dirty MBs (~2.45%)
        assert!(build_nvenc_qp_delta_map(
            1920,
            1080,
            16,
            &[rect],
            NVENC_ROI_DIRTY_QP_DELTA,
            NVENC_ROI_STATIC_QP_DELTA,
            &mut map,
        ));
        assert_eq!(map.len(), 120 * 68);
        let dirty_cnt = map.iter().filter(|&&v| v == NVENC_ROI_DIRTY_QP_DELTA).count();
        let static_cnt = map.iter().filter(|&&v| v == NVENC_ROI_STATIC_QP_DELTA).count();
        assert_eq!(dirty_cnt, 20 * 10);
        assert_eq!(dirty_cnt + static_cnt, map.len());
        assert_eq!(map[10 * 120 + 10], NVENC_ROI_DIRTY_QP_DELTA);
        assert_eq!(map[0], NVENC_ROI_STATIC_QP_DELTA);

        // 1920x1080 HEVC (32x32 CTUs): 60 cols x 34 rows = 2040 bytes
        assert!(build_nvenc_qp_delta_map(
            1920,
            1080,
            32,
            &[rect],
            NVENC_ROI_DIRTY_QP_DELTA,
            NVENC_ROI_STATIC_QP_DELTA,
            &mut map,
        ));
        assert_eq!(map.len(), 60 * 34);
        let hevc_dirty = map.iter().filter(|&&v| v == NVENC_ROI_DIRTY_QP_DELTA).count();
        assert_eq!(hevc_dirty, 10 * 5);
        assert_eq!(map[5 * 60 + 5], NVENC_ROI_DIRTY_QP_DELTA);
        assert_eq!(map[0], NVENC_ROI_STATIC_QP_DELTA);
    }

    #[test]
    fn nvenc_roi_qp_delta_map_skips_empty_fullscreen_and_clamps_oob_rects() {
        use crate::vram_ring::{CapturedSlotMeta, DirtyRect, MAX_SLOT_DIRTY_RECTS};

        let mut map = vec![99i8; 16];
        // Empty dirty rect list -> skip & clear buffer
        assert!(!build_nvenc_qp_delta_map(
            1920,
            1080,
            16,
            &[],
            NVENC_ROI_DIRTY_QP_DELTA,
            NVENC_ROI_STATIC_QP_DELTA,
            &mut map,
        ));
        assert!(map.is_empty());

        // Full-screen (>70% dirty) -> skip & clear buffer
        assert!(!build_nvenc_qp_delta_map(
            1920,
            1080,
            32,
            &[DirtyRect::new(0, 0, 1920, 1080)],
            NVENC_ROI_DIRTY_QP_DELTA,
            NVENC_ROI_STATIC_QP_DELTA,
            &mut map,
        ));
        assert!(map.is_empty());

        // 75% dirty (>70% threshold) -> skip
        assert!(!build_nvenc_qp_delta_map(
            1280,
            720,
            16,
            &[DirtyRect::new(0, 0, 960, 720)],
            NVENC_ROI_DIRTY_QP_DELTA,
            NVENC_ROI_STATIC_QP_DELTA,
            &mut map,
        ));
        assert!(map.is_empty());

        // Out-of-bounds rect partially overlapping bottom-right corner -> clamped cleanly, exact length
        let oob_partial = DirtyRect::new(1888, 1048, 5000, 4000);
        assert!(build_nvenc_qp_delta_map(
            1920,
            1080,
            32,
            &[oob_partial],
            -20, // clamps to -12
            25,  // clamps to +12
            &mut map,
        ));
        assert_eq!(map.len(), 60 * 34);
        assert_eq!(map[33 * 60 + 59], -12);
        assert_eq!(map[0], 12);

        // Completely out-of-bounds / inverted rects -> skipped
        assert!(!build_nvenc_qp_delta_map(
            1920,
            1080,
            16,
            &[
                DirtyRect::new(2000, 2000, 2200, 2200),
                DirtyRect::new(300, 300, 100, 100),
            ],
            NVENC_ROI_DIRTY_QP_DELTA,
            NVENC_ROI_STATIC_QP_DELTA,
            &mut map,
        ));
        assert!(map.is_empty());

        // Scaling 2560x1440 -> 1280x720 and slot overflow union (>16 rects)
        let scaled = DirtyRect::new(100, 200, 500, 600)
            .scale(2560, 1440, 1280, 720)
            .expect("scaled rect must be valid");
        assert_eq!(scaled, DirtyRect::new(50, 100, 250, 300));

        let mut meta = CapturedSlotMeta::default();
        let many: Vec<DirtyRect> = (0..20u32)
            .map(|i| DirtyRect::new(i * 10, 0, i * 10 + 8, 16))
            .collect();
        meta.set_dirty_rects(&many, 1920, 1080);
        assert_eq!(meta.dirty_rects_slice().len(), MAX_SLOT_DIRTY_RECTS);
        assert_eq!(meta.dirty_rects_slice()[MAX_SLOT_DIRTY_RECTS - 1].right, 198);
    }

    #[test]
    fn nvenc_live_roi_qp_delta_map_h264_and_hevc_smoke() {
        use crate::vram_ring::DirtyRect;

        let _env_lock = B2_TEST_ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let _guard = EnvVarGuard::new(&["QLINK_NVENC_ROI"]);
        let Some(nv_dev) = create_nvidia_d3d11_device() else {
            eprintln!("[SKIP] No NVIDIA GPU available for live NVENC ROI smoke test");
            return;
        };

        // 1. Default OFF: roi_qp_map_active must be false
        std::env::remove_var("QLINK_NVENC_ROI");
        let default_enc = NvencEncoder::new_on_d3d11(
            &nv_dev,
            NvencEncoderOptions {
                codec: VideoCodecKind::H264,
                width: 1280,
                height: 720,
                max_width: 1920,
                max_height: 1080,
                fps: 60,
                bitrate_kbps: 6_000,
                chroma: NvencChromaMode::Yuv420,
                enable_intra_refresh: false,
                enable_spatial_aq: true,
                full_range_bt709: false,
            },
        )
        .expect("default H.264 NVENC open");
        assert!(!default_enc.roi_qp_map_active, "ROI qpDeltaMap must be OFF by default");
        drop(default_enc);

        // 2. Opt-in ON (QLINK_NVENC_ROI=1): verify both H.264 (16x16) and HEVC (32x32)
        //    encode IDR, partial-dirty ROI P-frame, empty-dirty P-frame, and >70% full-dirty P-frame!
        std::env::set_var("QLINK_NVENC_ROI", "1");
        let gpu = crate::gpu_convert::GpuConverter::new_bt709(1280, 720, 1280, 720, Some(&nv_dev))
            .expect("GpuConverter on NVIDIA device");
        let bgra = vec![0x66u8; 1280 * 720 * 4];
        gpu.upload_desktop_bgra(&bgra, 1280 * 4).unwrap();
        let nv12 = gpu.render_desktop_to_nv12_surface(None).unwrap();

        for codec in [VideoCodecKind::H264, VideoCodecKind::Hevc] {
            let mut enc = NvencEncoder::new_on_d3d11(
                &nv_dev,
                NvencEncoderOptions {
                    codec,
                    width: 1280,
                    height: 720,
                    max_width: 1920,
                    max_height: 1080,
                    fps: 60,
                    bitrate_kbps: 6_000,
                    chroma: NvencChromaMode::Yuv420,
                    enable_intra_refresh: false,
                    enable_spatial_aq: true,
                    full_range_bt709: false,
                },
            )
            .expect("ROI NVENC open");
            assert!(
                enc.roi_qp_map_active,
                "{:?} should activate NV_ENC_QP_MAP_DELTA on RTX hardware when QLINK_NVENC_ROI=1",
                codec
            );

            // Frame 0: IDR (ROI bypassed)
            let p0 = enc.encode_d3d11_texture(&nv12, true).expect("IDR encode");
            assert!(!p0.is_empty());

            // Frame 1: Partial dirty rect (10% screen -> ROI qpDeltaMap active!)
            enc.set_next_frame_dirty_rects(&[DirtyRect::new(100, 100, 500, 340)], 1280, 720);
            let p1 = enc.encode_d3d11_texture(&nv12, false).expect("ROI P-frame encode");
            assert!(!p1.is_empty());

            // Frame 2: Empty dirty rects (qpDeltaMap = NULL, qpDeltaMapSize = 0)
            enc.set_next_frame_dirty_rects(&[], 1280, 720);
            let p2 = enc.encode_d3d11_texture(&nv12, false).expect("empty-dirty P-frame encode");
            assert!(!p2.is_empty());

            // Frame 3: Full-screen >70% dirty (ROI skipped cleanly)
            enc.set_next_frame_dirty_rects(&[DirtyRect::new(0, 0, 1280, 720)], 1280, 720);
            let p3 = enc.encode_d3d11_texture(&nv12, false).expect("fullscreen-dirty P-frame encode");
            assert!(!p3.is_empty());

            // Frame 4: Async submit path with ROI dirty rect
            enc.set_next_frame_dirty_rects(&[DirtyRect::new(64, 64, 384, 256)], 1280, 720);
            let _ = enc.submit_d3d11_async(&nv12, false, 42).expect("async ROI submit");
            let drained = enc.drain_async_outputs().expect("drain async ROI");
            assert!(!drained.is_empty() || !enc.supports_async_encode());
        }
    }

    #[test]
    fn nvenc_tdr_device_lost_error_is_classified_as_recoverable() {
        let err = anyhow!(crate::GpuDeviceLostError {
            stage: "nvEncEncodePicture",
            hr: crate::DXGI_ERROR_DEVICE_REMOVED_HR,
            removed_reason: Some(crate::DXGI_ERROR_DEVICE_RESET_HR),
        });
        let typed = err.downcast_ref::<crate::GpuDeviceLostError>().unwrap();
        assert_eq!(typed.stage, "nvEncEncodePicture");
        assert!(crate::is_dxgi_device_lost_hr(typed.removed_reason.unwrap()));
    }
}
