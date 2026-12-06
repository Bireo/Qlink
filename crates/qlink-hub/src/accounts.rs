//! Pure-Rust Persistent Account & Same-Account Device Binding Store for Qlink Hub.
//!
//! Zero external database dependencies:
//! - Salted iterated BLAKE3 password hashing (10,000 rounds + constant-time verify)
//! - HMAC-BLAKE3 signed stateless Bearer tokens (`QLT1.<b64url>.<hex>`, 30-day TTL)
//! - Atomic JSON persistence (`write .tmp` + `rename`) when `data_file` is configured
//! - Enables UU-Remote-style UX: log into the same account on Windows / Android / iOS
//!   and immediately see & one-click control every device bound to that account!

use anyhow::{anyhow, Result};
use argon2::password_hash::{PasswordHash, PasswordHasher, PasswordVerifier, SaltString};
use argon2::Argon2;
use data_encoding::BASE64URL_NOPAD;
use rand::RngCore;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, RwLock};
use std::time::{SystemTime, UNIX_EPOCH};

const HASH_ROUNDS: usize = 10_000;
const TOKEN_TTL_SECS: u64 = 30 * 24 * 3600; // 30-day persistent access token (rotatable via /api/auth/refresh, revocable per sid)
const MAX_LOGIN_FAILURES: u32 = 5;
const ACCOUNT_LOCKOUT_SECS: u64 = 15 * 60;

/// Admin identity: honors `QLINK_ADMIN_EMAILS` (comma-separated list) and defaults to
/// the designated administrator `3347567186@qq.com` when the env var is not configured.
pub fn is_admin_identity(username: &str, email: &str) -> bool {
    let raw = std::env::var("QLINK_ADMIN_EMAILS")
        .ok()
        .filter(|s| !s.trim().is_empty())
        .unwrap_or_else(|| "3347567186@qq.com".to_string());
    let u = username.trim();
    let e = email.trim();
    raw.split(',')
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .any(|adm| {
            (!u.is_empty() && u.eq_ignore_ascii_case(adm))
                || (!e.is_empty() && e.eq_ignore_ascii_case(adm))
        })
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct InstalledAppInfo {
    pub name: String,
    pub target: String,
    #[serde(default)]
    pub icon: String,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct AccountPublic {
    pub id: String,
    pub username: String,
    pub display_name: String,
    #[serde(default)]
    pub email: String,
    #[serde(default)]
    pub email_verified: bool,
    #[serde(default)]
    pub phone: String,
    #[serde(default)]
    pub phone_verified: bool,
    #[serde(default)]
    pub is_admin: bool,
    #[serde(default)]
    pub bio: String,
    #[serde(default)]
    pub avatar: String,
    #[serde(default)]
    pub totp_enabled: bool,
    pub created_at_ms: u64,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct AccountSessionInfo {
    pub sid: String,
    pub created_at_ms: u64,
    pub exp_secs: u64,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
struct AccountRecord {
    id: String,
    username: String,
    display_name: String,
    #[serde(default)]
    password_salt_hex: String,
    #[serde(default)]
    password_hash_hex: String,
    /// Modern memory-hard Argon2id PHC hash string (`$argon2id$...`).
    #[serde(default)]
    password_phc: Option<String>,
    #[serde(default)]
    email: String,
    #[serde(default)]
    email_verified: bool,
    #[serde(default)]
    phone: String,
    #[serde(default)]
    phone_verified: bool,
    #[serde(default)]
    bio: String,
    #[serde(default)]
    avatar: String,
    #[serde(default = "default_token_version")]
    token_version: u64,
    #[serde(default)]
    totp_secret_b32: Option<String>,
    #[serde(default)]
    totp_enabled: bool,
    #[serde(default)]
    active_sessions: Vec<AccountSessionInfo>,
    #[serde(default)]
    revoked_session_ids: Vec<String>,
    created_at_ms: u64,
}

fn default_token_version() -> u64 {
    1
}

impl AccountRecord {
    fn to_public(&self) -> AccountPublic {
        let resolved_email = if self.email.is_empty() && self.username.contains('@') {
            self.username.clone()
        } else {
            self.email.clone()
        };
        let is_admin = is_admin_identity(&self.username, &resolved_email);
        AccountPublic {
            id: self.id.clone(),
            username: self.username.clone(),
            display_name: self.display_name.clone(),
            email: resolved_email,
            email_verified: self.email_verified,
            phone: self.phone.clone(),
            phone_verified: self.phone_verified,
            is_admin,
            bio: self.bio.clone(),
            avatar: self.avatar.clone(),
            totp_enabled: self.totp_enabled,
            created_at_ms: self.created_at_ms,
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct BoundDevice {
    pub device_id: String,
    #[serde(default)]
    pub short_id: String,
    pub owner_account_id: String,
    pub hostname: String,
    pub os_name: String,
    pub alias: String,
    pub mac_address: String,
    pub allow_control: bool,
    #[serde(default)]
    pub is_favorite: bool,
    #[serde(default)]
    pub wallpaper_b64: String,
    #[serde(default)]
    pub hardware: Option<serde_json::Value>,
    #[serde(default)]
    pub installed_apps: Vec<InstalledAppInfo>,
    pub bound_at_ms: u64,
    pub last_seen_ms: u64,
}

fn default_allow_pure_relay() -> bool {
    true
}

#[derive(Clone, Debug, Serialize, Deserialize)]
struct PersistedState {
    server_secret_hex: String,
    accounts: HashMap<String, AccountRecord>,
    /// Keyed by `device_id` (1 device belongs to at most 1 owner account at a time).
    devices: HashMap<String, BoundDevice>,
    #[serde(default = "default_allow_pure_relay")]
    allow_pure_relay: bool,
}

#[derive(Serialize, Deserialize)]
struct TokenClaims {
    uid: String,
    u: String,
    #[serde(default = "default_token_version")]
    tv: u64,
    #[serde(default)]
    sid: String,
    exp: u64,
}

#[derive(Clone, Debug, Default)]
struct LoginFailureState {
    failures: u32,
    locked_until_secs: u64,
}

pub struct AccountStore {
    path: Option<PathBuf>,
    state: RwLock<PersistedState>,
    login_failures: Mutex<HashMap<String, LoginFailureState>>,
}

impl AccountStore {
    pub fn open(path: Option<PathBuf>) -> Result<Self> {
        let state = if let Some(ref p) = path {
            if p.exists() {
                let raw = std::fs::read_to_string(p)?;
                serde_json::from_str::<PersistedState>(&raw)?
            } else {
                Self::fresh_state()
            }
        } else {
            Self::fresh_state()
        };
        let store = Self {
            path,
            state: RwLock::new(state),
            login_failures: Mutex::new(HashMap::new()),
        };
        store.flush_if_needed()?;
        Ok(store)
    }

    fn fresh_state() -> PersistedState {
        let mut secret = [0u8; 32];
        rand::rngs::OsRng.fill_bytes(&mut secret);
        let allow_pure_relay = std::env::var("QLINK_ALLOW_PURE_RELAY")
            .map(|v| !matches!(v.trim().to_ascii_lowercase().as_str(), "0" | "false" | "off" | "no"))
            .unwrap_or(true);
        PersistedState {
            server_secret_hex: hex::encode(secret),
            accounts: HashMap::new(),
            devices: HashMap::new(),
            allow_pure_relay,
        }
    }

    pub fn allow_pure_relay(&self) -> bool {
        self.state.read().unwrap().allow_pure_relay
    }

    pub fn set_allow_pure_relay(&self, allow: bool) -> Result<bool> {
        {
            let mut guard = self.state.write().unwrap();
            guard.allow_pure_relay = allow;
        }
        self.flush_if_needed()?;
        Ok(allow)
    }

    fn flush_if_needed(&self) -> Result<()> {
        let Some(ref path) = self.path else {
            return Ok(());
        };
        if let Some(parent) = path.parent() {
            if !parent.as_os_str().is_empty() {
                std::fs::create_dir_all(parent)?;
            }
        }
        let json = {
            let guard = self.state.read().unwrap();
            serde_json::to_string_pretty(&*guard)?
        };
        atomic_write(path, json.as_bytes())
    }

    pub fn register(
        &self,
        raw_username: &str,
        password: &str,
        display_name: Option<&str>,
    ) -> Result<(String, AccountPublic)> {
        self.register_with_verified(raw_username, password, display_name, false, false)
    }

    pub fn register_with_verified(
        &self,
        raw_username: &str,
        password: &str,
        display_name: Option<&str>,
        email_verified: bool,
        phone_verified: bool,
    ) -> Result<(String, AccountPublic)> {
        let username = normalize_username(raw_username)?;
        if password.len() < 6 || password.len() > 128 {
            return Err(anyhow!("密码长度需为 6~128 位字符"));
        }

        let pw_phc = hash_password_argon2id(password)?;

        let mut uid_bytes = [0u8; 8];
        rand::rngs::OsRng.fill_bytes(&mut uid_bytes);
        let id = format!("u_{}", hex::encode(uid_bytes));
        let default_display = if let Some((prefix, _)) = username.split_once('@') {
            prefix
        } else {
            &username
        };
        let display = display_name
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or(default_display)
            .chars()
            .take(32)
            .collect::<String>();

        let email = if username.contains('@') {
            username.clone()
        } else {
            String::new()
        };
        let phone = if username.len() == 11 && username.starts_with('1') && username.chars().all(|c| c.is_ascii_digit()) {
            format!("+86{username}")
        } else if username.starts_with('+') && username.len() >= 9 {
            username.clone()
        } else {
            String::new()
        };

        let rec = AccountRecord {
            id: id.clone(),
            username: username.clone(),
            display_name: display,
            password_salt_hex: String::new(),
            password_hash_hex: String::new(),
            password_phc: Some(pw_phc),
            email: email.clone(),
            email_verified: email_verified && !email.is_empty(),
            phone: phone.clone(),
            phone_verified: phone_verified && !phone.is_empty(),
            bio: String::new(),
            avatar: String::new(),
            token_version: 1,
            totp_secret_b32: None,
            totp_enabled: false,
            active_sessions: Vec::new(),
            revoked_session_ids: Vec::new(),
            created_at_ms: now_ms(),
        };

        let (token, public) = {
            let mut guard = self.state.write().unwrap();
            let dup = guard.accounts.values().any(|a| {
                a.username == username
                    || (!email.is_empty() && a.email == email)
                    || (!phone.is_empty() && a.phone == phone)
            });
            if dup {
                return Err(anyhow!("该账号已被注册，请直接登录"));
            }
            let secret = decode_secret(&guard.server_secret_hex);
            let public = rec.to_public();
            guard.accounts.insert(id.clone(), rec);
            let token = sign_token(&secret, &id, &username, 1);
            (token, public)
        };
        self.flush_if_needed()?;
        Ok((token, public))
    }

    pub fn ensure_account_for_otp(
        &self,
        normalized_target: &str,
        is_email: bool,
        plain_phone: Option<&str>,
    ) -> Result<(String, AccountPublic)> {
        let mut changed = false;
        let result = {
            let mut guard = self.state.write().unwrap();
            let secret = decode_secret(&guard.server_secret_hex);
            let existing_id = guard
                .accounts
                .values()
                .find(|a| {
                    a.username == normalized_target
                        || (!a.email.is_empty() && a.email == normalized_target)
                        || (!a.phone.is_empty() && a.phone == normalized_target)
                        || plain_phone.is_some_and(|p| a.username == p || a.phone == format!("+86{p}"))
                })
                .map(|a| a.id.clone());

            if let Some(uid) = existing_id {
                let rec = guard.accounts.get_mut(&uid).unwrap();
                if is_email {
                    if rec.email.is_empty() {
                        rec.email = normalized_target.to_string();
                        changed = true;
                    }
                    if !rec.email_verified {
                        rec.email_verified = true;
                        changed = true;
                    }
                } else {
                    if rec.phone.is_empty() {
                        rec.phone = normalized_target.to_string();
                        changed = true;
                    }
                    if !rec.phone_verified {
                        rec.phone_verified = true;
                        changed = true;
                    }
                }
                let token = sign_token(&secret, &rec.id, &rec.username, rec.token_version.max(1));
                (token, rec.to_public())
            } else {
                let mut uid_bytes = [0u8; 8];
                let mut rand_pw = [0u8; 16];
                rand::rngs::OsRng.fill_bytes(&mut uid_bytes);
                rand::rngs::OsRng.fill_bytes(&mut rand_pw);
                let id = format!("u_{}", hex::encode(uid_bytes));
                let username = plain_phone.unwrap_or(normalized_target).to_string();
                let display = if is_email {
                    normalized_target
                        .split('@')
                        .next()
                        .unwrap_or("Qlink用户")
                        .to_string()
                } else {
                    let digits: String = normalized_target
                        .chars()
                        .filter(|c| c.is_ascii_digit())
                        .collect();
                    let tail = if digits.len() >= 4 {
                        &digits[digits.len() - 4..]
                    } else {
                        &digits
                    };
                    format!("用户{tail}")
                };
                let pw_phc = hash_password_argon2id(&hex::encode(rand_pw))?;
                let rec = AccountRecord {
                    id: id.clone(),
                    username: username.clone(),
                    display_name: display,
                    password_salt_hex: String::new(),
                    password_hash_hex: String::new(),
                    password_phc: Some(pw_phc),
                    email: if is_email {
                        normalized_target.to_string()
                    } else {
                        String::new()
                    },
                    email_verified: is_email,
                    phone: if !is_email {
                        normalized_target.to_string()
                    } else {
                        String::new()
                    },
                    phone_verified: !is_email,
                    bio: String::new(),
                    avatar: String::new(),
                    token_version: 1,
                    totp_secret_b32: None,
                    totp_enabled: false,
                    active_sessions: Vec::new(),
                    revoked_session_ids: Vec::new(),
                    created_at_ms: now_ms(),
                };
                let public = rec.to_public();
                guard.accounts.insert(id.clone(), rec);
                changed = true;
                let token = sign_token(&secret, &id, &username, 1);
                (token, public)
            }
        };
        if changed {
            self.flush_if_needed()?;
        }
        Ok(result)
    }

    pub fn reset_password_by_identifier(
        &self,
        normalized_target: &str,
        plain_phone: Option<&str>,
        new_password: &str,
    ) -> Result<(String, AccountPublic)> {
        if new_password.len() < 6 || new_password.len() > 128 {
            return Err(anyhow!("新密码长度需为 6~128 位字符"));
        }
        let pw_phc = hash_password_argon2id(new_password)?;
        let (username_key, token, public) = {
            let mut guard = self.state.write().unwrap();
            let secret = decode_secret(&guard.server_secret_hex);
            let existing_id = guard
                .accounts
                .values()
                .find(|a| {
                    a.username == normalized_target
                        || (!a.email.is_empty() && a.email == normalized_target)
                        || (!a.phone.is_empty() && a.phone == normalized_target)
                        || plain_phone.is_some_and(|p| a.username == p || a.phone == format!("+86{p}"))
                })
                .map(|a| a.id.clone())
                .ok_or_else(|| anyhow!("账号不存在"))?;
            let rec = guard.accounts.get_mut(&existing_id).unwrap();
            rec.password_phc = Some(pw_phc);
            rec.password_salt_hex.clear();
            rec.password_hash_hex.clear();
            rec.token_version = rec.token_version.max(1) + 1;
            let token = sign_token(&secret, &rec.id, &rec.username, rec.token_version);
            (rec.username.clone(), token, rec.to_public())
        };
        self.login_failures.lock().unwrap().remove(&username_key);
        self.flush_if_needed()?;
        Ok((token, public))
    }

    pub fn bind_verified_contact(
        &self,
        account_id: &str,
        normalized_target: &str,
        is_email: bool,
    ) -> Result<AccountPublic> {
        let public = {
            let mut guard = self.state.write().unwrap();
            let conflict = guard.accounts.values().any(|a| {
                a.id != account_id
                    && (a.username == normalized_target
                        || (!a.email.is_empty() && a.email == normalized_target)
                        || (!a.phone.is_empty() && a.phone == normalized_target))
            });
            if conflict {
                return Err(anyhow!("该邮箱或手机号已绑定到其他账号"));
            }
            let rec = guard
                .accounts
                .get_mut(account_id)
                .ok_or_else(|| anyhow!("账号不存在"))?;
            if is_email {
                rec.email = normalized_target.to_string();
                rec.email_verified = true;
            } else {
                rec.phone = normalized_target.to_string();
                rec.phone_verified = true;
            }
            rec.to_public()
        };
        self.flush_if_needed()?;
        Ok(public)
    }

    pub fn issue_token_for_account_id(&self, account_id: &str) -> Option<(String, AccountPublic)> {
        let guard = self.state.read().unwrap();
        let rec = guard.accounts.get(account_id)?;
        let secret = decode_secret(&guard.server_secret_hex);
        let token = sign_token(&secret, &rec.id, &rec.username, rec.token_version.max(1));
        Some((token, rec.to_public()))
    }

    pub fn login(&self, raw_username: &str, password: &str) -> Result<(String, AccountPublic)> {
        self.login_with_totp(raw_username, password, None)
    }

    pub fn login_with_totp(
        &self,
        raw_username: &str,
        password: &str,
        totp_code: Option<&str>,
    ) -> Result<(String, AccountPublic)> {
        let username = normalize_username(raw_username)?;
        let now = now_secs();
        {
            let fails = self.login_failures.lock().unwrap();
            if let Some(st) = fails.get(&username) {
                if st.locked_until_secs > now {
                    let remain = st.locked_until_secs - now;
                    return Err(anyhow!("登录失败次数过多，账号已临时锁定（剩余 {remain} 秒）"));
                }
            }
        }

        let (matched_id, needs_upgrade, token, sid, exp_secs, public) = {
            let guard = self.state.read().unwrap();
            let Some(rec) = guard.accounts.values().find(|a| {
                a.username == username
                    || (!a.email.is_empty() && a.email == username)
                    || (!a.phone.is_empty()
                        && (a.phone == username || a.phone == format!("+86{username}")))
            }) else {
                drop(guard);
                self.record_login_failure(&username);
                return Err(anyhow!("账号或密码错误"));
            };

            let (ok, legacy_upgrade) = verify_account_password(rec, password);
            if !ok {
                drop(guard);
                self.record_login_failure(&username);
                return Err(anyhow!("账号或密码错误"));
            }
            if rec.totp_enabled {
                let Some(secret_b32) = rec.totp_secret_b32.as_deref() else {
                    return Err(anyhow!("账号 2FA 配置异常"));
                };
                let code = totp_code.map(str::trim).unwrap_or("");
                if code.is_empty() {
                    return Err(anyhow!("TOTP_REQUIRED: 请输入 6 位动态验证码"));
                }
                if !verify_totp_b32(secret_b32, code, now) {
                    drop(guard);
                    self.record_login_failure(&username);
                    return Err(anyhow!("动态验证码不正确或已过期"));
                }
            }
            let secret = decode_secret(&guard.server_secret_hex);
            let (token, sid, exp_secs) =
                sign_token_with_sid(&secret, &rec.id, &rec.username, rec.token_version.max(1));
            (rec.id.clone(), legacy_upgrade, token, sid, exp_secs, rec.to_public())
        };

        // Reset failure counter on valid login
        self.login_failures.lock().unwrap().remove(&username);

        // Record active session & transparently migrate legacy BLAKE3 hash -> Argon2id
        {
            let mut guard = self.state.write().unwrap();
            if let Some(rec) = guard.accounts.get_mut(&matched_id) {
                rec.active_sessions.retain(|s| s.exp_secs > now);
                rec.active_sessions.push(AccountSessionInfo {
                    sid,
                    created_at_ms: now_ms(),
                    exp_secs,
                });
                if rec.active_sessions.len() > 32 {
                    let excess = rec.active_sessions.len() - 32;
                    rec.active_sessions.drain(0..excess);
                }
                if needs_upgrade {
                    if let Ok(phc) = hash_password_argon2id(password) {
                        rec.password_phc = Some(phc);
                        rec.password_salt_hex.clear();
                        rec.password_hash_hex.clear();
                    }
                }
            }
        }
        let _ = self.flush_if_needed();

        Ok((token, public))
    }

    fn record_login_failure(&self, username: &str) {
        let now = now_secs();
        let mut fails = self.login_failures.lock().unwrap();
        let entry = fails.entry(username.to_string()).or_default();
        if entry.locked_until_secs > 0 && entry.locked_until_secs <= now {
            entry.failures = 0;
            entry.locked_until_secs = 0;
        }
        entry.failures = entry.failures.saturating_add(1);
        if entry.failures >= MAX_LOGIN_FAILURES {
            entry.locked_until_secs = now + ACCOUNT_LOCKOUT_SECS;
            entry.failures = 0;
        }
    }

    pub fn verify_token(&self, token: &str) -> Option<AccountPublic> {
        let guard = self.state.read().unwrap();
        let secret = decode_secret(&guard.server_secret_hex);
        let claims = parse_and_verify_token(&secret, token)?;
        if claims.exp < now_secs() {
            return None;
        }
        let rec = guard.accounts.get(&claims.uid)?;
        if claims.tv != rec.token_version.max(1) {
            return None;
        }
        if !claims.sid.is_empty() && rec.revoked_session_ids.iter().any(|s| s == &claims.sid) {
            return None;
        }
        Some(rec.to_public())
    }

    pub fn refresh_token(&self, token: &str) -> Option<(String, AccountPublic)> {
        let guard = self.state.read().unwrap();
        let secret = decode_secret(&guard.server_secret_hex);
        let claims = parse_and_verify_token(&secret, token)?;
        if claims.exp < now_secs() {
            return None;
        }
        let rec = guard.accounts.get(&claims.uid)?;
        if claims.tv != rec.token_version.max(1) {
            return None;
        }
        if !claims.sid.is_empty() && rec.revoked_session_ids.iter().any(|s| s == &claims.sid) {
            return None;
        }
        let fresh = sign_token_preserving_sid(&secret, &rec.id, &rec.username, rec.token_version.max(1), &claims.sid);
        Some((fresh, rec.to_public()))
    }

    pub fn list_sessions(&self, account_id: &str) -> Vec<AccountSessionInfo> {
        let now = now_secs();
        let guard = self.state.read().unwrap();
        guard
            .accounts
            .get(account_id)
            .map(|r| {
                r.active_sessions
                    .iter()
                    .filter(|s| s.exp_secs > now && !r.revoked_session_ids.contains(&s.sid))
                    .cloned()
                    .collect()
            })
            .unwrap_or_default()
    }

    pub fn revoke_session(&self, account_id: &str, sid: &str) -> Result<bool> {
        let sid_clean = sid.trim();
        if sid_clean.is_empty() {
            return Err(anyhow!("无效的会话 ID"));
        }
        let revoked = {
            let mut guard = self.state.write().unwrap();
            let rec = guard
                .accounts
                .get_mut(account_id)
                .ok_or_else(|| anyhow!("账号不存在"))?;
            let existed = rec.active_sessions.iter().any(|s| s.sid == sid_clean);
            rec.active_sessions.retain(|s| s.sid != sid_clean);
            if !rec.revoked_session_ids.iter().any(|s| s == sid_clean) {
                rec.revoked_session_ids.push(sid_clean.to_string());
                if rec.revoked_session_ids.len() > 128 {
                    let excess = rec.revoked_session_ids.len() - 128;
                    rec.revoked_session_ids.drain(0..excess);
                }
            }
            existed
        };
        self.flush_if_needed()?;
        Ok(revoked)
    }

    /// Generates a new RFC 6238 Base32 TOTP secret (not enforced until `confirm_totp` succeeds).
    pub fn setup_totp(&self, account_id: &str) -> Result<(String, String)> {
        let mut raw = [0u8; 20];
        rand::RngCore::fill_bytes(&mut rand::thread_rng(), &mut raw);
        let secret_b32 = data_encoding::BASE32_NOPAD.encode(&raw);
        let uri = {
            let mut guard = self.state.write().unwrap();
            let rec = guard
                .accounts
                .get_mut(account_id)
                .ok_or_else(|| anyhow!("账号不存在"))?;
            rec.totp_secret_b32 = Some(secret_b32.clone());
            rec.totp_enabled = false;
            format!(
                "otpauth://totp/Qlink:{}?secret={secret_b32}&issuer=Qlink&digits=6&period=30",
                rec.username
            )
        };
        self.flush_if_needed()?;
        Ok((secret_b32, uri))
    }

    pub fn confirm_totp(&self, account_id: &str, code: &str) -> Result<()> {
        let now = now_secs();
        {
            let mut guard = self.state.write().unwrap();
            let rec = guard
                .accounts
                .get_mut(account_id)
                .ok_or_else(|| anyhow!("账号不存在"))?;
            let secret_b32 = rec
                .totp_secret_b32
                .as_deref()
                .ok_or_else(|| anyhow!("请先初始化 2FA 密钥"))?;
            if !verify_totp_b32(secret_b32, code.trim(), now) {
                return Err(anyhow!("动态验证码不正确"));
            }
            rec.totp_enabled = true;
        }
        self.flush_if_needed()?;
        Ok(())
    }

    pub fn disable_totp(&self, account_id: &str, code: &str) -> Result<()> {
        let now = now_secs();
        {
            let mut guard = self.state.write().unwrap();
            let rec = guard
                .accounts
                .get_mut(account_id)
                .ok_or_else(|| anyhow!("账号不存在"))?;
            if rec.totp_enabled {
                let secret_b32 = rec
                    .totp_secret_b32
                    .as_deref()
                    .ok_or_else(|| anyhow!("2FA 状态异常"))?;
                if !verify_totp_b32(secret_b32, code.trim(), now) {
                    return Err(anyhow!("动态验证码不正确"));
                }
            }
            rec.totp_enabled = false;
            rec.totp_secret_b32 = None;
        }
        self.flush_if_needed()?;
        Ok(())
    }

    pub fn update_profile(
        &self,
        account_id: &str,
        display_name: &str,
        bio: Option<&str>,
        avatar: Option<&str>,
    ) -> Result<AccountPublic> {
        let trimmed = display_name.trim();
        if trimmed.is_empty() || trimmed.chars().count() > 32 {
            return Err(anyhow!("昵称长度需为 1~32 个字符"));
        }
        let pub_acc = {
            let mut guard = self.state.write().unwrap();
            let rec = guard
                .accounts
                .get_mut(account_id)
                .ok_or_else(|| anyhow!("账号不存在"))?;
            rec.display_name = trimmed.to_string();
            if let Some(b) = bio {
                rec.bio = b.trim().chars().take(120).collect();
            }
            if let Some(a) = avatar {
                let a_trimmed = a.trim();
                if a_trimmed.len() <= 65_536 {
                    rec.avatar = a_trimmed.to_string();
                }
            }
            rec.to_public()
        };
        self.flush_if_needed()?;
        Ok(pub_acc)
    }

    pub fn change_password(
        &self,
        account_id: &str,
        current_password: &str,
        new_password: &str,
    ) -> Result<(String, AccountPublic)> {
        if new_password.len() < 6 || new_password.len() > 128 {
            return Err(anyhow!("新密码长度需为 6~128 位字符"));
        }
        let (token, public) = {
            let mut guard = self.state.write().unwrap();
            let secret = decode_secret(&guard.server_secret_hex);
            let rec = guard
                .accounts
                .get_mut(account_id)
                .ok_or_else(|| anyhow!("账号不存在"))?;
            let (ok, _) = verify_account_password(rec, current_password);
            if !ok {
                return Err(anyhow!("当前密码不正确"));
            }
            let new_phc = hash_password_argon2id(new_password)?;
            rec.password_phc = Some(new_phc);
            rec.password_salt_hex.clear();
            rec.password_hash_hex.clear();
            rec.token_version = rec.token_version.max(1) + 1;
            let token = sign_token(&secret, &rec.id, &rec.username, rec.token_version);
            (token, rec.to_public())
        };
        self.flush_if_needed()?;
        Ok((token, public))
    }

    pub fn logout_all(&self, account_id: &str) -> Result<()> {
        {
            let mut guard = self.state.write().unwrap();
            let rec = guard
                .accounts
                .get_mut(account_id)
                .ok_or_else(|| anyhow!("账号不存在"))?;
            rec.token_version = rec.token_version.max(1) + 1;
        }
        self.flush_if_needed()?;
        Ok(())
    }

    #[allow(clippy::too_many_arguments)]
    pub fn bind_device(
        &self,
        account_id: &str,
        device_id: &str,
        hostname: &str,
        os_name: &str,
        alias: Option<&str>,
        allow_control: Option<bool>,
        mac_address: Option<&str>,
        installed_apps: Option<Vec<InstalledAppInfo>>,
    ) -> Result<BoundDevice> {
        self.bind_device_full(
            account_id,
            device_id,
            hostname,
            os_name,
            alias,
            allow_control,
            mac_address,
            None,
            None,
            installed_apps,
        )
    }

    #[allow(clippy::too_many_arguments)]
    pub fn bind_device_full(
        &self,
        account_id: &str,
        device_id: &str,
        hostname: &str,
        os_name: &str,
        alias: Option<&str>,
        allow_control: Option<bool>,
        mac_address: Option<&str>,
        wallpaper_b64: Option<&str>,
        hardware: Option<serde_json::Value>,
        installed_apps: Option<Vec<InstalledAppInfo>>,
    ) -> Result<BoundDevice> {
        let device_id = device_id.trim();
        if device_id.is_empty() {
            return Err(anyhow!("device_id 不能为空"));
        }
        let now = now_ms();
        let clean_wallpaper = wallpaper_b64
            .map(str::trim)
            .filter(|s| {
                s.len() <= 400_000
                    && (s.starts_with("data:image/jpeg;base64,")
                        || s.starts_with("data:image/jpg;base64,")
                        || s.starts_with("data:image/png;base64,")
                        || s.starts_with("data:image/webp;base64,"))
            })
            .map(ToString::to_string);
        let bound = {
            let mut guard = self.state.write().unwrap();
            let existing = guard.devices.get(device_id).cloned();
            if let Some(ref ex) = existing {
                if ex.owner_account_id != account_id {
                    return Err(anyhow!("该设备已绑定至其他账号"));
                }
            }
            let short_id = existing
                .as_ref()
                .map(|d| d.short_id.clone())
                .filter(|s| !s.is_empty())
                .unwrap_or_else(|| derive_short_id(device_id));
            let rec = BoundDevice {
                device_id: device_id.to_string(),
                short_id,
                owner_account_id: account_id.to_string(),
                hostname: if hostname.is_empty() {
                    existing
                        .as_ref()
                        .map(|d| d.hostname.clone())
                        .unwrap_or_else(|| "My Device".into())
                } else {
                    hostname.to_string()
                },
                os_name: if os_name.is_empty() {
                    existing
                        .as_ref()
                        .map(|d| d.os_name.clone())
                        .unwrap_or_else(|| "unknown".into())
                } else {
                    os_name.to_string()
                },
                alias: alias
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(ToString::to_string)
                    .or_else(|| existing.as_ref().map(|d| d.alias.clone()).filter(|s| !s.is_empty()))
                    .unwrap_or_else(|| hostname.to_string()),
                mac_address: mac_address
                    .map(str::trim)
                    .map(ToString::to_string)
                    .or_else(|| existing.as_ref().map(|d| d.mac_address.clone()))
                    .unwrap_or_default(),
                allow_control: allow_control
                    .or_else(|| existing.as_ref().map(|d| d.allow_control))
                    .unwrap_or(true),
                is_favorite: existing.as_ref().map(|d| d.is_favorite).unwrap_or(false),
                wallpaper_b64: clean_wallpaper
                    .or_else(|| existing.as_ref().map(|d| d.wallpaper_b64.clone()))
                    .unwrap_or_default(),
                hardware: hardware.or_else(|| existing.as_ref().and_then(|d| d.hardware.clone())),
                installed_apps: installed_apps
                    .map(|v| v.into_iter().take(120).collect())
                    .or_else(|| existing.as_ref().map(|d| d.installed_apps.clone()))
                    .unwrap_or_default(),
                bound_at_ms: existing.as_ref().map(|d| d.bound_at_ms).unwrap_or(now),
                last_seen_ms: now,
            };
            guard.devices.insert(device_id.to_string(), rec.clone());
            rec
        };
        self.flush_if_needed()?;
        Ok(bound)
    }

    /// Resolves either a permanent `QL-...` device ID OR a 9-digit `short_id` into canonical `device_id`.
    pub fn resolve_device_id(&self, raw: &str) -> String {
        let trimmed = raw.trim();
        let digits: String = trimmed.chars().filter(|c| c.is_ascii_digit()).collect();
        let guard = self.state.read().unwrap();
        if guard.devices.contains_key(trimmed) {
            return trimmed.to_string();
        }
        if digits.len() == 9 {
            if let Some(d) = guard.devices.values().find(|d| d.short_id == digits) {
                return d.device_id.clone();
            }
        }
        trimmed.to_string()
    }

    pub fn update_device(
        &self,
        account_id: &str,
        raw_device_id: &str,
        alias: Option<String>,
        allow_control: Option<bool>,
        mac_address: Option<String>,
        is_favorite: Option<bool>,
    ) -> Result<BoundDevice> {
        let device_id = self.resolve_device_id(raw_device_id);
        let updated = {
            let mut guard = self.state.write().unwrap();
            let dev = guard
                .devices
                .get_mut(&device_id)
                .ok_or_else(|| anyhow!("设备不存在"))?;
            if dev.owner_account_id != account_id {
                return Err(anyhow!("无权修改其他账号下的设备"));
            }
            if let Some(a) = alias {
                dev.alias = a.trim().to_string();
            }
            if let Some(allow) = allow_control {
                dev.allow_control = allow;
            }
            if let Some(mac) = mac_address {
                dev.mac_address = mac.trim().to_string();
            }
            if let Some(fav) = is_favorite {
                dev.is_favorite = fav;
            }
            dev.clone()
        };
        self.flush_if_needed()?;
        Ok(updated)
    }

    pub fn unbind_device(&self, account_id: &str, raw_device_id: &str) -> Result<(bool, String)> {
        let device_id = self.resolve_device_id(raw_device_id);
        let removed = {
            let mut guard = self.state.write().unwrap();
            match guard.devices.get(&device_id) {
                Some(d) if d.owner_account_id == account_id => {
                    guard.devices.remove(&device_id);
                    true
                }
                Some(_) => return Err(anyhow!("无权解绑其他账号下的设备")),
                None => false,
            }
        };
        if removed {
            self.flush_if_needed()?;
        }
        Ok((removed, device_id))
    }

    pub fn touch_device_online(&self, device_id: &str, hostname: &str, os_name: &str) {
        let mut changed = false;
        {
            let mut guard = self.state.write().unwrap();
            if let Some(dev) = guard.devices.get_mut(device_id) {
                dev.last_seen_ms = now_ms();
                if !hostname.is_empty() {
                    dev.hostname = hostname.to_string();
                }
                if !os_name.is_empty() {
                    dev.os_name = os_name.to_string();
                }
                changed = true;
            }
        }
        if changed {
            let _ = self.flush_if_needed();
        }
    }

    pub fn devices_for_account(&self, account_id: &str) -> Vec<BoundDevice> {
        let guard = self.state.read().unwrap();
        let mut out: Vec<BoundDevice> = guard
            .devices
            .values()
            .filter(|d| d.owner_account_id == account_id)
            .cloned()
            .collect();
        out.sort_by(|a, b| a.bound_at_ms.cmp(&b.bound_at_ms));
        out
    }

    /// Returns `true` if both `device_a` and `device_b` are bound to the exact same account.
    /// Unbound hosts retain assist-code access; bound devices honor the owner's setting.
    pub fn device_allows_control(&self, device_id: &str) -> bool {
        self.state.read().unwrap().devices.get(device_id)
            .is_none_or(|device| device.allow_control)
    }

    pub fn are_same_account(&self, device_a: &str, device_b: &str) -> bool {
        let guard = self.state.read().unwrap();
        match (guard.devices.get(device_a), guard.devices.get(device_b)) {
            (Some(a), Some(b)) => a.owner_account_id == b.owner_account_id,
            _ => false,
        }
    }
}

fn normalize_username(raw: &str) -> Result<String> {
    let u = raw.trim().to_ascii_lowercase();
    if u.len() < 3 || u.len() > 64 {
        return Err(anyhow!("账号长度需为 3~64 个字符"));
    }
    if !u
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || matches!(c, '@' | '.' | '_' | '-' | '+'))
    {
        return Err(anyhow!("账号仅支持字母、数字及 @ . _ - +"));
    }
    Ok(u)
}

fn hash_password_argon2id(password: &str) -> Result<String> {
    let salt = SaltString::generate(&mut rand::rngs::OsRng);
    let argon2 = Argon2::default();
    let hash = argon2
        .hash_password(password.as_bytes(), &salt)
        .map_err(|e| anyhow!("密码哈希失败: {e}"))?;
    Ok(hash.to_string())
}

fn verify_account_password(rec: &AccountRecord, password: &str) -> (bool, bool) {
    if let Some(ref phc) = rec.password_phc {
        let Ok(parsed) = PasswordHash::new(phc) else {
            return (false, false);
        };
        let ok = Argon2::default()
            .verify_password(password.as_bytes(), &parsed)
            .is_ok();
        return (ok, false);
    }
    let salt = hex::decode(&rec.password_salt_hex).unwrap_or_default();
    let expected = hex::decode(&rec.password_hash_hex).unwrap_or_default();
    if expected.len() != 32 {
        return (false, false);
    }
    let actual = hash_password_legacy(&salt, password);
    let ok = ct_eq_32(&actual, expected.as_slice().try_into().unwrap());
    (ok, ok)
}

fn hash_password_legacy(salt: &[u8], password: &str) -> [u8; 32] {
    let mut cur = *blake3::hash(&[b"qlink-pw-v1:", salt, b":", password.as_bytes()].concat())
        .as_bytes();
    for _ in 0..HASH_ROUNDS {
        let mut h = blake3::Hasher::new();
        h.update(&cur);
        h.update(salt);
        cur = *h.finalize().as_bytes();
    }
    cur
}

fn ct_eq_32(a: &[u8; 32], b: &[u8; 32]) -> bool {
    let mut diff = 0u8;
    for i in 0..32 {
        diff |= a[i] ^ b[i];
    }
    diff == 0
}

fn decode_secret(hex_str: &str) -> [u8; 32] {
    let bytes = hex::decode(hex_str).unwrap_or_else(|_| vec![0u8; 32]);
    let mut key = [0u8; 32];
    let n = bytes.len().min(32);
    key[..n].copy_from_slice(&bytes[..n]);
    key
}

fn derive_short_id(device_id: &str) -> String {
    let h = blake3::hash(format!("qlink-short-id:{device_id}").as_bytes());
    let b = h.as_bytes();
    let n = u32::from_be_bytes([b[0], b[1], b[2], b[3]]);
    format!("{}", 100_000_000 + (n % 899_999_999))
}

fn sign_token(secret: &[u8; 32], uid: &str, username: &str, token_version: u64) -> String {
    sign_token_with_sid(secret, uid, username, token_version).0
}

fn sign_token_with_sid(
    secret: &[u8; 32],
    uid: &str,
    username: &str,
    token_version: u64,
) -> (String, String, u64) {
    let mut sid_bytes = [0u8; 12];
    rand::RngCore::fill_bytes(&mut rand::thread_rng(), &mut sid_bytes);
    let sid = hex::encode(sid_bytes);
    let exp = now_secs() + TOKEN_TTL_SECS;
    let tok = sign_token_preserving_sid(secret, uid, username, token_version, &sid);
    (tok, sid, exp)
}

fn sign_token_preserving_sid(
    secret: &[u8; 32],
    uid: &str,
    username: &str,
    token_version: u64,
    sid: &str,
) -> String {
    let claims = TokenClaims {
        uid: uid.to_string(),
        u: username.to_string(),
        tv: token_version,
        sid: sid.to_string(),
        exp: now_secs() + TOKEN_TTL_SECS,
    };
    let payload_b64 = BASE64URL_NOPAD.encode(&serde_json::to_vec(&claims).unwrap());
    let mac = blake3::keyed_hash(secret, payload_b64.as_bytes());
    format!("QLT1.{payload_b64}.{}", hex::encode(mac.as_bytes()))
}

// Minimal zero-dep RFC 3174 SHA-1 + RFC 2104 HMAC-SHA1 for standard RFC 6238 TOTP (Google Auth/1Password).
fn sha1_digest(msg: &[u8]) -> [u8; 20] {
    let mut h: [u32; 5] = [0x67452301, 0xEFCDAB89, 0x98BADCFE, 0x10325476, 0xC3D2E1F0];
    let bit_len = (msg.len() as u64) * 8;
    let mut padded = msg.to_vec();
    padded.push(0x80);
    while (padded.len() % 64) != 56 {
        padded.push(0);
    }
    padded.extend_from_slice(&bit_len.to_be_bytes());
    for chunk in padded.chunks_exact(64) {
        let mut w = [0u32; 80];
        for i in 0..16 {
            w[i] = u32::from_be_bytes([
                chunk[i * 4],
                chunk[i * 4 + 1],
                chunk[i * 4 + 2],
                chunk[i * 4 + 3],
            ]);
        }
        for i in 16..80 {
            w[i] = (w[i - 3] ^ w[i - 8] ^ w[i - 14] ^ w[i - 16]).rotate_left(1);
        }
        let (mut a, mut b, mut c, mut d, mut e) = (h[0], h[1], h[2], h[3], h[4]);
        for (i, &wi) in w.iter().enumerate() {
            let (f, k) = match i {
                0..=19 => ((b & c) | ((!b) & d), 0x5A827999u32),
                20..=39 => (b ^ c ^ d, 0x6ED9EBA1u32),
                40..=59 => ((b & c) | (b & d) | (c & d), 0x8F1BBCDCu32),
                _ => (b ^ c ^ d, 0xCA62C1D6u32),
            };
            let temp = a
                .rotate_left(5)
                .wrapping_add(f)
                .wrapping_add(e)
                .wrapping_add(k)
                .wrapping_add(wi);
            e = d;
            d = c;
            c = b.rotate_left(30);
            b = a;
            a = temp;
        }
        h[0] = h[0].wrapping_add(a);
        h[1] = h[1].wrapping_add(b);
        h[2] = h[2].wrapping_add(c);
        h[3] = h[3].wrapping_add(d);
        h[4] = h[4].wrapping_add(e);
    }
    let mut out = [0u8; 20];
    for (i, word) in h.iter().enumerate() {
        out[i * 4..i * 4 + 4].copy_from_slice(&word.to_be_bytes());
    }
    out
}

fn hmac_sha1(key: &[u8], data: &[u8]) -> [u8; 20] {
    let mut k_block = [0u8; 64];
    if key.len() > 64 {
        k_block[..20].copy_from_slice(&sha1_digest(key));
    } else {
        k_block[..key.len()].copy_from_slice(key);
    }
    let mut i_pad = Vec::with_capacity(64 + data.len());
    let mut o_pad = Vec::with_capacity(64 + 20);
    for &b in &k_block {
        i_pad.push(b ^ 0x36);
        o_pad.push(b ^ 0x5c);
    }
    i_pad.extend_from_slice(data);
    o_pad.extend_from_slice(&sha1_digest(&i_pad));
    sha1_digest(&o_pad)
}

pub fn totp_code_at(secret_raw: &[u8], unix_secs: u64) -> u32 {
    let step = unix_secs / 30;
    let mac = hmac_sha1(secret_raw, &step.to_be_bytes());
    let offset = (mac[19] & 0x0f) as usize;
    let bin = ((u32::from(mac[offset] & 0x7f)) << 24)
        | ((u32::from(mac[offset + 1])) << 16)
        | ((u32::from(mac[offset + 2])) << 8)
        | u32::from(mac[offset + 3]);
    bin % 1_000_000
}

pub fn verify_totp_b32(secret_b32: &str, code: &str, now_secs: u64) -> bool {
    if code.len() != 6 || !code.bytes().all(|b| b.is_ascii_digit()) {
        return false;
    }
    let Ok(expected_num) = code.parse::<u32>() else {
        return false;
    };
    let clean = secret_b32.trim().to_ascii_uppercase();
    let Ok(secret_raw) = data_encoding::BASE32_NOPAD.decode(clean.as_bytes()) else {
        return false;
    };
    for delta in [-30i64, 0, 30] {
        let t = now_secs.saturating_add_signed(delta);
        if totp_code_at(&secret_raw, t) == expected_num {
            return true;
        }
    }
    false
}

fn parse_and_verify_token(secret: &[u8; 32], token: &str) -> Option<TokenClaims> {
    let mut parts = token.trim().split('.');
    if parts.next()? != "QLT1" {
        return None;
    }
    let payload_b64 = parts.next()?;
    let mac_hex = parts.next()?;
    if parts.next().is_some() {
        return None;
    }
    let mac_bytes = hex::decode(mac_hex).ok()?;
    if mac_bytes.len() != 32 {
        return None;
    }
    let expected = blake3::keyed_hash(secret, payload_b64.as_bytes());
    let got: [u8; 32] = mac_bytes.try_into().ok()?;
    if !ct_eq_32(expected.as_bytes(), &got) {
        return None;
    }
    let raw = BASE64URL_NOPAD.decode(payload_b64.as_bytes()).ok()?;
    serde_json::from_slice(&raw).ok()
}

fn atomic_write(path: &Path, bytes: &[u8]) -> Result<()> {
    let tmp = path.with_extension("json.tmp");
    std::fs::write(&tmp, bytes)?;
    if path.exists() {
        let _ = std::fs::remove_file(path);
    }
    std::fs::rename(&tmp, path)?;
    Ok(())
}

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as u64
}

fn now_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn account_register_login_and_same_account_device_binding() {
        let store = AccountStore::open(None).unwrap();
        let (tok, user) = store
            .register("alice@qlink.io", "secret123", Some("Alice"))
            .unwrap();
        assert_eq!(user.username, "alice@qlink.io");
        assert!(store.verify_token(&tok).is_some());

        // Wrong password rejected
        assert!(store.login("alice@qlink.io", "wrongpass").is_err());
        let (tok2, _) = store.login("ALICE@QLINK.IO", "secret123").unwrap();
        assert_eq!(store.verify_token(&tok2).unwrap().id, user.id);

        // Bind PC & iPhone under same account
        store
            .bind_device(&user.id, "QL-HOST-1111", "Workstation", "windows", Some("主力台式机"), Some(true), Some("AA:BB:CC:DD:EE:FF"), None)
            .unwrap();
        store
            .bind_device(&user.id, "QL-IPHONE-2222", "Alice iPhone", "ios", None, Some(false), None, None)
            .unwrap();

        assert!(store.are_same_account("QL-HOST-1111", "QL-IPHONE-2222"));
        assert!(!store.are_same_account("QL-HOST-1111", "QL-STRANGER-9999"));
        assert_eq!(store.devices_for_account(&user.id).len(), 2);

        // Red-team: another user cannot hijack an already-bound device
        let (bob_tok, bob) = store.register("bob@qlink.io", "bobpass123", None).unwrap();
        assert!(store.verify_token(&bob_tok).is_some());
        assert!(!bob.is_admin);
        assert!(store
            .bind_device(&bob.id, "QL-HOST-1111", "Evil", "linux", None, None, None, None)
            .is_err());

        // Admin account verification (strictly driven by backend env `QLINK_ADMIN_EMAILS`)
        std::env::set_var("QLINK_ADMIN_EMAILS", "admin@qlink.io");
        let (_, admin) = store.register("admin@qlink.io", "adminpass123", Some("Admin")).unwrap();
        assert!(admin.is_admin);
        std::env::remove_var("QLINK_ADMIN_EMAILS");

        // Brute-force lockout after 5 consecutive wrong passwords
        let (_, _) = store.register("locktest@qlink.io", "correctpass123", None).unwrap();
        for _ in 0..5 {
            assert!(store.login("locktest@qlink.io", "wrongpass").is_err());
        }
        let locked_err = store.login("locktest@qlink.io", "correctpass123").unwrap_err();
        assert!(locked_err.to_string().contains("锁定"));

        // Password change revokes old token immediately via token_version bump
        let (tok3, _) = store
            .change_password(&user.id, "secret123", "newsecret456")
            .unwrap();
        assert!(store.verify_token(&tok).is_none());
        assert!(store.verify_token(&tok2).is_none());
        assert!(store.verify_token(&tok3).is_some());

        // Logout-all revokes current token
        store.logout_all(&user.id).unwrap();
        assert!(store.verify_token(&tok3).is_none());

        // Relay policy toggle persists cleanly across restarts
        let policy_path = std::env::temp_dir().join(format!(
            "qlink-relay-policy-test-{}.json",
            now_ms()
        ));
        let disk_store = AccountStore::open(Some(policy_path.clone())).unwrap();
        assert!(disk_store.allow_pure_relay());
        assert!(!disk_store.set_allow_pure_relay(false).unwrap());
        let reopened = AccountStore::open(Some(policy_path.clone())).unwrap();
        assert!(!reopened.allow_pure_relay());
        assert!(reopened.set_allow_pure_relay(true).unwrap());
        let _ = std::fs::remove_file(&policy_path);
    }

    #[test]
    fn rfc6238_totp_and_single_session_revocation() {
        // RFC 6238 official SHA-1 test vector: secret="12345678901234567890", T=59 -> 94287082 -> 6-digit 287082
        assert_eq!(totp_code_at(b"12345678901234567890", 59), 287082);

        let store = AccountStore::open(None).unwrap();
        let (_, user) = store.register("bob@qlink.io", "Password123!", None).unwrap();

        // Two distinct login sessions; revoking session 1 must NOT invalidate session 2
        let (tok_a, _) = store.login("bob@qlink.io", "Password123!").unwrap();
        let (tok_b, _) = store.login("bob@qlink.io", "Password123!").unwrap();
        let sessions = store.list_sessions(&user.id);
        assert_eq!(sessions.len(), 2);
        assert!(store.revoke_session(&user.id, &sessions[0].sid).unwrap());
        assert!(store.verify_token(&tok_a).is_none());
        assert!(store.verify_token(&tok_b).is_some());

        // Setup + confirm TOTP 2FA -> password-only login fails closed, valid TOTP succeeds
        let (secret_b32, uri) = store.setup_totp(&user.id).unwrap();
        assert!(uri.starts_with("otpauth://totp/Qlink:"));
        let raw_secret = data_encoding::BASE32_NOPAD.decode(secret_b32.as_bytes()).unwrap();
        let valid_code = format!("{:06}", totp_code_at(&raw_secret, now_secs()));
        store.confirm_totp(&user.id, &valid_code).unwrap();

        let err = store.login("bob@qlink.io", "Password123!").unwrap_err();
        assert!(err.to_string().contains("TOTP_REQUIRED"), "got: {err}");
        let (tok_2fa, _) = store
            .login_with_totp("bob@qlink.io", "Password123!", Some(&valid_code))
            .unwrap();
        assert!(store.verify_token(&tok_2fa).is_some());
    }
}
