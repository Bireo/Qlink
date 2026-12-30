//! Serializes actual host input ownership across worker handoffs.
//! The worker thread (not the async session/control loop) waits for the
//! preceding injector to complete its own release. No OS API in this module.
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Condvar, Mutex, OnceLock};
use std::time::Duration;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Ownership {
    Idle,
    Active(u64),
    Releasing(u64),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ReleaseOutcome { Released, Pending, NotOwner, Panicked }

pub(crate) struct InputInjectionLease {
    ownership: Mutex<Ownership>,
    changed: Condvar,
    next: AtomicU64,
}

impl Default for InputInjectionLease {
    fn default() -> Self {
        Self { ownership: Mutex::new(Ownership::Idle), changed: Condvar::new(), next: AtomicU64::new(1) }
    }
}

impl InputInjectionLease {
    pub(crate) fn global() -> &'static Self {
        static LEASE: OnceLock<InputInjectionLease> = OnceLock::new();
        LEASE.get_or_init(InputInjectionLease::default)
    }

    pub(crate) fn allocate(&self) -> u64 {
        self.next.fetch_update(Ordering::Relaxed, Ordering::Relaxed, |n| n.checked_add(1))
            .expect("input worker identity space exhausted")
    }

    /// Read-only diagnostic of whether a worker could acquire now. This is
    /// not an authorization or an injection ticket.
    pub(crate) fn can_claim(&self, worker: u64) -> bool {
        let state = self.ownership.lock().unwrap_or_else(|e| e.into_inner());
        matches!(*state, Ownership::Idle)
            || matches!(*state, Ownership::Active(current) if current == worker)
    }

    /// A timeout is not ownership. Only an active owner may inject.
    pub(crate) fn wait_acquire(&self, worker: u64, timeout: Duration) -> bool {
        let can_claim = |s: &Ownership| matches!(s, Ownership::Idle)
            || matches!(s, Ownership::Active(current) if *current == worker);
        let state = self.ownership.lock().unwrap_or_else(|e| e.into_inner());
        let (mut state, _) = self.changed.wait_timeout_while(state, timeout, |s| !can_claim(s))
            .unwrap_or_else(|e| e.into_inner());
        if can_claim(&state) {
            *state = Ownership::Active(worker);
            true
        } else {
            false
        }
    }

    /// An expired/non-owner worker must not execute releases. While an
    /// owner's release callback runs, even a new authorized worker cannot
    /// acquire; do not hold the mutex across the OS API.
    pub(crate) fn release_owned(&self, worker: u64, release: impl FnOnce() -> bool) -> ReleaseOutcome {
        {
            let mut state = self.ownership.lock().unwrap_or_else(|e| e.into_inner());
            if *state != Ownership::Active(worker) {
                return ReleaseOutcome::NotOwner;
            }
            *state = Ownership::Releasing(worker);
        }
        // A panic is not confirmation. Keep ownership with the same worker
        // so it can retry tracked releases rather than opening a cross-owner gap.
        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(release));
        let outcome = match result {
            Ok(true) => ReleaseOutcome::Released,
            Ok(false) => ReleaseOutcome::Pending,
            Err(_) => ReleaseOutcome::Panicked,
        };
        let mut state = self.ownership.lock().unwrap_or_else(|e| e.into_inner());
        if *state == Ownership::Releasing(worker) {
            *state = if outcome == ReleaseOutcome::Released { Ownership::Idle }
                     else { Ownership::Active(worker) };
            self.changed.notify_all();
        }
        outcome
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub(crate) enum DeliveryDiagnostic {
    Clear = 0,
    HandoffPending = 1,
    ReleasePending = 2,
}
impl DeliveryDiagnostic {
    pub(crate) fn from_raw(v: u8) -> Self {
        match v {
            1 => Self::HandoffPending,
            2 => Self::ReleasePending,
            _ => Self::Clear,
        }
    }
    pub(crate) fn transition_message(self, previous: Self) -> Option<&'static str> {
        if self == previous { return None; }
        Some(match self {
            Self::HandoffPending => "input_handoff_pending",
            Self::ReleasePending => "input_release_pending",
            // Resolution means the ownership barrier is gone, never that a
            // previously discarded input has executed.
            Self::Clear => "input_handoff_resolved",
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::{Arc, mpsc};

    #[test]
    fn diagnostic_reports_transition_once_not_each_poll_or_as_input_ack() {
        use DeliveryDiagnostic::*;
        assert_eq!(Clear.transition_message(Clear), None);
        assert_eq!(HandoffPending.transition_message(Clear), Some("input_handoff_pending"));
        assert_eq!(HandoffPending.transition_message(HandoffPending), None);
        assert_eq!(ReleasePending.transition_message(HandoffPending), Some("input_release_pending"));
        assert_eq!(Clear.transition_message(ReleasePending), Some("input_handoff_resolved"));
        assert_eq!(DeliveryDiagnostic::from_raw(99), Clear);
    }

    #[test]
    fn late_old_release_cannot_release_new_owner() {
        let gate = InputInjectionLease::default();
        let old = gate.allocate();
        let new = gate.allocate();
        assert_ne!(old, new);
        assert!(gate.wait_acquire(old, Duration::ZERO));
        assert!(!gate.wait_acquire(new, Duration::ZERO));
        assert_eq!(gate.release_owned(old, || true), ReleaseOutcome::Released);
        assert!(gate.wait_acquire(new, Duration::ZERO));
        assert_eq!(gate.release_owned(old, || panic!("stale owner release ran")), ReleaseOutcome::NotOwner);
        assert!(gate.wait_acquire(new, Duration::ZERO));
    }

    #[test]
    fn failed_and_panicked_release_stay_with_existing_owner_until_confirmed() {
        let gate = InputInjectionLease::default();
        let old = gate.allocate();
        let new = gate.allocate();
        assert!(gate.wait_acquire(old, Duration::ZERO));
        assert_eq!(gate.release_owned(old, || false), ReleaseOutcome::Pending);
        assert!(!gate.wait_acquire(new, Duration::ZERO));
        assert_eq!(gate.release_owned(old, || panic!("modeled callback failure")), ReleaseOutcome::Panicked);
        assert!(!gate.wait_acquire(new, Duration::ZERO));
        assert_eq!(gate.release_owned(old, || true), ReleaseOutcome::Released);
        assert!(gate.wait_acquire(new, Duration::ZERO));
    }

    #[test]
    fn blocked_release_does_not_grant_ownership_or_block_other_control_threads() {
        let gate = Arc::new(InputInjectionLease::default());
        let old = gate.allocate();
        let new = gate.allocate();
        assert!(gate.wait_acquire(old, Duration::ZERO));
        let (entered_tx, entered_rx)=mpsc::channel();
        let (finish_tx, finish_rx)=mpsc::channel();
        let cloned = gate.clone();
        let th = std::thread::spawn(move || {
            assert_eq!(cloned.release_owned(old, || {
                entered_tx.send(()).unwrap();
                finish_rx.recv().unwrap();
                true
            }), ReleaseOutcome::Released);
        });
        entered_rx.recv_timeout(Duration::from_secs(1)).unwrap();
        let started=std::time::Instant::now();
        // The modeled OS release hangs; the new worker must not run input.
        let acquired = gate.wait_acquire(new, Duration::from_millis(20));
        let elapsed=started.elapsed();
        finish_tx.send(()).unwrap();
        th.join().unwrap();
        assert!(!acquired);
        assert!(elapsed < Duration::from_secs(1), "release held the lease mutex: {elapsed:?}");
        assert!(gate.wait_acquire(new, Duration::ZERO));
    }
}
