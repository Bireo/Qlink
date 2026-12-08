//! Stage 7 Lock-Free Privacy-Safe Wire-Tap & PCAPNG Packet Capture (`QLINK_WIRE_CAPTURE=1` or `QLINK_STAGE7_CAPTURE=1`).
//!
//! Design guarantees:
//! - **Zero overhead when disabled**: `is_enabled()` is a single `AtomicBool::load(Ordering::Relaxed)` (~1-2ns).
//! - **Zero lock / zero heap allocation on UDP/QUIC hot paths**: callers pass a fixed stack `WireSample`
//!   into a bounded `SyncSender::try_send` ring (8192 slots). Full queue drops silently and increments
//!   `dropped_packets()` — never blocks media or socket threads.
//! - **Wireshark-compatible PCAPNG + structured JSONL**:
//!   - `wire_tap_<role>_<pid>.pcapng`: valid Section Header Block + Interface Description Block
//!     (`LINKTYPE_ETHERNET=1`) + Enhanced Packet Blocks with microsecond wall-clock timestamps,
//!     synthetic Ethernet/IPv4/UDP framing, and sanitized wire-header payloads (up to 96 bytes).
//!   - `wire_events_<role>_<pid>.jsonl`: structured metadata for both physical UDP/WS packets
//!     (`mux.rs`) and logical QUIC media/control datagram headers (`host.rs` / `viewer.rs`).
//! - **Strict privacy & credential scrubbing**:
//!   - Relay `0x03` 16-byte `session_token` bytes `[1..17]` are zeroed before writing to PCAPNG.
//!   - Probe `0x02` HMAC tail bytes `[10..]` are zeroed before writing to PCAPNG.
//!   - Non-RFC1918 public IPs are deterministically mapped to RFC 5737 `198.51.100.<h>` unless
//!     `QLINK_WIRE_CAPTURE_RAW_IP=1` is explicitly enabled in a private lab.
//!   - Logical media events record numeric header fields ONLY — never pixels, keys, coordinates,
//!     clipboard contents, or auth tokens.

use std::fs::{File, OpenOptions};
use std::io::{BufWriter, Write};
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{self, SyncSender, TrySendError};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

pub const WIRE_RING_CAPACITY: usize = 8192;
pub const PCAP_SNAPLEN: usize = 96;
/// Bounded single-file rotation caps so long-running Qlink Dev sessions never fill disk or exceed
/// the 20 MiB Hub diagnostic upload ceiling (2 generations: active + `.prev`).
const MAX_PCAP_FILE_BYTES: u64 = 12 * 1024 * 1024;
const MAX_JSONL_FILE_BYTES: u64 = 12 * 1024 * 1024;

pub const DIR_TX: u8 = 0;
pub const DIR_RX: u8 = 1;

pub const TRANSPORT_UDP_DIRECT: u8 = 0;
pub const TRANSPORT_UDP_RELAY: u8 = 1;
pub const TRANSPORT_WS_RELAY: u8 = 2;
pub const TRANSPORT_QUIC_DGRAM: u8 = 3;

#[repr(u8)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WireProtoKind {
    Unknown = 0,
    Stun = 1,
    DiscoProbe = 2,
    Pmtu = 3,
    RelayQad = 4,
    RelayQuic = 5,
    RelayRescue = 6,
    QuicLong = 7,
    QuicShort = 8,
    WsRelayQuic = 9,
    MediaVideoV2 = 10,
    MediaAudioOpus = 11,
    MediaAudioAdpcm = 12,
    MediaAudioFec = 13,
    MediaMic = 14,
    MediaNack = 15,
    MediaInput = 16,
    MediaClockSyncReq = 17,
    MediaClockSyncResp = 18,
}

impl WireProtoKind {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Unknown => "unknown",
            Self::Stun => "stun",
            Self::DiscoProbe => "disco_probe",
            Self::Pmtu => "pmtu",
            Self::RelayQad => "relay_qad",
            Self::RelayQuic => "relay_quic",
            Self::RelayRescue => "relay_rescue",
            Self::QuicLong => "quic_long",
            Self::QuicShort => "quic_short",
            Self::WsRelayQuic => "ws_relay_quic",
            Self::MediaVideoV2 => "media_video_v2",
            Self::MediaAudioOpus => "media_audio_opus",
            Self::MediaAudioAdpcm => "media_audio_adpcm",
            Self::MediaAudioFec => "media_audio_fec",
            Self::MediaMic => "media_mic",
            Self::MediaNack => "media_nack",
            Self::MediaInput => "media_input",
            Self::MediaClockSyncReq => "media_clock_sync_req",
            Self::MediaClockSyncResp => "media_clock_sync_resp",
        }
    }
}

#[derive(Clone, Copy, Debug)]
struct WireSample {
    qpc_us: u64,
    wall_us: u64,
    dir: u8,
    transport: u8,
    proto: WireProtoKind,
    route_code: u8,
    src_ip: [u8; 4],
    dst_ip: [u8; 4],
    src_port: u16,
    dst_port: u16,
    orig_len: u32,
    cap_len: u16,
    write_pcap: bool,
    payload: [u8; PCAP_SNAPLEN],
    // Logical media / control header metadata
    frame_id: u32,
    shard_idx: u16,
    data_shards: u16,
    parity_shards: u16,
    flags: u16,
    aux0: u32,
    aux1: u32,
}

enum TapCmd {
    Sample(WireSample),
    Flush(mpsc::SyncSender<()>),
    Reconfigure {
        pcap_path: PathBuf,
        jsonl_path: PathBuf,
        ack: mpsc::SyncSender<std::io::Result<()>>,
    },
}

static ENV_CHECKED: AtomicBool = AtomicBool::new(false);
static ENABLED: AtomicBool = AtomicBool::new(false);
static RAW_IP_MODE: AtomicBool = AtomicBool::new(false);
static DROPPED_PACKETS: AtomicU64 = AtomicU64::new(0);
static WRITTEN_PACKETS: AtomicU64 = AtomicU64::new(0);
static WRITTEN_PCAP_PACKETS: AtomicU64 = AtomicU64::new(0);
static SENDER: OnceLock<SyncSender<TapCmd>> = OnceLock::new();
static OUTPUT_PATHS: OnceLock<Mutex<Option<(PathBuf, PathBuf)>>> = OnceLock::new();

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
pub fn qpc_now_us() -> u64 {
    static FREQ: AtomicU64 = AtomicU64::new(0);
    let mut hz = FREQ.load(Ordering::Relaxed);
    if hz == 0 {
        let mut f: i64 = 0;
        unsafe {
            win_qpc::QueryPerformanceFrequency(&mut f);
        }
        hz = f.max(1) as u64;
        FREQ.store(hz, Ordering::Relaxed);
    }
    let mut c: i64 = 0;
    unsafe {
        win_qpc::QueryPerformanceCounter(&mut c);
    }
    if c <= 0 {
        return 0;
    }
    (((c as u128) * 1_000_000u128) / (hz as u128)) as u64
}

#[cfg(not(windows))]
#[inline]
pub fn qpc_now_us() -> u64 {
    static ORIGIN: OnceLock<std::time::Instant> = OnceLock::new();
    ORIGIN.get_or_init(std::time::Instant::now).elapsed().as_micros() as u64
}

#[inline]
fn wall_now_us() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_micros() as u64
}

fn env_truthy(name: &str) -> bool {
    std::env::var(name).ok().is_some_and(|v| {
        let t = v.trim();
        t == "1"
            || t.eq_ignore_ascii_case("true")
            || t.eq_ignore_ascii_case("yes")
            || t.eq_ignore_ascii_case("on")
    })
}

fn ensure_worker() -> &'static SyncSender<TapCmd> {
    SENDER.get_or_init(|| {
        let (tx, rx) = mpsc::sync_channel::<TapCmd>(WIRE_RING_CAPACITY);
        let _ = std::thread::Builder::new()
            .name("qlink-wire-tap-writer".into())
            .spawn(move || writer_loop(rx));
        tx
    })
}

/// Fast-path check (~1-2ns when disabled). Lazily initializes from environment variables once.
#[inline]
pub fn is_enabled() -> bool {
    if !ENV_CHECKED.load(Ordering::Relaxed) {
        init_from_env();
    }
    ENABLED.load(Ordering::Relaxed)
}

/// Initializes wire capture from env:
/// - `QLINK_WIRE_CAPTURE=1` or master `QLINK_STAGE7_CAPTURE=1`
/// - `QLINK_WIRE_CAPTURE_DIR` or `QLINK_STAGE7_DIR`
/// - `QLINK_WIRE_CAPTURE_ROLE` or `QLINK_STAGE7_ROLE` or `QLINK_PERF_TRACE_ROLE`
/// - `QLINK_WIRE_CAPTURE_RAW_IP=1` (optional lab mode; default 0 anonymizes public IPs)
pub fn init_from_env() -> bool {
    if ENV_CHECKED.swap(true, Ordering::AcqRel) {
        return ENABLED.load(Ordering::Relaxed);
    }
    let on = env_truthy("QLINK_WIRE_CAPTURE") || env_truthy("QLINK_STAGE7_CAPTURE");
    if !on {
        return false;
    }
    let dir = std::env::var("QLINK_WIRE_CAPTURE_DIR")
        .or_else(|_| std::env::var("QLINK_STAGE7_DIR"))
        .or_else(|_| std::env::var("QLINK_PERF_TRACE_DIR"))
        .map(PathBuf::from)
        .unwrap_or_else(|_| std::env::temp_dir().join("qlink-stage7-capture"));
    let role = std::env::var("QLINK_WIRE_CAPTURE_ROLE")
        .or_else(|_| std::env::var("QLINK_STAGE7_ROLE"))
        .or_else(|_| std::env::var("QLINK_PERF_TRACE_ROLE"))
        .unwrap_or_else(|_| "proc".into());
    let raw_ip = env_truthy("QLINK_WIRE_CAPTURE_RAW_IP");
    enable_in_dir(&dir, &role, raw_ip).is_ok()
}

fn rotated_prev_path(active: &Path) -> PathBuf {
    let stem = active
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("wire");
    let ext = active.extension().and_then(|s| s.to_str()).unwrap_or("dat");
    active.with_file_name(format!("{stem}.prev.{ext}"))
}

fn prune_stale_wire_files(dir: &Path, keep_newest: usize) {
    let Ok(rd) = std::fs::read_dir(dir) else { return };
    let mut files: Vec<(SystemTime, PathBuf)> = rd
        .flatten()
        .filter_map(|e| {
            let p = e.path();
            let name = p.file_name()?.to_str()?;
            if !(name.starts_with("wire_tap_") || name.starts_with("wire_events_")) {
                return None;
            }
            let meta = std::fs::metadata(&p).ok()?;
            if !meta.is_file() {
                return None;
            }
            Some((meta.modified().unwrap_or(UNIX_EPOCH), p))
        })
        .collect();
    if files.len() <= keep_newest {
        return;
    }
    files.sort_by(|a, b| b.0.cmp(&a.0));
    for (_, old_path) in files.into_iter().skip(keep_newest) {
        let _ = std::fs::remove_file(old_path);
    }
}

/// Programmatically enables wire-tap capture writing `wire_tap_<role>_<pid>.pcapng`
/// and `wire_events_<role>_<pid>.jsonl` inside `dir`.
pub fn enable_in_dir(dir: &Path, role: &str, raw_ip: bool) -> std::io::Result<(PathBuf, PathBuf)> {
    ENV_CHECKED.store(true, Ordering::Release);
    std::fs::create_dir_all(dir)?;
    prune_stale_wire_files(dir, 6);
    let pid = std::process::id();
    let safe_role: String = role
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() || c == '-' || c == '_' { c } else { '_' })
        .collect();
    let pcap_path = dir.join(format!("wire_tap_{safe_role}_{pid}.pcapng"));
    let jsonl_path = dir.join(format!("wire_events_{safe_role}_{pid}.jsonl"));
    let tx = ensure_worker();
    let (ack_tx, ack_rx) = mpsc::sync_channel(1);
    tx.send(TapCmd::Reconfigure {
        pcap_path: pcap_path.clone(),
        jsonl_path: jsonl_path.clone(),
        ack: ack_tx,
    })
    .map_err(|_| std::io::Error::new(std::io::ErrorKind::BrokenPipe, "wire_tap worker stopped"))?;
    ack_rx
        .recv_timeout(Duration::from_secs(5))
        .map_err(|_| std::io::Error::new(std::io::ErrorKind::TimedOut, "wire_tap init timeout"))??;
    RAW_IP_MODE.store(raw_ip, Ordering::Release);
    if let Ok(mut g) = OUTPUT_PATHS.get_or_init(|| Mutex::new(None)).lock() {
        *g = Some((pcap_path.clone(), jsonl_path.clone()));
    }
    ENABLED.store(true, Ordering::Release);
    Ok((pcap_path, jsonl_path))
}

pub fn disable() {
    ENABLED.store(false, Ordering::Release);
}

pub fn flush_now() {
    if let Some(tx) = SENDER.get() {
        let (ack_tx, ack_rx) = mpsc::sync_channel(1);
        if tx.send(TapCmd::Flush(ack_tx)).is_ok() {
            let _ = ack_rx.recv_timeout(Duration::from_secs(3));
        }
    }
}

pub fn output_paths() -> Option<(PathBuf, PathBuf)> {
    OUTPUT_PATHS
        .get()
        .and_then(|m| m.lock().ok())
        .and_then(|g| g.clone())
}

pub fn dropped_packets() -> u64 {
    DROPPED_PACKETS.load(Ordering::Relaxed)
}

pub fn written_packets() -> u64 {
    WRITTEN_PACKETS.load(Ordering::Relaxed)
}

pub fn written_pcap_packets() -> u64 {
    WRITTEN_PCAP_PACKETS.load(Ordering::Relaxed)
}

/// Classifies a physical UDP payload at `qlink-net::mux` boundary.
pub fn classify_udp_payload(data: &[u8]) -> WireProtoKind {
    if data.is_empty() {
        return WireProtoKind::Unknown;
    }
    if crate::stun::is_stun_packet(data) {
        return WireProtoKind::Stun;
    }
    match data[0] {
        crate::mux::MAGIC_PROBE => WireProtoKind::DiscoProbe,
        crate::mux::MAGIC_PMTU => WireProtoKind::Pmtu,
        crate::mux::MAGIC_RELAY_QAD => WireProtoKind::RelayQad,
        crate::mux::MAGIC_RELAY => {
            if data.len() > crate::mux::RELAY_HEADER_LEN
                && data[crate::mux::RELAY_HEADER_LEN] == crate::mux::MAGIC_PROBE
            {
                WireProtoKind::RelayRescue
            } else {
                WireProtoKind::RelayQuic
            }
        }
        b if (b & 0x80) != 0 => WireProtoKind::QuicLong,
        _ => WireProtoKind::QuicShort,
    }
}

#[inline]
fn anonymize_ip(ip: IpAddr, raw_ip: bool) -> [u8; 4] {
    match ip {
        IpAddr::V4(v4) => {
            if raw_ip || v4.is_private() || v4.is_loopback() || v4.is_link_local() || v4.is_unspecified() {
                v4.octets()
            } else {
                // Deterministic RFC 5737 TEST-NET-2 anonymization (`198.51.100.x`, x in 1..=254)
                let o = v4.octets();
                let h = (o[0] as u32)
                    .wrapping_mul(31)
                    .wrapping_add((o[1] as u32).wrapping_mul(17))
                    .wrapping_add((o[2] as u32).wrapping_mul(13))
                    .wrapping_add(o[3] as u32);
                [198, 51, 100, ((h % 254) + 1) as u8]
            }
        }
        IpAddr::V6(v6) => {
            if let Some(v4) = v6.to_ipv4_mapped() {
                return anonymize_ip(IpAddr::V4(v4), raw_ip);
            }
            if v6.is_loopback() {
                return [127, 0, 0, 1];
            }
            let s = v6.octets();
            let mut h: u32 = 2166136261;
            for b in s {
                h = (h ^ (b as u32)).wrapping_mul(16777619);
            }
            // Deterministic RFC 5737 TEST-NET-3 IPv6 surrogate (`203.0.113.x`)
            [203, 0, 113, ((h % 254) + 1) as u8]
        }
    }
}

/// Sanitizes sensitive bytes inside captured header prefix BEFORE emitting to PCAPNG.
fn copy_sanitized_prefix(proto: WireProtoKind, data: &[u8], out: &mut [u8; PCAP_SNAPLEN]) -> u16 {
    let n = data.len().min(PCAP_SNAPLEN);
    out[..n].copy_from_slice(&data[..n]);
    match proto {
        WireProtoKind::RelayQuic | WireProtoKind::RelayRescue | WireProtoKind::RelayQad => {
            // Scrub 16-byte relay session_token `[1..17]` so credentials never land in PCAPNG.
            let end = n.min(crate::mux::RELAY_HEADER_LEN);
            if end > 1 {
                out[1..end].fill(0);
            }
            // If inner payload is a probe rescue (`0x02`), also scrub its HMAC tail.
            if proto == WireProtoKind::RelayRescue && n > crate::mux::RELAY_HEADER_LEN + 10 {
                out[crate::mux::RELAY_HEADER_LEN + 10..n].fill(0);
            }
        }
        WireProtoKind::DiscoProbe => {
            // Keep magic + kind + nonce prefix (`[0..10]`), scrub HMAC tag tail `[10..]`.
            if n > 10 {
                out[10..n].fill(0);
            }
        }
        _ => {}
    }
    n as u16
}

/// Records a physical UDP or WS-relay packet at `qlink-net::mux` boundary.
/// Hot-path safe: returns immediately in ~1-2ns when disabled.
#[inline]
pub fn record_wire_packet(
    dir: u8,
    transport: u8,
    local: SocketAddr,
    remote: SocketAddr,
    data: &[u8],
    route_code: u8,
    tun_bypass_if: u32,
) {
    if !is_enabled() {
        return;
    }
    let proto = if transport == TRANSPORT_WS_RELAY {
        WireProtoKind::WsRelayQuic
    } else {
        classify_udp_payload(data)
    };
    let raw_ip = RAW_IP_MODE.load(Ordering::Relaxed);
    let (src_addr, dst_addr) = if dir == DIR_TX {
        (local, remote)
    } else {
        (remote, local)
    };
    let mut payload = [0u8; PCAP_SNAPLEN];
    let cap_len = copy_sanitized_prefix(proto, data, &mut payload);
    let sample = WireSample {
        qpc_us: qpc_now_us(),
        wall_us: wall_now_us(),
        dir,
        transport,
        proto,
        route_code,
        src_ip: anonymize_ip(src_addr.ip(), raw_ip),
        dst_ip: anonymize_ip(dst_addr.ip(), raw_ip),
        src_port: src_addr.port(),
        dst_port: dst_addr.port(),
        orig_len: data.len().min(u32::MAX as usize) as u32,
        cap_len,
        write_pcap: true,
        payload,
        frame_id: 0,
        shard_idx: 0,
        data_shards: 0,
        parity_shards: 0,
        flags: 0,
        aux0: tun_bypass_if,
        aux1: 0,
    };
    push_sample(sample);
}

/// Records a logical decrypted QUIC media/control datagram header (zero payload/pixels/keys).
#[inline]
#[allow(clippy::too_many_arguments)]
pub fn record_media_datagram(
    dir: u8,
    proto: WireProtoKind,
    route_code: u8,
    orig_len: usize,
    frame_id: u32,
    shard_idx: u16,
    data_shards: u16,
    parity_shards: u16,
    flags: u16,
    aux0: u32,
    aux1: u32,
) {
    if !is_enabled() {
        return;
    }
    let sample = WireSample {
        qpc_us: qpc_now_us(),
        wall_us: wall_now_us(),
        dir,
        transport: TRANSPORT_QUIC_DGRAM,
        proto,
        route_code,
        src_ip: [127, 0, 0, 1],
        dst_ip: [127, 0, 0, 1],
        src_port: 0,
        dst_port: 0,
        orig_len: orig_len.min(u32::MAX as usize) as u32,
        cap_len: 0,
        write_pcap: false,
        payload: [0u8; PCAP_SNAPLEN],
        frame_id,
        shard_idx,
        data_shards,
        parity_shards,
        flags,
        aux0,
        aux1,
    };
    push_sample(sample);
}

#[inline]
fn push_sample(sample: WireSample) {
    if let Some(tx) = SENDER.get() {
        match tx.try_send(TapCmd::Sample(sample)) {
            Ok(()) => {}
            Err(TrySendError::Full(_)) | Err(TrySendError::Disconnected(_)) => {
                DROPPED_PACKETS.fetch_add(1, Ordering::Relaxed);
            }
        }
    }
}

// -----------------------------------------------------------------------------
// PCAPNG Writer (SHB + IDB + EPB with synthetic Ethernet/IPv4/UDP framing)
// -----------------------------------------------------------------------------

fn write_pcapng_header<W: Write>(w: &mut W) -> std::io::Result<()> {
    // 1. Section Header Block (SHB, Block Type = 0x0A0D0D0A, Total Length = 28)
    let mut shb = [0u8; 28];
    shb[0..4].copy_from_slice(&0x0A0D_0D0Au32.to_le_bytes());
    shb[4..8].copy_from_slice(&28u32.to_le_bytes());
    shb[8..12].copy_from_slice(&0x1A2B_3C4Du32.to_le_bytes()); // Byte-Order Magic
    shb[12..14].copy_from_slice(&1u16.to_le_bytes()); // Major Version 1
    shb[14..16].copy_from_slice(&0u16.to_le_bytes()); // Minor Version 0
    shb[16..24].copy_from_slice(&(-1i64).to_le_bytes()); // Unspecified Section Length
    shb[24..28].copy_from_slice(&28u32.to_le_bytes());
    w.write_all(&shb)?;

    // 2. Interface Description Block (IDB, Block Type = 0x00000001, LINKTYPE_ETHERNET = 1, snaplen = 256)
    let mut idb = [0u8; 20];
    idb[0..4].copy_from_slice(&0x0000_0001u32.to_le_bytes());
    idb[4..8].copy_from_slice(&20u32.to_le_bytes());
    idb[8..10].copy_from_slice(&1u16.to_le_bytes()); // LinkType: LINKTYPE_ETHERNET
    idb[10..12].copy_from_slice(&0u16.to_le_bytes()); // Reserved
    idb[12..16].copy_from_slice(&256u32.to_le_bytes()); // SnapLen
    idb[16..20].copy_from_slice(&20u32.to_le_bytes());
    w.write_all(&idb)?;
    Ok(())
}

fn ipv4_header_checksum(hdr: &[u8; 20]) -> u16 {
    let mut sum: u32 = 0;
    for chunk in hdr.chunks_exact(2) {
        sum += u16::from_be_bytes([chunk[0], chunk[1]]) as u32;
    }
    while (sum >> 16) != 0 {
        sum = (sum & 0xFFFF) + (sum >> 16);
    }
    !(sum as u16)
}

fn write_pcapng_epb<W: Write>(w: &mut W, s: &WireSample) -> std::io::Result<()> {
    // Synthetic frame: 14B Ethernet + 20B IPv4 + 8B UDP + captured payload
    const ETH_LEN: usize = 14;
    const IPV4_LEN: usize = 20;
    const UDP_LEN: usize = 8;
    const HDR_LEN: usize = ETH_LEN + IPV4_LEN + UDP_LEN; // 42 bytes

    let cap_payload = s.cap_len as usize;
    let cap_frame_len = HDR_LEN + cap_payload;
    let orig_frame_len = HDR_LEN.saturating_add(s.orig_len as usize);
    let pad = (4 - (cap_frame_len % 4)) % 4;
    let total_block_len = (32 + cap_frame_len + pad) as u32;

    let mut frame = [0u8; HDR_LEN + PCAP_SNAPLEN];
    // Ethernet header: synthetic MACs encode TX vs RX clearly in Wireshark
    if s.dir == DIR_TX {
        frame[0..6].copy_from_slice(&[0x02, 0x51, 0x4C, 0x00, 0x00, 0x02]); // dst
        frame[6..12].copy_from_slice(&[0x02, 0x51, 0x4C, 0x00, 0x00, 0x01]); // src
    } else {
        frame[0..6].copy_from_slice(&[0x02, 0x51, 0x4C, 0x00, 0x00, 0x01]);
        frame[6..12].copy_from_slice(&[0x02, 0x51, 0x4C, 0x00, 0x00, 0x02]);
    }
    frame[12..14].copy_from_slice(&0x0800u16.to_be_bytes()); // EtherType IPv4

    // IPv4 header (20 bytes)
    let ip_total_len = (IPV4_LEN + UDP_LEN + (s.orig_len as usize).min(65507)) as u16;
    let mut ipv4 = [0u8; 20];
    ipv4[0] = 0x45; // Version 4, IHL 5
    ipv4[1] = 0x00;
    ipv4[2..4].copy_from_slice(&ip_total_len.to_be_bytes());
    ipv4[4..6].copy_from_slice(&((s.qpc_us & 0xFFFF) as u16).to_be_bytes());
    ipv4[6..8].copy_from_slice(&0x4000u16.to_be_bytes()); // DF
    ipv4[8] = 64; // TTL
    ipv4[9] = 17; // Protocol UDP
    ipv4[12..16].copy_from_slice(&s.src_ip);
    ipv4[16..20].copy_from_slice(&s.dst_ip);
    let csum = ipv4_header_checksum(&ipv4);
    ipv4[10..12].copy_from_slice(&csum.to_be_bytes());
    frame[ETH_LEN..ETH_LEN + IPV4_LEN].copy_from_slice(&ipv4);

    // UDP header (8 bytes; checksum = 0 optional in IPv4 because payload is truncated to snaplen)
    let udp_len = (UDP_LEN + (s.orig_len as usize).min(65527)) as u16;
    let udp_off = ETH_LEN + IPV4_LEN;
    frame[udp_off..udp_off + 2].copy_from_slice(&s.src_port.to_be_bytes());
    frame[udp_off + 2..udp_off + 4].copy_from_slice(&s.dst_port.to_be_bytes());
    frame[udp_off + 4..udp_off + 6].copy_from_slice(&udp_len.to_be_bytes());
    frame[udp_off + 6..udp_off + 8].copy_from_slice(&0u16.to_be_bytes());

    frame[HDR_LEN..HDR_LEN + cap_payload].copy_from_slice(&s.payload[..cap_payload]);

    // Enhanced Packet Block (EPB, Block Type = 0x00000006)
    let ts_high = (s.wall_us >> 32) as u32;
    let ts_low = (s.wall_us & 0xFFFF_FFFF) as u32;
    let mut epb_hdr = [0u8; 28];
    epb_hdr[0..4].copy_from_slice(&0x0000_0006u32.to_le_bytes());
    epb_hdr[4..8].copy_from_slice(&total_block_len.to_le_bytes());
    epb_hdr[8..12].copy_from_slice(&0u32.to_le_bytes()); // Interface ID 0
    epb_hdr[12..16].copy_from_slice(&ts_high.to_le_bytes());
    epb_hdr[16..20].copy_from_slice(&ts_low.to_le_bytes());
    epb_hdr[20..24].copy_from_slice(&(cap_frame_len as u32).to_le_bytes());
    epb_hdr[24..28].copy_from_slice(&(orig_frame_len as u32).to_le_bytes());

    w.write_all(&epb_hdr)?;
    w.write_all(&frame[..cap_frame_len])?;
    if pad > 0 {
        w.write_all(&[0u8; 3][..pad])?;
    }
    w.write_all(&total_block_len.to_le_bytes())?;
    Ok(())
}

fn format_ip(o: [u8; 4]) -> Ipv4Addr {
    Ipv4Addr::new(o[0], o[1], o[2], o[3])
}

fn write_jsonl_event<W: Write>(w: &mut W, s: &WireSample) -> std::io::Result<()> {
    let dir_str = if s.dir == DIR_TX { "tx" } else { "rx" };
    let tr_str = match s.transport {
        TRANSPORT_UDP_DIRECT => "udp_direct",
        TRANSPORT_UDP_RELAY => "udp_relay",
        TRANSPORT_WS_RELAY => "ws_relay",
        TRANSPORT_QUIC_DGRAM => "quic_dgram",
        _ => "other",
    };
    if s.transport == TRANSPORT_QUIC_DGRAM {
        writeln!(
            w,
            "{{\"qpc_us\":{},\"wall_us\":{},\"dir\":\"{}\",\"tr\":\"{}\",\"proto\":\"{}\",\"route\":{},\"len\":{},\"fid\":{},\"si\":{},\"k\":{},\"m\":{},\"fl\":{},\"a0\":{},\"a1\":{}}}",
            s.qpc_us,
            s.wall_us,
            dir_str,
            tr_str,
            s.proto.as_str(),
            s.route_code,
            s.orig_len,
            s.frame_id,
            s.shard_idx,
            s.data_shards,
            s.parity_shards,
            s.flags,
            s.aux0,
            s.aux1
        )
    } else {
        writeln!(
            w,
            "{{\"qpc_us\":{},\"wall_us\":{},\"dir\":\"{}\",\"tr\":\"{}\",\"proto\":\"{}\",\"route\":{},\"len\":{},\"src\":\"{}:{}\",\"dst\":\"{}:{}\",\"tun_if\":{}}}",
            s.qpc_us,
            s.wall_us,
            dir_str,
            tr_str,
            s.proto.as_str(),
            s.route_code,
            s.orig_len,
            format_ip(s.src_ip),
            s.src_port,
            format_ip(s.dst_ip),
            s.dst_port,
            s.aux0
        )
    }
}

fn writer_loop(rx: mpsc::Receiver<TapCmd>) {
    let mut pcap_w: Option<BufWriter<File>> = None;
    let mut jsonl_w: Option<BufWriter<File>> = None;
    let mut active_pcap_path: Option<PathBuf> = None;
    let mut active_jsonl_path: Option<PathBuf> = None;
    let mut pcap_bytes: u64 = 0;
    let mut jsonl_bytes: u64 = 0;
    let mut pending_since_flush: usize = 0;

    let rotate_pcap = |pcap_w: &mut Option<BufWriter<File>>,
                       active: &Option<PathBuf>,
                       bytes: &mut u64| {
        let Some(path) = active.as_ref() else { return };
        if let Some(mut old_w) = pcap_w.take() {
            let _ = old_w.flush();
            drop(old_w);
        }
        let prev = rotated_prev_path(path);
        let _ = std::fs::remove_file(&prev);
        let _ = std::fs::rename(path, &prev);
        if let Ok(pf) = OpenOptions::new().create(true).write(true).truncate(true).open(path) {
            let mut pb = BufWriter::with_capacity(64 * 1024, pf);
            if write_pcapng_header(&mut pb).is_ok() {
                let _ = pb.flush();
                *pcap_w = Some(pb);
                *bytes = 128;
            }
        }
    };

    let rotate_jsonl = |jsonl_w: &mut Option<BufWriter<File>>,
                        active: &Option<PathBuf>,
                        bytes: &mut u64| {
        let Some(path) = active.as_ref() else { return };
        if let Some(mut old_w) = jsonl_w.take() {
            let _ = old_w.flush();
            drop(old_w);
        }
        let prev = rotated_prev_path(path);
        let _ = std::fs::remove_file(&prev);
        let _ = std::fs::rename(path, &prev);
        if let Ok(jf) = OpenOptions::new().create(true).write(true).truncate(true).open(path) {
            *jsonl_w = Some(BufWriter::with_capacity(64 * 1024, jf));
            *bytes = 0;
        }
    };

    loop {
        match rx.recv_timeout(Duration::from_millis(50)) {
            Ok(TapCmd::Sample(s)) => {
                if s.write_pcap {
                    if pcap_bytes >= MAX_PCAP_FILE_BYTES {
                        rotate_pcap(&mut pcap_w, &active_pcap_path, &mut pcap_bytes);
                    }
                    if let Some(pw) = pcap_w.as_mut() {
                        if write_pcapng_epb(pw, &s).is_ok() {
                            WRITTEN_PCAP_PACKETS.fetch_add(1, Ordering::Relaxed);
                            pcap_bytes = pcap_bytes.saturating_add(76 + u64::from(s.cap_len));
                        }
                    }
                }
                if jsonl_bytes >= MAX_JSONL_FILE_BYTES {
                    rotate_jsonl(&mut jsonl_w, &active_jsonl_path, &mut jsonl_bytes);
                }
                if let Some(jw) = jsonl_w.as_mut() {
                    if write_jsonl_event(jw, &s).is_ok() {
                        WRITTEN_PACKETS.fetch_add(1, Ordering::Relaxed);
                        jsonl_bytes = jsonl_bytes.saturating_add(190);
                    }
                }
                pending_since_flush += 1;
                if pending_since_flush >= 256 {
                    if let Some(pw) = pcap_w.as_mut() {
                        let _ = pw.flush();
                    }
                    if let Some(jw) = jsonl_w.as_mut() {
                        let _ = jw.flush();
                    }
                    pending_since_flush = 0;
                }
            }
            Ok(TapCmd::Flush(ack)) => {
                if let Some(pw) = pcap_w.as_mut() {
                    let _ = pw.flush();
                    let _ = pw.get_ref().sync_data();
                }
                if let Some(jw) = jsonl_w.as_mut() {
                    let _ = jw.flush();
                    let _ = jw.get_ref().sync_data();
                }
                pending_since_flush = 0;
                let _ = ack.send(());
            }
            Ok(TapCmd::Reconfigure {
                pcap_path,
                jsonl_path,
                ack,
            }) => {
                let res = (|| -> std::io::Result<()> {
                    let pf = OpenOptions::new()
                        .create(true)
                        .write(true)
                        .truncate(true)
                        .open(&pcap_path)?;
                    let mut pb = BufWriter::with_capacity(64 * 1024, pf);
                    write_pcapng_header(&mut pb)?;
                    pb.flush()?;

                    let jf = OpenOptions::new()
                        .create(true)
                        .write(true)
                        .truncate(true)
                        .open(&jsonl_path)?;
                    let jb = BufWriter::with_capacity(64 * 1024, jf);

                    pcap_w = Some(pb);
                    jsonl_w = Some(jb);
                    active_pcap_path = Some(pcap_path);
                    active_jsonl_path = Some(jsonl_path);
                    pcap_bytes = 128;
                    jsonl_bytes = 0;
                    pending_since_flush = 0;
                    Ok(())
                })();
                let _ = ack.send(res);
            }
            Err(mpsc::RecvTimeoutError::Timeout) => {
                if pending_since_flush > 0 {
                    if let Some(pw) = pcap_w.as_mut() {
                        let _ = pw.flush();
                    }
                    if let Some(jw) = jsonl_w.as_mut() {
                        let _ = jw.flush();
                    }
                    pending_since_flush = 0;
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
    fn wire_tap_writes_valid_pcapng_scrubs_secrets_and_anonymizes_public_ip() {
        let dir = std::env::temp_dir().join(format!(
            "qlink_wire_tap_test_{}_{}",
            std::process::id(),
            wall_now_us()
        ));
        let (pcap_path, jsonl_path) = enable_in_dir(&dir, "unit", false).unwrap();

        // 1. Relay 0x03 packet with sensitive 16-byte token `[1..17]` + public remote IP
        let mut relay_pkt = vec![crate::mux::MAGIC_RELAY; 64];
        for b in &mut relay_pkt[1..crate::mux::RELAY_HEADER_LEN] {
            *b = 0xAB; // secret token sentinel
        }
        relay_pkt[crate::mux::RELAY_HEADER_LEN] = 0xC0; // QUIC long header marker
        let local: SocketAddr = "192.168.1.10:50000".parse().unwrap();
        let pub_remote: SocketAddr = "47.99.88.77:51820".parse().unwrap();
        record_wire_packet(DIR_TX, TRANSPORT_UDP_RELAY, local, pub_remote, &relay_pkt, 3, 0);

        // 2. Logical media video v2 header event
        record_media_datagram(
            DIR_RX,
            WireProtoKind::MediaVideoV2,
            0,
            1180,
            42,
            3,
            10,
            2,
            0x01,
            1200,
            0,
        );

        flush_now();
        disable();

        // Verify PCAPNG structure (SHB + IDB + EPB) and scrubbed token
        let raw = std::fs::read(&pcap_path).unwrap();
        assert!(raw.len() > 48, "pcapng must contain SHB + IDB + EPB");
        assert_eq!(&raw[0..4], &0x0A0D_0D0Au32.to_le_bytes(), "SHB magic");
        assert_eq!(&raw[28..32], &0x0000_0001u32.to_le_bytes(), "IDB block type");
        assert_eq!(&raw[48..52], &0x0000_0006u32.to_le_bytes(), "EPB block type");
        // Verify secret token sentinel sequence (16x 0xAB) NEVER appears in PCAPNG!
        let secret_needle = [0xABu8; 16];
        assert!(
            !raw.windows(16).any(|w| w == secret_needle),
            "relay session_token MUST be scrubbed before writing PCAPNG!"
        );
        // Verify public IP 47.99.88.77 was anonymized to RFC 5737 198.51.100.x
        let jsonl = std::fs::read_to_string(&jsonl_path).unwrap();
        assert!(!jsonl.contains("47.99.88.77"), "public IP must be anonymized");
        assert!(jsonl.contains("198.51.100."), "anonymized TEST-NET-2 IP expected");
        assert!(jsonl.contains("\"proto\":\"relay_quic\""));
        assert!(jsonl.contains("\"proto\":\"media_video_v2\""));
        assert!(jsonl.contains("\"fid\":42"));

        let _ = std::fs::remove_dir_all(&dir);
    }
}
