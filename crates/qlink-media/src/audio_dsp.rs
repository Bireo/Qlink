//! Isolated Real-Time Audio DSP Pipeline: Trait Boundary, Pure-Rust PBFDAF AEC3, Wait-Free SPSC, NS & AGC.
//!
//! Architecture Invariants:
//! - Completely decoupled from network, QUIC, and video threads via `IsolatedAudioDspWorker`
//!   (dedicated OS thread + Wait-Free SPSC fixed-frame rings + Dekker `SeqCst` wakeup -> 0 heap allocs on hot path).
//! - Pluggable `AudioDspBackend` trait: desktop defaults to `AdaptiveAec3Backend` (`PbfdafAec3Backend`
//!   >= 160 ms tail + 0–250 ms Matched-Filter delay estimator + Main/Shadow dual filter + RES/CNG,
//!   with zero-restart live `QLINK_AUDIO_AEC=legacy_nlms` fallback to `SubbandAec3Backend`).
//! - 100% pure Rust, zero external DSP/FFT/ringbuf crate dependencies, zero Win32 APIs (cross-platform).
//! - Hard real-time budget: `< 2ms` processing time per 10ms mono frame (480 samples @ 48 kHz).

use std::cell::UnsafeCell;
use std::collections::VecDeque;
use std::f32::consts::PI;
use std::mem::MaybeUninit;
use std::sync::atomic::{fence, AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle, Thread};
use std::time::{Duration, Instant};

/// Standard 10ms frame size at 48 kHz mono (matches WebRTC AEC3 / Opus 10ms framing).
pub const DSP_FRAME_SAMPLES_48K: usize = 480;
/// 实时检测音频回声消除 Kill-Switch（严禁使用 `OnceLock`/`LazyLock`）。
/// 当 `QLINK_AUDIO_AEC` 忽略大小写等于 `"legacy_nlms"` 时返回 `true`。
pub fn is_legacy_aec_enabled() -> bool {
    std::env::var_os("QLINK_AUDIO_AEC")
        .and_then(|v| v.into_string().ok())
        .is_some_and(|v| v.trim().eq_ignore_ascii_case("legacy_nlms"))
}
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

// ============================================================================
// 纯 Rust Radix-2 实数 FFT 模块（预计算旋转因子，热路径 0 堆分配）
// ============================================================================

#[derive(Clone, Copy, Debug, Default, PartialEq)]
#[repr(C)]
struct Cpx {
    re: f32,
    im: f32,
}

impl Cpx {
    #[inline(always)]
    const fn new(re: f32, im: f32) -> Self {
        Self { re, im }
    }

    #[inline(always)]
    fn conj(self) -> Self {
        Self {
            re: self.re,
            im: -self.im,
        }
    }

    #[inline(always)]
    fn norm_sq(self) -> f32 {
        self.re * self.re + self.im * self.im
    }

    #[inline(always)]
    fn add(self, rhs: Self) -> Self {
        Self {
            re: self.re + rhs.re,
            im: self.im + rhs.im,
        }
    }

    #[inline(always)]
    fn sub(self, rhs: Self) -> Self {
        Self {
            re: self.re - rhs.re,
            im: self.im - rhs.im,
        }
    }

    #[inline(always)]
    fn mul(self, rhs: Self) -> Self {
        Self {
            re: self.re * rhs.re - self.im * rhs.im,
            im: self.re * rhs.im + self.im * rhs.re,
        }
    }

    #[inline(always)]
    fn mul_conj(self, rhs: Self) -> Self {
        // self * conj(rhs)
        Self {
            re: self.re * rhs.re + self.im * rhs.im,
            im: self.im * rhs.re - self.re * rhs.im,
        }
    }
}

struct Radix2CpxFft {
    n: usize,
    bitrev: Vec<usize>,
    twiddles: Vec<Cpx>,
}

impl Radix2CpxFft {
    fn new(n: usize) -> Self {
        assert!(n.is_power_of_two() && n >= 2);
        let log_n = n.trailing_zeros() as usize;
        let mut bitrev = vec![0usize; n];
        for (i, slot) in bitrev.iter_mut().enumerate() {
            let mut x = i;
            let mut rev = 0usize;
            for _ in 0..log_n {
                rev = (rev << 1) | (x & 1);
                x >>= 1;
            }
            *slot = rev;
        }
        let mut twiddles = Vec::with_capacity(n / 2);
        for k in 0..(n / 2) {
            let angle = -2.0 * PI * (k as f32) / (n as f32);
            twiddles.push(Cpx::new(angle.cos(), angle.sin()));
        }
        Self {
            n,
            bitrev,
            twiddles,
        }
    }

    #[inline]
    fn forward(&self, buf: &mut [Cpx]) {
        let n = self.n;
        debug_assert_eq!(buf.len(), n);
        for (i, &rev) in self.bitrev.iter().enumerate() {
            if i < rev {
                buf.swap(i, rev);
            }
        }
        let mut half = 1usize;
        while half < n {
            let step_size = half << 1;
            let tw_stride = n / step_size;
            let mut base = 0usize;
            while base < n {
                for j in 0..half {
                    let w = self.twiddles[j * tw_stride];
                    let u = buf[base + j];
                    let t = w.mul(buf[base + j + half]);
                    buf[base + j] = u.add(t);
                    buf[base + j + half] = u.sub(t);
                }
                base += step_size;
            }
            half = step_size;
        }
    }

    #[inline]
    fn inverse(&self, buf: &mut [Cpx]) {
        for c in buf.iter_mut() {
            c.im = -c.im;
        }
        self.forward(buf);
        let inv_n = 1.0 / (self.n as f32);
        for c in buf.iter_mut() {
            c.re *= inv_n;
            c.im = -c.im * inv_n;
        }
    }
}

struct RealFft {
    n: usize,
    m: usize,
    cpx: Radix2CpxFft,
    unpack_tw: Vec<Cpx>,
}

impl RealFft {
    fn new(n: usize) -> Self {
        assert!(n.is_power_of_two() && n >= 4);
        let m = n / 2;
        let cpx = Radix2CpxFft::new(m);
        let mut unpack_tw = Vec::with_capacity(m);
        for k in 0..m {
            let angle = -2.0 * PI * (k as f32) / (n as f32);
            unpack_tw.push(Cpx::new(angle.cos(), angle.sin()));
        }
        Self {
            n,
            m,
            cpx,
            unpack_tw,
        }
    }

    #[inline]
    fn forward(&self, time_in: &[f32], freq_out: &mut [Cpx], scratch: &mut [Cpx]) {
        let m = self.m;
        debug_assert_eq!(time_in.len(), self.n);
        debug_assert_eq!(freq_out.len(), m + 1);
        debug_assert_eq!(scratch.len(), m);

        for k in 0..m {
            scratch[k] = Cpx::new(time_in[2 * k], time_in[2 * k + 1]);
        }
        self.cpx.forward(scratch);

        freq_out[0] = Cpx::new(scratch[0].re + scratch[0].im, 0.0);
        freq_out[m] = Cpx::new(scratch[0].re - scratch[0].im, 0.0);

        for k in 1..m {
            let zk = scratch[k];
            let zmk = scratch[m - k].conj();
            let even = Cpx::new(0.5 * (zk.re + zmk.re), 0.5 * (zk.im + zmk.im));
            let diff = zk.sub(zmk);
            let odd = Cpx::new(0.5 * diff.im, -0.5 * diff.re);
            freq_out[k] = even.add(self.unpack_tw[k].mul(odd));
        }
    }

    #[inline]
    fn inverse(&self, freq_in: &[Cpx], time_out: &mut [f32], scratch: &mut [Cpx]) {
        let m = self.m;
        debug_assert_eq!(freq_in.len(), m + 1);
        debug_assert_eq!(time_out.len(), self.n);
        debug_assert_eq!(scratch.len(), m);

        scratch[0] = Cpx::new(
            0.5 * (freq_in[0].re + freq_in[m].re),
            0.5 * (freq_in[0].re - freq_in[m].re),
        );
        for k in 1..m {
            let xk = freq_in[k];
            let xmk = freq_in[m - k].conj();
            let even = Cpx::new(0.5 * (xk.re + xmk.re), 0.5 * (xk.im + xmk.im));
            let diff = Cpx::new(0.5 * (xk.re - xmk.re), 0.5 * (xk.im - xmk.im));
            let odd = self.unpack_tw[k].conj().mul(diff);
            scratch[k] = Cpx::new(even.re - odd.im, even.im + odd.re);
        }
        self.cpx.inverse(scratch);
        for k in 0..m {
            time_out[2 * k] = scratch[k].re;
            time_out[2 * k + 1] = scratch[k].im;
        }
    }
}

// ============================================================================
// 纯 Rust PBFDAF / WebRTC AEC3 内核（>= 160ms 尾长 + 0-250ms 延迟估计 + 主/影双滤波器 + RES/CNG）
// ============================================================================

const PBFDAF_FFT_N: usize = 512;
const PBFDAF_HOP: usize = 240; // 5.0 ms @ 48 kHz（每 10ms 帧拆 2 个子块，零额外分帧延迟）
const PBFDAF_OVERLAP: usize = PBFDAF_FFT_N - PBFDAF_HOP; // 272 样本重叠保存长度
const PBFDAF_BINS: usize = PBFDAF_FFT_N / 2 + 1; // 257 bins
const PBFDAF_PARTITIONS: usize = 36; // 36 * 5 ms = 180 ms 有效滤波器尾长（>= 128 ms）
const PBFDAF_CONSTRAIN_PER_SUBBLOCK: usize = 18; // 每子块约束 18 个分区，每 10ms 帧全覆盖 36 分区

// 48 kHz 远端延迟预对齐环形缓冲（覆盖 0-250ms 及滤波器历史）
const DELAY_RING_48K_LEN: usize = 32_768; // ~682 ms @ 48 kHz，2 的幂掩码
const DELAY_RING_48K_MASK: usize = DELAY_RING_48K_LEN - 1;
const MAX_ALIGN_DELAY_48K: usize = 12_000; // 250 ms @ 48 kHz

// 无混叠 2 kHz Matched Filter 延迟估计参数（520 + 80 <= 1024，彻底消除循环卷积混叠）
const DECIM_FACTOR: usize = 24; // 48 kHz -> 2 kHz
const DELAY_FFT_N: usize = 1024;
const DELAY_FFT_BINS: usize = DELAY_FFT_N / 2 + 1;
const DELAY_MIC_WIN_2K: usize = 80; // 40 ms @ 2 kHz
const DELAY_HIST_2K: usize = 520; // 260 ms 历史（覆盖 0-250ms 滞后）
const DELAY_SEG_2K: usize = DELAY_HIST_2K + DELAY_MIC_WIN_2K; // 600 <= 1024
const DELAY_RING_2K_LEN: usize = 1024;
const DELAY_RING_2K_MASK: usize = DELAY_RING_2K_LEN - 1;
const MAX_LAG_2K: usize = 500; // 250 ms @ 2 kHz

/// 纯 Rust 分块频域自适应回声消除内核（WebRTC AEC3 架构核心组件）。
pub struct PbfdafAec3Backend {
    fft512: RealFft,
    fft1024: RealFft,
    fft_scratch_512: Vec<Cpx>,
    fft_scratch_1024: Vec<Cpx>,

    // 48 kHz 远端参考延迟环与预对齐状态
    ref_delay_ring: Vec<f32>,
    ref_write_pos: usize,
    ref_read_pos: usize,
    aligned_delay_samples: usize,
    ref_overlap: [f32; PBFDAF_OVERLAP],
    mic_overlap: [f32; PBFDAF_OVERLAP],
    err_overlap: [f32; PBFDAF_OVERLAP],

    // 2 kHz 降采样 Matched Filter 延迟估计器
    decim_ref_acc: f32,
    decim_ref_cnt: usize,
    decim_mic_acc: f32,
    decim_mic_cnt: usize,
    ref_2k_ring: Vec<f32>,
    ref_2k_pos: usize,
    mic_2k_ring: Vec<f32>,
    mic_2k_pos: usize,
    candidate_lag_2k: Option<usize>,
    candidate_hits: u32,
    delay_locked: bool,

    // PBFDAF 频域分区参考历史与主/影双滤波器
    x_hist: Vec<Vec<Cpx>>, // [PBFDAF_PARTITIONS][PBFDAF_BINS]
    x_head: usize,
    w_main: Vec<Vec<Cpx>>,   // [PBFDAF_PARTITIONS][PBFDAF_BINS]
    w_shadow: Vec<Vec<Cpx>>, // [PBFDAF_PARTITIONS][PBFDAF_BINS]
    constrain_cursor: usize,

    // 频域工作区（构造期一次分配，热路径 0 堆分配）
    time_buf_512: Vec<f32>,
    y_main_f: Vec<Cpx>,
    y_shadow_f: Vec<Cpx>,
    d_f: Vec<Cpx>,
    e_lin_f: Vec<Cpx>,
    y_main_t: Vec<f32>,
    y_shadow_t: Vec<f32>,
    grad_t: Vec<f32>,
    res_t: Vec<f32>,

    // 频域统计、双讲检测与 RES / NS / CNG / AGC 状态
    s_xx: Vec<f32>,
    s_dd: Vec<f32>,
    s_ee: Vec<f32>,
    s_yy: Vec<f32>,
    erle_est: Vec<f32>,
    s_noise: Vec<f32>,
    res_gain: Vec<f32>,
    res_gain_smooth: Vec<f32>,
    e_mic_ema: f32,
    e_main_ema: f32,
    e_shadow_ema: f32,
    far_energy_ema: f32,
    far_peak_ema: f32,
    far_silent_frames: u32,
    adapt_hold_subblocks: u32,
    cng_rng: u32,
    agc_gain: f32,
    ns_enabled: bool,
    agc_enabled: bool,

    // 1024 点延迟互相关临时缓冲
    delay_a_t: Vec<f32>,
    delay_b_t: Vec<f32>,
    delay_a_f: Vec<Cpx>,
    delay_b_f: Vec<Cpx>,
    delay_corr_t: Vec<f32>,

    // 未满 240 样本时的残余收集（仅用于非 480 对齐调用兼容）
    pending_ref: VecDeque<f32>,
}

impl Default for PbfdafAec3Backend {
    fn default() -> Self {
        Self::new(true, true)
    }
}

impl PbfdafAec3Backend {
    pub fn new(ns_enabled: bool, agc_enabled: bool) -> Self {
        Self {
            fft512: RealFft::new(PBFDAF_FFT_N),
            fft1024: RealFft::new(DELAY_FFT_N),
            fft_scratch_512: vec![Cpx::default(); PBFDAF_FFT_N / 2],
            fft_scratch_1024: vec![Cpx::default(); DELAY_FFT_N / 2],
            ref_delay_ring: vec![0.0; DELAY_RING_48K_LEN],
            ref_write_pos: 0,
            ref_read_pos: 0,
            aligned_delay_samples: 0,
            ref_overlap: [0.0; PBFDAF_OVERLAP],
            mic_overlap: [0.0; PBFDAF_OVERLAP],
            err_overlap: [0.0; PBFDAF_OVERLAP],
            decim_ref_acc: 0.0,
            decim_ref_cnt: 0,
            decim_mic_acc: 0.0,
            decim_mic_cnt: 0,
            ref_2k_ring: vec![0.0; DELAY_RING_2K_LEN],
            ref_2k_pos: 0,
            mic_2k_ring: vec![0.0; DELAY_RING_2K_LEN],
            mic_2k_pos: 0,
            candidate_lag_2k: None,
            candidate_hits: 0,
            delay_locked: false,
            x_hist: vec![vec![Cpx::default(); PBFDAF_BINS]; PBFDAF_PARTITIONS],
            x_head: 0,
            w_main: vec![vec![Cpx::default(); PBFDAF_BINS]; PBFDAF_PARTITIONS],
            w_shadow: vec![vec![Cpx::default(); PBFDAF_BINS]; PBFDAF_PARTITIONS],
            constrain_cursor: 0,
            time_buf_512: vec![0.0; PBFDAF_FFT_N],
            y_main_f: vec![Cpx::default(); PBFDAF_BINS],
            y_shadow_f: vec![Cpx::default(); PBFDAF_BINS],
            d_f: vec![Cpx::default(); PBFDAF_BINS],
            e_lin_f: vec![Cpx::default(); PBFDAF_BINS],
            y_main_t: vec![0.0; PBFDAF_FFT_N],
            y_shadow_t: vec![0.0; PBFDAF_FFT_N],
            grad_t: vec![0.0; PBFDAF_FFT_N],
            res_t: vec![0.0; PBFDAF_FFT_N],
            s_xx: vec![0.0; PBFDAF_BINS],
            s_dd: vec![0.0; PBFDAF_BINS],
            s_ee: vec![0.0; PBFDAF_BINS],
            s_yy: vec![0.0; PBFDAF_BINS],
            erle_est: vec![4.0; PBFDAF_BINS],
            s_noise: vec![1e-7; PBFDAF_BINS],
            res_gain: vec![1.0; PBFDAF_BINS],
            res_gain_smooth: vec![1.0; PBFDAF_BINS],
            e_mic_ema: 0.0,
            e_main_ema: 0.0,
            e_shadow_ema: 0.0,
            far_energy_ema: 0.0,
            far_peak_ema: 0.0,
            far_silent_frames: 60,
            adapt_hold_subblocks: 0,
            cng_rng: 0x9E37_79B9,
            agc_gain: 1.0,
            ns_enabled,
            agc_enabled,
            delay_a_t: vec![0.0; DELAY_FFT_N],
            delay_b_t: vec![0.0; DELAY_FFT_N],
            delay_a_f: vec![Cpx::default(); DELAY_FFT_BINS],
            delay_b_f: vec![Cpx::default(); DELAY_FFT_BINS],
            delay_corr_t: vec![0.0; DELAY_FFT_N],
            pending_ref: VecDeque::with_capacity(1024),
        }
    }

    /// 返回当前已锁定的延迟预对齐量（48 kHz 样本数，供诊断与单测校验）。
    pub fn aligned_delay_samples(&self) -> usize {
        self.aligned_delay_samples
    }

    #[inline]
    fn next_cng_sample(&mut self) -> f32 {
        // xorshift32 伪随机白噪声（[-1.0, 1.0]），零锁零系统调用
        let mut x = self.cng_rng;
        x ^= x << 13;
        x ^= x >> 17;
        x ^= x << 5;
        self.cng_rng = x;
        ((x as i32) >> 16) as f32 / 32768.0
    }

    /// 从当前对齐延迟重新回填 PBFDAF 历史频谱，避免延迟切换后等待 180ms 管道预热。
    fn rebuild_x_hist_from_delay_ring(&mut self) {
        self.x_head = 0;
        let base_end = self.ref_write_pos.wrapping_sub(self.aligned_delay_samples);
        self.ref_read_pos = base_end & DELAY_RING_48K_MASK;

        // 填充 ref_overlap 使其对应 base_end 之前的 PBFDAF_OVERLAP 样本
        for (i, slot) in self.ref_overlap.iter_mut().enumerate() {
            let idx = base_end.wrapping_sub(PBFDAF_OVERLAP - i) & DELAY_RING_48K_MASK;
            *slot = self.ref_delay_ring[idx];
        }

        // 从最老分区回填到最新分区
        for p in (0..PBFDAF_PARTITIONS).rev() {
            let block_end = base_end.wrapping_sub(p * PBFDAF_HOP);
            for i in 0..PBFDAF_FFT_N {
                let idx = block_end.wrapping_sub(PBFDAF_FFT_N - i) & DELAY_RING_48K_MASK;
                self.time_buf_512[i] = self.ref_delay_ring[idx];
            }
            let slot_idx = (self.x_head + p) % PBFDAF_PARTITIONS;
            self.fft512
                .forward(&self.time_buf_512, &mut self.x_hist[slot_idx], &mut self.fft_scratch_512);
        }
    }

    /// 基于 2 kHz 无混叠互相关估计 `0..250 ms` 声学/缓冲延迟偏移并动态预对齐。
    fn estimate_and_update_delay(&mut self) {
        // 读取最近 DELAY_SEG_2K 远端样本和 DELAY_MIC_WIN_2K 近端样本
        let mut ref_pwr = 0.0f32;
        for i in 0..DELAY_SEG_2K {
            let idx = self
                .ref_2k_pos
                .wrapping_sub(DELAY_SEG_2K - 1 - i)
                & DELAY_RING_2K_MASK;
            let v = self.ref_2k_ring[idx];
            self.delay_a_t[i] = v;
            ref_pwr += v * v;
        }
        self.delay_a_t[DELAY_SEG_2K..DELAY_FFT_N].fill(0.0);

        let mut mic_pwr = 0.0f32;
        for i in 0..DELAY_MIC_WIN_2K {
            let idx = self
                .mic_2k_pos
                .wrapping_sub(DELAY_MIC_WIN_2K - 1 - i)
                & DELAY_RING_2K_MASK;
            let v = self.mic_2k_ring[idx];
            // 时间反转用于线性互相关卷积
            self.delay_b_t[DELAY_MIC_WIN_2K - 1 - i] = v;
            mic_pwr += v * v;
        }
        self.delay_b_t[DELAY_MIC_WIN_2K..DELAY_FFT_N].fill(0.0);

        if ref_pwr < 1e-4 || mic_pwr < 1e-4 {
            return;
        }

        self.fft1024
            .forward(&self.delay_a_t, &mut self.delay_a_f, &mut self.fft_scratch_1024);
        self.fft1024
            .forward(&self.delay_b_t, &mut self.delay_b_f, &mut self.fft_scratch_1024);

        for k in 0..DELAY_FFT_BINS {
            self.delay_a_f[k] = self.delay_a_f[k].mul(self.delay_b_f[k]);
        }
        self.fft1024
            .inverse(&self.delay_a_f, &mut self.delay_corr_t, &mut self.fft_scratch_1024);

        // 有效线性 lag 范围：lag = 0..=MAX_LAG_2K -> n = (DELAY_SEG_2K - 1) - lag
        let n_zero = DELAY_SEG_2K - 1; // 599
        let n_min = n_zero - MAX_LAG_2K; // 99
        let mut best_lag = 0usize;
        let mut best_abs = 0.0f32;
        let mut sum_abs = 0.0f32;
        let count = (MAX_LAG_2K + 1) as f32;

        for lag in 0..=MAX_LAG_2K {
            let v = self.delay_corr_t[n_zero - lag].abs();
            sum_abs += v;
            if v > best_abs {
                best_abs = v;
                best_lag = lag;
            }
        }
        let _ = n_min;
        let mean_abs = (sum_abs / count).max(1e-9);
        let peak_ratio = best_abs / mean_abs;
        if peak_ratio < 4.0 || mic_pwr < 2e-3 {
            return;
        }

        // 确认滞后稳定性：连续命中（误差 <= 6ms = 12 样本 @ 2kHz）才切换预对齐，避免相位抖动
        if let Some(prev) = self.candidate_lag_2k {
            if prev.abs_diff(best_lag) <= 12 {
                self.candidate_hits = self.candidate_hits.saturating_add(1);
                self.candidate_lag_2k = Some(best_lag);
            } else {
                self.candidate_lag_2k = Some(best_lag);
                self.candidate_hits = 1;
            }
        } else {
            self.candidate_lag_2k = Some(best_lag);
            self.candidate_hits = 1;
        }

        let needed_hits = if self.delay_locked { 5 } else { 3 };
        if self.candidate_hits < needed_hits {
            return;
        }

        // 留出 12ms (576 samples) 因果前导，将整个 RIR（含峰值前早期直达声）完整放入 180ms 窗内
        let raw_delay_48k = best_lag * DECIM_FACTOR;
        let target_delay_48k = raw_delay_48k.saturating_sub(576).min(MAX_ALIGN_DELAY_48K);

        if !self.delay_locked || target_delay_48k.abs_diff(self.aligned_delay_samples) >= 1920 {
            self.aligned_delay_samples = target_delay_48k;
            self.delay_locked = true;
            // 重置滤波权重以在新对齐位置快速收敛
            for p in 0..PBFDAF_PARTITIONS {
                self.w_main[p].fill(Cpx::default());
                self.w_shadow[p].fill(Cpx::default());
            }
            self.e_main_ema = 0.0;
            self.e_shadow_ema = 0.0;
            self.adapt_hold_subblocks = 24;
            self.rebuild_x_hist_from_delay_ring();
        }
    }

    /// 约束指定分区的时域梯度/权重，防止圆周卷积混叠。
    #[inline]
    fn constrain_partition(&mut self, p: usize, is_shadow: bool) {
        let w = if is_shadow {
            &mut self.w_shadow[p]
        } else {
            &mut self.w_main[p]
        };
        self.fft512
            .inverse(w, &mut self.grad_t, &mut self.fft_scratch_512);
        // PBFDAF 因果物理抽头长度严格约束为 PBFDAF_OVERLAP + 1 (273) 以内，尾部清零
        self.grad_t[PBFDAF_OVERLAP + 1..PBFDAF_FFT_N].fill(0.0);
        self.fft512
            .forward(&self.grad_t, w, &mut self.fft_scratch_512);
    }

    /// 处理单个 `PBFDAF_HOP` (240 样本 = 5.0 ms @ 48 kHz) 子块，零额外分帧延迟。
    fn process_subblock_240(&mut self, mic_sub: &mut [f32]) {
        debug_assert_eq!(mic_sub.len(), PBFDAF_HOP);

        // 1. 从 ref_delay_ring 读取预对齐远端 240 样本，并更新 512 点 Overlap-Save 输入窗
        self.ref_overlap.copy_within(0..PBFDAF_OVERLAP, 0);
        self.time_buf_512[..PBFDAF_OVERLAP].copy_from_slice(&self.ref_overlap);

        let mut far_sub_pwr = 0.0f32;
        for i in 0..PBFDAF_HOP {
            let x = if !self.pending_ref.is_empty() {
                self.pending_ref.pop_front().unwrap_or(0.0)
            } else {
                // 从已写入延迟环按 aligned_delay_samples 提取；ref_read_pos 已跟踪回放流
                let pos = self.ref_read_pos;
                self.ref_read_pos = (self.ref_read_pos + 1) & DELAY_RING_48K_MASK;
                self.ref_delay_ring[pos]
            };
            self.time_buf_512[PBFDAF_OVERLAP + i] = x;
            far_sub_pwr += x * x;
        }
        // 安全防漂移：保持 ref_read_pos 始终落后 ref_write_pos 约 aligned_delay_samples
        // 若写端超前太多（例如远端未在播放时累积或初始化偏差），夹紧到目标偏移
        let lag_48k = self.ref_write_pos.wrapping_sub(self.ref_read_pos) & DELAY_RING_48K_MASK;
        if lag_48k > MAX_ALIGN_DELAY_48K + 1920
            || (self.aligned_delay_samples > 0 && lag_48k < self.aligned_delay_samples.saturating_sub(960))
        {
            self.ref_read_pos = self
                .ref_write_pos
                .wrapping_sub(self.aligned_delay_samples)
                & DELAY_RING_48K_MASK;
        }

        self.ref_overlap
            .copy_from_slice(&self.time_buf_512[PBFDAF_HOP..PBFDAF_FFT_N]);

        // 2. 前向 FFT 到当前历史环槽位
        self.x_head = if self.x_head == 0 {
            PBFDAF_PARTITIONS - 1
        } else {
            self.x_head - 1
        };
        self.fft512.forward(
            &self.time_buf_512,
            &mut self.x_hist[self.x_head],
            &mut self.fft_scratch_512,
        );

        // 3. 叠加所有分区频域卷积（Main & Shadow）并平滑累计参考功率谱
        self.y_main_f.fill(Cpx::default());
        self.y_shadow_f.fill(Cpx::default());
        for k in 0..PBFDAF_BINS {
            self.s_xx[k] *= 0.65;
        }

        for p in 0..PBFDAF_PARTITIONS {
            let x_slot = &self.x_hist[(self.x_head + p) % PBFDAF_PARTITIONS];
            let wm = &self.w_main[p];
            let ws = &self.w_shadow[p];
            for k in 0..PBFDAF_BINS {
                let xk = x_slot[k];
                self.s_xx[k] += 0.35 * xk.norm_sq();
                self.y_main_f[k] = self.y_main_f[k].add(xk.mul(wm[k]));
                self.y_shadow_f[k] = self.y_shadow_f[k].add(xk.mul(ws[k]));
            }
        }

        self.fft512
            .inverse(&self.y_main_f, &mut self.y_main_t, &mut self.fft_scratch_512);
        self.fft512
            .inverse(&self.y_shadow_f, &mut self.y_shadow_t, &mut self.fft_scratch_512);

        // 4. 提取 Overlap-Save 后半段 240 样本计算线性误差与正交双讲指标
        let mut mic_pwr = 0.0f32;
        let mut main_err_pwr = 0.0f32;
        let mut shadow_err_pwr = 0.0f32;
        let mut main_echo_pwr = 0.0f32;
        let mut dot_dy_main = 0.0f32;

        // 暂存 mic_sub 到 mic_overlap 尾部以便计算频域近端谱 D_f
        self.time_buf_512[..PBFDAF_OVERLAP].copy_from_slice(&self.mic_overlap);
        self.time_buf_512[PBFDAF_OVERLAP..PBFDAF_FFT_N].copy_from_slice(mic_sub);
        self.mic_overlap
            .copy_from_slice(&self.time_buf_512[PBFDAF_HOP..PBFDAF_FFT_N]);
        self.fft512
            .forward(&self.time_buf_512, &mut self.d_f, &mut self.fft_scratch_512);

        for i in 0..PBFDAF_HOP {
            let d = mic_sub[i];
            let ym = self.y_main_t[PBFDAF_OVERLAP + i];
            let ys = self.y_shadow_t[PBFDAF_OVERLAP + i];
            let em = d - ym;
            let es = d - ys;
            mic_pwr += d * d;
            main_err_pwr += em * em;
            shadow_err_pwr += es * es;
            main_echo_pwr += ym * ym;
            dot_dy_main += d * ym;
        }

        let far_sub_mean = far_sub_pwr / (PBFDAF_HOP as f32);
        self.far_energy_ema = self.far_energy_ema * 0.90 + far_sub_mean * 0.10;
        self.far_peak_ema = (self.far_peak_ema * 0.96).max(far_sub_mean);
        let far_active = far_sub_mean > 1e-7 || self.far_energy_ema > 2e-7;
        if far_sub_mean < 1e-7 {
            self.far_silent_frames = self.far_silent_frames.saturating_add(1);
        } else {
            self.far_silent_frames = 0;
        }

        // 若近端麦克风本身接近绝对静默（如测试/静音门限），且当前远端参考为 0，直接归零避免尾部误差反灌
        if mic_pwr < 1e-7 && far_sub_mean < 1e-7 {
            mic_sub.fill(0.0);
            return;
        }

        self.e_mic_ema = self.e_mic_ema * 0.85 + mic_pwr * 0.15;
        self.e_main_ema = self.e_main_ema * 0.85 + main_err_pwr * 0.15;
        self.e_shadow_ema = self.e_shadow_ema * 0.85 + shadow_err_pwr * 0.15;

        // 双讲判断（严格正交性 + 影子滤波器竞争判据）：
        // - `dot_ey = dot_dy_main - main_echo_pwr` 为线性残差 `e_main` 与预测回声 `y_main` 的内积；
        //   若滤波器尚未收敛（例如 `y_main = 0.3 * echo`），`e_main` 与 `y_main` 高度相关（`cos_ey^2 >> 0.12`），
        //   绝不能误判为双讲而冻结收敛！
        // - 只有当 `y_main` 与 `d` 正相匹配且 `e_main` 与 `y_main` 近似正交（`cos_ey^2 < 0.14`），
        //   同时存在明显独立残余能量且影子滤波器也无法比主滤波器收敛更好时，才判定为双讲。
        let mic_mean = mic_pwr / (PBFDAF_HOP as f32);
        let dot_ey = dot_dy_main - main_echo_pwr;
        let cos_ey_sq = (dot_ey * dot_ey) / ((main_err_pwr * main_echo_pwr) + 1e-8);
        let model_matches_echo = main_echo_pwr > 1e-4
            && main_echo_pwr > mic_pwr * 0.08
            && dot_dy_main > main_echo_pwr * 0.45
            && cos_ey_sq < 0.14;
        // Shadow 使用更高步长（1.45 vs 0.95）：若仍在收敛声学路径/混响尾，Shadow 必优于 Main；
        // 刚刚发生 Shadow->Main 切换或权重重置后的 `adapt_hold_subblocks` 窗口内，禁止误冻 Main。
        self.adapt_hold_subblocks = self.adapt_hold_subblocks.saturating_sub(1);
        let shadow_not_converging_better = self.e_shadow_ema >= self.e_main_ema * 0.94;
        let double_talk = (self.adapt_hold_subblocks == 0
            && model_matches_echo
            && shadow_not_converging_better
            && main_err_pwr > main_echo_pwr * 0.14)
            || (mic_mean > self.far_peak_ema * 3.8 + 2e-3 && shadow_err_pwr > mic_pwr * 0.65);

        // 5. Shadow & Main 自适应更新
        if far_active {
            let avg_s_xx = (self.s_xx.iter().sum::<f32>() / (PBFDAF_BINS as f32)).max(1e-4);
            let reg_eps = (avg_s_xx * 0.002).clamp(1e-4, 0.02);

            // 先更新 Shadow（仅在极端近端压制时减速，始终积极跟踪路径突变与延迟跳变）
            self.time_buf_512[..PBFDAF_OVERLAP].fill(0.0);
            for i in 0..PBFDAF_HOP {
                self.time_buf_512[PBFDAF_OVERLAP + i] =
                    mic_sub[i] - self.y_shadow_t[PBFDAF_OVERLAP + i];
            }
            self.fft512
                .forward(&self.time_buf_512, &mut self.e_lin_f, &mut self.fft_scratch_512);

            let shadow_extreme_dt = mic_mean > self.far_peak_ema * 4.5 + 2e-3;
            let mu_shadow_base = if shadow_extreme_dt { 0.10 } else { 1.45 };
            for p in 0..PBFDAF_PARTITIONS {
                let x_slot = &self.x_hist[(self.x_head + p) % PBFDAF_PARTITIONS];
                let ws = &mut self.w_shadow[p];
                for k in 0..PBFDAF_BINS {
                    let norm = self.s_xx[k] + reg_eps;
                    let step = mu_shadow_base / norm;
                    let g = self.e_lin_f[k].mul_conj(x_slot[k]);
                    ws[k].re += step * g.re;
                    ws[k].im += step * g.im;
                }
            }

            // 再更新 Main（双讲门控极低步长保护近端语音不发散）
            for i in 0..PBFDAF_HOP {
                self.time_buf_512[PBFDAF_OVERLAP + i] =
                    mic_sub[i] - self.y_main_t[PBFDAF_OVERLAP + i];
            }
            self.fft512
                .forward(&self.time_buf_512, &mut self.e_lin_f, &mut self.fft_scratch_512);

            let mu_main_base = if double_talk { 0.015 } else { 0.95 };
            for p in 0..PBFDAF_PARTITIONS {
                let x_slot = &self.x_hist[(self.x_head + p) % PBFDAF_PARTITIONS];
                let wm = &mut self.w_main[p];
                for k in 0..PBFDAF_BINS {
                    let norm = self.s_xx[k] + reg_eps;
                    let step = mu_main_base / norm;
                    let g = self.e_lin_f[k].mul_conj(x_slot[k]);
                    wm[k].re += step * g.re;
                    wm[k].im += step * g.im;
                }
            }

            // 轮询分区时域因果约束，杜绝圆周卷绕
            for idx in 0..PBFDAF_CONSTRAIN_PER_SUBBLOCK {
                let p = (self.constrain_cursor + idx) % PBFDAF_PARTITIONS;
                self.constrain_partition(p, true);
                self.constrain_partition(p, false);
            }
            self.constrain_cursor =
                (self.constrain_cursor + PBFDAF_CONSTRAIN_PER_SUBBLOCK) % PBFDAF_PARTITIONS;

            // 主/影残差比对切换 & 发散/路径反相快速重置
            if !double_talk
                && self.e_shadow_ema < self.e_main_ema * 0.85
                && self.e_shadow_ema < self.e_mic_ema * 0.92
            {
                for p in 0..PBFDAF_PARTITIONS {
                    self.w_main[p].copy_from_slice(&self.w_shadow[p]);
                }
                self.e_main_ema = self.e_shadow_ema;
                self.adapt_hold_subblocks = 20;
            } else if self.e_shadow_ema > self.e_mic_ema * 1.45 + 1e-4 {
                // 路径反相或严重发散：清零影子滤波器以最短距离重新收敛
                for p in 0..PBFDAF_PARTITIONS {
                    self.w_shadow[p].fill(Cpx::default());
                }
                self.e_shadow_ema = self.e_mic_ema;
                self.adapt_hold_subblocks = 20;
            }
            if self.e_main_ema > self.e_mic_ema * 1.35 + 1e-4 {
                if self.e_shadow_ema < self.e_mic_ema * 0.95 {
                    for p in 0..PBFDAF_PARTITIONS {
                        self.w_main[p].copy_from_slice(&self.w_shadow[p]);
                    }
                    self.e_main_ema = self.e_shadow_ema;
                    self.adapt_hold_subblocks = 20;
                } else {
                    for p in 0..PBFDAF_PARTITIONS {
                        self.w_main[p].fill(Cpx::default());
                    }
                    self.e_main_ema = self.e_mic_ema;
                    self.adapt_hold_subblocks = 20;
                }
            }
        }

        // 6. 选择较优线性输出，构建 Overlap-Save 线性误差频谱用于 RES / NS
        let use_shadow_out = far_active
            && self.e_shadow_ema < self.e_main_ema * 0.80
            && shadow_err_pwr < main_err_pwr;

        self.time_buf_512[..PBFDAF_OVERLAP].copy_from_slice(&self.err_overlap);
        for i in 0..PBFDAF_HOP {
            let y = if use_shadow_out {
                self.y_shadow_t[PBFDAF_OVERLAP + i]
            } else {
                self.y_main_t[PBFDAF_OVERLAP + i]
            };
            self.time_buf_512[PBFDAF_OVERLAP + i] = mic_sub[i] - y;
        }
        self.err_overlap
            .copy_from_slice(&self.time_buf_512[PBFDAF_HOP..PBFDAF_FFT_N]);

        self.fft512
            .forward(&self.time_buf_512, &mut self.e_lin_f, &mut self.fft_scratch_512);

        // 7. 非线性残余回声抑制（RES / ERLE 维纳谱抑）+ 轻度 NS
        let y_hat_f = if use_shadow_out {
            &self.y_shadow_f
        } else {
            &self.y_main_f
        };
        let mut mean_gain = 0.0f32;
        for k in 0..PBFDAF_BINS {
            let p_d = self.d_f[k].norm_sq();
            let p_e = self.e_lin_f[k].norm_sq();
            let p_y = y_hat_f[k].norm_sq();

            self.s_dd[k] = self.s_dd[k] * 0.65 + p_d * 0.35;
            self.s_ee[k] = self.s_ee[k] * 0.65 + p_e * 0.35;
            self.s_yy[k] = self.s_yy[k] * 0.65 + p_y * 0.35;

            // 噪声谱慢跟踪（仅在能量较低时更新）
            if self.s_ee[k] < self.s_noise[k] {
                self.s_noise[k] = self.s_noise[k] * 0.85 + self.s_ee[k] * 0.15;
            } else {
                self.s_noise[k] = (self.s_noise[k] * 1.002).min(self.s_ee[k].max(1e-8));
            }

            let mut g = 1.0f32;
            if far_active {
                // 仅在单讲时更新长期线性 ERLE 估计，避免双讲期间 ERLE 误跌至 1.0 导致 RES 误杀近端语音
                if !double_talk {
                    let inst_erle = (self.s_dd[k] / (self.s_ee[k] + 1e-8)).clamp(1.0, 64.0);
                    // 路径突变导致残差回升时更快下调 ERLE，确保 RES 及时压制过渡残余
                    let alpha = if inst_erle < self.erle_est[k] { 0.35 } else { 0.12 };
                    self.erle_est[k] = self.erle_est[k] * (1.0 - alpha) + inst_erle * alpha;
                }
                let eff_erle = self.erle_est[k].clamp(1.2, 64.0);
                let s_res = (self.s_yy[k] / eff_erle).max(self.s_yy[k] * 0.025);
                if double_talk {
                    // `s_ee` 已扣除线性预测回声，直接在残余域估算近端语音功率
                    let near_est = (self.s_ee[k] - 0.65 * s_res).max(0.0);
                    g = (near_est / (near_est + 0.25 * s_res + 1e-8)).clamp(0.75, 1.0);
                } else {
                    // 单远端回声深压
                    let clean_est = (self.s_ee[k] - 1.35 * s_res).max(0.0);
                    g = (clean_est / (self.s_ee[k] + 1e-8)).clamp(0.025, 1.0);
                }
            }
            if self.ns_enabled {
                let snr_post = self.s_ee[k] / (self.s_noise[k] + 1e-8);
                if snr_post < 2.2 {
                    let g_ns = ((snr_post - 1.0).max(0.0) / snr_post.max(1e-4)).clamp(0.28, 1.0);
                    g *= g_ns;
                }
            }
            self.res_gain[k] = g;
            mean_gain += g;
        }
        mean_gain /= PBFDAF_BINS as f32;

        // 3-tap 频域平滑保持零相位脉冲支撑极短，消除 Overlap-Save 块边振铃
        self.res_gain_smooth[0] = 0.75 * self.res_gain[0] + 0.25 * self.res_gain[1];
        for k in 1..(PBFDAF_BINS - 1) {
            self.res_gain_smooth[k] =
                0.25 * self.res_gain[k - 1] + 0.50 * self.res_gain[k] + 0.25 * self.res_gain[k + 1];
        }
        self.res_gain_smooth[PBFDAF_BINS - 1] =
            0.25 * self.res_gain[PBFDAF_BINS - 2] + 0.75 * self.res_gain[PBFDAF_BINS - 1];

        for k in 0..PBFDAF_BINS {
            let g = self.res_gain_smooth[k];
            self.e_lin_f[k].re *= g;
            self.e_lin_f[k].im *= g;
        }
        self.fft512
            .inverse(&self.e_lin_f, &mut self.res_t, &mut self.fft_scratch_512);

        // 8. 舒适噪声注入（CNG）：仅在远端活跃且 RES 深抑制时极低幅注入，远端静默后严格衰减归 0
        //    确保不抬高底噪，绝不破坏 host-win `sample.unsigned_abs() < 4` 静音省流门限！
        let cng_amp = if far_active && mean_gain < 0.35 && self.far_silent_frames <= 3 {
            let noise_rms = (self.s_noise[4..64].iter().sum::<f32>() / (60.0 * PBFDAF_FFT_N as f32))
                .sqrt()
                .clamp(0.0, 0.00025);
            noise_rms * (1.0 - mean_gain) * 0.35
        } else {
            0.0
        };

        for (i, dst) in mic_sub.iter_mut().enumerate() {
            let mut out = self.res_t[PBFDAF_OVERLAP + i];
            if cng_amp > 0.0 {
                out += cng_amp * self.next_cng_sample();
            }
            *dst = out;
        }
    }
}

impl AudioDspBackend for PbfdafAec3Backend {
    fn name(&self) -> &'static str {
        "PBFDAF-AEC3-48k"
    }

    fn feed_render_ref(&mut self, render_mono_48k: &[i16]) {
        for &s in render_mono_48k {
            let x = (s as f32) / 32768.0;
            self.ref_delay_ring[self.ref_write_pos] = x;
            self.ref_write_pos = (self.ref_write_pos + 1) & DELAY_RING_48K_MASK;

            self.decim_ref_acc += x;
            self.decim_ref_cnt += 1;
            if self.decim_ref_cnt == DECIM_FACTOR {
                self.ref_2k_pos = (self.ref_2k_pos + 1) & DELAY_RING_2K_MASK;
                self.ref_2k_ring[self.ref_2k_pos] = self.decim_ref_acc / (DECIM_FACTOR as f32);
                self.decim_ref_acc = 0.0;
                self.decim_ref_cnt = 0;
            }
        }
    }

    fn process_capture_mic(&mut self, mic_mono_48k: &mut [i16]) {
        if mic_mono_48k.is_empty() {
            return;
        }
        // 先检查近端原始静音直通，确保纯静默帧（如 Host 静音）零 CNG 污染，保持 unsigned_abs() < 4
        let input_silent = mic_mono_48k.iter().all(|&s| s.unsigned_abs() < 4);

        // 将近端样本同步降采样至 2 kHz，驱动 Matched Filter 延迟估计
        let mut mic_f32 = [0.0f32; DSP_FRAME_SAMPLES_48K];
        let mut offset = 0usize;
        while offset < mic_mono_48k.len() {
            let chunk_len = (mic_mono_48k.len() - offset).min(DSP_FRAME_SAMPLES_48K);
            for i in 0..chunk_len {
                let m = (mic_mono_48k[offset + i] as f32) / 32768.0;
                mic_f32[i] = m;
                self.decim_mic_acc += m;
                self.decim_mic_cnt += 1;
                if self.decim_mic_cnt == DECIM_FACTOR {
                    self.mic_2k_pos = (self.mic_2k_pos + 1) & DELAY_RING_2K_MASK;
                    self.mic_2k_ring[self.mic_2k_pos] = self.decim_mic_acc / (DECIM_FACTOR as f32);
                    self.decim_mic_acc = 0.0;
                    self.decim_mic_cnt = 0;
                }
            }
            if !input_silent {
                self.estimate_and_update_delay();
            }

            let mut sub_off = 0usize;
            while sub_off + PBFDAF_HOP <= chunk_len {
                self.process_subblock_240(&mut mic_f32[sub_off..sub_off + PBFDAF_HOP]);
                sub_off += PBFDAF_HOP;
            }
            // 处理任意非 240 整数倍尾巴（兼容极短测试切片）
            if sub_off < chunk_len {
                let rem = chunk_len - sub_off;
                let mut pad = [0.0f32; PBFDAF_HOP];
                pad[..rem].copy_from_slice(&mic_f32[sub_off..chunk_len]);
                self.process_subblock_240(&mut pad);
                mic_f32[sub_off..chunk_len].copy_from_slice(&pad[..rem]);
            }

            let mut frame_energy = 0.0f32;
            for i in 0..chunk_len {
                frame_energy += mic_f32[i] * mic_f32[i];
            }
            let rms = (frame_energy / (chunk_len.max(1) as f32)).sqrt();

            // AGC 仅在有效语音高于底噪时工作，绝不放大静默底噪
            let agc = if self.agc_enabled && rms > 0.014 {
                let desired = (0.16 / rms).clamp(0.5, 2.2);
                self.agc_gain = self.agc_gain * 0.92 + desired * 0.08;
                self.agc_gain
            } else {
                1.0
            };

            if input_silent && self.far_silent_frames > 3 {
                // 远端静默 + 近端静默：钳位确保绝对满足 < 4 静音省流门限
                for s in &mut mic_mono_48k[offset..offset + chunk_len] {
                    if s.unsigned_abs() >= 4 {
                        *s = 0;
                    }
                }
            } else {
                for i in 0..chunk_len {
                    let v = (mic_f32[i] * agc * 32768.0)
                        .round()
                        .clamp(i16::MIN as f32, i16::MAX as f32) as i16;
                    mic_mono_48k[offset + i] = v;
                }
            }
            offset += chunk_len;
        }
    }

    fn reset(&mut self) {
        self.ref_delay_ring.fill(0.0);
        self.ref_write_pos = 0;
        self.ref_read_pos = 0;
        self.aligned_delay_samples = 0;
        self.ref_overlap.fill(0.0);
        self.mic_overlap.fill(0.0);
        self.err_overlap.fill(0.0);
        self.decim_ref_acc = 0.0;
        self.decim_ref_cnt = 0;
        self.decim_mic_acc = 0.0;
        self.decim_mic_cnt = 0;
        self.ref_2k_ring.fill(0.0);
        self.ref_2k_pos = 0;
        self.mic_2k_ring.fill(0.0);
        self.mic_2k_pos = 0;
        self.candidate_lag_2k = None;
        self.candidate_hits = 0;
        self.delay_locked = false;
        for p in 0..PBFDAF_PARTITIONS {
            self.x_hist[p].fill(Cpx::default());
            self.w_main[p].fill(Cpx::default());
            self.w_shadow[p].fill(Cpx::default());
        }
        self.x_head = 0;
        self.constrain_cursor = 0;
        self.s_xx.fill(0.0);
        self.s_dd.fill(0.0);
        self.s_ee.fill(0.0);
        self.s_yy.fill(0.0);
        self.erle_est.fill(4.0);
        self.s_noise.fill(1e-7);
        self.res_gain.fill(1.0);
        self.res_gain_smooth.fill(1.0);
        self.e_mic_ema = 0.0;
        self.e_main_ema = 0.0;
        self.e_shadow_ema = 0.0;
        self.far_energy_ema = 0.0;
        self.far_peak_ema = 0.0;
        self.far_silent_frames = 60;
        self.adapt_hold_subblocks = 0;
        self.agc_gain = 1.0;
        self.pending_ref.clear();
    }
}

/// 自适应 AEC3 包装后端：默认运行 `PbfdafAec3Backend`，并在每次调用边界实时读取
/// `QLINK_AUDIO_AEC` 实现零重启热切换至 `SubbandAec3Backend`（`legacy_nlms`）。
pub struct AdaptiveAec3Backend {
    pbfdaf: PbfdafAec3Backend,
    legacy: SubbandAec3Backend,
    last_legacy: bool,
}

impl Default for AdaptiveAec3Backend {
    fn default() -> Self {
        Self::new(true, true)
    }
}

impl AdaptiveAec3Backend {
    pub fn new(ns_enabled: bool, agc_enabled: bool) -> Self {
        let legacy_now = is_legacy_aec_enabled();
        Self {
            pbfdaf: PbfdafAec3Backend::new(ns_enabled, agc_enabled),
            legacy: SubbandAec3Backend::new(ns_enabled, agc_enabled),
            last_legacy: legacy_now,
        }
    }

    #[inline]
    fn sync_mode(&mut self) -> bool {
        let legacy_now = is_legacy_aec_enabled();
        if legacy_now != self.last_legacy {
            if legacy_now {
                self.legacy.reset();
            } else {
                self.pbfdaf.reset();
            }
            self.last_legacy = legacy_now;
        }
        legacy_now
    }
}

impl AudioDspBackend for AdaptiveAec3Backend {
    fn name(&self) -> &'static str {
        if is_legacy_aec_enabled() {
            self.legacy.name()
        } else {
            self.pbfdaf.name()
        }
    }

    fn feed_render_ref(&mut self, render_mono_48k: &[i16]) {
        if self.sync_mode() {
            self.legacy.feed_render_ref(render_mono_48k);
        } else {
            self.pbfdaf.feed_render_ref(render_mono_48k);
        }
    }

    fn process_capture_mic(&mut self, mic_mono_48k: &mut [i16]) {
        if self.sync_mode() {
            self.legacy.process_capture_mic(mic_mono_48k);
        } else {
            self.pbfdaf.process_capture_mic(mic_mono_48k);
        }
    }

    fn reset(&mut self) {
        self.pbfdaf.reset();
        self.legacy.reset();
    }
}

// ============================================================================
// Wait-Free SPSC 环形缓冲 + Dekker `SeqCst` 无丢失唤醒协议
// ============================================================================

/// 定长 10ms 单声道音频帧（内联栈分配，热路径 0 堆内存分配）。
#[derive(Clone, Copy)]
#[repr(C)]
pub struct DspAudioFrame {
    pub len: u16,
    pub samples: [i16; DSP_FRAME_SAMPLES_48K],
}

impl Default for DspAudioFrame {
    fn default() -> Self {
        Self::new()
    }
}

impl DspAudioFrame {
    pub const fn new() -> Self {
        Self {
            len: 0,
            samples: [0; DSP_FRAME_SAMPLES_48K],
        }
    }

    pub fn from_slice(src: &[i16]) -> Self {
        let mut frame = Self::new();
        let copy_len = src.len().min(DSP_FRAME_SAMPLES_48K);
        frame.len = copy_len as u16;
        frame.samples[..copy_len].copy_from_slice(&src[..copy_len]);
        frame
    }

    #[inline]
    pub fn as_slice(&self) -> &[i16] {
        let n = (self.len as usize).min(DSP_FRAME_SAMPLES_48K);
        &self.samples[..n]
    }

    #[inline]
    pub fn as_mut_slice(&mut self) -> &mut [i16] {
        let n = (self.len as usize).min(DSP_FRAME_SAMPLES_48K);
        &mut self.samples[..n]
    }

    #[inline]
    pub fn to_vec(&self) -> Vec<i16> {
        self.as_slice().to_vec()
    }
}

const SPSC_CAP: usize = 32; // 可用 31 帧（310 ms），2 的幂
const SPSC_MASK: usize = SPSC_CAP - 1;

#[repr(align(64))]
struct CachePaddedAtomic(AtomicUsize);

struct SpscRing<T> {
    head: CachePaddedAtomic,
    tail: CachePaddedAtomic,
    slots: [UnsafeCell<MaybeUninit<T>>; SPSC_CAP],
}

unsafe impl<T: Send> Send for SpscRing<T> {}
unsafe impl<T: Send> Sync for SpscRing<T> {}

impl<T> SpscRing<T> {
    fn new_pair() -> (SpscProducer<T>, SpscConsumer<T>) {
        let slots: [UnsafeCell<MaybeUninit<T>>; SPSC_CAP] =
            std::array::from_fn(|_| UnsafeCell::new(MaybeUninit::uninit()));
        let ring = Arc::new(Self {
            head: CachePaddedAtomic(AtomicUsize::new(0)),
            tail: CachePaddedAtomic(AtomicUsize::new(0)),
            slots,
        });
        (
            SpscProducer {
                ring: ring.clone(),
                _not_sync: std::marker::PhantomData,
            },
            SpscConsumer {
                ring,
                _not_sync: std::marker::PhantomData,
            },
        )
    }

    #[inline]
    fn is_empty(&self) -> bool {
        self.head.0.load(Ordering::Acquire) == self.tail.0.load(Ordering::Acquire)
    }
}

impl<T> Drop for SpscRing<T> {
    fn drop(&mut self) {
        let mut t = *self.tail.0.get_mut();
        let h = *self.head.0.get_mut();
        while t != h {
            unsafe {
                (*self.slots[t].get()).assume_init_drop();
            }
            t = (t + 1) & SPSC_MASK;
        }
    }
}

struct SpscProducer<T> {
    ring: Arc<SpscRing<T>>,
    _not_sync: std::marker::PhantomData<*const ()>,
}

// SpscProducer 只能被单一线程拥有与推送（Send, !Sync）
unsafe impl<T: Send> Send for SpscProducer<T> {}

impl<T> SpscProducer<T> {
    #[inline]
    fn try_push(&mut self, val: T) -> Result<(), T> {
        let h = self.ring.head.0.load(Ordering::Relaxed);
        let next = (h + 1) & SPSC_MASK;
        let t = self.ring.tail.0.load(Ordering::Acquire);
        if next == t {
            return Err(val);
        }
        unsafe {
            (*self.ring.slots[h].get()).write(val);
        }
        self.ring.head.0.store(next, Ordering::Release);
        Ok(())
    }
}

struct SpscConsumer<T> {
    ring: Arc<SpscRing<T>>,
    _not_sync: std::marker::PhantomData<*const ()>,
}

unsafe impl<T: Send> Send for SpscConsumer<T> {}

impl<T> SpscConsumer<T> {
    #[inline]
    fn try_pop(&mut self) -> Option<T> {
        let t = self.ring.tail.0.load(Ordering::Relaxed);
        let h = self.ring.head.0.load(Ordering::Acquire);
        if t == h {
            return None;
        }
        let val = unsafe { (*self.ring.slots[t].get()).assume_init_read() };
        self.ring
            .tail
            .0
            .store((t + 1) & SPSC_MASK, Ordering::Release);
        Some(val)
    }

    #[inline]
    fn is_empty(&self) -> bool {
        self.ring.is_empty()
    }
}

struct WorkerWakeSignal {
    worker_thread: Mutex<Option<Thread>>,
    worker_parked: AtomicBool,
    reset_requested: AtomicBool,
    shutdown: AtomicBool,
    out_parked: AtomicBool,
    out_waiter: Mutex<Option<Thread>>,
}

impl WorkerWakeSignal {
    fn new() -> Self {
        Self {
            worker_thread: Mutex::new(None),
            worker_parked: AtomicBool::new(false),
            reset_requested: AtomicBool::new(false),
            shutdown: AtomicBool::new(false),
            out_parked: AtomicBool::new(false),
            out_waiter: Mutex::new(None),
        }
    }

    #[inline]
    fn wake_worker(&self) {
        // 跨平台弱内存序（ARM64）Dekker 全屏障：将 SPSC 写端 `Release` 更新与 `parked` 标志严格纳入 SeqCst 全序
        fence(Ordering::SeqCst);
        if self.worker_parked.swap(false, Ordering::SeqCst) {
            if let Some(ref t) = *self.worker_thread.lock().unwrap_or_else(|e| e.into_inner()) {
                t.unpark();
            }
        }
    }

    #[inline]
    fn wake_out_waiter(&self) {
        fence(Ordering::SeqCst);
        if self.out_parked.swap(false, Ordering::SeqCst) {
            if let Some(ref t) = *self.out_waiter.lock().unwrap_or_else(|e| e.into_inner()) {
                t.unpark();
            }
        }
    }
}

/// 排他单写者远端参考 SPSC 句柄（`Send`, `!Sync`，热路径完全无锁无堆分配）。
pub struct SpscRenderRefProducer {
    tx: SpscProducer<DspAudioFrame>,
    wake: Arc<WorkerWakeSignal>,
}

impl SpscRenderRefProducer {
    #[inline]
    pub fn try_feed_render_ref_frame(&mut self, frame: DspAudioFrame) -> bool {
        let ok = self.tx.try_push(frame).is_ok();
        if ok {
            self.wake.wake_worker();
        }
        ok
    }

    #[inline]
    pub fn try_feed_render_ref_slice(&mut self, render_mono_48k: &[i16]) -> bool {
        if render_mono_48k.is_empty() {
            return true;
        }
        let mut all_ok = true;
        for chunk in render_mono_48k.chunks(DSP_FRAME_SAMPLES_48K) {
            if !self.try_feed_render_ref_frame(DspAudioFrame::from_slice(chunk)) {
                all_ok = false;
            }
        }
        all_ok
    }

    pub fn try_feed_render_ref(&mut self, render_mono_48k: Vec<i16>) -> bool {
        self.try_feed_render_ref_slice(&render_mono_48k)
    }

    pub fn reset(&self) {
        self.wake.reset_requested.store(true, Ordering::Release);
        self.wake.wake_worker();
    }
}

/// 兼容旧签名的远端参考句柄；若已通过 `take_render_ref_producer()` 移交排他写者所有权，
/// 则按单写者契约安全拒绝并行写，防止多端踩踏 SPSC。
#[derive(Clone)]
pub struct DspRenderRefHandle {
    ref_tx: Arc<Mutex<Option<SpscProducer<DspAudioFrame>>>>,
    wake: Arc<WorkerWakeSignal>,
}

impl DspRenderRefHandle {
    pub fn try_feed_render_ref(&self, render_mono_48k: Vec<i16>) -> bool {
        self.try_feed_render_ref_slice(&render_mono_48k)
    }

    pub fn try_feed_render_ref_slice(&self, render_mono_48k: &[i16]) -> bool {
        if render_mono_48k.is_empty() {
            return true;
        }
        let mut g = self.ref_tx.lock().unwrap_or_else(|e| e.into_inner());
        let Some(ref mut prod) = *g else {
            return false;
        };
        let mut all_ok = true;
        for chunk in render_mono_48k.chunks(DSP_FRAME_SAMPLES_48K) {
            if prod.try_push(DspAudioFrame::from_slice(chunk)).is_ok() {
                self.wake.wake_worker();
            } else {
                all_ok = false;
            }
        }
        all_ok
    }

    pub fn reset(&self) {
        self.wake.reset_requested.store(true, Ordering::Release);
        self.wake.wake_worker();
    }
}

/// 独立 OS 线程 Audio DSP Worker：基于 Wait-Free SPSC 定长帧环形缓冲 + Dekker `SeqCst` 唤醒，
/// 并保持 Phase A1 `MmcssGuard::enter("Pro Audio")` 实时调度。
pub struct IsolatedAudioDspWorker {
    ref_tx: Arc<Mutex<Option<SpscProducer<DspAudioFrame>>>>,
    mic_in_tx: Mutex<SpscProducer<DspAudioFrame>>,
    mic_out_rx: Mutex<SpscConsumer<DspAudioFrame>>,
    mic_out_ring: Arc<SpscRing<DspAudioFrame>>,
    wake: Arc<WorkerWakeSignal>,
    handle: Option<JoinHandle<()>>,
}

impl IsolatedAudioDspWorker {
    /// 排他提取唯一 SPSC 远端参考写者；提取后旧 `render_ref_handle()` 不再写入以保证单写者安全。
    pub fn take_render_ref_producer(&mut self) -> Option<SpscRenderRefProducer> {
        let mut g = self.ref_tx.lock().unwrap_or_else(|e| e.into_inner());
        g.take().map(|tx| SpscRenderRefProducer {
            tx,
            wake: self.wake.clone(),
        })
    }

    pub fn render_ref_handle(&self) -> DspRenderRefHandle {
        DspRenderRefHandle {
            ref_tx: self.ref_tx.clone(),
            wake: self.wake.clone(),
        }
    }

    pub fn spawn(mut backend: Box<dyn AudioDspBackend>) -> Self {
        let (ref_tx, mut ref_rx) = SpscRing::<DspAudioFrame>::new_pair();
        let (mic_in_tx, mut mic_in_rx) = SpscRing::<DspAudioFrame>::new_pair();
        let (mut mic_out_tx, mic_out_rx) = SpscRing::<DspAudioFrame>::new_pair();
        let mic_out_ring = mic_out_rx.ring.clone();
        let wake = Arc::new(WorkerWakeSignal::new());
        let wake_worker = wake.clone();

        let handle = thread::Builder::new()
            .name("qlink-audio-dsp".into())
            .spawn(move || {
                let _mmcss_guard = crate::mmcss::MmcssGuard::enter("Pro Audio");
                {
                    let mut wt = wake_worker
                        .worker_thread
                        .lock()
                        .unwrap_or_else(|e| e.into_inner());
                    *wt = Some(thread::current());
                }
                loop {
                    let mut did_work = false;
                    if wake_worker.reset_requested.swap(false, Ordering::AcqRel) {
                        backend.reset();
                        did_work = true;
                    }
                    // 优先排空远端参考队列，确保近端麦克风消回声使用最新远端样本
                    while let Some(frame) = ref_rx.try_pop() {
                        backend.feed_render_ref(frame.as_slice());
                        did_work = true;
                    }
                    while let Some(mut frame) = mic_in_rx.try_pop() {
                        backend.process_capture_mic(frame.as_mut_slice());
                        let _ = mic_out_tx.try_push(frame);
                        wake_worker.wake_out_waiter();
                        did_work = true;
                    }
                    if wake_worker.shutdown.load(Ordering::Acquire) {
                        break;
                    }
                    if did_work {
                        continue;
                    }

                    // Dekker SeqCst 无丢失唤醒：先标记 parked + 全屏障，再复检双队列与控制标志
                    wake_worker.worker_parked.store(true, Ordering::SeqCst);
                    fence(Ordering::SeqCst);
                    if !ref_rx.is_empty()
                        || !mic_in_rx.is_empty()
                        || wake_worker.shutdown.load(Ordering::Acquire)
                        || wake_worker.reset_requested.load(Ordering::Acquire)
                    {
                        wake_worker.worker_parked.store(false, Ordering::Relaxed);
                        continue;
                    }
                    thread::park_timeout(Duration::from_millis(50));
                    wake_worker.worker_parked.store(false, Ordering::Relaxed);
                }
            })
            .expect("spawn qlink-audio-dsp thread");

        {
            let mut wt = wake.worker_thread.lock().unwrap_or_else(|e| e.into_inner());
            if wt.is_none() {
                *wt = Some(handle.thread().clone());
            }
        }

        Self {
            ref_tx: Arc::new(Mutex::new(Some(ref_tx))),
            mic_in_tx: Mutex::new(mic_in_tx),
            mic_out_rx: Mutex::new(mic_out_rx),
            mic_out_ring,
            wake,
            handle: Some(handle),
        }
    }

    /// 非阻塞远端参考喂入（兼容既有 Vec 接口；若已被 `take_render_ref_producer` 接管则返回 false）。
    pub fn try_feed_render_ref(&self, render_mono_48k: Vec<i16>) -> bool {
        self.try_feed_render_ref_slice(&render_mono_48k)
    }

    pub fn try_feed_render_ref_slice(&self, render_mono_48k: &[i16]) -> bool {
        if render_mono_48k.is_empty() {
            return true;
        }
        let mut g = self.ref_tx.lock().unwrap_or_else(|e| e.into_inner());
        let Some(ref mut prod) = *g else {
            return false;
        };
        let mut all_ok = true;
        for chunk in render_mono_48k.chunks(DSP_FRAME_SAMPLES_48K) {
            if prod.try_push(DspAudioFrame::from_slice(chunk)).is_ok() {
                self.wake.wake_worker();
            } else {
                all_ok = false;
            }
        }
        all_ok
    }

    /// 零堆分配提交定长 10ms 近端帧。
    #[inline]
    pub fn try_submit_mic_frame(&self, frame: DspAudioFrame) -> bool {
        let ok = {
            let mut g = self.mic_in_tx.lock().unwrap_or_else(|e| e.into_inner());
            g.try_push(frame).is_ok()
        };
        if ok {
            self.wake.wake_worker();
        }
        ok
    }

    /// Non-blocking near-end mic frame submission (兼容既有 Vec 接口).
    pub fn try_submit_mic(&self, mic_mono_48k: Vec<i16>) -> bool {
        self.try_submit_mic_frame(DspAudioFrame::from_slice(&mic_mono_48k))
    }

    /// 零堆分配非阻塞读取处理后近端帧。
    #[inline]
    pub fn try_recv_clean_frame(&self) -> Option<DspAudioFrame> {
        let mut g = self.mic_out_rx.lock().unwrap_or_else(|e| e.into_inner());
        g.try_pop()
    }

    pub fn try_recv_clean_mic(&self) -> Option<Vec<i16>> {
        self.try_recv_clean_frame().map(|f| f.to_vec())
    }

    /// 零堆分配 Dekker `SeqCst` 等待读取处理后近端帧（彻底消除 Lost-Wakeup 与 15.6ms sleep 超时）。
    pub fn recv_clean_frame_timeout(&self, timeout: Duration) -> Option<DspAudioFrame> {
        if let Some(f) = self.try_recv_clean_frame() {
            return Some(f);
        }
        if timeout.is_zero() {
            return None;
        }
        {
            let mut waiter = self.wake.out_waiter.lock().unwrap_or_else(|e| e.into_inner());
            *waiter = Some(thread::current());
        }
        let deadline = Instant::now() + timeout;
        loop {
            if let Some(f) = self.try_recv_clean_frame() {
                self.wake.out_parked.store(false, Ordering::Relaxed);
                return Some(f);
            }
            let now = Instant::now();
            if now >= deadline {
                self.wake.out_parked.store(false, Ordering::Relaxed);
                return None;
            }
            self.wake.out_parked.store(true, Ordering::SeqCst);
            fence(Ordering::SeqCst);
            if !self.mic_out_ring.is_empty() {
                self.wake.out_parked.store(false, Ordering::Relaxed);
                if let Some(f) = self.try_recv_clean_frame() {
                    return Some(f);
                }
                continue;
            }
            thread::park_timeout(deadline - now);
            self.wake.out_parked.store(false, Ordering::Relaxed);
        }
    }

    pub fn recv_clean_mic_timeout(&self, timeout: Duration) -> Option<Vec<i16>> {
        self.recv_clean_frame_timeout(timeout).map(|f| f.to_vec())
    }

    pub fn reset(&self) {
        self.wake.reset_requested.store(true, Ordering::Release);
        self.wake.wake_worker();
    }
}

impl Drop for IsolatedAudioDspWorker {
    fn drop(&mut self) {
        self.wake.shutdown.store(true, Ordering::SeqCst);
        self.wake.wake_worker();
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

    #[test]
    fn real_fft_512_and_1024_roundtrip_and_linear_xcorr_exact() {
        for n in [512usize, 1024usize] {
            let fft = RealFft::new(n);
            let bins = n / 2 + 1;
            let mut x = vec![0.0f32; n];
            for (i, s) in x.iter_mut().enumerate() {
                let t = i as f32;
                *s = 0.6 * (t * 0.13).sin() + 0.3 * (t * 0.41).cos() - 0.15 * ((i % 17) as f32 / 17.0);
            }
            let mut freq = vec![Cpx::default(); bins];
            let mut scratch = vec![Cpx::default(); n / 2];
            let mut recon = vec![0.0f32; n];
            fft.forward(&x, &mut freq, &mut scratch);
            fft.inverse(&freq, &mut recon, &mut scratch);
            let max_err = x
                .iter()
                .zip(recon.iter())
                .map(|(a, b)| (a - b).abs())
                .fold(0.0f32, f32::max);
            assert!(max_err < 1e-4, "RealFft({n}) roundtrip max_err={max_err}");
        }
    }

    #[test]
    fn pbfdaf_aec3_128ms_rir_delays_path_change_double_talk_and_cpu_budget() {
        // 构造 48 kHz 下 128ms (6144 样本) 指数衰减稀疏声学房间脉冲响应 (RIR)
        const RIR_LEN: usize = 6144; // 128 ms @ 48 kHz
        let build_rir = |seed: u32, scale: f32| -> Vec<f32> {
            let mut rir = vec![0.0f32; RIR_LEN];
            let mut rng = seed;
            // 直达声 + 密集早期反射 + 128ms 指数衰减混响尾
            rir[0] = 0.55 * scale;
            rir[48] = 0.28 * scale;
            rir[192] = -0.22 * scale;
            for (k, slot) in rir.iter_mut().enumerate().skip(1) {
                if k == 48 || k == 192 {
                    continue;
                }
                rng = rng.wrapping_mul(1664525).wrapping_add(1013904223);
                let u = ((rng >> 16) as f32 / 32768.0) - 1.0;
                let decay = (-(k as f32) / 1400.0).exp();
                *slot = u * 0.14 * decay * scale;
            }
            rir
        };

        let rir_a = build_rir(0x1357_2468, 1.0);
        let rir_b = build_rir(0xCAFE_BEEF, -0.9); // 路径突变（反相 + 新反射）

        // 验证 0ms、95ms、185ms 三种典型系统/声学延迟偏移均达成稳态 ERLE >= 25.0 dB
        for delay_ms in [0usize, 95usize, 185usize] {
            let delay_samples = delay_ms * 48;
            let mut aec = PbfdafAec3Backend::new(true, false);
            let total_frames = 220usize; // 2.2s（1.2s 前路径 A，之后路径突变至 B，末段测双讲）
            let hist_pad = delay_samples + RIR_LEN + DSP_FRAME_SAMPLES_48K;
            let mut far_hist = vec![0.0f32; hist_pad + total_frames * DSP_FRAME_SAMPLES_48K];

            // 合成类语音多共振峰调制远端激励
            let mut lfsr = 0xACE1_9911_u32;
            let mut lp1 = 0.0f32;
            let mut lp2 = 0.0f32;
            for i in hist_pad..far_hist.len() {
                let bit = ((lfsr >> 0) ^ (lfsr >> 2) ^ (lfsr >> 3) ^ (lfsr >> 5)) & 1;
                lfsr = (lfsr >> 1) | (bit << 15);
                let white = if (lfsr & 1) == 0 { 1.0f32 } else { -1.0f32 };
                lp1 = lp1 * 0.78 + white * 0.22;
                lp2 = lp2 * 0.55 + lp1 * 0.45;
                let t = (i - hist_pad) as f32 / 48000.0;
                let env = 0.55 + 0.45 * (2.0 * PI * 3.2 * t).sin().abs();
                far_hist[i] = (lp2 * 0.75 * env).clamp(-0.9, 0.9);
            }

            let mut erle_a_mic_pwr = 0.0f64;
            let mut erle_a_err_pwr = 0.0f64;
            let mut erle_b_mic_pwr = 0.0f64;
            let mut erle_b_err_pwr = 0.0f64;
            let mut dt_clean_corr_num = 0.0f64;
            let mut dt_near_pwr = 0.0f64;
            let mut dt_clean_pwr = 0.0f64;

            let t0 = Instant::now();
            for f in 0..total_frames {
                let base = hist_pad + f * DSP_FRAME_SAMPLES_48K;
                let mut far_i16 = [0i16; DSP_FRAME_SAMPLES_48K];
                for i in 0..DSP_FRAME_SAMPLES_48K {
                    far_i16[i] = (far_hist[base + i] * 32767.0) as i16;
                }

                let rir = if f < 110 { &rir_a } else { &rir_b };
                let mut mic_i16 = [0i16; DSP_FRAME_SAMPLES_48K];
                let mut echo_only_pwr = 0.0f64;
                let mut near_frame = [0.0f32; DSP_FRAME_SAMPLES_48K];

                // 帧 185..220 注入近端双讲语音（340Hz + 710Hz 谐波）
                let is_double_talk = f >= 185;
                for i in 0..DSP_FRAME_SAMPLES_48K {
                    let g_idx = base + i - delay_samples;
                    // 稀疏采样卷积加速测试生成（每 8 抽头代表多径簇，覆盖完整 128ms 尾长）
                    let mut echo = 0.0f32;
                    let mut k = 0usize;
                    while k < RIR_LEN {
                        echo += rir[k] * far_hist[g_idx - k];
                        k += 8;
                    }
                    // 放大保证足够测试信噪比
                    echo *= 1.4;
                    echo_only_pwr += f64::from(echo * echo);

                    let near = if is_double_talk {
                        let t = ((f * DSP_FRAME_SAMPLES_48K + i) as f32) / 48000.0;
                        0.28 * (2.0 * PI * 340.0 * t).sin() + 0.18 * (2.0 * PI * 710.0 * t).sin()
                    } else {
                        0.0
                    };
                    near_frame[i] = near;
                    let total = (echo + near).clamp(-0.98, 0.98);
                    mic_i16[i] = (total * 32767.0) as i16;
                }

                aec.feed_render_ref(&far_i16);
                aec.process_capture_mic(&mut mic_i16);

                let out_pwr: f64 = mic_i16
                    .iter()
                    .map(|&s| {
                        let v = f64::from(s) / 32768.0;
                        v * v
                    })
                    .sum();

                if (80..110).contains(&f) {
                    erle_a_mic_pwr += echo_only_pwr;
                    erle_a_err_pwr += out_pwr;
                }
                if (155..185).contains(&f) {
                    erle_b_mic_pwr += echo_only_pwr;
                    erle_b_err_pwr += out_pwr;
                }
                if f >= 195 {
                    for i in 0..DSP_FRAME_SAMPLES_48K {
                        let n = f64::from(near_frame[i]);
                        let c = f64::from(mic_i16[i]) / 32768.0;
                        dt_clean_corr_num += n * c;
                        dt_near_pwr += n * n;
                        dt_clean_pwr += c * c;
                    }
                }
            }
            let per_frame = t0.elapsed() / (total_frames as u32);
            let erle_a_db = 10.0 * (erle_a_mic_pwr / erle_a_err_pwr.max(1e-12)).log10();
            let erle_b_db = 10.0 * (erle_b_mic_pwr / erle_b_err_pwr.max(1e-12)).log10();
            let dt_corr = dt_clean_corr_num / (dt_near_pwr * dt_clean_pwr).sqrt().max(1e-12);
            let dt_energy_ratio = dt_clean_pwr / dt_near_pwr.max(1e-12);

            eprintln!(
                "[B4-PBFDAF] delay={delay_ms}ms aligned_samples={} erle_A={erle_a_db:.2}dB erle_B={erle_b_db:.2}dB dt_corr={dt_corr:.3} dt_ratio={dt_energy_ratio:.3} avg_frame={per_frame:?}",
                aec.aligned_delay_samples()
            );

            assert!(
                erle_a_db >= 25.0,
                "delay={delay_ms}ms steady-state ERLE_A must be >= 25.0 dB, got {erle_a_db:.2} dB"
            );
            assert!(
                erle_b_db >= 25.0,
                "delay={delay_ms}ms post-change ERLE_B must be >= 25.0 dB, got {erle_b_db:.2} dB"
            );
            assert!(
                dt_corr >= 0.72 && dt_energy_ratio >= 0.45,
                "delay={delay_ms}ms double-talk near-end preservation failed: corr={dt_corr:.3} ratio={dt_energy_ratio:.3}"
            );
            let budget = if cfg!(debug_assertions) {
                Duration::from_millis(12)
            } else {
                Duration::from_millis(2)
            };
            assert!(
                per_frame < budget,
                "delay={delay_ms}ms 10ms frame CPU budget exceeded: {per_frame:?} >= {budget:?}"
            );
        }
    }

    #[test]
    fn pbfdaf_preserves_host_silence_gate_under_4_after_far_end_stops() {
        let mut aec = PbfdafAec3Backend::new(true, true);
        let far_loud = [12_000i16; DSP_FRAME_SAMPLES_48K];
        let mut mic_echo = [6_000i16; DSP_FRAME_SAMPLES_48K];
        for _ in 0..20 {
            aec.feed_render_ref(&far_loud);
            aec.process_capture_mic(&mut mic_echo);
        }
        // 远端和近端回归静默后，CNG 必须衰减归零，绝不破坏 host-win `unsigned_abs() < 4` 静音省流门限
        let far_silent = [0i16; DSP_FRAME_SAMPLES_48K];
        for _ in 0..10 {
            let mut mic_silent = [0i16; DSP_FRAME_SAMPLES_48K];
            aec.feed_render_ref(&far_silent);
            aec.process_capture_mic(&mut mic_silent);
            assert!(
                mic_silent.iter().all(|&s| s.unsigned_abs() < 4),
                "silence frame must preserve host silence gate (< 4), max={}",
                mic_silent.iter().map(|s| s.unsigned_abs()).max().unwrap_or(0)
            );
        }
    }

    #[test]
    fn adaptive_aec3_kill_switch_switches_live_without_restart() {
        static ENV_LOCK: Mutex<()> = Mutex::new(());
        let _lock = ENV_LOCK.lock().unwrap();
        let prev = std::env::var("QLINK_AUDIO_AEC").ok();
        struct Reset(Option<String>);
        impl Drop for Reset {
            fn drop(&mut self) {
                match &self.0 {
                    Some(v) => std::env::set_var("QLINK_AUDIO_AEC", v),
                    None => std::env::remove_var("QLINK_AUDIO_AEC"),
                }
            }
        }
        let _reset = Reset(prev);

        std::env::remove_var("QLINK_AUDIO_AEC");
        assert!(!is_legacy_aec_enabled());
        let mut backend = AdaptiveAec3Backend::new(true, true);
        assert_eq!(backend.name(), "PBFDAF-AEC3-48k");

        let far = [2000i16; DSP_FRAME_SAMPLES_48K];
        let mut mic = [1000i16; DSP_FRAME_SAMPLES_48K];
        backend.feed_render_ref(&far);
        backend.process_capture_mic(&mut mic);

        // 实时切换至 legacy_nlms
        std::env::set_var("QLINK_AUDIO_AEC", "LEGACY_NLMS");
        assert!(is_legacy_aec_enabled());
        assert_eq!(backend.name(), "Subband-AEC3-48k");
        backend.feed_render_ref(&far);
        backend.process_capture_mic(&mut mic);

        // 实时恢复 PBFDAF
        std::env::set_var("QLINK_AUDIO_AEC", "pbfdaf");
        assert!(!is_legacy_aec_enabled());
        assert_eq!(backend.name(), "PBFDAF-AEC3-48k");
        backend.feed_render_ref(&far);
        backend.process_capture_mic(&mut mic);
    }

    #[test]
    fn wait_free_spsc_and_dekker_wakeup_zero_lost_wakeup_stress() {
        let mut worker = IsolatedAudioDspWorker::spawn(Box::new(AdaptiveAec3Backend::new(true, true)));
        let mut render_prod = worker
            .take_render_ref_producer()
            .expect("exclusive SPSC render_ref producer must be available once");
        assert!(
            worker.take_render_ref_producer().is_none(),
            "second take_render_ref_producer must return None"
        );
        // 已被接管后，旧兼容句柄必须安全拒绝写入，防止多写者踩踏 SPSC
        let legacy_handle = worker.render_ref_handle();
        assert!(!legacy_handle.try_feed_render_ref(vec![1i16; DSP_FRAME_SAMPLES_48K]));

        // 启动独立远端播放线程推送参考帧
        const FRAMES: usize = 600;
        let t_ref = thread::spawn(move || {
            let mut f = DspAudioFrame::from_slice(&[1200i16; DSP_FRAME_SAMPLES_48K]);
            for i in 0..FRAMES {
                f.samples[0] = (i % 1000) as i16;
                while !render_prod.try_feed_render_ref_frame(f) {
                    thread::yield_now();
                }
            }
        });

        let t0 = Instant::now();
        let mut received = 0usize;
        for i in 0..FRAMES {
            let mut mic = DspAudioFrame::from_slice(&[600i16; DSP_FRAME_SAMPLES_48K]);
            mic.samples[1] = (i % 1000) as i16;
            while !worker.try_submit_mic_frame(mic) {
                thread::yield_now();
            }
            let clean = worker
                .recv_clean_frame_timeout(Duration::from_millis(250))
                .expect("Dekker SeqCst wakeup must never lose a clean frame");
            assert_eq!(clean.as_slice().len(), DSP_FRAME_SAMPLES_48K);
            received += 1;
        }
        t_ref.join().unwrap();
        let elapsed = t0.elapsed();
        eprintln!(
            "[B4-SPSC] frames={received} total_elapsed={elapsed:?} throughput={:.1} fps",
            (received as f64) / elapsed.as_secs_f64().max(1e-6)
        );
        assert_eq!(received, FRAMES);
    }
}
