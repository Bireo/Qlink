//! S0 Control-Plane Decision Logging & Baseline Distribution Metrics.
//!
//! Strictly observational instrumentation for auditing the 6 legacy controllers
//! (`Governor`, `BacklogGate`, `MicroPacer`, `IdrLimiter`, `PathMigration`, `Reconnect`)
//! with zero behavioral side effects.
//!
//! - Runtime trace emission is gated by `QLINK_DECISION_LOG=1` (single `Relaxed` atomic
//!   check on the hot path when disabled).
//! - `DecisionRecorder` is strictly per-session / per-run (no global singleton) and computes
//!   multi-writer conflict counts plus bitrate & latency distributions for S0 vs S3 A/B comparison.

use std::collections::BTreeMap;
use std::sync::atomic::{AtomicU8, Ordering};
use std::time::{Duration, Instant};

/// Origin controller that mutated a control variable or triggered a control action.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum ControllerSource {
    Governor,
    BacklogGate,
    MicroPacer,
    IdrLimiter,
    PathMigration,
    Reconnect,
    ManualControl,
}

impl ControllerSource {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Governor => "governor",
            Self::BacklogGate => "backlog_gate",
            Self::MicroPacer => "micro_pacer",
            Self::IdrLimiter => "idr_limiter",
            Self::PathMigration => "path_migration",
            Self::Reconnect => "reconnect",
            Self::ManualControl => "manual_control",
        }
    }
}

/// Control variable or control-plane action written by a controller.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum DecisionParam {
    BitrateKbps,
    TargetFps,
    FecRatio,
    FrameDropped,
    IdrRequested,
    IdrEmitted,
    PacerRateKbps,
    PacerFrameDropped,
    NackPreempted,
    PathSwitched,
    ReconnectTriggered,
}

impl DecisionParam {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::BitrateKbps => "bitrate_kbps",
            Self::TargetFps => "target_fps",
            Self::FecRatio => "fec_ratio",
            Self::FrameDropped => "frame_dropped",
            Self::IdrRequested => "idr_requested",
            Self::IdrEmitted => "idr_emitted",
            Self::PacerRateKbps => "pacer_rate_kbps",
            Self::PacerFrameDropped => "pacer_frame_dropped",
            Self::NackPreempted => "nack_preempted",
            Self::PathSwitched => "path_switched",
            Self::ReconnectTriggered => "reconnect_triggered",
        }
    }
}

/// Contextual telemetry snapshot attached to a decision event.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct DecisionContext {
    pub rtt_ms: f64,
    pub loss_percent: f32,
    pub queued_bytes: usize,
    pub backlog_limit: usize,
}

/// One structured control-plane write or action event.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct DecisionEvent {
    pub ts_us: u64,
    pub source: ControllerSource,
    pub param: DecisionParam,
    pub old_value: f64,
    pub new_value: f64,
    pub reason: &'static str,
    pub ctx: DecisionContext,
}

/// Recorded instance of two distinct controllers writing the same parameter within `conflict_window_us`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct WriterConflict {
    pub ts_us: u64,
    pub param: DecisionParam,
    pub prev_source: ControllerSource,
    pub curr_source: ControllerSource,
    pub delta_us: u64,
}

/// Summary distribution metrics (no frame-hash dependency; compares bitrate & latency distributions).
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct DistributionF64 {
    pub count: usize,
    pub min: f64,
    pub mean: f64,
    pub p50: f64,
    pub p95: f64,
    pub p99: f64,
    pub max: f64,
}

impl DistributionF64 {
    pub fn from_samples(samples: &[f64]) -> Self {
        if samples.is_empty() {
            return Self::default();
        }
        let mut sorted: Vec<f64> = samples
            .iter()
            .copied()
            .filter(|v| v.is_finite())
            .collect();
        if sorted.is_empty() {
            return Self::default();
        }
        sorted.sort_by(|a, b| a.total_cmp(b));
        let n = sorted.len();
        let sum: f64 = sorted.iter().sum();
        let pct = |p: f64| -> f64 {
            let idx = ((n - 1) as f64 * p).round() as usize;
            sorted[idx.min(n - 1)]
        };
        Self {
            count: n,
            min: sorted[0],
            mean: sum / (n as f64),
            p50: pct(0.50),
            p95: pct(0.95),
            p99: pct(0.99),
            max: sorted[n - 1],
        }
    }
}

/// Complete S0 baseline snapshot exported for before/after comparison.
#[derive(Clone, Debug)]
pub struct BaselineSummary {
    pub scenario: String,
    pub duration_secs: f64,
    pub total_frames: u64,
    pub dropped_frames: u64,
    pub drop_ratio_percent: f64,
    pub idr_requests: u64,
    pub idr_emitted: u64,
    pub idr_per_min: f64,
    pub bitrate_changes: u64,
    pub bitrate_kbps: DistributionF64,
    pub latency_ms: DistributionF64,
    pub total_decision_events: usize,
    pub multi_writer_conflicts: usize,
    pub writes_by_source: BTreeMap<ControllerSource, u64>,
    pub writes_by_param: BTreeMap<DecisionParam, u64>,
    pub conflicts_by_param: BTreeMap<DecisionParam, u64>,
}

impl BaselineSummary {
    /// Deterministic pretty JSON serialization (zero external serde dependency in `qlink-media`).
    pub fn to_json_pretty(&self) -> String {
        let mut out = String::with_capacity(1024);
        out.push_str("{\n");
        out.push_str(&format!("  \"scenario\": \"{}\",\n", escape_json(&self.scenario)));
        out.push_str(&format!("  \"duration_secs\": {:.3},\n", self.duration_secs));
        out.push_str(&format!("  \"total_frames\": {},\n", self.total_frames));
        out.push_str(&format!("  \"dropped_frames\": {},\n", self.dropped_frames));
        out.push_str(&format!("  \"drop_ratio_percent\": {:.3},\n", self.drop_ratio_percent));
        out.push_str(&format!("  \"idr_requests\": {},\n", self.idr_requests));
        out.push_str(&format!("  \"idr_emitted\": {},\n", self.idr_emitted));
        out.push_str(&format!("  \"idr_per_min\": {:.2},\n", self.idr_per_min));
        out.push_str(&format!("  \"bitrate_changes\": {},\n", self.bitrate_changes));
        out.push_str(&format!(
            "  \"bitrate_kbps\": {{\"count\": {}, \"min\": {:.1}, \"mean\": {:.1}, \"p50\": {:.1}, \"p95\": {:.1}, \"p99\": {:.1}, \"max\": {:.1}}},\n",
            self.bitrate_kbps.count,
            self.bitrate_kbps.min,
            self.bitrate_kbps.mean,
            self.bitrate_kbps.p50,
            self.bitrate_kbps.p95,
            self.bitrate_kbps.p99,
            self.bitrate_kbps.max
        ));
        out.push_str(&format!(
            "  \"latency_ms\": {{\"count\": {}, \"min\": {:.2}, \"mean\": {:.2}, \"p50\": {:.2}, \"p95\": {:.2}, \"p99\": {:.2}, \"max\": {:.2}}},\n",
            self.latency_ms.count,
            self.latency_ms.min,
            self.latency_ms.mean,
            self.latency_ms.p50,
            self.latency_ms.p95,
            self.latency_ms.p99,
            self.latency_ms.max
        ));
        out.push_str(&format!("  \"total_decision_events\": {},\n", self.total_decision_events));
        out.push_str(&format!("  \"multi_writer_conflicts\": {},\n", self.multi_writer_conflicts));

        out.push_str("  \"writes_by_source\": {");
        for (i, (src, cnt)) in self.writes_by_source.iter().enumerate() {
            if i > 0 {
                out.push_str(", ");
            }
            out.push_str(&format!("\"{}\": {}", src.as_str(), cnt));
        }
        out.push_str("},\n");

        out.push_str("  \"writes_by_param\": {");
        for (i, (param, cnt)) in self.writes_by_param.iter().enumerate() {
            if i > 0 {
                out.push_str(", ");
            }
            out.push_str(&format!("\"{}\": {}", param.as_str(), cnt));
        }
        out.push_str("},\n");

        out.push_str("  \"conflicts_by_param\": {");
        for (i, (param, cnt)) in self.conflicts_by_param.iter().enumerate() {
            if i > 0 {
                out.push_str(", ");
            }
            out.push_str(&format!("\"{}\": {}", param.as_str(), cnt));
        }
        out.push_str("}\n");
        out.push('}');
        out
    }
}

fn escape_json(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c => out.push(c),
        }
    }
    out
}

/// Cached state of `QLINK_DECISION_LOG`: 0 = uninitialized, 1 = disabled, 2 = enabled.
static DECISION_LOG_STATE: AtomicU8 = AtomicU8::new(0);

#[inline]
pub fn decision_log_enabled() -> bool {
    match DECISION_LOG_STATE.load(Ordering::Relaxed) {
        2 => true,
        1 => false,
        _ => init_decision_log_from_env(),
    }
}

#[cold]
fn init_decision_log_from_env() -> bool {
    let enabled = std::env::var("QLINK_DECISION_LOG")
        .map(|v| {
            let v = v.trim();
            v == "1" || v.eq_ignore_ascii_case("true") || v.eq_ignore_ascii_case("on")
        })
        .unwrap_or(false);
    DECISION_LOG_STATE.store(if enabled { 2 } else { 1 }, Ordering::Relaxed);
    enabled
}

/// Explicitly toggles runtime decision tracing (for tests and A/B overhead checks).
pub fn set_decision_log_enabled(enabled: bool) {
    DECISION_LOG_STATE.store(if enabled { 2 } else { 1 }, Ordering::Relaxed);
}

/// Zero-overhead runtime decision log hook for production control paths.
/// When `QLINK_DECISION_LOG` is unset/false, performs a single `Relaxed` atomic load and returns.
#[inline]
pub fn emit_decision_trace(
    source: ControllerSource,
    param: DecisionParam,
    old_value: f64,
    new_value: f64,
    reason: &'static str,
    ctx: DecisionContext,
) {
    if !decision_log_enabled() {
        return;
    }
    emit_decision_trace_slow(source, param, old_value, new_value, reason, ctx);
}

#[cold]
fn emit_decision_trace_slow(
    source: ControllerSource,
    param: DecisionParam,
    old_value: f64,
    new_value: f64,
    reason: &'static str,
    ctx: DecisionContext,
) {
    tracing::info!(
        target: "qlink::decision",
        source = source.as_str(),
        param = param.as_str(),
        old_value,
        new_value,
        reason,
        rtt_ms = ctx.rtt_ms,
        loss_percent = ctx.loss_percent,
        queued_bytes = ctx.queued_bytes,
        backlog_limit = ctx.backlog_limit,
        "controller_decision"
    );
}

/// Per-session / per-scenario decision & distribution recorder (no global singleton).
pub struct DecisionRecorder {
    enabled: bool,
    started_at: Instant,
    conflict_window_us: u64,
    events: Vec<DecisionEvent>,
    bitrate_samples: Vec<f64>,
    latency_samples_ms: Vec<f64>,
    total_frames: u64,
    dropped_frames: u64,
    idr_requests: u64,
    idr_emitted: u64,
    bitrate_changes: u64,
    last_writer: BTreeMap<DecisionParam, (ControllerSource, u64)>,
    conflicts: Vec<WriterConflict>,
}

impl DecisionRecorder {
    pub fn new(enabled: bool) -> Self {
        Self::with_conflict_window(enabled, Duration::from_secs(1))
    }

    pub fn with_conflict_window(enabled: bool, conflict_window: Duration) -> Self {
        Self {
            enabled,
            started_at: Instant::now(),
            conflict_window_us: conflict_window.as_micros() as u64,
            events: Vec::new(),
            bitrate_samples: Vec::new(),
            latency_samples_ms: Vec::new(),
            total_frames: 0,
            dropped_frames: 0,
            idr_requests: 0,
            idr_emitted: 0,
            bitrate_changes: 0,
            last_writer: BTreeMap::new(),
            conflicts: Vec::new(),
        }
    }

    #[inline]
    pub fn is_enabled(&self) -> bool {
        self.enabled
    }

    /// Records a decision event at wall-clock elapsed offset.
    #[inline]
    pub fn record(
        &mut self,
        source: ControllerSource,
        param: DecisionParam,
        old_value: f64,
        new_value: f64,
        reason: &'static str,
        ctx: DecisionContext,
    ) {
        if !self.enabled {
            return;
        }
        let ts_us = self.started_at.elapsed().as_micros() as u64;
        self.record_at(ts_us, source, param, old_value, new_value, reason, ctx);
    }

    /// Records a decision event at an explicit simulated timestamp (microseconds).
    pub fn record_at(
        &mut self,
        ts_us: u64,
        source: ControllerSource,
        param: DecisionParam,
        old_value: f64,
        new_value: f64,
        reason: &'static str,
        ctx: DecisionContext,
    ) {
        if !self.enabled {
            return;
        }
        if let Some(&(prev_source, prev_ts)) = self.last_writer.get(&param) {
            let delta_us = ts_us.saturating_sub(prev_ts);
            if prev_source != source && delta_us <= self.conflict_window_us {
                self.conflicts.push(WriterConflict {
                    ts_us,
                    param,
                    prev_source,
                    curr_source: source,
                    delta_us,
                });
            }
        }
        self.last_writer.insert(param, (source, ts_us));

        match param {
            DecisionParam::IdrRequested => self.idr_requests += 1,
            DecisionParam::IdrEmitted => self.idr_emitted += 1,
            DecisionParam::BitrateKbps if (new_value - old_value).abs() >= 1.0 => {
                self.bitrate_changes += 1;
            }
            _ => {}
        }

        self.events.push(DecisionEvent {
            ts_us,
            source,
            param,
            old_value,
            new_value,
            reason,
            ctx,
        });
    }

    /// Records a video frame outcome for bitrate & latency distribution tracking.
    #[inline]
    pub fn record_frame_sample(&mut self, bitrate_kbps: u32, latency_ms: f64, dropped: bool) {
        self.total_frames += 1;
        self.bitrate_samples.push(f64::from(bitrate_kbps));
        if dropped {
            self.dropped_frames += 1;
        } else if latency_ms.is_finite() {
            self.latency_samples_ms.push(latency_ms);
        }
    }

    pub fn events(&self) -> &[DecisionEvent] {
        &self.events
    }

    pub fn conflicts(&self) -> &[WriterConflict] {
        &self.conflicts
    }

    pub fn summarize(&self, scenario: impl Into<String>, duration_secs: f64) -> BaselineSummary {
        let mut writes_by_source: BTreeMap<ControllerSource, u64> = BTreeMap::new();
        let mut writes_by_param: BTreeMap<DecisionParam, u64> = BTreeMap::new();
        let mut conflicts_by_param: BTreeMap<DecisionParam, u64> = BTreeMap::new();

        for ev in &self.events {
            *writes_by_source.entry(ev.source).or_insert(0) += 1;
            *writes_by_param.entry(ev.param).or_insert(0) += 1;
        }
        for c in &self.conflicts {
            *conflicts_by_param.entry(c.param).or_insert(0) += 1;
        }

        let drop_ratio_percent = if self.total_frames > 0 {
            (self.dropped_frames as f64) * 100.0 / (self.total_frames as f64)
        } else {
            0.0
        };
        let idr_per_min = if duration_secs > 0.0 {
            (self.idr_emitted as f64) * 60.0 / duration_secs
        } else {
            0.0
        };

        BaselineSummary {
            scenario: scenario.into(),
            duration_secs,
            total_frames: self.total_frames,
            dropped_frames: self.dropped_frames,
            drop_ratio_percent,
            idr_requests: self.idr_requests,
            idr_emitted: self.idr_emitted,
            idr_per_min,
            bitrate_changes: self.bitrate_changes,
            bitrate_kbps: DistributionF64::from_samples(&self.bitrate_samples),
            latency_ms: DistributionF64::from_samples(&self.latency_samples_ms),
            total_decision_events: self.events.len(),
            multi_writer_conflicts: self.conflicts.len(),
            writes_by_source,
            writes_by_param,
            conflicts_by_param,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn detects_multi_writer_conflict_within_window() {
        let mut rec = DecisionRecorder::with_conflict_window(true, Duration::from_secs(1));
        rec.record_at(
            100_000,
            ControllerSource::Governor,
            DecisionParam::BitrateKbps,
            12_000.0,
            9_000.0,
            "telemetry_backoff",
            DecisionContext::default(),
        );
        rec.record_at(
            450_000,
            ControllerSource::BacklogGate,
            DecisionParam::BitrateKbps,
            9_000.0,
            6_750.0,
            "backlog_drop_streak",
            DecisionContext::default(),
        );
        // Same writer repeating does not add a conflict.
        rec.record_at(
            600_000,
            ControllerSource::BacklogGate,
            DecisionParam::BitrateKbps,
            6_750.0,
            5_000.0,
            "backlog_drop_streak",
            DecisionContext::default(),
        );

        assert_eq!(rec.conflicts().len(), 1);
        assert_eq!(rec.conflicts()[0].param, DecisionParam::BitrateKbps);
        assert_eq!(rec.conflicts()[0].prev_source, ControllerSource::Governor);
        assert_eq!(rec.conflicts()[0].curr_source, ControllerSource::BacklogGate);
    }

    #[test]
    fn distribution_and_json_summary_are_accurate() {
        let mut rec = DecisionRecorder::new(true);
        for (i, lat) in [10.0, 12.0, 14.0, 16.0, 100.0].into_iter().enumerate() {
            rec.record_frame_sample(8_000 + (i as u32) * 500, lat, false);
        }
        rec.record_frame_sample(10_000, 0.0, true);
        rec.record_at(
            10_000,
            ControllerSource::IdrLimiter,
            DecisionParam::IdrEmitted,
            0.0,
            1.0,
            "test_idr",
            DecisionContext::default(),
        );

        let sum = rec.summarize("unit_test", 30.0);
        assert_eq!(sum.total_frames, 6);
        assert_eq!(sum.dropped_frames, 1);
        assert_eq!(sum.idr_emitted, 1);
        assert!((sum.idr_per_min - 2.0).abs() < 1e-6);
        assert_eq!(sum.latency_ms.p50, 14.0);
        assert_eq!(sum.latency_ms.max, 100.0);
        let json = sum.to_json_pretty();
        assert!(json.contains("\"scenario\": \"unit_test\""));
        assert!(json.contains("\"multi_writer_conflicts\": 0"));
    }
}
