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
use std::sync::Arc;

pub const STREAM_PORT_FORWARD: u8 = 0x01;
pub const STREAM_TERMINAL: u8 = 0x02;
pub const STREAM_FILE_TRANSFER: u8 = 0x03;
/// Dedicated high-priority (+10) v2.2 input Bi-Stream handled by `qlink-core::host`.
pub const STREAM_INPUT_V2: u8 = 0x04;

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
}

impl Default for ToolHostContext {
    fn default() -> Self {
        Self {
            terminals: Arc::new(terminal::TerminalRegistry::new()),
            file_root: None,
            allow_port_forward: true,
            allow_remote_shell: true,
            allow_file_transfer: true,
        }
    }
}

impl ToolHostContext {
    pub fn with_file_root(mut self, root: PathBuf) -> Self {
        self.file_root = Some(root);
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
                        port_forward::handle_host_stream(send, recv).await
                    }
                    STREAM_TERMINAL => {
                        let _ = send.set_priority(-2);
                        if !ctx.allow_remote_shell {
                            let _ = terminal::write_error_frame(&mut send, "remote terminal disabled on host").await;
                            return;
                        }
                        terminal::handle_host_stream(send, recv, ctx.terminals.clone()).await
                    }
                    STREAM_FILE_TRANSFER => {
                        // R8: Bulk file transfer runs at lowest QUIC stream priority (-10).
                        let _ = send.set_priority(-10);
                        if !ctx.allow_file_transfer {
                            let _ = file_transfer::write_error_response(&mut send, "file transfer disabled on host").await;
                            return;
                        }
                        file_transfer::handle_host_stream(send, recv, ctx.file_root.as_deref()).await
                    }
                    STREAM_INPUT_V2 => {
                        // R8: Dedicated v2.2 Input Bi-Stream runs at highest QUIC stream priority (+10).
                        let _ = send.set_priority(10);
                        if let Some(handler) = on_input {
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
