# Qlink Security & Privacy Independent Audit Report

**Scope**: `E:\Qlink-Integration` (`integration/phase2-0101`, Issue #1 + cross-cutting security/privacy posture)  
**Assessment Basis**: Source-code inspection across Rust workspace crates (`qlink-proto`, `qlink-net`, `qlink-core`, `qlink-hub`, `qlink-tools`, `qlink-advanced`, `qlink-host-win`, `qlink-mobile-ffi`, `apps/desktop/src-tauri`), Cloudflare Workers edge hub (`deploy/cf-hub`), and desktop/mobile update trust modules; verified locally in Phase 2 Point 2 E-drive regression (`144/144` reviewed Rust test groups / `503/503` tests including `session_revocation_pop_e2e` `2/2`, `src-tauri` `24/24`, `apps/desktop` security `12/12`, `deploy/cf-hub` `10/10`, and `Compliance-Agents-DeadRules` 0 violations).  
**Verification Boundary**: Live production infrastructure (Aliyun ECS `8.156.41.13`, live Cloudflare Workers deployment, and Apple/Android app stores) was **not** mutated or probed during this audit. Android NDK/JVM and Apple Xcode 26 native builds remain gated on the single user-approved 4-platform cloud verification run and subsequent authorized real-device verification.

---

## Executive Summary

| Domain | Current Posture | Key Controls Verified in Code | Remaining Boundaries / Caveats |
| :--- | :--- | :--- | :--- |
| **1. Device Identity & E2EE QUIC** | **Strong** | Ed25519 identity keys; `QL-` Base32(BLAKE3) device IDs; SPKI-parsed TLS 1.3 mutual cert pinning (`PinnedEd25519Verifier`); relay blindness | Zero-Hub Direct LAN relies on BLAKE3-keyed assist-code MAC when Host pubkey is unknown ahead of time |
| **2. Hub Auth, 2FA, Rate Limits & `/ws` PoP** | **Strong (Hybrid Compat)** | Argon2id passwords + TOTP + recovery codes; `QLT1` HMAC-BLAKE3 tokens; `tower_governor` 4-tier limits; `/ws` `ConnectRequest` Ed25519 PoP + 5m window + bounded replay cache | `QLINK_REQUIRE_SIGNATURE` defaults to `false` (hybrid compat mode for `v2.3.2` mobile/legacy clients); flip to `true` after fleet upgrade |
| **3. Active Session Revocation** | **Hardened** | `ForceDisconnect` (tag 9) & `AllowControlSync` (tag 10) pushed from Hub to online Hosts; `ActiveViewerSessionRegistry::{evict_all, evict_viewer}`; `hub_control_revoked` latch; `control_leases` purge for both target & controller; `HostSessionHub` & `mobile_host` eviction wired | Direct-LAN `HostDirectLanListener` remains governed by local `assist_code` / Host policy rather than Hub latch (by design for offline LAN); real multi-device WAN revocation still requires live-device acceptance |
| **4. `cf-hub` Parity & Domain Hygiene** | **Hardened (Parity Achieved with Known Platform Diffs)** | Stale `typeflow.l.cd` removed; `/ws` self-control, 1-to-1 `device_controls`, anti-chaining, Ed25519 `ConnectRequest` PoP, `ForceDisconnect`/`AllowControlSync`, and `/api/account/sessions` DO SQLite parity added | `cf-hub` uses PBKDF2-SHA256 (100k iterations, WebCrypto) vs Rust `qlink-hub` Argon2id; `cf-hub` omits TOTP 2FA and uses WebSocket-based `/ws-relay` rather than UDP/MASQUE |
| **5. Runtime Sandboxing & Privacy Screen** | **Strong** | `FileRootBinding` capability handles with reparse/symlink blocking & `.qlink-part-*` reservation; `ClipboardDirection` + sensitive pattern hint; ConPTY bounded scrollback; `WDA_EXCLUDEFROMCAPTURE` + crash-safe HWND ownership | Desktop Host still runs in user session privilege when interactive; `CAP_CONTROL` / `CAP_VIEW` / `CAP_FILES` / `CAP_TERMINAL` enforcement depends on Host permission presets |
| **6. Update Trust & Telemetry PII** | **Cryptographically Verified; Commercial OS Certs Absent** | Offline Ed25519 root pubkey + SHA-256 + exact byte size + GitHub-only URL + TOCTOU `share_mode` locking; `ConnectTelemetryReport::sanitize()` strict enum allowlists + 14-day log pruning | Missing commercial Windows Authenticode, Apple Developer ID / Notarization, and VDD WHQL certs (`commercial-authenticode` feature defaults off; OS Gatekeeper/SmartScreen warnings remain until certs are procured) |

---

## 1. Device Identity & E2EE QUIC Peer Pinning

### Verified Implementation (`crates/qlink-net/src/identity.rs`)
- **Cryptographic Device ID**: Derived deterministically via `derive_device_id(pub_key)` as `"QL-" + Base32(BLAKE3(Ed25519PubKey)[0..10])`, formatted in 4-char groups.
- **Self-Signed Ed25519 X.509 & Mutual TLS 1.3**: Both Host (`quic_server_config_*`) and Viewer (`quic_client_config_*`) embed their permanent Ed25519 key in PKCS#8 DER via `build_tls_cert_and_key()` and require mutual client+server TLS 1.3 authentication.
- **Real ASN.1 SPKI Pinning (`PinnedEd25519Verifier`)**: `extract_ed25519_pubkey_from_cert` parses the ASN.1 `SubjectPublicKeyInfo` structure rather than scanning raw DER bytes for a magic header (mitigating decoy SPKI injection in issuer/CN fields, covered by `pinned_ed25519_uses_real_spki_not_matching_issuer_bytes`).
- **Relay Blindness**: All media, input, clipboard, file, and terminal payloads travel inside E2EE QUIC (`qlink/2`, `qlink-bulk/2`). Neither Hub UDP relay, MASQUE, WS relay (`0x04` frames), nor Cloudflare `/ws-relay` holds peer TLS private keys or can decrypt QUIC frames.
- **Zero-Hub Direct LAN (`crates/qlink-core/src/host.rs` `HostDirectLanListener`)**: When connecting over LAN IP:port without prior Hub key exchange, `AuthChallenge` / `AuthResponse` enforces keyed-BLAKE3 (`compute_lan_auth_mac`) over a 16-byte random nonce and plaintext `assist_code` is never transmitted. `ActiveViewerSessionRegistry` preemption occurs only *after* assist-code MAC verification passes.

### Residual Risks & Observations
- On Zero-Hub manual `LAN IP:Port + Assist Code` connections where `expected_host_pubkey` is `None`, security relies on the secrecy/entropy of the user's `assist_code` (and TLS MITM resistance against an active on-LAN attacker who does not know `assist_code` is preserved via the challenge-response MAC bound to the session? Note: `compute_lan_auth_mac(assist_code, nonce)` authenticates the Viewer to the Host; if `expected_host_pubkey` is `None`, a passive eavesdropper cannot decrypt TLS 1.3, while an active on-LAN MitM without `assist_code` cannot forge the Host's desktop state but could intercept before knowing `assist_code` unless pubkey-pinned via LAN beacon / account binding).

---

## 2. Hub Authentication, 2FA, Rate Limiting & `/ws` Proof-of-Possession

### Verified Implementation (`crates/qlink-hub/src/{accounts.rs, security.rs, lib.rs}`)
- **Password Storage**: New/migrated accounts use memory-hard **Argon2id** (`password_phc`); legacy salted 10,000-round BLAKE3 hashes (`password_salt_hex` / `password_hash_hex`) transparently upgrade to Argon2id on successful login outside the `RwLock` write lock (`M-04`).
- **2FA (TOTP + Recovery Codes)**: RFC 6238 SHA-1 TOTP (`±30s` step tolerance) with monotonic `last_totp_step` replay blocking (`SEC-02`) and 8 single-use BLAKE3-hashed recovery codes. `setup_totp` refuses to overwrite an already-enabled 2FA secret. OTP login and password reset enforce TOTP when enabled.
- **Stateless Signed Tokens (`QLT1`) & Session Tracking**:
  - Format: `QLT1.<base64url(claims)>.<blake3_keyed_hash_hex>` with `uid`, `u`, `tv` (token version), `sid` (12-byte random hex), and `exp` (30-day TTL).
  - `AccountSessionInfo` now records `device_id: Option<String>` captured from `X-Qlink-Device-Id` on login, OTP login, QR status confirmation, and `/api/auth/refresh`.
  - `password` change, `reset-password`, and `logout-all` increment `token_version` to invalidate all prior tokens immediately; `DELETE /api/account/sessions/{sid}` records `sid` in `revoked_session_ids` (bounded to 128 entries).
- **Brute-Force & Anti-Abuse (`security.rs`)**:
  - Account lockout after 5 failed password attempts (15 minutes).
  - Trusted-proxy-aware IP extraction (`extract_real_ip` ignores `CF-Connecting-IP` / `X-Real-IP` / `X-Forwarded-For` unless peer socket IP is in `trusted_proxies`).
  - 4-tier `tower_governor` rate limiting (`auth`, `captcha`, `api`, `ws`), SHA-256 PoW captcha challenges (`QLINK_POW_DIFFICULTY=14`), scanner-probe traps, risk scoring, and automatic IP blacklisting (15m / 24h), with 5G CGNAT safety preventing valid logged-in users from being locked out by carrier-NAT rate noise.
  - HTTP request signing (`QLINK-SIG-V1` with Ed25519 or HMAC-BLAKE3, timestamp window, and one-time Nonce anti-replay on state-mutating methods).
- **`/ws` Signaling `ConnectRequest` PoP (`crates/qlink-hub/src/lib.rs`, `crates/qlink-net/src/signaling.rs`)**:
  - `ConnectRequest` carries `timestamp_unix` (tag 13) and `viewer_signature` (tag 14) signing canonical UTF-8:
    `CONNECT:{session_id}:{raw_target_device_id}:{viewer_device_id}:{timestamp_unix}:{hex(probe_key)}`.
  - **Verification Order**: Hub verifies `viewer_signature` against the **raw wire `req.target_device_id` BEFORE `resolve_device_id`** resolves 9-digit `short_id`s or formatting.
  - **Replay Protection**: Signed requests validate `valid_registration_time` (`±300s`) and check a bounded `connect_req_replays` map keyed by `(viewer_device_id, session_id)` (capped at 20,000 entries, pruned every 60s and on insert).
  - **Compatibility Toggle**: When `viewer_signature` is empty, `state.security.config.require_signature` (`QLINK_REQUIRE_SIGNATURE`) gates acceptance (`false` = `v2.3.2` compat; `true` = rejects with `UPGRADE_REQUIRED: ConnectRequest signature required`).

### Residual Risks & Observations
- **Hybrid Signature Mode Default**: Both `qlink-hub` and `cf-hub` default `QLINK_REQUIRE_SIGNATURE=false` during rollout so existing `v2.3.2` clients continue connecting until upgraded. Once the client fleet enforces tags 13/14, operators should set `QLINK_REQUIRE_SIGNATURE=true` in production `.env` / `wrangler.toml`.
- **Admin Privilege Boundary**: `is_admin_identity` requires `email_verified == true` AND membership in `QLINK_ADMIN_EMAILS` (`SEC-04`); no hardcoded admin email remains.

---

## 3. Active Session Revocation (`ForceDisconnect` & `AllowControlSync`)

### Verified Implementation (`proto/signaling.proto`, `qlink-proto`, `qlink-hub`, `qlink-core/src/host.rs`)
- **Problem Addressed**: Previously, `unbind_device`, `allow_control=false`, `revoke_session`, `logout_all`, `delete_account`, and `control_session` `force_disconnect` cleared DB/lease state on Hub without signaling the online Host, leaving live P2P/direct QUIC media/input sessions alive until manual disconnect.
- **Signaling Protocol Extensions**:
  - `SignalBody::ForceDisconnect` (tag 9): `reason`, `target_device_id`, `viewer_device_id` (empty = evict all sessions on Host; non-empty = evict matching viewer), `revoke_control`, `ts_unix`.
  - `SignalBody::AllowControlSync` (tag 10): `allow_control`, `ts_unix` — pushed on `RegisterHost`, `bind_device_handler`, and `update_device_handler(allow_control=true)`.
- **Hub Enforcement (`push_force_disconnect_to_online_host` & `evict_device_everywhere`)**:
  - Wired into `unbind_device_handler` (`revoke_control=true`), `update_device_handler` (`allow_control=false` -> `ForceDisconnect(revoke_control=true)`; `allow_control=true` -> `AllowControlSync(true)`), `revoke_session_handler` (evicts bound `device_id`, or all owned devices as conservative fallback for legacy/web sessions lacking `X-Qlink-Device-Id`), `logout_all_handler`, `delete_account_handler` (fixed `control_leases` cleanup to purge **both** target and `controller_device_id`), and `control_session_handler` (`force_disconnect`).
  - Cleans `control_leases`, `control_nudges`, `pending_sessions` (and associated `relay_sessions` tokens), and `ws_relay_tunnels`.
- **Host Enforcement (`crates/qlink-core/src/host.rs`)**:
  - `ActiveViewerSessionRegistry::{evict_all, evict_viewer}` aborts in-flight handshakes and closes both active (`close_handle`) and handover (`prior`) QUIC connections immediately (`b"force_disconnected_by_hub"`).
  - `hub_control_revoked` latch (scoped across reconnects inside `run_host_agent_with_callbacks`) rejects new Hub-signaled `ConnectRequest`s while `revoke_control=true` until `AllowControlSync(allow_control=true)` arrives, without permanently bricking offline `HostDirectLanListener`.
  - Additive `run_host_agent_with_callbacks` (`HostAgentCallbacks { on_remote_power, on_force_disconnect }`) preserves all 20+ existing `run_host_agent` / `run_host_agent_with_power` callers.

### Verification Status
- Protobuf round-trip & legacy `ConnectRequest` decode compatibility tests added in `crates/qlink-proto/src/signaling.rs`.
- `ActiveViewerSessionRegistry::{evict_all, evict_viewer}` unit tests added in `crates/qlink-core/src/host.rs`.
- Full Hub + QUIC E2E tests added in `crates/qlink-hub/tests/session_revocation_pop_e2e.rs` and verified locally (`2/2` pass), alongside `qlink-host-win` `session_hub::` (`6/6` pass) and `qlink-mobile-ffi` `mobile_host::tests::` eviction tests (`3/3` pass).

---

## 4. `deploy/cf-hub` Parity & Remaining Architectural Differences

### Parity Enhancements Verified (`deploy/cf-hub/{wrangler.toml, src/proto.ts, src/signaling-policy.ts, src/index.ts}`)
- **Stale Domain Removal**: `https://typeflow.l.cd` removed from `deploy/cf-hub/wrangler.toml`, `deploy/cf-hub/src/index.ts`, and `crates/qlink-hub/src/security.rs`.
- **DO SQLite Session Parity**: Added `account_sessions`, `revoked_sessions`, `connect_req_replays` tables, `GET /api/account/sessions`, `DELETE /api/account/sessions/:sid`, `POST /api/auth/refresh`, and `DELETE /api/account` with `X-Qlink-Device-Id` session binding.
- **`/ws` Signaling Parity (`signaling-policy.ts`)**:
  - Rejects `protocol_version < 3`, self-control (including 9-digit `short_id` self-dial), incoming/outgoing 1-to-1 `device_controls` conflicts, and forward/reverse chaining (`A -> B` blocks `B -> C` and `C -> A`).
  - Verifies `ConnectRequest` Ed25519 PoP against raw wire `target_device_id` before `resolveCanonicalTargetDeviceId`, enforces 5-minute window + `connect_req_replays` (capped at 20,000), and honors `QLINK_REQUIRE_SIGNATURE`.
  - Pushes `ForceDisconnect` (tag 9) and `AllowControlSync` (tag 10) across unbind, `allow_control` toggle, `logout-all`, `delete_account`, `sessions/:sid` revoke, `control-session` `force_disconnect`, and `RegisterHost`.
- **Test Execution**: `node --experimental-strip-types --test deploy/cf-hub/test/*.test.mjs` executed locally in `E:\Qlink-Integration` — **10/10 tests passed** (using real `node:sqlite` + WebCrypto Ed25519).

### Remaining Architectural Differences (`qlink-hub` vs `cf-hub`)
1. **Password KDF**: `qlink-hub` uses Argon2id (`argon2` crate); `cf-hub` uses WebCrypto PBKDF2-HMAC-SHA256 (100,000 iterations, 16-byte random salt) due to Cloudflare Workers CPU/runtime constraints.
2. **2FA Support**: `qlink-hub` implements RFC 6238 TOTP + recovery codes (`/api/account/2fa/*`); `cf-hub` currently relies on password / email OTP / QR auth without TOTP endpoints.
3. **Transport / Relay**: `qlink-hub` hosts UDP STUN (primary + secondary + IPv6), UDP relay, QUIC MASQUE (`CONNECT-UDP` with grant pinning), and WS relay (`0x04`); `cf-hub` provides WSS signaling + sharded `QlinkRelayDO` `/ws-relay` (authenticated via V2 HMAC-SHA256 role/cap/expiry tokens, `180s` window, `2048B` frame cap, `60s` idle timeout).
4. **Device Binding PoP**: `qlink-hub` enforces device Ed25519 PoP on `POST /api/devices/bind` (`SEC-03`); `cf-hub` `/api/devices/bind` relies on authenticated account bearer token + optional `X-Qlink-*` middleware headers when `QLINK_REQUIRE_SIGNATURE=true` (recommended follow-up: port `verify_bind_device_pop` into `cf-hub` `/api/devices/bind`).
5. **Single-DO Scalability**: `QlinkHubDO` routes all account/signaling state through `"global-hub-v2"` SQLite; sufficient for personal/small-team load, whereas `qlink-hub` uses in-memory `RwLock` + sharded 64-shard `ShardedRelayMap` + async coalesced disk flusher + sidecar asset files.

---

## 5. Runtime Tooling Sandboxing & Privacy Controls

### Verified Controls (`crates/qlink-tools/src/*`, `crates/qlink-advanced/src/privacy_screen.rs`)
- **Scoped File Transfer (`crates/qlink-tools/src/scoped_file.rs`)**:
  - `FileRootBinding::bind(path)` opens a directory-capability handle (`platform::Root`); failed bindings stay denied (`root: None`), never falling back to ambient filesystem root.
  - Client paths pass through `restricted_components`, rejecting traversal (`..`, drive letters, NUL) and reserving internal `.qlink-part-<pid>-<ts>-<seq>` staging filenames.
  - Directory traversal and file opens step component-by-component without following symlinks/reparse points (`FILE_FLAG_OPEN_REPARSE_POINT` / `O_NOFOLLOW`), preventing symlink escape and TOCTOU file replacement.
- **Persistent Terminal (`crates/qlink-tools/src/terminal.rs`)**:
  - Runs over isolated QUIC Bi-Stream (`0x02`, `qlink-bulk/2`), bounded to `MAX_TERMINAL_SESSIONS = 8`, `SCROLLBACK_CAPACITY = 256 KiB`, and `TERMINAL_IDLE_TTL = 30m`.
- **Clipboard Sync (`crates/qlink-tools/src/clipboard.rs`)**:
  - `MAX_CLIPBOARD_BYTES = 1 MiB`; supports directional isolation (`Bidirectional`, `SendOnly`, `ReceiveOnly`, `Disabled`) and BLAKE3 digest deduplication; `contains_sensitive_hint` flags PEM private keys, `sk-` API keys, AWS `AKIA` keys, and JWTs.
- **Privacy Screen (`crates/qlink-advanced/src/privacy_screen.rs`)**:
  - Uses `WS_EX_LAYERED | WS_EX_TRANSPARENT` + `SetWindowDisplayAffinity(hwnd, WDA_EXCLUDEFROMCAPTURE)` so physical observers see the cover wallpaper while DXGI/WGC captures the real desktop.
  - Crash-safe: overlay HWND is owned by the Host process, so any process termination or crash destroys the overlay; physical `Ctrl+Alt+P` / `Ctrl+Alt+Shift+P` hotkeys allow immediate local dismissal.

---

## 6. Update Trust, Commercial Signing Boundaries & Telemetry Privacy

### Update Trust & Signing Boundaries (`crates/qlink-net/src/update_trust.rs`)
- **Embedded Ed25519 Root Key**: `DEFAULT_RELEASE_ROOT_PUBKEY` (`a31fe061...`) is embedded at compile time across Rust (`update_trust.rs`), iOS/macOS (`QlinkUpdateRootPublicKey`), and Android (`io.qlink.update.ROOT_PUBLIC_KEY`). Runtime env vars or manifest-supplied keys cannot override trust.
- **Strict Release Validation (`authorize_release`)**: Enforces channel isolation (`Prod` vs `Dev`), strict forward version progression (`release_is_strictly_newer`), `min_version` floor, official GitHub Releases URL (`https://github.com/Bireo/Qlink/releases/...` — `AGENTS.md` Dead Rule 1), exact byte size (`100 KB..=8 GB`), SHA-256 digest, and Ed25519 signature over `(version, file_name, sha256, min_version)`.
- **Windows Image & Rollback Boundaries**:
  - `verify_signed_windows_image` rejects symlinks/reparse points, opens the image with `share_mode(1)` (`FILE_SHARE_READ`) to block TOCTOU swaps, verifies `MZ` PE magic + size bounds, and gates `WinVerifyTrust` under `#[cfg(feature = "commercial-authenticode")]` (default **off**).
- **Missing Commercial OS Signing Certificates (Honest Boundary)**:
  1. **Windows Authenticode**: No commercial EV/OV code-signing certificate is provisioned; `commercial-authenticode` defaults off, so SmartScreen/UAC publisher warnings occur until a commercial cert is attached.
  2. **Apple Developer ID & Notarization**: macOS `.dmg` / iOS `.ipa` builds without a paid Apple Developer ID / Enterprise / App Store provisioning profile rely on ad-hoc / AltStore-style sideloading and trigger Gatekeeper warnings on macOS.
  3. **Windows Virtual Display Driver (VDD) WHQL**: `drivers/qlink-super-display` lacks a commercial WHQL/EV kernel-mode signature; requires test-signing / self-signed root cert installation when enabled (remains optional/default-off).

### Telemetry & Privacy PII Boundaries (`crates/qlink-net/src/diag.rs`, `crates/qlink-hub/src/lib.rs`)
- **Zero-PII Anonymous Connection Telemetry (`ConnectTelemetryReport`)**:
  - Sent asynchronously to `/api/telemetry/connect` with random 32-hex `attempt_id` (per user request, non-persistent across sessions).
  - `ConnectTelemetryReport::sanitize()` coerces `platform`, `local_nat`, `remote_nat`, `mode`, `initial_route`, `final_route`, and `fail_reason` strictly to fixed enum allowlists. Contains **zero** device IDs, account IDs, usernames, emails, hostnames, MAC addresses, or IP addresses.
  - Hub retains daily JSONL telemetry logs (`telemetry-day-*.jsonl`) for at most **14 days** (`prune_old_telemetry_files(dir, 14)`).
- **Account Data Export & Deletion**:
  - `GET /api/account/export` exports user profile, bound devices, and active sessions.
  - `DELETE /api/account` permanently removes the account record, all bound devices, sidecar device asset files (`device_assets/*.json`), active/revoked sessions, and active `control_leases` / `ws_relay_tunnels`, while pushing `ForceDisconnect(account_deleted, revoke_control=true)` to online Hosts.
- **No Aliyun Binary/File Relay**: Mobile file transfers return `410 Gone` on legacy HTTP relay endpoints (`mobile_files_transfer_disabled_handler`); release downloads redirect `302` to GitHub Releases.
