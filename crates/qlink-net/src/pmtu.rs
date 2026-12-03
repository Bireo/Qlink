//! Phase 2.3: DF-Flag Adaptive LAN PMTU Probe (R10).
//!
//! Probes whether the active direct LAN path cleanly delivers `1438B` UDP payloads (`1410B` video shard
//! + `28B` v2 header, safely inside 1500B Ethernet MTU) with OS `IP_DONTFRAGMENT` enforced:
//! - On verified peer 12B `PMTU_KIND_ACK` echo -> unlocks `1410B` shard payload (~20% fewer shards & crypto ops).
//! - On `WSAEMSGSIZE` / `EMSGSIZE` / virtual NIC drop / timeout -> instantly falls back to safe `1140B` (`< 1200B`).

use crate::mux::{MAGIC_PMTU, PMTU_ACK_LEN, PMTU_KIND_ACK, PMTU_KIND_REQ};
use rand::RngCore;
use std::io;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use std::time::{Duration, Instant};
use tokio::net::UdpSocket;

/// Verified LAN video shard payload size (`1410B + 28B v2 header = 1438B < 1500B Ethernet MTU`).
pub const PMTU_VERIFIED_SHARD_PAYLOAD: usize = 1410;
/// Safe fallback video shard payload when DF probe fails (`1140B + 28B v2 header = 1168B < 1200B QUIC MTU`).
pub const PMTU_SAFE_FALLBACK_PAYLOAD: usize = 1140;
/// Total UDP datagram size sent with DF flag during probe (`1410B + 28B`).
pub const PMTU_PROBE_DGRAM_BYTES: usize = PMTU_VERIFIED_SHARD_PAYLOAD + 28;

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct PmtuProbeResult {
    pub max_shard_payload: usize,
    pub df_verified: bool,
    pub rtt_ms: Option<f32>,
}

/// Enables OS-level Don't-Fragment (`IP_DONTFRAGMENT` / `IPV6_DONTFRAG`) on a UDP socket.
#[cfg(windows)]
pub fn set_udp_dont_fragment(sock: &std::net::UdpSocket, is_v6: bool) -> io::Result<()> {
    use std::os::windows::io::AsRawSocket;
    #[link(name = "ws2_32")]
    extern "system" {
        fn setsockopt(
            s: usize,
            level: i32,
            optname: i32,
            optval: *const u8,
            optlen: i32,
        ) -> i32;
    }
    const IPPROTO_IP: i32 = 0;
    const IP_DONTFRAGMENT: i32 = 14;
    const IPPROTO_IPV6: i32 = 41;
    const IPV6_DONTFRAG: i32 = 14;

    let raw = sock.as_raw_socket() as usize;
    let enable: u32 = 1;
    let (level, opt) = if is_v6 {
        (IPPROTO_IPV6, IPV6_DONTFRAG)
    } else {
        (IPPROTO_IP, IP_DONTFRAGMENT)
    };
    let rc = unsafe {
        setsockopt(
            raw,
            level,
            opt,
            (&enable as *const u32).cast::<u8>(),
            std::mem::size_of::<u32>() as i32,
        )
    };
    if rc != 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

#[cfg(not(windows))]
pub fn set_udp_dont_fragment(_sock: &std::net::UdpSocket, _is_v6: bool) -> io::Result<()> {
    Ok(())
}

/// Sends a DF-flagged `1438B` (`MAGIC_PMTU`) probe to `peer_addr` and awaits the 12B non-amplifying ACK.
/// Immediately falls back to `PMTU_SAFE_FALLBACK_PAYLOAD` (`1140B`) on any error or timeout.
pub async fn probe_lan_pmtu(peer_addr: SocketAddr, timeout: Duration) -> PmtuProbeResult {
    let fallback = PmtuProbeResult {
        max_shard_payload: PMTU_SAFE_FALLBACK_PAYLOAD,
        df_verified: false,
        rtt_ms: None,
    };

    let bind_addr = match peer_addr {
        SocketAddr::V4(_) => SocketAddr::new(IpAddr::V4(Ipv4Addr::UNSPECIFIED), 0),
        SocketAddr::V6(_) => SocketAddr::new(IpAddr::V6(Ipv6Addr::UNSPECIFIED), 0),
    };
    let Ok(std_sock) = std::net::UdpSocket::bind(bind_addr) else {
        return fallback;
    };
    if set_udp_dont_fragment(&std_sock, peer_addr.is_ipv6()).is_err() {
        return fallback;
    }
    if std_sock.set_nonblocking(true).is_err() {
        return fallback;
    }
    let Ok(sock) = UdpSocket::from_std(std_sock) else {
        return fallback;
    };

    let mut nonce = [0u8; 8];
    rand::thread_rng().fill_bytes(&mut nonce);
    let mut probe = vec![0xA5u8; PMTU_PROBE_DGRAM_BYTES];
    probe[0] = MAGIC_PMTU;
    probe[1] = PMTU_KIND_REQ;
    probe[2..10].copy_from_slice(&nonce);

    let started = Instant::now();
    let deadline = tokio::time::Instant::now() + timeout;
    let mut buf = [0u8; 64];

    for attempt in 0..2 {
        if sock.send_to(&probe, peer_addr).await.is_err() {
            // Immediate WSAEMSGSIZE / EMSGSIZE -> link MTU < 1500 -> instant safe fallback!
            return fallback;
        }
        let step_deadline = if attempt == 0 {
            (tokio::time::Instant::now() + timeout / 2).min(deadline)
        } else {
            deadline
        };
        while tokio::time::Instant::now() < step_deadline {
            let rem = step_deadline.saturating_duration_since(tokio::time::Instant::now());
            match tokio::time::timeout(rem, sock.recv_from(&mut buf)).await {
                Ok(Ok((n, _from))) if n == PMTU_ACK_LEN => {
                    if buf[0] == MAGIC_PMTU
                        && buf[1] == PMTU_KIND_ACK
                        && buf[2..10] == nonce
                    {
                        let echoed_len = u16::from_be_bytes([buf[10], buf[11]]) as usize;
                        if echoed_len == PMTU_PROBE_DGRAM_BYTES {
                            return PmtuProbeResult {
                                max_shard_payload: PMTU_VERIFIED_SHARD_PAYLOAD,
                                df_verified: true,
                                rtt_ms: Some(started.elapsed().as_secs_f32() * 1000.0),
                            };
                        }
                    }
                }
                Ok(Ok(_)) => continue,
                Ok(Err(_)) => return fallback,
                Err(_) => break,
            }
        }
    }

    fallback
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::mux::bind_mux_socket;
    use quinn::AsyncUdpSocket;
    use std::io::IoSliceMut;
    use std::sync::Arc;

    #[tokio::test]
    async fn df_pmtu_probe_verifies_1410b_on_live_mux_and_falls_back_on_drop() {
        // 1. Live MuxUdpSocket echoing 12B PMTU ACK -> verifies 1410B!
        let (mux_sock, mux_handle, _ch) = bind_mux_socket(0).unwrap();
        let peer_port = mux_handle.local_addr().port();
        let peer_addr = SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), peer_port);

        let mux_arc = Arc::new(mux_sock);
        let poller_mux = mux_arc.clone();
        let pump = tokio::spawn(async move {
            let mut raw = [0u8; 2048];
            let mut meta = [quinn::udp::RecvMeta::default()];
            let _ = std::future::poll_fn(|cx| {
                let mut slices = [IoSliceMut::new(&mut raw)];
                poller_mux.poll_recv(cx, &mut slices, &mut meta)
            })
            .await;
        });

        let res = probe_lan_pmtu(peer_addr, Duration::from_millis(200)).await;
        pump.abort();
        assert!(res.df_verified, "loopback DF-PMTU probe must succeed");
        assert_eq!(res.max_shard_payload, PMTU_VERIFIED_SHARD_PAYLOAD);

        // 2. Unresponsive / blackholed MTU peer -> instant safe fallback to 1140B!
        let silent_sock = UdpSocket::bind("127.0.0.1:0").await.unwrap();
        let silent_addr = silent_sock.local_addr().unwrap();
        let fb = probe_lan_pmtu(silent_addr, Duration::from_millis(80)).await;
        assert!(!fb.df_verified);
        assert_eq!(fb.max_shard_payload, PMTU_SAFE_FALLBACK_PAYLOAD);
    }
}
