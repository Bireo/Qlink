//! Qlink Viewer Session Engine (控制端核心 — Windows / Android / iOS 共享).
//!
//! Connects to a target `DeviceID` via `qlink-hub`, races Free-First 4-Tier paths
//! (LAN -> Public IPv6 -> IPv4 P2P -> Relay Backup), establishes E2EE mutual-auth QUIC,
//! reconstructs RS-FEC video frames in 0 RTT, and reports telemetry + IDR requests.

pub use crate::attempt::ViewerConnectAttempt;

use crate::assist::{
    BgpAssistChannel, ASSIST_TYPE_DATAGRAM, ASSIST_TYPE_STATE_HINT,
};
use crate::host::compute_lan_auth_mac;
use crate::input_order::STREAM_INPUT_V2;
use crate::stream_io::{read_control, write_control};
use anyhow::{anyhow, Result};
use qlink_media::fec::{FecDecoder, ReconstructedFrame};
use qlink_media::telemetry::SegmentedLatencyTracker;
use qlink_net::birthday::{
    clear_peer_birthday_cooldown, is_peer_in_birthday_cooldown, negotiate_birthday_role,
    record_peer_birthday_cooldown, run_bg_birthday_easy_sprayer, run_bg_birthday_hard_opener,
    BgBirthdayConfig, BgBirthdayPermit, BirthdayRole, BG_BIRTHDAY_EASY_SPRAY_ROUND1,
    BG_BIRTHDAY_EASY_SPRAY_ROUND2,
};
use qlink_net::cf_relay::{connect_cf_ws_relay, CfRelayHandle};
use qlink_net::portmap::PortMapLeaseGuard;
use qlink_net::connector::{
    build_padded_probe, build_probe, gather_instant_candidates, is_mtu_safe_probe,
    prepare_relay_race, race_free_first_with_trickle, should_escalate_to_cf_edge_relay,
    spawn_trickle_gatherer_with_extras, verify_probe, CfWsBackgroundDial, NatType, RouteKind,
    TrickleUpdate, WonPath, TWO_ROUND_DEFAULT_BUDGET,
};
use qlink_net::identity::{
    infer_ack_path_profile, local_default_ack_profile, AckPathProfile, DeviceIdentity,
};
use qlink_net::lan_discovery::DirectLanTarget;
use qlink_net::masque_relay::{relay_mode_from_env, MasqueRelayHandle};
use qlink_net::migration::{
    run_p2p_promotion_probe_burst, run_p2p_promotion_probe_burst_ex, stability_guard,
    MigrationAction, PathMigrationConfig, PathMigrationController,
};
use qlink_net::mux::{
    bind_mux_socket, normalize_target, unwrap_v4_mapped, DemuxPacket, MuxHandle, PhysicalTarget,
    RelayRoute, WsRelayRoute, RELAY_VIRTUAL_PEER_V4,
};
use qlink_net::qlog::{spawn_qlog_sampler, QlogSamplerHandle};
use qlink_net::signaling::{connect_signaling, SignalClientEvent};
use qlink_proto::control::{
    AuthResponse, CandidateUpdate, ControlMessage, ControlPayload, InputEvent, InputKind,
    PunchSync, RequestIdr, SwitchPath, TelemetryFeedback,
};
use qlink_proto::media::{
    FastDiscreteInputDatagram, FastMouseDatagram, FastMouseRelDatagram, FastWheelDatagram,
};
use qlink_proto::signaling::{ConnectRequest, SignalBody, SignalEnvelope};
use rand::RngCore;
use std::net::SocketAddr;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
use tokio::sync::mpsc;

/// iOS `AVSampleBufferDisplayLayer` cannot acknowledge hardware DPB LTR anchor retention;
/// use compact VBV-bounded IDRs on iOS instead of `NvEncInvalidateRefFrames` LTR-NACK to
/// prevent persistent HEVC reference-frame corruption when VideoToolbox evicts an anchor.
#[inline]
fn viewer_ltr_enabled() -> bool {
    #[cfg(target_os = "ios")]
    {
        false
    }
    #[cfg(not(target_os = "ios"))]
    {
        !qlink_proto::media::is_ltr_disabled()
    }
}

#[inline]
fn viewer_output_deadline_enabled() -> bool {
    std::env::var("QLINK_OUTPUT_DEADLINE").is_ok_and(|v| v == "1")
}

fn apply_output_deadline_reserve(
    decoder: &mut FecDecoder,
    deadline_trial: bool,
    submitted_fps: u32,
    decode_p95_ms: f32,
    present_p99_ms: f32,
) -> f64 {
    if deadline_trial && submitted_fps >= 15 && decode_p95_ms > 0.0 {
        let reserve = f64::from(decode_p95_ms + present_p99_ms + 500.0 / submitted_fps as f32);
        decoder.set_output_reserve_ms(reserve);
        reserve
    } else {
        decoder.set_output_reserve_ms(0.0);
        0.0
    }
}

fn canonical_device_id(raw: &str) -> String {
    raw.chars()
        .filter(|c| !c.is_whitespace() && *c != '-')
        .flat_map(|c| c.to_uppercase())
        .collect()
}

fn peer_cert_pubkey(conn: &quinn::Connection) -> Option<[u8; 32]> {
    qlink_net::identity::extract_peer_ed25519_pubkey(conn)
}

/// Progress callback invoked at key connection milestones (Signaling -> Verify -> Punch -> QUIC).
pub type StageCallback = Arc<dyn Fn(&'static str) + Send + Sync>;

/// One bounded budget for a user connect or continuous outage recovery.
/// The existing per-phase policy/relay deadlines remain unchanged.
pub const VIEWER_CONNECT_BUDGET: Duration = Duration::from_secs(30);

#[derive(Debug)]
struct ViewerConnectFailure {
    error: anyhow::Error,
    retryable: bool,
}
impl std::fmt::Display for ViewerConnectFailure {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}", self.error)
    }
}
impl std::error::Error for ViewerConnectFailure {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        Some(self.error.as_ref())
    }
}

/// Consume the core's retry classification; callers must not independently
/// retry rejected, policy-blocked or expired requests based on UI wording.
pub fn viewer_connect_failure_retryable(error: &anyhow::Error) -> bool {
    error.downcast_ref::<ViewerConnectFailure>().is_some_and(|e| e.retryable)
}

fn connect_failure(error: anyhow::Error, retryable: bool) -> anyhow::Error {
    ViewerConnectFailure { error, retryable }.into()
}

fn classify_connect_retry(message: &str, no_retry: bool) -> bool {
    let low = message.to_ascii_lowercase();
    let non_retryable = no_retry
        || message.contains("权限")
        || message.contains("暂不可用")
        || message.contains("拒绝")
        || message.contains("不在线")
        || message.contains("本机")
        || message.contains("一对一")
        || message.contains("控制中")
        || low.contains("rejected")
        || low.contains("offline");
    !non_retryable
        && (message.contains("超时")
            || message.contains("直连建立失败")
            || low.contains("timed out")
            || low.contains("timeout")
            || low.contains("unreachable")
            || low.contains("no route")
            || low.contains("dns")
            || low.contains("failed to lookup")
            || low.contains("connection refused")
            || low.contains("reset by peer")
            || low.contains("network is down")
            || message.contains("信令连接已断开")
            || message.contains("信令连接已关闭")
            || message.contains("QUIC endpoint closed")
            || message.contains("QUIC handshake")
            || message.contains("signaling"))
}

/// Abort setup-only background work when the outer deadline/caller cancels
/// the connect future (dropping a Tokio JoinHandle alone detaches the task).
#[derive(Default)]
struct ConnectSetupGuard {
    tasks: Vec<tokio::task::AbortHandle>,
    conn: Option<quinn::Connection>,
}
impl ConnectSetupGuard {
    fn track(&mut self, task: &tokio::task::AbortHandle) {
        self.tasks.push(task.clone());
    }
    fn finish(&mut self) {
        self.tasks.clear();
        self.conn = None;
    }
}
impl Drop for ConnectSetupGuard {
    fn drop(&mut self) {
        for task in self.tasks.drain(..) {
            task.abort();
        }
        if let Some(conn) = self.conn.take() {
            conn.close(0u32.into(), b"viewer connect cancelled");
        }
    }
}

#[derive(Clone)]
pub struct ViewerConnectOptions {
    pub hub_ws_url: String,
    pub stun_addr: Option<SocketAddr>,
    pub target_device_id: String,
    pub force_relay: bool,
    pub allow_cf_relay: bool,
    pub p2p_grace: Duration,
}

impl Default for ViewerConnectOptions {
    fn default() -> Self {
        Self {
            hub_ws_url: String::new(),
            stun_addr: None,
            target_device_id: String::new(),
            force_relay: false,
            allow_cf_relay: false,
            p2p_grace: TWO_ROUND_DEFAULT_BUDGET,
        }
    }
}

#[inline]
fn force_relay_precheck_allowed(
    force_relay: bool,
    allow_pure_relay: bool,
    allow_cf_relay: bool,
) -> bool {
    !force_relay || allow_pure_relay || allow_cf_relay
}

#[inline]
fn should_run_bg_promoter(
    force_relay: bool,
    effective_allow_pure_relay: bool,
    has_edge_free_relay: bool,
) -> bool {
    !force_relay || (!effective_allow_pure_relay && has_edge_free_relay)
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
    pub rx_fps: u32,
    pub frame_rates: qlink_media::telemetry::FrameRates,
}

pub struct ViewerSession {
    pub session_id: String,
    pub path: WonPath,
    pub conn: quinn::Connection,
    _endpoint: quinn::Endpoint,
    _mux: MuxHandle,
    _ws_pump: Option<tokio::task::AbortHandle>,
    _cf_relay: Arc<Mutex<Option<CfRelayHandle>>>,
    _cf_ws_bg: Arc<Mutex<Option<CfWsBackgroundDial>>>,
    _masque_relay: Arc<Mutex<Option<MasqueRelayHandle>>>,
    _bg_promoter: Option<tokio::task::AbortHandle>,
    _disco_netmon: Option<tokio::task::AbortHandle>,
    _assist_pump: Option<tokio::task::AbortHandle>,
    _portmap_lease: Arc<Mutex<Option<PortMapLeaseGuard>>>,
    _qlog: Option<QlogSamplerHandle>,
    bgp_assist: Option<BgpAssistChannel>,
    assist_relay_backup: Option<qlink_net::mux::RelayRoute>,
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
    touch_seq: AtomicU32,
    _attempt: Option<ViewerConnectAttempt>,
    /// Last causal click-preceding `MouseAbs` `(ts, x, y)` so `0x27` `MouseButton` datagrams
    /// carry their exact coordinate atomically instead of racing ahead of Bi-Stream 2.
    pending_click_pos: Mutex<Option<(Instant, f32, f32)>>,
}

impl Drop for ViewerSession {
    fn drop(&mut self) {
        if let Ok(mut g) = self._cf_ws_bg.lock() {
            if let Some(bg) = g.take() {
                bg.disarm(Some(&self._mux));
            }
        }
        if let Some(h) = self._ws_pump.take() {
            h.abort();
        }
        if let Some(h) = self._bg_promoter.take() {
            h.abort();
        }
        if let Some(h) = self._disco_netmon.take() {
            h.abort();
        }
        if let Some(h) = self._assist_pump.take() {
            h.abort();
        }
    }
}

fn disarm_viewer_cf_ws(
    mux_handle: &MuxHandle,
    cf_relay_slot: &Arc<Mutex<Option<CfRelayHandle>>>,
    cf_ws_bg_slot: &Arc<Mutex<Option<CfWsBackgroundDial>>>,
) {
    if let Some(bg) = cf_ws_bg_slot
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .take()
    {
        bg.disarm(Some(mux_handle));
    }
    mux_handle.set_ws_relay(None);
    *cf_relay_slot.lock().unwrap_or_else(|e| e.into_inner()) = None;
}

/// Scoped cleanup for a proven promotion; a background CF dial cannot re-arm a
/// retired tunnel between its handle teardown and the Mux route clear.
fn retire_confirmed_viewer_relays(
    mux: &MuxHandle, epoch: u64, peer: SocketAddr, release_udp: bool,
    cf_slot: &Arc<Mutex<Option<CfRelayHandle>>>,
    cf_bg_slot: &Arc<Mutex<Option<CfWsBackgroundDial>>>,
    masque_slot: &Arc<Mutex<Option<qlink_net::masque_relay::MasqueRelayHandle>>>,
) -> bool {
    let retired = mux.retire_relay_tunnels_for_confirmed_switch(epoch, peer, release_udp, || {
        if let Some(bg) = cf_bg_slot.lock().unwrap_or_else(|e| e.into_inner()).take() {
            bg.disarm(None);
        }
        *cf_slot.lock().unwrap_or_else(|e| e.into_inner()) = None;
        *masque_slot.lock().unwrap_or_else(|e| e.into_inner()) = None;
    });
    if retired { let _ = mux.refresh_transmit_segments(); }
    retired
}

async fn wait_cf_ws_bg_if_pending(
    mux_handle: &MuxHandle,
    cf_ws_bg_slot: &Arc<Mutex<Option<CfWsBackgroundDial>>>,
    max_wait: Duration,
) {
    if mux_handle.has_ws_relay() {
        return;
    }
    let deadline = Instant::now() + max_wait;
    loop {
        if mux_handle.has_ws_relay() {
            return;
        }
        let still_pending = cf_ws_bg_slot
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .as_ref()
            .is_some_and(|bg| bg.is_pending_or_connected() && !bg.is_connected());
        if !still_pending || Instant::now() >= deadline {
            return;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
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
        Self::connect_with_policy_and_stage(
            identity,
            opts,
            relay_assist,
            allow_pure_relay,
            tools_only,
            None,
        )
        .await
    }

    /// Connects with explicit stage callbacks for crisp UI progress reporting while strictly
    /// separating connection-time hole-punch assist (auto-released once P2P wins) from
    /// user-opted-in persistent in-session `0x06` BGP Assist (`relay_assist`).
    pub async fn connect_with_policy_and_stage(
        identity: &DeviceIdentity,
        opts: ViewerConnectOptions,
        relay_assist: bool,
        allow_pure_relay: bool,
        tools_only: bool,
        on_stage: Option<StageCallback>,
    ) -> Result<Self> {
        Self::connect_on_network(identity, opts, relay_assist, allow_pure_relay, tools_only, on_stage, false).await
    }

    pub async fn connect_on_network(
        identity: &DeviceIdentity,
        opts: ViewerConnectOptions,
        relay_assist: bool,
        allow_pure_relay: bool,
        tools_only: bool,
        on_stage: Option<StageCallback>,
        cellular: bool,
    ) -> Result<Self> {
        let lifecycle = ViewerConnectAttempt::start(
            &opts.hub_ws_url, cellular, opts.force_relay, tools_only, None,
        );
        let mut session = Self::connect_for_attempt(
            identity, opts, relay_assist, allow_pure_relay, tools_only, on_stage, cellular, &lifecycle,
        ).await?;
        session._attempt = Some(lifecycle);
        Ok(session)
    }

    /// Use the same telemetry lifetime for transport reconnects of one user request.
    pub async fn connect_for_attempt(
        identity: &DeviceIdentity,
        opts: ViewerConnectOptions,
        relay_assist: bool,
        allow_pure_relay: bool,
        tools_only: bool,
        on_stage: Option<StageCallback>,
        cellular: bool,
        lifecycle: &ViewerConnectAttempt,
    ) -> Result<Self> {
        Self::connect_for_attempt_until(
            identity, opts, relay_assist, allow_pure_relay, tools_only, on_stage, cellular,
            lifecycle, tokio::time::Instant::now() + VIEWER_CONNECT_BUDGET,
        ).await
    }

    pub async fn connect_for_attempt_until(
        identity: &DeviceIdentity,
        opts: ViewerConnectOptions,
        relay_assist: bool,
        allow_pure_relay: bool,
        tools_only: bool,
        on_stage: Option<StageCallback>,
        cellular: bool,
        lifecycle: &ViewerConnectAttempt,
        deadline: tokio::time::Instant,
    ) -> Result<Self> {
        if !force_relay_precheck_allowed(opts.force_relay, allow_pure_relay, opts.allow_cf_relay) {
            lifecycle.failure("relay_policy");
            return Err(connect_failure(anyhow!("中转服务维护中，暂不可用"), false));
        }
        // Persistent in-session 0x06 BGP Assist MUST strictly reflect explicit user opt-in!
        // Never promote persistent BGP Assist on connect retry (`attempt > 0`) or `!allow_pure_relay`.
        let user_persistent_assist = relay_assist && !opts.force_relay;
        let mut last_err = None;
        for attempt in 0..2 {
            let outcome = tokio::time::timeout_at(deadline, Self::connect_once(
                identity,
                opts.clone(),
                user_persistent_assist,
                allow_pure_relay,
                tools_only,
                on_stage.clone(),
                lifecycle.transport(),
                cellular,
            )).await;
            let outcome = match outcome {
                Ok(outcome) => outcome,
                Err(_) => {
                    lifecycle.failure("timeout");
                    return Err(connect_failure(anyhow!("连接超时（总时限）"), false));
                }
            };
            match outcome {
                Ok(session) => return Ok(session),
                Err((e, no_retry)) => {
                    let msg = e.to_string();
                    let low = msg.to_ascii_lowercase();
                    let retryable = classify_connect_retry(&msg, no_retry);
                    if attempt == 0 && retryable
                        && tokio::time::Instant::now() + Duration::from_millis(350) >= deadline
                    {
                        lifecycle.failure("timeout");
                        return Err(connect_failure(anyhow!("连接超时（总时限）"), false));
                    }
                    if attempt == 0 && retryable {
                        qlink_media::metrics::emit_decision_trace(
                            qlink_media::metrics::ControllerSource::Reconnect,
                            qlink_media::metrics::DecisionParam::ReconnectTriggered,
                            attempt as f64,
                            (attempt + 1) as f64,
                            "transient_connect_retry",
                            qlink_media::metrics::DecisionContext::default(),
                        );
                        tracing::warn!(attempt = attempt + 1, error = %msg, "Transient connect failure; retrying once in 350ms");
                        last_err = Some(e);
                        tokio::time::sleep(Duration::from_millis(350)).await;
                        continue;
                    }
                    lifecycle.failure(if low.contains("offline") || msg.contains("不在线") {
                        "offline"
                    } else if low.contains("reject") || msg.contains("拒绝") || msg.contains("权限") {
                        "rejected"
                    } else if low.contains("timeout") || low.contains("timed out") || msg.contains("超时") {
                        "timeout"
                    } else if msg.contains("直连建立失败") {
                        "direct_failed"
                    } else if low.contains("quic") {
                        "quic"
                    } else {
                        "connect_failed"
                    });
                    return Err(connect_failure(e, retryable));
                }
            }
        }
        Err(connect_failure(last_err.unwrap_or_else(|| anyhow!("连接失败")), false))
    }

    async fn connect_once(
        identity: &DeviceIdentity,
        opts: ViewerConnectOptions,
        user_persistent_assist: bool,
        allow_pure_relay: bool,
        tools_only: bool,
        on_stage: Option<StageCallback>,
        observation: crate::attempt::Observation,
        cellular: bool,
    ) -> std::result::Result<Self, (anyhow::Error, bool)> {
        let mut no_retry_on_err = false;
        let res = Self::connect_once_inner(
            identity,
            opts,
            user_persistent_assist,
            allow_pure_relay,
            tools_only,
            on_stage,
            observation,
            cellular,
            &mut no_retry_on_err,
        )
        .await;
        res.map_err(|e| (e, no_retry_on_err))
    }

    async fn connect_once_inner(
        identity: &DeviceIdentity,
        opts: ViewerConnectOptions,
        user_persistent_assist: bool,
        allow_pure_relay: bool,
        tools_only: bool,
        on_stage: Option<StageCallback>,
        observation: crate::attempt::Observation,
        cellular: bool,
        no_retry_on_err: &mut bool,
    ) -> Result<Self> {
        let emit_stage = |s: &'static str| {
            if let Some(ref cb) = on_stage {
                cb(s);
            }
        };
        if canonical_device_id(&opts.target_device_id) == canonical_device_id(&identity.device_id) {
            return Err(anyhow!("不能远程控制本机设备"));
        }
        if !force_relay_precheck_allowed(opts.force_relay, allow_pure_relay, opts.allow_cf_relay) {
            return Err(anyhow!("中转服务维护中，暂不可用"));
        }
        let mut setup_guard = ConnectSetupGuard::default();
        let connect_started = Instant::now();
        emit_stage("连接信令服务...");
        let (sig_tx, mut sig_rx) = connect_signaling(&opts.hub_ws_url).await?;
        let trusted_relay_grant_origin = sig_tx.relay_grants_trusted();
        let (mux_sock, mux_handle, mut channels) = bind_mux_socket(0)?;

        let runtime = Arc::new(quinn::TokioRuntime);
        let endpoint = quinn::Endpoint::new_with_abstract_socket(
            qlink_net::mux::mux_endpoint_config(),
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
        let (stun_addr, extra_stun_addrs) = match opts.stun_addr {
            Some(sa) => (Some(sa), Vec::new()),
            None if is_loopback_hub => (None, Vec::new()),
            // Derive self-hosted Hub dual-stack STUN (IPv4 `:3478` + optional IPv6 AAAA `:3478`)
            // from `hub_ws_url` so mobile 4G/5G uses the exact same BGP STUN anchor as Host on
            // Round 0 (0ms) for both IPv4 NAT classification and IPv6 pinhole opening.
            None => {
                let (primary, extras) = derive_hub_stun_addrs(&opts.hub_ws_url).await;
                (primary.or_else(|| "111.206.174.2:3478".parse().ok()), extras)
            }
        };

        let (instant_candidates, local_ips) = gather_instant_candidates(mux_handle.local_addr().port());

        let mut probe_key = [0u8; 32];
        let mut sid_bytes = [0u8; 8];
        rand::thread_rng().fill_bytes(&mut probe_key);
        mux_handle.set_probe_key(probe_key);
        rand::thread_rng().fill_bytes(&mut sid_bytes);
        let session_id = hex::encode(sid_bytes);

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

        // Strictly separate connection-time hole-punch assist (`punch_assist`, always enabled for fast
        // 0x05 QAD / port prediction / Birthday convergence and released once P2P wins) from
        // persistent in-session `0x06` BGP Assist (`persistent_bgp_assist`, ONLY when user opted in).
        let persistent_bgp_assist = user_persistent_assist && !opts.force_relay;
        let punch_assist = !opts.force_relay;
        // Send instant LAN/IPv6 candidates immediately (0ms STUN/UPnP stall); STUN/UPnP trickle below.
        emit_stage("验证设备与密钥...");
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
                    relay_assist: persistent_bgp_assist,
                    protocol_version: qlink_proto::control::QLINK_PROTOCOL_VERSION_V3,
                    tools_only,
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
            let mut local_trickle_rx = spawn_trickle_gatherer_with_extras(
                mux_handle.clone(),
                channels.stun_rx,
                stun_addr,
                extra_stun_addrs,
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

        // Wait for ConnectResponse from Hub / Host (buffering early Trickle & WS relay packets!)
        if let Some(ref h) = local_trickle_abort {
            setup_guard.track(h);
        }
        let resp = tokio::time::timeout(Duration::from_secs(10), async {
            while let Some(evt) = sig_rx.recv().await {
                match evt {
                    SignalClientEvent::Message(env) => match env.body {
                        Some(SignalBody::ConnectResponse(r)) if r.session_id == session_id => {
                            return Ok(r);
                        }
                        Some(SignalBody::CandidateTrickle(t)) if t.session_id == session_id => {
                            let _ = remote_trickle_tx.try_send(TrickleUpdate::from_proto(t));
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

        // Reconcile local policy with Hub's live grant (`assist_only = true` blocks Aliyun
        // paid UDP/MASQUE media relay, while still permitting zero-Aliyun CF-WS edge relay
        // when Hub explicitly issued `relay_tls_addr` so double-symmetric NAT peers stay reachable).
        let effective_allow_pure_relay =
            allow_pure_relay && resp.relay_grant.as_ref().is_none_or(|g| !g.assist_only);
        let has_edge_free_relay = resp
            .relay_grant
            .as_ref()
            .is_some_and(|g| !g.relay_tls_addr.trim().is_empty());
        if opts.force_relay && !effective_allow_pure_relay && !has_edge_free_relay {
            *no_retry_on_err = true;
            return Err(anyhow!("中转服务维护中，暂不可用"));
        }
        if !effective_allow_pure_relay || has_edge_free_relay {
            mux_handle.set_ws_relay(None);
        }

        // Pump incoming WS relay datagrams and live CandidateTrickle updates in background.
        let ws_mux = mux_handle.clone();
        let ws_sid = session_id.clone();
        let seen_remote_direct = Arc::new(Mutex::new(Vec::<SocketAddr>::new()));
        let (cand_tx, cand_rx) = tokio::sync::watch::channel(0u64);
        let generation = Arc::new(AtomicU64::new(0));
        let ws_generation = generation.clone();
        let ws_seen_direct = seen_remote_direct.clone();
        let ws_cand_tx = cand_tx.clone();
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
                                let received_on = ws_generation.load(Ordering::Acquire);
                                let upd = TrickleUpdate::from_proto(t);
                                let mut added_direct = false;
                                if let Ok(mut guard) = ws_seen_direct.lock() {
                                    if received_on != ws_generation.load(Ordering::Acquire) { continue; }
                                    for c in &upd.candidates {
                                        if c.kind_enum().is_free_direct_or_p2p() {
                                            if let Ok(sa) = c.addr.parse::<SocketAddr>() {
                                                if !guard.contains(&sa) {
                                                    guard.push(sa);
                                                    added_direct = true;
                                                }
                                            }
                                        }
                                    }
                                }
                                if added_direct {
                                    ws_cand_tx.send_modify(|v| *v = v.wrapping_add(1));
                                }
                                let _ = remote_trickle_tx.try_send(upd);
                            }
                        }
                    }
                    SignalClientEvent::Disconnected => break,
                }
            }
        });

        setup_guard.track(&ws_pump.abort_handle());

        // P1: CF-First independent WS relay pre-dial (zero Aliyun data bandwidth; 900ms fast-fail -> Aliyun UDP).
        let signal_ws_backup = effective_allow_pure_relay.then(|| {
            let mut sid16 = [0u8; 16];
            sid16.copy_from_slice(session_id.as_bytes());
            WsRelayRoute {
                sig_tx: sig_tx.clone(),
                session_id_16: sid16,
                virtual_peer: RELAY_VIRTUAL_PEER_V4,
            }
        });
        let cf_relay_slot: Arc<Mutex<Option<CfRelayHandle>>> = Arc::new(Mutex::new(None));
        let cf_ws_bg_slot: Arc<Mutex<Option<CfWsBackgroundDial>>> = Arc::new(Mutex::new(None));
        let masque_relay_slot: Arc<Mutex<Option<MasqueRelayHandle>>> = Arc::new(Mutex::new(None));
        struct ViewerCfWsDropGuard {
            mux_handle: MuxHandle,
            cf_relay_slot: Arc<Mutex<Option<CfRelayHandle>>>,
            cf_ws_bg_slot: Arc<Mutex<Option<CfWsBackgroundDial>>>,
            active: bool,
        }
        impl Drop for ViewerCfWsDropGuard {
            fn drop(&mut self) {
                if self.active {
                    disarm_viewer_cf_ws(&self.mux_handle, &self.cf_relay_slot, &self.cf_ws_bg_slot);
                }
            }
        }
        let mut cf_ws_drop_guard = ViewerCfWsDropGuard {
            mux_handle: mux_handle.clone(),
            cf_relay_slot: cf_relay_slot.clone(),
            cf_ws_bg_slot: cf_ws_bg_slot.clone(),
            active: true,
        };
        let mut cf_relay_connected = false;
        let mut masque_relay_connected = false;
        let sid16: Option<[u8; 16]> = (session_id.len() == 16).then(|| {
            let mut arr = [0u8; 16];
            arr.copy_from_slice(session_id.as_bytes());
            arr
        });
        let same_lan_possible =
            qlink_net::nic::same_lan_subnet_possible(&instant_candidates, &resp.candidates);
        // Feed Hub `0x05` QAD observed public IP:port into outbound CandidateTrickle immediately
        // so even when 4G/5G carriers drop all third-party public STUNs, both peers still exchange
        // exact NAT-mapped public IP:port in 1 RTT!
        let qad_trickle_abort = if resp.relay_grant.is_some() && !opts.force_relay {
            let qad_mux = mux_handle.clone();
            let qad_sig = sig_tx.clone();
            let qad_sid = session_id.clone();
            let qad_target = opts.target_device_id.clone();
            let qad_seen = local_addrs_for_punch.clone();
            Some(
                tokio::spawn(async move {
                    let mut last_sent: Option<SocketAddr> = None;
                    for _ in 0..80 {
                        if let Some(obs) = qad_mux.relay_observed_addr() {
                            if last_sent != Some(obs) {
                                last_sent = Some(obs);
                                let addr_str = obs.to_string();
                                let is_new = qad_seen.lock().ok().is_some_and(|mut g| {
                                    if g.contains(&addr_str) {
                                        false
                                    } else {
                                        g.push(addr_str.clone());
                                        true
                                    }
                                });
                                if is_new {
                                    let kind = match obs {
                                        SocketAddr::V4(_) => {
                                            qlink_proto::signaling::CandidateKind::SrflxV4
                                        }
                                        SocketAddr::V6(_) => {
                                            qlink_proto::signaling::CandidateKind::PublicV6
                                        }
                                    };
                                    let upd = TrickleUpdate {
                                        candidates: vec![qlink_proto::signaling::Candidate::new(
                                            kind, addr_str,
                                        )],
                                        nat_hint: None,
                                        end_of_candidates: false,
                                        port_mapping: None,
                                    };
                                    let proto = upd.into_proto(qad_sid.clone(), qad_target.clone());
                                    let _ = qad_sig
                                        .send(SignalEnvelope::wrap(SignalBody::CandidateTrickle(
                                            proto,
                                        )))
                                        .await;
                                }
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
        if let Some(ref h) = qad_trickle_abort {
            setup_guard.track(h);
        }
        // CF Edge Relay Escalation Gate: NEVER prematurely connect or race CF edge relay before
        // the Two-Round × 5-Attempt (10 total) hole-punch state machine completes! Only pre-dial
        // upfront when `force_relay` is explicitly requested (or for non-CF paid MASQUE).
        if (opts.force_relay && (effective_allow_pure_relay || has_edge_free_relay))
            || (effective_allow_pure_relay && !has_edge_free_relay && !same_lan_possible)
        {
            let prepared = prepare_relay_race(
                &mux_handle,
                resp.relay_grant.as_ref(),
                sid16,
                'v',
                effective_allow_pure_relay,
                trusted_relay_grant_origin,
            )
            .await;
            if let Some(mh) = prepared.masque {
                *masque_relay_slot.lock().unwrap_or_else(|e| e.into_inner()) = Some(mh);
                masque_relay_connected = mux_handle.has_masque_relay();
            }
            if let Some(cf) = prepared.cf_ws {
                *cf_relay_slot.lock().unwrap_or_else(|e| e.into_inner()) = Some(cf);
                cf_relay_connected = mux_handle.has_ws_relay();
            }
            if let Some(bg) = prepared.cf_ws_bg {
                cf_relay_connected =
                    cf_relay_connected || bg.is_connected() || mux_handle.has_ws_relay();
                *cf_ws_bg_slot.lock().unwrap_or_else(|e| e.into_inner()) = Some(bg);
            }
        }

        // Dual-mode fast-connect vs Two-Round × 5-Attempt (10 total) P2P hole-punch schedule:
        // When `has_edge_free_relay` is granted (CF edge relay available), run the full Two-Round
        // budget (~3.0s = 1.2s Round 1 + 1.8s Round 2) BEFORE escalating to CF Workers WS.
        let safe_mode_plan1 = stability_guard().is_safe_mode(&opts.target_device_id);
        let has_full_udp_relay = effective_allow_pure_relay
            && resp
                .relay_grant
                .as_ref()
                .is_some_and(|g| !g.assist_only && !g.relay_udp_addr.trim().is_empty());
        let has_assist_udp_bootstrap = should_arm_assist_udp_bootstrap(
            effective_allow_pure_relay,
            has_edge_free_relay,
            opts.force_relay,
            tools_only,
            relay_mode_from_env().allows_udp_legacy(),
            resp.relay_grant
                .as_ref()
                .is_some_and(|g| !g.relay_udp_addr.trim().is_empty() && g.session_token.len() == 16),
        );
        let cur_nat = NatType::from_hint(local_nat_hint.load(Ordering::Relaxed));
        let no_v6_sym = cur_nat.is_symmetric() && !qlink_net::nic::local_has_public_v6();
        let on_hotspot = qlink_net::nic::local_on_phone_hotspot();
        let effective_grace = compute_viewer_effective_grace(
            opts.p2p_grace,
            opts.force_relay,
            effective_allow_pure_relay,
            has_edge_free_relay,
            cf_relay_connected || masque_relay_connected,
            safe_mode_plan1,
            no_v6_sym,
            on_hotspot,
            has_full_udp_relay,
            has_assist_udp_bootstrap,
            cellular,
        );
        // For `tools_only` without pure relay or edge relay, keep 0x05 QAD punching active
        // (`!effective_allow_pure_relay`) while preventing 0x03 UDP bootstrap from arming.
        let race_punch_assist =
            punch_assist && !(tools_only && !effective_allow_pure_relay && !has_edge_free_relay);
        let signaling_ms = connect_started.elapsed().as_millis().min(u32::MAX as u128) as u32;
        let race_started = Instant::now();
        emit_stage(if opts.force_relay {
            "建立加密中转..."
        } else {
            "P2P 直连打洞中..."
        });
        let race_res = race_free_first_with_trickle(
            &mux_handle,
            &mut channels.probe_rx,
            probe_key,
            &resp.candidates,
            Some(remote_trickle_rx),
            Some(seen_remote_direct.clone()),
            // Pass `resp.relay_grant` during race ONLY for connection-time 17B `0x05` QAD & punch assist;
            // once P2P wins, relay registration is released immediately unless `persistent_bgp_assist` is ON.
            resp.relay_grant.as_ref(),
            opts.force_relay,
            race_punch_assist,
            effective_allow_pure_relay,
            effective_grace,
            local_nat_hint.clone(),
        )
        .await;
        let mut won = match race_res {
            Ok(w) => w,
            Err(race_err)
                if should_escalate_to_cf_edge_relay(true, has_edge_free_relay, opts.force_relay) =>
            {
                emit_stage("建立边缘加速中转...");
                tracing::info!(
                    error = %race_err,
                    "All 10 direct/assist hole-punch attempts failed; escalating to CF Workers E2EE WS edge relay"
                );
                let cf_dial_res = if let (Some(grant), Some(s16)) =
                    (resp.relay_grant.as_ref(), sid16)
                {
                    match connect_cf_ws_relay(
                        &grant.relay_tls_addr,
                        'v',
                        Duration::from_millis(2500),
                        mux_handle.ws_inbound_sender(),
                        Some(mux_handle.clone()),
                    )
                    .await
                    {
                        Ok(cf_handle) => {
                            mux_handle.set_relay_route(None);
                            mux_handle.set_ws_relay(Some(WsRelayRoute {
                                sig_tx: cf_handle.sender.clone(),
                                session_id_16: s16,
                                virtual_peer: RELAY_VIRTUAL_PEER_V4,
                            }));
                            *cf_relay_slot.lock().unwrap_or_else(|e| e.into_inner()) =
                                Some(cf_handle);
                            cf_relay_connected = true;
                            Ok(WonPath {
                                route: RouteKind::RelayBackup,
                                peer_addr: RELAY_VIRTUAL_PEER_V4,
                                rtt_ms: 0.0,
                                hotspot_link: on_hotspot,
                            })
                        }
                        Err(cf_err) => {
                            tracing::warn!(
                                error = %cf_err,
                                allow_pure_relay = effective_allow_pure_relay,
                                "CF Workers edge WS relay escalation dial failed"
                            );
                            if effective_allow_pure_relay && !grant.assist_only {
                                let relay_mode_fb = relay_mode_from_env();
                                let mut armed_udp = false;
                                if relay_mode_fb.allows_udp_legacy() {
                                    if let (Some(server_addr), Ok(token)) = (
                                        qlink_net::connector::resolve_relay_addr(
                                            &grant.relay_udp_addr,
                                        )
                                        .await,
                                        <[u8; 16]>::try_from(grant.session_token.as_slice()),
                                    ) {
                                        mux_handle.set_ws_relay(signal_ws_backup.clone());
                                        mux_handle.set_relay_route(Some(RelayRoute {
                                            server_addr,
                                            session_token: token,
                                            virtual_peer: RELAY_VIRTUAL_PEER_V4,
                                        }));
                                        for _ in 0..3 {
                                            let _ = mux_handle
                                                .register_with_relay(server_addr, token)
                                                .await;
                                            tokio::time::sleep(Duration::from_millis(20)).await;
                                        }
                                        armed_udp = true;
                                        tracing::warn!(
                                            relay = %server_addr,
                                            "CF edge WS dial failed with allow_pure_relay=true; downgrading to Aliyun UDP relay"
                                        );
                                    }
                                }
                                if armed_udp {
                                    Ok(WonPath {
                                        route: RouteKind::RelayBackup,
                                        peer_addr: RELAY_VIRTUAL_PEER_V4,
                                        rtt_ms: 0.0,
                                        hotspot_link: on_hotspot,
                                    })
                                } else if let Some(ws_bk) = signal_ws_backup.clone() {
                                    mux_handle.set_relay_route(None);
                                    mux_handle.set_ws_relay(Some(ws_bk));
                                    Ok(WonPath {
                                        route: RouteKind::RelayBackup,
                                        peer_addr: RELAY_VIRTUAL_PEER_V4,
                                        rtt_ms: 0.0,
                                        hotspot_link: on_hotspot,
                                    })
                                } else {
                                    Err(race_err)
                                }
                            } else {
                                Err(race_err)
                            }
                        }
                    }
                } else {
                    Err(race_err)
                };
                cf_dial_res?
            }
            Err(e) => return Err(e),
        };
        let race_ms = race_started.elapsed().as_millis().min(u32::MAX as u128) as u32;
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
        // Only the original signaling response is reusable on a new interface.
        let initial_direct = remote_direct_candidates.clone();
        let host_cand_book = Arc::new(Mutex::new(HostCandidateBook::from_initial(&initial_direct)));
        merge_trickled(&mut remote_direct_candidates, &seen_remote_direct);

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
                        if let Some((0x01, nonce)) = verify_probe(&pkt.data, &probe_key) {
                            if is_mtu_safe_probe(&pkt.data) {
                                let pong = build_padded_probe(0x02, nonce, &probe_key);
                                let _ = mux_bg.send_raw(&pong, pkt.from).await;
                            } else {
                                let pong = build_probe(0x02, nonce, &probe_key);
                                let _ = mux_bg.send_raw(&pong, pkt.from).await;
                            }
                        }
                    }
                }
            }
            probe_rx_bg
        });

        setup_guard.track(&ping_responder.abort_handle());

        let relay_mode_live = relay_mode_from_env();
        let cf_ws_bg_pending = cf_ws_bg_slot
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .as_ref()
            .is_some_and(|bg| bg.is_pending_or_connected());
        let cf_ws_bg_connected = cf_ws_bg_slot
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .as_ref()
            .is_some_and(|bg| bg.is_connected());
        let has_relay_backup = effective_allow_pure_relay
            && (resp
                .relay_grant
                .as_ref()
                .is_some_and(|g| !g.session_token.is_empty())
                || mux_handle.has_ws_relay()
                || cf_ws_bg_pending
                || mux_handle.has_masque_relay());
        let masque_active_now = won.route == RouteKind::RelayBackup && mux_handle.has_masque_relay();
        let cf_ws_active_now = won.route == RouteKind::RelayBackup
            && !masque_active_now
            && (cf_relay_connected
                || cf_ws_bg_connected
                || cf_ws_bg_pending
                || mux_handle.has_ws_relay())
            && mux_handle.relay_route().is_none();
        let udp_relay_has_ws_backup = won.route == RouteKind::RelayBackup
            && mux_handle.relay_route().is_some()
            && (mux_handle.has_ws_relay() || cf_ws_bg_pending);
        let has_aliyun_udp_backup = effective_allow_pure_relay
            && relay_mode_live.allows_udp_legacy()
            && resp
                .relay_grant
                .as_ref()
                .is_some_and(|g| !g.assist_only && !g.relay_udp_addr.trim().is_empty() && !g.session_token.is_empty());
        let masque_has_fallback = masque_active_now
            && (has_aliyun_udp_backup
                || cf_relay_connected
                || cf_ws_bg_pending
                || mux_handle.has_ws_relay()
                || signal_ws_backup.is_some());
        let first_timeout = if won.route != RouteKind::RelayBackup {
            // Bounded direct QUIC budget (never 8.0s single-path stall!): RFC 8305 Happy Eyeballs
            // launches the best cross-family / cross-NIC backup in parallel at t=350ms.
            if has_relay_backup || has_edge_free_relay {
                Duration::from_millis(2000)
            } else {
                Duration::from_millis(2500)
            }
        } else if masque_active_now && masque_has_fallback {
            // Fast 2.5s MASQUE inner QUIC handshake timeout so 0x03 UDP / WS fallback engages cleanly!
            Duration::from_millis(2500)
        } else if cf_ws_active_now && has_aliyun_udp_backup {
            // Fast 1.8s CF WS QUIC timeout so Aliyun UDP fallback engages immediately if CF stalls!
            Duration::from_millis(1800)
        } else if udp_relay_has_ws_backup {
            Duration::from_millis(3200)
        } else {
            Duration::from_secs(6)
        };

        emit_stage("建立加密通道...");
        let is_wireless_hotspot = won.hotspot_link
            && !(won.route == RouteKind::LanDirect && won.rtt_ms > 0.0 && won.rtt_ms < 4.0);
        let ack_profile = infer_ack_path_profile(
            won.route == RouteKind::LanDirect,
            won.route == RouteKind::RelayBackup,
            is_wireless_hotspot,
            qlink_net::nic::is_primary_interface_wireless_or_cellular(),
        );
        let cc_bridge = Arc::new(qlink_net::congestion_cc::MediaCcBridge::new());
        let client_cfg = if tools_only {
            // M3: Isolated LEDBAT++ bulk congestion domain (`qlink-bulk/2`, fallback `qlink-file/1`)
            identity.quic_bulk_client_config_with_mtu_and_cc(
                Some(host_pubkey),
                1200,
                Some(cc_bridge.clone()),
            )?
        } else {
            identity.quic_client_config_for_path_with_cc(
                Some(host_pubkey),
                won.route == RouteKind::LanDirect,
                won.peer_addr.is_ipv6(),
                is_wireless_hotspot,
                ack_profile,
                Some(cc_bridge.clone()),
            )?
        };
        let connect_addr = normalize_target(mux_handle.local_addr(), won.peer_addr);
        let first_try = if won.route != RouteKind::RelayBackup && !opts.force_relay {
            // RFC 8305 Happy Eyeballs parallel QUIC handshake: launch winning candidate at t=0ms;
            // if not connected within 350ms, launch the best cross-family / cross-NIC backup in
            // parallel so LAN connects complete in <1.2s even when `allow_pure_relay == false`.
            const HAPPY_EYEBALLS_DELAY: Duration = Duration::from_millis(350);
            let deadline = tokio::time::Instant::now() + first_timeout;
            let primary_connecting =
                endpoint.connect_with(client_cfg.clone(), connect_addr, "qlink.local")?;
            tokio::pin!(primary_connecting);
            let mut primary_done = false;
            let mut primary_err: Option<anyhow::Error> = None;

            let early_win = tokio::select! {
                res = &mut primary_connecting => {
                    primary_done = true;
                    match res {
                        Ok(c) => Some(c),
                        Err(e) => {
                            primary_err = Some(anyhow!("QUIC handshake failed: {e}"));
                            None
                        }
                    }
                }
                _ = tokio::time::sleep(HAPPY_EYEBALLS_DELAY) => None,
            };

            if let Some(c) = early_win {
                Ok(c)
            } else {
                merge_trickled(&mut remote_direct_candidates, &seen_remote_direct);
                let local = local_addrs_for_punch
                    .lock()
                    .map(|g| g.clone())
                    .unwrap_or_default();
                let allow_lan = same_lan_possible
                    || same_lan_addrs_possible(&local, &remote_direct_candidates);
                let filtered = order_and_filter_direct_candidates(
                    &remote_direct_candidates,
                    allow_lan,
                    is_loopback_hub,
                );
                let backup_peer = select_happy_eyeballs_backup(won.peer_addr, &filtered);
                if let Some(alt) = backup_peer {
                    tracing::info!(
                        primary_peer = %won.peer_addr,
                        backup_peer = %alt,
                        primary_done,
                        "Happy Eyeballs: launching parallel cross-family/cross-NIC QUIC backup at 350ms"
                    );
                    let alt_target = normalize_target(mux_handle.local_addr(), alt);
                    match endpoint.connect_with(client_cfg.clone(), alt_target, "qlink.local") {
                        Ok(backup_connecting) => {
                            tokio::pin!(backup_connecting);
                            let mut backup_done = false;
                            let mut backup_err: Option<anyhow::Error> = None;
                            loop {
                                if primary_done && backup_done {
                                    break Err(primary_err
                                        .or(backup_err)
                                        .unwrap_or_else(|| anyhow!("QUIC handshake failed")));
                                }
                                tokio::select! {
                                    _ = tokio::time::sleep_until(deadline) => {
                                        break Err(primary_err
                                            .or(backup_err)
                                            .unwrap_or_else(|| anyhow!("QUIC handshake timed out")));
                                    }
                                    res = &mut primary_connecting, if !primary_done => {
                                        primary_done = true;
                                        match res {
                                            Ok(c) => break Ok(c),
                                            Err(e) => primary_err = Some(anyhow!("QUIC handshake failed: {e}")),
                                        }
                                    }
                                    res = &mut backup_connecting, if !backup_done => {
                                        backup_done = true;
                                        match res {
                                            Ok(c) => {
                                                won.peer_addr = alt;
                                                won.route = route_for_direct_addr(alt);
                                                tracing::info!(
                                                    peer = %alt,
                                                    route = won.route.label(),
                                                    "Happy Eyeballs parallel QUIC backup won!"
                                                );
                                                break Ok(c);
                                            }
                                            Err(e) => backup_err = Some(anyhow!("Backup QUIC handshake failed: {e}")),
                                        }
                                    }
                                }
                            }
                        }
                        Err(e) if primary_done => {
                            Err(primary_err.unwrap_or_else(|| anyhow!("Backup QUIC connect error: {e}")))
                        }
                        Err(_) => {
                            match tokio::time::timeout_at(deadline, &mut primary_connecting).await {
                                Ok(Ok(c)) => Ok(c),
                                Ok(Err(e)) => Err(anyhow!("QUIC handshake failed: {e}")),
                                Err(_) => Err(anyhow!("QUIC handshake timed out")),
                            }
                        }
                    }
                } else if primary_done {
                    Err(primary_err.unwrap_or_else(|| anyhow!("QUIC handshake failed")))
                } else {
                    match tokio::time::timeout_at(deadline, &mut primary_connecting).await {
                        Ok(Ok(c)) => Ok(c),
                        Ok(Err(e)) => Err(anyhow!("QUIC handshake failed: {e}")),
                        Err(_) => Err(anyhow!("QUIC handshake timed out")),
                    }
                }
            }
        } else {
            let connecting = endpoint.connect_with(client_cfg.clone(), connect_addr, "qlink.local")?;
            tokio::time::timeout(first_timeout, connecting)
                .await
                .map_err(|_| anyhow!("QUIC handshake timed out"))?
                .map_err(|e| anyhow!("QUIC handshake failed: {e}"))
        };

        let mut cf_fallback_to_aliyun = false;
        let conn = match first_try {
            Ok(c) => {
                if won.route != RouteKind::RelayBackup {
                    disarm_viewer_cf_ws(&mux_handle, &cf_relay_slot, &cf_ws_bg_slot);
                    mux_handle.set_masque_relay(None);
                    *masque_relay_slot.lock().unwrap_or_else(|e| e.into_inner()) = None;
                } else if masque_active_now {
                    disarm_viewer_cf_ws(&mux_handle, &cf_relay_slot, &cf_ws_bg_slot);
                } else if mux_handle.relay_route().is_some() {
                    disarm_viewer_cf_ws(&mux_handle, &cf_relay_slot, &cf_ws_bg_slot);
                    mux_handle.set_masque_relay(None);
                    *masque_relay_slot.lock().unwrap_or_else(|e| e.into_inner()) = None;
                }
                c
            }
            Err(masque_err) if masque_active_now && masque_has_fallback => {
                tracing::warn!(
                    error = %masque_err,
                    "MASQUE Relay inner QUIC handshake stalled; clearing masque_relay and falling back to 0x03 UDP / WS Relay"
                );
                mux_handle.set_masque_relay(None);
                *masque_relay_slot.lock().unwrap_or_else(|e| e.into_inner()) = None;
                let _ = mux_handle.refresh_transmit_segments();
                if !mux_handle.has_ws_relay() {
                    wait_cf_ws_bg_if_pending(
                        &mux_handle,
                        &cf_ws_bg_slot,
                        Duration::from_millis(450),
                    )
                    .await;
                    if !mux_handle.has_ws_relay() {
                        mux_handle.set_ws_relay(signal_ws_backup.clone());
                    }
                }
                let mut armed_udp = false;
                if has_aliyun_udp_backup {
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
                }
                let relay_addr = normalize_target(mux_handle.local_addr(), RELAY_VIRTUAL_PEER_V4);
                if armed_udp {
                    let udp_timeout = if mux_handle.has_ws_relay()
                        || cf_ws_bg_slot
                            .lock()
                            .unwrap_or_else(|e| e.into_inner())
                            .as_ref()
                            .is_some_and(|bg| bg.is_pending_or_connected())
                    {
                        Duration::from_millis(3200)
                    } else {
                        Duration::from_secs(6)
                    };
                    let udp_try = async {
                        let connecting =
                            endpoint.connect_with(client_cfg.clone(), relay_addr, "qlink.local")?;
                        tokio::time::timeout(udp_timeout, connecting)
                            .await
                            .map_err(|_| anyhow!("Aliyun UDP relay fallback after MASQUE timed out"))?
                            .map_err(|e| anyhow!("Aliyun UDP relay fallback after MASQUE failed: {e}"))
                    }
                    .await;
                    match udp_try {
                        Ok(c) => {
                            disarm_viewer_cf_ws(&mux_handle, &cf_relay_slot, &cf_ws_bg_slot);
                            c
                        }
                        Err(udp_err) => {
                            wait_cf_ws_bg_if_pending(
                                &mux_handle,
                                &cf_ws_bg_slot,
                                Duration::from_millis(450),
                            )
                            .await;
                            if mux_handle.has_ws_relay() {
                                tracing::warn!(
                                    error = %udp_err,
                                    "0x03 UDP relay fallback after MASQUE stalled; escalating to WebSocket Relay"
                                );
                                mux_handle.set_relay_route(None);
                                let connecting =
                                    endpoint.connect_with(client_cfg, relay_addr, "qlink.local")?;
                                tokio::time::timeout(Duration::from_secs(6), connecting)
                                    .await
                                    .map_err(|_| {
                                        anyhow!("QUIC WebSocket relay fallback after MASQUE timed out")
                                    })??
                            } else {
                                ws_pump.abort();
                                ping_responder.abort();
                                return Err(udp_err);
                            }
                        }
                    }
                } else {
                    wait_cf_ws_bg_if_pending(
                        &mux_handle,
                        &cf_ws_bg_slot,
                        Duration::from_millis(450),
                    )
                    .await;
                    if mux_handle.has_ws_relay() {
                        mux_handle.set_relay_route(None);
                        let connecting =
                            endpoint.connect_with(client_cfg, relay_addr, "qlink.local")?;
                        tokio::time::timeout(Duration::from_secs(6), connecting)
                            .await
                            .map_err(|_| {
                                anyhow!("QUIC WebSocket relay fallback after MASQUE timed out")
                            })??
                    } else {
                        ws_pump.abort();
                        ping_responder.abort();
                        return Err(masque_err);
                    }
                }
            }
            Err(cf_err) if cf_ws_active_now && has_aliyun_udp_backup => {
                cf_fallback_to_aliyun = true;
                tracing::warn!(
                    error = %cf_err,
                    "CF WS Relay QUIC handshake stalled; failing over to Aliyun UDP Relay"
                );
                if let Some(bg) = cf_ws_bg_slot
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .take()
                {
                    bg.disarm(Some(&mux_handle));
                }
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
                            disarm_viewer_cf_ws(&mux_handle, &cf_relay_slot, &cf_ws_bg_slot);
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
                wait_cf_ws_bg_if_pending(&mux_handle, &cf_ws_bg_slot, Duration::from_millis(450)).await;
                if !mux_handle.has_ws_relay() {
                    mux_handle.set_ws_relay(signal_ws_backup.clone());
                }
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
                won.route = RouteKind::RelayBackup;
                won.peer_addr = RELAY_VIRTUAL_PEER_V4;
                let relay_addr = normalize_target(mux_handle.local_addr(), RELAY_VIRTUAL_PEER_V4);
                // If LAN fast-connect skipped relay pre-dial earlier, run the 500ms MASQUE + CF-WS
                // race right now before falling back to 0x03 UDP / WS!
                if !mux_handle.has_masque_relay()
                    && cf_relay_slot
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .is_none()
                    && !cf_ws_bg_slot
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .as_ref()
                        .is_some_and(|bg| bg.is_pending_or_connected())
                {
                    let prepared = prepare_relay_race(
                        &mux_handle,
                        resp.relay_grant.as_ref(),
                        sid16,
                        'v',
                        effective_allow_pure_relay,
                        trusted_relay_grant_origin,
                    )
                    .await;
                    if let Some(mh) = prepared.masque {
                        *masque_relay_slot.lock().unwrap_or_else(|e| e.into_inner()) = Some(mh);
                    }
                    if let Some(cf) = prepared.cf_ws {
                        *cf_relay_slot.lock().unwrap_or_else(|e| e.into_inner()) = Some(cf);
                        cf_relay_connected = mux_handle.has_ws_relay();
                    }
                    if let Some(bg) = prepared.cf_ws_bg {
                        cf_relay_connected =
                            cf_relay_connected || bg.is_connected() || mux_handle.has_ws_relay();
                        *cf_ws_bg_slot.lock().unwrap_or_else(|e| e.into_inner()) = Some(bg);
                    }
                }
                let masque_fallback_conn = if relay_mode_live.allows_masque()
                    && mux_handle.has_masque_relay()
                {
                    mux_handle.set_relay_route(None);
                    let m_try = async {
                        let connecting =
                            endpoint.connect_with(client_cfg.clone(), relay_addr, "qlink.local")?;
                        tokio::time::timeout(Duration::from_millis(2500), connecting)
                            .await
                            .map_err(|_| anyhow!("MASQUE fallback handshake timed out"))?
                            .map_err(|e| anyhow!("MASQUE fallback handshake failed: {e}"))
                    }
                    .await;
                    match m_try {
                        Ok(c) => {
                            disarm_viewer_cf_ws(&mux_handle, &cf_relay_slot, &cf_ws_bg_slot);
                            Some(c)
                        }
                        Err(m_err) => {
                            tracing::warn!(
                                error = %m_err,
                                "MASQUE fallback stalled; clearing masque_relay and trying 0x03 UDP / WS Relay"
                            );
                            mux_handle.set_masque_relay(None);
                            *masque_relay_slot.lock().unwrap_or_else(|e| e.into_inner()) = None;
                            let _ = mux_handle.refresh_transmit_segments();
                            None
                        }
                    }
                } else {
                    None
                };
                if let Some(c) = masque_fallback_conn {
                    c
                } else {
                    let mut armed_udp = false;
                    if !relay_mode_live.is_ws_only() {
                        if let Some(ref grant) = resp.relay_grant {
                            if let (Some(server_addr), Ok(token)) = (
                                qlink_net::connector::resolve_relay_addr(&grant.relay_udp_addr)
                                    .await,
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
                    }
                    if !armed_udp {
                        mux_handle.set_relay_route(None);
                    }
                    let udp_ws_avail = mux_handle.has_ws_relay()
                        || cf_ws_bg_slot
                            .lock()
                            .unwrap_or_else(|e| e.into_inner())
                            .as_ref()
                            .is_some_and(|bg| bg.is_pending_or_connected());
                    let udp_timeout = if armed_udp && udp_ws_avail {
                        Duration::from_millis(3200)
                    } else {
                        Duration::from_secs(7)
                    };
                    if armed_udp {
                        let udp_try = async {
                            let connecting = endpoint.connect_with(
                                client_cfg.clone(),
                                relay_addr,
                                "qlink.local",
                            )?;
                            tokio::time::timeout(udp_timeout, connecting)
                                .await
                                .map_err(|_| anyhow!("QUIC relay fallback handshake timed out"))?
                                .map_err(|e| anyhow!("QUIC relay fallback handshake failed: {e}"))
                        }
                        .await;
                        match udp_try {
                            Ok(c) => {
                                disarm_viewer_cf_ws(&mux_handle, &cf_relay_slot, &cf_ws_bg_slot);
                                c
                            }
                            Err(udp_err) => {
                                wait_cf_ws_bg_if_pending(
                                    &mux_handle,
                                    &cf_ws_bg_slot,
                                    Duration::from_millis(450),
                                )
                                .await;
                                if mux_handle.has_ws_relay() {
                                    tracing::warn!(
                                        error = %udp_err,
                                        "UDP Relay fallback stalled; escalating to Tier 3B WebSocket Relay"
                                    );
                                    mux_handle.set_relay_route(None);
                                    let connecting = endpoint
                                        .connect_with(client_cfg, relay_addr, "qlink.local")?;
                                    tokio::time::timeout(Duration::from_secs(6), connecting)
                                        .await
                                        .map_err(|_| {
                                            anyhow!(
                                                "QUIC WebSocket relay fallback handshake timed out"
                                            )
                                        })??
                                } else {
                                    ws_pump.abort();
                                    ping_responder.abort();
                                    return Err(udp_err);
                                }
                            }
                        }
                    } else {
                        wait_cf_ws_bg_if_pending(
                            &mux_handle,
                            &cf_ws_bg_slot,
                            Duration::from_millis(450),
                        )
                        .await;
                        if mux_handle.has_ws_relay() {
                            let connecting =
                                endpoint.connect_with(client_cfg, relay_addr, "qlink.local")?;
                            tokio::time::timeout(Duration::from_secs(6), connecting)
                                .await
                                .map_err(|_| {
                                    anyhow!("QUIC WebSocket relay fallback handshake timed out")
                                })??
                        } else {
                            ws_pump.abort();
                            ping_responder.abort();
                            return Err(direct_err);
                        }
                    }
                }
            }
            Err(direct_err) if won.route != RouteKind::RelayBackup && !effective_allow_pure_relay => {
                // If Hub granted zero-Aliyun CF Workers edge relay (`has_edge_free_relay`),
                // escalate cleanly to CF WS when direct QUIC fails after Happy Eyeballs!
                let mut edge_rescued = None;
                if has_edge_free_relay && !opts.force_relay {
                    if let (Some(grant), Some(s16)) = (resp.relay_grant.as_ref(), sid16) {
                        tracing::warn!(
                            route = won.route.label(),
                            peer = %won.peer_addr,
                            error = %direct_err,
                            "Direct QUIC failed after Happy Eyeballs; escalating to CF Workers E2EE WS edge relay"
                        );
                        if !mux_handle.has_ws_relay() {
                            if let Ok(cf_handle) = connect_cf_ws_relay(
                                &grant.relay_tls_addr,
                                'v',
                                Duration::from_millis(2500),
                                mux_handle.ws_inbound_sender(),
                                Some(mux_handle.clone()),
                            )
                            .await
                            {
                                mux_handle.set_relay_route(None);
                                mux_handle.set_ws_relay(Some(WsRelayRoute {
                                    sig_tx: cf_handle.sender.clone(),
                                    session_id_16: s16,
                                    virtual_peer: RELAY_VIRTUAL_PEER_V4,
                                }));
                                *cf_relay_slot.lock().unwrap_or_else(|e| e.into_inner()) =
                                    Some(cf_handle);
                                cf_relay_connected = true;
                            }
                        }
                        if mux_handle.has_ws_relay() {
                            let relay_addr =
                                normalize_target(mux_handle.local_addr(), RELAY_VIRTUAL_PEER_V4);
                            if let Ok(connecting) = endpoint.connect_with(
                                client_cfg.clone(),
                                relay_addr,
                                "qlink.local",
                            ) {
                                if let Ok(Ok(c)) =
                                    tokio::time::timeout(Duration::from_secs(5), connecting).await
                                {
                                    won.route = RouteKind::RelayBackup;
                                    won.peer_addr = RELAY_VIRTUAL_PEER_V4;
                                    edge_rescued = Some(c);
                                }
                            }
                        }
                    }
                }
                if let Some(c) = edge_rescued {
                    c
                } else {
                let bootstrap_enabled = std::env::var("QLINK_ASSIST_BOOTSTRAP_SECS")
                    .ok()
                    .and_then(|v| v.trim().parse::<u64>().ok())
                    .map(|s| s > 0)
                    .unwrap_or(true);
                let mut bootstrapped = None;
                if bootstrap_enabled
                    && !has_edge_free_relay
                    && !opts.force_relay
                    && !tools_only
                    && relay_mode_live.allows_udp_legacy()
                {
                    if let Some(ref grant) = resp.relay_grant {
                        if let (Some(server_addr), Ok(token)) = (
                            qlink_net::connector::resolve_relay_addr(&grant.relay_udp_addr).await,
                            <[u8; 16]>::try_from(grant.session_token.as_slice()),
                        ) {
                            tracing::warn!(
                                route = won.route.label(),
                                peer = %won.peer_addr,
                                error = %direct_err,
                                "Direct QUIC handshake stalled; falling back to minimal-traffic Punch-Assist Bootstrap"
                            );
                            mux_handle.set_relay_route(Some(RelayRoute {
                                server_addr,
                                session_token: token,
                                virtual_peer: RELAY_VIRTUAL_PEER_V4,
                            }));
                            for _ in 0..3 {
                                let _ = mux_handle.register_with_relay(server_addr, token).await;
                                tokio::time::sleep(Duration::from_millis(20)).await;
                            }
                            let relay_addr =
                                normalize_target(mux_handle.local_addr(), RELAY_VIRTUAL_PEER_V4);
                            if let Ok(connecting) = endpoint.connect_with(
                                client_cfg.clone(),
                                relay_addr,
                                "qlink.local",
                            ) {
                                if let Ok(Ok(c)) =
                                    tokio::time::timeout(Duration::from_millis(3500), connecting)
                                        .await
                                {
                                    won.route = RouteKind::RelayBackup;
                                    won.peer_addr = RELAY_VIRTUAL_PEER_V4;
                                    bootstrapped = Some(c);
                                }
                            }
                        }
                    }
                }
                if let Some(c) = bootstrapped {
                    c
                } else {
                    mux_handle.set_relay_route(None);
                    ws_pump.abort();
                    ping_responder.abort();
                    tracing::warn!(
                        route = won.route.label(),
                        peer = %won.peer_addr,
                        error = %direct_err,
                        "Direct QUIC handshake failed while pure relay is in maintenance"
                    );
                    return Err(anyhow!("直连建立失败，请检查双方网络后重试"));
                }
                }
            }
            Err(e) => {
                ws_pump.abort();
                ping_responder.abort();
                return Err(e);
            }
        };

        setup_guard.conn = Some(conn.clone());
        let quic_ms = quic_started.elapsed().as_millis().min(u32::MAX as u128) as u32;
        let effective_qlog_profile = if won.route == RouteKind::RelayBackup {
            AckPathProfile::HalfDuplexWirelessOrCellular
        } else {
            ack_profile
        };
        let qlog_handle = spawn_qlog_sampler(
            &conn,
            if tools_only { "viewer-bulk" } else { "viewer" },
            &session_id,
            effective_qlog_profile,
        );
        // A successful bootstrap handshake is not a successful direct connection.
        // Keep trickle alive for the bounded discovery tail, including UDP bootstrap.
        let keep_ws = won.route == RouteKind::RelayBackup && mux_handle.has_ws_relay();
        let discover = won.route == RouteKind::RelayBackup && !opts.force_relay;
        let ws_pump_handle = (keep_ws || discover).then(|| ws_pump.abort_handle());
        if !keep_ws {
            drop(signal_ws_backup);
        }
        let stop_discovery = move || {
            if let Some(h) = local_trickle_abort {
                h.abort();
            }
            if let Some(h) = qad_trickle_abort {
                h.abort();
            }
            if !keep_ws {
                ws_pump.abort();
            }
            drop(sig_tx);
        };
        let discovery_end = Instant::now() + crate::DISCOVERY_TAIL;
        crate::finish_discovery(discover, stop_discovery);

        // Reclaim `probe_rx` from the handshake late-PING responder for Phase 2.2 Relay -> P2P promotion.
        let _ = stop_ping_tx.send(());
        let reclaimed_probe_rx = ping_responder.await.ok();
        let probe_rx_slot = Arc::new(tokio::sync::Mutex::new(reclaimed_probe_rx));

        // Phase 2.2 + P4: Arm Logical Peer Alias table on MuxHandle so Relay -> P2P hot promotion,
        // >400ms unilateral Relay Token blackhole self-rescue, and `0x06` BGP Assist operate seamlessly.
        let resolved_grant_relay = match mux_handle.relay_route() {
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
        };
        let allow_edge_relay_session =
            effective_allow_pure_relay || (has_edge_free_relay && cf_relay_connected);
        let assist_bootstrap_only = won.route == RouteKind::RelayBackup && !allow_edge_relay_session;
        let need_aliyun_udp_reg =
            effective_allow_pure_relay || persistent_bgp_assist || (won.route == RouteKind::RelayBackup && !cf_relay_connected);
        let armed_relay = if effective_allow_pure_relay {
            resolved_grant_relay.clone()
        } else if persistent_bgp_assist {
            // User explicitly opted into "中转辅助优化": keep `relay` populated for `0x06` BGP Assist only.
            if resolved_grant_relay.is_some() {
                mux_handle.set_relay_route(resolved_grant_relay.clone());
            }
            None
        } else {
            // Pure Aliyun relay OFF and assist OFF: release Aliyun UDP relay route immediately so
            // ZERO Aliyun UDP packets or keepalives remain active (CF edge WS stays active if used).
            if won.route != RouteKind::RelayBackup || cf_relay_connected {
                mux_handle.set_relay_route(None);
            }
            None
        };
        if won.route != RouteKind::LanDirect && need_aliyun_udp_reg {
            if let Some(ref r) = resolved_grant_relay {
                let reg_mux = mux_handle.clone();
                let srv = r.server_addr;
                let tok = r.session_token;
                tokio::spawn(async move {
                    let _ = reg_mux.register_with_relay(srv, tok).await;
                });
            }
        }
        let actual_remote = unwrap_v4_mapped(conn.remote_address());
        let initial_physical = if actual_remote == RELAY_VIRTUAL_PEER_V4 {
            if mux_handle.has_masque_relay() {
                PhysicalTarget::MasqueRelay
            } else if let Some(r) = mux_handle.relay_route() {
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
        mux_handle.observe_authenticated_quic_progress(&conn.stats());

        // P4: Decoupled E2EE BGP Assist channel (`0x06`, tiny <=512kbps side-channel):
        // STRICTLY armed ONLY when the user explicitly opted into "中转辅助优化" (`persistent_bgp_assist`).
        let bgp_assist = BgpAssistChannel::from_quic_connection(
            &conn,
            &session_id,
            true,
            mux_handle.clone(),
            won.route == RouteKind::LanDirect,
            persistent_bgp_assist,
        );

        // Open Control Stream 0 (explicit QUIC priority = 0; Bi-Stream 2 Input = +10; File Transfer = -10)
        let (mut ctrl_send, mut ctrl_recv) = conn.open_bi().await?;
        let _ = ctrl_send.set_priority(0);
        let (out_tx, mut out_rx) = mpsc::channel::<ControlMessage>(256);
        let (in_tx, in_rx) = mpsc::channel::<ControlMessage>(128);
        // 6-slot keyframe-priority receiver queue: absorbs brief decode/OS scheduler jitter without
        // triggering false IDR storms, while keeping end-to-end queuing delay tightly bounded.
        let (video_tx, video_rx) = qlink_media::pipeline::frame_queue::<ReconstructedFrame>(6);
        let (audio_tx, audio_rx) = mpsc::channel::<AudioDatagram>(32);
        let latency = Arc::new(Mutex::new(SegmentedLatencyTracker::default()));

        tokio::spawn(async move {
            while let Some(msg) = out_rx.recv().await {
                if write_control(&mut ctrl_send, &msg).await.is_err() {
                    break;
                }
            }
        });

        // Pre-spawn Control Stream 0 reader BEFORE `if assist_bootstrap_only` so Viewer can
        // receive Host `SwitchPathAck` during coordinated promotion without losing or reordering
        // `AuthChallenge` / `HostStatus` or prematurely opening `STREAM_AUDIO_V2`.
        let (switch_ack_tx, mut switch_ack_rx) = mpsc::unbounded_channel::<SwitchPath>();
        let defer_audio_v2 = Arc::new(AtomicBool::new(assist_bootstrap_only));
        let saw_auth_accepted = Arc::new(AtomicBool::new(false));
        let audio_v2_opened = Arc::new(AtomicBool::new(false));
        let host_supports_relay_rollback = Arc::new(AtomicBool::new(false));
        {
            let aud_conn = conn.clone();
            let aud_tx = audio_tx.clone();
            let tools_only_audio = tools_only;
            let defer_flag = defer_audio_v2.clone();
            let auth_flag = saw_auth_accepted.clone();
            let auth_observation = observation.clone();
            let opened_flag = audio_v2_opened.clone();
            let ctrl_host_cand_book = host_cand_book.clone();
            let ctrl_seen_remote_direct = seen_remote_direct.clone();
            let ctrl_cand_tx = cand_tx.clone();
            let ctrl_host_supports_relay_rollback = host_supports_relay_rollback.clone();
            tokio::spawn(async move {
                while let Ok(Some(msg)) = read_control(&mut ctrl_recv).await {
                    if let Some(ControlPayload::SwitchPath(sw_ack)) = msg.payload {
                        let _ = switch_ack_tx.send(sw_ack);
                        continue;
                    }
                    if let Some(ControlPayload::CandidateUpdate(cu)) = msg.payload {
                        let updated = {
                            let mut book = ctrl_host_cand_book
                                .lock()
                                .unwrap_or_else(|e| e.into_inner());
                            let (changed, reset_seen) = book.apply_host_update(&cu);
                            if changed {
                                let fresh = book.snapshot();
                                let mut seen = ctrl_seen_remote_direct
                                    .lock()
                                    .unwrap_or_else(|e| e.into_inner());
                                if reset_seen {
                                    seen.clear();
                                }
                                for addr in fresh {
                                    if !seen.contains(&addr) {
                                        seen.push(addr);
                                    }
                                }
                            }
                            changed
                        };
                        if updated {
                            ctrl_cand_tx.send_modify(|v| *v = v.wrapping_add(1));
                        }
                        continue;
                    }
                    if let Some(ControlPayload::HostStatus(ref status)) = msg.payload {
                        if status.supports_relay_rollback {
                            ctrl_host_supports_relay_rollback.store(true, Ordering::Release);
                        }
                        auth_observation.auth(status.auth_accepted);
                    }
                    // Tools-only (file worker) sessions never open the audio stream, and during
                    // `assist_bootstrap_only` we defer opening `STREAM_AUDIO_V2` until `SwitchPath`
                    // confirms Direct P2P so bootstrap Hub bytes stay <= 40 KiB.
                    if !tools_only_audio
                        && matches!(
                            msg.payload,
                            Some(ControlPayload::HostStatus(ref st)) if st.auth_accepted
                        )
                    {
                        auth_flag.store(true, Ordering::Release);
                        if !defer_flag.load(Ordering::Acquire)
                            && !opened_flag.swap(true, Ordering::AcqRel)
                        {
                            spawn_audio_v2_reader(aud_conn.clone(), aud_tx.clone());
                        }
                    }
                    if in_tx.send(msg).await.is_err() {
                        break;
                    }
                }
            });
        }

        // Minimal-traffic Punch-Assist Bootstrap promotion:
        // Pure relay is OFF, so we borrowed Hub UDP 3479 strictly for <=40 KiB of QUIC control-plane
        // signaling (`PunchSync` + `SwitchPath`) with ZERO video/audio frames. Promote to Direct
        // P2P (LAN / IPv6 / IPv4 Birthday) BEFORE returning `ViewerSession`, require Host
        // `SwitchPathAck` (or `<= v2.2.7` inbound direct traffic confirmation), and only then
        // release Hub relay; if P2P still cannot converge after 2 full rounds, fail cleanly without
        // ever streaming media over the server or returning a broken ghost session!
        let mut promoted_from_assist_bootstrap = false;
        if assist_bootstrap_only {
            emit_stage(if persistent_bgp_assist {
                "借道协同加速 P2P 打洞..."
            } else {
                "P2P 协同直连穿透中..."
            });
            let mut ctrl = PathMigrationController::new(PathMigrationConfig::default());
            let mut promoted_win: Option<(SocketAddr, u64)> = None;
            for round_id in 1u64..=2 {
                // On Round 1, wait briefly (up to 150ms) if QAD / STUN is still in flight and we
                // don't yet have a routable public IPv4 before building `PunchSync.fresh_addrs` /
                // launching `EasySprayer` (prevents spraying RFC1918 `192.168.x` across WAN!).
                if round_id == 1 && !is_loopback_hub {
                    let has_local_pub_v4 = || -> bool {
                        if mux_handle.relay_observed_addr().is_some_and(|sa| {
                            matches!(
                                sa,
                                SocketAddr::V4(v4) if qlink_net::upnp::is_routable_public_v4(*v4.ip())
                            )
                        }) {
                            return true;
                        }
                        local_addrs_for_punch.lock().ok().is_some_and(|g| {
                            g.iter().any(|s| {
                                matches!(
                                    s.parse::<SocketAddr>(),
                                    Ok(SocketAddr::V4(v4)) if qlink_net::upnp::is_routable_public_v4(*v4.ip())
                                )
                            })
                        })
                    };
                    if !has_local_pub_v4() {
                        let wait_dl =
                            tokio::time::Instant::now() + Duration::from_millis(150);
                        while !has_local_pub_v4() && tokio::time::Instant::now() < wait_dl {
                            tokio::time::sleep(Duration::from_millis(15)).await;
                        }
                    }
                }
                // Keep round one immediate to solicit peer updates. Don't spend the
                // final retry on an empty address list while discovery is still live.
                let deadline = if round_id == 1 { Instant::now() } else { discovery_end };
                let (local_raw_addrs, same_lan_now, mut punch_candidates) = tokio::select! {
                    _ = conn.closed() => break,
                    snapshot = direct_candidate_snapshot(
                        &mut remote_direct_candidates,
                        &seen_remote_direct,
                        &local_addrs_for_punch,
                        same_lan_possible,
                        is_loopback_hub,
                        deadline,
                    ) => snapshot,
                };
                let fresh_addrs = filter_routable_punch_addrs(
                    &local_raw_addrs,
                    mux_handle.relay_observed_addr(),
                    same_lan_now,
                    is_loopback_hub,
                );
                let local_nat = NatType::from_hint(local_nat_hint.load(Ordering::Relaxed));
                let mut pub_v4_by_ip: std::collections::HashMap<std::net::Ipv4Addr, Vec<u16>> =
                    std::collections::HashMap::new();
                let mut lan_v4_by_ip: std::collections::HashMap<std::net::Ipv4Addr, Vec<u16>> =
                    std::collections::HashMap::new();
                for &sa in &punch_candidates {
                    if let SocketAddr::V4(v4) = sa {
                        let target_map = if qlink_net::upnp::is_routable_public_v4(*v4.ip()) {
                            &mut pub_v4_by_ip
                        } else {
                            &mut lan_v4_by_ip
                        };
                        let e = target_map.entry(*v4.ip()).or_default();
                        if !e.contains(&v4.port()) {
                            e.push(v4.port());
                        }
                    }
                }
                let chosen_v4 = pub_v4_by_ip
                    .iter()
                    .next()
                    .or_else(|| (same_lan_now || is_loopback_hub).then(|| lan_v4_by_ip.iter().next()).flatten())
                    .map(|(&ip, ports)| (ip, ports.clone()));
                let remote_stride = chosen_v4.as_ref().and_then(|(_, ports)| {
                    if ports.len() >= 2 {
                        let d = ports[1] as i32 - ports[0] as i32;
                        (d != 0 && d.abs() <= 16).then_some(d)
                    } else {
                        None
                    }
                });
                let remote_inferred_nat = if chosen_v4.as_ref().is_some_and(|(_, p)| p.len() >= 2) {
                    NatType::Symmetric {
                        stride: remote_stride,
                    }
                } else {
                    NatType::Unknown
                };
                let mut my_role = negotiate_birthday_role(local_nat, remote_inferred_nat, true);
                if my_role == BirthdayRole::None && chosen_v4.is_some() {
                    // Direct Phase-0 already failed; force asymmetric 256-socket Birthday even
                    // when STUN didn't finish (R1: mobile HardOpener <-> Host EasySprayer;
                    // R2: reverse roles so home-Symmetric <-> mobile-Cone also converges!).
                    my_role = if round_id == 1 {
                        BirthdayRole::HardOpener
                    } else {
                        BirthdayRole::EasySprayer
                    };
                }
                let round_seed = rand::random::<u64>().max(1);
                let _ = out_tx
                    .send(ControlMessage {
                        seq: 0,
                        ts_ms: now_ms(),
                        payload: Some(ControlPayload::PunchSync(PunchSync {
                            round_id,
                            allow_birthday: my_role != BirthdayRole::None,
                            fresh_addrs,
                            sender_nat_hint: local_nat.to_hint(),
                            peer_birthday_role: my_role.complement() as u32,
                            round_seed,
                        })),
                    })
                    .await;
                if round_id == 1 && punch_candidates.is_empty() {
                    // Wait briefly for trickled remote candidates when initial candidates were missing.
                    let wait_cand = tokio::time::Instant::now() + Duration::from_millis(160);
                    while tokio::time::Instant::now() < wait_cand {
                        merge_trickled(&mut remote_direct_candidates, &seen_remote_direct);
                        let same_lan_retry = same_lan_possible
                            || same_lan_addrs_possible(&local_raw_addrs, &remote_direct_candidates);
                        punch_candidates = order_and_filter_direct_candidates(
                            &remote_direct_candidates,
                            same_lan_retry,
                            is_loopback_hub,
                        );
                        if !punch_candidates.is_empty() {
                            break;
                        }
                        tokio::time::sleep(Duration::from_millis(20)).await;
                    }
                }
                let previous_target = mux_handle.alias_snapshot().map(|a| a.active);
                let mut guard = probe_rx_slot.lock().await;
                let Some(rx) = guard.as_mut() else {
                    break;
                };
                let mut promoted = run_p2p_promotion_probe_burst_ex(
                    &mux_handle,
                    rx,
                    &probe_key,
                    &punch_candidates,
                    &mut ctrl,
                    direct_reply_window(cellular, conn.rtt(), 180),
                    true,
                )
                .await;
                if promoted.is_none() && my_role != BirthdayRole::None {
                    if let Some((hard_ip, ref anchor_ports)) = chosen_v4 {
                        if let Some(_permit) = BgBirthdayPermit::try_acquire() {
                            let cfg = BgBirthdayConfig {
                                easy_spray_ports: if round_id == 1 {
                                    BG_BIRTHDAY_EASY_SPRAY_ROUND1
                                } else {
                                    BG_BIRTHDAY_EASY_SPRAY_ROUND2
                                },
                                timeout: Duration::from_millis(2800),
                                round_seed,
                                ..BgBirthdayConfig::default()
                            };
                            let bg_win = match my_role {
                                BirthdayRole::EasySprayer | BirthdayRole::DualStride => {
                                    run_bg_birthday_easy_sprayer(
                                        mux_handle.clone(),
                                        rx,
                                        probe_key,
                                        hard_ip,
                                        anchor_ports,
                                        remote_stride,
                                        cfg,
                                        None,
                                    )
                                    .await
                                }
                                BirthdayRole::HardOpener => {
                                    let targets: Vec<SocketAddr> = punch_candidates
                                        .iter()
                                        .copied()
                                        .filter(|a| a.is_ipv4())
                                        .collect();
                                    run_bg_birthday_hard_opener(
                                        mux_handle.clone(),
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
                                let ep = mux_handle.switch_alias_with_dual_send(
                                    PhysicalTarget::Direct(win.peer_addr),
                                    Duration::from_millis(120),
                                );
                                promoted = Some((win.peer_addr, ep));
                            }
                        }
                    }
                }
                if let Some((peer_addr, epoch)) = promoted {
                    let route_kind = match peer_addr {
                        SocketAddr::V4(v4) if v4.ip().is_private() || v4.ip().is_loopback() => 0,
                        SocketAddr::V6(_) => 1,
                        SocketAddr::V4(_) => 2,
                    };
                    let _ = out_tx
                        .send(ControlMessage {
                            seq: 0,
                            ts_ms: now_ms(),
                            payload: Some(ControlPayload::SwitchPath(SwitchPath {
                                epoch,
                                route_kind,
                                peer_addr: peer_addr.to_string(),
                                overlap_ms: 120,
                            })),
                        })
                        .await;
                    // Burst 3 direct PROBE_PINGs spaced 25ms apart so 1-2% 5G wireless loss on
                    // a single probe never causes a false SwitchPath failure.
                    for probe_i in 0..3u8 {
                        let mut p_nonce = [0u8; 8];
                        rand::thread_rng().fill_bytes(&mut p_nonce);
                        let ping = qlink_net::connector::build_probe(0x01, p_nonce, &probe_key);
                        let _ = mux_handle.send_raw(&ping, peer_addr).await;
                        if probe_i < 2 {
                            tokio::time::sleep(Duration::from_millis(25)).await;
                        }
                    }
                    // Wait up to 1100ms for Host's `SwitchPathAck` AND inbound direct confirmation,
                    // re-probing every 180ms so rapid 5G reconnects converge on the very first attempt.
                    let mut got_switch_ack = false;
                    let mut last_reprobe = Instant::now();
                    let ack_deadline =
                        tokio::time::Instant::now() + Duration::from_millis(1100);
                    let mut direct_poll = tokio::time::interval(Duration::from_millis(15));
                    direct_poll.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
                    while tokio::time::Instant::now() < ack_deadline {
                        if got_switch_ack && mux_handle.is_direct_confirmed() {
                            break;
                        }
                        tokio::select! {
                            _ = tokio::time::sleep_until(ack_deadline) => break,
                            _ = direct_poll.tick() => {
                                if got_switch_ack && mux_handle.is_direct_confirmed() {
                                    break;
                                }
                                if (!got_switch_ack || !mux_handle.is_direct_confirmed())
                                    && last_reprobe.elapsed() >= Duration::from_millis(180)
                                {
                                    last_reprobe = Instant::now();
                                    let mut p_nonce = [0u8; 8];
                                    rand::thread_rng().fill_bytes(&mut p_nonce);
                                    let ping = qlink_net::connector::build_probe(0x01, p_nonce, &probe_key);
                                    let _ = mux_handle.send_raw(&ping, peer_addr).await;
                                }
                            }
                            maybe_ack = switch_ack_rx.recv() => {
                                match maybe_ack {
                                    Some(ack) if ack.epoch == epoch && ack.route_kind == route_kind => {
                                        got_switch_ack = true;
                                        if mux_handle.is_direct_confirmed() {
                                            break;
                                        }
                                        last_reprobe = Instant::now();
                                        let mut p_nonce = [0u8; 8];
                                        rand::thread_rng().fill_bytes(&mut p_nonce);
                                        let ping = qlink_net::connector::build_probe(0x01, p_nonce, &probe_key);
                                        let _ = mux_handle.send_raw(&ping, peer_addr).await;
                                    }
                                    Some(_) => {}
                                    None => break,
                                }
                            }
                            pkt = rx.recv() => {
                                if let Some(pkt) = pkt {
                                    if let Some((kind, rx_nonce)) = qlink_net::connector::verify_probe(&pkt.data, &probe_key) {
                                        if kind == 0x01 {
                                            let pong = qlink_net::connector::build_probe(0x02, rx_nonce, &probe_key);
                                            let _ = mux_handle.send_raw(&pong, pkt.from).await;
                                            if pkt.from.is_ipv6() == peer_addr.is_ipv6() {
                                                let mut rev_nonce = [0u8; 8];
                                                rand::thread_rng().fill_bytes(&mut rev_nonce);
                                                let rev_ping = qlink_net::connector::build_probe(0x01, rev_nonce, &probe_key);
                                                let _ = mux_handle.send_raw(&rev_ping, pkt.from).await;
                                            }
                                        }
                                    }
                                }
                            }
                        }
                    }
                    if got_switch_ack && !mux_handle.is_direct_confirmed() {
                        let mut p_nonce = [0u8; 8];
                        rand::thread_rng().fill_bytes(&mut p_nonce);
                        let ping = qlink_net::connector::build_probe(0x01, p_nonce, &probe_key);
                        let _ = mux_handle.send_raw(&ping, peer_addr).await;
                        let confirm_dl =
                            tokio::time::Instant::now() + Duration::from_millis(150);
                        while !mux_handle.is_direct_confirmed()
                            && tokio::time::Instant::now() < confirm_dl
                        {
                            let rem = confirm_dl
                                .saturating_duration_since(tokio::time::Instant::now());
                            if let Ok(Some(pkt)) = tokio::time::timeout(
                                rem.min(Duration::from_millis(15)),
                                rx.recv(),
                            )
                            .await
                            {
                                if let Some((kind, rx_nonce)) =
                                    qlink_net::connector::verify_probe(&pkt.data, &probe_key)
                                {
                                    if kind == 0x01 {
                                        let pong = qlink_net::connector::build_probe(
                                            0x02,
                                            rx_nonce,
                                            &probe_key,
                                        );
                                        let _ = mux_handle.send_raw(&pong, pkt.from).await;
                                    }
                                }
                            }
                        }
                    }
                    // An ACK alone only proves the logical connection (possibly via Relay).
                    // For old peers without this ACK, require a fresh exact physical proof
                    // after the overlap; known-capable peers must ACK this specific switch.
                    let path_confirmed = mux_handle.alias_snapshot().is_some_and(|alias| {
                        alias.switch_count == epoch
                            && mux_handle.is_current_direct(epoch, peer_addr)
                            && (got_switch_ack || !host_supports_relay_rollback.load(Ordering::Acquire))
                            && mux_handle.direct_confirmed_for_switch(epoch, peer_addr).is_some_and(|at| {
                                is_direct_switch_confirmed(true, got_switch_ack, Instant::now(), alias.rescue_guard_until, at)
                            })
                    });
                    let confirmed_direct = path_confirmed && if persistent_bgp_assist {
                        mux_handle.direct_confirmed_for_switch(epoch, peer_addr).is_some()
                    } else {
                        retire_confirmed_viewer_relays(
                            &mux_handle, epoch, peer_addr, true, &cf_relay_slot,
                            &cf_ws_bg_slot, &masque_relay_slot,
                        )
                    };
                    if confirmed_direct {
                        won.route = match route_kind {
                            0 => RouteKind::LanDirect,
                            1 => RouteKind::Ipv6Direct,
                            _ => RouteKind::Ipv4P2p,
                        };
                        won.peer_addr = peer_addr;
                        won.rtt_ms = conn.rtt().as_secs_f64() * 1000.0;
                        promoted_win = Some((peer_addr, epoch));
                        clear_peer_birthday_cooldown(&opts.target_device_id);
                        tracing::info!(
                            round_id,
                            got_switch_ack,
                            route = won.route.label(),
                            peer = %peer_addr,
                            "Minimal-traffic Punch-Assist Bootstrap confirmed Direct P2P; released Hub relay"
                        );
                        break;
                    } else {
                        tracing::warn!(
                            round_id,
                            got_switch_ack,
                            peer = %peer_addr,
                            "SwitchPath round unconfirmed; restoring relay alias before retry/abort"
                        );
                        let rollback_target = previous_target
                            .clone()
                            .filter(|t| !matches!(t, PhysicalTarget::Direct(_)))
                            .or_else(|| resolved_grant_relay.clone().map(PhysicalTarget::UdpRelay));
                        if let Some(prev) = rollback_target {
                            if mux_handle.rollback_unconfirmed_path(epoch, prev.clone()) {
                                let rollback_epoch = mux_handle
                                    .alias_snapshot()
                                    .map(|a| a.switch_count)
                                    .unwrap_or(epoch.saturating_add(1))
                                    .max(epoch.saturating_add(1));
                                if let Some(sw) = build_relay_rollback_switch_path(
                                    host_supports_relay_rollback.load(Ordering::Acquire),
                                    rollback_epoch,
                                    &prev,
                                    0,
                                ) {
                                    let _ = out_tx
                                        .send(ControlMessage {
                                            seq: 0,
                                            ts_ms: now_ms(),
                                            payload: Some(ControlPayload::SwitchPath(sw)),
                                        })
                                        .await;
                                }
                            }
                        }
                    }
                }
                if round_id == 1 {
                    drop(guard);
                    tokio::time::sleep(Duration::from_millis(100)).await;
                }
            }
            if promoted_win.is_some() {
                promoted_from_assist_bootstrap = true;
            } else {
                *no_retry_on_err = true;
                conn.close(0u32.into(), b"p2p_assist_failed");
                mux_handle.set_relay_route(None);
                disarm_viewer_cf_ws(&mux_handle, &cf_relay_slot, &cf_ws_bg_slot);
                mux_handle.set_masque_relay(None);
                if let Some(ref h) = ws_pump_handle {
                    h.abort();
                }
                tracing::warn!(
                    candidates = remote_direct_candidates.len(),
                    "Minimal-traffic Punch-Assist Bootstrap exhausted 2 rounds without Direct P2P; aborting with 0 media relayed"
                );
                return Err(anyhow!("直连建立失败，请检查双方网络后重试"));
            }
        }
        defer_audio_v2.store(false, Ordering::Release);
        if !tools_only
            && saw_auth_accepted.load(Ordering::Acquire)
            && !audio_v2_opened.swap(true, Ordering::AcqRel)
        {
            spawn_audio_v2_reader(conn.clone(), audio_tx.clone());
        }
        let _ = promoted_from_assist_bootstrap;

        // P4: Inbound `0x06` E2EE BGP Assist pump (delivers mirrored Opus audio straight to
        // `audio_tx`, where `OrderedAudioReceiver` deduplicates by `seq` with 0 glitch).
        let assist_pump_handle = match (bgp_assist.clone(), mux_handle.take_assist_rx()) {
            (Some(assist_rx_ch), Some(mut rx)) => {
                let aud_tx = audio_tx.clone();
                Some(
                    tokio::spawn(async move {
                        while let Some(wire) = rx.recv().await {
                            let Some((kind, pt)) = assist_rx_ch.open(&wire) else {
                                continue;
                            };
                            match kind {
                                ASSIST_TYPE_DATAGRAM => {
                                    if let Some((ahdr, apayload)) =
                                        qlink_proto::media::AudioPacketHeader::decode(bytes::Bytes::from(pt))
                                    {
                                        let _ = aud_tx.try_send(AudioDatagram {
                                            kind: ahdr.kind,
                                            seq: ahdr.seq,
                                            timestamp_48k: ahdr.timestamp_48k,
                                            payload: apayload,
                                        });
                                    }
                                }
                                ASSIST_TYPE_STATE_HINT => {
                                    if let Some(&flag) = pt.first() {
                                        assist_rx_ch.apply_peer_state_hint(flag != 0);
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

        let dg_assist = bgp_assist.clone();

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
        let dg_thermal = thermal_level.clone();
        let dg_cc_bridge = cc_bridge.clone();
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
            let deadline_trial = viewer_output_deadline_enabled();
            let mut decoder = FecDecoder::new();
            decoder.set_rtt_ms(dg_conn.rtt().as_secs_f64() * 1000.0);
            decoder.set_ltr_enabled(viewer_ltr_enabled());
            decoder.set_require_explicit_ltr_flag(true);
            let mut migration_ctrl = PathMigrationController::new(if safe_mode_plan1 {
                PathMigrationConfig::safe_plan1()
            } else {
                PathMigrationConfig::desktop_p2p()
            });
            if dg_route_is_lan && !safe_mode_plan1 {
                migration_ctrl.set_config(PathMigrationConfig::lan());
            }
            let mono_origin = Instant::now();
            let mut tick = tokio::time::interval(Duration::from_millis(10));
            let mut last_fb = Instant::now();
            let mut recovery = qlink_media::feedback::ReferenceRecovery::default();
            let mut last_frame_rx_at = Instant::now();
            let mut last_video_rx_at = Instant::now();
            let mut got_first_keyframe = false;
            let mut rx_pkts: u32 = 0;
            let mut rx_packets_delta: u32 = 0;
            let mut rx_bytes_delta: u64 = 0;
            let mut fec_rec: u32 = 0;
            let mut confirmed_fec_lost: u32 = 0;
            // Strictly separated 3-domain telemetry counters (never mix local drops into network loss):
            let mut dependency_drops = 0u32;
            let mut net_dropped_frames: u32 = 0;
            let mut local_dropped_frames: u32 = 0;
            let mut frames_in_window: u32 = 0;
            let mut last_frame_id: u32 = 0;
            // 1.0s time-bounded sliding window: (elapsed_ms, rx_frames, net_dropped_frames, rx_shards, est_lost_shards)
            let mut win_1s: std::collections::VecDeque<(u32, u32, u32, u32, u32)> =
                std::collections::VecDeque::with_capacity(48);
            let mut delay_grad = qlink_media::telemetry::DelayGradientEstimator::default();
            let mut last_seen_path_epoch = dg_mux.path_epoch();
            let init_path = dg_conn.stats().path;
            let mut prev_lost_pkts: u64 = init_path.lost_packets;
            let mut prev_sent_pkts: u64 = init_path.sent_packets;

            // RTT-aware IDR recovery cooldown: ultra-fast (80ms) on LAN, storm-safe (120..650ms)
            // on high-RTT WAN/Relay so we never fire a second IDR while the first is still in flight.
            // Request an immediate IDR keyframe the instant control stream opens
            if fb_tx.try_send(ControlMessage {
                seq: 0,
                ts_ms: now_ms(),
                payload: Some(ControlPayload::RequestIdr(RequestIdr {
                    last_received_frame_id: 0,
                })),
            }).is_ok() { recovery.sent(Instant::now()); }

            loop {
                tokio::select! {
                    dg = dg_conn.read_datagram() => {
                        let bytes = match dg {
                            Ok(bytes) => bytes,
                            Err(_) => break,
                        };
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
                        rx_packets_delta = rx_packets_delta.saturating_add(1);
                        rx_bytes_delta = rx_bytes_delta.saturating_add(bytes.len() as u64);
                        last_video_rx_at = Instant::now();
                        let send_ts_opt = if bytes.len() >= 32
                            && bytes[0] == qlink_proto::media::MEDIA_VIDEO_SHARD_V2
                        {
                            Some(u16::from_be_bytes([bytes[26], bytes[27]]))
                        } else if bytes.len() >= qlink_proto::media::RLNC_REPAIR_PREFIX_LEN
                            && bytes[0] == qlink_proto::media::MEDIA_VIDEO_RLNC_V1
                        {
                            if (bytes[2] & qlink_proto::media::FLAG_RLNC_REPAIR) != 0 {
                                Some(u16::from_be_bytes([bytes[20], bytes[21]]))
                            } else if bytes.len() >= qlink_proto::media::RLNC_SOURCE_HEADER_LEN {
                                Some(u16::from_be_bytes([bytes[28], bytes[29]]))
                            } else {
                                None
                            }
                        } else {
                            None
                        };
                        if let Some(send_ts_ms_low) = send_ts_opt {
                            let recv_mono_low = (mono_origin.elapsed().as_millis() & 0xFFFF) as u16;
                            delay_grad.observe_packet(send_ts_ms_low, recv_mono_low, Instant::now());
                        }
                        let out = decoder.push_datagram(bytes, Instant::now());
                        // Phase 2.1 + P4: Immediately dispatch 14B 0x24 R9-gated selective shard NACKs
                        // (and mirror over `0x06` BGP Assist when Direct P2P/4G is degraded so Host
                        // retransmits up to 2x faster on cross-ISP/4G links!).
                        for nack in out.nack_requests {
                            let encoded = nack.encode();
                            if let Some(ref assist) = dg_assist {
                                assist.mirror_datagram_if_active(&encoded);
                            }
                            let _ = dg_conn.send_datagram(encoded);
                        }
                        fec_rec = fec_rec.saturating_add(out.fec_recovered_shards);
                        confirmed_fec_lost = confirmed_fec_lost.saturating_add(out.confirmed_lost_shards);
                        dependency_drops = dependency_drops.saturating_add(out.dependency_drops);
                            net_dropped_frames = net_dropped_frames.saturating_add(out.dropped_frames.saturating_sub(out.dependency_drops));
                        if out.intra_refresh_converged { recovery.restored(); }
                        if out.need_idr { recovery.lost(); }
                        for frame in out.completed {
                            last_frame_rx_at = Instant::now();
                            let restores = frame.keyframe || (frame.flags & qlink_proto::media::FLAG_LTR_RECOVERY) != 0;
                            last_frame_id = frame.frame_id;
                            frames_in_window += 1;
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
                                qlink_media::pipeline::PushOutcome::Closed => return,
                                qlink_media::pipeline::PushOutcome::Queued { .. } => {
                                    got_first_keyframe |= keyframe;
                                    if restores { recovery.restored(); }
                                }
                                qlink_media::pipeline::PushOutcome::WaitingForIdr => {
                                    got_first_keyframe = false;
                                    recovery.lost();
                                }
                                qlink_media::pipeline::PushOutcome::Overflow => {
                                    got_first_keyframe = false;
                                    recovery.lost();
                                    local_dropped_frames = local_dropped_frames.saturating_add(1);
                                }
                            }
                        }
                    }
                    _ = tick.tick() => {
                        dg_mux.observe_authenticated_quic_progress(&dg_conn.stats());
                        decoder.set_rtt_ms(dg_conn.rtt().as_secs_f64() * 1000.0);
                        decoder.set_ltr_enabled(viewer_ltr_enabled());
                        let out = decoder.expire(Instant::now());
                        for nack in out.nack_requests {
                            let encoded = nack.encode();
                            if let Some(ref assist) = dg_assist {
                                assist.mirror_datagram_if_active(&encoded);
                            }
                            let _ = dg_conn.send_datagram(encoded);
                        }
                        // Phase 2.2: RTT-adaptive blackhole self-rescue watchdog:
                        // - Low-RTT LAN/loopback (<25ms): rapid 400ms unilateral Relay rescue.
                        // - WAN/IPv6/5G (>=25ms): 1400ms jitter allowance so wireless hiccups never
                        //   falsely flip healthy Direct IPv6 onto Relay!
                        let cur_rtt_ms = dg_conn.rtt().as_secs_f64() * 1000.0;
                        match migration_ctrl.evaluate_health_with_rtt_and_bridge(
                            &dg_mux,
                            cur_rtt_ms,
                            Some(dg_cc_bridge.as_ref()),
                        ) {
                            MigrationAction::UnilateralRelayRescue { relay, epoch } => {
                                win_1s.clear();
                                delay_grad.reset();
                                if let Ok(mut tracker) = dg_latency.lock() {
                                    tracker.reset_network_path();
                                }
                                last_seen_path_epoch = dg_mux.path_epoch();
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
                                    "Sustained >3s path silence (network switch / blackhole): closing stale QUIC socket to trigger immediate auto-reconnect"
                                );
                                dg_conn.close(2u32.into(), b"network switch blackhole reconnect");
                                break;
                            }
                            _ => {}
                        }
                        confirmed_fec_lost = confirmed_fec_lost.saturating_add(out.confirmed_lost_shards);
                        dependency_drops = dependency_drops.saturating_add(out.dependency_drops);
                            net_dropped_frames = net_dropped_frames.saturating_add(out.dropped_frames.saturating_sub(out.dependency_drops));
                        if out.intra_refresh_converged { recovery.restored(); }
                        if out.need_idr { recovery.lost(); }
                        for frame in out.completed {
                            last_frame_rx_at = Instant::now();
                            let restores = frame.keyframe || (frame.flags & qlink_proto::media::FLAG_LTR_RECOVERY) != 0;
                            last_frame_id = frame.frame_id;
                            frames_in_window += 1;
                            let keyframe = frame.keyframe;
                            match video_tx.push(frame, keyframe) {
                                qlink_media::pipeline::PushOutcome::Closed => return,
                                qlink_media::pipeline::PushOutcome::Queued { .. } => {
                                    got_first_keyframe |= keyframe;
                                    if restores { recovery.restored(); }
                                }
                                qlink_media::pipeline::PushOutcome::WaitingForIdr => {
                                    got_first_keyframe = false;
                                    recovery.lost();
                                }
                                qlink_media::pipeline::PushOutcome::Overflow => {
                                    got_first_keyframe = false;
                                    recovery.lost();
                                    local_dropped_frames = local_dropped_frames.saturating_add(1);
                                }
                            }
                        }
                        // Dispatch once per 10 ms tick, including retries after a full feedback queue.
                        let now = Instant::now();
                        if recovery.due(now, dg_conn.rtt(), !got_first_keyframe,
                            last_frame_rx_at.elapsed() >= Duration::from_millis(850))
                            && fb_tx.try_send(ControlMessage {
                                seq: 0,
                                ts_ms: now_ms(),
                                payload: Some(ControlPayload::RequestIdr(RequestIdr {
                                    last_received_frame_id: last_frame_id,
                                })),
                            }).is_ok()
                        {
                            recovery.sent(now);
                            if let Some(ref assist) = dg_assist {
                                assist.mirror_idr_if_active(last_frame_id);
                            }
                        }
                        let cur_path_epoch = dg_mux.path_epoch();
                        if cur_path_epoch != last_seen_path_epoch {
                            win_1s.clear();
                            rx_pkts = 0;
                            rx_packets_delta = 0;
                            rx_bytes_delta = 0;
                            fec_rec = 0;
                            confirmed_fec_lost = 0;
                            dependency_drops = 0;
                            net_dropped_frames = 0;
                            local_dropped_frames = 0;
                            frames_in_window = 0;
                            last_fb = Instant::now();
                            delay_grad.reset();
                            if let Ok(mut tracker) = dg_latency.lock() {
                                tracker.reset_network_path();
                            }
                            dg_cc_bridge.bump_epoch();
                            let _ = dg_mux.refresh_transmit_segments();
                            last_seen_path_epoch = cur_path_epoch;
                        }
                        let fb_elapsed = last_fb.elapsed();
                        let video_active = frames_in_window > 0
                            || rx_packets_delta > 0
                            || last_video_rx_at.elapsed() < Duration::from_secs(2);
                        let fb_interval_ms: u64 = if video_active {
                            if cur_rtt_ms.is_finite() && cur_rtt_ms > 0.0 {
                                (0.5 * cur_rtt_ms).round().clamp(25.0, 50.0) as u64
                            } else {
                                30
                            }
                        } else {
                            200
                        };
                        if fb_elapsed >= Duration::from_millis(fb_interval_ms) {
                            let dt_ms = (fb_elapsed.as_millis() as u32).clamp(15, 2000);
                            let rtt_ms = dg_conn.rtt().as_secs_f32() * 1000.0;
                            let qpath = dg_conn.stats().path;
                            let _ = qpath.lost_packets.saturating_sub(prev_lost_pkts);
                            let _ = qpath.sent_packets.saturating_sub(prev_sent_pkts);
                            prev_lost_pkts = qpath.lost_packets;
                            prev_sent_pkts = qpath.sent_packets;
                            // Measure TRUE Host->Viewer downlink confirmed shard & frame loss over an
                            // actual 1000ms sliding window regardless of 25-50ms vs 200ms cadence.
                            // A lost frame can break its entire reference chain. Only confirmed
                            // missing shards are network loss, never multiply dependent frames.
                            let est_lost_shards = confirmed_fec_lost;
                            win_1s.push_back((
                                dt_ms,
                                frames_in_window,
                                net_dropped_frames,
                                rx_pkts,
                                est_lost_shards,
                            ));
                            let mut total_win_ms: u32 = win_1s.iter().map(|x| x.0).sum();
                            while win_1s.len() > 1
                                && total_win_ms.saturating_sub(win_1s.front().map_or(0, |x| x.0)) >= 1000
                            {
                                if let Some(old) = win_1s.pop_front() {
                                    total_win_ms = total_win_ms.saturating_sub(old.0);
                                }
                            }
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
                            // Measure TRUE shard-level downlink packet loss strictly separately
                            // from frame-level `fec_unrecoverable_frames` (never amplify 1% shard
                            // drops into 13-23% synthetic N/30 transport loss during low-FPS stalls!).
                            let total_frames_1s = sum_frames.saturating_add(sum_net_drop);
                            let total_dl_shards_1s = sum_rx_shards.saturating_add(sum_lost_shards);
                            // Require >= 40 shards/s before reporting shard-ratio loss so static
                            // desktop keepalives (10-15 shards/s) never amplify 1-2 reordered
                            // shards into fake 8%-18.2% loss spikes!
                            let transport_loss_percent = if total_dl_shards_1s >= 40 {
                                ((sum_lost_shards as f32 / total_dl_shards_1s as f32) * 100.0)
                                    .clamp(0.0, 100.0)
                            } else if sum_net_drop > 0 && total_dl_shards_1s >= 10 {
                                ((sum_lost_shards as f32 / total_dl_shards_1s as f32) * 100.0)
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
                            let loss_percent = transport_loss_percent;
                            let total_local_drops = local_dropped_frames
                                .saturating_add(dg_ext_local_drops.swap(0, Ordering::Relaxed));
                            let rx_fps = if sum_ms >= 250 {
                                ((u64::from(sum_frames) * 1000 + u64::from(sum_ms / 2))
                                    / u64::from(sum_ms)) as u32
                            } else {
                                ((u64::from(sum_frames) * 1000) / u64::from(sum_ms.max(1))) as u32
                            };
                            // Report 1s sliding-window total downlink shards in `transport_sent_packets`
                            // so Host v2 telemetry never falls back to Quinn loss during 25ms slices!
                            let (snap, rates) = dg_latency.lock()
                                .map(|lt| (lt.snapshot(), lt.frame_rates())).unwrap_or_default();
                            let _ = apply_output_deadline_reserve(
                                &mut decoder,
                                deadline_trial,
                                rates.submitted,
                                rates.decode_p95_ms,
                                snap.present_p99_ms,
                            );
                            let present_fps = rates.submitted;
                            let total_dl_shards = total_dl_shards_1s;
                            if let Ok(mut nm) = dg_net_metrics.lock() {
                                *nm = ViewerNetMetrics {
                                    transport_loss_percent,
                                    fec_unrecoverable_percent,
                                    fec_unrecoverable_frames: net_dropped_frames,
                                    local_drop_frames: total_local_drops,
                                    transport_sent_packets: total_dl_shards,
                                    present_fps,
                                    rx_fps,
                                    frame_rates: rates,
                                };
                            }
                            if let Some(ref assist) = dg_assist {
                                assist.update_telemetry(transport_loss_percent, rtt_ms);
                            }
                            let grad = delay_grad.snapshot();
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
                                    rendered_fps: rates.displayed,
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
                                    thermal_level: dg_thermal.load(Ordering::Relaxed),
                                    telemetry_schema_ver: qlink_proto::control::TELEMETRY_SCHEMA_V2,
                                    one_way_delay_gradient_ms: grad.gradient_ms_per_s,
                                    filtered_queue_delay_ms: grad.filtered_queue_delay_ms,
                                    feedback_interval_ms: dt_ms,
                                    rx_packets_delta: rx_packets_delta,
                                    rx_bytes_delta,
                                    rx_fps,
                                    decoded_fps: rates.decoded,
                                    submitted_fps: rates.submitted,
                                    displayed_fps: rates.displayed,
                                    merged_outputs: rates.merged,
                                    display_window_ms: 1000,
                                    decode_p95_ms: rates.decode_p95_ms,
                                    path_epoch: cur_path_epoch,
                                    confirmed_missing_shards: confirmed_fec_lost,
                                    dependency_drops,
                                })),
                            });
                            rx_pkts = 0;
                            rx_packets_delta = 0;
                            rx_bytes_delta = 0;
                            fec_rec = 0;
                            confirmed_fec_lost = 0;
                            dependency_drops = 0;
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

        let initial_route_tag = match won.route {
            RouteKind::LanDirect => "lan",
            RouteKind::Ipv6Direct => "ipv6",
            RouteKind::Ipv4P2p => "ipv4_p2p",
            RouteKind::RelayBackup => {
                if mux_handle.has_masque_relay() {
                    "masque_h3"
                } else if mux_handle.relay_route().is_some() {
                    "aliyun_udp"
                } else if (cf_relay_connected
                    || cf_ws_bg_slot
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .as_ref()
                        .is_some_and(|bg| bg.is_connected()))
                    && !cf_fallback_to_aliyun
                {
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
        observation.connected(
            qlink_net::diag::ConnectTelemetryReport {
                platform: std::env::consts::OS.to_string(),
                local_nat: local_nat_str.clone(),
                remote_nat: "Unknown".to_string(),
                mode: mode_tag.clone(),
                initial_route: if promoted_from_assist_bootstrap { "assist".into() } else { initial_route_tag.clone() },
                final_route: initial_route_tag.clone(),
                promoted_to_p2p: promoted_from_assist_bootstrap,
                cf_fallback_to_aliyun,
                signaling_ms,
                race_ms,
                quic_ms,
                ..Default::default()
            },
        );

        // Phase 2.2 + P1: Coordinated Background Relay -> P2P Promotion Engine.
        let path_epoch = Arc::new(AtomicU64::new(0));
        let path_epoch_prom = path_epoch.clone();
        // Keep the worker available for a later direct -> relay handover.
        let (ready_tx, mut ready_rx) = tokio::sync::watch::channel(0u64);
        let bg_promoter_handle = if should_run_bg_promoter(
            opts.force_relay,
            effective_allow_pure_relay,
            has_edge_free_relay,
        ) {
            let prom_mux = mux_handle.clone();
            let prom_rx_slot = probe_rx_slot.clone();
            let prom_ctrl_tx = out_tx.clone();
            let mut prom_known = remote_direct_candidates.clone();
            let prom_seen = seen_remote_direct.clone();
            let prom_initial = initial_direct.clone();
            let prom_cand_book = host_cand_book.clone();
            let mut prom_cand_rx = cand_rx;
            let prom_host_supports_relay_rollback = host_supports_relay_rollback.clone();
            let prom_local_addrs = local_addrs_for_punch.clone();
            let prom_cf_slot = cf_relay_slot.clone();
            let prom_cf_ws_bg_slot = cf_ws_bg_slot.clone();
            let prom_masque_slot = masque_relay_slot.clone();
            let prom_observation = observation.clone();
            let prom_generation = generation.clone();
            let prom_conn = conn.clone();
            let prom_local_nat_atomic = local_nat_hint.clone();
            let prom_target_id = opts.target_device_id.clone();
            let prom_same_lan = same_lan_possible;
            let prom_is_loopback = is_loopback_hub;
            Some(
                tokio::spawn(async move {
                    let mut ctrl = PathMigrationController::new(if safe_mode_plan1 {
                        PathMigrationConfig::safe_plan1()
                    } else {
                        PathMigrationConfig::default()
                    });
                    let mut active_generation = 0u64;
                    let mut active_host_rev = 0u64;
                    let mut round_id: u64 = 0;
                    let mut birthday_failed_rounds: u32 = 0;
                    loop {
                        let direct = prom_mux.alias_snapshot()
                            .is_some_and(|s| matches!(s.active, PhysicalTarget::Direct(_)));
                        let on_cf_edge_relay = prom_mux
                            .alias_snapshot()
                            .is_some_and(|s| matches!(s.active, PhysicalTarget::WsRelay))
                            && prom_cf_slot
                                .lock()
                                .unwrap_or_else(|e| e.into_inner())
                                .is_some();
                        let wait = bg_promotion_wait_interval(
                            direct,
                            on_cf_edge_relay,
                            round_id,
                            safe_mode_plan1,
                            &mut ctrl,
                        );
                        tokio::select! {
                            _ = tokio::time::sleep(wait) => {}
                            changed = ready_rx.changed() => if changed.is_err() { break; },
                            changed = prom_cand_rx.changed() => if changed.is_err() { break; },
                            _ = prom_conn.closed() => break,
                        }
                        let current = *ready_rx.borrow_and_update();
                        if current != prom_generation.load(Ordering::Acquire) { continue; }
                        if current != active_generation {
                            let book_snap = prom_cand_book
                                .lock()
                                .unwrap_or_else(|e| e.into_inner())
                                .snapshot();
                            if book_snap.is_empty() {
                                prom_known.clone_from(&prom_initial);
                            } else {
                                prom_known = book_snap;
                            }
                            active_generation = current;
                            birthday_failed_rounds = 0;
                            ctrl = PathMigrationController::new(if safe_mode_plan1 {
                                PathMigrationConfig::safe_plan1()
                            } else {
                                PathMigrationConfig::default()
                            });
                        }
                        if prom_mux.alias_snapshot().is_none_or(|s| matches!(s.active, PhysicalTarget::Direct(_))) {
                            continue;
                        }
                        // Snapshot watch version BEFORE inspecting candidates so any concurrent
                        // CandidateUpdate / CandidateTrickle never falls into a lost-wakeup gap.
                        let _ = prom_cand_rx.borrow_and_update();
                        sync_host_candidates(
                            &mut prom_known,
                            &prom_cand_book,
                            &prom_seen,
                            &mut active_host_rev,
                        );
                        let raw_local_addrs = prom_local_addrs
                            .lock()
                            .map(|g| g.clone())
                            .unwrap_or_default();
                        let same_lan_now = (active_generation == 0 && prom_same_lan)
                            || same_lan_addrs_possible(&raw_local_addrs, &prom_known);
                        let prom_cands = order_and_filter_direct_candidates(
                            &prom_known,
                            same_lan_now,
                            prom_is_loopback,
                        );
                        if prom_cands.is_empty() {
                            // Never exit the background promoter permanently on an empty candidate list;
                            // sleep until a network handover, CandidateTrickle, or CandidateUpdate arrives.
                            tokio::select! {
                                changed = ready_rx.changed() => if changed.is_err() { break; },
                                changed = prom_cand_rx.changed() => if changed.is_err() { break; },
                                _ = prom_conn.closed() => break,
                            }
                            continue;
                        }
                        round_id = round_id.saturating_add(1);
                        let fresh_addrs = filter_routable_punch_addrs(
                            &raw_local_addrs,
                            prom_mux.relay_observed_addr(),
                            same_lan_now,
                            prom_is_loopback,
                        );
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
                        let remote_stride = v4_ports_by_ip.values().find_map(|ports| {
                            if ports.len() >= 2 {
                                let d = ports[1] as i32 - ports[0] as i32;
                                (d != 0 && d.abs() <= 16).then_some(d)
                            } else {
                                None
                            }
                        });
                        let remote_inferred_nat = if v4_ports_by_ip.values().any(|p| p.len() >= 2) {
                            NatType::Symmetric {
                                stride: remote_stride,
                            }
                        } else {
                            NatType::Unknown
                        };
                        let my_role =
                            negotiate_birthday_role(local_nat, remote_inferred_nat, true);
                        let allow_bg_birthday = (round_id <= 2 || on_cf_edge_relay)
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
                        let Some(previous) = prom_mux.alias_snapshot() else { break; };
                        if matches!(previous.active, PhysicalTarget::Direct(_)) { continue; }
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
                            direct_reply_window(cellular || active_generation != 0, prom_conn.rtt(), 250),
                            round_id <= 2 || on_cf_edge_relay,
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
                                    let bg_win = match my_role {
                                        BirthdayRole::EasySprayer | BirthdayRole::DualStride => {
                                            run_bg_birthday_easy_sprayer(
                                                prom_mux.clone(),
                                                rx,
                                                probe_key,
                                                hard_ip,
                                                anchor_ports,
                                                remote_stride,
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
                                    if let Some(win) = bg_win.filter(|_| prom_generation.load(Ordering::Acquire) == active_generation) {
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

                        drop(guard);
                        if let Some((peer_addr, epoch)) = promoted {
                            let prev_target = previous.active.clone();
                            if prom_generation.load(Ordering::Acquire) != active_generation {
                                if prom_mux.rollback_unconfirmed_path(epoch, prev_target.clone()) {
                                    let rollback_epoch = prom_mux
                                        .alias_snapshot()
                                        .map(|a| a.switch_count)
                                        .unwrap_or(epoch.saturating_add(1))
                                        .max(epoch.saturating_add(1));
                                    if let Some(sw) = build_relay_rollback_switch_path(
                                        prom_host_supports_relay_rollback.load(Ordering::Acquire),
                                        rollback_epoch,
                                        &prev_target,
                                        0,
                                    ) {
                                        let _ = prom_ctrl_tx
                                            .send(ControlMessage {
                                                seq: 0,
                                                ts_ms: now_ms(),
                                                payload: Some(ControlPayload::SwitchPath(sw)),
                                            })
                                            .await;
                                    }
                                }
                                continue;
                            }
                            let overlap_ms = ctrl.config().dual_send_overlap.as_millis() as u32;
                            let route_kind = match peer_addr {
                                SocketAddr::V4(v4) if v4.ip().is_private() || v4.ip().is_loopback() => 0,
                                SocketAddr::V6(_) => 1,
                                SocketAddr::V4(_) => 2,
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
                            // A probe win is provisional. Keep fallback transports armed until
                            // Host ACKs AND direct inbound traffic is verified (or legacy peer
                            // sustains direct QUIC traffic past `rescue_guard_until`). Send light
                            // keepalive probes while awaiting confirmation so static desktops
                            // (0 video frames) still verify cleanly.
                            let settle = Duration::from_millis(u64::from(overlap_ms) + 80);
                            let limit = Instant::now() + settle + Duration::from_millis(1100);
                            let mut last_keepalive = Instant::now();
                            let mut acked = false;
                            let mut confirmed = false;
                            while Instant::now() < limit && prom_conn.close_reason().is_none() {
                                while let Ok(ack) = switch_ack_rx.try_recv() {
                                    acked |= ack.epoch == epoch && ack.route_kind == route_kind;
                                }
                                let Some(alias) = prom_mux.alias_snapshot() else { break; };
                                if alias.switch_count != epoch || prom_generation.load(Ordering::Acquire) != active_generation {
                                    break;
                                }
                                if (acked || !prom_host_supports_relay_rollback.load(Ordering::Acquire))
                                    && prom_mux.direct_confirmed_for_switch(epoch, peer_addr).is_some_and(|at| {
                                        is_direct_switch_confirmed(true, acked, Instant::now(), alias.rescue_guard_until, at)
                                    }) {
                                    confirmed = true;
                                    break;
                                }
                                if last_keepalive.elapsed() >= Duration::from_millis(180) {
                                    last_keepalive = Instant::now();
                                    let mut p_nonce = [0u8; 8];
                                    rand::thread_rng().fill_bytes(&mut p_nonce);
                                    let ping = qlink_net::connector::build_probe(0x01, p_nonce, &probe_key);
                                    let _ = prom_mux.send_raw(&ping, peer_addr).await;
                                    let _ = prom_ctrl_tx.try_send(ControlMessage {
                                        seq: 0,
                                        ts_ms: now_ms(),
                                        payload: None,
                                    });
                                }
                                tokio::time::sleep(Duration::from_millis(25)).await;
                            }
                            if !confirmed {
                                if prom_mux.rollback_unconfirmed_path(epoch, prev_target.clone()) {
                                    let rollback_epoch = prom_mux
                                        .alias_snapshot()
                                        .map(|a| a.switch_count)
                                        .unwrap_or(epoch.saturating_add(1))
                                        .max(epoch.saturating_add(1));
                                    if let Some(sw) = build_relay_rollback_switch_path(
                                        prom_host_supports_relay_rollback.load(Ordering::Acquire),
                                        rollback_epoch,
                                        &prev_target,
                                        0,
                                    ) {
                                        let _ = prom_ctrl_tx
                                            .send(ControlMessage {
                                                seq: 0,
                                                ts_ms: now_ms(),
                                                payload: Some(ControlPayload::SwitchPath(sw)),
                                            })
                                            .await;
                                    }
                                }
                                ctrl.record_probe_miss();
                                continue;
                            }
                            path_epoch_prom.fetch_add(1, Ordering::AcqRel);
                            // Request a clean IDR right after path promotion so any in-flight shards
                            // lost during Relay -> P2P handoff never leave Viewer stuck at 0 FPS.
                            let _ = prom_ctrl_tx
                                .send(ControlMessage {
                                    seq: 0,
                                    ts_ms: now_ms(),
                                    payload: Some(ControlPayload::RequestIdr(RequestIdr {
                                        last_received_frame_id: 0,
                                    })),
                                })
                                .await;
                            tracing::info!(
                                epoch,
                                round_id,
                                peer = %peer_addr,
                                overlap_ms,
                                "Coordinated Background Relay -> P2P hot promotion succeeded!"
                            );
                            prom_observation.promoted(
                                match route_kind { 0 => "lan", 1 => "ipv6", _ => "ipv4_p2p" }, epoch,
                            );
                            tokio::time::sleep(Duration::from_millis(450)).await;
                            if prom_generation.load(Ordering::Acquire) != active_generation { continue; }
                            let _ = retire_confirmed_viewer_relays(
                                &prom_mux, epoch, peer_addr, false, &prom_cf_slot,
                                &prom_cf_ws_bg_slot, &prom_masque_slot,
                            );
                        }
                    }
                })
                .abort_handle(),
            )
        } else {
            None
        };

        // M3 + P4: Active Disco 3s keepalive + faster-path switch + OS netmon proactive roaming bridge.
        let disco_netmon_handle = {
            let dn_mux = mux_handle.clone();
            let dn_conn = conn.clone();
            let dn_ctrl_tx = out_tx.clone();
            let dn_nat_atomic = local_nat_hint.clone();
            let dn_is_loopback = is_loopback_hub;
            let dn_assist = bgp_assist.clone();
            let dn_path_epoch = path_epoch.clone();
            let dn_probe_rx_slot = probe_rx_slot.clone();
            let mut dn_alt_cands = remote_direct_candidates.clone();
            let dn_seen = seen_remote_direct.clone();
            let dn_cand_book = host_cand_book.clone();
            let dn_local = local_addrs_for_punch.clone();
            let dn_allow_bridge = effective_allow_pure_relay;
            let dn_host_supports_relay_rollback = host_supports_relay_rollback.clone();
            let dn_target_id = opts.target_device_id.clone();
            let dn_same_lan = same_lan_possible;
            Some(
                tokio::spawn(async move {
                    let mut net_rx = qlink_net::netmon::subscribe_network_changes();
                    let mut poll_tick = tokio::time::interval(Duration::from_secs(1));
                    poll_tick.tick().await;
                    let mut disco = qlink_net::disco::DiscoTracker::new(Instant::now());
                    let mut dn_host_rev: u64 = 0;
                    loop {
                        tokio::select! {
                            _ = poll_tick.tick() => {
                                dn_mux.observe_authenticated_quic_progress(&dn_conn.stats());
                                observation.observe(&dn_mux, &dn_conn);
                                {
                                    sync_host_candidates(
                                        &mut dn_alt_cands,
                                        &dn_cand_book,
                                        &dn_seen,
                                        &mut dn_host_rev,
                                    );
                                    let local = dn_local.lock().map(|g| g.clone()).unwrap_or_default();
                                    let lan = (generation.load(Ordering::Acquire) == 0 && dn_same_lan) || same_lan_addrs_possible(&local, &dn_alt_cands);
                                    dn_alt_cands = order_and_filter_direct_candidates(&dn_alt_cands, lan, dn_is_loopback);
                                }
                                let Some(alias) = dn_mux.alias_snapshot() else {
                                    continue;
                                };
                                let PhysicalTarget::Direct(peer) = alias.active else {
                                    disco.clear_active_direct();
                                    continue;
                                };
                                let now = Instant::now();
                                let cur_rtt_ms = dn_conn.rtt().as_secs_f64() * 1000.0;
                                if disco.active_direct() != Some(peer) {
                                    let init_rtt = if cur_rtt_ms.is_finite() && cur_rtt_ms > 0.0 {
                                        cur_rtt_ms
                                    } else {
                                        25.0
                                    };
                                    disco.set_active_direct(peer, init_rtt, now);
                                }
                                disco.observe_quic_rtt(cur_rtt_ms);

                                // Always flush stale queued probe replies BEFORE sending fresh pings
                                // so old packets can never sit in `probe_rx` for 3-6s and poison RTT!
                                if let Ok(mut guard) = dn_probe_rx_slot.try_lock() {
                                    if let Some(rx) = guard.as_mut() {
                                        while let Ok(pkt) = rx.try_recv() {
                                            let _ = disco
                                                .handle_packet(&dn_mux, &probe_key, pkt.from, &pkt.data)
                                                .await;
                                        }
                                    }
                                }

                                let action = disco.poll_due(Instant::now());
                                match action {
                                    qlink_net::disco::DiscoAction::None => {}
                                    qlink_net::disco::DiscoAction::TrustExpired {
                                        stale_addr,
                                        silent_ms,
                                    } => {
                                        // Only fail over to Relay when QUIC itself has also been silent >= 3s
                                        // (protects against UDP probe rate-limiting while QUIC media is healthy).
                                        let quic_silent = alias.last_quic_rx_at.elapsed() >= Duration::from_secs(3);
                                        if dn_allow_bridge && !dn_is_loopback && quic_silent {
                                            if let Some(relay) = dn_mux.trigger_unilateral_relay_rescue() {
                                                let _ = dn_mux
                                                    .register_with_relay(relay.server_addr, relay.session_token)
                                                    .await;
                                                dn_path_epoch.fetch_add(1, Ordering::AcqRel);
                                                let _ = dn_ctrl_tx
                                                    .send(ControlMessage {
                                                        seq: 0,
                                                        ts_ms: now_ms(),
                                                        payload: Some(ControlPayload::RequestIdr(RequestIdr {
                                                            last_received_frame_id: 0,
                                                        })),
                                                    })
                                                    .await;
                                                tracing::warn!(
                                                    stale = %stale_addr,
                                                    silent_ms,
                                                    "P0-1 DiscoTracker TrustExpired: proactively failed over Direct -> Relay"
                                                );
                                            }
                                        }
                                    }
                                    qlink_net::disco::DiscoAction::SendHeartbeat(target) => {
                                        if let Ok(mut guard) = dn_probe_rx_slot.try_lock() {
                                            if let Some(rx) = guard.as_mut() {
                                                while let Ok(pkt) = rx.try_recv() {
                                                    let _ = disco
                                                        .handle_packet(&dn_mux, &probe_key, pkt.from, &pkt.data)
                                                        .await;
                                                }
                                                let _ = disco.send_ping(&dn_mux, &probe_key, target).await;
                                                let wait_ms = (cur_rtt_ms * 1.5).clamp(120.0, 320.0) as u64;
                                                let deadline = tokio::time::Instant::now()
                                                    + Duration::from_millis(wait_ms);
                                                while let Ok(Some(pkt)) =
                                                    tokio::time::timeout_at(deadline, rx.recv()).await
                                                {
                                                    let act = disco
                                                        .handle_packet(&dn_mux, &probe_key, pkt.from, &pkt.data)
                                                        .await;
                                                    if pkt.from == target
                                                        || matches!(act, qlink_net::disco::DiscoAction::ProbeAlternatives)
                                                    {
                                                        break;
                                                    }
                                                }
                                            }
                                        } else {
                                            let _ = disco.send_ping(&dn_mux, &probe_key, target).await;
                                        }
                                    }
                                    qlink_net::disco::DiscoAction::ProbeAlternatives => {
                                        // Never opportunistically probe public WAN/IPv6 while healthy LAN is active.
                                        if qlink_net::disco::is_private_lan_addr(peer)
                                            || dn_alt_cands.len() <= 1
                                        {
                                            continue;
                                        }
                                        if let Ok(mut guard) = dn_probe_rx_slot.try_lock() {
                                            if let Some(rx) = guard.as_mut() {
                                                while let Ok(pkt) = rx.try_recv() {
                                                    let _ = disco
                                                        .handle_packet(&dn_mux, &probe_key, pkt.from, &pkt.data)
                                                        .await;
                                                }
                                                let _ = disco.send_ping(&dn_mux, &probe_key, peer).await;
                                                for &alt in dn_alt_cands.iter().take(4) {
                                                    if alt != peer {
                                                        let _ = disco.send_ping(&dn_mux, &probe_key, alt).await;
                                                    }
                                                }
                                                let probe_wait_ms =
                                                    (cur_rtt_ms * 1.5).clamp(160.0, 350.0) as u64;
                                                let deadline = tokio::time::Instant::now()
                                                    + Duration::from_millis(probe_wait_ms);
                                                while let Ok(Some(pkt)) =
                                                    tokio::time::timeout_at(deadline, rx.recv()).await
                                                {
                                                    if let qlink_net::disco::DiscoAction::SwitchToBetter {
                                                        new_addr: to,
                                                        new_rtt_ms: rtt_ms,
                                                        old_rtt_ms,
                                                    } = disco
                                                        .handle_packet(&dn_mux, &probe_key, pkt.from, &pkt.data)
                                                        .await
                                                    {
                                                        dn_mux.register_known_direct(to);
                                                        let ep = dn_mux.switch_alias_with_dual_send(
                                                            PhysicalTarget::Direct(to),
                                                            Duration::from_millis(200),
                                                        );
                                                        let route_kind = match to {
                                                            SocketAddr::V4(v4)
                                                                if v4.ip().is_private()
                                                                    || v4.ip().is_loopback() => 0,
                                                            SocketAddr::V6(_) => 1,
                                                            SocketAddr::V4(_) => 2,
                                                        };
                                                        let _ = dn_ctrl_tx
                                                            .send(ControlMessage {
                                                                seq: 0,
                                                                ts_ms: now_ms(),
                                                                payload: Some(ControlPayload::SwitchPath(
                                                                    SwitchPath {
                                                                        epoch: ep,
                                                                        route_kind,
                                                                        peer_addr: to.to_string(),
                                                                        overlap_ms: 200,
                                                                    },
                                                                )),
                                                            })
                                                            .await;
                                                        let _ = dn_ctrl_tx
                                                            .send(ControlMessage {
                                                                seq: 0,
                                                                ts_ms: now_ms(),
                                                                payload: Some(ControlPayload::RequestIdr(
                                                                    RequestIdr {
                                                                        last_received_frame_id: 0,
                                                                    },
                                                                )),
                                                            })
                                                            .await;
                                                        dn_path_epoch.fetch_add(1, Ordering::AcqRel);
                                                        tracing::info!(
                                                            to = %to,
                                                            rtt_ms,
                                                            old_rtt_ms,
                                                            route_kind,
                                                            "P4 DiscoTracker auto-switched to verified faster direct path"
                                                        );
                                                        break;
                                                    }
                                                }
                                            }
                                        }
                                    }
                                    qlink_net::disco::DiscoAction::SwitchToBetter { .. } => {}
                                }
                            }
                            Ok(ev) = net_rx.recv() => {
                                if dn_is_loopback {
                                    continue;
                                }
                                tracing::info!(
                                    seq = ev.seq,
                                    ?ev.source,
                                    "Viewer netmon: network interface changed; rebinding UDP socket & arming 1.2s handover watchdog"
                                );
                                let current_generation = advance_candidate_generation(&generation, &dn_seen);
                                disco = qlink_net::disco::DiscoTracker::new(Instant::now());
                                // Remote public endpoints can survive a local interface change.
                                // Re-evaluate private endpoints against the new local network.
                                {
                                    let snap = dn_cand_book
                                        .lock()
                                        .unwrap_or_else(|e| e.into_inner())
                                        .snapshot();
                                    if snap.is_empty() {
                                        dn_alt_cands.clone_from(&initial_direct);
                                    } else {
                                        dn_alt_cands = snap;
                                    }
                                }
                                dn_nat_atomic.store(0, Ordering::Relaxed);
                                clear_peer_birthday_cooldown(&dn_target_id);
                                // Purge stale pre-handover direct peer addresses and rebind a fresh
                                // UDP socket onto the newly active OS network interface (matching Host).
                                dn_mux.clear_known_direct();
                                match dn_mux.rebind_sockets_for_handover() {
                                    Ok(new_local) => {
                                        tracing::info!(%new_local, "Viewer netmon: rebound fresh UDP socket for interface handover");
                                    }
                                    Err(e) => {
                                        tracing::warn!(error = %e, "Viewer netmon: failed to rebind UDP socket on handover");
                                    }
                                }
                                let _ = dn_mux.enable_tun_bypass();
                                if let Some(ref assist) = dn_assist {
                                    assist.force_activate_for(Duration::from_secs(5));
                                }
                                // P4: Proactive 4G/5G <-> Wi-Fi make-before-break bridge!
                                if let Some(alias) = dn_mux.alias_snapshot() {
                                    if let Some(relay) = alias.armed_relay {
                                        for _ in 0..2 {
                                            let _ = dn_mux
                                                .register_with_relay(relay.server_addr, relay.session_token)
                                                .await;
                                        }
                                        if dn_allow_bridge && matches!(alias.active, PhysicalTarget::Direct(_)) {
                                            let target = PhysicalTarget::UdpRelay(relay);
                                            let ep = dn_mux.switch_alias_with_dual_send(
                                                target.clone(),
                                                Duration::from_millis(250),
                                            );
                                            dn_path_epoch.fetch_add(1, Ordering::AcqRel);
                                            if let Some(sw) = build_relay_rollback_switch_path(
                                                dn_host_supports_relay_rollback.load(Ordering::Acquire),
                                                ep,
                                                &target,
                                                250,
                                            ) {
                                                let _ = dn_ctrl_tx
                                                    .send(ControlMessage {
                                                        seq: 0,
                                                        ts_ms: now_ms(),
                                                        payload: Some(ControlPayload::SwitchPath(sw)),
                                                    })
                                                    .await;
                                            }
                                            tracing::info!(
                                                epoch = ep,
                                                "P4 Proactive roaming bridge: switched Direct -> Aliyun UDP Relay during interface handoff"
                                            );
                                        }
                                    }
                                }
                                let (fresh_cands, _) =
                                    gather_instant_candidates(dn_mux.local_addr().port());
                                let raw_addrs: Vec<String> =
                                    fresh_cands.into_iter().map(|c| c.addr).collect();
                                if let Ok(mut local) = dn_local.lock() {
                                    local.clone_from(&raw_addrs);
                                }
                                ready_tx.send_replace(current_generation);
                                let addrs = filter_routable_punch_addrs(
                                    &raw_addrs,
                                    dn_mux.relay_observed_addr(),
                                    false,
                                    dn_is_loopback,
                                );
                                let _ = dn_ctrl_tx
                                    .send(ControlMessage {
                                        seq: 0,
                                        ts_ms: now_ms(),
                                        payload: Some(ControlPayload::CandidateUpdate(
                                            CandidateUpdate {
                                                addrs: addrs.clone(),
                                                nat_hint: dn_nat_atomic.load(Ordering::Relaxed),
                                                network_changed: true,
                                                generation: current_generation,
                                            },
                                        )),
                                    })
                                    .await;
                                let _ = dn_ctrl_tx
                                    .send(ControlMessage {
                                        seq: 0,
                                        ts_ms: now_ms(),
                                        payload: Some(ControlPayload::PunchSync(PunchSync {
                                            round_id: ev.seq,
                                            allow_birthday: false,
                                            fresh_addrs: addrs,
                                            sender_nat_hint: dn_nat_atomic.load(Ordering::Relaxed),
                                            peer_birthday_role: 0,
                                            round_seed: rand::random::<u64>().max(1),
                                        })),
                                    })
                                    .await;
                                let _ = dn_ctrl_tx
                                    .send(ControlMessage {
                                        seq: 0,
                                        ts_ms: now_ms(),
                                        payload: Some(ControlPayload::RequestIdr(RequestIdr {
                                            last_received_frame_id: 0,
                                        })),
                                    })
                                    .await;
                                // Fast 1.2s handover liveness watchdog: if 0 QUIC packets arrive on
                                // the rebound socket within 1200ms, close the dead QUIC immediately!
                                let wd_conn = dn_conn.clone();
                                let watchdog_generation = generation.clone();
                                let before_rx = qlink_net::mux::authenticated_quic_frame_count(&wd_conn.stats());
                                tokio::spawn(async move {
                                    tokio::time::sleep(Duration::from_millis(1200)).await;
                                    if watchdog_generation.load(Ordering::Acquire) == current_generation
                                        && wd_conn.close_reason().is_none()
                                        && qlink_net::mux::authenticated_quic_frame_count(&wd_conn.stats()) == before_rx
                                    {
                                        tracing::warn!(
                                            "Viewer netmon: no authenticated QUIC frame progress 1.2s after interface switch; closing stale QUIC for reconnect"
                                        );
                                        wd_conn.close(2u32.into(), b"network handover fast reconnect");
                                    }
                                });
                            }
                        }
                    }
                })
                .abort_handle(),
            )
        };

        cf_ws_drop_guard.active = false;
        setup_guard.finish();
        Ok(Self {
            _attempt: None,
            session_id,
            path: won,
            conn,
            _endpoint: endpoint,
            _mux: mux_handle,
            _ws_pump: ws_pump_handle,
            _cf_relay: cf_relay_slot,
            _cf_ws_bg: cf_ws_bg_slot,
            _masque_relay: masque_relay_slot,
            _bg_promoter: bg_promoter_handle,
            _disco_netmon: disco_netmon_handle,
            _assist_pump: assist_pump_handle,
            _portmap_lease: viewer_portmap_lease,
            _qlog: qlog_handle,
            bgp_assist,
            assist_relay_backup: resolved_grant_relay,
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
            touch_seq: AtomicU32::new(1),
            pending_click_pos: Mutex::new(None),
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

    /// Live atomic counter for external (JNI/Swift) decoder queue drops in 3-domain telemetry.
    pub fn local_drop_counter(&self) -> Arc<AtomicU32> {
        self.external_local_drops.clone()
    }

    /// Returns a live atomic handle for reporting mobile thermal level (`0..=3`) in `TelemetryFeedback`.
    pub fn thermal_level_handle(&self) -> Arc<AtomicU32> {
        self.thermal_level.clone()
    }

    /// Shared 10us-resolution segmented latency tracker (also fed by Viewer decoder & presenter).
    pub fn latency_tracker(&self) -> Arc<Mutex<SegmentedLatencyTracker>> {
        self.latency.clone()
    }

    pub fn mux_handle(&self) -> MuxHandle {
        self._mux.clone()
    }

    /// True ONLY when the user explicitly opted into "中转优化辅助" AND the `0x06` BGP side-channel
    /// is actively mirroring packets on a currently degraded Direct P2P link right now.
    pub fn is_bgp_assist_active(&self) -> bool {
        self.bgp_assist.as_ref().is_some_and(|a| a.is_active())
    }

    /// Live hot-toggle for "使用中转改善网络" (`0x06` BGP Assist side-channel) with 0ms disconnect.
    pub fn set_bgp_assist_opt_in(&self, enabled: bool) {
        if let Some(ref assist) = self.bgp_assist {
            assist.set_user_opt_in(enabled);
        }
        if !self.current_route_live().is_relay() {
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

    /// Live physical route classification reflecting real-time Relay <-> P2P hot promotion/rescue.
    pub fn current_route_live(&self) -> RouteKind {
        let Some(alias) = self._mux.alias_snapshot() else {
            return self.path.route;
        };
        match alias.active {
            PhysicalTarget::UdpRelay(_)
            | PhysicalTarget::WsRelay
            | PhysicalTarget::MasqueRelay => RouteKind::RelayBackup,
            PhysicalTarget::Direct(sa) => match sa {
                SocketAddr::V4(v4) if v4.ip().is_private() || v4.ip().is_loopback() => {
                    RouteKind::LanDirect
                }
                SocketAddr::V6(v6) if qlink_net::nic::is_public_v6(*v6.ip()) => {
                    RouteKind::Ipv6Direct
                }
                SocketAddr::V6(_) => RouteKind::LanDirect,
                SocketAddr::V4(_) => RouteKind::Ipv4P2p,
            },
        }
    }

    /// Accurate live HUD route label (no "免费" clutter; never falsely claims "中转辅助" when direct!).
    pub fn current_route_label(&self) -> String {
        let live = self.current_route_live();
        if live.is_relay() {
            live.label().to_string()
        } else if self.is_bgp_assist_active() {
            format!("{} · 中转辅助", live.label())
        } else {
            live.label().to_string()
        }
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
                SocketAddr::V6(_) => 1,
                SocketAddr::V4(_) => 2,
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
        let lan_ack_profile = local_default_ack_profile(true);
        let client_cfg = identity.quic_client_config_with_mtu_and_profile(
            None,
            initial_mtu,
            lan_ack_profile,
        )?;
        let runtime = quinn::default_runtime().ok_or_else(|| anyhow!("no async runtime"))?;
        let mut ep_cfg = qlink_net::mux::mux_endpoint_config();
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
        let session_id = format!("lan-direct-{}", now_ms());
        let qlog_handle = spawn_qlog_sampler(&conn, "viewer-lan", &session_id, lan_ack_profile);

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
        let (video_tx, video_rx) = qlink_media::pipeline::frame_queue::<ReconstructedFrame>(4);
        let (audio_tx, audio_rx) = mpsc::channel::<AudioDatagram>(8);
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
            decoder.set_ltr_enabled(viewer_ltr_enabled());
            decoder.set_require_explicit_ltr_flag(true);
            let mono_origin = Instant::now();
            let mut tick = tokio::time::interval(Duration::from_millis(10));
            let mut last_idr_req = Instant::now();
            let mut last_frame_id: u32 = 0;

            let _ = fb_tx.try_send(ControlMessage {
                seq: 0,
                ts_ms: now_ms(),
                payload: Some(ControlPayload::RequestIdr(RequestIdr {
                    last_received_frame_id: 0,
                })),
            });

            loop {
                tokio::select! {
                    dg = dg_conn.read_datagram() => {
                        let Ok(bytes) = dg else { break; };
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
                            if matches!(
                                video_tx.push(frame, keyframe),
                                qlink_media::pipeline::PushOutcome::Closed
                            ) {
                                return;
                            }
                        }
                    }
                    _ = tick.tick() => {
                        decoder.set_rtt_ms(dg_conn.rtt().as_secs_f64() * 1000.0);
                        decoder.set_ltr_enabled(viewer_ltr_enabled());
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
                            if matches!(
                                video_tx.push(frame, keyframe),
                                qlink_media::pipeline::PushOutcome::Closed
                            ) {
                                return;
                            }
                        }
                    }
                }
            }
        });

        let rtt_ms = conn.rtt().as_secs_f64() * 1000.0;
        Ok(Self {
            session_id,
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
            _cf_ws_bg: Arc::new(Mutex::new(None)),
            _masque_relay: Arc::new(Mutex::new(None)),
            _bg_promoter: None,
            _disco_netmon: None,
            _assist_pump: None,
            _portmap_lease: Arc::new(Mutex::new(None)),
            _qlog: qlog_handle,
            bgp_assist: None,
            assist_relay_backup: None,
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
            _attempt: None,
            external_local_drops: Arc::new(AtomicU32::new(0)),
            thermal_level: Arc::new(AtomicU32::new(0)),
            seq: AtomicU64::new(1),
            mouse_seq: AtomicU32::new(1),
            input_seq: AtomicU32::new(1),
            rel_seq: AtomicU32::new(1),
            wheel_seq: AtomicU32::new(1),
            touch_seq: AtomicU32::new(1),
            pending_click_pos: Mutex::new(None),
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
        if let Some(ref assist) = self.bgp_assist {
            assist.mirror_datagram_if_active(&pkt);
        }
        self.conn.send_datagram(pkt)?;
        Ok(())
    }

    /// Sends a 9-byte 0-RTT unreliable sub-detent wheel datagram (`0x26`) preserving raw `i16` trackpad deltas.
    pub fn send_wheel_fast(&self, dx: i16, dy: i16) -> Result<()> {
        let seq = Self::next_nonzero(&self.wheel_seq);
        let pkt = FastWheelDatagram { seq, dx, dy }.encode();
        if let Some(ref assist) = self.bgp_assist {
            assist.mirror_datagram_if_active(&pkt);
        }
        self.conn.send_datagram(pkt)?;
        Ok(())
    }

    /// Sends a 0-RTT native multi-touch frame datagram (`0x2A`, up to 5 contacts) for Windows `InjectTouchInput`.
    pub fn send_touch_fast(&self, contacts: Vec<qlink_proto::media::TouchContact>) -> Result<()> {
        if contacts.is_empty() {
            return Ok(());
        }
        let seq = Self::next_nonzero(&self.touch_seq);
        let pkt = qlink_proto::media::FastTouchDatagram { seq, contacts }.encode();
        if let Some(ref assist) = self.bgp_assist {
            assist.mirror_datagram_if_active(&pkt);
        }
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
        if let Some(ref assist) = self.bgp_assist {
            assist.mirror_datagram_if_active(&pkt);
        }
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
                    let encoded = dg.encode();
                    if let Some(ref assist) = self.bgp_assist {
                        assist.mirror_datagram_if_active(&encoded);
                    }
                    let _ = self.conn.send_datagram(encoded);
                }
                Some(InputKind::MouseAbs(ref m)) => {
                    if m.x.is_finite() && m.y.is_finite() {
                        if let Ok(mut g) = self.pending_click_pos.lock() {
                            *g = Some((Instant::now(), m.x.clamp(0.0, 1.0), m.y.clamp(0.0, 1.0)));
                        }
                    }
                }
                Some(InputKind::MouseButton(ref mut b)) => {
                    let seq = Self::next_nonzero(&self.input_seq);
                    b.input_seq = seq;
                    let click_pos = self.pending_click_pos.lock().ok().and_then(|mut g| {
                        g.take()
                            .filter(|(ts, _, _)| ts.elapsed() < Duration::from_millis(250))
                            .map(|(_, x, y)| (x, y))
                    });
                    let dg = FastDiscreteInputDatagram::mouse_button_at(seq, b.button, b.pressed, click_pos);
                    let encoded = dg.encode();
                    if let Some(ref assist) = self.bgp_assist {
                        assist.mirror_datagram_if_active(&encoded);
                    }
                    let _ = self.conn.send_datagram(encoded);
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

async fn derive_hub_stun_addrs(hub_ws_url: &str) -> (Option<SocketAddr>, Vec<SocketAddr>) {
    let Some(without_scheme) = hub_ws_url
        .trim()
        .strip_prefix("wss://")
        .or_else(|| hub_ws_url.trim().strip_prefix("ws://"))
        .or_else(|| hub_ws_url.trim().strip_prefix("https://"))
        .or_else(|| hub_ws_url.trim().strip_prefix("http://"))
    else {
        return (None, Vec::new());
    };
    let Some(authority) = without_scheme.split('/').next().map(str::trim) else {
        return (None, Vec::new());
    };
    if authority.is_empty() {
        return (None, Vec::new());
    }
    let host = if let Some(rest) = authority.strip_prefix('[') {
        match rest.split(']').next().map(str::trim) {
            Some(h) if !h.is_empty() => h,
            _ => return (None, Vec::new()),
        }
    } else {
        match authority.split(':').next().map(str::trim) {
            Some(h) if !h.is_empty() => h,
            _ => return (None, Vec::new()),
        }
    };
    if let Ok(ip) = host.parse::<std::net::IpAddr>() {
        return (Some(SocketAddr::new(ip, 3478)), Vec::new());
    }
    let Ok(Ok(resolved)) = tokio::time::timeout(
        Duration::from_millis(500),
        tokio::net::lookup_host((host, 3478)),
    )
    .await
    else {
        return (None, Vec::new());
    };
    let mut v4 = None;
    let mut v6 = None;
    for sa in resolved {
        if sa.is_ipv4() && v4.is_none() {
            v4 = Some(sa);
        } else if sa.is_ipv6() && v6.is_none() {
            v6 = Some(sa);
        }
    }
    match (v4, v6) {
        (Some(a4), Some(a6)) => (Some(a4), vec![a6]),
        (Some(a4), None) => (Some(a4), Vec::new()),
        (None, Some(a6)) => (Some(a6), Vec::new()),
        (None, None) => (None, Vec::new()),
    }
}

fn spawn_audio_v2_reader(conn: quinn::Connection, tx: mpsc::Sender<AudioDatagram>) {
    tokio::spawn(async move {
        let Ok((mut send, mut recv)) = conn.open_bi().await else {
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
                qlink_proto::media::AudioPacketHeader::decode(bytes::Bytes::from(buf))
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

fn is_allowed_direct_target(sa: SocketAddr, allow_private_lan: bool, allow_loopback: bool) -> bool {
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

fn same_lan_addrs_possible(local_raw: &[String], remote: &[SocketAddr]) -> bool {
    let mut local_v4_24: Vec<[u8; 3]> = Vec::new();
    let mut local_has_ula_v6 = false;
    for s in local_raw {
        match s.parse::<SocketAddr>() {
            Ok(SocketAddr::V4(v4)) if v4.ip().is_private() => {
                let o = v4.ip().octets();
                local_v4_24.push([o[0], o[1], o[2]]);
            }
            Ok(SocketAddr::V6(v6))
                if !qlink_net::nic::is_public_v6(*v6.ip())
                    && !v6.ip().is_loopback()
                    && (v6.ip().segments()[0] & 0xffc0) != 0xfe80 =>
            {
                local_has_ula_v6 = true;
            }
            _ => {}
        }
    }
    if local_v4_24.is_empty() && !local_has_ula_v6 {
        return false;
    }
    for &sa in remote {
        match sa {
            SocketAddr::V4(v4) if v4.ip().is_private() => {
                let o = v4.ip().octets();
                if local_v4_24.contains(&[o[0], o[1], o[2]]) {
                    return true;
                }
            }
            SocketAddr::V6(v6)
                if local_has_ula_v6
                    && !qlink_net::nic::is_public_v6(*v6.ip())
                    && !v6.ip().is_loopback()
                    && (v6.ip().segments()[0] & 0xffc0) != 0xfe80 =>
            {
                return true;
            }
            _ => {}
        }
    }
    false
}

fn is_public_direct_addr(sa: SocketAddr) -> bool {
    match sa {
        SocketAddr::V4(v4) => qlink_net::upnp::is_routable_public_v4(*v4.ip()),
        SocketAddr::V6(v6) => qlink_net::nic::is_public_v6(*v6.ip()),
    }
}

/// Stratified Host candidate book separating public endpoints from private/LAN endpoints
/// with monotonic Host generation tracking so Host network handovers purge stale IPs cleanly.
#[derive(Default, Clone, Debug)]
struct HostCandidateBook {
    public_addrs: Vec<SocketAddr>,
    lan_addrs: Vec<SocketAddr>,
    generation: u64,
    revision: u64,
}

impl HostCandidateBook {
    fn from_initial(addrs: &[SocketAddr]) -> Self {
        let mut book = Self::default();
        for &sa in addrs {
            book.push_addr(sa);
        }
        book
    }

    fn push_addr(&mut self, sa: SocketAddr) {
        let dst = if is_public_direct_addr(sa) {
            &mut self.public_addrs
        } else {
            &mut self.lan_addrs
        };
        if !dst.contains(&sa) {
            dst.push(sa);
        }
    }

    /// Applies an inbound Host `CandidateUpdate`.
    /// Returns `(accepted, reset_seen)` where `reset_seen` is true ONLY on a real Host handover
    /// (`cu.network_changed || strictly_newer`), never on steady-state `network_changed: false` echoes.
    fn apply_host_update(&mut self, cu: &CandidateUpdate) -> (bool, bool) {
        if cu.generation < self.generation {
            return (false, false);
        }
        let strictly_newer = cu.generation > self.generation;
        if strictly_newer {
            self.generation = cu.generation;
        }
        let parsed: Vec<SocketAddr> = cu
            .addrs
            .iter()
            .filter_map(|s| s.parse::<SocketAddr>().ok())
            .collect();
        let reset_seen = cu.network_changed || strictly_newer;
        if reset_seen {
            self.public_addrs.clear();
            self.lan_addrs.clear();
            self.revision = self.revision.saturating_add(1);
        }
        for sa in parsed {
            self.push_addr(sa);
        }
        (true, reset_seen)
    }

    fn snapshot(&self) -> Vec<SocketAddr> {
        let mut out = Vec::with_capacity(self.public_addrs.len() + self.lan_addrs.len());
        out.extend_from_slice(&self.public_addrs);
        out.extend_from_slice(&self.lan_addrs);
        out
    }
}

fn sync_host_candidates(
    known: &mut Vec<SocketAddr>,
    book: &Mutex<HostCandidateBook>,
    discovered: &Mutex<Vec<SocketAddr>>,
    last_host_rev: &mut u64,
) {
    if let Ok(guard) = book.lock() {
        if guard.revision > *last_host_rev {
            *last_host_rev = guard.revision;
            *known = guard.snapshot();
        } else {
            for addr in guard.snapshot() {
                if !known.contains(&addr) {
                    known.push(addr);
                }
            }
        }
    }
    merge_trickled(known, discovered);
}

fn rollback_route_kind(target: &PhysicalTarget) -> u32 {
    match target {
        PhysicalTarget::UdpRelay(_) => 3,
        PhysicalTarget::WsRelay => 4,
        PhysicalTarget::MasqueRelay => 5,
        PhysicalTarget::Direct(_) => 3,
    }
}

/// Gates wire `SwitchPath(route_kind >= 3)` Relay rollbacks on Host's negotiated
/// `HostStatus.supports_relay_rollback` flag so `<= v2.2.9` Hosts never misinterpret
/// `route_kind >= 3` as a Direct IPv4 switch.
fn build_relay_rollback_switch_path(
    host_supports_relay_rollback: bool,
    epoch: u64,
    target: &PhysicalTarget,
    overlap_ms: u32,
) -> Option<SwitchPath> {
    if !host_supports_relay_rollback {
        return None;
    }
    Some(SwitchPath {
        epoch,
        route_kind: rollback_route_kind(target),
        peer_addr: String::new(),
        overlap_ms,
    })
}

/// Confirms a Relay -> Direct switch once inbound Direct traffic is verified AND either:
/// - Host explicitly returned `SwitchPathAck` for `(epoch, route_kind)` (works immediately even on
///   a static 0-fps desktop), OR
/// - a legacy peer (`<= v2.2.7`) has sustained inbound QUIC packets past `rescue_guard_until`.
fn is_direct_switch_confirmed(
    direct_confirmed: bool,
    acked: bool,
    now: Instant,
    rescue_guard_until: Instant,
    last_direct_proof_at: Instant,
) -> bool {
    direct_confirmed
        && (acked || (now >= rescue_guard_until && last_direct_proof_at >= rescue_guard_until))
}

fn merge_trickled(known: &mut Vec<SocketAddr>, discovered: &Mutex<Vec<SocketAddr>>) {
    if let Ok(addrs) = discovered.lock() {
        for &addr in addrs.iter() {
            if !known.contains(&addr) {
                known.push(addr);
            }
        }
    }
}

fn advance_candidate_generation(generation: &AtomicU64, seen: &Mutex<Vec<SocketAddr>>) -> u64 {
    // Serialize invalidation with the signaling writer. Do not retain a growing
    // history of previous networks across a long-lived mobile session.
    let mut guard = seen.lock().unwrap_or_else(|e| e.into_inner());
    guard.clear();
    generation.fetch_add(1, Ordering::AcqRel) + 1
}

async fn direct_candidate_snapshot(
    known: &mut Vec<SocketAddr>,
    discovered: &Mutex<Vec<SocketAddr>>,
    local: &Mutex<Vec<String>>,
    same_lan: bool,
    loopback: bool,
    deadline: Instant,
) -> (Vec<String>, bool, Vec<SocketAddr>) {
    loop {
        merge_trickled(known, discovered);
        let local_raw = local.lock().map(|g| g.clone()).unwrap_or_default();
        let lan = same_lan || same_lan_addrs_possible(&local_raw, known);
        let usable = order_and_filter_direct_candidates(known, lan, loopback);
        let remaining = deadline.saturating_duration_since(Instant::now());
        if !usable.is_empty() || remaining.is_zero() {
            return (local_raw, lan, usable);
        }
        tokio::time::sleep(remaining.min(Duration::from_millis(50))).await;
    }
}

#[inline]
fn should_arm_assist_udp_bootstrap(
    effective_allow_pure_relay: bool,
    has_edge_free_relay: bool,
    force_relay: bool,
    tools_only: bool,
    udp_legacy_allowed: bool,
    has_valid_udp_grant: bool,
) -> bool {
    !effective_allow_pure_relay
        && !has_edge_free_relay
        && !force_relay
        && !tools_only
        && udp_legacy_allowed
        && has_valid_udp_grant
}

#[allow(clippy::too_many_arguments)]
fn compute_viewer_effective_grace(
    p2p_grace: Duration,
    force_relay: bool,
    effective_allow_pure_relay: bool,
    has_edge_free_relay: bool,
    edge_or_masque_connected: bool,
    safe_mode_plan1: bool,
    no_v6_sym: bool,
    on_hotspot: bool,
    has_full_udp_relay: bool,
    has_assist_udp_bootstrap: bool,
    cellular: bool,
) -> Duration {
    if p2p_grace.is_zero() {
        Duration::ZERO
    } else if !force_relay && has_edge_free_relay {
        // Full Two-Round × 5-Attempt (1.2s Round 1 + 1.8s Round 2 = 3.0s) before CF escalation.
        p2p_grace.min(TWO_ROUND_DEFAULT_BUDGET)
    } else if edge_or_masque_connected && !force_relay {
        if safe_mode_plan1 {
            p2p_grace.min(Duration::from_millis(800))
        } else if no_v6_sym {
            p2p_grace.min(Duration::from_millis(180))
        } else {
            p2p_grace.min(Duration::from_millis(350))
        }
    } else if !force_relay && has_full_udp_relay && (no_v6_sym || on_hotspot) {
        p2p_grace.min(Duration::from_millis(320))
    } else if !force_relay && has_full_udp_relay {
        p2p_grace.min(Duration::from_millis(850))
    } else if has_assist_udp_bootstrap {
        p2p_grace.min(Duration::from_millis(if cellular { 1100 } else { 900 }))
    } else if !effective_allow_pure_relay && !force_relay {
        p2p_grace.max(Duration::from_millis(6500))
    } else {
        p2p_grace
    }
}

#[cfg(test)]
mod late_candidate_tests {
    use super::*;

    #[test]
    fn connect_recovery_classifies_terminal_before_transient() {
        for message in ["权限拒绝: timeout", "中转服务维护中，暂不可用", "device offline",
                        "host rejected", "不能远程控制本机设备", "一对一控制中"] {
            assert!(!classify_connect_retry(message, false), "unexpected retry: {message}");
        }
        for message in ["信令连接已关闭", "timed out", "直连建立失败，等待边缘中转升级", "QUIC handshake"] {
            assert!(classify_connect_retry(message, false), "missed retry: {message}");
            assert!(!classify_connect_retry(message, true), "explicit terminal outcome must win");
        }
        let error = connect_failure(anyhow!("network timeout"), true);
        assert!(viewer_connect_failure_retryable(&error));
        assert_eq!(error.to_string(), "network timeout");
        assert!(!viewer_connect_failure_retryable(&connect_failure(anyhow!("expired"), false)));
    }

    #[tokio::test]
    async fn cancelled_connect_setup_aborts_background_work() {
        let mut guard = ConnectSetupGuard::default();
        let task = tokio::spawn(std::future::pending::<()>());
        guard.track(&task.abort_handle());
        drop(guard);
        assert!(task.await.unwrap_err().is_cancelled());
    }

    #[test]
    fn tools_only_never_arms_aliyun_assist_udp_bootstrap_or_clamps_p2p_grace() {
        // File/tools channel with pure relay OFF and no CF edge relay:
        // must NEVER arm 0x03 UDP bootstrap and must keep full >=6500ms P2P grace (not 900ms).
        let tools_bootstrap = should_arm_assist_udp_bootstrap(false, false, false, true, true, true);
        assert!(
            !tools_bootstrap,
            "tools_only must disable 0x03 Aliyun assist UDP bootstrap"
        );
        let tools_grace = compute_viewer_effective_grace(
            Duration::from_millis(3000),
            false,
            false,
            false,
            false,
            false,
            false,
            false,
            false,
            tools_bootstrap,
            false,
        );
        assert_eq!(
            tools_grace,
            Duration::from_millis(6500),
            "tools_only without bootstrap must not clamp effective_grace to 900ms"
        );

        // Normal remote-desktop session under the same conditions still uses 0x03 bootstrap + 900ms grace.
        let normal_bootstrap =
            should_arm_assist_udp_bootstrap(false, false, false, false, true, true);
        assert!(normal_bootstrap);
        let normal_grace = compute_viewer_effective_grace(
            Duration::from_millis(3000),
            false,
            false,
            false,
            false,
            false,
            false,
            false,
            false,
            normal_bootstrap,
            false,
        );
        assert_eq!(normal_grace, Duration::from_millis(900));
    }

    #[tokio::test]
    async fn final_attempt_waits_for_a_usable_address_and_obeys_deadline() {
        let observed = Mutex::new(vec!["192.168.2.10:4000".parse().unwrap()]);
        let local = Mutex::new(Vec::new());
        let mut known = Vec::new();
        let (_, _, initial) = direct_candidate_snapshot(
            &mut known, &observed, &local, false, false, Instant::now(),
        ).await;
        assert!(initial.is_empty());
        let late: SocketAddr = "[2606:4700:4700::1111]:4532".parse().unwrap();
        let (snapshot, _) = tokio::join!(
            direct_candidate_snapshot(
                &mut known, &observed, &local, false, false,
                Instant::now() + Duration::from_secs(1),
            ),
            async {
                tokio::task::yield_now().await;
                observed.lock().unwrap().push(late);
            }
        );
        assert_eq!(snapshot.2, vec![late]);
    }

    #[test]
    fn late_candidates_are_refreshed_without_duplicates_or_bypassing_filters() {
        let observed = Mutex::new(Vec::new());
        let mut known = Vec::new();
        merge_trickled(&mut known, &observed);
        assert!(known.is_empty());
        let lan: SocketAddr = "192.168.2.10:4000".parse().unwrap();
        let v6: SocketAddr = "[2606:4700:4700::1111]:4532".parse().unwrap();
        observed.lock().unwrap().extend([lan, v6, v6]);
        merge_trickled(&mut known, &observed);
        merge_trickled(&mut known, &observed);
        assert_eq!(known, vec![lan, v6]);
        assert_eq!(order_and_filter_direct_candidates(&known, false, false), vec![v6]);
    }

    #[test]
    fn handover_ignores_delayed_candidates_from_previous_generation() {
        let old: SocketAddr = "203.0.113.10:4000".parse().unwrap();
        let fresh: SocketAddr = "198.51.100.20:4000".parse().unwrap();
        let seen = Mutex::new(vec![old]);
        let generation = AtomicU64::new(0);
        assert_eq!(advance_candidate_generation(&generation, &seen), 1);
        seen.lock().unwrap().push(fresh);
        let mut known = Vec::new();

        merge_trickled(&mut known, &seen);

        assert_eq!(known, vec![fresh]);
    }

    #[test]
    fn multi_round_handover_stratifies_and_purges_stale_host_and_viewer_candidates() {
        let init_lan: SocketAddr = "192.168.1.50:5000".parse().unwrap();
        let init_pub: SocketAddr = "1.1.1.10:5000".parse().unwrap();
        let book = Mutex::new(HostCandidateBook::from_initial(&[init_lan, init_pub]));
        let seen = Mutex::new(Vec::<SocketAddr>::new());
        let viewer_gen = AtomicU64::new(0);
        let mut known = book.lock().unwrap().snapshot();
        let mut last_host_gen = 0u64;

        // Public candidates are stratified before LAN candidates.
        assert_eq!(known, vec![init_pub, init_lan]);

        // Simulate 10 rounds of Wi-Fi <-> 5G handover on both sides with out-of-order stale updates.
        for round in 1u64..=10 {
            let vgen = advance_candidate_generation(&viewer_gen, &seen);
            assert_eq!(vgen, round);
            let new_pub: SocketAddr = format!("8.8.4.{}:{}", 10 + round, 4000 + round)
                .parse()
                .unwrap();
            let new_lan: SocketAddr = format!("10.0.{}.20:{}", round, 5000 + round)
                .parse()
                .unwrap();
            let (accepted, reset_seen) = book.lock().unwrap().apply_host_update(&CandidateUpdate {
                addrs: vec![new_lan.to_string(), new_pub.to_string()],
                nat_hint: 0,
                network_changed: true,
                generation: round,
            });
            assert!(accepted && reset_seen);

            // Delayed packet from previous generation (including generation 0 once peer is tagged)
            // must be rejected and never pollute table.
            let stale_pub: SocketAddr = format!("9.9.9.{}:9999", round).parse().unwrap();
            let (rejected, rej_reset) = book.lock().unwrap().apply_host_update(&CandidateUpdate {
                addrs: vec![stale_pub.to_string()],
                nat_hint: 0,
                network_changed: true,
                generation: round - 1,
            });
            assert!(!rejected && !rej_reset, "stale host CandidateUpdate must be rejected");

            sync_host_candidates(&mut known, &book, &seen, &mut last_host_gen);
            assert_eq!(last_host_gen, round);
            assert_eq!(known, vec![new_pub, new_lan]);
            assert!(!known.contains(&init_pub));
            assert!(!known.contains(&stale_pub));
        }
    }

    #[test]
    fn host_candidate_book_preserves_trickled_on_steady_echo_and_purges_legacy_gen0_handover() {
        let init_pub: SocketAddr = "1.1.1.10:5000".parse().unwrap();
        let trickled_pub: SocketAddr = "198.51.100.77:6000".parse().unwrap();
        let book = Mutex::new(HostCandidateBook::from_initial(&[init_pub]));
        let seen = Mutex::new(vec![trickled_pub]);
        let mut known = vec![init_pub, trickled_pub];
        let mut last_host_rev = 0u64;

        // Case 1: Legacy peer (`generation == 0`) with `network_changed: true` MUST bump revision
        // and purge stale pre-handover candidates from `known`!
        let legacy_new: SocketAddr = "203.0.113.42:5555".parse().unwrap();
        let (accepted, reset_seen) = book.lock().unwrap().apply_host_update(&CandidateUpdate {
            addrs: vec![legacy_new.to_string()],
            nat_hint: 0,
            network_changed: true,
            generation: 0,
        });
        assert!(accepted && reset_seen);
        seen.lock().unwrap().clear();
        sync_host_candidates(&mut known, &book, &seen, &mut last_host_rev);
        assert_eq!(last_host_rev, 1);
        assert_eq!(known, vec![legacy_new]);
        assert!(!known.contains(&init_pub), "stale pre-handover IP must be purged on legacy gen=0 handover");

        // Case 2: Upgrade to generation 2 handover, then receive a steady-state `network_changed: false`
        // echo on the same generation 2 -> MUST NOT reset `seen` or wipe trickled candidates!
        let gen2_pub: SocketAddr = "203.0.113.99:5556".parse().unwrap();
        let (acc2, reset2) = book.lock().unwrap().apply_host_update(&CandidateUpdate {
            addrs: vec![gen2_pub.to_string()],
            nat_hint: 0,
            network_changed: true,
            generation: 2,
        });
        assert!(acc2 && reset2);
        sync_host_candidates(&mut known, &book, &seen, &mut last_host_rev);
        assert_eq!(known, vec![gen2_pub]);

        // Trickled candidate arrives via signaling; then Host sends same-gen `network_changed: false` echo.
        seen.lock().unwrap().push(trickled_pub);
        let extra_pub: SocketAddr = "203.0.113.100:5557".parse().unwrap();
        let (acc_echo, reset_echo) = book.lock().unwrap().apply_host_update(&CandidateUpdate {
            addrs: vec![extra_pub.to_string()],
            nat_hint: 0,
            network_changed: false,
            generation: 2,
        });
        assert!(acc_echo && !reset_echo, "same-gen network_changed:false echo must NOT clear seen");
        sync_host_candidates(&mut known, &book, &seen, &mut last_host_rev);
        assert!(known.contains(&gen2_pub));
        assert!(known.contains(&extra_pub));
        assert!(known.contains(&trickled_pub), "trickled candidate must survive steady-state echo");
    }

    #[test]
    fn relay_rollback_switch_path_is_gated_by_host_capability_for_legacy_interop() {
        use prost::Message;
        use qlink_proto::control::HostStatus;

        // Wire compatibility: legacy <= v2.2.9 HostStatus bytes (tag 31 absent) decode to false.
        let legacy_wire = HostStatus {
            auth_accepted: true,
            ..Default::default()
        }
        .encode_to_vec();
        let decoded_legacy = HostStatus::decode(legacy_wire.as_slice()).unwrap();
        assert!(!decoded_legacy.supports_relay_rollback);

        // v2.3+ HostStatus bytes with supports_relay_rollback=true round-trip cleanly.
        let modern_wire = HostStatus {
            auth_accepted: true,
            supports_relay_rollback: true,
            ..Default::default()
        }
        .encode_to_vec();
        let decoded_modern = HostStatus::decode(modern_wire.as_slice()).unwrap();
        assert!(decoded_modern.supports_relay_rollback);

        // Gate check: against <= v2.2.9 Host (false), NEVER emit SwitchPath(route_kind >= 3).
        assert_eq!(
            build_relay_rollback_switch_path(false, 7, &PhysicalTarget::WsRelay, 0),
            None
        );
        assert_eq!(
            build_relay_rollback_switch_path(false, 7, &PhysicalTarget::MasqueRelay, 250),
            None
        );

        // Against v2.3+ Host (true), emit matching SwitchPath rollback with route_kind >= 3.
        let sw_ws = build_relay_rollback_switch_path(true, 7, &PhysicalTarget::WsRelay, 0)
            .expect("v2.3+ Host must receive SwitchPath rollback");
        assert_eq!((sw_ws.epoch, sw_ws.route_kind, sw_ws.overlap_ms), (7, 4, 0));
        assert!(sw_ws.peer_addr.is_empty());

        let sw_masque = build_relay_rollback_switch_path(true, 9, &PhysicalTarget::MasqueRelay, 250)
            .expect("v2.3+ Host must receive MASQUE SwitchPath rollback");
        assert_eq!((sw_masque.epoch, sw_masque.route_kind, sw_masque.overlap_ms), (9, 5, 250));
    }

    #[test]
    fn switch_path_confirmation_succeeds_on_static_desktop_with_ack_and_rollback_maps_relays() {
        let now = Instant::now();
        let future_guard = now + Duration::from_millis(250);
        let past_rx = now - Duration::from_millis(50);

        // With SwitchPathAck + direct_confirmed, static desktop (no post-guard video packet) confirms immediately.
        assert!(is_direct_switch_confirmed(true, true, now, future_guard, past_rx));
        // Without direct_confirmed, even acked cannot confirm.
        assert!(!is_direct_switch_confirmed(false, true, now, future_guard, past_rx));
        // Legacy peer (acked=false) requires both time >= guard AND authenticated direct proof >= guard.
        assert!(!is_direct_switch_confirmed(true, false, now, future_guard, past_rx));
        assert!(!is_direct_switch_confirmed(true, false, future_guard, future_guard, past_rx));
        assert!(is_direct_switch_confirmed(
            true,
            false,
            future_guard + Duration::from_millis(10),
            future_guard,
            future_guard + Duration::from_millis(5),
        ));

        // Rollback route_kind matches Host's `sw.route_kind >= 3` handler.
        assert_eq!(rollback_route_kind(&PhysicalTarget::WsRelay), 4);
        assert_eq!(rollback_route_kind(&PhysicalTarget::MasqueRelay), 5);
        assert_eq!(
            rollback_route_kind(&PhysicalTarget::Direct("127.0.0.1:4000".parse().unwrap())),
            3
        );
    }

    #[tokio::test]
    async fn empty_candidates_watch_has_zero_lost_wakeup_window() {
        let (cand_tx, mut cand_rx) = tokio::sync::watch::channel(0u64);
        let book = Arc::new(Mutex::new(HostCandidateBook::default()));

        // Simulate a candidate arriving AFTER borrow_and_update() checked empty and BEFORE awaiting changed().
        let _ = cand_rx.borrow_and_update();
        assert!(book.lock().unwrap().snapshot().is_empty());

        let fresh: SocketAddr = "198.51.100.88:5555".parse().unwrap();
        book.lock().unwrap().apply_host_update(&CandidateUpdate {
            addrs: vec![fresh.to_string()],
            nat_hint: 0,
            network_changed: true,
            generation: 1,
        });
        cand_tx.send_modify(|v| *v = v.wrapping_add(1));

        // Watch receiver MUST wake immediately with zero lost wakeup!
        tokio::time::timeout(Duration::from_millis(200), cand_rx.changed())
            .await
            .expect("watch channel must not lose wakeup between check and await")
            .unwrap();
        assert_eq!(book.lock().unwrap().snapshot(), vec![fresh]);
    }
}

fn order_and_filter_direct_candidates(
    raw: &[SocketAddr],
    allow_private_lan: bool,
    allow_loopback: bool,
) -> Vec<SocketAddr> {
    let mut pub_v4 = Vec::new();
    let mut pub_v6 = Vec::new();
    let mut lan = Vec::new();
    for &sa in raw {
        if !is_allowed_direct_target(sa, allow_private_lan, allow_loopback) {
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
    let mut out = pub_v4;
    out.extend(pub_v6);
    out.extend(lan);
    out
}

fn filter_routable_punch_addrs(
    raw: &[String],
    qad: Option<SocketAddr>,
    allow_private_lan: bool,
    allow_loopback: bool,
) -> Vec<String> {
    let mut parsed: Vec<SocketAddr> = Vec::with_capacity(raw.len() + 1);
    if let Some(q) = qad {
        parsed.push(q);
    }
    for s in raw {
        if let Ok(sa) = s.parse::<SocketAddr>() {
            parsed.push(sa);
        }
    }
    order_and_filter_direct_candidates(&parsed, allow_private_lan, allow_loopback)
        .into_iter()
        .map(|sa| sa.to_string())
        .collect()
}

// Allow a coordinated reply plus scheduler jitter on a high-RTT cellular path.
// This only bounds the probe wait; a successful probe still exits immediately.
fn direct_reply_window(mobile: bool, rtt: Duration, base_ms: u64) -> Duration {
    if !mobile { return Duration::from_millis(base_ms); }
    Duration::from_millis((rtt.as_millis() * 2 + 40).clamp(base_ms as u128, 500) as u64)
}

fn route_for_direct_addr(addr: SocketAddr) -> RouteKind {
    match addr {
        SocketAddr::V4(v4) if v4.ip().is_private() || v4.ip().is_loopback() => RouteKind::LanDirect,
        SocketAddr::V6(v6) if qlink_net::nic::is_public_v6(*v6.ip()) => RouteKind::Ipv6Direct,
        SocketAddr::V6(_) => RouteKind::LanDirect,
        SocketAddr::V4(_) => RouteKind::Ipv4P2p,
    }
}

/// Selects the best RFC 8305 Happy Eyeballs backup candidate to race in parallel at `t=350ms`:
/// strictly excludes `primary`, prefers cross-family (IPv6 <-> IPv4) first, then cross-NIC /
/// distinct IP address (e.g. Ethernet vs Wi-Fi) over same-IP alternate ports.
fn select_happy_eyeballs_backup(primary: SocketAddr, candidates: &[SocketAddr]) -> Option<SocketAddr> {
    candidates
        .iter()
        .copied()
        .filter(|a| *a != primary)
        .min_by_key(|a| {
            let same_family = a.is_ipv6() == primary.is_ipv6();
            let same_ip = a.ip() == primary.ip();
            let is_lan = matches!(route_for_direct_addr(*a), RouteKind::LanDirect);
            (same_family, same_ip, !is_lan)
        })
}

/// Background P2P hot-escape cadence: while running on Cloudflare Workers edge WS relay,
/// keep probing direct P2P / IPv6 every 15s (never backing off to 60s) so sessions escape CF
/// via `SwitchPath` and close the CF WebSocket as soon as direct succeeds.
fn bg_promotion_wait_interval(
    direct: bool,
    on_cf_edge_relay: bool,
    round_id: u64,
    safe_mode_plan1: bool,
    ctrl: &mut PathMigrationController,
) -> Duration {
    if direct {
        Duration::from_secs(1)
    } else if on_cf_edge_relay {
        Duration::from_secs(15)
    } else if round_id == 0 && !safe_mode_plan1 {
        Duration::from_millis(300)
    } else {
        ctrl.next_probe_interval()
    }
}

#[test]
fn cellular_reply_window_tracks_rtt_with_bounded_tail() {
    assert_eq!(direct_reply_window(false, Duration::from_secs(1), 180).as_millis(), 180);
    assert_eq!(direct_reply_window(true, Duration::from_millis(160), 180).as_millis(), 360);
    assert_eq!(direct_reply_window(true, Duration::from_secs(1), 250).as_millis(), 500);
}

#[test]
fn happy_eyeballs_backup_prefers_cross_family_then_cross_nic_and_cf_hot_escape_is_15s() {
    let primary_v4: SocketAddr = "192.168.1.10:50000".parse().unwrap();
    let same_ip_alt_port: SocketAddr = "192.168.1.10:50001".parse().unwrap();
    let other_nic_v4: SocketAddr = "10.0.0.10:50000".parse().unwrap();
    let pub_v6: SocketAddr = "[2408:4000::1]:50000".parse().unwrap();

    // Cross-family IPv6 wins over IPv4 backups when primary is IPv4.
    assert_eq!(
        select_happy_eyeballs_backup(primary_v4, &[primary_v4, same_ip_alt_port, other_nic_v4, pub_v6]),
        Some(pub_v6)
    );
    // Cross-NIC IPv4 wins over same-IP alternate port when no IPv6 candidate exists.
    assert_eq!(
        select_happy_eyeballs_backup(primary_v4, &[primary_v4, same_ip_alt_port, other_nic_v4]),
        Some(other_nic_v4)
    );
    assert_eq!(select_happy_eyeballs_backup(primary_v4, &[primary_v4]), None);

    // CF edge relay hot-escape stays fixed at 15s across rounds.
    let mut ctrl = PathMigrationController::new(PathMigrationConfig::default());
    assert_eq!(
        bg_promotion_wait_interval(false, true, 0, false, &mut ctrl),
        Duration::from_secs(15)
    );
    assert_eq!(
        bg_promotion_wait_interval(false, true, 5, false, &mut ctrl),
        Duration::from_secs(15)
    );
    assert_eq!(
        bg_promotion_wait_interval(false, false, 0, false, &mut ctrl),
        Duration::from_millis(300)
    );
}

#[test]
fn allow_cf_relay_default_precheck_and_bg_promoter_gate() {
    let def = ViewerConnectOptions::default();
    assert!(!def.allow_cf_relay, "ViewerConnectOptions::default().allow_cf_relay must be fail-closed false");
    assert!(!def.force_relay);

    // Force-relay pre-check matrix: (allow_pure_relay=false, allow_cf_relay=true) allowed; (false, false) blocked.
    assert!(!force_relay_precheck_allowed(true, false, false));
    assert!(force_relay_precheck_allowed(true, false, true));
    assert!(force_relay_precheck_allowed(true, true, false));
    assert!(force_relay_precheck_allowed(true, true, true));
    assert!(force_relay_precheck_allowed(false, false, false));

    // SEC-6 15s P2P hot-escape promoter runs for non-forced sessions AND forced CF-edge-only sessions.
    assert!(should_run_bg_promoter(false, false, false));
    assert!(should_run_bg_promoter(false, true, true));
    assert!(should_run_bg_promoter(true, false, true));
    assert!(!should_run_bg_promoter(true, false, false));
    assert!(!should_run_bg_promoter(true, true, false));
    assert!(!should_run_bg_promoter(true, true, true));
}

#[cfg(test)]
mod output_deadline_tests {
    use super::*;

    struct OutputDeadlineGuard {
        prev: Option<std::ffi::OsString>,
    }
    impl OutputDeadlineGuard {
        fn set(val: Option<&str>) -> Self {
            let prev = std::env::var_os("QLINK_OUTPUT_DEADLINE");
            match val {
                Some(v) => std::env::set_var("QLINK_OUTPUT_DEADLINE", v),
                None => std::env::remove_var("QLINK_OUTPUT_DEADLINE"),
            }
            Self { prev }
        }
    }
    impl Drop for OutputDeadlineGuard {
        fn drop(&mut self) {
            match self.prev.take() {
                Some(v) => std::env::set_var("QLINK_OUTPUT_DEADLINE", v),
                None => std::env::remove_var("QLINK_OUTPUT_DEADLINE"),
            }
        }
    }

    fn exercise_output_deadline_workload_with_fps(
        enabled: bool,
        submitted_fps: u32,
    ) -> (f64, usize, u64) {
        let before = qlink_proto::exp_flags::exp_flag_trigger_count(
            qlink_proto::exp_flags::ExpFlag::OutputDeadline,
        );
        let mut decoder = FecDecoder::new();
        decoder.set_rtt_ms(30.0);
        let reserve = apply_output_deadline_reserve(&mut decoder, enabled, submitted_fps, 6.5, 4.0);
        let t0 = Instant::now();
        // Establish keyframe chain (frame 1).
        let kf_shards = qlink_media::fec::encode_frame(
            &vec![0x11u8; 2 * 1024],
            qlink_media::fec::FrameMeta {
                codec: 2,
                display_index: 0,
                frame_id: 1,
                rtp_ts_90k: 3000,
                keyframe: true,
                new_frame: true,
            },
            0.0,
        )
        .unwrap();
        for s in kf_shards {
            let _ = decoder.push_datagram(s, t0);
        }
        // Incomplete P-frame (frame 2, 4 shards, shard 0 dropped):
        // shard 1 arrives at +16ms; tail shard 3 arrives at +45ms (age=29ms, rtt=30ms =>
        // predicted_arrival=65ms vs p_budget=77.5ms; with reserve=18.83ms => 83.83ms >= 77.5ms!).
        let p_shards = qlink_media::fec::encode_frame(
            &vec![0x22u8; 4 * 1024],
            qlink_media::fec::FrameMeta {
                codec: 2,
                display_index: 0,
                frame_id: 2,
                rtp_ts_90k: 6000,
                keyframe: false,
                new_frame: true,
            },
            0.0,
        )
        .unwrap();
        assert!(p_shards.len() >= 3);
        let mut nack_count = 0usize;
        let out1 = decoder.push_datagram(p_shards[1].clone(), t0 + Duration::from_millis(16));
        nack_count += out1.nack_requests.len();
        let out2 = decoder.push_datagram(
            p_shards.last().unwrap().clone(),
            t0 + Duration::from_millis(45),
        );
        nack_count += out2.nack_requests.len();
        let delta = qlink_proto::exp_flags::exp_flag_trigger_count(
            qlink_proto::exp_flags::ExpFlag::OutputDeadline,
        )
        .saturating_sub(before);
        (reserve, nack_count, delta)
    }

    fn exercise_output_deadline_workload() -> (f64, usize, u64) {
        exercise_output_deadline_workload_with_fps(viewer_output_deadline_enabled(), 60)
    }

    #[test]
    fn output_deadline_flag_triggers_only_when_enabled() {
        let (reserve_off, nacks_off, delta_off) = {
            let _g = OutputDeadlineGuard::set(Some("0"));
            exercise_output_deadline_workload()
        };
        assert_eq!(delta_off, 0, "QLINK_OUTPUT_DEADLINE=0 must not trigger");
        assert_eq!(reserve_off, 0.0);
        assert!(nacks_off > 0, "without output deadline reserve, P-frame NACK should fit budget");

        let (reserve_on, nacks_on, delta_on, low_fps_delta) = {
            let _g = OutputDeadlineGuard::set(Some("1"));
            let (r, n, d) = exercise_output_deadline_workload();
            let (_r_low, _n_low, low) = exercise_output_deadline_workload_with_fps(true, 10);
            (r, n, d, low)
        };
        assert!(
            delta_on > 0,
            "QLINK_OUTPUT_DEADLINE=1 must trigger when FecDecoder consults output_reserve_ms during P-frame NACK gating"
        );
        assert_eq!(nacks_on, 0, "output deadline reserve must gate out too-late P-frame NACK");
        assert!(reserve_on > 10.0, "reserve must include dec+present+half-frame, got {reserve_on}");
        assert_eq!(low_fps_delta, 0, "low-fps (<15) stream must not trigger output deadline");
    }

    #[test]
    fn output_deadline_env_activation_probe() {
        let enabled = viewer_output_deadline_enabled();
        let (_reserve, _nacks, delta) = exercise_output_deadline_workload();
        println!("EXP_FLAG_TRIGGER:QLINK_OUTPUT_DEADLINE={delta}");
        if enabled {
            assert!(delta > 0, "QLINK_OUTPUT_DEADLINE=1 probe must trigger");
        } else {
            assert_eq!(delta, 0, "QLINK_OUTPUT_DEADLINE=0 probe must not trigger");
        }
    }
}
