//! Qlink Host Session Engine (被控端核心).
//!
//! Maintains persistent registration with `qlink-hub`, handles incoming `ConnectRequest`s,
//! runs Free-First 4-tier hole-punching, accepts mutually-authenticated E2EE QUIC peers,
//! streams RS-FEC video datagrams paced by `Governor`, and dispatches incoming control/input.

use crate::assist::{
    BgpAssistChannel, ASSIST_TYPE_DATAGRAM, ASSIST_TYPE_IDR, ASSIST_TYPE_STATE_HINT,
};
use crate::input_order::{DiscreteInputSequencer, STREAM_INPUT_V2};
use crate::stream_io::{read_control, write_control};
use anyhow::{anyhow, Result};
use qlink_media::fec::{
    encode_frame_v2_with_mtu, FrameMeta, FrameTelemetryV2, SlidingRlncEncoder, MAX_SHARD_PAYLOAD,
};
use qlink_media::governor::{auto_ceiling_for, Governor, GovernorDecision};
use qlink_media::pacer::{MicroPacer, PacerStats};
use qlink_net::birthday::{
    run_bg_birthday_hard_opener, run_bg_birthday_host_sprayer, BgBirthdayConfig, BgBirthdayPermit,
    BirthdayRole, BG_BIRTHDAY_EASY_SPRAY_ROUND1, BG_BIRTHDAY_EASY_SPRAY_ROUND2,
};
use qlink_net::cf_relay::{connect_cf_ws_relay, CfRelayHandle};
use qlink_net::portmap::PortMapLeaseGuard;
use qlink_net::connector::{
    gather_instant_candidates, prepare_relay_race, race_free_first_with_trickle,
    should_escalate_to_cf_edge_relay, StunPlan, CfWsBackgroundDial,
    RouteKind, TrickleUpdate, WonPath, TWO_ROUND_DEFAULT_BUDGET,
};
use qlink_net::identity::{
    infer_ack_path_profile, local_default_ack_profile, AckPathProfile, DeviceIdentity,
    QUIC_DGRAM_SEND_BUF_BYTES,
};
use qlink_net::lan_discovery::LanBeaconAdvertiser;
use qlink_net::masque_relay::{relay_mode_from_env, MasqueRelayHandle};
use qlink_net::mux::{
    bind_mux_socket, normalize_target, unwrap_v4_mapped, MuxHandle, PhysicalTarget,
    RELAY_RX_MASQUE, RELAY_RX_UDP, RELAY_RX_WS, RELAY_VIRTUAL_PEER_V4,
};
use qlink_net::qlog::{spawn_qlog_sampler, QlogSamplerHandle};
use qlink_net::signaling::{connect_signaling, SignalClientEvent};
use qlink_proto::control::{
    AuthChallenge, ControlMessage, ControlPayload, InputEvent, InputKind, MouseMoveRel, MouseWheel,
};
use qlink_proto::media::{
    FastDiscreteInputDatagram, FastMouseDatagram, FastMouseRelDatagram, FastWheelDatagram,
    NackShardsDatagram,
};
use qlink_proto::signaling::{
    ConnectRequest, ConnectResponse, ForceDisconnect, RegisterHost, RelayGrant, SignalBody,
    SignalEnvelope,
};
use rand::RngCore;
use std::collections::{BTreeMap, HashMap};
use std::net::{Ipv4Addr, SocketAddr};
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, AtomicUsize, Ordering as AtomicOrdering};
use std::sync::{Arc, Mutex, Weak};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
use tokio::sync::{mpsc, oneshot, watch};

struct SessionRouteGuard {
    ws_relays: Arc<Mutex<HashMap<String, mpsc::Sender<Vec<u8>>>>>,
    trickle_routes: Arc<Mutex<HashMap<String, mpsc::Sender<TrickleUpdate>>>>,
    session_id: String,
}

impl Drop for SessionRouteGuard {
    fn drop(&mut self) {
        if let Ok(mut map) = self.ws_relays.lock() {
            map.remove(&self.session_id);
        }
        if let Ok(mut map) = self.trickle_routes.lock() {
            map.remove(&self.session_id);
        }
    }
}

fn canonical_viewer_id(raw: &str) -> String {
    raw.chars()
        .filter(|c| !c.is_whitespace() && *c != '-')
        .flat_map(|c| c.to_uppercase())
        .collect()
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
struct ViewerSessionKey {
    viewer_device_id: String,
    tools_only: bool,
}

struct ActiveViewerSessionEntry {
    session_id: String,
    handshake_abort: Option<tokio::task::AbortHandle>,
    close_handle: Option<HostPeerCloseHandle>,
    prior: Option<EstablishedTransport>,
}

impl ActiveViewerSessionEntry {
    fn restore_prior(&mut self) -> bool {
        let Some(prior) = self.prior.take().filter(EstablishedTransport::live) else {
            return false;
        };
        self.session_id = prior.session_id;
        self.close_handle = Some(prior.close_handle);
        self.handshake_abort = None;
        true
    }
}

struct EstablishedTransport {
    session_id: String,
    close_handle: HostPeerCloseHandle,
}

impl EstablishedTransport {
    fn live(&self) -> bool {
        self.close_handle.0.close_reason().is_none()
    }
}

type ViewerSessions = Mutex<HashMap<ViewerSessionKey, ActiveViewerSessionEntry>>;

/// One current attempt per viewer and service. During a signaled desktop
/// handover, keep at most one usable prior transport until the replacement
/// displays a frame. Admission and control authority remain with the host app.
#[derive(Clone, Default)]
pub struct ActiveViewerSessionRegistry {
    inner: Arc<ViewerSessions>,
}

impl ActiveViewerSessionRegistry {
    /// Immediately evicts all active or handshaking sessions on this Host (used on Hub
    /// `ForceDisconnect` with empty `viewer_device_id`, device unbind, logout-all, or disable).
    pub fn evict_all(&self) -> usize {
        let evicted: Vec<ActiveViewerSessionEntry> = {
            let mut guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            guard.drain().map(|(_, v)| v).collect()
        };
        let count = evicted.len();
        for prev in evicted {
            if let Some(h) = prev.handshake_abort {
                h.abort();
            }
            if let Some(close) = prev.close_handle {
                close.close(b"force_disconnected_by_hub");
            }
            if let Some(older) = prev.prior {
                older.close_handle.close(b"force_disconnected_by_hub");
            }
        }
        count
    }

    /// Immediately evicts all active or handshaking sessions (both desktop and `tools_only`)
    /// matching `viewer_device_id` on this Host.
    pub fn evict_viewer(&self, viewer_device_id: &str) -> usize {
        let canon = canonical_viewer_id(viewer_device_id);
        let evicted: Vec<ActiveViewerSessionEntry> = {
            let mut guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            let mut out = Vec::new();
            for tools_only in [false, true] {
                if let Some(prev) = guard.remove(&ViewerSessionKey {
                    viewer_device_id: canon.clone(),
                    tools_only,
                }) {
                    out.push(prev);
                }
            }
            out
        };
        let count = evicted.len();
        for prev in evicted {
            if let Some(h) = prev.handshake_abort {
                h.abort();
            }
            if let Some(close) = prev.close_handle {
                close.close(b"force_disconnected_by_hub");
            }
            if let Some(older) = prev.prior {
                older.close_handle.close(b"force_disconnected_by_hub");
            }
        }
        count
    }

    /// Direct LAN has already authenticated its replacement and can preempt immediately.
    fn evict_and_reserve(
        &self,
        viewer_device_id: &str,
        tools_only: bool,
        new_session_id: String,
    ) -> Option<String> {
        self.reserve(viewer_device_id, tools_only, new_session_id, false)
    }

    fn reserve(
        &self,
        viewer_device_id: &str,
        tools_only: bool,
        new_session_id: String,
        handover: bool,
    ) -> Option<String> {
        let key = ViewerSessionKey {
            viewer_device_id: canonical_viewer_id(viewer_device_id),
            tools_only,
        };
        let mut guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        let mut prev = guard.remove(&key);
        let mut prior = None;
        if let Some(old) = prev.as_mut() {
            if handover && !tools_only && old.session_id != new_session_id {
                // A second interrupted handover must not grow a chain or
                // displace the last usable transport with an unfinished one.
                prior = old.prior.take().filter(EstablishedTransport::live);
                if prior.is_none() {
                    prior = old.close_handle.take().map(|close_handle| EstablishedTransport {
                        session_id: old.session_id.clone(),
                        close_handle,
                    }).filter(EstablishedTransport::live);
                }
            }
        }
        guard.insert(key, ActiveViewerSessionEntry {
            session_id: new_session_id.clone(),
            handshake_abort: None,
            close_handle: None,
            prior,
        });
        drop(guard);
        let prev = prev.filter(|e| e.session_id != new_session_id)?;
        if let Some(h) = prev.handshake_abort {
            h.abort();
        }
        if let Some(close) = prev.close_handle {
            close.close(b"superseded_by_reconnect");
        }
        if let Some(older) = prev.prior {
            older.close_handle.close(b"superseded_by_reconnect");
        }
        Some(prev.session_id)
    }

    fn attach_handshake_abort(
        &self,
        viewer_device_id: &str,
        tools_only: bool,
        session_id: &str,
        abort_handle: tokio::task::AbortHandle,
    ) {
        let key = ViewerSessionKey {
            viewer_device_id: canonical_viewer_id(viewer_device_id),
            tools_only,
        };
        let mut guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(entry) = guard.get_mut(&key) {
            if entry.session_id == session_id {
                entry.handshake_abort = Some(abort_handle);
                return;
            }
        }
        // Already superseded before attach_handshake_abort ran: abort immediately.
        abort_handle.abort();
    }

    /// Promotes a reserved handshake slot into an established `HostPeerCloseHandle`.
    /// Returns `false` (and closes `close_handle`) if a newer reconnect already superseded us.
    fn promote_established(
        &self,
        viewer_device_id: &str,
        tools_only: bool,
        session_id: &str,
        close_handle: HostPeerCloseHandle,
    ) -> bool {
        let key = ViewerSessionKey {
            viewer_device_id: canonical_viewer_id(viewer_device_id),
            tools_only,
        };
        let mut guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(entry) = guard.get_mut(&key) {
            if entry.session_id == session_id {
                entry.handshake_abort = None;
                entry.close_handle = Some(close_handle);
                return true;
            }
        }
        drop(guard);
        close_handle.close(b"superseded_by_reconnect");
        false
    }

    /// Feedback is scoped to the new QUIC control stream. Older viewers may
    /// never report display telemetry, so cap transport overlap independently.
    fn await_first_display(
        &self,
        viewer_device_id: &str,
        session_id: &str,
        conn: &quinn::Connection,
    ) -> Option<oneshot::Sender<()>> {
        let key = ViewerSessionKey {
            viewer_device_id: canonical_viewer_id(viewer_device_id),
            tools_only: false,
        };
        {
            let guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            let entry = guard.get(&key)?;
            if entry.session_id != session_id || entry.prior.is_none() {
                return None;
            }
        }

        let registry = self.clone();
        let current = conn.clone();
        let (tx, rx) = oneshot::channel();
        tokio::spawn(async move {
            tokio::select! {
                _ = current.closed() => {},
                _ = tokio::time::sleep(Duration::from_secs(3)) => {},
                // A dropped feedback sender proves neither success nor failure.
                // Disable this arm but keep the close and deadline arms alive.
                Ok(()) = rx => {},
            }
            let prior = {
                let mut guard = registry.inner.lock().unwrap_or_else(|e| e.into_inner());
                let Some(entry) = guard.get_mut(&key) else { return; };
                if !entry.close_handle.as_ref().is_some_and(|h| h.0.stable_id() == current.stable_id()) {
                    return;
                }
                if current.close_reason().is_some() {
                    // The application's peer object may outlive the connection.
                    if !entry.restore_prior() {
                        guard.remove(&key);
                    }
                    return;
                }
                entry.prior.take()
            };
            if let Some(prior) = prior {
                prior.close_handle.close(b"replaced_by_ready_transport");
            }
        });
        Some(tx)
    }

    fn unregister_if_matching(&self, viewer_device_id: &str, tools_only: bool, session_id: &str) {
        let key = ViewerSessionKey {
            viewer_device_id: canonical_viewer_id(viewer_device_id),
            tools_only,
        };
        let mut guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        let Some(entry) = guard.get_mut(&key) else { return; };
        if entry.session_id == session_id {
            if !entry.restore_prior() {
                guard.remove(&key);
            }
        } else if entry.prior.as_ref().is_some_and(|p| p.session_id == session_id) {
            entry.prior = None;
        }
    }
}

struct ActiveSessionCleanup {
    registry: ActiveViewerSessionRegistry,
    viewer_device_id: String,
    tools_only: bool,
    session_id: String,
}

impl Drop for ActiveSessionCleanup {
    fn drop(&mut self) {
        self.registry
            .unregister_if_matching(&self.viewer_device_id, self.tools_only, &self.session_id);
    }
}

/// Shared per-host `ActiveViewerSessionRegistry` keyed by Host Ed25519 public key so Hub-signaled
/// sessions (`run_host_agent`) and zero-Hub direct LAN sessions (`HostDirectLanListener`) enforce
/// unified preemption for the same viewer without colliding across distinct Host identities.
fn session_registry_for_host(host_pubkey: [u8; 32]) -> ActiveViewerSessionRegistry {
    // Only active listeners, handshakes and established sessions own the entries.
    // Serializing upgrade/create keeps LAN and signaling on the same registry.
    static REGISTRIES: Mutex<BTreeMap<[u8; 32], Weak<ViewerSessions>>> = Mutex::new(BTreeMap::new());
    let mut guard = REGISTRIES.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(inner) = guard.get(&host_pubkey).and_then(Weak::upgrade) {
        return ActiveViewerSessionRegistry { inner };
    }
    guard.retain(|_, sessions| sessions.strong_count() != 0);
    let registry = ActiveViewerSessionRegistry::default();
    guard.insert(host_pubkey, Arc::downgrade(&registry.inner));
    registry
}

/// Lightweight cloneable handle to forcefully close a `HostPeer`'s QUIC connection
/// (e.g. for instant zombie session preemption without depending directly on `quinn`).
#[derive(Clone)]
pub struct HostPeerCloseHandle(quinn::Connection);

impl HostPeerCloseHandle {
    pub fn close(&self, reason: &'static [u8]) {
        self.0.close(0u32.into(), reason);
    }
}

fn route_to_u8(r: RouteKind) -> u8 {
    match r {
        RouteKind::LanDirect => 0,
        RouteKind::Ipv6Direct => 1,
        RouteKind::Ipv4P2p => 2,
        RouteKind::RelayBackup => 3,
    }
}

fn route_from_u8(v: u8) -> RouteKind {
    match v {
        0 => RouteKind::LanDirect,
        1 => RouteKind::Ipv6Direct,
        2 => RouteKind::Ipv4P2p,
        _ => RouteKind::RelayBackup,
    }
}

pub struct HostPeer {
    pub session_id: String,
    pub viewer_device_id: String,
    pub same_account: bool,
    pub path: WonPath,
    live_route: Arc<std::sync::atomic::AtomicU8>,
    pub conn: quinn::Connection,
    _endpoint: quinn::Endpoint,
    _mux: MuxHandle,
    _ws_relay_guard: Option<SessionRouteGuard>,
    _cf_relay: Arc<Mutex<Option<CfRelayHandle>>>,
    _cf_ws_bg: Arc<Mutex<Option<CfWsBackgroundDial>>>,
    _masque_relay: Arc<Mutex<Option<MasqueRelayHandle>>>,
    _relay_race_disarmed: Option<Arc<AtomicBool>>,
    _bg_relay_abort: Option<tokio::task::AbortHandle>,
    control_tx: mpsc::Sender<ControlMessage>,
    control_rx: mpsc::Receiver<ControlMessage>,
    mic_rx: mpsc::Receiver<crate::viewer::AudioDatagram>,
    fast_mouse_rx: watch::Receiver<Option<(u32, f32, f32)>>,
    fast_input_tx: mpsc::Sender<InputEvent>,
    fast_input_rx: mpsc::Receiver<InputEvent>,
    fast_touch_rx: mpsc::Receiver<qlink_proto::media::FastTouchDatagram>,
    discrete_seq: Arc<Mutex<DiscreteInputSequencer>>,
    audio_stream_tx: Arc<Mutex<Option<mpsc::Sender<bytes::Bytes>>>>,
    governor: Arc<Mutex<Governor>>,
    fec_ratio: Arc<Mutex<f32>>,
    idr_requested: Arc<std::sync::atomic::AtomicBool>,
    pacing_bitrate_kbps: Arc<AtomicU32>,
    pacing_fps: Arc<AtomicU32>,
    last_admitted: Arc<Mutex<Option<Instant>>>,
    rtt_baseline: Arc<Mutex<EpochRttBaseline>>,
    media_window: Arc<Mutex<(u64, u64)>>,
    last_idr_state: Arc<Mutex<Option<(Instant, usize)>>>,
    session_started: Instant,
    /// Phase 2.1: Dedicated persistent OS Micro-Pacer thread + 120ms/320ms RetransmitRing + NACK preemption.
    pacer: Arc<MicroPacer>,
    /// Phase 2.3: Negotiated DF-PMTU shard payload size (`1410B` on verified LAN, `1100B`/`1140B` fallback).
    max_shard_payload: Arc<AtomicUsize>,
    /// S1 live 16-bit capability mask mirrored from `SessionToolPermissions` for datagram gating
    /// (`0x24 NACK` -> `CAP_VIEW`, `0x23..0x27` -> `CAP_CONTROL`, `0x22` -> `CAP_MIC`).
    capability_mask: Arc<AtomicU32>,
    /// Phase 2.2: Persistent HMAC probe responder so Viewer's background Relay -> P2P promotion converges live.
    _probe_responder: Option<tokio::task::AbortHandle>,
    /// Retained Viewer signaled CandidateTrickle observer task.
    _trickle_tee: Option<tokio::task::AbortHandle>,
    /// Per-session Host OS network-change monitor pushing generation-tagged `CandidateUpdate`s.
    _netmon_handle: Option<tokio::task::AbortHandle>,
    host_cand_generation: Arc<AtomicU64>,
    /// P4: Inbound `0x06` BGP Assist decrypt & dispatch task.
    _assist_pump: Option<tokio::task::AbortHandle>,
    /// P4: Outbound `0x06` BGP Assist channel (mirrors Opus audio when Viewer signals cross-ISP/4G degradation).
    bgp_assist: Option<BgpAssistChannel>,
    /// Retained UDP relay grant so live hot-toggling `0x06` BGP Assist ON/OFF works with 0ms reconnect.
    assist_relay_backup: Option<qlink_net::mux::RelayRoute>,
    /// M2 automatic PCP / NAT-PMP / UPnP lease renewal guard (refreshes every 300s).
    _portmap_lease: Arc<Mutex<Option<PortMapLeaseGuard>>>,
    /// `[Phase A]` zero-overhead IETF `.sqlog` sampler (held until `HostPeer` drops).
    _qlog: Option<QlogSamplerHandle>,
    /// Node B3：接收 Viewer `0x24` (`NACK_FLAG_INVALIDATE_LTR`) 局部参考帧失效请求的 `frame_id`。
    ltr_invalidate_rx: mpsc::UnboundedReceiver<u32>,
    /// C1：每会话独立隔离的 QUIC 单环拥塞控制桥（多连接严禁共享）。
    cc_bridge: Option<Arc<qlink_net::congestion_cc::MediaCcBridge>>,
    /// Phase C (Node C2): 对端 `Hello.supports_sliding_rlnc_v1` 协商标志与独立滑窗编码器。
    supports_sliding_rlnc: Arc<AtomicBool>,
    rlnc_encoder: Arc<Mutex<SlidingRlncEncoder>>,
    /// Minimal-traffic Punch-Assist Bootstrap gate: true while pure relay is OFF and session is
    /// temporarily borrowing Hub 3479 strictly for QUIC control-plane PunchSync/SwitchPath until
    /// P2P promotes (0 video/audio bytes allowed over relay while armed).
    assist_bootstrap_only: Arc<AtomicBool>,
    /// RAII registry guard so `HostPeer::drop` cleans up the viewer session slot only if still current.
    _active_session_guard: Option<ActiveSessionCleanup>,
}

impl Drop for HostPeer {
    fn drop(&mut self) {
        if let Some(ref disarmed) = self._relay_race_disarmed {
            disarmed.store(true, AtomicOrdering::Release);
        }
        if let Some(h) = self._bg_relay_abort.take() {
            h.abort();
        }
        if let Ok(mut g) = self._cf_ws_bg.lock() {
            if let Some(bg) = g.take() {
                bg.disarm(Some(&self._mux));
            }
        }
        if let Some(h) = self._probe_responder.take() {
            h.abort();
        }
        if let Some(h) = self._trickle_tee.take() {
            h.abort();
        }
        if let Some(h) = self._netmon_handle.take() {
            h.abort();
        }
        if let Some(h) = self._assist_pump.take() {
            h.abort();
        }
    }
}

/// Clamps the inner QUIC `max_datagram_size` to the outer MASQUE HTTP/3 DATAGRAM budget
/// minus ~40B inner QUIC 1-RTT/DATAGRAM/AEAD overhead so outer MTU fallback to 1200 never
/// causes `SendDatagramError::TooLarge` on `0x12` RLNC or `0x11` RS-FEC shards.
#[inline]
fn clamp_quic_max_dgram_for_masque(raw_quic_max_dgram: usize, mux: &MuxHandle) -> usize {
    if let Some(masque_outer_budget) = mux.effective_masque_max_datagram_size() {
        raw_quic_max_dgram.min(masque_outer_budget.saturating_sub(40).max(560))
    } else {
        raw_quic_max_dgram
    }
}

fn compute_backlog_limit(
    route: RouteKind,
    hotspot_link: bool,
    kbps: u32,
    fps: u32,
    last_idr: Option<(Instant, usize)>,
    now: Instant,
) -> usize {
    let base = if route == RouteKind::LanDirect {
        (512 * 1024)
            .max((kbps as usize).saturating_mul(40) / 8)
            .min(2048 * 1024)
    } else {
        // Smooth ~32-40 ms wire-rate P-frame backlog budget (floor 112 KiB on P2P, up to 1280 KiB for
        // PC-to-PC 4K/Original 40-60M so large P-frames + RS-FEC never trip false backlog drops).
        let dynamic_32ms = ((kbps as usize).saturating_mul(32) / 8).clamp(112 * 1024, 1280 * 1024);
        match route {
            RouteKind::RelayBackup => dynamic_32ms.clamp(64 * 1024, 192 * 1024),
            _ if hotspot_link => dynamic_32ms.min(512 * 1024),
            _ => dynamic_32ms,
        }
    };
    let fps_clamped = fps.clamp(15, 240) as u64;
    let grace = Duration::from_millis(((2000 / fps_clamped).clamp(20, 65)) as u64);
    let max_cap = match route {
        RouteKind::RelayBackup => 256 * 1024,
        RouteKind::LanDirect => 2560 * 1024,
        _ if hotspot_link => 768 * 1024,
        _ => 1536 * 1024,
    };
    if let Some((idr_at, idr_bytes)) = last_idr {
        if now.saturating_duration_since(idr_at) <= grace {
            return base.max(idr_bytes.saturating_add(64 * 1024)).min(max_cap);
        }
    }
    base
}

fn compute_keyframe_backlog_limit(route: RouteKind, hotspot_link: bool, limit: usize) -> usize {
    match route {
        RouteKind::LanDirect => limit.max(3072 * 1024),
        RouteKind::RelayBackup => limit.saturating_mul(2).clamp(192 * 1024, 384 * 1024),
        _ if hotspot_link => limit.saturating_mul(3).clamp(384 * 1024, 960 * 1024),
        _ => limit.saturating_mul(4).clamp(448 * 1024, 2048 * 1024),
    }
}

/// Windowed RTT baseline scoped to `MuxHandle::path_epoch()`.
/// Replaces Quinn's lifetime-sticky `path.min_rtt` so Direct (5ms) -> Relay (45ms)
/// fallback resets baseline RTT immediately instead of permanently triggering 16ms/frame sleeps.
#[derive(Debug, Default)]
struct EpochRttBaseline {
    epoch: u64,
    /// Up to 10 one-second buckets `(bucket_start, min_rtt_in_bucket)` covering a 10s sliding window.
    buckets: std::collections::VecDeque<(Instant, Duration)>,
}

impl EpochRttBaseline {
    const WINDOW: Duration = Duration::from_secs(10);
    const BUCKET_SPAN: Duration = Duration::from_secs(1);

    fn observe_excess(&mut self, path_epoch: u64, rtt: Duration, now: Instant) -> Duration {
        if self.epoch != path_epoch {
            self.epoch = path_epoch;
            self.buckets.clear();
        }
        while self
            .buckets
            .front()
            .is_some_and(|(t, _)| now.saturating_duration_since(*t) > Self::WINDOW)
        {
            self.buckets.pop_front();
        }
        if !rtt.is_zero() {
            if let Some((start, min_d)) = self.buckets.back_mut() {
                if now.saturating_duration_since(*start) < Self::BUCKET_SPAN {
                    if rtt < *min_d {
                        *min_d = rtt;
                    }
                } else {
                    self.buckets.push_back((now, rtt));
                }
            } else {
                self.buckets.push_back((now, rtt));
            }
        }
        let baseline = self.buckets.iter().map(|(_, d)| *d).min().unwrap_or(rtt);
        rtt.saturating_sub(baseline)
    }
}

/// Computes per-frame FEC parity ratio without the legacy `>13_000B -> 12%` emergency IDR cliff.
/// Recovery/keyframe frames in emergency mode scale smoothly across `0.40..=0.75` by frame size,
/// loss proxy, and queue depth; normal P-frames remain bounded `<= 0.50`.
#[allow(clippy::too_many_arguments)]
fn compute_send_fec_ratio(
    route: RouteKind,
    frame_len: usize,
    is_recovery: bool,
    base_ratio: f32,
    wire_hint_kbps: u32,
    rtt_ms: f64,
    queued_bytes: usize,
    backlog_limit: usize,
) -> (f32, bool) {
    let base_ratio = if base_ratio.is_finite() {
        base_ratio.clamp(0.0, qlink_media::fec::MAX_NORMAL_PARITY_RATIO)
    } else {
        0.0
    };
    let wan_cellular_link = route != RouteKind::LanDirect && rtt_ms >= 25.0;
    let wifi_lan_link = route == RouteKind::LanDirect && rtt_ms >= 4.0;
    let emergency = route != RouteKind::LanDirect
        && ((wire_hint_kbps <= 650 && base_ratio >= 0.45) || base_ratio >= 0.50);
    let queue_ms = if backlog_limit > 0 {
        (queued_bytes as f64 / backlog_limit as f64) * 50.0
    } else {
        0.0
    };
    let est_loss_pct = if base_ratio >= 0.50 {
        28.0
    } else {
        (base_ratio / 1.8) * 100.0
    };

    let ratio = if is_recovery {
        if emergency {
            qlink_media::weak_link::Level::Emergency.recovery_parity(
                frame_len,
                base_ratio,
                est_loss_pct,
                queue_ms,
            )
        } else if route == RouteKind::LanDirect && base_ratio < 0.01 {
            if wifi_lan_link { 0.15 } else { 0.10 }
        } else if wire_hint_kbps <= 3_000 {
            if base_ratio >= 0.25 {
                qlink_media::weak_link::Level::Reduced.recovery_parity(
                    frame_len,
                    base_ratio,
                    est_loss_pct,
                    queue_ms,
                )
            } else {
                base_ratio.max(0.12).min(0.25)
            }
        } else if wan_cellular_link {
            base_ratio.max(0.22)
        } else {
            base_ratio.max(0.16)
        }
    } else if wan_cellular_link && wire_hint_kbps >= 6_000 {
        base_ratio.max(0.14)
    } else if wifi_lan_link && frame_len >= 4_000 {
        base_ratio.max(0.08)
    } else {
        base_ratio
    };
    (ratio, emergency)
}

#[derive(Clone)]
pub struct HostAudioSender {
    conn: quinn::Connection,
    stream_tx: Arc<Mutex<Option<mpsc::Sender<bytes::Bytes>>>>,
    bgp_assist: Option<BgpAssistChannel>,
    live_route: Arc<std::sync::atomic::AtomicU8>,
    hotspot_link: bool,
    fec_ratio: Arc<Mutex<f32>>,
    assist_bootstrap_only: Arc<AtomicBool>,
}

impl HostAudioSender {
    pub fn send_audio_packet(
        &self,
        kind: u8,
        seq: u32,
        timestamp_48k: u32,
        payload: &[u8],
    ) -> Result<()> {
        if self.assist_bootstrap_only.load(AtomicOrdering::Acquire)
            && route_from_u8(self.live_route.load(AtomicOrdering::Acquire)).is_relay()
        {
            return Ok(());
        }
        // Adaptive N+1 ADPCM XOR-FEC gating: zero extra overhead on clean wired LAN
        // (`LanDirect && !hotspot_link && fec == 0.0`), always enabled on phone hotspots,
        // lossy Wi-Fi LAN, IPv6 Direct, IPv4 P2P, 5G, and Relay!
        if kind == qlink_proto::media::MEDIA_AUDIO_ADPCM_FEC {
            let route = route_from_u8(self.live_route.load(AtomicOrdering::Acquire));
            let active_fec = self.fec_ratio.lock().map(|f| *f).unwrap_or(0.0);
            if route == RouteKind::LanDirect && !self.hotspot_link && active_fec < 0.01 {
                return Ok(());
            }
        }
        let hdr = qlink_proto::media::AudioPacketHeader {
            kind,
            seq,
            timestamp_48k,
        };
        let encoded = hdr.encode(payload);
        // Send ALL real-time audio packets (Opus, Opus XOR-FEC, and 20ms Stereo ADPCM ~968B)
        // over zero-HOL QUIC Datagrams so 3-8% Wi-Fi hotspot / 5G random packet drops never
        // stall audio behind reliable-stream retransmissions (`AudioTrack` underruns!).
        if let Some(ref assist) = self.bgp_assist {
            assist.mirror_datagram_if_active(&encoded);
        }
        match self.conn.send_datagram(encoded.clone()) {
            Ok(()) => Ok(()),
            Err(quinn::SendDatagramError::TooLarge) => {
                if let Some(tx) = self.stream_tx.lock().ok().and_then(|g| g.clone()) {
                    let _ = tx.try_send(encoded);
                    return Ok(());
                }
                Err(anyhow!("audio datagram too large and no fallback stream"))
            }
            Err(e) => Err(anyhow!(e)),
        }
    }
}

#[derive(Clone)]
pub struct HostVideoSender {
    conn: quinn::Connection,
    mux_handle: MuxHandle,
    fec_ratio: Arc<Mutex<f32>>,
    live_route: Arc<std::sync::atomic::AtomicU8>,
    hotspot_link: bool,
    pacing_bitrate_kbps: Arc<AtomicU32>,
    pacing_fps: Arc<AtomicU32>,
    last_admitted: Arc<Mutex<Option<Instant>>>,
    rtt_baseline: Arc<Mutex<EpochRttBaseline>>,
    media_window: Arc<Mutex<(u64, u64)>>,
    last_idr_state: Arc<Mutex<Option<(Instant, usize)>>>,
    session_started: Instant,
    pacer: Arc<MicroPacer>,
    max_shard_payload: Arc<AtomicUsize>,
    cc_bridge: Option<Arc<qlink_net::congestion_cc::MediaCcBridge>>,
    supports_sliding_rlnc: Arc<AtomicBool>,
    rlnc_encoder: Arc<Mutex<SlidingRlncEncoder>>,
    assist_bootstrap_only: Arc<AtomicBool>,
}

impl HostVideoSender {
    /// Per-session admitted bytes before and after packetization. Excludes
    /// dropped frames, retransmission, QUIC overhead and other viewers.
    pub fn take_media_window(&self) -> (u64, u64) {
        std::mem::take(&mut *self.media_window.lock().unwrap_or_else(|e| e.into_inner()))
    }

    /// Phase C (Node C2): Configures peer `Hello.supports_sliding_rlnc_v1` capability.
    pub fn set_sliding_rlnc_enabled(&self, enabled: bool) {
        let prev = self
            .supports_sliding_rlnc
            .swap(enabled, AtomicOrdering::AcqRel);
        if !enabled && prev {
            if let Ok(mut enc) = self.rlnc_encoder.lock() {
                enc.reset();
            }
        }
    }

    /// Real-time check combining peer negotiation and `QLINK_FEC_MODE=rs_block` Kill-Switch.
    #[inline]
    pub fn is_sliding_rlnc_enabled(&self) -> bool {
        self.supports_sliding_rlnc.load(AtomicOrdering::Acquire)
            && !qlink_proto::media::is_rlnc_disabled()
    }
    /// Updates live rate hints so non-LAN pacing & backlog ceiling adapt immediately to bitrate/FPS changes.
    pub fn set_rate_hints(&self, bitrate_kbps: u32, fps: u32) {
        self.pacing_bitrate_kbps
            .store(bitrate_kbps.clamp(500, qlink_proto::quality::MAX_BITRATE_KBPS), AtomicOrdering::Relaxed);
        let eff_fps = if fps >= qlink_proto::quality::UNLIMITED_FPS { 240 } else { fps.clamp(5, 240) };
        self.pacing_fps
            .store(eff_fps, AtomicOrdering::Relaxed);
    }

    /// The activity hint is shared only with this viewer's file connection.
    pub fn set_bulk_activity(&self, activity: Arc<qlink_media::link_coordinator::BulkActivity>) {
        self.pacer.set_bulk_activity(activity);
    }

    /// C1: Synchronizes single-loop wire rate budget (`kbps`) across `MediaFriendlyCc` and `MicroPacer`.
    pub fn sync_single_loop_cc_budget(&self, wire_kbps: u32) {
        if let Some(ref bridge) = self.cc_bridge {
            bridge.set_target_bitrate_kbps(wire_kbps);
        }
        self.pacer.sync_single_loop_budget_kbps(wire_kbps);
    }

    /// Sets the monotonic clock origin for application-to-QUIC handoff `send_ts_ms_low`.
    pub fn set_wire_clock_origin(&self, origin: Instant) {
        self.pacer.set_wire_clock_origin(origin);
    }

    /// Flushes stale unsent queued frames from `MicroPacer` on live quality tier switches (<300ms recovery).
    pub fn flush_pacer_stale(&self) -> usize {
        self.pacer.flush_stale_non_inflight()
    }

    pub fn pacer_stats(&self) -> PacerStats {
        self.pacer.stats()
    }

    pub fn max_shard_payload(&self) -> usize {
        self.max_shard_payload.load(AtomicOrdering::Relaxed)
    }

    /// Current bytes queued inside `quinn`'s outgoing datagram send buffer.
    pub fn queued_bytes(&self) -> usize {
        QUIC_DGRAM_SEND_BUF_BYTES.saturating_sub(self.conn.datagram_send_buffer_space())
    }

    pub fn pending_video_bytes(&self) -> Option<usize> {
        self.pacer.pending_sample().map(|(bytes, _)| bytes.saturating_add(self.queued_bytes()))
    }

    pub fn frame_age_limit(&self) -> Duration {
        let kbps = self.pacing_bitrate_kbps.load(AtomicOrdering::Relaxed);
        let fps = self.pacing_fps.load(AtomicOrdering::Relaxed);
        qlink_media::feedback::frame_age_limit(self.pending_video_bytes().unwrap_or(0), kbps, fps)
    }

    /// Current smoothed QUIC path RTT in milliseconds measured directly by the Host endpoint.
    pub fn rtt_ms(&self) -> f64 {
        self.conn.rtt().as_secs_f64() * 1000.0
    }

    pub fn current_route(&self) -> RouteKind {
        route_from_u8(self.live_route.load(AtomicOrdering::Acquire))
    }

    pub fn is_lan(&self) -> bool {
        self.current_route() == RouteKind::LanDirect
    }

    /// True when the active LAN path exhibits wireless/hotspot latency characteristics
    /// (shared dorm Wi-Fi or SoftAP hotspot rather than <2.5ms wired Gigabit Ethernet).
    pub fn is_wireless_lan(&self) -> bool {
        self.is_lan() && (self.hotspot_link || self.rtt_ms() >= 2.5)
    }

    pub fn is_hotspot_link(&self) -> bool {
        self.hotspot_link
    }

    /// Bytes queued in the QUIC datagram send buffer beyond which delta frames are dropped whole
    /// (the caller then forces an IDR).
    ///
    /// Includes a short post-IDR grace allowance (`<= 2` frame intervals) sized to the IDR just sent,
    /// eliminating the self-oscillating "IDR fills backlog -> P1 dropped -> immediate new IDR" storm!
    pub fn backlog_limit(&self) -> usize {
        let kbps = self.pacing_bitrate_kbps.load(AtomicOrdering::Relaxed);
        let fps = self.pacing_fps.load(AtomicOrdering::Relaxed);
        let last_idr = self.last_idr_state.lock().ok().and_then(|g| *g);
        compute_backlog_limit(
            self.current_route(),
            self.hotspot_link,
            kbps,
            fps,
            last_idr,
            Instant::now(),
        )
    }

    /// Returns `Ok(0)` when the frame was skipped (send backlog or PMTU dip); caller must force an IDR.
    pub async fn send_video_frame_paced(&self, frame: &[u8], meta: FrameMeta) -> Result<usize> {
        self.send_video_frame_v2_paced(frame, meta, FrameTelemetryV2::default())
            .await
    }

    /// Sends one compressed video frame with optional `0x11` v2 telemetry & extended capability flags
    /// through the dedicated OS `MicroPacer` thread (zero Tokio worker blocking + 120ms/320ms NACK cache!).
    pub async fn send_video_frame_v2_paced(
        &self,
        frame: &[u8],
        meta: FrameMeta,
        v2: FrameTelemetryV2,
    ) -> Result<usize> {
        if self.conn.close_reason().is_some() {
            return Err(anyhow!("QUIC connection closed"));
        }
        let route = self.current_route();
        if self.assist_bootstrap_only.load(AtomicOrdering::Acquire) && route.is_relay() {
            return Ok(0);
        }
        let mut queued = self.queued_bytes();
        let limit = self.backlog_limit();
        // QUIC can still have space while the relay path is already queuing.
        // Throttle only the excess cadence. An idle stream, IDR or normal
        // high-latency route without queue growth pays no additional delay.
        if !meta.keyframe && !route.is_lan() && queued < limit * 2 {
            let excess = self
                .rtt_baseline
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .observe_excess(
                    self.mux_handle.path_epoch(),
                    self.conn.rtt(),
                    Instant::now(),
                );
            if queued > limit / 2 || (route.is_relay() && excess >= Duration::from_millis(25)) {
                let fps = self.pacing_fps.load(AtomicOrdering::Relaxed).clamp(15, 240);
                let interval = Duration::from_micros(1_000_000 / u64::from(fps));
                let target = if excess >= Duration::from_millis(60) {
                    interval + interval / 4
                } else { interval };
                let last = *self.last_admitted.lock().unwrap_or_else(|e| e.into_inner());
                if let Some(t) = last {
                    let wait = target.saturating_sub(t.elapsed()).min(Duration::from_millis(16));
                    if !wait.is_zero() {
                        tokio::time::sleep(wait).await;
                        queued = self.queued_bytes();
                    }
                }
            }
        }
        // Gate both delta frames and runaway IDR floods, while keeping keyframe headroom well
        // above 48 KiB (160-384 KiB on P2P) so 1080p/1440p recovery IDRs never permanently deadlock!
        let keyframe_limit = compute_keyframe_backlog_limit(route, self.hotspot_link, limit);
        if (!meta.keyframe && queued > limit) || (meta.keyframe && queued > keyframe_limit) {
            qlink_media::metrics::emit_decision_trace(
                qlink_media::metrics::ControllerSource::BacklogGate,
                qlink_media::metrics::DecisionParam::FrameDropped,
                if meta.keyframe { 1.0 } else { 0.0 },
                queued as f64,
                if meta.keyframe {
                    "keyframe_backlog_exceeded"
                } else {
                    "pframe_backlog_exceeded"
                },
                qlink_media::metrics::DecisionContext {
                    rtt_ms: self.rtt_ms(),
                    queued_bytes: queued,
                    backlog_limit: if meta.keyframe { keyframe_limit } else { limit },
                    ..Default::default()
                },
            );
            return Ok(0);
        }
        let rtt_ms = self.conn.rtt().as_secs_f64() * 1000.0;
        let base_ratio = *self.fec_ratio.lock().unwrap_or_else(|e| e.into_inner());
        let wire_hint_kbps = self.pacing_bitrate_kbps.load(AtomicOrdering::Relaxed);
        let is_ltr_recovery = (v2.extra_flags & qlink_proto::media::FLAG_LTR_RECOVERY) != 0;
        let (ratio, emergency) = compute_send_fec_ratio(
            route,
            frame.len(),
            meta.keyframe || is_ltr_recovery,
            base_ratio,
            wire_hint_kbps,
            rtt_ms,
            queued,
            limit,
        );

        // Hybrid RLNC / RS-FEC (RFC 8681 + 5G burst resilience):
        // - Small/medium frames (<= 24 KiB, fitting within/near W=16) use `0x12` sliding-window RLNC
        //   for cross-frame 0-RTT repair.
        // - Large multi-window IDR keyframes & >24 KiB motion frames (and `FLAG_LTR_RECOVERY`) use
        //   full-frame `0x11` RS-FEC so 1440P/4K IDRs survive 15-45 consecutive 5G burst drops!
        let use_rlnc = self.is_sliding_rlnc_enabled()
            && !emergency
            && !is_ltr_recovery
            && frame.len() <= 24 * 1024;
        let target_mtu = self.max_shard_payload.load(AtomicOrdering::Relaxed);
        let raw_quic_max_dgram = self.conn.max_datagram_size().unwrap_or(1200);
        let effective_quic_max_dgram =
            clamp_quic_max_dgram_for_masque(raw_quic_max_dgram, &self.mux_handle);
        let shards = if use_rlnc {
            let mut enc = self.rlnc_encoder.lock().unwrap_or_else(|e| e.into_inner());
            enc.encode_frame_with_mtu(
                frame,
                meta,
                v2,
                ratio,
                target_mtu,
                effective_quic_max_dgram,
                Instant::now(),
            )
            .map_err(|e| anyhow!(e))?
        } else {
            if let Ok(mut enc) = self.rlnc_encoder.try_lock() {
                enc.reset();
            }
            // Reserve 28B v2 shard header + 12B QUIC RFC 9000 packet-number growth headroom (1B -> 4B PN)
            let quic_cap = effective_quic_max_dgram.saturating_sub(40) & !1;
            let effective_mtu = target_mtu.min(quic_cap).max(512);
            encode_frame_v2_with_mtu(frame, meta, v2, ratio, effective_mtu)
                .map_err(|e| anyhow!(e))?
        };
        let count = shards.len();
        let wire_bytes: usize = shards.iter().map(|s| s.len()).sum();

        let elapsed_ms = self.session_started.elapsed().as_millis() as u64;
        // On non-LAN P2P links, always route the first 2.5s through MicroPacer with a smooth
        // ramp-up cap (3.5 Mbps -> target bitrate) so initial IDR + FEC frames never flood
        // home-router / 5G uplink buffers into a 1000ms+ startup latency spike!
        let is_relay = route == RouteKind::RelayBackup;
        let startup_pacing = route != RouteKind::LanDirect && elapsed_ms < 500;
        // Fast zero-sleep path (M4):
        // - LAN direct only up to `LAN_DIRECT_BURST_SHARDS` (16 shards, ~21 KiB); larger 2K/3K/4K
        //   frames & IDRs always pass through MicroPacer (1.2-3.5ms) so Wi-Fi AP & mobile UDP
        //   buffers never overflow into tail-shard drops!
        // - Non-relay P2P tiny P-frames (<= 6 shards, ~7 KiB) bypass sleep when RTT < 40ms.
        let lan_burst_cap = if self.hotspot_link {
            qlink_media::pacer::HOTSPOT_DIRECT_BURST_SHARDS
        } else {
            qlink_media::pacer::LAN_DIRECT_BURST_SHARDS
        };
        let low_rtt_direct = self.pacer.is_queue_empty()
            && ((route == RouteKind::LanDirect && count <= lan_burst_cap)
                || (!is_relay
                    && !startup_pacing
                    && !meta.keyframe
                    && !self.hotspot_link
                    && count <= 4
                    && rtt_ms > 0.0
                    && rtt_ms < 25.0));
        let raw_wire_kbps = self.pacing_bitrate_kbps.load(AtomicOrdering::Relaxed);
        let wire_kbps = if startup_pacing {
            let progress = (elapsed_ms as f32 / 500.0).clamp(0.0, 1.0);
            let floor = if is_relay { 4_000.0 } else { 10_000.0 };
            let ramp_cap = (floor + progress * (raw_wire_kbps.saturating_sub(floor as u32) as f32)) as u32;
            raw_wire_kbps.min(ramp_cap.max(floor as u32))
        } else {
            raw_wire_kbps
        };

        // Preserve the existing pacing policy, including its ordinary-rate FEC
        // headroom. Emergency parity is selected per frame and is accounted in
        // actual datagram bytes; do not raise the path budget merely because a
        // single recovery frame has more parity.
        let fec_mult = 1.0 + f64::from(ratio.clamp(0.0, 0.50));
        let route_headroom = if route == RouteKind::LanDirect { 1.15 } else { 1.05 };
        let paced_wire_kbps = ((f64::from(wire_kbps) * fec_mult * route_headroom).round() as u32)
            .clamp(wire_kbps, 150_000);

        // Shadow-only estimate: application datagram bytes include FEC,
        // framing and padding, but exclude QUIC/IP/link headers. Use the
        // SAME pacing reference as MicroPacer, not the raw video-only hint.
        // In-flight bytes measure transit, not bytes awaiting handoff.
        if (meta.keyframe || meta.frame_id % 30 == 0) && tracing::enabled!(tracing::Level::DEBUG) {
            if let Some((pacer_bytes, head_age)) = self.pacer.pending_sample() {
                let kbps = self.pacer.effective_wire_budget_kbps(paced_wire_kbps);
                let bytes = queued.saturating_add(pacer_bytes).saturating_add(wire_bytes);
                let drain_ms = bytes as f64 * 8.0 / f64::from(kbps.max(1));
                let flight = self.cc_bridge.as_ref().map(|b| b.last_in_flight_bytes.load(AtomicOrdering::Relaxed));
                let cwnd = self.cc_bridge.as_ref().map(|b| b.last_cwnd_bytes.load(AtomicOrdering::Relaxed));
                tracing::debug!(
                    frame_id = meta.frame_id, keyframe = meta.keyframe,
                    coded_frame_bytes = frame.len(), app_overhead_bytes = wire_bytes.saturating_sub(frame.len()),
                    fec_target_ratio = ratio, emergency, low_rtt_direct,
                    pacer_bytes, pacer_head_us = head_age.as_micros() as u64,
                    quic_queued = queued, wire_bytes, video_hint_kbps = wire_hint_kbps,
                    paced_wire_kbps, kbps, drain_ms, ?flight, ?cwnd,
                    over_16ms = drain_ms > 16.0, over_32ms = drain_ms > 32.0,
                    over_48ms = drain_ms > 48.0, "video send budget sample"
                );
            }
        }

        if low_rtt_direct {
            // LAN & low-RTT direct P2P: populate RetransmitRing for 0x24 NACK rescue, then emit with
            // zero timer sleeps & 24-shard cooperative yields so concurrent control/input tasks never stall!
            self.pacer
                .record_lan_fast_frame(meta.frame_id, meta.keyframe, &shards, rtt_ms);
            let burst = 24usize;
            let origin = self.pacer.wire_clock_origin();
            for (idx, shard) in shards.into_iter().enumerate() {
                let shard = qlink_media::pacer::stamp_transport_handoff(shard, origin);
                match self.conn.send_datagram(shard) {
                    Ok(()) => {}
                    Err(quinn::SendDatagramError::TooLarge) => {
                        if use_rlnc {
                            if let Ok(mut enc) = self.rlnc_encoder.lock() {
                                enc.reset();
                            }
                        }
                        return Ok(0);
                    }
                    Err(e) => return Err(anyhow!(e)),
                }
                if count > burst && (idx + 1) % burst == 0 && idx + 1 < count {
                    tokio::task::yield_now().await;
                }
            }
        } else {
            // Cross-network P2P / large LAN IDR (>36 shards) / Hotspot / Relay: MicroPacer dispersion.
            if self.pacer.enqueue_frame_routed_checked_with_hotspot(
                meta.frame_id,
                meta.keyframe,
                shards,
                paced_wire_kbps,
                rtt_ms,
                route == RouteKind::LanDirect,
                is_relay,
                self.hotspot_link,
                self.pacing_fps.load(AtomicOrdering::Relaxed),
            ) == qlink_media::pacer::EnqueueOutcome::DroppedOverflow
            {
                if use_rlnc {
                    if let Ok(mut enc) = self.rlnc_encoder.lock() {
                        enc.reset();
                    }
                }
                return Ok(0);
            }
        }

        {
            *self.last_admitted.lock().unwrap_or_else(|e| e.into_inner()) = Some(Instant::now());
            let mut window = self.media_window.lock().unwrap_or_else(|e| e.into_inner());
            window.0 = window.0.saturating_add(frame.len() as u64);
            window.1 = window.1.saturating_add(wire_bytes as u64);
        }
        if meta.keyframe {
            if let Ok(mut g) = self.last_idr_state.lock() {
                *g = Some((Instant::now(), wire_bytes));
            }
            qlink_media::metrics::emit_decision_trace(
                qlink_media::metrics::ControllerSource::IdrLimiter,
                qlink_media::metrics::DecisionParam::IdrEmitted,
                0.0,
                wire_bytes as f64,
                "idr_sent_paced",
                qlink_media::metrics::DecisionContext {
                    rtt_ms,
                    queued_bytes: queued,
                    backlog_limit: keyframe_limit,
                    ..Default::default()
                },
            );
        }
        Ok(count)
    }
}

impl HostPeer {
    pub fn set_sliding_rlnc_enabled(&self, enabled: bool) {
        let prev = self
            .supports_sliding_rlnc
            .swap(enabled, AtomicOrdering::AcqRel);
        if !enabled && prev {
            if let Ok(mut enc) = self.rlnc_encoder.lock() {
                enc.reset();
            }
        }
    }

    #[inline]
    pub fn is_sliding_rlnc_enabled(&self) -> bool {
        self.supports_sliding_rlnc.load(AtomicOrdering::Acquire)
            && !qlink_proto::media::is_rlnc_disabled()
    }

    pub fn video_sender(&self) -> HostVideoSender {
        HostVideoSender {
            conn: self.conn.clone(),
            mux_handle: self._mux.clone(),
            fec_ratio: self.fec_ratio.clone(),
            live_route: self.live_route.clone(),
            hotspot_link: self.path.hotspot_link,
            pacing_bitrate_kbps: self.pacing_bitrate_kbps.clone(),
            pacing_fps: self.pacing_fps.clone(),
            last_admitted: self.last_admitted.clone(),
            rtt_baseline: self.rtt_baseline.clone(),
            media_window: self.media_window.clone(),
            last_idr_state: self.last_idr_state.clone(),
            session_started: self.session_started,
            pacer: self.pacer.clone(),
            max_shard_payload: self.max_shard_payload.clone(),
            cc_bridge: self.cc_bridge.clone(),
            supports_sliding_rlnc: self.supports_sliding_rlnc.clone(),
            rlnc_encoder: self.rlnc_encoder.clone(),
            assist_bootstrap_only: self.assist_bootstrap_only.clone(),
        }
    }

    pub fn current_route(&self) -> RouteKind {
        route_from_u8(self.live_route.load(AtomicOrdering::Acquire))
    }

    pub fn mux_handle(&self) -> MuxHandle {
        self._mux.clone()
    }

    pub fn pacer_stats(&self) -> PacerStats {
        self.pacer.stats()
    }

    pub fn max_shard_payload(&self) -> usize {
        self.max_shard_payload.load(AtomicOrdering::Relaxed)
    }

    /// Current bytes queued inside `quinn`'s outgoing datagram send buffer.
    pub fn queued_bytes(&self) -> usize {
        QUIC_DGRAM_SEND_BUF_BYTES.saturating_sub(self.conn.datagram_send_buffer_space())
    }

    /// Current smoothed QUIC path RTT in milliseconds measured directly by the Host endpoint.
    pub fn rtt_ms(&self) -> f64 {
        self.conn.rtt().as_secs_f64() * 1000.0
    }

    pub fn is_lan(&self) -> bool {
        self.current_route() == RouteKind::LanDirect
    }

    /// Returns the shared live 16-bit capability mask enforced by this peer's datagram receiver.
    pub fn capability_mask(&self) -> Arc<AtomicU32> {
        self.capability_mask.clone()
    }

    /// C1: Synchronizes single-loop wire rate budget (`kbps`) across `MediaFriendlyCc` and `MicroPacer`.
    pub fn sync_single_loop_cc_budget(&self, wire_kbps: u32) {
        if let Some(ref bridge) = self.cc_bridge {
            bridge.set_target_bitrate_kbps(wire_kbps);
        }
        self.pacer.sync_single_loop_budget_kbps(wire_kbps);
    }

    /// Live hot-toggle for `0x06` BGP Assist side-channel on Direct P2P (0ms disconnect).
    pub fn set_bgp_assist_opt_in(&self, enabled: bool) {
        if let Some(ref assist) = self.bgp_assist {
            assist.set_user_opt_in(enabled);
        }
        if !self.current_route().is_relay() {
            if enabled {
                if let Some(ref r) = self.assist_relay_backup {
                    self._mux.set_relay_route(Some(r.clone()));
                    let reg_mux = self._mux.clone();
                    let srv = r.server_addr;
                    let tok = r.session_token;
                    tokio::spawn(async move {
                        let _ = reg_mux.register_with_relay(srv, tok).await;
                    });
                }
            } else {
                self._mux.set_relay_route(None);
            }
        }
    }

    /// C1: Returns current monotonic path transition epoch from `MuxHandle`.
    pub fn path_epoch(&self) -> u64 {
        self._mux.path_epoch()
    }

    /// C1: Bumps CC bridge epoch, refreshes GSO `max_transmit_segments`, and resets pacing timeline.
    pub fn reset_path_cc_and_gso(&self) -> u64 {
        let ep = if let Some(ref bridge) = self.cc_bridge {
            bridge.bump_epoch()
        } else {
            self._mux.path_epoch()
        };
        let _ = self._mux.refresh_transmit_segments();
        self.pacer.reset_pacing_timeline();
        ep
    }

    /// C1: Accessor to this peer's isolated `MediaCcBridge` (for tests/diagnostics).
    pub fn cc_bridge(&self) -> Option<&Arc<qlink_net::congestion_cc::MediaCcBridge>> {
        self.cc_bridge.as_ref()
    }

    /// Resets Governor stale path memory after a Relay <-> P2P path promotion/failback.
    pub fn on_path_switched(&self, is_lan: bool, is_direct: bool) {
        if let Ok(mut g) = self.governor.lock() {
            g.on_path_switched(is_lan, is_direct);
            // Keep aggressive +50%/1.5s fast ramp strictly LAN-only so WAN/IPv6 promotion avoids sawtooths.
            g.set_fast_ramp(is_lan);
        }
        let _ = self.reset_path_cc_and_gso();
        qlink_media::metrics::emit_decision_trace(
            qlink_media::metrics::ControllerSource::PathMigration,
            qlink_media::metrics::DecisionParam::PathSwitched,
            if is_lan { 0.0 } else if is_direct { 1.0 } else { 2.0 },
            self.rtt_ms(),
            "host_peer_on_path_switched",
            qlink_media::metrics::DecisionContext {
                rtt_ms: self.rtt_ms(),
                ..Default::default()
            },
        );
    }

    /// Elapsed duration since this HostPeer session was established.
    pub fn session_elapsed(&self) -> Duration {
        self.session_started.elapsed()
    }

    /// Resets stale Governor backoff/ceiling state when the Viewer explicitly changes quality mid-session.
    pub fn on_manual_bitrate_change(&self, kbps: u32) {
        if let Ok(mut g) = self.governor.lock() {
            g.on_manual_target_change(kbps);
        }
    }

    /// Restores Governor state when a non-severe manual-mode backoff is intentionally suppressed.
    pub fn on_manual_hold(&self, kbps: u32) {
        if let Ok(mut g) = self.governor.lock() {
            g.on_manual_hold(kbps);
        }
    }

    /// Takes ownership of the 0-RTT unreliable absolute mouse datagram receiver (`0x23`),
    /// backed by a latest-wins `watch` channel carrying `(seq, x, y)` so newest motion is NEVER dropped.
    pub fn take_fast_mouse_rx(&mut self) -> watch::Receiver<Option<(u32, f32, f32)>> {
        let (_tx, dummy) = watch::channel(None);
        std::mem::replace(&mut self.fast_mouse_rx, dummy)
    }

    /// Takes ownership of the dedicated high-priority v2 input receiver fed by `Bi-Stream 2 (+10)`
    /// and ordered 0-RTT input datagrams (`0x25` relative mouse, `0x26` sub-detent wheel, `0x27` discrete keys/clicks).
    pub fn take_fast_input_rx(&mut self) -> mpsc::Receiver<InputEvent> {
        let (_tx, dummy) = mpsc::channel(1);
        std::mem::replace(&mut self.fast_input_rx, dummy)
    }

    /// Takes ownership of the 0-RTT native multi-touch datagram receiver (`0x2A`, `FastTouchDatagram`).
    pub fn take_fast_touch_rx(
        &mut self,
    ) -> mpsc::Receiver<qlink_proto::media::FastTouchDatagram> {
        let (_tx, dummy) = mpsc::channel(1);
        std::mem::replace(&mut self.fast_touch_rx, dummy)
    }

    /// Node B3：接管 `0x24` LTR 参考帧失效事件通道（供 Host `video_tx_task` 消费）。
    pub fn take_ltr_invalidate_rx(&mut self) -> mpsc::UnboundedReceiver<u32> {
        let (_tx, dummy) = mpsc::unbounded_channel();
        std::mem::replace(&mut self.ltr_invalidate_rx, dummy)
    }

    /// Returns a handler closure for `STREAM_INPUT_V2 (0x04)` to register with `qlink-tools`'s
    /// unified `accept_bi` dispatcher so tool streams and high-priority input streams never race.
    pub fn input_v2_handler(
        &self,
    ) -> Arc<dyn Fn(quinn::SendStream, quinn::RecvStream) + Send + Sync + 'static> {
        let tx = self.fast_input_tx.clone();
        let seq = self.discrete_seq.clone();
        Arc::new(move |send, mut recv| {
            let _ = send.set_priority(10);
            let tx = tx.clone();
            let seq = seq.clone();
            tokio::spawn(async move {
                let _keep_send_alive = send;
                while let Ok(Some(msg)) = read_control(&mut recv).await {
                    if let Some(ControlPayload::Input(ev)) = msg.payload {
                        let ready = {
                            let mut guard = seq.lock().unwrap_or_else(|e| e.into_inner());
                            guard.push_reliable(ev)
                        };
                        for out_ev in ready {
                            if tx.send(out_ev).await.is_err() {
                                return;
                            }
                        }
                    }
                }
            });
        })
    }

    /// Returns a handler closure for `STREAM_AUDIO_V2 (0x05)` to register with `qlink-tools`'s
    /// unified `accept_bi` dispatcher so Viewer audio runs on a dedicated priority +8 reliable stream.
    pub fn audio_v2_handler(
        &self,
    ) -> Arc<dyn Fn(quinn::SendStream, quinn::RecvStream) + Send + Sync + 'static> {
        let slot = self.audio_stream_tx.clone();
        Arc::new(move |mut send, _recv| {
            let _ = send.set_priority(8);
            let (tx, mut rx) = mpsc::channel::<bytes::Bytes>(16);
            if let Ok(mut g) = slot.lock() {
                *g = Some(tx);
            }
            let slot_cleanup = slot.clone();
            tokio::spawn(async move {
                let _keep_recv = _recv;
                while let Some(pkt) = rx.recv().await {
                    let len = pkt.len();
                    if len == 0 || len > 4096 {
                        continue;
                    }
                    let hdr = (len as u16).to_be_bytes();
                    if send.write_all(&hdr).await.is_err() || send.write_all(&pkt).await.is_err() {
                        break;
                    }
                }
                if let Ok(mut g) = slot_cleanup.lock() {
                    *g = None;
                }
            });
        })
    }

    /// Returns a decoupled cloneable audio sender that prefers high-priority `STREAM_AUDIO_V2 (+8)`
    /// when negotiated by the Viewer and falls back automatically to QUIC Datagram for legacy Viewers.
    pub fn audio_sender(&self) -> HostAudioSender {
        HostAudioSender {
            conn: self.conn.clone(),
            stream_tx: self.audio_stream_tx.clone(),
            bgp_assist: self.bgp_assist.clone(),
            live_route: self.live_route.clone(),
            hotspot_link: self.path.hotspot_link,
            fec_ratio: self.fec_ratio.clone(),
            assist_bootstrap_only: self.assist_bootstrap_only.clone(),
        }
    }

    /// Standalone acceptor for `STREAM_INPUT_V2 (0x04)` when `qlink-tools` is not mounted (e.g. unit/E2E tests).
    pub fn spawn_input_v2_acceptor(&self) -> tokio::task::JoinHandle<()> {
        let conn = self.conn.clone();
        let handler = self.input_v2_handler();
        tokio::spawn(async move {
            while let Ok((send, mut recv)) = conn.accept_bi().await {
                let handler = handler.clone();
                tokio::spawn(async move {
                    let mut tag = [0u8; 1];
                    if recv.read_exact(&mut tag).await.is_ok() && tag[0] == STREAM_INPUT_V2 {
                        handler(send, recv);
                    }
                });
            }
        })
    }

    pub fn close_handle(&self) -> HostPeerCloseHandle {
        HostPeerCloseHandle(self.conn.clone())
    }
    /// Sends one compressed video frame over QUIC Unreliable Datagrams with adaptive RS-FEC.
    /// Keyframes always receive a minimum 18% RS-FEC parity floor so the first frame / IDR
    /// survives transient Wi-Fi, 5G, or initial-burst packet loss in 0 RTT!
    pub fn send_video_frame(&self, frame: &[u8], meta: FrameMeta) -> Result<usize> {
        if self.assist_bootstrap_only.load(AtomicOrdering::Acquire) && self.current_route().is_relay() {
            return Ok(0);
        }
        self.send_video_frame_v2(frame, meta, FrameTelemetryV2::default())
    }

    pub fn send_video_frame_v2(
        &self,
        frame: &[u8],
        meta: FrameMeta,
        v2: FrameTelemetryV2,
    ) -> Result<usize> {
        if self.assist_bootstrap_only.load(AtomicOrdering::Acquire) && self.current_route().is_relay() {
            return Ok(0);
        }
        let base_ratio = *self.fec_ratio.lock().unwrap_or_else(|e| e.into_inner());
        let ratio = if meta.keyframe {
            base_ratio.max(0.18)
        } else {
            base_ratio
        };
        let target_mtu = self.max_shard_payload.load(AtomicOrdering::Relaxed);
        let raw_quic_max_dgram = self.conn.max_datagram_size().unwrap_or(1200);
        let effective_quic_max_dgram =
            clamp_quic_max_dgram_for_masque(raw_quic_max_dgram, &self._mux);
        let shards = if self.is_sliding_rlnc_enabled() {
            let mut enc = self.rlnc_encoder.lock().unwrap_or_else(|e| e.into_inner());
            enc.encode_frame_with_mtu(
                frame,
                meta,
                v2,
                ratio,
                target_mtu,
                effective_quic_max_dgram,
                Instant::now(),
            )
            .map_err(|e| anyhow!(e))?
        } else {
            if let Ok(mut enc) = self.rlnc_encoder.try_lock() {
                enc.reset();
            }
            // Reserve 28B v2 shard header + 12B QUIC RFC 9000 packet-number growth headroom (1B -> 4B PN)
            let quic_cap = effective_quic_max_dgram.saturating_sub(40) & !1;
            let effective_mtu = target_mtu.min(quic_cap).max(512);
            encode_frame_v2_with_mtu(frame, meta, v2, ratio, effective_mtu)
                .map_err(|e| anyhow!(e))?
        };
        let count = shards.len();
        let rtt_ms = self.conn.rtt().as_secs_f64() * 1000.0;
        let wire_kbps = self.pacing_bitrate_kbps.load(AtomicOrdering::Relaxed);
        self.pacer.enqueue_frame(
            meta.frame_id,
            meta.keyframe,
            shards,
            wire_kbps,
            rtt_ms,
            self.path.route == RouteKind::LanDirect,
        );
        Ok(count)
    }

    /// Sends one compressed video frame through the dedicated OS Micro-Pacer thread.
    pub async fn send_video_frame_paced(&self, frame: &[u8], meta: FrameMeta) -> Result<usize> {
        self.video_sender().send_video_frame_paced(frame, meta).await
    }

    /// Sends one low-latency audio datagram (Opus `0x20` or IMA-ADPCM `0x21`) over QUIC Datagram.
    pub fn send_audio_packet(
        &self,
        kind: u8,
        seq: u32,
        timestamp_48k: u32,
        payload: &[u8],
    ) -> Result<()> {
        if self.assist_bootstrap_only.load(AtomicOrdering::Acquire) && self.current_route().is_relay() {
            return Ok(());
        }
        let hdr = qlink_proto::media::AudioPacketHeader {
            kind,
            seq,
            timestamp_48k,
        };
        let encoded = hdr.encode(payload);
        if kind == qlink_proto::media::MEDIA_AUDIO_OPUS
            || kind == qlink_proto::media::MEDIA_AUDIO_OPUS_FEC
        {
            if let Some(ref assist) = self.bgp_assist {
                assist.mirror_datagram_if_active(&encoded);
            }
        }
        self.conn.send_datagram(encoded)?;
        Ok(())
    }

    pub fn take_idr_request(&self) -> bool {
        self.idr_requested
            .swap(false, std::sync::atomic::Ordering::AcqRel)
    }

    pub async fn send_control(&self, mut msg: ControlMessage) -> Result<()> {
        if let Some(ControlPayload::HostStatus(ref mut st)) = msg.payload {
            st.supports_relay_rollback = true;
        }
        if self.assist_bootstrap_only.load(AtomicOrdering::Acquire)
            && self.current_route().is_relay()
            && matches!(
                msg.payload,
                Some(
                    ControlPayload::Cursor(_)
                        | ControlPayload::Clipboard(_)
                        | ControlPayload::Telemetry(_)
                )
            )
        {
            return Ok(());
        }
        self.control_tx
            .send(msg)
            .await
            .map_err(|_| anyhow!("host control writer closed"))
    }

    /// Pushes a generation-tagged `CandidateUpdate` over Control Stream 0 to the Viewer so Host
    /// network changes or candidate refreshes wake Viewer's background promoter immediately.
    pub async fn send_candidate_update(
        &self,
        addrs: Vec<String>,
        nat_hint: u32,
        network_changed: bool,
        generation: u64,
    ) -> Result<()> {
        let effective_gen = if generation > 0 {
            self.host_cand_generation
                .fetch_max(generation, AtomicOrdering::AcqRel)
                .max(generation)
        } else {
            self.host_cand_generation
                .fetch_add(1, AtomicOrdering::AcqRel)
                .saturating_add(1)
        };
        self.send_control(ControlMessage {
            seq: 0,
            ts_ms: now_ms(),
            payload: Some(ControlPayload::CandidateUpdate(
                qlink_proto::control::CandidateUpdate {
                    addrs,
                    nat_hint,
                    network_changed,
                    generation: effective_gen,
                },
            )),
        })
        .await
    }

    pub async fn recv_control(&mut self) -> Option<ControlMessage> {
        self.control_rx.recv().await
    }

    /// Takes ownership of the incoming bidirectional remote microphone datagram channel (`0x22`).
    pub fn take_mic_rx(&mut self) -> mpsc::Receiver<crate::viewer::AudioDatagram> {
        let (_tx, dummy) = mpsc::channel(1);
        std::mem::replace(&mut self.mic_rx, dummy)
    }

    pub async fn recv_mic_packet(&mut self) -> Option<crate::viewer::AudioDatagram> {
        self.mic_rx.recv().await
    }

    pub fn set_dynamic_fec_floor(&self, floor: f32) {
        let clamped = floor.clamp(0.0, 0.50);
        if let Ok(mut g) = self.governor.lock() {
            g.set_fec_floor(clamped);
        }
        if let Ok(mut f) = self.fec_ratio.lock() {
            if *f < clamped {
                *f = clamped;
            }
        }
    }

    pub fn current_fec_ratio(&self) -> f32 {
        self.fec_ratio.lock().map(|f| *f).unwrap_or(0.0)
    }

    /// Updates send-side congestion controller from Viewer's TelemetryFeedback.
    /// `current_kbps` is the bitrate the encoder is using right now; in Auto mode (`is_auto == true`)
    /// the route-specific ceiling (LAN 40 / direct 24 / relay 12 Mbps) is applied, whereas explicit
    /// Manual presets (`is_auto == false`) honor `ceiling_kbps` up to 50 Mbps on Direct/LAN.
    pub fn apply_telemetry(
        &self,
        loss_percent: f32,
        rtt_ms: Option<f64>,
        ceiling_kbps: u32,
        current_kbps: u32,
        current_fps: u32,
        ceiling_fps: u32,
        is_auto: bool,
    ) -> GovernorDecision {
        let route = self.current_route();
        let effective_ceiling = if is_auto {
            let route_ceiling = auto_ceiling_for(
                route == RouteKind::LanDirect,
                route != RouteKind::RelayBackup,
            );
            ceiling_kbps.min(route_ceiling)
        } else if route == RouteKind::RelayBackup {
            ceiling_kbps.min(qlink_media::governor::AUTO_CEILING_KBPS)
        } else {
            ceiling_kbps
        };
        // A poisoned lock only means some worker panicked mid-update. The Governor is a
        // heuristic controller that re-syncs from `current_kbps` below, so recovering the
        // inner state is strictly better than taking the whole session down with it.
        let mut g = self.governor.lock().unwrap_or_else(|e| e.into_inner());
        g.sync_current(current_kbps);
        let decision = g.observe(
            loss_percent,
            rtt_ms,
            effective_ceiling,
            current_fps,
            ceiling_fps,
            true,
            route == RouteKind::LanDirect,
            Instant::now(),
        );
        drop(g);
        let prev_fec = {
            let mut f = self.fec_ratio.lock().unwrap_or_else(|e| e.into_inner());
            let prev = *f;
            *f = decision.fec_parity_ratio;
            prev
        };
        let dec_ctx = qlink_media::metrics::DecisionContext {
            rtt_ms: rtt_ms.unwrap_or(0.0),
            loss_percent,
            ..Default::default()
        };
        if (decision.fec_parity_ratio - prev_fec).abs() >= 0.005 {
            qlink_media::metrics::emit_decision_trace(
                qlink_media::metrics::ControllerSource::Governor,
                qlink_media::metrics::DecisionParam::FecRatio,
                f64::from(prev_fec),
                f64::from(decision.fec_parity_ratio),
                "governor_fec_update",
                dec_ctx,
            );
        }
        if let Some(next_kbps) = decision.bitrate_kbps {
            if next_kbps != current_kbps {
                qlink_media::metrics::emit_decision_trace(
                    qlink_media::metrics::ControllerSource::Governor,
                    qlink_media::metrics::DecisionParam::BitrateKbps,
                    f64::from(current_kbps),
                    f64::from(next_kbps),
                    "governor_observe_bitrate",
                    dec_ctx,
                );
            }
        }
        decision
    }

    pub fn on_manual_fps_reset(&self) {
        if let Ok(mut g) = self.governor.lock() {
            g.on_manual_fps_reset();
        }
    }

    pub fn close(&self) {
        self.conn.close(0u32.into(), b"host closed");
    }
}

pub struct HostAgentConfig {
    pub hub_ws_url: String,
    pub hostname: String,
    pub os_name: String,
    pub p2p_grace: Duration,
}

#[derive(Clone, Default)]
pub struct HostAgentCallbacks {
    pub on_remote_power: Option<Arc<dyn Fn(String) + Send + Sync>>,
    pub on_force_disconnect: Option<Arc<dyn Fn(ForceDisconnect) + Send + Sync>>,
}

/// Runs the Host agent signaling loop and delivers every accepted E2EE `HostPeer` on `peer_tx`.
pub async fn run_host_agent(
    identity: DeviceIdentity,
    cfg: HostAgentConfig,
    peer_tx: mpsc::Sender<HostPeer>,
) -> Result<()> {
    run_host_agent_with_callbacks(identity, cfg, peer_tx, HostAgentCallbacks::default()).await
}

/// Runs the Host agent signaling loop with an optional callback for out-of-band `RemotePower`
/// (`"shutdown"` | `"reboot"`) commands pushed by Hub while the Host is online without an active Viewer.
pub async fn run_host_agent_with_power(
    identity: DeviceIdentity,
    cfg: HostAgentConfig,
    peer_tx: mpsc::Sender<HostPeer>,
    on_remote_power: Option<Arc<dyn Fn(String) + Send + Sync>>,
) -> Result<()> {
    run_host_agent_with_callbacks(
        identity,
        cfg,
        peer_tx,
        HostAgentCallbacks {
            on_remote_power,
            on_force_disconnect: None,
        },
    )
    .await
}

/// Runs the Host agent signaling loop with callbacks for out-of-band `RemotePower` and
/// Hub-authoritative `ForceDisconnect` revocation/eviction notifications.
pub async fn run_host_agent_with_callbacks(
    identity: DeviceIdentity,
    cfg: HostAgentConfig,
    peer_tx: mpsc::Sender<HostPeer>,
    callbacks: HostAgentCallbacks,
) -> Result<()> {
    let session_registry = session_registry_for_host(identity.public_key_bytes());
    let hub_control_revoked = Arc::new(AtomicBool::new(false));
    let mut attempt: u32 = 0;
    loop {
        if peer_tx.is_closed() {
            return Ok(());
        }
        let started = Instant::now();
        match run_host_once(
            &identity,
            &cfg,
            &peer_tx,
            &callbacks,
            &session_registry,
            &hub_control_revoked,
        )
        .await
        {
            Ok(()) if peer_tx.is_closed() => return Ok(()),
            Ok(()) => {
                // Unexpected clean EOF of signaling channel while Host is still alive -> reconnect!
                tracing::warn!("Host signaling stream ended unexpectedly; reconnecting");
            }
            Err(e) => {
                tracing::warn!(error = %e, "Host signaling disconnected; reconnecting");
            }
        }
        if started.elapsed() >= Duration::from_secs(30) {
            attempt = 0;
        }
        let base_ms: u64 = match attempt {
            0 => 1_500,
            1 => 3_000,
            2 => 6_000,
            3 => 12_000,
            _ => 20_000,
        };
        attempt = attempt.saturating_add(1);
        let jitter_pct = (rand::random::<u8>() % 41) as i64 - 20; // ±20% jitter
        let delay_ms = ((base_ms as i64) * (100 + jitter_pct) / 100).max(800) as u64;
        tokio::time::sleep(Duration::from_millis(delay_ms)).await;
    }
}

async fn run_host_once(
    identity: &DeviceIdentity,
    cfg: &HostAgentConfig,
    peer_tx: &mpsc::Sender<HostPeer>,
    callbacks: &HostAgentCallbacks,
    session_registry: &ActiveViewerSessionRegistry,
    hub_control_revoked: &Arc<AtomicBool>,
) -> Result<()> {
    let (sig_tx, mut sig_rx) = connect_signaling(&cfg.hub_ws_url).await?;

    let ts = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs();
    let sign_msg = format!("REGISTER:{}:{}", identity.device_id, ts);
    let sig = identity.sign(sign_msg.as_bytes());
    sig_tx
        .send(SignalEnvelope::wrap(SignalBody::RegisterHost(
            RegisterHost {
                device_id: identity.device_id.clone(),
                public_key: identity.public_key_bytes().to_vec(),
                hostname: cfg.hostname.clone(),
                os_name: cfg.os_name.clone(),
                timestamp_unix: ts,
                signature: sig.to_vec(),
                protocol_version: qlink_proto::control::QLINK_PROTOCOL_VERSION_V3,
            },
        )))
        .await?;

    let mut stun_plan = StunPlan::registered(&cfg.hub_ws_url, "");
    let pending_grants: Arc<Mutex<HashMap<String, oneshot::Sender<Option<RelayGrant>>>>> =
        Arc::new(Mutex::new(HashMap::new()));
    let ws_relays: Arc<Mutex<HashMap<String, mpsc::Sender<Vec<u8>>>>> =
        Arc::new(Mutex::new(HashMap::new()));
    let trickle_routes: Arc<Mutex<HashMap<String, mpsc::Sender<TrickleUpdate>>>> =
        Arc::new(Mutex::new(HashMap::new()));

    let mut netmon_rx = qlink_net::netmon::subscribe_network_changes();
    let mut net_probe_deadline: Option<(tokio::time::Instant, u64)> = None;

    loop {
        let probe_sleep = async {
            if let Some((dl, _)) = net_probe_deadline {
                tokio::time::sleep_until(dl).await;
            } else {
                std::future::pending::<()>().await;
            }
        };
        let evt = tokio::select! {
            maybe = sig_rx.recv() => match maybe {
                Some(e) => e,
                None => return Err(anyhow!("signaling receiver closed")),
            },
            res = netmon_rx.recv() => {
                if let Ok(nc) = res {
                    // OS network/interface switch or Modern Standby resume: actively ping the
                    // signaling socket and force fast reconnect in 3.5s if no Pong arrives.
                    let before_rx = sig_tx.last_rx_ms();
                    let ts_ms = SystemTime::now()
                        .duration_since(UNIX_EPOCH)
                        .unwrap_or_default()
                        .as_millis() as u64;
                    let _ = sig_tx
                        .send(SignalEnvelope::wrap(SignalBody::Ping(
                            qlink_proto::signaling::Ping { ts_ms },
                        )))
                        .await;
                    tracing::info!(
                        seq = nc.seq,
                        source = ?nc.source,
                        "Host netmon detected interface change; probing signaling liveness"
                    );
                    net_probe_deadline = Some((
                        tokio::time::Instant::now() + Duration::from_millis(3500),
                        before_rx,
                    ));
                }
                continue;
            }
            _ = probe_sleep => {
                if let Some((_, before_rx)) = net_probe_deadline.take() {
                    if sig_tx.last_rx_ms() == before_rx {
                        return Err(anyhow!("signaling dead after OS network/power change"));
                    }
                }
                continue;
            }
        };
        match evt {
            SignalClientEvent::Disconnected => return Err(anyhow!("signaling closed")),
            SignalClientEvent::WsRelayDatagram { session_id, data } => {
                let tx_opt = ws_relays
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .get(&session_id)
                    .cloned();
                if let Some(tx) = tx_opt {
                    let _ = tx.try_send(data);
                }
            }
            SignalClientEvent::Message(env) => match env.body {
                Some(SignalBody::RegisterAck(ack)) => {
                    if !ack.ok {
                        return Err(anyhow!("hub rejected host registration: {}", ack.error));
                    }
                    // Reset any prior Hub revocation latch upon fresh registration; if bound with
                    // `allow_control=false`, Hub immediately sends `AllowControlSync(false)`.
                    hub_control_revoked.store(false, AtomicOrdering::Release);
                    // Keep the signaling reader available for connection requests and
                    // heartbeats. Lookups run concurrently inside the session gatherer.
                    stun_plan = StunPlan::registered(&cfg.hub_ws_url, &ack.stun_addr);
                    tracing::info!(
                        device_id = %identity.device_id,
                        local_only = stun_plan.local_only(),
                        "Host registered online with Qlink Hub"
                    );
                }
                Some(SignalBody::ConnectResponse(resp)) => {
                    if let Some(tx) = pending_grants
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .remove(&resp.session_id)
                    {
                        let _ = tx.send(resp.relay_grant);
                    }
                }
                Some(SignalBody::CandidateTrickle(t)) => {
                    let tx_opt = trickle_routes
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .get(&t.session_id)
                        .cloned();
                    if let Some(tx) = tx_opt {
                        let _ = tx.try_send(TrickleUpdate::from_proto(t));
                    }
                }
                Some(SignalBody::RemotePower(rp)) => {
                    let action = rp.action.trim().to_ascii_lowercase();
                    tracing::info!(
                        action = %action,
                        requester = %rp.requester_device_id,
                        "Received out-of-band RemotePower command from Hub signaling"
                    );
                    if let Some(cb) = &callbacks.on_remote_power {
                        cb(action);
                    }
                }
                Some(SignalBody::ForceDisconnect(fd)) => {
                    let target_viewer = fd.viewer_device_id.trim();
                    let evicted = if target_viewer.is_empty() {
                        let n = session_registry.evict_all();
                        ws_relays.lock().unwrap_or_else(|e| e.into_inner()).clear();
                        pending_grants.lock().unwrap_or_else(|e| e.into_inner()).clear();
                        trickle_routes.lock().unwrap_or_else(|e| e.into_inner()).clear();
                        n
                    } else {
                        session_registry.evict_viewer(target_viewer)
                    };
                    if fd.revoke_control {
                        hub_control_revoked.store(true, AtomicOrdering::Release);
                    }
                    tracing::warn!(
                        reason = %fd.reason,
                        viewer = %fd.viewer_device_id,
                        revoke_control = fd.revoke_control,
                        evicted,
                        "Received ForceDisconnect from Hub signaling"
                    );
                    if let Some(cb) = &callbacks.on_force_disconnect {
                        cb(fd);
                    }
                }
                Some(SignalBody::AllowControlSync(sync)) => {
                    hub_control_revoked.store(!sync.allow_control, AtomicOrdering::Release);
                    tracing::info!(
                        allow_control = sync.allow_control,
                        "Synchronized Hub allow_control policy on Host"
                    );
                }
                Some(SignalBody::ConnectRequest(req)) => {
                    if hub_control_revoked.load(AtomicOrdering::Acquire) {
                        let _ = sig_tx
                            .send(SignalEnvelope::wrap(SignalBody::ConnectResponse(
                                ConnectResponse {
                                    session_id: req.session_id,
                                    accepted: false,
                                    error: "该设备已关闭远程控制权限".into(),
                                    host_public_key: Vec::new(),
                                    candidates: Vec::new(),
                                    relay_grant: None,
                                },
                            )))
                            .await;
                        continue;
                    }
                    // Do NOT evict prior active sessions here before `accept_peer_session` completes
                    // viewer_pubkey / self-control / probe_key validation and accepts the request!
                    let (grant_tx, grant_rx) = oneshot::channel();
                    pending_grants
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .insert(req.session_id.clone(), grant_tx);
                    let (trickle_tx, trickle_rx) = mpsc::channel::<TrickleUpdate>(64);
                    trickle_routes
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .insert(req.session_id.clone(), trickle_tx);
                    let (abort_tx, abort_rx) = oneshot::channel::<tokio::task::AbortHandle>();
                    let id = identity.clone();
                    let sig = sig_tx.clone();
                    let out = peer_tx.clone();
                    let grace = cfg.p2p_grace;
                    let stun = stun_plan.clone();
                    let relays_map = ws_relays.clone();
                    let trickle_map = trickle_routes.clone();
                    let grants_map = pending_grants.clone();
                    let reg_clone = session_registry.clone();
                    let accept_handle = tokio::spawn(async move {
                        if let Err(e) = accept_peer_session(
                            id,
                            req,
                            stun,
                            sig,
                            grant_rx,
                            trickle_rx,
                            relays_map,
                            trickle_map,
                            grants_map,
                            reg_clone,
                            abort_rx,
                            grace,
                            out,
                        )
                        .await
                        {
                            tracing::warn!(error = %e, "Failed to establish incoming peer session");
                        }
                    })
                    .abort_handle();
                    let _ = abort_tx.send(accept_handle);
                }
                _ => {}
            },
        }
    }
}

#[allow(clippy::too_many_arguments)]
async fn accept_peer_session(
    identity: DeviceIdentity,
    req: ConnectRequest,
    stun_plan: StunPlan,
    sig_tx: qlink_net::signaling::SignalSender,
    grant_rx: oneshot::Receiver<Option<RelayGrant>>,
    remote_trickle_rx: mpsc::Receiver<TrickleUpdate>,
    ws_relays: Arc<Mutex<HashMap<String, mpsc::Sender<Vec<u8>>>>>,
    trickle_routes: Arc<Mutex<HashMap<String, mpsc::Sender<TrickleUpdate>>>>,
    pending_grants: Arc<Mutex<HashMap<String, oneshot::Sender<Option<RelayGrant>>>>>,
    session_registry: ActiveViewerSessionRegistry,
    self_abort_rx: oneshot::Receiver<tokio::task::AbortHandle>,
    p2p_grace: Duration,
    peer_tx: mpsc::Sender<HostPeer>,
) -> Result<()> {
    // Ensure pending_grants & trickle_routes are always cleaned up even if validation rejects early.
    struct PendingGrantGuard {
        pending_grants: Arc<Mutex<HashMap<String, oneshot::Sender<Option<RelayGrant>>>>>,
        session_id: String,
    }
    impl Drop for PendingGrantGuard {
        fn drop(&mut self) {
            self.pending_grants
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .remove(&self.session_id);
        }
    }
    let _pending_grant_guard = PendingGrantGuard {
        pending_grants: pending_grants.clone(),
        session_id: req.session_id.clone(),
    };
    let mut ws_relay_guard: Option<SessionRouteGuard> = Some(SessionRouteGuard {
        ws_relays: ws_relays.clone(),
        trickle_routes: trickle_routes.clone(),
        session_id: req.session_id.clone(),
    });
    let viewer_pubkey: [u8; 32] = req
        .viewer_public_key
        .clone()
        .try_into()
        .map_err(|_| anyhow!("invalid viewer public key"))?;
    let canon = |s: &str| -> String {
        s.chars()
            .filter(|c| !c.is_whitespace() && *c != '-')
            .flat_map(|c| c.to_uppercase())
            .collect()
    };
    if viewer_pubkey == identity.public_key_bytes()
        || canon(&req.viewer_device_id) == canon(&identity.device_id)
    {
        let _ = sig_tx
            .send(SignalEnvelope::wrap(SignalBody::ConnectResponse(
                ConnectResponse {
                    session_id: req.session_id.clone(),
                    accepted: false,
                    error: "不能远程控制本机设备".into(),
                    host_public_key: Vec::new(),
                    candidates: Vec::new(),
                    relay_grant: None,
                },
            )))
            .await;
        return Err(anyhow!("self-control connection rejected at host"));
    }
    let probe_key: [u8; 32] = req
        .probe_key
        .clone()
        .try_into()
        .map_err(|_| anyhow!("invalid 32-byte probe_key"))?;

    let (mux_sock, mux_handle, mut channels) = bind_mux_socket(0)?;
    mux_handle.set_probe_key(probe_key);
    if !stun_plan.local_only() {
        mux_handle.enable_tun_bypass();
    }

    if req.session_id.len() == 16 {
        let mut sid16 = [0u8; 16];
        sid16.copy_from_slice(req.session_id.as_bytes());
        mux_handle.set_ws_relay(Some(qlink_net::mux::WsRelayRoute {
            sig_tx: sig_tx.clone(),
            session_id_16: sid16,
            virtual_peer: RELAY_VIRTUAL_PEER_V4,
        }));
        ws_relays
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(req.session_id.clone(), mux_handle.ws_inbound_sender());
    }

    let cc_bridge = Arc::new(qlink_net::congestion_cc::MediaCcBridge::new());
    let local_wireless = qlink_net::nic::is_primary_interface_wireless_or_cellular();
    let initial_ack_profile = if local_wireless {
        AckPathProfile::HalfDuplexWirelessOrCellular
    } else {
        AckPathProfile::DirectLowLatency
    };
    let server_cfg = if req.tools_only {
        identity.quic_bulk_server_config_with_mtu_and_profile_and_cc(
            Some(viewer_pubkey),
            1200,
            Some(cc_bridge.clone()),
        )?
    } else {
        identity.quic_server_config_for_profile_with_cc(
            Some(viewer_pubkey),
            initial_ack_profile,
            Some(cc_bridge.clone()),
        )?
    };
    let runtime = Arc::new(quinn::TokioRuntime);
    let endpoint = quinn::Endpoint::new_with_abstract_socket(
        qlink_net::mux::mux_endpoint_config(),
        Some(server_cfg),
        Arc::new(mux_sock),
        runtime,
    )?;

    // Send instant physical NIC candidates (LAN + Public IPv6) immediately with 0ms STUN/UPnP wait;
    // stream STUN + UPnP candidates asynchronously via bidirectional CandidateTrickle.
    let (instant_candidates, local_ips) = gather_instant_candidates(mux_handle.local_addr().port());
    let has_lan_candidates = req.candidates.iter().chain(instant_candidates.iter()).any(|c| {
        matches!(
            c.kind_enum(),
            qlink_proto::signaling::CandidateKind::LanV4
                | qlink_proto::signaling::CandidateKind::LanV6
        )
    });
    let allow_loopback_cands = stun_plan.local_only()
        || req
            .candidates
            .iter()
            .any(|c| c.addr.parse::<SocketAddr>().is_ok_and(|sa| sa.ip().is_loopback()));
    let same_lan_possible =
        qlink_net::nic::same_lan_subnet_possible(&instant_candidates, &req.candidates);
    let seen_viewer_direct = Arc::new(Mutex::new(
        req.candidates
            .iter()
            .filter(|c| c.kind_enum().is_free_direct_or_p2p())
            .filter_map(|c| c.addr.parse::<SocketAddr>().ok())
            .collect::<Vec<_>>(),
    ));
    let (race_trickle_tx, race_trickle_rx) = mpsc::channel::<TrickleUpdate>(64);
    let trickle_seen_ref = seen_viewer_direct.clone();
    struct AbortHandleOnDrop(Option<tokio::task::AbortHandle>);
    impl Drop for AbortHandleOnDrop {
        fn drop(&mut self) {
            if let Some(h) = self.0.take() {
                h.abort();
            }
        }
    }
    let mut trickle_tee_guard = AbortHandleOnDrop(Some(
        tokio::spawn(async move {
            let mut rx = remote_trickle_rx;
            while let Some(upd) = rx.recv().await {
                if let Ok(mut guard) = trickle_seen_ref.lock() {
                    for c in &upd.candidates {
                        if c.kind_enum().is_free_direct_or_p2p() {
                            if let Ok(sa) = c.addr.parse::<SocketAddr>() {
                                if !guard.contains(&sa) {
                                    guard.push(sa);
                                }
                            }
                        }
                    }
                }
                let _ = race_trickle_tx.try_send(upd);
            }
        })
        .abort_handle(),
    ));

    // Reply to Viewer with our instant candidates & public key.
    sig_tx
        .send(SignalEnvelope::wrap(SignalBody::ConnectResponse(
            ConnectResponse {
                session_id: req.session_id.clone(),
                accepted: true,
                error: String::new(),
                host_public_key: identity.public_key_bytes().to_vec(),
                candidates: instant_candidates,
                relay_grant: None,
            },
        )))
        .await?;

    // Supersede unfinished attempts only after validation. Desktop handover keeps the prior transport.
    // Key by cryptographic `derive_device_id(&viewer_pubkey)` so signaling & direct LAN sessions
    // for the same viewer share the exact same slot and malformed requests never kill live peers.
    let reg_viewer_id = qlink_net::identity::derive_device_id(&viewer_pubkey);
    if let Some(evicted_sid) = session_registry.reserve(
        &reg_viewer_id,
        req.tools_only,
        req.session_id.clone(),
        !req.tools_only,
    ) {
        pending_grants
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(&evicted_sid);
    }
    // Install cleanup before the first cancellation point after reservation.
    let active_session_guard = ActiveSessionCleanup {
        registry: session_registry.clone(),
        viewer_device_id: reg_viewer_id.clone(),
        tools_only: req.tools_only,
        session_id: req.session_id.clone(),
    };
    if let Ok(my_abort) = self_abort_rx.await {
        session_registry.attach_handshake_abort(
            &reg_viewer_id,
            req.tools_only,
            &req.session_id,
            my_abort,
        );
    }

    let local_nat_hint = Arc::new(AtomicU32::new(0));
    let host_portmap_lease: Arc<Mutex<Option<PortMapLeaseGuard>>> = Arc::new(Mutex::new(None));
    let mut local_trickle_rx =
        stun_plan.spawn(mux_handle.clone(), channels.stun_rx, local_ips);
    let local_trickle_abort = {
        let sig_trickle = sig_tx.clone();
        let sid_trickle = req.session_id.clone();
        let viewer_id_trickle = req.viewer_device_id.clone();
        let nat_slot = local_nat_hint.clone();
        let lease_slot = host_portmap_lease.clone();
        tokio::spawn(async move {
            while let Some(mut upd) = local_trickle_rx.recv().await {
                if let Some(n) = upd.nat_hint {
                    nat_slot.store(n.to_hint(), AtomicOrdering::Relaxed);
                }
                if let Some(pm) = upd.port_mapping.take() {
                    if let Ok(mut g) = lease_slot.lock() {
                        *g = Some(PortMapLeaseGuard::spawn(pm, None));
                    }
                }
                let proto = upd.into_proto(sid_trickle.clone(), viewer_id_trickle.clone());
                let _ = sig_trickle
                    .send(SignalEnvelope::wrap(SignalBody::CandidateTrickle(proto)))
                    .await;
            }
        })
        .abort_handle()
    };

    // Both Hub implementations acknowledge the selected relay mode (Some = UDP,
    // None = WebSocket). A timeout is not an acknowledgement: guessing WS here
    // can strand the Viewer on UDP when the grant echo arrives after 40ms.
    let relay_grant = await_relay_grant(grant_rx).await?;
    // Trickle Hub `0x05` QAD observed public IP:port to Viewer immediately when learned
    // so symmetric/CGNAT punching converges even if public STUNs time out on mobile networks.
    let qad_trickle_abort = if relay_grant.is_some() && !req.force_relay {
        let qad_mux = mux_handle.clone();
        let qad_sig = sig_tx.clone();
        let qad_sid = req.session_id.clone();
        let qad_viewer = req.viewer_device_id.clone();
        Some(
            tokio::spawn(async move {
                let mut last_sent: Option<SocketAddr> = None;
                for _ in 0..80 {
                    if let Some(obs) = qad_mux.relay_observed_addr() {
                        if last_sent != Some(obs) {
                            last_sent = Some(obs);
                            let kind = match obs {
                                SocketAddr::V4(_) => qlink_proto::signaling::CandidateKind::SrflxV4,
                                SocketAddr::V6(_) => {
                                    qlink_proto::signaling::CandidateKind::PublicV6
                                }
                            };
                            let upd = TrickleUpdate {
                                candidates: vec![qlink_proto::signaling::Candidate::new(
                                    kind,
                                    obs.to_string(),
                                )],
                                nat_hint: None,
                                end_of_candidates: false,
                                port_mapping: None,
                            };
                            let proto = upd.into_proto(qad_sid.clone(), qad_viewer.clone());
                            let _ = qad_sig
                                .send(SignalEnvelope::wrap(SignalBody::CandidateTrickle(proto)))
                                .await;
                        }
                    }
                    tokio::time::sleep(Duration::from_millis(40)).await;
                }
            })
            .abort_handle(),
        )
    } else {
        None
    };

    // C3: 500ms parallel race between self-hosted HTTP/3 MASQUE CONNECT-UDP and CF WS relay
    // (governed in real time by `QLINK_RELAY_MODE`: auto / ws_only / udp_legacy).
    let sid16: Option<[u8; 16]> = (req.session_id.len() == 16).then(|| {
        let mut arr = [0u8; 16];
        arr.copy_from_slice(req.session_id.as_bytes());
        arr
    });
    struct BgRelayCleanupGuard {
        disarmed: Arc<AtomicBool>,
        abort_handle: Option<tokio::task::AbortHandle>,
        mux_handle: MuxHandle,
        cf_ws_bg_slot: Arc<Mutex<Option<CfWsBackgroundDial>>>,
        cf_relay_slot: Arc<Mutex<Option<CfRelayHandle>>>,
        masque_relay_slot: Arc<Mutex<Option<MasqueRelayHandle>>>,
        active: bool,
    }
    impl BgRelayCleanupGuard {
        fn disarm_cf_ws(&self) {
            if let Some(bg) = self
                .cf_ws_bg_slot
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .take()
            {
                bg.disarm(Some(&self.mux_handle));
            }
            self.mux_handle.set_ws_relay(None);
            *self.cf_relay_slot.lock().unwrap_or_else(|e| e.into_inner()) = None;
        }
        fn disarm_cf_ws_and_task(&mut self) {
            self.disarmed.store(true, AtomicOrdering::Release);
            if let Some(h) = self.abort_handle.take() {
                h.abort();
            }
            self.disarm_cf_ws();
        }
        fn disarm_all(&mut self) {
            self.disarm_cf_ws_and_task();
            self.mux_handle.set_masque_relay(None);
            *self
                .masque_relay_slot
                .lock()
                .unwrap_or_else(|e| e.into_inner()) = None;
        }
        fn into_peer_parts(mut self) -> (Option<Arc<AtomicBool>>, Option<tokio::task::AbortHandle>) {
            self.active = false;
            (Some(self.disarmed.clone()), self.abort_handle.take())
        }
    }
    impl Drop for BgRelayCleanupGuard {
        fn drop(&mut self) {
            if self.active {
                self.disarm_all();
            }
        }
    }

    let host_allow_pure_relay = !relay_grant.as_ref().is_some_and(|g| g.assist_only);
    let host_has_edge_free_relay = relay_grant
        .as_ref()
        .is_some_and(|g| !g.relay_tls_addr.trim().is_empty());
    let host_signal_ws_backup = if host_allow_pure_relay {
        sid16.map(|s16| qlink_net::mux::WsRelayRoute {
            sig_tx: sig_tx.clone(),
            session_id_16: s16,
            virtual_peer: RELAY_VIRTUAL_PEER_V4,
        })
    } else {
        None
    };
    // Clear Aliyun signaling WS whenever pure relay is disallowed OR CF edge relay is granted
    // so `mux_handle.has_ws_relay()` never masks an undialed CF Workers WS during Two-Round P2P!
    if !host_allow_pure_relay || host_has_edge_free_relay {
        mux_handle.set_ws_relay(None);
    }
    let masque_relay_slot: Arc<Mutex<Option<MasqueRelayHandle>>> = Arc::new(Mutex::new(None));
    let cf_relay_slot: Arc<Mutex<Option<CfRelayHandle>>> = Arc::new(Mutex::new(None));
    let cf_ws_bg_slot: Arc<Mutex<Option<CfWsBackgroundDial>>> = Arc::new(Mutex::new(None));
    let relay_race_disarmed = Arc::new(AtomicBool::new(false));
    let trusted_relay_grant_origin = sig_tx.relay_grants_trusted();
    let relay_mode_now;
    // CF Edge Relay Escalation Gate: NEVER prematurely dial CF Workers WS before the Two-Round
    // × 5-Attempt (10 total) hole-punch state machine completes! Only pre-dial upfront when
    // `force_relay` is requested (or for non-CF paid MASQUE).
    let bg_relay_abort = if req.force_relay {
        let prepared_relay = prepare_relay_race(
            &mux_handle,
            relay_grant.as_ref(),
            sid16,
            'h',
            host_allow_pure_relay,
            trusted_relay_grant_origin,
        )
        .await;
        relay_mode_now = prepared_relay.mode;
        *masque_relay_slot.lock().unwrap_or_else(|e| e.into_inner()) = prepared_relay.masque;
        *cf_relay_slot.lock().unwrap_or_else(|e| e.into_inner()) = prepared_relay.cf_ws;
        *cf_ws_bg_slot.lock().unwrap_or_else(|e| e.into_inner()) = prepared_relay.cf_ws_bg;
        None
    } else if host_allow_pure_relay && !host_has_edge_free_relay {
        if !has_lan_candidates {
            let prepared_relay = prepare_relay_race(
                &mux_handle,
                relay_grant.as_ref(),
                sid16,
                'h',
                host_allow_pure_relay,
                trusted_relay_grant_origin,
            )
            .await;
            relay_mode_now = prepared_relay.mode;
            *masque_relay_slot.lock().unwrap_or_else(|e| e.into_inner()) = prepared_relay.masque;
            *cf_relay_slot.lock().unwrap_or_else(|e| e.into_inner()) = prepared_relay.cf_ws;
            *cf_ws_bg_slot.lock().unwrap_or_else(|e| e.into_inner()) = prepared_relay.cf_ws_bg;
            None
        } else {
            relay_mode_now = relay_mode_from_env();
            let bg_mux = mux_handle.clone();
            let bg_grant = relay_grant.clone();
            let bg_disarmed = relay_race_disarmed.clone();
            let bg_masque_slot = masque_relay_slot.clone();
            let bg_cf_slot = cf_relay_slot.clone();
            let bg_cf_ws_bg_slot = cf_ws_bg_slot.clone();
            Some(
                tokio::spawn(async move {
                    let prepared = prepare_relay_race(
                        &bg_mux,
                        bg_grant.as_ref(),
                        sid16,
                        'h',
                        host_allow_pure_relay,
                        trusted_relay_grant_origin,
                    )
                    .await;
                    if bg_disarmed.load(AtomicOrdering::Acquire) {
                        if let Some(bg) = prepared.cf_ws_bg {
                            bg.disarm(Some(&bg_mux));
                        }
                        bg_mux.set_masque_relay(None);
                        bg_mux.set_ws_relay(None);
                        return;
                    }
                    *bg_masque_slot.lock().unwrap_or_else(|e| e.into_inner()) = prepared.masque;
                    *bg_cf_slot.lock().unwrap_or_else(|e| e.into_inner()) = prepared.cf_ws;
                    *bg_cf_ws_bg_slot.lock().unwrap_or_else(|e| e.into_inner()) = prepared.cf_ws_bg;
                    if bg_disarmed.load(AtomicOrdering::Acquire) {
                        if let Some(bg) = bg_cf_ws_bg_slot
                            .lock()
                            .unwrap_or_else(|e| e.into_inner())
                            .take()
                        {
                            bg.disarm(Some(&bg_mux));
                        }
                        bg_mux.set_masque_relay(None);
                        bg_mux.set_ws_relay(None);
                        *bg_cf_slot.lock().unwrap_or_else(|e| e.into_inner()) = None;
                        *bg_masque_slot.lock().unwrap_or_else(|e| e.into_inner()) = None;
                    }
                })
                .abort_handle(),
            )
        }
    } else {
        relay_mode_now = relay_mode_from_env();
        None
    };
    let mut bg_relay_guard = BgRelayCleanupGuard {
        disarmed: relay_race_disarmed,
        abort_handle: bg_relay_abort,
        mux_handle: mux_handle.clone(),
        cf_ws_bg_slot: cf_ws_bg_slot.clone(),
        cf_relay_slot: cf_relay_slot.clone(),
        masque_relay_slot: masque_relay_slot.clone(),
        active: true,
    };

    // Pre-register UDP Relay immediately in background ONLY when pure relay is allowed
    // (`host_allow_pure_relay && !req.force_relay && !relay_mode_now.is_ws_only()`).
    // Under `assist_only` (`!host_allow_pure_relay`), skip completely so we never arm
    // `set_relay_route(Some(...))` or duplicate the single rhythmic t=0 QAD ping sent by
    // `race_free_first_with_trickle`.
    let pre_reg_handle = if host_allow_pure_relay && !req.force_relay && !relay_mode_now.is_ws_only()
    {
        relay_grant.as_ref().map(|grant| {
            let reg_mux = mux_handle.clone();
            let reg_addr_spec = grant.relay_udp_addr.clone();
            let reg_token = grant.session_token.clone();
            tokio::spawn(async move {
                if let (Some(server_addr), Ok(token)) = (
                    qlink_net::connector::resolve_relay_addr(&reg_addr_spec).await,
                    <[u8; 16]>::try_from(reg_token.as_slice()),
                ) {
                    if reg_mux.relay_route().is_none() {
                        reg_mux.set_relay_route(Some(qlink_net::mux::RelayRoute {
                            server_addr,
                            session_token: token,
                            virtual_peer: RELAY_VIRTUAL_PEER_V4,
                        }));
                    }
                    for _ in 0..2 {
                        let _ = reg_mux.register_with_relay(server_addr, token).await;
                        tokio::time::sleep(Duration::from_millis(15)).await;
                    }
                }
            })
            .abort_handle()
        })
    } else {
        None
    };

    // Symmetric Convergence: run P2P hole-punching CONCURRENTLY with `endpoint.accept()`!
    // If Viewer already won P2P (or fell back to WS Relay) and sent its QUIC Initial while Host's
    // PONG was lost on the wire, Host accepts immediately in 0ms instead of hanging 4.5s and path-splitting!
    let local_hotspot = qlink_net::nic::local_on_phone_hotspot();
    let probe_responder_handle: Option<tokio::task::AbortHandle>;
    let (won, conn, qlog_handle) = {
        enum RaceOrAccept {
            EarlyConn(quinn::Connection, AckPathProfile),
            RaceDone(WonPath),
        }
        let outcome = {
            // Connection-time hole-punch assist (`!req.force_relay`) always runs in lockstep for fast
            // 0ms port prediction + Birthday punching; persistent in-session BGP Assist is strictly gated
            // on `req.relay_assist` below once P2P converges!
            let host_allow_pure_relay = !relay_grant.as_ref().is_some_and(|g| g.assist_only);
            let host_punch_assist = !req.force_relay;
            let has_assist_udp_bootstrap = !host_allow_pure_relay
                && !host_has_edge_free_relay
                && !req.force_relay
                && relay_mode_from_env().allows_udp_legacy()
                && relay_grant
                    .as_ref()
                    .is_some_and(|g| !g.relay_udp_addr.trim().is_empty() && g.session_token.len() == 16);
            let effective_grace = if p2p_grace.is_zero() {
                Duration::ZERO
            } else if !req.force_relay && host_has_edge_free_relay {
                // Full Two-Round × 5-Attempt (1.2s Round 1 + 1.8s Round 2 = 3.0s) before CF escalation.
                p2p_grace.min(TWO_ROUND_DEFAULT_BUDGET)
            } else if has_assist_udp_bootstrap {
                // 0-1.1s pure 0-byte direct race first so LAN/IPv6/Cone P2P converge with 0 bytes
                // on Hub, then escalate swiftly to <40 KiB control-only Punch-Assist Bootstrap!
                p2p_grace.min(Duration::from_millis(1100))
            } else if !host_allow_pure_relay && !req.force_relay {
                p2p_grace.max(Duration::from_millis(6500))
            } else if req.relay_assist && !req.force_relay {
                p2p_grace.max(Duration::from_millis(1200))
            } else {
                p2p_grace
            };
            let race_fut = race_free_first_with_trickle(
                &mux_handle,
                &mut channels.probe_rx,
                probe_key,
                &req.candidates,
                Some(race_trickle_rx),
                Some(seen_viewer_direct.clone()),
                relay_grant.as_ref(),
                req.force_relay,
                host_punch_assist,
                host_allow_pure_relay,
                effective_grace,
                local_nat_hint,
            );
            tokio::pin!(race_fut);
            loop {
                tokio::select! {
                    incoming = endpoint.accept() => {
                        let Some(inc) = incoming else {
                            return Err(anyhow!("QUIC endpoint closed during race"));
                        };
                        let inc_remote = unwrap_v4_mapped(inc.remote_address());
                        let inc_ack_profile = if inc_remote == RELAY_VIRTUAL_PEER_V4 {
                            // In `assist_only` Punch-Assist Bootstrap on a wired host, keep
                            // `DirectLowLatency` instead of locking EarlyConn into
                            // `HalfDuplexWirelessOrCellular` before `SwitchPath` promotes!
                            if !host_allow_pure_relay && !local_wireless {
                                AckPathProfile::DirectLowLatency
                            } else {
                                AckPathProfile::HalfDuplexWirelessOrCellular
                            }
                        } else {
                            let inc_is_lan = match inc_remote {
                                SocketAddr::V4(v4) => v4.ip().is_private() || v4.ip().is_loopback(),
                                SocketAddr::V6(v6) => !qlink_net::nic::is_public_v6(*v6.ip()),
                            };
                            infer_ack_path_profile(
                                inc_is_lan,
                                false,
                                local_hotspot && !inc_is_lan,
                                local_wireless,
                            )
                        };
                        let accept_res = if !req.tools_only && inc_ack_profile != initial_ack_profile {
                            if let Ok(updated_cfg) = identity.quic_server_config_for_profile_with_cc(
                                Some(viewer_pubkey),
                                inc_ack_profile,
                                Some(cc_bridge.clone()),
                            ) {
                                match inc.accept_with(Arc::new(updated_cfg)) {
                                    Ok(connecting) => connecting.await,
                                    Err(e) => Err(e),
                                }
                            } else {
                                Err(quinn::ConnectionError::LocallyClosed)
                            }
                        } else {
                            inc.await
                        };
                        match accept_res {
                            Ok(c) => break RaceOrAccept::EarlyConn(c, inc_ack_profile),
                            Err(e) => {
                                tracing::debug!(error = %e, "Early QUIC accept failed; continuing race");
                            }
                        }
                    }
                    race_res = &mut race_fut => {
                        match race_res {
                            Ok(won_path) => break RaceOrAccept::RaceDone(won_path),
                            Err(e)
                                if should_escalate_to_cf_edge_relay(
                                    true,
                                    host_has_edge_free_relay,
                                    req.force_relay,
                                ) =>
                            {
                                tracing::info!(
                                    session_id = %req.session_id,
                                    error = %e,
                                    "Host: all 10 direct/assist hole-punch attempts failed; escalating to CF Workers E2EE WS edge relay"
                                );
                                if let (Some(grant), Some(s16)) = (relay_grant.as_ref(), sid16) {
                                    match connect_cf_ws_relay(
                                        &grant.relay_tls_addr,
                                        'h',
                                        Duration::from_millis(2500),
                                        mux_handle.ws_inbound_sender(),
                                        Some(mux_handle.clone()),
                                    )
                                    .await
                                    {
                                        Ok(cf_handle) => {
                                            mux_handle.set_relay_route(None);
                                            mux_handle.set_ws_relay(Some(
                                                qlink_net::mux::WsRelayRoute {
                                                    sig_tx: cf_handle.sender.clone(),
                                                    session_id_16: s16,
                                                    virtual_peer: RELAY_VIRTUAL_PEER_V4,
                                                },
                                            ));
                                            *cf_relay_slot
                                                .lock()
                                                .unwrap_or_else(|err| err.into_inner()) =
                                                Some(cf_handle);
                                            break RaceOrAccept::RaceDone(WonPath {
                                                route: RouteKind::RelayBackup,
                                                peer_addr: RELAY_VIRTUAL_PEER_V4,
                                                rtt_ms: 0.0,
                                                hotspot_link: local_hotspot,
                                            });
                                        }
                                        Err(cf_err) => {
                                            tracing::warn!(
                                                error = %cf_err,
                                                allow_pure_relay = host_allow_pure_relay,
                                                "Host CF Workers edge WS relay escalation dial failed"
                                            );
                                            if host_allow_pure_relay && !grant.assist_only {
                                                let mut armed_udp = false;
                                                if relay_mode_now.allows_udp_legacy() {
                                                    if let (Some(server_addr), Ok(token)) = (
                                                        qlink_net::connector::resolve_relay_addr(
                                                            &grant.relay_udp_addr,
                                                        )
                                                        .await,
                                                        <[u8; 16]>::try_from(
                                                            grant.session_token.as_slice(),
                                                        ),
                                                    ) {
                                                        mux_handle.set_ws_relay(
                                                            host_signal_ws_backup.clone(),
                                                        );
                                                        mux_handle.set_relay_route(Some(
                                                            qlink_net::mux::RelayRoute {
                                                                server_addr,
                                                                session_token: token,
                                                                virtual_peer: RELAY_VIRTUAL_PEER_V4,
                                                            },
                                                        ));
                                                        for _ in 0..3 {
                                                            let _ = mux_handle
                                                                .register_with_relay(
                                                                    server_addr,
                                                                    token,
                                                                )
                                                                .await;
                                                            tokio::time::sleep(
                                                                Duration::from_millis(20),
                                                            )
                                                            .await;
                                                        }
                                                        armed_udp = true;
                                                        tracing::warn!(
                                                            relay = %server_addr,
                                                            "Host CF edge WS dial failed with allow_pure_relay=true; downgrading to Aliyun UDP relay"
                                                        );
                                                    }
                                                }
                                                if armed_udp {
                                                    break RaceOrAccept::RaceDone(WonPath {
                                                        route: RouteKind::RelayBackup,
                                                        peer_addr: RELAY_VIRTUAL_PEER_V4,
                                                        rtt_ms: 0.0,
                                                        hotspot_link: local_hotspot,
                                                    });
                                                }
                                                if let Some(ws_bk) = host_signal_ws_backup.clone() {
                                                    mux_handle.set_relay_route(None);
                                                    mux_handle.set_ws_relay(Some(ws_bk));
                                                    break RaceOrAccept::RaceDone(WonPath {
                                                        route: RouteKind::RelayBackup,
                                                        peer_addr: RELAY_VIRTUAL_PEER_V4,
                                                        rtt_ms: 0.0,
                                                        hotspot_link: local_hotspot,
                                                    });
                                                }
                                            }
                                            return Err(e);
                                        }
                                    }
                                }
                                return Err(e);
                            }
                            Err(e) => {
                                return Err(e);
                            }
                        }
                    }
                }
            }
        };

        // Phase 2.2: Keep persistent HMAC probe responder running for the entire session lifetime
        // so both initial race convergence AND background Relay -> P2P promotion work seamlessly!
        probe_responder_handle = Some(
            qlink_net::migration::spawn_probe_responder(
                mux_handle.clone(),
                channels.probe_rx,
                probe_key,
            )
            .abort_handle(),
        );

        if let Some(h) = pre_reg_handle {
            h.abort();
        }
        // An early relay handshake must not silence candidates still needed by
        // the viewer to promote this session. Direct/forced routes finish immediately.
        let relay_bootstrap = match &outcome {
            RaceOrAccept::EarlyConn(c, _) => unwrap_v4_mapped(c.remote_address()) == RELAY_VIRTUAL_PEER_V4,
            RaceOrAccept::RaceDone(path) => path.route == RouteKind::RelayBackup,
        };
        crate::finish_discovery(relay_bootstrap && !req.force_relay, move || {
            if let Some(h) = qad_trickle_abort {
                h.abort();
            }
            local_trickle_abort.abort();
        });
        match outcome {
            RaceOrAccept::EarlyConn(c, early_ack_profile) => {
                let actual_remote = unwrap_v4_mapped(c.remote_address());
                let route = if actual_remote == RELAY_VIRTUAL_PEER_V4 {
                    RouteKind::RelayBackup
                } else {
                    match actual_remote {
                        SocketAddr::V4(v4) if v4.ip().is_private() || v4.ip().is_loopback() => {
                            RouteKind::LanDirect
                        }
                        SocketAddr::V6(v6) if qlink_net::nic::is_public_v6(*v6.ip()) => {
                            RouteKind::Ipv6Direct
                        }
                        SocketAddr::V6(_) => RouteKind::LanDirect,
                        SocketAddr::V4(_) => RouteKind::Ipv4P2p,
                    }
                };
                if route != RouteKind::RelayBackup {
                    bg_relay_guard.disarm_all();
                    mux_handle.set_relay_route(None);
                    ws_relay_guard.take();
                } else {
                    match mux_handle.last_relay_rx_kind() {
                        RELAY_RX_MASQUE => {
                            bg_relay_guard.disarm_cf_ws_and_task();
                            ws_relay_guard.take();
                        }
                        RELAY_RX_WS => {
                            mux_handle.set_masque_relay(None);
                            *masque_relay_slot.lock().unwrap_or_else(|e| e.into_inner()) = None;
                            mux_handle.set_relay_route(None);
                        }
                        RELAY_RX_UDP => {
                            bg_relay_guard.disarm_all();
                            ws_relay_guard.take();
                        }
                        _ => {}
                    }
                }
                tracing::info!(
                    session_id = %req.session_id,
                    route = route.label(),
                    peer = %actual_remote,
                    ?early_ack_profile,
                    "Host early-accepted Viewer QUIC handshake during race (zero path-split!)"
                );
                let qlog_handle =
                    spawn_qlog_sampler(&c, "host", &req.session_id, early_ack_profile);
                (
                    WonPath {
                        route,
                        peer_addr: actual_remote,
                        rtt_ms: c.rtt().as_secs_f64() * 1000.0,
                        hotspot_link: local_hotspot,
                    },
                    c,
                    qlog_handle,
                )
            }
            RaceOrAccept::RaceDone(mut won_path) => {
                // Refresh ServerConfig AckFrequencyConfig for the winning path before `accept()`.
                let won_hotspot = won_path.hotspot_link
                    && !(won_path.route == RouteKind::LanDirect
                        && won_path.rtt_ms > 0.0
                        && won_path.rtt_ms < 4.0);
                let won_ack_profile = infer_ack_path_profile(
                    won_path.route == RouteKind::LanDirect,
                    won_path.route == RouteKind::RelayBackup,
                    won_hotspot,
                    local_wireless,
                );
                if won_ack_profile != initial_ack_profile {
                    let updated_res = if req.tools_only {
                        identity.quic_bulk_server_config_with_mtu_and_profile_and_cc(
                            Some(viewer_pubkey),
                            1200,
                            Some(cc_bridge.clone()),
                        )
                    } else {
                        identity.quic_server_config_for_profile_with_cc(
                            Some(viewer_pubkey),
                            won_ack_profile,
                            Some(cc_bridge.clone()),
                        )
                    };
                    if let Ok(updated_cfg) = updated_res {
                        endpoint.set_server_config(Some(updated_cfg));
                    }
                }
                // Pre-arm UDP Relay registration (when a UDP RelayGrant exists) even if P2P won,
                // so if Viewer's direct QUIC stalls and hot-falls back to UDP Relay at 3.2s, Host
                // is already registered and accepts the fallback handshake in 1 RTT!
                // Never re-arm Aliyun UDP when pure relay is disallowed and CF edge relay is active.
                if !(host_allow_pure_relay && relay_mode_now.is_ws_only())
                    && !(!host_allow_pure_relay && host_has_edge_free_relay)
                    && !(won_path.route == RouteKind::RelayBackup
                        && mux_handle.has_ws_relay()
                        && !host_allow_pure_relay)
                {
                    if let Some(ref grant) = relay_grant {
                        if !grant.assist_only || req.relay_assist || !req.force_relay {
                            if let (Some(server_addr), Ok(token)) = (
                                qlink_net::connector::resolve_relay_addr(&grant.relay_udp_addr)
                                    .await,
                                <[u8; 16]>::try_from(grant.session_token.as_slice()),
                            ) {
                                if mux_handle.relay_route().is_none() {
                                    mux_handle.set_relay_route(Some(
                                        qlink_net::mux::RelayRoute {
                                            server_addr,
                                            session_token: token,
                                            virtual_peer: RELAY_VIRTUAL_PEER_V4,
                                        },
                                    ));
                                }
                                let _ = mux_handle.register_with_relay(server_addr, token).await;
                            }
                        }
                    }
                }
                // Wait for Viewer QUIC handshake while keeping armed relays ready; if direct won
                // the probe race (so CF edge WS wasn't dialed yet) and no direct QUIC arrives
                // within 2.2s, lazily escalate Host to CF edge WS so asymmetric QUIC fallback converges!
                let incoming = if won_path.route != RouteKind::RelayBackup
                    && host_has_edge_free_relay
                    && !req.force_relay
                    && !mux_handle.has_ws_relay()
                {
                    match tokio::time::timeout(Duration::from_millis(2200), endpoint.accept()).await
                    {
                        Ok(inc) => inc.ok_or_else(|| anyhow!("QUIC endpoint closed"))?,
                        Err(_) => {
                            if let (Some(grant), Some(s16)) = (relay_grant.as_ref(), sid16) {
                                if let Ok(cf_handle) = connect_cf_ws_relay(
                                    &grant.relay_tls_addr,
                                    'h',
                                    Duration::from_millis(2500),
                                    mux_handle.ws_inbound_sender(),
                                    Some(mux_handle.clone()),
                                )
                                .await
                                {
                                    mux_handle.set_relay_route(None);
                                    mux_handle.set_ws_relay(Some(qlink_net::mux::WsRelayRoute {
                                        sig_tx: cf_handle.sender.clone(),
                                        session_id_16: s16,
                                        virtual_peer: RELAY_VIRTUAL_PEER_V4,
                                    }));
                                    *cf_relay_slot
                                        .lock()
                                        .unwrap_or_else(|e| e.into_inner()) = Some(cf_handle);
                                    tracing::info!(
                                        session_id = %req.session_id,
                                        "Host: no direct QUIC arrived within 2.2s; armed CF edge WS fallback"
                                    );
                                }
                            }
                            tokio::time::timeout(Duration::from_millis(7800), endpoint.accept())
                                .await
                                .map_err(|_| anyhow!("timed out waiting for Viewer QUIC handshake"))?
                                .ok_or_else(|| anyhow!("QUIC endpoint closed"))?
                        }
                    }
                } else {
                    tokio::time::timeout(Duration::from_secs(10), endpoint.accept())
                        .await
                        .map_err(|_| anyhow!("timed out waiting for Viewer QUIC handshake"))?
                        .ok_or_else(|| anyhow!("QUIC endpoint closed"))?
                };
                let c = incoming.await.map_err(|e| anyhow!(e))?;
                let actual_remote = unwrap_v4_mapped(c.remote_address());
                let effective_ack_profile = if actual_remote == RELAY_VIRTUAL_PEER_V4 {
                    won_path.route = RouteKind::RelayBackup;
                    won_path.peer_addr = RELAY_VIRTUAL_PEER_V4;
                    match mux_handle.last_relay_rx_kind() {
                        RELAY_RX_MASQUE => {
                            bg_relay_guard.disarm_cf_ws_and_task();
                            ws_relay_guard.take();
                        }
                        RELAY_RX_WS => {
                            mux_handle.set_masque_relay(None);
                            *masque_relay_slot.lock().unwrap_or_else(|e| e.into_inner()) = None;
                            mux_handle.set_relay_route(None);
                        }
                        RELAY_RX_UDP => {
                            bg_relay_guard.disarm_all();
                            ws_relay_guard.take();
                        }
                        _ => {
                            if mux_handle.has_masque_relay() {
                                bg_relay_guard.disarm_cf_ws_and_task();
                                ws_relay_guard.take();
                            } else if mux_handle.relay_route().is_some() {
                                // Using UDP Relay; drop WS relay registration
                                bg_relay_guard.disarm_cf_ws_and_task();
                                ws_relay_guard.take();
                            }
                        }
                    }
                    AckPathProfile::HalfDuplexWirelessOrCellular
                } else {
                    bg_relay_guard.disarm_all();
                    mux_handle.set_relay_route(None);
                    ws_relay_guard.take();
                    won_ack_profile
                };
                let qlog_handle =
                    spawn_qlog_sampler(&c, "host", &req.session_id, effective_ack_profile);
                (won_path, c, qlog_handle)
            }
        }
    };

    // Reject a stale handshake without letting it take over a newer reservation.
    if !session_registry.promote_established(
        &reg_viewer_id,
        req.tools_only,
        &req.session_id,
        HostPeerCloseHandle(conn.clone()),
    ) {
        return Err(anyhow!("session superseded by newer reconnect during handshake"));
    }

    // Accept Control Stream 0 opened by Viewer.
    let (mut ctrl_send, mut ctrl_recv) =
        tokio::time::timeout(Duration::from_secs(5), conn.accept_bi())
            .await
            .map_err(|_| anyhow!("timed out waiting for Viewer control stream"))??;
    // R8: Explicit QUIC stream priority: Control Stream 0 = 0, Bi-Stream 2 Input = +10, File Transfer = -10.
    let _ = ctrl_send.set_priority(0);

    let (out_tx, mut out_rx) = mpsc::channel::<ControlMessage>(128);
    let (in_tx, in_rx) = mpsc::channel::<ControlMessage>(256);
    let (mic_tx, mic_rx) = mpsc::channel::<crate::viewer::AudioDatagram>(64);
    let (fast_mouse_tx, fast_mouse_rx) = watch::channel::<Option<(u32, f32, f32)>>(None);
    let (fast_input_tx, fast_input_rx) = mpsc::channel::<InputEvent>(1024);
    let (fast_touch_tx, fast_touch_rx) =
        mpsc::channel::<qlink_proto::media::FastTouchDatagram>(256);
    let discrete_seq = Arc::new(Mutex::new(DiscreteInputSequencer::default()));
    let idr_requested = Arc::new(std::sync::atomic::AtomicBool::new(true));

    // Phase 2.2 + P4: Arm Logical Peer Alias table on MuxHandle (preserving armed UDP Relay from
    // relay_grant for <600ms unilateral Relay self-rescue AND `0x06` BGP Assist side-channel).
    let resolved_grant_relay = match mux_handle.relay_route() {
        Some(r) => Some(r),
        None => match relay_grant.as_ref() {
            Some(grant) => {
                match (
                    qlink_net::connector::resolve_relay_addr(&grant.relay_udp_addr).await,
                    <[u8; 16]>::try_from(grant.session_token.as_slice()),
                ) {
                    (Some(server_addr), Ok(token)) => Some(qlink_net::mux::RelayRoute {
                        server_addr,
                        session_token: token,
                        virtual_peer: RELAY_VIRTUAL_PEER_V4,
                    }),
                    _ => None,
                }
            }
            None => None,
        },
    };
    let assist_only_grant = relay_grant.as_ref().is_some_and(|g| g.assist_only);
    let user_bgp_assist = req.relay_assist && !req.force_relay;
    let need_session_relay =
        won.route == RouteKind::RelayBackup || !assist_only_grant || user_bgp_assist;
    let armed_relay = if assist_only_grant {
        if user_bgp_assist && resolved_grant_relay.is_some() {
            mux_handle.set_relay_route(resolved_grant_relay.clone());
        } else if won.route != RouteKind::RelayBackup {
            // Pure relay OFF and user did not opt into BGP Assist: release relay route cleanly.
            mux_handle.set_relay_route(None);
        }
        None
    } else {
        resolved_grant_relay.clone()
    };
    let actual_remote = unwrap_v4_mapped(conn.remote_address());
    let initial_physical = if actual_remote == RELAY_VIRTUAL_PEER_V4 {
        match mux_handle.last_relay_rx_kind() {
            RELAY_RX_MASQUE if mux_handle.has_masque_relay() => PhysicalTarget::MasqueRelay,
            RELAY_RX_WS if mux_handle.has_ws_relay() => PhysicalTarget::WsRelay,
            RELAY_RX_UDP if mux_handle.relay_route().is_some() => {
                PhysicalTarget::UdpRelay(mux_handle.relay_route().unwrap())
            }
            _ if mux_handle.has_masque_relay() => PhysicalTarget::MasqueRelay,
            _ if mux_handle.relay_route().is_some() => {
                PhysicalTarget::UdpRelay(mux_handle.relay_route().unwrap())
            }
            _ if mux_handle.has_ws_relay() => PhysicalTarget::WsRelay,
            _ if armed_relay.is_some() => PhysicalTarget::UdpRelay(armed_relay.clone().unwrap()),
            _ => PhysicalTarget::WsRelay,
        }
    } else {
        PhysicalTarget::Direct(actual_remote)
    };
    if won.route != RouteKind::LanDirect && need_session_relay {
        if let Some(ref r) = resolved_grant_relay {
            let reg_mux = mux_handle.clone();
            let srv = r.server_addr;
            let tok = r.session_token;
            tokio::spawn(async move {
                let _ = reg_mux.register_with_relay(srv, tok).await;
            });
        }
    }
    let initial_edge_free_relay = matches!(
        initial_physical,
        PhysicalTarget::MasqueRelay | PhysicalTarget::WsRelay
    ) && host_has_edge_free_relay;
    mux_handle.set_logical_peer_alias(actual_remote, initial_physical, armed_relay);
    mux_handle.observe_authenticated_quic_progress(&conn.stats());

    // Host arms BGP Assist ONLY when the Viewer explicitly opted into persistent relay assist!
    let bgp_assist = BgpAssistChannel::from_quic_connection(
        &conn,
        &req.session_id,
        false,
        mux_handle.clone(),
        won.route == RouteKind::LanDirect,
        user_bgp_assist,
    );

    // Phase 2.1: Dedicated persistent OS Micro-Pacer thread + 120ms/320ms RetransmitRing + NACK preemption.
    let pacer_conn = conn.clone();
    let pacer = Arc::new(MicroPacer::new(Arc::new(move |pkt| {
        if let Err(e) = pacer_conn.send_datagram(pkt) {
            tracing::warn!(error = %e, max_dgram = ?pacer_conn.max_datagram_size(), "Direct LAN MicroPacer send_datagram failed");
        }
    })));
    let max_shard_payload = Arc::new(AtomicUsize::new(MAX_SHARD_PAYLOAD));

    // Phase 2.3 + P0-2: On direct LAN & P2P/IPv6 links, unlock shard ceiling so as soon as Quinn's
    // controlled DPLPMTUD raises `conn.max_datagram_size()` (`1352` IPv6/hotspot, `1452` IPv4 LAN),
    // `send_video_frame` automatically scales `effective_mtu = target_mtu.min(quic_cap)` up by ~20%
    // while `probe_lan_pmtu` verifies DF-PMTU without dead-code gating on initial 1200B MTU!
    // Distinguish wired USB PD / Ethernet (`LanDirect && rtt < 4ms`) from wireless phone hotspots (`8-34ms`).
    let mut won = won;
    if won.route == RouteKind::LanDirect && won.hotspot_link {
        let probe_rtt = if won.rtt_ms > 0.0 {
            won.rtt_ms
        } else {
            conn.rtt().as_secs_f64() * 1000.0
        };
        if probe_rtt > 0.0 && probe_rtt < 4.0 {
            won.hotspot_link = false;
            tracing::info!(
                rtt_ms = probe_rtt,
                peer = %actual_remote,
                "Wired USB/Ethernet LAN detected (<4ms RTT); exempted from wireless hotspot throttling"
            );
        }
    }
    if won.route != RouteKind::RelayBackup && actual_remote != RELAY_VIRTUAL_PEER_V4 {
        let is_lan_probe = won.route == RouteKind::LanDirect;
        let route_payload_cap = if is_lan_probe && actual_remote.is_ipv4() && !won.hotspot_link {
            1360usize
        } else if is_lan_probe && actual_remote.is_ipv4() {
            1280usize
        } else {
            1260usize
        };
        // CRITICAL 5G/464XLAT MTU BLACKHOLE GUARD:
        // On non-LAN WAN/5G P2P, ALWAYS start at conservative `SAFE_FALLBACK_SHARD_PAYLOAD` (1140B,
        // fitting inside 1280B 464XLAT/GTP-U cellular MTU) and only raise after DF-PMTU succeeds!
        let init_payload = if is_lan_probe && !won.hotspot_link {
            route_payload_cap
        } else {
            qlink_media::fec::SAFE_FALLBACK_SHARD_PAYLOAD
        };
        max_shard_payload.store(init_payload, AtomicOrdering::Relaxed);
        let mtu_slot = max_shard_payload.clone();
        let peer_ip_port = actual_remote;
        tokio::spawn(async move {
            let timeout = if is_lan_probe {
                Duration::from_millis(120)
            } else {
                Duration::from_millis(250)
            };
            let res = qlink_net::pmtu::probe_lan_pmtu(peer_ip_port, timeout).await;
            if res.df_verified {
                let safe_payload = res
                    .max_shard_payload
                    .min(route_payload_cap)
                    .max(MAX_SHARD_PAYLOAD);
                mtu_slot.store(safe_payload, AtomicOrdering::Relaxed);
                tracing::info!(
                    is_lan = is_lan_probe,
                    payload = safe_payload,
                    "DF-PMTU verified; locked video shard payload ceiling"
                );
            }
        });
    }

    // Phone-hotspot / 4G-cellular uplink on either side (or elevated >=65ms WAN RTT): keep an
    // RS-FEC parity floor and gentle startup bitrate so 4G eNodeB RLC buffers NEVER overflow on t=0.
    let cellular_link = won.route != RouteKind::LanDirect
        && (won.hotspot_link || won.rtt_ms >= 65.0 || conn.rtt().as_secs_f64() * 1000.0 >= 65.0);
    let mut governor = Governor::default();
    // Only use aggressive +50%/2s fast ramp on LAN! On WAN/IPv6/4G/5G links, gentle +25%/4s ramp
    // prevents overshooting the uplink into 2000-4000ms cellular RLC bufferbloat sawtooths.
    governor.set_fast_ramp(won.route == RouteKind::LanDirect);
    if cellular_link {
        governor.set_fec_floor(0.08);
        tracing::info!(
            rtt_ms = won.rtt_ms,
            hotspot = won.hotspot_link,
            "4G/cellular/high-RTT link detected: FEC floor 8% + gentle 4 Mbps startup pacing enabled"
        );
    }
    let governor = Arc::new(Mutex::new(governor));
    let init_fec_ratio = if won.route.is_lan() {
        0.0
    } else if cellular_link {
        0.10
    } else {
        0.06
    };
    let fec_ratio = Arc::new(Mutex::new(init_fec_ratio));
    let pacing_bitrate_kbps = Arc::new(AtomicU32::new(if cellular_link { 4_000 } else { 16_000 }));
    let pacing_fps = Arc::new(AtomicU32::new(if cellular_link { 30 } else { 60 }));

    // Bidirectional incoming QUIC Datagram receiver:
    // - `MEDIA_NACK_SHARDS     (0x24)`: Phase 2.1 14B selective shard NACK -> immediate Micro-Pacer preemption!
    // - `MEDIA_INPUT_MOUSE_ABS (0x23)`: 0-RTT unreliable absolute mouse position (zero HOL blocking!)
    // - `MEDIA_INPUT_MOUSE_REL (0x25)`: 0-RTT unreliable relative mouse delta (RawInput FPS/3D lock)
    // - `MEDIA_INPUT_WHEEL     (0x26)`: 0-RTT unreliable raw i16 sub-detent wheel (trackpad gestures)
    // - `MEDIA_INPUT_DISCRETE  (0x27)`: 0-RTT companion discrete key/button ordered by `discrete_seq`
    // - `MEDIA_MIC_ADPCM       (0x22)`: remote microphone audio
    let capability_mask = Arc::new(AtomicU32::new(qlink_proto::capability::CAP_ALL_KNOWN));
    // Shared sequence watermarks so Direct QUIC datagrams AND `0x06` BGP Assist datagrams
    // strictly deduplicate without ever replaying an older cursor/wheel/key event.
    let last_mouse_seq = Arc::new(AtomicU32::new(0));
    let last_rel_seq = Arc::new(AtomicU32::new(0));
    let last_wheel_seq = Arc::new(AtomicU32::new(0));
    let last_touch_seq = Arc::new(AtomicU32::new(0));
    let last_ltr_dedup: Arc<Mutex<Option<(u32, Instant)>>> = Arc::new(Mutex::new(None));
    let (ltr_invalidate_tx, ltr_invalidate_rx) = mpsc::unbounded_channel::<u32>();
    let supports_sliding_rlnc = Arc::new(AtomicBool::new(false));
    let rlnc_encoder = Arc::new(Mutex::new(SlidingRlncEncoder::new()));

    // P4: Inbound `0x06` E2EE BGP Assist pump (handles mirrored 0x24 NACK, 0x23..0x27 Input, IDR, and Hints).
    let assist_pump_handle = match (bgp_assist.clone(), mux_handle.take_assist_rx()) {
        (Some(assist_ch), Some(mut rx)) => {
            let a_pacer = pacer.clone();
            let a_caps = capability_mask.clone();
            let a_mouse_tx = fast_mouse_tx.clone();
            let a_input_tx = fast_input_tx.clone();
            let a_discrete_seq = discrete_seq.clone();
            let a_idr = idr_requested.clone();
            let a_ltr_tx = ltr_invalidate_tx.clone();
            let a_ltr_dedup = last_ltr_dedup.clone();
            let a_mouse_seq = last_mouse_seq.clone();
            let a_rel_seq = last_rel_seq.clone();
            let a_wheel_seq = last_wheel_seq.clone();
            let a_touch_seq = last_touch_seq.clone();
            let a_touch_tx = fast_touch_tx.clone();
            Some(
                tokio::spawn(async move {
                    let accept_newer = |atom: &AtomicU32, seq: u32| -> bool {
                        let mut cur = atom.load(AtomicOrdering::Relaxed);
                        loop {
                            let newer = cur == 0 || (seq != cur && seq.wrapping_sub(cur) < 0x8000_0000);
                            if !newer {
                                return false;
                            }
                            match atom.compare_exchange_weak(
                                cur,
                                seq,
                                AtomicOrdering::AcqRel,
                                AtomicOrdering::Relaxed,
                            ) {
                                Ok(_) => return true,
                                Err(actual) => cur = actual,
                            }
                        }
                    };
                    while let Some(wire) = rx.recv().await {
                        let Some((kind, pt)) = assist_ch.open(&wire) else {
                            continue;
                        };
                        let live_caps = a_caps.load(AtomicOrdering::Acquire);
                        match kind {
                            ASSIST_TYPE_STATE_HINT => {
                                if let Some(&flag) = pt.first() {
                                    assist_ch.apply_peer_state_hint(flag != 0);
                                }
                            }
                            ASSIST_TYPE_IDR => {
                                if qlink_proto::capability::caps_allow(
                                    live_caps,
                                    qlink_proto::capability::CAP_VIEW,
                                ) {
                                    a_idr.store(true, AtomicOrdering::Release);
                                }
                            }
                            ASSIST_TYPE_DATAGRAM => {
                                let dgram = bytes::Bytes::from(pt);
                                if let Some(nack) = NackShardsDatagram::decode(dgram.clone()) {
                                    if qlink_proto::capability::caps_allow(
                                        live_caps,
                                        qlink_proto::capability::CAP_VIEW,
                                    ) {
                                        if nack.is_ltr_invalidate() {
                                            if !qlink_proto::media::is_ltr_disabled() {
                                                let should_send = a_ltr_dedup
                                                    .lock()
                                                    .ok()
                                                    .is_none_or(|mut g| {
                                                        let now = Instant::now();
                                                        let dup = g.is_some_and(|(f, t)| {
                                                            f == nack.frame_id
                                                                && now.saturating_duration_since(t)
                                                                    < Duration::from_millis(80)
                                                        });
                                                        if !dup {
                                                            *g = Some((nack.frame_id, now));
                                                        }
                                                        !dup
                                                    });
                                                if should_send {
                                                    let _ = a_ltr_tx.send(nack.frame_id);
                                                }
                                            } else {
                                                a_idr.store(true, AtomicOrdering::Release);
                                            }
                                        } else {
                                            let _ = a_pacer.handle_nack(nack);
                                        }
                                    }
                                    continue;
                                }
                                if !qlink_proto::capability::caps_allow(
                                    live_caps,
                                    qlink_proto::capability::CAP_CONTROL,
                                ) {
                                    continue;
                                }
                                if let Some(m) = FastMouseDatagram::decode(dgram.clone()) {
                                    if accept_newer(&a_mouse_seq, m.seq) {
                                        let _ = a_mouse_tx.send(Some((m.seq, m.x, m.y)));
                                    }
                                    continue;
                                }
                                if let Some(rel) = FastMouseRelDatagram::decode(dgram.clone()) {
                                    if accept_newer(&a_rel_seq, rel.seq) {
                                        let _ = a_input_tx.try_send(InputEvent {
                                            event: Some(InputKind::MouseRel(MouseMoveRel {
                                                dx: rel.dx,
                                                dy: rel.dy,
                                            })),
                                        });
                                    }
                                    continue;
                                }
                                if let Some(wh) = FastWheelDatagram::decode(dgram.clone()) {
                                    if accept_newer(&a_wheel_seq, wh.seq) {
                                        let _ = a_input_tx.try_send(InputEvent {
                                            event: Some(InputKind::MouseWheel(MouseWheel {
                                                dx: wh.dx as i32,
                                                dy: wh.dy as i32,
                                            })),
                                        });
                                    }
                                    continue;
                                }
                                if let Some(disc) = FastDiscreteInputDatagram::decode(dgram.clone()) {
                                    if a_input_tx.capacity() >= 65 {
                                        let ready = {
                                            let mut guard = a_discrete_seq
                                                .lock()
                                                .unwrap_or_else(|e| e.into_inner());
                                            guard.push_datagram(disc)
                                        };
                                        for ev in ready {
                                            let _ = a_input_tx.send(ev).await;
                                        }
                                    }
                                    continue;
                                }
                                if let Some(touch) = qlink_proto::media::FastTouchDatagram::decode(dgram) {
                                    if accept_newer(&a_touch_seq, touch.seq) {
                                        let _ = a_touch_tx.try_send(touch);
                                    }
                                }
                            }
                            _ => {}
                        }
                    }
                })
                .abort_handle(),
            )
        }
        _ => None,
    };

    let dg_conn = conn.clone();
    let dg_input_tx = fast_input_tx.clone();
    let dg_discrete_seq = discrete_seq.clone();
    let dg_pacer = pacer.clone();
    let dg_cap_mask = capability_mask.clone();
    let dg_mouse_seq = last_mouse_seq.clone();
    let dg_rel_seq = last_rel_seq.clone();
    let dg_wheel_seq = last_wheel_seq.clone();
    let dg_touch_seq = last_touch_seq.clone();
    let dg_touch_tx = fast_touch_tx.clone();
    let dg_ltr_tx = ltr_invalidate_tx.clone();
    let dg_ltr_dedup = last_ltr_dedup.clone();
    let dg_idr = idr_requested.clone();
    tokio::spawn(async move {
        let accept_newer = |atom: &AtomicU32, seq: u32| -> bool {
            let mut cur = atom.load(AtomicOrdering::Relaxed);
            loop {
                let newer = cur == 0 || (seq != cur && seq.wrapping_sub(cur) < 0x8000_0000);
                if !newer {
                    return false;
                }
                match atom.compare_exchange_weak(
                    cur,
                    seq,
                    AtomicOrdering::AcqRel,
                    AtomicOrdering::Relaxed,
                ) {
                    Ok(_) => return true,
                    Err(actual) => cur = actual,
                }
            }
        };
        while let Ok(dgram) = dg_conn.read_datagram().await {
            let live_caps = dg_cap_mask.load(AtomicOrdering::Acquire);
            if let Some(nack) = NackShardsDatagram::decode(dgram.clone()) {
                // v3.1 #11: `0x24` video shard NACK gated by `CAP_VIEW`.
                if qlink_proto::capability::caps_allow(live_caps, qlink_proto::capability::CAP_VIEW) {
                    if nack.is_ltr_invalidate() {
                        if !qlink_proto::media::is_ltr_disabled() {
                            let should_send = dg_ltr_dedup
                                .lock()
                                .ok()
                                .is_none_or(|mut g| {
                                    let now = Instant::now();
                                    let dup = g.is_some_and(|(f, t)| {
                                        f == nack.frame_id
                                            && now.saturating_duration_since(t)
                                                < Duration::from_millis(80)
                                    });
                                    if !dup {
                                        *g = Some((nack.frame_id, now));
                                    }
                                    !dup
                                });
                            if should_send {
                                let _ = dg_ltr_tx.send(nack.frame_id);
                            }
                        } else {
                            dg_idr.store(true, AtomicOrdering::Release);
                        }
                    } else {
                        let _ = dg_pacer.handle_nack(nack);
                    }
                }
                continue;
            }
            if let Some(m) = FastMouseDatagram::decode(dgram.clone()) {
                if !qlink_proto::capability::caps_allow(live_caps, qlink_proto::capability::CAP_CONTROL) {
                    continue;
                }
                if accept_newer(&dg_mouse_seq, m.seq) {
                    // Latest-wins overwrite: NEVER drops newest coordinates when receiver is busy!
                    let _ = fast_mouse_tx.send(Some((m.seq, m.x, m.y)));
                }
                continue;
            }
            if let Some(rel) = FastMouseRelDatagram::decode(dgram.clone()) {
                if !qlink_proto::capability::caps_allow(live_caps, qlink_proto::capability::CAP_CONTROL) {
                    continue;
                }
                if accept_newer(&dg_rel_seq, rel.seq) {
                    let _ = dg_input_tx.try_send(InputEvent {
                        event: Some(InputKind::MouseRel(MouseMoveRel {
                            dx: rel.dx,
                            dy: rel.dy,
                        })),
                    });
                }
                continue;
            }
            if let Some(wh) = FastWheelDatagram::decode(dgram.clone()) {
                if !qlink_proto::capability::caps_allow(live_caps, qlink_proto::capability::CAP_CONTROL) {
                    continue;
                }
                if accept_newer(&dg_wheel_seq, wh.seq) {
                    let _ = dg_input_tx.try_send(InputEvent {
                        event: Some(InputKind::MouseWheel(MouseWheel {
                            dx: wh.dx as i32,
                            dy: wh.dy as i32,
                        })),
                    });
                }
                continue;
            }
            if let Some(disc) = FastDiscreteInputDatagram::decode(dgram.clone()) {
                if !qlink_proto::capability::caps_allow(live_caps, qlink_proto::capability::CAP_CONTROL) {
                    continue;
                }
                // Red-Team Backpressure Invariant (R8): NEVER advance `DiscreteInputSequencer` unless
                // `dg_input_tx` has guaranteed headroom for a full reorder-window flush (>= 65 slots)!
                // Under extreme consumer backpressure, skipping the unreliable 0x27 datagram lets the
                // reliable Bi-Stream 2 (+10) `.send().await` deliver every key/click with 0% loss!
                if dg_input_tx.capacity() >= 65 {
                    let ready = {
                        let mut guard = dg_discrete_seq.lock().unwrap_or_else(|e| e.into_inner());
                        guard.push_datagram(disc)
                    };
                    for ev in ready {
                        let _ = dg_input_tx.send(ev).await;
                    }
                }
                continue;
            }
            if let Some(touch) = qlink_proto::media::FastTouchDatagram::decode(dgram.clone()) {
                if !qlink_proto::capability::caps_allow(live_caps, qlink_proto::capability::CAP_CONTROL) {
                    continue;
                }
                if accept_newer(&dg_touch_seq, touch.seq) {
                    let _ = dg_touch_tx.try_send(touch);
                }
                continue;
            }
            if let Some((ahdr, apayload)) = qlink_proto::media::AudioPacketHeader::decode(dgram) {
                if ahdr.kind == qlink_proto::media::MEDIA_MIC_ADPCM
                    && qlink_proto::capability::caps_allow(live_caps, qlink_proto::capability::CAP_MIC)
                {
                    let _ = mic_tx.try_send(crate::viewer::AudioDatagram {
                        kind: ahdr.kind,
                        seq: ahdr.seq,
                        timestamp_48k: ahdr.timestamp_48k,
                        payload: apayload,
                    });
                }
            }
        }
    });

    // Control stream writer
    tokio::spawn(async move {
        while let Some(mut msg) = out_rx.recv().await {
            if let Some(ControlPayload::HostStatus(ref mut st)) = msg.payload {
                st.supports_relay_rollback = true;
            }
            if write_control(&mut ctrl_send, &msg).await.is_err() {
                break;
            }
        }
    });

    // Control stream reader
    let idr_flag = idr_requested.clone();
    let ctrl_discrete_seq = discrete_seq.clone();
    let ctrl_mux = mux_handle.clone();
    let ctrl_gov = governor.clone();
    let ctrl_cc_bridge = cc_bridge.clone();
    let ctrl_pacer = pacer.clone();
    let live_route = Arc::new(std::sync::atomic::AtomicU8::new(route_to_u8(won.route)));
    let assist_bootstrap_only = Arc::new(AtomicBool::new(
        assist_only_grant && won.route == RouteKind::RelayBackup && !initial_edge_free_relay,
    ));
    let ctrl_assist_bootstrap_only = assist_bootstrap_only.clone();
    let ctrl_assist_only_grant = assist_only_grant;
    let ctrl_user_bgp_assist = user_bgp_assist;
    let ctrl_live_route = live_route.clone();
    let ctrl_rlnc_flag = supports_sliding_rlnc.clone();
    let ctrl_rlnc_enc = rlnc_encoder.clone();
    let ctrl_masque_slot = masque_relay_slot.clone();
    let ctrl_cf_slot = cf_relay_slot.clone();
    let ctrl_cf_ws_bg_slot = cf_ws_bg_slot.clone();
    let ctrl_out_tx = out_tx.clone();
    let ctrl_seen_viewer_direct = seen_viewer_direct.clone();
    let ctrl_fec_ratio = fec_ratio.clone();
    let ctrl_pacing_kbps = pacing_bitrate_kbps.clone();
    let ctrl_pacing_fps = pacing_fps.clone();
    let ctrl_max_shard_payload = max_shard_payload.clone();
    let ctrl_hotspot_link = won.hotspot_link;
    let ctrl_cellular_link = cellular_link;
    let ctrl_same_lan_possible = same_lan_possible;
    let ctrl_allow_loopback = allow_loopback_cands;
    let host_cand_generation = Arc::new(AtomicU64::new(0));
    let ctrl_host_cand_gen = host_cand_generation.clone();
    let mut first_display = if req.tools_only {
        None
    } else {
        session_registry.await_first_display(&reg_viewer_id, &req.session_id, &conn)
    };
    tokio::spawn(async move {
        let mut active_birthday_cancel: Option<tokio::sync::watch::Sender<bool>> = None;
        let mut applied_switch_epoch = None;
        let mut peer_candidate_generation: u64 = 0;
        while let Ok(Some(msg)) = read_control(&mut ctrl_recv).await {
            if let Some(ControlPayload::Hello(ref h)) = msg.payload {
                let prev = ctrl_rlnc_flag.swap(h.supports_sliding_rlnc_v1, AtomicOrdering::AcqRel);
                if !h.supports_sliding_rlnc_v1 && prev {
                    if let Ok(mut enc) = ctrl_rlnc_enc.lock() {
                        enc.reset();
                    }
                }
            }
            if matches!(msg.payload, Some(ControlPayload::RequestIdr(_))) {
                idr_flag.store(true, std::sync::atomic::Ordering::Release);
            }
            if let Some(ControlPayload::Telemetry(ref feedback)) = msg.payload {
                if feedback.displayed_fps > 0 {
                    if let Some(ready) = first_display.take() {
                        let _ = ready.send(());
                    }
                }
            }
            if let Some(ControlPayload::PunchSync(ref ps)) = msg.payload {
                if let Ok(mut guard) = ctrl_seen_viewer_direct.lock() {
                    for s in &ps.fresh_addrs {
                        if let Ok(sa) = s.parse::<SocketAddr>() {
                            if is_usable_signaled_direct(sa, ctrl_same_lan_possible, ctrl_allow_loopback)
                                && !guard.contains(&sa)
                            {
                                guard.push(sa);
                            }
                        }
                    }
                }
                let punch_mux = ctrl_mux.clone();
                let addrs = filter_host_punch_addrs(
                    &ps.fresh_addrs,
                    ctrl_same_lan_possible,
                    ctrl_allow_loopback,
                );
                let allow_pred = ps.allow_birthday;
                let peer_role = BirthdayRole::from_u32(ps.peer_birthday_role);
                let round_seed = ps.round_seed;
                tracing::debug!(
                    round_id = ps.round_id,
                    addrs = addrs.len(),
                    ?peer_role,
                    "Host executing coordinated PunchSync background burst"
                );
                let burst_mux = punch_mux.clone();
                let burst_addrs = addrs.clone();
                tokio::spawn(async move {
                    qlink_net::migration::run_host_punch_sync_burst(
                        burst_mux,
                        probe_key,
                        burst_addrs,
                        allow_pred,
                    )
                    .await;
                });
                if allow_pred && peer_role == BirthdayRole::HardOpener {
                    let easy_targets: Vec<SocketAddr> = addrs
                        .iter()
                        .filter_map(|s| s.parse::<SocketAddr>().ok())
                        .filter(|a| a.is_ipv4())
                        .collect();
                    if !easy_targets.is_empty() {
                        if let Some(prev_cancel) = active_birthday_cancel.take() {
                            let _ = prev_cancel.send(true);
                            tokio::time::sleep(Duration::from_millis(40)).await;
                        }
                        let (cancel_tx, cancel_rx) = tokio::sync::watch::channel(false);
                        active_birthday_cancel = Some(cancel_tx);
                        tokio::spawn(async move {
                            if *cancel_rx.borrow() {
                                return;
                            }
                            let Some(_permit) = BgBirthdayPermit::try_acquire() else {
                                return;
                            };
                            let cfg = BgBirthdayConfig {
                                timeout: Duration::from_millis(2800),
                                round_seed: if round_seed != 0 { round_seed } else { 1 },
                                ..BgBirthdayConfig::default()
                            };
                            let _ = run_bg_birthday_hard_opener(
                                punch_mux,
                                probe_key,
                                easy_targets,
                                cfg,
                                Some(cancel_rx),
                            )
                            .await;
                        });
                    }
                } else if allow_pred
                    && matches!(peer_role, BirthdayRole::EasySprayer | BirthdayRole::DualStride)
                {
                    let mut v4_ports_by_ip: HashMap<Ipv4Addr, Vec<u16>> = HashMap::new();
                    let mut lan_v4_by_ip: HashMap<Ipv4Addr, Vec<u16>> = HashMap::new();
                    for s in &addrs {
                        if let Ok(SocketAddr::V4(v4)) = s.parse::<SocketAddr>() {
                            let target_map = if qlink_net::upnp::is_routable_public_v4(*v4.ip()) {
                                &mut v4_ports_by_ip
                            } else {
                                &mut lan_v4_by_ip
                            };
                            let e = target_map.entry(*v4.ip()).or_default();
                            if !e.contains(&v4.port()) {
                                e.push(v4.port());
                            }
                        }
                    }
                    let chosen = v4_ports_by_ip
                        .into_iter()
                        .next()
                        .or_else(|| {
                            (ctrl_same_lan_possible || ctrl_allow_loopback)
                                .then(|| lan_v4_by_ip.into_iter().next())
                                .flatten()
                        });
                    if let Some((hard_ip, anchor_ports)) = chosen {
                        let sender_nat = qlink_net::connector::NatType::from_hint(ps.sender_nat_hint);
                        let stride_hint = match sender_nat {
                            qlink_net::connector::NatType::Symmetric { stride: Some(s) } => Some(s),
                            _ if anchor_ports.len() >= 2 => {
                                let d = anchor_ports[1] as i32 - anchor_ports[0] as i32;
                                (d != 0 && d.abs() <= 16).then_some(d)
                            }
                            _ => None,
                        };
                        let spray_ports = if ps.round_id <= 1 {
                            BG_BIRTHDAY_EASY_SPRAY_ROUND1
                        } else {
                            BG_BIRTHDAY_EASY_SPRAY_ROUND2
                        };
                        if let Some(prev_cancel) = active_birthday_cancel.take() {
                            let _ = prev_cancel.send(true);
                            tokio::time::sleep(Duration::from_millis(40)).await;
                        }
                        let (cancel_tx, mut cancel_rx) = tokio::sync::watch::channel(false);
                        active_birthday_cancel = Some(cancel_tx);
                        tokio::spawn(async move {
                            if *cancel_rx.borrow() {
                                return;
                            }
                            let Some(_permit) = BgBirthdayPermit::try_acquire() else {
                                return;
                            };
                            // Wait 120ms so Viewer's HardOpener finishes opening its initial socket
                            // waves before Host fires anchor + stride-predicted ports.
                            tokio::select! {
                                _ = tokio::time::sleep(Duration::from_millis(120)) => {}
                                _ = cancel_rx.changed() => {}
                            }
                            if *cancel_rx.borrow() {
                                return;
                            }
                            let cfg = BgBirthdayConfig {
                                easy_spray_ports: spray_ports,
                                timeout: Duration::from_millis(2800),
                                round_seed: if round_seed != 0 { round_seed } else { 1 },
                                ..BgBirthdayConfig::default()
                            };
                            let _ = run_bg_birthday_host_sprayer(
                                punch_mux,
                                probe_key,
                                hard_ip,
                                &anchor_ports,
                                stride_hint,
                                cfg,
                                Some(cancel_rx),
                            )
                            .await;
                        });
                    }
                }
                continue;
            }
            if let Some(ControlPayload::CandidateUpdate(ref cu)) = msg.payload {
                // Reject stale out-of-order CandidateUpdates from a superseded Viewer generation
                // (including un-tagged generation 0 once peer has proven generation tagging).
                if cu.generation < peer_candidate_generation {
                    tracing::debug!(
                        incoming_gen = cu.generation,
                        current_gen = peer_candidate_generation,
                        "Host ignored stale out-of-order CandidateUpdate"
                    );
                    continue;
                }
                let strictly_newer_gen = cu.generation > peer_candidate_generation;
                if strictly_newer_gen {
                    peer_candidate_generation = cu.generation;
                }
                let reset_direct = cu.network_changed || strictly_newer_gen;
                if reset_direct {
                    if let Some(cancel_tx) = active_birthday_cancel.take() {
                        let _ = cancel_tx.send(true);
                    }
                    // Clear both `seen_viewer_direct` and cached `known_direct_v4/v6` on `ctrl_mux`
                    // so expired pre-handover Viewer IPs can NEVER hijack the next `SwitchPath`.
                    ctrl_mux.clear_known_direct();
                    if let Ok(mut guard) = ctrl_seen_viewer_direct.lock() {
                        guard.clear();
                    }
                }
                let (host_local_cands, _) =
                    gather_instant_candidates(ctrl_mux.local_addr().port());
                let peer_cands_proto: Vec<qlink_proto::signaling::Candidate> = cu
                    .addrs
                    .iter()
                    .map(|a| qlink_proto::signaling::Candidate {
                        addr: a.clone(),
                        kind: qlink_proto::signaling::CandidateKind::LanV4 as i32,
                        priority: 0,
                    })
                    .collect();
                let same_lan_now = ctrl_same_lan_possible
                    || qlink_net::nic::same_lan_subnet_possible(
                        &host_local_cands,
                        &peer_cands_proto,
                    );
                if let Ok(mut guard) = ctrl_seen_viewer_direct.lock() {
                    for s in &cu.addrs {
                        if let Ok(sa) = s.parse::<SocketAddr>() {
                            if is_usable_signaled_direct(sa, same_lan_now, ctrl_allow_loopback)
                                && !guard.contains(&sa)
                            {
                                guard.push(sa);
                            }
                        }
                    }
                }
                let punch_mux = ctrl_mux.clone();
                let addrs = filter_host_punch_addrs(
                    &cu.addrs,
                    same_lan_now,
                    ctrl_allow_loopback,
                );
                tracing::info!(
                    addrs = addrs.len(),
                    network_changed = cu.network_changed,
                    generation = cu.generation,
                    "Host received mid-session CandidateUpdate; launching immediate re-punch burst"
                );
                tokio::spawn(async move {
                    qlink_net::migration::run_host_punch_sync_burst(
                        punch_mux,
                        probe_key,
                        addrs,
                        true,
                    )
                    .await;
                });
                if reset_direct {
                    // Push Host's own fresh candidates back to Viewer for bidirectional symmetry.
                    let mut host_addrs: Vec<String> = host_local_cands
                        .into_iter()
                        .map(|c| c.addr)
                        .collect();
                    if let Some(obs) = ctrl_mux.relay_observed_addr() {
                        let s = obs.to_string();
                        if !host_addrs.contains(&s) {
                            host_addrs.push(s);
                        }
                    }
                    let host_gen = ctrl_host_cand_gen.load(AtomicOrdering::Acquire);
                    let _ = ctrl_out_tx
                        .send(ControlMessage {
                            seq: 0,
                            ts_ms: now_ms(),
                            payload: Some(ControlPayload::CandidateUpdate(
                                qlink_proto::control::CandidateUpdate {
                                    addrs: host_addrs,
                                    nat_hint: 0,
                                    network_changed: false,
                                    generation: host_gen,
                                },
                            )),
                        })
                        .await;
                }
                continue;
            }
            if let Some(ControlPayload::SwitchPath(ref sw)) = msg.payload {
                // Strictly enforce monotonic SwitchPath epochs so stale rollbacks/promotions never apply.
                if applied_switch_epoch.is_some_and(|last| sw.epoch <= last) {
                    continue;
                }
                // Explicit Relay rollback (`route_kind >= 3`: 3=RelayUdp, 4=RelayWs, 5=RelayMasque):
                // eliminates half-duplex blackholes when Viewer rolls back an unconfirmed Direct path.
                if sw.route_kind >= 3 {
                    if let Some(cancel_tx) = active_birthday_cancel.take() {
                        let _ = cancel_tx.send(true);
                    }
                    let target = match sw.route_kind {
                        3 => ctrl_mux
                            .armed_relay_route()
                            .or_else(|| ctrl_mux.relay_route())
                            .map(PhysicalTarget::UdpRelay)
                            .or_else(|| {
                                ctrl_mux
                                    .has_masque_relay()
                                    .then_some(PhysicalTarget::MasqueRelay)
                            })
                            .or_else(|| ctrl_mux.has_ws_relay().then_some(PhysicalTarget::WsRelay)),
                        4 => ctrl_mux
                            .has_ws_relay()
                            .then_some(PhysicalTarget::WsRelay)
                            .or_else(|| {
                                ctrl_mux
                                    .armed_relay_route()
                                    .or_else(|| ctrl_mux.relay_route())
                                    .map(PhysicalTarget::UdpRelay)
                            })
                            .or_else(|| {
                                ctrl_mux
                                    .has_masque_relay()
                                    .then_some(PhysicalTarget::MasqueRelay)
                            }),
                        _ => ctrl_mux
                            .has_masque_relay()
                            .then_some(PhysicalTarget::MasqueRelay)
                            .or_else(|| {
                                ctrl_mux
                                    .armed_relay_route()
                                    .or_else(|| ctrl_mux.relay_route())
                                    .map(PhysicalTarget::UdpRelay)
                            })
                            .or_else(|| ctrl_mux.has_ws_relay().then_some(PhysicalTarget::WsRelay)),
                    };
                    if let Some(relay_target) = target {
                        let overlap = if sw.overlap_ms == 0 {
                            Duration::ZERO
                        } else {
                            Duration::from_millis(sw.overlap_ms.clamp(50, 500) as u64)
                        };
                        applied_switch_epoch = Some(sw.epoch);
                        if let PhysicalTarget::UdpRelay(ref r) = relay_target {
                            let _ = ctrl_mux
                                .register_with_relay(r.server_addr, r.session_token)
                                .await;
                        }
                        ctrl_mux.switch_alias_with_dual_send(relay_target, overlap);
                        ctrl_cc_bridge.bump_epoch();
                        let _ = ctrl_mux.refresh_transmit_segments();
                        ctrl_pacer.reset_pacing_timeline();
                        if let Ok(mut enc) = ctrl_rlnc_enc.lock() {
                            enc.reset();
                        }
                        ctrl_live_route
                            .store(route_to_u8(RouteKind::RelayBackup), AtomicOrdering::Release);
                        ctrl_max_shard_payload.store(MAX_SHARD_PAYLOAD, AtomicOrdering::Relaxed);
                        if let Ok(mut g) = ctrl_gov.lock() {
                            g.on_path_switched(false, false);
                            g.set_fast_ramp(false);
                        }
                        idr_flag.store(true, AtomicOrdering::Release);
                        let _ = ctrl_out_tx
                            .send(ControlMessage {
                                seq: 0,
                                ts_ms: now_ms(),
                                payload: Some(ControlPayload::SwitchPath(
                                    qlink_proto::control::SwitchPath {
                                        epoch: sw.epoch,
                                        route_kind: sw.route_kind,
                                        peer_addr: String::new(),
                                        overlap_ms: sw.overlap_ms,
                                    },
                                )),
                            })
                            .await;
                        tracing::info!(
                            epoch = sw.epoch,
                            route_kind = sw.route_kind,
                            "Host executed explicit SwitchPath rollback to Relay"
                        );
                    } else {
                        tracing::warn!(
                            epoch = sw.epoch,
                            route_kind = sw.route_kind,
                            "Host skipped SwitchPath Relay rollback: no armed relay target available"
                        );
                    }
                    continue;
                }
                // Strictly use the live NAT-mapped `known_direct` address matching the requested
                // IP family (`route_kind == 1` -> IPv6, `0 | 2` -> IPv4). Never ping or use
                // `sw.peer_addr`, which is Viewer's view of Host's own address (self-loop!).
                let want_v6 = sw.route_kind == 1;
                let mut resolved_peer = ctrl_mux.known_direct_for_family(want_v6);
                if resolved_peer.is_none() {
                    // Wait up to ~200ms (polling every 12ms) for HardOpener / spawn_probe_responder
                    // to populate `known_direct_for_family(want_v6)` while bursting PROBE_PING to
                    // Viewer's signaled direct candidates matching `want_v6`.
                    let burst_targets: Vec<SocketAddr> = {
                        let g = ctrl_seen_viewer_direct
                            .lock()
                            .unwrap_or_else(|e| e.into_inner());
                        g.iter()
                            .copied()
                            .filter(|a| {
                                a.is_ipv6() == want_v6
                                    && is_usable_signaled_direct(
                                        *a,
                                        ctrl_same_lan_possible,
                                        ctrl_allow_loopback,
                                    )
                            })
                            .take(16)
                            .collect()
                    };
                    let wait_dl = tokio::time::Instant::now() + Duration::from_millis(480);
                    let mut last_burst = Instant::now() - Duration::from_secs(1);
                    while tokio::time::Instant::now() < wait_dl {
                        if last_burst.elapsed() >= Duration::from_millis(40)
                            && !burst_targets.is_empty()
                        {
                            last_burst = Instant::now();
                            let mut nonce = [0u8; 8];
                            rand::thread_rng().fill_bytes(&mut nonce);
                            let ping =
                                qlink_net::connector::build_probe(0x01, nonce, &probe_key);
                            for &cand in &burst_targets {
                                let _ = ctrl_mux.send_raw(&ping, cand).await;
                            }
                        }
                        tokio::time::sleep(Duration::from_millis(12)).await;
                        if let Some(addr) = ctrl_mux.known_direct_for_family(want_v6) {
                            resolved_peer = Some(addr);
                            break;
                        }
                    }
                }
                if let Some(peer_addr) = resolved_peer {
                    if let Some(cancel_tx) = active_birthday_cancel.take() {
                        let _ = cancel_tx.send(true);
                    }
                    let overlap = Duration::from_millis(sw.overlap_ms.clamp(50, 500) as u64);
                    applied_switch_epoch = Some(sw.epoch);
                    let local_switch = ctrl_mux
                        .switch_alias_with_dual_send(PhysicalTarget::Direct(peer_addr), overlap);
                    // The host must prove its own freshly switched physical path.
                    let proof_mux = ctrl_mux.clone();
                    tokio::spawn(async move {
                        for _ in 0..8 {
                            if !proof_mux.is_current_direct(local_switch, peer_addr) { break; }
                            let nonce = rand::random::<[u8; 8]>();
                            let ping = qlink_net::connector::build_probe(0x01, nonce, &probe_key);
                            let _ = proof_mux.send_raw(&ping, peer_addr).await;
                            tokio::time::sleep(Duration::from_millis(180)).await;
                            if proof_mux.is_direct_confirmed() { break; }
                        }
                    });
                    ctrl_cc_bridge.bump_epoch();
                    let _ = ctrl_mux.refresh_transmit_segments();
                    ctrl_pacer.reset_pacing_timeline();
                    if let Ok(mut enc) = ctrl_rlnc_enc.lock() {
                        enc.reset();
                    }
                    // Release relay tunnels cleanly once the dual-send overlap window completes:
                    // - MASQUE/WS tunnels are released so GSO unlocks on Direct P2P;
                    // - In `assist_only` Punch-Assist Bootstrap mode (without persistent BGP Assist),
                    //   Hub UDP `3479` relay_route is also immediately cleared so server traffic hits 0!
                    let release_udp_assist = ctrl_assist_only_grant && !ctrl_user_bgp_assist;
                    if release_udp_assist
                        || ctrl_mux.has_masque_relay()
                        || ctrl_mux.has_ws_relay()
                        || ctrl_cf_ws_bg_slot
                            .lock()
                            .unwrap_or_else(|e| e.into_inner())
                            .is_some()
                    {
                        let clean_mux = ctrl_mux.clone();
                        let clean_masque = ctrl_masque_slot.clone();
                        let clean_cf = ctrl_cf_slot.clone();
                        let clean_cf_ws_bg = ctrl_cf_ws_bg_slot.clone();
                        tokio::spawn(async move {
                            let wait_start = Instant::now();
                            tokio::time::sleep(overlap + Duration::from_millis(250)).await;
                            // Always gate relay teardown on `is_direct_confirmed()` (matching Viewer's
                            // ~1400ms confirmation window) even when `release_udp_assist` is true so a
                            // late Relay rollback never fails with "no armed relay target available".
                            let confirm_deadline =
                                wait_start + overlap + Duration::from_millis(1400);
                            while Instant::now() < confirm_deadline {
                                if !clean_mux.is_current_direct(local_switch, peer_addr) {
                                    return;
                                }
                                if clean_mux.is_direct_confirmed() {
                                    break;
                                }
                                tokio::time::sleep(Duration::from_millis(25)).await;
                            }
                            let retired = clean_mux.retire_relay_tunnels_for_confirmed_switch(
                                local_switch, peer_addr, release_udp_assist, || {
                                if let Some(bg) = clean_cf_ws_bg.lock().unwrap_or_else(|e| e.into_inner()).take() {
                                    bg.disarm(None);
                                }
                                *clean_cf.lock().unwrap_or_else(|e| e.into_inner()) = None;
                                *clean_masque.lock().unwrap_or_else(|e| e.into_inner()) = None;
                            });
                            if retired { let _ = clean_mux.refresh_transmit_segments(); }
                        });
                    }
                    // Atomically update live RouteKind, pacing, FEC & DF-PMTU so HostVideoSender,
                    // Governor, NetSqc, IdrArbiter & LinkCoordinator immediately unlock P2P/LAN
                    // ceilings on promotion instead of staying throttled at RelayBackup defaults!
                    let promoted_route = match sw.route_kind {
                        0 => RouteKind::LanDirect,
                        1 => RouteKind::Ipv6Direct,
                        2 => RouteKind::Ipv4P2p,
                        _ => RouteKind::RelayBackup,
                    };
                    ctrl_live_route.store(route_to_u8(promoted_route), AtomicOrdering::Release);
                    if sw.route_kind <= 2 {
                        ctrl_assist_bootstrap_only.store(false, AtomicOrdering::Release);
                        idr_flag.store(true, AtomicOrdering::Release);
                        if let Ok(mut f) = ctrl_fec_ratio.lock() {
                            if sw.route_kind == 0 {
                                *f = 0.0;
                            } else if !ctrl_cellular_link && *f > 0.06 {
                                *f = 0.06;
                            }
                        }
                        let cur_kbps = ctrl_pacing_kbps.load(AtomicOrdering::Relaxed);
                        if cur_kbps <= 4_000 {
                            ctrl_pacing_kbps.store(16_000, AtomicOrdering::Relaxed);
                        }
                        let cur_fps = ctrl_pacing_fps.load(AtomicOrdering::Relaxed);
                        if cur_fps <= 30 {
                            ctrl_pacing_fps.store(60, AtomicOrdering::Relaxed);
                        }
                        let is_lan_probe = sw.route_kind == 0;
                        let route_payload_cap =
                            if is_lan_probe && peer_addr.is_ipv4() && !ctrl_hotspot_link {
                                1360usize
                            } else if is_lan_probe && peer_addr.is_ipv4() {
                                1280usize
                            } else {
                                1260usize
                            };
                        // Keep non-LAN (5G/IPv6 P2P) at conservative 1140B (<1200B IP) until
                        // DF-PMTU verification succeeds, preventing 1280B cellular MTU blackholes!
                        let init_payload = if is_lan_probe {
                            route_payload_cap
                        } else {
                            qlink_media::fec::SAFE_FALLBACK_SHARD_PAYLOAD
                        };
                        ctrl_max_shard_payload.store(init_payload, AtomicOrdering::Relaxed);
                        let mtu_mux = ctrl_mux.clone();
                        let mtu_slot = ctrl_max_shard_payload.clone();
                        tokio::spawn(async move {
                            let timeout = if is_lan_probe {
                                Duration::from_millis(120)
                            } else {
                                Duration::from_millis(250)
                            };
                            let res = qlink_net::pmtu::probe_lan_pmtu(peer_addr, timeout).await;
                            if res.df_verified && mtu_mux.is_current_direct(local_switch, peer_addr) {
                                let safe_payload = res
                                    .max_shard_payload
                                    .min(route_payload_cap)
                                    .max(MAX_SHARD_PAYLOAD);
                                mtu_slot.store(safe_payload, AtomicOrdering::Relaxed);
                            }
                        });
                    }
                    if let Ok(mut g) = ctrl_gov.lock() {
                        g.on_path_switched(sw.route_kind == 0, sw.route_kind <= 2);
                        g.set_fast_ramp(sw.route_kind == 0);
                        if sw.route_kind == 0 && !ctrl_cellular_link {
                            g.set_fec_floor(0.0);
                        }
                    }
                    // Echo `SwitchPath` back on Stream 0 as `SwitchPathAck` so Viewer confirms
                    // Host promotion before releasing Hub relay!
                    let _ = ctrl_out_tx
                        .send(ControlMessage {
                            seq: 0,
                            ts_ms: now_ms(),
                            payload: Some(ControlPayload::SwitchPath(
                                qlink_proto::control::SwitchPath {
                                    epoch: sw.epoch,
                                    route_kind: sw.route_kind,
                                    peer_addr: peer_addr.to_string(),
                                    overlap_ms: sw.overlap_ms,
                                },
                            )),
                        })
                        .await;
                    qlink_media::metrics::emit_decision_trace(
                        qlink_media::metrics::ControllerSource::PathMigration,
                        qlink_media::metrics::DecisionParam::PathSwitched,
                        f64::from(sw.route_kind),
                        f64::from(sw.overlap_ms),
                        "switch_path_control_msg",
                        qlink_media::metrics::DecisionContext::default(),
                    );
                    tracing::info!(
                        epoch = sw.epoch,
                        peer = %peer_addr,
                        overlap_ms = sw.overlap_ms,
                        "Host executed SwitchPath hot promotion with dual-send overlap & SwitchPathAck"
                    );
                } else {
                    tracing::warn!(
                        epoch = sw.epoch,
                        route_kind = sw.route_kind,
                        want_v6,
                        reported_peer = %sw.peer_addr,
                        "Host skipped SwitchPath: no verified known_direct address for requested IP family"
                    );
                }
                continue;
            }
            if let Some(ControlPayload::Input(ev)) = msg.payload {
                let ready = {
                    let mut guard = ctrl_discrete_seq.lock().unwrap_or_else(|e| e.into_inner());
                    guard.push_reliable(ev)
                };
                for out_ev in ready {
                    if in_tx
                        .send(ControlMessage {
                            seq: msg.seq,
                            ts_ms: msg.ts_ms,
                            payload: Some(ControlPayload::Input(out_ev)),
                        })
                        .await
                        .is_err()
                    {
                        if let Some(cancel_tx) = active_birthday_cancel.take() {
                            let _ = cancel_tx.send(true);
                        }
                        return;
                    }
                }
                continue;
            }
            if in_tx.send(msg).await.is_err() {
                break;
            }
        }
        if let Some(cancel_tx) = active_birthday_cancel.take() {
            let _ = cancel_tx.send(true);
        }
    });

    let _ = normalize_target(mux_handle.local_addr(), won.peer_addr);
    tracing::info!(
        session_id = %req.session_id,
        viewer = %req.viewer_device_id,
        route = won.route.label(),
        "Host accepted E2EE QUIC peer"
    );

    let host_netmon_handle = if !allow_loopback_cands {
        let nm_mux = mux_handle.clone();
        let nm_conn = conn.clone();
        let nm_ctrl_tx = out_tx.clone();
        let nm_seen = seen_viewer_direct.clone();
        let nm_gen = host_cand_generation.clone();
        let nm_live_route = live_route.clone();
        Some(
            tokio::spawn(async move {
                let mut net_rx = qlink_net::netmon::subscribe_network_changes();
                loop {
                    tokio::select! {
                        _ = nm_conn.closed() => break,
                        res = net_rx.recv() => {
                            let Ok(ev) = res else { break; };
                            let new_gen = nm_gen.fetch_add(1, AtomicOrdering::AcqRel).saturating_add(1);
                            nm_mux.clear_known_direct();
                            if let Ok(mut g) = nm_seen.lock() {
                                g.clear();
                            }
                            let _ = nm_mux.rebind_sockets_for_handover();
                            let _ = nm_mux.enable_tun_bypass();
                            if let Some(alias) = nm_mux.alias_snapshot() {
                                if let Some(relay) = alias.armed_relay {
                                    for _ in 0..2 {
                                        let _ = nm_mux
                                            .register_with_relay(relay.server_addr, relay.session_token)
                                            .await;
                                    }
                                    if matches!(alias.active, PhysicalTarget::Direct(_)) {
                                        nm_mux.switch_alias_with_dual_send(
                                            PhysicalTarget::UdpRelay(relay),
                                            Duration::from_millis(250),
                                        );
                                        nm_live_route.store(
                                            route_to_u8(RouteKind::RelayBackup),
                                            AtomicOrdering::Release,
                                        );
                                    }
                                }
                            }
                            let (fresh_cands, _) =
                                gather_instant_candidates(nm_mux.local_addr().port());
                            let mut addrs: Vec<String> =
                                fresh_cands.into_iter().map(|c| c.addr).collect();
                            if let Some(obs) = nm_mux.relay_observed_addr() {
                                let s = obs.to_string();
                                if !addrs.contains(&s) {
                                    addrs.push(s);
                                }
                            }
                            tracing::info!(
                                seq = ev.seq,
                                generation = new_gen,
                                addrs = addrs.len(),
                                "Host session netmon detected interface change; pushing generation-tagged CandidateUpdate"
                            );
                            let _ = nm_ctrl_tx
                                .send(ControlMessage {
                                    seq: 0,
                                    ts_ms: now_ms(),
                                    payload: Some(ControlPayload::CandidateUpdate(
                                        qlink_proto::control::CandidateUpdate {
                                            addrs,
                                            nat_hint: 0,
                                            network_changed: true,
                                            generation: new_gen,
                                        },
                                    )),
                                })
                                .await;
                        }
                    }
                }
            })
            .abort_handle(),
        )
    } else {
        None
    };

    let (bg_disarmed_opt, bg_abort_opt) = bg_relay_guard.into_peer_parts();
    let peer = HostPeer {
        session_id: req.session_id,
        viewer_device_id: req.viewer_device_id,
        same_account: req.same_account,
        path: won,
        live_route,
        conn,
        _endpoint: endpoint,
        _mux: mux_handle,
        _ws_relay_guard: ws_relay_guard,
        _cf_relay: cf_relay_slot,
        _cf_ws_bg: cf_ws_bg_slot,
        _masque_relay: masque_relay_slot,
        _relay_race_disarmed: bg_disarmed_opt,
        _bg_relay_abort: bg_abort_opt,
        control_tx: out_tx,
        control_rx: in_rx,
        mic_rx,
        fast_mouse_rx,
        fast_input_tx,
        fast_input_rx,
        fast_touch_rx,
        discrete_seq,
        audio_stream_tx: Arc::new(Mutex::new(None)),
        governor,
        fec_ratio,
        idr_requested,
        pacing_bitrate_kbps,
        pacing_fps,
        last_admitted: Default::default(),
        rtt_baseline: Default::default(),
        media_window: Default::default(),
        last_idr_state: Arc::new(Mutex::new(None)),
        session_started: Instant::now(),
        pacer,
        max_shard_payload,
        capability_mask,
        _probe_responder: probe_responder_handle,
        _trickle_tee: trickle_tee_guard.0.take(),
        _netmon_handle: host_netmon_handle,
        host_cand_generation,
        _assist_pump: assist_pump_handle,
        bgp_assist,
        assist_relay_backup: resolved_grant_relay,
        _portmap_lease: host_portmap_lease,
        _qlog: qlog_handle,
        ltr_invalidate_rx,
        cc_bridge: Some(cc_bridge),
        supports_sliding_rlnc,
        rlnc_encoder,
        assist_bootstrap_only,
        _active_session_guard: Some(active_session_guard),
    };
    let _ = peer_tx.send(peer).await;
    Ok(())
}

/// Computes the keyed-BLAKE3 response token for Zero-Hub offline LAN assist-code authentication.
pub fn compute_lan_auth_mac(assist_code: &str, nonce: &[u8]) -> [u8; 32] {
    let key = blake3::derive_key("qlink-v2.2-direct-lan-assist-auth", assist_code.trim().as_bytes());
    *blake3::keyed_hash(&key, nonce).as_bytes()
}

/// Phase 2.3: Zero-Hub Offline Direct LAN Host Listener.
///
/// Allows same-account peers (via HMAC-blinded LAN discovery) AND cross-account/VLAN peers
/// (via manual `LAN IP:Port + Assist Code`) to connect directly over E2EE QUIC with ZERO Hub!
pub struct HostDirectLanListener {
    local_quic_addr: SocketAddr,
    discovery_addr: Option<SocketAddr>,
    _advertiser: Option<LanBeaconAdvertiser>,
    task: tokio::task::JoinHandle<()>,
}

impl HostDirectLanListener {
    pub async fn bind(
        identity: DeviceIdentity,
        quic_bind_port: u16,
        account_secret: Option<Vec<u8>>,
        discovery_port: Option<u16>,
        discovery_bind_ip: Ipv4Addr,
        assist_code: String,
        peer_tx: mpsc::Sender<HostPeer>,
    ) -> Result<Self> {
        let (mux_sock, mux_handle, _ch) = bind_mux_socket(quic_bind_port)?;
        let local_quic_addr = mux_handle.local_addr();
        let lan_ack_profile = local_default_ack_profile(true);
        let server_cfg =
            identity.quic_server_config_with_mtu_and_profile(None, 1472, lan_ack_profile)?;
        let runtime = quinn::default_runtime().ok_or_else(|| anyhow!("no async runtime"))?;
        let mut ep_cfg = qlink_net::mux::mux_endpoint_config();
        ep_cfg.max_udp_payload_size(1472)?;
        let endpoint = quinn::Endpoint::new_with_abstract_socket(
            ep_cfg,
            Some(server_cfg),
            Arc::new(mux_sock),
            runtime,
        )?;

        let advertiser = if let (Some(secret), Some(d_port)) = (account_secret, discovery_port) {
            Some(LanBeaconAdvertiser::start(
                &secret,
                local_quic_addr.port(),
                d_port,
                discovery_bind_ip,
            )?)
        } else {
            None
        };
        let discovery_addr = advertiser.as_ref().map(|a| a.local_addr());

        let task_mux = mux_handle.clone();
        let host_pubkey = identity.public_key_bytes();
        let session_registry = session_registry_for_host(host_pubkey);
        let task = tokio::spawn(async move {
            while let Some(incoming) = endpoint.accept().await {
                let peer_tx = peer_tx.clone();
                let assist = assist_code.clone();
                let ep_clone = endpoint.clone();
                let mux_clone = task_mux.clone();
                let reg_clone = session_registry.clone();
                tokio::spawn(async move {
                    if let Err(e) = accept_direct_lan_connection(
                        incoming,
                        ep_clone,
                        mux_clone,
                        assist,
                        host_pubkey,
                        lan_ack_profile,
                        reg_clone,
                        peer_tx,
                    )
                    .await
                    {
                        tracing::debug!(error = %e, "Direct LAN peer rejected or disconnected");
                    }
                });
            }
        });

        Ok(Self {
            local_quic_addr,
            discovery_addr,
            _advertiser: advertiser,
            task,
        })
    }

    pub fn local_quic_addr(&self) -> SocketAddr {
        self.local_quic_addr
    }

    pub fn discovery_addr(&self) -> Option<SocketAddr> {
        self.discovery_addr
    }
}

impl Drop for HostDirectLanListener {
    fn drop(&mut self) {
        self.task.abort();
    }
}

#[allow(clippy::too_many_arguments)]
async fn accept_direct_lan_connection(
    incoming: quinn::Incoming,
    endpoint: quinn::Endpoint,
    mux_handle: MuxHandle,
    assist_code: String,
    host_pubkey: [u8; 32],
    lan_ack_profile: AckPathProfile,
    session_registry: ActiveViewerSessionRegistry,
    peer_tx: mpsc::Sender<HostPeer>,
) -> Result<()> {
    static LAN_SESSION_SEQ: AtomicU64 = AtomicU64::new(1);
    let conn = tokio::time::timeout(Duration::from_secs(5), incoming)
        .await
        .map_err(|_| anyhow!("direct LAN QUIC handshake timed out"))??;
    let viewer_pubkey = qlink_net::identity::extract_peer_ed25519_pubkey(&conn);
    if viewer_pubkey == Some(host_pubkey) {
        conn.close(1u32.into(), b"self-control rejected");
        return Err(anyhow!("direct LAN self-control connection rejected"));
    }
    let session_id = format!(
        "lan-direct-{}-{}",
        now_ms(),
        LAN_SESSION_SEQ.fetch_add(1, AtomicOrdering::Relaxed)
    );
    let peer_addr = unwrap_v4_mapped(conn.remote_address());

    let (mut ctrl_send, mut ctrl_recv) =
        tokio::time::timeout(Duration::from_secs(5), conn.accept_bi())
            .await
            .map_err(|_| anyhow!("direct LAN control stream timed out"))??;
    let _ = ctrl_send.set_priority(0);
    // Read 1-byte QUIC stream-open trigger (`0x01`) sent by Viewer so `open_bi` materializes on the wire.
    let mut open_tag = [0u8; 1];
    tokio::time::timeout(Duration::from_secs(5), ctrl_recv.read_exact(&mut open_tag))
        .await
        .map_err(|_| anyhow!("direct LAN stream tag timed out"))??;
    if open_tag[0] != 0x01 {
        conn.close(1u32.into(), b"invalid direct lan tag");
        return Err(anyhow!("unexpected direct LAN stream tag: {}", open_tag[0]));
    }

    // Zero-Hub Assist-Code Challenge-Response (never sends plaintext code over the wire!)
    let mut nonce = [0u8; 16];
    rand::thread_rng().fill_bytes(&mut nonce);
    write_control(
        &mut ctrl_send,
        &ControlMessage {
            seq: 0,
            ts_ms: now_ms(),
            payload: Some(ControlPayload::AuthChallenge(AuthChallenge {
                required: true,
                salt: Vec::new(),
                nonce: nonce.to_vec(),
            })),
        },
    )
    .await?;

    let resp = tokio::time::timeout(Duration::from_secs(5), read_control(&mut ctrl_recv))
        .await
        .map_err(|_| anyhow!("direct LAN auth response timed out"))??
        .ok_or_else(|| anyhow!("direct LAN peer closed before auth"))?;

    let expected_mac = compute_lan_auth_mac(&assist_code, &nonce);
    let mac_ok = match resp.payload {
        Some(ControlPayload::AuthResponse(ar)) => hex::decode(&ar.proof_hex)
            .ok()
            .is_some_and(|raw| {
                raw.len() == 32
                    && raw
                        .iter()
                        .zip(expected_mac.iter())
                        .fold(0u8, |acc, (a, b)| acc | (a ^ b))
                        == 0
            }),
        _ => false,
    };
    if !mac_ok {
        conn.close(1u32.into(), b"invalid assist code");
        return Err(anyhow!("direct LAN assist code authentication failed"));
    }

    // Direct LAN sessions join the same host `ActiveViewerSessionRegistry` ONLY AFTER assist-code
    // authentication succeeds, so invalid auth never kills a live session while valid non-`tools_only`
    // reconnects preempt stale signaling or LAN sessions without disturbing `tools_only` peers.
    let tools_only = qlink_net::identity::is_file_tools_connection(&conn);
    let lan_reg_viewer_id = viewer_pubkey
        .map(|pk| qlink_net::identity::derive_device_id(&pk))
        .unwrap_or_else(|| format!("LAN-{peer_addr}"));
    let _ = session_registry.evict_and_reserve(&lan_reg_viewer_id, tools_only, session_id.clone());
    let active_session_guard = ActiveSessionCleanup {
        registry: session_registry.clone(),
        viewer_device_id: lan_reg_viewer_id.clone(),
        tools_only,
        session_id: session_id.clone(),
    };
    if !session_registry.promote_established(
        &lan_reg_viewer_id,
        tools_only,
        &session_id,
        HostPeerCloseHandle(conn.clone()),
    ) {
        return Err(anyhow!("direct LAN session superseded by newer reconnect"));
    }
    let qlog_handle = spawn_qlog_sampler(&conn, "host-lan", &session_id, lan_ack_profile);

    let (out_tx, mut out_rx) = mpsc::channel::<ControlMessage>(128);
    let (in_tx, in_rx) = mpsc::channel::<ControlMessage>(256);
    let (mic_tx, mic_rx) = mpsc::channel::<crate::viewer::AudioDatagram>(64);
    let (fast_mouse_tx, fast_mouse_rx) = watch::channel::<Option<(u32, f32, f32)>>(None);
    let (fast_input_tx, fast_input_rx) = mpsc::channel::<InputEvent>(1024);
    let (fast_touch_tx, fast_touch_rx) =
        mpsc::channel::<qlink_proto::media::FastTouchDatagram>(256);
    let discrete_seq = Arc::new(Mutex::new(DiscreteInputSequencer::default()));
    let idr_requested = Arc::new(std::sync::atomic::AtomicBool::new(true));

    let pacer_conn = conn.clone();
    let pacer = Arc::new(MicroPacer::new(Arc::new(move |pkt| {
        if let Err(e) = pacer_conn.send_datagram(pkt) {
            tracing::warn!(error = %e, max_dgram = ?pacer_conn.max_datagram_size(), "Direct LAN MicroPacer send_datagram failed");
        }
    })));
    // Keep safe initial LAN shard payload <=1320B (leaves >=120B headroom for Wi-Fi/QUIC/PPPoE).
    let initial_payload = conn
        .max_datagram_size()
        .map(|m| {
            let avail = m.saturating_sub(40) & !1;
            if avail >= 1200 {
                avail.min(1320)
            } else {
                MAX_SHARD_PAYLOAD
            }
        })
        .unwrap_or(MAX_SHARD_PAYLOAD);
    let max_shard_payload = Arc::new(AtomicUsize::new(initial_payload));

    let capability_mask = Arc::new(AtomicU32::new(qlink_proto::capability::CAP_ALL_KNOWN));
    let (ltr_invalidate_tx, ltr_invalidate_rx) = mpsc::unbounded_channel::<u32>();
    let supports_sliding_rlnc = Arc::new(AtomicBool::new(false));
    let rlnc_encoder = Arc::new(Mutex::new(SlidingRlncEncoder::new()));
    let dg_conn = conn.clone();
    let dg_input_tx = fast_input_tx.clone();
    let dg_discrete_seq = discrete_seq.clone();
    let dg_pacer = pacer.clone();
    let dg_cap_mask = capability_mask.clone();
    let dg_idr = idr_requested.clone();
    let dg_touch_tx = fast_touch_tx.clone();
    tokio::spawn(async move {
        let mut last_mouse_seq: Option<u32> = None;
        let mut last_rel_seq: Option<u32> = None;
        let mut last_wheel_seq: Option<u32> = None;
        let mut last_touch_seq: Option<u32> = None;
        while let Ok(dgram) = dg_conn.read_datagram().await {
            let live_caps = dg_cap_mask.load(AtomicOrdering::Acquire);
            if let Some(nack) = NackShardsDatagram::decode(dgram.clone()) {
                // v3.1 #11: `0x24` video shard NACK gated by `CAP_VIEW`.
                if qlink_proto::capability::caps_allow(live_caps, qlink_proto::capability::CAP_VIEW) {
                    if nack.is_ltr_invalidate() {
                        if !qlink_proto::media::is_ltr_disabled() {
                            let _ = ltr_invalidate_tx.send(nack.frame_id);
                        } else {
                            dg_idr.store(true, AtomicOrdering::Release);
                        }
                    } else {
                        let _ = dg_pacer.handle_nack(nack);
                    }
                }
                continue;
            }
            if let Some(m) = FastMouseDatagram::decode(dgram.clone()) {
                if !qlink_proto::capability::caps_allow(live_caps, qlink_proto::capability::CAP_CONTROL) {
                    continue;
                }
                let is_newer = match last_mouse_seq {
                    None => true,
                    Some(prev) => m.seq != prev && m.seq.wrapping_sub(prev) < 0x8000_0000,
                };
                if is_newer {
                    last_mouse_seq = Some(m.seq);
                    let _ = fast_mouse_tx.send(Some((m.seq, m.x, m.y)));
                }
                continue;
            }
            if let Some(rel) = FastMouseRelDatagram::decode(dgram.clone()) {
                if !qlink_proto::capability::caps_allow(live_caps, qlink_proto::capability::CAP_CONTROL) {
                    continue;
                }
                let is_newer = match last_rel_seq {
                    None => true,
                    Some(prev) => rel.seq != prev && rel.seq.wrapping_sub(prev) < 0x8000_0000,
                };
                if is_newer {
                    last_rel_seq = Some(rel.seq);
                    let _ = dg_input_tx.try_send(InputEvent {
                        event: Some(InputKind::MouseRel(MouseMoveRel {
                            dx: rel.dx,
                            dy: rel.dy,
                        })),
                    });
                }
                continue;
            }
            if let Some(wh) = FastWheelDatagram::decode(dgram.clone()) {
                if !qlink_proto::capability::caps_allow(live_caps, qlink_proto::capability::CAP_CONTROL) {
                    continue;
                }
                let is_newer = match last_wheel_seq {
                    None => true,
                    Some(prev) => wh.seq != prev && wh.seq.wrapping_sub(prev) < 0x8000_0000,
                };
                if is_newer {
                    last_wheel_seq = Some(wh.seq);
                    let _ = dg_input_tx.try_send(InputEvent {
                        event: Some(InputKind::MouseWheel(MouseWheel {
                            dx: wh.dx as i32,
                            dy: wh.dy as i32,
                        })),
                    });
                }
                continue;
            }
            if let Some(disc) = FastDiscreteInputDatagram::decode(dgram.clone()) {
                if !qlink_proto::capability::caps_allow(live_caps, qlink_proto::capability::CAP_CONTROL) {
                    continue;
                }
                if dg_input_tx.capacity() >= 65 {
                    let ready = {
                        let mut guard = dg_discrete_seq.lock().unwrap_or_else(|e| e.into_inner());
                        guard.push_datagram(disc)
                    };
                    for ev in ready {
                        let _ = dg_input_tx.send(ev).await;
                    }
                }
                continue;
            }
            if let Some(touch) = qlink_proto::media::FastTouchDatagram::decode(dgram.clone()) {
                if !qlink_proto::capability::caps_allow(live_caps, qlink_proto::capability::CAP_CONTROL) {
                    continue;
                }
                let newer = last_touch_seq.map_or(true, |prev| {
                    touch.seq != prev && touch.seq.wrapping_sub(prev) < 0x8000_0000
                });
                if newer {
                    last_touch_seq = Some(touch.seq);
                    let _ = dg_touch_tx.try_send(touch);
                }
                continue;
            }
            if let Some((ahdr, apayload)) = qlink_proto::media::AudioPacketHeader::decode(dgram) {
                if ahdr.kind == qlink_proto::media::MEDIA_MIC_ADPCM
                    && qlink_proto::capability::caps_allow(live_caps, qlink_proto::capability::CAP_MIC)
                {
                    let _ = mic_tx.try_send(crate::viewer::AudioDatagram {
                        kind: ahdr.kind,
                        seq: ahdr.seq,
                        timestamp_48k: ahdr.timestamp_48k,
                        payload: apayload,
                    });
                }
            }
        }
    });

    tokio::spawn(async move {
        while let Some(mut msg) = out_rx.recv().await {
            if let Some(ControlPayload::HostStatus(ref mut st)) = msg.payload {
                st.supports_relay_rollback = true;
            }
            if write_control(&mut ctrl_send, &msg).await.is_err() {
                break;
            }
        }
    });

    let idr_flag = idr_requested.clone();
    let ctrl_discrete_seq = discrete_seq.clone();
    let ctrl_rlnc_flag = supports_sliding_rlnc.clone();
    let ctrl_rlnc_enc = rlnc_encoder.clone();
    tokio::spawn(async move {
        while let Ok(Some(msg)) = read_control(&mut ctrl_recv).await {
            if let Some(ControlPayload::Hello(ref h)) = msg.payload {
                let prev = ctrl_rlnc_flag.swap(h.supports_sliding_rlnc_v1, AtomicOrdering::AcqRel);
                if !h.supports_sliding_rlnc_v1 && prev {
                    if let Ok(mut enc) = ctrl_rlnc_enc.lock() {
                        enc.reset();
                    }
                }
            }
            if matches!(msg.payload, Some(ControlPayload::RequestIdr(_))) {
                idr_flag.store(true, std::sync::atomic::Ordering::Release);
            }
            if let Some(ControlPayload::Input(ev)) = msg.payload {
                let ready = {
                    let mut guard = ctrl_discrete_seq.lock().unwrap_or_else(|e| e.into_inner());
                    guard.push_reliable(ev)
                };
                for out_ev in ready {
                    if in_tx
                        .send(ControlMessage {
                            seq: msg.seq,
                            ts_ms: msg.ts_ms,
                            payload: Some(ControlPayload::Input(out_ev)),
                        })
                        .await
                        .is_err()
                    {
                        return;
                    }
                }
                continue;
            }
            if in_tx.send(msg).await.is_err() {
                break;
            }
        }
    });

    let mut governor = Governor::default();
    governor.set_fast_ramp(true);
    let peer = HostPeer {
        session_id,
        viewer_device_id: format!("LAN-{peer_addr}"),
        same_account: true,
        path: WonPath {
            route: RouteKind::LanDirect,
            peer_addr,
            rtt_ms: conn.rtt().as_secs_f64() * 1000.0,
            hotspot_link: false,
        },
        live_route: Arc::new(std::sync::atomic::AtomicU8::new(route_to_u8(RouteKind::LanDirect))),
        conn,
        _endpoint: endpoint,
        _mux: mux_handle,
        _ws_relay_guard: None,
        _cf_relay: Arc::new(Mutex::new(None)),
        _cf_ws_bg: Arc::new(Mutex::new(None)),
        _masque_relay: Arc::new(Mutex::new(None)),
        _relay_race_disarmed: None,
        _bg_relay_abort: None,
        control_tx: out_tx,
        control_rx: in_rx,
        mic_rx,
        fast_mouse_rx,
        fast_input_tx,
        fast_input_rx,
        fast_touch_rx,
        discrete_seq,
        audio_stream_tx: Arc::new(Mutex::new(None)),
        governor: Arc::new(Mutex::new(governor)),
        fec_ratio: Arc::new(Mutex::new(0.0)),
        idr_requested,
        pacing_bitrate_kbps: Arc::new(AtomicU32::new(32_000)),
        pacing_fps: Arc::new(AtomicU32::new(60)),
        last_admitted: Default::default(),
        rtt_baseline: Default::default(),
        media_window: Default::default(),
        last_idr_state: Arc::new(Mutex::new(None)),
        session_started: Instant::now(),
        pacer,
        max_shard_payload,
        capability_mask,
        _probe_responder: None,
        _trickle_tee: None,
        _netmon_handle: None,
        host_cand_generation: Arc::new(AtomicU64::new(0)),
        _assist_pump: None,
        bgp_assist: None,
        assist_relay_backup: None,
        _portmap_lease: Arc::new(Mutex::new(None)),
        _qlog: qlog_handle,
        ltr_invalidate_rx,
        cc_bridge: None,
        supports_sliding_rlnc,
        rlnc_encoder,
        assist_bootstrap_only: Arc::new(AtomicBool::new(false)),
        _active_session_guard: Some(active_session_guard),
    };
    let _ = peer_tx.send(peer).await;
    Ok(())
}

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as u64
}

fn is_usable_signaled_direct(
    sa: SocketAddr,
    allow_private_lan: bool,
    allow_loopback: bool,
) -> bool {
    match sa {
        SocketAddr::V4(v4) => {
            let ip = *v4.ip();
            if v4.port() == 0
                || ip.is_unspecified()
                || ip.is_multicast()
                || ip == std::net::Ipv4Addr::new(198, 19, 254, 254)
            {
                return false;
            }
            if ip.is_loopback() {
                return allow_loopback;
            }
            if qlink_net::upnp::is_routable_public_v4(ip) {
                return true;
            }
            !ip.is_link_local() && allow_private_lan
        }
        SocketAddr::V6(v6) => {
            let ip = *v6.ip();
            if v6.port() == 0 || ip.is_unspecified() || ip.is_multicast() {
                return false;
            }
            if ip.is_loopback() {
                return allow_loopback;
            }
            if qlink_net::nic::is_public_v6(ip) {
                return true;
            }
            (ip.segments()[0] & 0xffc0) != 0xfe80 && allow_private_lan
        }
    }
}

fn filter_host_punch_addrs(
    raw: &[String],
    allow_private_lan: bool,
    allow_loopback: bool,
) -> Vec<String> {
    let mut pub_v4 = Vec::new();
    let mut pub_v6 = Vec::new();
    let mut lan = Vec::new();
    for s in raw {
        let Ok(sa) = s.parse::<SocketAddr>() else {
            continue;
        };
        if !is_usable_signaled_direct(sa, allow_private_lan, allow_loopback) {
            continue;
        }
        match sa {
            SocketAddr::V4(v4) if qlink_net::upnp::is_routable_public_v4(*v4.ip()) => {
                if !pub_v4.contains(&sa) {
                    pub_v4.push(sa);
                }
            }
            SocketAddr::V6(v6) if qlink_net::nic::is_public_v6(*v6.ip()) => {
                if !pub_v6.contains(&sa) {
                    pub_v6.push(sa);
                }
            }
            _ => {
                if !lan.contains(&sa) {
                    lan.push(sa);
                }
            }
        }
    }
    pub_v4
        .into_iter()
        .chain(pub_v6)
        .chain(lan)
        .map(|sa| sa.to_string())
        .collect()
}

async fn await_relay_grant(
    grant_rx: oneshot::Receiver<Option<RelayGrant>>,
) -> Result<Option<RelayGrant>> {
    tokio::time::timeout(Duration::from_secs(10), grant_rx)
        .await
        .map_err(|_| anyhow!("Hub relay negotiation timed out"))?
        .map_err(|_| anyhow!("Hub relay negotiation closed before acknowledgement"))
}

#[cfg(test)]
mod handover_tests;

#[cfg(test)]
mod relay_negotiation_tests {
    use super::*;

    #[tokio::test]
    async fn delayed_grant_never_silently_switches_to_websocket() {
        let (tx, rx) = oneshot::channel();
        tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(80)).await;
            tx.send(Some(RelayGrant {
                relay_udp_addr: "127.0.0.1:3479".into(),
                relay_tls_addr: String::new(),
                session_token: vec![7; 16],
                expires_at_unix: 0,
                ..Default::default()
            }))
            .unwrap();
        });
        let grant = await_relay_grant(rx).await.unwrap().unwrap();
        assert_eq!(grant.session_token, vec![7; 16]);
    }

    #[tokio::test]
    async fn websocket_requires_explicit_ack_and_closed_channel_is_error() {
        let (tx, rx) = oneshot::channel();
        tx.send(None).unwrap();
        assert!(await_relay_grant(rx).await.unwrap().is_none());
        let (tx, rx) = oneshot::channel();
        drop(tx);
        assert!(await_relay_grant(rx).await.is_err());
    }

    #[test]
    fn red_team_post_idr_backlog_grace_prevents_self_oscillating_idr_storm() {
        let t0 = Instant::now();
        // Normal cross-network P2P at 12 Mbps, 60fps: 112 KiB floor protects 1440p/4K P-frames + RS-FEC
        let steady = compute_backlog_limit(RouteKind::Ipv4P2p, false, 12_000, 60, None, t0);
        assert_eq!(steady, 112 * 1024);
        // Right after emitting a 200 KiB IDR, P1 arriving 16ms later sees grace ceiling = 264 KiB
        // so P1 is NOT dropped by the IDR's own in-flight bytes!
        let during_grace = compute_backlog_limit(
            RouteKind::Ipv4P2p,
            false,
            12_000,
            60,
            Some((t0, 200 * 1024)),
            t0 + Duration::from_millis(16),
        );
        assert_eq!(during_grace, 264 * 1024);
        // After grace window expires (2 frames @ 60fps = 33ms), steady low-latency ceiling resumes!
        let after_grace = compute_backlog_limit(
            RouteKind::Ipv4P2p,
            false,
            12_000,
            60,
            Some((t0, 200 * 1024)),
            t0 + Duration::from_millis(60),
        );
        assert_eq!(after_grace, 112 * 1024);

        // Keyframe backlog ceiling must keep >= 160 KiB recovery headroom on P2P (never 48 KiB deadlock!)
        let kf_p2p = compute_keyframe_backlog_limit(RouteKind::Ipv6Direct, false, steady);
        assert!(kf_p2p >= 160 * 1024, "P2P keyframe limit too low: {kf_p2p}");
        let kf_relay = compute_keyframe_backlog_limit(RouteKind::RelayBackup, false, steady);
        assert!(kf_relay >= 96 * 1024, "Relay keyframe limit too low: {kf_relay}");
    }

    #[tokio::test]
    async fn qlog_direct_lan_sampler_flushes_both_sides_on_drop() {
        struct QlogDirGuard(Option<std::ffi::OsString>);
        impl Drop for QlogDirGuard {
            fn drop(&mut self) {
                match self.0.take() {
                    Some(v) => unsafe { std::env::set_var("QLINK_QLOG_DIR", v) },
                    None => unsafe { std::env::remove_var("QLINK_QLOG_DIR") },
                }
            }
        }

        let _env_lock = DIRECT_LAN_QLOG_LOCK.lock().await;
        let dir = std::env::temp_dir().join(format!("qlink_core_qlog_lan_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let prev = std::env::var_os("QLINK_QLOG_DIR");
        unsafe { std::env::set_var("QLINK_QLOG_DIR", dir.as_os_str()) };
        let _guard = QlogDirGuard(prev);

        let host_id = DeviceIdentity::generate();
        let viewer_id = DeviceIdentity::generate();
        let (peer_tx, mut peer_rx) = mpsc::channel(4);
        let assist_code = "TEST-QLOG-77".to_string();
        let listener = HostDirectLanListener::bind(
            host_id,
            0,
            None,
            None,
            Ipv4Addr::LOCALHOST,
            assist_code.clone(),
            peer_tx,
        )
        .await
        .expect("HostDirectLanListener::bind");
        let port = listener.local_quic_addr().port();
        let target = qlink_net::lan_discovery::parse_direct_lan_target(
            &format!("127.0.0.1:{port}"),
            &assist_code,
        )
        .unwrap();

        let viewer = crate::viewer::ViewerSession::connect_direct_lan(&viewer_id, target)
            .await
            .expect("connect_direct_lan");
        let host_peer = tokio::time::timeout(Duration::from_secs(3), peer_rx.recv())
            .await
            .unwrap()
            .expect("HostPeer accepted");

        tokio::time::sleep(Duration::from_millis(75)).await;
        drop(viewer);
        drop(host_peer);
        drop(listener);

        let sqlogs: Vec<_> = std::fs::read_dir(&dir)
            .unwrap()
            .filter_map(|e| e.ok())
            .map(|e| e.path())
            .filter(|p| p.extension().and_then(|s| s.to_str()) == Some("sqlog"))
            .collect();
        assert!(
            sqlogs.len() >= 2,
            "expected host-lan and viewer-lan .sqlog files, got {}",
            sqlogs.len()
        );
        for p in &sqlogs {
            let raw = std::fs::read_to_string(p).unwrap();
            let recs: Vec<&str> = raw.split('\x1e').map(str::trim).filter(|s| !s.is_empty()).collect();
            assert!(recs.len() >= 2, "expected header + recovery events in {}", p.display());
            for r in recs {
                serde_json::from_str::<serde_json::Value>(r)
                    .unwrap_or_else(|e| panic!("invalid JSON-SEQ record in {}: {e}", p.display()));
            }
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn b3_ltr_nack_routes_to_ltr_rx_and_respects_kill_switch() {
        static ENV_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());
        let _lock = ENV_LOCK.lock().unwrap();
        let prev = std::env::var("QLINK_DISABLE_LTR").ok();
        std::env::remove_var("QLINK_DISABLE_LTR");
        struct Reset(Option<String>);
        impl Drop for Reset {
            fn drop(&mut self) {
                match &self.0 {
                    Some(v) => unsafe { std::env::set_var("QLINK_DISABLE_LTR", v) },
                    None => unsafe { std::env::remove_var("QLINK_DISABLE_LTR") },
                }
            }
        }
        let _reset = Reset(prev);

        let host_id = DeviceIdentity::generate();
        let viewer_id = DeviceIdentity::generate();
        let (peer_tx, mut peer_rx) = mpsc::channel(4);
        let assist_code = "TEST-B3-LTR-88".to_string();
        let listener = HostDirectLanListener::bind(
            host_id,
            0,
            None,
            None,
            Ipv4Addr::LOCALHOST,
            assist_code.clone(),
            peer_tx,
        )
        .await
        .expect("HostDirectLanListener::bind");
        let port = listener.local_quic_addr().port();
        let target = qlink_net::lan_discovery::parse_direct_lan_target(
            &format!("127.0.0.1:{port}"),
            &assist_code,
        )
        .unwrap();

        let viewer = crate::viewer::ViewerSession::connect_direct_lan(&viewer_id, target)
            .await
            .expect("connect_direct_lan");
        let mut host_peer = tokio::time::timeout(Duration::from_secs(3), peer_rx.recv())
            .await
            .unwrap()
            .expect("HostPeer accepted");

        // 等待并清空 Viewer 连接后自动发出的首帧 RequestIdr 控制消息
        tokio::time::sleep(Duration::from_millis(40)).await;
        let _ = host_peer.take_idr_request();
        let mut ltr_rx = host_peer.take_ltr_invalidate_rx();

        // 1. 发送 0x24 LTR-NACK -> 必须送达 ltr_invalidate_rx，不触发 idr_requested
        viewer
            .conn
            .send_datagram(NackShardsDatagram::for_ltr_invalidate(77).encode())
            .unwrap();
        let got_fid = tokio::time::timeout(Duration::from_secs(2), ltr_rx.recv())
            .await
            .unwrap()
            .expect("expected LTR frame_id");
        assert_eq!(got_fid, 77);
        assert!(!host_peer.take_idr_request());

        // 2. 实时开启 QLINK_DISABLE_LTR=1 -> 同一连接的 0x24 LTR-NACK 直接退回 idr_requested
        unsafe { std::env::set_var("QLINK_DISABLE_LTR", "1") };
        viewer
            .conn
            .send_datagram(NackShardsDatagram::for_ltr_invalidate(88).encode())
            .unwrap();
        let mut idr_triggered = false;
        for _ in 0..40 {
            if host_peer.take_idr_request() {
                idr_triggered = true;
                break;
            }
            tokio::time::sleep(Duration::from_millis(15)).await;
        }
        assert!(idr_triggered, "QLINK_DISABLE_LTR=1 must immediately fall back to IDR request");
        assert!(ltr_rx.try_recv().is_err());

        drop(viewer);
        drop(host_peer);
        drop(listener);
    }

    #[test]
    fn epoch_rtt_baseline_resets_on_path_epoch_change() {
        let t0 = Instant::now();
        let mut bl = EpochRttBaseline::default();
        // Direct path (epoch 0): 5ms baseline RTT -> 0ms excess.
        assert_eq!(bl.observe_excess(0, Duration::from_millis(5), t0), Duration::ZERO);
        assert_eq!(
            bl.observe_excess(0, Duration::from_millis(7), t0 + Duration::from_millis(100)),
            Duration::from_millis(2)
        );

        // Fallback Direct (5ms) -> Relay (45ms) bumps path_epoch to 1:
        // must immediately reset baseline to 45ms so excess is 0ms (NOT 40ms taint!).
        assert_eq!(
            bl.observe_excess(1, Duration::from_millis(45), t0 + Duration::from_millis(200)),
            Duration::ZERO
        );
        assert_eq!(
            bl.observe_excess(1, Duration::from_millis(48), t0 + Duration::from_millis(300)),
            Duration::from_millis(3)
        );

        // Genuine Relay queuing spike (45ms -> 85ms) on same epoch 1 reports 40ms excess (>=25ms).
        assert_eq!(
            bl.observe_excess(1, Duration::from_millis(85), t0 + Duration::from_millis(400)),
            Duration::from_millis(40)
        );

        // Sliding 10s window expires stale low samples on permanent route shift without epoch bump.
        let shifted = bl.observe_excess(
            1,
            Duration::from_millis(60),
            t0 + Duration::from_secs(12),
        );
        assert_eq!(shifted, Duration::ZERO);
    }

    #[test]
    fn emergency_recovery_fec_has_no_13kb_cliff_and_scales_dynamically() {
        // Emergency mode: 13_000B and 15_000B and 25_000B and 35_000B recovery IDRs must NEVER
        // collapse to 12% FEC!
        let (r_12k, em_12k) = compute_send_fec_ratio(
            RouteKind::Ipv4P2p,
            12_000,
            true,
            0.50,
            500,
            80.0,
            4_000,
            112 * 1024,
        );
        let (r_15k, em_15k) = compute_send_fec_ratio(
            RouteKind::Ipv4P2p,
            15_000,
            true,
            0.50,
            500,
            80.0,
            4_000,
            112 * 1024,
        );
        let (r_25k, _) = compute_send_fec_ratio(
            RouteKind::Ipv4P2p,
            25_000,
            true,
            0.50,
            500,
            80.0,
            4_000,
            112 * 1024,
        );
        let (r_35k, _) = compute_send_fec_ratio(
            RouteKind::Ipv4P2p,
            35_000,
            true,
            0.50,
            500,
            80.0,
            4_000,
            112 * 1024,
        );
        assert!(em_12k && em_15k);
        assert!(r_12k >= 0.70, "12KB emergency IDR expected >=0.70 FEC, got {r_12k}");
        assert!(r_15k >= 0.70, "15KB emergency IDR must not hit 13KB 12% cliff, got {r_15k}");
        assert!(r_25k >= 0.60, "25KB emergency IDR must stay >=0.60 FEC, got {r_25k}");
        assert!(r_35k >= 0.50, "35KB emergency IDR must stay >=0.50 FEC, got {r_35k}");

        // Normal P-frames remain bounded <= 0.50 even in emergency mode.
        let (r_pframe, _) = compute_send_fec_ratio(
            RouteKind::Ipv4P2p,
            3_200,
            false,
            0.50,
            500,
            80.0,
            4_000,
            112 * 1024,
        );
        assert!(r_pframe <= 0.50 + 1e-6);
    }

    #[test]
    fn host_registries_share_live_sessions_and_release_idle_identities() {
        let host = [91; 32];
        let hub = session_registry_for_host(host);
        let lan = session_registry_for_host(host);
        let other = session_registry_for_host([92; 32]);
        assert!(Arc::ptr_eq(&hub.inner, &lan.inner));
        assert!(!Arc::ptr_eq(&hub.inner, &other.inner));
        let weak = Arc::downgrade(&hub.inner);
        drop(hub);
        assert!(weak.upgrade().is_some());
        drop(lan);
        assert!(weak.upgrade().is_none());
        let fresh = session_registry_for_host(host);
        assert!(!Weak::ptr_eq(&weak, &Arc::downgrade(&fresh.inner)));
    }

    #[tokio::test]
    async fn active_viewer_session_registry_evicts_stale_same_viewer_without_touching_bulk_or_other_viewers() {
        let reg = ActiveViewerSessionRegistry::default();

        // Reserve primary session s1 for viewer A (with hyphen/case formatting variation).
        assert_eq!(reg.evict_and_reserve("abc-123", false, "s1".into()), None);
        let s1_aborted = Arc::new(AtomicBool::new(false));
        let s1_flag = s1_aborted.clone();
        let s1_task = tokio::spawn(async move {
            struct MarkOnDrop(Arc<AtomicBool>);
            impl Drop for MarkOnDrop {
                fn drop(&mut self) {
                    self.0.store(true, AtomicOrdering::SeqCst);
                }
            }
            let _mark = MarkOnDrop(s1_flag);
            std::future::pending::<()>().await;
        });
        reg.attach_handshake_abort("ABC123", false, "s1", s1_task.abort_handle());

        // Companion bulk session (`tools_only = true`) for viewer A MUST NOT evict primary s1.
        assert_eq!(reg.evict_and_reserve("ABC123", true, "bulk1".into()), None);
        tokio::task::yield_now().await;
        assert!(!s1_aborted.load(AtomicOrdering::SeqCst));

        // Different viewer B MUST NOT evict viewer A.
        assert_eq!(reg.evict_and_reserve("DEF456", false, "s_other".into()), None);
        tokio::task::yield_now().await;
        assert!(!s1_aborted.load(AtomicOrdering::SeqCst));

        // Viewer A reconnects primary session (s2): MUST immediately evict s1!
        assert_eq!(
            reg.evict_and_reserve("abc 123", false, "s2".into()),
            Some("s1".into())
        );
        let _ = s1_task.await;
        assert!(
            s1_aborted.load(AtomicOrdering::SeqCst),
            "stale prior handshake must be aborted immediately on reconnect"
        );

        // Old s1 unregistering late MUST NOT erase the newer s2 entry!
        reg.unregister_if_matching("ABC123", false, "s1");
        assert_eq!(
            reg.evict_and_reserve("ABC123", false, "s3".into()),
            Some("s2".into()),
            "late drop of s1 must never remove newer session s2 from registry"
        );
    }

    static DIRECT_LAN_QLOG_LOCK: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

    #[tokio::test]
    async fn direct_lan_shares_session_registry_and_failed_auth_never_evicts_live_session() {
        let _env_lock = DIRECT_LAN_QLOG_LOCK.lock().await;
        let host_id = DeviceIdentity::generate();
        let viewer_id = DeviceIdentity::generate();
        let shared_reg = session_registry_for_host(host_id.public_key_bytes());
        let (peer_tx, mut peer_rx) = mpsc::channel(4);
        let assist_code = "TEST-REG-99".to_string();
        let listener = HostDirectLanListener::bind(
            host_id.clone(),
            0,
            None,
            None,
            Ipv4Addr::LOCALHOST,
            assist_code.clone(),
            peer_tx,
        )
        .await
        .expect("HostDirectLanListener::bind");
        let port = listener.local_quic_addr().port();

        // Reserve a companion `tools_only = true` session for the same viewer; normal sessions
        // must NEVER evict it.
        assert_eq!(
            shared_reg.evict_and_reserve(&viewer_id.device_id, true, "bulk-companion".into()),
            None
        );

        // 1. Valid direct LAN session 1 establishes and registers in the shared host registry.
        let good_target = qlink_net::lan_discovery::parse_direct_lan_target(
            &format!("127.0.0.1:{port}"),
            &assist_code,
        )
        .unwrap();
        let _viewer1 = crate::viewer::ViewerSession::connect_direct_lan(&viewer_id, good_target.clone())
            .await
            .expect("first direct LAN session must succeed");
        let host_peer1 = tokio::time::timeout(Duration::from_secs(3), peer_rx.recv())
            .await
            .unwrap()
            .expect("host_peer1 accepted");
        assert!(host_peer1.conn.close_reason().is_none());

        // 2. Rejected direct LAN auth (wrong assist code) MUST NOT emit a HostPeer OR evict host_peer1!
        let bad_target = qlink_net::lan_discovery::parse_direct_lan_target(
            &format!("127.0.0.1:{port}"),
            "WRONG-CODE-00",
        )
        .unwrap();
        let _bad_viewer = crate::viewer::ViewerSession::connect_direct_lan(&viewer_id, bad_target).await;
        assert!(
            tokio::time::timeout(Duration::from_millis(120), peer_rx.recv())
                .await
                .is_err(),
            "wrong assist code must be rejected by host and never yield a HostPeer"
        );
        assert!(
            host_peer1.conn.close_reason().is_none(),
            "failed direct LAN auth must NEVER evict live session"
        );

        // 3. Valid direct LAN reconnect from the same viewer MUST immediately evict host_peer1!
        let _viewer2 = crate::viewer::ViewerSession::connect_direct_lan(&viewer_id, good_target)
            .await
            .expect("second direct LAN session must succeed");
        let host_peer2 = tokio::time::timeout(Duration::from_secs(3), peer_rx.recv())
            .await
            .unwrap()
            .expect("host_peer2 accepted");
        assert!(
            host_peer1.conn.close_reason().is_some(),
            "valid direct LAN reconnect must preempt prior session in shared registry"
        );
        assert!(host_peer2.conn.close_reason().is_none());

        // 4. Companion `tools_only = true` session must still be intact in the shared registry.
        assert_eq!(
            shared_reg.evict_and_reserve(&viewer_id.device_id, true, "bulk-check".into()),
            Some("bulk-companion".into()),
            "non-tools_only LAN sessions must never disturb tools_only companion sessions"
        );
        shared_reg.unregister_if_matching(&viewer_id.device_id, true, "bulk-check");
    }

    #[tokio::test]
    async fn active_viewer_session_registry_evict_viewer_and_evict_all() {
        let reg = ActiveViewerSessionRegistry::default();
        assert_eq!(reg.evict_and_reserve("view-a", false, "sa-main".into()), None);
        assert_eq!(reg.evict_and_reserve("view-a", true, "sa-bulk".into()), None);
        assert_eq!(reg.evict_and_reserve("view-b", false, "sb-main".into()), None);

        let a_main_aborted = Arc::new(AtomicBool::new(false));
        let a_bulk_aborted = Arc::new(AtomicBool::new(false));
        let b_main_aborted = Arc::new(AtomicBool::new(false));
        let spawn_marker = |flag: Arc<AtomicBool>| {
            let (ready_tx, ready_rx) = oneshot::channel::<()>();
            let handle = tokio::spawn(async move {
                struct Mark(Arc<AtomicBool>);
                impl Drop for Mark {
                    fn drop(&mut self) {
                        self.0.store(true, AtomicOrdering::SeqCst);
                    }
                }
                let _m = Mark(flag);
                let _ = ready_tx.send(());
                std::future::pending::<()>().await;
            });
            (handle, ready_rx)
        };
        let (t_a_main, r_a_main) = spawn_marker(a_main_aborted.clone());
        let (t_a_bulk, r_a_bulk) = spawn_marker(a_bulk_aborted.clone());
        let (t_b_main, r_b_main) = spawn_marker(b_main_aborted.clone());
        let _ = r_a_main.await;
        let _ = r_a_bulk.await;
        let _ = r_b_main.await;
        reg.attach_handshake_abort("VIEW-A", false, "sa-main", t_a_main.abort_handle());
        reg.attach_handshake_abort("viewa", true, "sa-bulk", t_a_bulk.abort_handle());
        reg.attach_handshake_abort("VIEW-B", false, "sb-main", t_b_main.abort_handle());

        // evict_viewer("VIEWA") evicts both main & bulk for view-a without touching view-b
        assert_eq!(reg.evict_viewer("VIEWA"), 2);
        let _ = t_a_main.await;
        let _ = t_a_bulk.await;
        assert!(a_main_aborted.load(AtomicOrdering::SeqCst));
        assert!(a_bulk_aborted.load(AtomicOrdering::SeqCst));
        assert!(!b_main_aborted.load(AtomicOrdering::SeqCst));

        // evict_all() evicts remaining view-b
        assert_eq!(reg.evict_all(), 1);
        let _ = t_b_main.await;
        assert!(b_main_aborted.load(AtomicOrdering::SeqCst));
        assert_eq!(reg.evict_all(), 0);
    }
}
