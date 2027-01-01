//! Fail-closed release authorization. The embedded release root (not a key
//! supplied by the downloader, environment at runtime, or the manifest) must
//! authorize the exact platform/channel/version artifact before any download.
//! The existing Ed25519 manifest format signs version, filename, digest and
//! minimum version. The byte count is checked independently and the canonical
//! filename and URL bind that signed tuple to the intended platform/channel.

use crate::identity::verify_signed_update_manifest;

pub const MANUAL_UPDATE: &str = "更新未通过可信发布校验，已保留当前版本和数据。请从 GitHub 官方 Releases 人工核验。";
pub const UPDATE_MANIFEST_URL: &str =
    "https://github.com/Bireo/Qlink/releases/latest/download/update-manifest.json";
pub const MIN_UPDATE_BYTES: u64 = 100_000;
pub const MAX_UPDATE_BYTES: u64 = 8 * 1024 * 1024 * 1024;
pub const DEFAULT_RELEASE_ROOT_PUBKEY: &str =
    "a31fe0610fffabdd5970c1721163ac68fbaaeac1ddde6485d0c33ddf0fb4fe13";

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ReleaseChannel { Prod, Dev }
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ReleasePlatform { Windows, Android, MacOS, IOS }

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct VerifiedUpdate {
    pub version: String,
    pub file_name: String,
    pub canonical_url: String,
    pub sha256: String,
    pub size: u64,
}

/// Only an authenticated build can provision this public trust anchor. A
/// process environment variable, a just-downloaded key, or an absent key
/// must never bootstrap authorization.
/// Trims `QLINK_UPDATE_ROOT_PUBKEY` if set at compile time, falling back to
/// `DEFAULT_RELEASE_ROOT_PUBKEY` on `None` or empty string, while preserving
/// non-empty malformed overrides so validation fails closed.
pub const fn embedded_release_root() -> Option<&'static str> {
    resolve_release_root_override(option_env!("QLINK_UPDATE_ROOT_PUBKEY"))
}

pub const fn resolve_release_root_override(raw: Option<&'static str>) -> Option<&'static str> {
    match raw {
        Some(v) => {
            let trimmed = v.trim_ascii();
            if trimmed.is_empty() {
                Some(DEFAULT_RELEASE_ROOT_PUBKEY)
            } else {
                Some(trimmed)
            }
        }
        None => Some(DEFAULT_RELEASE_ROOT_PUBKEY),
    }
}

/// Strict supported Qlink versions: x.y.z, or x.y.z-dev[positive build].
/// No partial/overflow/noncanonical components or arbitrary prerelease labels.
fn version_order(input: &str) -> Option<((u32, u32, u32), u64, ReleaseChannel)> {
    let raw = input.trim();
    let raw = raw.strip_prefix('v').or_else(|| raw.strip_prefix('V')).unwrap_or(raw);
    let (core, pre) = match raw.split_once('-') {
        Some((core, pre)) => (core, Some(pre)),
        None => (raw, None),
    };
    fn number(s: &str) -> Option<u32> {
        if s.is_empty() || s.len() > 9 || (s.len() > 1 && s.starts_with('0')) || !s.bytes().all(|b| b.is_ascii_digit()) { return None; }
        s.parse().ok()
    }
    let mut fields = core.split('.');
    let triple = (number(fields.next()?)?, number(fields.next()?)?, number(fields.next()?)?);
    if fields.next().is_some() { return None; }
    let (rank, channel) = match pre {
        None => (u64::MAX, ReleaseChannel::Prod),
        Some("dev") => (0, ReleaseChannel::Dev),
        Some(pre) => {
            let n = number(pre.strip_prefix("dev")?)?;
            if n == 0 { return None; }
            (u64::from(n), ReleaseChannel::Dev)
        }
    };
    Some((triple, rank, channel))
}

pub fn expected_file_name(platform: ReleasePlatform, channel: ReleaseChannel, version: &str) -> String {
    let prefix = if channel == ReleaseChannel::Dev { "Qlink-Dev" } else { "Qlink" };
    match platform {
        ReleasePlatform::Windows => format!("{prefix}_{version}_x64-setup.exe"),
        ReleasePlatform::Android => format!("{prefix}-Android-{version}.apk"),
        ReleasePlatform::MacOS => format!("{prefix}-macOS-{version}.dmg"),
        ReleasePlatform::IOS => format!("{prefix}-iOS-{version}.ipa"),
    }
}

pub fn release_channel(version: &str) -> Option<ReleaseChannel> {
    version_order(version).map(|(_, _, channel)| channel)
}

/// Check publisher naming and source before presenting an update. Download and
/// launch still require the full signature, size, version and digest checks.
pub fn official_windows_asset(version: &str, file_name: &str, url: &str) -> bool {
    let Some(channel) = release_channel(version) else { return false; };
    let version = version.trim().trim_start_matches(['v', 'V']);
    let name = expected_file_name(ReleasePlatform::Windows, channel, version);
    file_name == name
        && (url == format!("https://github.com/Bireo/Qlink/releases/download/v{version}/{name}")
            || (channel == ReleaseChannel::Prod
                && url == format!("https://github.com/Bireo/Qlink/releases/latest/download/{name}")))
}

pub struct ReleaseProof<'a> {
    pub platform: ReleasePlatform,
    pub channel: ReleaseChannel,
    pub current_version: &'a str,
    pub manifest_version: &'a str,
    pub min_version: &'a str,
    pub file_name: &'a str,
    pub source_url: &'a str,
    pub sha256: &'a str,
    pub size: u64,
    pub signature_hex: &'a str,
    pub release_root_hex: Option<&'a str>,
}

fn hex_len(s: &str, n: usize) -> bool { s.len() == n && s.bytes().all(|b| b.is_ascii_hexdigit()) }

pub fn authorize_release(p: ReleaseProof<'_>) -> Result<VerifiedUpdate, String> {
    validate_release(p, true)
}

/// Read-only availability checks can authenticate an old/equal manifest, but
/// they must never use this result to authorize download or execution.
pub fn verify_release_metadata(p: ReleaseProof<'_>) -> Result<VerifiedUpdate, String> {
    validate_release(p, false)
}

fn validate_release(p: ReleaseProof<'_>, require_newer: bool) -> Result<VerifiedUpdate, String> {
    let reject = || MANUAL_UPDATE.to_string();
    let current = version_order(p.current_version).ok_or_else(reject)?;
    let target = version_order(p.manifest_version).ok_or_else(reject)?;
    let minimum = version_order(p.min_version).ok_or_else(reject)?;
    if current.2 != p.channel || target.2 != p.channel || (require_newer && (target.0, target.1) <= (current.0, current.1))
        || (current.0, current.1) < (minimum.0, minimum.1) || (target.0, target.1) < (minimum.0, minimum.1) {
        return Err(reject());
    }
    let version = p.manifest_version.trim().trim_start_matches(['v', 'V']);
    let name = expected_file_name(p.platform, p.channel, version);
    let canonical = format!("https://github.com/Bireo/Qlink/releases/download/v{version}/{name}");
    let latest = format!("https://github.com/Bireo/Qlink/releases/latest/download/{name}");
    if p.file_name != name || (p.source_url != canonical && !(p.channel == ReleaseChannel::Prod && p.source_url == latest))
        || !hex_len(p.sha256, 64) || !hex_len(p.signature_hex, 128)
        || !(MIN_UPDATE_BYTES..=MAX_UPDATE_BYTES).contains(&p.size) {
        return Err(reject());
    }
    let root = p.release_root_hex.filter(|s| hex_len(s, 64)).and_then(|s| hex::decode(s).ok())
        .and_then(|v| <[u8; 32]>::try_from(v).ok()).ok_or_else(reject)?;
    if !verify_signed_update_manifest(p.manifest_version, &name, p.sha256, p.min_version, p.signature_hex, &root) {
        return Err(reject());
    }
    Ok(VerifiedUpdate { version: version.to_owned(), file_name: name, canonical_url: canonical,
        sha256: p.sha256.to_ascii_lowercase(), size: p.size })
}

pub fn release_is_strictly_newer(current: &str, target: &str) -> bool {
    match (version_order(current), version_order(target)) {
        (Some(a), Some(b)) if a.2 == b.2 => (b.0, b.1) > (a.0, a.1),
        _ => false,
    }
}

pub fn check_release_bytes(proof: &VerifiedUpdate, size: u64, sha256: &str) -> Result<(), String> {
    if size != proof.size || !hex_len(sha256, 64) || !sha256.eq_ignore_ascii_case(&proof.sha256) {
        return Err(MANUAL_UPDATE.to_string());
    }
    Ok(())
}

/// Verify the downloaded or backed-up Windows executable before launch.
///
/// When `commercial-authenticode` is enabled, full OS `WinVerifyTrust` Authenticode
/// chain verification is enforced. When disabled (default for self-signed / unsigned
/// builds), we verify it is a regular non-reparse PE file (`MZ` magic + valid size bounds)
/// opened with `FILE_SHARE_READ` (`share_mode(1)`) to prevent TOCTOU swaps, relying on
/// the mandatory Ed25519 manifest signature + exact size + SHA-256 checks.
pub fn verify_signed_windows_image(path: &std::path::Path) -> Result<(), String> {
    #[cfg(windows)]
    {
        use std::io::Read;
        use std::os::windows::fs::{MetadataExt, OpenOptionsExt};
        const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x0400;

        let meta = std::fs::symlink_metadata(path).map_err(|_| MANUAL_UPDATE.to_string())?;
        if !meta.is_file() || (meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT) != 0 {
            return Err(MANUAL_UPDATE.to_string());
        }
        let mut file = std::fs::OpenOptions::new()
            .read(true)
            .share_mode(1)
            .open(path)
            .map_err(|_| MANUAL_UPDATE.to_string())?;
        let file_meta = file.metadata().map_err(|_| MANUAL_UPDATE.to_string())?;
        let size = file_meta.len();
        if !(MIN_UPDATE_BYTES..=MAX_UPDATE_BYTES).contains(&size) {
            return Err(MANUAL_UPDATE.to_string());
        }
        let mut magic = [0u8; 2];
        file.read_exact(&mut magic).map_err(|_| MANUAL_UPDATE.to_string())?;
        if &magic != b"MZ" {
            return Err(MANUAL_UPDATE.to_string());
        }

        #[cfg(feature = "commercial-authenticode")]
        {
            return verify_windows_authenticode(path);
        }
        #[cfg(not(feature = "commercial-authenticode"))]
        {
            return Ok(());
        }
    }
    #[cfg(not(windows))]
    {
        let _ = path;
        Err(MANUAL_UPDATE.to_string())
    }
}

#[cfg(all(windows, feature = "commercial-authenticode"))]
fn verify_windows_authenticode(path: &std::path::Path) -> Result<(), String> {
    use std::ffi::c_void;
    use std::os::windows::ffi::OsStrExt;

        #[repr(C)]
        struct Guid {
            data1: u32,
            data2: u16,
            data3: u16,
            data4: [u8; 8],
        }
        #[repr(C)]
        struct WinTrustFileInfo {
            cb_struct: u32,
            pcwsz_file_path: *const u16,
            h_file: *mut c_void,
            pg_known_subject: *mut Guid,
        }
        #[repr(C)]
        struct WinTrustData {
            cb_struct: u32,
            p_policy_callback_data: *mut c_void,
            p_sip_client_data: *mut c_void,
            dw_ui_choice: u32,
            fdw_revocation_checks: u32,
            dw_union_choice: u32,
            p_file: *mut WinTrustFileInfo,
            dw_state_action: u32,
            h_wvt_state_data: *mut c_void,
            pwsz_url_reference: *mut u16,
            dw_prov_flags: u32,
            dw_ui_context: u32,
            p_signature_settings: *mut c_void,
        }
        #[link(name = "wintrust")]
        extern "system" {
            fn WinVerifyTrust(
                hwnd: *mut c_void,
                pg_action_id: *mut Guid,
                p_wvt_data: *mut c_void,
            ) -> i32;
        }
        const WTD_UI_NONE: u32 = 2;
        const WTD_REVOKE_WHOLECHAIN: u32 = 1;
        const WTD_REVOCATION_CHECK_CHAIN_EXCLUDE_ROOT: u32 = 0x80;
        const WTD_CHOICE_FILE: u32 = 1;
        const WTD_STATEACTION_VERIFY: u32 = 1;
        const WTD_STATEACTION_CLOSE: u32 = 2;

        let mut wide: Vec<u16> = path.as_os_str().encode_wide().chain(Some(0)).collect();
        let mut file_info = WinTrustFileInfo {
            cb_struct: std::mem::size_of::<WinTrustFileInfo>() as u32,
            pcwsz_file_path: wide.as_mut_ptr(),
            h_file: std::ptr::null_mut(),
            pg_known_subject: std::ptr::null_mut(),
        };
        let mut action_guid = Guid {
            data1: 0x00AA_C56B,
            data2: 0xCD44,
            data3: 0x11D0,
            data4: [0x8C, 0xC2, 0x00, 0xC0, 0x4F, 0xC2, 0x95, 0xEE],
        };
        let mut wtd = WinTrustData {
            cb_struct: std::mem::size_of::<WinTrustData>() as u32,
            p_policy_callback_data: std::ptr::null_mut(),
            p_sip_client_data: std::ptr::null_mut(),
            dw_ui_choice: WTD_UI_NONE,
            fdw_revocation_checks: WTD_REVOKE_WHOLECHAIN,
            dw_union_choice: WTD_CHOICE_FILE,
            p_file: &mut file_info,
            dw_state_action: WTD_STATEACTION_VERIFY,
            h_wvt_state_data: std::ptr::null_mut(),
            pwsz_url_reference: std::ptr::null_mut(),
            dw_prov_flags: WTD_REVOCATION_CHECK_CHAIN_EXCLUDE_ROOT,
            dw_ui_context: 0,
            p_signature_settings: std::ptr::null_mut(),
        };
        let status = unsafe {
            let st = WinVerifyTrust(
                (-1isize) as *mut c_void,
                &mut action_guid,
                (&mut wtd as *mut WinTrustData).cast(),
            );
            wtd.dw_state_action = WTD_STATEACTION_CLOSE;
            let _ = WinVerifyTrust(
                (-1isize) as *mut c_void,
                &mut action_guid,
                (&mut wtd as *mut WinTrustData).cast(),
            );
            st
        };
        if status == 0 {
            return Ok(());
        }
        Err(format!(
            "安装包 Windows Authenticode 数字签名校验失败 (0x{:08X})，已拒绝执行",
            status as u32
        ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::identity::canonical_update_manifest_message;
    use ed25519_dalek::{Signer, SigningKey};

    fn signed_fixture() -> (String, String, String) {
        // Synthetic fixture only: never a production release key.
        let key = SigningKey::from_bytes(&[77;32]);
        let sha = "a".repeat(64);
        let msg = canonical_update_manifest_message("2.4.0", "Qlink_2.4.0_x64-setup.exe", &sha, "2.0.0");
        (hex::encode(key.verifying_key().to_bytes()), hex::encode(key.sign(msg.as_bytes()).to_bytes()), sha)
    }
    fn proof<'a>(root: &'a str, sig: &'a str, sha: &'a str) -> ReleaseProof<'a> {
        ReleaseProof { platform: ReleasePlatform::Windows, channel: ReleaseChannel::Prod,
            current_version:"2.3.2", manifest_version:"2.4.0", min_version:"2.0.0", file_name:"Qlink_2.4.0_x64-setup.exe",
            source_url:"https://github.com/Bireo/Qlink/releases/download/v2.4.0/Qlink_2.4.0_x64-setup.exe",
            sha256:sha, size:123456, signature_hex:sig, release_root_hex:Some(root) }
    }
    #[test]
    fn valid_signed_release_keeps_update_and_versioned_latest_compatibility() {
        let (root,sig,sha) = signed_fixture();
        let mut p=proof(&root,&sig,&sha);
        p.source_url="https://github.com/Bireo/Qlink/releases/latest/download/Qlink_2.4.0_x64-setup.exe";
        let verified=authorize_release(p).unwrap();
        assert_eq!(verified.canonical_url,"https://github.com/Bireo/Qlink/releases/download/v2.4.0/Qlink_2.4.0_x64-setup.exe");
        assert!(check_release_bytes(&verified,123456,&sha).is_ok());
        assert!(check_release_bytes(&verified,123455,&sha).is_err());
        assert!(check_release_bytes(&verified,123456,&"b".repeat(64)).is_err());
    }
    #[test]
    fn absent_or_malformed_root_hash_signature_size_fail_closed() {
        let (root,sig,sha)=signed_fixture();
        let mut p=proof(&root,&sig,&sha); p.release_root_hex=None; assert!(authorize_release(p).is_err());
        let mut p=proof(&root,&sig,&sha); p.release_root_hex=Some("untrusted"); assert!(authorize_release(p).is_err());
        let mut p=proof(&root,&sig,&sha); p.sha256=""; assert!(authorize_release(p).is_err());
        let mut p=proof(&root,&sig,&sha); p.signature_hex=""; assert!(authorize_release(p).is_err());
        let mut p=proof(&root,&sig,&sha); p.size=0; assert!(authorize_release(p).is_err());
        let mut p=proof(&root,&sig,&sha); p.size=MAX_UPDATE_BYTES+1; assert!(authorize_release(p).is_err());
        let mut p=proof(&root,&sig,&sha); let wrong="b".repeat(64); p.release_root_hex=Some(&wrong); assert!(authorize_release(p).is_err());
        let mut p=proof(&root,&sig,&sha); p.sha256=&wrong; assert!(authorize_release(p).is_err());
    }
    #[test]
    fn source_channel_platform_target_and_minimum_are_bound() {
        let (root,sig,sha)=signed_fixture();
        let mut p=proof(&root,&sig,&sha); p.current_version="2.4.0"; assert!(authorize_release(p).is_err());
        let mut p=proof(&root,&sig,&sha); p.current_version="2.5.0"; assert!(authorize_release(p).is_err());
        let mut p=proof(&root,&sig,&sha); p.current_version="2.3.2-dev"; assert!(authorize_release(p).is_err());
        let mut p=proof(&root,&sig,&sha); p.platform=ReleasePlatform::Android; assert!(authorize_release(p).is_err());
        let mut p=proof(&root,&sig,&sha); p.min_version="2.4.0"; assert!(authorize_release(p).is_err());
        let mut p=proof(&root,&sig,&sha); p.manifest_version="2.4.0-unknown"; assert!(authorize_release(p).is_err());
        let mut p=proof(&root,&sig,&sha); p.source_url="https://github.com/Other/Qlink/releases/download/v2.4.0/Qlink_2.4.0_x64-setup.exe"; assert!(authorize_release(p).is_err());
        let mut p=proof(&root,&sig,&sha); p.source_url="https://github.com/Bireo/Qlink/releases/download/v2.3.2/Qlink_2.4.0_x64-setup.exe"; assert!(authorize_release(p).is_err());
        let mut p=proof(&root,&sig,&sha); p.file_name="Qlink_2.4.0_other.exe"; assert!(authorize_release(p).is_err());
    }
    #[test]
    fn authentic_metadata_is_not_authorization_and_dev_channel_still_updates() {
        let (root, sig, sha) = signed_fixture();
        let mut read_only = proof(&root, &sig, &sha);
        read_only.current_version = "2.4.0";
        assert!(verify_release_metadata(read_only).is_ok());
        let mut blocked = proof(&root, &sig, &sha);
        blocked.current_version = "2.4.0";
        assert!(authorize_release(blocked).is_err());
        let key = SigningKey::from_bytes(&[77;32]);
        let dev_msg = canonical_update_manifest_message("2.4.0-dev2", "Qlink-Dev_2.4.0-dev2_x64-setup.exe", &sha, "2.0.0");
        let dev_sig = hex::encode(key.sign(dev_msg.as_bytes()).to_bytes());
        let dev = authorize_release(ReleaseProof { platform: ReleasePlatform::Windows,
            channel: ReleaseChannel::Dev, current_version: "2.4.0-dev", manifest_version: "2.4.0-dev2",
            min_version: "2.0.0", file_name: "Qlink-Dev_2.4.0-dev2_x64-setup.exe",
            source_url: "https://github.com/Bireo/Qlink/releases/download/v2.4.0-dev2/Qlink-Dev_2.4.0-dev2_x64-setup.exe",
            sha256: &sha, size:123456, signature_hex:&dev_sig, release_root_hex:Some(&root) }).unwrap();
        assert_eq!(dev.version, "2.4.0-dev2");
    }

    #[test]
    fn embedded_release_root_trims_falls_back_on_empty_and_preserves_malformed() {
        let embedded = embedded_release_root().expect("default root must be embedded");
        assert!(hex_len(embedded, 64));
        assert_eq!(resolve_release_root_override(None), Some(DEFAULT_RELEASE_ROOT_PUBKEY));
        assert_eq!(resolve_release_root_override(Some("")), Some(DEFAULT_RELEASE_ROOT_PUBKEY));
        assert_eq!(resolve_release_root_override(Some("   \t\n")), Some(DEFAULT_RELEASE_ROOT_PUBKEY));
        let custom = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";
        assert_eq!(
            resolve_release_root_override(Some("  0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef  ")),
            Some(custom)
        );
        let malformed = resolve_release_root_override(Some("not-hex"));
        assert_eq!(malformed, Some("not-hex"));
        let (_root, sig, sha) = signed_fixture();
        let mut p = proof("not-hex", &sig, &sha);
        p.release_root_hex = malformed;
        assert!(authorize_release(p).is_err());
    }

    #[cfg(all(windows, not(feature = "commercial-authenticode")))]
    #[test]
    fn unsigned_pe_gate_validates_mz_size_and_regular_file() {
        let dir = std::env::temp_dir().join(format!("qlink-pe-gate-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();

        let good = dir.join("good.exe");
        let mut bytes = vec![0u8; MIN_UPDATE_BYTES as usize];
        bytes[..2].copy_from_slice(b"MZ");
        std::fs::write(&good, &bytes).unwrap();
        assert!(verify_signed_windows_image(&good).is_ok());

        let bad_magic = dir.join("bad_magic.exe");
        let mut bad_bytes = vec![0u8; MIN_UPDATE_BYTES as usize];
        bad_bytes[..2].copy_from_slice(b"PK");
        std::fs::write(&bad_magic, &bad_bytes).unwrap();
        assert!(verify_signed_windows_image(&bad_magic).is_err());

        let tiny = dir.join("tiny.exe");
        std::fs::write(&tiny, b"MZtiny").unwrap();
        assert!(verify_signed_windows_image(&tiny).is_err());

        assert!(verify_signed_windows_image(&dir).is_err());

        let _ = std::fs::remove_dir_all(&dir);
    }

}
