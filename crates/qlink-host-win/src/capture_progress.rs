//! One monitor per producer. Only a lack of encoded progress in the presence
//! of fresh work can trigger a rebuild. The content and its size are irrelevant.
use std::time::{Duration, Instant};

#[derive(Debug, PartialEq, Eq)]
pub(super) enum Action {
    None,
    RequestIdr,
    Reload(u32),
}

#[derive(Default)]
pub(super) struct OutputWatchdog {
    observed: Option<(u32, Instant)>,
    probe: Option<Instant>,
    submitted: Option<Instant>,
    first_after_probe: Option<Instant>,
    retries: u32,
    retry_window: Option<Instant>,
}

impl OutputWatchdog {
    /// Keep the retry budget across internal reopens, but never charge a
    /// previous encoder's outstanding work against the replacement.
    pub(super) fn rearm(&mut self) {
        self.observed = None;
        self.probe = None;
        self.submitted = None;
        self.first_after_probe = None;
    }

    pub(super) fn submitted(&mut self, now: Instant) {
        self.submitted = Some(now);
        if self.probe.is_some_and(|probe| now > probe) {
            self.first_after_probe.get_or_insert(now);
        }
    }

    pub(super) fn poll(
        &mut self,
        now: Instant,
        enabled: bool,
        seq: u32,
        cadence: Duration,
    ) -> Action {
        if !enabled {
            self.rearm();
            return Action::None;
        }
        if self
            .retry_window
            .is_some_and(|t| now.saturating_duration_since(t) >= Duration::from_secs(30))
        {
            self.retry_window = None;
            self.retries = 0;
        }
        let (prev, since) = *self.observed.get_or_insert((seq, now));
        if seq != prev {
            self.observed = Some((seq, now));
            self.probe = None;
            return Action::None;
        }
        let idle = cadence.saturating_mul(3).max(Duration::from_millis(1200));
        if now.saturating_duration_since(since) < idle || self.retries >= 3 {
            return Action::None;
        }
        let Some(probe) = self.probe else {
            self.probe = Some(now);
            self.first_after_probe = None;
            return Action::RequestIdr;
        };
        // An idle desktop, suspension or a timer alone is not a failed probe.
        // Require a fresh submission after the request and allow encode time.
        let after_probe = now.saturating_duration_since(probe);
        let grace = super::output_retry_delay(self.retries + 1).max(cadence.saturating_mul(2));
        if after_probe < grace
            || !self
                .first_after_probe
                .is_some_and(|t| now.saturating_duration_since(t) >= Duration::from_millis(250))
            || !self.submitted.is_some_and(|t| {
                t > probe
                    && now.saturating_duration_since(t)
                        <= cadence.saturating_mul(2).max(Duration::from_millis(500))
            })
        {
            return Action::None;
        }
        self.retry_window.get_or_insert(now);
        self.retries += 1;
        self.rearm();
        Action::Reload(self.retries)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const FAST: Duration = Duration::from_millis(67);

    #[test]
    fn replay_all_thirty_desktop_traces_preserves_even_small_and_black_video() {
        // 2.3.x regression replay, libx264/libx265, 480p through 1080p.
        let mut counts = (0, 0, 0);
        let t = Instant::now();
        for row in include_str!("../tests/fixtures/desktop_frame_sizes.csv")
            .lines()
            .skip(1)
        {
            let cells = row.split(',').collect::<Vec<_>>();
            let field = |i: usize| cells[i].parse::<u32>().unwrap();
            let (fps, frames, intra, delta) = (field(3), field(4), field(5), field(6));
            let mut watch = OutputWatchdog::default();
            for i in 0..frames {
                let now = t + Duration::from_micros(u64::from(i) * 1_000_000 / u64::from(fps));
                watch.submitted(now);
                assert_eq!(watch.poll(now, true, i, FAST), Action::None, "{row}");
            }
            counts.0 += 1;
            if intra <= 4096 && delta <= 512 && frames >= fps * 2 {
                if cells[2] == "black" {
                    counts.1 += 1;
                } else {
                    counts.2 += 1;
                }
            }
        }
        assert_eq!(counts, (30, 6, 18));
    }

    #[test]
    fn no_work_or_no_viewer_cannot_turn_a_probe_into_a_rebuild() {
        let mut wd = OutputWatchdog::default();
        let start = Instant::now();
        let t = |ms| start + Duration::from_millis(ms);
        assert_eq!(wd.poll(t(0), true, 8, FAST), Action::None);
        assert_eq!(wd.poll(t(1200), true, 8, FAST), Action::RequestIdr);
        wd.submitted(t(1250));
        assert_eq!(wd.poll(t(15000), true, 8, FAST), Action::None);
        wd.submitted(t(15010));
        assert_eq!(wd.poll(t(15011), false, 8, FAST), Action::None);
        assert_eq!(wd.poll(t(55000), true, 8, FAST), Action::None);
        assert_eq!(wd.poll(t(56199), true, 8, FAST), Action::None);
    }

    #[test]
    fn slow_keepalive_wrap_and_late_idr_cancel_recovery() {
        let mut wd = OutputWatchdog::default();
        let t = Instant::now();
        let slow = Duration::from_secs(1);
        for ms in [0, 999, 1899, 2999, 3000] {
            assert_eq!(
                wd.poll(t + Duration::from_millis(ms), true, u32::MAX, slow),
                if ms == 3000 {
                    Action::RequestIdr
                } else {
                    Action::None
                }
            );
        }
        wd.submitted(t + Duration::from_millis(3399));
        assert_eq!(
            wd.poll(t + Duration::from_millis(3400), true, 0, slow),
            Action::None
        );
        assert_eq!(
            wd.poll(t + Duration::from_millis(6320), true, 0, slow),
            Action::None
        );
    }

    #[test]
    fn repeated_output_stalls_probe_first_and_consume_a_bounded_retry_budget() {
        let mut wd = OutputWatchdog::default();
        let start = Instant::now();
        let mut now = start;
        for (index, delay) in [1, 2, 5].into_iter().enumerate() {
            assert_eq!(wd.poll(now, true, 9, FAST), Action::None);
            now += Duration::from_millis(1200);
            assert_eq!(wd.poll(now, true, 9, FAST), Action::RequestIdr);
            wd.submitted(now + Duration::from_millis(20));
            now += Duration::from_secs(delay);
            wd.submitted(now - Duration::from_millis(20));
            assert_eq!(
                wd.poll(now - Duration::from_millis(1), true, 9, FAST),
                Action::None
            );
            assert_eq!(
                wd.poll(now, true, 9, FAST),
                Action::Reload(index as u32 + 1)
            );
        }
        for s in 12..32 {
            let t = start + Duration::from_secs(s);
            wd.submitted(t);
            assert_eq!(wd.poll(t, true, 9, FAST), Action::None);
        }
        assert_eq!(
            wd.poll(start + Duration::from_secs(33), true, 9, FAST),
            Action::RequestIdr
        );
    }

    #[test]
    fn a_late_first_submission_also_gets_time_to_encode() {
        let mut wd = OutputWatchdog::default();
        let t = Instant::now();
        wd.poll(t, true, 4, FAST);
        assert_eq!(
            wd.poll(t + Duration::from_secs(2), true, 4, FAST),
            Action::RequestIdr
        );
        wd.submitted(t + Duration::from_millis(5600));
        assert_eq!(
            wd.poll(t + Duration::from_millis(5601), true, 4, FAST),
            Action::None
        );
        assert_eq!(
            wd.poll(t + Duration::from_millis(5850), true, 5, FAST),
            Action::None
        );
    }

    #[test]
    fn replacing_a_display_or_encoder_discards_the_old_probe() {
        let mut wd = OutputWatchdog::default();
        let t = Instant::now();
        wd.poll(t, true, 4, FAST);
        assert_eq!(
            wd.poll(t + Duration::from_secs(2), true, 4, FAST),
            Action::RequestIdr
        );
        wd.submitted(t + Duration::from_millis(2900));
        wd.rearm();
        assert_eq!(
            wd.poll(t + Duration::from_secs(3), true, 4, FAST),
            Action::None
        );
    }
}
