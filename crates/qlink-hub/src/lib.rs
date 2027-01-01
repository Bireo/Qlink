//! Qlink Hub Library: Signaling WebSocket + Account & Device Directory + Embedded STUN + Embedded Backup UDP Relay.

pub mod accounts;
pub mod masque;
pub mod mobile_files;
pub mod otp;
mod relay_batch;
pub mod security;

use relay_batch::{write_relay_qad_echo, AtomicPeerPair, RecvBatch, SendBatch, UdpBatchSocket};

/// Real-time kill-switch for `QLINK_HUB_RELAY_LEGACY_LOOP` (uncached; no `OnceLock`/`LazyLock`).
/// When enabled (`"1"` / `"true"` / `"on"`), `qlink-hub` falls back to the single-packet
/// `recv_from`/`send_to` relay loop.
pub fn is_hub_relay_legacy_loop() -> bool {
    let Some(raw) = std::env::var_os("QLINK_HUB_RELAY_LEGACY_LOOP") else {
        return false;
    };
    let v = raw.to_string_lossy();
    let t = v.trim();
    t == "1" || t.eq_ignore_ascii_case("true") || t.eq_ignore_ascii_case("on")
}

use accounts::{AccountPublic, AccountStore};
use anyhow::Result;
use axum::body::{to_bytes, Body};
use axum::extract::ws::{Message, WebSocket, WebSocketUpgrade};
use axum::extract::{ConnectInfo, DefaultBodyLimit, Path, Query, Request, State};
use axum::http::{header, HeaderMap, HeaderValue, Method, StatusCode};
use axum::middleware::{self, Next};
use axum::response::{IntoResponse, Response};
use axum::routing::{delete, get, patch, post};
use axum::{Json, Router};
use otp::{classify_otp_target, OtpChannel, OtpGatewayConfig, OtpPurpose, OtpStore};
use security::{
    attach_security_headers, build_governor_layer, SecurityConfig, SecurityState, WsIpPermit,
};
use clap::Parser;
use futures_util::{SinkExt, StreamExt};
use prost::Message as _;
use qlink_net::identity::{derive_device_id, verify_ed25519};
use qlink_net::mux::{
    build_relay_qad_echo, unwrap_v4_mapped, MAGIC_ASSIST, MAGIC_RELAY, RELAY_HEADER_LEN,
};
use qlink_net::stun;
use qlink_proto::signaling::{
    ConnectResponse, Pong, RegisterAck, RelayGrant, SignalBody, SignalEnvelope,
};
use rand::RngCore;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, OnceLock};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
use tokio::net::UdpSocket;
use tokio::sync::{mpsc, RwLock};

#[derive(Parser, Debug, Clone)]
#[command(name = "qlink-hub", about = "Qlink Personal/Team Signaling + STUN + Backup Relay Server")]
pub struct HubArgs {
    #[arg(long, env = "QLINK_HUB_WS_BIND", default_value = "0.0.0.0:9000")]
    pub ws_bind: SocketAddr,
    #[arg(long, env = "QLINK_HUB_STUN_BIND", default_value = "0.0.0.0:3478")]
    pub stun_bind: SocketAddr,
    #[arg(long, env = "QLINK_HUB_RELAY_BIND", default_value = "0.0.0.0:3479")]
    pub relay_bind: SocketAddr,
    #[arg(long, env = "QLINK_HUB_PUBLIC_HOST", default_value = "127.0.0.1")]
    pub public_host: String,
    #[arg(long, env = "QLINK_RELAY_MAX_MBPS", default_value_t = 25)]
    pub relay_max_mbps: u64,
}

#[derive(Clone, Debug)]
pub struct BoundHub {
    pub ws_addr: SocketAddr,
    pub stun_addr: SocketAddr,
    pub relay_addr: SocketAddr,
    pub masque_addr: Option<SocketAddr>,
    pub masque_pin: Option<qlink_net::masque_relay::MasqueRelayPin>,
}

#[derive(Clone)]
enum WsOutFrame {
    Signal(SignalEnvelope),
    Raw(Vec<u8>),
}

#[derive(Clone)]
struct PeerSlot {
    device_id: String,
    hostname: String,
    os_name: String,
    tx: mpsc::Sender<WsOutFrame>,
}

const RELAY_SHARD_COUNT: usize = 64;

fn relay_mono_ms() -> u64 {
    static EPOCH: OnceLock<Instant> = OnceLock::new();
    EPOCH.get_or_init(Instant::now).elapsed().as_millis() as u64
}

/// Stage 6 (QLK-047) + P4 + C4: Lock-free `AtomicPeerPair` SeqLock hot path + `AtomicU64` stats
/// + smooth 200ms token buckets separated for full Relay (`0x03`) vs low-bandwidth BGP Assist
/// (`0x06`), supporting live roaming rebind with strict one-way lock ordering.
/// Real-time kill-switch & budget for minimal-traffic Punch-Assist Bootstrap when `allow_pure_relay = false`.
/// Allows only tiny E2EE QUIC control-plane coordination (handshake + `PunchSync v2` + `SwitchPath`)
/// for up to `QLINK_ASSIST_BOOTSTRAP_SECS` (default 12s) and `QLINK_ASSIST_BOOTSTRAP_KIB` (default 128 KiB),
/// strictly blocking sustained video relay traffic while unlocking 256-socket asymmetric P2P punching.
pub fn assist_bootstrap_window_ms() -> u64 {
    std::env::var("QLINK_ASSIST_BOOTSTRAP_SECS")
        .ok()
        .and_then(|v| v.trim().parse::<u64>().ok())
        .unwrap_or(12)
        .min(30)
        * 1000
}

pub fn assist_bootstrap_max_bytes() -> u64 {
    std::env::var("QLINK_ASSIST_BOOTSTRAP_KIB")
        .ok()
        .and_then(|v| v.trim().parse::<u64>().ok())
        .unwrap_or(128)
        .min(1024)
        * 1024
}

/// Hard Aliyun assist-only ceiling (`<= 1 Mbps` = 125,000 bytes/s) enforced on UDP QAD/assist
/// forwarding whenever `allow_pure_relay == false`.
pub const ASSIST_ONLY_MAX_KBPS: u64 = 1_000;
pub const ASSIST_ONLY_MAX_BPS: u64 = ASSIST_ONLY_MAX_KBPS * 1_000 / 8;
/// Dedicated global QAD (`0x05` / `is_reg`) ceiling (`200 Kbps`) so `0x06` floods can never starve QAD echoes.
pub(crate) const QAD_GLOBAL_BPS: u64 = 25_000;
/// Dedicated global Assist Data (`0x06` assist + `0x03` bootstrap) ceiling (`800 Kbps`).
pub(crate) const ASSIST_DATA_GLOBAL_BPS: u64 = 100_000;
/// Per-session QAD ceiling (`<= 256 B / 200ms`) when `allow_pure_relay == false`.
pub(crate) const QAD_PER_SESSION_BUCKET_200MS_BYTES: u64 = 256;

const _: () = assert!(QAD_GLOBAL_BPS + ASSIST_DATA_GLOBAL_BPS == ASSIST_ONLY_MAX_BPS);

#[inline]
pub(crate) fn effective_assist_data_cap(configured_bps: u64, pure_relay_allowed: bool) -> u64 {
    if pure_relay_allowed {
        configured_bps
    } else if configured_bps == 0 {
        ASSIST_DATA_GLOBAL_BPS
    } else {
        configured_bps.min(ASSIST_DATA_GLOBAL_BPS)
    }
}

/// SEC-2: Short 3-minute TTL for Cloudflare Workers edge relay HMAC tokens.
pub const CF_RELAY_TOKEN_TTL_SECS: u64 = 180;
/// SEC-1: Maximum per-session bandwidth cap advertised/signed in CF relay V2 tokens (10 Mbps).
pub const CF_RELAY_DEFAULT_CAP_KBPS: u32 = 10_240;

fn cf_relay_cap_kbps() -> u32 {
    std::env::var("QLINK_CF_RELAY_CAP_KBPS")
        .ok()
        .and_then(|v| v.trim().parse::<u32>().ok())
        .unwrap_or(CF_RELAY_DEFAULT_CAP_KBPS)
        .clamp(256, CF_RELAY_DEFAULT_CAP_KBPS)
}

fn format_host_port(host: &str, port: u16) -> String {
    let h = host.trim();
    if h.is_empty() {
        return String::new();
    }
    if h.starts_with('[') {
        if h.contains("]:") {
            h.to_string()
        } else {
            format!("{h}:{port}")
        }
    } else if h.contains(':') {
        format!("[{h}]:{port}")
    } else {
        format!("{h}:{port}")
    }
}

fn extract_port_from_addr(addr: &str) -> Option<u16> {
    let trimmed = addr.trim();
    if trimmed.is_empty() {
        return None;
    }
    if let Ok(sa) = trimmed.parse::<SocketAddr>() {
        return Some(sa.port());
    }
    trimmed.rsplit_once(':')?.1.parse::<u16>().ok()
}

fn resolve_public_ipv6_endpoint(
    explicit_env: Option<&str>,
    public_ipv6_host: Option<&str>,
    default_port: Option<u16>,
) -> String {
    if let Some(raw) = explicit_env.map(str::trim).filter(|s| !s.is_empty()) {
        if raw.parse::<std::net::Ipv6Addr>().is_ok() {
            return default_port.map_or_else(String::new, |p| format!("[{raw}]:{p}"));
        }
        return raw.to_string();
    }
    if let (Some(host), Some(port)) = (
        public_ipv6_host.map(str::trim).filter(|s| !s.is_empty()),
        default_port,
    ) {
        return format_host_port(host, port);
    }
    String::new()
}

fn advertised_ipv6_endpoints(state: &HubState) -> (String, String) {
    let public_v6 = std::env::var("QLINK_HUB_PUBLIC_IPV6").ok();
    let stun_v6_env = std::env::var("QLINK_STUN_IPV6_ADDR").ok();
    let relay_v6_env = std::env::var("QLINK_RELAY_UDP_IPV6_ADDR").ok();
    let stun_v6 = resolve_public_ipv6_endpoint(
        stun_v6_env.as_deref(),
        public_v6.as_deref(),
        extract_port_from_addr(&state.public_stun_addr),
    );
    let relay_v6 = resolve_public_ipv6_endpoint(
        relay_v6_env.as_deref(),
        public_v6.as_deref(),
        extract_port_from_addr(&state.public_relay_udp_addr),
    );
    (stun_v6, relay_v6)
}

fn hub_dual_stack_disabled() -> bool {
    std::env::var("QLINK_HUB_DISABLE_DUAL_STACK")
        .ok()
        .is_some_and(|v| matches!(v.trim(), "1" | "true" | "TRUE" | "yes"))
}

struct RelaySession {
    peers_pair: AtomicPeerPair,
    created_at_ms: u64,
    last_active_ms: AtomicU64,
    window_bucket_200ms: AtomicU64,
    window_bytes: AtomicU64,
    assist_bucket_200ms: AtomicU64,
    assist_bytes: AtomicU64,
    qad_bucket_200ms: AtomicU64,
    qad_bytes: AtomicU64,
    bootstrap_started_ms: AtomicU64,
    bootstrap_bytes: AtomicU64,
}

impl RelaySession {
    fn new(now_ms: u64) -> Self {
        let bucket = now_ms / 200;
        Self {
            peers_pair: AtomicPeerPair::new(),
            created_at_ms: now_ms,
            last_active_ms: AtomicU64::new(now_ms),
            window_bucket_200ms: AtomicU64::new(bucket),
            window_bytes: AtomicU64::new(0),
            assist_bucket_200ms: AtomicU64::new(bucket),
            assist_bytes: AtomicU64::new(0),
            qad_bucket_200ms: AtomicU64::new(bucket),
            qad_bytes: AtomicU64::new(0),
            bootstrap_started_ms: AtomicU64::new(0),
            bootstrap_bytes: AtomicU64::new(0),
        }
    }

    #[inline]
    fn resolve_peer_fast(
        &self,
        from_raw: SocketAddr,
        now_ms: u64,
        is_reg: bool,
    ) -> Option<Option<SocketAddr>> {
        self.peers_pair.resolve_peer(from_raw, now_ms, is_reg)
    }

    /// Smooth 200ms-bucket rate check (avoids 990ms blackout stalls from 1s hard cliff windows).
    fn check_bucket_200ms(
        bucket_atom: &AtomicU64,
        bytes_atom: &AtomicU64,
        now_ms: u64,
        n: usize,
        max_bytes_per_sec: u64,
    ) -> bool {
        if max_bytes_per_sec == 0 {
            return true;
        }
        let cur_bucket = now_ms / 200;
        let prev_bucket = bucket_atom.load(Ordering::Relaxed);
        if cur_bucket != prev_bucket
            && bucket_atom
                .compare_exchange(prev_bucket, cur_bucket, Ordering::AcqRel, Ordering::Relaxed)
                .is_ok()
        {
            bytes_atom.store(0, Ordering::Relaxed);
        }
        let bucket_cap = (max_bytes_per_sec / 5).max(4096);
        let used = bytes_atom.fetch_add(n as u64, Ordering::Relaxed) + n as u64;
        used <= bucket_cap
    }

    fn record_and_check_rate(&self, now_ms: u64, n: usize, max_bytes_per_sec: u64) -> bool {
        self.last_active_ms.store(now_ms, Ordering::Relaxed);
        Self::check_bucket_200ms(
            &self.window_bucket_200ms,
            &self.window_bytes,
            now_ms,
            n,
            max_bytes_per_sec,
        )
    }

    fn record_and_check_assist_rate(&self, now_ms: u64, n: usize, max_bytes_per_sec: u64) -> bool {
        self.last_active_ms.store(now_ms, Ordering::Relaxed);
        Self::check_bucket_200ms(
            &self.assist_bucket_200ms,
            &self.assist_bytes,
            now_ms,
            n,
            max_bytes_per_sec,
        )
    }

    /// Exact 200ms-bucket check without the 4 KiB floor (for small per-session QAD caps).
    fn check_bucket_200ms_exact(
        bucket_atom: &AtomicU64,
        bytes_atom: &AtomicU64,
        now_ms: u64,
        n: usize,
        bucket_cap_bytes: u64,
    ) -> bool {
        let cur_bucket = now_ms / 200;
        let prev_bucket = bucket_atom.load(Ordering::Relaxed);
        if cur_bucket != prev_bucket
            && bucket_atom
                .compare_exchange(prev_bucket, cur_bucket, Ordering::AcqRel, Ordering::Relaxed)
                .is_ok()
        {
            bytes_atom.store(0, Ordering::Relaxed);
        }
        let used = bytes_atom.fetch_add(n as u64, Ordering::Relaxed) + n as u64;
        used <= bucket_cap_bytes
    }

    fn record_and_check_qad_rate(&self, now_ms: u64, n: usize) -> bool {
        self.last_active_ms.store(now_ms, Ordering::Relaxed);
        Self::check_bucket_200ms_exact(
            &self.qad_bucket_200ms,
            &self.qad_bytes,
            now_ms,
            n,
            QAD_PER_SESSION_BUCKET_200MS_BYTES,
        )
    }

    /// Strict hard-capped budget for `assist_only` Punch-Assist Bootstrap (`<=12s` from first
    /// non-registration bootstrap packet, hard-capped at `60s` from session creation, and `<=128 KiB`).
    fn record_and_check_bootstrap(&self, now_ms: u64, n: usize) -> bool {
        const MAX_SESSION_AGE_MS: u64 = 60_000;
        let max_win = assist_bootstrap_window_ms();
        let max_bytes = assist_bootstrap_max_bytes();
        if max_win == 0 || max_bytes == 0 {
            return false;
        }
        if now_ms.saturating_sub(self.created_at_ms) > MAX_SESSION_AGE_MS {
            return false;
        }
        let stamp = now_ms.max(1);
        let started_ms = match self.bootstrap_started_ms.compare_exchange(
            0,
            stamp,
            Ordering::AcqRel,
            Ordering::Acquire,
        ) {
            Ok(_) => stamp,
            Err(prev) => prev,
        };
        if now_ms.saturating_sub(started_ms) > max_win {
            return false;
        }
        let add = n as u64;
        let mut cur = self.bootstrap_bytes.load(Ordering::Relaxed);
        loop {
            let next = match cur.checked_add(add) {
                Some(v) if v <= max_bytes => v,
                _ => return false,
            };
            match self.bootstrap_bytes.compare_exchange_weak(
                cur,
                next,
                Ordering::AcqRel,
                Ordering::Relaxed,
            ) {
                Ok(_) => break,
                Err(actual) => cur = actual,
            }
        }
        self.last_active_ms.store(now_ms, Ordering::Relaxed);
        true
    }
}

struct ShardedRelayMap {
    shards: [std::sync::RwLock<HashMap<[u8; 16], Arc<RelaySession>>>; RELAY_SHARD_COUNT],
    count: AtomicUsize,
}

impl ShardedRelayMap {
    fn new() -> Self {
        Self {
            shards: std::array::from_fn(|_| std::sync::RwLock::new(HashMap::new())),
            count: AtomicUsize::new(0),
        }
    }

    #[inline]
    fn shard_idx(token: &[u8; 16]) -> usize {
        (token[0] as usize) & (RELAY_SHARD_COUNT - 1)
    }

    #[inline]
    fn get(&self, token: &[u8; 16]) -> Option<Arc<RelaySession>> {
        let g = self.shards[Self::shard_idx(token)]
            .read()
            .unwrap_or_else(|e| e.into_inner());
        g.get(token).cloned()
    }

    fn insert(&self, token: [u8; 16], sess: RelaySession) {
        let mut g = self.shards[Self::shard_idx(&token)]
            .write()
            .unwrap_or_else(|e| e.into_inner());
        if g.insert(token, Arc::new(sess)).is_none() {
            self.count.fetch_add(1, Ordering::Relaxed);
        }
    }

    fn remove(&self, token: &[u8; 16]) {
        let mut g = self.shards[Self::shard_idx(token)]
            .write()
            .unwrap_or_else(|e| e.into_inner());
        if g.remove(token).is_some() {
            self.count.fetch_sub(1, Ordering::Relaxed);
        }
    }

    /// Strict one-way lock ordering: while holding shard write locks, only atomic `last_active_ms`
    /// and immutable `created_at_ms` are inspected — never `RelaySession` mutexes or other Hub locks.
    fn retain_live(&self, now_ms: u64, max_idle_ms: u64, max_life_ms: u64) {
        let mut total_removed = 0usize;
        for shard in &self.shards {
            let mut g = shard.write().unwrap_or_else(|e| e.into_inner());
            let before = g.len();
            g.retain(|_, s| {
                let last = s.last_active_ms.load(Ordering::Relaxed);
                now_ms.saturating_sub(last) < max_idle_ms
                    && now_ms.saturating_sub(s.created_at_ms) < max_life_ms
            });
            total_removed += before.saturating_sub(g.len());
        }
        if total_removed > 0 {
            self.count.fetch_sub(total_removed, Ordering::Relaxed);
        }
    }

    #[inline]
    fn len(&self) -> usize {
        self.count.load(Ordering::Relaxed)
    }
}

const PENDING_TTL: Duration = Duration::from_secs(60);
const MAX_PENDING_SESSIONS: usize = 1024;
const MAX_CONNECT_REPLAY_ENTRIES: usize = 20_000;
const QR_TTL_MS: u64 = 120_000;

struct PendingSession {
    viewer_tx: mpsc::Sender<WsOutFrame>,
    host_tx: mpsc::Sender<WsOutFrame>,
    target_device_id: String,
    viewer_device_id: String,
    viewer_grant: RelayGrant,
    host_grant: RelayGrant,
    created_at: Instant,
    responded: bool,
}

impl PendingSession {
    fn is_live(&self) -> bool {
        self.created_at.elapsed() < PENDING_TTL
            && !self.viewer_tx.is_closed()
            && !self.host_tx.is_closed()
    }

    fn accepts_response(&self, sender: &mpsc::Sender<WsOutFrame>) -> bool {
        !self.responded && self.is_live() && self.host_tx.same_channel(sender)
    }

    fn peer_for_trickle(&self, sender: &mpsc::Sender<WsOutFrame>) -> Option<mpsc::Sender<WsOutFrame>> {
        if !self.is_live() {
            return None;
        }
        if self.viewer_tx.same_channel(sender) {
            Some(self.host_tx.clone())
        } else if self.host_tx.same_channel(sender) {
            Some(self.viewer_tx.clone())
        } else {
            None
        }
    }
}

#[derive(Clone)]
struct WsRelayTunnel {
    target_device_id: String,
    viewer_device_id: String,
    viewer_tx: mpsc::Sender<WsOutFrame>,
    host_tx: mpsc::Sender<WsOutFrame>,
    last_active_ms: Arc<std::sync::atomic::AtomicU64>,
    created_at_ms: u64,
    /// M-05: Per-session 1-second byte rate limiter for WS Relay (`[0x04]`).
    rate_window_start_ms: Arc<std::sync::atomic::AtomicU64>,
    rate_window_bytes: Arc<std::sync::atomic::AtomicU64>,
}

const MAX_WS_RELAY_TUNNELS: usize = 2048;
const MAX_WS_RELAY_LIFETIME_MS: u64 = 6 * 3600 * 1000;

#[derive(Clone, Debug)]
struct QrSession {
    poll_secret: String,
    device_name: String,
    os_name: String,
    status: String, // "pending" | "scanned" | "confirmed" | "expired"
    account_id: Option<String>,
    expires_at_ms: u64,
}

fn valid_registration_time(timestamp: u64, now: u64) -> bool {
    timestamp.abs_diff(now) <= 300
}

#[derive(Clone, Debug)]
struct ActiveControlLease {
    controller_device_id: String,
    controller_name: String,
    started_at_ms: u64,
    updated_at_ms: u64,
}

#[derive(Clone, Debug, Serialize)]
struct ControlNudgeItem {
    id: String,
    from_device_id: String,
    from_name: String,
    created_at_ms: u64,
}

const CONTROL_LEASE_TTL_MS: u64 = 18_000;
const CONTROL_NUDGE_TTL_MS: u64 = 30_000;
const CONTROL_NUDGE_COOLDOWN_MS: u64 = 4_000;

fn now_unix_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as u64
}

fn hmac_sha256(key: &[u8], data: &[u8]) -> [u8; 32] {
    use sha2::{Digest, Sha256};
    let mut k = [0u8; 64];
    if key.len() > 64 {
        let hashed = Sha256::digest(key);
        k[..32].copy_from_slice(&hashed);
    } else {
        k[..key.len()].copy_from_slice(key);
    }
    let mut ipad = [0x36u8; 64];
    let mut opad = [0x5cu8; 64];
    for i in 0..64 {
        ipad[i] ^= k[i];
        opad[i] ^= k[i];
    }
    let mut inner = Sha256::new();
    inner.update(ipad);
    inner.update(data);
    let inner_digest = inner.finalize();
    let mut outer = Sha256::new();
    outer.update(opad);
    outer.update(inner_digest);
    let out = outer.finalize();
    let mut arr = [0u8; 32];
    arr.copy_from_slice(&out);
    arr
}

/// Signs a short-lived Cloudflare Worker `/ws-relay` URL with V2 role+cap-bound HMAC-SHA256
/// (`QLINK-CF-RELAY-V2:{sid}:{role}:{exp}:{cap_kbps}`) so CF verifies tokens locally without
/// touching Aliyun's account DB and a viewer token can never impersonate a host.
/// Returns empty when unconfigured or when `role` is not `"h"` / `"v"`.
pub fn sign_cf_relay_url(
    base_url: &str,
    secret: &str,
    session_id: &str,
    role: &str,
    expires_unix: u64,
    cap_kbps: u32,
) -> String {
    let base = base_url.trim().trim_end_matches('/');
    let sec = secret.trim();
    let valid_sid = (16..=64).contains(&session_id.len())
        && session_id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-');
    if base.is_empty()
        || sec.is_empty()
        || !valid_sid
        || !matches!(role, "h" | "v")
        || cap_kbps == 0
    {
        return String::new();
    }
    let cap = cap_kbps.min(CF_RELAY_DEFAULT_CAP_KBPS);
    let payload = format!("QLINK-CF-RELAY-V2:{session_id}:{role}:{expires_unix}:{cap}");
    let sig = hex::encode(hmac_sha256(sec.as_bytes(), payload.as_bytes()));
    let sep = if base.contains('?') { '&' } else { '?' };
    format!("{base}{sep}sid={session_id}&role={role}&exp={expires_unix}&cap={cap}&sig={sig}")
}

/// Builds per-role `(viewer_url, host_url)` CF edge relay URLs with `exp = now + 180s`.
/// Server-side enforcement: returns empty strings whenever `allow_cf_relay == false`.
pub fn build_cf_role_urls(
    allow_cf_relay: bool,
    base_url: &str,
    secret: &str,
    session_id: &str,
    now_unix_secs: u64,
    cap_kbps: u32,
) -> (String, String) {
    if !allow_cf_relay {
        return (String::new(), String::new());
    }
    let cf_expires = now_unix_secs.saturating_add(CF_RELAY_TOKEN_TTL_SECS);
    let viewer_url = sign_cf_relay_url(base_url, secret, session_id, "v", cf_expires, cap_kbps);
    let host_url = sign_cf_relay_url(base_url, secret, session_id, "h", cf_expires, cap_kbps);
    (viewer_url, host_url)
}

const TELEMETRY_RING_CAP: usize = 2_000;
const TELEMETRY_RECEIPT_CAP: usize = 16_000;

#[derive(Default)]
struct ConnectTelemetryWindow {
    v2_events: std::collections::VecDeque<qlink_net::diag::ConnectTelemetryReport>,
    legacy_events: std::collections::VecDeque<qlink_net::diag::ConnectTelemetryReport>,
    receipts: HashMap<String, u32>,
    receipt_order: std::collections::VecDeque<(String, u32)>,
}

impl ConnectTelemetryWindow {
    fn contains(&self, event: &qlink_net::diag::ConnectTelemetryReport) -> bool {
        !event.attempt_id.is_empty()
            && self.receipts.get(&event.attempt_id).is_some_and(|seq| *seq >= event.event_seq)
    }

    fn update(&mut self, event: qlink_net::diag::ConnectTelemetryReport) {
        if self.contains(&event) {
            return;
        }
        if event.attempt_id.is_empty() {
            if self.legacy_events.len() >= TELEMETRY_RING_CAP {
                self.legacy_events.pop_front();
            }
            self.legacy_events.push_back(event);
            return;
        }
        let receipt = (event.attempt_id.clone(), event.event_seq);
        self.receipts.insert(receipt.0.clone(), receipt.1);
        self.receipt_order.push_back(receipt);
        if self.receipt_order.len() > TELEMETRY_RECEIPT_CAP {
            if let Some((id, seq)) = self.receipt_order.pop_front() {
                if self.receipts.get(&id) == Some(&seq) {
                    self.receipts.remove(&id);
                }
            }
        }
        if let Some(index) = self.v2_events.iter().position(|old| old.attempt_id == event.attempt_id) {
            self.v2_events.remove(index);
        }
        if self.v2_events.len() >= TELEMETRY_RING_CAP {
            self.v2_events.pop_front();
        }
        self.v2_events.push_back(event);
    }
}

struct ConnectTelemetryStore {
    window: std::sync::Mutex<ConnectTelemetryWindow>,
    log_dir: Option<PathBuf>,
    writer_tx: std::sync::Mutex<Option<std::sync::mpsc::SyncSender<(u64, Vec<u8>)>>>,
    writer_join: std::sync::Mutex<Option<std::thread::JoinHandle<()>>>,
}

impl Drop for ConnectTelemetryStore {
    fn drop(&mut self) {
        if let Ok(mut tx) = self.writer_tx.lock() {
            let _ = tx.take();
        }
        if let Ok(mut handle) = self.writer_join.lock() {
            if let Some(jh) = handle.take() {
                let _ = jh.join();
            }
        }
    }
}

impl ConnectTelemetryStore {
    fn new(data_file: Option<&PathBuf>) -> Self {
        let log_dir = data_file.and_then(|p| p.parent().map(PathBuf::from));
        let mut window = ConnectTelemetryWindow::default();
        if let Some(dir) = &log_dir {
            // Cover the client replay window across a Hub restart, while bounding startup I/O.
            let today = now_unix_ms() / 86_400_000;
            for day in [today.saturating_sub(1), today] {
                Self::restore_day(dir, day, &mut window);
            }
        }
        let (writer_tx, writer_join) = if let Some(dir) = log_dir.clone() {
            let (tx, rx) = std::sync::mpsc::sync_channel::<(u64, Vec<u8>)>(8_192);
            let handle = std::thread::Builder::new()
                .name("qlink-hub-telemetry-io".into())
                .spawn(move || {
                    use std::io::Write;
                    let mut cached: Option<(u64, std::fs::File)> = None;
                    while let Ok((day, line)) = rx.recv() {
                        let reopen = cached.as_ref().is_none_or(|(d, _)| *d != day);
                        if reopen {
                            cached = std::fs::OpenOptions::new()
                                .create(true)
                                .append(true)
                                .open(Self::log_path(&dir, day))
                                .ok()
                                .map(|f| (day, f));
                        }
                        if let Some((_, ref mut file)) = cached {
                            if file.write_all(&line).is_err() {
                                cached = None;
                            }
                        }
                    }
                })
                .ok();
            (handle.as_ref().map(|_| tx), handle)
        } else {
            (None, None)
        };
        Self {
            window: std::sync::Mutex::new(window),
            log_dir,
            writer_tx: std::sync::Mutex::new(writer_tx),
            writer_join: std::sync::Mutex::new(writer_join),
        }
    }

    fn restore_day(
        dir: &std::path::Path,
        day: u64,
        window: &mut ConnectTelemetryWindow,
    ) {
        use std::io::{BufRead, BufReader, Read, Seek, SeekFrom};

        const MAX_RESTORE_BYTES: u64 = 8 * 1024 * 1024;
        let Ok(mut file) = std::fs::File::open(Self::log_path(dir, day)) else { return; };
        let Ok(metadata) = file.metadata() else { return; };
        let offset = metadata.len().saturating_sub(MAX_RESTORE_BYTES);
        if file.seek(SeekFrom::Start(offset)).is_err() {
            return;
        }
        let reader = BufReader::new(file.take(MAX_RESTORE_BYTES));
        for line in reader.split(b'\n').skip(usize::from(offset != 0)).map_while(Result::ok) {
            if let Ok(mut event) = serde_json::from_slice::<qlink_net::diag::ConnectTelemetryReport>(&line) {
                if event.sanitize() {
                    window.update(event);
                }
            }
        }
    }

    fn log_path(dir: &std::path::Path, day: u64) -> PathBuf {
        dir.join(format!("telemetry-day-{day}.jsonl"))
    }

    fn record(&self, mut event: qlink_net::diag::ConnectTelemetryReport) -> std::io::Result<()> {
        if !event.sanitize() {
            return Ok(());
        }
        let line_opt = {
            let mut window = self.window.lock().unwrap_or_else(|e| e.into_inner());
            if window.contains(&event) {
                return Ok(());
            }
            let line = if self.log_dir.is_some() {
                let mut buf = serde_json::to_vec(&event)?;
                buf.push(b'\n');
                Some(buf)
            } else {
                None
            };
            window.update(event);
            line
        };
        if let Some(line) = line_opt {
            let day = now_unix_ms() / 86_400_000;
            if let Ok(guard) = self.writer_tx.lock() {
                if let Some(tx) = guard.as_ref() {
                    if let Err(std::sync::mpsc::TrySendError::Full(_)) = tx.try_send((day, line)) {
                        tracing::warn!("connect telemetry disk writer queue full; dropping persisted line");
                    }
                }
            }
        }
        Ok(())
    }

    fn summarize(&self) -> serde_json::Value {
        let window = self.window.lock().unwrap_or_else(|e| e.into_inner());
        let legacy_events = window.legacy_events.len();
        // Preserve the old dashboard when no upgraded clients are present; keep v2 & legacy rings isolated.
        let use_legacy = window.v2_events.is_empty() && legacy_events > 0;
        let ring = if use_legacy { &window.legacy_events } else { &window.v2_events };
        let total = ring.len();
        let mut observed = 0usize;
        let mut stable = 0usize;
        let mut cellular_observed = 0usize;
        let mut cellular_stable = 0usize;
        let mut short = 0usize;
        let mut ok_count = 0usize;
        let mut p2p_final = 0usize;
        let mut promoted = 0usize;
        let mut cf_count = 0usize;
        let mut aliyun_count = 0usize;
        let mut cf_fallbacks = 0usize;
        let mut by_route: HashMap<String, usize> = HashMap::new();
        let mut by_nat: HashMap<String, usize> = HashMap::new();
        let mut fails: HashMap<String, usize> = HashMap::new();
        let mut total_ms_list: Vec<u32> = Vec::with_capacity(total);
        for e in ring.iter() {
            // Legacy event-only senders had no authorization field.
            let success = e.success && (use_legacy || e.authorized);
            if !use_legacy && e.authorized && e.mode != "force_relay" {
                if let Some(direct) = e.stable_direct_30s {
                    observed += 1;
                    stable += usize::from(direct);
                    if e.cellular {
                        cellular_observed += 1;
                        cellular_stable += usize::from(direct);
                    }
                } else if e.is_final.unwrap_or(e.event_seq >= 3) {
                    short += 1;
                }
            }
            if success {
                ok_count += 1;
                total_ms_list.push(e.total_ms);
            } else if let Some(reason) = e.fail_reason.as_deref().or((!use_legacy).then_some("auth_incomplete")) {
                *fails.entry(reason.to_owned()).or_default() += 1;
            }
            if success && matches!(e.final_route.as_str(), "lan" | "ipv6" | "ipv4_p2p") {
                p2p_final += 1;
            }
            if e.promoted_to_p2p {
                promoted += 1;
            }
            if e.initial_route == "cf_ws" || e.final_route == "cf_ws" {
                cf_count += 1;
            }
            if matches!(e.final_route.as_str(), "aliyun_udp" | "aliyun_ws") {
                aliyun_count += 1;
            }
            if e.cf_fallback_to_aliyun {
                cf_fallbacks += 1;
            }
            *by_route.entry(e.final_route.clone()).or_default() += 1;
            *by_nat.entry(format!("{}->{}", e.local_nat, e.remote_nat)).or_default() += 1;
        }
        total_ms_list.sort_unstable();
        let pct = |p: usize| -> u32 {
            if total_ms_list.is_empty() {
                return 0;
            }
            let idx = (total_ms_list.len().saturating_sub(1) * p) / 100;
            total_ms_list[idx]
        };
        let ratio = |n: usize| -> f64 {
            if total == 0 {
                0.0
            } else {
                ((n as f64 / total as f64) * 1000.0).round() / 10.0
            }
        };
        serde_json::json!({
            "legacy_event_samples": legacy_events,
            "unique_attempts": if use_legacy { 0 } else { total },
            "authorized_observed_30s": observed,
            "stable_direct_30s": stable,
            "cellular_observed_30s": cellular_observed,
            "cellular_stable_direct_30s": cellular_stable,
            "short_authorized_sessions": short,
            "window_samples": total,
            "success_rate_pct": ratio(ok_count),
            "p2p_final_ratio_pct": ratio(p2p_final),
            "promoted_to_p2p_count": promoted,
            "cf_relay_ratio_pct": ratio(cf_count),
            "aliyun_relay_ratio_pct": ratio(aliyun_count),
            "cf_fallback_to_aliyun_count": cf_fallbacks,
            "connect_ms_p50": pct(50),
            "connect_ms_p90": pct(90),
            "connect_ms_p95": pct(95),
            "by_final_route": by_route,
            "by_nat_pair": by_nat,
            "fail_reasons": fails,
        })
    }
}

pub struct HubState {
    hosts: RwLock<HashMap<String, PeerSlot>>,
    /// Ephemeral foreground/session heartbeat map for mobile clients (`device_id -> last_seen_ms`, 65s TTL).
    mobile_presence: RwLock<HashMap<String, u64>>,
    /// Authenticated mobile file-bridge broker (PC <-> Mobile & Mobile <-> Mobile file browsing/transfer).
    mobile_files: mobile_files::MobileFileBroker,
    pending_sessions: RwLock<HashMap<String, PendingSession>>,
    ws_relay_tunnels: RwLock<HashMap<String, WsRelayTunnel>>,
    relay_sessions: ShardedRelayMap,
    control_leases: RwLock<HashMap<String, ActiveControlLease>>,
    control_nudges: RwLock<HashMap<String, Vec<ControlNudgeItem>>>,
    nudge_cooldowns: RwLock<HashMap<(String, String), u64>>,
    power_cooldowns: RwLock<HashMap<String, u64>>,
    connect_req_replays: RwLock<HashMap<(String, String), u64>>,
    qr_sessions: RwLock<HashMap<String, QrSession>>,
    otp_store: Arc<OtpStore>,
    otp_gateways: Arc<OtpGatewayConfig>,
    accounts: Arc<AccountStore>,
    pub security: Arc<SecurityState>,
    public_stun_addr: String,
    public_stun_secondary_addr: String,
    public_relay_udp_addr: String,
    public_masque_addr: String,
    public_masque_pin: Option<qlink_net::masque_relay::MasqueRelayPin>,
    cf_relay_ws_url: String,
    cf_relay_hmac_secret: String,
    telemetry: ConnectTelemetryStore,
    relay_max_bytes_per_sec: u64,
    assist_max_bytes_per_sec: u64,
    global_relay_max_bytes_per_sec: u64,
    bgp_assist_enabled: bool,
    global_bucket_200ms: AtomicU64,
    global_bucket_bytes: AtomicU64,
    qad_global_bucket_200ms: AtomicU64,
    qad_global_bucket_bytes: AtomicU64,
    relay_bytes_total: AtomicU64,
    assist_bytes_total: AtomicU64,
}

impl HubState {
    #[inline]
    pub(crate) fn allow_qad_echo(
        &self,
        sess: &RelaySession,
        now_ms: u64,
        qad_len: usize,
        pure_relay_allowed: bool,
    ) -> bool {
        if pure_relay_allowed {
            return true;
        }
        sess.record_and_check_qad_rate(now_ms, qad_len)
            && RelaySession::check_bucket_200ms(
                &self.qad_global_bucket_200ms,
                &self.qad_global_bucket_bytes,
                now_ms,
                qad_len,
                QAD_GLOBAL_BPS,
            )
    }

    #[inline]
    pub(crate) fn allow_assist_packet(
        &self,
        sess: &RelaySession,
        now_ms: u64,
        n: usize,
        pure_relay_allowed: bool,
    ) -> bool {
        let assist_cap =
            effective_assist_data_cap(self.assist_max_bytes_per_sec, pure_relay_allowed);
        sess.record_and_check_assist_rate(now_ms, n, assist_cap)
            && (pure_relay_allowed
                || RelaySession::check_bucket_200ms(
                    &self.global_bucket_200ms,
                    &self.global_bucket_bytes,
                    now_ms,
                    n,
                    ASSIST_DATA_GLOBAL_BPS,
                ))
    }

    #[inline]
    pub(crate) fn allow_bootstrap_packet(
        &self,
        sess: &RelaySession,
        now_ms: u64,
        n: usize,
    ) -> bool {
        let bootstrap_cap = effective_assist_data_cap(self.relay_max_bytes_per_sec, false);
        sess.record_and_check_bootstrap(now_ms, n)
            && sess.record_and_check_rate(now_ms, n, bootstrap_cap)
            && RelaySession::check_bucket_200ms(
                &self.global_bucket_200ms,
                &self.global_bucket_bytes,
                now_ms,
                n,
                ASSIST_DATA_GLOBAL_BPS,
            )
    }
}

#[derive(Serialize)]
struct DeviceSummary {
    device_id: String,
    hostname: String,
    os_name: String,
    online: bool,
}

#[derive(Serialize)]
pub struct MyDeviceView {
    pub device_id: String,
    pub short_id: String,
    pub hostname: String,
    pub os_name: String,
    pub alias: String,
    pub mac_address: String,
    pub allow_control: bool,
    pub is_favorite: bool,
    pub wallpaper_b64: String,
    #[serde(default)]
    pub assets_hash: String,
    pub hardware: Option<serde_json::Value>,
    pub installed_apps: Vec<accounts::InstalledAppInfo>,
    pub online: bool,
    /// True only when the device currently has an active Host signaling registration
    /// (distinguishes mobile devices running Host mode from mobile Viewer-only heartbeats).
    pub host_online: bool,
    pub in_control: bool,
    pub controlled_by_id: String,
    pub controlled_by_name: String,
    pub control_since_ms: u64,
    pub bound_at_ms: u64,
    pub last_seen_ms: u64,
}

/// Starts Qlink Hub in background tasks and returns the actual bound ports (supports port `:0` for tests).
pub async fn start_hub(args: HubArgs) -> Result<(BoundHub, tokio::task::JoinHandle<Result<()>>)> {
    let data_file = std::env::var_os("QLINK_HUB_DATA_FILE").map(PathBuf::from);
    start_hub_with_store(args, data_file).await
}

/// Starts Qlink Hub with an explicit persistent account/device JSON path (or `None` for in-memory).
pub async fn start_hub_with_store(
    args: HubArgs,
    data_file: Option<PathBuf>,
) -> Result<(BoundHub, tokio::task::JoinHandle<Result<()>>)> {
    start_hub_with_security(args, data_file, SecurityConfig::from_env()).await
}

fn bind_single_udp_dual_stack_or_addr(bind_addr: SocketAddr) -> Result<UdpSocket> {
    use socket2::{Domain, Protocol, Socket, Type};
    // When binding wildcard IPv4 `0.0.0.0:port`, prefer a dual-stack `[::]:port` socket
    // (`IPV6_V6ONLY = false`) so the same STUN/Relay port natively serves BOTH IPv4 and IPv6
    // mobile cellular clients (falling back cleanly to IPv4-only if the host lacks IPv6).
    if bind_addr.is_ipv4() && bind_addr.ip().is_unspecified() && !hub_dual_stack_disabled() {
        let v6_addr = SocketAddr::new(std::net::IpAddr::V6(std::net::Ipv6Addr::UNSPECIFIED), bind_addr.port());
        if let Ok(sock) = Socket::new(Domain::IPV6, Type::DGRAM, Some(Protocol::UDP)) {
            let _ = sock.set_reuse_address(true);
            if sock.set_only_v6(false).is_ok()
                && sock.set_nonblocking(true).is_ok()
                && sock.bind(&v6_addr.into()).is_ok()
            {
                let std_sock: std::net::UdpSocket = sock.into();
                if let Ok(tokio_sock) = UdpSocket::from_std(std_sock) {
                    return Ok(tokio_sock);
                }
            }
        }
    }
    let domain = if bind_addr.is_ipv6() {
        Domain::IPV6
    } else {
        Domain::IPV4
    };
    let sock = Socket::new(domain, Type::DGRAM, Some(Protocol::UDP))?;
    let _ = sock.set_reuse_address(true);
    if bind_addr.is_ipv6() && bind_addr.ip().is_unspecified() {
        let _ = sock.set_only_v6(false);
    }
    sock.set_nonblocking(true)?;
    sock.bind(&bind_addr.into())?;
    let std_sock: std::net::UdpSocket = sock.into();
    Ok(UdpSocket::from_std(std_sock)?)
}

fn bind_explicit_ipv6_udp_socket(bind_addr: SocketAddr) -> Result<UdpSocket> {
    use socket2::{Domain, Protocol, Socket, Type};
    let domain = if bind_addr.is_ipv6() {
        Domain::IPV6
    } else {
        Domain::IPV4
    };
    let sock = Socket::new(domain, Type::DGRAM, Some(Protocol::UDP))?;
    let _ = sock.set_reuse_address(true);
    if bind_addr.is_ipv6() {
        let _ = sock.set_only_v6(true);
    }
    sock.set_nonblocking(true)?;
    sock.bind(&bind_addr.into())?;
    let std_sock: std::net::UdpSocket = sock.into();
    Ok(UdpSocket::from_std(std_sock)?)
}

fn bind_tuned_udp_sockets(bind_addr: SocketAddr, workers: usize, buf_bytes: usize) -> Result<Vec<UdpSocket>> {
    use socket2::{Domain, Protocol, Socket, Type};
    #[cfg(unix)]
    let count = workers.clamp(1, 16);
    #[cfg(not(unix))]
    let count = {
        let _ = workers;
        1usize
    };
    let try_dual_v6 =
        bind_addr.is_ipv4() && bind_addr.ip().is_unspecified() && !hub_dual_stack_disabled();
    let bind_candidates: Vec<(Domain, SocketAddr, bool)> = if try_dual_v6 {
        vec![
            (
                Domain::IPV6,
                SocketAddr::new(
                    std::net::IpAddr::V6(std::net::Ipv6Addr::UNSPECIFIED),
                    bind_addr.port(),
                ),
                true,
            ),
            (Domain::IPV4, bind_addr, false),
        ]
    } else {
        vec![(
            if bind_addr.is_ipv6() {
                Domain::IPV6
            } else {
                Domain::IPV4
            },
            bind_addr,
            bind_addr.is_ipv6() && bind_addr.ip().is_unspecified(),
        )]
    };

    let mut last_err = None;
    for (domain, start_addr, dual_v6) in bind_candidates {
        let mut out = Vec::with_capacity(count);
        let mut actual_bind_addr = start_addr;
        let mut ok = true;
        for idx in 0..count {
            let res: Result<UdpSocket> = (|| {
                let sock = Socket::new(domain, Type::DGRAM, Some(Protocol::UDP))?;
                let _ = sock.set_reuse_address(true);
                if dual_v6 {
                    sock.set_only_v6(false)?;
                }
                #[cfg(unix)]
                if count > 1 {
                    // Must set SO_REUSEPORT on socket 0 BEFORE bind() so `:0` ephemeral port siblings
                    // can also bind to the resolved port without EADDRINUSE.
                    sock.set_reuse_port(true)?;
                }
                let _ = sock.set_recv_buffer_size(buf_bytes);
                let _ = sock.set_send_buffer_size(buf_bytes);
                sock.set_nonblocking(true)?;
                sock.bind(&actual_bind_addr.into())?;
                let std_sock: std::net::UdpSocket = sock.into();
                if idx == 0 {
                    actual_bind_addr = std_sock.local_addr()?;
                }
                Ok(UdpSocket::from_std(std_sock)?)
            })();
            match res {
                Ok(s) => out.push(s),
                Err(e) => {
                    last_err = Some(e);
                    ok = false;
                    break;
                }
            }
        }
        if ok && !out.is_empty() {
            return Ok(out);
        }
    }
    Err(last_err.unwrap_or_else(|| anyhow::anyhow!("failed to bind UDP relay sockets")))
}

/// Starts Qlink Hub with explicit persistent storage and custom `SecurityConfig`.
pub async fn start_hub_with_security(
    args: HubArgs,
    data_file: Option<PathBuf>,
    security_cfg: SecurityConfig,
) -> Result<(BoundHub, tokio::task::JoinHandle<Result<()>>)> {
    start_hub_with_accounts(args, AccountStore::open(data_file)?, security_cfg).await
}

/// Use a preconfigured store, including an isolated in-memory one for local sessions.
/// Telemetry and the blacklist follow this store's persistence policy.
pub async fn start_hub_with_accounts(
    args: HubArgs,
    accounts: AccountStore,
    security_cfg: SecurityConfig,
) -> Result<(BoundHub, tokio::task::JoinHandle<Result<()>>)> {
    let stun_sock = bind_single_udp_dual_stack_or_addr(args.stun_bind)?;
    let default_relay_workers: usize = if cfg!(unix) {
        std::thread::available_parallelism().map_or(2, |n| n.get().clamp(2, 16))
    } else {
        1
    };
    let relay_workers: usize = std::env::var("QLINK_RELAY_WORKERS")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(default_relay_workers);
    let effective_relay_workers = if is_hub_relay_legacy_loop() {
        1
    } else {
        relay_workers
    };
    let relay_socks = bind_tuned_udp_sockets(args.relay_bind, effective_relay_workers, 8 * 1024 * 1024)?;
    let stun_addr = stun_sock.local_addr()?;
    let relay_addr = relay_socks[0].local_addr()?;

    // P4: Bind secondary STUN port (default `3480/udp` when primary is `3478/udp`, or `QLINK_HUB_STUN2_BIND`).
    let stun2_bind: Option<SocketAddr> = match std::env::var("QLINK_HUB_STUN2_BIND") {
        Ok(raw) if !raw.trim().is_empty() => raw.trim().parse().ok(),
        _ => {
            if args.stun_bind.port() == 0 {
                Some(SocketAddr::new(args.stun_bind.ip(), 0))
            } else {
                Some(SocketAddr::new(
                    args.stun_bind.ip(),
                    args.stun_bind.port().saturating_add(2),
                ))
            }
        }
    };
    let stun2_sock = match stun2_bind {
        Some(addr) => match bind_single_udp_dual_stack_or_addr(addr) {
            Ok(s) => Some(s),
            Err(e) => {
                tracing::warn!(bind = %addr, error = %e, "Optional secondary STUN port unavailable; continuing with primary STUN");
                None
            }
        },
        None => None,
    };
    let stun2_local_port = stun2_sock
        .as_ref()
        .and_then(|s| s.local_addr().ok())
        .map(|a| a.port());
    let blacklist_path = accounts
        .storage_path()
        .map(|p| p.with_file_name("security-blacklist.json"));
    let telemetry = ConnectTelemetryStore::new(accounts.storage_path());
    let accounts = Arc::new(accounts);
    let security = Arc::new(SecurityState::new(security_cfg.clone(), blacklist_path));

    let sanitized_public_host = args
        .public_host
        .trim()
        .trim_start_matches("https://")
        .trim_start_matches("http://")
        .trim_start_matches("wss://")
        .trim_start_matches("ws://")
        .split('/')
        .next()
        .unwrap_or("")
        .trim()
        .to_string();
    let stun_ipv6_sock = std::env::var("QLINK_HUB_STUN_IPV6_BIND")
        .ok()
        .and_then(|raw| raw.trim().parse::<SocketAddr>().ok())
        .and_then(|addr| match bind_explicit_ipv6_udp_socket(addr) {
            Ok(s) => Some(s),
            Err(e) => {
                tracing::warn!(bind = %addr, error = %e, "Optional dedicated IPv6 STUN bind unavailable; continuing");
                None
            }
        });
    let relay_ipv6_sock = std::env::var("QLINK_HUB_RELAY_IPV6_BIND")
        .ok()
        .and_then(|raw| raw.trim().parse::<SocketAddr>().ok())
        .and_then(|addr| match bind_explicit_ipv6_udp_socket(addr) {
            Ok(s) => Some(s),
            Err(e) => {
                tracing::warn!(bind = %addr, error = %e, "Optional dedicated IPv6 Relay/QAD bind unavailable; continuing");
                None
            }
        });
    let public_v6_host = std::env::var("QLINK_HUB_PUBLIC_IPV6").ok();
    let stun_v6_env = std::env::var("QLINK_STUN_IPV6_ADDR").ok();
    let stun_v6_port = stun_ipv6_sock
        .as_ref()
        .and_then(|s| s.local_addr().ok())
        .map(|a| a.port())
        .unwrap_or_else(|| stun_addr.port());
    let public_stun_ipv6_addr = resolve_public_ipv6_endpoint(
        stun_v6_env.as_deref(),
        public_v6_host.as_deref(),
        Some(stun_v6_port),
    );
    let public_stun_secondary_addr = std::env::var("QLINK_HUB_PUBLIC_STUN2")
        .ok()
        .map(|v| v.trim().to_string())
        .filter(|v| !v.is_empty())
        .or_else(|| (!public_stun_ipv6_addr.is_empty()).then(|| public_stun_ipv6_addr.clone()))
        .or_else(|| stun2_local_port.map(|p| format_host_port(&sanitized_public_host, p)))
        .unwrap_or_default();
    let assist_max_kbps: u64 = std::env::var("QLINK_ASSIST_MAX_KBPS")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(512)
        .clamp(64, ASSIST_ONLY_MAX_KBPS);
    let global_max_mbps: u64 = std::env::var("QLINK_HUB_GLOBAL_MAX_MBPS")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(0);
    let bgp_assist_enabled = std::env::var("QLINK_ENABLE_BGP_ASSIST")
        .ok()
        .map(|v| !matches!(v.trim().to_ascii_lowercase().as_str(), "0" | "false" | "off"))
        .unwrap_or(true);
    let masque_explicit = std::env::var_os("QLINK_HUB_MASQUE_BIND").is_some();
    let masque_bound = match masque::masque_bind_from_env(args.relay_bind) {
        Some(bind_addr) => match masque::bind_masque_udp_socket(bind_addr) {
            Ok((sock, local_addr)) => Some((sock, local_addr)),
            Err(e) if !masque_explicit && bind_addr.port() == 443 => {
                tracing::warn!(
                    bind = %bind_addr,
                    error = %e,
                    "Default MASQUE :443 UDP bind unavailable; continuing without MASQUE listener"
                );
                None
            }
            Err(e) => return Err(e),
        },
        None => None,
    };
    // Generate/load the actual listener TLS identity exactly once, before any
    // grant can advertise its key. A public address override does not mint a
    // pretend pin when there is no local listener.
    let masque_bound = masque_bound.map(|(sock, addr)| {
        let identity = masque::load_server_identity_from_env()?;
        Ok::<_, anyhow::Error>((sock, addr, identity))
    }).transpose()?;
    let masque_addr = masque_bound.as_ref().map(|(_, addr, _)| *addr);
    let public_masque_addr =
        masque::resolve_public_masque_addr(&sanitized_public_host, masque_addr);
    let public_masque_pin = masque_bound.as_ref().map(|(_, _, identity)| identity.pin.clone());
    let bound_masque_pin = public_masque_pin.clone();
    let state = Arc::new(HubState {
        hosts: RwLock::new(HashMap::new()),
        mobile_presence: RwLock::new(HashMap::new()),
        mobile_files: mobile_files::MobileFileBroker::new(),
        pending_sessions: RwLock::new(HashMap::new()),
        ws_relay_tunnels: RwLock::new(HashMap::new()),
        relay_sessions: ShardedRelayMap::new(),
        control_leases: RwLock::new(HashMap::new()),
        control_nudges: RwLock::new(HashMap::new()),
        nudge_cooldowns: RwLock::new(HashMap::new()),
        power_cooldowns: RwLock::new(HashMap::new()),
        connect_req_replays: RwLock::new(HashMap::new()),
        qr_sessions: RwLock::new(HashMap::new()),
        otp_store: Arc::new(OtpStore::new()),
        otp_gateways: Arc::new(OtpGatewayConfig::from_env()),
        accounts,
        security,
        public_stun_addr: format_host_port(&sanitized_public_host, stun_addr.port()),
        public_stun_secondary_addr,
        public_relay_udp_addr: format_host_port(&sanitized_public_host, relay_addr.port()),
        public_masque_addr,
        public_masque_pin,
        cf_relay_ws_url: std::env::var("QLINK_CF_RELAY_WS_URL")
            .unwrap_or_default()
            .trim()
            .to_string(),
        cf_relay_hmac_secret: std::env::var("QLINK_CF_RELAY_HMAC_SECRET")
            .unwrap_or_default()
            .trim()
            .to_string(),
        telemetry,
        relay_max_bytes_per_sec: args.relay_max_mbps * 1_000_000 / 8,
        assist_max_bytes_per_sec: assist_max_kbps * 1_000 / 8,
        global_relay_max_bytes_per_sec: global_max_mbps * 1_000_000 / 8,
        bgp_assist_enabled,
        global_bucket_200ms: AtomicU64::new(0),
        global_bucket_bytes: AtomicU64::new(0),
        qad_global_bucket_200ms: AtomicU64::new(0),
        qad_global_bucket_bytes: AtomicU64::new(0),
        relay_bytes_total: AtomicU64::new(0),
        assist_bytes_total: AtomicU64::new(0),
    });

    tokio::spawn(run_stun_server(stun_sock));
    if let Some(s2) = stun2_sock {
        tokio::spawn(run_stun_server(s2));
    }
    if let Some(sv6) = stun_ipv6_sock {
        tokio::spawn(run_stun_server(sv6));
    }
    let relay_worker_count = relay_socks.len();
    for sock in relay_socks {
        tokio::spawn(run_relay_server(Arc::new(sock), state.clone()));
    }
    if let Some(rv6) = relay_ipv6_sock {
        tokio::spawn(run_relay_server(Arc::new(rv6), state.clone()));
    }
    let masque_handle = match masque_bound {
        Some((udp_sock, local_addr, identity)) => {
            Some(masque::start_masque_server_on_socket(udp_sock, local_addr, state.clone(), identity)?)
        }
        None => None,
    };
    tracing::info!(
        stun = %state.public_stun_addr,
        stun2 = %state.public_stun_secondary_addr,
        relay = %state.public_relay_udp_addr,
        masque = %state.public_masque_addr,
        relay_workers = relay_worker_count,
        assist_kbps = assist_max_kbps,
        global_max_mbps,
        "P4 dual-STUN & BGP Assist relay workers started"
    );

    let cleanup_state = state.clone();
    tokio::spawn(async move {
        let mut tick = tokio::time::interval(Duration::from_secs(60));
        loop {
            tick.tick().await;
            cleanup_state.pending_sessions.write().await.retain(|_, s| s.is_live());
            let now_ms = now_unix_ms();
            cleanup_state.ws_relay_tunnels.write().await.retain(|_, t| {
                now_ms.saturating_sub(t.last_active_ms.load(std::sync::atomic::Ordering::Relaxed)) < 300_000
                    && now_ms.saturating_sub(t.created_at_ms) < MAX_WS_RELAY_LIFETIME_MS
                    && !t.viewer_tx.is_closed()
                    && !t.host_tx.is_closed()
            });
            let now_mono = relay_mono_ms();
            cleanup_state
                .relay_sessions
                .retain_live(now_mono, 300_000, 3_600_000 * 6);
            cleanup_state
                .qr_sessions
                .write()
                .await
                .retain(|_, q| q.expires_at_ms > now_ms);
            // M-25: Prune control leases, nudges, nudge cooldowns, and login failures.
            cleanup_state.mobile_files.prune_stale(now_ms).await;
            cleanup_state
                .control_leases
                .write()
                .await
                .retain(|_, v| now_ms.saturating_sub(v.updated_at_ms) <= CONTROL_LEASE_TTL_MS);
            cleanup_state.control_nudges.write().await.retain(|_, list| {
                list.retain(|n| now_ms.saturating_sub(n.created_at_ms) <= CONTROL_NUDGE_TTL_MS);
                !list.is_empty()
            });
            cleanup_state
                .nudge_cooldowns
                .write()
                .await
                .retain(|_, &mut ts| now_ms.saturating_sub(ts) < CONTROL_NUDGE_COOLDOWN_MS);
            let now_secs = now_ms / 1000;
            cleanup_state
                .connect_req_replays
                .write()
                .await
                .retain(|_, &mut seen| now_secs.saturating_sub(seen) <= 300);
            cleanup_state.accounts.prune_login_failures();
            // M-26: Prune connect telemetry JSONL files older than 14 days.
            if let Some(ref dir) = cleanup_state.telemetry.log_dir {
                prune_old_telemetry_files(dir, 14);
            }
            cleanup_state.otp_store.prune_expired();
            cleanup_state.security.prune_expired();
        }
    });

    let build_routes = |st: Arc<HubState>, cfg: &SecurityConfig| -> Router<Arc<HubState>> {
        let auth_routes = Router::new()
            .route("/api/auth/register", post(register_handler))
            .route("/api/auth/login", post(login_handler))
            .route("/api/auth/send-code", post(send_code_handler))
            .route("/api/auth/login-code", post(login_code_handler))
            .route("/api/auth/reset-password", post(reset_password_handler))
            .route("/api/account/password", post(change_password_handler))
            .route("/api/account/send-bind-code", post(send_bind_code_handler))
            .route("/api/account/verify-bind", post(verify_bind_handler))
            .layer(middleware::from_fn_with_state(
                st.clone(),
                signature_anti_replay_middleware,
            ))
            .layer(build_governor_layer(&cfg.auth_quota, &cfg.trusted_proxies));

        let captcha_routes = Router::new()
            .route("/api/captcha/challenge", get(captcha_challenge_handler))
            .layer(build_governor_layer(&cfg.captcha_quota, &cfg.trusted_proxies));

        let api_routes = Router::new()
            .route("/devices", get(devices_handler))
            .route("/api/auth/me", get(me_handler))
            .route("/api/auth/refresh", post(refresh_token_handler))
            .route("/api/auth/logout-all", post(logout_all_handler))
            .route("/api/account/sessions", get(list_sessions_handler))
            .route("/api/account/sessions/{sid}", delete(revoke_session_handler))
            .route("/api/account/2fa/setup", post(totp_setup_handler))
            .route("/api/account/2fa/confirm", post(totp_confirm_handler))
            .route("/api/account/2fa/disable", post(totp_disable_handler))
            .route("/api/account/2fa/recovery-codes", post(totp_regenerate_recovery_handler))
            .route("/api/auth/qr/create", post(qr_create_handler))
            .route("/api/auth/qr/status", get(qr_status_handler))
            .route("/api/auth/qr/scan", post(qr_scan_handler))
            .route("/api/auth/qr/confirm", post(qr_confirm_handler))
            .route("/api/auth/qr/cancel", post(qr_cancel_handler))
            .route(
                "/api/account/profile",
                patch(update_profile_handler).post(update_profile_handler),
            )
            .route("/api/account", delete(delete_account_handler))
            .route("/api/account/export", get(export_account_handler))
            .route("/api/devices/mine", get(my_devices_handler))
            .route("/api/devices/{device_id}/assets", get(device_assets_handler))
            .route("/api/devices/bind", post(bind_device_handler))
            .route("/api/devices/heartbeat", post(device_heartbeat_handler))
            .route("/api/devices/{device_id}/control-session", post(control_session_handler))
            .route("/api/devices/{device_id}/nudge", post(nudge_device_handler))
            .route("/api/devices/{device_id}/power", post(power_device_handler))
            .route("/api/devices/{device_id}/unbind", post(unbind_device_handler))
            .route(
                "/api/devices/{device_id}",
                patch(update_device_handler)
                    .post(update_device_handler)
                    .delete(unbind_device_handler),
            )
            .route("/api/admin/security/status", get(admin_security_status_handler))
            .route("/api/admin/security/unban", post(admin_security_unban_handler))
            .route(
                "/api/admin/relay-policy",
                get(admin_relay_policy_handler).post(admin_set_relay_policy_handler),
            )
            .route("/api/admin/p2p-stats", get(admin_p2p_stats_handler))
            .route("/api/dev/diag-list", get(dev_diag_list_handler))
            .layer(middleware::from_fn_with_state(
                st.clone(),
                signature_anti_replay_middleware,
            ))
            .layer(build_governor_layer(&cfg.api_quota, &cfg.trusted_proxies));

        let dev_diag_upload_route = Router::new()
            .route("/api/dev/diag-upload", post(dev_diag_upload_handler))
            .layer(DefaultBodyLimit::max(20 * 1024 * 1024))
            .layer(build_governor_layer(&cfg.api_quota, &cfg.trusted_proxies));

        let telemetry_routes = Router::new()
            .route("/api/telemetry/connect", post(ingest_connect_telemetry_handler))
            .layer(build_governor_layer(&cfg.api_quota, &cfg.trusted_proxies));

        let mobile_file_reply_route = Router::new()
            .route("/api/mobile-files/reply", post(mobile_files::mobile_files_reply_handler))
            .layer(DefaultBodyLimit::max(128 * 1024))
            .layer(build_governor_layer(&cfg.api_quota, &cfg.trusted_proxies));

        let mobile_file_routes = Router::new()
            .route("/api/mobile-files/poll", get(mobile_files::mobile_files_poll_handler))
            .route("/api/mobile-files/list", post(mobile_files::mobile_files_list_handler))
            .route("/api/mobile-files/mkdir", post(mobile_files::mobile_files_mkdir_handler))
            .route("/api/mobile-files/delete", post(mobile_files::mobile_files_delete_handler))
            .route("/api/mobile-files/download", get(mobile_files_transfer_disabled_handler))
            .route(
                "/api/mobile-files/upload",
                post(mobile_files_transfer_disabled_handler)
                    .put(mobile_files_transfer_disabled_handler),
            )
            .route(
                "/api/mobile-files/transfer/{transfer_id}",
                get(mobile_files_transfer_disabled_handler)
                    .post(mobile_files_transfer_disabled_handler)
                    .put(mobile_files_transfer_disabled_handler),
            )
            .layer(build_governor_layer(&cfg.api_quota, &cfg.trusted_proxies));

        let ws_routes = Router::new()
            .route("/ws", get(ws_handler))
            .layer(build_governor_layer(&cfg.ws_quota, &cfg.trusted_proxies));

        Router::new()
            .route("/health", get(health_handler))
            .route("/api/update/latest", get(latest_update_handler))
            .route("/api/update/dev", get(latest_update_handler))
            .route("/api/update/altstore-source.json", get(altstore_source_handler))
            .merge(auth_routes)
            .merge(captcha_routes)
            .merge(api_routes)
            .merge(dev_diag_upload_route)
            .merge(telemetry_routes)
            .merge(mobile_file_reply_route)
            .merge(mobile_file_routes)
            .merge(ws_routes)
    };

    let app = Router::new()
        .merge(build_routes(state.clone(), &security_cfg))
        .nest("/api/qlink", build_routes(state.clone(), &security_cfg))
        .fallback(not_found_scanner_trap)
        .layer(DefaultBodyLimit::max(1024 * 1024))
        .layer(middleware::from_fn_with_state(
            state.clone(),
            blacklist_and_audit_middleware,
        ))
        .layer(middleware::from_fn_with_state(
            state.clone(),
            cors_middleware,
        ))
        .with_state(state.clone());

    let listener = tokio::net::TcpListener::bind(args.ws_bind).await?;
    let ws_addr = listener.local_addr()?;
    tracing::info!(
        ws = %ws_addr,
        stun = %state.public_stun_addr,
        relay = %state.public_relay_udp_addr,
        require_signature = state.security.config.require_signature,
        "Qlink Hub started (Hardened Signaling + Accounts + STUN + Backup Relay)"
    );
    let handle = tokio::spawn(async move {
        let _masque_guard = masque_handle;
        let res = axum::serve(
            listener,
            app.into_make_service_with_connect_info::<SocketAddr>(),
        )
        .with_graceful_shutdown(async {
            let _ = tokio::signal::ctrl_c().await;
            tracing::info!("Qlink Hub received shutdown signal; draining connections");
        })
        .await;
        if let Some(h) = _masque_guard {
            h.shutdown();
        }
        res?;
        Ok(())
    });
    Ok((
        BoundHub {
            ws_addr,
            stun_addr,
            relay_addr,
            masque_addr,
            masque_pin: bound_masque_pin,
        },
        handle,
    ))
}

async fn cors_middleware(
    State(state): State<Arc<HubState>>,
    req: Request,
    next: Next,
) -> Response {
    let is_options = req.method() == Method::OPTIONS;
    let allowed_origin = state.security.resolve_cors_origin(req.headers());
    let mut resp = if is_options {
        StatusCode::NO_CONTENT.into_response()
    } else {
        next.run(req).await
    };
    let h = resp.headers_mut();
    if let Some(origin) = allowed_origin {
        if let Ok(val) = HeaderValue::from_str(&origin) {
            h.insert(header::ACCESS_CONTROL_ALLOW_ORIGIN, val);
            if !h.contains_key(header::VARY) {
                h.insert(header::VARY, HeaderValue::from_static("Origin"));
            }
        }
    }
    h.insert(
        header::ACCESS_CONTROL_ALLOW_METHODS,
        HeaderValue::from_static("GET, POST, PATCH, DELETE, OPTIONS"),
    );
    h.insert(
        header::ACCESS_CONTROL_ALLOW_HEADERS,
        HeaderValue::from_static(
            "Authorization, Content-Type, If-None-Match, X-Qlink-Timestamp, X-Qlink-Nonce, X-Qlink-Device-Id, X-Qlink-Pubkey, X-Qlink-Signature, X-Qlink-Body-Sha256, X-Qlink-Captcha-Token, X-Qlink-Pow-Id, X-Qlink-Pow-Prefix, X-Qlink-Pow-Difficulty, X-Qlink-Pow-Expires, X-Qlink-Pow-Sig, X-Qlink-Pow-Nonce",
        ),
    );
    h.insert(
        header::ACCESS_CONTROL_EXPOSE_HEADERS,
        HeaderValue::from_static("ETag"),
    );
    h.insert(
        header::ACCESS_CONTROL_MAX_AGE,
        HeaderValue::from_static("86400"),
    );
    attach_security_headers(&mut resp);
    resp
}

async fn blacklist_and_audit_middleware(
    State(state): State<Arc<HubState>>,
    req: Request,
    next: Next,
) -> Response {
    let peer = req.extensions().get::<ConnectInfo<SocketAddr>>().map(|c| c.0);
    let ip = state.security.client_ip(peer, req.headers());
    let path = req.uri().path().to_string();
    let has_valid_account = extract_bearer(req.headers())
        .and_then(|tok| state.accounts.verify_token(tok))
        .is_some();

    if let Some(ban) = state.security.check_banned(ip) {
        // Shared provincial 5G CGNAT protection: never lock out a cryptographically valid
        // logged-in Qlink user due to rate-limit/ws-slot noise from the same carrier NAT IP
        // (while still enforcing manual/scanner/auth bans on unauthenticated or auth routes).
        let is_rate_ban = ban.reason.starts_with("rate_limited")
            || ban.reason.starts_with("ws_conn_limit");
        if !(has_valid_account && is_rate_ban) {
            return (
                StatusCode::FORBIDDEN,
                Json(serde_json::json!({
                    "error": "当前来源 IP 因触发安全风控已被临时封禁",
                    "code": "ip_blacklisted",
                    "banned_until": ban.banned_until_secs,
                })),
            )
                .into_response();
        }
    }

    let resp = next.run(req).await;
    if resp.status() == StatusCode::TOO_MANY_REQUESTS
        && !has_valid_account
        && !path.ends_with("/ws")
    {
        state
            .security
            .record_anomaly(ip, "rate_limited", &path, "触发接口限流阈值", 6);
    }
    resp
}

async fn signature_anti_replay_middleware(
    State(state): State<Arc<HubState>>,
    req: Request,
    next: Next,
) -> Response {
    let peer = req.extensions().get::<ConnectInfo<SocketAddr>>().map(|c| c.0);
    let ip = state.security.client_ip(peer, req.headers());
    let method = req.method().as_str().to_string();
    let path = req.uri().path().to_string();
    let (parts, body) = req.into_parts();

    let body_bytes = match to_bytes(body, 1024 * 1024).await {
        Ok(b) => b,
        Err(_) => {
            state
                .security
                .record_anomaly(ip, "oversized_body", &path, "请求体超出安全大小上限", 20);
            return (
                StatusCode::PAYLOAD_TOO_LARGE,
                Json(serde_json::json!({
                    "error": "请求体超过安全大小限制",
                    "code": "payload_too_large"
                })),
            )
                .into_response();
        }
    };

    if let Err((status, code, msg)) = state.security.verify_request_signature(
        ip,
        &method,
        &path,
        &parts.headers,
        &body_bytes,
    ) {
        return (
            status,
            Json(serde_json::json!({ "error": msg, "code": code })),
        )
            .into_response();
    }

    let rebuilt = Request::from_parts(parts, Body::from(body_bytes));
    next.run(rebuilt).await
}

async fn not_found_scanner_trap(
    State(state): State<Arc<HubState>>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
    req: Request,
) -> impl IntoResponse {
    let path = req.uri().path();
    let lower = path.to_ascii_lowercase();
    let suspicious = lower.contains(".env")
        || lower.contains("wp-admin")
        || lower.contains("phpmyadmin")
        || lower.contains("/.git")
        || lower.contains("/etc/passwd")
        || lower.contains("actuator");
    if suspicious {
        let ip = state.security.client_ip(Some(peer), &headers);
        state
            .security
            .record_anomaly(ip, "scanner_probe", path, "探测敏感/不存在路径", 30);
    }
    (
        StatusCode::NOT_FOUND,
        Json(serde_json::json!({ "error": "Not Found" })),
    )
}

fn extract_bearer(headers: &HeaderMap) -> Option<&str> {
    let raw = headers.get(header::AUTHORIZATION)?.to_str().ok()?;
    raw.strip_prefix("Bearer ").or_else(|| raw.strip_prefix("bearer "))
}

fn extract_device_id_header(state: &HubState, headers: &HeaderMap) -> Option<String> {
    let raw = headers
        .get("x-qlink-device-id")
        .and_then(|v| v.to_str().ok())
        .map(str::trim)
        .filter(|s| !s.is_empty() && s.len() <= 96)?;
    Some(state.accounts.resolve_device_id(raw))
}

async fn push_allow_control_sync_to_online_host(
    state: &HubState,
    host_device_id: &str,
    allow_control: bool,
) -> bool {
    let canonical_host = state.accounts.resolve_device_id(host_device_id);
    let host_tx = {
        let hosts = state.hosts.read().await;
        hosts.get(&canonical_host).map(|h| h.tx.clone())
    };
    let Some(tx) = host_tx else {
        return false;
    };
    let env = SignalEnvelope::wrap(SignalBody::AllowControlSync(
        qlink_proto::signaling::AllowControlSync {
            allow_control,
            ts_unix: now_unix_ms() / 1000,
        },
    ));
    tx.try_send(WsOutFrame::Signal(env)).is_ok()
}

async fn push_force_disconnect_to_online_host(
    state: &HubState,
    host_device_id: &str,
    viewer_device_id: &str,
    reason: &str,
    revoke_control: bool,
) -> bool {
    let canonical_host = state.accounts.resolve_device_id(host_device_id);
    let canonical_viewer = if viewer_device_id.trim().is_empty() {
        String::new()
    } else {
        state.accounts.resolve_device_id(viewer_device_id)
    };
    let ts_unix = now_unix_ms() / 1000;
    let host_tx = {
        let hosts = state.hosts.read().await;
        hosts.get(&canonical_host).map(|h| h.tx.clone())
    };
    let mut sent = false;
    if let Some(tx) = host_tx {
        let env = SignalEnvelope::wrap(SignalBody::ForceDisconnect(
            qlink_proto::signaling::ForceDisconnect {
                reason: reason.to_string(),
                target_device_id: canonical_host.clone(),
                viewer_device_id: canonical_viewer.clone(),
                revoke_control,
                ts_unix,
            },
        ));
        sent = tx.try_send(WsOutFrame::Signal(env)).is_ok();
    }

    if canonical_viewer.is_empty() {
        state.control_leases.write().await.remove(&canonical_host);
        state.control_nudges.write().await.remove(&canonical_host);
    } else {
        let mut leases = state.control_leases.write().await;
        if leases
            .get(&canonical_host)
            .is_some_and(|l| l.controller_device_id == canonical_viewer)
        {
            leases.remove(&canonical_host);
        }
    }

    let mut removed_tokens: Vec<[u8; 16]> = Vec::new();
    {
        let mut pending = state.pending_sessions.write().await;
        pending.retain(|_, s| {
            let match_host = s.target_device_id == canonical_host;
            let match_viewer =
                canonical_viewer.is_empty() || s.viewer_device_id == canonical_viewer;
            if match_host && match_viewer {
                if let Ok(tok) = <[u8; 16]>::try_from(s.viewer_grant.session_token.as_slice()) {
                    removed_tokens.push(tok);
                }
                false
            } else {
                true
            }
        });
    }
    for tok in removed_tokens {
        state.relay_sessions.remove(&tok);
    }
    {
        let mut tunnels = state.ws_relay_tunnels.write().await;
        tunnels.retain(|_, t| {
            !(t.target_device_id == canonical_host
                && (canonical_viewer.is_empty() || t.viewer_device_id == canonical_viewer))
        });
    }
    sent
}

async fn evict_device_everywhere(
    state: &HubState,
    device_id: &str,
    reason: &str,
    revoke_control: bool,
) {
    let canonical = state.accounts.resolve_device_id(device_id);
    if canonical.is_empty() {
        return;
    }
    let _ = push_force_disconnect_to_online_host(state, &canonical, "", reason, revoke_control).await;

    let mut controlled_targets: Vec<String> = Vec::new();
    {
        let leases = state.control_leases.read().await;
        for (target, lease) in leases.iter() {
            if lease.controller_device_id == canonical && !controlled_targets.contains(target) {
                controlled_targets.push(target.clone());
            }
        }
    }
    {
        let pending = state.pending_sessions.read().await;
        for s in pending.values() {
            if s.viewer_device_id == canonical && !controlled_targets.contains(&s.target_device_id) {
                controlled_targets.push(s.target_device_id.clone());
            }
        }
    }
    {
        let tunnels = state.ws_relay_tunnels.read().await;
        for t in tunnels.values() {
            if t.viewer_device_id == canonical && !controlled_targets.contains(&t.target_device_id) {
                controlled_targets.push(t.target_device_id.clone());
            }
        }
    }
    for target in controlled_targets {
        let _ = push_force_disconnect_to_online_host(state, &target, &canonical, reason, false).await;
    }
}

fn require_account(state: &HubState, headers: &HeaderMap) -> Result<AccountPublic, (StatusCode, Json<serde_json::Value>)> {
    let token = extract_bearer(headers).ok_or_else(|| {
        (
            StatusCode::UNAUTHORIZED,
            Json(serde_json::json!({ "error": "未登录或登录已过期" })),
        )
    })?;
    state.accounts.verify_token(token).ok_or_else(|| {
        (
            StatusCode::UNAUTHORIZED,
            Json(serde_json::json!({ "error": "登录令牌无效或已过期，请重新登录" })),
        )
    })
}

fn require_admin(
    state: &HubState,
    headers: &HeaderMap,
) -> Result<AccountPublic, (StatusCode, Json<serde_json::Value>)> {
    let user = require_account(state, headers)?;
    if !user.is_admin {
        return Err((
            StatusCode::FORBIDDEN,
            Json(serde_json::json!({ "error": "仅管理员可访问此接口", "code": "admin_required" })),
        ));
    }
    Ok(user)
}

fn check_captcha_gate(
    state: &HubState,
    ip: std::net::IpAddr,
    path: &str,
    headers: &HeaderMap,
    is_register: bool,
) -> Result<(), (StatusCode, Json<serde_json::Value>)> {
    if !state.security.requires_captcha(ip, is_register) {
        return Ok(());
    }
    match SecurityState::extract_pow_submission(headers) {
        Some(sub) => state
            .security
            .verify_pow_submission(ip, path, &sub)
            .map_err(|msg| {
                (
                    StatusCode::FORBIDDEN,
                    Json(serde_json::json!({
                        "error": msg,
                        "code": "captcha_invalid",
                        "challenge_mode": "pow",
                        "challenge": state.security.issue_pow_challenge(),
                    })),
                )
            }),
        None => Err((
            StatusCode::PRECONDITION_REQUIRED,
            Json(serde_json::json!({
                "error": "检测到风险操作，请完成安全人机校验",
                "code": "captcha_required",
                "challenge_mode": "pow",
                "challenge": state.security.issue_pow_challenge(),
            })),
        )),
    }
}

async fn captcha_challenge_handler(State(state): State<Arc<HubState>>) -> impl IntoResponse {
    (StatusCode::OK, Json(state.security.issue_pow_challenge()))
}

#[derive(Deserialize)]
struct RegisterReq {
    username: String,
    password: String,
    #[serde(default)]
    display_name: Option<String>,
    #[serde(default)]
    code: Option<String>,
    #[serde(default)]
    channel: Option<String>,
}

async fn register_handler(
    State(state): State<Arc<HubState>>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
    Json(req): Json<RegisterReq>,
) -> impl IntoResponse {
    let ip = state.security.client_ip(Some(peer), &headers);
    if let Err(err) = check_captcha_gate(&state, ip, "/api/auth/register", &headers, true) {
        return err;
    }
    let mut email_verified = false;
    let mut phone_verified = false;
    if let Some(otp_code) = req.code.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        let preferred = OtpChannel::parse(req.channel.as_deref());
        let target = match classify_otp_target(&req.username, preferred) {
            Ok(t) => t,
            Err(e) => {
                return (
                    StatusCode::BAD_REQUEST,
                    Json(serde_json::json!({ "error": e.to_string() })),
                );
            }
        };
        if target.channel == OtpChannel::Sms {
            return (
                StatusCode::BAD_REQUEST,
                Json(serde_json::json!({ "error": "手机号登录与注册暂已下线，请使用邮箱注册" })),
            );
        }
        if let Err(e) = state
            .otp_store
            .verify_and_consume(&target.normalized, OtpPurpose::Login, otp_code)
        {
            return (
                StatusCode::UNAUTHORIZED,
                Json(serde_json::json!({ "error": e.to_string() })),
            );
        }
        if target.channel == OtpChannel::Email {
            email_verified = true;
        } else {
            phone_verified = true;
        }
    }
    match state.accounts.register_with_verified(
        &req.username,
        &req.password,
        req.display_name.as_deref(),
        email_verified,
        phone_verified,
    ) {
        Ok((token, user)) => (
            StatusCode::OK,
            Json(serde_json::json!({ "token": token, "user": user })),
        ),
        Err(e) => (
            StatusCode::BAD_REQUEST,
            Json(serde_json::json!({ "error": e.to_string() })),
        ),
    }
}

#[derive(Deserialize)]
struct SendCodeReq {
    account: String,
    #[serde(default)]
    channel: Option<String>,
    #[serde(default)]
    purpose: Option<String>,
}

async fn send_code_handler(
    State(state): State<Arc<HubState>>,
    Json(req): Json<SendCodeReq>,
) -> impl IntoResponse {
    let preferred = OtpChannel::parse(req.channel.as_deref());
    let purpose = OtpPurpose::parse(req.purpose.as_deref());
    let target = match classify_otp_target(&req.account, preferred) {
        Ok(t) => t,
        Err(e) => {
            return (
                StatusCode::BAD_REQUEST,
                Json(serde_json::json!({ "error": e.to_string() })),
            );
        }
    };
    if target.channel == OtpChannel::Sms {
        return (
            StatusCode::BAD_REQUEST,
            Json(serde_json::json!({ "error": "手机号登录暂已下线，请使用邮箱登录" })),
        );
    }
    let (code, expires_in_sec) = match state.otp_store.issue(&target.normalized, purpose) {
        Ok(v) => v,
        Err(e) => {
            return (
                StatusCode::TOO_MANY_REQUESTS,
                Json(serde_json::json!({ "error": e.to_string() })),
            );
        }
    };
    match state.otp_gateways.dispatch(&target, &code, purpose).await {
        Ok(provider) => (
            StatusCode::OK,
            Json(serde_json::json!({
                "ok": true,
                "channel": target.channel.as_str(),
                "provider": provider,
                "masked_target": target.masked,
                "expires_in_sec": expires_in_sec,
            })),
        ),
        Err(e) => {
            state.otp_store.revoke(&target.normalized, purpose);
            (
                StatusCode::SERVICE_UNAVAILABLE,
                Json(serde_json::json!({ "error": e.to_string() })),
            )
        }
    }
}

#[derive(Deserialize)]
struct LoginCodeReq {
    account: String,
    code: String,
    #[serde(default)]
    channel: Option<String>,
    #[serde(default)]
    totp_code: Option<String>,
}

async fn login_code_handler(
    State(state): State<Arc<HubState>>,
    headers: HeaderMap,
    Json(req): Json<LoginCodeReq>,
) -> impl IntoResponse {
    let preferred = OtpChannel::parse(req.channel.as_deref());
    let target = match classify_otp_target(&req.account, preferred) {
        Ok(t) => t,
        Err(e) => {
            return (
                StatusCode::BAD_REQUEST,
                Json(serde_json::json!({ "error": e.to_string() })),
            );
        }
    };
    if target.channel == OtpChannel::Sms {
        return (
            StatusCode::BAD_REQUEST,
            Json(serde_json::json!({ "error": "手机号登录暂已下线，请使用邮箱登录" })),
        );
    }
    if let Err(e) = state
        .otp_store
        .verify_without_consuming(&target.normalized, OtpPurpose::Login, &req.code)
    {
        return (
            StatusCode::UNAUTHORIZED,
            Json(serde_json::json!({ "error": e.to_string() })),
        );
    }
    let dev_id = extract_device_id_header(&state, &headers);
    match state.accounts.ensure_account_for_otp_with_totp_and_device(
        &target.normalized,
        target.channel == OtpChannel::Email,
        target.plain_phone.as_deref(),
        req.totp_code.as_deref(),
        dev_id.as_deref(),
    ) {
        Ok((token, user)) => {
            state.otp_store.revoke(&target.normalized, OtpPurpose::Login);
            (
                StatusCode::OK,
                Json(serde_json::json!({ "token": token, "user": user })),
            )
        }
        Err(e) => (
            StatusCode::BAD_REQUEST,
            Json(serde_json::json!({ "error": e.to_string() })),
        ),
    }
}

#[derive(Deserialize)]
struct ResetPasswordReq {
    account: String,
    code: String,
    new_password: String,
    #[serde(default)]
    totp_code: Option<String>,
}

async fn reset_password_handler(
    State(state): State<Arc<HubState>>,
    Json(req): Json<ResetPasswordReq>,
) -> impl IntoResponse {
    let target = match classify_otp_target(&req.account, None) {
        Ok(t) => t,
        Err(e) => {
            return (
                StatusCode::BAD_REQUEST,
                Json(serde_json::json!({ "error": e.to_string() })),
            );
        }
    };
    if target.channel == OtpChannel::Sms {
        return (
            StatusCode::BAD_REQUEST,
            Json(serde_json::json!({ "error": "手机号验证暂已下线，请使用邮箱重置密码" })),
        );
    }
    if let Err(e) = state
        .otp_store
        .verify_without_consuming(&target.normalized, OtpPurpose::Reset, &req.code)
    {
        return (
            StatusCode::UNAUTHORIZED,
            Json(serde_json::json!({ "error": e.to_string() })),
        );
    }
    match state.accounts.reset_password_by_identifier_with_totp(
        &target.normalized,
        target.plain_phone.as_deref(),
        &req.new_password,
        req.totp_code.as_deref(),
    ) {
        Ok((token, user)) => {
            state.otp_store.revoke(&target.normalized, OtpPurpose::Reset);
            (
                StatusCode::OK,
                Json(serde_json::json!({ "token": token, "user": user })),
            )
        }
        Err(e) => (
            StatusCode::BAD_REQUEST,
            Json(serde_json::json!({ "error": e.to_string() })),
        ),
    }
}

#[derive(Deserialize)]
struct VerifyBindReq {
    target: String,
    code: String,
    #[serde(default)]
    channel: Option<String>,
}

#[derive(Deserialize)]
struct SendBindCodeReq {
    #[serde(default)]
    target: Option<String>,
    #[serde(default)]
    account: Option<String>,
    #[serde(default)]
    channel: Option<String>,
}

async fn send_bind_code_handler(
    State(state): State<Arc<HubState>>,
    headers: HeaderMap,
    Json(req): Json<SendBindCodeReq>,
) -> impl IntoResponse {
    if let Err(err) = require_account(&state, &headers) {
        return err;
    }
    let raw_target = req
        .target
        .as_deref()
        .or(req.account.as_deref())
        .unwrap_or("")
        .trim();
    if raw_target.is_empty() {
        return (
            StatusCode::BAD_REQUEST,
            Json(serde_json::json!({ "error": "请输入需要绑定的邮箱地址" })),
        );
    }
    let preferred = OtpChannel::parse(req.channel.as_deref());
    let target = match classify_otp_target(raw_target, preferred) {
        Ok(t) => t,
        Err(e) => {
            return (
                StatusCode::BAD_REQUEST,
                Json(serde_json::json!({ "error": e.to_string() })),
            );
        }
    };
    if target.channel == OtpChannel::Sms {
        return (
            StatusCode::BAD_REQUEST,
            Json(serde_json::json!({ "error": "手机号绑定暂已下线，请绑定邮箱" })),
        );
    }
    let (code, expires_in_sec) = match state.otp_store.issue(&target.normalized, OtpPurpose::Bind) {
        Ok(v) => v,
        Err(e) => {
            return (
                StatusCode::TOO_MANY_REQUESTS,
                Json(serde_json::json!({ "error": e.to_string() })),
            );
        }
    };
    match state
        .otp_gateways
        .dispatch(&target, &code, OtpPurpose::Bind)
        .await
    {
        Ok(provider) => (
            StatusCode::OK,
            Json(serde_json::json!({
                "ok": true,
                "channel": target.channel.as_str(),
                "provider": provider,
                "masked_target": target.masked,
                "expires_in_sec": expires_in_sec,
            })),
        ),
        Err(e) => {
            state.otp_store.revoke(&target.normalized, OtpPurpose::Bind);
            (
                StatusCode::SERVICE_UNAVAILABLE,
                Json(serde_json::json!({ "error": e.to_string() })),
            )
        }
    }
}

async fn verify_bind_handler(
    State(state): State<Arc<HubState>>,
    headers: HeaderMap,
    Json(req): Json<VerifyBindReq>,
) -> impl IntoResponse {
    let user = match require_account(&state, &headers) {
        Ok(u) => u,
        Err(err) => return err,
    };
    let preferred = OtpChannel::parse(req.channel.as_deref());
    let target = match classify_otp_target(&req.target, preferred) {
        Ok(t) => t,
        Err(e) => {
            return (
                StatusCode::BAD_REQUEST,
                Json(serde_json::json!({ "error": e.to_string() })),
            );
        }
    };
    if target.channel == OtpChannel::Sms {
        return (
            StatusCode::BAD_REQUEST,
            Json(serde_json::json!({ "error": "手机号绑定暂已下线，请绑定邮箱" })),
        );
    }
    if let Err(e) = state
        .otp_store
        .verify_and_consume(&target.normalized, OtpPurpose::Bind, &req.code)
    {
        return (
            StatusCode::UNAUTHORIZED,
            Json(serde_json::json!({ "error": e.to_string() })),
        );
    }
    match state.accounts.bind_verified_contact(
        &user.id,
        &target.normalized,
        target.channel == OtpChannel::Email,
    ) {
        Ok(updated) => (StatusCode::OK, Json(serde_json::json!({ "user": updated }))),
        Err(e) => (
            StatusCode::BAD_REQUEST,
            Json(serde_json::json!({ "error": e.to_string() })),
        ),
    }
}

#[derive(Deserialize)]
struct QrCreateReq {
    #[serde(default)]
    device_name: Option<String>,
    #[serde(default)]
    os_name: Option<String>,
}

async fn qr_create_handler(
    State(state): State<Arc<HubState>>,
    Json(req): Json<QrCreateReq>,
) -> impl IntoResponse {
    let mut id_bytes = [0u8; 12];
    let mut sec_bytes = [0u8; 16];
    rand::rngs::OsRng.fill_bytes(&mut id_bytes);
    rand::rngs::OsRng.fill_bytes(&mut sec_bytes);
    let qr_id = hex::encode(id_bytes);
    let poll_secret = hex::encode(sec_bytes);
    let now_ms = now_unix_ms();
    let expires_at_ms = now_ms + QR_TTL_MS;
    let device_name = req
        .device_name
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("Qlink 桌面端")
        .chars()
        .take(64)
        .collect::<String>();
    let os_name = req
        .os_name
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("Windows")
        .chars()
        .take(32)
        .collect::<String>();

    let mut qrs = state.qr_sessions.write().await;
    qrs.retain(|_, q| q.expires_at_ms > now_ms);
    qrs.insert(
        qr_id.clone(),
        QrSession {
            poll_secret: poll_secret.clone(),
            device_name,
            os_name,
            status: "pending".into(),
            account_id: None,
            expires_at_ms,
        },
    );
    let qr_uri = format!("qlink://qr-login?id={qr_id}");
    (
        StatusCode::OK,
        Json(serde_json::json!({
            "qr_id": qr_id,
            "poll_secret": poll_secret,
            "qr_uri": qr_uri,
            "expires_at_ms": expires_at_ms,
        })),
    )
}

#[derive(Deserialize)]
struct QrStatusQuery {
    qr_id: String,
    poll_secret: String,
}

async fn qr_status_handler(
    State(state): State<Arc<HubState>>,
    headers: HeaderMap,
    Query(q): Query<QrStatusQuery>,
) -> impl IntoResponse {
    let now_ms = now_unix_ms();
    let mut qrs = state.qr_sessions.write().await;
    let Some(sess) = qrs.get(&q.qr_id).cloned() else {
        return (
            StatusCode::OK,
            Json(serde_json::json!({ "status": "expired" })),
        );
    };
    if sess.poll_secret != q.poll_secret || now_ms > sess.expires_at_ms {
        return (
            StatusCode::OK,
            Json(serde_json::json!({ "status": "expired" })),
        );
    }
    if sess.status == "confirmed" {
        if let Some(uid) = sess.account_id.as_deref() {
            qrs.remove(&q.qr_id);
            let dev_id = extract_device_id_header(&state, &headers);
            if let Some((token, user)) = state
                .accounts
                .issue_token_for_account_id_with_device(uid, dev_id.as_deref())
            {
                return (
                    StatusCode::OK,
                    Json(serde_json::json!({
                        "status": "confirmed",
                        "token": token,
                        "user": user,
                    })),
                );
            }
        }
        return (
            StatusCode::OK,
            Json(serde_json::json!({ "status": "expired" })),
        );
    }
    (
        StatusCode::OK,
        Json(serde_json::json!({ "status": sess.status })),
    )
}

#[derive(Deserialize)]
struct QrActionReq {
    qr_id: String,
}

fn normalize_qr_id(raw: &str) -> String {
    let trimmed = raw.trim();
    // Handle `qlink://qr-login?id=<hex>`, `qlink://qr-login/<hex>`, or raw `<hex>`
    if let Some(idx) = trimmed.find("id=") {
        let rest = &trimmed[idx + 3..];
        let val = rest.split('&').next().unwrap_or(rest).trim();
        if !val.is_empty() {
            return val.to_string();
        }
    }
    if let Some(rest) = trimmed.strip_prefix("qlink://qr-login/") {
        let val = rest.split(['?', '#', '/']).next().unwrap_or(rest).trim();
        if !val.is_empty() {
            return val.to_string();
        }
    }
    trimmed.to_string()
}

async fn qr_scan_handler(
    State(state): State<Arc<HubState>>,
    headers: HeaderMap,
    Json(req): Json<QrActionReq>,
) -> impl IntoResponse {
    let user = match require_account(&state, &headers) {
        Ok(u) => u,
        Err(err) => return err,
    };
    let qr_id = normalize_qr_id(&req.qr_id);
    let now_ms = now_unix_ms();
    let mut qrs = state.qr_sessions.write().await;
    let Some(sess) = qrs.get_mut(&qr_id) else {
        return (
            StatusCode::NOT_FOUND,
            Json(serde_json::json!({ "error": "二维码已过期，请点击电脑端二维码刷新后重试" })),
        );
    };
    if now_ms > sess.expires_at_ms {
        qrs.remove(&qr_id);
        return (
            StatusCode::GONE,
            Json(serde_json::json!({ "error": "二维码已过期，请点击电脑端二维码刷新后重试" })),
        );
    }
    sess.status = "scanned".into();
    sess.account_id = Some(user.id);
    (
        StatusCode::OK,
        Json(serde_json::json!({
            "ok": true,
            "qr_id": qr_id,
            "device_name": sess.device_name,
            "os_name": sess.os_name,
        })),
    )
}

async fn qr_confirm_handler(
    State(state): State<Arc<HubState>>,
    headers: HeaderMap,
    Json(req): Json<QrActionReq>,
) -> impl IntoResponse {
    let user = match require_account(&state, &headers) {
        Ok(u) => u,
        Err(err) => return err,
    };
    let qr_id = normalize_qr_id(&req.qr_id);
    let now_ms = now_unix_ms();
    let mut qrs = state.qr_sessions.write().await;
    let Some(sess) = qrs.get_mut(&qr_id) else {
        return (
            StatusCode::NOT_FOUND,
            Json(serde_json::json!({ "error": "二维码已过期，请点击电脑端二维码刷新后重试" })),
        );
    };
    if now_ms > sess.expires_at_ms {
        qrs.remove(&qr_id);
        return (
            StatusCode::GONE,
            Json(serde_json::json!({ "error": "二维码已过期，请点击电脑端二维码刷新后重试" })),
        );
    }
    sess.status = "confirmed".into();
    sess.account_id = Some(user.id);
    (StatusCode::OK, Json(serde_json::json!({ "ok": true })))
}

async fn qr_cancel_handler(
    State(state): State<Arc<HubState>>,
    headers: HeaderMap,
    Json(req): Json<QrActionReq>,
) -> impl IntoResponse {
    if let Err(err) = require_account(&state, &headers) {
        return err;
    }
    let qr_id = normalize_qr_id(&req.qr_id);
    state.qr_sessions.write().await.remove(&qr_id);
    (StatusCode::OK, Json(serde_json::json!({ "ok": true })))
}

#[derive(Deserialize)]
struct LoginReq {
    username: String,
    password: String,
    #[serde(default)]
    totp_code: Option<String>,
}

#[derive(Deserialize)]
struct TotpCodeReq {
    code: String,
}

async fn login_handler(
    State(state): State<Arc<HubState>>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
    Json(req): Json<LoginReq>,
) -> impl IntoResponse {
    let ip = state.security.client_ip(Some(peer), &headers);
    if let Err(err) = check_captcha_gate(&state, ip, "/api/auth/login", &headers, false) {
        return err;
    }
    let dev_id = extract_device_id_header(&state, &headers);
    match state.accounts.login_with_totp_and_device(
        &req.username,
        &req.password,
        req.totp_code.as_deref(),
        dev_id.as_deref(),
    ) {
        Ok((token, user)) => (
            StatusCode::OK,
            Json(serde_json::json!({ "token": token, "user": user })),
        ),
        Err(e) => {
            state
                .security
                .record_anomaly(ip, "login_failed", "/api/auth/login", "账号或密码校验失败", 15);
            (
                StatusCode::UNAUTHORIZED,
                Json(serde_json::json!({ "error": e.to_string() })),
            )
        }
    }
}

async fn list_sessions_handler(
    State(state): State<Arc<HubState>>,
    headers: HeaderMap,
) -> impl IntoResponse {
    let Some(user) = extract_bearer(&headers).and_then(|t| state.accounts.verify_token(t)) else {
        return (StatusCode::UNAUTHORIZED, Json(serde_json::json!({ "error": "未登录或登录已过期" })));
    };
    let sessions = state.accounts.list_sessions(&user.id);
    (StatusCode::OK, Json(serde_json::json!({ "sessions": sessions })))
}

async fn revoke_session_handler(
    State(state): State<Arc<HubState>>,
    Path(sid): Path<String>,
    headers: HeaderMap,
) -> impl IntoResponse {
    let Some(user) = extract_bearer(&headers).and_then(|t| state.accounts.verify_token(t)) else {
        return (StatusCode::UNAUTHORIZED, Json(serde_json::json!({ "error": "未登录或登录已过期" })));
    };
    match state.accounts.revoke_session_with_info(&user.id, &sid) {
        Ok((revoked, bound_device_id)) => {
            if revoked {
                if let Some(did) = bound_device_id.as_deref().filter(|s| !s.is_empty()) {
                    evict_device_everywhere(&state, did, "session_revoked", false).await;
                } else {
                    let owned = state.accounts.devices_for_account(&user.id);
                    for d in owned {
                        evict_device_everywhere(&state, &d.device_id, "session_revoked", false)
                            .await;
                    }
                }
            }
            (StatusCode::OK, Json(serde_json::json!({ "ok": true, "revoked": revoked })))
        }
        Err(e) => (StatusCode::BAD_REQUEST, Json(serde_json::json!({ "error": e.to_string() }))),
    }
}

async fn totp_setup_handler(
    State(state): State<Arc<HubState>>,
    headers: HeaderMap,
) -> impl IntoResponse {
    let Some(user) = extract_bearer(&headers).and_then(|t| state.accounts.verify_token(t)) else {
        return (StatusCode::UNAUTHORIZED, Json(serde_json::json!({ "error": "未登录或登录已过期" })));
    };
    match state.accounts.setup_totp(&user.id) {
        Ok((secret_b32, otpauth_uri)) => (
            StatusCode::OK,
            Json(serde_json::json!({ "secret": secret_b32, "otpauth_uri": otpauth_uri })),
        ),
        Err(e) => (StatusCode::BAD_REQUEST, Json(serde_json::json!({ "error": e.to_string() }))),
    }
}

async fn totp_confirm_handler(
    State(state): State<Arc<HubState>>,
    headers: HeaderMap,
    Json(req): Json<TotpCodeReq>,
) -> impl IntoResponse {
    let Some(user) = extract_bearer(&headers).and_then(|t| state.accounts.verify_token(t)) else {
        return (StatusCode::UNAUTHORIZED, Json(serde_json::json!({ "error": "未登录或登录已过期" })));
    };
    match state.accounts.confirm_totp(&user.id, &req.code) {
        Ok(recovery_codes) => (
            StatusCode::OK,
            Json(serde_json::json!({
                "ok": true,
                "totp_enabled": true,
                "recovery_codes": recovery_codes,
                "recovery_codes_remaining": recovery_codes.len(),
            })),
        ),
        Err(e) => (StatusCode::BAD_REQUEST, Json(serde_json::json!({ "error": e.to_string() }))),
    }
}

async fn totp_regenerate_recovery_handler(
    State(state): State<Arc<HubState>>,
    headers: HeaderMap,
    Json(req): Json<TotpCodeReq>,
) -> impl IntoResponse {
    let Some(user) = extract_bearer(&headers).and_then(|t| state.accounts.verify_token(t)) else {
        return (StatusCode::UNAUTHORIZED, Json(serde_json::json!({ "error": "未登录或登录已过期" })));
    };
    match state.accounts.regenerate_recovery_codes(&user.id, &req.code) {
        Ok(recovery_codes) => (
            StatusCode::OK,
            Json(serde_json::json!({
                "ok": true,
                "recovery_codes": recovery_codes,
                "recovery_codes_remaining": recovery_codes.len(),
            })),
        ),
        Err(e) => (StatusCode::BAD_REQUEST, Json(serde_json::json!({ "error": e.to_string() }))),
    }
}

async fn totp_disable_handler(
    State(state): State<Arc<HubState>>,
    headers: HeaderMap,
    Json(req): Json<TotpCodeReq>,
) -> impl IntoResponse {
    let Some(user) = extract_bearer(&headers).and_then(|t| state.accounts.verify_token(t)) else {
        return (StatusCode::UNAUTHORIZED, Json(serde_json::json!({ "error": "未登录或登录已过期" })));
    };
    match state.accounts.disable_totp(&user.id, &req.code) {
        Ok(()) => (StatusCode::OK, Json(serde_json::json!({ "ok": true, "totp_enabled": false }))),
        Err(e) => (StatusCode::BAD_REQUEST, Json(serde_json::json!({ "error": e.to_string() }))),
    }
}

async fn refresh_token_handler(
    State(state): State<Arc<HubState>>,
    headers: HeaderMap,
) -> impl IntoResponse {
    let Some(token) = extract_bearer(&headers) else {
        return (
            StatusCode::UNAUTHORIZED,
            Json(serde_json::json!({ "error": "未登录或登录已过期" })),
        );
    };
    let dev_id = extract_device_id_header(&state, &headers);
    match state
        .accounts
        .refresh_token_with_device(token, dev_id.as_deref())
    {
        Some((new_token, user)) => (
            StatusCode::OK,
            Json(serde_json::json!({ "token": new_token, "user": user })),
        ),
        None => (
            StatusCode::UNAUTHORIZED,
            Json(serde_json::json!({ "error": "登录令牌无效或已过期，请重新登录" })),
        ),
    }
}

async fn admin_security_status_handler(
    State(state): State<Arc<HubState>>,
    headers: HeaderMap,
) -> impl IntoResponse {
    if let Err(err) = require_admin(&state, &headers) {
        return err;
    }
    (StatusCode::OK, Json(state.security.status_snapshot()))
}

#[derive(Deserialize)]
struct UnbanReq {
    ip: String,
}

async fn admin_security_unban_handler(
    State(state): State<Arc<HubState>>,
    headers: HeaderMap,
    Json(req): Json<UnbanReq>,
) -> impl IntoResponse {
    if let Err(err) = require_admin(&state, &headers) {
        return err;
    }
    let Ok(ip) = req.ip.trim().parse::<std::net::IpAddr>() else {
        return (
            StatusCode::BAD_REQUEST,
            Json(serde_json::json!({ "error": "IP 地址格式非法" })),
        );
    };
    let removed = state.security.unban_ip(ip);
    (
        StatusCode::OK,
        Json(serde_json::json!({ "ok": true, "ip": ip.to_string(), "was_banned": removed })),
    )
}

#[derive(Deserialize)]
struct RelayPolicyReq {
    #[serde(default)]
    allow_pure_relay: Option<bool>,
    #[serde(default)]
    allow_cf_relay: Option<bool>,
}

async fn admin_relay_policy_handler(
    State(state): State<Arc<HubState>>,
    headers: HeaderMap,
) -> impl IntoResponse {
    if let Err(err) = require_admin(&state, &headers) {
        return err;
    }
    (
        StatusCode::OK,
        Json(serde_json::json!({
            "ok": true,
            "allow_pure_relay": state.accounts.allow_pure_relay(),
            "allow_cf_relay": state.accounts.allow_cf_relay(),
        })),
    )
}

async fn admin_set_relay_policy_handler(
    State(state): State<Arc<HubState>>,
    headers: HeaderMap,
    Json(req): Json<RelayPolicyReq>,
) -> impl IntoResponse {
    if let Err(err) = require_admin(&state, &headers) {
        return err;
    }
    if req.allow_pure_relay.is_none() && req.allow_cf_relay.is_none() {
        return (
            StatusCode::BAD_REQUEST,
            Json(serde_json::json!({ "error": "至少需要提供 allow_pure_relay 或 allow_cf_relay 参数" })),
        );
    }
    match state
        .accounts
        .set_relay_policy(req.allow_pure_relay, req.allow_cf_relay)
    {
        Ok((allow_pure_relay, allow_cf_relay)) => (
            StatusCode::OK,
            Json(serde_json::json!({
                "ok": true,
                "allow_pure_relay": allow_pure_relay,
                "allow_cf_relay": allow_cf_relay,
            })),
        ),
        Err(e) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(serde_json::json!({ "error": format!("保存策略失败: {e}") })),
        ),
    }
}

/// M-26: Prunes `telemetry-day-*.jsonl` files older than `retention_days` (default 14 days).
fn prune_old_telemetry_files(root: &std::path::Path, retention_days: u64) {
    let Ok(rd) = std::fs::read_dir(root) else {
        return;
    };
    let cutoff_day = (now_unix_ms() / 86_400_000).saturating_sub(retention_days);
    for ent in rd.flatten() {
        let name = ent.file_name();
        let Some(name_str) = name.to_str() else {
            continue;
        };
        if let Some(rest) = name_str
            .strip_prefix("telemetry-day-")
            .and_then(|s| s.strip_suffix(".jsonl"))
        {
            if let Ok(day) = rest.parse::<u64>() {
                if day < cutoff_day {
                    let _ = std::fs::remove_file(ent.path());
                }
            }
        }
    }
}

async fn delete_account_handler(
    State(state): State<Arc<HubState>>,
    headers: HeaderMap,
) -> impl IntoResponse {
    let user = match require_account(&state, &headers) {
        Ok(u) => u,
        Err(err) => return err,
    };
    let owned_ids: Vec<String> = state
        .accounts
        .devices_for_account(&user.id)
        .into_iter()
        .map(|d| d.device_id)
        .collect();
    match state.accounts.delete_account(&user.id) {
        Ok(removed_devices) => {
            if !owned_ids.is_empty() {
                for did in &owned_ids {
                    evict_device_everywhere(&state, did, "account_deleted", true).await;
                }
                let mut leases = state.control_leases.write().await;
                leases.retain(|k, v| {
                    !owned_ids.contains(k) && !owned_ids.contains(&v.controller_device_id)
                });
                drop(leases);
                let mut tunnels = state.ws_relay_tunnels.write().await;
                tunnels.retain(|_, t| {
                    !owned_ids.contains(&t.target_device_id)
                        && !owned_ids.contains(&t.viewer_device_id)
                });
            }
            (
                StatusCode::OK,
                Json(serde_json::json!({
                    "ok": true,
                    "deleted_account_id": user.id,
                    "removed_devices": removed_devices,
                })),
            )
        }
        Err(e) => (
            StatusCode::BAD_REQUEST,
            Json(serde_json::json!({ "error": e.to_string() })),
        ),
    }
}

async fn export_account_handler(
    State(state): State<Arc<HubState>>,
    headers: HeaderMap,
) -> impl IntoResponse {
    let user = match require_account(&state, &headers) {
        Ok(u) => u,
        Err(err) => return err,
    };
    let devices = state.accounts.devices_for_account(&user.id);
    let sessions = state.accounts.list_sessions(&user.id);
    (
        StatusCode::OK,
        Json(serde_json::json!({
            "exported_at_ms": now_unix_ms(),
            "user": user,
            "devices": devices,
            "active_sessions": sessions,
        })),
    )
}

async fn me_handler(
    State(state): State<Arc<HubState>>,
    headers: HeaderMap,
) -> impl IntoResponse {
    match require_account(&state, &headers) {
        Ok(user) => (
            StatusCode::OK,
            Json(serde_json::json!({
                "user": user,
                "allow_pure_relay": state.accounts.allow_pure_relay(),
                "allow_cf_relay": state.accounts.allow_cf_relay(),
            })),
        ),
        Err(err) => err,
    }
}

#[derive(Deserialize)]
struct BindDeviceReq {
    device_id: String,
    #[serde(default)]
    hostname: String,
    #[serde(default)]
    os_name: String,
    #[serde(default)]
    alias: Option<String>,
    #[serde(default)]
    allow_control: Option<bool>,
    #[serde(default)]
    mac_address: Option<String>,
    #[serde(default)]
    wallpaper_b64: Option<String>,
    #[serde(default)]
    hardware: Option<serde_json::Value>,
    #[serde(default)]
    installed_apps: Option<Vec<accounts::InstalledAppInfo>>,
    /// SEC-03: Device Ed25519 Proof-of-Possession (optional when request carries matching signed X-Qlink-* headers).
    #[serde(default)]
    public_key_hex: Option<String>,
    #[serde(default)]
    bind_timestamp: Option<u64>,
    #[serde(default)]
    bind_signature_hex: Option<String>,
}

async fn bind_device_handler(
    State(state): State<Arc<HubState>>,
    headers: HeaderMap,
    Json(req): Json<BindDeviceReq>,
) -> impl IntoResponse {
    let user = match require_account(&state, &headers) {
        Ok(u) => u,
        Err(err) => return err,
    };

    // SEC-03: Cryptographically require target device Ed25519 private-key Proof-of-Possession (PoP).
    // Satisfied by EITHER:
    //   (A) Request Ed25519 signature headers (already verified by `signature_anti_replay_middleware`)
    //       whose authenticated `X-Qlink-Device-Id` / `X-Qlink-Pubkey` matches `req.device_id`, OR
    //   (B) Explicit body PoP (`public_key_hex`, `bind_timestamp`, `bind_signature_hex`) signing
    //       `QLINK-BIND-V1\n{user.id}\n{device_id}\n{bind_timestamp}`.
    let target_dev_id = req.device_id.trim();
    let header_pop_ok = headers
        .get("x-qlink-signature")
        .and_then(|v| v.to_str().ok())
        .filter(|s| !s.trim().is_empty())
        .is_some()
        && headers
            .get("x-qlink-device-id")
            .and_then(|v| v.to_str().ok())
            .is_some_and(|id| id.trim() == target_dev_id)
        && headers
            .get("x-qlink-pubkey")
            .and_then(|v| v.to_str().ok())
            .and_then(|hex_pk| hex::decode(hex_pk.trim()).ok())
            .is_some_and(|pk| pk.len() == 32 && derive_device_id(&pk) == target_dev_id);

    let now_unix = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs();
    let body_pop_ok = match (
        req.public_key_hex.as_deref(),
        req.bind_timestamp,
        req.bind_signature_hex.as_deref(),
    ) {
        (Some(pk_hex), Some(ts), Some(sig_hex)) => {
            match (hex::decode(pk_hex.trim()), hex::decode(sig_hex.trim())) {
                (Ok(pk), Ok(sig)) => qlink_net::identity::verify_bind_device_pop(
                    &user.id,
                    target_dev_id,
                    &pk,
                    ts,
                    &sig,
                    now_unix,
                ),
                _ => false,
            }
        }
        _ => false,
    };

    if !header_pop_ok && !body_pop_ok {
        return (
            StatusCode::FORBIDDEN,
            Json(serde_json::json!({
                "error": "设备绑定缺少目标设备 Ed25519 私钥持有证明 (PoP)",
                "code": "device_pop_required"
            })),
        );
    }

    match state.accounts.bind_device_full(
        &user.id,
        &req.device_id,
        &req.hostname,
        &req.os_name,
        req.alias.as_deref(),
        req.allow_control,
        req.mac_address.as_deref(),
        req.wallpaper_b64.as_deref(),
        req.hardware,
        req.installed_apps,
    ) {
        Ok(dev) => {
            if is_mobile_os_name(&dev.os_name) {
                state
                    .mobile_presence
                    .write()
                    .await
                    .insert(dev.device_id.clone(), now_unix_ms());
            }
            let _ = push_allow_control_sync_to_online_host(&state, &dev.device_id, dev.allow_control)
                .await;
            (StatusCode::OK, Json(serde_json::json!({ "device": dev })))
        }
        Err(e) => (
            StatusCode::BAD_REQUEST,
            Json(serde_json::json!({ "error": e.to_string() })),
        ),
    }
}

const MOBILE_PRESENCE_TTL_MS: u64 = 100_000;

fn is_mobile_os_name(os_name: &str) -> bool {
    let low = os_name.trim().to_ascii_lowercase();
    low.contains("android") || low.contains("ios") || low.contains("iphone") || low.contains("ipad")
}

#[derive(Deserialize)]
struct DeviceHeartbeatReq {
    device_id: String,
    #[serde(default)]
    online: Option<bool>,
    #[serde(default)]
    hardware: Option<serde_json::Value>,
}

async fn device_heartbeat_handler(
    State(state): State<Arc<HubState>>,
    headers: HeaderMap,
    Json(req): Json<DeviceHeartbeatReq>,
) -> impl IntoResponse {
    let user = match require_account(&state, &headers) {
        Ok(u) => u,
        Err(err) => return err,
    };
    let clean_hw = req.hardware.filter(|v| {
        v.is_object() && serde_json::to_string(v).map_or(false, |s| s.len() <= 4096)
    });
    match state
        .accounts
        .heartbeat_device(&user.id, &req.device_id, clean_hw)
    {
        Ok((canonical_id, _os)) => {
            let mut mp = state.mobile_presence.write().await;
            if req.online == Some(false) {
                mp.remove(&canonical_id);
            } else {
                mp.insert(canonical_id, now_unix_ms());
            }
            (StatusCode::OK, Json(serde_json::json!({ "ok": true })))
        }
        Err(e) => {
            let msg = e.to_string();
            let status = if msg.contains("不存在") {
                StatusCode::NOT_FOUND
            } else if msg.contains("无权") {
                StatusCode::FORBIDDEN
            } else {
                StatusCode::BAD_REQUEST
            };
            (status, Json(serde_json::json!({ "error": msg })))
        }
    }
}

#[derive(Deserialize)]
struct UpdateProfileReq {
    display_name: String,
    #[serde(default)]
    bio: Option<String>,
    #[serde(default)]
    avatar: Option<String>,
}

async fn update_profile_handler(
    State(state): State<Arc<HubState>>,
    headers: HeaderMap,
    Json(req): Json<UpdateProfileReq>,
) -> impl IntoResponse {
    let user = match require_account(&state, &headers) {
        Ok(u) => u,
        Err(err) => return err,
    };
    match state.accounts.update_profile(
        &user.id,
        &req.display_name,
        req.bio.as_deref(),
        req.avatar.as_deref(),
    ) {
        Ok(u) => (StatusCode::OK, Json(serde_json::json!({ "user": u }))),
        Err(e) => (
            StatusCode::BAD_REQUEST,
            Json(serde_json::json!({ "error": e.to_string() })),
        ),
    }
}

#[derive(Deserialize)]
struct ChangePasswordReq {
    current_password: String,
    new_password: String,
}

async fn change_password_handler(
    State(state): State<Arc<HubState>>,
    headers: HeaderMap,
    Json(req): Json<ChangePasswordReq>,
) -> impl IntoResponse {
    let user = match require_account(&state, &headers) {
        Ok(u) => u,
        Err(err) => return err,
    };
    match state
        .accounts
        .change_password(&user.id, &req.current_password, &req.new_password)
    {
        Ok((token, u)) => (
            StatusCode::OK,
            Json(serde_json::json!({ "token": token, "user": u })),
        ),
        Err(e) => (
            StatusCode::BAD_REQUEST,
            Json(serde_json::json!({ "error": e.to_string() })),
        ),
    }
}

async fn logout_all_handler(
    State(state): State<Arc<HubState>>,
    headers: HeaderMap,
) -> impl IntoResponse {
    let user = match require_account(&state, &headers) {
        Ok(u) => u,
        Err(err) => return err,
    };
    let owned_ids: Vec<String> = state
        .accounts
        .devices_for_account(&user.id)
        .into_iter()
        .map(|d| d.device_id)
        .collect();
    match state.accounts.logout_all(&user.id) {
        Ok(()) => {
            for did in &owned_ids {
                evict_device_everywhere(&state, did, "logout_all", false).await;
            }
            (StatusCode::OK, Json(serde_json::json!({ "ok": true })))
        }
        Err(e) => (
            StatusCode::BAD_REQUEST,
            Json(serde_json::json!({ "error": e.to_string() })),
        ),
    }
}

#[derive(Deserialize)]
struct UpdateDeviceReq {
    #[serde(default)]
    alias: Option<String>,
    #[serde(default)]
    allow_control: Option<bool>,
    #[serde(default)]
    mac_address: Option<String>,
    #[serde(default)]
    is_favorite: Option<bool>,
}

async fn update_device_handler(
    State(state): State<Arc<HubState>>,
    headers: HeaderMap,
    Path(device_id): Path<String>,
    Json(req): Json<UpdateDeviceReq>,
) -> impl IntoResponse {
    let user = match require_account(&state, &headers) {
        Ok(u) => u,
        Err(err) => return err,
    };
    match state.accounts.update_device(
        &user.id,
        &device_id,
        req.alias,
        req.allow_control,
        req.mac_address,
        req.is_favorite,
    ) {
        Ok(dev) => {
            if req.allow_control == Some(false) {
                let _ = push_force_disconnect_to_online_host(
                    &state,
                    &dev.device_id,
                    "",
                    "control_disabled",
                    true,
                )
                .await;
            } else if req.allow_control == Some(true) {
                let _ = push_allow_control_sync_to_online_host(&state, &dev.device_id, true).await;
            }
            (StatusCode::OK, Json(serde_json::json!({ "device": dev })))
        }
        Err(e) => (
            StatusCode::BAD_REQUEST,
            Json(serde_json::json!({ "error": e.to_string() })),
        ),
    }
}

async fn unbind_device_handler(
    State(state): State<Arc<HubState>>,
    headers: HeaderMap,
    Path(device_id): Path<String>,
) -> impl IntoResponse {
    let user = match require_account(&state, &headers) {
        Ok(u) => u,
        Err(err) => return err,
    };
    match state.accounts.unbind_device(&user.id, &device_id) {
        Ok((removed, canonical_id)) => {
            if removed {
                evict_device_everywhere(&state, &canonical_id, "device_unbound", true).await;
                state.control_leases.write().await.retain(|k, v| {
                    k != &canonical_id && v.controller_device_id != canonical_id
                });
                state.control_nudges.write().await.remove(&canonical_id);
            }
            (
                StatusCode::OK,
                Json(serde_json::json!({ "ok": true, "removed": removed })),
            )
        }
        Err(e) => (
            StatusCode::FORBIDDEN,
            Json(serde_json::json!({ "error": e.to_string() })),
        ),
    }
}

#[derive(Deserialize, Default)]
struct MyDevicesQuery {
    #[serde(default)]
    lite: Option<String>,
}

fn is_truthy_query(val: Option<&str>) -> bool {
    val.map(str::trim)
        .is_some_and(|s| s == "1" || s.eq_ignore_ascii_case("true") || s.eq_ignore_ascii_case("yes"))
}

fn etag_matches(if_none_match: &str, etag: &str) -> bool {
    let target = etag.trim();
    let target_core = target.strip_prefix("W/").unwrap_or(target);
    if_none_match.split(',').any(|raw| {
        let candidate = raw.trim();
        candidate == "*" || candidate.strip_prefix("W/").unwrap_or(candidate) == target_core
    })
}

async fn my_devices_handler(
    State(state): State<Arc<HubState>>,
    headers: HeaderMap,
    Query(query): Query<MyDevicesQuery>,
) -> Response {
    let user = match require_account(&state, &headers) {
        Ok(u) => u,
        Err(err) => return err.into_response(),
    };
    let lite = is_truthy_query(query.lite.as_deref());
    let bound = state.accounts.devices_for_account_lite(&user.id);
    let online_hosts = state.hosts.read().await;
    let now_ms = now_unix_ms();
    {
        let mut leases = state.control_leases.write().await;
        leases.retain(|_, v| now_ms.saturating_sub(v.updated_at_ms) <= CONTROL_LEASE_TTL_MS);
    }
    {
        let mut mp = state.mobile_presence.write().await;
        mp.retain(|_, ts| now_ms.saturating_sub(*ts) <= MOBILE_PRESENCE_TTL_MS);
    }
    let leases = state.control_leases.read().await;
    let mobile_presence = state.mobile_presence.read().await;
    let allow_pure_relay = state.accounts.allow_pure_relay();
    let allow_cf_relay = state.accounts.allow_cf_relay();
    let mut devices: Vec<MyDeviceView> = bound
        .into_iter()
        .map(|(d, assets_hash)| {
            let live = online_hosts.get(&d.device_id);
            let ctrl = live.and_then(|_| leases.get(&d.device_id));
            let resolved_os = live.map(|l| l.os_name.clone()).unwrap_or(d.os_name);
            let mobile_hb_ts = mobile_presence.get(&d.device_id).copied();
            let mobile_online = is_mobile_os_name(&resolved_os)
                && mobile_hb_ts.is_some_and(|ts| now_ms.saturating_sub(ts) <= MOBILE_PRESENCE_TTL_MS);
            MyDeviceView {
                device_id: d.device_id,
                short_id: d.short_id,
                hostname: live.map(|l| l.hostname.clone()).unwrap_or(d.hostname),
                os_name: resolved_os,
                alias: d.alias,
                mac_address: d.mac_address,
                allow_control: d.allow_control,
                is_favorite: d.is_favorite,
                wallpaper_b64: String::new(),
                assets_hash,
                hardware: d.hardware,
                installed_apps: d.installed_apps,
                online: live.is_some() || mobile_online,
                host_online: live.is_some(),
                in_control: ctrl.is_some(),
                controlled_by_id: ctrl.map(|c| c.controller_device_id.clone()).unwrap_or_default(),
                controlled_by_name: ctrl.map(|c| c.controller_name.clone()).unwrap_or_default(),
                control_since_ms: ctrl.map(|c| c.started_at_ms).unwrap_or(0),
                bound_at_ms: d.bound_at_ms,
                // Keep last_seen_ms stable (do not inject volatile 25s mobile_hb_ts) so heartbeats
                // never bust conditional ETag caching across idle clients.
                last_seen_ms: d.last_seen_ms,
            }
        })
        .collect();
    drop(mobile_presence);
    drop(leases);
    drop(online_hosts);

    // Compute semantic ETag BEFORE hydrating heavy wallpapers/icons:
    // - Zero 1MB image cloning/serialization on 304 cache hits
    // - Includes `assets_hash` so wallpaper/icon updates still bust cache immediately
    // - Excludes volatile heartbeat timestamps so mobile heartbeats never bust cache
    let etag_seed = serde_json::to_vec(&serde_json::json!({
        "lite": lite,
        "user": &user,
        "stun": &state.public_stun_addr,
        "stun_secondary": &state.public_stun_secondary_addr,
        "allow_pure_relay": allow_pure_relay,
        "allow_cf_relay": allow_cf_relay,
        "devices": &devices,
    }))
    .unwrap_or_default();
    let hash_hex = blake3::hash(&etag_seed).to_hex();
    let etag = format!("\"{}\"", &hash_hex[..32]);
    let etag_val = HeaderValue::from_str(&etag).unwrap_or_else(|_| HeaderValue::from_static("\"0\""));
    let cache_val = HeaderValue::from_static("private, no-cache, must-revalidate");
    let vary_val = HeaderValue::from_static("Origin, Authorization, Accept-Encoding");

    let not_modified = headers
        .get(header::IF_NONE_MATCH)
        .and_then(|v| v.to_str().ok())
        .is_some_and(|inm| etag_matches(inm, &etag));

    let mut resp = if not_modified {
        Response::builder()
            .status(StatusCode::NOT_MODIFIED)
            .body(Body::empty())
            .unwrap_or_else(|_| StatusCode::NOT_MODIFIED.into_response())
    } else {
        if !lite {
            for dev in &mut devices {
                state.accounts.hydrate_device_assets(
                    &dev.device_id,
                    &mut dev.wallpaper_b64,
                    &mut dev.installed_apps,
                );
            }
        }
        let payload = serde_json::json!({
            "user": user,
            "stun": state.public_stun_addr,
            "stun_secondary": state.public_stun_secondary_addr,
            "allow_pure_relay": allow_pure_relay,
            "allow_cf_relay": allow_cf_relay,
            "devices": devices,
        });
        let body = serde_json::to_vec(&payload).unwrap_or_default();
        Response::builder()
            .status(StatusCode::OK)
            .header(header::CONTENT_TYPE, HeaderValue::from_static("application/json"))
            .body(Body::from(body))
            .unwrap_or_else(|_| (StatusCode::OK, Json(payload)).into_response())
    };
    let h = resp.headers_mut();
    h.insert(header::ETAG, etag_val);
    h.insert(header::CACHE_CONTROL, cache_val);
    h.insert(header::VARY, vary_val);
    resp
}

async fn device_assets_handler(
    State(state): State<Arc<HubState>>,
    headers: HeaderMap,
    Path(device_id): Path<String>,
) -> Response {
    let user = match require_account(&state, &headers) {
        Ok(u) => u,
        Err(err) => return err.into_response(),
    };
    let assets = match state.accounts.device_assets_for_account(&user.id, &device_id) {
        Ok(a) => a,
        Err(e) => {
            let msg = e.to_string();
            let status = if msg.contains("不存在") {
                StatusCode::NOT_FOUND
            } else {
                StatusCode::FORBIDDEN
            };
            return (status, Json(serde_json::json!({ "error": msg }))).into_response();
        }
    };
    let etag = if assets.assets_hash.is_empty() {
        "\"empty\"".to_string()
    } else {
        format!("\"{}\"", assets.assets_hash)
    };
    let etag_val = HeaderValue::from_str(&etag).unwrap_or_else(|_| HeaderValue::from_static("\"0\""));
    let cache_val = HeaderValue::from_static("private, max-age=86400, must-revalidate");
    let vary_val = HeaderValue::from_static("Origin, Authorization, Accept-Encoding");

    let not_modified = headers
        .get(header::IF_NONE_MATCH)
        .and_then(|v| v.to_str().ok())
        .is_some_and(|inm| etag_matches(inm, &etag));

    let mut resp = if not_modified {
        Response::builder()
            .status(StatusCode::NOT_MODIFIED)
            .body(Body::empty())
            .unwrap_or_else(|_| StatusCode::NOT_MODIFIED.into_response())
    } else {
        let body = serde_json::to_vec(&assets).unwrap_or_default();
        Response::builder()
            .status(StatusCode::OK)
            .header(header::CONTENT_TYPE, HeaderValue::from_static("application/json"))
            .body(Body::from(body))
            .unwrap_or_else(|_| (StatusCode::OK, Json(assets)).into_response())
    };
    let h = resp.headers_mut();
    h.insert(header::ETAG, etag_val);
    h.insert(header::CACHE_CONTROL, cache_val);
    h.insert(header::VARY, vary_val);
    resp
}

#[derive(Deserialize)]
struct ControlSessionBody {
    action: Option<String>,
    controller_device_id: Option<String>,
    controller_name: Option<String>,
}

async fn control_session_handler(
    State(state): State<Arc<HubState>>,
    headers: HeaderMap,
    axum::extract::Path(device_id): axum::extract::Path<String>,
    Json(body): Json<ControlSessionBody>,
) -> impl IntoResponse {
    let user = match require_account(&state, &headers) {
        Ok(u) => u,
        Err(err) => return err,
    };
    let raw_target_id = device_id.trim().to_string();
    let raw_ctrl_id = body.controller_device_id.unwrap_or_default().trim().chars().take(96).collect::<String>();
    let target_id = state.accounts.resolve_device_id(&raw_target_id);
    let ctrl_id = state.accounts.resolve_device_id(&raw_ctrl_id);
    let ctrl_name_raw = body.controller_name.unwrap_or_default().trim().chars().take(64).collect::<String>();
    let ctrl_name = if ctrl_name_raw.is_empty() { "另一台设备".to_string() } else { ctrl_name_raw };
    let action = body.action.unwrap_or_else(|| "heartbeat".to_string()).trim().to_lowercase();
    if target_id.is_empty() || (ctrl_id.is_empty() && action != "force_disconnect") {
        return (StatusCode::BAD_REQUEST, Json(serde_json::json!({ "error": "缺少设备标识" })));
    }
    let now_ms = now_unix_ms();
    let mut leases = state.control_leases.write().await;
    leases.retain(|_, v| now_ms.saturating_sub(v.updated_at_ms) <= CONTROL_LEASE_TTL_MS);

    if action == "force_disconnect" {
        let owns_target = state
            .accounts
            .devices_for_account(&user.id)
            .iter()
            .any(|d| d.device_id == target_id);
        // M-19: Never trust unverified `ctrl_id == target_id` from request body; require ownership.
        if !owns_target {
            return (StatusCode::FORBIDDEN, Json(serde_json::json!({ "error": "无权断开此设备的远程控制" })));
        }
        leases.remove(&target_id);
        drop(leases);
        let _ = push_force_disconnect_to_online_host(
            &state,
            &target_id,
            "",
            "force_disconnect",
            false,
        )
        .await;
        return (StatusCode::OK, Json(serde_json::json!({ "ok": true, "in_control": false, "nudges": [] })));
    }

    if target_id == ctrl_id {
        return (StatusCode::BAD_REQUEST, Json(serde_json::json!({ "error": "不能远程控制本机设备" })));
    }

    // M-19: Caller must own `ctrl_id` (or `target_id`) so arbitrary accounts cannot lock out
    // or hijack control leases belonging to other users.
    let user_devices = state.accounts.devices_for_account(&user.id);
    let owns_ctrl = user_devices.iter().any(|d| d.device_id == ctrl_id);
    let owns_target = user_devices.iter().any(|d| d.device_id == target_id);
    if !owns_ctrl && !owns_target {
        return (StatusCode::FORBIDDEN, Json(serde_json::json!({ "error": "无权操作非本账号设备的控制租约" })));
    }

    if action == "release" {
        if leases.get(&target_id).is_some_and(|l| l.controller_device_id == ctrl_id) {
            leases.remove(&target_id);
        }
        state.control_nudges.write().await.remove(&target_id);
        return (StatusCode::OK, Json(serde_json::json!({ "ok": true, "in_control": false, "nudges": [] })));
    }

    // Strict 1-to-1 (incoming): reject if target is already controlled by a different device
    if let Some(existing) = leases.get(&target_id) {
        if existing.controller_device_id != ctrl_id {
            return (
                StatusCode::CONFLICT,
                Json(serde_json::json!({
                    "ok": false,
                    "busy": true,
                    "controlled_by_id": existing.controller_device_id,
                    "controlled_by_name": existing.controller_name,
                    "error": format!("该设备正在被「{}」控制中（仅支持一对一远控）", existing.controller_name),
                })),
            );
        }
    }

    // Strict 1-to-1 (outgoing): reject if this controller already holds an active lease on another target
    if let Some((other_target, _)) = leases
        .iter()
        .find(|(tid, l)| l.controller_device_id == ctrl_id && **tid != target_id)
    {
        return (
            StatusCode::CONFLICT,
            Json(serde_json::json!({
                "ok": false,
                "busy": true,
                "active_target_id": other_target,
                "error": "当前设备正在控制其他设备，远控仅支持一对一，请先断开当前会话",
            })),
        );
    }

    // Strict anti-chaining (`A -> B` blocks `B -> C`): reject if the caller itself is currently being controlled
    if let Some(controlling_me) = leases.get(&ctrl_id) {
        return (
            StatusCode::CONFLICT,
            Json(serde_json::json!({
                "ok": false,
                "busy": true,
                "chaining_blocked": true,
                "error": format!(
                    "本机正在被「{}」远程控制中，禁止在被控期间操控其他设备",
                    controlling_me.controller_name
                ),
            })),
        );
    }

    // Strict reverse anti-chaining (`A -> B` blocks `C -> A`): reject if target is currently controlling another device
    if leases.values().any(|l| l.controller_device_id == target_id) {
        return (
            StatusCode::CONFLICT,
            Json(serde_json::json!({
                "ok": false,
                "busy": true,
                "error": "目标设备正在远程控制其他设备中，禁止链式远控",
            })),
        );
    }

    let started_at_ms = leases.get(&target_id).map(|l| l.started_at_ms).unwrap_or(now_ms);
    leases.insert(
        target_id.clone(),
        ActiveControlLease {
            controller_device_id: ctrl_id.clone(),
            controller_name: ctrl_name,
            started_at_ms,
            updated_at_ms: now_ms,
        },
    );
    drop(leases);

    let mut nudges_map = state.control_nudges.write().await;
    let list = nudges_map.remove(&target_id).unwrap_or_default();
    let fresh: Vec<ControlNudgeItem> = list
        .into_iter()
        .filter(|n| n.from_device_id != ctrl_id && now_ms.saturating_sub(n.created_at_ms) <= CONTROL_NUDGE_TTL_MS)
        .collect();
    (StatusCode::OK, Json(serde_json::json!({ "ok": true, "in_control": true, "nudges": fresh })))
}

#[derive(Deserialize)]
struct NudgeBody {
    from_device_id: Option<String>,
    from_name: Option<String>,
}

async fn nudge_device_handler(
    State(state): State<Arc<HubState>>,
    headers: HeaderMap,
    axum::extract::Path(device_id): axum::extract::Path<String>,
    Json(body): Json<NudgeBody>,
) -> impl IntoResponse {
    let user = match require_account(&state, &headers) {
        Ok(u) => u,
        Err(err) => return err,
    };
    let target_id = state.accounts.resolve_device_id(device_id.trim());
    let from_id = body.from_device_id.unwrap_or_default().trim().chars().take(96).collect::<String>();
    let from_name_raw = body.from_name.unwrap_or_default().trim().chars().take(64).collect::<String>();
    let from_name = if from_name_raw.is_empty() { "另一台设备".to_string() } else { from_name_raw };
    if target_id.is_empty() || from_id.is_empty() {
        return (StatusCode::BAD_REQUEST, Json(serde_json::json!({ "error": "缺少设备信息" })));
    }
    // M-19: Prevent cross-account IDOR probing of arbitrary devices' control status & controller names.
    let owns_target = state
        .accounts
        .devices_for_account(&user.id)
        .iter()
        .any(|d| d.device_id == target_id);
    if !owns_target {
        return (StatusCode::FORBIDDEN, Json(serde_json::json!({ "error": "无权提醒非本账号设备" })));
    }
    let now_ms = now_unix_ms();
    let active = {
        let mut leases = state.control_leases.write().await;
        leases.retain(|_, v| now_ms.saturating_sub(v.updated_at_ms) <= CONTROL_LEASE_TTL_MS);
        leases.get(&target_id).cloned()
    };
    let Some(active) = active else {
        return (StatusCode::OK, Json(serde_json::json!({ "ok": false, "free": true, "message": "设备当前空闲，可直接连接" })));
    };
    if active.controller_device_id == from_id {
        return (StatusCode::BAD_REQUEST, Json(serde_json::json!({ "ok": false, "message": "当前正由本机控制此设备" })));
    }
    {
        let mut cds = state.nudge_cooldowns.write().await;
        let key = (target_id.clone(), from_id.clone());
        if let Some(&last) = cds.get(&key) {
            if now_ms.saturating_sub(last) < CONTROL_NUDGE_COOLDOWN_MS {
                return (StatusCode::TOO_MANY_REQUESTS, Json(serde_json::json!({ "error": "已发送提醒，请稍后再试" })));
            }
        }
        cds.insert(key, now_ms);
    }
    let mut rnd = [0u8; 8];
    rand::thread_rng().fill_bytes(&mut rnd);
    let item = ControlNudgeItem {
        id: hex::encode(rnd),
        from_device_id: from_id,
        from_name,
        created_at_ms: now_ms,
    };
    let mut nudges = state.control_nudges.write().await;
    let entry = nudges.entry(target_id).or_default();
    entry.retain(|n| now_ms.saturating_sub(n.created_at_ms) <= CONTROL_NUDGE_TTL_MS);
    if entry.len() < 8 {
        entry.push(item);
    }
    (
        StatusCode::OK,
        Json(serde_json::json!({
            "ok": true,
            "controlled_by_name": active.controller_name,
            "message": format!("已提醒正在控制此设备的「{}」", active.controller_name),
        })),
    )
}

#[derive(Deserialize)]
struct PowerDeviceBody {
    action: String,
    #[serde(default)]
    from_device_id: Option<String>,
}

const REMOTE_POWER_COOLDOWN_MS: u64 = 10_000;

async fn power_device_handler(
    State(state): State<Arc<HubState>>,
    headers: HeaderMap,
    axum::extract::Path(device_id): axum::extract::Path<String>,
    Json(body): Json<PowerDeviceBody>,
) -> impl IntoResponse {
    let user = match require_account(&state, &headers) {
        Ok(u) => u,
        Err(err) => return err,
    };
    let action = body.action.trim().to_ascii_lowercase();
    if action != "shutdown" && action != "reboot" {
        return (
            StatusCode::BAD_REQUEST,
            Json(serde_json::json!({ "error": "不支持的电源指令，仅支持 shutdown / reboot" })),
        );
    }
    let raw_target = device_id.trim();
    if raw_target.is_empty() {
        return (
            StatusCode::BAD_REQUEST,
            Json(serde_json::json!({ "error": "缺少目标设备 ID" })),
        );
    }
    let owned = state
        .accounts
        .devices_for_account(&user.id)
        .into_iter()
        .find(|d| d.device_id == raw_target || d.short_id == raw_target);
    let Some(dev) = owned else {
        return (
            StatusCode::FORBIDDEN,
            Json(serde_json::json!({ "error": "无权操作此设备（仅限本人账号已绑定设备）" })),
        );
    };
    if !dev.allow_control {
        return (
            StatusCode::FORBIDDEN,
            Json(serde_json::json!({ "error": "该设备已关闭允许远程控制开关" })),
        );
    }
    let requester_id = body
        .from_device_id
        .unwrap_or_default()
        .trim()
        .chars()
        .take(96)
        .collect::<String>();
    if !requester_id.is_empty() && requester_id == dev.device_id {
        return (
            StatusCode::BAD_REQUEST,
            Json(serde_json::json!({ "error": "不支持通过远控接口关闭当前本机" })),
        );
    }
    let now_ms = now_unix_ms();
    {
        let mut cds = state.power_cooldowns.write().await;
        if let Some(&last) = cds.get(&dev.device_id) {
            if now_ms.saturating_sub(last) < REMOTE_POWER_COOLDOWN_MS {
                return (
                    StatusCode::TOO_MANY_REQUESTS,
                    Json(serde_json::json!({ "error": "电源指令刚刚已下发，请 10 秒后再试" })),
                );
            }
        }
        cds.insert(dev.device_id.clone(), now_ms);
    }
    let host_tx = {
        let hosts = state.hosts.read().await;
        hosts.get(&dev.device_id).map(|h| h.tx.clone())
    };
    let Some(host_tx) = host_tx else {
        state.power_cooldowns.write().await.remove(&dev.device_id);
        return (
            StatusCode::CONFLICT,
            Json(serde_json::json!({ "error": "设备当前离线，无法执行远程关机/重启" })),
        );
    };
    let msg = SignalEnvelope::wrap(SignalBody::RemotePower(
        qlink_proto::signaling::RemotePower {
            action: action.clone(),
            requester_device_id: requester_id,
            ts_unix: now_ms / 1000,
        },
    ));
    if host_tx.try_send(WsOutFrame::Signal(msg)).is_err() {
        state.power_cooldowns.write().await.remove(&dev.device_id);
        return (
            StatusCode::SERVICE_UNAVAILABLE,
            Json(serde_json::json!({ "error": "被控端信令通道拥塞，请稍后重试" })),
        );
    }
    let verb = if action == "reboot" { "重启" } else { "关机" };
    tracing::info!(
        target_device_id = %dev.device_id,
        account_id = %user.id,
        action = %action,
        "Delivered out-of-band RemotePower command via Hub signaling WS"
    );
    (
        StatusCode::OK,
        Json(serde_json::json!({
            "ok": true,
            "delivered": true,
            "action": action,
            "message": format!("已向设备下发{}指令", verb),
        })),
    )
}

pub const LATEST_CLIENT_VERSION: &str = "2.3.2";
const ALTSTORE_SOURCE_URL: &str =
    "https://github.com/Bireo/Qlink/releases/latest/download/altstore-source.json";

// Old clients can still resolve their URLs. Neither endpoint serves a local
// manifest or synthesizes partial metadata from the installed Hub version.
async fn latest_update_handler() -> impl IntoResponse {
    (StatusCode::FOUND, [(header::LOCATION, qlink_net::update_trust::UPDATE_MANIFEST_URL)])
}

async fn altstore_source_handler() -> impl IntoResponse {
    (StatusCode::FOUND, [(header::LOCATION, ALTSTORE_SOURCE_URL)])
}

fn dev_diag_storage_dir() -> PathBuf {
    std::env::var("QLINK_DEV_DIAG_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|_| PathBuf::from("/var/lib/qlink/dev-diag"))
}

fn sanitize_diag_segment(raw: &str, max_len: usize, fallback: &str) -> String {
    let clean: String = raw
        .trim()
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_'))
        .take(max_len)
        .collect();
    if clean.is_empty() {
        fallback.to_string()
    } else {
        clean
    }
}

fn prune_old_dev_diags(root: &std::path::Path, retention: Duration) {
    let Ok(rd) = std::fs::read_dir(root) else {
        return;
    };
    let now = std::time::SystemTime::now();
    for ent in rd.flatten() {
        let p = ent.path();
        if let Ok(meta) = ent.metadata() {
            if meta.is_file() {
                if let Ok(mtime) = meta.modified() {
                    if now.duration_since(mtime).unwrap_or_default() > retention {
                        let _ = std::fs::remove_file(&p);
                    }
                }
            }
        }
    }
}

/// Authenticated developer diagnostics bundle upload (`POST /api/dev/diag-upload`, max 20 MiB,
/// 7-day automatic retention) so mobile & desktop `Qlink Dev` builds can upload paired session logs.
async fn dev_diag_upload_handler(
    State(state): State<Arc<HubState>>,
    headers: HeaderMap,
    body: axum::body::Bytes,
) -> impl IntoResponse {
    let Some(token) = extract_bearer(&headers) else {
        return (
            StatusCode::UNAUTHORIZED,
            Json(serde_json::json!({ "error": "缺少登录凭证，请先登录后上传诊断包" })),
        );
    };
    let Some(user) = state.accounts.verify_token(token) else {
        return (
            StatusCode::UNAUTHORIZED,
            Json(serde_json::json!({ "error": "登录凭证无效或已过期" })),
        );
    };
    if body.is_empty() || body.len() > 20 * 1024 * 1024 {
        return (
            StatusCode::BAD_REQUEST,
            Json(serde_json::json!({ "error": "诊断包为空或超过 20 MB 上限" })),
        );
    }
    let platform = sanitize_diag_segment(
        headers
            .get("x-qlink-platform")
            .and_then(|v| v.to_str().ok())
            .unwrap_or("unknown"),
        24,
        "unknown",
    );
    let session_id = sanitize_diag_segment(
        headers
            .get("x-qlink-session-id")
            .and_then(|v| v.to_str().ok())
            .unwrap_or("idle"),
        48,
        "idle",
    );
    let device_id = sanitize_diag_segment(
        headers
            .get("x-qlink-device-id")
            .and_then(|v| v.to_str().ok())
            .unwrap_or("nodev"),
        32,
        "nodev",
    );
    let slice_tag = if headers
        .get("x-qlink-slice")
        .and_then(|v| v.to_str().ok())
        .is_some_and(|v| v == "1" || v.eq_ignore_ascii_case("true"))
    {
        "slice"
    } else {
        "full"
    };
    let is_zip = body.len() >= 4 && &body[0..4] == b"PK\x03\x04";
    let ext = if is_zip { "qlink-diag.zip" } else { "json" };
    let ts_ms = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis();
    let id = format!("{ts_ms}_{platform}_{session_id}_{device_id}_{slice_tag}");
    let dir = dev_diag_storage_dir();
    if let Err(e) = std::fs::create_dir_all(&dir) {
        return (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(serde_json::json!({ "error": format!("创建诊断目录失败: {e}") })),
        );
    }
    prune_old_dev_diags(&dir, Duration::from_secs(7 * 24 * 3600));
    let file_name = format!("{id}.{ext}");
    let out_path = dir.join(&file_name);
    if let Err(e) = std::fs::write(&out_path, &body) {
        return (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(serde_json::json!({ "error": format!("保存诊断包失败: {e}") })),
        );
    }
    tracing::info!(
        user = %user.username,
        file = %file_name,
        bytes = body.len(),
        "Stored Qlink Dev diagnostic bundle"
    );
    (
        StatusCode::OK,
        Json(serde_json::json!({
            "ok": true,
            "id": id,
            "file": file_name,
            "bytes": body.len(),
            "session_id": session_id,
            "platform": platform,
        })),
    )
}

async fn dev_diag_list_handler(
    State(state): State<Arc<HubState>>,
    headers: HeaderMap,
) -> impl IntoResponse {
    let Some(token) = extract_bearer(&headers) else {
        return (
            StatusCode::UNAUTHORIZED,
            Json(serde_json::json!({ "error": "unauthorized" })),
        );
    };
    let Some(user) = state.accounts.verify_token(token) else {
        return (
            StatusCode::UNAUTHORIZED,
            Json(serde_json::json!({ "error": "unauthorized" })),
        );
    };
    if !user.is_admin {
        return (
            StatusCode::FORBIDDEN,
            Json(serde_json::json!({ "error": "admin required" })),
        );
    }
    let dir = dev_diag_storage_dir();
    let mut items: Vec<serde_json::Value> = Vec::new();
    if let Ok(rd) = std::fs::read_dir(&dir) {
        let mut entries: Vec<(u64, String, u64)> = rd
            .flatten()
            .filter_map(|ent| {
                let meta = ent.metadata().ok()?;
                if !meta.is_file() {
                    return None;
                }
                let mtime = meta
                    .modified()
                    .ok()?
                    .duration_since(std::time::UNIX_EPOCH)
                    .ok()?
                    .as_secs();
                let name = ent.file_name().to_string_lossy().to_string();
                Some((mtime, name, meta.len()))
            })
            .collect();
        entries.sort_by(|a, b| b.0.cmp(&a.0));
        for (mtime, name, size) in entries.into_iter().take(100) {
            items.push(serde_json::json!({
                "file": name,
                "size": size,
                "modified_unix": mtime,
            }));
        }
    }
    (
        StatusCode::OK,
        Json(serde_json::json!({ "ok": true, "items": items })),
    )
}

async fn ingest_connect_telemetry_handler(
    State(state): State<Arc<HubState>>,
    Json(report): Json<qlink_net::diag::ConnectTelemetryReport>,
) -> StatusCode {
    match state.telemetry.record(report) {
        Ok(()) => StatusCode::NO_CONTENT,
        Err(_) => StatusCode::SERVICE_UNAVAILABLE,
    }
}

async fn admin_p2p_stats_handler(
    State(state): State<Arc<HubState>>,
    headers: HeaderMap,
) -> Result<Json<serde_json::Value>, (StatusCode, Json<serde_json::Value>)> {
    let _ = require_admin(&state, &headers)?;
    Ok(Json(state.telemetry.summarize()))
}

/// C8.1: Mobile-to-mobile file-body HTTP relay is permanently disabled (zero Aliyun file-body traffic).
async fn mobile_files_transfer_disabled_handler() -> impl IntoResponse {
    (
        StatusCode::GONE,
        Json(serde_json::json!({
            "error": "mobile_file_http_relay_disabled",
            "detail": "手机互传已升级为纯 P2P QUIC 直连，不再经过阿里云服务器转发"
        })),
    )
}

async fn health_handler(State(state): State<Arc<HubState>>) -> impl IntoResponse {
    let hosts = state.hosts.read().await.len();
    let relays = state.relay_sessions.len();
    let email_provider = state.otp_gateways.email_provider();
    let sms_provider = state.otp_gateways.sms_provider();
    let (stun_ipv6, relay_udp_ipv6) = advertised_ipv6_endpoints(&state);
    Json(serde_json::json!({
        "status": "ok",
        "service": "qlink-hub-rs",
        "version": LATEST_CLIENT_VERSION,
        // Informational compatibility field. Clients resolve updates via GitHub.
        "latest_client_version": LATEST_CLIENT_VERSION,
        "online_hosts": hosts,
        "active_relay_sessions": relays,
        "allow_pure_relay": state.accounts.allow_pure_relay(),
        "allow_cf_relay": state.accounts.allow_cf_relay(),
        "bgp_assist_enabled": state.bgp_assist_enabled,
        "stun": state.public_stun_addr,
        "stun_secondary": state.public_stun_secondary_addr,
        "stun_ipv6": stun_ipv6,
        "relay_udp": state.public_relay_udp_addr,
        "relay_udp_ipv6": relay_udp_ipv6,
        "relay_bytes_total": state.relay_bytes_total.load(Ordering::Relaxed),
        "assist_bytes_total": state.assist_bytes_total.load(Ordering::Relaxed),
        "wechat_enabled": false,
        "email_otp_enabled": email_provider.is_some(),
        "sms_otp_enabled": sms_provider.is_some(),
        "email_provider": email_provider,
        "sms_provider": sms_provider,
    }))
}

async fn devices_handler(
    State(state): State<Arc<HubState>>,
    headers: HeaderMap,
) -> impl IntoResponse {
    if let Err(err) = require_admin(&state, &headers) {
        return err.into_response();
    }
    let list: Vec<DeviceSummary> = state
        .hosts
        .read()
        .await
        .values()
        .map(|h| DeviceSummary {
            device_id: h.device_id.clone(),
            hostname: h.hostname.clone(),
            os_name: h.os_name.clone(),
            online: true,
        })
        .collect();
    (StatusCode::OK, Json(list)).into_response()
}

async fn ws_handler(
    ws: WebSocketUpgrade,
    State(state): State<Arc<HubState>>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
) -> impl IntoResponse {
    let ip = state.security.client_ip(Some(peer), &headers);
    if state.security.check_banned(ip).is_some() {
        return (
            StatusCode::FORBIDDEN,
            Json(serde_json::json!({ "error": "IP 已被封禁", "code": "ip_blacklisted" })),
        )
            .into_response();
    }
    let Some(permit) = state.security.try_acquire_ws_slot(ip) else {
        state
            .security
            .record_anomaly(ip, "ws_conn_limit", "/ws", "WebSocket 并发连接数超限", 3);
        return (
            StatusCode::TOO_MANY_REQUESTS,
            Json(serde_json::json!({ "error": "并发连接数超过限制", "code": "ws_limit_exceeded" })),
        )
            .into_response();
    };
    ws.max_message_size(65_536)
        .max_frame_size(65_536)
        .on_upgrade(move |socket| handle_ws_client(socket, state, permit))
        .into_response()
}

async fn handle_ws_client(socket: WebSocket, state: Arc<HubState>, _ws_permit: WsIpPermit) {
    let (mut ws_tx, mut ws_rx) = socket.split();
    let (tx, mut rx) = mpsc::channel::<WsOutFrame>(128);

    let writer = tokio::spawn(async move {
        let mut ping_iv = tokio::time::interval(Duration::from_secs(35));
        ping_iv.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        ping_iv.tick().await;
        loop {
            tokio::select! {
                maybe_frame = rx.recv() => {
                    let Some(frame) = maybe_frame else { break };
                    let data = match frame {
                        WsOutFrame::Signal(env) => env.encode_to_vec(),
                        WsOutFrame::Raw(raw) => raw,
                    };
                    if ws_tx.send(Message::Binary(data.into())).await.is_err() {
                        break;
                    }
                }
                _ = ping_iv.tick() => {
                    if ws_tx.send(Message::Ping(Vec::new().into())).await.is_err() {
                        break;
                    }
                }
            }
        }
    });

    let mut registered_device_id: Option<String> = None;
    let mut request_window = Instant::now();
    let mut request_count = 0u32;

    // Reap half-open cellular NAT-dropped TCP sockets within 90s so stale sessions never exhaust WsIpPermit!
    while let Ok(Some(Ok(frame))) =
        tokio::time::timeout(Duration::from_secs(90), ws_rx.next()).await
    {
        let bytes = match frame {
            Message::Binary(b) => b,
            Message::Close(_) => break,
            _ => continue,
        };

        // Fast-path: E2EE QUIC WebSocket Relay Tunnel (`[0x04 | 16-byte session_id | quic_datagram]`)
        // Uses lock-free `read()` + atomic timestamp and bounded queue drop to eliminate TCP bufferbloat!
        if bytes.len() > 17 && bytes[0] == 0x04 {
            if !state.accounts.allow_pure_relay() {
                continue;
            }
            if let Ok(session_id) = std::str::from_utf8(&bytes[1..17]) {
                let now_ms = now_unix_ms();
                let target_tx = {
                    let tunnels = state.ws_relay_tunnels.read().await;
                    if let Some(t) = tunnels.get(session_id) {
                        if now_ms.saturating_sub(t.created_at_ms) >= MAX_WS_RELAY_LIFETIME_MS {
                            None
                        } else {
                            // M-05: Per-session Mbps rate cap matching UDP relay (`relay_max_bytes_per_sec`).
                            let prev_start = t
                                .rate_window_start_ms
                                .load(std::sync::atomic::Ordering::Relaxed);
                            let allowed = if now_ms.saturating_sub(prev_start) >= 1000 {
                                t.rate_window_start_ms
                                    .store(now_ms, std::sync::atomic::Ordering::Relaxed);
                                t.rate_window_bytes.store(
                                    bytes.len() as u64,
                                    std::sync::atomic::Ordering::Relaxed,
                                );
                                true
                            } else {
                                let used = t.rate_window_bytes.fetch_add(
                                    bytes.len() as u64,
                                    std::sync::atomic::Ordering::Relaxed,
                                ) + bytes.len() as u64;
                                used <= state.relay_max_bytes_per_sec
                            };
                            if !allowed {
                                None
                            } else {
                                t.last_active_ms
                                    .store(now_ms, std::sync::atomic::Ordering::Relaxed);
                                if t.viewer_tx.same_channel(&tx) {
                                    Some(t.host_tx.clone())
                                } else if t.host_tx.same_channel(&tx) {
                                    Some(t.viewer_tx.clone())
                                } else {
                                    None
                                }
                            }
                        }
                    } else {
                        None
                    }
                };
                if let Some(peer_tx) = target_tx {
                    // Cap in-flight WS relay frames at 32 (~38 KB) to keep latency low under congestion
                    if peer_tx.capacity() >= 96 {
                        let _ = peer_tx.try_send(WsOutFrame::Raw(bytes.to_vec()));
                    }
                }
            }
            continue;
        }

        let Ok(env) = SignalEnvelope::decode(bytes.as_ref()) else {
            continue;
        };
        let Some(body) = env.body else {
            continue;
        };
        if !matches!(body, SignalBody::Ping(_) | SignalBody::Pong(_)) {
            if request_window.elapsed() >= Duration::from_secs(10) {
                request_window = Instant::now();
                request_count = 0;
            }
            request_count += 1;
            if request_count > 100 {
                tracing::warn!(
                    device_id = ?registered_device_id,
                    request_count,
                    "signaling WS rate limit exceeded (>100 non-heartbeat msgs/10s); closing"
                );
                break;
            }
        }

        match body {
            SignalBody::Ping(p) => {
                let _ = tx.try_send(WsOutFrame::Signal(SignalEnvelope::wrap(SignalBody::Pong(
                    Pong { ts_ms: p.ts_ms },
                ))));
            }
            SignalBody::Pong(_) => {}
            SignalBody::RegisterHost(reg) => {
                if reg.protocol_version < qlink_proto::control::MIN_SUPPORTED_PROTOCOL_VERSION {
                    let _ = tx
                        .send(WsOutFrame::Signal(SignalEnvelope::wrap(
                            SignalBody::RegisterAck(RegisterAck {
                                ok: false,
                                error: "UPGRADE_REQUIRED: Qlink v3.0 protocol required".into(),
                                heartbeat_interval_sec: 15,
                                stun_addr: String::new(),
                                stun_secondary_addr: String::new(),
                            }),
                        )))
                        .await;
                    continue;
                }
                let derived = derive_device_id(&reg.public_key);
                let sign_msg = format!("REGISTER:{}:{}", reg.device_id, reg.timestamp_unix);
                let now = SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default().as_secs();
                let valid = reg.public_key.len() == 32
                    && valid_registration_time(reg.timestamp_unix, now)
                    && registered_device_id.as_ref().is_none_or(|id| id == &reg.device_id)
                    && derived == reg.device_id
                    && verify_ed25519(&reg.public_key, sign_msg.as_bytes(), &reg.signature);
                if !valid {
                    let _ = tx
                        .send(WsOutFrame::Signal(SignalEnvelope::wrap(
                            SignalBody::RegisterAck(RegisterAck {
                                ok: false,
                                error: "invalid Ed25519 device signature".into(),
                                heartbeat_interval_sec: 15,
                                stun_addr: String::new(),
                                stun_secondary_addr: String::new(),
                            }),
                        )))
                        .await;
                    continue;
                }
                tracing::info!(
                    device_id = %reg.device_id,
                    hostname = %reg.hostname,
                    os = %reg.os_name,
                    "Host registered online"
                );
                let registered_id = reg.device_id.clone();
                registered_device_id = Some(registered_id.clone());
                let bound_allow_control = state
                    .accounts
                    .touch_device_online(&reg.device_id, &reg.hostname, &reg.os_name);
                state.hosts.write().await.insert(
                    reg.device_id.clone(),
                    PeerSlot {
                        device_id: reg.device_id,
                        hostname: reg.hostname,
                        os_name: reg.os_name,
                        tx: tx.clone(),
                    },
                );
                let _ = tx
                    .send(WsOutFrame::Signal(SignalEnvelope::wrap(
                        SignalBody::RegisterAck(RegisterAck {
                            ok: true,
                            error: String::new(),
                            heartbeat_interval_sec: 15,
                            stun_addr: state.public_stun_addr.clone(),
                            stun_secondary_addr: state.public_stun_secondary_addr.clone(),
                        }),
                    )))
                    .await;
                if bound_allow_control == Some(false) {
                    let _ = tx.try_send(WsOutFrame::Signal(SignalEnvelope::wrap(
                        SignalBody::AllowControlSync(qlink_proto::signaling::AllowControlSync {
                            allow_control: false,
                            ts_unix: now,
                        }),
                    )));
                }
            }
            SignalBody::ConnectRequest(mut req) => {
                if req.protocol_version < qlink_proto::control::MIN_SUPPORTED_PROTOCOL_VERSION {
                    let _ = tx.try_send(WsOutFrame::Signal(SignalEnvelope::wrap(
                        SignalBody::ConnectResponse(ConnectResponse {
                            session_id: req.session_id,
                            accepted: false,
                            error: "UPGRADE_REQUIRED: Qlink v3.0 protocol required".into(),
                            ..Default::default()
                        }),
                    )));
                    continue;
                }
                // QUIC subsequently proves possession of this exact viewer key.
                if req.viewer_public_key.len() != 32
                    || derive_device_id(&req.viewer_public_key) != req.viewer_device_id
                    || req.session_id.is_empty() || req.session_id.len() > 128
                    || req.probe_key.len() != 32 || req.candidates.len() > 64
                {
                    continue;
                }
                // Verify ConnectRequest Ed25519 PoP against the RAW wire `target_device_id`
                // BEFORE `resolve_device_id` normalizes 9-digit `short_id` or formatting.
                let now_secs = SystemTime::now()
                    .duration_since(UNIX_EPOCH)
                    .unwrap_or_default()
                    .as_secs();
                if !req.viewer_signature.is_empty() {
                    if !valid_registration_time(req.timestamp_unix, now_secs) {
                        let _ = tx.try_send(WsOutFrame::Signal(SignalEnvelope::wrap(
                            SignalBody::ConnectResponse(ConnectResponse {
                                session_id: req.session_id,
                                accepted: false,
                                error: "ConnectRequest timestamp expired".into(),
                                ..Default::default()
                            }),
                        )));
                        continue;
                    }
                    let canonical_msg = qlink_net::signaling::canonical_connect_request_message(
                        &req.session_id,
                        &req.target_device_id,
                        &req.viewer_device_id,
                        req.timestamp_unix,
                        &req.probe_key,
                    );
                    if !verify_ed25519(
                        &req.viewer_public_key,
                        canonical_msg.as_bytes(),
                        &req.viewer_signature,
                    ) {
                        let _ = tx.try_send(WsOutFrame::Signal(SignalEnvelope::wrap(
                            SignalBody::ConnectResponse(ConnectResponse {
                                session_id: req.session_id,
                                accepted: false,
                                error: "invalid ConnectRequest Ed25519 signature".into(),
                                ..Default::default()
                            }),
                        )));
                        continue;
                    }
                    let replay_key = (req.viewer_device_id.clone(), req.session_id.clone());
                    let mut replays = state.connect_req_replays.write().await;
                    replays.retain(|_, seen| now_secs.saturating_sub(*seen) <= 300);
                    if replays.contains_key(&replay_key) {
                        drop(replays);
                        let _ = tx.try_send(WsOutFrame::Signal(SignalEnvelope::wrap(
                            SignalBody::ConnectResponse(ConnectResponse {
                                session_id: req.session_id,
                                accepted: false,
                                error: "duplicate or replayed ConnectRequest".into(),
                                ..Default::default()
                            }),
                        )));
                        continue;
                    }
                    if replays.len() >= MAX_CONNECT_REPLAY_ENTRIES {
                        let mut entries: Vec<_> =
                            replays.iter().map(|(k, v)| (k.clone(), *v)).collect();
                        entries.sort_by_key(|(_, v)| *v);
                        for (k, _) in entries.into_iter().take(MAX_CONNECT_REPLAY_ENTRIES / 2) {
                            replays.remove(&k);
                        }
                    }
                    replays.insert(replay_key, now_secs);
                } else if state.security.config.require_signature {
                    let _ = tx.try_send(WsOutFrame::Signal(SignalEnvelope::wrap(
                        SignalBody::ConnectResponse(ConnectResponse {
                            session_id: req.session_id,
                            accepted: false,
                            error: "UPGRADE_REQUIRED: ConnectRequest signature required".into(),
                            ..Default::default()
                        }),
                    )));
                    continue;
                }
                req.target_device_id = state.accounts.resolve_device_id(&req.target_device_id);
                let viewer_canonical = state.accounts.resolve_device_id(&req.viewer_device_id);
                // Hard anti-self-control gate at signaling layer (blocks short-ID, device-ID & pubkey self-dial)
                if req.target_device_id == req.viewer_device_id || req.target_device_id == viewer_canonical {
                    let _ = tx.try_send(WsOutFrame::Signal(SignalEnvelope::wrap(
                        SignalBody::ConnectResponse(ConnectResponse {
                            session_id: req.session_id,
                            accepted: false,
                            error: "不能远程控制本机设备".into(),
                            ..Default::default()
                        }),
                    )));
                    continue;
                }
                if !state.accounts.device_allows_control(&req.target_device_id) {
                    let _ = tx.try_send(WsOutFrame::Signal(SignalEnvelope::wrap(
                        SignalBody::ConnectResponse(ConnectResponse {
                            session_id: req.session_id,
                            error: "remote control disabled".into(),
                            ..Default::default()
                        }),
                    )));
                    continue;
                }
                let target = {
                    let hosts_guard = state.hosts.read().await;
                    if let Some(exact) = hosts_guard.get(&req.target_device_id) {
                        Some(exact.clone())
                    } else {
                        // Canonical alphanumeric fallback so un-hyphenated IDs (e.g. `QLFYBX...`)
                        // always match hyphenated online Hosts (`QL-FYBX-...`) cleanly!
                        let want_canon: String = req
                            .target_device_id
                            .chars()
                            .filter(|c| c.is_ascii_alphanumeric())
                            .map(|c| c.to_ascii_uppercase())
                            .collect();
                        hosts_guard
                            .values()
                            .find(|h| {
                                h.device_id
                                    .chars()
                                    .filter(|c| c.is_ascii_alphanumeric())
                                    .map(|c| c.to_ascii_uppercase())
                                    .eq(want_canon.chars())
                            })
                            .cloned()
                    }
                };
                let Some(host) = target else {
                    let _ = tx
                        .send(WsOutFrame::Signal(SignalEnvelope::wrap(
                            SignalBody::ConnectResponse(ConnectResponse {
                                session_id: req.session_id,
                                accepted: false,
                                error: "target device is offline".into(),
                                host_public_key: Vec::new(),
                                candidates: Vec::new(),
                                relay_grant: None,
                            }),
                        )))
                        .await;
                    continue;
                };
                if host.device_id == req.viewer_device_id || host.device_id == viewer_canonical {
                    let _ = tx.try_send(WsOutFrame::Signal(SignalEnvelope::wrap(
                        SignalBody::ConnectResponse(ConnectResponse {
                            session_id: req.session_id,
                            accepted: false,
                            error: "不能远程控制本机设备".into(),
                            ..Default::default()
                        }),
                    )));
                    continue;
                }
                // Hard 1-to-1 signaling gate: prevents bypassing HTTP control-session leases via direct WS!
                {
                    let now_ms = now_unix_ms();
                    let mut leases = state.control_leases.write().await;
                    leases.retain(|_, v| now_ms.saturating_sub(v.updated_at_ms) <= CONTROL_LEASE_TTL_MS);
                    if let Some(existing) = leases.get(&req.target_device_id) {
                        if existing.controller_device_id != req.viewer_device_id
                            && existing.controller_device_id != viewer_canonical
                        {
                            let _ = tx.try_send(WsOutFrame::Signal(SignalEnvelope::wrap(
                                SignalBody::ConnectResponse(ConnectResponse {
                                    session_id: req.session_id,
                                    accepted: false,
                                    error: format!(
                                        "该设备正在被「{}」控制中（仅支持一对一远控）",
                                        existing.controller_name
                                    ),
                                    ..Default::default()
                                }),
                            )));
                            continue;
                        }
                    }
                    if leases.iter().any(|(tid, l)| {
                        (l.controller_device_id == req.viewer_device_id
                            || l.controller_device_id == viewer_canonical)
                            && *tid != req.target_device_id
                    }) {
                        let _ = tx.try_send(WsOutFrame::Signal(SignalEnvelope::wrap(
                            SignalBody::ConnectResponse(ConnectResponse {
                                session_id: req.session_id,
                                accepted: false,
                                error: "当前设备正在控制其他设备（仅支持一对一远控）".into(),
                                ..Default::default()
                            }),
                        )));
                        continue;
                    }
                    // Anti-chaining (`A -> B` blocks `B -> C`): caller is currently being controlled
                    if let Some(controlling_me) = leases
                        .get(&req.viewer_device_id)
                        .or_else(|| leases.get(&viewer_canonical))
                    {
                        let _ = tx.try_send(WsOutFrame::Signal(SignalEnvelope::wrap(
                            SignalBody::ConnectResponse(ConnectResponse {
                                session_id: req.session_id,
                                accepted: false,
                                error: format!(
                                    "本机正在被「{}」远程控制中，禁止在被控期间操控其他设备",
                                    controlling_me.controller_name
                                ),
                                ..Default::default()
                            }),
                        )));
                        continue;
                    }
                    // Reverse anti-chaining (`A -> B` blocks `C -> A`): target is currently controlling another device
                    let target_canonical = state.accounts.resolve_device_id(&req.target_device_id);
                    if leases.values().any(|l| {
                        l.controller_device_id == req.target_device_id
                            || l.controller_device_id == target_canonical
                    }) {
                        let _ = tx.try_send(WsOutFrame::Signal(SignalEnvelope::wrap(
                            SignalBody::ConnectResponse(ConnectResponse {
                                session_id: req.session_id,
                                accepted: false,
                                error: "目标设备正在远程控制其他设备中，禁止链式远控".into(),
                                ..Default::default()
                            }),
                        )));
                        continue;
                    }
                }

                // Authoritatively stamp same-account trust so devices under the same logged-in
                // Qlink account connect with 1 click (UU-Remote-style zero-friction control).
                req.same_account = state
                    .accounts
                    .are_same_account(&req.viewer_device_id, &req.target_device_id);
                let allow_pure_relay = state.accounts.allow_pure_relay();
                let allow_cf_relay = state.accounts.allow_cf_relay();
                let has_edge_free_relay = allow_cf_relay
                    && !state.cf_relay_ws_url.trim().is_empty()
                    && !state.cf_relay_hmac_secret.trim().is_empty();
                if req.force_relay && !allow_pure_relay && !has_edge_free_relay {
                    let _ = tx.try_send(WsOutFrame::Signal(SignalEnvelope::wrap(
                        SignalBody::ConnectResponse(ConnectResponse {
                            session_id: req.session_id,
                            accepted: false,
                            error: "中转服务维护中，暂不可用".into(),
                            ..Default::default()
                        }),
                    )));
                    continue;
                }

                let mut pending = state.pending_sessions.write().await;
                pending.retain(|_, s| s.is_live());
                if pending.contains_key(&req.session_id) || pending.len() >= MAX_PENDING_SESSIONS
                    || pending.values().filter(|s| s.viewer_tx.same_channel(&tx)).count() >= 8
                {
                    continue;
                }
                let now = Instant::now();
                let mut token = [0u8; 16];
                let issue_grant = allow_pure_relay || state.bgp_assist_enabled || has_edge_free_relay;
                let (viewer_grant, host_grant) = if issue_grant {
                    rand::thread_rng().fill_bytes(&mut token);
                    state
                        .relay_sessions
                        .insert(token, RelaySession::new(relay_mono_ms()));
                    let now_secs = SystemTime::now()
                        .duration_since(UNIX_EPOCH)
                        .unwrap_or_default()
                        .as_secs();
                    let expires = now_secs + 1800;
                    // Independent dual admin policy: CF Workers WS edge relay requires `allow_cf_relay`
                    // (signing distinct V2 role+cap-bound 180s tokens for Viewer vs Host), while
                    // Aliyun paid UDP/MASQUE pure relay requires `allow_pure_relay`.
                    let (viewer_cf_url, host_cf_url) = build_cf_role_urls(
                        allow_cf_relay,
                        &state.cf_relay_ws_url,
                        &state.cf_relay_hmac_secret,
                        &req.session_id,
                        now_secs,
                        cf_relay_cap_kbps(),
                    );
                    let (masque_pin_version, masque_pin) = if allow_pure_relay && !state.public_masque_addr.is_empty() {
                        state.public_masque_pin.as_ref().map(|p| p.to_grant_fields()).unwrap_or_default()
                    } else { (0, Vec::new()) };
                    let base_grant = RelayGrant {
                        relay_udp_addr: if allow_pure_relay || state.bgp_assist_enabled {
                            state.public_relay_udp_addr.clone()
                        } else {
                            String::new()
                        },
                        relay_tls_addr: viewer_cf_url,
                        session_token: token.to_vec(),
                        expires_at_unix: expires,
                        assist_only: !allow_pure_relay,
                        stun_secondary_addr: state.public_stun_secondary_addr.clone(),
                        relay_masque_addr: if allow_pure_relay {
                            state.public_masque_addr.clone()
                        } else {
                            String::new()
                        },
                        relay_masque_pin_version: masque_pin_version,
                        relay_masque_pin: masque_pin,
                    };
                    let mut h_grant = base_grant.clone();
                    h_grant.relay_tls_addr = host_cf_url;
                    (base_grant, h_grant)
                } else {
                    (RelayGrant::default(), RelayGrant::default())
                };
                let session_id = req.session_id.clone();
                pending.insert(
                    session_id.clone(),
                    PendingSession {
                        viewer_tx: tx.clone(),
                        host_tx: host.tx.clone(),
                        target_device_id: req.target_device_id.clone(),
                        viewer_device_id: req.viewer_device_id.clone(),
                        viewer_grant,
                        host_grant,
                        created_at: now,
                        responded: false,
                    },
                );
                if host
                    .tx
                    .try_send(WsOutFrame::Signal(SignalEnvelope::wrap(
                        SignalBody::ConnectRequest(req),
                    )))
                    .is_err()
                {
                    pending.remove(&session_id);
                    if issue_grant {
                        state.relay_sessions.remove(&token);
                    }
                }
            }
            SignalBody::ConnectResponse(mut resp) => {
                // Keep live PendingSession after ConnectResponse (marked `responded = true`) so
                // bidirectional CandidateTrickle continues flowing during the P2P race.
                let session = {
                    let mut pending = state.pending_sessions.write().await;
                    if let Some(s) = pending.get_mut(&resp.session_id) {
                        if s.accepts_response(&tx) {
                            s.responded = true;
                            let info = (
                                s.viewer_tx.clone(),
                                s.viewer_grant.clone(),
                                s.host_grant.clone(),
                                s.target_device_id.clone(),
                                s.viewer_device_id.clone(),
                            );
                            if !resp.accepted {
                                pending.remove(&resp.session_id);
                            }
                            Some(info)
                        } else {
                            None
                        }
                    } else {
                        None
                    }
                };
                if let Some((viewer_tx, mut viewer_grant, mut host_grant, target_device_id, viewer_device_id)) = session {
                    let allow_pure_relay =
                        state.accounts.allow_pure_relay() && !viewer_grant.session_token.is_empty();
                    if !state.accounts.allow_cf_relay() {
                        viewer_grant.relay_tls_addr.clear();
                        host_grant.relay_tls_addr.clear();
                    }
                    // If permission changed while the Host was deciding, do not
                    // advertise a now-disabled MASQUE endpoint or its grant pin.
                    if !allow_pure_relay {
                        viewer_grant.relay_masque_addr.clear();
                        viewer_grant.relay_masque_pin_version = 0;
                        viewer_grant.relay_masque_pin.clear();
                        host_grant.relay_masque_addr.clear();
                        host_grant.relay_masque_pin_version = 0;
                        host_grant.relay_masque_pin.clear();
                    }
                    let has_cf_grant = !viewer_grant.relay_tls_addr.is_empty()
                        && !host_grant.relay_tls_addr.is_empty();
                    let grant_active = !viewer_grant.session_token.is_empty()
                        && (allow_pure_relay || state.bgp_assist_enabled || has_cf_grant);
                    if resp.accepted {
                        if allow_pure_relay {
                            let mut tunnels = state.ws_relay_tunnels.write().await;
                            let now_ms = now_unix_ms();
                            if tunnels.len() < MAX_WS_RELAY_TUNNELS {
                                tunnels.insert(
                                    resp.session_id.clone(),
                                    WsRelayTunnel {
                                        target_device_id,
                                        viewer_device_id,
                                        viewer_tx: viewer_tx.clone(),
                                        host_tx: tx.clone(),
                                        last_active_ms: Arc::new(
                                            std::sync::atomic::AtomicU64::new(now_ms),
                                        ),
                                        created_at_ms: now_ms,
                                        rate_window_start_ms: Arc::new(
                                            std::sync::atomic::AtomicU64::new(now_ms),
                                        ),
                                        rate_window_bytes: Arc::new(
                                            std::sync::atomic::AtomicU64::new(0),
                                        ),
                                    },
                                );
                            }
                            drop(tunnels);
                        }
                        resp.relay_grant = if grant_active { Some(viewer_grant) } else { None };
                        // M-25: Use `try_send` so a stalled consumer can NEVER HoL-block the Host's signaling loop.
                        let _ = tx.try_send(WsOutFrame::Signal(SignalEnvelope::wrap(
                            SignalBody::ConnectResponse(ConnectResponse {
                                session_id: resp.session_id.clone(),
                                accepted: true,
                                error: String::new(),
                                host_public_key: resp.host_public_key.clone(),
                                candidates: Vec::new(),
                                relay_grant: if grant_active { Some(host_grant) } else { None },
                            }),
                        )));
                    }
                    let _ = viewer_tx.try_send(WsOutFrame::Signal(SignalEnvelope::wrap(
                        SignalBody::ConnectResponse(resp),
                    )));
                }
            }
            SignalBody::CandidateTrickle(trickle) => {
                if trickle.candidates.len() > 32 {
                    continue;
                }
                let peer_tx = state
                    .pending_sessions
                    .read()
                    .await
                    .get(&trickle.session_id)
                    .and_then(|s| s.peer_for_trickle(&tx));
                if let Some(peer_tx) = peer_tx {
                    let _ = peer_tx.try_send(WsOutFrame::Signal(SignalEnvelope::wrap(
                        SignalBody::CandidateTrickle(trickle),
                    )));
                }
            }
            _ => {}
        }
    }

    state.pending_sessions.write().await.retain(|_, s| {
        !s.viewer_tx.same_channel(&tx) && !s.host_tx.same_channel(&tx)
    });
    state.ws_relay_tunnels.write().await.retain(|_, t| {
        !t.viewer_tx.same_channel(&tx) && !t.host_tx.same_channel(&tx)
    });
    writer.abort();
    if let Some(dev_id) = registered_device_id {
        let mut hosts = state.hosts.write().await;
        let removed_active = if hosts.get(&dev_id).is_some_and(|host| host.tx.same_channel(&tx)) {
            hosts.remove(&dev_id);
            true
        } else {
            false
        };
        drop(hosts);
        if removed_active {
            // Clear stale control lease immediately when the controlled Host disconnects/restarts
            // so its device card never stays stuck showing "被控中".
            state.control_leases.write().await.remove(&dev_id);
            state.control_nudges.write().await.remove(&dev_id);
            tracing::info!(device_id = %dev_id, "Host disconnected");
        } else {
            tracing::debug!(device_id = %dev_id, "Superseded Host WS cleaned up");
        }
    }
}

async fn run_stun_server(sock: UdpSocket) {
    let mut buf = [0u8; 1500];
    loop {
        let Ok((n, from_raw)) = sock.recv_from(&mut buf).await else {
            continue;
        };
        let from = unwrap_v4_mapped(from_raw);
        if let Some(tx_id) = stun::parse_binding_request(&buf[..n]) {
            let resp = stun::build_binding_response(tx_id, from);
            let _ = sock.send_to(&resp, from_raw).await;
        }
    }
}

async fn run_relay_server(sock: Arc<UdpSocket>, state: Arc<HubState>) {
    let Ok(local_addr) = sock.local_addr() else {
        tracing::error!("UDP relay socket missing local_addr");
        return;
    };
    let batch_sock = UdpBatchSocket::new(sock.clone());
    let mut recv_buf = RecvBatch::new();
    let mut send_buf = SendBatch::new();
    let mut legacy_buf = [0u8; 2048];
    loop {
        if is_hub_relay_legacy_loop() {
            let Ok((n, from_raw)) = sock.recv_from(&mut legacy_buf).await else {
                continue;
            };
            let from_unwrapped = unwrap_v4_mapped(from_raw);
            if state.security.check_banned(from_unwrapped.ip()).is_some() {
                continue;
            }
            if n < RELAY_HEADER_LEN {
                continue;
            }
            let magic = legacy_buf[0];
            if magic != MAGIC_RELAY && magic != MAGIC_ASSIST {
                continue;
            }
            let is_reg = magic == MAGIC_RELAY && n == RELAY_HEADER_LEN;
            let pure_relay_allowed = state.accounts.allow_pure_relay();
            let bootstrap_only = magic == MAGIC_RELAY && !is_reg && !pure_relay_allowed;
            if bootstrap_only && !state.bgp_assist_enabled {
                continue;
            }
            if magic == MAGIC_ASSIST && !state.bgp_assist_enabled {
                continue;
            }
            let Ok(token): Result<[u8; 16], _> = legacy_buf[1..RELAY_HEADER_LEN].try_into() else {
                continue;
            };
            let Some(sess) = state.relay_sessions.get(&token) else {
                continue;
            };
            let now_ms = relay_mono_ms();
            let Some(target) = sess.resolve_peer_fast(from_raw, now_ms, is_reg) else {
                continue;
            };
            if is_reg {
                sess.last_active_ms.store(now_ms, Ordering::Relaxed);
                let qad = build_relay_qad_echo(&token, from_unwrapped);
                if state.allow_qad_echo(&sess, now_ms, qad.len(), pure_relay_allowed) {
                    let dst = relay_batch::normalize_udp_target(local_addr, from_raw);
                    let _ = sock.send_to(&qad, dst).await;
                }
            } else if magic == MAGIC_ASSIST {
                if state.allow_assist_packet(&sess, now_ms, n, pure_relay_allowed) {
                    if let Some(peer) = target {
                        state.assist_bytes_total.fetch_add(n as u64, Ordering::Relaxed);
                        let dst = relay_batch::normalize_udp_target(local_addr, peer);
                        let _ = sock.send_to(&legacy_buf[..n], dst).await;
                    }
                }
            } else if bootstrap_only {
                if state.allow_bootstrap_packet(&sess, now_ms, n) {
                    if let Some(peer) = target {
                        state.assist_bytes_total.fetch_add(n as u64, Ordering::Relaxed);
                        let dst = relay_batch::normalize_udp_target(local_addr, peer);
                        let _ = sock.send_to(&legacy_buf[..n], dst).await;
                    }
                }
            } else {
                let global_ok = RelaySession::check_bucket_200ms(
                    &state.global_bucket_200ms,
                    &state.global_bucket_bytes,
                    now_ms,
                    n,
                    state.global_relay_max_bytes_per_sec,
                );
                if global_ok && sess.record_and_check_rate(now_ms, n, state.relay_max_bytes_per_sec) {
                    if let Some(peer) = target {
                        state.relay_bytes_total.fetch_add(n as u64, Ordering::Relaxed);
                        let dst = relay_batch::normalize_udp_target(local_addr, peer);
                        let _ = sock.send_to(&legacy_buf[..n], dst).await;
                    }
                }
            }
            continue;
        }

        let Ok(batch_count) = batch_sock.recv_batch(&mut recv_buf).await else {
            continue;
        };
        let now_ms = relay_mono_ms();
        send_buf.clear();
        let mut relay_bytes_batch = 0u64;
        let mut assist_bytes_batch = 0u64;
        let mut ok_ip_cache: [Option<std::net::IpAddr>; 2] = [None, None];
        let mut ok_ip_cursor = 0usize;

        for idx in 0..batch_count {
            let n = recv_buf.packet_len(idx);
            if n < RELAY_HEADER_LEN {
                continue;
            }
            let from_raw = recv_buf.packet_addr(idx);
            let from_unwrapped = unwrap_v4_mapped(from_raw);
            let ip = from_unwrapped.ip();
            if ok_ip_cache[0] != Some(ip) && ok_ip_cache[1] != Some(ip) {
                if state.security.check_banned(ip).is_some() {
                    continue;
                }
                ok_ip_cache[ok_ip_cursor & 1] = Some(ip);
                ok_ip_cursor = ok_ip_cursor.wrapping_add(1);
            }

            let pkt = recv_buf.packet_slice(idx);
            let magic = pkt[0];
            if magic != MAGIC_RELAY && magic != MAGIC_ASSIST {
                continue;
            }
            let is_reg = magic == MAGIC_RELAY && n == RELAY_HEADER_LEN;
            let pure_relay_allowed = state.accounts.allow_pure_relay();
            let bootstrap_only = magic == MAGIC_RELAY && !is_reg && !pure_relay_allowed;
            if bootstrap_only && !state.bgp_assist_enabled {
                continue;
            }
            if magic == MAGIC_ASSIST && !state.bgp_assist_enabled {
                continue;
            }
            let Ok(token): Result<[u8; 16], _> = pkt[1..RELAY_HEADER_LEN].try_into() else {
                continue;
            };
            // Strict one-way lock order: clone Arc<RelaySession> and release shard read lock
            // immediately before `resolve_peer_fast`.
            let Some(sess) = state.relay_sessions.get(&token) else {
                continue;
            };
            let Some(target) = sess.resolve_peer_fast(from_raw, now_ms, is_reg) else {
                continue;
            };
            if is_reg {
                sess.last_active_ms.store(now_ms, Ordering::Relaxed);
                let qad_len =
                    write_relay_qad_echo(&token, from_unwrapped, recv_buf.packet_mut(idx));
                if qad_len > 0 && state.allow_qad_echo(&sess, now_ms, qad_len, pure_relay_allowed) {
                    send_buf.push(
                        relay_batch::normalize_udp_target(local_addr, from_raw),
                        idx,
                        qad_len,
                    );
                }
            } else if magic == MAGIC_ASSIST {
                if state.allow_assist_packet(&sess, now_ms, n, pure_relay_allowed) {
                    if let Some(peer) = target {
                        assist_bytes_batch += n as u64;
                        send_buf.push(
                            relay_batch::normalize_udp_target(local_addr, peer),
                            idx,
                            n,
                        );
                    }
                }
            } else if bootstrap_only {
                if state.allow_bootstrap_packet(&sess, now_ms, n) {
                    if let Some(peer) = target {
                        assist_bytes_batch += n as u64;
                        send_buf.push(
                            relay_batch::normalize_udp_target(local_addr, peer),
                            idx,
                            n,
                        );
                    }
                }
            } else {
                let global_ok = RelaySession::check_bucket_200ms(
                    &state.global_bucket_200ms,
                    &state.global_bucket_bytes,
                    now_ms,
                    n,
                    state.global_relay_max_bytes_per_sec,
                );
                if global_ok && sess.record_and_check_rate(now_ms, n, state.relay_max_bytes_per_sec) {
                    if let Some(peer) = target {
                        relay_bytes_batch += n as u64;
                        send_buf.push(
                            relay_batch::normalize_udp_target(local_addr, peer),
                            idx,
                            n,
                        );
                    }
                }
            }
        }
        if relay_bytes_batch > 0 {
            state
                .relay_bytes_total
                .fetch_add(relay_bytes_batch, Ordering::Relaxed);
        }
        if assist_bytes_batch > 0 {
            state
                .assist_bytes_total
                .fetch_add(assist_bytes_batch, Ordering::Relaxed);
        }
        if !send_buf.is_empty() {
            let _ = batch_sock.send_batch(&recv_buf, &mut send_buf).await;
        }
    }
}

#[cfg(test)]
mod update_tests {
    use super::*;

    #[tokio::test]
    async fn legacy_update_endpoints_only_redirect_to_github_releases() {
        let response = latest_update_handler().await.into_response();
        assert_eq!(response.status(), StatusCode::FOUND);
        assert_eq!(response.headers()[header::LOCATION],
            "https://github.com/Bireo/Qlink/releases/latest/download/update-manifest.json");
        assert!(axum::body::to_bytes(response.into_body(), 0).await.unwrap().is_empty());
    }

    #[tokio::test]
    async fn legacy_altstore_endpoint_redirects_without_synthesizing_metadata() {
        let response = altstore_source_handler().await.into_response();
        assert_eq!(response.status(), StatusCode::FOUND);
        assert_eq!(response.headers()[header::LOCATION],
            "https://github.com/Bireo/Qlink/releases/latest/download/altstore-source.json");
        assert!(axum::body::to_bytes(response.into_body(), 0).await.unwrap().is_empty());
    }

    #[test]
    fn sign_cf_relay_url_matches_rfc2104_hmac_and_empty_when_disabled() {
        assert_eq!(sign_cf_relay_url("", "sec", "0123456789abcdef", "v", 1700000000, 10240), "");
        assert_eq!(
            sign_cf_relay_url("wss://r.example.com/ws-relay", "", "0123456789abcdef", "v", 1700000000, 10240),
            ""
        );
        assert_eq!(
            sign_cf_relay_url("wss://r.example.com/ws-relay", "secret-key", "0123456789abcdef", "x", 1700000000, 10240),
            ""
        );
        // [P2-1] Strict session_id validation: 16..=64 ASCII `[a-zA-Z0-9_-]` matching CF Worker.
        assert_eq!(
            sign_cf_relay_url("wss://r.example.com/ws-relay", "secret-key", "short15chars123", "v", 1700000000, 10240),
            ""
        );
        let too_long = "a".repeat(65);
        assert_eq!(
            sign_cf_relay_url("wss://r.example.com/ws-relay", "secret-key", &too_long, "v", 1700000000, 10240),
            ""
        );
        for bad_sid in ["0123456789abc&role=h", "0123456789abc def", "0123456789abcdef/x", "0123456789abcdef中"] {
            assert_eq!(
                sign_cf_relay_url("wss://r.example.com/ws-relay", "secret-key", bad_sid, "v", 1700000000, 10240),
                "",
                "must reject invalid session_id {bad_sid:?}"
            );
        }
        let max_valid_sid = format!("{}_-{}", "A".repeat(30), "9".repeat(32));
        assert_eq!(max_valid_sid.len(), 64);
        assert!(!sign_cf_relay_url("wss://r.example.com/ws-relay", "secret-key", &max_valid_sid, "v", 1700000000, 10240).is_empty());
        let url_v = sign_cf_relay_url(
            "wss://r.example.com/ws-relay/",
            "secret-key",
            "0123456789abcdef",
            "v",
            1700000000,
            10240,
        );
        let url_h = sign_cf_relay_url(
            "wss://r.example.com/ws-relay/",
            "secret-key",
            "0123456789abcdef",
            "h",
            1700000000,
            10240,
        );
        assert!(url_v.starts_with(
            "wss://r.example.com/ws-relay?sid=0123456789abcdef&role=v&exp=1700000000&cap=10240&sig="
        ));
        assert!(url_h.starts_with(
            "wss://r.example.com/ws-relay?sid=0123456789abcdef&role=h&exp=1700000000&cap=10240&sig="
        ));
        let sig_v = url_v.rsplit("sig=").next().unwrap();
        let sig_h = url_h.rsplit("sig=").next().unwrap();
        assert_eq!(sig_v.len(), 64);
        assert_eq!(sig_h.len(), 64);
        assert_ne!(sig_v, sig_h, "host and viewer V2 signatures must be distinct");
        let expected_v = hex::encode(hmac_sha256(
            b"secret-key",
            b"QLINK-CF-RELAY-V2:0123456789abcdef:v:1700000000:10240",
        ));
        assert_eq!(sig_v, expected_v);
        // RFC 2104 test vector check: HMAC-SHA256("key", "The quick brown fox jumps over the lazy dog")
        let vec_hex = hex::encode(hmac_sha256(b"key", b"The quick brown fox jumps over the lazy dog"));
        assert_eq!(vec_hex, "f7bc83f430538424b13298e6aa6fb143ef4d59a14946175997479dbc2d1a3cd8");
    }

    #[test]
    fn cf_relay_grant_suppressed_when_disabled_and_v2_ttl_is_180s() {
        let now = 1_700_000_000u64;
        // Server-side enforcement: allow_cf_relay == false suppresses relay_tls_addr even when configured.
        let (v_off, h_off) = build_cf_role_urls(
            false,
            "wss://relay.example.com/ws-relay",
            "super-secret",
            "0123456789abcdef",
            now,
            CF_RELAY_DEFAULT_CAP_KBPS,
        );
        assert!(v_off.is_empty());
        assert!(h_off.is_empty());

        // When enabled, issues distinct role-bound URLs with exp = now + 180s.
        let (v_on, h_on) = build_cf_role_urls(
            true,
            "wss://relay.example.com/ws-relay",
            "super-secret",
            "0123456789abcdef",
            now,
            CF_RELAY_DEFAULT_CAP_KBPS,
        );
        let expected_exp = format!("&exp={}&cap=10240&sig=", now + 180);
        assert!(v_on.contains("&role=v") && v_on.contains(&expected_exp));
        assert!(h_on.contains("&role=h") && h_on.contains(&expected_exp));
        assert_ne!(v_on, h_on);
    }

    #[test]
    fn assist_only_rate_cap_enforces_1mbps_ceiling_and_ipv6_endpoint_resolution() {
        assert_eq!(ASSIST_ONLY_MAX_BPS, 125_000);
        let bucket = AtomicU64::new(0);
        let bytes = AtomicU64::new(0);
        // 200ms bucket cap for 1 Mbps = 25,000 bytes.
        assert!(RelaySession::check_bucket_200ms(&bucket, &bytes, 1_000, 12_500, ASSIST_ONLY_MAX_BPS));
        assert!(RelaySession::check_bucket_200ms(&bucket, &bytes, 1_050, 12_500, ASSIST_ONLY_MAX_BPS));
        assert!(!RelaySession::check_bucket_200ms(&bucket, &bytes, 1_100, 1, ASSIST_ONLY_MAX_BPS));
        // Next 200ms window refills cleanly.
        assert!(RelaySession::check_bucket_200ms(&bucket, &bytes, 1_200, 1_000, ASSIST_ONLY_MAX_BPS));

        assert_eq!(resolve_public_ipv6_endpoint(None, None, Some(3478)), "");
        assert_eq!(
            resolve_public_ipv6_endpoint(Some("2408:4000::1"), None, Some(3478)),
            "[2408:4000::1]:3478"
        );
        assert_eq!(
            resolve_public_ipv6_endpoint(Some("[2408:4000::1]:3480"), None, Some(3478)),
            "[2408:4000::1]:3480"
        );
        assert_eq!(
            resolve_public_ipv6_endpoint(None, Some("2408:4000::2"), Some(4433)),
            "[2408:4000::2]:4433"
        );
    }

    #[test]
    fn telemetry_replay_does_not_multiply_attempts_or_overwrite_a_newer_path() {
        let store = ConnectTelemetryStore::new(None);
        let mut ev = qlink_net::diag::ConnectTelemetryReport {
            attempt_id: "a".repeat(32), event_seq: 1, authorized: true, cellular: true,
            initial_route: "cf_ws".into(), final_route: "cf_ws".into(), success: true,
            ..Default::default()
        };
        store.record(ev.clone()).unwrap();
        let initial = ev.clone();
        ev.promoted_to_p2p = true;
        ev.final_route = "ipv6".into();
        ev.event_seq = 3;
        ev.stable_direct_30s = Some(true);
        for _ in 0..3 { store.record(ev.clone()).unwrap(); }
        store.record(initial).unwrap();
        store.record(Default::default()).unwrap();
        store.record(qlink_net::diag::ConnectTelemetryReport {
            attempt_id: "b".repeat(32), fail_reason: Some("timeout".into()), ..Default::default()
        }).unwrap();
        let summary = store.summarize();
        assert_eq!(summary["unique_attempts"], 2);
        assert_eq!(summary["legacy_event_samples"], 1);
        assert_eq!(summary["promoted_to_p2p_count"], 1);
        assert_eq!(summary["cellular_stable_direct_30s"], 1);
        assert_eq!(summary["success_rate_pct"], 50.0);
    }
    #[test]
    fn telemetry_restarts_and_ignores_replays_outside_visible_window() {
        let dir = std::env::temp_dir().join(format!("qlink-hub-telemetry-{}", rand::random::<u64>()));
        std::fs::create_dir(&dir).unwrap();
        let data_file = dir.join("users.json");
        let sample = qlink_net::diag::ConnectTelemetryReport {
            attempt_id: "a".repeat(32), event_seq: 3, success: true, ..Default::default()
        };
        let store = ConnectTelemetryStore::new(Some(&data_file));
        store.record(sample.clone()).unwrap();
        let summary = store.summarize();
        assert_eq!(summary["unique_attempts"], 1);
        assert_eq!(summary["success_rate_pct"], 0.0);
        assert_eq!(summary["fail_reasons"]["auth_incomplete"], 1);

        for number in 0..TELEMETRY_RING_CAP {
            store.record(qlink_net::diag::ConnectTelemetryReport {
                attempt_id: format!("{number:032x}"), event_seq: 3, ..Default::default()
            }).unwrap();
        }
        drop(store);
        let store = ConnectTelemetryStore::new(Some(&data_file));
        let log = ConnectTelemetryStore::log_path(&dir, now_unix_ms() / 86_400_000);
        let len = std::fs::metadata(&log).unwrap().len();
        store.record(sample).unwrap();
        assert_eq!(std::fs::metadata(&log).unwrap().len(), len);
        assert_eq!(store.summarize()["unique_attempts"], TELEMETRY_RING_CAP);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn telemetry_store_aggregates_p2p_cf_aliyun_ratios_and_percentiles() {
        let store = ConnectTelemetryStore::new(None);
        store.record(qlink_net::diag::ConnectTelemetryReport {
            platform: "windows".into(),
            local_nat: "Cone".into(),
            remote_nat: "Cone".into(),
            mode: "fast".into(),
            initial_route: "ipv4_p2p".into(),
            final_route: "ipv4_p2p".into(),
            total_ms: 210,
            success: true,
            ..Default::default()
        }).unwrap();
        store.record(qlink_net::diag::ConnectTelemetryReport {
            platform: "android".into(),
            local_nat: "Symmetric".into(),
            remote_nat: "Cone".into(),
            mode: "fast".into(),
            initial_route: "cf_ws".into(),
            final_route: "ipv4_p2p".into(),
            promoted_to_p2p: true,
            total_ms: 680,
            success: true,
            ..Default::default()
        }).unwrap();
        store.record(qlink_net::diag::ConnectTelemetryReport {
            platform: "windows".into(),
            local_nat: "Symmetric".into(),
            remote_nat: "Symmetric".into(),
            mode: "safe_plan1".into(),
            initial_route: "aliyun_udp".into(),
            final_route: "aliyun_udp".into(),
            cf_fallback_to_aliyun: true,
            total_ms: 1450,
            success: true,
            ..Default::default()
        }).unwrap();
        let s = store.summarize();
        assert_eq!(s["window_samples"], 3);
        assert_eq!(s["success_rate_pct"], 100.0);
        assert_eq!(s["promoted_to_p2p_count"], 1);
        assert_eq!(s["cf_fallback_to_aliyun_count"], 1);
        assert_eq!(s["connect_ms_p50"], 680);
        assert_eq!(s["by_final_route"]["ipv4_p2p"], 2);
        assert_eq!(s["by_final_route"]["aliyun_udp"], 1);
    }

    #[test]
    fn telemetry_legacy_flood_does_not_evict_v2_attempts_and_inflight_promotion_is_not_short() {
        let store = ConnectTelemetryStore::new(None);
        store.record(qlink_net::diag::ConnectTelemetryReport {
            attempt_id: "c".repeat(32),
            event_seq: 3,
            is_final: Some(false),
            authorized: true,
            success: true,
            mode: "fast".into(),
            initial_route: "cf_ws".into(),
            final_route: "ipv4_p2p".into(),
            promoted_to_p2p: true,
            ..Default::default()
        }).unwrap();
        for _ in 0..(TELEMETRY_RING_CAP + 50) {
            store.record(qlink_net::diag::ConnectTelemetryReport {
                platform: "windows".into(),
                final_route: "ipv4_p2p".into(),
                success: true,
                ..Default::default()
            }).unwrap();
        }
        let s = store.summarize();
        assert_eq!(s["unique_attempts"], 1);
        assert_eq!(s["legacy_event_samples"], TELEMETRY_RING_CAP);
        assert_eq!(s["short_authorized_sessions"], 0);
        assert_eq!(s["promoted_to_p2p_count"], 1);
    }

    #[test]
    fn etag_matches_handles_strong_weak_gzip_and_lists() {
        let etag = "\"0123456789abcdef0123456789abcdef\"";
        assert!(etag_matches(etag, etag));
        assert!(etag_matches("W/\"0123456789abcdef0123456789abcdef\"", etag));
        assert!(etag_matches("\"other\", W/\"0123456789abcdef0123456789abcdef\"", etag));
        assert!(etag_matches("*", etag));
        assert!(!etag_matches("\"different\"", etag));
    }

    #[test]
    fn lite_devices_and_assets_hash_stay_stable_across_heartbeats() {
        let store = AccountStore::open(None).unwrap();
        let (_tok, user) = store.register("etagtest", "StrongPass123!", Some("Tester")).unwrap();
        let wp = "data:image/jpeg;base64,/9j/4AAQSkZJRgABAQAAAQABAAD/";
        store
            .bind_device_full(
                &user.id,
                "QL-TEST-0001-0002-0003",
                "TestPC",
                "windows",
                None,
                Some(true),
                None,
                Some(wp),
                None,
                Some(vec![accounts::InstalledAppInfo {
                    name: "Code".into(),
                    target: "code.exe".into(),
                    icon: "data:image/png;base64,iVBORw0KGgo=".into(),
                }]),
            )
            .unwrap();

        let lite1 = store.devices_for_account_lite(&user.id);
        assert_eq!(lite1.len(), 1);
        assert!(lite1[0].0.wallpaper_b64.is_empty());
        assert!(lite1[0].0.installed_apps[0].icon.is_empty());
        let hash1 = lite1[0].1.clone();
        assert_eq!(hash1.len(), 16);
        let seen1 = lite1[0].0.last_seen_ms;

        // Heartbeat must not churn last_seen_ms or assets_hash
        store.heartbeat_device(&user.id, "QL-TEST-0001-0002-0003", None).unwrap();
        let lite2 = store.devices_for_account_lite(&user.id);
        assert_eq!(lite2[0].1, hash1);
        assert_eq!(lite2[0].0.last_seen_ms, seen1);

        // Dedicated assets endpoint payload returns full wallpaper & icons
        let assets = store.device_assets_for_account(&user.id, "QL-TEST-0001-0002-0003").unwrap();
        assert_eq!(assets.assets_hash, hash1);
        assert_eq!(assets.wallpaper_b64, wp);
        assert_eq!(assets.installed_apps[0].icon, "data:image/png;base64,iVBORw0KGgo=");
    }
}

#[cfg(test)]
mod relay_c4_tests {
    use super::*;
    use std::sync::atomic::AtomicBool;

    #[test]
    fn sharded_relay_map_concurrent_resolve_and_cleanup_zero_deadlock() {
        let map = Arc::new(ShardedRelayMap::new());
        let mut tokens = Vec::with_capacity(64);
        for i in 0u8..64 {
            let mut tok = [i; 16];
            tok[0] = i;
            map.insert(tok, RelaySession::new(100));
            tokens.push(tok);
        }

        let stop = Arc::new(AtomicBool::new(false));
        let mut handles = Vec::new();

        // Forwarder & roaming threads: get Arc<RelaySession> (releasing shard lock), then resolve_peer_fast.
        for tid in 0..4u16 {
            let m = map.clone();
            let toks = tokens.clone();
            let s = stop.clone();
            handles.push(std::thread::spawn(move || {
                let p_a: SocketAddr = format!("198.51.100.{}:{}", tid + 1, 30000 + tid)
                    .parse()
                    .unwrap();
                let p_b: SocketAddr = format!("[2001:db8::{}]:{}", tid + 1, 40000 + tid)
                    .parse()
                    .unwrap();
                for iter in 0u64..1500 {
                    if s.load(Ordering::Relaxed) {
                        break;
                    }
                    let tok = &toks[(iter as usize) % toks.len()];
                    if let Some(sess) = m.get(tok) {
                        let now = 200 + iter;
                        let is_reg = iter % 17 == 0;
                        let _ = sess.resolve_peer_fast(p_a, now, is_reg);
                        let _ = sess.resolve_peer_fast(p_b, now, is_reg);
                        let _ = sess.record_and_check_rate(now, 128, 1_000_000);
                    }
                }
            }));
        }

        // Cleanup & churn thread: holds shard write locks while iterating retain_live.
        {
            let m = map.clone();
            let s = stop.clone();
            handles.push(std::thread::spawn(move || {
                for iter in 0u64..200 {
                    if s.load(Ordering::Relaxed) {
                        break;
                    }
                    let mut dyn_tok = [0xAAu8; 16];
                    dyn_tok[0] = (iter % 64) as u8;
                    dyn_tok[1] = (iter >> 6) as u8;
                    m.insert(dyn_tok, RelaySession::new(200 + iter));
                    m.retain_live(200 + iter, 50, 100);
                    std::thread::yield_now();
                }
            }));
        }

        for h in handles {
            h.join().expect("worker thread must complete without deadlock or panic");
        }
        stop.store(true, Ordering::Relaxed);
    }

    #[tokio::test]
    async fn bind_tuned_udp_sockets_supports_ephemeral_port_zero_for_multi_workers() {
        let socks = bind_tuned_udp_sockets("127.0.0.1:0".parse().unwrap(), 4, 1024 * 1024)
            .expect("binding ephemeral :0 sockets must succeed without EADDRINUSE");
        #[cfg(unix)]
        {
            assert_eq!(socks.len(), 4);
            let port0 = socks[0].local_addr().unwrap().port();
            assert_ne!(port0, 0);
            for s in &socks[1..] {
                assert_eq!(s.local_addr().unwrap().port(), port0);
            }
        }
        #[cfg(not(unix))]
        {
            assert_eq!(socks.len(), 1);
            assert_ne!(socks[0].local_addr().unwrap().port(), 0);
        }
    }

    #[test]
    fn assist_bootstrap_enforces_byte_and_time_cap_and_kill_switch() {
        let sess = RelaySession::new(1_000);
        // Default window is 12s and default byte cap is 128 KiB.
        assert!(sess.record_and_check_bootstrap(1_500, 16 * 1024));
        assert!(sess.record_and_check_bootstrap(2_000, 112 * 1024));
        // Exceeding 128 KiB cap must hard-drop immediately!
        assert!(!sess.record_and_check_bootstrap(2_100, 1));

        // Bootstrap starting 5s after session creation still receives the full 12s window
        // (15_000..=27_000) and enforces the 128 KiB byte cap.
        let sess2 = RelaySession::new(10_000);
        assert!(sess2.record_and_check_bootstrap(15_000, 64 * 1024));
        assert!(sess2.record_and_check_bootstrap(26_999, 64 * 1024));
        // Exceeding 128 KiB cap within window must hard-drop!
        assert!(!sess2.record_and_check_bootstrap(26_999, 1));
        // Exceeding 12s window from bootstrap start must hard-drop!
        let sess3 = RelaySession::new(10_000);
        assert!(sess3.record_and_check_bootstrap(15_000, 1_024));
        assert!(sess3.record_and_check_bootstrap(26_999, 1_024));
        assert!(!sess3.record_and_check_bootstrap(27_001, 1_024));

        // Hard 60s age ceiling from `created_at_ms` must still reject stale sessions.
        let sess4 = RelaySession::new(10_000);
        assert!(!sess4.record_and_check_bootstrap(70_001, 1_024));
    }

    #[tokio::test]
    async fn cf_relay_policy_server_enforcement_and_distinct_role_grants() {
        use qlink_net::identity::DeviceIdentity;
        use qlink_net::signaling::{connect_signaling, SignalClientEvent};
        use qlink_proto::signaling::{ConnectRequest, RegisterHost};
        use tokio::io::{AsyncReadExt, AsyncWriteExt};

        struct RestoreEnv(&'static str, Option<String>);
        impl RestoreEnv {
            fn set(k: &'static str, v: &str) -> Self {
                let prev = std::env::var(k).ok();
                std::env::set_var(k, v);
                Self(k, prev)
            }
        }
        impl Drop for RestoreEnv {
            fn drop(&mut self) {
                match &self.1 {
                    Some(v) => std::env::set_var(self.0, v),
                    None => std::env::remove_var(self.0),
                }
            }
        }

        let _g_url = RestoreEnv::set("QLINK_CF_RELAY_WS_URL", "wss://cf-test.example.com/ws-relay");
        let _g_sec = RestoreEnv::set("QLINK_CF_RELAY_HMAC_SECRET", "unit-test-hmac-secret-v2");
        let _g_bgp = RestoreEnv::set("QLINK_ENABLE_BGP_ASSIST", "0");

        let data_path = std::env::temp_dir().join(format!(
            "qlink-cf-enforcement-test-{}-{}.json",
            std::process::id(),
            now_unix_ms()
        ));
        let pre_store = AccountStore::open(Some(data_path.clone())).unwrap();
        assert!(!pre_store.allow_pure_relay());
        assert!(!pre_store.allow_cf_relay());
        drop(pre_store);

        let mut sec = SecurityConfig::default();
        sec.require_signature = false;
        sec.max_ws_per_ip = 32;

        // Phase A: allow_cf_relay == false -> relay_tls_addr MUST be suppressed even though CF URL+secret are configured.
        let (bound_off, hub_off) = start_hub_with_security(
            HubArgs {
                ws_bind: "127.0.0.1:0".parse().unwrap(),
                stun_bind: "127.0.0.1:0".parse().unwrap(),
                relay_bind: "127.0.0.1:0".parse().unwrap(),
                public_host: "127.0.0.1".into(),
                relay_max_mbps: 100,
            },
            Some(data_path.clone()),
            sec.clone(),
        )
        .await
        .unwrap();

        let mut tcp = tokio::net::TcpStream::connect(bound_off.ws_addr).await.unwrap();
        tcp.write_all(b"GET /health HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n\r\n")
            .await
            .unwrap();
        let mut raw = Vec::new();
        tcp.read_to_end(&mut raw).await.unwrap();
        let text = String::from_utf8_lossy(&raw);
        let health: serde_json::Value =
            serde_json::from_str(text.split("\r\n\r\n").nth(1).unwrap()).unwrap();
        assert_eq!(health["allow_pure_relay"], false);
        assert_eq!(health["allow_cf_relay"], false);
        assert!(health.get("stun_ipv6").is_some());
        assert!(health.get("relay_udp_ipv6").is_some());

        let ws_url_off = format!("ws://{}/ws", bound_off.ws_addr);
        let host_id = DeviceIdentity::generate();
        let viewer_id = DeviceIdentity::generate();
        let (host_tx, mut host_rx) = connect_signaling(&ws_url_off).await.unwrap();
        let ts = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_secs();
        let host_sig = host_id.sign(format!("REGISTER:{}:{ts}", host_id.device_id).as_bytes());
        host_tx
            .send(SignalEnvelope::wrap(SignalBody::RegisterHost(RegisterHost {
                device_id: host_id.device_id.clone(),
                public_key: host_id.public_key_bytes().to_vec(),
                hostname: "H1".into(),
                os_name: "windows".into(),
                timestamp_unix: ts,
                signature: host_sig.to_vec(),
                protocol_version: qlink_proto::control::QLINK_PROTOCOL_VERSION_V3,
            })))
            .await
            .unwrap();
        while let Ok(Some(SignalClientEvent::Message(env))) =
            tokio::time::timeout(Duration::from_millis(500), host_rx.recv()).await
        {
            if matches!(env.body, Some(SignalBody::RegisterAck(ref a)) if a.ok) {
                break;
            }
        }
        let (viewer_tx, mut viewer_rx) = connect_signaling(&ws_url_off).await.unwrap();
        viewer_tx
            .send(SignalEnvelope::wrap(SignalBody::ConnectRequest(ConnectRequest {
                session_id: "0123456789abcdef".into(),
                target_device_id: host_id.device_id.clone(),
                viewer_device_id: viewer_id.device_id.clone(),
                viewer_public_key: viewer_id.public_key_bytes().to_vec(),
                candidates: vec![],
                force_relay: false,
                same_account: false,
                protocol_version: qlink_proto::control::QLINK_PROTOCOL_VERSION_V3,
                assist_code_hash: String::new(),
                probe_key: vec![0u8; 32],
                relay_assist: false,
                tools_only: false,
                ..Default::default()
            })))
            .await
            .unwrap();
        while let Ok(Some(SignalClientEvent::Message(env))) =
            tokio::time::timeout(Duration::from_millis(500), host_rx.recv()).await
        {
            if let Some(SignalBody::ConnectRequest(req)) = env.body {
                host_tx
                    .send(SignalEnvelope::wrap(SignalBody::ConnectResponse(ConnectResponse {
                        session_id: req.session_id,
                        accepted: true,
                        error: String::new(),
                        host_public_key: host_id.public_key_bytes().to_vec(),
                        candidates: vec![],
                        relay_grant: None,
                    })))
                    .await
                    .unwrap();
                break;
            }
        }
        let viewer_resp_off = loop {
            if let Ok(Some(SignalClientEvent::Message(env))) =
                tokio::time::timeout(Duration::from_secs(2), viewer_rx.recv()).await
            {
                if let Some(SignalBody::ConnectResponse(r)) = env.body {
                    break r;
                }
            }
        };
        assert!(
            viewer_resp_off
                .relay_grant
                .as_ref()
                .map_or(true, |g| g.relay_tls_addr.is_empty()),
            "relay_tls_addr must be empty when allow_cf_relay == false"
        );
        hub_off.abort();

        // Phase B: enable allow_cf_relay (with allow_pure_relay == false and bgp_assist == false).
        // ConnectResponse MUST still deliver grants (`grant_active` fix) with distinct role=v vs role=h URLs!
        let store_on = AccountStore::open(Some(data_path.clone())).unwrap();
        store_on.set_relay_policy(Some(false), Some(true)).unwrap();
        drop(store_on);

        let (bound_on, hub_on) = start_hub_with_security(
            HubArgs {
                ws_bind: "127.0.0.1:0".parse().unwrap(),
                stun_bind: "127.0.0.1:0".parse().unwrap(),
                relay_bind: "127.0.0.1:0".parse().unwrap(),
                public_host: "127.0.0.1".into(),
                relay_max_mbps: 100,
            },
            Some(data_path.clone()),
            sec,
        )
        .await
        .unwrap();

        let ws_url_on = format!("ws://{}/ws", bound_on.ws_addr);
        let (host_tx2, mut host_rx2) = connect_signaling(&ws_url_on).await.unwrap();
        let ts2 = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_secs();
        let host_sig2 = host_id.sign(format!("REGISTER:{}:{ts2}", host_id.device_id).as_bytes());
        host_tx2
            .send(SignalEnvelope::wrap(SignalBody::RegisterHost(RegisterHost {
                device_id: host_id.device_id.clone(),
                public_key: host_id.public_key_bytes().to_vec(),
                hostname: "H1".into(),
                os_name: "windows".into(),
                timestamp_unix: ts2,
                signature: host_sig2.to_vec(),
                protocol_version: qlink_proto::control::QLINK_PROTOCOL_VERSION_V3,
            })))
            .await
            .unwrap();
        while let Ok(Some(SignalClientEvent::Message(env))) =
            tokio::time::timeout(Duration::from_millis(500), host_rx2.recv()).await
        {
            if matches!(env.body, Some(SignalBody::RegisterAck(ref a)) if a.ok) {
                break;
            }
        }
        let (viewer_tx2, mut viewer_rx2) = connect_signaling(&ws_url_on).await.unwrap();
        let before_req = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_secs();
        viewer_tx2
            .send(SignalEnvelope::wrap(SignalBody::ConnectRequest(ConnectRequest {
                session_id: "fedcba9876543210".into(),
                target_device_id: host_id.device_id.clone(),
                viewer_device_id: viewer_id.device_id.clone(),
                viewer_public_key: viewer_id.public_key_bytes().to_vec(),
                candidates: vec![],
                force_relay: false,
                same_account: false,
                protocol_version: qlink_proto::control::QLINK_PROTOCOL_VERSION_V3,
                assist_code_hash: String::new(),
                probe_key: vec![0u8; 32],
                relay_assist: false,
                tools_only: false,
                ..Default::default()
            })))
            .await
            .unwrap();
        while let Ok(Some(SignalClientEvent::Message(env))) =
            tokio::time::timeout(Duration::from_millis(500), host_rx2.recv()).await
        {
            if let Some(SignalBody::ConnectRequest(req)) = env.body {
                host_tx2
                    .send(SignalEnvelope::wrap(SignalBody::ConnectResponse(ConnectResponse {
                        session_id: req.session_id,
                        accepted: true,
                        error: String::new(),
                        host_public_key: host_id.public_key_bytes().to_vec(),
                        candidates: vec![],
                        relay_grant: None,
                    })))
                    .await
                    .unwrap();
                break;
            }
        }
        let host_grant = loop {
            if let Ok(Some(SignalClientEvent::Message(env))) =
                tokio::time::timeout(Duration::from_secs(2), host_rx2.recv()).await
            {
                if let Some(SignalBody::ConnectResponse(r)) = env.body {
                    break r.relay_grant.expect("host must receive CF grant when allow_cf_relay=true");
                }
            }
        };
        let viewer_grant = loop {
            if let Ok(Some(SignalClientEvent::Message(env))) =
                tokio::time::timeout(Duration::from_secs(2), viewer_rx2.recv()).await
            {
                if let Some(SignalBody::ConnectResponse(r)) = env.body {
                    break r.relay_grant.expect("viewer must receive CF grant when allow_cf_relay=true");
                }
            }
        };
        assert!(host_grant.relay_tls_addr.contains("&role=h&exp="));
        assert!(viewer_grant.relay_tls_addr.contains("&role=v&exp="));
        assert_ne!(host_grant.relay_tls_addr, viewer_grant.relay_tls_addr);
        // Verify exp is ~now + 180s
        let exp_str = viewer_grant
            .relay_tls_addr
            .split("&exp=")
            .nth(1)
            .unwrap()
            .split('&')
            .next()
            .unwrap();
        let exp_val: u64 = exp_str.parse().unwrap();
        assert!(exp_val >= before_req + 180 && exp_val <= before_req + 185);
        assert!(viewer_grant.assist_only);

        hub_on.abort();
        let _ = std::fs::remove_file(&data_path);
    }

    #[tokio::test]
    async fn mobile_file_transfer_http_relay_returns_410_gone() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let (bound, hub) = start_hub(HubArgs {
            ws_bind: "127.0.0.1:0".parse().unwrap(),
            stun_bind: "127.0.0.1:0".parse().unwrap(),
            relay_bind: "127.0.0.1:0".parse().unwrap(),
            public_host: "127.0.0.1".into(),
            relay_max_mbps: 100,
        })
        .await
        .unwrap();

        for (method, path) in [
            ("GET", "/api/mobile-files/transfer/test-transfer-123"),
            ("POST", "/api/mobile-files/transfer/test-transfer-123"),
            ("PUT", "/api/mobile-files/transfer/test-transfer-123"),
            ("GET", "/api/mobile-files/download"),
            ("POST", "/api/mobile-files/upload"),
            ("PUT", "/api/mobile-files/upload"),
        ] {
            let mut tcp = tokio::net::TcpStream::connect(bound.ws_addr).await.unwrap();
            let req = format!(
                "{method} {path} HTTP/1.1\r\nHost: 127.0.0.1\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
            );
            tcp.write_all(req.as_bytes()).await.unwrap();
            let mut raw = Vec::new();
            tcp.read_to_end(&mut raw).await.unwrap();
            let text = String::from_utf8_lossy(&raw);
            assert!(
                text.starts_with("HTTP/1.1 410 "),
                "{method} {path} must return 410 Gone, got: {text}"
            );
            let body = text.split("\r\n\r\n").nth(1).unwrap_or("");
            let json: serde_json::Value = serde_json::from_str(body).unwrap();
            assert_eq!(json["error"], "mobile_file_http_relay_disabled");
            assert_eq!(
                json["detail"],
                "手机互传已升级为纯 P2P QUIC 直连，不再经过阿里云服务器转发"
            );
        }

        hub.abort();
    }
}
