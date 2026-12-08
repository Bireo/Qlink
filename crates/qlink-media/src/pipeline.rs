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

/// Event-driven phase-locked capture rate limiter for DXGI / WGC (M2 / Module B):
/// - Idle screen (`elapsed >= 1.5 * min_interval`) -> `deficit() == ZERO`, so `AcquireNextFrame(wait_ms)`
///   blocks directly on DWM and wakes in <0.5ms the instant pixels change!
/// - High-refresh monitors (144/240Hz) under continuous motion -> advances a phase-locked deadline
///   (`next_deadline += min_interval`) instead of shifting from post-acquire `now`, eliminating
///   cumulative wakeup/capture drift and 55-57fps beat-slip when capping to 60fps.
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
            vsync_slack: Duration::from_micros(1200),
        }
    }

    pub fn deficit(&self, now: Instant, min_interval: Duration) -> Duration {
        let Some(last) = self.last_emit else {
            return Duration::ZERO;
        };
        let idle_reset = min_interval + min_interval / 2;
        if now.saturating_duration_since(last) >= idle_reset {
            return Duration::ZERO;
        }
        let slack = self.vsync_slack.min(min_interval / 20);
        if let Some(deadline) = self.next_deadline {
            let target = deadline.checked_sub(slack).unwrap_or(deadline);
            return target.saturating_duration_since(now);
        }
        let effective = min_interval.saturating_sub(slack);
        let elapsed = now.saturating_duration_since(last);
        effective.saturating_sub(elapsed)
    }

    /// Legacy emit hook (anchors from post-acquire timestamp).
    pub fn record_emitted(&mut self, now: Instant) {
        self.last_emit = Some(now);
        self.next_deadline = None;
    }

    /// Phase-locked emit hook: advances `next_deadline` from the previous target phase while
    /// re-anchoring cleanly after idle pauses or capture overruns (> 1 interval) so no catch-up burst occurs.
    pub fn record_emitted_paced(&mut self, capture_started: Instant, now: Instant, min_interval: Duration) {
        self.last_emit = Some(now);
        let next = match self.next_deadline {
            Some(prev) => {
                let candidate = prev + min_interval;
                if candidate <= capture_started || candidate > now + min_interval * 2 {
                    capture_started + min_interval
                } else {
                    candidate
                }
            }
            None => capture_started + min_interval,
        };
        self.next_deadline = Some(next);
    }
}

/// Feature flag `QLINK_S2_CAPTURE_OPT` (default ON; set `=0` to revert Stage 2 capture static-downclock & input wake).
pub fn capture_opt_enabled() -> bool {
    std::env::var("QLINK_S2_CAPTURE_OPT")
        .map(|v| {
            let t = v.trim();
            t != "0" && !t.eq_ignore_ascii_case("false")
        })
        .unwrap_or(true)
}

/// Adaptive static desktop heartbeat interval (replaces legacy 333ms / 3fps freeze):
/// - Recently active (< 5s since desktop damage): 15 fps (67ms) for smooth cursor/clock & stable telemetry.
/// - Deep static (>= 5s) on LAN/Direct P2P: 10 fps (100ms, ~60-150 kbps skip-MB P-frames).
/// - Deep static on Relay/Hotspot: 5 fps (200ms) to conserve metered bandwidth.
pub fn static_keepalive_interval(
    since_last_damage: Duration,
    is_relay_or_hotspot: bool,
) -> Duration {
    if since_last_damage < Duration::from_secs(5) {
        Duration::from_millis(67)
    } else if is_relay_or_hotspot {
        Duration::from_millis(200)
    } else {
        Duration::from_millis(100)
    }
}

/// Stage 2 S2.1 interactive-aware static heartbeat:
/// - Active remote input within wake window (`input_recent == true`) immediately wakes to full
///   `frame_interval` cadence (zero sluggish first-frame delay after idle!).
/// - Static desktop steps down progressively (`<2s -> 15fps`, `2..5s -> 8fps`, `>=5s -> 5fps`),
///   freeing weak-net bandwidth for interactive bursts.
pub fn static_keepalive_interval_interactive(
    since_last_damage: Duration,
    is_relay_or_hotspot: bool,
    input_recent: bool,
    frame_interval: Duration,
) -> Duration {
    if !capture_opt_enabled() {
        return static_keepalive_interval(since_last_damage, is_relay_or_hotspot);
    }
    if input_recent {
        return frame_interval.max(Duration::from_millis(8));
    }
    if since_last_damage < Duration::from_secs(2) {
        Duration::from_millis(67) // 15 fps
    } else if since_last_damage < Duration::from_secs(5) {
        Duration::from_millis(125) // 8 fps
    } else {
        Duration::from_millis(200) // 5 fps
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

struct FrameQueueState<T> {
    queue: VecDeque<T>,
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
        let outcome = {
            let mut st = self
                .shared
                .state
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            if st.rx_closed {
                return PushOutcome::Closed;
            }
            if is_keyframe {
                let superseded = st.queue.len();
                st.queue.clear();
                st.queue.push_back(frame);
                st.needs_idr = false;
                PushOutcome::Queued { superseded }
            } else if st.needs_idr {
                return PushOutcome::WaitingForIdr;
            } else if st.queue.len() >= self.shared.capacity {
                st.needs_idr = true;
                return PushOutcome::Overflow;
            } else {
                st.queue.push_back(frame);
                PushOutcome::Queued { superseded: 0 }
            }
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

    pub fn try_recv(&mut self) -> Result<T, TryRecvError> {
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
    /// Creates a bounded low-latency scheduler with explicit queue capacity, per-tick batch limit,
    /// and time budget (e.g. `with_limits(8, 4, Duration::from_millis(4))` for interactive PC viewer).
    pub fn with_limits(capacity: usize, max_batch: usize, budget: Duration) -> Self {
        let cap = capacity.max(2);
        Self {
            queue: VecDeque::with_capacity(cap),
            capacity: cap,
            max_batch: max_batch.max(1),
            budget: budget.max(Duration::from_millis(1)),
        }
    }

    pub fn len(&self) -> usize {
        self.queue.len()
    }

    pub fn is_empty(&self) -> bool {
        self.queue.is_empty()
    }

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

    /// Consumes up to `max_batch` units within `budget`, returning only the newest decoded picture `P`.
    pub fn drain_tick<P>(&mut self, mut decode: impl FnMut(U) -> Option<P>) -> Option<P> {
        let started = Instant::now();
        let mut newest = None;
        for _ in 0..self.max_batch {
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

/// Feature flag `QLINK_S2_VSYNC_RENDER` (default ON; set `=0` to revert to legacy unaligned render pacing).
pub fn vsync_render_opt_enabled() -> bool {
    std::env::var("QLINK_S2_VSYNC_RENDER")
        .map(|v| {
            let t = v.trim();
            t != "0" && !t.eq_ignore_ascii_case("false")
        })
        .unwrap_or(true)
}

/// Adaptive VSync / arrival-jitter render pacer & video jitter buffer (Module B + Stage 2 S2.4 + Stage 4 S4.4):
/// Smooths Wi-Fi/5G/P2P microburst & 80ms jitter arrival clumps (`80ms gap -> 4 frames in 2ms`) into
/// even cadence without adding latency on clean LAN links (`0ms`), delaying keyframes, or sleeping past VBlank.
#[derive(Clone, Debug)]
pub struct RenderPacer {
    last_present: Option<Instant>,
    ema_interval_ms: f32,
    ema_jitter_ms: f32,
    net_jitter_ewma_ms: f32,
    target_jb_ms: f32,
    max_hold_ms: f32,
    weaknet_adapt: bool,
}

impl Default for RenderPacer {
    fn default() -> Self {
        Self::new(5.5)
    }
}

impl RenderPacer {
    pub fn new(max_hold_ms: f32) -> Self {
        Self {
            last_present: None,
            ema_interval_ms: 16.67,
            ema_jitter_ms: 0.0,
            net_jitter_ewma_ms: 0.0,
            target_jb_ms: 0.0,
            max_hold_ms: max_hold_ms.clamp(0.0, 12.0),
            weaknet_adapt: crate::sqc::weaknet_adapt_enabled(),
        }
    }

    /// Updates adaptive jitter-buffer target from measured network arrival jitter (Stage 4 S4.4).
    /// - Clean LAN (`< 3ms`): decays cleanly to `0ms` (zero latency penalty).
    /// - High jitter (`10..80ms+`): fast-attack expansion (`alpha=0.35`, cap `100ms`), slow shrink (`alpha=0.04`).
    pub fn set_network_jitter_ms(&mut self, net_jitter_ms: f32) {
        if !net_jitter_ms.is_finite() || net_jitter_ms < 0.0 {
            return;
        }
        let j = net_jitter_ms.min(250.0);
        let alpha = if j > self.net_jitter_ewma_ms { 0.35 } else { 0.04 };
        self.net_jitter_ewma_ms += (j - self.net_jitter_ewma_ms) * alpha;
        if self.net_jitter_ewma_ms < 3.0 {
            self.target_jb_ms = (self.target_jb_ms - 1.5).max(0.0);
        } else {
            let desired = (self.net_jitter_ewma_ms * 1.05).clamp(0.0, 100.0);
            if desired >= self.target_jb_ms {
                self.target_jb_ms = self.target_jb_ms * 0.65 + desired * 0.35;
            } else {
                // Slow shrink (<= 2ms step per tick) to prevent visual jump/speedup.
                self.target_jb_ms = (self.target_jb_ms - 2.0).max(desired);
            }
        }
    }

    pub fn target_jitter_buffer_ms(&self) -> f32 {
        self.target_jb_ms
    }

    /// Computes a bounded micro-hold duration before presenting a newly decoded video frame.
    /// Strictly returns `Duration::ZERO` (0ms latency penalty) when:
    /// - frame is a keyframe or static keepalive,
    /// - clean-link arrival jitter is below threshold (`< 2.2ms` and `target_jb_ms < 6ms`),
    /// - queue backlog exceeds adaptive catch-up limit,
    /// - or the frame arrived on-time/late (`elapsed >= 0.72 * target_interval`).
    pub fn plan_hold(
        &mut self,
        now: Instant,
        queued_depth: usize,
        is_keyframe: bool,
        is_static_keepalive: bool,
    ) -> Duration {
        let Some(prev) = self.last_present else {
            return Duration::ZERO;
        };
        let dt_ms = now.saturating_duration_since(prev).as_secs_f32() * 1000.0;
        if is_static_keepalive || dt_ms > 120.0 {
            self.ema_jitter_ms *= 0.5;
            return Duration::ZERO;
        }
        let err = (dt_ms - self.ema_interval_ms).abs();
        self.ema_jitter_ms = self.ema_jitter_ms * 0.80 + err * 0.20;
        if (6.0..=50.0).contains(&dt_ms) {
            self.ema_interval_ms = self.ema_interval_ms * 0.85 + dt_ms * 0.15;
        }
        if is_keyframe || self.max_hold_ms <= 0.0 {
            return Duration::ZERO;
        }
        let target_ms = self.ema_interval_ms.clamp(6.9, 34.0);
        // Stage 4 S4.4: High-jitter adaptive buffer mode absorbs clumped burst arrivals
        // (`queued_depth` in `0..=3`) by pacing frames at smooth cadence up to `eff_max_hold`,
        // while fast-catching-up immediately if `queued_depth >= 4` so latency never spirals.
        let high_jitter_jb = self.weaknet_adapt && self.target_jb_ms >= 6.0;
        if high_jitter_jb {
            if queued_depth >= 4 {
                return Duration::ZERO;
            }
            if dt_ms < target_ms * 0.82 {
                let missing_ms = target_ms - dt_ms;
                let eff_max_hold = self
                    .max_hold_ms
                    .max((self.target_jb_ms * 0.40).min(36.0));
                let hold_ms = (missing_ms * 0.70)
                    .min(eff_max_hold)
                    .min(target_ms * 0.85);
                if hold_ms >= 0.75 {
                    return Duration::from_secs_f32(hold_ms / 1000.0);
                }
            }
            return Duration::ZERO;
        }

        if queued_depth > 0 || self.ema_jitter_ms < 2.2 {
            return Duration::ZERO;
        }
        if dt_ms < target_ms * 0.72 {
            let missing_ms = target_ms - dt_ms;
            let hold_ms = (missing_ms * 0.55)
                .min(self.max_hold_ms)
                .min(target_ms * 0.35);
            if hold_ms >= 0.75 {
                return Duration::from_secs_f32(hold_ms / 1000.0);
            }
        }
        Duration::ZERO
    }

    pub fn record_presented(&mut self, at: Instant) {
        self.last_present = Some(at);
    }

    pub fn estimated_jitter_ms(&self) -> f32 {
        self.ema_jitter_ms
    }

    /// Stage 2 S2.4: VBlank-phase-aware render hold.
    /// Guarantees we NEVER sleep past an imminent VBlank submission deadline (`next_vblank - gpu_margin`)
    /// which would otherwise cause a full +16.67ms 1-2-1 beat-slip judder frame. On high-refresh
    /// panels (e.g. 144Hz presenting 60fps), snaps early clumped frames to the VBlank closest to
    /// `last_present + target_interval` while capping latency strictly to `<= max_hold_ms`.
    #[allow(clippy::too_many_arguments)]
    pub fn plan_hold_vsync(
        &mut self,
        now: Instant,
        queued_depth: usize,
        is_keyframe: bool,
        is_static_keepalive: bool,
        next_vblank_at: Option<Instant>,
        vblank_period: Option<Duration>,
        gpu_margin: Duration,
    ) -> Duration {
        let raw_hold = self.plan_hold(now, queued_depth, is_keyframe, is_static_keepalive);
        if raw_hold.is_zero() {
            return Duration::ZERO;
        }
        let Some(next_vb) = next_vblank_at else {
            return raw_hold;
        };
        let safe_deadline = next_vb.checked_sub(gpu_margin).unwrap_or(next_vb);
        // High-refresh display (e.g. 144Hz, vblank ~6.9ms < 65% of 16.7ms target):
        // Align submission to the safe deadline right before the VBlank closest to `now + raw_hold`.
        if let Some(vb_period) = vblank_period {
            let target_ms = self.ema_interval_ms.clamp(6.9, 34.0);
            if (vb_period.as_secs_f32() * 1000.0) < target_ms * 0.65 {
                let desired = now + raw_hold;
                let mut vb = next_vb;
                while vb < desired {
                    vb += vb_period;
                }
                let snapped_deadline = vb.checked_sub(gpu_margin).unwrap_or(vb);
                let snapped_hold = snapped_deadline.saturating_duration_since(now);
                return snapped_hold.min(Duration::from_secs_f32(self.max_hold_ms / 1000.0));
            }
        }
        // Same-rate VSync (e.g. 60fps on 60Hz): NEVER sleep across `safe_deadline` into a missed VBlank!
        if now <= safe_deadline && now + raw_hold > safe_deadline {
            return Duration::ZERO;
        }
        raw_hold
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

    #[test]
    fn stage2_s24_plan_hold_vsync_never_misses_vblank_and_snaps_144hz() {
        let mut pacer = RenderPacer::new(5.5);
        let t0 = Instant::now();
        pacer.record_presented(t0);
        // Prime jitter > 2.2ms so plan_hold wants a micro-hold on early clumped frames.
        let late = t0 + Duration::from_millis(38);
        let _ = pacer.plan_hold(late, 0, false, false);
        pacer.record_presented(late);

        // 60Hz panel: next VBlank is 3ms away, gpu_margin=2ms -> safe_deadline is +1ms.
        // Raw hold would be ~5ms, which would sleep across safe_deadline -> MUST clamp to ZERO!
        let early = late + Duration::from_millis(4);
        let next_vb_60 = early + Duration::from_millis(3);
        let hold_60 = pacer.plan_hold_vsync(
            early,
            0,
            false,
            false,
            Some(next_vb_60),
            Some(Duration::from_micros(16_667)),
            Duration::from_millis(2),
        );
        assert_eq!(
            hold_60,
            Duration::ZERO,
            "60Hz VSync hold must never sleep past safe_deadline into a missed VBlank"
        );

        // 144Hz panel (vblank=6.94ms): next VBlank is +2ms, subsequent VBlank is +8.94ms (safe deadline +6.94ms).
        // Snapped hold must stay bounded <= max_hold_ms (5.5ms) and non-negative.
        let mut pacer144 = RenderPacer::new(5.5);
        pacer144.record_presented(t0);
        let _ = pacer144.plan_hold(late, 0, false, false);
        pacer144.record_presented(late);
        let hold_144 = pacer144.plan_hold_vsync(
            early,
            0,
            false,
            false,
            Some(early + Duration::from_millis(2)),
            Some(Duration::from_micros(6_944)),
            Duration::from_millis(2),
        );
        assert!(
            hold_144 <= Duration::from_micros(5_500),
            "144Hz snapped hold must respect max_hold_ms cap, got {:?}",
            hold_144
        );
    }

    #[test]
    fn stage2_s21_static_keepalive_downclocks_and_wakes_immediately_on_input() {
        let frame_iv = Duration::from_micros(16_667); // 60fps
        // Static screen with no input progressively downclocks: 67ms (15fps) -> 125ms (8fps) -> 200ms (5fps).
        assert_eq!(
            static_keepalive_interval_interactive(Duration::from_millis(200), false, false, frame_iv),
            Duration::from_millis(67)
        );
        assert_eq!(
            static_keepalive_interval_interactive(Duration::from_millis(2_500), false, false, frame_iv),
            Duration::from_millis(125)
        );
        assert_eq!(
            static_keepalive_interval_interactive(Duration::from_millis(6_000), false, false, frame_iv),
            Duration::from_millis(200)
        );
        // Active remote input IMMEDIATELY wakes static downclock back to full frame_interval!
        assert_eq!(
            static_keepalive_interval_interactive(Duration::from_millis(6_000), false, true, frame_iv),
            frame_iv
        );
    }
}
