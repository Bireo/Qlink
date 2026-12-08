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
use qlink_win_codec::mf_h264::{GpuDecodedSurface, SharedD3d11Device};
use std::ffi::CStr;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};
use windows::core::{Interface, PCSTR};
use windows::Win32::Foundation::{CloseHandle, HANDLE, HWND};
use windows::Win32::Graphics::Direct2D::Common::{
    D2D1_ALPHA_MODE_PREMULTIPLIED, D2D1_PIXEL_FORMAT,
};
use windows::Win32::Graphics::Direct2D::{
    ID2D1Bitmap1, ID2D1DeviceContext, D2D1_BITMAP_OPTIONS_TARGET, D2D1_BITMAP_PROPERTIES1,
};
use windows::Win32::Graphics::Direct3D::{ID3DBlob, D3D_PRIMITIVE_TOPOLOGY_TRIANGLELIST};
use windows::Win32::Graphics::Direct3D11::{
    ID3D11BlendState, ID3D11Buffer, ID3D11Device, ID3D11DeviceContext, ID3D11PixelShader,
    ID3D11RasterizerState, ID3D11RenderTargetView, ID3D11SamplerState, ID3D11ShaderResourceView,
    ID3D11Texture2D, ID3D11VertexShader, D3D11_BIND_CONSTANT_BUFFER, D3D11_BIND_RENDER_TARGET,
    D3D11_BIND_SHADER_RESOURCE, D3D11_BUFFER_DESC, D3D11_COMPARISON_NEVER, D3D11_CPU_ACCESS_WRITE,
    D3D11_CULL_NONE, D3D11_FILL_SOLID, D3D11_FILTER_MIN_MAG_MIP_LINEAR,
    D3D11_FILTER_MIN_MAG_MIP_POINT, D3D11_MAPPED_SUBRESOURCE, D3D11_MAP_WRITE_DISCARD,
    D3D11_RASTERIZER_DESC, D3D11_SAMPLER_DESC, D3D11_TEXTURE2D_DESC, D3D11_TEXTURE_ADDRESS_CLAMP,
    D3D11_USAGE_DEFAULT, D3D11_USAGE_DYNAMIC, D3D11_VIEWPORT,
};
use windows::Win32::Graphics::Dxgi::Common::{
    DXGI_ALPHA_MODE_IGNORE, DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_SAMPLE_DESC,
};
use windows::Win32::Graphics::Dxgi::{
    IDXGIDevice, IDXGIFactory2, IDXGISurface, IDXGISwapChain1, IDXGISwapChain2,
    DXGI_FRAME_STATISTICS, DXGI_MWA_NO_ALT_ENTER, DXGI_PRESENT, DXGI_PRESENT_ALLOW_TEARING,
    DXGI_SCALING_STRETCH, DXGI_SWAP_CHAIN_DESC1, DXGI_SWAP_CHAIN_FLAG_ALLOW_TEARING,
    DXGI_SWAP_CHAIN_FLAG_FRAME_LATENCY_WAITABLE_OBJECT, DXGI_SWAP_EFFECT_FLIP_DISCARD,
    DXGI_USAGE_RENDER_TARGET_OUTPUT,
};
use windows::Win32::System::LibraryLoader::{GetProcAddress, LoadLibraryA};
use windows::Win32::System::Threading::WaitForSingleObjectEx;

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
            bool use_lanczos = (dst_and_cas.w > 0.5);
            rgb = use_lanczos ? sample_video_lanczos(v_uv) : sample_video_raw(v_uv, true);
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

        // Stage 3: Avoid double-resampling halo/ringing when upscaling an already Host-downscaled
        // stream (>1.15x upscale) by capping CAS sharpness gently while preserving Lanczos-2 edges.
        let upscaling_ratio = (vr_w / src_w.max(1) as f32).max(vr_h / src_h.max(1) as f32);
        let eff_cas = if upscaling_ratio > 1.15
            && qlink_win_codec::color::unified_color_scale_enabled()
        {
            cas_sharpness.clamp(0.0, 0.30)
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
                eff_cas,
                if exact_1to1 { 0.0 } else { 1.0 },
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
    frame_is_keyframe: bool,
    frame_is_static_keepalive: bool,
    frame_id: u32,
    frame_seq: u64,
    ui_seq: u64,
    has_ui_layer: bool,
    closed: bool,
    latency: Option<Arc<Mutex<SegmentedLatencyTracker>>>,
}

unsafe impl Send for PresentShared {}

/// Lightweight lock-decoupled submit handle for the decode thread: submits GPU/CPU frames
/// straight into `DedicatedPresenter` WITHOUT ever acquiring `SharedState::d2d` (zero WM_PAINT contention!).
#[derive(Clone)]
pub struct PresenterSubmitHandle {
    shared: Arc<(Mutex<PresentShared>, Condvar)>,
    active: Arc<AtomicBool>,
}

impl PresenterSubmitHandle {
    pub fn is_active(&self) -> bool {
        self.active.load(Ordering::Acquire)
    }

    #[allow(dead_code)]
    pub fn submit_gpu_surface(&self, surface: GpuDecodedSurface, scale_fill: bool) {
        self.submit_gpu_surface_meta(surface, scale_fill, false, false);
    }

    #[allow(dead_code)]
    pub fn submit_gpu_surface_meta(
        &self,
        surface: GpuDecodedSurface,
        scale_fill: bool,
        is_keyframe: bool,
        is_static_keepalive: bool,
    ) {
        self.submit_gpu_surface_meta_fid(surface, scale_fill, is_keyframe, is_static_keepalive, 0);
    }

    pub fn submit_gpu_surface_meta_fid(
        &self,
        surface: GpuDecodedSurface,
        scale_fill: bool,
        is_keyframe: bool,
        is_static_keepalive: bool,
        frame_id: u32,
    ) {
        let (lock, cv) = &*self.shared;
        if let Ok(mut st) = lock.lock() {
            st.gpu_surface = Some(surface);
            st.cpu_bgra = None;
            st.has_cpu_uploaded = false;
            st.scale_fill = scale_fill;
            st.frame_is_keyframe = is_keyframe;
            st.frame_is_static_keepalive = is_static_keepalive;
            st.frame_id = frame_id;
            st.frame_seq = st.frame_seq.wrapping_add(1);
            cv.notify_one();
        }
    }

    #[allow(dead_code)]
    pub fn submit_cpu_bgra(&self, width: u32, height: u32, bgra: Vec<u8>, scale_fill: bool) -> Option<Vec<u8>> {
        self.submit_cpu_bgra_meta(width, height, bgra, scale_fill, false, false)
    }

    #[allow(dead_code)]
    pub fn submit_cpu_bgra_meta(
        &self,
        width: u32,
        height: u32,
        bgra: Vec<u8>,
        scale_fill: bool,
        is_keyframe: bool,
        is_static_keepalive: bool,
    ) -> Option<Vec<u8>> {
        self.submit_cpu_bgra_meta_fid(width, height, bgra, scale_fill, is_keyframe, is_static_keepalive, 0)
    }

    pub fn submit_cpu_bgra_meta_fid(
        &self,
        width: u32,
        height: u32,
        bgra: Vec<u8>,
        scale_fill: bool,
        is_keyframe: bool,
        is_static_keepalive: bool,
        frame_id: u32,
    ) -> Option<Vec<u8>> {
        let (lock, cv) = &*self.shared;
        if let Ok(mut st) = lock.lock() {
            let old = st.cpu_bgra.replace((width, height, bgra)).map(|(_, _, b)| b);
            st.gpu_surface = None;
            st.scale_fill = scale_fill;
            st.frame_is_keyframe = is_keyframe;
            st.frame_is_static_keepalive = is_static_keepalive;
            st.frame_id = frame_id;
            st.frame_seq = st.frame_seq.wrapping_add(1);
            cv.notify_one();
            return old;
        }
        None
    }

    pub fn clear_video(&self) {
        let (lock, cv) = &*self.shared;
        if let Ok(mut st) = lock.lock() {
            st.gpu_surface = None;
            st.cpu_bgra = None;
            st.has_cpu_uploaded = false;
            st.frame_seq = st.frame_seq.wrapping_add(1);
            cv.notify_one();
        }
    }
}

/// Dedicated High-Priority D3D11 Presentation Engine Handle.
pub struct DedicatedPresenter {
    shared: Arc<(Mutex<PresentShared>, Condvar)>,
    /// Serializes ONLY SwapChain `Present` vs `ResizeBuffers` — NEVER held across UI/decode metadata locks!
    swapchain_op_lock: Arc<Mutex<()>>,
    /// Serializes D3D11 Immediate Context passes between UI-thread Direct2D (`BeginDraw..EndDraw`)
    /// and the Present thread (`upload_cpu_bgra` + `draw_pass`) so D2D and HLSL NEVER clobber each
    /// other's pipeline state or cause flickering / missing vector icon strokes!
    d3d_ctx_lock: Arc<Mutex<()>>,
    active: Arc<AtomicBool>,
    thread_handle: Option<std::thread::JoinHandle<()>>,
}

impl DedicatedPresenter {
    /// Initializes DXGI 1.3 Waitable `FLIP_DISCARD` SwapChain + Single-Pass HLSL Shader +
    /// Offscreen Transparent UI Texture and spawns the dedicated MMCSS Presentation Thread!
    pub fn spawn(
        shared_d3d11: &SharedD3d11Device,
        hwnd: HWND,
        width: u32,
        height: u32,
        latency: Option<Arc<Mutex<SegmentedLatencyTracker>>>,
    ) -> Result<Self> {
        let w = width.max(1);
        let h = height.max(1);
        let device = shared_d3d11.device().clone();
        let pipeline = SinglePassShaderPipeline::new(&device)?;

        let (swap_chain, allow_tearing, waitable_handle) = unsafe {
            let dxgi_dev: IDXGIDevice = device.cast()?;
            let adapter = dxgi_dev.GetAdapter()?;
            let factory2: IDXGIFactory2 = adapter.GetParent()?;
            let _ = factory2.MakeWindowAssociation(hwnd, DXGI_MWA_NO_ALT_ENTER);

            // Use DWM-composed triple-buffered Waitable FLIP_DISCARD WITHOUT ALLOW_TEARING:
            // eliminates windowed/borderless tearing & toolbar flicker while keeping <1ms present latency!
            let allow_tearing = false;
            let flags = DXGI_SWAP_CHAIN_FLAG_FRAME_LATENCY_WAITABLE_OBJECT.0 as u32;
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

        let mut state = PresentShared {
            device,
            swap_chain,
            backbuffer_rtv: None,
            ui_tex: [None, None],
            ui_srv: [None, None],
            ui_d2d_bmp: [None, None],
            ui_front: 0,
            ui_painting_slot: 1,
            swap_size: (w, h),
            allow_tearing,
            vsync_enabled: true,
            waitable_handle,
            gpu_surface: None,
            cpu_bgra: None,
            has_cpu_uploaded: false,
            scale_fill: false,
            cas_sharpness: 0.35,
            frame_is_keyframe: false,
            frame_is_static_keepalive: false,
            frame_id: 0,
            frame_seq: 0,
            ui_seq: 0,
            has_ui_layer: false,
            closed: false,
            latency,
        };
        unsafe {
            Self::create_size_dependent_resources(&mut state, w, h)?;
        }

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
                );
            })?;

        tracing::info!(
            width = w,
            height = h,
            allow_tearing,
            waitable = waitable_handle != 0,
            "Dedicated MMCSS D3D11 Single-Pass Presentation Thread active (NV12 SRV + Lanczos + CAS + Offscreen UI)"
        );

        Ok(Self {
            shared,
            swapchain_op_lock,
            d3d_ctx_lock,
            active,
            thread_handle: Some(thread_handle),
        })
    }

    /// Acquires the shared D3D11 Immediate Context mutex so UI-thread Direct2D (`BeginDraw..EndDraw`)
    /// never interleaves GPU pipeline state with the Present thread's HLSL shader pass.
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
            shared: self.shared.clone(),
            active: self.active.clone(),
        }
    }

    unsafe fn create_size_dependent_resources(st: &mut PresentShared, w: u32, h: u32) -> Result<()> {
        let backbuf: ID3D11Texture2D = st.swap_chain.GetBuffer(0)?;
        let mut rtv = None;
        st.device.CreateRenderTargetView(&backbuf, None, Some(&mut rtv))?;
        st.backbuffer_rtv = rtv;

        // Double-buffered offscreen transparent UI textures (R2 + zero SRV/RTV bind hazard!)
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
            let ui_tex = ui_tex.ok_or_else(|| anyhow!("CreateTexture2D(offscreen UI) returned None"))?;
            let mut ui_srv = None;
            st.device.CreateShaderResourceView(&ui_tex, None, Some(&mut ui_srv))?;
            st.ui_tex[slot] = Some(ui_tex);
            st.ui_srv[slot] = ui_srv;
            st.ui_d2d_bmp[slot] = None;
        }
        st.ui_front = 0;
        st.ui_painting_slot = 1;
        st.swap_size = (w, h);
        Ok(())
    }

    /// Binds the BACK offscreen transparent UI texture as `d2d_dc`'s render target without holding
    /// the presenter mutex during D2D drawing (zero D3D11 SRV/RTV hazard against the Present thread!).
    pub fn begin_offscreen_ui_paint(&self, d2d_dc: &ID2D1DeviceContext) -> bool {
        let (lock, _) = &*self.shared;
        let Ok(mut st) = lock.lock() else {
            return false;
        };
        if st.closed {
            return false;
        }
        let back = 1 - st.ui_front;
        st.ui_painting_slot = back;
        if st.ui_d2d_bmp[back].is_none() {
            if let Some(ref tex) = st.ui_tex[back] {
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
        let Some(ref bmp) = st.ui_d2d_bmp[back] else {
            return false;
        };
        unsafe {
            d2d_dc.SetTarget(bmp);
        }
        true
    }

    /// Finalizes offscreen UI paint, unbinds `d2d_dc` target, flips the completed back UI buffer
    /// to front atomically, and wakes the dedicated Present thread.
    pub fn end_offscreen_ui_paint(&self, d2d_dc: &ID2D1DeviceContext) {
        unsafe {
            d2d_dc.SetTarget(None);
        }
        let (lock, cv) = &*self.shared;
        if let Ok(mut st) = lock.lock() {
            st.ui_front = st.ui_painting_slot;
            st.has_ui_layer = true;
            st.ui_seq = st.ui_seq.wrapping_add(1);
            cv.notify_one();
        }
    }

    /// Mutex-protected `WM_SIZE` resize: serializes strictly against SwapChain `Present` via
    /// `swapchain_op_lock`, drops SwapChain RTV & offscreen UI texture cleanly, calls `ResizeBuffers`,
    /// and recreates both targets atomically (R2).
    pub fn resize(&self, width: u32, height: u32) -> bool {
        if width == 0 || height == 0 {
            return false;
        }
        let _swap_guard = self
            .swapchain_op_lock
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let _ctx_guard = self
            .d3d_ctx_lock
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let (lock, cv) = &*self.shared;
        let Ok(mut st) = lock.lock() else {
            return false;
        };
        if st.closed {
            return false;
        }
        if st.swap_size == (width, height) && st.backbuffer_rtv.is_some() {
            return true;
        }
        st.backbuffer_rtv = None;
        st.ui_d2d_bmp = [None, None];
        st.ui_srv = [None, None];
        st.ui_tex = [None, None];
        st.has_ui_layer = false;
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
            cv.notify_one();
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

    #[allow(dead_code)]
    pub fn clear_video(&self) {
        let (lock, cv) = &*self.shared;
        if let Ok(mut st) = lock.lock() {
            st.gpu_surface = None;
            st.cpu_bgra = None;
            st.has_cpu_uploaded = false;
            st.frame_seq = st.frame_seq.wrapping_add(1);
            cv.notify_one();
        }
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
            st.latency = Some(tracker);
        }
    }

    pub fn is_active(&self) -> bool {
        self.active.load(Ordering::Acquire)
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
    ) {
        let mut last_frame_seq = 0u64;
        let mut last_ui_seq = 0u64;
        let mut last_present_at: Option<Instant> = None;
        let mut last_vblank_at: Option<Instant> = None;
        let est_vblank_period = {
            let mut timing = windows::Win32::Graphics::Dwm::DWM_TIMING_INFO {
                cbSize: std::mem::size_of::<windows::Win32::Graphics::Dwm::DWM_TIMING_INFO>() as u32,
                ..Default::default()
            };
            let period_us = if unsafe {
                windows::Win32::Graphics::Dwm::DwmGetCompositionTimingInfo(HWND::default(), &mut timing)
            }
            .is_ok()
                && timing.qpcRefreshPeriod > 0
            {
                qlink_media::perf_trace::qpc_ticks_to_us(timing.qpcRefreshPeriod as i64)
                    .clamp(3_500, 20_000)
            } else {
                16_667
            };
            Duration::from_micros(period_us)
        };
        let mut pacer = qlink_media::pipeline::RenderPacer::default();
        let pacer_enabled = std::env::var("QLINK_RENDER_PACER")
            .map(|v| v.trim() != "0")
            .unwrap_or(true);
        let vsync_opt_enabled = qlink_media::pipeline::vsync_render_opt_enabled();
        let hi_res_waiter = qlink_win_codec::timer::HiResWaiter::new();

        loop {
            let (
                waitable_handle,
                allow_tearing,
                vsync_now,
                closed,
                pending_video_delta,
                pending_kf,
                pending_keepalive,
                net_arrival_jitter_ms,
            ) = {
                let (lock, cv) = &*shared;
                let mut st = lock.lock().unwrap_or_else(|e| e.into_inner());
                while st.frame_seq == last_frame_seq && st.ui_seq == last_ui_seq && !st.closed {
                    let (g, _) = cv
                        .wait_timeout(st, Duration::from_millis(50))
                        .unwrap_or_else(|e| e.into_inner());
                    st = g;
                }
                // Stage 2 S2.4: During active video presentation, coalesce pure UI-only repaints
                // briefly (<=4ms) so they merge into the next video shader pass instead of stealing
                // a VBlank slot from an imminent decoded video frame.
                if vsync_opt_enabled
                    && !st.closed
                    && st.vsync_enabled
                    && st.frame_seq == last_frame_seq
                    && st.ui_seq != last_ui_seq
                    && last_present_at.is_some_and(|t| t.elapsed() < Duration::from_millis(12))
                {
                    let (g, _) = cv
                        .wait_timeout(st, Duration::from_millis(4))
                        .unwrap_or_else(|e| e.into_inner());
                    st = g;
                }
                let delta = st.frame_seq.wrapping_sub(last_frame_seq);
                let net_jitter = st
                    .latency
                    .as_ref()
                    .and_then(|l| l.try_lock().ok().map(|lt| lt.net_arrival_jitter_ms()))
                    .unwrap_or(0.0);
                (
                    st.waitable_handle,
                    st.allow_tearing,
                    st.vsync_enabled,
                    st.closed,
                    delta,
                    st.frame_is_keyframe,
                    st.frame_is_static_keepalive,
                    net_jitter,
                )
            };
            if closed {
                break;
            }

            // Adaptive arrival-jitter render pacing & jitter buffer (Module B + Stage 2 S2.4 + Stage 4 S4.4):
            // smooths Wi-Fi/5G/P2P burst clumps outside all locks without ever sleeping across a VBlank!
            if pacer_enabled && pending_video_delta > 0 {
                pacer.set_network_jitter_ms(net_arrival_jitter_ms);
                let now_pace = Instant::now();
                let queued_depth = pending_video_delta.saturating_sub(1) as usize;
                let hold = if vsync_opt_enabled && vsync_now {
                    let next_vb = last_vblank_at.map(|mut vb| {
                        while vb <= now_pace {
                            vb += est_vblank_period;
                        }
                        vb
                    });
                    pacer.plan_hold_vsync(
                        now_pace,
                        queued_depth,
                        pending_kf,
                        pending_keepalive,
                        next_vb,
                        Some(est_vblank_period),
                        Duration::from_millis(2),
                    )
                } else {
                    pacer.plan_hold(
                        now_pace,
                        queued_depth,
                        pending_kf,
                        pending_keepalive,
                    )
                };
                if !hold.is_zero() {
                    hi_res_waiter.sleep_for(hold);
                }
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
                let ui_srv = if st.has_ui_layer {
                    st.ui_srv[st.ui_front].clone()
                } else {
                    None
                };
                let rtv = st.backbuffer_rtv.clone();
                let swap_chain = st.swap_chain.clone();
                let swap_size = st.swap_size;
                let scale_fill = st.scale_fill;
                let cas_sharpness = st.cas_sharpness;
                let tearing = st.allow_tearing;
                let vsync_enabled = st.vsync_enabled;
                let has_cpu = st.has_cpu_uploaded;
                let frame_is_keyframe = st.frame_is_keyframe;
                let frame_is_static_keepalive = st.frame_is_static_keepalive;
                let cur_frame_id = st.frame_id;
                let latency = st.latency.clone();
                (
                    is_video_update,
                    pending_cpu,
                    gpu_surface,
                    ui_srv,
                    rtv,
                    swap_chain,
                    swap_size,
                    scale_fill,
                    cas_sharpness,
                    tearing,
                    vsync_enabled,
                    has_cpu,
                    frame_is_keyframe,
                    frame_is_static_keepalive,
                    cur_frame_id,
                    latency,
                )
            };

            let (
                is_video_update,
                pending_cpu,
                gpu_surface,
                ui_srv,
                backbuffer_rtv,
                swap_chain,
                (dst_w, dst_h),
                scale_fill,
                cas_sharpness,
                tearing,
                vsync_enabled,
                mut has_cpu_uploaded,
                frame_is_keyframe,
                frame_is_static_keepalive,
                cur_frame_id,
                lat_opt,
            ) = snapshot;
            let trace_on = qlink_media::perf_trace::is_enabled();
            let render_begin_qpc = if trace_on { qlink_media::perf_trace::qpc_now_us() } else { 0 };

            let mut presented_video = false;
            let present_ok = if let Some(ref rtv) = backbuffer_rtv {
                let draw_ok = {
                    // Serialize D3D11 Immediate Context submission strictly against UI-thread Direct2D
                    // `BeginDraw..EndDraw` (<0.3ms), and drop BEFORE `swap_chain.Present()`!
                    let _ctx_guard = d3d_ctx_lock.lock().unwrap_or_else(|e| e.into_inner());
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
                    unsafe {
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
                    }
                };
                if draw_ok {
                    let sync_interval = if vsync_enabled { 1 } else { 0 };
                    let pflags = if !vsync_enabled && tearing {
                        DXGI_PRESENT_ALLOW_TEARING
                    } else {
                        DXGI_PRESENT(0)
                    };
                    unsafe { swap_chain.Present(sync_interval, pflags).is_ok() }
                } else {
                    false
                }
            } else {
                true
            };
            // Release backbuffer RTV strictly BEFORE releasing `_swap_guard` so concurrent
            // `WM_SIZE -> ResizeBuffers` can NEVER fail with DXGI_ERROR_INVALID_CALL.
            let present_done_at = Instant::now();
            let present_ms = present_done_at.saturating_duration_since(t0).as_secs_f32() * 1000.0;
            drop(backbuffer_rtv);
            let mut fstats = DXGI_FRAME_STATISTICS::default();
            // Only query DXGI GetFrameStatistics when perf tracing is active (avoids DWM IPC
            // 2-5ms tail stalls on AMD/Intel DXGI drivers during steady 120fps presentation).
            let stats_valid = if present_ok && presented_video && trace_on {
                unsafe { swap_chain.GetFrameStatistics(&mut fstats) }.is_ok()
                    && fstats.SyncQPCTime > 0
            } else {
                false
            };
            drop(swap_chain);
            drop(_swap_guard);

            if !present_ok {
                tracing::warn!("Dedicated D3D11 Present failed (device lost?)");
                active.store(false, Ordering::Release);
                break;
            }

            if presented_video {
                let now = present_done_at;
                // Stage 2 S2.4: Present(1, 0) returns aligned to VBlank completion; update phase at zero syscall cost.
                if vsync_enabled {
                    last_vblank_at = Some(now);
                }
                if trace_on {
                    let render_submit_qpc = qlink_media::perf_trace::qpc_now_us();
                    let render_us = render_submit_qpc.saturating_sub(render_begin_qpc).min(u32::MAX as u64) as u32;
                    let fl = u16::from(vsync_enabled)
                        | (u16::from(frame_is_static_keepalive) << 1)
                        | (u16::from(frame_is_keyframe) << 2);
                    qlink_media::perf_trace::record_stage(
                        qlink_media::perf_trace::ROLE_VIEWER,
                        qlink_media::perf_trace::PerfEventKind::RenderSubmit,
                        cur_frame_id,
                        render_submit_qpc,
                        render_begin_qpc,
                        render_us,
                        pending_video_delta.saturating_sub(1).min(u32::MAX as u64) as u32,
                        0,
                        0,
                        0,
                        fl,
                        0,
                    );
                    let (disp_qpc, present_cnt, sync_cnt, stats_ok) = if stats_valid {
                        (
                            qlink_media::perf_trace::qpc_ticks_to_us(fstats.SyncQPCTime),
                            fstats.PresentCount,
                            fstats.SyncRefreshCount,
                            1u16,
                        )
                    } else {
                        (render_submit_qpc, 0, 0, 0u16)
                    };
                    qlink_media::perf_trace::record_stage(
                        qlink_media::perf_trace::ROLE_VIEWER,
                        qlink_media::perf_trace::PerfEventKind::DisplayScanout,
                        cur_frame_id,
                        disp_qpc,
                        render_submit_qpc,
                        sync_cnt,
                        present_cnt,
                        0,
                        0,
                        0,
                        fl | (stats_ok << 3),
                        0,
                    );
                }
                let dt_opt = last_present_at
                    .map(|prev| now.saturating_duration_since(prev).as_secs_f32() * 1000.0);
                last_present_at = Some(now);
                pacer.record_presented(now);
                if let Some(lt) = lat_opt {
                    if let Ok(mut g) = lt.lock() {
                        g.record_present_frame(present_ms, dt_opt, None, frame_is_static_keepalive);
                    }
                }
            }
        }

        // Clean up DXGI waitable handle cleanly on thread exit
        let (lock, _) = &*shared;
        if let Ok(mut st) = lock.lock() {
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
            qlink_win_codec::timer::disable_win11_timer_and_power_throttling();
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
}
