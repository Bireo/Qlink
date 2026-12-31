//! Deterministic CPU benchmark. No sockets, capture, real user data or wall-clock pacing.
//! Run under the same release profile on both revisions. Times exclude workload
//! generation, fingerprinting, payload validation and simulated network delay.
use qlink_media::fec::{encode_frame, FecDecoder, FrameMeta, FrameTelemetryV2, SlidingRlncEncoder};
use std::hint::black_box;
use std::time::{Duration, Instant};

fn percentiles(v: &mut [u128]) -> [u128; 3] {
    v.sort_unstable();
    [50, 95, 99].map(|p| v[(v.len() * p).div_ceil(100) - 1])
}

fn measure(case: &str, size: usize, parity: f32, missing: bool, rounds: u32) {
    let mut seed = 0xb1e0_u32;
    let payload: Vec<u8> = (0..size)
        .map(|_| {
            seed ^= seed << 13;
            seed ^= seed >> 17;
            seed ^= seed << 5;
            seed as u8
        })
        .collect();
    let mut decode = FecDecoder::new();
    let mut sliding = SlidingRlncEncoder::new();
    let mut encode_ns = Vec::with_capacity(rounds as usize);
    let mut decode_ns = Vec::with_capacity(rounds as usize);
    let mut signature = 0u64;
    let mut bytes = 0usize;
    let start = Instant::now();
    const WARMUP: u32 = 64;
    for i in 1..=rounds + WARMUP {
        let now = start + Duration::from_millis(u64::from(i) * 16);
        let meta = FrameMeta {
            codec: 1,
            display_index: 0,
            frame_id: i,
            rtp_ts_90k: i.wrapping_mul(1440),
            keyframe: i % 60 == 1 || size > 100_000,
            new_frame: true,
        };
        let rlnc = case.starts_with("rlnc");
        let stamp = Instant::now();
        let packets = if rlnc {
            sliding.encode_frame(
                black_box(&payload),
                meta,
                FrameTelemetryV2 {
                    protocol_v2: true,
                    ..Default::default()
                },
                parity,
                1200,
                now,
            )
        } else {
            encode_frame(black_box(&payload), meta, parity)
        }
        .expect("encode");
        let elapsed = stamp.elapsed().as_nanos();
        if i > WARMUP {
            encode_ns.push(elapsed);
            for packet in &packets {
                bytes += packet.len();
                // Non-cryptographic fingerprint for comparing deterministic wire output.
                for &b in packet.iter() {
                    signature = signature.rotate_left(7).wrapping_mul(31) ^ u64::from(b);
                }
            }
        }
        let mut complete = None;
        let stamp = Instant::now();
        for (index, p) in packets.into_iter().enumerate() {
            if missing && index == 1 {
                continue;
            }
            let output = decode.push_datagram(p, now);
            assert!(!output.need_idr);
            for frame in output.completed {
                assert!(complete.replace(frame).is_none());
            }
        }
        let elapsed = stamp.elapsed().as_nanos();
        if i > WARMUP {
            decode_ns.push(elapsed);
        }
        let frame = complete.expect("missing decoded frame");
        assert_eq!(frame.frame_id, i);
        assert_eq!(frame.data.as_ref(), &payload);
    }
    let [e50, e95, e99] = percentiles(&mut encode_ns);
    let [d50, d95, d99] = percentiles(&mut decode_ns);
    println!("{case},{size},{rounds},{bytes},{signature:016x},{e50},{e95},{e99},{d50},{d95},{d99}");
}

fn main() {
    let rounds: u32 = std::env::args()
        .nth(1)
        .map(|s| s.parse().expect("rounds"))
        .unwrap_or(1200);
    assert!((100..=100_000).contains(&rounds));
    println!("case,frame_bytes,frames,wire_bytes,wire_check,enc_p50_ns,enc_p95_ns,enc_p99_ns,dec_p50_ns,dec_p95_ns,dec_p99_ns");
    measure("rs_single", 733, 0.0, false, rounds);
    measure("rs_lan", 32_767, 0.0, false, rounds);
    measure("rs_wan", 32_767, 0.2, false, rounds);
    measure("rs_recover", 32_767, 0.2, true, rounds);
    measure("rs_idr", 141_137, 0.18, false, rounds / 2);
    measure("rlnc_delta", 6_529, 0.2, false, rounds);
    measure("rlnc_wan", 32_767, 0.25, false, rounds / 2);
    measure("rlnc_idr", 141_137, 0.18, false, rounds / 4);
}
