//! Zero-overhead `[Phase A]` IETF `qlog` (`draft-ietf-quic-qlog-main-schema`, JSON-SEQ `.sqlog`)
//! transport telemetry sampler.
//!
//! - Reads `QLINK_QLOG_DIR` in real time (no `OnceLock` cache) on each `spawn_qlog_sampler` call.
//! - When unset or empty, returns `None` immediately with zero file I/O, zero allocations, and
//!   zero background tasks.
//! - Only emits QUIC transport recovery metadata (`rtt`, `min_rtt`, `cwnd`, `lost_packets`,
//!   `sent_packets`, `ack_profile`) — NEVER keys, credentials, or plaintext media payloads.

use crate::identity::{ack_profile_label, AckPathProfile};
use serde_json::json;
use std::fs::{File, OpenOptions};
use std::io::{BufWriter, ErrorKind, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

const QLOG_SAMPLE_INTERVAL: Duration = Duration::from_millis(50);
const QLOG_DROP_FLUSH_TIMEOUT: Duration = Duration::from_millis(500);
const JSON_SEQ_RS: u8 = 0x1E;

static FILE_SEQ: AtomicU64 = AtomicU64::new(0);

/// Whitelist-sanitizes a filename component to ASCII `[A-Za-z0-9_-]` with bounded length.
pub fn sanitize_qlog_component(input: &str, max_len: usize) -> String {
    let cap = max_len.max(1);
    let sanitized: String = input
        .trim()
        .chars()
        .take(cap)
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '_' || c == '-' {
                c
            } else {
                '_'
            }
        })
        .collect();
    if sanitized.is_empty() {
        "unknown".to_string()
    } else {
        sanitized
    }
}

/// Returns `Some(PathBuf)` when `QLINK_QLOG_DIR` is currently set and non-empty (no `OnceLock`).
fn qlog_dir_from_env() -> Option<PathBuf> {
    let raw = std::env::var_os("QLINK_QLOG_DIR")?;
    let s = raw.to_string_lossy();
    let trimmed = s.trim();
    if trimmed.is_empty() {
        None
    } else {
        Some(PathBuf::from(trimmed))
    }
}

fn create_unique_sqlog_file(dir: &Path, role: &str, session_id: &str, unix_ms: u128) -> std::io::Result<(PathBuf, File)> {
    let safe_role = sanitize_qlog_component(role, 32);
    let safe_sid = sanitize_qlog_component(session_id, 64);
    let base_name = format!("qlink_{safe_role}_{safe_sid}_{unix_ms}.sqlog");
    let primary_path = dir.join(&base_name);
    match OpenOptions::new().write(true).create_new(true).open(&primary_path) {
        Ok(f) => return Ok((primary_path, f)),
        Err(e) if e.kind() == ErrorKind::AlreadyExists => {}
        Err(e) => return Err(e),
    }
    let seq = FILE_SEQ.fetch_add(1, Ordering::Relaxed);
    let disambiguated = dir.join(format!("qlink_{safe_role}_{safe_sid}_{unix_ms}_{seq}.sqlog"));
    let f = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&disambiguated)?;
    Ok((disambiguated, f))
}

#[derive(Clone, Copy, PartialEq)]
struct SampleSnapshot {
    rtt_ms: f64,
    min_rtt_ms: f64,
    cwnd: u64,
    lost_packets: u64,
    sent_packets: u64,
    congestion_events: u64,
    current_mtu: u16,
}

impl SampleSnapshot {
    fn capture(conn: &quinn::Connection) -> Self {
        let stats = conn.stats();
        let rtt_ms = conn.rtt().as_secs_f64() * 1000.0;
        let min_rtt_ms = stats.path.min_rtt.as_secs_f64() * 1000.0;
        Self {
            rtt_ms,
            min_rtt_ms,
            cwnd: stats.path.cwnd,
            lost_packets: stats.path.lost_packets,
            sent_packets: stats.path.sent_packets,
            congestion_events: stats.path.congestion_events,
            current_mtu: stats.path.current_mtu,
        }
    }
}

fn write_json_seq_record<W: Write>(writer: &mut W, value: &serde_json::Value) -> std::io::Result<()> {
    writer.write_all(&[JSON_SEQ_RS])?;
    serde_json::to_writer(&mut *writer, value)
        .map_err(|e| std::io::Error::new(ErrorKind::Other, e))?;
    writer.write_all(b"\n")
}

/// RAII handle that keeps the `.sqlog` background sampler alive for the lifetime of a QUIC
/// connection and guarantees a final sample + `BufWriter::flush()` on `Drop`.
pub struct QlogSamplerHandle {
    path: PathBuf,
    stop: Arc<(Mutex<bool>, Condvar)>,
    done: Arc<(Mutex<bool>, Condvar)>,
    join: Option<std::thread::JoinHandle<()>>,
}

impl QlogSamplerHandle {
    pub fn path(&self) -> &Path {
        &self.path
    }
}

impl Drop for QlogSamplerHandle {
    fn drop(&mut self) {
        {
            let (lock, cvar) = &*self.stop;
            let mut stopped = lock.lock().unwrap_or_else(|e| e.into_inner());
            *stopped = true;
            cvar.notify_all();
        }
        {
            let (lock, cvar) = &*self.done;
            let guard = lock.lock().unwrap_or_else(|e| e.into_inner());
            let _ = cvar.wait_timeout_while(guard, QLOG_DROP_FLUSH_TIMEOUT, |done| !*done);
        }
        if let Some(j) = self.join.take() {
            if j.is_finished() {
                let _ = j.join();
            }
        }
    }
}

/// Spawns a zero-overhead `.sqlog` sampler when `QLINK_QLOG_DIR` is set and non-empty.
/// Returns `None` immediately when unset/empty or when directory/file creation fails.
pub fn spawn_qlog_sampler(
    conn: &quinn::Connection,
    role: &str,
    session_id: &str,
    ack_profile: AckPathProfile,
) -> Option<QlogSamplerHandle> {
    let dir = qlog_dir_from_env()?;
    if let Err(e) = std::fs::create_dir_all(&dir) {
        tracing::warn!(dir = %dir.display(), error = %e, "Failed to create QLINK_QLOG_DIR; qlog disabled for session");
        return None;
    }

    let unix_ms = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis();
    let (path, file) = match create_unique_sqlog_file(&dir, role, session_id, unix_ms) {
        Ok(ok) => ok,
        Err(e) => {
            tracing::warn!(dir = %dir.display(), error = %e, "Failed to open qlog .sqlog file; qlog disabled for session");
            return None;
        }
    };

    let safe_role = sanitize_qlog_component(role, 32);
    let vantage_type = if safe_role.to_ascii_lowercase().starts_with("host")
        || safe_role.to_ascii_lowercase().starts_with("server")
    {
        "server"
    } else {
        "client"
    };
    let header = json!({
        "qlog_version": "0.4",
        "qlog_format": "JSON-SEQ",
        "title": "Qlink QUIC session",
        "trace": {
            "common_fields": {
                "protocol_type": ["QUIC"],
                "reference_time": unix_ms as f64
            },
            "vantage_point": {
                "type": vantage_type,
                "name": format!("qlink-{safe_role}")
            }
        }
    });

    let mut writer = BufWriter::with_capacity(16 * 1024, file);
    if let Err(e) = write_json_seq_record(&mut writer, &header).and_then(|_| writer.flush()) {
        tracing::warn!(path = %path.display(), error = %e, "Failed to write qlog header; qlog disabled");
        return None;
    }

    let stop = Arc::new((Mutex::new(false), Condvar::new()));
    let done = Arc::new((Mutex::new(false), Condvar::new()));
    let stop_thread = stop.clone();
    let done_thread = done.clone();
    let conn_clone = conn.clone();
    let profile_label = ack_profile_label(ack_profile);
    let path_for_thread = path.clone();

    let spawn_res = std::thread::Builder::new()
        .name("qlink-qlog".to_string())
        .spawn(move || {
            let started = Instant::now();
            let mut last_snap: Option<SampleSnapshot> = None;

            let mut emit_sample = |force: bool| {
                let snap = SampleSnapshot::capture(&conn_clone);
                if !force && last_snap == Some(snap) {
                    return;
                }
                last_snap = Some(snap);
                let elapsed_ms = started.elapsed().as_secs_f64() * 1000.0;
                let event = json!({
                    "time": elapsed_ms,
                    "name": "quic:recovery_metrics_updated",
                    "data": {
                        "smoothed_rtt": snap.rtt_ms,
                        "min_rtt": snap.min_rtt_ms,
                        "rtt_variance": 0.0,
                        "congestion_window": snap.cwnd,
                        "bytes_in_flight": 0,
                        "packets_in_flight": 0,
                        "lost_packets": snap.lost_packets,
                        "sent_packets": snap.sent_packets,
                        "congestion_events": snap.congestion_events,
                        "current_mtu": snap.current_mtu,
                        "ack_profile": profile_label
                    }
                });
                if let Err(e) = write_json_seq_record(&mut writer, &event) {
                    tracing::debug!(path = %path_for_thread.display(), error = %e, "qlog sample write failed");
                }
            };

            // Emit initial baseline sample immediately.
            emit_sample(true);

            loop {
                let should_stop = {
                    let (lock, cvar) = &*stop_thread;
                    let guard = lock.lock().unwrap_or_else(|e| e.into_inner());
                    let (guard, _) = cvar
                        .wait_timeout_while(guard, QLOG_SAMPLE_INTERVAL, |stopped| !*stopped)
                        .unwrap_or_else(|e| e.into_inner());
                    *guard
                };
                if should_stop || conn_clone.close_reason().is_some() {
                    emit_sample(true);
                    let _ = writer.flush();
                    break;
                }
                emit_sample(false);
            }

            let (lock, cvar) = &*done_thread;
            let mut finished = lock.lock().unwrap_or_else(|e| e.into_inner());
            *finished = true;
            cvar.notify_all();
        });

    match spawn_res {
        Ok(join) => Some(QlogSamplerHandle {
            path,
            stop,
            done,
            join: Some(join),
        }),
        Err(e) => {
            tracing::warn!(error = %e, "Failed to spawn qlink-qlog sampler thread");
            None
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::identity::DeviceIdentity;

    struct EnvDirGuard {
        prev: Option<std::ffi::OsString>,
    }

    impl EnvDirGuard {
        fn set(val: Option<&std::ffi::OsStr>) -> Self {
            let prev = std::env::var_os("QLINK_QLOG_DIR");
            match val {
                Some(v) => unsafe { std::env::set_var("QLINK_QLOG_DIR", v) },
                None => unsafe { std::env::remove_var("QLINK_QLOG_DIR") },
            }
            Self { prev }
        }
    }

    impl Drop for EnvDirGuard {
        fn drop(&mut self) {
            match self.prev.take() {
                Some(v) => unsafe { std::env::set_var("QLINK_QLOG_DIR", v) },
                None => unsafe { std::env::remove_var("QLINK_QLOG_DIR") },
            }
        }
    }

    fn make_temp_dir(label: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "qlink_qlog_test_{}_{}_{}",
            label,
            std::process::id(),
            FILE_SEQ.fetch_add(1, Ordering::Relaxed)
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    async fn open_loopback_pair() -> (quinn::Endpoint, quinn::Endpoint, quinn::Connection, quinn::Connection) {
        let host = DeviceIdentity::generate();
        let viewer = DeviceIdentity::generate();
        let server_cfg = host
            .quic_server_config_for_profile(
                Some(viewer.public_key_bytes()),
                AckPathProfile::WiredFullDuplexLan,
            )
            .unwrap();
        let server = quinn::Endpoint::server(server_cfg, "127.0.0.1:0".parse().unwrap()).unwrap();
        let addr = server.local_addr().unwrap();
        let client = quinn::Endpoint::client("127.0.0.1:0".parse().unwrap()).unwrap();
        let client_cfg = viewer
            .quic_client_config_for_path(
                Some(host.public_key_bytes()),
                true,
                false,
                false,
                AckPathProfile::WiredFullDuplexLan,
            )
            .unwrap();
        let (c_res, s_res) = tokio::join!(
            async { client.connect_with(client_cfg, addr, "qlink.local").unwrap().await },
            async { server.accept().await.unwrap().await }
        );
        (server, client, s_res.unwrap(), c_res.unwrap())
    }

    #[test]
    fn sanitize_component_enforces_whitelist() {
        assert_eq!(
            sanitize_qlog_component("../../evil:session/id?x=1", 64),
            "______evil_session_id_x_1"
        );
        assert_eq!(sanitize_qlog_component("   ", 64), "unknown");
        assert_eq!(sanitize_qlog_component("host-lan_01", 32), "host-lan_01");
        assert_eq!(sanitize_qlog_component(&"a".repeat(100), 16).len(), 16);
    }

    #[tokio::test]
    async fn qlog_unset_returns_none_with_zero_files() {
        let _lock = crate::ENV_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let _guard = EnvDirGuard::set(None);

        let (server, client, s_conn, c_conn) = open_loopback_pair().await;
        assert!(spawn_qlog_sampler(&s_conn, "host", "sess-unset", AckPathProfile::WiredFullDuplexLan).is_none());
        assert!(spawn_qlog_sampler(&c_conn, "viewer", "sess-unset", AckPathProfile::DirectLowLatency).is_none());

        // Empty string also yields None with zero overhead.
        let _empty_guard = EnvDirGuard::set(Some(std::ffi::OsStr::new("   ")));
        assert!(spawn_qlog_sampler(&s_conn, "host", "sess-empty", AckPathProfile::WiredFullDuplexLan).is_none());

        server.close(0u32.into(), b"done");
        client.close(0u32.into(), b"done");
    }

    #[tokio::test]
    async fn qlog_writes_valid_json_seq_sqlog_and_flushes_on_drop() {
        let _lock = crate::ENV_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let dir = make_temp_dir("loopback");
        let _guard = EnvDirGuard::set(Some(dir.as_os_str()));

        let (server, client, s_conn, c_conn) = open_loopback_pair().await;
        let host_handle = spawn_qlog_sampler(
            &s_conn,
            "host/lan",
            "../../bad:sess?id=42",
            AckPathProfile::WiredFullDuplexLan,
        )
        .expect("host qlog handle must spawn when QLINK_QLOG_DIR is set");
        let viewer_handle = spawn_qlog_sampler(
            &c_conn,
            "viewer",
            "sess-ok-42",
            AckPathProfile::HalfDuplexWirelessOrCellular,
        )
        .expect("viewer qlog handle must spawn");

        let host_path = host_handle.path().to_path_buf();
        let viewer_path = viewer_handle.path().to_path_buf();

        let host_file_name = host_path.file_name().unwrap().to_string_lossy().to_string();
        assert!(
            host_file_name.starts_with("qlink_host_lan_______bad_sess_id_42_"),
            "unexpected sanitized filename: {host_file_name}"
        );
        assert!(host_file_name.ends_with(".sqlog"));
        assert_eq!(host_path.parent().unwrap(), dir.as_path());

        // Exchange QUIC stream traffic across >=60ms so multiple 50ms sampler ticks fire.
        let (tx_res, rx_res) = tokio::join!(
            async {
                let (mut s, _) = c_conn.open_bi().await.unwrap();
                s.write_all(b"qlog-ping").await.unwrap();
                s.finish().unwrap();
            },
            async {
                let (_, mut r) = s_conn.accept_bi().await.unwrap();
                r.read_to_end(64).await.unwrap()
            }
        );
        let _ = tx_res;
        assert_eq!(rx_res, b"qlog-ping");
        tokio::time::sleep(Duration::from_millis(75)).await;

        // Drop handles synchronously to verify flush & clean shutdown without truncation.
        drop(host_handle);
        drop(viewer_handle);

        for (p, expected_profile, expected_vantage) in [
            (&host_path, "WiredFullDuplexLan", "server"),
            (&viewer_path, "HalfDuplexWirelessOrCellular", "client"),
        ] {
            let raw = std::fs::read_to_string(p).expect("read .sqlog file");
            assert!(raw.starts_with('\x1e'), "must start with RS 0x1E: {}", p.display());
            let records: Vec<&str> = raw
                .split('\x1e')
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .collect();
            assert!(
                records.len() >= 2,
                "expected header + >=1 recovery event, got {} in {}",
                records.len(),
                p.display()
            );

            let header: serde_json::Value =
                serde_json::from_str(records[0]).expect("valid header JSON");
            assert_eq!(header["qlog_version"], "0.4");
            assert_eq!(header["qlog_format"], "JSON-SEQ");
            assert_eq!(header["trace"]["vantage_point"]["type"], expected_vantage);

            let mut saw_recovery = false;
            for rec in &records[1..] {
                let val: serde_json::Value =
                    serde_json::from_str(rec).expect("every JSON-SEQ event must parse cleanly");
                if val["name"] == "quic:recovery_metrics_updated" {
                    saw_recovery = true;
                    let data = &val["data"];
                    assert!(data["smoothed_rtt"].is_f64());
                    assert!(data["min_rtt"].is_f64());
                    assert!(data["rtt_variance"].is_f64());
                    assert!(data["congestion_window"].is_u64());
                    assert!(data["bytes_in_flight"].is_u64());
                    assert!(data["packets_in_flight"].is_u64());
                    assert!(data["lost_packets"].is_u64());
                    assert!(data["sent_packets"].is_u64());
                    assert_eq!(data["ack_profile"], expected_profile);
                }
            }
            assert!(saw_recovery, "missing quic:recovery_metrics_updated event");
        }

        server.close(0u32.into(), b"done");
        client.close(0u32.into(), b"done");
        let _ = std::fs::remove_dir_all(&dir);
    }
}
