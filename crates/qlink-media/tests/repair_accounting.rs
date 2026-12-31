//! Regression from the 2.3.x replay. All timings use a monotonic simulated clock.
use qlink_media::fec::{encode_frame, FecDecoder, FecOutput, FrameMeta};
use std::time::{Duration, Instant};

fn frame(id: u32, keyframe: bool) -> FrameMeta {
    FrameMeta {
        codec: 2,
        display_index: 0,
        frame_id: id,
        rtp_ts_90k: id.wrapping_mul(3600),
        keyframe,
        new_frame: true,
    }
}

#[derive(Default, Debug)]
struct Seen {
    total: usize,
    received: usize,
    completed: usize,
    missing: u32,
    expired_missing: u32,
    gaps: u32,
    dropped: u32,
    wanted_idr: bool,
}

impl Seen {
    fn record(&mut self, out: FecOutput) {
        self.missing += out.confirmed_lost_shards;
        self.expired_missing += out.expired_missing_shards;
        self.gaps += out.unknown_frame_gaps;
        self.dropped += out.dropped_frames;
        self.wanted_idr |= out.need_idr;
        for f in out.completed {
            assert_eq!(f.data.len(), 4000);
            assert!(f.data.iter().all(|b| *b == f.frame_id as u8));
            self.completed += 1;
        }
    }
}

fn replay(scenario: &str) -> Seen {
    let start = Instant::now();
    let mut decoder = FecDecoder::new();
    decoder.set_rtt_ms(35.0);
    decoder.set_ltr_enabled(false);
    let mut seen = Seen::default();
    for id in 1..=12 {
        let now = start + Duration::from_millis(u64::from(id) * 40);
        seen.record(decoder.expire(now));
        let mut shards = encode_frame(&vec![id as u8; 4000], frame(id, id == 1), 0.25).unwrap();
        assert_eq!(shards.len(), 6);
        seen.total += shards.len();
        if scenario == "reorder" {
            shards.reverse();
        }
        for (i, shard) in shards.into_iter().enumerate() {
            let skip = match scenario {
                "scatter" => id >= 10 && i == 0,
                "burst" => id == 12 && i < 3,
                "parity" => id >= 10 && i == 4,
                "gap" => id == 11,
                _ => false,
            };
            if skip {
                continue;
            }
            seen.received += 1;
            seen.record(decoder.push_datagram(shard.clone(), now));
            if scenario == "duplicate" {
                seen.record(decoder.push_datagram(shard, now));
            }
        }
    }
    for t in (490..=990).step_by(10) {
        seen.record(decoder.expire(start + Duration::from_millis(t)));
    }
    seen
}

#[test]
fn equal_known_source_loss_is_visible_when_concentrated_in_an_expired_frame() {
    for case in ["scatter", "burst"] {
        let seen = replay(case);
        assert_eq!((seen.total, seen.received), (72, 69));
        assert_eq!(seen.completed, if case == "scatter" { 12 } else { 11 });
        assert_eq!(seen.dropped, u32::from(case == "burst"));
        assert_eq!(seen.wanted_idr, case == "burst");
        assert_eq!(seen.missing, 3, "{case} {seen:?}");
        assert_eq!(seen.expired_missing, if case == "burst" { 3 } else { 0 });
    }
}

#[test]
fn unobserved_frame_sizes_and_repair_only_loss_do_not_invent_missing_data() {
    for case in ["clean", "parity", "reorder", "duplicate", "gap"] {
        let seen = replay(case);
        assert_eq!(seen.missing, 0, "{case} {seen:?}");
        if case == "gap" {
            assert!(seen.wanted_idr);
            assert!(seen.dropped >= 1);
            assert_eq!(seen.gaps, 1);
        } else {
            assert_eq!(seen.completed, 12);
            assert_eq!(seen.dropped, 0);
        }
    }
}

fn rlnc_packets(now: Instant) -> Vec<bytes::Bytes> {
    use qlink_media::fec::{FrameTelemetryV2, SlidingRlncEncoder};
    let packets = SlidingRlncEncoder::new()
        .encode_frame(
            &[9; 4000],
            frame(9, true),
            FrameTelemetryV2 {
                protocol_v2: true,
                ..Default::default()
            },
            0.5,
            1200,
            now,
        )
        .unwrap();
    assert_eq!(
        packets
            .iter()
            .filter(|p| p[2] & qlink_proto::media::FLAG_RLNC_REPAIR == 0)
            .count(),
        4
    );
    packets
}

#[test]
fn rlnc_expired_sources_share_the_grace_period_and_ignore_duplicates() {
    let t = Instant::now();
    let at = |ms| t + Duration::from_millis(ms);
    let packets = rlnc_packets(t);
    let mut decoder = FecDecoder::new();
    decoder.set_rtt_ms(30.0);
    decoder.set_ltr_enabled(false);
    let mut seen = Seen::default();
    seen.record(decoder.push_datagram(packets[0].clone(), t));
    seen.record(decoder.expire(at(1000)));
    assert_eq!((seen.dropped, seen.missing), (1, 0));
    for ms in [1005, 1010, 1015] {
        seen.record(decoder.push_datagram(packets[1].clone(), at(ms)));
    }
    seen.record(decoder.expire(at(1044)));
    assert_eq!(seen.missing, 0);
    seen.record(decoder.expire(at(1045)));
    assert_eq!((seen.expired_missing, seen.missing), (2, 2));
    seen.record(decoder.expire(at(2000)));
    seen.record(decoder.expire(at(2100)));
    assert_eq!(
        (seen.completed, seen.expired_missing, seen.missing),
        (0, 2, 2)
    );
}

#[test]
fn rlnc_reordered_originals_cancel_their_repair_estimate() {
    for late in [true, false] {
        let t = Instant::now();
        let mut decoder = FecDecoder::new();
        decoder.set_rtt_ms(30.0);
        let mut seen = Seen::default();
        let packets = rlnc_packets(t);
        for p in &packets[1..] {
            seen.record(decoder.push_datagram(p.clone(), t));
        }
        assert_eq!(seen.completed, 1);
        if late {
            seen.record(decoder.push_datagram(packets[0].clone(), t + Duration::from_millis(20)));
        }
        seen.record(decoder.expire(t + Duration::from_millis(90)));
        assert_eq!((seen.expired_missing, seen.missing), (0, u32::from(!late)));
    }
}

// A route change preserves the media reference chain. Missing originals on
// either side still get a chance to arrive, but spanning observations cannot
// be assigned to the new route just because their grace period ended there.
#[test]
fn path_switch_preserves_media_and_separates_unsettled_source_loss() {
    for rlnc in [false, true] {
        for switch_while_assembling in [false, true] {
            for late in [false, true] {
                let t = Instant::now();
                let at = |ms| t + Duration::from_millis(ms);
                let mut decoder = FecDecoder::new();
                decoder.set_rtt_ms(30.);
                let packets = if rlnc {
                    rlnc_packets(t)
                } else {
                    encode_frame(&[9; 4000], frame(9, true), 0.25).unwrap()
                };
                let mut seen = Seen::default();
                seen.record(decoder.push_datagram(packets[1].clone(), t));
                if switch_while_assembling {
                    decoder.on_network_path_change(at(1));
                }
                for p in &packets[2..] {
                    seen.record(decoder.push_datagram(p.clone(), at(2)));
                }
                assert_eq!(seen.completed, 1);
                if !switch_while_assembling {
                    decoder.on_network_path_change(at(3));
                }
                if late {
                    seen.record(decoder.push_datagram(packets[0].clone(), at(14)));
                }
                let out = decoder.expire(at(48));
                assert_eq!(out.confirmed_lost_shards, 0, "rlnc={rlnc}, late={late}");
                assert_eq!(out.unverified_shards, u32::from(!late));
                assert_eq!(out.dropped_frames, 0);

                // A new observation entirely on the new path still counts.
                let next = encode_frame(&[10; 4000], frame(10, false), 0.25).unwrap();
                for p in &next[1..] {
                    seen.record(decoder.push_datagram(p.clone(), at(50)));
                }
                assert_eq!(seen.completed, 2);
                let out = decoder.expire(at(96));
                assert_eq!((out.confirmed_lost_shards, out.unverified_shards), (1, 0));
            }
        }
    }
}

#[test]
fn incomplete_frames_spanning_a_route_change_still_request_recovery() {
    let t = Instant::now();
    for packet in [
        encode_frame(&[9; 4000], frame(9, true), 0.25).unwrap()[0].clone(),
        rlnc_packets(t)[0].clone(),
    ] {
        let mut decoder = FecDecoder::new();
        decoder.set_rtt_ms(30.);
        decoder.set_ltr_enabled(false);
        decoder.push_datagram(packet, t);
        decoder.on_network_path_change(t + Duration::from_millis(1));
        let dropped = decoder.expire(t + Duration::from_secs(1));
        assert!(dropped.need_idr && dropped.dropped_frames == 1);
        let settled = decoder.expire(t + Duration::from_secs(2));
        assert_eq!(settled.confirmed_lost_shards, 0);
        assert_eq!(settled.expired_missing_shards, 0);
        assert_eq!(settled.unverified_shards, 3);
    }
}
