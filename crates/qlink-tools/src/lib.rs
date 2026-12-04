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
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Arc;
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
pub struct SessionToolPermissions {
    is_controller: AtomicBool,
    /// File-transfer-only session (`qlink-file/1` ALPN): may upload/download but never inject
    /// input, open terminals/port-forwards, or hold the controller lease.
    file_tools: AtomicBool,
    revoke_notify: Notify,
    rejected_viewer_ops: AtomicU64,
}

impl SessionToolPermissions {
    pub fn new(is_controller: bool) -> Arc<Self> {
        Arc::new(Self {
            is_controller: AtomicBool::new(is_controller),
            file_tools: AtomicBool::new(false),
            revoke_notify: Notify::new(),
            rejected_viewer_ops: AtomicU64::new(0),
        })
    }

    #[inline]
    pub fn is_controller(&self) -> bool {
        self.is_controller.load(Ordering::Acquire)
    }

    /// Enables the file-transfer-only capability set (upload/download without control rights).
    #[inline]
    pub fn set_file_tools(&self, enabled: bool) {
        self.file_tools.store(enabled, Ordering::Release);
    }

    #[inline]
    pub fn is_file_tools(&self) -> bool {
        self.file_tools.load(Ordering::Acquire)
    }

    /// File upload is allowed for the controller and for file-transfer-only sessions.
    #[inline]
    pub fn can_upload(&self) -> bool {
        self.is_controller() || self.is_file_tools()
    }

    pub fn set_controller(&self, controller: bool) {
        let prev = self.is_controller.swap(controller, Ordering::AcqRel);
        if prev && !controller {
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

    #[inline]
    pub fn rejected_count(&self) -> u64 {
        self.rejected_viewer_ops.load(Ordering::Acquire)
    }
}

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

    #[inline]
    fn is_controller_allowed(&self) -> bool {
        self.session_perms
            .as_ref()
            .map(|p| p.is_controller())
            .unwrap_or(true)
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
        loop {
            let (mut send, mut recv) = match conn.accept_bi().await {
                Ok(pair) => pair,
                Err(e) => {
                    tracing::debug!(error = %e, "Host tool dispatcher exiting (QUIC connection closed)");
                    break;
                }
            };
            let ctx = ctx.clone();
            let on_input = on_input_stream.clone();
            let on_audio = on_audio_stream.clone();
            tokio::spawn(async move {
                let mut kind = [0u8; 1];
                if let Err(e) = recv.read_exact(&mut kind).await {
                    tracing::debug!(error = %e, "failed to read QUIC tool stream discriminator");
                    return;
                }
                let res: Result<()> = match kind[0] {
                    STREAM_PORT_FORWARD => {
                        let _ = send.set_priority(-5);
                        if !ctx.allow_port_forward {
                            let _ = port_forward::write_connect_err(&mut send, "port forwarding disabled on host").await;
                            return;
                        }
                        if !ctx.is_controller_allowed() {
                            if let Some(ref p) = ctx.session_perms {
                                p.record_rejected();
                            }
                            tracing::warn!("Protocol-layer role gate rejected Viewer port-forward attempt (INP-16)");
                            let _ = port_forward::write_connect_err(&mut send, "viewer role cannot open port forwarding").await;
                            return;
                        }
                        if let Some(ref perms) = ctx.session_perms {
                            tokio::select! {
                                biased;
                                _ = perms.wait_demoted() => {
                                    tracing::info!("Session demoted to Viewer; terminating active port-forward stream (VIEW-06)");
                                    Ok(())
                                }
                                r = port_forward::handle_host_stream(send, recv) => r,
                            }
                        } else {
                            port_forward::handle_host_stream(send, recv).await
                        }
                    }
                    STREAM_TERMINAL => {
                        let _ = send.set_priority(-2);
                        if !ctx.allow_remote_shell {
                            let _ = terminal::write_error_frame(&mut send, "remote terminal disabled on host").await;
                            return;
                        }
                        if !ctx.is_controller_allowed() {
                            if let Some(ref p) = ctx.session_perms {
                                p.record_rejected();
                            }
                            tracing::warn!("Protocol-layer role gate rejected Viewer remote terminal attempt (INP-16)");
                            let _ = terminal::write_error_frame(&mut send, "viewer role cannot open remote terminal").await;
                            return;
                        }
                        if let Some(ref perms) = ctx.session_perms {
                            tokio::select! {
                                biased;
                                _ = perms.wait_demoted() => {
                                    tracing::info!("Session demoted to Viewer; terminating active remote terminal stream (VIEW-06)");
                                    Ok(())
                                }
                                r = terminal::handle_host_stream(send, recv, ctx.terminals.clone()) => r,
                            }
                        } else {
                            terminal::handle_host_stream(send, recv, ctx.terminals.clone()).await
                        }
                    }
                    STREAM_FILE_TRANSFER => {
                        // R8: Bulk file transfer runs at lowest QUIC stream priority (-10).
                        let _ = send.set_priority(-10);
                        if !ctx.allow_file_transfer {
                            let _ = file_transfer::write_error_response(&mut send, "file transfer disabled on host").await;
                            return;
                        }
                        file_transfer::handle_host_stream_with_perms(
                            send,
                            recv,
                            ctx.file_root.as_deref(),
                            ctx.session_perms.as_deref(),
                        )
                        .await
                    }
                    STREAM_INPUT_V2 => {
                        // R8: Dedicated v2.2 Input Bi-Stream runs at highest QUIC stream priority (+10).
                        let _ = send.set_priority(10);
                        if let Some(handler) = on_input {
                            handler(send, recv);
                        }
                        Ok(())
                    }
                    STREAM_AUDIO_V2 => {
                        // Dedicated v2.3 Ordered Audio Bi-Stream runs at high QUIC stream priority (+8).
                        let _ = send.set_priority(8);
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
}
