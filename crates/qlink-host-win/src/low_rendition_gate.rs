//! A Low rendition consumes a shared source frame's IDR request only after
//! its own encoder has actually produced a non-empty keyframe. Source tags
//! can remain set on last_valid_meta while the input ring is idle.
#[derive(Default)]
pub(crate) struct LowRenditionIdrGate {
    source_seq: Option<u64>,
    source_consumed: bool,
    pending_local: bool,
}

impl LowRenditionIdrGate {
    pub(crate) fn needs_idr(&mut self, seq: u64, source_force: bool, local_force: bool) -> bool {
        // Equality, not greater-than: ring generation is independent per
        // attachment, and a u64 sequence wrapping to zero is a fresh frame.
        if self.source_seq != Some(seq) {
            self.source_seq = Some(seq);
            self.source_consumed = false;
        }
        self.pending_local |= local_force;
        self.pending_local || (source_force && !self.source_consumed)
    }

    pub(crate) fn finish_attempt(
        &mut self, seq: u64, source_force: bool, requested_idr: bool, emitted_keyframe: bool,
    ) {
        if !requested_idr {
            return;
        }
        if emitted_keyframe {
            if source_force && self.source_seq == Some(seq) {
                self.source_consumed = true;
            }
            self.pending_local = false;
        } else {
            // A local request, source request or forced reconfiguration must
            // survive an empty encode/non-keyframe result and source changes.
            self.pending_local = true;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn one_successful_keyframe_consumes_repeated_source_tag() {
        let mut gate = LowRenditionIdrGate::default();
        let mut requested = 0;
        for _ in 0..100 {
            let want = gate.needs_idr(41, true, false);
            requested += usize::from(want);
            gate.finish_attempt(41, true, want, want);
        }
        assert_eq!(requested, 1);
        assert!(gate.needs_idr(42, true, false));
    }

    #[test]
    fn failure_keeps_source_request_even_if_source_changes() {
        let mut gate = LowRenditionIdrGate::default();
        assert!(gate.needs_idr(41, true, false));
        gate.finish_attempt(41, true, true, false);
        assert!(gate.needs_idr(41, true, false));
        gate.finish_attempt(41, true, true, false);
        assert!(gate.needs_idr(42, false, false));
        gate.finish_attempt(42, false, true, true);
        assert!(!gate.needs_idr(42, false, false));
        assert!(gate.needs_idr(42, true, false));
    }

    #[test]
    fn new_local_request_ignores_consumed_source_and_survives_failure() {
        let mut gate = LowRenditionIdrGate::default();
        assert!(gate.needs_idr(9, true, false));
        gate.finish_attempt(9, true, true, true);
        assert!(!gate.needs_idr(9, true, false));
        assert!(gate.needs_idr(9, true, true));
        gate.finish_attempt(9, true, true, false);
        assert!(gate.needs_idr(9, true, false));
        gate.finish_attempt(9, true, true, true);
        assert!(!gate.needs_idr(9, true, false));
    }

    #[test]
    fn wrapping_sequence_is_fresh_and_late_same_seq_tag_is_not_lost() {
        let mut gate = LowRenditionIdrGate::default();
        assert!(gate.needs_idr(u64::MAX, true, false));
        gate.finish_attempt(u64::MAX, true, true, true);
        assert!(!gate.needs_idr(u64::MAX, true, false));
        assert!(gate.needs_idr(0, true, false));
        gate.finish_attempt(0, true, true, true);
        assert!(!gate.needs_idr(1, false, false));
        assert!(gate.needs_idr(1, true, false));
    }
}
