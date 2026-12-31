//! Last-resort automatic source limits. Only receiver-confirmed damage can
//! trigger them. A sliding loss report repeated at 40 Hz is not 40 losses.
use std::time::{Duration, Instant};

/// Target compressed size ceiling (bytes) for emergency-mode recovery IDR keyframes.
pub const EMERGENCY_IDR_TARGET_BYTES: usize = 18_000;

#[derive(Debug, Default, Copy, Clone, Eq, PartialEq, Ord, PartialOrd)]
pub enum Level {
    #[default]
    Normal,
    Reduced,
    Emergency,
}

impl Level {
    pub fn fps(self, requested: u32) -> u32 {
        requested.min(match self {
            Self::Normal => return requested,
            Self::Reduced => 24,
            Self::Emergency => 20,
        })
    }

    pub fn video_kbps(self, requested: u32) -> u32 {
        requested.min(match self {
            Self::Normal => return requested,
            Self::Reduced => 1500,
            // At 20 fps a nominal 500 kbps delta fits three 1100-byte shards.
            // A 3x intra frame plus parity fits a 100 ms, 1.8 Mbps queue.
            Self::Emergency => 500,
        })
    }

    pub fn dimensions(self, w: u32, h: u32) -> (u32, u32) {
        let short = match self {
            Self::Normal => return (w, h),
            Self::Reduced => 720,
            Self::Emergency => 480,
        };
        let long = short * 16 / 9;
        let scale = (short as f64 / w.min(h).max(1) as f64)
            .min(long as f64 / w.max(h).max(1) as f64);
        if scale >= 1.0 || w.min(h) < 240 {
            return (w, h);
        }
        let even = |v| ((v as f64 * scale).round() as u32 & !1).max(240);
        (even(w), even(h))
    }

    pub fn parity(self, base: f32, queue_ms: f64) -> f32 {
        // Extra parity only while cutting source load and without queue growth.
        if self == Self::Emergency && queue_ms.is_finite() && queue_ms < 25.0 {
            base.max(0.50)
        } else {
            base
        }
    }

    /// Dynamic recovery/keyframe FEC ratio scaled smoothly by frame size, loss rate, and queue depth.
    /// Eliminates the legacy `>13KB -> 12%` cliff while respecting wire budget under queue buildup.
    pub fn recovery_parity(self, frame_bytes: usize, base: f32, loss_pct: f32, queue_ms: f64) -> f32 {
        let base = if base.is_finite() { base.clamp(0.0, 0.75) } else { 0.0 };
        let loss = if loss_pct.is_finite() { loss_pct.max(0.0) } else { 0.0 };
        if !queue_ms.is_finite() {
            return base.min(0.35);
        }
        match self {
            Self::Emergency => {
                if queue_ms >= 80.0 {
                    return base.clamp(0.25, 0.35);
                }
                let loss_target: f32 = if loss >= 25.0 {
                    0.75
                } else if loss >= 18.0 {
                    0.65
                } else {
                    0.55
                };
                let size_cap: f32 = if frame_bytes <= EMERGENCY_IDR_TARGET_BYTES {
                    0.75
                } else if frame_bytes <= 26_000 {
                    0.65
                } else if frame_bytes <= 36_000 {
                    0.55
                } else {
                    0.40
                };
                let queue_cap: f32 = if queue_ms >= 55.0 { 0.50 } else { 0.75 };
                loss_target.max(base).min(size_cap).min(queue_cap)
            }
            Self::Reduced => {
                if queue_ms >= 75.0 {
                    base.clamp(0.18, 0.30)
                } else if loss >= 25.0 && frame_bytes <= 36_000 && queue_ms < 55.0 {
                    base.max(0.55).min(0.65)
                } else if loss >= 18.0 && frame_bytes <= 36_000 {
                    base.max(0.50).min(0.60)
                } else {
                    base.max(0.22).min(0.50)
                }
            }
            Self::Normal => {
                if queue_ms >= 75.0 {
                    base.min(0.22)
                } else if loss >= 25.0 && frame_bytes <= 36_000 && queue_ms < 55.0 {
                    base.max(0.55).min(0.60)
                } else if loss >= 15.0 && frame_bytes <= 36_000 {
                    base.max(0.40).min(0.50)
                } else {
                    base.min(0.50)
                }
            }
        }
    }
}

mod recovery;
pub use recovery::{Delivery, OutputProgress};

#[derive(Default)]
pub struct WeakLink {
    level: Level,
    last: Option<Instant>,
    start: Option<Instant>,
    drops: u32,
    bad_windows: u8,
    recovery: recovery::Recovery,
    severe_since: Option<Instant>,
    last_damage: Option<Instant>,
    severe_drops: u32,
    sat_since: Option<Instant>,
    sat_last_damage: Option<Instant>,
    sat_events: u32,
}

impl WeakLink {
    pub fn observe(&mut self, now: Instant, enabled: bool, lost_frames: u32,
                   loss_pct: f32, queue_ms: f64, active: bool) -> Level {
        self.observe_with_delivery(now, enabled, lost_frames, loss_pct, queue_ms, active, Delivery::default())
    }

    #[allow(clippy::too_many_arguments)]
    pub fn observe_with_delivery(&mut self, now: Instant, enabled: bool, lost_frames: u32,
                                 loss_pct: f32, queue_ms: f64, active: bool, delivery: Delivery) -> Level {
        if !enabled || self.last.is_some_and(|t| now.saturating_duration_since(t) > Duration::from_secs(2)) {
            *self = Self::default();
        }
        if !enabled { return Level::Normal; }
        self.last = Some(now);
        self.recovery.observe(now, &mut self.level, lost_frames, loss_pct, queue_ms, active, delivery);
        // Do not wait a full second when successive reports confirm ongoing
        // reference loss. Never count retransmitted rolling loss percentages.
        if !active || !(loss_pct >= 18.0 || queue_ms >= 140.0)
            || self.last_damage.is_some_and(|at| now.saturating_duration_since(at) > Duration::from_millis(200))
        {
            self.severe_since = None;
            self.last_damage = None;
            self.severe_drops = 0;
        }
        if active && lost_frames > 0 && (loss_pct >= 18.0 || queue_ms >= 140.0) {
            let since = *self.severe_since.get_or_insert(now);
            self.last_damage = Some(now);
            self.severe_drops = self.severe_drops.saturating_add(lost_frames);
            if self.severe_drops >= 6 && now.saturating_duration_since(since) >= Duration::from_millis(300) {
                self.level = Level::Emergency;
                self.recovery.reset_progress();
            }
        }
        // Compound severe loss + saturated queue fast-path: while a broken reference chain only
        // emits 1 drop per expired IDR (~320-400ms), repeated drops under simultaneous >=18% loss
        // and >=55ms queue must enter Emergency promptly instead of starving in Normal for >1000ms.
        if !active || loss_pct < 18.0 || queue_ms < 55.0
            || self.sat_last_damage.is_some_and(|at| now.saturating_duration_since(at) > Duration::from_millis(500))
        {
            self.sat_since = None;
            self.sat_last_damage = None;
            self.sat_events = 0;
        }
        if active && lost_frames > 0 && loss_pct >= 18.0 && queue_ms >= 55.0 {
            let since = *self.sat_since.get_or_insert(now);
            self.sat_last_damage = Some(now);
            self.sat_events = self.sat_events.saturating_add(1);
            if self.sat_events >= 2 && now.saturating_duration_since(since) >= Duration::from_millis(250) {
                self.level = Level::Emergency;
                self.recovery.reset_progress();
            }
        }
        self.drops = self.drops.saturating_add(lost_frames);
        let elapsed = now.saturating_duration_since(*self.start.get_or_insert(now));
        if elapsed < Duration::from_millis(500) { return self.level; }
        self.start = Some(now);
        let drops = std::mem::take(&mut self.drops);
        let damaged = (drops >= 2 && (loss_pct >= 8.0 || queue_ms >= 55.0 || drops >= 5))
            || (drops >= 1 && loss_pct >= 18.0 && queue_ms >= 55.0);
        if damaged {
            self.bad_windows = self.bad_windows.saturating_add(1);
            self.recovery.reset_progress();
            if self.bad_windows >= 2 {
                let severe = loss_pct >= 18.0 || queue_ms >= 140.0 || drops >= 8
                    || self.bad_windows >= 5;
                self.level = self.level.max(if severe { Level::Emergency } else { Level::Reduced });
            }
        } else {
            self.bad_windows = 0;
        }
        self.recovery.window(now, &mut self.level, drops, loss_pct, queue_ms);
        self.level
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn severe_fast_path_requires_fresh_damage_over_multiple_reports() {
        let start = Instant::now();
        for sustained in [false, true] {
            let mut link = WeakLink::default();
            for i in 0..=6 {
                let drops = if i == 0 { 10 } else { u32::from(sustained) };
                let l = link.observe(start + Duration::from_millis(50 * i), true, drops, 25., 0., true);
                assert_eq!(l == Level::Emergency, sustained && i == 6);
            }
        }
    }
    #[test]
    fn only_sustained_damage_limits_auto_and_recovery_is_staged() {
        let mut link = WeakLink::default();
        let start = Instant::now();
        let mut sample = |i, n, loss, active| link.observe(
            start + Duration::from_millis(i * 500u64), true, n, loss, 10.0, active);
        assert_eq!(sample(0, 0, 30., true), Level::Normal);
        assert_eq!(sample(1, 6, 30., true), Level::Normal);
        assert_eq!(sample(2, 0, 30., true), Level::Normal);
        assert_eq!(sample(3, 3, 10., true), Level::Normal);
        assert_eq!(sample(4, 3, 10., true), Level::Reduced);
        assert_eq!(sample(5, 3, 30., true), Level::Emergency);
        for i in 6..16 { assert_eq!(sample(i, 0, 0., false), Level::Emergency); }
        for i in 16..23 { assert_eq!(sample(i, 0, 0., true), Level::Emergency); }
        for i in 23..31 { assert_eq!(sample(i, 0, 0., true), Level::Reduced); }
        assert_eq!(sample(31, 0, 0., true), Level::Normal);
    }
    #[test]
    fn stale_or_disabled_does_not_carry_emergency_to_another_path() {
        let start = Instant::now();
        for enabled in [false, true] {
            let mut link = WeakLink::default();
            let mut tick = |i, en| link.observe(start + Duration::from_secs(i), en, 9, 24., 0., true);
            tick(0, true);
            tick(1, true);
            assert_eq!(tick(2, true), Level::Emergency);
            assert_eq!(tick(if enabled { 5 } else { 3 }, enabled), Level::Normal);
        }
    }
    #[test]
    fn caps_respect_smaller_sources_portrait_and_queue_pressure() {
        let l = Level::Emergency;
        assert_eq!(l.dimensions(1080, 1920), (480, 852));
        assert_eq!(l.dimensions(640, 360), (640, 360));
        assert_eq!((l.fps(10), l.video_kbps(400)), (10, 400));
        assert_eq!(l.parity(0.12, 60.), 0.12);
        assert_eq!(l.parity(0.18, 10.), 0.50);
    }

    /// A finite 1.8 Mbps queue with a 100 ms tail-drop limit. Clock, channel
    /// losses and input duration stay fixed when the encoder skips frames.
    /// Measures reconstructed frames, not screen presentation or a hardware codec.
    #[test]
    fn bounded_link_replay_recovers_more_frames_with_less_traffic() {
        use crate::fec::{encode_frame, FecDecoder, FrameMeta};
        use crate::feedback::ReferenceRecovery;
        use crate::pacer::RetransmitRing;
        for loss in [20u64, 30] {
            let mut baseline = None;
            for adaptive in [false, true] {
                let start = Instant::now();
                let mut link = WeakLink::default();
                let mut dec = FecDecoder::new();
                dec.set_ltr_enabled(false);
                dec.set_rtt_ms(80.0);
                let mut ring = RetransmitRing::default();
                let mut recovery = ReferenceRecovery::default();
                let mut backlog = 0usize;
                let mut queued = std::collections::VecDeque::new();
                let mut nack_uplink: std::collections::VecDeque<(u32, qlink_proto::media::NackShardsDatagram)> =
                    std::collections::VecDeque::new();
                let (mut frames, mut bytes, mut drops) = (0, 0usize, 0u32);
                let (mut id, mut next, mut key) = (0u32, 0u32, None);
                let mut emergency = false;
                let (mut last, mut worst, mut frozen, mut stalls, mut requests, mut nack_tx) =
                    (0, 0, 0, 0, 0, 0u32);
                for ms in (0..10_000u32).step_by(5) {
                    let now = start + Duration::from_millis(ms.into());
                    backlog = backlog.saturating_sub(1125);
                    let mut seed = u64::from(ms + 1).wrapping_mul(0x9e3779b97f4a7c15);
                    while nack_uplink.front().is_some_and(|&(due, _)| due <= ms) {
                        let (_, nack) = nack_uplink.pop_front().unwrap();
                        for shard in ring.lookup_nack(&nack, now) {
                            bytes += shard.len();
                            nack_tx += 1;
                            seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1);
                            if backlog + shard.len() > 22500 { continue; }
                            backlog += shard.len();
                            if (seed >> 32) % 100 >= loss {
                                queued.push_back((ms + 40 + backlog.div_ceil(225) as u32, shard));
                            }
                        }
                    }
                    let mut outputs = vec![dec.expire(now)];
                    while queued.front().is_some_and(|&(due, _)| due <= ms) {
                        outputs.push(dec.push_datagram(queued.pop_front().unwrap().1, now));
                    }
                    for out in outputs {
                        drops += out.dropped_frames.saturating_sub(out.dependency_drops);
                        if out.need_idr { recovery.lost(); }
                        if adaptive {
                            for nack in out.nack_requests {
                                if nack.is_keyframe() {
                                    seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1);
                                    if (seed >> 32) % 100 >= loss {
                                        nack_uplink.push_back((ms + 40, nack));
                                    }
                                }
                            }
                        }
                        for frame in out.completed {
                            assert!(frame.data.iter().all(|&b| b == frame.frame_id as u8));
                            if frame.keyframe { recovery.restored(); }
                            frames += 1;
                            last = ms;
                        }
                    }
                    worst = worst.max(ms - last);
                    if ms - last > 100 { frozen += 5; }
                    if ms - last == 105 { stalls += 1; }
                    if key.is_none() && recovery.due(now, Duration::from_millis(80), frames == 0, ms - last >= 850) {
                        requests += 1;
                        key = Some(ms + 80);
                        recovery.sent(now);
                    }
                    let q = backlog as f64 / 225.;
                    let mode = link.observe(now, adaptive, std::mem::take(&mut drops), loss as f32, q, true);
                    emergency |= mode == Level::Emergency;
                    if ms < next { continue; }
                    id += 1;
                    let fps = mode.fps(50);
                    next = ms + 1000u32.div_ceil(fps);
                    let intra = id % 25 == 1 || key.is_some_and(|due| ms >= due);
                    if intra { key = None; }
                    // Fixed 3:1 intra-to-predicted payload model.
                    let size = mode.video_kbps(2400) * 125 / fps * if intra { 3 } else { 1 };
                    let p_ratio = mode.parity(0.35, q);
                    let ratio = if adaptive && intra {
                        mode.recovery_parity(size as usize, p_ratio, loss as f32, q)
                    } else {
                        p_ratio
                    };
                    let shards = encode_frame(&vec![id as u8; size as usize], FrameMeta {
                        codec: 2, display_index: 0, frame_id: id, rtp_ts_90k: ms * 90,
                        keyframe: intra, new_frame: true,
                    }, ratio).unwrap();
                    if adaptive && intra {
                        ring.insert_frame(id, true, &shards, 80.0, now);
                    }
                    for shard in shards {
                        bytes += shard.len();
                        seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1);
                        if backlog + shard.len() > 22500 { continue; }
                        backlog += shard.len();
                        if (seed >> 32) % 100 >= loss {
                            queued.push_back((ms + 40 + backlog.div_ceil(225) as u32, shard));
                        }
                    }
                }
                eprintln!("loss={loss}% adaptive={adaptive} frames={frames}/{id} bytes={bytes} longest_gap_ms={worst} stalls={stalls} excess_ms={frozen} requests={requests} nack_tx={nack_tx}");
                if let Some((old_frames, old_bytes, old_gap)) = baseline {
                    assert!(emergency && frames > old_frames && bytes < old_bytes && worst < old_gap);
                    assert!(
                        worst < 1000,
                        "loss={loss}% adaptive must break the 1000ms freeze ceiling (got {worst}ms)"
                    );
                } else {
                    baseline = Some((frames, bytes, worst));
                }
            }
        }
    }

    /// Multi-seed 10s @ 1.8 Mbps replay with realistic 15-35 KB hardware encoder IDRs under
    /// 20% and 30% random packet loss (RTT = 120ms, above P-frame NACK cutoff of 75ms).
    /// Compares legacy `>13KB -> 12% FEC` cliff + no keyframe NACK vs Stage 2 dynamic
    /// 50%-75% recovery FEC + dedicated high-RTT keyframe NACK retransmission.
    #[test]
    fn multiseed_realistic_15_to_35kb_idr_breaks_1000ms_freeze_within_budget() {
        use crate::fec::{encode_frame, FecDecoder, FrameMeta};
        use crate::feedback::ReferenceRecovery;
        use crate::pacer::RetransmitRing;

        const WIRE_BUDGET_BYTES_10S: usize = 2_250_000; // 1.8 Mbps * 10s
        const RTT_MS: u32 = 120;
        const ONE_WAY_MS: u32 = RTT_MS / 2;
        const SEEDS: [u64; 6] = [11, 29, 47, 73, 101, 157];

        #[derive(Default)]
        struct ReplaySummary {
            frames: u32,
            bytes: usize,
            longest_gap_ms: u32,
            nack_tx: u32,
        }

        let run_one = |loss: u64, seed_id: u64, stage2_enabled: bool| -> ReplaySummary {
            let start = Instant::now();
            let mut link = WeakLink::default();
            let mut dec = FecDecoder::new();
            dec.set_ltr_enabled(false);
            dec.set_rtt_ms(f64::from(RTT_MS));
            let mut ring = RetransmitRing::default();
            let mut recovery = ReferenceRecovery::default();
            let mut backlog = 0usize;
            let mut pacer_cursor_ms = 0u32;
            let mut paced_out: std::collections::VecDeque<(u32, bool, bytes::Bytes)> =
                std::collections::VecDeque::new();
            let mut queued = std::collections::VecDeque::new();
            let mut nack_uplink: std::collections::VecDeque<(u32, qlink_proto::media::NackShardsDatagram)> =
                std::collections::VecDeque::new();
            let (mut frames, mut bytes, mut drops) = (0u32, 0usize, 0u32);
            let (mut id, mut next, mut key, mut since_idr) = (0u32, 0u32, None, 30u32);
            let (mut last, mut worst, mut nack_tx) = (0u32, 0u32, 0u32);
            let mut rng = seed_id.wrapping_mul(0x9e3779b97f4a7c15) ^ (loss << 40);
            let next_rand = |r: &mut u64| -> u64 {
                *r = r.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
                *r >> 32
            };

            for ms in (0..10_000u32).step_by(5) {
                let now = start + Duration::from_millis(ms.into());
                backlog = backlog.saturating_sub(1125); // 1.8 Mbps = 225 B/ms = 1125 B / 5ms

                // Preempt regular shards when a keyframe NACK arrives at sender.
                while nack_uplink.front().is_some_and(|&(due, _)| due <= ms) {
                    let (_, nack) = nack_uplink.pop_front().unwrap();
                    for shard in ring.lookup_nack(&nack, now) {
                        bytes += shard.len();
                        nack_tx += 1;
                        if backlog + shard.len() > 22500 { continue; }
                        backlog += shard.len();
                        if next_rand(&mut rng) % 100 >= loss {
                            queued.push_back((ms + ONE_WAY_MS + backlog.div_ceil(225) as u32, shard));
                        }
                    }
                }

                // Release MicroPacer-spread shards due in this 5ms tick.
                while paced_out.front().is_some_and(|&(due, _, _)| due <= ms) {
                    let (_, _, shard) = paced_out.pop_front().unwrap();
                    bytes += shard.len();
                    if backlog + shard.len() > 22500 { continue; }
                    backlog += shard.len();
                    if next_rand(&mut rng) % 100 >= loss {
                        queued.push_back((ms + ONE_WAY_MS + backlog.div_ceil(225) as u32, shard));
                    }
                }

                let mut outputs = vec![dec.expire(now)];
                while queued.front().is_some_and(|&(due, _)| due <= ms) {
                    outputs.push(dec.push_datagram(queued.pop_front().unwrap().1, now));
                }
                for out in outputs {
                    drops += out.dropped_frames.saturating_sub(out.dependency_drops);
                    if out.need_idr { recovery.lost(); }
                    if stage2_enabled {
                        for nack in out.nack_requests {
                            if nack.is_keyframe() {
                                // Redundant 14B uplink keyframe NACK (RetransmitRing deduplicates within 12ms).
                                for copy in 0..2u32 {
                                    if next_rand(&mut rng) % 100 >= loss {
                                        nack_uplink.push_back((ms + ONE_WAY_MS + copy * 5, nack));
                                    }
                                }
                            }
                        }
                    }
                    for frame in out.completed {
                        assert!(frame.data.iter().all(|&b| b == frame.frame_id as u8));
                        if frame.keyframe { recovery.restored(); }
                        frames += 1;
                        last = ms;
                    }
                }
                worst = worst.max(ms - last);
                if key.is_none()
                    && recovery.due(now, Duration::from_millis(u64::from(RTT_MS)), frames == 0, ms - last >= 850)
                {
                    key = Some(ms + ONE_WAY_MS);
                    recovery.sent(now);
                }
                let q = backlog as f64 / 225.0;
                let mode = link.observe(now, true, std::mem::take(&mut drops), loss as f32, q, true);
                if ms < next { continue; }
                let fps = mode.fps(50);
                let next_id = id + 1;
                let kf_in_pacer = paced_out.iter().any(|&(_, is_kf, _)| is_kf);
                let intra = since_idr >= 30 || key.is_some_and(|due| ms >= due);
                if (!intra && pacer_cursor_ms > ms + 90) || (intra && kf_in_pacer) {
                    // Backlog gate: hold off while an in-flight IDR is still pacing out (matches MicroPacer).
                    next = ms + 1000u32.div_ceil(fps);
                    continue;
                }
                id = next_id;
                next = ms + 1000u32.div_ceil(fps);
                if intra {
                    key = None;
                    since_idr = 0;
                } else {
                    since_idr += 1;
                }

                // Realistic hardware encoder frame sizes:
                // - IDRs vary across 15 KB .. 35 KB (tightened toward <= 18 KB when in Stage 2 Emergency).
                // - P-frames follow active video bitrate budget.
                let raw_idr = 15_000 + ((next_rand(&mut rng) % 20_001) as usize);
                let size = if intra {
                    if stage2_enabled && mode == Level::Emergency {
                        raw_idr.min(EMERGENCY_IDR_TARGET_BYTES)
                    } else {
                        raw_idr
                    }
                } else {
                    (mode.video_kbps(2400) * 125 / fps) as usize
                };

                let base_p = mode.parity(0.35, q);
                let ratio = if !stage2_enabled {
                    // Legacy cliff: emergency IDRs > 13_000B collapsed to 12% FEC!
                    if intra && size > 13_000 {
                        0.12
                    } else {
                        base_p
                    }
                } else if intra {
                    mode.recovery_parity(size, base_p, loss as f32, q)
                } else {
                    base_p
                };

                let shards = encode_frame(
                    &vec![id as u8; size],
                    FrameMeta {
                        codec: 2,
                        display_index: 0,
                        frame_id: id,
                        rtp_ts_90k: ms * 90,
                        keyframe: intra,
                        new_frame: true,
                    },
                    ratio,
                )
                .unwrap();
                if stage2_enabled && intra {
                    ring.insert_frame(id, true, &shards, f64::from(RTT_MS), now);
                }
                // Monotonic MicroPacer wire-rate schedule (matches `MicroPacer`: flushes stale
                // non-keyframe P-frames when an IDR enters, never truncating an in-flight keyframe!).
                if intra {
                    paced_out.retain(|&(_, is_kf, _)| is_kf);
                    pacer_cursor_ms = paced_out.back().map_or(ms, |&(due, _, _)| due + 1).max(ms);
                }
                pacer_cursor_ms = pacer_cursor_ms.max(ms);
                // Pace at ~1.6 Mbps (~200 B/ms) so shards stream cleanly inside the 1.8 Mbps link.
                for shard in shards {
                    let tx_ms = ((shard.len() as u32).div_ceil(200)).max(1);
                    paced_out.push_back((pacer_cursor_ms, intra, shard));
                    pacer_cursor_ms = pacer_cursor_ms.saturating_add(tx_ms);
                }
            }

            ReplaySummary {
                frames,
                bytes,
                longest_gap_ms: worst,
                nack_tx,
            }
        };

        for loss in [20u64, 30] {
            let mut before_max_gap = 0u32;
            let mut after_max_gap = 0u32;
            let mut before_sum_gap = 0u64;
            let mut after_sum_gap = 0u64;
            let mut before_sum_frames = 0u64;
            let mut after_sum_frames = 0u64;
            let mut after_max_bytes = 0usize;

            for &seed in &SEEDS {
                let before = run_one(loss, seed, false);
                let after = run_one(loss, seed, true);
                eprintln!(
                    "[realistic-idr] loss={loss}% seed={seed}: BEFORE(frames={} bytes={} gap={}ms) -> AFTER(frames={} bytes={} gap={}ms nack_tx={})",
                    before.frames, before.bytes, before.longest_gap_ms,
                    after.frames, after.bytes, after.longest_gap_ms, after.nack_tx
                );
                before_max_gap = before_max_gap.max(before.longest_gap_ms);
                after_max_gap = after_max_gap.max(after.longest_gap_ms);
                before_sum_gap += u64::from(before.longest_gap_ms);
                after_sum_gap += u64::from(after.longest_gap_ms);
                before_sum_frames += u64::from(before.frames);
                after_sum_frames += u64::from(after.frames);
                after_max_bytes = after_max_bytes.max(after.bytes);

                assert!(
                    after.longest_gap_ms < 1000,
                    "loss={loss}% seed={seed}: Stage 2 max gap {}ms must stay < 1000ms",
                    after.longest_gap_ms
                );
                assert!(
                    after.bytes <= WIRE_BUDGET_BYTES_10S,
                    "loss={loss}% seed={seed}: wire bytes {} exceeded 1.8 Mbps 10s budget {}",
                    after.bytes,
                    WIRE_BUDGET_BYTES_10S
                );
                assert!(
                    after.frames > before.frames,
                    "loss={loss}% seed={seed}: Stage 2 frames ({}) must exceed legacy cliff ({})",
                    after.frames,
                    before.frames
                );
            }
            let n = SEEDS.len() as u64;
            eprintln!(
                "[realistic-idr SUMMARY] loss={loss}% ({n} seeds): BEFORE avg_gap={}ms worst_gap={}ms avg_frames={} | AFTER avg_gap={}ms worst_gap={}ms avg_frames={} max_bytes={}/{}",
                before_sum_gap / n,
                before_max_gap,
                before_sum_frames / n,
                after_sum_gap / n,
                after_max_gap,
                after_sum_frames / n,
                after_max_bytes,
                WIRE_BUDGET_BYTES_10S,
            );
            assert!(after_max_gap < before_max_gap);
        }
    }
}
