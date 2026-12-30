use prost::Message;
use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, prost::Enumeration, Serialize, Deserialize)]
#[repr(i32)]
pub enum CandidateKind {
    Unknown = 0,
    /// Tier 0: Physical NIC LAN IPv4 (<1ms free direct)
    LanV4 = 1,
    /// Tier 0: Physical NIC LAN IPv6
    LanV6 = 2,
    /// Tier 1: Public IPv6 (free direct across CGNAT/5G/broadband)
    PublicV6 = 3,
    /// Tier 2: STUN-mapped IPv4 (UDP hole-punching)
    SrflxV4 = 4,
    /// Tier 2: UPnP/PCP-mapped IPv4
    UpnpV4 = 5,
    /// Tier 3: Backup relay node (only used if Tier 0..2 fail)
    Relay = 6,
}

impl CandidateKind {
    /// Higher priority means tried earlier / preferred over lower tiers.
    pub fn default_priority(self) -> u32 {
        match self {
            Self::LanV4 => 1000,
            Self::LanV6 => 950,
            Self::PublicV6 => 800,
            Self::UpnpV4 => 700,
            Self::SrflxV4 => 600,
            Self::Relay => 100,
            Self::Unknown => 0,
        }
    }

    pub fn is_free_direct_or_p2p(self) -> bool {
        matches!(
            self,
            Self::LanV4 | Self::LanV6 | Self::PublicV6 | Self::UpnpV4 | Self::SrflxV4
        )
    }
}

#[derive(Clone, PartialEq, Message, Serialize, Deserialize)]
pub struct Candidate {
    #[prost(enumeration = "CandidateKind", tag = "1")]
    pub kind: i32,
    #[prost(string, tag = "2")]
    pub addr: String,
    #[prost(uint32, tag = "3")]
    pub priority: u32,
}

impl Candidate {
    pub fn new(kind: CandidateKind, addr: impl Into<String>) -> Self {
        Self {
            kind: kind as i32,
            addr: addr.into(),
            priority: kind.default_priority(),
        }
    }

    pub fn kind_enum(&self) -> CandidateKind {
        CandidateKind::try_from(self.kind).unwrap_or(CandidateKind::Unknown)
    }
}

#[derive(Clone, PartialEq, Message, Serialize, Deserialize)]
pub struct RelayGrant {
    #[prost(string, tag = "1")]
    pub relay_udp_addr: String,
    #[prost(string, tag = "2")]
    pub relay_tls_addr: String,
    #[prost(bytes = "vec", tag = "3")]
    pub session_token: Vec<u8>,
    #[prost(uint64, tag = "4")]
    pub expires_at_unix: u64,
    /// When true, pure video Relay (`0x03`) is disabled by Hub policy, but low-bandwidth
    /// BGP Assist (`0x06`, <=512 kbps) + QAD (`0x05`) remain enabled on `relay_udp_addr`.
    #[prost(bool, tag = "5")]
    #[serde(default)]
    pub assist_only: bool,
    /// Optional secondary STUN endpoint on the Hub (e.g. port 3480 or secondary EIP) for
    /// fast <25ms port-dependent Symmetric NAT stride detection without third-party STUN wait.
    #[prost(string, tag = "6")]
    #[serde(default)]
    pub stun_secondary_addr: String,
    /// Optional self-hosted RFC 9298 HTTP/3 MASQUE `CONNECT-UDP` endpoint (`host:port` or `ip:port`).
    #[prost(string, tag = "7")]
    #[serde(default)]
    pub relay_masque_addr: String,
    /// Version 0 means no supplied pin (strict WebPKI only). Version 1 is the
    /// raw 32-byte Ed25519 public key, version 2 the parsed SPKI DER for other
    /// certificate key types. Both fields are scoped to this grant endpoint.
    #[prost(uint32, tag = "8")]
    #[serde(default)]
    pub relay_masque_pin_version: u32,
    #[prost(bytes = "vec", tag = "9")]
    #[serde(default)]
    pub relay_masque_pin: Vec<u8>,
}

#[derive(Clone, PartialEq, Message)]
pub struct RegisterHost {
    #[prost(string, tag = "1")]
    pub device_id: String,
    #[prost(bytes = "vec", tag = "2")]
    pub public_key: Vec<u8>,
    #[prost(string, tag = "3")]
    pub hostname: String,
    #[prost(string, tag = "4")]
    pub os_name: String,
    #[prost(uint64, tag = "5")]
    pub timestamp_unix: u64,
    #[prost(bytes = "vec", tag = "6")]
    pub signature: Vec<u8>,
    /// v2.0 signaling protocol version (`QLINK_PROTOCOL_VERSION_V2 = 2`); < 2 is rejected by v2 Hub.
    #[prost(uint32, tag = "7")]
    pub protocol_version: u32,
}

#[derive(Clone, PartialEq, Message)]
pub struct RegisterAck {
    #[prost(bool, tag = "1")]
    pub ok: bool,
    #[prost(string, tag = "2")]
    pub error: String,
    #[prost(uint32, tag = "3")]
    pub heartbeat_interval_sec: u32,
    #[prost(string, tag = "4")]
    pub stun_addr: String,
    /// Optional secondary Hub STUN endpoint (`3480/udp` or secondary EIP).
    #[prost(string, tag = "5")]
    pub stun_secondary_addr: String,
}

#[derive(Clone, PartialEq, Message)]
pub struct ConnectRequest {
    #[prost(string, tag = "1")]
    pub session_id: String,
    #[prost(string, tag = "2")]
    pub target_device_id: String,
    #[prost(string, tag = "3")]
    pub viewer_device_id: String,
    #[prost(bytes = "vec", tag = "4")]
    pub viewer_public_key: Vec<u8>,
    #[prost(string, tag = "5")]
    pub assist_code_hash: String,
    #[prost(message, repeated, tag = "6")]
    pub candidates: Vec<Candidate>,
    #[prost(bytes = "vec", tag = "7")]
    pub probe_key: Vec<u8>,
    #[prost(bool, tag = "8")]
    pub force_relay: bool,
    /// Set authoritatively by `qlink-hub` when Viewer and Host are bound to the same logged-in account.
    #[prost(bool, tag = "9")]
    pub same_account: bool,
    /// Session-scoped Relay-Assisted P2P hole-punching acceleration (both Viewer & Host accelerate P2P
    /// and pre-warm Relay; only falls back to pure Relay data if P2P completely fails).
    #[prost(bool, tag = "10")]
    pub relay_assist: bool,
    /// v2.0 signaling protocol version (`QLINK_PROTOCOL_VERSION_V2 = 2`); < 2 is rejected by v2 Hub.
    #[prost(uint32, tag = "11")]
    pub protocol_version: u32,
    /// When true, Viewer requests an isolated bulk/tools QUIC session (`qlink-bulk/2`, LEDBAT++).
    #[prost(bool, tag = "12")]
    pub tools_only: bool,
}

#[derive(Clone, PartialEq, Message)]
pub struct ConnectResponse {
    #[prost(string, tag = "1")]
    pub session_id: String,
    #[prost(bool, tag = "2")]
    pub accepted: bool,
    #[prost(string, tag = "3")]
    pub error: String,
    #[prost(bytes = "vec", tag = "4")]
    pub host_public_key: Vec<u8>,
    #[prost(message, repeated, tag = "5")]
    pub candidates: Vec<Candidate>,
    #[prost(message, optional, tag = "6")]
    pub relay_grant: Option<RelayGrant>,
}

#[derive(Clone, PartialEq, Message)]
pub struct CandidateTrickle {
    #[prost(string, tag = "1")]
    pub session_id: String,
    #[prost(string, tag = "2")]
    pub to_device_id: String,
    #[prost(message, optional, tag = "3")]
    pub candidate: Option<Candidate>,
    /// Batch of newly discovered candidates (preferred over single `candidate`).
    #[prost(message, repeated, tag = "4")]
    pub candidates: Vec<Candidate>,
    /// True once background STUN/UPnP gathering has completed on the sender side.
    #[prost(bool, tag = "5")]
    pub end_of_candidates: bool,
    /// Compact NAT hint: 0=Unknown, 1=Open, 2=Cone, 3=SymRandom, 4..=67=SymStride(v-3), 255=UdpBlocked.
    #[prost(uint32, tag = "6")]
    pub nat_hint: u32,
}

#[derive(Clone, PartialEq, Message)]
pub struct Ping {
    #[prost(uint64, tag = "1")]
    pub ts_ms: u64,
}

#[derive(Clone, PartialEq, Message)]
pub struct Pong {
    #[prost(uint64, tag = "1")]
    pub ts_ms: u64,
}

/// Authenticated out-of-band power action ("shutdown" | "reboot") pushed by Hub over signaling WS
/// so users can power off / reboot an online Host directly from device list without opening a video session.
#[derive(Clone, PartialEq, Message)]
pub struct RemotePower {
    #[prost(string, tag = "1")]
    pub action: String,
    #[prost(string, tag = "2")]
    pub requester_device_id: String,
    #[prost(uint64, tag = "3")]
    pub ts_unix: u64,
}

#[derive(Clone, PartialEq, prost::Oneof)]
pub enum SignalBody {
    #[prost(message, tag = "1")]
    RegisterHost(RegisterHost),
    #[prost(message, tag = "2")]
    RegisterAck(RegisterAck),
    #[prost(message, tag = "3")]
    ConnectRequest(ConnectRequest),
    #[prost(message, tag = "4")]
    ConnectResponse(ConnectResponse),
    #[prost(message, tag = "5")]
    CandidateTrickle(CandidateTrickle),
    #[prost(message, tag = "6")]
    Ping(Ping),
    #[prost(message, tag = "7")]
    Pong(Pong),
    #[prost(message, tag = "8")]
    RemotePower(RemotePower),
}

#[derive(Clone, PartialEq, Message)]
pub struct SignalEnvelope {
    #[prost(oneof = "SignalBody", tags = "1, 2, 3, 4, 5, 6, 7, 8")]
    pub body: Option<SignalBody>,
}

impl SignalEnvelope {
    pub fn wrap(body: SignalBody) -> Self {
        Self { body: Some(body) }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn remote_power_envelope_round_trip() {
        let env = SignalEnvelope::wrap(SignalBody::RemotePower(RemotePower {
            action: "shutdown".to_string(),
            requester_device_id: "viewer-dev-1".to_string(),
            ts_unix: 1_765_000_000,
        }));
        let bytes = env.encode_to_vec();
        let decoded = SignalEnvelope::decode(bytes.as_slice()).expect("decode RemotePower");
        match decoded.body {
            Some(SignalBody::RemotePower(rp)) => {
                assert_eq!(rp.action, "shutdown");
                assert_eq!(rp.requester_device_id, "viewer-dev-1");
                assert_eq!(rp.ts_unix, 1_765_000_000);
            }
            other => panic!("expected RemotePower, got {other:?}"),
        }
    }
}

#[cfg(test)]
mod masque_grant_compat_tests {
    use super::*;
    #[derive(Clone, PartialEq, prost::Message)]
    struct LegacyRelayGrant {
        #[prost(string, tag="1")]
        relay_udp_addr: String,
        #[prost(string, tag="2")]
        relay_tls_addr: String,
        #[prost(bytes="vec", tag="3")]
        session_token: Vec<u8>,
        #[prost(uint64, tag="4")]
        expires_at_unix: u64,
        #[prost(bool, tag="5")]
        assist_only: bool,
        #[prost(string, tag="6")]
        stun_secondary_addr: String,
        #[prost(string, tag="7")]
        relay_masque_addr: String,
    }

    #[test]
    fn optional_masque_pin_wire_tags_preserve_legacy_relay_grant_and_default_absent_pin() {
        let old=LegacyRelayGrant{relay_udp_addr:"127.0.0.1:3479".into(),
            relay_tls_addr:String::new(),session_token:vec![9;16],expires_at_unix:12345,
            assist_only:false,stun_secondary_addr:String::new(),relay_masque_addr:"127.0.0.1:443".into()};
        let mut current=RelayGrant::decode(old.encode_to_vec().as_slice()).unwrap();
        assert_eq!(current.relay_masque_pin_version,0);
        assert!(current.relay_masque_pin.is_empty());
        current.relay_masque_pin_version=1;
        current.relay_masque_pin=vec![7;32];
        let restored=LegacyRelayGrant::decode(current.encode_to_vec().as_slice()).unwrap();
        assert_eq!(restored,old);
    }
}
