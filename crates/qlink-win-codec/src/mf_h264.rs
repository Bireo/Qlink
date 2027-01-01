//! Pure-Rust Windows Media Foundation H.264 Encoder & Decoder MFTs.
//!
//! Supports both Hardware MFTs (NVENC / AMD AMF / Intel QSV, async event-driven) and
//! Windows built-in Software H.264 MFTs (sync fallback), outputting standard H.264 Annex-B
//! compatible with Windows, Android MediaCodec, and iOS VideoToolbox.

use crate::codec::{ensure_hevc_idr_has_param_sets, VideoCodecKind, VideoDecoder, VideoEncoder};
use crate::color::{align_even, bgra_to_nv12, nv12_to_bgra, nv12_to_bgra_bt709, nv12_to_bgra_bt709_full};
use crate::gpu_convert::ColorSpaceMode;
use anyhow::{anyhow, Result};
use std::sync::{Arc, Once};
use windows::core::{Interface, GUID, VARIANT};
use windows::Win32::Foundation::RECT;
use windows::Win32::Graphics::Direct3D::{
    D3D11_SRV_DIMENSION_TEXTURE2D, D3D_DRIVER_TYPE_HARDWARE, D3D_DRIVER_TYPE_UNKNOWN,
    D3D_FEATURE_LEVEL_11_0,
};
use windows::Win32::Graphics::Direct3D11::{
    D3D11CreateDevice, ID3D11Device, ID3D11DeviceContext, ID3D11Multithread,
    ID3D11ShaderResourceView, ID3D11Texture2D, ID3D11VideoContext, ID3D11VideoContext1,
    ID3D11VideoDevice, ID3D11VideoProcessor, ID3D11VideoProcessorEnumerator,
    ID3D11VideoProcessorOutputView, D3D11_BIND_RENDER_TARGET, D3D11_BIND_SHADER_RESOURCE,
    D3D11_BOX, D3D11_CPU_ACCESS_READ, D3D11_CREATE_DEVICE_BGRA_SUPPORT,
    D3D11_CREATE_DEVICE_VIDEO_SUPPORT, D3D11_MAPPED_SUBRESOURCE, D3D11_MAP_READ,
    D3D11_SDK_VERSION, D3D11_SHADER_RESOURCE_VIEW_DESC, D3D11_SHADER_RESOURCE_VIEW_DESC_0,
    D3D11_TEX2D_SRV, D3D11_TEX2D_VPIV, D3D11_TEX2D_VPOV, D3D11_TEXTURE2D_DESC,
    D3D11_USAGE_DEFAULT, D3D11_USAGE_STAGING, D3D11_VIDEO_FRAME_FORMAT_PROGRESSIVE,
    D3D11_VIDEO_PROCESSOR_CONTENT_DESC, D3D11_VIDEO_PROCESSOR_INPUT_VIEW_DESC,
    D3D11_VIDEO_PROCESSOR_INPUT_VIEW_DESC_0, D3D11_VIDEO_PROCESSOR_OUTPUT_VIEW_DESC,
    D3D11_VIDEO_PROCESSOR_OUTPUT_VIEW_DESC_0, D3D11_VIDEO_PROCESSOR_STREAM,
    D3D11_VIDEO_USAGE_PLAYBACK_NORMAL, D3D11_VPIV_DIMENSION_TEXTURE2D,
    D3D11_VPOV_DIMENSION_TEXTURE2D,
};
use windows::Win32::Graphics::Dxgi::Common::{
    DXGI_COLOR_SPACE_RGB_FULL_G22_NONE_P709, DXGI_COLOR_SPACE_YCBCR_FULL_G22_LEFT_P709,
    DXGI_COLOR_SPACE_YCBCR_STUDIO_G22_LEFT_P601,
    DXGI_COLOR_SPACE_YCBCR_STUDIO_G22_LEFT_P709, DXGI_FORMAT_B8G8R8A8_UNORM,
    DXGI_FORMAT_NV12, DXGI_FORMAT_R8G8_UNORM, DXGI_FORMAT_R8_UNORM, DXGI_RATIONAL,
    DXGI_SAMPLE_DESC,
};
use windows::Win32::Graphics::Dxgi::{
    CreateDXGIFactory1, IDXGIAdapter1, IDXGIDevice, IDXGIFactory6, DXGI_ADAPTER_FLAG_SOFTWARE,
    DXGI_GPU_PREFERENCE_HIGH_PERFORMANCE,
};
use windows::Win32::Media::MediaFoundation::*;
use windows::Win32::System::Com::{CoInitializeEx, CoTaskMemFree, COINIT_MULTITHREADED};

// Standard Microsoft `codecapi.h` GUIDs
const CODECAPI_AV_LOW_LATENCY_MODE: GUID = GUID::from_u128(0x9c27891a_ed7a_40e1_88e8_b22727a024ee);
const CODECAPI_AV_ENC_MPV_DEFAULT_B_PICTURE_COUNT: GUID =
    GUID::from_u128(0x8d390aac_dc5c_4200_b57f_814d04babab2);
const CODECAPI_AV_ENC_MPV_GOP_SIZE: GUID = GUID::from_u128(0x95f31b26_95a4_41aa_9303_246a7fc6eef1);
const CODECAPI_AV_ENC_VIDEO_FORCE_KEY_FRAME: GUID =
    GUID::from_u128(0x398c1b98_8353_475a_9ef2_8f265d260345);
const CODECAPI_AV_ENC_COMMON_MEAN_BITRATE: GUID =
    GUID::from_u128(0xf7222374_2144_4815_b550_a37f8e12ee52);
const CODECAPI_AV_ENC_COMMON_MAX_BITRATE: GUID =
    GUID::from_u128(0x9651eae4_39b9_4ebf_85ef_d7f444ec7465);
const CODECAPI_AV_ENC_COMMON_BUFFER_SIZE: GUID =
    GUID::from_u128(0x0db96574_b6a4_4c8b_8106_3773de0310cd);
const CODECAPI_AV_ENC_COMMON_RATE_CONTROL_MODE: GUID =
    GUID::from_u128(0x1c0608e9_370c_4710_8a58_cb6181c42423);
const CODECAPI_AV_ENC_COMMON_QUALITY_VS_SPEED: GUID =
    GUID::from_u128(0x98332df8_03cd_476b_89fa_3f9e442dec9f);
const CODECAPI_AV_ENC_COMMON_QUALITY: GUID =
    GUID::from_u128(0xfcbf57a3_7ea5_4b0c_9644_69b40c39c391);
const CODECAPI_AV_ENC_H264_CABAC_ENABLE: GUID =
    GUID::from_u128(0xee6cad62_d305_4248_a50e_e1b255f7caf8);

// IMFMediaEventGenerator event types for Async Hardware MFTs (mfobjects.h: METransformUnknown=600)
const ME_TRANSFORM_NEED_INPUT: u32 = METransformNeedInput.0 as u32; // 601
const ME_TRANSFORM_HAVE_OUTPUT: u32 = METransformHaveOutput.0 as u32; // 602
const MF_E_NO_EVENTS_AVAILABLE_HR: windows::core::HRESULT =
    windows::core::HRESULT(0xC00D3E80u32 as i32);

static MF_INIT: Once = Once::new();

pub fn ensure_mf_started() -> Result<()> {
    let mut err: Option<String> = None;
    MF_INIT.call_once(|| unsafe {
        let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
        if let Err(e) = MFStartup(MF_VERSION, MFSTARTUP_NOSOCKET) {
            err = Some(format!("MFStartup failed: {e}"));
        }
    });
    if let Some(e) = err {
        return Err(anyhow!(e));
    }
    Ok(())
}

fn pack_u64(hi: u32, lo: u32) -> u64 {
    ((hi as u64) << 32) | (lo as u64)
}

fn unpack_u64(v: u64) -> (u32, u32) {
    ((v >> 32) as u32, (v & 0xFFFF_FFFF) as u32)
}

/// Checks whether an Annex-B H.264 bitstream contains an IDR slice (NAL type 5).
pub fn is_h264_idr(annex_b: &[u8]) -> bool {
    let mut i = 0;
    while i + 4 <= annex_b.len() {
        let sc = if annex_b[i..].starts_with(&[0, 0, 0, 1]) {
            4
        } else if annex_b[i..].starts_with(&[0, 0, 1]) {
            3
        } else {
            i += 1;
            continue;
        };
        let nal_pos = i + sc;
        if nal_pos < annex_b.len() && (annex_b[nal_pos] & 0x1F) == 5 {
            return true;
        }
        i = nal_pos + 1;
    }
    false
}

/// Scans an Annex-B H.264 bitstream and updates cached SPS (NAL 7) / PPS (NAL 8).
/// Returns `(has_sps, has_pps, has_idr)`.
pub fn inspect_and_cache_h264_params(
    annex_b: &[u8],
    cached_sps: &mut Option<Vec<u8>>,
    cached_pps: &mut Option<Vec<u8>>,
) -> (bool, bool, bool) {
    let mut starts: Vec<(usize, usize)> = Vec::with_capacity(8);
    let mut i = 0;
    while i + 3 <= annex_b.len() {
        if i + 4 <= annex_b.len() && annex_b[i..i + 4] == [0, 0, 0, 1] {
            starts.push((i, i + 4));
            i += 4;
        } else if annex_b[i..i + 3] == [0, 0, 1] {
            starts.push((i, i + 3));
            i += 3;
        } else {
            i += 1;
        }
    }
    let mut has_sps = false;
    let mut has_pps = false;
    let mut has_idr = false;
    for idx in 0..starts.len() {
        let s = starts[idx].1;
        let e = if idx + 1 < starts.len() {
            starts[idx + 1].0
        } else {
            annex_b.len()
        };
        if s >= e {
            continue;
        }
        match annex_b[s] & 0x1F {
            7 => {
                has_sps = true;
                let nalu = &annex_b[s..e];
                if cached_sps.as_deref() != Some(nalu) {
                    *cached_sps = Some(nalu.to_vec());
                }
            }
            8 => {
                has_pps = true;
                let nalu = &annex_b[s..e];
                if cached_pps.as_deref() != Some(nalu) {
                    *cached_pps = Some(nalu.to_vec());
                }
            }
            5 => has_idr = true,
            _ => {}
        }
    }
    (has_sps, has_pps, has_idr)
}

/// Guarantees every IDR keyframe strictly starts with inline Annex-B `SPS + PPS` parameter sets
/// so mobile decoders (iOS VideoToolbox / Android MediaCodec) can initialize or recover
/// instantaneously even if frame #0 was dropped, AUD preceded SPS, or a reconfig occurred.
pub fn ensure_idr_has_sps_pps(
    bytes: Vec<u8>,
    keyframe: bool,
    cached_sps: &mut Option<Vec<u8>>,
    cached_pps: &mut Option<Vec<u8>>,
) -> (Vec<u8>, bool) {
    let mut starts: Vec<(usize, usize)> = Vec::with_capacity(8);
    let mut i = 0;
    while i + 3 <= bytes.len() {
        if i + 4 <= bytes.len() && bytes[i..i + 4] == [0, 0, 0, 1] {
            starts.push((i, i + 4));
            i += 4;
        } else if bytes[i..i + 3] == [0, 0, 1] {
            starts.push((i, i + 3));
            i += 3;
        } else {
            i += 1;
        }
    }
    let mut has_sps = false;
    let mut has_pps = false;
    let mut has_idr = false;
    let mut first_two_nals: [Option<u8>; 2] = [None, None];
    let mut nal_seq_idx = 0usize;
    for idx in 0..starts.len() {
        let s = starts[idx].1;
        let e = starts.get(idx + 1).map(|&(next, _)| next).unwrap_or(bytes.len());
        if s >= e {
            continue;
        }
        let nal_type = bytes[s] & 0x1F;
        if nal_seq_idx < 2 {
            first_two_nals[nal_seq_idx] = Some(nal_type);
            nal_seq_idx += 1;
        }
        match nal_type {
            7 => {
                has_sps = true;
                let nalu = &bytes[s..e];
                if cached_sps.as_deref() != Some(nalu) {
                    *cached_sps = Some(nalu.to_vec());
                }
            }
            8 => {
                has_pps = true;
                let nalu = &bytes[s..e];
                if cached_pps.as_deref() != Some(nalu) {
                    *cached_pps = Some(nalu.to_vec());
                }
            }
            5 => has_idr = true,
            _ => {}
        }
    }
    let is_kf = keyframe || has_idr;
    let already_starts_with_sps_pps =
        has_sps && has_pps && first_two_nals == [Some(7), Some(8)];
    if is_kf && !already_starts_with_sps_pps {
        if let (Some(sps), Some(pps)) = (cached_sps.as_ref(), cached_pps.as_ref()) {
            let mut patched = Vec::with_capacity(8 + sps.len() + pps.len() + bytes.len());
            patched.extend_from_slice(&[0, 0, 0, 1]);
            patched.extend_from_slice(sps);
            patched.extend_from_slice(&[0, 0, 0, 1]);
            patched.extend_from_slice(pps);
            if !has_sps && !has_pps {
                patched.extend_from_slice(&bytes);
            } else {
                for idx in 0..starts.len() {
                    let (pos, s) = starts[idx];
                    let e = starts.get(idx + 1).map(|&(next, _)| next).unwrap_or(bytes.len());
                    if s < e {
                        let nal_type = bytes[s] & 0x1F;
                        if nal_type == 7 || nal_type == 8 {
                            continue;
                        }
                    }
                    patched.extend_from_slice(&bytes[pos..e]);
                }
            }
            return (patched, true);
        }
    }
    (bytes, is_kf)
}

fn try_set_codec_bool(mft: &IMFTransform, api: &GUID, val: bool) {
    if let Ok(codec_api) = mft.cast::<ICodecAPI>() {
        let v = VARIANT::from(val);
        unsafe {
            let _ = codec_api.SetValue(api, &v);
        }
    }
}

fn try_set_codec_u32(mft: &IMFTransform, api: &GUID, val: u32) -> bool {
    if let Ok(codec_api) = mft.cast::<ICodecAPI>() {
        let v = VARIANT::from(val);
        unsafe { codec_api.SetValue(api, &v).is_ok() }
    } else {
        false
    }
}

fn device_vendor_tag(dev: &ID3D11Device) -> Option<&'static str> {
    unsafe {
        let dxgi: IDXGIDevice = dev.cast().ok()?;
        let adapter = dxgi.GetAdapter().ok()?;
        let desc = adapter.GetDesc().ok()?;
        match desc.VendorId {
            0x10DE => Some("nvidia"),
            0x1002 | 0x1022 => Some("amd"),
            0x8086 => Some("intel"),
            _ => None,
        }
    }
}

fn mft_vendor_tag(name: &str) -> Option<&'static str> {
    let lower = name.to_ascii_lowercase();
    if lower.contains("nvidia") || lower.contains("nvenc") {
        Some("nvidia")
    } else if lower.contains("amd") || lower.contains("radeon") || lower.contains("amf") {
        Some("amd")
    } else if lower.contains("intel") || lower.contains("qsv") || lower.contains("quick sync") {
        Some("intel")
    } else {
        None
    }
}

/// Enumerates MFT activations matching `category`, `flags`, `in_sub`, `out_sub` without
/// activating them yet, so callers can prioritize same-adapter hardware encoders lazily.
unsafe fn enumerate_mft_activations(
    category: GUID,
    flags: MFT_ENUM_FLAG,
    in_sub: Option<GUID>,
    out_sub: Option<GUID>,
) -> Vec<(IMFActivate, String)> {
    let in_info = in_sub.map(|s| MFT_REGISTER_TYPE_INFO {
        guidMajorType: MFMediaType_Video,
        guidSubtype: s,
    });
    let out_info = out_sub.map(|s| MFT_REGISTER_TYPE_INFO {
        guidMajorType: MFMediaType_Video,
        guidSubtype: s,
    });
    let mut raw_ptr: *mut Option<IMFActivate> = std::ptr::null_mut();
    let mut count: u32 = 0;
    if MFTEnumEx(
        category,
        flags,
        in_info.as_ref().map(|r| r as *const _),
        out_info.as_ref().map(|r| r as *const _),
        &mut raw_ptr,
        &mut count,
    )
    .is_err()
        || raw_ptr.is_null()
        || count == 0
    {
        return Vec::new();
    }

    let slice = std::slice::from_raw_parts(raw_ptr, count as usize);
    let mut out = Vec::with_capacity(count as usize);
    for item in slice {
        let Some(act) = item else { continue };
        let mut pw = windows::core::PWSTR::null();
        let mut pw_len = 0u32;
        let name = if act
            .GetAllocatedString(&MFT_FRIENDLY_NAME_Attribute, &mut pw, &mut pw_len)
            .is_ok()
            && !pw.is_null()
        {
            let s = pw.to_string().unwrap_or_else(|_| "Unknown MFT".into());
            CoTaskMemFree(Some(pw.0 as *const _));
            s
        } else {
            "Unknown MFT".into()
        };

        out.push((act.clone(), name));
    }
    // Drop COM references in array before freeing the outer CoTaskMem array
    for i in 0..count as usize {
        std::ptr::drop_in_place(raw_ptr.add(i));
    }
    CoTaskMemFree(Some(raw_ptr as *const _));
    out
}

/// Activates an MFT matching `category`, `flags`, `in_sub`, `out_sub`.
/// Returns `(mft, friendly_name, is_async)`.
/// Lightweight OS capability probe used by `codec::probe_supported_hw_*` (0 MFT activation cost).
pub(crate) fn has_mft_for_codec(
    category: GUID,
    flags: MFT_ENUM_FLAG,
    in_sub: Option<GUID>,
    out_sub: Option<GUID>,
) -> bool {
    unsafe { !enumerate_mft_activations(category, flags, in_sub, out_sub).is_empty() }
}

unsafe fn find_and_activate_mft(
    category: GUID,
    flags: MFT_ENUM_FLAG,
    in_sub: Option<GUID>,
    out_sub: Option<GUID>,
) -> impl Iterator<Item = (IMFTransform, String, bool)> {
    // Keep activation lazy: selecting one encoder must not initialize every GPU codec.
    enumerate_mft_activations(category, flags, in_sub, out_sub)
        .into_iter()
        .filter_map(activate_mft)
}

fn activate_mft((act, name): (IMFActivate, String)) -> Option<(IMFTransform, String, bool)> {
    unsafe {
        let started = std::time::Instant::now();
        let mft = match act.ActivateObject::<IMFTransform>() {
            Ok(mft) => mft,
            Err(error) => {
                tracing::debug!(encoder = %name, %error, "MFT activation failed");
                return None;
            }
        };
        let mut is_async = false;
        if let Ok(attrs) = mft.GetAttributes() {
            is_async = attrs.GetUINT32(&MF_TRANSFORM_ASYNC).unwrap_or(0) != 0;
            if is_async {
                let _ = attrs.SetUINT32(&MF_TRANSFORM_ASYNC_UNLOCK, 1);
            }
        }
        tracing::info!(encoder = %name, activation_ms = started.elapsed().as_secs_f64() * 1000.0, "MFT candidate activated");
        Some((mft, name, is_async))
    }
}

pub struct EncodedPacket {
    pub data: Vec<u8>,
    pub keyframe: bool,
    /// Node B3：编码输入时间戳（NVENC `inputTimeStamp`，非 NVENC 路径为 `0`）。
    pub encode_timestamp: u64,
}

/// Low-latency Windows Media Foundation Video Encoder (H.264 / HEVC / AV1: Hardware NVENC/AMF/QSV -> Software fallback).
pub struct MfH264Encoder {
    mft: IMFTransform,
    event_gen: Option<IMFMediaEventGenerator>,
    _d3d_device: Option<ID3D11Device>,
    _dxgi_manager: Option<IMFDXGIDeviceManager>,
    waiter: crate::timer::HiResWaiter,
    pending_need_input: usize,
    pub codec: VideoCodecKind,
    pub name: String,
    pub is_hardware: bool,
    /// True when the MFT is bound to the caller's `ID3D11Device` via `IMFDXGIDeviceManager`
    /// and can consume NV12 `ID3D11Texture2D` surfaces directly with zero CPU readback.
    pub d3d11_zero_copy: bool,
    pub width: u32,
    pub height: u32,
    pub fps: u32,
    sample_duration_100ns: i64,
    frame_index: i64,
    nv12_buf: Vec<u8>,
    out_buf_size: u32,
    mft_provides_samples: bool,
    cached_vps: Option<Vec<u8>>,
    cached_sps: Option<Vec<u8>>,
    cached_pps: Option<Vec<u8>>,
    /// Set once the async MFT has shown it only emits frame N after frame N+1 is fed.
    output_lags_input: bool,
    missed_own_output: u32,
}

/// Upper bound for waiting on the just-fed frame's output (covers a 4K IDR on NVENC/AMF/QSV).
const OWN_OUTPUT_WAIT_MS: u64 = 12;

impl MfH264Encoder {
    pub fn new(
        width: u32,
        height: u32,
        fps: u32,
        bitrate_kbps: u32,
        prefer_hardware: bool,
    ) -> Result<Self> {
        Self::new_with_device_opts(width, height, fps, bitrate_kbps, prefer_hardware, None, true)
    }

    /// Opens an H.264 encoder, optionally sharing `shared_d3d11` (typically the DXGI capture
    /// device) so same-adapter hardware MFTs (NVENC / AMD AMF / Intel QSV) encode directly from
    /// VRAM NV12 textures with zero CPU copies. Cross-adapter hardware MFTs and software MFTs
    /// remain automatic fallbacks.
    pub fn new_with_device(
        width: u32,
        height: u32,
        fps: u32,
        bitrate_kbps: u32,
        prefer_hardware: bool,
        shared_d3d11: Option<&ID3D11Device>,
    ) -> Result<Self> {
        Self::new_with_device_opts(
            width,
            height,
            fps,
            bitrate_kbps,
            prefer_hardware,
            shared_d3d11,
            true,
        )
    }

    /// Opens an H.264 encoder with explicit control over whether software MFT fallback is allowed.
    /// Live FPS/resolution reconfigs pass `allow_software_fallback = false` while a hardware
    /// encoder is already active so an unsupported high FPS (e.g. 4K@144fps) steps down in FPS
    /// on GPU instead of silently falling back to a 20fps CPU software encoder!
    pub fn new_with_device_opts(
        width: u32,
        height: u32,
        fps: u32,
        bitrate_kbps: u32,
        prefer_hardware: bool,
        shared_d3d11: Option<&ID3D11Device>,
        allow_software_fallback: bool,
    ) -> Result<Self> {
        Self::new_for_codec_opts(
            VideoCodecKind::H264,
            width,
            height,
            fps,
            bitrate_kbps,
            prefer_hardware,
            shared_d3d11,
            allow_software_fallback,
        )
    }

    /// Phase 3A.2: Opens a hardware/software MF video encoder for `codec` (`H.264` / `HEVC` / `AV1`).
    pub fn new_for_codec(
        codec: VideoCodecKind,
        width: u32,
        height: u32,
        fps: u32,
        bitrate_kbps: u32,
        prefer_hardware: bool,
        shared_d3d11: Option<&ID3D11Device>,
    ) -> Result<Self> {
        Self::new_for_codec_opts(
            codec,
            width,
            height,
            fps,
            bitrate_kbps,
            prefer_hardware,
            shared_d3d11,
            codec == VideoCodecKind::H264,
        )
    }

    #[allow(clippy::too_many_arguments)]
    pub fn new_for_codec_opts(
        codec: VideoCodecKind,
        width: u32,
        height: u32,
        fps: u32,
        bitrate_kbps: u32,
        prefer_hardware: bool,
        shared_d3d11: Option<&ID3D11Device>,
        allow_software_fallback: bool,
    ) -> Result<Self> {
        ensure_mf_started()?;
        let (w, h) = align_even(width, height);
        let fps = fps.clamp(5, 144);
        let bitrate_bps = bitrate_kbps.clamp(400, 100_000) * 1000;
        let shared_vendor = shared_d3d11.and_then(device_vendor_tag);
        let out_subtype = codec.mf_subtype();

        unsafe {
            let mut hw_acts = if prefer_hardware {
                enumerate_mft_activations(
                    MFT_CATEGORY_VIDEO_ENCODER,
                    MFT_ENUM_FLAG_HARDWARE | MFT_ENUM_FLAG_ASYNCMFT | MFT_ENUM_FLAG_SORTANDFILTER,
                    Some(MFVideoFormat_NV12),
                    Some(out_subtype),
                )
            } else {
                Vec::new()
            };
            // Prioritize hardware MFTs matching the capture adapter vendor so zero-copy VRAM
            // encoding is chosen first on hybrid-GPU laptops (e.g. AMD iGPU display + AMF).
            if let Some(sv) = shared_vendor {
                hw_acts.sort_by_key(|(_, name)| usize::from(mft_vendor_tag(name) != Some(sv)));
            }
            let hardware = hw_acts
                .into_iter()
                .filter_map(activate_mft)
                .map(|(mft, name, is_async)| (mft, name, is_async, true));
            // Do not even enumerate software until every hardware candidate has failed (and only if allowed).
            let software = std::iter::once_with(move || {
                if !allow_software_fallback && prefer_hardware {
                    return Vec::new();
                }
                find_and_activate_mft(
                    MFT_CATEGORY_VIDEO_ENCODER,
                    MFT_ENUM_FLAG_SYNCMFT | MFT_ENUM_FLAG_LOCALMFT | MFT_ENUM_FLAG_SORTANDFILTER,
                    Some(MFVideoFormat_NV12),
                    Some(out_subtype),
                )
                .collect()
            })
            .flatten()
            .map(|(mft, name, is_async)| (mft, name, is_async, false));
            let candidates = hardware.chain(software);

            let mut last_err = format!("no {} Media Foundation encoder MFT found", codec.label());
            for (mft, name, is_async, is_hw) in candidates {
                let can_share_dev = is_hw
                    && shared_d3d11.is_some()
                    && match (shared_vendor, mft_vendor_tag(&name)) {
                        (Some(sv), Some(mv)) => sv == mv,
                        _ => true,
                    };
                let attach_dev = if can_share_dev { shared_d3d11 } else { None };
                match Self::configure_mft(
                    codec,
                    mft,
                    name.clone(),
                    is_async,
                    is_hw,
                    w,
                    h,
                    fps,
                    bitrate_bps,
                    attach_dev,
                ) {
                    Ok(enc) => {
                        tracing::info!(
                            codec = codec.label(),
                            encoder = %enc.name,
                            hardware = enc.is_hardware,
                            zero_copy = enc.d3d11_zero_copy,
                            async_mft = enc.event_gen.is_some(),
                            width = enc.width,
                            height = enc.height,
                            fps = enc.fps,
                            bitrate_kbps,
                            "Windows Media Foundation Video Encoder ready"
                        );
                        return Ok(enc);
                    }
                    Err(e) => {
                        tracing::debug!(codec = codec.label(), encoder = %name, error = %e, "Skipping encoder MFT");
                        last_err = format!("{name}: {e}");
                    }
                }
            }
            Err(anyhow!(
                "failed to initialize any {} encoder: {last_err}",
                codec.label()
            ))
        }
    }

    pub(crate) fn mf_quality_tuning_for_bitrate(bitrate_bps: u32) -> (u32, u32, u32) {
        let qvs = if bitrate_bps >= 50_000_000 {
            48
        } else if bitrate_bps >= 34_000_000 {
            45
        } else if bitrate_bps >= 20_000_000 {
            42
        } else if bitrate_bps >= 11_000_000 {
            40
        } else {
            28
        };
        let quality_level = if bitrate_bps >= 50_000_000 {
            95
        } else if bitrate_bps >= 34_000_000 {
            92
        } else if bitrate_bps >= 20_000_000 {
            88
        } else if bitrate_bps >= 11_000_000 {
            84
        } else {
            68
        };
        let rc_mode = if bitrate_bps >= 11_000_000 { 1 } else { 0 };
        (qvs, quality_level, rc_mode)
    }

    #[allow(clippy::too_many_arguments)]
    unsafe fn configure_mft(
        codec: VideoCodecKind,
        mft: IMFTransform,
        name: String,
        is_async: bool,
        is_hardware: bool,
        w: u32,
        h: u32,
        fps: u32,
        bitrate_bps: u32,
        shared_d3d11: Option<&ID3D11Device>,
    ) -> Result<Self> {
        let configure_started = std::time::Instant::now();
        let waiter = crate::timer::HiResWaiter::new();
        let event_gen = if is_async {
            Some(mft.cast::<IMFMediaEventGenerator>()?)
        } else {
            None
        };

        // Attach a D3D11 DXGI Device Manager for D3D11-aware Hardware MFTs (NVIDIA NVENC / AMD AMF / Intel QSV).
        // When `shared_d3d11` matches the MFT adapter, bind it directly for zero-copy VRAM encoding!
        let mut d3d_device_keep: Option<ID3D11Device> = None;
        let mut dxgi_mgr_keep: Option<IMFDXGIDeviceManager> = None;
        let mut d3d11_zero_copy = false;
        if is_hardware {
            let d3d11_aware = mft
                .GetAttributes()
                .ok()
                .and_then(|a| a.GetUINT32(&MF_SA_D3D11_AWARE).ok())
                .unwrap_or(0)
                != 0;
            if d3d11_aware {
                let mut try_attach = |d: ID3D11Device, is_shared: bool| -> bool {
                    if let Ok(mt) = d.cast::<ID3D11Multithread>() {
                        let _ = mt.SetMultithreadProtected(true);
                    }
                    let mut reset_token = 0u32;
                    let mut mgr: Option<IMFDXGIDeviceManager> = None;
                    if MFCreateDXGIDeviceManager(&mut reset_token, &mut mgr).is_ok() {
                        if let Some(m) = mgr {
                            if m.ResetDevice(&d, reset_token).is_ok() {
                                let ptr = m.as_raw() as usize;
                                let r = mft.ProcessMessage(MFT_MESSAGE_SET_D3D_MANAGER, ptr);
                                tracing::debug!(encoder = %name, shared = is_shared, result = ?r, "MFT SET_D3D_MANAGER");
                                if r.is_ok() {
                                    d3d_device_keep = Some(d);
                                    dxgi_mgr_keep = Some(m);
                                    d3d11_zero_copy = is_shared;
                                    return true;
                                }
                            }
                        }
                    }
                    false
                };

                let attached_shared = shared_d3d11
                    .map(|sd| try_attach(sd.clone(), true))
                    .unwrap_or(false);
                if !attached_shared {
                    let mut dev: Option<ID3D11Device> = None;
                    let levels = [D3D_FEATURE_LEVEL_11_0];
                    let flags =
                        D3D11_CREATE_DEVICE_VIDEO_SUPPORT | D3D11_CREATE_DEVICE_BGRA_SUPPORT;
                    if D3D11CreateDevice(
                        None,
                        D3D_DRIVER_TYPE_HARDWARE,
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
                            let _ = try_attach(d, false);
                        }
                    }
                }
            }
        }

        let device_ready_ms = configure_started.elapsed().as_secs_f64() * 1000.0;

        // 0. Set low-latency & zero-B-frame BEFORE media types (required by MS H264 MFT, QSV, AMF & NVENC).
        // Use High/Main profile with CABAC enabled (+25-35% sharper desktop text at identical bitrate!)
        // while strictly enforcing `B_PICTURE_COUNT = 0` + `AV_LOW_LATENCY_MODE = true` so iOS VideoToolbox,
        // Android MediaCodec, and Windows DXVA all decode with 0-frame reorder delay!
        let gop_size = (fps * 4).clamp(120, 300);
        let max_bitrate_bps = ((bitrate_bps as u64) * 5 / 4).min(110_000_000) as u32;
        let vbv_bytes = (bitrate_bps / 4).clamp(128_000, 8_000_000);
        if let Ok(attrs) = mft.GetAttributes() {
            let _ = attrs.SetUINT32(&CODECAPI_AV_LOW_LATENCY_MODE, 1);
        }
        try_set_codec_bool(&mft, &CODECAPI_AV_LOW_LATENCY_MODE, true);
        try_set_codec_u32(&mft, &CODECAPI_AV_ENC_MPV_DEFAULT_B_PICTURE_COUNT, 0);
        try_set_codec_u32(&mft, &CODECAPI_AV_ENC_MPV_GOP_SIZE, gop_size);
        let (qvs, quality_level, rc_mode) = Self::mf_quality_tuning_for_bitrate(bitrate_bps);
        // Windows SDK `codecapi.h`: 0=CBR, 1=PeakConstrainedVBR, 2=UnconstrainedVBR, 3=Quality, 4=LowDelayVBR.
        // HD and above (>=11M) use PeakConstrainedVBR (1), while Smooth (<11M) uses CBR (0).
        try_set_codec_u32(&mft, &CODECAPI_AV_ENC_COMMON_RATE_CONTROL_MODE, rc_mode);
        try_set_codec_u32(&mft, &CODECAPI_AV_ENC_COMMON_QUALITY_VS_SPEED, qvs);
        try_set_codec_u32(&mft, &CODECAPI_AV_ENC_COMMON_QUALITY, quality_level);
        if codec == VideoCodecKind::H264 {
            try_set_codec_bool(&mft, &CODECAPI_AV_ENC_H264_CABAC_ENABLE, true);
        }
        try_set_codec_u32(&mft, &CODECAPI_AV_ENC_COMMON_MEAN_BITRATE, bitrate_bps);
        try_set_codec_u32(&mft, &CODECAPI_AV_ENC_COMMON_MAX_BITRATE, max_bitrate_bps);
        try_set_codec_u32(&mft, &CODECAPI_AV_ENC_COMMON_BUFFER_SIZE, vbv_bytes);

        let controls_ready_ms = configure_started.elapsed().as_secs_f64() * 1000.0;

        // 1. Set OUTPUT type (`H.264` / `HEVC` / `AV1`) with BT.709 Studio VUI metadata (R11).
        let out_subtype = codec.mf_subtype();
        let profiles: &[Option<u32>] = match codec {
            VideoCodecKind::H264 => &[
                Some(eAVEncH264VProfile_High.0 as u32),
                Some(eAVEncH264VProfile_Main.0 as u32),
                Some(eAVEncH264VProfile_Base.0 as u32),
            ],
            VideoCodecKind::Hevc => &[Some(1), None], // eAVEncH265VProfile_Main_420_8 = 1, else driver default
            VideoCodecKind::Av1 => &[None],
        };
        let mut set_out_err = None;
        for &profile in profiles {
            let out_type = MFCreateMediaType()?;
            out_type.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video)?;
            out_type.SetGUID(&MF_MT_SUBTYPE, &out_subtype)?;
            out_type.SetUINT32(&MF_MT_AVG_BITRATE, bitrate_bps)?;
            out_type.SetUINT32(&MF_MT_INTERLACE_MODE, MFVideoInterlace_Progressive.0 as u32)?;
            out_type.SetUINT64(&MF_MT_FRAME_SIZE, pack_u64(w, h))?;
            out_type.SetUINT64(&MF_MT_FRAME_RATE, pack_u64(fps, 1))?;
            out_type.SetUINT64(&MF_MT_PIXEL_ASPECT_RATIO, pack_u64(1, 1))?;
            let _ = out_type.SetUINT32(&MF_MT_YUV_MATRIX, MFVideoTransferMatrix_BT709.0 as u32);
            let _ = out_type.SetUINT32(&MF_MT_VIDEO_PRIMARIES, MFVideoPrimaries_BT709.0 as u32);
            let _ = out_type.SetUINT32(&MF_MT_TRANSFER_FUNCTION, MFVideoTransFunc_709.0 as u32);
            let _ = out_type.SetUINT32(&MF_MT_VIDEO_NOMINAL_RANGE, MFNominalRange_16_235.0 as u32);
            if let Some(p) = profile {
                let _ = out_type.SetUINT32(&MF_MT_MPEG2_PROFILE, p);
            }
            match mft.SetOutputType(0, &out_type, 0) {
                Ok(()) => {
                    set_out_err = None;
                    break;
                }
                Err(e) => set_out_err = Some(e),
            }
        }
        if let Some(e) = set_out_err {
            return Err(e.into());
        }

        // 2. Set INPUT type (NV12) second (with BT.709 Studio color metadata)
        let in_type = MFCreateMediaType()?;
        in_type.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video)?;
        in_type.SetGUID(&MF_MT_SUBTYPE, &MFVideoFormat_NV12)?;
        in_type.SetUINT32(&MF_MT_INTERLACE_MODE, MFVideoInterlace_Progressive.0 as u32)?;
        in_type.SetUINT64(&MF_MT_FRAME_SIZE, pack_u64(w, h))?;
        in_type.SetUINT64(&MF_MT_FRAME_RATE, pack_u64(fps, 1))?;
        in_type.SetUINT64(&MF_MT_PIXEL_ASPECT_RATIO, pack_u64(1, 1))?;
        let _ = in_type.SetUINT32(&MF_MT_YUV_MATRIX, MFVideoTransferMatrix_BT709.0 as u32);
        let _ = in_type.SetUINT32(&MF_MT_VIDEO_PRIMARIES, MFVideoPrimaries_BT709.0 as u32);
        let _ = in_type.SetUINT32(&MF_MT_TRANSFER_FUNCTION, MFVideoTransFunc_709.0 as u32);
        let _ = in_type.SetUINT32(&MF_MT_VIDEO_NOMINAL_RANGE, MFNominalRange_16_235.0 as u32);
        mft.SetInputType(0, &in_type, 0)?;

        let types_ready_ms = configure_started.elapsed().as_secs_f64() * 1000.0;

        // 3. Re-apply low-latency & sharpness knobs after media types for MFTs that reset on SetInputType
        if let Ok(attrs) = mft.GetAttributes() {
            let _ = attrs.SetUINT32(&CODECAPI_AV_LOW_LATENCY_MODE, 1);
        }
        try_set_codec_bool(&mft, &CODECAPI_AV_LOW_LATENCY_MODE, true);
        try_set_codec_u32(&mft, &CODECAPI_AV_ENC_MPV_DEFAULT_B_PICTURE_COUNT, 0);
        try_set_codec_u32(&mft, &CODECAPI_AV_ENC_MPV_GOP_SIZE, gop_size);
        try_set_codec_u32(&mft, &CODECAPI_AV_ENC_COMMON_RATE_CONTROL_MODE, rc_mode);
        try_set_codec_u32(&mft, &CODECAPI_AV_ENC_COMMON_QUALITY_VS_SPEED, qvs);
        try_set_codec_u32(&mft, &CODECAPI_AV_ENC_COMMON_QUALITY, quality_level);
        if codec == VideoCodecKind::H264 {
            try_set_codec_bool(&mft, &CODECAPI_AV_ENC_H264_CABAC_ENABLE, true);
        }
        try_set_codec_u32(&mft, &CODECAPI_AV_ENC_COMMON_MEAN_BITRATE, bitrate_bps);
        try_set_codec_u32(&mft, &CODECAPI_AV_ENC_COMMON_MAX_BITRATE, max_bitrate_bps);
        try_set_codec_u32(&mft, &CODECAPI_AV_ENC_COMMON_BUFFER_SIZE, vbv_bytes);

        let out_info = mft.GetOutputStreamInfo(0)?;
        let mft_provides_samples =
            (out_info.dwFlags & (MFT_OUTPUT_STREAM_PROVIDES_SAMPLES.0 as u32)) != 0
                || (out_info.dwFlags & (MFT_OUTPUT_STREAM_CAN_PROVIDE_SAMPLES.0 as u32)) != 0;
        let out_buf_size = out_info.cbSize.max(w * h);

        mft.ProcessMessage(MFT_MESSAGE_NOTIFY_BEGIN_STREAMING, 0)?;
        mft.ProcessMessage(MFT_MESSAGE_NOTIFY_START_OF_STREAM, 0)?;

        let streaming_ready_ms = configure_started.elapsed().as_secs_f64() * 1000.0;

        // Mandatory readiness probe for Async Hardware MFTs:
        // Verify that the hardware MFT actually posts ME_TRANSFORM_NEED_INPUT within 250ms.
        // If it stalls (e.g., locked desktop / driver TDR / unsupported mode), return Err so
        // MfH264Encoder::new immediately falls back to the next MFT instead of freezing on a black screen!
        let mut pending_need_input = 0usize;
        if let Some(ref ev_gen) = event_gen {
            let probe_start = std::time::Instant::now();
            let probe_deadline = probe_start + std::time::Duration::from_millis(250);
            loop {
                // Event floods must not bypass the startup deadline.
                if std::time::Instant::now() >= probe_deadline {
                    return Err(anyhow!("Async MFT '{}' readiness deadline exceeded", name));
                }
                match ev_gen.GetEvent(MEDIA_EVENT_GENERATOR_GET_EVENT_FLAGS(1)) {
                    Ok(ev) => {
                        let t = ev.GetType()?;
                        let st = ev.GetStatus().map(|h| h.0).unwrap_or(0);
                        tracing::debug!(encoder = %name, event = t, status = st, elapsed_ms = probe_start.elapsed().as_millis() as u64, "Async MFT startup event");
                        if t == ME_TRANSFORM_NEED_INPUT {
                            pending_need_input += 1;
                            break;
                        }
                    }
                    Err(e) if e.code() == MF_E_NO_EVENTS_AVAILABLE_HR => {
                        if std::time::Instant::now() >= probe_deadline {
                            return Err(anyhow!(
                                "Async MFT '{}' did not post initial ME_TRANSFORM_NEED_INPUT within 250ms",
                                name
                            ));
                        }
                        waiter.sleep_for(std::time::Duration::from_millis(1));
                    }
                    Err(e) => return Err(anyhow!("Async MFT startup GetEvent failed: {e}")),
                }
            }
        }

        tracing::info!(encoder = %name, zero_copy = d3d11_zero_copy, device_ready_ms, controls_ready_ms,
            types_ready_ms, streaming_ready_ms,
            configured_ms = configure_started.elapsed().as_secs_f64() * 1000.0,
            "MFT configuration timing (cumulative)");

        Ok(Self {
            mft,
            event_gen,
            _d3d_device: d3d_device_keep,
            _dxgi_manager: dxgi_mgr_keep,
            waiter,
            pending_need_input,
            codec,
            name,
            is_hardware,
            d3d11_zero_copy,
            width: w,
            height: h,
            fps,
            sample_duration_100ns: 10_000_000 / i64::from(fps),
            frame_index: 0,
            nv12_buf: Vec::with_capacity(if d3d11_zero_copy {
                0
            } else {
                (w * h * 3 / 2) as usize
            }),
            out_buf_size,
            mft_provides_samples,
            cached_vps: None,
            cached_sps: None,
            cached_pps: None,
            output_lags_input: false,
            missed_own_output: 0,
        })
    }

    /// Dynamically updates target bitrate + max peak bitrate + VBV without restarting the encoder.
    /// Returns `true` if the MFT accepted the live mean-bitrate update, or `false` if the driver
    /// rejected/ignored runtime `ICodecAPI` updates (caller may smoothly rebuild the encoder).
    pub fn set_bitrate_kbps(&self, bitrate_kbps: u32) -> bool {
        let bps = bitrate_kbps.clamp(400, 100_000) * 1000;
        let max_bps = ((bps as u64) * 5 / 4).min(110_000_000) as u32;
        let vbv_bytes = (bps / 4).clamp(160_000, 8_000_000);
        let accepted = try_set_codec_u32(&self.mft, &CODECAPI_AV_ENC_COMMON_MEAN_BITRATE, bps);
        let _ = try_set_codec_u32(&self.mft, &CODECAPI_AV_ENC_COMMON_MAX_BITRATE, max_bps);
        let _ = try_set_codec_u32(&self.mft, &CODECAPI_AV_ENC_COMMON_BUFFER_SIZE, vbv_bytes);
        accepted
    }

    /// Disables D3D11 zero-copy surface mode (e.g. if a driver rejects DXGI surface buffers at runtime).
    pub fn disable_zero_copy(&mut self) {
        self.d3d11_zero_copy = false;
    }

    /// Encodes one BGRA desktop frame into 0 or more H.264 Annex-B packets.
    pub fn encode_bgra(
        &mut self,
        bgra: &[u8],
        src_w: u32,
        src_h: u32,
        src_stride: usize,
        force_idr: bool,
    ) -> Result<Vec<EncodedPacket>> {
        bgra_to_nv12(
            bgra,
            src_w,
            src_h,
            src_stride,
            self.width,
            self.height,
            &mut self.nv12_buf,
        );
        let sample = unsafe { Self::build_memory_sample(&self.nv12_buf)? };
        self.encode_sample(sample, force_idr)
    }

    /// Encodes a tightly-packed NV12 frame directly into a Media Foundation sample (single copy).
    pub fn encode_nv12_buffer(
        &mut self,
        nv12: &[u8],
        force_idr: bool,
    ) -> Result<Vec<EncodedPacket>> {
        anyhow::ensure!(
            nv12.len() == self.width as usize * self.height as usize * 3 / 2,
            "NV12 buffer length does not match encoder dimensions"
        );
        let sample = unsafe { Self::build_memory_sample(nv12)? };
        self.encode_sample(sample, force_idr)
    }

    /// Zero-copy VRAM encode: feeds an NV12 `ID3D11Texture2D` on the shared D3D11 device directly
    /// to the hardware H.264 MFT via `MFCreateDXGISurfaceBuffer` without touching CPU RAM.
    pub fn encode_d3d11_texture(
        &mut self,
        nv12_tex: &ID3D11Texture2D,
        force_idr: bool,
    ) -> Result<Vec<EncodedPacket>> {
        anyhow::ensure!(
            self.d3d11_zero_copy,
            "encoder '{}' is not bound to caller D3D11 device for zero-copy input",
            self.name
        );
        let sample = unsafe {
            let sample = MFCreateSample()?;
            let buf = MFCreateDXGISurfaceBuffer(&ID3D11Texture2D::IID, nv12_tex, 0, false)?;
            // Critical for AMD AMF & Intel QSV: set contiguous buffer length on DXGI surface buffers,
            // otherwise ProcessInput may treat the surface as 0 bytes!
            if let Ok(buf2d) = buf.cast::<IMF2DBuffer>() {
                if let Ok(len) = buf2d.GetContiguousLength() {
                    let _ = buf.SetCurrentLength(len);
                }
            }
            sample.AddBuffer(&buf)?;
            sample
        };
        self.encode_sample(sample, force_idr)
    }

    unsafe fn build_memory_sample(nv12: &[u8]) -> Result<IMFSample> {
        let sample = MFCreateSample()?;
        let mem_buf = MFCreateMemoryBuffer(nv12.len() as u32)?;
        let mut ptr = std::ptr::null_mut();
        mem_buf.Lock(&mut ptr, None, None)?;
        std::ptr::copy_nonoverlapping(nv12.as_ptr(), ptr, nv12.len());
        mem_buf.Unlock()?;
        mem_buf.SetCurrentLength(nv12.len() as u32)?;
        sample.AddBuffer(&mem_buf)?;
        Ok(sample)
    }

    fn encode_sample(&mut self, sample: IMFSample, force_idr: bool) -> Result<Vec<EncodedPacket>> {
        if force_idr {
            try_set_codec_u32(&self.mft, &CODECAPI_AV_ENC_VIDEO_FORCE_KEY_FRAME, 1);
        }
        unsafe {
            sample.SetSampleTime(self.frame_index * self.sample_duration_100ns)?;
            sample.SetSampleDuration(self.sample_duration_100ns)?;
            self.frame_index += 1;

            let mut packets = Vec::new();
            if let Some(ev_gen) = self.event_gen.clone() {
                // Async Hardware MFT (NVENC / AMF / QSV) strict token-accounted event loop:
                // Every ME_TRANSFORM_NEED_INPUT grants 1 ProcessInput token and MUST NEVER be discarded,
                // otherwise multi-stage hardware MFTs (e.g. NVIDIA NVENC) deadlock waiting for the next input!
                let mut fed = false;
                if self.pending_need_input > 0 {
                    self.mft.ProcessInput(0, &sample, 0)?;
                    self.pending_need_input -= 1;
                    fed = true;
                }
                if !fed {
                    let wait_deadline =
                        std::time::Instant::now() + std::time::Duration::from_millis(350);
                    loop {
                        match ev_gen.GetEvent(MEDIA_EVENT_GENERATOR_GET_EVENT_FLAGS(1)) {
                            Ok(ev) => {
                                let ev_type = ev.GetType()?;
                                if ev_type == ME_TRANSFORM_NEED_INPUT {
                                    self.mft.ProcessInput(0, &sample, 0)?;
                                    fed = true;
                                    break;
                                } else if ev_type == ME_TRANSFORM_HAVE_OUTPUT {
                                    if let Some(pkt) = self.pull_output_once()? {
                                        packets.push(pkt);
                                    }
                                } else {
                                    tracing::debug!(ev_type, encoder = %self.name, "Async MFT event while waiting for input");
                                }
                            }
                            Err(e) if e.code() == MF_E_NO_EVENTS_AVAILABLE_HR => {
                                if std::time::Instant::now() >= wait_deadline {
                                    return Err(anyhow!(
                                        "Async MFT '{}' timed out waiting for ME_TRANSFORM_NEED_INPUT",
                                        self.name
                                    ));
                                }
                                self.waiter
                                    .sleep_for(std::time::Duration::from_micros(500));
                            }
                            Err(e) => return Err(anyhow!("Async MFT GetEvent failed: {e}")),
                        }
                    }
                }
                if fed {
                    // NVENC/AMF post NEED_INPUT for the *next* frame before HAVE_OUTPUT for this one.
                    // Wait for this frame's own output using a 0.5ms high-resolution waitable timer
                    // so Windows 11 background-process timer throttling can NEVER inflate waits to 15.6ms!
                    let wait_for_own_output = !self.output_lags_input;
                    let started = std::time::Instant::now();
                    let deadline = started + std::time::Duration::from_millis(OWN_OUTPUT_WAIT_MS);
                    loop {
                        match ev_gen.GetEvent(MEDIA_EVENT_GENERATOR_GET_EVENT_FLAGS(1)) {
                            Ok(ev) => {
                                let ev_type = ev.GetType()?;
                                if ev_type == ME_TRANSFORM_HAVE_OUTPUT {
                                    if let Some(pkt) = self.pull_output_once()? {
                                        packets.push(pkt);
                                    }
                                } else if ev_type == ME_TRANSFORM_NEED_INPUT {
                                    self.pending_need_input += 1;
                                    if !wait_for_own_output {
                                        break;
                                    }
                                }
                            }
                            Err(e) if e.code() == MF_E_NO_EVENTS_AVAILABLE_HR => {
                                if !packets.is_empty() {
                                    break;
                                }
                                if !wait_for_own_output && self.pending_need_input > 0 {
                                    break;
                                }
                                if std::time::Instant::now() >= deadline {
                                    if wait_for_own_output && self.frame_index > 2 {
                                        self.missed_own_output += 1;
                                        if self.missed_own_output >= 3 {
                                            tracing::info!(encoder = %self.name, "Async MFT pipelines output one frame deep; using non-blocking drain");
                                            self.output_lags_input = true;
                                        }
                                    }
                                    break;
                                }
                                if started.elapsed() < std::time::Duration::from_micros(1200) {
                                    std::thread::yield_now();
                                } else {
                                    self.waiter
                                        .sleep_for(std::time::Duration::from_micros(250));
                                }
                            }
                            Err(e) => return Err(anyhow!("Async MFT GetEvent failed: {e}")),
                        }
                    }
                    if !packets.is_empty() {
                        self.missed_own_output = 0;
                    }
                }
            } else {
                // Sync MFT path
                self.mft.ProcessInput(0, &sample, 0)?;
                while let Some(pkt) = self.pull_output_once()? {
                    packets.push(pkt);
                }
            }
            Ok(packets)
        }
    }

    unsafe fn pull_output_once(&mut self) -> Result<Option<EncodedPacket>> {
        for _ in 0..4 {
            let mut out_sample = if self.mft_provides_samples {
                None
            } else {
                let s = MFCreateSample()?;
                let b = MFCreateMemoryBuffer(self.out_buf_size)?;
                s.AddBuffer(&b)?;
                Some(s)
            };
            let mut out_data = [MFT_OUTPUT_DATA_BUFFER {
                dwStreamID: 0,
                pSample: std::mem::ManuallyDrop::new(out_sample.take()),
                dwStatus: 0,
                pEvents: std::mem::ManuallyDrop::new(None),
            }];
            let mut status = 0u32;
            let res = self.mft.ProcessOutput(0, &mut out_data, &mut status);
            let sample_opt = std::mem::ManuallyDrop::take(&mut out_data[0].pSample);
            let _events = std::mem::ManuallyDrop::take(&mut out_data[0].pEvents);

            match res {
                Ok(()) => {
                    let Some(s) = sample_opt else {
                        return Ok(None);
                    };
                    let buf = s.ConvertToContiguousBuffer()?;
                    let mut ptr = std::ptr::null_mut();
                    let mut cur_len = 0u32;
                    buf.Lock(&mut ptr, None, Some(&mut cur_len))?;
                    let bytes = std::slice::from_raw_parts(ptr, cur_len as usize).to_vec();
                    buf.Unlock()?;
                    let raw_keyframe = s
                        .GetUINT32(&MFSampleExtension_CleanPoint)
                        .map(|v| v != 0)
                        .unwrap_or_else(|_| self.codec.is_keyframe(&bytes));
                    let (data, keyframe) = match self.codec {
                        VideoCodecKind::H264 => ensure_idr_has_sps_pps(
                            bytes,
                            raw_keyframe,
                            &mut self.cached_sps,
                            &mut self.cached_pps,
                        ),
                        VideoCodecKind::Hevc => ensure_hevc_idr_has_param_sets(
                            bytes,
                            raw_keyframe,
                            &mut self.cached_vps,
                            &mut self.cached_sps,
                            &mut self.cached_pps,
                        ),
                        VideoCodecKind::Av1 => {
                            let kf = raw_keyframe || self.codec.is_keyframe(&bytes);
                            (bytes, kf)
                        }
                    };
                    return Ok(Some(EncodedPacket {
                        data,
                        keyframe,
                        encode_timestamp: 0,
                    }));
                }
                Err(e) if e.code() == MF_E_TRANSFORM_NEED_MORE_INPUT => return Ok(None),
                Err(e) if e.code() == MF_E_TRANSFORM_STREAM_CHANGE => {
                    if let Ok(mt) = self.mft.GetOutputAvailableType(0, 0) {
                        let _ = self.mft.SetOutputType(0, &mt, 0);
                    }
                    let info = self.mft.GetOutputStreamInfo(0)?;
                    self.out_buf_size = info.cbSize.max(self.out_buf_size);
                    continue;
                }
                Err(e) => return Err(anyhow!("Encoder ProcessOutput failed: {e}")),
            }
        }
        Ok(None)
    }
}

pub struct DecodedFrame {
    pub width: u32,
    pub height: u32,
    pub bgra: Vec<u8>,
}

/// Thread-safe handle to a multithread-protected D3D11 device shared between
/// `MfH264Decoder` (DXVA/VideoProcessor) and the Direct2D 1.1 DXGI SwapChain renderer.
#[derive(Clone)]
pub struct SharedD3d11Device {
    device: ID3D11Device,
}

unsafe impl Send for SharedD3d11Device {}
unsafe impl Sync for SharedD3d11Device {}

impl SharedD3d11Device {
    pub fn from_device(device: ID3D11Device) -> Self {
        unsafe {
            if let Ok(mt) = device.cast::<ID3D11Multithread>() {
                let _ = mt.SetMultithreadProtected(true);
            }
        }
        Self { device }
    }

    pub fn device(&self) -> &ID3D11Device {
        &self.device
    }
}

/// Hardware GPU vendor identified via DXGI PCI VendorId (`0x10DE` / `0x1002` / `0x8086`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum GpuVendor {
    Nvidia,
    Amd,
    Intel,
    Other,
}

impl GpuVendor {
    pub fn from_vendor_id(vendor_id: u32) -> Self {
        match vendor_id {
            0x10DE => Self::Nvidia,
            0x1002 | 0x1022 => Self::Amd,
            0x8086 => Self::Intel,
            _ => Self::Other,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Nvidia => "NVIDIA",
            Self::Amd => "AMD",
            Self::Intel => "Intel",
            Self::Other => "GPU",
        }
    }
}

/// Inspects the DXGI adapter backing `dev` and returns `(GpuVendor, adapter_description)`.
pub fn detect_d3d11_gpu_vendor(dev: &ID3D11Device) -> (GpuVendor, String) {
    unsafe {
        let Ok(dxgi_dev) = dev.cast::<IDXGIDevice>() else {
            return (GpuVendor::Other, "Unknown GPU".to_string());
        };
        let Ok(adapter) = dxgi_dev.GetAdapter() else {
            return (GpuVendor::Other, "Unknown GPU".to_string());
        };
        let Ok(desc) = adapter.GetDesc() else {
            return (GpuVendor::Other, "Unknown GPU".to_string());
        };
        let end = desc
            .Description
            .iter()
            .position(|&c| c == 0)
            .unwrap_or(desc.Description.len());
        let name = String::from_utf16_lossy(&desc.Description[..end]);
        (GpuVendor::from_vendor_id(desc.VendorId), name)
    }
}

/// Creates a hardware D3D11 device with `VIDEO_SUPPORT | BGRA_SUPPORT` and
/// `ID3D11Multithread::SetMultithreadProtected(TRUE)`, strictly prioritizing the highest-performance
/// discrete GPU (`DXGI_GPU_PREFERENCE_HIGH_PERFORMANCE`) on Optimus / hybrid-GPU laptops so DXVA
/// 4:4:4 decode and client-side super-resolution run on the dGPU instead of the iGPU.
pub fn create_shared_video_d3d11_device() -> Result<SharedD3d11Device> {
    unsafe {
        let levels = [D3D_FEATURE_LEVEL_11_0];
        let flags = D3D11_CREATE_DEVICE_VIDEO_SUPPORT | D3D11_CREATE_DEVICE_BGRA_SUPPORT;
        if let Ok(factory6) = CreateDXGIFactory1::<IDXGIFactory6>() {
            for idx in 0..8u32 {
                let Ok(adapter) = factory6.EnumAdapterByGpuPreference::<IDXGIAdapter1>(
                    idx,
                    DXGI_GPU_PREFERENCE_HIGH_PERFORMANCE,
                ) else {
                    break;
                };
                let Ok(desc) = adapter.GetDesc1() else {
                    continue;
                };
                if (desc.Flags & DXGI_ADAPTER_FLAG_SOFTWARE.0 as u32) != 0 {
                    continue;
                }
                let mut dev = None;
                let mut ctx = None;
                if D3D11CreateDevice(
                    &adapter,
                    D3D_DRIVER_TYPE_UNKNOWN,
                    None,
                    flags,
                    Some(&levels),
                    D3D11_SDK_VERSION,
                    Some(&mut dev),
                    None,
                    Some(&mut ctx),
                )
                .is_ok()
                {
                    if let Some(d) = dev {
                        let (vendor, name) = detect_d3d11_gpu_vendor(&d);
                        tracing::info!(
                            vendor = vendor.label(),
                            adapter = %name,
                            vram_mb = desc.DedicatedVideoMemory / (1024 * 1024),
                            "Selected high-performance GPU (dGPU-first) for shared D3D11 video/render device"
                        );
                        return Ok(SharedD3d11Device::from_device(d));
                    }
                }
            }
        }
        let mut dev = None;
        let mut ctx = None;
        D3D11CreateDevice(
            None,
            D3D_DRIVER_TYPE_HARDWARE,
            None,
            flags,
            Some(&levels),
            D3D11_SDK_VERSION,
            Some(&mut dev),
            None,
            Some(&mut ctx),
        )?;
        let d = dev.ok_or_else(|| anyhow!("D3D11CreateDevice returned None"))?;
        Ok(SharedD3d11Device::from_device(d))
    }
}

/// Pixel format of a zero-copy decoded GPU VRAM surface.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum GpuSurfaceFormat {
    /// Own 3-slot `DXGI_FORMAT_NV12` SRV ring (`R8_UNORM` Y + `R8G8_UNORM` UV):
    /// saves 62.5% VRAM bandwidth vs BGRA and immediately releases the DXVA DPB texture! (R3)
    Nv12,
    /// Legacy fallback 3-slot `DXGI_FORMAT_B8G8R8A8_UNORM` VRAM ring (`ID3D11VideoProcessor`).
    Bgra,
}

/// Zero-copy decoded VRAM surface produced by DXVA -> 3-slot NV12 SRV ring (primary) or
/// 3-slot BGRA ring (legacy fallback).
/// Safe to pass across threads when created on a multithread-protected `SharedD3d11Device`.
#[derive(Clone)]
pub struct GpuDecodedSurface {
    pub width: u32,
    pub height: u32,
    pub format: GpuSurfaceFormat,
    /// Color flags from `0x11` header (e.g. `FLAG_BT709_FULL`).
    pub color_flags: u8,
    /// True when delivered over v2 (`0x11`) where BT.709 Studio is the default color baseline.
    pub protocol_v2: bool,
    _lease: Arc<()>,
    texture: ID3D11Texture2D,
    y_srv: Option<ID3D11ShaderResourceView>,
    uv_srv: Option<ID3D11ShaderResourceView>,
    bgra_srv: Option<ID3D11ShaderResourceView>,
}

unsafe impl Send for GpuDecodedSurface {}
unsafe impl Sync for GpuDecodedSurface {}

impl GpuDecodedSurface {
    pub fn texture(&self) -> &ID3D11Texture2D {
        &self.texture
    }

    pub fn is_nv12(&self) -> bool {
        self.format == GpuSurfaceFormat::Nv12
    }

    pub fn y_srv(&self) -> Option<&ID3D11ShaderResourceView> {
        self.y_srv.as_ref()
    }

    pub fn uv_srv(&self) -> Option<&ID3D11ShaderResourceView> {
        self.uv_srv.as_ref()
    }

    pub fn bgra_srv(&self) -> Option<&ID3D11ShaderResourceView> {
        self.bgra_srv.as_ref()
    }

    pub fn with_color_flags(mut self, color_flags: u8) -> Self {
        self.color_flags = color_flags;
        self
    }

    pub fn with_color_info(mut self, color_flags: u8, protocol_v2: bool) -> Self {
        self.color_flags = color_flags;
        self.protocol_v2 = protocol_v2;
        self
    }

    /// Stable COM pointer identity used to cache per-ring-slot GPU wrappers
    /// (zero per-frame COM object allocation!).
    pub fn raw_ptr(&self) -> usize {
        self.texture.as_raw() as usize
    }
}

struct Nv12SrvSlot {
    tex: ID3D11Texture2D,
    y_srv: ID3D11ShaderResourceView,
    uv_srv: ID3D11ShaderResourceView,
}

/// Own 3-slot NV12 SRV VRAM ring (R3):
/// Copies each decoded DXVA DPB subresource via `CopySubresourceRegion` into a shader-readable
/// NV12 texture (1.5 B/px vs 4 B/px BGRA = 62.5% less VRAM bandwidth) so the DXVA DPB sample
/// is released IMMEDIATELY and the dedicated presentation thread can sample Y + UV in a single shader pass!
struct GpuNv12Ring {
    ctx: ID3D11DeviceContext,
    slots: Vec<Nv12SrvSlot>,
    available: SurfaceSlots,
    dst_w: u32,
    dst_h: u32,
}

impl GpuNv12Ring {
    unsafe fn new(
        dev: &ID3D11Device,
        ctx: &ID3D11DeviceContext,
        dst_w: u32,
        dst_h: u32,
    ) -> Result<Self> {
        let w = (dst_w & !1).max(2);
        let h = (dst_h & !1).max(2);
        let td = D3D11_TEXTURE2D_DESC {
            Width: w,
            Height: h,
            MipLevels: 1,
            ArraySize: 1,
            Format: DXGI_FORMAT_NV12,
            SampleDesc: DXGI_SAMPLE_DESC {
                Count: 1,
                Quality: 0,
            },
            Usage: D3D11_USAGE_DEFAULT,
            BindFlags: D3D11_BIND_SHADER_RESOURCE.0 as u32,
            CPUAccessFlags: 0,
            MiscFlags: 0,
        };
        let y_srv_desc = D3D11_SHADER_RESOURCE_VIEW_DESC {
            Format: DXGI_FORMAT_R8_UNORM,
            ViewDimension: D3D11_SRV_DIMENSION_TEXTURE2D,
            Anonymous: D3D11_SHADER_RESOURCE_VIEW_DESC_0 {
                Texture2D: D3D11_TEX2D_SRV {
                    MostDetailedMip: 0,
                    MipLevels: 1,
                },
            },
        };
        let uv_srv_desc = D3D11_SHADER_RESOURCE_VIEW_DESC {
            Format: DXGI_FORMAT_R8G8_UNORM,
            ViewDimension: D3D11_SRV_DIMENSION_TEXTURE2D,
            Anonymous: D3D11_SHADER_RESOURCE_VIEW_DESC_0 {
                Texture2D: D3D11_TEX2D_SRV {
                    MostDetailedMip: 0,
                    MipLevels: 1,
                },
            },
        };

        let mut slots = Vec::with_capacity(GPU_DECODE_RING_SLOTS);
        for _ in 0..GPU_DECODE_RING_SLOTS {
            let mut tex = None;
            dev.CreateTexture2D(&td, None, Some(&mut tex))?;
            let tex = tex.ok_or_else(|| anyhow!("CreateTexture2D(NV12 SRV) returned None"))?;
            let mut y_srv = None;
            dev.CreateShaderResourceView(&tex, Some(&y_srv_desc), Some(&mut y_srv))?;
            let y_srv = y_srv.ok_or_else(|| anyhow!("CreateShaderResourceView(NV12 Y) returned None"))?;
            let mut uv_srv = None;
            dev.CreateShaderResourceView(&tex, Some(&uv_srv_desc), Some(&mut uv_srv))?;
            let uv_srv = uv_srv.ok_or_else(|| anyhow!("CreateShaderResourceView(NV12 UV) returned None"))?;
            slots.push(Nv12SrvSlot { tex, y_srv, uv_srv });
        }

        Ok(Self {
            ctx: ctx.clone(),
            slots,
            available: SurfaceSlots::default(),
            dst_w: w,
            dst_h: h,
        })
    }

    unsafe fn copy_from_dxva(
        &mut self,
        dxva_tex: &ID3D11Texture2D,
        subresource: u32,
    ) -> Option<GpuDecodedSurface> {
        let (slot_idx, lease) = self.available.acquire()?;
        let slot = &self.slots[slot_idx];
        let src_box = D3D11_BOX {
            left: 0,
            top: 0,
            front: 0,
            right: self.dst_w,
            bottom: self.dst_h,
            back: 1,
        };
        self.ctx.CopySubresourceRegion(
            &slot.tex,
            0,
            0,
            0,
            0,
            dxva_tex,
            subresource,
            Some(&src_box),
        );
        // Presentation is queued on this same immediate context.
        Some(GpuDecodedSurface {
            _lease: lease,
            width: self.dst_w,
            height: self.dst_h,
            format: GpuSurfaceFormat::Nv12,
            color_flags: 0,
            protocol_v2: false,
            texture: slot.tex.clone(),
            y_srv: Some(slot.y_srv.clone()),
            uv_srv: Some(slot.uv_srv.clone()),
            bgra_srv: None,
        })
    }
}

/// Output of `MfH264Decoder::decode_annex_b_zero_copy`:
/// prefers a zero-copy VRAM `GpuDecodedSurface` and transparently falls back to CPU `DecodedFrame`.
pub enum DecodedOutput {
    Gpu(GpuDecodedSurface),
    Cpu(DecodedFrame),
}

impl DecodedOutput {
    pub fn dimensions(&self) -> (u32, u32) {
        match self {
            Self::Gpu(g) => (g.width, g.height),
            Self::Cpu(c) => (c.width, c.height),
        }
    }
}

const GPU_DECODE_RING_SLOTS: usize = 3;

// An OS presenter can hold its current frame across multiple decode ticks.
// Permit reuse only after all clones of that frame have been released.
#[derive(Default)]
struct SurfaceSlots {
    leases: [Arc<()>; GPU_DECODE_RING_SLOTS],
    cursor: usize,
}

impl SurfaceSlots {
    fn acquire(&mut self) -> Option<(usize, Arc<()>)> {
        for _ in 0..self.leases.len() {
            let i = self.cursor;
            self.cursor = (i + 1) % self.leases.len();
            if Arc::get_mut(&mut self.leases[i]).is_some() {
                return Some((i, self.leases[i].clone()));
            }
        }
        None
    }
}

struct GpuNv12ToBgra {
    video_dev: ID3D11VideoDevice,
    video_ctx: ID3D11VideoContext,
    ctx: ID3D11DeviceContext,
    enumerator: ID3D11VideoProcessorEnumerator,
    processor: ID3D11VideoProcessor,
    /// 3-slot VRAM BGRA ring buffer (`RENDER_TARGET | SHADER_RESOURCE`) so the decoder never
    /// overwrites the texture currently sampled by the presenter thread!
    bgra_ring: Vec<(
        ID3D11Texture2D,
        ID3D11VideoProcessorOutputView,
        Option<ID3D11ShaderResourceView>,
    )>,
    available: SurfaceSlots,
    bgra_staging: Option<ID3D11Texture2D>,
    src_w: u32,
    src_h: u32,
    dst_w: u32,
    dst_h: u32,
}

impl GpuNv12ToBgra {
    unsafe fn new(
        dev: &ID3D11Device,
        ctx: &ID3D11DeviceContext,
        src_w: u32,
        src_h: u32,
        dst_w: u32,
        dst_h: u32,
        color: ColorSpaceMode,
    ) -> Result<Self> {
        let video_dev: ID3D11VideoDevice = dev.cast()?;
        let video_ctx: ID3D11VideoContext = ctx.cast()?;
        let content_desc = D3D11_VIDEO_PROCESSOR_CONTENT_DESC {
            InputFrameFormat: D3D11_VIDEO_FRAME_FORMAT_PROGRESSIVE,
            InputFrameRate: DXGI_RATIONAL {
                Numerator: 240,
                Denominator: 1,
            },
            InputWidth: src_w,
            InputHeight: src_h,
            OutputFrameRate: DXGI_RATIONAL {
                Numerator: 240,
                Denominator: 1,
            },
            OutputWidth: dst_w,
            OutputHeight: dst_h,
            Usage: D3D11_VIDEO_USAGE_PLAYBACK_NORMAL,
        };
        let enumerator = video_dev.CreateVideoProcessorEnumerator(&content_desc)?;
        let processor = video_dev.CreateVideoProcessor(&enumerator, 0)?;
        video_ctx.VideoProcessorSetStreamAutoProcessingMode(&processor, 0, false);

        if let Ok(vc1) = video_ctx.cast::<ID3D11VideoContext1>() {
            vc1.VideoProcessorSetStreamColorSpace1(
                &processor,
                0,
                match color {
                    ColorSpaceMode::Bt601Studio => DXGI_COLOR_SPACE_YCBCR_STUDIO_G22_LEFT_P601,
                    ColorSpaceMode::Bt709Studio => DXGI_COLOR_SPACE_YCBCR_STUDIO_G22_LEFT_P709,
                    ColorSpaceMode::Bt709Full => DXGI_COLOR_SPACE_YCBCR_FULL_G22_LEFT_P709,
                },
            );
            vc1.VideoProcessorSetOutputColorSpace1(
                &processor,
                DXGI_COLOR_SPACE_RGB_FULL_G22_NONE_P709,
            );
        } else {
            use windows::Win32::Graphics::Direct3D11::D3D11_VIDEO_PROCESSOR_COLOR_SPACE;
            let matrix = u32::from(color != ColorSpaceMode::Bt601Studio);
            let range = if color == ColorSpaceMode::Bt709Full { 2 } else { 1 };
            video_ctx.VideoProcessorSetStreamColorSpace(&processor, 0,
                &D3D11_VIDEO_PROCESSOR_COLOR_SPACE { _bitfield: (matrix << 2) | (range << 4) });
            video_ctx.VideoProcessorSetOutputColorSpace(&processor,
                &D3D11_VIDEO_PROCESSOR_COLOR_SPACE { _bitfield: 2 << 4 });
        }

        let rt_desc = D3D11_TEXTURE2D_DESC {
            Width: dst_w,
            Height: dst_h,
            MipLevels: 1,
            ArraySize: 1,
            Format: DXGI_FORMAT_B8G8R8A8_UNORM,
            SampleDesc: DXGI_SAMPLE_DESC {
                Count: 1,
                Quality: 0,
            },
            Usage: D3D11_USAGE_DEFAULT,
            BindFlags: (D3D11_BIND_RENDER_TARGET | D3D11_BIND_SHADER_RESOURCE).0 as u32,
            CPUAccessFlags: 0,
            MiscFlags: 0,
        };
        let out_view_desc = D3D11_VIDEO_PROCESSOR_OUTPUT_VIEW_DESC {
            ViewDimension: D3D11_VPOV_DIMENSION_TEXTURE2D,
            Anonymous: D3D11_VIDEO_PROCESSOR_OUTPUT_VIEW_DESC_0 {
                Texture2D: D3D11_TEX2D_VPOV { MipSlice: 0 },
            },
        };
        let mut bgra_ring = Vec::with_capacity(GPU_DECODE_RING_SLOTS);
        for _ in 0..GPU_DECODE_RING_SLOTS {
            let mut bgra_rt = None;
            dev.CreateTexture2D(&rt_desc, None, Some(&mut bgra_rt))?;
            let bgra_rt =
                bgra_rt.ok_or_else(|| anyhow!("CreateTexture2D(BGRA RT) returned None"))?;
            let mut bgra_rt_view = None;
            video_dev.CreateVideoProcessorOutputView(
                &bgra_rt,
                &enumerator,
                &out_view_desc,
                Some(&mut bgra_rt_view),
            )?;
            let bgra_rt_view = bgra_rt_view
                .ok_or_else(|| anyhow!("CreateVideoProcessorOutputView returned None"))?;
            let mut bgra_srv = None;
            let _ = dev.CreateShaderResourceView(&bgra_rt, None, Some(&mut bgra_srv));
            bgra_ring.push((bgra_rt, bgra_rt_view, bgra_srv));
        }

        Ok(Self {
            video_dev,
            video_ctx,
            ctx: ctx.clone(),
            enumerator,
            processor,
            bgra_ring,
            available: SurfaceSlots::default(),
            bgra_staging: None,
            src_w,
            src_h,
            dst_w,
            dst_h,
        })
    }

    /// Pure VRAM NV12 -> BGRA VideoProcessorBlt into the next ring-buffer texture slot.
    /// Zero `CopyResource`, zero `Map(MAP_READ)`, zero CPU memcpy!
    unsafe fn convert_nv12_surface_to_vram(
        &mut self,
        nv12_tex: &ID3D11Texture2D,
        subresource: u32,
    ) -> Result<(ID3D11Texture2D, Option<ID3D11ShaderResourceView>, Arc<()>)> {
        let in_desc = D3D11_VIDEO_PROCESSOR_INPUT_VIEW_DESC {
            FourCC: 0,
            ViewDimension: D3D11_VPIV_DIMENSION_TEXTURE2D,
            Anonymous: D3D11_VIDEO_PROCESSOR_INPUT_VIEW_DESC_0 {
                Texture2D: D3D11_TEX2D_VPIV {
                    MipSlice: 0,
                    ArraySlice: subresource,
                },
            },
        };
        let mut in_view = None;
        self.video_dev.CreateVideoProcessorInputView(
            nv12_tex,
            &self.enumerator,
            &in_desc,
            Some(&mut in_view),
        )?;
        let in_view = in_view.ok_or_else(|| anyhow!("CreateVideoProcessorInputView returned None"))?;

        let src_rc = RECT {
            left: 0,
            top: 0,
            right: self.dst_w as i32,
            bottom: self.dst_h as i32,
        };
        let dst_rc = src_rc;
        self.video_ctx
            .VideoProcessorSetStreamSourceRect(&self.processor, 0, true, Some(&src_rc));
        self.video_ctx
            .VideoProcessorSetStreamDestRect(&self.processor, 0, true, Some(&dst_rc));
        self.video_ctx
            .VideoProcessorSetOutputTargetRect(&self.processor, true, Some(&dst_rc));

        let (slot, lease) = self.available.acquire()
            .ok_or_else(|| anyhow!("all BGRA presentation slots are still in use"))?;
        let (ref out_tex, ref out_view, ref out_srv) = self.bgra_ring[slot];

        let mut streams = [D3D11_VIDEO_PROCESSOR_STREAM {
            Enable: true.into(),
            OutputIndex: 0,
            InputFrameOrField: 0,
            PastFrames: 0,
            FutureFrames: 0,
            ppPastSurfaces: std::ptr::null_mut(),
            pInputSurface: std::mem::ManuallyDrop::new(Some(in_view)),
            ppFutureSurfaces: std::ptr::null_mut(),
            ppPastSurfacesRight: std::ptr::null_mut(),
            pInputSurfaceRight: std::mem::ManuallyDrop::new(None),
            ppFutureSurfacesRight: std::ptr::null_mut(),
        }];
        let blt_res = self
            .video_ctx
            .VideoProcessorBlt(&self.processor, out_view, 0, &streams);
        let _drop_in_view = std::mem::ManuallyDrop::take(&mut streams[0].pInputSurface);
        blt_res?;
        Ok((out_tex.clone(), out_srv.clone(), lease))
    }

    unsafe fn convert_nv12_surface_to_bgra(
        &mut self,
        nv12_tex: &ID3D11Texture2D,
        subresource: u32,
        out: &mut Vec<u8>,
    ) -> Result<()> {
        let (bgra_rt, _, _lease) = self.convert_nv12_surface_to_vram(nv12_tex, subresource)?;
        if self.bgra_staging.is_none() {
            let mut desc = D3D11_TEXTURE2D_DESC::default();
            bgra_rt.GetDesc(&mut desc);
            desc.Usage = D3D11_USAGE_STAGING;
            desc.BindFlags = 0;
            desc.CPUAccessFlags = D3D11_CPU_ACCESS_READ.0 as u32;
            desc.MiscFlags = 0;
            self.ctx.GetDevice()?.CreateTexture2D(&desc, None, Some(&mut self.bgra_staging))?;
        }
        let staging = self.bgra_staging.as_ref()
            .ok_or_else(|| anyhow!("CreateTexture2D(BGRA staging) returned None"))?;
        self.ctx.CopyResource(staging, &bgra_rt);
        let mut mapped = D3D11_MAPPED_SUBRESOURCE::default();
        self.ctx
            .Map(staging, 0, D3D11_MAP_READ, 0, Some(&mut mapped))?;
        let row_bytes = (self.dst_w as usize) * 4;
        let total_bytes = row_bytes * (self.dst_h as usize);
        out.resize(total_bytes, 255);
        let src_pitch = mapped.RowPitch as usize;
        let src_base = mapped.pData as *const u8;
        if src_base.is_null() || src_pitch < row_bytes {
            self.ctx.Unmap(staging, 0);
            return Err(anyhow!("invalid mapped BGRA row pitch"));
        }
        if src_pitch == row_bytes {
            std::ptr::copy_nonoverlapping(src_base, out.as_mut_ptr(), total_bytes);
        } else {
            for y in 0..self.dst_h as usize {
                std::ptr::copy_nonoverlapping(
                    src_base.add(y * src_pitch),
                    out.as_mut_ptr().add(y * row_bytes),
                    row_bytes,
                );
            }
        }
        self.ctx.Unmap(staging, 0);
        Ok(())
    }
}

/// Low-latency Windows Media Foundation H.264 Decoder (DXVA/D3D11 GPU Hardware -> CPU fallback).
pub struct MfH264Decoder {
    mft: IMFTransform,
    d3d_device: Option<ID3D11Device>,
    d3d_context: Option<ID3D11DeviceContext>,
    _dxgi_manager: Option<IMFDXGIDeviceManager>,
    gpu_nv12_ring: Option<GpuNv12Ring>,
    gpu_nv12_to_bgra: Option<GpuNv12ToBgra>,
    prefer_nv12_srv: bool,
    nv12_srv_unsupported: bool,
    color: ColorSpaceMode,
    spare_output: Option<IMFSample>,
    pub codec: VideoCodecKind,
    pub name: String,
    pub is_hardware: bool,
    pub width: u32,
    pub height: u32,
    coded_height: u32,
    stride: usize,
    out_buf_size: u32,
    mft_provides_samples: bool,
    is_ayuv: bool,
}

impl MfH264Decoder {
    pub fn new() -> Result<Self> {
        Self::new_with_d3d11(None)
    }

    /// Creates an H.264 decoder attached to an optional shared D3D11 device so decoded
    /// VRAM NV12/BGRA textures can be rendered directly with zero CPU copy.
    pub fn new_with_d3d11(shared_d3d11: Option<&SharedD3d11Device>) -> Result<Self> {
        Self::new_for_codec(VideoCodecKind::H264, shared_d3d11)
    }

    /// Phase 3A.2: Creates a Media Foundation DXVA/Software video decoder for `codec` (`H.264` / `HEVC` / `AV1`).
    pub fn new_for_codec(
        codec: VideoCodecKind,
        shared_d3d11: Option<&SharedD3d11Device>,
    ) -> Result<Self> {
        Self::open_decoder(codec, shared_d3d11, true)
    }

    pub(crate) fn new_software(codec: VideoCodecKind) -> Result<Self> {
        Self::open_decoder(codec, None, false)
    }

    fn open_decoder(
        codec: VideoCodecKind,
        shared_d3d11: Option<&SharedD3d11Device>,
        allow_dxva: bool,
    ) -> Result<Self> {
        ensure_mf_started()?;
        let in_subtype = codec.mf_subtype();
        let enum_flags = if !allow_dxva || codec == VideoCodecKind::H264 {
            MFT_ENUM_FLAG_SYNCMFT | MFT_ENUM_FLAG_LOCALMFT | MFT_ENUM_FLAG_SORTANDFILTER
        } else {
            MFT_ENUM_FLAG_HARDWARE
                | MFT_ENUM_FLAG_SYNCMFT
                | MFT_ENUM_FLAG_LOCALMFT
                | MFT_ENUM_FLAG_SORTANDFILTER
        };
        unsafe {
            let candidates = find_and_activate_mft(
                MFT_CATEGORY_VIDEO_DECODER,
                enum_flags,
                Some(in_subtype),
                Some(MFVideoFormat_NV12),
            );
            let mut last_err = format!("no {} Media Foundation decoder MFT found", codec.label());
            for (mft, name, _is_async) in candidates {
                match Self::configure_mft(codec, mft, name.clone(), shared_d3d11, allow_dxva) {
                    Ok(dec) => {
                        tracing::info!(
                            codec = codec.label(),
                            decoder = %dec.name,
                            dxva_hw = dec.is_hardware,
                            shared_d3d11 = shared_d3d11.is_some() && dec.is_hardware,
                            "Windows Media Foundation Video Decoder ready"
                        );
                        return Ok(dec);
                    }
                    Err(e) => {
                        last_err = format!("{name}: {e}");
                    }
                }
            }
            Err(anyhow!(
                "failed to initialize {} decoder: {last_err}",
                codec.label()
            ))
        }
    }

    pub fn d3d11_device(&self) -> Option<SharedD3d11Device> {
        self.d3d_device
            .as_ref()
            .map(|d| SharedD3d11Device::from_device(d.clone()))
    }

    /// Controls whether `decode_annex_b_zero_copy` prefers the 3-slot NV12 SRV ring (default `true`,
    /// saving 62.5% VRAM bandwidth for single-pass HLSL shader presentation) or forces the legacy
    /// `GpuNv12ToBgra` 3-slot BGRA ring (e.g. for legacy D2D-only fallback).
    pub fn set_prefer_nv12_srv(&mut self, enable: bool) {
        self.prefer_nv12_srv = enable;
    }

    pub fn is_nv12_srv_active(&self) -> bool {
        self.prefer_nv12_srv && !self.nv12_srv_unsupported && self.gpu_nv12_ring.is_some()
    }

    unsafe fn configure_mft(
        codec: VideoCodecKind,
        mft: IMFTransform,
        name: String,
        shared_d3d11: Option<&SharedD3d11Device>,
        allow_dxva: bool,
    ) -> Result<Self> {
        // 0. Attach a D3D11 DXGI Device Manager BEFORE setting media types so Microsoft's inbox
        //    H.264 Decoder MFT unlocks GPU DXVA/D3D11 hardware decoding (NVDEC / AMD VCN / Intel QSV)!
        let mut d3d_device: Option<ID3D11Device> = None;
        let mut d3d_context: Option<ID3D11DeviceContext> = None;
        let mut dxgi_manager: Option<IMFDXGIDeviceManager> = None;
        let mut is_hardware = false;

        let d3d11_aware = mft
            .GetAttributes()
            .ok()
            .and_then(|a| a.GetUINT32(&MF_SA_D3D11_AWARE).ok())
            .unwrap_or(0)
            != 0;
        if allow_dxva && d3d11_aware {
            let dev_ctx: Option<(ID3D11Device, ID3D11DeviceContext)> =
                if let Some(shared) = shared_d3d11 {
                    let d = shared.device().clone();
                    d.GetImmediateContext().ok().map(|c| (d, c))
                } else {
                    let levels = [D3D_FEATURE_LEVEL_11_0];
                    let flags = D3D11_CREATE_DEVICE_VIDEO_SUPPORT | D3D11_CREATE_DEVICE_BGRA_SUPPORT;
                    let mut dev = None;
                    let mut ctx = None;
                    if D3D11CreateDevice(
                        None,
                        D3D_DRIVER_TYPE_HARDWARE,
                        None,
                        flags,
                        Some(&levels),
                        D3D11_SDK_VERSION,
                        Some(&mut dev),
                        None,
                        Some(&mut ctx),
                    )
                    .is_ok()
                    {
                        dev.zip(ctx)
                    } else {
                        None
                    }
                };
            if let Some((d, c)) = dev_ctx {
                if let Ok(mt) = d.cast::<ID3D11Multithread>() {
                    let _ = mt.SetMultithreadProtected(true);
                }
                let mut reset_token = 0u32;
                let mut mgr: Option<IMFDXGIDeviceManager> = None;
                if MFCreateDXGIDeviceManager(&mut reset_token, &mut mgr).is_ok() {
                    if let Some(m) = mgr {
                        if m.ResetDevice(&d, reset_token).is_ok() {
                            let ptr = m.as_raw() as usize;
                            if mft.ProcessMessage(MFT_MESSAGE_SET_D3D_MANAGER, ptr).is_ok() {
                                d3d_device = Some(d);
                                d3d_context = Some(c);
                                dxgi_manager = Some(m);
                                is_hardware = true;
                            }
                        }
                    }
                }
            }
        }

        // 0b. Unlock async decoder MFTs if required (some HEVC/AV1 vendor MFTs advertise async)
        if let Ok(attrs) = mft.GetAttributes() {
            if attrs.GetUINT32(&MF_TRANSFORM_ASYNC).unwrap_or(0) != 0 {
                let _ = attrs.SetUINT32(&MF_TRANSFORM_ASYNC_UNLOCK, 1);
            }
        }

        // 1. Enable low latency BEFORE streaming (prevents 3-4 frame decode queue!)
        try_set_codec_bool(&mft, &CODECAPI_AV_LOW_LATENCY_MODE, true);
        if let Ok(attrs) = mft.GetAttributes() {
            let _ = attrs.SetUINT32(&CODECAPI_AV_LOW_LATENCY_MODE, 1);
        }

        // 2. Set INPUT type (`H.264` / `HEVC` / `AV1`)
        //    NOTE: Microsoft `HEVCVideoExtension` / `AV1VideoExtension` require an initial
        //    `MF_MT_FRAME_SIZE` + `MF_MT_FRAME_RATE` on `SetInputType` (otherwise they return
        //    `0xC00D36E6 MF_E_ATTRIBUTENOTFOUND`); actual stream resolution still auto-adapts via
        //    `MF_E_TRANSFORM_STREAM_CHANGE` on the first IDR/keyframe!
        let in_type = MFCreateMediaType()?;
        in_type.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video)?;
        in_type.SetGUID(&MF_MT_SUBTYPE, &codec.mf_subtype())?;
        in_type.SetUINT32(&MF_MT_INTERLACE_MODE, MFVideoInterlace_Progressive.0 as u32)?;
        if codec != VideoCodecKind::H264 {
            in_type.SetUINT64(&MF_MT_FRAME_SIZE, pack_u64(1920, 1080))?;
            in_type.SetUINT64(&MF_MT_FRAME_RATE, pack_u64(240, 1))?;
        }
        mft.SetInputType(0, &in_type, 0)?;

        let mut dec = Self {
            mft,
            d3d_device,
            d3d_context,
            _dxgi_manager: dxgi_manager,
            gpu_nv12_ring: None,
            gpu_nv12_to_bgra: None,
            prefer_nv12_srv: true,
            nv12_srv_unsupported: false,
            color: if codec == VideoCodecKind::H264 {
                ColorSpaceMode::Bt601Studio
            } else {
                ColorSpaceMode::Bt709Studio
            },
            spare_output: None,
            codec,
            name,
            is_hardware,
            width: 0,
            height: 0,
            coded_height: 0,
            stride: 0,
            out_buf_size: 1920 * 1088 * 3 / 2,
            mft_provides_samples: false,
            is_ayuv: false,
        };
        dec.select_nv12_output()?;
        dec.mft
            .ProcessMessage(MFT_MESSAGE_NOTIFY_BEGIN_STREAMING, 0)?;
        dec.mft
            .ProcessMessage(MFT_MESSAGE_NOTIFY_START_OF_STREAM, 0)?;
        Ok(dec)
    }

    unsafe fn select_nv12_output(&mut self) -> Result<()> {
        // Prefer NV12 (4:2:0) for zero-copy 3-slot NV12 SRV ring; accept AYUV (4:4:4) when
        // decoding true HEVC 4:4:4 streams via DXVA + VideoProcessor -> BGRA8 VRAM ring!
        let mut ayuv_candidate: Option<IMFMediaType> = None;
        let mut chosen: Option<(IMFMediaType, bool)> = None;
        for idx in 0..32u32 {
            let mt = match self.mft.GetOutputAvailableType(0, idx) {
                Ok(t) => t,
                Err(_) => break,
            };
            let sub = mt.GetGUID(&MF_MT_SUBTYPE).ok();
            if sub == Some(MFVideoFormat_NV12) {
                chosen = Some((mt, false));
                break;
            }
            if sub == Some(MFVideoFormat_AYUV) && ayuv_candidate.is_none() {
                ayuv_candidate = Some(mt);
            }
        }
        let (mt, is_ayuv) = chosen
            .or_else(|| ayuv_candidate.map(|m| (m, true)))
            .ok_or_else(|| anyhow!("Video decoder did not offer NV12 or AYUV output"))?;
        self.mft.SetOutputType(0, &mt, 0)?;
        self.is_ayuv = is_ayuv;
        self.spare_output = None;
        self.gpu_nv12_ring = None;
        self.gpu_nv12_to_bgra = None;
        self.nv12_srv_unsupported = false;
        if let Ok(packed) = mt.GetUINT64(&MF_MT_FRAME_SIZE) {
            let (w, h) = unpack_u64(packed);
            self.width = w;
            self.height = h;
            self.coded_height = h;
        }
        // Macroblock alignment pads 1080->1088, 180->192; read exact display aperture!
        let mut area = MFVideoArea::default();
        let area_bytes = std::slice::from_raw_parts_mut(
            &mut area as *mut MFVideoArea as *mut u8,
            std::mem::size_of::<MFVideoArea>(),
        );
        if mt
            .GetBlob(&MF_MT_MINIMUM_DISPLAY_APERTURE, area_bytes, None)
            .is_ok()
            && area.Area.cx > 0
            && area.Area.cy > 0
            && area.Area.cx as u32 <= self.width
            && area.Area.cy as u32 <= self.height
        {
            self.width = area.Area.cx as u32;
            self.height = area.Area.cy as u32;
        }
        let default_stride = mt
            .GetUINT32(&MF_MT_DEFAULT_STRIDE)
            .map(|s| (s as i32).unsigned_abs() as usize)
            .unwrap_or(if is_ayuv {
                (self.width as usize) * 4
            } else {
                self.width as usize
            });
        let row_bytes = if is_ayuv {
            self.width as usize * 4
        } else {
            (self.width as usize).next_multiple_of(2)
        };
        self.stride = default_stride.max(row_bytes);
        let info = self.mft.GetOutputStreamInfo(0)?;
        self.mft_provides_samples =
            (info.dwFlags & (MFT_OUTPUT_STREAM_PROVIDES_SAMPLES.0 as u32)) != 0
                || (info.dwFlags & (MFT_OUTPUT_STREAM_CAN_PROVIDE_SAMPLES.0 as u32)) != 0;
        let height = self.coded_height.max(self.height) as usize;
        let rows = if is_ayuv { height } else { height + height.div_ceil(2) };
        let min_bytes = self.stride.checked_mul(rows)
            .and_then(|n| u32::try_from(n).ok())
            .ok_or_else(|| anyhow!("invalid decoder output dimensions"))?;
        self.out_buf_size = info.cbSize.max(min_bytes);
        Ok(())
    }

    pub fn flush(&mut self) {
        unsafe {
            let _ = self.mft.ProcessMessage(MFT_MESSAGE_COMMAND_FLUSH, 0);
            let _ = self.mft.ProcessMessage(MFT_MESSAGE_NOTIFY_START_OF_STREAM, 0);
        }
    }

    /// Feeds one H.264 Annex-B access unit and returns decoded BGRA frames (0 or more).
    pub fn decode_annex_b(&mut self, annex_b: &[u8], rtp_ts_90k: u32) -> Result<Vec<DecodedFrame>> {
        let mut no_recycle = None;
        self.decode_annex_b_with_recycle(annex_b, rtp_ts_90k, &mut no_recycle)
    }

    /// Feeds one H.264 Annex-B access unit, reusing `recycle` BGRA heap capacity when provided
    /// to avoid allocating 14–33 MB per frame at 2K/4K 60–144 FPS.
    pub fn decode_annex_b_with_recycle(
        &mut self,
        annex_b: &[u8],
        rtp_ts_90k: u32,
        recycle: &mut Option<Vec<u8>>,
    ) -> Result<Vec<DecodedFrame>> {
        unsafe {
            let samples = self.decode_to_samples(annex_b, i64::from(rtp_ts_90k) * 1000 / 9, false)?;
            let mut frames = Vec::with_capacity(samples.len());
            for s in samples {
                if let Some(frame) = self.sample_to_bgra(&s, recycle)? {
                    frames.push(frame);
                }
            }
            Ok(frames)
        }
    }

    /// Zero-copy GPU decode path for PC Viewer: keeps DXVA NV12 -> BGRA strictly inside VRAM
    /// (3-slot ring buffer, zero `CopyResource`/`Map(MAP_READ)`/PCIe readback!), falling back
    /// transparently to recycled CPU BGRA if DXVA hardware decoding is unavailable.
    pub fn decode_annex_b_zero_copy(
        &mut self,
        annex_b: &[u8],
        rtp_ts_90k: u32,
        recycle: &mut Option<Vec<u8>>,
    ) -> Result<Vec<DecodedOutput>> {
        unsafe {
            let samples = self.decode_to_samples(annex_b, i64::from(rtp_ts_90k) * 1000 / 9, false)?;
            let mut outputs = Vec::with_capacity(samples.len());
            for s in samples {
                if let Some(gpu) = self.sample_to_gpu_surface(&s) {
                    outputs.push(DecodedOutput::Gpu(gpu));
                } else if let Some(cpu) = self.sample_to_bgra(&s, recycle)? {
                    outputs.push(DecodedOutput::Cpu(cpu));
                }
            }
            Ok(outputs)
        }
    }

    unsafe fn decode_to_samples(
        &mut self,
        annex_b: &[u8],
        time_hns: i64,
        latest_only: bool,
    ) -> Result<Vec<IMFSample>> {
        let sample = MFCreateSample()?;
        let size = u32::try_from(annex_b.len())?;
        let mem_buf = MFCreateMemoryBuffer(size)?;
        let mut ptr = std::ptr::null_mut();
        mem_buf.Lock(&mut ptr, None, None)?;
        std::ptr::copy_nonoverlapping(annex_b.as_ptr(), ptr, annex_b.len());
        mem_buf.Unlock()?;
        mem_buf.SetCurrentLength(size)?;
        sample.AddBuffer(&mem_buf)?;
        sample.SetSampleTime(time_hns)?;

        let mut samples = Vec::new();
        if let Err(e) = self.mft.ProcessInput(0, &sample, 0) {
            if e.code() != MF_E_NOTACCEPTING {
                return Err(anyhow!("Decoder ProcessInput failed: {e}"));
            }
            // NOTACCEPTING leaves the input unconsumed. Drain first and
            // resubmit exactly that access unit to preserve the reference chain.
            self.pull_samples(&mut samples, latest_only)?;
            self.mft.ProcessInput(0, &sample, 0)?;
        }
        self.pull_samples(&mut samples, latest_only)?;
        Ok(samples)
    }

    unsafe fn pull_samples(&mut self, samples: &mut Vec<IMFSample>, latest_only: bool) -> Result<()> {
        for _ in 0..8 {
            let mut out_sample = if self.mft_provides_samples {
                None
            } else if let Some(sample) = self.spare_output.take() {
                sample.GetBufferByIndex(0)?.SetCurrentLength(0)?;
                sample.SetSampleTime(-1)?;
                Some(sample)
            } else {
                let sample = MFCreateSample()?;
                sample.AddBuffer(&MFCreateMemoryBuffer(self.out_buf_size.max(4096))?)?;
                Some(sample)
            };
            let mut out_data = [MFT_OUTPUT_DATA_BUFFER {
                dwStreamID: 0,
                pSample: std::mem::ManuallyDrop::new(out_sample.take()),
                dwStatus: 0,
                pEvents: std::mem::ManuallyDrop::new(None),
            }];
            let mut status = 0u32;
            let res = self.mft.ProcessOutput(0, &mut out_data, &mut status);
            let sample_opt = std::mem::ManuallyDrop::take(&mut out_data[0].pSample);
            let _events = std::mem::ManuallyDrop::take(&mut out_data[0].pEvents);

            match res {
                Ok(()) => {
                    let Some(s) = sample_opt else { break };
                    if latest_only {
                        let older = samples.pop();
                        if !self.mft_provides_samples {
                            self.spare_output = older;
                        }
                    }
                    samples.push(s);
                }
                Err(e) if e.code() == MF_E_TRANSFORM_STREAM_CHANGE => {
                    // Samples allocated using the previous stride cannot be
                    // interpreted using the new aperture and output format.
                    samples.clear();
                    self.select_nv12_output()?;
                }
                Err(e) if e.code() == MF_E_TRANSFORM_NEED_MORE_INPUT => {
                    if !self.mft_provides_samples {
                        self.spare_output = sample_opt;
                    }
                    break;
                }
                Err(e) => return Err(anyhow!("Decoder ProcessOutput failed: {e}")),
            }
        }
        Ok(())
    }

    unsafe fn sample_to_gpu_surface(&mut self, sample: &IMFSample) -> Option<GpuDecodedSurface> {
        if self.width == 0 || self.height == 0 {
            return None;
        }
        let (Some(ref dev), Some(ref ctx)) = (&self.d3d_device, &self.d3d_context) else {
            return None;
        };
        let raw_buf = sample.GetBufferByIndex(0).ok()?;
        let dxgi_buf = raw_buf.cast::<IMFDXGIBuffer>().ok()?;
        let mut raw_tex: *mut core::ffi::c_void = std::ptr::null_mut();
        if dxgi_buf
            .GetResource(&ID3D11Texture2D::IID, &mut raw_tex)
            .is_err()
            || raw_tex.is_null()
        {
            return None;
        }
        let tex = ID3D11Texture2D::from_raw(raw_tex);
        let subres = dxgi_buf.GetSubresourceIndex().ok()?;
        let mut td = D3D11_TEXTURE2D_DESC::default();
        tex.GetDesc(&mut td);

        if td.Width < self.width || td.Height < self.height || td.MipLevels != 1
            || subres >= td.ArraySize || td.SampleDesc.Count != 1
            || !crate::gpu_convert::same_device(dev, &tex.GetDevice().ok()?).ok()?
        {
            return None;
        }

        // Primary path (R3): CopySubresourceRegion DXVA DPB -> own 3-slot NV12 SRV ring!
        // Saves 62.5% VRAM bandwidth vs BGRA and immediately returns the DXVA DPB sample.
        if self.prefer_nv12_srv && !self.nv12_srv_unsupported && td.Format == DXGI_FORMAT_NV12
            && self.width % 2 == 0 && self.height % 2 == 0
        {
            let need_nv12_rebuild = self
                .gpu_nv12_ring
                .as_ref()
                .is_none_or(|r| r.dst_w != (self.width & !1).max(2) || r.dst_h != (self.height & !1).max(2));
            if need_nv12_rebuild {
                match GpuNv12Ring::new(dev, ctx, self.width, self.height) {
                    Ok(ring) => {
                        tracing::info!(
                            width = ring.dst_w,
                            height = ring.dst_h,
                            "DXVA 3-slot NV12 SRV ring active (zero VideoProcessorBlt, -62.5% VRAM BW)"
                        );
                        self.gpu_nv12_ring = Some(ring);
                    }
                    Err(e) => {
                        tracing::warn!(
                            error = %e,
                            "GPU does not support NV12 SRV views; falling back to 3-slot BGRA ring"
                        );
                        self.nv12_srv_unsupported = true;
                        self.gpu_nv12_ring = None;
                    }
                }
            }
            if let Some(ref mut ring) = self.gpu_nv12_ring {
                return ring.copy_from_dxva(&tex, subres);
            }
        }

        // Legacy fallback path: 3-slot BGRA ring via ID3D11VideoProcessor
        let need_rebuild = self.gpu_nv12_to_bgra.as_ref().is_none_or(|c| {
            c.src_w != td.Width
                || c.src_h != td.Height
                || c.dst_w != self.width
                || c.dst_h != self.height
        });
        if need_rebuild {
            self.gpu_nv12_to_bgra = GpuNv12ToBgra::new(
                dev,
                ctx,
                td.Width,
                td.Height,
                self.width,
                self.height,
                self.color,
            )
            .ok();
        }
        let conv = self.gpu_nv12_to_bgra.as_mut()?;
        let (bgra_tex, bgra_srv, lease) = conv.convert_nv12_surface_to_vram(&tex, subres).ok()?;
        Some(GpuDecodedSurface {
            width: self.width,
            height: self.height,
            format: GpuSurfaceFormat::Bgra,
            color_flags: 0,
            protocol_v2: false,
            _lease: lease,
            texture: bgra_tex,
            y_srv: None,
            uv_srv: None,
            bgra_srv,
        })
    }

    unsafe fn sample_to_bgra(
        &mut self,
        sample: &IMFSample,
        recycle: &mut Option<Vec<u8>>,
    ) -> Result<Option<DecodedFrame>> {
        if self.width == 0 || self.height == 0 {
            return Ok(None);
        }
        let needed = (self.width as usize) * (self.height as usize) * 4;
        let take_bgra = |recycle: &mut Option<Vec<u8>>| -> Vec<u8> {
            // Every converter overwrites all pixels. Preserve length as well
            // as capacity so a recycled UHD buffer is not cleared every frame.
            recycle.take().unwrap_or_else(|| Vec::with_capacity(needed))
        };

        // Fast GPU Path: when DXVA/D3D11 hardware decoding is active, the decoded NV12 frame lives
        // in VRAM as an `IMFDXGIBuffer` texture array slice -> convert NV12->BGRA on GPU!
        if let (Some(ref dev), Some(ref ctx)) = (&self.d3d_device, &self.d3d_context) {
            if let Ok(raw_buf) = sample.GetBufferByIndex(0) {
                if let Ok(dxgi_buf) = raw_buf.cast::<IMFDXGIBuffer>() {
                    let mut raw_tex: *mut core::ffi::c_void = std::ptr::null_mut();
                    if dxgi_buf
                        .GetResource(&ID3D11Texture2D::IID, &mut raw_tex)
                        .is_ok()
                        && !raw_tex.is_null()
                    {
                        let tex = ID3D11Texture2D::from_raw(raw_tex);
                        if let Ok(subres) = dxgi_buf.GetSubresourceIndex() {
                            let mut td = D3D11_TEXTURE2D_DESC::default();
                            tex.GetDesc(&mut td);
                            let need_rebuild = self.gpu_nv12_to_bgra.as_ref().is_none_or(|c| {
                                c.src_w != td.Width
                                    || c.src_h != td.Height
                                    || c.dst_w != self.width
                                    || c.dst_h != self.height
                            });
                            if need_rebuild {
                                self.gpu_nv12_to_bgra = GpuNv12ToBgra::new(
                                    dev,
                                    ctx,
                                    td.Width,
                                    td.Height,
                                    self.width,
                                    self.height,
                                    self.color,
                                )
                                .ok();
                            }
                            if let Some(ref mut conv) = self.gpu_nv12_to_bgra {
                                let mut bgra = take_bgra(recycle);
                                if conv
                                    .convert_nv12_surface_to_bgra(&tex, subres, &mut bgra)
                                    .is_ok()
                                {
                                    return Ok(Some(DecodedFrame {
                                        width: self.width,
                                        height: self.height,
                                        bgra,
                                    }));
                                }
                                *recycle = Some(bgra);
                            }
                        }
                    }
                }
            }
        }

        let buf = sample.ConvertToContiguousBuffer()?;
        let width = self.width as usize;
        let height = self.height as usize;
        let coded_h = self.coded_height.max(self.height) as usize;
        let row_bytes = if self.is_ayuv { width * 4 } else { width.next_multiple_of(2) };
        let convert = |src: &[u8], pitch: usize, recycle: &mut Option<Vec<u8>>| -> Option<DecodedFrame> {
            if pitch < row_bytes {
                return None;
            }
            let last_row = if self.is_ayuv { height - 1 } else { coded_h + (height - 1) / 2 };
            let required = pitch.checked_mul(last_row)?.checked_add(row_bytes)?;
            if required > src.len() {
                return None;
            }
            let mut bgra = take_bgra(recycle);
            if self.is_ayuv {
                use crate::color::ayuv_to_bgra;
                let convert = match self.color {
                    ColorSpaceMode::Bt601Studio => ayuv_to_bgra::<false, false>,
                    ColorSpaceMode::Bt709Studio => ayuv_to_bgra::<true, false>,
                    ColorSpaceMode::Bt709Full => ayuv_to_bgra::<true, true>,
                };
                convert(src, width, height, pitch, &mut bgra);
            } else {
                let convert = match self.color {
                    ColorSpaceMode::Bt601Studio => nv12_to_bgra,
                    ColorSpaceMode::Bt709Studio => nv12_to_bgra_bt709,
                    ColorSpaceMode::Bt709Full => nv12_to_bgra_bt709_full,
                };
                convert(src, self.width, self.height, pitch, pitch * coded_h, &mut bgra);
            }
            Some(DecodedFrame { width: self.width, height: self.height, bgra })
        };

        // Lock2DSize exposes the actual allocation bounds. A negative pitch
        // points scanline zero at the far end, so use the contiguous MF view
        // for those buffers instead of walking forward from scanline zero.
        if let Ok(buf2d) = buf.cast::<IMF2DBuffer2>() {
            let mut scan0 = std::ptr::null_mut();
            let mut pitch = 0;
            let mut start = std::ptr::null_mut();
            let mut len = 0;
            if buf2d.Lock2DSize(MF2DBuffer_LockFlags_Read, &mut scan0, &mut pitch, &mut start, &mut len).is_ok() {
                let frame = if !start.is_null() && pitch > 0 && len != 0 {
                    (scan0 as usize).checked_sub(start as usize)
                        .filter(|&offset| offset < len as usize)
                        .and_then(|offset| {
                            let memory = std::slice::from_raw_parts(start, len as usize);
                            convert(&memory[offset..], pitch as usize, recycle)
                        })
                } else {
                    None
                };
                buf2d.Unlock2D()?;
                if frame.is_some() {
                    return Ok(frame);
                }
            }
        }
        let mut ptr = std::ptr::null_mut();
        let mut len = 0;
        buf.Lock(&mut ptr, None, Some(&mut len))?;
        let frame = if ptr.is_null() || len == 0 {
            None
        } else {
            let bytes = std::slice::from_raw_parts(ptr, len as usize);
            let stride = self.stride.max(row_bytes);
            convert(bytes, stride, recycle).or_else(|| {
                // Only accept a packed fallback when MF actually reports the
                // contiguous length, never reinterpret a truncated padded frame.
                let rows = if self.is_ayuv { coded_h } else { coded_h + coded_h.div_ceil(2) };
                if stride != row_bytes && row_bytes.checked_mul(rows) == Some(bytes.len()) {
                    convert(bytes, row_bytes, recycle)
                } else {
                    None
                }
            })
        };
        buf.Unlock()?;
        Ok(frame)
    }
}

// Media Foundation COM objects initialized with COINIT_MULTITHREADED + D3D11 multithread protection
// are safe to move to dedicated encode/decode worker threads.
unsafe impl Send for MfH264Encoder {}
unsafe impl Send for MfH264Decoder {}

impl VideoEncoder for MfH264Encoder {
    fn codec(&self) -> VideoCodecKind {
        self.codec
    }

    fn name(&self) -> &str {
        &self.name
    }

    fn is_hardware(&self) -> bool {
        self.is_hardware
    }

    fn is_zero_copy(&self) -> bool {
        self.d3d11_zero_copy
    }

    fn disable_zero_copy(&mut self) {
        MfH264Encoder::disable_zero_copy(self);
    }

    fn set_bitrate_kbps(&self, bitrate_kbps: u32) -> bool {
        MfH264Encoder::set_bitrate_kbps(self, bitrate_kbps)
    }

    fn set_rate_and_qp(
        &self,
        bitrate_kbps: u32,
        min_qp: u32,
        _max_qp: u32,
        _fps: u32,
        _tight_vbv: bool,
    ) -> bool {
        let quality = (100u32.saturating_sub(min_qp.saturating_mul(2))).clamp(70, 96);
        let _ = try_set_codec_u32(&self.mft, &CODECAPI_AV_ENC_COMMON_QUALITY, quality);
        MfH264Encoder::set_bitrate_kbps(self, bitrate_kbps)
    }

    fn encode_d3d11_texture(
        &mut self,
        nv12_tex: &ID3D11Texture2D,
        force_idr: bool,
    ) -> Result<Vec<EncodedPacket>> {
        MfH264Encoder::encode_d3d11_texture(self, nv12_tex, force_idr)
    }

    fn encode_nv12_buffer(&mut self, nv12: &[u8], force_idr: bool) -> Result<Vec<EncodedPacket>> {
        MfH264Encoder::encode_nv12_buffer(self, nv12, force_idr)
    }

    fn encode_bgra(
        &mut self,
        bgra: &[u8],
        src_w: u32,
        src_h: u32,
        src_stride: usize,
        force_idr: bool,
    ) -> Result<Vec<EncodedPacket>> {
        MfH264Encoder::encode_bgra(self, bgra, src_w, src_h, src_stride, force_idr)
    }
}

impl VideoDecoder for MfH264Decoder {
    fn codec(&self) -> VideoCodecKind {
        self.codec
    }

    fn name(&self) -> &str {
        &self.name
    }

    fn is_hardware(&self) -> bool {
        self.is_hardware
    }

    fn is_nv12_srv_active(&self) -> bool {
        MfH264Decoder::is_nv12_srv_active(self)
    }

    fn set_prefer_nv12_srv(&mut self, enable: bool) {
        MfH264Decoder::set_prefer_nv12_srv(self, enable);
    }

    fn flush(&mut self) {
        MfH264Decoder::flush(self);
    }

    fn decode_latest(
        &mut self,
        bitstream: &[u8],
        pts_us: u64,
        color: ColorSpaceMode,
        zero_copy: bool,
        recycle: &mut Option<Vec<u8>>,
    ) -> Result<Option<(DecodedOutput, u64)>> {
        if color != self.color {
            self.gpu_nv12_to_bgra = None;
            self.color = color;
        }
        let time_hns = i64::try_from(pts_us.saturating_mul(10))?;
        unsafe {
            let Some(sample) = self.decode_to_samples(bitstream, time_hns, true)?.pop() else {
                return Ok(None);
            };
            let output_us = sample.GetSampleTime().ok()
                .and_then(|ts| u64::try_from(ts).ok())
                .map(|ts| ts / 10)
                .unwrap_or(pts_us);
            let gpu = if zero_copy { self.sample_to_gpu_surface(&sample) } else { None };
            let picture = match gpu {
                Some(surface) => Some(DecodedOutput::Gpu(surface)),
                None => self.sample_to_bgra(&sample, recycle)?.map(DecodedOutput::Cpu),
            };
            if !self.mft_provides_samples && self.spare_output.is_none() {
                self.spare_output = Some(sample);
            }
            Ok(picture.map(|picture| (picture, output_us)))
        }
    }

    fn decode_annex_b_zero_copy(
        &mut self,
        bitstream: &[u8],
        rtp_ts_90k: u32,
        recycle: &mut Option<Vec<u8>>,
    ) -> Result<Vec<DecodedOutput>> {
        MfH264Decoder::decode_annex_b_zero_copy(self, bitstream, rtp_ts_90k, recycle)
    }

    fn decode_annex_b_with_recycle(
        &mut self,
        bitstream: &[u8],
        rtp_ts_90k: u32,
        recycle: &mut Option<Vec<u8>>,
    ) -> Result<Vec<DecodedFrame>> {
        MfH264Decoder::decode_annex_b_with_recycle(self, bitstream, rtp_ts_90k, recycle)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use qlink_media::fec::{encode_frame, FecDecoder, FrameMeta};
    use std::time::Instant;

    #[test]
    fn real_windows_mf_h264_encode_fec_loss_and_decode() {
        let (w, h) = (320u32, 180u32);
        // Use software MFT in unit test so it succeeds even on headless CI/RDP without GPU display
        let mut enc = MfH264Encoder::new(w, h, 30, 1500, false)
            .expect("Windows H.264 encoder MFT must initialize");
        let mut dec = MfH264Decoder::new().expect("Windows H.264 decoder MFT must initialize");
        eprintln!(
            "Using Encoder='{}' (hw={}) Decoder='{}'",
            enc.name, enc.is_hardware, dec.name
        );

        // Create a bright blue BGRA test frame (B=210, G=40, R=30, A=255)
        let mut bgra = vec![0u8; (w * h * 4) as usize];
        for px in bgra.chunks_exact_mut(4) {
            px[0] = 210;
            px[1] = 40;
            px[2] = 30;
            px[3] = 255;
        }

        let mut encoded_packets = Vec::new();
        for i in 0..6 {
            let pkts = enc
                .encode_bgra(&bgra, w, h, (w * 4) as usize, i == 0)
                .expect("encode_bgra");
            encoded_packets.extend(pkts);
        }
        assert!(
            !encoded_packets.is_empty(),
            "H.264 encoder must emit Annex-B packets"
        );
        assert!(
            encoded_packets[0].keyframe,
            "first frame must be an IDR keyframe"
        );

        // Pass every H.264 frame through RS-FEC (30% parity) and drop 1 shard per frame!
        let mut fec_dec = FecDecoder::new();
        let mut decoded_frames = Vec::new();
        let now = Instant::now();
        for (idx, pkt) in encoded_packets.iter().enumerate() {
            let shards = encode_frame(
                &pkt.data,
                FrameMeta {
                    codec: 1,
                    display_index: 0,
                    frame_id: (idx + 1) as u32,
                    rtp_ts_90k: (idx as u32) * 3000,
                    keyframe: pkt.keyframe,
                    new_frame: true,
                },
                0.30,
            )
            .unwrap();
            // Simulate dropping shard 0 (lost UDP packet) -> FEC must recover in 0 RTT!
            for shard in shards.into_iter().skip(1) {
                let out = fec_dec.push_datagram(shard, now);
                for rf in out.completed {
                    assert_eq!(rf.data.as_ref(), pkt.data.as_slice());
                    let pics = dec.decode_annex_b(&rf.data, rf.rtp_ts_90k).unwrap();
                    decoded_frames.extend(pics);
                }
            }
        }

        let pic = decoded_frames
            .last()
            .expect("H.264 decoder must output decoded BGRA frame");
        assert_eq!((pic.width, pic.height), (w, h));
        // Sample center pixel: should remain strongly blue (B >> R and B >> G)
        let center = ((h / 2 * w + w / 2) * 4) as usize;
        let (b, g, r) = (pic.bgra[center], pic.bgra[center + 1], pic.bgra[center + 2]);
        assert!(
            b > 170 && g < 80 && r < 80,
            "decoded center pixel color mismatch: B={b} G={g} R={r}"
        );
    }

    #[test]
    fn red_team_decoder_recycle_reuses_bgra_allocation_without_realloc() {
        let (w, h) = (320u32, 180u32);
        let mut enc = MfH264Encoder::new(w, h, 30, 1500, false)
            .expect("Windows H.264 encoder MFT must initialize");
        let mut dec = MfH264Decoder::new().expect("Windows H.264 decoder MFT must initialize");
        let bgra = vec![0x80u8; (w * h * 4) as usize];
        let mut recycle: Option<Vec<u8>> = Some(Vec::with_capacity((w * h * 4) as usize));
        let orig_ptr = recycle.as_ref().unwrap().as_ptr();
        let mut reused_hits = 0usize;
        for i in 0..8u32 {
            let pkts = enc.encode_bgra(&bgra, w, h, (w * 4) as usize, i == 0).unwrap();
            for pkt in pkts {
                let pics = dec
                    .decode_annex_b_with_recycle(&pkt.data, i * 3000, &mut recycle)
                    .unwrap();
                for pic in pics {
                    if pic.bgra.as_ptr() == orig_ptr {
                        reused_hits += 1;
                    }
                    recycle = Some(pic.bgra);
                }
            }
        }
        assert!(
            reused_hits >= 2,
            "decode_annex_b_with_recycle must reuse pre-allocated BGRA buffer without heap churn (hits={reused_hits})"
        );
    }

    #[test]
    fn red_team_forced_idr_without_sps_pps_gets_auto_patched_for_ios_videotoolbox() {
        let mut cached_sps = None;
        let mut cached_pps = None;

        // Frame 0: initial IDR with SPS (0x67) + PPS (0x68) + IDR slice (0x65)
        let frame0 = vec![
            0, 0, 0, 1, 0x67, 0x4D, 0x40, 0x28, // SPS
            0, 0, 0, 1, 0x68, 0xEE, 0x3C, 0x80, // PPS
            0, 0, 0, 1, 0x65, 0x88, 0x84, 0x21, // IDR
        ];
        let (out0, kf0) =
            ensure_idr_has_sps_pps(frame0.clone(), true, &mut cached_sps, &mut cached_pps);
        assert!(kf0);
        assert_eq!(out0, frame0);
        assert_eq!(cached_sps.as_deref(), Some(&[0x67, 0x4D, 0x40, 0x28][..]));
        assert_eq!(cached_pps.as_deref(), Some(&[0x68, 0xEE, 0x3C, 0x80][..]));

        // Frame 1: P-frame (0x41) should pass untouched
        let frame1 = vec![0, 0, 0, 1, 0x41, 0x9A, 0x11, 0x22];
        let (out1, kf1) =
            ensure_idr_has_sps_pps(frame1.clone(), false, &mut cached_sps, &mut cached_pps);
        assert!(!kf1);
        assert_eq!(out1, frame1);

        // Frame 2: Forced IDR emitted by QSV/AMF/MFT WITHOUT inline SPS/PPS!
        let bare_idr = vec![0, 0, 0, 1, 0x65, 0xAA, 0xBB, 0xCC];
        let (patched, kf2) =
            ensure_idr_has_sps_pps(bare_idr.clone(), true, &mut cached_sps, &mut cached_pps);
        assert!(kf2);
        let (has_sps, has_pps, has_idr) =
            inspect_and_cache_h264_params(&patched, &mut cached_sps, &mut cached_pps);
        assert!(
            has_sps && has_pps && has_idr,
            "Patched IDR must carry inline SPS + PPS + IDR for iOS VideoToolbox!"
        );
        assert!(patched.ends_with(&bare_idr));

        // Frame 3: Partial-param IDR ([SPS, IDR] missing PPS) and AUD-prefixed IDR must
        // normalize strictly to `[0,0,0,1] SPS [0,0,0,1] PPS ...` (never PPS before SPS!).
        let sps_only_idr = vec![
            0, 0, 0, 1, 0x67, 0x4D, 0x40, 0x28,
            0, 0, 0, 1, 0x65, 0xBB, 0xCC,
        ];
        let (norm1, kf3) =
            ensure_idr_has_sps_pps(sps_only_idr, true, &mut cached_sps, &mut cached_pps);
        assert!(kf3);
        assert_eq!(
            norm1,
            vec![
                0, 0, 0, 1, 0x67, 0x4D, 0x40, 0x28,
                0, 0, 0, 1, 0x68, 0xEE, 0x3C, 0x80,
                0, 0, 0, 1, 0x65, 0xBB, 0xCC,
            ]
        );
        let aud_prefixed = vec![
            0, 0, 0, 1, 0x09, 0x10,
            0, 0, 0, 1, 0x67, 0x4D, 0x40, 0x28,
            0, 0, 0, 1, 0x68, 0xEE, 0x3C, 0x80,
            0, 0, 0, 1, 0x65, 0xDD,
        ];
        let (norm2, kf4) =
            ensure_idr_has_sps_pps(aud_prefixed, true, &mut cached_sps, &mut cached_pps);
        assert!(kf4);
        assert_eq!(&norm2[..16], &[
            0, 0, 0, 1, 0x67, 0x4D, 0x40, 0x28,
            0, 0, 0, 1, 0x68, 0xEE, 0x3C, 0x80,
        ]);
    }

    #[test]
    #[ignore]
    fn probe_hardware_encoders() {
        ensure_mf_started().unwrap();
        unsafe {
            for (mft, name, is_async) in find_and_activate_mft(
                MFT_CATEGORY_VIDEO_ENCODER,
                MFT_ENUM_FLAG_HARDWARE | MFT_ENUM_FLAG_SORTANDFILTER,
                Some(MFVideoFormat_NV12),
                Some(MFVideoFormat_H264),
            ) {
                let aware = mft
                    .GetAttributes()
                    .ok()
                    .and_then(|a| a.GetUINT32(&MF_SA_D3D11_AWARE).ok())
                    .unwrap_or(0);
                let r = MfH264Encoder::configure_mft(
                    VideoCodecKind::H264,
                    mft,
                    name.clone(),
                    is_async,
                    true,
                    1920,
                    1080,
                    60,
                    8_000_000,
                    None,
                );
                println!(
                    "[PROBE] '{name}' async={is_async} d3d11_aware={aware} -> {:?}",
                    r.as_ref().err()
                );
                if let Ok(mut enc) = r {
                    let bgra = vec![0x80u8; 1920 * 1080 * 4];
                    let mut nv12 = Vec::new();
                    for i in 0..30 {
                        let t0 = std::time::Instant::now();
                        bgra_to_nv12(
                            &bgra,
                            1920,
                            1080,
                            1920 * 4,
                            enc.width,
                            enc.height,
                            &mut nv12,
                        );
                        let t_conv = t0.elapsed().as_secs_f64() * 1e3;
                        let res = enc.encode_nv12_buffer(&nv12, i == 0);
                        println!(
                            "[PROBE]   frame {i} conv={t_conv:.1}ms total={:.1}ms {:?}",
                            t0.elapsed().as_secs_f64() * 1e3,
                            res.as_ref()
                                .map(|p| p
                                    .iter()
                                    .map(|x| (x.data.len(), x.keyframe))
                                    .collect::<Vec<_>>())
                                .map_err(|e| e.to_string())
                        );
                    }
                }
            }
        }
    }

    /// Regression: the async hardware MFT must hand back frame N from the same `encode` call
    /// (zero frame of pipeline lag). Previously NVENC output for frame N arrived on call N+1.
    #[test]
    fn hardware_encoder_returns_output_in_same_call() {
        let Ok(mut enc) = MfH264Encoder::new(1920, 1080, 60, 12_000, true) else {
            println!("[SAME-CALL] no encoder available, skipping");
            return;
        };
        if enc.event_gen.is_none() {
            println!("[SAME-CALL] '{}' is synchronous, skipping", enc.name);
            return;
        }
        let mut bgra = vec![0u8; 1920 * 1080 * 4];
        let mut empty_calls = 0;
        let mut worst_ms = 0f64;
        for i in 0..40u32 {
            // Change content each frame so the encoder cannot skip it.
            bgra.iter_mut()
                .step_by(97)
                .for_each(|b| *b = b.wrapping_add((i as u8).wrapping_mul(7).wrapping_add(1)));
            let t0 = std::time::Instant::now();
            let pkts = enc
                .encode_bgra(&bgra, 1920, 1080, 1920 * 4, i == 0)
                .expect("encode");
            let ms = t0.elapsed().as_secs_f64() * 1e3;
            if i >= 3 {
                worst_ms = worst_ms.max(ms);
                if pkts.is_empty() {
                    empty_calls += 1;
                }
            }
        }
        println!(
            "[SAME-CALL] encoder='{}' empty_calls={empty_calls}/37 worst={worst_ms:.1}ms lagging={}",
            enc.name, enc.output_lags_input
        );
        if !enc.output_lags_input {
            assert!(
                empty_calls <= 2,
                "encoder output lagged input on {empty_calls} calls"
            );
        }
    }

    #[test]
    fn real_hardware_mft_produces_immediate_keyframe_and_frames() {
        let mut enc = MfH264Encoder::new(1920, 1080, 60, 8000, true)
            .expect("open preferred hardware H264 encoder");
        println!(
            "[HW ENC] name='{}' hw={} async={}",
            enc.name,
            enc.is_hardware,
            enc.event_gen.is_some()
        );
        let bgra = vec![0x80u8; 1920 * 1080 * 4];
        let mut total_pkts = 0usize;
        let mut kf_count = 0usize;
        for i in 0..10 {
            let t0 = std::time::Instant::now();
            let pkts = enc
                .encode_bgra(&bgra, 1920, 1080, 1920 * 4, i == 0)
                .expect("encode_bgra failed");
            println!(
                "[HW ENC] frame={i} dt={:.1}ms pkts={} sizes={:?} kfs={:?}",
                t0.elapsed().as_secs_f64() * 1000.0,
                pkts.len(),
                pkts.iter().map(|p| p.data.len()).collect::<Vec<_>>(),
                pkts.iter().map(|p| p.keyframe).collect::<Vec<_>>()
            );
            total_pkts += pkts.len();
            kf_count += pkts.iter().filter(|p| p.keyframe).count();
        }
        assert!(
            total_pkts >= 5,
            "expected >=5 encoded packets, got {total_pkts}"
        );
        assert!(kf_count >= 1, "expected >=1 keyframe, got {kf_count}");
    }

    #[test]
    fn zero_copy_d3d11_surface_encode_roundtrip() {
        let _timing = crate::timer::MediaTimingGuard::enter();
        let Ok(gpu) = crate::gpu_convert::GpuConverter::new(1920, 1080, 1920, 1080, None) else {
            println!("[ZERO-COPY] no D3D11 VideoProcessor available, skipping");
            return;
        };
        let mut enc = MfH264Encoder::new_with_device(1920, 1080, 144, 14_000, true, Some(gpu.device()))
            .expect("open encoder with shared D3D11 device");
        println!(
            "[ZERO-COPY] encoder='{}' hw={} zero_copy={}",
            enc.name, enc.is_hardware, enc.d3d11_zero_copy
        );
        if !enc.d3d11_zero_copy {
            return;
        }
        // Bright green BGRA desktop seed
        let bgra = [20u8, 210, 30, 255].repeat(1920 * 1080);
        gpu.upload_desktop_bgra(&bgra, 1920 * 4)
            .expect("upload_desktop_bgra");
        let mut total_ms = 0.0;
        let mut produced = Vec::new();
        for i in 0..30 {
            let t0 = std::time::Instant::now();
            let nv12_tex = gpu
                .render_desktop_to_nv12_surface(None)
                .expect("render_desktop_to_nv12_surface");
            let pkts = enc
                .encode_d3d11_texture(&nv12_tex, i == 0)
                .expect("encode_d3d11_texture");
            let dt = t0.elapsed().as_secs_f64() * 1000.0;
            if i >= 5 {
                total_ms += dt;
            }
            produced.extend(pkts);
        }
        let avg_ms = total_ms / 25.0;
        println!(
            "[ZERO-COPY] 1080p VRAM VideoProcessor + HW encode avg={avg_ms:.2}ms ({:.1} fps max), pkts={}",
            1000.0 / avg_ms,
            produced.len()
        );
        assert!(
            produced.len() >= 20,
            "expected >=20 packets from 30 zero-copy frames, got {}",
            produced.len()
        );
        assert!(produced[0].keyframe, "first zero-copy frame must be IDR");

        // Decode back with Windows MFT decoder to verify valid H.264 bitstream & color!
        let mut dec = MfH264Decoder::new().expect("open H.264 decoder");
        let mut decoded = Vec::new();
        for (idx, p) in produced.iter().take(6).enumerate() {
            decoded.extend(dec.decode_annex_b(&p.data, (idx as u32) * 625).unwrap());
        }
        let pic = decoded
            .last()
            .expect("zero-copy encoded bitstream must decode cleanly");
        assert_eq!((pic.width, pic.height), (1920, 1080));
        let c = ((540 * 1920 + 960) * 4) as usize;
        assert!(
            pic.bgra[c + 1] > 160 && pic.bgra[c] < 90 && pic.bgra[c + 2] < 90,
            "decoded color mismatch: B={} G={} R={}",
            pic.bgra[c],
            pic.bgra[c + 1],
            pic.bgra[c + 2]
        );
    }

    #[test]
    fn red_team_dxva_gpu_decode_60_frames_no_vram_leak_color_accuracy_and_live_resize() {
        let mut enc_1080 = MfH264Encoder::new(1920, 1080, 60, 18_000, true).expect("open 1080p enc");
        let mut dec = MfH264Decoder::new().expect("open H.264 decoder");

        // Top-left white (255,255,255), top-right black (0,0,0), bottom-center vivid green (0,230,0)
        let mut bgra_1080 = vec![0u8; 1920 * 1080 * 4];
        for y in 0..1080usize {
            for x in 0..1920usize {
                let off = (y * 1920 + x) * 4;
                if y < 540 && x < 960 {
                    bgra_1080[off] = 255;
                    bgra_1080[off + 1] = 255;
                    bgra_1080[off + 2] = 255;
                } else if y < 540 {
                    bgra_1080[off] = 0;
                    bgra_1080[off + 1] = 0;
                    bgra_1080[off + 2] = 0;
                } else {
                    bgra_1080[off] = 20;
                    bgra_1080[off + 1] = 225;
                    bgra_1080[off + 2] = 20;
                }
                bgra_1080[off + 3] = 255;
            }
        }

        // Encode & decode 40 consecutive 1080p frames (> 2x DXVA surface pool size to prove ZERO COM/VRAM leak!)
        let mut decoded_1080 = 0usize;
        let mut last_1080: Option<DecodedFrame> = None;
        let mut total_dec_us = 0u128;
        for i in 0..40u32 {
            // Slightly vary one corner pixel so encoder emits real P-frames
            bgra_1080[0] = 255u8.saturating_sub((i % 8) as u8);
            let pkts = enc_1080
                .encode_bgra(&bgra_1080, 1920, 1080, 1920 * 4, i == 0)
                .expect("encode 1080p");
            for p in pkts {
                let t0 = std::time::Instant::now();
                let pics = dec
                    .decode_annex_b(&p.data, i * 1500)
                    .expect("decode 1080p frame without DXVA surface starvation");
                total_dec_us += t0.elapsed().as_micros();
                for pic in pics {
                    decoded_1080 += 1;
                    last_1080 = Some(pic);
                }
            }
        }
        assert!(
            decoded_1080 >= 30,
            "expected >=30 decoded 1080p frames (proving no 16-surface DXVA leak), got {decoded_1080}"
        );
        let avg_dec_ms = (total_dec_us as f64 / decoded_1080 as f64) / 1000.0;
        eprintln!(
            "DXVA 1080p decode benchmark: decoder='{}' hw={} frames={} avg={:.2}ms/frame",
            dec.name, dec.is_hardware, decoded_1080, avg_dec_ms
        );
        let p1080 = last_1080.expect("must have 1080p picture");
        assert_eq!((p1080.width, p1080.height), (1920, 1080));
        // Verify full-range RGB color accuracy (no studio-range washout on white/black)
        let w_off = (270 * 1920 + 480) * 4;
        let b_off = (270 * 1920 + 1440) * 4;
        assert!(
            p1080.bgra[w_off] >= 235 && p1080.bgra[w_off + 1] >= 235 && p1080.bgra[w_off + 2] >= 235,
            "white patch washed out (studio-range bug?): B={} G={} R={}",
            p1080.bgra[w_off],
            p1080.bgra[w_off + 1],
            p1080.bgra[w_off + 2]
        );
        assert!(
            p1080.bgra[b_off] <= 20 && p1080.bgra[b_off + 1] <= 20 && p1080.bgra[b_off + 2] <= 20,
            "black patch lifted (studio-range bug?): B={} G={} R={}",
            p1080.bgra[b_off],
            p1080.bgra[b_off + 1],
            p1080.bgra[b_off + 2]
        );

        // Live mid-stream resolution switch: 1920x1080 -> 1280x720 (tests MF_E_TRANSFORM_STREAM_CHANGE + GpuNv12ToBgra rebuild)
        let mut enc_720 = MfH264Encoder::new(1280, 720, 60, 10_000, true).expect("open 720p enc");
        let bgra_720 = vec![200u8; 1280 * 720 * 4];
        let mut decoded_720 = 0usize;
        let mut last_720: Option<DecodedFrame> = None;
        for i in 0..20u32 {
            let pkts = enc_720
                .encode_bgra(&bgra_720, 1280, 720, 1280 * 4, i == 0)
                .expect("encode 720p");
            for p in pkts {
                let pics = dec
                    .decode_annex_b(&p.data, (40 + i) * 1500)
                    .expect("decode 720p after live resolution change");
                for pic in pics {
                    if (pic.width, pic.height) == (1280, 720) {
                        decoded_720 += 1;
                        last_720 = Some(pic);
                    }
                }
            }
        }
        assert!(
            decoded_720 >= 12,
            "expected >=12 decoded 720p frames after live resize, got {decoded_720}"
        );
        let p720 = last_720.unwrap();
        assert_eq!((p720.width, p720.height), (1280, 720));
    }

    #[test]
    fn mf_quality_tuning_differentiates_smooth_hd_uhd_original_4k() {
        assert_eq!(MfH264Encoder::mf_quality_tuning_for_bitrate(6_000_000), (28, 68, 0));
        assert_eq!(MfH264Encoder::mf_quality_tuning_for_bitrate(14_000_000), (40, 84, 1));
        assert_eq!(MfH264Encoder::mf_quality_tuning_for_bitrate(24_000_000), (42, 88, 1));
        assert_eq!(MfH264Encoder::mf_quality_tuning_for_bitrate(40_000_000), (45, 92, 1));
        assert_eq!(MfH264Encoder::mf_quality_tuning_for_bitrate(60_000_000), (48, 95, 1));
    }

    #[test]
    fn probe_mf_sw_and_hw_set_rate_and_qp_acceptance() {
        ensure_mf_started().unwrap();
        let bgra = vec![128u8; 1280 * 720 * 4];
        if let Ok(mut sw_enc) = MfH264Encoder::new(1280, 720, 60, 14_000, false) {
            assert!(!sw_enc.supports_instant_bitrate_reconfigure());
            let _ = sw_enc.encode_bgra(&bgra, 1280, 720, 1280 * 4, true);
            let accepted_same = <MfH264Encoder as VideoEncoder>::set_rate_and_qp(&sw_enc, 14_000, 4, 18, 45, false);
            let accepted_new = <MfH264Encoder as VideoEncoder>::set_rate_and_qp(&sw_enc, 8_000, 10, 30, 45, false);
            println!("[MF SW MFT {}] instant={} post_frame_set_same={} post_frame_set_new={}", sw_enc.name, sw_enc.supports_instant_bitrate_reconfigure(), accepted_same, accepted_new);
        }
        if let Ok(mut hw_enc) = MfH264Encoder::new(1280, 720, 60, 14_000, true) {
            assert!(!hw_enc.supports_instant_bitrate_reconfigure());
            let _ = hw_enc.encode_bgra(&bgra, 1280, 720, 1280 * 4, true);
            let accepted_same = <MfH264Encoder as VideoEncoder>::set_rate_and_qp(&hw_enc, 14_000, 4, 18, 45, false);
            println!("[MF HW MFT {}] instant={} post_frame_set_same={}", hw_enc.name, hw_enc.supports_instant_bitrate_reconfigure(), accepted_same);
        }
    }

    #[test]
    fn gpu_nv12_ring_preserves_leased_surfaces_until_dropped_and_mf_timed_output_roundtrips() -> Result<()> {
        ensure_mf_started()?;
        let shared = create_shared_video_d3d11_device()?;
        let ctx = unsafe { shared.device().GetImmediateContext()? };
        let mut ring = unsafe { GpuNv12Ring::new(shared.device(), &ctx, 320, 180)? };
        let td = D3D11_TEXTURE2D_DESC {
            Width: 320,
            Height: 180,
            MipLevels: 1,
            ArraySize: 1,
            Format: DXGI_FORMAT_NV12,
            SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
            Usage: D3D11_USAGE_DEFAULT,
            BindFlags: 0,
            CPUAccessFlags: 0,
            MiscFlags: 0,
        };
        let mut dxva_tex = None;
        unsafe { shared.device().CreateTexture2D(&td, None, Some(&mut dxva_tex))? };
        let dxva_tex = dxva_tex.unwrap();

        let s0 = unsafe { ring.copy_from_dxva(&dxva_tex, 0) }.expect("slot 0 lease");
        let s1 = unsafe { ring.copy_from_dxva(&dxva_tex, 0) }.expect("slot 1 lease");
        let s2 = unsafe { ring.copy_from_dxva(&dxva_tex, 0) }.expect("slot 2 lease");
        assert_ne!(s0.texture().as_raw(), s1.texture().as_raw());
        assert_ne!(s1.texture().as_raw(), s2.texture().as_raw());
        assert_ne!(s0.texture().as_raw(), s2.texture().as_raw());
        // Holding all 3 GPU surface leases must skip overwriting them; dropping s1 frees slot 1.
        drop(s1);
        let s_reused = unsafe { ring.copy_from_dxva(&dxva_tex, 0) }.expect("reused freed slot");
        assert!(!s_reused.texture().as_raw().is_null());
        drop((s0, s2, s_reused));

        // Verify VideoDecoder::decode_latest preserves caller PTS timestamps on timed output.
        let mut enc = MfH264Encoder::new(640, 360, 30, 4_000, false)?;
        let mut dec = MfH264Decoder::new()?;
        let bgra = vec![96u8; 640 * 360 * 4];
        let mut recycle = None;
        let mut observed_pts = Vec::new();
        for idx in 0..8u64 {
            let pts_us = 100_000 + idx * 33_333;
            let pkts = enc.encode_bgra(&bgra, 640, 360, 640 * 4, idx == 0)?;
            for pkt in pkts {
                if let Some((_out, out_pts)) = <MfH264Decoder as VideoDecoder>::decode_latest(
                    &mut dec,
                    &pkt.data,
                    pts_us,
                    ColorSpaceMode::Bt709Studio,
                    false,
                    &mut recycle,
                )? {
                    observed_pts.push(out_pts);
                }
            }
        }
        assert!(
            observed_pts.len() >= 2,
            "decode_latest must emit multiple timed frames: {observed_pts:?}"
        );
        // After the initial stream-format negotiation sample, MF preserves caller PTS timestamps.
        assert!(
            observed_pts.iter().skip(1).all(|&t| t >= 133_333),
            "timed output PTS must preserve sample timestamps: {observed_pts:?}"
        );
        Ok(())
    }
}
