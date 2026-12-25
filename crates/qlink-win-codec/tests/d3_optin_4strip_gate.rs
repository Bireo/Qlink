//! Node D3-Strip 专属门禁测试：
//! 1. `QLINK_OPTIN_4STRIP` 实时 Kill-Switch（零 `OnceLock`/`LazyLock`、默认 100% 关闭）；
//! 2. `OptIn4StripPolicy` & `compute_optin_4strip_strips` 严格激活门控与偶数对齐几何校验；
//! 3. GAP-05 线缆格式兼容不变量：RTX 3060 真机 NVENC 开启 `QLINK_OPTIN_4STRIP=1` 编解码 1080p H.264/HEVC
//!    严格保持单 AU `width x height` 标准 Annex-B（4 条带切片），标准解码器零协商直接解码；
//! 4. 初始化 / 编码 / 热重配异常立即安全卸载并永久闩锁回落单实例 `4-Slice` 模式。

#![cfg(windows)]

use qlink_win_codec::codec::{
    open_nvenc_with_optin_4strip_gate, open_video_decoder_for_codec, AsyncSubmitOutcome,
    VideoCodecKind, VideoEncoder,
};
use qlink_win_codec::gpu_convert::GpuConverter;
use qlink_win_codec::mf_h264::{is_h264_idr, SharedD3d11Device};
use qlink_win_codec::nvenc::{
    compute_optin_4strip_strips, create_nvidia_d3d11_device, is_optin_4strip_enabled,
    probe_nvenc_driver_version, validate_single_au_annex_b, NvencChromaMode, NvencEncoderOptions,
    OptIn4StripController, OptIn4StripFaultStage, OptIn4StripPolicy,
};
use std::ffi::OsString;
use std::sync::Mutex;
use windows::Win32::Graphics::Direct3D11::*;
use windows::Win32::Graphics::Dxgi::Common::*;

static D3_ENV_LOCK: Mutex<()> = Mutex::new(());

struct EnvVarGuard {
    vars: Vec<(&'static str, Option<OsString>)>,
}

impl EnvVarGuard {
    fn new(keys: &[&'static str]) -> Self {
        let vars = keys
            .iter()
            .map(|&k| (k, std::env::var_os(k)))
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

fn make_solid_bgra_tex(dev: &ID3D11Device, w: u32, h: u32, b: u8, g: u8, r: u8) -> ID3D11Texture2D {
    let mut bgra = vec![0u8; (w * h * 4) as usize];
    for y in 0..h {
        for x in 0..w {
            let idx = ((y * w + x) * 4) as usize;
            let stripe = if (x / 64 + y / 64) % 2 == 0 { 12u8 } else { 0u8 };
            bgra[idx] = b.saturating_add(stripe);
            bgra[idx + 1] = g.saturating_add(stripe);
            bgra[idx + 2] = r.saturating_add(stripe);
            bgra[idx + 3] = 255;
        }
    }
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
fn d3_optin_4strip_kill_switch_realtime_toggle_default_off() {
    let _lock = D3_ENV_LOCK.lock().unwrap();
    let _guard = EnvVarGuard::new(&["QLINK_OPTIN_4STRIP"]);
    std::env::remove_var("QLINK_OPTIN_4STRIP");

    assert!(
        !is_optin_4strip_enabled(),
        "QLINK_OPTIN_4STRIP must be 100% disabled by default"
    );

    for off_val in ["0", "false", "FALSE", "off", "OFF", "", "yes", "invalid"] {
        std::env::set_var("QLINK_OPTIN_4STRIP", off_val);
        assert!(
            !is_optin_4strip_enabled(),
            "QLINK_OPTIN_4STRIP={off_val:?} must stay disabled"
        );
    }

    for on_val in ["1", "true", "TRUE", "on", "On", " 1 ", " True "] {
        std::env::set_var("QLINK_OPTIN_4STRIP", on_val);
        assert!(
            is_optin_4strip_enabled(),
            "QLINK_OPTIN_4STRIP={on_val:?} must enable in real time without OnceLock"
        );
    }

    std::env::set_var("QLINK_OPTIN_4STRIP", "0");
    assert!(!is_optin_4strip_enabled());
    std::env::set_var("QLINK_OPTIN_4STRIP", "on");
    assert!(is_optin_4strip_enabled());
    std::env::remove_var("QLINK_OPTIN_4STRIP");
    assert!(!is_optin_4strip_enabled());
}

#[test]
fn d3_optin_4strip_policy_gating_and_geometry_even_alignment() {
    let _lock = D3_ENV_LOCK.lock().unwrap();
    let _guard = EnvVarGuard::new(&["QLINK_OPTIN_4STRIP"]);

    // 1. 默认未设置环境变量：即使 LAN 4:2:0 1080p/4K 也必须返回 None
    std::env::remove_var("QLINK_OPTIN_4STRIP");
    assert!(compute_optin_4strip_strips(1920, 1080, true, false).is_none());
    assert!(compute_optin_4strip_strips(2560, 1440, true, false).is_none());
    assert!(compute_optin_4strip_strips(3840, 2160, true, false).is_none());
    assert!(!OptIn4StripPolicy::new(1920, 1080, true, false).is_active());

    // 2. 开启 QLINK_OPTIN_4STRIP=1 后检查拒绝条件
    std::env::set_var("QLINK_OPTIN_4STRIP", "1");
    // 非 LAN 拒绝
    assert!(compute_optin_4strip_strips(1920, 1080, false, false).is_none());
    // YUV 4:4:4 拒绝
    assert!(compute_optin_4strip_strips(1920, 1080, true, true).is_none());
    assert!(!OptIn4StripPolicy::from_chroma(1920, 1080, true, NvencChromaMode::Yuv444).is_active());
    // 低分辨率拒绝（720p / 窄屏）
    assert!(compute_optin_4strip_strips(1280, 720, true, false).is_none());
    assert!(compute_optin_4strip_strips(1920, 1078, true, false).is_none());
    assert!(compute_optin_4strip_strips(1278, 1080, true, false).is_none());
    // 奇数高度拒绝（4 个偶数条带无法求和为奇数）
    assert!(compute_optin_4strip_strips(1920, 1081, true, false).is_none());

    // 3. 1080p / 1440p / 2160p / 最小边界 1280x1080 / 非 8 整除偶数高度 1920x1082 验证
    for (w, h) in [
        (1280u32, 1080u32),
        (1920, 1080),
        (2560, 1440),
        (3840, 2160),
        (1920, 1082),
        (1920, 1086),
    ] {
        let policy = OptIn4StripPolicy::from_chroma(w, h, true, NvencChromaMode::Yuv420);
        assert!(policy.is_active(), "{w}x{h} LAN 4:2:0 must activate 4-Strip");
        let strips = policy.evaluate().expect("4 strips");
        let mut expected_y = 0u32;
        let mut total_h = 0u32;
        for (i, s) in strips.iter().enumerate() {
            assert_eq!(s.y_offset, expected_y, "strip #{i} contiguous y_offset");
            assert_eq!(s.y_offset % 2, 0, "strip #{i} y_offset must be even");
            assert!(s.strip_height > 0, "strip #{i} height must be > 0");
            assert_eq!(s.strip_height % 2, 0, "strip #{i} height must be even");
            expected_y = s.y_end();
            total_h += s.strip_height;
        }
        assert_eq!(total_h, h, "sum of 4 strip heights must equal {h}");
        assert_eq!(expected_y, h);
    }
}

#[test]
fn d3_rtx3060_optin_4strip_1080p_h264_hevc_single_au_annex_b_decode_and_hot_toggle() {
    let _lock = D3_ENV_LOCK.lock().unwrap();
    let _guard = EnvVarGuard::new(&["QLINK_OPTIN_4STRIP", "QLINK_NVENC_SLICES"]);
    std::env::remove_var("QLINK_OPTIN_4STRIP");
    std::env::remove_var("QLINK_NVENC_SLICES");

    if probe_nvenc_driver_version().is_none() {
        println!("[D3-Strip] nvEncodeAPI64.dll unavailable; skipping RTX real-GPU test");
        return;
    }
    let Some(dev) = create_nvidia_d3d11_device() else {
        println!("[D3-Strip] No NVIDIA D3D11 adapter; skipping RTX real-GPU test");
        return;
    };

    let (w, h, fps) = (1920u32, 1080u32, 60u32);
    let gpu = GpuConverter::new_bt709(w, h, w, h, Some(&dev)).unwrap();
    let shared = SharedD3d11Device::from_device(dev.clone());
    let tex_red = make_solid_bgra_tex(&dev, w, h, 20, 25, 225);
    let tex_blue = make_solid_bgra_tex(&dev, w, h, 225, 30, 20);
    let nv12_red = gpu.render_bgra_texture_to_nv12_surface(&tex_red, None).unwrap();
    let nv12_blue = gpu.render_bgra_texture_to_nv12_surface(&tex_blue, None).unwrap();

    for codec in [VideoCodecKind::H264, VideoCodecKind::Hevc] {
        // Phase 1: 默认关闭态 -> 单实例 4-Slice 零变更
        std::env::remove_var("QLINK_OPTIN_4STRIP");
        let mut ctrl = open_nvenc_with_optin_4strip_gate(
            &dev,
            NvencEncoderOptions {
                codec,
                width: w,
                height: h,
                max_width: 2560,
                max_height: 1440,
                fps,
                bitrate_kbps: 20_000,
                chroma: NvencChromaMode::Yuv420,
                full_range_bt709: false,
                enable_intra_refresh: false,
                enable_spatial_aq: true,
            },
            true,
        )
        .expect("OptIn4StripController init");
        assert!(!ctrl.is_4strip_active(), "default 4-Strip must be OFF");
        assert!(!ctrl.is_fallen_back());
        assert_eq!(ctrl.active_slice_config(), (3, 4));

        // Phase 2: 实时开启 QLINK_OPTIN_4STRIP=1 -> 激活 4-Strip 并验证单 AU 1920x1080 标准 Annex-B 可解码性
        std::env::set_var("QLINK_OPTIN_4STRIP", "1");
        assert!(ctrl.is_4strip_active());
        let strips = ctrl.active_strips().expect("4 strips must be active");
        assert_eq!(
            strips.iter().map(|s| s.strip_height).sum::<u32>(),
            h
        );
        assert_eq!(ctrl.active_slice_config(), (3, 4));

        let mut dec = open_video_decoder_for_codec(codec, Some(&shared))
            .expect("standard DXVA decoder open");
        let mut recycle = None;
        let mut red_decoded = false;
        let mut blue_decoded = false;

        for f in 0..8u32 {
            let nv12 = if f < 4 { &nv12_red } else { &nv12_blue };
            let pkts = ctrl.encode_d3d11_texture(nv12, f == 0).unwrap();
            assert_eq!(pkts.len(), 1, "{codec:?} frame #{f} must emit single AU");
            let pkt = &pkts[0];
            if f == 0 {
                assert!(pkt.keyframe);
                if codec == VideoCodecKind::H264 {
                    assert!(is_h264_idr(&pkt.data));
                }
            }
            let slice_count = validate_single_au_annex_b(codec, &pkt.data, pkt.keyframe)
                .expect("4-Strip packet must remain standard single-AU Annex-B");
            assert_eq!(
                slice_count, 4,
                "{codec:?} frame #{f} 1080p 4-Strip must emit 4 VCL slices inside 1 standard AU"
            );

            let frames = dec
                .decode_annex_b_with_recycle(&pkt.data, (f + 1) * 1500, &mut recycle)
                .expect("standard receiver decoder must decode 4-Strip Annex-B without negotiation");
            for pic in frames {
                assert_eq!((pic.width, pic.height), (w, h));
                let mid = (((h / 2) * w + w / 2) * 4) as usize;
                let (b, r) = (pic.bgra[mid], pic.bgra[mid + 2]);
                if f < 4 && r > 170 && b < 80 {
                    red_decoded = true;
                }
                if f >= 4 && b > 170 && r < 80 {
                    blue_decoded = true;
                }
            }
        }
        assert!(red_decoded && blue_decoded, "{codec:?} decoded colors must match");
        assert!(!ctrl.is_fallen_back());

        // Phase 3: 分辨率热降级到 720p 自动卸载 4-Strip，升级回 1440p 自动恢复 4-Strip
        assert!(ctrl.reconfigure_resolution(1280, 720, 8_000, 10, 28));
        assert!(
            !ctrl.is_4strip_active(),
            "720p hot-reconfig must deactivate 4-Strip"
        );
        assert!(ctrl.reconfigure_resolution(2560, 1440, 24_000, 3, 15));
        assert!(
            ctrl.is_4strip_active(),
            "1440p hot-reconfig under LAN+4:2:0+QLINK_OPTIN_4STRIP=1 must re-activate 4-Strip"
        );
        assert_eq!(
            ctrl.active_strips()
                .unwrap()
                .iter()
                .map(|s| s.strip_height)
                .sum::<u32>(),
            1440
        );

        // Phase 4: 实时关闭 QLINK_OPTIN_4STRIP=0 -> 热切换回默认单实例 4-Slice
        std::env::set_var("QLINK_OPTIN_4STRIP", "0");
        assert!(!ctrl.is_4strip_active());
        assert_eq!(ctrl.active_slice_config(), (3, 4));
    }
}

#[test]
fn d3_optin_4strip_init_encode_reconfig_faults_fallback_to_single_4slice() {
    let _lock = D3_ENV_LOCK.lock().unwrap();
    let _guard = EnvVarGuard::new(&["QLINK_OPTIN_4STRIP", "QLINK_NVENC_SLICES"]);
    std::env::set_var("QLINK_OPTIN_4STRIP", "1");
    std::env::remove_var("QLINK_NVENC_SLICES");

    if probe_nvenc_driver_version().is_none() {
        println!("[D3-Strip Fault] nvEncodeAPI64.dll unavailable; skipping");
        return;
    }
    let Some(dev) = create_nvidia_d3d11_device() else {
        println!("[D3-Strip Fault] No NVIDIA D3D11 adapter; skipping");
        return;
    };

    let (w, h, fps) = (1920u32, 1080u32, 60u32);
    let gpu = GpuConverter::new_bt709(w, h, w, h, Some(&dev)).unwrap();
    let tex = make_solid_bgra_tex(&dev, w, h, 40, 180, 90);
    let nv12 = gpu.render_bgra_texture_to_nv12_surface(&tex, None).unwrap();
    let opts = NvencEncoderOptions {
        codec: VideoCodecKind::Hevc,
        width: w,
        height: h,
        max_width: 2560,
        max_height: 1440,
        fps,
        bitrate_kbps: 18_000,
        chroma: NvencChromaMode::Yuv420,
        full_range_bt709: false,
        enable_intra_refresh: false,
        enable_spatial_aq: true,
    };

    // 1. 初始化阶段异常 -> 立即安全卸载并回落单实例 4-Slice
    let mut ctrl_init = OptIn4StripController::new_on_d3d11_with_fault_for_test(
        &dev,
        opts,
        true,
        OptIn4StripFaultStage::Init,
    )
    .expect("init fault must fall back cleanly instead of failing");
    assert!(ctrl_init.is_fallen_back());
    assert!(!ctrl_init.is_4strip_active());
    assert_eq!(ctrl_init.fallback_count(), 1);
    assert_eq!(ctrl_init.active_slice_config(), (3, 4));
    let pkts_init = ctrl_init.encode_d3d11_texture(&nv12, true).unwrap();
    assert!(!pkts_init.is_empty());
    validate_single_au_annex_b(VideoCodecKind::Hevc, &pkts_init[0].data, true).unwrap();

    // 2. 编码阶段异常 -> 当场 0 丢帧卸载并回落单实例 4-Slice
    let mut ctrl_enc = OptIn4StripController::new_on_d3d11(&dev, opts, true).unwrap();
    assert!(ctrl_enc.is_4strip_active());
    let _ = ctrl_enc.encode_d3d11_texture(&nv12, true).unwrap();
    ctrl_enc.inject_fault_for_test(OptIn4StripFaultStage::Encode);
    let pkts_recovered = ctrl_enc
        .encode_d3d11_texture(&nv12, false)
        .expect("encode fault must fall back and emit current frame with 0 drop");
    assert!(!pkts_recovered.is_empty());
    assert!(ctrl_enc.is_fallen_back());
    assert!(!ctrl_enc.is_4strip_active());
    assert_eq!(ctrl_enc.active_slice_config(), (3, 4));
    assert!(ctrl_enc.fallback_reason().is_some());
    // 回落闩锁保持稳定，后续帧继续正常工作
    let pkts_next = ctrl_enc.encode_d3d11_texture(&nv12, false).unwrap();
    assert!(!pkts_next.is_empty());

    // 3. 热重配阶段异常 -> 立即安全卸载并回落单实例 4-Slice
    let mut ctrl_reconf = OptIn4StripController::new_on_d3d11(&dev, opts, true).unwrap();
    assert!(ctrl_reconf.is_4strip_active());
    let _ = ctrl_reconf.encode_d3d11_texture(&nv12, true).unwrap();
    ctrl_reconf.inject_fault_for_test(OptIn4StripFaultStage::Reconfigure);
    assert!(ctrl_reconf.set_rate_and_qp(12_000, 4, 22, 60, false));
    assert!(ctrl_reconf.is_fallen_back());
    assert!(!ctrl_reconf.is_4strip_active());
    assert_eq!(ctrl_reconf.active_slice_config(), (3, 4));
    let pkts_after = ctrl_reconf.encode_d3d11_texture(&nv12, false).unwrap();
    assert!(!pkts_after.is_empty());
}

fn current_process_handle_count() -> u32 {
    #[link(name = "kernel32")]
    extern "system" {
        fn GetCurrentProcess() -> *mut std::ffi::c_void;
        fn GetProcessHandleCount(process: *mut std::ffi::c_void, count: *mut u32) -> i32;
    }
    let mut count = 0u32;
    unsafe {
        assert_ne!(GetProcessHandleCount(GetCurrentProcess(), &mut count), 0);
    }
    count
}

#[test]
fn d3_optin_4strip_async_pipeline_wire_validator_and_zero_handle_leak() {
    let _lock = D3_ENV_LOCK.lock().unwrap();
    let _guard = EnvVarGuard::new(&[
        "QLINK_OPTIN_4STRIP",
        "QLINK_DISABLE_NVENC_ASYNC",
        "QLINK_NVENC_SLICES",
    ]);
    std::env::set_var("QLINK_OPTIN_4STRIP", "1");
    std::env::remove_var("QLINK_DISABLE_NVENC_ASYNC");
    std::env::remove_var("QLINK_NVENC_SLICES");

    // 1. 线缆验证器严格拒绝非 Annex-B、缺失参数集 IDR、以及多 AUD 分片拼接
    assert!(validate_single_au_annex_b(VideoCodecKind::H264, &[0xDE, 0xAD, 0xBE, 0xEF, 0x65], true).is_err());
    assert!(validate_single_au_annex_b(VideoCodecKind::H264, &[0, 0, 0, 1, 0x65, 0x88], true).is_err());
    assert!(validate_single_au_annex_b(
        VideoCodecKind::H264,
        &[0, 0, 0, 1, 0x09, 0x10, 0, 0, 0, 1, 0x41, 0x9A, 0, 0, 0, 1, 0x09, 0x10, 0, 0, 0, 1, 0x41, 0x9A],
        false
    ).is_err());

    if probe_nvenc_driver_version().is_none() {
        return;
    }
    let Some(dev) = create_nvidia_d3d11_device() else {
        return;
    };

    let (w, h, fps) = (1920u32, 1080u32, 60u32);
    let gpu = GpuConverter::new_bt709(w, h, w, h, Some(&dev)).unwrap();
    let tex = make_solid_bgra_tex(&dev, w, h, 80, 140, 200);
    let nv12 = gpu.render_bgra_texture_to_nv12_surface(&tex, None).unwrap();
    let opts = NvencEncoderOptions {
        codec: VideoCodecKind::Hevc,
        width: w,
        height: h,
        max_width: 2560,
        max_height: 1440,
        fps,
        bitrate_kbps: 20_000,
        chroma: NvencChromaMode::Yuv420,
        full_range_bt709: false,
        enable_intra_refresh: false,
        enable_spatial_aq: true,
    };

    // 预热消除首次驱动句柄缓存波动
    {
        let mut warm = OptIn4StripController::new_on_d3d11(&dev, opts, true).unwrap();
        let _ = warm.encode_d3d11_texture(&nv12, true).unwrap();
    }

    let handles_before = current_process_handle_count();
    {
        let mut ctrl = OptIn4StripController::new_on_d3d11(&dev, opts, true).unwrap();
        assert!(ctrl.is_4strip_active());
        let mut total_pkts = 0usize;
        for f in 0..12u64 {
            match ctrl.submit_d3d11_async(&nv12, f == 0, f + 1).unwrap() {
                AsyncSubmitOutcome::Pending { reaped, .. } => {
                    if let Some((_, pkts)) = reaped {
                        for p in &pkts {
                            let slices = validate_single_au_annex_b(VideoCodecKind::Hevc, &p.data, p.keyframe).unwrap();
                            assert_eq!(slices, 4);
                        }
                        total_pkts += pkts.len();
                    }
                }
                AsyncSubmitOutcome::Immediate(pkts) => {
                    for p in &pkts {
                        let slices = validate_single_au_annex_b(VideoCodecKind::Hevc, &p.data, p.keyframe).unwrap();
                        assert_eq!(slices, 4);
                    }
                    total_pkts += pkts.len();
                }
                AsyncSubmitOutcome::NeedMoreInput => {}
            }
        }
        let drained = ctrl.drain_async_outputs().unwrap();
        for (_, pkts) in &drained {
            for p in pkts {
                let slices = validate_single_au_annex_b(VideoCodecKind::Hevc, &p.data, p.keyframe).unwrap();
                assert_eq!(slices, 4);
            }
            total_pkts += pkts.len();
        }
        assert_eq!(total_pkts, 12);

        // 注入热重配分辨率异常 -> 安全卸载并保持合法状态继续编码
        ctrl.inject_fault_for_test(OptIn4StripFaultStage::Reconfigure);
        assert!(ctrl.reconfigure_resolution(2560, 1440, 24_000, 3, 15));
        assert!(ctrl.is_fallen_back());
        assert!(!ctrl.is_4strip_active());
        assert_eq!(ctrl.active_slice_config(), (3, 4));
    }
    let handles_after = current_process_handle_count();
    assert_eq!(
        handles_after, handles_before,
        "OptIn4StripController must leak 0 Win32 handles (before={handles_before}, after={handles_after})"
    );
}
