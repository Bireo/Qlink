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
use std::sync::{Arc, Condvar, Mutex, RwLock};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

/// Feature switch `QLINK_S6_HUB_ASYNC_STORE` (default ON; set `=0` to revert to legacy inline sync flush).
pub fn async_store_enabled() -> bool {
    std::env::var("QLINK_S6_HUB_ASYNC_STORE")
        .map(|v| {
            let t = v.trim();
            t != "0" && !t.eq_ignore_ascii_case("false")
        })
        .unwrap_or(true)
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
struct DeviceStaticAssets {
    #[serde(default)]
    device_id: String,
    #[serde(default)]
    wallpaper_b64: String,
    #[serde(default)]
    app_icons: HashMap<String, String>,
    #[serde(skip)]
    hash: String,
}

#[derive(Clone, Debug, Default, Serialize)]
pub struct DeviceAssetsPayload {
    pub device_id: String,
    pub assets_hash: String,
    pub wallpaper_b64: String,
    pub installed_apps: Vec<InstalledAppInfo>,
}

fn compute_static_assets_hash(wallpaper_b64: &str, app_icons: &HashMap<String, String>) -> String {
    if wallpaper_b64.is_empty() && app_icons.is_empty() {
        return String::new();
    }
    let mut hasher = blake3::Hasher::new();
    hasher.update(wallpaper_b64.as_bytes());
    hasher.update(b"\x1f");
    let mut keys: Vec<&String> = app_icons.keys().collect();
    keys.sort();
    for k in keys {
        hasher.update(k.as_bytes());
        hasher.update(b"\x1e");
        if let Some(v) = app_icons.get(k) {
            hasher.update(v.as_bytes());
        }
        hasher.update(b"\x1f");
    }
    hasher.finalize().to_hex()[..16].to_string()
}

fn app_icon_key(app: &InstalledAppInfo) -> String {
    format!("{}\0{}", app.name, app.target)
}

fn strip_device_assets(dev: &mut BoundDevice) -> Option<DeviceStaticAssets> {
    let wallpaper = std::mem::take(&mut dev.wallpaper_b64);
    let mut app_icons = HashMap::new();
    for app in &mut dev.installed_apps {
        if !app.icon.is_empty() {
            app_icons.insert(app_icon_key(app), std::mem::take(&mut app.icon));
        }
    }
    if wallpaper.is_empty() && app_icons.is_empty() {
        None
    } else {
        let hash = compute_static_assets_hash(&wallpaper, &app_icons);
        Some(DeviceStaticAssets {
            device_id: dev.device_id.clone(),
            wallpaper_b64: wallpaper,
            app_icons,
            hash,
        })
    }
}

fn hydrate_device(dev: &mut BoundDevice, assets: &HashMap<String, DeviceStaticAssets>) {
    if let Some(a) = assets.get(&dev.device_id) {
        if !a.wallpaper_b64.is_empty() {
            dev.wallpaper_b64 = a.wallpaper_b64.clone();
        }
        if !a.app_icons.is_empty() {
            for app in &mut dev.installed_apps {
                if app.icon.is_empty() {
                    if let Some(ic) = a.app_icons.get(&app_icon_key(app)) {
                        app.icon = ic.clone();
                    }
                }
            }
        }
    }
}

fn assets_dir_for(store_path: &Path) -> PathBuf {
    let parent = store_path.parent().unwrap_or_else(|| Path::new("."));
    parent.join("device_assets")
}

fn asset_file_for(store_path: &Path, device_id: &str) -> PathBuf {
    let hash = blake3::hash(device_id.as_bytes()).to_hex();
    assets_dir_for(store_path).join(format!("{hash}.json"))
}

fn flush_core_state(
    path: &Path,
    state: &RwLock<PersistedState>,
    flush_lock: &Mutex<()>,
    compact: bool,
) -> Result<()> {
    let _flush_guard = flush_lock.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(parent) = path.parent() {
        if !parent.as_os_str().is_empty() {
            std::fs::create_dir_all(parent)?;
        }
    }
    let bytes = {
        let guard = state.read().unwrap_or_else(|e| e.into_inner());
        if compact {
            serde_json::to_vec(&*guard)?
        } else {
            serde_json::to_string_pretty(&*guard)?.into_bytes()
        }
    };
    atomic_write_mode(path, &bytes, true)
}

const HASH_ROUNDS: usize = 10_000;
const TOKEN_TTL_SECS: u64 = 30 * 24 * 3600; // 30-day persistent access token (rotatable via /api/auth/refresh, revocable per sid)
const MAX_LOGIN_FAILURES: u32 = 5;
const ACCOUNT_LOCKOUT_SECS: u64 = 15 * 60;

/// Admin identity: strictly driven by `QLINK_ADMIN_EMAILS` (comma-separated list).
/// Never falls back to a hardcoded email (`SEC-04`).
pub fn is_admin_identity(username: &str, email: &str) -> bool {
    let Some(raw) = std::env::var("QLINK_ADMIN_EMAILS")
        .ok()
        .filter(|s| !s.trim().is_empty())
    else {
        return false;
    };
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
    #[serde(default)]
    pub has_password: bool,
    #[serde(default)]
    pub recovery_codes_remaining: usize,
    pub created_at_ms: u64,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct AccountSessionInfo {
    pub sid: String,
    #[serde(default)]
    pub device_id: Option<String>,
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
    pending_totp_secret_b32: Option<String>,
    #[serde(default)]
    totp_enabled: bool,
    #[serde(default)]
    last_totp_step: Option<u64>,
    #[serde(default)]
    recovery_code_hashes: Vec<String>,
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
        let is_admin = self.email_verified && is_admin_identity(&self.username, &resolved_email);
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
            has_password: self.password_phc.as_deref().map_or(false, |s| !s.is_empty())
                || !self.password_hash_hex.is_empty(),
            recovery_codes_remaining: self.recovery_code_hashes.len(),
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

fn parse_env_bool(key: &str, default: bool) -> bool {
    std::env::var(key)
        .map(|v| matches!(v.trim().to_ascii_lowercase().as_str(), "1" | "true" | "on" | "yes"))
        .unwrap_or(default)
}

fn default_allow_pure_relay() -> bool {
    false
}

fn default_allow_cf_relay() -> bool {
    parse_env_bool("QLINK_ALLOW_CF_RELAY", false)
}

#[derive(Clone, Debug, Serialize, Deserialize)]
struct PersistedState {
    server_secret_hex: String,
    accounts: HashMap<String, AccountRecord>,
    /// Keyed by `device_id` (1 device belongs to at most 1 owner account at a time).
    devices: HashMap<String, BoundDevice>,
    #[serde(default = "default_allow_pure_relay")]
    allow_pure_relay: bool,
    #[serde(default = "default_allow_cf_relay")]
    allow_cf_relay: bool,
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

use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

pub struct AccountStore {
    path: Option<PathBuf>,
    state: Arc<RwLock<PersistedState>>,
    /// Stage 6 (QLK-047): Static heavy blobs (wallpapers + app icons) split out of `accounts.json`
    /// into per-device sidecar files so core state stays <300KB even at 500+ bound devices.
    assets: RwLock<HashMap<String, DeviceStaticAssets>>,
    async_mode: bool,
    /// M-04: Lock-free cache read on UDP/WS relay hot paths (zero RwLock contention).
    allow_pure_relay_cached: AtomicBool,
    /// Independent Cloudflare Workers edge relay switch (lock-free hot-path cache).
    allow_cf_relay_cached: AtomicBool,
    /// M-03: Serializes disk serialization + atomic_write so concurrent mutations never race on `.tmp`.
    flush_lock: Arc<Mutex<()>>,
    flush_dirty: Arc<AtomicBool>,
    flush_stop: Arc<AtomicBool>,
    flush_wakeup: Arc<(Mutex<bool>, Condvar)>,
    flusher_thread: Mutex<Option<std::thread::JoinHandle<()>>>,
    login_failures: Mutex<HashMap<String, LoginFailureState>>,
}

impl Drop for AccountStore {
    fn drop(&mut self) {
        self.flush_stop.store(true, Ordering::Release);
        {
            let (lock, cv) = &*self.flush_wakeup;
            if let Ok(mut woken) = lock.lock() {
                *woken = true;
                cv.notify_all();
            }
        }
        if let Some(handle) = self
            .flusher_thread
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .take()
        {
            let _ = handle.join();
        }
        if self.flush_dirty.swap(false, Ordering::AcqRel) {
            if let Some(ref path) = self.path {
                let _ = flush_core_state(path, &self.state, &self.flush_lock, self.async_mode);
            }
        }
    }
}

impl AccountStore {
    pub(crate) fn storage_path(&self) -> Option<&PathBuf> {
        self.path.as_ref()
    }

    pub fn open(path: Option<PathBuf>) -> Result<Self> {
        let async_mode = async_store_enabled();
        let mut assets_map: HashMap<String, DeviceStaticAssets> = HashMap::new();
        let mut migrated_assets: Vec<DeviceStaticAssets> = Vec::new();
        let mut state = if let Some(ref p) = path {
            if p.exists() {
                let raw = std::fs::read_to_string(p)?;
                serde_json::from_str::<PersistedState>(&raw)?
            } else {
                Self::fresh_state()
            }
        } else {
            Self::fresh_state()
        };

        if async_mode {
            if let Some(ref p) = path {
                let adir = assets_dir_for(p);
                if let Ok(entries) = std::fs::read_dir(&adir) {
                    for ent in entries.flatten() {
                        if ent.path().extension().and_then(|e| e.to_str()) == Some("json") {
                            if let Ok(raw) = std::fs::read(ent.path()) {
                                if let Ok(mut asset) = serde_json::from_slice::<DeviceStaticAssets>(&raw)
                                {
                                    if !asset.device_id.is_empty() {
                                        asset.hash = compute_static_assets_hash(
                                            &asset.wallpaper_b64,
                                            &asset.app_icons,
                                        );
                                        assets_map.insert(asset.device_id.clone(), asset);
                                    }
                                }
                            }
                        }
                    }
                }
            }
            for dev in state.devices.values_mut() {
                if let Some(extracted) = strip_device_assets(dev) {
                    assets_map.insert(extracted.device_id.clone(), extracted.clone());
                    migrated_assets.push(extracted);
                }
            }
            if !migrated_assets.is_empty() {
                if let Some(ref p) = path {
                    let adir = assets_dir_for(p);
                    let _ = std::fs::create_dir_all(&adir);
                    for asset in &migrated_assets {
                        if let Ok(bytes) = serde_json::to_vec(asset) {
                            let _ = atomic_write_mode(
                                &asset_file_for(p, &asset.device_id),
                                &bytes,
                                false,
                            );
                        }
                    }
                }
            }
        }

        let initial_relay = state.allow_pure_relay;
        let initial_cf_relay = state.allow_cf_relay;
        let state_arc = Arc::new(RwLock::new(state));
        let flush_lock = Arc::new(Mutex::new(()));
        let flush_dirty = Arc::new(AtomicBool::new(false));
        let flush_stop = Arc::new(AtomicBool::new(false));
        let flush_wakeup = Arc::new((Mutex::new(false), Condvar::new()));

        let flusher_handle = if async_mode {
            path.as_ref().and_then(|p| {
                let bg_path = p.clone();
                let bg_state = state_arc.clone();
                let bg_lock = flush_lock.clone();
                let bg_dirty = flush_dirty.clone();
                let bg_stop = flush_stop.clone();
                let bg_wake = flush_wakeup.clone();
                std::thread::Builder::new()
                    .name("qlink-hub-store-flusher".into())
                    .spawn(move || {
                        let coalesce_window = Duration::from_millis(1500);
                        loop {
                            {
                                let (lock, cv) = &*bg_wake;
                                let mut woken = lock.lock().unwrap_or_else(|e| e.into_inner());
                                while !*woken
                                    && !bg_dirty.load(Ordering::Acquire)
                                    && !bg_stop.load(Ordering::Acquire)
                                {
                                    woken = cv.wait(woken).unwrap_or_else(|e| e.into_inner());
                                }
                                *woken = false;
                            }
                            if bg_stop.load(Ordering::Acquire) {
                                break;
                            }
                            // Coalesce burst reconnects (e.g., 500 hosts) into a single disk write.
                            let (lock, cv) = &*bg_wake;
                            let guard = lock.lock().unwrap_or_else(|e| e.into_inner());
                            let _ = cv.wait_timeout_while(guard, coalesce_window, |_| {
                                !bg_stop.load(Ordering::Acquire)
                            });
                            if bg_dirty.swap(false, Ordering::AcqRel) {
                                let _ = flush_core_state(&bg_path, &bg_state, &bg_lock, true);
                            }
                            if bg_stop.load(Ordering::Acquire) {
                                break;
                            }
                        }
                    })
                    .ok()
            })
        } else {
            None
        };

        let store = Self {
            path,
            state: state_arc,
            assets: RwLock::new(assets_map),
            async_mode,
            allow_pure_relay_cached: AtomicBool::new(initial_relay),
            allow_cf_relay_cached: AtomicBool::new(initial_cf_relay),
            flush_lock,
            flush_dirty,
            flush_stop,
            flush_wakeup,
            flusher_thread: Mutex::new(flusher_handle),
            login_failures: Mutex::new(HashMap::new()),
        };
        store.flush_if_needed()?;
        Ok(store)
    }

    fn fresh_state() -> PersistedState {
        let mut secret = [0u8; 32];
        rand::rngs::OsRng.fill_bytes(&mut secret);
        let allow_pure_relay =
            parse_env_bool("QLINK_ALLOW_PURE_RELAY", default_allow_pure_relay());
        let allow_cf_relay = default_allow_cf_relay();
        PersistedState {
            server_secret_hex: hex::encode(secret),
            accounts: HashMap::new(),
            devices: HashMap::new(),
            allow_pure_relay,
            allow_cf_relay,
        }
    }

    pub fn allow_pure_relay(&self) -> bool {
        self.allow_pure_relay_cached.load(Ordering::Relaxed)
    }

    pub fn set_allow_pure_relay(&self, allow: bool) -> Result<bool> {
        let (pure, _) = self.set_relay_policy(Some(allow), None)?;
        Ok(pure)
    }

    pub fn allow_cf_relay(&self) -> bool {
        self.allow_cf_relay_cached.load(Ordering::Relaxed)
    }

    pub fn set_allow_cf_relay(&self, allow: bool) -> Result<bool> {
        let (_, cf) = self.set_relay_policy(None, Some(allow))?;
        Ok(cf)
    }

    pub fn set_relay_policy(
        &self,
        allow_pure_relay: Option<bool>,
        allow_cf_relay: Option<bool>,
    ) -> Result<(bool, bool)> {
        let (pure, cf) = {
            let mut guard = self.state.write().unwrap_or_else(|e| e.into_inner());
            if let Some(v) = allow_pure_relay {
                guard.allow_pure_relay = v;
            }
            if let Some(v) = allow_cf_relay {
                guard.allow_cf_relay = v;
            }
            (guard.allow_pure_relay, guard.allow_cf_relay)
        };
        if let Some(v) = allow_pure_relay {
            self.allow_pure_relay_cached.store(v, Ordering::Release);
        }
        if let Some(v) = allow_cf_relay {
            self.allow_cf_relay_cached.store(v, Ordering::Release);
        }
        self.flush_if_needed()?;
        Ok((pure, cf))
    }

    fn flush_if_needed(&self) -> Result<()> {
        let Some(ref path) = self.path else {
            return Ok(());
        };
        self.flush_dirty.store(false, Ordering::Release);
        flush_core_state(path, &self.state, &self.flush_lock, self.async_mode)
    }

    fn schedule_coalesced_flush(&self) {
        if self.path.is_none() {
            return;
        }
        if !self.async_mode {
            let _ = self.flush_if_needed();
            return;
        }
        self.flush_dirty.store(true, Ordering::Release);
        let (lock, cv) = &*self.flush_wakeup;
        if let Ok(mut woken) = lock.lock() {
            *woken = true;
            cv.notify_one();
        }
    }

    fn persist_device_assets(&self, asset: &DeviceStaticAssets) {
        if !self.async_mode {
            return;
        }
        let Some(ref path) = self.path else {
            return;
        };
        let adir = assets_dir_for(path);
        let _ = std::fs::create_dir_all(&adir);
        if let Ok(bytes) = serde_json::to_vec(asset) {
            let _ = atomic_write_mode(&asset_file_for(path, &asset.device_id), &bytes, true);
        }
    }

    fn remove_device_assets(&self, device_ids: &[String]) {
        if device_ids.is_empty() {
            return;
        }
        {
            let mut ag = self.assets.write().unwrap_or_else(|e| e.into_inner());
            for id in device_ids {
                ag.remove(id);
            }
        }
        if let Some(ref path) = self.path {
            for id in device_ids {
                let _ = std::fs::remove_file(asset_file_for(path, id));
            }
        }
    }

    /// M-10: Permanently deletes an account, all its bound devices, and persists immediately.
    pub fn delete_account(&self, account_id: &str) -> Result<usize> {
        let removed_ids: Vec<String> = {
            let mut guard = self.state.write().unwrap_or_else(|e| e.into_inner());
            if guard.accounts.remove(account_id).is_none() {
                return Err(anyhow!("账号不存在"));
            }
            let ids: Vec<String> = guard
                .devices
                .iter()
                .filter(|(_, d)| d.owner_account_id == account_id)
                .map(|(k, _)| k.clone())
                .collect();
            guard.devices.retain(|_, d| d.owner_account_id != account_id);
            ids
        };
        let removed_devices = removed_ids.len();
        self.remove_device_assets(&removed_ids);
        self.flush_if_needed()?;
        Ok(removed_devices)
    }

    /// M-25: Periodically prunes expired login-failure lockouts to prevent unbounded memory growth.
    pub fn prune_login_failures(&self) {
        let now = now_secs();
        let mut fails = self.login_failures.lock().unwrap_or_else(|e| e.into_inner());
        let len = fails.len();
        fails.retain(|_, st| st.locked_until_secs > now || (st.failures > 0 && len < 4096));
        if fails.len() > 8192 {
            fails.retain(|_, st| st.locked_until_secs > now);
        }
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
            pending_totp_secret_b32: None,
            totp_enabled: false,
            last_totp_step: None,
            recovery_code_hashes: Vec::new(),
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
        self.ensure_account_for_otp_with_totp(normalized_target, is_email, plain_phone, None)
    }

    pub fn ensure_account_for_otp_with_totp(
        &self,
        normalized_target: &str,
        is_email: bool,
        plain_phone: Option<&str>,
        totp_code: Option<&str>,
    ) -> Result<(String, AccountPublic)> {
        self.ensure_account_for_otp_with_totp_and_device(
            normalized_target,
            is_email,
            plain_phone,
            totp_code,
            None,
        )
    }

    pub fn ensure_account_for_otp_with_totp_and_device(
        &self,
        normalized_target: &str,
        is_email: bool,
        plain_phone: Option<&str>,
        totp_code: Option<&str>,
        device_id: Option<&str>,
    ) -> Result<(String, AccountPublic)> {
        let bound_dev = normalize_optional_device_id(device_id);
        let now = now_secs();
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
                if rec.totp_enabled {
                    verify_and_consume_account_totp(rec, totp_code, now)?;
                }
                if is_email {
                    if rec.email.is_empty() {
                        rec.email = normalized_target.to_string();
                    }
                    if !rec.email_verified {
                        rec.email_verified = true;
                    }
                } else {
                    if rec.phone.is_empty() {
                        rec.phone = normalized_target.to_string();
                    }
                    if !rec.phone_verified {
                        rec.phone_verified = true;
                    }
                }
                let (token, sid, exp_secs) =
                    sign_token_with_sid(&secret, &rec.id, &rec.username, rec.token_version.max(1));
                record_active_session(rec, sid, exp_secs, now, bound_dev.clone());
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
                let mut rec = AccountRecord {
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
                    pending_totp_secret_b32: None,
                    totp_enabled: false,
                    last_totp_step: None,
                    recovery_code_hashes: Vec::new(),
                    active_sessions: Vec::new(),
                    revoked_session_ids: Vec::new(),
                    created_at_ms: now_ms(),
                };
                let (token, sid, exp_secs) = sign_token_with_sid(&secret, &id, &username, 1);
                record_active_session(&mut rec, sid, exp_secs, now, bound_dev.clone());
                let public = rec.to_public();
                guard.accounts.insert(id.clone(), rec);
                (token, public)
            }
        };
        self.flush_if_needed()?;
        Ok(result)
    }

    pub fn reset_password_by_identifier(
        &self,
        normalized_target: &str,
        plain_phone: Option<&str>,
        new_password: &str,
    ) -> Result<(String, AccountPublic)> {
        self.reset_password_by_identifier_with_totp(normalized_target, plain_phone, new_password, None)
    }

    pub fn reset_password_by_identifier_with_totp(
        &self,
        normalized_target: &str,
        plain_phone: Option<&str>,
        new_password: &str,
        totp_code: Option<&str>,
    ) -> Result<(String, AccountPublic)> {
        if new_password.len() < 6 || new_password.len() > 128 {
            return Err(anyhow!("新密码长度需为 6~128 位字符"));
        }
        let pw_phc = hash_password_argon2id(new_password)?;
        let now = now_secs();
        let (username_key, uid_key, token, public) = {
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
            if rec.totp_enabled {
                verify_and_consume_account_totp(rec, totp_code, now)?;
            }
            rec.password_phc = Some(pw_phc);
            rec.password_salt_hex.clear();
            rec.password_hash_hex.clear();
            rec.token_version = rec.token_version.max(1) + 1;
            let (token, sid, exp_secs) =
                sign_token_with_sid(&secret, &rec.id, &rec.username, rec.token_version);
            record_active_session(rec, sid, exp_secs, now, None);
            (rec.username.clone(), rec.id.clone(), token, rec.to_public())
        };
        {
            let mut fails = self.login_failures.lock().unwrap();
            fails.remove(&username_key);
            fails.remove(&uid_key);
        }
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
        self.issue_token_for_account_id_with_device(account_id, None)
    }

    pub fn issue_token_for_account_id_with_device(
        &self,
        account_id: &str,
        device_id: Option<&str>,
    ) -> Option<(String, AccountPublic)> {
        let bound_dev = normalize_optional_device_id(device_id);
        let now = now_secs();
        let (token, public) = {
            let mut guard = self.state.write().unwrap();
            let secret = decode_secret(&guard.server_secret_hex);
            let rec = guard.accounts.get_mut(account_id)?;
            let (token, sid, exp_secs) =
                sign_token_with_sid(&secret, &rec.id, &rec.username, rec.token_version.max(1));
            record_active_session(rec, sid, exp_secs, now, bound_dev);
            (token, rec.to_public())
        };
        let _ = self.flush_if_needed();
        Some((token, public))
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
        self.login_with_totp_and_device(raw_username, password, totp_code, None)
    }

    pub fn login_with_totp_and_device(
        &self,
        raw_username: &str,
        password: &str,
        totp_code: Option<&str>,
        device_id: Option<&str>,
    ) -> Result<(String, AccountPublic)> {
        let bound_dev = normalize_optional_device_id(device_id);
        let username = normalize_username(raw_username)?;
        let now = now_secs();
        {
            let fails = self.login_failures.lock().unwrap_or_else(|e| e.into_inner());
            if let Some(st) = fails.get(&username) {
                if st.locked_until_secs > now {
                    let remain = st.locked_until_secs - now;
                    return Err(anyhow!("登录失败次数过多，账号已临时锁定（剩余 {remain} 秒）"));
                }
            }
        }

        // M-04: Snapshot account record under a brief read lock, then release the RwLock BEFORE
        // running CPU-intensive Argon2id password verification so concurrent reads/writes never stall.
        let (rec_snapshot, server_secret_hex) = {
            let guard = self.state.read().unwrap_or_else(|e| e.into_inner());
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
            (rec.clone(), guard.server_secret_hex.clone())
        };

        {
            let fails = self.login_failures.lock().unwrap_or_else(|e| e.into_inner());
            if let Some(st) = fails.get(&rec_snapshot.id) {
                if st.locked_until_secs > now {
                    let remain = st.locked_until_secs - now;
                    return Err(anyhow!("登录失败次数过多，账号已临时锁定（剩余 {remain} 秒）"));
                }
            }
        }

        let (ok, needs_upgrade) = verify_account_password(&rec_snapshot, password);
        if !ok {
            self.record_login_failure(&username);
            self.record_login_failure(&rec_snapshot.id);
            return Err(anyhow!("账号或密码错误"));
        }
        let mut consumed_totp_step = None;
        let mut consumed_recovery_hash: Option<String> = None;
        if rec_snapshot.totp_enabled {
            let Some(secret_b32) = rec_snapshot.totp_secret_b32.as_deref() else {
                return Err(anyhow!("账号 2FA 配置异常"));
            };
            let code = totp_code.map(str::trim).unwrap_or("");
            if code.is_empty() {
                return Err(anyhow!("TOTP_REQUIRED: 请输入 6 位动态验证码或恢复码"));
            }
            if let Some(step) = verify_totp_b32_step(secret_b32, code, now) {
                if rec_snapshot.last_totp_step.is_some_and(|prev| step <= prev) {
                    self.record_login_failure(&username);
                    self.record_login_failure(&rec_snapshot.id);
                    return Err(anyhow!("动态验证码已使用，请等待下一周期验证码"));
                }
                consumed_totp_step = Some(step);
            } else {
                let norm = normalize_recovery_code(code);
                let expected_hash = (norm.len() == 8 && !rec_snapshot.recovery_code_hashes.is_empty())
                    .then(|| hash_recovery_code(&norm));
                let matched = expected_hash.as_ref().is_some_and(|eh| {
                    rec_snapshot.recovery_code_hashes.iter().any(|h| {
                        h.len() == eh.len()
                            && h.as_bytes()
                                .iter()
                                .zip(eh.as_bytes())
                                .fold(0u8, |acc, (a, b)| acc | (a ^ b))
                                == 0
                    })
                });
                if !matched {
                    self.record_login_failure(&username);
                    self.record_login_failure(&rec_snapshot.id);
                    return Err(anyhow!("动态验证码或恢复码不正确或已过期"));
                }
                consumed_recovery_hash = expected_hash;
            }
        }
        let secret = decode_secret(&server_secret_hex);
        let (token, sid, exp_secs) = sign_token_with_sid(
            &secret,
            &rec_snapshot.id,
            &rec_snapshot.username,
            rec_snapshot.token_version.max(1),
        );
        let matched_id = rec_snapshot.id.clone();

        // Pre-compute Argon2id upgrade OUTSIDE the write lock (`M-04`).
        let upgraded_phc = if needs_upgrade {
            hash_password_argon2id(password).ok()
        } else {
            None
        };

        // Reset failure counters on valid login
        {
            let mut fails = self.login_failures.lock().unwrap_or_else(|e| e.into_inner());
            fails.remove(&username);
            fails.remove(&matched_id);
        }

        // Record active session, consume TOTP step or recovery code & transparently migrate legacy BLAKE3 hash -> Argon2id
        let mut public = rec_snapshot.to_public();
        {
            let mut guard = self.state.write().unwrap_or_else(|e| e.into_inner());
            if let Some(rec) = guard.accounts.get_mut(&matched_id) {
                if let Some(step) = consumed_totp_step {
                    if rec.last_totp_step.is_some_and(|prev| step <= prev) {
                        return Err(anyhow!("动态验证码已使用，请等待下一周期验证码"));
                    }
                    rec.last_totp_step = Some(step);
                } else if let Some(ref expected_hash) = consumed_recovery_hash {
                    let Some(idx) = rec.recovery_code_hashes.iter().position(|h| {
                        h.len() == expected_hash.len()
                            && h.as_bytes()
                                .iter()
                                .zip(expected_hash.as_bytes())
                                .fold(0u8, |acc, (a, b)| acc | (a ^ b))
                                == 0
                    }) else {
                        return Err(anyhow!("恢复码已被使用，请更换其他恢复码或使用动态码"));
                    };
                    rec.recovery_code_hashes.remove(idx);
                }
                record_active_session(rec, sid, exp_secs, now, bound_dev);
                if let Some(phc) = upgraded_phc {
                    rec.password_phc = Some(phc);
                    rec.password_salt_hex.clear();
                    rec.password_hash_hex.clear();
                }
                public = rec.to_public();
            }
        }
        let _ = self.flush_if_needed();

        Ok((token, public))
    }

    fn record_login_failure(&self, username: &str) {
        let now = now_secs();
        let mut fails = self.login_failures.lock().unwrap_or_else(|e| e.into_inner());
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
        self.refresh_token_with_device(token, None)
    }

    pub fn refresh_token_with_device(
        &self,
        token: &str,
        device_id: Option<&str>,
    ) -> Option<(String, AccountPublic)> {
        let bound_dev = normalize_optional_device_id(device_id);
        let now = now_secs();
        let (fresh, public, updated_session) = {
            let mut guard = self.state.write().unwrap();
            let secret = decode_secret(&guard.server_secret_hex);
            let claims = parse_and_verify_token(&secret, token)?;
            if claims.exp < now {
                return None;
            }
            let rec = guard.accounts.get_mut(&claims.uid)?;
            if claims.tv != rec.token_version.max(1) {
                return None;
            }
            if !claims.sid.is_empty() && rec.revoked_session_ids.iter().any(|s| s == &claims.sid) {
                return None;
            }
            let mut changed = false;
            if let Some(ref did) = bound_dev {
                if !claims.sid.is_empty() {
                    if let Some(sess) = rec.active_sessions.iter_mut().find(|s| s.sid == claims.sid) {
                        if sess.device_id.as_deref() != Some(did.as_str()) {
                            sess.device_id = Some(did.clone());
                            changed = true;
                        }
                    } else {
                        record_active_session(
                            rec,
                            claims.sid.clone(),
                            now + TOKEN_TTL_SECS,
                            now,
                            Some(did.clone()),
                        );
                        changed = true;
                    }
                }
            }
            let fresh = sign_token_preserving_sid(
                &secret,
                &rec.id,
                &rec.username,
                rec.token_version.max(1),
                &claims.sid,
            );
            (fresh, rec.to_public(), changed)
        };
        if updated_session {
            let _ = self.flush_if_needed();
        }
        Some((fresh, public))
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
        Ok(self.revoke_session_with_info(account_id, sid)?.0)
    }

    pub fn revoke_session_with_info(
        &self,
        account_id: &str,
        sid: &str,
    ) -> Result<(bool, Option<String>)> {
        let sid_clean = sid.trim();
        if sid_clean.is_empty() {
            return Err(anyhow!("无效的会话 ID"));
        }
        let (revoked, bound_device_id) = {
            let mut guard = self.state.write().unwrap();
            let rec = guard
                .accounts
                .get_mut(account_id)
                .ok_or_else(|| anyhow!("账号不存在"))?;
            let matched = rec.active_sessions.iter().find(|s| s.sid == sid_clean).cloned();
            let existed = matched.is_some();
            let dev_id = matched.and_then(|s| s.device_id);
            rec.active_sessions.retain(|s| s.sid != sid_clean);
            if !rec.revoked_session_ids.iter().any(|s| s == sid_clean) {
                rec.revoked_session_ids.push(sid_clean.to_string());
                if rec.revoked_session_ids.len() > 128 {
                    let excess = rec.revoked_session_ids.len() - 128;
                    rec.revoked_session_ids.drain(0..excess);
                }
            }
            (existed, dev_id)
        };
        self.flush_if_needed()?;
        Ok((revoked, bound_device_id))
    }

    /// Generates a new RFC 6238 Base32 TOTP secret (stored as pending until `confirm_totp` succeeds).
    /// Refuses to silently disable or overwrite an already-active 2FA secret (`SEC-02`).
    pub fn setup_totp(&self, account_id: &str) -> Result<(String, String)> {
        let mut raw = [0u8; 20];
        rand::rngs::OsRng.fill_bytes(&mut raw);
        let secret_b32 = data_encoding::BASE32_NOPAD.encode(&raw);
        let uri = {
            let mut guard = self.state.write().unwrap();
            let rec = guard
                .accounts
                .get_mut(account_id)
                .ok_or_else(|| anyhow!("账号不存在"))?;
            if rec.totp_enabled {
                return Err(anyhow!("2FA 已启用，请先验证并关闭当前 2FA 后再重新绑定"));
            }
            rec.pending_totp_secret_b32 = Some(secret_b32.clone());
            format!(
                "otpauth://totp/Qlink:{}?secret={secret_b32}&issuer=Qlink&digits=6&period=30",
                rec.username
            )
        };
        self.flush_if_needed()?;
        Ok((secret_b32, uri))
    }

    pub fn confirm_totp(&self, account_id: &str, code: &str) -> Result<Vec<String>> {
        let now = now_secs();
        let (plain_codes, hashed_codes) = generate_recovery_codes();
        {
            let mut guard = self.state.write().unwrap();
            let rec = guard
                .accounts
                .get_mut(account_id)
                .ok_or_else(|| anyhow!("账号不存在"))?;
            let secret_b32 = rec
                .pending_totp_secret_b32
                .clone()
                .or_else(|| rec.totp_secret_b32.clone())
                .ok_or_else(|| anyhow!("请先初始化 2FA 密钥"))?;
            let Some(step) = verify_totp_b32_step(&secret_b32, code.trim(), now) else {
                return Err(anyhow!("动态验证码不正确"));
            };
            if rec.last_totp_step.is_some_and(|prev| step <= prev) {
                return Err(anyhow!("动态验证码已使用，请等待下一周期验证码"));
            }
            rec.totp_secret_b32 = Some(secret_b32);
            rec.pending_totp_secret_b32 = None;
            rec.totp_enabled = true;
            rec.last_totp_step = Some(step);
            rec.recovery_code_hashes = hashed_codes;
        }
        self.flush_if_needed()?;
        Ok(plain_codes)
    }

    pub fn regenerate_recovery_codes(&self, account_id: &str, code: &str) -> Result<Vec<String>> {
        let now = now_secs();
        let (plain_codes, hashed_codes) = generate_recovery_codes();
        {
            let mut guard = self.state.write().unwrap();
            let rec = guard
                .accounts
                .get_mut(account_id)
                .ok_or_else(|| anyhow!("账号不存在"))?;
            if !rec.totp_enabled {
                return Err(anyhow!("请先开启 2FA 两步验证"));
            }
            verify_and_consume_account_totp(rec, Some(code), now)?;
            rec.recovery_code_hashes = hashed_codes;
        }
        self.flush_if_needed()?;
        Ok(plain_codes)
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
                verify_and_consume_account_totp(rec, Some(code), now)?;
            }
            rec.totp_enabled = false;
            rec.totp_secret_b32 = None;
            rec.pending_totp_secret_b32 = None;
            rec.recovery_code_hashes.clear();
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
        let existing_asset = if self.async_mode {
            self.assets
                .read()
                .unwrap_or_else(|e| e.into_inner())
                .get(device_id)
                .cloned()
        } else {
            None
        };
        let mut updated_asset: Option<DeviceStaticAssets> = None;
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
            let mut full_rec = BoundDevice {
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
                    .or_else(|| existing_asset.as_ref().map(|a| a.wallpaper_b64.clone()))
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
            if self.async_mode {
                if let Some(ref ex_a) = existing_asset {
                    for app in &mut full_rec.installed_apps {
                        if app.icon.is_empty() {
                            if let Some(ic) = ex_a.app_icons.get(&app_icon_key(app)) {
                                app.icon = ic.clone();
                            }
                        }
                    }
                }
                let mut core_rec = full_rec.clone();
                updated_asset = strip_device_assets(&mut core_rec);
                guard.devices.insert(device_id.to_string(), core_rec);
            } else {
                guard.devices.insert(device_id.to_string(), full_rec.clone());
            }
            full_rec
        };
        if self.async_mode {
            if let Some(ref asset) = updated_asset {
                self.assets
                    .write()
                    .unwrap_or_else(|e| e.into_inner())
                    .insert(device_id.to_string(), asset.clone());
                self.persist_device_assets(asset);
            }
        }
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

    /// Updates `last_seen_ms` and optional hardware profile for an owned device (mobile presence heartbeat).
    pub fn heartbeat_device(
        &self,
        account_id: &str,
        raw_device_id: &str,
        hardware: Option<serde_json::Value>,
    ) -> Result<(String, String)> {
        let device_id = self.resolve_device_id(raw_device_id);
        let now = now_ms();
        let mut hardware_changed = false;
        let os_name = {
            let mut guard = self.state.write().unwrap();
            let d = guard
                .devices
                .get_mut(&device_id)
                .ok_or_else(|| anyhow!("设备不存在或已移除"))?;
            if d.owner_account_id != account_id {
                return Err(anyhow!("无权更新该设备状态"));
            }
            // Keep d.last_seen_ms coarse (1h buckets) so 25s/40s mobile presence heartbeats
            // do not churn persisted state or bust /api/devices/mine ETags.
            if now.saturating_sub(d.last_seen_ms) >= 3_600_000 {
                d.last_seen_ms = now;
            }
            if let Some(hw) = hardware {
                if d.hardware.as_ref() != Some(&hw) {
                    d.hardware = Some(hw);
                    hardware_changed = true;
                }
            }
            d.os_name.clone()
        };
        if hardware_changed {
            self.flush_if_needed()?;
        }
        Ok((device_id, os_name))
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
        let mut updated = {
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
        if self.async_mode {
            let assets = self.assets.read().unwrap_or_else(|e| e.into_inner());
            hydrate_device(&mut updated, &assets);
        }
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
            self.remove_device_assets(std::slice::from_ref(&device_id));
            self.flush_if_needed()?;
        }
        Ok((removed, device_id))
    }

    pub fn touch_device_online(&self, device_id: &str, hostname: &str, os_name: &str) -> Option<bool> {
        let mut allow_control = None;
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
                allow_control = Some(dev.allow_control);
            }
        }
        if allow_control.is_some() {
            self.schedule_coalesced_flush();
        }
        allow_control
    }

    pub fn devices_for_account(&self, account_id: &str) -> Vec<BoundDevice> {
        let mut out: Vec<BoundDevice> = {
            let guard = self.state.read().unwrap();
            guard
                .devices
                .values()
                .filter(|d| d.owner_account_id == account_id)
                .cloned()
                .collect()
        };
        if self.async_mode {
            let assets = self.assets.read().unwrap_or_else(|e| e.into_inner());
            for dev in &mut out {
                hydrate_device(dev, &assets);
            }
        }
        out.sort_by(|a, b| a.bound_at_ms.cmp(&b.bound_at_ms));
        out
    }

    /// Lightweight device list without cloning wallpapers or app icons, paired with each device's
    /// precomputed `assets_hash` (used by `/api/devices/mine` for zero-copy 304 and `?lite=1`).
    pub fn devices_for_account_lite(&self, account_id: &str) -> Vec<(BoundDevice, String)> {
        let mut raw: Vec<BoundDevice> = {
            let guard = self.state.read().unwrap();
            guard
                .devices
                .values()
                .filter(|d| d.owner_account_id == account_id)
                .cloned()
                .collect()
        };
        raw.sort_by(|a, b| a.bound_at_ms.cmp(&b.bound_at_ms));
        if self.async_mode {
            let assets = self.assets.read().unwrap_or_else(|e| e.into_inner());
            raw.into_iter()
                .map(|dev| {
                    let hash = assets
                        .get(&dev.device_id)
                        .map(|a| a.hash.clone())
                        .unwrap_or_default();
                    (dev, hash)
                })
                .collect()
        } else {
            raw.into_iter()
                .map(|mut dev| {
                    let hash = strip_device_assets(&mut dev)
                        .map(|a| a.hash)
                        .unwrap_or_default();
                    (dev, hash)
                })
                .collect()
        }
    }

    /// Hydrates `wallpaper_b64` and `installed_apps[].icon` for a single device on cache miss.
    pub fn hydrate_device_assets(
        &self,
        device_id: &str,
        wallpaper_b64: &mut String,
        installed_apps: &mut [InstalledAppInfo],
    ) {
        if self.async_mode {
            let assets = self.assets.read().unwrap_or_else(|e| e.into_inner());
            if let Some(a) = assets.get(device_id) {
                if !a.wallpaper_b64.is_empty() {
                    *wallpaper_b64 = a.wallpaper_b64.clone();
                }
                if !a.app_icons.is_empty() {
                    for app in installed_apps {
                        if app.icon.is_empty() {
                            if let Some(ic) = a.app_icons.get(&app_icon_key(app)) {
                                app.icon = ic.clone();
                            }
                        }
                    }
                }
            }
        } else {
            let guard = self.state.read().unwrap();
            if let Some(d) = guard.devices.get(device_id) {
                if !d.wallpaper_b64.is_empty() {
                    *wallpaper_b64 = d.wallpaper_b64.clone();
                }
                let icon_map: HashMap<String, &str> = d
                    .installed_apps
                    .iter()
                    .filter(|a| !a.icon.is_empty())
                    .map(|a| (app_icon_key(a), a.icon.as_str()))
                    .collect();
                for app in installed_apps {
                    if app.icon.is_empty() {
                        if let Some(ic) = icon_map.get(&app_icon_key(app)) {
                            app.icon = (*ic).to_string();
                        }
                    }
                }
            }
        }
    }

    /// Fetches wallpaper & app icons for a single owned device (for `/api/devices/{id}/assets`).
    pub fn device_assets_for_account(
        &self,
        account_id: &str,
        raw_device_id: &str,
    ) -> Result<DeviceAssetsPayload> {
        let device_id = self.resolve_device_id(raw_device_id);
        let mut dev = {
            let guard = self.state.read().unwrap();
            let d = guard
                .devices
                .get(&device_id)
                .ok_or_else(|| anyhow!("设备不存在"))?;
            if d.owner_account_id != account_id {
                return Err(anyhow!("无权访问其他账号下的设备资源"));
            }
            d.clone()
        };
        let assets_hash = if self.async_mode {
            let assets = self.assets.read().unwrap_or_else(|e| e.into_inner());
            hydrate_device(&mut dev, &assets);
            assets
                .get(&dev.device_id)
                .map(|a| a.hash.clone())
                .unwrap_or_default()
        } else {
            let mut copy = dev.clone();
            strip_device_assets(&mut copy)
                .map(|a| a.hash)
                .unwrap_or_default()
        };
        Ok(DeviceAssetsPayload {
            device_id: dev.device_id,
            assets_hash,
            wallpaper_b64: dev.wallpaper_b64,
            installed_apps: dev.installed_apps,
        })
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

pub fn verify_totp_b32_step(secret_b32: &str, code: &str, now_secs: u64) -> Option<u64> {
    if code.len() != 6 || !code.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let expected_num = code.parse::<u32>().ok()?;
    let clean = secret_b32.trim().to_ascii_uppercase();
    let secret_raw = data_encoding::BASE32_NOPAD.decode(clean.as_bytes()).ok()?;
    for delta in [-30i64, 0, 30] {
        let t = now_secs.saturating_add_signed(delta);
        if totp_code_at(&secret_raw, t) == expected_num {
            return Some(t / 30);
        }
    }
    None
}

pub fn verify_totp_b32(secret_b32: &str, code: &str, now_secs: u64) -> bool {
    verify_totp_b32_step(secret_b32, code, now_secs).is_some()
}

fn normalize_recovery_code(raw: &str) -> String {
    raw.chars()
        .filter(|c| c.is_ascii_alphanumeric())
        .map(|c| c.to_ascii_uppercase())
        .collect()
}

fn hash_recovery_code(normalized: &str) -> String {
    blake3::hash(format!("qlink-2fa-recovery-v1:{normalized}").as_bytes())
        .to_hex()
        .to_string()
}

fn generate_recovery_codes() -> (Vec<String>, Vec<String>) {
    const ALPHABET: &[u8] = b"ABCDEFGHJKLMNPQRSTUVWXYZ23456789";
    let mut plain = Vec::with_capacity(8);
    let mut hashes = Vec::with_capacity(8);
    for _ in 0..8 {
        let mut buf = [0u8; 8];
        rand::rngs::OsRng.fill_bytes(&mut buf);
        let mut raw = String::with_capacity(8);
        for b in buf {
            raw.push(ALPHABET[(b as usize) % ALPHABET.len()] as char);
        }
        hashes.push(hash_recovery_code(&raw));
        plain.push(format!("{}-{}", &raw[..4], &raw[4..]));
    }
    (plain, hashes)
}

fn verify_and_consume_account_totp(
    rec: &mut AccountRecord,
    totp_code: Option<&str>,
    now: u64,
) -> Result<()> {
    let Some(secret_b32) = rec.totp_secret_b32.as_deref() else {
        return Err(anyhow!("账号 2FA 配置异常"));
    };
    let code = totp_code.map(str::trim).unwrap_or("");
    if code.is_empty() {
        return Err(anyhow!("TOTP_REQUIRED: 请输入 6 位动态验证码或恢复码"));
    }
    if let Some(step) = verify_totp_b32_step(secret_b32, code, now) {
        if rec.last_totp_step.is_some_and(|prev| step <= prev) {
            return Err(anyhow!("动态验证码已使用，请等待下一周期验证码"));
        }
        rec.last_totp_step = Some(step);
        return Ok(());
    }
    // Single-use 8-character recovery code fallback (`XXXX-XXXX` or `XXXXXXXX`)
    let norm = normalize_recovery_code(code);
    if norm.len() == 8 && !rec.recovery_code_hashes.is_empty() {
        let expected_hash = hash_recovery_code(&norm);
        if let Some(idx) = rec.recovery_code_hashes.iter().position(|h| {
            h.len() == expected_hash.len()
                && h.as_bytes()
                    .iter()
                    .zip(expected_hash.as_bytes())
                    .fold(0u8, |acc, (a, b)| acc | (a ^ b))
                    == 0
        }) {
            rec.recovery_code_hashes.remove(idx);
            return Ok(());
        }
    }
    Err(anyhow!("动态验证码或恢复码不正确"))
}

fn normalize_optional_device_id(raw: Option<&str>) -> Option<String> {
    raw.map(str::trim)
        .filter(|s| !s.is_empty() && s.len() <= 96)
        .map(ToString::to_string)
}

fn record_active_session(
    rec: &mut AccountRecord,
    sid: String,
    exp_secs: u64,
    now: u64,
    device_id: Option<String>,
) {
    rec.active_sessions.retain(|s| s.exp_secs > now);
    rec.active_sessions.push(AccountSessionInfo {
        sid,
        device_id,
        created_at_ms: now_ms(),
        exp_secs,
    });
    if rec.active_sessions.len() > 32 {
        let excess = rec.active_sessions.len() - 32;
        rec.active_sessions.drain(0..excess);
    }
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

static ATOMIC_WRITE_SEQ: AtomicU64 = AtomicU64::new(1);

fn atomic_write_mode(path: &Path, bytes: &[u8], fsync: bool) -> Result<()> {
    use std::io::Write as _;
    let seq = ATOMIC_WRITE_SEQ.fetch_add(1, Ordering::Relaxed);
    let file_name = path
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("accounts.json");
    let tmp = path.with_file_name(format!("{file_name}.{}.{seq}.tmp", std::process::id()));
    {
        let mut f = std::fs::OpenOptions::new()
            .create(true)
            .write(true)
            .truncate(true)
            .open(&tmp)?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = f.set_permissions(std::fs::Permissions::from_mode(0o600));
        }
        f.write_all(bytes)?;
        if fsync {
            f.sync_all()?;
        }
    }
    // M-03: Never `remove_file(path)` before `rename` (prevents crash data loss window).
    // `std::fs::rename` atomically replaces the destination on both Unix and Windows (Rust 1.48+).
    if let Err(e) = std::fs::rename(&tmp, path) {
        let _ = std::fs::remove_file(&tmp);
        return Err(e.into());
    }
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

        // SEC-04: No hardcoded default admin email & unverified email MUST NOT become admin
        std::env::remove_var("QLINK_ADMIN_EMAILS");
        assert!(!is_admin_identity("3347567186@qq.com", "3347567186@qq.com"));
        std::env::set_var("QLINK_ADMIN_EMAILS", "admin@qlink.io");
        let (_, unverified_admin) = store.register("admin@qlink.io", "adminpass123", Some("Admin")).unwrap();
        assert!(!unverified_admin.is_admin, "unverified email must NEVER become admin");
        let (_, verified_admin) = store
            .register_with_verified("admin2@qlink.io", "adminpass123", Some("Admin2"), true, false)
            .unwrap();
        assert!(!verified_admin.is_admin);
        std::env::set_var("QLINK_ADMIN_EMAILS", "admin2@qlink.io");
        let (_, verified_admin_check) = store.login("admin2@qlink.io", "adminpass123").unwrap();
        assert!(verified_admin_check.is_admin, "verified configured admin must be admin");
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
        assert!(!disk_store.allow_pure_relay());
        assert!(!disk_store.allow_cf_relay());
        assert!(disk_store.set_allow_pure_relay(true).unwrap());
        let reopened = AccountStore::open(Some(policy_path.clone())).unwrap();
        assert!(reopened.allow_pure_relay());
        assert!(!reopened.allow_cf_relay());
        assert!(!reopened.set_allow_pure_relay(false).unwrap());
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

        // Setup + confirm TOTP 2FA -> password-only login fails closed, replay fails, next step succeeds
        let (secret_b32, uri) = store.setup_totp(&user.id).unwrap();
        assert!(uri.starts_with("otpauth://totp/Qlink:"));
        let raw_secret = data_encoding::BASE32_NOPAD.decode(secret_b32.as_bytes()).unwrap();
        let now = now_secs();
        let prev_code = format!("{:06}", totp_code_at(&raw_secret, now.saturating_sub(30)));
        let curr_code = format!("{:06}", totp_code_at(&raw_secret, now));
        let next_code = format!("{:06}", totp_code_at(&raw_secret, now + 30));
        store.confirm_totp(&user.id, &prev_code).unwrap();

        // SEC-02: setup_totp MUST NOT silently disable or overwrite an active 2FA secret
        assert!(store.setup_totp(&user.id).is_err());

        // SEC-02: password-only login fails closed
        let err = store.login("bob@qlink.io", "Password123!").unwrap_err();
        assert!(err.to_string().contains("TOTP_REQUIRED"), "got: {err}");

        // SEC-02: replaying the exact same step used in confirm_totp MUST fail
        assert!(store.login_with_totp("bob@qlink.io", "Password123!", Some(&prev_code)).is_err());

        // SEC-02: OTP login & password reset MUST NOT bypass active TOTP 2FA
        assert!(store.ensure_account_for_otp("bob@qlink.io", true, None).is_err());
        assert!(store.reset_password_by_identifier("bob@qlink.io", None, "NewPass999!").is_err());

        // Fresh step succeeds for login
        let (tok_2fa, _) = store
            .login_with_totp("bob@qlink.io", "Password123!", Some(&curr_code))
            .unwrap();
        assert!(store.verify_token(&tok_2fa).is_some());

        // Fresh next step succeeds for OTP login with TOTP
        let (tok_otp_2fa, _) = store
            .ensure_account_for_otp_with_totp("bob@qlink.io", true, None, Some(&next_code))
            .unwrap();
        assert!(store.verify_token(&tok_otp_2fa).is_some());
    }

    #[test]
    fn concurrent_disk_flushes_and_account_deletion() {
        let db_path = std::env::temp_dir().join(format!(
            "qlink-accounts-wave0-{}-{}.json",
            std::process::id(),
            now_ms()
        ));
        let store = std::sync::Arc::new(AccountStore::open(Some(db_path.clone())).unwrap());
        let mut handles = Vec::new();
        for i in 0..6 {
            let st = store.clone();
            handles.push(std::thread::spawn(move || {
                let email = format!("concurrent{i}@qlink.io");
                let (_, u) = st.register(&email, "StrongPass123!", None).unwrap();
                st.bind_device(
                    &u.id,
                    &format!("QL-CONC-{i:04}-AAAA"),
                    "Host",
                    "windows",
                    None,
                    Some(true),
                    None,
                    None,
                )
                .unwrap();
            }));
        }
        for h in handles {
            h.join().unwrap();
        }
        // Reload from disk to verify atomic persistence produced valid, complete JSON.
        let reloaded = AccountStore::open(Some(db_path.clone())).unwrap();
        let (tok0, u0) = reloaded.login("concurrent0@qlink.io", "StrongPass123!").unwrap();
        assert!(reloaded.verify_token(&tok0).is_some());
        assert_eq!(reloaded.devices_for_account(&u0.id).len(), 1);

        // M-10: Permanent account deletion removes user, unbinds devices, and invalidates token.
        assert_eq!(reloaded.delete_account(&u0.id).unwrap(), 1);
        assert!(reloaded.verify_token(&tok0).is_none());
        assert!(reloaded.devices_for_account(&u0.id).is_empty());
        assert!(reloaded.login("concurrent0@qlink.io", "StrongPass123!").is_err());

        let _ = std::fs::remove_file(&db_path);
    }

    #[test]
    fn default_relay_policy_and_independent_dual_switches() {
        assert!(!default_allow_pure_relay());

        let policy_path = std::env::temp_dir().join(format!(
            "qlink-dual-relay-policy-test-{}-{}.json",
            std::process::id(),
            now_ms()
        ));
        let store = AccountStore::open(Some(policy_path.clone())).unwrap();
        assert!(!store.allow_pure_relay());
        assert!(!store.allow_cf_relay());

        // Toggle CF relay on without affecting pure relay.
        assert_eq!(store.set_relay_policy(None, Some(true)).unwrap(), (false, true));
        assert!(!store.allow_pure_relay());
        assert!(store.allow_cf_relay());

        // Toggle pure relay on without affecting CF relay.
        assert_eq!(store.set_relay_policy(Some(true), None).unwrap(), (true, true));
        assert!(store.allow_pure_relay());
        assert!(store.allow_cf_relay());

        // Toggle pure relay off via dedicated setter; CF relay remains on.
        assert!(!store.set_allow_pure_relay(false).unwrap());
        assert!(!store.allow_pure_relay());
        assert!(store.allow_cf_relay());

        // Verify persistence across reopen.
        let reopened = AccountStore::open(Some(policy_path.clone())).unwrap();
        assert!(!reopened.allow_pure_relay());
        assert!(reopened.allow_cf_relay());

        // Toggle CF relay off via dedicated setter.
        assert!(!reopened.set_allow_cf_relay(false).unwrap());
        let reopened2 = AccountStore::open(Some(policy_path.clone())).unwrap();
        assert!(!reopened2.allow_pure_relay());
        assert!(!reopened2.allow_cf_relay());

        let _ = std::fs::remove_file(&policy_path);
    }
}
