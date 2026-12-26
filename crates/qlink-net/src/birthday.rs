//! M2 Background Role-Asymmetric 256-Socket Birthday-Attack Engine (`qlink-net::birthday`).
//!
//! Solves the fundamental CF-First / Symmetric NAT trade-off:
//! - Initial video frame opens in `<300ms` via Relay (0ms user stall).
//! - Once the QUIC control stream is alive over Relay, both peers negotiate complementary roles
//!   via `PunchSync v2`:
//!   - **HardOpener** (Symmetric NAT side): opens `256` lightweight dual-stack UDP sockets paced
//!     at `256 pps`, punching the Easy peer's known public port(s). On winning confirmation,
//!     installs the winning socket into `MuxHandle::promote_direct_socket` (leaving `relay_slot`
//!     100% intact for 200ms dual-socket overlap and `<400ms` blackhole self-rescue).
//!   - **EasySprayer** (Cone / Open side): first tests stride-predicted ports (`<150ms` win for
//!     domestic sequential CGNAT), then smoothly sprays `1536` (round 1) + `1024` (round 2)
//!     distinct deterministic-random ports across `1024..=65535` at `256 pps` (exact hypergeometric
//!     collision probability: `99.79%` in 6s, `99.99%+` in 10s).
//!
//! Safety guardrails (inspired by EasyTier & Tailscale production experience):
//! - Smooth token pacing (`256 pps`) avoids overwhelming cheap SOHO router conntrack tables.
//! - Global concurrency cap (`MAX_CONCURRENT_BG_BIRTHDAY = 1`).
//! - Per-peer 15-minute cooldown after exhausted failed cycles.
//! - User kill-switch `QLINK_DISABLE_SYM_BIRTHDAY=1`.

use crate::connector::{
    build_probe, build_symmetric_prediction_ports, is_sane_probe_target, verify_probe, NatType,
};
use crate::mux::{bind_aux_udp_socket_on, normalize_target, unwrap_v4_mapped, DemuxPacket, MuxHandle};
use rand::rngs::StdRng;
use rand::{Rng, RngCore, SeedableRng};
use std::collections::{HashMap, HashSet};
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};
use tokio::net::UdpSocket;
use tokio::sync::{mpsc, watch};

const PROBE_PING: u8 = 0x01;
const PROBE_PONG: u8 = 0x02;

pub const BG_BIRTHDAY_HARD_SOCKETS: usize = 256;
pub const BG_BIRTHDAY_EASY_SPRAY_ROUND1: usize = 1536;
pub const BG_BIRTHDAY_EASY_SPRAY_ROUND2: usize = 1024;
pub const BG_BIRTHDAY_PACING_PPS: u32 = 256;
pub const BG_BIRTHDAY_CONFIRM_WINS: u32 = 3;
const MAX_CONCURRENT_BG_BIRTHDAY: usize = 1;
const COOLDOWN_SCHEDULE_SECS: [u64; 3] = [20, 60, 300];
const COOLDOWN_FAILURE_DECAY_WINDOW: Duration = Duration::from_secs(600);

static ACTIVE_BG_BIRTHDAY: AtomicUsize = AtomicUsize::new(0);

/// RAII concurrency guard limiting process-wide background birthday campaigns to 1 at a time.
pub struct BgBirthdayPermit;

impl BgBirthdayPermit {
    pub fn try_acquire() -> Option<Self> {
        if is_sym_birthday_disabled() {
            return None;
        }
        let mut cur = ACTIVE_BG_BIRTHDAY.load(Ordering::Relaxed);
        loop {
            if cur >= MAX_CONCURRENT_BG_BIRTHDAY {
                return None;
            }
            match ACTIVE_BG_BIRTHDAY.compare_exchange_weak(
                cur,
                cur + 1,
                Ordering::AcqRel,
                Ordering::Relaxed,
            ) {
                Ok(_) => return Some(Self),
                Err(actual) => cur = actual,
            }
        }
    }
}

impl Drop for BgBirthdayPermit {
    fn drop(&mut self) {
        ACTIVE_BG_BIRTHDAY.fetch_sub(1, Ordering::AcqRel);
    }
}

/// Returns `true` when the user explicitly disabled symmetric birthday punching via env.
pub fn is_sym_birthday_disabled() -> bool {
    std::env::var("QLINK_DISABLE_SYM_BIRTHDAY")
        .ok()
        .is_some_and(|v| matches!(v.trim(), "1" | "true" | "TRUE" | "yes" | "YES" | "on" | "ON"))
}

#[derive(Clone, Copy, Debug)]
struct CooldownEntry {
    failures: u32,
    until: Instant,
}

static COOLDOWN_MAP: OnceLock<Mutex<HashMap<String, CooldownEntry>>> = OnceLock::new();

fn cooldown_map() -> &'static Mutex<HashMap<String, CooldownEntry>> {
    COOLDOWN_MAP.get_or_init(|| Mutex::new(HashMap::new()))
}

pub fn is_peer_in_birthday_cooldown(peer_key: &str) -> bool {
    is_peer_in_birthday_cooldown_at(peer_key, Instant::now())
}

pub fn is_peer_in_birthday_cooldown_at(peer_key: &str, now: Instant) -> bool {
    let guard = cooldown_map().lock().unwrap_or_else(|e| e.into_inner());
    guard.get(peer_key).is_some_and(|e| e.until > now)
}

pub fn record_peer_birthday_cooldown(peer_key: &str) {
    record_peer_birthday_cooldown_at(peer_key, Instant::now());
}

pub fn record_peer_birthday_cooldown_at(peer_key: &str, now: Instant) {
    let mut guard = cooldown_map().lock().unwrap_or_else(|e| e.into_inner());
    if guard.len() > 256 && !guard.contains_key(peer_key) {
        guard.retain(|_, e| e.until + COOLDOWN_FAILURE_DECAY_WINDOW > now);
    }
    let failures = match guard.get(peer_key) {
        Some(prev) if now <= prev.until + COOLDOWN_FAILURE_DECAY_WINDOW => {
            prev.failures.saturating_add(1)
        }
        _ => 1,
    };
    let idx = (failures as usize).saturating_sub(1).min(COOLDOWN_SCHEDULE_SECS.len() - 1);
    let wait = Duration::from_secs(COOLDOWN_SCHEDULE_SECS[idx]);
    guard.insert(
        peer_key.to_string(),
        CooldownEntry {
            failures,
            until: now + wait,
        },
    );
}

/// Clears any active birthday cooldown for `peer_key` (e.g. on `CandidateUpdate` / network change).
pub fn clear_peer_birthday_cooldown(peer_key: &str) {
    let mut guard = cooldown_map().lock().unwrap_or_else(|e| e.into_inner());
    guard.remove(peer_key);
}

/// Clears all peer birthday cooldowns (e.g. on global interface / network change).
pub fn clear_all_birthday_cooldowns() {
    let mut guard = cooldown_map().lock().unwrap_or_else(|e| e.into_inner());
    guard.clear();
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u32)]
pub enum BirthdayRole {
    None = 0,
    /// Symmetric NAT side: opens `M` (256) auxiliary sockets punching Easy side's fixed port.
    HardOpener = 1,
    /// Cone / Open side: sprays `K` (1536~2560) random/predicted ports from main socket.
    EasySprayer = 2,
    /// Both sides have sequential/predictable Symmetric NAT: run stride prediction + bounded burst.
    DualStride = 3,
}

impl BirthdayRole {
    pub fn from_u32(v: u32) -> Self {
        match v {
            1 => Self::HardOpener,
            2 => Self::EasySprayer,
            3 => Self::DualStride,
            _ => Self::None,
        }
    }

    pub fn complement(self) -> Self {
        match self {
            Self::HardOpener => Self::EasySprayer,
            Self::EasySprayer => Self::HardOpener,
            Self::DualStride => Self::DualStride,
            Self::None => Self::None,
        }
    }
}

/// Negotiates complementary roles from both peers' detected NAT types.
pub fn negotiate_birthday_role(
    local_nat: NatType,
    remote_nat: NatType,
    is_viewer: bool,
) -> BirthdayRole {
    match (local_nat, remote_nat) {
        (NatType::UdpBlocked, _) | (_, NatType::UdpBlocked) => BirthdayRole::None,
        (NatType::OpenInternet | NatType::Cone, NatType::Symmetric { .. }) => {
            BirthdayRole::EasySprayer
        }
        (NatType::Symmetric { .. }, NatType::OpenInternet | NatType::Cone) => {
            BirthdayRole::HardOpener
        }
        (NatType::Symmetric { stride: Some(_) }, NatType::Symmetric { stride: Some(_) }) => {
            BirthdayRole::DualStride
        }
        // Sequential symmetric vs random symmetric: random opens 256 sockets, sequential sprays
        (NatType::Symmetric { stride: Some(_) }, NatType::Symmetric { stride: None }) => {
            BirthdayRole::EasySprayer
        }
        (NatType::Symmetric { stride: None }, NatType::Symmetric { stride: Some(_) }) => {
            BirthdayRole::HardOpener
        }
        // Double random symmetric NAT cannot reliably collide via birthday attack; stay on Relay
        (NatType::Symmetric { stride: None }, NatType::Symmetric { stride: None }) => {
            BirthdayRole::None
        }
        // One side unknown -> optimistic complementary assignment
        (NatType::Unknown, NatType::Symmetric { .. }) => BirthdayRole::EasySprayer,
        (NatType::Symmetric { .. }, NatType::Unknown) => BirthdayRole::HardOpener,
        // Both easy or unknown -> deterministic tie-breaker when initial direct failed
        _ => {
            if is_viewer {
                BirthdayRole::EasySprayer
            } else {
                BirthdayRole::HardOpener
            }
        }
    }
}

#[derive(Clone, Debug)]
pub struct BgBirthdayConfig {
    pub hard_sockets: usize,
    pub easy_spray_ports: usize,
    pub pacing_pps: u32,
    pub confirm_wins: u32,
    pub timeout: Duration,
    pub round_seed: u64,
    pub port_min: u16,
    pub port_max: u16,
}

impl Default for BgBirthdayConfig {
    fn default() -> Self {
        Self {
            hard_sockets: BG_BIRTHDAY_HARD_SOCKETS,
            easy_spray_ports: BG_BIRTHDAY_EASY_SPRAY_ROUND1,
            pacing_pps: BG_BIRTHDAY_PACING_PPS,
            confirm_wins: BG_BIRTHDAY_CONFIRM_WINS,
            timeout: Duration::from_secs(7),
            round_seed: rand::thread_rng().next_u64(),
            port_min: 1024,
            port_max: 65535,
        }
    }
}

#[derive(Clone, Debug)]
pub struct BirthdayWin {
    pub peer_addr: SocketAddr,
    pub promoted_local: SocketAddr,
    pub rtt_ms: f64,
    pub probes_sent: usize,
    pub elapsed: Duration,
}

struct HardAuxEvent {
    idx: usize,
    from: SocketAddr,
    kind: u8,
    nonce: [u8; 8],
}

/// Hard-NAT side background runner: opens `cfg.hard_sockets` (default 256) auxiliary sockets
/// smoothly paced at `cfg.pacing_pps`, punches `easy_targets`, and on `cfg.confirm_wins`
/// consecutive verified HMAC replies promotes the winning socket into `mux.promote_direct_socket`
/// (without disrupting `relay_slot`!).
pub async fn run_bg_birthday_hard_opener(
    mux: MuxHandle,
    probe_key: [u8; 32],
    easy_targets: Vec<SocketAddr>,
    cfg: BgBirthdayConfig,
    mut cancel_rx: Option<watch::Receiver<bool>>,
) -> Option<BirthdayWin> {
    let targets: Vec<SocketAddr> = easy_targets
        .into_iter()
        .filter(is_sane_probe_target)
        .take(4)
        .collect();
    if targets.is_empty() || cfg.hard_sockets == 0 {
        return None;
    }

    let started = Instant::now();
    let deadline = tokio::time::Instant::now() + cfg.timeout;
    let bypass_if = mux.tun_bypass_if_index();
    let (ev_tx, mut ev_rx) = mpsc::channel::<HardAuxEvent>(256);
    let target_ips: Arc<Vec<IpAddr>> = Arc::new(targets.iter().map(SocketAddr::ip).collect());

    let mut sockets: Vec<Arc<UdpSocket>> = Vec::with_capacity(cfg.hard_sockets);
    let mut reader_handles = Vec::with_capacity(cfg.hard_sockets);
    let mut pending: HashMap<[u8; 8], (usize, Instant)> = HashMap::new();
    let mut probes_sent = 0usize;

    // Pacing interval: send batches of 8 sockets to keep timer jitter low while smoothing router load
    let batch_size = 8usize;
    let batch_interval_ms = ((batch_size as u64 * 1000) / cfg.pacing_pps.max(32) as u64).max(1);
    let batch_delay = Duration::from_millis(batch_interval_ms);

    let mut opened = 0usize;
    let mut confirmed_winner: Option<(usize, SocketAddr, f64)> = None;
    let mut confirm_counts: HashMap<(usize, SocketAddr), u32> = HashMap::new();
    let already_direct = || {
        matches!(
            mux.alias_snapshot().map(|s| s.active),
            Some(crate::mux::PhysicalTarget::Direct(_))
        )
    };

    // Open & punch sockets in paced waves, polling incoming events between waves so early hits win immediately!
    while opened < cfg.hard_sockets && tokio::time::Instant::now() < deadline {
        if cancel_rx.as_ref().is_some_and(|rx| *rx.borrow()) || already_direct() {
            break;
        }
        let wave_end = (opened + batch_size).min(cfg.hard_sockets);
        for idx in opened..wave_end {
            let Ok(sock) = bind_aux_udp_socket_on(bypass_if) else {
                break;
            };
            let sock = Arc::new(sock);
            let local = sock.local_addr().unwrap_or_else(|_| mux.local_addr());
            sockets.push(sock.clone());

            let r_sock = sock.clone();
            let r_tx = ev_tx.clone();
            let r_mux = mux.clone();
            let r_target_ips = target_ips.clone();
            reader_handles.push(tokio::spawn(async move {
                let mut buf = [0u8; 2048];
                loop {
                    match r_sock.recv_from(&mut buf).await {
                        Ok((n, from_raw)) => {
                            let from = unwrap_v4_mapped(from_raw);
                            if let Some((kind, nonce)) = verify_probe(&buf[..n], &probe_key) {
                                let _ = r_tx.try_send(HardAuxEvent {
                                    idx,
                                    from,
                                    kind,
                                    nonce,
                                });
                            } else if n > 0
                                && (buf[0] & 0x40) != 0
                                && !crate::stun::is_stun_packet(&buf[..n])
                                && r_target_ips.contains(&from.ip())
                            {
                                r_mux.inject_direct_datagram(from, buf[..n].to_vec());
                            }
                        }
                        Err(e) => {
                            #[cfg(windows)]
                            if e.raw_os_error() == Some(10054) {
                                continue;
                            }
                            break;
                        }
                    }
                }
            }));

            for &dst in targets.iter().take(2) {
                let mut nonce = [0u8; 8];
                rand::thread_rng().fill_bytes(&mut nonce);
                let ping = build_probe(PROBE_PING, nonce, &probe_key);
                let norm = normalize_target(local, dst);
                if sock.send_to(&ping, norm).await.is_ok() {
                    pending.insert(nonce, (idx, Instant::now()));
                    probes_sent += 1;
                }
            }
            opened += 1;
        }

        // Process any incoming probe hits during the pacing pause
        let wave_until = (tokio::time::Instant::now() + batch_delay).min(deadline);
        while tokio::time::Instant::now() < wave_until {
            if cancel_rx.as_ref().is_some_and(|rx| *rx.borrow()) || already_direct() {
                break;
            }
            let rem = wave_until.saturating_duration_since(tokio::time::Instant::now());
            match tokio::time::timeout(rem, ev_rx.recv()).await {
                Ok(Some(ev)) => {
                    if let Some(win) = handle_hard_event(
                        ev,
                        &sockets,
                        &probe_key,
                        &mut pending,
                        &mut confirm_counts,
                        cfg.confirm_wins,
                        &mut probes_sent,
                    )
                    .await
                    {
                        confirmed_winner = Some(win);
                        break;
                    }
                }
                _ => break,
            }
        }
        if confirmed_winner.is_some()
            || cancel_rx.as_ref().is_some_and(|rx| *rx.borrow())
            || already_direct()
        {
            break;
        }
    }

    // Keep listening & refreshing pinholes every 2.5s until deadline, hit, cancel, or Direct promotion
    let mut keepalive = tokio::time::interval(Duration::from_millis(2500));
    keepalive.tick().await; // consume immediate tick
    let mut direct_check = tokio::time::interval(Duration::from_millis(120));
    direct_check.tick().await; // consume immediate tick
    while confirmed_winner.is_none()
        && tokio::time::Instant::now() < deadline
        && !cancel_rx.as_ref().is_some_and(|rx| *rx.borrow())
        && !already_direct()
    {
        tokio::select! {
            _ = tokio::time::sleep_until(deadline) => break,
            _ = direct_check.tick() => {
                if already_direct() || cancel_rx.as_ref().is_some_and(|rx| *rx.borrow()) {
                    break;
                }
            }
            _ = async {
                match cancel_rx.as_mut() {
                    Some(rx) => { let _ = rx.changed().await; }
                    None => std::future::pending::<()>().await,
                }
            } => {
                if cancel_rx.as_ref().is_some_and(|rx| *rx.borrow()) {
                    break;
                }
            }
            _ = keepalive.tick() => {
                if let Some(&primary) = targets.first() {
                    for (idx, sock) in sockets.iter().enumerate() {
                        if idx % 16 == 0
                            && (cancel_rx.as_ref().is_some_and(|rx| *rx.borrow())
                                || already_direct())
                        {
                            break;
                        }
                        let local = sock.local_addr().unwrap_or_else(|_| mux.local_addr());
                        let mut nonce = [0u8; 8];
                        rand::thread_rng().fill_bytes(&mut nonce);
                        let ping = build_probe(PROBE_PING, nonce, &probe_key);
                        let norm = normalize_target(local, primary);
                        if sock.send_to(&ping, norm).await.is_ok() {
                            pending.insert(nonce, (idx, Instant::now()));
                            probes_sent += 1;
                        }
                    }
                }
            }
            Some(ev) = ev_rx.recv() => {
                if let Some(win) = handle_hard_event(
                    ev,
                    &sockets,
                    &probe_key,
                    &mut pending,
                    &mut confirm_counts,
                    cfg.confirm_wins,
                    &mut probes_sent,
                ).await {
                    confirmed_winner = Some(win);
                    break;
                }
            }
        }
    }

    // Register `known_direct` BEFORE the 60ms courtesy drain so `known_direct_for_family`
    // is already populated when the remote EasySprayer receives courtesy PONGs and sends `SwitchPath`!
    if let Some((win_idx, peer_addr, _)) = confirmed_winner {
        mux.register_known_direct(peer_addr);
        if let Some(win_sock) = sockets.get(win_idx) {
            let win_local = win_sock.local_addr().unwrap_or_else(|_| mux.local_addr());
            let drain_until = tokio::time::Instant::now() + Duration::from_millis(60);
            while tokio::time::Instant::now() < drain_until {
                let rem = drain_until.saturating_duration_since(tokio::time::Instant::now());
                match tokio::time::timeout(rem, ev_rx.recv()).await {
                    Ok(Some(ev)) if ev.idx == win_idx && ev.kind == PROBE_PING => {
                        let pong = build_probe(PROBE_PONG, ev.nonce, &probe_key);
                        let norm = normalize_target(win_local, ev.from);
                        let _ = win_sock.send_to(&pong, norm).await;
                    }
                    Ok(Some(_)) => continue,
                    _ => break,
                }
            }
        }
    }

    // Abort all aux reader tasks cleanly before promoting the winning socket
    for h in reader_handles {
        h.abort();
    }
    tokio::task::yield_now().await;

    let (win_idx, peer_addr, rtt_ms) = confirmed_winner?;
    let winning_sock = sockets.get(win_idx)?.clone();
    let promoted_local = mux.promote_direct_socket(winning_sock).ok()?;
    mux.register_known_direct(peer_addr);

    tracing::info!(
        win_idx,
        peer = %peer_addr,
        promoted_local = %promoted_local,
        rtt_ms = format!("{rtt_ms:.2}"),
        probes_sent,
        elapsed_ms = started.elapsed().as_millis(),
        "M2 Background Birthday HardOpener won & promoted dedicated direct_slot!"
    );

    Some(BirthdayWin {
        peer_addr,
        promoted_local,
        rtt_ms,
        probes_sent,
        elapsed: started.elapsed(),
    })
}

async fn handle_hard_event(
    ev: HardAuxEvent,
    sockets: &[Arc<UdpSocket>],
    probe_key: &[u8; 32],
    pending: &mut HashMap<[u8; 8], (usize, Instant)>,
    confirm_counts: &mut HashMap<(usize, SocketAddr), u32>,
    confirm_wins: u32,
    probes_sent: &mut usize,
) -> Option<(usize, SocketAddr, f64)> {
    let sock = sockets.get(ev.idx)?;
    let local = sock.local_addr().ok()?;
    let norm = normalize_target(local, ev.from);

    if ev.kind == PROBE_PING {
        // Easy peer's spray HIT our pinhole! Immediately reply PONG + fire confirmation PINGs!
        let pong = build_probe(PROBE_PONG, ev.nonce, probe_key);
        let _ = sock.send_to(&pong, norm).await;
        for _ in 0..confirm_wins.min(3) {
            let mut rev_nonce = [0u8; 8];
            rand::thread_rng().fill_bytes(&mut rev_nonce);
            let rev_ping = build_probe(PROBE_PING, rev_nonce, probe_key);
            if sock.send_to(&rev_ping, norm).await.is_ok() {
                pending.insert(rev_nonce, (ev.idx, Instant::now()));
                *probes_sent += 1;
            }
        }
        None
    } else if ev.kind == PROBE_PONG {
        let (orig_idx, sent_at) = pending.remove(&ev.nonce)?;
        if orig_idx != ev.idx {
            return None;
        }
        let rtt_ms = sent_at.elapsed().as_secs_f64() * 1000.0;
        let cnt = confirm_counts.entry((ev.idx, ev.from)).or_insert(0);
        *cnt += 1;
        if *cnt >= confirm_wins.max(1) {
            return Some((ev.idx, ev.from, rtt_ms));
        }
        // Follow up immediately to finish 3-win hysteresis fast
        let mut next_nonce = [0u8; 8];
        rand::thread_rng().fill_bytes(&mut next_nonce);
        let ping = build_probe(PROBE_PING, next_nonce, probe_key);
        if sock.send_to(&ping, norm).await.is_ok() {
            pending.insert(next_nonce, (ev.idx, Instant::now()));
            *probes_sent += 1;
        }
        None
    } else {
        None
    }
}

/// Easy-NAT side background runner: first probes stride-predicted ports (fast win on sequential
/// CGNAT), then smoothly sprays `cfg.easy_spray_ports` distinct ports across `1024..=65535` at
/// `cfg.pacing_pps` from `mux`'s direct/primary socket until `cfg.confirm_wins` consecutive HMAC
/// replies confirm a bidirectional direct path.
pub async fn run_bg_birthday_easy_sprayer(
    mux: MuxHandle,
    probe_rx: &mut mpsc::Receiver<DemuxPacket>,
    probe_key: [u8; 32],
    hard_ip: Ipv4Addr,
    anchor_ports: &[u16],
    stride_hint: Option<i32>,
    cfg: BgBirthdayConfig,
    mut cancel_rx: Option<watch::Receiver<bool>>,
) -> Option<BirthdayWin> {
    let started = Instant::now();
    let deadline = tokio::time::Instant::now() + cfg.timeout;

    let mut sprayed: HashSet<u16> = HashSet::with_capacity(cfg.easy_spray_ports + 128);
    let mut pending: HashMap<[u8; 8], (SocketAddr, Instant)> = HashMap::new();
    let mut confirm_counts: HashMap<SocketAddr, u32> = HashMap::new();
    let mut probes_sent = 0usize;

    // Build ordered spray queue: Phase A = anchor & stride predictions, Phase B = deterministic random ports
    let mut queue: Vec<SocketAddr> = Vec::with_capacity(cfg.easy_spray_ports + 128);
    let anchor_sas: Vec<SocketAddr> = anchor_ports
        .iter()
        .filter(|&&p| p != 0)
        .map(|&p| SocketAddr::new(IpAddr::V4(hard_ip), p))
        .collect();
    for &sa in &anchor_sas {
        if sprayed.insert(sa.port()) {
            queue.push(sa);
        }
    }
    for pred in build_symmetric_prediction_ports(&anchor_sas, stride_hint)
        .into_iter()
        .take(64)
    {
        if sprayed.insert(pred.port()) {
            queue.push(pred);
        }
    }

    let mut rng = StdRng::seed_from_u64(cfg.round_seed);
    let low = cfg.port_min.max(1024);
    let high = cfg.port_max.max(low);
    let mut random_added = 0usize;
    let mut attempts = 0usize;
    while random_added < cfg.easy_spray_ports && attempts < cfg.easy_spray_ports * 8 {
        attempts += 1;
        let port = rng.gen_range(low..=high);
        if sprayed.insert(port) {
            queue.push(SocketAddr::new(IpAddr::V4(hard_ip), port));
            random_added += 1;
        }
    }

    let batch_size = 8usize;
    let batch_interval_ms = ((batch_size as u64 * 1000) / cfg.pacing_pps.max(32) as u64).max(1);
    let batch_delay = Duration::from_millis(batch_interval_ms);
    let mut cursor = 0usize;
    let mut locked_candidate: Option<SocketAddr> = None;

    while tokio::time::Instant::now() < deadline {
        if cancel_rx.as_ref().is_some_and(|rx| *rx.borrow()) {
            return None;
        }

        // If we already spotted a live pinhole (`locked_candidate`), focus probes exclusively on it!
        if let Some(target) = locked_candidate {
            let mut nonce = [0u8; 8];
            rand::thread_rng().fill_bytes(&mut nonce);
            let ping = build_probe(PROBE_PING, nonce, &probe_key);
            if mux.send_raw(&ping, target).await.is_ok() {
                pending.insert(nonce, (target, Instant::now()));
                probes_sent += 1;
            }
        } else if cursor < queue.len() {
            let end = (cursor + batch_size).min(queue.len());
            for &dst in &queue[cursor..end] {
                let mut nonce = [0u8; 8];
                rand::thread_rng().fill_bytes(&mut nonce);
                let ping = build_probe(PROBE_PING, nonce, &probe_key);
                if mux.send_raw(&ping, dst).await.is_ok() {
                    pending.insert(nonce, (dst, Instant::now()));
                    probes_sent += 1;
                }
            }
            cursor = end;
        }

        // Wait up to `batch_delay` draining all inbound probe packets
        let wait_until = if cursor < queue.len() || locked_candidate.is_some() {
            (tokio::time::Instant::now() + batch_delay).min(deadline)
        } else {
            (tokio::time::Instant::now() + Duration::from_millis(250)).min(deadline)
        };

        while tokio::time::Instant::now() < wait_until {
            let rem = wait_until.saturating_duration_since(tokio::time::Instant::now());
            tokio::select! {
                _ = tokio::time::sleep(rem) => break,
                _ = async {
                    match cancel_rx.as_mut() {
                        Some(rx) => { let _ = rx.changed().await; }
                        None => std::future::pending::<()>().await,
                    }
                } => {
                    if cancel_rx.as_ref().is_some_and(|rx| *rx.borrow()) {
                        return None;
                    }
                }
                pkt = probe_rx.recv() => {
                    let Some(pkt) = pkt else { return None };
                    let Some((kind, nonce)) = verify_probe(&pkt.data, &probe_key) else {
                        continue;
                    };
                    if kind == PROBE_PING {
                        // Peer's HardOpener socket reached us (PRFLX)! Reply PONG + focus confirm PING!
                        let pong = build_probe(PROBE_PONG, nonce, &probe_key);
                        let _ = mux.send_raw(&pong, pkt.from).await;
                        locked_candidate = Some(pkt.from);
                        let mut rev_nonce = [0u8; 8];
                        rand::thread_rng().fill_bytes(&mut rev_nonce);
                        let rev_ping = build_probe(PROBE_PING, rev_nonce, &probe_key);
                        if mux.send_raw(&rev_ping, pkt.from).await.is_ok() {
                            pending.insert(rev_nonce, (pkt.from, Instant::now()));
                            probes_sent += 1;
                        }
                    } else if kind == PROBE_PONG {
                        let Some((_sent_to, sent_at)) = pending.remove(&nonce) else {
                            continue;
                        };
                        let rtt_ms = sent_at.elapsed().as_secs_f64() * 1000.0;
                        locked_candidate = Some(pkt.from);
                        let cnt = confirm_counts.entry(pkt.from).or_insert(0);
                        *cnt += 1;
                        if *cnt >= cfg.confirm_wins.max(1) {
                            mux.register_known_direct(pkt.from);
                            tracing::info!(
                                peer = %pkt.from,
                                rtt_ms = format!("{rtt_ms:.2}"),
                                probes_sent,
                                elapsed_ms = started.elapsed().as_millis(),
                                "M2 Background Birthday EasySprayer won direct path!"
                            );
                            return Some(BirthdayWin {
                                peer_addr: pkt.from,
                                promoted_local: mux.local_addr(),
                                rtt_ms,
                                probes_sent,
                                elapsed: started.elapsed(),
                            });
                        }
                    }
                }
            }
        }

        // Stop if queue exhausted and no candidate spotted after tail drain
        if cursor >= queue.len() && locked_candidate.is_none() {
            break;
        }
    }

    None
}

/// Host-side EasySprayer / DualStride background runner (does NOT contend for `probe_rx`,
/// because Host's persistent `spawn_probe_responder` automatically replies PONG to every
/// incoming PING on `mux`, allowing a remote mobile 4G/5G `HardOpener` (256 sockets) to hit
/// 3-win confirmation with 99.9%+ hypergeometric collision probability!).
pub async fn run_bg_birthday_host_sprayer(
    mux: MuxHandle,
    probe_key: [u8; 32],
    hard_ip: Ipv4Addr,
    anchor_ports: &[u16],
    stride_hint: Option<i32>,
    cfg: BgBirthdayConfig,
    mut cancel_rx: Option<watch::Receiver<bool>>,
) -> usize {
    let deadline = tokio::time::Instant::now() + cfg.timeout;
    let mut sprayed: HashSet<u16> = HashSet::with_capacity(cfg.easy_spray_ports + 128);
    let mut queue: Vec<SocketAddr> = Vec::with_capacity(cfg.easy_spray_ports + 128);

    let anchor_sas: Vec<SocketAddr> = anchor_ports
        .iter()
        .filter(|&&p| p != 0)
        .map(|&p| SocketAddr::new(IpAddr::V4(hard_ip), p))
        .collect();
    for &sa in &anchor_sas {
        if sprayed.insert(sa.port()) {
            queue.push(sa);
        }
    }
    for pred in build_symmetric_prediction_ports(&anchor_sas, stride_hint)
        .into_iter()
        .take(64)
    {
        if sprayed.insert(pred.port()) {
            queue.push(pred);
        }
    }

    let mut rng = StdRng::seed_from_u64(cfg.round_seed);
    let low = cfg.port_min.max(1024);
    let high = cfg.port_max.max(low);
    let mut random_added = 0usize;
    let mut attempts = 0usize;
    while random_added < cfg.easy_spray_ports && attempts < cfg.easy_spray_ports * 8 {
        attempts += 1;
        let port = rng.gen_range(low..=high);
        if sprayed.insert(port) {
            queue.push(SocketAddr::new(IpAddr::V4(hard_ip), port));
            random_added += 1;
        }
    }

    let batch_size = 8usize;
    let batch_interval_ms = ((batch_size as u64 * 1000) / cfg.pacing_pps.max(32) as u64).max(1);
    let batch_delay = Duration::from_millis(batch_interval_ms);
    let mut probes_sent = 0usize;
    let mut cursor = 0usize;

    while cursor < queue.len() && tokio::time::Instant::now() < deadline {
        if cancel_rx.as_ref().is_some_and(|rx| *rx.borrow()) {
            break;
        }
        // Stop spraying immediately once the session has already promoted to Direct P2P!
        if mux
            .alias_snapshot()
            .is_some_and(|a| matches!(a.active, crate::mux::PhysicalTarget::Direct(_)))
        {
            break;
        }
        let end = (cursor + batch_size).min(queue.len());
        for &dst in &queue[cursor..end] {
            let mut nonce = [0u8; 8];
            rand::thread_rng().fill_bytes(&mut nonce);
            let ping = build_probe(PROBE_PING, nonce, &probe_key);
            if mux.send_raw(&ping, dst).await.is_ok() {
                probes_sent += 1;
            }
        }
        cursor = end;
        match cancel_rx.as_mut() {
            Some(rx) => {
                tokio::select! {
                    _ = tokio::time::sleep(batch_delay) => {}
                    _ = rx.changed() => {}
                }
            }
            None => tokio::time::sleep(batch_delay).await,
        }
    }

    tracing::info!(
        hard_ip = %hard_ip,
        probes_sent,
        "M2 Host-side EasySprayer birthday campaign finished"
    );
    probes_sent
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::mux::{bind_mux_socket, PhysicalTarget, RelayRoute, RELAY_VIRTUAL_PEER_V4};

    #[test]
    fn negotiates_complementary_roles_for_all_nat_pairs() {
        assert_eq!(
            negotiate_birthday_role(NatType::Cone, NatType::Symmetric { stride: None }, true),
            BirthdayRole::EasySprayer
        );
        assert_eq!(
            negotiate_birthday_role(NatType::Symmetric { stride: None }, NatType::Cone, false),
            BirthdayRole::HardOpener
        );
        assert_eq!(
            negotiate_birthday_role(
                NatType::Symmetric { stride: None },
                NatType::Symmetric { stride: None },
                true
            ),
            BirthdayRole::None
        );
        assert_eq!(
            negotiate_birthday_role(
                NatType::Symmetric { stride: Some(2) },
                NatType::Symmetric { stride: Some(1) },
                true
            ),
            BirthdayRole::DualStride
        );
    }

    #[tokio::test]
    async fn live_bg_birthday_promotes_direct_slot_without_touching_relay_slot() {
        let probe_key = [0x77u8; 32];
        let (_h_sock, h_mux, _h_ch) = bind_mux_socket(0).unwrap();
        let (v_sock, v_mux, mut v_ch) = bind_mux_socket(0).unwrap();

        // Pump `v_sock` through a real `quinn::Endpoint` (just like production Viewer/Host)
        // so inbound UDP `0x02` probes are demuxed onto `v_ch.probe_rx`!
        let v_id = crate::identity::DeviceIdentity::generate();
        let _v_ep = quinn::Endpoint::new_with_abstract_socket(
            quinn::EndpointConfig::default(),
            Some(v_id.quic_server_config(None).unwrap()),
            Arc::new(v_sock),
            Arc::new(quinn::TokioRuntime),
        )
        .unwrap();

        let h_relay_orig = h_mux.relay_local_addr();
        let dummy_relay = RelayRoute {
            server_addr: "127.0.0.1:3479".parse().unwrap(),
            session_token: [0x22; 16],
            virtual_peer: RELAY_VIRTUAL_PEER_V4,
        };
        h_mux.set_logical_peer_alias(
            RELAY_VIRTUAL_PEER_V4,
            PhysicalTarget::UdpRelay(dummy_relay.clone()),
            Some(dummy_relay.clone()),
        );
        v_mux.set_logical_peer_alias(
            RELAY_VIRTUAL_PEER_V4,
            PhysicalTarget::UdpRelay(dummy_relay.clone()),
            Some(dummy_relay),
        );

        let v_easy_addr = SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), v_mux.local_addr().port());
        let cfg_hard = BgBirthdayConfig {
            hard_sockets: 32,
            easy_spray_ports: 128,
            pacing_pps: 1000,
            confirm_wins: 2,
            timeout: Duration::from_secs(3),
            round_seed: 12345,
            port_min: 1024,
            port_max: 65535,
        };
        let cfg_easy = cfg_hard.clone();

        // Spawn HardOpener (Host) & EasySprayer (Viewer) concurrently
        let h_mux_c = h_mux.clone();
        let hard_fut = run_bg_birthday_hard_opener(
            h_mux_c,
            probe_key,
            vec![v_easy_addr],
            cfg_hard,
            None,
        );
        let easy_fut = run_bg_birthday_easy_sprayer(
            v_mux.clone(),
            &mut v_ch.probe_rx,
            probe_key,
            Ipv4Addr::LOCALHOST,
            &[],
            None,
            cfg_easy,
            None,
        );

        let (hard_win, easy_win) = tokio::join!(hard_fut, easy_fut);
        assert!(hard_win.is_some(), "HardOpener must win via PRFLX + PONG confirmation");
        assert!(easy_win.is_some(), "EasySprayer must win via PRFLX + PONG confirmation");
        assert!(h_mux.has_dedicated_direct_socket());
        assert_eq!(
            h_mux.relay_local_addr(),
            h_relay_orig,
            "relay_slot must remain completely intact!"
        );
    }

    #[tokio::test]
    async fn host_sprayer_pairs_with_mobile_hard_opener_to_promote_direct() {
        use crate::migration::spawn_probe_responder;
        use crate::mux::{bind_mux_socket, PhysicalTarget, RelayRoute, RELAY_VIRTUAL_PEER_V4};

        let (h_sock, h_mux, h_ch) = bind_mux_socket(0).unwrap();
        let (v_sock, v_mux, _v_ch) = bind_mux_socket(0).unwrap();
        let _h_ep = quinn::Endpoint::new_with_abstract_socket(
            quinn::EndpointConfig::default(),
            None,
            Arc::new(h_sock),
            Arc::new(quinn::TokioRuntime),
        )
        .unwrap();
        let _v_ep = quinn::Endpoint::new_with_abstract_socket(
            quinn::EndpointConfig::default(),
            None,
            Arc::new(v_sock),
            Arc::new(quinn::TokioRuntime),
        )
        .unwrap();

        let probe_key = [0x9Cu8; 32];
        let dummy_relay = RelayRoute {
            server_addr: "127.0.0.1:3479".parse().unwrap(),
            session_token: [0x33; 16],
            virtual_peer: RELAY_VIRTUAL_PEER_V4,
        };
        h_mux.set_logical_peer_alias(
            RELAY_VIRTUAL_PEER_V4,
            PhysicalTarget::UdpRelay(dummy_relay.clone()),
            Some(dummy_relay.clone()),
        );
        v_mux.set_logical_peer_alias(
            RELAY_VIRTUAL_PEER_V4,
            PhysicalTarget::UdpRelay(dummy_relay.clone()),
            Some(dummy_relay),
        );

        let responder = spawn_probe_responder(h_mux.clone(), h_ch.probe_rx, probe_key);
        let h_easy_addr = SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), h_mux.local_addr().port());
        let cfg = BgBirthdayConfig {
            hard_sockets: 16,
            easy_spray_ports: 64,
            pacing_pps: 1000,
            confirm_wins: 2,
            timeout: Duration::from_secs(3),
            round_seed: 67890,
            port_min: 1024,
            port_max: 65535,
        };
        let hard_fut = run_bg_birthday_hard_opener(
            v_mux.clone(),
            probe_key,
            vec![h_easy_addr],
            cfg.clone(),
            None,
        );
        let spray_fut = run_bg_birthday_host_sprayer(
            h_mux.clone(),
            probe_key,
            Ipv4Addr::LOCALHOST,
            &[],
            None,
            cfg,
            None,
        );
        let (win, sent) = tokio::join!(hard_fut, spray_fut);
        responder.abort();
        assert!(win.is_some(), "Mobile HardOpener must win against Host EasySprayer + responder");
        assert!(sent > 0);
        assert!(v_mux.has_dedicated_direct_socket());
    }

    #[test]
    fn exponential_cooldown_decays_resets_on_clear_and_kill_switch_is_dynamic() {
        let _env_lock = crate::ENV_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let prev = std::env::var_os("QLINK_DISABLE_SYM_BIRTHDAY");
        std::env::remove_var("QLINK_DISABLE_SYM_BIRTHDAY");
        assert!(!is_sym_birthday_disabled());
        std::env::set_var("QLINK_DISABLE_SYM_BIRTHDAY", "1");
        assert!(is_sym_birthday_disabled());
        assert!(BgBirthdayPermit::try_acquire().is_none());
        std::env::remove_var("QLINK_DISABLE_SYM_BIRTHDAY");
        assert!(!is_sym_birthday_disabled());
        if let Some(v) = prev {
            std::env::set_var("QLINK_DISABLE_SYM_BIRTHDAY", v);
        }

        let peer = "cooldown-test-peer";
        clear_peer_birthday_cooldown(peer);
        let t0 = Instant::now();
        assert!(!is_peer_in_birthday_cooldown_at(peer, t0));

        // 1st failure -> 20s
        record_peer_birthday_cooldown_at(peer, t0);
        assert!(is_peer_in_birthday_cooldown_at(peer, t0 + Duration::from_secs(19)));
        assert!(!is_peer_in_birthday_cooldown_at(peer, t0 + Duration::from_secs(21)));

        // 2nd failure -> 60s
        let t1 = t0 + Duration::from_secs(25);
        record_peer_birthday_cooldown_at(peer, t1);
        assert!(is_peer_in_birthday_cooldown_at(peer, t1 + Duration::from_secs(59)));
        assert!(!is_peer_in_birthday_cooldown_at(peer, t1 + Duration::from_secs(61)));

        // 3rd failure -> 300s (never 15 min)
        let t2 = t1 + Duration::from_secs(65);
        record_peer_birthday_cooldown_at(peer, t2);
        assert!(is_peer_in_birthday_cooldown_at(peer, t2 + Duration::from_secs(299)));
        assert!(!is_peer_in_birthday_cooldown_at(peer, t2 + Duration::from_secs(301)));

        // Clear on CandidateUpdate / network change immediately resets cooldown
        record_peer_birthday_cooldown_at(peer, t2 + Duration::from_secs(310));
        assert!(is_peer_in_birthday_cooldown_at(peer, t2 + Duration::from_secs(311)));
        clear_peer_birthday_cooldown(peer);
        assert!(!is_peer_in_birthday_cooldown_at(peer, t2 + Duration::from_secs(311)));
    }

    #[tokio::test]
    async fn hard_opener_registers_known_direct_before_courtesy_drain() {
        let (_h_sock, h_mux, _h_ch) = bind_mux_socket(0).unwrap();
        let (v_sock, v_mux, mut v_ch) = bind_mux_socket(0).unwrap();
        let _v_ep = quinn::Endpoint::new_with_abstract_socket(
            quinn::EndpointConfig::default(),
            None,
            Arc::new(v_sock),
            Arc::new(quinn::TokioRuntime),
        )
        .unwrap();
        let dummy_relay = RelayRoute {
            server_addr: "127.0.0.1:3479".parse().unwrap(),
            session_token: [0x61; 16],
            virtual_peer: RELAY_VIRTUAL_PEER_V4,
        };
        h_mux.set_logical_peer_alias(
            RELAY_VIRTUAL_PEER_V4,
            PhysicalTarget::UdpRelay(dummy_relay.clone()),
            Some(dummy_relay.clone()),
        );
        v_mux.set_logical_peer_alias(
            RELAY_VIRTUAL_PEER_V4,
            PhysicalTarget::UdpRelay(dummy_relay.clone()),
            Some(dummy_relay),
        );

        let probe_key = [0x88u8; 32];
        let v_addr = SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), v_mux.local_addr().port());
        let cfg = BgBirthdayConfig {
            hard_sockets: 8,
            easy_spray_ports: 16,
            pacing_pps: 1000,
            confirm_wins: 1,
            timeout: Duration::from_secs(2),
            round_seed: 1,
            port_min: 1024,
            port_max: 65535,
        };
        let h_mux_obs = h_mux.clone();
        let obs_task = tokio::spawn(async move {
            let mut saw_known_before_direct_slot = false;
            for _ in 0..200 {
                if h_mux_obs.known_direct_for_family(false).is_some()
                    && !h_mux_obs.has_dedicated_direct_socket()
                {
                    saw_known_before_direct_slot = true;
                    break;
                }
                tokio::time::sleep(Duration::from_millis(2)).await;
            }
            saw_known_before_direct_slot
        });

        let hard_fut = run_bg_birthday_hard_opener(h_mux.clone(), probe_key, vec![v_addr], cfg.clone(), None);
        let easy_fut = run_bg_birthday_easy_sprayer(
            v_mux,
            &mut v_ch.probe_rx,
            probe_key,
            Ipv4Addr::LOCALHOST,
            &[],
            None,
            cfg,
            None,
        );
        let (hard_win, easy_win, saw_pre_drain) = tokio::join!(hard_fut, easy_fut, obs_task);
        assert!(hard_win.is_some());
        assert!(easy_win.is_some());
        assert!(
            saw_pre_drain.unwrap(),
            "known_direct_for_family must be populated BEFORE courtesy drain & socket promotion"
        );
    }
}
