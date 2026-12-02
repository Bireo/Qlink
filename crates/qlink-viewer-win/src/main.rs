//! Qlink Windows Viewer Binary (`qlink-viewer-win`).
//!
//! Full Phase 1.3b Pipeline (100% Pure Rust):
//!   Connect via Free-First 4-Tier QUIC (LAN -> Public IPv6 -> IPv4 P2P -> Backup Relay)
//!   -> Adaptive RS-FEC 0-RTT Reassembly -> BatchDecodeScheduler (<=8 units / 4ms budget)
//!   -> Windows Media Foundation Low-Latency H.264 Decoder -> Native Win32 Interactive GUI Window
//!   + Real-time Mouse / Wheel / Keyboard Remote Control & Live HUD Title Bar.

mod window;

use anyhow::Result;
use clap::Parser;
use qlink_core::viewer::{ViewerConnectOptions, ViewerSession};
use qlink_core::{DeviceIdentity, ReconstructedFrame};
use qlink_media::pipeline::BatchDecodeScheduler;
use qlink_proto::control::{ControlPayload, InputEvent, RequestIdr, VideoCodec};
use std::net::SocketAddr;
use std::path::PathBuf;
use std::time::{Duration, Instant};
use tokio::sync::{mpsc, oneshot};

#[derive(Parser, Debug)]
#[command(name = "qlink-viewer-win", about = "Qlink Windows Remote Viewer (H.264 + QUIC + RS-FEC)")]
struct Args {
    /// Target Host Permanent Device ID (e.g. QL-ABCD-EFGH-IJKL-MNOP). Optional only for standalone --wol.
    #[arg(long)]
    target: Option<String>,
    /// Qlink Hub WebSocket signaling URL
    #[arg(long, env = "QLINK_HUB_URL", default_value = "ws://127.0.0.1:9000/ws")]
    hub_url: String,
    /// Optional STUN server address for IPv4 NAT discovery
    #[arg(long, env = "QLINK_STUN_ADDR")]
    stun: Option<SocketAddr>,
    /// Force backup Relay instead of Free LAN/IPv6/P2P (for testing relay path)
    #[arg(long, default_value_t = false)]
    force_relay: bool,
    /// Run without opening the Win32 desktop GUI window (CLI telemetry only)
    #[arg(long, default_value_t = false)]
    headless: bool,
    /// Disable local desktop audio playback (WASAPI Render)
    #[arg(long, default_value_t = false)]
    no_audio: bool,
    /// Path to persistent Viewer identity JSON
    #[arg(long)]
    identity: Option<PathBuf>,
    /// Disable bidirectional clipboard synchronization
    #[arg(long, default_value_t = false)]
    no_clipboard: bool,
    /// QUIC port forward spec LOCAL_PORT:REMOTE_HOST:REMOTE_PORT (repeatable)
    #[arg(long = "forward", value_name = "SPEC")]
    forwards: Vec<String>,
    /// One-shot efficiency tool: list remote directory and exit
    #[arg(long, value_name = "REMOTE_DIR")]
    ls: Option<String>,
    /// One-shot efficiency tool: resumable download from remote path (requires --local)
    #[arg(long, value_name = "REMOTE_PATH")]
    download: Option<String>,
    /// One-shot efficiency tool: resumable upload from local path (requires --remote)
    #[arg(long, value_name = "LOCAL_PATH")]
    upload: Option<PathBuf>,
    /// Local path destination for --download
    #[arg(long, value_name = "LOCAL_PATH")]
    local: Option<PathBuf>,
    /// Remote path destination for --upload
    #[arg(long, value_name = "REMOTE_PATH")]
    remote: Option<String>,
    /// Interactive persistent ConPTY remote terminal session ID (survives disconnect!)
    #[arg(long, value_name = "SESSION_ID")]
    shell: Option<String>,
    /// Remote assistance code to answer Host's salted BLAKE3 challenge
    #[arg(long, env = "QLINK_ASSIST_CODE")]
    assist_code: Option<String>,
    /// Stream local microphone audio to Host over QUIC datagram (bidirectional voice)
    #[arg(long, default_value_t = false)]
    mic: bool,
    /// Enable local Windows XInput gamepad polling (125Hz) & force-feedback rumble
    #[arg(long, default_value_t = false)]
    gamepad: bool,
    /// Request Host to enable crash-safe privacy screen on connect
    #[arg(long, default_value_t = false)]
    privacy_screen: bool,
    /// Request Host to mute physical speakers on connect
    #[arg(long, default_value_t = false)]
    mute_host: bool,
    /// One-shot security command: lock remote Windows desktop and exit
    #[arg(long, default_value_t = false)]
    lock_host: bool,
    /// Send Wake-on-LAN Magic Packet (`MAC` or `MAC@IP:PORT`; local if no --target, relayed via Host if --target set)
    #[arg(long, value_name = "MAC")]
    wol: Option<String>,
    /// Grace period for Free LAN/IPv6/UPnP/P2P punching before falling back to backup Relay (ms)
    #[arg(long, default_value_t = 4500)]
    p2p_grace_ms: u64,
    /// Run standalone P2P & NAT connectivity diagnostics (NAT type, UPnP, STUN RTT, IPv6, Overlay NICs) and exit
    #[arg(long, default_value_t = false)]
    net_diag: bool,
    /// Opt-in overlay/mesh NIC allowlist (e.g. `1` or `easytier,10.126.`); maps to QLINK_ALLOW_OVERLAY_NICS
    #[arg(long, value_name = "SPEC")]
    allow_overlay_nic: Option<String>,
    /// View-only (watch) mode: receive remote screen & audio without sending mouse/keyboard/gamepad input
    #[arg(long, default_value_t = false)]
    view_only: bool,
    /// Optional Desktop Settings keymap JSON (localOnlyShortcuts, functionShortcuts, macKeyMapping)
    #[arg(long, env = "QLINK_VIEWER_KEYMAP_JSON")]
    keymap_json: Option<String>,
    /// Preferred target streaming FPS requested from Host on connect (15..144)
    #[arg(long, default_value_t = 60)]
    fps: u32,
    /// Preferred target bitrate ceiling in kbps requested from Host on connect (1000..50000)
    #[arg(long, default_value_t = 20000)]
    bitrate_kbps: u32,
    /// Disable automatic congestion quality mode on connect (honor fixed bitrate ceiling)
    #[arg(long, default_value_t = false)]
    no_auto_quality: bool,
    /// Read JSON control notifications (e.g. control-request nudges) from parent process via stdin
    #[arg(long, default_value_t = false)]
    ipc_stdin: bool,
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
        .map(|d| d.config_dir().join("viewer-identity.json"))
        .unwrap_or_else(|| PathBuf::from("qlink-viewer-identity.json"))
}

#[tokio::main]
async fn main() -> Result<()> {
    enable_dpi_and_timer_precision();

    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| "qlink_viewer_win=info,qlink_win_codec=info,qlink_core=info,qlink_net=info".into()),
        )
        .init();

    let args = Args::parse();

    if let Some(ref spec) = args.allow_overlay_nic {
        std::env::set_var("QLINK_ALLOW_OVERLAY_NICS", spec);
    }

    // Standalone P2P & NAT diagnostic tool (no --target needed!)
    if args.net_diag {
        let report = qlink_net::diag::run_network_diagnostics(args.stun).await?;
        println!("{}", report.format_human());
        return Ok(());
    }

    // Standalone local LAN Wake-on-LAN (no --target needed!)
    if args.target.is_none() {
        if let Some(ref wol_arg) = args.wol {
            let (mac, bcast) = match wol_arg.split_once('@') {
                Some((m, a)) => (m, Some(a.parse::<SocketAddr>()?)),
                None => (wol_arg.as_str(), None),
            };
            qlink_advanced::wol::send_magic_packet(mac, bcast)?;
            println!("Wake-on-LAN Magic Packet sent to {wol_arg}");
            return Ok(());
        }
        anyhow::bail!("--target <DEVICE_ID> is required (unless using standalone --wol <MAC> or --net-diag)");
    }
    let target = args.target.clone().unwrap();

    let id_path = args.identity.unwrap_or_else(default_identity_path);
    let identity = DeviceIdentity::load_or_create(&id_path)?;

    let is_one_shot_cli = args.lock_host
        || args.wol.is_some()
        || args.ls.is_some()
        || args.download.is_some()
        || args.upload.is_some()
        || args.shell.is_some();

    let (input_tx, mut input_rx) = mpsc::channel::<InputEvent>(256);
    let fast_mouse = std::sync::Arc::new(window::FastMouseCoalescer::default());
    let (closed_tx, mut closed_rx) = oneshot::channel::<()>();
    let (shortcut_tx, mut shortcut_rx) = mpsc::channel::<window::ViewerShortcutAction>(32);

    let keymap_cfg: window::ViewerKeymapConfig = args
        .keymap_json
        .as_deref()
        .and_then(|s| serde_json::from_str(s).ok())
        .unwrap_or_default();

    // Spawn the custom frameless dark window IMMEDIATELY so the user sees the Req-2
    // pure-black connecting animation ("优化连接路径" + "退出远控") while QUIC/P2P connects!
    #[cfg(windows)]
    let gui = if !args.headless && !is_one_shot_cli {
        Some(window::spawn_viewer_window(
            format!("Qlink — {}", target),
            "正在连接服务器...".to_string(),
            args.view_only,
            input_tx.clone(),
            fast_mouse.clone(),
            shortcut_tx.clone(),
            keymap_cfg,
            closed_tx,
        ))
    } else {
        drop(closed_tx);
        None
    };

    println!("Connecting to {} via {} ...", target, args.hub_url);
    let connect_fut = ViewerSession::connect(
        &identity,
        ViewerConnectOptions {
            hub_ws_url: args.hub_url,
            stun_addr: args.stun,
            target_device_id: target.clone(),
            force_relay: args.force_relay,
            p2p_grace: Duration::from_millis(args.p2p_grace_ms),
        },
    );

    let mut session = if !args.headless && !is_one_shot_cli {
        tokio::select! {
            _ = &mut closed_rx => {
                tracing::info!("Viewer window closed during connection");
                return Ok(());
            }
            res = connect_fut => {
                match res {
                    Ok(s) => s,
                    Err(e) => {
                        #[cfg(windows)]
                        if let Some(ref w) = gui {
                            w.set_connection_status(format!("连接失败: {}", e));
                            tokio::time::sleep(Duration::from_secs(2)).await;
                            w.request_close();
                        }
                        return Err(e);
                    }
                }
            }
        }
    } else {
        connect_fut.await?
    };

    let route_label = session.path.route.label();
    #[cfg(windows)]
    if let Some(ref w) = gui {
        w.set_connection_status("正在加载桌面画面...");
    }
    println!("============================================================");
    println!("  CONNECTED TO  : {}", target);
    println!("  ROUTE         : {}", route_label);
    println!("  PEER ADDR     : {}", session.path.peer_addr);
    println!("  QUIC RTT      : {:.2} ms", session.conn.rtt().as_secs_f64() * 1000.0);
    println!("============================================================");

    // For one-shot CLI subcommands that don't enter the event loop, wait for the Host's first
    // control message: `AuthChallenge` (code-gated assist) or the initial `HostStatus`
    // (same-account). Tool streams are only served after it, so a short guess causes hangs.
    // Interactive GUI sessions handle AuthChallenge asynchronously in the main select! loop.
    if is_one_shot_cli {
        let first = tokio::time::timeout(Duration::from_secs(8), session.recv_control())
            .await
            .map_err(|_| anyhow::anyhow!("等待被控端响应超时"))?
            .ok_or_else(|| anyhow::anyhow!("被控端已断开连接"))?;
        match first.payload {
            Some(ControlPayload::AuthChallenge(challenge)) => {
                let Some(code) = args.assist_code.as_deref().filter(|c| !c.trim().is_empty()) else {
                    anyhow::bail!("对方需要远程协助验证码");
                };
                let resp = qlink_advanced::assist_auth::answer_challenge(&challenge, code);
                session.send_control(ControlPayload::AuthResponse(resp)).await?;
                let reply = tokio::time::timeout(Duration::from_secs(8), session.recv_control())
                    .await
                    .map_err(|_| anyhow::anyhow!("验证码校验超时"))?
                    .ok_or_else(|| anyhow::anyhow!("被控端已断开连接"))?;
                if let Some(ControlPayload::HostStatus(st)) = reply.payload {
                    if !st.auth_accepted {
                        anyhow::bail!("Host rejected assistance code: {}", st.auth_message);
                    }
                    println!("  ASSIST AUTH   : Verified (Salted BLAKE3)");
                }
            }
            Some(ControlPayload::HostStatus(st)) if !st.auth_accepted => {
                anyhow::bail!("被控端拒绝连接: {}", st.auth_message);
            }
            _ => {}
        }
    }

    // One-shot Phase 4 security commands (--lock-host / relayed --wol)
    if args.lock_host {
        session
            .send_control(ControlPayload::HostCommand(qlink_proto::control::HostCommand {
                action: qlink_proto::control::HostActionKind::LockWorkstation as i32,
                enabled: true,
                arg: String::new(),
            }))
            .await?;
        tokio::time::sleep(Duration::from_millis(200)).await;
        println!("Sent LockWorkStation command to {target}");
        session.close();
        return Ok(());
    }
    if let Some(ref wol_arg) = args.wol {
        session
            .send_control(ControlPayload::HostCommand(qlink_proto::control::HostCommand {
                action: qlink_proto::control::HostActionKind::SendWol as i32,
                enabled: true,
                arg: wol_arg.clone(),
            }))
            .await?;
        tokio::time::sleep(Duration::from_millis(200)).await;
        println!("Relayed Wake-on-LAN ({wol_arg}) through Host {target}");
        session.close();
        return Ok(());
    }
    if args.privacy_screen {
        let _ = session
            .send_control(ControlPayload::HostCommand(qlink_proto::control::HostCommand {
                action: qlink_proto::control::HostActionKind::SetPrivacyScreen as i32,
                enabled: true,
                arg: String::new(),
            }))
            .await;
    }
    if args.mute_host {
        let _ = session
            .send_control(ControlPayload::HostCommand(qlink_proto::control::HostCommand {
                action: qlink_proto::control::HostActionKind::SetHostMute as i32,
                enabled: true,
                arg: String::new(),
            }))
            .await;
    }

    // One-shot Phase 3 CLI efficiency modes (--ls / --download / --upload / --shell)
    if let Some(ref remote_dir) = args.ls {
        let entries = tokio::time::timeout(
            Duration::from_secs(20),
            qlink_tools::file_transfer::list_remote_dir(&session.conn, remote_dir),
        )
        .await
        .map_err(|_| anyhow::anyhow!("读取远程目录超时，请重试"))??;
        for e in entries {
            let kind = if e.is_dir { "<DIR>" } else { "     " };
            println!("{kind}  {:>12}  {}", e.size, e.name);
        }
        session.close();
        return Ok(());
    }
    if let Some(ref remote_path) = args.download {
        let local_path = args
            .local
            .as_deref()
            .ok_or_else(|| anyhow::anyhow!("--download requires --local <PATH>"))?;
        let report = qlink_tools::file_transfer::download_file_resumable(
            &session.conn,
            remote_path,
            local_path,
            0,
            |done, total| {
                let pct = if total > 0 { done as f64 * 100.0 / total as f64 } else { 100.0 };
                eprint!("\rDownloading {done}/{total} bytes ({pct:.1}%)");
            },
        )
        .await?;
        eprintln!();
        println!(
            "Download complete: {} bytes transferred (resumed from {}), BLAKE3={}",
            report.transferred_bytes, report.resumed_from_offset, report.chunk_blake3_hex
        );
        session.close();
        return Ok(());
    }
    if let Some(ref local_path) = args.upload {
        let remote_path = args
            .remote
            .as_deref()
            .ok_or_else(|| anyhow::anyhow!("--upload requires --remote <PATH>"))?;
        let report = qlink_tools::file_transfer::upload_file_resumable(
            &session.conn,
            local_path,
            remote_path,
            |done, total| {
                let pct = if total > 0 { done as f64 * 100.0 / total as f64 } else { 100.0 };
                eprint!("\rUploading {done}/{total} bytes ({pct:.1}%)");
            },
        )
        .await?;
        eprintln!();
        println!(
            "Upload complete: {} bytes transferred (resumed from {}), BLAKE3={}",
            report.transferred_bytes, report.resumed_from_offset, report.chunk_blake3_hex
        );
        session.close();
        return Ok(());
    }
    if let Some(ref shell_id) = args.shell {
        run_interactive_remote_shell(&session, shell_id).await?;
        session.close();
        return Ok(());
    }

    // Start any requested QUIC Port Forwards (内网穿透) alongside the remote desktop session
    let mut active_forwards = Vec::new();
    for spec in &args.forwards {
        let (bind, rhost, rport) = qlink_tools::port_forward::parse_forward_spec(spec)?;
        let handle =
            qlink_tools::port_forward::start_local_port_forward(session.conn.clone(), bind, rhost, rport)
                .await?;
        println!(
            "  PORT FORWARD  : {} -> {} (via E2EE QUIC)",
            handle.local_addr(),
            handle.remote_target()
        );
        active_forwards.push(handle);
    }

    // Phase 4: Local Windows XInput controller polling (125Hz) & rumble feedback
    let (rumble_tx, rumble_rx) = std::sync::mpsc::channel::<qlink_proto::control::GamepadRumble>();
    if args.gamepad && !args.view_only {
        let pad_input_tx = input_tx.clone();
        std::thread::spawn(move || {
            let mut xinput = qlink_advanced::gamepad::XInputControllerHost::open();
            loop {
                while let Ok(r) = rumble_rx.try_recv() {
                    xinput.set_rumble(&r);
                }
                for st in xinput.poll_changes() {
                    let _ = pad_input_tx.try_send(InputEvent {
                        event: Some(qlink_proto::control::InputKind::Gamepad(st)),
                    });
                }
                std::thread::sleep(Duration::from_millis(8));
            }
        });
    } else {
        drop(rumble_rx);
    }

    // Phase 4: Bidirectional remote microphone capture (Viewer -> Host `MEDIA_MIC_ADPCM 0x22`)
    let (mic_tx, mut mic_rx) = mpsc::channel::<(u32, u32, Vec<u8>)>(8);
    if args.mic && !args.view_only {
        std::thread::spawn(move || {
            #[cfg(windows)]
            {
                use qlink_win_codec::audio::{
                    encode_stereo_adpcm, WasapiMicCapture, AUDIO_FRAME_SAMPLES,
                };
                let cap = match WasapiMicCapture::open() {
                    Ok(c) => c,
                    Err(e) => {
                        tracing::warn!(error = %e, "Local microphone unavailable (WASAPI)");
                        return;
                    }
                };
                let mut pcm_buf: Vec<i16> = Vec::with_capacity(AUDIO_FRAME_SAMPLES * 4);
                let frame_samples = AUDIO_FRAME_SAMPLES * 2;
                let mut seq = 1u32;
                let mut ts_48k = 0u32;
                loop {
                    let _ = cap.drain_samples(&mut pcm_buf);
                    while pcm_buf.len() >= frame_samples {
                        let frame: Vec<i16> = pcm_buf.drain(..frame_samples).collect();
                        let encoded = encode_stereo_adpcm(&frame);
                        if mic_tx.try_send((seq, ts_48k, encoded)).is_err() {
                            break;
                        }
                        seq = seq.wrapping_add(1);
                        ts_48k = ts_48k.wrapping_add(AUDIO_FRAME_SAMPLES as u32);
                    }
                    std::thread::sleep(Duration::from_millis(5));
                }
            }
            #[cfg(not(windows))]
            let _ = mic_tx;
        });
    } else {
        drop(mic_tx);
    }

    drop(input_tx);
    drop(shortcut_tx);

    let local_audio_muted = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(args.no_audio));
    // Dedicated OS thread for WASAPI audio playback (48kHz stereo IMA-ADPCM)
    if !args.no_audio && !args.headless {
        if let Some(mut audio_rx) = session.take_audio_rx() {
            let muted_flag = local_audio_muted.clone();
            std::thread::spawn(move || {
                #[cfg(windows)]
                {
                    use qlink_win_codec::audio::{decode_stereo_adpcm, WasapiPlayer};
                    let player = match WasapiPlayer::open() {
                        Ok(p) => p,
                        Err(e) => {
                            tracing::warn!(error = %e, "Local audio playback unavailable (WASAPI)");
                            return;
                        }
                    };
                    while let Some(pkt) = audio_rx.blocking_recv() {
                        if pkt.kind == qlink_proto::media::MEDIA_AUDIO_ADPCM
                            && !muted_flag.load(std::sync::atomic::Ordering::Relaxed)
                        {
                            if let Some(pcm) = decode_stereo_adpcm(&pkt.payload) {
                                let _ = player.write_samples(&pcm);
                            }
                        }
                    }
                }
                #[cfg(not(windows))]
                let _ = (&mut audio_rx, muted_flag);
            });
        }
    }

    // Dedicated OS thread for GPU DXVA Media Foundation H.264 decoding with tight 2-slot keyframe queue
    let (dec_in_tx, mut dec_in_rx) = qlink_media::pipeline::frame_queue::<ReconstructedFrame>(2);
    let (idr_req_tx, mut idr_req_rx) = mpsc::channel::<u32>(8);
    let (hud_res_tx, mut hud_res_rx) = mpsc::channel::<(u32, u32)>(8);

    let dec_ms_tenths = std::sync::Arc::new(std::sync::atomic::AtomicU32::new(0));
    let dec_ms_tenths_for_dec = dec_ms_tenths.clone();
    #[cfg(windows)]
    let gui_for_dec = gui.clone();
    std::thread::spawn(move || {
        #[cfg(windows)]
        qlink_win_codec::timer::boost_media_thread_priority();
        #[cfg(windows)]
        let mut decoder = match qlink_win_codec::mf_h264::MfH264Decoder::new() {
            Ok(d) => Some(d),
            Err(e) => {
                tracing::error!(error = %e, "Failed to initialize H.264 decoder");
                None
            }
        };
        let mut scheduler = BatchDecodeScheduler::<ReconstructedFrame>::default();
        let mut waiting_keyframe = true;
        let mut last_size = (0u32, 0u32);

        let rt_dec = tokio::runtime::Builder::new_current_thread()
            .build()
            .expect("decode wakeup runtime");
        while let Some(first) = rt_dec.block_on(dec_in_rx.recv()) {
            let mut overflowed = scheduler.push(first);
            while let Ok(more) = dec_in_rx.try_recv() {
                overflowed |= scheduler.push(more);
            }
            if overflowed {
                waiting_keyframe = true;
                #[cfg(windows)]
                if let Some(dec) = decoder.as_mut() {
                    dec.flush();
                }
                let _ = idr_req_tx.try_send(0);
            }

            #[cfg(windows)]
            if let Some(dec) = decoder.as_mut() {
                let newest = scheduler.drain_tick(|unit| {
                    if unit.codec != VideoCodec::H264 as u8 {
                        return None;
                    }
                    if waiting_keyframe {
                        if !unit.keyframe {
                            return None;
                        }
                        waiting_keyframe = false;
                    }
                    let dec_t0 = Instant::now();
                    match dec.decode_annex_b(&unit.data, unit.rtp_ts_90k) {
                        Ok(pics) => {
                            let ms_tenths = (dec_t0.elapsed().as_secs_f64() * 10_000.0)
                                .round()
                                .clamp(1.0, 5000.0) as u32;
                            let prev = dec_ms_tenths_for_dec.load(std::sync::atomic::Ordering::Relaxed);
                            let smooth = if prev == 0 { ms_tenths } else { (prev * 3 + ms_tenths) / 4 };
                            dec_ms_tenths_for_dec.store(smooth, std::sync::atomic::Ordering::Relaxed);
                            pics.into_iter().last()
                        }
                        Err(e) => {
                            tracing::warn!(error = %e, "H.264 decode error; requesting IDR");
                            waiting_keyframe = true;
                            dec.flush();
                            let _ = idr_req_tx.try_send(unit.frame_id);
                            None
                        }
                    }
                });
                if let Some(pic) = newest {
                    if (pic.width, pic.height) != last_size {
                        last_size = (pic.width, pic.height);
                        let _ = hud_res_tx.try_send(last_size);
                    }
                    if let Some(ref w) = gui_for_dec {
                        w.present(pic.width, pic.height, pic.bgra);
                    }
                }
            }
        }
    });

    let mut video_rx = session.take_video_rx();
    let mut control_rx = session.take_control_rx();
    let mut clip_tracker = qlink_tools::clipboard::ClipboardTracker::new(&identity.device_id);
    let mut clip_tick = tokio::time::interval(Duration::from_millis(250));
    let mut clipboard_enabled = !args.no_clipboard;
    let mut live_view_only = args.view_only;
    let mut show_net_hud = true;
    let mut host_display_count = 1u32;
    let mut host_active_display = 0u32;
    let mut host_privacy_active = args.privacy_screen;
    let init_fps = args.fps.clamp(15, 144);
    let init_bitrate = args.bitrate_kbps.clamp(1000, 50_000);
    let init_auto = !args.no_auto_quality;
    let mut quality_idx = if init_auto {
        0u8
    } else if init_bitrate <= 6_000 {
        1u8
    } else if init_bitrate >= 26_000 {
        3u8
    } else {
        2u8
    };
    let mut target_fps_sel = init_fps;
    let mut startup_prefs_sent = false;
    let session_started = Instant::now();
    let mut frames = 0u64;
    let mut dropped_frames = 0u64;
    let mut last_frame_id: Option<u32> = None;
    let mut fec_frames = 0u64;
    let mut bytes = 0u64;
    let mut total_bytes_rx = 0u64;
    let mut last_fps = 0.0_f64;
    let mut last_mbps = 0.0_f64;
    let mut last_rtt = 0.0_f64;
    let mut last_frame_delay = 0.0_f64;
    let mut last_loss_pct = 0.0_f64;
    let mut current_res = (0u32, 0u32);
    let mut last_report = Instant::now();
    let mut hud_tick = tokio::time::interval(Duration::from_millis(500));

    // Optional parent IPC stdin reader (receives compact nudge capsule prompts from Qlink Desktop)
    #[cfg(windows)]
    if args.ipc_stdin {
        if let Some(gui_ipc) = gui.clone() {
            tokio::spawn(async move {
                use tokio::io::AsyncBufReadExt;
                let mut lines = tokio::io::BufReader::new(tokio::io::stdin()).lines();
                while let Ok(Some(line)) = lines.next_line().await {
                    let trimmed = line.trim();
                    if trimmed.is_empty() {
                        continue;
                    }
                    if let Ok(val) = serde_json::from_str::<serde_json::Value>(trimmed) {
                        if val.get("type").and_then(|v| v.as_str()) == Some("nudge") {
                            let from = val
                                .get("from_name")
                                .and_then(|v| v.as_str())
                                .unwrap_or("另一台设备");
                            gui_ipc.show_nudge_pill(format!("{from} 想控制此设备"));
                        }
                    }
                }
            });
        }
    }

    // Helper to sync live UI snapshot to the custom floating right sidebar immediately
    let push_ui = |gui_opt: &Option<window::ViewerWindowHandle>,
                   view_only: bool,
                   muted: bool,
                   clip: bool,
                   privacy: bool,
                   net_hud: bool,
                   disp_cnt: u32,
                   active_disp: u32,
                   q_idx: u8,
                   t_fps: u32,
                   fps: f64,
                   mbps: f64,
                   rtt_ms: f64,
                   frame_delay_ms: f64,
                   loss_pct: f64,
                   res: (u32, u32),
                   fec: u64,
                   rx_total: u64| {
        #[cfg(windows)]
        if let Some(ref w) = gui_opt {
            w.update_ui_state(window::ViewerUiState {
                view_only,
                muted,
                clipboard_enabled: clip,
                privacy_active: privacy,
                show_net_hud: net_hud,
                display_count: disp_cnt,
                active_display: active_disp,
                quality_idx: q_idx,
                target_fps: t_fps,
                route_label: route_label.to_string(),
                fps,
                mbps,
                rtt_ms,
                frame_delay_ms,
                loss_pct,
                res_w: res.0,
                res_h: res.1,
                fec_frames: fec,
                bytes_rx_total: rx_total,
                elapsed_secs: session_started.elapsed().as_secs(),
            });
        }
    };

    async fn send_startup_prefs(
        sess: &ViewerSession,
        view_only: bool,
        init_auto: bool,
        init_fps: u32,
        init_bitrate: u32,
    ) {
        let auto_i = if init_auto { 1 } else { 0 };
        let quality_arg = format!(
            "quality:auto={},fps={},bitrate={},scale=100",
            auto_i, init_fps, init_bitrate
        );
        // Unified Virtual Mouse (same as Mobile): hide native Windows cursor in control mode, show in Watch-Only mode!
        let _ = sess
            .send_control(ControlPayload::HostCommand(qlink_proto::control::HostCommand {
                action: qlink_proto::control::HostActionKind::SetCursorVisible as i32,
                enabled: view_only,
                arg: String::new(),
            }))
            .await;
        // Apply Desktop user's configured FPS, bitrate ceiling & native 2K/4K resolution immediately!
        let _ = sess
            .send_control(ControlPayload::HostCommand(qlink_proto::control::HostCommand {
                action: qlink_proto::control::HostActionKind::Unspecified as i32,
                enabled: true,
                arg: quality_arg,
            }))
            .await;
    }

    loop {
        tokio::select! {
            _ = &mut closed_rx, if !args.headless => {
                tracing::info!("Viewer window closed by user");
                break;
            }
            _ = clip_tick.tick(), if clipboard_enabled && !live_view_only => {
                if let Some(clip) = clip_tracker.poll_local_change() {
                    let _ = session.send_control(ControlPayload::Clipboard(clip)).await;
                }
            }
            Some((mseq, mts, mpayload)) = mic_rx.recv() => {
                let _ = session.send_mic_packet(mseq, mts, &mpayload);
            }
            _ = fast_mouse.notify.notified(), if !live_view_only => {
                if let Some((mx, my)) = fast_mouse.take() {
                    // 0-RTT unreliable QUIC Datagram (13 bytes, zero HOL blocking on cross-network P2P!)
                    let _ = session.send_mouse_abs_fast(mx, my);
                }
            }
            Some(ev) = input_rx.recv() => {
                if !live_view_only {
                    // Causally flush latest mouse coordinate reliably right before clicks / wheels
                    if matches!(
                        ev.event,
                        Some(qlink_proto::control::InputKind::MouseButton(_))
                            | Some(qlink_proto::control::InputKind::MouseWheel(_))
                    ) {
                        if let Some((mx, my)) = fast_mouse.take() {
                            let _ = session
                                .send_input(InputEvent {
                                    event: Some(qlink_proto::control::InputKind::MouseAbs(
                                        qlink_proto::control::MouseMoveAbs { x: mx, y: my },
                                    )),
                                })
                                .await;
                        }
                    }
                    if session.send_input(ev).await.is_err() {
                        break;
                    }
                }
            }
            Some(act) = shortcut_rx.recv() => {
                use qlink_proto::control::{HostActionKind, HostCommand, InputKind, KeyEvent};
                use window::ViewerShortcutAction;
                match act {
                    ViewerShortcutAction::ToggleViewMode => {
                        live_view_only = !live_view_only;
                        let _ = session.send_control(ControlPayload::HostCommand(HostCommand {
                            action: HostActionKind::SetCursorVisible as i32,
                            enabled: live_view_only,
                            arg: String::new(),
                        })).await;
                    }
                    ViewerShortcutAction::ToggleMute => {
                        let prev = local_audio_muted.load(std::sync::atomic::Ordering::Relaxed);
                        local_audio_muted.store(!prev, std::sync::atomic::Ordering::Relaxed);
                    }
                    ViewerShortcutAction::ToggleClipboard => {
                        clipboard_enabled = !clipboard_enabled;
                    }
                    ViewerShortcutAction::PrevScreen => {
                        let cnt = host_display_count.max(1);
                        let next = (host_active_display + cnt - 1) % cnt;
                        host_active_display = next;
                        let _ = session.send_control(ControlPayload::HostCommand(HostCommand {
                            action: HostActionKind::SwitchDisplay as i32,
                            enabled: true,
                            arg: next.to_string(),
                        })).await;
                    }
                    ViewerShortcutAction::NextScreen => {
                        let cnt = host_display_count.max(1);
                        let next = (host_active_display + 1) % cnt;
                        host_active_display = next;
                        let _ = session.send_control(ControlPayload::HostCommand(HostCommand {
                            action: HostActionKind::SwitchDisplay as i32,
                            enabled: true,
                            arg: next.to_string(),
                        })).await;
                    }
                    ViewerShortcutAction::TogglePrivacyScreen => {
                        host_privacy_active = !host_privacy_active;
                        let _ = session.send_control(ControlPayload::HostCommand(HostCommand {
                            action: HostActionKind::SetPrivacyScreen as i32,
                            enabled: host_privacy_active,
                            arg: String::new(),
                        })).await;
                    }
                    ViewerShortcutAction::ExitPrivacy => {
                        host_privacy_active = false;
                        let _ = session.send_control(ControlPayload::HostCommand(HostCommand {
                            action: HostActionKind::SetPrivacyScreen as i32,
                            enabled: false,
                            arg: String::new(),
                        })).await;
                    }
                    ViewerShortcutAction::SendCad => {
                        if !live_view_only {
                            for (vk, down) in [(0x11u32, true), (0x12, true), (0x2E, true), (0x2E, false), (0x12, false), (0x11, false)] {
                                let _ = session.send_input(InputEvent {
                                    event: Some(InputKind::Key(KeyEvent { vk_code: vk, scan_code: 0, pressed: down })),
                                }).await;
                            }
                        }
                    }
                    ViewerShortcutAction::ShowAllWindows => {
                        if !live_view_only {
                            for (vk, down) in [(0x5Bu32, true), (0x09, true), (0x09, false), (0x5B, false)] {
                                let _ = session.send_input(InputEvent {
                                    event: Some(InputKind::Key(KeyEvent { vk_code: vk, scan_code: 0, pressed: down })),
                                }).await;
                            }
                        }
                    }
                    ViewerShortcutAction::ShowDesktop => {
                        if !live_view_only {
                            for (vk, down) in [(0x5Bu32, true), (0x44, true), (0x44, false), (0x5B, false)] {
                                let _ = session.send_input(InputEvent {
                                    event: Some(InputKind::Key(KeyEvent { vk_code: vk, scan_code: 0, pressed: down })),
                                }).await;
                            }
                        }
                    }
                    ViewerShortcutAction::OpenTaskManager => {
                        if !live_view_only {
                            let _ = session.send_control(ControlPayload::HostCommand(HostCommand {
                                action: HostActionKind::OpenTaskManager as i32,
                                enabled: true,
                                arg: String::new(),
                            })).await;
                        }
                    }
                    ViewerShortcutAction::LockWorkstation => {
                        if !live_view_only {
                            let _ = session.send_control(ControlPayload::HostCommand(HostCommand {
                                action: HostActionKind::LockWorkstation as i32,
                                enabled: true,
                                arg: String::new(),
                            })).await;
                        }
                    }
                    ViewerShortcutAction::SetQualityAuto
                    | ViewerShortcutAction::SetQualitySmooth
                    | ViewerShortcutAction::SetQualityHd
                    | ViewerShortcutAction::SetQualityOriginal => {
                        let (idx, arg) = match act {
                            ViewerShortcutAction::SetQualityAuto => (0, format!("quality:auto=1,fps={},bitrate=20000,scale=100", target_fps_sel)),
                            ViewerShortcutAction::SetQualitySmooth => (1, format!("quality:auto=0,fps={},bitrate=5000,scale=75", target_fps_sel)),
                            ViewerShortcutAction::SetQualityHd => (2, format!("quality:auto=0,fps={},bitrate=16000,scale=100", target_fps_sel)),
                            _ => (3, format!("quality:auto=0,fps={},bitrate=32000,chroma=444,scale=100", target_fps_sel)),
                        };
                        quality_idx = idx;
                        let _ = session.send_control(ControlPayload::HostCommand(HostCommand {
                            action: HostActionKind::Unspecified as i32,
                            enabled: true,
                            arg,
                        })).await;
                    }
                    ViewerShortcutAction::SetFps30
                    | ViewerShortcutAction::SetFps60
                    | ViewerShortcutAction::SetFps120
                    | ViewerShortcutAction::SetFps144 => {
                        target_fps_sel = match act {
                            ViewerShortcutAction::SetFps30 => 30,
                            ViewerShortcutAction::SetFps120 => 120,
                            ViewerShortcutAction::SetFps144 => 144,
                            _ => 60,
                        };
                        let _ = session.send_control(ControlPayload::HostCommand(HostCommand {
                            action: HostActionKind::Unspecified as i32,
                            enabled: true,
                            arg: format!("quality:fps={}", target_fps_sel),
                        })).await;
                    }
                    ViewerShortcutAction::RequestIdr => {
                        let _ = session.send_control(ControlPayload::RequestIdr(RequestIdr {
                            last_received_frame_id: 0,
                        })).await;
                    }
                    ViewerShortcutAction::ToggleNetHud => {
                        show_net_hud = !show_net_hud;
                    }
                    ViewerShortcutAction::OpenFiles => {
                        let dir = std::env::var("QLINK_DOWNLOAD_DIR")
                            .ok()
                            .filter(|s| !s.trim().is_empty())
                            .map(PathBuf::from)
                            .unwrap_or_else(|| {
                                directories::UserDirs::new()
                                    .and_then(|u| u.download_dir().map(|d| d.join("Qlink")))
                                    .unwrap_or_else(|| PathBuf::from("."))
                            });
                        let _ = std::fs::create_dir_all(&dir);
                        #[cfg(windows)]
                        let _ = std::process::Command::new("explorer.exe").arg(dir).spawn();
                    }
                    ViewerShortcutAction::SwitchWindow => {
                        if !live_view_only {
                            for (vk, down) in [(0x12u32, true), (0x09, true), (0x09, false), (0x12, false)] {
                                let _ = session.send_input(InputEvent {
                                    event: Some(InputKind::Key(KeyEvent { vk_code: vk, scan_code: 0, pressed: down })),
                                }).await;
                            }
                        }
                    }
                    ViewerShortcutAction::ToggleToolbar | ViewerShortcutAction::ToggleFab | ViewerShortcutAction::ToggleAnnotate => {
                        show_net_hud = !show_net_hud;
                    }
                }
                push_ui(
                    &gui,
                    live_view_only,
                    local_audio_muted.load(std::sync::atomic::Ordering::Relaxed),
                    clipboard_enabled,
                    host_privacy_active,
                    show_net_hud,
                    host_display_count,
                    host_active_display,
                    quality_idx,
                    target_fps_sel,
                    last_fps,
                    last_mbps,
                    last_rtt,
                    last_frame_delay,
                    last_loss_pct,
                    current_res,
                    fec_frames,
                    total_bytes_rx,
                );
            }
            Some(last_id) = idr_req_rx.recv() => {
                let _ = session.send_control(ControlPayload::RequestIdr(RequestIdr {
                    last_received_frame_id: last_id,
                })).await;
            }
            Some(res) = hud_res_rx.recv() => {
                current_res = res;
            }
            ctrl = control_rx.recv() => {
                let Some(msg) = ctrl else { break };
                match msg.payload {
                    Some(ControlPayload::Cursor(shape)) => {
                        #[cfg(windows)]
                        if let Some(ref w) = gui {
                            w.set_cursor(shape);
                        }
                    }
                    Some(ControlPayload::Clipboard(clip)) if clipboard_enabled => {
                        let _ = clip_tracker.apply_remote(&clip);
                    }
                    Some(ControlPayload::Rumble(r)) if args.gamepad => {
                        let _ = rumble_tx.send(r);
                    }
                    Some(ControlPayload::AuthChallenge(challenge)) => {
                        if let Some(ref code) = args.assist_code {
                            let resp = qlink_advanced::assist_auth::answer_challenge(&challenge, code);
                            let _ = session.send_control(ControlPayload::AuthResponse(resp)).await;
                        } else {
                            tracing::error!("Host requires --assist-code for this session!");
                            #[cfg(windows)]
                            if let Some(ref w) = gui {
                                w.set_connection_status("对方需要远程协助验证码，请在主界面输入安全码后连接");
                                tokio::time::sleep(Duration::from_secs(3)).await;
                            }
                            break;
                        }
                    }
                    Some(ControlPayload::HostStatus(st)) => {
                        if !st.auth_accepted {
                            tracing::error!(reason = %st.auth_message, "Host rejected session auth");
                            #[cfg(windows)]
                            if let Some(ref w) = gui {
                                w.set_connection_status(format!("被控端拒绝连接: {}", st.auth_message));
                                tokio::time::sleep(Duration::from_secs(3)).await;
                            }
                            break;
                        }
                        if !startup_prefs_sent {
                            startup_prefs_sent = true;
                            send_startup_prefs(&session, live_view_only, init_auto, init_fps, init_bitrate).await;
                        }
                        host_active_display = st.active_display;
                        host_privacy_active = st.privacy_screen_active;
                        if let Ok(arr) = serde_json::from_str::<Vec<serde_json::Value>>(&st.displays_json) {
                            if !arr.is_empty() {
                                host_display_count = arr.len() as u32;
                            }
                        }
                    }
                    _ => {}
                }
            }
            frame = video_rx.recv() => {
                let Some(frame) = frame else { break };
                if let Some(prev_id) = last_frame_id {
                    let diff = frame.frame_id.wrapping_sub(prev_id);
                    if diff > 1 && diff < 300 {
                        dropped_frames = dropped_frames.saturating_add((diff - 1) as u64);
                    }
                }
                last_frame_id = Some(frame.frame_id);
                frames += 1;
                let flen = frame.data.len() as u64;
                bytes += flen;
                total_bytes_rx = total_bytes_rx.saturating_add(flen);
                if frame.recovered_by_fec {
                    fec_frames += 1;
                }
                let fid = frame.frame_id;
                let keyframe = frame.keyframe;
                if matches!(
                    dec_in_tx.push(frame, keyframe),
                    qlink_media::pipeline::PushOutcome::Dropped
                ) {
                    let _ = session
                        .send_control(ControlPayload::RequestIdr(RequestIdr {
                            last_received_frame_id: fid,
                        }))
                        .await;
                }
            }
            _ = hud_tick.tick() => {
                let secs = last_report.elapsed().as_secs_f64();
                if secs >= 0.5 {
                    let fps = frames as f64 / secs;
                    let mbps = (bytes as f64 * 8.0) / (secs * 1_000_000.0);
                    let rtt = session.conn.rtt().as_secs_f64() * 1000.0;
                    let dec_ms = dec_ms_tenths.load(std::sync::atomic::Ordering::Relaxed) as f64 / 10.0;
                    let frame_delay = (rtt * 0.5) + dec_ms;
                    let total_expected = frames + dropped_frames;
                    let loss_pct = if total_expected > 0 {
                        (dropped_frames as f64 * 100.0) / total_expected as f64
                    } else {
                        0.0
                    };
                    last_fps = fps;
                    last_mbps = mbps;
                    last_rtt = rtt;
                    last_frame_delay = frame_delay;
                    last_loss_pct = loss_pct;
                    let mode_tag = if live_view_only { " [观看模式]" } else { "" };
                    let mute_tag = if local_audio_muted.load(std::sync::atomic::Ordering::Relaxed) { " [静音]" } else { "" };
                    let hud = if show_net_hud {
                        format!(
                            "Qlink — {} [{}]{}{} | {}x{} | {:.1} FPS | {:.2} Mbps | RTT {:.1}ms | FEC {} | H.264",
                            target, route_label, mode_tag, mute_tag, current_res.0, current_res.1, fps, mbps, rtt, fec_frames
                        )
                    } else {
                        format!("Qlink — {}{}{}", target, mode_tag, mute_tag)
                    };
                    #[cfg(windows)]
                    if let Some(ref w) = gui {
                        w.set_title(hud.clone());
                    }
                    push_ui(
                        &gui,
                        live_view_only,
                        local_audio_muted.load(std::sync::atomic::Ordering::Relaxed),
                        clipboard_enabled,
                        host_privacy_active,
                        show_net_hud,
                        host_display_count,
                        host_active_display,
                        quality_idx,
                        target_fps_sel,
                        fps,
                        mbps,
                        rtt,
                        frame_delay,
                        loss_pct,
                        current_res,
                        fec_frames,
                        total_bytes_rx,
                    );
                    if args.headless {
                        println!("[HUD] {hud}");
                    }
                    frames = 0;
                    dropped_frames = 0;
                    fec_frames = 0;
                    bytes = 0;
                    last_report = Instant::now();
                }
            }
        }
    }

    drop(active_forwards);
    #[cfg(windows)]
    if let Some(w) = gui {
        w.request_close();
    }
    session.close();
    Ok(())
}

async fn run_interactive_remote_shell(session: &ViewerSession, session_id: &str) -> Result<()> {
    use qlink_tools::terminal::{RemoteTerminalClient, TerminalEvent};
    use std::io::Write;

    let mut term = RemoteTerminalClient::attach(&session.conn, session_id, 120, 32, None).await?;
    println!(
        "[Qlink Shell] Attached session='{}' pid={} backend={} resumed={} (type '.detach' to keep alive, '.kill' to terminate)",
        term.info.session_id, term.info.pid, term.info.backend, term.info.resumed
    );

    let (line_tx, mut line_rx) = mpsc::channel::<String>(32);
    std::thread::spawn(move || {
        let stdin = std::io::stdin();
        let mut line = String::new();
        while stdin.read_line(&mut line).map(|n| n > 0).unwrap_or(false) {
            let owned = std::mem::take(&mut line);
            if line_tx.blocking_send(owned).is_err() {
                break;
            }
        }
    });

    loop {
        tokio::select! {
            ev = term.recv_event() => {
                match ev? {
                    Some(TerminalEvent::Scrollback(bytes)) | Some(TerminalEvent::Output(bytes)) => {
                        let mut stdout = std::io::stdout().lock();
                        let _ = stdout.write_all(&bytes);
                        let _ = stdout.flush();
                    }
                    Some(TerminalEvent::Exited(code)) => {
                        println!("\n[Qlink Shell] Remote process exited with code {code}");
                        break;
                    }
                    Some(TerminalEvent::Error(e)) => {
                        eprintln!("\n[Qlink Shell Error] {e}");
                        break;
                    }
                    None => break,
                }
            }
            Some(line) = line_rx.recv() => {
                let trimmed = line.trim();
                if trimmed == ".detach" {
                    term.detach().await?;
                    println!("[Qlink Shell] Detached (remote session kept alive).");
                    break;
                }
                if trimmed == ".kill" {
                    term.kill().await?;
                    println!("[Qlink Shell] Remote session killed.");
                    break;
                }
                term.write_input(line.as_bytes()).await?;
            }
        }
    }
    Ok(())
}
