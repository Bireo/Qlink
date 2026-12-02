//! Wake-on-LAN (IEEE 802.3 Magic Packet) builder and UDP broadcast sender.
//!
//! Can be triggered either directly from the Viewer on the local LAN OR relayed
//! through an already-online Qlink Host (`HostCommand::SendWol`) to wake sleeping
//! sibling machines on the remote LAN!

use anyhow::{anyhow, Context, Result};
use std::net::{SocketAddr, UdpSocket};

/// Parses a MAC address in `AA:BB:CC:DD:EE:FF`, `AA-BB-CC-DD-EE-FF`, or `AABBCCDDEEFF` format.
pub fn parse_mac(input: &str) -> Result<[u8; 6]> {
    let clean: String = input
        .chars()
        .filter(|c| !matches!(c, ':' | '-' | '.' | ' '))
        .collect();
    if clean.len() != 12 {
        return Err(anyhow!(
            "invalid MAC address '{input}': expected 12 hex digits"
        ));
    }
    let bytes = hex::decode(&clean).with_context(|| format!("invalid hex in MAC '{input}'"))?;
    let mut mac = [0u8; 6];
    mac.copy_from_slice(&bytes);
    Ok(mac)
}

/// Builds the exact 102-byte Wake-on-LAN Magic Packet:
/// `6 x 0xFF` followed by 16 repetitions of the 6-byte target MAC address.
pub fn build_magic_packet(mac: [u8; 6]) -> [u8; 102] {
    let mut pkt = [0u8; 102];
    pkt[0..6].fill(0xFF);
    for i in 0..16 {
        let start = 6 + i * 6;
        pkt[start..start + 6].copy_from_slice(&mac);
    }
    pkt
}

/// Sends a Wake-on-LAN Magic Packet to `broadcast_addr` (default `255.255.255.255:9`).
pub fn send_magic_packet(mac_str: &str, broadcast_addr: Option<SocketAddr>) -> Result<[u8; 6]> {
    let mac = parse_mac(mac_str)?;
    let pkt = build_magic_packet(mac);
    let target = broadcast_addr.unwrap_or_else(|| "255.255.255.255:9".parse().unwrap());

    let sock = UdpSocket::bind("0.0.0.0:0").context("failed to bind UDP socket for WoL")?;
    sock.set_broadcast(true)
        .context("failed to enable SO_BROADCAST for WoL")?;
    // Send 3 packets spaced slightly apart for reliability on lossy Wi-Fi/switches
    for _ in 0..3 {
        sock.send_to(&pkt, target)
            .with_context(|| format!("failed to send WoL magic packet to {target}"))?;
    }
    tracing::info!(mac = %mac_str, target = %target, "Sent Wake-on-LAN magic packet");
    Ok(mac)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_mac_formats_and_builds_102_byte_magic_packet() {
        let m1 = parse_mac("AA:bb:CC:dd:EE:ff").unwrap();
        let m2 = parse_mac("AA-BB-CC-DD-EE-FF").unwrap();
        let m3 = parse_mac("aabbccddeeff").unwrap();
        assert_eq!(m1, [0xAA, 0xBB, 0xCC, 0xDD, 0xEE, 0xFF]);
        assert_eq!(m1, m2);
        assert_eq!(m2, m3);

        let pkt = build_magic_packet(m1);
        assert_eq!(pkt.len(), 102);
        assert_eq!(&pkt[0..6], &[0xFF; 6]);
        for i in 0..16 {
            assert_eq!(&pkt[6 + i * 6..6 + (i + 1) * 6], &m1);
        }
    }
}
