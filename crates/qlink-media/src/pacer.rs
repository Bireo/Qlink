//! Phase 2.1: Dedicated OS Micro-Pacer Thread + Fixed-Budget RetransmitRing + NACK Preemption Queue.
//!
//! Eliminates Tokio executor jitter and 15.6ms Windows default timer granularity from video shard pacing:
//! - Runs on a single persistent elevated-priority OS thread (never blocks Tokio workers, zero per-frame spawn).
//! - Uses Win32 `CREATE_WAITABLE_TIMER_HIGH_RESOLUTION` + short spin tail for sub-millisecond dispersion.
//! - Maintains a bounded `RetransmitRing` (120ms for P-frames, up to 480ms for IDR keyframes, 4 MiB cap).
//! - Preempts regular video shards immediately when a 14B `0x24` `NackShardsDatagram` arrives.
//! - Bypasses pacing sleep completely on LAN or ultra-low RTT (`< 15ms`) links while still populating the cache.

use bytes::{Bytes, BytesMut};
use qlink_proto::media::{
    NackShardsDatagram, RlncSourceHeader, FLAG_RLNC_REPAIR, MEDIA_VIDEO_RLNC_V1,
    MEDIA_VIDEO_SHARD_V2, RLNC_REPAIR_PREFIX_LEN, RLNC_SOURCE_HEADER_LEN,
};
use std::collections::{BTreeMap, HashMap, VecDeque};
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

/// P-frame shard cache TTL (120ms fixed ring window).
pub const PFRAME_RETRANSMIT_TTL: Duration = Duration::from_millis(120);
/// Minimum IDR keyframe shard cache TTL (320ms, scales up to 480ms under high RTT).
pub const KEYFRAME_RETRANSMIT_TTL: Duration = Duration::from_millis(320);
/// Hard memory cap for the sender retransmit ring (4 MiB).
pub const DEFAULT_RING_MAX_BYTES: usize = 4 * 1024 * 1024;
/// Maximum queued regular video shards before dropping stale tail shards (3072 shards ~= 3.5 MiB,
/// preventing PC-to-PC 4K/60M IDRs + 22% RS-FEC + back-to-back motion P-frames from overflowing!).
const MAX_PACED_QUEUE_SHARDS: usize = 3072;
/// Minimum per-shard retransmission cooldown to prevent duplicate NACK amplification.
const SHARD_NACK_COOLDOWN: Duration = Duration::from_millis(12);
/// Independent repair-queue limits. The retransmit cache does not bound repeated Bytes clones.
const MAX_REPAIR_QUEUE_SHARDS: usize = 512;
const MAX_REPAIR_QUEUE_BYTES: usize = 512 * 1024;
/// Bound time spent *locally* awaiting a repair handoff. Also obey the original cache TTL;
/// neither is a claim that the receiver can still present this shard.
const MAX_PFRAME_REPAIR_WAIT: Duration = Duration::from_millis(45);
const MAX_KEYFRAME_REPAIR_WAIT: Duration = Duration::from_millis(160);
/// Keep urgent repair preemption, but when ordinary video is ready service it after this burst.
const MAX_CONSECUTIVE_REPAIR_SHARDS: u8 = 4;
/// Guard rail on repair-only offered load, not a replacement for the shared QUIC congestion controller.
const REPAIR_BUDGET_SHARE: f64 = 0.25;
const REPAIR_MIN_BURST_BYTES: f64 = 8.0 * 1024.0;
const REPAIR_MAX_BURST_BYTES: f64 = 64.0 * 1024.0;
const REPAIR_DEFAULT_WIRE_KBPS: u32 = 12_000;

#[derive(Clone, Copy, Debug, Hash, PartialEq, Eq)]
struct RepairKey {
    frame_id: u32,
    generation: u64,
    shard_index: u16,
}

struct QueuedRepair {
    key: RepairKey,
    payload: Bytes,
    enqueued_at: Instant,
    deadline: Instant,
    is_keyframe: bool,
}


#[derive(Clone)]
struct CachedShard {
    payload: Bytes,
    last_resent_at: Option<Instant>,
}

struct CachedFrame {
    generation: u64,
    is_keyframe: bool,
    expires_at: Instant,
    byte_len: usize,
    shards: Vec<Option<CachedShard>>,
}

/// Bounded sender-side shard cache indexed by `(frame_id, shard_index)`.
pub struct RetransmitRing {
    frames: BTreeMap<u32, CachedFrame>,
    total_bytes: usize,
    max_bytes: usize,
    next_generation: u64,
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
            next_generation: 0,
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
                (rtt_ms * 2.8).clamp(KEYFRAME_RETRANSMIT_TTL.as_millis() as f64, 950.0) as u64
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

        let (slots, byte_len) =
            if shards.first().and_then(|b| b.first()).copied() == Some(MEDIA_VIDEO_RLNC_V1) {
                // `0x12` RLNC streams interleave `FLAG_RLNC_REPAIR` packets among source shards;
                // index strictly by `RlncSourceHeader::shard_index` so `0x24` NACK never mis-indexes.
                let mut slots: Vec<Option<CachedShard>> = Vec::new();
                let mut total = 0usize;
                for b in shards {
                    let Some((hdr, _)) = RlncSourceHeader::decode(b.clone()) else {
                        continue;
                    };
                    if hdr.frame_id != frame_id {
                        continue;
                    }
                    let k = usize::from(hdr.data_shards);
                    let idx = usize::from(hdr.shard_index);
                    if k == 0 || idx >= k {
                        continue;
                    }
                    if slots.len() < k {
                        slots.resize(k, None);
                    }
                    if slots[idx].is_none() {
                        total += b.len();
                        slots[idx] = Some(CachedShard {
                            payload: b.clone(),
                            last_resent_at: None,
                        });
                    }
                }
                (slots, total)
            } else {
                let total: usize = shards.iter().map(|s| s.len()).sum();
                let slots = shards
                    .iter()
                    .map(|b| {
                        Some(CachedShard {
                            payload: b.clone(),
                            last_resent_at: None,
                        })
                    })
                    .collect();
                (slots, total)
            };

        if byte_len == 0 || byte_len > self.max_bytes {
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

        self.next_generation = self.next_generation.wrapping_add(1);
        let cached = CachedFrame {
            generation: self.next_generation,
            is_keyframe,
            expires_at: now + ttl,
            byte_len,
            shards: slots,
        };
        self.total_bytes += byte_len;
        self.frames.insert(frame_id, cached);
    }

    /// Resolve without consuming the cooldown: a queued repair may be rejected, expire, or
    /// be superseded before the transport callback runs.
    fn repair_candidates(&mut self, nack: &NackShardsDatagram, now: Instant) -> Vec<QueuedRepair> {
        self.evict_expired(now);
        let Some(frame) = self.frames.get(&nack.frame_id) else {
            return Vec::new();
        };
        let wait = if frame.is_keyframe { MAX_KEYFRAME_REPAIR_WAIT } else { MAX_PFRAME_REPAIR_WAIT };
        let deadline = frame.expires_at.min(now + wait);
        let mut out = Vec::new();
        for idx in nack.missing_indices() {
            let Some(Some(slot)) = frame.shards.get(idx as usize) else {
                continue;
            };
            if slot.payload.is_empty()
                || slot.last_resent_at.is_some_and(|t| now.saturating_duration_since(t) < SHARD_NACK_COOLDOWN)
            {
                continue;
            }
            out.push(QueuedRepair {
                key: RepairKey { frame_id: nack.frame_id, generation: frame.generation, shard_index: idx },
                payload: slot.payload.clone(),
                enqueued_at: now,
                deadline,
                is_keyframe: frame.is_keyframe,
            });
        }
        out
    }

    fn repair_is_current(&self, key: RepairKey, now: Instant) -> bool {
        self.frames.get(&key.frame_id).is_some_and(|frame| {
            frame.generation == key.generation && now < frame.expires_at
        })
    }

    fn mark_repair_handoff(&mut self, key: RepairKey, now: Instant) {
        if let Some(frame) = self.frames.get_mut(&key.frame_id) {
            if frame.generation == key.generation {
                if let Some(Some(slot)) = frame.shards.get_mut(key.shard_index as usize) {
                    slot.last_resent_at = Some(now);
                }
            }
        }
    }

    /// Immediate-cache lookup API used by the deterministic FEC replay harnesses.
    /// MicroPacer separately commits its cooldown only after its sink callback returns.
    pub fn lookup_nack(&mut self, nack: &NackShardsDatagram, now: Instant) -> Vec<Bytes> {
        self.repair_candidates(nack, now).into_iter().map(|repair| {
            self.mark_repair_handoff(repair.key, now);
            repair.payload
        }).collect()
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
    /// Direct delta frames with additional dispersion during a file transfer.
    pub concurrent_bulk_frames: u64,
    pub frames_enqueued: u64,
    pub shards_sent: u64,
    pub nack_shards_sent: u64,
    /// Application payload bytes dispatched to the repair sink (not wire or delivery confirmation).
    pub nack_bytes_dispatched: u64,
    pub nack_shards_coalesced: u64,
    pub nack_shards_dropped_capacity: u64,
    pub nack_shards_dropped_expired: u64,
    pub lan_bypass_frames: u64,
    pub dropped_queue_overflow: u64,
}

struct PacedShard {
    enqueued_at: Instant,
    frame_id: u32,
    payload: Bytes,
    release_at: Instant,
    is_keyframe: bool,
}

/// FIFO repair queue, with cache-generation/fragment coalescing even while an item is in the sink.
#[derive(Default)]
struct RepairQueue {
    items: VecDeque<QueuedRepair>,
    pending: HashMap<RepairKey, Instant>,
    active: Option<RepairKey>,
    bytes: usize,
    last_full_prune_at: Option<Instant>,
}

impl RepairQueue {
    fn remove(&mut self, index: usize) -> QueuedRepair {
        let repair = self.items.remove(index).expect("validated repair index");
        self.pending.remove(&repair.key);
        self.bytes = self.bytes.saturating_sub(repair.payload.len());
        repair
    }

    fn current(repair: &QueuedRepair, ring: &RetransmitRing, now: Instant) -> bool {
        now < repair.deadline && ring.repair_is_current(repair.key, now)
    }

    fn prune_head(&mut self, ring: &RetransmitRing, now: Instant, stats: &mut PacerStats) {
        while self.items.front().is_some_and(|r| !Self::current(r, ring, now)) {
            self.remove(0);
            stats.nack_shards_dropped_expired += 1;
        }
    }

    fn prune_all(&mut self, ring: &RetransmitRing, now: Instant, stats: &mut PacerStats) {
        // Bounded queue; scan only before admission under pressure. No O(n) full scan per send.
        let pending = &mut self.pending;
        let bytes = &mut self.bytes;
        self.items.retain(|repair| {
            if Self::current(repair, ring, now) {
                true
            } else {
                pending.remove(&repair.key);
                *bytes = bytes.saturating_sub(repair.payload.len());
                stats.nack_shards_dropped_expired += 1;
                false
            }
        });
    }

    fn has_room(&self, bytes: usize) -> bool {
        self.items.len() < MAX_REPAIR_QUEUE_SHARDS
            && self.bytes.saturating_add(bytes) <= MAX_REPAIR_QUEUE_BYTES
    }

    fn admit(&mut self, repair: QueuedRepair, ring: &RetransmitRing, now: Instant, stats: &mut PacerStats) -> bool {
        if !Self::current(&repair, ring, now) {
            stats.nack_shards_dropped_expired += 1;
            return false;
        }
        if self.active == Some(repair.key) {
            stats.nack_shards_coalesced += 1;
            return false;
        }
        if let Some(&previous_deadline) = self.pending.get(&repair.key) {
            if now < previous_deadline {
                stats.nack_shards_coalesced += 1;
                return false;
            }
            // A locally expired repair did not consume its cooldown. Allow a fresh valid retry.
            if let Some(index) = self.items.iter().position(|r| r.key == repair.key) {
                self.remove(index);
                stats.nack_shards_dropped_expired += 1;
            }
        }
        let bytes = repair.payload.len();
        // Full scans under a sustained request burst must also be bounded in frequency.
        if !self.has_room(bytes)
            && self.last_full_prune_at.is_none_or(|t| now.saturating_duration_since(t) >= Duration::from_millis(2))
        {
            self.prune_all(ring, now, stats);
            self.last_full_prune_at = Some(now);
        }
        // Preserve space for still-useful recovery keyframes under delta-repair overload.
        // Never evict another keyframe just to accept a delta or a newer keyframe.
        let mut promoted_keyframe = false;
        if repair.is_keyframe && bytes <= MAX_REPAIR_QUEUE_BYTES {
            while !self.has_room(bytes) {
                let Some(victim) = self.items.iter().rposition(|item| !item.is_keyframe) else { break; };
                self.remove(victim);
                stats.nack_shards_dropped_capacity += 1;
                promoted_keyframe = true;
            }
        }
        if !self.has_room(bytes) {
            stats.nack_shards_dropped_capacity += 1;
            return false;
        }
        self.bytes += bytes;
        self.pending.insert(repair.key, repair.deadline);
        // Only change repair-vs-repair order when overloaded: a recovery keyframe that
        // displaced a delta must not then wait behind every other delta in the full queue.
        if promoted_keyframe {
            let index = self.items.iter().position(|r| !r.is_keyframe).unwrap_or(self.items.len());
            self.items.insert(index, repair);
        } else {
            self.items.push_back(repair);
        }
        true
    }

    fn take_for_dispatch(&mut self) -> Option<QueuedRepair> {
        if self.items.is_empty() { return None; }
        let item = self.remove(0);
        self.active = Some(item.key);
        Some(item)
    }

    fn clear_waiting(&mut self) {
        self.items.clear();
        self.pending.clear();
        self.bytes = 0;
        self.last_full_prune_at = None;
    }
}

/// Byte-credit guard for repaired payloads. Uses the existing wire budget reference and
/// a bounded initial burst for latency-sensitive recovery; normal video pacing is unchanged.
struct RepairBudget {
    credits: f64,
    burst: f64,
    bytes_per_sec: f64,
    updated_at: Instant,
}

impl RepairBudget {
    fn new(wire_kbps: u32, now: Instant) -> Self {
        let (rate, burst) = Self::parameters(wire_kbps);
        Self { credits: burst, burst, bytes_per_sec: rate, updated_at: now }
    }

    fn parameters(wire_kbps: u32) -> (f64, f64) {
        let full_rate = f64::from(wire_kbps.max(1)) * 125.0;
        let burst = (full_rate * 0.02).clamp(REPAIR_MIN_BURST_BYTES, REPAIR_MAX_BURST_BYTES);
        ((full_rate * REPAIR_BUDGET_SHARE).max(1.0), burst)
    }

    fn refill(&mut self, now: Instant) {
        let elapsed = now.saturating_duration_since(self.updated_at).as_secs_f64();
        self.credits = (self.credits + elapsed * self.bytes_per_sec).min(self.burst);
        self.updated_at = self.updated_at.max(now);
    }

    fn set_wire_kbps(&mut self, wire_kbps: u32, now: Instant) {
        self.refill(now);
        let (rate, burst) = Self::parameters(wire_kbps);
        // A budget update cannot mint a new burst or bank excess credits.
        self.credits = self.credits.min(burst);
        self.burst = burst;
        self.bytes_per_sec = rate;
    }

    fn wait_for(&mut self, bytes: usize, now: Instant) -> Duration {
        self.refill(now);
        let required = bytes as f64;
        if required > self.burst {
            // Real datagrams are <= MTU and always fit. Oversize internal data cannot starve.
            return Duration::MAX;
        }
        Duration::from_secs_f64(((required - self.credits).max(0.0)) / self.bytes_per_sec)
    }

    fn consume(&mut self, bytes: usize) {
        self.credits = (self.credits - bytes as f64).max(0.0);
    }

    fn refund_unsent(&mut self, bytes: usize) {
        self.credits = (self.credits + bytes as f64).min(self.burst);
    }
}

struct PacerShared {
    bulk_activity: Option<Arc<crate::link_coordinator::BulkActivity>>,
    shutdown: bool,
    repair_queue: RepairQueue,
    repair_budget: RepairBudget,
    last_wire_hint_kbps: u32,
    consecutive_repairs: u8,
    paced_queue: VecDeque<PacedShard>,
    /// Tracks the `frame_id` whose shards have already started transmitting on the wire,
    /// so overflow/IDR eviction NEVER truncates a half-sent P-frame (eliminates self-feeding loss storms!).
    in_flight_frame_id: Option<u32>,
    last_release_at: Option<Instant>,
    wire_clock_origin: Option<Instant>,
    retransmit_ring: RetransmitRing,
    stats: PacerStats,
}

impl PacerShared {
    /// Recheck after the scheduling lock was dropped in case the worker was preempted
    /// or frame/cache/close state changed before the real application handoff.
    fn prepare_repair_handoff(&mut self, repair: &QueuedRepair, now: Instant) -> bool {
        if self.shutdown
            || self.repair_queue.active != Some(repair.key)
            || !RepairQueue::current(repair, &self.retransmit_ring, now)
        {
            if self.repair_queue.active == Some(repair.key) {
                self.repair_queue.active = None;
            }
            self.repair_budget.refund_unsent(repair.payload.len());
            if !self.shutdown {
                self.stats.nack_shards_dropped_expired += 1;
            }
            return false;
        }
        self.consecutive_repairs = self.consecutive_repairs.saturating_add(1);
        self.stats.nack_shards_sent += 1;
        self.stats.shards_sent += 1;
        self.stats.nack_bytes_dispatched = self.stats.nack_bytes_dispatched.saturating_add(repair.payload.len() as u64);
        true
    }
}

/// Stamps application-to-transport handoff time (`send_ts_ms_low`, u16 BE) into `0x11` RS-FEC or
/// `0x12` RLNC immediately before QUIC datagram admission (not NIC transmission), so local pacing
/// (e.g. 20–55ms IDR spread) never pollutes the receiver's `DelayGradientEstimator`.
pub fn stamp_wire_send_ts_ms_low(pkt: Bytes, origin: Instant, now: Instant) -> Bytes {
    let ts_offset = match pkt.first().copied() {
        Some(MEDIA_VIDEO_SHARD_V2) if pkt.len() >= 32 => Some(26usize),
        Some(MEDIA_VIDEO_RLNC_V1) if pkt.len() >= RLNC_REPAIR_PREFIX_LEN => {
            if (pkt[2] & FLAG_RLNC_REPAIR) != 0 {
                Some(20usize)
            } else if pkt.len() >= RLNC_SOURCE_HEADER_LEN {
                Some(28usize)
            } else {
                None
            }
        }
        _ => None,
    };
    let Some(off) = ts_offset else {
        return pkt;
    };
    let wire_ms_low = (now.saturating_duration_since(origin).as_millis() & 0xFFFF) as u16;
    let be = wire_ms_low.to_be_bytes();
    if pkt[off] == be[0] && pkt[off + 1] == be[1] {
        return pkt;
    }
    // Unshared datagrams can be stamped in place. A NACK cache or another
    // subscriber may still own the original, in which case copy on write.
    let mut mut_buf = pkt.try_into_mut().unwrap_or_else(|shared| BytesMut::from(shared.as_ref()));
    mut_buf[off] = be[0];
    mut_buf[off + 1] = be[1];
    mut_buf.freeze()
}

/// Stamp after releasing the queue lock, just before the sink is invoked.
/// Every original or retransmitted datagram shares the same clock origin.
#[inline]
pub fn stamp_transport_handoff(pkt: Bytes, origin: Option<Instant>) -> Bytes {
    match origin {
        Some(origin) => stamp_wire_send_ts_ms_low(pkt, origin, Instant::now()),
        None => pkt,
    }
}

/// Callback invoked by the Micro-Pacer to emit one QUIC datagram payload.
pub type DatagramSink = Arc<dyn Fn(Bytes) + Send + Sync>;

/// Dedicated persistent OS Micro-Pacer thread with NACK preemption and bounded retransmit ring.
pub struct MicroPacer {
    shared: Arc<(Mutex<PacerShared>, Condvar)>,
    sink: DatagramSink,
    worker: Option<JoinHandle<()>>,
    external_budget_kbps: AtomicU32,
    smooth_wan: bool,
}

/// Maximum shards allowed on the zero-sleep LAN direct burst path (`M4`).
/// Bounded to 16 shards (~21 KiB) so normal LAN P-frames fly with 0.0ms sleep while larger
/// 2K/4K motion frames & IDRs smoothly disperse across 1.2-3.5ms instead of overflowing Wi-Fi APs.
/// Maximum shards allowed on the zero-sleep LAN fast path (~8.5 KiB). Medium/large frames
/// (> 6 shards) route through MicroPacer dispersion (0.8-2.5ms) so USB-NCM / Wi-Fi / iOS
/// NIC RX rings never suffer 2-3% burst-tail drops or Quinn congestion storms!
pub const LAN_DIRECT_BURST_SHARDS: usize = 6;

/// Tighter zero-sleep burst cap on phone hotspots (e.g. Xiaomi HyperOS / iPhone SoftAP) whose
/// shallow Wi-Fi TX rings drop tail shards when >5 KiB bursts arrive in <1ms.
pub const HOTSPOT_DIRECT_BURST_SHARDS: usize = 4;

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
        let shared = Arc::new((
            Mutex::new(PacerShared {
                bulk_activity: None,
                shutdown: false,
                repair_queue: RepairQueue::default(),
                repair_budget: RepairBudget::new(REPAIR_DEFAULT_WIRE_KBPS, Instant::now()),
                last_wire_hint_kbps: 0,
                consecutive_repairs: 0,
                paced_queue: VecDeque::with_capacity(MAX_PACED_QUEUE_SHARDS),
                in_flight_frame_id: None,
                last_release_at: None,
                wire_clock_origin: None,
                retransmit_ring: RetransmitRing::default(),
                stats: PacerStats::default(),
            }),
            Condvar::new(),
        ));
        let worker_shared = shared.clone();
        let worker_sink = sink.clone();
        let worker = std::thread::Builder::new()
            .name("qlink-micro-pacer".to_string())
            .spawn(move || pacer_thread_main(worker_shared, worker_sink))
            .expect("spawn qlink-micro-pacer OS thread");
        Self {
            shared,
            sink,
            worker: Some(worker),
            external_budget_kbps: AtomicU32::new(0),
            smooth_wan: std::env::var("QLINK_SMOOTH_WAN").is_ok_and(|v| v == "1"),
        }
    }

    /// Attach the activity hint for this viewer only, without retaining the
    /// coordinator or locking a file-transfer queue in the video hot path.
    pub fn set_bulk_activity(&self, activity: Arc<crate::link_coordinator::BulkActivity>) {
        let (lock, _) = &*self.shared;
        lock.lock().unwrap_or_else(|e| e.into_inner()).bulk_activity = Some(activity);
    }

    /// Synchronizes single-loop pacing ceiling (`kbps`, `0` = unthrottled) shared with `MediaFriendlyCc`
    /// so application-layer `MicroPacer` and QUIC-layer CC never fight over competing rate targets.
    #[inline]
    pub fn sync_single_loop_budget_kbps(&self, wire_kbps: u32) {
        self.external_budget_kbps.store(wire_kbps, Ordering::Release);
        let (lock, cv) = &*self.shared;
        let mut st = lock.lock().unwrap_or_else(|e| e.into_inner());
        let effective = match (self.single_loop_budget_kbps(), st.last_wire_hint_kbps) {
            (0, 0) => REPAIR_DEFAULT_WIRE_KBPS,
            (0, hint) => hint,
            (ceiling, 0) => ceiling,
            (ceiling, hint) => ceiling.min(hint),
        };
        st.repair_budget.set_wire_kbps(effective, Instant::now());
        cv.notify_one();
    }

    /// Returns the active single-loop budget ceiling (`kbps`, `0` if unset).
    #[inline]
    pub fn single_loop_budget_kbps(&self) -> u32 {
        self.external_budget_kbps.load(Ordering::Acquire)
    }

    /// Effective application pacing-rate reference, before route burst and time limits.
    /// Not a measured physical wire rate or guaranteed throughput ceiling.
    #[inline]
    pub fn effective_wire_budget_kbps(&self, hinted_wire_kbps: u32) -> u32 {
        let ceiling = self.single_loop_budget_kbps();
        if ceiling > 0 { hinted_wire_kbps.min(ceiling) } else { hinted_wire_kbps }
    }

    /// Configures the monotonic clock origin for application-to-transport handoff timestamps
    /// so receiver delay-gradient estimation excludes application pacing (but not QUIC queueing).
    pub fn set_wire_clock_origin(&self, origin: Instant) {
        let (lock, _) = &*self.shared;
        if let Ok(mut st) = lock.lock() {
            st.wire_clock_origin = Some(origin);
        }
    }

    /// Same origin for bypass paths that call the QUIC datagram API directly.
    pub fn wire_clock_origin(&self) -> Option<Instant> {
        let (lock, _) = &*self.shared;
        lock.lock().ok().and_then(|st| st.wire_clock_origin)
    }

    /// Drops all unsent queued shards belonging to stale frames (preserving any currently in-flight
    /// frame shards so we never bisect a half-sent frame) and resets pacing release timing.
    /// Called on live quality/preset switches to eliminate multi-second drain lag.
    pub fn flush_stale_non_inflight(&self) -> usize {
        let (lock, cv) = &*self.shared;
        let Ok(mut st) = lock.lock() else {
            return 0;
        };
        let active_fid = st.in_flight_frame_id;
        let before = st.paced_queue.len();
        st.paced_queue
            .retain(|s| active_fid.is_some_and(|fid| s.frame_id == fid));
        let dropped = before.saturating_sub(st.paced_queue.len());
        if st.paced_queue.is_empty() {
            st.last_release_at = None;
        } else {
            let now = Instant::now();
            st.last_release_at = Some(now);
            for shard in &mut st.paced_queue {
                if shard.release_at > now + Duration::from_millis(4) {
                    shard.release_at = now;
                }
            }
        }
        cv.notify_one();
        dropped
    }

    /// Resets the pacing timeline anchor (`last_release_at`) on path transitions so stale
    /// slow-path dispersion never delays packets on a newly promoted LAN/Direct path.
    pub fn reset_pacing_timeline(&self) {
        let (lock, cv) = &*self.shared;
        if let Ok(mut st) = lock.lock() {
            st.last_release_at = None;
            if !st.paced_queue.is_empty() {
                let now = Instant::now();
                let max_cap = now + Duration::from_millis(8);
                let n = st.paced_queue.len().max(1);
                let step = Duration::from_millis(8) / (n as u32);
                for (i, shard) in st.paced_queue.iter_mut().enumerate() {
                    if shard.release_at > max_cap {
                        shard.release_at = now + step.saturating_mul(i as u32);
                    }
                }
                cv.notify_one();
            }
        }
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
    /// - Direct P2P keyframes scale with actual wire time up to `95 ms` (prevents 150KB 1440p IDRs
    ///   from blasting 3x wire rate into 5G/router buffers when previously clamped to 35ms).
    /// - Shared Relay keyframes cap at `120 ms` to protect ECS/WAN UDP rings.
    pub fn compute_spread_window_for_route(
        total_bytes: usize,
        wire_kbps: u32,
        is_keyframe: bool,
        is_relay: bool,
    ) -> Duration {
        let target_bps = (wire_kbps.max(1_000) as f64) * 1000.0 * 1.30;
        let raw_ms = (total_bytes as f64 * 8.0) / target_bps * 1000.0;
        let clamped_ms = if is_keyframe {
            if is_relay {
                raw_ms.clamp(4.0, 100.0)
            } else {
                raw_ms.clamp(3.0, 55.0)
            }
        } else {
            // Keep P-frame dispersion crisp (<=6ms) to minimize frame-to-frame latency on 5G/P2P
            raw_ms.clamp(1.0, 6.0)
        };
        Duration::from_secs_f64(clamped_ms / 1000.0)
    }

    /// Light LAN dispersion window bounded strictly to <=45% of one frame interval so 120/144Hz
    /// streams never pile up across frames while still smoothing bursts for Wi-Fi AP & USB NCM rings.
    pub fn compute_lan_light_spread_window(shard_count: usize) -> Duration {
        Self::compute_lan_light_spread_window_for_fps(shard_count, 60)
    }

    pub fn compute_lan_light_spread_window_for_fps(shard_count: usize, fps: u32) -> Duration {
        Self::compute_lan_light_spread_window_for_fps_kind(shard_count, fps, false)
    }

    /// Keyframe-aware LAN dispersion window:
    /// - P-frames stay ultra-tight (`0.8..4.5ms`, capped to `<=45%` of one frame interval) so
    ///   120/144Hz frames never pile up across frames while smoothing Wi-Fi AP bursts.
    /// - IDR keyframes disperse across `3.5..18.0ms` (scaled by shard count) so 150-250 KiB
    ///   1440P/4K IDRs pace at ~100 Mbps instead of blasting 450+ Mbps into Wi-Fi / iOS NIC RX rings!
    pub fn compute_lan_light_spread_window_for_fps_kind(
        shard_count: usize,
        fps: u32,
        is_keyframe: bool,
    ) -> Duration {
        let extra = shard_count.saturating_sub(LAN_DIRECT_BURST_SHARDS) as f64;
        if is_keyframe {
            let ms = (3.5 + extra * 0.11).clamp(3.5, 18.0);
            return Duration::from_secs_f64(ms / 1000.0);
        }
        let frame_ms = 1000.0 / (fps.clamp(24, 240) as f64);
        let max_ms = (frame_ms * 0.42).clamp(1.2, 4.0);
        let min_ms = (frame_ms * 0.14).clamp(0.8, 1.4);
        let ms = (min_ms + extra * 0.06).clamp(min_ms, max_ms);
        Duration::from_secs_f64(ms / 1000.0)
    }

    /// Phone-hotspot dispersion window spanning ~40-52% of one frame interval (e.g. 5-8.5ms @ 60fps,
    /// 2.2-3.6ms @ 144fps for P-frames; up to 18ms for large IDRs) so shallow SoftAP Wi-Fi TX queues
    /// drain smoothly without causing 144Hz inter-frame pileups.
    pub fn compute_hotspot_spread_window(shard_count: usize, fps: u32, is_keyframe: bool) -> Duration {
        let frame_ms = 1000.0 / (fps.clamp(24, 240) as f64);
        let extra = shard_count.saturating_sub(HOTSPOT_DIRECT_BURST_SHARDS) as f64;
        let ms = if is_keyframe {
            let max_kf = (frame_ms * 1.10).clamp(8.0, 20.0);
            (5.0 + extra * 0.15).clamp(5.0, max_kf)
        } else {
            let max_p = (frame_ms * 0.52).clamp(2.5, 9.0);
            let min_p = (frame_ms * 0.20).clamp(1.4, 3.5);
            (min_p + extra * 0.18).clamp(min_p, max_p)
        };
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
        self.enqueue_frame_routed_checked_with_hotspot(
            frame_id,
            is_keyframe,
            shards,
            wire_kbps,
            rtt_ms,
            is_lan,
            is_relay,
            false,
            60,
        )
    }

    #[allow(clippy::too_many_arguments)]
    pub fn enqueue_frame_routed_checked_with_hotspot(
        &self,
        frame_id: u32,
        is_keyframe: bool,
        shards: Vec<Bytes>,
        wire_kbps: u32,
        rtt_ms: f64,
        is_lan: bool,
        is_relay: bool,
        is_hotspot: bool,
        fps: u32,
    ) -> EnqueueOutcome {
        if shards.is_empty() {
            return EnqueueOutcome::DirectSent;
        }
        let now = Instant::now();
        // M4: Only small frames bypass pacing sleep; larger LAN/WAN/hotspot frames smoothly disperse.
        let lan_burst_cap = if is_hotspot {
            HOTSPOT_DIRECT_BURST_SHARDS
        } else {
            LAN_DIRECT_BURST_SHARDS
        };
        let low_rtt_bypass = (is_lan && shards.len() <= lan_burst_cap)
            || (!is_lan
                && !is_relay
                && !is_hotspot
                && shards.len() <= 6
                && rtt_ms.is_finite()
                && rtt_ms > 0.0
                && rtt_ms < 15.0);

        let (lock, cv) = &*self.shared;
        let mut outcome = EnqueueOutcome::Queued;
        let direct_send_shards: Option<(Vec<Bytes>, Option<Instant>)> = {
            let mut st = lock.lock().unwrap();

            if wire_kbps > 0 {
                st.last_wire_hint_kbps = wire_kbps;
                st.repair_budget.set_wire_kbps(self.effective_wire_budget_kbps(wire_kbps), Instant::now());
            }
            if low_rtt_bypass && st.paced_queue.is_empty() && st.repair_queue.items.is_empty() {
                st.retransmit_ring
                    .insert_frame(frame_id, is_keyframe, &shards, rtt_ms, now);
                st.stats.frames_enqueued += 1;
                st.stats.lan_bypass_frames += 1;
                st.stats.shards_sent += shards.len() as u64;
                outcome = EnqueueOutcome::DirectSent;
                Some((shards, st.wire_clock_origin))
            } else {
                let total_bytes: usize = shards.iter().map(|s| s.len()).sum();
                let frame_ms = 1000.0 / (fps.clamp(24, 240) as f64);
                let competing = !is_keyframe && !is_relay && !is_hotspot
                    && st.bulk_activity.as_ref().is_some_and(|hint| hint.active(now));
                let spread = if shards.len() <= 1 || low_rtt_bypass {
                    Duration::ZERO
                } else if is_hotspot && is_lan {
                    Self::compute_hotspot_spread_window(shards.len(), fps, is_keyframe)
                } else if is_lan {
                    let normal = Self::compute_lan_light_spread_window_for_fps_kind(shards.len(), fps, is_keyframe);
                    if competing {
                        // Large LAN frames can share a burst with an independent file
                        // connection. Stay within 42% of the frame interval.
                        let max_ms = (frame_ms * 0.42).min(6.0);
                        let ms = (shards.len() as f64 * 0.06).min(max_ms);
                        let shared = Duration::from_secs_f64(ms / 1000.0);
                        if shared > normal {
                            st.stats.concurrent_bulk_frames += 1;
                        }
                        normal.max(shared)
                    } else {
                        normal
                    }
                } else {
                    let eff_wire_kbps = self.effective_wire_budget_kbps(wire_kbps);
                    let route_spread = Self::compute_spread_window_for_route(
                        total_bytes,
                        eff_wire_kbps,
                        is_keyframe,
                        is_relay,
                    );
                    let hotspot_spread = if is_hotspot {
                        Self::compute_hotspot_spread_window(shards.len(), fps, is_keyframe)
                    } else {
                        Duration::ZERO
                    };
                    let raw = route_spread.max(hotspot_spread);
                    if !is_keyframe {
                        let default_cap_ms = (frame_ms * 0.52).clamp(2.5, 6.0);
                        let default_spread =
                            raw.min(Duration::from_secs_f64(default_cap_ms / 1000.0));
                        if competing || (self.smooth_wan && !is_relay) {
                            // Uncap WAN P-frame dispersion past 6ms up to the smooth WAN ceiling.
                            let target_bps = (eff_wire_kbps.max(1_000) as f64) * 1000.0 * 1.30;
                            let wire_ms = ((total_bytes as f64 * 8.0) / target_bps * 1000.0)
                                .clamp(1.0, 12.0);
                            let smooth_raw = Duration::from_secs_f64(wire_ms / 1000.0)
                                .max(hotspot_spread);
                            let smooth_cap_ms = (frame_ms * 0.80).clamp(3.0, 12.0);
                            let smooth_spread =
                                smooth_raw.min(Duration::from_secs_f64(smooth_cap_ms / 1000.0));
                            if smooth_spread > default_spread && competing {
                                st.stats.concurrent_bulk_frames += 1;
                            } else if smooth_spread > default_spread && self.smooth_wan {
                                qlink_proto::exp_flags::record_exp_flag_trigger(
                                    qlink_proto::exp_flags::ExpFlag::SmoothWan,
                                );
                            }
                            smooth_spread
                        } else {
                            default_spread
                        }
                    } else {
                        raw
                    }
                };
                let step = if shards.len() > 1 && !spread.is_zero() {
                    spread / (shards.len() as u32)
                } else {
                    Duration::ZERO
                };
                // Chain consecutive paced frames smoothly (bounded to <=45% of frame interval) so
                // 120/144fps frames never accumulate a multi-frame rolling backlog!
                let chain_cap = Duration::from_secs_f64(((frame_ms * 0.45).clamp(2.0, 6.0)) / 1000.0);
                let base = match st.last_release_at {
                    Some(prev) if prev > now => prev.min(now + chain_cap),
                    _ => now,
                };

                // Under pacing congestion (> 64 queued shards), a fresh keyframe supersedes ONLY
                // unsent stale P-frames — NEVER evicting shards of an already in-flight frame!
                let active_fid = st.in_flight_frame_id;
                if is_keyframe && !low_rtt_bypass && st.paced_queue.len() > 64 {
                    let before = st.paced_queue.len();
                    st.paced_queue
                        .retain(|s| s.is_keyframe || active_fid == Some(s.frame_id));
                    let evicted = before.saturating_sub(st.paced_queue.len());
                    st.stats.dropped_queue_overflow += evicted as u64;
                    if evicted > 0 {
                        crate::metrics::emit_decision_trace(
                            crate::metrics::ControllerSource::MicroPacer,
                            crate::metrics::DecisionParam::PacerFrameDropped,
                            before as f64,
                            st.paced_queue.len() as f64,
                            "keyframe_evict_stale_pframes",
                            crate::metrics::DecisionContext {
                                rtt_ms,
                                queued_bytes: evicted,
                                ..Default::default()
                            },
                        );
                    }
                }

                // Bound queue depth via whole-frame atomic eviction (never bisect an in-flight frame!).
                let needed = st.paced_queue.len() + shards.len();
                if needed > MAX_PACED_QUEUE_SHARDS {
                    if !is_keyframe {
                        // Never evict an older P-frame and still enqueue a newer dependent P-frame
                        // (that creates a guaranteed reference-chain break & HEVC corruption!).
                        // Drop the incoming P-frame atomically and signal DroppedOverflow so upstream
                        // cleanly halts dependent P-frames and emits a recovery IDR.
                        st.stats.dropped_queue_overflow += shards.len() as u64;
                        crate::metrics::emit_decision_trace(
                            crate::metrics::ControllerSource::MicroPacer,
                            crate::metrics::DecisionParam::PacerFrameDropped,
                            st.paced_queue.len() as f64,
                            shards.len() as f64,
                            "pacer_queue_overflow_drop_incoming",
                            crate::metrics::DecisionContext {
                                rtt_ms,
                                queued_bytes: st.paced_queue.len(),
                                backlog_limit: MAX_PACED_QUEUE_SHARDS,
                                ..Default::default()
                            },
                        );
                        cv.notify_one();
                        return EnqueueOutcome::DroppedOverflow;
                    }
                    // Incoming keyframe starts a fresh GOP: evict whole unsent frames from oldest to newest.
                    while st.paced_queue.len() + shards.len() > MAX_PACED_QUEUE_SHARDS {
                        let victim_fid = st
                            .paced_queue
                            .iter()
                            .find(|s| active_fid != Some(s.frame_id))
                            .map(|s| s.frame_id);
                        let Some(vfid) = victim_fid else {
                            break;
                        };
                        let before = st.paced_queue.len();
                        st.paced_queue.retain(|s| s.frame_id != vfid);
                        st.stats.dropped_queue_overflow +=
                            before.saturating_sub(st.paced_queue.len()) as u64;
                    }
                }

                // Only cache admitted frames. An overflow-dropped P-frame must not
                // consume repair-cache bytes or later be reintroduced by a NACK.
                st.retransmit_ring
                    .insert_frame(frame_id, is_keyframe, &shards, rtt_ms, now);
                st.stats.frames_enqueued += 1;
                let mut last_ts = base;
                for (i, payload) in shards.into_iter().enumerate() {
                    let release_at = base + step.saturating_mul(i as u32);
                    last_ts = release_at;
                    st.paced_queue.push_back(PacedShard {
                        enqueued_at: now,
                        frame_id,
                        payload,
                        release_at,
                        is_keyframe,
                    });
                }
                st.last_release_at = Some(last_ts + step);
                cv.notify_one();
                None
            }
        };

        // Direct 0-sleep fast path outside mutex lock!
        if let Some((fast_shards, origin)) = direct_send_shards {
            for shard in fast_shards {
                (self.sink)(stamp_transport_handoff(shard, origin));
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

    /// Handles an incoming 14-byte `0x24` `NackShardsDatagram`.
    /// Queues valid, unique, bounded repair shards. Admission is not a delivery guarantee.
    pub fn handle_nack(&self, nack: NackShardsDatagram) -> usize {
        let now = Instant::now();
        let (lock, cv) = &*self.shared;
        let mut st = lock.lock().unwrap();
        if st.shutdown { return 0; }
        let repairs = st.retransmit_ring.repair_candidates(&nack, now);
        let PacerShared { repair_queue, retransmit_ring, stats, .. } = &mut *st;
        repair_queue.prune_head(retransmit_ring, now, stats);
        let count = repairs.into_iter().map(|repair| usize::from(
            repair_queue.admit(repair, retransmit_ring, now, stats)
        )).sum::<usize>();
        if count > 0 {
            crate::metrics::emit_decision_trace(
                crate::metrics::ControllerSource::MicroPacer,
                crate::metrics::DecisionParam::NackPreempted,
                0.0,
                count as f64,
                "nack_shard_preemption",
                crate::metrics::DecisionContext {
                    queued_bytes: st.repair_queue.bytes,
                    ..Default::default()
                },
            );
            cv.notify_one();
        }
        count
    }

    /// Sample the application queues without interfering with the sender's deadline.
    pub fn pending_sample(&self) -> Option<(usize, Duration)> {
        let st = self.shared.0.try_lock().ok()?;
        let bytes = st.paced_queue.iter().map(|p| p.payload.len()).sum::<usize>()
            .saturating_add(st.repair_queue.bytes);
        let now = Instant::now();
        let video_age = st.paced_queue.front().map_or(Duration::ZERO, |p| now.saturating_duration_since(p.enqueued_at));
        let repair_age = st.repair_queue.items.iter()
            .map(|p| now.saturating_duration_since(p.enqueued_at))
            .max().unwrap_or(Duration::ZERO);
        // Both queues contribute to bytes and age; already-dispatched sink calls are not queueing.
        Some((bytes, video_age.max(repair_age)))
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
        st.paced_queue.is_empty() && st.repair_queue.items.is_empty()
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
            st.repair_queue.clear_waiting();
            st.paced_queue.clear();
            cv.notify_all();
        }
        if let Some(handle) = self.worker.take() {
            let _ = handle.join();
        }
    }
}

fn pacer_thread_main(shared: Arc<(Mutex<PacerShared>, Condvar)>, sink: DatagramSink) {
    let mut waiter = HiResWaiter::new();
    waiter.elevate_current_thread();
    let _mmcss_guard = crate::mmcss::MmcssGuard::enter("Games");

    let (lock, cv) = &*shared;
    loop {
        let next_action = {
            let mut st = lock.lock().unwrap();
            'decision: loop {
                if st.shutdown {
                    break PacerAction::Exit;
                }
                let now = Instant::now();
                let PacerShared { repair_queue, retransmit_ring, stats, .. } = &mut *st;
                repair_queue.prune_head(retransmit_ring, now, stats);
                let regular_ready = st.paced_queue.front().is_some_and(|front| now >= front.release_at);
                let mut repair_wakeup = None;
                if !regular_ready || st.consecutive_repairs < MAX_CONSECUTIVE_REPAIR_SHARDS {
                    while let Some((len, deadline)) = st.repair_queue.items.front().map(|r| (r.payload.len(), r.deadline)) {
                        let wait = st.repair_budget.wait_for(len, now);
                        if wait.is_zero() {
                            let repair = st.repair_queue.take_for_dispatch().unwrap();
                            st.repair_budget.consume(len);
                            break 'decision PacerAction::SendRepair(repair, st.wire_clock_origin);
                        }
                        if wait >= deadline.saturating_duration_since(now) {
                            // Even the local rate guard cannot dispatch this before its deadline.
                            st.repair_queue.remove(0);
                            st.stats.nack_shards_dropped_expired += 1;
                            let PacerShared { repair_queue, retransmit_ring, stats, .. } = &mut *st;
                            repair_queue.prune_head(retransmit_ring, now, stats);
                            continue;
                        }
                        repair_wakeup = Some(now + wait);
                        break;
                    }
                }
                // Regular video always gets a turn after the bounded repair burst when due.
                if let Some(front) = st.paced_queue.front() {
                    if regular_ready {
                        let item = st.paced_queue.pop_front().unwrap();
                        st.in_flight_frame_id = if st
                            .paced_queue
                            .front()
                            .is_some_and(|next| next.frame_id == item.frame_id)
                        {
                            Some(item.frame_id)
                        } else {
                            None
                        };
                        st.stats.shards_sent += 1;
                        st.consecutive_repairs = 0;
                        break PacerAction::SendNow(item.payload, st.wire_clock_origin);
                    }
                    let next = repair_wakeup.map_or(front.release_at, |repair_at| repair_at.min(front.release_at));
                    let wait_for = next.saturating_duration_since(now);
                    // For short waits (<= 1.5ms), release lock and use HiResWaiter to avoid OS condvar jitter;
                    // for longer waits, park on Condvar so an incoming NACK wakes us instantaneously!
                    if wait_for <= Duration::from_micros(1500) {
                        break PacerAction::WaitUntil(next);
                    }
                    let (guard, _) = cv
                        .wait_timeout(st, wait_for.saturating_sub(Duration::from_micros(600)))
                        .unwrap();
                    st = guard;
                    continue;
                }
                // No ready normal video; wait for repair byte credits or a new queue event.
                if let Some(next) = repair_wakeup {
                    let wait_for = next.saturating_duration_since(now);
                    if wait_for <= Duration::from_micros(1500) {
                        break PacerAction::WaitUntil(next);
                    }
                    let (guard, _) = cv.wait_timeout(st, wait_for.saturating_sub(Duration::from_micros(600))).unwrap();
                    st = guard;
                    continue;
                }
                // Idle: park completely.
                st.consecutive_repairs = 0;
                st = cv.wait(st).unwrap();
            }
        };

        match next_action {
            PacerAction::Exit => break,
            PacerAction::SendNow(pkt, origin) => (sink)(stamp_transport_handoff(pkt, origin)),
            PacerAction::SendRepair(repair, origin) => {
                if !lock.lock().unwrap().prepare_repair_handoff(&repair, Instant::now()) {
                    continue;
                }
                let key = repair.key;
                (sink)(stamp_transport_handoff(repair.payload, origin));
                // Dispatch was already charged; callback return is an application-level event,
                // not a transport or display acknowledgement.
                let mut st = lock.lock().unwrap();
                st.retransmit_ring.mark_repair_handoff(key, Instant::now());
                if st.repair_queue.active == Some(key) {
                    st.repair_queue.active = None;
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
    SendNow(Bytes, Option<Instant>),
    SendRepair(QueuedRepair, Option<Instant>),
    WaitUntil(Instant),
}

/// Cross-platform high-resolution waiter.
/// - On Windows: `CreateWaitableTimerExW(..., CREATE_WAITABLE_TIMER_HIGH_RESOLUTION)` + short spin tail.
/// - On macOS/iOS: `QOS_CLASS_USER_INTERACTIVE` + `mach_wait_until` (bypasses timer coalescing) + short spin tail.
struct HiResWaiter {
    #[cfg(windows)]
    timer_handle: isize,
    #[cfg(any(target_os = "macos", target_os = "ios"))]
    numer: u64,
    #[cfg(any(target_os = "macos", target_os = "ios"))]
    denom: u64,
}

#[cfg(any(target_os = "macos", target_os = "ios"))]
mod darwin_hires {
    #[repr(C)]
    pub struct MachTimebaseInfo {
        pub numer: u32,
        pub denom: u32,
    }

    pub const QOS_CLASS_USER_INTERACTIVE: u32 = 0x21;

    extern "C" {
        pub fn mach_timebase_info(info: *mut MachTimebaseInfo) -> i32;
        pub fn mach_absolute_time() -> u64;
        pub fn mach_wait_until(deadline: u64) -> i32;
        pub fn pthread_set_qos_class_self_np(qos_class: u32, relative_priority: i32) -> i32;
    }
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
        #[cfg(any(target_os = "macos", target_os = "ios"))]
        {
            let mut info = darwin_hires::MachTimebaseInfo { numer: 1, denom: 1 };
            unsafe {
                let _ = darwin_hires::mach_timebase_info(&mut info);
            }
            Self {
                numer: u64::from(info.numer.max(1)),
                denom: u64::from(info.denom.max(1)),
            }
        }
        #[cfg(not(any(windows, target_os = "macos", target_os = "ios")))]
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
        #[cfg(any(target_os = "macos", target_os = "ios"))]
        unsafe {
            let _ = darwin_hires::pthread_set_qos_class_self_np(
                darwin_hires::QOS_CLASS_USER_INTERACTIVE,
                0,
            );
        }
    }

    fn wait_until(&mut self, deadline: Instant) {
        loop {
            let now = Instant::now();
            if now >= deadline {
                return;
            }
            let rem = deadline.saturating_duration_since(now);
            if rem > Duration::from_micros(250) {
                #[cfg(windows)]
                {
                    let sleep_us = rem.as_micros().saturating_sub(200) as i64;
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
                }
                #[cfg(any(target_os = "macos", target_os = "ios"))]
                {
                    let sleep_ns = rem.as_nanos().saturating_sub(150_000) as u64;
                    if sleep_ns > 0 {
                        let ticks = ((u128::from(sleep_ns) * u128::from(self.denom))
                            / u128::from(self.numer)) as u64;
                        if ticks > 0 {
                            unsafe {
                                let target = darwin_hires::mach_absolute_time().saturating_add(ticks);
                                let _ = darwin_hires::mach_wait_until(target);
                            }
                            continue;
                        }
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


    /// An older generation's pending repair must not survive replacement of the same wire frame ID.
    #[test]
    fn repair_generation_expiry_and_actual_handoff_cooldown() {
        let now = Instant::now();
        let mut ring = RetransmitRing::default();
        let mut q = RepairQueue::default();
        let mut stats = PacerStats::default();
        let old = Bytes::from_static(b"old");
        ring.insert_frame(u32::MAX, false, &[old], 6.0, now);
        let nack = NackShardsDatagram::from_missing_indices(u32::MAX, false, &[0]).unwrap();
        let original = ring.repair_candidates(&nack, now).pop().unwrap();
        let key = original.key;
        assert!(q.admit(original, &ring, now, &mut stats));
        let retry = now + Duration::from_millis(14);
        let duplicate = ring.repair_candidates(&nack, retry).pop().unwrap();
        assert!(!q.admit(duplicate, &ring, retry, &mut stats));
        assert_eq!(stats.nack_shards_coalesced, 1);
        let in_flight = q.take_for_dispatch().unwrap();
        assert_eq!(in_flight.key, key);
        let active = ring.repair_candidates(&nack, retry).pop().unwrap();
        assert!(!q.admit(active, &ring, retry, &mut stats));
        ring.mark_repair_handoff(key, retry);
        q.active = None;
        assert!(ring.repair_candidates(&nack, retry + Duration::from_millis(1)).is_empty());
        let later = retry + SHARD_NACK_COOLDOWN;
        let legitimate = ring.repair_candidates(&nack, later).pop().unwrap();
        assert!(q.admit(legitimate, &ring, later, &mut stats));
        // Raw sequence is reused; a new generation with the same shard index is distinct.
        ring.insert_frame(0, true, &[Bytes::from_static(b"wrap")], 6.0, later);
        ring.insert_frame(u32::MAX, true, &[Bytes::from_static(b"new")], 6.0, later);
        q.prune_head(&ring, later, &mut stats);
        assert!(q.items.is_empty());
        assert_eq!(q.bytes, 0);
        let new = ring.repair_candidates(&nack, later).pop().unwrap();
        assert_ne!(new.key, key);
        assert_eq!(new.payload.as_ref(), b"new");
        assert!(q.admit(new, &ring, later, &mut stats));
        q.prune_head(&ring, later + MAX_KEYFRAME_REPAIR_WAIT, &mut stats);
        assert_eq!(stats.nack_shards_dropped_expired, 2);
        assert!(q.items.is_empty());
        // Expiry/rejection did not consume a cooldown: still within the original cache lifetime.
        let next = later + MAX_KEYFRAME_REPAIR_WAIT + Duration::from_millis(1);
        assert!(!ring.repair_candidates(&nack, next).is_empty());
    }

    #[test]
    fn repair_queue_bounds_keep_keyframes_and_dont_burn_rejected_cooldown() {
        let now = Instant::now();
        let mut ring = RetransmitRing::default();
        let mut q = RepairQueue::default();
        let mut stats = PacerStats::default();
        let n = MAX_REPAIR_QUEUE_SHARDS + 3;
        let payload = Bytes::from(vec![9; 512]);
        ring.insert_frame(3, false, &vec![payload.clone(); n], 6.0, now);
        for idx in 0..n {
            let req = NackShardsDatagram::from_missing_indices(3, false, &[idx as u16]).unwrap();
            let repair = ring.repair_candidates(&req, now).pop().unwrap();
            assert_eq!(q.admit(repair, &ring, now, &mut stats), idx < MAX_REPAIR_QUEUE_SHARDS);
        }
        assert_eq!(q.items.len(), MAX_REPAIR_QUEUE_SHARDS);
        assert_eq!(q.pending.len(), MAX_REPAIR_QUEUE_SHARDS);
        assert_eq!(q.bytes, MAX_REPAIR_QUEUE_SHARDS * 512);
        assert_eq!(stats.nack_shards_dropped_capacity, 3);
        ring.insert_frame(4, true, &[Bytes::from_static(b"key")], 6.0, now);
        let req = NackShardsDatagram::from_missing_indices(4, true, &[0]).unwrap();
        assert!(q.admit(ring.repair_candidates(&req, now).pop().unwrap(), &ring, now, &mut stats));
        assert_eq!(stats.nack_shards_dropped_capacity, 4);
        assert_eq!(q.items.len(), MAX_REPAIR_QUEUE_SHARDS);
        assert!(q.items.front().unwrap().is_keyframe, "overload-admitted recovery must not wait behind old deltas");
        // The queue's independent byte bound is real, regardless of shard count.
        let mut q2 = RepairQueue::default();
        let n2 = MAX_REPAIR_QUEUE_BYTES / 2048 + 1;
        ring.insert_frame(5, true, &vec![Bytes::from(vec![4; 2048]); n2], 6.0, now);
        for idx in 0..n2 {
            let req = NackShardsDatagram::from_missing_indices(5, true, &[idx as u16]).unwrap();
            let repair = ring.repair_candidates(&req, now).pop().unwrap();
            assert_eq!(q2.admit(repair, &ring, now, &mut stats), idx < n2 - 1);
        }
        assert_eq!(q2.bytes, MAX_REPAIR_QUEUE_BYTES);
        let rejected = NackShardsDatagram::from_missing_indices(5, true, &[(n2-1) as u16]).unwrap();
        assert!(!ring.repair_candidates(&rejected, now).is_empty());
        // Full keyframe queue protected; no eviction to make room for delta repair.
        let delta = NackShardsDatagram::from_missing_indices(3, false, &[0]).unwrap();
        assert!(!q2.admit(ring.repair_candidates(&delta, now).pop().unwrap(), &ring, now, &mut stats));
        q2.clear_waiting();
        assert!(q2.admit(ring.repair_candidates(&rejected, now).pop().unwrap(), &ring, now, &mut stats));
    }

    #[test]
    fn repair_byte_credits_are_bounded_and_updates_do_not_mint_bursts() {
        let t0 = Instant::now();
        let mut budget = RepairBudget::new(1800, t0);
        let burst = budget.burst as usize;
        assert_eq!(burst, REPAIR_MIN_BURST_BYTES as usize);
        assert!(budget.wait_for(burst, t0).is_zero());
        budget.consume(burst);
        let wait = budget.wait_for(1_000, t0);
        assert_eq!(wait.as_micros(), 17_777);
        budget.set_wire_kbps(1800, t0);
        assert_eq!(budget.wait_for(1_000, t0), wait);
        let future = t0 + wait + Duration::from_nanos(1);
        assert!(budget.wait_for(1_000, future).is_zero());
        budget.consume(1_000);
        budget.set_wire_kbps(12_000, future);
        assert!(!budget.wait_for(1_000, future).is_zero());
        // A concurrent caller may provide an older observation. It cannot rewind the refill clock.
        let before = budget.credits;
        budget.refill(t0);
        budget.refill(future);
        assert_eq!(budget.credits, before);
        let far = future + Duration::from_secs(10);
        assert!(budget.wait_for(budget.burst as usize, far).is_zero());
        assert!(budget.credits <= budget.burst);
    }


    #[test]
    fn selected_but_not_handed_off_is_rechecked_for_expiry_and_close() {
        let t0 = Instant::now();
        let p = MicroPacer::new(Arc::new(|_| {}));
        let mut s = p.shared.0.lock().unwrap();
        s.retransmit_ring.insert_frame(17, true, &[Bytes::from_static(&[7; 1000])], 350.0, t0);
        let req = NackShardsDatagram::from_missing_indices(17,true,&[0]).unwrap();
        let repair = s.retransmit_ring.repair_candidates(&req, t0).pop().unwrap();
        s.repair_queue.active = Some(repair.key);
        s.repair_budget.consume(1000);
        let prior = s.repair_budget.credits;
        assert!(!s.prepare_repair_handoff(&repair, t0 + MAX_KEYFRAME_REPAIR_WAIT));
        assert_eq!(s.stats.nack_shards_sent,0);
        assert_eq!(s.stats.nack_bytes_dispatched,0);
        assert_eq!(s.stats.nack_shards_dropped_expired,1);
        assert_eq!(s.repair_budget.credits, prior+1000.0);
        assert!(s.repair_queue.active.is_none());
        let retry = s.retransmit_ring.repair_candidates(&req,t0 + MAX_KEYFRAME_REPAIR_WAIT).pop().unwrap();
        s.repair_queue.active = Some(retry.key);
        s.repair_budget.consume(1000);
        s.shutdown = true;
        assert!(!s.prepare_repair_handoff(&retry,t0 + MAX_KEYFRAME_REPAIR_WAIT));
        assert_eq!(s.stats.nack_shards_sent,0);
        assert_eq!(s.stats.nack_shards_dropped_expired,1);
        assert!(s.repair_queue.active.is_none());
    }

    #[test]
    fn repair_only_pending_age_and_active_dedup_on_real_worker() {
        let (entered_tx, entered_rx) = std::sync::mpsc::channel();
        let (release_tx, release_rx) = std::sync::mpsc::channel();
        let gate = Mutex::new(Some(release_rx));
        let (tag_tx, tag_rx) = std::sync::mpsc::channel::<u8>();
        let pacer = MicroPacer::new(Arc::new(move |p| {
            if let Some(rx) = gate.lock().unwrap().take() {
                entered_tx.send(()).unwrap();
                rx.recv_timeout(Duration::from_secs(2)).unwrap();
            }
            let _ = tag_tx.send(p[0]);
        }));
        let parts = [Bytes::from_static(&[7; 1000]), Bytes::from_static(&[8; 1000])];
        pacer.record_lan_fast_frame(12, true, &parts, 6.0);
        let req = NackShardsDatagram::from_missing_indices(12, true, &[0, 1]).unwrap();
        assert_eq!(pacer.handle_nack(req), 2);
        entered_rx.recv_timeout(Duration::from_secs(1)).unwrap();
        std::thread::sleep(Duration::from_millis(20));
        let (bytes, age) = pacer.pending_sample().unwrap();
        assert_eq!(bytes, 1000, "only waiting repair bytes, not the dispatched sink item");
        assert!(age >= Duration::from_millis(15), "repair-only queue age must not be zero");
        assert_eq!(pacer.handle_nack(req), 0, "both queued and active repair coalesce across previous cooldown");
        release_tx.send(()).unwrap();
        assert_eq!(tag_rx.recv_timeout(Duration::from_secs(1)).unwrap(), 7);
        assert_eq!(tag_rx.recv_timeout(Duration::from_secs(1)).unwrap(), 8);
        // Allow the real handoff completion to establish a cooldown, then a legitimate new NACK.
        std::thread::sleep(Duration::from_millis(20));
        assert_eq!(pacer.handle_nack(req), 2);
        assert_eq!(tag_rx.recv_timeout(Duration::from_secs(1)).unwrap(), 7);
        assert_eq!(tag_rx.recv_timeout(Duration::from_secs(1)).unwrap(), 8);
        assert_eq!(pacer.stats().nack_shards_sent, 4);
        assert_eq!(pacer.stats().nack_bytes_dispatched, 4000);
    }


    #[test]
    fn expired_waiting_repair_is_not_emitted_but_cached_retry_can_recover() {
        let (entered_tx, entered_rx) = std::sync::mpsc::channel();
        let (release_tx, release_rx) = std::sync::mpsc::channel();
        let gate = Mutex::new(Some(release_rx));
        let (out_tx, out_rx) = std::sync::mpsc::channel::<u8>();
        let pacer = MicroPacer::new(Arc::new(move |p| {
            if let Some(rx) = gate.lock().unwrap().take() {
                entered_tx.send(()).unwrap();
                rx.recv_timeout(Duration::from_secs(2)).unwrap();
            }
            let _ = out_tx.send(p[0]);
        }));
        // A high RTT keyframe has a long cache lifetime but a separate bounded local wait.
        pacer.record_lan_fast_frame(8, true, &[Bytes::from_static(&[7; 1000]), Bytes::from_static(&[8; 1000])], 350.0);
        let request = NackShardsDatagram::from_missing_indices(8,true,&[0,1]).unwrap();
        assert_eq!(pacer.handle_nack(request), 2);
        entered_rx.recv_timeout(Duration::from_secs(1)).unwrap();
        std::thread::sleep(MAX_KEYFRAME_REPAIR_WAIT + Duration::from_millis(20));
        release_tx.send(()).unwrap();
        assert_eq!(out_rx.recv_timeout(Duration::from_secs(1)).unwrap(),7);
        let until = Instant::now() + Duration::from_secs(1);
        while !pacer.is_queue_empty() && Instant::now() < until {
            std::thread::sleep(Duration::from_millis(1));
        }
        assert!(pacer.is_queue_empty());
        assert!(out_rx.try_recv().is_err(), "the expired waiting shard must not be sent");
        assert_eq!(pacer.stats().nack_shards_dropped_expired,1);
        let retry = NackShardsDatagram::from_missing_indices(8,true,&[1]).unwrap();
        assert_eq!(pacer.handle_nack(retry),1, "a locally expired shard must not burn the real retry cooldown");
        assert_eq!(out_rx.recv_timeout(Duration::from_secs(1)).unwrap(),8);
    }

    #[test]
    fn repair_burst_cannot_starve_ready_regular_video() {
        let (entered_tx, entered_rx) = std::sync::mpsc::channel();
        let (release_tx, release_rx) = std::sync::mpsc::channel();
        let gate = Mutex::new(Some(release_rx));
        let (out_tx, out_rx) = std::sync::mpsc::channel::<u8>();
        let pacer = MicroPacer::new(Arc::new(move |p| {
            if let Some(rx) = gate.lock().unwrap().take() {
                entered_tx.send(()).unwrap();
                rx.recv_timeout(Duration::from_secs(2)).unwrap();
            }
            let _ = out_tx.send(p[0]);
        }));
        let cached = vec![Bytes::from_static(&[77u8; 1000]); 8];
        pacer.record_lan_fast_frame(10, true, &cached, 6.0);
        let request = NackShardsDatagram::from_missing_indices(10, true, &[0,1,2,3,4,5,6,7]).unwrap();
        assert_eq!(pacer.handle_nack(request), 8);
        entered_rx.recv_timeout(Duration::from_secs(1)).unwrap();
        assert_eq!(pacer.enqueue_frame_routed_checked(11, false, vec![Bytes::from_static(&[99; 1000])], 12_000, 80.0, false, false), EnqueueOutcome::Queued);
        release_tx.send(()).unwrap();
        let values: Vec<u8> = (0..9).map(|_| out_rx.recv_timeout(Duration::from_secs(1)).unwrap()).collect();
        let pos = values.iter().position(|&x| x == 99).unwrap();
        assert!(pos > 0 && pos <= usize::from(MAX_CONSECUTIVE_REPAIR_SHARDS), "repair preemption remains, but normal video must not starve: {values:?}");
        assert_eq!(values.iter().filter(|&&v| v==77).count(), 8, "all valid repairs still sent");
    }

    #[test]
    fn repair_shutdown_drops_waiting_not_already_dispatched() {
        let (entered_tx, entered_rx) = std::sync::mpsc::channel();
        let (release_tx, release_rx) = std::sync::mpsc::channel();
        let gate = Mutex::new(Some(release_rx));
        let count = Arc::new(AtomicUsize::new(0));
        let c = count.clone();
        let pacer = MicroPacer::new(Arc::new(move |_| {
            c.fetch_add(1, Ordering::Relaxed);
            if let Some(rx) = gate.lock().unwrap().take() {
                entered_tx.send(()).unwrap();
                rx.recv_timeout(Duration::from_secs(2)).unwrap();
            }
        }));
        pacer.record_lan_fast_frame(10, true, &vec![Bytes::from_static(&[9; 1000]); 6], 6.0);
        let request = NackShardsDatagram::from_missing_indices(10,true,&[0,1,2,3,4,5]).unwrap();
        assert_eq!(pacer.handle_nack(request),6);
        entered_rx.recv_timeout(Duration::from_secs(1)).unwrap();
        let shared = pacer.shared.clone();
        let close = std::thread::spawn(move || drop(pacer));
        let deadline = Instant::now() + Duration::from_secs(1);
        while !shared.0.lock().unwrap().shutdown && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(1));
        }
        {
            let s = shared.0.lock().unwrap();
            assert!(s.shutdown);
            assert!(s.repair_queue.items.is_empty());
            assert!(s.repair_queue.pending.is_empty());
            assert_eq!(s.repair_queue.bytes,0);
        }
        release_tx.send(()).unwrap();
        close.join().unwrap();
        assert_eq!(count.load(Ordering::Relaxed),1, "only the already-dispatched sink callback may finish");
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
        let shards: Vec<Bytes> = (0..LAN_DIRECT_BURST_SHARDS as u8)
            .map(|i| Bytes::from(vec![i; 1100]))
            .collect();
        pacer.enqueue_frame(42, false, shards, 40_000, 1.2, true);
        let elapsed = t0.elapsed();
        assert_eq!(count.load(Ordering::Relaxed), LAN_DIRECT_BURST_SHARDS);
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
        // Enqueue two large keyframes at slow wire speed so paced_queue stays saturated with protected keyframes.
        let half = (MAX_PACED_QUEUE_SHARDS / 2) + 64;
        let kf1: Vec<Bytes> = (0..half).map(|i| Bytes::from(vec![(i & 0xFF) as u8; 1100])).collect();
        let kf2: Vec<Bytes> = (0..half).map(|i| Bytes::from(vec![(i & 0xFF) as u8; 1100])).collect();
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
    fn pacer_overflow_on_pframe_never_silently_evicts_older_pframe_without_signaling() {
        // Hold the sink so the worker cannot drain a variable number of
        // shards while this test constructs its large synthetic frames.
        let (release, blocked) = std::sync::mpsc::channel::<()>();
        let gate = Mutex::new(Some(blocked));
        let pacer = MicroPacer::new(Arc::new(move |_| {
            if let Some(rx) = gate.lock().unwrap().take() {
                let _ = rx.recv_timeout(Duration::from_secs(3));
            }
        }));
        // Fill paced_queue with unsent P-frames near MAX_PACED_QUEUE_SHARDS at slow wire rate.
        let chunk = 512usize;
        for fid in 1..=5u32 {
            let pf: Vec<Bytes> = (0..chunk).map(|i| Bytes::from(vec![(i & 0xFF) as u8; 1000])).collect();
            let _ = pacer.enqueue_frame_routed_checked(fid, false, pf, 2_000, 120.0, false, false);
        }
        // Next P-frame pushing past MAX_PACED_QUEUE_SHARDS MUST return DroppedOverflow so
        // upstream halts dependent P-frames and emits a recovery IDR instead of breaking DPB!
        let overflow_pf: Vec<Bytes> = (0..1024).map(|i| Bytes::from(vec![(i & 0xFF) as u8; 1000])).collect();
        let outcome = pacer.enqueue_frame_routed_checked(6, false, overflow_pf, 2_000, 120.0, false, false);
        // The rejected frame was never put on the transport. Do not
        // let its data evict valid repair data or bypass the recovery IDR.
        let rejected_nack = NackShardsDatagram::from_missing_indices(6, false, &[0]).unwrap();
        let cached_rejected = pacer.handle_nack(rejected_nack);
        let admitted = pacer.stats().frames_enqueued;
        drop(release);
        assert_eq!(cached_rejected, 0);
        assert_eq!(admitted, 5);
        assert_eq!(
            outcome,
            EnqueueOutcome::DroppedOverflow,
            "P-frame overflow must signal DroppedOverflow to caller rather than silently evicting older P-frames"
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
    fn keyframe_eviction_never_truncates_in_flight_pframe() {
        let sent_tags = Arc::new(Mutex::new(Vec::<u8>::new()));
        let tx = sent_tags.clone();
        let pacer = MicroPacer::new(Arc::new(move |pkt: Bytes| {
            tx.lock().unwrap().push(pkt[0]);
        }));
        // Enqueue P-frame 1 (40 shards, tag 1) + unsent P-frame 2 (40 shards, tag 2) at slow rate
        let p1: Vec<Bytes> = (0..40).map(|_| Bytes::from(vec![1u8; 1000])).collect();
        let p2: Vec<Bytes> = (0..40).map(|_| Bytes::from(vec![2u8; 1000])).collect();
        pacer.enqueue_frame(1, false, p1, 4_000, 40.0, false);
        pacer.enqueue_frame(2, false, p2, 4_000, 40.0, false);
        // Wait just enough for frame 1 to emit at least 1 shard (becoming in-flight)
        let wait_start = Instant::now();
        while wait_start.elapsed() < Duration::from_millis(40) {
            if sent_tags.lock().unwrap().iter().any(|&t| t == 1) {
                break;
            }
            std::thread::sleep(Duration::from_millis(1));
        }
        // Enqueue a fresh keyframe (tag 9) while >64 shards are queued: must keep ALL remaining shards of in-flight frame 1!
        let kf: Vec<Bytes> = (0..12).map(|_| Bytes::from(vec![9u8; 1000])).collect();
        pacer.enqueue_frame(3, true, kf, 4_000, 40.0, false);
        let deadline = Instant::now() + Duration::from_millis(250);
        while Instant::now() < deadline {
            if sent_tags.lock().unwrap().iter().filter(|&&t| t == 9).count() >= 12 {
                break;
            }
            std::thread::sleep(Duration::from_millis(2));
        }
        let log = sent_tags.lock().unwrap();
        let f1_count = log.iter().filter(|&&t| t == 1).count();
        assert_eq!(f1_count, 40, "in-flight P-frame 1 must never be truncated mid-frame (sent {f1_count}/40)");
    }

    #[test]
    fn lan_keyframe_spread_prevents_wifi_burst_overflow_while_pframe_stays_tight() {
        let idr_spread = MicroPacer::compute_lan_light_spread_window_for_fps_kind(140, 120, true);
        assert!(
            idr_spread >= Duration::from_millis(12) && idr_spread <= Duration::from_millis(18),
            "140-shard 1440P/4K LAN IDR must disperse smoothly across 12..18ms, got {idr_spread:?}"
        );
        let p_spread = MicroPacer::compute_lan_light_spread_window_for_fps_kind(28, 120, false);
        assert!(
            p_spread >= Duration::from_millis(1) && p_spread <= Duration::from_millis(5),
            "LAN P-frame dispersion must stay ultra-tight (<=5ms), got {p_spread:?}"
        );
    }

    #[test]
    fn rlnc_retransmit_ring_indexes_source_shards_past_interleaved_repairs() {
        use crate::fec::{FecDecoder, FrameMeta, FrameTelemetryV2, SlidingRlncEncoder};
        use qlink_proto::media::FLAG_RLNC_REPAIR;

        let t0 = Instant::now();
        let raw: Vec<u8> = (0..32 * 1024).map(|i| ((i * 37 + 11) & 0xFF) as u8).collect();
        let mut enc = SlidingRlncEncoder::new();
        let pkts = enc
            .encode_frame_with_mtu(
                &raw,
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
                0.20,
                1066,
                1200,
                t0,
            )
            .unwrap();

        let repair_count = pkts
            .iter()
            .filter(|p| p.len() >= 3 && (p[2] & FLAG_RLNC_REPAIR) != 0)
            .count();
        assert!(repair_count >= 3, "expected interleaved RLNC repair packets");

        let mut ring = RetransmitRing::default();
        ring.insert_frame(1, true, &pkts, 30.0, t0);

        let mut dec = FecDecoder::new();
        dec.set_rtt_ms(30.0);
        let mut nacks = Vec::new();
        let mut data_shards = 0u16;
        for pkt in &pkts {
            if pkt.len() >= 3 && (pkt[2] & FLAG_RLNC_REPAIR) != 0 {
                // Drop repair packets so recovery relies on 0x24 selective NACK.
                continue;
            }
            let (hdr, _) = RlncSourceHeader::decode(pkt.clone()).unwrap();
            data_shards = hdr.data_shards;
            if hdr.shard_index == 18 || hdr.shard_index == 22 {
                continue;
            }
            let out = dec.push_datagram(pkt.clone(), t0);
            assert!(out.completed.is_empty());
            nacks.extend(out.nack_requests);
        }
        assert!(data_shards > 24, "expected k > 24, got {data_shards}");
        assert_eq!(nacks.len(), 1, "expected 0x24 NACK for missing tail shards");
        assert_eq!(nacks[0].missing_indices(), vec![18, 22]);

        let resent = ring.lookup_nack(&nacks[0], t0 + Duration::from_millis(5));
        assert_eq!(resent.len(), 2);
        let resent_indices: Vec<u16> = resent
            .iter()
            .map(|p| {
                let (hdr, _) = RlncSourceHeader::decode(p.clone())
                    .expect("NACK retransmit must return RLNC source shard, not repair packet");
                assert_eq!(hdr.frame_id, 1);
                hdr.shard_index
            })
            .collect();
        assert_eq!(resent_indices, vec![18, 22]);

        let mut completed = None;
        for pkt in resent {
            let out = dec.push_datagram(pkt, t0 + Duration::from_millis(10));
            if let Some(frame) = out.completed.into_iter().next() {
                completed = Some(frame);
            }
        }
        let frame = completed.expect("IDR frame must complete once NACKed RLNC shards arrive");
        assert_eq!(frame.frame_id, 1);
        assert!(frame.keyframe);
        assert_eq!(frame.data.as_ref(), raw.as_slice());
    }

    #[test]
    fn micro_pacer_never_drops_keyframe_tail_shards_and_resets_timeline_on_switch_path() {
        let delivered = Arc::new(Mutex::new(Vec::<(u8, u16)>::new()));
        let tx = delivered.clone();
        let pacer = MicroPacer::new(Arc::new(move |pkt: Bytes| {
            let tag = pkt[0];
            let seq = u16::from_le_bytes([pkt[1], pkt[2]]);
            tx.lock().unwrap().push((tag, seq));
        }));

        // Saturate paced_queue near MAX_PACED_QUEUE_SHARDS with slow-paced P-frames (tag = 1).
        for fid in 1..=60u32 {
            let pf: Vec<Bytes> = (0..50u16)
                .map(|i| {
                    let mut b = vec![1u8; 1000];
                    let bytes = i.to_le_bytes();
                    b[1] = bytes[0];
                    b[2] = bytes[1];
                    Bytes::from(b)
                })
                .collect();
            pacer.enqueue_frame_routed_checked(fid, false, pf, 2_000, 120.0, false, true);
        }

        // Enqueue a large 120-shard IDR keyframe (tag = 9): all 120 shards (including tail) MUST survive!
        let kf_count = 120u16;
        let kf: Vec<Bytes> = (0..kf_count)
            .map(|i| {
                let mut b = vec![9u8; 1000];
                let bytes = i.to_le_bytes();
                b[1] = bytes[0];
                b[2] = bytes[1];
                Bytes::from(b)
            })
            .collect();
        let outcome = pacer.enqueue_frame_routed_checked(99, true, kf, 2_000, 120.0, false, true);
        assert_eq!(outcome, EnqueueOutcome::Queued);

        // Simulate SwitchPath route promotion -> reset_pacing_timeline collapses slow Relay deadlines!
        pacer.reset_pacing_timeline();

        let deadline = Instant::now() + Duration::from_millis(250);
        while Instant::now() < deadline {
            let kf_seqs: usize = delivered
                .lock()
                .unwrap()
                .iter()
                .filter(|&&(tag, _)| tag == 9)
                .count();
            if kf_seqs >= kf_count as usize {
                break;
            }
            std::thread::sleep(Duration::from_millis(2));
        }
        let mut got_seqs: Vec<u16> = delivered
            .lock()
            .unwrap()
            .iter()
            .filter_map(|&(tag, seq)| if tag == 9 { Some(seq) } else { None })
            .collect();
        got_seqs.sort_unstable();
        let expected: Vec<u16> = (0..kf_count).collect();
        assert_eq!(
            got_seqs, expected,
            "MicroPacer must deliver 100% of keyframe shards including tail shards without dropping"
        );
    }

    #[test]
    fn external_wire_budget_reference_binds_pacing_and_diagnostics() {
        let p = MicroPacer::new(Arc::new(|_| {}));
        assert_eq!(p.effective_wire_budget_kbps(10_000), 10_000);
        p.sync_single_loop_budget_kbps(6_500);
        assert_eq!(p.effective_wire_budget_kbps(10_000), 6_500);
        p.sync_single_loop_budget_kbps(20_000);
        assert_eq!(p.effective_wire_budget_kbps(10_000), 10_000);
        p.sync_single_loop_budget_kbps(0);
        assert_eq!(p.effective_wire_budget_kbps(10_000), 10_000);
    }

    #[test]
    fn direct_and_retransmitted_shards_stamp_the_same_transport_clock() {
        let (tx, rx) = std::sync::mpsc::channel::<Bytes>();
        let pacer = MicroPacer::new(Arc::new(move |pkt| { let _ = tx.send(pkt); }));
        let origin = Instant::now() - Duration::from_secs(2);
        pacer.set_wire_clock_origin(origin);
        assert_eq!(pacer.wire_clock_origin(), Some(origin));
        let start_ms = origin.elapsed().as_millis() as u16;
        let mut raw = vec![0u8; 40];
        raw[0] = MEDIA_VIDEO_SHARD_V2;
        raw[27] = 5; // Deliberately stale frame-creation timestamp.
        assert_eq!(
            pacer.enqueue_frame_routed_checked(9, true, vec![Bytes::from(raw)], 10_000, 5.0, true, false),
            EnqueueOutcome::DirectSent,
        );
        let sent = rx.recv_timeout(Duration::from_secs(1)).unwrap();
        let first = u16::from_be_bytes([sent[26], sent[27]]);
        assert!(first >= start_ms && first <= origin.elapsed().as_millis() as u16);
        let nack = NackShardsDatagram::from_missing_indices(9, true, &[0]).unwrap();
        assert_eq!(pacer.handle_nack(nack), 1);
        let repaired = rx.recv_timeout(Duration::from_secs(1)).unwrap();
        let repair_stamp = u16::from_be_bytes([repaired[26], repaired[27]]);
        assert!(repair_stamp >= first && repair_stamp <= origin.elapsed().as_millis() as u16);
    }

    #[test]
    fn wire_stamp_preserves_cached_original_and_reuses_exclusive_packet() {
        let origin = Instant::now();
        let mut data = vec![0; 128];
        data[0] = MEDIA_VIDEO_SHARD_V2;
        let original = Bytes::from(data);
        let stamped = stamp_wire_send_ts_ms_low(original.clone(), origin, origin + Duration::from_millis(15));
        assert_eq!(&original[26..28], &[0, 0]);
        assert_eq!(&stamped[26..28], &[0, 15]);
        let ptr = original.as_ptr();
        let unique = stamp_wire_send_ts_ms_low(original, origin, origin + Duration::from_millis(65_578));
        assert_eq!(unique.as_ptr(), ptr);
        assert_eq!(&unique[26..28], &[0, 42]);
        assert_eq!(&unique[28..], &stamped[28..]);
    }

    #[test]
    fn pacer_wire_send_ts_rewrite_and_flush_stale_non_inflight() {
        let origin = Instant::now();
        let mut raw = vec![0u8; 40];
        raw[0] = MEDIA_VIDEO_SHARD_V2;
        raw[26] = 0x00;
        raw[27] = 0x05;
        let stamped = stamp_wire_send_ts_ms_low(
            Bytes::from(raw),
            origin,
            origin + Duration::from_millis(42),
        );
        assert_eq!(u16::from_be_bytes([stamped[26], stamped[27]]), 42);

        let sent = Arc::new(AtomicUsize::new(0));
        let sent_c = sent.clone();
        let pacer = MicroPacer::new(Arc::new(move |_| {
            sent_c.fetch_add(1, Ordering::Relaxed);
        }));
        let big_kf: Vec<Bytes> = (0..120).map(|_| Bytes::from(vec![0x11u8; 1000])).collect();
        let _ = pacer.enqueue_frame_routed_checked(101, true, big_kf, 4_000, 45.0, false, false);
        let stale_p: Vec<Bytes> = (0..20).map(|_| Bytes::from(vec![0x11u8; 1000])).collect();
        let _ = pacer.enqueue_frame_routed_checked(102, false, stale_p, 4_000, 45.0, false, false);
        let flushed = pacer.flush_stale_non_inflight();
        assert!(
            flushed >= 20,
            "flush_stale_non_inflight must immediately discard queued stale frames, dropped={flushed}"
        );
    }

    struct SmoothWanGuard {
        prev: Option<std::ffi::OsString>,
    }
    impl SmoothWanGuard {
        fn set(val: Option<&str>) -> Self {
            let prev = std::env::var_os("QLINK_SMOOTH_WAN");
            match val {
                Some(v) => std::env::set_var("QLINK_SMOOTH_WAN", v),
                None => std::env::remove_var("QLINK_SMOOTH_WAN"),
            }
            Self { prev }
        }
    }
    impl Drop for SmoothWanGuard {
        fn drop(&mut self) {
            match self.prev.take() {
                Some(v) => std::env::set_var("QLINK_SMOOTH_WAN", v),
                None => std::env::remove_var("QLINK_SMOOTH_WAN"),
            }
        }
    }

    fn exercise_smooth_wan_workload(is_relay: bool) -> u64 {
        let before = qlink_proto::exp_flags::exp_flag_trigger_count(
            qlink_proto::exp_flags::ExpFlag::SmoothWan,
        );
        let pacer = MicroPacer::new(Arc::new(|_| {}));
        // 12 shards * 1200B = 14.4 KiB @ 6 Mbps direct WAN -> wire time ~14.8ms > 6ms default cap.
        let shards: Vec<Bytes> = (0..12u8).map(|i| Bytes::from(vec![i; 1200])).collect();
        let outcome = pacer.enqueue_frame_routed_checked_with_hotspot(
            77,
            false,
            shards,
            6_000,
            45.0,
            false,
            is_relay,
            false,
            60,
        );
        assert_eq!(outcome, EnqueueOutcome::Queued);
        let _ = pacer.flush_stale_non_inflight();
        qlink_proto::exp_flags::exp_flag_trigger_count(qlink_proto::exp_flags::ExpFlag::SmoothWan)
            .saturating_sub(before)
    }

    #[test]
    fn smooth_wan_flag_triggers_only_when_enabled() {
        let delta_off = {
            let _g = SmoothWanGuard::set(Some("0"));
            exercise_smooth_wan_workload(false)
        };
        assert_eq!(delta_off, 0, "QLINK_SMOOTH_WAN=0 must not trigger");

        let (delta_direct, delta_relay) = {
            let _g = SmoothWanGuard::set(Some("1"));
            (
                exercise_smooth_wan_workload(false),
                exercise_smooth_wan_workload(true),
            )
        };
        assert!(delta_direct > 0, "QLINK_SMOOTH_WAN=1 must trigger on direct WAN P-frame");
        assert_eq!(delta_relay, 0, "QLINK_SMOOTH_WAN=1 must not alter relay P-frame cap");
    }

    #[test]
    fn smooth_wan_env_activation_probe() {
        let enabled = std::env::var("QLINK_SMOOTH_WAN").is_ok_and(|v| v == "1");
        let delta = exercise_smooth_wan_workload(false);
        println!("EXP_FLAG_TRIGGER:QLINK_SMOOTH_WAN={delta}");
        if enabled {
            assert!(delta > 0, "QLINK_SMOOTH_WAN=1 probe must trigger");
        } else {
            assert_eq!(delta, 0, "QLINK_SMOOTH_WAN=0 probe must not trigger");
        }
    }
}
