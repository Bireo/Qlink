//! Stage 3 End-to-End Qlink Pipeline Quality & Zero-B-Frame Gate.
//!
//! Drives real synthetic 1080p desktop text/table/video frames (`results/baselines/test_content/`)
//! through Qlink's actual `GpuConverter (BT.709 Studio)` + `open_best_video_encoder_phase3b`
//! (`EncoderContentHint::OfficeText` / `Motion`, `set_rate_and_qp`) and measures:
//!   1. Strict `B-frame == 0` invariant via `ffprobe`.
//!   2. Real Qlink end-to-end VMAF & SSIM (All / Y / U / V) via `scripts/perf/eval_quality.py`.
//!   3. Stage 3 exit gate: Text & Table scenarios `VMAF P50 >= 90.0`.

#![cfg(windows)]

use qlink_win_codec::codec::{
    open_best_video_encoder_phase3b, EncoderContentHint, VideoCodecKind,
};
use qlink_win_codec::gpu_convert::{ColorSpaceMode, GpuConverter};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use windows::Win32::Graphics::Direct3D::*;
use windows::Win32::Graphics::Direct3D11::*;
use windows::Win32::Graphics::Dxgi::*;

fn repo_root() -> PathBuf {
    let manifest_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    manifest_dir
        .parent()
        .and_then(|p| p.parent())
        .unwrap_or(&manifest_dir)
        .to_path_buf()
}

fn create_hw_d3d11_device() -> Option<(ID3D11Device, String)> {
    unsafe {
        let factory: IDXGIFactory1 = CreateDXGIFactory1().ok()?;
        let mut fallback: Option<(ID3D11Device, String)> = None;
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
            let name = String::from_utf16_lossy(
                &desc.Description[..desc
                    .Description
                    .iter()
                    .position(|&c| c == 0)
                    .unwrap_or(desc.Description.len())],
            );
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
                    // Prefer NVIDIA adapter so native NVENC ULL is exercised when present.
                    if desc.VendorId == 0x10DE {
                        return Some((d, name));
                    }
                    if fallback.is_none() {
                        fallback = Some((d, name));
                    }
                }
            }
        }
        fallback
    }
}

fn decode_mp4_to_bgra_frames(mp4: &Path, w: u32, h: u32, max_frames: usize) -> Option<Vec<Vec<u8>>> {
    let out = Command::new("ffmpeg")
        .args([
            "-hide_banner",
            "-loglevel",
            "error",
            "-i",
            mp4.to_str()?,
            "-frames:v",
            &max_frames.to_string(),
            "-pix_fmt",
            "bgra",
            "-f",
            "rawvideo",
            "-",
        ])
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .output()
        .ok()?;
    if !out.status.success() {
        return None;
    }
    let frame_bytes = (w as usize) * (h as usize) * 4;
    if frame_bytes == 0 || out.stdout.len() < frame_bytes {
        return None;
    }
    let count = (out.stdout.len() / frame_bytes).min(max_frames);
    let mut frames = Vec::with_capacity(count);
    for i in 0..count {
        frames.push(out.stdout[i * frame_bytes..(i + 1) * frame_bytes].to_vec());
    }
    Some(frames)
}

fn count_b_frames(media_path: &Path) -> Option<(usize, usize)> {
    let out = Command::new("ffprobe")
        .args([
            "-v",
            "error",
            "-select_streams",
            "v:0",
            "-show_entries",
            "frame=pict_type",
            "-of",
            "csv=p=0",
            media_path.to_str()?,
        ])
        .output()
        .ok()?;
    if !out.status.success() {
        return None;
    }
    let stdout = String::from_utf8_lossy(&out.stdout);
    let mut total = 0usize;
    let mut b_cnt = 0usize;
    for line in stdout.lines() {
        let t = line.trim();
        if t.is_empty() {
            continue;
        }
        total += 1;
        if t == "B" {
            b_cnt += 1;
        }
    }
    Some((total, b_cnt))
}

#[test]
fn stage3_qlink_pipeline_text_quality_vmaf_ge_90_and_zero_b_frames() {
    let root = repo_root();
    let content_dir = root.join("results").join("baselines").join("test_content");
    let eval_py = root.join("scripts").join("perf").join("eval_quality.py");
    if !content_dir.exists() || !eval_py.exists() {
        eprintln!("[SKIP] test_content or eval_quality.py not present");
        return;
    }
    let Some((dev, gpu_name)) = create_hw_d3d11_device() else {
        eprintln!("[SKIP] no D3D11 hardware GPU available");
        return;
    };

    let tmp_dir = std::env::temp_dir().join("qlink_stage3_quality_gate");
    let _ = std::fs::create_dir_all(&tmp_dir);

    let cases = [
        ("C1_TEXT_12M_H265", "C1_TEXT_1920x1080_60fps.mp4", VideoCodecKind::Hevc, 12_000u32, 10u32, 26u32, EncoderContentHint::OfficeText, true, 90.0f64),
        ("C1_TEXT_2M_H265",  "C1_TEXT_1920x1080_60fps.mp4", VideoCodecKind::Hevc,  2_000u32, 12u32, 30u32, EncoderContentHint::OfficeText, false, 90.0f64),
        ("C2_TABLE_12M_H264","C2_TABLE_1920x1080_60fps.mp4", VideoCodecKind::H264, 12_000u32, 10u32, 26u32, EncoderContentHint::OfficeText, true, 90.0f64),
        ("C4_VIDEO_8M_H265", "C4_VIDEO_1920x1080_60fps.mp4", VideoCodecKind::Hevc,  8_000u32, 14u32, 34u32, EncoderContentHint::Motion, false, 80.0f64),
    ];

    let (w, h, fps, n_frames) = (1920u32, 1080u32, 60u32, 60usize);
    let gpu_conv = GpuConverter::new_with_colorspace(w, h, w, h, Some(&dev), ColorSpaceMode::Bt709Studio)
        .expect("GpuConverter BT.709 Studio");

    for (tag, filename, codec, kbps, min_qp, max_qp, hint, is_lan, vmaf_gate) in cases {
        let ref_mp4 = content_dir.join(filename);
        let Some(frames) = decode_mp4_to_bgra_frames(&ref_mp4, w, h, n_frames) else {
            eprintln!("[SKIP] failed to decode {filename} with ffmpeg");
            return;
        };
        let (mut enc, applied_fps) = open_best_video_encoder_phase3b(
            codec,
            w,
            h,
            fps,
            kbps,
            true,
            Some(&dev),
            true,
            false,
            false,
            false,
        )
        .expect("open_best_video_encoder_phase3b");
        enc.set_content_hint(hint);
        let _ = enc.set_rate_and_qp(kbps, min_qp, max_qp, applied_fps, !is_lan);

        let mut bitstream = Vec::with_capacity(2 * 1024 * 1024);
        let mut nv12_buf = Vec::new();
        for (i, bgra) in frames.iter().enumerate() {
            let pkts = if enc.is_zero_copy() {
                gpu_conv
                    .upload_desktop_bgra(bgra, (w * 4) as usize)
                    .expect("upload_desktop_bgra");
                let nv12_tex = gpu_conv
                    .render_desktop_to_nv12_surface(None)
                    .expect("render_desktop_to_nv12_surface");
                enc.encode_d3d11_texture(&nv12_tex, i == 0)
                    .expect("encode_d3d11_texture")
            } else {
                gpu_conv
                    .convert(bgra, (w * 4) as usize, &mut nv12_buf)
                    .expect("gpu_conv readback");
                enc.encode_nv12_buffer(&nv12_buf, i == 0)
                    .expect("encode_nv12_buffer")
            };
            for p in pkts {
                bitstream.extend_from_slice(&p.data);
            }
        }
        assert!(!bitstream.is_empty(), "{tag}: encoder emitted 0 bytes");

        let ext = match enc.codec() {
            VideoCodecKind::Hevc => "h265",
            VideoCodecKind::Av1 => "ivf",
            VideoCodecKind::H264 => "h264",
        };
        let raw_path = tmp_dir.join(format!("{tag}.{ext}"));
        let dist_mp4 = tmp_dir.join(format!("{tag}.mp4"));
        let ref_clip = tmp_dir.join(format!("{tag}_ref.mp4"));
        let qual_json = tmp_dir.join(format!("{tag}_qual.json"));
        std::fs::write(&raw_path, &bitstream).unwrap();

        let mux = Command::new("ffmpeg")
            .args([
                "-y",
                "-hide_banner",
                "-loglevel",
                "error",
                "-r",
                &fps.to_string(),
                "-i",
                raw_path.to_str().unwrap(),
                "-c:v",
                "copy",
                dist_mp4.to_str().unwrap(),
            ])
            .status()
            .expect("ffmpeg mux");
        assert!(mux.success(), "{tag}: ffmpeg mux failed");

        let (total_frames, b_frames) = count_b_frames(&dist_mp4).expect("ffprobe pict_type");
        assert!(total_frames >= 30, "{tag}: too few decoded frames ({total_frames})");
        assert_eq!(b_frames, 0, "{tag}: Stage 3 MUST disable B-frames (found {b_frames})");

        let trim = Command::new("ffmpeg")
            .args([
                "-y",
                "-hide_banner",
                "-loglevel",
                "error",
                "-i",
                ref_mp4.to_str().unwrap(),
                "-frames:v",
                &total_frames.to_string(),
                "-c:v",
                "copy",
                ref_clip.to_str().unwrap(),
            ])
            .status()
            .expect("ffmpeg trim ref");
        assert!(trim.success(), "{tag}: ffmpeg trim ref failed");

        let eval = Command::new("python")
            .args([
                eval_py.to_str().unwrap(),
                "--ref",
                ref_clip.to_str().unwrap(),
                "--dist",
                dist_mp4.to_str().unwrap(),
                "--out",
                qual_json.to_str().unwrap(),
            ])
            .output()
            .expect("eval_quality.py");
        assert!(
            eval.status.success(),
            "{tag}: eval_quality.py failed: {}",
            String::from_utf8_lossy(&eval.stderr)
        );
        let raw_json = std::fs::read_to_string(&qual_json).unwrap();
        let extract_metric = |section: &str, key: &str| -> f64 {
            let sec_pat = format!("\"{section}\"");
            let Some(pos) = raw_json.find(&sec_pat) else { return 0.0 };
            let rest = &raw_json[pos..];
            let key_pat = format!("\"{key}\"");
            let Some(kpos) = rest.find(&key_pat) else { return 0.0 };
            let after = &rest[kpos + key_pat.len()..];
            let after_colon = after.split_once(':').map(|(_, r)| r).unwrap_or("");
            let num_str: String = after_colon
                .trim_start()
                .chars()
                .take_while(|c| c.is_ascii_digit() || *c == '.' || *c == '-')
                .collect();
            num_str.parse::<f64>().unwrap_or(0.0)
        };
        let vmaf_p50 = extract_metric("vmaf", "p50");
        let vmaf_mean = extract_metric("vmaf", "mean");
        let ssim_p50 = extract_metric("ssim_all", "p50");
        let ssim_u = extract_metric("ssim_u", "p50");
        let ssim_v = extract_metric("ssim_v", "p50");
        println!(
            "[STAGE3 GATE] {tag} | gpu={gpu_name} | enc={} | frames={total_frames} b_frames={b_frames} | VMAF P50={vmaf_p50:.2} Mean={vmaf_mean:.2} | SSIM All={ssim_p50:.4} U={ssim_u:.4} V={ssim_v:.4}",
            enc.name()
        );
        assert!(
            vmaf_p50 >= vmaf_gate,
            "{tag}: VMAF P50 {vmaf_p50:.2} < gate {vmaf_gate:.1}"
        );
    }
    let _ = std::fs::remove_dir_all(&tmp_dir);
}
