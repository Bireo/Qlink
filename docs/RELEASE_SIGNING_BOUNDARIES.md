# Qlink Release Signing Boundaries & Update Trust Architecture

> **Status**: Phase 2 (`integration/phase2-0101`)  
> **Scope**: Update trust chain, compile-time signing feature boundaries, verified Android APK fingerprint, and honest disclosure of unprovisioned commercial OS signing certificates.

---

## 1. Embedded Offline Ed25519 Release Root

All four Qlink clients pin the exact 32-byte Ed25519 release root public key at compile/package time (never read from runtime environment variables or untrusted manifest payloads):

- **Embedded Default Public Key (64-hex)**:  
  `a31fe0610fffabdd5970c1721163ac68fbaaeac1ddde6485d0c33ddf0fb4fe13`
- **Offline Private Key / Seed Storage**:  
  Stored strictly offline outside the repository worktree (`E:\qlink-cache\offline-keys\qlink-update-root.key`, excluded from git). Never committed, logged, or printed.
- **Management Utility**: `scripts/update-root-tool.py` (`keygen`, `sign-manifest`, `verify-manifest`, `self-test`).

### Client Embedding Matrix

| Platform | Mechanism | Compile-Time Override | Fail-Closed Behavior |
| :--- | :--- | :--- | :--- |
| Windows Desktop & Host (`qlink-net`) | `embedded_release_root()` in `crates/qlink-net/src/update_trust.rs` | Non-empty `QLINK_UPDATE_ROOT_PUBKEY` env (`option_env!`) | Trims override; falls back to embedded default only when `None`/empty; malformed override fails closed (`MANUAL_UPDATE`) |
| iOS (`Qlink`, `QlinkDev`) | `QlinkUpdateRootPublicKey` in `mobile/ios/project.yml`, `Info.plist`, `Info-Dev.plist`, `AppUpdater.swift` | `QLINK_UPDATE_ROOT_PUBKEY` Xcode build setting | Rejects missing/malformed root, unapproved URLs, size out of `100_000..=8GiB`, wrong channel, or invalid Ed25519 signature |
| macOS (`QlinkMac`) | `QlinkUpdateRootPublicKey` in `mobile/ios/project.yml`, `apps/macos/Info.plist`, `MacAppUpdater.swift` | `QLINK_UPDATE_ROOT_PUBKEY` Xcode build setting | Same `QLINK-UPDATE-V2` Ed25519 + official GitHub Releases + CDN redirect guard + SHA-256 verification |
| Android (`prod`, `dev`, `lab`) | `manifestPlaceholders["qlinkUpdateRootPubkey"]` in `mobile/android/app/build.gradle.kts`, `AndroidManifest.xml`, `AppUpdater.kt` | Non-empty `QLINK_UPDATE_ROOT_PUBKEY` env at Gradle build | Verifies Ed25519 manifest signature, byte count, SHA-256, package name, versionName/code, and APK signing cert lineage |

### Canonical Signed Manifest Payload

Each platform artifact entry is individually signed with Ed25519 over:

```text
QLINK-UPDATE-V2
{version}
{expected_file_name}
{sha256_lowercase_hex}
{min_version}
```

Downloads are restricted to `https://github.com/Bireo/Qlink/releases/...` (and direct release CDN redirects from `github.com`), verified for exact byte count and SHA-256 before committing, and protected against TOCTOU swaps on Windows via `share_mode(0)` download staging and `share_mode(1)` verification holds.

---

## 2. Windows Authenticode Compile-Time Boundary (`commercial-authenticode`)

- **Feature Flag**: `commercial-authenticode` (default **OFF**) declared in `crates/qlink-net/Cargo.toml` and forwarded by `crates/qlink-host-win/Cargo.toml` and `apps/desktop/src-tauri/Cargo.toml`.
- **When `commercial-authenticode` is OFF (default)**:
  - `qlink_net::update_trust::verify_signed_windows_image` rejects reparse points/symlinks and non-regular files, opens with `share_mode(1)`, and validates `MZ` magic + valid size bounds (`MIN_UPDATE_BYTES..=MAX_UPDATE_BYTES`), relying on mandatory Ed25519 manifest signature + exact size + SHA-256 verification.
  - Desktop A/B rollback (`apps/desktop/src-tauri/src/lib.rs`) uses a DACL-hardened user-local `%LOCALAPPDATA%\<APP_DIR_NAME>\updates` directory (no `%TEMP%` fallback; rejects reparse points/symlinks; fails closed if `LOCALAPPDATA` cannot resolve) and verifies `backup_sha256` + `target_sha256` before and after staging replacement, without failing on missing Authenticode certs.
- **When `commercial-authenticode` is ON**:
  - `verify_signed_windows_image` additionally enforces full Win32 `WinVerifyTrust` Authenticode chain verification.
  - Desktop rollback additionally enforces `verify_rollback_publisher` and PowerShell `Get-AuthenticodeSignature` matching the running binary's signer certificate.
- **Remote Host Update Staging (`crates/qlink-host-win/src/remote_update.rs`)**:
  - Removed shared `%TEMP%\qlink-updates` staging; now uses DACL-hardened non-reparse `%ProgramData%\Qlink\updates` (SYSTEM/elevated) or `%LOCALAPPDATA%\Qlink\updates` (user-writable).
  - Enforces WinHTTP read timeouts + 30s stream stall timeout (`update_http.rs`), clears `UPDATE_IN_PROGRESS` via RAII guard on failure or `up_to_date`, records failures to `last-update-result.json`, and keeps Host alive if the detached updater fails or exits non-zero.

---

## 3. Verified Android Release APK Fingerprint

Inspected artifact (read-only): `E:\Qlink-2.1.0\dist-release\2.3.2\Qlink-Android-2.3.2.apk`

- **APK Signature Scheme v2 (`0x7109871a`)**: Present (`1` signer)
- **v1 JAR Signing (`META-INF/*.RSA/*.DSA/*.EC/*.SF`)**: Absent
- **APK Signature Scheme v3**: Absent
- **Signer #1 Certificate SHA-256**: `e933ee99a2953ca7147f5712188667f5e3abfd5a3b0538287ff606648da24b9a`
- **Signer #1 Certificate SHA-1**: `0285fb38d1497b1a941774bc59c7541fd4a475d6`

Production Android release builds (`assembleProdRelease` / `bundleProdRelease`) fail closed in `mobile/android/app/build.gradle.kts` unless `QLINK_ANDROID_KEYSTORE_PATH` and `QLINK_ANDROID_KEYSTORE_PASSWORD` are supplied, and `scripts/verify-android-release-signature.py` pins the production SHA-256 certificate digest and requires v2/v3 signing.

---

## 4. Honest Disclosure: Unprovisioned Commercial OS Signing

The following OS-level commercial trust credentials are **not provisioned** in the current build/release pipeline and must be documented honestly without claiming OS-vendor endorsement:

1. **Windows Authenticode Code Signing Certificate (OV/EV)**: Not provisioned. Windows executables and installers are verified by Qlink's embedded Ed25519 release root and SHA-256 checks, but are not Authenticode-signed; Windows SmartScreen prompts remain until a commercial certificate is acquired and built with `--features commercial-authenticode`.
2. **Windows Virtual Display Driver (VDD) WHQL / Microsoft Hardware Dev Center Attestation Signing**: Not provisioned. `qlink-super-display` relies on local/test-signing workflows (`scripts/build-vdd-driver.ps1`, `scripts/install-vdd-driver.ps1`) rather than Microsoft WHQL production signing.
3. **Apple Developer ID Application / Installer & Notarization (macOS)**: Not provisioned for public Gatekeeper-bypassed `.dmg` distribution (`ENABLE_HARDENED_RUNTIME: NO` in `mobile/ios/project.yml`). Downloaded `.dmg` artifacts are verified by Qlink's Ed25519 + SHA-256 updater gate, while OS Gatekeeper notarization requires a paid Apple Developer ID certificate and `notarytool` stapling.
4. **Apple App Store / Enterprise Distribution Profile (iOS)**: Public distribution uses unsigned/sideload `.ipa` (AltStore / SideStore) built with Xcode 26+ (`macos-26` / `iphoneos26+` SDK preserving native `.glassEffect`).
