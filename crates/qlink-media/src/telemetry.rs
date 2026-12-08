//! v2.2 10us-resolution segmented pipeline latency tracking & clock-skew-safe transit estimator.
//!
//! Avoids subtracting raw cross-machine wall clocks (R5): network queuing delay is derived from
//! QUIC RTT/2 plus a rolling-minimum NTP-style monotonic offset filter over `send_ts_ms_low`,
//! merged with exact FEC reassembly span (`completed_at - first_shard_at`).

use std::collections::VecDeque;

const RING_CAP: usize = 128;
const INTERVAL_RING_CAP: usize = 240;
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
    pub present_jitter_p50_ms: f32,
    pub present_jitter_p99_ms: f32,
    pub frame_interval_p50_ms: f32,
    pub frame_interval_p95_ms: f32,
    pub frame_interval_p99_ms: f32,
    pub fps_avg: f32,
    pub fps_p5: f32,
    pub fps_p1: f32,
    pub stall_ratio_pct: f32,
    pub long_frame_pct: f32,
    pub total_p50_ms: f32,
    pub total_p99_ms: f32,
}

#[derive(Clone, Debug)]
struct SampleRing {
    buf: VecDeque<f32>,
    cap: usize,
}

impl Default for SampleRing {
    fn default() -> Self {
        Self::with_capacity(RING_CAP)
    }
}

impl SampleRing {
    fn with_capacity(cap: usize) -> Self {
        Self {
            buf: VecDeque::with_capacity(cap),
            cap: cap.max(1),
        }
    }

    fn push(&mut self, val: f32) {
        if !val.is_finite() || val < 0.0 {
            return;
        }
        if self.buf.len() >= self.cap {
            self.buf.pop_front();
        }
        self.buf.push_back(val);
    }

    fn p50_p95_p99(&self) -> (f32, f32, f32) {
        if self.buf.is_empty() {
            return (0.0, 0.0, 0.0);
        }
        let mut sorted: Vec<f32> = self.buf.iter().copied().collect();
        sorted.sort_by(|a, b| a.total_cmp(b));
        let n = sorted.len();
        let p50 = sorted[((n - 1) * 50) / 100];
        let p95 = sorted[((n - 1) * 95).div_ceil(100).min(n - 1)];
        let p99 = sorted[((n - 1) * 99).div_ceil(100).min(n - 1)];
        (p50, p95, p99)
    }

    fn p50_p99(&self) -> (f32, f32) {
        let (p50, _, p99) = self.p50_p95_p99();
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

/// RFC 3550-style network interarrival jitter estimator (Stage 4 S4.4).
/// Measures pure transport arrival jitter from sender vs receiver monotonic timestamps,
/// independent of downstream decode/present jitter and immune to static-desktop idle gaps.
#[derive(Clone, Debug)]
pub struct ArrivalJitterEstimator {
    prev_send_low: Option<u16>,
    prev_recv_low: Option<u16>,
    jitter_ewma_ms: f32,
    recent_deltas: SampleRing,
}

impl Default for ArrivalJitterEstimator {
    fn default() -> Self {
        Self {
            prev_send_low: None,
            prev_recv_low: None,
            jitter_ewma_ms: 0.0,
            recent_deltas: SampleRing::with_capacity(64),
        }
    }
}

impl ArrivalJitterEstimator {
    pub fn observe(&mut self, send_ts_ms_low: u16, recv_mono_ms_low: u16) -> f32 {
        let Some((ps, pr)) = self.prev_send_low.zip(self.prev_recv_low) else {
            self.prev_send_low = Some(send_ts_ms_low);
            self.prev_recv_low = Some(recv_mono_ms_low);
            return self.jitter_ewma_ms;
        };
        let d_send = SkewSafeTransitFilter::diff_u16(send_ts_ms_low, ps);
        let d_recv = SkewSafeTransitFilter::diff_u16(recv_mono_ms_low, pr);
        self.prev_send_low = Some(send_ts_ms_low);
        self.prev_recv_low = Some(recv_mono_ms_low);

        // Ignore idle gaps (> 1500ms) or timestamp regressions so static desktop pauses never inflate jitter.
        if !(0..=1500).contains(&d_send) || !(0..=1500).contains(&d_recv) {
            return self.jitter_ewma_ms;
        }
        let d_ms = ((d_recv - d_send).abs() as f32).min(500.0);
        self.recent_deltas.push(d_ms);
        // Fast attack on jitter spikes (0.25), smooth RFC-3550 decay (0.0625) when jitter subsides.
        let alpha = if d_ms > self.jitter_ewma_ms { 0.25 } else { 0.0625 };
        self.jitter_ewma_ms += (d_ms - self.jitter_ewma_ms) * alpha;
        self.jitter_ewma_ms
    }

    pub fn ewma_ms(&self) -> f32 {
        self.jitter_ewma_ms
    }

    pub fn p95_ms(&self) -> f32 {
        let (_, p95, _) = self.recent_deltas.p50_p95_p99();
        p95
    }

    pub fn has_samples(&self) -> bool {
        !self.recent_deltas.buf.is_empty()
    }
}

#[derive(Clone, Debug)]
pub struct SegmentedLatencyTracker {
    cap: SampleRing,
    enc: SampleRing,
    net_fec: SampleRing,
    dec: SampleRing,
    present: SampleRing,
    present_jitter: SampleRing,
    frame_intervals: SampleRing,
    total: SampleRing,
    transit: SkewSafeTransitFilter,
    arrival_jitter: ArrivalJitterEstimator,
    last_present_at: Option<std::time::Instant>,
    ema_present_dt_ms: f32,
    target_interval_ms: f32,
}

impl Default for SegmentedLatencyTracker {
    fn default() -> Self {
        Self {
            cap: SampleRing::default(),
            enc: SampleRing::default(),
            net_fec: SampleRing::default(),
            dec: SampleRing::default(),
            present: SampleRing::default(),
            present_jitter: SampleRing::with_capacity(INTERVAL_RING_CAP),
            frame_intervals: SampleRing::with_capacity(INTERVAL_RING_CAP),
            total: SampleRing::default(),
            transit: SkewSafeTransitFilter::default(),
            arrival_jitter: ArrivalJitterEstimator::default(),
            last_present_at: None,
            ema_present_dt_ms: 0.0,
            target_interval_ms: 16.67,
        }
    }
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
            self.arrival_jitter.observe(send_ts_ms_low, recv_mono_ms_low);
        }
        self.net_fec.push(net_fec_ms);
        (cap_ms, enc_ms, net_fec_ms)
    }

    /// Returns measured network interarrival jitter (ms) for adaptive FEC reorder grace,
    /// jitter buffer sizing, and blackhole threshold scaling (Stage 4 S4.4).
    /// Falls back to `present_jitter_p99_ms` only when no v2 network arrival samples exist yet.
    pub fn net_arrival_jitter_ms(&self) -> f32 {
        if self.arrival_jitter.has_samples() {
            self.arrival_jitter
                .p95_ms()
                .max(self.arrival_jitter.ewma_ms())
        } else {
            let (_, _, pj99) = self.present_jitter.p50_p95_p99();
            pj99
        }
    }

    pub fn record_decode_ms(&mut self, dec_ms: f32) {
        self.dec.push(dec_ms);
    }

    /// Records a presented frame with explicit static-keepalive awareness (Module B).
    /// Unlike the legacy `dt_ms <= 60ms` filter (which hid real 80-500ms motion stutters),
    /// active-motion frames record ALL intervals up to 2000ms into `frame_intervals` and
    /// `present_jitter`, while explicit `is_static_keepalive` frames reset the active baseline
    /// so static desktop heartbeats never pollute FPS P1/P5 or stall ratio.
    pub fn record_present_frame(
        &mut self,
        present_ms: f32,
        dt_ms: Option<f32>,
        target_fps: Option<u32>,
        is_static_keepalive: bool,
    ) {
        self.present.push(present_ms);
        if let Some(fps) = target_fps {
            if fps >= 10 {
                self.target_interval_ms = 1000.0 / (fps.clamp(10, 240) as f32);
            }
        }
        let now = std::time::Instant::now();
        let observed_dt = dt_ms.or_else(|| {
            self.last_present_at
                .map(|prev| now.saturating_duration_since(prev).as_secs_f32() * 1000.0)
        });
        self.last_present_at = Some(now);

        if is_static_keepalive {
            self.ema_present_dt_ms = 0.0;
            return;
        }
        if let Some(dt) = observed_dt {
            if dt.is_finite() && (1.0..=2000.0).contains(&dt) {
                self.frame_intervals.push(dt);
                if self.ema_present_dt_ms <= 0.0 {
                    self.ema_present_dt_ms = dt.min(50.0);
                } else {
                    let jitter = (dt - self.ema_present_dt_ms).abs();
                    self.present_jitter.push(jitter);
                    // Track steady cadence slowly without letting a single 200ms stutter corrupt EMA
                    let clamped = dt.min(self.ema_present_dt_ms * 2.5 + 10.0);
                    self.ema_present_dt_ms = self.ema_present_dt_ms * 0.85 + clamped * 0.15;
                }
            } else if dt > 2000.0 {
                self.ema_present_dt_ms = 0.0;
            }
        }
    }

    pub fn record_present_ms(&mut self, present_ms: f32, interval_jitter_ms: Option<f32>) {
        self.present.push(present_ms);
        if let Some(j) = interval_jitter_ms {
            self.present_jitter.push(j);
            self.last_present_at = Some(std::time::Instant::now());
        } else {
            self.record_present_frame(present_ms, None, None, false);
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
        let (present_jitter_p50_ms, _, present_jitter_p99_ms) = self.present_jitter.p50_p95_p99();
        let (frame_interval_p50_ms, frame_interval_p95_ms, frame_interval_p99_ms) =
            self.frame_intervals.p50_p95_p99();
        let (fps_avg, fps_p5, fps_p1, stall_ratio_pct, long_frame_pct) =
            if !self.frame_intervals.buf.is_empty() {
                let n = self.frame_intervals.buf.len() as f32;
                let total_ms: f32 = self.frame_intervals.buf.iter().copied().sum();
                let avg = if total_ms > 0.0 {
                    (n * 1000.0) / total_ms
                } else {
                    0.0
                };
                let p5 = if frame_interval_p95_ms > 0.0 {
                    1000.0 / frame_interval_p95_ms
                } else {
                    0.0
                };
                let p1 = if frame_interval_p99_ms > 0.0 {
                    1000.0 / frame_interval_p99_ms
                } else {
                    0.0
                };
                let base_iv = if self.target_interval_ms > 0.0 {
                    self.target_interval_ms
                } else if frame_interval_p50_ms > 0.0 {
                    frame_interval_p50_ms
                } else {
                    16.67
                };
                let long_thresh = (base_iv * 1.5).max(25.0);
                let stall_thresh = (base_iv * 2.5).max(50.0);
                let long_cnt = self
                    .frame_intervals
                    .buf
                    .iter()
                    .filter(|&&dt| dt > long_thresh)
                    .count() as f32;
                let stall_ms: f32 = self
                    .frame_intervals
                    .buf
                    .iter()
                    .copied()
                    .filter(|&dt| dt > stall_thresh)
                    .sum();
                let stall_pct = if total_ms > 0.0 {
                    (stall_ms * 100.0) / total_ms
                } else {
                    0.0
                };
                let long_pct = (long_cnt * 100.0) / n;
                (avg, p5, p1, stall_pct, long_pct)
            } else {
                (0.0, 0.0, 0.0, 0.0, 0.0)
            };
        let (mut total_p50_ms, mut total_p99_ms) = self.total.p50_p99();
        if total_p50_ms <= 0.0 {
            total_p50_ms = cap_p50_ms + enc_p50_ms + net_fec_p50_ms + dec_p50_ms + present_p50_ms;
        }
        if total_p99_ms <= 0.0 {
            total_p99_ms = cap_p99_ms + enc_p99_ms + net_fec_p99_ms + dec_p99_ms + present_p99_ms;
        }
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
            present_jitter_p50_ms,
            present_jitter_p99_ms,
            frame_interval_p50_ms,
            frame_interval_p95_ms,
            frame_interval_p99_ms,
            fps_avg,
            fps_p5,
            fps_p1,
            stall_ratio_pct,
            long_frame_pct,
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
}
