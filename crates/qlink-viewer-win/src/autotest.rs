//! PC-to-PC 10-Stage Extreme-Stress AutoTest Runner (`v3.0-chaos-64m-pc`).
//!
//! Mirrors the mobile v3.0 chaos suite so Windows Desktop Viewer -> Windows Host connections
//! can be stress-tested with one click from the Dev Monitor (`Ctrl+Shift+D`) or `--autotest`.

use qlink_core::viewer::{ViewerConnectOptions, ViewerSession};
use qlink_core::DeviceIdentity;
use qlink_proto::control::{
    AnnotationEvent, AnnotationOp, ClipboardSync, ControlPayload, HostActionKind, HostCommand,
    InputEvent, InputKind, KeyEvent, MouseMoveRel, QualityIntent, RequestIdr,
};
use std::io::Write;
use std::net::SocketAddr;
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
use tokio::sync::mpsc;

pub enum AutoTestCmd {
    Control(ControlPayload),
    Input(InputEvent),
}

pub struct PcAutoTestContext {
    pub identity: DeviceIdentity,
    pub hub_ws_url: String,
    pub stun_addr: Option<SocketAddr>,
    pub target_device_id: String,
    pub force_relay: bool,
    pub allow_pure_relay: bool,
    #[allow(dead_code)]
    pub assist_code: Option<String>,
    pub session_id: String,
    pub live_conn: quinn::Connection,
    pub cmd_tx: mpsc::Sender<AutoTestCmd>,
    pub latest_snap: Arc<Mutex<Option<serde_json::Value>>>,
    pub link_coord: Arc<Mutex<qlink_media::link_coordinator::LinkCoordinator>>,
    pub cancel: Arc<AtomicBool>,
    pub on_status: Arc<dyn Fn(String) + Send + Sync>,
}

fn pct(vals: &[f64], p: f64) -> f64 {
    if vals.is_empty() {
        return 0.0;
    }
    let mut s = vals.to_vec();
    s.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
    let idx = ((p / 100.0) * ((s.len() - 1) as f64)).round() as usize;
    s[idx.min(s.len() - 1)]
}

fn strip_ansi_csi(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let mut chars = input.chars().peekable();
    while let Some(c) = chars.next() {
        if c == '\x1b' {
            if matches!(chars.peek(), Some('[')) {
                chars.next();
                for nc in chars.by_ref() {
                    if ('@'..='~').contains(&nc) {
                        break;
                    }
                }
            } else if matches!(chars.peek(), Some(']')) {
                chars.next();
                while let Some(nc) = chars.next() {
                    if nc == '\x07' || (nc == '\x1b' && matches!(chars.peek(), Some('\\'))) {
                        if nc == '\x1b' {
                            chars.next();
                        }
                        break;
                    }
                }
            }
            continue;
        }
        out.push(c);
    }
    out
}

fn write_probe_file(path: &Path, size: usize, seed: u8) -> std::io::Result<()> {
    let mut f = std::fs::File::create(path)?;
    let mut block = vec![0u8; 64 * 1024];
    let mut written = 0usize;
    while written < size {
        let n = (size - written).min(block.len());
        for (i, b) in block[..n].iter_mut().enumerate() {
            let pos = written + i;
            *b = seed
                .wrapping_add((pos & 0xFF) as u8)
                .wrapping_mul(31)
                .wrapping_add(((pos >> 8) & 0xFF) as u8);
        }
        f.write_all(&block[..n])?;
        written += n;
    }
    f.flush()
}

fn verify_probe_file(path: &Path, expected_size: usize, seed: u8) -> bool {
    use std::io::Read;
    let Ok(mut f) = std::fs::File::open(path) else {
        return false;
    };
    let mut buf = vec![0u8; 64 * 1024];
    let mut checked = 0usize;
    loop {
        let Ok(n) = f.read(&mut buf) else {
            return false;
        };
        if n == 0 {
            break;
        }
        for (i, &b) in buf[..n].iter().enumerate() {
            let pos = checked + i;
            let want = seed
                .wrapping_add((pos & 0xFF) as u8)
                .wrapping_mul(31)
                .wrapping_add(((pos >> 8) & 0xFF) as u8);
            if b != want {
                return false;
            }
        }
        checked += n;
    }
    checked == expected_size
}

fn summarize_stage(
    id: &str,
    name: &str,
    snaps: &[serde_json::Value],
    extra: serde_json::Value,
) -> serde_json::Value {
    let mut fpss = Vec::new();
    let mut rtts = Vec::new();
    let mut kbss = Vec::new();
    let mut losses = Vec::new();
    let mut decs = Vec::new();
    let mut codecs = std::collections::BTreeSet::new();
    let mut local_drops = 0u64;
    let mut dropped_frames_sum = 0u64;
    let mut zero_fps_samples = 0usize;
    let mut stalls = Vec::new();
    for s in snaps {
        if let Some(v) = s.get("fps").and_then(|v| v.as_f64()) {
            fpss.push(v);
            if v < 1.0 {
                zero_fps_samples += 1;
            }
        }
        if let Some(v) = s.get("stall_ratio_pct").and_then(|v| v.as_f64()) {
            stalls.push(v.max(0.0));
        }
        dropped_frames_sum += s
            .get("dropped_frames")
            .and_then(|v| v.as_u64())
            .unwrap_or(0);
        if let Some(v) = s.get("rtt_ms").and_then(|v| v.as_f64()) {
            if v > 0.0 {
                rtts.push(v);
            }
        }
        if let Some(v) = s.get("mbps").and_then(|v| v.as_f64()) {
            kbss.push(v * 1000.0);
        }
        if let Some(v) = s.get("transport_loss_pct").and_then(|v| v.as_f64()) {
            losses.push(v);
        }
        if let Some(v) = s.get("dec_ms").and_then(|v| v.as_f64()) {
            if v > 0.0 {
                decs.push(v);
            }
        }
        if let Some(c) = s.get("codec").and_then(|v| v.as_str()) {
            if !c.is_empty() {
                codecs.insert(c.to_string());
            }
        }
        local_drops += s
            .get("local_drop_frames")
            .and_then(|v| v.as_u64())
            .unwrap_or(0);
    }
    let fps_p50 = pct(&fpss, 50.0);
    let rtt_p95 = pct(&rtts, 95.0);
    let loss_p95 = pct(&losses, 95.0);
    let mut fails = Vec::new();
    if snaps.is_empty() {
        fails.push("no_samples".to_string());
    }
    if fps_p50 < 12.0 {
        fails.push(format!("low_fps_p50:{fps_p50:.1}"));
    }
    if zero_fps_samples >= 2 {
        fails.push(format!("freeze_fps_zero:{zero_fps_samples}_samples"));
    }
    let rtt_lim = if id.contains("T7") || id.contains("T9") {
        450.0
    } else {
        260.0
    };
    if rtt_p95 > rtt_lim {
        fails.push(format!("high_rtt_p95:{rtt_p95:.1}ms"));
    }
    serde_json::json!({
        "stage_id": id,
        "stage_name": name,
        "samples": snaps.len(),
        "fps_p50": (fps_p50 * 10.0).round() / 10.0,
        "fps_min": (fpss.iter().cloned().fold(f64::INFINITY, f64::min).min(999.0) * 10.0).round() / 10.0,
        "rtt_p50_ms": (pct(&rtts, 50.0) * 10.0).round() / 10.0,
        "rtt_p95_ms": (rtt_p95 * 10.0).round() / 10.0,
        "kbps_p50": pct(&kbss, 50.0).round(),
        "kbps_max": kbss.iter().cloned().fold(0.0_f64, f64::max).round(),
        "loss_p95_pct": (loss_p95 * 100.0).round() / 100.0,
        "stall_p95_pct": (pct(&stalls, 95.0) * 10.0).round() / 10.0,
        "dropped_frames_sum": dropped_frames_sum,
        "dec_p50_ms": (pct(&decs, 50.0) * 10.0).round() / 10.0,
        "local_drop_sum": local_drops,
        "codecs": codecs.into_iter().collect::<Vec<_>>(),
        "passed": fails.is_empty(),
        "fail_reasons": fails,
        "extra": extra,
    })
}

pub async fn run_pc_autotest(ctx: PcAutoTestContext) {
    let run_id = format!(
        "at3-pc-{}",
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_millis()
    );
    let suite_t0 = Instant::now();
    let sid = ctx.session_id.clone();
    let mut reports: Vec<serde_json::Value> = Vec::new();
    let work_dir = std::env::temp_dir().join("qlink_pc_autotest");
    let _ = std::fs::create_dir_all(&work_dir);

    let send_intent = |mode: i32, kbps: u32, fps: u32, scale: u32| {
        let tx = ctx.cmd_tx.clone();
        async move {
            let _ = tx
                .send(AutoTestCmd::Control(ControlPayload::QualityIntent(
                    QualityIntent {
                        mode,
                        manual_bitrate_kbps: kbps,
                        max_fps: fps,
                        manual_scale_pct: scale,
                        allow_444: false,
                    },
                )))
                .await;
        }
    };

    let sample_window = |secs: u64| {
        let cancel = ctx.cancel.clone();
        let snap = ctx.latest_snap.clone();
        let tx = ctx.cmd_tx.clone();
        async move {
            let mut out = Vec::new();
            let ticks = (secs * 2).max(2);
            for i in 0..ticks {
                if cancel.load(Ordering::Acquire) {
                    break;
                }
                let dx = if i % 2 == 0 { 16 } else { -16 };
                let _ = tx
                    .try_send(AutoTestCmd::Input(InputEvent {
                        event: Some(InputKind::MouseRel(MouseMoveRel { dx, dy: 0 })),
                    }));
                tokio::time::sleep(Duration::from_millis(500)).await;
                if let Some(v) = snap.lock().ok().and_then(|g| g.clone()) {
                    out.push(v);
                }
            }
            out
        }
    };

    qlink_media::diagnostics::dev_telemetry().emit(
        "INFO",
        "CONNECTED",
        "autotest.suite",
        "suite_start",
        "ok",
        0,
        &run_id,
        &sid,
        &serde_json::json!({ "run_id": run_id, "stages": 10, "version": "v3.0-chaos-64m-pc" })
            .to_string(),
    );

    // T1: 35M Native Baseline
    if !ctx.cancel.load(Ordering::Acquire) {
        (ctx.on_status)("[自测 1/10] 原画35M满血基准校准...".into());
        let t0 = Instant::now();
        send_intent(0, 35_000, 60, 100).await;
        qlink_media::diagnostics::dev_telemetry().emit(
            "INFO", "CONNECTED", "autotest.stage", "stage_start", "ok", 0, &run_id, &sid,
            r#"{"idx":1,"stage_id":"T1_baseline_35m_native"}"#,
        );
        let s = sample_window(8).await;
        let rep = summarize_stage("T1_baseline_35m_native", "原画35M满血基准校准", &s, serde_json::json!({"target_kbps":35000,"fps":60}));
        let ok = rep["passed"].as_bool().unwrap_or(false);
        qlink_media::diagnostics::dev_telemetry().emit(
            if ok { "INFO" } else { "WARN" }, "CONNECTED", "autotest.stage", "stage_end",
            if ok { "ok" } else { "warn" }, t0.elapsed().as_millis() as u64, &run_id, &sid, &rep.to_string(),
        );
        reports.push(rep);
    }

    // T2: Quality Ladder (5M / 12M / 22M / 35M)
    if !ctx.cancel.load(Ordering::Acquire) {
        (ctx.on_status)("[自测 2/10] 全画质阶梯验证 (5M/12M/22M/35M)...".into());
        let t0 = Instant::now();
        qlink_media::diagnostics::dev_telemetry().emit(
            "INFO", "CONNECTED", "autotest.stage", "stage_start", "ok", 0, &run_id, &sid,
            r#"{"idx":2,"stage_id":"T2_quality_ladder_full"}"#,
        );
        let mut all = Vec::new();
        let mut subs = Vec::new();
        for (lbl, br, sc) in [
            ("smooth_5m", 5_000u32, 75u32),
            ("hd_12m", 12_000, 100),
            ("uhd_22m", 22_000, 100),
            ("original_35m", 35_000, 100),
        ] {
            if ctx.cancel.load(Ordering::Acquire) {
                break;
            }
            send_intent(0, br, 60, sc).await;
            let w = sample_window(5).await;
            subs.push(summarize_stage(lbl, lbl, &w, serde_json::json!({"target_kbps":br,"scale":sc})));
            all.extend(w);
        }
        let rep = summarize_stage("T2_quality_ladder_full", "全画质阶梯验证", &all, serde_json::json!({"tiers":subs}));
        let ok = rep["passed"].as_bool().unwrap_or(false);
        qlink_media::diagnostics::dev_telemetry().emit(
            if ok { "INFO" } else { "WARN" }, "CONNECTED", "autotest.stage", "stage_end",
            if ok { "ok" } else { "warn" }, t0.elapsed().as_millis() as u64, &run_id, &sid, &rep.to_string(),
        );
        reports.push(rep);
    }

    // T3: Scene Intents & FPS Ladder
    if !ctx.cancel.load(Ordering::Acquire) {
        (ctx.on_status)("[自测 3/10] 场景模式与帧率阶梯 (办公/游戏120/省电/自动)...".into());
        let t0 = Instant::now();
        qlink_media::diagnostics::dev_telemetry().emit(
            "INFO", "CONNECTED", "autotest.stage", "stage_start", "ok", 0, &run_id, &sid,
            r#"{"idx":3,"stage_id":"T3_scene_intents_fps"}"#,
        );
        let mut all = Vec::new();
        let mut subs = Vec::new();
        for (lbl, mode, br, fps) in [
            ("office_60", 1i32, 20_000u32, 60u32),
            ("gaming_120", 2, 25_000, 120),
            ("powersave_30", 3, 8_000, 30),
            ("auto_60", 0, 0, 60),
        ] {
            if ctx.cancel.load(Ordering::Acquire) {
                break;
            }
            send_intent(mode, br, fps, 100).await;
            let w = sample_window(4).await;
            subs.push(summarize_stage(lbl, lbl, &w, serde_json::json!({"mode":mode,"fps":fps})));
            all.extend(w);
        }
        let rep = summarize_stage("T3_scene_intents_fps", "场景模式与帧率阶梯", &all, serde_json::json!({"intents":subs}));
        let ok = rep["passed"].as_bool().unwrap_or(false);
        qlink_media::diagnostics::dev_telemetry().emit(
            if ok { "INFO" } else { "WARN" }, "CONNECTED", "autotest.stage", "stage_end",
            if ok { "ok" } else { "warn" }, t0.elapsed().as_millis() as u64, &run_id, &sid, &rep.to_string(),
        );
        reports.push(rep);
    }

    // T4: 20x Rapid Chaos Switching
    if !ctx.cancel.load(Ordering::Acquire) {
        (ctx.on_status)("[自测 4/10] 20次高频画质/帧率/编码狂切压测...".into());
        let t0 = Instant::now();
        qlink_media::diagnostics::dev_telemetry().emit(
            "INFO", "CONNECTED", "autotest.stage", "stage_start", "ok", 0, &run_id, &sid,
            r#"{"idx":4,"stage_id":"T4_rapid_chaos_switching","switches":20}"#,
        );
        let mut snaps = Vec::new();
        let steps: &[(i32, u32, u32, u32)] = &[
            (0, 5_000, 60, 75),
            (0, 35_000, 60, 100),
            (2, 22_000, 120, 100),
            (1, 12_000, 60, 100),
            (3, 6_000, 30, 80),
            (0, 0, 60, 100),
        ];
        for i in 0..20usize {
            if ctx.cancel.load(Ordering::Acquire) {
                break;
            }
            let (m, b, f, sc) = steps[i % steps.len()];
            send_intent(m, b, f, sc).await;
            if i == 8 || i == 14 {
                let codec_arg = if i == 8 { "codec:h264" } else { "codec:hevc" };
                let _ = ctx.cmd_tx.send(AutoTestCmd::Control(ControlPayload::HostCommand(HostCommand {
                    action: HostActionKind::Unspecified as i32,
                    enabled: true,
                    arg: codec_arg.into(),
                }))).await;
            }
            tokio::time::sleep(Duration::from_millis(600)).await;
            if let Some(v) = ctx.latest_snap.lock().ok().and_then(|g| g.clone()) {
                snaps.push(v);
            }
        }
        let rep = summarize_stage("T4_rapid_chaos_switching", "20次高频画质帧率编码狂切", &snaps, serde_json::json!({"switches":20}));
        let ok = rep["passed"].as_bool().unwrap_or(false);
        qlink_media::diagnostics::dev_telemetry().emit(
            if ok { "INFO" } else { "WARN" }, "CONNECTED", "autotest.stage", "stage_end",
            if ok { "ok" } else { "warn" }, t0.elapsed().as_millis() as u64, &run_id, &sid, &rep.to_string(),
        );
        reports.push(rep);
    }

    // T5: 120Hz Input + Clipboard + Annotation Storm
    if !ctx.cancel.load(Ordering::Acquire) {
        (ctx.on_status)("[自测 5/10] 120Hz键鼠风暴 + 剪贴板批注并发...".into());
        let t0 = Instant::now();
        send_intent(0, 30_000, 60, 100).await;
        qlink_media::diagnostics::dev_telemetry().emit(
            "INFO", "CONNECTED", "autotest.stage", "stage_start", "ok", 0, &run_id, &sid,
            r#"{"idx":5,"stage_id":"T5_ime_input_120hz_storm","mouse_hz":120}"#,
        );
        let _ = ctx.cmd_tx.send(AutoTestCmd::Control(ControlPayload::Clipboard(ClipboardSync {
            seq: 1,
            text: format!("QLINK_PC_AUTOTEST_{}", "X".repeat(8192)),
            source_id: ctx.identity.device_id.clone(),
        }))).await;
        let mut snaps = Vec::new();
        for step in 0..960u32 {
            if ctx.cancel.load(Ordering::Acquire) {
                break;
            }
            let angle = (step as f32 / 30.0) * std::f32::consts::TAU;
            let dx = (angle.cos() * 18.0).round() as i32;
            let dy = (angle.sin() * 18.0).round() as i32;
            let _ = ctx.cmd_tx.try_send(AutoTestCmd::Input(InputEvent {
                event: Some(InputKind::MouseRel(MouseMoveRel { dx, dy })),
            }));
            if step % 32 == 0 {
                let _ = ctx.cmd_tx.try_send(AutoTestCmd::Input(InputEvent {
                    event: Some(InputKind::Key(KeyEvent { vk_code: 0x10, scan_code: 0, pressed: true, extended: false, input_seq: 0 })),
                }));
                let _ = ctx.cmd_tx.try_send(AutoTestCmd::Input(InputEvent {
                    event: Some(InputKind::Key(KeyEvent { vk_code: 0x10, scan_code: 0, pressed: false, extended: false, input_seq: 0 })),
                }));
            }
            if step == 300 || step == 600 {
                let _ = ctx.cmd_tx.try_send(AutoTestCmd::Control(ControlPayload::RequestIdr(RequestIdr { last_received_frame_id: 0 })));
            }
            tokio::time::sleep(Duration::from_millis(8)).await;
            if step % 60 == 59 {
                if let Some(v) = ctx.latest_snap.lock().ok().and_then(|g| g.clone()) {
                    snaps.push(v);
                }
            }
        }
        let _ = ctx.cmd_tx.send(AutoTestCmd::Control(ControlPayload::Annotation(AnnotationEvent {
            op: AnnotationOp::ClearSender as i32,
            sender_id: String::new(),
            sender_name: String::new(),
            display_index: 0,
            stroke_id: 0,
            color_argb: 0,
            thickness: 0.0,
            ttl_ms: 0,
            points: Vec::new(),
        }))).await;
        let rep = summarize_stage("T5_ime_input_120hz_storm", "120Hz键鼠输入风暴+剪贴板并发", &snaps, serde_json::json!({"mouse_events":960,"key_pulses":60}));
        let ok = rep["passed"].as_bool().unwrap_or(false);
        qlink_media::diagnostics::dev_telemetry().emit(
            if ok { "INFO" } else { "WARN" }, "CONNECTED", "autotest.stage", "stage_end",
            if ok { "ok" } else { "warn" }, t0.elapsed().as_millis() as u64, &run_id, &sid, &rep.to_string(),
        );
        reports.push(rep);
    }

    // Dial isolated `qlink-bulk/2` (bound to interactive session) with fallback to live conn
    let mut _bulk_session: Option<ViewerSession> = None;
    let bulk_conn_res: anyhow::Result<(quinn::Connection, &'static str)> = match ViewerSession::connect_bulk_bound(
        &ctx.identity,
        ViewerConnectOptions {
            hub_ws_url: ctx.hub_ws_url.clone(),
            stun_addr: ctx.stun_addr,
            target_device_id: ctx.target_device_id.clone(),
            force_relay: ctx.force_relay,
            p2p_grace: Duration::from_millis(4000),
        },
        ctx.allow_pure_relay,
        Some(&sid),
    )
    .await
    {
        Ok(s) => {
            let c = s.conn.clone();
            _bulk_session = Some(s);
            Ok((c, "qlink-bulk/2"))
        }
        Err(_) => Ok((ctx.live_conn.clone(), "qlink/2-fallback")),
    };

    let make_pacer = |conn: &quinn::Connection| -> qlink_tools::BulkPaceFn {
        let coord_c = ctx.link_coord.clone();
        let is_bulk_alpn = qlink_net::identity::is_bulk_v2_connection(conn);
        Arc::new(move |bytes: usize| {
            let now = Instant::now();
            coord_c
                .lock()
                .map(|mut c| {
                    let lan_ok = c.route()
                        == qlink_media::link_coordinator::RouteBudgetKind::LanDirect
                        && !c.snapshot(now).bulk_paused;
                    if is_bulk_alpn && lan_ok {
                        Duration::ZERO
                    } else {
                        c.bulk_pace_delay(bytes, now)
                    }
                })
                .unwrap_or(Duration::ZERO)
        })
    };

    let mut remote_cleanup_dir: Option<String> = None;

    // T6: 32x16KB + 8MiB Bidirectional File Transfer
    if !ctx.cancel.load(Ordering::Acquire) {
        (ctx.on_status)("[自测 6/10] 32×16KB小文件突发 + 8MiB双向校验...".into());
        let t0 = Instant::now();
        send_intent(0, 22_000, 60, 100).await;
        qlink_media::diagnostics::dev_telemetry().emit(
            "INFO", "CONNECTED", "autotest.stage", "stage_start", "ok", 0, &run_id, &sid,
            r#"{"idx":6,"stage_id":"T6_bulk_file_small_and_8m"}"#,
        );
        let t6 = match &bulk_conn_res {
            Ok((conn, mode)) => {
                let pacer = make_pacer(conn);
                let dl_dir = tokio::time::timeout(
                    Duration::from_secs(12),
                    qlink_tools::file_transfer::list_remote_dir_with_path(conn, "DOWNLOADS"),
                )
                .await;
                let mut small_ok = 0u32;
                let mut up_ok = false;
                let mut dn_ok = false;
                let mut exact = false;
                let mut up_mbps = 0.0;
                let mut dn_mbps = 0.0;
                let mut err_s = String::new();
                if let Ok(Ok((rbase, _))) = dl_dir {
                    remote_cleanup_dir = Some(rbase.clone());
                    let sep = if rbase.ends_with('\\') || rbase.ends_with('/') { "" } else { "\\" };
                    let lp = work_dir.join("qlink_at3_pc_16k.bin");
                    if write_probe_file(&lp, 16 * 1024, 0x3A).is_ok() {
                        for i in 0..32u32 {
                            if ctx.cancel.load(Ordering::Acquire) { break; }
                            let rp = format!("{rbase}{sep}qlink_at3_s_{i}.bin");
                            if matches!(
                                tokio::time::timeout(Duration::from_secs(10), qlink_tools::file_transfer::upload_file_resumable_paced(conn, &lp, &rp, Some(&pacer), |_, _| {})).await,
                                Ok(Ok(r)) if r.total_size == 16 * 1024
                            ) {
                                small_ok += 1;
                            }
                        }
                        let _ = std::fs::remove_file(&lp);
                    }
                    const MID: usize = 8 * 1024 * 1024;
                    let lup = work_dir.join("qlink_at3_pc_8m_up.bin");
                    let ldn = work_dir.join("qlink_at3_pc_8m_dn.bin");
                    let rp = format!("{rbase}{sep}qlink_at3_8m.bin");
                    if write_probe_file(&lup, MID, 0x55).is_ok() {
                        let ut = Instant::now();
                        match tokio::time::timeout(Duration::from_secs(60), qlink_tools::file_transfer::upload_file_resumable_paced(conn, &lup, &rp, Some(&pacer), |_, _| {})).await {
                            Ok(Ok(r)) => { up_ok = r.total_size as usize == MID; up_mbps = 8.0 / ut.elapsed().as_secs_f64().max(0.001); }
                            Ok(Err(e)) => err_s = format!("8m_up: {e}"),
                            Err(_) => err_s = "8m_up_timeout".into(),
                        }
                        if up_ok {
                            let _ = std::fs::remove_file(&ldn);
                            let dt = Instant::now();
                            match tokio::time::timeout(Duration::from_secs(60), qlink_tools::file_transfer::download_file_resumable(conn, &rp, &ldn, 0, |_, _| {})).await {
                                Ok(Ok(r)) => { dn_ok = r.total_size as usize == MID; dn_mbps = 8.0 / dt.elapsed().as_secs_f64().max(0.001); exact = verify_probe_file(&ldn, MID, 0x55); }
                                Ok(Err(e)) => err_s = format!("8m_dn: {e}"),
                                Err(_) => err_s = "8m_dn_timeout".into(),
                            }
                        }
                        let _ = std::fs::remove_file(&lup);
                        let _ = std::fs::remove_file(&ldn);
                    }
                } else {
                    err_s = "list_downloads_failed".into();
                }
                let ok = small_ok == 32 && up_ok && dn_ok && exact;
                serde_json::json!({
                    "stage_id": "T6_bulk_file_small_and_8m",
                    "bulk_mode": mode,
                    "small_files_ok": small_ok,
                    "mid_8m_upload_mb_per_s": (up_mbps * 100.0).round() / 100.0,
                    "mid_8m_download_mb_per_s": (dn_mbps * 100.0).round() / 100.0,
                    "byte_exact_match": exact,
                    "error": err_s,
                    "passed": ok,
                })
            }
            Err(e) => serde_json::json!({"stage_id":"T6_bulk_file_small_and_8m","error":e.to_string(),"passed":false}),
        };
        let ok = t6["passed"].as_bool().unwrap_or(false);
        qlink_media::diagnostics::dev_telemetry().emit(
            if ok { "INFO" } else { "ERROR" }, "CONNECTED", "autotest.stage", "stage_end",
            if ok { "ok" } else { "err" }, t0.elapsed().as_millis() as u64, &run_id, &sid, &t6.to_string(),
        );
        reports.push(t6);
    }

    // T7: 64 MiB Extreme Bidirectional Stress under 30M Video
    if !ctx.cancel.load(Ordering::Acquire) {
        (ctx.on_status)("[自测 7/10] 64MiB超大文件极限双向压测 + 30M并发视频...".into());
        let t0 = Instant::now();
        send_intent(0, 30_000, 60, 100).await;
        qlink_media::diagnostics::dev_telemetry().emit(
            "INFO", "CONNECTED", "autotest.stage", "stage_start", "ok", 0, &run_id, &sid,
            r#"{"idx":7,"stage_id":"T7_bulk_file_64m_extreme","size_mib":64}"#,
        );
        let t7 = match (&bulk_conn_res, &remote_cleanup_dir) {
            (Ok((conn, mode)), Some(rbase)) => {
                const BIG: usize = 64 * 1024 * 1024;
                let sep = if rbase.ends_with('\\') || rbase.ends_with('/') { "" } else { "\\" };
                let lup = work_dir.join("qlink_at3_pc_64m_up.bin");
                let ldn = work_dir.join("qlink_at3_pc_64m_dn.bin");
                let rp = format!("{rbase}{sep}qlink_at3_64m.bin");
                let pacer = make_pacer(conn);
                let stop_s = Arc::new(AtomicBool::new(false));
                let stop_sc = stop_s.clone();
                let snap_c = ctx.latest_snap.clone();
                let sampler = tokio::spawn(async move {
                    let mut v = Vec::new();
                    while !stop_sc.load(Ordering::Acquire) {
                        tokio::time::sleep(Duration::from_millis(500)).await;
                        if let Some(s) = snap_c.lock().ok().and_then(|g| g.clone()) {
                            v.push(s);
                        }
                    }
                    v
                });
                let mut up_ok = false;
                let mut dn_ok = false;
                let mut exact = false;
                let mut up_mbps = 0.0;
                let mut dn_mbps = 0.0;
                let mut err_s = String::new();
                if write_probe_file(&lup, BIG, 0x9C).is_ok() {
                    let ut = Instant::now();
                    match tokio::time::timeout(Duration::from_secs(180), qlink_tools::file_transfer::upload_file_resumable_paced(conn, &lup, &rp, Some(&pacer), |_, _| {})).await {
                        Ok(Ok(r)) => { up_ok = r.total_size as usize == BIG; up_mbps = 64.0 / ut.elapsed().as_secs_f64().max(0.001); }
                        Ok(Err(e)) => err_s = format!("64m_up: {e}"),
                        Err(_) => err_s = "64m_up_timeout".into(),
                    }
                    if up_ok && !ctx.cancel.load(Ordering::Acquire) {
                        let _ = std::fs::remove_file(&ldn);
                        let dt = Instant::now();
                        match tokio::time::timeout(Duration::from_secs(180), qlink_tools::file_transfer::download_file_resumable(conn, &rp, &ldn, 0, |_, _| {})).await {
                            Ok(Ok(r)) => { dn_ok = r.total_size as usize == BIG; dn_mbps = 64.0 / dt.elapsed().as_secs_f64().max(0.001); exact = verify_probe_file(&ldn, BIG, 0x9C); }
                            Ok(Err(e)) => err_s = format!("64m_dn: {e}"),
                            Err(_) => err_s = "64m_dn_timeout".into(),
                        }
                    }
                    let _ = std::fs::remove_file(&lup);
                    let _ = std::fs::remove_file(&ldn);
                }
                stop_s.store(true, Ordering::Release);
                let vsnaps = sampler.await.unwrap_or_default();
                let vsum = summarize_stage("T7_video_under_64m", "64MiB期间视频质量", &vsnaps, serde_json::json!({}));
                let vok = vsum["passed"].as_bool().unwrap_or(false);
                serde_json::json!({
                    "stage_id": "T7_bulk_file_64m_extreme",
                    "bulk_mode": mode,
                    "size_mib": 64,
                    "upload_ok": up_ok,
                    "upload_mb_per_s": (up_mbps * 100.0).round() / 100.0,
                    "download_ok": dn_ok,
                    "download_mb_per_s": (dn_mbps * 100.0).round() / 100.0,
                    "byte_exact_match": exact,
                    "video_during_64m": vsum,
                    "error": err_s,
                    "passed": up_ok && dn_ok && exact && vok,
                })
            }
            _ => serde_json::json!({"stage_id":"T7_bulk_file_64m_extreme","error":"bulk_unavailable","passed":false}),
        };
        let ok = t7["passed"].as_bool().unwrap_or(false);
        qlink_media::diagnostics::dev_telemetry().emit(
            if ok { "INFO" } else { "ERROR" }, "CONNECTED", "autotest.stage", "stage_end",
            if ok { "ok" } else { "err" }, t0.elapsed().as_millis() as u64, &run_id, &sid, &t7.to_string(),
        );
        reports.push(t7);
    }

    // T8: ConPTY 120-line Flood + Backspace/Enter Ordering + Remote Cleanup
    if !ctx.cancel.load(Ordering::Acquire) {
        (ctx.on_status)("[自测 8/10] ConPTY高频刷屏 + 退格回车保序 + 清理测试文件...".into());
        let t0 = Instant::now();
        qlink_media::diagnostics::dev_telemetry().emit(
            "INFO", "CONNECTED", "autotest.stage", "stage_start", "ok", 0, &run_id, &sid,
            r#"{"idx":8,"stage_id":"T8_pty_ime_flood_verify"}"#,
        );
        let t8 = match &bulk_conn_res {
            Ok((conn, mode)) => {
                let psid = format!("at3-pc-pty-{}", &run_id[run_id.len().saturating_sub(6)..]);
                match tokio::time::timeout(
                    Duration::from_secs(8),
                    qlink_tools::terminal::RemoteTerminalClient::attach(conn, &psid, 120, 36, None),
                )
                .await
                {
                    Ok(Ok(mut term)) => {
                        let cleanup = if let Some(ref base) = remote_cleanup_dir {
                            let sep = if base.ends_with('\\') || base.ends_with('/') { "" } else { "\\" };
                            format!("del /f /q \"{base}{sep}qlink_at3_*.bin\" \"{base}{sep}qlink_at3_*.qlink-part-*\" 2>nul & ")
                        } else {
                            String::new()
                        };
                        let flood_cmd = format!("{cleanup}for /L %i in (1,1,120) do @echo QLINK_FLOOD_%i_ABCDEFGHIJKLMNOPQRSTUVWXYZ\r\n");
                        let w1 = term.write_input(flood_cmd.as_bytes()).await.is_ok();
                        let resize_ok = term.resize(140, 42).await.is_ok();
                        let mut flood_done = false;
                        let mut ime_sent = false;
                        let mut w2 = false;
                        let mut ime_ok = false;
                        let mut out_bytes = 0usize;
                        let mut accum = String::new();
                        let flood_dl = Instant::now() + Duration::from_secs(4);
                        let dl = Instant::now() + Duration::from_secs(12);
                        while Instant::now() < dl && !(flood_done && ime_ok) {
                            if !ime_sent && (flood_done || Instant::now() >= flood_dl) {
                                ime_sent = true;
                                tokio::time::sleep(Duration::from_millis(250)).await;
                                w2 = term.write_input(b"echo QLINK_IME_XX\x7f\x7fOK\r\n").await.is_ok();
                            }
                            let rem = dl.saturating_duration_since(Instant::now()).min(Duration::from_millis(500));
                            match tokio::time::timeout(rem, term.recv_event()).await {
                                Ok(Ok(Some(qlink_tools::terminal::TerminalEvent::Output(b))))
                                | Ok(Ok(Some(qlink_tools::terminal::TerminalEvent::Scrollback(b)))) => {
                                    out_bytes += b.len();
                                    accum.push_str(&strip_ansi_csi(&String::from_utf8_lossy(&b)));
                                    if accum.len() > 32768 {
                                        let mut cut = accum.len() - 16384;
                                        while cut < accum.len() && !accum.is_char_boundary(cut) { cut += 1; }
                                        accum.drain(..cut);
                                    }
                                    if accum.contains("QLINK_FLOOD_120") { flood_done = true; }
                                    if accum.contains("QLINK_IME_OK") { ime_ok = true; }
                                }
                                Err(_) => continue,
                                _ => break,
                            }
                        }
                        let _ = term.detach().await;
                        serde_json::json!({
                            "stage_id": "T8_pty_ime_flood_verify",
                            "bulk_mode": mode,
                            "write_ok": w1 && w2,
                            "resize_ok": resize_ok,
                            "flood_120_done": flood_done,
                            "ime_backspace_enter_ok": ime_ok,
                            "output_bytes": out_bytes,
                            "passed": w1 && w2 && resize_ok && ime_ok,
                        })
                    }
                    Ok(Err(e)) => serde_json::json!({"stage_id":"T8_pty_ime_flood_verify","error":e.to_string(),"passed":false}),
                    Err(_) => serde_json::json!({"stage_id":"T8_pty_ime_flood_verify","error":"pty_attach_timeout","passed":false}),
                }
            }
            Err(e) => serde_json::json!({"stage_id":"T8_pty_ime_flood_verify","error":e.to_string(),"passed":false}),
        };
        let ok = t8["passed"].as_bool().unwrap_or(false);
        qlink_media::diagnostics::dev_telemetry().emit(
            if ok { "INFO" } else { "ERROR" }, "CONNECTED", "autotest.stage", "stage_end",
            if ok { "ok" } else { "err" }, t0.elapsed().as_millis() as u64, &run_id, &sid, &t8.to_string(),
        );
        reports.push(t8);
    }

    // T9: 20s All-Channel Max Chaos (16 MiB Bulk + Switches + 120Hz Input)
    if !ctx.cancel.load(Ordering::Acquire) {
        (ctx.on_status)("[自测 9/10] 20秒全通道极限并发混沌压测...".into());
        let t0 = Instant::now();
        qlink_media::diagnostics::dev_telemetry().emit(
            "INFO", "CONNECTED", "autotest.stage", "stage_start", "ok", 0, &run_id, &sid,
            r#"{"idx":9,"stage_id":"T9_chaos_max_all_channels","duration_secs":20}"#,
        );
        let bg = if let (Ok((conn, _)), Some(rbase)) = (&bulk_conn_res, &remote_cleanup_dir) {
            let conn_c = conn.clone();
            let sep = if rbase.ends_with('\\') || rbase.ends_with('/') { "" } else { "\\" };
            let rp = format!("{rbase}{sep}qlink_at3_chaos16m.bin");
            let lp = work_dir.join("qlink_at3_pc_chaos16m.bin");
            let pacer = make_pacer(&conn_c);
            Some(tokio::spawn(async move {
                const SZ: usize = 16 * 1024 * 1024;
                if write_probe_file(&lp, SZ, 0xCC).is_err() {
                    return (false, 0.0);
                }
                let bt0 = Instant::now();
                let ok = matches!(
                    tokio::time::timeout(Duration::from_secs(45), qlink_tools::file_transfer::upload_file_resumable_paced(&conn_c, &lp, &rp, Some(&pacer), |_, _| {})).await,
                    Ok(Ok(r)) if r.total_size as usize == SZ
                );
                let mbps = 16.0 / bt0.elapsed().as_secs_f64().max(0.001);
                let _ = std::fs::remove_file(&lp);
                (ok, mbps)
            }))
        } else {
            None
        };
        let mut snaps = Vec::new();
        for sw in 0..12usize {
            if ctx.cancel.load(Ordering::Acquire) { break; }
            let (m, b, f) = match sw % 4 {
                0 => (0, 35_000, 60),
                1 => (2, 28_000, 120),
                2 => (0, 12_000, 60),
                _ => (1, 20_000, 60),
            };
            send_intent(m, b, f, 100).await;
            for tick in 0..3u32 {
                let dx = if tick % 2 == 0 { 24 } else { -24 };
                let _ = ctx.cmd_tx.try_send(AutoTestCmd::Input(InputEvent {
                    event: Some(InputKind::MouseRel(MouseMoveRel { dx, dy: 0 })),
                }));
                tokio::time::sleep(Duration::from_millis(550)).await;
                if let Some(v) = ctx.latest_snap.lock().ok().and_then(|g| g.clone()) {
                    snaps.push(v);
                }
            }
        }
        let (bg_ok, bg_mbps) = if let Some(h) = bg {
            h.await.unwrap_or((false, 0.0))
        } else {
            (false, 0.0)
        };
        let mut rep = summarize_stage(
            "T9_chaos_max_all_channels",
            "20秒全通道极限并发混沌",
            &snaps,
            serde_json::json!({"switches":12,"concurrent_16m_bulk_ok":bg_ok,"concurrent_16m_mb_per_s":(bg_mbps*100.0).round()/100.0}),
        );
        if !bg_ok || bg_mbps <= 0.0 {
            if let Some(obj) = rep.as_object_mut() {
                obj.insert("passed".into(), serde_json::json!(false));
            }
        }
        let ok = rep["passed"].as_bool().unwrap_or(false);
        qlink_media::diagnostics::dev_telemetry().emit(
            if ok { "INFO" } else { "WARN" }, "CONNECTED", "autotest.stage", "stage_end",
            if ok { "ok" } else { "warn" }, t0.elapsed().as_millis() as u64, &run_id, &sid, &rep.to_string(),
        );
        reports.push(rep);
    }

    // T10: Recovery Stability Soak
    if !ctx.cancel.load(Ordering::Acquire) {
        (ctx.on_status)("[自测 10/10] 极限轰炸后自动恢复稳态验收...".into());
        let t0 = Instant::now();
        send_intent(0, 0, 60, 100).await;
        qlink_media::diagnostics::dev_telemetry().emit(
            "INFO", "CONNECTED", "autotest.stage", "stage_start", "ok", 0, &run_id, &sid,
            r#"{"idx":10,"stage_id":"T10_recovery_stability_soak"}"#,
        );
        let s = sample_window(10).await;
        let rep = summarize_stage("T10_recovery_stability_soak", "极限轰炸后自动恢复稳态验收", &s, serde_json::json!({"mode":"auto","fps":60}));
        let ok = rep["passed"].as_bool().unwrap_or(false);
        qlink_media::diagnostics::dev_telemetry().emit(
            if ok { "INFO" } else { "WARN" }, "CONNECTED", "autotest.stage", "stage_end",
            if ok { "ok" } else { "warn" }, t0.elapsed().as_millis() as u64, &run_id, &sid, &rep.to_string(),
        );
        reports.push(rep);
    }

    let passed_cnt = reports.iter().filter(|r| r["passed"].as_bool().unwrap_or(false)).count();
    let total_cnt = reports.len();
    let cancelled = ctx.cancel.load(Ordering::Acquire);
    let summary = serde_json::json!({
        "run_id": run_id,
        "cancelled": cancelled,
        "duration_ms": suite_t0.elapsed().as_millis() as u64,
        "passed_count": passed_cnt,
        "total_count": total_cnt,
        "stages": reports,
    });
    qlink_media::diagnostics::dev_telemetry().emit(
        if passed_cnt == total_cnt && !cancelled { "INFO" } else { "WARN" },
        "CONNECTED",
        "autotest.suite",
        "suite_complete",
        "ok",
        suite_t0.elapsed().as_millis() as u64,
        &run_id,
        &sid,
        &summary.to_string(),
    );
    (ctx.on_status)(if cancelled {
        "PC 端全功能自测已取消".into()
    } else {
        format!("PC 端自测完成：{passed_cnt}/{total_cnt} 通过（已写入全量 Dev 日志）")
    });
}
