//! Qlink Windows Host Binary (`qlink-host-win`).
//!
//! Full Phase 1.3b Pipeline (100% Pure Rust):
//!   DXGI Desktop Duplication (or GDI fallback) -> Windows Media Foundation H.264
//!   (Hardware NVENC/AMF/QSV -> Software fallback) -> Adaptive RS-FEC -> QUIC Datagrams
//!   + Real-time Win32 `SendInput` keyboard/mouse injection & Governor dynamic bitrate control.

mod capture;
#[cfg(windows)]
mod desktop;
mod cursor;
mod input;
mod system_ops;

use anyhow::Result;
use clap::Parser;
use qlink_core::host::{run_host_agent, HostAgentConfig, HostPeer};
use qlink_core::{DeviceIdentity, FrameMeta};
use qlink_media::pipeline::WallClockTimeline;
use qlink_proto::control::{ControlPayload, VideoCodec};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::sync::mpsc;

#[derive(Parser, Debug)]
#[command(name = "qlink-host-win", about = "Qlink Windows Remote Host (H.264 + QUIC + RS-FEC)")]
struct Args {
    /// Qlink Hub WebSocket signaling URL
    #[arg(long, env = "QLINK_HUB_URL", default_value = "ws://127.0.0.1:9000/ws")]
    hub_url: String,
    /// Path to persistent Ed25519 device identity JSON
    #[arg(long, env = "QLINK_IDENTITY_PATH")]
    identity: Option<PathBuf>,
    /// Grace period for Free LAN/IPv6/P2P before falling back to backup Relay (ms)
    #[arg(long, default_value_t = 4500)]
    p2p_grace_ms: u64,
    /// Target streaming FPS (5..144)
    #[arg(long, default_value_t = 60)]
    fps: u32,
    /// Initial/ceiling bitrate in kbps
    #[arg(long, default_value_t = 8000)]
    bitrate_kbps: u32,
    /// Max encoded width (scales down if display is wider, 0 = native). Default 3840x2160 keeps
    /// 2K/2.5K/4K desktops razor-sharp instead of silently crushing 2560x1600 down to 1728x1080!
    #[arg(long, default_value_t = 3840)]
    max_width: u32,
    /// Max encoded height (scales down if display is taller, 0 = native)
    #[arg(long, default_value_t = 2160)]
    max_height: u32,
    /// Force Windows inbox software H.264 MFT instead of probing GPU hardware MFT first
    #[arg(long, default_value_t = false)]
    software_encoder: bool,
    /// Disable desktop audio streaming (WASAPI Loopback)
    #[arg(long, default_value_t = false)]
    no_audio: bool,
    /// Optional root directory sandboxing remote file transfers (default: unrestricted)
    #[arg(long)]
    file_root: Option<PathBuf>,
    /// Disable bidirectional clipboard synchronization
    #[arg(long, default_value_t = false)]
    no_clipboard: bool,
    /// Disable QUIC port forwarding (内网穿透)
    #[arg(long, default_value_t = false)]
    no_port_forward: bool,
    /// Disable persistent ConPTY remote terminal
    #[arg(long, default_value_t = false)]
    no_remote_shell: bool,
    /// Disable remote file transfer & directory browser
    #[arg(long, default_value_t = false)]
    no_file_transfer: bool,
    /// Require a specific remote assistance code (verified via salted BLAKE3 challenge-response)
    #[arg(long, env = "QLINK_ASSIST_CODE")]
    assist_code: Option<String>,
    /// Auto-generate a random 6-digit one-time remote assistance code on startup
    #[arg(long, default_value_t = false)]
    random_assist_code: bool,
    /// Auto-enable crash-safe privacy screen (black physical monitor, visible to Viewer)
    #[arg(long, default_value_t = false)]
    privacy_screen: bool,
    /// Auto-mute Host physical speakers while Viewer is connected (auto-restored on disconnect)
    #[arg(long, default_value_t = false)]
    mute_host: bool,
    /// Disable virtual Xbox 360 gamepad forwarding (ViGEmBus)
    #[arg(long, default_value_t = false)]
    no_gamepad: bool,
    /// Disable bidirectional remote microphone playback
    #[arg(long, default_value_t = false)]
    no_mic: bool,
    /// Opt-in overlay/mesh NIC allowlist (e.g. `1` or `easytier,10.126.`); maps to QLINK_ALLOW_OVERLAY_NICS
    #[arg(long, value_name = "SPEC")]
    allow_overlay_nic: Option<String>,
    /// Reject all non-same-account remote assistance connections (only allow own logged-in account devices)
    #[arg(long, default_value_t = false)]
    same_account_only: bool,
    /// Disable automatic congestion bitrate override (keep user-selected fixed bitrate ceiling)
    #[arg(long, default_value_t = false)]
    no_auto_quality: bool,
    /// Require remote assistance code challenge even for same-account peers ("code" connect mode)
    #[arg(long, default_value_t = false)]
    require_assist_code: bool,
}

#[cfg(windows)]
fn enable_dpi_and_timer_precision() {
    use std::ffi::c_void;
    use windows::core::s;
    use windows::Win32::System::LibraryLoader::{GetProcAddress, LoadLibraryA};
    unsafe {
        if let Ok(u32_mod) = LoadLibraryA(s!("user32.dll")) {
            if let Some(f) = GetProcAddress(u32_mod, s!("SetProcessDpiAwarenessContext")) {
                type SetCtxFn = unsafe extern "system" fn(*const c_void) -> i32;
                let set_ctx: SetCtxFn = std::mem::transmute(f);
                // DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2 = (DPI_AWARENESS_CONTEXT)-4
                let _ = set_ctx(-4isize as *const c_void);
            } else if let Some(f) = GetProcAddress(u32_mod, s!("SetProcessDPIAware")) {
                type SetAwareFn = unsafe extern "system" fn() -> i32;
                let set_aware: SetAwareFn = std::mem::transmute(f);
                let _ = set_aware();
            }
        }
        qlink_win_codec::timer::disable_win11_timer_and_power_throttling();
    }
}

#[cfg(not(windows))]
fn enable_dpi_and_timer_precision() {}

fn default_identity_path() -> PathBuf {
    directories::ProjectDirs::from("io", "qlink", "Qlink")
        .map(|d| d.config_dir().join("host-identity.json"))
        .unwrap_or_else(|| PathBuf::from("qlink-host-identity.json"))
}

fn fit_dimensions(src_w: u32, src_h: u32, max_w: u32, max_h: u32) -> (u32, u32) {
    let (mut w, mut h) = (src_w, src_h);
    if max_w > 0 && w > max_w {
        h = ((h as u64 * max_w as u64) / w as u64) as u32;
        w = max_w;
    }
    if max_h > 0 && h > max_h {
        w = ((w as u64 * max_h as u64) / h as u64) as u32;
        h = max_h;
    }
    qlink_win_codec::color::align_even(w, h)
}

#[derive(Clone, Copy)]
struct StreamConfig {
    fps: u32,
    bitrate_kbps: u32,
    max_width: u32,
    max_height: u32,
    prefer_hw: bool,
    audio_enabled: bool,
    clipboard_enabled: bool,
    privacy_screen: bool,
    mute_host: bool,
    gamepad_enabled: bool,
    mic_enabled: bool,
    auto_quality: bool,
    require_assist_code: bool,
}

enum MuteCmd {
    SetMute(bool),
    SetRestoreOnExit(bool),
}

#[tokio::main]
async fn main() -> Result<()> {
    enable_dpi_and_timer_precision();

    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| "qlink_host_win=info,qlink_win_codec=info,qlink_core=info,qlink_net=info".into()),
        )
        .init();

    let args = Args::parse();
    if let Some(ref spec) = args.allow_overlay_nic {
        std::env::set_var("QLINK_ALLOW_OVERLAY_NICS", spec);
    }
    let id_path = args.identity.unwrap_or_else(default_identity_path);
    let identity = DeviceIdentity::load_or_create(&id_path)?;
    let hostname = std::env::var("COMPUTERNAME").unwrap_or_else(|_| "Windows-PC".into());

    let assist_code_display = if let Some(ref code) = args.assist_code {
        Some(code.clone())
    } else if args.random_assist_code {
        Some(qlink_advanced::assist_auth::generate_random_code())
    } else {
        None
    };
    let assist_store = assist_code_display
        .as_deref()
        .map(|c| Arc::new(qlink_advanced::assist_auth::AssistCodeStore::from_code(c)));

    let device_id = identity.device_id.clone();
    println!("============================================================");
    println!("  Qlink Windows Host Ready (H.264 + QUIC + RS-FEC + Tools)");
    println!("  Permanent Device ID : {}", device_id);
    if let Some(ref code) = assist_code_display {
        println!("  Assist Auth Code    : {} (Salted BLAKE3 Challenge-Response)", code);
    }
    println!("  Identity File       : {}", id_path.display());
    println!("  Signaling Hub       : {}", args.hub_url);
    println!("============================================================");

    let tool_ctx = Arc::new(qlink_tools::ToolHostContext {
        terminals: Arc::new(qlink_tools::terminal::TerminalRegistry::new()),
        file_root: args.file_root,
        allow_port_forward: !args.no_port_forward,
        allow_remote_shell: !args.no_remote_shell,
        allow_file_transfer: !args.no_file_transfer,
    });

    let (peer_tx, mut peer_rx) = mpsc::channel::<HostPeer>(8);
    let cfg = HostAgentConfig {
        hub_ws_url: args.hub_url,
        hostname,
        os_name: std::env::consts::OS.to_string(),
        p2p_grace: Duration::from_millis(args.p2p_grace_ms),
    };

    tokio::spawn(async move {
        let _ = run_host_agent(identity, cfg, peer_tx).await;
    });

    let stream_cfg = StreamConfig {
        fps: args.fps.clamp(5, 144),
        bitrate_kbps: args.bitrate_kbps.clamp(500, 50_000),
        max_width: args.max_width,
        max_height: args.max_height,
        prefer_hw: !args.software_encoder,
        audio_enabled: !args.no_audio,
        clipboard_enabled: !args.no_clipboard,
        privacy_screen: args.privacy_screen,
        mute_host: args.mute_host,
        gamepad_enabled: !args.no_gamepad,
        mic_enabled: !args.no_mic,
        auto_quality: !args.no_auto_quality,
        require_assist_code: args.require_assist_code,
    };

    while let Some(peer) = peer_rx.recv().await {
        tracing::info!(
            session = %peer.session_id,
            viewer = %peer.viewer_device_id,
            route = peer.path.route.label(),
            "Serving connected Viewer"
        );
        tokio::spawn(serve_peer(
            peer,
            stream_cfg,
            device_id.clone(),
            tool_ctx.clone(),
            assist_store.clone(),
            args.same_account_only,
        ));
    }
    Ok(())
}

/// Host-wide brute-force guard. `PendingChallenge` already locks a single session after 5
/// failures, but an attacker could simply reconnect; a 6-digit code has only 10^6 values.
/// After `ASSIST_FAIL_LIMIT` failures inside `ASSIST_FAIL_WINDOW`, all code-gated peers are
/// rejected until the window drains. Same-account peers are unaffected (they never hit the gate).
const ASSIST_FAIL_LIMIT: usize = 20;
const ASSIST_FAIL_WINDOW: Duration = Duration::from_secs(600);
static ASSIST_FAILURES: std::sync::Mutex<std::collections::VecDeque<Instant>> =
    std::sync::Mutex::new(std::collections::VecDeque::new());

/// Active authenticated sessions keyed by `viewer_device_id`.
/// When the same Viewer reconnects after a Wi-Fi/5G switch or crash, we immediately preempt its
/// stale zombie session so DXGI & GPU encoder channels (NVENC/AMF) are released in <10ms!
type ActiveSessionEntry = (
    String,
    Arc<AtomicBool>,
    qlink_core::host::HostPeerCloseHandle,
);
static ACTIVE_VIEWER_SESSIONS: std::sync::Mutex<
    Option<std::collections::HashMap<String, ActiveSessionEntry>>,
> = std::sync::Mutex::new(None);

fn register_and_preempt_viewer_session(
    viewer_id: &str,
    session_id: &str,
    stop: Arc<AtomicBool>,
    close_handle: qlink_core::host::HostPeerCloseHandle,
) {
    let prev = {
        let mut guard = ACTIVE_VIEWER_SESSIONS
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let map = guard.get_or_insert_with(std::collections::HashMap::new);
        map.insert(
            viewer_id.to_string(),
            (session_id.to_string(), stop, close_handle),
        )
    };
    if let Some((old_sid, old_stop, old_handle)) = prev {
        if old_sid != session_id {
            tracing::info!(
                viewer = %viewer_id,
                old_session = %old_sid,
                new_session = %session_id,
                "Preempting stale zombie session for reconnecting Viewer (instant GPU encoder release)"
            );
            old_stop.store(true, Ordering::Release);
            old_handle.close(b"replaced by newer session");
        }
    }
}

fn unregister_viewer_session(viewer_id: &str, session_id: &str) {
    let mut guard = ACTIVE_VIEWER_SESSIONS
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    if let Some(map) = guard.as_mut() {
        if map.get(viewer_id).is_some_and(|(sid, _, _)| sid == session_id) {
            map.remove(viewer_id);
        }
    }
}

fn prune_failures(q: &mut std::collections::VecDeque<Instant>, now: Instant) {
    while q.front().is_some_and(|t| now.duration_since(*t) > ASSIST_FAIL_WINDOW) {
        q.pop_front();
    }
}

fn record_assist_failure() {
    let mut q = ASSIST_FAILURES.lock().unwrap_or_else(|e| e.into_inner());
    let now = Instant::now();
    prune_failures(&mut q, now);
    q.push_back(now);
}

fn assist_lockout_active() -> bool {
    let mut q = ASSIST_FAILURES.lock().unwrap_or_else(|e| e.into_inner());
    prune_failures(&mut q, Instant::now());
    q.len() >= ASSIST_FAIL_LIMIT
}

struct EncodedUnit {
    data: Vec<u8>,
    keyframe: bool,
    completed_at: Instant,
    capture_started: Instant,
}

async fn serve_peer(
    mut peer: HostPeer,
    cfg: StreamConfig,
    host_device_id: String,
    tool_ctx: Arc<qlink_tools::ToolHostContext>,
    assist_store: Option<Arc<qlink_advanced::assist_auth::AssistCodeStore>>,
    same_account_only: bool,
) {
    let mut ctrl_seq = 1u64;

    // Security: when host disables external remote assistance, hard-reject all non-same-account peers
    if same_account_only && !peer.same_account {
        tracing::warn!(viewer = %peer.viewer_device_id, "Rejected non-same-account peer (remote assist disabled)");
        let _ = peer
            .send_control(qlink_proto::control::ControlMessage {
                seq: ctrl_seq,
                ts_ms: 0,
                payload: Some(ControlPayload::HostStatus(
                    qlink_proto::control::HostStatus {
                        auth_accepted: false,
                        auth_message: "Host has disabled remote assistance".into(),
                        privacy_screen_active: false,
                        host_muted: false,
                        gamepad_driver_ready: false,
                        ..Default::default()
                    },
                )),
            })
            .await;
        return;
    }

    // Buffer early non-auth HostCommands (e.g. initial quality/cursor settings sent before AuthChallenge)
    // so remote-assist sessions NEVER lose their startup 2K/4K resolution & bitrate config!
    let mut early_controls: std::collections::VecDeque<qlink_proto::control::ControlMessage> =
        std::collections::VecDeque::new();

    // Phase 4: Zero-plaintext Salted BLAKE3 Remote Assistance Code Challenge-Response gate.
    // Same-account peers (stamped authoritatively by the Hub) never need a code; the code only
    // gates third-party remote assistance. `--require-assist-code` is kept as an explicit CLI opt-in.
    if let Some(store) = assist_store.filter(|_| !peer.same_account || cfg.require_assist_code) {
        if assist_lockout_active() {
            tracing::warn!(viewer = %peer.viewer_device_id, "Rejected Viewer: global assist-code lockout active");
            let _ = peer
                .send_control(qlink_proto::control::ControlMessage {
                    seq: ctrl_seq,
                    ts_ms: 0,
                    payload: Some(ControlPayload::HostStatus(qlink_proto::control::HostStatus {
                        auth_accepted: false,
                        auth_message: "too many failed assistance code attempts; try again later (locked)".into(),
                        ..Default::default()
                    })),
                })
                .await;
            peer.close();
            return;
        }
        let mut challenge = store.begin_challenge();
        let _ = peer
            .send_control(qlink_proto::control::ControlMessage {
                seq: ctrl_seq,
                ts_ms: 0,
                payload: Some(ControlPayload::AuthChallenge(challenge.to_wire())),
            })
            .await;
        ctrl_seq = ctrl_seq.wrapping_add(1);

        let authed = tokio::time::timeout(Duration::from_secs(30), async {
            while let Some(msg) = peer.recv_control().await {
                if let Some(ControlPayload::AuthResponse(resp)) = msg.payload {
                    match challenge.verify(&resp) {
                        Ok(()) => {
                            let _ = peer
                                .send_control(qlink_proto::control::ControlMessage {
                                    seq: ctrl_seq,
                                    ts_ms: 0,
                                    payload: Some(ControlPayload::HostStatus(
                                        qlink_proto::control::HostStatus {
                                            auth_accepted: true,
                                            auth_message: "authenticated".into(),
                                            privacy_screen_active: cfg.privacy_screen,
                                            host_muted: cfg.mute_host,
                                            gamepad_driver_ready: false,
                                            ..Default::default()
                                        },
                                    )),
                                })
                                .await;
                            ctrl_seq = ctrl_seq.wrapping_add(1);
                            return true;
                        }
                        Err(reason) => {
                            record_assist_failure();
                            tracing::warn!(viewer = %peer.viewer_device_id, reason, "Viewer assistance auth rejected");
                            let _ = peer
                                .send_control(qlink_proto::control::ControlMessage {
                                    seq: ctrl_seq,
                                    ts_ms: 0,
                                    payload: Some(ControlPayload::HostStatus(
                                        qlink_proto::control::HostStatus {
                                            auth_accepted: false,
                                            auth_message: reason.into(),
                                            privacy_screen_active: false,
                                            host_muted: false,
                                            gamepad_driver_ready: false,
                                            ..Default::default()
                                        },
                                    )),
                                })
                                .await;
                            ctrl_seq = ctrl_seq.wrapping_add(1);
                            if reason.contains("locked") {
                                return false;
                            }
                        }
                    }
                } else if matches!(msg.payload, Some(ControlPayload::HostCommand(_)))
                    && early_controls.len() < 16
                {
                    early_controls.push_back(msg);
                }
            }
            false
        })
        .await
        .unwrap_or(false);

        if !authed {
            tracing::warn!(viewer = %peer.viewer_device_id, "Closing unauthenticated Viewer session");
            peer.close();
            return;
        }
        tracing::info!(viewer = %peer.viewer_device_id, "Viewer passed Salted BLAKE3 assistance code auth");
    }

    let _awake = cursor::DisplayAwakeGuard::acquire();
    // Phase 4: Crash-safe Privacy Screen (auto-dismissed on Drop or Ctrl+Alt+Shift+P)
    let privacy = qlink_advanced::privacy_screen::PrivacyScreen::new();
    if cfg.privacy_screen {
        privacy.set_enabled(true);
    }

    // Phase 4: Dedicated thread for Host physical speaker mute-run (auto-restores original mute on exit when enabled!)
    let (mute_tx, mute_rx) = std::sync::mpsc::channel::<MuteCmd>();
    let host_muted_flag = Arc::new(AtomicBool::new(false));
    {
        let muted_flag = host_muted_flag.clone();
        let initial_mute = cfg.mute_host;
        std::thread::spawn(move || {
            #[cfg(windows)]
            {
                if let Ok(mut guard) = qlink_win_codec::audio::LocalSpeakerMuteGuard::acquire(initial_mute) {
                    muted_flag.store(guard.is_muted(), Ordering::Release);
                    while let Ok(cmd) = mute_rx.recv() {
                        match cmd {
                            MuteCmd::SetMute(req_mute) => {
                                if guard.set_muted(req_mute).is_ok() {
                                    muted_flag.store(guard.is_muted(), Ordering::Release);
                                }
                            }
                            MuteCmd::SetRestoreOnExit(restore) => {
                                guard.set_restore_on_drop(restore);
                            }
                        }
                    }
                    // `guard` drops here -> restores original physical speaker mute state if restore_on_drop is true!
                }
            }
            #[cfg(not(windows))]
            let _ = (mute_rx, muted_flag, initial_mute);
        });
    }

    // Phase 4: Dedicated thread for ViGEmBus Virtual Xbox 360 Controller (4 slots + rumble feedback)
    let (rumble_tx, mut rumble_rx) = mpsc::channel::<qlink_proto::control::GamepadRumble>(32);
    let (gamepad_tx, gamepad_rx) = std::sync::mpsc::channel::<qlink_proto::control::GamepadState>();
    let gamepad_ready_flag = Arc::new(AtomicBool::new(false));
    if cfg.gamepad_enabled {
        let ready_flag = gamepad_ready_flag.clone();
        std::thread::spawn(move || {
            let mut hub = qlink_advanced::gamepad::VirtualGamepadHub::open(rumble_tx);
            ready_flag.store(hub.driver_ready(), Ordering::Release);
            while let Ok(st) = gamepad_rx.recv() {
                hub.submit(&st);
            }
            hub.reset_all();
        });
    } else {
        drop(rumble_tx);
        drop(gamepad_rx);
    }

    // Phase 4: Bidirectional remote microphone playback thread (`MEDIA_MIC_ADPCM 0x22`)
    if cfg.mic_enabled {
        let mut mic_rx = peer.take_mic_rx();
        std::thread::spawn(move || {
            #[cfg(windows)]
            {
                let mut player: Option<qlink_win_codec::audio::WasapiPlayer> = None;
                while let Some(pkt) = mic_rx.blocking_recv() {
                    if let Some(pcm) = qlink_win_codec::audio::decode_stereo_adpcm(&pkt.payload) {
                        if player.is_none() {
                            player = qlink_win_codec::audio::WasapiPlayer::open().ok();
                        }
                        if let Some(ref p) = player {
                            let _ = p.write_samples(&pcm);
                        }
                    }
                }
            }
            #[cfg(not(windows))]
            let _ = &mut mic_rx;
        });
    }

    // Phase 3: Accept auxiliary QUIC Bi-Streams (Port Forward, Persistent ConPTY, File Transfer).
    // "被远程协助时允许文件互传" only restricts third-party assistance; the owner's own devices
    // (same account) always keep file access.
    let tool_ctx = if peer.same_account && !tool_ctx.allow_file_transfer {
        let mut owned = (*tool_ctx).clone();
        owned.allow_file_transfer = true;
        Arc::new(owned)
    } else {
        tool_ctx
    };
    let tool_dispatcher = qlink_tools::spawn_host_tool_dispatcher(peer.conn.clone(), tool_ctx);
    // Direct keyframe-priority bounded queue between capture/encode worker and async QUIC sender
    // (eliminates the middleman hop through serve_peer and guarantees IDRs supersede stale frames).
    let (video_q_tx, mut video_q_rx) = qlink_media::pipeline::frame_queue::<EncodedUnit>(2);
    let (audio_tx, mut audio_rx) = mpsc::channel::<(u32, u32, Vec<u8>)>(8);
    let stop = Arc::new(AtomicBool::new(false));
    register_and_preempt_viewer_session(
        &peer.viewer_device_id,
        &peer.session_id,
        stop.clone(),
        peer.close_handle(),
    );
    let mut fast_mouse_rx = peer.take_fast_mouse_rx();
    let force_idr_flag = Arc::new(AtomicBool::new(true));
    // LAN with Auto Quality: start high (20 Mbps) instead of waiting ~10 s for the ramp-up.
    let start_kbps = if cfg.auto_quality && peer.path.route.is_lan() {
        cfg.bitrate_kbps.max(20_000)
    } else {
        cfg.bitrate_kbps
    };
    let target_bitrate = Arc::new(AtomicU32::new(start_kbps));
    let target_fps = Arc::new(AtomicU32::new(cfg.fps));
    let target_display = Arc::new(AtomicU32::new(0));
    let reload_capture_flag = Arc::new(AtomicBool::new(false));
    let capture_mode_label = Arc::new(std::sync::Mutex::new("DXGI".to_string()));
    let active_monitor_rect = Arc::new(std::sync::Mutex::new((0i32, 0i32, 0u32, 0u32)));
    let max_encode_w = Arc::new(AtomicU32::new(cfg.max_width));
    let max_encode_h = Arc::new(AtomicU32::new(cfg.max_height));
    let auto_quality_flag = Arc::new(AtomicBool::new(cfg.auto_quality));
    let user_fps_ceiling = Arc::new(AtomicU32::new(cfg.fps));
    let user_bitrate_ceiling = Arc::new(AtomicU32::new(cfg.bitrate_kbps));
    let lock_on_exit = Arc::new(AtomicBool::new(false));
    let restore_mute_on_exit = Arc::new(AtomicBool::new(true));
    let privacy_mode_val = Arc::new(AtomicU32::new(if cfg.privacy_screen { 2 } else { 0 }));
    let show_native_cursor = Arc::new(AtomicBool::new(true));
    let (cursor_tx, mut cursor_rx) = mpsc::channel::<qlink_proto::control::CursorShape>(8);

    let worker_stop = stop.clone();
    let worker_idr = force_idr_flag.clone();
    let worker_bitrate = target_bitrate.clone();
    let worker_fps = target_fps.clone();
    let worker_display = target_display.clone();
    let worker_reload = reload_capture_flag.clone();
    let worker_cap_mode = capture_mode_label.clone();
    let worker_mon_rect = active_monitor_rect.clone();
    let worker_max_w = max_encode_w.clone();
    let worker_max_h = max_encode_h.clone();
    let worker_show_cursor = show_native_cursor.clone();
    let user_scale_pct = Arc::new(AtomicU32::new(100));

    // Dedicated OS thread owns DXGI + Media Foundation COM objects cleanly
    std::thread::spawn(move || {
        #[cfg(windows)]
        run_win_capture_encode_loop(
            cfg,
            video_q_tx,
            worker_stop,
            worker_idr,
            worker_bitrate,
            worker_fps,
            worker_display,
            worker_reload,
            worker_cap_mode,
            worker_mon_rect,
            worker_max_w,
            worker_max_h,
            worker_show_cursor,
            cursor_tx,
        );
        #[cfg(not(windows))]
        let _ = (
            cfg,
            video_q_tx,
            worker_stop,
            worker_idr,
            worker_bitrate,
            worker_fps,
            worker_display,
            worker_reload,
            worker_cap_mode,
            worker_mon_rect,
            worker_max_w,
            worker_max_h,
            worker_show_cursor,
            cursor_tx,
        );
    });

    // Dedicated OS thread for WASAPI Loopback desktop audio capture (48kHz stereo IMA-ADPCM)
    if cfg.audio_enabled {
        let audio_stop = stop.clone();
        std::thread::spawn(move || {
            #[cfg(windows)]
            run_win_audio_loop(audio_tx, audio_stop);
            #[cfg(not(windows))]
            let _ = (audio_tx, audio_stop);
        });
    } else {
        drop(audio_tx);
    }

    let mut injector = input::WinInputInjector::default();
    let mut clip_tracker = qlink_tools::clipboard::ClipboardTracker::new(host_device_id);
    let mut clip_tick = tokio::time::interval(Duration::from_millis(400));
    let mut last_client_idr_req = Instant::now() - Duration::from_secs(2);

    // Dedicated async video datagram sender decoupled from control/input loop:
    // receives directly from the capture/encode worker via keyframe-priority FrameQueueRx!
    let video_sender = peer.video_sender();
    video_sender.set_rate_hints(start_kbps, cfg.fps);
    let video_sender_ctrl = video_sender.clone();
    let video_stop = stop.clone();
    let video_disp_idx = target_display.clone();
    let video_idr = force_idr_flag.clone();
    let video_tx_task = tokio::spawn(async move {
        let mut timeline = WallClockTimeline::default();
        let mut frame_id = 1u32;
        let mut dropping = false;
        let mut sent_frames = 0u64;
        while let Some(ready) = video_q_rx.recv().await {
            if video_stop.load(Ordering::Acquire) {
                break;
            }
            let age = ready.completed_at.elapsed();
            if !ready.keyframe && age > Duration::from_millis(50) {
                dropping = true;
                video_idr.store(true, Ordering::Release);
                continue;
            }
            // After a skipped frame, every delta frame references missing data: wait for the IDR.
            if dropping && !ready.keyframe {
                continue;
            }
            let meta = FrameMeta {
                codec: VideoCodec::H264 as u8,
                display_index: video_disp_idx.load(Ordering::Relaxed) as u8,
                frame_id,
                rtp_ts_90k: timeline.stamp(ready.completed_at),
                keyframe: ready.keyframe,
                new_frame: true,
            };
            match video_sender.send_video_frame_paced(&ready.data, meta).await {
                Ok(0) => {
                    dropping = true;
                    video_idr.store(true, Ordering::Release);
                }
                Ok(_) => {
                    dropping = false;
                    sent_frames += 1;
                    if sent_frames == 1 || sent_frames % 120 == 0 {
                        tracing::info!(
                            capture_encode_ms = ready.completed_at.duration_since(ready.capture_started).as_secs_f64() * 1000.0,
                            queue_ms = age.as_secs_f64() * 1000.0,
                            capture_to_send_ms = ready.capture_started.elapsed().as_secs_f64() * 1000.0,
                            "Video pipeline sample (excludes network transit and client display)"
                        );
                    }
                },
                Err(_) => {
                    video_stop.store(true, Ordering::Release);
                    break;
                }
            }
            frame_id = frame_id.wrapping_add(1);
        }
    });

    let build_host_status = || {
        let displays = system_ops::enumerate_displays();
        let displays_json = serde_json::to_string(&displays).unwrap_or_else(|_| "[]".into());
        let cap_mode = capture_mode_label
            .lock()
            .map(|g| g.clone())
            .unwrap_or_else(|_| "DXGI".into());
        qlink_proto::control::HostStatus {
            auth_accepted: true,
            auth_message: "ok".into(),
            privacy_screen_active: privacy.is_active(),
            host_muted: host_muted_flag.load(Ordering::Acquire),
            gamepad_driver_ready: gamepad_ready_flag.load(Ordering::Acquire),
            displays_json,
            active_display: target_display.load(Ordering::Relaxed),
            capture_mode: cap_mode,
            codec_name: "H264".into(),
            privacy_mode: privacy_mode_val.load(Ordering::Relaxed),
        }
    };

    // Push initial HostStatus snapshot immediately on connect so mobile UI populates displays & capabilities
    let _ = peer
        .send_control(qlink_proto::control::ControlMessage {
            seq: ctrl_seq,
            ts_ms: 0,
            payload: Some(ControlPayload::HostStatus(build_host_status())),
        })
        .await;
    ctrl_seq = ctrl_seq.wrapping_add(1);

    loop {
        if stop.load(Ordering::Acquire) {
            break;
        }
        let next_ctrl = if let Some(early) = early_controls.pop_front() {
            Some(early)
        } else {
            tokio::select! {
                biased;
                Some((mut mx, mut my)) = fast_mouse_rx.recv() => {
                    // Drain any newer 0-RTT mouse datagrams queued behind this one (always inject freshest!)
                    while let Ok((nx, ny)) = fast_mouse_rx.try_recv() {
                        mx = nx;
                        my = ny;
                    }
                    if let Ok(rect) = active_monitor_rect.lock() {
                        if rect.2 > 0 && rect.3 > 0 {
                            injector.set_target_monitor(*rect);
                        }
                    }
                    injector.inject(&qlink_proto::control::InputEvent {
                        event: Some(qlink_proto::control::InputKind::MouseAbs(
                            qlink_proto::control::MouseMoveAbs { x: mx, y: my },
                        )),
                    });
                    continue;
                }
                ctrl = peer.recv_control() => ctrl,
                Some((aseq, ats, apayload)) = audio_rx.recv() => {
                    let _ = peer.send_audio_packet(
                        qlink_proto::media::MEDIA_AUDIO_ADPCM,
                        aseq,
                        ats,
                        &apayload,
                    );
                    continue;
                }
                Some(rumble) = rumble_rx.recv() => {
                    let msg = qlink_proto::control::ControlMessage {
                        seq: ctrl_seq,
                        ts_ms: 0,
                        payload: Some(ControlPayload::Rumble(rumble)),
                    };
                    ctrl_seq = ctrl_seq.wrapping_add(1);
                    let _ = peer.send_control(msg).await;
                    continue;
                }
                Some(cursor_shape) = cursor_rx.recv() => {
                    let msg = qlink_proto::control::ControlMessage {
                        seq: ctrl_seq,
                        ts_ms: 0,
                        payload: Some(ControlPayload::Cursor(cursor_shape)),
                    };
                    ctrl_seq = ctrl_seq.wrapping_add(1);
                    let _ = peer.send_control(msg).await;
                    continue;
                }
                _ = clip_tick.tick(), if cfg.clipboard_enabled => {
                    if let Some(clip) = clip_tracker.poll_local_change() {
                        let msg = qlink_proto::control::ControlMessage {
                            seq: ctrl_seq,
                            ts_ms: 0,
                            payload: Some(ControlPayload::Clipboard(clip)),
                        };
                        ctrl_seq = ctrl_seq.wrapping_add(1);
                        let _ = peer.send_control(msg).await;
                    }
                    continue;
                }
            }
        };
        let Some(msg) = next_ctrl else { break };
        match msg.payload {
                    Some(ControlPayload::Input(ev)) => {
                        if let Some(qlink_proto::control::InputKind::Gamepad(ref g)) = ev.event {
                            if cfg.gamepad_enabled {
                                let _ = gamepad_tx.send(g.clone());
                            }
                        } else {
                            if let Ok(rect) = active_monitor_rect.lock() {
                                if rect.2 > 0 && rect.3 > 0 {
                                    injector.set_target_monitor(*rect);
                                }
                            }
                            injector.inject(&ev);
                        }
                    }
                    Some(ControlPayload::HostCommand(cmd)) => {
                        use qlink_proto::control::HostActionKind;
                        match HostActionKind::try_from(cmd.action).unwrap_or(HostActionKind::Unspecified) {
                            HostActionKind::LockWorkstation => {
                                let _ = qlink_advanced::lock_screen::lock_workstation();
                            }
                            HostActionKind::SetPrivacyScreen => {
                                privacy.set_enabled(cmd.enabled);
                                privacy_mode_val.store(if cmd.enabled { 2 } else { 0 }, Ordering::Relaxed);
                                if !cmd.enabled {
                                    let _ = system_ops::wake_monitor();
                                }
                            }
                            HostActionKind::SetHostMute => {
                                let _ = mute_tx.send(MuteCmd::SetMute(cmd.enabled));
                            }
                            HostActionKind::SendWol => {
                                let (mac, bcast) = match cmd.arg.split_once('@') {
                                    Some((m, a)) => (m, a.parse().ok()),
                                    None => (cmd.arg.as_str(), None),
                                };
                                if let Err(e) = qlink_advanced::wol::send_magic_packet(mac, bcast) {
                                    tracing::warn!(error = %e, arg = %cmd.arg, "Relayed WoL failed");
                                }
                            }
                            HostActionKind::Reboot => {
                                tracing::info!("Executing remote reboot request from Viewer");
                                let _ = system_ops::reboot_host();
                            }
                            HostActionKind::Shutdown => {
                                tracing::info!("Executing remote shutdown request from Viewer");
                                let _ = system_ops::shutdown_host();
                            }
                            HostActionKind::TurnOffMonitor => {
                                privacy_mode_val.store(if cmd.enabled { 1 } else { 0 }, Ordering::Relaxed);
                                if cmd.enabled {
                                    // Enable crash-safe blank overlay as well so laptop/virtual panels that ignore SC_MONITORPOWER still blank locally
                                    privacy.set_enabled(true);
                                    let _ = system_ops::turn_off_monitor();
                                } else {
                                    privacy.set_enabled(false);
                                    let _ = system_ops::wake_monitor();
                                }
                            }
                            HostActionKind::OpenTaskManager => {
                                let _ = system_ops::open_task_manager();
                            }
                            HostActionKind::SetRestoreMuteOnExit => {
                                restore_mute_on_exit.store(cmd.enabled, Ordering::Relaxed);
                                let _ = mute_tx.send(MuteCmd::SetRestoreOnExit(cmd.enabled));
                            }
                            HostActionKind::SetLockOnExit => {
                                lock_on_exit.store(cmd.enabled, Ordering::Relaxed);
                            }
                            HostActionKind::SwitchDisplay => {
                                if let Ok(idx) = cmd.arg.trim().parse::<u32>() {
                                    target_display.store(idx, Ordering::Relaxed);
                                    reload_capture_flag.store(true, Ordering::Release);
                                    force_idr_flag.store(true, Ordering::Release);
                                }
                            }
                            HostActionKind::SetResolution => {
                                let trimmed = cmd.arg.trim();
                                let restore_req = if trimmed.eq_ignore_ascii_case("restore") || trimmed.eq_ignore_ascii_case("follow") {
                                    Some(target_display.load(Ordering::Relaxed))
                                } else if let Some((idx_s, rest)) = trimmed.split_once(':') {
                                    if rest.trim().eq_ignore_ascii_case("restore") || rest.trim().eq_ignore_ascii_case("follow") {
                                        idx_s.trim().parse::<u32>().ok()
                                    } else {
                                        None
                                    }
                                } else {
                                    None
                                };
                                if let Some(idx) = restore_req {
                                    if let Err(e) = system_ops::restore_display_resolution(idx) {
                                        tracing::warn!(error = %e, arg = %cmd.arg, "restore_display_resolution failed");
                                    } else {
                                        target_display.store(idx, Ordering::Relaxed);
                                        reload_capture_flag.store(true, Ordering::Release);
                                        force_idr_flag.store(true, Ordering::Release);
                                    }
                                } else {
                                    match system_ops::parse_resolution_arg(trimmed) {
                                        Ok((idx, w, h)) => {
                                            if let Err(e) = system_ops::apply_display_resolution(idx, w, h) {
                                                tracing::warn!(error = %e, arg = %cmd.arg, "apply_display_resolution failed");
                                            } else {
                                                target_display.store(idx, Ordering::Relaxed);
                                                reload_capture_flag.store(true, Ordering::Release);
                                                force_idr_flag.store(true, Ordering::Release);
                                            }
                                        }
                                        Err(e) => {
                                            tracing::warn!(error = %e, arg = %cmd.arg, "invalid SetResolution arg");
                                        }
                                    }
                                }
                            }
                            HostActionKind::LaunchApp => {
                                if let Err(e) = system_ops::launch_quick_app(&cmd.arg) {
                                    tracing::warn!(error = %e, arg = %cmd.arg, "launch_quick_app rejected/failed");
                                }
                            }
                            HostActionKind::SetCursorVisible => {
                                show_native_cursor.store(cmd.enabled, Ordering::Relaxed);
                                force_idr_flag.store(true, Ordering::Release);
                            }
                            HostActionKind::Unspecified => {
                                // Dynamic quality/FPS/bitrate/auto/scale command from Viewer settings drawer:
                                // e.g. arg = "quality:auto=0,fps=60,bitrate=14000,chroma=420,scale=100"
                                // or shorthand numeric kbps e.g. "8000"
                                if let Some(rest) = cmd.arg.strip_prefix("quality:") {
                                    let mut requested_444 = false;
                                    for part in rest.split(',') {
                                        if let Some((k, v)) = part.split_once('=') {
                                            match k.trim() {
                                                "auto" => {
                                                    let is_auto = matches!(v.trim(), "1" | "true" | "on");
                                                    auto_quality_flag.store(is_auto, Ordering::Relaxed);
                                                }
                                                "fps" => {
                                                    if let Ok(f) = v.trim().parse::<u32>() {
                                                        let clamped = f.clamp(15, 144);
                                                        user_fps_ceiling.store(clamped, Ordering::Relaxed);
                                                        target_fps.store(clamped, Ordering::Relaxed);
                                                    }
                                                }
                                                "bitrate" => {
                                                    if let Ok(br) = v.trim().parse::<u32>() {
                                                        let clamped = br.clamp(1000, 50_000);
                                                        user_bitrate_ceiling.store(clamped, Ordering::Relaxed);
                                                        // Auto mode: the Governor owns the live bitrate (route-aware ramp);
                                                        // the preset value only seeds it when it is currently lower.
                                                        if auto_quality_flag.load(Ordering::Relaxed) {
                                                            target_bitrate.fetch_max(clamped, Ordering::Relaxed);
                                                        } else {
                                                            target_bitrate.store(clamped, Ordering::Relaxed);
                                                        }
                                                    }
                                                }
                                                "chroma" => {
                                                    requested_444 = v.trim() == "444";
                                                }
                                                "scale" => {
                                                    if let Ok(sc) = v.trim().parse::<u32>() {
                                                        user_scale_pct.store(sc.clamp(25, 100), Ordering::Relaxed);
                                                    }
                                                }
                                                _ => {}
                                            }
                                        }
                                    }
                                    let br_now = target_bitrate.load(Ordering::Relaxed);
                                    let scale_pct = user_scale_pct.load(Ordering::Relaxed);
                                    let (base_w, base_h) = if requested_444 || br_now >= 14_000 {
                                        (3840u32, 2160u32)
                                    } else {
                                        (cfg.max_width.max(1920), cfg.max_height.max(1080))
                                    };
                                    let new_max_w = ((base_w * scale_pct) / 100).max(640);
                                    let new_max_h = ((base_h * scale_pct) / 100).max(360);
                                    max_encode_w.store(new_max_w, Ordering::Release);
                                    max_encode_h.store(new_max_h, Ordering::Release);
                                    video_sender_ctrl
                                        .set_rate_hints(br_now, target_fps.load(Ordering::Relaxed));
                                    force_idr_flag.store(true, Ordering::Release);
                                    tracing::info!(
                                        auto = auto_quality_flag.load(Ordering::Relaxed),
                                        fps = target_fps.load(Ordering::Relaxed),
                                        bitrate_kbps = br_now,
                                        scale_pct,
                                        max_w = new_max_w,
                                        max_h = new_max_h,
                                        "Applied live stream quality update from Viewer"
                                    );
                                } else if let Ok(br) = cmd.arg.trim().parse::<u32>() {
                                    let clamped = br.clamp(1000, 50_000);
                                    auto_quality_flag.store(false, Ordering::Relaxed);
                                    user_bitrate_ceiling.store(clamped, Ordering::Relaxed);
                                    target_bitrate.store(clamped, Ordering::Relaxed);
                                    force_idr_flag.store(true, Ordering::Release);
                                }
                            }
                        }
                        let _ = peer
                            .send_control(qlink_proto::control::ControlMessage {
                                seq: ctrl_seq,
                                ts_ms: 0,
                                payload: Some(ControlPayload::HostStatus(build_host_status())),
                            })
                            .await;
                        ctrl_seq = ctrl_seq.wrapping_add(1);
                    }
                    Some(ControlPayload::RequestIdr(_)) => {
                        if last_client_idr_req.elapsed() >= Duration::from_millis(180) {
                            last_client_idr_req = Instant::now();
                            force_idr_flag.store(true, Ordering::Release);
                        }
                    }
                    Some(ControlPayload::Telemetry(t)) => {
                        let cur_fps = target_fps.load(Ordering::Relaxed);
                        let fps_cap = user_fps_ceiling.load(Ordering::Relaxed);
                        let br_cap = if auto_quality_flag.load(Ordering::Relaxed) {
                            50_000 // route ceiling (LAN 40 / direct 24 / relay 12 Mbps) applied in HostPeer
                        } else {
                            user_bitrate_ceiling.load(Ordering::Relaxed)
                        };
                        let decision = peer.apply_telemetry(
                            t.loss_percent,
                            Some(f64::from(t.rtt_ms)),
                            br_cap,
                            target_bitrate.load(Ordering::Relaxed),
                            cur_fps,
                            fps_cap,
                        );
                        // Only adapt bitrate automatically when Auto Quality is ON (never override user manual choice!)
                        if auto_quality_flag.load(Ordering::Relaxed) {
                            if let Some(kbps) = decision.bitrate_kbps {
                                let clamped = kbps.clamp(1_000, 50_000);
                                target_bitrate.store(clamped, Ordering::Relaxed);
                                video_sender_ctrl.set_rate_hints(clamped, cur_fps);
                            }
                        }
                    }
                    Some(ControlPayload::Clipboard(clip)) if cfg.clipboard_enabled => {
                        let _ = clip_tracker.apply_remote(&clip);
                    }
                    _ => {}
        }
    }

    stop.store(true, Ordering::Release);
    unregister_viewer_session(&peer.viewer_device_id, &peer.session_id);
    video_tx_task.abort();
    tool_dispatcher.abort();
    injector.release_all();
    if lock_on_exit.load(Ordering::Relaxed) {
        tracing::info!("Locking Windows workstation on disconnect as requested");
        let _ = qlink_advanced::lock_screen::lock_workstation();
    }
    let _ = restore_mute_on_exit.load(Ordering::Relaxed);
    peer.close();
    tracing::info!(session = %peer.session_id, "Viewer session ended; all held keys released");
}

#[cfg(windows)]
#[allow(clippy::too_many_arguments)]
fn run_win_capture_encode_loop(
    cfg: StreamConfig,
    video_q_tx: qlink_media::pipeline::FrameQueueTx<EncodedUnit>,
    stop: Arc<AtomicBool>,
    force_idr: Arc<AtomicBool>,
    target_bitrate: Arc<AtomicU32>,
    target_fps: Arc<AtomicU32>,
    target_display: Arc<AtomicU32>,
    reload_capture: Arc<AtomicBool>,
    capture_mode_label: Arc<std::sync::Mutex<String>>,
    active_monitor_rect: Arc<std::sync::Mutex<(i32, i32, u32, u32)>>,
    max_encode_w: Arc<AtomicU32>,
    max_encode_h: Arc<AtomicU32>,
    show_native_cursor: Arc<AtomicBool>,
    cursor_tx: mpsc::Sender<qlink_proto::control::CursorShape>,
) {
    let startup_started = Instant::now();
    qlink_win_codec::timer::boost_media_thread_priority();
    let waiter = qlink_win_codec::timer::HiResWaiter::new();
    // Declared before capture resources so their handles are dropped before desktop restoration.
    let mut input_desktop = desktop::InputDesktop::new().map_err(|e| {
        tracing::warn!(error = %e, "Input desktop binding unavailable; keeping current desktop");
        e
    }).ok();
    let mut active_disp = target_display.load(Ordering::Relaxed);
    let mut capturer = match capture::WinCapturer::open(active_disp) {
        Ok(c) => c,
        Err(e) => {
            tracing::error!(error = %e, "Failed to open Windows desktop capture");
            return;
        }
    };
    let capture_open_ms = startup_started.elapsed().as_secs_f64() * 1000.0;
    let update_capture_label = |cap: &capture::WinCapturer| {
        if let Ok(mut g) = capture_mode_label.lock() {
            *g = match cap {
                capture::WinCapturer::Dxgi(_) => "DXGI".into(),
                capture::WinCapturer::Gdi(_) => "GDI".into(),
            };
        }
    };
    update_capture_label(&capturer);
    let mut cur_rect = capturer.rect();
    if let Ok(mut g) = active_monitor_rect.lock() {
        *g = cur_rect;
    }
    let (src_w, src_h) = (cur_rect.2, cur_rect.3);
    let (mut enc_w, mut enc_h) = fit_dimensions(
        src_w,
        src_h,
        max_encode_w.load(Ordering::Relaxed),
        max_encode_h.load(Ordering::Relaxed),
    );
    let mut enc_fps = target_fps.load(Ordering::Relaxed).clamp(5, 144);
    let mut gpu_converter = qlink_win_codec::gpu_convert::GpuConverter::new(
        src_w,
        src_h,
        enc_w,
        enc_h,
        capturer.d3d11_device(),
    )
    .ok();
    let shared_dev = capturer
        .d3d11_device()
        .or_else(|| gpu_converter.as_ref().map(|g| g.device()));
    let mut encoder = match qlink_win_codec::mf_h264::MfH264Encoder::new_with_device(
        enc_w,
        enc_h,
        enc_fps,
        target_bitrate.load(Ordering::Relaxed),
        cfg.prefer_hw,
        shared_dev,
    ) {
        Ok(e) => e,
        Err(e) => {
            tracing::error!(error = %e, "Failed to initialize H.264 encoder");
            return;
        }
    };
    tracing::info!(
        capture = format!("{src_w}x{src_h}@({}, {})", cur_rect.0, cur_rect.1),
        encode = format!("{enc_w}x{enc_h}@{enc_fps}fps"),
        capture_mode = if capturer.is_gdi() { "GDI" } else { "DXGI" },
        encoder = %encoder.name,
        hw = encoder.is_hardware,
        zero_copy = encoder.d3d11_zero_copy && gpu_converter.is_some(),
        capture_open_ms,
        encoder_open_ms = startup_started.elapsed().as_secs_f64() * 1000.0 - capture_open_ms,
        "Live H.264 capture->encode loop started"
    );
    let mut gpu_nv12 = Vec::new();
    let mut last_bitrate = target_bitrate.load(Ordering::Relaxed);
    let mut last_frame: Option<capture::CapturedFrame> = None;
    let mut cursor_overlay = cursor::FrameCursorOverlay::default();
    let mut last_emit = Instant::now() - Duration::from_secs(2);
    let mut last_dxgi_retry = Instant::now();
    let mut cadence = qlink_media::pipeline::FrameCadence::new(Instant::now());
    let mut consecutive_encode_errors: u32 = 0;
    let mut consecutive_empty_zero_copy: u32 = 0;
    let mut failed_reconfig: Option<(u32, u32, u32)> = None;

    let rebuild_gpu_and_encoder = |cap: &capture::WinCapturer,
                                   sw: u32,
                                   sh: u32,
                                   ew: u32,
                                   eh: u32,
                                   fps: u32,
                                   br: u32,
                                   prefer_hw: bool| {
        let gpu = qlink_win_codec::gpu_convert::GpuConverter::new(
            sw,
            sh,
            ew,
            eh,
            cap.d3d11_device(),
        )
        .ok();
        let dev = cap
            .d3d11_device()
            .or_else(|| gpu.as_ref().map(|g| g.device()));
        let enc = qlink_win_codec::mf_h264::MfH264Encoder::new_with_device(
            ew, eh, fps, br, prefer_hw, dev,
        );
        (gpu, enc)
    };

    let mut wait_idr_after_drop = false;

    while !stop.load(Ordering::Relaxed) && !video_q_tx.is_closed() {
        let want_disp = target_display.load(Ordering::Relaxed);
        let cur_fps = target_fps.load(Ordering::Relaxed).clamp(5, 144);
        let mut capturer_replaced = false;

        if want_disp != active_disp || reload_capture.swap(false, Ordering::AcqRel) {
            if let Ok(new_cap) = capture::WinCapturer::open(want_disp) {
                active_disp = want_disp;
                capturer = new_cap;
                capturer_replaced = true;
            }
        } else if capturer.is_gdi() && last_dxgi_retry.elapsed() >= Duration::from_secs(3) {
            // Refresh desktop binding first so unlocking Windows / dismissing UAC lets DXGI reopen!
            last_dxgi_retry = Instant::now();
            if let Some(binding) = input_desktop.as_mut() {
                let _ = binding.refresh();
            } else {
                input_desktop = desktop::InputDesktop::new().ok();
            }
            if let Ok(new_dxgi) = capture::DxgiCapturer::open(active_disp) {
                tracing::info!(
                    adapter = %new_dxgi.adapter_name,
                    width = new_dxgi.width,
                    height = new_dxgi.height,
                    "Upgraded capture from GDI back to zero-copy DXGI"
                );
                capturer = capture::WinCapturer::Dxgi(new_dxgi);
                capturer_replaced = true;
            } else if let Some((rx, ry, rw, rh)) = capture::GdiCapturer::query_display_rect(active_disp) {
                // Also detect local resolution changes while in GDI mode so PersistentDib never clips!
                if (rx, ry, rw as u32, rh as u32) != cur_rect {
                    if let Ok(new_gdi) = capture::GdiCapturer::open_display(active_disp) {
                        capturer = capture::WinCapturer::Gdi(new_gdi);
                        capturer_replaced = true;
                    }
                }
            }
        }

        if capturer_replaced {
            update_capture_label(&capturer);
            cur_rect = capturer.rect();
            if let Ok(mut g) = active_monitor_rect.lock() {
                *g = cur_rect;
            }
            last_frame = None;
            failed_reconfig = None;
            consecutive_empty_zero_copy = 0;
            let (new_ew, new_eh) = fit_dimensions(
                cur_rect.2,
                cur_rect.3,
                max_encode_w.load(Ordering::Acquire),
                max_encode_h.load(Ordering::Acquire),
            );
            let (new_gpu, new_enc) = rebuild_gpu_and_encoder(
                &capturer,
                cur_rect.2,
                cur_rect.3,
                new_ew,
                new_eh,
                cur_fps,
                target_bitrate.load(Ordering::Relaxed),
                cfg.prefer_hw,
            );
            gpu_converter = new_gpu;
            if let Ok(enc) = new_enc {
                encoder = enc;
                enc_w = new_ew;
                enc_h = new_eh;
                enc_fps = cur_fps;
                consecutive_encode_errors = 0;
            }
            force_idr.store(true, Ordering::Release);
        }

        // Smooth encoder-only resize or FPS rate-control resync (zero DXGI/GDI capture teardown!)
        let (want_ew, want_eh) = fit_dimensions(
            cur_rect.2,
            cur_rect.3,
            max_encode_w.load(Ordering::Acquire),
            max_encode_h.load(Ordering::Acquire),
        );
        let desired_cfg = (want_ew, want_eh, cur_fps);
        if ((want_ew, want_eh) != (enc_w, enc_h) || cur_fps != enc_fps)
            && failed_reconfig != Some(desired_cfg)
        {
            let need_gpu_resize = gpu_converter
                .as_ref()
                .is_none_or(|g| g.dimensions != (cur_rect.2, cur_rect.3, want_ew, want_eh));
            if need_gpu_resize {
                gpu_converter = qlink_win_codec::gpu_convert::GpuConverter::new(
                    cur_rect.2,
                    cur_rect.3,
                    want_ew,
                    want_eh,
                    capturer.d3d11_device(),
                )
                .ok();
            }
            let dev = capturer
                .d3d11_device()
                .or_else(|| gpu_converter.as_ref().map(|g| g.device()));
            let br_now = target_bitrate.load(Ordering::Relaxed);
            // Some GPU MFTs enforce H.264 Level caps (e.g. max 60fps at 4K); fall back to 60fps
            // encoder metadata if cur_fps > 60 fails so we never enter a per-frame rebuild loop!
            let try_enc = qlink_win_codec::mf_h264::MfH264Encoder::new_with_device(
                want_ew,
                want_eh,
                cur_fps,
                br_now,
                cfg.prefer_hw,
                dev,
            )
            .or_else(|_| {
                if cur_fps > 60 {
                    qlink_win_codec::mf_h264::MfH264Encoder::new_with_device(
                        want_ew,
                        want_eh,
                        60,
                        br_now,
                        cfg.prefer_hw,
                        dev,
                    )
                } else {
                    Err(anyhow::anyhow!("encoder reconfigure failed"))
                }
            });
            match try_enc {
                Ok(new_enc) => {
                    tracing::info!(
                        encode = format!("{want_ew}x{want_eh}@{}fps (target {cur_fps}fps)", new_enc.fps),
                        encoder = %new_enc.name,
                        zero_copy = new_enc.d3d11_zero_copy && gpu_converter.is_some(),
                        "Reconfigured H.264 encoder for live resolution/FPS change"
                    );
                    encoder = new_enc;
                    enc_w = want_ew;
                    enc_h = want_eh;
                    enc_fps = cur_fps;
                    failed_reconfig = None;
                    consecutive_encode_errors = 0;
                    consecutive_empty_zero_copy = 0;
                    force_idr.store(true, Ordering::Release);
                }
                Err(e) => {
                    tracing::warn!(
                        error = %e,
                        target = format!("{want_ew}x{want_eh}@{cur_fps}fps"),
                        "Encoder live reconfigure rejected; keeping active encoder"
                    );
                    failed_reconfig = Some(desired_cfg);
                }
            }
        }

        let frame_interval = Duration::from_nanos(1_000_000_000 / u64::from(cur_fps));
        let new_br = target_bitrate.load(Ordering::Relaxed);
        if new_br != last_bitrate {
            encoder.set_bitrate_kbps(new_br);
            last_bitrate = new_br;
        }

        // Event-driven DXGI pacing: only sleep for cadence if a real frame was JUST emitted, so
        // an idle/static desktop wakes up in 0ms the instant DWM presents a new frame (cuts 4-10ms LAN lag!).
        let delay = cadence.delay(Instant::now());
        if !delay.is_zero() {
            waiter.sleep_for(delay);
        }
        let capture_started = Instant::now();
        // Shorter DXGI poll timeout (<= 8ms) ensures forced IDRs, cursor moves & bitrate changes respond fast.
        let wait_ms = frame_interval.as_millis().clamp(1, 8) as u32;

        // Fast Path: VRAM-resident capture -> VideoProcessor NV12 -> Zero-Copy (or compact NV12) encode
        let mut used_vram_path = false;
        let captured = match (&mut capturer, gpu_converter.as_ref()) {
            (capture::WinCapturer::Dxgi(dxgi), Some(gpu)) => {
                used_vram_path = true;
                match dxgi.acquire_to_gpu(wait_ms, gpu) {
                    Ok(capture::DxgiAcquireOutcome::Updated) => true,
                    Ok(capture::DxgiAcquireOutcome::PointerOnly) => false,
                    Ok(capture::DxgiAcquireOutcome::Timeout) => {
                        // Static desktop first-frame seed: grab one GDI snapshot so mobile receives
                        // its initial IDR in <50ms instead of waiting indefinitely for DWM repaint.
                        if !gpu.has_desktop_frame() {
                            if let Ok(mut gdi) = capture::GdiCapturer::open_display(active_disp) {
                                if let Ok(seed) = gdi.capture() {
                                    gpu.upload_desktop_bgra(&seed.bgra, seed.stride).is_ok()
                                } else {
                                    false
                                }
                            } else {
                                false
                            }
                        } else {
                            false
                        }
                    }
                    Err(e) => {
                        tracing::warn!(error = %e, "DXGI VRAM capture interrupted; reopening desktop capture");
                        if let Some(binding) = input_desktop.as_mut() {
                            if let Err(e) = binding.refresh() {
                                tracing::warn!(error = %e, "Input desktop refresh denied/unavailable");
                            }
                        } else {
                            input_desktop = desktop::InputDesktop::new().ok();
                        }
                        waiter.sleep_for(Duration::from_millis(120));
                        if let Ok(new_cap) = capture::WinCapturer::open(active_disp) {
                            capturer = new_cap;
                            update_capture_label(&capturer);
                            cur_rect = capturer.rect();
                            if let Ok(mut g) = active_monitor_rect.lock() {
                                *g = cur_rect;
                            }
                            last_frame = None;
                            let (new_ew, new_eh) = fit_dimensions(
                                cur_rect.2,
                                cur_rect.3,
                                max_encode_w.load(Ordering::Acquire),
                                max_encode_h.load(Ordering::Acquire),
                            );
                            let (new_gpu, new_enc) = rebuild_gpu_and_encoder(
                                &capturer,
                                cur_rect.2,
                                cur_rect.3,
                                new_ew,
                                new_eh,
                                cur_fps,
                                target_bitrate.load(Ordering::Relaxed),
                                cfg.prefer_hw,
                            );
                            gpu_converter = new_gpu;
                            if let Ok(enc) = new_enc {
                                encoder = enc;
                                enc_w = new_ew;
                                enc_h = new_eh;
                                enc_fps = cur_fps;
                                consecutive_encode_errors = 0;
                            }
                            force_idr.store(true, Ordering::Release);
                        }
                        continue;
                    }
                }
            }
            (capture::WinCapturer::Gdi(gdi), Some(gpu)) => {
                // Zero-allocation DIBSection slice directly into VRAM VideoProcessor!
                let gdi_stride = (gdi.width as usize) * 4;
                if let Ok(slice) = gdi.capture_slice() {
                    used_vram_path = true;
                    gpu.upload_desktop_bgra(slice, gdi_stride).is_ok()
                } else if let Ok(f) = gdi.capture() {
                    last_frame = Some(f);
                    true
                } else {
                    false
                }
            }
            _ => match capturer.acquire_next(wait_ms) {
                Ok(Some(f)) => {
                    last_frame = Some(f);
                    true
                }
                Ok(None) => {
                    if last_frame.is_none() {
                        if let Ok(mut gdi) = capture::GdiCapturer::open_display(active_disp) {
                            if let Ok(seed) = gdi.capture() {
                                last_frame = Some(seed);
                                true
                            } else {
                                false
                            }
                        } else {
                            false
                        }
                    } else {
                        false
                    }
                }
                Err(e) => {
                    tracing::warn!(error = %e, "Capture interrupted; reopening desktop capture");
                    if let Some(binding) = input_desktop.as_mut() {
                        if let Err(e) = binding.refresh() {
                            tracing::warn!(error = %e, "Input desktop refresh denied/unavailable");
                        }
                    } else {
                        input_desktop = desktop::InputDesktop::new().ok();
                    }
                    waiter.sleep_for(Duration::from_millis(120));
                    if let Ok(new_cap) = capture::WinCapturer::open(active_disp) {
                        capturer = new_cap;
                        update_capture_label(&capturer);
                        cur_rect = capturer.rect();
                        if let Ok(mut g) = active_monitor_rect.lock() {
                            *g = cur_rect;
                        }
                        last_frame = None;
                        failed_reconfig = None;
                        consecutive_empty_zero_copy = 0;
                        let (new_ew, new_eh) = fit_dimensions(
                            cur_rect.2,
                            cur_rect.3,
                            max_encode_w.load(Ordering::Acquire),
                            max_encode_h.load(Ordering::Acquire),
                        );
                        let (new_gpu, new_enc) = rebuild_gpu_and_encoder(
                            &capturer,
                            cur_rect.2,
                            cur_rect.3,
                            new_ew,
                            new_eh,
                            cur_fps,
                            target_bitrate.load(Ordering::Relaxed),
                            cfg.prefer_hw,
                        );
                        gpu_converter = new_gpu;
                        if let Ok(enc) = new_enc {
                            encoder = enc;
                            enc_w = new_ew;
                            enc_h = new_eh;
                            enc_fps = cur_fps;
                            consecutive_encode_errors = 0;
                        }
                        force_idr.store(true, Ordering::Release);
                    }
                    continue;
                }
            },
        };

        let cursor_changed = cursor_overlay.poll();
        if let Some(shape) = cursor_overlay.take_shape_update() {
            let _ = cursor_tx.try_send(shape);
        }
        let want_idr = force_idr.load(Ordering::Acquire);
        // Snappy 333ms keepalive keeps stream alive & telemetry smooth even on static desktops
        let keepalive_due = last_emit.elapsed() >= Duration::from_millis(333);
        let draw_cursor = show_native_cursor.load(Ordering::Relaxed);
        if !captured && !(cursor_changed && draw_cursor) && !want_idr && !keepalive_due {
            continue;
        }

        if used_vram_path {
            if gpu_converter.as_ref().is_none_or(|g| !g.has_desktop_frame()) {
                continue;
            }
        } else if last_frame.is_none() {
            continue;
        }

        let do_idr = force_idr.swap(false, Ordering::AcqRel) || wait_idr_after_drop;
        cadence.started(capture_started, frame_interval);
        let encode_res = if used_vram_path {
            let gpu = gpu_converter.as_ref().unwrap();
            let cursor_opt = if draw_cursor {
                cursor_overlay.current_cursor_for_monitor(cur_rect.0, cur_rect.1)
            } else {
                None
            };
            match gpu.render_desktop_to_nv12_surface(cursor_opt) {
                Ok(nv12_tex) => {
                    if encoder.d3d11_zero_copy {
                        match encoder.encode_d3d11_texture(&nv12_tex, do_idr) {
                            Ok(pkts) => Ok(pkts),
                            Err(e) => {
                                tracing::warn!(
                                    error = %e,
                                    encoder = %encoder.name,
                                    "Zero-copy D3D11 surface encode failed; falling back to compact NV12 readback"
                                );
                                encoder.disable_zero_copy();
                                match gpu.readback_nv12_surface(&nv12_tex, &mut gpu_nv12) {
                                    Ok(()) => encoder.encode_nv12_buffer(&gpu_nv12, do_idr),
                                    Err(re) => Err(re),
                                }
                            }
                        }
                    } else {
                        match gpu.readback_nv12_surface(&nv12_tex, &mut gpu_nv12) {
                            Ok(()) => encoder.encode_nv12_buffer(&gpu_nv12, do_idr),
                            Err(e) => Err(e),
                        }
                    }
                }
                Err(e) => {
                    tracing::warn!(error = %e, "GPU VideoProcessor render failed; disabling GPU converter");
                    gpu_converter = None;
                    encoder.disable_zero_copy();
                    Err(e)
                }
            }
        } else {
            let Some(ref mut frame) = last_frame else {
                continue;
            };
            let saved_patch = if draw_cursor {
                cursor_overlay.composite_with_patch(
                    &mut frame.bgra,
                    frame.width,
                    frame.height,
                    frame.stride,
                    cur_rect.0,
                    cur_rect.1,
                )
            } else {
                None
            };
            let res = encoder.encode_bgra(&frame.bgra, frame.width, frame.height, frame.stride, do_idr);
            if let Some(patch) = saved_patch {
                cursor::FrameCursorOverlay::restore_patch(patch, &mut frame.bgra, frame.stride);
            }
            res
        };

        match encode_res {
            Ok(packets) => {
                let completed_at = Instant::now();
                let produced = !packets.is_empty();
                for pkt in packets {
                    let keyframe = pkt.keyframe;
                    if wait_idr_after_drop {
                        if !keyframe {
                            // Suppress orphaned P-frames produced after a queue drop so Viewer NEVER decodes corrupted macroblocks!
                            force_idr.store(true, Ordering::Release);
                            continue;
                        }
                        wait_idr_after_drop = false;
                    }
                    match video_q_tx.push(
                        EncodedUnit {
                            data: pkt.data,
                            keyframe,
                            completed_at,
                            capture_started,
                        },
                        keyframe,
                    ) {
                        qlink_media::pipeline::PushOutcome::Queued { .. } => {}
                        qlink_media::pipeline::PushOutcome::Closed => return,
                        qlink_media::pipeline::PushOutcome::Dropped => {
                            wait_idr_after_drop = true;
                            force_idr.store(true, Ordering::Release);
                        }
                    }
                }
                if produced {
                    last_emit = completed_at;
                    consecutive_encode_errors = 0;
                    consecutive_empty_zero_copy = 0;
                } else if used_vram_path && encoder.d3d11_zero_copy {
                    consecutive_empty_zero_copy = consecutive_empty_zero_copy.saturating_add(1);
                    if consecutive_empty_zero_copy >= 5 {
                        tracing::warn!(
                            encoder = %encoder.name,
                            "Zero-copy D3D11 surface encode produced 5 consecutive empty outputs; falling back to compact NV12 readback"
                        );
                        encoder.disable_zero_copy();
                        consecutive_empty_zero_copy = 0;
                        force_idr.store(true, Ordering::Release);
                    }
                }
            }
            Err(e) => {
                consecutive_encode_errors = consecutive_encode_errors.saturating_add(1);
                tracing::warn!(
                    error = %e,
                    consecutive = consecutive_encode_errors,
                    "H.264 encode frame error"
                );
                if consecutive_encode_errors >= 3 {
                    tracing::warn!("H.264 encoder stalled/failed 3x consecutively; falling back to software H.264 MFT");
                    if let Ok(fallback_enc) = qlink_win_codec::mf_h264::MfH264Encoder::new(
                        enc_w,
                        enc_h,
                        cur_fps,
                        target_bitrate.load(Ordering::Relaxed),
                        false,
                    ) {
                        encoder = fallback_enc;
                        enc_fps = cur_fps;
                        consecutive_encode_errors = 0;
                        force_idr.store(true, Ordering::Release);
                    }
                }
            }
        }
    }
}

#[cfg(windows)]
fn run_win_audio_loop(tx: mpsc::Sender<(u32, u32, Vec<u8>)>, stop: Arc<AtomicBool>) {
    use qlink_win_codec::audio::{encode_stereo_adpcm, WasapiLoopback, AUDIO_FRAME_SAMPLES};
    let loopback = match WasapiLoopback::open() {
        Ok(l) => l,
        Err(e) => {
            tracing::warn!(error = %e, "Desktop audio unavailable (WASAPI Loopback)");
            return;
        }
    };
    let frame_i16 = AUDIO_FRAME_SAMPLES * 2;
    let mut pcm_accum: Vec<i16> = Vec::with_capacity(frame_i16 * 4);
    let mut seq = 1u32;
    let mut ts_48k = 0u32;

    while !stop.load(Ordering::Relaxed) && !tx.is_closed() {
        if loopback.drain_samples(&mut pcm_accum).is_err() {
            break;
        }
        while pcm_accum.len() >= frame_i16 {
            let chunk: Vec<i16> = pcm_accum.drain(..frame_i16).collect();
            // Skip transmitting dead silence to save bandwidth & CPU
            let silent = chunk.iter().all(|&s| s.unsigned_abs() < 4);
            if !silent {
                let encoded = encode_stereo_adpcm(&chunk);
                let _ = tx.try_send((seq, ts_48k, encoded));
            }
            seq = seq.wrapping_add(1);
            ts_48k = ts_48k.wrapping_add(AUDIO_FRAME_SAMPLES as u32);
        }
        std::thread::sleep(Duration::from_millis(8));
    }
}
