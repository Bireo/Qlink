//! Permanent cryptographic device identity (Ed25519) & E2EE mutual-auth QUIC TLS configs.
//!
//! Device identity is completely decoupled from IP addresses:
//! `DeviceID = "QL-" + Base32(Blake3(Ed25519PubKey)[0..10])` -> e.g. `QL-ABCD-EFGH-IJKL-MNOP`.
//! Even if a session falls back to the Relay server, both peers verify each other's exact
//! Ed25519 public key inside the QUIC TLS 1.3 handshake, making MITM impossible.

use crate::congestion_cc::{
    is_bulk_ledbat_disabled, is_single_loop_cc_disabled, LedbatPlusPlusConfig, MediaCcBridge,
    MediaFriendlyCcConfig,
};
use anyhow::{anyhow, Context, Result};
use data_encoding::BASE32_NOPAD;
use ed25519_dalek::{Signature, Signer, SigningKey, Verifier, VerifyingKey};
use rand::rngs::OsRng;
use rcgen::{CertificateParams, KeyPair, PKCS_ED25519};
use rustls::client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier};
use rustls::pki_types::{CertificateDer, PrivateKeyDer, PrivatePkcs8KeyDer, ServerName, UnixTime};
use rustls::server::danger::{ClientCertVerified, ClientCertVerifier};
use rustls::{DigitallySignedStruct, DistinguishedName, Error as TlsError, SignatureScheme};
use serde::{Deserialize, Serialize};
use std::path::Path;
use std::sync::Arc;

pub const ALPN_QLINK: &[u8] = b"qlink/1";
/// v2.0 primary interactive QUIC congestion domain (video/audio/input/control, BBR).
pub const ALPN_QLINK_V2: &[u8] = b"qlink/2";
/// v2.0 isolated bulk QUIC congestion domain (file transfer, terminal, port-forward, Cubic).
pub const ALPN_QLINK_BULK_V2: &[u8] = b"qlink-bulk/2";

/// Path media/link profile used to select QUIC `AckFrequencyConfig` before handshake/accept.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AckPathProfile {
    /// Full-duplex wired LAN (Ethernet / USB direct, non-hotspot):
    /// `ack_eliciting_threshold = 5` (in `4..=6`), `max_ack_delay = 2ms`, `reordering_threshold = 2`.
    WiredFullDuplexLan,
    /// Low-latency direct P2P over wired / non-hotspot link:
    /// `ack_eliciting_threshold = 5`, `max_ack_delay = 3ms`, `reordering_threshold = 2`.
    DirectLowLatency,
    /// Half-duplex Wi-Fi / personal hotspot / 4G-5G cellular / Relay:
    /// `ack_eliciting_threshold = 7` (in `6..=8`), `max_ack_delay = 4ms` (reverse ACK cap <= 250 pkt/s),
    /// `reordering_threshold = 3`.
    HalfDuplexWirelessOrCellular,
}

/// Resolved QUIC `AckFrequencyConfig` numeric parameters (shared by config builder & unit tests).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct AckFrequencyParams {
    pub ack_eliciting_threshold: u32,
    pub max_ack_delay: std::time::Duration,
    pub reordering_threshold: u32,
}

pub fn ack_profile_label(profile: AckPathProfile) -> &'static str {
    if adaptive_ack_disabled() {
        return "Baseline";
    }
    match profile {
        AckPathProfile::WiredFullDuplexLan => "WiredFullDuplexLan",
        AckPathProfile::DirectLowLatency => "DirectLowLatency",
        AckPathProfile::HalfDuplexWirelessOrCellular => "HalfDuplexWirelessOrCellular",
    }
}

/// Real-time kill-switch check for `QLINK_DISABLE_ADAPTIVE_ACK` (no `OnceLock` cache).
pub fn adaptive_ack_disabled() -> bool {
    let Some(raw) = std::env::var_os("QLINK_DISABLE_ADAPTIVE_ACK") else {
        return false;
    };
    let v = raw.to_string_lossy();
    let t = v.trim();
    t == "1" || t.eq_ignore_ascii_case("true") || t.eq_ignore_ascii_case("on")
}

/// Computes `AckFrequencyParams` for `profile`, honoring real-time `QLINK_DISABLE_ADAPTIVE_ACK`.
pub fn ack_frequency_params(profile: AckPathProfile) -> AckFrequencyParams {
    if adaptive_ack_disabled() {
        return AckFrequencyParams {
            ack_eliciting_threshold: 10,
            max_ack_delay: std::time::Duration::from_millis(5),
            reordering_threshold: 2,
        };
    }
    match profile {
        AckPathProfile::WiredFullDuplexLan => AckFrequencyParams {
            ack_eliciting_threshold: 5,
            max_ack_delay: std::time::Duration::from_millis(2),
            reordering_threshold: 2,
        },
        AckPathProfile::DirectLowLatency => AckFrequencyParams {
            ack_eliciting_threshold: 5,
            max_ack_delay: std::time::Duration::from_millis(3),
            reordering_threshold: 2,
        },
        AckPathProfile::HalfDuplexWirelessOrCellular => AckFrequencyParams {
            ack_eliciting_threshold: 7,
            max_ack_delay: std::time::Duration::from_millis(6),
            reordering_threshold: 4,
        },
    }
}

/// Pure constructor for path-aware `quinn::AckFrequencyConfig` (real-time kill-switch, no `OnceLock`).
pub fn build_ack_frequency_config(profile: AckPathProfile) -> quinn::AckFrequencyConfig {
    let p = ack_frequency_params(profile);
    let mut ack_freq = quinn::AckFrequencyConfig::default();
    ack_freq.ack_eliciting_threshold(quinn::VarInt::from_u32(p.ack_eliciting_threshold));
    ack_freq.max_ack_delay(Some(p.max_ack_delay));
    ack_freq.reordering_threshold(quinn::VarInt::from_u32(p.reordering_threshold));
    ack_freq
}

/// Derives `AckPathProfile` from route flags and local physical outbound NIC medium.
pub fn infer_ack_path_profile(
    is_lan: bool,
    is_relay: bool,
    is_hotspot_or_cellular: bool,
    local_wireless_or_cellular: bool,
) -> AckPathProfile {
    if is_relay || is_hotspot_or_cellular || local_wireless_or_cellular {
        AckPathProfile::HalfDuplexWirelessOrCellular
    } else if is_lan {
        AckPathProfile::WiredFullDuplexLan
    } else {
        AckPathProfile::DirectLowLatency
    }
}

/// Derives a conservative initial `AckPathProfile` from the host's local primary outbound NIC.
pub fn local_default_ack_profile(is_lan: bool) -> AckPathProfile {
    infer_ack_path_profile(
        is_lan,
        false,
        false,
        crate::nic::is_primary_interface_wireless_or_cellular(),
    )
}

/// Dedicated ALPN for file-transfer-only ("tools") sessions. Negotiated during the TLS
/// handshake — i.e. BEFORE the Host reads `Hello` — so the Host can:
///   1. join the session as a read-only Viewer WITHOUT preempting an active controller,
///   2. skip screen capture / audio capture entirely,
///   3. still allow uploads through the `file_tools` permission bit.
pub const ALPN_QLINK_FILE: &[u8] = b"qlink-file/1";

/// Returns the ALPN protocol negotiated for a QUIC connection, if any.
pub fn negotiated_alpn(conn: &quinn::Connection) -> Option<Vec<u8>> {
    conn.handshake_data().and_then(|data| {
        data.downcast::<quinn::crypto::rustls::HandshakeData>()
            .ok()
            .and_then(|handshake| handshake.protocol.clone())
    })
}

/// True when the peer negotiated the v2.0 isolated bulk ALPN (`qlink-bulk/2`).
pub fn is_bulk_v2_connection(conn: &quinn::Connection) -> bool {
    negotiated_alpn(conn).as_deref() == Some(ALPN_QLINK_BULK_V2)
}

/// True when the peer negotiated a bulk/file-tools ALPN (`qlink-bulk/2` or legacy `qlink-file/1`).
pub fn is_file_tools_connection(conn: &quinn::Connection) -> bool {
    matches!(
        negotiated_alpn(conn).as_deref(),
        Some(ALPN_QLINK_BULK_V2) | Some(ALPN_QLINK_FILE)
    )
}

#[derive(Clone)]
pub struct DeviceIdentity {
    signing_key: SigningKey,
    pub device_id: String,
}

#[derive(Serialize, Deserialize)]
struct StoredIdentity {
    secret_key_hex: String,
    device_id: String,
}

impl DeviceIdentity {
    pub fn generate() -> Self {
        let signing_key = SigningKey::generate(&mut OsRng);
        let device_id = derive_device_id(signing_key.verifying_key().as_bytes());
        Self {
            signing_key,
            device_id,
        }
    }

    pub fn load_or_create(path: &Path) -> Result<Self> {
        if path.exists() {
            let raw = std::fs::read_to_string(path)
                .with_context(|| format!("reading identity {}", path.display()))?;
            let stored: StoredIdentity = serde_json::from_str(&raw)?;
            let bytes = hex::decode(&stored.secret_key_hex)?;
            let arr: [u8; 32] = bytes
                .try_into()
                .map_err(|_| anyhow!("invalid Ed25519 secret key length"))?;
            let signing_key = SigningKey::from_bytes(&arr);
            let device_id = derive_device_id(signing_key.verifying_key().as_bytes());
            return Ok(Self {
                signing_key,
                device_id,
            });
        }

        let id = Self::generate();
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let stored = StoredIdentity {
            secret_key_hex: hex::encode(id.signing_key.to_bytes()),
            device_id: id.device_id.clone(),
        };
        std::fs::write(path, serde_json::to_string_pretty(&stored)?)?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600));
        }
        Ok(id)
    }

    pub fn public_key_bytes(&self) -> [u8; 32] {
        self.signing_key.verifying_key().to_bytes()
    }

    pub fn sign(&self, message: &[u8]) -> [u8; 64] {
        self.signing_key.sign(message).to_bytes()
    }

    /// Generates an ephemeral self-signed X.509 certificate embedding our exact `device_id`
    /// and a fresh Ed25519 TLS key, signed/bound by our permanent identity via SAN.
    /// Actually, we encode our permanent Ed25519 key directly into PKCS#8 so the TLS
    /// peer certificate's public key IS our permanent Ed25519 public key!
    pub fn build_tls_cert_and_key(&self) -> Result<(CertificateDer<'static>, PrivateKeyDer<'static>)> {
        // RFC 8410 Ed25519 PKCS#8 v1 wrapper (16-byte prefix + 32-byte raw seed = 48 bytes)
        const ED25519_PKCS8_PREFIX: [u8; 16] = [
            0x30, 0x2e, 0x02, 0x01, 0x00, 0x30, 0x05, 0x06,
            0x03, 0x2b, 0x65, 0x70, 0x04, 0x22, 0x04, 0x20,
        ];
        let mut pkcs8 = Vec::with_capacity(48);
        pkcs8.extend_from_slice(&ED25519_PKCS8_PREFIX);
        pkcs8.extend_from_slice(&self.signing_key.to_bytes());

        let key_pair = KeyPair::from_pkcs8_der_and_sign_algo(
            &PrivatePkcs8KeyDer::from(pkcs8.clone()),
            &PKCS_ED25519,
        )
        .context("build rcgen Ed25519 KeyPair")?;

        let params = CertificateParams::new(vec![self.device_id.clone(), "qlink.local".into()])?;
        let cert = params.self_signed(&key_pair)?;
        Ok((
            CertificateDer::from(cert.der().to_vec()),
            PrivateKeyDer::Pkcs8(PrivatePkcs8KeyDer::from(pkcs8)),
        ))
    }

    /// Builds a QUIC `ServerConfig` (Host side) with optional exact Viewer Ed25519 key pinning.
    pub fn quic_server_config(&self, allowed_viewer_pubkey: Option<[u8; 32]>) -> Result<quinn::ServerConfig> {
        self.quic_server_config_with_mtu(allowed_viewer_pubkey, 1200)
    }

    /// Builds a QUIC `ServerConfig` with an explicit initial MTU (`1200..=1472`, used for DF-PMTU verified LAN).
    pub fn quic_server_config_with_mtu(
        &self,
        allowed_viewer_pubkey: Option<[u8; 32]>,
        initial_mtu: u16,
    ) -> Result<quinn::ServerConfig> {
        let profile = local_default_ack_profile(initial_mtu > 1200);
        self.quic_server_config_with_mtu_and_profile(allowed_viewer_pubkey, initial_mtu, profile)
    }

    /// Builds a QUIC `ServerConfig` tuned for an explicit `AckPathProfile` (default initial MTU 1200).
    pub fn quic_server_config_for_profile(
        &self,
        allowed_viewer_pubkey: Option<[u8; 32]>,
        profile: AckPathProfile,
    ) -> Result<quinn::ServerConfig> {
        self.quic_server_config_with_mtu_and_profile_and_cc(
            allowed_viewer_pubkey,
            1200,
            profile,
            None,
        )
    }

    /// Builds a QUIC `ServerConfig` with an isolated per-peer `MediaCcBridge` (for single-loop CC).
    pub fn quic_server_config_for_profile_with_cc(
        &self,
        allowed_viewer_pubkey: Option<[u8; 32]>,
        profile: AckPathProfile,
        cc_bridge: Option<Arc<MediaCcBridge>>,
    ) -> Result<quinn::ServerConfig> {
        self.quic_server_config_with_mtu_and_profile_and_cc(
            allowed_viewer_pubkey,
            1200,
            profile,
            cc_bridge,
        )
    }

    /// Builds a QUIC `ServerConfig` with explicit initial MTU and `AckPathProfile`.
    pub fn quic_server_config_with_mtu_and_profile(
        &self,
        allowed_viewer_pubkey: Option<[u8; 32]>,
        initial_mtu: u16,
        profile: AckPathProfile,
    ) -> Result<quinn::ServerConfig> {
        self.quic_server_config_with_mtu_and_profile_and_cc(
            allowed_viewer_pubkey,
            initial_mtu,
            profile,
            None,
        )
    }

    /// Builds a QUIC `ServerConfig` with explicit initial MTU, `AckPathProfile`, and optional `MediaCcBridge`.
    pub fn quic_server_config_with_mtu_and_profile_and_cc(
        &self,
        allowed_viewer_pubkey: Option<[u8; 32]>,
        initial_mtu: u16,
        profile: AckPathProfile,
        cc_bridge: Option<Arc<MediaCcBridge>>,
    ) -> Result<quinn::ServerConfig> {
        let (cert, key) = self.build_tls_cert_and_key()?;
        let provider = Arc::new(rustls::crypto::ring::default_provider());
        let verifier: Arc<dyn ClientCertVerifier> = Arc::new(PinnedEd25519Verifier {
            expected_pubkey: allowed_viewer_pubkey,
            provider: provider.clone(),
        });
        let mut tls = rustls::ServerConfig::builder_with_provider(provider)
            .with_protocol_versions(&[&rustls::version::TLS13])?
            .with_client_cert_verifier(verifier)
            .with_single_cert(vec![cert], key)?;
        // Server preference order: v2.0 isolated bulk (`qlink-bulk/2`) and interactive (`qlink/2`)
        // take priority, while keeping v1 ALPNs for legacy test compatibility.
        tls.alpn_protocols = vec![
            ALPN_QLINK_BULK_V2.to_vec(),
            ALPN_QLINK_V2.to_vec(),
            ALPN_QLINK_FILE.to_vec(),
            ALPN_QLINK.to_vec(),
        ];

        let quic_crypto = quinn::crypto::rustls::QuicServerConfig::try_from(tls)?;
        let mut server_cfg = quinn::ServerConfig::with_crypto(Arc::new(quic_crypto));
        // Enable controlled one-shot DPLPMTUD: when `initial_mtu == 1200` (default server config
        // accepting both LAN and 5G/464XLAT clients), cap upper bound to 1352 so DF=1 probes
        // never blackhole on cellular IPv6 NlMtu=1400 / 464XLAT tunnels!
        let mtu_upper = if initial_mtu > 1200 { initial_mtu } else { 1352 };
        let init_rtt_ms = if initial_mtu > 1200 { 5 } else { 35 };
        let init_win = if initial_mtu > 1200 {
            768 * 1024
        } else {
            MEDIA_INITIAL_WINDOW
        };
        server_cfg.transport_config(Arc::new(low_latency_transport_with_profile_and_bridge(
            initial_mtu,
            mtu_upper,
            init_rtt_ms,
            init_win,
            profile,
            cc_bridge,
        )?));
        Ok(server_cfg)
    }

    /// Builds a QUIC `ServerConfig` for the v2.0 isolated bulk congestion domain (`qlink-bulk/2` / `qlink-file/1`).
    /// Uses LEDBAT++ low-queuing congestion control (with real-time `QLINK_DISABLE_BULK_LEDBAT`
    /// fallback to BBRv1) and `PinnedEd25519Verifier`.
    pub fn quic_bulk_server_config_with_mtu_and_profile_and_cc(
        &self,
        allowed_viewer_pubkey: Option<[u8; 32]>,
        initial_mtu: u16,
        cc_bridge: Option<Arc<MediaCcBridge>>,
    ) -> Result<quinn::ServerConfig> {
        let (cert, key) = self.build_tls_cert_and_key()?;
        let provider = Arc::new(rustls::crypto::ring::default_provider());
        let verifier: Arc<dyn ClientCertVerifier> = Arc::new(PinnedEd25519Verifier {
            expected_pubkey: allowed_viewer_pubkey,
            provider: provider.clone(),
        });
        let mut tls = rustls::ServerConfig::builder_with_provider(provider)
            .with_protocol_versions(&[&rustls::version::TLS13])?
            .with_client_cert_verifier(verifier)
            .with_single_cert(vec![cert], key)?;
        tls.alpn_protocols = vec![ALPN_QLINK_BULK_V2.to_vec(), ALPN_QLINK_FILE.to_vec()];

        let quic_crypto = quinn::crypto::rustls::QuicServerConfig::try_from(tls)?;
        let mut server_cfg = quinn::ServerConfig::with_crypto(Arc::new(quic_crypto));
        server_cfg.transport_config(Arc::new(bulk_transport_with_mtu_and_bridge(
            initial_mtu,
            cc_bridge,
        )?));
        Ok(server_cfg)
    }

    /// Builds a QUIC `ClientConfig` (Viewer side) pinning the exact Host Ed25519 public key.
    pub fn quic_client_config(&self, expected_host_pubkey: [u8; 32]) -> Result<quinn::ClientConfig> {
        self.quic_client_config_with_mtu(Some(expected_host_pubkey), 1200)
    }

    /// Route-aware QUIC `ClientConfig` for Hub-negotiated interactive sessions:
    /// - Keeps `initial_mtu = 1200` so QUIC Initial handshakes NEVER fail on PPPoE/VPN/cellular.
    /// - Enables controlled one-shot DPLPMTUD (`1452` on non-hotspot IPv4 LAN, `1352` on IPv6 /
    ///   WAN / hotspot to stay strictly inside cellular IPv6 `NlMtu = 1400`!).
    /// - Gives LAN fast startup (`10-15ms` initial RTT, `384-512 KiB` initial cwnd) while keeping
    ///   WAN/5G conservative (`65ms`, `192 KiB`).
    pub fn quic_client_config_for_route(
        &self,
        expected_host_pubkey: Option<[u8; 32]>,
        is_lan: bool,
        is_ipv6: bool,
        is_hotspot: bool,
    ) -> Result<quinn::ClientConfig> {
        let profile = infer_ack_path_profile(
            is_lan,
            false,
            is_hotspot,
            crate::nic::is_primary_interface_wireless_or_cellular(),
        );
        self.quic_client_config_for_path(expected_host_pubkey, is_lan, is_ipv6, is_hotspot, profile)
    }

    /// Route-aware QUIC `ClientConfig` with explicit `AckPathProfile`.
    pub fn quic_client_config_for_path(
        &self,
        expected_host_pubkey: Option<[u8; 32]>,
        is_lan: bool,
        is_ipv6: bool,
        is_hotspot: bool,
        profile: AckPathProfile,
    ) -> Result<quinn::ClientConfig> {
        self.quic_client_config_for_path_with_cc(
            expected_host_pubkey,
            is_lan,
            is_ipv6,
            is_hotspot,
            profile,
            None,
        )
    }

    /// Route-aware QUIC `ClientConfig` with explicit `AckPathProfile` and optional `MediaCcBridge`.
    pub fn quic_client_config_for_path_with_cc(
        &self,
        expected_host_pubkey: Option<[u8; 32]>,
        is_lan: bool,
        is_ipv6: bool,
        is_hotspot: bool,
        profile: AckPathProfile,
        cc_bridge: Option<Arc<MediaCcBridge>>,
    ) -> Result<quinn::ClientConfig> {
        let (mtu_upper, init_rtt_ms, init_win) = if is_lan && !is_ipv6 && !is_hotspot {
            (1452u16, 10u64, 1024 * 1024)
        } else if is_lan && !is_ipv6 && is_hotspot {
            (1352u16, 15u64, 512 * 1024)
        } else {
            // 512 KiB initial window so PC-to-PC Direct P2P links ramp immediately to 40-60 Mbps
            // without choking startup throughput while MicroPacer prevents router bufferbloat.
            (1352u16, 55u64, MEDIA_INITIAL_WINDOW)
        };
        let (cert, key) = self.build_tls_cert_and_key()?;
        let provider = Arc::new(rustls::crypto::ring::default_provider());
        let verifier = Arc::new(PinnedEd25519Verifier {
            expected_pubkey: expected_host_pubkey,
            provider: provider.clone(),
        });
        let mut tls = rustls::ClientConfig::builder_with_provider(provider)
            .with_protocol_versions(&[&rustls::version::TLS13])?
            .dangerous()
            .with_custom_certificate_verifier(verifier)
            .with_client_auth_cert(vec![cert], key)?;
        tls.alpn_protocols = [ALPN_QLINK_V2, ALPN_QLINK]
            .iter()
            .map(|p| p.to_vec())
            .collect();

        let quic_crypto = quinn::crypto::rustls::QuicClientConfig::try_from(tls)?;
        let mut client_cfg = quinn::ClientConfig::new(Arc::new(quic_crypto));
        client_cfg.transport_config(Arc::new(low_latency_transport_with_profile_and_bridge(
            1200,
            mtu_upper,
            init_rtt_ms,
            init_win,
            profile,
            cc_bridge,
        )?));
        Ok(client_cfg)
    }

    /// Builds a QUIC `ClientConfig` with optional pubkey pinning (None only for zero-Hub LAN assist-code auth)
    /// and explicit initial MTU (`1200..=1472`, unlocked when LAN DF-PMTU probe passes).
    pub fn quic_client_config_with_mtu(
        &self,
        expected_host_pubkey: Option<[u8; 32]>,
        initial_mtu: u16,
    ) -> Result<quinn::ClientConfig> {
        let profile = local_default_ack_profile(initial_mtu > 1200);
        self.quic_client_config_with_mtu_and_alpn_and_profile(
            expected_host_pubkey,
            initial_mtu,
            &[ALPN_QLINK_V2, ALPN_QLINK],
            profile,
        )
    }

    /// Builds a QUIC `ClientConfig` with explicit initial MTU and `AckPathProfile`.
    pub fn quic_client_config_with_mtu_and_profile(
        &self,
        expected_host_pubkey: Option<[u8; 32]>,
        initial_mtu: u16,
        profile: AckPathProfile,
    ) -> Result<quinn::ClientConfig> {
        self.quic_client_config_with_mtu_and_alpn_and_profile(
            expected_host_pubkey,
            initial_mtu,
            &[ALPN_QLINK_V2, ALPN_QLINK],
            profile,
        )
    }

    /// Builds a QUIC `ClientConfig` for the v2.0 isolated bulk congestion domain (`qlink-bulk/2`).
    /// Uses LEDBAT++ low-queuing congestion control (with real-time `QLINK_DISABLE_BULK_LEDBAT`
    /// fallback to BBRv1) so bulk file/terminal/port-forward traffic yields cleanly (< 10ms)
    /// to interactive video/input on `qlink/2`.
    pub fn quic_bulk_client_config_with_mtu(
        &self,
        expected_host_pubkey: Option<[u8; 32]>,
        initial_mtu: u16,
    ) -> Result<quinn::ClientConfig> {
        self.quic_bulk_client_config_with_mtu_and_cc(expected_host_pubkey, initial_mtu, None)
    }

    pub fn quic_bulk_client_config_with_mtu_and_cc(
        &self,
        expected_host_pubkey: Option<[u8; 32]>,
        initial_mtu: u16,
        cc_bridge: Option<Arc<MediaCcBridge>>,
    ) -> Result<quinn::ClientConfig> {
        let (cert, key) = self.build_tls_cert_and_key()?;
        let provider = Arc::new(rustls::crypto::ring::default_provider());
        let verifier = Arc::new(PinnedEd25519Verifier {
            expected_pubkey: expected_host_pubkey,
            provider: provider.clone(),
        });
        let mut tls = rustls::ClientConfig::builder_with_provider(provider)
            .with_protocol_versions(&[&rustls::version::TLS13])?
            .dangerous()
            .with_custom_certificate_verifier(verifier)
            .with_client_auth_cert(vec![cert], key)?;
        tls.alpn_protocols = vec![ALPN_QLINK_BULK_V2.to_vec(), ALPN_QLINK_FILE.to_vec()];

        let quic_crypto = quinn::crypto::rustls::QuicClientConfig::try_from(tls)?;
        let mut client_cfg = quinn::ClientConfig::new(Arc::new(quic_crypto));
        client_cfg.transport_config(Arc::new(bulk_transport_with_mtu_and_bridge(
            initial_mtu,
            cc_bridge,
        )?));
        Ok(client_cfg)
    }

    /// Builds a QUIC `ClientConfig` with an explicit ALPN preference list.
    ///
    /// File-transfer workers pass `&[ALPN_QLINK_FILE, ALPN_QLINK]` so a modern Host negotiates
    /// the tools ALPN (capture disabled, coexists with a controller) while an older Host that
    /// only advertises `qlink/1` still accepts the connection as a normal session.
    pub fn quic_client_config_with_mtu_and_alpn(
        &self,
        expected_host_pubkey: Option<[u8; 32]>,
        initial_mtu: u16,
        alpn: &[&[u8]],
    ) -> Result<quinn::ClientConfig> {
        let profile = local_default_ack_profile(initial_mtu > 1200);
        self.quic_client_config_with_mtu_and_alpn_and_profile(
            expected_host_pubkey,
            initial_mtu,
            alpn,
            profile,
        )
    }

    fn quic_client_config_with_mtu_and_alpn_and_profile(
        &self,
        expected_host_pubkey: Option<[u8; 32]>,
        initial_mtu: u16,
        alpn: &[&[u8]],
        profile: AckPathProfile,
    ) -> Result<quinn::ClientConfig> {
        let (cert, key) = self.build_tls_cert_and_key()?;
        let provider = Arc::new(rustls::crypto::ring::default_provider());
        let verifier = Arc::new(PinnedEd25519Verifier {
            expected_pubkey: expected_host_pubkey,
            provider: provider.clone(),
        });
        let mut tls = rustls::ClientConfig::builder_with_provider(provider)
            .with_protocol_versions(&[&rustls::version::TLS13])?
            .dangerous()
            .with_custom_certificate_verifier(verifier)
            .with_client_auth_cert(vec![cert], key)?;
        tls.alpn_protocols = alpn.iter().map(|p| p.to_vec()).collect();

        let quic_crypto = quinn::crypto::rustls::QuicClientConfig::try_from(tls)?;
        let mut client_cfg = quinn::ClientConfig::new(Arc::new(quic_crypto));
        client_cfg.transport_config(Arc::new(low_latency_transport_with_mtu(
            initial_mtu,
            profile,
        )?));
        Ok(client_cfg)
    }
}

/// Initial congestion window for media sessions (512 KiB -> ~58 Mbps @ 70ms RTT so PC-to-PC
/// UHD/Original/4K streams start sharp immediately while MicroPacer prevents router bloat).
const MEDIA_INITIAL_WINDOW: u64 = 512 * 1024;

/// Shared QUIC datagram send buffer size (8 MiB). Exported so `HostVideoSender` computes exact
/// queued backlog (`QUIC_DGRAM_SEND_BUF_BYTES - conn.datagram_send_buffer_space()`) with zero drift
/// while supporting 144Hz & 4K/60M bursts across LAN/P2P without artificial datagram drops.
pub const QUIC_DGRAM_SEND_BUF_BYTES: usize = 8 * 1024 * 1024;

/// Shared QUIC transport tuning for Host and Viewer.
///
/// Uses BBR instead of the default Cubic. Cubic halves its window on any loss and then
/// regrows it slowly, so on Wi-Fi a single lost packet makes datagrams queue in the
/// send buffer and latency climbs. BBR paces to the measured bottleneck bandwidth and
/// does not collapse its window on random (non-congestive) loss, which RS-FEC already covers.
fn low_latency_transport_with_mtu(
    initial_mtu: u16,
    profile: AckPathProfile,
) -> Result<quinn::TransportConfig> {
    let init_rtt_ms = if initial_mtu > 1200 { 5 } else { 65 };
    let init_win = if initial_mtu > 1200 {
        MEDIA_INITIAL_WINDOW
    } else {
        192 * 1024
    };
    let upper = if initial_mtu > 1200 { initial_mtu } else { 1352 };
    low_latency_transport_with_profile(initial_mtu, upper, init_rtt_ms, init_win, profile)
}

fn low_latency_transport_with_profile(
    initial_mtu: u16,
    mtu_upper_bound: u16,
    init_rtt_ms: u64,
    initial_window: u64,
    profile: AckPathProfile,
) -> Result<quinn::TransportConfig> {
    low_latency_transport_with_profile_and_bridge(
        initial_mtu,
        mtu_upper_bound,
        init_rtt_ms,
        initial_window,
        profile,
        None,
    )
}

pub fn low_latency_transport_with_profile_and_bridge(
    initial_mtu: u16,
    mtu_upper_bound: u16,
    init_rtt_ms: u64,
    initial_window: u64,
    profile: AckPathProfile,
    cc_bridge: Option<Arc<MediaCcBridge>>,
) -> Result<quinn::TransportConfig> {
    let mut transport = quinn::TransportConfig::default();
    // 30s idle timeout + 2.5s keepalive prevents spurious disconnects across aggressive
    // carrier CGNAT / Wi-Fi roaming / brief Windows sleep-resume jitter.
    transport.max_idle_timeout(Some(std::time::Duration::from_secs(30).try_into()?));
    transport.keep_alive_interval(Some(std::time::Duration::from_millis(2500)));
    // Path-aware AckFrequencyConfig (with real-time QLINK_DISABLE_ADAPTIVE_ACK kill-switch):
    // - WiredFullDuplexLan: threshold 5, max_ack_delay 2ms, reordering 2
    // - DirectLowLatency: threshold 5, max_ack_delay 3ms, reordering 2
    // - HalfDuplexWirelessOrCellular: threshold 7, max_ack_delay 4ms (caps reverse ACKs <=250 pkt/s)
    transport.ack_frequency_config(Some(build_ack_frequency_config(profile)));
    transport.initial_rtt(std::time::Duration::from_millis(init_rtt_ms));
    let mtu = initial_mtu.clamp(1200, 1472);
    transport.initial_mtu(mtu);
    transport.min_mtu(1200);
    // Controlled one-shot RFC 8899 DPLPMTUD: probes upward right after handshake (600s re-probe
    // interval avoids mid-stream jitter) and respects cellular IPv6 NlMtu=1400 (`upper <= 1352`).
    let upper = mtu_upper_bound.clamp(mtu, 1472);
    if upper > mtu {
        let mut mtu_cfg = quinn::MtuDiscoveryConfig::default();
        mtu_cfg
            .upper_bound(upper)
            .interval(std::time::Duration::from_secs(600))
            .black_hole_cooldown(std::time::Duration::from_secs(10));
        transport.mtu_discovery_config(Some(mtu_cfg));
    } else {
        transport.mtu_discovery_config(None);
    }
    transport.datagram_receive_buffer_size(Some(8 * 1024 * 1024));
    transport.datagram_send_buffer_size(QUIC_DGRAM_SEND_BUF_BYTES);
    if is_single_loop_cc_disabled() {
        let mut bbr = quinn::congestion::BbrConfig::default();
        bbr.initial_window(initial_window);
        transport.congestion_controller_factory(Arc::new(bbr));
    } else {
        transport.congestion_controller_factory(Arc::new(MediaFriendlyCcConfig {
            initial_window,
            bridge: cc_bridge,
        }));
    }
    Ok(transport)
}

/// Separate LEDBAT++ congestion-domain transport for `qlink-bulk/2` (files, terminal, port-forward).
/// Targets < 10ms queuing delay with real-time `QLINK_DISABLE_BULK_LEDBAT` fallback to BBRv1,
/// while `LinkCoordinator` enforces 10/20ms preemption and residual bandwidth budgeting.
pub fn bulk_transport_with_mtu_and_bridge(
    initial_mtu: u16,
    cc_bridge: Option<Arc<MediaCcBridge>>,
) -> Result<quinn::TransportConfig> {
    let mut transport = quinn::TransportConfig::default();
    transport.max_idle_timeout(Some(std::time::Duration::from_secs(30).try_into()?));
    transport.keep_alive_interval(Some(std::time::Duration::from_millis(5000)));
    transport.initial_rtt(std::time::Duration::from_millis(60));
    let mtu = initial_mtu.clamp(1200, 1472);
    transport.initial_mtu(mtu);
    transport.min_mtu(1200);
    transport.mtu_discovery_config(None);
    transport.receive_window(quinn::VarInt::from_u32(16 * 1024 * 1024));
    transport.stream_receive_window(quinn::VarInt::from_u32(8 * 1024 * 1024));
    transport.send_window(4 * 1024 * 1024);
    if is_bulk_ledbat_disabled() {
        let mut bbr = quinn::congestion::BbrConfig::default();
        bbr.initial_window(128 * 1024);
        transport.congestion_controller_factory(Arc::new(bbr));
    } else {
        transport.congestion_controller_factory(Arc::new(LedbatPlusPlusConfig {
            initial_window: 128 * 1024,
            bridge: cc_bridge,
        }));
    }
    Ok(transport)
}

/// Derives permanent human-friendly DeviceID (`QL-XXXX-XXXX-XXXX-XXXX`) from Ed25519 pubkey.
pub fn derive_device_id(pubkey: &[u8]) -> String {
    let hash = blake3::hash(pubkey);
    let b32 = BASE32_NOPAD.encode(&hash.as_bytes()[..10]); // 16 Base32 chars
    format!(
        "QL-{}-{}-{}-{}",
        &b32[0..4],
        &b32[4..8],
        &b32[8..12],
        &b32[12..16]
    )
}

pub fn verify_ed25519(pubkey: &[u8], message: &[u8], signature: &[u8]) -> bool {
    let Ok(pk_arr): Result<[u8; 32], _> = pubkey.try_into() else {
        return false;
    };
    let Ok(sig_arr): Result<[u8; 64], _> = signature.try_into() else {
        return false;
    };
    let Ok(vk) = VerifyingKey::from_bytes(&pk_arr) else {
        return false;
    };
    vk.verify(message, &Signature::from_bytes(&sig_arr)).is_ok()
}

/// Canonical message signed by a device's Ed25519 private key to prove possession (PoP)
/// before binding `device_id` to an owner account (`SEC-03`).
pub fn canonical_bind_device_message(account_id: &str, device_id: &str, timestamp_unix: u64) -> String {
    format!(
        "QLINK-BIND-V1\n{}\n{}\n{}",
        account_id.trim(),
        device_id.trim(),
        timestamp_unix
    )
}

/// Verifies a device's Ed25519 Proof-of-Possession (PoP) signature for `/api/devices/bind`.
pub fn verify_bind_device_pop(
    account_id: &str,
    device_id: &str,
    pubkey_bytes: &[u8],
    timestamp_unix: u64,
    signature_bytes: &[u8],
    now_unix: u64,
) -> bool {
    if pubkey_bytes.len() != 32 || signature_bytes.len() != 64 {
        return false;
    }
    if now_unix.abs_diff(timestamp_unix) > 300 {
        return false;
    }
    if derive_device_id(pubkey_bytes) != device_id.trim() {
        return false;
    }
    let msg = canonical_bind_device_message(account_id, device_id, timestamp_unix);
    verify_ed25519(pubkey_bytes, msg.as_bytes(), signature_bytes)
}

/// Canonical message signed by Viewer's Ed25519 key to bind a `qlink-bulk/2` connection
/// to an authorized active primary interactive session (`M3`).
pub fn canonical_bind_bulk_message(primary_session_id: &str, nonce: &[u8]) -> Vec<u8> {
    let mut msg = Vec::with_capacity(24 + primary_session_id.len() + nonce.len());
    msg.extend_from_slice(b"QLINK-BIND-BULK-V2\n");
    msg.extend_from_slice(primary_session_id.as_bytes());
    msg.push(b'\n');
    msg.extend_from_slice(nonce);
    msg
}

pub fn verify_bind_bulk_signature(
    viewer_pubkey: &[u8],
    primary_session_id: &str,
    nonce: &[u8],
    signature: &[u8],
) -> bool {
    if primary_session_id.is_empty() || nonce.len() < 16 {
        return false;
    }
    let msg = canonical_bind_bulk_message(primary_session_id, nonce);
    verify_ed25519(viewer_pubkey, &msg, signature)
}

/// Canonical signing payload for offline-root-signed v2.0 update manifests.
pub fn canonical_update_manifest_message(
    version: &str,
    file_name: &str,
    sha256_hex: &str,
    min_version: &str,
) -> String {
    format!(
        "QLINK-UPDATE-V2\n{}\n{}\n{}\n{}",
        version.trim(),
        file_name.trim(),
        sha256_hex.trim().to_ascii_lowercase(),
        min_version.trim(),
    )
}

/// Verifies an offline Ed25519 root signature over a release update manifest before executing
/// any installer binary (prevents compromised update server or DNS MITM -> RCE).
pub fn verify_signed_update_manifest(
    version: &str,
    file_name: &str,
    actual_sha256_hex: &str,
    min_version: &str,
    signature_hex: &str,
    root_pubkey_32: &[u8; 32],
) -> bool {
    let sha = actual_sha256_hex.trim();
    if sha.len() != 64 || !sha.bytes().all(|b| b.is_ascii_hexdigit()) {
        return false;
    }
    let Ok(sig_bytes) = hex::decode(signature_hex.trim()) else {
        return false;
    };
    let msg = canonical_update_manifest_message(version, file_name, sha, min_version);
    verify_ed25519(root_pubkey_32, msg.as_bytes(), &sig_bytes)
}

/// Extract exactly the structurally parsed X.509 SubjectPublicKeyInfo. A matching
/// byte pattern in a subject, issuer, extension, signature or trailing content is
/// not the certificate's public key. RFC 8410 Ed25519 has absent parameters and
/// exactly 32 bytes in an octet-aligned BIT STRING.
pub fn extract_ed25519_pubkey_from_cert(cert_der: &[u8]) -> Option<[u8; 32]> {
    const SPKI_HEADER: [u8; 12] = [
        0x30, 0x2a, 0x30, 0x05, 0x06, 0x03, 0x2b, 0x65, 0x70, 0x03, 0x21, 0x00,
    ];
    let der = CertificateDer::from(cert_der);
    let parsed = rustls::server::ParsedCertificate::try_from(&der).ok()?;
    let spki = parsed.subject_public_key_info();
    let raw = spki.as_ref().strip_prefix(&SPKI_HEADER)?;
    raw.try_into().ok()
}

/// Extracts the 32-byte raw Ed25519 public key from a connected QUIC peer's TLS certificate.
pub fn extract_peer_ed25519_pubkey(conn: &quinn::Connection) -> Option<[u8; 32]> {
    let any = conn.peer_identity()?;
    let certs = any.downcast_ref::<Vec<CertificateDer<'static>>>()?;
    let first = certs.first()?;
    extract_ed25519_pubkey_from_cert(first.as_ref())
}

#[derive(Debug)]
struct PinnedEd25519Verifier {
    expected_pubkey: Option<[u8; 32]>,
    provider: Arc<rustls::crypto::CryptoProvider>,
}

impl PinnedEd25519Verifier {
    fn check_cert(&self, cert: &CertificateDer<'_>) -> Result<(), TlsError> {
        let Some(actual) = extract_ed25519_pubkey_from_cert(cert.as_ref()) else {
            return Err(TlsError::InvalidCertificate(
                rustls::CertificateError::BadEncoding,
            ));
        };
        if let Some(expected) = self.expected_pubkey {
            if actual != expected {
                return Err(TlsError::InvalidCertificate(
                    rustls::CertificateError::ApplicationVerificationFailure,
                ));
            }
        }
        Ok(())
    }
}

impl ServerCertVerifier for PinnedEd25519Verifier {
    fn verify_server_cert(
        &self,
        end_entity: &CertificateDer<'_>,
        _intermediates: &[CertificateDer<'_>],
        _server_name: &ServerName<'_>,
        _ocsp_response: &[u8],
        _now: UnixTime,
    ) -> Result<ServerCertVerified, TlsError> {
        self.check_cert(end_entity)?;
        Ok(ServerCertVerified::assertion())
    }

    fn verify_tls12_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, TlsError> {
        rustls::crypto::verify_tls12_signature(
            message,
            cert,
            dss,
            &self.provider.signature_verification_algorithms,
        )
    }

    fn verify_tls13_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, TlsError> {
        rustls::crypto::verify_tls13_signature(
            message,
            cert,
            dss,
            &self.provider.signature_verification_algorithms,
        )
    }

    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        vec![SignatureScheme::ED25519]
    }
}

impl ClientCertVerifier for PinnedEd25519Verifier {
    fn root_hint_subjects(&self) -> &[DistinguishedName] {
        &[]
    }

    fn verify_client_cert(
        &self,
        end_entity: &CertificateDer<'_>,
        _intermediates: &[CertificateDer<'_>],
        _now: UnixTime,
    ) -> Result<ClientCertVerified, TlsError> {
        self.check_cert(end_entity)?;
        Ok(ClientCertVerified::assertion())
    }

    fn verify_tls12_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, TlsError> {
        rustls::crypto::verify_tls12_signature(
            message,
            cert,
            dss,
            &self.provider.signature_verification_algorithms,
        )
    }

    fn verify_tls13_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, TlsError> {
        rustls::crypto::verify_tls13_signature(
            message,
            cert,
            dss,
            &self.provider.signature_verification_algorithms,
        )
    }

    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        vec![SignatureScheme::ED25519]
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cert_embeds_exact_permanent_ed25519_pubkey() {
        let id = DeviceIdentity::generate();
        let (cert, _) = id.build_tls_cert_and_key().unwrap();
        let extracted = extract_ed25519_pubkey_from_cert(cert.as_ref()).unwrap();
        assert_eq!(extracted, id.public_key_bytes());
        assert!(id.device_id.starts_with("QL-"));
    }

    #[test]
    fn pinned_ed25519_uses_real_spki_not_matching_issuer_bytes() {
        // A valid, different private key signs a valid certificate; an issuer name
        // embeds a decoy SPKI-shaped byte string before the true SPKI.
        const HEADER: [u8; 12] = [
            0x30, 0x2a, 0x30, 0x05, 0x06, 0x03, 0x2b, 0x65, 0x70, 0x03, 0x21, 0x00,
        ];
        let decoy = [0x41; 32];
        let mut decoy_der = HEADER.to_vec();
        decoy_der.extend_from_slice(&decoy);
        let key = KeyPair::generate_for(&PKCS_ED25519).unwrap();
        let actual: [u8; 32] = key.public_key_raw().try_into().unwrap();
        assert_ne!(actual, decoy);
        let mut params = CertificateParams::new(vec!["qlink.local".into()]).unwrap();
        params.distinguished_name.push(
            rcgen::DnType::CommonName, String::from_utf8(decoy_der).unwrap(),
        );
        let cert = params.self_signed(&key).unwrap();
        let der = cert.der();
        let first = der.as_ref().windows(HEADER.len()).position(|w| w == HEADER).unwrap();
        assert_eq!(&der.as_ref()[first+HEADER.len()..first+HEADER.len()+32], &decoy,
            "old byte scan would have accepted the decoy");
        assert_eq!(extract_ed25519_pubkey_from_cert(der.as_ref()), Some(actual));
        let provider = Arc::new(rustls::crypto::ring::default_provider());
        let wrong = PinnedEd25519Verifier { expected_pubkey: Some(decoy), provider: provider.clone() };
        let right = PinnedEd25519Verifier { expected_pubkey: Some(actual), provider };
        assert!(wrong.check_cert(der).is_err());
        assert!(right.check_cert(der).is_ok());
        assert_eq!(extract_ed25519_pubkey_from_cert(&[0x30, 0x01, 0x00]), None);
    }

    #[tokio::test]
    async fn alpn_selects_file_tools_only_when_client_offers_it() {
        use std::time::Duration;

        tokio::time::timeout(Duration::from_secs(15), async {
            let host = DeviceIdentity::generate();
            let viewer = DeviceIdentity::generate();

            let server_cfg = host
                .quic_server_config(Some(viewer.public_key_bytes()))
                .unwrap();
            let server = quinn::Endpoint::server(server_cfg, "127.0.0.1:0".parse().unwrap())
                .unwrap();
            let server_addr = server.local_addr().unwrap();
            let client = quinn::Endpoint::client("127.0.0.1:0".parse().unwrap()).unwrap();

            // 1. File-transfer worker: offers [qlink-file/1, qlink/1] -> Host must pick the
            //    dedicated tools ALPN so it can skip capture and coexist with a controller.
            let tools_cfg = viewer
                .quic_client_config_with_mtu_and_alpn(
                    Some(host.public_key_bytes()),
                    1200,
                    &[ALPN_QLINK_FILE, ALPN_QLINK],
                )
                .unwrap();
            let connecting = client
                .connect_with(tools_cfg, server_addr, "qlink.local")
                .unwrap();
            let (tools_res, server_res) =
                tokio::time::timeout(Duration::from_secs(5), async {
                    tokio::join!(
                        async { connecting.await.map_err(|e| e.to_string()) },
                        async {
                            match server.accept().await {
                                Some(incoming) => incoming.await.map_err(|e| e.to_string()),
                                None => Err("server endpoint closed".to_string()),
                            }
                        }
                    )
                })
                .await
                .expect("tools ALPN handshake timed out");
            let tools_conn = tools_res.expect("tools client handshake failed");
            let server_side = server_res.expect("server handshake failed");

            assert_eq!(
                negotiated_alpn(&tools_conn).as_deref(),
                Some(ALPN_QLINK_FILE),
                "tools client must negotiate qlink-file/1"
            );
            assert!(
                is_file_tools_connection(&server_side),
                "host must detect the file-tools ALPN"
            );

            // 2. A regular viewer offers only qlink/1 -> the same dual-ALPN Host must still
            //    negotiate the classic protocol (backward compatibility).
            let normal_cfg = viewer
                .quic_client_config_with_mtu(Some(host.public_key_bytes()), 1200)
                .unwrap();
            let normal_connecting = client
                .connect_with(normal_cfg, server_addr, "qlink.local")
                .unwrap();
            let (normal_res, normal_server_res) =
                tokio::time::timeout(Duration::from_secs(5), async {
                    tokio::join!(
                        async { normal_connecting.await.map_err(|e| e.to_string()) },
                        async {
                            match server.accept().await {
                                Some(incoming) => incoming.await.map_err(|e| e.to_string()),
                                None => Err("server endpoint closed".to_string()),
                            }
                        }
                    )
                })
                .await
                .expect("normal ALPN handshake timed out");
            let normal_conn = normal_res.expect("normal client handshake failed");
            let normal_server_side = normal_server_res.expect("normal server handshake failed");

            assert_eq!(
                negotiated_alpn(&normal_conn).as_deref(),
                Some(ALPN_QLINK_V2),
                "regular v2 viewer must negotiate qlink/2"
            );
            assert!(
                !is_file_tools_connection(&normal_server_side),
                "normal sessions must not be treated as file-tools"
            );
            assert!(!is_bulk_v2_connection(&normal_server_side));

            // Bulk v2 connection negotiates `qlink-bulk/2` with isolated Cubic congestion domain
            let bulk_cfg = viewer
                .quic_bulk_client_config_with_mtu(Some(host.public_key_bytes()), 1200)
                .unwrap();
            let (bulk_res, bulk_server_res) = tokio::join!(
                async {
                    client
                        .connect_with(bulk_cfg, server_addr, "qlink.local")
                        .unwrap()
                        .await
                        .map_err(|e| e.to_string())
                },
                async {
                    match server.accept().await {
                        Some(incoming) => incoming.await.map_err(|e| e.to_string()),
                        None => Err("server endpoint closed".to_string()),
                    }
                }
            );
            let bulk_conn = bulk_res.expect("bulk v2 client handshake failed");
            let bulk_server_side = bulk_server_res.expect("bulk v2 server handshake failed");
            assert_eq!(
                negotiated_alpn(&bulk_conn).as_deref(),
                Some(ALPN_QLINK_BULK_V2)
            );
            assert!(is_bulk_v2_connection(&bulk_server_side));
            assert!(is_file_tools_connection(&bulk_server_side));

            // Verify Ed25519 BindBulk signature
            let nonce = [0x42u8; 16];
            let bind_msg = canonical_bind_bulk_message("sess-123", &nonce);
            let bind_sig = viewer.sign(&bind_msg);
            assert!(verify_bind_bulk_signature(
                &viewer.public_key_bytes(),
                "sess-123",
                &nonce,
                &bind_sig
            ));
            assert!(!verify_bind_bulk_signature(
                &viewer.public_key_bytes(),
                "sess-999",
                &nonce,
                &bind_sig
            ));

            server.close(0u32.into(), b"done");
            client.close(0u32.into(), b"done");
        })
        .await
        .expect("ALPN negotiation test timed out");
    }

    #[test]
    fn signed_update_manifest_rejects_tampering() {
        let root = DeviceIdentity::generate();
        let pk = root.public_key_bytes();
        let sha = "a".repeat(64);
        let msg = canonical_update_manifest_message("2.0.0", "Qlink_2.0.0_x64-setup.exe", &sha, "2.0.0");
        let sig_hex = hex::encode(root.sign(msg.as_bytes()));
        assert!(verify_signed_update_manifest(
            "2.0.0",
            "Qlink_2.0.0_x64-setup.exe",
            &sha,
            "2.0.0",
            &sig_hex,
            &pk
        ));
        // Tampered hash or version MUST fail
        let bad_sha = "b".repeat(64);
        assert!(!verify_signed_update_manifest(
            "2.0.0",
            "Qlink_2.0.0_x64-setup.exe",
            &bad_sha,
            "2.0.0",
            &sig_hex,
            &pk
        ));
        assert!(!verify_signed_update_manifest(
            "2.0.1",
            "Qlink_2.0.0_x64-setup.exe",
            &sha,
            "2.0.0",
            &sig_hex,
            &pk
        ));
    }

    struct DisableAdaptiveAckGuard {
        prev: Option<std::ffi::OsString>,
    }

    impl DisableAdaptiveAckGuard {
        fn set(val: Option<&str>) -> Self {
            let prev = std::env::var_os("QLINK_DISABLE_ADAPTIVE_ACK");
            match val {
                Some(v) => unsafe { std::env::set_var("QLINK_DISABLE_ADAPTIVE_ACK", v) },
                None => unsafe { std::env::remove_var("QLINK_DISABLE_ADAPTIVE_ACK") },
            }
            Self { prev }
        }
    }

    impl Drop for DisableAdaptiveAckGuard {
        fn drop(&mut self) {
            match self.prev.take() {
                Some(v) => unsafe { std::env::set_var("QLINK_DISABLE_ADAPTIVE_ACK", v) },
                None => unsafe { std::env::remove_var("QLINK_DISABLE_ADAPTIVE_ACK") },
            }
        }
    }

    #[test]
    fn ack_frequency_profiles_and_realtime_kill_switch() {
        let _lock = crate::ENV_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let _clean = DisableAdaptiveAckGuard::set(None);

        let lan = ack_frequency_params(AckPathProfile::WiredFullDuplexLan);
        assert!((4..=6).contains(&lan.ack_eliciting_threshold));
        assert_eq!(lan.max_ack_delay, std::time::Duration::from_millis(2));
        assert_eq!(lan.reordering_threshold, 2);
        let lan_cfg = build_ack_frequency_config(AckPathProfile::WiredFullDuplexLan);
        let lan_dbg = format!("{lan_cfg:?}");
        assert!(lan_dbg.contains("5") && lan_dbg.contains("2ms"), "unexpected lan debug: {lan_dbg}");

        let direct = ack_frequency_params(AckPathProfile::DirectLowLatency);
        assert_eq!(direct.ack_eliciting_threshold, 5);
        assert_eq!(direct.max_ack_delay, std::time::Duration::from_millis(3));
        assert_eq!(direct.reordering_threshold, 2);

        let wireless = ack_frequency_params(AckPathProfile::HalfDuplexWirelessOrCellular);
        assert!((6..=8).contains(&wireless.ack_eliciting_threshold));
        assert_eq!(wireless.max_ack_delay, std::time::Duration::from_millis(6));
        assert_eq!(wireless.reordering_threshold, 4);
        let wireless_cfg = build_ack_frequency_config(AckPathProfile::HalfDuplexWirelessOrCellular);
        let wireless_dbg = format!("{wireless_cfg:?}");
        assert!(
            wireless_dbg.contains("7") && wireless_dbg.contains("6ms"),
            "unexpected wireless debug: {wireless_dbg}"
        );

        // Real-time kill-switch without OnceLock caching: enabling falls back to 10 / 5ms.
        for on_val in ["1", "true", "ON"] {
            let _g = DisableAdaptiveAckGuard::set(Some(on_val));
            for p in [
                AckPathProfile::WiredFullDuplexLan,
                AckPathProfile::DirectLowLatency,
                AckPathProfile::HalfDuplexWirelessOrCellular,
            ] {
                let fallback = ack_frequency_params(p);
                assert_eq!(fallback.ack_eliciting_threshold, 10);
                assert_eq!(fallback.max_ack_delay, std::time::Duration::from_millis(5));
                let cfg_dbg = format!("{:?}", build_ack_frequency_config(p));
                assert!(cfg_dbg.contains("10") && cfg_dbg.contains("5ms"), "fallback debug: {cfg_dbg}");
            }
        }

        // Clearing immediately restores adaptive profiles in the same process.
        unsafe { std::env::remove_var("QLINK_DISABLE_ADAPTIVE_ACK") };
        assert_eq!(
            ack_frequency_params(AckPathProfile::WiredFullDuplexLan).ack_eliciting_threshold,
            5
        );
        assert_eq!(
            ack_frequency_params(AckPathProfile::HalfDuplexWirelessOrCellular).ack_eliciting_threshold,
            7
        );
    }

    #[test]
    fn infer_ack_path_profile_covers_wired_direct_and_wireless_paths() {
        assert_eq!(
            infer_ack_path_profile(true, false, false, false),
            AckPathProfile::WiredFullDuplexLan
        );
        assert_eq!(
            infer_ack_path_profile(false, false, false, false),
            AckPathProfile::DirectLowLatency
        );
        assert_eq!(
            infer_ack_path_profile(true, false, false, true),
            AckPathProfile::HalfDuplexWirelessOrCellular
        );
        assert_eq!(
            infer_ack_path_profile(false, true, false, false),
            AckPathProfile::HalfDuplexWirelessOrCellular
        );
        assert_eq!(
            infer_ack_path_profile(false, false, true, false),
            AckPathProfile::HalfDuplexWirelessOrCellular
        );
    }
}
