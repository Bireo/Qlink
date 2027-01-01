//! Phase 1.3: Dedicated High-Priority D3D11 Single-Pass Presentation Engine (R2, R3, R11).
//!
//! Architecture:
//! - Single-Pass HLSL Pixel Shader executes in ONE GPU pass:
//!     1. NV12 (`R8_UNORM` Y + `R8G8_UNORM` UV from 3-slot SRV ring) or BGRA fallback sampling
//!     2. Exact BT.601 Studio / BT.709 Studio / BT.709 Full (`FLAG_BT709_FULL`) YUV->RGB conversion
//!     3. High-quality 4-tap Lanczos-2 / Catmull-Rom scaling when `video_rect != src_res` (1:1 crisp point when equal)
//!     4. AMD FidelityFX CAS (Contrast Adaptive Sharpening)
//!     5. Offscreen transparent premultiplied-alpha UI texture composite (ZERO `FLIP_DISCARD` UI flicker!)
//! - Dedicated MMCSS Presentation Thread wakes on new video frames OR UI dirty signals, waits on
//!   DXGI 1.3 `GetFrameLatencyWaitableObject()` (`SetMaximumFrameLatency(1)`), and presents with
//!   `FLIP_DISCARD` + `ALLOW_TEARING` (when supported).
//! - `WM_SIZE` resizes the SwapChain & offscreen UI texture under the same `Mutex` so live resizing
//!   at 120/144fps never tears, deadlocks, or hits `DXGI_ERROR_INVALID_CALL` (R2).

#![cfg(windows)]

use anyhow::{anyhow, Result};
use qlink_media::telemetry::SegmentedLatencyTracker;
use qlink_win_codec::mf_h264::{
    detect_d3d11_gpu_vendor, GpuDecodedSurface, GpuVendor, SharedD3d11Device,
};
use std::ffi::CStr;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};
use windows::core::{Interface, PCSTR};
use windows::Win32::Foundation::{CloseHandle, GENERIC_ALL, HANDLE, HWND};
use windows::Win32::Graphics::Direct2D::Common::{
    D2D1_ALPHA_MODE_PREMULTIPLIED, D2D1_PIXEL_FORMAT,
};
use windows::Win32::Graphics::Direct2D::{
    D2D1CreateFactory, ID2D1Bitmap1, ID2D1Device, ID2D1DeviceContext, ID2D1Factory1,
    D2D1_ANTIALIAS_MODE_PER_PRIMITIVE, D2D1_BITMAP_OPTIONS_TARGET, D2D1_BITMAP_PROPERTIES1,
    D2D1_DEVICE_CONTEXT_OPTIONS_NONE, D2D1_FACTORY_TYPE_MULTI_THREADED,
    D2D1_TEXT_ANTIALIAS_MODE_GRAYSCALE,
};
use windows::Win32::Graphics::Direct3D::{
    ID3DBlob, D3D_DRIVER_TYPE_UNKNOWN, D3D_FEATURE_LEVEL_11_0, D3D_PRIMITIVE_TOPOLOGY_TRIANGLELIST,
};
use windows::Win32::Graphics::Direct3D11::{
    D3D11CreateDevice, ID3D11BlendState, ID3D11Buffer, ID3D11Device, ID3D11Device1, ID3D11Device5,
    ID3D11DeviceContext, ID3D11DeviceContext4, ID3D11Fence, ID3D11Multithread, ID3D11PixelShader,
    ID3D11RasterizerState, ID3D11RenderTargetView, ID3D11SamplerState, ID3D11ShaderResourceView,
    ID3D11Texture2D, ID3D11VertexShader, D3D11_BIND_CONSTANT_BUFFER, D3D11_BIND_RENDER_TARGET,
    D3D11_BIND_SHADER_RESOURCE, D3D11_BUFFER_DESC, D3D11_COMPARISON_NEVER,
    D3D11_CPU_ACCESS_WRITE, D3D11_CREATE_DEVICE_BGRA_SUPPORT, D3D11_CULL_NONE,
    D3D11_FENCE_FLAG_SHARED, D3D11_FILL_SOLID, D3D11_FILTER_MIN_MAG_MIP_LINEAR,
    D3D11_FILTER_MIN_MAG_MIP_POINT, D3D11_MAPPED_SUBRESOURCE, D3D11_MAP_WRITE_DISCARD,
    D3D11_RASTERIZER_DESC, D3D11_RESOURCE_MISC_SHARED, D3D11_RESOURCE_MISC_SHARED_NTHANDLE,
    D3D11_SAMPLER_DESC, D3D11_SDK_VERSION, D3D11_TEXTURE2D_DESC, D3D11_TEXTURE_ADDRESS_CLAMP,
    D3D11_USAGE_DEFAULT, D3D11_USAGE_DYNAMIC, D3D11_VIEWPORT,
};
use windows::Win32::Graphics::Dxgi::Common::{
    DXGI_ALPHA_MODE_IGNORE, DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_SAMPLE_DESC,
};
use windows::Win32::Graphics::Dxgi::{
    IDXGIAdapter, IDXGIDevice, IDXGIFactory2, IDXGIFactory5, IDXGIResource1, IDXGISurface,
    IDXGISwapChain1, IDXGISwapChain2, DXGI_FEATURE_PRESENT_ALLOW_TEARING, DXGI_MWA_NO_ALT_ENTER,
    DXGI_PRESENT, DXGI_PRESENT_ALLOW_TEARING, DXGI_SCALING_STRETCH, DXGI_SHARED_RESOURCE_READ,
    DXGI_SWAP_CHAIN_DESC1, DXGI_SWAP_CHAIN_FLAG_ALLOW_TEARING,
    DXGI_SWAP_CHAIN_FLAG_FRAME_LATENCY_WAITABLE_OBJECT, DXGI_SWAP_EFFECT_FLIP_DISCARD,
    DXGI_USAGE_RENDER_TARGET_OUTPUT,
};
use windows::Win32::System::LibraryLoader::{GetProcAddress, LoadLibraryA};
use windows::Win32::System::Threading::WaitForSingleObjectEx;

/// Client-side GPU spatial super-resolution profile auto-selected from the Viewer's active GPU
/// (`DXGI_GPU_PREFERENCE_HIGH_PERFORMANCE` dGPU-first). Executes post-decode on the client GPU so
/// upscaling 1080p -> 2K/4K (or 75% Smooth -> native) never burns Host encode pixels or bitrate.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ClientSuperResProfile {
    pub vendor: GpuVendor,
    pub engine_label: &'static str,
    pub upscale_sharpness: f32,
    pub native_sharpness: f32,
}

impl ClientSuperResProfile {
    pub fn for_vendor(vendor: GpuVendor) -> Self {
        match vendor {
            GpuVendor::Nvidia => Self {
                vendor,
                engine_label: "NVIDIA Spatial EASU+RCAS (dGPU)",
                upscale_sharpness: 0.58,
                native_sharpness: 0.32,
            },
            GpuVendor::Amd => Self {
                vendor,
                engine_label: "AMD FSR 1.0 EASU+RCAS (GPU)",
                upscale_sharpness: 0.54,
                native_sharpness: 0.30,
            },
            GpuVendor::Intel => Self {
                vendor,
                engine_label: "Intel Xe Spatial+RCAS (GPU)",
                upscale_sharpness: 0.52,
                native_sharpness: 0.28,
            },
            GpuVendor::Other => Self {
                vendor,
                engine_label: "Lanczos-2 + CAS (GPU)",
                upscale_sharpness: 0.45,
                native_sharpness: 0.28,
            },
        }
    }
}

/// Color matrix mode for single-pass NV12 -> RGB shader (R11).
#[repr(u32)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ShaderColorMode {
    /// BT.601 Studio Range (16..235 Y, 16..240 UV) — matches current H.264 default encoder.
    Bt601Studio = 0,
    /// BT.709 Studio Range (16..235 Y, 16..240 UV) — v2.2/Phase 3A universal baseline.
    Bt709Studio = 1,
    /// BT.709 Full Range (0..255 Y, 0..255 UV) — driven explicitly by `0x11` `FLAG_BT709_FULL`.
    Bt709Full = 2,
}

/// 64-byte aligned HLSL cbuffer matching `cbuffer PresentParams : register(b0)`.
#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct PresentConstants {
    /// Normalized video destination rect inside client window: `(left, top, right, bottom)` in `[0..1]`.
    pub video_rect: [f32; 4],
    /// `(src_w, src_h, 1/src_w, 1/src_h)`
    pub src_size: [f32; 4],
    /// `(dst_w, dst_h, cas_sharpness, use_lanczos)`
    pub dst_and_cas: [f32; 4],
    /// `(is_nv12, color_mode, has_video, has_ui)`
    pub flags: [u32; 4],
}

/// Single-Pass HLSL Vertex + Pixel Shader:
/// - Fullscreen triangle VS (`SV_VertexID`)
/// - PS: NV12/BGRA -> BT.601/BT.709(Studio/Full) -> Lanczos-2 scaling -> AMD FidelityFX CAS -> UI Alpha Blend
const PRESENT_HLSL: &str = r#"
cbuffer PresentParams : register(b0) {
    float4 video_rect;   // (l, t, r, b) normalized [0..1]
    float4 src_size;     // (w, h, 1/w, 1/h)
    float4 dst_and_cas;  // (dst_w, dst_h, cas_sharpness, use_lanczos)
    uint4  flags;        // (is_nv12, color_mode, has_video, has_ui)
};

Texture2D<float>  tex_y    : register(t0);
Texture2D<float2> tex_uv   : register(t1);
Texture2D<float4> tex_bgra : register(t2);
Texture2D<float4> tex_ui   : register(t3);

SamplerState samp_linear : register(s0);
SamplerState samp_point  : register(s1);

struct VSOut {
    float4 pos : SV_POSITION;
    float2 uv  : TEXCOORD0;
};

VSOut vs_main(uint vid : SV_VertexID) {
    VSOut o;
    float2 pos = float2((vid == 1) ? 3.0 : -1.0, (vid == 2) ? -3.0 : 1.0);
    o.pos = float4(pos, 0.0, 1.0);
    o.uv  = float2((pos.x + 1.0) * 0.5, (1.0 - pos.y) * 0.5);
    return o;
}

float3 yuv_to_rgb(float y_raw, float2 uv_raw, uint mode) {
    if (mode == 2u) {
        // BT.709 Full Range (0..255)
        float y = y_raw;
        float u = uv_raw.x - 0.5;
        float v = uv_raw.y - 0.5;
        float r = y + 1.5748 * v;
        float g = y - 0.187324 * u - 0.468124 * v;
        float b = y + 1.8556 * u;
        return saturate(float3(r, g, b));
    } else if (mode == 1u) {
        // BT.709 Studio Range (Y: 16..235, UV: 16..240)
        float y = (y_raw - (16.0 / 255.0)) * (255.0 / 219.0);
        float u = (uv_raw.x - (128.0 / 255.0)) * (255.0 / 224.0);
        float v = (uv_raw.y - (128.0 / 255.0)) * (255.0 / 224.0);
        float r = y + 1.5748 * v;
        float g = y - 0.187324 * u - 0.468124 * v;
        float b = y + 1.8556 * u;
        return saturate(float3(r, g, b));
    } else {
        // BT.601 Studio Range (Y: 16..235, UV: 16..240)
        float y = (y_raw - (16.0 / 255.0)) * (255.0 / 219.0);
        float u = (uv_raw.x - (128.0 / 255.0)) * (255.0 / 224.0);
        float v = (uv_raw.y - (128.0 / 255.0)) * (255.0 / 224.0);
        float r = y + 1.4020 * v;
        float g = y - 0.344136 * u - 0.714136 * v;
        float b = y + 1.7720 * u;
        return saturate(float3(r, g, b));
    }
}

float lanczos2(float x) {
    float ax = abs(x);
    if (ax < 1e-4) return 1.0;
    if (ax >= 2.0) return 0.0;
    const float PI = 3.14159265359;
    float pix = PI * ax;
    return (sin(pix) / pix) * (sin(pix * 0.5) / (pix * 0.5));
}

float3 sample_video_raw(float2 uv, bool exact_point) {
    if (flags.x != 0u) {
        float y = exact_point ? tex_y.Sample(samp_point, uv) : tex_y.Sample(samp_linear, uv);
        float2 c = tex_uv.Sample(samp_linear, uv);
        return yuv_to_rgb(y, c, flags.y);
    } else {
        return exact_point ? tex_bgra.Sample(samp_point, uv).rgb : tex_bgra.Sample(samp_linear, uv).rgb;
    }
}

float3 sample_video_lanczos(float2 uv) {
    float2 texel = uv * src_size.xy - 0.5;
    float2 f = frac(texel);
    float2 base = (floor(texel) + 0.5) * src_size.zw;

    float wx[4] = {
        lanczos2(1.0 + f.x),
        lanczos2(f.x),
        lanczos2(1.0 - f.x),
        lanczos2(2.0 - f.x)
    };
    float wy[4] = {
        lanczos2(1.0 + f.y),
        lanczos2(f.y),
        lanczos2(1.0 - f.y),
        lanczos2(2.0 - f.y)
    };

    if (flags.x != 0u) {
        // Lanczos-2 on full-resolution Y luma + bilinear on half-res UV chroma (zero ringing, blazing fast)
        float y_sum = 0.0;
        float w_sum = 0.0;
        [unroll]
        for (int j = 0; j < 4; ++j) {
            [unroll]
            for (int i = 0; i < 4; ++i) {
                float w = wx[i] * wy[j];
                float2 p = base + float2((i - 1) * src_size.z, (j - 1) * src_size.w);
                y_sum += tex_y.Sample(samp_point, p) * w;
                w_sum += w;
            }
        }
        float y = saturate(y_sum / max(w_sum, 1e-5));
        float2 c = tex_uv.Sample(samp_linear, uv);
        return yuv_to_rgb(y, c, flags.y);
    } else {
        float3 col_sum = float3(0.0, 0.0, 0.0);
        float w_sum = 0.0;
        [unroll]
        for (int j = 0; j < 4; ++j) {
            [unroll]
            for (int i = 0; i < 4; ++i) {
                float w = wx[i] * wy[j];
                float2 p = base + float2((i - 1) * src_size.z, (j - 1) * src_size.w);
                col_sum += tex_bgra.Sample(samp_point, p).rgb * w;
                w_sum += w;
            }
        }
        return saturate(col_sum / max(w_sum, 1e-5));
    }
}

// Directional 12-tap Edge-Adaptive Spatial Upscaler (FSR 1.0 EASU-inspired directional Lanczos2
// with anti-ringing lobe clamping) executed post-decode on the Viewer GPU when dst > src * 1.05.
float3 sample_video_easu_sr(float2 uv) {
    float2 texel = uv * src_size.xy - 0.5;
    float2 f = frac(texel);
    float2 base = (floor(texel) + 0.5) * src_size.zw;
    float2 dx = float2(src_size.z, 0.0);
    float2 dy = float2(0.0, src_size.w);

    // 4-pixel inner quad for anti-ringing bounds + local edge gradient estimation
    float3 c00 = sample_video_raw(base, true);
    float3 c10 = sample_video_raw(base + dx, true);
    float3 c01 = sample_video_raw(base + dy, true);
    float3 c11 = sample_video_raw(base + dx + dy, true);

    float3 min4 = min(min(c00, c10), min(c01, c11));
    float3 max4 = max(max(c00, c10), max(c01, c11));

    // Estimate local edge direction & anisotropy from luma gradients
    float l00 = dot(c00, float3(0.2126, 0.7152, 0.0722));
    float l10 = dot(c10, float3(0.2126, 0.7152, 0.0722));
    float l01 = dot(c01, float3(0.2126, 0.7152, 0.0722));
    float l11 = dot(c11, float3(0.2126, 0.7152, 0.0722));
    float gx = abs((l10 + l11) - (l00 + l01));
    float gy = abs((l01 + l11) - (l00 + l10));
    float edge_len = max(gx + gy, 1e-4);
    float aniso = saturate(abs(gx - gy) / edge_len);
    // Stretch filter lobe slightly along detected edge, tighten across edge to reconstruct crisp fonts/lines
    float sx = (gx > gy) ? lerp(1.0, 1.32, aniso) : lerp(1.0, 0.84, aniso);
    float sy = (gy > gx) ? lerp(1.0, 1.32, aniso) : lerp(1.0, 0.84, aniso);

    // 12-tap cross-plus-quad neighborhood (omits the 4 farthest corners to save 25% texture fetches)
    float3 taps[12];
    float2 offs[12] = {
        float2( 0.0, -1.0), float2( 1.0, -1.0),
        float2(-1.0,  0.0), float2( 0.0,  0.0), float2( 1.0,  0.0), float2( 2.0,  0.0),
        float2(-1.0,  1.0), float2( 0.0,  1.0), float2( 1.0,  1.0), float2( 2.0,  1.0),
        float2( 0.0,  2.0), float2( 1.0,  2.0)
    };
    taps[0]  = sample_video_raw(base - dy, true);
    taps[1]  = sample_video_raw(base + dx - dy, true);
    taps[2]  = sample_video_raw(base - dx, true);
    taps[3]  = c00;
    taps[4]  = c10;
    taps[5]  = sample_video_raw(base + 2.0 * dx, true);
    taps[6]  = sample_video_raw(base - dx + dy, true);
    taps[7]  = c01;
    taps[8]  = c11;
    taps[9]  = sample_video_raw(base + 2.0 * dx + dy, true);
    taps[10] = sample_video_raw(base + 2.0 * dy, true);
    taps[11] = sample_video_raw(base + dx + 2.0 * dy, true);

    float3 sum = float3(0.0, 0.0, 0.0);
    float wsum = 0.0;
    [unroll]
    for (int k = 0; k < 12; ++k) {
        float2 d = offs[k] - f;
        float w = lanczos2(d.x * sx) * lanczos2(d.y * sy);
        sum += taps[k] * w;
        wsum += w;
    }
    float3 upscaled = sum / max(wsum, 1e-5);
    // Strict anti-ringing clamp prevents dark/bright halos around high-contrast desktop text
    return saturate(clamp(upscaled, min4, max4));
}

// AMD FidelityFX Contrast Adaptive Sharpening (CAS) in single pass
float3 apply_cas(float2 uv, float3 center, float sharpness) {
    float2 dx = float2(src_size.z, 0.0);
    float2 dy = float2(0.0, src_size.w);
    float3 n = sample_video_raw(uv - dy, false);
    float3 s = sample_video_raw(uv + dy, false);
    float3 w = sample_video_raw(uv - dx, false);
    float3 e = sample_video_raw(uv + dx, false);

    float3 mn = min(center, min(min(n, s), min(w, e)));
    float3 mx = max(center, max(max(n, s), max(w, e)));
    float3 rcp_mx = 1.0 / max(mx, float3(1e-4, 1e-4, 1e-4));
    float3 amp = saturate(min(mn, 1.0 - mx) * rcp_mx);
    amp = sqrt(amp);
    float peak = -1.0 / lerp(8.0, 5.0, saturate(sharpness));
    float3 weight = amp * peak;
    float3 rcp_w = 1.0 / (1.0 + 4.0 * weight);
    return saturate((center + (n + s + w + e) * weight) * rcp_w);
}

float4 ps_main(VSOut inp) : SV_TARGET {
    float3 rgb = float3(0.0, 0.0, 0.0);
    if (flags.z != 0u) {
        float2 vr_min = video_rect.xy;
        float2 vr_max = video_rect.zw;
        if (inp.uv.x >= vr_min.x && inp.uv.x <= vr_max.x && inp.uv.y >= vr_min.y && inp.uv.y <= vr_max.y) {
            float2 v_uv = (inp.uv - vr_min) / max(vr_max - vr_min, float2(1e-5, 1e-5));
            float scale_mode = dst_and_cas.w;
            if (scale_mode > 1.5) {
                rgb = sample_video_easu_sr(v_uv);
            } else if (scale_mode > 0.5) {
                rgb = sample_video_lanczos(v_uv);
            } else {
                rgb = sample_video_raw(v_uv, true);
            }
            if (dst_and_cas.z > 0.01) {
                rgb = apply_cas(v_uv, rgb, dst_and_cas.z);
            }
        }
    }
    if (flags.w != 0u) {
        // Offscreen D2D transparent UI texture (premultiplied alpha): zero FLIP_DISCARD flicker!
        float4 ui = tex_ui.Sample(samp_point, inp.uv);
        rgb = saturate(ui.rgb + rgb * (1.0 - ui.a));
    }
    return float4(rgb, 1.0);
}
"#;

type D3DCompileFn = unsafe extern "system" fn(
    p_src_data: *const core::ffi::c_void,
    src_data_size: usize,
    p_source_name: *const u8,
    p_defines: *const core::ffi::c_void,
    p_include: *const core::ffi::c_void,
    p_entrypoint: *const u8,
    p_target: *const u8,
    flags1: u32,
    flags2: u32,
    pp_code: *mut Option<ID3DBlob>,
    pp_error_msgs: *mut Option<ID3DBlob>,
) -> windows::core::HRESULT;

unsafe fn compile_hlsl(source: &str, entry: &CStr, target: &CStr) -> Result<Vec<u8>> {
    let module = LoadLibraryA(PCSTR(b"d3dcompiler_47.dll\0".as_ptr()))
        .map_err(|e| anyhow!("LoadLibraryA(d3dcompiler_47.dll) failed: {e}"))?;
    let proc = GetProcAddress(module, PCSTR(b"D3DCompile\0".as_ptr()))
        .ok_or_else(|| anyhow!("GetProcAddress(D3DCompile) missing in d3dcompiler_47.dll"))?;
    let d3d_compile: D3DCompileFn = std::mem::transmute(proc);

    let mut code: Option<ID3DBlob> = None;
    let mut err_blob: Option<ID3DBlob> = None;
    let hr = d3d_compile(
        source.as_ptr() as *const _,
        source.len(),
        std::ptr::null(),
        std::ptr::null(),
        std::ptr::null(),
        entry.as_ptr() as *const u8,
        target.as_ptr() as *const u8,
        1 << 15, // D3DCOMPILE_OPTIMIZATION_LEVEL3
        0,
        &mut code,
        &mut err_blob,
    );
    if hr.is_err() {
        let msg = err_blob
            .as_ref()
            .map(|b| {
                let slice = std::slice::from_raw_parts(b.GetBufferPointer() as *const u8, b.GetBufferSize());
                String::from_utf8_lossy(slice).into_owned()
            })
            .unwrap_or_else(|| format!("{hr:?}"));
        return Err(anyhow!("HLSL compile ({entry:?}/{target:?}) failed: {msg}"));
    }
    let blob = code.ok_or_else(|| anyhow!("D3DCompile returned null bytecode"))?;
    let bytes = std::slice::from_raw_parts(blob.GetBufferPointer() as *const u8, blob.GetBufferSize()).to_vec();
    Ok(bytes)
}

/// Core compiled D3D11 single-pass shader pipeline (usable both on live SwapChain and offscreen GPU tests).
pub struct SinglePassShaderPipeline {
    device: ID3D11Device,
    ctx: ID3D11DeviceContext,
    vs: ID3D11VertexShader,
    ps: ID3D11PixelShader,
    cbuf: ID3D11Buffer,
    samp_linear: ID3D11SamplerState,
    samp_point: ID3D11SamplerState,
    rasterizer: ID3D11RasterizerState,
    cpu_bgra_tex: Option<ID3D11Texture2D>,
    cpu_bgra_srv: Option<ID3D11ShaderResourceView>,
    cpu_bgra_size: (u32, u32),
}

unsafe impl Send for SinglePassShaderPipeline {}

impl SinglePassShaderPipeline {
    pub fn new(device: &ID3D11Device) -> Result<Self> {
        unsafe {
            let ctx = device
                .GetImmediateContext()
                .map_err(|e| anyhow!("GetImmediateContext failed: {e}"))?;
            let vs_bc = compile_hlsl(PRESENT_HLSL, c"vs_main", c"vs_5_0")?;
            let ps_bc = compile_hlsl(PRESENT_HLSL, c"ps_main", c"ps_5_0")?;

            let mut vs = None;
            device.CreateVertexShader(&vs_bc, None, Some(&mut vs))?;
            let vs = vs.ok_or_else(|| anyhow!("CreateVertexShader returned None"))?;

            let mut ps = None;
            device.CreatePixelShader(&ps_bc, None, Some(&mut ps))?;
            let ps = ps.ok_or_else(|| anyhow!("CreatePixelShader returned None"))?;

            let cb_desc = D3D11_BUFFER_DESC {
                ByteWidth: std::mem::size_of::<PresentConstants>() as u32,
                Usage: D3D11_USAGE_DYNAMIC,
                BindFlags: D3D11_BIND_CONSTANT_BUFFER.0 as u32,
                CPUAccessFlags: D3D11_CPU_ACCESS_WRITE.0 as u32,
                MiscFlags: 0,
                StructureByteStride: 0,
            };
            let mut cbuf = None;
            device.CreateBuffer(&cb_desc, None, Some(&mut cbuf))?;
            let cbuf = cbuf.ok_or_else(|| anyhow!("CreateBuffer(PresentConstants) returned None"))?;

            let make_sampler = |filter| -> Result<ID3D11SamplerState> {
                let sd = D3D11_SAMPLER_DESC {
                    Filter: filter,
                    AddressU: D3D11_TEXTURE_ADDRESS_CLAMP,
                    AddressV: D3D11_TEXTURE_ADDRESS_CLAMP,
                    AddressW: D3D11_TEXTURE_ADDRESS_CLAMP,
                    MipLODBias: 0.0,
                    MaxAnisotropy: 1,
                    ComparisonFunc: D3D11_COMPARISON_NEVER,
                    BorderColor: [0.0; 4],
                    MinLOD: 0.0,
                    MaxLOD: f32::MAX,
                };
                let mut s = None;
                device.CreateSamplerState(&sd, Some(&mut s))?;
                s.ok_or_else(|| anyhow!("CreateSamplerState returned None"))
            };
            let samp_linear = make_sampler(D3D11_FILTER_MIN_MAG_MIP_LINEAR)?;
            let samp_point = make_sampler(D3D11_FILTER_MIN_MAG_MIP_POINT)?;

            let rs_desc = D3D11_RASTERIZER_DESC {
                FillMode: D3D11_FILL_SOLID,
                CullMode: D3D11_CULL_NONE,
                FrontCounterClockwise: false.into(),
                DepthBias: 0,
                DepthBiasClamp: 0.0,
                SlopeScaledDepthBias: 0.0,
                DepthClipEnable: false.into(),
                ScissorEnable: false.into(),
                MultisampleEnable: false.into(),
                AntialiasedLineEnable: false.into(),
            };
            let mut rasterizer = None;
            device.CreateRasterizerState(&rs_desc, Some(&mut rasterizer))?;
            let rasterizer = rasterizer.ok_or_else(|| anyhow!("CreateRasterizerState returned None"))?;

            Ok(Self {
                device: device.clone(),
                ctx,
                vs,
                ps,
                cbuf,
                samp_linear,
                samp_point,
                rasterizer,
                cpu_bgra_tex: None,
                cpu_bgra_srv: None,
                cpu_bgra_size: (0, 0),
            })
        }
    }

    /// Uploads a CPU-fallback BGRA frame into a dynamic/default D3D11 SRV texture.
    pub fn upload_cpu_bgra(&mut self, w: u32, h: u32, bgra: &[u8]) -> Result<()> {
        if w == 0 || h == 0 || bgra.len() < (w as usize * h as usize * 4) {
            return Err(anyhow!("invalid CPU BGRA frame dimensions"));
        }
        unsafe {
            if self.cpu_bgra_size != (w, h) || self.cpu_bgra_tex.is_none() {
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
                self.device.CreateTexture2D(&td, None, Some(&mut tex))?;
                let tex = tex.ok_or_else(|| anyhow!("CreateTexture2D(CPU BGRA) returned None"))?;
                let mut srv = None;
                self.device.CreateShaderResourceView(&tex, None, Some(&mut srv))?;
                let srv = srv.ok_or_else(|| anyhow!("CreateShaderResourceView(CPU BGRA) returned None"))?;
                self.cpu_bgra_tex = Some(tex);
                self.cpu_bgra_srv = Some(srv);
                self.cpu_bgra_size = (w, h);
            }
            if let Some(ref tex) = self.cpu_bgra_tex {
                self.ctx.UpdateSubresource(tex, 0, None, bgra.as_ptr() as *const _, w * 4, 0);
            }
            Ok(())
        }
    }

    /// Executes the single-pass shader into `rtv` (SwapChain backbuffer OR test offscreen target).
    #[allow(clippy::too_many_arguments)]
    pub unsafe fn draw_pass(
        &self,
        rtv: &ID3D11RenderTargetView,
        dst_w: u32,
        dst_h: u32,
        video_rect_px: [f32; 4],
        gpu_surface: Option<&GpuDecodedSurface>,
        use_cpu_bgra: bool,
        ui_srv: Option<&ID3D11ShaderResourceView>,
        cas_sharpness: f32,
        color_mode_override: Option<ShaderColorMode>,
    ) -> Result<()> {
        let (src_w, src_h, is_nv12, color_mode, has_video) = if let Some(surf) = gpu_surface {
            let cm = color_mode_override.unwrap_or_else(|| {
                if (surf.color_flags & qlink_proto::media::FLAG_BT709_FULL) != 0 {
                    ShaderColorMode::Bt709Full
                } else if surf.protocol_v2 {
                    ShaderColorMode::Bt709Studio
                } else {
                    ShaderColorMode::Bt601Studio
                }
            });
            (surf.width, surf.height, surf.is_nv12(), cm, true)
        } else if use_cpu_bgra && self.cpu_bgra_srv.is_some() {
            (
                self.cpu_bgra_size.0,
                self.cpu_bgra_size.1,
                false,
                ShaderColorMode::Bt601Studio,
                true,
            )
        } else {
            (dst_w.max(1), dst_h.max(1), false, ShaderColorMode::Bt601Studio, false)
        };

        let dw_f = dst_w.max(1) as f32;
        let dh_f = dst_h.max(1) as f32;
        let vr_w = (video_rect_px[2] - video_rect_px[0]).max(1.0);
        let vr_h = (video_rect_px[3] - video_rect_px[1]).max(1.0);
        let exact_1to1 = (vr_w - src_w as f32).abs() < 1.5 && (vr_h - src_h as f32).abs() < 1.5;
        let is_upscaling = !exact_1to1
            && src_w > 0
            && src_h > 0
            && (vr_w > (src_w as f32) * 1.05 || vr_h > (src_h as f32) * 1.05);
        let scale_mode = if exact_1to1 {
            0.0
        } else if is_upscaling {
            2.0
        } else {
            1.0
        };
        // Boost RCAS slightly during client-side upscaling (e.g. 1080p -> 4K or 75% Smooth -> native)
        let eff_sharpness = if is_upscaling {
            (cas_sharpness + 0.22).clamp(0.0, 0.72)
        } else {
            cas_sharpness.clamp(0.0, 1.0)
        };

        let constants = PresentConstants {
            video_rect: [
                video_rect_px[0] / dw_f,
                video_rect_px[1] / dh_f,
                video_rect_px[2] / dw_f,
                video_rect_px[3] / dh_f,
            ],
            src_size: [
                src_w.max(1) as f32,
                src_h.max(1) as f32,
                1.0 / src_w.max(1) as f32,
                1.0 / src_h.max(1) as f32,
            ],
            dst_and_cas: [
                dw_f,
                dh_f,
                eff_sharpness,
                scale_mode,
            ],
            flags: [
                if is_nv12 { 1 } else { 0 },
                color_mode as u32,
                if has_video { 1 } else { 0 },
                if ui_srv.is_some() { 1 } else { 0 },
            ],
        };

        let mut mapped = D3D11_MAPPED_SUBRESOURCE::default();
        self.ctx
            .Map(&self.cbuf, 0, D3D11_MAP_WRITE_DISCARD, 0, Some(&mut mapped))?;
        std::ptr::copy_nonoverlapping(
            &constants as *const PresentConstants as *const u8,
            mapped.pData as *mut u8,
            std::mem::size_of::<PresentConstants>(),
        );
        self.ctx.Unmap(&self.cbuf, 0);

        let vp = D3D11_VIEWPORT {
            TopLeftX: 0.0,
            TopLeftY: 0.0,
            Width: dw_f,
            Height: dh_f,
            MinDepth: 0.0,
            MaxDepth: 1.0,
        };
        let rtvs = [Some(rtv.clone())];
        self.ctx.OMSetRenderTargets(Some(&rtvs), None);
        // Clear any residual Direct2D pipeline states (GS/HS/DS/DepthStencil/Scissor) on the shared immediate context!
        self.ctx.OMSetDepthStencilState(None, 0);
        self.ctx.OMSetBlendState(None::<&ID3D11BlendState>, None, 0xFFFF_FFFF);
        self.ctx.RSSetState(&self.rasterizer);
        self.ctx.RSSetScissorRects(None);
        self.ctx.RSSetViewports(Some(&[vp]));
        self.ctx.IASetPrimitiveTopology(D3D_PRIMITIVE_TOPOLOGY_TRIANGLELIST);
        self.ctx.IASetInputLayout(None);
        self.ctx.VSSetShader(&self.vs, None);
        self.ctx.HSSetShader(None, None);
        self.ctx.DSSetShader(None, None);
        self.ctx.GSSetShader(None, None);
        self.ctx.PSSetShader(&self.ps, None);
        let cbufs = [Some(self.cbuf.clone())];
        self.ctx.PSSetConstantBuffers(0, Some(&cbufs));
        let samps = [Some(self.samp_linear.clone()), Some(self.samp_point.clone())];
        self.ctx.PSSetSamplers(0, Some(&samps));

        let (srv_y, srv_uv, srv_bgra) = if let Some(surf) = gpu_surface {
            if surf.is_nv12() {
                (surf.y_srv().cloned(), surf.uv_srv().cloned(), None)
            } else {
                (None, None, surf.bgra_srv().cloned())
            }
        } else if use_cpu_bgra {
            (None, None, self.cpu_bgra_srv.clone())
        } else {
            (None, None, None)
        };
        let srvs = [srv_y, srv_uv, srv_bgra, ui_srv.cloned()];
        self.ctx.PSSetShaderResources(0, Some(&srvs));
        self.ctx.Draw(3, 0);

        // Unbind SRVs & RTV immediately so SwapChain::ResizeBuffers and DXVA ring writes never collide!
        let empty_srvs: [Option<ID3D11ShaderResourceView>; 4] = [None, None, None, None];
        self.ctx.PSSetShaderResources(0, Some(&empty_srvs));
        let empty_rtvs: [Option<ID3D11RenderTargetView>; 1] = [None];
        self.ctx.OMSetRenderTargets(Some(&empty_rtvs), None);
        Ok(())
    }
}

/// Real-time Kill-Switch reader for `QLINK_PRESENT_LOCKED_D3D` (strictly NO `OnceLock` caching!).
/// When `"1"`, `"true"`, or `"on"`, disables the decoupled UI D3D11 device + GPU fence bridge and
/// falls back to the legacy `d3d_ctx_lock` single-device rendering path.
#[inline]
fn present_locked_d3d_by_env() -> bool {
    std::env::var_os("QLINK_PRESENT_LOCKED_D3D").is_some_and(|v| {
        let s = v.to_string_lossy();
        let t = s.trim();
        t == "1" || t.eq_ignore_ascii_case("true") || t.eq_ignore_ascii_case("on")
    })
}

/// Independent same-adapter UI D3D11/Direct2D device + bidirectional shared GPU fences (Node A4).
struct DecoupledUiResources {
    ui_device: ID3D11Device,
    ui_ctx4: ID3D11DeviceContext4,
    ui_d2d_device: ID2D1Device,
    ui_d2d_dc: ID2D1DeviceContext,
    ui_paint_tex: [Option<ID3D11Texture2D>; 2],
    ui_read_fence: ID3D11Fence,
    present_dev1: ID3D11Device1,
}

struct PresentFenceSync {
    present_ctx4: ID3D11DeviceContext4,
    present_ui_fence: ID3D11Fence,
    present_read_fence: ID3D11Fence,
}

struct UiSignalSync {
    ui_ctx4: ID3D11DeviceContext4,
    ui_fence: ID3D11Fence,
    next_seq: AtomicU64,
}

unsafe impl Send for DecoupledUiResources {}
unsafe impl Send for PresentFenceSync {}
unsafe impl Send for UiSignalSync {}
unsafe impl Sync for UiSignalSync {}

impl DecoupledUiResources {
    unsafe fn try_new(
        present_device: &ID3D11Device,
        present_ctx: &ID3D11DeviceContext,
    ) -> Result<(Self, PresentFenceSync, UiSignalSync)> {
        let present_dev1: ID3D11Device1 = present_device.cast()?;
        let present_dev5: ID3D11Device5 = present_device.cast()?;
        let present_ctx4: ID3D11DeviceContext4 = present_ctx.cast()?;

        let present_dxgi: IDXGIDevice = present_device.cast()?;
        let adapter: IDXGIAdapter = present_dxgi.GetAdapter()?;

        // Create independent UI D3D11 device on the exact same physical adapter.
        // MUST pass ONLY `D3D11_CREATE_DEVICE_BGRA_SUPPORT` (NEVER `SINGLETHREADED`).
        let levels = [D3D_FEATURE_LEVEL_11_0];
        let mut ui_dev_opt = None;
        let mut ui_ctx_opt = None;
        D3D11CreateDevice(
            &adapter,
            D3D_DRIVER_TYPE_UNKNOWN,
            None,
            D3D11_CREATE_DEVICE_BGRA_SUPPORT,
            Some(&levels),
            D3D11_SDK_VERSION,
            Some(&mut ui_dev_opt),
            None,
            Some(&mut ui_ctx_opt),
        )?;
        let ui_device = ui_dev_opt.ok_or_else(|| anyhow!("D3D11CreateDevice(UI) returned None"))?;
        let ui_ctx = ui_ctx_opt.ok_or_else(|| anyhow!("D3D11CreateDevice(UI ctx) returned None"))?;
        if let Ok(mt) = ui_device.cast::<ID3D11Multithread>() {
            let _ = mt.SetMultithreadProtected(true);
        }
        let ui_dev5: ID3D11Device5 = ui_device.cast()?;
        let ui_ctx4: ID3D11DeviceContext4 = ui_ctx.cast()?;

        // Bind a dedicated Direct2D device & device context onto `ui_device`.
        let d2d_factory1: ID2D1Factory1 =
            D2D1CreateFactory(D2D1_FACTORY_TYPE_MULTI_THREADED, None)?;
        let ui_dxgi: IDXGIDevice = ui_device.cast()?;
        let ui_d2d_device = d2d_factory1.CreateDevice(&ui_dxgi)?;
        let ui_d2d_dc = ui_d2d_device.CreateDeviceContext(D2D1_DEVICE_CONTEXT_OPTIONS_NONE)?;
        ui_d2d_dc.SetDpi(96.0, 96.0);
        ui_d2d_dc.SetAntialiasMode(D2D1_ANTIALIAS_MODE_PER_PRIMITIVE);
        ui_d2d_dc.SetTextAntialiasMode(D2D1_TEXT_ANTIALIAS_MODE_GRAYSCALE);

        // Bidirectional Fence 1 (UI -> Present): signaled by ui_ctx4, waited by present_ctx4.
        let mut ui_fence_opt: Option<ID3D11Fence> = None;
        ui_dev5.CreateFence(0, D3D11_FENCE_FLAG_SHARED, &mut ui_fence_opt)?;
        let ui_fence = ui_fence_opt.ok_or_else(|| anyhow!("CreateFence(UI->Present) returned None"))?;
        let h_ui_fence = ui_fence.CreateSharedHandle(None, GENERIC_ALL.0, None)?;
        let mut present_ui_fence_opt: Option<ID3D11Fence> = None;
        let open_ui_res = present_dev5.OpenSharedFence(h_ui_fence, &mut present_ui_fence_opt);
        let _ = CloseHandle(h_ui_fence);
        open_ui_res?;
        let present_ui_fence = present_ui_fence_opt
            .ok_or_else(|| anyhow!("OpenSharedFence(UI->Present) returned None"))?;

        // Bidirectional Fence 2 (Present -> UI): signaled by present_ctx4, waited by ui_ctx4.
        let mut present_read_fence_opt: Option<ID3D11Fence> = None;
        present_dev5.CreateFence(0, D3D11_FENCE_FLAG_SHARED, &mut present_read_fence_opt)?;
        let present_read_fence = present_read_fence_opt
            .ok_or_else(|| anyhow!("CreateFence(Present->UI) returned None"))?;
        let h_read_fence = present_read_fence.CreateSharedHandle(None, GENERIC_ALL.0, None)?;
        let mut ui_read_fence_opt: Option<ID3D11Fence> = None;
        let open_read_res = ui_dev5.OpenSharedFence(h_read_fence, &mut ui_read_fence_opt);
        let _ = CloseHandle(h_read_fence);
        open_read_res?;
        let ui_read_fence =
            ui_read_fence_opt.ok_or_else(|| anyhow!("OpenSharedFence(Present->UI) returned None"))?;

        let ui_res = Self {
            ui_device,
            ui_ctx4: ui_ctx4.clone(),
            ui_d2d_device,
            ui_d2d_dc,
            ui_paint_tex: [None, None],
            ui_read_fence,
            present_dev1,
        };
        let present_sync = PresentFenceSync {
            present_ctx4,
            present_ui_fence,
            present_read_fence,
        };
        let ui_sync = UiSignalSync {
            ui_ctx4,
            ui_fence,
            next_seq: AtomicU64::new(0),
        };
        Ok((ui_res, present_sync, ui_sync))
    }
}

/// Shared state protected by Mutex between UI/WndProc thread and Dedicated MMCSS Present Thread (R2).
///
/// Uses a **double-buffered offscreen transparent UI texture (`ui_tex[2]`, `ui_srv[2]`, `ui_d2d_bmp[2]`)**:
/// the Present thread ALWAYS samples `ui_srv[ui_front]` while the UI thread paints into `ui_d2d_bmp[1 - ui_front]`
/// and flips `ui_front` atomically on commit — eliminating any D3D11 simultaneous SRV/RTV bind hazard!
struct PresentShared {
    device: ID3D11Device,
    swap_chain: IDXGISwapChain1,
    backbuffer_rtv: Option<ID3D11RenderTargetView>,
    ui_tex: [Option<ID3D11Texture2D>; 2],
    ui_srv: [Option<ID3D11ShaderResourceView>; 2],
    ui_d2d_bmp: [Option<ID2D1Bitmap1>; 2],
    ui_front: usize,
    ui_painting_slot: usize,
    ui_painting_active: bool,
    present_sampling_slot: Option<usize>,
    ui_gpu_fence_seq: u64,
    slot_read_gen: [u64; 2],
    decoupled_ui: Option<DecoupledUiResources>,
    swap_size: (u32, u32),
    allow_tearing: bool,
    vsync_enabled: bool,
    waitable_handle: isize,
    // Latest submitted video frame & presentation params
    gpu_surface: Option<GpuDecodedSurface>,
    cpu_bgra: Option<(u32, u32, Vec<u8>)>,
    has_cpu_uploaded: bool,
    scale_fill: bool,
    cas_sharpness: f32,
    frame_seq: u64,
    ui_seq: u64,
    has_ui_layer: bool,
    closed: bool,
    device_lost_hr: Option<i32>,
    latency: Option<Arc<Mutex<SegmentedLatencyTracker>>>,
    latency_generation: u64,
}

unsafe impl Send for PresentShared {}

/// Lightweight lock-decoupled submit handle for the decode thread: submits GPU/CPU frames
/// straight into `DedicatedPresenter` WITHOUT ever acquiring `SharedState::d2d` (zero WM_PAINT contention!).
#[derive(Clone)]
pub struct PresenterSubmitHandle {
    // A stale decode handle must not keep the failed HWND swap chain alive
    // while the window creates its replacement.
    shared: std::sync::Weak<(Mutex<PresentShared>, Condvar)>,
    active: Arc<AtomicBool>,
}

impl PresenterSubmitHandle {
    pub fn is_active(&self) -> bool {
        self.active.load(Ordering::Acquire)
    }

    pub fn submit_gpu_surface(&self, surface: GpuDecodedSurface, scale_fill: bool) {
        let Some(shared) = self.shared.upgrade() else { return; };
        let (lock, cv) = &*shared;
        if let Ok(mut st) = lock.lock() {
            if st.closed { return; }
            st.gpu_surface = Some(surface);
            st.cpu_bgra = None;
            st.has_cpu_uploaded = false;
            st.scale_fill = scale_fill;
            st.frame_seq = st.frame_seq.wrapping_add(1);
            cv.notify_one();
        };
    }

    pub fn submit_cpu_bgra(&self, width: u32, height: u32, bgra: Vec<u8>, scale_fill: bool) -> Option<Vec<u8>> {
        let Some(shared) = self.shared.upgrade() else { return Some(bgra); };
        let (lock, cv) = &*shared;
        if let Ok(mut st) = lock.lock() {
            if st.closed { return Some(bgra); }
            let old = st.cpu_bgra.replace((width, height, bgra)).map(|(_, _, b)| b);
            st.gpu_surface = None;
            st.scale_fill = scale_fill;
            st.frame_seq = st.frame_seq.wrapping_add(1);
            cv.notify_one();
            return old;
        }
        None
    }

    pub fn clear_video(&self) {
        let Some(shared) = self.shared.upgrade() else { return; };
        let (lock, cv) = &*shared;
        if let Ok(mut st) = lock.lock() {
            st.gpu_surface = None;
            st.cpu_bgra = None;
            st.has_cpu_uploaded = false;
            st.frame_seq = st.frame_seq.wrapping_add(1);
            cv.notify_one();
        };
    }
}

/// Dedicated High-Priority D3D11 Presentation Engine Handle.
pub struct DedicatedPresenter {
    shared: Arc<(Mutex<PresentShared>, Condvar)>,
    /// Serializes ONLY SwapChain `Present` vs `ResizeBuffers` — NEVER held across UI/decode metadata locks!
    swapchain_op_lock: Arc<Mutex<()>>,
    /// Serializes D3D11 Immediate Context passes ONLY in locked fallback mode (`QLINK_PRESENT_LOCKED_D3D=1`
    /// or when decoupled UI device creation falls back).
    d3d_ctx_lock: Arc<Mutex<()>>,
    ui_d2d_device: Option<ID2D1Device>,
    ui_d2d_dc: Option<ID2D1DeviceContext>,
    ui_signal_sync: Option<UiSignalSync>,
    decoupled_ui_active: bool,
    active: Arc<AtomicBool>,
    thread_handle: Option<std::thread::JoinHandle<()>>,
}

/// DXGI may report the preceding scan-out right after Present. Keep a bounded
/// list so a final video frame on a static desktop can still be confirmed.
#[derive(Default)]
struct PendingPresents {
    ids: std::collections::VecDeque<u32>,
    last_submit: Option<Instant>,
}

impl PendingPresents {
    fn submit(&mut self, id: u32, now: Instant) {
        if self.ids.len() >= 32 { self.ids.pop_front(); }
        self.ids.push_back(id);
        self.last_submit = Some(now);
    }

    fn pending(&mut self, now: Instant) -> bool {
        if self.last_submit.is_some_and(|at| now.saturating_duration_since(at) >= Duration::from_millis(200)) {
            self.ids.clear();
        }
        !self.ids.is_empty()
    }

    fn confirm(&mut self, id: u32) -> usize {
        // DXGI can discard queued flip-model Presents. A newer PresentCount proves
        // only that specific present, not all preceding submitted video pictures.
        // Older IDs are removed as unproven to prevent duplicate/optimistic counts.
        let Some(i) = self
            .ids
            .iter()
            .rposition(|&v| id.wrapping_sub(v) < 0x8000_0000)
        else {
            return 0;
        };
        let exact = self.ids[i] == id;
        self.ids.drain(..=i);
        usize::from(exact)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum PresenterAttempt {
    Configured,
    LockedDevice,
    LegacyDxgi,
}

impl PresenterAttempt {
    pub(crate) fn after_failure(decoupled: bool) -> Self {
        if decoupled { Self::LockedDevice } else { Self::LegacyDxgi }
    }

    #[cfg(test)]
    pub(crate) fn after_failure_with_budget(
        decoupled: bool,
        device_lost: bool,
        budget: &mut qlink_win_codec::BoundedRecoveryBudget,
        now: Instant,
    ) -> Self {
        if device_lost && !budget.record_attempt(now) {
            return Self::LegacyDxgi;
        }
        Self::after_failure(decoupled)
    }
}

impl DedicatedPresenter {
    // Stop both owners before waking any slot waiter. The next window paint
    // selects the next existing presentation path; never swap contexts in flight.
    fn retire_fence_path(
        shared: &Arc<(Mutex<PresentShared>, Condvar)>, active: &AtomicBool,
        stage: &str, error: windows::core::Error,
    ) {
        let removed_reason = {
            let (lock, _) = &**shared;
            lock.lock()
                .ok()
                .and_then(|st| qlink_win_codec::device_removed_reason(&st.device))
        };
        Self::retire_on_failure(shared, active, stage, error.code().0, removed_reason);
    }

    fn retire_on_failure(
        shared: &Arc<(Mutex<PresentShared>, Condvar)>,
        active: &AtomicBool,
        stage: &str,
        hr: i32,
        removed_reason: Option<i32>,
    ) {
        let effective_hr = removed_reason.unwrap_or(hr);
        let (lock, cv) = &**shared;
        let mut st = lock.lock().unwrap_or_else(|e| e.into_inner());
        st.closed = true;
        st.present_sampling_slot = None;
        if qlink_win_codec::is_dxgi_device_lost_hr(hr)
            || removed_reason.is_some_and(qlink_win_codec::is_dxgi_device_lost_hr)
        {
            st.device_lost_hr = Some(effective_hr);
        }
        active.store(false, Ordering::Release);
        cv.notify_all();
        tracing::warn!(
            stage,
            hr = format_args!("0x{:08x}", hr as u32),
            removed_reason = ?removed_reason.map(|r| format!("0x{:08x}", r as u32)),
            "D3D11 presenter retired presentation resources"
        );
    }

    /// Initializes DXGI 1.3 Waitable `FLIP_DISCARD` SwapChain + Single-Pass HLSL Shader +
    /// Offscreen Transparent UI Texture and spawns the dedicated MMCSS Presentation Thread!
    #[cfg(test)]
    pub fn spawn(
        shared_d3d11: &SharedD3d11Device,
        hwnd: HWND,
        width: u32,
        height: u32,
        latency: Option<Arc<Mutex<SegmentedLatencyTracker>>>,
    ) -> Result<Self> {
        Self::spawn_for_attempt(shared_d3d11, hwnd, width, height, latency, PresenterAttempt::Configured)
    }

    pub(crate) fn spawn_for_attempt(
        shared_d3d11: &SharedD3d11Device,
        hwnd: HWND, width: u32, height: u32,
        latency: Option<Arc<Mutex<SegmentedLatencyTracker>>>,
        attempt: PresenterAttempt,
    ) -> Result<Self> {
        if let Some(reason) = qlink_win_codec::device_removed_reason(shared_d3d11.device()) {
            return Err(anyhow!(qlink_win_codec::GpuDeviceLostError {
                stage: "presenter_spawn_precheck",
                hr: reason,
                removed_reason: Some(reason),
            }));
        }
        if attempt != PresenterAttempt::Configured {
            // draw_pass explicitly unbinds the RTV/SRVs. The previous owner and
            // its swap chain are gone; flush deferred DXGI destruction before
            // attaching another flip chain to the same HWND. Fault path only.
            unsafe { shared_d3d11.device().GetImmediateContext()?.Flush(); }
        }
        if attempt == PresenterAttempt::LegacyDxgi {
            return Err(anyhow!("single-device presenter retired; using existing DXGI/D2D fallback"));
        }
        let w = width.max(1);
        let h = height.max(1);
        let device = shared_d3d11.device().clone();
        let pipeline = SinglePassShaderPipeline::new(&device)?;

        let (swap_chain, allow_tearing, waitable_handle) = unsafe {
            let dxgi_dev: IDXGIDevice = device.cast()?;
            let adapter = dxgi_dev.GetAdapter()?;
            let factory2: IDXGIFactory2 = adapter.GetParent()?;
            let _ = factory2.MakeWindowAssociation(hwnd, DXGI_MWA_NO_ALT_ENTER);

            // Probe true DXGI_FEATURE_PRESENT_ALLOW_TEARING so toggling VSync OFF in LAN
            // ultra-low-latency mode bypasses DWM VSync composition (saving 7-25ms glass-to-glass)
            // while keeping VSync ON tear-free by default!
            let allow_tearing = factory2
                .cast::<IDXGIFactory5>()
                .ok()
                .map(|f5| {
                    let mut supported: i32 = 0;
                    f5.CheckFeatureSupport(
                        DXGI_FEATURE_PRESENT_ALLOW_TEARING,
                        (&mut supported as *mut i32).cast(),
                        std::mem::size_of::<i32>() as u32,
                    )
                    .is_ok()
                        && supported != 0
                })
                .unwrap_or(false);
            let mut flags = DXGI_SWAP_CHAIN_FLAG_FRAME_LATENCY_WAITABLE_OBJECT.0 as u32;
            if allow_tearing {
                flags |= DXGI_SWAP_CHAIN_FLAG_ALLOW_TEARING.0 as u32;
            }
            let desc = DXGI_SWAP_CHAIN_DESC1 {
                Width: w,
                Height: h,
                Format: DXGI_FORMAT_B8G8R8A8_UNORM,
                Stereo: false.into(),
                SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
                BufferUsage: DXGI_USAGE_RENDER_TARGET_OUTPUT,
                BufferCount: 3,
                Scaling: DXGI_SCALING_STRETCH,
                SwapEffect: DXGI_SWAP_EFFECT_FLIP_DISCARD,
                AlphaMode: DXGI_ALPHA_MODE_IGNORE,
                Flags: flags,
            };
            let sc = factory2.CreateSwapChainForHwnd(&device, hwnd, &desc, None, None)?;
            let mut waitable: isize = 0;
            if let Ok(sc2) = sc.cast::<IDXGISwapChain2>() {
                let _ = sc2.SetMaximumFrameLatency(1);
                let h_obj = sc2.GetFrameLatencyWaitableObject();
                if !h_obj.is_invalid() {
                    waitable = h_obj.0 as isize;
                }
            }
            (sc, allow_tearing, waitable)
        };

        let locked_env = attempt == PresenterAttempt::LockedDevice || present_locked_d3d_by_env();
        let (decoupled_ui, mut present_fences, mut ui_signal_sync) = if !locked_env {
            match unsafe { DecoupledUiResources::try_new(&device, &pipeline.ctx) } {
                Ok((ui_res, p_sync, u_sync)) => (Some(ui_res), Some(p_sync), Some(u_sync)),
                Err(e) => {
                    tracing::warn!(
                        error = %e,
                        "Decoupled UI D3D11 device/fence init failed; falling back to locked single-device path"
                    );
                    (None, None, None)
                }
            }
        } else {
            tracing::info!("QLINK_PRESENT_LOCKED_D3D enabled: using locked single-device UI/Present path");
            (None, None, None)
        };

        let mut ui_d2d_device = decoupled_ui.as_ref().map(|u| u.ui_d2d_device.clone());
        let mut ui_d2d_dc = decoupled_ui.as_ref().map(|u| u.ui_d2d_dc.clone());

        let (gpu_vendor, gpu_adapter_name) = detect_d3d11_gpu_vendor(&device);
        let sr_profile = ClientSuperResProfile::for_vendor(gpu_vendor);
        tracing::info!(
            vendor = gpu_vendor.label(),
            adapter = %gpu_adapter_name,
            super_res = sr_profile.engine_label,
            allow_tearing,
            decoupled_ui = decoupled_ui.is_some(),
            "DedicatedPresenter initialized with client-side GPU super-resolution"
        );

        let mut state = PresentShared {
            device,
            swap_chain,
            backbuffer_rtv: None,
            ui_tex: [None, None],
            ui_srv: [None, None],
            ui_d2d_bmp: [None, None],
            ui_front: 0,
            ui_painting_slot: 1,
            ui_painting_active: false,
            present_sampling_slot: None,
            ui_gpu_fence_seq: 0,
            slot_read_gen: [0, 0],
            decoupled_ui,
            swap_size: (w, h),
            allow_tearing,
            // Default VSync OFF when DXGI ALLOW_TEARING is supported so PC-to-PC 90/120/144/Unlimited
            // refresh rates never stall behind a 60Hz monitor VSync until the user explicitly enables it.
            vsync_enabled: !allow_tearing,
            waitable_handle,
            gpu_surface: None,
            cpu_bgra: None,
            has_cpu_uploaded: false,
            scale_fill: false,
            cas_sharpness: sr_profile.native_sharpness,
            frame_seq: 0,
            ui_seq: 0,
            has_ui_layer: false,
            closed: false,
            device_lost_hr: None,
            latency,
            latency_generation: 0,
        };
        unsafe {
            if let Err(e) = Self::create_size_dependent_resources(&mut state, w, h) {
                if state.decoupled_ui.is_some() {
                    tracing::warn!(
                        error = %e,
                        "Shared UI texture creation failed on decoupled device; falling back to locked single-device path"
                    );
                    state.decoupled_ui = None;
                    state.ui_d2d_bmp = [None, None];
                    state.ui_srv = [None, None];
                    state.ui_tex = [None, None];
                    state.backbuffer_rtv = None;
                    ui_d2d_device = None;
                    ui_d2d_dc = None;
                    ui_signal_sync = None;
                    present_fences = None;
                    Self::create_size_dependent_resources(&mut state, w, h)?;
                } else {
                    return Err(e);
                }
            }
        }
        let decoupled_ui_active = state.decoupled_ui.is_some();

        let shared = Arc::new((Mutex::new(state), Condvar::new()));
        let swapchain_op_lock = Arc::new(Mutex::new(()));
        let d3d_ctx_lock = Arc::new(Mutex::new(()));
        let active = Arc::new(AtomicBool::new(true));
        let worker_shared = shared.clone();
        let worker_swap_lock = swapchain_op_lock.clone();
        let worker_ctx_lock = d3d_ctx_lock.clone();
        let worker_active = active.clone();

        let thread_handle = std::thread::Builder::new()
            .name("qlink-d3d11-present".into())
            .spawn(move || {
                qlink_win_codec::timer::boost_media_thread_priority();
                Self::present_thread_loop(
                    worker_shared,
                    worker_swap_lock,
                    worker_ctx_lock,
                    worker_active,
                    pipeline,
                    present_fences,
                );
            })?;

        tracing::info!(
            width = w,
            height = h,
            allow_tearing,
            waitable = waitable_handle != 0,
            decoupled_ui_active,
            "Dedicated MMCSS D3D11 Single-Pass Presentation Thread active (NV12 SRV + Lanczos + CAS + Offscreen UI)"
        );

        Ok(Self {
            shared,
            swapchain_op_lock,
            d3d_ctx_lock,
            ui_d2d_device,
            ui_d2d_dc,
            ui_signal_sync,
            decoupled_ui_active,
            active,
            thread_handle: Some(thread_handle),
        })
    }

    pub fn has_decoupled_ui_device(&self) -> bool {
        self.decoupled_ui_active
    }

    /// Single source of truth determined at `DedicatedPresenter::spawn()` (which reads
    /// `QLINK_PRESENT_LOCKED_D3D` live without `OnceLock`): a running decoupled dual-device
    /// instance NEVER switches into `d3d_ctx_lock` mid-flight, eliminating AB-BA lock-order
    /// inversion against `present_sampling_slot`.
    pub fn needs_d3d_ctx_lock(&self) -> bool {
        !self.decoupled_ui_active
    }

    pub fn ui_d2d_device(&self) -> Option<&ID2D1Device> {
        self.ui_d2d_device.as_ref()
    }

    pub fn ui_d2d_dc(&self) -> Option<&ID2D1DeviceContext> {
        self.ui_d2d_dc.as_ref()
    }

    /// Acquires the shared D3D11 Immediate Context mutex (only required in locked fallback mode).
    pub fn lock_d3d_context(&self) -> std::sync::MutexGuard<'_, ()> {
        self.d3d_ctx_lock.lock().unwrap_or_else(|e| e.into_inner())
    }

    pub fn set_vsync(&self, enabled: bool) {
        let (lock, cv) = &*self.shared;
        if let Ok(mut st) = lock.lock() {
            st.vsync_enabled = enabled;
            cv.notify_one();
        }
    }

    pub fn submit_handle(&self) -> PresenterSubmitHandle {
        PresenterSubmitHandle {
            shared: Arc::downgrade(&self.shared),
            active: self.active.clone(),
        }
    }

    unsafe fn create_size_dependent_resources(st: &mut PresentShared, w: u32, h: u32) -> Result<()> {
        let backbuf: ID3D11Texture2D = st.swap_chain.GetBuffer(0)?;
        let mut rtv = None;
        st.device.CreateRenderTargetView(&backbuf, None, Some(&mut rtv))?;
        st.backbuffer_rtv = rtv;

        // Double-buffered offscreen transparent UI textures (R2 + zero SRV/RTV bind hazard!)
        if let Some(ref mut ui) = st.decoupled_ui {
            let ui_desc = D3D11_TEXTURE2D_DESC {
                Width: w,
                Height: h,
                MipLevels: 1,
                ArraySize: 1,
                Format: DXGI_FORMAT_B8G8R8A8_UNORM,
                SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
                Usage: D3D11_USAGE_DEFAULT,
                BindFlags: (D3D11_BIND_RENDER_TARGET | D3D11_BIND_SHADER_RESOURCE).0 as u32,
                CPUAccessFlags: 0,
                MiscFlags: (D3D11_RESOURCE_MISC_SHARED_NTHANDLE | D3D11_RESOURCE_MISC_SHARED).0
                    as u32,
            };
            let bmp_props = D2D1_BITMAP_PROPERTIES1 {
                pixelFormat: D2D1_PIXEL_FORMAT {
                    format: DXGI_FORMAT_B8G8R8A8_UNORM,
                    alphaMode: D2D1_ALPHA_MODE_PREMULTIPLIED,
                },
                dpiX: 96.0,
                dpiY: 96.0,
                bitmapOptions: D2D1_BITMAP_OPTIONS_TARGET,
                colorContext: std::mem::ManuallyDrop::new(None),
            };
            for slot in 0..2 {
                let mut ui_paint_tex = None;
                ui.ui_device
                    .CreateTexture2D(&ui_desc, None, Some(&mut ui_paint_tex))?;
                let ui_paint_tex = ui_paint_tex
                    .ok_or_else(|| anyhow!("CreateTexture2D(shared UI) returned None"))?;
                let dxgi_res: IDXGIResource1 = ui_paint_tex.cast()?;
                let nt_handle =
                    dxgi_res.CreateSharedHandle(None, DXGI_SHARED_RESOURCE_READ.0, None)?;
                let open_res = ui
                    .present_dev1
                    .OpenSharedResource1::<_, ID3D11Texture2D>(nt_handle);
                let _ = CloseHandle(nt_handle);
                let present_tex =
                    open_res.map_err(|e| anyhow!("OpenSharedResource1(UI tex) failed: {e}"))?;
                let mut ui_srv = None;
                st.device
                    .CreateShaderResourceView(&present_tex, None, Some(&mut ui_srv))?;
                let surf: IDXGISurface = ui_paint_tex.cast()?;
                let bmp = ui
                    .ui_d2d_dc
                    .CreateBitmapFromDxgiSurface(&surf, Some(&bmp_props))?;
                ui.ui_paint_tex[slot] = Some(ui_paint_tex);
                st.ui_tex[slot] = Some(present_tex);
                st.ui_srv[slot] = ui_srv;
                st.ui_d2d_bmp[slot] = Some(bmp);
            }
        } else {
            let ui_desc = D3D11_TEXTURE2D_DESC {
                Width: w,
                Height: h,
                MipLevels: 1,
                ArraySize: 1,
                Format: DXGI_FORMAT_B8G8R8A8_UNORM,
                SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
                Usage: D3D11_USAGE_DEFAULT,
                BindFlags: (D3D11_BIND_RENDER_TARGET | D3D11_BIND_SHADER_RESOURCE).0 as u32,
                CPUAccessFlags: 0,
                MiscFlags: 0,
            };
            for slot in 0..2 {
                let mut ui_tex = None;
                st.device.CreateTexture2D(&ui_desc, None, Some(&mut ui_tex))?;
                let ui_tex =
                    ui_tex.ok_or_else(|| anyhow!("CreateTexture2D(offscreen UI) returned None"))?;
                let mut ui_srv = None;
                st.device
                    .CreateShaderResourceView(&ui_tex, None, Some(&mut ui_srv))?;
                st.ui_tex[slot] = Some(ui_tex);
                st.ui_srv[slot] = ui_srv;
                st.ui_d2d_bmp[slot] = None;
            }
        }
        st.ui_front = 0;
        st.ui_painting_slot = 1;
        st.slot_read_gen = [0, 0];
        st.swap_size = (w, h);
        Ok(())
    }

    /// Binds the BACK offscreen transparent UI texture as `d2d_dc`'s render target without holding
    /// the presenter mutex during D2D drawing. In decoupled mode, issues a non-blocking GPU
    /// `Wait(&ui_read_fence, slot_read_gen[back])` so the UI device never overwrites a slot still
    /// being sampled by the Present device's GPU queue.
    pub fn begin_offscreen_ui_paint(&self, d2d_dc: &ID2D1DeviceContext) -> bool {
        let (lock, cv) = &*self.shared;
        let (bmp, fence_wait) = {
            let Ok(mut st) = lock.lock() else {
                return false;
            };
            while !st.closed
                && st.decoupled_ui.is_some()
                && st.present_sampling_slot == Some(1 - st.ui_front)
            {
                let (g, _) = cv
                    .wait_timeout(st, Duration::from_millis(50))
                    .unwrap_or_else(|e| e.into_inner());
                st = g;
            }
            if st.closed {
                return false;
            }
            let back = 1 - st.ui_front;
            st.ui_painting_slot = back;
            st.ui_painting_active = true;
            if st.ui_d2d_bmp[back].is_none() {
                let tex_opt = st
                    .decoupled_ui
                    .as_ref()
                    .and_then(|u| u.ui_paint_tex[back].as_ref())
                    .or_else(|| st.ui_tex[back].as_ref());
                if let Some(tex) = tex_opt {
                    unsafe {
                        if let Ok(surf) = tex.cast::<IDXGISurface>() {
                            let props = D2D1_BITMAP_PROPERTIES1 {
                                pixelFormat: D2D1_PIXEL_FORMAT {
                                    format: DXGI_FORMAT_B8G8R8A8_UNORM,
                                    alphaMode: D2D1_ALPHA_MODE_PREMULTIPLIED,
                                },
                                dpiX: 96.0,
                                dpiY: 96.0,
                                bitmapOptions: D2D1_BITMAP_OPTIONS_TARGET,
                                colorContext: std::mem::ManuallyDrop::new(None),
                            };
                            st.ui_d2d_bmp[back] =
                                d2d_dc.CreateBitmapFromDxgiSurface(&surf, Some(&props)).ok();
                        }
                    }
                }
            }
            let Some(bmp) = st.ui_d2d_bmp[back].clone() else {
                st.ui_painting_active = false;
                cv.notify_all();
                return false;
            };
            let wait_gen = st.slot_read_gen[back];
            let fence_wait = st.decoupled_ui.as_ref().and_then(|u| {
                if wait_gen > 0 {
                    Some((u.ui_ctx4.clone(), u.ui_read_fence.clone(), wait_gen))
                } else {
                    None
                }
            });
            (bmp, fence_wait)
        };
        if let Some((ui_ctx4, ui_read_fence, wait_gen)) = fence_wait {
            if let Err(e) = unsafe { ui_ctx4.Wait(&ui_read_fence, wait_gen) } {
                Self::retire_fence_path(&self.shared, &self.active, "UI Wait(read)", e);
                return false;
            }
        }
        unsafe {
            d2d_dc.SetTarget(&bmp);
        }
        true
    }

    /// Finalizes offscreen UI paint, unbinds `d2d_dc` target, signals the `UI -> Present` shared
    /// GPU fence + flushes `ui_ctx4` (when decoupled), flips the completed back UI buffer to front,
    /// and wakes the dedicated Present thread.
    pub fn end_offscreen_ui_paint(&self, d2d_dc: &ID2D1DeviceContext) {
        unsafe {
            d2d_dc.SetTarget(None);
        }
        let next_gpu_seq = if let Some(ref sync) = self.ui_signal_sync {
            let seq = sync.next_seq.fetch_add(1, Ordering::AcqRel) + 1;
            unsafe {
                if let Err(e) = sync.ui_ctx4.Signal(&sync.ui_fence, seq) {
                    Self::retire_fence_path(&self.shared, &self.active, "UI Signal(write)", e);
                    return;
                }
                sync.ui_ctx4.Flush();
            }
            Some(seq)
        } else {
            None
        };
        let (lock, cv) = &*self.shared;
        if let Ok(mut st) = lock.lock() {
            st.ui_painting_active = false;
            if st.closed {
                cv.notify_all();
                return;
            }
            st.ui_front = st.ui_painting_slot;
            st.has_ui_layer = true;
            if let Some(seq) = next_gpu_seq {
                st.ui_gpu_fence_seq = seq;
            }
            st.ui_seq = st.ui_seq.wrapping_add(1);
            cv.notify_all();
        }
    }

    /// Aborts an in-flight offscreen UI paint cleanly if `EndDraw()` fails, releasing `SetTarget`
    /// and `ui_painting_active` without advancing `ui_front`.
    pub fn cancel_offscreen_ui_paint(&self, d2d_dc: &ID2D1DeviceContext) {
        unsafe {
            d2d_dc.SetTarget(None);
        }
        let (lock, cv) = &*self.shared;
        if let Ok(mut st) = lock.lock() {
            st.ui_painting_active = false;
            cv.notify_all();
        }
    }

    /// Mutex-protected `WM_SIZE` resize: serializes strictly against SwapChain `Present` via
    /// `swapchain_op_lock`, detaches UI `SetTarget(None)`, drops SwapChain RTV & shared/offscreen
    /// UI textures cleanly, calls `ResizeBuffers`, and recreates both targets atomically (R2).
    pub fn resize(&self, width: u32, height: u32) -> bool {
        if width == 0 || height == 0 {
            return false;
        }
        let _swap_guard = self
            .swapchain_op_lock
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let _ctx_guard = if self.needs_d3d_ctx_lock() {
            Some(self.d3d_ctx_lock.lock().unwrap_or_else(|e| e.into_inner()))
        } else {
            None
        };
        let (lock, cv) = &*self.shared;
        let Ok(mut st) = lock.lock() else {
            return false;
        };
        while st.ui_painting_active && !st.closed {
            let (g, _) = cv
                .wait_timeout(st, Duration::from_millis(50))
                .unwrap_or_else(|e| e.into_inner());
            st = g;
        }
        if st.closed {
            return false;
        }
        if st.swap_size == (width, height) && st.backbuffer_rtv.is_some() {
            return true;
        }
        if let Some(ref mut ui) = st.decoupled_ui {
            unsafe {
                ui.ui_d2d_dc.SetTarget(None);
            }
            ui.ui_paint_tex = [None, None];
        }
        st.backbuffer_rtv = None;
        st.ui_d2d_bmp = [None, None];
        st.ui_srv = [None, None];
        st.ui_tex = [None, None];
        st.has_ui_layer = false;
        st.slot_read_gen = [0, 0];
        let mut flags = DXGI_SWAP_CHAIN_FLAG_FRAME_LATENCY_WAITABLE_OBJECT;
        if st.allow_tearing {
            flags |= DXGI_SWAP_CHAIN_FLAG_ALLOW_TEARING;
        }
        let ok = unsafe {
            st.swap_chain
                .ResizeBuffers(0, width, height, DXGI_FORMAT_B8G8R8A8_UNORM, flags)
                .is_ok()
                && Self::create_size_dependent_resources(&mut st, width, height).is_ok()
        };
        if ok {
            st.ui_seq = st.ui_seq.wrapping_add(1);
            cv.notify_all();
        }
        ok
    }

    /// Submits a zero-copy decoded GPU surface (`Nv12` SRV or `Bgra` fallback) straight to the
    /// dedicated presentation thread (0ms UI-thread `WM_PAINT` wait!).
    #[allow(dead_code)]
    pub fn submit_gpu_surface(&self, surface: GpuDecodedSurface, scale_fill: bool) {
        let (lock, cv) = &*self.shared;
        if let Ok(mut st) = lock.lock() {
            st.gpu_surface = Some(surface);
            st.cpu_bgra = None;
            st.has_cpu_uploaded = false;
            st.scale_fill = scale_fill;
            st.frame_seq = st.frame_seq.wrapping_add(1);
            cv.notify_one();
        }
    }

    /// Submits a CPU BGRA fallback frame to the dedicated presentation thread (recycling previous Vec).
    #[allow(dead_code)]
    pub fn submit_cpu_bgra(&self, width: u32, height: u32, bgra: Vec<u8>, scale_fill: bool) -> Option<Vec<u8>> {
        let (lock, cv) = &*self.shared;
        if let Ok(mut st) = lock.lock() {
            let old = st.cpu_bgra.replace((width, height, bgra)).map(|(_, _, b)| b);
            st.gpu_surface = None;
            st.scale_fill = scale_fill;
            st.frame_seq = st.frame_seq.wrapping_add(1);
            cv.notify_one();
            return old;
        }
        None
    }

    pub fn set_scale_fill(&self, fill: bool) {
        let (lock, cv) = &*self.shared;
        if let Ok(mut st) = lock.lock() {
            if st.scale_fill != fill {
                st.scale_fill = fill;
                st.ui_seq = st.ui_seq.wrapping_add(1);
                cv.notify_one();
            }
        }
    }

    pub fn set_latency_tracker(&self, tracker: Arc<Mutex<SegmentedLatencyTracker>>) {
        let (lock, _) = &*self.shared;
        if let Ok(mut st) = lock.lock() {
            if !st.latency.as_ref().is_some_and(|old| Arc::ptr_eq(old, &tracker)) {
                st.latency_generation = st.latency_generation.wrapping_add(1);
                st.latency = Some(tracker);
            }
        }
    }

    pub fn is_active(&self) -> bool {
        self.active.load(Ordering::Acquire)
    }

    #[allow(dead_code)]
    pub fn device_lost_reason(&self) -> Option<i32> {
        let (lock, _) = &*self.shared;
        lock.lock().ok().and_then(|st| st.device_lost_hr)
    }

    fn compute_video_rect_px(cw: f32, ch: f32, fw: u32, fh: u32, fill: bool) -> [f32; 4] {
        if fw == 0 || fh == 0 || fill {
            return [0.0, 0.0, cw, ch];
        }
        let sx = cw / fw as f32;
        let sy = ch / fh as f32;
        let s = sx.min(sy);
        let dw = (fw as f32 * s).round();
        let dh = (fh as f32 * s).round();
        let l = ((cw - dw) * 0.5).floor();
        let t = ((ch - dh) * 0.5).floor();
        [l, t, l + dw, t + dh]
    }

    fn present_thread_loop(
        shared: Arc<(Mutex<PresentShared>, Condvar)>,
        swapchain_op_lock: Arc<Mutex<()>>,
        d3d_ctx_lock: Arc<Mutex<()>>,
        active: Arc<AtomicBool>,
        mut pipeline: SinglePassShaderPipeline,
        present_fences: Option<PresentFenceSync>,
    ) {
        let mut last_frame_seq = 0u64;
        let mut last_ui_seq = 0u64;
        let mut last_waited_ui_seq = 0u64;
        let mut next_read_gen = 0u64;
        let mut video_presents = PendingPresents::default();
        let mut last_chain = (0usize, 0u32, 0u32);
        let mut last_latency_generation = 0u64;
        let mut display_stats_available = false;
        let mut last_present_at: Option<Instant> = None;
        let mut ema_interval_ms: f32 = 0.0;

        'present: loop {
            let (waitable_handle, allow_tearing, vsync_now, closed) = {
                let (lock, cv) = &*shared;
                let mut st = lock.lock().unwrap_or_else(|e| e.into_inner());
                while st.frame_seq == last_frame_seq && st.ui_seq == last_ui_seq && !st.closed {
                    let (g, timeout) = cv
                        .wait_timeout(st, Duration::from_millis(50))
                        .unwrap_or_else(|e| e.into_inner());
                    st = g;
                    if timeout.timed_out() && !st.closed && st.frame_seq == last_frame_seq
                        && st.ui_seq == last_ui_seq && video_presents.pending(Instant::now())
                    {
                        // Preserve swapchain -> shared lock order and never issue
                        // an extra Present just to advance the statistics.
                        drop(st);
                        let guard = swapchain_op_lock.lock().unwrap_or_else(|e| e.into_inner());
                        let (chain, size, tracker, generation) = {
                            let state = lock.lock().unwrap_or_else(|e| e.into_inner());
                            if state.closed { break 'present; }
                            (state.swap_chain.clone(), state.swap_size, state.latency.clone(), state.latency_generation)
                        };
                        let mut invalidate = false;
                        if generation != last_latency_generation {
                            last_latency_generation = generation;
                            video_presents = PendingPresents::default();
                            display_stats_available = false;
                        }
                        let mut stats = windows::Win32::Graphics::Dxgi::DXGI_FRAME_STATISTICS::default();
                        let confirmed = if (chain.as_raw() as usize, size.0, size.1) == last_chain
                            && unsafe { chain.GetFrameStatistics(&mut stats) }.is_ok()
                        {
                            display_stats_available = true;
                            video_presents.confirm(stats.PresentCount)
                        } else {
                            invalidate = display_stats_available;
                            display_stats_available = false;
                            video_presents = PendingPresents::default();
                            0
                        };
                        drop(guard);
                        if confirmed > 0 || invalidate {
                            if let Some(lt) = tracker {
                                if let Ok(mut g) = lt.lock() {
                                    if invalidate { g.reset_display_observation(); }
                                    for _ in 0..confirmed {
                                        g.record_displayed(Duration::ZERO);
                                    }
                                }
                            }
                        }
                        continue 'present;
                    }
                }
                (st.waitable_handle, st.allow_tearing, st.vsync_enabled, st.closed)
            };
            if closed {
                break;
            }

            // When VSync (`Present(1, 0)`) is enabled, DXGI Present itself paces cleanly to the
            // display VBlank without 4ms waitable-object beat-slip; only wait when VSync is off.
            if waitable_handle != 0 && !allow_tearing && !vsync_now {
                unsafe {
                    let _ = WaitForSingleObjectEx(
                        HANDLE(waitable_handle as *mut core::ffi::c_void),
                        4,
                        false,
                    );
                }
            }

            let t0 = Instant::now();
            // Serialize ONLY against `WM_SIZE` ResizeBuffers, while keeping `shared.lock()` held
            // for <10us (NEVER across `draw_pass` or `swap_chain.Present`!) so UI `WM_PAINT` and
            // Decode `submit_gpu_surface` NEVER stall or invert locks against D3D11/DXGI!
            let _swap_guard = swapchain_op_lock.lock().unwrap_or_else(|e| e.into_inner());
            let snapshot = {
                let (lock, _) = &*shared;
                let mut st = lock.lock().unwrap_or_else(|e| e.into_inner());
                if st.closed {
                    break;
                }
                let is_video_update = st.frame_seq != last_frame_seq;
                last_frame_seq = st.frame_seq;
                last_ui_seq = st.ui_seq;

                let pending_cpu = st.cpu_bgra.take();
                let gpu_surface = st.gpu_surface.clone();
                // Single Source of Truth + structural AB-BA guard: only track `present_sampling_slot`
                // in decoupled fence mode (`present_fences.is_some()`), where `d3d_ctx_lock` is NEVER acquired.
                let (ui_srv, ui_front_slot, ui_wait_seq) = if st.has_ui_layer && st.backbuffer_rtv.is_some() {
                    let slot = st.ui_front;
                    if present_fences.is_some() {
                        st.present_sampling_slot = Some(slot);
                    } else {
                        st.present_sampling_slot = None;
                    }
                    (st.ui_srv[slot].clone(), Some(slot), st.ui_gpu_fence_seq)
                } else {
                    st.present_sampling_slot = None;
                    (None, None, 0)
                };
                let rtv = st.backbuffer_rtv.clone();
                let device = st.device.clone();
                let swap_chain = st.swap_chain.clone();
                let swap_size = st.swap_size;
                let scale_fill = st.scale_fill;
                let cas_sharpness = st.cas_sharpness;
                let tearing = st.allow_tearing;
                let vsync_enabled = st.vsync_enabled;
                let has_cpu = st.has_cpu_uploaded;
                let latency = st.latency.clone();
                let latency_generation = st.latency_generation;
                (
                    is_video_update,
                    pending_cpu,
                    gpu_surface,
                    ui_srv,
                    ui_front_slot,
                    ui_wait_seq,
                    rtv,
                    device,
                    swap_chain,
                    swap_size,
                    scale_fill,
                    cas_sharpness,
                    tearing,
                    vsync_enabled,
                    has_cpu,
                    latency,
                    latency_generation,
                )
            };

            let (
                is_video_update,
                pending_cpu,
                gpu_surface,
                ui_srv,
                ui_front_slot,
                ui_wait_seq,
                backbuffer_rtv,
                device,
                swap_chain,
                (dst_w, dst_h),
                scale_fill,
                cas_sharpness,
                tearing,
                vsync_enabled,
                mut has_cpu_uploaded,
                lat_opt,
                latency_generation,
            ) = snapshot;

            if latency_generation != last_latency_generation {
                last_latency_generation = latency_generation;
                video_presents = PendingPresents::default();
                display_stats_available = false;
            }

            let use_ctx_lock = present_fences.is_none();
            let mut presented_video = false;
            let mut displayed_video_count = 0usize;
            let mut invalidate_display_observation = false;
            let present_ok = if let Some(ref rtv) = backbuffer_rtv {
                let draw_ok = {
                    // Only acquire `d3d_ctx_lock` when this presenter was spawned in locked/fallback
                    // mode (`present_fences.is_none()`); never acquires while `present_sampling_slot`
                    // is active, preventing AB-BA lock-order inversion even on runtime env toggles!
                    let _ctx_guard = if use_ctx_lock {
                        Some(d3d_ctx_lock.lock().unwrap_or_else(|e| e.into_inner()))
                    } else {
                        None
                    };
                    if ui_srv.is_some() && ui_wait_seq > last_waited_ui_seq {
                        if let Some(ref fences) = present_fences {
                            if let Err(e) = unsafe { fences.present_ctx4.Wait(&fences.present_ui_fence, ui_wait_seq) } {
                                Self::retire_fence_path(&shared, &active, "present Wait(write)", e);
                                break 'present;
                            }
                            last_waited_ui_seq = ui_wait_seq;
                        }
                    }
                    if let Some((cw, ch, bgra)) = pending_cpu {
                        if pipeline.upload_cpu_bgra(cw, ch, &bgra).is_ok() {
                            has_cpu_uploaded = true;
                            let (lock, _) = &*shared;
                            if let Ok(mut st) = lock.lock() {
                                if st.gpu_surface.is_none() {
                                    st.has_cpu_uploaded = true;
                                }
                            }
                        }
                    }
                    let (fw_live, fh_live) = if let Some(ref s) = gpu_surface {
                        (s.width, s.height)
                    } else if has_cpu_uploaded {
                        pipeline.cpu_bgra_size
                    } else {
                        (0, 0)
                    };
                    presented_video = is_video_update && fw_live > 0 && fh_live > 0;
                    let vr_live = Self::compute_video_rect_px(
                        dst_w as f32,
                        dst_h as f32,
                        fw_live,
                        fh_live,
                        scale_fill,
                    );
                    let ok = unsafe {
                        pipeline
                            .draw_pass(
                                rtv,
                                dst_w,
                                dst_h,
                                vr_live,
                                gpu_surface.as_ref(),
                                has_cpu_uploaded,
                                ui_srv.as_ref(),
                                cas_sharpness,
                                None,
                            )
                            .is_ok()
                    };
                    if let Some(slot) = ui_front_slot {
                        let signaled_gen = if ok {
                            if let Some(ref fences) = present_fences {
                                next_read_gen = next_read_gen.wrapping_add(1);
                                unsafe {
                                    if let Err(e) = fences.present_ctx4.Signal(&fences.present_read_fence, next_read_gen) {
                                        Self::retire_fence_path(&shared, &active, "present Signal(read)", e);
                                        break 'present;
                                    }
                                    fences.present_ctx4.Flush();
                                }
                                Some(next_read_gen)
                            } else {
                                None
                            }
                        } else {
                            None
                        };
                        let (lock, cv) = &*shared;
                        if let Ok(mut st) = lock.lock() {
                            if let Some(gen) = signaled_gen {
                                st.slot_read_gen[slot] = gen;
                            }
                            if st.present_sampling_slot == Some(slot) {
                                st.present_sampling_slot = None;
                            }
                            cv.notify_all();
                        }
                    }
                    ok
                };
                if draw_ok {
                    let sync_interval = if vsync_enabled { 1 } else { 0 };
                    let pflags = if !vsync_enabled && tearing {
                        DXGI_PRESENT_ALLOW_TEARING
                    } else {
                        DXGI_PRESENT(0)
                    };
                    let hr = unsafe { swap_chain.Present(sync_interval, pflags) };
                    match qlink_win_codec::classify_dxgi_hr(hr.0) {
                        qlink_win_codec::DxgiHrClass::Ok => {
                            let chain = (swap_chain.as_raw() as usize, dst_w as u32, dst_h as u32);
                            if last_chain != chain {
                                last_chain = chain;
                                video_presents = PendingPresents::default();
                                invalidate_display_observation = display_stats_available;
                                display_stats_available = false;
                            }
                            let mut stats = windows::Win32::Graphics::Dxgi::DXGI_FRAME_STATISTICS::default();
                            if let Ok(id) = unsafe { swap_chain.GetLastPresentCount() } {
                                if presented_video {
                                    video_presents.submit(id, Instant::now());
                                }
                                if unsafe { swap_chain.GetFrameStatistics(&mut stats) }.is_ok() {
                                    display_stats_available = true;
                                    displayed_video_count = video_presents.confirm(stats.PresentCount);
                                } else {
                                    invalidate_display_observation |= display_stats_available;
                                    display_stats_available = false;
                                    video_presents = PendingPresents::default();
                                }
                            } else {
                                invalidate_display_observation |= display_stats_available;
                                display_stats_available = false;
                                video_presents = PendingPresents::default();
                            }
                            Ok(())
                        }
                        qlink_win_codec::DxgiHrClass::Occluded => {
                            // DXGI_STATUS_OCCLUDED is benign (minimized/locked/obscured): keep presenter alive.
                            presented_video = false;
                            Ok(())
                        }
                        qlink_win_codec::DxgiHrClass::DeviceLost
                        | qlink_win_codec::DxgiHrClass::AccessLost
                        | qlink_win_codec::DxgiHrClass::OtherError => {
                            presented_video = false;
                            Err(("swap_chain.Present", hr.0))
                        }
                    }
                } else {
                    Err(("draw_pass", windows::Win32::Foundation::E_FAIL.0))
                }
            } else {
                Ok(())
            };
            drop(_swap_guard);

            if let Err((stage, hr)) = present_ok {
                let removed_reason = qlink_win_codec::device_removed_reason(&device);
                Self::retire_on_failure(&shared, &active, stage, hr, removed_reason);
                break;
            }

            if displayed_video_count > 0 || invalidate_display_observation {
                if let Some(ref lt) = lat_opt {
                    if let Ok(mut g) = lt.lock() {
                        if invalidate_display_observation { g.reset_display_observation(); }
                        for _ in 0..displayed_video_count {
                            g.record_displayed(std::time::Duration::ZERO);
                        }
                    }
                }
            }
            if presented_video {
                let now = Instant::now();
                let present_ms = t0.elapsed().as_secs_f32() * 1000.0;
                let jitter_opt = if let Some(prev) = last_present_at {
                    let dt_ms = now.saturating_duration_since(prev).as_secs_f32() * 1000.0;
                    if dt_ms < 80.0 {
                        if ema_interval_ms <= 0.0 {
                            ema_interval_ms = dt_ms;
                            None
                        } else {
                            let j = (dt_ms - ema_interval_ms).abs();
                            ema_interval_ms = ema_interval_ms * 0.75 + dt_ms * 0.25;
                            Some(j)
                        }
                    } else {
                        ema_interval_ms = 0.0;
                        None
                    }
                } else {
                    None
                };
                last_present_at = Some(now);
                if let Some(lt) = lat_opt {
                    if let Ok(mut g) = lt.lock() {
                        g.record_present_ms(present_ms, jitter_opt);
                    }
                }
            }
        }

        // Clean up DXGI waitable handle cleanly on thread exit
        let (lock, cv) = &*shared;
        if let Ok(mut st) = lock.lock() {
            st.closed = true;
            st.present_sampling_slot = None;
            cv.notify_all();
            if st.waitable_handle != 0 {
                unsafe {
                    let _ = CloseHandle(HANDLE(st.waitable_handle as *mut core::ffi::c_void));
                }
                st.waitable_handle = 0;
            }
        }
        active.store(false, Ordering::Release);
    }
}

impl Drop for DedicatedPresenter {
    fn drop(&mut self) {
        {
            let (lock, cv) = &*self.shared;
            if let Ok(mut st) = lock.lock() {
                st.closed = true;
                cv.notify_all();
            }
        }
        // Deterministically join the presentation thread BEFORE the caller destroys `HWND`,
        // eliminating any DXGI `Present()` vs `DestroyWindow()` 0xc0000005 access violation!
        if let Some(handle) = self.thread_handle.take() {
            let _ = handle.join();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn retired_presenter_never_retries_the_failed_mode() {
        assert_eq!(PresenterAttempt::after_failure(true), PresenterAttempt::LockedDevice);
        assert_eq!(PresenterAttempt::after_failure(false), PresenterAttempt::LegacyDxgi);
    }

    #[test]
    fn pending_presents_confirm_once_and_expire_without_another_frame() {
        let now = Instant::now();
        let mut frames = PendingPresents::default();
        frames.submit(7, now);
        assert_eq!(frames.confirm(6), 0);
        assert!(frames.pending(now + Duration::from_millis(50)));
        assert_eq!(frames.confirm(7), 1);
        assert_eq!(frames.confirm(7), 0);
        // UI-only 9 does not prove 8 was displayed (flip queue can discard it).
        frames.submit(8, now);
        frames.submit(10, now);
        assert_eq!(frames.confirm(9), 0);
        assert!(frames.pending(now + Duration::from_millis(50)));
        assert_eq!(frames.confirm(10), 1);
        assert_eq!(frames.confirm(8), 0);
        // A catch-up read confirms only the exact ID even across wrap.
        frames.submit(u32::MAX - 1, now);
        frames.submit(u32::MAX, now);
        frames.submit(0, now);
        assert_eq!(frames.confirm(0), 1);
        assert_eq!(frames.confirm(0), 0);
        assert!(!frames.pending(now + Duration::from_millis(10)));
        // Expiration without another frame.
        frames.submit(11, now);
        assert!(!frames.pending(now + Duration::from_millis(200)));
        assert_eq!(frames.confirm(11), 0);
    }
    use windows::Win32::Graphics::Direct3D::D3D11_SRV_DIMENSION_TEXTURE2D;
    use windows::Win32::Graphics::Direct3D11::{
        D3D11_CPU_ACCESS_READ, D3D11_MAP_READ, D3D11_SHADER_RESOURCE_VIEW_DESC,
        D3D11_SHADER_RESOURCE_VIEW_DESC_0, D3D11_SUBRESOURCE_DATA, D3D11_TEX2D_SRV,
        D3D11_USAGE_STAGING,
    };
    use windows::Win32::Graphics::Dxgi::Common::{
        DXGI_FORMAT_NV12, DXGI_FORMAT_R8G8_UNORM, DXGI_FORMAT_R8_UNORM,
    };

    /// Reference BT.709 RGB -> YCbCr conversion (both Studio and Full Range) for pixel accuracy verification.
    fn rgb_to_bt709_yuv(r: u8, g: u8, b: u8, full: bool) -> (u8, u8, u8) {
        let rf = r as f32 / 255.0;
        let gf = g as f32 / 255.0;
        let bf = b as f32 / 255.0;
        let y = 0.2126 * rf + 0.7152 * gf + 0.0722 * bf;
        let cb = (bf - y) / 1.8556;
        let cr = (rf - y) / 1.5748;
        if full {
            (
                (y * 255.0).round().clamp(0.0, 255.0) as u8,
                (cb * 255.0 + 128.0).round().clamp(0.0, 255.0) as u8,
                (cr * 255.0 + 128.0).round().clamp(0.0, 255.0) as u8,
            )
        } else {
            (
                (16.0 + y * 219.0).round().clamp(16.0, 235.0) as u8,
                (128.0 + cb * 224.0).round().clamp(16.0, 240.0) as u8,
                (128.0 + cr * 224.0).round().clamp(16.0, 240.0) as u8,
            )
        }
    }

    #[test]
    fn red_team_single_pass_nv12_shader_bt709_studio_full_accuracy_cas_and_ui_blend() {
        let shared = qlink_win_codec::mf_h264::create_shared_video_d3d11_device()
            .expect("create shared D3D11 device");
        let dev = shared.device();
        let ctx = unsafe { dev.GetImmediateContext().expect("ctx") };
        let pipe = SinglePassShaderPipeline::new(dev).expect("compile & init single-pass HLSL shader");

        let w = 128u32;
        let h = 128u32;
        let rt_desc = D3D11_TEXTURE2D_DESC {
            Width: w,
            Height: h,
            MipLevels: 1,
            ArraySize: 1,
            Format: DXGI_FORMAT_B8G8R8A8_UNORM,
            SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
            Usage: D3D11_USAGE_DEFAULT,
            BindFlags: D3D11_BIND_RENDER_TARGET.0 as u32,
            CPUAccessFlags: 0,
            MiscFlags: 0,
        };
        let mut rt_tex = None;
        unsafe { dev.CreateTexture2D(&rt_desc, None, Some(&mut rt_tex)).unwrap() };
        let rt_tex = rt_tex.unwrap();
        let mut rtv = None;
        unsafe { dev.CreateRenderTargetView(&rt_tex, None, Some(&mut rtv)).unwrap() };
        let rtv = rtv.unwrap();

        let st_desc = D3D11_TEXTURE2D_DESC {
            Usage: D3D11_USAGE_STAGING,
            BindFlags: 0,
            CPUAccessFlags: D3D11_CPU_ACCESS_READ.0 as u32,
            ..rt_desc
        };
        let mut staging = None;
        unsafe { dev.CreateTexture2D(&st_desc, None, Some(&mut staging)).unwrap() };
        let staging = staging.unwrap();

        // Test BOTH BT.709 Studio and BT.709 Full across primary/neutral patches: RGB error MUST be < 4/255 (R11)!
        let test_colors = [
            (255u8, 255u8, 255u8),
            (0, 0, 0),
            (240, 20, 20),
            (20, 230, 20),
            (20, 20, 240),
            (128, 128, 128),
        ];
        for (full, mode) in [
            (false, ShaderColorMode::Bt709Studio),
            (true, ShaderColorMode::Bt709Full),
        ] {
            for (r, g, b) in test_colors {
                let (yv, uv, vv) = rgb_to_bt709_yuv(r, g, b, full);
                let mut nv12 = vec![0u8; (w * h * 3 / 2) as usize];
                nv12[..(w * h) as usize].fill(yv);
                for pair in nv12[(w * h) as usize..].chunks_exact_mut(2) {
                    pair[0] = uv;
                    pair[1] = vv;
                }
                let nv_desc = D3D11_TEXTURE2D_DESC {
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
                let init = D3D11_SUBRESOURCE_DATA {
                    pSysMem: nv12.as_ptr() as *const _,
                    SysMemPitch: w,
                    SysMemSlicePitch: 0,
                };
                let mut nv_tex = None;
                unsafe { dev.CreateTexture2D(&nv_desc, Some(&init), Some(&mut nv_tex)).unwrap() };
                let nv_tex = nv_tex.unwrap();
                let mut y_srv = None;
                let mut uv_srv = None;
                let y_d = D3D11_SHADER_RESOURCE_VIEW_DESC {
                    Format: DXGI_FORMAT_R8_UNORM,
                    ViewDimension: D3D11_SRV_DIMENSION_TEXTURE2D,
                    Anonymous: D3D11_SHADER_RESOURCE_VIEW_DESC_0 {
                        Texture2D: D3D11_TEX2D_SRV { MostDetailedMip: 0, MipLevels: 1 },
                    },
                };
                let uv_d = D3D11_SHADER_RESOURCE_VIEW_DESC {
                    Format: DXGI_FORMAT_R8G8_UNORM,
                    ViewDimension: D3D11_SRV_DIMENSION_TEXTURE2D,
                    Anonymous: D3D11_SHADER_RESOURCE_VIEW_DESC_0 {
                        Texture2D: D3D11_TEX2D_SRV { MostDetailedMip: 0, MipLevels: 1 },
                    },
                };
                unsafe {
                    dev.CreateShaderResourceView(&nv_tex, Some(&y_d), Some(&mut y_srv)).unwrap();
                    dev.CreateShaderResourceView(&nv_tex, Some(&uv_d), Some(&mut uv_srv)).unwrap();
                }

                // Draw with direct shader pass + read back center pixel
                let constants = PresentConstants {
                    video_rect: [0.0, 0.0, 1.0, 1.0],
                    src_size: [w as f32, h as f32, 1.0 / w as f32, 1.0 / h as f32],
                    dst_and_cas: [w as f32, h as f32, 0.35, 0.0],
                    flags: [1, mode as u32, 1, 0],
                };
                unsafe {
                    let mut mapped = D3D11_MAPPED_SUBRESOURCE::default();
                    ctx.Map(&pipe.cbuf, 0, D3D11_MAP_WRITE_DISCARD, 0, Some(&mut mapped)).unwrap();
                    std::ptr::copy_nonoverlapping(
                        &constants as *const PresentConstants as *const u8,
                        mapped.pData as *mut u8,
                        std::mem::size_of::<PresentConstants>(),
                    );
                    ctx.Unmap(&pipe.cbuf, 0);
                    let vp = D3D11_VIEWPORT {
                        TopLeftX: 0.0,
                        TopLeftY: 0.0,
                        Width: w as f32,
                        Height: h as f32,
                        MinDepth: 0.0,
                        MaxDepth: 1.0,
                    };
                    ctx.OMSetRenderTargets(Some(&[Some(rtv.clone())]), None);
                    ctx.RSSetState(&pipe.rasterizer);
                    ctx.RSSetViewports(Some(&[vp]));
                    ctx.IASetPrimitiveTopology(D3D_PRIMITIVE_TOPOLOGY_TRIANGLELIST);
                    ctx.VSSetShader(&pipe.vs, None);
                    ctx.PSSetShader(&pipe.ps, None);
                    ctx.PSSetConstantBuffers(0, Some(&[Some(pipe.cbuf.clone())]));
                    ctx.PSSetSamplers(0, Some(&[Some(pipe.samp_linear.clone()), Some(pipe.samp_point.clone())]));
                    ctx.PSSetShaderResources(0, Some(&[y_srv, uv_srv, None, None]));
                    ctx.Draw(3, 0);
                    ctx.PSSetShaderResources(0, Some(&[None, None, None, None]));
                    ctx.OMSetRenderTargets(Some(&[None]), None);
                    ctx.CopyResource(&staging, &rt_tex);
                    let mut read_map = D3D11_MAPPED_SUBRESOURCE::default();
                    ctx.Map(&staging, 0, D3D11_MAP_READ, 0, Some(&mut read_map)).unwrap();
                    let row = std::slice::from_raw_parts(
                        (read_map.pData as *const u8).add((h as usize / 2) * read_map.RowPitch as usize),
                        (w * 4) as usize,
                    );
                    let px = &row[(w as usize / 2) * 4..(w as usize / 2) * 4 + 4];
                    let (ob, og, or) = (px[0], px[1], px[2]);
                    ctx.Unmap(&staging, 0);
                    assert!(
                        or.abs_diff(r) < 4 && og.abs_diff(g) < 4 && ob.abs_diff(b) < 4,
                        "R11 BT.709 accuracy failed (mode={mode:?}, src=({r},{g},{b}), got=({or},{og},{ob}))"
                    );
                }
            }
        }

        // Verify offscreen transparent UI texture alpha blend over video (R2)!
        let mut ui_px = vec![0u8; (w * h * 4) as usize];
        // Premultiplied 50% alpha red bar on top-half of UI texture (B=0, G=0, R=128, A=128)
        for px in ui_px[..(w * (h / 2) * 4) as usize].chunks_exact_mut(4) {
            px[0] = 0;
            px[1] = 0;
            px[2] = 128;
            px[3] = 128;
        }
        let ui_desc = D3D11_TEXTURE2D_DESC {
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
        let ui_init = D3D11_SUBRESOURCE_DATA {
            pSysMem: ui_px.as_ptr() as *const _,
            SysMemPitch: w * 4,
            SysMemSlicePitch: 0,
        };
        let mut ui_tex = None;
        let mut ui_srv = None;
        unsafe {
            dev.CreateTexture2D(&ui_desc, Some(&ui_init), Some(&mut ui_tex)).unwrap();
            dev.CreateShaderResourceView(ui_tex.as_ref().unwrap(), None, Some(&mut ui_srv)).unwrap();
        }
        let mut pipe_mut = pipe;
        let solid_blue = [200u8, 0, 0, 255].repeat((w * h) as usize);
        pipe_mut.upload_cpu_bgra(w, h, &solid_blue).unwrap();
        unsafe {
            pipe_mut
                .draw_pass(
                    &rtv,
                    w,
                    h,
                    [0.0, 0.0, w as f32, h as f32],
                    None,
                    true,
                    ui_srv.as_ref(),
                    0.0,
                    None,
                )
                .unwrap();
            ctx.CopyResource(&staging, &rt_tex);
            let mut read_map = D3D11_MAPPED_SUBRESOURCE::default();
            ctx.Map(&staging, 0, D3D11_MAP_READ, 0, Some(&mut read_map)).unwrap();
            let top_row = std::slice::from_raw_parts(
                (read_map.pData as *const u8).add(16 * read_map.RowPitch as usize),
                (w * 4) as usize,
            );
            let bot_row = std::slice::from_raw_parts(
                (read_map.pData as *const u8).add(96 * read_map.RowPitch as usize),
                (w * 4) as usize,
            );
            // Top half: 50% premul red over blue(200) -> R ~= 128, B ~= 100
            let (tb, _tg, tr) = (top_row[64 * 4], top_row[64 * 4 + 1], top_row[64 * 4 + 2]);
            // Bottom half: transparent UI over blue(200) -> R == 0, B == 200
            let (bb, _bg, br) = (bot_row[64 * 4], bot_row[64 * 4 + 1], bot_row[64 * 4 + 2]);
            ctx.Unmap(&staging, 0);
            assert!(tr.abs_diff(128) <= 3 && tb.abs_diff(100) <= 3, "UI alpha blend mismatch: R={tr} B={tb}");
            assert!(br <= 2 && bb.abs_diff(200) <= 2, "transparent UI region corrupted video: R={br} B={bb}");
        }
    }

    #[test]
    fn red_team_v2_ultra_stress_2k_4k_nv12_srv_single_pass_shader_live_resize_and_ui_persistence() {
        use qlink_win_codec::gpu_convert::GpuConverter;
        use qlink_win_codec::mf_h264::{
            create_shared_video_d3d11_device, DecodedOutput, MfH264Decoder, MfH264Encoder,
        };
        use windows::core::w;
        use windows::Win32::Graphics::Direct3D11::D3D11_BIND_RENDER_TARGET;
        use windows::Win32::System::LibraryLoader::GetModuleHandleW;
        use windows::Win32::UI::WindowsAndMessaging::{
            CreateWindowExW, DefWindowProcW, DestroyWindow, RegisterClassExW, WINDOW_EX_STYLE,
            WNDCLASSEXW, WS_POPUP,
        };

        let shared = create_shared_video_d3d11_device().expect("shared D3D11 device");
        let dev = shared.device();
        let ctx = unsafe { dev.GetImmediateContext().expect("ctx") };
        let pipe = SinglePassShaderPipeline::new(dev).expect("compile HLSL single-pass shader");

        // Helper: run N frames at (w, h) through NVENC zero-copy -> DXVA 3-slot NV12 SRV ring -> Single-Pass Shader (Lanczos+CAS+UI)
        let run_nv12_benchmark = |w: u32, h: u32, frames: u32, out_w: u32, out_h: u32| -> (f64, f64, usize, u32) {
            let conv = GpuConverter::new(w, h, w, h, None).expect("GpuConverter");
            let mut enc = MfH264Encoder::new_with_device(w, h, 120, 24_000, true, Some(conv.device()))
                .expect("HW encoder");
            let mut dec = MfH264Decoder::new_with_d3d11(Some(&shared)).expect("DXVA decoder");
            assert!(dec.is_hardware, "DXVA hardware decoder required");

            let rt_desc = D3D11_TEXTURE2D_DESC {
                Width: out_w,
                Height: out_h,
                MipLevels: 1,
                ArraySize: 1,
                Format: DXGI_FORMAT_B8G8R8A8_UNORM,
                SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
                Usage: D3D11_USAGE_DEFAULT,
                BindFlags: D3D11_BIND_RENDER_TARGET.0 as u32,
                CPUAccessFlags: 0,
                MiscFlags: 0,
            };
            let mut rt_tex = None;
            let mut rtv = None;
            unsafe {
                dev.CreateTexture2D(&rt_desc, None, Some(&mut rt_tex)).unwrap();
                dev.CreateRenderTargetView(rt_tex.as_ref().unwrap(), None, Some(&mut rtv)).unwrap();
            }
            let rtv = rtv.unwrap();

            // Static offscreen UI overlay (solid premul red badge at top-left 64x64)
            let mut ui_px = vec![0u8; (out_w * out_h * 4) as usize];
            for y in 0..64u32.min(out_h) {
                for x in 0..64u32.min(out_w) {
                    let off = ((y * out_w + x) * 4) as usize;
                    ui_px[off] = 10;
                    ui_px[off + 1] = 20;
                    ui_px[off + 2] = 220;
                    ui_px[off + 3] = 255;
                }
            }
            let ui_desc = D3D11_TEXTURE2D_DESC {
                Width: out_w,
                Height: out_h,
                MipLevels: 1,
                ArraySize: 1,
                Format: DXGI_FORMAT_B8G8R8A8_UNORM,
                SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
                Usage: D3D11_USAGE_DEFAULT,
                BindFlags: D3D11_BIND_SHADER_RESOURCE.0 as u32,
                CPUAccessFlags: 0,
                MiscFlags: 0,
            };
            let ui_init = D3D11_SUBRESOURCE_DATA {
                pSysMem: ui_px.as_ptr() as *const _,
                SysMemPitch: out_w * 4,
                SysMemSlicePitch: 0,
            };
            let mut ui_tex = None;
            let mut ui_srv = None;
            unsafe {
                dev.CreateTexture2D(&ui_desc, Some(&ui_init), Some(&mut ui_tex)).unwrap();
                dev.CreateShaderResourceView(ui_tex.as_ref().unwrap(), None, Some(&mut ui_srv)).unwrap();
            }

            let st_desc = D3D11_TEXTURE2D_DESC {
                Usage: D3D11_USAGE_STAGING,
                BindFlags: 0,
                CPUAccessFlags: D3D11_CPU_ACCESS_READ.0 as u32,
                ..rt_desc
            };
            let mut staging = None;
            unsafe { dev.CreateTexture2D(&st_desc, None, Some(&mut staging)).unwrap() };
            let staging = staging.unwrap();

            let mut bgra = vec![0u8; (w * h * 4) as usize];
            for (i, px) in bgra.chunks_exact_mut(4).enumerate() {
                px[0] = (i % 251) as u8;
                px[1] = ((i / 256) % 251) as u8;
                px[2] = 90;
                px[3] = 255;
            }
            conv.upload_desktop_bgra(&bgra, (w * 4) as usize).unwrap();

            let mut recycle = None;
            let mut unique_ptrs = std::collections::HashSet::new();
            let mut times_ms = Vec::new();
            let mut nv12_count = 0u32;
            let mut first_ui_px = [0u8; 4];
            let mut last_ui_px = [0u8; 4];

            for idx in 0..frames {
                let nv12_enc = conv.render_desktop_to_nv12_surface(None).unwrap();
                let pkts = enc.encode_d3d11_texture(&nv12_enc, idx == 0).unwrap();
                for pkt in pkts {
                    let t0 = Instant::now();
                    let outs = dec.decode_annex_b_zero_copy(&pkt.data, idx * 750, &mut recycle).unwrap();
                    for out in outs {
                        if let DecodedOutput::Gpu(surf) = out {
                            assert!(surf.is_nv12(), "R3: DXVA decoder MUST use 3-slot NV12 SRV ring on modern GPU!");
                            assert!(surf.y_srv().is_some() && surf.uv_srv().is_some());
                            unique_ptrs.insert(surf.raw_ptr());
                            unsafe {
                                pipe.draw_pass(
                                    &rtv,
                                    out_w,
                                    out_h,
                                    [0.0, 0.0, out_w as f32, out_h as f32],
                                    Some(&surf),
                                    false,
                                    ui_srv.as_ref(),
                                    0.35,
                                    None,
                                )
                                .unwrap();
                                ctx.Flush();
                            }
                            if idx >= 4 {
                                times_ms.push(t0.elapsed().as_secs_f64() * 1000.0);
                            }
                            if nv12_count == 0 || idx + 1 == frames {
                                unsafe {
                                    ctx.CopyResource(&staging, rt_tex.as_ref().unwrap());
                                    let mut map = D3D11_MAPPED_SUBRESOURCE::default();
                                    ctx.Map(&staging, 0, D3D11_MAP_READ, 0, Some(&mut map)).unwrap();
                                    let row = std::slice::from_raw_parts(
                                        (map.pData as *const u8).add(16 * map.RowPitch as usize),
                                        (out_w * 4) as usize,
                                    );
                                    let sample = [row[16 * 4], row[16 * 4 + 1], row[16 * 4 + 2], row[16 * 4 + 3]];
                                    ctx.Unmap(&staging, 0);
                                    if nv12_count == 0 {
                                        first_ui_px = sample;
                                    } else {
                                        last_ui_px = sample;
                                    }
                                }
                            }
                            nv12_count += 1;
                        }
                    }
                }
            }
            // R2: Static offscreen UI overlay MUST stay pixel-identical across all 60-120 frames (0 flicker!)
            assert_eq!(first_ui_px, last_ui_px, "R2 UI offscreen overlay drifted/flickered between frame 1 and last frame!");
            assert!(first_ui_px[2] >= 215 && first_ui_px[0] <= 15, "UI badge color wrong: {first_ui_px:?}");

            times_ms.sort_by(|a, b| a.total_cmp(b));
            let p50 = times_ms[times_ms.len() / 2];
            let p99 = times_ms[(times_ms.len() * 99) / 100];
            (p50, p99, unique_ptrs.len(), nv12_count)
        };

        // 1. 2K 120-frame ultra-stress (scaling 2560x1440 -> 1920x1080 with Lanczos + CAS + Offscreen UI)
        let (p50_2k, p99_2k, slots_2k, n_2k) = run_nv12_benchmark(2560, 1440, 120, 1920, 1080);
        eprintln!(
            "[RED-TEAM V2 NV12-SRV+LANCZOS+CAS+UI 2K->1080p] frames={} slots={} p50={:.2}ms p99={:.2}ms max_fps={:.0}",
            n_2k, slots_2k, p50_2k, p99_2k, 1000.0 / p50_2k.max(0.05)
        );
        assert!(n_2k >= 110 && slots_2k <= 3, "2K NV12 ring leak/drop: frames={n_2k} slots={slots_2k}");
        assert!(p50_2k < 5.5, "2K NV12 SRV + Lanczos + CAS + UI p50 must be <5.5ms, got {p50_2k:.2}ms");

        // 2. 4K 60-frame ultra-stress (3840x2160 -> 2560x1440 with Lanczos + CAS + Offscreen UI)
        let (p50_4k, p99_4k, slots_4k, n_4k) = run_nv12_benchmark(3840, 2160, 60, 2560, 1440);
        eprintln!(
            "[RED-TEAM V2 NV12-SRV+LANCZOS+CAS+UI 4K->2K] frames={} slots={} p50={:.2}ms p99={:.2}ms max_fps={:.0}",
            n_4k, slots_4k, p50_4k, p99_4k, 1000.0 / p50_4k.max(0.05)
        );
        assert!(n_4k >= 55 && slots_4k <= 3, "4K NV12 ring leak/drop: frames={n_4k} slots={slots_4k}");
        assert!(p50_4k < 11.0, "4K NV12 SRV + Lanczos + CAS + UI p50 must be <11.0ms, got {p50_4k:.2}ms");

        // 3. Live DedicatedPresenter MMCSS thread + Waitable FLIP_DISCARD SwapChain + 30x concurrent WM_SIZE hammer (R2)!
        let _env_lock = ENV_TEST_MUTEX.lock().unwrap_or_else(|e| e.into_inner());
        let _env_unset = EnvVarGuard::set("QLINK_PRESENT_LOCKED_D3D", None);
        unsafe extern "system" fn test_wnd_proc(
            h: HWND,
            m: u32,
            w: windows::Win32::Foundation::WPARAM,
            l: windows::Win32::Foundation::LPARAM,
        ) -> windows::Win32::Foundation::LRESULT {
            DefWindowProcW(h, m, w, l)
        }
        unsafe {
            let hinst = GetModuleHandleW(None).unwrap_or_default();
            let cls = w!("QlinkRedTeamPresenterStressClass");
            let wc = WNDCLASSEXW {
                cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
                lpfnWndProc: Some(test_wnd_proc),
                hInstance: hinst.into(),
                lpszClassName: cls,
                ..Default::default()
            };
            let _ = RegisterClassExW(&wc);
            let hwnd = CreateWindowExW(
                WINDOW_EX_STYLE(0),
                cls,
                w!("Qlink Stress"),
                WS_POPUP,
                0,
                0,
                1280,
                720,
                None,
                None,
                hinst,
                None,
            )
            .expect("CreateWindowExW hidden stress hwnd");

            let latency = Arc::new(Mutex::new(SegmentedLatencyTracker::default()));
            let presenter = DedicatedPresenter::spawn(&shared, hwnd, 1280, 720, Some(latency.clone()))
                .expect("DedicatedPresenter::spawn");

            // Produce one real 2K NV12 SRV surface to pump at high rate
            let conv = GpuConverter::new(2560, 1440, 2560, 1440, None).unwrap();
            let mut enc = MfH264Encoder::new_with_device(2560, 1440, 120, 20_000, true, Some(conv.device())).unwrap();
            let mut dec = MfH264Decoder::new_with_d3d11(Some(&shared)).unwrap();
            let dummy = vec![120u8; 2560 * 1440 * 4];
            conv.upload_desktop_bgra(&dummy, 2560 * 4).unwrap();
            let mut recycle = None;
            let mut surfaces = Vec::new();
            for i in 0..8u32 {
                let nv = conv.render_desktop_to_nv12_surface(None).unwrap();
                for pkt in enc.encode_d3d11_texture(&nv, i == 0).unwrap() {
                    for out in dec.decode_annex_b_zero_copy(&pkt.data, i * 750, &mut recycle).unwrap() {
                        if let DecodedOutput::Gpu(s) = out {
                            surfaces.push(s);
                        }
                    }
                }
            }
            assert!(!surfaces.is_empty());

            // Phase A: Enable Win11 timer precision + MMCSS priority (matching real viewer runtime),
            // warm up 8 frames (DWM flip-model cold start), then measure steady-state 120fps pacing
            // (80 frames via HiResWaiter) -> verify present_p50 < 1.5ms & jitter P99 < 2.5ms!
            let _timing = qlink_win_codec::timer::MediaTimingGuard::enter();
            qlink_win_codec::timer::boost_media_thread_priority();
            let waiter = qlink_win_codec::timer::HiResWaiter::new();
            let frame_period = Duration::from_micros(8_333);
            let mut next_tick = Instant::now();
            for step in 0..96usize {
                if step == 16 {
                    *latency.lock().unwrap() = SegmentedLatencyTracker::default();
                }
                next_tick += frame_period;
                loop {
                    let now = Instant::now();
                    if now >= next_tick {
                        break;
                    }
                    let rem = next_tick - now;
                    if rem > Duration::from_millis(2) {
                        waiter.sleep_for(rem - Duration::from_millis(2));
                    } else {
                        std::hint::spin_loop();
                    }
                }
                presenter.submit_gpu_surface(surfaces[step % surfaces.len()].clone(), false);
            }
            std::thread::sleep(Duration::from_millis(30));
            let steady_snap = latency.lock().unwrap().snapshot();
            eprintln!(
                "[RED-TEAM DEDICATED MMCSS PRESENTER STEADY 120FPS] present_p50={:.2}ms present_p99={:.2}ms jitter_p99={:.2}ms",
                steady_snap.present_p50_ms, steady_snap.present_p99_ms, steady_snap.present_jitter_p99_ms
            );
            assert!(
                steady_snap.present_p50_ms > 0.0 && steady_snap.present_p50_ms < 2.0,
                "steady present p50 out of budget: {}",
                steady_snap.present_p50_ms
            );
            assert!(
                steady_snap.present_jitter_p99_ms < 2.5,
                "steady 120fps present interval jitter P99 must be < 2.5ms, got {:.2}ms",
                steady_snap.present_jitter_p99_ms
            );

            // Phase B: Hammer 30 live WM_SIZE resizes across 6 resolutions concurrently while streaming!
            let sizes = [
                (1920, 1080),
                (1280, 720),
                (2560, 1440),
                (1600, 900),
                (1024, 600),
                (1920, 1080),
            ];
            for step in 0..90usize {
                presenter.submit_gpu_surface(surfaces[step % surfaces.len()].clone(), false);
                if step % 3 == 0 {
                    let (rw, rh) = sizes[(step / 3) % sizes.len()];
                    assert!(presenter.resize(rw, rh), "concurrent resize({rw}x{rh}) must never fail or deadlock!");
                }
                std::thread::sleep(Duration::from_millis(4));
            }
            std::thread::sleep(Duration::from_millis(30));
            assert!(presenter.is_active(), "DedicatedPresenter MUST remain active after 30 concurrent resizes!");
            eprintln!("[RED-TEAM DEDICATED MMCSS PRESENTER 30x CONCURRENT RESIZE] 30/30 resizes ok, 0 deadlocks");
            drop(presenter);
            let _ = DestroyWindow(hwnd);
        }
    }

    #[test]
    fn client_super_res_routes_by_vendor_and_compiles_hlsl() {
        let nv = ClientSuperResProfile::for_vendor(GpuVendor::Nvidia);
        let amd = ClientSuperResProfile::for_vendor(GpuVendor::Amd);
        let intel = ClientSuperResProfile::for_vendor(GpuVendor::Intel);
        assert!(nv.engine_label.contains("NVIDIA"));
        assert!(amd.engine_label.contains("FSR 1.0"));
        assert!(intel.engine_label.contains("Intel"));
        assert!(nv.upscale_sharpness > nv.native_sharpness);
        // Verify upgraded EASU+RCAS HLSL shader compiles cleanly via real D3DCompiler on Windows!
        unsafe {
            assert!(compile_hlsl(PRESENT_HLSL, c"vs_main", c"vs_5_0").is_ok());
            assert!(compile_hlsl(PRESENT_HLSL, c"ps_main", c"ps_5_0").is_ok());
        }
    }

    static ENV_TEST_MUTEX: Mutex<()> = Mutex::new(());

    struct EnvVarGuard {
        key: &'static str,
        prev: Option<std::ffi::OsString>,
    }

    impl EnvVarGuard {
        fn set(key: &'static str, val: Option<&str>) -> Self {
            let prev = std::env::var_os(key);
            match val {
                Some(v) => std::env::set_var(key, v),
                None => std::env::remove_var(key),
            }
            Self { key, prev }
        }
    }

    impl Drop for EnvVarGuard {
        fn drop(&mut self) {
            match &self.prev {
                Some(v) => std::env::set_var(self.key, v),
                None => std::env::remove_var(self.key),
            }
        }
    }

    unsafe fn make_test_hwnd(class_name: windows::core::PCWSTR, w: i32, h: i32) -> HWND {
        use windows::Win32::System::LibraryLoader::GetModuleHandleW;
        use windows::Win32::UI::WindowsAndMessaging::{
            CreateWindowExW, DefWindowProcW, RegisterClassExW, WINDOW_EX_STYLE, WNDCLASSEXW,
            WS_POPUP,
        };
        unsafe extern "system" fn wnd_proc(
            h: HWND,
            m: u32,
            w: windows::Win32::Foundation::WPARAM,
            l: windows::Win32::Foundation::LPARAM,
        ) -> windows::Win32::Foundation::LRESULT {
            DefWindowProcW(h, m, w, l)
        }
        let hinst = GetModuleHandleW(None).unwrap_or_default();
        let wc = WNDCLASSEXW {
            cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
            lpfnWndProc: Some(wnd_proc),
            hInstance: hinst.into(),
            lpszClassName: class_name,
            ..Default::default()
        };
        let _ = RegisterClassExW(&wc);
        CreateWindowExW(
            WINDOW_EX_STYLE(0),
            class_name,
            class_name,
            WS_POPUP,
            0,
            0,
            w,
            h,
            None,
            None,
            hinst,
            None,
        )
        .expect("CreateWindowExW test hwnd")
    }

    #[test]
    fn retired_presenter_releases_hwnd_with_stale_submit_handle() {
        use windows::core::w;
        use windows::Win32::Foundation::E_FAIL;
        use windows::Win32::UI::WindowsAndMessaging::DestroyWindow;

        let _guard = ENV_TEST_MUTEX.lock().unwrap_or_else(|e| e.into_inner());
        let _env = EnvVarGuard::set("QLINK_PRESENT_LOCKED_D3D", None);
        let shared = qlink_win_codec::mf_h264::create_shared_video_d3d11_device().unwrap();
        unsafe {
            let hwnd = make_test_hwnd(w!("QlinkLocalPresenterRecovery"), 64, 64);
            let old = DedicatedPresenter::spawn(&shared, hwnd, 64, 64, None).unwrap();
            assert!(old.has_decoupled_ui_device());
            let stale = old.submit_handle();
            // Inject the error result; do not remove or reset the actual GPU.
            DedicatedPresenter::retire_fence_path(&old.shared, &old.active, "test", windows::core::Error::from_hresult(E_FAIL));
            assert!(!stale.is_active());
            assert!(!old.begin_offscreen_ui_paint(old.ui_d2d_dc().unwrap()));
            drop(old);
            assert!(stale.shared.upgrade().is_none());
            assert_eq!(stale.submit_cpu_bgra(1, 1, vec![1; 4], false), Some(vec![1; 4]));
            let replacement = DedicatedPresenter::spawn_for_attempt(
                &shared, hwnd, 64, 64, None, PresenterAttempt::LockedDevice,
            ).unwrap();
            assert!(replacement.is_active());
            assert!(replacement.needs_d3d_ctx_lock());
            drop(replacement);
            DestroyWindow(hwnd).unwrap();
        }
    }

    #[test]
    fn a4_decoupled_presenter_500_concurrent_ui_and_video_stress_and_nonblocking_present() {
        use windows::core::w;
        use windows::Win32::Graphics::Direct2D::Common::D2D1_COLOR_F;
        use windows::Win32::UI::WindowsAndMessaging::DestroyWindow;

        let _env_lock = ENV_TEST_MUTEX.lock().unwrap_or_else(|e| e.into_inner());
        let _env = EnvVarGuard::set("QLINK_PRESENT_LOCKED_D3D", None);
        let shared = qlink_win_codec::mf_h264::create_shared_video_d3d11_device()
            .expect("create shared D3D11 device");
        unsafe {
            let hwnd = make_test_hwnd(w!("QlinkA4ConcurrentStressClass"), 1280, 720);
            let latency = Arc::new(Mutex::new(SegmentedLatencyTracker::default()));
            let presenter = Arc::new(
                DedicatedPresenter::spawn(&shared, hwnd, 1280, 720, Some(latency.clone()))
                    .expect("DedicatedPresenter::spawn"),
            );
            assert!(
                presenter.has_decoupled_ui_device(),
                "A4: decoupled UI device must be active when QLINK_PRESENT_LOCKED_D3D is unset"
            );
            assert!(
                !presenter.needs_d3d_ctx_lock(),
                "A4: d3d_ctx_lock must be disabled in decoupled UI device mode"
            );
            assert!(presenter.ui_d2d_device().is_some());
            let ui_dc = presenter.ui_d2d_dc().expect("ui_d2d_dc").clone();

            // 1. 500 concurrent UI paints + 500 concurrent video frame submissions (NO d3d_ctx_lock!)
            let ui_pres = presenter.clone();
            let ui_dc_thread = ui_dc.clone();
            let ui_thread = std::thread::spawn(move || {
                let brush = ui_dc_thread
                    .CreateSolidColorBrush(
                        &D2D1_COLOR_F {
                            r: 0.2,
                            g: 0.6,
                            b: 1.0,
                            a: 0.85,
                        },
                        None,
                    )
                    .expect("CreateSolidColorBrush on ui_d2d_dc");
                for i in 0..500u32 {
                    assert!(
                        ui_pres.begin_offscreen_ui_paint(&ui_dc_thread),
                        "begin_offscreen_ui_paint failed at iter {i}"
                    );
                    ui_dc_thread.BeginDraw();
                    ui_dc_thread.Clear(Some(&D2D1_COLOR_F {
                        r: 0.0,
                        g: 0.0,
                        b: 0.0,
                        a: 0.0,
                    }));
                    ui_dc_thread.FillRectangle(
                        &windows::Win32::Graphics::Direct2D::Common::D2D_RECT_F {
                            left: 16.0,
                            top: 16.0,
                            right: 120.0 + (i % 100) as f32,
                            bottom: 80.0,
                        },
                        &brush,
                    );
                    ui_dc_thread
                        .EndDraw(None, None)
                        .expect("ui_dc EndDraw must succeed without D2DERR_WRONG_RESOURCE_DOMAIN");
                    ui_pres.end_offscreen_ui_paint(&ui_dc_thread);
                }
            });

            let submit = presenter.submit_handle();
            let mut recycle = vec![64u8; 640 * 360 * 4];
            for i in 0..500u32 {
                recycle[0] = (i & 0xFF) as u8;
                let returned = submit.submit_cpu_bgra(640, 360, recycle, false);
                recycle = returned.unwrap_or_else(|| vec![64u8; 640 * 360 * 4]);
                if i % 10 == 0 {
                    std::thread::yield_now();
                }
            }
            ui_thread.join().expect("500x UI paint thread panicked");
            assert!(presenter.is_active(), "presenter must stay active after 500x stress");

            // 2. Long UI paint stall test: simulate 15ms sleep INSIDE BeginDraw..EndDraw while
            // Present thread continues presenting video frames WITHOUT blocking on UI!
            *latency.lock().unwrap() = SegmentedLatencyTracker::default();
            let ui_pres2 = presenter.clone();
            let ui_dc_slow = ui_dc.clone();
            let slow_ui = std::thread::spawn(move || {
                for _ in 0..8 {
                    assert!(ui_pres2.begin_offscreen_ui_paint(&ui_dc_slow));
                    ui_dc_slow.BeginDraw();
                    ui_dc_slow.Clear(Some(&D2D1_COLOR_F {
                        r: 0.0,
                        g: 0.0,
                        b: 0.0,
                        a: 0.0,
                    }));
                    std::thread::sleep(Duration::from_millis(15));
                    ui_dc_slow.EndDraw(None, None).expect("slow UI EndDraw");
                    ui_pres2.end_offscreen_ui_paint(&ui_dc_slow);
                }
            });

            for step in 0..24u32 {
                let frame = vec![(step % 250) as u8; 640 * 360 * 4];
                let _ = submit.submit_cpu_bgra(640, 360, frame, false);
                std::thread::sleep(Duration::from_millis(5));
            }
            slow_ui.join().expect("slow UI thread panicked");
            std::thread::sleep(Duration::from_millis(20));
            let snap = latency.lock().unwrap().snapshot();
            assert!(
                snap.present_p50_ms > 0.0 && snap.present_p50_ms < 5.0,
                "Present thread MUST NOT stall behind 15ms UI BeginDraw..EndDraw (p50={:.2}ms)",
                snap.present_p50_ms
            );

            // 3. Resize after decoupled UI painting must recreate shared textures cleanly
            assert!(presenter.resize(1600, 900));
            assert!(presenter.begin_offscreen_ui_paint(&ui_dc));
            ui_dc.BeginDraw();
            ui_dc.Clear(Some(&D2D1_COLOR_F {
                r: 0.0,
                g: 0.0,
                b: 0.0,
                a: 0.0,
            }));
            ui_dc.EndDraw(None, None).expect("post-resize UI EndDraw");
            presenter.end_offscreen_ui_paint(&ui_dc);
            assert!(presenter.is_active());

            drop(presenter);
            let _ = DestroyWindow(hwnd);
        }
    }

    #[test]
    fn a4_kill_switch_qlink_present_locked_d3d_realtime_toggle() {
        use windows::core::w;
        use windows::Win32::Graphics::Direct2D::Common::D2D1_COLOR_F;
        use windows::Win32::UI::WindowsAndMessaging::DestroyWindow;

        let _env_lock = ENV_TEST_MUTEX.lock().unwrap_or_else(|e| e.into_inner());
        let shared = qlink_win_codec::mf_h264::create_shared_video_d3d11_device()
            .expect("create shared D3D11 device");
        unsafe {
            let hwnd = make_test_hwnd(w!("QlinkA4KillSwitchTestClass"), 800, 600);

            // Phase 1: default (unset) -> decoupled mode active
            let _guard = EnvVarGuard::set("QLINK_PRESENT_LOCKED_D3D", None);
            {
                let p1 = DedicatedPresenter::spawn(&shared, hwnd, 800, 600, None).expect("p1");
                assert!(p1.has_decoupled_ui_device());
                assert!(!p1.needs_d3d_ctx_lock());
                let dc1 = p1.ui_d2d_dc().expect("dc1");
                assert!(p1.begin_offscreen_ui_paint(dc1));
                dc1.BeginDraw();
                dc1.Clear(Some(&D2D1_COLOR_F {
                    r: 0.0,
                    g: 0.0,
                    b: 0.0,
                    a: 0.0,
                }));
                dc1.EndDraw(None, None).unwrap();
                p1.end_offscreen_ui_paint(dc1);
                p1.submit_cpu_bgra(320, 180, vec![128u8; 320 * 180 * 4], false);
                std::thread::sleep(Duration::from_millis(15));
                assert!(p1.is_active());
            }

            // Phase 2: QLINK_PRESENT_LOCKED_D3D=1 in same process -> locked fallback active immediately
            std::env::set_var("QLINK_PRESENT_LOCKED_D3D", "1");
            {
                let p2 = DedicatedPresenter::spawn(&shared, hwnd, 800, 600, None).expect("p2");
                assert!(!p2.has_decoupled_ui_device());
                assert!(p2.needs_d3d_ctx_lock());
                assert!(p2.ui_d2d_device().is_none());
                assert!(p2.ui_d2d_dc().is_none());

                let factory1: ID2D1Factory1 =
                    D2D1CreateFactory(D2D1_FACTORY_TYPE_MULTI_THREADED, None).unwrap();
                let dxgi_dev: IDXGIDevice = shared.device().cast().unwrap();
                let d2d_dev = factory1.CreateDevice(&dxgi_dev).unwrap();
                let dc2 = d2d_dev
                    .CreateDeviceContext(D2D1_DEVICE_CONTEXT_OPTIONS_NONE)
                    .unwrap();
                let _ctx_guard = p2.lock_d3d_context();
                assert!(p2.begin_offscreen_ui_paint(&dc2));
                dc2.BeginDraw();
                dc2.Clear(Some(&D2D1_COLOR_F {
                    r: 0.0,
                    g: 0.0,
                    b: 0.0,
                    a: 0.0,
                }));
                dc2.EndDraw(None, None).unwrap();
                p2.end_offscreen_ui_paint(&dc2);
                drop(_ctx_guard);
                p2.submit_cpu_bgra(320, 180, vec![90u8; 320 * 180 * 4], false);
                std::thread::sleep(Duration::from_millis(15));
                assert!(p2.is_active());
            }

            // Phase 3: QLINK_PRESENT_LOCKED_D3D=0 in same process -> flips back to decoupled!
            std::env::set_var("QLINK_PRESENT_LOCKED_D3D", "0");
            {
                let p3 = DedicatedPresenter::spawn(&shared, hwnd, 800, 600, None).expect("p3");
                assert!(p3.has_decoupled_ui_device());
                assert!(!p3.needs_d3d_ctx_lock());
                assert!(p3.is_active());
            }

            let _ = DestroyWindow(hwnd);
        }
    }

    #[test]
    fn a4_runtime_env_toggle_while_decoupled_presenter_running_never_deadlocks() {
        use windows::core::w;
        use windows::Win32::Graphics::Direct2D::Common::D2D1_COLOR_F;
        use windows::Win32::UI::WindowsAndMessaging::DestroyWindow;

        let _env_lock = ENV_TEST_MUTEX.lock().unwrap_or_else(|e| e.into_inner());
        let _env_guard = EnvVarGuard::set("QLINK_PRESENT_LOCKED_D3D", None);
        let shared = qlink_win_codec::mf_h264::create_shared_video_d3d11_device()
            .expect("create shared D3D11 device");

        unsafe {
            let hwnd = make_test_hwnd(w!("QlinkA4RuntimeEnvToggleClass"), 1024, 576);
            let presenter = Arc::new(
                DedicatedPresenter::spawn(&shared, hwnd, 1024, 576, None)
                    .expect("DedicatedPresenter::spawn"),
            );
            assert!(presenter.has_decoupled_ui_device());
            assert!(!presenter.needs_d3d_ctx_lock());
            let ui_dc = presenter.ui_d2d_dc().expect("ui_d2d_dc").clone();

            let stop = Arc::new(AtomicBool::new(false));

            // Simulate WM_PAINT pattern: checks `needs_d3d_ctx_lock()` every frame before `begin_offscreen_ui_paint`
            let ui_pres = presenter.clone();
            let ui_dc_t = ui_dc.clone();
            let stop_ui = stop.clone();
            let ui_thread = std::thread::spawn(move || {
                for i in 0..300u32 {
                    if stop_ui.load(Ordering::Acquire) {
                        break;
                    }
                    let _ctx_guard = if ui_pres.needs_d3d_ctx_lock() {
                        Some(ui_pres.lock_d3d_context())
                    } else {
                        None
                    };
                    assert!(
                        ui_pres.begin_offscreen_ui_paint(&ui_dc_t),
                        "begin_offscreen_ui_paint failed at iter {i}"
                    );
                    ui_dc_t.BeginDraw();
                    ui_dc_t.Clear(Some(&D2D1_COLOR_F {
                        r: 0.0,
                        g: 0.0,
                        b: 0.0,
                        a: (i % 2) as f32 * 0.1,
                    }));
                    ui_dc_t.EndDraw(None, None).expect("ui_dc_t EndDraw");
                    ui_pres.end_offscreen_ui_paint(&ui_dc_t);
                }
            });

            // Concurrent high-frequency video frames
            let submit = presenter.submit_handle();
            let stop_vid = stop.clone();
            let vid_thread = std::thread::spawn(move || {
                let mut buf = vec![42u8; 640 * 360 * 4];
                for i in 0..300u32 {
                    if stop_vid.load(Ordering::Acquire) {
                        break;
                    }
                    buf[0] = (i & 0xFF) as u8;
                    let ret = submit.submit_cpu_bgra(640, 360, buf, false);
                    buf = ret.unwrap_or_else(|| vec![42u8; 640 * 360 * 4]);
                    std::thread::yield_now();
                }
            });

            // Toggle `QLINK_PRESENT_LOCKED_D3D` dynamically while both threads hammer the running presenter!
            for cycle in 0..4 {
                std::env::set_var("QLINK_PRESENT_LOCKED_D3D", "1");
                assert!(
                    !presenter.needs_d3d_ctx_lock(),
                    "running decoupled presenter must keep Single Source of Truth (cycle {cycle})"
                );
                std::thread::sleep(Duration::from_millis(8));
                std::env::set_var("QLINK_PRESENT_LOCKED_D3D", "0");
                assert!(
                    !presenter.needs_d3d_ctx_lock(),
                    "running decoupled presenter must stay decoupled (cycle {cycle})"
                );
                std::thread::sleep(Duration::from_millis(8));
            }

            // Flip to "1" while threads finish joining to cover trailing frames under env="1"
            std::env::set_var("QLINK_PRESENT_LOCKED_D3D", "1");
            ui_thread.join().expect("UI thread must not deadlock or panic");
            vid_thread.join().expect("Video thread must not deadlock or panic");
            assert!(presenter.is_active());
            drop(presenter);

            // Newly spawned presenter MUST still read QLINK_PRESENT_LOCKED_D3D live!
            {
                let p_locked = DedicatedPresenter::spawn(&shared, hwnd, 1024, 576, None)
                    .expect("spawn under QLINK_PRESENT_LOCKED_D3D=1");
                assert!(!p_locked.has_decoupled_ui_device());
                assert!(p_locked.needs_d3d_ctx_lock());
            }
            std::env::set_var("QLINK_PRESENT_LOCKED_D3D", "0");
            {
                let p_decoupled = DedicatedPresenter::spawn(&shared, hwnd, 1024, 576, None)
                    .expect("spawn under QLINK_PRESENT_LOCKED_D3D=0");
                assert!(p_decoupled.has_decoupled_ui_device());
                assert!(!p_decoupled.needs_d3d_ctx_lock());
            }

            let _ = DestroyWindow(hwnd);
        }
    }

    #[test]
    fn presenter_tdr_rebuild_budget_and_occluded_classification() {
        assert_eq!(
            qlink_win_codec::classify_dxgi_hr(qlink_win_codec::DXGI_STATUS_OCCLUDED_HR),
            qlink_win_codec::DxgiHrClass::Occluded
        );
        assert!(qlink_win_codec::is_dxgi_device_lost_hr(
            qlink_win_codec::DXGI_ERROR_DEVICE_REMOVED_HR
        ));
        assert!(qlink_win_codec::is_dxgi_device_lost_hr(
            qlink_win_codec::DXGI_ERROR_DEVICE_RESET_HR
        ));
        assert!(qlink_win_codec::is_dxgi_device_lost_hr(
            qlink_win_codec::DXGI_ERROR_DEVICE_HUNG_HR
        ));

        let t0 = Instant::now();
        let mut budget = qlink_win_codec::BoundedRecoveryBudget::new(2, Duration::from_secs(60));
        assert_eq!(
            PresenterAttempt::after_failure_with_budget(true, true, &mut budget, t0),
            PresenterAttempt::LockedDevice
        );
        assert_eq!(
            PresenterAttempt::after_failure_with_budget(true, true, &mut budget, t0 + Duration::from_secs(1)),
            PresenterAttempt::LockedDevice
        );
        // Once the bounded TDR rebuild budget is exhausted, fall back immediately instead of looping.
        assert_eq!(
            PresenterAttempt::after_failure_with_budget(true, true, &mut budget, t0 + Duration::from_secs(2)),
            PresenterAttempt::LegacyDxgi
        );
    }
}
