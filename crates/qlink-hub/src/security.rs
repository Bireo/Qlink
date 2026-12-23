//! Qlink Hub Defense-in-Depth Security Layer:
//! - Trusted-proxy-aware real client IP extraction (blocks X-Forwarded-For spoofing)
//! - 4-tier `tower_governor` token-bucket rate limiting
//! - Request Signature (Ed25519 device identity or HMAC-BLAKE3) + Timestamp (+/-60s) + Nonce Anti-Replay
//! - Cryptographic Proof-of-Work (PoW) Captcha challenge engine (zero external dependency, one-time use)
//! - Sliding-window Risk Scoring, Security Audit Ring Buffer, and Auto-Blacklist (15m / 24h)
//! - Per-IP WebSocket concurrency guard

use axum::body::Body;
use axum::extract::ConnectInfo;
use axum::http::{header, HeaderMap, HeaderValue, Request, Response, StatusCode};
use axum::response::IntoResponse;
use axum::Json;
use qlink_net::identity::{derive_device_id, verify_ed25519};
use rand::RngCore;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::{HashMap, HashSet, VecDeque};
use std::net::{IpAddr, SocketAddr};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, RwLock};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
use tower_governor::governor::GovernorConfigBuilder;
use tower_governor::key_extractor::KeyExtractor;
use tower_governor::{GovernorError, GovernorLayer};

const TIMESTAMP_SKEW_SECS: u64 = 60;
const NONCE_TTL_SECS: u64 = 120;
const MAX_NONCE_ENTRIES: usize = 100_000;
const RISK_WINDOW_SECS: u64 = 15 * 60;
const CHALLENGE_RISK_THRESHOLD: u32 = 30;
const TEMP_BAN_RISK_THRESHOLD: u32 = 60;
const ESCALATED_BAN_RISK_THRESHOLD: u32 = 120;
const TEMP_BAN_SECS: u64 = 15 * 60;
const ESCALATED_BAN_SECS: u64 = 24 * 3600;
const POW_TTL_SECS: u64 = 120;
const MAX_AUDIT_EVENTS: usize = 256;

#[derive(Clone, Debug)]
pub struct RateQuota {
    pub replenish_ms: u64,
    pub burst_size: u32,
}

#[derive(Clone, Debug)]
pub struct SecurityConfig {
    /// Only trust proxy forwarding headers when peer socket IP is in this set.
    pub trusted_proxies: HashSet<IpAddr>,
    /// IPs exempt from automatic blacklisting (e.g., internal health probes).
    pub ip_allowlist: HashSet<IpAddr>,
    /// Allowed CORS origins (exact match). Empty falls back to Tauri/Qlink official defaults.
    pub allowed_origins: Vec<String>,
    /// When true, `/api/*` requests MUST carry valid Ed25519 or HMAC signature headers.
    /// When false (hybrid mode), unsigned requests are allowed, but any present signature
    /// headers are still strictly validated and replay/tamper attempts are rejected & penalized.
    pub require_signature: bool,
    /// Optional shared HMAC-BLAKE3 secret for non-Ed25519 service-to-service clients.
    pub hmac_signing_secret: Option<[u8; 32]>,
    /// PoW captcha difficulty in leading zero bits (default 14 -> ~10-40ms for browser/Tauri).
    pub pow_difficulty: u8,
    /// Force captcha challenge on `/api/auth/register` even when risk score is 0.
    pub require_captcha_on_register: bool,
    /// Max concurrent WebSocket connections per client IP.
    pub max_ws_per_ip: usize,
    pub auth_quota: RateQuota,
    pub captcha_quota: RateQuota,
    pub api_quota: RateQuota,
    pub ws_quota: RateQuota,
}

impl Default for SecurityConfig {
    fn default() -> Self {
        let mut trusted = HashSet::new();
        trusted.insert("127.0.0.1".parse().unwrap());
        trusted.insert("::1".parse().unwrap());
        Self {
            trusted_proxies: trusted,
            ip_allowlist: HashSet::new(),
            allowed_origins: default_allowed_origins(),
            require_signature: false,
            hmac_signing_secret: None,
            pow_difficulty: 14,
            require_captcha_on_register: false,
            max_ws_per_ip: 128,
            auth_quota: RateQuota {
                replenish_ms: 2_000,
                burst_size: 8,
            },
            captcha_quota: RateQuota {
                replenish_ms: 5_000,
                burst_size: 4,
            },
            api_quota: RateQuota {
                replenish_ms: 40, // 25 req/sec (shared 5G CGNAT + multi-device polling safe)
                burst_size: 80,
            },
            ws_quota: RateQuota {
                replenish_ms: 100, // 10 req/sec (signaling + qlink-bulk/2 + reconnect bursts)
                burst_size: 32,
            },
        }
    }
}

impl SecurityConfig {
    pub fn from_env() -> Self {
        let mut cfg = Self::default();

        if let Ok(raw) = std::env::var("QLINK_TRUSTED_PROXIES") {
            let parsed: HashSet<IpAddr> = raw
                .split(',')
                .filter_map(|s| s.trim().parse::<IpAddr>().ok())
                .collect();
            if !parsed.is_empty() {
                cfg.trusted_proxies = parsed;
            }
        }

        if let Ok(raw) = std::env::var("QLINK_IP_ALLOWLIST") {
            cfg.ip_allowlist = raw
                .split(',')
                .filter_map(|s| s.trim().parse::<IpAddr>().ok())
                .collect();
        }

        if let Ok(raw) = std::env::var("QLINK_ALLOWED_ORIGINS") {
            let list: Vec<String> = raw
                .split(',')
                .map(|s| s.trim().trim_end_matches('/').to_string())
                .filter(|s| !s.is_empty())
                .collect();
            if !list.is_empty() {
                cfg.allowed_origins = list;
            }
        }

        if let Ok(v) = std::env::var("QLINK_REQUIRE_SIGNATURE") {
            cfg.require_signature = matches!(
                v.trim().to_ascii_lowercase().as_str(),
                "1" | "true" | "yes" | "strict"
            );
        }

        if let Ok(v) = std::env::var("QLINK_REQUIRE_CAPTCHA_REGISTER") {
            cfg.require_captcha_on_register = matches!(
                v.trim().to_ascii_lowercase().as_str(),
                "1" | "true" | "yes"
            );
        }

        if let Ok(hex_secret) = std::env::var("QLINK_API_SIGNING_SECRET") {
            let trimmed = hex_secret.trim();
            if !trimmed.is_empty() {
                let derived = *blake3::hash(trimmed.as_bytes()).as_bytes();
                cfg.hmac_signing_secret = Some(derived);
            }
        }

        if let Ok(diff) = std::env::var("QLINK_POW_DIFFICULTY") {
            if let Ok(d) = diff.trim().parse::<u8>() {
                cfg.pow_difficulty = d.clamp(8, 22);
            }
        }

        if let Ok(max_ws) = std::env::var("QLINK_MAX_WS_PER_IP") {
            if let Ok(n) = max_ws.trim().parse::<usize>() {
                cfg.max_ws_per_ip = n.clamp(2, 512);
            }
        }

        cfg
    }
}

pub fn default_allowed_origins() -> Vec<String> {
    vec![
        "tauri://localhost".to_string(),
        "http://tauri.localhost".to_string(),
        "https://tauri.localhost".to_string(),
        "http://localhost:1420".to_string(),
        "http://127.0.0.1:1420".to_string(),
        "https://typeflow.l.cd".to_string(),
    ]
}

/// Extracts real client IP while strictly preventing `X-Forwarded-For` spoofing
/// from untrusted direct connections.
pub fn extract_real_ip(
    peer: Option<SocketAddr>,
    headers: &HeaderMap,
    trusted_proxies: &HashSet<IpAddr>,
) -> IpAddr {
    let peer_ip = peer
        .map(|s| match s.ip() {
            IpAddr::V6(v6) => v6
                .to_ipv4_mapped()
                .map(IpAddr::V4)
                .unwrap_or(IpAddr::V6(v6)),
            v4 => v4,
        })
        .unwrap_or(IpAddr::V4(std::net::Ipv4Addr::LOCALHOST));

    if trusted_proxies.contains(&peer_ip) {
        if let Some(ip) = header_ip(headers, "cf-connecting-ip")
            .or_else(|| header_ip(headers, "x-real-ip"))
            .or_else(|| forwarded_first_ip(headers))
        {
            return ip;
        }
    }
    peer_ip
}

fn header_ip(headers: &HeaderMap, name: &str) -> Option<IpAddr> {
    headers
        .get(name)
        .and_then(|v| v.to_str().ok())
        .and_then(|s| s.trim().parse::<IpAddr>().ok())
}

fn forwarded_first_ip(headers: &HeaderMap) -> Option<IpAddr> {
    headers
        .get("x-forwarded-for")
        .and_then(|v| v.to_str().ok())
        .and_then(|s| s.split(',').next())
        .and_then(|first| first.trim().parse::<IpAddr>().ok())
}

/// Custom `tower_governor` key extractor that honors `trusted_proxies`.
#[derive(Clone, Debug)]
pub struct TrustedIpKeyExtractor {
    trusted_proxies: Arc<HashSet<IpAddr>>,
}

impl TrustedIpKeyExtractor {
    pub fn new(trusted_proxies: HashSet<IpAddr>) -> Self {
        Self {
            trusted_proxies: Arc::new(trusted_proxies),
        }
    }
}

impl KeyExtractor for TrustedIpKeyExtractor {
    type Key = IpAddr;

    fn extract<T>(&self, req: &Request<T>) -> Result<Self::Key, GovernorError> {
        let peer = req.extensions().get::<ConnectInfo<SocketAddr>>().map(|c| c.0);
        Ok(extract_real_ip(peer, req.headers(), &self.trusted_proxies))
    }
}

pub fn build_governor_layer(
    quota: &RateQuota,
    trusted_proxies: &HashSet<IpAddr>,
) -> GovernorLayer<
    TrustedIpKeyExtractor,
    governor::middleware::NoOpMiddleware,
    Body,
> {
    let config = GovernorConfigBuilder::default()
        .key_extractor(TrustedIpKeyExtractor::new(trusted_proxies.clone()))
        .period(Duration::from_millis(quota.replenish_ms.max(10)))
        .burst_size(quota.burst_size.max(1))
        .finish()
        .expect("valid governor rate limit config");

    GovernorLayer::new(Arc::new(config)).error_handler(|err: GovernorError| {
        let retry_after = match err {
            GovernorError::TooManyRequests { wait_time, .. } => wait_time,
            _ => 5,
        };
        let mut resp = (
            StatusCode::TOO_MANY_REQUESTS,
            Json(serde_json::json!({
                "error": "请求过于频繁，请稍后再试",
                "code": "rate_limited",
                "retry_after_secs": retry_after,
            })),
        )
            .into_response();
        if let Ok(val) = HeaderValue::from_str(&retry_after.to_string()) {
            resp.headers_mut().insert(header::RETRY_AFTER, val);
        }
        resp
    })
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct BanRecord {
    pub ip: String,
    pub reason: String,
    pub banned_until_secs: u64,
    pub strikes: u32,
}

#[derive(Clone, Debug, Serialize)]
pub struct SecurityAuditEvent {
    pub timestamp_secs: u64,
    pub event_type: String,
    pub client_ip: String,
    pub path: String,
    pub detail: String,
    pub risk_score: u32,
    pub action: String,
}

#[derive(Clone, Debug)]
struct RiskBucket {
    score: u32,
    window_start_secs: u64,
    strikes: u32,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct PowChallenge {
    pub challenge_id: String,
    pub prefix: String,
    pub difficulty: u8,
    pub expires_at: u64,
    pub sig: String,
}

#[derive(Clone, Debug)]
pub struct PowSubmission {
    pub challenge_id: String,
    pub prefix: String,
    pub difficulty: u8,
    pub expires_at: u64,
    pub sig: String,
    pub nonce: String,
}

pub struct SecurityState {
    pub config: SecurityConfig,
    pow_secret: [u8; 32],
    blacklist_path: Option<PathBuf>,
    risk_buckets: RwLock<HashMap<IpAddr, RiskBucket>>,
    blacklist: RwLock<HashMap<IpAddr, BanRecord>>,
    seen_nonces: Mutex<HashMap<String, Instant>>,
    consumed_challenges: Mutex<HashMap<String, Instant>>,
    audit_log: Mutex<VecDeque<SecurityAuditEvent>>,
    ws_counts: Mutex<HashMap<IpAddr, usize>>,
}

impl SecurityState {
    pub fn new(config: SecurityConfig, blacklist_path: Option<PathBuf>) -> Self {
        let mut pow_secret = [0u8; 32];
        rand::rngs::OsRng.fill_bytes(&mut pow_secret);

        let mut initial_bans = HashMap::new();
        if let Some(ref p) = blacklist_path {
            if p.exists() {
                if let Ok(raw) = std::fs::read_to_string(p) {
                    if let Ok(list) = serde_json::from_str::<Vec<BanRecord>>(&raw) {
                        let now = now_secs();
                        for rec in list {
                            if rec.banned_until_secs > now {
                                if let Ok(ip) = rec.ip.parse::<IpAddr>() {
                                    initial_bans.insert(ip, rec);
                                }
                            }
                        }
                    }
                }
            }
        }

        Self {
            config,
            pow_secret,
            blacklist_path,
            risk_buckets: RwLock::new(HashMap::new()),
            blacklist: RwLock::new(initial_bans),
            seen_nonces: Mutex::new(HashMap::new()),
            consumed_challenges: Mutex::new(HashMap::new()),
            audit_log: Mutex::new(VecDeque::with_capacity(MAX_AUDIT_EVENTS)),
            ws_counts: Mutex::new(HashMap::new()),
        }
    }

    pub fn client_ip(&self, peer: Option<SocketAddr>, headers: &HeaderMap) -> IpAddr {
        extract_real_ip(peer, headers, &self.config.trusted_proxies)
    }

    pub fn check_banned(&self, ip: IpAddr) -> Option<BanRecord> {
        if self.config.ip_allowlist.contains(&ip) {
            return None;
        }
        let now = now_secs();
        let guard = self.blacklist.read().unwrap();
        guard
            .get(&ip)
            .filter(|rec| rec.banned_until_secs > now)
            .cloned()
    }

    pub fn current_risk_score(&self, ip: IpAddr) -> u32 {
        let now = now_secs();
        let guard = self.risk_buckets.read().unwrap();
        match guard.get(&ip) {
            Some(b) if now.saturating_sub(b.window_start_secs) < RISK_WINDOW_SECS => b.score,
            _ => 0,
        }
    }

    pub fn requires_captcha(&self, ip: IpAddr, is_register: bool) -> bool {
        if is_register && self.config.require_captcha_on_register {
            return true;
        }
        self.current_risk_score(ip) >= CHALLENGE_RISK_THRESHOLD
    }

    pub fn record_anomaly(
        &self,
        ip: IpAddr,
        event_type: &str,
        path: &str,
        detail: &str,
        points: u32,
    ) -> (u32, bool) {
        let now = now_secs();
        let (score, strikes) = {
            let mut buckets = self.risk_buckets.write().unwrap();
            let entry = buckets.entry(ip).or_insert(RiskBucket {
                score: 0,
                window_start_secs: now,
                strikes: 0,
            });
            if now.saturating_sub(entry.window_start_secs) >= RISK_WINDOW_SECS {
                entry.score = 0;
                entry.window_start_secs = now;
            }
            entry.score = entry.score.saturating_add(points);
            (entry.score, entry.strikes)
        };

        let mut banned_now = false;
        let mut action = "logged".to_string();

        if !self.config.ip_allowlist.contains(&ip) && score >= TEMP_BAN_RISK_THRESHOLD {
            let new_strikes = {
                let mut buckets = self.risk_buckets.write().unwrap();
                let entry = buckets.entry(ip).or_insert(RiskBucket {
                    score,
                    window_start_secs: now,
                    strikes,
                });
                entry.strikes = entry.strikes.saturating_add(1);
                entry.strikes
            };
            let ban_secs = if score >= ESCALATED_BAN_RISK_THRESHOLD || new_strikes >= 3 {
                ESCALATED_BAN_SECS
            } else {
                TEMP_BAN_SECS
            };
            let rec = BanRecord {
                ip: ip.to_string(),
                reason: format!("{event_type}: {detail}"),
                banned_until_secs: now + ban_secs,
                strikes: new_strikes,
            };
            self.blacklist.write().unwrap().insert(ip, rec);
            self.persist_blacklist();
            banned_now = true;
            action = format!("banned_{ban_secs}s");
        } else if score >= CHALLENGE_RISK_THRESHOLD {
            action = "captcha_required".to_string();
        }

        tracing::warn!(
            target: "qlink_security_audit",
            event_type = %event_type,
            client_ip = %ip,
            path = %path,
            detail = %detail,
            risk_score = score,
            action = %action,
            "Security anomaly recorded"
        );

        {
            let mut log = self.audit_log.lock().unwrap();
            if log.len() >= MAX_AUDIT_EVENTS {
                log.pop_front();
            }
            log.push_back(SecurityAuditEvent {
                timestamp_secs: now,
                event_type: event_type.to_string(),
                client_ip: ip.to_string(),
                path: path.to_string(),
                detail: detail.to_string(),
                risk_score: score,
                action,
            });
        }

        (score, banned_now)
    }

    pub fn unban_ip(&self, ip: IpAddr) -> bool {
        let removed = self.blacklist.write().unwrap().remove(&ip).is_some();
        self.risk_buckets.write().unwrap().remove(&ip);
        if removed {
            self.persist_blacklist();
        }
        removed
    }

    pub fn status_snapshot(&self) -> serde_json::Value {
        let now = now_secs();
        let active_bans: Vec<BanRecord> = self
            .blacklist
            .read()
            .unwrap()
            .values()
            .filter(|b| b.banned_until_secs > now)
            .cloned()
            .collect();
        let recent_events: Vec<SecurityAuditEvent> =
            self.audit_log.lock().unwrap().iter().cloned().collect();
        let nonce_count = self.seen_nonces.lock().unwrap().len();
        serde_json::json!({
            "require_signature": self.config.require_signature,
            "pow_difficulty": self.config.pow_difficulty,
            "active_bans_count": active_bans.len(),
            "active_bans": active_bans,
            "tracked_nonces": nonce_count,
            "recent_events": recent_events,
        })
    }

    pub fn prune_expired(&self) {
        let now_inst = Instant::now();
        let now_s = now_secs();
        {
            let mut nonces = self.seen_nonces.lock().unwrap();
            nonces.retain(|_, ts| now_inst.duration_since(*ts) < Duration::from_secs(NONCE_TTL_SECS));
        }
        {
            let mut ch = self.consumed_challenges.lock().unwrap();
            ch.retain(|_, ts| now_inst.duration_since(*ts) < Duration::from_secs(POW_TTL_SECS * 2));
        }
        {
            let mut bans = self.blacklist.write().unwrap();
            bans.retain(|_, rec| rec.banned_until_secs > now_s);
        }
        {
            let mut buckets = self.risk_buckets.write().unwrap();
            buckets.retain(|_, b| now_s.saturating_sub(b.window_start_secs) < RISK_WINDOW_SECS * 2);
        }
    }

    fn persist_blacklist(&self) {
        let Some(ref path) = self.blacklist_path else {
            return;
        };
        let now = now_secs();
        let active: Vec<BanRecord> = self
            .blacklist
            .read()
            .unwrap()
            .values()
            .filter(|b| b.banned_until_secs > now)
            .cloned()
            .collect();
        if let Ok(bytes) = serde_json::to_vec_pretty(&active) {
            let _ = atomic_write(path, &bytes);
        }
    }

    /// Verifies signature, timestamp skew (+/-60s), and one-time Nonce anti-replay.
    pub fn verify_request_signature(
        &self,
        ip: IpAddr,
        method: &str,
        path: &str,
        headers: &HeaderMap,
        body_bytes: &[u8],
    ) -> Result<(), (StatusCode, &'static str, &'static str)> {
        let ts_hdr = headers.get("x-qlink-timestamp").and_then(|v| v.to_str().ok());
        let nonce_hdr = headers.get("x-qlink-nonce").and_then(|v| v.to_str().ok());
        let sig_hdr = headers.get("x-qlink-signature").and_then(|v| v.to_str().ok());
        let dev_hdr = headers.get("x-qlink-device-id").and_then(|v| v.to_str().ok());
        let pub_hdr = headers.get("x-qlink-pubkey").and_then(|v| v.to_str().ok());

        let any_sig_header = sig_hdr.is_some() || dev_hdr.is_some() || pub_hdr.is_some();

        if !any_sig_header && !self.config.require_signature {
            // Even in hybrid mode, if timestamp+nonce are provided, validate replay & clock skew
            if let (Some(ts_str), Some(nonce)) = (ts_hdr, nonce_hdr) {
                self.check_timestamp_and_nonce(ip, method, path, ts_str, nonce)?;
            }
            return Ok(());
        }

        let (Some(ts_str), Some(nonce), Some(sig_hex)) = (ts_hdr, nonce_hdr, sig_hdr) else {
            self.record_anomaly(ip, "missing_signature", path, "缺少必填签名头", 25);
            return Err((StatusCode::FORBIDDEN, "signature_missing", "请求缺少安全签名头"));
        };

        self.check_timestamp_and_nonce(ip, method, path, ts_str, nonce)?;

        let body_sha256 = sha256_hex(body_bytes);
        if let Some(claimed_hash) = headers.get("x-qlink-body-sha256").and_then(|v| v.to_str().ok())
        {
            if !claimed_hash.eq_ignore_ascii_case(&body_sha256) {
                self.record_anomaly(ip, "body_tampered", path, "请求体摘要不匹配", 35);
                return Err((StatusCode::FORBIDDEN, "body_tampered", "请求体校验失败"));
            }
        }

        let canonical = format!(
            "QLINK-SIG-V1\n{}\n{}\n{}\n{}\n{}",
            method.to_ascii_uppercase(),
            path,
            ts_str.trim(),
            nonce.trim(),
            body_sha256
        );

        // Mode A: Ed25519 Device Identity Signature (zero shared secret on client!)
        if let (Some(dev_id), Some(pub_hex)) = (dev_hdr, pub_hdr) {
            let Ok(pub_bytes) = hex::decode(pub_hex.trim()) else {
                self.record_anomaly(ip, "bad_signature", path, "公钥格式非法", 25);
                return Err((StatusCode::FORBIDDEN, "invalid_signature", "签名公钥格式非法"));
            };
            let Ok(sig_bytes) = hex::decode(sig_hex.trim()) else {
                self.record_anomaly(ip, "bad_signature", path, "签名格式非法", 25);
                return Err((StatusCode::FORBIDDEN, "invalid_signature", "请求签名格式非法"));
            };
            if pub_bytes.len() != 32
                || derive_device_id(&pub_bytes) != dev_id.trim()
                || !verify_ed25519(&pub_bytes, canonical.as_bytes(), &sig_bytes)
            {
                self.record_anomaly(ip, "bad_signature", path, "Ed25519 验签失败", 25);
                return Err((StatusCode::FORBIDDEN, "invalid_signature", "请求签名校验失败"));
            }
            return Ok(());
        }

        // Mode B: Shared HMAC-BLAKE3 Signature (for server-to-server / configured API clients)
        if let Some(secret) = self.config.hmac_signing_secret {
            let expected = blake3::keyed_hash(&secret, canonical.as_bytes());
            let Ok(got) = hex::decode(sig_hex.trim()) else {
                self.record_anomaly(ip, "bad_signature", path, "HMAC 签名格式非法", 25);
                return Err((StatusCode::FORBIDDEN, "invalid_signature", "请求签名格式非法"));
            };
            if got.len() != 32 || !ct_eq_slice(expected.as_bytes(), &got) {
                self.record_anomaly(ip, "bad_signature", path, "HMAC 验签失败", 25);
                return Err((StatusCode::FORBIDDEN, "invalid_signature", "请求签名校验失败"));
            }
            return Ok(());
        }

        self.record_anomaly(ip, "bad_signature", path, "未提供有效 Ed25519 公钥或 HMAC 签名", 25);
        Err((StatusCode::FORBIDDEN, "invalid_signature", "请求签名无效"))
    }

    fn check_timestamp_and_nonce(
        &self,
        ip: IpAddr,
        method: &str,
        path: &str,
        ts_str: &str,
        nonce_raw: &str,
    ) -> Result<(), (StatusCode, &'static str, &'static str)> {
        let Ok(ts) = ts_str.trim().parse::<u64>() else {
            self.record_anomaly(ip, "bad_timestamp", path, "时间戳格式非法", 25);
            return Err((StatusCode::UNAUTHORIZED, "invalid_timestamp", "请求时间戳非法"));
        };
        let now = now_secs();
        let ts_skew = if self.config.require_signature {
            TIMESTAMP_SKEW_SECS
        } else {
            // In hybrid mode allow +/-15m laptop clock drift without auto-banning normal users
            900
        };
        if ts.abs_diff(now) > ts_skew {
            if self.config.require_signature {
                self.record_anomaly(ip, "expired_timestamp", path, "请求时间戳超出允许窗口", 25);
            }
            return Err((
                StatusCode::UNAUTHORIZED,
                "timestamp_expired",
                "请求已过期，请校准系统时间后重试",
            ));
        }

        let nonce = nonce_raw.trim();
        if nonce.len() < 16 || nonce.len() > 128 || !nonce.chars().all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_') {
            self.record_anomaly(ip, "bad_nonce", path, "Nonce 格式非法", 25);
            return Err((StatusCode::BAD_REQUEST, "invalid_nonce", "请求 Nonce 格式非法"));
        }

        // RFC 9110: HTTP/2 stacks (WebView2/Chromium/proxies) legitimately auto-retry idempotent
        // GET/HEAD/OPTIONS requests with identical headers on GOAWAY/RST_STREAM. Enforce strict
        // single-use nonce anti-replay on state-mutating methods only, never banning GET retries!
        let is_safe_idempotent = method.eq_ignore_ascii_case("GET")
            || method.eq_ignore_ascii_case("HEAD")
            || method.eq_ignore_ascii_case("OPTIONS");
        if is_safe_idempotent {
            return Ok(());
        }

        let mut cache = self.seen_nonces.lock().unwrap();
        let now_inst = Instant::now();
        if cache.len() >= MAX_NONCE_ENTRIES {
            cache.retain(|_, seen| now_inst.duration_since(*seen) < Duration::from_secs(NONCE_TTL_SECS));
        }
        if let Some(prev) = cache.get(nonce) {
            if now_inst.duration_since(*prev) < Duration::from_secs(NONCE_TTL_SECS) {
                drop(cache);
                self.record_anomaly(ip, "replay_attack", path, "检测到重复 Nonce 重放攻击", 50);
                return Err((StatusCode::FORBIDDEN, "replay_detected", "检测到重放请求，已拦截"));
            }
        }
        cache.insert(nonce.to_string(), now_inst);
        Ok(())
    }

    /// Generates a short-lived HMAC-signed cryptographic PoW captcha challenge.
    pub fn issue_pow_challenge(&self) -> PowChallenge {
        let mut id_bytes = [0u8; 12];
        let mut prefix_bytes = [0u8; 16];
        rand::rngs::OsRng.fill_bytes(&mut id_bytes);
        rand::rngs::OsRng.fill_bytes(&mut prefix_bytes);
        let challenge_id = hex::encode(id_bytes);
        let prefix = hex::encode(prefix_bytes);
        let difficulty = self.config.pow_difficulty;
        let expires_at = now_secs() + POW_TTL_SECS;
        let sig = self.sign_pow(&challenge_id, &prefix, difficulty, expires_at);
        PowChallenge {
            challenge_id,
            prefix,
            difficulty,
            expires_at,
            sig,
        }
    }

    fn sign_pow(&self, challenge_id: &str, prefix: &str, difficulty: u8, expires_at: u64) -> String {
        let msg = format!("QLINK-POW-V1:{challenge_id}:{prefix}:{difficulty}:{expires_at}");
        hex::encode(blake3::keyed_hash(&self.pow_secret, msg.as_bytes()).as_bytes())
    }

    pub fn extract_pow_submission(headers: &HeaderMap) -> Option<PowSubmission> {
        let challenge_id = headers.get("x-qlink-pow-id")?.to_str().ok()?.trim().to_string();
        let prefix = headers.get("x-qlink-pow-prefix")?.to_str().ok()?.trim().to_string();
        let difficulty: u8 = headers
            .get("x-qlink-pow-difficulty")?
            .to_str()
            .ok()?
            .trim()
            .parse()
            .ok()?;
        let expires_at: u64 = headers
            .get("x-qlink-pow-expires")?
            .to_str()
            .ok()?
            .trim()
            .parse()
            .ok()?;
        let sig = headers.get("x-qlink-pow-sig")?.to_str().ok()?.trim().to_string();
        let nonce = headers.get("x-qlink-pow-nonce")?.to_str().ok()?.trim().to_string();
        Some(PowSubmission {
            challenge_id,
            prefix,
            difficulty,
            expires_at,
            sig,
            nonce,
        })
    }

    /// Verifies and one-time-consumes a PoW captcha solution.
    pub fn verify_pow_submission(&self, ip: IpAddr, path: &str, sub: &PowSubmission) -> Result<(), &'static str> {
        if sub.expires_at < now_secs() {
            self.record_anomaly(ip, "captcha_expired", path, "人机挑战已过期", 20);
            return Err("人机校验已过期，请刷新重试");
        }
        if sub.difficulty < self.config.pow_difficulty {
            self.record_anomaly(ip, "captcha_downgrade", path, "人机挑战难度篡改", 30);
            return Err("人机校验参数非法");
        }
        let expected_sig = self.sign_pow(&sub.challenge_id, &sub.prefix, sub.difficulty, sub.expires_at);
        if expected_sig.len() != sub.sig.len() || !ct_eq_slice(expected_sig.as_bytes(), sub.sig.as_bytes()) {
            self.record_anomaly(ip, "captcha_forged", path, "人机挑战签名无效", 30);
            return Err("人机校验签名无效");
        }
        if sub.nonce.len() > 32 || !sub.nonce.chars().all(|c| c.is_ascii_alphanumeric()) {
            self.record_anomaly(ip, "captcha_bad_nonce", path, "人机校验解格式非法", 30);
            return Err("人机校验答案无效");
        }
        let digest = sha256_bytes(format!("{}:{}", sub.prefix, sub.nonce).as_bytes());
        if leading_zero_bits(&digest) < sub.difficulty as usize {
            self.record_anomaly(ip, "captcha_failed", path, "PoW 校验未达标", 30);
            return Err("人机校验未通过，请重试");
        }

        // One-time consumption
        let mut used = self.consumed_challenges.lock().unwrap();
        if used.contains_key(&sub.challenge_id) {
            drop(used);
            self.record_anomaly(ip, "captcha_replay", path, "重复提交同一人机挑战", 40);
            return Err("人机校验凭证已使用");
        }
        used.insert(sub.challenge_id.clone(), Instant::now());
        Ok(())
    }

    pub fn try_acquire_ws_slot(self: &Arc<Self>, ip: IpAddr) -> Option<WsIpPermit> {
        let mut map = self.ws_counts.lock().unwrap();
        let count = map.entry(ip).or_insert(0);
        if *count >= self.config.max_ws_per_ip {
            return None;
        }
        *count += 1;
        Some(WsIpPermit {
            ip,
            security: Arc::clone(self),
        })
    }

    pub fn resolve_cors_origin(&self, headers: &HeaderMap) -> Option<String> {
        let origin = headers
            .get(header::ORIGIN)
            .and_then(|v| v.to_str().ok())?
            .trim()
            .trim_end_matches('/');
        if self
            .config
            .allowed_origins
            .iter()
            .any(|allowed| allowed == "*" || allowed.eq_ignore_ascii_case(origin))
        {
            Some(origin.to_string())
        } else {
            None
        }
    }
}

pub struct WsIpPermit {
    ip: IpAddr,
    security: Arc<SecurityState>,
}

impl Drop for WsIpPermit {
    fn drop(&mut self) {
        let mut map = self.security.ws_counts.lock().unwrap();
        if let Some(c) = map.get_mut(&self.ip) {
            if *c <= 1 {
                map.remove(&self.ip);
            } else {
                *c -= 1;
            }
        }
    }
}

pub fn attach_security_headers(resp: &mut Response<Body>) {
    let h = resp.headers_mut();
    h.insert(
        header::X_CONTENT_TYPE_OPTIONS,
        HeaderValue::from_static("nosniff"),
    );
    h.insert(header::X_FRAME_OPTIONS, HeaderValue::from_static("DENY"));
    h.insert(
        header::REFERRER_POLICY,
        HeaderValue::from_static("no-referrer"),
    );
    if !h.contains_key(header::CACHE_CONTROL) {
        h.insert(
            header::CACHE_CONTROL,
            HeaderValue::from_static("no-store, max-age=0"),
        );
    }
    h.insert(
        header::HeaderName::from_static("permissions-policy"),
        HeaderValue::from_static("geolocation=(), microphone=(), camera=()"),
    );
}

pub fn sha256_bytes(data: &[u8]) -> [u8; 32] {
    let mut hasher = Sha256::new();
    hasher.update(data);
    hasher.finalize().into()
}

pub fn sha256_hex(data: &[u8]) -> String {
    hex::encode(sha256_bytes(data))
}

pub fn leading_zero_bits(bytes: &[u8]) -> usize {
    let mut total = 0usize;
    for &b in bytes {
        if b == 0 {
            total += 8;
        } else {
            total += b.leading_zeros() as usize;
            break;
        }
    }
    total
}

/// Solves a PoW challenge (exported for client tools and E2E tests).
pub fn solve_pow_challenge(challenge: &PowChallenge) -> Option<String> {
    for n in 0u64..5_000_000 {
        let digest = sha256_bytes(format!("{}:{n}", challenge.prefix).as_bytes());
        if leading_zero_bits(&digest) >= challenge.difficulty as usize {
            return Some(n.to_string());
        }
    }
    None
}

fn ct_eq_slice(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    let mut diff = 0u8;
    for (&x, &y) in a.iter().zip(b.iter()) {
        diff |= x ^ y;
    }
    diff == 0
}

fn atomic_write(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    if let Some(parent) = path.parent() {
        if !parent.as_os_str().is_empty() {
            std::fs::create_dir_all(parent)?;
        }
    }
    let tmp = path.with_extension("json.tmp");
    std::fs::write(&tmp, bytes)?;
    std::fs::rename(&tmp, path)
}

fn now_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
}
