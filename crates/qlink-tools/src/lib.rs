//! Qlink Phase 3 — QUIC Multi-Stream Efficiency Suite.
//!
//! Every efficiency tool runs on its own independent E2EE QUIC Bi-Stream opened
//! on top of the existing `quinn::Connection`, leaving Control Stream 0 and
//! Unreliable Media Datagrams completely unblocked:
//!
//! - `0x01`: **Port Mapping / 内网穿透** ([`port_forward`]) — 1 local TCP socket -> 1 QUIC Bi-Stream
//! - `0x02`: **Persistent Remote Terminal** ([`terminal`]) — Windows `ConPTY` + 256 KiB ring scrollback
//! - `0x03`: **Resumable File Transfer** ([`file_transfer`]) — dir browsing, resume offset, BLAKE3 check
//! - Control Stream 0 tag `17`: **Bidirectional Clipboard Sync** ([`clipboard`]) — anti-loop dedup

pub mod clipboard;
pub mod file_transfer;
pub mod port_forward;
pub mod terminal;

use anyhow::Result;
use qlink_proto::capability::{
    cap_bit_name, caps_allow, sanitize_caps, CAP_ALL_KNOWN, CAP_CONTROL, CAP_FILE_DOWNLOAD,
    CAP_FILE_UPLOAD, CAP_PORT_FORWARD, CAP_SYSTEM_AUDIO, CAP_TERMINAL, CAP_VIEW,
};
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, RwLock};
use std::time::{Instant, SystemTime, UNIX_EPOCH};
use tokio::sync::Notify;

pub const STREAM_PORT_FORWARD: u8 = 0x01;
pub const STREAM_TERMINAL: u8 = 0x02;
pub const STREAM_FILE_TRANSFER: u8 = 0x03;
/// Dedicated high-priority (+10) v2.2 input Bi-Stream handled by `qlink-core::host`.
pub const STREAM_INPUT_V2: u8 = 0x04;
/// Dedicated high-priority (+8) v2.3 ordered audio Bi-Stream handled by `qlink-core::host`.
pub const STREAM_AUDIO_V2: u8 = 0x05;

/// Dynamic per-session protocol-layer permission gate (`INP-16`, `VIEW-03`, `VIEW-06`).
///
/// When a session is downgraded from `Controller` to `Viewer`:
/// - `is_controller()` immediately returns `false`, rejecting new PortForward, Terminal, and File Upload streams.
/// - `revoke_notify.notify_waiters()` immediately aborts any in-flight Controller-only tool streams (`VIEW-06`)
///   so zero privileged operations linger after role demotion!
/// - Read-only `FileRequest::{List, Stat, Download}` remain permitted under `--file-root` sandbox (`VIEW-03`).
/// Per-capability token-bucket state preventing malicious floods from spamming audit logs.
struct AuditBucket {
    tokens: f64,
    last_refill: Instant,
}

/// Rate-limited security audit logger (records device, capability, timestamp, reject reason;
/// NEVER records user content, filenames, or keystrokes).
struct AuditRateLimiter {
    buckets: HashMap<u32, AuditBucket>,
    logged_total: u64,
    suppressed_total: u64,
}

impl AuditRateLimiter {
    fn new() -> Self {
        Self {
            buckets: HashMap::new(),
            logged_total: 0,
            suppressed_total: 0,
        }
    }

    fn allow_log(&mut self, cap_bit: u32, now: Instant) -> bool {
        const BURST: f64 = 5.0;
        const REFILL_PER_SEC: f64 = 1.0;
        let b = self.buckets.entry(cap_bit).or_insert_with(|| AuditBucket {
            tokens: BURST,
            last_refill: now,
        });
        let dt = now.saturating_duration_since(b.last_refill).as_secs_f64();
        b.tokens = (b.tokens + dt * REFILL_PER_SEC).min(BURST);
        b.last_refill = now;
        if b.tokens >= 1.0 {
            b.tokens -= 1.0;
            self.logged_total += 1;
            true
        } else {
            self.suppressed_total += 1;
            false
        }
    }
}

/// Dynamic, lock-free per-session 16-bit capability & monotonic epoch gate (`S1`, `INP-16`, `VIEW-03`, `VIEW-06`).
///
/// - Stores an authoritative 16-bit `caps` mask (unknown high bits are always masked out).
/// - `epoch` increments monotonically on every capability update; `wait_cap_revoked(cap)` wakes on
///   any epoch update and ONLY returns when `cap` was actually lost (other still-authorized streams
///   re-validate and continue uninterrupted!).
/// - Mirrors `caps` into an optional external `Arc<AtomicU32>` (e.g. `HostPeer` datagram receiver)
///   so `0x24 NACK` (`CAP_VIEW`), `0x23..0x27` input (`CAP_CONTROL`), and `0x22` mic (`CAP_MIC`)
///   enforce live capability changes without locking.
pub struct SessionToolPermissions {
    is_controller: AtomicBool,
    /// File-transfer-only session (`qlink-file/1` / `qlink-file/2` ALPN).
    file_tools: AtomicBool,
    /// Authoritative 16-bit granted capability mask (`CAP_*`).
    caps: AtomicU32,
    /// M-01: Immutable Host-local policy ceiling mask; role promotion/updates can NEVER exceed this.
    ceiling_mask: AtomicU32,
    /// Monotonic capability grant epoch (starts at 1, increments on every grant/revocation).
    epoch: AtomicU64,
    /// Optional external atomic mask mirror (e.g. `HostPeer` datagram loop).
    external_mask: RwLock<Option<Arc<AtomicU32>>>,
    /// Device identifier for security audit logs (never content/keystrokes).
    device_id: RwLock<String>,
    revoke_notify: Notify,
    rejected_viewer_ops: AtomicU64,
    audit_limiter: Mutex<AuditRateLimiter>,
}

impl SessionToolPermissions {
    /// Legacy constructor preserved for compatibility:
    /// - `is_controller = true` grants `CAP_ALL_KNOWN` (further constrained by Host switches).
    /// - `is_controller = false` grants `CAP_VIEW | CAP_FILE_DOWNLOAD` (legacy read-only Viewer).
    pub fn new(is_controller: bool) -> Arc<Self> {
        let initial_caps = if is_controller {
            CAP_ALL_KNOWN
        } else {
            CAP_VIEW | CAP_FILE_DOWNLOAD
        };
        Self::new_with_caps(initial_caps, is_controller, "unknown")
    }

    /// S1 authoritative constructor with explicit 16-bit capability bitmask and device ID.
    pub fn new_with_caps(
        caps: u32,
        is_controller: bool,
        device_id: impl Into<String>,
    ) -> Arc<Self> {
        let clean = sanitize_caps(caps);
        Arc::new(Self {
            is_controller: AtomicBool::new(is_controller),
            file_tools: AtomicBool::new(false),
            caps: AtomicU32::new(clean),
            ceiling_mask: AtomicU32::new(CAP_ALL_KNOWN),
            epoch: AtomicU64::new(1),
            external_mask: RwLock::new(None),
            device_id: RwLock::new(device_id.into()),
            revoke_notify: Notify::new(),
            rejected_viewer_ops: AtomicU64::new(0),
            audit_limiter: Mutex::new(AuditRateLimiter::new()),
        })
    }

    /// Binds an external `Arc<AtomicU32>` mirror (such as `HostPeer::capability_mask()`) so
    /// datagram-level checks stay synchronized with every capability update.
    pub fn attach_external_mask(&self, ext: Arc<AtomicU32>) {
        ext.store(self.caps(), Ordering::Release);
        if let Ok(mut g) = self.external_mask.write() {
            *g = Some(ext);
        }
    }

    pub fn set_device_id(&self, device_id: impl Into<String>) {
        if let Ok(mut g) = self.device_id.write() {
            *g = device_id.into();
        }
    }

    #[inline]
    pub fn caps(&self) -> u32 {
        sanitize_caps(self.caps.load(Ordering::Acquire))
    }

    /// Sets the Host-local policy ceiling for this session (`M-01`). Subsequent capability
    /// updates and role promotions (`set_controller(true)`) are strictly intersected with this mask.
    pub fn set_ceiling_mask(&self, ceiling: u32) {
        let clean = sanitize_caps(ceiling);
        self.ceiling_mask.store(clean, Ordering::Release);
        let cur = self.caps();
        if (cur & !clean) != 0 {
            let is_ctrl = self.is_controller() && caps_allow(clean, CAP_CONTROL);
            self.update_capabilities(cur & clean, is_ctrl);
        }
    }

    #[inline]
    pub fn ceiling_mask(&self) -> u32 {
        sanitize_caps(self.ceiling_mask.load(Ordering::Acquire))
    }

    #[inline]
    pub fn can_claim_control(&self) -> bool {
        !self.is_file_tools() && caps_allow(self.ceiling_mask(), CAP_CONTROL)
    }

    #[inline]
    pub fn epoch(&self) -> u64 {
        self.epoch.load(Ordering::Acquire)
    }

    #[inline]
    pub fn has_cap(&self, required: u32) -> bool {
        caps_allow(self.caps(), required)
    }

    /// Unified S1 permission + optional `epoch` gate with rate-limited security audit logging.
    /// Rejects unknown bits, missing capabilities, or stale epochs.
    pub fn check_cap(
        &self,
        required: u32,
        expected_epoch: Option<u64>,
        reject_reason: &'static str,
    ) -> bool {
        let cur_epoch = self.epoch();
        if let Some(exp) = expected_epoch {
            if exp != cur_epoch {
                self.record_audit_rejection(required, "stale_capability_epoch");
                return false;
            }
        }
        if self.has_cap(required) {
            true
        } else {
            self.record_audit_rejection(required, reject_reason);
            false
        }
    }

    /// Atomically updates capabilities & controller flag, increments `epoch`, syncs the external
    /// datagram mask, and wakes all waiters so ONLY streams losing their capability terminate.
    /// Returns `(new_epoch, revoked_bits)`.
    pub fn update_capabilities(&self, new_caps: u32, is_controller: bool) -> (u64, u32) {
        let ceiling = self.ceiling_mask();
        let clean = sanitize_caps(new_caps) & ceiling;
        let effective_controller = is_controller && caps_allow(ceiling, CAP_CONTROL);
        let prev = sanitize_caps(self.caps.swap(clean, Ordering::AcqRel));
        self.is_controller.store(effective_controller, Ordering::Release);
        let new_epoch = self.epoch.fetch_add(1, Ordering::AcqRel) + 1;
        if let Ok(g) = self.external_mask.read() {
            if let Some(ref ext) = *g {
                ext.store(clean, Ordering::Release);
            }
        }
        let revoked_bits = prev & !clean;
        self.revoke_notify.notify_waiters();
        (new_epoch, revoked_bits)
    }

    /// Waits until `required` capability is actually revoked.
    /// When `epoch` increments without revoking `required` (incremental revocation), this keeps
    /// waiting so unaffected authorized streams continue uninterrupted (`v3.1 #11`).
    pub async fn wait_cap_revoked(&self, required: u32) {
        while self.has_cap(required) {
            self.revoke_notify.notified().await;
        }
    }

    #[inline]
    pub fn is_controller(&self) -> bool {
        self.is_controller.load(Ordering::Acquire)
    }

    /// Enables the file-transfer-only capability set (upload/download without control rights).
    #[inline]
    pub fn set_file_tools(&self, enabled: bool) {
        self.file_tools.store(enabled, Ordering::Release);
        let cur = self.caps();
        let next = if enabled {
            (cur | CAP_FILE_DOWNLOAD | CAP_FILE_UPLOAD) & !CAP_VIEW
        } else {
            cur & !CAP_FILE_UPLOAD
        };
        self.update_capabilities(next, self.is_controller());
    }

    #[inline]
    pub fn is_file_tools(&self) -> bool {
        self.file_tools.load(Ordering::Acquire)
    }

    #[inline]
    pub fn can_download(&self) -> bool {
        self.has_cap(CAP_FILE_DOWNLOAD)
    }

    /// File upload is allowed when `CAP_FILE_UPLOAD` is granted.
    #[inline]
    pub fn can_upload(&self) -> bool {
        self.has_cap(CAP_FILE_UPLOAD)
    }

    pub fn set_controller(&self, controller: bool) {
        let ceiling = self.ceiling_mask();
        let effective_controller = controller && !self.is_file_tools() && caps_allow(ceiling, CAP_CONTROL);
        let prev = self.is_controller.swap(effective_controller, Ordering::AcqRel);
        let next_caps = if effective_controller {
            CAP_ALL_KNOWN & ceiling
        } else if self.is_file_tools() {
            (CAP_FILE_DOWNLOAD | CAP_FILE_UPLOAD) & ceiling
        } else {
            (CAP_VIEW | CAP_SYSTEM_AUDIO | CAP_FILE_DOWNLOAD) & ceiling
        };
        let clean = sanitize_caps(next_caps);
        self.caps.store(clean, Ordering::Release);
        self.epoch.fetch_add(1, Ordering::AcqRel);
        if let Ok(g) = self.external_mask.read() {
            if let Some(ref ext) = *g {
                ext.store(clean, Ordering::Release);
            }
        }
        if prev && !effective_controller {
            // Immediately interrupt all in-flight controller-only tool streams (Upload/Terminal/PortForward)!
            self.revoke_notify.notify_waiters();
        }
    }

    pub async fn wait_demoted(&self) {
        while self.is_controller() {
            self.revoke_notify.notified().await;
        }
    }

    #[inline]
    pub fn record_rejected(&self) -> u64 {
        self.rejected_viewer_ops.fetch_add(1, Ordering::AcqRel) + 1
    }

    /// Records a security denial and emits a rate-limited audit log entry (never logs content/keys).
    pub fn record_audit_rejection(&self, cap_bit: u32, reject_reason: &'static str) -> u64 {
        let total = self.record_rejected();
        let now = Instant::now();
        let should_log = self
            .audit_limiter
            .lock()
            .map(|mut lim| lim.allow_log(cap_bit, now))
            .unwrap_or(false);
        if should_log {
            let ts_ms = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map(|d| d.as_millis() as u64)
                .unwrap_or(0);
            let dev = self
                .device_id
                .read()
                .map(|g| g.clone())
                .unwrap_or_else(|_| "unknown".to_string());
            tracing::warn!(
                target: "qlink::audit",
                device_id = %dev,
                capability = cap_bit_name(cap_bit),
                cap_mask = format_args!("0x{:04x}", cap_bit),
                epoch = self.epoch(),
                ts_ms,
                reject_reason,
                rejected_total = total,
                "capability_denied"
            );
        }
        total
    }

    #[inline]
    pub fn rejected_count(&self) -> u64 {
        self.rejected_viewer_ops.load(Ordering::Acquire)
    }

    pub fn audit_counts(&self) -> (u64, u64) {
        self.audit_limiter
            .lock()
            .map(|lim| (lim.logged_total, lim.suppressed_total))
            .unwrap_or((0, 0))
    }
}

/// Optional bulk-stream pacing hook (e.g. `qlink_media::link_coordinator::LinkCoordinator`)
/// returning how long to yield before sending `chunk_bytes` so bulk traffic never starves video/input.
pub type BulkPaceFn = Arc<dyn Fn(usize) -> std::time::Duration + Send + Sync>;

/// Shared daemon-level context for Host tool streams.
///
/// Kept alive across Viewer disconnects so persistent `ConPTY` terminal sessions
/// survive network hiccups and immediately replay their 256 KiB scrollback on reattach.
#[derive(Clone)]
pub struct ToolHostContext {
    pub terminals: Arc<terminal::TerminalRegistry>,
    pub file_root: Option<PathBuf>,
    pub allow_port_forward: bool,
    pub allow_remote_shell: bool,
    pub allow_file_transfer: bool,
    /// Optional dynamic per-session role gate (`None` = legacy full-controller permissions).
    pub session_perms: Option<Arc<SessionToolPermissions>>,
    /// When `true` (v2.0 strict dual-congestion-domain mode on interactive `qlink/2`),
    /// reject bulk streams (`0x01`/`0x02`/`0x03`) so they MUST run on `qlink-bulk/2`.
    pub reject_bulk_on_interactive: bool,
    /// Optional M3 `LinkCoordinator` pacer applied to bulk file download chunks.
    pub bulk_pacer: Option<BulkPaceFn>,
}

impl Default for ToolHostContext {
    fn default() -> Self {
        Self {
            terminals: Arc::new(terminal::TerminalRegistry::new()),
            file_root: None,
            allow_port_forward: true,
            allow_remote_shell: true,
            allow_file_transfer: true,
            session_perms: None,
            reject_bulk_on_interactive: false,
            bulk_pacer: None,
        }
    }
}

impl ToolHostContext {
    pub fn with_file_root(mut self, root: PathBuf) -> Self {
        self.file_root = Some(root);
        self
    }

    pub fn with_session_permissions(mut self, perms: Arc<SessionToolPermissions>) -> Self {
        self.session_perms = Some(perms);
        self
    }
}

/// Accepts and dispatches all auxiliary QUIC Bi-Streams opened by a connected Viewer.
///
/// Control Stream 0 has already been accepted by `qlink-core::host` prior to calling this.
pub fn spawn_host_tool_dispatcher(
    conn: quinn::Connection,
    ctx: Arc<ToolHostContext>,
) -> tokio::task::JoinHandle<()> {
    spawn_host_tool_dispatcher_with_input(conn, ctx, None)
}

/// Like [`spawn_host_tool_dispatcher`], additionally forwarding v2.2 dedicated high-priority
/// input Bi-Streams (`STREAM_INPUT_V2 = 0x04`) to `on_input_stream` so a single `accept_bi`
/// loop owns all auxiliary streams cleanly without racing!
pub fn spawn_host_tool_dispatcher_with_input(
    conn: quinn::Connection,
    ctx: Arc<ToolHostContext>,
    on_input_stream: Option<
        Arc<dyn Fn(quinn::SendStream, quinn::RecvStream) + Send + Sync + 'static>,
    >,
) -> tokio::task::JoinHandle<()> {
    spawn_host_tool_dispatcher_with_media(conn, ctx, on_input_stream, None)
}

/// Unified Host auxiliary Bi-Stream dispatcher forwarding tools (`0x01..0x03`), high-priority
/// input (`STREAM_INPUT_V2 = 0x04`), and ordered tear-free audio (`STREAM_AUDIO_V2 = 0x05`).
/// QLK-051: Enforces per-type concurrency semaphores (`0x04/0x05` single-active) and 5s first-byte timeout.
pub fn spawn_host_tool_dispatcher_with_media(
    conn: quinn::Connection,
    ctx: Arc<ToolHostContext>,
    on_input_stream: Option<
        Arc<dyn Fn(quinn::SendStream, quinn::RecvStream) + Send + Sync + 'static>,
    >,
    on_audio_stream: Option<
        Arc<dyn Fn(quinn::SendStream, quinn::RecvStream) + Send + Sync + 'static>,
    >,
) -> tokio::task::JoinHandle<()> {
    tokio::spawn(async move {
        let relaxed = std::env::var("QLINK_BI_STREAM_LIMITS_RELAXED")
            .is_ok_and(|v| v == "1" || v.eq_ignore_ascii_case("true"));
        let handshake_sem = Arc::new(tokio::sync::Semaphore::new(if relaxed { 64 } else { 32 }));
        let pf_sem = Arc::new(tokio::sync::Semaphore::new(if relaxed { 64 } else { 32 }));
        let term_sem = Arc::new(tokio::sync::Semaphore::new(if relaxed { 16 } else { 4 }));
        let file_sem = Arc::new(tokio::sync::Semaphore::new(if relaxed { 48 } else { 24 }));
        let input_v2_sem = Arc::new(tokio::sync::Semaphore::new(1));
        let audio_v2_sem = Arc::new(tokio::sync::Semaphore::new(1));

        loop {
            let (mut send, mut recv) = match conn.accept_bi().await {
                Ok(pair) => pair,
                Err(e) => {
                    tracing::debug!(error = %e, "Host tool dispatcher exiting (QUIC connection closed)");
                    break;
                }
            };
            let Ok(hs_permit) = handshake_sem.clone().try_acquire_owned() else {
                tracing::warn!("Rejected QUIC bi-stream: pending discriminator concurrency cap reached");
                continue;
            };
            let ctx = ctx.clone();
            let on_input = on_input_stream.clone();
            let on_audio = on_audio_stream.clone();
            let pf_sem = pf_sem.clone();
            let term_sem = term_sem.clone();
            let file_sem = file_sem.clone();
            let input_v2_sem = input_v2_sem.clone();
            let audio_v2_sem = audio_v2_sem.clone();
            tokio::spawn(async move {
                let mut kind = [0u8; 1];
                let read_res = tokio::time::timeout(
                    std::time::Duration::from_secs(5),
                    recv.read_exact(&mut kind),
                )
                .await;
                drop(hs_permit);
                match read_res {
                    Ok(Ok(())) => {}
                    Ok(Err(e)) => {
                        tracing::debug!(error = %e, "failed to read QUIC tool stream discriminator");
                        return;
                    }
                    Err(_) => {
                        tracing::warn!("Timed out waiting for QUIC bi-stream discriminator (Slowloris guard)");
                        return;
                    }
                }
                let res: Result<()> = match kind[0] {
                    STREAM_PORT_FORWARD => {
                        let Ok(_permit) = pf_sem.try_acquire_owned() else {
                            let _ = port_forward::write_connect_err(&mut send, "port-forward concurrency limit reached").await;
                            return;
                        };
                        let _ = send.set_priority(-5);
                        if ctx.reject_bulk_on_interactive {
                            let _ = port_forward::write_connect_err(&mut send, "bulk streams require qlink-bulk/2 connection").await;
                            return;
                        }
                        if !ctx.allow_port_forward {
                            let _ = port_forward::write_connect_err(&mut send, "port forwarding disabled on host").await;
                            return;
                        }
                        if let Some(ref perms) = ctx.session_perms {
                            if !perms.check_cap(CAP_PORT_FORWARD, None, "port_forward_capability_denied") {
                                let _ = port_forward::write_connect_err(&mut send, "permission denied: PORT_FORWARD capability required").await;
                                return;
                            }
                            tokio::select! {
                                biased;
                                _ = perms.wait_cap_revoked(CAP_PORT_FORWARD) => {
                                    tracing::info!("PORT_FORWARD capability revoked; terminating active port-forward stream");
                                    Ok(())
                                }
                                r = port_forward::handle_host_stream(send, recv) => r,
                            }
                        } else {
                            port_forward::handle_host_stream(send, recv).await
                        }
                    }
                    STREAM_TERMINAL => {
                        let Ok(_permit) = term_sem.try_acquire_owned() else {
                            let _ = terminal::write_error_frame(&mut send, "terminal concurrency limit reached").await;
                            return;
                        };
                        let _ = send.set_priority(-2);
                        if ctx.reject_bulk_on_interactive {
                            let _ = terminal::write_error_frame(&mut send, "bulk streams require qlink-bulk/2 connection").await;
                            return;
                        }
                        if !ctx.allow_remote_shell {
                            let _ = terminal::write_error_frame(&mut send, "remote terminal disabled on host").await;
                            return;
                        }
                        if let Some(ref perms) = ctx.session_perms {
                            if !perms.check_cap(CAP_TERMINAL, None, "terminal_capability_denied") {
                                let _ = terminal::write_error_frame(&mut send, "permission denied: TERMINAL capability required").await;
                                return;
                            }
                            let attached_sid = Arc::new(Mutex::new(None::<String>));
                            let sid_for_handler = attached_sid.clone();
                            let terminals_for_revoke = ctx.terminals.clone();
                            tokio::select! {
                                biased;
                                _ = perms.wait_cap_revoked(CAP_TERMINAL) => {
                                    // v3.1 #8: Active TERMINAL permission revocation MUST terminate
                                    // the session's entire process tree (unlike normal disconnect).
                                    let sid = attached_sid.lock().ok().and_then(|g| g.clone());
                                    if let Some(sid) = sid {
                                        tracing::warn!(session_id = %sid, "TERMINAL capability actively revoked; terminating process tree");
                                        terminals_for_revoke.kill_session_tree(&sid);
                                    } else {
                                        tracing::warn!("TERMINAL capability actively revoked before attach completed");
                                    }
                                    Ok(())
                                }
                                r = terminal::handle_host_stream_tracked(
                                    send,
                                    recv,
                                    ctx.terminals.clone(),
                                    Some(sid_for_handler),
                                ) => r,
                            }
                        } else {
                            terminal::handle_host_stream(send, recv, ctx.terminals.clone()).await
                        }
                    }
                    STREAM_FILE_TRANSFER => {
                        let Ok(_permit) = file_sem.try_acquire_owned() else {
                            let _ = file_transfer::write_error_response(&mut send, "file transfer concurrency limit reached").await;
                            return;
                        };
                        // R8: Bulk file transfer runs at lowest QUIC stream priority (-10).
                        let _ = send.set_priority(-10);
                        if ctx.reject_bulk_on_interactive {
                            let _ = file_transfer::write_error_response(&mut send, "bulk streams require qlink-bulk/2 connection").await;
                            return;
                        }
                        if !ctx.allow_file_transfer {
                            let _ = file_transfer::write_error_response(&mut send, "file transfer disabled on host").await;
                            return;
                        }
                        file_transfer::handle_host_stream_with_perms_paced(
                            send,
                            recv,
                            ctx.file_root.as_deref(),
                            ctx.session_perms.as_deref(),
                            ctx.bulk_pacer.as_ref(),
                        )
                        .await
                    }
                    STREAM_INPUT_V2 => {
                        // R8 + SEC-06: Dedicated v2.2 Input Bi-Stream runs at highest QUIC priority (+10),
                        // gated by CAP_CONTROL / CAP_GAMEPAD so `view_only` peers cannot inject input.
                        let _ = send.set_priority(10);
                        let allowed = ctx.session_perms.as_deref().is_none_or(|p| {
                            p.is_controller()
                                && (p.has_cap(qlink_proto::capability::CAP_CONTROL)
                                    || p.has_cap(qlink_proto::capability::CAP_GAMEPAD))
                        });
                        if !allowed {
                            tracing::warn!("Rejected STREAM_INPUT_V2 (0x04): missing CAP_CONTROL/CAP_GAMEPAD");
                            return;
                        }
                        let Ok(_single_permit) = input_v2_sem.try_acquire_owned() else {
                            tracing::warn!("Rejected duplicate STREAM_INPUT_V2 (0x04): single-active limit");
                            return;
                        };
                        if let Some(handler) = on_input {
                            handler(send, recv);
                        }
                        Ok(())
                    }
                    STREAM_AUDIO_V2 => {
                        // Dedicated v2.3 Ordered Audio Bi-Stream runs at high QUIC stream priority (+8).
                        let _ = send.set_priority(8);
                        let Ok(_single_permit) = audio_v2_sem.try_acquire_owned() else {
                            tracing::warn!("Rejected duplicate STREAM_AUDIO_V2 (0x05): single-active limit");
                            return;
                        };
                        if let Some(handler) = on_audio {
                            handler(send, recv);
                        }
                        Ok(())
                    }
                    other => {
                        tracing::warn!(stream_type = other, "unknown QUIC tool stream type");
                        Ok(())
                    }
                };
                if let Err(e) = res {
                    tracing::debug!(stream_type = kind[0], error = %e, "tool stream ended with error");
                }
            });
        }
    })
}

#[cfg(test)]
mod permission_tests {
    use super::SessionToolPermissions;

    #[test]
    fn file_tools_sessions_can_upload_without_control() {
        let perms = SessionToolPermissions::new(false);
        assert!(!perms.can_upload(), "a plain viewer must not upload");
        perms.set_file_tools(true);
        assert!(perms.can_upload(), "a file-tools viewer may upload");
        assert!(!perms.is_controller(), "file-tools must never hold control");
        perms.set_file_tools(false);
        assert!(!perms.can_upload(), "revoking file-tools restores download-only");
    }

    #[test]
    fn set_controller_respects_ceiling_mask_and_blocks_escalation() {
        use qlink_proto::capability::{
            CAP_CONTROL, CAP_FILE_DOWNLOAD, CAP_PORT_FORWARD, CAP_TERMINAL, CAP_VIEW,
        };
        // ViewOnly ceiling: cannot claim control or gain CAP_CONTROL/CAP_TERMINAL/CAP_PORT_FORWARD.
        let view_only = SessionToolPermissions::new(false);
        view_only.set_ceiling_mask(CAP_VIEW);
        assert!(!view_only.can_claim_control());
        view_only.set_controller(true);
        assert!(!view_only.is_controller());
        assert!(view_only.has_cap(CAP_VIEW));
        assert!(!view_only.has_cap(CAP_CONTROL));
        assert!(!view_only.has_cap(CAP_TERMINAL));
        assert!(!view_only.has_cap(CAP_PORT_FORWARD));

        // Support ceiling (CAP_VIEW | CAP_CONTROL | CAP_FILE_DOWNLOAD): claiming control stays within ceiling.
        let support = SessionToolPermissions::new(false);
        support.set_ceiling_mask(CAP_VIEW | CAP_CONTROL | CAP_FILE_DOWNLOAD);
        assert!(support.can_claim_control());
        support.set_controller(true);
        assert!(support.is_controller());
        assert!(support.has_cap(CAP_CONTROL));
        assert!(!support.has_cap(CAP_TERMINAL), "ceiling must strip CAP_TERMINAL");
        assert!(!support.has_cap(CAP_PORT_FORWARD), "ceiling must strip CAP_PORT_FORWARD");
    }
}
