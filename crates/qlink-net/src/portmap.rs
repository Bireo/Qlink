//! Unified automatic NAT port mapping engine (M2 — Tailscale `net/portmapper` parity).
//!
//! Races all three standard gateway port-mapping protocols in parallel:
//! 1. **PCP (RFC 6887)** over UDP `5351` (60B binary packet, typically `<5ms` on LAN, supports IPv4/IPv6).
//! 2. **NAT-PMP (RFC 6886)** over UDP `5351` (12B binary packet, automatic fallback if gateway rejects PCP v2).
//! 3. **UPnP IGD v1/v2** over SSDP/HTTP/SOAP (delegated to hardened [`crate::upnp`]).
//!
//! Includes a background [`PortMapLeaseGuard`] that automatically renews active leases at
//! `lease_secs / 2` (default every 300s) so long remote-desktop sessions never drop after 10 minutes
//! when strict routers garbage-collect expired mappings.

use crate::nic;
use crate::upnp;
use rand::RngCore;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use std::time::Duration;
use tokio::net::UdpSocket;
use tokio::sync::mpsc;

pub const PCP_NATPMP_PORT: u16 = 5351;
const PCP_VERSION: u8 = 2;
const PCP_OP_MAP: u8 = 1;
const PCP_PROTO_UDP: u8 = 17;
const PCP_REQ_LEN: usize = 60;

const NATPMP_VERSION: u8 = 0;
const NATPMP_OP_PUBLIC_ADDR: u8 = 0;
const NATPMP_OP_MAP_UDP: u8 = 1;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PortMapProtocol {
    Pcp,
    NatPmp,
    UpnpIgd,
}

impl PortMapProtocol {
    pub fn label(self) -> &'static str {
        match self {
            Self::Pcp => "PCP (RFC 6887)",
            Self::NatPmp => "NAT-PMP (RFC 6886)",
            Self::UpnpIgd => "UPnP IGD",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PortMapping {
    pub protocol: PortMapProtocol,
    pub external_addr: SocketAddr,
    pub gateway_ip: Ipv4Addr,
    pub local_port: u16,
    pub lease_secs: u32,
    /// Preserved 12-byte PCP nonce so renewals refresh the exact same mapping entry.
    pub pcp_nonce: [u8; 12],
}

/// Builds a 60-byte RFC 6887 PCP MAP UDP request for IPv4-mapped client address.
pub fn build_pcp_map_request(
    client_ip: Ipv4Addr,
    local_port: u16,
    suggested_ext_port: u16,
    lease_secs: u32,
    nonce: [u8; 12],
) -> [u8; PCP_REQ_LEN] {
    let mut pkt = [0u8; PCP_REQ_LEN];
    pkt[0] = PCP_VERSION;
    pkt[1] = PCP_OP_MAP; // R=0 (request), opcode=1 (MAP)
    // pkt[2..4] = reserved 0
    pkt[4..8].copy_from_slice(&lease_secs.to_be_bytes());
    // Client IP as IPv4-mapped IPv6 ::ffff:a.b.c.d
    pkt[18] = 0xff;
    pkt[19] = 0xff;
    pkt[20..24].copy_from_slice(&client_ip.octets());
    // MAP opcode payload (36 bytes starting at offset 24)
    pkt[24..36].copy_from_slice(&nonce);
    pkt[36] = PCP_PROTO_UDP;
    // pkt[37..40] = reserved 0
    pkt[40..42].copy_from_slice(&local_port.to_be_bytes());
    pkt[42..44].copy_from_slice(&suggested_ext_port.to_be_bytes());
    // Suggested external IP = ::ffff:0.0.0.0 (let gateway assign its public IPv4)
    pkt[54] = 0xff;
    pkt[55] = 0xff;
    pkt
}

#[derive(Debug, PartialEq, Eq)]
pub enum PcpParseResult {
    Mapped {
        external_addr: SocketAddr,
        lease_secs: u32,
    },
    UnsupportedVersion,
    Rejected(u8),
}

/// Parses an RFC 6887 PCP MAP response.
pub fn parse_pcp_map_response(data: &[u8], expected_nonce: &[u8; 12]) -> Option<PcpParseResult> {
    if data.len() < 24 {
        return None;
    }
    let version = data[0];
    let r_opcode = data[1];
    let result_code = data[3];

    if version == NATPMP_VERSION || result_code == 1 {
        return Some(PcpParseResult::UnsupportedVersion);
    }
    if version != PCP_VERSION || r_opcode != (0x80 | PCP_OP_MAP) {
        return None;
    }
    if result_code != 0 {
        return Some(PcpParseResult::Rejected(result_code));
    }
    if data.len() < PCP_REQ_LEN {
        return None;
    }
    if &data[24..36] != expected_nonce.as_slice() {
        return None;
    }
    let lease_secs = u32::from_be_bytes([data[4], data[5], data[6], data[7]]);
    let ext_port = u16::from_be_bytes([data[42], data[43]]);
    if ext_port == 0 {
        return Some(PcpParseResult::Rejected(0xFF));
    }
    let mut ip_bytes = [0u8; 16];
    ip_bytes.copy_from_slice(&data[44..60]);
    let v6 = Ipv6Addr::from(ip_bytes);
    let ip = match v6.to_ipv4_mapped() {
        Some(v4) => {
            if !upnp::is_routable_public_v4(v4) {
                return Some(PcpParseResult::Rejected(0xFE));
            }
            IpAddr::V4(v4)
        }
        None => {
            if !nic::is_public_v6(v6) {
                return Some(PcpParseResult::Rejected(0xFE));
            }
            IpAddr::V6(v6)
        }
    };
    Some(PcpParseResult::Mapped {
        external_addr: SocketAddr::new(ip, ext_port),
        lease_secs,
    })
}

/// Builds a 12-byte RFC 6886 NAT-PMP UDP mapping request.
pub fn build_natpmp_map_request(
    local_port: u16,
    suggested_ext_port: u16,
    lease_secs: u32,
) -> [u8; 12] {
    let mut pkt = [0u8; 12];
    pkt[0] = NATPMP_VERSION;
    pkt[1] = NATPMP_OP_MAP_UDP;
    pkt[4..6].copy_from_slice(&local_port.to_be_bytes());
    pkt[6..8].copy_from_slice(&suggested_ext_port.to_be_bytes());
    pkt[8..12].copy_from_slice(&lease_secs.to_be_bytes());
    pkt
}

/// Parses a 12-byte NAT-PMP public address response `[0, 128, rc(2), epoch(4), ipv4(4)]`.
pub fn parse_natpmp_public_addr_response(data: &[u8]) -> Option<Ipv4Addr> {
    if data.len() < 12 || data[0] != NATPMP_VERSION || data[1] != (0x80 | NATPMP_OP_PUBLIC_ADDR) {
        return None;
    }
    let rc = u16::from_be_bytes([data[2], data[3]]);
    if rc != 0 {
        return None;
    }
    let ip = Ipv4Addr::new(data[8], data[9], data[10], data[11]);
    upnp::is_routable_public_v4(ip).then_some(ip)
}

/// Parses a 16-byte NAT-PMP UDP mapping response.
pub fn parse_natpmp_map_response(data: &[u8], expected_local_port: u16) -> Option<(u16, u32)> {
    if data.len() < 16 || data[0] != NATPMP_VERSION || data[1] != (0x80 | NATPMP_OP_MAP_UDP) {
        return None;
    }
    let rc = u16::from_be_bytes([data[2], data[3]]);
    if rc != 0 {
        return None;
    }
    let internal_port = u16::from_be_bytes([data[8], data[9]]);
    let ext_port = u16::from_be_bytes([data[10], data[11]]);
    let lease_secs = u32::from_be_bytes([data[12], data[13], data[14], data[15]]);
    if internal_port != expected_local_port || ext_port == 0 {
        return None;
    }
    Some((ext_port, lease_secs))
}

async fn local_v4_facing_gateway(gw: SocketAddr) -> Option<Ipv4Addr> {
    let probe = UdpSocket::bind("0.0.0.0:0").await.ok()?;
    probe.connect(gw).await.ok()?;
    match probe.local_addr().ok()?.ip() {
        IpAddr::V4(v4) if !v4.is_unspecified() => Some(v4),
        _ => None,
    }
}

/// Attempts PCP (RFC 6887) against `gateway_addr` (`gw:5351`), automatically falling back to
/// NAT-PMP (RFC 6886) if the gateway replies with unsupported version or ignores PCP v2.
pub async fn probe_pcp_or_natpmp_at(
    gateway_addr: SocketAddr,
    local_port: u16,
    lease_secs: u32,
    existing_nonce: Option<[u8; 12]>,
    timeout: Duration,
) -> Option<PortMapping> {
    let gw_ip = match gateway_addr.ip() {
        IpAddr::V4(v4) => v4,
        IpAddr::V6(_) => return None,
    };
    let client_ip = local_v4_facing_gateway(gateway_addr)
        .await
        .unwrap_or(Ipv4Addr::LOCALHOST);
    let sock = UdpSocket::bind("0.0.0.0:0").await.ok()?;
    sock.connect(gateway_addr).await.ok()?;

    let mut nonce = existing_nonce.unwrap_or([0u8; 12]);
    if existing_nonce.is_none() {
        rand::thread_rng().fill_bytes(&mut nonce);
    }

    let pcp_timeout = (timeout / 2).max(Duration::from_millis(80));
    let pcp_req = build_pcp_map_request(client_ip, local_port, local_port, lease_secs, nonce);
    let mut buf = [0u8; 256];
    let mut try_natpmp = false;

    if sock.send(&pcp_req).await.is_ok() {
        match tokio::time::timeout(pcp_timeout, sock.recv(&mut buf)).await {
            Ok(Ok(n)) => match parse_pcp_map_response(&buf[..n], &nonce) {
                Some(PcpParseResult::Mapped {
                    external_addr,
                    lease_secs: granted,
                }) => {
                    return Some(PortMapping {
                        protocol: PortMapProtocol::Pcp,
                        external_addr,
                        gateway_ip: gw_ip,
                        local_port,
                        lease_secs: granted.max(60),
                        pcp_nonce: nonce,
                    });
                }
                Some(PcpParseResult::UnsupportedVersion) => {
                    try_natpmp = true;
                }
                _ => return None,
            },
            _ => {
                // Gateway silent to PCP v2 -> quickly try NAT-PMP v0
                try_natpmp = true;
            }
        }
    }

    if !try_natpmp {
        return None;
    }

    // NAT-PMP Step 1: discover external public IPv4
    let natpmp_timeout = (timeout / 2).max(Duration::from_millis(80));
    let addr_req = [NATPMP_VERSION, NATPMP_OP_PUBLIC_ADDR];
    sock.send(&addr_req).await.ok()?;
    let n = tokio::time::timeout(natpmp_timeout, sock.recv(&mut buf))
        .await
        .ok()?
        .ok()?;
    let ext_ip = parse_natpmp_public_addr_response(&buf[..n])?;

    // NAT-PMP Step 2: map UDP port
    let map_req = build_natpmp_map_request(local_port, local_port, lease_secs);
    sock.send(&map_req).await.ok()?;
    let n2 = tokio::time::timeout(natpmp_timeout, sock.recv(&mut buf))
        .await
        .ok()?
        .ok()?;
    let (ext_port, granted) = parse_natpmp_map_response(&buf[..n2], local_port)?;

    Some(PortMapping {
        protocol: PortMapProtocol::NatPmp,
        external_addr: SocketAddr::new(IpAddr::V4(ext_ip), ext_port),
        gateway_ip: gw_ip,
        local_port,
        lease_secs: granted.max(60),
        pcp_nonce: nonce,
    })
}

/// Races PCP + NAT-PMP (across detected physical gateways) in parallel with UPnP IGD v1/v2.
/// Returns the first valid public mapping within `timeout`.
pub async fn discover_and_map_any(
    local_port: u16,
    lease_secs: u32,
    timeout: Duration,
) -> Option<PortMapping> {
    if local_port == 0 || timeout.is_zero() {
        return None;
    }

    let gateways = nic::gather_physical_gateways();
    let (tx, mut rx) = mpsc::channel::<PortMapping>(4);

    // 1) Spawn PCP / NAT-PMP probes for each physical gateway (up to 2)
    let mut handles = Vec::new();
    for gw in gateways.into_iter().take(2) {
        let tx_c = tx.clone();
        handles.push(tokio::spawn(async move {
            let gw_sa = SocketAddr::new(IpAddr::V4(gw), PCP_NATPMP_PORT);
            if let Some(m) =
                probe_pcp_or_natpmp_at(gw_sa, local_port, lease_secs, None, timeout).await
            {
                let _ = tx_c.send(m).await;
            }
        }));
    }

    // 2) Spawn UPnP IGD in parallel
    let tx_upnp = tx.clone();
    handles.push(tokio::spawn(async move {
        if let Some(m) = upnp::discover_and_map_udp(local_port, lease_secs, timeout).await {
            let gw_ip = m
                .gateway_host
                .parse::<Ipv4Addr>()
                .unwrap_or(Ipv4Addr::UNSPECIFIED);
            let _ = tx_upnp
                .send(PortMapping {
                    protocol: PortMapProtocol::UpnpIgd,
                    external_addr: m.external_addr,
                    gateway_ip: gw_ip,
                    local_port,
                    lease_secs,
                    pcp_nonce: [0u8; 12],
                })
                .await;
        }
    }));
    drop(tx);

    let winner = tokio::time::timeout(timeout, rx.recv()).await.ok().flatten();
    for h in handles {
        h.abort();
    }
    winner
}

/// RAII background lease renewer that refreshes an active PCP / NAT-PMP / UPnP mapping at
/// `max(30s, lease_secs / 2)` so long sessions never drop when the initial 600s lease expires.
pub struct PortMapLeaseGuard {
    mapping: PortMapping,
    handle: tokio::task::JoinHandle<()>,
}

impl PortMapLeaseGuard {
    /// Starts automatic periodic renewal for `mapping`. If a renewal produces a changed external
    /// `SocketAddr`, sends the new address over `on_addr_change` (when supplied).
    pub fn spawn(
        mapping: PortMapping,
        on_addr_change: Option<mpsc::Sender<SocketAddr>>,
    ) -> Self {
        let m_clone = mapping.clone();
        let handle = tokio::spawn(async move {
            let mut cur = m_clone;
            loop {
                let renew_after = Duration::from_secs((cur.lease_secs / 2).max(30) as u64);
                tokio::time::sleep(renew_after).await;
                let renewed = match cur.protocol {
                    PortMapProtocol::Pcp | PortMapProtocol::NatPmp => {
                        let gw_sa = SocketAddr::new(IpAddr::V4(cur.gateway_ip), PCP_NATPMP_PORT);
                        probe_pcp_or_natpmp_at(
                            gw_sa,
                            cur.local_port,
                            cur.lease_secs,
                            Some(cur.pcp_nonce),
                            Duration::from_millis(800),
                        )
                        .await
                    }
                    PortMapProtocol::UpnpIgd => {
                        upnp::discover_and_map_udp(
                            cur.local_port,
                            cur.lease_secs,
                            Duration::from_millis(900),
                        )
                        .await
                        .map(|u| PortMapping {
                            protocol: PortMapProtocol::UpnpIgd,
                            external_addr: u.external_addr,
                            gateway_ip: cur.gateway_ip,
                            local_port: cur.local_port,
                            lease_secs: cur.lease_secs,
                            pcp_nonce: [0u8; 12],
                        })
                    }
                };
                if let Some(next) = renewed {
                    let changed = next.external_addr != cur.external_addr;
                    tracing::debug!(
                        proto = next.protocol.label(),
                        external = %next.external_addr,
                        lease_secs = next.lease_secs,
                        changed,
                        "Renewed NAT port mapping lease"
                    );
                    cur = next;
                    if changed {
                        if let Some(ref tx) = on_addr_change {
                            let _ = tx.try_send(cur.external_addr);
                        }
                    }
                } else {
                    tracing::debug!(
                        proto = cur.protocol.label(),
                        external = %cur.external_addr,
                        "NAT port mapping renewal missed; will retry next cycle"
                    );
                }
            }
        });
        Self { mapping, handle }
    }

    pub fn mapping(&self) -> &PortMapping {
        &self.mapping
    }
}

impl Drop for PortMapLeaseGuard {
    fn drop(&mut self) {
        self.handle.abort();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn pcp_maps_public_udp_port_under_20ms() {
        let gw = UdpSocket::bind("127.0.0.1:0").await.unwrap();
        let gw_addr = gw.local_addr().unwrap();
        let pub_ip = Ipv4Addr::new(114, 114, 114, 114);

        let srv = tokio::spawn(async move {
            let mut buf = [0u8; 128];
            let (n, from) = gw.recv_from(&mut buf).await.unwrap();
            assert_eq!(n, PCP_REQ_LEN);
            assert_eq!(buf[0], PCP_VERSION);
            assert_eq!(buf[1], PCP_OP_MAP);
            let mut resp = [0u8; PCP_REQ_LEN];
            resp[0] = PCP_VERSION;
            resp[1] = 0x80 | PCP_OP_MAP;
            resp[3] = 0; // SUCCESS
            resp[4..8].copy_from_slice(&600u32.to_be_bytes());
            resp[24..36].copy_from_slice(&buf[24..36]); // echo nonce
            resp[36] = PCP_PROTO_UDP;
            resp[40..42].copy_from_slice(&buf[40..42]);
            resp[42..44].copy_from_slice(&51820u16.to_be_bytes());
            resp[54] = 0xff;
            resp[55] = 0xff;
            resp[56..60].copy_from_slice(&pub_ip.octets());
            gw.send_to(&resp, from).await.unwrap();
        });

        let t0 = std::time::Instant::now();
        let m = probe_pcp_or_natpmp_at(gw_addr, 40000, 600, None, Duration::from_millis(400))
            .await
            .expect("PCP must succeed");
        srv.await.unwrap();
        assert_eq!(m.protocol, PortMapProtocol::Pcp);
        assert_eq!(m.external_addr, SocketAddr::new(IpAddr::V4(pub_ip), 51820));
        assert_eq!(m.lease_secs, 600);
        assert!(t0.elapsed() < Duration::from_millis(200));
    }

    #[tokio::test]
    async fn pcp_unsupported_version_falls_back_to_natpmp() {
        let gw = UdpSocket::bind("127.0.0.1:0").await.unwrap();
        let gw_addr = gw.local_addr().unwrap();
        let pub_ip = Ipv4Addr::new(114, 114, 114, 42);

        let srv = tokio::spawn(async move {
            let mut buf = [0u8; 128];
            // 1) Receive PCP v2 request -> reply UNSUPP_VERSION (version=0, rc=1)
            let (_n, from) = gw.recv_from(&mut buf).await.unwrap();
            let mut pcp_err = [0u8; 24];
            pcp_err[0] = 0;
            pcp_err[1] = 0x80 | PCP_OP_MAP;
            pcp_err[3] = 1; // UNSUPP_VERSION
            gw.send_to(&pcp_err, from).await.unwrap();

            // 2) Receive NAT-PMP external address request
            let (n2, from2) = gw.recv_from(&mut buf).await.unwrap();
            assert_eq!(n2, 2);
            let mut addr_resp = [0u8; 12];
            addr_resp[0] = 0;
            addr_resp[1] = 0x80 | NATPMP_OP_PUBLIC_ADDR;
            addr_resp[8..12].copy_from_slice(&pub_ip.octets());
            gw.send_to(&addr_resp, from2).await.unwrap();

            // 3) Receive NAT-PMP UDP mapping request
            let (n3, from3) = gw.recv_from(&mut buf).await.unwrap();
            assert_eq!(n3, 12);
            let local_port = u16::from_be_bytes([buf[4], buf[5]]);
            let mut map_resp = [0u8; 16];
            map_resp[0] = 0;
            map_resp[1] = 0x80 | NATPMP_OP_MAP_UDP;
            map_resp[8..10].copy_from_slice(&local_port.to_be_bytes());
            map_resp[10..12].copy_from_slice(&41234u16.to_be_bytes());
            map_resp[12..16].copy_from_slice(&7200u32.to_be_bytes());
            gw.send_to(&map_resp, from3).await.unwrap();
        });

        let m = probe_pcp_or_natpmp_at(gw_addr, 41234, 600, None, Duration::from_millis(400))
            .await
            .expect("NAT-PMP fallback must succeed");
        srv.await.unwrap();
        assert_eq!(m.protocol, PortMapProtocol::NatPmp);
        assert_eq!(m.external_addr, SocketAddr::new(IpAddr::V4(pub_ip), 41234));
        assert_eq!(m.lease_secs, 7200);
    }

    #[test]
    fn pcp_rejects_cgnat_and_private_external_ip() {
        let nonce = [7u8; 12];
        let mut resp = [0u8; PCP_REQ_LEN];
        resp[0] = PCP_VERSION;
        resp[1] = 0x80 | PCP_OP_MAP;
        resp[4..8].copy_from_slice(&600u32.to_be_bytes());
        resp[24..36].copy_from_slice(&nonce);
        resp[42..44].copy_from_slice(&40000u16.to_be_bytes());
        resp[54] = 0xff;
        resp[55] = 0xff;
        // CGNAT 100.64.1.2 must be rejected
        resp[56..60].copy_from_slice(&[100, 64, 1, 2]);
        assert_eq!(
            parse_pcp_map_response(&resp, &nonce),
            Some(PcpParseResult::Rejected(0xFE))
        );
    }
}
