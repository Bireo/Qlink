//! 5-minute in-memory flight recorder ring for one-click session diagnostics export.
//!
//! Captures SQC decisions, 3-domain telemetry snapshots, codec fallbacks, path switches,
//! and capability denials with bounded memory and zero external dependencies.

use std::collections::VecDeque;
use std::path::Path;
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

pub const DEFAULT_RETENTION: Duration = Duration::from_secs(300);
pub const DEFAULT_MAX_EVENTS: usize = 4096;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DiagCategory {
    Sqc,
    Telemetry,
    CodecFallback,
    PathSwitch,
    Capability,
    Error,
}

impl DiagCategory {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Sqc => "sqc",
            Self::Telemetry => "telemetry",
            Self::CodecFallback => "codec_fallback",
            Self::PathSwitch => "path_switch",
            Self::Capability => "capability",
            Self::Error => "error",
        }
    }
}

#[derive(Clone, Debug)]
pub struct DiagEvent {
    pub ts_unix_ms: u64,
    pub mono_offset_ms: u64,
    pub category: DiagCategory,
    pub summary: String,
    pub detail: String,
}

struct Inner {
    origin: Instant,
    retention: Duration,
    max_events: usize,
    events: VecDeque<(Instant, DiagEvent)>,
}

pub struct FlightRecorder {
    inner: Mutex<Inner>,
}

impl FlightRecorder {
    pub fn new(retention: Duration, max_events: usize) -> Self {
        Self {
            inner: Mutex::new(Inner {
                origin: Instant::now(),
                retention,
                max_events: max_events.max(16),
                events: VecDeque::with_capacity(max_events.min(512)),
            }),
        }
    }

    pub fn record(&self, category: DiagCategory, summary: impl Into<String>, detail: impl Into<String>) {
        self.record_at(Instant::now(), category, summary, detail);
    }

    pub fn record_at(
        &self,
        now: Instant,
        category: DiagCategory,
        summary: impl Into<String>,
        detail: impl Into<String>,
    ) {
        let mut g = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        let cutoff = now.checked_sub(g.retention);
        if let Some(c) = cutoff {
            while g.events.front().is_some_and(|(ts, _)| *ts < c) {
                g.events.pop_front();
            }
        }
        while g.events.len() >= g.max_events {
            g.events.pop_front();
        }
        let ts_unix_ms = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_millis() as u64;
        let mono_offset_ms = now.saturating_duration_since(g.origin).as_millis() as u64;
        g.events.push_back((
            now,
            DiagEvent {
                ts_unix_ms,
                mono_offset_ms,
                category,
                summary: summary.into(),
                detail: detail.into(),
            },
        ));
    }

    pub fn snapshot(&self) -> Vec<DiagEvent> {
        let g = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        g.events.iter().map(|(_, ev)| ev.clone()).collect()
    }

    pub fn clear(&self) {
        let mut g = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        g.events.clear();
    }

    /// Exports the current 5-minute diagnostic ring as a self-contained JSON bundle.
    pub fn export_json(&self) -> String {
        let events = self.snapshot();
        let mut out = String::with_capacity(events.len() * 160 + 64);
        out.push_str("{\"schema\":\"qlink-diag-v2\",\"event_count\":");
        out.push_str(&events.len().to_string());
        out.push_str(",\"events\":[");
        for (i, ev) in events.iter().enumerate() {
            if i > 0 {
                out.push(',');
            }
            out.push_str("{\"ts_unix_ms\":");
            out.push_str(&ev.ts_unix_ms.to_string());
            out.push_str(",\"mono_offset_ms\":");
            out.push_str(&ev.mono_offset_ms.to_string());
            out.push_str(",\"category\":\"");
            out.push_str(ev.category.as_str());
            out.push_str("\",\"summary\":\"");
            push_escaped(&mut out, &ev.summary);
            out.push_str("\",\"detail\":\"");
            push_escaped(&mut out, &ev.detail);
            out.push_str("\"}");
        }
        out.push_str("]}");
        out
    }

    pub fn export_to_file(&self, path: &Path) -> std::io::Result<usize> {
        let json = self.export_json();
        std::fs::write(path, json.as_bytes())?;
        Ok(json.len())
    }
}

fn push_escaped(out: &mut String, s: &str) {
    for ch in s.chars() {
        match ch {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if (c as u32) < 0x20 => out.push(' '),
            c => out.push(c),
        }
    }
}

static GLOBAL_RECORDER: OnceLock<FlightRecorder> = OnceLock::new();

pub fn flight_recorder() -> &'static FlightRecorder {
    GLOBAL_RECORDER.get_or_init(|| FlightRecorder::new(DEFAULT_RETENTION, DEFAULT_MAX_EVENTS))
}

pub fn record_diag(category: DiagCategory, summary: impl Into<String>, detail: impl Into<String>) {
    flight_recorder().record(category, summary, detail);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn evicts_events_older_than_retention_and_caps_count() {
        let rec = FlightRecorder::new(Duration::from_secs(300), 16);
        let t0 = Instant::now();
        rec.record_at(t0, DiagCategory::Telemetry, "old", "expired");
        rec.record_at(
            t0 + Duration::from_secs(301),
            DiagCategory::Sqc,
            "fresh",
            "retained",
        );
        let snap = rec.snapshot();
        assert_eq!(snap.len(), 1);
        assert_eq!(snap[0].summary, "fresh");

        for i in 0..24 {
            rec.record_at(
                t0 + Duration::from_secs(302) + Duration::from_millis(i),
                DiagCategory::PathSwitch,
                format!("ev-{i}"),
                "d",
            );
        }
        let capped = rec.snapshot();
        assert_eq!(capped.len(), 16);
        assert_eq!(capped.last().unwrap().summary, "ev-23");
    }

    #[test]
    fn export_json_escapes_quotes_and_newlines() {
        let rec = FlightRecorder::new(DEFAULT_RETENTION, 16);
        rec.record(DiagCategory::CodecFallback, "hevc->\"h264\"", "line1\nline2\\ok");
        let json = rec.export_json();
        assert!(json.contains("\"schema\":\"qlink-diag-v2\""));
        assert!(json.contains("hevc->\\\"h264\\\""));
        assert!(json.contains("line1\\nline2\\\\ok"));
    }
}
