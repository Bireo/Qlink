//! Red-team tests for the receiver-side audio jitter buffer.
//!
//! The audio path previously decoded and played packets in arrival order with no
//! reordering and no loss concealment: one lost 20 ms datagram was a hole (harsh),
//! two reordered datagrams played syllables backwards (torn audio).

use qlink_media::audio_jitter::{AudioJitterBuffer, FRAME_MS, FRAME_SAMPLES};
use std::time::{Duration, Instant};

fn frame(v: i16) -> Vec<i16> {
    vec![v; FRAME_SAMPLES]
}

#[test]
fn out_of_order_packets_are_played_in_sequence_order() {
    let mut jb = AudioJitterBuffer::new();
    let t0 = Instant::now();
    let mut played: Vec<i16> = Vec::new();
    // 3, 1, 2 arrive out of order.
    for (i, seq) in [3u32, 1, 2].into_iter().enumerate() {
        for chunk in jb.push(seq, frame(seq as i16), t0 + Duration::from_millis(i as u64 * 5)) {
            played.push(chunk[0]);
        }
    }
    for chunk in jb.drain_ready(t0 + Duration::from_millis(200)) {
        played.push(chunk[0]);
    }
    assert_eq!(played, vec![1, 2, 3], "audio must never play syllables backwards");
}

#[test]
fn a_lost_packet_is_concealed_not_left_as_silence() {
    let mut jb = AudioJitterBuffer::new();
    let t0 = Instant::now();
    // `push` itself returns whatever became playable, so collect from it as well.
    let mut out = jb.push(1, frame(1000), t0);
    // seq 2 never arrives; seq 3 does.
    out.extend(jb.push(3, frame(3000), t0 + Duration::from_millis(20)));
    out.extend(jb.drain_ready(t0 + Duration::from_millis(120)));
    assert_eq!(out.len(), 3, "gap must be filled with a concealed frame");
    assert_eq!(out[0][0], 1000);
    assert_ne!(out[1][0], 0, "concealment must not be digital silence");
    assert_eq!(out[2][0], 3000);
}

#[test]
fn buffer_depth_is_bounded_and_adapts_to_jitter() {
    let mut jb = AudioJitterBuffer::new();
    jb.set_jitter(90.0);
    assert!(jb.depth_ms() <= 180, "depth must stay bounded");
    assert_eq!(jb.depth_ms(), 180, "90ms jitter adapts up to the 180ms cap");
    jb.set_jitter(150.0);
    assert_eq!(jb.depth_ms(), 180, "excess jitter must stay hard-capped at 180ms");
    jb.set_jitter(0.0);
    assert_eq!(jb.depth_ms(), FRAME_MS, "clean links collapse to one frame of depth");
}

#[test]
fn a_huge_seq_jump_resyncs_instead_of_stalling_forever() {
    let mut jb = AudioJitterBuffer::new();
    let t0 = Instant::now();
    jb.push(1, frame(1), t0);
    let first = jb.drain_ready(t0 + Duration::from_millis(40));
    assert_eq!(first.len(), 1, "seq 1 plays once the jitter depth has elapsed");
    let out = jb.push(9000, frame(9), t0 + Duration::from_millis(50));
    assert_eq!(out.len(), 1, "a jump past RESYNC_GAP resyncs instead of stalling");
    assert_eq!(out[0][0], 9);
}

#[test]
fn a_long_outage_stops_smearing_the_last_frame() {
    let mut jb = AudioJitterBuffer::new();
    let t0 = Instant::now();
    jb.push(1, frame(500), t0);
    // Nothing for seq 2..=20, then one frame far ahead.
    let mut out = jb.push(20, frame(2000), t0 + Duration::from_millis(400));
    out.extend(jb.drain_ready(t0 + Duration::from_millis(800)));
    // At most MAX_CONCEAL_RUN concealed frames, then it must jump to the real frame.
    assert!(
        out.len() <= 7,
        "long outage must not emit one concealed frame per missing sequence number, got {}",
        out.len()
    );
    assert_eq!(out.last().map(|c| c[0]), Some(2000));
}

#[test]
fn buffered_frames_are_bounded() {
    let mut jb = AudioJitterBuffer::new();
    let t0 = Instant::now();
    for seq in 1..=64u32 {
        jb.push(seq, frame(seq as i16), t0);
    }
    assert!(jb.buffered() <= 8, "buffer must stay bounded, got {}", jb.buffered());
}
