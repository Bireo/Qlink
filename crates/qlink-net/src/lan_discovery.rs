//! Phase 2.3: Physical Multi-NIC HMAC-Blinded Zero-Hub LAN Discovery + Manual LAN Direct Target.
//!
//! Privacy & Reliability Guarantees:
//! - Broadcasts/multicasts strictly on **physical private NICs** via `nic::gather_physical_lan_broadcast_nics()`
//!   (skips WSL2, Hyper-V, Docker, and Clash/Mihomo TUN).
//! - Wire beacons carry **ZERO plaintext `device_id`, `account_id`, hostname, or MAC**!
//!   Payload is strictly `[b"QLAN" | ver(1) | kind(1) | quic_port(2 BE) | 16B random nonce | 32B BLAKE3 keyed MAC]`.
//!   Public Wi-Fi sniffers see indistinguishable fresh random bytes on every packet.
//! - Same-account LAN discovery completes in `< 500ms` with ZERO Hub / internet connectivity.
//! - Also provides `DirectLanTarget` parsing (`LAN IP:Port + Assist Code`) for cross-account & isolated VLAN direct connect.

use crate::nic;
use anyhow::{anyhow, Result};
use rand::RngCore;
use socket2::{Domain, Protocol, Socket, Type};
use std::collections::HashMap;
use std::net::{IpAddr, Ipv4Addr, SocketAddr, SocketAddrV4};
use std::time::{Duration, Instant};
use tokio::net::UdpSocket;

pub const LAN_DISCOVERY_PORT: u16 = 38443;
pub const LAN_MULTICAST_V4: Ipv4Addr = Ipv4Addr::new(239, 255, 77, 77);
pub const LAN_MAGIC: [u8; 4] = *b"QLAN";
pub const LAN_VERSION: u8 = 0x01;
pub const LAN_KIND_QUERY: u8 = 0x01;
pub const LAN_KIND_ANNOUNCE: u8 = 0x02;
pub const LAN_BEACON_LEN: usize = 4 + 1 + 1 + 2 + 16 + 32; // 56 bytes fixed

/// Derives the 32-byte keyed-BLAKE3 account discovery key from an account secret / pairing token.
pub fn derive_lan_account_key(account_secret: &[u8]) -> [u8; 32] {
    blake3::derive_key("qlink-v2.2-lan-discovery-account-key", account_secret)
}

fn compute_beacon_tag(
    account_key: &[u8; 32],
    version: u8,
    kind: u8,
    quic_port: u16,
    nonce: &[u8; 16],
) -> [u8; 32] {
    let mut msg = [0u8; 4 + 1 + 1 + 2 + 16];
    msg[0..4].copy_from_slice(&LAN_MAGIC);
    msg[4] = version;
    msg[5] = kind;
    msg[6..8].copy_from_slice(&quic_port.to_be_bytes());
    msg[8..24].copy_from_slice(nonce);
    *blake3::keyed_hash(account_key, &msg).as_bytes()
}

fn constant_time_eq_32(a: &[u8; 32], b: &[u8; 32]) -> bool {
    let mut diff = 0u8;
    for i in 0..32 {
        diff |= a[i] ^ b[i];
    }
    diff == 0
}

/// Builds a 56-byte HMAC-blinded LAN discovery beacon with a fresh 16-byte CSPRNG nonce.
/// Carries ZERO plaintext `device_id`, `account_id`, or host metadata!
pub fn build_blinded_beacon(account_key: &[u8; 32], kind: u8, quic_port: u16) -> [u8; LAN_BEACON_LEN] {
    let mut nonce = [0u8; 16];
    rand::thread_rng().fill_bytes(&mut nonce);
    let tag = compute_beacon_tag(account_key, LAN_VERSION, kind, quic_port, &nonce);

    let mut pkt = [0u8; LAN_BEACON_LEN];
    pkt[0..4].copy_from_slice(&LAN_MAGIC);
    pkt[4] = LAN_VERSION;
    pkt[5] = kind;
    pkt[6..8].copy_from_slice(&quic_port.to_be_bytes());
    pkt[8..24].copy_from_slice(&nonce);
    pkt[24..56].copy_from_slice(&tag);
    pkt
}

/// Verifies an incoming 56-byte blinded beacon against `account_key`.
/// Returns `Some((kind, quic_port, nonce))` ONLY if the keyed BLAKE3 MAC matches in constant time.
pub fn verify_blinded_beacon(data: &[u8], account_key: &[u8; 32]) -> Option<(u8, u16, [u8; 16])> {
    if data.len() != LAN_BEACON_LEN || data[0..4] != LAN_MAGIC || data[4] != LAN_VERSION {
        return None;
    }
    let kind = data[5];
    if kind != LAN_KIND_QUERY && kind != LAN_KIND_ANNOUNCE {
        return None;
    }
    let quic_port = u16::from_be_bytes([data[6], data[7]]);
    let mut nonce = [0u8; 16];
    nonce.copy_from_slice(&data[8..24]);
    let mut rx_tag = [0u8; 32];
    rx_tag.copy_from_slice(&data[24..56]);
    let expected = compute_beacon_tag(account_key, LAN_VERSION, kind, quic_port, &nonce);
    if !constant_time_eq_32(&rx_tag, &expected) {
        return None;
    }
    Some((kind, quic_port, nonce))
}

#[derive(Clone, Debug, PartialEq)]
pub struct DiscoveredLanPeer {
    pub quic_addr: SocketAddr,
    pub rtt_ms: f32,
}

/// Manual cross-account / isolated-VLAN direct LAN target (`LAN IP:Port + Assist Code`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DirectLanTarget {
    pub addr: SocketAddr,
    pub assist_code: String,
}

/// Parses and validates a manual offline direct LAN connection target (`ip:port` + `assist_code`).
pub fn parse_direct_lan_target(raw_addr: &str, assist_code: &str) -> Result<DirectLanTarget> {
    let addr: SocketAddr = raw_addr
        .trim()
        .parse()
        .map_err(|_| anyhow!("invalid LAN IP:Port '{raw_addr}' (expected e.g. 192.168.1.50:44330)"))?;
    if addr.port() == 0 {
        return Err(anyhow!("LAN direct port must be non-zero"));
    }
    let code = assist_code.trim().to_string();
    if code.len() < 4 {
        return Err(anyhow!("assist code must be at least 4 characters"));
    }
    let is_local_or_lan = match addr {
        SocketAddr::V4(v4) => {
            let ip = v4.ip();
            ip.is_private() || ip.is_loopback() || ip.is_link_local()
        }
        SocketAddr::V6(v6) => {
            let ip = *v6.ip();
            ip.is_loopback()
                || nic::is_ula_v6(ip)
                || (nic::is_link_local_v6(ip) && v6.scope_id() != 0)
        }
    };
    if !is_local_or_lan {
        return Err(anyhow!(
            "manual LAN direct target must be a private LAN/ULA/loopback address (got {})",
            addr.ip()
        ));
    }
    Ok(DirectLanTarget {
        addr,
        assist_code: code,
    })
}

fn bind_discovery_socket(bind_addr: SocketAddrV4, reuse: bool) -> Result<UdpSocket> {
    let sock = Socket::new(Domain::IPV4, Type::DGRAM, Some(Protocol::UDP))?;
    if reuse {
        let _ = sock.set_reuse_address(true);
    }
    let _ = sock.set_broadcast(true);
    sock.set_nonblocking(true)?;
    sock.bind(&SocketAddr::V4(bind_addr).into())?;
    let std_sock: std::net::UdpSocket = sock.into();
    Ok(UdpSocket::from_std(std_sock)?)
}

/// Host-side zero-Hub LAN advertiser: listens on `discovery_port` (joining multicast on physical NICs)
/// and answers authenticated same-account `QUERY` beacons with a freshly nonced `ANNOUNCE`.
pub struct LanBeaconAdvertiser {
    local_addr: SocketAddr,
    task: tokio::task::JoinHandle<()>,
}

impl LanBeaconAdvertiser {
    /// Starts advertising `host_quic_port` for `account_secret` on `discovery_port` (use `0` in tests for ephemeral port).
    pub fn start(
        account_secret: &[u8],
        host_quic_port: u16,
        discovery_port: u16,
        bind_ip: Ipv4Addr,
    ) -> Result<Self> {
        let account_key = derive_lan_account_key(account_secret);
        let sock = bind_discovery_socket(SocketAddrV4::new(bind_ip, discovery_port), discovery_port != 0)?;
        let local_addr = sock.local_addr()?;

        // Join LAN multicast group on every physical private NIC (best-effort; skipped cleanly on loopback tests)
        if bind_ip.is_unspecified() {
            for physical in nic::gather_physical_lan_broadcast_nics() {
                let _ = sock.join_multicast_v4(LAN_MULTICAST_V4, physical.ip);
            }
        }

        let task = tokio::spawn(async move {
            let mut buf = [0u8; 256];
            loop {
                match sock.recv_from(&mut buf).await {
                    Ok((n, from)) => {
                        if let Some((LAN_KIND_QUERY, _, _)) = verify_blinded_beacon(&buf[..n], &account_key) {
                            let reply = build_blinded_beacon(&account_key, LAN_KIND_ANNOUNCE, host_quic_port);
                            let _ = sock.send_to(&reply, from).await;
                        }
                    }
                    Err(e) => {
                        #[cfg(windows)]
                        if e.raw_os_error() == Some(10054) {
                            continue;
                        }
                        tracing::debug!(error = %e, "LAN discovery advertiser socket ended");
                        break;
                    }
                }
            }
        });

        Ok(Self { local_addr, task })
    }

    pub fn local_addr(&self) -> SocketAddr {
        self.local_addr
    }
}

impl Drop for LanBeaconAdvertiser {
    fn drop(&mut self) {
        self.task.abort();
    }
}

/// Viewer-side zero-Hub LAN discovery scanner:
/// Sends HMAC-blinded queries across EVERY physical NIC's directed subnet broadcast + multicast
/// (plus optional `extra_targets`, e.g., loopback for deterministic testing) and resolves same-account
/// peers in `< 500ms` without any Hub or internet connectivity!
pub async fn discover_lan_peers(
    account_secret: &[u8],
    discovery_port: u16,
    timeout: Duration,
    extra_targets: &[SocketAddr],
) -> Result<Vec<DiscoveredLanPeer>> {
    let account_key = derive_lan_account_key(account_secret);
    let sock = bind_discovery_socket(SocketAddrV4::new(Ipv4Addr::UNSPECIFIED, 0), false)?;

    let mut targets: Vec<SocketAddr> = Vec::new();
    for physical in nic::gather_physical_lan_broadcast_nics() {
        let bcast = SocketAddr::new(IpAddr::V4(physical.broadcast), discovery_port);
        if !targets.contains(&bcast) {
            targets.push(bcast);
        }
    }
    let mcast = SocketAddr::new(IpAddr::V4(LAN_MULTICAST_V4), discovery_port);
    if !targets.contains(&mcast) {
        targets.push(mcast);
    }
    for &t in extra_targets {
        if !targets.contains(&t) {
            targets.push(t);
        }
    }

    let started = Instant::now();
    let deadline = tokio::time::Instant::now() + timeout;
    let mut next_probe_at = tokio::time::Instant::now();
    let mut probes_sent = 0u8;
    let mut found: HashMap<SocketAddr, DiscoveredLanPeer> = HashMap::new();
    let mut buf = [0u8; 256];

    while tokio::time::Instant::now() < deadline {
        let now_tokio = tokio::time::Instant::now();
        if probes_sent < 3 && now_tokio >= next_probe_at {
            // Fresh CSPRNG nonce on EVERY query wave (replay & correlation resistant!)
            let query = build_blinded_beacon(&account_key, LAN_KIND_QUERY, 0);
            for &dst in &targets {
                let _ = sock.send_to(&query, dst).await;
            }
            probes_sent += 1;
            next_probe_at = now_tokio + Duration::from_millis(120);
        }

        let wait_until = if probes_sent < 3 {
            next_probe_at.min(deadline)
        } else {
            deadline
        };
        let rem = wait_until.saturating_duration_since(tokio::time::Instant::now());
        if rem.is_zero() {
            break;
        }
        match tokio::time::timeout(rem, sock.recv_from(&mut buf)).await {
            Ok(Ok((n, from))) => {
                if let Some((LAN_KIND_ANNOUNCE, quic_port, _)) =
                    verify_blinded_beacon(&buf[..n], &account_key)
                {
                    if quic_port == 0 {
                        continue;
                    }
                    let quic_addr = SocketAddr::new(from.ip(), quic_port);
                    let rtt_ms = started.elapsed().as_secs_f32() * 1000.0;
                    found.entry(quic_addr).or_insert(DiscoveredLanPeer {
                        quic_addr,
                        rtt_ms,
                    });
                    // Fast exit once at least one peer responded and we waited a brief 30ms window for others
                    if started.elapsed() >= Duration::from_millis(30) && !extra_targets.is_empty() {
                        break;
                    }
                }
            }
            Ok(Err(_)) => continue,
            Err(_) => {}
        }
    }

    let mut peers: Vec<DiscoveredLanPeer> = found.into_values().collect();
    peers.sort_by(|a, b| a.rtt_ms.total_cmp(&b.rtt_ms));
    Ok(peers)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn blinded_beacon_leaks_zero_plaintext_and_rotates_nonce() {
        let secret = b"super-secret-account-token-QLINK-998877";
        let key = derive_lan_account_key(secret);
        let other_key = derive_lan_account_key(b"attacker-account-token");

        let b1 = build_blinded_beacon(&key, LAN_KIND_ANNOUNCE, 44330);
        let b2 = build_blinded_beacon(&key, LAN_KIND_ANNOUNCE, 44330);
        assert_eq!(b1.len(), LAN_BEACON_LEN);
        assert_ne!(b1, b2, "fresh CSPRNG nonce must produce unlinkable wire bytes every beacon");

        // Verify zero plaintext substring leakage of secret or device identifiers
        assert!(!b1.windows(6).any(|w| secret.windows(6).any(|s| w == s)));

        // Valid key verifies; wrong key is rejected
        let (kind, port, _) = verify_blinded_beacon(&b1, &key).expect("same account must verify");
        assert_eq!(kind, LAN_KIND_ANNOUNCE);
        assert_eq!(port, 44330);
        assert!(verify_blinded_beacon(&b1, &other_key).is_none());

        // Single bit flip in tag or port fails MAC check
        let mut tampered = b1;
        tampered[7] ^= 0x01;
        assert!(verify_blinded_beacon(&tampered, &key).is_none());
    }

    #[test]
    fn parses_manual_direct_lan_target_and_blocks_public_wan_ip() {
        let ok = parse_direct_lan_target("192.168.1.50:44330", "A9B2C3").unwrap();
        assert_eq!(ok.addr, "192.168.1.50:44330".parse::<SocketAddr>().unwrap());
        assert_eq!(ok.assist_code, "A9B2C3");

        assert!(parse_direct_lan_target("8.8.8.8:44330", "A9B2C3").is_err());
        assert!(parse_direct_lan_target("192.168.1.50:0", "A9B2C3").is_err());
        assert!(parse_direct_lan_target("192.168.1.50:44330", "12").is_err());
        assert!(
            parse_direct_lan_target("[fe80::1]:44330", "A9B2C3").is_err(),
            "unscoped link-local fe80:: must be rejected"
        );
        let scoped = parse_direct_lan_target("[fe80::1%12]:44330", "A9B2C3").unwrap();
        assert_eq!(
            scoped.addr,
            "[fe80::1%12]:44330".parse::<SocketAddr>().unwrap()
        );
    }

    #[tokio::test]
    async fn zero_hub_lan_discovery_resolves_same_account_peer_under_500ms() {
        let secret = b"same-account-offline-lan-secret";
        let adv = LanBeaconAdvertiser::start(secret, 45678, 0, Ipv4Addr::LOCALHOST).unwrap();
        let adv_port = adv.local_addr().port();

        // Wrong account discovers nothing
        let wrong = discover_lan_peers(
            b"different-account-secret",
            adv_port,
            Duration::from_millis(120),
            &[SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), adv_port)],
        )
        .await
        .unwrap();
        assert!(wrong.is_empty(), "different account must never see or verify blinded peer");

        // Same account discovers in << 500ms!
        let t0 = Instant::now();
        let peers = discover_lan_peers(
            secret,
            adv_port,
            Duration::from_millis(400),
            &[SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), adv_port)],
        )
        .await
        .unwrap();
        let elapsed = t0.elapsed();
        assert!(elapsed < Duration::from_millis(500), "discovery took {elapsed:?}");
        assert_eq!(peers.len(), 1);
        assert_eq!(peers[0].quic_addr.port(), 45678);
    }
}
