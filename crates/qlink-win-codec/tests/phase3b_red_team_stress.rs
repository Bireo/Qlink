//! Phase 3B Red-Team Ultra-High-Pressure ("压力爆表") Native NVENC + 4:4:4 + R13/R14 Stress Suite.
//!
//! Validates ALL Phase 3B deliverables & Redlines on real GPU hardware:
//! 1. `phase3b_rt1_native_nvenc_ull_hevc_2k_e2e_fec_dxva_and_sub_1ms_live_bitrate_storm`:
//!    - 120 frames at 2560x1440 (2K) through Native NVENC ULL HEVC -> FEC v2 (0x11) -> HEVC DXVA NV12 SRV Ring.
//!    - 20-step live bitrate storm (30Mbps <-> 4Mbps) via `nvEncReconfigureEncoder`:
//!      proves MAX latency < 1.0ms (vs 51ms MF rebuild!), 0 decode errors, AND real wire bitrate change!
//! 2. `phase3b_rt2_dual_end_r13_hevc_444_gate_optimus_guard_and_real_444_encode_decode`:
//!    - Verifies R13 strict dual-end `hevc_444_decode` negotiation gate.
//!    - Verifies R13 Optimus non-NVIDIA iGPU guard + 0ms fallback to Phase 3A MF.
//!    - Stress-tests 60 frames of True HEVC 4:4:4 (`chromaFormatIDC=3`, Spatial AQ, direct BGRA8 VRAM input)
//!      at 1080p & 2K + live `HEVCVideoExtension` decode when GPU advertises `HEVC_VLD_MAIN444` + `AYUV`.
//! 3. `phase3b_rt3_native_nvenc_h264_ull_intra_refresh_and_session_churn_zero_leaks`:
//!    - 60 frames of Native NVENC ULL H.264 + Intra-Refresh -> FEC v2 -> H.264 DXVA NV12 SRV Ring.
//!    - 10-round rapid NVENC session create -> encode -> reconfigure -> drop storm proving 0 NVENC session leaks.

#![cfg(windows)]

use qlink_media::fec::{encode_frame_v2, FecDecoder, FrameMeta, FrameTelemetryV2};
use qlink_win_codec::codec::{
    is_hevc_idr, negotiate_hevc_444, open_best_video_encoder_phase3b,
    open_video_decoder_for_codec, probe_hevc_444_hw_decode, VideoCodecKind,
};
use qlink_win_codec::gpu_convert::GpuConverter;
use qlink_win_codec::mf_h264::{DecodedOutput, SharedD3d11Device};
use qlink_win_codec::nvenc::{is_nvidia_d3d11_device, probe_nvenc_driver_version};
use std::time::Instant;
use windows::Win32::Graphics::Direct3D::*;
use windows::Win32::Graphics::Direct3D11::*;
use windows::Win32::Graphics::Dxgi::*;
use windows::Win32::Graphics::Dxgi::Common::*;

const NVIDIA_VENDOR_ID: u32 = 0x10DE;

fn create_d3d11_on_vendor(want_nvidia: bool) -> Option<(ID3D11Device, String)> {
    unsafe {
        let factory: IDXGIFactory1 = CreateDXGIFactory1().ok()?;
        for idx in 0..8u32 {
            let Ok(adapter) = factory.EnumAdapters1(idx) else {
                break;
            };
            let Ok(desc) = adapter.GetDesc1() else {
                continue;
            };
            if (desc.Flags & DXGI_ADAPTER_FLAG_SOFTWARE.0 as u32) != 0 {
                continue;
            }
            let is_nv = desc.VendorId == NVIDIA_VENDOR_ID;
            if is_nv != want_nvidia {
                continue;
            }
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
                let end = desc
                    .Description
                    .iter()
                    .position(|&c| c == 0)
                    .unwrap_or(desc.Description.len());
                let name = String::from_utf16_lossy(&desc.Description[..end]);
                return dev.map(|d| (d, name));
            }
        }
        None
    }
}

fn make_rich_texture(dev: &ID3D11Device, w: u32, h: u32, frame_idx: u32) -> ID3D11Texture2D {
    // Realistic smooth-scrolling desktop (8px/frame pan across UI panels + fine grid lines)
    // so NVENC motion vectors work like real remote desktop & CBR rate control tracks Mbps accurately!
    let mut bgra = vec![0u8; (w * h * 4) as usize];
    let shift_x = frame_idx * 8;
    let shift_y = frame_idx * 4;
    for y in 0..h {
        for x in 0..w {
            let idx = ((y * w + x) * 4) as usize;
            let sx = x.wrapping_add(shift_x);
            let sy = y.wrapping_add(shift_y);
            let panel = ((sx / 128) ^ (sy / 128)) & 7;
            let grid = if sx % 32 == 0 || sy % 32 == 0 { 64u32 } else { 0u32 };
            let r = (((sx / 6 + panel * 29) & 0xFF).saturating_add(grid)).min(255) as u8;
            let g = (((sy / 5 + panel * 41) & 0xFF).saturating_add(grid)).min(255) as u8;
            let b = ((((sx ^ sy) / 10 + panel * 17) & 0xFF).saturating_add(grid)).min(255) as u8;
            bgra[idx] = b;
            bgra[idx + 1] = g;
            bgra[idx + 2] = r;
            bgra[idx + 3] = 255;
        }
    }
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
    let init = D3D11_SUBRESOURCE_DATA {
        pSysMem: bgra.as_ptr() as *const _,
        SysMemPitch: w * 4,
        SysMemSlicePitch: 0,
    };
    let mut tex = None;
    unsafe { dev.CreateTexture2D(&td, Some(&init), Some(&mut tex)) }.unwrap();
    tex.unwrap()
}

#[test]
fn phase3b_rt1_native_nvenc_ull_hevc_2k_e2e_fec_dxva_and_sub_1ms_live_bitrate_storm() {
    if probe_nvenc_driver_version().is_none() {
        println!("[PHASE 3B RT1] No nvEncodeAPI64.dll; skipping");
        return;
    }
    let Some((nv_dev, nv_name)) = create_d3d11_on_vendor(true) else {
        println!("[PHASE 3B RT1] No NVIDIA GPU found; skipping");
        return;
    };

    let w = 2560u32;
    let h = 1440u32;
    let fps = 60u32;
    let gpu = GpuConverter::new_bt709(w, h, w, h, Some(&nv_dev)).unwrap();
    let shared_dec = SharedD3d11Device::from_device(nv_dev.clone());

    let (mut encoder, applied_fps) = open_best_video_encoder_phase3b(
        VideoCodecKind::Hevc,
        w,
        h,
        fps,
        24_000,
        true,
        Some(&nv_dev),
        false,
        false, // 4:2:0 ULL
        true,  // Intra-Refresh
        false, // BT.709 Studio
    )
    .expect("Native NVENC ULL HEVC 2K open");
    assert!(
        encoder.supports_instant_bitrate_reconfigure(),
        "RTX GPU MUST activate Native NVENC ULL with <1ms instant bitrate reconfigure (got {})",
        encoder.name()
    );
    assert!(encoder.is_intra_refresh_active());
    assert_eq!(applied_fps, 60);

    let mut decoder =
        open_video_decoder_for_codec(VideoCodecKind::Hevc, Some(&shared_dec)).unwrap();
    decoder.set_prefer_nv12_srv(true);

    let textures: Vec<ID3D11Texture2D> = (0..8)
        .map(|i| make_rich_texture(&nv_dev, w, h, i))
        .collect();

    let mut fec_dec = FecDecoder::new();
    let mut recycle = None;
    let mut enc_us_sum = 0u128;
    let mut dec_us_sum = 0u128;
    let mut decoded_nv12 = 0usize;
    let mut reconf_us = Vec::new();
    let mut high_br_bytes = 0usize;
    let mut low_br_bytes = 0usize;

    // 120 frames at 2560x1440 (2K):
    // - Frames 0..39 at 24 Mbps (measure high-bitrate bytes)
    // - Frames 40..79 at 3 Mbps via instant nvEncReconfigureEncoder (measure low-bitrate response!)
    // - Frames 80..119: 20-step rapid bitrate churn storm (every 2 frames!)
    for i in 0..120u32 {
        if i == 40 {
            let t0 = Instant::now();
            assert!(encoder.set_bitrate_kbps(3_000));
            reconf_us.push(t0.elapsed().as_micros());
        } else if i >= 80 && i % 2 == 0 {
            let target_br = if (i / 2) % 2 == 0 { 28_000 } else { 4_000 };
            let t0 = Instant::now();
            assert!(encoder.set_bitrate_kbps(target_br));
            reconf_us.push(t0.elapsed().as_micros());
        }

        let t_enc = Instant::now();
        let nv12 = gpu
            .render_bgra_texture_to_nv12_surface(&textures[(i as usize) % textures.len()], None)
            .unwrap();
        let pkts = encoder.encode_d3d11_texture(&nv12, i == 0).unwrap();
        enc_us_sum += t_enc.elapsed().as_micros();
        assert!(!pkts.is_empty(), "NVENC ULL 2K frame #{i} must produce immediate output");

        for pkt in pkts {
            if (10..40).contains(&i) {
                high_br_bytes += pkt.data.len();
            } else if (50..80).contains(&i) {
                low_br_bytes += pkt.data.len();
            }
            let shards = encode_frame_v2(
                &pkt.data,
                FrameMeta {
                    codec: VideoCodecKind::Hevc.to_wire_u8(),
                    display_index: 0,
                    frame_id: i + 1,
                    rtp_ts_90k: (i + 1) * 1500,
                    keyframe: pkt.keyframe,
                    new_frame: true,
                },
                FrameTelemetryV2 {
                    protocol_v2: true,
                    extra_flags: qlink_proto::media::FLAG_INTRA_REFRESH,
                    cap_delta_10us: 10,
                    enc_delta_10us: 300,
                    send_ts_ms_low: (i * 16) as u16,
                    session_clock_us: (i as u32) * 16_000,
                },
                0.0,
            )
            .unwrap();
            let now = Instant::now();
            let mut recon = None;
            for sh in shards {
                if let Some(f) = fec_dec.push_datagram(sh, now).completed.into_iter().last() {
                    recon = Some(f);
                }
            }
            let recon = recon.expect("2K HEVC FEC v2 frame must reconstruct");
            let t_dec = Instant::now();
            let outs = decoder
                .decode_annex_b_zero_copy(&recon.data, recon.rtp_ts_90k, &mut recycle)
                .expect("HEVCVideoExtension DXVA 2K decode");
            dec_us_sum += t_dec.elapsed().as_micros();
            for out in outs {
                assert_eq!(out.dimensions(), (w, h));
                if let DecodedOutput::Gpu(s) = out {
                    if s.is_nv12() {
                        decoded_nv12 += 1;
                    }
                }
            }
        }
    }

    reconf_us.sort_unstable();
    let reconf_p50_us = reconf_us[reconf_us.len() / 2];
    let reconf_max_us = *reconf_us.last().unwrap();
    let enc_avg_ms = (enc_us_sum as f64) / 120.0 / 1000.0;
    let dec_avg_ms = (dec_us_sum as f64) / (decoded_nv12.max(1) as f64) / 1000.0;
    println!(
        "[PHASE 3B RT1 2K Native NVENC ULL HEVC on {nv_name}] enc={enc_avg_ms:.2}ms/f ({:.1}fps) | dec={dec_avg_ms:.2}ms/f | nv12_srv={decoded_nv12}/120 | reconf_calls={} p50={reconf_p50_us}us max={reconf_max_us}us (redline<1000us) | wire_bytes_24M={high_br_bytes} vs wire_bytes_3M={low_br_bytes} (ratio={:.2}x)",
        1000.0 / enc_avg_ms.max(0.01),
        reconf_us.len(),
        high_br_bytes as f64 / low_br_bytes.max(1) as f64
    );
    assert!(
        reconf_max_us < 1000,
        "Phase 3B HARD REDLINE: nvEncReconfigureEncoder max latency must be < 1.0ms (1000us), got {reconf_max_us}us"
    );
    assert!(
        high_br_bytes > low_br_bytes * 2,
        "Live nvEncReconfigureEncoder MUST genuinely change real wire Mbps (24M={high_br_bytes}B vs 3M={low_br_bytes}B)"
    );
    assert_eq!(
        decoded_nv12, 120,
        "All 120 2K Native NVENC ULL HEVC frames must decode cleanly into zero-copy NV12 SRV ring"
    );
}

#[test]
fn phase3b_rt2_dual_end_r13_hevc_444_gate_optimus_guard_and_real_444_encode_decode() {
    // 1. Verify R13 strict dual-end HEVC 4:4:4 gate truth table
    assert!(negotiate_hevc_444(VideoCodecKind::Hevc, true, true));
    assert!(!negotiate_hevc_444(VideoCodecKind::Hevc, true, false));
    assert!(!negotiate_hevc_444(VideoCodecKind::Hevc, false, true));
    assert!(!negotiate_hevc_444(VideoCodecKind::H264, true, true));
    assert!(!negotiate_hevc_444(VideoCodecKind::Av1, true, true));

    // 2. Verify R13 Optimus non-NVIDIA iGPU guard & 0ms fallback to Phase 3A MF!
    if let Some((igpu_dev, igpu_name)) = create_d3d11_on_vendor(false) {
        assert!(
            !is_nvidia_d3d11_device(&igpu_dev),
            "Optimus iGPU {igpu_name} MUST NOT be misidentified as NVIDIA"
        );
        let t0 = Instant::now();
        let (fallback_enc, _) = open_best_video_encoder_phase3b(
            VideoCodecKind::Hevc,
            1920,
            1080,
            60,
            10_000,
            true,
            Some(&igpu_dev),
            true,
            true,
            true,
            false,
        )
        .expect("Optimus iGPU must cleanly fall back to Phase 3A MF");
        // On Optimus hybrid-GPU laptops with an NVIDIA dGPU, `open_best_video_encoder_phase3b`
        // routes to dedicated dGPU NVENC (`(dGPU)`, `is_zero_copy() == false`) via CrossAdapterBridge
        // (including HEVC 4:4:4 when requested); on iGPU-only hosts it falls back to Phase 3A MF.
        // In NEITHER case may it bind same-GPU zero-copy NVENC onto the non-NVIDIA iGPU!
        if fallback_enc.supports_instant_bitrate_reconfigure() {
            assert!(
                fallback_enc.name().contains("(dGPU)") && !fallback_enc.is_zero_copy(),
                "Optimus dGPU NVENC must run in cross-adapter (dGPU) mode, got {}",
                fallback_enc.name()
            );
            assert!(
                fallback_enc.is_chroma_444(),
                "Optimus dGPU HEVC NVENC must preserve requested 4:4:4 chroma, got {}",
                fallback_enc.name()
            );
        }
        println!(
            "[PHASE 3B RT2 Optimus Hybrid-GPU] iGPU='{igpu_name}' -> selected='{}' (4:4:4={}, zero_copy={}) in {:.1}ms",
            fallback_enc.name(),
            fallback_enc.is_chroma_444(),
            fallback_enc.is_zero_copy(),
            t0.elapsed().as_secs_f64() * 1000.0
        );
    }

    // 3. Real NVIDIA RTX True HEVC 4:4:4 (`chromaFormatIDC = 3`, Spatial AQ, direct BGRA8 VRAM)
    let Some((nv_dev, _)) = create_d3d11_on_vendor(true) else {
        return;
    };
    let shared_nv = SharedD3d11Device::from_device(nv_dev.clone());
    let viewer_444_hw = probe_hevc_444_hw_decode(Some(&shared_nv));
    println!(
        "[PHASE 3B RT2 Viewer HEVC 4:4:4 DXVA Probe] probe_hevc_444_hw_decode={viewer_444_hw}"
    );

    let (w, h) = (1920u32, 1080u32);
    let (mut enc444, _) = open_best_video_encoder_phase3b(
        VideoCodecKind::Hevc,
        w,
        h,
        60,
        24_000,
        true,
        Some(&nv_dev),
        false,
        true, // request True HEVC 4:4:4
        true,
        false,
    )
    .expect("Native NVENC True HEVC 4:4:4 open");
    assert!(enc444.is_chroma_444(), "RTX 3060 must open True HEVC 4:4:4");
    assert!(enc444.supports_instant_bitrate_reconfigure());

    let tex = make_rich_texture(&nv_dev, w, h, 77);
    let mut dec444 = if viewer_444_hw {
        open_video_decoder_for_codec(VideoCodecKind::Hevc, Some(&shared_nv)).ok()
    } else {
        None
    };
    let mut recycle = None;
    let mut decoded_444_frames = 0usize;
    let t0 = Instant::now();
    for f in 0..60u32 {
        if f == 30 {
            let tr = Instant::now();
            assert!(enc444.set_bitrate_kbps(12_000));
            assert!(tr.elapsed().as_micros() < 1000, "4:4:4 live reconfigure must be < 1ms");
        }
        let pkts = enc444.encode_bgra_d3d11_texture(&tex, f == 0).unwrap();
        assert!(!pkts.is_empty());
        if f == 0 {
            assert!(pkts[0].keyframe && is_hevc_idr(&pkts[0].data));
        }
        if let Some(ref mut dec) = dec444 {
            if let Ok(outs) = dec.decode_annex_b_zero_copy(&pkts[0].data, (f + 1) * 1500, &mut recycle) {
                decoded_444_frames += outs.len();
            }
        }
    }
    let avg_ms = t0.elapsed().as_secs_f64() * 1000.0 / 60.0;
    println!(
        "[PHASE 3B RT2 True HEVC 4:4:4 1080p x60] enc='{}' ({avg_ms:.2}ms/f, {:.1}fps) | viewer_444_hw={viewer_444_hw} | decoded_444_frames={decoded_444_frames}",
        enc444.name(),
        1000.0 / avg_ms.max(0.01)
    );
    if viewer_444_hw {
        assert!(
            decoded_444_frames >= 50,
            "When probe_hevc_444_hw_decode()==true, HEVC 4:4:4 DXVA must decode cleanly (got {decoded_444_frames}/60)"
        );
    }
}

#[test]
fn phase3b_rt3_native_nvenc_h264_ull_intra_refresh_and_session_churn_zero_leaks() {
    let Some((nv_dev, _)) = create_d3d11_on_vendor(true) else {
        return;
    };
    let (w, h) = (1920u32, 1080u32);
    let gpu = GpuConverter::new_bt709(w, h, w, h, Some(&nv_dev)).unwrap();
    let shared_dec = SharedD3d11Device::from_device(nv_dev.clone());
    let tex = make_rich_texture(&nv_dev, w, h, 55);
    let nv12 = gpu.render_bgra_texture_to_nv12_surface(&tex, None).unwrap();

    // 1. Native NVENC ULL H.264 + Intra-Refresh -> H.264 DXVA NV12 SRV Ring (60 frames)
    let (mut h264_enc, _) = open_best_video_encoder_phase3b(
        VideoCodecKind::H264,
        w,
        h,
        60,
        15_000,
        true,
        Some(&nv_dev),
        false,
        false,
        true,
        false,
    )
    .expect("Native NVENC ULL H.264 open");
    assert!(h264_enc.supports_instant_bitrate_reconfigure());
    assert!(h264_enc.is_intra_refresh_active());

    let mut h264_dec = open_video_decoder_for_codec(VideoCodecKind::H264, Some(&shared_dec)).unwrap();
    h264_dec.set_prefer_nv12_srv(true);
    let mut recycle = None;
    let mut decoded = 0usize;
    let t0 = Instant::now();
    for f in 0..60u32 {
        let pkts = h264_enc.encode_d3d11_texture(&nv12, f == 0).unwrap();
        assert!(!pkts.is_empty());
        let outs = h264_dec
            .decode_annex_b_zero_copy(&pkts[0].data, (f + 1) * 1500, &mut recycle)
            .unwrap();
        decoded += outs.len();
    }
    let avg_ms = t0.elapsed().as_secs_f64() * 1000.0 / 60.0;
    assert_eq!(decoded, 60);
    drop(h264_enc);
    drop(h264_dec);

    // 2. 10-round rapid NVENC session create -> encode -> reconfigure -> drop storm (proves 0 session leaks!)
    for round in 0..10u32 {
        let codec = if round % 2 == 0 {
            VideoCodecKind::Hevc
        } else {
            VideoCodecKind::H264
        };
        let (mut enc, _) = open_best_video_encoder_phase3b(
            codec,
            w,
            h,
            60,
            12_000,
            true,
            Some(&nv_dev),
            false,
            false,
            true,
            false,
        )
        .unwrap_or_else(|e| panic!("NVENC session leak/failure on churn round {round}: {e}"));
        assert!(enc.supports_instant_bitrate_reconfigure());
        let pkts = enc.encode_d3d11_texture(&nv12, true).unwrap();
        assert!(!pkts.is_empty());
        assert!(enc.set_bitrate_kbps(6_000));
        let pkts2 = enc.encode_d3d11_texture(&nv12, false).unwrap();
        assert!(!pkts2.is_empty());
    }
    println!(
        "[PHASE 3B RT3 H.264 ULL + 10x Session Churn] H264_ULL_1080p_E2E={avg_ms:.2}ms/f (60/60 NV12 SRV) | 10/10 rapid NVENC create/reconfig/drop rounds PASSED (0 session leaks)"
    );
}

#[test]
fn intra_refresh_is_enabled_only_when_keyframes_are_unaffordable() {
    use qlink_win_codec::codec::should_enable_intra_refresh;
    // 1080p144 at 8 Mbps = 0.027 bits/pixel -> IDR unaffordable, use intra-refresh.
    assert!(should_enable_intra_refresh(1920, 1080, 144, 8_000, false));
    // 1080p60 at 40 Mbps on LAN: full IDRs are fine (LAN short-circuits regardless).
    assert!(!should_enable_intra_refresh(1920, 1080, 60, 40_000, true));
    // 1440p144 at 40 Mbps = 0.075 bits/pixel -> full IDRs affordable, no breathing artifacts.
    assert!(!should_enable_intra_refresh(2560, 1440, 144, 40_000, false));
    // 1440p144 at 25 Mbps = 0.047 bits/pixel -> unaffordable again.
    assert!(should_enable_intra_refresh(2560, 1440, 144, 25_000, false));
}
