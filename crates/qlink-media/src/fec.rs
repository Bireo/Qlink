//! Adaptive Reed-Solomon FEC framing over QUIC Unreliable Datagrams.
//!
//! Splits each compressed video frame into `K` equal-sized even-byte data shards
//! (<= 1140 bytes each, keeping total datagram <= 1162 bytes < 1200-byte QUIC MTU)
//! and generates `M` parity shards using SIMD-accelerated Reed-Solomon (`reed-solomon-simd`).
//!
//! Receiving ANY `K` shards out of `K + M` reconstructs the full frame in 0 RTT!

use bytes::Bytes;
use qlink_proto::media::{NackShardsDatagram, VideoShardHeader, FLAG_KEYFRAME, FLAG_NEW_FRAME};
use std::collections::{BTreeMap, VecDeque};
use std::time::{Duration, Instant};

/// Max payload per shard (even number; + 22-byte header = 1122 bytes, safely below 1200-byte QUIC MTU
/// while cutting UDP/QUIC PPS & encryption header overhead by ~15% on LAN and cross-network P2P).
pub const MAX_SHARD_PAYLOAD: usize = 1100;
/// Safe fallback shard payload when LAN DF-PMTU probe fails (1140B + 28B v2 header = 1168B < 1200B QUIC MTU).
pub const SAFE_FALLBACK_SHARD_PAYLOAD: usize = 1140;
/// Verified LAN DF-PMTU shard payload (1410B + 28B v2 header = 1438B < 1500B Ethernet MTU, ~20% fewer shards).
pub const LAN_PMTU_SHARD_PAYLOAD: usize = 1410;
/// Maximum shards per frame supported by this framing (prevents OOM from malformed headers).
pub const MAX_TOTAL_SHARDS: usize = 2048;
/// Reassembly timeout for P-frames before declaring a frame unrecoverable and requesting IDR.
const FRAME_EXPIRE: Duration = Duration::from_millis(120);
/// Timeout for larger IDR keyframes over mobile hotspot / 5G RTT (75-150ms).
const KEYFRAME_EXPIRE: Duration = Duration::from_millis(320);
/// Small reorder grace window so Wi-Fi/5G UDP reordering between consecutive P-frames
/// never triggers false frame drops or spurious IDR storms, while bounding tail-loss stalls.
const REORDER_GRACE: Duration = Duration::from_millis(12);
/// Maximum number of completed newer P-frames held behind a stalled P-frame before fast-fail.
const MAX_DEFERRED_P_FRAMES: usize = 6;
/// Maximum number of completed newer P-frames preserved behind an in-flight recovering keyframe
/// (covers a full 150-200ms WAN/5G NACK RTT at 60fps without evicting `KF + 1` and breaking the GOP).
const MAX_DEFERRED_BEHIND_KEYFRAME: usize = 20;
/// Maximum concurrent incomplete `frame_id` entries retained in `FecDecoder.pending` (QLK-049).
pub const MAX_PENDING_FRAMES: usize = 32;
/// Strict R9 RTT threshold above which P-frame NACK is suppressed (only IDR keyframe NACK allowed).
pub const PFRAME_NACK_MAX_RTT_MS: f64 = 40.0;

fn configured_max_pending_frames() -> usize {
    static CAP: std::sync::OnceLock<usize> = std::sync::OnceLock::new();
    *CAP.get_or_init(|| {
        std::env::var("QLINK_FEC_MAX_PENDING")
            .ok()
            .and_then(|v| v.parse::<usize>().ok())
            .map(|n| n.clamp(8, 128))
            .unwrap_or(MAX_PENDING_FRAMES)
    })
}

#[derive(Clone, Copy, Debug)]
pub struct FrameMeta {
    pub codec: u8,
    pub display_index: u8,
    pub frame_id: u32,
    pub rtp_ts_90k: u32,
    pub keyframe: bool,
    pub new_frame: bool,
}

/// Optional v2.2 per-frame telemetry & extended flags encoded into `0x11` headers.
#[derive(Clone, Copy, Debug, Default)]
pub struct FrameTelemetryV2 {
    pub protocol_v2: bool,
    /// Additional flag bits (`FLAG_BT709_FULL | FLAG_CHROMA_444 | FLAG_INTRA_REFRESH | FLAG_CURSOR_OMITTED`).
    pub extra_flags: u8,
    pub cap_delta_10us: u16,
    pub enc_delta_10us: u16,
    pub send_ts_ms_low: u16,
    pub session_clock_us: u32,
}

/// Cost-aware Reed-Solomon parity count `M` for `K` data shards under observed loss `loss_pct`:
/// - Uses upper-tail binomial margin `k*p + z*sqrt(k*p*(1-p))` so large frames scale efficiently
///   instead of linearly over-protecting, while small frames cover 1-2 shard bursts.
/// - Caps parity at `16%` during congestion (`congested == true`) to prevent parity amplification.
pub fn optimal_parity_shards(k: usize, loss_pct: f32, is_keyframe: bool, congested: bool) -> usize {
    if k == 0 {
        return 0;
    }
    let p = (loss_pct.clamp(0.0, 40.0) / 100.0) as f64;
    if p < 0.002 && !is_keyframe {
        return 0;
    }
    let kf = k as f64;
    let (mean, sigma, z) = if p >= 0.08 {
        // Heavy random loss (>= 8%, e.g. 10% weak-net): account for parity shards also suffering
        // loss `p` so small frames (k=5..12) & IDRs survive 10% loss without breaking the GOP.
        let survive = (1.0 - p).max(0.5);
        ((kf * p) / survive, (kf * p).sqrt() / survive, if is_keyframe { 2.6 } else { 2.4 })
    } else if p >= 0.035 && is_keyframe {
        // Moderate loss (>= 3.5%) keyframes: protect recovery IDRs so double-IDR gaps never occur.
        let survive = (1.0 - p).max(0.5);
        ((kf * p) / survive, (kf * p).sqrt() / survive, 2.4)
    } else if p >= 0.045 {
        // 5% random loss P-frames: slightly tighter upper-tail margin without inflating 1-3% WAN.
        let survive = (1.0 - p).max(0.5);
        ((kf * p) / survive, (kf * p).sqrt() / survive, 2.05)
    } else {
        (kf * p, (kf * p * (1.0 - p)).sqrt(), if is_keyframe { 2.3 } else { 1.8 })
    };
    let raw_m = (mean + z * sigma).ceil() as usize;
    let min_m = if is_keyframe {
        if p >= 0.01 { 2 } else { 1 }
    } else if (p >= 0.03 && k >= 3) || (p >= 0.015 && k >= 10) {
        2
    } else if p >= 0.005 {
        1
    } else {
        0
    };
    let max_ratio = if congested {
        0.16
    } else if is_keyframe {
        0.40
    } else if k <= 12 && p >= 0.08 {
        0.55
    } else {
        0.35
    };
    let max_m = ((kf * max_ratio).ceil() as usize).max(min_m);
    raw_m.clamp(min_m, max_m)
}

/// Stage 4 S4.3: Plans `(data_shards, parity_shards, shard_len)` using binomial upper-tail
/// `optimal_parity_shards` when `QLINK_S4_WEAKNET_ADAPT=1` (falls back to linear `plan_shards_with_mtu`
/// when rolled back to `=0`).
pub fn plan_shards_adaptive(
    frame_len: usize,
    loss_pct: f32,
    is_keyframe: bool,
    congested: bool,
    fallback_ratio: f32,
    max_shard_payload: usize,
) -> (usize, usize, usize) {
    if !crate::sqc::weaknet_adapt_enabled() {
        return plan_shards_with_mtu(frame_len, fallback_ratio, max_shard_payload);
    }
    let (k, linear_m, shard_len) = plan_shards_with_mtu(frame_len, fallback_ratio, max_shard_payload);
    let eff_loss = if loss_pct.is_finite() && loss_pct > 0.0 {
        loss_pct
    } else {
        (fallback_ratio * 100.0 / 2.2).clamp(0.0, 20.0)
    };
    let mut m = optimal_parity_shards(k, eff_loss, is_keyframe, congested);
    if is_keyframe && fallback_ratio > 0.005 {
        m = m.max(1);
    }
    if congested {
        let cap = ((k as f64) * 0.20).ceil() as usize;
        // Preserve a viable keyframe parity floor even under congestion so large IDRs (e.g. k=49)
        // never drop to m=2 (4% parity) and die on 1-2 lost shards during 8-12% real loss.
        let kf_floor = if is_keyframe && k >= 12 {
            let baseline = ((k as f64) * f64::from(fallback_ratio.clamp(0.10, 0.16))).ceil() as usize;
            baseline.max(3)
        } else {
            usize::from(is_keyframe)
        };
        m = m.max(kf_floor).min(cap.max(kf_floor));
    } else if eff_loss < 0.2 && fallback_ratio <= 0.001 && !is_keyframe {
        m = 0;
    } else if linear_m > 0 && eff_loss < 0.5 && fallback_ratio > 0.05 {
        // Respect proactive WAN baseline floor when observed loss hasn't spiked yet.
        m = m.max(linear_m.min(((k as f64) * 0.20).ceil() as usize));
    }
    (k, m, shard_len)
}

/// Computes `(data_shards, parity_shards, shard_len)` for a frame using default `MAX_SHARD_PAYLOAD`.
pub fn plan_shards(frame_len: usize, parity_ratio: f32) -> (usize, usize, usize) {
    plan_shards_with_mtu(frame_len, parity_ratio, MAX_SHARD_PAYLOAD)
}

/// Computes `(data_shards, parity_shards, shard_len)` for a frame with an explicit negotiated shard payload ceiling.
pub fn plan_shards_with_mtu(
    frame_len: usize,
    parity_ratio: f32,
    max_shard_payload: usize,
) -> (usize, usize, usize) {
    let clamped_mtu = (max_shard_payload.clamp(512, 1420)) & !1;
    let effective_len = frame_len.max(2);
    let data_shards = effective_len.div_ceil(clamped_mtu).max(1);
    let raw_shard_len = effective_len.div_ceil(data_shards).max(2);
    // reed-solomon-simd requires shard byte length to be an even non-zero multiple of 2.
    let shard_len = if raw_shard_len % 2 == 1 {
        raw_shard_len + 1
    } else {
        raw_shard_len
    };
    let ratio = parity_ratio.clamp(0.0, 0.5);
    let parity_shards = if ratio <= 0.001 {
        0
    } else {
        // On WAN/5G links (`ratio >= 0.14`) with >=3 data shards, guarantee at least 2 parity
        // shards so consecutive 2-packet cellular TTI micro-bursts recover in 0-RTT without 200ms gaps.
        let min_m = if ratio >= 0.14 && data_shards >= 3 { 2 } else { 1 };
        ((data_shards as f32 * ratio).ceil() as usize).max(min_m)
    };
    (data_shards, parity_shards, shard_len)
}

/// Encodes one compressed video frame into QUIC Datagram payloads (K data + M parity) using v2 `0x11` headers.
pub fn encode_frame(frame: &[u8], meta: FrameMeta, parity_ratio: f32) -> Result<Vec<Bytes>, String> {
    encode_frame_v2(
        frame,
        meta,
        FrameTelemetryV2 {
            protocol_v2: true,
            ..Default::default()
        },
        parity_ratio,
    )
}

/// Encodes one compressed video frame with optional v2 `0x11` telemetry & capability flags.
pub fn encode_frame_v2(
    frame: &[u8],
    meta: FrameMeta,
    v2: FrameTelemetryV2,
    parity_ratio: f32,
) -> Result<Vec<Bytes>, String> {
    encode_frame_v2_with_mtu(frame, meta, v2, parity_ratio, MAX_SHARD_PAYLOAD)
}

/// Encodes one compressed video frame with optional v2 `0x11` telemetry and DF-PMTU shard payload size.
pub fn encode_frame_v2_with_mtu(
    frame: &[u8],
    meta: FrameMeta,
    v2: FrameTelemetryV2,
    parity_ratio: f32,
    max_shard_payload: usize,
) -> Result<Vec<Bytes>, String> {
    if frame.is_empty() {
        return Err("cannot FEC-encode an empty frame".into());
    }
    let (k, m, shard_len) = plan_shards_with_mtu(frame.len(), parity_ratio, max_shard_payload);
    encode_frame_v2_planned(frame, meta, v2, k, m, shard_len)
}

/// Stage 4 S4.3: Encodes one compressed video frame using loss-adaptive binomial RS-FEC parity
/// (`optimal_parity_shards`), strictly capping congested overhead at `<= 16%`.
pub fn encode_frame_v2_adaptive(
    frame: &[u8],
    meta: FrameMeta,
    v2: FrameTelemetryV2,
    loss_pct: f32,
    congested: bool,
    fallback_ratio: f32,
    max_shard_payload: usize,
) -> Result<Vec<Bytes>, String> {
    if frame.is_empty() {
        return Err("cannot FEC-encode an empty frame".into());
    }
    let (k, m, shard_len) = plan_shards_adaptive(
        frame.len(),
        loss_pct,
        meta.keyframe,
        congested,
        fallback_ratio,
        max_shard_payload,
    );
    encode_frame_v2_planned(frame, meta, v2, k, m, shard_len)
}

fn encode_frame_v2_planned(
    frame: &[u8],
    meta: FrameMeta,
    v2: FrameTelemetryV2,
    k: usize,
    m: usize,
    shard_len: usize,
) -> Result<Vec<Bytes>, String> {
    if k + m > MAX_TOTAL_SHARDS {
        return Err(format!("frame too large for FEC ({k}+{m} shards)"));
    }

    // Zero-copy slice borrowing for all full shards: avoids `k` heap allocations and
    // intermediate copies per frame (huge savings at 60-144 FPS, especially on LAN `m == 0`).
    let mut tail_pad: Vec<u8> = Vec::new();
    let mut data_slices: Vec<&[u8]> = Vec::with_capacity(k);
    for i in 0..k {
        let start = i * shard_len;
        let end = (start + shard_len).min(frame.len());
        if end.saturating_sub(start) == shard_len {
            data_slices.push(&frame[start..end]);
        } else {
            tail_pad.clear();
            tail_pad.resize(shard_len, 0);
            if start < frame.len() {
                tail_pad[..end - start].copy_from_slice(&frame[start..end]);
            }
            // Push placeholder; replaced with `&tail_pad[..]` right after loop (only last shard can be short).
            data_slices.push(&[]);
        }
    }
    if !tail_pad.is_empty() {
        if let Some(slot) = data_slices.last_mut() {
            if slot.is_empty() {
                *slot = tail_pad.as_slice();
            }
        }
    }

    let parity_shards = if m > 0 {
        reed_solomon_simd::encode(k, m, data_slices.iter().copied())
            .map_err(|e| format!("RS-FEC encode failed (k={k}, m={m}, len={shard_len}): {e}"))?
    } else {
        Vec::new()
    };

    let flags = (if meta.keyframe { FLAG_KEYFRAME } else { 0 })
        | (if meta.new_frame { FLAG_NEW_FRAME } else { 0 })
        | (if v2.protocol_v2 { v2.extra_flags } else { 0 });

    let mut out = Vec::with_capacity(k + m);
    for (idx, shard) in data_slices
        .iter()
        .copied()
        .chain(parity_shards.iter().map(Vec::as_slice))
        .enumerate()
    {
        let header = VideoShardHeader {
            codec: meta.codec,
            flags,
            display_index: meta.display_index,
            frame_id: meta.frame_id,
            rtp_ts_90k: meta.rtp_ts_90k,
            shard_index: idx as u16,
            data_shards: k as u16,
            parity_shards: m as u16,
            frame_byte_len: frame.len() as u32,
            protocol_v2: v2.protocol_v2,
            cap_delta_10us: v2.cap_delta_10us,
            enc_delta_10us: v2.enc_delta_10us,
            send_ts_ms_low: v2.send_ts_ms_low,
            session_clock_us: v2.session_clock_us,
        };
        out.push(header.encode_auto(shard));
    }
    Ok(out)
}

#[derive(Debug, Clone)]
pub struct ReconstructedFrame {
    pub frame_id: u32,
    pub codec: u8,
    pub display_index: u8,
    pub rtp_ts_90k: u32,
    pub keyframe: bool,
    pub recovered_by_fec: bool,
    pub data: Bytes,
    /// Full wire flag byte (`FLAG_BT709_FULL`, `FLAG_CURSOR_OMITTED`, etc.).
    pub flags: u8,
    pub protocol_v2: bool,
    pub cap_delta_10us: u16,
    pub enc_delta_10us: u16,
    pub send_ts_ms_low: u16,
    pub session_clock_us: u32,
    /// Span from first shard arrival to frame completion (FEC reassembly + pacing time).
    pub fec_span_ms: f32,
}

#[derive(Default, Debug)]
pub struct FecOutput {
    pub completed: Vec<ReconstructedFrame>,
    pub dropped_frames: u32,
    pub fec_recovered_shards: u32,
    /// Out-of-order original data shards that arrived shortly AFTER a frame already finished
    /// via RS parity (pure UDP reordering, NOT packet loss — deducted from loss telemetry!).
    pub reordered_late_shards: u32,
    pub need_idr: bool,
    /// Phase 2.1: Time-budget gated selective shard NACK datagrams (`0x24`, 14 bytes each).
    pub nack_requests: Vec<NackShardsDatagram>,
}

struct FrameAssembly {
    meta: VideoShardHeader,
    shard_len: usize,
    created_at: Instant,
    last_shard_at: Instant,
    highest_shard_seen: usize,
    nack_sent_at: Option<Instant>,
    nack_rounds: u8,
    data: BTreeMap<usize, Bytes>,
    parity: BTreeMap<usize, Bytes>,
}

/// Stateful receiver-side FEC frame reassembler.
///
/// Preserves H.264/H.265 decode dependency order:
/// - A small P-frame arriving ahead of the last shard of a larger in-flight IDR keyframe
///   NEVER evicts the pending keyframe (preventing infinite IDR loss spirals over Wi-Fi/5G).
/// - Short out-of-order P-frame arrivals (within `REORDER_GRACE`) are reordered cleanly.
/// - A newly completed keyframe immediately supersedes all older incomplete/deferred frames.
/// - Phase 2.1: Emits strict R9 time-budget gated `0x24` selective shard NACKs for low-RTT P-frames
///   (`< 40ms`) and high-value IDR keyframes (`2.5×RTT`), never wasting bandwidth on unrescuable frames.
pub struct FecDecoder {
    pending: BTreeMap<u32, FrameAssembly>,
    deferred_p_frames: BTreeMap<u32, (ReconstructedFrame, Instant)>,
    last_completed_frame: Option<u32>,
    /// Strict reference-chain gate: once any reference frame is lost or expired, every subsequent
    /// dependent P-frame is dropped until a complete IDR keyframe resets the reference chain.
    /// Eliminates H.264 macroblock garbling / green corruption ("画面乱码") on all 3 platforms!
    broken_chain: bool,
    /// RTT/jitter-adaptive reorder grace window (10ms on clean LAN, up to 140ms under 80ms P2P jitter).
    reorder_grace: Duration,
    /// Jitter-adaptive P-frame expiry timeout (120ms baseline, up to 260ms under 80ms P2P jitter).
    pframe_expire: Duration,
    /// Jitter-adaptive deferred P-frame ceiling (6 baseline, up to 12 under heavy jitter; still bounded by QLK-049).
    max_deferred_p_frames: usize,
    /// Live smoothed RTT in milliseconds (0.0 when unknown).
    rtt_ms: f64,
    /// Live measured network arrival jitter in milliseconds.
    jitter_ms: f64,
    /// Receive-side 1s sliding-window NACK emission limiter (aligned with Stage 0 / QLK-050 cap).
    nack_win_start: Option<Instant>,
    nack_win_shards: usize,
    /// Recently FEC-reconstructed frames `(frame_id, missing_data_mask_lo128, completed_at)` used to
    /// distinguish 5G UDP reordering (late original data shard arriving within 250ms) from true loss.
    recent_fec_completed: VecDeque<(u32, u128, Instant)>,
}

impl Default for FecDecoder {
    fn default() -> Self {
        Self::new()
    }
}

impl FecDecoder {
    pub fn new() -> Self {
        Self {
            pending: BTreeMap::new(),
            deferred_p_frames: BTreeMap::new(),
            last_completed_frame: None,
            broken_chain: false,
            reorder_grace: REORDER_GRACE,
            pframe_expire: FRAME_EXPIRE,
            max_deferred_p_frames: MAX_DEFERRED_P_FRAMES,
            rtt_ms: 0.0,
            jitter_ms: 0.0,
            nack_win_start: None,
            nack_win_shards: 0,
            recent_fec_completed: VecDeque::with_capacity(64),
        }
    }

    pub fn reorder_grace_ms(&self) -> u64 {
        self.reorder_grace.as_millis() as u64
    }

    pub fn pframe_expire_ms(&self) -> u64 {
        self.pframe_expire.as_millis() as u64
    }

    /// Updates the reorder grace window and R9 NACK time-budget gate from live QUIC RTT so cross-network
    /// P2P/5G jitter never triggers spurious reference-chain breaks or wasteful high-RTT P-frame NACKs.
    pub fn set_rtt_ms(&mut self, rtt_ms: f64) {
        self.set_network_conditions(rtt_ms, 0.0);
    }

    /// Jitter-aware adaptive reorder grace (Stage 4 S4.4): balances LAN ultra-low latency (`10ms`)
    /// against high-jitter 5G/Wi-Fi/P2P reordering (up to `140ms` grace & `260ms` P-frame expiry for
    /// 80ms jitter so out-of-order shards reassemble cleanly without black-screen chain breaks).
    pub fn set_network_conditions(&mut self, rtt_ms: f64, jitter_ms: f64) {
        if rtt_ms.is_finite() && rtt_ms >= 0.0 {
            self.rtt_ms = rtt_ms;
            let j = if jitter_ms.is_finite() && jitter_ms > 0.0 {
                jitter_ms
            } else {
                0.0
            };
            self.jitter_ms = j;
            let rtt_grace = rtt_ms * 0.35;
            let floor = if rtt_ms > 0.0 && rtt_ms < 10.0 && j < 2.0 {
                10.0
            } else {
                REORDER_GRACE.as_millis() as f64
            };
            if crate::sqc::weaknet_adapt_enabled() {
                let jitter_grace = if j >= 2.0 { j * 1.55 + 12.0 } else { 0.0 };
                let ms = rtt_grace.max(jitter_grace).clamp(floor, 280.0) as u64;
                self.reorder_grace = Duration::from_millis(ms);
                let exp_ms = (FRAME_EXPIRE.as_millis() as f64 + j * 1.6 + self.rtt_ms * 0.5)
                    .clamp(120.0, 550.0) as u64;
                self.pframe_expire = Duration::from_millis(exp_ms);
                self.max_deferred_p_frames = if j >= 20.0 {
                    ((ms as usize) / 14 + 2).clamp(MAX_DEFERRED_P_FRAMES, 12)
                } else {
                    MAX_DEFERRED_P_FRAMES
                };
            } else {
                let jitter_grace = if j > 0.0 { j * 1.8 + 6.0 } else { 0.0 };
                let ms = rtt_grace.max(jitter_grace).clamp(floor, 65.0) as u64;
                self.reorder_grace = Duration::from_millis(ms);
                self.pframe_expire = FRAME_EXPIRE;
                self.max_deferred_p_frames = MAX_DEFERRED_P_FRAMES;
            }
        }
    }

    fn keyframe_expire_limit(&self) -> Duration {
        let base_ms = KEYFRAME_EXPIRE.as_millis() as f64;
        let rtt_part = if self.rtt_ms > 0.0 { self.rtt_ms * 2.6 } else { base_ms };
        let jit_part = if crate::sqc::weaknet_adapt_enabled() {
            base_ms + self.jitter_ms * 1.8
        } else {
            base_ms
        };
        let ms = rtt_part.max(jit_part).clamp(base_ms, 1600.0);
        Duration::from_millis(ms as u64)
    }

    /// Receive-side sliding-window NACK rate guard (strictly aligned 1:1 with Stage 0 / QLK-050
    /// `NACK_RATE_WINDOW = 100ms`, `MAX_NACK_SHARDS_PER_WINDOW = 8`).
    fn allow_rx_nack(&mut self, nack: &NackShardsDatagram, now: Instant) -> bool {
        if !crate::sqc::weaknet_adapt_enabled() {
            return true;
        }
        let reset = self
            .nack_win_start
            .is_none_or(|t| now.saturating_duration_since(t) >= crate::pacer::NACK_RATE_WINDOW);
        if reset {
            self.nack_win_start = Some(now);
            self.nack_win_shards = 0;
        }
        let (pkt_cap, cap) = if nack.is_keyframe() {
            (
                crate::pacer::MAX_NACK_SHARDS_PER_PKT_KF,
                crate::pacer::MAX_NACK_SHARDS_PER_WINDOW_KF,
            )
        } else {
            (
                crate::pacer::MAX_NACK_SHARDS_PER_PKT,
                (crate::pacer::MAX_NACK_SHARDS_PER_WINDOW * 3 / 4).max(1),
            )
        };
        let requested = nack.missing_indices().len().clamp(1, pkt_cap);
        if self.nack_win_shards.saturating_add(requested) > cap {
            return false;
        }
        self.nack_win_shards = self.nack_win_shards.saturating_add(requested);
        true
    }

    fn pframe_effective_grace(&self, assembly: &FrameAssembly) -> Duration {
        if assembly.nack_sent_at.is_some()
            && self.rtt_ms.is_finite()
            && self.rtt_ms > 0.0
            && self.rtt_ms < PFRAME_NACK_MAX_RTT_MS
        {
            let floor_ms = self.reorder_grace.as_millis() as f64;
            let nack_ms = (self.rtt_ms * 1.65).min(60.0).max(floor_ms) as u64;
            Duration::from_millis(nack_ms)
        } else {
            self.reorder_grace
        }
    }

    /// Strict R9 Time-Budget Gate: builds a 14B `0x24` NACK only when the retransmitted shard can arrive
    /// in time to save the frame.
    fn maybe_build_nack(
        assembly: &mut FrameAssembly,
        now: Instant,
        rtt_ms: f64,
        reorder_grace: Duration,
        force_tail_check: bool,
    ) -> Option<NackShardsDatagram> {
        let max_rounds = if rtt_ms < 10.0 || assembly.meta.is_keyframe() {
            3
        } else {
            2
        };
        if !rtt_ms.is_finite() || rtt_ms <= 0.0 || assembly.nack_rounds >= max_rounds {
            return None;
        }
        let k = usize::from(assembly.meta.data_shards);
        let m = usize::from(assembly.meta.parity_shards);
        let total_received = assembly.data.len() + assembly.parity.len();
        if total_received >= k {
            return None;
        }
        let is_kf = assembly.meta.is_keyframe();

        // Cooldown between NACK rounds for the same frame (~1.1 RTT, clamped 4..35ms so LAN 2nd-round tail rescue works!).
        let cooldown = Duration::from_secs_f64((rtt_ms * 1.1).clamp(4.0, 35.0) / 1000.0);
        if assembly
            .nack_sent_at
            .is_some_and(|t| now.saturating_duration_since(t) < cooldown)
        {
            return None;
        }

        // R9 Time-Budget Gate:
        let age_ms = now.saturating_duration_since(assembly.created_at).as_secs_f64() * 1000.0;
        let predicted_arrival_ms = age_ms + rtt_ms * 1.2;
        if is_kf {
            let kf_budget_ms = (rtt_ms * 2.5).max(KEYFRAME_EXPIRE.as_millis() as f64);
            if predicted_arrival_ms >= kf_budget_ms {
                return None;
            }
        } else {
            // Strict R9 gate: NEVER send P-frame NACK when RTT >= 40ms!
            if rtt_ms >= PFRAME_NACK_MAX_RTT_MS {
                return None;
            }
            // Account for OS timer tick granularity (up to 15.6ms on Windows) + 1.2*RTT while staying well below FRAME_EXPIRE (120ms).
            let p_budget_ms = (rtt_ms * 1.65 + 18.0)
                .max(reorder_grace.as_millis() as f64 + 18.0)
                .clamp(35.0, 85.0);
            if predicted_arrival_ms >= p_budget_ms {
                return None;
            }
        }

        // Decide whether we have concrete evidence of unrecoverable loss beyond FEC parity:
        let seen_span = assembly.highest_shard_seen + 1;
        let observed_holes = seen_span.saturating_sub(total_received);
        let tail_arrived = assembly.highest_shard_seen + 1 >= k + m;
        let holes_exceed_parity = observed_holes > m;
        let tail_stall_ms = (rtt_ms * 0.25).clamp(3.0, 8.0) as u64;
        let tail_stalled = force_tail_check
            && now.saturating_duration_since(assembly.last_shard_at)
                >= Duration::from_millis(tail_stall_ms);

        if !(tail_arrived || holes_exceed_parity || tail_stalled) {
            return None;
        }

        // Request only genuinely missing data shards:
        // - If tail arrived or stalled, scan `0..k` up to `deficit + 1`.
        // - If triggered early mid-frame (`holes_exceed_parity`), ONLY scan `0..k.min(highest_shard_seen)`
        //   so in-flight shards ahead of `highest_shard_seen` are NEVER falsely NACKed!
        let (scan_end, want) = if tail_arrived || tail_stalled {
            let deficit = k.saturating_sub(total_received);
            (k, (deficit + 1).min(48))
        } else {
            let confirmed_excess = observed_holes.saturating_sub(m);
            (k.min(assembly.highest_shard_seen), (confirmed_excess + 1).clamp(1, 48))
        };
        let mut missing = Vec::with_capacity(want);
        for idx in 0..scan_end {
            if !assembly.data.contains_key(&idx) {
                missing.push(idx as u16);
                if missing.len() >= want {
                    break;
                }
            }
        }
        let nack = NackShardsDatagram::from_missing_indices(assembly.meta.frame_id, is_kf, &missing)?;
        assembly.nack_sent_at = Some(now);
        assembly.nack_rounds = assembly.nack_rounds.saturating_add(1);
        Some(nack)
    }

    fn oldest_pending_id(&self) -> Option<u32> {
        self.pending.keys().next().copied()
    }

    /// True if `frame_id` can be decoded directly on top of `last_completed_frame` without a missing gap.
    fn is_contiguous_next(&self, frame_id: u32) -> bool {
        match self.last_completed_frame {
            None => true,
            Some(last) => frame_id == last.wrapping_add(1),
        }
    }

    fn break_chain(&mut self, out: &mut FecOutput) {
        self.broken_chain = true;
        self.deferred_p_frames.clear();
        // Drop all pending non-keyframes; keep any in-flight keyframe so recovery stays instant!
        self.pending.retain(|_, a| a.meta.is_keyframe());
        out.need_idr = true;
    }

    fn flush_ready_deferred(&mut self, out: &mut FecOutput) {
        if self.broken_chain {
            self.deferred_p_frames.clear();
            return;
        }
        loop {
            let Some(&next_id) = self.deferred_p_frames.keys().next() else {
                break;
            };
            if self.oldest_pending_id().is_some_and(|b| b <= next_id) {
                break;
            }
            if !self.is_contiguous_next(next_id) {
                break;
            }
            let (frame, _) = self.deferred_p_frames.remove(&next_id).unwrap();
            self.last_completed_frame = Some(frame.frame_id);
            out.completed.push(frame);
        }
    }

    fn push_deferred(&mut self, frame: ReconstructedFrame, now: Instant, max_cap: usize) {
        // Never evict the oldest deferred P-frame (`KF + 1`): evicting the head creates a guaranteed
        // dependency-chain gap that makes all newer deferred P-frames undecodable!
        if self.deferred_p_frames.len() < max_cap || self.deferred_p_frames.contains_key(&frame.frame_id) {
            self.deferred_p_frames.insert(frame.frame_id, (frame, now));
        }
    }

    /// Feeds one incoming QUIC video datagram and returns any completed frames.
    pub fn push_datagram(&mut self, datagram: Bytes, now: Instant) -> FecOutput {
        let mut out = FecOutput::default();
        let Some((hdr, payload)) = VideoShardHeader::decode(datagram) else {
            return out;
        };
        let k = usize::from(hdr.data_shards);
        let m = usize::from(hdr.parity_shards);
        let idx = usize::from(hdr.shard_index);
        let shard_len = payload.len();
        let frame_len = hdr.frame_byte_len as usize;
        if k == 0 || k + m > MAX_TOTAL_SHARDS || idx >= k + m || shard_len == 0 || frame_len == 0 {
            return out;
        }
        // QLK-049: Reject malformed headers where frame_byte_len violates (k-1)*shard_len < L <= k*shard_len.
        let Some(max_frame_len) = k.checked_mul(shard_len) else {
            return out;
        };
        let Some(min_frame_len) = (k - 1).checked_mul(shard_len) else {
            return out;
        };
        if frame_len <= min_frame_len || frame_len > max_frame_len {
            return out;
        }
        // Ignore frames we already delivered or superseded (u32 wrap-safe half-range comparison).
        // If an original data shard arrives shortly after FEC early-reconstruction, credit it as
        // pure UDP reordering (`reordered_late_shards`) so 5G jitter never inflates loss by 2x!
        if let Some(last) = self.last_completed_frame {
            let delta = hdr.frame_id.wrapping_sub(last);
            if delta == 0 || delta >= 0x8000_0000 {
                if idx < k && idx < 128 {
                    let bit = 1u128 << idx;
                    if let Some((_, mask, done_at)) = self
                        .recent_fec_completed
                        .iter_mut()
                        .rev()
                        .find(|(fid, _, _)| *fid == hdr.frame_id)
                    {
                        if (*mask & bit) != 0
                            && now.saturating_duration_since(*done_at) <= Duration::from_millis(250)
                        {
                            *mask &= !bit;
                            out.reordered_late_shards += 1;
                        }
                    }
                }
                return out;
            }
        }
        // While the H.264 reference chain is broken, drop stale P-frames EXCEPT those newer than an
        // already-assembling recovery keyframe (they depend on the incoming KF; dropping KF+1..KF+3
        // while a wire-paced KF finishes would immediately re-break the chain into an IDR storm!).
        if self.broken_chain && !hdr.is_keyframe() {
            let has_older_recovery_kf = self
                .pending
                .iter()
                .any(|(&id, a)| id < hdr.frame_id && a.meta.is_keyframe());
            if !has_older_recovery_kf {
                out.need_idr = true;
                return out;
            }
        }
        // Ignore duplicate shards for an already-reassembled deferred P-frame.
        if self.deferred_p_frames.contains_key(&hdr.frame_id) {
            return out;
        }

        // QLK-049: Bound concurrent incomplete frames to prevent OOM; evict oldest non-keyframe first.
        if !self.pending.contains_key(&hdr.frame_id) {
            let cap = configured_max_pending_frames();
            while self.pending.len() >= cap {
                let victim = self
                    .pending
                    .iter()
                    .find(|(_, a)| !a.meta.is_keyframe())
                    .map(|(&id, _)| id)
                    .or_else(|| {
                        if hdr.is_keyframe() {
                            self.pending.keys().next().copied()
                        } else {
                            None
                        }
                    });
                let Some(evict_id) = victim else {
                    out.dropped_frames += 1;
                    return out;
                };
                self.pending.remove(&evict_id);
                out.dropped_frames += 1;
            }
        }

        let entry = self.pending.entry(hdr.frame_id).or_insert_with(|| FrameAssembly {
            meta: hdr,
            shard_len: payload.len(),
            created_at: now,
            last_shard_at: now,
            highest_shard_seen: idx,
            nack_sent_at: None,
            nack_rounds: 0,
            data: BTreeMap::new(),
            parity: BTreeMap::new(),
        });

        // Reject inconsistent shards for the same frame_id.
        if entry.meta.data_shards != hdr.data_shards
            || entry.meta.parity_shards != hdr.parity_shards
            || entry.meta.frame_byte_len != hdr.frame_byte_len
            || entry.shard_len != payload.len()
        {
            return out;
        }

        entry.last_shard_at = now;
        if idx > entry.highest_shard_seen {
            entry.highest_shard_seen = idx;
        }

        if idx < k {
            entry.data.entry(idx).or_insert(payload);
        } else {
            entry.parity.entry(idx - k).or_insert(payload);
        }

        let total_received = entry.data.len() + entry.parity.len();
        if total_received < k {
            let rtt_ms = self.rtt_ms;
            let reorder_grace = self.reorder_grace;
            let built_nack = Self::maybe_build_nack(entry, now, rtt_ms, reorder_grace, false);
            if let Some(nack) = built_nack {
                if self.allow_rx_nack(&nack, now) {
                    out.nack_requests.push(nack);
                }
            }
            return out;
        }
        if total_received >= k {
            let assembly = self.pending.remove(&hdr.frame_id).unwrap();
            let mut missing_mask: u128 = 0;
            if assembly.data.len() < k {
                for di in 0..k.min(128) {
                    if !assembly.data.contains_key(&di) {
                        missing_mask |= 1u128 << di;
                    }
                }
            }
            if let Some((frame, recovered_shards)) = Self::finish(assembly, now) {
                out.fec_recovered_shards += recovered_shards;
                if recovered_shards > 0 && missing_mask != 0 {
                    while self.recent_fec_completed.len() >= 64 {
                        self.recent_fec_completed.pop_front();
                    }
                    self.recent_fec_completed
                        .push_back((frame.frame_id, missing_mask, now));
                }

                if frame.keyframe {
                    // A completed keyframe resets the decode chain cleanly: immediately evict all older pending/deferred frames.
                    let obsolete: Vec<u32> = self
                        .pending
                        .keys()
                        .copied()
                        .filter(|&id| id < frame.frame_id)
                        .collect();
                    if !obsolete.is_empty() {
                        out.dropped_frames += obsolete.len() as u32;
                        for id in obsolete {
                            self.pending.remove(&id);
                        }
                    }
                    self.deferred_p_frames.retain(|&id, _| id > frame.frame_id);
                    self.broken_chain = false;
                    self.last_completed_frame = Some(frame.frame_id);
                    out.completed.push(frame);
                    self.flush_ready_deferred(&mut out);
                    return out;
                }

                // Non-keyframe (P-frame): NEVER evict an older pending keyframe!
                let older_pending_kf = self
                    .pending
                    .iter()
                    .any(|(&id, a)| id < frame.frame_id && a.meta.is_keyframe());
                if older_pending_kf {
                    self.push_deferred(frame, now, MAX_DEFERRED_BEHIND_KEYFRAME);
                    return out;
                }

                // Check older pending P-frames: evict only those past effective reorder_grace (or if deferred queue is full).
                let max_deferred_p = self.max_deferred_p_frames;
                let evictable_p: Vec<u32> = self
                    .pending
                    .iter()
                    .filter(|(&id, a)| {
                        let eff_grace = self.pframe_effective_grace(a);
                        id < frame.frame_id
                            && !a.meta.is_keyframe()
                            && (now.saturating_duration_since(a.created_at) >= eff_grace
                                || self.deferred_p_frames.len() >= max_deferred_p)
                    })
                    .map(|(&id, _)| id)
                    .collect();
                if !evictable_p.is_empty() {
                    out.dropped_frames += evictable_p.len() as u32 + 1;
                    for id in evictable_p {
                        self.pending.remove(&id);
                    }
                    // Reference frame lost -> break chain immediately so decoders NEVER render corrupted P-frames!
                    self.break_chain(&mut out);
                    return out;
                }

                // If any fresh older P-frame is still in-flight OR there is a frame_id gap (whole-frame reorder/loss),
                // defer briefly within REORDER_GRACE before declaring chain broken.
                let still_older = self.pending.keys().any(|&id| id < frame.frame_id);
                if still_older || !self.is_contiguous_next(frame.frame_id) {
                    self.push_deferred(frame, now, max_deferred_p);
                } else {
                    self.last_completed_frame = Some(frame.frame_id);
                    out.completed.push(frame);
                    self.flush_ready_deferred(&mut out);
                }
            }
        }

        out
    }

    /// Expires frames that waited past `FRAME_EXPIRE` (or `KEYFRAME_EXPIRE` for keyframes,
    /// or `REORDER_GRACE` for P-frames holding back newer completed P-frames, or deferred P-frames
    /// stuck behind a totally-lost missing frame_id gap), and emits tail-loss R9 gated NACKs.
    pub fn expire(&mut self, now: Instant) -> FecOutput {
        let mut out = FecOutput::default();
        let newest_deferred = self.deferred_p_frames.keys().next_back().copied();
        let grace = self.reorder_grace;
        let kf_expire = self.keyframe_expire_limit();
        let pf_expire = self.pframe_expire;
        // A keyframe is paced out at wire rate and may legitimately occupy the chain for up to
        // `KEYFRAME_EXPIRE`. While it is still assembling, every P-frame behind it is unusable
        // anyway, so their loss budget must NOT collapse to the short reorder grace just because
        // a newer frame already completed -- that premature break would discard all deferred
        // P-frames and turn a slow-but-healthy keyframe into an IDR storm.
        let keyframe_in_flight = self.pending.values().any(|a| a.meta.is_keyframe());
        let expired: Vec<(u32, bool)> = self
            .pending
            .iter()
            .filter_map(|(&id, a)| {
                let is_kf = a.meta.is_keyframe();
                let limit = if is_kf {
                    kf_expire
                } else if !keyframe_in_flight && newest_deferred.is_some_and(|d| d > id) {
                    self.pframe_effective_grace(a)
                } else {
                    pf_expire
                };
                if now.saturating_duration_since(a.created_at) >= limit {
                    Some((id, is_kf))
                } else {
                    None
                }
            })
            .collect();

        if !expired.is_empty() {
            let mut max_expired_id = 0u32;
            for &(id, _) in &expired {
                self.pending.remove(&id);
                out.dropped_frames += 1;
                max_expired_id = max_expired_id.max(id);
            }
            // If a newer recovery keyframe is already assembling in `pending`, expiring pre-keyframe
            // P-frames is harmless — do NOT wipe post-keyframe deferred P-frames or trigger a new IDR!
            let newer_kf_in_flight = self
                .pending
                .iter()
                .any(|(&id, a)| id > max_expired_id && a.meta.is_keyframe());
            if !newer_kf_in_flight {
                self.break_chain(&mut out);
            }
            // Still check surviving pending keyframes for tail-loss NACK so a new IDR is rescued immediately.
            let rtt_ms = self.rtt_ms;
            let mut pending_nacks = Vec::new();
            for assembly in self.pending.values_mut() {
                if assembly.meta.is_keyframe() {
                    if let Some(nack) = Self::maybe_build_nack(assembly, now, rtt_ms, grace, true) {
                        pending_nacks.push(nack);
                    }
                }
            }
            for nack in pending_nacks {
                if self.allow_rx_nack(&nack, now) {
                    out.nack_requests.push(nack);
                }
            }
            return out;
        }

        // Check surviving pending frames for tail-loss NACK eligibility (R9 time-budget gated).
        let rtt_ms = self.rtt_ms;
        let mut pending_nacks = Vec::new();
        for assembly in self.pending.values_mut() {
            if let Some(nack) = Self::maybe_build_nack(assembly, now, rtt_ms, grace, true) {
                pending_nacks.push(nack);
            }
        }
        for nack in pending_nacks {
            if self.allow_rx_nack(&nack, now) {
                out.nack_requests.push(nack);
            }
        }

        // Also catch total-loss frame_id gaps (all shards of frame N lost in flight so N never entered `pending`):
        // if deferred frame N+1 has waited past reorder_grace, declare the gap lost and request an IDR cleanly.
        if !self.broken_chain {
            let stale_gap = self
                .deferred_p_frames
                .iter()
                .next()
                .is_some_and(|(&id, (_, arrived_at))| {
                    !self.is_contiguous_next(id)
                        && !self.pending.keys().any(|&p| p < id)
                        && now.saturating_duration_since(*arrived_at) >= grace
                });
            if stale_gap {
                out.dropped_frames += 1;
                self.break_chain(&mut out);
                return out;
            }
        }

        if !self.deferred_p_frames.is_empty() {
            self.flush_ready_deferred(&mut out);
        }

        out
    }

    fn finish(assembly: FrameAssembly, completed_at: Instant) -> Option<(ReconstructedFrame, u32)> {
        let k = usize::from(assembly.meta.data_shards);
        let m = usize::from(assembly.meta.parity_shards);
        let frame_len = assembly.meta.frame_byte_len as usize;
        let shard_len = assembly.shard_len;
        let total_cap = k.checked_mul(shard_len)?;
        if frame_len == 0 || frame_len > total_cap {
            return None;
        }
        let fec_span_ms = completed_at
            .saturating_duration_since(assembly.created_at)
            .as_secs_f32()
            * 1000.0;

        // Fast path: all K original data shards arrived intact -> zero RS math!
        if assembly.data.len() == k {
            let mut full = Vec::with_capacity(total_cap);
            for i in 0..k {
                full.extend_from_slice(assembly.data.get(&i)?);
            }
            full.truncate(frame_len);
            return Some((
                ReconstructedFrame {
                    frame_id: assembly.meta.frame_id,
                    codec: assembly.meta.codec,
                    display_index: assembly.meta.display_index,
                    rtp_ts_90k: assembly.meta.rtp_ts_90k,
                    keyframe: assembly.meta.is_keyframe(),
                    recovered_by_fec: false,
                    data: Bytes::from(full),
                    flags: assembly.meta.flags,
                    protocol_v2: assembly.meta.protocol_v2,
                    cap_delta_10us: assembly.meta.cap_delta_10us,
                    enc_delta_10us: assembly.meta.enc_delta_10us,
                    send_ts_ms_low: assembly.meta.send_ts_ms_low,
                    session_clock_us: assembly.meta.session_clock_us,
                    fec_span_ms,
                },
                0,
            ));
        }

        // FEC recovery path: mathematically reconstruct missing data shards in 0 RTT.
        let missing_data = (k - assembly.data.len()) as u32;
        let original_iter = assembly.data.iter().map(|(&i, b)| (i, b.as_ref()));
        let recovery_iter = assembly.parity.iter().map(|(&i, b)| (i, b.as_ref()));
        let restored = reed_solomon_simd::decode(k, m, original_iter, recovery_iter).ok()?;

        let mut full = Vec::with_capacity(total_cap);
        for i in 0..k {
            if let Some(orig) = assembly.data.get(&i) {
                full.extend_from_slice(orig);
            } else if let Some(rec) = restored.get(&i) {
                full.extend_from_slice(rec);
            } else {
                return None;
            }
        }
        full.truncate(frame_len);
        Some((
            ReconstructedFrame {
                frame_id: assembly.meta.frame_id,
                codec: assembly.meta.codec,
                display_index: assembly.meta.display_index,
                rtp_ts_90k: assembly.meta.rtp_ts_90k,
                keyframe: assembly.meta.is_keyframe(),
                recovered_by_fec: true,
                data: Bytes::from(full),
                flags: assembly.meta.flags,
                protocol_v2: assembly.meta.protocol_v2,
                cap_delta_10us: assembly.meta.cap_delta_10us,
                enc_delta_10us: assembly.meta.enc_delta_10us,
                send_ts_ms_low: assembly.meta.send_ts_ms_low,
                session_clock_us: assembly.meta.session_clock_us,
                fec_span_ms,
            },
            missing_data,
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn recovers_30_percent_packet_loss_in_zero_rtt() {
        let original: Vec<u8> = (0..18_503).map(|i| ((i * 37 + 13) % 251) as u8).collect();
        let meta = FrameMeta {
            codec: 2,
            display_index: 0,
            frame_id: 42,
            rtp_ts_90k: 90_000,
            keyframe: true,
            new_frame: true,
        };
        // 30% parity over ~17 data shards -> ~6 parity shards
        let shards = encode_frame(&original, meta, 0.30).unwrap();
        assert!(shards.iter().all(|s| s.len() <= 1200), "must fit under 1200B MTU");

        let mut dec = FecDecoder::new();
        let now = Instant::now();
        // Drop first 5 data shards completely!
        let mut recovered = None;
        for (i, shard) in shards.into_iter().enumerate() {
            if i < 5 {
                continue;
            }
            let out = dec.push_datagram(shard, now);
            if let Some(frame) = out.completed.into_iter().next() {
                assert!(frame.recovered_by_fec);
                assert_eq!(out.fec_recovered_shards, 5);
                recovered = Some(frame);
                break;
            }
        }
        let frame = recovered.expect("FEC must reconstruct frame despite 5 lost shards");
        assert_eq!(frame.data.as_ref(), original.as_slice());
        assert!(frame.keyframe);
    }

    #[test]
    fn clean_lan_zero_parity_fast_path() {
        let original = vec![0xABu8; 4097];
        let meta = FrameMeta {
            codec: 1,
            display_index: 0,
            frame_id: 1,
            rtp_ts_90k: 1500,
            keyframe: false,
            new_frame: true,
        };
        let shards = encode_frame(&original, meta, 0.0).unwrap();
        let mut dec = FecDecoder::new();
        let now = Instant::now();
        let mut got = None;
        for s in shards {
            let out = dec.push_datagram(s, now);
            if let Some(f) = out.completed.into_iter().next() {
                assert!(!f.recovered_by_fec);
                got = Some(f);
            }
        }
        assert_eq!(got.unwrap().data.as_ref(), original.as_slice());
    }

    #[test]
    fn red_team_out_of_order_pframe_never_murders_inflight_keyframe() {
        let kf_data: Vec<u8> = (0..96_000).map(|i| ((i * 29 + 7) % 251) as u8).collect();
        let p2_data = vec![0x22u8; 1_800];
        let p3_data = vec![0x33u8; 1_600];
        let p4_data = vec![0x44u8; 1_400];

        let kf_shards = encode_frame(
            &kf_data,
            FrameMeta {
                codec: 1,
                display_index: 0,
                frame_id: 1,
                rtp_ts_90k: 3000,
                keyframe: true,
                new_frame: true,
            },
            0.20,
        )
        .unwrap();
        let p2_shards = encode_frame(
            &p2_data,
            FrameMeta {
                codec: 1,
                display_index: 0,
                frame_id: 2,
                rtp_ts_90k: 4500,
                keyframe: false,
                new_frame: true,
            },
            0.10,
        )
        .unwrap();
        let p3_shards = encode_frame(
            &p3_data,
            FrameMeta {
                codec: 1,
                display_index: 0,
                frame_id: 3,
                rtp_ts_90k: 6000,
                keyframe: false,
                new_frame: true,
            },
            0.10,
        )
        .unwrap();
        let p4_shards = encode_frame(
            &p4_data,
            FrameMeta {
                codec: 1,
                display_index: 0,
                frame_id: 4,
                rtp_ts_90k: 7500,
                keyframe: false,
                new_frame: true,
            },
            0.10,
        )
        .unwrap();

        let (k, _, _) = plan_shards(kf_data.len(), 0.20);
        let mut dec = FecDecoder::new();
        let t0 = Instant::now();

        // Deliver K-1 shards of IDR #1 (just 1 shard short of completion!)
        for s in &kf_shards[..k - 1] {
            let out = dec.push_datagram(s.clone(), t0);
            assert!(out.completed.is_empty());
        }

        // Now blast ALL shards of tiny P-frames #2, #3, #4 FIRST (Wi-Fi / 5G reordering!)
        let t1 = t0 + Duration::from_millis(8);
        for s in p2_shards.iter().chain(p3_shards.iter()).chain(p4_shards.iter()) {
            let out = dec.push_datagram(s.clone(), t1);
            assert_eq!(out.dropped_frames, 0, "P-frames MUST NOT evict pending IDR keyframe!");
            assert!(!out.need_idr, "Must not trigger false IDR storm while keyframe is arriving!");
            assert!(out.completed.is_empty(), "Must not deliver undecodable P-frames before pending IDR!");
        }

        // Finally deliver one parity shard of IDR #1 15ms later -> recovers IDR #1 + flushes P2,P3,P4 in order!
        let t2 = t0 + Duration::from_millis(15);
        let out = dec.push_datagram(kf_shards[k].clone(), t2);
        let ids: Vec<u32> = out.completed.iter().map(|f| f.frame_id).collect();
        assert_eq!(ids, vec![1, 2, 3, 4], "Must deliver [KF#1, P#2, P#3, P#4] in strict order!");
        assert!(out.completed[0].keyframe);
        assert_eq!(out.completed[0].data.as_ref(), kf_data.as_slice());
        assert_eq!(out.completed[1].data.as_ref(), p2_data.as_slice());
        assert_eq!(out.completed[2].data.as_ref(), p3_data.as_slice());
        assert_eq!(out.completed[3].data.as_ref(), p4_data.as_slice());
    }

    #[test]
    fn red_team_expired_keyframe_discards_orphan_deferred_pframes_and_requests_idr() {
        let kf_data = vec![0xAAu8; 20_000];
        let p2_data = vec![0xBBu8; 1_200];
        let kf_shards = encode_frame(
            &kf_data,
            FrameMeta { codec: 1, display_index: 0, frame_id: 1, rtp_ts_90k: 1000, keyframe: true, new_frame: true },
            0.20,
        ).unwrap();
        let p2_shards = encode_frame(
            &p2_data,
            FrameMeta { codec: 1, display_index: 0, frame_id: 2, rtp_ts_90k: 2500, keyframe: false, new_frame: true },
            0.0,
        ).unwrap();

        let mut dec = FecDecoder::new();
        let t0 = Instant::now();
        // Feed only 2 shards of KF#1 (unrecoverable)
        dec.push_datagram(kf_shards[0].clone(), t0);
        dec.push_datagram(kf_shards[1].clone(), t0);
        // Feed complete P#2
        for s in p2_shards {
            let out = dec.push_datagram(s, t0 + Duration::from_millis(5));
            assert!(out.completed.is_empty());
        }
        // Expire past KEYFRAME_EXPIRE -> must drop KF#1, request IDR, and NOT emit orphan P#2!
        let exp = dec.expire(t0 + Duration::from_millis(550));
        assert_eq!(exp.dropped_frames, 1);
        assert!(exp.need_idr);
        assert!(exp.completed.is_empty(), "Orphan P-frames depending on expired KF must be discarded!");
    }

    #[test]
    fn red_team_newer_keyframe_immediately_supersedes_stalled_older_keyframe() {
        let kf1_shards = encode_frame(
            &vec![0x11u8; 24_000],
            FrameMeta { codec: 1, display_index: 0, frame_id: 1, rtp_ts_90k: 1000, keyframe: true, new_frame: true },
            0.20,
        ).unwrap();
        let kf5_data = vec![0x55u8; 4_000];
        let kf5_shards = encode_frame(
            &kf5_data,
            FrameMeta { codec: 1, display_index: 0, frame_id: 5, rtp_ts_90k: 9000, keyframe: true, new_frame: true },
            0.20,
        ).unwrap();

        let mut dec = FecDecoder::new();
        let t0 = Instant::now();
        dec.push_datagram(kf1_shards[0].clone(), t0);

        let mut delivered = Vec::new();
        for s in kf5_shards {
            let out = dec.push_datagram(s, t0 + Duration::from_millis(10));
            delivered.extend(out.completed);
        }
        assert_eq!(delivered.len(), 1);
        assert_eq!(delivered[0].frame_id, 5);
        assert!(delivered[0].keyframe);
        assert_eq!(delivered[0].data.as_ref(), kf5_data.as_slice());
    }

    #[test]
    fn red_team_short_pframe_reorder_within_grace_causes_zero_idr_storm() {
        let p10 = vec![0x10u8; 2_500];
        let p11 = vec![0x11u8; 900];
        let p10_shards = encode_frame(
            &p10,
            FrameMeta { codec: 1, display_index: 0, frame_id: 10, rtp_ts_90k: 10_000, keyframe: false, new_frame: true },
            0.0,
        ).unwrap();
        let p11_shards = encode_frame(
            &p11,
            FrameMeta { codec: 1, display_index: 0, frame_id: 11, rtp_ts_90k: 11_500, keyframe: false, new_frame: true },
            0.0,
        ).unwrap();

        let mut dec = FecDecoder::new();
        let t0 = Instant::now();
        // Shard 0 of P10 arrives
        dec.push_datagram(p10_shards[0].clone(), t0);
        // All of P11 arrives 5ms later (within REORDER_GRACE)
        for s in p11_shards {
            let out = dec.push_datagram(s, t0 + Duration::from_millis(5));
            assert!(!out.need_idr);
            assert_eq!(out.dropped_frames, 0);
        }
        // Remaining shards of P10 arrive 8ms later
        let mut all_ids = Vec::new();
        for s in &p10_shards[1..] {
            let out = dec.push_datagram(s.clone(), t0 + Duration::from_millis(8));
            assert!(!out.need_idr);
            all_ids.extend(out.completed.iter().map(|f| f.frame_id));
        }
        assert_eq!(all_ids, vec![10, 11]);
    }

    #[test]
    fn red_team_lost_pframe_blocks_garbled_dependent_pframes_until_next_idr() {
        let kf1 = vec![0x01u8; 4_000];
        let p2 = vec![0x02u8; 3_000];
        let p3 = vec![0x03u8; 900];
        let p4 = vec![0x04u8; 900];
        let kf5 = vec![0x05u8; 4_000];
        let s_kf1 = encode_frame(&kf1, FrameMeta { codec: 1, display_index: 0, frame_id: 1, rtp_ts_90k: 1000, keyframe: true, new_frame: true }, 0.0).unwrap();
        let s_p2 = encode_frame(&p2, FrameMeta { codec: 1, display_index: 0, frame_id: 2, rtp_ts_90k: 2500, keyframe: false, new_frame: true }, 0.0).unwrap();
        let s_p3 = encode_frame(&p3, FrameMeta { codec: 1, display_index: 0, frame_id: 3, rtp_ts_90k: 4000, keyframe: false, new_frame: true }, 0.0).unwrap();
        let s_p4 = encode_frame(&p4, FrameMeta { codec: 1, display_index: 0, frame_id: 4, rtp_ts_90k: 5500, keyframe: false, new_frame: true }, 0.0).unwrap();
        let s_kf5 = encode_frame(&kf5, FrameMeta { codec: 1, display_index: 0, frame_id: 5, rtp_ts_90k: 7000, keyframe: true, new_frame: true }, 0.0).unwrap();

        let mut dec = FecDecoder::new();
        let t0 = Instant::now();
        // KF#1 arrives completely
        let mut emitted = Vec::new();
        for s in s_kf1 {
            emitted.extend(dec.push_datagram(s, t0).completed.into_iter().map(|f| f.frame_id));
        }
        assert_eq!(emitted, vec![1]);

        // P#2 loses its remaining shards (only shard 0 arrives)
        dec.push_datagram(s_p2[0].clone(), t0 + Duration::from_millis(2));

        // P#3 arrives completely AFTER REORDER_GRACE -> P#2 is evicted, chain breaks, P#3 MUST NOT be emitted!
        let mut need_idr = false;
        for s in s_p3 {
            let out = dec.push_datagram(s, t0 + Duration::from_millis(20));
            assert!(out.completed.is_empty(), "Corrupted dependent P#3 must be suppressed!");
            need_idr |= out.need_idr;
        }
        assert!(need_idr);

        // P#4 also arrives -> must still be suppressed while broken_chain is active!
        for s in s_p4 {
            let out = dec.push_datagram(s, t0 + Duration::from_millis(25));
            assert!(out.completed.is_empty(), "Corrupted dependent P#4 must be suppressed!");
            assert!(out.need_idr);
        }

        // Next IDR KF#5 arrives -> immediately clears broken_chain and emits cleanly!
        let mut recovered = Vec::new();
        for s in s_kf5 {
            recovered.extend(dec.push_datagram(s, t0 + Duration::from_millis(35)).completed);
        }
        assert_eq!(recovered.len(), 1);
        assert_eq!(recovered[0].frame_id, 5);
        assert!(recovered[0].keyframe);
    }

    #[test]
    fn red_team_total_pframe_loss_gap_detected_and_suppressed_after_reorder_grace() {
        let kf1 = vec![0x01u8; 2_000];
        let p3 = vec![0x03u8; 900]; // Frame #2 completely lost in flight!
        let s_kf1 = encode_frame(&kf1, FrameMeta { codec: 1, display_index: 0, frame_id: 1, rtp_ts_90k: 1000, keyframe: true, new_frame: true }, 0.0).unwrap();
        let s_p3 = encode_frame(&p3, FrameMeta { codec: 1, display_index: 0, frame_id: 3, rtp_ts_90k: 4000, keyframe: false, new_frame: true }, 0.0).unwrap();

        let mut dec = FecDecoder::new();
        let t0 = Instant::now();
        for s in s_kf1 {
            dec.push_datagram(s, t0);
        }
        // P#3 arrives while P#2 never arrived -> held in deferred_p_frames, not emitted yet!
        for s in s_p3 {
            let out = dec.push_datagram(s, t0 + Duration::from_millis(5));
            assert!(out.completed.is_empty());
        }
        // Expire past REORDER_GRACE -> detects gap, drops deferred P#3, requests IDR!
        let exp = dec.expire(t0 + Duration::from_millis(25));
        assert!(exp.completed.is_empty());
        assert!(exp.need_idr);
        assert!(exp.dropped_frames >= 1);
    }

    #[test]
    fn red_team_rtt_adaptive_reorder_grace_absorbs_wan_jitter_without_idr_storm() {
        let kf1 = vec![0x01u8; 2_000];
        let p2 = vec![0x02u8; 2_500];
        let p3 = vec![0x03u8; 900];
        let s_kf1 = encode_frame(&kf1, FrameMeta { codec: 1, display_index: 0, frame_id: 1, rtp_ts_90k: 1000, keyframe: true, new_frame: true }, 0.0).unwrap();
        let s_p2 = encode_frame(&p2, FrameMeta { codec: 1, display_index: 0, frame_id: 2, rtp_ts_90k: 2500, keyframe: false, new_frame: true }, 0.0).unwrap();
        let s_p3 = encode_frame(&p3, FrameMeta { codec: 1, display_index: 0, frame_id: 3, rtp_ts_90k: 4000, keyframe: false, new_frame: true }, 0.0).unwrap();

        let mut dec = FecDecoder::new();
        // Simulate cross-network P2P/5G with 100ms RTT -> reorder_grace adapts to 25ms
        dec.set_rtt_ms(100.0);
        let t0 = Instant::now();
        for s in s_kf1 {
            dec.push_datagram(s, t0);
        }
        // First shard of P#2 arrives at t0+2ms, P#3 completes early at t0+20ms (18ms WAN jitter > old 12ms grace!)
        dec.push_datagram(s_p2[0].clone(), t0 + Duration::from_millis(2));
        for s in s_p3 {
            let out = dec.push_datagram(s, t0 + Duration::from_millis(20));
            assert!(!out.need_idr, "18ms WAN jitter at 100ms RTT must NOT break reference chain");
            assert_eq!(out.dropped_frames, 0);
        }
        // Remaining shards of P#2 arrive at t0+23ms -> both P#2 and deferred P#3 flush in strict order!
        let mut emitted = Vec::new();
        for s in s_p2.into_iter().skip(1) {
            let out = dec.push_datagram(s, t0 + Duration::from_millis(23));
            assert!(!out.need_idr);
            emitted.extend(out.completed.into_iter().map(|f| f.frame_id));
        }
        assert_eq!(emitted, vec![2, 3]);
    }

    #[test]
    fn phase2_r9_time_budget_nack_gate_rescues_low_rtt_pframe_and_suppresses_high_rtt_pframe() {
        let kf = vec![0x11u8; 16_000];
        let p2 = vec![0x22u8; 8_000];
        let s_kf = encode_frame(&kf, FrameMeta { codec: 1, display_index: 0, frame_id: 1, rtp_ts_90k: 1000, keyframe: true, new_frame: true }, 0.15).unwrap();
        let s_p2 = encode_frame(&p2, FrameMeta { codec: 1, display_index: 0, frame_id: 2, rtp_ts_90k: 2500, keyframe: false, new_frame: true }, 0.0).unwrap();
        assert!(s_p2.len() >= 8);

        // Case A: Low RTT (25ms < 40ms) -> dropping shard #2 of P#2 MUST emit a 14B 0x24 NACK and rescue cleanly!
        let mut dec_low = FecDecoder::new();
        dec_low.set_rtt_ms(25.0);
        let t0 = Instant::now();
        for s in &s_kf {
            dec_low.push_datagram(s.clone(), t0);
        }
        let mut nacks = Vec::new();
        for (i, s) in s_p2.iter().enumerate() {
            if i == 2 {
                continue; // simulate dropped shard
            }
            let out = dec_low.push_datagram(s.clone(), t0 + Duration::from_millis(3));
            nacks.extend(out.nack_requests);
        }
        assert_eq!(nacks.len(), 1, "low-RTT (25ms) P-frame missing 1 shard must emit 0x24 NACK");
        assert_eq!(nacks[0].frame_id, 2);
        assert_eq!(nacks[0].missing_indices(), vec![2]);
        // Retransmitted shard arrives 1 RTT (25ms) later -> completes P#2 with zero IDR storm!
        let rescue = dec_low.push_datagram(s_p2[2].clone(), t0 + Duration::from_millis(28));
        assert!(!rescue.need_idr);
        assert_eq!(rescue.completed.len(), 1);
        assert_eq!(rescue.completed[0].data.as_ref(), p2.as_slice());

        // Case B: High RTT (60ms >= 40ms) -> R9 gate MUST suppress P-frame NACK, but ALLOW IDR Keyframe NACK!
        let mut dec_high = FecDecoder::new();
        dec_high.set_rtt_ms(150.0);
        let mut kf_nacks = Vec::new();
        // Drop more shards than parity on IDR keyframe (skip first 4 data shards when parity = 3)
        for (i, s) in s_kf.iter().enumerate() {
            if i < 4 {
                continue;
            }
            let out = dec_high.push_datagram(s.clone(), t0 + Duration::from_millis(5));
            kf_nacks.extend(out.nack_requests);
        }
        assert_eq!(kf_nacks.len(), 1, "high-RTT IDR keyframe MUST still emit NACK within 2.5xRTT budget");
        assert!(kf_nacks[0].is_keyframe());
        // Deliver missing IDR shards 150ms later -> IDR rescued cleanly!
        let mut kf_done = false;
        for idx in kf_nacks[0].missing_indices() {
            let out = dec_high.push_datagram(s_kf[idx as usize].clone(), t0 + Duration::from_millis(160));
            if !out.completed.is_empty() {
                kf_done = true;
            }
        }
        assert!(kf_done, "IDR keyframe must survive 150ms RTT via NACK rescue");

        // Now send P#2 with missing shard at 150ms RTT -> P-frame NACK MUST be strictly suppressed!
        let mut p_nacks = Vec::new();
        for (i, s) in s_p2.iter().enumerate() {
            if i == 2 {
                continue;
            }
            let out = dec_high.push_datagram(s.clone(), t0 + Duration::from_millis(180));
            p_nacks.extend(out.nack_requests);
        }
        let exp = dec_high.expire(t0 + Duration::from_millis(195));
        p_nacks.extend(exp.nack_requests);
        assert!(p_nacks.is_empty(), "R9 gate must strictly suppress P-frame NACK when RTT >= 40ms");
    }

    #[test]
    fn phase2_df_pmtu_1410_reduces_shard_count_and_roundtrips() {
        let frame = vec![0x5Au8; 60_000];
        let meta = FrameMeta {
            codec: 1,
            display_index: 0,
            frame_id: 99,
            rtp_ts_90k: 9000,
            keyframe: true,
            new_frame: true,
        };
        let s_default = encode_frame_v2_with_mtu(&frame, meta, FrameTelemetryV2 { protocol_v2: true, ..Default::default() }, 0.0, MAX_SHARD_PAYLOAD).unwrap();
        let s_lan_1410 = encode_frame_v2_with_mtu(&frame, meta, FrameTelemetryV2 { protocol_v2: true, ..Default::default() }, 0.0, LAN_PMTU_SHARD_PAYLOAD).unwrap();
        assert!(
            s_lan_1410.len() * 100 <= s_default.len() * 82,
            "1410B PMTU should cut shard count by ~20% (default={}, lan_1410={})",
            s_default.len(),
            s_lan_1410.len()
        );
        let mut dec = FecDecoder::new();
        let now = Instant::now();
        let mut out_frame = None;
        for s in s_lan_1410 {
            let out = dec.push_datagram(s, now);
            if let Some(f) = out.completed.into_iter().next() {
                out_frame = Some(f);
            }
        }
        assert_eq!(out_frame.unwrap().data.as_ref(), frame.as_slice());
    }

    #[test]
    fn qlk049_pending_frames_bounded_and_evicts_oldest_non_keyframe() {
        let mut dec = FecDecoder::new();
        let now = Instant::now();
        // Insert an in-flight incomplete keyframe at frame_id=1.
        let kf_shards = encode_frame(
            &vec![0xAAu8; 4000],
            FrameMeta {
                codec: 1,
                display_index: 0,
                frame_id: 1,
                rtp_ts_90k: 1000,
                keyframe: true,
                new_frame: true,
            },
            0.2,
        )
        .unwrap();
        let _ = dec.push_datagram(kf_shards[0].clone(), now);

        // Flood 1000 distinct incomplete P-frame IDs; pending must stay <= MAX_PENDING_FRAMES and keep KF #1.
        let mut total_dropped = 0u32;
        for fid in 2..=1001u32 {
            let pf = encode_frame(
                &vec![0xBBu8; 3000],
                FrameMeta {
                    codec: 1,
                    display_index: 0,
                    frame_id: fid,
                    rtp_ts_90k: fid * 1500,
                    keyframe: false,
                    new_frame: true,
                },
                0.0,
            )
            .unwrap();
            let out = dec.push_datagram(pf[0].clone(), now);
            total_dropped += out.dropped_frames;
        }
        assert!(
            dec.pending.len() <= MAX_PENDING_FRAMES,
            "pending map exceeded MAX_PENDING_FRAMES: {}",
            dec.pending.len()
        );
        assert!(
            dec.pending.contains_key(&1),
            "oldest in-flight keyframe must not be evicted by non-keyframe flood"
        );
        assert!(total_dropped >= 1000 - MAX_PENDING_FRAMES as u32);
    }

    #[test]
    fn qlk049_rejects_inconsistent_frame_byte_len() {
        let mut dec = FecDecoder::new();
        let now = Instant::now();
        let payload = vec![0x11u8; 1000];
        let bad_cases = [
            // frame_byte_len == 0
            (2u16, 0u32),
            // frame_byte_len <= (k - 1) * shard_len (1000 <= 1000)
            (2u16, 1000u32),
            // frame_byte_len > k * shard_len (2001 > 2000)
            (2u16, 2001u32),
        ];
        for (idx, (k, bad_len)) in bad_cases.into_iter().enumerate() {
            let hdr = VideoShardHeader {
                codec: 1,
                flags: FLAG_NEW_FRAME,
                display_index: 0,
                frame_id: 500 + idx as u32,
                rtp_ts_90k: 1000,
                shard_index: 0,
                data_shards: k,
                parity_shards: 0,
                frame_byte_len: bad_len,
                protocol_v2: true,
                cap_delta_10us: 0,
                enc_delta_10us: 0,
                send_ts_ms_low: 0,
                session_clock_us: 0,
            };
            let _ = dec.push_datagram(hdr.encode_auto(&payload), now);
        }
        assert!(
            dec.pending.is_empty(),
            "all malformed frame_byte_len shards must be rejected before entering pending"
        );
    }

    #[test]
    fn dec8_congested_keyframe_fec_never_collapses_to_4pct_and_wan_expire_scales() {
        // Regression (Dec 8 P0): k=49 keyframe under congestion & low reported loss must NOT drop to m=2 (4%)
        let (k, m, _) = plan_shards_adaptive(49 * 1128, 0.8, true, true, 0.14, 1128);
        assert_eq!(k, 49);
        assert!(
            m >= 5,
            "congested k=49 keyframe must retain viable parity floor (>=10%), got m={m}"
        );
        // Regression (Dec 8 P0): WAN high-RTT keyframe expire limit must exceed old 520ms hard cap
        let mut dec = FecDecoder::new();
        dec.rtt_ms = 450.0;
        dec.jitter_ms = 80.0;
        assert!(
            dec.keyframe_expire_limit() >= Duration::from_millis(1000),
            "high-RTT WAN keyframe expire must scale past 520ms, got {:?}",
            dec.keyframe_expire_limit()
        );
    }

    #[test]
    fn reordered_late_data_shard_offsets_false_fec_loss_credit() {
        let mut dec = FecDecoder::new();
        let t0 = Instant::now();
        let payload = vec![0x5Au8; 2000]; // k=2, m=1
        let meta = FrameMeta {
            codec: 2,
            display_index: 0,
            frame_id: 1,
            rtp_ts_90k: 90_000,
            keyframe: true,
            new_frame: true,
        };
        let shards = encode_frame_v2(&payload, meta, FrameTelemetryV2::default(), 0.25).unwrap();
        assert!(shards.len() >= 3);
        // Arrive in 5G reordered order: data[0], parity[0], then 2ms later data[1] (ZERO packet loss!)
        let o0 = dec.push_datagram(shards[0].clone(), t0);
        assert!(o0.completed.is_empty());
        let o1 = dec.push_datagram(shards[2].clone(), t0 + Duration::from_millis(1));
        assert_eq!(o1.completed.len(), 1);
        assert_eq!(o1.fec_recovered_shards, 1);
        let o2 = dec.push_datagram(shards[1].clone(), t0 + Duration::from_millis(3));
        assert_eq!(o2.reordered_late_shards, 1, "late data shard within 250ms must cancel false FEC loss");
        // Duplicate of same late shard must NOT double-credit
        let o3 = dec.push_datagram(shards[1].clone(), t0 + Duration::from_millis(4));
        assert_eq!(o3.reordered_late_shards, 0);
    }

    #[test]
    fn pframe_effective_grace_never_panics_when_reorder_grace_exceeds_60ms() {
        // Regression (Dec 9 PC-to-PC crash): jitter >= 31ms pushes reorder_grace > 60ms (e.g. 64-74ms)
        // while rtt_ms < 40ms. Sending a P-frame NACK previously panicked inside f64::clamp(min=70, max=60).
        let mut dec = FecDecoder::new();
        dec.set_network_conditions(12.0, 40.0);
        assert!(dec.reorder_grace.as_millis() > 60);

        let t0 = Instant::now();
        let payload = vec![0xA5u8; 10 * 1000]; // multi-shard P-frame
        let meta = FrameMeta {
            codec: 2,
            display_index: 0,
            frame_id: 2296,
            rtp_ts_90k: 90_000,
            keyframe: false,
            new_frame: true,
        };
        let shards = encode_frame_v2(&payload, meta, FrameTelemetryV2::default(), 0.10).unwrap();
        // Drop two mid shards so holes > parity triggers a P-frame NACK
        for (i, sh) in shards.iter().enumerate() {
            if i == 5 || i == 6 {
                continue;
            }
            let _ = dec.push_datagram(sh.clone(), t0 + Duration::from_micros((i as u64) * 20));
        }
        // Trigger expire/grace checks with active NACK and reorder_grace > 60ms: must NOT panic!
        let _ = dec.expire(t0 + Duration::from_millis(20));
        let _ = dec.expire(t0 + Duration::from_millis(90));
        // Also verify P-frame burst floor for k>=10 under 2% loss gets m>=2
        let (k, m, _) = plan_shards_adaptive(12 * 1050, 2.0, false, false, 0.08, 1128);
        assert!(k >= 10 && m >= 2, "expected m>=2 for k={k} at 2% loss, got m={m}");
    }
}
