//! Ultra-High-Pressure Red-Team Hardware & Media Pipeline Stress Suite.
//!
//! Measures REAL hardware GPU VideoProcessor conversion, REAL Media Foundation H.264 hardware
//! encoding (1080p/2K @ 60/120fps), REAL runtime bitrate responsiveness, REAL DXVA GPU decoding
//! with BGRA buffer recycling, and adversarial WAN FEC/jitter resilience.

#![cfg(windows)]

use qlink_media::fec::{encode_frame, FecDecoder, FrameMeta};
use qlink_win_codec::gpu_convert::GpuConverter;
use qlink_win_codec::mf_h264::{MfH264Decoder, MfH264Encoder};
use std::time::{Duration, Instant};

fn fill_realistic_desktop_frame(buf: &mut [u8], w: u32, h: u32, frame_idx: u32) {
    // Realistic moving 1080p/2K desktop: soft gradient wallpaper + scrolling text-like window + moving bars
    let w_us = w as usize;
    let h_us = h as usize;
    let win_x = ((frame_idx as usize * 13) % (w_us.saturating_sub(640).max(1))) as usize;
    let win_y = ((frame_idx as usize * 7) % (h_us.saturating_sub(420).max(1))) as usize;
    let scroll = (frame_idx as usize * 5) % 40;
    for y in 0..h_us {
        let row = &mut buf[y * w_us * 4..(y + 1) * w_us * 4];
        let in_win_y = y >= win_y && y < win_y + 400;
        let text_band = ((y + scroll) % 16) < 4;
        let bg_b = (30 + (y * 120 / h_us)) as u8;
        let bg_g = (24 + (y * 60 / h_us)) as u8;
        for x in 0..w_us {
            let off = x * 4;
            if in_win_y && x >= win_x && x < win_x + 620 {
                let lx = x - win_x;
                let is_text = text_band && lx > 20 && lx < 580 && ((lx + (y * 3)) % 9) < 4;
                let v = if is_text { 235u8 } else { 32u8 };
                row[off] = v;
                row[off + 1] = v;
                row[off + 2] = if is_text { 245 } else { 38 };
                row[off + 3] = 255;
            } else {
                row[off] = bg_b;
                row[off + 1] = bg_g;
                row[off + 2] = 20 + ((x * 40 / w_us) as u8);
                row[off + 3] = 255;
            }
        }
    }
}

fn fill_high_entropy_frame(buf: &mut [u8], w: u32, h: u32, frame_idx: u32) {
    fill_realistic_desktop_frame(buf, w, h, frame_idx);
}

fn percentile_ms(samples: &mut [f64], p: f64) -> f64 {
    if samples.is_empty() {
        return 0.0;
    }
    samples.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
    let idx = ((samples.len() as f64 - 1.0) * p).round() as usize;
    samples[idx.min(samples.len() - 1)]
}

#[test]
fn red_team_stress_real_gpu_encode_decode_fps_and_live_bitrate_switch() {
    for &(w, h, fps) in &[(1920u32, 1080u32, 60u32), (1920, 1080, 120), (2560, 1440, 60)] {
        let gpu = GpuConverter::new(w, h, w, h, None)
            .expect("GpuConverter must initialize on D3D11 hardware");
        let mut enc = MfH264Encoder::new_with_device(w, h, fps, 16_000, true, Some(gpu.device()))
            .expect("H.264 encoder must initialize");
        let mut dec = MfH264Decoder::new().expect("H.264 decoder must initialize");

        let mut bgra = vec![0u8; (w as usize) * (h as usize) * 4];
        let mut nv12_rb = Vec::new();
        let mut recycle_bgra: Option<Vec<u8>> = Some(Vec::with_capacity(bgra.len()));
        let mut enc_ms = Vec::with_capacity(90);
        let mut dec_ms = Vec::with_capacity(90);
        let mut total_bytes = 0usize;
        let mut total_pkts = 0usize;
        let mut decoded_cnt = 0usize;
        let mut upload_ms = Vec::with_capacity(90);

        let loop_t0 = Instant::now();
        for i in 0..90u32 {
            fill_high_entropy_frame(&mut bgra, w, h, i);
            let t_up = Instant::now();
            gpu.upload_desktop_bgra(&bgra, (w as usize) * 4).unwrap();
            let nv12_tex = gpu.render_desktop_to_nv12_surface(None).unwrap();
            upload_ms.push(t_up.elapsed().as_secs_f64() * 1000.0);

            let t_enc = Instant::now();
            let pkts = if enc.d3d11_zero_copy {
                enc.encode_d3d11_texture(&nv12_tex, i == 0).unwrap()
            } else {
                gpu.readback_nv12_surface(&nv12_tex, &mut nv12_rb).unwrap();
                enc.encode_nv12_buffer(&nv12_rb, i == 0).unwrap()
            };
            enc_ms.push(t_enc.elapsed().as_secs_f64() * 1000.0);

            for pkt in pkts {
                total_bytes += pkt.data.len();
                total_pkts += 1;
                let t_dec = Instant::now();
                let pics = dec
                    .decode_annex_b_with_recycle(&pkt.data, i * (90_000 / fps), &mut recycle_bgra)
                    .unwrap();
                dec_ms.push(t_dec.elapsed().as_secs_f64() * 1000.0);
                for pic in pics {
                    decoded_cnt += 1;
                    recycle_bgra = Some(pic.bgra);
                }
            }
        }
        let elapsed = loop_t0.elapsed().as_secs_f64();
        let p50_up = percentile_ms(&mut upload_ms, 0.50);
        let p50_enc = percentile_ms(&mut enc_ms, 0.50);
        let p95_enc = percentile_ms(&mut enc_ms, 0.95);
        let p50_dec = percentile_ms(&mut dec_ms, 0.50);
        let p95_dec = percentile_ms(&mut dec_ms, 0.95);
        let actual_mbps = (total_bytes as f64 * 8.0) / (90.0 / fps as f64) / 1_000_000.0;
        let max_pipe_fps = 1000.0 / (p50_enc + p50_dec).max(0.1);
        eprintln!(
            "[STRESS {w}x{h}@{fps}fps] enc='{}' hw={} zc={} | dec='{}' dxva={} | up_p50={p50_up:.2}ms enc_p50={p50_enc:.2}ms enc_p95={p95_enc:.2}ms | dec_p50={p50_dec:.2}ms dec_p95={p95_dec:.2}ms | pkts={total_pkts} dec={decoded_cnt} mbps={actual_mbps:.2} pipe_cap={max_pipe_fps:.0}fps wall={elapsed:.2}s",
            enc.name, enc.is_hardware, enc.d3d11_zero_copy, dec.name, dec.is_hardware
        );
        assert!(total_pkts >= 80, "encoder must emit >=80/90 frames at {w}x{h}@{fps}");
        assert!(decoded_cnt >= 75, "decoder must decode >=75/90 frames at {w}x{h}@{fps}");
    }

    // CRITICAL RED-TEAM CHECK: Does runtime `set_bitrate_kbps` ACTUALLY change real encoded Mbps
    // on this machine's hardware GPU MFT without rebuilding the encoder?!
    let (w, h, fps) = (1920u32, 1080u32, 60u32);
    let gpu = GpuConverter::new(w, h, w, h, None).unwrap();
    let mut enc = MfH264Encoder::new_with_device(w, h, fps, 16_000, true, Some(gpu.device())).unwrap();
    let mut bgra = vec![0u8; (w as usize) * (h as usize) * 4];
    let mut nv12_rb = Vec::new();

    let mut measure_phase = |enc: &mut MfH264Encoder, target_kbps: u32, start_i: u32| -> (bool, f64) {
        let accepted = enc.set_bitrate_kbps(target_kbps);
        let mut bytes = 0usize;
        let mut count = 0usize;
        for i in 0..90u32 {
            fill_high_entropy_frame(&mut bgra, w, h, start_i + i);
            gpu.upload_desktop_bgra(&bgra, (w as usize) * 4).unwrap();
            let tex = gpu.render_desktop_to_nv12_surface(None).unwrap();
            let pkts = if enc.d3d11_zero_copy {
                enc.encode_d3d11_texture(&tex, i == 0).unwrap()
            } else {
                gpu.readback_nv12_surface(&tex, &mut nv12_rb).unwrap();
                enc.encode_nv12_buffer(&nv12_rb, i == 0).unwrap()
            };
            for p in pkts {
                // Skip first 15 warmup frames to measure steady-state rate control
                if i >= 15 {
                    bytes += p.data.len();
                    count += 1;
                }
            }
        }
        let secs = (count.max(1) as f64) / (fps as f64);
        let mbps = (bytes as f64 * 8.0) / secs / 1_000_000.0;
        (accepted, mbps)
    };

    let (acc_low, mbps_low) = measure_phase(&mut enc, 4_000, 0);
    let (acc_high, mbps_high) = measure_phase(&mut enc, 24_000, 100);
    eprintln!(
        "[RED-TEAM BITRATE CHECK (ICodecAPI only)] enc='{}' hw={} | set(4Mbps) accepted={acc_low} actual={mbps_low:.2}Mbps | set(24Mbps) accepted={acc_high} actual={mbps_high:.2}Mbps | ratio={:.2}x",
        enc.name,
        enc.is_hardware,
        mbps_high / mbps_low.max(0.01)
    );

    // Now verify smooth GPU encoder rebuild (our Host fix when user switches Smooth/HD/Original
    // or Governor adjusts >=25%!) truly delivers real bitrate separation on NVIDIA/AMD/Intel MFTs!
    let t_reb_low = Instant::now();
    let mut enc_low = MfH264Encoder::new_with_device_opts(w, h, fps, 4_000, true, Some(gpu.device()), false).unwrap();
    let reb_low_ms = t_reb_low.elapsed().as_secs_f64() * 1000.0;
    let (_, rebuilt_low_mbps) = measure_phase(&mut enc_low, 4_000, 200);

    let t_reb_high = Instant::now();
    let mut enc_high = MfH264Encoder::new_with_device_opts(w, h, fps, 24_000, true, Some(gpu.device()), false).unwrap();
    let reb_high_ms = t_reb_high.elapsed().as_secs_f64() * 1000.0;
    let (_, rebuilt_high_mbps) = measure_phase(&mut enc_high, 24_000, 300);
    let rebuilt_ratio = rebuilt_high_mbps / rebuilt_low_mbps.max(0.01);
    eprintln!(
        "[RED-TEAM BITRATE REBUILD VERIFY] rebuild_ms=({reb_low_ms:.1}ms, {reb_high_ms:.1}ms) | 4Mbps actual={rebuilt_low_mbps:.2}Mbps | 24Mbps actual={rebuilt_high_mbps:.2}Mbps | ratio={rebuilt_ratio:.2}x"
    );
    assert!(
        rebuilt_ratio >= 1.8 && rebuilt_low_mbps < rebuilt_high_mbps,
        "rebuilt encoder MUST deliver real bitrate separation (>=1.8x between 4Mbps and 24Mbps on desktop content), got {rebuilt_ratio:.2}x ({rebuilt_low_mbps:.2} vs {rebuilt_high_mbps:.2} Mbps)"
    );
}

#[test]
fn red_team_stress_wan_jitter_and_loss_300_frames_zero_idr_collapse() {
    // Simulate 300 frames (5s @ 60fps) on a noisy cross-network P2P link:
    // - 80ms RTT (adaptive reorder grace = 20ms)
    // - 3% random packet loss (covered by 18% RS-FEC)
    // - 14..18ms out-of-order jitter on every 10th P-frame (previously MURDERED the stream at 12ms!)
    let mut dec = FecDecoder::new();
    dec.set_rtt_ms(80.0);

    let t0 = Instant::now();
    let mut delivered = 0u32;
    let mut idr_requests = 0u32;
    let mut delayed_shards: Vec<(Instant, bytes::Bytes)> = Vec::new();
    let mut rng: u64 = 0xDEADBEEF_CAFEBABE;
    let mut next_rand = || -> u64 {
        rng ^= rng << 13;
        rng ^= rng >> 7;
        rng ^= rng << 17;
        rng
    };

    for fid in 1..=300u32 {
        let now = t0 + Duration::from_micros(u64::from(fid) * 16_667);
        let is_kf = fid == 1 || fid % 120 == 0;
        let frame_size = if is_kf { 90_000 } else { 18_000 };
        let payload = vec![(fid & 0xFF) as u8; frame_size];
        let shards = encode_frame(
            &payload,
            FrameMeta {
                codec: 1,
                display_index: 0,
                frame_id: fid,
                rtp_ts_90k: fid * 1500,
                keyframe: is_kf,
                new_frame: true,
            },
            0.20,
        )
        .unwrap();

        // Drain any jitter-delayed shards whose arrival time has come
        let mut still_waiting = Vec::new();
        for (at, sh) in delayed_shards.drain(..) {
            if at <= now {
                let out = dec.push_datagram(sh, at);
                delivered += out.completed.len() as u32;
                if out.need_idr {
                    idr_requests += 1;
                }
            } else {
                still_waiting.push((at, sh));
            }
        }
        delayed_shards = still_waiting;

        for (sidx, sh) in shards.into_iter().enumerate() {
            // 3% random packet drop
            if (next_rand() % 100) < 3 {
                continue;
            }
            // Delay last 2 shards of every 10th P-frame by 16ms (WAN reordering)
            if !is_kf && fid % 10 == 0 && sidx >= 15 {
                delayed_shards.push((now + Duration::from_millis(16), sh));
                continue;
            }
            let out = dec.push_datagram(sh, now);
            delivered += out.completed.len() as u32;
            if out.need_idr {
                idr_requests += 1;
            }
        }
        let exp = dec.expire(now);
        delivered += exp.completed.len() as u32;
        if exp.need_idr {
            idr_requests += 1;
        }
    }
    // Drain final delayed shards
    let end_t = t0 + Duration::from_millis(6000);
    for (at, sh) in delayed_shards {
        let out = dec.push_datagram(sh, at);
        delivered += out.completed.len() as u32;
    }
    let exp = dec.expire(end_t);
    delivered += exp.completed.len() as u32;

    eprintln!(
        "[STRESS WAN 80ms RTT + 3% loss + 16ms jitter] delivered={delivered}/300 ({:.1}%) idr_requests={idr_requests}",
        delivered as f64 * 100.0 / 300.0
    );
    assert!(
        delivered >= 285,
        "WAN 3% loss + 16ms jitter should deliver >=285/300 frames, got {delivered}"
    );
    assert_eq!(
        idr_requests, 0,
        "WAN 3% loss + 16ms jitter with 20% FEC + 20ms adaptive grace must trigger 0 IDR storms, got {idr_requests}"
    );
}

#[cfg(windows)]
#[test]
fn red_team_explosion_zero_copy_2k144_4k60_and_live_resolution_churn() {
    use qlink_win_codec::gpu_convert::GpuConverter;
    use qlink_win_codec::mf_h264::{
        create_shared_video_d3d11_device, DecodedOutput, MfH264Decoder, MfH264Encoder,
    };
    use std::collections::HashSet;

    let shared = create_shared_video_d3d11_device().expect("shared D3D11 device");
    let mut dec_zc = MfH264Decoder::new_with_d3d11(Some(&shared)).expect("shared DXVA decoder");
    assert!(dec_zc.is_hardware, "DXVA hardware decoder required for zero-copy");

    // 1. Head-to-head real silicon benchmark: 1080p@144, 2K@144, 4K@60 (Zero-Copy VRAM vs CPU Readback)
    for (label, w, h, fps, kbps, count) in [
        ("1080p@144", 1920u32, 1080u32, 144u32, 20_000u32, 90u32),
        ("2K@144", 2560u32, 1440u32, 144u32, 28_000u32, 90u32),
        ("4K@60", 3840u32, 2160u32, 60u32, 36_000u32, 50u32),
    ] {
        let conv = GpuConverter::new(w, h, w, h, None).expect("GpuConverter");
        let mut enc = match MfH264Encoder::new_with_device_opts(
            w,
            h,
            fps,
            kbps,
            true,
            Some(conv.device()),
            false,
        ) {
            Ok(e) => e,
            Err(_) => MfH264Encoder::new_with_device_opts(
                w,
                h,
                fps.min(60),
                kbps,
                true,
                Some(conv.device()),
                false,
            )
            .expect("HW encoder fallback fps"),
        };
        let mut bgra = vec![0u8; (w * h * 4) as usize];
        fill_realistic_desktop_frame(&mut bgra, w, h, 0);
        conv.upload_desktop_bgra(&bgra, (w * 4) as usize).unwrap();

        // Pre-encode Annex-B frames so we measure PURE decoder ceiling cleanly
        let mut bitstreams: Vec<Vec<u8>> = Vec::with_capacity(count as usize);
        let mut enc_ms = Vec::with_capacity(count as usize);
        for i in 0..count {
            let t0 = Instant::now();
            let nv12 = conv.render_desktop_to_nv12_surface(None).unwrap();
            let pkts = enc.encode_d3d11_texture(&nv12, i == 0 || i % 60 == 0).unwrap();
            if i >= 2 {
                enc_ms.push(t0.elapsed().as_secs_f64() * 1000.0);
            }
            for p in pkts {
                bitstreams.push(p.data);
            }
        }

        // Measure ZERO-COPY VRAM decode ceiling + ring-slot pointer reuse
        dec_zc.flush();
        let mut zc_ms = Vec::with_capacity(bitstreams.len());
        let mut ring_ptrs = HashSet::new();
        let mut recycle = None;
        for (i, bs) in bitstreams.iter().enumerate() {
            let t0 = Instant::now();
            let outs = dec_zc
                .decode_annex_b_zero_copy(bs, (i as u32) * (90_000 / fps), &mut recycle)
                .unwrap();
            let elapsed = t0.elapsed().as_secs_f64() * 1000.0;
            for o in outs {
                match o {
                    DecodedOutput::Gpu(s) => {
                        assert_eq!((s.width, s.height), (w, h));
                        ring_ptrs.insert(s.raw_ptr());
                    }
                    DecodedOutput::Cpu(_) => panic!("{label}: fell back to CPU during zero-copy stress!"),
                }
            }
            if i >= 4 {
                zc_ms.push(elapsed);
            }
        }

        // Measure legacy CPU-readback decode ceiling for direct before/after comparison
        let mut dec_cpu = MfH264Decoder::new().expect("legacy decoder");
        let mut cpu_ms = Vec::with_capacity(bitstreams.len());
        let mut recycle2 = None;
        for (i, bs) in bitstreams.iter().enumerate() {
            let t0 = Instant::now();
            let _ = dec_cpu
                .decode_annex_b_with_recycle(bs, (i as u32) * (90_000 / fps), &mut recycle2)
                .unwrap();
            if i >= 4 {
                cpu_ms.push(t0.elapsed().as_secs_f64() * 1000.0);
            }
        }

        let enc_p50 = percentile_ms(&mut enc_ms, 0.50);
        let zc_p50 = percentile_ms(&mut zc_ms, 0.50);
        let zc_p95 = percentile_ms(&mut zc_ms, 0.95);
        let cpu_p50 = percentile_ms(&mut cpu_ms, 0.50);
        let speedup = cpu_p50 / zc_p50.max(0.01);
        eprintln!(
            "[EXPLOSION {label}] enc='{}' enc_fps={} pkts={}/{} enc_p50={enc_p50:.2}ms | dec_ZERO_COPY(n={}) p50={zc_p50:.2}ms p95={zc_p95:.2}ms ({:.0}fps) vs dec_CPU_READBACK p50={cpu_p50:.2}ms ({:.0}fps) -> speedup={speedup:.2}x | vram_ring_slots={}",
            enc.name,
            enc.fps,
            bitstreams.len(),
            count,
            zc_ms.len(),
            1000.0 / zc_p50.max(0.05),
            1000.0 / cpu_p50.max(0.05),
            ring_ptrs.len()
        );
        assert!(ring_ptrs.len() <= 3, "{label}: ring buffer leaked textures: {}", ring_ptrs.len());
        assert!(
            bitstreams.len() >= (count as usize / 2),
            "{label}: encoder '{}' dropped too many frames: only {}/{} packets emitted!",
            enc.name,
            bitstreams.len(),
            count
        );
        assert!(
            zc_p50 < cpu_p50,
            "{label}: zero-copy decode ({zc_p50:.2}ms) MUST be faster than CPU readback ({cpu_p50:.2}ms)"
        );
        if label == "2K@144" {
            assert!(
                zc_p50 < 6.8,
                "2K@144 zero-copy decode p50 must clear 144 FPS (<6.8ms), got {zc_p50:.2}ms"
            );
        }
    }

    // 2. Explosive live resolution churn (100% -> 85% -> 75% -> 50% -> 100%) on the SAME zero-copy decoder!
    let ladder = [
        (2560u32, 1440u32),
        (2176u32, 1224u32),
        (1920u32, 1080u32),
        (1280u32, 720u32),
        (2560u32, 1440u32),
    ];
    let mut recycle = None;
    for (step, &(rw, rh)) in ladder.iter().enumerate() {
        let conv = GpuConverter::new(rw, rh, rw, rh, None).unwrap();
        let mut enc =
            MfH264Encoder::new_with_device(rw, rh, 60, 12_000, true, Some(conv.device())).unwrap();
        let mut bgra = vec![0u8; (rw * rh * 4) as usize];
        fill_realistic_desktop_frame(&mut bgra, rw, rh, step as u32);
        conv.upload_desktop_bgra(&bgra, (rw * 4) as usize).unwrap();
        let mut matched = 0u32;
        for f in 0..8u32 {
            let nv12 = conv.render_desktop_to_nv12_surface(None).unwrap();
            let pkts = enc.encode_d3d11_texture(&nv12, f == 0).unwrap();
            for p in pkts {
                let outs = dec_zc
                    .decode_annex_b_zero_copy(&p.data, (step as u32 * 20 + f) * 1500, &mut recycle)
                    .unwrap();
                for o in outs {
                    if o.dimensions() == (rw, rh) {
                        matched += 1;
                    }
                }
            }
        }
        eprintln!("[EXPLOSION RESIZE STEP {}/{}] target={rw}x{rh} matched_gpu_frames={matched}", step + 1, ladder.len());
        assert!(matched >= 5, "live resize step {rw}x{rh} failed to converge cleanly (matched={matched})");
    }
}

#[test]
fn red_team_explosion_apocalyptic_wan_torture_600_frames() {
    // Torture 1: 120ms RTT + 5% random loss + 25ms jitter (300 frames @ 28% FEC) -> must survive with >=95% delivery
    // Torture 2: 150ms RTT + 10% loss + 3-packet burst loss + 35ms jitter (300 frames @ 35% FEC) -> must NOT lock up & recover cleanly
    for (name, rtt_ms, loss_pct, jitter_ms, fec_ratio, burst_every, min_delivery) in [
        ("WAN-HARSH (120ms RTT, 5% loss, 25ms jitter)", 120.0f64, 5u64, 25u64, 0.28f32, 0u64, 285u32),
        ("WAN-APOCALYPSE (150ms RTT, 10% loss + bursts, 35ms jitter)", 150.0f64, 10u64, 35u64, 0.35f32, 120u64, 110u32),
    ] {
        let mut dec = FecDecoder::new();
        dec.set_rtt_ms(rtt_ms);
        let t0 = Instant::now();
        let frame_interval = Duration::from_micros(16_667);
        let mut rng: u64 = 0xDEAD_BEEF_CAFE_BABE;
        let mut next_rand = || {
            rng = rng.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
            rng >> 33
        };
        let mut delivered = 0u32;
        let mut idr_requests = 0u32;
        let mut idrs_sent = 0u32;
        let mut fec_recovered = 0u32;
        let mut delayed: Vec<(Instant, bytes::Bytes)> = Vec::new();
        let mut shard_seq = 0u64;
        // Simulate real Host responding to Viewer `RequestIdr` after 1 RTT (with 180ms cooldown)
        let rtt_frames = ((rtt_ms / 16.67).ceil() as u32).max(2);
        let cooldown_frames = ((180.0_f64 / 16.67).ceil() as u32).max(rtt_frames);
        let mut scheduled_idr_fid: Option<u32> = None;
        let mut last_idr_req_fid: u32 = 0;

        for fid in 1..=300u32 {
            let is_kf = fid == 1
                || fid % 60 == 0
                || scheduled_idr_fid.is_some_and(|target| fid >= target);
            if is_kf {
                if scheduled_idr_fid.is_some_and(|target| fid >= target) {
                    scheduled_idr_fid = None;
                }
                idrs_sent += 1;
            }
            let payload_len = if is_kf { 60 * 1024 } else { 14 * 1024 };
            let payload = vec![(fid % 251) as u8; payload_len];
            let shards = encode_frame(
                &payload,
                FrameMeta {
                    codec: 2,
                    display_index: 0,
                    frame_id: fid,
                    rtp_ts_90k: fid * 1500,
                    keyframe: is_kf,
                    new_frame: true,
                },
                fec_ratio,
            )
            .unwrap();
            let send_t = t0 + frame_interval * fid;
            for sh in shards {
                shard_seq += 1;
                let in_burst = burst_every > 0 && (shard_seq % burst_every) < 3;
                if in_burst || (next_rand() % 100) < loss_pct {
                    continue;
                }
                let jitter = next_rand() % jitter_ms.max(1);
                delayed.push((send_t + Duration::from_millis(jitter), sh));
            }
            delayed.sort_by_key(|(at, _)| *at);
            let now = send_t + Duration::from_millis(jitter_ms / 2);
            let mut rest = Vec::new();
            let mut need_idr_this_tick = false;
            for (at, sh) in delayed.drain(..) {
                if at <= now {
                    let out = dec.push_datagram(sh, at);
                    delivered += out.completed.len() as u32;
                    fec_recovered += out.fec_recovered_shards;
                    need_idr_this_tick |= out.need_idr;
                } else {
                    rest.push((at, sh));
                }
            }
            delayed = rest;
            let exp = dec.expire(now);
            delivered += exp.completed.len() as u32;
            need_idr_this_tick |= exp.need_idr;
            if need_idr_this_tick && fid.saturating_sub(last_idr_req_fid) >= cooldown_frames {
                idr_requests += 1;
                last_idr_req_fid = fid;
                scheduled_idr_fid = Some(fid + rtt_frames);
            }
        }
        for (at, sh) in delayed {
            let out = dec.push_datagram(sh, at);
            delivered += out.completed.len() as u32;
            fec_recovered += out.fec_recovered_shards;
        }
        let exp = dec.expire(t0 + Duration::from_secs(10));
        delivered += exp.completed.len() as u32;
        eprintln!(
            "[EXPLOSION {name}] delivered={delivered}/300 ({:.1}%) fec_recovered_shards={fec_recovered} idr_requests={idr_requests} idrs_sent={idrs_sent}",
            delivered as f64 * 100.0 / 300.0
        );
        assert!(
            delivered >= min_delivery,
            "{name}: expected >={min_delivery}/300 frames delivered, got {delivered}"
        );
    }
}
