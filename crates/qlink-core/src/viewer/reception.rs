//! Local diagnostics have a slower sampling cadence than wire feedback.
//! Keep counters for the lifetime of this transport so short events survive.
use qlink_media::fec::FecOutput;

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

#[cfg(test)]
mod tests {
    use super::*;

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
