//! Stage 7 Structured Decision Audit Log, Run Manifest, and Periodic Process Resource Sampler.
//!
//! Enabled via master switch `QLINK_STAGE7_CAPTURE=1` (with `QLINK_STAGE7_DIR=<dir>`,
//! `QLINK_STAGE7_ROLE=host|viewer`). Completely disabled by default (~1-2ns `AtomicBool` check).
//!
//! Produces three complementary files alongside `perf_trace_<role>_<pid>.jsonl` and
//! `wire_tap_<role>_<pid>.pcapng`:
//! 1. `manifest_<role>_<pid>.json`: reproducible run fingerprint (version, OS, PID, QPC frequency,
//!    and every active `QLINK_*` feature/rollback switch).
//! 2. `sqc_decisions_<role>_<pid>.jsonl`: every `NetSqc` / `OperatingPoint` / `PathSwitch` /
//!    `IdrArbiter` / `Blackhole` / `DisconnectGap` decision & 1 Hz telemetry snapshot with
//!    single-writer attribution (`writer_id`) and 3-domain loss breakdown.
//! 3. `sys_resources_<role>_<pid>.jsonl`: 5-second periodic OS resource & handle sampler
//!    (PrivateBytes, WorkingSet, HandleCount, GDI/USER objects, ThreadCount, CPU user/kernel ms,
//!    plus `perf_trace` drop counters) to prove Stage 6 (`QLK-055`) zero-leak slopes on real devices.

use std::fs::{File, OpenOptions};
use std::io::{BufWriter, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{self, SyncSender, TrySendError};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

const DECISION_RING_CAPACITY: usize = 4096;

enum LogCmd {
    DecisionLine(String),
    ResourceLine(String),
    Flush(mpsc::SyncSender<()>),
    Reconfigure {
        decisions_path: PathBuf,
        resources_path: PathBuf,
        ack: mpsc::SyncSender<std::io::Result<()>>,
    },
}

static ENV_CHECKED: AtomicBool = AtomicBool::new(false);
static ENABLED: AtomicBool = AtomicBool::new(false);
static SAMPLER_STARTED: AtomicBool = AtomicBool::new(false);
static DROPPED_DECISIONS: AtomicU64 = AtomicU64::new(0);
static WRITTEN_DECISIONS: AtomicU64 = AtomicU64::new(0);
static WRITTEN_RESOURCES: AtomicU64 = AtomicU64::new(0);
static SENDER: OnceLock<SyncSender<LogCmd>> = OnceLock::new();
static OUTPUT_DIR: OnceLock<Mutex<Option<PathBuf>>> = OnceLock::new();

fn env_truthy(name: &str) -> bool {
    std::env::var(name).ok().is_some_and(|v| {
        let t = v.trim();
        t == "1"
            || t.eq_ignore_ascii_case("true")
            || t.eq_ignore_ascii_case("yes")
            || t.eq_ignore_ascii_case("on")
    })
}

fn wall_now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as u64
}

fn ensure_worker() -> &'static SyncSender<LogCmd> {
    SENDER.get_or_init(|| {
        let (tx, rx) = mpsc::sync_channel::<LogCmd>(DECISION_RING_CAPACITY);
        let _ = std::thread::Builder::new()
            .name("qlink-stage7-log-writer".into())
            .spawn(move || writer_loop(rx));
        tx
    })
}

/// Fast-path check (~1-2ns when disabled). Lazily initializes from `QLINK_STAGE7_CAPTURE`.
#[inline]
pub fn is_enabled() -> bool {
    if !ENV_CHECKED.load(Ordering::Relaxed) {
        init_from_env();
    }
    ENABLED.load(Ordering::Relaxed)
}

/// Initializes Stage 7 decision log + manifest + 5s resource sampler from environment variables:
/// - `QLINK_STAGE7_CAPTURE=1` (master switch)
/// - `QLINK_STAGE7_DIR=<dir>` (falls back to `QLINK_PERF_TRACE_DIR` or `%TEMP%\qlink-stage7-capture`)
/// - `QLINK_STAGE7_ROLE=host|viewer` (falls back to `QLINK_PERF_TRACE_ROLE` or `"proc"`)
pub fn init_from_env() -> bool {
    if ENV_CHECKED.swap(true, Ordering::AcqRel) {
        return ENABLED.load(Ordering::Relaxed);
    }
    if !env_truthy("QLINK_STAGE7_CAPTURE") {
        return false;
    }
    let dir = std::env::var("QLINK_STAGE7_DIR")
        .or_else(|_| std::env::var("QLINK_PERF_TRACE_DIR"))
        .map(PathBuf::from)
        .unwrap_or_else(|_| std::env::temp_dir().join("qlink-stage7-capture"));
    let role = std::env::var("QLINK_STAGE7_ROLE")
        .or_else(|_| std::env::var("QLINK_PERF_TRACE_ROLE"))
        .unwrap_or_else(|_| "proc".into());
    enable_in_dir(&dir, &role).is_ok()
}

/// Explicitly enables Stage 7 logging in `dir` with role prefix `role`, writes `manifest_<role>_<pid>.json`,
/// and launches the 5-second process resource sampler thread.
pub fn enable_in_dir(dir: &Path, role: &str) -> std::io::Result<PathBuf> {
    ENV_CHECKED.store(true, Ordering::Release);
    std::fs::create_dir_all(dir)?;
    let pid = std::process::id();
    let safe_role: String = role
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() || c == '-' || c == '_' { c } else { '_' })
        .collect();
    let decisions_path = dir.join(format!("sqc_decisions_{safe_role}_{pid}.jsonl"));
    let resources_path = dir.join(format!("sys_resources_{safe_role}_{pid}.jsonl"));
    let manifest_path = dir.join(format!("manifest_{safe_role}_{pid}.json"));

    let tx = ensure_worker();
    let (ack_tx, ack_rx) = mpsc::sync_channel(1);
    tx.send(LogCmd::Reconfigure {
        decisions_path,
        resources_path,
        ack: ack_tx,
    })
    .map_err(|_| std::io::Error::new(std::io::ErrorKind::BrokenPipe, "stage7 writer stopped"))?;
    ack_rx
        .recv_timeout(Duration::from_secs(5))
        .map_err(|_| std::io::Error::new(std::io::ErrorKind::TimedOut, "stage7 init timeout"))??;

    write_manifest(&manifest_path, &safe_role, pid)?;

    if let Ok(mut g) = OUTPUT_DIR.get_or_init(|| Mutex::new(None)).lock() {
        *g = Some(dir.to_path_buf());
    }
    ENABLED.store(true, Ordering::Release);
    record_resource_sample_now();
    ensure_resource_sampler_thread();
    Ok(manifest_path)
}

pub fn disable() {
    ENABLED.store(false, Ordering::Release);
}

pub fn output_dir() -> Option<PathBuf> {
    OUTPUT_DIR
        .get()
        .and_then(|m| m.lock().ok())
        .and_then(|g| g.clone())
}

pub fn flush_now() {
    if let Some(tx) = SENDER.get() {
        let (ack_tx, ack_rx) = mpsc::sync_channel(1);
        if tx.send(LogCmd::Flush(ack_tx)).is_ok() {
            let _ = ack_rx.recv_timeout(Duration::from_secs(3));
        }
    }
}

pub fn dropped_decisions() -> u64 {
    DROPPED_DECISIONS.load(Ordering::Relaxed)
}

pub fn written_decisions() -> u64 {
    WRITTEN_DECISIONS.load(Ordering::Relaxed)
}

pub fn written_resources() -> u64 {
    WRITTEN_RESOURCES.load(Ordering::Relaxed)
}

/// Emits one pre-formatted JSON object line into `sqc_decisions_<role>_<pid>.jsonl`.
/// Non-blocking: drops and increments `dropped_decisions()` if queue is saturated.
#[inline]
pub fn record_decision_json(event: &str, writer_id: &str, payload_json: &str) {
    if !is_enabled() {
        return;
    }
    let qpc_us = crate::perf_trace::qpc_now_us();
    let wall_ms = wall_now_ms();
    let line = format!(
        "{{\"qpc_us\":{qpc_us},\"wall_ms\":{wall_ms},\"event\":\"{}\",\"writer\":\"{}\",\"data\":{payload_json}}}",
        escape_json_str(event),
        escape_json_str(writer_id),
    );
    if let Some(tx) = SENDER.get() {
        match tx.try_send(LogCmd::DecisionLine(line)) {
            Ok(()) => {}
            Err(TrySendError::Full(_)) | Err(TrySendError::Disconnected(_)) => {
                DROPPED_DECISIONS.fetch_add(1, Ordering::Relaxed);
            }
        }
    }
}

fn escape_json_str(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for ch in s.chars() {
        match ch {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if (c as u32) < 0x20 => {}
            c => out.push(c),
        }
    }
    out
}

/// Collects non-sensitive `QLINK_*` feature/rollback switch values for run reproducibility.
/// Explicitly excludes any variable name that looks like a secret/key/token/password/proxy.
fn collect_safe_qlink_flags() -> Vec<(String, String)> {
    let mut out: Vec<(String, String)> = std::env::vars()
        .filter(|(k, _)| {
            if !k.starts_with("QLINK_") {
                return false;
            }
            let u = k.to_ascii_uppercase();
            !(u.contains("SECRET")
                || u.contains("TOKEN")
                || u.contains("PASSWORD")
                || u.contains("PASS")
                || u.contains("KEYSTORE")
                || u.contains("PRIV")
                || u.contains("PROXY"))
        })
        .collect();
    out.sort_by(|a, b| a.0.cmp(&b.0));
    out
}

fn write_manifest(path: &Path, role: &str, pid: u32) -> std::io::Result<()> {
    let flags = collect_safe_qlink_flags();
    let mut f = File::create(path)?;
    writeln!(f, "{{")?;
    writeln!(f, "  \"schema\": \"qlink-stage7-manifest-v1\",")?;
    writeln!(f, "  \"role\": \"{}\",", escape_json_str(role))?;
    writeln!(f, "  \"pid\": {pid},")?;
    writeln!(f, "  \"pkg_version\": \"{}\",", env!("CARGO_PKG_VERSION"))?;
    writeln!(f, "  \"os\": \"{}\",", std::env::consts::OS)?;
    writeln!(f, "  \"arch\": \"{}\",", std::env::consts::ARCH)?;
    writeln!(f, "  \"started_wall_ms\": {},", wall_now_ms())?;
    writeln!(f, "  \"started_qpc_us\": {},", crate::perf_trace::qpc_now_us())?;
    writeln!(f, "  \"flags\": {{")?;
    for (idx, (k, v)) in flags.iter().enumerate() {
        let comma = if idx + 1 < flags.len() { "," } else { "" };
        writeln!(
            f,
            "    \"{}\": \"{}\"{comma}",
            escape_json_str(k),
            escape_json_str(v)
        )?;
    }
    writeln!(f, "  }}")?;
    writeln!(f, "}}")?;
    f.flush()?;
    Ok(())
}

// -----------------------------------------------------------------------------
// Periodic OS Process Resource Sampler (Stage 6 QLK-055 leak/handle proof)
// -----------------------------------------------------------------------------

#[derive(Clone, Copy, Debug, Default)]
pub struct ProcessResourceSnapshot {
    pub qpc_us: u64,
    pub wall_ms: u64,
    pub working_set_bytes: u64,
    pub private_bytes: u64,
    pub handle_count: u32,
    pub gdi_objects: u32,
    pub user_objects: u32,
    pub thread_count: u32,
    pub cpu_user_ms: u64,
    pub cpu_kernel_ms: u64,
}

#[cfg(windows)]
pub fn sample_process_resources() -> ProcessResourceSnapshot {
    #[repr(C)]
    #[derive(Default)]
    struct ProcessMemoryCountersEx {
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
        private_usage: usize,
    }

    #[repr(C)]
    #[derive(Clone, Copy, Default)]
    struct FileTime {
        low: u32,
        high: u32,
    }

    #[repr(C)]
    struct ThreadEntry32 {
        dw_size: u32,
        cnt_usage: u32,
        th32_thread_id: u32,
        th32_owner_process_id: u32,
        tp_base_pri: i32,
        tp_delta_pri: i32,
        dw_flags: u32,
    }

    #[link(name = "kernel32")]
    extern "system" {
        fn GetCurrentProcess() -> isize;
        fn GetCurrentProcessId() -> u32;
        fn K32GetProcessMemoryInfo(
            process: isize,
            ppsmem_counters: *mut ProcessMemoryCountersEx,
            cb: u32,
        ) -> i32;
        fn GetProcessHandleCount(process: isize, pdw_handle_count: *mut u32) -> i32;
        fn GetProcessTimes(
            process: isize,
            creation: *mut FileTime,
            exit: *mut FileTime,
            kernel: *mut FileTime,
            user: *mut FileTime,
        ) -> i32;
        fn CreateToolhelp32Snapshot(flags: u32, pid: u32) -> isize;
        fn Thread32First(snapshot: isize, entry: *mut ThreadEntry32) -> i32;
        fn Thread32Next(snapshot: isize, entry: *mut ThreadEntry32) -> i32;
        fn CloseHandle(handle: isize) -> i32;
    }

    #[link(name = "user32")]
    extern "system" {
        fn GetGuiResources(process: isize, ui_flags: u32) -> u32;
    }

    const GR_GDIOBJECTS: u32 = 0;
    const GR_USEROBJECTS: u32 = 1;
    const TH32CS_SNAPTHREAD: u32 = 0x0000_0004;
    const INVALID_HANDLE_VALUE: isize = -1;

    let mut snap = ProcessResourceSnapshot {
        qpc_us: crate::perf_trace::qpc_now_us(),
        wall_ms: wall_now_ms(),
        ..Default::default()
    };

    unsafe {
        let hproc = GetCurrentProcess();
        let pid = GetCurrentProcessId();

        let mut pmc = ProcessMemoryCountersEx {
            cb: std::mem::size_of::<ProcessMemoryCountersEx>() as u32,
            ..Default::default()
        };
        if K32GetProcessMemoryInfo(hproc, &mut pmc, pmc.cb) != 0 {
            snap.working_set_bytes = pmc.working_set_size as u64;
            snap.private_bytes = pmc.private_usage as u64;
        }

        let mut handles: u32 = 0;
        if GetProcessHandleCount(hproc, &mut handles) != 0 {
            snap.handle_count = handles;
        }

        snap.gdi_objects = GetGuiResources(hproc, GR_GDIOBJECTS);
        snap.user_objects = GetGuiResources(hproc, GR_USEROBJECTS);

        let (mut cr, mut ex, mut kr, mut us) = (
            FileTime::default(),
            FileTime::default(),
            FileTime::default(),
            FileTime::default(),
        );
        if GetProcessTimes(hproc, &mut cr, &mut ex, &mut kr, &mut us) != 0 {
            let k100ns = ((kr.high as u64) << 32) | (kr.low as u64);
            let u100ns = ((us.high as u64) << 32) | (us.low as u64);
            snap.cpu_kernel_ms = k100ns / 10_000;
            snap.cpu_user_ms = u100ns / 10_000;
        }

        let hsnap = CreateToolhelp32Snapshot(TH32CS_SNAPTHREAD, 0);
        if hsnap != 0 && hsnap != INVALID_HANDLE_VALUE {
            let mut te = ThreadEntry32 {
                dw_size: std::mem::size_of::<ThreadEntry32>() as u32,
                cnt_usage: 0,
                th32_thread_id: 0,
                th32_owner_process_id: 0,
                tp_base_pri: 0,
                tp_delta_pri: 0,
                dw_flags: 0,
            };
            let mut count: u32 = 0;
            if Thread32First(hsnap, &mut te) != 0 {
                loop {
                    if te.th32_owner_process_id == pid {
                        count = count.saturating_add(1);
                    }
                    if Thread32Next(hsnap, &mut te) == 0 {
                        break;
                    }
                }
            }
            CloseHandle(hsnap);
            snap.thread_count = count;
        }
    }

    snap
}

#[cfg(any(target_os = "linux", target_os = "android"))]
pub fn sample_process_resources() -> ProcessResourceSnapshot {
    let mut snap = ProcessResourceSnapshot {
        qpc_us: crate::perf_trace::qpc_now_us(),
        wall_ms: wall_now_ms(),
        ..Default::default()
    };
    if let Ok(status) = std::fs::read_to_string("/proc/self/status") {
        for line in status.lines() {
            if let Some(rest) = line.strip_prefix("VmRSS:") {
                if let Some(kb) = rest.split_whitespace().next().and_then(|s| s.parse::<u64>().ok()) {
                    snap.working_set_bytes = kb.saturating_mul(1024);
                }
            } else if let Some(rest) = line.strip_prefix("RssAnon:") {
                if let Some(kb) = rest.split_whitespace().next().and_then(|s| s.parse::<u64>().ok()) {
                    snap.private_bytes = kb.saturating_mul(1024);
                }
            } else if let Some(rest) = line.strip_prefix("VmData:") {
                if snap.private_bytes == 0 {
                    if let Some(kb) = rest.split_whitespace().next().and_then(|s| s.parse::<u64>().ok()) {
                        snap.private_bytes = kb.saturating_mul(1024);
                    }
                }
            } else if let Some(rest) = line.strip_prefix("Threads:") {
                if let Some(n) = rest.split_whitespace().next().and_then(|s| s.parse::<u32>().ok()) {
                    snap.thread_count = n;
                }
            }
        }
    }
    if let Ok(rd) = std::fs::read_dir("/proc/self/fd") {
        snap.handle_count = rd.count().min(u32::MAX as usize) as u32;
    }
    if let Ok(stat) = std::fs::read_to_string("/proc/self/stat") {
        if let Some(idx) = stat.rfind(')') {
            let parts: Vec<&str> = stat[idx + 1..].split_whitespace().collect();
            if parts.len() > 12 {
                if let Ok(ut) = parts[11].parse::<u64>() {
                    snap.cpu_user_ms = ut.saturating_mul(10);
                }
                if let Ok(st) = parts[12].parse::<u64>() {
                    snap.cpu_kernel_ms = st.saturating_mul(10);
                }
            }
        }
    }
    snap
}

#[cfg(any(target_os = "ios", target_os = "macos"))]
pub fn sample_process_resources() -> ProcessResourceSnapshot {
    #[repr(C)]
    #[derive(Default)]
    struct MachTimeValue {
        seconds: i32,
        microseconds: i32,
    }
    #[repr(C)]
    #[derive(Default)]
    struct MachTaskBasicInfo {
        virtual_size: u64,
        resident_size: u64,
        resident_size_max: u64,
        user_time: MachTimeValue,
        system_time: MachTimeValue,
        policy: i32,
        suspend_count: i32,
    }
    extern "C" {
        fn mach_task_self() -> u32;
        fn task_info(
            target_task: u32,
            flavor: u32,
            task_info_out: *mut i32,
            task_info_out_cnt: *mut u32,
        ) -> i32;
        fn task_threads(
            target_task: u32,
            act_list: *mut *mut u32,
            act_list_cnt: *mut u32,
        ) -> i32;
        fn vm_deallocate(target_task: u32, address: usize, size: usize) -> i32;
    }
    const MACH_TASK_BASIC_INFO: u32 = 20;
    let mut snap = ProcessResourceSnapshot {
        qpc_us: crate::perf_trace::qpc_now_us(),
        wall_ms: wall_now_ms(),
        ..Default::default()
    };
    unsafe {
        let task = mach_task_self();
        let mut info = MachTaskBasicInfo::default();
        let mut count = (std::mem::size_of::<MachTaskBasicInfo>() / std::mem::size_of::<i32>()) as u32;
        if task_info(
            task,
            MACH_TASK_BASIC_INFO,
            (&mut info as *mut MachTaskBasicInfo).cast::<i32>(),
            &mut count,
        ) == 0
        {
            snap.working_set_bytes = info.resident_size;
            snap.private_bytes = info.resident_size;
            snap.cpu_user_ms = (info.user_time.seconds.max(0) as u64)
                .saturating_mul(1000)
                .saturating_add((info.user_time.microseconds.max(0) as u64) / 1000);
            snap.cpu_kernel_ms = (info.system_time.seconds.max(0) as u64)
                .saturating_mul(1000)
                .saturating_add((info.system_time.microseconds.max(0) as u64) / 1000);
        }
        let mut list: *mut u32 = std::ptr::null_mut();
        let mut tcnt: u32 = 0;
        if task_threads(task, &mut list, &mut tcnt) == 0 {
            snap.thread_count = tcnt;
            if !list.is_null() && tcnt > 0 {
                let bytes = (tcnt as usize).saturating_mul(std::mem::size_of::<u32>());
                let _ = vm_deallocate(task, list as usize, bytes);
            }
        }
    }
    snap
}

#[cfg(not(any(windows, target_os = "linux", target_os = "android", target_os = "ios", target_os = "macos")))]
pub fn sample_process_resources() -> ProcessResourceSnapshot {
    ProcessResourceSnapshot {
        qpc_us: crate::perf_trace::qpc_now_us(),
        wall_ms: wall_now_ms(),
        ..Default::default()
    }
}

pub fn record_resource_sample_now() {
    if !ENABLED.load(Ordering::Relaxed) {
        return;
    }
    let s = sample_process_resources();
    let pt_w = crate::perf_trace::written_records();
    let pt_d = crate::perf_trace::dropped_records();
    let dec_d = DROPPED_DECISIONS.load(Ordering::Relaxed);
    let line = format!(
        "{{\"qpc_us\":{},\"wall_ms\":{},\"working_set_bytes\":{},\"private_bytes\":{},\"handle_count\":{},\"gdi_objects\":{},\"user_objects\":{},\"thread_count\":{},\"cpu_user_ms\":{},\"cpu_kernel_ms\":{},\"perf_trace_written\":{},\"perf_trace_dropped\":{},\"decisions_dropped\":{}}}",
        s.qpc_us,
        s.wall_ms,
        s.working_set_bytes,
        s.private_bytes,
        s.handle_count,
        s.gdi_objects,
        s.user_objects,
        s.thread_count,
        s.cpu_user_ms,
        s.cpu_kernel_ms,
        pt_w,
        pt_d,
        dec_d,
    );
    if let Some(tx) = SENDER.get() {
        let _ = tx.try_send(LogCmd::ResourceLine(line));
    }
}

fn ensure_resource_sampler_thread() {
    if SAMPLER_STARTED.swap(true, Ordering::AcqRel) {
        return;
    }
    let _ = std::thread::Builder::new()
        .name("qlink-stage7-res-sampler".into())
        .spawn(|| loop {
            std::thread::sleep(Duration::from_secs(5));
            if ENABLED.load(Ordering::Relaxed) {
                record_resource_sample_now();
            }
        });
}

const MAX_DECISIONS_FILE_BYTES: u64 = 8 * 1024 * 1024;

fn writer_loop(rx: mpsc::Receiver<LogCmd>) {
    let mut dec_w: Option<BufWriter<File>> = None;
    let mut res_w: Option<BufWriter<File>> = None;
    let mut active_dec_path: Option<PathBuf> = None;
    let mut dec_bytes: u64 = 0;
    let mut pending: usize = 0;

    loop {
        match rx.recv_timeout(Duration::from_millis(100)) {
            Ok(LogCmd::DecisionLine(line)) => {
                if dec_bytes >= MAX_DECISIONS_FILE_BYTES {
                    if let Some(path) = active_dec_path.as_ref() {
                        if let Some(mut old_w) = dec_w.take() {
                            let _ = old_w.flush();
                            drop(old_w);
                        }
                        let stem = path.file_stem().and_then(|s| s.to_str()).unwrap_or("sqc_decisions");
                        let prev = path.with_file_name(format!("{stem}.prev.jsonl"));
                        let _ = std::fs::remove_file(&prev);
                        let _ = std::fs::rename(path, &prev);
                        if let Ok(df) = OpenOptions::new().create(true).write(true).truncate(true).open(path) {
                            dec_w = Some(BufWriter::with_capacity(32 * 1024, df));
                            dec_bytes = 0;
                        }
                    }
                }
                if let Some(w) = dec_w.as_mut() {
                    if writeln!(w, "{line}").is_ok() {
                        WRITTEN_DECISIONS.fetch_add(1, Ordering::Relaxed);
                        dec_bytes = dec_bytes.saturating_add(line.len() as u64 + 1);
                    }
                    pending += 1;
                }
            }
            Ok(LogCmd::ResourceLine(line)) => {
                if let Some(w) = res_w.as_mut() {
                    if writeln!(w, "{line}").is_ok() {
                        WRITTEN_RESOURCES.fetch_add(1, Ordering::Relaxed);
                    }
                    let _ = w.flush();
                }
            }
            Ok(LogCmd::Flush(ack)) => {
                if let Some(w) = dec_w.as_mut() {
                    let _ = w.flush();
                    let _ = w.get_ref().sync_data();
                }
                if let Some(w) = res_w.as_mut() {
                    let _ = w.flush();
                    let _ = w.get_ref().sync_data();
                }
                pending = 0;
                let _ = ack.send(());
            }
            Ok(LogCmd::Reconfigure {
                decisions_path,
                resources_path,
                ack,
            }) => {
                let res = (|| -> std::io::Result<()> {
                    let df = OpenOptions::new()
                        .create(true)
                        .write(true)
                        .truncate(true)
                        .open(&decisions_path)?;
                    let rf = OpenOptions::new()
                        .create(true)
                        .write(true)
                        .truncate(true)
                        .open(&resources_path)?;
                    dec_w = Some(BufWriter::with_capacity(32 * 1024, df));
                    res_w = Some(BufWriter::with_capacity(8 * 1024, rf));
                    active_dec_path = Some(decisions_path);
                    dec_bytes = 0;
                    pending = 0;
                    Ok(())
                })();
                let _ = ack.send(res);
            }
            Err(mpsc::RecvTimeoutError::Timeout) => {
                if pending > 0 {
                    if let Some(w) = dec_w.as_mut() {
                        let _ = w.flush();
                    }
                    pending = 0;
                }
            }
            Err(mpsc::RecvTimeoutError::Disconnected) => break,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stage7_log_writes_manifest_decisions_and_real_os_resources() {
        let dir = std::env::temp_dir().join(format!(
            "qlink_stage7_log_test_{}_{}",
            std::process::id(),
            wall_now_ms()
        ));
        let manifest_path = enable_in_dir(&dir, "host_unit").unwrap();
        record_decision_json(
            "sqc_tick",
            "NetSqc",
            r#"{"route":"lan","bitrate_video_kbps":12000,"transport_loss_pct":0.0}"#,
        );
        record_resource_sample_now();
        flush_now();
        disable();

        let manifest = std::fs::read_to_string(&manifest_path).unwrap();
        assert!(manifest.contains("qlink-stage7-manifest-v1"));
        assert!(manifest.contains("\"role\": \"host_unit\""));

        let pid = std::process::id();
        let dec = std::fs::read_to_string(dir.join(format!("sqc_decisions_host_unit_{pid}.jsonl"))).unwrap();
        assert!(dec.contains("\"event\":\"sqc_tick\""));
        assert!(dec.contains("\"writer\":\"NetSqc\""));

        let res = std::fs::read_to_string(dir.join(format!("sys_resources_host_unit_{pid}.jsonl"))).unwrap();
        assert!(res.contains("\"working_set_bytes\""));
        #[cfg(windows)]
        {
            let snap = sample_process_resources();
            assert!(snap.working_set_bytes > 0, "Windows working set must be > 0");
            assert!(snap.handle_count > 0, "Windows handle count must be > 0");
            assert!(snap.thread_count > 0, "Windows thread count must be > 0");
        }

        let _ = std::fs::remove_dir_all(&dir);
    }
}
