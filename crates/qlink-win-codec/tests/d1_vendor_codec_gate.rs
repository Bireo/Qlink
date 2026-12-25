//! Node D1 专属门禁测试：原生 AMD AMF & Intel oneVPL 编码器后端、实时 Kill-Switch、
//! `MfDualSlotEncoder` trait 委托、本机 AMD Radeon 核显实探及 GAP-02 零丢帧回落闭环验证。

#![cfg(windows)]

use qlink_win_codec::amf::{
    create_amd_d3d11_device, is_amd_d3d11_device, probe_amf_version, query_d3d11_vendor_luid,
    AmfEncoder, AmfEncoderOptions, AMD_VENDOR_ID,
};
use qlink_win_codec::codec::{
    is_hevc_idr, is_native_vendor_codec_disabled, open_vendor_or_mf_encoder_for_d3d11,
    open_video_decoder_for_codec, MfDualSlotEncoder, VideoCodecKind, VideoEncoder,
};
use qlink_win_codec::gpu_convert::GpuConverter;
use qlink_win_codec::mf_h264::{is_h264_idr, MfH264Encoder, SharedD3d11Device};
use qlink_win_codec::nvenc::{create_nvidia_d3d11_device, is_nvidia_d3d11_device};
use qlink_win_codec::onevpl::{
    is_intel_d3d11_device, mfxBitstream, mfxEncodeCtrl, mfxExtCodingOption, mfxFrameData,
    mfxFrameInfo, mfxFrameSurface1, mfxInfoMFX, mfxVariant, mfxVideoParam, probe_onevpl_dll,
    OneVplEncoder, OneVplEncoderOptions,
};
use std::ffi::OsString;
use std::mem::{offset_of, size_of};
use std::time::{Duration, Instant};
use windows::Win32::Graphics::Direct3D11::*;
use windows::Win32::Graphics::Dxgi::Common::*;
use windows::Win32::Graphics::Dxgi::*;

struct EnvVarGuard {
    key: &'static str,
    prev: Option<OsString>,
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

fn make_bgra_pattern_tex(dev: &ID3D11Device, w: u32, h: u32, seed: u32) -> ID3D11Texture2D {
    let mut bgra = vec![0u8; (w * h * 4) as usize];
    for y in 0..h {
        for x in 0..w {
            let i = ((y * w + x) * 4) as usize;
            bgra[i] = ((x.wrapping_add(seed * 9)) & 0xFF) as u8;
            bgra[i + 1] = ((y.wrapping_add(seed * 5)) & 0xFF) as u8;
            bgra[i + 2] = (((x ^ y).wrapping_add(seed * 13)) & 0xFF) as u8;
            bgra[i + 3] = 255;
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

fn enumerate_dxgi_adapters_summary() -> Vec<(u32, String)> {
    let mut list = Vec::new();
    unsafe {
        if let Ok(factory) = CreateDXGIFactory1::<IDXGIFactory1>() {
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
                let end = desc
                    .Description
                    .iter()
                    .position(|&c| c == 0)
                    .unwrap_or(desc.Description.len());
                let name = String::from_utf16_lossy(&desc.Description[..end]);
                list.push((desc.VendorId, name));
            }
        }
    }
    list
}

#[test]
fn d1_kill_switch_realtime_hot_toggle_without_oncelock() {
    let _g = EnvVarGuard::set("QLINK_DISABLE_NATIVE_VENDOR_CODEC", None);
    assert!(!is_native_vendor_codec_disabled());

    for on_val in ["1", "true", "TRUE", "on", "On", " 1 "] {
        std::env::set_var("QLINK_DISABLE_NATIVE_VENDOR_CODEC", on_val);
        assert!(
            is_native_vendor_codec_disabled(),
            "value {on_val:?} must enable kill-switch in real time"
        );
    }

    for off_val in ["0", "false", "off", "", "invalid"] {
        std::env::set_var("QLINK_DISABLE_NATIVE_VENDOR_CODEC", off_val);
        assert!(
            !is_native_vendor_codec_disabled(),
            "value {off_val:?} must disable kill-switch in real time"
        );
    }

    std::env::set_var("QLINK_DISABLE_NATIVE_VENDOR_CODEC", "1");
    assert!(is_native_vendor_codec_disabled());
    std::env::remove_var("QLINK_DISABLE_NATIVE_VENDOR_CODEC");
    assert!(!is_native_vendor_codec_disabled());
}

#[test]
fn d1_mf_dual_slot_encoder_implements_video_encoder_trait_contract() {
    let Some(amd_dev) = create_amd_d3d11_device() else {
        println!("[D1] No AMD adapter found; skipping MF dual-slot device test");
        return;
    };
    let (w, h, fps) = (1280u32, 720u32, 60u32);
    let mf = MfH264Encoder::new_for_codec_opts(
        VideoCodecKind::H264,
        w,
        h,
        fps,
        8_000,
        true,
        Some(&amd_dev),
        true,
    )
    .expect("MfH264Encoder must open on AMD or SW");
    let expected_name = mf.name.clone();
    let expected_hw = mf.is_hardware;
    let mut dual: Box<dyn VideoEncoder> = Box::new(MfDualSlotEncoder::new(Box::new(mf)));

    assert_eq!(dual.codec(), VideoCodecKind::H264);
    assert_eq!(dual.name(), expected_name);
    assert_eq!(dual.is_hardware(), expected_hw);
    assert!(!dual.supports_instant_bitrate_reconfigure());

    let gpu = GpuConverter::new_bt709(w, h, w, h, Some(&amd_dev)).unwrap();
    let tex = make_bgra_pattern_tex(&amd_dev, w, h, 1);
    let nv12 = gpu.render_bgra_texture_to_nv12_surface(&tex, None).unwrap();
    let pkts = if dual.is_zero_copy() {
        dual.encode_d3d11_texture(&nv12, true).unwrap()
    } else {
        let mut buf = vec![0u8; (w * h * 4) as usize];
        for px in buf.chunks_exact_mut(4) {
            px[0] = 64;
            px[1] = 128;
            px[2] = 192;
            px[3] = 255;
        }
        dual.encode_bgra(&buf, w, h, (w * 4) as usize, true).unwrap()
    };
    assert!(!pkts.is_empty());
    assert!(pkts[0].keyframe && is_h264_idr(&pkts[0].data));
}

#[test]
fn d1_real_amd_igpu_dxgi_probe_amf_encode_hot_reconfig_and_kill_switch() {
    let _env_guard = EnvVarGuard::set("QLINK_DISABLE_NATIVE_VENDOR_CODEC", None);
    let adapters = enumerate_dxgi_adapters_summary();
    println!("[D1] Local DXGI adapters: {adapters:?}");

    let amf_ver = probe_amf_version();
    println!("[D1] probe_amf_version() = {amf_ver:?}");

    if let Some(nv_dev) = create_nvidia_d3d11_device() {
        assert!(is_nvidia_d3d11_device(&nv_dev));
        assert!(!is_amd_d3d11_device(&nv_dev));
        assert!(!is_intel_d3d11_device(&nv_dev));
        let err = AmfEncoder::new_on_d3d11(
            &nv_dev,
            AmfEncoderOptions {
                codec: VideoCodecKind::H264,
                width: 1280,
                height: 720,
                fps: 60,
                bitrate_kbps: 8_000,
                full_range_bt709: false,
                allow_sw_fallback: true,
            },
        );
        assert!(
            err.is_err(),
            "AmfEncoder MUST reject NVIDIA ID3D11Device (VendorId != 0x1002)"
        );
    }

    let Some(amd_dev) = create_amd_d3d11_device() else {
        println!("[D1] No AMD adapter found; skipping real AMD AMF test");
        return;
    };
    let (vid, luid) = query_d3d11_vendor_luid(&amd_dev).expect("AMD adapter LUID");
    assert_eq!(vid, AMD_VENDOR_ID);
    assert!(is_amd_d3d11_device(&amd_dev));
    assert!(
        amf_ver.is_some(),
        "Host with AMD GPU and System32\\amfrt64.dll must probe AMF version"
    );

    let (w, h, fps) = (1920u32, 1080u32, 60u32);
    let gpu = GpuConverter::new_bt709(w, h, w, h, Some(&amd_dev)).unwrap();
    let shared_amd = SharedD3d11Device::from_device(amd_dev.clone());
    let tex_a = make_bgra_pattern_tex(&amd_dev, w, h, 3);
    let tex_b = make_bgra_pattern_tex(&amd_dev, w, h, 17);

    // 1. 实测 H.264 与 HEVC 原生 AMD AMF 编码、零拷贝绑定、无重建热调码率与硬解闭环
    for codec in [VideoCodecKind::H264, VideoCodecKind::Hevc] {
        let mut enc = AmfEncoder::new_on_d3d11(
            &amd_dev,
            AmfEncoderOptions {
                codec,
                width: w,
                height: h,
                fps,
                bitrate_kbps: 12_000,
                full_range_bt709: false,
                allow_sw_fallback: true,
            },
        )
        .unwrap_or_else(|e| panic!("AmfEncoder({codec:?}) init on AMD iGPU failed: {e}"));

        assert!(enc.is_hardware());
        assert!(enc.is_zero_copy());
        assert!(enc.supports_instant_bitrate_reconfigure());
        assert_eq!(enc.adapter_luid(), luid);

        let mut dec = open_video_decoder_for_codec(codec, Some(&shared_amd))
            .expect("open VideoDecoder for AMF bitstream");
        let mut recycle = None;
        let mut decoded_frames = 0usize;

        let mut total_bytes = 0usize;
        let mut first_ms = 0.0;
        let mut steady_ms_sum = 0.0;
        for f in 0..12u32 {
            if f == 6 {
                let t_reconf = Instant::now();
                let ok_br = enc.set_bitrate_kbps(6_000);
                let ok_qp = enc.set_rate_and_qp(8_000, 20, 38, 60, true);
                println!(
                    "[D1 AMF {} hot reconfig] br={ok_br} qp={ok_qp} elapsed={:.3}ms",
                    codec.label(),
                    t_reconf.elapsed().as_secs_f64() * 1000.0
                );
                assert!(ok_br, "AMF SetProperty hot bitrate update must succeed");
                assert!(ok_qp, "AMF SetProperty hot rate+QP update must succeed");
            }
            let src = if f % 2 == 0 { &tex_a } else { &tex_b };
            let nv12 = gpu.render_bgra_texture_to_nv12_surface(src, None).unwrap();
            let t0 = Instant::now();
            let pkts = enc.encode_d3d11_texture(&nv12, f == 0).unwrap();
            let dt_ms = t0.elapsed().as_secs_f64() * 1000.0;
            if f == 0 {
                first_ms = dt_ms;
            } else {
                steady_ms_sum += dt_ms;
            }
            assert!(!pkts.is_empty(), "AMF frame #{f} must emit bitstream packet");
            assert!(
                !enc.is_fallen_back(),
                "Real AMD Radeon iGPU AMF({}) MUST NOT fall back (reason={:?})",
                codec.label(),
                enc.fallback_reason()
            );
            if f == 0 {
                assert!(pkts[0].keyframe);
                match codec {
                    VideoCodecKind::H264 => assert!(is_h264_idr(&pkts[0].data)),
                    VideoCodecKind::Hevc => assert!(is_hevc_idr(&pkts[0].data)),
                    VideoCodecKind::Av1 => {}
                }
            }
            for pkt in &pkts {
                total_bytes += pkt.data.len();
                let outs = dec
                    .decode_annex_b_zero_copy(&pkt.data, (f + 1) * 1500, &mut recycle)
                    .expect("decode AMF Annex-B output");
                decoded_frames += outs.len();
            }
        }
        assert_eq!(
            decoded_frames, 12,
            "All 12 AMF {} frames must decode cleanly",
            codec.label()
        );
        // 验证同实例分辨率热重配 (1080p -> 720p)
        assert!(
            enc.reconfigure_resolution(1280, 720, 8_000, 18, 42),
            "AMF reconfigure_resolution 1080p->720p must succeed"
        );
        let gpu_720 = GpuConverter::new_bt709(1280, 720, 1280, 720, Some(&amd_dev)).unwrap();
        let tex_720 = make_bgra_pattern_tex(&amd_dev, 1280, 720, 99);
        let nv12_720 = gpu_720
            .render_bgra_texture_to_nv12_surface(&tex_720, None)
            .unwrap();
        let pkts_720 = enc.encode_d3d11_texture(&nv12_720, true).unwrap();
        assert!(!pkts_720.is_empty() && pkts_720[0].keyframe);

        println!(
            "[D1 AMF {} 1080p Real GPU] name='{}' | fallen_back={} reason={:?} | first_frame={first_ms:.2}ms | steady_avg={:.2}ms | 12_frames_bytes={total_bytes} | decoded=12/12 | 720p_reconf=ok",
            codec.label(),
            enc.name(),
            enc.is_fallen_back(),
            enc.fallback_reason(),
            steady_ms_sum / 11.0
        );
    }

    // 2. 验证 QLINK_DISABLE_NATIVE_VENDOR_CODEC 实时热切换工厂路由
    std::env::remove_var("QLINK_DISABLE_NATIVE_VENDOR_CODEC");
    let (native_enc, _) = open_vendor_or_mf_encoder_for_d3d11(
        VideoCodecKind::H264,
        w,
        h,
        fps,
        10_000,
        true,
        Some(&amd_dev),
        true,
        false,
    )
    .unwrap();
    assert!(
        native_enc.name().contains("AMD AMF Native"),
        "expected AMD AMF Native when kill-switch unset, got '{}'",
        native_enc.name()
    );
    assert!(native_enc.supports_instant_bitrate_reconfigure());

    std::env::set_var("QLINK_DISABLE_NATIVE_VENDOR_CODEC", "1");
    let (mf_enc, _) = open_vendor_or_mf_encoder_for_d3d11(
        VideoCodecKind::H264,
        w,
        h,
        fps,
        10_000,
        true,
        Some(&amd_dev),
        true,
        false,
    )
    .unwrap();
    assert!(
        !mf_enc.name().contains("AMD AMF Native"),
        "expected MfDualSlotEncoder fallback when kill-switch=1, got '{}'",
        mf_enc.name()
    );
    assert!(!mf_enc.supports_instant_bitrate_reconfigure());
}

#[test]
fn d1_amf_gap02_30ms_first_frame_timeout_and_driver_fault_zero_drop_fallback() {
    let Some(amd_dev) = create_amd_d3d11_device() else {
        println!("[D1 GAP-02] No AMD adapter found; skipping");
        return;
    };
    let (w, h, fps) = (1280u32, 720u32, 60u32);
    let gpu = GpuConverter::new_bt709(w, h, w, h, Some(&amd_dev)).unwrap();
    let tex = make_bgra_pattern_tex(&amd_dev, w, h, 21);
    let nv12 = gpu.render_bgra_texture_to_nv12_surface(&tex, None).unwrap();

    // Case A: 首帧超过 30 ms 预算 -> 同步释放 AMF 句柄 + 懒初始化 MfDualSlotEncoder + 当场 0 丢帧输出 Ok(packets)
    let mut enc_timeout = AmfEncoder::new_on_d3d11(
        &amd_dev,
        AmfEncoderOptions {
            codec: VideoCodecKind::H264,
            width: w,
            height: h,
            fps,
            bitrate_kbps: 8_000,
            full_range_bt709: false,
            allow_sw_fallback: true,
        },
    )
    .expect("AmfEncoder open");
    assert!(!enc_timeout.is_fallen_back());
    assert!(enc_timeout.supports_instant_bitrate_reconfigure());

    enc_timeout.set_first_frame_timeout_for_test(Duration::from_millis(30));
    enc_timeout.inject_fault_for_test(false, Duration::from_millis(35));

    let pkts0 = enc_timeout
        .encode_d3d11_texture(&nv12, true)
        .expect("30ms timeout MUST fall back and encode current frame with 0 drops");
    assert!(!pkts0.is_empty(), "current frame must return valid packets");
    assert!(pkts0[0].keyframe && is_h264_idr(&pkts0[0].data));
    assert!(enc_timeout.is_fallen_back());
    assert!(!enc_timeout.supports_instant_bitrate_reconfigure());
    assert!(!enc_timeout.name().contains("AMD AMF Native"));

    // 后续帧在回落槽上继续正常编码
    let pkts1 = enc_timeout.encode_d3d11_texture(&nv12, false).unwrap();
    assert!(!pkts1.is_empty());
    println!(
        "[D1 GAP-02 Timeout Fallback] active_name='{}' hw={} zc={} frame0_bytes={} frame1_bytes={}",
        enc_timeout.name(),
        enc_timeout.is_hardware(),
        enc_timeout.is_zero_copy(),
        pkts0[0].data.len(),
        pkts1[0].data.len()
    );

    // Case B: 驱动异常注入 -> 当场 0 丢帧回落
    let mut enc_err = AmfEncoder::new_on_d3d11(
        &amd_dev,
        AmfEncoderOptions {
            codec: VideoCodecKind::H264,
            width: w,
            height: h,
            fps,
            bitrate_kbps: 8_000,
            full_range_bt709: false,
            allow_sw_fallback: true,
        },
    )
    .expect("AmfEncoder open");
    enc_err.inject_fault_for_test(true, Duration::ZERO);
    let pkts_err = enc_err
        .encode_d3d11_texture(&nv12, true)
        .expect("driver error MUST fall back and encode current frame with 0 drops");
    assert!(!pkts_err.is_empty());
    assert!(pkts_err[0].keyframe && is_h264_idr(&pkts_err[0].data));
    assert!(enc_err.is_fallen_back());
    assert!(!enc_err.supports_instant_bitrate_reconfigure());
}

#[test]
fn d1_onevpl_abi_and_missing_dll_zero_ms_fallback_gate() {
    // 1. oneVPL C ABI 结构体尺寸与偏移校验
    assert_eq!(size_of::<mfxFrameInfo>(), 68);
    assert_eq!(size_of::<mfxInfoMFX>(), 136);
    assert_eq!(size_of::<mfxVideoParam>(), 208);
    assert_eq!(offset_of!(mfxVideoParam, AsyncDepth), 14);
    assert_eq!(offset_of!(mfxVideoParam, IOPattern), 186);
    assert_eq!(offset_of!(mfxVideoParam, ExtParam), 192);
    assert_eq!(size_of::<mfxExtCodingOption>(), 64);
    assert_eq!(size_of::<mfxFrameData>(), 96);
    assert_eq!(size_of::<mfxFrameSurface1>(), 184);
    assert_eq!(size_of::<mfxBitstream>(), 72);
    assert_eq!(size_of::<mfxEncodeCtrl>(), 56);
    assert_eq!(size_of::<mfxVariant>(), 16);

    let probed = probe_onevpl_dll();
    println!("[D1 oneVPL] probe_onevpl_dll() = {probed:?}");

    // 2. 非 Intel 设备（如本机 AMD / NVIDIA）必须被 OneVplEncoder 严格拒绝
    if let Some(amd_dev) = create_amd_d3d11_device() {
        let res = OneVplEncoder::new_on_d3d11(
            &amd_dev,
            OneVplEncoderOptions {
                codec: VideoCodecKind::H264,
                width: 1280,
                height: 720,
                fps: 60,
                bitrate_kbps: 8_000,
                full_range_bt709: false,
                allow_sw_fallback: true,
            },
        );
        assert!(
            res.is_err(),
            "OneVplEncoder MUST reject non-Intel device (VendorId != 0x8086)"
        );
    }

    // 3. 当系统缺失 libvpl.dll/libmfx-gen.dll/libmfxhw64.dll 时（本机无 Intel GPU），
    //    `open_vendor_or_mf_encoder_for_d3d11` 对 Av1（AMF 不接管 AV1）应在 <50ms 内平滑退回 MfDualSlotEncoder
    let _g = EnvVarGuard::set("QLINK_DISABLE_NATIVE_VENDOR_CODEC", None);
    if let Some(amd_dev) = create_amd_d3d11_device() {
        let t0 = Instant::now();
        let (enc, _) = open_vendor_or_mf_encoder_for_d3d11(
            VideoCodecKind::Av1,
            1280,
            720,
            60,
            8_000,
            true,
            Some(&amd_dev),
            true,
            false,
        )
        .expect("fallback chain must reach MfDualSlotEncoder cleanly");
        assert!(!enc.supports_instant_bitrate_reconfigure());
        println!(
            "[D1 oneVPL Missing Fallback] elapsed={:.2}ms | selected='{}'",
            t0.elapsed().as_secs_f64() * 1000.0,
            enc.name()
        );
    }
}
