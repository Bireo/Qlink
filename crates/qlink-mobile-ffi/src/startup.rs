//! The dial deadline belongs to a user request. Handshake success alone must
//! not replenish it. Each transport has separate, revocable output receipts.
use std::sync::Mutex;
use std::time::Duration;
use tokio::{sync::Notify, time::Instant};

pub(super) const EXPECT_OUTPUT: u32 = 5;
pub(super) const SURFACE_READY: u32 = 6;
pub(super) const LAYER_SUBMITTED: u32 = 7;

#[derive(Debug, Clone, Copy, PartialEq)]
pub(super) enum Evidence {
    ControlOnly,
    CompleteFrame,
    SurfaceReady,
    LayerSubmitted,
}
impl Evidence {
    pub(super) fn label(self) -> &'static str {
        match self {
            Self::ControlOnly => "control_only",
            Self::CompleteFrame => "complete_frame",
            Self::SurfaceReady => "surface_ready",
            Self::LayerSubmitted => "layer_submitted",
        }
    }
}

#[derive(Clone, Copy)]
pub(super) struct State {
    deadline: Instant,
    paused_since: Option<Instant>,
    waiting_since: Option<Instant>,
    approval_wait: Duration,
    pub(super) video_paused: bool,
    needs_receipt: bool,
    relay_available: bool,
    complete: bool,
    pub(super) ready: Option<(Instant, Evidence)>,
}

impl State {
    pub(super) fn deadline(&self, now: Instant) -> Instant {
        self.deadline
            + self
                .paused_since
                .map_or(Duration::ZERO, |at| now.saturating_duration_since(at))
    }

    pub(super) fn waiting(&self, now: Instant) -> Duration {
        self.approval_wait
            + self
                .waiting_since
                .map_or(Duration::ZERO, |at| now.saturating_duration_since(at))
    }

    fn expired(&self, now: Instant) -> bool {
        self.ready.is_none() && self.paused_since.is_none() && now >= self.deadline
    }

    fn pause(&mut self, now: Instant) {
        if self.video_paused || self.waiting_since.is_some() {
            self.paused_since.get_or_insert(now);
        } else if let Some(at) = self.paused_since.take() {
            self.deadline += now.saturating_duration_since(at);
        }
    }

    /// Healthy time starts at the actual output milestone, never the handshake.
    pub(super) fn stable(&self, now: Instant, recent_video: bool) -> bool {
        self.ready.is_some_and(|(since, kind)| {
            now.saturating_duration_since(since) >= Duration::from_secs(15)
                && (kind == Evidence::ControlOnly || recent_video)
                && !self.video_paused
                && self.waiting_since.is_none()
        })
    }

    pub(super) fn next_deadline(&self, now: Instant, retries: u32) -> Instant {
        if self.ready.is_some() && retries == 0 {
            now + super::VIEWER_CONNECT_BUDGET
        } else {
            self.deadline(now)
        }
    }
}

pub(super) struct Startup {
    state: Mutex<State>,
    changed: Notify,
    pub(super) retry_on_relay: Notify,
}

impl Startup {
    pub(super) fn new(deadline: Instant, video: bool) -> Self {
        Self {
            state: Mutex::new(State {
                deadline,
                paused_since: None,
                waiting_since: None,
                approval_wait: Duration::ZERO,
                video_paused: false,
                needs_receipt: false,
                relay_available: false,
                complete: false,
                ready: (!video).then(|| (Instant::now(), Evidence::ControlOnly)),
            }),
            changed: Notify::new(),
            retry_on_relay: Notify::new(),
        }
    }

    pub(super) fn with_relay_option(mut self, available: bool) -> Self {
        self.state
            .get_mut()
            .unwrap_or_else(|e| e.into_inner())
            .relay_available = available;
        self
    }

    /// The UI owns its existing six-second policy and foreground checks.
    /// Accept at most one request on the currently stalled transport.
    pub(super) fn request_relay(&self, now: Instant) -> bool {
        let mut s = self.state.lock().unwrap_or_else(|e| e.into_inner());
        if !s.relay_available
            || !s.needs_receipt
            || s.complete
            || s.ready.is_some()
            || s.paused_since.is_some()
            || s.expired(now)
        {
            return false;
        }
        s.relay_available = false;
        self.retry_on_relay.notify_one();
        true
    }

    pub(super) fn snapshot(&self) -> State {
        *self.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn update(&self, now: Instant, f: impl FnOnce(&mut State)) {
        {
            let mut s = self.state.lock().unwrap_or_else(|e| e.into_inner());
            // Late signals, including pause, cannot revive a missed deadline.
            if s.expired(now) {
                return;
            }
            f(&mut s);
        }
        self.changed.notify_one();
    }

    pub(super) fn set_user_wait(&self, waiting: bool, now: Instant) {
        self.update(now, |s| {
            if waiting {
                s.waiting_since.get_or_insert(now);
            } else if let Some(at) = s.waiting_since.take() {
                s.approval_wait += now.saturating_duration_since(at);
            }
            s.pause(now);
        });
    }

    pub(super) fn set_video_paused(&self, paused: bool, now: Instant) {
        self.update(now, |s| {
            s.video_paused = paused;
            s.pause(now);
        });
    }

    pub(super) fn first_complete(&self, now: Instant) {
        self.update(now, |s| {
            s.complete = true;
            if !s.needs_receipt {
                s.ready.get_or_insert((now, Evidence::CompleteFrame));
            }
        });
    }

    pub(super) fn feedback(&self, event: u32, now: Instant) {
        self.update(now, |s| {
            if s.ready.is_some() {
                return;
            }
            match event {
                EXPECT_OUTPUT => s.needs_receipt = true,
                SURFACE_READY | LAYER_SUBMITTED if s.needs_receipt && s.complete => {
                    let kind = if event == SURFACE_READY {
                        Evidence::SurfaceReady
                    } else {
                        Evidence::LayerSubmitted
                    };
                    s.ready = Some((now, kind));
                }
                _ => {}
            }
        });
    }

    /// One pinned future per transport. A pause before the deadline suspends
    /// the timer. A receipt ends the timer without ending the running session.
    pub(super) async fn timeout(&self) {
        loop {
            let s = self.snapshot();
            if s.ready.is_some() {
                return std::future::pending().await;
            }
            if s.paused_since.is_some() {
                self.changed.notified().await;
            } else if s.expired(Instant::now()) {
                return;
            } else {
                tokio::select! {
                    _=tokio::time::sleep_until(s.deadline)=>{},
                    _=self.changed.notified()=>{},
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::super::VIEWER_CONNECT_BUDGET as BUDGET;
    use super::*;
    fn s(n: u64) -> Duration {
        Duration::from_secs(n)
    }

    #[test]
    fn no_video_across_multiple_handshakes_never_extends_the_dial() {
        let t = Instant::now();
        let mut deadline = t + BUDGET;
        for (retry, elapsed) in [16, 23, 29].into_iter().enumerate() {
            let startup = Startup::new(deadline, true);
            let state = startup.snapshot();
            assert!(!state.stable(t + s(elapsed), true));
            deadline = state.next_deadline(t + s(elapsed), retry as u32);
            assert_eq!(deadline, t + BUDGET);
        }
        let startup = Startup::new(deadline, true);
        startup.first_complete(deadline);
        startup.set_user_wait(true, deadline);
        assert!(startup.snapshot().expired(deadline));
    }

    #[test]
    fn only_the_expected_receipt_establishes_this_attempt() {
        for (event, kind) in [
            (SURFACE_READY, Evidence::SurfaceReady),
            (LAYER_SUBMITTED, Evidence::LayerSubmitted),
        ] {
            let t = Instant::now();
            let startup = Startup::new(t + BUDGET, true);
            startup.feedback(EXPECT_OUTPUT, t);
            startup.feedback(event, t + s(1));
            startup.first_complete(t + s(2));
            assert!(startup.snapshot().ready.is_none());
            assert!(startup.snapshot().expired(t + BUDGET));
            startup.feedback(event, t + s(4));
            startup.feedback(event, t + s(5));
            let state = startup.snapshot();
            assert_eq!(state.ready, Some((t + s(4), kind)));
            assert!(!state.expired(t + s(120)));
            assert!(!state.stable(t + s(18), true));
            assert!(!state.stable(t + s(19), false));
            assert!(state.stable(t + s(19), true));
            assert_eq!(state.next_deadline(t + s(9), 1), t + BUDGET);
            assert_eq!(state.next_deadline(t + s(56), 0), t + s(56) + BUDGET);
        }
    }

    #[test]
    fn overlapping_foreground_and_user_wait_exclusions_are_counted_once() {
        let t = Instant::now();
        let startup = Startup::new(t + BUDGET, true);
        startup.set_user_wait(true, t + s(5));
        startup.set_user_wait(true, t + s(12));
        startup.set_video_paused(true, t + s(45));
        startup.set_user_wait(false, t + s(65));
        assert!(!startup.snapshot().expired(t + s(80)));
        startup.set_video_paused(false, t + s(85));
        let state = startup.snapshot();
        assert_eq!(state.waiting(t + s(90)), s(60));
        assert_eq!(state.next_deadline(t + s(90), 0), t + BUDGET + s(80));
        assert!(state.expired(t + BUDGET + s(80)));
    }

    #[test]
    fn control_only_and_legacy_sinks_do_not_require_a_native_renderer() {
        let t = Instant::now();
        let control = Startup::new(t + BUDGET, false);
        assert_eq!(control.snapshot().ready.unwrap().1, Evidence::ControlOnly);
        assert!(!control.snapshot().expired(t + s(900)));
        let legacy = Startup::new(t + BUDGET, true);
        assert!(legacy.snapshot().ready.is_none());
        legacy.first_complete(t + s(7));
        assert_eq!(
            legacy.snapshot().ready,
            Some((t + s(7), Evidence::CompleteFrame))
        );
    }

    #[test]
    fn retired_receipt_cannot_retire_a_new_transports_timer() {
        let t = Instant::now();
        let old = Startup::new(t + BUDGET, true);
        let next = Startup::new(t + BUDGET, true);
        for a in [&old, &next] {
            a.feedback(EXPECT_OUTPUT, t);
            a.first_complete(t + s(5));
        }
        old.feedback(SURFACE_READY, t + s(8));
        assert!(old.snapshot().ready.is_some());
        assert!(next.snapshot().ready.is_none());
        next.feedback(LAYER_SUBMITTED, t + BUDGET + s(1));
        assert!(next.snapshot().expired(t + BUDGET + s(1)));
    }

    #[test]
    fn automatic_relay_uses_only_leftover_time_and_requires_a_stalled_foreground_viewer() {
        let t = Instant::now();
        let first = Startup::new(t + BUDGET, true).with_relay_option(true);
        assert!(!first.request_relay(t));
        first.feedback(EXPECT_OUTPUT, t);
        first.set_video_paused(true, t + s(1));
        assert!(!first.request_relay(t + s(6)));
        first.set_video_paused(false, t + s(8));
        assert!(first.request_relay(t + s(14)));
        assert!(!first.request_relay(t + s(14)));
        let next = first.snapshot().next_deadline(t + s(14), 0);
        assert_eq!(next, t + BUDGET + s(7));
        let relay = Startup::new(next, true);
        relay.feedback(EXPECT_OUTPUT, t + s(15));
        assert!(!relay.request_relay(t + s(21)));
        let direct = Startup::new(t + BUDGET, true).with_relay_option(true);
        direct.feedback(EXPECT_OUTPUT, t);
        direct.first_complete(t + s(3));
        assert!(!direct.request_relay(t + s(6)));
    }

    #[tokio::test]
    async fn a_silent_transport_expires_even_without_stats_or_video_events() {
        let startup = Startup::new(Instant::now() + Duration::from_millis(25), true);
        startup.feedback(EXPECT_OUTPUT, Instant::now());
        startup.first_complete(Instant::now());
        tokio::time::timeout(s(2), startup.timeout()).await.unwrap();
        assert!(startup.snapshot().expired(Instant::now()));
        let ready = Startup::new(Instant::now() + s(1), true);
        ready.first_complete(Instant::now());
        assert!(
            tokio::time::timeout(Duration::from_millis(10), ready.timeout())
                .await
                .is_err()
        );
    }
}
