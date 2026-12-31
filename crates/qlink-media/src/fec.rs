//! Adaptive Reed-Solomon FEC framing over QUIC Unreliable Datagrams.
//!
//! Splits each compressed video frame into `K` equal-sized even-byte data shards
//! (<= 1140 bytes each, keeping total datagram <= 1162 bytes < 1200-byte QUIC MTU)
//! and generates `M` parity shards using SIMD-accelerated Reed-Solomon (`reed-solomon-simd`).
//!
//! Receiving ANY `K` shards out of `K + M` reconstructs the full frame in 0 RTT!

use bytes::Bytes;
pub use qlink_proto::media::{is_ltr_disabled, is_rlnc_disabled};
use qlink_proto::media::{
    rlnc_shard_slice_len, NackShardsDatagram, RlncFrameBoundary, RlncRepairHeader,
    RlncSourceHeader, VideoShardHeader, FLAG_INTRA_REFRESH, FLAG_KEYFRAME, FLAG_LTR_RECOVERY,
    FLAG_NEW_FRAME, FLAG_RLNC_END_OF_FRAME, FLAG_RLNC_REPAIR, MAX_RLNC_BOUNDARIES,
    MAX_RLNC_REPAIR_HEADER_LEN, MAX_RLNC_SHARDS, MAX_RLNC_WINDOW, MAX_RLNC_WINDOW_SPAN_MS,
    MEDIA_VIDEO_RLNC_V1,
};
use std::collections::{BTreeMap, BTreeSet, VecDeque};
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
const REORDER_GRACE: Duration = Duration::from_millis(24);
/// Max deferred P-frames held behind an in-flight older P-frame on low-RTT/high-FPS links
/// (14 frames = ~116ms @ 120fps); tightened to 6 frames on high-RTT (>=75ms) 5G links to cap jitter.
const MAX_DEFERRED_P_FRAMES: usize = 14;
const MAX_DEFERRED_P_FRAMES_HIGH_RTT: usize = 6;
/// Maximum number of completed newer P-frames preserved behind an in-flight recovering keyframe
/// (covers a full 150-200ms WAN/5G NACK RTT at 60fps without evicting `KF + 1` and breaking the GOP).
const MAX_DEFERRED_BEHIND_KEYFRAME: usize = 20;
/// RTT threshold above which P-frame NACK is suppressed (only IDR keyframe NACK allowed).
/// Capped at 75ms: on high-RTT 5G/cross-carrier links (>=75ms), waiting 1.45*RTT+15ms for a P-frame
/// NACK adds 130-190ms tail stalls; rely on 0-RTT RS-FEC recovery instead.
pub const PFRAME_NACK_MAX_RTT_MS: f64 = 75.0;
/// Maximum RTT (ms) for dedicated keyframe / recovery IDR selective shard NACK retransmission.
/// Retransmitting 1-2 missing IDR shards up to 350ms RTT is far cheaper and faster than waiting
/// 500-1000ms to encode and transmit a brand new full IDR keyframe.
pub const KEYFRAME_NACK_MAX_RTT_MS: f64 = 350.0;
/// Maximum parity ratio for normal P-frames (bounded to preserve wire byte budget).
pub const MAX_NORMAL_PARITY_RATIO: f32 = 0.50;
/// Maximum parity ratio for emergency recovery / IDR keyframes (breaks 30%-loss 22% IDR failure cliff).
pub const MAX_RECOVERY_PARITY_RATIO: f32 = 0.75;
/// Default number of consecutive clean intra-refresh frames required to sweep light damage.
const DEFAULT_INTRA_REFRESH_CYCLE_FRAMES: u32 = 12;
/// Bounded wall-clock deadline before an unfinished progressive intra-refresh falls back to IDR.
const DEFAULT_INTRA_REFRESH_TIMEOUT: Duration = Duration::from_millis(650);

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

/// Computes `(data_shards, parity_shards, shard_len)` for a frame using default `MAX_SHARD_PAYLOAD`.
pub fn plan_shards(frame_len: usize, parity_ratio: f32) -> (usize, usize, usize) {
    plan_shards_with_mtu(frame_len, parity_ratio, MAX_SHARD_PAYLOAD)
}

/// Computes `(data_shards, parity_shards, shard_len)` for a frame with an explicit negotiated shard payload ceiling.
/// Normal frames stay capped at `MAX_NORMAL_PARITY_RATIO` (`0.50`).
pub fn plan_shards_with_mtu(
    frame_len: usize,
    parity_ratio: f32,
    max_shard_payload: usize,
) -> (usize, usize, usize) {
    plan_shards_with_cap(frame_len, parity_ratio, max_shard_payload, MAX_NORMAL_PARITY_RATIO)
}

/// Computes `(data_shards, parity_shards, shard_len)` with an explicit upper parity cap
/// (up to `MAX_RECOVERY_PARITY_RATIO` = `0.75` for recovery/keyframe IDRs).
pub fn plan_shards_with_cap(
    frame_len: usize,
    parity_ratio: f32,
    max_shard_payload: usize,
    max_parity_ratio: f32,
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
    let cap = if max_parity_ratio.is_finite() {
        max_parity_ratio.clamp(0.0, MAX_RECOVERY_PARITY_RATIO)
    } else {
        MAX_NORMAL_PARITY_RATIO
    };
    let ratio = if parity_ratio.is_finite() {
        parity_ratio.clamp(0.0, cap)
    } else {
        0.0
    };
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
    let is_recovery = meta.keyframe || (v2.extra_flags & FLAG_LTR_RECOVERY) != 0;
    let max_ratio = if is_recovery {
        MAX_RECOVERY_PARITY_RATIO
    } else {
        MAX_NORMAL_PARITY_RATIO
    };
    let (k, m, shard_len) = plan_shards_with_cap(frame.len(), parity_ratio, max_shard_payload, max_ratio);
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
    pub dependency_drops: u32,
    pub fec_recovered_shards: u32,
    /// Data shards that were reconstructed by parity AND still never arrived after the
    /// UDP reorder verification window (distinguishes genuine packet loss from benign reordering!).
    pub confirmed_lost_shards: u32,
    pub need_idr: bool,
    /// True when a progressive `FLAG_INTRA_REFRESH` recovery cycle completed cleanly without an IDR.
    pub intra_refresh_converged: bool,
    /// Phase 2.1: Time-budget gated selective shard NACK datagrams (`0x24`, 14 bytes each).
    pub nack_requests: Vec<NackShardsDatagram>,
}

#[derive(Clone, Copy, Debug)]
struct IntraRefreshState {
    deadline: Instant,
    clean_frames_remaining: u32,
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
/// - Phase C (Node C2): Dual-decodes `0x11` RS-FEC and `0x12` cross-frame sliding-window RLNC seamlessly.
pub struct FecDecoder {
    pending: BTreeMap<u32, FrameAssembly>,
    rlnc: SlidingRlncDecoder,
    deferred_p_frames: BTreeMap<u32, (ReconstructedFrame, Instant)>,
    last_completed_frame: Option<u32>,
    /// Strict reference-chain gate: once any reference frame is lost or expired, every subsequent
    /// dependent P-frame is dropped until a complete IDR keyframe resets the reference chain.
    /// Eliminates H.264 macroblock garbling / green corruption ("画面乱码") on all 3 platforms!
    broken_chain: bool,
    /// RTT-adaptive reorder grace window (24ms on LAN, up to 65ms on WAN/5G P2P).
    reorder_grace: Duration,
    /// Live smoothed RTT in milliseconds (0.0 when unknown).
    rtt_ms: f64,
    output_reserve_ms: f64,
    /// Recently parity-reconstructed frames waiting briefly to verify whether missing data
    /// shards were genuinely lost or merely arrived 0.1-15ms out-of-order behind a parity shard.
    verify_missing: BTreeMap<u32, (Instant, Vec<usize>)>,
    /// Node B3：是否启用高 RTT 1-RTT LTR 局部参考帧自愈（默认 `false` 保持既有单测 100% 不变）。
    ltr_enabled: bool,
    /// When `true` (production ViewerSession), LTR recovery ONLY unbreaks the chain on a frame
    /// explicitly stamped with `FLAG_LTR_RECOVERY` (or a true IDR keyframe), preventing unmarked
    /// broken-reference P-frames from freezing hardware decoders at 90Hz when Host lacks NVENC LTR.
    require_explicit_ltr_flag: bool,
    /// Node B3：是否已至少完整收到过一个 IDR 关键帧（未见首个关键帧前严禁抑制 `need_idr`）。
    has_seen_keyframe: bool,
    /// Node B3：已观测到的最大 `frame_id`（使用 `Option<u32>` 避免 `0` 与回绕边界歧义）。
    highest_frame_id_seen: Option<u32>,
    ltr_last_sent_at: Option<Instant>,
    ltr_sent_at: Option<Instant>,
    ltr_min_frame_id: Option<u32>,
    ltr_recovery_until: Option<Instant>,
    /// True when the active stream carries `FLAG_INTRA_REFRESH` slices (e.g. NVENC rolling IR).
    stream_intra_refresh: bool,
    intra_refresh_cycle_frames: u32,
    intra_refresh_timeout: Duration,
    intra_refresh_state: Option<IntraRefreshState>,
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
            rlnc: SlidingRlncDecoder::new(),
            deferred_p_frames: BTreeMap::new(),
            last_completed_frame: None,
            broken_chain: false,
            reorder_grace: REORDER_GRACE,
            rtt_ms: 0.0,
            output_reserve_ms: 0.0,
            verify_missing: BTreeMap::new(),
            ltr_enabled: false,
            require_explicit_ltr_flag: false,
            has_seen_keyframe: false,
            highest_frame_id_seen: None,
            ltr_last_sent_at: None,
            ltr_sent_at: None,
            ltr_min_frame_id: None,
            ltr_recovery_until: None,
            stream_intra_refresh: false,
            intra_refresh_cycle_frames: DEFAULT_INTRA_REFRESH_CYCLE_FRAMES,
            intra_refresh_timeout: DEFAULT_INTRA_REFRESH_TIMEOUT,
            intra_refresh_state: None,
        }
    }

    /// Configures the progressive `FLAG_INTRA_REFRESH` convergence frame count and bounded timeout
    /// before falling back to a full IDR request.
    pub fn set_intra_refresh_cycle(&mut self, cycle_frames: u32, timeout: Duration) {
        self.intra_refresh_cycle_frames = cycle_frames.max(1);
        self.intra_refresh_timeout = timeout.max(Duration::from_millis(50));
    }

    #[inline]
    pub fn is_intra_refresh_recovering(&self) -> bool {
        self.intra_refresh_state.is_some()
    }

    #[inline]
    pub fn is_stream_intra_refresh(&self) -> bool {
        self.stream_intra_refresh
    }

    /// Node B3：配置是否启用高 RTT LTR 参考帧局部失效自愈（运行期仍受 `QLINK_DISABLE_LTR` 实时门控）。
    pub fn set_ltr_enabled(&mut self, enabled: bool) {
        self.ltr_enabled = enabled;
    }

    /// Requires explicit `FLAG_LTR_RECOVERY` on `0x11` LTR recovery frames before resuming P-frame
    /// delivery after a reference break (protects hardware decoders from static/frozen DPB stalls).
    pub fn set_require_explicit_ltr_flag(&mut self, require: bool) {
        self.require_explicit_ltr_flag = require;
    }

    #[inline]
    fn ltr_active(&self) -> bool {
        self.ltr_enabled && !is_ltr_disabled()
    }

    fn clear_ltr_pending(&mut self) {
        self.ltr_sent_at = None;
        self.ltr_min_frame_id = None;
        self.ltr_recovery_until = None;
    }

    #[inline]
    fn is_frame_id_newer(candidate: u32, baseline: u32) -> bool {
        candidate != baseline && candidate.wrapping_sub(baseline) < 0x8000_0000
    }

    /// Updates the reorder grace window and R9 NACK time-budget gate from live QUIC RTT so cross-network
    /// P2P/5G jitter never triggers spurious reference-chain breaks or wasteful high-RTT P-frame NACKs.
    pub fn set_output_reserve_ms(&mut self, ms: f64) {
        self.output_reserve_ms = if ms.is_finite() { ms.clamp(0.0, 40.0) } else { 0.0 };
    }
    pub fn set_rtt_ms(&mut self, rtt_ms: f64) {
        if rtt_ms.is_finite() && rtt_ms >= 0.0 {
            self.rtt_ms = rtt_ms;
            let ms = (rtt_ms * 0.35).clamp(REORDER_GRACE.as_millis() as f64, 65.0) as u64;
            self.reorder_grace = Duration::from_millis(ms);
        }
    }

    fn keyframe_expire_limit_for(&self, data_shards: usize, nack_in_flight: bool) -> Duration {
        let base_ms = if self.rtt_ms > 0.0 {
            (self.rtt_ms * 3.0).clamp(KEYFRAME_EXPIRE.as_millis() as f64, 900.0)
        } else {
            KEYFRAME_EXPIRE.as_millis() as f64
        };
        let pacing_ms = if nack_in_flight && data_shards >= 8 {
            ((data_shards as f64) * 4.0).min(160.0)
        } else {
            0.0
        };
        Duration::from_millis((base_ms + pacing_ms).min(950.0) as u64)
    }

    fn pframe_effective_grace(&self, assembly: &FrameAssembly) -> Duration {
        if assembly.nack_sent_at.is_some() && self.rtt_ms > 0.0 && self.rtt_ms < PFRAME_NACK_MAX_RTT_MS {
            let nack_ms = (self.rtt_ms * 1.45 + 15.0)
                .clamp(self.reorder_grace.as_millis() as f64, 200.0) as u64;
            Duration::from_millis(nack_ms)
        } else {
            self.reorder_grace
        }
    }

    fn pframe_expire_limit(&self, assembly: &FrameAssembly) -> Duration {
        if assembly.nack_sent_at.is_some() && self.rtt_ms > 0.0 {
            let ms = (self.rtt_ms * 2.2).clamp(FRAME_EXPIRE.as_millis() as f64, 280.0) as u64;
            Duration::from_millis(ms)
        } else {
            FRAME_EXPIRE
        }
    }

    /// Strict R9 Time-Budget Gate: builds a 14B `0x24` NACK only when the retransmitted shard can arrive
    /// in time to save the frame.
    fn maybe_build_nack(
        assembly: &mut FrameAssembly,
        now: Instant,
        rtt_ms: f64,
        reorder_grace: Duration,
        output_reserve_ms: f64,
        force_tail_check: bool,
    ) -> Option<NackShardsDatagram> {
        let is_kf = assembly.meta.is_keyframe();
        let is_recovery = is_kf || assembly.meta.is_ltr_recovery();
        let max_rounds = if is_recovery || rtt_ms < 10.0 { 3 } else { 2 };
        if !rtt_ms.is_finite() || rtt_ms <= 0.0 || assembly.nack_rounds >= max_rounds {
            return None;
        }
        let k = usize::from(assembly.meta.data_shards);
        let m = usize::from(assembly.meta.parity_shards);
        let total_received = assembly.data.len() + assembly.parity.len();
        if total_received >= k {
            return None;
        }

        // Cooldown between NACK rounds for the same frame:
        // - Keyframe/recovery frames scale with real RTT (up to 360ms) so Round 2 fires only after
        //   Round 1's retransmission had a full RTT to arrive instead of burning max_rounds early!
        // - Low-RTT P-frames keep the tight 4..35ms LAN/P2P cooldown.
        let cooldown = if is_recovery {
            Duration::from_secs_f64((rtt_ms * 1.15).clamp(8.0, 360.0) / 1000.0)
        } else {
            Duration::from_secs_f64((rtt_ms * 1.1).clamp(4.0, 35.0) / 1000.0)
        };
        if assembly
            .nack_sent_at
            .is_some_and(|t| now.saturating_duration_since(t) < cooldown)
        {
            return None;
        }

        // R9 Time-Budget Gate:
        let age_ms = now.saturating_duration_since(assembly.created_at).as_secs_f64() * 1000.0;
        let predicted_arrival_ms = age_ms + rtt_ms * 1.2;
        if is_recovery {
            if rtt_ms > KEYFRAME_NACK_MAX_RTT_MS {
                return None;
            }
            let pacing_allowance_ms = if k >= 8 {
                ((k as f64) * 4.0).min(160.0)
            } else {
                0.0
            };
            let kf_budget_ms = (rtt_ms * 2.8 + pacing_allowance_ms)
                .max(KEYFRAME_EXPIRE.as_millis() as f64 + pacing_allowance_ms)
                .min(950.0);
            if predicted_arrival_ms >= kf_budget_ms {
                return None;
            }
        } else {
            // Strict R9 gate: NEVER send P-frame NACK when RTT >= PFRAME_NACK_MAX_RTT_MS (75ms)!
            if rtt_ms >= PFRAME_NACK_MAX_RTT_MS {
                return None;
            }
            // Account for OS timer tick granularity + 4G HARQ jitter + 1.2*RTT so 60-135ms
            // 4G/5G/P2P links can actually fire and complete selective P-frame NACK rescue!
            let p_budget_ms = (rtt_ms * 1.85 + 22.0)
                .max(reorder_grace.as_millis() as f64 + 22.0)
                .clamp(45.0, 250.0);
            if output_reserve_ms > 0.0 {
                qlink_proto::exp_flags::record_exp_flag_trigger(
                    qlink_proto::exp_flags::ExpFlag::OutputDeadline,
                );
            }
            if predicted_arrival_ms + output_reserve_ms >= p_budget_ms {
                return None;
            }
        }

        // Decide whether we have concrete evidence of unrecoverable loss beyond FEC parity:
        // Add a small reorder credit so 1-2 packet Wi-Fi/5G UDP micro-reordering never triggers false NACKs.
        // For paced multi-shard recovery keyframes (`k >= 6`), require a genuine tail-silence gap
        // (>=28ms WAN / >=12ms LAN) so normal 5-15ms serialization/pacing intervals under loss never
        // falsely NACK still-in-flight shards!
        let seen_span = assembly.highest_shard_seen + 1;
        let observed_holes = seen_span.saturating_sub(total_received);
        let tail_arrived = assembly.highest_shard_seen + 1 >= k + m;
        let reorder_credit = if rtt_ms >= 30.0 { 2 } else { 1 };
        let holes_exceed_parity = observed_holes > m.saturating_add(reorder_credit);
        let silence_ms = now.saturating_duration_since(assembly.last_shard_at).as_millis() as u64;
        let stall_threshold_ms = if is_recovery && k >= 6 {
            if rtt_ms < 25.0 { 12 } else { 28 }
        } else if rtt_ms < 25.0 {
            4
        } else {
            6
        };
        let tail_stalled = force_tail_check && silence_ms >= stall_threshold_ms;

        if !(tail_arrived || holes_exceed_parity || tail_stalled) {
            return None;
        }

        // Request only genuinely missing data shards:
        // - If tail arrived (or prolonged tail silence >=45ms after partial delivery), scan `0..k`
        //   for the exact deficit (+1/+2 margin on recovery keyframes to survive 20-30% NACK loss).
        // - If triggered mid-frame before tail arrived, ONLY scan `0..k.min(highest_shard_seen)`
        //   so still-paced in-flight shards ahead of `highest_shard_seen` are NEVER falsely NACKed!
        let full_tail_lost = tail_arrived || (tail_stalled && (assembly.highest_shard_seen + 1 >= k || silence_ms >= 45));
        let (scan_end, want) = if full_tail_lost {
            let deficit = k.saturating_sub(total_received);
            let margin = if is_recovery && deficit <= 4 { 2 } else { 1 };
            (k, (deficit + margin).min(48))
        } else {
            let confirmed_excess = observed_holes.saturating_sub(m).max(1);
            (k.min(assembly.highest_shard_seen), (confirmed_excess + 1).clamp(1, 16))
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
        let nack = NackShardsDatagram::from_missing_indices(assembly.meta.frame_id, is_recovery, &missing)?;
        assembly.nack_sent_at = Some(now);
        assembly.nack_rounds = assembly.nack_rounds.saturating_add(1);
        Some(nack)
    }

    /// R9 time-budget gated selective `0x24` NACK builder for incomplete `0x12` RLNC frames
    /// (especially large startup/recovery IDR keyframes whose shards exceed `MAX_RLNC_WINDOW`).
    fn maybe_build_rlnc_nacks(
        meta: &mut RlncFrameMeta,
        pivots: &BTreeMap<u32, PivotRow>,
        now: Instant,
        rtt_ms: f64,
        reorder_grace: Duration,
        output_reserve_ms: f64,
        force_tail_check: bool,
    ) -> Vec<NackShardsDatagram> {
        let is_kf = meta.is_keyframe();
        let max_rounds = if is_kf || rtt_ms < 10.0 { 3 } else { 2 };
        if !rtt_ms.is_finite() || rtt_ms <= 0.0 {
            return Vec::new();
        }
        let k = usize::from(meta.data_shards);
        if k == 0 || meta.received_source_shards.len() >= k {
            return Vec::new();
        }
        let cooldown = if is_kf {
            Duration::from_secs_f64((rtt_ms * 1.15).clamp(8.0, 360.0) / 1000.0)
        } else {
            Duration::from_secs_f64((rtt_ms * 1.1).clamp(4.0, 35.0) / 1000.0)
        };
        let in_cooldown = meta
            .nack_sent_at
            .is_some_and(|t| now.saturating_duration_since(t) < cooldown);
        if !in_cooldown && meta.nack_rounds >= max_rounds {
            return Vec::new();
        }
        let age_ms = now.saturating_duration_since(meta.created_at).as_secs_f64() * 1000.0;
        let predicted_arrival_ms = age_ms + rtt_ms * 1.2;
        if is_kf {
            if rtt_ms > KEYFRAME_NACK_MAX_RTT_MS {
                return Vec::new();
            }
            let kf_budget_ms = (rtt_ms * 2.5).max(KEYFRAME_EXPIRE.as_millis() as f64);
            if predicted_arrival_ms >= kf_budget_ms {
                return Vec::new();
            }
        } else {
            if rtt_ms >= PFRAME_NACK_MAX_RTT_MS {
                return Vec::new();
            }
            let p_budget_ms = (rtt_ms * 1.85 + 22.0)
                .max(reorder_grace.as_millis() as f64 + 22.0)
                .clamp(45.0, 250.0);
            if output_reserve_ms > 0.0 {
                qlink_proto::exp_flags::record_exp_flag_trigger(
                    qlink_proto::exp_flags::ExpFlag::OutputDeadline,
                );
            }
            if predicted_arrival_ms + output_reserve_ms >= p_budget_ms {
                return Vec::new();
            }
        }

        let seen_span = meta.highest_shard_seen + 1;
        let observed_holes = seen_span.saturating_sub(meta.received_source_shards.len());
        let tail_arrived = meta.highest_shard_seen + 1 >= k;
        let reorder_credit: usize = if rtt_ms >= 30.0 { 2 } else { 1 };
        let holes_detected = observed_holes > reorder_credit.saturating_add(1);
        let stall_threshold_ms = if is_kf && k >= 6 {
            if rtt_ms < 25.0 { 12 } else { 28 }
        } else if rtt_ms < 25.0 {
            5
        } else {
            8
        };
        let tail_stalled = force_tail_check
            && now.saturating_duration_since(meta.last_packet_at)
                >= Duration::from_millis(stall_threshold_ms);
        if !(tail_arrived || holes_detected || tail_stalled) {
            return Vec::new();
        }

        let scan_end = if tail_arrived || tail_stalled {
            k
        } else {
            k.min(meta.highest_shard_seen)
        };
        let scan_start = if in_cooldown {
            // Within an active NACK round cooldown, only emit newly exposed tail shards
            // beyond `nack_max_scanned` so late tail loss doesn't wait a full extra RTT.
            if (tail_arrived || tail_stalled) && scan_end > meta.nack_max_scanned {
                meta.nack_max_scanned
            } else {
                return Vec::new();
            }
        } else {
            0
        };
        let mut missing = Vec::with_capacity(64);
        for idx in scan_start..scan_end {
            let sym = meta.base_symbol_seq.wrapping_add(idx as u32);
            if !meta.received_source_shards.contains(&(idx as u16))
                && !pivots.get(&sym).is_some_and(PivotRow::is_unit)
            {
                missing.push(idx as u16);
                if missing.len() >= 144 {
                    break;
                }
            }
        }
        if missing.is_empty() {
            return Vec::new();
        }
        let mut nacks = Vec::with_capacity(3);
        let mut pos = 0usize;
        while pos < missing.len() && nacks.len() < 3 {
            let base = missing[pos];
            let mut end = pos + 1;
            while end < missing.len() && missing[end].saturating_sub(base) < 48 {
                end += 1;
            }
            if let Some(nack) =
                NackShardsDatagram::from_missing_indices(meta.frame_id, is_kf, &missing[pos..end])
            {
                nacks.push(nack);
            }
            pos = end;
        }
        if !nacks.is_empty() {
            meta.nack_max_scanned = meta.nack_max_scanned.max(scan_end);
            if !in_cooldown {
                meta.nack_sent_at = Some(now);
                meta.nack_rounds = meta.nack_rounds.saturating_add(1);
            }
        }
        nacks
    }

    fn oldest_deferred_id(&self) -> Option<u32> {
        self.deferred_p_frames.keys().copied().find(|&id| {
            !self
                .deferred_p_frames
                .keys()
                .any(|&other| Self::is_frame_id_newer(id, other))
        })
    }

    fn newest_deferred_id(&self) -> Option<u32> {
        self.deferred_p_frames.keys().copied().find(|&id| {
            !self
                .deferred_p_frames
                .keys()
                .any(|&other| Self::is_frame_id_newer(other, id))
        })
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
        self.intra_refresh_state = None;
        self.deferred_p_frames.clear();
        // Drop all pending non-keyframes; keep any in-flight keyframe so recovery stays instant!
        self.pending.retain(|_, a| a.meta.is_keyframe());
        self.rlnc.retain_only_keyframes_and_reset_window();
        out.need_idr = true;
    }

    /// Attempts progressive `FLAG_INTRA_REFRESH` absorption for a single light P-frame loss
    /// instead of immediately triggering a full IDR storm. Escalates to full IDR if damage
    /// repeats within the active refresh cycle or the cycle times out.
    fn try_progressive_intra_refresh(
        &mut self,
        bad_frame_id: u32,
        lost_count: usize,
        now: Instant,
        out: &mut FecOutput,
    ) -> bool {
        if !self.stream_intra_refresh
            || !self.has_seen_keyframe
            || self.broken_chain
            || self.ltr_recovery_until.is_some()
            || self.intra_refresh_state.is_some()
            || lost_count > 1
            || !self
                .last_completed_frame
                .is_some_and(|last| bad_frame_id == last.wrapping_add(1))
        {
            return false;
        }
        self.intra_refresh_state = Some(IntraRefreshState {
            deadline: now + self.intra_refresh_timeout,
            clean_frames_remaining: self.intra_refresh_cycle_frames,
        });
        if self
            .last_completed_frame
            .is_none_or(|last| Self::is_frame_id_newer(bad_frame_id, last))
        {
            self.last_completed_frame = Some(bad_frame_id);
        }
        self.flush_ready_deferred(now, out);
        true
    }

    fn deliver_pframe(&mut self, frame: ReconstructedFrame, now: Instant, out: &mut FecOutput) {
        let has_ir = (frame.flags & FLAG_INTRA_REFRESH) != 0;
        if has_ir {
            self.stream_intra_refresh = true;
        }
        if let Some(mut st) = self.intra_refresh_state {
            if !has_ir || now >= st.deadline {
                self.intra_refresh_state = None;
                self.break_chain(out);
                return;
            }
            st.clean_frames_remaining = st.clean_frames_remaining.saturating_sub(1);
            if st.clean_frames_remaining == 0 {
                self.intra_refresh_state = None;
                out.intra_refresh_converged = true;
            } else {
                self.intra_refresh_state = Some(st);
            }
        }
        self.last_completed_frame = Some(frame.frame_id);
        out.completed.push(frame);
    }

    /// Node B3：当满足前置守卫且未处于挂起恢复窗口时，发射 `0x24` LTR-NACK 并开启受控时间窗；
    /// 若在恢复窗内二次断裂、未见关键帧、无 RTT 或实时关闭 LTR，立即退回传统 `need_idr = true` 兜底。
    fn trigger_ltr_or_break_chain(&mut self, bad_frame_id: u32, now: Instant, out: &mut FecOutput) {
        let can_use_ltr = self.ltr_active()
            && self.has_seen_keyframe
            && self.rtt_ms.is_finite()
            && self.rtt_ms > 0.0;
        if !can_use_ltr || self.ltr_recovery_until.is_some() {
            self.clear_ltr_pending();
            self.break_chain(out);
            return;
        }
        let cooldown = Duration::from_millis((self.rtt_ms * 1.1).max(25.0) as u64);
        if self
            .ltr_last_sent_at
            .is_some_and(|t| now.saturating_duration_since(t) < cooldown)
        {
            self.clear_ltr_pending();
            self.break_chain(out);
            return;
        }
        self.broken_chain = true;
        self.deferred_p_frames.clear();
        self.pending.retain(|_, a| a.meta.is_keyframe());
        self.rlnc.retain_only_keyframes_and_reset_window();
        self.ltr_sent_at = Some(now);
        self.ltr_last_sent_at = Some(now);
        self.ltr_min_frame_id = self.highest_frame_id_seen;
        let deadline_ms = (self.rtt_ms * 2.2).clamp(150.0, 380.0) as u64;
        self.ltr_recovery_until = Some(now + Duration::from_millis(deadline_ms));
        out.nack_requests
            .push(NackShardsDatagram::for_ltr_invalidate(bad_frame_id));
    }

    fn has_older_pending_than(&self, frame_id: u32) -> bool {
        self.pending
            .keys()
            .any(|&b| b == frame_id || Self::is_frame_id_newer(frame_id, b))
            || self
                .rlnc
                .frames
                .keys()
                .any(|&b| b == frame_id || Self::is_frame_id_newer(frame_id, b))
    }

    fn has_older_pending_keyframe_than(&self, frame_id: u32) -> bool {
        self.pending
            .iter()
            .any(|(&id, a)| Self::is_frame_id_newer(frame_id, id) && a.meta.is_keyframe())
            || self
                .rlnc
                .frames
                .iter()
                .any(|(&id, m)| Self::is_frame_id_newer(frame_id, id) && m.is_keyframe())
    }

    fn flush_ready_deferred(&mut self, now: Instant, out: &mut FecOutput) {
        if self.broken_chain {
            self.deferred_p_frames.clear();
            return;
        }
        loop {
            let Some(next_id) = self.oldest_deferred_id() else {
                break;
            };
            if self.has_older_pending_than(next_id) {
                break;
            }
            if !self.is_contiguous_next(next_id) {
                break;
            }
            let (frame, _) = self.deferred_p_frames.remove(&next_id).unwrap();
            self.deliver_pframe(frame, now, out);
            if self.broken_chain {
                break;
            }
        }
    }

    fn push_deferred(&mut self, frame: ReconstructedFrame, now: Instant, max_cap: usize) {
        // Never evict the oldest deferred P-frame (`KF + 1`): evicting the head creates a guaranteed
        // dependency-chain gap that makes all newer deferred P-frames undecodable!
        if self.deferred_p_frames.len() < max_cap || self.deferred_p_frames.contains_key(&frame.frame_id) {
            self.deferred_p_frames.insert(frame.frame_id, (frame, now));
        }
    }

    /// Feeds one incoming QUIC video datagram (`0x11` RS-FEC or `0x12` RLNC) and returns any completed frames.
    pub fn push_datagram(&mut self, datagram: Bytes, now: Instant) -> FecOutput {
        if datagram.first().copied() == Some(MEDIA_VIDEO_RLNC_V1) {
            return self.push_rlnc_datagram(datagram, now);
        }
        let mut out = FecOutput::default();
        let Some((hdr, payload)) = VideoShardHeader::decode(datagram) else {
            return out;
        };
        let k = usize::from(hdr.data_shards);
        let m = usize::from(hdr.parity_shards);
        let idx = usize::from(hdr.shard_index);
        if k == 0 || k + m > MAX_TOTAL_SHARDS || idx >= k + m || payload.is_empty() {
            return out;
        }
        if self
            .highest_frame_id_seen
            .is_none_or(|prev| Self::is_frame_id_newer(hdr.frame_id, prev))
        {
            self.highest_frame_id_seen = Some(hdr.frame_id);
        }
        if self.ltr_recovery_until.is_some_and(|dl| now >= dl) {
            self.clear_ltr_pending();
            self.break_chain(&mut out);
        }
        if self.intra_refresh_state.is_some_and(|st| now >= st.deadline) {
            self.intra_refresh_state = None;
            self.break_chain(&mut out);
        }
        // Record late-arriving data shards for recently parity-completed frames so benign
        // Wi-Fi/5G UDP reordering (parity arriving 0.1-15ms before data) is NEVER miscounted
        // as transport packet loss!
        if idx < k {
            if let Some((_, missing)) = self.verify_missing.get_mut(&hdr.frame_id) {
                missing.retain(|&m_idx| m_idx != idx);
                if missing.is_empty() {
                    self.verify_missing.remove(&hdr.frame_id);
                }
            }
        }
        // Ignore frames we already delivered or superseded (u32 wrap-safe half-range comparison).
        if let Some(last) = self.last_completed_frame {
            let delta = hdr.frame_id.wrapping_sub(last);
            if delta == 0 || delta >= 0x8000_0000 {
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
                .any(|(&id, a)| Self::is_frame_id_newer(hdr.frame_id, id) && a.meta.is_keyframe());
            if !has_older_recovery_kf {
                if self.ltr_recovery_until.is_some() && self.ltr_active() {
                    if self.require_explicit_ltr_flag {
                        // In strict mode, only accept an explicitly stamped `FLAG_LTR_RECOVERY`
                        // frame (or frames newer than an already-assembling recovery frame).
                        let has_older_ltr = self.pending.iter().any(|(&id, a)| {
                            Self::is_frame_id_newer(hdr.frame_id, id) && a.meta.is_ltr_recovery()
                        });
                        if !hdr.is_ltr_recovery() && !has_older_ltr {
                            return out;
                        }
                    } else {
                        let wait_floor = Duration::from_millis((self.rtt_ms * 0.90).max(12.0) as u64);
                        let elapsed = self
                            .ltr_sent_at
                            .map_or(Duration::ZERO, |t| now.saturating_duration_since(t));
                        let min_fid = self.ltr_min_frame_id.unwrap_or(0);
                        let strictly_after_trigger = Self::is_frame_id_newer(hdr.frame_id, min_fid);
                        if !strictly_after_trigger || elapsed < wait_floor {
                            return out;
                        }
                    }
                } else {
                    self.clear_ltr_pending();
                    out.need_idr = true;
                    return out;
                }
            }
        }
        // Ignore duplicate shards for an already-reassembled deferred P-frame.
        if self.deferred_p_frames.contains_key(&hdr.frame_id) {
            return out;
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
            if let Some(nack) = Self::maybe_build_nack(entry, now, rtt_ms, reorder_grace, self.output_reserve_ms, false) {
                out.nack_requests.push(nack);
            }
            return out;
        }
        if total_received >= k {
            let assembly = self.pending.remove(&hdr.frame_id).unwrap();
            let missing_data: Vec<usize> = if assembly.data.len() < k {
                (0..k).filter(|i| !assembly.data.contains_key(i)).collect()
            } else {
                Vec::new()
            };
            if let Some((frame, recovered_shards)) = Self::finish(assembly, now) {
                out.fec_recovered_shards += recovered_shards;
                if !missing_data.is_empty() {
                    while self.verify_missing.len() >= 64 {
                        if let Some((&oldest_id, _)) = self.verify_missing.iter().next() {
                            if let Some((_, rem)) = self.verify_missing.remove(&oldest_id) {
                                out.confirmed_lost_shards += rem.len() as u32;
                            }
                        } else {
                            break;
                        }
                    }
                    self.verify_missing.insert(frame.frame_id, (now, missing_data));
                }

                if frame.keyframe {
                    // A completed keyframe resets the decode chain cleanly: discard superseded older pending/deferred frames
                    // without double-counting them as newly lost transport drops (prevents fake 15-40% loss spikes on IDR!).
                    let obsolete: Vec<u32> = self
                        .pending
                        .keys()
                        .copied()
                        .filter(|&id| Self::is_frame_id_newer(frame.frame_id, id))
                        .collect();
                    for id in obsolete {
                        self.pending.remove(&id);
                    }
                    self.deferred_p_frames
                        .retain(|&id, _| Self::is_frame_id_newer(id, frame.frame_id));
                    self.has_seen_keyframe = true;
                    self.stream_intra_refresh = (frame.flags & FLAG_INTRA_REFRESH) != 0;
                    self.intra_refresh_state = None;
                    self.clear_ltr_pending();
                    self.broken_chain = false;
                    out.need_idr = false;
                    self.last_completed_frame = Some(frame.frame_id);
                    out.completed.push(frame);
                    self.flush_ready_deferred(now, &mut out);
                    return out;
                }

                // Non-keyframe (P-frame): NEVER evict an older pending keyframe!
                let older_pending_kf = self.pending.iter().any(|(&id, a)| {
                    Self::is_frame_id_newer(frame.frame_id, id) && a.meta.is_keyframe()
                });
                if older_pending_kf {
                    self.push_deferred(frame, now, MAX_DEFERRED_BEHIND_KEYFRAME);
                    return out;
                }

                // Check older pending P-frames: evict only those past effective reorder_grace (or if deferred queue is full).
                let deferred_cap = if self.rtt_ms >= PFRAME_NACK_MAX_RTT_MS {
                    MAX_DEFERRED_P_FRAMES_HIGH_RTT
                } else {
                    MAX_DEFERRED_P_FRAMES
                };
                let evictable_p: Vec<u32> = self
                    .pending
                    .iter()
                    .filter(|(&id, a)| {
                        let eff_grace = self.pframe_effective_grace(a);
                        Self::is_frame_id_newer(frame.frame_id, id)
                            && !a.meta.is_keyframe()
                            && (now.saturating_duration_since(a.created_at) >= eff_grace
                                || self.deferred_p_frames.len() >= deferred_cap)
                    })
                    .map(|(&id, _)| id)
                    .collect();
                if !evictable_p.is_empty() {
                    let bad_id = evictable_p
                        .iter()
                        .copied()
                        .find(|&id| {
                            !evictable_p
                                .iter()
                                .any(|&other| Self::is_frame_id_newer(id, other))
                        })
                        .unwrap_or(evictable_p[0]);
                    let evicted_count = evictable_p.len();
                    for id in evictable_p {
                        self.pending.remove(&id);
                    }
                    if (frame.flags & FLAG_INTRA_REFRESH) != 0
                        && frame.frame_id == bad_id.wrapping_add(1)
                        && self.try_progressive_intra_refresh(bad_id, evicted_count, now, &mut out)
                    {
                        // Recovering progressively: do not discard the newly completed frame!
                        out.dropped_frames += evicted_count as u32;
                        self.deliver_pframe(frame, now, &mut out);
                        self.flush_ready_deferred(now, &mut out);
                        return out;
                    }
                    // Reference frame lost -> `evicted_count` genuine frame drops plus 1 newly
                    // completed dependent frame discarded (`dropped_frames - dependency_drops == evicted_count`).
                    out.dependency_drops += 1;
                    out.dropped_frames += evicted_count as u32 + 1;
                    self.intra_refresh_state = None;
                    self.trigger_ltr_or_break_chain(bad_id, now, &mut out);
                    return out;
                }

                // Node B3：若处于 LTR 恢复窗口且无更老待决帧，则此完整重组的新 P 帧即完成 1-RTT 局部续接！
                let still_older = self
                    .pending
                    .keys()
                    .any(|&id| Self::is_frame_id_newer(frame.frame_id, id));
                if self.ltr_recovery_until.is_some() {
                    if !self.ltr_active() {
                        self.clear_ltr_pending();
                        self.break_chain(&mut out);
                        return out;
                    }
                    if self.require_explicit_ltr_flag {
                        if (frame.flags & FLAG_LTR_RECOVERY) != 0 {
                            self.pending.retain(|&id, _| Self::is_frame_id_newer(id, frame.frame_id));
                            self.rlnc.discard_older_frames(frame.frame_id);
                            self.deferred_p_frames
                                .retain(|&id, _| Self::is_frame_id_newer(id, frame.frame_id));
                            self.broken_chain = false;
                            self.clear_ltr_pending();
                            self.last_completed_frame = Some(frame.frame_id);
                            out.completed.push(frame);
                            self.flush_ready_deferred(now, &mut out);
                            return out;
                        }
                        let has_older_ltr = self.pending.iter().any(|(&id, a)| {
                            Self::is_frame_id_newer(frame.frame_id, id) && a.meta.is_ltr_recovery()
                        });
                        if has_older_ltr {
                            self.push_deferred(frame, now, deferred_cap);
                        }
                        return out;
                    }
                    if !still_older {
                        let wait_floor =
                            Duration::from_millis((self.rtt_ms * 0.90).max(12.0) as u64);
                        let elapsed = self
                            .ltr_sent_at
                            .map_or(Duration::ZERO, |t| now.saturating_duration_since(t));
                        let min_fid = self.ltr_min_frame_id.unwrap_or(0);
                        if elapsed >= wait_floor && Self::is_frame_id_newer(frame.frame_id, min_fid)
                        {
                            self.deferred_p_frames
                                .retain(|&id, _| Self::is_frame_id_newer(id, frame.frame_id));
                            let gap_in_deferred = self
                                .oldest_deferred_id()
                                .is_some_and(|next_id| next_id != frame.frame_id.wrapping_add(1));
                            if gap_in_deferred {
                                self.clear_ltr_pending();
                                self.break_chain(&mut out);
                                return out;
                            }
                            self.broken_chain = false;
                            self.clear_ltr_pending();
                            self.last_completed_frame = Some(frame.frame_id);
                            out.completed.push(frame);
                            self.flush_ready_deferred(now, &mut out);
                            return out;
                        } else {
                            return out;
                        }
                    }
                    self.push_deferred(frame, now, deferred_cap);
                    return out;
                }

                // If any fresh older P-frame is still in-flight OR there is a frame_id gap (whole-frame reorder/loss),
                // defer briefly within REORDER_GRACE before declaring chain broken.
                if still_older || !self.is_contiguous_next(frame.frame_id) {
                    self.push_deferred(frame, now, deferred_cap);
                } else {
                    self.deliver_pframe(frame, now, &mut out);
                    self.flush_ready_deferred(now, &mut out);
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
        if self.ltr_recovery_until.is_some_and(|dl| now >= dl) {
            self.clear_ltr_pending();
            self.break_chain(&mut out);
            return out;
        }
        if self.intra_refresh_state.is_some_and(|st| now >= st.deadline) {
            self.intra_refresh_state = None;
            self.break_chain(&mut out);
            return out;
        }
        // Flush parity-recovered frames whose missing data shards still never arrived after the
        // reorder verification window -> these are genuine confirmed packet drops!
        // Keep floor at 45ms so normal 802.11 A-MPDU / 5G HARQ reordering is never misclassified
        // as confirmed transport loss on 7-10ms Wi-Fi LANs.
        let verify_win = Duration::from_millis((self.rtt_ms * 1.2).clamp(45.0, 90.0) as u64);
        let ready_verify: Vec<u32> = self
            .verify_missing
            .iter()
            .filter_map(|(&id, (done_at, _))| {
                if now.saturating_duration_since(*done_at) >= verify_win {
                    Some(id)
                } else {
                    None
                }
            })
            .collect();
        for id in ready_verify {
            if let Some((_, rem)) = self.verify_missing.remove(&id) {
                out.confirmed_lost_shards += rem.len() as u32;
            }
        }
        let newest_deferred = self.newest_deferred_id();
        let grace = self.reorder_grace;
        // A keyframe is paced out at wire rate and may legitimately occupy the chain for up to
        // `KEYFRAME_EXPIRE`. While it is still assembling, every P-frame behind it is unusable
        // anyway, so their loss budget must NOT collapse to the short reorder grace just because
        // a newer frame already completed -- that premature break would discard all deferred
        // P-frames and turn a slow-but-healthy keyframe into an IDR storm.
        let keyframe_in_flight = self.pending.values().any(|a| a.meta.is_keyframe())
            || self.rlnc.frames.values().any(|m| m.is_keyframe());
        let mut expired: Vec<(u32, bool, bool)> = self
            .pending
            .iter()
            .filter_map(|(&id, a)| {
                let is_kf = a.meta.is_keyframe();
                let limit = if is_kf {
                    self.keyframe_expire_limit_for(
                        usize::from(a.meta.data_shards),
                        a.nack_sent_at.is_some(),
                    )
                } else if !keyframe_in_flight
                    && newest_deferred.is_some_and(|d| Self::is_frame_id_newer(d, id))
                {
                    self.pframe_effective_grace(a)
                } else {
                    self.pframe_expire_limit(a)
                };
                if now.saturating_duration_since(a.created_at) >= limit {
                    Some((id, is_kf, false))
                } else {
                    None
                }
            })
            .collect();
        for (&id, m) in &self.rlnc.frames {
            let is_kf = m.is_keyframe();
            let limit = if is_kf {
                self.keyframe_expire_limit_for(
                    usize::from(m.data_shards),
                    m.nack_sent_at.is_some(),
                )
            } else if !keyframe_in_flight
                && newest_deferred.is_some_and(|d| Self::is_frame_id_newer(d, id))
            {
                self.rlnc_pframe_effective_grace(m)
            } else {
                self.rlnc_pframe_expire_limit(m)
            };
            if now.saturating_duration_since(m.created_at) >= limit {
                expired.push((id, is_kf, true));
            }
        }

        if !expired.is_empty() {
            let mut max_expired_id: Option<u32> = None;
            let mut any_rlnc_expired = false;
            for &(id, _, is_rlnc) in &expired {
                if is_rlnc {
                    self.rlnc.frames.remove(&id);
                    any_rlnc_expired = true;
                } else {
                    self.pending.remove(&id);
                }
                out.dropped_frames += 1;
                if max_expired_id.is_none_or(|prev| Self::is_frame_id_newer(id, prev)) {
                    max_expired_id = Some(id);
                }
            }
            if any_rlnc_expired {
                // 过期帧已移出 `rlnc.frames`，按滑窗安全边界回收其旧 unit pivot，防止稳态内存膨胀
                self.rlnc.prune_stale_unit_pivots();
            }
            // If a newer recovery keyframe is already assembling in `pending` or `rlnc.frames`, expiring
            // pre-keyframe P-frames is harmless — do NOT wipe post-keyframe deferred P-frames or trigger a new IDR!
            let newer_kf_in_flight = max_expired_id.is_some_and(|max_id| {
                self.pending
                    .iter()
                    .any(|(&id, a)| Self::is_frame_id_newer(id, max_id) && a.meta.is_keyframe())
                    || self
                        .rlnc
                        .frames
                        .iter()
                        .any(|(&id, m)| Self::is_frame_id_newer(id, max_id) && m.is_keyframe())
            });
            if !newer_kf_in_flight {
                let any_kf_expired = expired.iter().any(|&(_, is_kf, _)| is_kf);
                let bad_id = expired
                    .iter()
                    .filter(|&&(_, is_kf, _)| !is_kf)
                    .map(|&(id, _, _)| id)
                    .find(|&id| {
                        !expired
                            .iter()
                            .filter(|&&(_, is_kf, _)| !is_kf)
                            .any(|&(other, _, _)| Self::is_frame_id_newer(id, other))
                    })
                    .unwrap_or(expired[0].0);
                if any_kf_expired {
                    self.clear_ltr_pending();
                    self.break_chain(&mut out);
                } else if !self.try_progressive_intra_refresh(bad_id, expired.len(), now, &mut out) {
                    self.intra_refresh_state = None;
                    self.trigger_ltr_or_break_chain(bad_id, now, &mut out);
                }
            }
            // Still check surviving pending keyframes for tail-loss NACK so a new IDR is rescued immediately.
            let rtt_ms = self.rtt_ms;
            for assembly in self.pending.values_mut() {
                if assembly.meta.is_keyframe() {
                    if let Some(nack) = Self::maybe_build_nack(assembly, now, rtt_ms, grace, self.output_reserve_ms, true) {
                        out.nack_requests.push(nack);
                    }
                }
            }
            let pivots = &self.rlnc.pivots;
            for meta in self.rlnc.frames.values_mut() {
                if meta.is_keyframe() {
                    out.nack_requests.extend(Self::maybe_build_rlnc_nacks(
                        meta, pivots, now, rtt_ms, grace, self.output_reserve_ms, true,
                    ));
                }
            }
            return out;
        }

        // Check surviving pending frames for tail-loss NACK eligibility (R9 time-budget gated).
        let rtt_ms = self.rtt_ms;
        for assembly in self.pending.values_mut() {
            if let Some(nack) = Self::maybe_build_nack(assembly, now, rtt_ms, grace, self.output_reserve_ms, true) {
                out.nack_requests.push(nack);
            }
        }
        let pivots = &self.rlnc.pivots;
        for meta in self.rlnc.frames.values_mut() {
            out.nack_requests.extend(Self::maybe_build_rlnc_nacks(
                meta, pivots, now, rtt_ms, grace, self.output_reserve_ms, true,
            ));
        }

        // Also catch total-loss frame_id gaps (all shards of frame N lost in flight so N never entered `pending`/`rlnc`):
        // if deferred frame N+1 has waited past reorder_grace, declare the gap lost and request an IDR cleanly.
        if !self.broken_chain {
            let stale_id = self.oldest_deferred_id();
            let stale_gap = stale_id.is_some_and(|id| {
                let arrived_at = self.deferred_p_frames[&id].1;
                !self.is_contiguous_next(id)
                    && !self.has_older_pending_than(id)
                    && now.saturating_duration_since(arrived_at) >= grace
            });
            if stale_gap {
                let bad_id = self
                    .last_completed_frame
                    .map(|l| l.wrapping_add(1))
                    .unwrap_or_else(|| stale_id.unwrap_or(0));
                let missing_count = stale_id
                    .map(|sid| sid.wrapping_sub(bad_id) as usize)
                    .unwrap_or(1)
                    .max(1);
                out.dropped_frames += 1;
                if !self.try_progressive_intra_refresh(bad_id, missing_count, now, &mut out) {
                    self.intra_refresh_state = None;
                    self.trigger_ltr_or_break_chain(bad_id, now, &mut out);
                }
                return out;
            }
        }

        if !self.deferred_p_frames.is_empty() {
            self.flush_ready_deferred(now, &mut out);
        }

        out
    }

    fn finish(assembly: FrameAssembly, completed_at: Instant) -> Option<(ReconstructedFrame, u32)> {
        let k = usize::from(assembly.meta.data_shards);
        let m = usize::from(assembly.meta.parity_shards);
        let frame_len = assembly.meta.frame_byte_len as usize;
        let shard_len = assembly.shard_len;
        let fec_span_ms = completed_at
            .saturating_duration_since(assembly.created_at)
            .as_secs_f32()
            * 1000.0;

        // Fast path: all K original data shards arrived intact -> zero RS math!
        if assembly.data.len() == k {
            let mut full = Vec::with_capacity(k * shard_len);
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

        let mut full = Vec::with_capacity(k * shard_len);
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

    fn rlnc_pframe_effective_grace(&self, meta: &RlncFrameMeta) -> Duration {
        if meta.nack_sent_at.is_some()
            && self.rtt_ms > 0.0
            && self.rtt_ms < PFRAME_NACK_MAX_RTT_MS
        {
            let nack_ms = (self.rtt_ms * 1.45 + 15.0)
                .clamp(self.reorder_grace.as_millis() as f64, 200.0) as u64;
            Duration::from_millis(nack_ms)
        } else {
            self.reorder_grace + Duration::from_millis(4)
        }
    }

    fn rlnc_pframe_expire_limit(&self, meta: &RlncFrameMeta) -> Duration {
        if meta.nack_sent_at.is_some() && self.rtt_ms > 0.0 {
            let ms = (self.rtt_ms * 2.2).clamp(FRAME_EXPIRE.as_millis() as f64, 280.0) as u64;
            Duration::from_millis(ms)
        } else {
            FRAME_EXPIRE
        }
    }

    fn push_rlnc_datagram(&mut self, datagram: Bytes, now: Instant) -> FecOutput {
        let mut out = FecOutput::default();
        if self.ltr_recovery_until.is_some_and(|dl| now >= dl) {
            self.clear_ltr_pending();
            self.break_chain(&mut out);
        }
        if self.intra_refresh_state.is_some_and(|st| now >= st.deadline) {
            self.intra_refresh_state = None;
            self.break_chain(&mut out);
        }

        let is_repair = datagram.len() >= 3 && (datagram[2] & FLAG_RLNC_REPAIR) != 0;
        if !is_repair {
            let Some((hdr, payload)) = RlncSourceHeader::decode(datagram) else {
                return out;
            };
            if rlnc_shard_slice_len(hdr.frame_byte_len, hdr.data_shards, hdr.shard_index)
                != Some(payload.len())
            {
                return out;
            }
            if self
                .highest_frame_id_seen
                .is_none_or(|prev| Self::is_frame_id_newer(hdr.frame_id, prev))
            {
                self.highest_frame_id_seen = Some(hdr.frame_id);
            }
            // Track late-arriving source shard for reorder-vs-loss confirmation.
            if let Some((_, missing)) = self.verify_missing.get_mut(&hdr.frame_id) {
                missing.retain(|&m_idx| m_idx != usize::from(hdr.shard_index));
                if missing.is_empty() {
                    self.verify_missing.remove(&hdr.frame_id);
                }
            }

            let is_completed_or_deferred = self
                .last_completed_frame
                .is_some_and(|last| {
                    hdr.frame_id == last || !Self::is_frame_id_newer(hdr.frame_id, last)
                })
                || self.deferred_p_frames.contains_key(&hdr.frame_id);

            // Always ingest valid source symbols into the RLNC pivot matrix (unless too stale)
            // so cross-frame repair packets covering recent frames can substitute them.
            let register_frame = if is_completed_or_deferred {
                false
            } else if self.broken_chain && !hdr.is_keyframe() {
                let has_older_recovery_kf = self.has_older_pending_keyframe_than(hdr.frame_id);
                if !has_older_recovery_kf {
                    if self.ltr_recovery_until.is_some() && self.ltr_active() {
                        if self.require_explicit_ltr_flag {
                            // Explicit LTR recovery frames travel on `0x11` with `FLAG_LTR_RECOVERY`;
                            // only keep newer `0x12` P-frames that trail an already-assembling `0x11` LTR frame.
                            self.pending.iter().any(|(&id, a)| {
                                Self::is_frame_id_newer(hdr.frame_id, id) && a.meta.is_ltr_recovery()
                            })
                        } else {
                            let wait_floor =
                                Duration::from_millis((self.rtt_ms * 0.90).max(12.0) as u64);
                            let elapsed = self
                                .ltr_sent_at
                                .map_or(Duration::ZERO, |t| now.saturating_duration_since(t));
                            let min_fid = self.ltr_min_frame_id.unwrap_or(0);
                            let strictly_after_trigger =
                                Self::is_frame_id_newer(hdr.frame_id, min_fid);
                            strictly_after_trigger && elapsed >= wait_floor
                        }
                    } else {
                        self.clear_ltr_pending();
                        out.need_idr = true;
                        return out;
                    }
                } else {
                    true
                }
            } else {
                true
            };

            if !self
                .rlnc
                .ingest_source(hdr, payload, now, register_frame)
            {
                return out;
            }
        } else {
            let Some((hdr, coded_payload)) = RlncRepairHeader::decode(datagram) else {
                return out;
            };
            if self
                .highest_frame_id_seen
                .is_none_or(|prev| Self::is_frame_id_newer(hdr.head_frame_id, prev))
            {
                self.highest_frame_id_seen = Some(hdr.head_frame_id);
            }
            for b in &hdr.boundaries {
                if self
                    .highest_frame_id_seen
                    .is_none_or(|prev| Self::is_frame_id_newer(b.frame_id, prev))
                {
                    self.highest_frame_id_seen = Some(b.frame_id);
                }
            }

            let last_completed = self.last_completed_frame;
            let deferred = &self.deferred_p_frames;
            let broken_chain = self.broken_chain;
            let ltr_active = self.ltr_active();
            let require_explicit_ltr = self.require_explicit_ltr_flag;
            let ltr_until = self.ltr_recovery_until;
            let ltr_sent_at = self.ltr_sent_at;
            let ltr_min_fid = self.ltr_min_frame_id;
            let rtt_ms = self.rtt_ms;
            let pending_rs = &self.pending;

            let can_register = |b: &RlncFrameBoundary, existing_frames: &BTreeMap<u32, RlncFrameMeta>| {
                if last_completed.is_some_and(|last| {
                    b.frame_id == last || !Self::is_frame_id_newer(b.frame_id, last)
                }) || deferred.contains_key(&b.frame_id)
                {
                    return false;
                }
                let is_kf = (b.frame_flags & FLAG_KEYFRAME) != 0;
                if broken_chain && !is_kf {
                    let has_older_kf = pending_rs.iter().any(|(&id, a)| {
                        Self::is_frame_id_newer(b.frame_id, id) && a.meta.is_keyframe()
                    }) || existing_frames.iter().any(|(&id, m)| {
                        Self::is_frame_id_newer(b.frame_id, id) && m.is_keyframe()
                    });
                    if !has_older_kf {
                        if ltr_until.is_some() && ltr_active {
                            if require_explicit_ltr {
                                return pending_rs.iter().any(|(&id, a)| {
                                    Self::is_frame_id_newer(b.frame_id, id)
                                        && a.meta.is_ltr_recovery()
                                });
                            }
                            let wait_floor =
                                Duration::from_millis((rtt_ms * 0.90).max(12.0) as u64);
                            let elapsed =
                                ltr_sent_at.map_or(Duration::ZERO, |t| now.saturating_duration_since(t));
                            let min_fid = ltr_min_fid.unwrap_or(0);
                            return Self::is_frame_id_newer(b.frame_id, min_fid)
                                && elapsed >= wait_floor;
                        }
                        return false;
                    }
                }
                true
            };

            if !self
                .rlnc
                .ingest_repair(&hdr, coded_payload, now, can_register)
            {
                return out;
            }
        }

        // Collect all newly solved RLNC frames in ascending frame_id order.
        let completed_list = self.rlnc.take_ready_frames(now);
        for (frame, missing_data, recovered_shards) in completed_list {
            out.fec_recovered_shards += recovered_shards;
            if !missing_data.is_empty() {
                while self.verify_missing.len() >= 64 {
                    if let Some((&oldest_id, _)) = self.verify_missing.iter().next() {
                        if let Some((_, rem)) = self.verify_missing.remove(&oldest_id) {
                            out.confirmed_lost_shards += rem.len() as u32;
                        }
                    } else {
                        break;
                    }
                }
                self.verify_missing
                    .insert(frame.frame_id, (now, missing_data));
            }

            if frame.keyframe {
                let obsolete_rs: Vec<u32> = self
                    .pending
                    .keys()
                    .copied()
                    .filter(|&id| Self::is_frame_id_newer(frame.frame_id, id))
                    .collect();
                for id in obsolete_rs {
                    self.pending.remove(&id);
                }
                self.rlnc.discard_older_frames(frame.frame_id);
                self.deferred_p_frames
                    .retain(|&id, _| Self::is_frame_id_newer(id, frame.frame_id));
                self.has_seen_keyframe = true;
                self.stream_intra_refresh = (frame.flags & FLAG_INTRA_REFRESH) != 0;
                self.intra_refresh_state = None;
                self.clear_ltr_pending();
                self.broken_chain = false;
                out.need_idr = false;
                self.last_completed_frame = Some(frame.frame_id);
                out.completed.push(frame);
                self.flush_ready_deferred(now, &mut out);
                continue;
            }

            if self.has_older_pending_keyframe_than(frame.frame_id) {
                self.push_deferred(frame, now, MAX_DEFERRED_BEHIND_KEYFRAME);
                continue;
            }

            let deferred_cap = if self.rtt_ms >= PFRAME_NACK_MAX_RTT_MS {
                MAX_DEFERRED_P_FRAMES_HIGH_RTT
            } else {
                MAX_DEFERRED_P_FRAMES
            };

            let mut evictable_ids: Vec<(u32, bool)> = self
                .pending
                .iter()
                .filter(|(&id, a)| {
                    let eff_grace = self.pframe_effective_grace(a);
                    Self::is_frame_id_newer(frame.frame_id, id)
                        && !a.meta.is_keyframe()
                        && (now.saturating_duration_since(a.created_at) >= eff_grace
                            || self.deferred_p_frames.len() >= deferred_cap)
                })
                .map(|(&id, _)| (id, false))
                .collect();
            for (&id, m) in &self.rlnc.frames {
                let eff_grace = self.rlnc_pframe_effective_grace(m);
                if Self::is_frame_id_newer(frame.frame_id, id)
                    && !m.is_keyframe()
                    && (now.saturating_duration_since(m.created_at) >= eff_grace
                        || self.deferred_p_frames.len() >= deferred_cap)
                {
                    evictable_ids.push((id, true));
                }
            }

            if !evictable_ids.is_empty() {
                let bad_id = evictable_ids
                    .iter()
                    .map(|&(id, _)| id)
                    .find(|&id| {
                        !evictable_ids
                            .iter()
                            .any(|&(other, _)| Self::is_frame_id_newer(id, other))
                    })
                    .unwrap_or(evictable_ids[0].0);
                let evicted_count = evictable_ids.len();
                for (id, is_rlnc) in evictable_ids {
                    if is_rlnc {
                        self.rlnc.frames.remove(&id);
                    } else {
                        self.pending.remove(&id);
                    }
                }
                if (frame.flags & FLAG_INTRA_REFRESH) != 0
                    && frame.frame_id == bad_id.wrapping_add(1)
                    && self.try_progressive_intra_refresh(bad_id, evicted_count, now, &mut out)
                {
                    // Accumulate without clobbering counts from earlier frames in this RLNC batch.
                    out.dropped_frames += evicted_count as u32;
                    self.deliver_pframe(frame, now, &mut out);
                    self.flush_ready_deferred(now, &mut out);
                    continue;
                }
                out.dependency_drops += 1;
                out.dropped_frames += evicted_count as u32 + 1;
                self.intra_refresh_state = None;
                self.trigger_ltr_or_break_chain(bad_id, now, &mut out);
                return out;
            }

            let still_older = self
                .pending
                .keys()
                .any(|&id| Self::is_frame_id_newer(frame.frame_id, id))
                || self
                    .rlnc
                    .frames
                    .keys()
                    .any(|&id| Self::is_frame_id_newer(frame.frame_id, id));

            if self.ltr_recovery_until.is_some() {
                if !self.ltr_active() {
                    self.clear_ltr_pending();
                    self.break_chain(&mut out);
                    return out;
                }
                if self.require_explicit_ltr_flag {
                    let has_older_ltr = self.pending.iter().any(|(&id, a)| {
                        Self::is_frame_id_newer(frame.frame_id, id) && a.meta.is_ltr_recovery()
                    });
                    if has_older_ltr {
                        self.push_deferred(frame, now, deferred_cap);
                    }
                    continue;
                }
                if !still_older {
                    let wait_floor =
                        Duration::from_millis((self.rtt_ms * 0.90).max(12.0) as u64);
                    let elapsed = self
                        .ltr_sent_at
                        .map_or(Duration::ZERO, |t| now.saturating_duration_since(t));
                    let min_fid = self.ltr_min_frame_id.unwrap_or(0);
                    if elapsed >= wait_floor && Self::is_frame_id_newer(frame.frame_id, min_fid) {
                        self.deferred_p_frames
                            .retain(|&id, _| Self::is_frame_id_newer(id, frame.frame_id));
                        let gap_in_deferred = self
                            .oldest_deferred_id()
                            .is_some_and(|next_id| next_id != frame.frame_id.wrapping_add(1));
                        if gap_in_deferred {
                            self.clear_ltr_pending();
                            self.break_chain(&mut out);
                            return out;
                        }
                        self.broken_chain = false;
                        self.clear_ltr_pending();
                        self.last_completed_frame = Some(frame.frame_id);
                        out.completed.push(frame);
                        self.flush_ready_deferred(now, &mut out);
                        continue;
                    } else {
                        continue;
                    }
                }
                self.push_deferred(frame, now, deferred_cap);
                continue;
            }

            if still_older || !self.is_contiguous_next(frame.frame_id) {
                self.push_deferred(frame, now, deferred_cap);
            } else {
                self.deliver_pframe(frame, now, &mut out);
                self.flush_ready_deferred(now, &mut out);
            }
        }

        // Proactively NACK incomplete RLNC frames (e.g. startup/recovery large IDRs with lost shards).
        let rtt_ms = self.rtt_ms;
        let grace = self.reorder_grace;
        let highest_fid = self.highest_frame_id_seen;
        let pivots = &self.rlnc.pivots;
        for meta in self.rlnc.frames.values_mut() {
            let newer_frame_arrived = meta.is_keyframe()
                && highest_fid.is_some_and(|hf| Self::is_frame_id_newer(hf, meta.frame_id));
            out.nack_requests.extend(Self::maybe_build_rlnc_nacks(
                meta,
                pivots,
                now,
                rtt_ms,
                grace,
                self.output_reserve_ms,
                newer_frame_arrived,
            ));
        }

        out
    }
}

// ============================================================================
// Phase C (Node C2): Pure Rust GF(2^8) Sliding-Window RLNC Codec (`0x12`)
// ============================================================================

mod repair_xor;

const GF_PRIM_POLY: u16 = 0x11D;
/// 须容纳单个最大分片帧（`MAX_RLNC_SHARDS = 2048`）及跨帧滑窗余量，
/// 避免大关键帧在第 65 片到达时驱逐早期分片或误拒乱序/重传分片。
const MAX_RLNC_PIVOTS: usize = MAX_RLNC_SHARDS + MAX_RLNC_WINDOW + 512;
const MAX_RLNC_FRAMES: usize = 32;

const fn build_gf256_tables() -> ([u8; 512], [u8; 256]) {
    let mut exp = [0u8; 512];
    let mut log = [0u8; 256];
    let mut x: u16 = 1;
    let mut i = 0usize;
    while i < 255 {
        exp[i] = x as u8;
        log[x as usize] = i as u8;
        x <<= 1;
        if (x & 0x100) != 0 {
            x ^= GF_PRIM_POLY;
        }
        i += 1;
    }
    let mut j = 0usize;
    while j < 257 {
        exp[255 + j] = exp[j % 255];
        j += 1;
    }
    (exp, log)
}

static GF_TABLES: ([u8; 512], [u8; 256]) = build_gf256_tables();

#[inline]
pub fn gf_mul(a: u8, b: u8) -> u8 {
    if a == 0 || b == 0 {
        0
    } else {
        let (exp, log) = &GF_TABLES;
        exp[usize::from(log[usize::from(a)]) + usize::from(log[usize::from(b)])]
    }
}

#[inline]
pub fn gf_inv(a: u8) -> u8 {
    debug_assert_ne!(a, 0, "gf_inv(0) undefined");
    let (exp, log) = &GF_TABLES;
    exp[255 - usize::from(log[usize::from(a)])]
}

#[inline]
pub fn gf_div(a: u8, b: u8) -> u8 {
    debug_assert_ne!(b, 0, "gf_div by zero");
    if a == 0 {
        0
    } else {
        let (exp, log) = &GF_TABLES;
        exp[usize::from(log[usize::from(a)]) + 255 - usize::from(log[usize::from(b)])]
    }
}

/// Computes `dst[i] ^= gf_mul(src[i], coeff)` over `dst.len().min(src.len())`.
#[inline]
pub fn gf_mul_add_slice(dst: &mut [u8], src: &[u8], coeff: u8) {
    if coeff == 0 {
        return;
    }
    let n = dst.len().min(src.len());
    if coeff == 1 {
        for (d, &s) in dst[..n].iter_mut().zip(&src[..n]) {
            *d ^= s;
        }
        return;
    }
    repair_xor::add(&mut dst[..n], &src[..n], coeff);
}

#[inline]
fn gf_scale_slice(dst: &mut [u8], coeff: u8) {
    if coeff == 1 {
        return;
    }
    if coeff == 0 {
        dst.fill(0);
        return;
    }
    let (exp, log) = &GF_TABLES;
    let log_c = usize::from(log[usize::from(coeff)]);
    for d in dst.iter_mut() {
        if *d != 0 {
            *d = exp[usize::from(log[usize::from(*d)]) + log_c];
        }
    }
}

#[inline]
fn is_seq_newer(candidate: u32, baseline: u32) -> bool {
    candidate != baseline && candidate.wrapping_sub(baseline) < 0x8000_0000
}

#[derive(Clone, Debug)]
struct EncoderWindowSymbol {
    symbol_seq: u32,
    frame_id: u32,
    rtp_ts_90k: u32,
    frame_byte_len: u32,
    data_shards: u16,
    shard_index: u16,
    frame_flags: u8,
    enqueued_at: Instant,
    payload: Bytes,
}

/// Bounded cross-frame sliding-window RLNC encoder (`0x12`).
///
/// - Enforces hard bounds `W <= 16`, `B <= 4` frames, and window time span `<= 12 ms`.
/// - Emits zero-overhead 34B `0x12` source packets first, then uses `parity_credit: f32`
///   to amortize redundancy across consecutive small P-frames (8%-12% at target 0.10).
/// - Guarantees keyframe tail coverage and strict QUIC datagram MTU safety (`effective_mtu <= quic_max_dgram - 134`).
pub struct SlidingRlncEncoder {
    next_symbol_seq: u32,
    next_repair_seq: u32,
    parity_credit: f32,
    covered_through_seq: Option<u32>,
    window: VecDeque<EncoderWindowSymbol>,
}

impl Default for SlidingRlncEncoder {
    fn default() -> Self {
        Self::new()
    }
}

impl SlidingRlncEncoder {
    pub fn new() -> Self {
        Self {
            next_symbol_seq: 0,
            next_repair_seq: 0,
            parity_credit: 0.0,
            covered_through_seq: None,
            window: VecDeque::with_capacity(MAX_RLNC_WINDOW),
        }
    }

    pub fn reset(&mut self) {
        self.parity_credit = 0.0;
        self.covered_through_seq = None;
        self.window.clear();
    }

    fn distinct_frame_count(&self) -> usize {
        let mut count = 0usize;
        let mut prev: Option<u32> = None;
        for sym in &self.window {
            if prev != Some(sym.frame_id) {
                count += 1;
                prev = Some(sym.frame_id);
            }
        }
        count
    }

    fn trim_window_for(&mut self, now: Instant, incoming_frame_id: u32) {
        let max_span = Duration::from_millis(MAX_RLNC_WINDOW_SPAN_MS);
        while let Some(front) = self.window.front() {
            if now.saturating_duration_since(front.enqueued_at) > max_span {
                self.window.pop_front();
            } else {
                break;
            }
        }
        while self.window.len() >= MAX_RLNC_WINDOW {
            self.window.pop_front();
        }
        let is_new_frame = self
            .window
            .back()
            .is_some_and(|b| b.frame_id != incoming_frame_id);
        if is_new_frame {
            while self.distinct_frame_count() >= MAX_RLNC_BOUNDARIES {
                let Some(oldest_fid) = self.window.front().map(|s| s.frame_id) else {
                    break;
                };
                while self
                    .window
                    .front()
                    .is_some_and(|s| s.frame_id == oldest_fid)
                {
                    self.window.pop_front();
                }
            }
        }
    }

    fn emit_repair_packet(
        &mut self,
        meta: FrameMeta,
        v2: FrameTelemetryV2,
        out: &mut Vec<Bytes>,
    ) -> Result<(), String> {
        let w = self.window.len();
        if w == 0 {
            return Ok(());
        }
        let window_base_seq = self.window.front().unwrap().symbol_seq;
        let head_frame_id = self.window.back().unwrap().frame_id;
        let head_seq = self.window.back().unwrap().symbol_seq;

        let mut boundaries: Vec<RlncFrameBoundary> = Vec::with_capacity(MAX_RLNC_BOUNDARIES);
        for (offset, sym) in self.window.iter().enumerate() {
            if let Some(last) = boundaries.last_mut() {
                if last.frame_id == sym.frame_id {
                    last.sym_count = last.sym_count.saturating_add(1);
                    continue;
                }
            }
            boundaries.push(RlncFrameBoundary {
                frame_id: sym.frame_id,
                rtp_ts_90k: sym.rtp_ts_90k,
                frame_byte_len: sym.frame_byte_len,
                data_shards: sym.data_shards,
                first_shard_idx: sym.shard_index,
                first_sym_offset: offset as u8,
                sym_count: 1,
                frame_flags: sym.frame_flags,
                reserved: 0,
            });
        }

        let repair_shard_len = self
            .window
            .iter()
            .map(|s| s.payload.len())
            .max()
            .unwrap_or(1);

        let repair_seq = self.next_repair_seq;
        self.next_repair_seq = self.next_repair_seq.wrapping_add(1);

        // Deterministic Cauchy matrix coefficients over GF(2^8): guarantees 100% full-rank
        // invertibility for any submatrix within 128 repair steps without `rand` dependency.
        let x_r = 0x80u8 | ((repair_seq & 0x7F) as u8);
        let mut coeffs = Vec::with_capacity(w);
        let mut coded_payload = vec![0u8; repair_shard_len];
        for sym in &self.window {
            let y_j = (sym.symbol_seq & 0x7F) as u8;
            let c = gf_inv(x_r ^ y_j);
            coeffs.push(c);
            gf_mul_add_slice(&mut coded_payload[..sym.payload.len()], &sym.payload, c);
        }

        let hdr = RlncRepairHeader {
            codec: meta.codec,
            flags: FLAG_RLNC_REPAIR | (self.window.back().unwrap().frame_flags & FLAG_KEYFRAME),
            display_index: meta.display_index,
            head_frame_id,
            repair_seq,
            window_base_seq,
            repair_shard_len: repair_shard_len as u16,
            send_ts_ms_low: v2.send_ts_ms_low,
            session_clock_us: v2.session_clock_us,
            coeffs,
            boundaries,
        };
        let encoded = hdr
            .encode(&coded_payload)
            .map_err(|e| format!("RLNC repair encode failed: {e}"))?;
        out.push(encoded);
        self.covered_through_seq = Some(head_seq);
        Ok(())
    }

    pub fn encode_frame(
        &mut self,
        frame: &[u8],
        meta: FrameMeta,
        v2: FrameTelemetryV2,
        parity_ratio: f32,
        quic_max_dgram: usize,
        now: Instant,
    ) -> Result<Vec<Bytes>, String> {
        self.encode_frame_with_mtu(
            frame,
            meta,
            v2,
            parity_ratio,
            MAX_SHARD_PAYLOAD,
            quic_max_dgram,
            now,
        )
    }

    pub fn encode_frame_with_mtu(
        &mut self,
        frame: &[u8],
        meta: FrameMeta,
        v2: FrameTelemetryV2,
        parity_ratio: f32,
        target_shard_payload: usize,
        quic_max_dgram: usize,
        now: Instant,
    ) -> Result<Vec<Bytes>, String> {
        if frame.is_empty() {
            return Err("cannot RLNC-encode an empty frame".into());
        }
        let dgram_cap = quic_max_dgram.saturating_sub(MAX_RLNC_REPAIR_HEADER_LEN + 12);
        let effective_mtu = target_shard_payload.min(dgram_cap).clamp(256, MAX_RLNC_SHARDS);
        let data_shards = frame.len().div_ceil(effective_mtu).max(1);
        if data_shards > MAX_RLNC_SHARDS {
            return Err(format!("frame too large for RLNC ({data_shards} shards)"));
        }
        let shard_len = frame.len().div_ceil(data_shards).max(1);
        let base_flags = ((if meta.keyframe { FLAG_KEYFRAME } else { 0 })
            | (if meta.new_frame { FLAG_NEW_FRAME } else { 0 })
            | (if v2.protocol_v2 { v2.extra_flags } else { 0 }))
            & !(FLAG_RLNC_REPAIR | FLAG_RLNC_END_OF_FRAME);

        let max_ratio = if meta.keyframe {
            MAX_RECOVERY_PARITY_RATIO
        } else {
            MAX_NORMAL_PARITY_RATIO
        };
        let ratio = if parity_ratio.is_finite() {
            parity_ratio.clamp(0.0, max_ratio)
        } else {
            0.0
        };
        let mut out = Vec::with_capacity(data_shards + (data_shards as f32 * ratio).ceil() as usize + 1);
        let mut last_frame_sym_seq = 0u32;

        // An IDR keyframe is a fresh recovery point: never mix pre-keyframe P-frame symbols
        // into the keyframe's repair window, because a decoder recovering from a broken chain
        // has reset its pre-keyframe pivots and would otherwise suffer unrecoverable unknowns.
        if meta.keyframe && !self.window.is_empty() {
            if ratio > 0.001 && self.parity_credit >= 1.0 - 1e-5 {
                while self.parity_credit >= 1.0 - 1e-5 {
                    self.emit_repair_packet(meta, v2, &mut out)?;
                    self.parity_credit = (self.parity_credit - 1.0).max(0.0);
                }
            }
            self.window.clear();
            self.covered_through_seq = None;
        }

        for idx in 0..data_shards {
            let start = idx * shard_len;
            let end = (start + shard_len).min(frame.len());
            let shard_bytes = &frame[start..end];

            // Before `trim_window_for` evicts an older symbol due to window/boundary limits,
            // flush any earned repair packets so those symbols receive their protection first.
            if ratio > 0.001 {
                let will_evict_full = self.window.len() >= MAX_RLNC_WINDOW;
                let is_new_frame = self
                    .window
                    .back()
                    .is_some_and(|b| b.frame_id != meta.frame_id);
                let will_evict_boundary =
                    is_new_frame && self.distinct_frame_count() >= MAX_RLNC_BOUNDARIES;
                if will_evict_full || will_evict_boundary {
                    while self.parity_credit >= 1.0 - 1e-5 {
                        self.emit_repair_packet(meta, v2, &mut out)?;
                        self.parity_credit = (self.parity_credit - 1.0).max(0.0);
                    }
                }
            }

            self.trim_window_for(now, meta.frame_id);
            let symbol_seq = self.next_symbol_seq;
            self.next_symbol_seq = self.next_symbol_seq.wrapping_add(1);
            last_frame_sym_seq = symbol_seq;

            let src_flags = if idx + 1 == data_shards {
                base_flags | FLAG_RLNC_END_OF_FRAME
            } else {
                base_flags
            };
            let hdr = RlncSourceHeader {
                codec: meta.codec,
                flags: src_flags,
                display_index: meta.display_index,
                frame_id: meta.frame_id,
                rtp_ts_90k: meta.rtp_ts_90k,
                symbol_seq,
                shard_index: idx as u16,
                data_shards: data_shards as u16,
                frame_byte_len: frame.len() as u32,
                cap_delta_10us: v2.cap_delta_10us,
                enc_delta_10us: v2.enc_delta_10us,
                send_ts_ms_low: v2.send_ts_ms_low,
                session_clock_us: v2.session_clock_us,
            };
            // Share immutable payload bytes with the repair window. The
            // packet header stays outside the symbol used for parity.
            let packet = hdr.encode(shard_bytes);
            let payload = packet.slice(qlink_proto::media::RLNC_SOURCE_HEADER_LEN..);
            out.push(packet);

            self.window.push_back(EncoderWindowSymbol {
                symbol_seq,
                frame_id: meta.frame_id,
                rtp_ts_90k: meta.rtp_ts_90k,
                frame_byte_len: frame.len() as u32,
                data_shards: data_shards as u16,
                shard_index: idx as u16,
                frame_flags: base_flags,
                enqueued_at: now,
                payload,
            });

            if ratio > 0.001 {
                self.parity_credit += ratio;
            }
        }

        if ratio > 0.001 {
            let mut tail_repairs_emitted = 0usize;
            while self.parity_credit >= 1.0 - 1e-5 {
                self.emit_repair_packet(meta, v2, &mut out)?;
                self.parity_credit = (self.parity_credit - 1.0).max(0.0);
                tail_repairs_emitted += 1;
            }
            // Keyframe tail/ceil protection: guarantee full-frame parity coverage on IDR keyframes,
            // and provide >=2 tail repair packets for multi-window IDRs (> MAX_RLNC_WINDOW shards)
            // whose final shards have no trailing sliding window behind them.
            if meta.keyframe {
                let covered = self.covered_through_seq.is_some_and(|cov| {
                    cov == last_frame_sym_seq || is_seq_newer(cov, last_frame_sym_seq)
                });
                if !covered || self.parity_credit >= 0.25 {
                    self.emit_repair_packet(meta, v2, &mut out)?;
                    self.parity_credit = (self.parity_credit - 1.0).max(0.0);
                    tail_repairs_emitted += 1;
                }
                if data_shards > MAX_RLNC_WINDOW && ratio >= 0.08 && tail_repairs_emitted < 2 {
                    self.emit_repair_packet(meta, v2, &mut out)?;
                    self.parity_credit = (self.parity_credit - 1.0).max(0.0);
                }
            }
        }

        Ok(out)
    }
}

#[derive(Clone, Debug)]
pub struct PivotRow {
    pub pivot_seq: u32,
    pub base_seq: u32,
    pub coeffs: Vec<u8>,
    pub data: Vec<u8>,
}

impl PivotRow {
    #[inline]
    fn coeff_at(&self, seq: u32) -> u8 {
        let off = seq.wrapping_sub(self.base_seq) as usize;
        self.coeffs.get(off).copied().unwrap_or(0)
    }

    fn trim_zeros(&mut self) {
        let lead = self.coeffs.iter().position(|&c| c != 0);
        let Some(first) = lead else {
            self.coeffs.clear();
            return;
        };
        let last = self.coeffs.iter().rposition(|&c| c != 0).unwrap();
        if first > 0 || last + 1 < self.coeffs.len() {
            self.base_seq = self.base_seq.wrapping_add(first as u32);
            self.coeffs = self.coeffs[first..=last].to_vec();
        }
    }

    #[inline]
    fn is_unit(&self) -> bool {
        self.coeffs.len() == 1 && self.coeffs[0] == 1 && self.pivot_seq == self.base_seq
    }

    fn add_scaled(&mut self, other: &PivotRow, factor: u8) {
        if factor == 0 || other.coeffs.is_empty() {
            return;
        }
        if self.coeffs.is_empty() {
            self.base_seq = other.base_seq;
            self.coeffs = other.coeffs.iter().map(|&c| gf_mul(c, factor)).collect();
            self.data = vec![0u8; other.data.len()];
            gf_mul_add_slice(&mut self.data, &other.data, factor);
            self.trim_zeros();
            return;
        }
        let min_base = if is_seq_newer(self.base_seq, other.base_seq) {
            other.base_seq
        } else {
            self.base_seq
        };
        let self_end = self.base_seq.wrapping_add(self.coeffs.len() as u32);
        let other_end = other.base_seq.wrapping_add(other.coeffs.len() as u32);
        let max_end = if is_seq_newer(other_end, self_end) {
            other_end
        } else {
            self_end
        };
        let new_len = max_end.wrapping_sub(min_base) as usize;
        if new_len > 256 {
            return;
        }
        let self_shift = self.base_seq.wrapping_sub(min_base) as usize;
        let other_shift = other.base_seq.wrapping_sub(min_base) as usize;
        let mut combined = vec![0u8; new_len];
        combined[self_shift..self_shift + self.coeffs.len()].copy_from_slice(&self.coeffs);
        if factor == 1 {
            for (dst, &src) in combined[other_shift..other_shift + other.coeffs.len()]
                .iter_mut()
                .zip(&other.coeffs)
            {
                *dst ^= src;
            }
        } else {
            for (dst, &src) in combined[other_shift..other_shift + other.coeffs.len()]
                .iter_mut()
                .zip(&other.coeffs)
            {
                *dst ^= gf_mul(src, factor);
            }
        }
        self.base_seq = min_base;
        self.coeffs = combined;
        self.trim_zeros();

        if self.data.len() < other.data.len() {
            self.data.resize(other.data.len(), 0);
        }
        gf_mul_add_slice(&mut self.data[..other.data.len()], &other.data, factor);
    }
}

#[derive(Clone, Debug)]
pub struct RlncFrameMeta {
    pub frame_id: u32,
    pub codec: u8,
    pub flags: u8,
    pub display_index: u8,
    pub rtp_ts_90k: u32,
    pub frame_byte_len: u32,
    pub data_shards: u16,
    pub base_symbol_seq: u32,
    pub cap_delta_10us: u16,
    pub enc_delta_10us: u16,
    pub send_ts_ms_low: u16,
    pub session_clock_us: u32,
    pub created_at: Instant,
    pub last_packet_at: Instant,
    pub highest_shard_seen: usize,
    pub received_source_shards: BTreeSet<u16>,
    pub nack_sent_at: Option<Instant>,
    pub nack_rounds: u8,
    pub nack_max_scanned: usize,
}

impl RlncFrameMeta {
    #[inline]
    pub fn is_keyframe(&self) -> bool {
        (self.flags & FLAG_KEYFRAME) != 0
    }
}

/// Online incremental GF(2^8) Gaussian elimination RLNC decoder (`0x12`).
///
/// Maintains bounded `pivots` (max `MAX_RLNC_PIVOTS`) and `frames` (max `MAX_RLNC_FRAMES`) in
/// Reduced Row Echelon Form (RREF).
/// As soon as all `data_shards` symbols of any frame become solved unit pivots, strips per-shard
/// zero padding using `rlnc_shard_slice_len` and outputs `ReconstructedFrame` immediately.
pub struct SlidingRlncDecoder {
    pivots: BTreeMap<u32, PivotRow>,
    // A unit row cannot contain another symbol. If every row is already
    // solved, back substitution for a distinct pivot is a no-op.
    may_have_mixed_rows: bool,
    frames: BTreeMap<u32, RlncFrameMeta>,
    highest_symbol_seq_seen: Option<u32>,
}

impl Default for SlidingRlncDecoder {
    fn default() -> Self {
        Self::new()
    }
}

impl SlidingRlncDecoder {
    pub fn new() -> Self {
        Self {
            pivots: BTreeMap::new(),
            may_have_mixed_rows: false,
            frames: BTreeMap::new(),
            highest_symbol_seq_seen: None,
        }
    }

    pub fn reset(&mut self) {
        self.pivots.clear();
        self.may_have_mixed_rows = false;
        self.frames.clear();
        self.highest_symbol_seq_seen = None;
    }

    pub fn pivot_count(&self) -> usize {
        self.pivots.len()
    }

    pub fn frame_count(&self) -> usize {
        self.frames.len()
    }

    fn oldest_pivot_key(&self) -> Option<u32> {
        if let Some(h) = self.highest_symbol_seq_seen {
            // 基于 `highest_symbol_seq_seen` 的 O(N) wrap-safe 线性查找（正常摄入的所有 pivot 均满足距离 < 2^31）
            if let Some(oldest) = self
                .pivots
                .keys()
                .copied()
                .filter(|&k| h.wrapping_sub(k) < 0x8000_0000)
                .max_by_key(|&k| h.wrapping_sub(k))
            {
                return Some(oldest);
            }
        }
        // `highest_symbol_seq_seen` 为 None 时单次线性比较 `is_seq_newer` 找最小序号
        self.pivots.keys().copied().reduce(|oldest, k| {
            if is_seq_newer(oldest, k) {
                k
            } else {
                oldest
            }
        })
    }

    fn oldest_frame_key(&self) -> Option<u32> {
        self.frames.keys().copied().reduce(|oldest, k| {
            if is_seq_newer(oldest, k) {
                k
            } else {
                oldest
            }
        })
    }

    #[inline]
    fn is_symbol_protected_by_pending_frame(&self, seq: u32) -> bool {
        self.frames.values().any(|m| {
            let win_start = m.base_symbol_seq.wrapping_sub(MAX_RLNC_WINDOW as u32);
            let span = u32::from(m.data_shards) + MAX_RLNC_WINDOW as u32;
            seq.wrapping_sub(win_start) < span
        })
    }

    /// 清理已提取或已过期（不再位于 `self.frames`）的帧所遗留的旧 unit pivot，
    /// 仅清理序号严格早于 `highest_symbol_seq_seen - MAX_RLNC_WINDOW`（wrap-safe）且不被任何未完成帧
    /// 及其前置跨帧修复窗口覆盖的 unit pivot，绝不提前删除滑窗内 pivot 以免跨帧修复包无法消元。
    fn prune_stale_unit_pivots(&mut self) {
        let Some(h) = self.highest_symbol_seq_seen else {
            return;
        };
        let frames = &self.frames;
        self.pivots.retain(|&seq, row| {
            if !row.is_unit() {
                return true;
            }
            let older_than_window =
                is_seq_newer(h, seq) && h.wrapping_sub(seq) > MAX_RLNC_WINDOW as u32;
            if !older_than_window {
                return true;
            }
            let protected_by_pending_frame = frames.values().any(|m| {
                let win_start = m.base_symbol_seq.wrapping_sub(MAX_RLNC_WINDOW as u32);
                let span = u32::from(m.data_shards) + MAX_RLNC_WINDOW as u32;
                seq.wrapping_sub(win_start) < span
            });
            protected_by_pending_frame
        });
    }

    fn evict_pivots_if_full(&mut self) {
        if self.pivots.len() < MAX_RLNC_PIVOTS {
            return;
        }
        self.prune_stale_unit_pivots();
        while self.pivots.len() >= MAX_RLNC_PIVOTS {
            let Some(oldest) = self.oldest_pivot_key() else {
                break;
            };
            self.pivots.remove(&oldest);
        }
    }

    fn evict_frames_if_full(&mut self) {
        while self.frames.len() >= MAX_RLNC_FRAMES {
            let Some(oldest) = self.oldest_frame_key() else {
                break;
            };
            self.frames.remove(&oldest);
        }
    }

    pub fn retain_only_keyframes_and_reset_window(&mut self) {
        self.may_have_mixed_rows = false;
        self.frames.retain(|_, m| m.is_keyframe());
        if self.frames.is_empty() {
            self.pivots.clear();
            return;
        }
        // Keep only unit pivots belonging to surviving in-flight keyframes.
        let kf_ranges: Vec<(u32, u32)> = self
            .frames
            .values()
            .map(|m| (m.base_symbol_seq, m.base_symbol_seq.wrapping_add(u32::from(m.data_shards))))
            .collect();
        self.pivots.retain(|&seq, row| {
            row.is_unit()
                && kf_ranges.iter().any(|&(base, end)| {
                    (seq == base || is_seq_newer(seq, base)) && is_seq_newer(end, seq)
                })
        });
    }

    pub fn discard_older_frames(&mut self, keyframe_id: u32) {
        self.frames
            .retain(|&id, _| id == keyframe_id || is_seq_newer(id, keyframe_id));
        self.prune_stale_unit_pivots();
    }

    fn insert_equation(&mut self, mut eq: PivotRow) {
        eq.trim_zeros();
        if eq.coeffs.is_empty() {
            return;
        }

        // Step 1: Eliminate all existing RREF pivots from `eq`.
        loop {
            let mut match_pivot: Option<(u32, u8)> = None;
            for (i, &c) in eq.coeffs.iter().enumerate() {
                if c != 0 {
                    let seq = eq.base_seq.wrapping_add(i as u32);
                    if self.pivots.contains_key(&seq) {
                        match_pivot = Some((seq, c));
                        break;
                    }
                }
            }
            let Some((p, factor)) = match_pivot else {
                break;
            };
            let prow = &self.pivots[&p];
            let prev_len = eq.coeffs.len();
            let prev_base = eq.base_seq;
            eq.add_scaled(prow, factor);
            if eq.coeffs.is_empty() {
                return;
            }
            if eq.base_seq == prev_base && eq.coeffs.len() == prev_len && eq.coeff_at(p) != 0 {
                return;
            }
        }

        eq.trim_zeros();
        if eq.coeffs.is_empty() {
            return;
        }

        // Step 2: Normalize leading nonzero variable to 1.
        let new_pivot = eq.base_seq;
        let lead = eq.coeffs[0];
        if lead != 1 {
            let inv = gf_inv(lead);
            for c in &mut eq.coeffs {
                if *c != 0 {
                    *c = gf_mul(*c, inv);
                }
            }
            gf_scale_slice(&mut eq.data, inv);
        }
        eq.pivot_seq = new_pivot;

        // Step 3: Back-substitute `new_pivot` into all existing rows to preserve RREF.
        if self.may_have_mixed_rows {
            let mut mixed = false;
            for prow in self.pivots.values_mut() {
                if prow.is_unit() {
                    continue;
                }
                let factor = prow.coeff_at(new_pivot);
                if factor != 0 {
                    prow.add_scaled(&eq, factor);
                }
                mixed |= !prow.is_unit();
            }
            self.may_have_mixed_rows = mixed;
        }
        self.may_have_mixed_rows |= !eq.is_unit();

        // Step 4: Bounded insertion.
        self.evict_pivots_if_full();
        self.pivots.insert(new_pivot, eq);
    }

    fn ingest_source(
        &mut self,
        hdr: RlncSourceHeader,
        payload: Bytes,
        now: Instant,
        register_frame: bool,
    ) -> bool {
        if self.highest_symbol_seq_seen.is_some_and(|h| {
            is_seq_newer(h, hdr.symbol_seq)
                && h.wrapping_sub(hdr.symbol_seq) >= MAX_RLNC_PIVOTS as u32
        }) {
            return false;
        }
        // 已完成/延迟帧（`!register_frame`）的迟到源分片若已早于 `h - MAX_RLNC_WINDOW`
        // 且不服务任何未完成帧的跨帧修复窗口，直接跳过插入，避免重新污染 `self.pivots`。
        if !register_frame {
            let stale_for_window = self.highest_symbol_seq_seen.is_some_and(|h| {
                is_seq_newer(h, hdr.symbol_seq)
                    && h.wrapping_sub(hdr.symbol_seq) > MAX_RLNC_WINDOW as u32
            });
            if stale_for_window && !self.is_symbol_protected_by_pending_frame(hdr.symbol_seq) {
                return false;
            }
        }
        let base_symbol_seq = hdr.symbol_seq.wrapping_sub(u32::from(hdr.shard_index));
        if let Some(existing) = self.frames.get(&hdr.frame_id) {
            if existing.frame_byte_len != hdr.frame_byte_len
                || existing.data_shards != hdr.data_shards
                || existing.base_symbol_seq != base_symbol_seq
            {
                return false;
            }
        }

        if self
            .highest_symbol_seq_seen
            .is_none_or(|h| is_seq_newer(hdr.symbol_seq, h))
        {
            self.highest_symbol_seq_seen = Some(hdr.symbol_seq);
        }

        if register_frame {
            if !self.frames.contains_key(&hdr.frame_id) {
                self.evict_frames_if_full();
            }
            let entry = self.frames.entry(hdr.frame_id).or_insert_with(|| RlncFrameMeta {
                frame_id: hdr.frame_id,
                codec: hdr.codec,
                flags: hdr.flags & !(FLAG_RLNC_REPAIR | FLAG_RLNC_END_OF_FRAME),
                display_index: hdr.display_index,
                rtp_ts_90k: hdr.rtp_ts_90k,
                frame_byte_len: hdr.frame_byte_len,
                data_shards: hdr.data_shards,
                base_symbol_seq,
                cap_delta_10us: hdr.cap_delta_10us,
                enc_delta_10us: hdr.enc_delta_10us,
                send_ts_ms_low: hdr.send_ts_ms_low,
                session_clock_us: hdr.session_clock_us,
                created_at: now,
                last_packet_at: now,
                highest_shard_seen: usize::from(hdr.shard_index),
                received_source_shards: BTreeSet::new(),
                nack_sent_at: None,
                nack_rounds: 0,
                nack_max_scanned: 0,
            });
            entry.flags |= hdr.flags & !(FLAG_RLNC_REPAIR | FLAG_RLNC_END_OF_FRAME);
            entry.cap_delta_10us = hdr.cap_delta_10us;
            entry.enc_delta_10us = hdr.enc_delta_10us;
            entry.send_ts_ms_low = hdr.send_ts_ms_low;
            entry.session_clock_us = hdr.session_clock_us;
            entry.last_packet_at = now;
            if usize::from(hdr.shard_index) > entry.highest_shard_seen {
                entry.highest_shard_seen = usize::from(hdr.shard_index);
            }
            entry.received_source_shards.insert(hdr.shard_index);
        }

        // A late original can improve loss accounting even if parity has
        // already solved the symbol. Preserve that metadata above.
        if self.pivots.get(&hdr.symbol_seq).is_some_and(PivotRow::is_unit) {
            return true;
        }
        self.insert_equation(PivotRow {
            pivot_seq: hdr.symbol_seq,
            base_seq: hdr.symbol_seq,
            coeffs: vec![1],
            data: payload.to_vec(),
        });
        true
    }

    fn ingest_repair<F>(
        &mut self,
        hdr: &RlncRepairHeader,
        coded_payload: Bytes,
        now: Instant,
        mut can_register: F,
    ) -> bool
    where
        F: FnMut(&RlncFrameBoundary, &BTreeMap<u32, RlncFrameMeta>) -> bool,
    {
        let w = hdr.coeffs.len();
        let win_end = hdr.window_base_seq.wrapping_add(w as u32 - 1);
        if self.highest_symbol_seq_seen.is_some_and(|h| {
            is_seq_newer(h, win_end) && h.wrapping_sub(win_end) >= MAX_RLNC_PIVOTS as u32
        }) {
            return false;
        }

        // Validate consistency against already-known frames BEFORE mutating any state.
        for b in &hdr.boundaries {
            let base_symbol_seq = hdr
                .window_base_seq
                .wrapping_add(u32::from(b.first_sym_offset))
                .wrapping_sub(u32::from(b.first_shard_idx));
            if let Some(existing) = self.frames.get(&b.frame_id) {
                if existing.frame_byte_len != b.frame_byte_len
                    || existing.data_shards != b.data_shards
                    || existing.base_symbol_seq != base_symbol_seq
                {
                    return false;
                }
            }
        }

        if self
            .highest_symbol_seq_seen
            .is_none_or(|h| is_seq_newer(win_end, h))
        {
            self.highest_symbol_seq_seen = Some(win_end);
        }

        let mut any_frame_active = false;
        for b in &hdr.boundaries {
            if self.frames.contains_key(&b.frame_id) {
                any_frame_active = true;
            }
            if !can_register(b, &self.frames) {
                continue;
            }
            any_frame_active = true;
            let base_symbol_seq = hdr
                .window_base_seq
                .wrapping_add(u32::from(b.first_sym_offset))
                .wrapping_sub(u32::from(b.first_shard_idx));
            if !self.frames.contains_key(&b.frame_id) {
                self.evict_frames_if_full();
            }
            let entry = self.frames.entry(b.frame_id).or_insert_with(|| RlncFrameMeta {
                frame_id: b.frame_id,
                codec: hdr.codec,
                flags: b.frame_flags & !(FLAG_RLNC_REPAIR | FLAG_RLNC_END_OF_FRAME),
                display_index: hdr.display_index,
                rtp_ts_90k: b.rtp_ts_90k,
                frame_byte_len: b.frame_byte_len,
                data_shards: b.data_shards,
                base_symbol_seq,
                cap_delta_10us: 0,
                enc_delta_10us: 0,
                send_ts_ms_low: hdr.send_ts_ms_low,
                session_clock_us: hdr.session_clock_us,
                created_at: now,
                last_packet_at: now,
                highest_shard_seen: usize::from(b.first_shard_idx + u16::from(b.sym_count) - 1),
                received_source_shards: BTreeSet::new(),
                nack_sent_at: None,
                nack_rounds: 0,
                nack_max_scanned: 0,
            });
            entry.last_packet_at = now;
            let boundary_end = usize::from(b.first_shard_idx)
                .saturating_add(usize::from(b.sym_count))
                .saturating_sub(1);
            if boundary_end > entry.highest_shard_seen {
                entry.highest_shard_seen = boundary_end;
            }
        }

        // 若修复包涉及的所有帧均已结束且其窗口尾端已早于 `h - MAX_RLNC_WINDOW`，避免重新写入陈旧非单位行
        if !any_frame_active {
            let stale_for_window = self.highest_symbol_seq_seen.is_some_and(|h| {
                is_seq_newer(h, win_end) && h.wrapping_sub(win_end) > MAX_RLNC_WINDOW as u32
            });
            if stale_for_window && !self.is_symbol_protected_by_pending_frame(win_end) {
                return false;
            }
        }

        // A repair consisting only of solved symbols contributes no new
        // data. Preserve frame registration, timing and boundary updates above.
        if hdr.coeffs.iter().enumerate().all(|(offset, &coefficient)| {
            coefficient == 0 || self.pivots
                .get(&hdr.window_base_seq.wrapping_add(offset as u32))
                .is_some_and(PivotRow::is_unit)
        }) {
            return true;
        }
        self.insert_equation(PivotRow {
            pivot_seq: hdr.window_base_seq,
            base_seq: hdr.window_base_seq,
            coeffs: hdr.coeffs.clone(),
            data: coded_payload.to_vec(),
        });
        true
    }

    fn take_ready_frames(&mut self, now: Instant) -> Vec<(ReconstructedFrame, Vec<usize>, u32)> {
        let mut ready_ids: Vec<u32> = self
            .frames
            .iter()
            .filter_map(|(&fid, meta)| {
                let k = usize::from(meta.data_shards);
                // Until the last symbol is covered by a source or repair, a
                // full prefix scan after each packet is quadratic on large IDRs.
                let last = meta.base_symbol_seq.wrapping_add(k.saturating_sub(1) as u32);
                if self.pivots.len() < k || self.highest_symbol_seq_seen
                    .is_none_or(|highest| is_seq_newer(last, highest))
                {
                    return None;
                }
                let all_solved = (0..k).all(|i| {
                    let sym = meta.base_symbol_seq.wrapping_add(i as u32);
                    self.pivots.get(&sym).is_some_and(PivotRow::is_unit)
                });
                if all_solved {
                    Some(fid)
                } else {
                    None
                }
            })
            .collect();

        // Sort wrap-safely in ascending chronological frame_id order.
        ready_ids.sort_by(|&a, &b| {
            if a == b {
                std::cmp::Ordering::Equal
            } else if is_seq_newer(b, a) {
                std::cmp::Ordering::Less
            } else {
                std::cmp::Ordering::Greater
            }
        });

        let mut out = Vec::with_capacity(ready_ids.len());
        for fid in ready_ids {
            let Some(meta) = self.frames.remove(&fid) else {
                continue;
            };
            let k = usize::from(meta.data_shards);
            let mut full = Vec::with_capacity(meta.frame_byte_len as usize);
            let mut ok = true;
            for i in 0..k {
                let sym = meta.base_symbol_seq.wrapping_add(i as u32);
                let Some(row) = self.pivots.get(&sym) else {
                    ok = false;
                    break;
                };
                let Some(true_len) =
                    rlnc_shard_slice_len(meta.frame_byte_len, meta.data_shards, i as u16)
                else {
                    ok = false;
                    break;
                };
                if row.data.len() < true_len {
                    ok = false;
                    break;
                }
                full.extend_from_slice(&row.data[..true_len]);
            }
            if !ok || full.len() != meta.frame_byte_len as usize {
                continue;
            }
            let missing_data: Vec<usize> = if meta.received_source_shards.len() == k {
                Vec::new()
            } else {
                (0..k)
                    .filter(|i| !meta.received_source_shards.contains(&(*i as u16)))
                    .collect()
            };
            let recovered_shards = missing_data.len() as u32;
            let fec_span_ms = now
                .saturating_duration_since(meta.created_at)
                .as_secs_f32()
                * 1000.0;
            out.push((
                ReconstructedFrame {
                    frame_id: meta.frame_id,
                    codec: meta.codec,
                    display_index: meta.display_index,
                    rtp_ts_90k: meta.rtp_ts_90k,
                    keyframe: meta.is_keyframe(),
                    recovered_by_fec: recovered_shards > 0,
                    data: Bytes::from(full),
                    flags: meta.flags,
                    protocol_v2: true,
                    cap_delta_10us: meta.cap_delta_10us,
                    enc_delta_10us: meta.enc_delta_10us,
                    send_ts_ms_low: meta.send_ts_ms_low,
                    session_clock_us: meta.session_clock_us,
                    fec_span_ms,
                },
                missing_data,
                recovered_shards,
            ));
        }
        if !out.is_empty() || (self.frames.is_empty() && self.pivots.len() > MAX_RLNC_WINDOW + 1) {
            // 有帧提取完成，或无未完成帧但 `pivots` 因迟到分片推进超过滑窗上限时，回收旧 unit pivot 保持稳态内存紧凑
            self.prune_stale_unit_pivots();
        }
        out
    }

    /// Standalone raw RLNC push (decodes any `0x12` frame as soon as full rank is reached, without
    /// reference-chain gating; for full reference-chain + LTR protection, use `FecDecoder`).
    pub fn push_datagram(&mut self, datagram: Bytes, now: Instant) -> Vec<ReconstructedFrame> {
        let is_repair = datagram.len() >= 3 && (datagram[2] & FLAG_RLNC_REPAIR) != 0;
        let ok = if !is_repair {
            let Some((hdr, payload)) = RlncSourceHeader::decode(datagram) else {
                return Vec::new();
            };
            if rlnc_shard_slice_len(hdr.frame_byte_len, hdr.data_shards, hdr.shard_index)
                != Some(payload.len())
            {
                return Vec::new();
            }
            self.ingest_source(hdr, payload, now, true)
        } else {
            let Some((hdr, coded)) = RlncRepairHeader::decode(datagram) else {
                return Vec::new();
            };
            self.ingest_repair(&hdr, coded, now, |_, _| true)
        };
        if !ok {
            return Vec::new();
        }
        self.take_ready_frames(now)
            .into_iter()
            .map(|(f, _, _)| f)
            .collect()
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

        // P#3 arrives completely AFTER REORDER_GRACE (24ms) -> P#2 is evicted, chain breaks, P#3 MUST NOT be emitted!
        let mut need_idr = false;
        for s in s_p3 {
            let out = dec.push_datagram(s, t0 + Duration::from_millis(30));
            assert!(out.completed.is_empty(), "Corrupted dependent P#3 must be suppressed!");
            need_idr |= out.need_idr;
        }
        assert!(need_idr);

        // P#4 also arrives -> must still be suppressed while broken_chain is active!
        for s in s_p4 {
            let out = dec.push_datagram(s, t0 + Duration::from_millis(35));
            assert!(out.completed.is_empty(), "Corrupted dependent P#4 must be suppressed!");
            assert!(out.need_idr);
        }

        // Next IDR KF#5 arrives -> immediately clears broken_chain and emits cleanly!
        let mut recovered = Vec::new();
        for s in s_kf5 {
            recovered.extend(dec.push_datagram(s, t0 + Duration::from_millis(45)).completed);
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
        // Expire past REORDER_GRACE (24ms) -> detects gap, drops deferred P#3, requests IDR!
        let exp = dec.expire(t0 + Duration::from_millis(32));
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
    fn phase2_70ms_rtt_pframe_nack_rescues_before_expire_and_absorbs_micro_reorder() {
        let mut dec = FecDecoder::new();
        dec.set_rtt_ms(70.0);
        let t0 = Instant::now();
        let kf = vec![0x11u8; 6_000];
        let s_kf = encode_frame(
            &kf,
            FrameMeta { codec: 1, display_index: 0, frame_id: 1, rtp_ts_90k: 90, keyframe: true, new_frame: true },
            0.0,
        ).unwrap();
        for s in s_kf {
            let _ = dec.push_datagram(s, t0);
        }
        // Send P#2 (6 shards, 0 parity) missing shard #1 at 70ms RTT:
        let p2 = vec![0x22u8; 6_000];
        let s_p2 = encode_frame(
            &p2,
            FrameMeta { codec: 1, display_index: 0, frame_id: 2, rtp_ts_90k: 180, keyframe: false, new_frame: true },
            0.0,
        ).unwrap();
        let mut nacks = Vec::new();
        for (i, s) in s_p2.iter().enumerate() {
            if i == 1 {
                continue;
            }
            let out = dec.push_datagram(s.clone(), t0 + Duration::from_millis(20));
            nacks.extend(out.nack_requests);
        }
        assert_eq!(nacks.len(), 1, "70ms 5G/IPv6 RTT must emit selective P-frame NACK when tail arrives");
        // Newer P#3 completes while P#2 waits for NACK reply at +95ms (75ms after P#2 start < 116ms grace):
        let p3 = vec![0x33u8; 2_000];
        let s_p3 = encode_frame(
            &p3,
            FrameMeta { codec: 1, display_index: 0, frame_id: 3, rtp_ts_90k: 270, keyframe: false, new_frame: true },
            0.0,
        ).unwrap();
        for s in s_p3 {
            let _ = dec.push_datagram(s, t0 + Duration::from_millis(36));
        }
        let mid_exp = dec.expire(t0 + Duration::from_millis(90));
        assert_eq!(mid_exp.dropped_frames, 0, "P#2 waiting on 70ms NACK must NOT prematurely expire at 70ms");
        // Retransmitted shard #1 arrives at +95ms -> BOTH P#2 and deferred P#3 complete cleanly!
        let rescue = dec.push_datagram(s_p2[1].clone(), t0 + Duration::from_millis(95));
        assert_eq!(rescue.completed.len(), 2);
        assert_eq!(rescue.completed[0].data.as_ref(), p2.as_slice());
        assert_eq!(rescue.completed[1].data.as_ref(), p3.as_slice());
    }

    #[test]
    fn reordered_parity_completes_zero_rtt_without_false_loss() {
        let mut dec = FecDecoder::new();
        dec.set_rtt_ms(2.0);
        let t0 = Instant::now();
        let payload = vec![0x5Au8; 6_000];
        let shards = encode_frame(
            &payload,
            FrameMeta { codec: 1, display_index: 0, frame_id: 1, rtp_ts_90k: 90, keyframe: true, new_frame: true },
            0.20,
        ).unwrap();
        // Shards 0..k-1 are data, k.. are parity. Deliver 0..k-2 + first parity shard BEFORE last data shard!
        let k = 6usize;
        for i in 0..(k - 1) {
            let _ = dec.push_datagram(shards[i].clone(), t0);
        }
        let done = dec.push_datagram(shards[k].clone(), t0 + Duration::from_millis(1));
        assert_eq!(done.completed.len(), 1, "must still reconstruct in 0-RTT via parity");
        assert_eq!(done.fec_recovered_shards, 1);
        assert_eq!(done.confirmed_lost_shards, 0);
        // Late data shard k-1 arrives 2ms later (benign Wi-Fi reordering, NOT packet loss!)
        let _ = dec.push_datagram(shards[k - 1].clone(), t0 + Duration::from_millis(3));
        let exp = dec.expire(t0 + Duration::from_millis(40));
        assert_eq!(exp.confirmed_lost_shards, 0, "reordered shard must NOT be reported as packet loss");

        // Frame #2: shard k-1 is genuinely lost (never arrives) -> MUST report confirmed_lost_shards == 1
        let shards2 = encode_frame(
            &payload,
            FrameMeta { codec: 1, display_index: 0, frame_id: 2, rtp_ts_90k: 180, keyframe: false, new_frame: true },
            0.20,
        ).unwrap();
        for i in 0..(k - 1) {
            let _ = dec.push_datagram(shards2[i].clone(), t0 + Duration::from_millis(50));
        }
        let done2 = dec.push_datagram(shards2[k].clone(), t0 + Duration::from_millis(51));
        assert_eq!(done2.completed.len(), 1);
        // Before 45ms Wi-Fi reorder floor, still not prematurely counted as loss
        let exp2_early = dec.expire(t0 + Duration::from_millis(80));
        assert_eq!(exp2_early.confirmed_lost_shards, 0, "must wait >=45ms Wi-Fi reorder window");
        // After 45ms verify window, genuinely lost shard MUST be confirmed
        let exp2 = dec.expire(t0 + Duration::from_millis(105));
        assert_eq!(exp2.confirmed_lost_shards, 1, "genuinely lost shard must be confirmed after verify window");
    }

    #[test]
    fn b3_high_rtt_ltr_nack_recovers_in_1rtt_and_guards_fallback() {
        let _env_lock = B3_FEC_ENV_LOCK.lock().unwrap();
        let prev = std::env::var("QLINK_DISABLE_LTR").ok();
        std::env::remove_var("QLINK_DISABLE_LTR");
        struct ResetEnv(Option<String>);
        impl Drop for ResetEnv {
            fn drop(&mut self) {
                match &self.0 {
                    Some(v) => std::env::set_var("QLINK_DISABLE_LTR", v),
                    None => std::env::remove_var("QLINK_DISABLE_LTR"),
                }
            }
        }
        let _reset = ResetEnv(prev);

        // 1. 守卫验证：未见关键帧或 rtt_ms == 0 时严禁抑制 need_idr
        let mut dec_guard = FecDecoder::new();
        dec_guard.set_ltr_enabled(true);
        dec_guard.set_rtt_ms(100.0);
        let p_only = encode_frame(
            &vec![0x11u8; 2_500],
            FrameMeta { codec: 1, display_index: 0, frame_id: 2, rtp_ts_90k: 2000, keyframe: false, new_frame: true },
            0.0,
        ).unwrap();
        let p_next = encode_frame(
            &vec![0x22u8; 1_200],
            FrameMeta { codec: 1, display_index: 0, frame_id: 3, rtp_ts_90k: 3500, keyframe: false, new_frame: true },
            0.0,
        ).unwrap();
        let t0 = Instant::now();
        dec_guard.push_datagram(p_only[0].clone(), t0);
        let mut got_idr_no_kf = false;
        for s in &p_next {
            got_idr_no_kf |= dec_guard.push_datagram(s.clone(), t0 + Duration::from_millis(50)).need_idr;
        }
        assert!(got_idr_no_kf, "must fall back to need_idr before first keyframe");

        // 2. 高 RTT (100ms >= 75ms) 1-RTT LTR 局部自愈闭环
        let mut dec = FecDecoder::new();
        dec.set_ltr_enabled(true);
        dec.set_rtt_ms(100.0);
        let s_kf = encode_frame(
            &vec![0xAAu8; 4_000],
            FrameMeta { codec: 1, display_index: 0, frame_id: 1, rtp_ts_90k: 1000, keyframe: true, new_frame: true },
            0.0,
        ).unwrap();
        for s in s_kf {
            let out = dec.push_datagram(s, t0);
            if !out.completed.is_empty() {
                assert!(out.completed[0].keyframe);
            }
        }
        // P#2 丢尾包，P#3 在 reorder_grace (35ms) 后到达触发 P#2 淘汰 -> 必须发出 0x24 LTR-NACK 且不设 need_idr
        let s_p2 = encode_frame(
            &vec![0x22u8; 3_000],
            FrameMeta { codec: 1, display_index: 0, frame_id: 2, rtp_ts_90k: 2500, keyframe: false, new_frame: true },
            0.0,
        ).unwrap();
        dec.push_datagram(s_p2[0].clone(), t0 + Duration::from_millis(5));
        let mut ltr_nacks = Vec::new();
        for s in &p_next {
            let out = dec.push_datagram(s.clone(), t0 + Duration::from_millis(45));
            assert!(!out.need_idr, "LTR path must suppress IDR pulse on first break");
            assert!(out.completed.is_empty());
            ltr_nacks.extend(out.nack_requests);
        }
        assert_eq!(ltr_nacks.len(), 1);
        assert!(ltr_nacks[0].is_ltr_invalidate());
        assert_eq!(ltr_nacks[0].frame_id, 2);

        // 在下限隔离窗 wait_floor = 90ms 内到达的旧链 P#4 必须丢弃
        let s_p4_old = encode_frame(
            &vec![0x44u8; 1_200],
            FrameMeta { codec: 1, display_index: 0, frame_id: 4, rtp_ts_90k: 5000, keyframe: false, new_frame: true },
            0.0,
        ).unwrap();
        for s in s_p4_old {
            let out = dec.push_datagram(s, t0 + Duration::from_millis(80));
            assert!(out.completed.is_empty());
            assert!(!out.need_idr);
        }

        // 超过 wait_floor (t0 + 45ms + 100ms = t0 + 145ms) 到达的 LTR 恢复 P#5 必须成功续接并清除 broken_chain！
        let p5_data = vec![0x55u8; 1_500];
        let s_p5 = encode_frame(
            &p5_data,
            FrameMeta { codec: 1, display_index: 0, frame_id: 5, rtp_ts_90k: 6500, keyframe: false, new_frame: true },
            0.0,
        ).unwrap();
        let mut recovered = Vec::new();
        for s in s_p5 {
            let out = dec.push_datagram(s, t0 + Duration::from_millis(145));
            assert!(!out.need_idr);
            recovered.extend(out.completed);
        }
        assert_eq!(recovered.len(), 1);
        assert_eq!(recovered[0].frame_id, 5);
        assert!(!recovered[0].keyframe);
        assert_eq!(recovered[0].data.as_ref(), p5_data.as_slice());

        // 3. 超时兜底验证：触发二次 LTR 后若截止时间到仍无恢复帧，必须立即退回 need_idr = true
        let s_p6 = encode_frame(
            &vec![0x66u8; 2_500],
            FrameMeta { codec: 1, display_index: 0, frame_id: 6, rtp_ts_90k: 8000, keyframe: false, new_frame: true },
            0.0,
        ).unwrap();
        dec.push_datagram(s_p6[0].clone(), t0 + Duration::from_millis(200));
        let exp_trigger = dec.expire(t0 + Duration::from_millis(330));
        assert!(exp_trigger.nack_requests.iter().any(|n| n.is_ltr_invalidate()));
        assert!(!exp_trigger.need_idr);
        let exp_timeout = dec.expire(t0 + Duration::from_millis(600));
        assert!(exp_timeout.need_idr, "expired LTR recovery window must fall back to need_idr");
    }

    #[test]
    fn b3_ltr_recovery_survives_1frame_udp_reorder_after_wait_floor() {
        let _env_lock = B3_FEC_ENV_LOCK.lock().unwrap();
        let prev = std::env::var("QLINK_DISABLE_LTR").ok();
        std::env::remove_var("QLINK_DISABLE_LTR");
        struct ResetEnv(Option<String>);
        impl Drop for ResetEnv {
            fn drop(&mut self) {
                match &self.0 {
                    Some(v) => std::env::set_var("QLINK_DISABLE_LTR", v),
                    None => std::env::remove_var("QLINK_DISABLE_LTR"),
                }
            }
        }
        let _reset = ResetEnv(prev);

        let mut dec = FecDecoder::new();
        dec.set_ltr_enabled(true);
        dec.set_rtt_ms(100.0);
        let t0 = Instant::now();

        let kf = encode_frame(
            &vec![0xAA; 3000],
            FrameMeta { codec: 1, display_index: 0, frame_id: 1, rtp_ts_90k: 1000, keyframe: true, new_frame: true },
            0.0,
        ).unwrap();
        for s in kf { dec.push_datagram(s, t0); }

        let p2 = encode_frame(
            &vec![0x22; 3000],
            FrameMeta { codec: 1, display_index: 0, frame_id: 2, rtp_ts_90k: 2000, keyframe: false, new_frame: true },
            0.0,
        ).unwrap();
        let p3 = encode_frame(
            &vec![0x33; 1200],
            FrameMeta { codec: 1, display_index: 0, frame_id: 3, rtp_ts_90k: 3000, keyframe: false, new_frame: true },
            0.0,
        ).unwrap();
        dec.push_datagram(p2[0].clone(), t0 + Duration::from_millis(5));
        for s in p3 { dec.push_datagram(s, t0 + Duration::from_millis(45)); }

        let p5 = encode_frame(
            &vec![0x55; 3000],
            FrameMeta { codec: 1, display_index: 0, frame_id: 5, rtp_ts_90k: 5000, keyframe: false, new_frame: true },
            0.0,
        ).unwrap();
        let p6 = encode_frame(
            &vec![0x66; 1200],
            FrameMeta { codec: 1, display_index: 0, frame_id: 6, rtp_ts_90k: 6000, keyframe: false, new_frame: true },
            0.0,
        ).unwrap();
        // P#5 分片 0 先到，随后 P#6 完整先于 P#5 尾片到达（1ms UDP 乱序）
        dec.push_datagram(p5[0].clone(), t0 + Duration::from_millis(143));
        for s in p6 { dec.push_datagram(s, t0 + Duration::from_millis(145)); }
        let mut completed = Vec::new();
        for s in p5.into_iter().skip(1) {
            let out = dec.push_datagram(s, t0 + Duration::from_millis(146));
            assert!(!out.need_idr);
            completed.extend(out.completed.iter().map(|f| f.frame_id));
        }
        assert_eq!(completed, vec![5, 6], "1-frame reorder after wait_floor must recover P#5 & flush P#6");
        assert!(!dec.expire(t0 + Duration::from_millis(280)).need_idr);
    }

    #[test]
    fn b3_ltr_timeout_in_push_datagram_early_return_still_triggers_need_idr() {
        let _env_lock = B3_FEC_ENV_LOCK.lock().unwrap();
        let prev = std::env::var("QLINK_DISABLE_LTR").ok();
        std::env::remove_var("QLINK_DISABLE_LTR");
        struct ResetEnv(Option<String>);
        impl Drop for ResetEnv {
            fn drop(&mut self) {
                match &self.0 {
                    Some(v) => std::env::set_var("QLINK_DISABLE_LTR", v),
                    None => std::env::remove_var("QLINK_DISABLE_LTR"),
                }
            }
        }
        let _reset = ResetEnv(prev);

        let mut dec = FecDecoder::new();
        dec.set_ltr_enabled(true);
        dec.set_rtt_ms(100.0);
        let t0 = Instant::now();

        let kf = encode_frame(
            &vec![0xAA; 3000],
            FrameMeta { codec: 1, display_index: 0, frame_id: 1, rtp_ts_90k: 1000, keyframe: true, new_frame: true },
            0.0,
        ).unwrap();
        for s in &kf { dec.push_datagram(s.clone(), t0); }

        let p2 = encode_frame(
            &vec![0x22; 3000],
            FrameMeta { codec: 1, display_index: 0, frame_id: 2, rtp_ts_90k: 2000, keyframe: false, new_frame: true },
            0.0,
        ).unwrap();
        let p3 = encode_frame(
            &vec![0x33; 1200],
            FrameMeta { codec: 1, display_index: 0, frame_id: 3, rtp_ts_90k: 3000, keyframe: false, new_frame: true },
            0.0,
        ).unwrap();
        dec.push_datagram(p2[0].clone(), t0 + Duration::from_millis(5));
        for s in p3 { dec.push_datagram(s, t0 + Duration::from_millis(45)); }

        // 超过 ltr_recovery_until (45ms + 220ms = 265ms) 时恰好收到一个旧帧早退包（如 kf[0] 重复分片）
        let timeout_out = dec.push_datagram(kf[0].clone(), t0 + Duration::from_millis(300));
        assert!(
            timeout_out.need_idr,
            "push_datagram hitting ltr_recovery_until before early return must emit need_idr immediately"
        );
    }

    #[test]
    fn b3_frame_id_wraparound_u32_max_to_zero_ordering_safe() {
        let mut dec = FecDecoder::new();
        let t0 = Instant::now();

        let p_prev = encode_frame(
            &vec![0x11; 1200],
            FrameMeta { codec: 1, display_index: 0, frame_id: u32::MAX - 1, rtp_ts_90k: 1000, keyframe: true, new_frame: true },
            0.0,
        ).unwrap();
        for s in p_prev { dec.push_datagram(s, t0); }

        let kf_max = encode_frame(
            &vec![0xAA; 3000],
            FrameMeta { codec: 1, display_index: 0, frame_id: u32::MAX, rtp_ts_90k: 2000, keyframe: true, new_frame: true },
            0.0,
        ).unwrap();
        let p0 = encode_frame(
            &vec![0x22; 1200],
            FrameMeta { codec: 1, display_index: 0, frame_id: 0, rtp_ts_90k: 3000, keyframe: false, new_frame: true },
            0.0,
        ).unwrap();

        // KF(u32::MAX) 分片 0 先到，P#0 完整先到（跨 u32::MAX -> 0 边界乱序）
        dec.push_datagram(kf_max[0].clone(), t0 + Duration::from_millis(2));
        for s in p0 {
            let out = dec.push_datagram(s, t0 + Duration::from_millis(4));
            assert!(out.completed.is_empty(), "P#0 must defer behind pending KF(u32::MAX)");
        }
        // KF(u32::MAX) 尾片到达 -> 必须按序先输出 KF(u32::MAX)，再输出 P#0！
        let mut ids = Vec::new();
        for s in kf_max.into_iter().skip(1) {
            let out = dec.push_datagram(s, t0 + Duration::from_millis(6));
            ids.extend(out.completed.iter().map(|f| f.frame_id));
        }
        assert_eq!(ids, vec![u32::MAX, 0], "wraparound u32::MAX -> 0 must preserve [KF, P#0] order");
    }

    static B3_FEC_ENV_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

    #[test]
    fn c2_gf256_arithmetic_and_cauchy_invertibility() {
        // Basic GF(2^8) field axioms under 0x11D
        assert_eq!(gf_mul(0, 123), 0);
        assert_eq!(gf_mul(1, 211), 211);
        for a in 1u8..=255 {
            let inv = gf_inv(a);
            assert_eq!(gf_mul(a, inv), 1, "a={a} inverse failed");
            assert_eq!(gf_div(a, a), 1);
            assert_eq!(gf_div(gf_mul(a, 73), 73), a);
        }
        // Slice multiply-add roundtrip
        let src = [17u8, 0, 255, 128, 42];
        let mut dst = [9u8, 88, 12, 33, 200];
        let orig = dst;
        gf_mul_add_slice(&mut dst, &src, 137);
        assert_ne!(dst, orig);
        gf_mul_add_slice(&mut dst, &src, 137);
        assert_eq!(dst, orig);
    }

    #[test]
    fn c2_rlnc_small_pframes_100_redundancy_converges_8_to_12_pct() {
        let mut enc = SlidingRlncEncoder::new();
        let mut dec = FecDecoder::new();
        let t0 = Instant::now();
        let mut source_pkts = 0usize;
        let mut repair_pkts = 0usize;
        let mut decoded_count = 0usize;

        for fid in 1..=100u32 {
            // k in 1..=4 small P-frames (~900B..4000B under 1066B effective MTU)
            let frame_len = match fid % 4 {
                1 => 900,
                2 => 1900,
                3 => 2900,
                _ => 3900,
            };
            let payload: Vec<u8> = (0..frame_len)
                .map(|i| ((i * 31 + fid as usize) & 0xFF) as u8)
                .collect();
            let ts = t0 + Duration::from_millis((fid as u64) * 8);
            let pkts = enc
                .encode_frame(
                    &payload,
                    FrameMeta {
                        codec: 2,
                        display_index: 0,
                        frame_id: fid,
                        rtp_ts_90k: fid * 750,
                        keyframe: false,
                        new_frame: true,
                    },
                    FrameTelemetryV2 {
                        protocol_v2: true,
                        ..Default::default()
                    },
                    0.10,
                    1200,
                    ts,
                )
                .unwrap();

            for p in pkts {
                assert!(p.len() <= 1200);
                if (p[2] & FLAG_RLNC_REPAIR) != 0 {
                    repair_pkts += 1;
                    // Verify bounded window & boundaries on wire
                    let (rh, _) = RlncRepairHeader::decode(p.clone()).unwrap();
                    assert!(rh.coeffs.len() <= MAX_RLNC_WINDOW);
                    assert!(rh.boundaries.len() <= MAX_RLNC_BOUNDARIES);
                } else {
                    source_pkts += 1;
                }
                let out = dec.push_datagram(p, ts);
                for f in out.completed {
                    decoded_count += 1;
                    assert_eq!(f.frame_id, fid);
                    assert_eq!(f.data.len(), frame_len);
                }
            }
        }
        let redundancy = (repair_pkts as f64) / (source_pkts as f64);
        assert!(
            (0.08..=0.12).contains(&redundancy),
            "100 small P-frames redundancy must converge in 8.0%-12.0%, got {:.2}% ({repair_pkts}/{source_pkts})",
            redundancy * 100.0
        );
        assert_eq!(decoded_count, 100);
    }

    #[test]
    fn c2_rlnc_5pct_loss_plus_markov_burst_recovers_99pct_and_low_broken_chain() {
        let mut enc = SlidingRlncEncoder::new();
        let mut dec = FecDecoder::new();
        dec.set_rtt_ms(20.0);
        let t0 = Instant::now();

        let mut seed: u64 = 0x51A7_C0DE_9001_CAFE;
        let mut next_u64 = || -> u64 {
            seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1);
            seed
        };
        let mut in_bad_state = false;
        let mut sent_pkts = 0usize;
        let mut dropped_pkts = 0usize;
        let mut completed_frames = 0usize;
        let mut broken_chains = 0usize;
        let mut force_next_kf = false;
        let total_frames = 400u32;

        for fid in 1..=total_frames {
            let keyframe = fid % 25 == 1 || force_next_kf;
            force_next_kf = false;
            let frame_len = if keyframe {
                16_000
            } else {
                4_000
            };
            let frame_data: Vec<u8> = (0..frame_len)
                .map(|i| ((i * 19 + fid as usize * 7) & 0xFF) as u8)
                .collect();
            let now = t0 + Duration::from_millis((fid as u64) * 8);
            let pkts = enc
                .encode_frame(
                    &frame_data,
                    FrameMeta {
                        codec: 2,
                        display_index: 0,
                        frame_id: fid,
                        rtp_ts_90k: fid * 750,
                        keyframe,
                        new_frame: true,
                    },
                    FrameTelemetryV2 {
                        protocol_v2: true,
                        ..Default::default()
                    },
                    0.35,
                    1200,
                    now,
                )
                .unwrap();

            for pkt in pkts {
                sent_pkts += 1;
                // Gilbert-Elliott 2-state Markov burst channel (~4.5%-5.5% loss with 2-pkt bursts)
                let r = (next_u64() >> 32) % 1000;
                if in_bad_state {
                    in_bad_state = (next_u64() >> 32) % 1000 >= 780;
                    if r < 850 {
                        dropped_pkts += 1;
                        continue;
                    }
                } else {
                    in_bad_state = (next_u64() >> 32) % 1000 < 22;
                    if r < 20 {
                        dropped_pkts += 1;
                        continue;
                    }
                }
                let out = dec.push_datagram(pkt, now);
                if out.need_idr {
                    broken_chains += 1;
                    force_next_kf = true;
                }
                for f in out.completed {
                    completed_frames += 1;
                    assert!(!f.data.is_empty());
                }
            }
        }
        let exp = dec.expire(t0 + Duration::from_millis((total_frames as u64) * 8 + 150));
        if exp.need_idr {
            broken_chains += 1;
        }
        completed_frames += exp.completed.len();

        let loss_rate = dropped_pkts as f64 / sent_pkts as f64;
        let recovery_rate = completed_frames as f64 / total_frames as f64;
        assert!(
            (0.03..=0.08).contains(&loss_rate),
            "simulated loss sanity check: {loss_rate:.3}"
        );
        assert!(
            recovery_rate >= 0.99,
            "RLNC 5%+Markov burst recovery must be >= 99.0%, got {:.2}% ({completed_frames}/{total_frames})",
            recovery_rate * 100.0
        );
        assert!(
            broken_chains <= 1,
            "broken_chains must be <= 1, got {broken_chains}"
        );
    }

    #[test]
    fn c2_rlnc_10pct_loss_15pct_reorder_recovery_and_0x24_ltr_nack() {
        // Part A: 10% loss + 15% reorder simulation comparing 0x12 RLNC against 0x11 RS-FEC
        let mut seed: u64 = 0xDEAD_BEEF_4242_1234;
        let mut next_u64 = || -> u64 {
            seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1);
            seed
        };

        let mut enc_rlnc = SlidingRlncEncoder::new();
        let mut dec_rlnc = FecDecoder::new();
        dec_rlnc.set_rtt_ms(30.0);
        let mut dec_rs = FecDecoder::new();
        dec_rs.set_rtt_ms(30.0);

        let t0 = Instant::now();
        let total_frames = 300u32;
        let mut rlnc_ok = 0usize;
        let mut rs_ok = 0usize;
        let mut rlnc_force_kf = false;
        let mut rs_force_kf = false;

        for fid in 1..=total_frames {
            let kf_rlnc = fid % 25 == 1 || rlnc_force_kf;
            let kf_rs = fid % 25 == 1 || rs_force_kf;
            rlnc_force_kf = false;
            rs_force_kf = false;

            let frame_len_rlnc = if kf_rlnc { 14_000 } else { 4_000 };
            let frame_len_rs = if kf_rs { 14_000 } else { 4_000 };
            let data_rlnc: Vec<u8> = (0..frame_len_rlnc)
                .map(|i| ((i + fid as usize * 13) & 0xFF) as u8)
                .collect();
            let data_rs: Vec<u8> = (0..frame_len_rs)
                .map(|i| ((i + fid as usize * 13) & 0xFF) as u8)
                .collect();
            let now = t0 + Duration::from_millis((fid as u64) * 8);
            let v2 = FrameTelemetryV2 {
                protocol_v2: true,
                ..Default::default()
            };

            let rlnc_pkts = enc_rlnc
                .encode_frame(
                    &data_rlnc,
                    FrameMeta {
                        codec: 2,
                        display_index: 0,
                        frame_id: fid,
                        rtp_ts_90k: fid * 750,
                        keyframe: kf_rlnc,
                        new_frame: true,
                    },
                    v2,
                    0.25,
                    1200,
                    now,
                )
                .unwrap();
            let rs_pkts = encode_frame_v2(
                &data_rs,
                FrameMeta {
                    codec: 2,
                    display_index: 0,
                    frame_id: fid,
                    rtp_ts_90k: fid * 750,
                    keyframe: kf_rs,
                    new_frame: true,
                },
                v2,
                0.25,
            )
            .unwrap();

            // Shared deterministic channel decisions per packet index
            let apply_channel = |pkts: Vec<Bytes>, rng: &mut dyn FnMut() -> u64| -> Vec<Bytes> {
                let mut kept: Vec<Bytes> = pkts
                    .into_iter()
                    .filter(|_| (rng() >> 32) % 100 >= 10)
                    .collect();
                if kept.len() >= 2 && (rng() >> 32) % 100 < 15 {
                    let n = kept.len();
                    kept.swap(0, n - 1);
                }
                kept
            };

            for p in apply_channel(rlnc_pkts, &mut next_u64) {
                let out = dec_rlnc.push_datagram(p, now);
                if out.need_idr {
                    rlnc_force_kf = true;
                }
                rlnc_ok += out.completed.len();
            }
            for p in apply_channel(rs_pkts, &mut next_u64) {
                let out = dec_rs.push_datagram(p, now);
                if out.need_idr {
                    rs_force_kf = true;
                }
                rs_ok += out.completed.len();
            }
        }
        rlnc_ok += dec_rlnc
            .expire(t0 + Duration::from_millis((total_frames as u64) * 8 + 150))
            .completed
            .len();
        rs_ok += dec_rs
            .expire(t0 + Duration::from_millis((total_frames as u64) * 8 + 150))
            .completed
            .len();

        assert!(
            rlnc_ok > rs_ok && rlnc_ok * 100 >= total_frames as usize * 90,
            "0x12 RLNC ({rlnc_ok}/{total_frames}) must substantially outperform 0x11 RS ({rs_ok}/{total_frames}) under 10% loss + 15% reorder"
        );

        // Part B: Rank deficiency past grace triggers 0x24 NACK_FLAG_INVALIDATE_LTR and resets RLNC window
        let _env_lock = B3_FEC_ENV_LOCK.lock().unwrap();
        let prev_ltr = std::env::var("QLINK_DISABLE_LTR").ok();
        std::env::remove_var("QLINK_DISABLE_LTR");
        struct ResetLtr(Option<String>);
        impl Drop for ResetLtr {
            fn drop(&mut self) {
                match &self.0 {
                    Some(v) => std::env::set_var("QLINK_DISABLE_LTR", v),
                    None => std::env::remove_var("QLINK_DISABLE_LTR"),
                }
            }
        }
        let _reset_ltr = ResetLtr(prev_ltr);

        let mut enc2 = SlidingRlncEncoder::new();
        let mut dec2 = FecDecoder::new();
        dec2.set_ltr_enabled(true);
        dec2.set_rtt_ms(95.0);

        let kf = enc2
            .encode_frame(
                &vec![0xAA; 3_000],
                FrameMeta {
                    codec: 2,
                    display_index: 0,
                    frame_id: 1,
                    rtp_ts_90k: 1000,
                    keyframe: true,
                    new_frame: true,
                },
                FrameTelemetryV2::default(),
                0.20,
                1200,
                t0,
            )
            .unwrap();
        for p in kf {
            dec2.push_datagram(p, t0);
        }

        // Frame #2 loses tail shard (rank deficient) -> Frame #3 arrives past reorder_grace -> 0x24 LTR-NACK!
        let p2 = enc2
            .encode_frame(
                &vec![0x22; 2_500],
                FrameMeta {
                    codec: 2,
                    display_index: 0,
                    frame_id: 2,
                    rtp_ts_90k: 2000,
                    keyframe: false,
                    new_frame: true,
                },
                FrameTelemetryV2::default(),
                0.0,
                1200,
                t0 + Duration::from_millis(8),
            )
            .unwrap();
        dec2.push_datagram(p2[0].clone(), t0 + Duration::from_millis(8));
        assert!(dec2.rlnc.pivot_count() > 0);

        let p3 = enc2
            .encode_frame(
                &vec![0x33; 1_200],
                FrameMeta {
                    codec: 2,
                    display_index: 0,
                    frame_id: 3,
                    rtp_ts_90k: 3000,
                    keyframe: false,
                    new_frame: true,
                },
                FrameTelemetryV2::default(),
                0.0,
                1200,
                t0 + Duration::from_millis(55),
            )
            .unwrap();
        let mut ltr_nacks = Vec::new();
        for p in p3 {
            let out = dec2.push_datagram(p, t0 + Duration::from_millis(55));
            assert!(!out.need_idr, "LTR path must emit 0x24 LTR-NACK instead of IDR");
            ltr_nacks.extend(out.nack_requests);
        }
        assert_eq!(ltr_nacks.len(), 1);
        assert!(ltr_nacks[0].is_ltr_invalidate());
        assert_eq!(ltr_nacks[0].frame_id, 2);
        assert_eq!(
            dec2.rlnc.pivot_count(),
            0,
            "RLNC sliding window pivots must reset on LTR/chain break"
        );
    }

    #[test]
    fn c2_rlnc_malformed_0x12_dropped_and_kill_switch_realtime() {
        let mut dec = FecDecoder::new();
        let now = Instant::now();

        // Fuzz / malformed 0x12 packets must never panic or pollute state
        let malformed = [
            Bytes::from_static(&[MEDIA_VIDEO_RLNC_V1]),
            Bytes::from_static(&[MEDIA_VIDEO_RLNC_V1; 34]),
            Bytes::from_static(&[MEDIA_VIDEO_RLNC_V1, 2, FLAG_RLNC_REPAIR, 0, 0, 0]),
            Bytes::from(vec![MEDIA_VIDEO_RLNC_V1; 200]),
        ];
        for bad in malformed {
            let out = dec.push_datagram(bad, now);
            assert!(out.completed.is_empty());
        }
        assert_eq!(dec.rlnc.pivot_count(), 0);
        assert_eq!(dec.rlnc.frame_count(), 0);

        // Coexistence: 0x11 and 0x12 both decode cleanly on the same FecDecoder instance
        let rs_frame = vec![0x11u8; 2_500];
        let rs_pkts = encode_frame(
            &rs_frame,
            FrameMeta {
                codec: 2,
                display_index: 0,
                frame_id: 1,
                rtp_ts_90k: 1000,
                keyframe: true,
                new_frame: true,
            },
            0.10,
        )
        .unwrap();
        let mut got_rs = None;
        for p in rs_pkts {
            if let Some(f) = dec.push_datagram(p, now).completed.into_iter().next() {
                got_rs = Some(f);
            }
        }
        assert_eq!(got_rs.unwrap().data.as_ref(), rs_frame.as_slice());

        let mut enc = SlidingRlncEncoder::new();
        let rlnc_frame = vec![0x22u8; 2_500];
        let rlnc_pkts = enc
            .encode_frame(
                &rlnc_frame,
                FrameMeta {
                    codec: 2,
                    display_index: 0,
                    frame_id: 2,
                    rtp_ts_90k: 2000,
                    keyframe: false,
                    new_frame: true,
                },
                FrameTelemetryV2::default(),
                0.20,
                1200,
                now + Duration::from_millis(8),
            )
            .unwrap();
        let mut got_rlnc = None;
        for p in rlnc_pkts {
            if let Some(f) = dec
                .push_datagram(p, now + Duration::from_millis(8))
                .completed
                .into_iter()
                .next()
            {
                got_rlnc = Some(f);
            }
        }
        assert_eq!(got_rlnc.unwrap().data.as_ref(), rlnc_frame.as_slice());

        // Real-time QLINK_FEC_MODE=rs_block Kill-Switch verification (zero OnceLock)
        let _env_lock = B3_FEC_ENV_LOCK.lock().unwrap();
        let prev = std::env::var("QLINK_FEC_MODE").ok();
        struct Restore(Option<String>);
        impl Drop for Restore {
            fn drop(&mut self) {
                match &self.0 {
                    Some(v) => std::env::set_var("QLINK_FEC_MODE", v),
                    None => std::env::remove_var("QLINK_FEC_MODE"),
                }
            }
        }
        let _restore = Restore(prev);

        std::env::remove_var("QLINK_FEC_MODE");
        assert!(!is_rlnc_disabled());
        std::env::set_var("QLINK_FEC_MODE", "rs_block");
        assert!(is_rlnc_disabled());
        std::env::set_var("QLINK_FEC_MODE", "RS_BLOCK");
        assert!(is_rlnc_disabled());
        std::env::set_var("QLINK_FEC_MODE", "rlnc");
        assert!(!is_rlnc_disabled());
    }

    #[test]
    fn c2_rlnc_large_keyframes_over_64_shards_loss_and_reorder_decode() {
        let mut enc = SlidingRlncEncoder::new();
        let mut dec = FecDecoder::new();
        let t0 = Instant::now();

        // 1) 96 分片关键帧：将前 16 片置后乱序投递，并丢失 shard_index % 16 == 3 的分片，验证不驱逐/不误拒且修复解码完整
        let kf96_len = 96 * 1066 - 100;
        let kf96: Vec<u8> = (0..kf96_len)
            .map(|i| ((i * 41 + 17) & 0xFF) as u8)
            .collect();
        let pkts96 = enc
            .encode_frame(
                &kf96,
                FrameMeta {
                    codec: 2,
                    display_index: 0,
                    frame_id: 1,
                    rtp_ts_90k: 90_000,
                    keyframe: true,
                    new_frame: true,
                },
                FrameTelemetryV2 {
                    protocol_v2: true,
                    ..Default::default()
                },
                0.25,
                1200,
                t0,
            )
            .unwrap();

        let mut head_src = Vec::new();
        let mut tail_and_repairs = Vec::new();
        let mut data_shards_96 = 0u16;
        for pkt in pkts96 {
            if (pkt[2] & FLAG_RLNC_REPAIR) != 0 {
                tail_and_repairs.push(pkt);
            } else {
                let (hdr, _) = RlncSourceHeader::decode(pkt.clone()).unwrap();
                data_shards_96 = hdr.data_shards;
                if hdr.shard_index % 16 == 3 {
                    // 模拟丢包
                    continue;
                }
                if hdr.shard_index < 16 {
                    head_src.push(pkt);
                } else {
                    tail_and_repairs.push(pkt);
                }
            }
        }
        assert_eq!(data_shards_96, 96);

        let mut decoded96 = None;
        for pkt in tail_and_repairs.into_iter().chain(head_src) {
            let out = dec.push_datagram(pkt, t0);
            if let Some(f) = out.completed.into_iter().next() {
                decoded96 = Some(f);
            }
        }
        let f96 = decoded96.expect("96 分片关键帧在乱序与丢包下必须完整恢复");
        assert_eq!(f96.frame_id, 1);
        assert!(f96.keyframe);
        assert!(f96.recovered_by_fec);
        assert_eq!(f96.data.as_ref(), kf96.as_slice());
        assert!(
            dec.rlnc.pivot_count() <= MAX_RLNC_WINDOW + 1,
            "96 分片关键帧解码后旧 unit pivot 应被紧凑回收，当前={}",
            dec.rlnc.pivot_count()
        );

        // 2) 200 分片关键帧：后半 100..200 先于前半 0..100 到达，并丢失 shard_index % 16 == 5，最后送达修复包
        let kf200_len = 200 * 1066 - 100;
        let kf200: Vec<u8> = (0..kf200_len)
            .map(|i| ((i * 53 + 29) & 0xFF) as u8)
            .collect();
        let t1 = t0 + Duration::from_millis(40);
        let pkts200 = enc
            .encode_frame(
                &kf200,
                FrameMeta {
                    codec: 2,
                    display_index: 0,
                    frame_id: 2,
                    rtp_ts_90k: 93_000,
                    keyframe: true,
                    new_frame: true,
                },
                FrameTelemetryV2 {
                    protocol_v2: true,
                    ..Default::default()
                },
                0.25,
                1200,
                t1,
            )
            .unwrap();

        let mut first_half = Vec::new();
        let mut second_half = Vec::new();
        let mut repairs200 = Vec::new();
        let mut data_shards_200 = 0u16;
        for pkt in pkts200 {
            if (pkt[2] & FLAG_RLNC_REPAIR) != 0 {
                repairs200.push(pkt);
            } else {
                let (hdr, _) = RlncSourceHeader::decode(pkt.clone()).unwrap();
                data_shards_200 = hdr.data_shards;
                if hdr.shard_index % 16 == 5 {
                    continue;
                }
                if hdr.shard_index < 100 {
                    first_half.push(pkt);
                } else {
                    second_half.push(pkt);
                }
            }
        }
        assert_eq!(data_shards_200, 200);

        let mut decoded200 = None;
        for pkt in second_half
            .into_iter()
            .chain(first_half)
            .chain(repairs200)
        {
            let out = dec.push_datagram(pkt, t1);
            if let Some(f) = out.completed.into_iter().next() {
                decoded200 = Some(f);
            }
        }
        let f200 = decoded200.expect("200 分片关键帧在大幅乱序与丢包下必须完整恢复");
        assert_eq!(f200.frame_id, 2);
        assert!(f200.keyframe);
        assert!(f200.recovered_by_fec);
        assert_eq!(f200.data.as_ref(), kf200.as_slice());
        assert!(
            dec.rlnc.pivot_count() <= MAX_RLNC_WINDOW + 1,
            "200 分片关键帧解码后旧 unit pivot 应被紧凑回收，当前={}",
            dec.rlnc.pivot_count()
        );
    }

    #[test]
    fn c2_rlnc_cross_frame_repair_across_over_64_shards() {
        let mut enc = SlidingRlncEncoder::new();
        let mut dec = FecDecoder::new();
        let t0 = Instant::now();

        // Frame 1: 96 分片关键帧，先完整解码并触发旧 pivot 清理，但必须保留末尾 MAX_RLNC_WINDOW 供跨帧消元
        let kf96_len = 96 * 1066 - 100;
        let f1_data: Vec<u8> = (0..kf96_len)
            .map(|i| ((i * 17 + 3) & 0xFF) as u8)
            .collect();
        let f1_pkts = enc
            .encode_frame(
                &f1_data,
                FrameMeta {
                    codec: 2,
                    display_index: 0,
                    frame_id: 1,
                    rtp_ts_90k: 1000,
                    keyframe: true,
                    new_frame: true,
                },
                FrameTelemetryV2 {
                    protocol_v2: true,
                    ..Default::default()
                },
                0.25,
                1200,
                t0,
            )
            .unwrap();
        let mut got_f1 = false;
        for pkt in f1_pkts {
            let out = dec.push_datagram(pkt, t0);
            if let Some(f) = out.completed.into_iter().next() {
                assert_eq!(f.frame_id, 1);
                assert_eq!(f.data.as_ref(), f1_data.as_slice());
                got_f1 = true;
            }
        }
        assert!(got_f1);
        assert!(dec.rlnc.pivot_count() <= MAX_RLNC_WINDOW + 1);

        // Frame 2: 4 分片 P 帧，丢弃第 0 片，并扣留跨帧修复包；验证存在同时覆盖 Frame 1 与 Frame 2 的修复包
        let f2_data: Vec<u8> = (0..4_000).map(|i| ((i * 23 + 11) & 0xFF) as u8).collect();
        let t1 = t0 + Duration::from_millis(4);
        let f2_pkts = enc
            .encode_frame(
                &f2_data,
                FrameMeta {
                    codec: 2,
                    display_index: 0,
                    frame_id: 2,
                    rtp_ts_90k: 2000,
                    keyframe: false,
                    new_frame: true,
                },
                FrameTelemetryV2 {
                    protocol_v2: true,
                    ..Default::default()
                },
                0.25,
                1200,
                t1,
            )
            .unwrap();
        let mut delayed_cross_repairs = Vec::new();
        let mut saw_cross_frame_boundary = false;
        for pkt in f2_pkts {
            if (pkt[2] & FLAG_RLNC_REPAIR) != 0 {
                let (rh, _) = RlncRepairHeader::decode(pkt.clone()).unwrap();
                let has_f1 = rh.boundaries.iter().any(|b| b.frame_id == 1);
                let has_f2 = rh.boundaries.iter().any(|b| b.frame_id == 2);
                if has_f1 && has_f2 {
                    saw_cross_frame_boundary = true;
                }
                delayed_cross_repairs.push(pkt);
            } else {
                let (hdr, _) = RlncSourceHeader::decode(pkt.clone()).unwrap();
                if hdr.shard_index == 0 {
                    continue;
                }
                let out = dec.push_datagram(pkt, t1);
                assert!(out.completed.is_empty());
            }
        }
        assert!(
            saw_cross_frame_boundary,
            "编码器必须生成跨越 Frame 1 (>64 分片) 与 Frame 2 的跨帧修复包"
        );

        // Frame 3: 后续 80 分片 P 帧（跨越 >64 分片）在 Frame 2 修复包抵达前先完成并触发 prune_stale_unit_pivots
        let f3_len = 80 * 1066 - 100;
        let f3_data: Vec<u8> = (0..f3_len)
            .map(|i| ((i * 31 + 5) & 0xFF) as u8)
            .collect();
        let t2 = t0 + Duration::from_millis(8);
        let f3_pkts = enc
            .encode_frame(
                &f3_data,
                FrameMeta {
                    codec: 2,
                    display_index: 0,
                    frame_id: 3,
                    rtp_ts_90k: 3000,
                    keyframe: false,
                    new_frame: true,
                },
                FrameTelemetryV2 {
                    protocol_v2: true,
                    ..Default::default()
                },
                0.0,
                1200,
                t2,
            )
            .unwrap();
        for pkt in f3_pkts {
            let out = dec.push_datagram(pkt, t2);
            // Frame 2 尚在等待跨帧修复包，Frame 3 应被有序暂存
            assert!(out.completed.is_empty());
            assert!(!out.need_idr);
        }

        // Frame 2 的延迟跨帧修复包到达：必须仍能利用 Frame 1 末尾 pivot 消元恢复 Frame 2，并顺次冲刷出 Frame 3
        let t3 = t0 + Duration::from_millis(12);
        let mut completed = Vec::new();
        for pkt in delayed_cross_repairs {
            let out = dec.push_datagram(pkt, t3);
            completed.extend(out.completed);
        }
        assert_eq!(completed.len(), 2, "必须按序输出 Frame 2 与 Frame 3");
        assert_eq!(completed[0].frame_id, 2);
        assert!(completed[0].recovered_by_fec);
        assert_eq!(completed[0].data.as_ref(), f2_data.as_slice());
        assert_eq!(completed[1].frame_id, 3);
        assert_eq!(completed[1].data.as_ref(), f3_data.as_slice());
        assert!(
            dec.rlnc.pivot_count() <= MAX_RLNC_WINDOW + 1,
            "跨帧恢复完成后稳态 pivot 应收敛到滑窗大小以内，当前={}",
            dec.rlnc.pivot_count()
        );
    }

    #[test]
    fn explicit_ltr_flag_blocks_unmarked_pframes_and_recovers_on_flagged_frame() {
        let _env_lock = B3_FEC_ENV_LOCK.lock().unwrap();
        let prev = std::env::var("QLINK_DISABLE_LTR").ok();
        std::env::remove_var("QLINK_DISABLE_LTR");
        struct ResetEnv(Option<String>);
        impl Drop for ResetEnv {
            fn drop(&mut self) {
                match &self.0 {
                    Some(v) => std::env::set_var("QLINK_DISABLE_LTR", v),
                    None => std::env::remove_var("QLINK_DISABLE_LTR"),
                }
            }
        }
        let _reset = ResetEnv(prev);

        let mut dec = FecDecoder::new();
        dec.set_ltr_enabled(true);
        dec.set_require_explicit_ltr_flag(true);
        dec.set_rtt_ms(60.0);
        let t0 = Instant::now();

        let kf = encode_frame(
            &vec![0xAA; 2_400],
            FrameMeta { codec: 1, display_index: 0, frame_id: 1, rtp_ts_90k: 1000, keyframe: true, new_frame: true },
            0.0,
        ).unwrap();
        for s in kf {
            dec.push_datagram(s, t0);
        }

        // Break P#2 by dropping tail shard; P#3 triggers LTR-NACK
        let p2 = encode_frame(
            &vec![0x22; 2_400],
            FrameMeta { codec: 1, display_index: 0, frame_id: 2, rtp_ts_90k: 2000, keyframe: false, new_frame: true },
            0.0,
        ).unwrap();
        let p3 = encode_frame(
            &vec![0x33; 1_000],
            FrameMeta { codec: 1, display_index: 0, frame_id: 3, rtp_ts_90k: 3000, keyframe: false, new_frame: true },
            0.0,
        ).unwrap();
        dec.push_datagram(p2[0].clone(), t0 + Duration::from_millis(5));
        let mut saw_ltr = false;
        for s in p3 {
            let out = dec.push_datagram(s, t0 + Duration::from_millis(45));
            saw_ltr |= out.nack_requests.iter().any(|n| n.is_ltr_invalidate());
        }
        assert!(saw_ltr, "must emit LTR-NACK on first break");

        // Unmarked P#4 arriving AFTER 1 RTT MUST NOT be blindly delivered (prevents 90Hz static freeze!)
        let p4_unmarked = encode_frame(
            &vec![0x44; 1_000],
            FrameMeta { codec: 1, display_index: 0, frame_id: 4, rtp_ts_90k: 4000, keyframe: false, new_frame: true },
            0.0,
        ).unwrap();
        for s in p4_unmarked {
            let out = dec.push_datagram(s, t0 + Duration::from_millis(120));
            assert!(
                out.completed.is_empty(),
                "unmarked P-frame must NEVER clear broken_chain under explicit LTR flag mode"
            );
            assert!(!out.need_idr, "must keep waiting inside LTR deadline instead of thrashing");
        }

        // Explicitly stamped `FLAG_LTR_RECOVERY` P#5 MUST resume cleanly in 1 RTT
        let p5_data = vec![0x55; 1_200];
        let p5_ltr = encode_frame_v2(
            &p5_data,
            FrameMeta { codec: 1, display_index: 0, frame_id: 5, rtp_ts_90k: 5000, keyframe: false, new_frame: true },
            FrameTelemetryV2 {
                protocol_v2: true,
                extra_flags: FLAG_LTR_RECOVERY,
                ..Default::default()
            },
            0.0,
        ).unwrap();
        let mut recovered = Vec::new();
        for s in p5_ltr {
            recovered.extend(dec.push_datagram(s, t0 + Duration::from_millis(130)).completed);
        }
        assert_eq!(recovered.len(), 1);
        assert_eq!(recovered[0].frame_id, 5);
        assert_eq!(recovered[0].data.as_ref(), p5_data.as_slice());
    }

    #[test]
    fn rlnc_keyframe_tail_loss_emits_0x24_nack_for_fast_recovery() {
        let mut enc = SlidingRlncEncoder::new();
        let mut dec = FecDecoder::new();
        dec.set_rtt_ms(20.0);
        let t0 = Instant::now();
        let kf_data: Vec<u8> = (0..18_000).map(|i| (i * 13 & 0xFF) as u8).collect();
        let pkts = enc
            .encode_frame(
                &kf_data,
                FrameMeta {
                    codec: 2,
                    display_index: 0,
                    frame_id: 1,
                    rtp_ts_90k: 1000,
                    keyframe: true,
                    new_frame: true,
                },
                FrameTelemetryV2 {
                    protocol_v2: true,
                    ..Default::default()
                },
                0.0,
                1200,
                t0,
            )
            .unwrap();
        assert!(pkts.len() >= 10);
        // Drop shard #2 and deliver all other source shards
        let dropped = pkts[2].clone();
        let mut nacks = Vec::new();
        for (idx, p) in pkts.into_iter().enumerate() {
            if idx == 2 {
                continue;
            }
            let out = dec.push_datagram(p, t0 + Duration::from_millis(2));
            nacks.extend(out.nack_requests);
        }
        if nacks.is_empty() {
            let exp = dec.expire(t0 + Duration::from_millis(12));
            nacks.extend(exp.nack_requests);
        }
        assert!(
            nacks.iter().any(|n| n.frame_id == 1 && n.is_keyframe() && n.missing_indices().contains(&2)),
            "incomplete 0x12 RLNC keyframe must emit 0x24 NACK for missing shard 2; got {nacks:?}"
        );
        // Retransmitted shard #2 completes the startup IDR immediately!
        let rescued = dec.push_datagram(dropped, t0 + Duration::from_millis(24));
        assert_eq!(rescued.completed.len(), 1);
        assert!(rescued.completed[0].keyframe);
        assert_eq!(rescued.completed[0].data.as_ref(), kf_data.as_slice());
    }

    #[test]
    fn rlnc_large_idr_gt48_shards_tail_loss_recovers_via_tail_parity_and_0x24_nack() {
        let mut enc = SlidingRlncEncoder::new();
        let t0 = Instant::now();
        // ~72 KiB IDR -> ~68 data shards (> 48 and > 4x MAX_RLNC_WINDOW)
        let large_idr: Vec<u8> = (0..72_000).map(|i| ((i * 29 + 3) & 0xFF) as u8).collect();
        let pkts = enc
            .encode_frame(
                &large_idr,
                FrameMeta {
                    codec: 2,
                    display_index: 0,
                    frame_id: 10,
                    rtp_ts_90k: 90_000,
                    keyframe: true,
                    new_frame: true,
                },
                FrameTelemetryV2 {
                    protocol_v2: true,
                    ..Default::default()
                },
                0.15,
                1200,
                t0,
            )
            .unwrap();

        let source_indices: Vec<usize> = pkts
            .iter()
            .enumerate()
            .filter_map(|(i, p)| {
                if (p[2] & FLAG_RLNC_REPAIR) == 0 {
                    Some(i)
                } else {
                    None
                }
            })
            .collect();
        let k = source_indices.len();
        assert!(k > 48, "expected >48 data shards for large IDR, got {k}");

        // Case A: Drop the last 2 tail data shards (k-2, k-1); multi-window tail repair packets
        // must recover the entire large IDR in 0-RTT without needing a NACK.
        let mut dec_zero_rtt = FecDecoder::new();
        dec_zero_rtt.set_rtt_ms(30.0);
        let drop_a = source_indices[k - 2];
        let drop_b = source_indices[k - 1];
        let mut completed_a = None;
        for (i, p) in pkts.iter().enumerate() {
            if i == drop_a || i == drop_b {
                continue;
            }
            let out = dec_zero_rtt.push_datagram(p.clone(), t0 + Duration::from_millis(2));
            if let Some(f) = out.completed.into_iter().next() {
                completed_a = Some(f);
            }
        }
        let frame_a = completed_a.expect("2-shard tail loss on >48-shard IDR must recover via tail parity");
        assert_eq!(frame_a.data.as_ref(), large_idr.as_slice());

        // Case B: Drop 3 shards in window 0 (exceeding its 2 repair packets) AND last 3 tail shards
        // (exceeding tail parity) -> unsolved shards span >48 shards!
        // Decoder must emit timely 0x24 NACKs covering both head & tail without waiting for expire limit.
        let mut dec_nack = FecDecoder::new();
        dec_nack.set_rtt_ms(30.0);
        let drop_h1 = source_indices[1];
        let drop_h2 = source_indices[2];
        let drop_h3 = source_indices[3];
        let drop_t1 = source_indices[k - 3];
        let drop_t2 = source_indices[k - 2];
        let drop_t3 = source_indices[k - 1];
        let dropped_set = [drop_h1, drop_h2, drop_h3, drop_t1, drop_t2, drop_t3];
        let mut nacks = Vec::new();
        for (i, p) in pkts.iter().enumerate() {
            if dropped_set.contains(&i) {
                continue;
            }
            let out = dec_nack.push_datagram(p.clone(), t0 + Duration::from_millis(2));
            nacks.extend(out.nack_requests);
        }
        let mut missing_requested: Vec<u16> = nacks.iter().flat_map(|n| n.missing_indices()).collect();
        missing_requested.sort_unstable();
        missing_requested.dedup();
        assert_eq!(
            missing_requested,
            vec![1, 2, 3, (k - 3) as u16, (k - 2) as u16, (k - 1) as u16],
            "must emit multi-window 0x24 selective NACKs covering >48-shard span immediately on tail repair"
        );
        let mut completed_b = None;
        for idx in dropped_set {
            let out = dec_nack.push_datagram(pkts[idx].clone(), t0 + Duration::from_millis(34));
            if let Some(f) = out.completed.into_iter().next() {
                completed_b = Some(f);
            }
        }
        let frame_b = completed_b.expect("NACKed >48-shard IDR must complete cleanly");
        assert_eq!(frame_b.data.as_ref(), large_idr.as_slice());
    }

    #[test]
    fn recovery_keyframe_supports_75pct_parity_while_pframe_stays_capped_at_50pct() {
        let payload = vec![0xABu8; 16 * 1024];
        let kf_shards = encode_frame_v2_with_mtu(
            &payload,
            FrameMeta {
                codec: 2,
                display_index: 0,
                frame_id: 1,
                rtp_ts_90k: 9000,
                keyframe: true,
                new_frame: true,
            },
            FrameTelemetryV2 {
                protocol_v2: true,
                ..Default::default()
            },
            0.75,
            MAX_SHARD_PAYLOAD,
        )
        .unwrap();
        let (k_kf, m_kf, _) =
            plan_shards_with_cap(payload.len(), 0.75, MAX_SHARD_PAYLOAD, MAX_RECOVERY_PARITY_RATIO);
        assert_eq!(kf_shards.len(), k_kf + m_kf);
        assert!(
            (m_kf as f32) / (k_kf as f32) >= 0.75,
            "emergency keyframe must reach >=75% parity (got {m_kf}/{k_kf})"
        );

        let p_shards = encode_frame_v2_with_mtu(
            &payload,
            FrameMeta {
                codec: 2,
                display_index: 0,
                frame_id: 2,
                rtp_ts_90k: 12000,
                keyframe: false,
                new_frame: true,
            },
            FrameTelemetryV2 {
                protocol_v2: true,
                ..Default::default()
            },
            0.75,
            MAX_SHARD_PAYLOAD,
        )
        .unwrap();
        let (k_p, m_p, _) = plan_shards_with_mtu(payload.len(), 0.75, MAX_SHARD_PAYLOAD);
        assert_eq!(p_shards.len(), k_p + m_p);
        assert!(
            m_p < m_kf,
            "normal P-frame must remain capped at 50% parity ({m_p}) below recovery keyframe ({m_kf})"
        );

        // Drop 40% of shards (10 out of 27) -> 75% parity recovers in 0-RTT!
        let mut dec = FecDecoder::new();
        let t0 = Instant::now();
        let mut recovered = None;
        for (i, s) in kf_shards.into_iter().enumerate() {
            if i < m_kf {
                continue; // Drop `m_kf` consecutive data shards (extreme burst!)
            }
            let out = dec.push_datagram(s, t0);
            if let Some(f) = out.completed.into_iter().next() {
                recovered = Some(f);
            }
        }
        let f = recovered.expect("75% parity keyframe must survive dropping m_kf shards in 0-RTT");
        assert_eq!(f.data.as_ref(), payload.as_slice());
    }

    #[test]
    fn high_rtt_300ms_keyframe_nack_rescues_while_pframe_nack_stays_suppressed() {
        let t0 = Instant::now();
        let mut dec = FecDecoder::new();
        dec.set_rtt_ms(300.0);

        let kf = vec![0x5Au8; 18 * 1024];
        let kf_shards = encode_frame(
            &kf,
            FrameMeta {
                codec: 2,
                display_index: 0,
                frame_id: 1,
                rtp_ts_90k: 9000,
                keyframe: true,
                new_frame: true,
            },
            0.20,
        )
        .unwrap();
        let (k, m, _) = plan_shards_with_cap(kf.len(), 0.20, MAX_SHARD_PAYLOAD, MAX_RECOVERY_PARITY_RATIO);
        // Drop m + 2 data shards so FEC alone is short by 2 shards -> requires NACK rescue at 300ms RTT.
        let drop_count = m + 2;
        let mut nacks = Vec::new();
        for (i, s) in kf_shards.iter().enumerate() {
            if i < drop_count {
                continue;
            }
            let out = dec.push_datagram(s.clone(), t0 + Duration::from_millis(10));
            nacks.extend(out.nack_requests);
        }
        assert_eq!(nacks.len(), 1, "300ms RTT keyframe must emit dedicated NACK");
        assert!(nacks[0].is_keyframe());
        assert!(
            nacks[0].missing_indices().len() >= 3,
            "keyframe NACK with deficit=2 should request extra safety margin shards, got {:?}",
            nacks[0].missing_indices()
        );

        // Cooldown at 300ms RTT must NOT burn round 2 at +50ms before round 1 arrives!
        let early_exp = dec.expire(t0 + Duration::from_millis(60));
        assert!(
            early_exp.nack_requests.is_empty(),
            "keyframe NACK cooldown must scale with RTT (no premature round-2 burn at 60ms)"
        );

        // Round-1 retransmission arrives at +310ms (1 RTT) -> keyframe completes before expiry!
        let mut kf_done = None;
        for idx in nacks[0].missing_indices() {
            let out = dec.push_datagram(kf_shards[idx as usize].clone(), t0 + Duration::from_millis(310));
            if let Some(f) = out.completed.into_iter().next() {
                kf_done = Some(f);
            }
        }
        let f = kf_done.expect("300ms RTT keyframe must complete cleanly via NACK rescue");
        assert_eq!(f.data.len(), kf.len());
        assert_eq!(k + m, kf_shards.len());

        // P-frame at 300ms RTT must STILL suppress NACK (`PFRAME_NACK_MAX_RTT_MS = 75ms`).
        let p2 = vec![0x33u8; 4 * 1024];
        let p2_shards = encode_frame(
            &p2,
            FrameMeta {
                codec: 2,
                display_index: 0,
                frame_id: 2,
                rtp_ts_90k: 12000,
                keyframe: false,
                new_frame: true,
            },
            0.0,
        )
        .unwrap();
        let mut p_nacks = Vec::new();
        for (i, s) in p2_shards.iter().enumerate() {
            if i == 1 {
                continue;
            }
            let out = dec.push_datagram(s.clone(), t0 + Duration::from_millis(340));
            p_nacks.extend(out.nack_requests);
        }
        p_nacks.extend(dec.expire(t0 + Duration::from_millis(355)).nack_requests);
        assert!(p_nacks.is_empty(), "P-frame NACK must stay suppressed at 300ms RTT");
    }

    #[test]
    fn intra_refresh_progressive_recovery_and_timeout_or_repeat_damage_idr_fallback() {
        let t0 = Instant::now();
        let ir_v2 = FrameTelemetryV2 {
            protocol_v2: true,
            extra_flags: FLAG_INTRA_REFRESH,
            ..Default::default()
        };
        let encode_ir = |frame_id: u32, keyframe: bool| {
            encode_frame_v2(
                &vec![frame_id as u8; 3 * 1024],
                FrameMeta {
                    codec: 2,
                    display_index: 0,
                    frame_id,
                    rtp_ts_90k: frame_id * 3000,
                    keyframe,
                    new_frame: true,
                },
                ir_v2,
                0.0,
            )
            .unwrap()
        };

        // Case 1: Light single-frame P-frame loss heals progressively within refresh cycle (0 IDR requested!).
        let mut dec = FecDecoder::new();
        dec.set_intra_refresh_cycle(6, Duration::from_millis(400));
        for s in encode_ir(1, true) {
            let out = dec.push_datagram(s, t0);
            assert!(!out.need_idr);
        }
        assert!(dec.is_stream_intra_refresh());

        // Frame 2 loses shard 1 (light single-frame damage); Frame 3 arrives after reorder grace.
        let f2 = encode_ir(2, false);
        let _ = dec.push_datagram(f2[0].clone(), t0 + Duration::from_millis(16));
        let mut need_idr = false;
        let mut delivered_ids = Vec::new();
        for s in encode_ir(3, false) {
            let out = dec.push_datagram(s, t0 + Duration::from_millis(60));
            need_idr |= out.need_idr;
            delivered_ids.extend(out.completed.iter().map(|f| f.frame_id));
        }
        assert!(!need_idr, "single P-frame loss on FLAG_INTRA_REFRESH stream must not trigger IDR storm");
        assert!(dec.is_intra_refresh_recovering());
        assert_eq!(delivered_ids, vec![3], "Frame 3 must decode progressively without waiting for IDR");

        // Next 5 clean FLAG_INTRA_REFRESH frames (4..=8) complete the 6-frame refresh cycle.
        let mut converged = false;
        for fid in 4..=8u32 {
            for s in encode_ir(fid, false) {
                let out = dec.push_datagram(s, t0 + Duration::from_millis(60 + u64::from(fid) * 16));
                assert!(!out.need_idr);
                converged |= out.intra_refresh_converged;
            }
        }
        assert!(converged, "refresh cycle must report convergence after 6 clean IR frames");
        assert!(!dec.is_intra_refresh_recovering());

        // Case 2: Repeated damage during active refresh cycle immediately escalates to full IDR!
        let f9 = encode_ir(9, false);
        let _ = dec.push_datagram(f9[0].clone(), t0 + Duration::from_millis(250));
        for s in encode_ir(10, false) {
            let out = dec.push_datagram(s, t0 + Duration::from_millis(300));
            assert!(!out.need_idr);
        }
        assert!(dec.is_intra_refresh_recovering());
        let f11 = encode_ir(11, false);
        let _ = dec.push_datagram(f11[0].clone(), t0 + Duration::from_millis(316));
        let mut escalated = false;
        for s in encode_ir(12, false) {
            let out = dec.push_datagram(s, t0 + Duration::from_millis(360));
            escalated |= out.need_idr;
        }
        assert!(escalated, "second damage inside active refresh cycle must fall back to full IDR");
        assert!(!dec.is_intra_refresh_recovering());

        // Case 3: Stalled refresh cycle exceeding timeout falls back to full IDR cleanly!
        let mut dec2 = FecDecoder::new();
        dec2.set_intra_refresh_cycle(10, Duration::from_millis(300));
        for s in encode_ir(1, true) {
            let _ = dec2.push_datagram(s, t0);
        }
        let p2 = encode_ir(2, false);
        let _ = dec2.push_datagram(p2[0].clone(), t0 + Duration::from_millis(16));
        for s in encode_ir(3, false) {
            let out = dec2.push_datagram(s, t0 + Duration::from_millis(60));
            assert!(!out.need_idr);
        }
        assert!(dec2.is_intra_refresh_recovering());
        // Stream stalls past 300ms deadline -> expire() must fall back to full IDR!
        let exp = dec2.expire(t0 + Duration::from_millis(370));
        assert!(exp.need_idr, "stalled intra-refresh past bounded timeout must request full IDR");
        assert!(!dec2.is_intra_refresh_recovering());
    }

    #[test]
    fn plan_shards_with_cap_and_rlnc_handle_non_finite_and_keyframe_recovery_parity() {
        // Non-finite cap/ratio inputs must never panic or yield invalid parity counts.
        let (k1, m1, s1) = plan_shards_with_cap(8 * 1024, f32::NAN, MAX_SHARD_PAYLOAD, f32::NAN);
        assert!(k1 > 0 && m1 == 0 && s1 >= 2 && s1 % 2 == 0);
        let (k2, m2, _) = plan_shards_with_cap(8 * 1024, 0.60, MAX_SHARD_PAYLOAD, f32::NAN);
        let (_, m2_norm, _) =
            plan_shards_with_cap(8 * 1024, 0.60, MAX_SHARD_PAYLOAD, MAX_NORMAL_PARITY_RATIO);
        assert_eq!(m2, m2_norm, "non-finite max_parity_ratio must fall back to MAX_NORMAL_PARITY_RATIO");
        assert!(k2 > 0);
        let (_, m3, _) = plan_shards_with_cap(8 * 1024, f32::INFINITY, MAX_SHARD_PAYLOAD, f32::INFINITY);
        assert_eq!(m3, 0, "non-finite parity_ratio must default to 0.0");

        let t0 = Instant::now();
        let payload = vec![0xABu8; 16 * 1024];
        let v2 = FrameTelemetryV2 {
            protocol_v2: true,
            ..Default::default()
        };

        // RLNC NaN parity_ratio must not panic and emits 0 repair packets.
        let mut enc_nan = SlidingRlncEncoder::new();
        let nan_pkts = enc_nan
            .encode_frame_with_mtu(
                &payload,
                FrameMeta {
                    codec: 2,
                    display_index: 0,
                    frame_id: 1,
                    rtp_ts_90k: 3000,
                    keyframe: true,
                    new_frame: true,
                },
                v2,
                f32::NAN,
                MAX_SHARD_PAYLOAD,
                1450,
                t0,
            )
            .unwrap();
        let nan_repairs = nan_pkts.iter().filter(|p| p[2] & FLAG_RLNC_REPAIR != 0).count();
        assert_eq!(nan_repairs, 0, "NaN parity_ratio in RLNC must emit 0 repair packets");

        // RLNC keyframe with parity_ratio = 0.75 must unlock >50% recovery parity (up to 75%).
        let mut enc_kf = SlidingRlncEncoder::new();
        let kf_pkts = enc_kf
            .encode_frame_with_mtu(
                &payload,
                FrameMeta {
                    codec: 2,
                    display_index: 0,
                    frame_id: 1,
                    rtp_ts_90k: 3000,
                    keyframe: true,
                    new_frame: true,
                },
                v2,
                0.75,
                MAX_SHARD_PAYLOAD,
                1450,
                t0,
            )
            .unwrap();
        let kf_src = kf_pkts.iter().filter(|p| p[2] & FLAG_RLNC_REPAIR == 0).count();
        let kf_rep = kf_pkts.iter().filter(|p| p[2] & FLAG_RLNC_REPAIR != 0).count();
        assert!(
            (kf_rep as f32) / (kf_src as f32) >= 0.70,
            "RLNC keyframe must reach >50% recovery parity (~75%), got {kf_rep}/{kf_src}"
        );

        // Normal P-frame with parity_ratio = 0.75 remains capped at <= 50%.
        let mut enc_p = SlidingRlncEncoder::new();
        let p_pkts = enc_p
            .encode_frame_with_mtu(
                &payload,
                FrameMeta {
                    codec: 2,
                    display_index: 0,
                    frame_id: 2,
                    rtp_ts_90k: 6000,
                    keyframe: false,
                    new_frame: true,
                },
                v2,
                0.75,
                MAX_SHARD_PAYLOAD,
                1450,
                t0,
            )
            .unwrap();
        let p_src = p_pkts.iter().filter(|p| p[2] & FLAG_RLNC_REPAIR == 0).count();
        let p_rep = p_pkts.iter().filter(|p| p[2] & FLAG_RLNC_REPAIR != 0).count();
        assert!(
            p_rep < kf_rep && p_rep <= p_src / 2 + 1,
            "RLNC P-frame must remain capped at 50% ({p_rep}/{p_src}) below keyframe ({kf_rep}/{kf_src})"
        );
    }

    #[test]
    fn intra_refresh_rejects_unseen_prior_gap_and_dependency_drops_accounting_is_exact() {
        let t0 = Instant::now();
        let ir_v2 = FrameTelemetryV2 {
            protocol_v2: true,
            extra_flags: FLAG_INTRA_REFRESH,
            ..Default::default()
        };
        let encode_ir = |frame_id: u32, keyframe: bool| {
            encode_frame_v2(
                &vec![frame_id as u8; 3 * 1024],
                FrameMeta {
                    codec: 2,
                    display_index: 0,
                    frame_id,
                    rtp_ts_90k: frame_id * 3000,
                    keyframe,
                    new_frame: true,
                },
                ir_v2,
                0.0,
            )
            .unwrap()
        };

        // 2-frame gap: frame 2 is 100%-lost (unseen) AND frame 3 is partial; frame 4 arrives complete.
        // Progressive IR MUST reject (`bad_frame_id=3 != last_completed(1)+1`) and request full IDR!
        let mut dec = FecDecoder::new();
        dec.set_intra_refresh_cycle(6, Duration::from_millis(400));
        for s in encode_ir(1, true) {
            let out = dec.push_datagram(s, t0);
            assert!(!out.need_idr);
        }
        let f3 = encode_ir(3, false);
        let _ = dec.push_datagram(f3[0].clone(), t0 + Duration::from_millis(32));
        let mut need_idr = false;
        let mut dep_drops = 0u32;
        let mut total_drops = 0u32;
        for s in encode_ir(4, false) {
            let out = dec.push_datagram(s, t0 + Duration::from_millis(90));
            need_idr |= out.need_idr;
            dep_drops += out.dependency_drops;
            total_drops += out.dropped_frames;
        }
        assert!(
            need_idr,
            "2-frame gap (frame 2 100%-lost + frame 3 partial) must trigger full IDR instead of progressive IR"
        );
        assert!(!dec.is_intra_refresh_recovering());
        assert_eq!(dep_drops, 1, "1 newly completed dependent frame (frame 4) was discarded");
        assert_eq!(
            total_drops - dep_drops,
            1,
            "dropped_frames - dependency_drops must equal evicted incomplete frame count (1)"
        );

        // Non-IR multi-eviction check: 2 evicted incomplete frames (frames 2 & 3) + 1 discarded dependent (frame 4).
        let mut dec2 = FecDecoder::new();
        let plain_v2 = FrameTelemetryV2 {
            protocol_v2: true,
            ..Default::default()
        };
        let encode_plain = |frame_id: u32, keyframe: bool| {
            encode_frame_v2(
                &vec![frame_id as u8; 3 * 1024],
                FrameMeta {
                    codec: 2,
                    display_index: 0,
                    frame_id,
                    rtp_ts_90k: frame_id * 3000,
                    keyframe,
                    new_frame: true,
                },
                plain_v2,
                0.0,
            )
            .unwrap()
        };
        for s in encode_plain(1, true) {
            let _ = dec2.push_datagram(s, t0);
        }
        let p2 = encode_plain(2, false);
        let p3 = encode_plain(3, false);
        let _ = dec2.push_datagram(p2[0].clone(), t0 + Duration::from_millis(16));
        let _ = dec2.push_datagram(p3[0].clone(), t0 + Duration::from_millis(32));
        let mut dep2 = 0u32;
        let mut tot2 = 0u32;
        for s in encode_plain(4, false) {
            let out = dec2.push_datagram(s, t0 + Duration::from_millis(120));
            dep2 += out.dependency_drops;
            tot2 += out.dropped_frames;
        }
        assert_eq!(dep2, 1, "only the 1 newly completed dependent frame counts as dependency_drop");
        assert_eq!(tot2, 3, "2 evicted unreceived frames + 1 dependent discard = 3 total dropped");
        assert_eq!(tot2 - dep2, 2, "net genuine unreceived drops must be 2");
    }
}
