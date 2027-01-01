//! Low-latency frame pipeline helpers:
//! - `DependencyGate`: prevents broken P-frame chains after queue overflow.
//! - `WallClockTimeline`: real-time 90kHz RTP timestamp pacing.
//! - `BatchDecodeScheduler`: viewer-side bounded 8-unit / 4ms batching, presenting only the newest decoded picture.

use std::collections::VecDeque;
use std::time::{Duration, Instant};
use tokio::sync::mpsc;

pub const RTP_CLOCK: u64 = 90_000;

/// Pace capture starts even when the backend (GDI) returns immediately.
/// An overrun starts a new interval instead of building a catch-up burst.
pub struct FrameCadence {
    next: Instant,
}

impl FrameCadence {
    pub fn new(now: Instant) -> Self {
        Self { next: now }
    }

    pub fn delay(&self, now: Instant) -> Duration {
        self.next.saturating_duration_since(now)
    }

    pub fn started(&mut self, now: Instant, interval: Duration) {
        // Fixed-phase pacing: advance from the previous deadline so tiny wakeup jitter never
        // accumulates into 40-55fps drift, while re-anchoring cleanly after idle gaps (>1 interval)
        // so we never emit a catch-up burst above target FPS!
        let candidate = self.next + interval;
        if candidate <= now || candidate > now + interval * 2 {
            self.next = now + interval;
        } else {
            self.next = candidate;
        }
    }
}

/// Event-driven capture rate limiter for DXGI / WGC (M2):
/// - Idle screen -> `deficit() == ZERO`, so `AcquireNextFrame(wait_ms)` blocks directly on DWM
///   and wakes in <0.5ms the instant pixels change (eliminating 8-37ms fixed-phase wait!).
/// - High-refresh monitors (144/240Hz) -> enforces `min_interval - vsync_slack` so target FPS is capped.
pub struct CaptureRateLimiter {
    last_emit: Option<Instant>,
    next_deadline: Option<Instant>,
    vsync_slack: Duration,
}

impl Default for CaptureRateLimiter {
    fn default() -> Self {
        Self::new()
    }
}

impl CaptureRateLimiter {
    pub fn new() -> Self {
        Self {
            last_emit: None,
            next_deadline: None,
            vsync_slack: Duration::from_micros(2000),
        }
    }

    /// Drift-free phase-locked deficit:
    /// - High-refresh targets (>=90fps, e.g. 144Hz on a 300Hz display where VSync #2 is 6.67ms and
    ///   VSync #3 is 10.0ms) get a 2.0ms slack + phase-locked deadline so 0.5ms OS timer jitter
    ///   NEVER misses VSync #2 and collapses 144Hz down to 100-110fps!
    pub fn deficit(&self, now: Instant, min_interval: Duration) -> Duration {
        let Some(last) = self.last_emit else {
            return Duration::ZERO;
        };
        let idle_reset = min_interval.saturating_mul(2);
        if now.saturating_duration_since(last) >= idle_reset {
            return Duration::ZERO;
        }
        let slack = if min_interval <= Duration::from_millis(12) {
            self.vsync_slack.min(min_interval / 3)
        } else {
            self.vsync_slack.min(min_interval / 10)
        };
        let deadline = self
            .next_deadline
            .unwrap_or(last + min_interval)
            .checked_sub(slack)
            .unwrap_or(last);
        deadline.saturating_duration_since(now)
    }

    pub fn record_emitted(&mut self, now: Instant) {
        self.last_emit = Some(now);
        self.next_deadline = None;
    }

    /// Advances the phase-locked deadline without accumulating Windows timer overshoot.
    pub fn record_emitted_with_interval(&mut self, now: Instant, min_interval: Duration) {
        self.last_emit = Some(now);
        let next = match self.next_deadline {
            Some(prev) if now.saturating_duration_since(prev) < min_interval => prev + min_interval,
            _ => now + min_interval,
        };
        self.next_deadline = Some(next);
    }
}

/// Adaptive static desktop heartbeat interval (saves >95% mobile/LAN traffic on idle screens):
/// - Just settled (< 1.5s since desktop damage): 15 fps (67ms) for crisp cursor/animation tail.
/// - Quiet static (1.5s..4s): 4 fps (250ms) light keepalive.
/// - Deep static (>= 4s): 2 fps (500ms) on LAN/P2P, 1 fps (1000ms) on Relay/Hotspot.
pub fn static_keepalive_interval(
    since_last_damage: Duration,
    is_relay_or_hotspot: bool,
) -> Duration {
    if since_last_damage < Duration::from_millis(1500) {
        Duration::from_millis(67)
    } else if since_last_damage < Duration::from_secs(4) {
        Duration::from_millis(250)
    } else if is_relay_or_hotspot {
        Duration::from_millis(1000)
    } else {
        Duration::from_millis(500)
    }
}

/// Real-time 90kHz timestamp generator driven by actual frame completion time.
pub struct WallClockTimeline {
    origin: Option<Instant>,
}

impl Default for WallClockTimeline {
    fn default() -> Self {
        Self { origin: None }
    }
}

impl WallClockTimeline {
    pub fn stamp(&mut self, completed_at: Instant) -> u32 {
        let origin = *self.origin.get_or_insert(completed_at);
        let elapsed_ns = completed_at.saturating_duration_since(origin).as_nanos();
        ((elapsed_ns * u128::from(RTP_CLOCK)) / 1_000_000_000) as u32
    }
}

/// Ensures P-frames are never pushed after a drop until the next independent IDR/IRAP frame arrives.
///
/// The gate only controls dependency state. Queue eviction belongs to the owner of
/// the receiver, because `tokio::mpsc::Sender` cannot remove an already queued item.
pub struct DependencyGate {
    needs_idr: bool,
}
impl Default for DependencyGate {
    fn default() -> Self {
        Self { needs_idr: true }
    }
}

impl DependencyGate {
    pub fn submit<T>(&mut self, tx: &mpsc::Sender<T>, frame: T, is_keyframe: bool) -> bool {
        if self.needs_idr && !is_keyframe {
            return false;
        }
        match tx.try_send(frame) {
            Ok(()) => {
                self.needs_idr = false;
                true
            }
            Err(mpsc::error::TrySendError::Full(_)) => {
                self.needs_idr = true;
                false
            }
            Err(mpsc::error::TrySendError::Closed(_)) => false,
        }
    }

    pub fn require_idr(&mut self) {
        self.needs_idr = true;
    }
}

/// Result of pushing one frame into a [`FrameQueueTx`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PushOutcome {
    /// Frame queued. `superseded` counts older queued frames removed by a new keyframe.
    Queued { superseded: usize },
    /// Frame dropped because the local consumer queue was full (genuine local backpressure).
    /// Transitions the queue into `needs_idr` and warrants counting as a local drop + requesting an IDR.
    Overflow,
    /// P-frame skipped because the queue is already waiting for a keyframe (startup or post-drop).
    /// Must NOT be counted as an additional local decode drop or trigger an IDR storm.
    WaitingForIdr,
    /// Receiver is gone; the producer should stop.
    Closed,
}

/// Returned by [`FrameQueueRx::try_recv`] when no frame is ready.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TryRecvError {
    Empty,
    Disconnected,
}

struct QueuedFrame<T> {
    frame: T,
    enqueued_at: Instant,
}

/// Local compressed-frame queue only: neither network RTT nor decode/present latency.
/// Empty queues have no oldest-age sample; zero means a real immediate sample.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FrameQueueSnapshot {
    pub depth: usize,
    pub oldest_age: Option<Duration>,
}

/// Lifetime queue outcomes. Superseded frames were accepted earlier, while
/// overflow and waiting frames never entered the queue. These are distinct
/// from missing transport shards and from actual decoder or display drops.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct FrameQueueTotals {
    pub accepted: u64,
    pub superseded: u64,
    pub overflow: u64,
    pub waiting_for_idr: u64,
    pub peak_depth: usize,
}

impl FrameQueueTotals {
    pub fn offered(&self) -> u64 {
        self.accepted + self.overflow + self.waiting_for_idr
    }
}

struct FrameQueueState<T> {
    queue: VecDeque<QueuedFrame<T>>,
    totals: FrameQueueTotals,
    needs_idr: bool,
    tx_closed: bool,
    rx_closed: bool,
}

struct FrameQueueShared<T> {
    state: std::sync::Mutex<FrameQueueState<T>>,
    notify: tokio::sync::Notify,
    capacity: usize,
}

/// Bounded keyframe-priority frame queue (single producer, single consumer).
///
/// Differs from a plain bounded channel in one way that matters for recovery:
/// a keyframe is never rejected because the queue is full. It replaces every
/// older queued frame, because a newer independent frame makes them stale.
/// P-frames are rejected while full or while the dependency chain is broken.
/// Memory stays bounded by `capacity` and the producer never blocks.
pub fn frame_queue<T>(capacity: usize) -> (FrameQueueTx<T>, FrameQueueRx<T>) {
    let capacity = capacity.max(1);
    let shared = std::sync::Arc::new(FrameQueueShared {
        state: std::sync::Mutex::new(FrameQueueState {
            queue: VecDeque::with_capacity(capacity),
            totals: FrameQueueTotals::default(),
            needs_idr: true,
            tx_closed: false,
            rx_closed: false,
        }),
        notify: tokio::sync::Notify::new(),
        capacity,
    });
    (
        FrameQueueTx {
            shared: shared.clone(),
        },
        FrameQueueRx { shared },
    )
}

pub struct FrameQueueTx<T> {
    shared: std::sync::Arc<FrameQueueShared<T>>,
}

impl<T> FrameQueueTx<T> {
    pub fn push(&self, frame: T, is_keyframe: bool) -> PushOutcome {
        self.push_with_timestamp(frame, is_keyframe, None)
    }

    // Timestamp accepted entries under the queue lock, not before waiting on it.
    // An explicit timestamp is for deterministic tests, never a network clock.
    fn push_with_timestamp(
        &self,
        frame: T,
        is_keyframe: bool,
        timestamp: Option<Instant>,
    ) -> PushOutcome {
        let outcome = {
            let mut st = self
                .shared
                .state
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            if st.rx_closed {
                return PushOutcome::Closed;
            }
            let superseded = if is_keyframe {
                let superseded = st.queue.len();
                st.queue.clear();
                st.needs_idr = false;
                st.totals.superseded += superseded as u64;
                superseded
            } else if st.needs_idr {
                st.totals.waiting_for_idr += 1;
                return PushOutcome::WaitingForIdr;
            } else if st.queue.len() >= self.shared.capacity {
                st.needs_idr = true;
                st.totals.overflow += 1;
                return PushOutcome::Overflow;
            } else {
                0
            };
            st.queue.push_back(QueuedFrame {
                frame,
                enqueued_at: timestamp.unwrap_or_else(Instant::now),
            });
            st.totals.accepted += 1;
            st.totals.peak_depth = st.totals.peak_depth.max(st.queue.len());
            PushOutcome::Queued { superseded }
        };
        self.shared.notify.notify_one();
        outcome
    }

    /// Marks the dependency chain broken (e.g. frames lost before reaching the queue).
    pub fn require_idr(&self) {
        let mut st = self
            .shared
            .state
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        st.needs_idr = true;
    }

    pub fn is_closed(&self) -> bool {
        self.shared
            .state
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .rx_closed
    }
}

impl<T> Drop for FrameQueueTx<T> {
    fn drop(&mut self) {
        self.shared
            .state
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .tx_closed = true;
        self.shared.notify.notify_one();
    }
}

pub struct FrameQueueRx<T> {
    shared: std::sync::Arc<FrameQueueShared<T>>,
}

impl<T> FrameQueueRx<T> {
    /// An already-disconnected receiver (used as a placeholder after `take`).
    pub fn closed() -> Self {
        let (tx, rx) = frame_queue(1);
        drop(tx);
        rx
    }

    pub fn is_empty(&self) -> bool {
        let st = self
            .shared
            .state
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        st.queue.is_empty()
    }

    fn try_recv_entry(&mut self) -> Result<QueuedFrame<T>, TryRecvError> {
        let mut st = self
            .shared
            .state
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        match st.queue.pop_front() {
            Some(f) => Ok(f),
            None if st.tx_closed => Err(TryRecvError::Disconnected),
            None => Err(TryRecvError::Empty),
        }
    }

    pub fn try_recv(&mut self) -> Result<T, TryRecvError> {
        self.try_recv_entry().map(|entry| entry.frame)
    }

    /// The duration is elapsed local queue residency of this accepted frame.
    pub fn try_recv_timed(&mut self) -> Result<(T, Duration), TryRecvError> {
        let mut st = self
            .shared
            .state
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        match st.queue.pop_front() {
            Some(entry) => {
                let wait = Instant::now().saturating_duration_since(entry.enqueued_at);
                Ok((entry.frame, wait))
            }
            None if st.tx_closed => Err(TryRecvError::Disconnected),
            None => Err(TryRecvError::Empty),
        }
    }

    /// A cumulative snapshot under the same lock as the queue operation.
    pub fn totals(&self) -> FrameQueueTotals {
        self.shared.state.lock().unwrap_or_else(|e| e.into_inner()).totals
    }

    /// Observe current queue depth and actual oldest accepted frame age.
    pub fn snapshot(&self) -> FrameQueueSnapshot {
        let st = self
            .shared
            .state
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let now = Instant::now();
        FrameQueueSnapshot {
            depth: st.queue.len(),
            oldest_age: st.queue.front().map(|entry| {
                now.saturating_duration_since(entry.enqueued_at)
            }),
        }
    }

    /// Waits for the next frame. Returns `None` once the producer is dropped and the
    /// queue is drained. Cancel-safe: state is re-checked on every call.
    pub async fn recv(&mut self) -> Option<T> {
        loop {
            match self.try_recv() {
                Ok(f) => return Some(f),
                Err(TryRecvError::Disconnected) => return None,
                Err(TryRecvError::Empty) => self.shared.notify.notified().await,
            }
        }
    }

    /// Same SPSC wakeup and cancellation contract as recv(), with local queue wait.
    pub async fn recv_timed(&mut self) -> Option<(T, Duration)> {
        loop {
            match self.try_recv_timed() {
                Ok(f) => return Some(f),
                Err(TryRecvError::Disconnected) => return None,
                Err(TryRecvError::Empty) => self.shared.notify.notified().await,
            }
        }
    }
}

impl<T> Drop for FrameQueueRx<T> {
    fn drop(&mut self) {
        let mut st = self
            .shared
            .state
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        st.rx_closed = true;
        st.queue.clear();
    }
}

#[cfg(test)]
mod frame_queue_tests {
    use super::*;

    fn drain(rx: &mut FrameQueueRx<u32>) -> Vec<u32> {
        let mut v = Vec::new();
        while let Ok(f) = rx.try_recv() {
            v.push(f);
        }
        v
    }

    #[test]
    fn p_frames_wait_for_first_keyframe() {
        let (tx, mut rx) = frame_queue(3);
        assert_eq!(tx.push(0, false), PushOutcome::WaitingForIdr);
        assert_eq!(tx.push(1, true), PushOutcome::Queued { superseded: 0 });
        assert_eq!(tx.push(2, false), PushOutcome::Queued { superseded: 0 });
        assert_eq!(drain(&mut rx), vec![1, 2]);
    }

    #[test]
    fn full_queue_keeps_recovery_keyframe() {
        let (tx, mut rx) = frame_queue(3);
        tx.push(1, true);
        tx.push(2, false);
        tx.push(3, false);
        assert_eq!(tx.push(4, false), PushOutcome::Overflow);
        // Chain broken: later P-frames report WaitingForIdr (not repeat Overflow).
        assert_eq!(tx.push(5, false), PushOutcome::WaitingForIdr);
        assert_eq!(tx.push(8, true), PushOutcome::Queued { superseded: 3 });
        assert_eq!(tx.push(9, false), PushOutcome::Queued { superseded: 0 });
        assert_eq!(drain(&mut rx), vec![8, 9]);
    }

    #[test]
    fn totals_attribute_each_rejected_or_superseded_frame_once() {
        let (tx, mut rx) = frame_queue(2);
        assert_eq!(rx.totals(), FrameQueueTotals::default());
        assert_eq!(tx.push(1, false), PushOutcome::WaitingForIdr);
        tx.push(2, true);
        tx.push(3, false);
        assert_eq!(tx.push(4, false), PushOutcome::Overflow);
        assert_eq!(rx.try_recv_timed().unwrap().0, 2);
        assert_eq!(tx.push(5, false), PushOutcome::WaitingForIdr);
        assert_eq!(tx.push(6, true), PushOutcome::Queued { superseded: 1 });
        let totals = rx.totals();
        assert_eq!(totals.accepted, 3);
        assert_eq!(totals.superseded, 1);
        assert_eq!(totals.overflow, 1);
        assert_eq!(totals.waiting_for_idr, 2);
        assert_eq!(totals.peak_depth, 2);
        assert_eq!(totals.offered(), 6);
        assert_eq!(drain(&mut rx), vec![6]);
        assert_eq!(rx.totals(), totals);
    }

    #[test]
    fn consecutive_keyframes_keep_only_newest() {
        let (tx, mut rx) = frame_queue(3);
        tx.push(1, true);
        tx.push(2, true);
        tx.push(3, true);
        assert_eq!(drain(&mut rx), vec![3]);
    }

    #[test]
    fn require_idr_blocks_until_keyframe() {
        let (tx, mut rx) = frame_queue(3);
        tx.push(1, true);
        tx.require_idr();
        assert_eq!(tx.push(2, false), PushOutcome::WaitingForIdr);
        tx.push(3, true);
        assert_eq!(drain(&mut rx), vec![3]);
    }

    #[test]
    fn closed_receiver_reports_closed() {
        let (tx, rx) = frame_queue::<u32>(3);
        drop(rx);
        assert!(tx.is_closed());
        assert_eq!(tx.push(1, true), PushOutcome::Closed);
    }

    #[tokio::test]
    async fn recv_drains_then_ends_after_sender_drop() {
        let (tx, mut rx) = frame_queue(3);
        tx.push(1, true);
        tx.push(2, false);
        drop(tx);
        assert_eq!(rx.recv().await, Some(1));
        assert_eq!(rx.recv().await, Some(2));
        assert_eq!(rx.recv().await, None);
        assert!(FrameQueueRx::<u32>::closed().recv().await.is_none());
    }

    #[test]
    fn time_receipts_measure_residency_not_depth_or_target_fps() {
        let (tx, mut rx) = frame_queue(3);
        assert_eq!(rx.snapshot(), FrameQueueSnapshot { depth: 0, oldest_age: None });
        let age = Duration::from_secs(2);
        let start = Instant::now().checked_sub(age).unwrap();
        assert_eq!(tx.push_with_timestamp(1, true, Some(start)), PushOutcome::Queued { superseded: 0 });
        assert_eq!(tx.push(2, false), PushOutcome::Queued { superseded: 0 });
        let snapshot = rx.snapshot();
        assert_eq!(snapshot.depth, 2);
        assert!(snapshot.oldest_age.unwrap() >= age);
        let (frame, waited) = rx.try_recv_timed().unwrap();
        assert_eq!(frame, 1);
        assert!(waited >= age);
        assert_eq!(rx.try_recv().unwrap(), 2);
        assert_eq!(rx.snapshot().oldest_age, None);
    }

    #[test]
    fn keyframe_supersession_replaces_queue_age_and_rejected_frames_do_not_pollute_it() {
        let (tx, mut rx) = frame_queue(2);
        let old = Duration::from_secs(60);
        let start = Instant::now().checked_sub(old).unwrap();
        assert_eq!(tx.push_with_timestamp(1, true, Some(start)), PushOutcome::Queued { superseded: 0 });
        assert_eq!(tx.push(2, false), PushOutcome::Queued { superseded: 0 });
        assert_eq!(tx.push(3, false), PushOutcome::Overflow);
        assert_eq!(tx.push(4, false), PushOutcome::WaitingForIdr);
        assert_eq!(rx.snapshot().depth, 2);
        assert!(rx.snapshot().oldest_age.unwrap() >= old);
        assert_eq!(tx.push(5, true), PushOutcome::Queued { superseded: 2 });
        assert_eq!(rx.snapshot().depth, 1);
        let (frame, waited) = rx.try_recv_timed().unwrap();
        assert_eq!(frame, 5);
        assert!(waited < old);
        assert!(rx.snapshot().oldest_age.is_none());
    }

    #[tokio::test]
    async fn timed_recv_cancellation_and_sender_close_preserve_receipts() {
        let (tx, mut rx) = frame_queue(1);
        assert!(tokio::time::timeout(Duration::from_millis(1), rx.recv_timed()).await.is_err());
        tx.push(7, true);
        drop(tx);
        let (frame, _) = rx.recv_timed().await.unwrap();
        assert_eq!(frame, 7);
        assert!(rx.recv_timed().await.is_none());
    }

    #[tokio::test]
    async fn recv_wakes_on_push_from_other_task() {
        let (tx, mut rx) = frame_queue(3);
        let h = tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(20)).await;
            tx.push(7, true);
            tx
        });
        let got = tokio::time::timeout(Duration::from_secs(2), rx.recv()).await;
        assert_eq!(got.unwrap(), Some(7));
        drop(h.await.unwrap());
    }
}

/// Viewer-side bounded compressed access unit queue (capacity 64) that feeds up to 32 units
/// or a 16ms budget per render tick and presents only the newest decoded picture.
/// Incoming keyframes automatically supersede older queued frames without triggering overflow!
pub struct BatchDecodeScheduler<U> {
    queue: VecDeque<(U, bool)>,
    capacity: usize,
    max_batch: usize,
    budget: Duration,
}

impl<U> Default for BatchDecodeScheduler<U> {
    fn default() -> Self {
        Self {
            queue: VecDeque::with_capacity(64),
            capacity: 64,
            max_batch: 32,
            budget: Duration::from_millis(16),
        }
    }
}

impl<U> BatchDecodeScheduler<U> {
    /// Pushes one compressed access unit (non-keyframe). Returns `true` if overflow occurred.
    pub fn push(&mut self, unit: U) -> bool {
        self.push_unit(unit, false)
    }

    /// Pushes one compressed access unit with explicit keyframe metadata.
    /// - A keyframe starts an independent GOP, so older buffered frames can be dropped cleanly
    ///   without breaking decode references (`overflow = false`), cutting backlog latency to 0!
    /// - Returns `true` only when non-keyframe backlog hits `capacity` and drops frames.
    pub fn push_unit(&mut self, unit: U, is_keyframe: bool) -> bool {
        if is_keyframe {
            self.queue.clear();
            self.queue.push_back((unit, true));
            return false;
        }
        if self.queue.len() >= self.capacity {
            self.queue.clear();
            self.queue.push_back((unit, false));
            return true;
        }
        self.queue.push_back((unit, false));
        false
    }

    /// Returns `true` if the front of the queue is a keyframe ready to decode immediately.
    pub fn front_is_keyframe(&self) -> bool {
        self.queue.front().is_some_and(|(_, kf)| *kf)
    }

    /// Drops all buffered units (e.g. on decoder reset).
    pub fn clear(&mut self) {
        self.queue.clear();
    }

    pub fn is_empty(&self) -> bool {
        self.queue.is_empty()
    }

    pub fn len(&self) -> usize {
        self.queue.len()
    }

    /// Consumes frames for one decode tick:
    /// - Under normal high-FPS delivery (`queue.len() <= 2`), decodes **1 frame at a time** so
    ///   120/144/240Hz streams present every single frame smoothly instead of collapsing bursts to <60 FPS.
    /// - Under congestion backlog (`queue.len() >= 3`), drains up to `max_batch` within `budget`
    ///   returning only the newest picture `P` to eliminate latency pile-up.
    pub fn drain_tick<P>(&mut self, mut decode: impl FnMut(U) -> Option<P>) -> Option<P> {
        let started = Instant::now();
        let mut newest = None;
        let step_limit = if self.queue.len() <= 2 { 1 } else { self.max_batch };
        for _ in 0..step_limit {
            let Some((unit, _)) = self.queue.pop_front() else {
                break;
            };
            if let Some(pic) = decode(unit) {
                newest = Some(pic);
            }
            if started.elapsed() >= self.budget {
                break;
            }
        }
        newest
    }
}

#[cfg(test)]
mod batch_decode_scheduler_tests {
    use super::*;

    #[test]
    fn keyframe_supersedes_backlog_without_overflow_deadlock() {
        let mut s = BatchDecodeScheduler::default();
        for i in 1..=20u32 {
            assert!(!s.push_unit(i, false));
        }
        // Recovery IDR arrives after 20 P-frames: supersedes stale frames with NO overflow!
        assert!(!s.push_unit(100, true));
        assert!(s.front_is_keyframe());
        // Trailing 165fps P-frames after the IDR do NOT overflow or discard the IDR!
        for i in 101..=120u32 {
            assert!(!s.push_unit(i, false));
        }
        assert!(s.front_is_keyframe());
        let mut seen = Vec::new();
        let last = s.drain_tick(|u| {
            seen.push(u);
            Some(u)
        });
        assert_eq!(seen.first().copied(), Some(100));
        assert_eq!(last, Some(120));
    }
}
