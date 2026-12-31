//! Local diagnostics have a slower sampling cadence than wire feedback.
//! Keep counters for the lifetime of this transport so short events survive.
use qlink_media::fec::FecOutput;
use std::{collections::VecDeque, time::Instant};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ShardTotals {
    pub confirmed_missing: u64,
    /// A subset of confirmed_missing, not additional missing packets.
    pub expired_missing: u64,
    pub unverified: u64,
    pub unknown_frame_gaps: u64,
}

impl ShardTotals {
    pub(super) fn observe(&mut self, out: &FecOutput) {
        self.confirmed_missing = self
            .confirmed_missing
            .saturating_add(u64::from(out.confirmed_lost_shards));
        self.expired_missing = self
            .expired_missing
            .saturating_add(u64::from(out.expired_missing_shards));
        self.unverified = self
            .unverified
            .saturating_add(u64::from(out.unverified_shards));
        self.unknown_frame_gaps = self
            .unknown_frame_gaps
            .saturating_add(u64::from(out.unknown_frame_gaps));
    }
}

/// Keep small idle windows from amplifying a delayed packet. An actual frame
/// loss lowers the minimum sample size, but never becomes a shard estimate.
pub(super) fn shard_loss_percent(confirmed: u32, total: u32, frame_drops: u32) -> f32 {
    let min = if frame_drops > 0 { 10 } else { 40 };
    if total < min {
        return 0.0;
    }
    ((confirmed as f32 / total as f32) * 100.0).clamp(0., 100.)
}

/// One wire-report interval. Packet counts and bytes belong to the downlink
/// only. Queue pressure and reference dependencies have their own counters.
#[derive(Default, Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Interval {
    pub packets: u32,
    pub bytes: u64,
    pub frames: u32,
    pub repaired: u32,
    pub confirmed: u32,
    pub network_drops: u32,
    pub dependency_drops: u32,
    pub local_drops: u32,
}

impl Interval {
    pub fn received(&mut self, bytes: usize) {
        self.packets = self.packets.saturating_add(1);
        self.bytes = self.bytes.saturating_add(bytes as u64);
    }

    fn observe(&mut self, out: &FecOutput) {
        self.frames = self.frames.saturating_add(out.completed.len() as u32);
        self.repaired = self.repaired.saturating_add(out.fec_recovered_shards);
        self.confirmed = self.confirmed.saturating_add(out.confirmed_lost_shards);
        self.dependency_drops = self.dependency_drops.saturating_add(out.dependency_drops);
        self.network_drops = self
            .network_drops
            .saturating_add(out.dropped_frames.saturating_sub(out.dependency_drops));
    }
}

#[derive(Clone, Copy, Default)]
struct Sample {
    ms: u32,
    frames: u32,
    drops: u32,
    packets: u32,
    lost: u32,
}

pub(super) struct Report {
    pub delta: Interval,
    pub interval_ms: u32,
    pub transport_loss_percent: f32,
    pub fec_unrecoverable_percent: f32,
    pub total_shards: u32,
    pub rx_fps: u32,
}

pub(super) struct FeedbackWindow {
    pub current: Interval,
    pub totals: ShardTotals,
    pub epoch: u64,
    pub since: Instant,
    history: VecDeque<Sample>,
    elapsed_ms: u32,
}

impl FeedbackWindow {
    pub fn new(epoch: u64, now: Instant) -> Self {
        Self {
            current: Interval::default(),
            totals: ShardTotals::default(),
            epoch,
            since: now,
            history: VecDeque::with_capacity(48),
            elapsed_ms: 0,
        }
    }

    pub fn observe(&mut self, out: &FecOutput) {
        self.totals.observe(out);
        self.current.observe(out);
    }

    /// A switch can happen in the middle of an interval. Reset both the
    /// pending delta and the published window, preserving session totals.
    pub fn switch(&mut self, epoch: u64, now: Instant) -> bool {
        if self.epoch == epoch {
            return false;
        }
        self.epoch = epoch;
        self.since = now;
        self.current = Interval::default();
        self.history.clear();
        self.elapsed_ms = 0;
        true
    }

    pub fn report(&mut self, now: Instant) -> Report {
        let interval_ms = now
            .saturating_duration_since(self.since)
            .as_millis()
            .clamp(15, 2000) as u32;
        self.since = now;
        let delta = std::mem::take(&mut self.current);
        self.history.push_back(Sample {
            ms: interval_ms,
            frames: delta.frames,
            drops: delta.network_drops,
            packets: delta.packets,
            lost: delta.confirmed,
        });
        self.elapsed_ms += interval_ms;
        // Preserve a full second when 25–50 ms reports switch to idle cadence.
        while let Some(oldest) = self.history.front() {
            if self.elapsed_ms - oldest.ms < 1000 {
                break;
            }
            self.elapsed_ms -= oldest.ms;
            self.history.pop_front();
        }
        let mut sum = Sample::default();
        for s in &self.history {
            sum.frames = sum.frames.saturating_add(s.frames);
            sum.drops = sum.drops.saturating_add(s.drops);
            sum.packets = sum.packets.saturating_add(s.packets);
            sum.lost = sum.lost.saturating_add(s.lost);
        }
        let total_shards = sum.packets.saturating_add(sum.lost);
        let total_frames = sum.frames.saturating_add(sum.drops);
        let rounding = if self.elapsed_ms >= 250 {
            self.elapsed_ms / 2
        } else {
            0
        };
        let rx_fps = ((u64::from(sum.frames) * 1000 + u64::from(rounding))
            / u64::from(self.elapsed_ms))
        .min(u64::from(u32::MAX)) as u32;
        Report {
            delta,
            interval_ms,
            transport_loss_percent: shard_loss_percent(sum.lost, total_shards, sum.drops),
            fec_unrecoverable_percent: (sum.drops as f32 / total_frames.max(30) as f32 * 100.)
                .clamp(0., 100.),
            total_shards,
            rx_fps,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn switching_clears_unpublished_and_rolling_loss_exactly_once() {
        let t = Instant::now();
        let at = |ms| t + std::time::Duration::from_millis(ms);
        let mut w = FeedbackWindow::new(10, t);
        for _ in 0..69 {
            w.current.received(1000);
        }
        w.observe(&FecOutput {
            confirmed_lost_shards: 3,
            dependency_drops: 3,
            dropped_frames: 4,
            ..Default::default()
        });
        let r = w.report(at(40));
        assert!((r.transport_loss_percent - 4.166667).abs() < 1e-5);
        assert_eq!(r.delta.network_drops, 1);
        assert_eq!(r.delta.dependency_drops, 3);
        w.current.received(1200);
        w.current.local_drops = 1;
        w.observe(&FecOutput {
            confirmed_lost_shards: 2,
            ..Default::default()
        });
        assert!(w.switch(11, at(60)));
        assert_eq!(w.current, Interval::default());
        assert_eq!(w.totals.confirmed_missing, 5);
        w.current.received(1100);
        assert!(!w.switch(11, at(70)));
        let fresh = w.report(at(90));
        assert_eq!(
            (fresh.interval_ms, fresh.total_shards, fresh.delta.bytes),
            (30, 1, 1100)
        );
        assert_eq!(fresh.transport_loss_percent, 0.);
        assert_eq!(fresh.fec_unrecoverable_percent, 0.);
    }

    #[test]
    fn variable_feedback_intervals_keep_one_second_and_count_expiry_repairs_once() {
        let t = Instant::now();
        let at = |ms| t + std::time::Duration::from_millis(ms);
        let mut w = FeedbackWindow::new(0, t);
        w.current.frames = 30;
        w.current.packets = 39;
        w.observe(&FecOutput {
            confirmed_lost_shards: 1,
            fec_recovered_shards: 1,
            ..Default::default()
        });
        assert_eq!(w.report(at(25)).delta.repaired, 1);
        for ms in [225, 425, 625, 825, 1000] {
            let r = w.report(at(ms));
            assert_eq!(r.delta.repaired, 0);
            assert_eq!(r.total_shards, 40);
            assert_eq!(r.transport_loss_percent, 2.5);
            if ms == 1000 {
                assert_eq!(r.rx_fps, 30);
            }
        }
        let r = w.report(at(1025));
        assert_eq!((r.rx_fps, r.total_shards), (0, 0));
        assert_eq!(r.transport_loss_percent, 0.);
        assert_eq!(w.totals.confirmed_missing, 1);
    }

    #[test]
    fn equal_missing_shards_keep_the_same_ratio_for_repaired_and_expired_frames() {
        for drops in [0, 1, 4] {
            let pct = shard_loss_percent(3, 69 + 3, drops);
            assert!((pct - 4.166667).abs() < 1e-5);
            assert_eq!(shard_loss_percent(0, 72, drops), 0.);
        }
        assert_eq!(shard_loss_percent(1, 39, 0), 0.);
        assert_eq!(shard_loss_percent(1, 9, 1), 0.);
        assert_eq!(shard_loss_percent(1, 10, 1), 10.);
        assert_eq!(shard_loss_percent(1, 40, 0), 2.5);
    }

    #[test]
    fn idle_updates_do_not_erase_short_losses_or_promote_unknown_gaps() {
        let mut totals = ShardTotals::default();
        totals.observe(&FecOutput {
            confirmed_lost_shards: 3,
            expired_missing_shards: 2,
            unverified_shards: 4,
            unknown_frame_gaps: 1,
            dropped_frames: 8,
            dependency_drops: 7,
            ..Default::default()
        });
        for _ in 0..30 {
            totals.observe(&FecOutput::default());
        }
        totals.observe(&FecOutput {
            confirmed_lost_shards: 1,
            ..Default::default()
        });
        assert_eq!(
            (
                totals.confirmed_missing,
                totals.expired_missing,
                totals.unverified,
                totals.unknown_frame_gaps
            ),
            (4, 2, 4, 1)
        );
    }
}
