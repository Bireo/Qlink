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
    let out_sender = tx_out.clone();
    let pump_task = tokio::spawn(async move {
        loop {
            match live_rx.recv().await {
                Ok(chunk) => {
                    if out_sender.send((OP_OUTPUT, chunk)).await.is_err() {
                        break;
                    }
                }
                Err(broadcast::error::RecvError::Lagged(_)) => continue,
                Err(broadcast::error::RecvError::Closed) => break,
            }
        }
        if !alive.load(Ordering::Acquire) {
            let code = exit_code.lock().unwrap().unwrap_or(0);
            let _ = out_sender.send((OP_EXITED, code.to_be_bytes().to_vec())).await;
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

pub struct RemoteTerminalClient {
    pub info: AttachedInfo,
    send: quinn::SendStream,
    recv: quinn::RecvStream,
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
                Ok(Self { info, send, recv })
            }
            OP_ERROR => Err(anyhow!(
                "remote terminal attach error: {}",
                String::from_utf8_lossy(&payload)
            )),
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
        let Some((op, payload)) = read_frame(&mut self.recv).await? else {
            return Ok(None);
        };
        let ev = match op {
            OP_SCROLLBACK => TerminalEvent::Scrollback(payload),
            OP_OUTPUT => TerminalEvent::Output(payload),
            OP_EXITED if payload.len() == 4 => {
                TerminalEvent::Exited(i32::from_be_bytes([payload[0], payload[1], payload[2], payload[3]]))
            }
            OP_ERROR => TerminalEvent::Error(String::from_utf8_lossy(&payload).into_owned()),
            _ => return Ok(None),
        };
        Ok(Some(ev))
    }
}

// ---------------------------------------------------------------------------
// Platform PTY spawning: Native Windows ConPTY + clean pipe fallback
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
    spawn_piped_shell(shell)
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
        let alive_read = alive.clone();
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
                alive_read.store(false, Ordering::Release);
                let _ = CloseHandle(h_read);
            })?;

        // Process waiter thread (records exit code and marks dead)
        let alive_wait = alive.clone();
        let exit_wait = exit_code.clone();
        let cmd_tx_wait = cmd_tx.clone();
        std::thread::Builder::new()
            .name(format!("qlink-conpty-wait-{pid}"))
            .spawn(move || {
                let h_proc = HANDLE(proc_raw as *mut c_void);
                let _ = WaitForSingleObject(h_proc, INFINITE);
                let mut code: u32 = 0;
                let _ = GetExitCodeProcess(h_proc, &mut code);
                *exit_wait.lock().unwrap() = Some(code as i32);
                alive_wait.store(false, Ordering::Release);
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
    let scrollback = Arc::new(Mutex::new(ScrollbackRing::new(SCROLLBACK_CAPACITY)));
    let (output_tx, _) = broadcast::channel::<Vec<u8>>(256);
    let (cmd_tx, cmd_rx) = std::sync::mpsc::channel::<PtyCommand>();

    let sb_out = scrollback.clone();
    let tx_out = output_tx.clone();
    std::thread::spawn(move || {
        let mut buf = [0u8; 4096];
        while let Ok(n) = stdout.read(&mut buf) {
            if n == 0 {
                break;
            }
            sb_out.lock().unwrap().push(&buf[..n]);
            let _ = tx_out.send(buf[..n].to_vec());
        }
    });

    let sb_err = scrollback.clone();
    let tx_err = output_tx.clone();
    std::thread::spawn(move || {
        let mut buf = [0u8; 4096];
        while let Ok(n) = stderr.read(&mut buf) {
            if n == 0 {
                break;
            }
            sb_err.lock().unwrap().push(&buf[..n]);
            let _ = tx_err.send(buf[..n].to_vec());
        }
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
                PtyCommand::Kill => {
                    let _ = child.kill();
                    break;
                }
            }
        }
        let status = child.wait().ok().and_then(|s| s.code()).unwrap_or(0);
        *exit_ctl.lock().unwrap() = Some(status);
        alive_ctl.store(false, Ordering::Release);
    });

    Ok(TerminalSession {
        pid,
        backend: "pipe".to_string(),
        alive,
        exit_code,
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
}
