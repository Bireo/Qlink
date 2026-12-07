//! 5-minute in-memory flight recorder ring for one-click session diagnostics export.
//!
//! Captures SQC decisions, 3-domain telemetry snapshots, codec fallbacks, path switches,
//! and capability denials with bounded memory and zero external dependencies.

use std::collections::VecDeque;
use std::fs::{File, OpenOptions};
use std::io::{BufWriter, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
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

/// Redacts bearer tokens (`QLT1.*`, JWTs, `sk-*`, `AKIA*`), `key=value` secrets, and (in
/// `ProdStrict` mode) middle octets of public IPv4 addresses before writing diagnostics to disk.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RedactMode {
    /// Production mode: redact secrets AND mask public IPv4 middle octets.
    ProdStrict,
    /// Developer test mode: ALWAYS redact secrets/tokens/passwords/keys, but keep full IP/port/device ID
    /// so P2P hole-punching & relay-switch logs can be correlated across Host and Viewer.
    DevKeepNetwork,
}

pub fn redact_sensitive_text(input: &str) -> String {
    redact_sensitive_text_with_mode(input, RedactMode::ProdStrict)
}

pub fn redact_sensitive_text_with_mode(input: &str, mode: RedactMode) -> String {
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
                || kl.contains("totp")
                || kl.contains("private_key")
            {
                out.push_str(k);
                out.push_str("=[REDACTED]");
                continue;
            }
        }
        if mode == RedactMode::ProdStrict {
            if let Some(masked_ip) = mask_ipv4_token(tok) {
                out.push_str(&masked_ip);
                continue;
            }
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

/// Builds a standard-compliant PKZIP archive with Deflate compression (method 8, 8:1-12:1 ratio on
/// JSON/NDJSON logs; falls back to store method 0 when Deflate does not shrink the entry).
pub fn build_zip_archive(entries: &[(&str, &[u8])]) -> Vec<u8> {
    use flate2::write::DeflateEncoder;
    use flate2::Compression;

    let mut out = Vec::new();
    let mut central = Vec::new();
    let mut count = 0u16;

    for &(name, data) in entries {
        let name_bytes = name.as_bytes();
        let crc = crc32_ieee(data);
        let raw_size = data.len() as u32;
        let offset = out.len() as u32;

        let mut deflated = Vec::new();
        let use_deflate = if data.len() >= 64 {
            let mut enc = DeflateEncoder::new(&mut deflated, Compression::default());
            enc.write_all(data).is_ok() && enc.finish().is_ok() && deflated.len() < data.len()
        } else {
            false
        };
        let (method, body): (u16, &[u8]) = if use_deflate {
            (8, deflated.as_slice())
        } else {
            (0, data)
        };
        let comp_size = body.len() as u32;

        // Local file header
        out.extend_from_slice(&0x0403_4B50u32.to_le_bytes());
        out.extend_from_slice(&20u16.to_le_bytes()); // version needed
        out.extend_from_slice(&0u16.to_le_bytes()); // flags
        out.extend_from_slice(&method.to_le_bytes()); // method (8=deflate, 0=store)
        out.extend_from_slice(&0u16.to_le_bytes()); // mod time
        out.extend_from_slice(&0u16.to_le_bytes()); // mod date
        out.extend_from_slice(&crc.to_le_bytes());
        out.extend_from_slice(&comp_size.to_le_bytes());
        out.extend_from_slice(&raw_size.to_le_bytes());
        out.extend_from_slice(&(name_bytes.len() as u16).to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes()); // extra len
        out.extend_from_slice(name_bytes);
        out.extend_from_slice(body);

        // Central directory header
        central.extend_from_slice(&0x0201_4B50u32.to_le_bytes());
        central.extend_from_slice(&20u16.to_le_bytes()); // version made by
        central.extend_from_slice(&20u16.to_le_bytes()); // version needed
        central.extend_from_slice(&0u16.to_le_bytes()); // flags
        central.extend_from_slice(&method.to_le_bytes());
        central.extend_from_slice(&0u16.to_le_bytes()); // mod time
        central.extend_from_slice(&0u16.to_le_bytes()); // mod date
        central.extend_from_slice(&crc.to_le_bytes());
        central.extend_from_slice(&comp_size.to_le_bytes());
        central.extend_from_slice(&raw_size.to_le_bytes());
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

/// Unified full-lifecycle telemetry record (idle UI/API/IPC + connected 1Hz snapshots & events).
#[derive(Clone, Debug)]
pub struct TelemetryEvent {
    pub seq: u64,
    pub ts_ms: u64,
    pub mono_ms: u64,
    pub level: String,
    pub platform: String,
    pub phase: String,
    pub domain: String,
    pub action: String,
    pub outcome: String,
    pub duration_ms: u64,
    pub trace_id: String,
    pub session_id: String,
    pub root_cause_tag: String,
    /// Pre-serialized JSON object string (e.g. `{"rtt_ms":12.3}`) or empty string.
    pub data_json: String,
}

impl TelemetryEvent {
    pub fn to_json_line(&self, mode: RedactMode) -> String {
        let mut out = String::with_capacity(220 + self.data_json.len());
        out.push_str("{\"seq\":");
        out.push_str(&self.seq.to_string());
        out.push_str(",\"ts_ms\":");
        out.push_str(&self.ts_ms.to_string());
        out.push_str(",\"mono_ms\":");
        out.push_str(&self.mono_ms.to_string());
        out.push_str(",\"level\":\"");
        push_escaped(&mut out, &self.level);
        out.push_str("\",\"platform\":\"");
        push_escaped(&mut out, &self.platform);
        out.push_str("\",\"phase\":\"");
        push_escaped(&mut out, &self.phase);
        out.push_str("\",\"domain\":\"");
        push_escaped(&mut out, &self.domain);
        out.push_str("\",\"action\":\"");
        push_escaped(&mut out, &redact_sensitive_text_with_mode(&self.action, mode));
        out.push_str("\",\"outcome\":\"");
        push_escaped(&mut out, &self.outcome);
        out.push_str("\",\"duration_ms\":");
        out.push_str(&self.duration_ms.to_string());
        if !self.trace_id.is_empty() {
            out.push_str(",\"trace_id\":\"");
            push_escaped(&mut out, &self.trace_id);
            out.push('"');
        }
        if !self.session_id.is_empty() {
            out.push_str(",\"session_id\":\"");
            push_escaped(&mut out, &self.session_id);
            out.push('"');
        }
        if !self.root_cause_tag.is_empty() {
            out.push_str(",\"tag\":\"");
            push_escaped(&mut out, &self.root_cause_tag);
            out.push('"');
        }
        let clean_data = redact_json_secrets(&self.data_json, mode);
        if clean_data.starts_with('{') && clean_data.ends_with('}') {
            out.push_str(",\"data\":");
            out.push_str(&clean_data);
        } else if !clean_data.is_empty() {
            out.push_str(",\"data\":{\"msg\":\"");
            push_escaped(&mut out, &clean_data);
            out.push_str("\"}");
        }
        out.push('}');
        out
    }
}

/// Lightweight root-cause tag classifier so anomalies surface instantly in the Dev Monitor UI.
pub fn classify_root_cause(domain: &str, action: &str, outcome: &str, data_json: &str) -> &'static str {
    let dl = domain.to_ascii_lowercase();
    let al = action.to_ascii_lowercase();
    let ol = outcome.to_ascii_lowercase();
    let jl = data_json.to_ascii_lowercase();
    if dl == "user_mark" || al.contains("user_mark") {
        return "USER_BOOKMARK";
    }
    if jl.contains("symmetric") || al.contains("symmetric") {
        return "NAT_SYMMETRIC";
    }
    if dl.contains("codec") && (al.contains("fallback") || jl.contains("watchdog")) {
        return "DECODER_FALLBACK";
    }
    if jl.contains("local_drop") && !jl.contains("\"local_drop_frames\":0") && jl.contains("local_drop_frames") {
        return "LOCAL_DECODE_DROP";
    }
    if al.contains("pacer_overflow") || jl.contains("pacer_overflow") {
        return "PACER_OVERFLOW";
    }
    if dl.contains("auth") && (ol == "err" || jl.contains("401") || jl.contains("403")) {
        return "AUTH_REJECTED";
    }
    if dl.contains("capability") || al.contains("denied") || jl.contains("permission denied") {
        return "CAPABILITY_DENIED";
    }
    if ol == "timeout" || jl.contains("timed out") || jl.contains("timeout") {
        return "TIMEOUT";
    }
    if dl.contains("relay") && (al.contains("fallback") || jl.contains("relay_backup")) {
        return "RELAY_FALLBACK";
    }
    if ol == "err" || ol == "error" {
        if dl.contains("ipc") {
            return "IPC_ERROR";
        }
        if dl.contains("http") || dl.contains("api") {
            return "API_ERROR";
        }
        if dl.contains("p2p") || dl.contains("ice") || dl.contains("quic") || dl.contains("net") {
            return "NET_ERROR";
        }
        return "RUNTIME_ERROR";
    }
    ""
}

fn redact_json_secrets(raw: &str, mode: RedactMode) -> String {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return String::new();
    }
    let mut s = redact_sensitive_text_with_mode(trimmed, mode);
    // Mask JSON `"password":"..."`, `"token":"..."`, `"secret":"..."`, `"assist_code":"..."`, `"totp_code":"..."`
    for key in [
        "\"password\"",
        "\"new_password\"",
        "\"token\"",
        "\"access_token\"",
        "\"secret\"",
        "\"totp_secret\"",
        "\"totp_code\"",
        "\"assist_code\"",
        "\"authorization\"",
        "\"private_key\"",
    ] {
        let mut cursor = 0usize;
        while let Some(pos) = s[cursor..].find(key) {
            let abs = cursor + pos + key.len();
            let rest = &s[abs..];
            if let Some(colon) = rest.find(':') {
                let after_colon = &rest[colon + 1..];
                let ws_len = after_colon.len() - after_colon.trim_start().len();
                let val_start = abs + colon + 1 + ws_len;
                if s.as_bytes().get(val_start) == Some(&b'"') {
                    let mut end = val_start + 1;
                    let bytes = s.as_bytes();
                    while end < bytes.len() {
                        if bytes[end] == b'\\' {
                            end += 2;
                            continue;
                        }
                        if bytes[end] == b'"' {
                            break;
                        }
                        end += 1;
                    }
                    if end < bytes.len() {
                        s.replace_range(val_start..=end, "\"[REDACTED]\"");
                        cursor = val_start + "\"[REDACTED]\"".len();
                        continue;
                    }
                }
            }
            cursor = abs;
        }
    }
    s
}

const MAX_ROTATING_FILE_BYTES: u64 = 25 * 1024 * 1024; // 25 MiB per file
const MAX_ROTATING_FILES: usize = 8; // 200 MiB total cap (full auto-test retention)
const LIVE_RING_CAP: usize = 16384;

struct DiskSink {
    dir: PathBuf,
    prefix: String,
    active_path: PathBuf,
    writer: BufWriter<File>,
    written_bytes: u64,
    last_flush: Instant,
}

impl DiskSink {
    fn open(dir: &Path, prefix: &str) -> std::io::Result<Self> {
        std::fs::create_dir_all(dir)?;
        let active_path = Self::make_file_path(dir, prefix);
        let file = OpenOptions::new().create(true).append(true).open(&active_path)?;
        let existing_len = file.metadata().map(|m| m.len()).unwrap_or(0);
        let sink = Self {
            dir: dir.to_path_buf(),
            prefix: prefix.to_string(),
            active_path,
            writer: BufWriter::with_capacity(16 * 1024, file),
            written_bytes: existing_len,
            // Allow the very first lifecycle line (`desktop_started` / `host_started`) to flush
            // immediately to disk instead of sitting in the 16KB BufWriter as a 0-byte file!
            last_flush: Instant::now() - Duration::from_secs(1),
        };
        sink.prune_old_files();
        Ok(sink)
    }

    fn make_file_path(dir: &Path, prefix: &str) -> PathBuf {
        let secs = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_secs();
        dir.join(format!("{prefix}-{secs}.jsonl"))
    }

    fn write_line(&mut self, line: &str, force_flush: bool) {
        if self.written_bytes >= MAX_ROTATING_FILE_BYTES {
            let _ = self.writer.flush();
            let next_path = Self::make_file_path(&self.dir, &self.prefix);
            if let Ok(file) = OpenOptions::new().create(true).append(true).open(&next_path) {
                self.active_path = next_path;
                self.writer = BufWriter::with_capacity(16 * 1024, file);
                self.written_bytes = 0;
                self.prune_old_files();
            }
        }
        if self.writer.write_all(line.as_bytes()).is_ok() && self.writer.write_all(b"\n").is_ok() {
            self.written_bytes = self.written_bytes.saturating_add(line.len() as u64 + 1);
            if force_flush || self.last_flush.elapsed() >= Duration::from_millis(250) {
                let _ = self.writer.flush();
                self.last_flush = Instant::now();
            }
        }
    }

    fn flush(&mut self) {
        let _ = self.writer.flush();
        self.last_flush = Instant::now();
    }

    fn prune_old_files(&self) {
        let Ok(rd) = std::fs::read_dir(&self.dir) else {
            return;
        };
        let mut matching: Vec<(SystemTime, PathBuf)> = rd
            .flatten()
            .filter_map(|ent| {
                let p = ent.path();
                let name = p.file_name()?.to_str()?;
                if name.starts_with(&self.prefix) && name.ends_with(".jsonl") {
                    let mtime = ent.metadata().ok()?.modified().ok()?;
                    Some((mtime, p))
                } else {
                    None
                }
            })
            .collect();
        matching.sort_by_key(|(t, _)| *t);
        if matching.len() > MAX_ROTATING_FILES {
            let excess = matching.len() - MAX_ROTATING_FILES;
            for (_, old_path) in matching.into_iter().take(excess) {
                if old_path != self.active_path {
                    let _ = std::fs::remove_file(old_path);
                }
            }
        }
    }
}

struct DevBusInner {
    origin: Instant,
    platform: String,
    redact_mode: RedactMode,
    ring: VecDeque<TelemetryEvent>,
    mark_timestamps_ms: VecDeque<u64>,
    latest_snapshot_json: Option<String>,
    error_count: u64,
    warn_count: u64,
    mark_count: u64,
    disk: Option<DiskSink>,
}

/// Process-wide structured full-lifecycle telemetry bus backing both `Qlink Dev` real-time monitor
/// panels and persistent rotating JSONL crash-safe logs (`5 x 10 MiB`).
pub struct DevTelemetryBus {
    next_seq: AtomicU64,
    inner: Mutex<DevBusInner>,
}

impl DevTelemetryBus {
    pub fn new(platform: impl Into<String>, redact_mode: RedactMode) -> Self {
        Self {
            next_seq: AtomicU64::new(1),
            inner: Mutex::new(DevBusInner {
                origin: Instant::now(),
                platform: platform.into(),
                redact_mode,
                ring: VecDeque::with_capacity(512),
                mark_timestamps_ms: VecDeque::with_capacity(32),
                latest_snapshot_json: None,
                error_count: 0,
                warn_count: 0,
                mark_count: 0,
                disk: None,
            }),
        }
    }

    pub fn configure_disk(&self, dir: &Path, prefix: &str, platform: &str, is_dev: bool) -> std::io::Result<()> {
        let mut g = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        g.platform = platform.to_string();
        g.redact_mode = if is_dev {
            RedactMode::DevKeepNetwork
        } else {
            RedactMode::ProdStrict
        };
        g.disk = Some(DiskSink::open(dir, prefix)?);
        Ok(())
    }

    #[allow(clippy::too_many_arguments)]
    pub fn emit(
        &self,
        level: &str,
        phase: &str,
        domain: &str,
        action: &str,
        outcome: &str,
        duration_ms: u64,
        trace_id: &str,
        session_id: &str,
        data_json: &str,
    ) -> u64 {
        let seq = self.next_seq.fetch_add(1, Ordering::Relaxed);
        let ts_ms = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_millis() as u64;
        let lvl = level.to_ascii_uppercase();
        let tag = classify_root_cause(domain, action, outcome, data_json).to_string();

        let mut g = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        let mono_ms = g.origin.elapsed().as_millis() as u64;
        let ev = TelemetryEvent {
            seq,
            ts_ms,
            mono_ms,
            level: lvl.clone(),
            platform: g.platform.clone(),
            phase: phase.to_string(),
            domain: domain.to_string(),
            action: action.to_string(),
            outcome: outcome.to_string(),
            duration_ms,
            trace_id: trace_id.to_string(),
            session_id: session_id.to_string(),
            root_cause_tag: tag,
            data_json: data_json.to_string(),
        };
        let line = ev.to_json_line(g.redact_mode);
        let urgent = matches!(lvl.as_str(), "ERROR" | "WARN") || domain == "user_mark";
        if lvl == "ERROR" {
            g.error_count = g.error_count.saturating_add(1);
        } else if lvl == "WARN" {
            g.warn_count = g.warn_count.saturating_add(1);
        }
        if domain == "user_mark" {
            g.mark_count = g.mark_count.saturating_add(1);
            if g.mark_timestamps_ms.len() >= 64 {
                g.mark_timestamps_ms.pop_front();
            }
            g.mark_timestamps_ms.push_back(ts_ms);
        }
        if domain == "conn_snapshot" {
            g.latest_snapshot_json = Some(line.clone());
        }
        if let Some(ref mut disk) = g.disk {
            disk.write_line(&line, urgent);
        }
        if g.ring.len() >= LIVE_RING_CAP {
            g.ring.pop_front();
        }
        g.ring.push_back(ev);
        seq
    }

    pub fn mark_anomaly(&self, note: &str, phase: &str, session_id: &str) -> u64 {
        let mut data = String::from("{\"note\":\"");
        push_escaped(&mut data, note);
        data.push_str("\"}");
        self.emit(
            "WARN",
            phase,
            "user_mark",
            "USER_MARK",
            "marked",
            0,
            "",
            session_id,
            &data,
        )
    }

    pub fn flush(&self) {
        let mut g = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(ref mut disk) = g.disk {
            disk.flush();
        }
    }

    pub fn clear_ring(&self) {
        let mut g = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        g.ring.clear();
        g.error_count = 0;
        g.warn_count = 0;
        g.mark_count = 0;
        g.mark_timestamps_ms.clear();
    }

    /// Returns a JSON object `{ latest_seq, error_count, warn_count, mark_count, latest_snapshot, events: [...] }`.
    pub fn poll_since_json(&self, since_seq: u64, limit: usize) -> String {
        let g = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        let mode = g.redact_mode;
        let max_n = limit.clamp(1, 500);
        let mut selected: Vec<String> = Vec::new();
        for ev in g.ring.iter().filter(|e| e.seq > since_seq).take(max_n) {
            selected.push(ev.to_json_line(mode));
        }
        let latest_seq = g.ring.back().map(|e| e.seq).unwrap_or(since_seq);
        let mut out = String::with_capacity(selected.len() * 200 + 256);
        out.push_str("{\"latest_seq\":");
        out.push_str(&latest_seq.to_string());
        out.push_str(",\"total_in_ring\":");
        out.push_str(&g.ring.len().to_string());
        out.push_str(",\"error_count\":");
        out.push_str(&g.error_count.to_string());
        out.push_str(",\"warn_count\":");
        out.push_str(&g.warn_count.to_string());
        out.push_str(",\"mark_count\":");
        out.push_str(&g.mark_count.to_string());
        out.push_str(",\"latest_snapshot\":");
        match g.latest_snapshot_json.as_deref() {
            Some(snap) => out.push_str(snap),
            None => out.push_str("null"),
        }
        out.push_str(",\"events\":[");
        for (i, line) in selected.iter().enumerate() {
            if i > 0 {
                out.push(',');
            }
            out.push_str(line);
        }
        out.push_str("]}");
        out
    }

    /// Exports either the full in-memory ring (`slice_only == false`) or the high-priority anomaly
    /// slice (`[mark - 60s, mark + 15s]` around all `USER_MARK` bookmarks, or last 90s when unmarked).
    pub fn export_jsonl(&self, slice_only: bool) -> String {
        let g = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        let mode = g.redact_mode;
        let now_ms = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_millis() as u64;
        let mut out = String::with_capacity(g.ring.len() * 180);
        for ev in &g.ring {
            let include = if !slice_only {
                true
            } else if !g.mark_timestamps_ms.is_empty() {
                g.mark_timestamps_ms.iter().any(|&m| {
                    ev.ts_ms >= m.saturating_sub(60_000) && ev.ts_ms <= m.saturating_add(15_000)
                })
            } else {
                ev.ts_ms >= now_ms.saturating_sub(90_000)
            };
            if include {
                out.push_str(&ev.to_json_line(mode));
                out.push('\n');
            }
        }
        out
    }

    /// Exports a Deflate-compressed `.qlink-diag.zip` containing both the FlightRecorder ring and
    /// DevTelemetryBus JSONL (plus persisted disk JSONL when `slice_only == false`).
    pub fn export_zip_bytes(&self, slice_only: bool, extra_entries: &[(&str, &[u8])]) -> Vec<u8> {
        self.flush();
        let ring_jsonl = self.export_jsonl(slice_only);
        let flight_json = flight_recorder().export_json();
        let mut owned: Vec<(String, Vec<u8>)> = vec![
            ("telemetry.jsonl".to_string(), ring_jsonl.into_bytes()),
            ("flight-recorder.json".to_string(), flight_json.into_bytes()),
        ];
        if !slice_only {
            let disk_dir = {
                let g = self.inner.lock().unwrap_or_else(|e| e.into_inner());
                g.disk.as_ref().map(|d| (d.dir.clone(), d.prefix.clone()))
            };
            if let Some((dir, prefix)) = disk_dir {
                if let Ok(rd) = std::fs::read_dir(&dir) {
                    let mut files: Vec<PathBuf> = rd
                        .flatten()
                        .map(|e| e.path())
                        .filter(|p| {
                            p.file_name()
                                .and_then(|n| n.to_str())
                                .is_some_and(|n| n.starts_with(&prefix) && n.ends_with(".jsonl"))
                        })
                        .collect();
                    files.sort();
                    for p in files.into_iter().rev().take(3) {
                        if let (Some(name), Ok(bytes)) = (
                            p.file_name().and_then(|n| n.to_str()),
                            std::fs::read(&p),
                        ) {
                            if bytes.len() <= 10 * 1024 * 1024 {
                                owned.push((format!("disk/{name}"), bytes));
                            }
                        }
                    }
                }
            }
        }
        let mut refs: Vec<(&str, &[u8])> = Vec::with_capacity(owned.len() + extra_entries.len());
        for (k, v) in &owned {
            refs.push((k.as_str(), v.as_slice()));
        }
        for &(k, v) in extra_entries {
            refs.push((k, v));
        }
        build_zip_archive(&refs)
    }
}

static GLOBAL_DEV_BUS: OnceLock<DevTelemetryBus> = OnceLock::new();

pub fn dev_telemetry() -> &'static DevTelemetryBus {
    GLOBAL_DEV_BUS.get_or_init(|| {
        let is_dev = cfg!(feature = "dev-telemetry")
            || std::env::var("QLINK_CHANNEL")
                .ok()
                .is_some_and(|v| v.eq_ignore_ascii_case("dev"));
        DevTelemetryBus::new(
            std::env::consts::OS,
            if is_dev {
                RedactMode::DevKeepNetwork
            } else {
                RedactMode::ProdStrict
            },
        )
    })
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

    #[test]
    fn dev_telemetry_bus_persists_redacts_bookmarks_and_deflates_zip() {
        let tmp = std::env::temp_dir().join(format!(
            "qlink-dev-bus-test-{}",
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap_or_default()
                .as_nanos()
        ));
        let bus = DevTelemetryBus::new("win-desktop", RedactMode::DevKeepNetwork);
        bus.configure_disk(&tmp, "dev-test", "win-desktop", true).unwrap();
        let s1 = bus.emit(
            "ERROR",
            "IDLE",
            "auth.login",
            "POST /api/auth/login",
            "err",
            120,
            "t-1",
            "",
            r#"{"password":"MySecret123","peer":"8.156.41.13:443","http_status":401}"#,
        );
        let s2 = bus.mark_anomaly("画面卡顿一下", "CONNECTED", "sess-42");
        assert!(s2 > s1);
        let polled = bus.poll_since_json(0, 50);
        assert!(polled.contains("\"error_count\":1"));
        assert!(polled.contains("\"mark_count\":1"));
        assert!(polled.contains("AUTH_REJECTED"));
        assert!(polled.contains("USER_BOOKMARK"));
        assert!(polled.contains("8.156.41.13:443"), "DevKeepNetwork keeps IP for P2P debug");
        assert!(!polled.contains("MySecret123"), "passwords MUST always be redacted");

        let big_json = "{\"rtt_ms\":12.5,\"fps\":60,\"codec\":\"HEVC\"}\n".repeat(400);
        let zip = bus.export_zip_bytes(false, &[("big.jsonl", big_json.as_bytes())]);
        assert_eq!(&zip[0..4], b"PK\x03\x04");
        assert!(zip.len() < big_json.len() / 4, "Deflate ZIP must achieve strong compression");
        let _ = std::fs::remove_dir_all(&tmp);
    }
}
