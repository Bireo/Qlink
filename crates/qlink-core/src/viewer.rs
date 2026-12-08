//! Qlink Viewer Session Engine (控制端核心 — Windows / Android / iOS 共享).
//!
//! Connects to a target `DeviceID` via `qlink-hub`, races Free-First 4-Tier paths
//! (LAN -> Public IPv6 -> IPv4 P2P -> Relay Backup), establishes E2EE mutual-auth QUIC,
//! reconstructs RS-FEC video frames in 0 RTT, and reports telemetry + IDR requests.

use crate::host::compute_lan_auth_mac;
use crate::input_order::STREAM_INPUT_V2;
use crate::stream_io::{read_control, write_control};
use anyhow::{anyhow, Result};
use qlink_media::fec::{FecDecoder, ReconstructedFrame};
use qlink_media::telemetry::SegmentedLatencyTracker;
use qlink_net::birthday::{
    is_peer_in_birthday_cooldown, negotiate_birthday_role, record_peer_birthday_cooldown,
    run_bg_birthday_easy_sprayer, run_bg_birthday_hard_opener, BgBirthdayConfig, BgBirthdayPermit,
    BirthdayRole, BG_BIRTHDAY_EASY_SPRAY_ROUND1, BG_BIRTHDAY_EASY_SPRAY_ROUND2,
};
use qlink_net::cf_relay::{connect_cf_ws_relay, CfRelayHandle};
use qlink_net::portmap::PortMapLeaseGuard;
use qlink_net::connector::{
    gather_instant_candidates, race_free_first_with_trickle, spawn_trickle_gatherer, NatType,
    RouteKind, TrickleUpdate, WonPath,
};
use qlink_net::identity::DeviceIdentity;
use qlink_net::lan_discovery::DirectLanTarget;
use qlink_net::migration::{
    run_p2p_promotion_probe_burst, run_p2p_promotion_probe_burst_ex, stability_guard,
    MigrationAction, PathMigrationConfig, PathMigrationController,
};
use qlink_net::mux::{
    bind_mux_socket, normalize_target, unwrap_v4_mapped, DemuxPacket, MuxHandle, PhysicalTarget,
    RelayRoute, WsRelayRoute, RELAY_VIRTUAL_PEER_V4,
};
use qlink_net::signaling::{connect_signaling, SignalClientEvent};
use qlink_proto::control::{
    AuthResponse, CandidateUpdate, ControlMessage, ControlPayload, InputEvent, InputKind,
    PunchSync, RequestIdr, SwitchPath, TelemetryFeedback,
};
use qlink_proto::media::{
    ClockSyncDatagram, FastDiscreteInputDatagram, FastMouseDatagram, FastMouseRelDatagram,
    FastWheelDatagram,
};
use qlink_proto::signaling::{ConnectRequest, SignalBody, SignalEnvelope};
use rand::RngCore;
use std::net::SocketAddr;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
use tokio::sync::mpsc;

fn canonical_device_id(raw: &str) -> String {
    raw.chars()
        .filter(|c| !c.is_whitespace() && *c != '-')
        .flat_map(|c| c.to_uppercase())
        .collect()
}

fn peer_cert_pubkey(conn: &quinn::Connection) -> Option<[u8; 32]> {
    qlink_net::identity::extract_peer_ed25519_pubkey(conn)
}

#[derive(Clone)]
pub struct ViewerConnectOptions {
    pub hub_ws_url: String,
    pub stun_addr: Option<SocketAddr>,
    pub target_device_id: String,
    pub force_relay: bool,
    pub p2p_grace: Duration,
}

pub struct AudioDatagram {
    pub kind: u8,
    pub seq: u32,
    pub timestamp_48k: u32,
    pub payload: bytes::Bytes,
}

/// Unified 3-domain viewer network/drop snapshot shared by Desktop HUD & Mobile FFI.
#[derive(Clone, Copy, Debug, Default)]
pub struct ViewerNetMetrics {
    pub transport_loss_percent: f32,
    pub fec_unrecoverable_percent: f32,
    pub fec_unrecoverable_frames: u32,
    pub local_drop_frames: u32,
    pub transport_sent_packets: u32,
    pub present_fps: u32,
}

pub struct ViewerSession {
    pub session_id: String,
    pub path: WonPath,
    pub conn: quinn::Connection,
    _endpoint: quinn::Endpoint,
    _mux: MuxHandle,
    _ws_pump: Option<tokio::task::AbortHandle>,
    _cf_relay: Arc<Mutex<Option<CfRelayHandle>>>,
    _bg_promoter: Option<tokio::task::AbortHandle>,
    _disco_netmon: Option<tokio::task::AbortHandle>,
    _portmap_lease: Arc<Mutex<Option<PortMapLeaseGuard>>>,
    path_epoch: Arc<AtomicU64>,
    probe_rx: Arc<tokio::sync::Mutex<Option<mpsc::Receiver<DemuxPacket>>>>,
    probe_key: [u8; 32],
    control_tx: mpsc::Sender<ControlMessage>,
    control_rx: mpsc::Receiver<ControlMessage>,
    input_v2_tx: Arc<Mutex<Option<mpsc::Sender<ControlMessage>>>>,
    fast_input_v2_active: AtomicBool,
    video_rx: qlink_media::pipeline::FrameQueueRx<ReconstructedFrame>,
    audio_rx: mpsc::Receiver<AudioDatagram>,
    latency: Arc<Mutex<SegmentedLatencyTracker>>,
    net_metrics: Arc<Mutex<ViewerNetMetrics>>,
    external_local_drops: Arc<AtomicU32>,
    thermal_level: Arc<AtomicU32>,
    seq: AtomicU64,
    mouse_seq: AtomicU32,
    input_seq: AtomicU32,
    rel_seq: AtomicU32,
    wheel_seq: AtomicU32,
}

impl Drop for ViewerSession {
    fn drop(&mut self) {
        if let Some(h) = self._ws_pump.take() {
            h.abort();
        }
        if let Some(h) = self._bg_promoter.take() {
            h.abort();
        }
        if let Some(h) = self._disco_netmon.take() {
            h.abort();
        }
    }
}

impl ViewerSession {
    /// Connects to the target Host with 1 automatic fast retry on transient signaling / zombie-host
    /// timeouts so mobile & desktop users rarely see transient connection failures.
    pub async fn connect(identity: &DeviceIdentity, opts: ViewerConnectOptions) -> Result<Self> {
        Self::connect_with_relay_assist(identity, opts, false).await
    }

    /// Connects with optional Relay-Assisted P2P hole-punching (`relay_assist = true`):
    /// accelerates P2P traversal while pre-warming Relay failover, only using pure Relay
    /// data transport if P2P completely fails to converge.
    pub async fn connect_with_relay_assist(
        identity: &DeviceIdentity,
        opts: ViewerConnectOptions,
        relay_assist: bool,
    ) -> Result<Self> {
        Self::connect_with_policy(identity, opts, relay_assist, true).await
    }

    pub async fn connect_with_policy(
        identity: &DeviceIdentity,
        opts: ViewerConnectOptions,
        relay_assist: bool,
        allow_pure_relay: bool,
    ) -> Result<Self> {
        Self::connect_with_policy_ex(identity, opts, relay_assist, allow_pure_relay, false).await
    }

    /// Sends an Ed25519-signed `BindBulk` binding this `qlink-bulk/2` connection to an active
    /// primary interactive session's capability epoch on the Host (M3).
    pub async fn send_bind_bulk(
        &self,
        identity: &DeviceIdentity,
        primary_session_id: &str,
    ) -> Result<()> {
        let mut nonce = [0u8; 16];
        rand::RngCore::fill_bytes(&mut rand::thread_rng(), &mut nonce);
        let msg = qlink_net::identity::canonical_bind_bulk_message(primary_session_id, &nonce);
        let sig = identity.sign(&msg);
        self.send_control(ControlPayload::BindBulk(qlink_proto::control::BindBulk {
            session_id: primary_session_id.to_string(),
            nonce: nonce.to_vec(),
            ed25519_sig: sig.to_vec(),
            ts_ms: now_ms(),
        }))
        .await
    }

    /// Opens an isolated `qlink-bulk/2` (Cubic) bulk/tools connection (`tools_only = true`) and,
    /// when `primary_session_id` is supplied, immediately binds it via Ed25519-signed `BindBulk`.
    pub async fn connect_bulk_bound(
        identity: &DeviceIdentity,
        opts: ViewerConnectOptions,
        allow_pure_relay: bool,
        primary_session_id: Option<&str>,
    ) -> Result<Self> {
        let session =
            Self::connect_with_policy_ex(identity, opts, false, allow_pure_relay, true).await?;
        if let Some(pid) = primary_session_id.filter(|s| !s.is_empty()) {
            session.send_bind_bulk(identity, pid).await?;
        }
        Ok(session)
    }

    /// Same as [`Self::connect_with_policy`], plus `tools_only` for the Desktop file-transfer
    /// worker: negotiates the `qlink-file/1` ALPN, never installs a media pipeline, and lets the
    /// Host join it as a non-controlling tools session alongside an active remote desktop.
    pub async fn connect_with_policy_ex(
        identity: &DeviceIdentity,
        opts: ViewerConnectOptions,
        relay_assist: bool,
        allow_pure_relay: bool,
        tools_only: bool,
    ) -> Result<Self> {
        if opts.force_relay && !allow_pure_relay {
            return Err(anyhow!("中转服务维护中，暂不可用"));
        }
        let mut last_err = None;
        for attempt in 0..2 {
            // If first attempt hits a transient timeout (e.g. cold mobile NAT/STUN/Host signaling recovery),
            // automatically promote attempt 2 to `relay_assist = true` so the user connects on the first tap
            // without ever having to wait for and manually tap "Reconnect".
            let attempt_relay_assist = relay_assist || attempt > 0;
            match Self::connect_once(identity, opts.clone(), attempt_relay_assist, allow_pure_relay, tools_only).await {
                Ok(session) => return Ok(session),
                Err(e) => {
                    let msg = e.to_string();
                    let low = msg.to_ascii_lowercase();
                    let non_retryable = msg.contains("权限")
                        || msg.contains("维护")
                        || msg.contains("拒绝")
                        || msg.contains("不在线")
                        || msg.contains("本机")
                        || msg.contains("一对一")
                        || msg.contains("控制中")
                        || low.contains("rejected")
                        || low.contains("offline");
                    let retryable = attempt == 0
                        && !non_retryable
                        && (msg.contains("超时")
                            || low.contains("timed out")
                            || low.contains("timeout")
                            || msg.contains("信令连接已断开")
                            || msg.contains("信令连接已关闭")
                            || msg.contains("QUIC endpoint closed")
                            || msg.contains("QUIC handshake")
                            || msg.contains("signaling"));
                    if retryable {
                        qlink_media::metrics::emit_decision_trace(
                            qlink_media::metrics::ControllerSource::Reconnect,
                            qlink_media::metrics::DecisionParam::ReconnectTriggered,
                            attempt as f64,
                            (attempt + 1) as f64,
                            "transient_connect_retry",
                            qlink_media::metrics::DecisionContext::default(),
                        );
                        tracing::warn!(attempt = attempt + 1, error = %msg, "Transient connect failure; retrying once with relay-assist in 350ms");
                        last_err = Some(e);
                        tokio::time::sleep(Duration::from_millis(350)).await;
                        continue;
                    }
                    return Err(e);
                }
            }
        }
        Err(last_err.unwrap_or_else(|| anyhow!("连接失败")))
    }

    async fn connect_once(
        identity: &DeviceIdentity,
        opts: ViewerConnectOptions,
        relay_assist: bool,
        allow_pure_relay: bool,
        tools_only: bool,
    ) -> Result<Self> {
        if canonical_device_id(&opts.target_device_id) == canonical_device_id(&identity.device_id) {
            return Err(anyhow!("不能远程控制本机设备"));
        }
        if opts.force_relay && !allow_pure_relay {
            return Err(anyhow!("中转服务维护中，暂不可用"));
        }
        let connect_started = Instant::now();
        let (sig_tx, mut sig_rx) = connect_signaling(&opts.hub_ws_url).await?;
        let (mux_sock, mux_handle, mut channels) = bind_mux_socket(0)?;

        let runtime = Arc::new(quinn::TokioRuntime);
        let endpoint = quinn::Endpoint::new_with_abstract_socket(
            quinn::EndpointConfig::default(),
            None,
            Arc::new(mux_sock),
            runtime,
        )?;

        let is_loopback_hub = opts.hub_ws_url.contains("127.0.0.1")
            || opts.hub_ws_url.contains("localhost")
            || opts.hub_ws_url.contains("[::1]");
        if !is_loopback_hub {
            mux_handle.enable_tun_bypass();
        }
        let stun_addr = match opts.stun_addr {
            Some(sa) => Some(sa),
            None if is_loopback_hub => None,
            // Pass a direct-IP STUN anchor straight into `gather_candidates_with_report`, which
            // already resolves `DEFAULT_PUBLIC_STUN_HOSTS` concurrently alongside UPnP IGD (0ms
            // extra sequential DNS stall on cold mobile first connect!).
            None => "111.206.174.2:3478".parse().ok(),
        };

        let gather_started = Instant::now();
        let (instant_candidates, local_ips) = gather_instant_candidates(mux_handle.local_addr().port());
        let candidate_gather_ms = gather_started.elapsed().as_millis().min(u32::MAX as u128) as u32;

        let mut probe_key = [0u8; 32];
        let mut sid_bytes = [0u8; 8];
        rand::thread_rng().fill_bytes(&mut probe_key);
        rand::thread_rng().fill_bytes(&mut sid_bytes);
        let session_id = hex::encode(sid_bytes);
        // QLK-037: Arm session probe_key on MuxHandle for authenticated 0x03 rescue verification.
        mux_handle.set_probe_key(probe_key);

        // Pre-arm WebSocket Relay Tunnel fallback on the exact same signaling WS only when allowed!
        if allow_pure_relay {
            let mut sid16 = [0u8; 16];
            sid16.copy_from_slice(session_id.as_bytes());
            mux_handle.set_ws_relay(Some(WsRelayRoute {
                sig_tx: sig_tx.clone(),
                session_id_16: sid16,
                virtual_peer: RELAY_VIRTUAL_PEER_V4,
            }));
        } else {
            mux_handle.set_ws_relay(None);
        }

        // Send instant LAN/IPv6 candidates immediately (0ms STUN/UPnP stall); STUN/UPnP trickle below.
        sig_tx
            .send(SignalEnvelope::wrap(SignalBody::ConnectRequest(
                ConnectRequest {
                    session_id: session_id.clone(),
                    target_device_id: opts.target_device_id.clone(),
                    viewer_device_id: identity.device_id.clone(),
                    viewer_public_key: identity.public_key_bytes().to_vec(),
                    assist_code_hash: String::new(),
                    candidates: instant_candidates.clone(),
                    probe_key: probe_key.to_vec(),
                    force_relay: opts.force_relay,
                    same_account: false,
                    relay_assist: relay_assist && !opts.force_relay,
                    protocol_version: qlink_proto::control::QLINK_PROTOCOL_VERSION_V3,
                },
            )))
            .await?;

        let local_addrs_for_punch: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(
            instant_candidates.iter().map(|c| c.addr.clone()).collect(),
        ));
        let local_nat_hint = Arc::new(AtomicU32::new(0));
        let viewer_portmap_lease: Arc<Mutex<Option<PortMapLeaseGuard>>> =
            Arc::new(Mutex::new(None));
        let local_trickle_abort = if !(is_loopback_hub && stun_addr.is_none()) {
            let mut local_trickle_rx = spawn_trickle_gatherer(
                mux_handle.clone(),
                channels.stun_rx,
                stun_addr,
                local_ips,
            );
            let sig_trickle = sig_tx.clone();
            let sid_trickle = session_id.clone();
            let target_trickle = opts.target_device_id.clone();
            let nat_slot = local_nat_hint.clone();
            let punch_addrs = local_addrs_for_punch.clone();
            let lease_slot = viewer_portmap_lease.clone();
            Some(
                tokio::spawn(async move {
                    while let Some(mut upd) = local_trickle_rx.recv().await {
                        if let Some(n) = upd.nat_hint {
                            nat_slot.store(n.to_hint(), Ordering::Relaxed);
                        }
                        if let Some(pm) = upd.port_mapping.take() {
                            if let Ok(mut g) = lease_slot.lock() {
                                *g = Some(PortMapLeaseGuard::spawn(pm, None));
                            }
                        }
                        if let Ok(mut guard) = punch_addrs.lock() {
                            for c in &upd.candidates {
                                if !guard.contains(&c.addr) {
                                    guard.push(c.addr.clone());
                                }
                            }
                        }
                        let proto = upd.into_proto(sid_trickle.clone(), target_trickle.clone());
                        let _ = sig_trickle
                            .send(SignalEnvelope::wrap(SignalBody::CandidateTrickle(proto)))
                            .await;
                    }
                })
                .abort_handle(),
            )
        } else {
            None
        };

        let (remote_trickle_tx, remote_trickle_rx) = mpsc::channel::<TrickleUpdate>(64);
        let remote_nat_hint = Arc::new(AtomicU32::new(0));

        // Wait for ConnectResponse from Hub / Host (buffering early Trickle & WS relay packets!)
        let resp = tokio::time::timeout(Duration::from_secs(10), async {
            while let Some(evt) = sig_rx.recv().await {
                match evt {
                    SignalClientEvent::Message(env) => match env.body {
                        Some(SignalBody::ConnectResponse(r)) if r.session_id == session_id => {
                            return Ok(r);
                        }
                        Some(SignalBody::CandidateTrickle(t)) if t.session_id == session_id => {
                            let upd = TrickleUpdate::from_proto(t);
                            if let Some(n) = upd.nat_hint {
                                remote_nat_hint.store(n.to_hint(), Ordering::Relaxed);
                            }
                            let _ = remote_trickle_tx.try_send(upd);
                        }
                        _ => {}
                    },
                    SignalClientEvent::WsRelayDatagram { session_id: sid, data } => {
                        if sid == session_id {
                            mux_handle.inject_ws_relay_datagram(data);
                        }
                    }
                    SignalClientEvent::Disconnected => {
                        return Err(anyhow!("信令连接已断开"));
                    }
                }
            }
            Err(anyhow!("信令连接已关闭"))
        })
        .await
        .map_err(|_| anyhow!("等待主机响应超时，请确认被控端在线"))??;

        if !resp.accepted {
            return Err(anyhow!("{}", resp.error));
        }

        let host_pubkey: [u8; 32] = resp
            .host_public_key
            .clone()
            .try_into()
            .map_err(|_| anyhow!("invalid host Ed25519 public key"))?;
        if host_pubkey == identity.public_key_bytes() {
            return Err(anyhow!("不能远程控制本机设备"));
        }

        // Pump incoming WS relay datagrams and live CandidateTrickle updates in background.
        let ws_mux = mux_handle.clone();
        let ws_sid = session_id.clone();
        let seen_remote_direct = Arc::new(Mutex::new(Vec::<SocketAddr>::new()));
        let ws_seen_direct = seen_remote_direct.clone();
        let ws_pump = tokio::spawn(async move {
            while let Some(evt) = sig_rx.recv().await {
                match evt {
                    SignalClientEvent::WsRelayDatagram { session_id: sid, data } => {
                        if sid == ws_sid {
                            ws_mux.inject_ws_relay_datagram(data);
                        }
                    }
                    SignalClientEvent::Message(env) => {
                        if let Some(SignalBody::CandidateTrickle(t)) = env.body {
                            if t.session_id == ws_sid {
                                let upd = TrickleUpdate::from_proto(t);
                                if let Ok(mut guard) = ws_seen_direct.lock() {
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
                                let _ = remote_trickle_tx.try_send(upd);
                            }
                        }
                    }
                    SignalClientEvent::Disconnected => break,
                }
            }
        });

        // P1 + Stage 5.1: CF-First independent WS relay pre-dial.
        // When `QLINK_S5_ASYNC_RELAY_PREDIAL` is enabled (default), dial CF WS relay asynchronously
        // after a 250ms head-start for direct LAN/P2P so fast direct connections pay 0ms TLS wait
        // and 0 relay requests, instead of blocking every connect for up to 900ms!
        let async_relay_predial = std::env::var("QLINK_S5_ASYNC_RELAY_PREDIAL")
            .ok()
            .map(|v| {
                let t = v.trim();
                t != "0" && !t.eq_ignore_ascii_case("false")
            })
            .unwrap_or(true);
        let signal_ws_backup = allow_pure_relay.then(|| {
            let mut sid16 = [0u8; 16];
            sid16.copy_from_slice(session_id.as_bytes());
            WsRelayRoute {
                sig_tx: sig_tx.clone(),
                session_id_16: sid16,
                virtual_peer: RELAY_VIRTUAL_PEER_V4,
            }
        });
        let cf_relay_slot: Arc<Mutex<Option<CfRelayHandle>>> = Arc::new(Mutex::new(None));
        let cf_relay_connected_flag = Arc::new(AtomicBool::new(false));
        let cf_relay_url = if allow_pure_relay {
            resp.relay_grant
                .as_ref()
                .map(|g| g.relay_tls_addr.trim().to_string())
                .filter(|s| !s.is_empty())
        } else {
            None
        };
        let mut cf_predial_handle: Option<tokio::task::JoinHandle<()>> = None;
        if let Some(ref cf_url) = cf_relay_url {
            if async_relay_predial && !opts.force_relay {
                let bg_url = cf_url.clone();
                let bg_mux = mux_handle.clone();
                let bg_sid = session_id.clone();
                let bg_slot = cf_relay_slot.clone();
                let bg_flag = cf_relay_connected_flag.clone();
                cf_predial_handle = Some(tokio::spawn(async move {
                    tokio::time::sleep(Duration::from_millis(250)).await;
                    match connect_cf_ws_relay(
                        &bg_url,
                        'v',
                        Duration::from_millis(900),
                        bg_mux.ws_inbound_sender(),
                    )
                    .await
                    {
                        Ok(cf_handle) => {
                            let mut sid16 = [0u8; 16];
                            sid16.copy_from_slice(bg_sid.as_bytes());
                            bg_mux.set_ws_relay(Some(WsRelayRoute {
                                sig_tx: cf_handle.sender.clone(),
                                session_id_16: sid16,
                                virtual_peer: RELAY_VIRTUAL_PEER_V4,
                            }));
                            bg_mux.set_cf_ws_relay_active(true);
                            *bg_slot.lock().unwrap_or_else(|e| e.into_inner()) = Some(cf_handle);
                            bg_flag.store(true, Ordering::Release);
                            tracing::info!("Armed async CF-First independent WS relay in background");
                        }
                        Err(e) => {
                            tracing::warn!(error = %e, "Async CF WS relay pre-dial failed; Aliyun UDP relay remains ready");
                        }
                    }
                }));
            } else {
                match connect_cf_ws_relay(
                    cf_url,
                    'v',
                    Duration::from_millis(900),
                    mux_handle.ws_inbound_sender(),
                )
                .await
                {
                    Ok(cf_handle) => {
                        let mut sid16 = [0u8; 16];
                        sid16.copy_from_slice(session_id.as_bytes());
                        mux_handle.set_ws_relay(Some(WsRelayRoute {
                            sig_tx: cf_handle.sender.clone(),
                            session_id_16: sid16,
                            virtual_peer: RELAY_VIRTUAL_PEER_V4,
                        }));
                        mux_handle.set_cf_ws_relay_active(true);
                        *cf_relay_slot.lock().unwrap_or_else(|e| e.into_inner()) = Some(cf_handle);
                        cf_relay_connected_flag.store(true, Ordering::Release);
                        tracing::info!("Armed CF-First independent WS relay (Aliyun UDP kept as backup)");
                    }
                    Err(e) => {
                        tracing::warn!(error = %e, "CF WS relay pre-dial failed; Aliyun UDP relay remains ready");
                    }
                }
            }
        }

        // Dual-mode fast-connect vs Plan-1 conservative downgrade (StabilityGuard):
        let safe_mode_plan1 = stability_guard().is_safe_mode(&opts.target_device_id);
        let cf_ready_now = cf_relay_connected_flag.load(Ordering::Acquire);
        let effective_grace = if async_relay_predial && !opts.force_relay {
            // Stage 5.1: Preserve a real P2P punching grace window (>=800ms) instead of crushing
            // direct convergence down to 180ms just because a relay URL exists.
            if relay_assist {
                opts.p2p_grace.max(Duration::from_millis(4500))
            } else {
                opts.p2p_grace.max(Duration::from_millis(800))
            }
        } else if cf_ready_now && !opts.force_relay {
            if safe_mode_plan1 {
                opts.p2p_grace.min(Duration::from_millis(800))
            } else {
                let cur_nat = NatType::from_hint(local_nat_hint.load(Ordering::Relaxed));
                let no_v6_sym = cur_nat.is_symmetric() && !qlink_net::nic::local_has_public_v6();
                if no_v6_sym {
                    opts.p2p_grace.min(Duration::from_millis(180))
                } else {
                    opts.p2p_grace.min(Duration::from_millis(350))
                }
            }
        } else if relay_assist && !opts.force_relay {
            opts.p2p_grace.max(Duration::from_millis(4500))
        } else {
            opts.p2p_grace
        };
        let signaling_ms = connect_started.elapsed().as_millis().min(u32::MAX as u128) as u32;
        let race_started = Instant::now();
        let mut won = race_free_first_with_trickle(
            &mux_handle,
            &mut channels.probe_rx,
            probe_key,
            &resp.candidates,
            Some(remote_trickle_rx),
            Some(seen_remote_direct.clone()),
            if allow_pure_relay {
                resp.relay_grant.as_ref()
            } else {
                None
            },
            opts.force_relay,
            relay_assist && !opts.force_relay,
            allow_pure_relay,
            effective_grace,
            local_nat_hint.clone(),
        )
        .await?;
        let race_ms = race_started.elapsed().as_millis().min(u32::MAX as u128) as u32;
        if let Some(mut h) = cf_predial_handle.take() {
            if won.route != RouteKind::RelayBackup {
                h.abort();
            } else if tokio::time::timeout(Duration::from_millis(300), &mut h).await.is_err() {
                h.abort();
            }
        }
        let cf_relay_connected = cf_relay_connected_flag.load(Ordering::Acquire);
        if won.route == RouteKind::LanDirect {
            if let Some(ref h) = local_trickle_abort {
                h.abort();
            }
        }
        let quic_started = Instant::now();

        let mut remote_direct_candidates: Vec<SocketAddr> = resp
            .candidates
            .iter()
            .filter(|c| c.kind_enum().is_free_direct_or_p2p())
            .filter_map(|c| c.addr.parse::<SocketAddr>().ok())
            .collect();
        if let Ok(guard) = seen_remote_direct.lock() {
            for &sa in guard.iter() {
                if !remote_direct_candidates.contains(&sa) {
                    remote_direct_candidates.push(sa);
                }
            }
        }

        // Keep answering Host's late PINGs DURING QUIC handshake so Host exits its race immediately
        // (zero handshake race stalls), then reclaim `probe_rx` cleanly for Phase 2.2 Relay -> P2P promotion!
        let (stop_ping_tx, mut stop_ping_rx) = tokio::sync::oneshot::channel::<()>();
        let mux_bg = mux_handle.clone();
        let mut probe_rx_bg = channels.probe_rx;
        let ping_responder = tokio::spawn(async move {
            loop {
                tokio::select! {
                    _ = &mut stop_ping_rx => break,
                    pkt = probe_rx_bg.recv() => {
                        let Some(pkt) = pkt else { break };
                        if let Some((0x01, nonce)) = qlink_net::connector::verify_probe(&pkt.data, &probe_key) {
                            let pong = qlink_net::connector::build_probe(0x02, nonce, &probe_key);
                            let _ = mux_bg.send_raw(&pong, pkt.from).await;
                        }
                    }
                }
            }
            probe_rx_bg
        });

        let has_relay_backup = allow_pure_relay
            && (resp
                .relay_grant
                .as_ref()
                .is_some_and(|g| !g.session_token.is_empty())
                || mux_handle.has_ws_relay());
        let cf_ws_active_now = won.route == RouteKind::RelayBackup
            && cf_relay_connected
            && mux_handle.relay_route().is_none();
        let udp_relay_has_ws_backup =
            won.route == RouteKind::RelayBackup && mux_handle.relay_route().is_some() && mux_handle.has_ws_relay();
        let has_aliyun_udp_backup = allow_pure_relay
            && resp
                .relay_grant
                .as_ref()
                .is_some_and(|g| !g.relay_udp_addr.trim().is_empty() && !g.session_token.is_empty());
        let first_timeout = if won.route != RouteKind::RelayBackup && has_relay_backup {
            // Fast 3.2s direct handshake timeout: if Windows Firewall or asymmetric NAT drops QUIC
            // after probe PONG, try alternate direct paths then hot-fallback to Relay!
            Duration::from_millis(3200)
        } else if cf_ws_active_now && has_aliyun_udp_backup {
            // Fast 1.8s CF WS QUIC timeout so Aliyun UDP fallback engages immediately if CF stalls!
            Duration::from_millis(1800)
        } else if udp_relay_has_ws_backup {
            Duration::from_millis(3200)
        } else {
            Duration::from_secs(8)
        };

        let client_cfg = if tools_only {
            // M3: Isolated Cubic bulk congestion domain (`qlink-bulk/2`, fallback `qlink-file/1`)
            identity.quic_bulk_client_config_with_mtu(Some(host_pubkey), 1200)?
        } else {
            identity.quic_client_config(host_pubkey)?
        };
        let connect_addr = normalize_target(mux_handle.local_addr(), won.peer_addr);
        let first_try = async {
            let connecting = endpoint.connect_with(client_cfg.clone(), connect_addr, "qlink.local")?;
            tokio::time::timeout(first_timeout, connecting)
                .await
                .map_err(|_| anyhow!("QUIC handshake timed out"))?
                .map_err(|e| anyhow!("QUIC handshake failed: {e}"))
        }
        .await;

        // Before giving up on Direct/P2P when `first_try` stalls (e.g. partial IPv6/virtual-NIC mismatch),
        // try up to 2 alternate direct candidates (preferring opposite IP family first).
        let first_try = match first_try {
            Ok(c) => Ok(c),
            Err(first_err) if won.route != RouteKind::RelayBackup && !opts.force_relay => {
                let mut alt_direct: Vec<SocketAddr> = remote_direct_candidates
                    .iter()
                    .copied()
                    .filter(|a| *a != won.peer_addr)
                    .collect();
                alt_direct.sort_by_key(|a| a.is_ipv6() == won.peer_addr.is_ipv6());
                let mut rescued_conn = None;
                for alt in alt_direct.into_iter().take(2) {
                    tracing::info!(
                        failed_peer = %won.peer_addr,
                        alt_peer = %alt,
                        error = %first_err,
                        "Primary direct QUIC stalled; probing alternate direct candidate before Relay"
                    );
                    let alt_target = normalize_target(mux_handle.local_addr(), alt);
                    if let Ok(connecting) =
                        endpoint.connect_with(client_cfg.clone(), alt_target, "qlink.local")
                    {
                        if let Ok(Ok(c)) =
                            tokio::time::timeout(Duration::from_millis(1400), connecting).await
                        {
                            won.peer_addr = alt;
                            won.route = match alt {
                                SocketAddr::V4(v4) if v4.ip().is_private() || v4.ip().is_loopback() => {
                                    RouteKind::LanDirect
                                }
                                SocketAddr::V6(v6) if qlink_net::nic::is_public_v6(*v6.ip()) => {
                                    RouteKind::Ipv6Direct
                                }
                                SocketAddr::V6(_) => RouteKind::LanDirect,
                                SocketAddr::V4(_) => RouteKind::Ipv4P2p,
                            };
                            rescued_conn = Some(c);
                            break;
                        }
                    }
                }
                match rescued_conn {
                    Some(c) => Ok(c),
                    None => Err(first_err),
                }
            }
            Err(e) => Err(e),
        };

        let mut cf_fallback_to_aliyun = false;
        let conn = match first_try {
            Ok(c) => {
                if won.route != RouteKind::RelayBackup || mux_handle.relay_route().is_some() {
                    mux_handle.set_ws_relay(None);
                    *cf_relay_slot.lock().unwrap_or_else(|e| e.into_inner()) = None;
                }
                c
            }
            Err(cf_err) if cf_ws_active_now && has_aliyun_udp_backup => {
                cf_fallback_to_aliyun = true;
                tracing::warn!(
                    error = %cf_err,
                    "CF WS Relay QUIC handshake stalled; failing over to Aliyun UDP Relay"
                );
                *cf_relay_slot.lock().unwrap_or_else(|e| e.into_inner()) = None;
                mux_handle.set_ws_relay(signal_ws_backup.clone());
                let mut armed_udp = false;
                if let Some(ref grant) = resp.relay_grant {
                    if let (Some(server_addr), Ok(token)) = (
                        qlink_net::connector::resolve_relay_addr(&grant.relay_udp_addr).await,
                        <[u8; 16]>::try_from(grant.session_token.as_slice()),
                    ) {
                        mux_handle.set_relay_route(Some(RelayRoute {
                            server_addr,
                            session_token: token,
                            virtual_peer: RELAY_VIRTUAL_PEER_V4,
                        }));
                        for _ in 0..3 {
                            let _ = mux_handle.register_with_relay(server_addr, token).await;
                            tokio::time::sleep(Duration::from_millis(20)).await;
                        }
                        armed_udp = true;
                    }
                }
                let relay_addr = normalize_target(mux_handle.local_addr(), RELAY_VIRTUAL_PEER_V4);
                let udp_try = async {
                    let connecting = endpoint.connect_with(client_cfg.clone(), relay_addr, "qlink.local")?;
                    tokio::time::timeout(Duration::from_millis(3200), connecting)
                        .await
                        .map_err(|_| anyhow!("Aliyun UDP relay fallback timed out"))?
                        .map_err(|e| anyhow!("Aliyun UDP relay fallback failed: {e}"))
                }
                .await;
                match udp_try {
                    Ok(c) => {
                        if armed_udp {
                            mux_handle.set_ws_relay(None);
                        }
                        c
                    }
                    Err(_) if armed_udp && mux_handle.has_ws_relay() => {
                        mux_handle.set_relay_route(None);
                        let connecting = endpoint.connect_with(client_cfg, relay_addr, "qlink.local")?;
                        tokio::time::timeout(Duration::from_secs(6), connecting)
                            .await
                            .map_err(|_| anyhow!("Aliyun Signal WS relay fallback timed out"))??
                    }
                    Err(e) => {
                        ws_pump.abort();
                        ping_responder.abort();
                        return Err(e);
                    }
                }
            }
            Err(udp_err) if udp_relay_has_ws_backup => {
                tracing::warn!(
                    error = %udp_err,
                    "UDP Relay QUIC handshake stalled (port 3479 likely blocked); hot-falling back to Tier 3B WebSocket Relay"
                );
                mux_handle.set_relay_route(None);
                won.route = RouteKind::RelayBackup;
                won.peer_addr = RELAY_VIRTUAL_PEER_V4;
                let relay_addr = normalize_target(mux_handle.local_addr(), RELAY_VIRTUAL_PEER_V4);
                let connecting = endpoint.connect_with(client_cfg, relay_addr, "qlink.local")?;
                tokio::time::timeout(Duration::from_secs(6), connecting)
                    .await
                    .map_err(|_| anyhow!("QUIC WebSocket relay fallback handshake timed out"))??
            }
            Err(direct_err) if won.route != RouteKind::RelayBackup && has_relay_backup => {
                tracing::warn!(
                    route = won.route.label(),
                    peer = %won.peer_addr,
                    error = %direct_err,
                    "Direct QUIC handshake stalled; hot-falling back to E2EE Relay"
                );
                let mut armed_udp = false;
                if let Some(ref grant) = resp.relay_grant {
                    if let (Some(server_addr), Ok(token)) = (
                        qlink_net::connector::resolve_relay_addr(&grant.relay_udp_addr).await,
                        <[u8; 16]>::try_from(grant.session_token.as_slice()),
                    ) {
                        mux_handle.set_relay_route(Some(RelayRoute {
                            server_addr,
                            session_token: token,
                            virtual_peer: RELAY_VIRTUAL_PEER_V4,
                        }));
                        for _ in 0..3 {
                            let _ = mux_handle.register_with_relay(server_addr, token).await;
                            tokio::time::sleep(Duration::from_millis(20)).await;
                        }
                        armed_udp = true;
                    }
                }
                if !armed_udp {
                    mux_handle.set_relay_route(None);
                }
                won.route = RouteKind::RelayBackup;
                won.peer_addr = RELAY_VIRTUAL_PEER_V4;
                let relay_addr = normalize_target(mux_handle.local_addr(), RELAY_VIRTUAL_PEER_V4);
                let udp_timeout = if armed_udp && mux_handle.has_ws_relay() {
                    Duration::from_millis(3200)
                } else {
                    Duration::from_secs(7)
                };
                let udp_try = async {
                    let connecting = endpoint.connect_with(client_cfg.clone(), relay_addr, "qlink.local")?;
                    tokio::time::timeout(udp_timeout, connecting)
                        .await
                        .map_err(|_| anyhow!("QUIC relay fallback handshake timed out"))?
                        .map_err(|e| anyhow!("QUIC relay fallback handshake failed: {e}"))
                }
                .await;
                match udp_try {
                    Ok(c) => {
                        if armed_udp {
                            mux_handle.set_ws_relay(None);
                        }
                        c
                    }
                    Err(udp_err) if armed_udp && mux_handle.has_ws_relay() => {
                        tracing::warn!(
                            error = %udp_err,
                            "UDP Relay fallback stalled; escalating to Tier 3B WebSocket Relay"
                        );
                        mux_handle.set_relay_route(None);
                        let connecting = endpoint.connect_with(client_cfg, relay_addr, "qlink.local")?;
                        tokio::time::timeout(Duration::from_secs(6), connecting)
                            .await
                            .map_err(|_| anyhow!("QUIC WebSocket relay fallback handshake timed out"))??
                    }
                    Err(e) => {
                        ws_pump.abort();
                        ping_responder.abort();
                        return Err(e);
                    }
                }
            }
            Err(direct_err) if won.route != RouteKind::RelayBackup && !allow_pure_relay => {
                ws_pump.abort();
                ping_responder.abort();
                tracing::warn!(
                    route = won.route.label(),
                    peer = %won.peer_addr,
                    error = %direct_err,
                    "Direct QUIC handshake failed while pure relay is in maintenance"
                );
                return Err(anyhow!("P2P直连已断开且中继已关闭，请重新连接或检查网络"));
            }
            Err(e) => {
                ws_pump.abort();
                ping_responder.abort();
                return Err(e);
            }
        };

        if let Some(ref h) = local_trickle_abort {
            h.abort();
        }
        let ws_pump_handle = if won.route == RouteKind::RelayBackup && mux_handle.has_ws_relay() {
            drop(sig_tx);
            Some(ws_pump.abort_handle())
        } else {
            drop(signal_ws_backup);
            drop(sig_tx);
            ws_pump.abort();
            None
        };

        // Reclaim `probe_rx` from the handshake late-PING responder for Phase 2.2 Relay -> P2P promotion.
        let _ = stop_ping_tx.send(());
        let reclaimed_probe_rx = ping_responder.await.ok();
        let probe_rx_slot = Arc::new(tokio::sync::Mutex::new(reclaimed_probe_rx));

        // Phase 2.2: Arm Logical Peer Alias table on MuxHandle so Relay -> P2P hot promotion
        // and >400ms unilateral Relay Token blackhole self-rescue operate transparently beneath `quinn`.
        let armed_relay = if !allow_pure_relay {
            None
        } else {
            match mux_handle.relay_route() {
                Some(r) => Some(r),
                None => match resp.relay_grant.as_ref() {
                    Some(grant) => {
                        match (
                            qlink_net::connector::resolve_relay_addr(&grant.relay_udp_addr).await,
                            <[u8; 16]>::try_from(grant.session_token.as_slice()),
                        ) {
                            (Some(server_addr), Ok(token)) => Some(RelayRoute {
                                server_addr,
                                session_token: token,
                                virtual_peer: RELAY_VIRTUAL_PEER_V4,
                            }),
                            _ => None,
                        }
                    }
                    None => None,
                },
            }
        };
        let actual_remote = unwrap_v4_mapped(conn.remote_address());
        let initial_physical = if actual_remote == RELAY_VIRTUAL_PEER_V4 {
            if let Some(r) = mux_handle.relay_route() {
                PhysicalTarget::UdpRelay(r)
            } else if mux_handle.has_ws_relay() {
                PhysicalTarget::WsRelay
            } else if let Some(ref r) = armed_relay {
                PhysicalTarget::UdpRelay(r.clone())
            } else {
                PhysicalTarget::WsRelay
            }
        } else {
            PhysicalTarget::Direct(actual_remote)
        };
        mux_handle.set_logical_peer_alias(actual_remote, initial_physical, armed_relay);

        // Open Control Stream 0 (explicit QUIC priority = 0; Bi-Stream 2 Input = +10; File Transfer = -10)
        let (mut ctrl_send, mut ctrl_recv) = conn.open_bi().await?;
        let _ = ctrl_send.set_priority(0);
        let (out_tx, mut out_rx) = mpsc::channel::<ControlMessage>(256);
        let (in_tx, in_rx) = mpsc::channel::<ControlMessage>(128);
        // Bounded keyframe-priority receiver queue (default 24 slots > MAX_DEFERRED_BEHIND_KEYFRAME=20):
        // prevents synchronous IDR+deferred P-frame flush from self-overflowing into WaitingForIdr.
        let rx_queue_cap = std::env::var("QLINK_VIEWER_RX_QUEUE_CAP")
            .ok()
            .and_then(|v| v.trim().parse::<usize>().ok())
            .map(|v| v.clamp(4, 32))
            .unwrap_or(24);
        let (video_tx, video_rx) =
            qlink_media::pipeline::frame_queue::<ReconstructedFrame>(rx_queue_cap);
        let (audio_tx, audio_rx) = mpsc::channel::<AudioDatagram>(32);
        let latency = Arc::new(Mutex::new(SegmentedLatencyTracker::default()));

        tokio::spawn(async move {
            while let Some(msg) = out_rx.recv().await {
                if write_control(&mut ctrl_send, &msg).await.is_err() {
                    break;
                }
            }
        });

        // Control stream reader: once the Host confirms auth (`HostStatus { auth_accepted: true }`),
        // Control Stream 0 and `tool_dispatcher` are guaranteed live, so open dedicated high-priority
        // (+8) ordered audio Bi-Stream (`STREAM_AUDIO_V2 = 0x05`). Legacy Hosts close unknown stream
        // 0x05 cleanly and continue delivering audio via QUIC datagrams!
        {
            let aud_conn = conn.clone();
            let aud_tx = audio_tx.clone();
            let tools_only_audio = tools_only;
            tokio::spawn(async move {
                let mut audio_v2_opened = false;
                while let Ok(Some(msg)) = read_control(&mut ctrl_recv).await {
                    // Tools-only (file worker) sessions never open the audio stream: the Host
                    // does not capture audio for them, and this saves a needless Bi-Stream.
                    if !tools_only_audio
                        && !audio_v2_opened
                        && matches!(
                            msg.payload,
                            Some(ControlPayload::HostStatus(ref st)) if st.auth_accepted
                        )
                    {
                        audio_v2_opened = true;
                        let c = aud_conn.clone();
                        let tx = aud_tx.clone();
                        tokio::spawn(async move {
                            let Ok((mut send, mut recv)) = c.open_bi().await else {
                                return;
                            };
                            let _ = send.set_priority(8);
                            if send
                                .write_all(&[crate::input_order::STREAM_AUDIO_V2])
                                .await
                                .is_err()
                            {
                                return;
                            }
                            let _keep_send = send;
                            let mut len_buf = [0u8; 2];
                            while recv.read_exact(&mut len_buf).await.is_ok() {
                                let frame_len = u16::from_be_bytes(len_buf) as usize;
                                if !(9..=4096).contains(&frame_len) {
                                    break;
                                }
                                let mut buf = vec![0u8; frame_len];
                                if recv.read_exact(&mut buf).await.is_err() {
                                    break;
                                }
                                if let Some((ahdr, apayload)) =
                                    qlink_proto::media::AudioPacketHeader::decode(bytes::Bytes::from(
                                        buf,
                                    ))
                                {
                                    let _ = tx.try_send(AudioDatagram {
                                        kind: ahdr.kind,
                                        seq: ahdr.seq,
                                        timestamp_48k: ahdr.timestamp_48k,
                                        payload: apayload,
                                    });
                                }
                            }
                        });
                    }
                    if in_tx.send(msg).await.is_err() {
                        break;
                    }
                }
                // Control Stream 0 EOF/error must tear down the QUIC session cleanly
                // instead of leaving datagram/input loops in split-brain state.
                if aud_conn.close_reason().is_none() {
                    aud_conn.close(3u32.into(), b"control stream closed");
                }
            });
        }

        // Spawn QUIC Datagram + RS-FEC reassembler + Phase 2.1 R9 gated 0x24 NACK + Phase 2.2 blackhole watchdog
        let dg_conn = conn.clone();
        let fb_tx = out_tx.clone();
        let dg_latency = latency.clone();
        let dg_mux = mux_handle.clone();
        // LAN links deserve a more patient blackhole profile: a Wi-Fi channel scan, DFS radar
        // check or roaming event can silence a healthy link for 400-800 ms, and flipping to
        // Relay on that costs 100-300 ms of latency for the whole re-probe window.
        let dg_route_is_lan = won.route == RouteKind::LanDirect;
        let dg_target_id = opts.target_device_id.clone();
        let net_metrics = Arc::new(Mutex::new(ViewerNetMetrics::default()));
        let dg_net_metrics = net_metrics.clone();
        let external_local_drops = Arc::new(AtomicU32::new(0));
        let dg_ext_local_drops = external_local_drops.clone();
        let thermal_level = Arc::new(AtomicU32::new(0));
        let dg_thermal_level = thermal_level.clone();
        tokio::spawn(async move {
            // File-transfer workers install no media pipeline: no FEC reassembly, no IDR
            // requests, no blackhole watchdog. Flush QUIC Stream 0 with a no-op ControlMessage
            // (QUIC streams are lazy until the first byte is written) so the Host accepts Stream 0 immediately.
            if tools_only {
                let _ = fb_tx.try_send(ControlMessage {
                    seq: 0,
                    ts_ms: now_ms(),
                    payload: None,
                });
                return;
            }
            let mut decoder = FecDecoder::new();
            decoder.set_rtt_ms(dg_conn.rtt().as_secs_f64() * 1000.0);
            let mut migration_ctrl = PathMigrationController::new(if safe_mode_plan1 {
                PathMigrationConfig::safe_plan1()
            } else {
                PathMigrationConfig::default()
            });
            if dg_route_is_lan && !safe_mode_plan1 {
                migration_ctrl.set_config(PathMigrationConfig::lan());
            }
            let mono_origin = Instant::now();
            // 5ms expire/NACK cadence halves tail-loss detection lag (was 10ms) with minimal CPU cost
            let mut tick = tokio::time::interval(Duration::from_millis(5));
            let mut last_fb = Instant::now();
            let mut last_idr_req = Instant::now();
            let mut last_frame_rx_at = Instant::now();
            let mut got_first_keyframe = false;
            let mut rx_pkts: u32 = 0;
            let mut fec_rec: u32 = 0;
            let mut reordered_late: u32 = 0;
            // Strictly separated 3-domain telemetry counters (never mix local drops into network loss):
            let mut net_dropped_frames: u32 = 0;
            let mut local_dropped_frames: u32 = 0;
            let mut frames_in_window: u32 = 0;
            let mut last_frame_id: u32 = 0;
            // 5 x 200ms = 1.0s sliding window: (elapsed_ms, rx_frames, net_dropped_frames, rx_shards, est_lost_shards)
            let mut win_1s: std::collections::VecDeque<(u32, u32, u32, u32, u32)> =
                std::collections::VecDeque::with_capacity(6);
            let init_path = dg_conn.stats().path;
            let mut prev_lost_pkts: u64 = init_path.lost_packets;
            let mut prev_sent_pkts: u64 = init_path.sent_packets;

            // RTT-aware IDR recovery cooldown: ultra-fast (80ms) on LAN, storm-safe (120..650ms)
            // on high-RTT WAN/Relay so we never fire a second IDR while the first is still in flight.
            let idr_cooldown = |conn: &quinn::Connection| -> Duration {
                let rtt_ms = conn.rtt().as_secs_f64() * 1000.0;
                if rtt_ms < 15.0 {
                    Duration::from_millis(80)
                } else {
                    Duration::from_millis((rtt_ms * 2.0).clamp(120.0, 650.0) as u64)
                }
            };

            // Request an immediate IDR keyframe the instant control stream opens
            let _ = fb_tx.try_send(ControlMessage {
                seq: 0,
                ts_ms: now_ms(),
                payload: Some(ControlPayload::RequestIdr(RequestIdr {
                    last_received_frame_id: 0,
                })),
            });

            let mut clock_sync_seq: u32 = 0;
            let mut clock_sync_tick = tokio::time::interval(Duration::from_millis(1000));
            clock_sync_tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
            // Fire an immediate initial probe if tracing is active so short captures have >=1 offset sample.
            if qlink_media::perf_trace::is_enabled() {
                clock_sync_seq = clock_sync_seq.wrapping_add(1);
                let t1 = qlink_media::perf_trace::qpc_now_us();
                let _ = dg_conn.send_datagram(ClockSyncDatagram::request(clock_sync_seq, t1).encode());
            }

            loop {
                tokio::select! {
                    _ = clock_sync_tick.tick(), if qlink_media::perf_trace::is_enabled() => {
                        clock_sync_seq = clock_sync_seq.wrapping_add(1);
                        let t1 = qlink_media::perf_trace::qpc_now_us();
                        let _ = dg_conn.send_datagram(ClockSyncDatagram::request(clock_sync_seq, t1).encode());
                    }
                    dg = dg_conn.read_datagram() => {
                        let bytes = match dg {
                            Ok(bytes) => {
                                // QLK-037: Sync AEAD-verified QUIC frame progress into MuxHandle.
                                let _ = dg_mux.sync_quic_aead_rx(
                                    qlink_net::mux::quic_aead_decrypted_frame_count(&dg_conn.stats()),
                                );
                                bytes
                            }
                            Err(err) => {
                                let gap = dg_mux.disconnect_gap_snapshot();
                                if qlink_media::stage7_log::is_enabled() {
                                    qlink_media::stage7_log::record_decision_json(
                                        "disconnect_gap",
                                        "ViewerMux",
                                        &format!(
                                            "{{\"last_rx_gap_ms\":{},\"last_tx_gap_ms\":{},\"unanswered_tx_ms\":{},\"active_route\":\"{}\",\"switch_count\":{},\"nat_timeout_suspected\":{}}}",
                                            gap.last_rx_gap_ms,
                                            gap.last_tx_gap_ms,
                                            gap.unanswered_tx_ms,
                                            gap.active_route,
                                            gap.switch_count,
                                            gap.nat_timeout_suspected
                                        ),
                                    );
                                }
                                tracing::warn!(
                                    error = %err,
                                    last_rx_gap_ms = gap.last_rx_gap_ms,
                                    last_tx_gap_ms = gap.last_tx_gap_ms,
                                    unanswered_tx_ms = gap.unanswered_tx_ms,
                                    last_direct_pong_gap_ms = ?gap.last_direct_pong_gap_ms,
                                    active_route = gap.active_route,
                                    switch_count = gap.switch_count,
                                    nat_timeout_suspected = gap.nat_timeout_suspected,
                                    "Stage 5.2 Viewer disconnect gap snapshot"
                                );
                                break;
                            }
                        };
                        if let Some(cs) = ClockSyncDatagram::decode(bytes.clone()) {
                            if cs.is_resp {
                                let t4 = qlink_media::perf_trace::qpc_now_us();
                                let t4_minus_t1 = t4.saturating_sub(cs.t1_us);
                                let host_proc = cs.t3_us.saturating_sub(cs.t2_us);
                                let rtt_us = t4_minus_t1.saturating_sub(host_proc);
                                if qlink_media::perf_trace::is_enabled() {
                                    qlink_media::perf_trace::record_stage(
                                        qlink_media::perf_trace::ROLE_VIEWER,
                                        qlink_media::perf_trace::PerfEventKind::ClockSync,
                                        cs.seq,
                                        cs.t1_us,
                                        cs.t2_us,
                                        rtt_us.min(u32::MAX as u64) as u32,
                                        host_proc.min(u32::MAX as u64) as u32,
                                        t4_minus_t1.min(u32::MAX as u64) as u32,
                                        0,
                                        0,
                                        0,
                                        0,
                                    );
                                }
                                if qlink_net::wire_tap::is_enabled() {
                                    qlink_net::wire_tap::record_media_datagram(
                                        qlink_net::wire_tap::DIR_RX,
                                        qlink_net::wire_tap::WireProtoKind::MediaClockSyncResp,
                                        0,
                                        bytes.len(),
                                        cs.seq,
                                        0,
                                        0,
                                        0,
                                        0,
                                        rtt_us.min(u32::MAX as u64) as u32,
                                        host_proc.min(u32::MAX as u64) as u32,
                                    );
                                }
                            }
                            continue;
                        }
                        if qlink_net::wire_tap::is_enabled() {
                            if let Some((vh, _)) = qlink_proto::media::VideoShardHeader::decode(bytes.clone()) {
                                qlink_net::wire_tap::record_media_datagram(
                                    qlink_net::wire_tap::DIR_RX,
                                    qlink_net::wire_tap::WireProtoKind::MediaVideoV2,
                                    0,
                                    bytes.len(),
                                    vh.frame_id,
                                    vh.shard_index,
                                    vh.data_shards,
                                    vh.parity_shards,
                                    u16::from(vh.flags),
                                    (dg_conn.rtt().as_micros()).min(u32::MAX as u128) as u32,
                                    0,
                                );
                            }
                        }
                        if let Some((ahdr, apayload)) = qlink_proto::media::AudioPacketHeader::decode(bytes.clone()) {
                            // Bounded try_send: drop stale audio packet rather than stalling video!
                            let _ = audio_tx.try_send(AudioDatagram {
                                kind: ahdr.kind,
                                seq: ahdr.seq,
                                timestamp_48k: ahdr.timestamp_48k,
                                payload: apayload,
                            });
                            continue;
                        }
                        rx_pkts = rx_pkts.saturating_add(1);
                        let out = decoder.push_datagram(bytes, Instant::now());
                        // Phase 2.1: Immediately dispatch 14B 0x24 R9-gated selective shard NACKs!
                        for nack in out.nack_requests {
                            if qlink_net::wire_tap::is_enabled() {
                                qlink_net::wire_tap::record_media_datagram(
                                    qlink_net::wire_tap::DIR_TX,
                                    qlink_net::wire_tap::WireProtoKind::MediaNack,
                                    0,
                                    qlink_proto::media::NACK_SHARDS_LEN,
                                    nack.frame_id,
                                    nack.base_shard,
                                    nack.missing_mask_48.count_ones() as u16,
                                    0,
                                    u16::from(nack.flags),
                                    (dg_conn.rtt().as_micros()).min(u32::MAX as u128) as u32,
                                    0,
                                );
                            }
                            let _ = dg_conn.send_datagram(nack.encode());
                        }
                        fec_rec = fec_rec.saturating_add(out.fec_recovered_shards);
                        reordered_late = reordered_late.saturating_add(out.reordered_late_shards);
                        net_dropped_frames = net_dropped_frames.saturating_add(out.dropped_frames);
                        if out.need_idr && last_idr_req.elapsed() >= idr_cooldown(&dg_conn) {
                            last_idr_req = Instant::now();
                            let _ = fb_tx.try_send(ControlMessage {
                                seq: 0,
                                ts_ms: now_ms(),
                                payload: Some(ControlPayload::RequestIdr(RequestIdr {
                                    last_received_frame_id: last_frame_id,
                                })),
                            });
                        }
                        for frame in out.completed {
                            last_frame_rx_at = Instant::now();
                            if frame.keyframe {
                                got_first_keyframe = true;
                            }
                            last_frame_id = frame.frame_id;
                            frames_in_window += 1;
                            if qlink_media::perf_trace::is_enabled() {
                                let now_us = qlink_media::perf_trace::qpc_now_us();
                                let fec_span_us = (frame.fec_span_ms.max(0.0) * 1000.0) as u64;
                                let rtt_us = (dg_conn.rtt().as_micros()).min(u32::MAX as u128) as u32;
                                let fl = u16::from(frame.keyframe)
                                    | (u16::from(frame.flags & qlink_proto::media::FLAG_STATIC_KEEPALIVE != 0) << 1);
                                qlink_media::perf_trace::record_stage(
                                    qlink_media::perf_trace::ROLE_VIEWER,
                                    qlink_media::perf_trace::PerfEventKind::RecvComplete,
                                    frame.frame_id,
                                    now_us,
                                    fec_span_us,
                                    rtt_us,
                                    out.fec_recovered_shards,
                                    0,
                                    0,
                                    0,
                                    fl,
                                    u32::from(frame.codec),
                                );
                            }
                            {
                                let recv_mono_low = (mono_origin.elapsed().as_millis() & 0xFFFF) as u16;
                                let rtt_ms = dg_conn.rtt().as_secs_f32() * 1000.0;
                                if let Ok(mut lt) = dg_latency.lock() {
                                    lt.record_host_and_net(
                                        frame.protocol_v2,
                                        frame.cap_delta_10us,
                                        frame.enc_delta_10us,
                                        frame.send_ts_ms_low,
                                        recv_mono_low,
                                        frame.fec_span_ms,
                                        rtt_ms,
                                    );
                                }
                            }
                            // Non-blocking push: NEVER stall the QUIC datagram reader when decoder hiccups!
                            // Only genuine queue `Overflow` counts as `local_dropped_frames` & requests IDR;
                            // `WaitingForIdr` skips P-frames while an IDR is already in flight without inflating
                            // local decode drops or spamming duplicate IDRs on high-RTT links!
                            let keyframe = frame.keyframe;
                            match video_tx.push(frame, keyframe) {
                                qlink_media::pipeline::PushOutcome::Closed => {}
                                qlink_media::pipeline::PushOutcome::Queued { .. } => {}
                                qlink_media::pipeline::PushOutcome::WaitingForIdr => {
                                    got_first_keyframe = false;
                                    if last_idr_req.elapsed() >= idr_cooldown(&dg_conn) {
                                        last_idr_req = Instant::now();
                                        let _ = fb_tx.try_send(ControlMessage {
                                            seq: 0,
                                            ts_ms: now_ms(),
                                            payload: Some(ControlPayload::RequestIdr(RequestIdr {
                                                last_received_frame_id: last_frame_id,
                                            })),
                                        });
                                    }
                                }
                                qlink_media::pipeline::PushOutcome::Overflow => {
                                    got_first_keyframe = false;
                                    local_dropped_frames = local_dropped_frames.saturating_add(1);
                                    if last_idr_req.elapsed() >= idr_cooldown(&dg_conn) {
                                        last_idr_req = Instant::now();
                                        let _ = fb_tx.try_send(ControlMessage {
                                            seq: 0,
                                            ts_ms: now_ms(),
                                            payload: Some(ControlPayload::RequestIdr(RequestIdr {
                                                last_received_frame_id: last_frame_id,
                                            })),
                                        });
                                    }
                                }
                            }
                        }
                    }
                    _ = tick.tick() => {
                        // QLK-037: Keep AEAD frame counter fresh even when only ACK/stream frames arrive.
                        let _ = dg_mux.sync_quic_aead_rx(
                            qlink_net::mux::quic_aead_decrypted_frame_count(&dg_conn.stats()),
                        );
                        let jitter_now = dg_latency
                            .lock()
                            .map(|lt| f64::from(lt.net_arrival_jitter_ms()))
                            .unwrap_or(0.0);
                        let cur_rtt_ms = dg_conn.rtt().as_secs_f64() * 1000.0;
                        decoder.set_network_conditions(
                            cur_rtt_ms,
                            jitter_now,
                        );
                        let out = decoder.expire(Instant::now());
                        for nack in out.nack_requests {
                            let _ = dg_conn.send_datagram(nack.encode());
                        }
                        // Phase 2.2 + Stage 4 S4.6: RTT & network-jitter adaptive blackhole self-rescue watchdog:
                        // prevents 80ms P2P/Wi-Fi jitter bursts from falsely flipping Direct onto Relay.
                        match migration_ctrl.evaluate_health_with_net(&dg_mux, cur_rtt_ms, jitter_now) {
                            MigrationAction::UnilateralRelayRescue { relay, epoch } => {
                                if stability_guard().record_instability(&dg_target_id) {
                                    migration_ctrl.set_config(PathMigrationConfig::safe_plan1());
                                    tracing::warn!(
                                        target = %dg_target_id,
                                        "Repeated path oscillation/blackhole detected: downgraded peer to Plan-1 SafeMode"
                                    );
                                }
                                tracing::warn!(
                                    epoch,
                                    relay = %relay.server_addr,
                                    "Viewer P2P blackhole >400ms: unilateral Relay Token self-rescue triggered"
                                );
                                let _ = dg_mux.register_with_relay(relay.server_addr, relay.session_token).await;
                            }
                            MigrationAction::TriggerMakeBeforeBreakReconnect { silent_ms } => {
                                stability_guard().record_instability(&dg_target_id);
                                qlink_media::metrics::emit_decision_trace(
                                    qlink_media::metrics::ControllerSource::Reconnect,
                                    qlink_media::metrics::DecisionParam::ReconnectTriggered,
                                    0.0,
                                    silent_ms as f64,
                                    "path_silence_blackhole",
                                    qlink_media::metrics::DecisionContext::default(),
                                );
                                tracing::warn!(
                                    silent_ms,
                                    close_reason = ?dg_conn.close_reason(),
                                    "Sustained >3s path silence (network switch / blackhole): closing stale QUIC socket to trigger immediate auto-reconnect"
                                );
                                if qlink_media::perf_trace::is_enabled() {
                                    qlink_media::perf_trace::record_stage(
                                        qlink_media::perf_trace::ROLE_VIEWER,
                                        qlink_media::perf_trace::PerfEventKind::ConnEvent,
                                        0,
                                        qlink_media::perf_trace::qpc_now_us(),
                                        0,
                                        1,
                                        silent_ms.min(u32::MAX as u64) as u32,
                                        0,
                                        0,
                                        0,
                                        0,
                                        0,
                                    );
                                }
                                dg_conn.close(2u32.into(), b"network switch blackhole reconnect");
                                break;
                            }
                            _ => {}
                        }
                        net_dropped_frames = net_dropped_frames.saturating_add(out.dropped_frames);
                        for frame in out.completed {
                            last_frame_rx_at = Instant::now();
                            if frame.keyframe {
                                got_first_keyframe = true;
                            }
                            last_frame_id = frame.frame_id;
                            frames_in_window += 1;
                            if qlink_media::perf_trace::is_enabled() {
                                let now_us = qlink_media::perf_trace::qpc_now_us();
                                let fec_span_us = (frame.fec_span_ms.max(0.0) * 1000.0) as u64;
                                let rtt_us = (dg_conn.rtt().as_micros()).min(u32::MAX as u128) as u32;
                                let fl = u16::from(frame.keyframe)
                                    | (u16::from(frame.flags & qlink_proto::media::FLAG_STATIC_KEEPALIVE != 0) << 1);
                                qlink_media::perf_trace::record_stage(
                                    qlink_media::perf_trace::ROLE_VIEWER,
                                    qlink_media::perf_trace::PerfEventKind::RecvComplete,
                                    frame.frame_id,
                                    now_us,
                                    fec_span_us,
                                    rtt_us,
                                    out.fec_recovered_shards,
                                    0,
                                    0,
                                    0,
                                    fl,
                                    u32::from(frame.codec),
                                );
                            }
                            let keyframe = frame.keyframe;
                            match video_tx.push(frame, keyframe) {
                                qlink_media::pipeline::PushOutcome::Closed => {}
                                qlink_media::pipeline::PushOutcome::Queued { .. } => {}
                                qlink_media::pipeline::PushOutcome::WaitingForIdr => {
                                    got_first_keyframe = false;
                                    if last_idr_req.elapsed() >= idr_cooldown(&dg_conn) {
                                        last_idr_req = Instant::now();
                                        let _ = fb_tx.try_send(ControlMessage {
                                            seq: 0,
                                            ts_ms: now_ms(),
                                            payload: Some(ControlPayload::RequestIdr(RequestIdr {
                                                last_received_frame_id: last_frame_id,
                                            })),
                                        });
                                    }
                                }
                                qlink_media::pipeline::PushOutcome::Overflow => {
                                    got_first_keyframe = false;
                                    local_dropped_frames = local_dropped_frames.saturating_add(1);
                                }
                            }
                        }
                        // Active startup & silence watchdog: if no IDR arrived yet OR video has been
                        // completely silent >=850ms while the QUIC link is alive, request a recovery IDR!
                        let need_startup_idr = !got_first_keyframe
                            && last_idr_req.elapsed() >= Duration::from_millis(250);
                        let need_silence_idr = got_first_keyframe
                            && last_frame_rx_at.elapsed() >= Duration::from_millis(850)
                            && last_idr_req.elapsed() >= Duration::from_millis(500);
                        if (out.need_idr && last_idr_req.elapsed() >= idr_cooldown(&dg_conn))
                            || need_startup_idr
                            || need_silence_idr
                        {
                            last_idr_req = Instant::now();
                            let _ = fb_tx.try_send(ControlMessage {
                                seq: 0,
                                ts_ms: now_ms(),
                                payload: Some(ControlPayload::RequestIdr(RequestIdr {
                                    last_received_frame_id: last_frame_id,
                                })),
                            });
                        }
                        let fb_elapsed = last_fb.elapsed();
                        if fb_elapsed >= Duration::from_millis(200) {
                            let dt_ms = (fb_elapsed.as_millis() as u32).clamp(50, 2000);
                            let rtt_ms = dg_conn.rtt().as_secs_f32() * 1000.0;
                            let qpath = dg_conn.stats().path;
                            let _ = qpath.lost_packets.saturating_sub(prev_lost_pkts);
                            let _ = qpath.sent_packets.saturating_sub(prev_sent_pkts);
                            prev_lost_pkts = qpath.lost_packets;
                            prev_sent_pkts = qpath.sent_packets;
                            // Measure TRUE Host->Viewer downlink shard & frame loss over a 1.0s sliding
                            // window (5 x 200ms): deduct pure UDP-reordered late data shards that arrived
                            // after early RS parity reconstruction so 5G reordering never inflates loss 2x!
                            let true_fec_lost = fec_rec.saturating_sub(reordered_late);
                            let est_lost_shards =
                                true_fec_lost.saturating_add(net_dropped_frames.saturating_mul(4));
                            if win_1s.len() >= 5 {
                                win_1s.pop_front();
                            }
                            win_1s.push_back((
                                dt_ms,
                                frames_in_window,
                                net_dropped_frames,
                                rx_pkts,
                                est_lost_shards,
                            ));
                            let (sum_ms, sum_frames, sum_net_drop, sum_rx_shards, sum_lost_shards) =
                                win_1s.iter().fold((0u32, 0u32, 0u32, 0u32, 0u32), |acc, x| {
                                    (
                                        acc.0.saturating_add(x.0),
                                        acc.1.saturating_add(x.1),
                                        acc.2.saturating_add(x.2),
                                        acc.3.saturating_add(x.3),
                                        acc.4.saturating_add(x.4),
                                    )
                                });
                            let total_frames_1s = sum_frames.saturating_add(sum_net_drop);
                            let total_dl_shards_1s = sum_rx_shards.saturating_add(sum_lost_shards);
                            let transport_loss_percent = if total_dl_shards_1s >= 30 {
                                ((sum_lost_shards as f32 / total_dl_shards_1s as f32) * 100.0)
                                    .clamp(0.0, 100.0)
                            } else if sum_net_drop > 0 && total_frames_1s > 0 {
                                ((sum_net_drop as f32 / total_frames_1s.max(30) as f32) * 100.0)
                                    .clamp(0.0, 100.0)
                            } else {
                                0.0
                            };
                            let fec_unrecoverable_percent = if sum_net_drop == 0 || total_frames_1s == 0 {
                                0.0
                            } else {
                                (sum_net_drop as f32 / total_frames_1s.max(30) as f32 * 100.0)
                                    .clamp(0.0, 100.0)
                            };
                            let loss_percent = fec_unrecoverable_percent;
                            let total_local_drops = local_dropped_frames
                                .saturating_add(dg_ext_local_drops.swap(0, Ordering::Relaxed));
                            let present_fps = if sum_ms >= 250 {
                                ((u64::from(sum_frames) * 1000 + u64::from(sum_ms / 2))
                                    / u64::from(sum_ms)) as u32
                            } else {
                                frames_in_window.saturating_mul(5)
                            };
                            let total_dl_shards = rx_pkts.saturating_add(est_lost_shards);
                            if let Ok(mut nm) = dg_net_metrics.lock() {
                                *nm = ViewerNetMetrics {
                                    transport_loss_percent,
                                    fec_unrecoverable_percent,
                                    fec_unrecoverable_frames: net_dropped_frames,
                                    local_drop_frames: total_local_drops,
                                    transport_sent_packets: total_dl_shards,
                                    present_fps,
                                };
                            }
                            let snap = dg_latency
                                .lock()
                                .map(|lt| lt.snapshot())
                                .unwrap_or_default();
                            let _ = fb_tx.try_send(ControlMessage {
                                seq: 0,
                                ts_ms: now_ms(),
                                payload: Some(ControlPayload::Telemetry(TelemetryFeedback {
                                    ts_ms: now_ms(),
                                    received_packets: rx_pkts,
                                    lost_packets: net_dropped_frames,
                                    fec_recovered_packets: fec_rec,
                                    loss_percent,
                                    rtt_ms,
                                    jitter_ms: snap.present_jitter_p99_ms,
                                    rendered_fps: present_fps,
                                    cap_p50_ms: snap.cap_p50_ms,
                                    cap_p99_ms: snap.cap_p99_ms,
                                    enc_p50_ms: snap.enc_p50_ms,
                                    enc_p99_ms: snap.enc_p99_ms,
                                    net_fec_p50_ms: snap.net_fec_p50_ms,
                                    net_fec_p99_ms: snap.net_fec_p99_ms,
                                    dec_p50_ms: snap.dec_p50_ms,
                                    dec_p99_ms: snap.dec_p99_ms,
                                    present_p50_ms: snap.present_p50_ms,
                                    present_p99_ms: snap.present_p99_ms,
                                    transport_loss_percent,
                                    fec_unrecoverable_percent,
                                    fec_unrecoverable_frames: net_dropped_frames,
                                    local_drop_frames: total_local_drops,
                                    present_fps,
                                    transport_sent_packets: total_dl_shards,
                                    thermal_level: dg_thermal_level.load(Ordering::Relaxed),
                                    telemetry_schema_ver: qlink_proto::control::TELEMETRY_SCHEMA_V2,
                                })),
                            });
                            rx_pkts = 0;
                            fec_rec = 0;
                            reordered_late = 0;
                            net_dropped_frames = 0;
                            local_dropped_frames = 0;
                            frames_in_window = 0;
                            last_fb = Instant::now();
                        }
                    }
                }
            }
        });

        tracing::info!(
            session_id = %session_id,
            target = %opts.target_device_id,
            route = won.route.label(),
            rtt_ms = format!("{:.2}", conn.rtt().as_secs_f64() * 1000.0),
            "Viewer connected via E2EE QUIC"
        );

        let quic_ms = quic_started.elapsed().as_millis().min(u32::MAX as u128) as u32;
        let total_ms = connect_started.elapsed().as_millis().min(u32::MAX as u128) as u32;
        let initial_route_tag = match won.route {
            RouteKind::LanDirect => "lan",
            RouteKind::Ipv6Direct => "ipv6",
            RouteKind::Ipv4P2p => "ipv4_p2p",
            RouteKind::RelayBackup => {
                if mux_handle.relay_route().is_some() {
                    "aliyun_udp"
                } else if cf_relay_connected && !cf_fallback_to_aliyun {
                    "cf_ws"
                } else {
                    "aliyun_ws"
                }
            }
        }
        .to_string();
        let mode_tag = if opts.force_relay {
            "force_relay"
        } else if safe_mode_plan1 {
            "safe_plan1"
        } else {
            "fast"
        }
        .to_string();
        let local_nat_str = format!(
            "{:?}",
            NatType::from_hint(local_nat_hint.load(Ordering::Relaxed))
        );
        let remote_nat_str = format!(
            "{:?}",
            NatType::from_hint(remote_nat_hint.load(Ordering::Relaxed))
        );
        if qlink_media::perf_trace::is_enabled() {
            let nat_pair = (u32::from(qlink_media::perf_trace::nat_label_to_code(&local_nat_str)) << 8)
                | u32::from(qlink_media::perf_trace::nat_label_to_code(&remote_nat_str));
            let r_code = u32::from(qlink_media::perf_trace::route_label_to_code(&initial_route_tag));
            qlink_media::perf_trace::record_stage(
                qlink_media::perf_trace::ROLE_VIEWER,
                qlink_media::perf_trace::PerfEventKind::ConnectStage,
                0,
                qlink_media::perf_trace::qpc_now_us(),
                u64::from(total_ms),
                candidate_gather_ms,
                signaling_ms,
                race_ms,
                quic_ms,
                nat_pair,
                1,
                r_code,
            );
        }
        qlink_net::diag::report_connect_telemetry_async(
            &opts.hub_ws_url,
            qlink_net::diag::ConnectTelemetryReport {
                platform: std::env::consts::OS.to_string(),
                local_nat: local_nat_str.clone(),
                remote_nat: remote_nat_str.clone(),
                mode: mode_tag.clone(),
                initial_route: initial_route_tag.clone(),
                final_route: initial_route_tag.clone(),
                promoted_to_p2p: false,
                cf_fallback_to_aliyun,
                signaling_ms,
                race_ms,
                quic_ms,
                total_ms,
                success: true,
                fail_reason: None,
                candidate_gather_ms,
                ..Default::default()
            },
        );

        // Phase 2.2 + P1 + v2.1.6: Coordinated Background Relay -> P2P Promotion Engine.
        // Also stays dormant for initially-Direct sessions so a single UnilateralRelayRescue
        // NEVER traps a Direct P2P/LAN session permanently on Relay!
        let path_epoch = Arc::new(AtomicU64::new(0));
        let path_epoch_prom = path_epoch.clone();
        let bg_promoter_handle = if !opts.force_relay && !remote_direct_candidates.is_empty() {
            let prom_mux = mux_handle.clone();
            let prom_rx_slot = probe_rx_slot.clone();
            let prom_ctrl_tx = out_tx.clone();
            let prom_cands = remote_direct_candidates.clone();
            let prom_local_addrs = local_addrs_for_punch.clone();
            let prom_cf_slot = cf_relay_slot.clone();
            let prom_hub_url = opts.hub_ws_url.clone();
            let prom_init_route = initial_route_tag.clone();
            let prom_mode = mode_tag.clone();
            let prom_local_nat = local_nat_str.clone();
            let prom_remote_nat = remote_nat_str.clone();
            let prom_local_nat_atomic = local_nat_hint.clone();
            let prom_target_id = opts.target_device_id.clone();
            let started_on_relay = won.route == RouteKind::RelayBackup;
            Some(
                tokio::spawn(async move {
                    let mut ctrl = PathMigrationController::new(if safe_mode_plan1 {
                        PathMigrationConfig::safe_plan1()
                    } else {
                        PathMigrationConfig::default()
                    });
                    let mut round_id: u64 = 0;
                    let mut birthday_failed_rounds: u32 = 0;
                    loop {
                        let on_direct_now = prom_mux.alias_snapshot().is_some_and(|a| {
                            matches!(a.active, PhysicalTarget::Direct(_))
                        });
                        if on_direct_now {
                            tokio::time::sleep(Duration::from_secs(5)).await;
                            continue;
                        }
                        let wait = if round_id == 0 && !safe_mode_plan1 && started_on_relay {
                            Duration::from_secs(1)
                        } else if round_id == 0 && !started_on_relay {
                            // Rescued from Direct -> Relay: respect Host's >=10s dwell gate before re-promoting.
                            Duration::from_secs(12)
                        } else {
                            ctrl.next_probe_interval()
                        };
                        tokio::time::sleep(wait).await;
                        round_id = round_id.saturating_add(1);
                        let mut fresh_addrs = prom_local_addrs
                            .lock()
                            .map(|g| g.clone())
                            .unwrap_or_default();
                        if let Some(qad_addr) = prom_mux.relay_observed_addr() {
                            let s = qad_addr.to_string();
                            if !fresh_addrs.contains(&s) {
                                fresh_addrs.push(s);
                            }
                        }
                        let local_nat =
                            NatType::from_hint(prom_local_nat_atomic.load(Ordering::Relaxed));
                        let mut v4_ports_by_ip: std::collections::HashMap<std::net::Ipv4Addr, Vec<u16>> =
                            std::collections::HashMap::new();
                        for &sa in &prom_cands {
                            if let SocketAddr::V4(v4) = sa {
                                if qlink_net::upnp::is_routable_public_v4(*v4.ip()) {
                                    let e = v4_ports_by_ip.entry(*v4.ip()).or_default();
                                    if !e.contains(&v4.port()) {
                                        e.push(v4.port());
                                    }
                                }
                            }
                        }
                        let remote_inferred_nat = if v4_ports_by_ip.values().any(|p| p.len() >= 2) {
                            NatType::Symmetric { stride: None }
                        } else {
                            NatType::Unknown
                        };
                        let my_role =
                            negotiate_birthday_role(local_nat, remote_inferred_nat, true);
                        let allow_bg_birthday = round_id <= 2
                            && my_role != BirthdayRole::None
                            && !is_peer_in_birthday_cooldown(&prom_target_id);
                        let round_seed = rand::random::<u64>().max(1);
                        let _ = prom_ctrl_tx
                            .send(ControlMessage {
                                seq: 0,
                                ts_ms: now_ms(),
                                payload: Some(ControlPayload::PunchSync(PunchSync {
                                    round_id,
                                    allow_birthday: allow_bg_birthday,
                                    fresh_addrs,
                                    sender_nat_hint: local_nat.to_hint(),
                                    peer_birthday_role: if allow_bg_birthday {
                                        my_role.complement() as u32
                                    } else {
                                        0
                                    },
                                    round_seed,
                                })),
                            })
                            .await;
                        let mut guard = prom_rx_slot.lock().await;
                        let Some(rx) = guard.as_mut() else {
                            break;
                        };
                        let mut promoted = run_p2p_promotion_probe_burst_ex(
                            &prom_mux,
                            rx,
                            &probe_key,
                            &prom_cands,
                            &mut ctrl,
                            Duration::from_millis(250),
                            round_id <= 2,
                        )
                        .await;

                        // M2 Background Role-Asymmetric 256-Socket Birthday Upgrade (0ms user wait!)
                        if promoted.is_none() && allow_bg_birthday {
                            if let Some((&hard_ip, anchor_ports)) = v4_ports_by_ip.iter().next() {
                                if let Some(_permit) = BgBirthdayPermit::try_acquire() {
                                    let cfg = BgBirthdayConfig {
                                        easy_spray_ports: if round_id == 1 {
                                            BG_BIRTHDAY_EASY_SPRAY_ROUND1
                                        } else {
                                            BG_BIRTHDAY_EASY_SPRAY_ROUND2
                                        },
                                        round_seed,
                                        ..BgBirthdayConfig::default()
                                    };
                                    let observed_public_v4s: Vec<std::net::Ipv4Addr> =
                                        v4_ports_by_ip.keys().copied().collect();
                                    let bg_win = match my_role {
                                        BirthdayRole::EasySprayer | BirthdayRole::DualStride => {
                                            run_bg_birthday_easy_sprayer(
                                                prom_mux.clone(),
                                                rx,
                                                probe_key,
                                                hard_ip,
                                                &observed_public_v4s,
                                                anchor_ports,
                                                None,
                                                cfg,
                                                None,
                                            )
                                            .await
                                        }
                                        BirthdayRole::HardOpener => {
                                            let targets: Vec<SocketAddr> = prom_cands
                                                .iter()
                                                .copied()
                                                .filter(|a| a.is_ipv4())
                                                .collect();
                                            run_bg_birthday_hard_opener(
                                                prom_mux.clone(),
                                                probe_key,
                                                targets,
                                                cfg,
                                                None,
                                            )
                                            .await
                                        }
                                        BirthdayRole::None => None,
                                    };
                                    if let Some(win) = bg_win {
                                        let overlap = ctrl.config().dual_send_overlap;
                                        let ep = prom_mux.switch_alias_with_dual_send(
                                            PhysicalTarget::Direct(win.peer_addr),
                                            overlap,
                                        );
                                        promoted = Some((win.peer_addr, ep));
                                    } else {
                                        birthday_failed_rounds += 1;
                                        if birthday_failed_rounds >= 2 {
                                            record_peer_birthday_cooldown(&prom_target_id);
                                        }
                                    }
                                }
                            }
                        }

                        if let Some((peer_addr, epoch)) = promoted {
                            let overlap_ms = ctrl.config().dual_send_overlap.as_millis() as u32;
                            let route_kind = match peer_addr {
                                SocketAddr::V4(v4) if v4.ip().is_private() || v4.ip().is_loopback() => 0,
                                _ => 2,
                            };
                            let _ = prom_ctrl_tx
                                .send(ControlMessage {
                                    seq: 0,
                                    ts_ms: now_ms(),
                                    payload: Some(ControlPayload::SwitchPath(SwitchPath {
                                        epoch,
                                        route_kind,
                                        peer_addr: peer_addr.to_string(),
                                        overlap_ms,
                                    })),
                                })
                                .await;
                            path_epoch_prom.fetch_add(1, Ordering::AcqRel);
                            tracing::info!(
                                epoch,
                                round_id,
                                peer = %peer_addr,
                                overlap_ms,
                                "Coordinated Background Relay -> P2P hot promotion succeeded!"
                            );
                            if qlink_media::perf_trace::is_enabled() {
                                let final_tag = if route_kind == 0 { "lan" } else { "ipv4_p2p" };
                                qlink_media::perf_trace::record_stage(
                                    qlink_media::perf_trace::ROLE_VIEWER,
                                    qlink_media::perf_trace::PerfEventKind::ConnEvent,
                                    0,
                                    qlink_media::perf_trace::qpc_now_us(),
                                    0,
                                    3,
                                    u32::from(qlink_media::perf_trace::route_label_to_code(&prom_init_route)),
                                    u32::from(qlink_media::perf_trace::route_label_to_code(final_tag)),
                                    0,
                                    0,
                                    1,
                                    u32::from(route_kind),
                                );
                            }
                            qlink_net::diag::report_connect_telemetry_async(
                                &prom_hub_url,
                                qlink_net::diag::ConnectTelemetryReport {
                                    platform: std::env::consts::OS.to_string(),
                                    local_nat: prom_local_nat.clone(),
                                    remote_nat: prom_remote_nat.clone(),
                                    mode: prom_mode.clone(),
                                    initial_route: prom_init_route.clone(),
                                    final_route: if route_kind == 0 { "lan" } else { "ipv4_p2p" }.into(),
                                    promoted_to_p2p: true,
                                    cf_fallback_to_aliyun,
                                    signaling_ms,
                                    race_ms,
                                    quic_ms,
                                    total_ms,
                                    success: true,
                                    fail_reason: None,
                                    candidate_gather_ms,
                                    path_switch_count: 1,
                                    ..Default::default()
                                },
                            );
                            tokio::time::sleep(Duration::from_secs(2)).await;
                            prom_mux.set_ws_relay(None);
                            *prom_cf_slot.lock().unwrap_or_else(|e| e.into_inner()) = None;
                            break;
                        }
                    }
                })
                .abort_handle(),
            )
        } else {
            None
        };

        // Stage 5.2 / 5.3 / 5.4: Live DiscoTracker keepalive + 3D path quality probing + fast netmon migration.
        let disco_netmon_handle = {
            let dn_mux = mux_handle.clone();
            let dn_ctrl_tx = out_tx.clone();
            let dn_nat_atomic = local_nat_hint.clone();
            let dn_is_loopback = is_loopback_hub;
            let dn_conn = conn.clone();
            let dn_probe_slot = probe_rx_slot.clone();
            let dn_alt_cands = remote_direct_candidates.clone();
            let dn_net_metrics = net_metrics.clone();
            let dn_path_epoch = path_epoch.clone();
            let dn_initial_route = won.route;
            let dn_initial_rtt = won.rtt_ms;
            let dn_hotspot = won.hotspot_link;
            let dn_safe_plan1 = safe_mode_plan1;
            Some(
                tokio::spawn(async move {
                    let path_quality_enabled = std::env::var("QLINK_S5_PATH_QUALITY")
                        .ok()
                        .map(|v| {
                            let t = v.trim();
                            t != "0" && !t.eq_ignore_ascii_case("false")
                        })
                        .unwrap_or(true);
                    let fast_migration_enabled = std::env::var("QLINK_S5_FAST_MIGRATION")
                        .ok()
                        .map(|v| {
                            let t = v.trim();
                            t != "0" && !t.eq_ignore_ascii_case("false")
                        })
                        .unwrap_or(true);
                    let keepalive_aligned = std::env::var("QLINK_S5_NAT_KEEPALIVE")
                        .ok()
                        .map(|v| {
                            let t = v.trim();
                            t != "0" && !t.eq_ignore_ascii_case("false")
                        })
                        .unwrap_or(true);

                    let profile = if !keepalive_aligned {
                        qlink_net::disco::DiscoProfile::default()
                    } else if dn_safe_plan1 {
                        qlink_net::disco::DiscoProfile::safe_plan1()
                    } else if dn_initial_route == RouteKind::LanDirect {
                        qlink_net::disco::DiscoProfile::lan()
                    } else if dn_hotspot
                        || NatType::from_hint(dn_nat_atomic.load(Ordering::Relaxed)).is_symmetric()
                    {
                        qlink_net::disco::DiscoProfile::aggressive_nat()
                    } else {
                        qlink_net::disco::DiscoProfile::wan_p2p()
                    };

                    let mut disco = qlink_net::disco::DiscoTracker::with_profile(Instant::now(), profile);
                    if let Some(alias) = dn_mux.alias_snapshot() {
                        if let PhysicalTarget::Direct(peer) = alias.active {
                            disco.set_active_direct(peer, dn_initial_rtt, Instant::now());
                        }
                    }

                    let mut net_rx = qlink_net::netmon::subscribe_network_changes();
                    let mut poll_tick = tokio::time::interval(Duration::from_millis(250));
                    poll_tick.tick().await;
                    let mut quality_ticks: u32 = 0;
                    // Stage 5.4: `(net_change_started_at, baseline_aead_frames)` for <=1.5s verify / <=3s recovery.
                    let mut pending_net_migration: Option<(Instant, u64)> = None;

                    loop {
                        tokio::select! {
                            _ = dn_conn.closed() => break,
                            _ = poll_tick.tick() => {
                                let now = Instant::now();
                                let cur_aead = qlink_net::mux::quic_aead_decrypted_frame_count(&dn_conn.stats());
                                let _ = dn_mux.sync_quic_aead_rx(cur_aead);

                                // 1) Drain incoming Disco PONGs / PINGs whenever `probe_rx_slot` is not held by bg_promoter
                                let mut got_fresh_pong = false;
                                if let Ok(mut guard) = dn_probe_slot.try_lock() {
                                    if let Some(rx) = guard.as_mut() {
                                        while let Ok(pkt) = rx.try_recv() {
                                            let action = disco
                                                .handle_packet(&dn_mux, &probe_key, pkt.from, &pkt.data)
                                                .await;
                                            if disco.active_direct() == Some(pkt.from) {
                                                dn_mux.record_direct_pong();
                                                got_fresh_pong = true;
                                            }
                                            if path_quality_enabled {
                                                match action {
                                                    qlink_net::disco::DiscoAction::SwitchToBetter {
                                                        new_addr,
                                                        new_rtt_ms,
                                                        old_rtt_ms,
                                                    } => {
                                                        let overlap = Duration::from_millis(200);
                                                        let epoch = dn_mux.switch_alias_with_dual_send(
                                                            PhysicalTarget::Direct(new_addr),
                                                            overlap,
                                                        );
                                                        let route_kind = match new_addr {
                                                            SocketAddr::V4(v4) if v4.ip().is_private() || v4.ip().is_loopback() => 0,
                                                            _ => 2,
                                                        };
                                                        let _ = dn_ctrl_tx
                                                            .try_send(ControlMessage {
                                                                seq: 0,
                                                                ts_ms: now_ms(),
                                                                payload: Some(ControlPayload::SwitchPath(SwitchPath {
                                                                    epoch,
                                                                    route_kind,
                                                                    peer_addr: String::new(),
                                                                    overlap_ms: 200,
                                                                })),
                                                            });
                                                        dn_path_epoch.fetch_add(1, Ordering::AcqRel);
                                                        if qlink_media::stage7_log::is_enabled() {
                                                            qlink_media::stage7_log::record_decision_json(
                                                                "path_switch",
                                                                "DiscoTracker",
                                                                &format!(
                                                                    "{{\"new_rtt_ms\":{new_rtt_ms:.2},\"old_rtt_ms\":{old_rtt_ms:.2},\"route_kind\":{route_kind}}}"
                                                                ),
                                                            );
                                                        }
                                                        tracing::info!(
                                                            %new_addr,
                                                            new_rtt_ms = format!("{new_rtt_ms:.1}"),
                                                            old_rtt_ms = format!("{old_rtt_ms:.1}"),
                                                            "Stage 5.3 Disco switched to faster direct path with hysteresis"
                                                        );
                                                    }
                                                    qlink_net::disco::DiscoAction::ProbeAlternatives => {
                                                        for &cand in dn_alt_cands.iter().take(6) {
                                                            if Some(cand) != disco.active_direct() {
                                                                let _ = disco.send_ping(&dn_mux, &probe_key, cand).await;
                                                            }
                                                        }
                                                    }
                                                    _ => {}
                                                }
                                            }
                                        }
                                    }
                                }

                                // 2) Stage 5.4: Check fast network-change migration verification window (4.5s WAN-safe cap)
                                if let Some((changed_at, baseline_aead)) = pending_net_migration {
                                    if cur_aead > baseline_aead || got_fresh_pong {
                                        let recovery_ms = changed_at.elapsed().as_millis() as u64;
                                        pending_net_migration = None;
                                        if qlink_media::stage7_log::is_enabled() {
                                            qlink_media::stage7_log::record_decision_json(
                                                "net_migration_ok",
                                                "NetMon",
                                                &format!("{{\"recovery_ms\":{recovery_ms},\"reconnects\":0}}"),
                                            );
                                        }
                                        tracing::info!(
                                            recovery_ms,
                                            "Stage 5.4: Network switch migrated seamlessly over rebound UDP socket (0 reconnects)"
                                        );
                                    } else if changed_at.elapsed() >= Duration::from_millis(4500) {
                                        let gap = dn_mux.disconnect_gap_snapshot();
                                        tracing::warn!(
                                            elapsed_ms = changed_at.elapsed().as_millis() as u64,
                                            last_rx_gap_ms = gap.last_rx_gap_ms,
                                            "Stage 5.4: Rebound socket saw no peer reply within 4.5s after network change; closing stale QUIC to trigger fast rebuild"
                                        );
                                        dn_conn.close(3u32.into(), b"netmon fast migration rebuild");
                                        break;
                                    }
                                }

                                // 3) Sync active direct address & run Disco keepalive + 3D quality checks
                                if let Some(alias) = dn_mux.alias_snapshot() {
                                    match alias.active {
                                        PhysicalTarget::Direct(peer) => {
                                            if disco.active_direct() != Some(peer) {
                                                let rtt = dn_conn.rtt().as_secs_f64() * 1000.0;
                                                disco.set_active_direct(peer, rtt, now);
                                            }
                                            match disco.poll_due(now) {
                                                qlink_net::disco::DiscoAction::SendHeartbeat(target) => {
                                                    let _ = disco.send_ping(&dn_mux, &probe_key, target).await;
                                                }
                                                qlink_net::disco::DiscoAction::ProbeAlternatives if path_quality_enabled => {
                                                    for &cand in dn_alt_cands.iter().take(6) {
                                                        if cand != peer {
                                                            let _ = disco.send_ping(&dn_mux, &probe_key, cand).await;
                                                        }
                                                    }
                                                }
                                                qlink_net::disco::DiscoAction::TrustExpired { stale_addr, silent_ms } => {
                                                    tracing::warn!(
                                                        %stale_addr,
                                                        silent_ms,
                                                        "Stage 5.2/5.3: Disco direct heartbeat trust expired; probing alternative direct candidates"
                                                    );
                                                    for &cand in dn_alt_cands.iter().take(6) {
                                                        let _ = disco.send_ping(&dn_mux, &probe_key, cand).await;
                                                    }
                                                }
                                                _ => {}
                                            }
                                            quality_ticks = quality_ticks.wrapping_add(1);
                                            if path_quality_enabled && quality_ticks % 4 == 0 {
                                                let qpath = dn_conn.stats().path;
                                                let rtt_s = dn_conn.rtt().as_secs_f64().max(0.001);
                                                let est_bw_kbps = (qpath.cwnd as f64 * 8.0) / (rtt_s * 1000.0);
                                                let loss_pct = dn_net_metrics
                                                    .lock()
                                                    .map(|m| f64::from(m.transport_loss_percent))
                                                    .unwrap_or(0.0);
                                                if let qlink_net::disco::DiscoAction::QualityDegraded {
                                                    active_addr,
                                                    rtt_ms,
                                                    loss_pct,
                                                    est_bw_kbps,
                                                } = disco.update_transport_quality(rtt_s * 1000.0, loss_pct, est_bw_kbps, now)
                                                {
                                                    tracing::warn!(
                                                        %active_addr,
                                                        rtt_ms = format!("{rtt_ms:.1}"),
                                                        loss_pct = format!("{loss_pct:.1}"),
                                                        est_bw_kbps = format!("{est_bw_kbps:.0}"),
                                                        "Stage 5.3: Direct path sustained quality degradation; probing alternative direct paths"
                                                    );
                                                    for &cand in dn_alt_cands.iter().take(6) {
                                                        if cand != active_addr {
                                                            let _ = disco.send_ping(&dn_mux, &probe_key, cand).await;
                                                        }
                                                    }
                                                }
                                            }
                                        }
                                        _ => {
                                            if disco.active_direct().is_some() {
                                                disco.clear_active_direct();
                                            }
                                        }
                                    }
                                }
                            }
                            Ok(ev) = net_rx.recv() => {
                                if dn_is_loopback {
                                    continue;
                                }
                                tracing::info!(
                                    seq = ev.seq,
                                    ?ev.source,
                                    fast_migration = fast_migration_enabled,
                                    "Viewer netmon: network interface changed; rebinding socket & probing direct migration"
                                );
                                qlink_net::netcheck::invalidate_netcheck_cache();
                                qlink_net::connector::invalidate_stun_pool_cache();
                                let gap_now = dn_mux.disconnect_gap_snapshot();
                                let on_ws_relay = dn_mux
                                    .alias_snapshot()
                                    .is_some_and(|a| matches!(a.active, PhysicalTarget::WsRelay));
                                // QUIC keep_alive_interval is 2500ms, so on a static desktop
                                // `last_rx_gap_ms` is routinely 1500..2500ms even on a 100% healthy link!
                                // Only tear down the working UDP socket when we have genuine unanswered
                                // outbound traffic OR >3200ms silence (exceeding keepalive + RTT).
                                let path_healthy = on_ws_relay
                                    || (gap_now.last_rx_gap_ms < 3200
                                        && gap_now.unanswered_tx_ms < 1200);
                                if path_healthy {
                                    tracing::info!(
                                        seq = ev.seq,
                                        on_ws_relay,
                                        last_rx_gap_ms = gap_now.last_rx_gap_ms,
                                        unanswered_tx_ms = gap_now.unanswered_tx_ms,
                                        "Viewer netmon: active path still healthy; skipping destructive UDP rebind"
                                    );
                                } else if fast_migration_enabled {
                                    if let Err(e) = dn_mux.rebind_for_network_change() {
                                        tracing::warn!(error = %e, "Stage 5.4: UDP socket rebind failed; refreshing TUN bypass");
                                        let _ = dn_mux.enable_tun_bypass();
                                    }
                                    let baseline_aead = qlink_net::mux::quic_aead_decrypted_frame_count(&dn_conn.stats());
                                    pending_net_migration = Some((Instant::now(), baseline_aead));
                                } else {
                                    let _ = dn_mux.enable_tun_bypass();
                                }
                                // Re-register armed UDP Relay on new uplink so rescue path stays hot
                                if let Some(alias) = dn_mux.alias_snapshot() {
                                    if let Some(relay) = alias.armed_relay {
                                        let _ = dn_mux
                                            .register_with_relay(relay.server_addr, relay.session_token)
                                            .await;
                                    }
                                    // Immediately burst 3 authenticated PINGs to known direct peer on new socket
                                    if let Some(direct_peer) = alias.known_direct {
                                        for _ in 0..3 {
                                            let _ = disco.send_ping(&dn_mux, &probe_key, direct_peer).await;
                                        }
                                    }
                                }
                                let (fresh_cands, _) =
                                    gather_instant_candidates(dn_mux.local_addr().port());
                                let mut addrs: Vec<String> =
                                    fresh_cands.into_iter().map(|c| c.addr).collect();
                                if let Some(qad) = dn_mux.relay_observed_addr() {
                                    let s = qad.to_string();
                                    if !addrs.contains(&s) {
                                        addrs.push(s);
                                    }
                                }
                                let _ = dn_ctrl_tx
                                    .try_send(ControlMessage {
                                        seq: 0,
                                        ts_ms: now_ms(),
                                        payload: Some(ControlPayload::CandidateUpdate(
                                            CandidateUpdate {
                                                addrs,
                                                nat_hint: dn_nat_atomic.load(Ordering::Relaxed),
                                                network_changed: true,
                                            },
                                        )),
                                    });
                            }
                        }
                    }
                })
                .abort_handle(),
            )
        };

        Ok(Self {
            session_id,
            path: won,
            conn,
            _endpoint: endpoint,
            _mux: mux_handle,
            _ws_pump: ws_pump_handle,
            _cf_relay: cf_relay_slot,
            _bg_promoter: bg_promoter_handle,
            _disco_netmon: disco_netmon_handle,
            _portmap_lease: viewer_portmap_lease,
            path_epoch,
            probe_rx: probe_rx_slot,
            probe_key,
            control_tx: out_tx,
            control_rx: in_rx,
            input_v2_tx: Arc::new(Mutex::new(None)),
            fast_input_v2_active: AtomicBool::new(false),
            video_rx,
            audio_rx,
            latency,
            net_metrics,
            external_local_drops,
            thermal_level,
            seq: AtomicU64::new(1),
            mouse_seq: AtomicU32::new(1),
            input_seq: AtomicU32::new(1),
            rel_seq: AtomicU32::new(1),
            wheel_seq: AtomicU32::new(1),
        })
    }

    /// Unified 3-domain network/drop snapshot (window-delta transport loss, FEC unrecoverable, local drops).
    pub fn net_metrics(&self) -> ViewerNetMetrics {
        self.net_metrics.lock().map(|g| *g).unwrap_or_default()
    }

    /// Reports a local decoder/render queue drop without polluting network congestion loss.
    pub fn record_local_drop(&self) {
        self.external_local_drops.fetch_add(1, Ordering::Relaxed);
    }

    /// Updates mobile/client device thermal state (0=Nominal, 1=Fair, 2=Serious, 3=Critical)
    /// so `TelemetryFeedback` reports genuine thermal pressure to Host.
    pub fn set_thermal_level(&self, level: u32) {
        self.thermal_level.store(level.min(3), Ordering::Relaxed);
    }

    /// Shared 10us-resolution segmented latency tracker (also fed by Viewer decoder & presenter).
    pub fn latency_tracker(&self) -> Arc<Mutex<SegmentedLatencyTracker>> {
        self.latency.clone()
    }

    pub fn mux_handle(&self) -> MuxHandle {
        self._mux.clone()
    }

    /// Monotonic counter incremented every time this interactive session migrates/promotes paths
    /// (e.g. Relay -> P2P), allowing paired `qlink-bulk/2` connections to follow seamlessly.
    pub fn path_epoch(&self) -> u64 {
        self.path_epoch.load(Ordering::Acquire)
    }

    pub fn path_epoch_handle(&self) -> Arc<AtomicU64> {
        self.path_epoch.clone()
    }

    /// Coordinates a seamless Relay -> P2P hot path promotion with `overlap_ms` dual-send overlap.
    pub async fn send_switch_path(
        &self,
        epoch: u64,
        route_kind: u32,
        peer_addr: SocketAddr,
        overlap_ms: u32,
    ) -> Result<()> {
        self.send_control(ControlPayload::SwitchPath(SwitchPath {
            epoch,
            route_kind,
            peer_addr: peer_addr.to_string(),
            overlap_ms,
        }))
        .await
    }

    /// Phase 2.2: Immediately executes a 3-round authenticated HMAC probe burst against `candidates`
    /// on the live QUIC socket; if 3 consecutive replies win, engages 200ms dual-send overlap and sends
    /// `SwitchPath` to promote the live Relay session to direct P2P with zero stream interruption!
    pub async fn try_promote_relay_to_p2p_now(
        &self,
        candidates: &[SocketAddr],
        per_round_timeout: Duration,
    ) -> Result<Option<(SocketAddr, u64)>> {
        let mut ctrl = PathMigrationController::new(PathMigrationConfig::default());
        let mut guard = self.probe_rx.lock().await;
        let Some(rx) = guard.as_mut() else {
            return Ok(None);
        };
        if let Some((peer_addr, epoch)) = run_p2p_promotion_probe_burst(
            &self._mux,
            rx,
            &self.probe_key,
            candidates,
            &mut ctrl,
            per_round_timeout,
        )
        .await
        {
            let overlap_ms = ctrl.config().dual_send_overlap.as_millis() as u32;
            let route_kind = match peer_addr {
                SocketAddr::V4(v4) if v4.ip().is_private() || v4.ip().is_loopback() => 0,
                _ => 2,
            };
            // Viewer's own local UDP socket address is what Host should direct-send to!
            let viewer_direct_addr = match peer_addr {
                SocketAddr::V4(v4) if v4.ip().is_loopback() => {
                    SocketAddr::new(std::net::IpAddr::V4(std::net::Ipv4Addr::LOCALHOST), self._mux.local_addr().port())
                }
                _ => self._mux.local_addr(),
            };
            self.send_switch_path(epoch, route_kind, viewer_direct_addr, overlap_ms)
                .await?;
            self.path_epoch.fetch_add(1, Ordering::AcqRel);
            return Ok(Some((peer_addr, epoch)));
        }
        Ok(None)
    }

    /// Phase 2.3: Zero-Hub Offline Direct LAN E2EE QUIC Connection (`LAN IP:Port + Assist Code`).
    ///
    /// Probes DF-flag PMTU first (unlocking `1410B` shards when supported, safe `1140B` fallback otherwise),
    /// connects directly over E2EE TLS 1.3 QUIC with ZERO Hub / internet connectivity, and authenticates
    /// via keyed-BLAKE3 Assist-Code challenge-response.
    pub async fn connect_direct_lan(
        identity: &DeviceIdentity,
        target: DirectLanTarget,
    ) -> Result<Self> {
        let pmtu = qlink_net::pmtu::probe_lan_pmtu(target.addr, Duration::from_millis(100)).await;
        let initial_mtu = if pmtu.df_verified {
            if target.addr.is_ipv6() { 1452 } else { 1472 }
        } else {
            1200
        };

        let (mux_sock, mux_handle, _ch) = bind_mux_socket(0)?;
        let client_cfg = identity.quic_client_config_with_mtu(None, initial_mtu)?;
        let runtime = quinn::default_runtime().ok_or_else(|| anyhow!("no async runtime"))?;
        let mut ep_cfg = quinn::EndpointConfig::default();
        ep_cfg.max_udp_payload_size(initial_mtu)?;
        let endpoint = quinn::Endpoint::new_with_abstract_socket(
            ep_cfg,
            None,
            Arc::new(mux_sock),
            runtime,
        )?;

        let remote_norm = normalize_target(mux_handle.local_addr(), target.addr);
        let connecting = endpoint.connect_with(client_cfg, remote_norm, "qlink.local")?;
        let conn = tokio::time::timeout(Duration::from_secs(5), connecting)
            .await
            .map_err(|_| anyhow!("Direct LAN QUIC handshake timed out"))??;
        if peer_cert_pubkey(&conn) == Some(identity.public_key_bytes()) {
            conn.close(1u32.into(), b"self-control rejected");
            return Err(anyhow!("不能远程控制本机设备"));
        }

        let (mut ctrl_send, mut ctrl_recv) = conn.open_bi().await?;
        let _ = ctrl_send.set_priority(0);
        // Write 1-byte stream trigger (`0x01`) so QUIC materializes the Bi-Stream immediately for Host's `accept_bi()`.
        ctrl_send.write_all(&[0x01]).await?;

        // Complete zero-Hub keyed-BLAKE3 Assist-Code challenge-response
        let challenge = tokio::time::timeout(Duration::from_secs(5), read_control(&mut ctrl_recv))
            .await
            .map_err(|_| anyhow!("Direct LAN auth challenge timed out"))??
            .ok_or_else(|| anyhow!("Host closed before auth challenge"))?;
        let nonce = match challenge.payload {
            Some(ControlPayload::AuthChallenge(ch)) => ch.nonce,
            _ => return Err(anyhow!("unexpected handshake message from direct LAN Host")),
        };
        let mac = compute_lan_auth_mac(&target.assist_code, &nonce);
        write_control(
            &mut ctrl_send,
            &ControlMessage {
                seq: 0,
                ts_ms: now_ms(),
                payload: Some(ControlPayload::AuthResponse(AuthResponse {
                    proof_hex: hex::encode(mac),
                })),
            },
        )
        .await?;

        let (out_tx, mut out_rx) = mpsc::channel::<ControlMessage>(256);
        let (in_tx, in_rx) = mpsc::channel::<ControlMessage>(128);
        let (video_tx, video_rx) = qlink_media::pipeline::frame_queue::<ReconstructedFrame>(24);
        let (audio_tx, audio_rx) = mpsc::channel::<AudioDatagram>(32);
        let latency = Arc::new(Mutex::new(SegmentedLatencyTracker::default()));

        tokio::spawn(async move {
            while let Some(msg) = out_rx.recv().await {
                if write_control(&mut ctrl_send, &msg).await.is_err() {
                    break;
                }
            }
        });
        tokio::spawn(async move {
            while let Ok(Some(msg)) = read_control(&mut ctrl_recv).await {
                if in_tx.send(msg).await.is_err() {
                    break;
                }
            }
        });

        let dg_conn = conn.clone();
        let fb_tx = out_tx.clone();
        let dg_latency = latency.clone();
        tokio::spawn(async move {
            let mut decoder = FecDecoder::new();
            decoder.set_rtt_ms(dg_conn.rtt().as_secs_f64() * 1000.0);
            let mono_origin = Instant::now();
            // 5ms expire/NACK cadence halves tail-loss detection lag (was 10ms) with minimal CPU cost
            let mut tick = tokio::time::interval(Duration::from_millis(5));
            let mut last_idr_req = Instant::now();
            let mut last_frame_id: u32 = 0;

            let _ = fb_tx.try_send(ControlMessage {
                seq: 0,
                ts_ms: now_ms(),
                payload: Some(ControlPayload::RequestIdr(RequestIdr {
                    last_received_frame_id: 0,
                })),
            });

            let mut direct_cs_seq: u32 = 0;
            let mut direct_cs_tick = tokio::time::interval(Duration::from_millis(1000));
            direct_cs_tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
            if qlink_media::perf_trace::is_enabled() {
                direct_cs_seq = direct_cs_seq.wrapping_add(1);
                let t1 = qlink_media::perf_trace::qpc_now_us();
                let _ = dg_conn.send_datagram(ClockSyncDatagram::request(direct_cs_seq, t1).encode());
            }

            loop {
                tokio::select! {
                    _ = direct_cs_tick.tick(), if qlink_media::perf_trace::is_enabled() => {
                        direct_cs_seq = direct_cs_seq.wrapping_add(1);
                        let t1 = qlink_media::perf_trace::qpc_now_us();
                        let _ = dg_conn.send_datagram(ClockSyncDatagram::request(direct_cs_seq, t1).encode());
                    }
                    dg = dg_conn.read_datagram() => {
                        let Ok(bytes) = dg else { break; };
                        if let Some(cs) = ClockSyncDatagram::decode(bytes.clone()) {
                            if cs.is_resp {
                                let t4 = qlink_media::perf_trace::qpc_now_us();
                                let t4_minus_t1 = t4.saturating_sub(cs.t1_us);
                                let host_proc = cs.t3_us.saturating_sub(cs.t2_us);
                                let rtt_us = t4_minus_t1.saturating_sub(host_proc);
                                if qlink_media::perf_trace::is_enabled() {
                                    qlink_media::perf_trace::record_stage(
                                        qlink_media::perf_trace::ROLE_VIEWER,
                                        qlink_media::perf_trace::PerfEventKind::ClockSync,
                                        cs.seq,
                                        cs.t1_us,
                                        cs.t2_us,
                                        rtt_us.min(u32::MAX as u64) as u32,
                                        host_proc.min(u32::MAX as u64) as u32,
                                        t4_minus_t1.min(u32::MAX as u64) as u32,
                                        0,
                                        0,
                                        0,
                                        0,
                                    );
                                }
                            }
                            continue;
                        }
                        if let Some((ahdr, apayload)) = qlink_proto::media::AudioPacketHeader::decode(bytes.clone()) {
                            let _ = audio_tx.try_send(AudioDatagram {
                                kind: ahdr.kind,
                                seq: ahdr.seq,
                                timestamp_48k: ahdr.timestamp_48k,
                                payload: apayload,
                            });
                            continue;
                        }
                        let out = decoder.push_datagram(bytes, Instant::now());
                        for nack in out.nack_requests {
                            let _ = dg_conn.send_datagram(nack.encode());
                        }
                        if out.need_idr && last_idr_req.elapsed() >= Duration::from_millis(80) {
                            last_idr_req = Instant::now();
                            let _ = fb_tx.try_send(ControlMessage {
                                seq: 0,
                                ts_ms: now_ms(),
                                payload: Some(ControlPayload::RequestIdr(RequestIdr {
                                    last_received_frame_id: last_frame_id,
                                })),
                            });
                        }
                        for frame in out.completed {
                            last_frame_id = frame.frame_id;
                            let recv_mono_low = (mono_origin.elapsed().as_millis() & 0xFFFF) as u16;
                            let rtt_ms = dg_conn.rtt().as_secs_f32() * 1000.0;
                            if let Ok(mut lt) = dg_latency.lock() {
                                lt.record_host_and_net(
                                    frame.protocol_v2,
                                    frame.cap_delta_10us,
                                    frame.enc_delta_10us,
                                    frame.send_ts_ms_low,
                                    recv_mono_low,
                                    frame.fec_span_ms,
                                    rtt_ms,
                                );
                            }
                            let keyframe = frame.keyframe;
                            match video_tx.push(frame, keyframe) {
                                qlink_media::pipeline::PushOutcome::Closed
                                | qlink_media::pipeline::PushOutcome::Queued { .. } => {}
                                qlink_media::pipeline::PushOutcome::WaitingForIdr
                                | qlink_media::pipeline::PushOutcome::Overflow => {
                                    if last_idr_req.elapsed() >= Duration::from_millis(80) {
                                        last_idr_req = Instant::now();
                                        let _ = fb_tx.try_send(ControlMessage {
                                            seq: 0,
                                            ts_ms: now_ms(),
                                            payload: Some(ControlPayload::RequestIdr(RequestIdr {
                                                last_received_frame_id: last_frame_id,
                                            })),
                                        });
                                    }
                                }
                            }
                        }
                    }
                    _ = tick.tick() => {
                        let jitter_now = dg_latency
                            .lock()
                            .map(|lt| f64::from(lt.net_arrival_jitter_ms()))
                            .unwrap_or(0.0);
                        decoder.set_network_conditions(
                            dg_conn.rtt().as_secs_f64() * 1000.0,
                            jitter_now,
                        );
                        let out = decoder.expire(Instant::now());
                        for nack in out.nack_requests {
                            let _ = dg_conn.send_datagram(nack.encode());
                        }
                        if out.need_idr && last_idr_req.elapsed() >= Duration::from_millis(80) {
                            last_idr_req = Instant::now();
                            let _ = fb_tx.try_send(ControlMessage {
                                seq: 0,
                                ts_ms: now_ms(),
                                payload: Some(ControlPayload::RequestIdr(RequestIdr {
                                    last_received_frame_id: last_frame_id,
                                })),
                            });
                        }
                        for frame in out.completed {
                            last_frame_id = frame.frame_id;
                            let keyframe = frame.keyframe;
                            match video_tx.push(frame, keyframe) {
                                qlink_media::pipeline::PushOutcome::Closed
                                | qlink_media::pipeline::PushOutcome::Queued { .. } => {}
                                qlink_media::pipeline::PushOutcome::WaitingForIdr
                                | qlink_media::pipeline::PushOutcome::Overflow => {
                                    if last_idr_req.elapsed() >= Duration::from_millis(80) {
                                        last_idr_req = Instant::now();
                                        let _ = fb_tx.try_send(ControlMessage {
                                            seq: 0,
                                            ts_ms: now_ms(),
                                            payload: Some(ControlPayload::RequestIdr(RequestIdr {
                                                last_received_frame_id: last_frame_id,
                                            })),
                                        });
                                    }
                                }
                            }
                        }
                    }
                }
            }
        });

        let rtt_ms = conn.rtt().as_secs_f64() * 1000.0;
        Ok(Self {
            session_id: format!("lan-direct-{}", now_ms()),
            path: WonPath {
                route: RouteKind::LanDirect,
                peer_addr: target.addr,
                rtt_ms,
                hotspot_link: false,
            },
            conn,
            _endpoint: endpoint,
            _mux: mux_handle,
            _ws_pump: None,
            _cf_relay: Arc::new(Mutex::new(None)),
            _bg_promoter: None,
            _disco_netmon: None,
            _portmap_lease: Arc::new(Mutex::new(None)),
            path_epoch: Arc::new(AtomicU64::new(0)),
            probe_rx: Arc::new(tokio::sync::Mutex::new(None)),
            probe_key: [0u8; 32],
            control_tx: out_tx,
            control_rx: in_rx,
            input_v2_tx: Arc::new(Mutex::new(None)),
            fast_input_v2_active: AtomicBool::new(false),
            video_rx,
            audio_rx,
            latency,
            net_metrics: Arc::new(Mutex::new(ViewerNetMetrics::default())),
            external_local_drops: Arc::new(AtomicU32::new(0)),
            thermal_level: Arc::new(AtomicU32::new(0)),
            seq: AtomicU64::new(1),
            mouse_seq: AtomicU32::new(1),
            input_seq: AtomicU32::new(1),
            rel_seq: AtomicU32::new(1),
            wheel_seq: AtomicU32::new(1),
        })
    }

    /// Opens dedicated high-priority QUIC `Bi-Stream 2 (+10)` (`STREAM_INPUT_V2 = 0x04`) and enables
    /// 0-RTT companion datagrams (`0x27`) for discrete keys & mouse clicks (R8).
    /// Idempotent: calling more than once is a no-op once active.
    pub async fn enable_fast_input_v2(&self) -> Result<()> {
        if self.fast_input_v2_active.load(Ordering::Acquire) {
            return Ok(());
        }
        let (mut send, _recv) = self.conn.open_bi().await?;
        let _ = send.set_priority(10);
        send.write_all(&[STREAM_INPUT_V2]).await?;
        let (tx, mut rx) = mpsc::channel::<ControlMessage>(512);
        tokio::spawn(async move {
            let _keep_recv = _recv;
            while let Some(msg) = rx.recv().await {
                if write_control(&mut send, &msg).await.is_err() {
                    break;
                }
            }
        });
        if let Ok(mut guard) = self.input_v2_tx.lock() {
            *guard = Some(tx);
        }
        self.fast_input_v2_active.store(true, Ordering::Release);
        Ok(())
    }

    pub fn is_fast_input_v2_active(&self) -> bool {
        self.fast_input_v2_active.load(Ordering::Acquire)
    }

    fn next_nonzero(counter: &AtomicU32) -> u32 {
        loop {
            let v = counter.fetch_add(1, Ordering::Relaxed);
            if v != 0 {
                return v;
            }
        }
    }

    /// Sends a 13-byte 0-RTT unreliable relative mouse delta datagram (`0x25`) for RawInput FPS lock.
    pub fn send_mouse_rel_fast(&self, dx: i32, dy: i32) -> Result<()> {
        let seq = Self::next_nonzero(&self.rel_seq);
        let pkt = FastMouseRelDatagram { seq, dx, dy }.encode();
        self.conn.send_datagram(pkt)?;
        Ok(())
    }

    /// Sends a 9-byte 0-RTT unreliable sub-detent wheel datagram (`0x26`) preserving raw `i16` trackpad deltas.
    pub fn send_wheel_fast(&self, dx: i16, dy: i16) -> Result<()> {
        let seq = Self::next_nonzero(&self.wheel_seq);
        let pkt = FastWheelDatagram { seq, dx, dy }.encode();
        self.conn.send_datagram(pkt)?;
        Ok(())
    }

    pub fn take_audio_rx(&mut self) -> Option<mpsc::Receiver<AudioDatagram>> {
        let (_tx, dummy_rx) = mpsc::channel(1);
        Some(std::mem::replace(&mut self.audio_rx, dummy_rx))
    }

    pub fn take_video_rx(&mut self) -> qlink_media::pipeline::FrameQueueRx<ReconstructedFrame> {
        std::mem::replace(
            &mut self.video_rx,
            qlink_media::pipeline::FrameQueueRx::closed(),
        )
    }

    pub fn take_control_rx(&mut self) -> mpsc::Receiver<ControlMessage> {
        let (_tx, dummy_rx) = mpsc::channel(1);
        std::mem::replace(&mut self.control_rx, dummy_rx)
    }

    pub async fn recv_audio_packet(&mut self) -> Option<AudioDatagram> {
        self.audio_rx.recv().await
    }

    /// Sends one Viewer -> Host bidirectional microphone datagram (`MEDIA_MIC_ADPCM = 0x22`).
    pub fn send_mic_packet(&self, seq: u32, timestamp_48k: u32, adpcm_payload: &[u8]) -> Result<()> {
        let hdr = qlink_proto::media::AudioPacketHeader {
            kind: qlink_proto::media::MEDIA_MIC_ADPCM,
            seq,
            timestamp_48k,
        };
        self.conn.send_datagram(hdr.encode(adpcm_payload))?;
        Ok(())
    }

    /// Allocates a non-zero monotonic mouse sequence shared across 0-RTT datagrams and reliable
    /// control-stream `MouseMoveAbs` messages so late packets can NEVER pull the cursor backward.
    pub fn next_mouse_seq(&self) -> u32 {
        loop {
            let seq = self.mouse_seq.fetch_add(1, Ordering::Relaxed);
            if seq != 0 {
                return seq;
            }
        }
    }

    /// Sends a 13-byte 0-RTT unreliable absolute mouse position datagram (`0x23`) with a caller-supplied
    /// sequence number (allocated via `next_mouse_seq`).
    pub fn send_mouse_abs_fast_with_seq(&self, seq: u32, x: f32, y: f32) -> Result<()> {
        let pkt = FastMouseDatagram { seq, x, y }.encode();
        self.conn.send_datagram(pkt)?;
        Ok(())
    }

    /// Sends a 13-byte 0-RTT unreliable absolute mouse position datagram (`0x23`), completely
    /// bypassing QUIC reliable stream Head-of-Line blocking on lossy P2P / 5G links!
    pub fn send_mouse_abs_fast(&self, x: f32, y: f32) -> Result<()> {
        let seq = self.next_mouse_seq();
        self.send_mouse_abs_fast_with_seq(seq, x, y)
    }

    pub async fn send_input(&self, mut input: InputEvent) -> Result<()> {
        let v2_tx = if self.fast_input_v2_active.load(Ordering::Acquire) {
            self.input_v2_tx.lock().ok().and_then(|g| g.clone())
        } else {
            None
        };
        if let Some(ref tx) = v2_tx {
            // R8: Stamp strict monotonic `input_seq` and fire 0-RTT companion datagram (`0x27`)
            // alongside reliable high-priority Bi-Stream 2 (+10) for discrete keys & mouse clicks!
            match input.event {
                Some(InputKind::Key(ref mut k)) => {
                    let seq = Self::next_nonzero(&self.input_seq);
                    k.input_seq = seq;
                    let dg = FastDiscreteInputDatagram::key(
                        seq,
                        k.vk_code,
                        k.scan_code as u16,
                        k.pressed,
                        k.extended,
                    );
                    let _ = self.conn.send_datagram(dg.encode());
                }
                Some(InputKind::MouseButton(ref mut b)) => {
                    let seq = Self::next_nonzero(&self.input_seq);
                    b.input_seq = seq;
                    let dg = FastDiscreteInputDatagram::mouse_button(seq, b.button, b.pressed);
                    let _ = self.conn.send_datagram(dg.encode());
                }
                _ => {}
            }
            let msg = ControlMessage {
                seq: self.seq.fetch_add(1, Ordering::Relaxed),
                ts_ms: now_ms(),
                payload: Some(ControlPayload::Input(input)),
            };
            match tx.send(msg).await {
                Ok(()) => return Ok(()),
                Err(send_err) => {
                    // If Bi-Stream 2 closed unexpectedly, fall back gracefully to Control Stream 0
                    // instead of aborting the viewer input loop!
                    self.fast_input_v2_active.store(false, Ordering::Release);
                    tracing::warn!("Viewer Bi-Stream 2 closed; falling back to Control Stream 0 for input");
                    return self
                        .control_tx
                        .send(send_err.0)
                        .await
                        .map_err(|_| anyhow!("viewer control stream closed"));
                }
            }
        }

        let msg = ControlMessage {
            seq: self.seq.fetch_add(1, Ordering::Relaxed),
            ts_ms: now_ms(),
            payload: Some(ControlPayload::Input(input)),
        };
        self.control_tx
            .send(msg)
            .await
            .map_err(|_| anyhow!("viewer control stream closed"))
    }

    pub async fn send_control(&self, payload: ControlPayload) -> Result<()> {
        let msg = ControlMessage {
            seq: self.seq.fetch_add(1, Ordering::Relaxed),
            ts_ms: now_ms(),
            payload: Some(payload),
        };
        self.control_tx
            .send(msg)
            .await
            .map_err(|_| anyhow!("viewer control stream closed"))
    }

    pub async fn recv_video_frame(&mut self) -> Option<ReconstructedFrame> {
        self.video_rx.recv().await
    }

    pub async fn recv_control(&mut self) -> Option<ControlMessage> {
        self.control_rx.recv().await
    }

    pub fn close(&self) {
        self.conn.close(0u32.into(), b"viewer closed");
    }
}

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as u64
}
