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
const TOKEN_TTL_SECS: u64 = 12 * 3600; // 12-hour access token (rotatable via /api/auth/refresh)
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
    pub created_at_ms: u64,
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

        let (matched_id, needs_upgrade, token, public) = {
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
            let secret = decode_secret(&guard.server_secret_hex);
            let token = sign_token(&secret, &rec.id, &rec.username, rec.token_version.max(1));
            (rec.id.clone(), legacy_upgrade, token, rec.to_public())
        };

        // Reset failure counter on valid login
        self.login_failures.lock().unwrap().remove(&username);

        // Transparently migrate legacy BLAKE3 hash -> Argon2id on successful login
        if needs_upgrade {
            if let Ok(phc) = hash_password_argon2id(password) {
                {
                    let mut guard = self.state.write().unwrap();
                    if let Some(rec) = guard.accounts.get_mut(&matched_id) {
                        rec.password_phc = Some(phc);
                        rec.password_salt_hex.clear();
                        rec.password_hash_hex.clear();
                    }
                }
                let _ = self.flush_if_needed();
            }
        }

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
        let fresh = sign_token(&secret, &rec.id, &rec.username, rec.token_version.max(1));
        Some((fresh, rec.to_public()))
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
    let claims = TokenClaims {
        uid: uid.to_string(),
        u: username.to_string(),
        tv: token_version,
        exp: now_secs() + TOKEN_TTL_SECS,
    };
    let payload_b64 = BASE64URL_NOPAD.encode(&serde_json::to_vec(&claims).unwrap());
    let mac = blake3::keyed_hash(secret, payload_b64.as_bytes());
    format!("QLT1.{payload_b64}.{}", hex::encode(mac.as_bytes()))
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
}
