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
const COOLDOWN_DURATION: Duration = Duration::from_secs(15 * 60);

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
        .is_some_and(|v| matches!(v.trim(), "1" | "true" | "TRUE" | "yes"))
}

static COOLDOWN_MAP: OnceLock<Mutex<HashMap<String, Instant>>> = OnceLock::new();

fn cooldown_map() -> &'static Mutex<HashMap<String, Instant>> {
    COOLDOWN_MAP.get_or_init(|| Mutex::new(HashMap::new()))
}

pub fn is_peer_in_birthday_cooldown(peer_key: &str) -> bool {
    let now = Instant::now();
    let guard = cooldown_map().lock().unwrap_or_else(|e| e.into_inner());
    guard.get(peer_key).is_some_and(|until| *until > now)
}

pub fn record_peer_birthday_cooldown(peer_key: &str) {
    let now = Instant::now();
    let mut guard = cooldown_map().lock().unwrap_or_else(|e| e.into_inner());
    if guard.len() > 256 {
        guard.retain(|_, until| *until > now);
    }
    guard.insert(peer_key.to_string(), now + COOLDOWN_DURATION);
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

/// QLK-013: Verifies that `target_ip` is a routable public IPv4 AND shares a `/24` prefix with at
/// least one session-observed peer public IPv4 (prevents third-party UDP reflection/spray abuse).
pub fn is_allowed_spray_target(target_ip: Ipv4Addr, observed_public_v4s: &[Ipv4Addr]) -> bool {
    if !crate::upnp::is_routable_public_v4(target_ip) || observed_public_v4s.is_empty() {
        return false;
    }
    let prefix = &target_ip.octets()[..3];
    observed_public_v4s
        .iter()
        .any(|obs| crate::upnp::is_routable_public_v4(*obs) && &obs.octets()[..3] == prefix)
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
    cancel_rx: Option<watch::Receiver<bool>>,
) -> Option<BirthdayWin> {
    run_bg_birthday_hard_opener_inner(mux, probe_key, easy_targets, cfg, cancel_rx, false).await
}

#[cfg(any(test, feature = "loopback-test"))]
pub async fn run_bg_birthday_hard_opener_loopback_test(
    mux: MuxHandle,
    probe_key: [u8; 32],
    easy_targets: Vec<SocketAddr>,
    cfg: BgBirthdayConfig,
    cancel_rx: Option<watch::Receiver<bool>>,
) -> Option<BirthdayWin> {
    run_bg_birthday_hard_opener_inner(mux, probe_key, easy_targets, cfg, cancel_rx, true).await
}

async fn run_bg_birthday_hard_opener_inner(
    mux: MuxHandle,
    probe_key: [u8; 32],
    easy_targets: Vec<SocketAddr>,
    cfg: BgBirthdayConfig,
    mut cancel_rx: Option<watch::Receiver<bool>>,
    allow_loopback_for_test: bool,
) -> Option<BirthdayWin> {
    let targets: Vec<SocketAddr> = easy_targets
        .into_iter()
        .filter(|a| {
            is_sane_probe_target(a)
                || (allow_loopback_for_test && a.ip().is_loopback() && a.port() >= 1024)
        })
        .take(4)
        .collect();
    if targets.is_empty() || cfg.hard_sockets == 0 {
        return None;
    }

    let started = Instant::now();
    let deadline = tokio::time::Instant::now() + cfg.timeout;
    let bypass_if = mux.tun_bypass_if_index();
    let (ev_tx, mut ev_rx) = mpsc::channel::<HardAuxEvent>(256);

    struct AbortHandlesOnDrop(Vec<tokio::task::JoinHandle<()>>);
    impl Drop for AbortHandlesOnDrop {
        fn drop(&mut self) {
            for h in self.0.drain(..) {
                h.abort();
            }
        }
    }

    let mut sockets: Vec<Arc<UdpSocket>> = Vec::with_capacity(cfg.hard_sockets);
    let mut reader_handles = AbortHandlesOnDrop(Vec::with_capacity(cfg.hard_sockets));
    let mut pending: HashMap<[u8; 8], (usize, Instant)> = HashMap::new();
    let mut probes_sent = 0usize;

    // Pacing interval: send batches of 8 sockets to keep timer jitter low while smoothing router load
    let batch_size = 8usize;
    let batch_interval_ms = ((batch_size as u64 * 1000) / cfg.pacing_pps.max(32) as u64).max(1);
    let batch_delay = Duration::from_millis(batch_interval_ms);

    let mut opened = 0usize;
    let mut confirmed_winner: Option<(usize, SocketAddr, f64)> = None;
    let mut confirm_counts: HashMap<(usize, SocketAddr), u32> = HashMap::new();

    // Open & punch sockets in paced waves, polling incoming events between waves so early hits win immediately!
    while opened < cfg.hard_sockets && tokio::time::Instant::now() < deadline {
        if cancel_rx.as_ref().is_some_and(|rx| *rx.borrow()) {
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
            reader_handles.0.push(tokio::spawn(async move {
                let mut buf = [0u8; 256];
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
        if confirmed_winner.is_some() {
            break;
        }
    }

    // Keep listening & refreshing pinholes every 2.5s until deadline or hit
    let mut keepalive = tokio::time::interval(Duration::from_millis(2500));
    keepalive.tick().await; // consume immediate tick
    while confirmed_winner.is_none() && tokio::time::Instant::now() < deadline {
        tokio::select! {
            _ = tokio::time::sleep_until(deadline) => break,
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

    // Courtesy 60ms drain on the winning socket so the remote EasySprayer receives PONGs
    // for its in-flight confirmation PINGs before we swap the socket into `mux`.
    if let Some((win_idx, _, _)) = confirmed_winner {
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
    drop(reader_handles);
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
///
/// QLK-013: Strictly enforces `is_allowed_spray_target(hard_ip, observed_public_v4s)` (same `/24`
/// observed public IPv4 only, rejecting loopback/metadata/private/arbitrary third-party IPs and
/// privileged `< 1024` ports).
#[allow(clippy::too_many_arguments)]
pub async fn run_bg_birthday_easy_sprayer(
    mux: MuxHandle,
    probe_rx: &mut mpsc::Receiver<DemuxPacket>,
    probe_key: [u8; 32],
    hard_ip: Ipv4Addr,
    observed_public_v4s: &[Ipv4Addr],
    anchor_ports: &[u16],
    stride_hint: Option<i32>,
    cfg: BgBirthdayConfig,
    cancel_rx: Option<watch::Receiver<bool>>,
) -> Option<BirthdayWin> {
    run_bg_birthday_easy_sprayer_inner(
        mux,
        probe_rx,
        probe_key,
        hard_ip,
        observed_public_v4s,
        anchor_ports,
        stride_hint,
        cfg,
        cancel_rx,
        false,
    )
    .await
}

#[cfg(any(test, feature = "loopback-test"))]
#[allow(clippy::too_many_arguments)]
pub async fn run_bg_birthday_easy_sprayer_loopback_test(
    mux: MuxHandle,
    probe_rx: &mut mpsc::Receiver<DemuxPacket>,
    probe_key: [u8; 32],
    hard_ip: Ipv4Addr,
    anchor_ports: &[u16],
    stride_hint: Option<i32>,
    cfg: BgBirthdayConfig,
    cancel_rx: Option<watch::Receiver<bool>>,
) -> Option<BirthdayWin> {
    run_bg_birthday_easy_sprayer_inner(
        mux,
        probe_rx,
        probe_key,
        hard_ip,
        &[hard_ip],
        anchor_ports,
        stride_hint,
        cfg,
        cancel_rx,
        true,
    )
    .await
}

#[allow(clippy::too_many_arguments)]
async fn run_bg_birthday_easy_sprayer_inner(
    mux: MuxHandle,
    probe_rx: &mut mpsc::Receiver<DemuxPacket>,
    probe_key: [u8; 32],
    hard_ip: Ipv4Addr,
    observed_public_v4s: &[Ipv4Addr],
    anchor_ports: &[u16],
    stride_hint: Option<i32>,
    cfg: BgBirthdayConfig,
    mut cancel_rx: Option<watch::Receiver<bool>>,
    allow_loopback_for_test: bool,
) -> Option<BirthdayWin> {
    let target_ok = is_allowed_spray_target(hard_ip, observed_public_v4s)
        || (allow_loopback_for_test && hard_ip.is_loopback());
    if !target_ok {
        tracing::warn!(
            target_ip = %hard_ip,
            observed_count = observed_public_v4s.len(),
            "QLK-013: Rejected EasySprayer target outside same-/24 observed public IPv4 allowlist"
        );
        return None;
    }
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
        .filter(|&&p| p >= 1024)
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
                    let from_ok = (is_sane_probe_target(&pkt.from)
                        && matches!(pkt.from.ip(), IpAddr::V4(v4) if is_allowed_spray_target(v4, observed_public_v4s)))
                        || (allow_loopback_for_test
                            && pkt.from.ip().is_loopback()
                            && pkt.from.port() >= 1024);
                    if !from_ok {
                        continue;
                    }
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
        let hard_fut = run_bg_birthday_hard_opener_loopback_test(
            h_mux_c,
            probe_key,
            vec![v_easy_addr],
            cfg_hard,
            None,
        );
        let easy_fut = run_bg_birthday_easy_sprayer_loopback_test(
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
    async fn qlk013_easy_sprayer_rejects_loopback_metadata_and_cross_slash24() {
        let obs = [Ipv4Addr::new(114, 242, 10, 20)];
        // Same /24 public IPv4 allowed
        assert!(is_allowed_spray_target(Ipv4Addr::new(114, 242, 10, 99), &obs));
        // Different /24 public IPv4 rejected
        assert!(!is_allowed_spray_target(Ipv4Addr::new(114, 242, 11, 20), &obs));
        // Loopback, metadata, CGNAT, RFC1918, Fake-IP rejected
        assert!(!is_allowed_spray_target(Ipv4Addr::LOCALHOST, &[Ipv4Addr::LOCALHOST]));
        assert!(!is_allowed_spray_target(Ipv4Addr::new(169, 254, 169, 254), &[Ipv4Addr::new(169, 254, 169, 254)]));
        assert!(!is_allowed_spray_target(Ipv4Addr::new(100, 100, 100, 200), &[Ipv4Addr::new(100, 100, 100, 200)]));
        assert!(!is_allowed_spray_target(Ipv4Addr::new(192, 168, 1, 10), &[Ipv4Addr::new(192, 168, 1, 10)]));
        assert!(!is_allowed_spray_target(Ipv4Addr::new(114, 242, 10, 20), &[]));

        let (_sock, mux, mut ch) = bind_mux_socket(0).unwrap();
        let res = run_bg_birthday_easy_sprayer(
            mux,
            &mut ch.probe_rx,
            [0x33; 32],
            Ipv4Addr::new(1, 1, 1, 1),
            &obs,
            &[53, 80, 443],
            None,
            BgBirthdayConfig {
                timeout: Duration::from_millis(150),
                ..BgBirthdayConfig::default()
            },
            None,
        )
        .await;
        assert!(res.is_none(), "cross-/24 spray target must be rejected immediately");
    }
}
