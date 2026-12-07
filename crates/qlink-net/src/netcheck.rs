//! M4 Multi-Region Relay Netcheck & RTT Ranking (`qlink-net::netcheck`, Tailscale `net/netcheck` parity).
//!
//! Concurrently probes candidate regional relay nodes (UDP STUN/Echo ping with TCP connect RTT
//! fallback when UDP is blocked) so Qlink always selects the lowest-latency relay region instead
//! of relying on a single hardcoded endpoint.

use crate::stun;
use rand::RngCore;
use serde::{Deserialize, Serialize};
use std::net::SocketAddr;
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};
use tokio::net::{lookup_host, TcpStream, UdpSocket};

const NETCHECK_CACHE_TTL: Duration = Duration::from_secs(600);

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct RelayNodeSpec {
    pub region: String,
    pub udp_addr: String,
    pub tls_url: Option<String>,
    /// Optional administrative latency penalty (ms) for cost-tier steering (e.g. CF vs Aliyun).
    #[serde(default)]
    pub priority_bias_ms: f64,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct RelayNodeScore {
    pub region: String,
    pub udp_addr: String,
    pub tls_url: Option<String>,
    pub udp_rtt_ms: Option<f64>,
    pub tcp_rtt_ms: Option<f64>,
    pub effective_score_ms: f64,
}

impl RelayNodeScore {
    pub fn is_reachable(&self) -> bool {
        self.udp_rtt_ms.is_some() || self.tcp_rtt_ms.is_some()
    }
}

struct CachedNetcheck {
    cached_at: Instant,
    fingerprint: u64,
    scores: Vec<RelayNodeScore>,
}

static NETCHECK_CACHE: OnceLock<Mutex<Option<CachedNetcheck>>> = OnceLock::new();

fn cache() -> &'static Mutex<Option<CachedNetcheck>> {
    NETCHECK_CACHE.get_or_init(|| Mutex::new(None))
}

/// Invalidates cached relay netcheck results (call on `netmon` network change!).
pub fn invalidate_netcheck_cache() {
    if let Ok(mut g) = cache().lock() {
        *g = None;
    }
}

/// Probes a single relay node over UDP (RFC 5389 STUN Binding Request on its STUN/UDP port)
/// and optionally TCP connect RTT when UDP times out or `tls_url` is provided.
async fn probe_single_node(spec: RelayNodeSpec, timeout: Duration) -> RelayNodeScore {
    let resolved_udp: Option<SocketAddr> = if let Ok(sa) = spec.udp_addr.parse::<SocketAddr>() {
        Some(sa)
    } else {
        tokio::time::timeout(Duration::from_millis(400), lookup_host(&spec.udp_addr))
            .await
            .ok()
            .and_then(|r| r.ok())
            .and_then(|mut it| it.next())
    };

    let mut udp_rtt_ms = None;
    if let Some(target) = resolved_udp {
        if let Ok(sock) = UdpSocket::bind(if target.is_ipv4() {
            "0.0.0.0:0"
        } else {
            "[::]:0"
        })
        .await
        {
            let mut tx_id = [0u8; 12];
            rand::thread_rng().fill_bytes(&mut tx_id);
            let req = stun::build_binding_request(tx_id);
            let t0 = Instant::now();
            if sock.send_to(&req, target).await.is_ok() {
                let mut buf = [0u8; 256];
                if let Ok(Ok((n, _))) = tokio::time::timeout(timeout, sock.recv_from(&mut buf)).await {
                    if let Some((rx_tx, _)) = stun::parse_binding_response(&buf[..n]) {
                        if rx_tx == tx_id {
                            udp_rtt_ms = Some(t0.elapsed().as_secs_f64() * 1000.0);
                        }
                    }
                }
            }
        }
    }

    let mut tcp_rtt_ms = None;
    if udp_rtt_ms.is_none() {
        if let Some(ref url) = spec.tls_url {
            if let Some(host_port) = extract_host_port(url) {
                let t0 = Instant::now();
                if tokio::time::timeout(timeout, TcpStream::connect(&host_port))
                    .await
                    .is_ok_and(|r| r.is_ok())
                {
                    tcp_rtt_ms = Some(t0.elapsed().as_secs_f64() * 1000.0);
                }
            }
        }
    }

    // UDP relay carries QUIC+FEC without TCP-over-TCP HoL blocking -> prefer over TCP by 25ms tie-break
    let effective_score_ms = match (udp_rtt_ms, tcp_rtt_ms) {
        (Some(u), _) => u + spec.priority_bias_ms,
        (None, Some(t)) => t + 25.0 + spec.priority_bias_ms,
        (None, None) => f64::INFINITY,
    };

    RelayNodeScore {
        region: spec.region,
        udp_addr: spec.udp_addr,
        tls_url: spec.tls_url,
        udp_rtt_ms,
        tcp_rtt_ms,
        effective_score_ms,
    }
}

fn extract_host_port(url: &str) -> Option<String> {
    let rest = url
        .strip_prefix("wss://")
        .or_else(|| url.strip_prefix("https://"))
        .or_else(|| url.strip_prefix("ws://"))
        .or_else(|| url.strip_prefix("http://"))?;
    let is_tls = url.starts_with("wss://") || url.starts_with("https://");
    let authority = rest.split('/').next()?;
    if authority.contains(':') {
        Some(authority.to_string())
    } else {
        Some(format!("{authority}:{}", if is_tls { 443 } else { 80 }))
    }
}

/// Concurrently probes all candidate relay nodes and returns them sorted by lowest `effective_score_ms`.
pub async fn rank_relay_nodes(
    nodes: &[RelayNodeSpec],
    timeout: Duration,
) -> Vec<RelayNodeScore> {
    let mut handles = Vec::with_capacity(nodes.len());
    for spec in nodes {
        handles.push(tokio::spawn(probe_single_node(spec.clone(), timeout)));
    }
    let mut scores = Vec::with_capacity(nodes.len());
    for h in handles {
        if let Ok(score) = h.await {
            scores.push(score);
        }
    }
    scores.sort_by(|a, b| {
        a.effective_score_ms
            .partial_cmp(&b.effective_score_ms)
            .unwrap_or(std::cmp::Ordering::Equal)
    });
    scores
}

/// Cached variant of [`rank_relay_nodes`] keyed by the current physical network fingerprint.
pub async fn rank_relay_nodes_cached(
    nodes: &[RelayNodeSpec],
    timeout: Duration,
) -> Vec<RelayNodeScore> {
    let fp = crate::netmon::compute_network_fingerprint();
    if let Ok(g) = cache().lock() {
        if let Some(ref entry) = *g {
            if entry.fingerprint == fp && entry.cached_at.elapsed() < NETCHECK_CACHE_TTL {
                return entry.scores.clone();
            }
        }
    }
    let scores = rank_relay_nodes(nodes, timeout).await;
    if let Ok(mut g) = cache().lock() {
        *g = Some(CachedNetcheck {
            cached_at: Instant::now(),
            fingerprint: fp,
            scores: scores.clone(),
        });
    }
    scores
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn ranks_fastest_udp_relay_node_first_and_falls_back_to_tcp() {
        // Fast STUN/UDP node (0ms delay)
        let fast_udp = UdpSocket::bind("127.0.0.1:0").await.unwrap();
        let fast_addr = fast_udp.local_addr().unwrap();
        let fast_task = tokio::spawn(async move {
            let mut b = [0u8; 128];
            if let Ok((n, from)) = fast_udp.recv_from(&mut b).await {
                if let Some(tx) = stun::parse_binding_request(&b[..n]) {
                    let resp = stun::build_binding_response(tx, from);
                    let _ = fast_udp.send_to(&resp, from).await;
                }
            }
        });

        // Slow STUN/UDP node (60ms artificial delay)
        let slow_udp = UdpSocket::bind("127.0.0.1:0").await.unwrap();
        let slow_addr = slow_udp.local_addr().unwrap();
        let slow_task = tokio::spawn(async move {
            let mut b = [0u8; 128];
            if let Ok((n, from)) = slow_udp.recv_from(&mut b).await {
                tokio::time::sleep(Duration::from_millis(60)).await;
                if let Some(tx) = stun::parse_binding_request(&b[..n]) {
                    let resp = stun::build_binding_response(tx, from);
                    let _ = slow_udp.send_to(&resp, from).await;
                }
            }
        });

        // TCP-only fallback node (UDP blocked / invalid port 1)
        let tcp_listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let tcp_addr = tcp_listener.local_addr().unwrap();
        let tcp_task = tokio::spawn(async move {
            let _ = tcp_listener.accept().await;
        });

        let specs = vec![
            RelayNodeSpec {
                region: "cn-slow".into(),
                udp_addr: slow_addr.to_string(),
                tls_url: None,
                priority_bias_ms: 0.0,
            },
            RelayNodeSpec {
                region: "tcp-only".into(),
                udp_addr: "127.0.0.1:1".into(),
                tls_url: Some(format!("wss://{tcp_addr}/relay-v3")),
                priority_bias_ms: 0.0,
            },
            RelayNodeSpec {
                region: "cn-fast".into(),
                udp_addr: fast_addr.to_string(),
                tls_url: None,
                priority_bias_ms: 0.0,
            },
        ];

        let ranked = rank_relay_nodes(&specs, Duration::from_millis(180)).await;
        fast_task.abort();
        slow_task.abort();
        tcp_task.abort();

        assert_eq!(ranked.len(), 3);
        assert_eq!(ranked[0].region, "cn-fast");
        assert!(ranked[0].udp_rtt_ms.is_some());
        assert!(ranked.iter().any(|s| s.region == "tcp-only" && s.tcp_rtt_ms.is_some()));
    }
}
