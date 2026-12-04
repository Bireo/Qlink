//! Receiver-side jitter buffer and packet-loss concealment for the 20 ms audio stream.
//!
//! QUIC Unreliable Datagrams may arrive out of order or not at all. Playing them in
//! arrival order reverses syllables; dropping them leaves 20 ms holes. This buffer
//! reorders by `seq`, holds an adaptive depth of 20..120 ms, and fills a gap by
//! repeating the previous frame with a short fade instead of digital silence —
//! silence is what makes a lost packet audible as a click.

use crate::audio::AUDIO_FRAME_SAMPLES;
use std::collections::BTreeMap;
use std::time::{Duration, Instant};

pub const FRAME_MS: u32 = 20;
/// Interleaved stereo samples in one 20 ms frame (960 frames × 2 channels).
pub const FRAME_SAMPLES: usize = AUDIO_FRAME_SAMPLES * 2;
const MAX_FRAMES: usize = 8;
/// A jump this large is a re-sync (session restart / u32 wrap), not loss.
const RESYNC_GAP: u32 = 256;
/// After this many consecutive concealed frames, jump to the newest frame instead of
/// smearing the last one forever.
const MAX_CONCEAL_RUN: u32 = 5;
/// Concealment only makes sense for an isolated loss. The Host deliberately stops sending
/// after ~6 silent frames (a game cutscene, a music gap, nobody talking), so the next packet
/// can arrive with a large sequence jump while the listener has already heard real silence.
/// Once that much wall-clock time has passed since the last real frame, resync instead of
/// smearing the old sound across the pause.
const CONCEAL_MAX_WALL: Duration = Duration::from_millis(120);

pub struct AudioJitterBuffer {
    frames: BTreeMap<u32, Vec<i16>>,
    /// `None` until the first frame has waited `depth`: only then do we know which
    /// sequence number is the oldest of the opening burst.
    next_seq: Option<u32>,
    depth: Duration,
    last_pcm: Vec<i16>,
    first_push: Option<Instant>,
    /// When the last *real* frame was released for playback.
    last_play_at: Option<Instant>,
    conceal_run: u32,
}

impl Default for AudioJitterBuffer {
    fn default() -> Self {
        Self {
            frames: BTreeMap::new(),
            next_seq: None,
            depth: Duration::from_millis(u64::from(FRAME_MS)),
            last_pcm: vec![0; FRAME_SAMPLES],
            first_push: None,
            last_play_at: None,
            conceal_run: 0,
        }
    }
}

impl AudioJitterBuffer {
    pub fn new() -> Self {
        Self::default()
    }

    /// Adaptive depth: one frame on a clean link, up to 120 ms when jitter demands it.
    pub fn set_jitter(&mut self, jitter_ms: f32) {
        let ms = ((jitter_ms * 2.0) as u64).clamp(u64::from(FRAME_MS), 120);
        self.depth = Duration::from_millis(ms);
    }

    pub fn depth_ms(&self) -> u32 {
        self.depth.as_millis() as u32
    }

    /// How many frames are currently held (diagnostics).
    pub fn buffered(&self) -> usize {
        self.frames.len()
    }

    fn conceal(&mut self) -> Vec<i16> {
        // Repeat the last frame with a short fade so the seam is not a click.
        // Digital silence is what makes a lost packet audible as a dropout.
        let mut out = self.last_pcm.clone();
        let ramp = 48usize.min(out.len() / 2);
        for i in 0..ramp {
            let g = 1.0 - (i as f32 / ramp as f32) * 0.25;
            out[i * 2] = (out[i * 2] as f32 * g) as i16;
            out[i * 2 + 1] = (out[i * 2 + 1] as f32 * g) as i16;
        }
        self.conceal_run = self.conceal_run.saturating_add(1);
        out
    }

    /// Pushes one decoded frame; returns whatever became playable, in sequence order.
    pub fn push(&mut self, seq: u32, pcm: Vec<i16>, now: Instant) -> Vec<Vec<i16>> {
        self.first_push.get_or_insert(now);
        if let Some(expect) = self.next_seq {
            let d = seq.wrapping_sub(expect);
            // Half-range sequence comparison: `d` in 1..2^31 is ahead of us, anything in
            // 2^31..=u32::MAX is *behind* us. A late or duplicated datagram must be dropped:
            // buffering it would later be replayed after a concealment jump and rewind the
            // stream, which is exactly the "syllables backwards" symptom this buffer exists
            // to prevent.
            if d >= 0x8000_0000 {
                return Vec::new();
            }
            if d >= RESYNC_GAP {
                // Genuine jump forward (session restart): resync rather than stall forever.
                self.next_seq = Some(seq);
                self.frames.clear();
                self.conceal_run = 0;
            }
        }
        self.frames.entry(seq).or_insert(pcm);
        self.conceal_run = 0;
        while self.frames.len() > MAX_FRAMES {
            let Some(k) = self.frames.keys().next().copied() else {
                break;
            };
            self.frames.remove(&k);
        }
        self.drain_ready(now)
    }

    /// Releases every frame that has waited at least `depth`, concealing gaps.
    pub fn drain_ready(&mut self, now: Instant) -> Vec<Vec<i16>> {
        let mut out = Vec::new();
        if self.next_seq.is_none() {
            let Some(started) = self.first_push else {
                return out;
            };
            if now.saturating_duration_since(started) < self.depth {
                return out;
            }
            // The opening burst has settled: the oldest buffered sequence is the start.
            let Some(&lowest) = self.frames.keys().next() else {
                return out;
            };
            self.next_seq = Some(lowest);
        }
        loop {
            let Some(expect) = self.next_seq else {
                break;
            };
            if let Some(pcm) = self.frames.remove(&expect) {
                self.last_pcm = pcm.clone();
                self.last_play_at = Some(now);
                out.push(pcm);
                self.next_seq = Some(expect.wrapping_add(1));
                continue;
            }
            // Gap: only conceal once the newest buffered frame has waited past `depth`.
            let Some((&newest, _)) = self.frames.iter().next_back() else {
                break;
            };
            let waited = u64::from(newest.wrapping_sub(expect)) * u64::from(FRAME_MS);
            if Duration::from_millis(waited) < self.depth {
                break;
            }
            let pause_elapsed = self
                .last_play_at
                .is_some_and(|t| now.saturating_duration_since(t) >= CONCEAL_MAX_WALL);
            if pause_elapsed {
                // Host silence pause: resync directly to the earliest fresh frame instead of
                // smearing stale audio across a pause the listener already heard as silence.
                let Some((&earliest, _)) = self.frames.iter().next() else {
                    break;
                };
                self.next_seq = Some(earliest);
                self.conceal_run = 0;
                continue;
            }
            if self.conceal_run >= MAX_CONCEAL_RUN {
                // Long outage: jump to the newest frame instead of smearing the last one.
                // Drop anything older than it first — belt and braces, so a skipped frame can
                // never be left buffered behind `next_seq` where the next gap calculation would
                // read a huge wrapped distance and smear its way back to it.
                self.frames.retain(|&k, _| k.wrapping_sub(newest) < 0x8000_0000);
                self.next_seq = Some(newest);
                self.conceal_run = 0;
                continue;
            }
            out.push(self.conceal());
            self.next_seq = Some(expect.wrapping_add(1));
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_late_duplicate_is_dropped_and_never_rewinds_playback() {
        let mut jb = AudioJitterBuffer::new();
        let t0 = Instant::now();
        let mut out = jb.push(1, vec![100; FRAME_SAMPLES], t0);
        out.extend(jb.drain_ready(t0 + Duration::from_millis(40)));
        // seq 1 shows up again, late: it must be dropped, not buffered for a replay.
        out.extend(jb.push(1, vec![999; FRAME_SAMPLES], t0 + Duration::from_millis(60)));
        out.extend(jb.push(2, vec![200; FRAME_SAMPLES], t0 + Duration::from_millis(70)));
        out.extend(jb.drain_ready(t0 + Duration::from_millis(200)));
        let values: Vec<i16> = out.iter().map(|c| c[0]).collect();
        assert_eq!(
            values,
            vec![100, 200],
            "a late duplicate must be dropped, not replayed out of order"
        );
    }

    #[test]
    fn playback_never_goes_backwards_after_a_long_outage() {
        let mut jb = AudioJitterBuffer::new();
        let t0 = Instant::now();
        let mut out = jb.push(1, vec![1; FRAME_SAMPLES], t0);
        out.extend(jb.drain_ready(t0 + Duration::from_millis(40)));
        // A long gap, then frames arrive again.
        for (i, seq) in (20u32..=25).enumerate() {
            out.extend(jb.push(
                seq,
                vec![seq as i16; FRAME_SAMPLES],
                t0 + Duration::from_millis(60 + i as u64 * 10),
            ));
        }
        out.extend(jb.drain_ready(t0 + Duration::from_millis(900)));
        let values: Vec<i16> = out.iter().map(|c| c[0]).collect();
        assert_eq!(values.first(), Some(&1));
        assert_eq!(values.last(), Some(&25), "must end on the newest real frame");
        let real: Vec<i16> = values.iter().copied().filter(|&v| v >= 20).collect();
        assert_eq!(
            real,
            vec![20, 21, 22, 23, 24, 25],
            "real frames must play in order, exactly once each"
        );
    }

    #[test]
    fn depth_is_never_below_one_frame() {
        let mut jb = AudioJitterBuffer::new();
        jb.set_jitter(-5.0);
        assert_eq!(jb.depth_ms(), FRAME_MS);
    }

    #[test]
    fn concealment_repeats_the_last_frame_instead_of_silence() {
        let mut jb = AudioJitterBuffer::new();
        let t0 = Instant::now();
        let mut out = jb.push(1, vec![1000; FRAME_SAMPLES], t0);
        out.extend(jb.drain_ready(t0 + Duration::from_millis(40)));
        // seq 2 never arrives; seq 3 does.
        out.extend(jb.push(3, vec![3000; FRAME_SAMPLES], t0 + Duration::from_millis(50)));
        out.extend(jb.drain_ready(t0 + Duration::from_millis(200)));
        assert_eq!(out.len(), 3, "1 + concealed gap + 3");
        assert_eq!(out[0][0], 1000);
        assert_ne!(out[1][0], 0, "concealment must not be digital silence");
        assert_eq!(out[2][0], 3000);
    }

    #[test]
    fn silence_pause_resyncs_without_smearing_old_audio() {
        let mut jb = AudioJitterBuffer::new();
        let t0 = Instant::now();
        let mut out = jb.push(1, vec![1000; FRAME_SAMPLES], t0);
        out.extend(jb.drain_ready(t0 + Duration::from_millis(40)));
        assert_eq!(out.len(), 1);
        assert_eq!(out[0][0], 1000);

        // Host stops sending during a 500 ms silence pause while `seq` keeps advancing.
        // When audio resumes at seq 26, it must play immediately with zero concealed frames.
        let resumed = jb.push(
            26,
            vec![2600; FRAME_SAMPLES],
            t0 + Duration::from_millis(540),
        );
        let values: Vec<i16> = resumed.iter().map(|c| c[0]).collect();
        assert_eq!(
            values,
            vec![2600],
            "resuming after a silence pause must resync directly without smearing old audio"
        );
    }
}
