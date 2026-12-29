//! v2.2 10us-resolution segmented pipeline latency tracking & clock-skew-safe transit estimator.
//!
//! Avoids subtracting raw cross-machine wall clocks (R5): network queuing delay is derived from
//! QUIC RTT/2 plus a rolling-minimum NTP-style monotonic offset filter over `send_ts_ms_low`,
//! merged with exact FEC reassembly span (`completed_at - first_shard_at`).

use std::collections::VecDeque;
use std::time::{Duration, Instant};

const RING_CAP: usize = 128;
const SAMPLE_TTL: Duration = Duration::from_secs(2);
const OFFSET_WINDOW: usize = 120;

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct LatencySnapshot {
    pub cap_p50_ms: f32,
    pub cap_p99_ms: f32,
    pub enc_p50_ms: f32,
    pub enc_p99_ms: f32,
    pub net_fec_p50_ms: f32,
    pub net_fec_p99_ms: f32,
    pub dec_p50_ms: f32,
    pub dec_p99_ms: f32,
    pub present_p50_ms: f32,
    pub present_p99_ms: f32,
    pub present_jitter_p99_ms: f32,
    pub total_p50_ms: f32,
    pub total_p99_ms: f32,
}

#[derive(Clone, Debug)]
struct SampleRing {
    buf: VecDeque<(Instant, f32)>,
}

impl Default for SampleRing {
    fn default() -> Self {
        Self {
            buf: VecDeque::with_capacity(RING_CAP),
        }
    }
}

impl SampleRing {
    fn push(&mut self, val: f32) {
        self.push_at(Instant::now(), val);
    }

    fn push_at(&mut self, now: Instant, val: f32) {
        if !val.is_finite() || val < 0.0 {
            return;
        }
        while self
            .buf
            .front()
            .is_some_and(|(ts, _)| now.saturating_duration_since(*ts) > SAMPLE_TTL)
        {
            self.buf.pop_front();
        }
        if self.buf.len() >= RING_CAP {
            self.buf.pop_front();
        }
        self.buf.push_back((now, val));
    }

    fn p50_p99(&self) -> (f32, f32) {
        self.p50_p99_at(Instant::now())
    }

    fn p50_p99_at(&self, now: Instant) -> (f32, f32) {
        if self.buf.is_empty() {
            return (0.0, 0.0);
        }
        let mut sorted: Vec<f32> = self
            .buf
            .iter()
            .filter(|(ts, _)| now.saturating_duration_since(*ts) <= SAMPLE_TTL)
            .map(|&(_, v)| v)
            .collect();
        if sorted.is_empty() {
            return (0.0, 0.0);
        }
        sorted.sort_by(|a, b| a.total_cmp(b));
        let n = sorted.len();
        let p50 = sorted[((n - 1) * 50) / 100];
        let p99 = sorted[((n - 1) * 99).div_ceil(100).min(n - 1)];
        (p50, p99)
    }
}

/// Clock-skew-safe one-way network + FEC transit estimator (R5).
///
/// Tracks `signed_diff(recv_mono_ms_low, send_ts_ms_low)` over a sliding window and subtracts
/// the rolling minimum baseline so arbitrary constant clock skew (seconds, hours, days) cancels
/// to zero while real queuing bursts & FEC reassembly delays are measured accurately.
#[derive(Clone, Debug, Default)]
pub struct SkewSafeTransitFilter {
    /// Unwrapped relative offsets (ms) around an arbitrary first-sample origin.
    samples: VecDeque<i32>,
    anchor_recv_low: Option<u16>,
    anchor_send_low: Option<u16>,
    min_rtt_ms: f32,
}

impl SkewSafeTransitFilter {
    /// Computes signed 16-bit modular difference `(a - b)` in `[-32768, 32767]`.
    #[inline]
    pub fn diff_u16(a: u16, b: u16) -> i32 {
        (a.wrapping_sub(b) as i16) as i32
    }

    /// Observes a completed frame and returns estimated `net_fec_ms` (`>= fec_span_ms`).
    pub fn observe(
        &mut self,
        protocol_v2: bool,
        send_ts_ms_low: u16,
        recv_mono_ms_low: u16,
        fec_span_ms: f32,
        rtt_ms: f32,
    ) -> f32 {
        let rtt_clean = if rtt_ms.is_finite() && rtt_ms >= 0.0 {
            rtt_ms
        } else {
            0.0
        };
        if rtt_clean > 0.0 {
            if self.min_rtt_ms <= 0.0 || rtt_clean < self.min_rtt_ms {
                self.min_rtt_ms = rtt_clean;
            } else {
                // Slow decay upward so route upgrades / downgrades adapt over ~100 frames
                self.min_rtt_ms = self.min_rtt_ms * 0.995 + rtt_clean * 0.005;
            }
        }
        let base_one_way = (if self.min_rtt_ms > 0.0 {
            self.min_rtt_ms
        } else {
            rtt_clean
        }) * 0.5;
        let fec_clean = fec_span_ms.clamp(0.0, 1000.0);

        if !protocol_v2 {
            return (base_one_way + fec_clean).max(fec_clean);
        }

        // Subtract initial anchor so raw clock offset never wraps or skews
        let (a_recv, a_send) = match (self.anchor_recv_low, self.anchor_send_low) {
            (Some(r), Some(s)) => (r, s),
            _ => {
                self.anchor_recv_low = Some(recv_mono_ms_low);
                self.anchor_send_low = Some(send_ts_ms_low);
                (recv_mono_ms_low, send_ts_ms_low)
            }
        };
        let d_recv = Self::diff_u16(recv_mono_ms_low, a_recv);
        let d_send = Self::diff_u16(send_ts_ms_low, a_send);
        let rel_offset = d_recv - d_send;

        // Re-anchor cleanly if >20s elapsed (avoid i16 wrap at 32.7s)
        if d_recv.abs() > 20_000 || d_send.abs() > 20_000 {
            self.anchor_recv_low = Some(recv_mono_ms_low);
            self.anchor_send_low = Some(send_ts_ms_low);
            self.samples.clear();
            self.samples.push_back(0);
            return (base_one_way + fec_clean).max(fec_clean);
        }

        if self.samples.len() >= OFFSET_WINDOW {
            self.samples.pop_front();
        }
        self.samples.push_back(rel_offset);
        let baseline = self.samples.iter().copied().min().unwrap_or(rel_offset);
        let queuing_jitter_ms = (rel_offset - baseline).clamp(0, 500) as f32;
        (base_one_way + queuing_jitter_ms.max(fec_clean)).max(fec_clean)
    }
}

/// Output of `DelayGradientEstimator` for 25–50ms single-loop GCC/SCReAM feedback.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct DelayGradientEstimate {
    pub gradient_ms_per_s: f32,
    pub filtered_queue_delay_ms: f32,
}

const BASE_DELAY_BUCKETS: usize = 10;

/// Packet-level one-way delay gradient & asymmetric trend filter (GCC/SCReAM style).
///
/// Cancels arbitrary cross-machine monotonic clock offsets via `u16` wrap-safe anchor differences,
/// tracks minimum base delay in a time-based 10-second bucketed window (SCReAM RFC 8298 / Copa)
/// so high packet rates never drift out standing bufferbloat queues, tracks queuing build-up
/// rapidly (`alpha_up = 0.35`) while decaying gently (`alpha_down = 0.12`) to resist wireless
/// micro-jitter, and supports explicit `reset()` on path transitions.
#[derive(Clone, Debug, Default)]
pub struct DelayGradientEstimator {
    anchor_recv_low: Option<u16>,
    anchor_send_low: Option<u16>,
    base_rel_offset_ms: f64,
    has_base: bool,
    bucket_mins: [f64; BASE_DELAY_BUCKETS],
    bucket_valid: [bool; BASE_DELAY_BUCKETS],
    bucket_idx: usize,
    bucket_start: Option<std::time::Instant>,
    filtered_queue_delay_ms: f64,
    gradient_ms_per_s: f64,
    last_group_at: Option<std::time::Instant>,
    last_group_filtered_ms: f64,
}

impl DelayGradientEstimator {
    /// Clears path baseline & trend state on `Relay <-> Direct` path migration.
    pub fn reset(&mut self) {
        self.anchor_recv_low = None;
        self.anchor_send_low = None;
        self.base_rel_offset_ms = 0.0;
        self.has_base = false;
        self.bucket_mins = [0.0; BASE_DELAY_BUCKETS];
        self.bucket_valid = [false; BASE_DELAY_BUCKETS];
        self.bucket_idx = 0;
        self.bucket_start = None;
        self.filtered_queue_delay_ms = 0.0;
        self.gradient_ms_per_s = 0.0;
        self.last_group_at = None;
        self.last_group_filtered_ms = 0.0;
    }

    fn advance_buckets(&mut self, now: std::time::Instant) {
        let Some(start) = self.bucket_start else {
            self.bucket_start = Some(now);
            self.bucket_idx = 0;
            self.bucket_valid = [false; BASE_DELAY_BUCKETS];
            return;
        };
        let elapsed_secs = now.saturating_duration_since(start).as_secs();
        if elapsed_secs == 0 {
            return;
        }
        if elapsed_secs >= BASE_DELAY_BUCKETS as u64 {
            self.bucket_valid = [false; BASE_DELAY_BUCKETS];
            self.bucket_idx = 0;
            self.bucket_start = Some(now);
        } else {
            for _ in 0..elapsed_secs {
                self.bucket_idx = (self.bucket_idx + 1) % BASE_DELAY_BUCKETS;
                self.bucket_valid[self.bucket_idx] = false;
            }
            self.bucket_start = Some(start + std::time::Duration::from_secs(elapsed_secs));
        }
    }

    fn record_bucket_offset(&mut self, rel_offset: f64) {
        let idx = self.bucket_idx;
        if !self.bucket_valid[idx] || rel_offset < self.bucket_mins[idx] {
            self.bucket_mins[idx] = rel_offset;
            self.bucket_valid[idx] = true;
        }
        let mut min_val = f64::INFINITY;
        for i in 0..BASE_DELAY_BUCKETS {
            if self.bucket_valid[i] && self.bucket_mins[i] < min_val {
                min_val = self.bucket_mins[i];
            }
        }
        if min_val.is_finite() {
            self.base_rel_offset_ms = min_val;
            self.has_base = true;
        }
    }

    /// Observes an incoming media packet `(send_ts_ms_low, recv_mono_ms_low)` and updates the
    /// filtered one-way queue delay & delay gradient slope (`ms/s`).
    pub fn observe_packet(
        &mut self,
        send_ts_ms_low: u16,
        recv_mono_ms_low: u16,
        now: std::time::Instant,
    ) -> DelayGradientEstimate {
        let (a_recv, a_send) = match (self.anchor_recv_low, self.anchor_send_low) {
            (Some(r), Some(s)) => (r, s),
            _ => {
                self.anchor_recv_low = Some(recv_mono_ms_low);
                self.anchor_send_low = Some(send_ts_ms_low);
                self.bucket_mins = [0.0; BASE_DELAY_BUCKETS];
                self.bucket_valid = [false; BASE_DELAY_BUCKETS];
                self.bucket_idx = 0;
                self.bucket_start = Some(now);
                self.bucket_valid[0] = true;
                self.base_rel_offset_ms = 0.0;
                self.has_base = true;
                self.last_group_at = Some(now);
                self.last_group_filtered_ms = 0.0;
                return DelayGradientEstimate::default();
            }
        };

        let d_recv = SkewSafeTransitFilter::diff_u16(recv_mono_ms_low, a_recv);
        let d_send = SkewSafeTransitFilter::diff_u16(send_ts_ms_low, a_send);
        self.advance_buckets(now);

        // Re-anchor cleanly before i16 wrap (> 20s) while shifting historical bucket mins so
        // standing queue visibility and historical min-delay spread remain continuous across wrap.
        if d_recv.abs() > 20_000 || d_send.abs() > 20_000 {
            let cur_q = self.filtered_queue_delay_ms;
            let rel_offset_shift = f64::from(d_recv - d_send);
            let mut any_valid = false;
            for i in 0..BASE_DELAY_BUCKETS {
                if self.bucket_valid[i] {
                    self.bucket_mins[i] -= rel_offset_shift;
                    any_valid = true;
                }
            }
            self.anchor_recv_low = Some(recv_mono_ms_low);
            self.anchor_send_low = Some(send_ts_ms_low);
            if any_valid {
                self.record_bucket_offset(0.0);
            } else {
                self.bucket_mins[self.bucket_idx] = -cur_q;
                self.bucket_valid[self.bucket_idx] = true;
                self.base_rel_offset_ms = -cur_q;
                self.has_base = true;
            }
            self.last_group_at = Some(now);
            self.last_group_filtered_ms = cur_q;
            return self.snapshot();
        }

        let rel_offset = f64::from(d_recv - d_send);
        self.record_bucket_offset(rel_offset);

        let raw_q = (rel_offset - self.base_rel_offset_ms).clamp(0.0, 1000.0);
        // Asymmetric EWMA: rise fast on queue growth (0.35), decay conservatively (0.12).
        let alpha = if raw_q > self.filtered_queue_delay_ms {
            0.35
        } else {
            0.12
        };
        self.filtered_queue_delay_ms =
            self.filtered_queue_delay_ms * (1.0 - alpha) + raw_q * alpha;

        // Compute inter-group trend slope over intervals >= 2 ms (ignoring intra-burst same-ms arrivals).
        if let Some(prev_at) = self.last_group_at {
            let dt_s = now.saturating_duration_since(prev_at).as_secs_f64();
            if dt_s >= 0.002 {
                let inst_slope =
                    (self.filtered_queue_delay_ms - self.last_group_filtered_ms) / dt_s;
                self.gradient_ms_per_s =
                    (self.gradient_ms_per_s * 0.65 + inst_slope * 0.35).clamp(-5000.0, 5000.0);
                self.last_group_at = Some(now);
                self.last_group_filtered_ms = self.filtered_queue_delay_ms;
            }
        } else {
            self.last_group_at = Some(now);
            self.last_group_filtered_ms = self.filtered_queue_delay_ms;
        }

        self.snapshot()
    }

    #[inline]
    pub fn snapshot(&self) -> DelayGradientEstimate {
        DelayGradientEstimate {
            gradient_ms_per_s: self.gradient_ms_per_s as f32,
            filtered_queue_delay_ms: self.filtered_queue_delay_ms as f32,
        }
    }
}

/// Bounded stage counts in the same one-second monotonic window. An absent
/// display callback is unknown, never evidence of a stalled decoder.
#[derive(Clone, Copy, Debug, Default)]
pub struct FrameRates {
    pub decoded: u32,
    pub submitted: u32,
    pub displayed: u32,
    pub merged: u32,
    pub decode_p95_ms: f32,
}

#[derive(Clone, Debug, Default)]
struct OutputWindow {
    decoded: VecDeque<Instant>,
    submitted: VecDeque<Instant>,
    displayed: VecDeque<Instant>,
    merged: VecDeque<Instant>,
}

fn record_output(q: &mut VecDeque<Instant>, at: Instant) {
    if q.len() == 512 { q.pop_front(); }
    q.push_back(at);
}

#[derive(Clone, Debug, Default)]
pub struct SegmentedLatencyTracker {
    output: OutputWindow,
    cap: SampleRing,
    enc: SampleRing,
    net_fec: SampleRing,
    dec: SampleRing,
    present: SampleRing,
    present_jitter: SampleRing,
    total: SampleRing,
    transit: SkewSafeTransitFilter,
    last_present_at: Option<std::time::Instant>,
    ema_present_dt_ms: f32,
}

impl SegmentedLatencyTracker {
    pub fn record_host_and_net(
        &mut self,
        protocol_v2: bool,
        cap_delta_10us: u16,
        enc_delta_10us: u16,
        send_ts_ms_low: u16,
        recv_mono_ms_low: u16,
        fec_span_ms: f32,
        rtt_ms: f32,
    ) -> (f32, f32, f32) {
        let cap_ms = qlink_proto::media::steps_10us_to_ms(cap_delta_10us);
        let enc_ms = qlink_proto::media::steps_10us_to_ms(enc_delta_10us);
        let net_fec_ms = self.transit.observe(
            protocol_v2,
            send_ts_ms_low,
            recv_mono_ms_low,
            fec_span_ms,
            rtt_ms,
        );
        if protocol_v2 {
            self.cap.push(cap_ms);
            self.enc.push(enc_ms);
        }
        self.net_fec.push(net_fec_ms);
        (cap_ms, enc_ms, net_fec_ms)
    }

    pub fn record_displayed(&mut self, age: Duration) {
        if age < Duration::from_secs(1) {
            if let Some(at) = Instant::now().checked_sub(age) {
                record_output(&mut self.output.displayed, at);
            }
        }
    }

    pub fn record_merged_output(&mut self) {
        let now = Instant::now();
        record_output(&mut self.output.decoded, now);
        record_output(&mut self.output.merged, now);
    }

    pub fn record_decoded_output(&mut self) {
        record_output(&mut self.output.decoded, Instant::now());
    }

    pub fn frame_rates(&self) -> FrameRates {
        let now = Instant::now();
        let recent = |ts: Instant| now.saturating_duration_since(ts) < Duration::from_secs(1);
        let count = |q: &VecDeque<Instant>| q.iter().filter(|&&at| recent(at)).count() as u32;
        let mut timings: Vec<_> = self.dec.buf.iter()
            .filter_map(|&(ts, ms)| recent(ts).then_some(ms)).collect();
        let p95 = timings.len().saturating_sub(1) * 95 / 100;
        let decode_p95_ms = if timings.is_empty() { 0.0 } else {
            *timings.select_nth_unstable_by(p95, f32::total_cmp).1
        };
        FrameRates {
            decoded: count(&self.output.decoded),
            submitted: count(&self.output.submitted),
            displayed: count(&self.output.displayed),
            merged: count(&self.output.merged),
            decode_p95_ms,
        }
    }
    pub fn record_decode_ms(&mut self, dec_ms: f32) {
        self.record_decoded_output();
        self.dec.push(dec_ms);
    }

    pub fn record_present_ms(&mut self, present_ms: f32, interval_jitter_ms: Option<f32>) {
        record_output(&mut self.output.submitted, Instant::now());
        self.present.push(present_ms);
        if let Some(j) = interval_jitter_ms {
            self.present_jitter.push(j);
            self.last_present_at = Some(std::time::Instant::now());
        } else {
            let now = std::time::Instant::now();
            if let Some(prev) = self.last_present_at {
                let dt_ms = now.saturating_duration_since(prev).as_secs_f32() * 1000.0;
                // Only measure frame-pacing jitter during active continuous streaming (2..60ms);
                // exclude static desktop keepalive intervals (67/100/200ms) so idle gaps never
                // falsely inflate jitter to 100-200ms!
                if (2.0..=60.0).contains(&dt_ms) {
                    if self.ema_present_dt_ms <= 0.0 {
                        self.ema_present_dt_ms = dt_ms;
                    } else {
                        let jitter = (dt_ms - self.ema_present_dt_ms).abs();
                        self.present_jitter.push(jitter);
                        self.ema_present_dt_ms = self.ema_present_dt_ms * 0.85 + dt_ms * 0.15;
                    }
                } else if dt_ms > 60.0 {
                    // Reset baseline after a static/idle pause so the first active frame doesn't spike.
                    self.ema_present_dt_ms = 0.0;
                }
            }
            self.last_present_at = Some(now);
        }
    }

    pub fn record_total_ms(&mut self, total_ms: f32) {
        self.total.push(total_ms);
    }

    pub fn snapshot(&self) -> LatencySnapshot {
        let (cap_p50_ms, cap_p99_ms) = self.cap.p50_p99();
        let (enc_p50_ms, enc_p99_ms) = self.enc.p50_p99();
        let (net_fec_p50_ms, net_fec_p99_ms) = self.net_fec.p50_p99();
        let (dec_p50_ms, dec_p99_ms) = self.dec.p50_p99();
        let (present_p50_ms, present_p99_ms) = self.present.p50_p99();
        let (_, present_jitter_p99_ms) = self.present_jitter.p50_p99();
        // Quantiles of different frames cannot be added into an end-to-end latency.
        let (total_p50_ms, total_p99_ms) = self.total.p50_p99();
        LatencySnapshot {
            cap_p50_ms,
            cap_p99_ms,
            enc_p50_ms,
            enc_p99_ms,
            net_fec_p50_ms,
            net_fec_p99_ms,
            dec_p50_ms,
            dec_p99_ms,
            present_p50_ms,
            present_p99_ms,
            present_jitter_p99_ms,
            total_p50_ms,
            total_p99_ms,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn red_team_skew_safe_transit_filter_cancels_huge_clock_skew_and_tracks_burst_queueing() {
        let mut tracker = SegmentedLatencyTracker::default();
        // Host monotonic clock is 42,123 ms offset from Viewer clock!
        let host_offset: u16 = 42_123;
        for i in 0u16..30 {
            let send_ts = host_offset.wrapping_add(i * 16);
            // Normal LAN transit: 2ms RTT (1ms one-way), 0.4ms FEC span
            let recv_ts = i * 16 + 1;
            let (_, _, net) = tracker.record_host_and_net(true, 350, 210, send_ts, recv_ts, 0.4, 2.0);
            assert!(
                (net - 1.4).abs() < 0.25,
                "constant clock skew must cancel cleanly; got net={net}"
            );
        }
        // Inject a real +25ms queuing spike on frame 30
        let send_ts = host_offset.wrapping_add(30 * 16);
        let recv_ts = 30 * 16 + 1 + 25;
        let (_, _, spiked) = tracker.record_host_and_net(true, 350, 210, send_ts, recv_ts, 0.5, 2.0);
        assert!(
            (spiked - 26.0).abs() < 1.0,
            "real +25ms queuing delay must be measured accurately; got {spiked}"
        );
        let snap = tracker.snapshot();
        assert!((snap.cap_p50_ms - 3.5).abs() < 0.05);
        assert!((snap.enc_p50_ms - 2.1).abs() < 0.05);
        assert!(snap.net_fec_p99_ms >= 25.0);
    }

    #[test]
    fn delay_gradient_estimator_tracks_queue_buildup_and_resets_cleanly() {
        let mut est = DelayGradientEstimator::default();
        let t0 = std::time::Instant::now();
        let offset: u16 = 50_000;
        // Steady 16ms frame cadence with zero queue growth -> ~0 queue delay & ~0 gradient
        for i in 0u16..10 {
            let s = offset.wrapping_add(i * 16);
            let r = i * 16 + 2;
            let e = est.observe_packet(s, r, t0 + std::time::Duration::from_millis(u64::from(i) * 16));
            assert!(e.filtered_queue_delay_ms < 0.5, "steady queue should stay ~0: {e:?}");
        }
        // Inject +18ms queuing ramp over 30ms (two 15ms steps)
        let e1 = est.observe_packet(
            offset.wrapping_add(10 * 16),
            10 * 16 + 2 + 10,
            t0 + std::time::Duration::from_millis(160),
        );
        let e2 = est.observe_packet(
            offset.wrapping_add(11 * 16),
            11 * 16 + 2 + 18,
            t0 + std::time::Duration::from_millis(176),
        );
        assert!(
            e2.filtered_queue_delay_ms > e1.filtered_queue_delay_ms && e2.gradient_ms_per_s > 20.0,
            "queue buildup must produce positive gradient & filtered queue delay: e1={e1:?}, e2={e2:?}"
        );
        // Reset on path migration clears baseline & gradient immediately
        est.reset();
        let after = est.snapshot();
        assert_eq!(after.filtered_queue_delay_ms, 0.0);
        assert_eq!(after.gradient_ms_per_s, 0.0);
    }

    #[test]
    fn delay_gradient_retains_standing_queue_under_high_pps() {
        let mut est = DelayGradientEstimator::default();
        let t0 = std::time::Instant::now();
        let offset: u16 = 30_000;
        // Establish clean baseline over initial 50ms
        for i in 0u64..10 {
            let ms = i * 5;
            let s = offset.wrapping_add(ms as u16);
            let r = (ms as u16).wrapping_add(2);
            est.observe_packet(s, r, t0 + std::time::Duration::from_millis(ms));
        }
        // Feed 3,000 packets over 3 seconds (1,000 pps, ~9.4 Mbps) with a +100ms standing queue.
        // Time-based 10s rolling minimum must NOT erase the standing queue under high pps.
        let mut last = DelayGradientEstimate::default();
        for i in 0u64..3_000 {
            let ms = 50 + i;
            let s = offset.wrapping_add(ms as u16);
            let r = (ms as u16).wrapping_add(2 + 100);
            last = est.observe_packet(s, r, t0 + std::time::Duration::from_millis(ms));
        }
        assert!(
            last.filtered_queue_delay_ms >= 80.0,
            "10s bucketed base delay must retain +100ms standing queue at 1000 pps, got {last:?}"
        );
    }

    #[test]
    fn sample_ring_expires_stale_samples_after_2s() {
        let mut ring = SampleRing::default();
        let t0 = Instant::now();
        ring.push_at(t0, 342.0);
        assert_eq!(ring.p50_p99_at(t0 + Duration::from_millis(500)), (342.0, 342.0));
        // After 2.5s of 0-fps stall, stale 342ms sample expires instead of freezing HUD for 20s
        assert_eq!(ring.p50_p99_at(t0 + Duration::from_millis(2500)), (0.0, 0.0));
        // Fresh 28ms sample after tier switch dominates immediately (no 6s trailing median)
        ring.push_at(t0 + Duration::from_millis(2510), 28.0);
        assert_eq!(ring.p50_p99_at(t0 + Duration::from_millis(2520)), (28.0, 28.0));
    }
}

#[test]
fn frame_stages_are_independent_and_tail_jitter_is_not_the_median() {
    let mut t = SegmentedLatencyTracker::default();
    t.record_decode_ms(7.0);
    t.record_merged_output();
    for jitter in [0.5, 1.0, 35.0] { t.record_present_ms(2.0, Some(jitter)); }
    assert_eq!(t.frame_rates().displayed, 0);
    t.record_displayed(Duration::ZERO);
    t.record_displayed(Duration::from_secs(2));
    let f = t.frame_rates();
    assert_eq!((f.decoded, f.submitted, f.displayed, f.merged), (2, 3, 1, 1));
    assert_eq!(t.snapshot().present_jitter_p99_ms, 35.0);
    assert_eq!(t.snapshot().total_p99_ms, 0.0);
}
