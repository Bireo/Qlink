//! Adaptive Reed-Solomon FEC framing over QUIC Unreliable Datagrams.
//!
//! Splits each compressed video frame into `K` equal-sized even-byte data shards
//! (<= 1140 bytes each, keeping total datagram <= 1162 bytes < 1200-byte QUIC MTU)
//! and generates `M` parity shards using SIMD-accelerated Reed-Solomon (`reed-solomon-simd`).
//!
//! Receiving ANY `K` shards out of `K + M` reconstructs the full frame in 0 RTT!

use bytes::Bytes;
pub use qlink_proto::media::is_ltr_disabled;
use qlink_proto::media::{NackShardsDatagram, VideoShardHeader, FLAG_KEYFRAME, FLAG_NEW_FRAME};
use std::collections::BTreeMap;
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
    /// Data shards that were reconstructed by parity AND still never arrived after the
    /// UDP reorder verification window (distinguishes genuine packet loss from benign reordering!).
    pub confirmed_lost_shards: u32,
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
    /// RTT-adaptive reorder grace window (24ms on LAN, up to 65ms on WAN/5G P2P).
    reorder_grace: Duration,
    /// Live smoothed RTT in milliseconds (0.0 when unknown).
    rtt_ms: f64,
    /// Recently parity-reconstructed frames waiting briefly to verify whether missing data
    /// shards were genuinely lost or merely arrived 0.1-15ms out-of-order behind a parity shard.
    verify_missing: BTreeMap<u32, (Instant, Vec<usize>)>,
    /// Node B3：是否启用高 RTT 1-RTT LTR 局部参考帧自愈（默认 `false` 保持既有单测 100% 不变）。
    ltr_enabled: bool,
    /// Node B3：是否已至少完整收到过一个 IDR 关键帧（未见首个关键帧前严禁抑制 `need_idr`）。
    has_seen_keyframe: bool,
    /// Node B3：已观测到的最大 `frame_id`（使用 `Option<u32>` 避免 `0` 与回绕边界歧义）。
    highest_frame_id_seen: Option<u32>,
    ltr_last_sent_at: Option<Instant>,
    ltr_sent_at: Option<Instant>,
    ltr_min_frame_id: Option<u32>,
    ltr_recovery_until: Option<Instant>,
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
            rtt_ms: 0.0,
            verify_missing: BTreeMap::new(),
            ltr_enabled: false,
            has_seen_keyframe: false,
            highest_frame_id_seen: None,
            ltr_last_sent_at: None,
            ltr_sent_at: None,
            ltr_min_frame_id: None,
            ltr_recovery_until: None,
        }
    }

    /// Node B3：配置是否启用高 RTT LTR 参考帧局部失效自愈（运行期仍受 `QLINK_DISABLE_LTR` 实时门控）。
    pub fn set_ltr_enabled(&mut self, enabled: bool) {
        self.ltr_enabled = enabled;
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
    pub fn set_rtt_ms(&mut self, rtt_ms: f64) {
        if rtt_ms.is_finite() && rtt_ms >= 0.0 {
            self.rtt_ms = rtt_ms;
            let ms = (rtt_ms * 0.35).clamp(REORDER_GRACE.as_millis() as f64, 65.0) as u64;
            self.reorder_grace = Duration::from_millis(ms);
        }
    }

    fn keyframe_expire_limit(&self) -> Duration {
        if self.rtt_ms > 0.0 {
            // Allow up to 680ms on high-RTT 4G links so large IDR keyframes finish wire+HARQ delivery
            // instead of expiring mid-flight and triggering an infinite IDR death spiral!
            let ms = (self.rtt_ms * 3.0).clamp(KEYFRAME_EXPIRE.as_millis() as f64, 680.0);
            Duration::from_millis(ms as u64)
        } else {
            KEYFRAME_EXPIRE
        }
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
        force_tail_check: bool,
    ) -> Option<NackShardsDatagram> {
        let max_rounds = if rtt_ms < 10.0 { 3 } else { 2 };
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
            // Account for OS timer tick granularity + 4G HARQ jitter + 1.2*RTT so 60-135ms
            // 4G/5G/P2P links can actually fire and complete selective P-frame NACK rescue!
            let p_budget_ms = (rtt_ms * 1.85 + 22.0)
                .max(reorder_grace.as_millis() as f64 + 22.0)
                .clamp(45.0, 250.0);
            if predicted_arrival_ms >= p_budget_ms {
                return None;
            }
        }

        // Decide whether we have concrete evidence of unrecoverable loss beyond FEC parity:
        // Add a small reorder credit so 1-2 packet Wi-Fi/5G UDP micro-reordering never triggers false NACKs.
        let seen_span = assembly.highest_shard_seen + 1;
        let observed_holes = seen_span.saturating_sub(total_received);
        let tail_arrived = assembly.highest_shard_seen + 1 >= k + m;
        let reorder_credit = if rtt_ms >= 30.0 { 2 } else { 1 };
        let holes_exceed_parity = observed_holes > m.saturating_add(reorder_credit);
        let stall_threshold_ms = if rtt_ms < 25.0 { 4 } else { 6 };
        let tail_stalled = force_tail_check
            && now.saturating_duration_since(assembly.last_shard_at)
                >= Duration::from_millis(stall_threshold_ms);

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
        self.deferred_p_frames.clear();
        // Drop all pending non-keyframes; keep any in-flight keyframe so recovery stays instant!
        self.pending.retain(|_, a| a.meta.is_keyframe());
        out.need_idr = true;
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
        self.ltr_sent_at = Some(now);
        self.ltr_last_sent_at = Some(now);
        self.ltr_min_frame_id = self.highest_frame_id_seen;
        let deadline_ms = (self.rtt_ms * 2.2).clamp(150.0, 380.0) as u64;
        self.ltr_recovery_until = Some(now + Duration::from_millis(deadline_ms));
        out.nack_requests
            .push(NackShardsDatagram::for_ltr_invalidate(bad_frame_id));
    }

    fn flush_ready_deferred(&mut self, out: &mut FecOutput) {
        if self.broken_chain {
            self.deferred_p_frames.clear();
            return;
        }
        loop {
            let Some(next_id) = self.oldest_deferred_id() else {
                break;
            };
            if self
                .pending
                .keys()
                .any(|&b| b == next_id || Self::is_frame_id_newer(next_id, b))
            {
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
                    let wait_floor = Duration::from_millis((self.rtt_ms * 0.90).max(12.0) as u64);
                    let elapsed = self
                        .ltr_sent_at
                        .map_or(Duration::ZERO, |t| now.saturating_duration_since(t));
                    let min_fid = self.ltr_min_frame_id.unwrap_or(0);
                    let strictly_after_trigger = Self::is_frame_id_newer(hdr.frame_id, min_fid);
                    if !strictly_after_trigger || elapsed < wait_floor {
                        return out;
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
            if let Some(nack) = Self::maybe_build_nack(entry, now, rtt_ms, reorder_grace, false) {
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
                    self.clear_ltr_pending();
                    self.broken_chain = false;
                    out.need_idr = false;
                    self.last_completed_frame = Some(frame.frame_id);
                    out.completed.push(frame);
                    self.flush_ready_deferred(&mut out);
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
                    out.dropped_frames += evictable_p.len() as u32 + 1;
                    for id in evictable_p {
                        self.pending.remove(&id);
                    }
                    // Reference frame lost -> attempt 1-RTT LTR invalidation or break chain for IDR!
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
                            self.flush_ready_deferred(&mut out);
                            return out;
                        } else {
                            self.clear_ltr_pending();
                            self.break_chain(&mut out);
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
        if self.ltr_recovery_until.is_some_and(|dl| now >= dl) {
            self.clear_ltr_pending();
            self.break_chain(&mut out);
            return out;
        }
        // Flush parity-recovered frames whose missing data shards still never arrived after the
        // reorder verification window -> these are genuine confirmed packet drops!
        let verify_win = Duration::from_millis((self.rtt_ms * 0.5).clamp(18.0, 60.0) as u64);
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
        let kf_expire = self.keyframe_expire_limit();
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
                } else if !keyframe_in_flight
                    && newest_deferred.is_some_and(|d| Self::is_frame_id_newer(d, id))
                {
                    self.pframe_effective_grace(a)
                } else {
                    self.pframe_expire_limit(a)
                };
                if now.saturating_duration_since(a.created_at) >= limit {
                    Some((id, is_kf))
                } else {
                    None
                }
            })
            .collect();

        if !expired.is_empty() {
            let mut max_expired_id: Option<u32> = None;
            for &(id, _) in &expired {
                self.pending.remove(&id);
                out.dropped_frames += 1;
                if max_expired_id.is_none_or(|prev| Self::is_frame_id_newer(id, prev)) {
                    max_expired_id = Some(id);
                }
            }
            // If a newer recovery keyframe is already assembling in `pending`, expiring pre-keyframe
            // P-frames is harmless — do NOT wipe post-keyframe deferred P-frames or trigger a new IDR!
            let newer_kf_in_flight = max_expired_id.is_some_and(|max_id| {
                self.pending
                    .iter()
                    .any(|(&id, a)| Self::is_frame_id_newer(id, max_id) && a.meta.is_keyframe())
            });
            if !newer_kf_in_flight {
                let any_kf_expired = expired.iter().any(|&(_, is_kf)| is_kf);
                let bad_id = expired
                    .iter()
                    .filter(|&&(_, is_kf)| !is_kf)
                    .map(|&(id, _)| id)
                    .find(|&id| {
                        !expired
                            .iter()
                            .filter(|&&(_, is_kf)| !is_kf)
                            .any(|&(other, _)| Self::is_frame_id_newer(id, other))
                    })
                    .unwrap_or(expired[0].0);
                if any_kf_expired {
                    self.clear_ltr_pending();
                    self.break_chain(&mut out);
                } else {
                    self.trigger_ltr_or_break_chain(bad_id, now, &mut out);
                }
            }
            // Still check surviving pending keyframes for tail-loss NACK so a new IDR is rescued immediately.
            let rtt_ms = self.rtt_ms;
            for assembly in self.pending.values_mut() {
                if assembly.meta.is_keyframe() {
                    if let Some(nack) = Self::maybe_build_nack(assembly, now, rtt_ms, grace, true) {
                        out.nack_requests.push(nack);
                    }
                }
            }
            return out;
        }

        // Check surviving pending frames for tail-loss NACK eligibility (R9 time-budget gated).
        let rtt_ms = self.rtt_ms;
        for assembly in self.pending.values_mut() {
            if let Some(nack) = Self::maybe_build_nack(assembly, now, rtt_ms, grace, true) {
                out.nack_requests.push(nack);
            }
        }

        // Also catch total-loss frame_id gaps (all shards of frame N lost in flight so N never entered `pending`):
        // if deferred frame N+1 has waited past reorder_grace, declare the gap lost and request an IDR cleanly.
        if !self.broken_chain {
            let stale_id = self.oldest_deferred_id();
            let stale_gap = stale_id.is_some_and(|id| {
                let arrived_at = self.deferred_p_frames[&id].1;
                !self.is_contiguous_next(id)
                    && !self
                        .pending
                        .keys()
                        .any(|&p| Self::is_frame_id_newer(id, p))
                    && now.saturating_duration_since(arrived_at) >= grace
            });
            if stale_gap {
                let bad_id = self
                    .last_completed_frame
                    .map(|l| l.wrapping_add(1))
                    .unwrap_or_else(|| stale_id.unwrap_or(0));
                out.dropped_frames += 1;
                self.trigger_ltr_or_break_chain(bad_id, now, &mut out);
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
        let exp2 = dec.expire(t0 + Duration::from_millis(90));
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
}
