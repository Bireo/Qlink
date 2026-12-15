//! Strictly-ordered 0-RTT companion datagram + reliable stream input deduplication window (R8).
//!
//! Guarantees under arbitrary packet loss, duplication, and reordering:
//! - Contiguous 0-RTT companion datagrams (`0x27`) inject immediately (0ms wait).
//! - Out-of-order datagrams ahead of a missing sequence NEVER reorder keystrokes/clicks:
//!   they wait in a bounded reorder window until the reliable `Bi-Stream 2 (+10)` copy fills the gap.
//! - Redundant reliable copies of already-injected 0-RTT events are deduplicated cleanly (0 duplicates).

use qlink_proto::control::{InputEvent, InputKind, KeyEvent, MouseButton, MouseMoveAbs};
use qlink_proto::media::{
    FastDiscreteInputDatagram, DISCRETE_KIND_KEY, DISCRETE_KIND_MOUSE_BUTTON,
};
use std::collections::BTreeMap;

const MAX_REORDER_WINDOW: usize = 64;

/// Dedicated QUIC auxiliary Bi-Stream discriminator for v2.2 high-priority (+10) input stream.
pub const STREAM_INPUT_V2: u8 = 0x04;
/// Dedicated QUIC auxiliary Bi-Stream discriminator for v2.3 high-priority (+8) ordered tear-free audio stream.
pub const STREAM_AUDIO_V2: u8 = 0x05;

/// Strictly ordered deduplicator for discrete keyboard and mouse-button input events.
#[derive(Debug, Default)]
pub struct DiscreteInputSequencer {
    next_expected: Option<u32>,
    buffered: BTreeMap<u32, (Option<(f32, f32)>, InputEvent)>,
    /// Counters for telemetry / red-team verification.
    pub fast_path_hits: u64,
    pub reliable_recoveries: u64,
    pub duplicates_dropped: u64,
}

impl DiscreteInputSequencer {
    /// Returns true if `a` is strictly before `b` in modular u32 sequence space (excluding 0).
    #[inline]
    fn seq_lt(a: u32, b: u32) -> bool {
        a != b && b.wrapping_sub(a) < 0x8000_0000
    }

    #[inline]
    fn next_non_zero(seq: u32) -> u32 {
        let n = seq.wrapping_add(1);
        if n == 0 {
            1
        } else {
            n
        }
    }

    fn datagram_to_input(dg: FastDiscreteInputDatagram) -> Option<(Option<(f32, f32)>, InputEvent)> {
        let kind = match dg.ev_type {
            DISCRETE_KIND_KEY => InputKind::Key(KeyEvent {
                vk_code: dg.code,
                scan_code: dg.scan_code as u32,
                pressed: dg.pressed,
                extended: dg.extended,
                input_seq: dg.input_seq,
            }),
            DISCRETE_KIND_MOUSE_BUTTON => InputKind::MouseButton(MouseButton {
                button: dg.code,
                pressed: dg.pressed,
                input_seq: dg.input_seq,
            }),
            _ => return None,
        };
        let pos = if dg.ev_type == DISCRETE_KIND_MOUSE_BUTTON { dg.pos } else { None };
        Some((pos, InputEvent { event: Some(kind) }))
    }

    fn push_event_with_opt_pos(out: &mut Vec<InputEvent>, pos: Option<(f32, f32)>, ev: InputEvent) {
        if let Some((x, y)) = pos {
            out.push(InputEvent {
                event: Some(InputKind::MouseAbs(MouseMoveAbs { x, y, seq: 0 })),
            });
        }
        out.push(ev);
    }

    fn extract_seq(ev: &InputEvent) -> u32 {
        match ev.event {
            Some(InputKind::Key(ref k)) => k.input_seq,
            Some(InputKind::MouseButton(ref b)) => b.input_seq,
            _ => 0,
        }
    }

    fn flush_contiguous(&mut self, out: &mut Vec<InputEvent>) {
        while let Some(expect) = self.next_expected {
            if let Some((pos, ev)) = self.buffered.remove(&expect) {
                self.fast_path_hits = self.fast_path_hits.saturating_add(1);
                Self::push_event_with_opt_pos(out, pos, ev);
                self.next_expected = Some(Self::next_non_zero(expect));
            } else {
                break;
            }
        }
    }

    /// Processes a 0-RTT companion datagram (`0x27`).
    /// Never emits out-of-order events; injects immediately when `input_seq == next_expected`.
    pub fn push_datagram(&mut self, dg: FastDiscreteInputDatagram) -> Vec<InputEvent> {
        let mut out = Vec::new();
        if dg.input_seq == 0 {
            return out;
        }
        let Some((pos, ev)) = Self::datagram_to_input(dg) else {
            return out;
        };
        let expect = *self.next_expected.get_or_insert(1);
        if dg.input_seq == expect {
            self.fast_path_hits = self.fast_path_hits.saturating_add(1);
            Self::push_event_with_opt_pos(&mut out, pos, ev);
            self.next_expected = Some(Self::next_non_zero(expect));
            self.flush_contiguous(&mut out);
        } else if Self::seq_lt(dg.input_seq, expect) {
            self.duplicates_dropped = self.duplicates_dropped.saturating_add(1);
        } else {
            // Future datagram arrived ahead of a lost/delayed earlier event: buffer strictly!
            let ahead = dg.input_seq.wrapping_sub(expect);
            if ahead <= MAX_REORDER_WINDOW as u32 && self.buffered.len() < MAX_REORDER_WINDOW {
                self.buffered.entry(dg.input_seq).or_insert((pos, ev));
            }
        }
        out
    }

    /// Processes an event from reliable `Bi-Stream 2 (+10)` or legacy Control Stream 0.
    pub fn push_reliable(&mut self, ev: InputEvent) -> Vec<InputEvent> {
        let seq = Self::extract_seq(&ev);
        if seq == 0 {
            // Unsequenced / legacy event (MouseAbs, MouseRel, MouseWheel, TextInput, Gamepad, or v1 peer)
            return vec![ev];
        }
        let mut out = Vec::new();
        let expect = *self.next_expected.get_or_insert(seq);
        if Self::seq_lt(seq, expect) {
            // Already delivered early via 0-RTT companion datagram!
            self.duplicates_dropped = self.duplicates_dropped.saturating_add(1);
            return out;
        }
        if seq == expect {
            self.reliable_recoveries = self.reliable_recoveries.saturating_add(1);
            self.buffered.remove(&seq);
            out.push(ev);
            self.next_expected = Some(Self::next_non_zero(expect));
            self.flush_contiguous(&mut out);
            return out;
        }
        // Reliable stream skipped ahead (e.g. caller jumped seq): drain anything earlier, then emit.
        let earlier: Vec<u32> = self
            .buffered
            .keys()
            .copied()
            .filter(|&k| Self::seq_lt(k, seq))
            .collect();
        for k in earlier {
            if let Some((pos, b)) = self.buffered.remove(&k) {
                Self::push_event_with_opt_pos(&mut out, pos, b);
            }
        }
        self.buffered.remove(&seq);
        self.reliable_recoveries = self.reliable_recoveries.saturating_add(1);
        out.push(ev);
        self.next_expected = Some(Self::next_non_zero(seq));
        self.flush_contiguous(&mut out);
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn red_team_ordered_0rtt_and_reliable_under_15pct_loss_and_reorder_zero_errors() {
        let mut seq = DiscreteInputSequencer::default();
        let mut delivered: Vec<u32> = Vec::new();

        // Deterministic PRNG (xorshift64) simulating 15% datagram loss + out-of-order datagram burst
        // while reliable Bi-Stream 2 delivers in-order 2-3 events later.
        let mut rng = 0x5EED_CAFE_BABE_1234u64;
        let mut next_rand = || -> u64 {
            rng ^= rng << 13;
            rng ^= rng >> 7;
            rng ^= rng << 17;
            rng
        };

        let mut reliable_in_flight: std::collections::VecDeque<(u32, InputEvent)> =
            std::collections::VecDeque::new();
        let mut dgram_reorder_hold: Vec<FastDiscreteInputDatagram> = Vec::new();

        for i in 1u32..=10_000 {
            let pressed = i % 2 == 1;
            let vk = 0x41 + (i % 26);
            let dg = FastDiscreteInputDatagram::key(i, vk, 0x1E, pressed, false);
            let rel = InputEvent {
                event: Some(InputKind::Key(KeyEvent {
                    vk_code: vk,
                    scan_code: 0x1E,
                    pressed,
                    extended: false,
                    input_seq: i,
                })),
            };
            reliable_in_flight.push_back((i, rel));

            let r = next_rand() % 100;
            if r < 15 {
                // 15% datagram dropped!
            } else if r < 30 {
                // 15% datagram delayed/reordered!
                dgram_reorder_hold.push(dg);
            } else {
                // 70% datagram arrives immediately in 0-RTT!
                for ev in seq.push_datagram(dg) {
                    delivered.push(DiscreteInputSequencer::extract_seq(&ev));
                }
            }

            if dgram_reorder_hold.len() >= 3 {
                // Deliver held datagrams in reverse order!
                while let Some(late_dg) = dgram_reorder_hold.pop() {
                    for ev in seq.push_datagram(late_dg) {
                        delivered.push(DiscreteInputSequencer::extract_seq(&ev));
                    }
                }
            }

            // Reliable Bi-Stream 2 arrives 4 events behind 0-RTT datagrams
            if reliable_in_flight.len() > 4 {
                let (_, rel_ev) = reliable_in_flight.pop_front().unwrap();
                for ev in seq.push_reliable(rel_ev) {
                    delivered.push(DiscreteInputSequencer::extract_seq(&ev));
                }
            }
        }

        // Flush remaining delayed datagrams & reliable events
        for late_dg in dgram_reorder_hold.drain(..) {
            for ev in seq.push_datagram(late_dg) {
                delivered.push(DiscreteInputSequencer::extract_seq(&ev));
            }
        }
        while let Some((_, rel_ev)) = reliable_in_flight.pop_front() {
            for ev in seq.push_reliable(rel_ev) {
                delivered.push(DiscreteInputSequencer::extract_seq(&ev));
            }
        }

        assert_eq!(delivered.len(), 10_000, "zero lost & zero duplicate keys");
        for (idx, &s) in delivered.iter().enumerate() {
            assert_eq!(s, (idx + 1) as u32, "strict causal ordering violated at index {idx}");
        }
        assert!(seq.fast_path_hits > 5_000, "0-RTT fast path must handle majority of keys");
        assert!(seq.reliable_recoveries > 1_000, "reliable stream must recover dropped 0-RTT keys");
        assert!(seq.duplicates_dropped > 5_000, "duplicates must be cleanly deduplicated");
    }

    #[test]
    fn mouse_button_datagram_with_pos_emits_mouse_abs_before_click_and_dedups_reliable() {
        let mut seq = DiscreteInputSequencer::default();
        let dg = FastDiscreteInputDatagram::mouse_button_at(1, 1, true, Some((0.42, 0.73)));
        let out = seq.push_datagram(dg);
        assert_eq!(out.len(), 2, "must emit causal MouseAbs then MouseButton atomically");
        match &out[0].event {
            Some(InputKind::MouseAbs(m)) => {
                assert!((m.x - 0.42).abs() < 1e-5);
                assert!((m.y - 0.73).abs() < 1e-5);
            }
            other => panic!("expected MouseAbs first, got {other:?}"),
        }
        assert!(matches!(
            &out[1].event,
            Some(InputKind::MouseButton(b)) if b.button == 1 && b.pressed && b.input_seq == 1
        ));

        // Reliable Bi-Stream 2 copy of the same click must be deduplicated cleanly
        let rel_dup = seq.push_reliable(InputEvent {
            event: Some(InputKind::MouseButton(MouseButton {
                button: 1,
                pressed: true,
                input_seq: 1,
            })),
        });
        assert!(rel_dup.is_empty());
        assert_eq!(seq.duplicates_dropped, 1);
    }
}
