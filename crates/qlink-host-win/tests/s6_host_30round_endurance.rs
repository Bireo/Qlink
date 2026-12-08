//! Stage 6 (QLK-055) Isolated 30-Round Connect/Disconnect Endurance Test:
//! Spawns a real `qlink-hub` + real `qlink-host-win.exe` in an isolated temp directory,
//! runs 30 sequential connect -> stream/hello -> disconnect rounds with 30 distinct viewer
//! identities, samples Win32 WorkingSet (MB) and HandleCount after each disconnect, and asserts:
//!   - Steady-state memory slope <= 0.5 MB / round
//!   - Steady-state handle slope <= 2.0 handles / round

#![cfg(windows)]

use qlink_core::viewer::{ViewerConnectOptions, ViewerSession};
use qlink_core::DeviceIdentity;
use qlink_hub::security::{RateQuota, SecurityConfig};
use qlink_hub::{start_hub_with_security, HubArgs};
use qlink_proto::control::{ControlPayload, Hello, SessionRole, VideoCodec};
use std::ffi::c_void;
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

#[repr(C)]
#[derive(Default)]
struct ProcessMemoryCounters {
    cb: u32,
    page_fault_count: u32,
    peak_working_set_size: usize,
    working_set_size: usize,
    quota_peak_paged_pool_usage: usize,
    quota_paged_pool_usage: usize,
    quota_peak_non_paged_pool_usage: usize,
    quota_non_paged_pool_usage: usize,
    pagefile_usage: usize,
    peak_pagefile_usage: usize,
}

#[link(name = "kernel32")]
extern "system" {
    fn OpenProcess(desired_access: u32, inherit_handle: i32, process_id: u32) -> *mut c_void;
    fn CloseHandle(handle: *mut c_void) -> i32;
    fn GetProcessHandleCount(process: *mut c_void, handle_count: *mut u32) -> i32;
}

#[link(name = "psapi")]
extern "system" {
    fn GetProcessMemoryInfo(
        process: *mut c_void,
        ppsmem_counters: *mut ProcessMemoryCounters,
        cb: u32,
    ) -> i32;
}

const PROCESS_QUERY_LIMITED_INFORMATION: u32 = 0x1000;
const PROCESS_VM_READ: u32 = 0x0010;

fn sample_process_health(pid: u32) -> Option<(f64, u32)> {
    unsafe {
        let h = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION | PROCESS_VM_READ, 0, pid);
        if h.is_null() {
            return None;
        }
        let mut pmc = ProcessMemoryCounters {
            cb: std::mem::size_of::<ProcessMemoryCounters>() as u32,
            ..Default::default()
        };
        let mut handles: u32 = 0;
        let mem_ok = GetProcessMemoryInfo(h, &mut pmc, pmc.cb) != 0;
        let h_ok = GetProcessHandleCount(h, &mut handles) != 0;
        CloseHandle(h);
        if mem_ok && h_ok {
            Some((pmc.working_set_size as f64 / (1024.0 * 1024.0), handles))
        } else {
            None
        }
    }
}

struct ChildKillGuard(Child);
impl Drop for ChildKillGuard {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

fn unique_temp_dir(tag: &str) -> PathBuf {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos();
    let dir = std::env::temp_dir().join(format!("qlink_s6_host_{tag}_{nanos}"));
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

/// Ordinary Least Squares slope (dy / dx) for points `(x_i, y_i)`.
fn ols_slope(ys: &[f64]) -> f64 {
    let n = ys.len();
    if n < 2 {
        return 0.0;
    }
    let nf = n as f64;
    let mean_x = (nf - 1.0) / 2.0;
    let mean_y = ys.iter().sum::<f64>() / nf;
    let mut num = 0.0;
    let mut den = 0.0;
    for (i, &y) in ys.iter().enumerate() {
        let dx = i as f64 - mean_x;
        num += dx * (y - mean_y);
        den += dx * dx;
    }
    if den.abs() < 1e-12 {
        0.0
    } else {
        num / den
    }
}

#[tokio::test]
async fn s6_qlk055_30_round_connect_disconnect_memory_and_handle_slope() {
    let measure_only = std::env::var("QLINK_S6_MEASURE_ONLY")
        .ok()
        .is_some_and(|v| v == "1" || v.eq_ignore_ascii_case("true"));
    let total_rounds: usize = std::env::var("QLINK_S6_ROUNDS")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(30);

    let mut sec = SecurityConfig::default();
    sec.ip_allowlist.insert("127.0.0.1".parse().unwrap());
    sec.ws_quota = RateQuota {
        replenish_ms: 5,
        burst_size: 500,
    };
    sec.max_ws_per_ip = 256;

    let (bound, _hub) = start_hub_with_security(
        HubArgs {
            ws_bind: "127.0.0.1:0".parse().unwrap(),
            stun_bind: "127.0.0.1:0".parse().unwrap(),
            relay_bind: "127.0.0.1:0".parse().unwrap(),
            public_host: "127.0.0.1".into(),
            relay_max_mbps: 500,
        },
        None,
        sec,
    )
    .await
    .unwrap();
    let hub_ws_url = format!("ws://{}/ws", bound.ws_addr);

    let work_dir = unique_temp_dir("30round");
    let host_root = work_dir.join("host_root");
    std::fs::create_dir_all(&host_root).unwrap();
    let host_id_path = work_dir.join("host_id.json");
    let host_identity = DeviceIdentity::load_or_create(&host_id_path).unwrap();

    let host_bin = env!("CARGO_BIN_EXE_qlink-host-win");
    let child = Command::new(host_bin)
        .args([
            "--hub-url",
            &hub_ws_url,
            "--identity",
            &host_id_path.to_string_lossy(),
            "--file-root",
            &host_root.to_string_lossy(),
            "--fps",
            "30",
            "--bitrate-kbps",
            "4000",
            "--no-audio",
        ])
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .expect("spawn qlink-host-win.exe");
    let host_pid = child.id();
    let _host_guard = ChildKillGuard(child);
    tokio::time::sleep(Duration::from_millis(900)).await;

    let (base_mem, base_handles) =
        sample_process_health(host_pid).expect("sample baseline host health");

    let mut mem_series: Vec<f64> = Vec::with_capacity(total_rounds);
    let mut handle_series: Vec<f64> = Vec::with_capacity(total_rounds);
    let t0 = Instant::now();

    for round in 1..=total_rounds {
        let viewer_id = DeviceIdentity::generate();
        let viewer = ViewerSession::connect(
            &viewer_id,
            ViewerConnectOptions {
                hub_ws_url: hub_ws_url.clone(),
                stun_addr: Some(bound.stun_addr),
                target_device_id: host_identity.device_id.clone(),
                force_relay: false,
                p2p_grace: Duration::from_millis(800),
            },
        )
        .await
        .unwrap_or_else(|e| panic!("round {round} viewer connect failed: {e}"));

        let _ = viewer
            .send_control(ControlPayload::Hello(Hello {
                client_version: "2.2.0-s6".into(),
                platform: "windows".into(),
                codecs: vec![VideoCodec::H264 as i32],
                supports_444: false,
                max_fps: 30,
                max_width: 1920,
                max_height: 1080,
                protocol_version: 2,
                supports_hw_cursor_passthrough: true,
                supports_nv12_srv_shader: true,
                supports_fast_input_v2: true,
                hevc_444_decode: false,
                requested_role: SessionRole::Controller as i32,
                sender_name: format!("S6Viewer-{round}"),
                supports_opus_audio: false,
                capabilities: None,
            }))
            .await;

        tokio::time::sleep(Duration::from_millis(300)).await;
        viewer.close();
        drop(viewer);

        // Allow disconnect teardown + thread join to settle
        tokio::time::sleep(Duration::from_millis(350)).await;

        let (mem_mb, handles) = sample_process_health(host_pid)
            .unwrap_or_else(|| panic!("host exited unexpectedly at round {round}"));
        mem_series.push(mem_mb);
        handle_series.push(handles as f64);
    }

    // Post-endurance grace settle to allow CaptureRegistry reap_expired (5s+ grace) if active
    tokio::time::sleep(Duration::from_secs(6)).await;
    let (final_mem, final_handles) =
        sample_process_health(host_pid).expect("sample post-grace host health");

    let warmup_skip = if total_rounds >= 10 { 4 } else { 0 };
    let steady_mem_slope = ols_slope(&mem_series[warmup_skip..]);
    let steady_handle_slope = ols_slope(&handle_series[warmup_skip..]);
    let full_mem_slope = ols_slope(&mem_series);
    let full_handle_slope = ols_slope(&handle_series);

    eprintln!(
        "[S6-QLK055] rounds={total_rounds} elapsed_s={:.1} baseline=({base_mem:.1}MB, {base_handles}h) \
         r1=({:.1}MB, {:.0}h) r5=({:.1}MB, {:.0}h) r_last=({:.1}MB, {:.0}h) post_grace=({final_mem:.1}MB, {final_handles}h) \
         steady_slope=({steady_mem_slope:+.3}MB/r, {steady_handle_slope:+.3}h/r) \
         full_slope=({full_mem_slope:+.3}MB/r, {full_handle_slope:+.3}h/r)",
        t0.elapsed().as_secs_f64(),
        mem_series[0],
        handle_series[0],
        mem_series[warmup_skip.min(mem_series.len() - 1)],
        handle_series[warmup_skip.min(handle_series.len() - 1)],
        *mem_series.last().unwrap(),
        *handle_series.last().unwrap(),
    );

    let _ = std::fs::remove_dir_all(&work_dir);

    if !measure_only {
        assert!(
            steady_mem_slope <= 0.5,
            "QLK-055 Gate failed: memory slope {steady_mem_slope:.3} MB/round > 0.5 MB/round"
        );
        assert!(
            steady_handle_slope <= 2.0,
            "QLK-055 Gate failed: handle slope {steady_handle_slope:.3} handles/round > 2.0 handles/round"
        );
    }
}
