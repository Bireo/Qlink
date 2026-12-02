//! Minimal RFC 5389 STUN Binding codec (IPv4 & IPv6 XOR-MAPPED-ADDRESS).
//!
//! Used both by `qlink-hub` (embedded STUN server) and `qlink-net` (client NAT discovery
//! multiplexed over the exact same QUIC UDP socket).

use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};

pub const STUN_MAGIC_COOKIE: u32 = 0x2112_A442;
const MSG_BINDING_REQUEST: u16 = 0x0001;
const MSG_BINDING_SUCCESS: u16 = 0x0101;
const ATTR_XOR_MAPPED_ADDRESS: u16 = 0x0020;

/// Checks if a UDP datagram starts with a valid RFC 5389 STUN header.
pub fn is_stun_packet(buf: &[u8]) -> bool {
    buf.len() >= 20
        && (buf[0] & 0xC0) == 0x00
        && u32::from_be_bytes([buf[4], buf[5], buf[6], buf[7]]) == STUN_MAGIC_COOKIE
}

/// Builds a 20-byte RFC 5389 STUN Binding Request.
pub fn build_binding_request(tx_id: [u8; 12]) -> [u8; 20] {
    let mut out = [0u8; 20];
    out[0..2].copy_from_slice(&MSG_BINDING_REQUEST.to_be_bytes());
    out[2..4].copy_from_slice(&0u16.to_be_bytes());
    out[4..8].copy_from_slice(&STUN_MAGIC_COOKIE.to_be_bytes());
    out[8..20].copy_from_slice(&tx_id);
    out
}

/// Parses a STUN Binding Request and returns its 12-byte transaction ID.
pub fn parse_binding_request(buf: &[u8]) -> Option<[u8; 12]> {
    if !is_stun_packet(buf) {
        return None;
    }
    let msg_type = u16::from_be_bytes([buf[0], buf[1]]);
    if msg_type != MSG_BINDING_REQUEST {
        return None;
    }
    let mut tx_id = [0u8; 12];
    tx_id.copy_from_slice(&buf[8..20]);
    Some(tx_id)
}

/// Builds a STUN Binding Success Response containing XOR-MAPPED-ADDRESS for `peer`.
pub fn build_binding_response(tx_id: [u8; 12], peer: SocketAddr) -> Vec<u8> {
    let mut attr = Vec::with_capacity(24);
    let xport = peer.port() ^ ((STUN_MAGIC_COOKIE >> 16) as u16);
    match peer.ip() {
        IpAddr::V4(v4) => {
            attr.extend_from_slice(&ATTR_XOR_MAPPED_ADDRESS.to_be_bytes());
            attr.extend_from_slice(&8u16.to_be_bytes());
            attr.push(0x00);
            attr.push(0x01); // IPv4
            attr.extend_from_slice(&xport.to_be_bytes());
            let xip = u32::from(v4) ^ STUN_MAGIC_COOKIE;
            attr.extend_from_slice(&xip.to_be_bytes());
        }
        IpAddr::V6(v6) => {
            attr.extend_from_slice(&ATTR_XOR_MAPPED_ADDRESS.to_be_bytes());
            attr.extend_from_slice(&20u16.to_be_bytes());
            attr.push(0x00);
            attr.push(0x02); // IPv6
            attr.extend_from_slice(&xport.to_be_bytes());
            let mut mask = [0u8; 16];
            mask[0..4].copy_from_slice(&STUN_MAGIC_COOKIE.to_be_bytes());
            mask[4..16].copy_from_slice(&tx_id);
            let octets = v6.octets();
            for i in 0..16 {
                attr.push(octets[i] ^ mask[i]);
            }
        }
    }

    let mut out = Vec::with_capacity(20 + attr.len());
    out.extend_from_slice(&MSG_BINDING_SUCCESS.to_be_bytes());
    out.extend_from_slice(&(attr.len() as u16).to_be_bytes());
    out.extend_from_slice(&STUN_MAGIC_COOKIE.to_be_bytes());
    out.extend_from_slice(&tx_id);
    out.extend_from_slice(&attr);
    out
}

/// Parses a STUN Binding Success Response and returns `(tx_id, mapped_addr)`.
pub fn parse_binding_response(buf: &[u8]) -> Option<([u8; 12], SocketAddr)> {
    if !is_stun_packet(buf) {
        return None;
    }
    let msg_type = u16::from_be_bytes([buf[0], buf[1]]);
    if msg_type != MSG_BINDING_SUCCESS {
        return None;
    }
    let msg_len = u16::from_be_bytes([buf[2], buf[3]]) as usize;
    if buf.len() < 20 + msg_len {
        return None;
    }
    let mut tx_id = [0u8; 12];
    tx_id.copy_from_slice(&buf[8..20]);

    let mut off = 20;
    let end = 20 + msg_len;
    while off + 4 <= end {
        let attr_type = u16::from_be_bytes([buf[off], buf[off + 1]]);
        let attr_len = u16::from_be_bytes([buf[off + 2], buf[off + 3]]) as usize;
        off += 4;
        if off + attr_len > end {
            break;
        }
        let val = &buf[off..off + attr_len];
        if attr_type == ATTR_XOR_MAPPED_ADDRESS && val.len() >= 8 {
            let family = val[1];
            let port = u16::from_be_bytes([val[2], val[3]]) ^ ((STUN_MAGIC_COOKIE >> 16) as u16);
            if family == 0x01 && val.len() >= 8 {
                let raw = u32::from_be_bytes([val[4], val[5], val[6], val[7]]);
                let ip = Ipv4Addr::from(raw ^ STUN_MAGIC_COOKIE);
                return Some((tx_id, SocketAddr::new(IpAddr::V4(ip), port)));
            } else if family == 0x02 && val.len() >= 20 {
                let mut mask = [0u8; 16];
                mask[0..4].copy_from_slice(&STUN_MAGIC_COOKIE.to_be_bytes());
                mask[4..16].copy_from_slice(&tx_id);
                let mut octets = [0u8; 16];
                for i in 0..16 {
                    octets[i] = val[4 + i] ^ mask[i];
                }
                return Some((tx_id, SocketAddr::new(IpAddr::V6(Ipv6Addr::from(octets)), port)));
            }
        }
        // RFC 5389 attributes are padded to 4-byte boundaries.
        off += (attr_len + 3) & !3;
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_trips_ipv4_and_ipv6_xor_mapped_address() {
        let tx = [1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12];
        let req = build_binding_request(tx);
        assert_eq!(parse_binding_request(&req), Some(tx));

        for addr in [
            "203.0.113.45:54321".parse::<SocketAddr>().unwrap(),
            "[240e:390:1234::99]:44321".parse::<SocketAddr>().unwrap(),
        ] {
            let resp = build_binding_response(tx, addr);
            assert_eq!(parse_binding_response(&resp), Some((tx, addr)));
        }
    }
}
