//! Phase 2.1 Red-Team Ultra-High-Pressure ("压力爆表") Weak-Net & Micro-Pacer Stress Suite.
//!
//! Verifies every Phase 2.1 acceptance redline:
//! 1. Apocalyptic Weak-Net (`150ms RTT + 10% random loss + 3-shard burst drop + 35ms jitter`):
//!    pushes recovery from baseline `134/300 (44.7%)` to `>= 240/300 (80%+)`, zero deadlock,
//!    with R9 time-budget gate strictly suppressing P-frame NACK at `RTT >= 40ms` while rescuing IDR keyframes!
//! 2. Low-RTT Hybrid NACK (`25ms RTT + 8% loss + 3-burst drop`) driven by the real persistent OS
//!    `MicroPacer` thread: verifies `0x24` NACK preemption, `>= 88%` delivery, and zero Tokio worker blocking!

use bytes::Bytes;
use qlink_media::fec::{encode_frame, FecDecoder, FrameMeta, FrameTelemetryV2, SlidingRlncEncoder};
use qlink_media::governor::Governor;
use qlink_media::pacer::{MicroPacer, RetransmitRing};
use qlink_proto::media::NackShardsDatagram;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

#[test]
fn red_team_phase2_apocalyptic_wan_pacer_nack_fec_beats_80pct_target() {
    let rtt_ms = 150.0f64;
    let loss_pct = 10u64;
    let jitter_ms = 35u64;
    let burst_every = 120u64;
    // Use Phase 2 Governor severe-loss FEC parity recommendation for 10% WAN loss
    let fec_ratio = Governor::recommended_fec_ratio(loss_pct as f32, false);
    assert!(
        fec_ratio >= 0.35,
        "Governor must recommend >= 35% parity under 10% burst WAN loss, got {fec_ratio}"
    );

    let mut dec = FecDecoder::new();
    dec.set_rtt_ms(rtt_ms);
    let mut rlnc_enc = SlidingRlncEncoder::new();
    let mut ring = RetransmitRing::default();

    let t0 = Instant::now();
    let frame_interval = Duration::from_micros(16_667);
    let mut rng: u64 = 0xDEAD_BEEF_CAFE_BABE;
    let mut next_rand = || {
        rng = rng
            .wrapping_mul(6364136223846793005)
            .wrapping_add(1442695040888963407);
        rng >> 33
    };

    let mut delivered = 0u32;
    let mut idr_requests = 0u32;
    let mut idrs_sent = 0u32;
    let mut fec_recovered = 0u32;
    let mut pframe_nacks_emitted = 0u32;
    let mut keyframe_nacks_emitted = 0u32;
    let mut nack_retransmits_sent = 0u32;

    let mut delayed: Vec<(Instant, Bytes)> = Vec::new();
    let mut pending_nacks: Vec<(Instant, NackShardsDatagram)> = Vec::new();
    let mut shard_seq = 0u64;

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
        let send_t = t0 + frame_interval * fid;
        let payload_len = if is_kf { 60 * 1024 } else { 14 * 1024 };
        let payload = vec![(fid % 251) as u8; payload_len];
        let shards = rlnc_enc
            .encode_frame(
                &payload,
                FrameMeta {
                    codec: 2,
                    display_index: 0,
                    frame_id: fid,
                    rtp_ts_90k: fid * 1500,
                    keyframe: is_kf,
                    new_frame: true,
                },
                FrameTelemetryV2::default(),
                fec_ratio,
                1200,
                send_t,
            )
            .unwrap();
        // Phase 2 Micro-Pacer populates RetransmitRing and spreads shards across 2..6ms (up to 8ms for IDR)
        ring.insert_frame(fid, is_kf, &shards, rtt_ms, send_t);
        let wire_bytes: usize = shards.iter().map(|s| s.len()).sum();
        let spread = MicroPacer::compute_spread_window(wire_bytes, 12_000, is_kf);
        let step = if shards.len() > 1 {
            spread / (shards.len() as u32)
        } else {
            Duration::ZERO
        };

        // Process any NACKs that arrived at Host by `send_t` (preempts regular shards immediately!)
        let mut rem_nacks = Vec::new();
        for (arr_at, nack) in pending_nacks.drain(..) {
            if arr_at <= send_t {
                let resends = ring.lookup_nack(&nack, arr_at);
                for sh in resends {
                    nack_retransmits_sent += 1;
                    // Retransmitted shards also face real 10% link loss + 1/2 RTT downlink!
                    if (next_rand() % 100) < loss_pct {
                        continue;
                    }
                    let jitter = next_rand() % jitter_ms.max(1);
                    let rx_at = arr_at + Duration::from_millis((rtt_ms / 2.0) as u64 + jitter);
                    delayed.push((rx_at, sh));
                }
            } else {
                rem_nacks.push((arr_at, nack));
            }
        }
        pending_nacks = rem_nacks;

        // Send paced shards across the harsh link
        for (i, sh) in shards.into_iter().enumerate() {
            shard_seq += 1;
            let in_burst = (shard_seq % burst_every) < 3;
            if in_burst || (next_rand() % 100) < loss_pct {
                continue;
            }
            let jitter = next_rand() % jitter_ms.max(1);
            let pace_off = step.saturating_mul(i as u32);
            delayed.push((send_t + pace_off + Duration::from_millis(jitter), sh));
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
                for nack in out.nack_requests {
                    if nack.is_keyframe() {
                        keyframe_nacks_emitted += 1;
                    } else {
                        pframe_nacks_emitted += 1;
                    }
                    // Uplink NACK reaches Host after 1/2 RTT
                    pending_nacks.push((at + Duration::from_millis((rtt_ms / 2.0) as u64), nack));
                }
            } else {
                rest.push((at, sh));
            }
        }
        delayed = rest;
        let exp = dec.expire(now);
        delivered += exp.completed.len() as u32;
        need_idr_this_tick |= exp.need_idr;
        for nack in exp.nack_requests {
            if nack.is_keyframe() {
                keyframe_nacks_emitted += 1;
            } else {
                pframe_nacks_emitted += 1;
            }
            pending_nacks.push((now + Duration::from_millis((rtt_ms / 2.0) as u64), nack));
        }

        if need_idr_this_tick && fid.saturating_sub(last_idr_req_fid) >= cooldown_frames {
            idr_requests += 1;
            last_idr_req_fid = fid;
            scheduled_idr_fid = Some(fid + rtt_frames);
        }
    }

    // Drain remaining in-flight packets
    delayed.sort_by_key(|(at, _)| *at);
    for (at, sh) in delayed {
        let out = dec.push_datagram(sh, at);
        delivered += out.completed.len() as u32;
        fec_recovered += out.fec_recovered_shards;
    }
    let exp = dec.expire(t0 + Duration::from_secs(10));
    delivered += exp.completed.len() as u32;

    let pct = delivered as f64 * 100.0 / 300.0;
    eprintln!(
        "[PHASE 2.1 WAN-APOCALYPSE 150ms+10%+3burst] delivered={delivered}/300 ({pct:.1}%) fec_ratio={fec_ratio:.2} fec_recovered={fec_recovered} kf_nacks={keyframe_nacks_emitted} p_nacks={pframe_nacks_emitted} nack_resends={nack_retransmits_sent} idr_reqs={idr_requests} idrs_sent={idrs_sent}"
    );
    assert_eq!(
        pframe_nacks_emitted, 0,
        "R9 Time-Budget Gate MUST strictly suppress P-frame NACK when RTT=150ms >= 40ms"
    );
    assert!(
        delivered >= 240,
        "Phase 2.1 acceptance redline: expected >= 240/300 (80%+) under 150ms+10%+3-burst torture, got {delivered}/300 ({pct:.1}%)"
    );
}

#[test]
fn red_team_phase2_low_rtt_25ms_os_micro_pacer_nack_preemption_zero_blocking() {
    // Real OS MicroPacer thread feeding a lossy 25ms RTT simulated link (8% loss + 3-burst drop)
    // using low 15% FEC parity so 0x24 NACK MUST actively rescue bursts!
    let emitted = Arc::new(Mutex::new(Vec::<Bytes>::new()));
    let em_clone = emitted.clone();
    let pacer = MicroPacer::new(Arc::new(move |pkt: Bytes| {
        em_clone.lock().unwrap().push(pkt);
    }));

    let mut dec = FecDecoder::new();
    dec.set_rtt_ms(25.0);

    let mut rng: u64 = 0x1234_5678_9ABC_DEF0;
    let mut next_rand = || {
        rng = rng
            .wrapping_mul(6364136223846793005)
            .wrapping_add(1442695040888963407);
        rng >> 33
    };

    let mut max_enqueue_us = 0u128;
    let mut nacks_sent = 0u32;
    let mut delivered = 0u32;
    let mut shard_seq = 0u64;
    let mut sim_now = Instant::now();
    let mut scheduled_idr_fid: Option<u32> = None;

    for fid in 1..=100u32 {
        let is_kf = fid == 1
            || fid % 40 == 0
            || scheduled_idr_fid.is_some_and(|target| fid >= target);
        if is_kf && scheduled_idr_fid.is_some_and(|target| fid >= target) {
            scheduled_idr_fid = None;
        }
        let payload = vec![(fid % 251) as u8; if is_kf { 24 * 1024 } else { 10 * 1024 }];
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
            0.15,
        )
        .unwrap();
        let expected_shards = shards.len();

        // Measure enqueue_frame non-blocking time (must never stall Tokio workers!)
        let t_enq = Instant::now();
        pacer.enqueue_frame(fid, is_kf, shards, 12_000, 25.0, false);
        max_enqueue_us = max_enqueue_us.max(t_enq.elapsed().as_micros());

        // Wait until the persistent OS Micro-Pacer finishes emitting all shards of this frame
        let drain_deadline = Instant::now() + Duration::from_millis(25);
        while Instant::now() < drain_deadline {
            if emitted.lock().unwrap().len() >= expected_shards {
                break;
            }
            std::thread::sleep(Duration::from_millis(1));
        }
        let batch: Vec<Bytes> = std::mem::take(&mut *emitted.lock().unwrap());
        let mut frame_nacks = Vec::new();
        let mut need_idr = false;
        for sh in batch {
            shard_seq += 1;
            let in_burst = (shard_seq % 50) < 3;
            if in_burst || (next_rand() % 100) < 8 {
                continue;
            }
            let out = dec.push_datagram(sh, sim_now);
            delivered += out.completed.len() as u32;
            need_idr |= out.need_idr;
            frame_nacks.extend(out.nack_requests);
        }
        let exp = dec.expire(sim_now + Duration::from_millis(8));
        delivered += exp.completed.len() as u32;
        need_idr |= exp.need_idr;
        frame_nacks.extend(exp.nack_requests);

        // Deliver 14B 0x24 NACKs to real OS MicroPacer preemption queue and receive rescues 25ms later!
        if !frame_nacks.is_empty() {
            let mut expected_rescues = 0usize;
            for nack in frame_nacks {
                let wire = nack.encode();
                assert_eq!(wire.len(), 14);
                let parsed = NackShardsDatagram::decode(wire).unwrap();
                let queued = pacer.handle_nack(parsed);
                if queued > 0 {
                    nacks_sent += 1;
                    expected_rescues += queued;
                }
            }
            let r_deadline = Instant::now() + Duration::from_millis(15);
            while Instant::now() < r_deadline {
                if emitted.lock().unwrap().len() >= expected_rescues {
                    break;
                }
                std::thread::sleep(Duration::from_millis(1));
            }
            let rescues: Vec<Bytes> = std::mem::take(&mut *emitted.lock().unwrap());
            for rsh in rescues {
                let out = dec.push_datagram(rsh, sim_now + Duration::from_millis(25));
                delivered += out.completed.len() as u32;
                need_idr |= out.need_idr;
            }
        }
        if need_idr && scheduled_idr_fid.is_none() {
            // Host responds with IDR 1 RTT (2 frames) later
            scheduled_idr_fid = Some(fid + 2);
        }
        sim_now += Duration::from_millis(28);
    }

    let stats = pacer.stats();
    eprintln!(
        "[PHASE 2.1 LOW-RTT 25ms OS-PACER+NACK] delivered={delivered}/100 nacks_triggered={nacks_sent} pacer_nack_shards_sent={} total_shards={} max_enqueue_us={max_enqueue_us}us",
        stats.nack_shards_sent, stats.shards_sent
    );
    assert!(
        max_enqueue_us < 5_000,
        "MicroPacer::enqueue_frame must NEVER block caller thread (max={max_enqueue_us}us)"
    );
    assert!(
        stats.nack_shards_sent > 0,
        "25ms RTT 8%+burst loss must trigger real 0x24 NACK preemption rescues"
    );
    assert!(
        delivered >= 90,
        "expected >= 90/100 frames delivered with 25ms hybrid NACK rescue, got {delivered}/100"
    );
}
