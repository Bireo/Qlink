//! Qlink Host Session Engine (被控端核心).
//!
//! Maintains persistent registration with `qlink-hub`, handles incoming `ConnectRequest`s,
//! runs Free-First 4-tier hole-punching, accepts mutually-authenticated E2EE QUIC peers,
//! streams RS-FEC video datagrams paced by `Governor`, and dispatches incoming control/input.

use crate::input_order::{DiscreteInputSequencer, STREAM_INPUT_V2};
use crate::stream_io::{read_control, write_control};
use anyhow::{anyhow, Result};
use qlink_media::fec::{encode_frame_v2, FrameMeta, FrameTelemetryV2};
use qlink_media::governor::{auto_ceiling_for, Governor, GovernorDecision};
use qlink_net::connector::{
    gather_candidates_with_report, race_free_first_with_assist, RouteKind, WonPath,
};
use qlink_net::identity::DeviceIdentity;
use qlink_net::mux::{
    bind_mux_socket, normalize_target, unwrap_v4_mapped, MuxHandle, WsRelayRoute,
    RELAY_VIRTUAL_PEER_V4,
};
use qlink_net::signaling::{connect_signaling, SignalClientEvent};
use qlink_proto::control::{ControlMessage, ControlPayload, InputEvent, InputKind, MouseMoveRel, MouseWheel};
use qlink_proto::media::{
    FastDiscreteInputDatagram, FastMouseDatagram, FastMouseRelDatagram, FastWheelDatagram,
};
use qlink_proto::signaling::{
    ConnectRequest, ConnectResponse, RegisterHost, RelayGrant, SignalBody, SignalEnvelope,
};
use std::collections::HashMap;
use std::net::SocketAddr;
use std::sync::atomic::{AtomicU32, Ordering as AtomicOrdering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
use tokio::sync::{mpsc, oneshot, watch};

struct WsRelayCleanupGuard {
    ws_relays: Arc<Mutex<HashMap<String, mpsc::Sender<Vec<u8>>>>>,
    session_id: String,
}

impl Drop for WsRelayCleanupGuard {
    fn drop(&mut self) {
        if let Ok(mut map) = self.ws_relays.lock() {
            map.remove(&self.session_id);
        }
    }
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

pub struct HostPeer {
    pub session_id: String,
    pub viewer_device_id: String,
    pub same_account: bool,
    pub path: WonPath,
    pub conn: quinn::Connection,
    _endpoint: quinn::Endpoint,
    _mux: MuxHandle,
    _ws_relay_guard: Option<WsRelayCleanupGuard>,
    control_tx: mpsc::Sender<ControlMessage>,
    control_rx: mpsc::Receiver<ControlMessage>,
    mic_rx: mpsc::Receiver<crate::viewer::AudioDatagram>,
    fast_mouse_rx: watch::Receiver<Option<(u32, f32, f32)>>,
    fast_input_tx: mpsc::Sender<InputEvent>,
    fast_input_rx: mpsc::Receiver<InputEvent>,
    discrete_seq: Arc<Mutex<DiscreteInputSequencer>>,
    governor: Arc<Mutex<Governor>>,
    fec_ratio: Arc<Mutex<f32>>,
    idr_requested: Arc<std::sync::atomic::AtomicBool>,
    pacing_bitrate_kbps: Arc<AtomicU32>,
    pacing_fps: Arc<AtomicU32>,
    last_idr_state: Arc<Mutex<Option<(Instant, usize)>>>,
}

const QUIC_DGRAM_SEND_BUF_BYTES: usize = 1024 * 1024;

fn compute_backlog_limit(
    route: RouteKind,
    hotspot_link: bool,
    kbps: u32,
    fps: u32,
    last_idr: Option<(Instant, usize)>,
    now: Instant,
) -> usize {
    let base = if route == RouteKind::LanDirect {
        320 * 1024
    } else {
        // 30 ms of wire bitrate = kbps * 125 B/s * 0.030 s = kbps * 30 / 8 bytes
        let dynamic_30ms = ((kbps as usize).saturating_mul(30) / 8).clamp(64 * 1024, 224 * 1024);
        match route {
            RouteKind::RelayBackup => dynamic_30ms.min(128 * 1024),
            _ if hotspot_link => dynamic_30ms.min(160 * 1024),
            _ => dynamic_30ms,
        }
    };
    let fps_clamped = fps.clamp(15, 144) as u64;
    let grace = Duration::from_millis(((2000 / fps_clamped).clamp(25, 80)) as u64);
    if let Some((idr_at, idr_bytes)) = last_idr {
        if now.saturating_duration_since(idr_at) <= grace {
            return base.max(idr_bytes.saturating_add(64 * 1024)).min(512 * 1024);
        }
    }
    base
}

#[derive(Clone)]
pub struct HostVideoSender {
    conn: quinn::Connection,
    fec_ratio: Arc<Mutex<f32>>,
    route: RouteKind,
    hotspot_link: bool,
    pacing_bitrate_kbps: Arc<AtomicU32>,
    pacing_fps: Arc<AtomicU32>,
    last_idr_state: Arc<Mutex<Option<(Instant, usize)>>>,
}

impl HostVideoSender {
    /// Updates live rate hints so non-LAN pacing & backlog ceiling adapt immediately to bitrate/FPS changes.
    pub fn set_rate_hints(&self, bitrate_kbps: u32, fps: u32) {
        self.pacing_bitrate_kbps
            .store(bitrate_kbps.clamp(800, 50_000), AtomicOrdering::Relaxed);
        self.pacing_fps
            .store(fps.clamp(5, 144), AtomicOrdering::Relaxed);
    }

    /// Bytes queued in the QUIC datagram send buffer beyond which delta frames are dropped whole
    /// (the caller then forces an IDR).
    ///
    /// Includes a short post-IDR grace allowance (`<= 2` frame intervals) sized to the IDR just sent,
    /// eliminating the self-oscillating "IDR fills backlog -> P1 dropped -> immediate new IDR" storm!
    fn backlog_limit(&self) -> usize {
        let kbps = self.pacing_bitrate_kbps.load(AtomicOrdering::Relaxed);
        let fps = self.pacing_fps.load(AtomicOrdering::Relaxed);
        let last_idr = self.last_idr_state.lock().ok().and_then(|g| *g);
        compute_backlog_limit(self.route, self.hotspot_link, kbps, fps, last_idr, Instant::now())
    }

    /// Returns `Ok(0)` when the frame was skipped (send backlog or PMTU dip); caller must force an IDR.
    pub async fn send_video_frame_paced(&self, frame: &[u8], meta: FrameMeta) -> Result<usize> {
        self.send_video_frame_v2_paced(frame, meta, FrameTelemetryV2::default())
            .await
    }

    /// Sends one compressed video frame with optional `0x11` v2 telemetry & extended capability flags.
    pub async fn send_video_frame_v2_paced(
        &self,
        frame: &[u8],
        meta: FrameMeta,
        v2: FrameTelemetryV2,
    ) -> Result<usize> {
        let queued = QUIC_DGRAM_SEND_BUF_BYTES.saturating_sub(self.conn.datagram_send_buffer_space());
        if !meta.keyframe && queued > self.backlog_limit() {
            return Ok(0);
        }
        let base_ratio = *self.fec_ratio.lock().unwrap();
        let ratio = if meta.keyframe {
            if self.route == RouteKind::LanDirect && base_ratio < 0.01 {
                // Clean LAN: lightweight 8% IDR FEC cuts keyframe encode & transmit time by ~3-5ms
                0.08
            } else {
                base_ratio.max(0.18)
            }
        } else {
            base_ratio
        };
        let shards = encode_frame_v2(frame, meta, v2, ratio).map_err(|e| anyhow!(e))?;
        let count = shards.len();
        let wire_bytes: usize = shards.iter().map(|s| s.len()).sum();

        let rtt_ms = self.conn.rtt().as_secs_f64() * 1000.0;
        let low_rtt_direct = self.route == RouteKind::LanDirect
            || (self.route != RouteKind::RelayBackup && !self.hotspot_link && rtt_ms < 15.0);

        if low_rtt_direct {
            // LAN & low-RTT direct P2P: zero timer sleeps, 32-shard (~35 KB) cooperative yields
            let burst = 32usize;
            for (idx, shard) in shards.into_iter().enumerate() {
                match self.conn.send_datagram(shard) {
                    Ok(()) => {}
                    Err(quinn::SendDatagramError::TooLarge) => return Ok(0),
                    Err(e) => return Err(anyhow!(e)),
                }
                if count > burst && (idx + 1) % burst == 0 && idx + 1 < count {
                    tokio::task::yield_now().await;
                }
            }
            if meta.keyframe {
                if let Ok(mut g) = self.last_idr_state.lock() {
                    *g = Some((Instant::now(), wire_bytes));
                }
            }
            return Ok(count);
        }

        // Cross-network P2P / Hotspot / Relay: deadline-capped time-dispersed pacing!
        // Strictly caps total per-frame pacing overhead to <= 8ms (never lets Windows tokio timer
        // granularity inflate a single frame into a 50-200ms stall that triggers IDR storms!).
        let fps = self.pacing_fps.load(AtomicOrdering::Relaxed).clamp(15, 144) as u64;
        let frame_ms = (1000 / fps).max(6);
        let max_spread_ms = if meta.keyframe {
            (frame_ms / 2).clamp(4, 8)
        } else {
            (frame_ms / 4).clamp(1, 4)
        };
        let started = Instant::now();
        let deadline = started + Duration::from_millis(max_spread_ms);
        let chunk = if self.hotspot_link || self.route == RouteKind::RelayBackup {
            10usize
        } else {
            16usize
        };
        let total_chunks = count.div_ceil(chunk);
        let mut sleeps_done = 0u32;
        // Cap OS timer sleeps to at most 2 per keyframe / 1 per delta frame so timer overshoot can't compound.
        let max_sleeps = if meta.keyframe { 2u32 } else { 1u32 };
        let sleep_step = if total_chunks > 1 {
            total_chunks.div_ceil(usize::try_from(max_sleeps + 1).unwrap_or(2)).max(1)
        } else {
            usize::MAX
        };
        for (idx, shard) in shards.into_iter().enumerate() {
            match self.conn.send_datagram(shard) {
                Ok(()) => {}
                Err(quinn::SendDatagramError::TooLarge) => return Ok(0),
                Err(e) => return Err(anyhow!(e)),
            }
            if count > chunk && (idx + 1) % chunk == 0 && idx + 1 < count {
                let now = Instant::now();
                let chunk_no = (idx + 1) / chunk;
                if now < deadline
                    && sleeps_done < max_sleeps
                    && chunk_no % sleep_step == 0
                    && deadline.saturating_duration_since(now) >= Duration::from_millis(2)
                {
                    sleeps_done += 1;
                    tokio::time::sleep(Duration::from_millis(1)).await;
                } else {
                    tokio::task::yield_now().await;
                }
            }
        }
        if meta.keyframe {
            if let Ok(mut g) = self.last_idr_state.lock() {
                *g = Some((Instant::now(), wire_bytes));
            }
        }
        Ok(count)
    }
}

impl HostPeer {
    pub fn video_sender(&self) -> HostVideoSender {
        HostVideoSender {
            conn: self.conn.clone(),
            fec_ratio: self.fec_ratio.clone(),
            route: self.path.route,
            hotspot_link: self.path.hotspot_link,
            pacing_bitrate_kbps: self.pacing_bitrate_kbps.clone(),
            pacing_fps: self.pacing_fps.clone(),
            last_idr_state: self.last_idr_state.clone(),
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
        self.send_video_frame_v2(frame, meta, FrameTelemetryV2::default())
    }

    pub fn send_video_frame_v2(
        &self,
        frame: &[u8],
        meta: FrameMeta,
        v2: FrameTelemetryV2,
    ) -> Result<usize> {
        let base_ratio = *self.fec_ratio.lock().unwrap();
        let ratio = if meta.keyframe {
            base_ratio.max(0.18)
        } else {
            base_ratio
        };
        let shards = encode_frame_v2(frame, meta, v2, ratio).map_err(|e| anyhow!(e))?;
        let count = shards.len();
        for shard in shards {
            match self.conn.send_datagram(shard) {
                Ok(()) => {}
                Err(quinn::SendDatagramError::TooLarge) => {
                    // Transient PMTU dip: skip this frame without tearing down the session.
                    return Ok(0);
                }
                Err(e) => return Err(anyhow!(e)),
            }
        }
        Ok(count)
    }

    /// Sends one compressed video frame with zero-stall burst pacing so large IDR keyframes
    /// NEVER trigger Windows 15.6ms sleep cascades or starve incoming control/input streams.
    pub async fn send_video_frame_paced(&self, frame: &[u8], meta: FrameMeta) -> Result<usize> {
        let base_ratio = *self.fec_ratio.lock().unwrap();
        let ratio = if meta.keyframe {
            base_ratio.max(0.20)
        } else {
            base_ratio
        };
        let shards = encode_frame_v2(frame, meta, FrameTelemetryV2::default(), ratio)
            .map_err(|e| anyhow!(e))?;
        let count = shards.len();
        let burst = if self.path.route == RouteKind::LanDirect {
            usize::MAX
        } else if self.path.hotspot_link {
            14
        } else {
            24
        };
        for (idx, shard) in shards.into_iter().enumerate() {
            match self.conn.send_datagram(shard) {
                Ok(()) => {}
                Err(quinn::SendDatagramError::TooLarge) => {
                    // Never kill the session on a temporary MTU reduction; skip and let next frame recover.
                    return Ok(0);
                }
                Err(e) => return Err(anyhow!(e)),
            }
            if count > burst && (idx + 1) % burst == 0 && idx + 1 < count {
                // Cooperative yield flushes Quinn UDP transmit queue in microseconds without
                // falling into Windows 15.6ms timer granularity stalls!
                tokio::task::yield_now().await;
            }
        }
        Ok(count)
    }

    /// Sends one low-latency audio datagram (Opus `0x20` or IMA-ADPCM `0x21`) over QUIC Datagram.
    pub fn send_audio_packet(
        &self,
        kind: u8,
        seq: u32,
        timestamp_48k: u32,
        payload: &[u8],
    ) -> Result<()> {
        let hdr = qlink_proto::media::AudioPacketHeader {
            kind,
            seq,
            timestamp_48k,
        };
        self.conn.send_datagram(hdr.encode(payload))?;
        Ok(())
    }

    pub fn take_idr_request(&self) -> bool {
        self.idr_requested
            .swap(false, std::sync::atomic::Ordering::AcqRel)
    }

    pub async fn send_control(&self, msg: ControlMessage) -> Result<()> {
        self.control_tx
            .send(msg)
            .await
            .map_err(|_| anyhow!("host control writer closed"))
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

    /// Updates send-side congestion controller from Viewer's TelemetryFeedback.
    /// `current_kbps` is the bitrate the encoder is using right now; the route-specific ceiling
    /// (LAN 40 / direct 24 / relay 12 Mbps) is applied on top of the caller's `ceiling_kbps`.
    pub fn apply_telemetry(
        &self,
        loss_percent: f32,
        rtt_ms: Option<f64>,
        ceiling_kbps: u32,
        current_kbps: u32,
        current_fps: u32,
        ceiling_fps: u32,
    ) -> GovernorDecision {
        let route = self.path.route;
        let route_ceiling = auto_ceiling_for(
            route == RouteKind::LanDirect,
            route != RouteKind::RelayBackup,
        );
        let mut g = self.governor.lock().unwrap();
        g.sync_current(current_kbps);
        let decision = g.observe(
            loss_percent,
            rtt_ms,
            ceiling_kbps.min(route_ceiling),
            current_fps,
            ceiling_fps,
            true,
            route == RouteKind::LanDirect,
            Instant::now(),
        );
        drop(g);
        *self.fec_ratio.lock().unwrap() = decision.fec_parity_ratio;
        decision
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

/// Runs the Host agent signaling loop and delivers every accepted E2EE `HostPeer` on `peer_tx`.
pub async fn run_host_agent(
    identity: DeviceIdentity,
    cfg: HostAgentConfig,
    peer_tx: mpsc::Sender<HostPeer>,
) -> Result<()> {
    loop {
        match run_host_once(&identity, &cfg, &peer_tx).await {
            Ok(()) => return Ok(()),
            Err(e) => {
                tracing::warn!(error = %e, "Host signaling disconnected; reconnecting in 3s");
                tokio::time::sleep(Duration::from_secs(3)).await;
            }
        }
    }
}

async fn run_host_once(
    identity: &DeviceIdentity,
    cfg: &HostAgentConfig,
    peer_tx: &mpsc::Sender<HostPeer>,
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
            },
        )))
        .await?;

    let mut stun_addr: Option<SocketAddr> = None;
    let mut pending_grants: HashMap<String, oneshot::Sender<Option<RelayGrant>>> = HashMap::new();
    let ws_relays: Arc<Mutex<HashMap<String, mpsc::Sender<Vec<u8>>>>> =
        Arc::new(Mutex::new(HashMap::new()));

    while let Some(evt) = sig_rx.recv().await {
        match evt {
            SignalClientEvent::Disconnected => return Err(anyhow!("signaling closed")),
            SignalClientEvent::WsRelayDatagram { session_id, data } => {
                let tx_opt = ws_relays.lock().unwrap().get(&session_id).cloned();
                if let Some(tx) = tx_opt {
                    let _ = tx.try_send(data);
                }
            }
            SignalClientEvent::Message(env) => match env.body {
                Some(SignalBody::RegisterAck(ack)) => {
                    if !ack.ok {
                        return Err(anyhow!("hub rejected host registration: {}", ack.error));
                    }
                    stun_addr = resolve_stun_addr(&ack.stun_addr).await;
                    if stun_addr.is_none()
                        && !cfg.hub_ws_url.contains("127.0.0.1")
                        && !cfg.hub_ws_url.contains("localhost")
                    {
                        for fallback in [
                            "stun.miwifi.com:3478",
                            "stun.qq.com:3478",
                            "stun.cloudflare.com:3478",
                        ] {
                            if let Some(sa) = resolve_stun_addr(fallback).await {
                                stun_addr = Some(sa);
                                break;
                            }
                        }
                        // Direct-IP fallback: Clash/Mihomo Fake-IP DNS can never disable STUN + UPnP
                        if stun_addr.is_none() {
                            stun_addr = "111.206.174.2:3478".parse().ok();
                        }
                    }
                    tracing::info!(
                        device_id = %identity.device_id,
                        stun = ?stun_addr,
                        "Host registered online with Qlink Hub"
                    );
                }
                Some(SignalBody::ConnectResponse(resp)) => {
                    if let Some(tx) = pending_grants.remove(&resp.session_id) {
                        let _ = tx.send(resp.relay_grant);
                    }
                }
                Some(SignalBody::ConnectRequest(req)) => {
                    let (grant_tx, grant_rx) = oneshot::channel();
                    pending_grants.insert(req.session_id.clone(), grant_tx);
                    let id = identity.clone();
                    let sig = sig_tx.clone();
                    let out = peer_tx.clone();
                    let grace = cfg.p2p_grace;
                    let stun = stun_addr;
                    let relays_map = ws_relays.clone();
                    tokio::spawn(async move {
                        if let Err(e) = accept_peer_session(
                            id, req, stun, sig, grant_rx, relays_map, grace, out,
                        )
                        .await
                        {
                            tracing::warn!(error = %e, "Failed to establish incoming peer session");
                        }
                    });
                }
                _ => {}
            },
        }
    }
    Ok(())
}

fn is_vpn_fake_ip(sa: &SocketAddr) -> bool {
    match sa.ip() {
        std::net::IpAddr::V4(v4) => {
            let [a, b, ..] = v4.octets();
            // RFC 2544 benchmark range (198.18.0.0/15) used by Clash/TUN Fake-IP DNS
            a == 198 && (b == 18 || b == 19)
        }
        std::net::IpAddr::V6(_) => false,
    }
}

async fn resolve_stun_addr(spec: &str) -> Option<SocketAddr> {
    let trimmed = spec.trim();
    if trimmed.is_empty() {
        return None;
    }
    if let Ok(sa) = trimmed.parse::<SocketAddr>() {
        return (!is_vpn_fake_ip(&sa)).then_some(sa);
    }
    // Resolve DNS STUN hostnames (e.g. `stun.cloudflare.com:3478`), preferring real public IPv4.
    let addrs: Vec<SocketAddr> =
        tokio::time::timeout(Duration::from_millis(800), tokio::net::lookup_host(trimmed))
            .await
            .ok()?
            .ok()?
            .filter(|a| !is_vpn_fake_ip(a))
            .collect();
    addrs
        .iter()
        .find(|a| a.is_ipv4())
        .copied()
        .or_else(|| addrs.into_iter().next())
}

async fn accept_peer_session(
    identity: DeviceIdentity,
    req: ConnectRequest,
    stun_addr: Option<SocketAddr>,
    sig_tx: qlink_net::signaling::SignalSender,
    grant_rx: oneshot::Receiver<Option<RelayGrant>>,
    ws_relays: Arc<Mutex<HashMap<String, mpsc::Sender<Vec<u8>>>>>,
    p2p_grace: Duration,
    peer_tx: mpsc::Sender<HostPeer>,
) -> Result<()> {
    let viewer_pubkey: [u8; 32] = req
        .viewer_public_key
        .clone()
        .try_into()
        .map_err(|_| anyhow!("invalid viewer public key"))?;
    let probe_key: [u8; 32] = req
        .probe_key
        .clone()
        .try_into()
        .map_err(|_| anyhow!("invalid 32-byte probe_key"))?;

    let (mux_sock, mux_handle, mut channels) = bind_mux_socket(0)?;
    if stun_addr.is_some_and(|sa| !sa.ip().is_loopback()) {
        mux_handle.enable_tun_bypass();
    }

    // Register WebSocket Relay Tunnel fallback for this session_id (RAII guard prevents map leaks on ANY exit)
    let mut ws_relay_guard: Option<WsRelayCleanupGuard> = None;
    if req.session_id.len() == 16 {
        let mut sid16 = [0u8; 16];
        sid16.copy_from_slice(req.session_id.as_bytes());
        mux_handle.set_ws_relay(Some(WsRelayRoute {
            sig_tx: sig_tx.clone(),
            session_id_16: sid16,
            virtual_peer: RELAY_VIRTUAL_PEER_V4,
        }));
        ws_relays
            .lock()
            .unwrap()
            .insert(req.session_id.clone(), mux_handle.ws_inbound_sender());
        ws_relay_guard = Some(WsRelayCleanupGuard {
            ws_relays: ws_relays.clone(),
            session_id: req.session_id.clone(),
        });
    }

    let server_cfg = identity.quic_server_config(Some(viewer_pubkey))?;
    let runtime = Arc::new(quinn::TokioRuntime);
    let endpoint = quinn::Endpoint::new_with_abstract_socket(
        quinn::EndpointConfig::default(),
        Some(server_cfg),
        Arc::new(mux_sock),
        runtime,
    )?;

    // Gather physical NIC + UPnP IGD + parallel multi-STUN candidates & NAT type on this exact QUIC UDP port.
    let cand_report =
        gather_candidates_with_report(&mux_handle, &mut channels.stun_rx, stun_addr).await;

    // Reply to Viewer with our candidates & public key.
    sig_tx
        .send(SignalEnvelope::wrap(SignalBody::ConnectResponse(
            ConnectResponse {
                session_id: req.session_id.clone(),
                accepted: true,
                error: String::new(),
                host_public_key: identity.public_key_bytes().to_vec(),
                candidates: cand_report.candidates,
                relay_grant: None,
            },
        )))
        .await?;

    // Both Hub implementations acknowledge the selected relay mode (Some = UDP,
    // None = WebSocket). A timeout is not an acknowledgement: guessing WS here
    // can strand the Viewer on UDP when the grant echo arrives after 40ms.
    let relay_grant = await_relay_grant(grant_rx).await?;

    // Symmetric Convergence: run P2P hole-punching CONCURRENTLY with `endpoint.accept()`!
    // If Viewer already won P2P (or fell back to WS Relay) and sent its QUIC Initial while Host's
    // PONG was lost on the wire, Host accepts immediately in 0ms instead of hanging 4.5s and path-splitting!
    let local_hotspot = qlink_net::nic::local_on_phone_hotspot();
    let (won, conn) = {
        enum RaceOrAccept {
            EarlyConn(quinn::Connection),
            RaceDone(WonPath),
        }
        let outcome = {
            // Mirror Viewer's Relay-Assisted P2P mode symmetrically so BOTH ends launch
            // 0ms port prediction + 60ms Birthday-Attack multi-socket punching in lockstep!
            let effective_grace = if req.relay_assist && !req.force_relay {
                p2p_grace.max(Duration::from_millis(4500))
            } else {
                p2p_grace
            };
            let race_fut = race_free_first_with_assist(
                &mux_handle,
                &mut channels.probe_rx,
                probe_key,
                &req.candidates,
                relay_grant.as_ref(),
                req.force_relay,
                req.relay_assist && !req.force_relay,
                effective_grace,
                cand_report.nat_type,
            );
            tokio::pin!(race_fut);
            loop {
                tokio::select! {
                    incoming = endpoint.accept() => {
                        let Some(inc) = incoming else {
                            return Err(anyhow!("QUIC endpoint closed during race"));
                        };
                        match inc.await {
                            Ok(c) => break RaceOrAccept::EarlyConn(c),
                            Err(e) => {
                                tracing::debug!(error = %e, "Early QUIC accept failed; continuing race");
                            }
                        }
                    }
                    race_res = &mut race_fut => {
                        match race_res {
                            Ok(won_path) => break RaceOrAccept::RaceDone(won_path),
                            Err(e) => {
                                return Err(e);
                            }
                        }
                    }
                }
            }
        };

        // Keep answering late Viewer PINGs for 3s in background so Viewer's race converges cleanly!
        let mux_bg = mux_handle.clone();
        let mut probe_rx_bg = channels.probe_rx;
        tokio::spawn(async move {
            let end = tokio::time::Instant::now() + Duration::from_secs(3);
            loop {
                tokio::select! {
                    _ = tokio::time::sleep_until(end) => break,
                    pkt = probe_rx_bg.recv() => {
                        let Some(pkt) = pkt else { break };
                        if let Some((0x01, nonce)) = qlink_net::connector::verify_probe(&pkt.data, &probe_key) {
                            let pong = qlink_net::connector::build_probe(0x02, nonce, &probe_key);
                            let _ = mux_bg.send_raw(&pong, pkt.from).await;
                        }
                    }
                }
            }
        });

        match outcome {
            RaceOrAccept::EarlyConn(c) => {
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
                    mux_handle.set_ws_relay(None);
                    mux_handle.set_relay_route(None);
                    ws_relay_guard.take();
                }
                tracing::info!(
                    session_id = %req.session_id,
                    route = route.label(),
                    peer = %actual_remote,
                    "Host early-accepted Viewer QUIC handshake during race (zero path-split!)"
                );
                (
                    WonPath {
                        route,
                        peer_addr: actual_remote,
                        rtt_ms: c.rtt().as_secs_f64() * 1000.0,
                        hotspot_link: local_hotspot,
                    },
                    c,
                )
            }
            RaceOrAccept::RaceDone(mut won_path) => {
                // Pre-arm UDP Relay registration (when a UDP RelayGrant exists) even if P2P won,
                // so if Viewer's direct QUIC stalls and hot-falls back to UDP Relay at 3.2s, Host
                // is already registered and accepts the fallback handshake in 1 RTT!
                if let Some(ref grant) = relay_grant {
                    if let (Ok(server_addr), Ok(token)) = (
                        grant.relay_udp_addr.parse::<SocketAddr>(),
                        <[u8; 16]>::try_from(grant.session_token.as_slice()),
                    ) {
                        if mux_handle.relay_route().is_none() {
                            mux_handle.set_relay_route(Some(qlink_net::mux::RelayRoute {
                                server_addr,
                                session_token: token,
                                virtual_peer: RELAY_VIRTUAL_PEER_V4,
                            }));
                        }
                        let _ = mux_handle.register_with_relay(server_addr, token).await;
                    }
                }
                // Wait for Viewer QUIC handshake while keeping ws_relay / relay_route armed so asymmetric fallback converges!
                let incoming = tokio::time::timeout(Duration::from_secs(10), endpoint.accept())
                    .await
                    .map_err(|_| anyhow!("timed out waiting for Viewer QUIC handshake"))?
                    .ok_or_else(|| anyhow!("QUIC endpoint closed"))?;
                let c = incoming.await.map_err(|e| anyhow!(e))?;
                let actual_remote = unwrap_v4_mapped(c.remote_address());
                if actual_remote == RELAY_VIRTUAL_PEER_V4 {
                    won_path.route = RouteKind::RelayBackup;
                    won_path.peer_addr = RELAY_VIRTUAL_PEER_V4;
                    if mux_handle.relay_route().is_some() {
                        // Using UDP Relay; drop WS relay registration
                        mux_handle.set_ws_relay(None);
                        ws_relay_guard.take();
                    }
                } else {
                    mux_handle.set_ws_relay(None);
                    mux_handle.set_relay_route(None);
                    ws_relay_guard.take();
                }
                (won_path, c)
            }
        }
    };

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
    let discrete_seq = Arc::new(Mutex::new(DiscreteInputSequencer::default()));
    let idr_requested = Arc::new(std::sync::atomic::AtomicBool::new(true));

    // Bidirectional incoming QUIC Datagram receiver:
    // - `MEDIA_INPUT_MOUSE_ABS (0x23)`: 0-RTT unreliable absolute mouse position (zero HOL blocking!)
    // - `MEDIA_INPUT_MOUSE_REL (0x25)`: 0-RTT unreliable relative mouse delta (RawInput FPS/3D lock)
    // - `MEDIA_INPUT_WHEEL     (0x26)`: 0-RTT unreliable raw i16 sub-detent wheel (trackpad gestures)
    // - `MEDIA_INPUT_DISCRETE  (0x27)`: 0-RTT companion discrete key/button ordered by `discrete_seq`
    // - `MEDIA_MIC_ADPCM       (0x22)`: remote microphone audio
    let dg_conn = conn.clone();
    let dg_input_tx = fast_input_tx.clone();
    let dg_discrete_seq = discrete_seq.clone();
    tokio::spawn(async move {
        let mut last_mouse_seq: Option<u32> = None;
        let mut last_rel_seq: Option<u32> = None;
        let mut last_wheel_seq: Option<u32> = None;
        while let Ok(dgram) = dg_conn.read_datagram().await {
            if let Some(m) = FastMouseDatagram::decode(dgram.clone()) {
                let is_newer = match last_mouse_seq {
                    None => true,
                    Some(prev) => m.seq != prev && m.seq.wrapping_sub(prev) < 0x8000_0000,
                };
                if is_newer {
                    last_mouse_seq = Some(m.seq);
                    // Latest-wins overwrite: NEVER drops newest coordinates when receiver is busy!
                    let _ = fast_mouse_tx.send(Some((m.seq, m.x, m.y)));
                }
                continue;
            }
            if let Some(rel) = FastMouseRelDatagram::decode(dgram.clone()) {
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
            if let Some((ahdr, apayload)) = qlink_proto::media::AudioPacketHeader::decode(dgram) {
                if ahdr.kind == qlink_proto::media::MEDIA_MIC_ADPCM {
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
        while let Some(msg) = out_rx.recv().await {
            if write_control(&mut ctrl_send, &msg).await.is_err() {
                break;
            }
        }
    });

    // Control stream reader
    let idr_flag = idr_requested.clone();
    let ctrl_discrete_seq = discrete_seq.clone();
    tokio::spawn(async move {
        while let Ok(Some(msg)) = read_control(&mut ctrl_recv).await {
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

    let _ = normalize_target(mux_handle.local_addr(), won.peer_addr);
    tracing::info!(
        session_id = %req.session_id,
        viewer = %req.viewer_device_id,
        route = won.route.label(),
        "Host accepted E2EE QUIC peer"
    );

    // Phone-hotspot / cellular uplink on either side: keep an RS-FEC parity floor so bursty single-packet
    // loss is recovered with 0 RTT instead of waiting for Viewer telemetry (which arrives one RTT late).
    let cellular_link = won.hotspot_link && won.route != RouteKind::LanDirect;
    let mut governor = Governor::default();
    governor.set_fast_ramp(won.route != RouteKind::RelayBackup);
    if cellular_link {
        governor.set_fec_floor(0.06);
        tracing::info!("Phone-hotspot link detected: FEC floor 6% + gentle pacing enabled");
    }

    let peer = HostPeer {
        session_id: req.session_id,
        viewer_device_id: req.viewer_device_id,
        same_account: req.same_account,
        path: won,
        conn,
        _endpoint: endpoint,
        _mux: mux_handle,
        _ws_relay_guard: ws_relay_guard,
        control_tx: out_tx,
        control_rx: in_rx,
        mic_rx,
        fast_mouse_rx,
        fast_input_tx,
        fast_input_rx,
        discrete_seq,
        governor: Arc::new(Mutex::new(governor)),
        fec_ratio: Arc::new(Mutex::new(if cellular_link { 0.10 } else { 0.08 })),
        idr_requested,
        pacing_bitrate_kbps: Arc::new(AtomicU32::new(16_000)),
        pacing_fps: Arc::new(AtomicU32::new(60)),
        last_idr_state: Arc::new(Mutex::new(None)),
    };
    let _ = peer_tx.send(peer).await;
    Ok(())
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
        // Normal cross-network P2P at 12 Mbps, 60fps: tight 30ms backlog ceiling (64 KiB floor)
        let steady = compute_backlog_limit(RouteKind::Ipv4P2p, false, 12_000, 60, None, t0);
        assert_eq!(steady, 64 * 1024);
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
        // After grace window expires (2 frames @ 60fps = 33ms), tight low-latency ceiling resumes!
        let after_grace = compute_backlog_limit(
            RouteKind::Ipv4P2p,
            false,
            12_000,
            60,
            Some((t0, 200 * 1024)),
            t0 + Duration::from_millis(60),
        );
        assert_eq!(after_grace, 64 * 1024);
    }
}
