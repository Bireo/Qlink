//! Independent Cloudflare Worker WebSocket binary relay transport (Tier 3A).
//!
//! Connects directly to an Aliyun-signed `RelayGrant.relay_tls_addr` URL (`wss://.../ws-relay?...`),
//! feeding incoming raw E2EE QUIC datagrams into `MuxHandle`'s `ws_inbound_tx` and stripping the
//! 17-byte `[0x05 | sid16]` signaling-mux header on outbound frames.

use crate::signaling::{
    open_proxied_tcp, parse_proxy_env, parse_ws_host_port, SignalSender, MAGIC_WS_RELAY,
    WS_RELAY_HEADER_LEN,
};
use anyhow::{anyhow, Result};
use bytes::Bytes;
use futures_util::{SinkExt, StreamExt};
use std::time::Duration;
use tokio::sync::mpsc;
use tokio_tungstenite::tungstenite::Message;

const CF_RELAY_OUT_CAP: usize = 256;

pub struct CfRelayHandle {
    pub sender: SignalSender,
    writer_abort: tokio::task::AbortHandle,
    reader_abort: tokio::task::AbortHandle,
}

impl CfRelayHandle {
    /// Immediately aborts the background WebSocket reader/writer tasks.
    pub fn close(&self) {
        self.writer_abort.abort();
        self.reader_abort.abort();
    }
}

impl Drop for CfRelayHandle {
    fn drop(&mut self) {
        self.close();
    }
}

pub fn build_cf_role_url(base_signed_url: &str, role: char) -> String {
    // V2 role+cap-bound signed URLs already include `?role=...` or `&role=...`; keep verbatim
    // so we never break the HMAC signature or append a duplicate `&role=`.
    if let Some((_, query)) = base_signed_url.split_once('?') {
        if query.split('&').any(|kv| kv.starts_with("role=")) {
            return base_signed_url.to_string();
        }
    }
    let sep = if base_signed_url.contains('?') { '&' } else { '?' };
    format!("{base_signed_url}{sep}role={role}")
}

/// Redacts `sig=...` query values before logging or returning diagnostics.
pub fn redact_cf_url_for_log(url: &str) -> String {
    let Some((base, query)) = url.split_once('?') else {
        return url.to_string();
    };
    let redacted_query = query
        .split('&')
        .map(|kv| {
            if kv.starts_with("sig=") {
                "sig=<redacted>"
            } else {
                kv
            }
        })
        .collect::<Vec<_>>()
        .join("&");
    format!("{base}?{redacted_query}")
}

/// Dials the independent CF WS relay endpoint with a strict connect timeout (`900ms` recommended)
/// so callers immediately fail over to Aliyun UDP Relay if CF is unreachable or slow.
pub async fn connect_cf_ws_relay(
    base_signed_url: &str,
    role: char,
    connect_timeout: Duration,
    inbound_tx: mpsc::Sender<Vec<u8>>,
    mux_on_close: Option<crate::mux::MuxHandle>,
) -> Result<CfRelayHandle> {
    let trimmed = base_signed_url.trim();
    if trimmed.is_empty() {
        return Err(anyhow!("empty cf relay url"));
    }
    let url = build_cf_role_url(trimmed, role);
    let _ = rustls::crypto::ring::default_provider().install_default();
    let (ws_stream, _) = if let (Some(proxy), Some((thost, tport))) =
        (parse_proxy_env(&url), parse_ws_host_port(&url))
    {
        tokio::time::timeout(connect_timeout, async {
            let tcp = open_proxied_tcp(&proxy, &thost, tport).await?;
            tokio_tungstenite::client_async_tls(&url, tcp)
                .await
                .map_err(|e| anyhow!("proxied CF relay WS handshake failed: {e}"))
        })
        .await
        .map_err(|_| anyhow!("CF relay proxy WS connect timeout"))??
    } else {
        tokio::time::timeout(
            connect_timeout,
            tokio_tungstenite::connect_async_with_config(&url, None, true),
        )
        .await
        .map_err(|_| anyhow!("CF relay WS connect timeout"))?
        .map_err(|e| anyhow!("CF relay WS connect failed: {e}"))?
    };

    let (mut write, mut read) = ws_stream.split();
    let (tx_out, mut rx_out) = mpsc::channel::<Bytes>(CF_RELAY_OUT_CAP);

    let writer = tokio::spawn(async move {
        while let Some(frame) = rx_out.recv().await {
            // Strip `[MAGIC_WS_RELAY | sid16]` added by `SignalSender::try_send_ws_relay` so CF only carries raw QUIC bytes.
            // Zero-copy `Bytes::slice` directly feeds `tungstenite::Message::Binary(Bytes)`.
            let payload = if frame.len() > WS_RELAY_HEADER_LEN && frame[0] == MAGIC_WS_RELAY {
                frame.slice(WS_RELAY_HEADER_LEN..)
            } else {
                frame
            };
            if write.send(Message::Binary(payload)).await.is_err() {
                break;
            }
        }
    });

    let reader = tokio::spawn(async move {
        while let Some(Ok(msg)) = read.next().await {
            match msg {
                Message::Binary(data) if !data.is_empty() => {
                    let _ = inbound_tx.try_send(data.to_vec());
                }
                Message::Close(_) => break,
                _ => {}
            }
        }
        if let Some(mux) = mux_on_close {
            mux.set_ws_relay(None);
        }
    });

    Ok(CfRelayHandle {
        sender: SignalSender::from_bytes_channel(tx_out),
        writer_abort: writer.abort_handle(),
        reader_abort: reader.abort_handle(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::net::TcpListener;

    #[tokio::test]
    async fn cf_ws_relay_strips_mux_header_and_forwards_binary_datagrams() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let echo_srv = tokio::spawn(async move {
            let (tcp, _) = listener.accept().await.unwrap();
            let mut ws = tokio_tungstenite::accept_async(tcp).await.unwrap();
            if let Some(Ok(Message::Binary(b))) = ws.next().await {
                assert_eq!(&b[..], b"quic-encrypted-payload");
                let _ = ws.send(Message::Binary(b"peer-reply".to_vec().into())).await;
            }
        });

        let (in_tx, mut in_rx) = mpsc::channel::<Vec<u8>>(8);
        let url = format!("ws://{addr}/ws-relay?sid=0123456789abcdef&exp=9999999999&sig=00");
        let handle = connect_cf_ws_relay(&url, 'v', Duration::from_secs(2), in_tx, None)
            .await
            .unwrap();
        assert!(handle
            .sender
            .try_send_ws_relay(&[0x41; 16], b"quic-encrypted-payload"));
        let got = tokio::time::timeout(Duration::from_secs(2), in_rx.recv())
            .await
            .unwrap()
            .unwrap();
        assert_eq!(got, b"peer-reply");
        let _ = echo_srv.await;
    }

    #[tokio::test]
    async fn cf_ws_relay_bytes_zero_copy_strips_header_without_realloc() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let echo_srv = tokio::spawn(async move {
            let (tcp, _) = listener.accept().await.unwrap();
            let mut ws = tokio_tungstenite::accept_async(tcp).await.unwrap();
            if let Some(Ok(Message::Binary(b))) = ws.next().await {
                assert_eq!(&b[..], b"zero-copy-quic-gso-frame");
                let _ = ws.send(Message::Binary(Bytes::from_static(b"ok"))).await;
            }
        });

        let (in_tx, mut in_rx) = mpsc::channel::<Vec<u8>>(8);
        let url = format!("ws://{addr}/ws-relay?sid=0123456789abcdef&exp=9999999999&sig=00");
        let handle = connect_cf_ws_relay(&url, 'h', Duration::from_secs(2), in_tx, None)
            .await
            .unwrap();
        assert!(handle
            .sender
            .try_send_ws_relay_bytes(&[0x77; 16], Bytes::from_static(b"zero-copy-quic-gso-frame")));
        let got = tokio::time::timeout(Duration::from_secs(2), in_rx.recv())
            .await
            .unwrap()
            .unwrap();
        assert_eq!(got, b"ok");
        let _ = echo_srv.await;
    }

    #[test]
    fn build_cf_role_url_keeps_v2_role_bound_urls_verbatim_and_appends_for_v1() {
        let v2_host =
            "wss://relay.example.com/ws-relay?sid=0123456789abcdef&role=h&exp=1799999999&cap=10240&sig=deadbeef";
        assert_eq!(build_cf_role_url(v2_host, 'h'), v2_host);
        assert_eq!(build_cf_role_url(v2_host, 'v'), v2_host);

        let v2_first =
            "wss://relay.example.com/ws-relay?role=v&sid=0123456789abcdef&exp=1799999999&sig=deadbeef";
        assert_eq!(build_cf_role_url(v2_first, 'v'), v2_first);

        let v1_with_query = "wss://relay.example.com/ws-relay?sid=0123456789abcdef&exp=1799999999&sig=deadbeef";
        assert_eq!(
            build_cf_role_url(v1_with_query, 'v'),
            format!("{v1_with_query}&role=v")
        );

        let v1_no_query = "wss://relay.example.com/ws-relay";
        assert_eq!(
            build_cf_role_url(v1_no_query, 'h'),
            "wss://relay.example.com/ws-relay?role=h"
        );

        let redacted = redact_cf_url_for_log(v2_host);
        assert!(!redacted.contains("deadbeef"));
        assert!(redacted.contains("sig=<redacted>"));
        assert!(redacted.contains("role=h"));
    }

    #[tokio::test]
    async fn cf_ws_relay_reader_exit_clears_stale_mux_ws_relay() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let (close_tx, close_rx) = tokio::sync::oneshot::channel::<()>();
        let srv = tokio::spawn(async move {
            let (tcp, _) = listener.accept().await.unwrap();
            let mut ws = tokio_tungstenite::accept_async(tcp).await.unwrap();
            let _ = close_rx.await;
            let _ = ws.send(Message::Close(None)).await;
        });

        let (_mux_sock, mux, _channels) = crate::mux::bind_mux_socket(0).unwrap();
        let url = format!("ws://{addr}/ws-relay?sid=0123456789abcdef&exp=9999999999&sig=00");
        let handle = connect_cf_ws_relay(
            &url,
            'v',
            Duration::from_secs(2),
            mux.ws_inbound_sender(),
            Some(mux.clone()),
        )
        .await
        .unwrap();
        mux.set_ws_relay(Some(crate::mux::WsRelayRoute {
            sig_tx: handle.sender.clone(),
            session_id_16: [0x11; 16],
            virtual_peer: crate::mux::RELAY_VIRTUAL_PEER_V4,
        }));
        assert!(mux.has_ws_relay());

        let _ = close_tx.send(());
        let deadline = tokio::time::Instant::now() + Duration::from_secs(2);
        while mux.has_ws_relay() && tokio::time::Instant::now() < deadline {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        assert!(
            !mux.has_ws_relay(),
            "CF WS reader exit on Close must clear mux ws_relay so has_ws_relay() never stays stale"
        );
        let _ = srv.await;
    }
}
