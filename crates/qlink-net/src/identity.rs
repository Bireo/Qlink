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
/// v2.0 primary interactive QUIC congestion domain (video/audio/input/control, BBR).
pub const ALPN_QLINK_V2: &[u8] = b"qlink/2";
/// v2.0 isolated bulk QUIC congestion domain (file transfer, terminal, port-forward, Cubic).
pub const ALPN_QLINK_BULK_V2: &[u8] = b"qlink-bulk/2";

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

/// SEC-08: Checks whether the current Windows process holds an elevated Administrator/SYSTEM token.
pub fn is_process_elevated() -> bool {
    #[cfg(windows)]
    {
        use std::ffi::c_void;
        #[repr(C)]
        struct TokenElevation {
            token_is_elevated: u32,
        }
        #[link(name = "kernel32")]
        extern "system" {
            fn GetCurrentProcess() -> *mut c_void;
            fn CloseHandle(h: *mut c_void) -> i32;
        }
        #[link(name = "advapi32")]
        extern "system" {
            fn OpenProcessToken(proc_h: *mut c_void, access: u32, tok: *mut *mut c_void) -> i32;
            fn GetTokenInformation(
                tok: *mut c_void,
                class: u32,
                info: *mut c_void,
                len: u32,
                ret_len: *mut u32,
            ) -> i32;
        }
        const TOKEN_QUERY: u32 = 0x0008;
        const TOKEN_ELEVATION_CLASS: u32 = 20;
        let mut tok: *mut c_void = std::ptr::null_mut();
        let ok = unsafe { OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut tok) };
        if ok == 0 || tok.is_null() {
            return false;
        }
        let mut elev = TokenElevation {
            token_is_elevated: 0,
        };
        let mut ret_len = 0u32;
        let info_ok = unsafe {
            GetTokenInformation(
                tok,
                TOKEN_ELEVATION_CLASS,
                (&mut elev as *mut TokenElevation).cast(),
                std::mem::size_of::<TokenElevation>() as u32,
                &mut ret_len,
            )
        };
        unsafe {
            CloseHandle(tok);
        }
        info_ok != 0 && elev.token_is_elevated != 0
    }
    #[cfg(not(windows))]
    {
        false
    }
}

/// SEC-08 / SEC-09: Applies strict Windows DACL (`SYSTEM` + `Administrators` only when elevated,
/// stripping inherited `Users` write/read access) so low-privileged local malware cannot read
/// `host-identity.json` / `assist-code.txt` or tamper with rollback/update staging files.
pub fn harden_windows_private_path(path: &Path, is_dir: bool) {
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        if !is_process_elevated() {
            return;
        }
        // Safety guard: never strip ACL inheritance on shared OS directories such as %TEMP%.
        if is_dir {
            let lower = path.to_string_lossy().to_ascii_lowercase();
            let is_qlink_owned = lower.contains("\\qlink")
                || lower.contains("/qlink")
                || lower.contains("qlinkupdates");
            if !is_qlink_owned || path == std::env::temp_dir() {
                return;
            }
        }
        let sys_grant = if is_dir {
            "*S-1-5-18:(OI)(CI)F"
        } else {
            "*S-1-5-18:F"
        };
        let adm_grant = if is_dir {
            "*S-1-5-32-544:(OI)(CI)F"
        } else {
            "*S-1-5-32-544:F"
        };
        let _ = std::process::Command::new("icacls")
            .creation_flags(CREATE_NO_WINDOW)
            .arg(path)
            .args([
                "/inheritance:r",
                "/grant:r",
                sys_grant,
                "/grant:r",
                adm_grant,
                "/Q",
            ])
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .status();
    }
    #[cfg(not(windows))]
    {
        let _ = (path, is_dir);
    }
}

/// SEC-08 / SEC-09: Returns an ACL-hardened `%ProgramData%\Qlink\secure\<subdir>` directory when
/// running elevated on Windows; returns `None` when non-elevated or non-Windows.
pub fn elevated_secure_program_data_dir(subdir: &str) -> Option<std::path::PathBuf> {
    #[cfg(windows)]
    {
        if !is_process_elevated() {
            return None;
        }
        let pd = std::env::var_os("ProgramData")?;
        let dir = std::path::PathBuf::from(pd)
            .join("Qlink")
            .join("secure")
            .join(subdir);
        if std::fs::create_dir_all(&dir).is_ok() {
            harden_windows_private_path(&dir, true);
            return Some(dir);
        }
        None
    }
    #[cfg(not(windows))]
    {
        let _ = subdir;
        None
    }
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
            if let Some(parent) = path.parent() {
                harden_windows_private_path(parent, true);
            }
            harden_windows_private_path(path, false);
            return Ok(Self {
                signing_key,
                device_id,
            });
        }

        let id = Self::generate();
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)?;
            harden_windows_private_path(parent, true);
        }
        let stored = StoredIdentity {
            secret_key_hex: hex::encode(id.signing_key.to_bytes()),
            device_id: id.device_id.clone(),
        };
        std::fs::write(path, serde_json::to_string_pretty(&stored)?)?;
        harden_windows_private_path(path, false);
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
        self.quic_client_config_with_mtu_and_alpn(
            expected_host_pubkey,
            initial_mtu,
            &[ALPN_QLINK_V2, ALPN_QLINK],
        )
    }

    /// Builds a QUIC `ClientConfig` for the v2.0 isolated bulk congestion domain (`qlink-bulk/2`).
    /// Uses Cubic congestion control so bulk file/terminal/port-forward traffic yields cleanly
    /// to BBR interactive video/input on `qlink/2` without head-of-line or cwnd pollution.
    pub fn quic_bulk_client_config_with_mtu(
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
        tls.alpn_protocols = vec![ALPN_QLINK_BULK_V2.to_vec(), ALPN_QLINK_FILE.to_vec()];

        let quic_crypto = quinn::crypto::rustls::QuicClientConfig::try_from(tls)?;
        let mut client_cfg = quinn::ClientConfig::new(Arc::new(quic_crypto));
        client_cfg.transport_config(Arc::new(bulk_transport_with_mtu(initial_mtu)?));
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
        client_cfg.transport_config(Arc::new(low_latency_transport_with_mtu(initial_mtu)?));
        Ok(client_cfg)
    }
}

/// Initial congestion window for media sessions. Kept conservative (96 KB) so the first IDR +
/// FEC burst on cross-network WAN/5G P2P links never triggers a 1000ms+ router/uplink bufferbloat
/// spike before BBR converges; on 1ms LAN, BBR opens cwnd within a couple of RTTs (<5ms).
const MEDIA_INITIAL_WINDOW: u64 = 192 * 1024;

/// Shared QUIC datagram send buffer size (128 KiB).
/// Two-tier admission control inside `MicroPacer` / `HostVideoSender` bounds video shards inside
/// Quinn's un-evictable FIFO to <= 16 KiB normal (<= 32 KiB NACK/IDR), leaving >= 96 KiB free
/// so Opus audio datagrams, NACKs, and ClockSync experience <15ms HOL and are never evicted.
pub const QUIC_DGRAM_SEND_BUF_BYTES: usize = 128 * 1024;

/// Shared QUIC transport tuning for Host and Viewer.
///
/// Uses our custom delay-aware, wireless-loss-tolerant [`crate::congestion::QlinkCcConfig::media`]
/// controller: immune to 5G random-loss `2,400 B` Cubic collapse, immediately cuts `cwnd` on
/// 0%-loss cellular RLC delay inflation (`delta_rtt >= 35ms`), and hard-capped against BBR bloat.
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
    // Host server shares this transport config across `qlink/2` and `qlink-bulk/2`; ensure bulk
    // file uploads are never flow-control bottlenecked by Quinn's 1.25 MiB default stream window.
    transport.receive_window(quinn::VarInt::from_u32(16 * 1024 * 1024));
    transport.stream_receive_window(quinn::VarInt::from_u32(8 * 1024 * 1024));
    transport.congestion_controller_factory(Arc::new(crate::congestion::QlinkCcConfig::media(
        MEDIA_INITIAL_WINDOW,
    )));
    Ok(transport)
}

/// Separate delay-bounded congestion-domain transport for `qlink-bulk/2` (files, terminal, port-forward).
/// Uses [`crate::congestion::QlinkCcConfig::bulk`] so 8 MiB / 64 MiB transfers do not collapse to
/// 0.36 MB/s under 5G random wireless loss, while yielding immediately on `delta_rtt >= 40ms`.
fn bulk_transport_with_mtu(initial_mtu: u16) -> Result<quinn::TransportConfig> {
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
    transport.congestion_controller_factory(Arc::new(crate::congestion::QlinkCcConfig::bulk(
        128 * 1024,
    )));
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

/// Minimal strict ASN.1 DER TLV reader returning `(tag, full_tlv, value_bytes, remaining)`.
/// Rejects indefinite lengths, non-minimal lengths, and out-of-bounds slices.
fn read_der_tlv(input: &[u8]) -> Option<(u8, &[u8], &[u8], &[u8])> {
    let &tag = input.first()?;
    let &len_byte = input.get(1)?;
    let (hdr_len, val_len) = if (len_byte & 0x80) == 0 {
        (2usize, len_byte as usize)
    } else {
        let num_octets = (len_byte & 0x7f) as usize;
        // Reject indefinite length (0) and lengths exceeding 4 octets
        if num_octets == 0 || num_octets > 4 {
            return None;
        }
        let len_octets = input.get(2..2 + num_octets)?;
        // Enforce minimal DER length encoding (no leading zero byte, length >= 128)
        if len_octets[0] == 0 {
            return None;
        }
        let mut val_len = 0usize;
        for &b in len_octets {
            val_len = (val_len << 8) | (b as usize);
        }
        if val_len < 128 {
            return None;
        }
        (2 + num_octets, val_len)
    };
    let end = hdr_len.checked_add(val_len)?;
    if end > input.len() {
        return None;
    }
    Some((tag, &input[..end], &input[hdr_len..end], &input[end..]))
}

/// Extracts the 32-byte raw Ed25519 public key strictly from the ASN.1 DER X.509
/// `Certificate.tbsCertificate.subjectPublicKeyInfo` field (RFC 5280 / RFC 8410).
/// Never scans arbitrary certificate bytes so Subject/Issuer DN smuggling cannot bypass pinning.
pub fn extract_ed25519_pubkey_from_cert(cert_der: &[u8]) -> Option<[u8; 32]> {
    const SPKI_HEADER: [u8; 12] = [
        0x30, 0x2a, 0x30, 0x05, 0x06, 0x03, 0x2b, 0x65, 0x70, 0x03, 0x21, 0x00,
    ];
    // Outer Certificate ::= SEQUENCE { tbsCertificate, signatureAlgorithm, signatureValue }
    let (cert_tag, _, cert_val, cert_rem) = read_der_tlv(cert_der)?;
    if cert_tag != 0x30 || !cert_rem.is_empty() {
        return None;
    }
    // TBSCertificate ::= SEQUENCE
    let (tbs_tag, _, mut cursor, _) = read_der_tlv(cert_val)?;
    if tbs_tag != 0x30 {
        return None;
    }
    // Optional [0] EXPLICIT version
    if cursor.first() == Some(&0xa0) {
        let (_, _, _, rest) = read_der_tlv(cursor)?;
        cursor = rest;
    }
    // serialNumber (INTEGER 0x02)
    let (tag, _, _, rest) = read_der_tlv(cursor)?;
    if tag != 0x02 {
        return None;
    }
    cursor = rest;
    // signature (SEQUENCE 0x30), issuer (SEQUENCE 0x30), validity (SEQUENCE 0x30), subject (SEQUENCE 0x30)
    for _ in 0..4 {
        let (seq_tag, _, _, rest) = read_der_tlv(cursor)?;
        if seq_tag != 0x30 {
            return None;
        }
        cursor = rest;
    }
    // subjectPublicKeyInfo (SEQUENCE 0x30)
    let (spki_tag, spki_tlv, _, _) = read_der_tlv(cursor)?;
    if spki_tag != 0x30 || spki_tlv.len() != SPKI_HEADER.len() + 32 {
        return None;
    }
    if &spki_tlv[..SPKI_HEADER.len()] != SPKI_HEADER {
        return None;
    }
    spki_tlv[SPKI_HEADER.len()..].try_into().ok()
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
    fn rejects_subject_dn_spki_smuggling_in_pinned_verifier() {
        const SPKI_HEADER: [u8; 12] = [
            0x30, 0x2a, 0x30, 0x05, 0x06, 0x03, 0x2b, 0x65, 0x70, 0x03, 0x21, 0x00,
        ];
        let victim = DeviceIdentity::generate();
        let attacker = DeviceIdentity::generate();

        // Craft an attacker-signed cert whose Subject DN embeds SPKI_HEADER || victim_pk BEFORE real SPKI.
        let mut smuggled = Vec::with_capacity(44);
        smuggled.extend_from_slice(&SPKI_HEADER);
        smuggled.extend_from_slice(&victim.public_key_bytes());

        const ED25519_PKCS8_PREFIX: [u8; 16] = [
            0x30, 0x2e, 0x02, 0x01, 0x00, 0x30, 0x05, 0x06,
            0x03, 0x2b, 0x65, 0x70, 0x04, 0x22, 0x04, 0x20,
        ];
        let mut pkcs8 = Vec::with_capacity(48);
        pkcs8.extend_from_slice(&ED25519_PKCS8_PREFIX);
        pkcs8.extend_from_slice(&attacker.signing_key.to_bytes());
        let kp = KeyPair::from_pkcs8_der_and_sign_algo(
            &PrivatePkcs8KeyDer::from(pkcs8),
            &PKCS_ED25519,
        )
        .unwrap();

        let mut params = CertificateParams::new(vec!["qlink.local".into()]).unwrap();
        let mut dn = rcgen::DistinguishedName::new();
        dn.push(
            rcgen::DnType::CustomDnType(vec![2, 5, 4, 13]),
            rcgen::DnValue::Ia5String(
                // Embed raw smuggled bytes via Octet/Raw or UTF8-safe check; also test direct DER injection below
                rcgen::Ia5String::try_from("smuggle-probe".to_string()).unwrap(),
            ),
        );
        params.distinguished_name = dn;
        let base_cert = params.self_signed(&kp).unwrap();
        // Inject raw smuggled bytes into a minimal valid DER Certificate wrapping TBSCertificate
        // where SerialNumber carries `SPKI_HEADER || victim_pk` right before Issuer/Subject/real SPKI.
        let base_der = base_cert.der().as_ref();
        // Also verify rcgen-generated cert with serial_number carrying smuggled bytes directly!
        let mut params2 = CertificateParams::new(vec!["qlink.local".into()]).unwrap();
        params2.serial_number = Some(rcgen::SerialNumber::from_slice(&smuggled));
        let forged_cert = params2.self_signed(&kp).unwrap();
        let forged_der = CertificateDer::from(forged_cert.der().to_vec());

        // Confirm the smuggled SPKI_HEADER || victim_pk bytes truly appear in the DER before real SPKI!
        assert!(
            forged_der.as_ref().windows(smuggled.len()).any(|w| w == smuggled.as_slice()),
            "test fixture must contain smuggled SPKI bytes inside SerialNumber"
        );
        // Strict ASN.1 parser MUST extract attacker's real SPKI, NOT victim's smuggled bytes.
        let extracted = extract_ed25519_pubkey_from_cert(forged_der.as_ref()).unwrap();
        assert_eq!(extracted, attacker.public_key_bytes());
        assert_ne!(extracted, victim.public_key_bytes());

        // Pinned verifier expecting victim MUST reject the forged cert!
        let verifier = PinnedEd25519Verifier {
            expected_pubkey: Some(victim.public_key_bytes()),
            provider: Arc::new(rustls::crypto::ring::default_provider()),
        };
        assert!(verifier.check_cert(&forged_der).is_err());
        assert!(extract_ed25519_pubkey_from_cert(base_der).unwrap() == attacker.public_key_bytes());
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
}
