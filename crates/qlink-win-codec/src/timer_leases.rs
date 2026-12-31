//! Per-process ownership state for media timing hints. This module performs no OS calls.

use std::time::{Duration, Instant};

/// The hot path sets a bit without reading the clock or locking a mutex per frame.
pub(super) struct Activity<T> {
    current: Option<T>,
    observed: bool,
    quiet_since: Option<Instant>,
}

impl<T> Default for Activity<T> {
    fn default() -> Self {
        Self { current: None, observed: false, quiet_since: None }
    }
}

impl<T> Activity<T> {
    pub fn observe(&mut self, acquire: impl FnOnce() -> T) {
        self.current.get_or_insert_with(acquire);
        self.observed = true;
    }

    pub fn is_active(&self) -> bool {
        self.current.is_some()
    }

    pub fn check_quiet(&mut self, now: Instant, grace: Duration) {
        if self.current.is_none() {
            return;
        }
        if std::mem::take(&mut self.observed) {
            self.quiet_since = Some(now);
        } else if self.quiet_since.is_some_and(|t| now.saturating_duration_since(t) >= grace) {
            *self = Self::default();
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) struct Policy {
    pub control: u32,
    pub state: u32,
}

pub(super) trait Backend {
    fn policy(&self) -> Option<Policy>;
    fn set_policy(&self, value: Policy) -> bool;
    fn begin_period(&self) -> bool;
    fn end_period(&self) -> bool;
}

#[derive(Default)]
pub(super) struct Leases {
    users: usize,
    period_owned: bool,
    original: Option<Policy>,
}

impl Leases {
    pub fn acquire(&mut self, api: &impl Backend, mask: u32) {
        self.users += 1;
        if self.users != 1 {
            return;
        }
        if self.original.is_none() {
            if let Some(original) = api.policy() {
                let wanted = Policy {
                    control: original.control | mask,
                    state: original.state & !mask,
                };
                if wanted != original && api.set_policy(wanted) {
                    self.original = Some(original);
                }
            }
        }
        if !self.period_owned {
            self.period_owned = api.begin_period();
        }
    }

    pub fn release(&mut self, api: &impl Backend, mask: u32) {
        self.users -= 1;
        if self.users != 0 {
            return;
        }
        if self.period_owned && api.end_period() {
            self.period_owned = false;
        }
        if let Some(original) = self.original {
            let Some(now) = api.policy() else { return };
            // Only restore bits that we changed and that still match what we requested.
            // Leave another component's changes (including unrelated bits) alone.
            let changed = (!original.control | original.state) & mask;
            let restore = changed & now.control & !now.state;
            let target = Policy {
                control: (now.control & !restore) | (original.control & restore),
                state: (now.state & !restore) | (original.state & restore),
            };
            if target == now || api.set_policy(target) {
                self.original = None;
            }
            // Keep a failed restoration for the next last-user exit, not a busy retry.
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::Cell;

    const MASK: u32 = 5;
    const SYSTEM: Policy = Policy { control: 0, state: 0 };
    const ACTIVE: Policy = Policy { control: MASK, state: 0 };

    struct Fake {
        policy: Cell<Option<Policy>>,
        allow_set: Cell<bool>,
        allow_begin: Cell<bool>,
        allow_end: Cell<bool>,
        sets: Cell<usize>,
        begins: Cell<usize>,
        ends: Cell<usize>,
    }
    impl Fake {
        fn new(policy: Option<Policy>) -> Self {
            Self { policy: Cell::new(policy), allow_set: Cell::new(true),
                allow_begin: Cell::new(true), allow_end: Cell::new(true),
                sets: Cell::new(0), begins: Cell::new(0), ends: Cell::new(0) }
        }
    }
    impl Backend for Fake {
        fn policy(&self) -> Option<Policy> { self.policy.get() }
        fn set_policy(&self, v: Policy) -> bool {
            self.sets.set(self.sets.get()+1);
            if self.allow_set.get() { self.policy.set(Some(v)); true } else { false }
        }
        fn begin_period(&self) -> bool {
            self.begins.set(self.begins.get()+1); self.allow_begin.get()
        }
        fn end_period(&self) -> bool {
            self.ends.set(self.ends.get()+1); self.allow_end.get()
        }
    }

    #[test]
    fn overlapping_users_share_one_request_and_last_user_restores() {
        let api = Fake::new(Some(SYSTEM)); let mut l = Leases::default();
        for _ in 0..3 { l.acquire(&api, MASK); }
        for _ in 0..2 { l.release(&api, MASK); }
        assert_eq!((api.begins.get(), api.ends.get(), api.sets.get()), (1,0,1));
        assert_eq!(api.policy(), Some(ACTIVE));
        l.release(&api, MASK);
        assert_eq!((api.begins.get(), api.ends.get(), api.sets.get()), (1,1,2));
        assert_eq!(api.policy(), Some(SYSTEM));
    }

    #[test]
    fn never_guesses_unreadable_policy_or_releases_failed_period() {
        let api = Fake::new(None); api.allow_begin.set(false);
        let mut l = Leases::default(); l.acquire(&api, MASK); l.release(&api, MASK);
        assert_eq!((api.begins.get(), api.ends.get(), api.sets.get()), (1,0,0));
    }

    #[test]
    fn inactive_media_stays_idle_and_can_restart_after_a_quiet_interval() {
        let start = Instant::now();
        let grace = Duration::from_secs(2);
        let mut a = Activity::default();
        a.check_quiet(start, grace);
        assert!(!a.is_active());
        a.observe(|| 17);
        a.observe(|| panic!("cannot reacquire on each frame"));
        a.check_quiet(start, grace);
        a.check_quiet(start + grace / 2, grace);
        assert!(a.is_active());
        a.observe(|| panic!("cannot reacquire during a short gap"));
        a.check_quiet(start + grace, grace);
        a.check_quiet(start + grace + grace / 2, grace);
        assert!(a.is_active());
        a.check_quiet(start + grace * 2, grace);
        assert!(!a.is_active());
        a.observe(|| 18);
        assert_eq!(a.current, Some(18));
    }

    #[test]
    fn failed_override_does_not_restore_unowned_policy() {
        let api = Fake::new(Some(SYSTEM)); api.allow_set.set(false);
        let mut l = Leases::default(); l.acquire(&api, MASK); l.release(&api, MASK);
        assert_eq!((api.begins.get(), api.ends.get(), api.sets.get()), (1,1,1));
        assert_eq!(api.policy(), Some(SYSTEM));
    }

    #[test]
    fn respects_external_changes_and_independently_restores_remaining_bit() {
        let api = Fake::new(Some(SYSTEM)); let mut l = Leases::default();
        l.acquire(&api, MASK);
        api.policy.set(Some(Policy { control: MASK | 8, state: 1 | 8 }));
        l.release(&api, MASK);
        assert_eq!(api.policy(), Some(Policy { control: 1 | 8, state: 1 | 8 }));
    }

    #[test]
    fn restores_custom_preexisting_masks_and_leaves_matching_policy_alone() {
        for before in [Policy {control: 9, state: 9}, ACTIVE] {
            let api = Fake::new(Some(before)); let mut l = Leases::default();
            l.acquire(&api, MASK); l.release(&api, MASK);
            assert_eq!(api.policy(), Some(before));
            assert_eq!(api.sets.get(), if before == ACTIVE {0} else {2});
        }
    }

    #[test]
    fn failed_cleanup_is_retried_without_duplicate_requests_or_losing_snapshot() {
        let api = Fake::new(Some(SYSTEM)); let mut l = Leases::default();
        l.acquire(&api, MASK); api.allow_end.set(false); api.allow_set.set(false);
        l.release(&api, MASK); l.acquire(&api, MASK);
        api.allow_end.set(true); api.allow_set.set(true); l.release(&api, MASK);
        assert_eq!((api.begins.get(), api.ends.get()), (1,2));
        assert_eq!(api.policy(), Some(SYSTEM));
    }
}
