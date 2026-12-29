//! Session-scoped safeguards for output pressure and media budget accounting.
use qlink_proto::control::TelemetryFeedback;
use std::time::{Duration, Instant};

#[derive(Default)]
pub struct DecodePressure {
    start: Option<Instant>,
    drops: u32,
    busy_windows: u8,
    hold_until: Option<Instant>,
    epoch: Option<u64>,
}

impl DecodePressure {
    pub fn observe(&mut self, t: &TelemetryFeedback, now: Instant) -> bool {
        if t.display_window_ms == 0 { return false; }
        if self.epoch != Some(t.path_epoch) {
            *self = Self { epoch: Some(t.path_epoch), ..Self::default() };
        }
        let elapsed = now.saturating_duration_since(*self.start.get_or_insert(now));
        self.drops = self.drops.saturating_add(t.local_drop_frames);
        if elapsed < Duration::from_secs(1) { return false; }
        let dynamic = t.rx_fps >= 15;
        let pressured = elapsed < Duration::from_millis(1500) && dynamic
            && self.drops as f64 > f64::from(t.rx_fps) * 0.05 * elapsed.as_secs_f64()
            && t.decode_p95_ms.is_finite() && t.decode_p95_ms > 800.0 / t.rx_fps as f32;
        self.start = Some(now);
        self.drops = 0;
        self.busy_windows = if pressured { self.busy_windows.saturating_add(1) } else { 0 };
        if self.busy_windows >= 2 {
            self.hold_until = Some(now + Duration::from_secs(4));
            self.busy_windows = 0;
            return true;
        }
        false
    }

    pub fn can_raise_fps(&self, now: Instant) -> bool {
        self.busy_windows == 0 && self.hold_until.is_none_or(|until| now >= until)
    }
}

#[derive(Debug, PartialEq)]
pub struct WirePlan {
    pub video_kbps: u32,
    pub media_kbps: u32,
    pub constrained: bool,
}

/// A QUIC connection includes non-video traffic. Account for bytes carried
/// over from the previous interval so draining a queue isn't mistaken for a
/// sudden increase in packet overhead. Unknown queue samples are not zero.
#[derive(Default)]
pub struct WireWindow {
    previous: Option<(u64, usize)>,
    pub udp_kbps: Option<u32>,
    pub extra_kbps: Option<u32>,
}

impl WireWindow {
    pub fn sample(&mut self, udp_bytes: u64, pending: Option<usize>,
                  packetized: u64, elapsed: Duration) {
        let previous = self.previous.take();
        self.previous = pending.map(|q| (udp_bytes, q));
        self.udp_kbps = None;
        self.extra_kbps = None;
        let (Some((before, old_queue)), Some(queue)) = (previous, pending) else { return; };
        let Some(sent) = udp_bytes.checked_sub(before) else { return; };
        if !(Duration::from_millis(900)..=Duration::from_secs(2)).contains(&elapsed) {
            return;
        }
        let kbps = |bytes: u64| (bytes as f64 * 0.008 / elapsed.as_secs_f64()).round() as u32;
        self.udp_kbps = Some(kbps(sent));
        if packetized >= 32 * 1024 {
            let admitted = sent.saturating_add(queue as u64).saturating_sub(old_queue as u64);
            self.extra_kbps = Some(kbps(admitted.saturating_sub(packetized)));
        }
    }

    pub fn video_budget(&self, total: u32) -> u32 {
        // An unrelated file transfer must not collapse video on its own.
        total.saturating_sub(self.extra_kbps.unwrap_or(0).min(total / 5))
    }
}

/// Estimate only time spent waiting behind previously admitted data.
/// In-flight packets and the current frame are excluded.
pub fn frame_age_limit(pending_bytes: usize, kbps: u32, fps: u32) -> Duration {
    let drain_ms = (pending_bytes as u64).saturating_mul(8) / u64::from(kbps.max(1));
    let floor_ms = (2000 / u64::from(fps.clamp(5, 240))).clamp(90, 180);
    Duration::from_millis(180u64.saturating_sub(drain_ms).max(floor_ms))
}

#[test]
fn wire_window_discounts_queue_drain_and_resets_missing_samples() {
    let mut w = WireWindow::default();
    let sec = Duration::from_secs(1);
    w.sample(0, Some(40_000), 0, sec);
    w.sample(155_000, Some(10_000), 100_000, sec);
    assert_eq!((w.udp_kbps, w.extra_kbps), (Some(1240), Some(200)));
    assert_eq!(w.video_budget(2000), 1800);
    assert_eq!(w.video_budget(500), 400);
    w.sample(200_000, None, 100_000, sec);
    w.sample(300_000, Some(0), 100_000, sec);
    assert_eq!(w.extra_kbps, None);
    w.sample(10, Some(0), 1_000, sec);
    assert_eq!(w.udp_kbps, None);
    assert_eq!(w.video_budget(2000), 2000);
}

#[test]
fn age_limit_keeps_idle_and_low_fps_streams_safe() {
    assert_eq!(frame_age_limit(0, 1500, 60).as_millis(), 180);
    assert_eq!(frame_age_limit(10_000, 2000, 60).as_millis(), 140);
    assert_eq!(frame_age_limit(90_000, 2000, 60).as_millis(), 90);
    assert_eq!(frame_age_limit(90_000, 2000, 10).as_millis(), 180);
}

impl WirePlan {
    /// The caller supplies the already allocated media budget. Do not subtract
    /// audio/control traffic a second time or treat pacing headroom as capacity.
    pub fn new(media_kbps: u32, requested_kbps: u32, fec: f32) -> Self {
        // Measured overhead can exceed the configured 50% shard ratio
        // when tiny frames require a whole extra packet.
        let net = if fec > 0.5 {
            (f64::from(media_kbps) / (1.0 + f64::from(fec.min(1.0)))).floor() as u32
        } else {
            crate::sqc::NetSqc::video_bitrate_for_budget(media_kbps, fec)
        };
        Self { video_kbps: requested_kbps.min(net), media_kbps, constrained: net < 800 }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dispersed_decoder_drops_require_two_dynamic_windows_and_hold_recovery() {
        let mut d = DecodePressure::default();
        let t0 = Instant::now();
        let mut t = TelemetryFeedback {
            rx_fps: 60, display_window_ms: 1000, decode_p95_ms: 16.0,
            merged_outputs: 12, ..Default::default()
        };
        for i in 0..=40 {
            t.local_drop_frames = u32::from(i % 5 == 1);
            assert_eq!(d.observe(&t, t0 + Duration::from_millis(50 * i)), i == 40);
        }
        assert!(!d.can_raise_fps(t0 + Duration::from_secs(4)));
        assert!(d.can_raise_fps(t0 + Duration::from_secs(6)));
        t.path_epoch += 1;
        t.rx_fps = 3;
        t.local_drop_frames = 10;
        for i in 7..=10 { assert!(!d.observe(&t, t0 + Duration::from_secs(i))); }
    }

    #[test]
    fn wire_plan_never_uses_quality_floor_as_extra_capacity() {
        for kbps in [0, 250, 799, 900, 1200, 2500, 6000, 30000] {
            for fec in [0.0f32, 0.08, 0.22, 0.25, 0.50] {
                let plan = WirePlan::new(kbps, 50000, fec);
                assert!(f64::from(plan.video_kbps) * (1.0 + f64::from(fec)) <= f64::from(kbps) + 0.001);
            }
        }
        assert_eq!(WirePlan::new(900, 1200, 0.25).video_kbps, 720);
    }
}

/// Latch reference loss across the request cooldown and full control queues.
#[derive(Default)]
pub struct ReferenceRecovery {
    pending: bool,
    last_sent: Option<Instant>,
}

impl ReferenceRecovery {
    pub fn lost(&mut self) { self.pending = true; }
    pub fn restored(&mut self) { self.pending = false; }
    pub fn sent(&mut self, now: Instant) { self.last_sent = Some(now); }

    pub fn due(&self, now: Instant, rtt: Duration, startup: bool, silent: bool) -> bool {
        if !self.pending && !startup && !silent { return false; }
        let delay = if self.pending { 80 } else if startup { 250 } else { 500 };
        let network = if rtt < Duration::from_millis(15) { 0 }
            else { (rtt.as_millis() * 2).clamp(120, 650) as u64 };
        self.last_sent.is_none_or(|t| now.saturating_duration_since(t) >= Duration::from_millis(network.max(delay)))
    }
}

#[test]
fn recovery_survives_cooldown_and_busy_control_queue() {
    let mut state = ReferenceRecovery::default();
    let now = Instant::now();
    let rtt = Duration::from_millis(110);
    state.sent(now);
    state.lost();
    assert!(!state.due(now + rtt, rtt, false, false));
    for i in [220, 230] {
        assert!(state.due(now + Duration::from_millis(i), rtt, false, false));
    }
    state.sent(now + Duration::from_millis(230));
    assert!(!state.due(now + Duration::from_millis(240), rtt, false, false));
    state.restored();
    assert!(!state.due(now + Duration::from_secs(1), rtt, false, false));
}

/// Hold protection briefly after an unrecoverable burst. Never carry the
/// extra floor across a path change or a growing bottleneck queue.
#[derive(Default)]
pub struct BurstProtection {
    hold: Option<(Instant, f32)>,
}

impl BurstProtection {
    pub fn floor(&mut self, now: Instant, base: f32, lan: bool, loss: f32,
                 recent: u32, new_loss: bool, queue_ms: f64) -> f32 {
        if queue_ms >= 55.0 || !queue_ms.is_finite() {
            self.hold = None;
            return base.min(0.12);
        }
        if self.hold.is_some_and(|(end, _)| now >= end) { self.hold = None; }
        if (new_loss && recent >= 2) || loss >= 6.0 {
            let target: f32 = if lan { 0.12 } else if recent >= 4 && queue_ms < 25.0 {
                0.30
            } else { 0.22 };
            let ratio = self.hold.map_or(target, |(_, old)| old.max(target));
            self.hold = Some((now + Duration::from_millis(2500), ratio));
        }
        self.hold.map_or(base, |(_, ratio)| base.max(ratio))
    }
}

#[test]
fn burst_protection_decays_and_releases_on_queue_growth() {
    let now = Instant::now();
    let mut p = BurstProtection::default();
    assert_eq!(p.floor(now, 0.04, false, 1.0, 4, true, 12.0), 0.30);
    assert_eq!(p.floor(now, 0.04, false, 0.0, 0, false, 10.0), 0.30);
    assert_eq!(p.floor(now + Duration::from_secs(3), 0.04, false, 0.0, 0, false, 10.0), 0.04);
    assert_eq!(p.floor(now + Duration::from_secs(4), 0.18, false, 9.0, 5, true, 90.0), 0.12);
}

#[test]
fn budget_accounts_for_whole_packet_rounding() {
    assert_eq!(WirePlan::new(3500, 3000, 0.75).video_kbps, 2000);
}
