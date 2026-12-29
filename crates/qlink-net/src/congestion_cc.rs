//! Single-loop media-friendly QUIC congestion control (`MediaFriendlyCc`) and
//! LEDBAT++ low-queuing bulk congestion control (`LedbatPlusPlus`) built purely on `quinn`.
//!
//! Tracks per-packet send timestamps in a bounded `on_sent` ring buffer and computes `sample_rtt`,
//! `smoothed_rtt`, `base_delay_ms`, and `acked_bytes` inside `on_end_acks` (zero `quinn-proto`
//! direct dependency, keeping `Cargo.lock` 100% untouched).
//!
//! Both controllers honor real-time Kill-Switches (`QLINK_DISABLE_SINGLE_LOOP_CC` /
//! `QLINK_DISABLE_BULK_LEDBAT`, strictly read without `OnceLock`): `identity.rs` selects `BbrConfig`
//! at transport creation when disabled, and existing instances dynamically transition into a
//! standard loss-based AIMD compatibility mode if toggled mid-session.

use quinn::congestion::{Controller, ControllerFactory, ControllerMetrics};
use std::any::Any;
use std::collections::VecDeque;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

const MAX_MEDIA_CWND_BYTES: u64 = 16 * 1024 * 1024;
const UNTHROTTLED_MEDIA_CAP_BYTES: u64 = 4 * 1024 * 1024;
const MAX_BULK_CWND_BYTES: u64 = 16 * 1024 * 1024;
const SENT_HISTORY_CAP: usize = 2048;

/// Target queuing delay for LEDBAT++ on `qlink-bulk/2` (strictly < 10 ms).
pub const LEDBAT_TARGET_QUEUE_MS: f64 = 8.0;
const LEDBAT_GAIN: f64 = 1.0;
const LEDBAT_BASE_WINDOW_SECS: u64 = 60;
const LEDBAT_BASE_BUCKET_SECS: u64 = 5;
const LEDBAT_SLOWDOWN_INTERVAL_SECS: u64 = 30;

fn parse_env_bool(name: &str) -> bool {
    let Some(raw) = std::env::var_os(name) else {
        return false;
    };
    let v = raw.to_string_lossy();
    let t = v.trim();
    t == "1" || t.eq_ignore_ascii_case("true") || t.eq_ignore_ascii_case("on")
}

/// Real-time kill-switch check for `QLINK_DISABLE_SINGLE_LOOP_CC` (no `OnceLock` cache).
#[inline]
pub fn is_single_loop_cc_disabled() -> bool {
    parse_env_bool("QLINK_DISABLE_SINGLE_LOOP_CC")
}

/// Real-time kill-switch check for `QLINK_DISABLE_BULK_LEDBAT` (no `OnceLock` cache).
#[inline]
pub fn is_bulk_ledbat_disabled() -> bool {
    parse_env_bool("QLINK_DISABLE_BULK_LEDBAT")
}

/// Returns `true` only when `QLINK_ADAPTIVE_CWND` explicitly disables the BDP-proportional WAN floor.
#[inline]
fn is_adaptive_cwnd_disabled() -> bool {
    let Some(raw) = std::env::var_os("QLINK_ADAPTIVE_CWND") else {
        return false;
    };
    let v = raw.to_string_lossy();
    let t = v.trim();
    t == "0" || t.eq_ignore_ascii_case("false") || t.eq_ignore_ascii_case("off")
}

/// Lock-free atomic coordination bridge between application-layer `NetSqc`/`MicroPacer`
/// and QUIC-layer `MediaFriendlyCc` / `LedbatPlusPlus`.
///
/// Each `HostPeer` (or `ViewerSession`) owns its own isolated `MediaCcBridge`; shared multi-peer
/// listeners (`HostDirectLanListener`) pass `bridge: None` so independent connections never collide.
#[derive(Debug, Default)]
pub struct MediaCcBridge {
    /// Target wire pacing rate in bits/s (`0` = startup/unthrottled before first telemetry).
    pub target_pacing_bps: AtomicU64,
    /// Monotonic path epoch bumped on `SwitchPath` / Relay<->P2P migration to flush stale RTT/base delays.
    pub epoch: AtomicU64,
    /// Last observed effective pacing rate (bits/s) reported by CC metrics.
    pub last_pacing_rate_bps: AtomicU64,
    /// Last observed congestion window (bytes) reported by CC.
    pub last_cwnd_bytes: AtomicU64,
    pub last_in_flight_bytes: AtomicU64,
}

impl MediaCcBridge {
    pub fn new() -> Self {
        Self::default()
    }

    #[inline]
    pub fn set_target_pacing_bps(&self, bps: u64) {
        self.target_pacing_bps.store(bps, Ordering::Release);
    }

    #[inline]
    pub fn set_target_bitrate_kbps(&self, kbps: u32) {
        self.set_target_pacing_bps(u64::from(kbps).saturating_mul(1000));
    }

    #[inline]
    pub fn target_pacing_bps(&self) -> u64 {
        self.target_pacing_bps.load(Ordering::Acquire)
    }

    #[inline]
    pub fn bump_epoch(&self) -> u64 {
        self.epoch.fetch_add(1, Ordering::AcqRel).saturating_add(1)
    }

    #[inline]
    pub fn epoch(&self) -> u64 {
        self.epoch.load(Ordering::Acquire)
    }

    #[inline]
    pub fn last_pacing_rate_bps(&self) -> u64 {
        self.last_pacing_rate_bps.load(Ordering::Acquire)
    }

    #[inline]
    pub fn last_cwnd_bytes(&self) -> u64 {
        self.last_cwnd_bytes.load(Ordering::Acquire)
    }
}

/// Shared bounded sent-packet tracker for `on_sent` + `on_end_acks` RTT/acked-bytes estimation.
#[derive(Clone, Debug, Default)]
struct PacketRttTracker {
    sent_history: VecDeque<(u64, Instant, u64)>,
    last_sent_pn: Option<u64>,
    prev_in_flight: u64,
    sent_since_last_ack: u64,
    lost_since_last_ack: u64,
    smoothed_rtt_secs: f64,
    last_sample_rtt_ms: f64,
}

impl PacketRttTracker {
    fn reset_rtt(&mut self) {
        self.sent_history.clear();
        self.last_sent_pn = None;
        self.smoothed_rtt_secs = 0.0;
        self.last_sample_rtt_ms = 0.0;
    }

    fn on_sent(&mut self, now: Instant, bytes: u64, last_packet_number: u64) {
        if self.last_sent_pn.is_some_and(|prev| last_packet_number <= prev) {
            // Packet number space switched (Initial -> Handshake -> Data) or restarted:
            // flush earlier space timestamps so `largest_packet_num_acked` never matches stale PNs.
            self.sent_history.clear();
        }
        self.last_sent_pn = Some(last_packet_number);
        if self.sent_history.len() >= SENT_HISTORY_CAP {
            self.sent_history.pop_front();
        }
        self.sent_history.push_back((last_packet_number, now, bytes));
        self.sent_since_last_ack = self.sent_since_last_ack.saturating_add(bytes);
    }

    fn on_loss(&mut self, lost_bytes: u64) {
        self.lost_since_last_ack = self.lost_since_last_ack.saturating_add(lost_bytes);
    }

    /// Returns `(acked_bytes, Option<sample_rtt_ms>)` for one `on_end_acks` batch.
    fn on_end_acks(
        &mut self,
        now: Instant,
        in_flight: u64,
        largest_packet_num_acked: Option<u64>,
    ) -> (u64, Option<f64>) {
        let acked_bytes = self
            .prev_in_flight
            .saturating_add(self.sent_since_last_ack)
            .saturating_sub(in_flight.saturating_add(self.lost_since_last_ack));
        self.prev_in_flight = in_flight;
        self.sent_since_last_ack = 0;
        self.lost_since_last_ack = 0;

        let mut sample_rtt_ms = None;
        if let Some(largest_pn) = largest_packet_num_acked {
            if let Some(pos) = self.sent_history.iter().rposition(|(pn, _, _)| *pn == largest_pn) {
                let sent_at = self.sent_history[pos].1;
                let rtt_s = now
                    .saturating_duration_since(sent_at)
                    .as_secs_f64()
                    .max(0.000_2);
                let rtt_ms = rtt_s * 1000.0;
                self.last_sample_rtt_ms = rtt_ms;
                if self.smoothed_rtt_secs <= 0.0 {
                    self.smoothed_rtt_secs = rtt_s;
                } else {
                    self.smoothed_rtt_secs = self.smoothed_rtt_secs * (7.0 / 8.0) + rtt_s * (1.0 / 8.0);
                }
                sample_rtt_ms = Some(rtt_ms);
                // Pop acknowledged packets up to and including `largest_pn`.
                while self
                    .sent_history
                    .front()
                    .is_some_and(|(pn, _, _)| *pn <= largest_pn)
                {
                    self.sent_history.pop_front();
                }
            }
        }
        (acked_bytes, sample_rtt_ms)
    }
}

/// Factory configuration for single-loop media-friendly QUIC congestion control (`qlink/2`).
#[derive(Clone, Debug)]
pub struct MediaFriendlyCcConfig {
    pub initial_window: u64,
    pub bridge: Option<Arc<MediaCcBridge>>,
}

impl Default for MediaFriendlyCcConfig {
    fn default() -> Self {
        Self {
            initial_window: 512 * 1024,
            bridge: None,
        }
    }
}

impl ControllerFactory for MediaFriendlyCcConfig {
    fn build(self: Arc<Self>, _now: Instant, current_mtu: u16) -> Box<dyn Controller> {
        Box::new(MediaFriendlyCc::new(self, current_mtu))
    }
}

/// Single-loop media-friendly QUIC congestion controller (`qlink/2`).
///
/// Design invariants:
/// - `quinn_proto::Pacer::delay` derives token refill from `1.25 * window / smoothed_rtt`.
///   We compute `window` from real `smoothed_rtt` (never clamping `max(RTT, 25ms)`) with `1.25×`
///   headroom over `target_pacing_bps` so QUIC never double-throttles `MicroPacer`.
/// - Eliminates BBRv1 periodic `1.25×` `PROBE_BW` queue pulses.
/// - Ignores sporadic 1–2 packet random loss; deduplicates congestion events per RTT recovery epoch
///   and applies a gentle `0.85×` safety cap only on persistent congestion or heavy loss bursts.
#[derive(Clone)]
pub struct MediaFriendlyCc {
    adaptive_floor: bool,
    adaptive_floor_exp_opt_in: bool,
    config: Arc<MediaFriendlyCcConfig>,
    current_mtu: u64,
    cwnd: u64,
    safety_cap_bytes: Option<u64>,
    last_pacing_bps: u64,
    seen_epoch: u64,
    recovery_start: Option<Instant>,
    tracker: PacketRttTracker,
}

impl MediaFriendlyCc {
    pub fn new(config: Arc<MediaFriendlyCcConfig>, current_mtu: u16) -> Self {
        let seen_epoch = config.bridge.as_ref().map_or(0, |b| b.epoch());
        let mtu = u64::from(current_mtu.max(1200));
        // Keep >= 192 KiB floor so a single 1440P/4K IDR frame can enter flight in 1 RTT on
        // 8-15ms Wi-Fi LAN without multi-RTT ACK stalling while MicroPacer shapes wire bursts.
        let min_cwnd = (16 * mtu).max(192 * 1024);
        let init_cwnd = config.initial_window.max(min_cwnd).min(MAX_MEDIA_CWND_BYTES);
        Self {
            adaptive_floor: !is_adaptive_cwnd_disabled(),
            adaptive_floor_exp_opt_in: std::env::var_os("QLINK_ADAPTIVE_CWND")
                .is_some_and(|v| v.to_string_lossy().trim() == "1"),
            config,
            current_mtu: mtu,
            cwnd: init_cwnd,
            safety_cap_bytes: None,
            last_pacing_bps: 0,
            seen_epoch,
            recovery_start: None,
            tracker: PacketRttTracker::default(),
        }
    }

    #[inline]
    fn min_cwnd(&self) -> u64 {
        let base = 16 * self.current_mtu;
        let default_floor = base.max(192 * 1024);
        if self.adaptive_floor
            && self.tracker.smoothed_rtt_secs >= 0.015
            && self
                .config
                .bridge
                .as_ref()
                .is_some_and(|b| (1..=16_000_000).contains(&b.target_pacing_bps()))
        {
            // BDP-proportional WAN floor (~50ms pacing BDP, min 16 MTUs) prevents a hardcoded
            // 192 KiB floor from creating +125ms permanent standing queues on 8-10 Mbps 5G links,
            // while keeping the 192 KiB IDR floor strictly intact on LAN (<15ms RTT).
            let bps = self.config.bridge.as_ref().unwrap().target_pacing_bps();
            let adaptive = (16 * self.current_mtu).max(bps / 160).min(192 * 1024);
            if adaptive != default_floor && self.adaptive_floor_exp_opt_in {
                qlink_proto::exp_flags::record_exp_flag_trigger(
                    qlink_proto::exp_flags::ExpFlag::AdaptiveCwnd,
                );
            }
            return adaptive;
        }
        default_floor
    }

    fn sync_epoch_if_changed(&mut self) {
        let Some(ref bridge) = self.config.bridge else {
            return;
        };
        let cur_epoch = bridge.epoch();
        if cur_epoch != self.seen_epoch {
            self.seen_epoch = cur_epoch;
            self.recovery_start = None;
            self.safety_cap_bytes = None;
            self.tracker.reset_rtt();
        }
    }

    fn compute_single_loop_window(&self) -> u64 {
        let min_cwnd = self.min_cwnd();
        let mut w = self.cwnd;
        if !is_single_loop_cc_disabled() {
            if let Some(ref bridge) = self.config.bridge {
                let target_bps = bridge.target_pacing_bps();
                let rtt_s = self.tracker.smoothed_rtt_secs;
                if target_bps > 0 && rtt_s > 0.0 && bridge.epoch() == self.seen_epoch {
                    let raw = ((target_bps as f64 / 8.0) * rtt_s * 1.25).round() as u64;
                    w = raw.clamp(min_cwnd, MAX_MEDIA_CWND_BYTES);
                }
            }
        }
        if let Some(cap) = self.safety_cap_bytes {
            w = w.min(cap).max(min_cwnd);
        }
        w.clamp(min_cwnd, MAX_MEDIA_CWND_BYTES)
    }
}

impl Controller for MediaFriendlyCc {
    fn on_sent(&mut self, now: Instant, bytes: u64, last_packet_number: u64) {
        self.sync_epoch_if_changed();
        self.tracker.on_sent(now, bytes, last_packet_number);
    }

    fn on_end_acks(
        &mut self,
        now: Instant,
        in_flight: u64,
        app_limited: bool,
        largest_packet_num_acked: Option<u64>,
    ) {
        self.sync_epoch_if_changed();
        if let Some(bridge) = self.config.bridge.as_ref() {
            bridge.last_in_flight_bytes.store(in_flight, Ordering::Relaxed);
        }
        let (acked_bytes, sample_rtt_ms) =
            self.tracker.on_end_acks(now, in_flight, largest_packet_num_acked);

        // Release safety cap once a fresh ACK batch confirms RTT progress past recovery_start.
        if let (Some(rec_start), Some(rtt_ms)) = (self.recovery_start, sample_rtt_ms) {
            let rec_window = Duration::from_secs_f64((rtt_ms / 1000.0).max(0.002));
            if now.saturating_duration_since(rec_start) >= rec_window {
                self.recovery_start = None;
                self.safety_cap_bytes = None;
            }
        }

        let min_cwnd = self.min_cwnd();
        let rtt_s = self.tracker.smoothed_rtt_secs;

        if is_single_loop_cc_disabled() {
            // Runtime Kill-Switch fallback: standard loss-based AIMD compatibility mode.
            if !app_limited && acked_bytes > 0 {
                let inc = ((acked_bytes * self.current_mtu) / self.cwnd.max(self.current_mtu))
                    .max(1);
                self.cwnd = self
                    .cwnd
                    .saturating_add(inc)
                    .clamp(min_cwnd, MAX_MEDIA_CWND_BYTES);
            }
            if rtt_s > 0.0 {
                self.last_pacing_bps = ((self.cwnd as f64 * 8.0) / rtt_s).round() as u64;
            }
            return;
        }

        let target_bps = self
            .config
            .bridge
            .as_ref()
            .map_or(0, |b| b.target_pacing_bps());
        if target_bps > 0 && rtt_s > 0.0 {
            let raw = ((target_bps as f64 / 8.0) * rtt_s * 1.25).round() as u64;
            let mut next = raw.clamp(min_cwnd, MAX_MEDIA_CWND_BYTES);
            if let Some(cap) = self.safety_cap_bytes {
                next = next.min(cap).max(min_cwnd);
            }
            self.cwnd = next;
            self.last_pacing_bps = target_bps;
        } else {
            // Startup / control-only path before first NetSqc budget: gentle evolution up to 4 MiB.
            if !app_limited && acked_bytes > 0 {
                let inc = (acked_bytes / 2).max(self.current_mtu / 2);
                self.cwnd = self
                    .cwnd
                    .saturating_add(inc)
                    .clamp(min_cwnd, UNTHROTTLED_MEDIA_CAP_BYTES);
            } else {
                self.cwnd = self.cwnd.clamp(min_cwnd, UNTHROTTLED_MEDIA_CAP_BYTES);
            }
            if let Some(cap) = self.safety_cap_bytes {
                self.cwnd = self.cwnd.min(cap).max(min_cwnd);
            }
            if rtt_s > 0.0 {
                self.last_pacing_bps = ((self.cwnd as f64 * 8.0) / rtt_s).round() as u64;
            }
        }

        if let Some(ref bridge) = self.config.bridge {
            let cur_w = self.compute_single_loop_window();
            bridge.last_cwnd_bytes.store(cur_w, Ordering::Release);
            bridge
                .last_pacing_rate_bps
                .store(self.last_pacing_bps, Ordering::Release);
        }
    }

    fn on_congestion_event(
        &mut self,
        now: Instant,
        sent: Instant,
        is_persistent_congestion: bool,
        lost_bytes: u64,
    ) {
        self.tracker.on_loss(lost_bytes);
        self.sync_epoch_if_changed();

        if is_single_loop_cc_disabled() {
            // Standard AIMD halving per RTT recovery epoch when Kill-Switch is flipped mid-session.
            if self.recovery_start.is_some_and(|start| sent <= start) {
                return;
            }
            self.recovery_start = Some(now);
            let min_cwnd = self.min_cwnd();
            self.cwnd = (self.cwnd / 2).max(min_cwnd);
            return;
        }

        // Sporadic 1-2 packet random loss is handled by FEC/NACK; never collapse media cwnd.
        let heavy_loss = lost_bytes > self.current_mtu.saturating_mul(2);
        if !is_persistent_congestion && !heavy_loss {
            return;
        }

        // Single-RTT recovery epoch deduplication prevents repeated halving within the same flight.
        if self.recovery_start.is_some_and(|start| sent <= start) {
            return;
        }
        self.recovery_start = Some(now);
        let min_cwnd = self.min_cwnd();
        let cur = self.compute_single_loop_window();
        let capped = ((cur as f64) * 0.85).round() as u64;
        let next = capped.max(min_cwnd);
        self.cwnd = next;
        self.safety_cap_bytes = Some(next);
        if let Some(ref bridge) = self.config.bridge {
            bridge.last_cwnd_bytes.store(next, Ordering::Release);
        }
    }

    fn on_mtu_update(&mut self, new_mtu: u16) {
        self.current_mtu = u64::from(new_mtu.max(1200));
        self.cwnd = self.cwnd.max(self.min_cwnd());
    }

    fn window(&self) -> u64 {
        self.compute_single_loop_window()
    }

    fn metrics(&self) -> ControllerMetrics {
        let mut m = ControllerMetrics::default();
        m.congestion_window = self.compute_single_loop_window();
        let pacing_bps = if !is_single_loop_cc_disabled() {
            self.config
                .bridge
                .as_ref()
                .map_or(0, |b| b.target_pacing_bps())
        } else {
            0
        };
        m.pacing_rate = if pacing_bps > 0 {
            Some(pacing_bps)
        } else if self.last_pacing_bps > 0 {
            Some(self.last_pacing_bps)
        } else {
            None
        };
        m
    }

    fn clone_box(&self) -> Box<dyn Controller> {
        Box::new(self.clone())
    }

    fn initial_window(&self) -> u64 {
        self.config.initial_window
    }

    fn into_any(self: Box<Self>) -> Box<dyn Any> {
        self
    }
}

/// Factory configuration for LEDBAT++ low-queuing bulk congestion control (`qlink-bulk/2`).
#[derive(Clone, Debug)]
pub struct LedbatPlusPlusConfig {
    pub initial_window: u64,
    pub bridge: Option<Arc<MediaCcBridge>>,
}

impl Default for LedbatPlusPlusConfig {
    fn default() -> Self {
        Self {
            initial_window: 128 * 1024,
            bridge: None,
        }
    }
}

impl ControllerFactory for LedbatPlusPlusConfig {
    fn build(self: Arc<Self>, _now: Instant, current_mtu: u16) -> Box<dyn Controller> {
        Box::new(LedbatPlusPlus::new(self, current_mtu))
    }
}

/// LEDBAT++ scavenger congestion controller for `qlink-bulk/2`.
///
/// Keeps bulk-induced queuing delay below `LEDBAT_TARGET_QUEUE_MS` (8.0 ms < 10 ms) with:
/// - 60-second rolling `base_delay_ms` window + path-epoch reset;
/// - 30-second periodic micro-convergence (2×RTT @ `0.75× cwnd`) to defeat Late-Comer advantage;
/// - Single-RTT recovery epoch deduplication on loss (`0.5× cwnd`, floor `4 * mtu`);
/// - Dynamic loss-based AIMD compatibility fallback if `QLINK_DISABLE_BULK_LEDBAT=1` is toggled mid-session.
#[derive(Clone)]
pub struct LedbatPlusPlus {
    config: Arc<LedbatPlusPlusConfig>,
    current_mtu: u64,
    cwnd: u64,
    base_delay_buckets: VecDeque<(Instant, f64)>,
    base_delay_ms: f64,
    recovery_start: Option<Instant>,
    last_slowdown_at: Option<Instant>,
    slowdown_until: Option<Instant>,
    seen_epoch: u64,
    tracker: PacketRttTracker,
}

impl LedbatPlusPlus {
    pub fn new(config: Arc<LedbatPlusPlusConfig>, current_mtu: u16) -> Self {
        let seen_epoch = config.bridge.as_ref().map_or(0, |b| b.epoch());
        let mtu = u64::from(current_mtu.max(1200));
        let min_cwnd = 4 * mtu;
        Self {
            cwnd: config.initial_window.clamp(min_cwnd, MAX_BULK_CWND_BYTES),
            config,
            current_mtu: mtu,
            base_delay_buckets: VecDeque::with_capacity(16),
            base_delay_ms: 0.0,
            recovery_start: None,
            last_slowdown_at: None,
            slowdown_until: None,
            seen_epoch,
            tracker: PacketRttTracker::default(),
        }
    }

    #[inline]
    fn min_cwnd(&self) -> u64 {
        4 * self.current_mtu
    }

    fn sync_epoch_if_changed(&mut self, now: Instant) {
        let Some(ref bridge) = self.config.bridge else {
            return;
        };
        let cur_epoch = bridge.epoch();
        if cur_epoch != self.seen_epoch {
            self.seen_epoch = cur_epoch;
            self.base_delay_buckets.clear();
            self.base_delay_ms = 0.0;
            self.recovery_start = None;
            self.slowdown_until = None;
            self.last_slowdown_at = Some(now);
            self.tracker.reset_rtt();
        }
    }

    fn update_base_delay(&mut self, now: Instant, sample_rtt_ms: f64) {
        let window = Duration::from_secs(LEDBAT_BASE_WINDOW_SECS);
        while self
            .base_delay_buckets
            .front()
            .is_some_and(|(ts, _)| now.saturating_duration_since(*ts) > window)
        {
            self.base_delay_buckets.pop_front();
        }
        let bucket_span = Duration::from_secs(LEDBAT_BASE_BUCKET_SECS);
        match self.base_delay_buckets.back_mut() {
            Some((ts, min_ms)) if now.saturating_duration_since(*ts) < bucket_span => {
                if sample_rtt_ms < *min_ms {
                    *min_ms = sample_rtt_ms;
                }
            }
            _ => {
                self.base_delay_buckets.push_back((now, sample_rtt_ms));
            }
        }
        self.base_delay_ms = self
            .base_delay_buckets
            .iter()
            .map(|(_, v)| *v)
            .fold(sample_rtt_ms, f64::min);
    }

    #[cfg(test)]
    pub(crate) fn base_delay_ms(&self) -> f64 {
        self.base_delay_ms
    }

    #[cfg(test)]
    pub(crate) fn smoothed_rtt_secs(&self) -> f64 {
        self.tracker.smoothed_rtt_secs
    }
}

impl Controller for LedbatPlusPlus {
    fn on_sent(&mut self, now: Instant, bytes: u64, last_packet_number: u64) {
        self.sync_epoch_if_changed(now);
        self.tracker.on_sent(now, bytes, last_packet_number);
    }

    fn on_end_acks(
        &mut self,
        now: Instant,
        in_flight: u64,
        app_limited: bool,
        largest_packet_num_acked: Option<u64>,
    ) {
        self.sync_epoch_if_changed(now);
        let (acked_bytes, sample_rtt_opt) =
            self.tracker.on_end_acks(now, in_flight, largest_packet_num_acked);

        let min_cwnd = self.min_cwnd();

        if is_bulk_ledbat_disabled() {
            // Runtime Kill-Switch fallback: standard loss-based AIMD compatibility mode.
            if !app_limited && acked_bytes > 0 {
                let inc = ((acked_bytes * self.current_mtu) / self.cwnd.max(self.current_mtu))
                    .max(1);
                self.cwnd = self
                    .cwnd
                    .saturating_add(inc)
                    .clamp(min_cwnd, MAX_BULK_CWND_BYTES);
            }
            return;
        }

        let Some(sample_rtt_ms) = sample_rtt_opt else {
            return;
        };
        self.update_base_delay(now, sample_rtt_ms);

        let last_sd = *self.last_slowdown_at.get_or_insert(now);
        if now.saturating_duration_since(last_sd) >= Duration::from_secs(LEDBAT_SLOWDOWN_INTERVAL_SECS)
        {
            self.last_slowdown_at = Some(now);
            let two_rtt = Duration::from_secs_f64(self.tracker.smoothed_rtt_secs.max(0.01))
                .mul_f64(2.0)
                .clamp(Duration::from_millis(20), Duration::from_millis(400));
            self.slowdown_until = Some(now + two_rtt);
            self.cwnd = ((self.cwnd * 3) / 4).clamp(min_cwnd, MAX_BULK_CWND_BYTES);
            return;
        }

        let in_slowdown = self.slowdown_until.is_some_and(|until| now < until);
        if !in_slowdown {
            self.slowdown_until = None;
        }

        if acked_bytes == 0 {
            return;
        }

        let queue_delay_ms = (sample_rtt_ms - self.base_delay_ms).max(0.0);
        let off_target =
            ((LEDBAT_TARGET_QUEUE_MS - queue_delay_ms) / LEDBAT_TARGET_QUEUE_MS).clamp(-2.0, 1.0);
        let denom = self.cwnd.max(self.current_mtu) as f64;
        let delta =
            LEDBAT_GAIN * off_target * (acked_bytes as f64) * (self.current_mtu as f64) / denom;

        if queue_delay_ms < LEDBAT_TARGET_QUEUE_MS {
            if !app_limited && !in_slowdown && delta > 0.0 {
                let next = (self.cwnd as f64 + delta).round() as u64;
                self.cwnd = next.clamp(min_cwnd, MAX_BULK_CWND_BYTES);
            }
        } else {
            // Queue exceeds target (< 10ms): decrease cwnd regardless of app_limited.
            let next = (self.cwnd as f64 + delta).max(min_cwnd as f64).round() as u64;
            self.cwnd = next.clamp(min_cwnd, MAX_BULK_CWND_BYTES);
        }
    }

    fn on_congestion_event(
        &mut self,
        now: Instant,
        sent: Instant,
        _is_persistent_congestion: bool,
        lost_bytes: u64,
    ) {
        self.tracker.on_loss(lost_bytes);
        self.sync_epoch_if_changed(now);

        if self.recovery_start.is_some_and(|start| sent <= start) {
            return;
        }
        self.recovery_start = Some(now);
        let min_cwnd = self.min_cwnd();
        self.cwnd = (self.cwnd / 2).max(min_cwnd);
    }

    fn on_mtu_update(&mut self, new_mtu: u16) {
        self.current_mtu = u64::from(new_mtu.max(1200));
        self.cwnd = self.cwnd.max(self.min_cwnd());
    }

    fn window(&self) -> u64 {
        self.cwnd.max(self.min_cwnd())
    }

    fn metrics(&self) -> ControllerMetrics {
        let mut m = ControllerMetrics::default();
        let w = self.window();
        m.congestion_window = w;
        if self.tracker.last_sample_rtt_ms > 0.0 {
            let pacing =
                ((w as f64 * 8.0) / (self.tracker.last_sample_rtt_ms / 1000.0)).round() as u64;
            m.pacing_rate = Some(pacing);
        }
        m
    }

    fn clone_box(&self) -> Box<dyn Controller> {
        Box::new(self.clone())
    }

    fn initial_window(&self) -> u64 {
        self.config.initial_window
    }

    fn into_any(self: Box<Self>) -> Box<dyn Any> {
        self
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct SingleLoopCcGuard {
        prev: Option<std::ffi::OsString>,
    }
    impl SingleLoopCcGuard {
        fn set(val: Option<&str>) -> Self {
            let prev = std::env::var_os("QLINK_DISABLE_SINGLE_LOOP_CC");
            match val {
                Some(v) => unsafe { std::env::set_var("QLINK_DISABLE_SINGLE_LOOP_CC", v) },
                None => unsafe { std::env::remove_var("QLINK_DISABLE_SINGLE_LOOP_CC") },
            }
            Self { prev }
        }
    }
    impl Drop for SingleLoopCcGuard {
        fn drop(&mut self) {
            match self.prev.take() {
                Some(v) => unsafe { std::env::set_var("QLINK_DISABLE_SINGLE_LOOP_CC", v) },
                None => unsafe { std::env::remove_var("QLINK_DISABLE_SINGLE_LOOP_CC") },
            }
        }
    }

    struct BulkLedbatGuard {
        prev: Option<std::ffi::OsString>,
    }
    impl BulkLedbatGuard {
        fn set(val: Option<&str>) -> Self {
            let prev = std::env::var_os("QLINK_DISABLE_BULK_LEDBAT");
            match val {
                Some(v) => unsafe { std::env::set_var("QLINK_DISABLE_BULK_LEDBAT", v) },
                None => unsafe { std::env::remove_var("QLINK_DISABLE_BULK_LEDBAT") },
            }
            Self { prev }
        }
    }
    impl Drop for BulkLedbatGuard {
        fn drop(&mut self) {
            match self.prev.take() {
                Some(v) => unsafe { std::env::set_var("QLINK_DISABLE_BULK_LEDBAT", v) },
                None => unsafe { std::env::remove_var("QLINK_DISABLE_BULK_LEDBAT") },
            }
        }
    }

    #[test]
    fn media_friendly_cc_uses_true_rtt_deduplicates_recovery_and_toggles_kill_switch() {
        let _lock = crate::ENV_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let _clean = SingleLoopCcGuard::set(None);

        let bridge = Arc::new(MediaCcBridge::new());
        let cfg = Arc::new(MediaFriendlyCcConfig {
            initial_window: 512 * 1024,
            bridge: Some(bridge.clone()),
        });
        let mut cc = MediaFriendlyCc::new(cfg, 1200);
        let t0 = Instant::now();

        // Simulate PN space switch (Initial pn=0 -> Data pn=0) and startup growth capped <= 4 MiB.
        cc.on_sent(t0, 1200, 0);
        cc.on_end_acks(t0 + Duration::from_millis(40), 0, false, Some(0));
        for i in 0u64..30 {
            let sent_at = t0 + Duration::from_millis(50 + i * 10);
            cc.on_sent(sent_at, 120_000, i);
            cc.on_end_acks(sent_at + Duration::from_millis(40), 0, false, Some(i));
        }
        assert!(cc.window() <= UNTHROTTLED_MEDIA_CAP_BYTES);
        assert!(
            (cc.tracker.smoothed_rtt_secs - 0.040).abs() < 0.002,
            "smoothed_rtt must track real 40ms RTT: {}",
            cc.tracker.smoothed_rtt_secs
        );

        // Set target pacing = 40 Mbps at 40ms RTT -> cwnd = (40e6 / 8) * 0.040 * 1.25 = 250_000
        bridge.set_target_bitrate_kbps(40_000);
        let w40 = cc.window();
        assert_eq!(w40, 250_000);

        // Path epoch bump resets stale 40ms RTT; 2ms LAN RTT MUST NOT be clamped to 25ms!
        bridge.bump_epoch();
        bridge.set_target_bitrate_kbps(100_000);
        let t_lan = t0 + Duration::from_millis(500);
        cc.on_sent(t_lan, 1200, 100);
        cc.on_end_acks(t_lan + Duration::from_millis(2), 0, false, Some(100));
        let expected_2ms = ((100_000_000.0_f64 / 8.0) * 0.002 * 1.25)
            .round()
            .max(196_608.0) as u64;
        assert_eq!(cc.window(), expected_2ms);
        assert!(cc.window() < 390_000, "2ms LAN RTT must not be clamped to 25ms");

        // Sporadic single-packet random loss does NOT reduce cwnd.
        let before_loss = cc.window();
        cc.on_congestion_event(t_lan + Duration::from_millis(10), t_lan + Duration::from_millis(5), false, 1200);
        assert_eq!(cc.window(), before_loss);

        // Persistent congestion caps at 0.85x ONCE per recovery epoch (duplicate call ignored).
        bridge.set_target_bitrate_kbps(80_000);
        let t_wan = t_lan + Duration::from_millis(100);
        bridge.bump_epoch();
        cc.on_sent(t_wan, 1200, 101);
        cc.on_end_acks(t_wan + Duration::from_millis(40), 0, false, Some(101));
        let pre_rec = cc.window();
        cc.on_congestion_event(t_wan + Duration::from_millis(50), t_wan + Duration::from_millis(45), true, 4800);
        let post_rec = cc.window();
        assert!(post_rec < pre_rec);
        cc.on_congestion_event(t_wan + Duration::from_millis(55), t_wan + Duration::from_millis(44), true, 4800);
        assert_eq!(cc.window(), post_rec, "same-RTT recovery must deduplicate");

        // Metrics populate cleanly via #[non_exhaustive] ControllerMetrics::default()
        let m = cc.metrics();
        assert_eq!(m.congestion_window, cc.window());
        assert_eq!(m.pacing_rate, Some(80_000_000));

        // Real-time Kill-Switch switches to loss-based AIMD compatibility mode without OnceLock
        {
            let _off = SingleLoopCcGuard::set(Some("1"));
            assert!(is_single_loop_cc_disabled());
            let prev_w = cc.window();
            cc.on_congestion_event(t_wan + Duration::from_millis(120), t_wan + Duration::from_millis(110), false, 1200);
            assert!(cc.window() <= prev_w / 2 + 1);
        }
        assert!(!is_single_loop_cc_disabled());
    }

    #[test]
    fn ledbat_plus_plus_yields_under_10ms_queue_resets_on_epoch_and_toggles_kill_switch() {
        let _lock = crate::ENV_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let _clean = BulkLedbatGuard::set(None);

        let bridge = Arc::new(MediaCcBridge::new());
        let cfg = Arc::new(LedbatPlusPlusConfig {
            initial_window: 128 * 1024,
            bridge: Some(bridge.clone()),
        });
        let mut cc = LedbatPlusPlus::new(cfg, 1200);
        let t0 = Instant::now();

        // Clean queue (20ms RTT = base 20ms, 0ms queue < 8ms): cwnd grows smoothly
        for i in 0u64..20 {
            let sent_at = t0 + Duration::from_millis(i * 25);
            cc.on_sent(sent_at, 12_000, i);
            cc.on_end_acks(sent_at + Duration::from_millis(20), 0, false, Some(i));
        }
        let grown = cc.window();
        assert!(grown > 128 * 1024, "clean queue must grow LEDBAT++ cwnd: {grown}");

        // Queuing > 8ms (34ms RTT => +14ms queue): cwnd decreases cleanly
        for i in 20u64..30 {
            let sent_at = t0 + Duration::from_millis(i * 40);
            cc.on_sent(sent_at, 12_000, i);
            cc.on_end_acks(sent_at + Duration::from_millis(34), 0, false, Some(i));
        }
        let throttled = cc.window();
        assert!(throttled < grown, "queue >= 8ms must yield cwnd: {throttled} vs {grown}");

        // 30s periodic micro-convergence scales cwnd to 0.75x
        let pre_sd = cc.window();
        let t_sd = t0 + Duration::from_secs(31);
        cc.on_sent(t_sd, 1200, 30);
        cc.on_end_acks(t_sd + Duration::from_millis(20), 0, false, Some(30));
        assert_eq!(cc.window(), (pre_sd * 3) / 4);

        // 60s rolling base delay window drops old 20ms minimum when baseline shifts to 35ms
        let t_roll = t0 + Duration::from_secs(95);
        cc.on_sent(t_roll, 1200, 31);
        cc.on_end_acks(t_roll + Duration::from_millis(35), 0, false, Some(31));
        assert!((cc.base_delay_ms() - 35.0).abs() < 0.1);

        // Epoch bump resets base_delay immediately
        bridge.bump_epoch();
        let t_ep = t_roll + Duration::from_secs(1);
        cc.on_sent(t_ep, 1200, 32);
        cc.on_end_acks(t_ep + Duration::from_millis(12), 0, false, Some(32));
        assert!((cc.base_delay_ms() - 12.0).abs() < 0.1);
        assert!((cc.smoothed_rtt_secs() - 0.012).abs() < 0.001);

        // Single-RTT recovery epoch deduplication on congestion event
        let before_loss = cc.window();
        cc.on_congestion_event(t_ep + Duration::from_millis(50), t_ep + Duration::from_millis(40), false, 2400);
        let after_loss = cc.window();
        assert!(after_loss < before_loss);
        cc.on_congestion_event(t_ep + Duration::from_millis(55), t_ep + Duration::from_millis(39), false, 2400);
        assert_eq!(cc.window(), after_loss);

        // Real-time Kill-Switch switches to loss-based AIMD compatibility mode without OnceLock
        {
            let _off = BulkLedbatGuard::set(Some("true"));
            assert!(is_bulk_ledbat_disabled());
            let prev_w = cc.window();
            let t_ks = t_ep + Duration::from_millis(100);
            cc.on_sent(t_ks, 12_000, 33);
            cc.on_end_acks(t_ks + Duration::from_millis(40), 0, false, Some(33));
            assert!(cc.window() > prev_w, "AIMD mode must grow on clean ACK even if queue > 8ms");
        }
        assert!(!is_bulk_ledbat_disabled());
    }

    struct AdaptiveCwndGuard {
        prev: Option<std::ffi::OsString>,
    }
    impl AdaptiveCwndGuard {
        fn set(val: Option<&str>) -> Self {
            let prev = std::env::var_os("QLINK_ADAPTIVE_CWND");
            match val {
                Some(v) => unsafe { std::env::set_var("QLINK_ADAPTIVE_CWND", v) },
                None => unsafe { std::env::remove_var("QLINK_ADAPTIVE_CWND") },
            }
            Self { prev }
        }
    }
    impl Drop for AdaptiveCwndGuard {
        fn drop(&mut self) {
            match self.prev.take() {
                Some(v) => unsafe { std::env::set_var("QLINK_ADAPTIVE_CWND", v) },
                None => unsafe { std::env::remove_var("QLINK_ADAPTIVE_CWND") },
            }
        }
    }

    fn exercise_adaptive_cwnd_workload() -> (u64, u64) {
        let before = qlink_proto::exp_flags::exp_flag_trigger_count(
            qlink_proto::exp_flags::ExpFlag::AdaptiveCwnd,
        );
        let bridge = Arc::new(MediaCcBridge::new());
        bridge.set_target_bitrate_kbps(2_000);
        let cfg = Arc::new(MediaFriendlyCcConfig {
            initial_window: 512 * 1024,
            bridge: Some(bridge),
        });
        let mut cc = MediaFriendlyCc::new(cfg, 1200);
        let t0 = Instant::now();
        cc.on_sent(t0, 1200, 1);
        cc.on_end_acks(t0 + Duration::from_millis(40), 0, false, Some(1));
        let win = cc.window();
        let after = qlink_proto::exp_flags::exp_flag_trigger_count(
            qlink_proto::exp_flags::ExpFlag::AdaptiveCwnd,
        );
        (win, after.saturating_sub(before))
    }

    #[test]
    fn adaptive_cwnd_flag_triggers_only_when_enabled() {
        let _lock = crate::ENV_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let _clean_cc = SingleLoopCcGuard::set(None);

        let (win_off, delta_off) = {
            let _g = AdaptiveCwndGuard::set(Some("0"));
            exercise_adaptive_cwnd_workload()
        };
        assert_eq!(delta_off, 0, "QLINK_ADAPTIVE_CWND=0 must not record triggers");
        assert!(win_off >= 192 * 1024, "default floor stays >= 192 KiB, got {win_off}");

        let (win_on, delta_on) = {
            let _g = AdaptiveCwndGuard::set(Some("1"));
            exercise_adaptive_cwnd_workload()
        };
        assert!(delta_on > 0, "QLINK_ADAPTIVE_CWND=1 must record triggers on WAN bitrate <= 12 Mbps");
        assert!(win_on < win_off, "adaptive floor ({win_on}) must lower cwnd below default ({win_off})");
    }

    #[test]
    fn adaptive_cwnd_env_activation_probe() {
        let _lock = crate::ENV_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let _clean_cc = SingleLoopCcGuard::set(None);
        let enabled = std::env::var("QLINK_ADAPTIVE_CWND").is_ok_and(|v| v == "1");
        let (_win, delta) = exercise_adaptive_cwnd_workload();
        println!("EXP_FLAG_TRIGGER:QLINK_ADAPTIVE_CWND={delta}");
        if enabled {
            assert!(delta > 0, "QLINK_ADAPTIVE_CWND=1 probe must trigger");
        } else {
            assert_eq!(delta, 0, "QLINK_ADAPTIVE_CWND=0 probe must not trigger");
        }
    }

    #[test]
    fn adaptive_cwnd_defaults_on_for_wan_and_preserves_192kib_on_lan() {
        let _lock = crate::ENV_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let _clean_cc = SingleLoopCcGuard::set(None);
        let _unset = AdaptiveCwndGuard::set(None);

        let t0 = Instant::now();
        // Default WAN 5G (9.4 Mbps, 40ms RTT): BDP-proportional floor stays well below 192 KiB
        let wan_bridge = Arc::new(MediaCcBridge::new());
        wan_bridge.set_target_bitrate_kbps(9_400);
        let mut wan_cc = MediaFriendlyCc::new(
            Arc::new(MediaFriendlyCcConfig {
                initial_window: 512 * 1024,
                bridge: Some(wan_bridge),
            }),
            1200,
        );
        wan_cc.on_sent(t0, 1200, 1);
        wan_cc.on_end_acks(t0 + Duration::from_millis(40), 0, false, Some(1));
        assert!(
            wan_cc.window() < 100 * 1024,
            "default WAN 9.4 Mbps cwnd must use BDP floor (<100 KiB), got {}",
            wan_cc.window()
        );

        // Default LAN (9.4 Mbps, 5ms RTT < 15ms): strictly preserves 192 KiB IDR floor
        let lan_bridge = Arc::new(MediaCcBridge::new());
        lan_bridge.set_target_bitrate_kbps(9_400);
        let mut lan_cc = MediaFriendlyCc::new(
            Arc::new(MediaFriendlyCcConfig {
                initial_window: 512 * 1024,
                bridge: Some(lan_bridge),
            }),
            1200,
        );
        lan_cc.on_sent(t0, 1200, 1);
        lan_cc.on_end_acks(t0 + Duration::from_millis(5), 0, false, Some(1));
        assert!(
            lan_cc.window() >= 192 * 1024,
            "LAN (<15ms RTT) must preserve 192 KiB IDR floor, got {}",
            lan_cc.window()
        );

        // Explicit opt-out via "off" restores 192 KiB floor on WAN
        let _off = AdaptiveCwndGuard::set(Some("off"));
        let (win_off, delta_off) = exercise_adaptive_cwnd_workload();
        assert_eq!(delta_off, 0);
        assert!(win_off >= 192 * 1024, "QLINK_ADAPTIVE_CWND=off must restore 192 KiB floor");
    }
}
