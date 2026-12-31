//! Confirm missing source datagrams independently of whether a frame decoded.
//! Repair packets do not prove packet loss: originals can arrive out of order.
use super::FecOutput;
use std::collections::{BTreeMap, VecDeque};
use std::time::{Duration, Instant};

const LIMIT: usize = 64;

struct Pending {
    first_seen: Instant,
    since: Instant,
    missing: Vec<usize>,
    expired: bool,
}

#[derive(Default)]
pub(super) struct ShardLoss {
    path_since: Option<Instant>,
    waiting: BTreeMap<u32, Pending>,
    // A late retry of the same expired frame must not bill the loss twice.
    recent_expired: VecDeque<u32>,
}

impl ShardLoss {
    pub(super) fn change_path(&mut self, now: Instant) {
        self.path_since = Some(now);
    }

    pub(super) fn arrived(&mut self, id: u32, index: usize) {
        if let Some(frame) = self.waiting.get_mut(&id) {
            frame.missing.retain(|&i| i != index);
            if frame.missing.is_empty() {
                self.waiting.remove(&id);
            }
        }
    }

    pub(super) fn check_later(
        &mut self,
        id: u32,
        missing: Vec<usize>,
        expired: bool,
        first_seen: Instant,
        now: Instant,
        out: &mut FecOutput,
    ) {
        if missing.is_empty() || self.waiting.contains_key(&id) || self.recent_expired.contains(&id)
        {
            return;
        }
        if expired {
            if self.recent_expired.len() == LIMIT {
                self.recent_expired.pop_front();
            }
            self.recent_expired.push_back(id);
        }
        if self.waiting.len() >= LIMIT {
            // Frame IDs wrap. Evict by time, never by numeric ID. An early
            // eviction is an unknown observation, not a confirmed drop.
            if let Some((&oldest, _)) = self.waiting.iter().min_by_key(|(_, f)| f.since) {
                if let Some(frame) = self.waiting.remove(&oldest) {
                    out.unverified_shards += frame.missing.len() as u32;
                }
            }
        }
        self.waiting.insert(
            id,
            Pending {
                first_seen,
                since: now,
                missing,
                expired,
            },
        );
    }

    pub(super) fn confirm(&mut self, now: Instant, rtt_ms: f64, out: &mut FecOutput) {
        let grace = Duration::from_millis((rtt_ms * 1.2).clamp(45.0, 90.0) as u64);
        self.waiting.retain(|_, frame| {
            if now.saturating_duration_since(frame.since) < grace {
                return true;
            }
            let n = frame.missing.len() as u32;
            // A repair completed or expired across a migration. Allow late
            // originals to cancel the estimate, but don't charge a new path
            // for missing data from a frame started before it took over.
            if self.path_since.is_some_and(|cut| frame.first_seen < cut) {
                out.unverified_shards += n;
                return false;
            }
            out.confirmed_lost_shards += n;
            if frame.expired {
                out.expired_missing_shards += n;
            }
            false
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn late_duplicates_and_retired_frames_count_once() {
        let mut ledger = ShardLoss::default();
        let now = Instant::now();
        let mut out = FecOutput::default();
        ledger.check_later(8, vec![0, 2, 3], true, now, now, &mut out);
        ledger.arrived(8, 2);
        ledger.arrived(8, 2);
        ledger.check_later(8, vec![0, 1, 2, 3], true, now, now, &mut out);
        ledger.confirm(now + Duration::from_millis(89), 120., &mut out);
        assert_eq!(out.confirmed_lost_shards, 0);
        ledger.confirm(now + Duration::from_millis(90), 120., &mut out);
        ledger.check_later(8, vec![1, 2], false, now, now, &mut out);
        ledger.confirm(now + Duration::from_millis(500), 120., &mut out);
        assert_eq!(
            (out.confirmed_lost_shards, out.expired_missing_shards),
            (2, 2)
        );
    }

    #[test]
    fn pressure_and_id_wrap_do_not_turn_early_evictions_into_confirmed_loss() {
        let mut ledger = ShardLoss::default();
        let now = Instant::now();
        let mut out = FecOutput::default();
        ledger.check_later(u32::MAX, vec![1, 2, 3], false, now, now, &mut out);
        for id in 0..LIMIT as u32 {
            ledger.check_later(
                id,
                vec![1],
                true,
                now,
                now + Duration::from_micros(1),
                &mut out,
            );
        }
        assert_eq!(ledger.waiting.len(), LIMIT);
        assert_eq!(out.unverified_shards, 3);
        assert_eq!(out.confirmed_lost_shards, 0);
        ledger.confirm(now + Duration::from_secs(1), 50., &mut out);
        assert_eq!(out.confirmed_lost_shards, LIMIT as u32);
    }
}
