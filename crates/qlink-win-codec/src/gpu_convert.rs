//! D3D11 video-processor scaling and BT.601 limited-range BGRA -> NV12.
//!
//! Supports two paths:
//! 1. **Zero-copy GPU pipeline** (`upload_desktop_texture` -> `render_desktop_to_nv12_surface`):
//!    keeps desktop capture, 4KB cursor patch compositing, scaling, and BGRA->NV12 conversion
//!    100% inside VRAM, returning an `ID3D11Texture2D` (NV12) from a 3-slot ring buffer that
//!    feeds directly into hardware Media Foundation H.264 MFTs via `MFCreateDXGISurfaceBuffer`.
//! 2. **Fast NV12 readback fallback** (`readback_nv12_surface` / `convert`):
//!    used on cross-adapter hybrid GPUs (e.g. AMD iGPU display + NVIDIA NVENC), GDI fallback,
//!    or software H.264 MFTs — still converts & downscales on GPU before reading back compact NV12.

use anyhow::{anyhow, ensure, Result};
use std::cell::{Cell, RefCell};
use windows::core::Interface;
use windows::Win32::Graphics::Direct3D::*;
use windows::Win32::Graphics::Direct3D11::*;
use windows::Win32::Graphics::Dxgi::Common::*;

const NV12_RING_SLOTS: usize = 4;

pub struct GpuConverter {
    device: ID3D11Device,
    context: ID3D11DeviceContext,
    video: ID3D11VideoContext,
    processor: ID3D11VideoProcessor,
    /// Clean desktop BGRA frame in VRAM without cursor overlaid (prevents cursor trails).
    clean_desktop: ID3D11Texture2D,
    clean_desktop_view: ID3D11VideoProcessorInputView,
    has_clean_desktop: Cell<bool>,
    /// Working BGRA input texture fed to `VideoProcessorBlt` when compositing a native cursor or CPU BGRA.
    input: ID3D11Texture2D,
    input_view: ID3D11VideoProcessorInputView,
    /// Ring buffer of NV12 textures so async hardware encoders can read slot N while
    /// `VideoProcessorBlt` writes slot N+1 without GPU texture hazards.
    outputs: Vec<ID3D11Texture2D>,
    output_views: Vec<ID3D11VideoProcessorOutputView>,
    slot: Cell<usize>,
    /// Lazily allocated NV12 staging texture (only created if CPU readback is requested).
    staging: RefCell<Option<ID3D11Texture2D>>,
    /// Tiny reusable BGRA staging texture (usually 64x64 = 16KB) for pixel-exact 4KB cursor alpha blending.
    cursor_staging: RefCell<Option<(u32, u32, ID3D11Texture2D)>>,
    cursor_scratch: RefCell<Vec<u8>>,
    pub dimensions: (u32, u32, u32, u32),
}

impl GpuConverter {
    pub fn new(sw: u32, sh: u32, dw: u32, dh: u32, device: Option<&ID3D11Device>) -> Result<Self> {
        ensure!(
            sw > 0 && sh > 0 && dw > 0 && dh > 0 && dw % 2 == 0 && dh % 2 == 0,
            "invalid conversion dimensions"
        );
        unsafe {
            let device = match device {
                Some(d) => d.clone(),
                None => {
                    let mut d = None;
                    D3D11CreateDevice(
                        None,
                        D3D_DRIVER_TYPE_HARDWARE,
                        None,
                        D3D11_CREATE_DEVICE_BGRA_SUPPORT | D3D11_CREATE_DEVICE_VIDEO_SUPPORT,
                        Some(&[D3D_FEATURE_LEVEL_11_1, D3D_FEATURE_LEVEL_11_0]),
                        D3D11_SDK_VERSION,
                        Some(&mut d),
                        None,
                        None,
                    )?;
                    d.ok_or_else(|| anyhow!("missing D3D11 device"))?
                }
            };
            if let Ok(mt) = device.cast::<ID3D11Multithread>() {
                let _ = mt.SetMultithreadProtected(true);
            }
            let context = device.GetImmediateContext()?;
            let vd: ID3D11VideoDevice = device.cast()?;
            let video: ID3D11VideoContext = context.cast()?;
            let desc = D3D11_VIDEO_PROCESSOR_CONTENT_DESC {
                InputFrameFormat: D3D11_VIDEO_FRAME_FORMAT_PROGRESSIVE,
                InputFrameRate: DXGI_RATIONAL {
                    Numerator: 60,
                    Denominator: 1,
                },
                InputWidth: sw,
                InputHeight: sh,
                OutputFrameRate: DXGI_RATIONAL {
                    Numerator: 60,
                    Denominator: 1,
                },
                OutputWidth: dw,
                OutputHeight: dh,
                Usage: D3D11_VIDEO_USAGE_OPTIMAL_SPEED,
            };
            let enumerator = vd.CreateVideoProcessorEnumerator(&desc)?;
            ensure!(
                enumerator.CheckVideoProcessorFormat(DXGI_FORMAT_B8G8R8A8_UNORM)? & 1 != 0,
                "BGRA video input unsupported"
            );
            ensure!(
                enumerator.CheckVideoProcessorFormat(DXGI_FORMAT_NV12)? & 2 != 0,
                "NV12 video output unsupported"
            );
            let processor = vd.CreateVideoProcessor(&enumerator, 0)?;

            let make_bgra_default = |w, h| -> Result<ID3D11Texture2D> {
                let td = D3D11_TEXTURE2D_DESC {
                    Width: w,
                    Height: h,
                    MipLevels: 1,
                    ArraySize: 1,
                    Format: DXGI_FORMAT_B8G8R8A8_UNORM,
                    SampleDesc: DXGI_SAMPLE_DESC {
                        Count: 1,
                        Quality: 0,
                    },
                    Usage: D3D11_USAGE_DEFAULT,
                    BindFlags: D3D11_BIND_RENDER_TARGET.0 as u32,
                    CPUAccessFlags: 0,
                    MiscFlags: 0,
                };
                let mut texture = None;
                device.CreateTexture2D(&td, None, Some(&mut texture))?;
                texture.ok_or_else(|| anyhow!("missing BGRA texture"))
            };

            let make_nv12_output = |w, h| -> Result<ID3D11Texture2D> {
                let try_flags = [
                    (D3D11_BIND_RENDER_TARGET.0 | D3D11_BIND_SHADER_RESOURCE.0) as u32,
                    D3D11_BIND_RENDER_TARGET.0 as u32,
                ];
                let mut last_err = None;
                for bind_flags in try_flags {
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
                        BindFlags: bind_flags,
                        CPUAccessFlags: 0,
                        MiscFlags: 0,
                    };
                    let mut texture = None;
                    match device.CreateTexture2D(&td, None, Some(&mut texture)) {
                        Ok(()) => {
                            if let Some(t) = texture {
                                return Ok(t);
                            }
                        }
                        Err(e) => last_err = Some(e),
                    }
                }
                Err(anyhow!(
                    "failed to create NV12 output texture: {:?}",
                    last_err
                ))
            };

            let clean_desktop = make_bgra_default(sw, sh)?;
            let mut clean_desktop_view = None;
            vd.CreateVideoProcessorInputView(
                &clean_desktop,
                &enumerator,
                &D3D11_VIDEO_PROCESSOR_INPUT_VIEW_DESC {
                    ViewDimension: D3D11_VPIV_DIMENSION_TEXTURE2D,
                    ..Default::default()
                },
                Some(&mut clean_desktop_view),
            )?;
            let input = make_bgra_default(sw, sh)?;
            let mut input_view = None;
            vd.CreateVideoProcessorInputView(
                &input,
                &enumerator,
                &D3D11_VIDEO_PROCESSOR_INPUT_VIEW_DESC {
                    ViewDimension: D3D11_VPIV_DIMENSION_TEXTURE2D,
                    ..Default::default()
                },
                Some(&mut input_view),
            )?;

            let mut outputs = Vec::with_capacity(NV12_RING_SLOTS);
            let mut output_views = Vec::with_capacity(NV12_RING_SLOTS);
            for _ in 0..NV12_RING_SLOTS {
                let tex = make_nv12_output(dw, dh)?;
                let mut ov = None;
                vd.CreateVideoProcessorOutputView(
                    &tex,
                    &enumerator,
                    &D3D11_VIDEO_PROCESSOR_OUTPUT_VIEW_DESC {
                        ViewDimension: D3D11_VPOV_DIMENSION_TEXTURE2D,
                        ..Default::default()
                    },
                    Some(&mut ov),
                )?;
                outputs.push(tex);
                output_views.push(ov.ok_or_else(|| anyhow!("missing output view"))?);
            }

            video.VideoProcessorSetStreamFrameFormat(
                &processor,
                0,
                D3D11_VIDEO_FRAME_FORMAT_PROGRESSIVE,
            );
            video.VideoProcessorSetStreamAutoProcessingMode(&processor, 0, false);
            // RGB full range (0..255) -> YCbCr BT.601 studio range (16..235), matching color.rs.
            if let Ok(v1) = video.cast::<ID3D11VideoContext1>() {
                v1.VideoProcessorSetStreamColorSpace1(
                    &processor,
                    0,
                    DXGI_COLOR_SPACE_RGB_FULL_G22_NONE_P709,
                );
                v1.VideoProcessorSetOutputColorSpace1(
                    &processor,
                    DXGI_COLOR_SPACE_YCBCR_STUDIO_G22_LEFT_P601,
                );
                // Driver-quirk self-calibration: several AMD Radeon Adrenalin drivers invert
                // FULL vs STUDIO on YCBCR_P601 output, outputting Y=255 for pure white instead
                // of studio white Y=235 (clipping highlights & oversaturating chroma). Probe a
                // 32x32 white patch once at init (<0.2ms, immune to 8x downscale filter bleed)
                // and flip to FULL_P601 only if STUDIO actually clipped white >= 248.
                let pw = sw.min(32);
                let ph = sh.min(32);
                let probe_box = D3D11_BOX {
                    left: 0,
                    top: 0,
                    front: 0,
                    right: pw,
                    bottom: ph,
                    back: 1,
                };
                let white_px = vec![255u8; (pw * ph * 4) as usize];
                context.UpdateSubresource(
                    &input,
                    0,
                    Some(&probe_box),
                    white_px.as_ptr().cast(),
                    pw * 4,
                    0,
                );
                let mut stream = D3D11_VIDEO_PROCESSOR_STREAM {
                    Enable: true.into(),
                    pInputSurface: std::mem::ManuallyDrop::new(input_view.clone()),
                    ..Default::default()
                };
                let blt_ok = video
                    .VideoProcessorBlt(
                        &processor,
                        &output_views[0],
                        0,
                        std::slice::from_ref(&stream),
                    )
                    .is_ok();
                std::mem::ManuallyDrop::drop(&mut stream.pInputSurface);
                if blt_ok {
                    let probe_td = D3D11_TEXTURE2D_DESC {
                        Width: 4,
                        Height: 4,
                        MipLevels: 1,
                        ArraySize: 1,
                        Format: DXGI_FORMAT_NV12,
                        SampleDesc: DXGI_SAMPLE_DESC {
                            Count: 1,
                            Quality: 0,
                        },
                        Usage: D3D11_USAGE_STAGING,
                        BindFlags: 0,
                        CPUAccessFlags: D3D11_CPU_ACCESS_READ.0 as u32,
                        MiscFlags: 0,
                    };
                    let mut probe_st = None;
                    if device
                        .CreateTexture2D(&probe_td, None, Some(&mut probe_st))
                        .is_ok()
                    {
                        if let Some(pst) = probe_st {
                            let y_box = D3D11_BOX {
                                left: 0,
                                top: 0,
                                front: 0,
                                right: dw.min(4),
                                bottom: dh.min(4),
                                back: 1,
                            };
                            context.CopySubresourceRegion(
                                &pst,
                                0,
                                0,
                                0,
                                0,
                                &outputs[0],
                                0,
                                Some(&y_box),
                            );
                            let mut mapped = D3D11_MAPPED_SUBRESOURCE::default();
                            if context
                                .Map(&pst, 0, D3D11_MAP_READ, 0, Some(&mut mapped))
                                .is_ok()
                            {
                                let y0 = *(mapped.pData as *const u8);
                                context.Unmap(&pst, 0);
                                if y0 >= 248 {
                                    tracing::debug!(
                                        probe_white_y = y0,
                                        "Driver inverted YCBCR studio/full output; calibrating to YCBCR_FULL_G22_LEFT_P601"
                                    );
                                    v1.VideoProcessorSetOutputColorSpace1(
                                        &processor,
                                        DXGI_COLOR_SPACE_YCBCR_FULL_G22_LEFT_P601,
                                    );
                                }
                            }
                        }
                    }
                }
            } else {
                video.VideoProcessorSetStreamColorSpace(
                    &processor,
                    0,
                    &D3D11_VIDEO_PROCESSOR_COLOR_SPACE { _bitfield: 2 << 4 },
                );
                video.VideoProcessorSetOutputColorSpace(
                    &processor,
                    &D3D11_VIDEO_PROCESSOR_COLOR_SPACE { _bitfield: 1 << 4 },
                );
            }

            Ok(Self {
                device,
                context,
                video,
                processor,
                clean_desktop,
                clean_desktop_view: clean_desktop_view
                    .ok_or_else(|| anyhow!("missing clean desktop view"))?,
                has_clean_desktop: Cell::new(false),
                input,
                input_view: input_view.ok_or_else(|| anyhow!("missing input view"))?,
                outputs,
                output_views,
                slot: Cell::new(0),
                staging: RefCell::new(None),
                cursor_staging: RefCell::new(None),
                cursor_scratch: RefCell::new(Vec::new()),
                dimensions: (sw, sh, dw, dh),
            })
        }
    }

    pub fn device(&self) -> &ID3D11Device {
        &self.device
    }

    pub fn context(&self) -> &ID3D11DeviceContext {
        &self.context
    }

    pub fn has_desktop_frame(&self) -> bool {
        self.has_clean_desktop.get()
    }

    /// Zero-copy VRAM-to-VRAM copy of a freshly acquired DXGI desktop texture into `clean_desktop`.
    /// Must be on the same `ID3D11Device`, match `(sw, sh)`, and use an 8-bit BGRA-compatible format
    /// (prevents silent `CopyResource` no-ops on HDR/10-bit surfaces).
    pub fn upload_desktop_texture(&self, src_tex: &ID3D11Texture2D) -> Result<()> {
        let (sw, sh, _, _) = self.dimensions;
        unsafe {
            let mut desc = D3D11_TEXTURE2D_DESC::default();
            src_tex.GetDesc(&mut desc);
            ensure!(
                desc.Width == sw && desc.Height == sh,
                "DXGI texture {}x{} does not match converter source {}x{}",
                desc.Width,
                desc.Height,
                sw,
                sh
            );
            ensure!(
                matches!(
                    desc.Format,
                    DXGI_FORMAT_B8G8R8A8_UNORM
                        | DXGI_FORMAT_B8G8R8A8_UNORM_SRGB
                        | DXGI_FORMAT_B8G8R8X8_UNORM
                ),
                "DXGI texture format {:?} is not BGRA8-compatible for CopyResource",
                desc.Format
            );
            self.context.CopyResource(&self.clean_desktop, src_tex);
        }
        self.has_clean_desktop.set(true);
        Ok(())
    }

    /// Seeds `clean_desktop` from a CPU BGRA buffer (used for static-desktop initial GDI seed
    /// snapshot or GDI fallback).
    pub fn upload_desktop_bgra(&self, bgra: &[u8], stride: usize) -> Result<()> {
        let (sw, sh, _, _) = self.dimensions;
        ensure!(
            stride >= sw as usize * 4 && stride <= u32::MAX as usize,
            "invalid BGRA stride"
        );
        ensure!(
            bgra.len() >= (sh as usize - 1) * stride + sw as usize * 4,
            "short BGRA frame"
        );
        unsafe {
            self.context.UpdateSubresource(
                &self.clean_desktop,
                0,
                None,
                bgra.as_ptr().cast(),
                stride as u32,
                0,
            );
        }
        self.has_clean_desktop.set(true);
        Ok(())
    }

    /// Renders `clean_desktop` (+ optional pixel-exact 4KB cursor alpha blend) directly into the
    /// next NV12 ring texture in VRAM with ZERO full-frame CPU readback!
    ///
    /// When `cursor` is `None` (e.g. mobile virtual mouse mode), renders directly from
    /// `clean_desktop_view` with zero extra `CopyResource` and zero staging sync.
    pub fn render_desktop_to_nv12_surface(
        &self,
        cursor: Option<(i32, i32, u32, u32, &[u8])>,
    ) -> Result<ID3D11Texture2D> {
        ensure!(
            self.has_clean_desktop.get(),
            "no desktop frame uploaded yet"
        );
        unsafe {
            let out_tex = match cursor {
                None => self.blt_view_to_next_nv12(&self.clean_desktop_view)?,
                Some((draw_x, draw_y, cw, ch, cbgra)) => {
                    self.context.CopyResource(&self.input, &self.clean_desktop);
                    self.composite_cursor_vram(draw_x, draw_y, cw, ch, cbgra);
                    self.blt_view_to_next_nv12(&self.input_view)?
                }
            };
            self.context.Flush();
            Ok(out_tex)
        }
    }

    /// Reads back an NV12 GPU texture (returned by `render_desktop_to_nv12_surface`) into tightly-packed
    /// CPU NV12 bytes. Used only when the encoder cannot consume a D3D11 surface directly
    /// (software MFT or cross-adapter hybrid GPU).
    pub fn readback_nv12_surface(
        &self,
        nv12_tex: &ID3D11Texture2D,
        nv12_out: &mut Vec<u8>,
    ) -> Result<()> {
        let (_, _, dw, dh) = self.dimensions;
        unsafe {
            let mut staging_slot = self.staging.borrow_mut();
            if staging_slot.is_none() {
                let td = D3D11_TEXTURE2D_DESC {
                    Width: dw,
                    Height: dh,
                    MipLevels: 1,
                    ArraySize: 1,
                    Format: DXGI_FORMAT_NV12,
                    SampleDesc: DXGI_SAMPLE_DESC {
                        Count: 1,
                        Quality: 0,
                    },
                    Usage: D3D11_USAGE_STAGING,
                    BindFlags: 0,
                    CPUAccessFlags: D3D11_CPU_ACCESS_READ.0 as u32,
                    MiscFlags: 0,
                };
                let mut st = None;
                self.device.CreateTexture2D(&td, None, Some(&mut st))?;
                *staging_slot = st;
            }
            let staging = staging_slot
                .as_ref()
                .ok_or_else(|| anyhow!("missing NV12 staging texture"))?;
            self.context.CopyResource(staging, nv12_tex);
            let mut mapped = D3D11_MAPPED_SUBRESOURCE::default();
            self.context
                .Map(staging, 0, D3D11_MAP_READ, 0, Some(&mut mapped))?;
            let pitch = mapped.RowPitch as usize;
            let rows = (dh + dh / 2) as usize;
            let dw_u = dw as usize;
            let total = dw_u * rows;
            nv12_out.clear();
            nv12_out.reserve(total);
            let dst_base = nv12_out.as_mut_ptr();
            let src_base = mapped.pData as *const u8;
            if pitch == dw_u {
                std::ptr::copy_nonoverlapping(src_base, dst_base, total);
            } else {
                for row in 0..rows {
                    std::ptr::copy_nonoverlapping(
                        src_base.add(row * pitch),
                        dst_base.add(row * dw_u),
                        dw_u,
                    );
                }
            }
            nv12_out.set_len(total);
            self.context.Unmap(staging, 0);
        }
        Ok(())
    }

    /// Backwards-compatible CPU BGRA -> GPU VideoProcessor -> CPU NV12 conversion path.
    pub fn convert(&self, bgra: &[u8], stride: usize, nv12: &mut Vec<u8>) -> Result<()> {
        let (sw, sh, _, _) = self.dimensions;
        ensure!(
            stride >= sw as usize * 4 && stride <= u32::MAX as usize,
            "invalid BGRA stride"
        );
        ensure!(
            bgra.len() >= (sh as usize - 1) * stride + sw as usize * 4,
            "short BGRA frame"
        );
        unsafe {
            self.context.UpdateSubresource(
                &self.input,
                0,
                None,
                bgra.as_ptr().cast(),
                stride as u32,
                0,
            );
            let out_tex = self.blt_input_to_next_nv12()?;
            self.readback_nv12_surface(&out_tex, nv12)?;
        }
        Ok(())
    }

    unsafe fn blt_input_to_next_nv12(&self) -> Result<ID3D11Texture2D> {
        self.blt_view_to_next_nv12(&self.input_view)
    }

    unsafe fn blt_view_to_next_nv12(
        &self,
        base_view: &ID3D11VideoProcessorInputView,
    ) -> Result<ID3D11Texture2D> {
        let idx = self.slot.get();
        self.slot.set((idx + 1) % self.outputs.len());
        let mut s0 = D3D11_VIDEO_PROCESSOR_STREAM {
            Enable: true.into(),
            pInputSurface: std::mem::ManuallyDrop::new(Some(base_view.clone())),
            ..Default::default()
        };
        let result = self.video.VideoProcessorBlt(
            &self.processor,
            &self.output_views[idx],
            0,
            std::slice::from_ref(&s0),
        );
        std::mem::ManuallyDrop::drop(&mut s0.pInputSurface);
        result?;
        Ok(self.outputs[idx].clone())
    }

    /// Blends a cursor BGRA bitmap onto `self.input` by copying only the tiny clipped cursor box
    /// (typically 32x32 = 4 KB) to/from a cached staging texture.
    unsafe fn composite_cursor_vram(
        &self,
        draw_x: i32,
        draw_y: i32,
        cw: u32,
        ch: u32,
        cbgra: &[u8],
    ) {
        let (sw, sh, _, _) = self.dimensions;
        if cw == 0 || ch == 0 || cbgra.len() < (cw as usize) * (ch as usize) * 4 {
            return;
        }
        let x0 = draw_x.max(0);
        let y0 = draw_y.max(0);
        let x1 = (draw_x + cw as i32).min(sw as i32);
        let y1 = (draw_y + ch as i32).min(sh as i32);
        if x0 >= x1 || y0 >= y1 {
            return;
        }
        let clip_w = (x1 - x0) as u32;
        let clip_h = (y1 - y0) as u32;
        let src_off_x = (x0 - draw_x) as usize;
        let src_off_y = (y0 - draw_y) as usize;

        let mut st_slot = self.cursor_staging.borrow_mut();
        let need_new = st_slot
            .as_ref()
            .is_none_or(|(tw, th, _)| *tw < clip_w || *th < clip_h);
        if need_new {
            let tw = clip_w.max(64);
            let th = clip_h.max(64);
            let td = D3D11_TEXTURE2D_DESC {
                Width: tw,
                Height: th,
                MipLevels: 1,
                ArraySize: 1,
                Format: DXGI_FORMAT_B8G8R8A8_UNORM,
                SampleDesc: DXGI_SAMPLE_DESC {
                    Count: 1,
                    Quality: 0,
                },
                Usage: D3D11_USAGE_STAGING,
                BindFlags: 0,
                CPUAccessFlags: D3D11_CPU_ACCESS_READ.0 as u32,
                MiscFlags: 0,
            };
            let mut tex = None;
            if self.device.CreateTexture2D(&td, None, Some(&mut tex)).is_err() {
                return;
            }
            if let Some(t) = tex {
                *st_slot = Some((tw, th, t));
            } else {
                return;
            }
        }
        let Some((_, _, ref staging)) = *st_slot else {
            return;
        };

        let box_region = D3D11_BOX {
            left: x0 as u32,
            top: y0 as u32,
            front: 0,
            right: x1 as u32,
            bottom: y1 as u32,
            back: 1,
        };
        self.context.CopySubresourceRegion(
            staging,
            0,
            0,
            0,
            0,
            &self.input,
            0,
            Some(&box_region),
        );

        let mut mapped = D3D11_MAPPED_SUBRESOURCE::default();
        if self
            .context
            .Map(staging, 0, D3D11_MAP_READ, 0, Some(&mut mapped))
            .is_err()
        {
            return;
        }

        let row_bytes = (clip_w as usize) * 4;
        let mut scratch = self.cursor_scratch.borrow_mut();
        scratch.resize(row_bytes * clip_h as usize, 0);
        let pitch = mapped.RowPitch as usize;
        let map_base = mapped.pData as *const u8;
        let cw_u = cw as usize;

        for row in 0..clip_h as usize {
            let src_row = std::slice::from_raw_parts(map_base.add(row * pitch), row_bytes);
            let dst_row = &mut scratch[row * row_bytes..(row + 1) * row_bytes];
            dst_row.copy_from_slice(src_row);
            let cy = src_off_y + row;
            for col in 0..clip_w as usize {
                let cx = src_off_x + col;
                let si = (cy * cw_u + cx) * 4;
                let a = cbgra[si + 3] as u32;
                if a == 0 {
                    continue;
                }
                let di = col * 4;
                if a == 255 {
                    dst_row[di] = cbgra[si];
                    dst_row[di + 1] = cbgra[si + 1];
                    dst_row[di + 2] = cbgra[si + 2];
                    dst_row[di + 3] = 255;
                } else {
                    let inv = 255 - a;
                    dst_row[di] = ((cbgra[si] as u32 * a + dst_row[di] as u32 * inv) / 255) as u8;
                    dst_row[di + 1] =
                        ((cbgra[si + 1] as u32 * a + dst_row[di + 1] as u32 * inv) / 255) as u8;
                    dst_row[di + 2] =
                        ((cbgra[si + 2] as u32 * a + dst_row[di + 2] as u32 * inv) / 255) as u8;
                    dst_row[di + 3] = 255;
                }
            }
        }
        self.context.Unmap(staging, 0);

        self.context.UpdateSubresource(
            &self.input,
            0,
            Some(&box_region),
            scratch.as_ptr().cast(),
            row_bytes as u32,
            0,
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn gpu_conversion_preserves_range_color_and_scaling() -> Result<()> {
        crate::mf_h264::ensure_mf_started()?;
        // Solid color makes the scaling result deterministic, including chroma.
        let gpu = GpuConverter::new(640, 480, 320, 240, None)?;
        let mut actual = Vec::new();
        let mut expected = Vec::new();
        for pixel in [
            [0u8, 0, 255, 255],
            [0, 255, 0, 255],
            [255, 0, 0, 255],
            [0, 0, 0, 255],
            [255, 255, 255, 255],
            [128, 128, 128, 255],
        ] {
            let bgra = pixel.repeat(640 * 480);
            gpu.convert(&bgra, 640 * 4, &mut actual)?;
            crate::color::bgra_to_nv12(&bgra, 640, 480, 640 * 4, 320, 240, &mut expected);
            assert_eq!(actual.len(), expected.len());
            for (a, b) in actual.iter().zip(&expected) {
                assert!(a.abs_diff(*b) <= 3, "pixel={pixel:?} GPU={a}, CPU={b}");
            }
        }
        assert!(gpu.convert(&[0; 16], 640 * 4, &mut actual).is_err());
        assert!(gpu.convert(&vec![0; 640 * 480 * 4], 639 * 4, &mut actual).is_err());
        Ok(())
    }

    #[test]
    fn vram_cursor_compositing_leaves_zero_trails_across_moves() -> Result<()> {
        crate::mf_h264::ensure_mf_started()?;
        let gpu = GpuConverter::new(320, 240, 320, 240, None)?;
        // Medium gray background (Y ~= 126) so BOTH white opaque cursor pixels AND
        // transparent alpha=0 cursor margin pixels are verified accurately!
        let bgra = [128u8, 128, 128, 255].repeat(320 * 240);
        gpu.upload_desktop_bgra(&bgra, 320 * 4)?;
        // 16x16 cursor: left half bright white (alpha=255), right half transparent black (alpha=0)
        let mut cursor = vec![0u8; 16 * 16 * 4];
        for y in 0..16 {
            for x in 0..8 {
                let i = (y * 16 + x) * 4;
                cursor[i] = 255;
                cursor[i + 1] = 255;
                cursor[i + 2] = 255;
                cursor[i + 3] = 255;
            }
        }

        // Frame 1: cursor at (20, 20)
        let surf1 = gpu.render_desktop_to_nv12_surface(Some((20, 20, 16, 16, &cursor)))?;
        let mut nv12_1 = Vec::new();
        gpu.readback_nv12_surface(&surf1, &mut nv12_1)?;
        assert!(nv12_1[24 * 320 + 23] > 200, "opaque cursor pixel must be bright, got Y={}", nv12_1[24 * 320 + 23]);
        assert!(
            nv12_1[24 * 320 + 32].abs_diff(126) <= 10,
            "transparent alpha=0 cursor margin must preserve gray desktop (Y~=126), got Y={}",
            nv12_1[24 * 320 + 32]
        );

        // Frame 2: cursor moved to (120, 120) — old spot (23, 24) MUST return to gray desktop (no trail!)
        let surf2 = gpu.render_desktop_to_nv12_surface(Some((120, 120, 16, 16, &cursor)))?;
        let mut nv12_2 = Vec::new();
        gpu.readback_nv12_surface(&surf2, &mut nv12_2)?;
        assert!(
            nv12_2[24 * 320 + 23].abs_diff(126) <= 10,
            "old cursor position must not leave trail (expected Y~=126), got Y={}",
            nv12_2[24 * 320 + 23]
        );
        assert!(
            nv12_2[124 * 320 + 123] > 200,
            "new cursor position must be bright, got Y={}",
            nv12_2[124 * 320 + 123]
        );
        Ok(())
    }

    #[test]
    fn red_team_upload_desktop_texture_rejects_hdr_format_and_size_mismatch() -> Result<()> {
        crate::mf_h264::ensure_mf_started()?;
        // Also tests 8x downscale calibration (1280x720 -> 160x90)
        let gpu = GpuConverter::new(1280, 720, 160, 90, None)?;
        unsafe {
            let make_tex = |w, h, fmt| -> Result<ID3D11Texture2D> {
                let td = D3D11_TEXTURE2D_DESC {
                    Width: w,
                    Height: h,
                    MipLevels: 1,
                    ArraySize: 1,
                    Format: fmt,
                    SampleDesc: DXGI_SAMPLE_DESC {
                        Count: 1,
                        Quality: 0,
                    },
                    Usage: D3D11_USAGE_DEFAULT,
                    BindFlags: D3D11_BIND_RENDER_TARGET.0 as u32,
                    CPUAccessFlags: 0,
                    MiscFlags: 0,
                };
                let mut t = None;
                gpu.device().CreateTexture2D(&td, None, Some(&mut t))?;
                Ok(t.unwrap())
            };
            // HDR FP16 texture must be rejected cleanly instead of silently copying black!
            let hdr_tex = make_tex(1280, 720, DXGI_FORMAT_R16G16B16A16_FLOAT)?;
            assert!(gpu.upload_desktop_texture(&hdr_tex).is_err());

            // Wrong dimensions must be rejected cleanly!
            let wrong_size = make_tex(640, 360, DXGI_FORMAT_B8G8R8A8_UNORM)?;
            assert!(gpu.upload_desktop_texture(&wrong_size).is_err());

            // Matching BGRA8 texture succeeds!
            let ok_tex = make_tex(1280, 720, DXGI_FORMAT_B8G8R8A8_UNORM)?;
            gpu.upload_desktop_texture(&ok_tex)?;
            assert!(gpu.has_desktop_frame());
        }
        Ok(())
    }

    #[test]
    #[ignore = "hardware timing benchmark"]
    fn benchmark_gpu_conversion() -> Result<()> {
        crate::mf_h264::ensure_mf_started()?;
        let gpu = GpuConverter::new(1920, 1080, 1920, 1080, None)?;
        let bgra = [64u8, 128, 192, 255].repeat(1920 * 1080);
        let mut out = Vec::new();
        for _ in 0..5 {
            gpu.convert(&bgra, 1920 * 4, &mut out)?;
        }
        let start = std::time::Instant::now();
        for _ in 0..30 {
            gpu.convert(&bgra, 1920 * 4, &mut out)?;
        }
        let gpu_ms = start.elapsed().as_secs_f64() * 1000.0 / 30.0;
        let start = std::time::Instant::now();
        for _ in 0..30 {
            crate::color::bgra_to_nv12(&bgra, 1920, 1080, 1920 * 4, 1920, 1080, &mut out);
        }
        eprintln!(
            "1080p conversion: GPU upload+convert+readback={gpu_ms:.3}ms CPU={:.3}ms",
            start.elapsed().as_secs_f64() * 1000.0 / 30.0
        );
        Ok(())
    }
}
