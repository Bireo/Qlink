//! Replay the four 2.3.x recovery traces with actual packetization and decoding.
//! The source bytes are fixed. The quality decision does not change this input.
use qlink_media::fec::{encode_frame_v2, FecDecoder, FrameMeta, FrameTelemetryV2};
use qlink_media::weak_link::{Level, WeakLink};
use std::{
    collections::VecDeque,
    time::{Duration, Instant},
};

fn damaged(start: Instant) -> WeakLink {
    let mut link = WeakLink::default();
    for i in 0..20 {
        let level = link.observe(
            start + Duration::from_millis(i * 50),
            true,
            1,
            22.,
            75.,
            true,
        );
        if i == 19 {
            assert_eq!(level, Level::Emergency);
        }
    }
    link
}

#[test]
fn complete_video_recovers_from_emergency_in_all_four_fixed_traces() {
    for (name, modulo, queue, expected_repaired) in [
        ("clean", 0, 5., 0),
        ("loss5", 4, 5., 150),
        ("loss7", 3, 5., 200),
        ("queue36", 0, 36., 0),
    ] {
        let start = Instant::now();
        let mut link = damaged(start);
        let mut decoder = FecDecoder::new();
        decoder.set_ltr_enabled(false);
        decoder.set_rtt_ms(100.);
        let mut window = VecDeque::new();
        let (mut completed, mut repaired, mut wire) = (0, 0, 0);
        let mut reduced = None;
        let mut normal = None;
        let mut level = Level::Emergency;
        for id in 1..=600u32 {
            let elapsed_ms = (id - 1) * 50;
            let now = start + Duration::from_millis(1000 + u64::from(elapsed_ms));
            let bytes: Vec<_> = (0..3000).map(|i| (i + id * 103) as u8).collect();
            let packets = encode_frame_v2(
                &bytes,
                FrameMeta {
                    codec: 2,
                    display_index: 0,
                    frame_id: id,
                    rtp_ts_90k: id * 4500,
                    keyframe: id == 1,
                    new_frame: true,
                },
                FrameTelemetryV2 {
                    protocol_v2: true,
                    cap_delta_10us: 100,
                    enc_delta_10us: 150,
                    send_ts_ms_low: (id * 50) as u16,
                    session_clock_us: id * 50_000,
                    ..Default::default()
                },
                if id == 1 { 0.75 } else { 0.50 },
            )
            .unwrap();
            let mut received = 0u32;
            let mut gaps = 0u32;
            let mut consume = |output: qlink_media::fec::FecOutput| {
                gaps += output.confirmed_lost_shards;
                repaired += output.fec_recovered_shards;
                assert_eq!(output.dropped_frames, 0);
                for f in output.completed {
                    assert_eq!(f.frame_id, id);
                    assert_eq!(f.data.as_ref(), bytes.as_slice());
                    completed += 1;
                }
            };
            consume(decoder.expire(now));
            for (j, packet) in packets.into_iter().enumerate() {
                wire += packet.len();
                if modulo != 0 && id % modulo == 0 && j == 0 {
                    continue;
                }
                received += 1;
                consume(decoder.push_datagram(packet, now));
            }
            window.push_back((received, gaps));
            if window.len() > 20 {
                window.pop_front();
            }
            let packets: u32 = window.iter().map(|(r, g)| r + g).sum();
            let lost: u32 = window.iter().map(|(_, g)| g).sum();
            let raw_loss = if packets >= 40 {
                lost as f32 * 100. / packets as f32
            } else {
                0.
            };
            level = link.observe(now, true, 0, raw_loss, queue, packets >= 10);
            if level == Level::Reduced {
                reduced.get_or_insert(elapsed_ms);
            }
            if level == Level::Normal {
                normal.get_or_insert(elapsed_ms);
            }
        }
        println!("trace={name} completed={completed} repaired={repaired} wire={wire} reduced_ms={reduced:?} normal_ms={normal:?} last={level:?}");
        assert_eq!(
            (completed, repaired, wire),
            (600, expected_repaired, 3_097_032)
        );
        assert_eq!(level, Level::Normal, "{name}");
        assert!(reduced.is_some() && reduced < normal);
        assert!(normal.unwrap() <= 20_000);
    }
}

fn healthy_delivery() -> qlink_media::weak_link::Delivery {
    qlink_media::weak_link::Delivery {
        measured_fps: Some((20, 20)),
        stalled: false,
        video_budget_kbps: Some(3000),
        delay_gradient_ms_per_s: 0.0,
    }
}

#[test]
fn steady_corrected_video_with_real_display_feedback_upshifts_one_tier_at_a_time() {
    let start = Instant::now();
    for (loss, queue, reduced, normal) in [
        (0., 5., 4000, 8000),
        (5., 5., 6000, 12000),
        (7., 5., 6000, 12000),
        (0., 36., 6000, 12000),
    ] {
        let mut link = damaged(start);
        for offset in (0..=15000).step_by(50) {
            let now = start + Duration::from_millis(1000 + offset);
            let expected = if offset < reduced {
                Level::Emergency
            } else if offset < normal {
                Level::Reduced
            } else {
                Level::Normal
            };
            assert_eq!(
                link.observe_with_delivery(now, true, 0, loss, queue, true, healthy_delivery()),
                expected,
                "loss={loss} queue={queue} ms={offset}"
            );
        }
    }
}

#[test]
fn idle_display_stalls_growing_queues_and_budget_exhaustion_do_not_restore_quality() {
    let start = Instant::now();
    for fault in [
        "idle",
        "display",
        "thermal",
        "capacity",
        "queue",
        "slope",
        "not_finite",
        "congestion",
        "damaged",
    ] {
        let mut link = damaged(start);
        for tick in 0..600u64 {
            let mut feedback = healthy_delivery();
            let mut queue = 5.;
            match fault {
                "display" => feedback.measured_fps = Some((20, 0)),
                "thermal" => feedback.stalled = true,
                "capacity" => feedback.video_budget_kbps = Some(700),
                "queue" => queue = 5.0 + tick as f64 * 0.2,
                "slope" => {
                    queue = 36.;
                    feedback.delay_gradient_ms_per_s = 6.0;
                }
                "not_finite" => queue = f64::NAN,
                "congestion" => queue = 60.,
                _ => {}
            }
            let loss = if fault == "queue" || fault == "slope" {
                0.
            } else {
                5.
            };
            let drops = u32::from(fault == "damaged" && tick % 5 == 0);
            let now = start + Duration::from_millis(1000 + tick * 50);
            assert_eq!(
                link.observe_with_delivery(
                    now,
                    true,
                    drops,
                    loss,
                    queue,
                    fault != "idle",
                    feedback
                ),
                Level::Emergency,
                "unexpected upshift on {fault} tick {tick}"
            );
        }
    }
}

#[test]
fn every_trial_tier_rolls_back_on_new_damage_between_feedback_windows() {
    let start = Instant::now();
    for (duration, trial, prior) in [
        (6000, Level::Reduced, Level::Emergency),
        (12000, Level::Normal, Level::Reduced),
    ] {
        for fault in ["dropped", "display", "capacity", "queue"] {
            let mut link = damaged(start);
            let mut level = Level::Emergency;
            for ms in (0..=duration).step_by(50) {
                level = link.observe_with_delivery(
                    start + Duration::from_millis(1000 + ms),
                    true,
                    0,
                    5.,
                    5.,
                    true,
                    healthy_delivery(),
                );
            }
            assert_eq!(level, trial);
            let mut feedback = healthy_delivery();
            match fault {
                "display" => feedback.measured_fps = Some((20, 0)),
                "capacity" => feedback.video_budget_kbps = Some(900),
                _ => {}
            }
            let now = start + Duration::from_millis(1000 + duration + 50);
            assert_eq!(
                link.observe_with_delivery(
                    now,
                    true,
                    u32::from(fault == "dropped"),
                    5.,
                    if fault == "queue" { 26. } else { 5. },
                    true,
                    feedback
                ),
                prior
            );
            for ms in (50..=6000).step_by(50) {
                assert_eq!(
                    link.observe_with_delivery(
                        now + Duration::from_millis(ms),
                        true,
                        0,
                        0.,
                        5.,
                        true,
                        healthy_delivery()
                    ),
                    prior
                );
            }
        }
    }
}

#[test]
fn submission_only_renderers_can_recover_but_cannot_mask_a_measured_display_stall() {
    use qlink_media::weak_link::OutputProgress;
    use qlink_proto::control::TelemetryFeedback;
    let t = Instant::now();
    for (displayed, expected) in [(false, Level::Normal), (true, Level::Emergency)] {
        let mut link = damaged(t);
        let mut output = OutputProgress::default();
        let mut report = TelemetryFeedback {
            display_window_ms: 1000,
            rx_fps: 20,
            submitted_fps: 20,
            displayed_fps: if displayed { 20 } else { 0 },
            ..Default::default()
        };
        assert_eq!(output.sample(&report), Some((20, 20)));
        report.displayed_fps = 0;
        let mut level = Level::Emergency;
        for ms in (0..=15000).step_by(50) {
            let mut feedback = healthy_delivery();
            feedback.measured_fps = output.sample(&report);
            level = link.observe_with_delivery(
                t + Duration::from_millis(1000 + ms),
                true,
                0,
                5.,
                5.,
                true,
                feedback,
            );
        }
        assert_eq!(level, expected);
        assert_eq!(output.actual_displayed(&report), displayed.then_some(0));
        report.submitted_fps = 0;
        report.decoded_fps = 20;
        assert_eq!(output.sample(&report), Some((20, 0)));
        report.display_window_ms = 0;
        assert_eq!(output.sample(&report), None);
        assert_eq!(output.actual_displayed(&report), None);
    }
}
