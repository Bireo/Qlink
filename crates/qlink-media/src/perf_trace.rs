//! Stage 1 Lock-Free Observational Performance Tracing (`QLINK_PERF_TRACE=1`).
//!
//! Design guarantees:
//! - **Zero business-logic impact**: disabled by default; when disabled, `is_enabled()` is a
//!   single `AtomicBool::load(Ordering::Relaxed)` (~1-2ns).
//! - **Zero lock / zero allocation on hot media threads**: every producer thread writes fixed-size
//!   `Copy` `PerfRecord` structs into its own thread-local SPSC lock-free ring (4096 slots).
//!   When full, samples are dropped silently and counted via `dropped_records()` — never blocking.
//! - **Unified monotonic QPC microsecond domain**: on Windows, `qpc_now_us()` and
//!   `qpc_ticks_to_us()` use `QueryPerformanceCounter`/`QueryPerformanceFrequency`, matching DXGI
//!   `DXGI_OUTDUPL_FRAME_INFO::LastPresentTime` and `DXGI_FRAME_STATISTICS::SyncQPCTime`.
//! - **Strict privacy**: numeric timestamps and enum codes only — never captures frame pixels,
//!   keys, clipboard text, device IDs, or IP addresses.

use std::cell::UnsafeCell;
use std::fs::{File, OpenOptions};
use std::io::{BufWriter, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;

/// Per-thread SPSC ring capacity (power of two). 4096 * 64B = 256 KiB per active producer thread.
pub const RING_CAPACITY: usize = 4096;
const RING_MASK: usize = RING_CAPACITY - 1;

/// Trace event category (1..=12), serialized as short string in background JSONL writer.
#[repr(u8)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PerfEventKind {
    None = 0,
    Capture = 1,
    EncodeEnqueue = 2,
    EncodeOut = 3,
    SendFirst = 4,
    SendLast = 5,
    RecvComplete = 6,
    DecodeOut = 7,
    RenderSubmit = 8,
    DisplayScanout = 9,
    ClockSync = 10,
    ConnectStage = 11,
    ConnEvent = 12,
}

impl PerfEventKind {
    #[inline]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::None => "none",
            Self::Capture => "t1_capture",
            Self::EncodeEnqueue => "t2_enc_enqueue",
            Self::EncodeOut => "t3_enc_out",
            Self::SendFirst => "t4_send_first",
            Self::SendLast => "t4_send_last",
            Self::RecvComplete => "t5_recv_complete",
            Self::DecodeOut => "t6_dec_out",
            Self::RenderSubmit => "t7_render_submit",
            Self::DisplayScanout => "t8_display_scanout",
            Self::ClockSync => "clock_sync",
            Self::ConnectStage => "connect_stage",
            Self::ConnEvent => "conn_event",
        }
    }
}

/// Fixed 64-byte cache-line-aligned observational sample (zero heap pointers, pure integers).
#[repr(C, align(64))]
#[derive(Clone, Copy, Debug, Default)]
pub struct PerfRecord {
    /// Primary monotonic timestamp in unified QPC microseconds (or `t1_us` for `ClockSync`).
    pub qpc_us: u64,
    /// Secondary timestamp or span in microseconds (e.g. `LastPresentTime` / `t_start` / `fec_span_us`).
    pub aux_us: u64,
    /// Video `frame_id` (or `capture_seq` before encoder assigns `frame_id`, or `t2_us` low/high split).
    pub frame_id: u32,
    /// Stage-specific metric 0 (e.g. duration_us, rtt_us, candidate_gather_ms).
    pub val0: u32,
    /// Stage-specific metric 1 (e.g. bytes, shards, signaling_ms, present_count).
    pub val1: u32,
    /// Stage-specific metric 2 (e.g. bitrate_kbps, target_fps, punch_race_ms, route_kind).
    pub val2: u32,
    /// Stage-specific metric 3 (e.g. quic_ms, sync_refresh_count, pacer_queue_bytes).
    pub val3: u32,
    /// Stage-specific metric 4 (e.g. first_frame_ms, fec_recovered, local_nat<<8 | remote_nat).
    pub val4: u32,
    /// Role tag: 0 = unspecified, 1 = host, 2 = viewer.
    pub role: u8,
    /// Event kind (`PerfEventKind as u8`).
    pub kind: u8,
    /// Bit flags (e.g. keyframe, static_keepalive, vsync, zero_copy, 444, promoted).
    pub flags: u16,
    /// Compact route/codec/subkind code.
    pub code: u32,
}

const _: () = assert!(std::mem::size_of::<PerfRecord>() == 64);

#[cfg(windows)]
mod win_qpc {
    #[link(name = "kernel32")]
    extern "system" {
        pub fn QueryPerformanceCounter(lp_performance_count: *mut i64) -> i32;
        pub fn QueryPerformanceFrequency(lp_frequency: *mut i64) -> i32;
    }
}

#[cfg(windows)]
#[inline]
fn qpc_freq_hz() -> u64 {
    static FREQ: AtomicU64 = AtomicU64::new(0);
    let cached = FREQ.load(Ordering::Relaxed);
    if cached != 0 {
        return cached;
    }
    let mut f: i64 = 0;
    unsafe {
        win_qpc::QueryPerformanceFrequency(&mut f);
    }
    let hz = (f.max(1)) as u64;
    FREQ.store(hz, Ordering::Relaxed);
    hz
}

/// Converts raw Win32 QPC ticks (such as DXGI `LastPresentTime` or `SyncQPCTime`) into
/// unified monotonic microseconds (`qpc_us`). Uses `u128` to avoid overflow.
#[inline]
pub fn qpc_ticks_to_us(ticks: i64) -> u64 {
    if ticks <= 0 {
        return 0;
    }
    #[cfg(windows)]
    {
        let freq = u128::from(qpc_freq_hz());
        ((ticks as u128).saturating_mul(1_000_000) / freq) as u64
    }
    #[cfg(not(windows))]
    {
        ticks as u64
    }
}

/// Returns current timestamp in unified monotonic QPC microseconds.
#[inline]
pub fn qpc_now_us() -> u64 {
    #[cfg(windows)]
    {
        let mut c: i64 = 0;
        unsafe {
            win_qpc::QueryPerformanceCounter(&mut c);
        }
        qpc_ticks_to_us(c)
    }
    #[cfg(not(windows))]
    {
        static ORIGIN: OnceLock<std::time::Instant> = OnceLock::new();
        let origin = ORIGIN.get_or_init(std::time::Instant::now);
        origin.elapsed().as_micros() as u64
    }
}

/// Single-producer single-consumer lock-free ring buffer (producer = one media thread,
/// consumer = background flusher thread).
struct SpscRing {
    head: AtomicUsize, // written only by consumer
    tail: AtomicUsize, // written only by producer
    slots: Box<[UnsafeCell<PerfRecord>; RING_CAPACITY]>,
}

// Safety: `tail` Release/Acquire strictly hands off filled slots from producer to consumer,
// and `head` Release/Acquire strictly hands off drained slots back to producer.
unsafe impl Sync for SpscRing {}
unsafe impl Send for SpscRing {}

impl SpscRing {
    fn new() -> Self {
        let mut v = Vec::with_capacity(RING_CAPACITY);
        for _ in 0..RING_CAPACITY {
            v.push(UnsafeCell::new(PerfRecord::default()));
        }
        let boxed: Box<[UnsafeCell<PerfRecord>; RING_CAPACITY]> = v
            .into_boxed_slice()
            .try_into()
            .unwrap_or_else(|_| unreachable!("exact RING_CAPACITY"));
        Self {
            head: AtomicUsize::new(0),
            tail: AtomicUsize::new(0),
            slots: boxed,
        }
    }

    #[inline]
    fn try_push(&self, rec: PerfRecord) -> bool {
        let tail = self.tail.load(Ordering::Relaxed);
        let next = tail.wrapping_add(1);
        let head = self.head.load(Ordering::Acquire);
        if next.wrapping_sub(head) > RING_CAPACITY {
            return false;
        }
        unsafe {
            *self.slots[tail & RING_MASK].get() = rec;
        }
        self.tail.store(next, Ordering::Release);
        true
    }

    fn drain_into<F: FnMut(PerfRecord)>(&self, mut f: F) -> usize {
        let mut head = self.head.load(Ordering::Relaxed);
        let tail = self.tail.load(Ordering::Acquire);
        let mut count = 0usize;
        while head != tail {
            let rec = unsafe { *self.slots[head & RING_MASK].get() };
            f(rec);
            head = head.wrapping_add(1);
            count += 1;
        }
        if count > 0 {
            self.head.store(head, Ordering::Release);
        }
        count
    }
}

struct TraceState {
    rings: Mutex<Vec<Arc<SpscRing>>>,
    output_path: Mutex<Option<PathBuf>>,
    writer: Mutex<Option<BufWriter<File>>>,
    flusher_started: AtomicBool,
}

const MAX_TRACE_FILE_BYTES: u64 = 10 * 1024 * 1024;
static TRACE_FILE_BYTES: AtomicU64 = AtomicU64::new(0);

impl TraceState {
    fn new() -> Self {
        Self {
            rings: Mutex::new(Vec::new()),
            output_path: Mutex::new(None),
            writer: Mutex::new(None),
            flusher_started: AtomicBool::new(false),
        }
    }

    fn register_ring(&self) -> Arc<SpscRing> {
        let ring = Arc::new(SpscRing::new());
        if let Ok(mut g) = self.rings.lock() {
            g.push(ring.clone());
        }
        ring
    }

    fn set_output_file(&self, path: PathBuf) -> std::io::Result<()> {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let file = OpenOptions::new().create(true).append(true).open(&path)?;
        if let Ok(mut p) = self.output_path.lock() {
            *p = Some(path);
        }
        if let Ok(mut w) = self.writer.lock() {
            *w = Some(BufWriter::with_capacity(64 * 1024, file));
        }
        TRACE_FILE_BYTES.store(0, Ordering::Relaxed);
        Ok(())
    }

    fn flush_all(&self) -> usize {
        let rings: Vec<Arc<SpscRing>> = match self.rings.lock() {
            Ok(g) => g.clone(),
            Err(_) => return 0,
        };
        let mut w_guard = match self.writer.lock() {
            Ok(g) => g,
            Err(_) => return 0,
        };
        if TRACE_FILE_BYTES.load(Ordering::Relaxed) >= MAX_TRACE_FILE_BYTES {
            if let Ok(p_guard) = self.output_path.lock() {
                if let Some(active) = p_guard.as_ref() {
                    if let Some(mut old_w) = w_guard.take() {
                        let _ = old_w.flush();
                        drop(old_w);
                    }
                    let stem = active.file_stem().and_then(|s| s.to_str()).unwrap_or("perf_trace");
                    let prev = active.with_file_name(format!("{stem}.prev.jsonl"));
                    let _ = std::fs::remove_file(&prev);
                    let _ = std::fs::rename(active, &prev);
                    if let Ok(f) = OpenOptions::new().create(true).write(true).truncate(true).open(active) {
                        *w_guard = Some(BufWriter::with_capacity(64 * 1024, f));
                        TRACE_FILE_BYTES.store(0, Ordering::Relaxed);
                    }
                }
            }
        }
        let mut drained = 0usize;
        for ring in &rings {
            drained += ring.drain_into(|rec| {
                if let Some(w) = w_guard.as_mut() {
                    let _ = write_jsonl_record(w, &rec);
                }
            });
        }
        if drained > 0 {
            if let Some(w) = w_guard.as_mut() {
                let _ = w.flush();
            }
            WRITTEN_RECORDS.fetch_add(drained as u64, Ordering::Relaxed);
            TRACE_FILE_BYTES.fetch_add((drained as u64).saturating_mul(115), Ordering::Relaxed);
        }
        drained
    }

    fn ensure_flusher_thread(&'static self) {
        if !self.flusher_started.swap(true, Ordering::AcqRel) {
            let _ = std::thread::Builder::new()
                .name("qlink-perf-trace-flush".into())
                .spawn(move || loop {
                    std::thread::sleep(Duration::from_millis(200));
                    if ENABLED.load(Ordering::Relaxed) {
                        self.flush_all();
                    }
                });
        }
    }
}

static ENABLED: AtomicBool = AtomicBool::new(false);
static ENV_CHECKED: AtomicBool = AtomicBool::new(false);
static DROPPED_RECORDS: AtomicU64 = AtomicU64::new(0);
static WRITTEN_RECORDS: AtomicU64 = AtomicU64::new(0);
static STATE: OnceLock<TraceState> = OnceLock::new();

fn state() -> &'static TraceState {
    STATE.get_or_init(TraceState::new)
}

thread_local! {
    static THREAD_RING: Arc<SpscRing> = state().register_ring();
}

/// Fast-path check (~1-2ns when disabled). Lazily checks `QLINK_PERF_TRACE` once on first call.
#[inline]
pub fn is_enabled() -> bool {
    if !ENV_CHECKED.load(Ordering::Relaxed) {
        init_from_env();
    }
    ENABLED.load(Ordering::Relaxed)
}

/// Initializes tracing from environment variables:
/// - `QLINK_PERF_TRACE=1|true|yes|on` enables tracing (default: disabled).
/// - `QLINK_PERF_TRACE_FILE=<path>` or `QLINK_PERF_TRACE_DIR=<dir>` sets output JSONL path.
/// - `QLINK_PERF_TRACE_ROLE=host|viewer` optionally overrides filename role prefix.
pub fn init_from_env() -> bool {
    if ENV_CHECKED.swap(true, Ordering::AcqRel) {
        return ENABLED.load(Ordering::Relaxed);
    }
    let on = std::env::var("QLINK_PERF_TRACE")
        .ok()
        .is_some_and(|v| {
            let t = v.trim();
            t == "1" || t.eq_ignore_ascii_case("true") || t.eq_ignore_ascii_case("yes") || t.eq_ignore_ascii_case("on")
        })
        || std::env::var("QLINK_STAGE7_CAPTURE").ok().is_some_and(|v| {
            let t = v.trim();
            t == "1" || t.eq_ignore_ascii_case("true") || t.eq_ignore_ascii_case("yes") || t.eq_ignore_ascii_case("on")
        });
    if !on {
        return false;
    }
    let path = if let Ok(f) = std::env::var("QLINK_PERF_TRACE_FILE") {
        PathBuf::from(f)
    } else {
        let dir = std::env::var("QLINK_PERF_TRACE_DIR")
            .or_else(|_| std::env::var("QLINK_STAGE7_DIR"))
            .map(PathBuf::from)
            .unwrap_or_else(|_| std::env::temp_dir().join("qlink-perf-trace"));
        let role = std::env::var("QLINK_PERF_TRACE_ROLE")
            .or_else(|_| std::env::var("QLINK_STAGE7_ROLE"))
            .unwrap_or_else(|_| "proc".into());
        let pid = std::process::id();
        dir.join(format!("perf_trace_{role}_{pid}.jsonl"))
    };
    if enable_to_path(&path).is_ok() {
        true
    } else {
        false
    }
}

/// Programmatically enables lock-free tracing to `path` (useful for tests & harness runs).
pub fn enable_to_path(path: &Path) -> std::io::Result<()> {
    ENV_CHECKED.store(true, Ordering::Release);
    let st = state();
    st.set_output_file(path.to_path_buf())?;
    st.ensure_flusher_thread();
    ENABLED.store(true, Ordering::Release);
    Ok(())
}

/// Disables tracing (subsequent `record()` calls become no-ops).
pub fn disable() {
    ENABLED.store(false, Ordering::Release);
}

/// Synchronously drains all per-thread SPSC rings to disk. Call on clean shutdown or in tests.
pub fn flush_now() -> usize {
    state().flush_all()
}

pub fn dropped_records() -> u64 {
    DROPPED_RECORDS.load(Ordering::Relaxed)
}

pub fn written_records() -> u64 {
    WRITTEN_RECORDS.load(Ordering::Relaxed)
}

/// Hot-path lock-free push into the calling thread's SPSC ring. Never blocks, never allocates.
#[inline]
pub fn record(rec: PerfRecord) {
    if !ENABLED.load(Ordering::Relaxed) {
        return;
    }
    THREAD_RING.with(|ring| {
        if !ring.try_push(rec) {
            DROPPED_RECORDS.fetch_add(1, Ordering::Relaxed);
        }
    });
}

#[inline]
pub fn record_stage(
    role: u8,
    kind: PerfEventKind,
    frame_id: u32,
    qpc_us: u64,
    aux_us: u64,
    val0: u32,
    val1: u32,
    val2: u32,
    val3: u32,
    val4: u32,
    flags: u16,
    code: u32,
) {
    if !ENABLED.load(Ordering::Relaxed) {
        return;
    }
    record(PerfRecord {
        qpc_us,
        aux_us,
        frame_id,
        val0,
        val1,
        val2,
        val3,
        val4,
        role,
        kind: kind as u8,
        flags,
        code,
    });
}

pub const ROLE_HOST: u8 = 1;
pub const ROLE_VIEWER: u8 = 2;

/// Encodes `NatType` label to a compact numeric code for lock-free zero-allocation logging.
pub fn nat_label_to_code(label: &str) -> u8 {
    let l = label.to_ascii_lowercase();
    if l.contains("open") {
        1
    } else if l.contains("cone") {
        2
    } else if l.contains("symmetric") {
        3
    } else if l.contains("blocked") {
        4
    } else {
        0
    }
}

/// Encodes route string to compact code (`0=lan, 1=ipv6, 2=ipv4_p2p, 3=aliyun_udp, 4=cf_ws, 5=aliyun_ws`).
pub fn route_label_to_code(label: &str) -> u8 {
    match label {
        "lan" => 0,
        "ipv6" => 1,
        "ipv4_p2p" => 2,
        "aliyun_udp" => 3,
        "cf_ws" => 4,
        "aliyun_ws" => 5,
        _ => 255,
    }
}

fn kind_from_u8(v: u8) -> PerfEventKind {
    match v {
        1 => PerfEventKind::Capture,
        2 => PerfEventKind::EncodeEnqueue,
        3 => PerfEventKind::EncodeOut,
        4 => PerfEventKind::SendFirst,
        5 => PerfEventKind::SendLast,
        6 => PerfEventKind::RecvComplete,
        7 => PerfEventKind::DecodeOut,
        8 => PerfEventKind::RenderSubmit,
        9 => PerfEventKind::DisplayScanout,
        10 => PerfEventKind::ClockSync,
        11 => PerfEventKind::ConnectStage,
        12 => PerfEventKind::ConnEvent,
        _ => PerfEventKind::None,
    }
}

fn write_jsonl_record(w: &mut BufWriter<File>, r: &PerfRecord) -> std::io::Result<()> {
    let kind = kind_from_u8(r.kind).as_str();
    let role = match r.role {
        ROLE_HOST => "host",
        ROLE_VIEWER => "viewer",
        _ => "unknown",
    };
    writeln!(
        w,
        "{{\"k\":\"{kind}\",\"r\":\"{role}\",\"fid\":{},\"qpc_us\":{},\"aux_us\":{},\"v0\":{},\"v1\":{},\"v2\":{},\"v3\":{},\"v4\":{},\"fl\":{},\"c\":{}}}",
        r.frame_id, r.qpc_us, r.aux_us, r.val0, r.val1, r.val2, r.val3, r.val4, r.flags, r.code
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn qpc_clock_is_monotonic_and_nonzero() {
        let a = qpc_now_us();
        std::thread::sleep(Duration::from_millis(2));
        let b = qpc_now_us();
        assert!(a > 0, "qpc_now_us should be > 0");
        assert!(b >= a + 1_000, "qpc_now_us should advance by >=1ms (a={a}, b={b})");
    }

    #[test]
    fn spsc_ring_drops_without_blocking_when_full() {
        let ring = SpscRing::new();
        for i in 0..RING_CAPACITY {
            assert!(ring.try_push(PerfRecord {
                frame_id: i as u32,
                kind: PerfEventKind::Capture as u8,
                ..Default::default()
            }));
        }
        assert!(!ring.try_push(PerfRecord::default()), "must reject without blocking when full");
        let mut seen = Vec::with_capacity(RING_CAPACITY);
        let n = ring.drain_into(|r| seen.push(r.frame_id));
        assert_eq!(n, RING_CAPACITY);
        assert_eq!(seen.first().copied(), Some(0));
        assert_eq!(seen.last().copied(), Some((RING_CAPACITY - 1) as u32));
    }

    #[test]
    fn lock_free_hot_path_overhead_under_5us_and_jsonl_flushes() {
        let tmp = std::env::temp_dir().join(format!(
            "qlink_perf_trace_unit_{}.jsonl",
            std::process::id()
        ));
        let _ = std::fs::remove_file(&tmp);
        enable_to_path(&tmp).expect("enable_to_path");

        let iters = 2000u32;
        let t0 = std::time::Instant::now();
        for fid in 0..iters {
            let now = qpc_now_us();
            record_stage(
                ROLE_HOST,
                PerfEventKind::EncodeOut,
                fid,
                now,
                now.saturating_sub(2500),
                2500,
                14_000,
                12_000,
                0,
                0,
                1,
                1,
            );
        }
        let elapsed_ns = t0.elapsed().as_nanos() as f64;
        let per_call_us = (elapsed_ns / f64::from(iters)) / 1000.0;
        let drained = flush_now();
        disable();

        let text = std::fs::read_to_string(&tmp).expect("read jsonl");
        let _ = std::fs::remove_file(&tmp);
        let lines: Vec<&str> = text.lines().collect();
        assert!(drained >= iters as usize || lines.len() >= iters as usize);
        assert!(lines.len() >= iters as usize, "expected >= {iters} lines, got {}", lines.len());
        assert!(lines[0].contains("\"k\":\"t3_enc_out\""));
        assert!(
            per_call_us < 5.0,
            "hot-path record_stage + qpc_now_us took {per_call_us:.3} us (gate < 5.0 us)"
        );
    }
}
