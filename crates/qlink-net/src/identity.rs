//! Permanent cryptographic device identity (Ed25519) & E2EE mutual-auth QUIC TLS configs.
//!
//! Device identity is completely decoupled from IP addresses:
//! `DeviceID = "QL-" + Base32(Blake3(Ed25519PubKey)[0..10])` -> e.g. `QL-ABCD-EFGH-IJKL-MNOP`.
//! Even if a session falls back to the Relay server, both peers verify each other's exact
//! Ed25519 public key inside the QUIC TLS 1.3 handshake, making MITM impossible.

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
        tls.alpn_protocols = vec![ALPN_QLINK.to_vec()];

        let quic_crypto = quinn::crypto::rustls::QuicServerConfig::try_from(tls)?;
        let mut server_cfg = quinn::ServerConfig::with_crypto(Arc::new(quic_crypto));
        server_cfg.transport_config(Arc::new(low_latency_transport_with_mtu(initial_mtu)?));
        Ok(server_cfg)
    }

    /// Builds a QUIC `ClientConfig` (Viewer side) pinning the exact Host Ed25519 public key.
    pub fn quic_client_config(&self, expected_host_pubkey: [u8; 32]) -> Result<quinn::ClientConfig> {
        self.quic_client_config_with_mtu(Some(expected_host_pubkey), 1200)
    }

    /// Builds a QUIC `ClientConfig` with optional pubkey pinning (None only for zero-Hub LAN assist-code auth)
    /// and explicit initial MTU (`1200..=1472`, unlocked when LAN DF-PMTU probe passes).
    pub fn quic_client_config_with_mtu(
        &self,
        expected_host_pubkey: Option<[u8; 32]>,
        initial_mtu: u16,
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
        tls.alpn_protocols = vec![ALPN_QLINK.to_vec()];

        let quic_crypto = quinn::crypto::rustls::QuicClientConfig::try_from(tls)?;
        let mut client_cfg = quinn::ClientConfig::new(Arc::new(quic_crypto));
        client_cfg.transport_config(Arc::new(low_latency_transport_with_mtu(initial_mtu)?));
        Ok(client_cfg)
    }
}

/// Initial congestion window for media sessions. Kept conservative (96 KB) so the first IDR +
/// FEC burst on cross-network WAN/5G P2P links never triggers a 1000ms+ router/uplink bufferbloat
/// spike before BBR converges; on 1ms LAN, BBR opens cwnd within a couple of RTTs (<5ms).
const MEDIA_INITIAL_WINDOW: u64 = 96 * 1024;

/// Shared QUIC datagram send buffer size. Exported so `HostVideoSender` computes exact queued
/// backlog (`QUIC_DGRAM_SEND_BUF_BYTES - conn.datagram_send_buffer_space()`) with zero drift,
/// while route-aware `backlog_limit()` + `keyframe_limit` strictly bound WAN/5G/Relay queuing!
pub const QUIC_DGRAM_SEND_BUF_BYTES: usize = 2 * 1024 * 1024;

/// Shared QUIC transport tuning for Host and Viewer.
///
/// Uses BBR instead of the default Cubic. Cubic halves its window on any loss and then
/// regrows it slowly, so on Wi-Fi a single lost packet makes datagrams queue in the
/// send buffer and latency climbs. BBR paces to the measured bottleneck bandwidth and
/// does not collapse its window on random (non-congestive) loss, which RS-FEC already covers.
fn low_latency_transport_with_mtu(initial_mtu: u16) -> Result<quinn::TransportConfig> {
    let mut transport = quinn::TransportConfig::default();
    // 30s idle timeout + 2.5s keepalive prevents spurious disconnects across aggressive
    // carrier CGNAT / Wi-Fi roaming / brief Windows sleep-resume jitter.
    transport.max_idle_timeout(Some(std::time::Duration::from_secs(30).try_into()?));
    transport.keep_alive_interval(Some(std::time::Duration::from_millis(2500)));
    // 45ms initial RTT prevents premature PTO retransmit storms during cross-network WAN/5G
    // P2P startup while immediately collapsing to real RTT on the first handshake ACK on LAN.
    transport.initial_rtt(std::time::Duration::from_millis(45));
    let mtu = initial_mtu.clamp(1200, 1472);
    transport.initial_mtu(mtu);
    transport.min_mtu(1200);
    // DF-PMTU is already verified externally via OS `IP_DONTFRAGMENT` probe (`pmtu::probe_lan_pmtu`);
    // keeping Quinn's internal DPLPMTUD disabled prevents spurious mid-stream MTU dips & probe jitter.
    transport.mtu_discovery_config(None);
    transport.datagram_receive_buffer_size(Some(4 * 1024 * 1024));
    transport.datagram_send_buffer_size(QUIC_DGRAM_SEND_BUF_BYTES);
    let mut bbr = quinn::congestion::BbrConfig::default();
    bbr.initial_window(MEDIA_INITIAL_WINDOW);
    transport.congestion_controller_factory(Arc::new(bbr));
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

/// Extracts the 32-byte raw Ed25519 public key from a DER X.509 certificate by finding the
/// RFC 8410 Ed25519 SubjectPublicKeyInfo header (`30 2a 30 05 06 03 2b 65 70 03 21 00` + 32 bytes).
pub fn extract_ed25519_pubkey_from_cert(cert_der: &[u8]) -> Option<[u8; 32]> {
    const SPKI_HEADER: [u8; 12] = [
        0x30, 0x2a, 0x30, 0x05, 0x06, 0x03, 0x2b, 0x65, 0x70, 0x03, 0x21, 0x00,
    ];
    let pos = cert_der
        .windows(SPKI_HEADER.len())
        .position(|w| w == SPKI_HEADER)?;
    let start = pos + SPKI_HEADER.len();
    let end = start + 32;
    cert_der.get(start..end)?.try_into().ok()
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
}
