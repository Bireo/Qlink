//! Unified Session Clock, PPM Clock-Drift Adaptive Resampler & A/V Sync Gate (M3).
//!
//! Solves long-session WASAPI/CoreAudio/AAudio crystal clock drift (typically ±50..300 ppm)
//! without buffer underrun clicks or runaway A/V desynchronization:
//! - `SessionClock`: single monotonic microsecond reference shared by video & audio pipelines.
//! - `DriftAdaptiveResampler`: smoothly adjusts playback step ratio within `±500 ppm` based on
//!   jitter-buffer fill error using linear stereo interpolation.
//! - `AvSyncGate`: enforces a `±45ms` lip-sync window between audio playout and video presentation.

use std::time::Instant;

/// Maximum allowable clock-drift correction in parts-per-million (`±500 ppm = ±0.05%`, inaudible).
pub const MAX_DRIFT_CORRECTION_PPM: f64 = 500.0;
/// Acceptable A/V sync tolerance before video presentation adjusts (`±45ms`).
pub const AV_SYNC_TOLERANCE_US: i64 = 45_000;
/// Severe desync threshold triggering immediate clock resync (`> 250ms`).
pub const AV_SYNC_RESYNC_US: i64 = 250_000;

/// Single monotonic microsecond clock for a Qlink v2.0 media session.
#[derive(Clone, Debug)]
pub struct SessionClock {
    origin: Instant,
}

impl Default for SessionClock {
    fn default() -> Self {
        Self::new()
    }
}

impl SessionClock {
    pub fn new() -> Self {
        Self {
            origin: Instant::now(),
        }
    }

    /// Monotonic microseconds elapsed since session start.
    #[inline]
    pub fn now_us(&self) -> u64 {
        self.origin.elapsed().as_micros() as u64
    }

    /// Converts 48 kHz audio sample counter to microseconds.
    #[inline]
    pub const fn samples_48k_to_us(samples: u64) -> u64 {
        samples.saturating_mul(1_000_000) / 48_000
    }
}

/// Stereo `i16` fractional micro-resampler compensating ±50..500 ppm hardware crystal drift.
pub struct DriftAdaptiveResampler {
    ppm: f64,
    phase: f64,
    prev2_l: i16,
    prev2_r: i16,
    prev_l: i16,
    prev_r: i16,
    has_prev: bool,
}

impl Default for DriftAdaptiveResampler {
    fn default() -> Self {
        Self::new()
    }
}

impl DriftAdaptiveResampler {
    pub fn new() -> Self {
        Self {
            ppm: 0.0,
            phase: 0.0,
            prev2_l: 0,
            prev2_r: 0,
            prev_l: 0,
            prev_r: 0,
            has_prev: false,
        }
    }

    /// Updates ppm correction from signed buffer fill error (`actual_buffered_ms - target_ms`).
    /// Positive error (buffer growing too full) -> positive ppm (consume input slightly faster).
    /// Negative error (buffer draining low) -> negative ppm (stretch input slightly slower).
    pub fn update_from_buffer_error_ms(&mut self, error_ms: f64) -> f64 {
        // Wide ±8ms deadzone keeps steady LAN/P2P streams 100% bit-exact at 0 ppm (zero resampling!).
        let target_ppm = if error_ms.abs() < 8.0 {
            0.0
        } else {
            (error_ms * 10.0).clamp(-MAX_DRIFT_CORRECTION_PPM, MAX_DRIFT_CORRECTION_PPM)
        };
        // Exponential smoothing (alpha = 0.12) keeps rate changes completely inaudible.
        self.ppm = self.ppm * 0.88 + target_ppm * 0.12;
        self.ppm
    }

    /// Explicitly sets drift compensation in ppm (clamped to `±MAX_DRIFT_CORRECTION_PPM`).
    pub fn set_ppm(&mut self, ppm: f64) {
        self.ppm = ppm.clamp(-MAX_DRIFT_CORRECTION_PPM, MAX_DRIFT_CORRECTION_PPM);
    }

    pub fn current_ppm(&self) -> f64 {
        self.ppm
    }

    /// Resamples interleaved stereo `i16` PCM (`[L0, R0, L1, R1, ...]`) according to `current_ppm()`.
    pub fn process_stereo(&mut self, input: &[i16], out: &mut Vec<i16>) {
        out.clear();
        let frames = input.len() / 2;
        if frames == 0 {
            return;
        }
        // Fast exact-copy path when drift compensation is effectively zero.
        if self.ppm.abs() < 1.5 && self.phase.abs() < 1e-6 {
            out.extend_from_slice(&input[..frames * 2]);
            if frames >= 2 {
                self.prev2_l = input[(frames - 2) * 2];
                self.prev2_r = input[(frames - 2) * 2 + 1];
            } else {
                self.prev2_l = self.prev_l;
                self.prev2_r = self.prev_r;
            }
            self.prev_l = input[(frames - 1) * 2];
            self.prev_r = input[(frames - 1) * 2 + 1];
            self.has_prev = true;
            return;
        }

        let sample_at = |idx: isize| -> (f64, f64) {
            if idx <= -2 {
                if self.has_prev {
                    (self.prev2_l as f64, self.prev2_r as f64)
                } else {
                    (input[0] as f64, input[1] as f64)
                }
            } else if idx == -1 {
                if self.has_prev {
                    (self.prev_l as f64, self.prev_r as f64)
                } else {
                    (input[0] as f64, input[1] as f64)
                }
            } else {
                let i = (idx as usize).min(frames - 1);
                (input[i * 2] as f64, input[i * 2 + 1] as f64)
            }
        };

        #[inline]
        fn catmull_rom(y0: f64, y1: f64, y2: f64, y3: f64, t: f64) -> f64 {
            let t2 = t * t;
            let t3 = t2 * t;
            0.5 * ((2.0 * y1)
                + (-y0 + y2) * t
                + (2.0 * y0 - 5.0 * y1 + 4.0 * y2 - y3) * t2
                + (-y0 + 3.0 * y1 - 3.0 * y2 + y3) * t3)
        }

        let step = 1.0 + self.ppm * 1e-6;
        out.reserve((frames + 4) * 2);
        let mut pos = self.phase;
        let max_pos = frames as f64;

        while pos < max_pos {
            let idx = pos.floor() as isize;
            let frac = pos - idx as f64;
            let (l0, r0) = sample_at(idx - 1);
            let (l1, r1) = sample_at(idx);
            let (l2, r2) = sample_at(idx + 1);
            let (l3, r3) = sample_at(idx + 2);

            let l = catmull_rom(l0, l1, l2, l3, frac)
                .round()
                .clamp(i16::MIN as f64, i16::MAX as f64) as i16;
            let r = catmull_rom(r0, r1, r2, r3, frac)
                .round()
                .clamp(i16::MIN as f64, i16::MAX as f64) as i16;
            out.push(l);
            out.push(r);
            pos += step;
        }

        self.phase = pos - max_pos;
        if frames >= 2 {
            self.prev2_l = input[(frames - 2) * 2];
            self.prev2_r = input[(frames - 2) * 2 + 1];
        } else {
            self.prev2_l = self.prev_l;
            self.prev2_r = self.prev_r;
        }
        self.prev_l = input[(frames - 1) * 2];
        self.prev_r = input[(frames - 1) * 2 + 1];
        self.has_prev = true;
    }

    pub fn reset(&mut self) {
        self.ppm = 0.0;
        self.phase = 0.0;
        self.prev2_l = 0;
        self.prev2_r = 0;
        self.has_prev = false;
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AvSyncAction {
    /// Video and audio are within `±45ms` -> present immediately.
    PresentNow,
    /// Video is ahead of audio by `hold_ms` -> delay presentation smoothly.
    HoldVideoMs(u32),
    /// Video is late behind audio by `> 45ms` -> drop stale non-keyframe to catch up.
    DropLateVideo,
    /// Offset exceeded `±250ms` (e.g. pause/resume or path switch) -> resync clock anchor.
    ResyncClock,
}

/// Computes presentation action comparing video timestamp against active audio playout clock.
pub fn evaluate_av_sync(video_ts_us: u64, audio_playout_us: u64) -> AvSyncAction {
    let diff = video_ts_us as i64 - audio_playout_us as i64;
    if diff.abs() <= AV_SYNC_TOLERANCE_US {
        AvSyncAction::PresentNow
    } else if diff.abs() > AV_SYNC_RESYNC_US {
        AvSyncAction::ResyncClock
    } else if diff > 0 {
        AvSyncAction::HoldVideoMs(((diff - AV_SYNC_TOLERANCE_US) / 1_000).clamp(1, 100) as u32)
    } else {
        AvSyncAction::DropLateVideo
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ppm_resampler_compensates_250ppm_clock_drift_smoothly() {
        let mut resampler = DriftAdaptiveResampler::new();
        resampler.set_ppm(250.0); // consume 0.025% faster -> ~12 fewer output frames per 48,000 input frames
        let mut total_in_frames = 0usize;
        let mut total_out_frames = 0usize;
        let mut out = Vec::new();
        let mut block = vec![0i16; 960 * 2]; // 20ms @ 48kHz stereo
        for b in 0..50usize {
            // 1 second of smooth 440Hz sine wave
            for i in 0..960usize {
                let t = (b * 960 + i) as f64 / 48_000.0;
                let s = ((t * 440.0 * std::f64::consts::TAU).sin() * 12_000.0) as i16;
                block[i * 2] = s;
                block[i * 2 + 1] = s;
            }
            total_in_frames += 960;
            resampler.process_stereo(&block, &mut out);
            total_out_frames += out.len() / 2;
        }
        let expected_trimmed = 12isize; // 48000 * 250e-6 = 12 frames/sec
        let actual_trimmed = total_in_frames as isize - total_out_frames as isize;
        assert!(
            (actual_trimmed - expected_trimmed).abs() <= 2,
            "expected ~{expected_trimmed} trimmed frames at +250ppm, got {actual_trimmed}"
        );
    }

    #[test]
    fn av_sync_gate_enforces_45ms_window() {
        assert_eq!(evaluate_av_sync(1_020_000, 1_000_000), AvSyncAction::PresentNow);
        assert_eq!(evaluate_av_sync(960_000, 1_000_000), AvSyncAction::PresentNow);
        assert_eq!(evaluate_av_sync(1_080_000, 1_000_000), AvSyncAction::HoldVideoMs(35));
        assert_eq!(evaluate_av_sync(920_000, 1_000_000), AvSyncAction::DropLateVideo);
        assert_eq!(evaluate_av_sync(1_400_000, 1_000_000), AvSyncAction::ResyncClock);
    }
}
