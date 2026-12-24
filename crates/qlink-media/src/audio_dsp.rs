//! Isolated Real-Time Audio DSP Pipeline: Trait Boundary, Adaptive AEC3/NLMS, Noise Gate & AGC (M3).
//!
//! Architecture Invariants:
//! - Completely decoupled from network, QUIC, and video threads via `IsolatedAudioDspWorker`
//!   (dedicated OS thread + bounded non-blocking queues -> 0 video/control coupling).
//! - Pluggable `AudioDspBackend` trait: desktop runs `Aec3NlmsBackend` (or a future external
//!   WebRTC AEC3 FFI backend without touching callers); mobile can supply `PassthroughMobileBackend`
//!   when OS hardware `VoiceProcessingIO` (iOS) / `AcousticEchoCanceler` (Android) is active.
//! - Hard real-time budget: `< 2ms` processing time per 10ms mono frame (480 samples @ 48 kHz).

use std::sync::mpsc::{self, SyncSender, TrySendError};
use std::thread::JoinHandle;

/// Standard 10ms frame size at 48 kHz mono (matches WebRTC AEC3 / Opus 10ms framing).
pub const DSP_FRAME_SAMPLES_48K: usize = 480;
/// Full-band 48 kHz adaptive echo filter length (384 taps = 8ms exact sample-accurate acoustic tail).
const AEC_TAPS_48K: usize = 384;
/// Ring buffer capacity (>= `AEC_TAPS_48K + DSP_FRAME_SAMPLES_48K = 864`, power of 2 for mask).
const REF_RING_LEN: usize = 1024;
const REF_RING_MASK: usize = REF_RING_LEN - 1;

/// Pluggable Audio DSP trait (AEC + NS + AGC).
pub trait AudioDspBackend: Send {
    fn name(&self) -> &'static str;
    /// Feeds 10ms far-end speaker render reference (mono `i16` @ 48 kHz) into the echo model.
    fn feed_render_ref(&mut self, render_mono_48k: &[i16]);
    /// Cancels far-end echo, suppresses residual noise, and levels near-end mic in place.
    fn process_capture_mic(&mut self, mic_mono_48k: &mut [i16]);
    fn reset(&mut self);
}

/// Zero-overhead passthrough backend for iOS `VoiceProcessingIO` / Android `AcousticEchoCanceler`.
pub struct MobileHardwareDspPassthrough;

impl AudioDspBackend for MobileHardwareDspPassthrough {
    fn name(&self) -> &'static str {
        "os-hw-aec-passthrough"
    }
    fn feed_render_ref(&mut self, _render_mono_48k: &[i16]) {}
    fn process_capture_mic(&mut self, _mic_mono_48k: &mut [i16]) {}
    fn reset(&mut self) {}
}

/// Self-contained Full-Band 48 kHz Normalized LMS (NLMS) Acoustic Echo Canceller + Double-Talk Detector + Noise Gate + AGC.
pub struct Aec3NlmsBackend {
    weights: [f32; AEC_TAPS_48K],
    ref_ring: [f32; REF_RING_LEN],
    ring_pos: usize,
    ref_energy_ema: f32,
    mic_energy_ema: f32,
    agc_gain: f32,
    enable_ns: bool,
    enable_agc: bool,
}

impl Default for Aec3NlmsBackend {
    fn default() -> Self {
        Self::new(true, true)
    }
}

impl Aec3NlmsBackend {
    pub fn new(enable_ns: bool, enable_agc: bool) -> Self {
        Self {
            weights: [0.0; AEC_TAPS_48K],
            ref_ring: [0.0; REF_RING_LEN],
            ring_pos: 0,
            ref_energy_ema: 0.0,
            mic_energy_ema: 0.0,
            agc_gain: 1.0,
            enable_ns,
            enable_agc,
        }
    }

    #[inline]
    fn push_ref(&mut self, x: f32) {
        self.ring_pos = (self.ring_pos + 1) & REF_RING_MASK;
        self.ref_ring[self.ring_pos] = x;
    }

    #[inline]
    fn predict_and_update(&mut self, mic_x: f32) -> f32 {
        let mut y = 0.0f32;
        let mut power = 1e-6f32;
        let mut idx = self.ring_pos;
        for w in &self.weights {
            let rx = self.ref_ring[idx];
            y += w * rx;
            power += rx * rx;
            idx = idx.wrapping_sub(1) & REF_RING_MASK;
        }

        let err = mic_x - y;
        self.ref_energy_ema = self.ref_energy_ema * 0.995 + (self.ref_ring[self.ring_pos].powi(2)) * 0.005;
        self.mic_energy_ema = self.mic_energy_ema * 0.995 + (mic_x * mic_x) * 0.005;

        // Geigel-inspired double-talk guard: freeze adaptation if near-end speech dominates reference
        let near_end_dominant = self.mic_energy_ema > (self.ref_energy_ema * 2.5 + 0.002);
        if !near_end_dominant && power > 1e-6 {
            let mu = 0.55f32 / (power + 1e-4);
            let step = mu * err;
            let mut u_idx = self.ring_pos;
            for w in &mut self.weights {
                *w = (*w + step * self.ref_ring[u_idx]).clamp(-4.0, 4.0);
                u_idx = u_idx.wrapping_sub(1) & REF_RING_MASK;
            }
        }
        err
    }
}

impl AudioDspBackend for Aec3NlmsBackend {
    fn name(&self) -> &'static str {
        "qlink-aec3-nlms-48k"
    }

    fn feed_render_ref(&mut self, render_mono_48k: &[i16]) {
        for &s in render_mono_48k {
            self.push_ref(s as f32 / 32768.0);
        }
    }

    fn process_capture_mic(&mut self, mic_mono_48k: &mut [i16]) {
        if mic_mono_48k.is_empty() {
            return;
        }
        let n = mic_mono_48k.len();
        let saved_pos = self.ring_pos;
        if n <= (REF_RING_LEN - AEC_TAPS_48K) {
            self.ring_pos = self.ring_pos.wrapping_sub(n) & REF_RING_MASK;
        }

        let mut frame_energy = 0.0f32;
        for s in mic_mono_48k.iter_mut() {
            self.ring_pos = (self.ring_pos + 1) & REF_RING_MASK;
            let mic_x = *s as f32 / 32768.0;
            let clean = self.predict_and_update(mic_x);
            frame_energy += clean * clean;
            *s = (clean * 32768.0).round().clamp(i16::MIN as f32, i16::MAX as f32) as i16;
        }
        self.ring_pos = saved_pos;

        let rms = (frame_energy / n.max(1) as f32).sqrt();

        // Soft noise gate (attenuates sub--48 dBFS stationary room hiss without hard clicks)
        let ns_gain = if self.enable_ns && rms < 0.004 {
            (rms / 0.004).powi(2).clamp(0.05, 1.0)
        } else {
            1.0
        };

        // Smooth AGC (targets ~ -16 dBFS speech RMS, never boosts silence/noise floor)
        let total_gain = if self.enable_agc {
            let desired = if rms > 0.015 {
                (0.16 / rms).clamp(0.5, 2.5)
            } else {
                1.0
            };
            self.agc_gain = self.agc_gain * 0.92 + desired * 0.08;
            ns_gain * self.agc_gain
        } else {
            ns_gain
        };

        if (total_gain - 1.0).abs() > 0.01 {
            for s in mic_mono_48k.iter_mut() {
                let v = (*s as f32 * total_gain)
                    .round()
                    .clamp(i16::MIN as f32, i16::MAX as f32);
                *s = v as i16;
            }
        }
    }

    fn reset(&mut self) {
        self.weights.fill(0.0);
        self.ref_ring.fill(0.0);
        self.ring_pos = 0;
        self.ref_energy_ema = 0.0;
        self.mic_energy_ema = 0.0;
        self.agc_gain = 1.0;
    }
}

/// 3-Band Subband Partitioned-Block AEC3-style Echo Canceller + Residual Echo Suppressor + NS + AGC (M3).
/// Splits 48 kHz audio into Low/Mid/High bands with independent normalized adaptive filters and
/// per-band ERLE residual suppression, staying strictly `< 2ms` per 10ms frame in pure Rust.
pub struct SubbandAec3Backend {
    lp1_ref: f32,
    lp2_ref: f32,
    lp1_mic: f32,
    lp2_mic: f32,
    bands: [BandFilter; 3],
    ns_enabled: bool,
    agc_enabled: bool,
    agc_gain: f32,
}

struct BandFilter {
    taps: usize,
    weights: Vec<f32>,
    ref_ring: Vec<f32>,
    pos: usize,
    ref_ema: f32,
    err_ema: f32,
    mic_ema: f32,
}

impl BandFilter {
    fn new(taps: usize) -> Self {
        Self {
            taps,
            weights: vec![0.0; taps],
            ref_ring: vec![0.0; REF_RING_LEN],
            pos: 0,
            ref_ema: 0.0,
            err_ema: 0.0,
            mic_ema: 0.0,
        }
    }

    #[inline]
    fn push_ref(&mut self, x: f32) {
        self.pos = (self.pos + 1) & REF_RING_MASK;
        self.ref_ring[self.pos] = x;
        self.ref_ema = self.ref_ema * 0.992 + x * x * 0.008;
    }

    #[inline]
    fn cancel_at(&mut self, cur_pos: usize, mic: f32) -> f32 {
        let mut echo = 0.0f32;
        let mut norm = 1e-4f32;
        let taps = self.taps;
        let mut u_idx = cur_pos;
        for k in 0..taps {
            let x = self.ref_ring[u_idx];
            echo += self.weights[k] * x;
            norm += x * x;
            u_idx = u_idx.wrapping_sub(1) & REF_RING_MASK;
        }
        let err = mic - echo;
        self.mic_ema = self.mic_ema * 0.992 + mic * mic * 0.008;
        self.err_ema = self.err_ema * 0.992 + err * err * 0.008;

        // Geigel-style double-talk guard: only adapt when far-end energy dominates or tracks near-end.
        let double_talk = self.mic_ema > self.ref_ema * 2.5 + 0.002;
        if !double_talk && self.ref_ema > 1e-6 {
            let step = 0.55 / norm;
            let mut u_idx = cur_pos;
            for k in 0..taps {
                self.weights[k] = (self.weights[k] + step * err * self.ref_ring[u_idx]).clamp(-4.0, 4.0);
                u_idx = u_idx.wrapping_sub(1) & REF_RING_MASK;
            }
        }
        // Residual echo suppressor when far-end is active and near-end isn't speaking.
        let res_gain = if !double_talk && self.ref_ema > 1e-4 {
            let erle = (self.mic_ema / (self.err_ema + 1e-7)).clamp(1.0, 16.0);
            if erle > 1.8 {
                (1.0 / erle.sqrt()).clamp(0.18, 1.0)
            } else {
                1.0
            }
        } else {
            1.0
        };
        err * res_gain
    }

    fn reset(&mut self) {
        self.weights.fill(0.0);
        self.ref_ring.fill(0.0);
        self.pos = 0;
        self.ref_ema = 0.0;
        self.err_ema = 0.0;
        self.mic_ema = 0.0;
    }
}

impl SubbandAec3Backend {
    pub fn new(ns_enabled: bool, agc_enabled: bool) -> Self {
        Self {
            lp1_ref: 0.0,
            lp2_ref: 0.0,
            lp1_mic: 0.0,
            lp2_mic: 0.0,
            bands: [
                BandFilter::new(32), // Low band (0-1.5kHz)
                BandFilter::new(32), // Mid band (1.5-6kHz)
                BandFilter::new(16), // High band (6-24kHz)
            ],
            ns_enabled,
            agc_enabled,
            agc_gain: 1.0,
        }
    }

    #[inline]
    fn split3(x: f32, lp1: &mut f32, lp2: &mut f32) -> (f32, f32, f32) {
        // Two 1-pole crossover filters at ~1.5kHz and ~6kHz for 48kHz PCM.
        *lp1 += 0.18 * (x - *lp1);
        *lp2 += 0.55 * (x - *lp2);
        let low = *lp1;
        let mid = *lp2 - *lp1;
        let high = x - *lp2;
        (low, mid, high)
    }
}

impl AudioDspBackend for SubbandAec3Backend {
    fn name(&self) -> &'static str {
        "Subband-AEC3-48k"
    }

    fn feed_render_ref(&mut self, render_mono_48k: &[i16]) {
        for &s in render_mono_48k {
            let x = s as f32 / 32768.0;
            let (lo, mid, hi) = Self::split3(x, &mut self.lp1_ref, &mut self.lp2_ref);
            self.bands[0].push_ref(lo);
            self.bands[1].push_ref(mid);
            self.bands[2].push_ref(hi);
        }
    }

    fn process_capture_mic(&mut self, mic_mono_48k: &mut [i16]) {
        if mic_mono_48k.is_empty() {
            return;
        }
        let n = mic_mono_48k.len();
        let mut cur_pos = self.bands[0].pos;
        if n <= (REF_RING_LEN - 32) {
            cur_pos = cur_pos.wrapping_sub(n) & REF_RING_MASK;
        }
        let mut energy_sum = 0.0f32;
        for sample in mic_mono_48k.iter_mut() {
            cur_pos = (cur_pos + 1) & REF_RING_MASK;
            let m = *sample as f32 / 32768.0;
            let (lo, mid, hi) = Self::split3(m, &mut self.lp1_mic, &mut self.lp2_mic);
            let out = self.bands[0].cancel_at(cur_pos, lo)
                + self.bands[1].cancel_at(cur_pos, mid)
                + self.bands[2].cancel_at(cur_pos, hi);
            energy_sum += out * out;
            *sample = (out * 32768.0).round().clamp(i16::MIN as f32, i16::MAX as f32) as i16;
        }
        let rms = (energy_sum / mic_mono_48k.len().max(1) as f32).sqrt();
        let ns_gain = if self.ns_enabled && rms < 0.0045 { 0.18 } else { 1.0 };
        let total_gain = if self.agc_enabled && rms > 0.008 {
            let desired = (0.14 / rms).clamp(0.5, 2.2);
            self.agc_gain = self.agc_gain * 0.92 + desired * 0.08;
            ns_gain * self.agc_gain
        } else {
            ns_gain
        };
        if (total_gain - 1.0).abs() > 0.01 {
            for s in mic_mono_48k.iter_mut() {
                *s = (*s as f32 * total_gain)
                    .round()
                    .clamp(i16::MIN as f32, i16::MAX as f32) as i16;
            }
        }
    }

    fn reset(&mut self) {
        self.lp1_ref = 0.0;
        self.lp2_ref = 0.0;
        self.lp1_mic = 0.0;
        self.lp2_mic = 0.0;
        for b in &mut self.bands {
            b.reset();
        }
        self.agc_gain = 1.0;
    }
}

enum DspCommand {
    RenderRef(Vec<i16>),
    ProcessMic(Vec<i16>),
    Reset,
    Shutdown,
}

#[derive(Clone)]
pub struct DspRenderRefHandle {
    cmd_tx: SyncSender<DspCommand>,
}

impl DspRenderRefHandle {
    pub fn try_feed_render_ref(&self, render_mono_48k: Vec<i16>) -> bool {
        !matches!(
            self.cmd_tx.try_send(DspCommand::RenderRef(render_mono_48k)),
            Err(TrySendError::Full(_)) | Err(TrySendError::Disconnected(_))
        )
    }

    pub fn reset(&self) {
        let _ = self.cmd_tx.try_send(DspCommand::Reset);
    }
}

/// Isolated dedicated OS-thread Audio DSP worker with bounded non-blocking queues.
/// Guarantees audio DSP never contends with QUIC transport, capture, or video encode threads.
pub struct IsolatedAudioDspWorker {
    cmd_tx: SyncSender<DspCommand>,
    out_rx: mpsc::Receiver<Vec<i16>>,
    handle: Option<JoinHandle<()>>,
}

impl IsolatedAudioDspWorker {
    pub fn render_ref_handle(&self) -> DspRenderRefHandle {
        DspRenderRefHandle {
            cmd_tx: self.cmd_tx.clone(),
        }
    }
    pub fn spawn(mut backend: Box<dyn AudioDspBackend>) -> Self {
        let (cmd_tx, cmd_rx) = mpsc::sync_channel::<DspCommand>(16);
        let (out_tx, out_rx) = mpsc::sync_channel::<Vec<i16>>(16);
        let handle = std::thread::Builder::new()
            .name("qlink-audio-dsp".into())
            .spawn(move || {
                let _mmcss_guard = crate::mmcss::MmcssGuard::enter("Pro Audio");
                while let Ok(cmd) = cmd_rx.recv() {
                    match cmd {
                        DspCommand::RenderRef(r) => backend.feed_render_ref(&r),
                        DspCommand::ProcessMic(mut m) => {
                            backend.process_capture_mic(&mut m);
                            let _ = out_tx.try_send(m);
                        }
                        DspCommand::Reset => backend.reset(),
                        DspCommand::Shutdown => break,
                    }
                }
            })
            .expect("spawn qlink-audio-dsp thread");
        Self {
            cmd_tx,
            out_rx,
            handle: Some(handle),
        }
    }

    /// Non-blocking far-end render reference feed (drops cleanly if DSP thread is saturated).
    pub fn try_feed_render_ref(&self, render_mono_48k: Vec<i16>) -> bool {
        !matches!(
            self.cmd_tx.try_send(DspCommand::RenderRef(render_mono_48k)),
            Err(TrySendError::Full(_)) | Err(TrySendError::Disconnected(_))
        )
    }

    /// Non-blocking near-end mic frame submission.
    pub fn try_submit_mic(&self, mic_mono_48k: Vec<i16>) -> bool {
        !matches!(
            self.cmd_tx.try_send(DspCommand::ProcessMic(mic_mono_48k)),
            Err(TrySendError::Full(_)) | Err(TrySendError::Disconnected(_))
        )
    }

    pub fn try_recv_clean_mic(&self) -> Option<Vec<i16>> {
        self.out_rx.try_recv().ok()
    }

    pub fn recv_clean_mic_timeout(&self, timeout: std::time::Duration) -> Option<Vec<i16>> {
        self.out_rx.recv_timeout(timeout).ok()
    }

    pub fn reset(&self) {
        let _ = self.cmd_tx.try_send(DspCommand::Reset);
    }
}

impl Drop for IsolatedAudioDspWorker {
    fn drop(&mut self) {
        let _ = self.cmd_tx.send(DspCommand::Shutdown);
        if let Some(h) = self.handle.take() {
            let _ = h.join();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{Duration, Instant};

    #[test]
    fn aec3_nlms_cancels_correlated_acoustic_echo_and_stays_under_2ms_per_10ms_frame() {
        let mut aec = Aec3NlmsBackend::new(false, false);
        // Simulate 4ms acoustic speaker-to-mic delay (192 samples @ 48 kHz) + 0.65 gain echo
        let delay_samples = 192usize;
        let total_frames = 80usize; // 800ms convergence test
        let mut render_history = vec![0i16; delay_samples];
        let mut initial_err_power = 0.0f64;
        let mut converged_err_power = 0.0f64;

        let mut lfsr = 0xACE1_u32;
        let mut lp = 0.0f32;
        let t0 = Instant::now();
        for f in 0..total_frames {
            // Broadband speech-band excitation (band-limited < 4 kHz via 1-pole LP)
            let mut render = vec![0i16; DSP_FRAME_SAMPLES_48K];
            for s in &mut render {
                let bit = ((lfsr >> 0) ^ (lfsr >> 2) ^ (lfsr >> 3) ^ (lfsr >> 5)) & 1;
                lfsr = (lfsr >> 1) | (bit << 15);
                let white = if (lfsr & 1) == 0 { 1.0f32 } else { -1.0f32 };
                lp = lp * 0.72 + white * 0.28;
                *s = (lp * 18_000.0) as i16;
            }
            render_history.extend_from_slice(&render);
            let start = render_history.len() - DSP_FRAME_SAMPLES_48K - delay_samples;
            let mut mic: Vec<i16> = render_history[start..start + DSP_FRAME_SAMPLES_48K]
                .iter()
                .map(|&x| ((x as f32) * 0.65) as i16)
                .collect();

            aec.feed_render_ref(&render);
            aec.process_capture_mic(&mut mic);

            let pwr: f64 = mic.iter().map(|&s| (s as f64).powi(2)).sum::<f64>()
                / DSP_FRAME_SAMPLES_48K as f64;
            if f == 1 {
                initial_err_power = pwr;
            }
            if f >= total_frames - 10 {
                converged_err_power += pwr / 10.0;
            }
        }
        let elapsed_per_frame = t0.elapsed() / total_frames as u32;
        let erle_db = 10.0 * (initial_err_power / converged_err_power.max(1.0)).log10();
        assert!(
            erle_db >= 12.0,
            "AEC must achieve >= 12 dB echo return loss enhancement, got {erle_db:.1} dB"
        );
        let budget = if cfg!(debug_assertions) {
            Duration::from_millis(8)
        } else {
            Duration::from_millis(2)
        };
        assert!(
            elapsed_per_frame < budget,
            "AEC must stay under {budget:?} per 10ms frame, got {elapsed_per_frame:?}"
        );
    }

    #[test]
    fn isolated_audio_dsp_worker_processes_frames_off_calling_thread() {
        let worker = IsolatedAudioDspWorker::spawn(Box::new(Aec3NlmsBackend::default()));
        let frame = vec![1000i16; DSP_FRAME_SAMPLES_48K];
        assert!(worker.try_feed_render_ref(frame.clone()));
        assert!(worker.try_submit_mic(frame));
        let clean = worker
            .recv_clean_mic_timeout(Duration::from_millis(500))
            .expect("isolated DSP thread must return processed frame");
        assert_eq!(clean.len(), DSP_FRAME_SAMPLES_48K);
    }

    #[test]
    fn subband_aec3_cancels_synthetic_echo_within_budget() {
        let mut aec = SubbandAec3Backend::new(false, false);
        let delay = 6usize;
        let total_frames = 80usize;
        let mut ref_hist = vec![0i16; delay + total_frames * DSP_FRAME_SAMPLES_48K];
        let mut state = 0xCAFE_BABEu32;
        for s in &mut ref_hist[delay..] {
            state = state.wrapping_mul(1664525).wrapping_add(1013904223);
            *s = (((state >> 16) as i16) / 3).clamp(-9000, 9000);
        }
        let t0 = Instant::now();
        let mut init_pwr = 0.0f64;
        let mut final_pwr = 0.0f64;
        for f in 0..total_frames {
            let off = delay + f * DSP_FRAME_SAMPLES_48K;
            let far = &ref_hist[off..off + DSP_FRAME_SAMPLES_48K];
            let mut mic = vec![0i16; DSP_FRAME_SAMPLES_48K];
            for i in 0..DSP_FRAME_SAMPLES_48K {
                mic[i] = (f32::from(ref_hist[off + i - delay]) * 0.65) as i16;
            }
            aec.feed_render_ref(far);
            aec.process_capture_mic(&mut mic);
            let pwr: f64 = mic.iter().map(|&s| f64::from(s) * f64::from(s)).sum::<f64>()
                / DSP_FRAME_SAMPLES_48K as f64;
            if f < 4 {
                init_pwr += pwr / 4.0;
            }
            if f >= total_frames - 10 {
                final_pwr += pwr / 10.0;
            }
        }
        let erle_db = 10.0 * (init_pwr / final_pwr.max(1.0)).log10();
        assert!(erle_db >= 10.0, "SubbandAec3 ERLE too low: {erle_db:.1} dB");
        let per_frame = t0.elapsed() / total_frames as u32;
        let budget = if cfg!(debug_assertions) {
            Duration::from_millis(12)
        } else {
            Duration::from_millis(2)
        };
        assert!(per_frame < budget, "SubbandAec3 frame budget exceeded: {per_frame:?}");
    }
}
