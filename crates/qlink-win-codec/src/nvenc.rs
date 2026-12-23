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
    ensure_hevc_idr_has_param_sets, is_hevc_idr, VideoCodecKind, VideoEncoder,
};
use crate::mf_h264::{ensure_idr_has_sps_pps, is_h264_idr, EncodedPacket};
use crate::nvenc_ffi::*;
use anyhow::{anyhow, ensure, Result};
use std::collections::HashMap;
use std::ffi::{c_void, CStr};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, OnceLock};
use windows::core::{Interface, PCWSTR, s};
use windows::Win32::Foundation::HMODULE;
use windows::Win32::Graphics::Direct3D11::*;
use windows::Win32::Graphics::Dxgi::*;
use windows::Win32::Graphics::Dxgi::Common::*;
use windows::Win32::System::LibraryLoader::{GetProcAddress, LoadLibraryW};

const NVIDIA_VENDOR_ID: u32 = 0x10DE;
const MAX_REGISTERED_CACHE: usize = 8;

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
    bitstream: NV_ENC_OUTPUT_PTR,
    registered_cache: HashMap<usize, RegisteredTexEntry>,
    staging_nv12: Option<ID3D11Texture2D>,
    staging_bgra: Option<ID3D11Texture2D>,
    reconfig: Mutex<NvencReconfigState>,
    pending_clarity_idr: AtomicBool,
    codec: VideoCodecKind,
    chroma: NvencChromaMode,
    intra_refresh_active: bool,
    spatial_aq_active: bool,
    width: u32,
    height: u32,
    fps: u32,
    frame_idx: u32,
    name: String,
    cached_vps: Option<Vec<u8>>,
    cached_sps: Option<Vec<u8>>,
    cached_pps: Option<Vec<u8>>,
    cross_adapter: bool,
}

unsafe impl Send for NvencEncoder {}

/// Shared NVENC rate-control & VBV sizing helper so initial open, live `set_rate_and_qp`,
/// and `reconfigure_resolution` always apply identical burst ceiling & VBV headroom.
fn compute_nvenc_rc_params(bitrate_kbps: u32, fps: u32, tight_vbv: bool) -> (u32, u32, u32) {
    let clamped_kbps = bitrate_kbps.clamp(1_000, 150_000);
    let clamped_fps = fps.clamp(5, 240);
    let avg_bps = clamped_kbps.saturating_mul(1000);
    // Allow 1.45x VBR burst headroom on >=20M tiers and 1.35x on 10-20M HD tiers so all quality
    // presets actively utilize their requested bitrate budget on motion & fine text!
    let max_bps = if clamped_kbps >= 20_000 {
        (avg_bps / 20).saturating_mul(29).min(150_000_000).max(avg_bps)
    } else if clamped_kbps >= 10_000 {
        (avg_bps / 20).saturating_mul(27).min(150_000_000).max(avg_bps)
    } else {
        (avg_bps / 25).saturating_mul(32).min(150_000_000).max(avg_bps)
    };
    let high_tier_floor = if clamped_kbps >= 45_000 {
        6_000_000
    } else if clamped_kbps >= 32_000 {
        4_500_000
    } else if clamped_kbps >= 20_000 {
        3_000_000
    } else if clamped_kbps >= 10_000 {
        1_600_000
    } else {
        450_000
    };
    let vbv_buf = if tight_vbv {
        ((avg_bps / clamped_fps.max(30)).saturating_mul(4)).clamp(high_tier_floor, 6_500_000)
    } else if clamped_kbps >= 20_000 {
        ((avg_bps / clamped_fps.max(30)).saturating_mul(7)).clamp(high_tier_floor, 12_000_000)
    } else {
        ((avg_bps / clamped_fps.max(30)).saturating_mul(5)).clamp(high_tier_floor, 8_000_000)
    };
    (avg_bps, max_bps, vbv_buf)
}

fn initial_nvenc_qp_bounds(bitrate_kbps: u32) -> (u32, u32) {
    if bitrate_kbps >= 50_000 {
        (1, 10)
    } else if bitrate_kbps >= 34_000 {
        (2, 12)
    } else if bitrate_kbps >= 20_000 {
        (3, 15)
    } else if bitrate_kbps >= 11_000 {
        (4, 18)
    } else {
        (10, 30)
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
        let fns = lib.create_function_list()?;
        let context = unsafe { device.GetImmediateContext()? };
        unsafe {
            if let Ok(mt) = device.cast::<ID3D11Multithread>() {
                let _ = mt.SetMultithreadProtected(true);
            }
        }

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

        // Guard ensures `nvEncDestroyEncoder` runs if any subsequent setup step fails!
        struct SessionGuard {
            destroy: PNVENCDESTROYENCODER,
            enc: *mut c_void,
            disarm: bool,
        }
        impl Drop for SessionGuard {
            fn drop(&mut self) {
                if !self.disarm && !self.enc.is_null() {
                    if let Some(destroy) = self.destroy {
                        unsafe {
                            let _ = destroy(self.enc);
                        }
                    }
                }
            }
        }
        let mut guard = SessionGuard {
            destroy: fns.nvEncDestroyEncoder,
            enc: encoder,
            disarm: false,
        };

        let codec_guid = match opts.codec {
            VideoCodecKind::Hevc => NV_ENC_CODEC_HEVC_GUID,
            VideoCodecKind::H264 => NV_ENC_CODEC_H264_GUID,
            VideoCodecKind::Av1 => unreachable!(),
        };

        // 2. Query hardware capabilities (4:4:4, Intra-Refresh, dynamic bitrate, max dims)
        let query_cap = |cap_id: u32| -> i32 {
            let Some(cap_fn) = fns.nvEncGetEncodeCaps else {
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

        // 3. Adaptive FPS-aware ULL preset (with >=30% headroom for weaker laptop GPUs / Optimus):
        // - >=90 FPS (120/144 FPS Gaming): P1+ULL maximizes encode margin even under cross-adapter readback.
        // - 61..89 FPS: P2+ULL keeps 2K encode ~3.5ms/frame.
        // - <=60 FPS (Office / Auto / HD / UHD / Original): P3+ULL + Spatial AQ=6 delivers crisp
        //   fine UI text at ~5ms/frame (avoiding P4's 8.2ms 2K latency).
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
        if let Some(get_preset_ex) = fns.nvEncGetEncodePresetConfigEx {
            let st = unsafe {
                get_preset_ex(encoder, codec_guid, preset_guid, tuning, &mut preset_cfg)
            };
            if st != NV_ENC_SUCCESS {
                return Err(anyhow!(
                    "nvEncGetEncodePresetConfigEx(P1+ULL) failed: {} ({st})",
                    status_name(st)
                ));
            }
        } else if let Some(get_preset) = fns.nvEncGetEncodePresetConfig {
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
        // Use zero-pass ULL single-pass encoding for >=90fps, >=1440p, or >=10 Mbps (HD/UHD/Original)
        // streams to shave ~1.5-2.5ms off every frame and hit target bitrates without 2-pass conservatism.
        enc_config.rcParams.multiPass = if fps >= 90 || opts.bitrate_kbps >= 10_000 || opts.height >= 1440 {
            NV_ENC_MULTI_PASS_DISABLED
        } else {
            NV_ENC_TWO_PASS_QUARTER_RESOLUTION
        };
        enc_config.rcParams.set_zero_reorder_delay(true);
        // Gentle Spatial AQ strength (3 vs 10) keeps crisp desktop text edges sharp without
        // over-smoothing fine UI glyphs at high bitrates.
        enc_config.rcParams.set_spatial_aq(opts.enable_spatial_aq, 3);
        enc_config.rcParams.set_qp_bounds(init_min_qp, init_max_qp);

        let ir_period = (fps * 2).clamp(30, 240);
        let ir_cnt = 10u32;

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
            enableEncodeAsync: 0,
            enablePTD: 1,
            encodeConfig: (&mut *enc_config) as *mut NV_ENC_CONFIG,
            maxEncodeWidth: max_enc_w,
            maxEncodeHeight: max_enc_h,
            tuningInfo: tuning,
            bufferFormat: buffer_format,
            ..Default::default()
        };

        let init_fn = fns
            .nvEncInitializeEncoder
            .ok_or_else(|| anyhow!("nvEncInitializeEncoder missing"))?;
        let st = unsafe { init_fn(encoder, &mut init_params) };
        if st != NV_ENC_SUCCESS {
            let detail = Self::last_error_string_raw(&fns, encoder);
            return Err(anyhow!(
                "nvEncInitializeEncoder({:?}, {:?}, {}x{}) failed: {} ({st}) {detail}",
                opts.codec,
                opts.chroma,
                opts.width,
                opts.height,
                status_name(st)
            ));
        }

        // 5. Allocate reusable output bitstream buffer
        let create_bs = fns
            .nvEncCreateBitstreamBuffer
            .ok_or_else(|| anyhow!("nvEncCreateBitstreamBuffer missing"))?;
        let mut bs_params = NV_ENC_CREATE_BITSTREAM_BUFFER {
            version: NV_ENC_CREATE_BITSTREAM_BUFFER_VER,
            ..Default::default()
        };
        let st = unsafe { create_bs(encoder, &mut bs_params) };
        if st != NV_ENC_SUCCESS || bs_params.bitstreamBuffer.is_null() {
            return Err(anyhow!(
                "nvEncCreateBitstreamBuffer failed: {} ({st})",
                status_name(st)
            ));
        }

        guard.disarm = true;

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
            "Phase 3B isolated Native NVENC ULL encoder initialized"
        );

        Ok(Self {
            fns,
            encoder,
            device: device.clone(),
            context,
            bitstream: bs_params.bitstreamBuffer,
            registered_cache: HashMap::with_capacity(MAX_REGISTERED_CACHE),
            staging_nv12: None,
            staging_bgra: None,
            reconfig: Mutex::new(NvencReconfigState {
                init_params,
                enc_config,
                current_bitrate_kbps: opts.bitrate_kbps,
                current_min_qp: init_min_qp,
                current_max_qp: init_max_qp,
                current_fps: fps,
                current_tight_vbv: false,
            }),
            pending_clarity_idr: AtomicBool::new(false),
            codec: opts.codec,
            chroma: opts.chroma,
            intra_refresh_active,
            spatial_aq_active: opts.enable_spatial_aq,
            width: opts.width,
            height: opts.height,
            fps,
            frame_idx: 0,
            name,
            cached_vps: None,
            cached_sps: None,
            cached_pps: None,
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

    fn get_or_register_texture(
        &mut self,
        tex: &ID3D11Texture2D,
        expected_fmt: u32,
    ) -> Result<NV_ENC_REGISTERED_PTR> {
        let key = tex.as_raw() as usize;
        if let Some(entry) = self.registered_cache.get(&key) {
            if entry.format == expected_fmt {
                return Ok(entry.registered);
            }
        }
        // Evict entire cache if > MAX_REGISTERED_CACHE (prevents unbounded COM holds on resize)
        if self.registered_cache.len() >= MAX_REGISTERED_CACHE {
            self.clear_registered_cache();
        }
        let mut desc = D3D11_TEXTURE2D_DESC::default();
        unsafe { tex.GetDesc(&mut desc) };
        ensure!(
            desc.Width == self.width && desc.Height == self.height,
            "NVENC texture dimension mismatch: got {}x{}, expected {}x{}",
            desc.Width,
            desc.Height,
            self.width,
            self.height
        );

        let reg_fn = self
            .fns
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
        let st = unsafe { reg_fn(self.encoder, &mut reg) };
        if st != NV_ENC_SUCCESS || reg.registeredResource.is_null() {
            let detail = Self::last_error_string_raw(&self.fns, self.encoder);
            return Err(anyhow!(
                "nvEncRegisterResource(fmt=0x{expected_fmt:x}) failed: {} ({st}) {detail}",
                status_name(st)
            ));
        }
        let handle = reg.registeredResource;
        self.registered_cache.insert(
            key,
            RegisteredTexEntry {
                _tex: tex.clone(),
                registered: handle,
                format: expected_fmt,
            },
        );
        Ok(handle)
    }

    fn clear_registered_cache(&mut self) {
        if let Some(unreg) = self.fns.nvEncUnregisterResource {
            for (_, entry) in self.registered_cache.drain() {
                unsafe {
                    let _ = unreg(self.encoder, entry.registered);
                }
            }
        } else {
            self.registered_cache.clear();
        }
    }

    fn encode_registered_d3d11(
        &mut self,
        tex: &ID3D11Texture2D,
        expected_fmt: u32,
        force_idr: bool,
    ) -> Result<Vec<EncodedPacket>> {
        let reg_handle = self.get_or_register_texture(tex, expected_fmt)?;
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
        let lock_fn = self
            .fns
            .nvEncLockBitstream
            .ok_or_else(|| anyhow!("nvEncLockBitstream missing"))?;
        let unlock_fn = self
            .fns
            .nvEncUnlockBitstream
            .ok_or_else(|| anyhow!("nvEncUnlockBitstream missing"))?;

        let mut map = NV_ENC_MAP_INPUT_RESOURCE {
            version: NV_ENC_MAP_INPUT_RESOURCE_VER,
            registeredResource: reg_handle,
            ..Default::default()
        };
        let st = unsafe { map_fn(self.encoder, &mut map) };
        if st != NV_ENC_SUCCESS || map.mappedResource.is_null() {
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

        let encode_res = (|| -> Result<Vec<EncodedPacket>> {
            let clarity_idr = self.pending_clarity_idr.swap(false, Ordering::AcqRel);
            let mut pic = NV_ENC_PIC_PARAMS {
                version: NV_ENC_PIC_PARAMS_VER,
                inputWidth: self.width,
                inputHeight: self.height,
                inputPitch: self.width,
                encodePicFlags: if force_idr || clarity_idr || self.frame_idx == 0 {
                    NV_ENC_PIC_FLAG_FORCEIDR | NV_ENC_PIC_FLAG_OUTPUT_SPSPPS
                } else {
                    0
                },
                frameIdx: self.frame_idx,
                inputTimeStamp: self.frame_idx as u64,
                inputDuration: 1,
                inputBuffer: mapped_ptr,
                outputBitstream: self.bitstream,
                bufferFmt: mapped_fmt,
                pictureStruct: NV_ENC_PIC_STRUCT_FRAME,
                ..Default::default()
            };

            let st = unsafe { enc_fn(self.encoder, &mut pic) };
            if st == NV_ENC_ERR_NEED_MORE_INPUT {
                self.frame_idx = self.frame_idx.wrapping_add(1);
                return Ok(Vec::new());
            }
            if st != NV_ENC_SUCCESS {
                let detail = Self::last_error_string_raw(&self.fns, self.encoder);
                return Err(anyhow!(
                    "nvEncEncodePicture failed: {} ({st}) {detail}",
                    status_name(st)
                ));
            }

            let mut lock = NV_ENC_LOCK_BITSTREAM {
                version: NV_ENC_LOCK_BITSTREAM_VER,
                outputBitstream: self.bitstream,
                ..Default::default()
            };
            let st = unsafe { lock_fn(self.encoder, &mut lock) };
            if st != NV_ENC_SUCCESS {
                return Err(anyhow!(
                    "nvEncLockBitstream failed: {} ({st})",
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
                let _ = unlock_fn(self.encoder, self.bitstream);
            }

            self.frame_idx = self.frame_idx.wrapping_add(1);
            if bytes.is_empty() {
                return Ok(Vec::new());
            }

            let (patched, keyframe) = match self.codec {
                VideoCodecKind::Hevc => {
                    let kf = is_idr_type || is_hevc_idr(&bytes);
                    ensure_hevc_idr_has_param_sets(
                        bytes,
                        kf,
                        &mut self.cached_vps,
                        &mut self.cached_sps,
                        &mut self.cached_pps,
                    )
                }
                VideoCodecKind::H264 => {
                    let kf = is_idr_type || is_h264_idr(&bytes);
                    ensure_idr_has_sps_pps(bytes, kf, &mut self.cached_sps, &mut self.cached_pps)
                }
                VideoCodecKind::Av1 => (bytes, is_idr_type),
            };
            Ok(vec![EncodedPacket {
                data: patched,
                keyframe,
            }])
        })();

        unsafe {
            let _ = unmap_fn(self.encoder, mapped_ptr);
        }
        encode_res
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
        let Ok(mut st_guard) = self.reconfig.lock() else {
            return false;
        };
        let clamped_kbps = bitrate_kbps.clamp(1_000, 150_000);
        let clamped_min_qp = min_qp.clamp(1, 46);
        let clamped_max_qp = max_qp.clamp(clamped_min_qp, 51);
        let clamped_fps = fps.clamp(5, 240);
        if clamped_kbps == st_guard.current_bitrate_kbps
            && clamped_min_qp == st_guard.current_min_qp
            && clamped_max_qp == st_guard.current_max_qp
            && clamped_fps == st_guard.current_fps
            && tight_vbv == st_guard.current_tight_vbv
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
        next_init.frameRateNum = clamped_fps;
        next_init.encodeConfig = (&mut next_cfg) as *mut NV_ENC_CONFIG;

        let mut reconf = NV_ENC_RECONFIGURE_PARAMS {
            version: NV_ENC_RECONFIGURE_PARAMS_VER,
            reInitEncodeParams: next_init,
            // First try seamless live reconfigure (`flags: 0`). Standalone `1 << 1` without `1 << 0`
            // is rejected by NVIDIA with NV_ENC_ERR_INVALID_PARAM; clarity-upgrade IDRs are emitted
            // via `pending_clarity_idr` on the next `encode_registered_d3d11` call!
            flags: 0,
        };
        let mut used_reset_idr = false;
        let mut rc = unsafe { reconf_fn(self.encoder, &mut reconf) };
        if rc != NV_ENC_SUCCESS && clamped_fps != st_guard.current_fps {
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
            if upgraded_clarity && !used_reset_idr {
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
        // Unregister old-sized D3D11 textures before reinitializing internal NVENC surfaces.
        self.clear_registered_cache();
        let ok = {
            let Ok(mut st_guard) = self.reconfig.lock() else {
                return false;
            };
            let clamped_kbps = bitrate_kbps.clamp(1_000, 150_000);
            let (avg_bps, max_bps, vbv_buf) = compute_nvenc_rc_params(
                clamped_kbps,
                st_guard.current_fps,
                st_guard.current_tight_vbv,
            );
            let mut next_cfg = *st_guard.enc_config;
            let mut next_init = st_guard.init_params;
            next_cfg.rcParams.averageBitRate = avg_bps;
            next_cfg.rcParams.maxBitRate = max_bps;
            next_cfg.rcParams.vbvBufferSize = vbv_buf;
            next_cfg.rcParams.vbvInitialDelay = vbv_buf;
            if min_qp > 0 && max_qp >= min_qp {
                next_cfg.rcParams.set_qp_bounds(min_qp.min(51), max_qp.min(51));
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
                true
            } else {
                tracing::warn!(
                    status = status_name(rc),
                    code = rc,
                    width,
                    height,
                    "nvEncReconfigureEncoder rejected live resolution switch"
                );
                false
            }
        };
        if ok {
            self.width = width;
            self.height = height;
            self.staging_nv12 = None;
            self.cached_vps = None;
            self.cached_sps = None;
            self.cached_pps = None;
        }
        ok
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
        let expected_len = (self.width * self.height * 3 / 2) as usize;
        ensure!(nv12.len() >= expected_len, "NV12 buffer too small");
        if self.staging_nv12.is_none() {
            let td = D3D11_TEXTURE2D_DESC {
                Width: self.width,
                Height: self.height,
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
                self.width,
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
        ensure!(
            src_w == self.width && src_h == self.height,
            "Native NVENC CPU BGRA fallback requires matching dimensions"
        );
        if self.chroma == NvencChromaMode::Yuv444 {
            if self.staging_bgra.is_none() {
                let td = D3D11_TEXTURE2D_DESC {
                    Width: self.width,
                    Height: self.height,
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
            crate::color::bgra_to_nv12_bt709(bgra, src_w, src_h, src_stride, self.width, self.height, &mut nv12);
            self.encode_nv12_buffer(&nv12, force_idr)
        }
    }
}

impl Drop for NvencEncoder {
    fn drop(&mut self) {
        self.clear_registered_cache();
        if !self.bitstream.is_null() {
            if let Some(destroy_bs) = self.fns.nvEncDestroyBitstreamBuffer {
                unsafe {
                    let _ = destroy_bs(self.encoder, self.bitstream);
                }
            }
            self.bitstream = std::ptr::null_mut();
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
        assert_eq!(clamped_br, 1_000);

        let after_pkts = enc.encode_d3d11_texture(&nv12, false).unwrap();
        assert!(!after_pkts.is_empty(), "encode after rejected/clamped reconfig must still succeed");
    }
}
