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

    /// Exports the current 5-minute diagnostic ring as a redacted, self-contained JSON bundle.
    pub fn export_json(&self) -> String {
        let events = self.snapshot();
        let mut out = String::with_capacity(events.len() * 160 + 64);
        out.push_str("{\"schema\":\"qlink-diag-v2\",\"redacted\":true,\"event_count\":");
        out.push_str(&events.len().to_string());
        out.push_str(",\"events\":[");
        for (i, ev) in events.iter().enumerate() {
            if i > 0 {
                out.push(',');
            }
            let summary_clean = redact_sensitive_text(&ev.summary);
            let detail_clean = redact_sensitive_text(&ev.detail);
            out.push_str("{\"ts_unix_ms\":");
            out.push_str(&ev.ts_unix_ms.to_string());
            out.push_str(",\"mono_offset_ms\":");
            out.push_str(&ev.mono_offset_ms.to_string());
            out.push_str(",\"category\":\"");
            out.push_str(ev.category.as_str());
            out.push_str("\",\"summary\":\"");
            push_escaped(&mut out, &summary_clean);
            out.push_str("\",\"detail\":\"");
            push_escaped(&mut out, &detail_clean);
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

/// Redacts bearer tokens (`QLT1.*`, JWTs, `sk-*`, `AKIA*`), `key=value` secrets, and middle octets
/// of public IPv4 addresses before writing any diagnostic export to disk.
pub fn redact_sensitive_text(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let mut first = true;
    for tok in input.split(' ') {
        if !first {
            out.push(' ');
        }
        first = false;
        let trimmed = tok.trim_matches(|c| matches!(c, '"' | '\'' | ',' | ';' | '(' | ')' | '{' | '}'));
        if trimmed.starts_with("QLT1.")
            || trimmed.starts_with("sk-")
            || trimmed.starts_with("AKIA")
            || (trimmed.starts_with("eyJ") && trimmed.matches('.').count() == 2 && trimmed.len() >= 30)
        {
            out.push_str("[REDACTED_TOKEN]");
            continue;
        }
        if let Some((k, _)) = tok.split_once('=') {
            let kl = k.to_ascii_lowercase();
            if kl.contains("token")
                || kl.contains("secret")
                || kl.contains("password")
                || kl.contains("passwd")
                || kl.contains("authorization")
                || kl.contains("assist_code")
            {
                out.push_str(k);
                out.push_str("=[REDACTED]");
                continue;
            }
        }
        if let Some(masked_ip) = mask_ipv4_token(tok) {
            out.push_str(&masked_ip);
            continue;
        }
        out.push_str(tok);
    }
    out
}

fn mask_ipv4_token(tok: &str) -> Option<String> {
    let (prefix, rest) = match tok.split_once('=') {
        Some((k, v)) => (Some(k), v),
        None => (None, tok),
    };
    let (host_part, port_part) = match rest.rsplit_once(':') {
        Some((h, p)) if !p.is_empty() && p.chars().all(|c| c.is_ascii_digit()) => (h, Some(p)),
        _ => (rest, None),
    };
    let octets: Vec<&str> = host_part.split('.').collect();
    if octets.len() != 4 || !octets.iter().all(|o| !o.is_empty() && o.parse::<u8>().is_ok()) {
        return None;
    }
    let a: u8 = octets[0].parse().ok()?;
    let b: u8 = octets[1].parse().ok()?;
    // Keep loopback & RFC1918 LAN prefixes readable for local debugging; mask public IPs.
    if a == 127 || a == 10 || (a == 192 && b == 168) || (a == 172 && (16..=31).contains(&b)) {
        return None;
    }
    let masked = format!("{a}.x.x.{}", octets[3]);
    let with_port = match port_part {
        Some(p) => format!("{masked}:{p}"),
        None => masked,
    };
    Some(match prefix {
        Some(k) => format!("{k}={with_port}"),
        None => with_port,
    })
}

fn crc32_ieee(data: &[u8]) -> u32 {
    let mut crc = 0xFFFF_FFFFu32;
    for &b in data {
        crc ^= u32::from(b);
        for _ in 0..8 {
            let mask = (crc & 1).wrapping_neg();
            crc = (crc >> 1) ^ (0xEDB8_8320 & mask);
        }
    }
    !crc
}

/// Builds a standard-compliant PKZIP (stored, method 0) archive in pure Rust with zero external deps.
pub fn build_zip_archive(entries: &[(&str, &[u8])]) -> Vec<u8> {
    let mut out = Vec::new();
    let mut central = Vec::new();
    let mut count = 0u16;

    for &(name, data) in entries {
        let name_bytes = name.as_bytes();
        let crc = crc32_ieee(data);
        let size = data.len() as u32;
        let offset = out.len() as u32;

        // Local file header
        out.extend_from_slice(&0x0403_4B50u32.to_le_bytes());
        out.extend_from_slice(&20u16.to_le_bytes()); // version needed
        out.extend_from_slice(&0u16.to_le_bytes()); // flags
        out.extend_from_slice(&0u16.to_le_bytes()); // method = store
        out.extend_from_slice(&0u16.to_le_bytes()); // mod time
        out.extend_from_slice(&0u16.to_le_bytes()); // mod date
        out.extend_from_slice(&crc.to_le_bytes());
        out.extend_from_slice(&size.to_le_bytes());
        out.extend_from_slice(&size.to_le_bytes());
        out.extend_from_slice(&(name_bytes.len() as u16).to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes()); // extra len
        out.extend_from_slice(name_bytes);
        out.extend_from_slice(data);

        // Central directory header
        central.extend_from_slice(&0x0201_4B50u32.to_le_bytes());
        central.extend_from_slice(&20u16.to_le_bytes()); // version made by
        central.extend_from_slice(&20u16.to_le_bytes()); // version needed
        central.extend_from_slice(&0u16.to_le_bytes()); // flags
        central.extend_from_slice(&0u16.to_le_bytes()); // method = store
        central.extend_from_slice(&0u16.to_le_bytes()); // mod time
        central.extend_from_slice(&0u16.to_le_bytes()); // mod date
        central.extend_from_slice(&crc.to_le_bytes());
        central.extend_from_slice(&size.to_le_bytes());
        central.extend_from_slice(&size.to_le_bytes());
        central.extend_from_slice(&(name_bytes.len() as u16).to_le_bytes());
        central.extend_from_slice(&0u16.to_le_bytes()); // extra len
        central.extend_from_slice(&0u16.to_le_bytes()); // comment len
        central.extend_from_slice(&0u16.to_le_bytes()); // disk start
        central.extend_from_slice(&0u16.to_le_bytes()); // internal attrs
        central.extend_from_slice(&0u32.to_le_bytes()); // external attrs
        central.extend_from_slice(&offset.to_le_bytes());
        central.extend_from_slice(name_bytes);
        count = count.saturating_add(1);
    }

    let cd_offset = out.len() as u32;
    let cd_size = central.len() as u32;
    out.extend_from_slice(&central);

    // End of central directory record
    out.extend_from_slice(&0x0605_4B50u32.to_le_bytes());
    out.extend_from_slice(&0u16.to_le_bytes()); // disk num
    out.extend_from_slice(&0u16.to_le_bytes()); // cd start disk
    out.extend_from_slice(&count.to_le_bytes());
    out.extend_from_slice(&count.to_le_bytes());
    out.extend_from_slice(&cd_size.to_le_bytes());
    out.extend_from_slice(&cd_offset.to_le_bytes());
    out.extend_from_slice(&0u16.to_le_bytes()); // comment len
    out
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

    #[test]
    fn redacts_tokens_secrets_and_public_ips_and_builds_valid_zip() {
        let s = redact_sensitive_text(
            "peer=8.156.41.13:443 local=192.168.1.10 token=secret123 QLT1.abc.def assist_code=999999",
        );
        assert!(s.contains("8.x.x.13:443"), "public IP must be masked: {s}");
        assert!(s.contains("192.168.1.10"), "LAN IP should stay readable: {s}");
        assert!(s.contains("token=[REDACTED]"), "token KV must be masked: {s}");
        assert!(s.contains("assist_code=[REDACTED]"), "assist_code must be masked: {s}");
        assert!(s.contains("[REDACTED_TOKEN]"), "QLT1 token must be masked: {s}");
        assert!(!s.contains("secret123"));
        assert!(!s.contains("999999"));

        let zip = build_zip_archive(&[("a.json", b"{\"ok\":true}"), ("b.txt", b"hello")]);
        assert_eq!(&zip[0..4], b"PK\x03\x04");
        assert!(zip.windows(4).any(|w| w == b"PK\x05\x06"));
    }
}
