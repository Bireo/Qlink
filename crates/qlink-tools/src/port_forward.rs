//! Zero-overhead QUIC Port Mapping (内网穿透).
//!
//! Each accepted local TCP connection maps 1:1 to a dedicated E2EE QUIC Bi-Stream.
//! QUIC provides native per-stream flow control, congestion control, and FIN/RESET
//! propagation with zero custom framing overhead once the tiny connect header completes.

use crate::STREAM_PORT_FORWARD;
use anyhow::{anyhow, Context, Result};
use std::net::{IpAddr, SocketAddr};
use std::pin::Pin;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::task::{Context as TaskContext, Poll};
use std::time::Duration;
use tokio::io::{AsyncRead, AsyncWrite, ReadBuf};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::oneshot;

const STATUS_OK: u8 = 0x00;
const STATUS_ERR: u8 = 0x01;
pub const MAX_CONCURRENT_FORWARDS: usize = 64;
pub const DEFAULT_FORWARD_CONNECT_TIMEOUT: Duration = Duration::from_secs(10);

static ACTIVE_FORWARDS: AtomicUsize = AtomicUsize::new(0);

/// Host-side destination allowlist & concurrency boundary for port forwarding (v2.0 M1).
#[derive(Clone, Debug)]
pub struct PortForwardPolicy {
    pub allow_loopback: bool,
    pub allow_private_lan: bool,
    /// Optional explicit allowlist of `host` or `host:port` entries (bypasses default blocks except invalid port).
    pub allowed_targets: Vec<String>,
    pub max_concurrent: usize,
}

impl Default for PortForwardPolicy {
    fn default() -> Self {
        Self {
            allow_loopback: true,
            allow_private_lan: false,
            allowed_targets: Vec::new(),
            max_concurrent: MAX_CONCURRENT_FORWARDS,
        }
    }
}

fn is_cloud_metadata_or_link_local(host: &str, ip: Option<IpAddr>) -> bool {
    let lc = host.trim().to_ascii_lowercase();
    if lc == "metadata.google.internal" || lc == "metadata" || lc == "169.254.169.254" || lc == "169.254.170.2" {
        return true;
    }
    match ip {
        Some(IpAddr::V4(v4)) => v4.is_link_local() || v4.is_unspecified() || v4.is_multicast(),
        Some(IpAddr::V6(v6)) => {
            v6.is_unspecified()
                || v6.is_multicast()
                || (v6.segments()[0] & 0xffc0) == 0xfe80
                || v6.to_string().eq_ignore_ascii_case("fd00:ec2::254")
        }
        None => false,
    }
}

/// Validates a port-forward destination against Host security policy before opening TCP.
pub fn validate_forward_target(host: &str, port: u16, policy: &PortForwardPolicy) -> Result<()> {
    let trimmed = host.trim();
    if trimmed.is_empty() || trimmed.len() > 255 || port == 0 {
        return Err(anyhow!("invalid port-forward target '{host}:{port}'"));
    }
    let spec = format!("{trimmed}:{port}");
    if policy
        .allowed_targets
        .iter()
        .any(|a| a.eq_ignore_ascii_case(trimmed) || a.eq_ignore_ascii_case(&spec))
    {
        return Ok(());
    }
    let parsed_ip = trimmed.parse::<IpAddr>().ok();
    if is_cloud_metadata_or_link_local(trimmed, parsed_ip) {
        return Err(anyhow!("port-forward blocked: cloud metadata/link-local target '{trimmed}' denied"));
    }
    let is_loopback = trimmed.eq_ignore_ascii_case("localhost")
        || parsed_ip.is_some_and(|ip| ip.is_loopback());
    if is_loopback {
        if policy.allow_loopback {
            return Ok(());
        }
        return Err(anyhow!("port-forward blocked: loopback target '{trimmed}' denied by policy"));
    }
    if let Some(ip) = parsed_ip {
        let is_private = match ip {
            IpAddr::V4(v4) => v4.is_private(),
            IpAddr::V6(v6) => (v6.segments()[0] & 0xfe00) == 0xfc00,
        };
        if is_private && !policy.allow_private_lan {
            return Err(anyhow!(
                "port-forward blocked: private LAN target '{trimmed}' requires explicit allowlist"
            ));
        }
    }
    Ok(())
}

struct ActiveForwardGuard;
impl Drop for ActiveForwardGuard {
    fn drop(&mut self) {
        ACTIVE_FORWARDS.fetch_sub(1, Ordering::AcqRel);
    }
}

/// Wraps a `quinn` `(SendStream, RecvStream)` pair as a single `AsyncRead + AsyncWrite`
/// so we can run `tokio::io::copy_bidirectional` natively with zero extra buffering.
pub struct QuicBiStream {
    pub send: quinn::SendStream,
    pub recv: quinn::RecvStream,
}

impl AsyncRead for QuicBiStream {
    fn poll_read(
        mut self: Pin<&mut Self>,
        cx: &mut TaskContext<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<std::io::Result<()>> {
        Pin::new(&mut self.recv).poll_read(cx, buf)
    }
}

impl AsyncWrite for QuicBiStream {
    fn poll_write(
        mut self: Pin<&mut Self>,
        cx: &mut TaskContext<'_>,
        buf: &[u8],
    ) -> Poll<std::io::Result<usize>> {
        Pin::new(&mut self.send)
            .poll_write(cx, buf)
            .map_err(|e| std::io::Error::new(std::io::ErrorKind::BrokenPipe, e))
    }

    fn poll_flush(
        mut self: Pin<&mut Self>,
        cx: &mut TaskContext<'_>,
    ) -> Poll<std::io::Result<()>> {
        Pin::new(&mut self.send).poll_flush(cx)
    }

    fn poll_shutdown(
        mut self: Pin<&mut Self>,
        cx: &mut TaskContext<'_>,
    ) -> Poll<std::io::Result<()>> {
        Pin::new(&mut self.send).poll_shutdown(cx)
    }
}

pub(crate) async fn write_connect_err(send: &mut quinn::SendStream, msg: &str) -> Result<()> {
    let bytes = msg.as_bytes();
    let len = bytes.len().min(u16::MAX as usize) as u16;
    send.write_all(&[STATUS_ERR]).await?;
    send.write_all(&len.to_be_bytes()).await?;
    send.write_all(&bytes[..len as usize]).await?;
    let _ = send.finish();
    Ok(())
}

/// Host-side handler for an incoming `STREAM_PORT_FORWARD` (`0x01`) Bi-Stream.
pub async fn handle_host_stream(
    send: quinn::SendStream,
    recv: quinn::RecvStream,
) -> Result<()> {
    handle_host_stream_with_policy(send, recv, &PortForwardPolicy::default()).await
}

/// Host-side handler enforcing destination allowlist, concurrency cap, and connect timeout.
pub async fn handle_host_stream_with_policy(
    mut send: quinn::SendStream,
    mut recv: quinn::RecvStream,
    policy: &PortForwardPolicy,
) -> Result<()> {
    let mut len_buf = [0u8; 2];
    recv.read_exact(&mut len_buf).await?;
    let host_len = u16::from_be_bytes(len_buf) as usize;
    if host_len == 0 || host_len > 255 {
        write_connect_err(&mut send, "invalid target host length").await?;
        return Err(anyhow!("invalid target host length: {host_len}"));
    }

    let mut host_bytes = vec![0u8; host_len];
    recv.read_exact(&mut host_bytes).await?;
    let target_host = String::from_utf8(host_bytes).context("target host is not valid UTF-8")?;

    let mut port_buf = [0u8; 2];
    recv.read_exact(&mut port_buf).await?;
    let target_port = u16::from_be_bytes(port_buf);

    if let Err(e) = validate_forward_target(&target_host, target_port, policy) {
        write_connect_err(&mut send, &e.to_string()).await?;
        return Err(e);
    }

    let prev = ACTIVE_FORWARDS.fetch_add(1, Ordering::AcqRel);
    let _guard = ActiveForwardGuard;
    if prev >= policy.max_concurrent.max(1) {
        let msg = format!(
            "port-forward concurrency limit reached (max {})",
            policy.max_concurrent.max(1)
        );
        write_connect_err(&mut send, &msg).await?;
        return Err(anyhow!(msg));
    }

    let target_spec = format!("{target_host}:{target_port}");
    tracing::debug!(target = %target_spec, "Host opening forwarded TCP connection");

    let mut tcp = match tokio::time::timeout(
        DEFAULT_FORWARD_CONNECT_TIMEOUT,
        TcpStream::connect(&target_spec),
    )
    .await
    {
        Ok(Ok(s)) => s,
        Ok(Err(e)) => {
            write_connect_err(&mut send, &format!("TCP connect to {target_spec} failed: {e}")).await?;
            return Err(e.into());
        }
        Err(_) => {
            let msg = format!("TCP connect to {target_spec} timed out");
            write_connect_err(&mut send, &msg).await?;
            return Err(anyhow!(msg));
        }
    };
    let _ = tcp.set_nodelay(true);

    // Send STATUS_OK to Viewer so it begins bidirectional piping.
    send.write_all(&[STATUS_OK]).await?;

    let mut quic_bi = QuicBiStream { send, recv };
    let (to_tcp, to_quic) = tokio::io::copy_bidirectional(&mut tcp, &mut quic_bi).await?;
    tracing::debug!(
        target = %target_spec,
        bytes_to_tcp = to_tcp,
        bytes_to_quic = to_quic,
        "Port-forward tunnel closed cleanly"
    );
    Ok(())
}

/// Active local TCP listener forwarding every accepted connection over QUIC to `(remote_host, remote_port)`.
pub struct PortForwardHandle {
    local_addr: SocketAddr,
    remote_host: String,
    remote_port: u16,
    shutdown_tx: Option<oneshot::Sender<()>>,
    task: tokio::task::JoinHandle<()>,
}

impl PortForwardHandle {
    pub fn local_addr(&self) -> SocketAddr {
        self.local_addr
    }

    pub fn remote_target(&self) -> String {
        format!("{}:{}", self.remote_host, self.remote_port)
    }

    pub fn stop(mut self) {
        if let Some(tx) = self.shutdown_tx.take() {
            let _ = tx.send(());
        }
        self.task.abort();
    }
}

impl Drop for PortForwardHandle {
    fn drop(&mut self) {
        if let Some(tx) = self.shutdown_tx.take() {
            let _ = tx.send(());
        }
        self.task.abort();
    }
}

/// Parses a `LOCAL_PORT:REMOTE_HOST:REMOTE_PORT` or `LOCAL_ADDR:LOCAL_PORT:REMOTE_HOST:REMOTE_PORT` spec.
///
/// Examples:
/// - `18080:127.0.0.1:8080` -> `127.0.0.1:18080` -> `("127.0.0.1", 8080)`
/// - `0.0.0.0:18080:127.0.0.1:8080` -> `0.0.0.0:18080` -> `("127.0.0.1", 8080)`
pub fn parse_forward_spec(spec: &str) -> Result<(SocketAddr, String, u16)> {
    let parts: Vec<&str> = spec.split(':').collect();
    match parts.as_slice() {
        [local_port, remote_host, remote_port] => {
            let lp: u16 = local_port.parse().context("invalid local port")?;
            let rp: u16 = remote_port.parse().context("invalid remote port")?;
            let bind: SocketAddr = format!("127.0.0.1:{lp}").parse()?;
            Ok((bind, (*remote_host).to_string(), rp))
        }
        [local_ip, local_port, remote_host, remote_port] => {
            let lp: u16 = local_port.parse().context("invalid local port")?;
            let rp: u16 = remote_port.parse().context("invalid remote port")?;
            let bind: SocketAddr = format!("{local_ip}:{lp}").parse()?;
            Ok((bind, (*remote_host).to_string(), rp))
        }
        _ => Err(anyhow!(
            "invalid forward spec '{spec}'; expected LOCAL_PORT:REMOTE_HOST:REMOTE_PORT"
        )),
    }
}

/// Starts a Viewer-side local TCP listener that tunnels every connection over E2EE QUIC to the Host.
pub async fn start_local_port_forward(
    conn: quinn::Connection,
    bind_addr: SocketAddr,
    remote_host: String,
    remote_port: u16,
) -> Result<PortForwardHandle> {
    if remote_host.is_empty() || remote_host.len() > 255 {
        return Err(anyhow!("remote_host length must be 1..=255"));
    }
    let listener = TcpListener::bind(bind_addr)
        .await
        .with_context(|| format!("failed to bind local forward port {bind_addr}"))?;
    let local_addr = listener.local_addr()?;
    let (shutdown_tx, mut shutdown_rx) = oneshot::channel::<()>();

    let host_clone = remote_host.clone();
    let task = tokio::spawn(async move {
        loop {
            tokio::select! {
                _ = &mut shutdown_rx => break,
                accepted = listener.accept() => {
                    let (mut tcp, peer) = match accepted {
                        Ok(pair) => pair,
                        Err(e) => {
                            tracing::warn!(error = %e, "port-forward listener accept error");
                            break;
                        }
                    };
                    let _ = tcp.set_nodelay(true);
                    let conn = conn.clone();
                    let target_host = host_clone.clone();
                    tokio::spawn(async move {
                        if let Err(e) = bridge_single_tcp(conn, &mut tcp, &target_host, remote_port).await {
                            tracing::debug!(peer = %peer, error = %e, "forwarded TCP connection ended");
                        }
                    });
                }
            }
        }
    });

    Ok(PortForwardHandle {
        local_addr,
        remote_host,
        remote_port,
        shutdown_tx: Some(shutdown_tx),
        task,
    })
}

async fn bridge_single_tcp(
    conn: quinn::Connection,
    tcp: &mut TcpStream,
    remote_host: &str,
    remote_port: u16,
) -> Result<()> {
    let (mut send, mut recv) = conn.open_bi().await?;

    // Header: [STREAM_PORT_FORWARD][u16 host_len][host][u16 remote_port]
    let host_bytes = remote_host.as_bytes();
    let mut hdr = Vec::with_capacity(1 + 2 + host_bytes.len() + 2);
    hdr.push(STREAM_PORT_FORWARD);
    hdr.extend_from_slice(&(host_bytes.len() as u16).to_be_bytes());
    hdr.extend_from_slice(host_bytes);
    hdr.extend_from_slice(&remote_port.to_be_bytes());
    send.write_all(&hdr).await?;

    // Read 1-byte connect status from Host
    let mut status = [0u8; 1];
    recv.read_exact(&mut status).await?;
    if status[0] != STATUS_OK {
        let mut len_buf = [0u8; 2];
        recv.read_exact(&mut len_buf).await?;
        let err_len = u16::from_be_bytes(len_buf) as usize;
        let mut err_bytes = vec![0u8; err_len];
        recv.read_exact(&mut err_bytes).await?;
        let msg = String::from_utf8_lossy(&err_bytes).into_owned();
        return Err(anyhow!("remote host rejected forward: {msg}"));
    }

    let mut quic_bi = QuicBiStream { send, recv };
    let _ = tokio::io::copy_bidirectional(tcp, &mut quic_bi).await?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn port_forward_policy_blocks_metadata_and_private_lan_by_default() {
        let policy = PortForwardPolicy::default();
        assert!(validate_forward_target("127.0.0.1", 8080, &policy).is_ok());
        assert!(validate_forward_target("169.254.169.254", 80, &policy).is_err());
        assert!(validate_forward_target("metadata.google.internal", 80, &policy).is_err());
        assert!(validate_forward_target("192.168.1.10", 22, &policy).is_err());
        assert!(validate_forward_target("10.0.0.5", 3389, &policy).is_err());

        let mut allow_pol = policy.clone();
        allow_pol.allowed_targets.push("192.168.1.10:22".into());
        assert!(validate_forward_target("192.168.1.10", 22, &allow_pol).is_ok());
        assert!(validate_forward_target("192.168.1.10", 3389, &allow_pol).is_err());
    }
}
