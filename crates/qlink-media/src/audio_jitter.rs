//! Receiver-side jitter buffer and packet-loss concealment for the 20 ms audio stream.
//!
//! QUIC Unreliable Datagrams may arrive out of order or not at all. Playing them in
//! arrival order reverses syllables; dropping them leaves 20 ms holes. This buffer
//! reorders by `seq`, holds an adaptive depth of 20..120 ms, and fills a gap by
//! repeating the previous frame with a short fade instead of digital silence —
//! silence is what makes a lost packet audible as a click.

use crate::audio::{
    decode_stereo_adpcm, AudioXorFecDecoder, OpusStereoDecoder, AUDIO_FEC_GROUP_SIZE,
    AUDIO_FRAME_SAMPLES,
};
use std::collections::BTreeMap;
use std::time::{Duration, Instant};

pub const FRAME_MS: u32 = 20;
/// Interleaved stereo samples in one 20 ms frame (960 frames × 2 channels).
pub const FRAME_SAMPLES: usize = AUDIO_FRAME_SAMPLES * 2;
const MAX_FRAMES: usize = 8;
/// Expanded buffer capacity (280ms) for `OrderedAudioReceiver` to absorb Wi-Fi/5G burst arrivals.
const ORDERED_MAX_FRAMES: usize = 14;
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

    /// Adaptive depth: one frame (20ms) on a clean link, up to 180ms when 4G HARQ jitter demands it.
    pub fn set_jitter(&mut self, jitter_ms: f32) {
        let ms = ((jitter_ms * 2.0) as u64).clamp(u64::from(FRAME_MS), 180);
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
        // Repeat the last frame with progressive attenuation (decaying smoothly across consecutive
        // losses instead of holding full-scale periodic amplitude that causes buzzing).
        let mut out = self.last_pcm.clone();
        let base_attenuation = 0.78f32.powi(self.conceal_run.min(5) as i32);
        let ramp = 48usize.min(out.len() / 2);
        for (i, pair) in out.chunks_exact_mut(2).enumerate() {
            let fade = if i < ramp {
                1.0 - (i as f32 / ramp as f32) * 0.25
            } else {
                0.75
            };
            let g = base_attenuation * fade;
            pair[0] = (pair[0] as f32 * g) as i16;
            pair[1] = (pair[1] as f32 * g) as i16;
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

#[derive(Clone)]
enum EncodedFrame {
    Opus(Vec<u8>),
    Adpcm(Vec<u8>),
}

/// Ordered audio receiver combining XOR-FEC recovery, jitter buffering, and strictly
/// sequence-ordered stateful Opus decoding + native Opus PLC.
///
/// Decoding encoded Opus packets *only* in ascending `seq` order inside `drain_ready`
/// eliminates out-of-order XOR-FEC corruption of the stateful Opus decoder's MDCT state.
pub struct OrderedAudioReceiver {
    frames: BTreeMap<u32, (EncodedFrame, Option<u32>)>,
    last_output_tick: Option<u32>,
    next_seq: Option<u32>,
    depth: Duration,
    first_push: Option<Instant>,
    last_play_at: Option<Instant>,
    /// Wall-clock instant when the current missing `next_seq` gap was first observed.
    gap_since: Option<Instant>,
    /// True once Opus packets are flowing so gap waits allow XOR-FEC parity to arrive.
    opus_stream: bool,
    /// Dynamically observed Opus XOR-FEC group size (2 for 2+1 low-latency, 4 for legacy 4+1).
    opus_fec_group_size: usize,
    /// True once ADPCM 2+1 XOR-FEC parity packets are observed so gap waits allow 20ms+jitter parity arrival.
    adpcm_fec_active: bool,
    conceal_run: u32,
    opus_dec: Option<OpusStereoDecoder>,
    opus_fec: AudioXorFecDecoder,
    adpcm_fec: AudioXorFecDecoder,
    fallback_pcm: Vec<i16>,
    last_arrival: Option<(Instant, u32)>,
    jitter_ms: f64,
    fec_recovered_frames: u64,
    plc_frames: u64,
}

impl Default for OrderedAudioReceiver {
    fn default() -> Self {
        Self::new()
    }
}

impl OrderedAudioReceiver {
    pub fn new() -> Self {
        Self {
            frames: BTreeMap::new(),
            last_output_tick: None,
            next_seq: None,
            depth: Duration::from_millis(u64::from(FRAME_MS)),
            first_push: None,
            last_play_at: None,
            gap_since: None,
            opus_stream: false,
            opus_fec_group_size: AUDIO_FEC_GROUP_SIZE,
            adpcm_fec_active: false,
            conceal_run: 0,
            opus_dec: OpusStereoDecoder::new().ok(),
            opus_fec: AudioXorFecDecoder::new(),
            adpcm_fec: AudioXorFecDecoder::new(),
            fallback_pcm: vec![0; FRAME_SAMPLES],
            last_arrival: None,
            jitter_ms: 0.0,
            fec_recovered_frames: 0,
            plc_frames: 0,
        }
    }

    pub fn buffered(&self) -> usize {
        self.frames.len()
    }

    pub fn fec_recovered_frames(&self) -> u64 {
        self.fec_recovered_frames
    }

    pub fn plc_frames(&self) -> u64 {
        self.plc_frames
    }

    /// Signed jitter-buffer fill error (`actual_buffered_ms - target_depth_ms`) for M3 drift resampling.
    pub fn buffer_error_ms(&self) -> f64 {
        let actual_ms = (self.frames.len() as f64) * f64::from(FRAME_MS);
        let target_ms = self.depth.as_secs_f64() * 1000.0;
        actual_ms - target_ms
    }

    fn observe_arrival(&mut self, ts_48k: u32, now: Instant) {
        if let Some((prev_at, prev_ts)) = self.last_arrival {
            let arrival_ms = now.saturating_duration_since(prev_at).as_secs_f64() * 1000.0;
            let ts_ms = f64::from(ts_48k.wrapping_sub(prev_ts)) / 48.0;
            let dev = (arrival_ms - ts_ms).abs();
            if dev < 500.0 {
                // Fast attack / slow decay EWMA so a Wi-Fi/5G jitter bump opens cushion immediately
                // and holds it steady instead of snapping back down and chopping on the next spike.
                if dev > self.jitter_ms {
                    self.jitter_ms = self.jitter_ms * 0.75 + dev * 0.25;
                } else {
                    self.jitter_ms = self.jitter_ms * 0.96 + dev * 0.04;
                }
                let ms = ((self.jitter_ms * 2.2 + 12.0) as u64).clamp(25, 140);
                self.depth = Duration::from_millis(ms);
            }
        }
        self.last_arrival = Some((now, ts_48k));
    }

    /// Timestamp of the last PCM block emitted by the most recent drain.
    /// Recovered data and concealment have no original packet timestamp.
    pub fn last_output_tick_48k(&self) -> Option<u32> {
        self.last_output_tick
    }

    fn oldest_seq(&self) -> Option<u32> {
        // The bounded reorder window may straddle u32::MAX.
        self.frames.keys().copied().reduce(|oldest, seq| {
            if seq.wrapping_sub(oldest) > i32::MAX as u32 { seq } else { oldest }
        })
    }

    fn insert_encoded(&mut self, seq: u32, frame: EncodedFrame, tick: Option<u32>, now: Instant) {
        self.first_push.get_or_insert(now);
        if let Some(expect) = self.next_seq {
            let d = seq.wrapping_sub(expect);
            if d >= 0x8000_0000 {
                return;
            }
            if d >= RESYNC_GAP {
                self.next_seq = Some(seq);
                self.frames.clear();
                self.gap_since = None;
                self.conceal_run = 0;
                if let Ok(fresh) = OpusStereoDecoder::new() {
                    self.opus_dec = Some(fresh);
                }
            }
        }
        // A delayed original can supply the timestamp of an as-yet unplayed repair.
        let entry = self.frames.entry(seq).or_insert((frame, tick));
        if entry.1.is_none() {
            entry.1 = tick;
        }
        while self.frames.len() > ORDERED_MAX_FRAMES {
            let Some(k) = self.oldest_seq() else {
                break;
            };
            self.frames.remove(&k);
        }
    }

    /// Feeds one incoming audio packet (`MEDIA_AUDIO_OPUS`, `MEDIA_AUDIO_OPUS_FEC`, or `MEDIA_AUDIO_ADPCM`)
    /// and returns playable 48kHz stereo PCM frames in strict sequence order.
    pub fn push_packet(
        &mut self,
        kind: u8,
        seq: u32,
        ts_48k: u32,
        payload: &[u8],
        now: Instant,
    ) -> Vec<Vec<i16>> {
        self.last_output_tick = None;
        if kind == qlink_proto::media::MEDIA_AUDIO_OPUS_FEC {
            self.opus_stream = true;
            if payload.len() >= 5 {
                let g = usize::from(payload[4]).clamp(2, 8);
                self.opus_fec_group_size = g;
            }
            if let Some((rec_seq, rec_payload)) = self.opus_fec.push_parity(payload) {
                let not_late = self
                    .next_seq
                    .is_none_or(|exp| rec_seq.wrapping_sub(exp) < 0x8000_0000);
                if not_late && !self.frames.contains_key(&rec_seq) {
                    self.fec_recovered_frames = self.fec_recovered_frames.saturating_add(1);
                }
                self.insert_encoded(rec_seq, EncodedFrame::Opus(rec_payload), None, now);
            }
            return self.drain_ready(now);
        }
        if kind == qlink_proto::media::MEDIA_AUDIO_OPUS {
            self.opus_stream = true;
            self.observe_arrival(ts_48k, now);
            if let Some((rec_seq, rec_payload)) = self.opus_fec.push_data(seq, payload) {
                let not_late = self
                    .next_seq
                    .is_none_or(|exp| rec_seq.wrapping_sub(exp) < 0x8000_0000);
                if not_late && !self.frames.contains_key(&rec_seq) {
                    self.fec_recovered_frames = self.fec_recovered_frames.saturating_add(1);
                }
                self.insert_encoded(rec_seq, EncodedFrame::Opus(rec_payload), None, now);
            }
            self.insert_encoded(seq, EncodedFrame::Opus(payload.to_vec()), Some(ts_48k), now);
            return self.drain_ready(now);
        }
        if kind == qlink_proto::media::MEDIA_AUDIO_ADPCM_FEC {
            self.adpcm_fec_active = true;
            if let Some((rec_seq, rec_payload)) = self.adpcm_fec.push_parity(payload) {
                let not_late = self
                    .next_seq
                    .is_none_or(|exp| rec_seq.wrapping_sub(exp) < 0x8000_0000);
                if not_late && !self.frames.contains_key(&rec_seq) {
                    self.fec_recovered_frames = self.fec_recovered_frames.saturating_add(1);
                }
                self.insert_encoded(rec_seq, EncodedFrame::Adpcm(rec_payload), None, now);
            }
            return self.drain_ready(now);
        }
        if kind == qlink_proto::media::MEDIA_AUDIO_ADPCM {
            self.observe_arrival(ts_48k, now);
            if let Some((rec_seq, rec_payload)) = self.adpcm_fec.push_data(seq, payload) {
                let not_late = self
                    .next_seq
                    .is_none_or(|exp| rec_seq.wrapping_sub(exp) < 0x8000_0000);
                if not_late && !self.frames.contains_key(&rec_seq) {
                    self.fec_recovered_frames = self.fec_recovered_frames.saturating_add(1);
                }
                self.insert_encoded(rec_seq, EncodedFrame::Adpcm(rec_payload), None, now);
            }
            self.insert_encoded(seq, EncodedFrame::Adpcm(payload.to_vec()), Some(ts_48k), now);
            return self.drain_ready(now);
        }
        Vec::new()
    }

    pub fn drain_ready(&mut self, now: Instant) -> Vec<Vec<i16>> {
        self.last_output_tick = None;
        let mut out = Vec::new();
        if self.next_seq.is_none() {
            let Some(started) = self.first_push else {
                return out;
            };
            if now.saturating_duration_since(started) < self.depth {
                return out;
            }
            let Some(lowest) = self.oldest_seq() else {
                return out;
            };
            self.next_seq = Some(lowest);
        }
        loop {
            let Some(expect) = self.next_seq else {
                break;
            };
            if let Some((frame, tick)) = self.frames.remove(&expect) {
                let decoded = match frame {
                    EncodedFrame::Opus(pkt) => self.opus_dec.as_mut().and_then(|d| d.decode_packet(&pkt)),
                    EncodedFrame::Adpcm(pkt) => decode_stereo_adpcm(&pkt),
                };
                if let Some(pcm) = decoded {
                    self.last_output_tick = tick;
                    self.fallback_pcm.clone_from(&pcm);
                    self.last_play_at = Some(now);
                    self.gap_since = None;
                    self.conceal_run = 0;
                    out.push(pcm);
                }
                self.next_seq = Some(expect.wrapping_add(1));
                continue;
            }
            let Some(newest) = self.frames.keys().copied().max_by_key(|seq| seq.wrapping_sub(expect)) else {
                break;
            };
            let gap_span = newest.wrapping_sub(expect);
            let gap_start = *self.gap_since.get_or_insert(now);
            let pause_elapsed = self
                .last_play_at
                .is_some_and(|t| gap_start.saturating_duration_since(t) >= CONCEAL_MAX_WALL);
            if pause_elapsed {
                let Some(earliest) = self.oldest_seq() else {
                    break;
                };
                let jumped = earliest.wrapping_sub(expect);
                self.next_seq = Some(earliest);
                self.gap_since = None;
                // Always reset stateful Opus decoder after any real pause jump (>2 frames) or
                // prior PLC run so MDCT overlap-add state stays cleanly aligned with the Host!
                if self.conceal_run > 0 || jumped > 2 {
                    if let Ok(fresh) = OpusStereoDecoder::new() {
                        self.opus_dec = Some(fresh);
                    }
                }
                self.conceal_run = 0;
                continue;
            }
            // Wait by real wall-clock time since this gap was first noticed (0ms extra latency when
            // packets arrive in order). Previously, comparing `(newest - expect) * 20ms >= depth(20ms)`
            // concealed immediately on ANY 1-packet UDP reorder and discarded 0-RTT XOR-FEC parity!
            let wall_waited = now.saturating_duration_since(gap_start);
            let seq_waited = Duration::from_millis(u64::from(gap_span) * u64::from(FRAME_MS));
            // Give reordered datagrams >= 25ms grace; adapt Opus XOR-FEC parity wait to the active
            // group size (2+1 -> 42ms so CoreAudio's 55ms ring NEVER runs dry on 1-packet loss;
            // legacy 4+1 -> 75ms so backward compatibility is preserved!).
            let min_grace_ms = if self.opus_stream && (gap_span as usize) < self.opus_fec_group_size {
                ((self.opus_fec_group_size.saturating_sub(1) as u64) * u64::from(FRAME_MS) + 22)
                    .clamp(38, 75)
            } else if self.adpcm_fec_active && gap_span < 2 {
                40
            } else {
                25
            };
            let wait_budget = self.depth.max(Duration::from_millis(min_grace_ms));
            if self.conceal_run == 0
                && wall_waited < wait_budget
                && seq_waited < Duration::from_millis(120)
            {
                break;
            }
            if self.conceal_run >= MAX_CONCEAL_RUN {
                self.frames.retain(|&k, _| k.wrapping_sub(newest) < 0x8000_0000);
                self.next_seq = Some(newest);
                self.gap_since = None;
                self.conceal_run = 0;
                continue;
            }
            self.last_output_tick = None;
            let plc_pcm = self
                .opus_dec
                .as_mut()
                .filter(|_| self.opus_stream)
                .and_then(|d| d.conceal())
                .unwrap_or_else(|| {
                    let mut p = self.fallback_pcm.clone();
                    let gain = 0.70f32.powi(self.conceal_run.min(5) as i32);
                    for s in &mut p {
                        *s = (*s as f32 * gain) as i16;
                    }
                    p
                });
            self.fallback_pcm.clone_from(&plc_pcm);
            self.conceal_run = self.conceal_run.saturating_add(1);
            self.plc_frames = self.plc_frames.saturating_add(1);
            out.push(plc_pcm);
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

    #[test]
    fn ordered_receiver_decodes_xor_fec_in_sequence_order_and_conceals_cleanly() {
        let mut enc = crate::audio::OpusStereoEncoder::new().unwrap();
        let mut fec_enc = crate::audio::AudioXorFecEncoder::new();
        let mut rx = OrderedAudioReceiver::new();
        let t0 = Instant::now();

        let mut packets = Vec::new();
        let mut parity = None;
        for seq in 0..8u32 {
            let mut pcm = Vec::with_capacity(FRAME_SAMPLES);
            for i in 0..AUDIO_FRAME_SAMPLES {
                let t = ((seq as usize) * AUDIO_FRAME_SAMPLES + i) as f32 / 48_000.0;
                let s = ((t * 440.0 * std::f32::consts::TAU).sin() * 20_000.0) as i16;
                pcm.push(s);
                pcm.push(s);
            }
            let pkt = enc.encode_packet(&pcm).unwrap();
            if let Some(p) = fec_enc.push(seq, &pkt) {
                if seq < 4 {
                    parity = Some(p);
                }
            }
            packets.push(pkt);
        }

        let mut out = Vec::new();
        // Drop seq 2, send seq 0, 1, 3, then XOR parity (recovering seq 2 BEFORE decoding!)
        for seq in [0u32, 1, 3] {
            let at = t0 + Duration::from_millis(u64::from(seq) * 20);
            out.extend(rx.push_packet(
                qlink_proto::media::MEDIA_AUDIO_OPUS,
                seq,
                seq * AUDIO_FRAME_SAMPLES as u32,
                &packets[seq as usize],
                at,
            ));
        }
        out.extend(rx.push_packet(
            qlink_proto::media::MEDIA_AUDIO_OPUS_FEC,
            3,
            3 * AUDIO_FRAME_SAMPLES as u32,
            &parity.unwrap(),
            t0 + Duration::from_millis(65),
        ));
        // Now drop seq 5 permanently without parity -> triggers Opus CELT PLC!
        for seq in [4u32, 6, 7] {
            let at = t0 + Duration::from_millis(u64::from(seq) * 20);
            out.extend(rx.push_packet(
                qlink_proto::media::MEDIA_AUDIO_OPUS,
                seq,
                seq * AUDIO_FRAME_SAMPLES as u32,
                &packets[seq as usize],
                at,
            ));
        }
        out.extend(rx.drain_ready(t0 + Duration::from_millis(200)));
        assert_eq!(out.len(), 8, "all 8 slots (including XOR-FEC and Opus PLC) must output cleanly");
        assert_eq!(
            rx.fec_recovered_frames(),
            1,
            "seq 2 must be genuinely recovered by XOR-FEC parity instead of prematurely concealed"
        );
        assert_eq!(
            rx.plc_frames(),
            1,
            "only unrecoverable seq 5 should trigger Opus PLC"
        );
        for chunk in &out {
            assert_eq!(chunk.len(), FRAME_SAMPLES);
            let sat = chunk.iter().filter(|&&s| s.unsigned_abs() >= 32700).count();
            assert_eq!(sat, 0, "ordered Opus decode + PLC must not clip");
        }
    }

    #[test]
    fn ordered_receiver_tolerates_udp_reordering_and_recovers_slot0_via_xor_fec() {
        let mut enc = crate::audio::OpusStereoEncoder::new().unwrap();
        let mut fec_enc = crate::audio::AudioXorFecEncoder::new();
        let mut rx = OrderedAudioReceiver::new();
        let t0 = Instant::now();

        let mut packets = Vec::new();
        let mut parity_group1 = None;
        for seq in 0..8u32 {
            let mut pcm = Vec::with_capacity(FRAME_SAMPLES);
            for i in 0..AUDIO_FRAME_SAMPLES {
                let t = ((seq as usize) * AUDIO_FRAME_SAMPLES + i) as f32 / 48_000.0;
                let s = ((t * 520.0 * std::f32::consts::TAU).sin() * 18_000.0) as i16;
                pcm.push(s);
                pcm.push(s);
            }
            let pkt = enc.encode_packet(&pcm).unwrap();
            if let Some(p) = fec_enc.push(seq, &pkt) {
                if seq == 7 {
                    parity_group1 = Some(p);
                }
            }
            packets.push(pkt);
        }

        // Group 0: seq 0, 1 arrive in order, then seq 3 arrives 5ms BEFORE seq 2 (UDP reordering!)
        let mut out = Vec::new();
        out.extend(rx.push_packet(qlink_proto::media::MEDIA_AUDIO_OPUS, 0, 0, &packets[0], t0));
        out.extend(rx.push_packet(
            qlink_proto::media::MEDIA_AUDIO_OPUS,
            1,
            960,
            &packets[1],
            t0 + Duration::from_millis(20),
        ));
        out.extend(rx.push_packet(
            qlink_proto::media::MEDIA_AUDIO_OPUS,
            3,
            2880,
            &packets[3],
            t0 + Duration::from_millis(40),
        ));
        out.extend(rx.push_packet(
            qlink_proto::media::MEDIA_AUDIO_OPUS,
            2,
            1920,
            &packets[2],
            t0 + Duration::from_millis(45),
        ));
        assert_eq!(out.len(), 4, "all 4 frames must play in order after 5ms UDP reorder");
        assert_eq!(rx.plc_frames(), 0, "5ms UDP reorder must NOT trigger false PLC");

        // Group 1: drop slot-0 (seq 4) permanently; seq 5 (+20ms), seq 6 (+40ms), seq 7 + parity (+60ms)
        for seq in [5u32, 6, 7] {
            let at = t0 + Duration::from_millis(u64::from(seq) * 20);
            out.extend(rx.push_packet(
                qlink_proto::media::MEDIA_AUDIO_OPUS,
                seq,
                seq * AUDIO_FRAME_SAMPLES as u32,
                &packets[seq as usize],
                at,
            ));
        }
        out.extend(rx.push_packet(
            qlink_proto::media::MEDIA_AUDIO_OPUS_FEC,
            7,
            7 * AUDIO_FRAME_SAMPLES as u32,
            &parity_group1.unwrap(),
            t0 + Duration::from_millis(142),
        ));
        assert_eq!(out.len(), 8, "slot-0 loss must be recovered bit-exact by group parity");
        assert_eq!(rx.fec_recovered_frames(), 1, "seq 4 must be recovered by XOR-FEC");
        assert_eq!(rx.plc_frames(), 0, "recoverable slot-0 loss must incur zero PLC");
    }

    #[test]
    fn ordered_receiver_tracks_conceal_run_across_consecutive_losses() {
        let mut enc = crate::audio::OpusStereoEncoder::new().unwrap();
        let mut rx = OrderedAudioReceiver::new();
        let t0 = Instant::now();
        let mut pcm = Vec::with_capacity(FRAME_SAMPLES);
        for i in 0..AUDIO_FRAME_SAMPLES {
            let s = ((i as f32 * 440.0 * std::f32::consts::TAU / 48_000.0).sin() * 12_000.0) as i16;
            pcm.push(s);
            pcm.push(s);
        }
        let pkt = enc.encode_packet(&pcm).unwrap();
        let _ = rx.push_packet(qlink_proto::media::MEDIA_AUDIO_OPUS, 0, 0, &pkt, t0);
        let first = rx.drain_ready(t0 + Duration::from_millis(25));
        assert_eq!(first.len(), 1);

        // Drop seq 1..=7; deliver seq 8, 9, 10 separated so each push hits drain_ready incrementally
        let mut out = Vec::new();
        for seq in 8..=10u32 {
            let at = t0 + Duration::from_millis(25 + u64::from(seq) * 5);
            out.extend(rx.push_packet(
                qlink_proto::media::MEDIA_AUDIO_OPUS,
                seq,
                seq * AUDIO_FRAME_SAMPLES as u32,
                &pkt,
                at,
            ));
        }
        // Bounded concealment (<= MAX_CONCEAL_RUN) before snapping forward to newest real frame
        assert!(
            out.len() <= MAX_CONCEAL_RUN as usize + 3,
            "consecutive losses must stay bounded by MAX_CONCEAL_RUN even when future packets keep arriving, got {}",
            out.len()
        );
        assert!(rx.conceal_run == 0, "conceal_run must reset once real seq 8..=10 decode");
    }

    #[test]
    fn ordered_receiver_recovers_lost_adpcm_packet_via_n_plus_1_xor_fec() {
        let mut enc = crate::audio::StereoAdpcmEncoder::new();
        let mut fec_enc = crate::audio::AudioXorFecEncoder::with_group_size(2);
        let mut rx = OrderedAudioReceiver::new();
        let t0 = Instant::now();

        let mut packets = Vec::new();
        let mut parities = Vec::new();
        for seq in 0..4u32 {
            let mut pcm = Vec::with_capacity(FRAME_SAMPLES);
            for i in 0..AUDIO_FRAME_SAMPLES {
                let s = (((seq as usize * AUDIO_FRAME_SAMPLES + i) as f32 * 440.0 * std::f32::consts::TAU
                    / 48_000.0)
                    .sin()
                    * 16_000.0) as i16;
                pcm.push(s);
                pcm.push(s);
            }
            let pkt = enc.encode_packet(&pcm);
            if let Some(p) = fec_enc.push(seq, &pkt) {
                parities.push((seq, p));
            }
            packets.push((seq, pkt));
        }

        // Prime with seq 0, seq 1 + parity(0,1)
        let _ = rx.push_packet(qlink_proto::media::MEDIA_AUDIO_ADPCM, 0, 0, &packets[0].1, t0);
        let _ = rx.push_packet(
            qlink_proto::media::MEDIA_AUDIO_ADPCM,
            1,
            AUDIO_FRAME_SAMPLES as u32,
            &packets[1].1,
            t0 + Duration::from_millis(20),
        );
        let _ = rx.push_packet(
            qlink_proto::media::MEDIA_AUDIO_ADPCM_FEC,
            1,
            AUDIO_FRAME_SAMPLES as u32,
            &parities[0].1,
            t0 + Duration::from_millis(21),
        );
        // Drop seq 2! Deliver seq 3 + parity(2,3) -> seq 2 must recover cleanly with 0 PLC
        let mut out = Vec::new();
        out.extend(rx.push_packet(
            qlink_proto::media::MEDIA_AUDIO_ADPCM,
            3,
            3 * AUDIO_FRAME_SAMPLES as u32,
            &packets[3].1,
            t0 + Duration::from_millis(60),
        ));
        out.extend(rx.push_packet(
            qlink_proto::media::MEDIA_AUDIO_ADPCM_FEC,
            3,
            3 * AUDIO_FRAME_SAMPLES as u32,
            &parities[1].1,
            t0 + Duration::from_millis(62),
        ));
        assert_eq!(rx.fec_recovered_frames(), 1, "seq 2 must recover via ADPCM XOR-FEC");
        assert_eq!(rx.plc_frames(), 0, "recovered ADPCM frame must incur zero PLC");
        assert!(out.len() >= 2, "must emit recovered seq 2 and seq 3 in order");
    }

    #[test]
    fn ordered_receiver_adapts_2_plus_1_opus_xor_fec_grace_within_ring_cushion() {
        let mut enc = crate::audio::OpusStereoEncoder::new().unwrap();
        let mut fec_enc = crate::audio::AudioXorFecEncoder::with_group_size(2);
        let mut rx = OrderedAudioReceiver::new();
        let t0 = Instant::now();

        let mut packets = Vec::new();
        let mut parities = Vec::new();
        for seq in 0..4u32 {
            let mut pcm = Vec::with_capacity(FRAME_SAMPLES);
            for i in 0..AUDIO_FRAME_SAMPLES {
                let s = (((seq as usize * AUDIO_FRAME_SAMPLES + i) as f32 * 440.0 * std::f32::consts::TAU
                    / 48_000.0)
                    .sin()
                    * 18_000.0) as i16;
                pcm.push(s);
                pcm.push(s);
            }
            let pkt = enc.encode_packet(&pcm).unwrap();
            if let Some(p) = fec_enc.push(seq, &pkt) {
                parities.push((seq, p));
            }
            packets.push((seq, pkt));
        }

        // Prime seq 0, 1 + 2+1 parity(0,1) so receiver learns opus_fec_group_size == 2
        let _ = rx.push_packet(qlink_proto::media::MEDIA_AUDIO_OPUS, 0, 0, &packets[0].1, t0);
        let _ = rx.push_packet(
            qlink_proto::media::MEDIA_AUDIO_OPUS,
            1,
            AUDIO_FRAME_SAMPLES as u32,
            &packets[1].1,
            t0 + Duration::from_millis(20),
        );
        let _ = rx.push_packet(
            qlink_proto::media::MEDIA_AUDIO_OPUS_FEC,
            1,
            AUDIO_FRAME_SAMPLES as u32,
            &parities[0].1,
            t0 + Duration::from_millis(21),
        );
        assert_eq!(rx.opus_fec_group_size, 2);

        // Drop seq 2; deliver seq 3 + 2+1 parity(2,3) 22ms later -> must recover with 0 PLC!
        let mut out = Vec::new();
        out.extend(rx.push_packet(
            qlink_proto::media::MEDIA_AUDIO_OPUS,
            3,
            3 * AUDIO_FRAME_SAMPLES as u32,
            &packets[3].1,
            t0 + Duration::from_millis(60),
        ));
        out.extend(rx.push_packet(
            qlink_proto::media::MEDIA_AUDIO_OPUS_FEC,
            3,
            3 * AUDIO_FRAME_SAMPLES as u32,
            &parities[1].1,
            t0 + Duration::from_millis(62),
        ));
        assert_eq!(rx.fec_recovered_frames(), 1, "seq 2 must recover via 2+1 Opus XOR-FEC");
        assert_eq!(rx.plc_frames(), 0, "2+1 Opus XOR-FEC recovery must incur zero PLC");
        assert!(out.len() >= 2, "must emit recovered seq 2 and seq 3 in sequence order");
    }

    #[test]
    fn ordered_receiver_wraps_u32_seq_and_tracks_last_output_tick() {
        let mut enc = crate::audio::OpusStereoEncoder::new().unwrap();
        let mut rx = OrderedAudioReceiver::new();
        let t0 = Instant::now();
        let pcm = vec![1200i16; FRAME_SAMPLES];
        let p0 = enc.encode_packet(&pcm).unwrap();
        let p1 = enc.encode_packet(&pcm).unwrap();
        let p2 = enc.encode_packet(&pcm).unwrap();

        let seq_a = u32::MAX - 1;
        let seq_b = u32::MAX;
        let seq_c = 0u32;

        // Deliver out of order straddling u32::MAX: seq_a, then seq_c (leaving seq_b missing), then seq_b.
        let mut out_a = rx.push_packet(qlink_proto::media::MEDIA_AUDIO_OPUS, seq_a, 1_000, &p0, t0);
        out_a.extend(rx.drain_ready(t0 + Duration::from_millis(30)));
        assert_eq!(out_a.len(), 1);
        assert_eq!(rx.last_output_tick_48k(), Some(1_000));

        let out_c = rx.push_packet(
            qlink_proto::media::MEDIA_AUDIO_OPUS,
            seq_c,
            1_000 + 2 * AUDIO_FRAME_SAMPLES as u32,
            &p2,
            t0 + Duration::from_millis(40),
        );
        // Should hold seq_c behind missing seq_b while straddling u32::MAX.
        assert!(out_c.is_empty());

        let out_b = rx.push_packet(
            qlink_proto::media::MEDIA_AUDIO_OPUS,
            seq_b,
            1_000 + AUDIO_FRAME_SAMPLES as u32,
            &p1,
            t0 + Duration::from_millis(45),
        );
        assert_eq!(out_b.len(), 2);
        assert_eq!(
            rx.last_output_tick_48k(),
            Some(1_000 + 2 * AUDIO_FRAME_SAMPLES as u32)
        );
    }
}
