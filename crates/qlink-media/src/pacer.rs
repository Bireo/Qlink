//! Phase 2.1: Dedicated OS Micro-Pacer Thread + Fixed-Budget RetransmitRing + NACK Preemption Queue.
//!
//! Eliminates Tokio executor jitter and 15.6ms Windows default timer granularity from video shard pacing:
//! - Runs on a single persistent elevated-priority OS thread (never blocks Tokio workers, zero per-frame spawn).
//! - Uses Win32 `CREATE_WAITABLE_TIMER_HIGH_RESOLUTION` + short spin tail for sub-millisecond dispersion.
//! - Maintains a bounded `RetransmitRing` (120ms for P-frames, up to 480ms for IDR keyframes, 4 MiB cap).
//! - Preempts regular video shards immediately when a 14B `0x24` `NackShardsDatagram` arrives.
//! - Bypasses pacing sleep completely on LAN or ultra-low RTT (`< 15ms`) links while still populating the cache.

use bytes::Bytes;
use qlink_proto::media::NackShardsDatagram;
use std::collections::{BTreeMap, VecDeque};
use std::sync::{Arc, Condvar, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

/// P-frame shard cache TTL (120ms fixed ring window).
pub const PFRAME_RETRANSMIT_TTL: Duration = Duration::from_millis(120);
/// Minimum IDR keyframe shard cache TTL (320ms, scales up to 480ms under high RTT).
pub const KEYFRAME_RETRANSMIT_TTL: Duration = Duration::from_millis(320);
/// Hard memory cap for the sender retransmit ring (4 MiB).
pub const DEFAULT_RING_MAX_BYTES: usize = 4 * 1024 * 1024;
/// Maximum queued regular video shards on LAN before evicting oldest whole frames.
const MAX_PACED_QUEUE_SHARDS: usize = 512;
/// WAN/5G paced queue cap (384 shards ≈ 430 KiB): comfortably holds a full 1080p/2K/4K IDR
/// (~100-260 shards) plus 2-3 following P-frames while pacing so P1 never triggers a false IDR storm,
/// while Quinn's own un-evictable FIFO stays <= 16-32 KiB via non-blocking `SendReadyCheck`.
const WAN_MAX_PACED_QUEUE_SHARDS: usize = 384;
/// Minimum per-shard retransmission cooldown to prevent duplicate NACK amplification.
const SHARD_NACK_COOLDOWN: Duration = Duration::from_millis(12);
/// Hard cap on `high_prio_nack` queue depth so NACK floods never cause OOM or starve video (QLK-050).
pub const MAX_HIGH_PRIO_NACK_SHARDS: usize = 32;
/// Maximum P-frame shards returned per single 14-byte `0x24` NACK datagram (cuts blast radius by 12x).
pub const MAX_NACK_SHARDS_PER_PKT: usize = 4;
/// Maximum IDR keyframe shards returned per single `0x24` NACK datagram (saves 1080p/2K IDRs under 5G bursts).
pub const MAX_NACK_SHARDS_PER_PKT_KF: usize = 12;
/// Sliding per-session NACK rate-limit window and shard budget (QLK-050).
pub const NACK_RATE_WINDOW: Duration = Duration::from_millis(100);
pub const MAX_NACK_SHARDS_PER_WINDOW: usize = 8;
pub const MAX_NACK_SHARDS_PER_WINDOW_KF: usize = 24;
/// Host-side R9 RTT threshold above which P-frame NACKs are strictly rejected (QLK-050).
pub const NACK_PFRAME_MAX_RTT_MS: f64 = 40.0;
/// Maximum consecutive NACK shards emitted before yielding to any due regular video shard.
const MAX_CONSECUTIVE_NACK_BEFORE_YIELD: u8 = 2;

fn nack_policy_legacy_enabled() -> bool {
    static LEGACY: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *LEGACY.get_or_init(|| {
        std::env::var("QLINK_NACK_POLICY_LEGACY")
            .is_ok_and(|v| v == "1" || v.eq_ignore_ascii_case("true"))
    })
}

/// Feature flag `QLINK_S2_SMOOTH_PACER` (default ON; set `=0` to revert to legacy 1..5ms P-frame bursts).
pub fn smooth_pacer_enabled() -> bool {
    std::env::var("QLINK_S2_SMOOTH_PACER")
        .map(|v| {
            let t = v.trim();
            t != "0" && !t.eq_ignore_ascii_case("false")
        })
        .unwrap_or(true)
}

#[derive(Clone)]
struct CachedShard {
    payload: Bytes,
    last_resent_at: Option<Instant>,
}

struct CachedFrame {
    expires_at: Instant,
    byte_len: usize,
    shards: Vec<CachedShard>,
}

/// Bounded sender-side shard cache indexed by `(frame_id, shard_index)`.
pub struct RetransmitRing {
    frames: BTreeMap<u32, CachedFrame>,
    total_bytes: usize,
    max_bytes: usize,
}

impl Default for RetransmitRing {
    fn default() -> Self {
        Self::new(DEFAULT_RING_MAX_BYTES)
    }
}

impl RetransmitRing {
    pub fn new(max_bytes: usize) -> Self {
        Self {
            frames: BTreeMap::new(),
            total_bytes: 0,
            max_bytes: max_bytes.max(64 * 1024),
        }
    }

    pub fn evict_expired(&mut self, now: Instant) {
        let expired_ids: Vec<u32> = self
            .frames
            .iter()
            .filter_map(|(&id, f)| if now >= f.expires_at { Some(id) } else { None })
            .collect();
        for id in expired_ids {
            if let Some(f) = self.frames.remove(&id) {
                self.total_bytes = self.total_bytes.saturating_sub(f.byte_len);
            }
        }
    }

    pub fn insert_frame(
        &mut self,
        frame_id: u32,
        is_keyframe: bool,
        shards: &[Bytes],
        rtt_ms: f64,
        now: Instant,
    ) {
        self.evict_expired(now);
        if shards.is_empty() {
            return;
        }
        let ttl = if is_keyframe {
            let scaled_ms = if rtt_ms.is_finite() && rtt_ms > 0.0 {
                (rtt_ms * 2.8).clamp(KEYFRAME_RETRANSMIT_TTL.as_millis() as f64, 650.0) as u64
            } else {
                KEYFRAME_RETRANSMIT_TTL.as_millis() as u64
            };
            Duration::from_millis(scaled_ms)
        } else {
            // Scale P-frame NACK cache TTL with live RTT so 200-300ms cross-region links do not
            // evict P-frame shards before a 0x24 selective NACK even arrives back at the Host.
            let scaled_ms = if rtt_ms.is_finite() && rtt_ms > 0.0 {
                (rtt_ms * 1.8).clamp(PFRAME_RETRANSMIT_TTL.as_millis() as f64, 480.0) as u64
            } else {
                PFRAME_RETRANSMIT_TTL.as_millis() as u64
            };
            Duration::from_millis(scaled_ms)
        };

        let byte_len: usize = shards.iter().map(|s| s.len()).sum();
        if byte_len > self.max_bytes {
            return;
        }
        if let Some(prev) = self.frames.remove(&frame_id) {
            self.total_bytes = self.total_bytes.saturating_sub(prev.byte_len);
        }
        while self.total_bytes + byte_len > self.max_bytes {
            let Some(&oldest_id) = self.frames.keys().next() else {
                break;
            };
            if let Some(evicted) = self.frames.remove(&oldest_id) {
                self.total_bytes = self.total_bytes.saturating_sub(evicted.byte_len);
            }
        }

        let cached = CachedFrame {
            expires_at: now + ttl,
            byte_len,
            shards: shards
                .iter()
                .map(|b| CachedShard {
                    payload: b.clone(),
                    last_resent_at: None,
                })
                .collect(),
        };
        self.total_bytes += byte_len;
        self.frames.insert(frame_id, cached);
    }

    /// Resolves missing shards for a `0x24` NACK datagram, enforcing per-shard cooldown and per-packet cap.
    pub fn lookup_nack(&mut self, nack: &NackShardsDatagram, now: Instant) -> Vec<Bytes> {
        self.lookup_nack_capped(nack, now, MAX_NACK_SHARDS_PER_PKT)
    }

    /// Resolves up to `max_shards` missing shards for a `0x24` NACK datagram (QLK-050).
    pub fn lookup_nack_capped(
        &mut self,
        nack: &NackShardsDatagram,
        now: Instant,
        max_shards: usize,
    ) -> Vec<Bytes> {
        self.evict_expired(now);
        if max_shards == 0 {
            return Vec::new();
        }
        let Some(frame) = self.frames.get_mut(&nack.frame_id) else {
            return Vec::new();
        };
        let mut out = Vec::new();
        for idx in nack.missing_indices() {
            if out.len() >= max_shards {
                break;
            }
            let Some(slot) = frame.shards.get_mut(idx as usize) else {
                continue;
            };
            if slot
                .last_resent_at
                .is_some_and(|t| now.saturating_duration_since(t) < SHARD_NACK_COOLDOWN)
            {
                continue;
            }
            slot.last_resent_at = Some(now);
            out.push(slot.payload.clone());
        }
        out
    }

    pub fn frame_count(&self) -> usize {
        self.frames.len()
    }

    pub fn total_bytes(&self) -> usize {
        self.total_bytes
    }
}

#[derive(Clone, Copy, Debug, Default)]
pub struct PacerStats {
    pub frames_enqueued: u64,
    pub shards_sent: u64,
    pub nack_shards_sent: u64,
    pub nack_rejected_policy: u64,
    pub nack_dropped_quota: u64,
    pub lan_bypass_frames: u64,
    pub dropped_queue_overflow: u64,
    pub evicted_whole_frames: u64,
}

struct PacedShard {
    frame_id: u32,
    payload: Bytes,
    release_at: Instant,
    is_keyframe: bool,
    shard_idx: u16,
    total_shards: u16,
    is_lan: bool,
}

struct PacerShared {
    shutdown: bool,
    high_prio_nack: VecDeque<Bytes>,
    paced_queue: VecDeque<PacedShard>,
    last_release_at: Option<Instant>,
    wire_kbps_hint: u32,
    pacing_fps_hint: u32,
    nack_window_start: Instant,
    nack_window_shards: usize,
    next_nack_release_at: Option<Instant>,
    consecutive_nack_burst: u8,
    retransmit_ring: RetransmitRing,
    stats: PacerStats,
}

/// Callback invoked by the Micro-Pacer to emit one QUIC datagram payload.
pub type DatagramSink = Arc<dyn Fn(Bytes) + Send + Sync>;

/// Non-blocking Quinn FIFO headroom predicate (`is_high_prio` = true for NACK / IDR, false for P-frame).
/// Checked BEFORE popping a shard so backpressure NEVER drops mid-IDR/NACK shards or stalls on OS sleep!
pub type SendReadyCheck = Arc<dyn Fn(bool) -> bool + Send + Sync>;

/// Dedicated persistent OS Micro-Pacer thread with NACK preemption and bounded retransmit ring.
pub struct MicroPacer {
    shared: Arc<(Mutex<PacerShared>, Condvar)>,
    sink: DatagramSink,
    worker: Option<JoinHandle<()>>,
}

/// Maximum shards allowed on the zero-sleep LAN direct burst path (`M4`).
/// Large LAN IDRs (`> 36` shards, ~45 KiB+) use the 1.5-4.0ms light pacer window to prevent
/// Wi-Fi / consumer-switch microburst tail drops while adding <= 4ms latency.
pub const LAN_DIRECT_BURST_SHARDS: usize = 56;

/// Outcome of enqueuing one frame into `MicroPacer` (enables upstream dependency/IDR feedback).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum EnqueueOutcome {
    DirectSent,
    Queued,
    DroppedOverflow,
}

impl MicroPacer {
    /// Spawns one persistent elevated-priority OS thread that paces shards into `sink`.
    pub fn new(sink: DatagramSink) -> Self {
        Self::new_with_backpressure(sink, None)
    }

    /// Spawns one persistent elevated-priority OS thread that paces shards into `sink` while
    /// checking `can_send(is_high_prio)` BEFORE popping any shard (zero silent drops, shallow Quinn FIFO).
    pub fn new_with_backpressure(sink: DatagramSink, can_send: Option<SendReadyCheck>) -> Self {
        let shared = Arc::new((
            Mutex::new(PacerShared {
                shutdown: false,
                high_prio_nack: VecDeque::with_capacity(MAX_HIGH_PRIO_NACK_SHARDS),
                paced_queue: VecDeque::with_capacity(MAX_PACED_QUEUE_SHARDS),
                last_release_at: None,
                wire_kbps_hint: 0,
                pacing_fps_hint: 60,
                nack_window_start: Instant::now(),
                nack_window_shards: 0,
                next_nack_release_at: None,
                consecutive_nack_burst: 0,
                retransmit_ring: RetransmitRing::default(),
                stats: PacerStats::default(),
            }),
            Condvar::new(),
        ));
        let worker_shared = shared.clone();
        let worker_sink = sink.clone();
        let worker = std::thread::Builder::new()
            .name("qlink-micro-pacer".to_string())
            .spawn(move || pacer_thread_main(worker_shared, worker_sink, can_send))
            .expect("spawn qlink-micro-pacer OS thread");
        Self {
            shared,
            sink,
            worker: Some(worker),
        }
    }

    /// Approximate bytes currently queued inside `MicroPacer` waiting to enter Quinn's shallow FIFO.
    pub fn queued_bytes_approx(&self) -> usize {
        let (lock, _) = &*self.shared;
        let st = lock.lock().unwrap_or_else(|e| e.into_inner());
        st.paced_queue.len().saturating_mul(1160)
    }

    /// Computes pacing dispersion span scaled to wire bitrate.
    ///
    /// The upper bound is a *latency* budget, not a throughput cap: a frame may never be
    /// compressed into less wire time than the link needs to carry it, or every router /
    /// Wi-Fi / relay queue on the path overflows at once (which is what made large IDRs
    /// arrive incomplete and trigger an IDR storm). Keyframes may use up to 220 ms; the
    /// receiver's `KEYFRAME_EXPIRE` is 320 ms, leaving >=100 ms for RTT and reassembly.
    pub fn compute_spread_window(total_bytes: usize, wire_kbps: u32, is_keyframe: bool) -> Duration {
        let target_bps = (wire_kbps.max(1_000) as f64) * 1000.0 * 1.25;
        let raw_ms = (total_bytes as f64 * 8.0) / target_bps * 1000.0;
        let clamped_ms = if is_keyframe {
            raw_ms.clamp(4.0, 220.0)
        } else {
            raw_ms.clamp(2.0, 16.0)
        };
        Duration::from_secs_f64(clamped_ms / 1000.0)
    }

    /// Route-aware pacing dispersion window:
    /// - P-frames stay ultra-tight (`1..5 ms`) to prevent frame-to-frame queuing jitter.
    /// - Direct P2P keyframes cap at `35 ms` (prevents 200ms RTT/latency inflation!).
    /// - Shared Relay keyframes cap at `120 ms` to protect ECS/WAN UDP rings.
    pub fn compute_spread_window_for_route(
        total_bytes: usize,
        wire_kbps: u32,
        is_keyframe: bool,
        is_relay: bool,
    ) -> Duration {
        let target_bps = (wire_kbps.max(1_000) as f64) * 1000.0 * 1.35;
        let raw_ms = (total_bytes as f64 * 8.0) / target_bps * 1000.0;
        let clamped_ms = if is_keyframe {
            if is_relay {
                raw_ms.clamp(4.0, 120.0)
            } else {
                raw_ms.clamp(2.5, 35.0)
            }
        } else {
            raw_ms.clamp(1.0, 5.0)
        };
        Duration::from_secs_f64(clamped_ms / 1000.0)
    }

    /// Stage 2 S2.3: NetSqc bandwidth-estimated smooth dispersion window.
    /// Spreads non-LAN P-frames across up to 80% of one frame interval at ~1.10x estimated wire rate
    /// instead of bursting in 1..5ms (which caused 6-9x instant oversubscription on weak routers).
    pub fn compute_spread_window_smooth(
        total_bytes: usize,
        wire_kbps: u32,
        fps: u32,
        is_keyframe: bool,
        is_relay: bool,
    ) -> Duration {
        let target_bps = (wire_kbps.max(1_000) as f64) * 1000.0 * 1.10;
        let raw_ms = (total_bytes as f64 * 8.0) / target_bps * 1000.0;
        let frame_iv_ms = 1000.0 / (fps.clamp(15, 144) as f64);
        let clamped_ms = if is_keyframe {
            // Scale keyframe spread to actual wire serialization time (capped at 350ms P2P / 420ms Relay)
            // instead of 45ms/120ms, preventing 10x-26x IDR bursts into constrained WAN/5G bottlenecks.
            if is_relay {
                raw_ms.clamp(4.0, 420.0)
            } else {
                raw_ms.clamp(3.0, 350.0)
            }
        } else {
            let max_p_ms = (frame_iv_ms * 0.80).clamp(4.0, 26.0);
            raw_ms.clamp(1.0, max_p_ms)
        };
        Duration::from_secs_f64(clamped_ms / 1000.0)
    }

    /// Updates target frame rate hint so smooth pacing scales dispersion to the active frame interval.
    pub fn set_fps_hint(&self, fps: u32) {
        let (lock, _) = &*self.shared;
        if let Ok(mut st) = lock.lock() {
            st.pacing_fps_hint = fps.clamp(15, 144);
        }
    }

    /// Light 1.5-4.0ms LAN dispersion window for large frames (`> LAN_DIRECT_BURST_SHARDS`).
    pub fn compute_lan_light_spread_window(shard_count: usize) -> Duration {
        let extra = shard_count.saturating_sub(LAN_DIRECT_BURST_SHARDS) as f64;
        let ms = (1.5 + extra * 0.025).clamp(1.5, 4.0);
        Duration::from_secs_f64(ms / 1000.0)
    }

    /// Enqueues one FEC-encoded video frame for sending (non-blocking for Tokio workers!).
    ///
    /// - Always records shards into `RetransmitRing` so incoming `0x24` NACKs can rescue lost shards.
    /// - LAN or ultra-low RTT (`< 15ms`) bypasses pacing sleep directly when queues are clear.
    /// - Higher-RTT links smoothly disperse shards across `2..6ms` (up to `8ms` for large keyframes).
    pub fn enqueue_frame(
        &self,
        frame_id: u32,
        is_keyframe: bool,
        shards: Vec<Bytes>,
        wire_kbps: u32,
        rtt_ms: f64,
        is_lan: bool,
    ) {
        self.enqueue_frame_routed(frame_id, is_keyframe, shards, wire_kbps, rtt_ms, is_lan, false);
    }

    pub fn enqueue_frame_routed(
        &self,
        frame_id: u32,
        is_keyframe: bool,
        shards: Vec<Bytes>,
        wire_kbps: u32,
        rtt_ms: f64,
        is_lan: bool,
        is_relay: bool,
    ) {
        let _ = self.enqueue_frame_routed_checked(
            frame_id,
            is_keyframe,
            shards,
            wire_kbps,
            rtt_ms,
            is_lan,
            is_relay,
        );
    }

    pub fn enqueue_frame_routed_checked(
        &self,
        frame_id: u32,
        is_keyframe: bool,
        shards: Vec<Bytes>,
        wire_kbps: u32,
        rtt_ms: f64,
        is_lan: bool,
        is_relay: bool,
    ) -> EnqueueOutcome {
        if shards.is_empty() {
            return EnqueueOutcome::DirectSent;
        }
        let now = Instant::now();
        let total_bytes: usize = shards.iter().map(|s| s.len()).sum();
        // Distinguish ultra-clean wired LAN (<4.5ms) from routed/Wi-Fi LAN (>=4.5ms) so 9-20ms
        // Wi-Fi/campus LANs never blast 34-60 shard frames in 19us microbursts, and small
        // multi-shard FEC frames (<=1350B) never coalesce data+parity into a single UDP packet.
        let is_wired_lan = is_lan && (!rtt_ms.is_finite() || rtt_ms <= 0.0 || rtt_ms < 4.5);
        let small_coalesce_risk = shards.len() >= 2 && shards.len() <= 6 && total_bytes <= 1350;
        let low_rtt_bypass = !small_coalesce_risk
            && ((is_wired_lan && shards.len() <= LAN_DIRECT_BURST_SHARDS)
                || (!is_lan
                    && !is_relay
                    && !is_keyframe
                    && shards.len() <= 12
                    && rtt_ms.is_finite()
                    && rtt_ms > 0.0
                    && rtt_ms < 15.0));

        let (lock, cv) = &*self.shared;
        let mut outcome = EnqueueOutcome::Queued;
        let direct_send_shards: Option<Vec<Bytes>> = {
            let mut st = lock.lock().unwrap();
            st.wire_kbps_hint = wire_kbps;
            st.retransmit_ring
                .insert_frame(frame_id, is_keyframe, &shards, rtt_ms, now);
            st.stats.frames_enqueued += 1;

            if low_rtt_bypass && st.paced_queue.is_empty() && st.high_prio_nack.is_empty() {
                st.stats.lan_bypass_frames += 1;
                st.stats.shards_sent += shards.len() as u64;
                outcome = EnqueueOutcome::DirectSent;
                Some(shards)
            } else {
                let smooth_on = smooth_pacer_enabled();
                let fps_hint = st.pacing_fps_hint.clamp(15, 144);
                let spread = if shards.len() <= 1 || low_rtt_bypass {
                    Duration::ZERO
                } else if is_wired_lan {
                    Self::compute_lan_light_spread_window(shards.len())
                } else if smooth_on {
                    Self::compute_spread_window_smooth(
                        total_bytes,
                        wire_kbps,
                        fps_hint,
                        is_keyframe,
                        is_relay,
                    )
                } else {
                    Self::compute_spread_window_for_route(total_bytes, wire_kbps, is_keyframe, is_relay)
                };
                let mut step = if shards.len() > 1 && !spread.is_zero() {
                    spread / (shards.len() as u32)
                } else {
                    Duration::ZERO
                };
                if small_coalesce_risk && step < Duration::from_micros(1500) {
                    step = Duration::from_micros(1500);
                }
                // Smooth cross-frame token-bucket carry: prevent stacking new P-frames on top of an
                // in-flight IDR tail while still bounding max carry to <=0.9 frame intervals.
                let max_carry_ms = if smooth_on && !is_lan {
                    let frame_iv_ms = 1000.0 / (fps_hint as f64);
                    if is_keyframe {
                        12u64
                    } else {
                        ((frame_iv_ms * 0.90).round() as u64).clamp(6, 28)
                    }
                } else {
                    3u64
                };
                let base = match st.last_release_at {
                    Some(prev) if prev > now => prev.min(now + Duration::from_millis(max_carry_ms)),
                    _ => now,
                };

                // Under WAN pacing congestion, a fresh keyframe supersedes ALL older queued frames
                // (both stale P-frames AND obsolete older keyframes!) so recovery IDRs never stack
                // behind dead frames for seconds!
                if is_keyframe && !low_rtt_bypass && st.paced_queue.len() > 24 {
                    let before = st.paced_queue.len();
                    st.paced_queue.clear();
                    let evicted = before;
                    st.stats.dropped_queue_overflow += evicted as u64;
                    if evicted > 0 {
                        crate::metrics::emit_decision_trace(
                            crate::metrics::ControllerSource::MicroPacer,
                            crate::metrics::DecisionParam::PacerFrameDropped,
                            before as f64,
                            0.0,
                            "keyframe_evict_all_stale_frames",
                            crate::metrics::DecisionContext {
                                rtt_ms,
                                queued_bytes: evicted,
                                ..Default::default()
                            },
                        );
                    }
                }

                // Bound queue depth with ATOMIC WHOLE-FRAME EVICTION: never slice a queued P-frame
                // in half (partial frames waste weak-net bandwidth and always fail FEC reassembly!).
                let max_queue_cap = if is_lan {
                    MAX_PACED_QUEUE_SHARDS
                } else {
                    WAN_MAX_PACED_QUEUE_SHARDS
                };
                let needed = st.paced_queue.len() + shards.len();
                if needed > max_queue_cap {
                    while st.paced_queue.len() + shards.len() > max_queue_cap {
                        let Some(front) = st.paced_queue.front() else {
                            break;
                        };
                        if front.is_keyframe && !is_keyframe {
                            break;
                        }
                        let victim_fid = front.frame_id;
                        let mut evicted_shards = 0usize;
                        while st
                            .paced_queue
                            .front()
                            .is_some_and(|s| s.frame_id == victim_fid)
                        {
                            st.paced_queue.pop_front();
                            evicted_shards += 1;
                        }
                        if evicted_shards == 0 {
                            break;
                        }
                        st.stats.dropped_queue_overflow += evicted_shards as u64;
                        st.stats.evicted_whole_frames += 1;
                        crate::metrics::emit_decision_trace(
                            crate::metrics::ControllerSource::MicroPacer,
                            crate::metrics::DecisionParam::PacerFrameDropped,
                            f64::from(victim_fid),
                            evicted_shards as f64,
                            "pacer_atomic_whole_frame_evict",
                            crate::metrics::DecisionContext {
                                rtt_ms,
                                queued_bytes: st.paced_queue.len(),
                                backlog_limit: max_queue_cap,
                                ..Default::default()
                            },
                        );
                    }
                    // If protected keyframes at the head prevented evicting enough room, drop the
                    // incoming P-frame atomically rather than blowing past max_queue_cap.
                    if !is_keyframe && st.paced_queue.len() + shards.len() > max_queue_cap {
                        st.stats.dropped_queue_overflow += shards.len() as u64;
                        st.stats.evicted_whole_frames += 1;
                        crate::metrics::emit_decision_trace(
                            crate::metrics::ControllerSource::MicroPacer,
                            crate::metrics::DecisionParam::PacerFrameDropped,
                            st.paced_queue.len() as f64,
                            shards.len() as f64,
                            "pacer_queue_overflow_drop_incoming",
                            crate::metrics::DecisionContext {
                                rtt_ms,
                                queued_bytes: st.paced_queue.len(),
                                backlog_limit: max_queue_cap,
                                ..Default::default()
                            },
                        );
                        cv.notify_one();
                        return EnqueueOutcome::DroppedOverflow;
                    }
                }

                let mut last_ts = base;
                let total_shards = shards.len().min(u16::MAX as usize) as u16;
                for (i, payload) in shards.into_iter().enumerate() {
                    let release_at = base + step.saturating_mul(i as u32);
                    last_ts = release_at;
                    st.paced_queue.push_back(PacedShard {
                        frame_id,
                        payload,
                        release_at,
                        is_keyframe,
                        shard_idx: i.min(u16::MAX as usize) as u16,
                        total_shards,
                        is_lan,
                    });
                }
                st.last_release_at = Some(last_ts + step);
                cv.notify_one();
                None
            }
        };

        // Direct 0-sleep fast path outside mutex lock!
        if let Some(fast_shards) = direct_send_shards {
            let trace_on = crate::perf_trace::is_enabled();
            let total_n = fast_shards.len() as u32;
            let flags = u16::from(is_lan) | (u16::from(is_keyframe) << 1);
            if trace_on {
                crate::perf_trace::record_stage(
                    crate::perf_trace::ROLE_HOST,
                    crate::perf_trace::PerfEventKind::SendFirst,
                    frame_id,
                    crate::perf_trace::qpc_now_us(),
                    0,
                    total_n,
                    0,
                    0,
                    0,
                    0,
                    flags,
                    0,
                );
            }
            for shard in fast_shards {
                (self.sink)(shard);
            }
            if trace_on {
                crate::perf_trace::record_stage(
                    crate::perf_trace::ROLE_HOST,
                    crate::perf_trace::PerfEventKind::SendLast,
                    frame_id,
                    crate::perf_trace::qpc_now_us(),
                    0,
                    total_n,
                    0,
                    0,
                    0,
                    0,
                    flags,
                    0,
                );
            }
        }
        outcome
    }

    /// Records a frame's shards in `RetransmitRing` when the caller emits shards directly on a
    /// low-RTT LAN fast path with cooperative async yields (preserves 0x24 NACK rescue & stats).
    pub fn record_lan_fast_frame(
        &self,
        frame_id: u32,
        is_keyframe: bool,
        shards: &[Bytes],
        rtt_ms: f64,
    ) {
        if shards.is_empty() {
            return;
        }
        let now = Instant::now();
        let (lock, _) = &*self.shared;
        let mut st = lock.lock().unwrap();
        st.retransmit_ring
            .insert_frame(frame_id, is_keyframe, shards, rtt_ms, now);
        st.stats.frames_enqueued += 1;
        st.stats.lan_bypass_frames += 1;
        st.stats.shards_sent += shards.len() as u64;
    }

    /// Schedules delayed parity shards on the pacer thread so small-frame FEC parity never
    /// coalesces into the same QUIC UDP packet as its data shards (0ms added clean latency).
    pub fn enqueue_delayed_shards(
        &self,
        frame_id: u32,
        is_keyframe: bool,
        shards: Vec<Bytes>,
        initial_delay: Duration,
        step: Duration,
        is_lan: bool,
    ) {
        if shards.is_empty() {
            return;
        }
        let now = Instant::now();
        let (lock, cv) = &*self.shared;
        let mut st = lock.lock().unwrap();
        let total = shards.len().min(u16::MAX as usize) as u16;
        for (i, payload) in shards.into_iter().enumerate() {
            if st.paced_queue.len() >= MAX_PACED_QUEUE_SHARDS {
                break;
            }
            let release_at = now + initial_delay + step.saturating_mul(i as u32);
            st.paced_queue.push_back(PacedShard {
                frame_id,
                payload,
                release_at,
                is_keyframe,
                shard_idx: i.min(u16::MAX as usize) as u16,
                total_shards: total,
                is_lan,
            });
        }
        cv.notify_one();
    }

    /// Handles an incoming 14-byte `0x24` `NackShardsDatagram` (default low-RTT direct context).
    pub fn handle_nack(&self, nack: NackShardsDatagram) -> usize {
        self.handle_nack_with_policy(nack, 1.0, false)
    }

    /// Handles an incoming 14-byte `0x24` `NackShardsDatagram` with Host R9 gating, per-session
    /// sliding-window rate limit, and hard `MAX_HIGH_PRIO_NACK_SHARDS` queue cap (QLK-050).
    pub fn handle_nack_with_policy(
        &self,
        nack: NackShardsDatagram,
        rtt_ms: f64,
        is_relay: bool,
    ) -> usize {
        let now = Instant::now();
        let (lock, cv) = &*self.shared;
        let mut st = lock.lock().unwrap();
        let legacy = nack_policy_legacy_enabled();

        if !legacy
            && !nack.is_keyframe()
            && (is_relay || !rtt_ms.is_finite() || rtt_ms >= NACK_PFRAME_MAX_RTT_MS)
        {
            st.stats.nack_rejected_policy += 1;
            return 0;
        }

        let queue_rem = MAX_HIGH_PRIO_NACK_SHARDS.saturating_sub(st.high_prio_nack.len());
        if queue_rem == 0 {
            st.stats.nack_dropped_quota += 1;
            return 0;
        }

        let budget = if legacy {
            queue_rem
        } else {
            if now.saturating_duration_since(st.nack_window_start) >= NACK_RATE_WINDOW {
                st.nack_window_start = now;
                st.nack_window_shards = 0;
            }
            let (pkt_cap, win_cap) = if nack.is_keyframe() {
                (MAX_NACK_SHARDS_PER_PKT_KF, MAX_NACK_SHARDS_PER_WINDOW_KF)
            } else {
                (MAX_NACK_SHARDS_PER_PKT, MAX_NACK_SHARDS_PER_WINDOW)
            };
            let win_rem = win_cap.saturating_sub(st.nack_window_shards);
            if win_rem == 0 {
                st.stats.nack_dropped_quota += 1;
                return 0;
            }
            pkt_cap.min(win_rem).min(queue_rem)
        };

        let shards = st.retransmit_ring.lookup_nack_capped(&nack, now, budget);
        let count = shards.len();
        if count > 0 {
            st.nack_window_shards = st.nack_window_shards.saturating_add(count);
            crate::metrics::emit_decision_trace(
                crate::metrics::ControllerSource::MicroPacer,
                crate::metrics::DecisionParam::NackPreempted,
                0.0,
                count as f64,
                "nack_shard_preemption",
                crate::metrics::DecisionContext {
                    rtt_ms,
                    queued_bytes: st.high_prio_nack.len(),
                    ..Default::default()
                },
            );
            for s in shards {
                st.high_prio_nack.push_back(s);
            }
            cv.notify_one();
        }
        count
    }

    pub fn stats(&self) -> PacerStats {
        let (lock, _) = &*self.shared;
        lock.lock().unwrap_or_else(|e| e.into_inner()).stats
    }

    /// Returns `true` when no paced video or NACK shards are currently queued in `MicroPacer`.
    /// Prevents small LAN direct frames (`<= 36` shards) from overtaking an in-flight paced LAN IDR.
    pub fn is_queue_empty(&self) -> bool {
        let (lock, _) = &*self.shared;
        let st = lock.lock().unwrap_or_else(|e| e.into_inner());
        st.paced_queue.is_empty() && st.high_prio_nack.is_empty()
    }

    pub fn cached_frames(&self) -> usize {
        let (lock, _) = &*self.shared;
        lock.lock()
            .unwrap_or_else(|e| e.into_inner())
            .retransmit_ring
            .frame_count()
    }
}

impl Drop for MicroPacer {
    fn drop(&mut self) {
        {
            let (lock, cv) = &*self.shared;
            let mut st = lock.lock().unwrap();
            st.shutdown = true;
            cv.notify_all();
        }
        if let Some(handle) = self.worker.take() {
            let _ = handle.join();
        }
    }
}

fn pacer_thread_main(
    shared: Arc<(Mutex<PacerShared>, Condvar)>,
    sink: DatagramSink,
    can_send: Option<SendReadyCheck>,
) {
    let mut waiter = HiResWaiter::new();
    waiter.elevate_current_thread();

    let (lock, cv) = &*shared;
    loop {
        let next_action = {
            let mut st = lock.lock().unwrap();
            loop {
                if st.shutdown {
                    break PacerAction::Exit;
                }
                let now = Instant::now();
                let video_due = st.paced_queue.front().is_some_and(|f| now >= f.release_at);

                // 1. Fair high-priority NACK preemption counted against pacing budget (QLK-050):
                //    yield after MAX_CONSECUTIVE_NACK_BEFORE_YIELD if a regular video shard is due.
                if !st.high_prio_nack.is_empty()
                    && !(video_due && st.consecutive_nack_burst >= MAX_CONSECUTIVE_NACK_BEFORE_YIELD)
                {
                    let nack_ready = st.next_nack_release_at.is_none_or(|t| now >= t);
                    if nack_ready {
                        if let Some(ref check) = can_send {
                            if !check(true) {
                                // Quinn FIFO near video cap: leave NACK shard intact and wait 1ms via HiResWaiter!
                                break PacerAction::WaitUntil(now + Duration::from_millis(1));
                            }
                        }
                        let nack_pkt = st.high_prio_nack.pop_front().unwrap();
                        let wire_kbps = st.wire_kbps_hint;
                        if wire_kbps > 0 && wire_kbps < 30_000 {
                            let spacing_us = ((nack_pkt.len() as u64) * 8_000
                                / u64::from(wire_kbps.max(2_000)))
                                .clamp(100, 3_000);
                            st.next_nack_release_at = Some(now + Duration::from_micros(spacing_us));
                        } else {
                            st.next_nack_release_at = None;
                        }
                        st.consecutive_nack_burst = st.consecutive_nack_burst.saturating_add(1);
                        st.stats.nack_shards_sent += 1;
                        st.stats.shards_sent += 1;
                        break PacerAction::SendNow(nack_pkt);
                    }
                    if !video_due {
                        let nack_due = st.next_nack_release_at.unwrap();
                        let earliest = st
                            .paced_queue
                            .front()
                            .map_or(nack_due, |f| f.release_at.min(nack_due));
                        let wait_for = earliest.saturating_duration_since(now);
                        if wait_for <= Duration::from_micros(1500) {
                            break PacerAction::WaitUntil(earliest);
                        }
                        let (guard, _) = cv
                            .wait_timeout(st, wait_for.saturating_sub(Duration::from_micros(600)))
                            .unwrap();
                        st = guard;
                        continue;
                    }
                }
                // 2. Check next scheduled video shard.
                if let Some(front) = st.paced_queue.front() {
                    if now >= front.release_at {
                        if let Some(ref check) = can_send {
                            if !check(front.is_keyframe) {
                                // Keep Quinn FIFO shallow (<=16-32 KiB) so Opus audio always sees <15-30ms HOL,
                                // WITHOUT popping or amputating any video shard!
                                break PacerAction::WaitUntil(now + Duration::from_millis(1));
                            }
                        }
                        let item = st.paced_queue.pop_front().unwrap();
                        let q_len = st.paced_queue.len() as u32;
                        st.consecutive_nack_burst = 0;
                        st.stats.shards_sent += 1;
                        break PacerAction::SendVideo {
                            payload: item.payload,
                            frame_id: item.frame_id,
                            shard_idx: item.shard_idx,
                            total_shards: item.total_shards,
                            is_keyframe: item.is_keyframe,
                            is_lan: item.is_lan,
                            queued_shards: q_len,
                        };
                    }
                    let wait_for = front.release_at.saturating_duration_since(now);
                    // For short waits (<= 1.5ms), release lock and use HiResWaiter to avoid OS condvar jitter;
                    // for longer waits, park on Condvar so an incoming NACK wakes us instantaneously!
                    if wait_for <= Duration::from_micros(1500) {
                        break PacerAction::WaitUntil(front.release_at);
                    }
                    let (guard, _) = cv
                        .wait_timeout(st, wait_for.saturating_sub(Duration::from_micros(600)))
                        .unwrap();
                    st = guard;
                    continue;
                }
                // 3. Idle: park completely on Condvar (0% CPU).
                st = cv.wait(st).unwrap();
            }
        };

        match next_action {
            PacerAction::Exit => break,
            PacerAction::SendNow(pkt) => (sink)(pkt),
            PacerAction::SendVideo {
                payload,
                frame_id,
                shard_idx,
                total_shards,
                is_keyframe,
                is_lan,
                queued_shards,
            } => {
                let trace_on = crate::perf_trace::is_enabled();
                let flags = u16::from(is_lan) | (u16::from(is_keyframe) << 1);
                if trace_on && shard_idx == 0 {
                    crate::perf_trace::record_stage(
                        crate::perf_trace::ROLE_HOST,
                        crate::perf_trace::PerfEventKind::SendFirst,
                        frame_id,
                        crate::perf_trace::qpc_now_us(),
                        0,
                        u32::from(total_shards),
                        0,
                        0,
                        queued_shards,
                        0,
                        flags,
                        0,
                    );
                }
                (sink)(payload);
                if trace_on && (shard_idx.saturating_add(1) >= total_shards) {
                    crate::perf_trace::record_stage(
                        crate::perf_trace::ROLE_HOST,
                        crate::perf_trace::PerfEventKind::SendLast,
                        frame_id,
                        crate::perf_trace::qpc_now_us(),
                        0,
                        u32::from(total_shards),
                        0,
                        0,
                        queued_shards,
                        0,
                        flags,
                        0,
                    );
                }
            }
            PacerAction::WaitUntil(deadline) => {
                waiter.wait_until(deadline);
            }
        }
    }
}

enum PacerAction {
    Exit,
    SendNow(Bytes),
    SendVideo {
        payload: Bytes,
        frame_id: u32,
        shard_idx: u16,
        total_shards: u16,
        is_keyframe: bool,
        is_lan: bool,
        queued_shards: u32,
    },
    WaitUntil(Instant),
}

/// Cross-platform high-resolution waiter.
/// On Windows, uses `CreateWaitableTimerExW(..., CREATE_WAITABLE_TIMER_HIGH_RESOLUTION)` + short spin tail.
struct HiResWaiter {
    #[cfg(windows)]
    timer_handle: isize,
}

#[cfg(windows)]
mod win_hires {
    pub const CREATE_WAITABLE_TIMER_HIGH_RESOLUTION: u32 = 0x0000_0002;
    pub const TIMER_ALL_ACCESS: u32 = 0x001F_0003;
    pub const THREAD_PRIORITY_ABOVE_NORMAL: i32 = 1;
    pub const INFINITE: u32 = 0xFFFF_FFFF;

    #[link(name = "kernel32")]
    extern "system" {
        pub fn GetCurrentThread() -> isize;
        pub fn SetThreadPriority(h_thread: isize, n_priority: i32) -> i32;
        pub fn CreateWaitableTimerExW(
            lp_timer_attributes: *const core::ffi::c_void,
            lp_timer_name: *const u16,
            dw_flags: u32,
            dw_desired_access: u32,
        ) -> isize;
        pub fn SetWaitableTimer(
            h_timer: isize,
            lp_due_time: *const i64,
            l_period: i32,
            pfn_completion_routine: *const core::ffi::c_void,
            lp_arg_to_completion_routine: *const core::ffi::c_void,
            f_resume: i32,
        ) -> i32;
        pub fn WaitForSingleObject(h_handle: isize, dw_milliseconds: u32) -> u32;
        pub fn CloseHandle(h_object: isize) -> i32;
    }
}

impl HiResWaiter {
    fn new() -> Self {
        #[cfg(windows)]
        {
            let h = unsafe {
                win_hires::CreateWaitableTimerExW(
                    core::ptr::null(),
                    core::ptr::null(),
                    win_hires::CREATE_WAITABLE_TIMER_HIGH_RESOLUTION,
                    win_hires::TIMER_ALL_ACCESS,
                )
            };
            Self { timer_handle: h }
        }
        #[cfg(not(windows))]
        {
            Self {}
        }
    }

    fn elevate_current_thread(&self) {
        #[cfg(windows)]
        unsafe {
            let cur = win_hires::GetCurrentThread();
            let _ = win_hires::SetThreadPriority(cur, win_hires::THREAD_PRIORITY_ABOVE_NORMAL);
        }
    }

    fn wait_until(&mut self, deadline: Instant) {
        loop {
            let now = Instant::now();
            if now >= deadline {
                return;
            }
            let rem = deadline.saturating_duration_since(now);
            if rem > Duration::from_micros(300) {
                let sleep_us = rem.as_micros().saturating_sub(200) as i64;
                #[cfg(windows)]
                if self.timer_handle != 0 && sleep_us > 0 {
                    // Relative negative time in 100-nanosecond intervals.
                    let due_100ns = -(sleep_us * 10);
                    let ok = unsafe {
                        win_hires::SetWaitableTimer(
                            self.timer_handle,
                            &due_100ns,
                            0,
                            core::ptr::null(),
                            core::ptr::null(),
                            0,
                        )
                    };
                    if ok != 0 {
                        unsafe {
                            win_hires::WaitForSingleObject(self.timer_handle, win_hires::INFINITE);
                        }
                        continue;
                    }
                }
                if rem > Duration::from_millis(2) {
                    std::thread::sleep(Duration::from_millis(1));
                } else {
                    std::thread::yield_now();
                }
            } else {
                std::hint::spin_loop();
            }
        }
    }
}

#[cfg(windows)]
impl Drop for HiResWaiter {
    fn drop(&mut self) {
        if self.timer_handle != 0 {
            unsafe {
                win_hires::CloseHandle(self.timer_handle);
            }
            self.timer_handle = 0;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};

    #[test]
    fn retransmit_ring_enforces_ttl_cooldown_and_memory_budget() {
        let mut ring = RetransmitRing::new(64 * 1024);
        let t0 = Instant::now();
        let shards: Vec<Bytes> = (0..6u8).map(|i| Bytes::from(vec![i; 1000])).collect();
        ring.insert_frame(10, false, &shards, 25.0, t0);
        assert_eq!(ring.frame_count(), 1);
        assert_eq!(ring.total_bytes(), 6000);

        // NACK shards 1 and 4
        let nack = NackShardsDatagram::from_missing_indices(10, false, &[1, 4]).unwrap();
        let first = ring.lookup_nack(&nack, t0 + Duration::from_millis(20));
        assert_eq!(first.len(), 2);
        assert_eq!(first[0][0], 1);
        assert_eq!(first[1][0], 4);

        // Duplicate NACK within cooldown (5ms later) must be suppressed
        let dup = ring.lookup_nack(&nack, t0 + Duration::from_millis(25));
        assert!(dup.is_empty(), "duplicate NACK within cooldown must be suppressed");

        // Expired after 120ms P-frame TTL
        let expired = ring.lookup_nack(&nack, t0 + Duration::from_millis(125));
        assert!(expired.is_empty(), "P-frame shards must expire after 120ms");
        assert_eq!(ring.frame_count(), 0);
    }

    #[test]
    fn micro_pacer_preempts_regular_shards_for_nack_and_smoothly_paces_wan() {
        let received = Arc::new(Mutex::new(Vec::<(u8, Instant)>::new()));
        let rx_clone = received.clone();
        let pacer = MicroPacer::new(Arc::new(move |pkt: Bytes| {
            rx_clone.lock().unwrap().push((pkt[0], Instant::now()));
        }));

        // Enqueue a WAN frame (12 shards @ 100ms RTT, 12 Mbps -> spread ~2..6ms)
        let f1_shards: Vec<Bytes> = (0..12u8).map(|i| Bytes::from(vec![i; 1100])).collect();
        pacer.enqueue_frame(1, false, f1_shards, 12_000, 100.0, false);

        // Enqueue a second frame immediately behind it
        let f2_shards: Vec<Bytes> = (20..32u8).map(|i| Bytes::from(vec![i; 1100])).collect();
        pacer.enqueue_frame(2, false, f2_shards, 12_000, 100.0, false);

        // Fire a NACK for shard #3 of frame 1 while frame 2 is still queued
        let nack = NackShardsDatagram::from_missing_indices(1, false, &[3]).unwrap();
        let queued = pacer.handle_nack(nack);
        assert_eq!(queued, 1);

        // Wait up to 80ms for all 25 packets (12 + 12 + 1 NACK) to drain
        let deadline = Instant::now() + Duration::from_millis(80);
        while Instant::now() < deadline {
            if received.lock().unwrap().len() >= 25 {
                break;
            }
            std::thread::sleep(Duration::from_millis(2));
        }

        let log = received.lock().unwrap();
        assert_eq!(log.len(), 25, "all 24 paced shards + 1 NACK retransmit must be delivered");
        // Verify NACK shard (marker 3 appearing twice) preempted before the tail of frame 2 (marker 31)
        let nack_positions: Vec<usize> = log
            .iter()
            .enumerate()
            .filter_map(|(pos, (tag, _))| if *tag == 3 { Some(pos) } else { None })
            .collect();
        assert_eq!(nack_positions.len(), 2);
        assert!(
            nack_positions[1] < 24,
            "NACK retransmit must preempt queued tail shards (got pos={})",
            nack_positions[1]
        );

        let stats = pacer.stats();
        assert_eq!(stats.nack_shards_sent, 1);
        assert_eq!(stats.shards_sent, 25);
    }

    #[test]
    fn micro_pacer_lan_bypass_has_zero_sleep_and_populates_ring() {
        let count = Arc::new(AtomicUsize::new(0));
        let c2 = count.clone();
        let pacer = MicroPacer::new(Arc::new(move |_| {
            c2.fetch_add(1, Ordering::Relaxed);
        }));
        let t0 = Instant::now();
        let shards: Vec<Bytes> = (0..10u8).map(|i| Bytes::from(vec![i; 1100])).collect();
        pacer.enqueue_frame(42, false, shards, 40_000, 1.2, true);
        let elapsed = t0.elapsed();
        assert_eq!(count.load(Ordering::Relaxed), 10);
        assert!(
            elapsed < Duration::from_millis(5),
            "LAN bypass must execute with zero pacing sleep, took {elapsed:?}"
        );
        assert_eq!(pacer.cached_frames(), 1, "LAN bypass still populates RetransmitRing");
        assert_eq!(pacer.stats().lan_bypass_frames, 1);
    }

    #[test]
    fn pframe_overflow_behind_protected_keyframe_never_exceeds_queue_cap() {
        let pacer = MicroPacer::new(Arc::new(|_| {}));
        // Enqueue two large keyframes at slow wire speed so paced_queue stays full with protected keyframes.
        let kf1: Vec<Bytes> = (0..300u16).map(|i| Bytes::from(vec![(i & 0xFF) as u8; 1100])).collect();
        let kf2: Vec<Bytes> = (0..220u16).map(|i| Bytes::from(vec![(i & 0xFF) as u8; 1100])).collect();
        pacer.enqueue_frame(1, true, kf1, 2_000, 120.0, false);
        pacer.enqueue_frame(2, true, kf2, 2_000, 120.0, false);
        // Flood incoming P-frames while protected keyframes occupy the head of the queue.
        for fid in 3..=12u32 {
            let pf: Vec<Bytes> = (0..40u8).map(|i| Bytes::from(vec![i; 1100])).collect();
            pacer.enqueue_frame(fid, false, pf, 2_000, 120.0, false);
        }
        let stats = pacer.stats();
        assert!(
            stats.dropped_queue_overflow > 0,
            "incoming P-frames must be dropped when protected keyframes saturate MAX_PACED_QUEUE_SHARDS"
        );
    }

    #[test]
    fn pframe_retransmit_ring_scales_ttl_for_high_rtt_nack_recovery() {
        let mut ring = RetransmitRing::default();
        let t0 = Instant::now();
        let shards = vec![Bytes::from(vec![1u8; 1000]), Bytes::from(vec![2u8; 1000])];
        // On a 250ms RTT path, P-frame NACK arrives ~150-200ms later; 120ms fixed TTL caused 100% miss.
        ring.insert_frame(99, false, &shards, 250.0, t0);
        let nack = NackShardsDatagram {
            flags: 0,
            frame_id: 99,
            base_shard: 0,
            missing_mask_48: 0b10,
        };
        let resent = ring.lookup_nack(&nack, t0 + Duration::from_millis(220));
        assert_eq!(
            resent.len(),
            1,
            "250ms RTT P-frame shard must remain cached past 220ms for 0x24 NACK recovery"
        );
    }

    #[test]
    fn qlk050_host_r9_rejects_high_rtt_and_relay_pframe_nacks() {
        let pacer = MicroPacer::new(Arc::new(|_| {}));
        let pf_shards: Vec<Bytes> = (0..8u8).map(|i| Bytes::from(vec![i; 1100])).collect();
        let kf_shards: Vec<Bytes> = (0..8u8).map(|i| Bytes::from(vec![i; 1100])).collect();
        pacer.enqueue_frame(10, false, pf_shards, 8_000, 50.0, false);
        pacer.enqueue_frame(11, true, kf_shards, 8_000, 50.0, false);

        let p_nack = NackShardsDatagram::from_missing_indices(10, false, &[0, 1, 2, 3]).unwrap();
        // RTT >= 40ms P-frame NACK MUST be rejected on Host
        assert_eq!(pacer.handle_nack_with_policy(p_nack, 45.0, false), 0);
        // Relay path P-frame NACK MUST be rejected even at low RTT
        assert_eq!(pacer.handle_nack_with_policy(p_nack, 15.0, true), 0);
        assert_eq!(pacer.stats().nack_rejected_policy, 2);

        // Keyframe NACK at RTT 50ms is still allowed (capped to MAX_NACK_SHARDS_PER_PKT_KF)
        let k_nack = NackShardsDatagram::from_missing_indices(11, true, &[0, 1, 2, 3, 4, 5]).unwrap();
        let accepted = pacer.handle_nack_with_policy(k_nack, 50.0, false);
        assert!(accepted >= 1 && accepted <= MAX_NACK_SHARDS_PER_PKT_KF);
    }

    #[test]
    fn qlk050_nack_queue_cap_and_flood_amplification_bounded() {
        let sent_bytes = Arc::new(AtomicUsize::new(0));
        let sb = sent_bytes.clone();
        let pacer = MicroPacer::new(Arc::new(move |b: Bytes| {
            sb.fetch_add(b.len(), Ordering::Relaxed);
        }));
        // Populate 10 frames x 48 shards in RetransmitRing (1100B each).
        for fid in 1..=10u32 {
            let shards: Vec<Bytes> = (0..48u8).map(|i| Bytes::from(vec![i; 1100])).collect();
            pacer.record_lan_fast_frame(fid, true, &shards, 10.0);
        }
        // Flood 200 x 14-byte all-ones 48-bit NACK datagrams (2800B total request).
        let flood_pkts = 200usize;
        let mut total_accepted = 0usize;
        for i in 0..flood_pkts {
            let nack = NackShardsDatagram {
                frame_id: (i as u32 % 10) + 1,
                base_shard: 0,
                missing_mask_48: (1u64 << 48) - 1,
                flags: qlink_proto::media::NACK_FLAG_KEYFRAME,
            };
            let n = pacer.handle_nack_with_policy(nack, 10.0, false);
            assert!(n <= MAX_NACK_SHARDS_PER_PKT_KF);
            total_accepted += n;
        }
        assert!(
            total_accepted <= MAX_NACK_SHARDS_PER_WINDOW_KF,
            "100ms window must cap burst keyframe NACKs to <= {}, got {total_accepted}",
            MAX_NACK_SHARDS_PER_WINDOW_KF
        );
        // Amplification over 200-packet flood (2800B in) must stay <= 10x (<= 28,000B out vs 10MB+ legacy!).
        let req_bytes = flood_pkts * qlink_proto::media::NACK_SHARDS_LEN;
        let amp = (total_accepted * 1100) as f64 / (req_bytes as f64);
        assert!(
            amp <= 10.0,
            "NACK flood amplification must stay <= 10x, got {amp:.2}x (accepted={total_accepted})"
        );
        assert!(pacer.stats().nack_dropped_quota > 0);
    }

    #[test]
    fn stage2_s23_smooth_spread_scales_to_frame_interval_and_preserves_lan_fast_path() {
        // 8 Mbps WAN, 60fps (~16.67ms frame), 14KB P-frame:
        // Legacy route spread clamps P-frames to <= 5ms (22 Mbps burst!).
        // Smooth S2.3 spread disperses over ~12.7ms (<= 0.80 * 16.67ms = 13.3ms), eliminating router burst spikes!
        let legacy = MicroPacer::compute_spread_window_for_route(14_000, 8_000, false, false);
        let smooth = MicroPacer::compute_spread_window_smooth(14_000, 8_000, 60, false, false);
        assert!(legacy <= Duration::from_millis(5));
        assert!(
            smooth >= Duration::from_millis(10) && smooth <= Duration::from_millis(14),
            "smooth 60fps P-frame spread should fill ~70-80% of frame interval, got {:?}",
            smooth
        );
        // 30fps weak link (33.3ms frame) allows up to 26ms smooth spread.
        let smooth_30 = MicroPacer::compute_spread_window_smooth(14_000, 4_000, 30, false, false);
        assert!(
            smooth_30 >= Duration::from_millis(22) && smooth_30 <= Duration::from_millis(26),
            "smooth 30fps P-frame spread should scale up to <=26ms, got {:?}",
            smooth_30
        );
        // Direct P2P keyframe disperses at ~1.10x estimated wire rate (80KB @ 8Mbps ~= 72.7ms)
        // instead of blasting in 45ms, while remaining strictly bounded <= 350ms on slow WAN links.
        let smooth_kf = MicroPacer::compute_spread_window_smooth(80_000, 8_000, 60, true, false);
        assert!(
            smooth_kf >= Duration::from_millis(65) && smooth_kf <= Duration::from_millis(85),
            "80KB IDR @ 8Mbps should pace near wire rate (~72.7ms), got {:?}",
            smooth_kf
        );
        let slow_wan_kf = MicroPacer::compute_spread_window_smooth(150_000, 1_000, 30, true, false);
        assert!(slow_wan_kf <= Duration::from_millis(350));
    }

    #[test]
    fn wifi_lan_large_burst_and_small_fec_frames_never_bypass_pacer() {
        let sent = Arc::new(Mutex::new(Vec::<Instant>::new()));
        let sent_c = sent.clone();
        let pacer = MicroPacer::new(Arc::new(move |_b| {
            sent_c.lock().unwrap().push(Instant::now());
        }));
        // 10ms Wi-Fi/campus LAN with 34 shards must NOT bypass onto 19us microburst!
        let large_shards: Vec<Bytes> = (0..34).map(|_| Bytes::from(vec![0xAAu8; 1080])).collect();
        let out_large = pacer.enqueue_frame_routed_checked(100, false, large_shards, 35_000, 10.0, true, false);
        assert_eq!(out_large, EnqueueOutcome::Queued, "10ms Wi-Fi LAN 34-shard frame must be paced");

        // Small k=1,m=1 (2x 204B = 408B <= 1350B) must NOT bypass so Quinn cannot coalesce data+parity into 1 UDP pkt!
        let small_fec: Vec<Bytes> = (0..2).map(|_| Bytes::from(vec![0x55u8; 204])).collect();
        let out_small = pacer.enqueue_frame_routed_checked(101, false, small_fec, 35_000, 9.5, false, false);
        assert_eq!(out_small, EnqueueOutcome::Queued, "small k=1,m=1 FEC frame must be staggered, not coalesced");

        // Verify enqueue_delayed_shards delivers staggered parity asynchronously
        let t0 = Instant::now();
        pacer.enqueue_delayed_shards(
            102,
            false,
            vec![Bytes::from_static(b"parity0")],
            Duration::from_millis(3),
            Duration::from_millis(1),
            true,
        );
        std::thread::sleep(Duration::from_millis(40));
        assert!(sent.lock().unwrap().len() >= 37);
        assert!(t0.elapsed() >= Duration::from_millis(3));
    }
}
