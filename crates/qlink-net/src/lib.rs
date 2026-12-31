//! Qlink core networking layer:
//! - Permanent Ed25519 DeviceID & mutual-auth E2EE QUIC TLS 1.3 certificates
//! - Anti-IP-drift physical NIC filter (blocks VPN/proxy/container virtual adapters)
//! - RFC 5389 STUN (IPv4 & IPv6) codec
//! - Single-UDP-socket multiplexer (STUN + P2P Probe + Relay Envelope + QUIC)
//! - 4-Tier Free-First connectivity engine (LAN -> IPv6 -> IPv4 P2P -> Relay Backup)
//! - Proxy-bypassing WebSocket signaling client with half-open watchdog

pub mod birthday;
pub mod cf_relay;
pub mod congestion_cc;
pub mod connector;
pub mod diag;
pub mod disco;
pub mod identity;
pub mod lan_discovery;
pub mod masque_relay;
pub mod migration;
pub mod mux;
pub mod netmon;
pub mod nic;
pub mod pmtu;
pub mod portmap;
pub mod qlog;
pub mod signaling;
pub mod stun;
pub mod upnp;
#[cfg(windows)]
pub mod update_http;
pub mod update_trust;
pub mod win_rio;

pub use bytes;
pub use quinn;

#[cfg(test)]
pub(crate) static ENV_TEST_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());
