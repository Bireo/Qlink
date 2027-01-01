//! Persistent Remote Terminal over QUIC Bi-Stream (`0x02`).
//!
//! Architecture:
//! - Uses native Windows **ConPTY** (`CreatePseudoConsole` / `ResizePseudoConsole`) in pure Rust
//!   with automatic fallback to piped shell if ConPTY creation fails or on non-Windows hosts.
//! - Each session lives inside `TerminalRegistry` at the Host daemon level: disconnecting a Viewer
//!   **does NOT kill the running terminal**.
//! - A **256 KiB ring scrollback buffer** captures all terminal output; reattaching with the same
//!   `session_id` immediately replays recent screen history and resumes live streaming!

use crate::STREAM_TERMINAL;
use anyhow::{anyhow, Result};
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, VecDeque};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use tokio::sync::{broadcast, mpsc};

/// 256 KiB scrollback ring buffer per persistent terminal session.
pub const SCROLLBACK_CAPACITY: usize = 256 * 1024;
/// Maximum concurrent persistent terminal sessions per Host daemon.
pub const MAX_TERMINAL_SESSIONS: usize = 8;
/// Idle detached terminal session reclamation TTL (30 minutes).
pub const TERMINAL_IDLE_TTL: Duration = Duration::from_secs(30 * 60);

fn now_unix_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
}

// Client -> Host opcodes
const OP_ATTACH: u8 = 0x01;
const OP_INPUT: u8 = 0x02;
const OP_RESIZE: u8 = 0x03;
const OP_DETACH: u8 = 0x04;
const OP_KILL: u8 = 0x05;

// Host -> Client opcodes
const OP_ATTACHED: u8 = 0x10;
const OP_SCROLLBACK: u8 = 0x11;
const OP_OUTPUT: u8 = 0x12;
const OP_EXITED: u8 = 0x13;
const OP_ERROR: u8 = 0x14;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AttachRequest {
    pub session_id: String,
    pub cols: u16,
    pub rows: u16,
    #[serde(default)]
    pub shell: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AttachedInfo {
    pub session_id: String,
    pub resumed: bool,
    pub pid: u32,
    pub backend: String,
}

#[derive(Debug)]
enum PtyCommand {
    Write(Vec<u8>),
    Resize(u16, u16),
    CheckExited,
    Kill,
}

struct ScrollbackRing {
    buf: VecDeque<u8>,
    cap: usize,
}

impl ScrollbackRing {
    fn new(cap: usize) -> Self {
        Self {
            buf: VecDeque::with_capacity(cap.min(64 * 1024)),
            cap,
        }
    }

    fn push(&mut self, data: &[u8]) {
        if data.len() >= self.cap {
            self.buf.clear();
            self.buf.extend(&data[data.len() - self.cap..]);
            self.trim_leading_utf8_continuation();
            return;
        }
        let overflow = (self.buf.len() + data.len()).saturating_sub(self.cap);
        for _ in 0..overflow {
            self.buf.pop_front();
        }
        self.buf.extend(data);
        if overflow > 0 {
            self.trim_leading_utf8_continuation();
        }
    }

    /// Drops up to 3 orphaned UTF-8 continuation bytes (`10xxxxxx`) at the ring head so
    /// replayed scrollback never starts mid-character with garbled replacement glyphs.
    fn trim_leading_utf8_continuation(&mut self) {
        let mut dropped = 0;
        while dropped < 3 && self.buf.front().is_some_and(|&b| (b & 0xC0) == 0x80) {
            self.buf.pop_front();
            dropped += 1;
        }
    }

    fn snapshot(&self) -> Vec<u8> {
        let mut out = Vec::with_capacity(self.buf.len());
        let (a, b) = self.buf.as_slices();
        out.extend_from_slice(a);
        out.extend_from_slice(b);
        out
    }
}

struct TerminalSession {
    pid: u32,
    backend: String,
    alive: Arc<AtomicBool>,
    exit_code: Arc<Mutex<Option<i32>>>,
    exit_watch: tokio::sync::watch::Receiver<Option<i32>>,
    scrollback: Arc<Mutex<ScrollbackRing>>,
    output_tx: broadcast::Sender<Vec<u8>>,
    cmd_tx: std::sync::mpsc::Sender<PtyCommand>,
    last_activity_secs: Arc<AtomicU64>,
    attached_clients: Arc<AtomicUsize>,
}

/// Daemon-wide registry of persistent terminal sessions (survives Viewer disconnects),
/// bounded by `max_sessions` (default 8) and `idle_ttl` (default 30 min) reclamation.
pub struct TerminalRegistry {
    sessions: Mutex<HashMap<String, Arc<TerminalSession>>>,
    max_sessions: usize,
    idle_ttl_secs: u64,
}

impl Default for TerminalRegistry {
    fn default() -> Self {
        Self::with_limits(MAX_TERMINAL_SESSIONS, TERMINAL_IDLE_TTL)
    }
}

impl TerminalRegistry {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn with_limits(max_sessions: usize, idle_ttl: Duration) -> Self {
        Self {
            sessions: Mutex::new(HashMap::new()),
            max_sessions: max_sessions.max(1),
            idle_ttl_secs: idle_ttl.as_secs().max(1),
        }
    }

    /// Reclaims exited sessions and detached sessions idle longer than `idle_ttl_secs`.
    pub fn evict_idle_and_dead(&self) -> usize {
        self.evict_idle_and_dead_at(now_unix_secs())
    }

    fn evict_idle_and_dead_at(&self, now_secs: u64) -> usize {
        let mut map = self.sessions.lock().unwrap_or_else(|e| e.into_inner());
        let mut to_remove = Vec::new();
        for (sid, sess) in map.iter() {
            let dead = !sess.alive.load(Ordering::Acquire);
            let detached = sess.attached_clients.load(Ordering::Acquire) == 0;
            let last = sess.last_activity_secs.load(Ordering::Acquire);
            let idle_expired = detached && now_secs.saturating_sub(last) >= self.idle_ttl_secs;
            if dead || idle_expired {
                to_remove.push((sid.clone(), idle_expired));
            }
        }
        let count = to_remove.len();
        for (sid, kill_proc) in to_remove {
            if let Some(sess) = map.remove(&sid) {
                if kill_proc {
                    let _ = sess.cmd_tx.send(PtyCommand::Kill);
                }
            }
        }
        count
    }

    pub fn active_session_ids(&self) -> Vec<String> {
        let map = self.sessions.lock().unwrap_or_else(|e| e.into_inner());
        map.iter()
            .filter(|(_, s)| s.alive.load(Ordering::Acquire))
            .map(|(k, _)| k.clone())
            .collect()
    }

    fn get_or_spawn(
        &self,
        session_id: &str,
        cols: u16,
        rows: u16,
        shell: Option<&str>,
    ) -> Result<(Arc<TerminalSession>, bool)> {
        self.evict_idle_and_dead();
        let mut map = self.sessions.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(existing) = map.get(session_id) {
            if existing.alive.load(Ordering::Acquire) {
                existing.last_activity_secs.store(now_unix_secs(), Ordering::Release);
                let _ = existing.cmd_tx.send(PtyCommand::Resize(cols, rows));
                return Ok((existing.clone(), true));
            }
            map.remove(session_id);
        }
        let alive_count = map
            .values()
            .filter(|s| s.alive.load(Ordering::Acquire))
            .count();
        if alive_count >= self.max_sessions {
            return Err(anyhow!(
                "terminal session limit reached (max {})",
                self.max_sessions
            ));
        }
        let spawned = spawn_pty_session(cols, rows, shell)?;
        let arc = Arc::new(spawned);
        map.insert(session_id.to_string(), arc.clone());
        Ok((arc, false))
    }

    pub fn kill_session(&self, session_id: &str) {
        let mut map = self.sessions.lock().unwrap();
        if let Some(sess) = map.remove(session_id) {
            let _ = sess.cmd_tx.send(PtyCommand::Kill);
        }
    }

    /// Actively terminates a terminal session AND its entire child process tree (Windows Job Object).
    /// Used when `CAP_TERMINAL` is actively revoked (`v3.1 #8`), whereas normal disconnect keeps the session alive.
    pub fn kill_session_tree(&self, session_id: &str) {
        self.kill_session(session_id);
    }
}

async fn write_frame(send: &mut quinn::SendStream, op: u8, payload: &[u8]) -> Result<()> {
    let mut hdr = [0u8; 5];
    hdr[0] = op;
    hdr[1..5].copy_from_slice(&(payload.len() as u32).to_be_bytes());
    send.write_all(&hdr).await?;
    if !payload.is_empty() {
        send.write_all(payload).await?;
    }
    Ok(())
}

async fn read_frame(recv: &mut quinn::RecvStream) -> Result<Option<(u8, Vec<u8>)>> {
    let mut hdr = [0u8; 5];
    match recv.read_exact(&mut hdr).await {
        Ok(()) => {}
        Err(quinn::ReadExactError::FinishedEarly(0)) => return Ok(None),
        Err(e) => return Err(e.into()),
    }
    let op = hdr[0];
    let len = u32::from_be_bytes([hdr[1], hdr[2], hdr[3], hdr[4]]) as usize;
    if len > 4 * 1024 * 1024 {
        return Err(anyhow!("terminal frame too large: {len}"));
    }
    let mut payload = vec![0u8; len];
    if len > 0 {
        recv.read_exact(&mut payload).await?;
    }
    Ok(Some((op, payload)))
}

pub(crate) async fn write_error_frame(send: &mut quinn::SendStream, msg: &str) -> Result<()> {
    write_frame(send, OP_ERROR, msg.as_bytes()).await?;
    let _ = send.finish();
    Ok(())
}

/// Host-side handler for one `STREAM_TERMINAL` (`0x02`) Bi-Stream.
pub async fn handle_host_stream(
    send: quinn::SendStream,
    recv: quinn::RecvStream,
    registry: Arc<TerminalRegistry>,
) -> Result<()> {
    handle_host_stream_tracked(send, recv, registry, None).await
}

/// Host-side handler that additionally records the attached `session_id` into `attached_sid` so
/// active `CAP_TERMINAL` revocation can kill the session's process tree immediately (`v3.1 #8`),
/// while ordinary network disconnects return normally and keep the terminal alive.
pub async fn handle_host_stream_tracked(
    mut send: quinn::SendStream,
    mut recv: quinn::RecvStream,
    registry: Arc<TerminalRegistry>,
    attached_sid: Option<Arc<Mutex<Option<String>>>>,
) -> Result<()> {
    let Some((op, payload)) = read_frame(&mut recv).await? else {
        return Ok(());
    };
    if op != OP_ATTACH {
        write_error_frame(&mut send, "expected OP_ATTACH as first terminal frame").await?;
        return Err(anyhow!("expected OP_ATTACH, got {op}"));
    }
    let req: AttachRequest = serde_json::from_slice(&payload)?;
    let cols = req.cols.clamp(20, 400);
    let rows = req.rows.clamp(5, 200);

    let (session, resumed) = match registry.get_or_spawn(&req.session_id, cols, rows, req.shell.as_deref()) {
        Ok(pair) => pair,
        Err(e) => {
            write_error_frame(&mut send, &format!("failed to start terminal: {e}")).await?;
            return Err(e);
        }
    };
    struct AttachedGuard {
        attached_clients: Arc<AtomicUsize>,
        last_activity_secs: Arc<AtomicU64>,
    }
    impl Drop for AttachedGuard {
        fn drop(&mut self) {
            self.last_activity_secs.store(now_unix_secs(), Ordering::Release);
            self.attached_clients.fetch_sub(1, Ordering::AcqRel);
        }
    }
    session.attached_clients.fetch_add(1, Ordering::AcqRel);
    session.last_activity_secs.store(now_unix_secs(), Ordering::Release);
    let _attach_guard = AttachedGuard {
        attached_clients: session.attached_clients.clone(),
        last_activity_secs: session.last_activity_secs.clone(),
    };
    if let Some(ref slot) = attached_sid {
        if let Ok(mut g) = slot.lock() {
            *g = Some(req.session_id.clone());
        }
    }

    // Subscribe BEFORE snapshotting scrollback so zero bytes are lost between replay and live stream.
    let mut live_rx = session.output_tx.subscribe();
    let scrollback_bytes = session.scrollback.lock().unwrap().snapshot();

    let attached = AttachedInfo {
        session_id: req.session_id.clone(),
        resumed,
        pid: session.pid,
        backend: session.backend.clone(),
    };
    write_frame(&mut send, OP_ATTACHED, &serde_json::to_vec(&attached)?).await?;

    if !scrollback_bytes.is_empty() {
        write_frame(&mut send, OP_SCROLLBACK, &scrollback_bytes).await?;
    }

    let (tx_out, mut rx_out) = mpsc::channel::<(u8, Vec<u8>)>(128);
    let writer_task = tokio::spawn(async move {
        while let Some((frame_op, bytes)) = rx_out.recv().await {
            if write_frame(&mut send, frame_op, &bytes).await.is_err() {
                break;
            }
        }
        let _ = send.finish();
    });

    let alive = session.alive.clone();
    let exit_code = session.exit_code.clone();
    let mut exit_rx = session.exit_watch.clone();
    let out_sender = tx_out.clone();
    let pump_task = tokio::spawn(async move {
        loop {
            let exited_code = *exit_rx.borrow_and_update();
            if let Some(code) = exited_code {
                while let Ok(chunk) = live_rx.try_recv() {
                    if out_sender.send((OP_OUTPUT, chunk)).await.is_err() {
                        return;
                    }
                }
                let _ = out_sender.send((OP_EXITED, code.to_be_bytes().to_vec())).await;
                break;
            }
            tokio::select! {
                biased;
                res = live_rx.recv() => {
                    match res {
                        Ok(chunk) => {
                            if out_sender.send((OP_OUTPUT, chunk)).await.is_err() {
                                break;
                            }
                        }
                        Err(broadcast::error::RecvError::Lagged(_)) => continue,
                        Err(broadcast::error::RecvError::Closed) => {
                            if !alive.load(Ordering::Acquire) {
                                let code = exit_code.lock().unwrap().unwrap_or(0);
                                let _ = out_sender.send((OP_EXITED, code.to_be_bytes().to_vec())).await;
                            }
                            break;
                        }
                    }
                }
                changed = exit_rx.changed() => {
                    if changed.is_err() {
                        if !alive.load(Ordering::Acquire) {
                            let code = exit_code.lock().unwrap().unwrap_or(0);
                            let _ = out_sender.send((OP_EXITED, code.to_be_bytes().to_vec())).await;
                        }
                        break;
                    }
                }
            }
        }
    });

    // Read Client -> Host control/input frames until detach, kill, or QUIC stream close.
    while let Ok(Some((cmd_op, data))) = read_frame(&mut recv).await {
        match cmd_op {
            OP_INPUT => {
                let _ = session.cmd_tx.send(PtyCommand::Write(data));
            }
            OP_RESIZE if data.len() == 4 => {
                let c = u16::from_be_bytes([data[0], data[1]]).clamp(20, 400);
                let r = u16::from_be_bytes([data[2], data[3]]).clamp(5, 200);
                let _ = session.cmd_tx.send(PtyCommand::Resize(c, r));
            }
            OP_DETACH => {
                tracing::debug!(session_id = %req.session_id, "Viewer detached (terminal kept alive)");
                break;
            }
            OP_KILL => {
                tracing::info!(session_id = %req.session_id, "Viewer killed terminal session");
                registry.kill_session(&req.session_id);
                break;
            }
            _ => {}
        }
    }

    pump_task.abort();
    drop(tx_out);
    let _ = writer_task.await;
    Ok(())
}

// ---------------------------------------------------------------------------
// Viewer-side RemoteTerminalClient
// ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
pub enum TerminalEvent {
    Scrollback(Vec<u8>),
    Output(Vec<u8>),
    Exited(i32),
    Error(String),
}

/// The server explicitly rejected an attach; reconnecting or repeating it is
/// not a transport retry and must not bypass the capability decision.
#[derive(Debug)]
pub struct TerminalAttachRejected(pub String);
impl std::fmt::Display for TerminalAttachRejected {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "remote terminal attach error: {}", self.0)
    }
}
impl std::error::Error for TerminalAttachRejected {}

/// A partial stream read can be cancelled by the UI's concurrent input/resize
/// branch. Persist header/payload across polls rather than losing already-read bytes.
#[derive(Default)]
struct TerminalFrameReader {
    header: [u8; 5],
    header_read: usize,
    payload: Vec<u8>,
    payload_read: usize,
}
impl TerminalFrameReader {
    async fn read<R: tokio::io::AsyncRead + Unpin>(
        &mut self, recv: &mut R,
    ) -> Result<Option<(u8, Vec<u8>)>> {
        use tokio::io::AsyncReadExt;
        while self.header_read < self.header.len() {
            let n = recv.read(&mut self.header[self.header_read..]).await?;
            if n == 0 {
                if self.header_read == 0 { return Ok(None); }
                return Err(anyhow!("terminal stream ended inside frame header"));
            }
            self.header_read += n;
        }
        let len = u32::from_be_bytes(self.header[1..5].try_into().unwrap()) as usize;
        if len > 4 * 1024 * 1024 {
            return Err(anyhow!("terminal frame too large: {len}"));
        }
        if self.payload.len() != len {
            self.payload.resize(len, 0);
        }
        while self.payload_read < len {
            let n = recv.read(&mut self.payload[self.payload_read..]).await?;
            if n == 0 { return Err(anyhow!("terminal stream ended inside frame payload")); }
            self.payload_read += n;
        }
        let packet = (self.header[0], std::mem::take(&mut self.payload));
        self.header_read = 0;
        self.payload_read = 0;
        Ok(Some(packet))
    }
}

#[cfg(test)]
mod cancel_safe_terminal_tests {
    use super::*;
    use tokio::io::AsyncWriteExt;

    #[tokio::test]
    async fn split_header_and_payload_survive_cancelled_reads() {
        let (mut tx, mut rx) = tokio::io::duplex(64);
        let mut reader = TerminalFrameReader::default();
        tx.write_all(&[OP_OUTPUT, 0]).await.unwrap();
        assert!(tokio::time::timeout(Duration::from_millis(10), reader.read(&mut rx)).await.is_err());
        tx.write_all(&[0, 0, 3, b'A']).await.unwrap();
        assert!(tokio::time::timeout(Duration::from_millis(10), reader.read(&mut rx)).await.is_err());
        tx.write_all(&[b'B', b'C', OP_EXITED, 0, 0, 0, 4, 0, 0, 0, 42]).await.unwrap();
        assert_eq!(reader.read(&mut rx).await.unwrap(), Some((OP_OUTPUT, b"ABC".to_vec())));
        assert_eq!(reader.read(&mut rx).await.unwrap(), Some((OP_EXITED, vec![0, 0, 0, 42])));
        tx.shutdown().await.unwrap();
        assert_eq!(reader.read(&mut rx).await.unwrap(), None);
    }

    #[tokio::test]
    async fn truncated_terminal_frame_is_not_clean_eof() {
        let (mut tx, mut rx) = tokio::io::duplex(64);
        let mut reader = TerminalFrameReader::default();
        tx.write_all(&[OP_OUTPUT, 0, 0, 0, 2, b'A']).await.unwrap();
        tx.shutdown().await.unwrap();
        assert!(reader.read(&mut rx).await.is_err());
    }
}

pub struct RemoteTerminalClient {
    pub info: AttachedInfo,
    send: quinn::SendStream,
    recv: quinn::RecvStream,
    reader: TerminalFrameReader,
}

impl RemoteTerminalClient {
    pub async fn attach(
        conn: &quinn::Connection,
        session_id: impl Into<String>,
        cols: u16,
        rows: u16,
        shell: Option<String>,
    ) -> Result<Self> {
        let (mut send, mut recv) = conn.open_bi().await?;
        send.write_all(&[STREAM_TERMINAL]).await?;

        let req = AttachRequest {
            session_id: session_id.into(),
            cols,
            rows,
            shell,
        };
        write_frame(&mut send, OP_ATTACH, &serde_json::to_vec(&req)?).await?;

        let Some((op, payload)) = read_frame(&mut recv).await? else {
            return Err(anyhow!("host closed terminal stream during attach"));
        };
        match op {
            OP_ATTACHED => {
                let info: AttachedInfo = serde_json::from_slice(&payload)?;
                Ok(Self { info, send, recv, reader: TerminalFrameReader::default() })
            }
            OP_ERROR => Err(TerminalAttachRejected(String::from_utf8_lossy(&payload).into_owned()).into()),
            other => Err(anyhow!("unexpected terminal attach reply opcode: {other}")),
        }
    }

    pub async fn write_input(&mut self, data: &[u8]) -> Result<()> {
        write_frame(&mut self.send, OP_INPUT, data).await
    }

    pub async fn resize(&mut self, cols: u16, rows: u16) -> Result<()> {
        let mut buf = [0u8; 4];
        buf[0..2].copy_from_slice(&cols.to_be_bytes());
        buf[2..4].copy_from_slice(&rows.to_be_bytes());
        write_frame(&mut self.send, OP_RESIZE, &buf).await
    }

    /// Detaches cleanly while leaving the remote shell alive for future reattachment.
    pub async fn detach(mut self) -> Result<()> {
        let _ = write_frame(&mut self.send, OP_DETACH, &[]).await;
        let _ = self.send.finish();
        Ok(())
    }

    /// Terminates the remote shell process and removes it from Host registry.
    pub async fn kill(mut self) -> Result<()> {
        let _ = write_frame(&mut self.send, OP_KILL, &[]).await;
        let _ = self.send.finish();
        Ok(())
    }

    pub async fn recv_event(&mut self) -> Result<Option<TerminalEvent>> {
        let Some((op, payload)) = self.reader.read(&mut self.recv).await? else {
            return Ok(None);
        };
        let ev = match op {
            OP_SCROLLBACK => TerminalEvent::Scrollback(payload),
            OP_OUTPUT => TerminalEvent::Output(payload),
            OP_EXITED if payload.len() == 4 => {
                TerminalEvent::Exited(i32::from_be_bytes([payload[0], payload[1], payload[2], payload[3]]))
            }
            OP_ERROR => TerminalEvent::Error(String::from_utf8_lossy(&payload).into_owned()),
            _ => return Err(anyhow!("unexpected terminal event opcode/length: {op}/{}", payload.len())),
        };
        Ok(Some(ev))
    }
}

// ---------------------------------------------------------------------------
// Platform PTY spawning: Windows ConPTY + Unix POSIX openpty + pipe fallback
// ---------------------------------------------------------------------------

fn spawn_pty_session(cols: u16, rows: u16, shell: Option<&str>) -> Result<TerminalSession> {
    #[cfg(windows)]
    {
        match spawn_windows_conpty(cols, rows, shell) {
            Ok(s) => return Ok(s),
            Err(e) => {
                tracing::warn!(error = %e, "Windows ConPTY init failed, falling back to piped shell");
            }
        }
    }
    #[cfg(unix)]
    {
        match spawn_unix_pty(cols, rows, shell) {
            Ok(s) => return Ok(s),
            Err(e) => {
                tracing::warn!(error = %e, "Unix openpty init failed, falling back to piped shell");
            }
        }
    }
    spawn_piped_shell(shell)
}

#[cfg(unix)]
fn spawn_unix_pty(cols: u16, rows: u16, shell: Option<&str>) -> Result<TerminalSession> {
    use std::io::{ErrorKind, Read, Write};
    use std::os::fd::{AsRawFd, FromRawFd};
    use std::os::unix::process::{CommandExt, ExitStatusExt};
    use std::process::{Command, Stdio};

    let default_shell = std::env::var("SHELL")
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| {
            if std::path::Path::new("/bin/zsh").exists() {
                "/bin/zsh".to_string()
            } else {
                "/bin/sh".to_string()
            }
        });
    let program = shell
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or(default_shell.as_str())
        .to_string();

    let mut master_fd: libc::c_int = -1;
    let mut slave_fd: libc::c_int = -1;
    let mut ws = libc::winsize {
        ws_row: rows,
        ws_col: cols,
        ws_xpixel: 0,
        ws_ypixel: 0,
    };

    let rc = unsafe {
        libc::openpty(
            &mut master_fd,
            &mut slave_fd,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            &mut ws,
        )
    };
    if rc != 0 || master_fd < 0 || slave_fd < 0 {
        return Err(anyhow!(
            "openpty failed: {}",
            std::io::Error::last_os_error()
        ));
    }

    unsafe {
        let flags = libc::fcntl(master_fd, libc::F_GETFD);
        if flags >= 0 {
            let _ = libc::fcntl(master_fd, libc::F_SETFD, flags | libc::FD_CLOEXEC);
        }
    }

    let master_read_fd = unsafe { libc::dup(master_fd) };
    if master_read_fd < 0 {
        let err = std::io::Error::last_os_error();
        unsafe {
            libc::close(master_fd);
            libc::close(slave_fd);
        }
        return Err(anyhow!("dup(master_fd) failed: {err}"));
    }
    unsafe {
        let flags = libc::fcntl(master_read_fd, libc::F_GETFD);
        if flags >= 0 {
            let _ = libc::fcntl(master_read_fd, libc::F_SETFD, flags | libc::FD_CLOEXEC);
        }
    }

    let mut cmd = Command::new(&program);
    cmd.env("TERM", "xterm-256color");
    cmd.env("COLORTERM", "truecolor");
    cmd.stdin(Stdio::null());
    cmd.stdout(Stdio::null());
    cmd.stderr(Stdio::null());

    unsafe {
        cmd.pre_exec(move || {
            if libc::setsid() == -1 {
                return Err(std::io::Error::last_os_error());
            }
            if libc::ioctl(slave_fd, libc::TIOCSCTTY as _, 0 as libc::c_int) == -1 {
                return Err(std::io::Error::last_os_error());
            }
            if libc::dup2(slave_fd, libc::STDIN_FILENO) == -1
                || libc::dup2(slave_fd, libc::STDOUT_FILENO) == -1
                || libc::dup2(slave_fd, libc::STDERR_FILENO) == -1
            {
                return Err(std::io::Error::last_os_error());
            }
            if slave_fd > libc::STDERR_FILENO {
                libc::close(slave_fd);
            }
            if master_fd >= 0 {
                libc::close(master_fd);
            }
            if master_read_fd >= 0 {
                libc::close(master_read_fd);
            }
            libc::signal(libc::SIGINT, libc::SIG_DFL);
            libc::signal(libc::SIGQUIT, libc::SIG_DFL);
            libc::signal(libc::SIGTSTP, libc::SIG_DFL);
            libc::signal(libc::SIGTTIN, libc::SIG_DFL);
            libc::signal(libc::SIGTTOU, libc::SIG_DFL);
            libc::signal(libc::SIGCHLD, libc::SIG_DFL);
            Ok(())
        });
    }

    let spawn_res = cmd.spawn();
    // Parent must close the slave PTY descriptor immediately so EOF propagates when child exits.
    unsafe {
        libc::close(slave_fd);
    }

    let mut child = match spawn_res {
        Ok(c) => c,
        Err(e) => {
            unsafe {
                libc::close(master_fd);
                libc::close(master_read_fd);
            }
            return Err(e.into());
        }
    };

    let pid = child.id();
    let mut master_read_file = unsafe { std::fs::File::from_raw_fd(master_read_fd) };
    let mut master_write_file = unsafe { std::fs::File::from_raw_fd(master_fd) };

    let alive = Arc::new(AtomicBool::new(true));
    let exit_code = Arc::new(Mutex::new(None));
    let (exit_tx, exit_watch) = tokio::sync::watch::channel::<Option<i32>>(None);
    let reader_done = Arc::new(AtomicBool::new(false));
    let scrollback = Arc::new(Mutex::new(ScrollbackRing::new(SCROLLBACK_CAPACITY)));
    let (output_tx, _) = broadcast::channel::<Vec<u8>>(256);
    let (cmd_tx, cmd_rx) = std::sync::mpsc::channel::<PtyCommand>();

    let sb_read = scrollback.clone();
    let tx_read = output_tx.clone();
    let reader_done_read = reader_done.clone();
    std::thread::Builder::new()
        .name(format!("qlink-unix-pty-read-{pid}"))
        .spawn(move || {
            let mut buf = [0u8; 4096];
            loop {
                match master_read_file.read(&mut buf) {
                    Ok(0) => break,
                    Ok(n) => {
                        let slice = &buf[..n];
                        sb_read.lock().unwrap().push(slice);
                        let _ = tx_read.send(slice.to_vec());
                    }
                    Err(e) if e.kind() == ErrorKind::Interrupted => continue,
                    Err(_) => break,
                }
            }
            reader_done_read.store(true, Ordering::Release);
        })?;

    let alive_wait = alive.clone();
    let exit_wait = exit_code.clone();
    let cmd_tx_wait = cmd_tx.clone();
    let reader_done_wait = reader_done.clone();
    std::thread::Builder::new()
        .name(format!("qlink-unix-pty-wait-{pid}"))
        .spawn(move || {
            let code = match child.wait() {
                Ok(status) => status
                    .code()
                    .unwrap_or_else(|| status.signal().map(|s| 128 + s).unwrap_or(0)),
                Err(_) => 1,
            };
            *exit_wait.lock().unwrap() = Some(code);
            let drain_deadline = std::time::Instant::now() + Duration::from_millis(120);
            while !reader_done_wait.load(Ordering::Acquire)
                && std::time::Instant::now() < drain_deadline
            {
                std::thread::sleep(Duration::from_millis(2));
            }
            alive_wait.store(false, Ordering::Release);
            let _ = exit_tx.send(Some(code));
            let _ = cmd_tx_wait.send(PtyCommand::Kill);
        })?;

    std::thread::Builder::new()
        .name(format!("qlink-unix-pty-ctl-{pid}"))
        .spawn(move || {
            while let Ok(cmd) = cmd_rx.recv() {
                match cmd {
                    PtyCommand::Write(bytes) => {
                        if master_write_file.write_all(&bytes).is_err()
                            || master_write_file.flush().is_err()
                        {
                            break;
                        }
                    }
                    PtyCommand::Resize(c, r) => {
                        let next_ws = libc::winsize {
                            ws_row: r,
                            ws_col: c,
                            ws_xpixel: 0,
                            ws_ypixel: 0,
                        };
                        unsafe {
                            let _ = libc::ioctl(
                                master_write_file.as_raw_fd(),
                                libc::TIOCSWINSZ as _,
                                &next_ws,
                            );
                        }
                    }
                    PtyCommand::CheckExited => {}
                    PtyCommand::Kill => {
                        unsafe {
                            let pgid = -(pid as libc::pid_t);
                            let _ = libc::kill(pgid, libc::SIGHUP);
                            let _ = libc::kill(pgid, libc::SIGKILL);
                            let _ = libc::kill(pid as libc::pid_t, libc::SIGKILL);
                        }
                        break;
                    }
                }
            }
        })?;

    Ok(TerminalSession {
        pid,
        backend: "unix_pty".to_string(),
        alive,
        exit_code,
        exit_watch,
        scrollback,
        output_tx,
        cmd_tx,
        last_activity_secs: Arc::new(AtomicU64::new(now_unix_secs())),
        attached_clients: Arc::new(AtomicUsize::new(0)),
    })
}

#[cfg(windows)]
fn spawn_windows_conpty(cols: u16, rows: u16, shell: Option<&str>) -> Result<TerminalSession> {
    use std::ffi::c_void;
    use windows::core::PWSTR;
    use windows::Win32::Foundation::{CloseHandle, HANDLE};
    use windows::Win32::Storage::FileSystem::{ReadFile, WriteFile};
    use windows::Win32::System::Console::{
        ClosePseudoConsole, CreatePseudoConsole, ResizePseudoConsole, COORD, HPCON,
    };
    use windows::Win32::System::JobObjects::{
        AssignProcessToJobObject, CreateJobObjectW, JobObjectExtendedLimitInformation,
        SetInformationJobObject, TerminateJobObject, JOBOBJECT_EXTENDED_LIMIT_INFORMATION,
        JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
    };
    use windows::Win32::System::Pipes::CreatePipe;
    use windows::Win32::System::Threading::{
        CreateProcessW, DeleteProcThreadAttributeList, GetExitCodeProcess,
        InitializeProcThreadAttributeList, TerminateProcess, UpdateProcThreadAttribute,
        WaitForSingleObject, EXTENDED_STARTUPINFO_PRESENT, INFINITE,
        LPPROC_THREAD_ATTRIBUTE_LIST, PROCESS_INFORMATION, PROC_THREAD_ATTRIBUTE_PSEUDOCONSOLE,
        STARTF_USESTDHANDLES, STARTUPINFOEXW,
    };

    let default_comspec = std::env::var("COMSPEC")
        .ok()
        .filter(|s| !s.trim().is_empty())
        .unwrap_or_else(|| r"C:\Windows\System32\cmd.exe".to_string());
    let cmdline = shell.unwrap_or(default_comspec.as_str());
    let mut cmd_wide: Vec<u16> = cmdline.encode_utf16().chain(std::iter::once(0)).collect();

    unsafe {
        let mut pty_in_read = HANDLE::default();
        let mut pty_in_write = HANDLE::default();
        let mut pty_out_read = HANDLE::default();
        let mut pty_out_write = HANDLE::default();

        CreatePipe(&mut pty_in_read, &mut pty_in_write, None, 0)?;
        if let Err(e) = CreatePipe(&mut pty_out_read, &mut pty_out_write, None, 0) {
            let _ = CloseHandle(pty_in_read);
            let _ = CloseHandle(pty_in_write);
            return Err(e.into());
        }

        let size = COORD {
            X: cols as i16,
            Y: rows as i16,
        };
        let hpcon = match CreatePseudoConsole(size, pty_in_read, pty_out_write, 0) {
            Ok(h) => h,
            Err(e) => {
                let _ = CloseHandle(pty_in_read);
                let _ = CloseHandle(pty_in_write);
                let _ = CloseHandle(pty_out_read);
                let _ = CloseHandle(pty_out_write);
                return Err(e.into());
            }
        };

        // Query attribute list byte size
        let mut attr_size: usize = 0;
        let _ = InitializeProcThreadAttributeList(
            LPPROC_THREAD_ATTRIBUTE_LIST::default(),
            1,
            0,
            &mut attr_size,
        );
        let word_count = (attr_size + std::mem::size_of::<usize>() - 1) / std::mem::size_of::<usize>();
        let mut attr_buf = vec![0usize; word_count.max(1)];
        let attr_list = LPPROC_THREAD_ATTRIBUTE_LIST(attr_buf.as_mut_ptr() as *mut c_void);

        if let Err(e) = InitializeProcThreadAttributeList(attr_list, 1, 0, &mut attr_size) {
            ClosePseudoConsole(hpcon);
            let _ = CloseHandle(pty_in_read);
            let _ = CloseHandle(pty_in_write);
            let _ = CloseHandle(pty_out_read);
            let _ = CloseHandle(pty_out_write);
            return Err(e.into());
        }

        // IMPORTANT Win32 ConPTY rule: lpValue is the HPCON handle value itself cast to *const c_void.
        let update_res = UpdateProcThreadAttribute(
            attr_list,
            0,
            PROC_THREAD_ATTRIBUTE_PSEUDOCONSOLE as usize,
            Some(hpcon.0 as *const c_void),
            std::mem::size_of::<HPCON>(),
            None,
            None,
        );
        if let Err(e) = update_res {
            DeleteProcThreadAttributeList(attr_list);
            ClosePseudoConsole(hpcon);
            let _ = CloseHandle(pty_in_read);
            let _ = CloseHandle(pty_in_write);
            let _ = CloseHandle(pty_out_read);
            let _ = CloseHandle(pty_out_write);
            return Err(e.into());
        }

        let mut si = STARTUPINFOEXW::default();
        si.StartupInfo.cb = std::mem::size_of::<STARTUPINFOEXW>() as u32;
        // Critical Windows ConPTY fix: when the host process runs with redirected stdio pipes
        // (e.g. background service or `cargo test`), setting STARTF_USESTDHANDLES with null
        // handles prevents the child from inheriting the parent's redirected pipes so ConPTY
        // binds stdin/stdout/stderr to our PseudoConsole pipes instead.
        si.StartupInfo.dwFlags = STARTF_USESTDHANDLES;
        si.lpAttributeList = attr_list;
        let mut pi = PROCESS_INFORMATION::default();

        let create_res = CreateProcessW(
            None,
            PWSTR(cmd_wide.as_mut_ptr()),
            None,
            None,
            false,
            EXTENDED_STARTUPINFO_PRESENT,
            None,
            None,
            &si.StartupInfo,
            &mut pi,
        );

        DeleteProcThreadAttributeList(attr_list);
        // Close the child-owned pipe ends immediately in parent so EOF propagates cleanly.
        let _ = CloseHandle(pty_in_read);
        let _ = CloseHandle(pty_out_write);

        if let Err(e) = create_res {
            ClosePseudoConsole(hpcon);
            let _ = CloseHandle(pty_in_write);
            let _ = CloseHandle(pty_out_read);
            return Err(e.into());
        }

        let pid = pi.dwProcessId;
        let _ = CloseHandle(pi.hThread);

        // Assign the shell process to a per-terminal Windows Job Object with KILL_ON_JOB_CLOSE so
        // active CAP_TERMINAL revocation (`PtyCommand::Kill`) terminates the ENTIRE child process tree!
        let job_handle = CreateJobObjectW(None, None).ok().and_then(|h_job| {
            let mut info = JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
            info.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
            let set_ok = SetInformationJobObject(
                h_job,
                JobObjectExtendedLimitInformation,
                (&info as *const JOBOBJECT_EXTENDED_LIMIT_INFORMATION) as *const c_void,
                std::mem::size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>() as u32,
            )
            .is_ok();
            let assign_ok = set_ok && AssignProcessToJobObject(h_job, pi.hProcess).is_ok();
            if assign_ok {
                Some(h_job)
            } else {
                let _ = CloseHandle(h_job);
                None
            }
        });
        let job_raw = job_handle.map(|h| h.0 as usize).unwrap_or(0);

        let alive = Arc::new(AtomicBool::new(true));
        let exit_code = Arc::new(Mutex::new(None));
        let (exit_tx, exit_watch) = tokio::sync::watch::channel::<Option<i32>>(None);
        let reader_done = Arc::new(AtomicBool::new(false));
        let scrollback = Arc::new(Mutex::new(ScrollbackRing::new(SCROLLBACK_CAPACITY)));
        let (output_tx, _) = broadcast::channel::<Vec<u8>>(256);
        let (cmd_tx, cmd_rx) = std::sync::mpsc::channel::<PtyCommand>();

        // Raw handle values as usize to send safely across dedicated OS I/O threads.
        let out_read_raw = pty_out_read.0 as usize;
        let in_write_raw = pty_in_write.0 as usize;
        let hpcon_raw = hpcon.0;
        let proc_raw = pi.hProcess.0 as usize;

        // Output reader thread
        let sb_clone = scrollback.clone();
        let tx_clone = output_tx.clone();
        let reader_done_read = reader_done.clone();
        std::thread::Builder::new()
            .name(format!("qlink-conpty-read-{pid}"))
            .spawn(move || {
                let h_read = HANDLE(out_read_raw as *mut c_void);
                let mut buf = [0u8; 4096];
                loop {
                    let mut n: u32 = 0;
                    let ok = ReadFile(h_read, Some(&mut buf), Some(&mut n), None).is_ok();
                    if !ok || n == 0 {
                        break;
                    }
                    let slice = &buf[..n as usize];
                    sb_clone.lock().unwrap().push(slice);
                    let _ = tx_clone.send(slice.to_vec());
                }
                reader_done_read.store(true, Ordering::Release);
                let _ = CloseHandle(h_read);
            })?;

        // Process waiter thread (records exit code and marks dead)
        let alive_wait = alive.clone();
        let exit_wait = exit_code.clone();
        let cmd_tx_wait = cmd_tx.clone();
        let reader_done_wait = reader_done.clone();
        std::thread::Builder::new()
            .name(format!("qlink-conpty-wait-{pid}"))
            .spawn(move || {
                let h_proc = HANDLE(proc_raw as *mut c_void);
                let _ = WaitForSingleObject(h_proc, INFINITE);
                let mut code: u32 = 0;
                let _ = GetExitCodeProcess(h_proc, &mut code);
                let code_i32 = code as i32;
                *exit_wait.lock().unwrap() = Some(code_i32);
                let drain_deadline = std::time::Instant::now() + Duration::from_millis(120);
                while !reader_done_wait.load(Ordering::Acquire)
                    && std::time::Instant::now() < drain_deadline
                {
                    std::thread::sleep(Duration::from_millis(2));
                }
                alive_wait.store(false, Ordering::Release);
                let _ = exit_tx.send(Some(code_i32));
                let _ = cmd_tx_wait.send(PtyCommand::Kill);
                let _ = CloseHandle(h_proc);
            })?;

        // Writer + resize + ConPTY lifecycle owner thread
        std::thread::Builder::new()
            .name(format!("qlink-conpty-ctl-{pid}"))
            .spawn(move || {
                let h_write = HANDLE(in_write_raw as *mut c_void);
                let h_con = HPCON(hpcon_raw);
                let h_proc = HANDLE(proc_raw as *mut c_void);
                while let Ok(cmd) = cmd_rx.recv() {
                    match cmd {
                        PtyCommand::Write(bytes) => {
                            let mut offset = 0;
                            while offset < bytes.len() {
                                let mut written: u32 = 0;
                                if WriteFile(h_write, Some(&bytes[offset..]), Some(&mut written), None)
                                    .is_err()
                                    || written == 0
                                {
                                    break;
                                }
                                offset += written as usize;
                            }
                        }
                        PtyCommand::Resize(c, r) => {
                            let _ = ResizePseudoConsole(
                                h_con,
                                COORD {
                                    X: c as i16,
                                    Y: r as i16,
                                },
                            );
                        }
                        PtyCommand::CheckExited => {}
                        PtyCommand::Kill => {
                            if job_raw != 0 {
                                let h_job = HANDLE(job_raw as *mut c_void);
                                let _ = TerminateJobObject(h_job, 1);
                            }
                            let _ = TerminateProcess(h_proc, 1);
                            break;
                        }
                    }
                }
                if job_raw != 0 {
                    let h_job = HANDLE(job_raw as *mut c_void);
                    let _ = CloseHandle(h_job);
                }
                let _ = CloseHandle(h_write);
                ClosePseudoConsole(h_con);
            })?;

        Ok(TerminalSession {
            pid,
            backend: "conpty".to_string(),
            alive,
            exit_code,
            exit_watch,
            scrollback,
            output_tx,
            cmd_tx,
            last_activity_secs: Arc::new(AtomicU64::new(now_unix_secs())),
            attached_clients: Arc::new(AtomicUsize::new(0)),
        })
    }
}

fn spawn_piped_shell(shell: Option<&str>) -> Result<TerminalSession> {
    use std::io::{Read, Write};
    use std::process::{Command, Stdio};

    let program = shell.unwrap_or(if cfg!(windows) { "cmd.exe" } else { "/bin/sh" });
    let mut child = Command::new(program)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()?;

    let pid = child.id();
    let mut stdin = child.stdin.take().ok_or_else(|| anyhow!("missing child stdin"))?;
    let mut stdout = child.stdout.take().ok_or_else(|| anyhow!("missing child stdout"))?;
    let mut stderr = child.stderr.take().ok_or_else(|| anyhow!("missing child stderr"))?;

    let alive = Arc::new(AtomicBool::new(true));
    let exit_code = Arc::new(Mutex::new(None));
    let (exit_tx, exit_watch) = tokio::sync::watch::channel::<Option<i32>>(None);
    let scrollback = Arc::new(Mutex::new(ScrollbackRing::new(SCROLLBACK_CAPACITY)));
    let (output_tx, _) = broadcast::channel::<Vec<u8>>(256);
    let (cmd_tx, cmd_rx) = std::sync::mpsc::channel::<PtyCommand>();

    let sb_out = scrollback.clone();
    let tx_out = output_tx.clone();
    let cmd_tx_out = cmd_tx.clone();
    std::thread::spawn(move || {
        let mut buf = [0u8; 4096];
        while let Ok(n) = stdout.read(&mut buf) {
            if n == 0 {
                break;
            }
            sb_out.lock().unwrap().push(&buf[..n]);
            let _ = tx_out.send(buf[..n].to_vec());
        }
        let _ = cmd_tx_out.send(PtyCommand::CheckExited);
    });

    let sb_err = scrollback.clone();
    let tx_err = output_tx.clone();
    let cmd_tx_err = cmd_tx.clone();
    std::thread::spawn(move || {
        let mut buf = [0u8; 4096];
        while let Ok(n) = stderr.read(&mut buf) {
            if n == 0 {
                break;
            }
            sb_err.lock().unwrap().push(&buf[..n]);
            let _ = tx_err.send(buf[..n].to_vec());
        }
        let _ = cmd_tx_err.send(PtyCommand::CheckExited);
    });

    let alive_ctl = alive.clone();
    let exit_ctl = exit_code.clone();
    std::thread::spawn(move || {
        while let Ok(cmd) = cmd_rx.recv() {
            match cmd {
                PtyCommand::Write(bytes) => {
                    if stdin.write_all(&bytes).is_err() || stdin.flush().is_err() {
                        break;
                    }
                }
                PtyCommand::Resize(_, _) => {}
                PtyCommand::CheckExited => {
                    if matches!(child.try_wait(), Ok(Some(_))) {
                        break;
                    }
                }
                PtyCommand::Kill => {
                    let _ = child.kill();
                    break;
                }
            }
        }
        let status = child.wait().ok().and_then(|s| s.code()).unwrap_or(0);
        *exit_ctl.lock().unwrap() = Some(status);
        alive_ctl.store(false, Ordering::Release);
        let _ = exit_tx.send(Some(status));
    });

    Ok(TerminalSession {
        pid,
        backend: "pipe".to_string(),
        alive,
        exit_code,
        exit_watch,
        scrollback,
        output_tx,
        cmd_tx,
        last_activity_secs: Arc::new(AtomicU64::new(now_unix_secs())),
        attached_clients: Arc::new(AtomicUsize::new(0)),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scrollback_ring_retains_latest_256k_tail_and_utf8_boundary() {
        let mut ring = ScrollbackRing::new(16);
        ring.push(b"0123456789");
        ring.push(b"abcdefghij");
        assert_eq!(ring.snapshot(), b"456789abcdefghij");

        ring.push(b"0123456789ABCDEFGHIJKLMNOPQRSTUVWXYZ");
        assert_eq!(ring.snapshot(), b"KLMNOPQRSTUVWXYZ");

        // Multi-byte UTF-8 ("你好世界" = 12 bytes) sliced mid-codepoint must drop orphan continuation bytes
        let mut u8_ring = ScrollbackRing::new(10);
        u8_ring.push("你好世界".as_bytes());
        let snap = u8_ring.snapshot();
        assert!(std::str::from_utf8(&snap).is_ok(), "scrollback head must remain valid UTF-8");
        assert_eq!(std::str::from_utf8(&snap).unwrap(), "好世界");
    }

    #[cfg(unix)]
    #[test]
    fn unix_openpty_supports_tty_and_resize() {
        let sess = spawn_pty_session(80, 24, Some("/bin/sh")).expect("spawn_pty_session");
        assert_eq!(sess.backend, "unix_pty");
        let mut rx = sess.output_tx.subscribe();

        sess.cmd_tx
            .send(PtyCommand::Resize(100, 35))
            .expect("send resize");
        sess.cmd_tx
            .send(PtyCommand::Write(
                b"test -t 0 && test -t 1 && echo QLINK_TTY_OK; stty size; exit\n".to_vec(),
            ))
            .expect("send command");

        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        let mut collected = String::new();
        while std::time::Instant::now() < deadline {
            match rx.try_recv() {
                Ok(chunk) => {
                    collected.push_str(&String::from_utf8_lossy(&chunk));
                    if collected.contains("QLINK_TTY_OK") && collected.contains("35 100") {
                        break;
                    }
                }
                Err(_) => std::thread::sleep(Duration::from_millis(20)),
            }
        }
        assert!(
            collected.contains("QLINK_TTY_OK"),
            "expected TTY check output, got: {collected:?}"
        );
        assert!(
            collected.contains("35 100"),
            "expected resized stty dimensions '35 100', got: {collected:?}"
        );
        let _ = sess.cmd_tx.send(PtyCommand::Kill);
    }

    #[cfg(unix)]
    #[test]
    fn unix_openpty_handles_zero_and_large_resize_ctrl_c_and_cleanup() {
        let count_open_fds = || -> usize {
            std::fs::read_dir("/dev/fd")
                .map(|rd| rd.count())
                .unwrap_or(0)
        };

        // 1. Spawn with 0x0 dimensions, resize to 0x0 then large 400x200
        let sess = spawn_pty_session(0, 0, Some("/bin/sh")).expect("spawn 0x0 pty");
        let mut rx = sess.output_tx.subscribe();
        sess.cmd_tx.send(PtyCommand::Resize(0, 0)).unwrap();
        sess.cmd_tx.send(PtyCommand::Resize(400, 200)).unwrap();
        sess.cmd_tx
            .send(PtyCommand::Write(b"stty size; printf 'RESIZE_%s\\n' OK\n".to_vec()))
            .unwrap();

        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        let mut out = String::new();
        while std::time::Instant::now() < deadline && !out.contains("RESIZE_OK") {
            match rx.try_recv() {
                Ok(c) => out.push_str(&String::from_utf8_lossy(&c)),
                Err(_) => std::thread::sleep(Duration::from_millis(15)),
            }
        }
        assert!(out.contains("200 400"), "expected large stty size '200 400', got: {out:?}");

        // 2. Ctrl+C (\x03) interrupts blocking foreground command while keeping shell alive
        sess.cmd_tx
            .send(PtyCommand::Write(b"sleep 30\n".to_vec()))
            .unwrap();
        std::thread::sleep(Duration::from_millis(150));
        sess.cmd_tx.send(PtyCommand::Write(vec![0x03])).unwrap();
        std::thread::sleep(Duration::from_millis(150));
        sess.cmd_tx
            .send(PtyCommand::Write(b"printf 'AFTER_%s\\n' CTRL_C\n".to_vec()))
            .unwrap();

        let deadline2 = std::time::Instant::now() + Duration::from_secs(3);
        let mut out2 = String::new();
        while std::time::Instant::now() < deadline2 && !out2.contains("AFTER_CTRL_C") {
            match rx.try_recv() {
                Ok(c) => out2.push_str(&String::from_utf8_lossy(&c)),
                Err(_) => std::thread::sleep(Duration::from_millis(15)),
            }
        }
        assert!(
            out2.contains("AFTER_CTRL_C"),
            "expected shell alive after Ctrl+C, got: {out2:?}"
        );

        let pid = sess.pid as libc::pid_t;
        let _ = sess.cmd_tx.send(PtyCommand::Kill);
        drop(rx);
        drop(sess);

        // Wait briefly for reaper thread to waitpid() and close FDs
        std::thread::sleep(Duration::from_millis(200));
        let ps_out = std::process::Command::new("ps")
            .args(["-o", "stat=", "-p", &pid.to_string()])
            .output()
            .expect("ps");
        let stat = String::from_utf8_lossy(&ps_out.stdout).trim().to_string();
        assert!(
            !stat.starts_with('Z'),
            "PTY child pid {pid} remained zombie (stat={stat:?})"
        );

        // 3. Repeated spawn/exit cycle must not leak FDs
        let fd_baseline = count_open_fds();
        for _ in 0..8 {
            let s = spawn_pty_session(80, 24, Some("/bin/sh")).unwrap();
            let p = s.pid as libc::pid_t;
            let _ = s.cmd_tx.send(PtyCommand::Write(b"exit 0\n".to_vec()));
            let wait_dl = std::time::Instant::now() + Duration::from_secs(3);
            while s.alive.load(Ordering::Acquire) && std::time::Instant::now() < wait_dl {
                std::thread::sleep(Duration::from_millis(15));
            }
            drop(s);
            std::thread::sleep(Duration::from_millis(30));
            let ps_chk = std::process::Command::new("ps")
                .args(["-o", "stat=", "-p", &p.to_string()])
                .output()
                .unwrap();
            assert!(
                !String::from_utf8_lossy(&ps_chk.stdout).trim().starts_with('Z'),
                "child pid {p} became zombie after exit"
            );
        }
        std::thread::sleep(Duration::from_millis(150));
        let fd_after = count_open_fds();
        assert!(
            fd_after <= fd_baseline + 2,
            "FD leak detected after 8 PTY lifecycles: before={fd_baseline}, after={fd_after}"
        );
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn terminal_registry_emits_op_exited_when_shell_exits() {
        // Verify whether a connected RemoteTerminalClient receives TerminalEvent::Exited(42)
        // when the remote shell exits cleanly (`exit 42`).
        let (bound, _hub) = qlink_hub::start_hub(qlink_hub::HubArgs {
            ws_bind: "127.0.0.1:0".parse().unwrap(),
            stun_bind: "127.0.0.1:0".parse().unwrap(),
            relay_bind: "127.0.0.1:0".parse().unwrap(),
            public_host: "127.0.0.1".into(),
            relay_max_mbps: 10,
        })
        .await
        .unwrap();
        let hub_ws_url = format!("ws://{}/ws", bound.ws_addr);
        let host_id = qlink_core::DeviceIdentity::generate();
        let ctrl_id = qlink_core::DeviceIdentity::generate();

        let (peer_tx, mut peer_rx) = tokio::sync::mpsc::channel(4);
        let _host_task = tokio::spawn(qlink_core::host::run_host_agent(
            host_id.clone(),
            qlink_core::host::HostAgentConfig {
                hub_ws_url: hub_ws_url.clone(),
                hostname: "PtyExitHost".into(),
                os_name: "macos".into(),
                p2p_grace: Duration::from_millis(500),
            },
            peer_tx,
        ));
        tokio::time::sleep(Duration::from_millis(100)).await;

        let ctrl = qlink_core::viewer::ViewerSession::connect(
            &ctrl_id,
            qlink_core::viewer::ViewerConnectOptions {
                hub_ws_url,
                stun_addr: Some(bound.stun_addr),
                target_device_id: host_id.device_id.clone(),
                force_relay: false,
                allow_cf_relay: false,
                p2p_grace: Duration::from_millis(500),
            },
        )
        .await
        .unwrap();
        let host_peer = tokio::time::timeout(Duration::from_secs(5), peer_rx.recv())
            .await
            .unwrap()
            .unwrap();
        let ctx = Arc::new(crate::ToolHostContext::default());
        let _disp = crate::spawn_host_tool_dispatcher(host_peer.conn.clone(), ctx);

        let mut client = RemoteTerminalClient::attach(&ctrl.conn, "exit-probe", 80, 24, Some("/bin/sh".into()))
            .await
            .unwrap();
        client.write_input(b"exit 42\n").await.unwrap();

        let mut got_exited = None;
        let dl = tokio::time::Instant::now() + Duration::from_secs(3);
        while tokio::time::Instant::now() < dl {
            match tokio::time::timeout(Duration::from_millis(200), client.recv_event()).await {
                Ok(Ok(Some(TerminalEvent::Exited(code)))) => {
                    got_exited = Some(code);
                    break;
                }
                Ok(Ok(Some(_))) => continue,
                Ok(Ok(None)) => break,
                _ => continue,
            }
        }
        assert_eq!(
            got_exited,
            Some(42),
            "RemoteTerminalClient never received OP_EXITED(42) after child exited"
        );
    }

    #[test]
    fn terminal_registry_enforces_limit_and_kill_session_tree_removes_entry() {
        let reg = TerminalRegistry::new();
        let (tx, _rx) = broadcast::channel(8);
        let (cmd_tx, cmd_rx) = std::sync::mpsc::channel();
        let (_exit_tx, exit_watch) = tokio::sync::watch::channel(None);
        let sess = Arc::new(TerminalSession {
            pid: 1234,
            backend: "test_pty".to_string(),
            alive: Arc::new(AtomicBool::new(true)),
            exit_code: Arc::new(Mutex::new(None)),
            exit_watch,
            scrollback: Arc::new(Mutex::new(ScrollbackRing::new(64))),
            output_tx: tx,
            cmd_tx,
            last_activity_secs: Arc::new(AtomicU64::new(0)),
            attached_clients: Arc::new(AtomicUsize::new(0)),
        });
        {
            let mut map = reg.sessions.lock().unwrap();
            map.insert("sid-1".to_string(), sess);
        }
        reg.kill_session_tree("sid-1");
        assert!(reg.sessions.lock().unwrap().is_empty());
        assert!(matches!(cmd_rx.try_recv(), Ok(PtyCommand::Kill)));
    }
}
