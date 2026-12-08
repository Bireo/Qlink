//! Dual-domain delay-aware, wireless-loss-tolerant QUIC congestion controllers (v2.1.6-dev).
//!
//! Replaces both `quinn-proto 0.11.19`'s buggy experimental BBR (`cwnd_gain < target_window`
//! explosion to 45–934 MiB) and standard loss-based TCP Cubic (which collapses to `cwnd = 2,400 B`
//! under 2–5% 5G wireless random packet loss AND freezes at `253 KiB` under 0%-loss cellular RLC
//! bufferbloat, driving RTT to 10,721 ms).
//!
//! - [`QlinkCcDomain::Media`] (`qlink/2`):
//!   - Tracks a 10-second windowed `min_rtt` and real ACK delivery bandwidth (`bw_est_bps`).
//!   - **Wireless random-loss immunity**: when `delta_rtt < 30 ms` (router queue is empty), isolated
//!     radio packet losses never slash `cwnd` down to `2 * MTU`; `cwnd` stays `>= max(32 KiB, BDP)`.
//!   - **0%-loss RLC bufferbloat protection**: whenever `delta_rtt >= 35 ms`, immediately shrinks
//!     `cwnd` once per RTT even with zero packet loss, bounding standing queue delay.
//!   - **Hard upper bound**: `cwnd <= max(2.0 * BDP, 512 KiB).min(4 MiB)` — never explodes.
//!
//! - [`QlinkCcDomain::Bulk`] (`qlink-bulk/2`):
//!   - Bounded Westwood/Delay-aware controller: preserves `>= max(64 KiB, 0.95 * BDP)` under 5G
//!     wireless random loss so 8 MiB / 64 MiB transfers saturate the link cleanly, while yielding
//!     promptly whenever `delta_rtt >= 40 ms` so interactive video & audio stay crisp.

use quinn::congestion::{Controller, ControllerFactory, ControllerMetrics};
use quinn_proto::RttEstimator;
use std::any::Any;
use std::sync::Arc;
use std::time::{Duration, Instant};

const MIN_RTT_WINDOW: Duration = Duration::from_secs(10);
const BW_SAMPLE_MIN_WINDOW: Duration = Duration::from_millis(80);

const MEDIA_MIN_CWND_CLEAN: u64 = 96 * 1024;
const MEDIA_MIN_CWND_CONGESTED: u64 = 24 * 1024;
const MEDIA_MAX_CWND_HARD: u64 = 4 * 1024 * 1024;
const MEDIA_MAX_CWND_FLOOR: u64 = 512 * 1024;

const BULK_MIN_CWND_CLEAN: u64 = 128 * 1024;
const BULK_MIN_CWND_CONGESTED: u64 = 24 * 1024;
const BULK_MAX_CWND_HARD: u64 = 8 * 1024 * 1024;
const BULK_MAX_CWND_FLOOR: u64 = 1024 * 1024;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum QlinkCcDomain {
    Media,
    Bulk,
}

#[derive(Debug, Clone)]
pub struct QlinkCcConfig {
    domain: QlinkCcDomain,
    initial_window: u64,
}

impl QlinkCcConfig {
    pub fn media(initial_window: u64) -> Self {
        Self {
            domain: QlinkCcDomain::Media,
            initial_window: initial_window.clamp(MEDIA_MIN_CWND_CLEAN, MEDIA_MAX_CWND_HARD),
        }
    }

    pub fn bulk(initial_window: u64) -> Self {
        Self {
            domain: QlinkCcDomain::Bulk,
            initial_window: initial_window.clamp(BULK_MIN_CWND_CLEAN, BULK_MAX_CWND_HARD),
        }
    }
}

impl ControllerFactory for QlinkCcConfig {
    fn build(self: Arc<Self>, now: Instant, current_mtu: u16) -> Box<dyn Controller> {
        Box::new(QlinkDelayCc::new(self.domain, self.initial_window, now, current_mtu))
    }
}

#[derive(Debug, Clone)]
pub struct QlinkDelayCc {
    domain: QlinkCcDomain,
    initial_window: u64,
    mtu: u64,
    cwnd: u64,
    ssthresh: u64,
    // 10s windowed min_rtt (reset cleanly on route changes without absorbing bufferbloat)
    min_rtt: Option<Duration>,
    min_rtt_at: Instant,
    last_rtt: Option<Duration>,
    // Delivery rate estimator (bytes/sec)
    bw_win_start: Instant,
    bw_win_acked: u64,
    bw_est_bytes_per_sec: f64,
    bw_est_fresh_at: Option<Instant>,
    // Rate-limit congestion / delay reductions to at most once per RTT
    last_loss_cut_at: Option<Instant>,
    last_delay_cut_at: Option<Instant>,
    last_clean_rtt_at: Option<Instant>,
    wireless_loss_streak: u32,
}

impl QlinkDelayCc {
    pub fn new(domain: QlinkCcDomain, initial_window: u64, now: Instant, current_mtu: u16) -> Self {
        let mtu = u64::from(current_mtu.max(1200));
        let hard_max = match domain {
            QlinkCcDomain::Media => MEDIA_MAX_CWND_HARD,
            QlinkCcDomain::Bulk => BULK_MAX_CWND_HARD,
        };
        Self {
            domain,
            initial_window,
            mtu,
            cwnd: initial_window,
            ssthresh: hard_max,
            min_rtt: None,
            min_rtt_at: now,
            last_rtt: None,
            bw_win_start: now,
            bw_win_acked: 0,
            bw_est_bytes_per_sec: 0.0,
            bw_est_fresh_at: None,
            last_loss_cut_at: None,
            last_delay_cut_at: None,
            last_clean_rtt_at: None,
            wireless_loss_streak: 0,
        }
    }

    #[inline]
    fn min_cwnd_clean(&self) -> u64 {
        match self.domain {
            QlinkCcDomain::Media => MEDIA_MIN_CWND_CLEAN.max(self.mtu * 16),
            QlinkCcDomain::Bulk => BULK_MIN_CWND_CLEAN.max(self.mtu * 32),
        }
    }

    #[inline]
    fn min_cwnd_congested(&self) -> u64 {
        match self.domain {
            QlinkCcDomain::Media => MEDIA_MIN_CWND_CONGESTED.max(self.mtu * 8),
            QlinkCcDomain::Bulk => BULK_MIN_CWND_CONGESTED.max(self.mtu * 8),
        }
    }

    #[inline]
    fn bdp_bytes(&self) -> u64 {
        let Some(min_rtt) = self.min_rtt else {
            return self.initial_window;
        };
        if self.bw_est_bytes_per_sec <= 0.0 {
            return self.initial_window;
        }
        let rtt_s = min_rtt.as_secs_f64().clamp(0.001, 2.0);
        (self.bw_est_bytes_per_sec * rtt_s).round() as u64
    }

    /// Dynamic upper ceiling prevents `quinn-proto 0.11.19` BBR-style megabyte explosion while
    /// allowing high-speed LAN/fiber links to saturate smoothly up to hard max.
    #[inline]
    fn dynamic_max_cwnd(&self) -> u64 {
        let bdp = self.bdp_bytes();
        let (mult, floor, hard) = match self.domain {
            QlinkCcDomain::Media => (2.0_f64, MEDIA_MAX_CWND_FLOOR, MEDIA_MAX_CWND_HARD),
            QlinkCcDomain::Bulk => (2.5_f64, BULK_MAX_CWND_FLOOR, BULK_MAX_CWND_HARD),
        };
        let bdp_cap = ((bdp as f64) * mult).round() as u64;
        bdp_cap.max(floor).min(hard)
    }

    #[inline]
    fn delta_rtt_ms(&self) -> f64 {
        match (self.last_rtt, self.min_rtt) {
            (Some(cur), Some(min)) => cur.saturating_sub(min).as_secs_f64() * 1000.0,
            _ => 0.0,
        }
    }

    fn update_rtt_and_bw(
        &mut self,
        now: Instant,
        acked_bytes: u64,
        app_limited: bool,
        sample: Duration,
        smoothed: Duration,
        rtt_min_hint: Duration,
    ) {
        self.last_rtt = Some(sample);

        // Windowed min_rtt: adopt any lower RTT immediately (`sample.min(smoothed)`), so Relay->LAN
        // promotion drops baseline immediately. After 10s, only refresh upward when the link is NOT
        // suffering severe cellular bufferbloat (> +60ms over prev_min or > 2x), preventing 200ms
        // standing RLC queues from poisoning `min_rtt` while allowing genuine route step-ups (e.g.
        // LAN 2ms -> Relay 45ms) to adapt once stable.
        let mut lowest = sample.min(smoothed);
        if !rtt_min_hint.is_zero() {
            lowest = lowest.min(rtt_min_hint);
        }
        match self.min_rtt {
            None => {
                self.min_rtt = Some(lowest.max(Duration::from_millis(1)));
                self.min_rtt_at = now;
            }
            Some(prev_min) => {
                let candidate_down = sample.min(smoothed);
                if candidate_down <= prev_min {
                    self.min_rtt = Some(candidate_down.max(Duration::from_millis(1)));
                    self.min_rtt_at = now;
                } else if now.saturating_duration_since(self.min_rtt_at) >= MIN_RTT_WINDOW {
                    // Only adopt a higher baseline when either app-limited/low-cwnd (queue empty)
                    // or the step-up is modest (genuine route change, not 200ms cellular bufferbloat).
                    let queue_likely_empty = app_limited || self.cwnd <= self.min_cwnd_clean();
                    let modest_shift = smoothed
                        <= prev_min
                            .saturating_add(Duration::from_millis(60))
                            .min(prev_min.saturating_mul(2).max(Duration::from_millis(80)));
                    if queue_likely_empty || modest_shift {
                        self.min_rtt = Some(smoothed.max(Duration::from_millis(1)));
                        self.min_rtt_at = now;
                    }
                }
            }
        }

        // Sliding ACK delivery-rate sample.
        // CRITICAL: Never let `app_limited` static-desktop keepalives or >1s idle gaps decay
        // `bw_est_bytes_per_sec` toward 0; otherwise the next post-idle jitter/loss collapses
        // `cwnd` and `ssthresh` straight to `16 KiB`!
        let dt = now.saturating_duration_since(self.bw_win_start);
        if dt > Duration::from_secs(1) {
            self.bw_win_start = now;
            self.bw_win_acked = acked_bytes;
            return;
        }
        self.bw_win_acked = self.bw_win_acked.saturating_add(acked_bytes);
        let min_win = self
            .min_rtt
            .unwrap_or(BW_SAMPLE_MIN_WINDOW)
            .clamp(BW_SAMPLE_MIN_WINDOW, Duration::from_millis(250));
        if dt >= min_win && self.bw_win_acked > 0 {
            let inst_bps = (self.bw_win_acked as f64) / dt.as_secs_f64();
            if app_limited {
                // Only revise upward during app-limited intervals; never decay downward.
                if inst_bps > self.bw_est_bytes_per_sec {
                    self.bw_est_bytes_per_sec = if self.bw_est_bytes_per_sec <= 0.0 {
                        inst_bps
                    } else {
                        self.bw_est_bytes_per_sec * 0.65 + inst_bps * 0.35
                    };
                    self.bw_est_fresh_at = Some(now);
                }
            } else {
                if self.bw_est_bytes_per_sec <= 0.0 {
                    self.bw_est_bytes_per_sec = inst_bps;
                } else if inst_bps >= self.bw_est_bytes_per_sec {
                    self.bw_est_bytes_per_sec = self.bw_est_bytes_per_sec * 0.65 + inst_bps * 0.35;
                } else {
                    self.bw_est_bytes_per_sec = self.bw_est_bytes_per_sec * 0.85 + inst_bps * 0.15;
                }
                self.bw_est_fresh_at = Some(now);
            }
            self.bw_win_start = now;
            self.bw_win_acked = 0;
        }
    }

    #[inline]
    fn has_fresh_bw_est(&self, now: Instant) -> bool {
        self.bw_est_bytes_per_sec > 0.0
            && self
                .bw_est_fresh_at
                .is_some_and(|t| now.saturating_duration_since(t) <= Duration::from_secs(5))
    }

    pub(crate) fn on_ack_sample(
        &mut self,
        now: Instant,
        bytes: u64,
        app_limited: bool,
        conservative_rtt: Duration,
        smoothed_rtt: Duration,
        min_rtt_hint: Duration,
    ) {
        self.update_rtt_and_bw(
            now,
            bytes,
            app_limited,
            conservative_rtt,
            smoothed_rtt,
            min_rtt_hint,
        );
        let delta_ms = self.delta_rtt_ms();
        let cooldown = self
            .min_rtt
            .unwrap_or(Duration::from_millis(50))
            .clamp(Duration::from_millis(35), Duration::from_millis(250));

        let (delay_thresh_ms, severe_thresh_ms) = match self.domain {
            QlinkCcDomain::Media => (35.0, 95.0),
            QlinkCcDomain::Bulk => (40.0, 100.0),
        };

        // 1. 0%-loss RLC/router queue inflation protection (prevents 10,721ms cellular bufferbloat!)
        if delta_ms >= delay_thresh_ms {
            let cooled = self
                .last_delay_cut_at
                .is_none_or(|t| now.saturating_duration_since(t) >= cooldown);
            if cooled {
                self.last_delay_cut_at = Some(now);
                let target_factor = if delta_ms >= severe_thresh_ms {
                    0.65
                } else {
                    0.85
                };
                let shrunk = ((self.cwnd as f64) * target_factor).round() as u64;
                let floor = self.min_cwnd_congested();
                self.cwnd = if self.has_fresh_bw_est(now) {
                    let bdp_target = ((self.bdp_bytes() as f64) * 1.10).round() as u64;
                    shrunk.min(bdp_target.max(floor)).max(floor)
                } else {
                    shrunk.max(floor)
                };
                self.ssthresh = self.cwnd;
                self.wireless_loss_streak = 0;
            }
            return;
        }

        // Queue is clean -> decay wireless loss streak at most once per RTT (not per packet!)
        if delta_ms < 20.0 {
            let rtt_cooled = self
                .last_clean_rtt_at
                .is_none_or(|t| now.saturating_duration_since(t) >= cooldown);
            if rtt_cooled {
                self.last_clean_rtt_at = Some(now);
                self.wireless_loss_streak = self.wireless_loss_streak.saturating_sub(1);
            }
        }

        if app_limited {
            // Even when app-limited on clean links, ensure cwnd never stays trapped below clean floor.
            self.cwnd = self.cwnd.max(self.min_cwnd_clean()).min(self.dynamic_max_cwnd());
            return;
        }

        // 2. Smooth growth when queue is genuinely clean (delta_rtt < 25ms)
        if delta_ms < 25.0 {
            if self.cwnd < self.ssthresh {
                // Bounded startup growth (+bytes, never unbounded BBR explosion)
                self.cwnd = self.cwnd.saturating_add(bytes);
            } else {
                // Responsive additive congestion avoidance (~4 MSS per RTT when queue is empty)
                // so 5G/WAN links escape low cwnd and reach 15-35 Mbps within ~1.5s without bloat.
                let mult = if delta_ms < 15.0 { 4 } else { 2 };
                let inc = (self.mtu.saturating_mul(bytes).saturating_mul(mult))
                    .checked_div(self.cwnd.max(self.mtu))
                    .unwrap_or(self.mtu)
                    .max(1);
                self.cwnd = self.cwnd.saturating_add(inc);
            }
            self.cwnd = self
                .cwnd
                .clamp(self.min_cwnd_clean(), self.dynamic_max_cwnd());
        }
    }
}

impl Controller for QlinkDelayCc {
    fn on_ack(
        &mut self,
        now: Instant,
        _sent: Instant,
        bytes: u64,
        app_limited: bool,
        rtt: &RttEstimator,
    ) {
        self.on_ack_sample(now, bytes, app_limited, rtt.conservative(), rtt.get(), rtt.min());
    }

    fn on_congestion_event(
        &mut self,
        now: Instant,
        sent: Instant,
        is_persistent_congestion: bool,
        _lost_bytes: u64,
    ) {
        if is_persistent_congestion {
            self.cwnd = self.min_cwnd_congested();
            self.ssthresh = self.cwnd;
            self.last_loss_cut_at = Some(now);
            self.wireless_loss_streak = 0;
            return;
        }

        // At most one loss reaction per RTT / sent-flight so a burst drop in 1 frame never slashes 5x.
        if let Some(last) = self.last_loss_cut_at {
            if sent <= last {
                return;
            }
            let rtt_cd = self
                .min_rtt
                .unwrap_or(Duration::from_millis(50))
                .clamp(Duration::from_millis(30), Duration::from_millis(200));
            if now.saturating_duration_since(last) < rtt_cd {
                return;
            }
        }
        self.last_loss_cut_at = Some(now);

        let delta_ms = self.delta_rtt_ms();
        let bdp = self.bdp_bytes();

        if delta_ms < 25.0 {
            // Queue is EMPTY -> wireless random packet loss (5G/Wi-Fi RF noise), NOT bufferbloat!
            // Never apply Reno-style -10% cuts on empty-queue wireless loss (Mathis law traps cwnd
            // at the floor -> 3.2 Mbps cap on 5G!). Hold cwnd steady & preserve ssthresh headroom
            // while delay-based protection (`delta_ms >= 35ms`) still bounds queue delay immediately.
            self.wireless_loss_streak = self.wireless_loss_streak.saturating_add(1);
            let floor = self.min_cwnd_clean();
            let bdp_floor = match self.domain {
                QlinkCcDomain::Media => bdp.max(floor),
                QlinkCcDomain::Bulk => ((bdp as f64) * 0.95).round() as u64,
            }
            .max(floor);

            let factor = match self.domain {
                QlinkCcDomain::Media => {
                    if self.wireless_loss_streak >= 6 {
                        0.97
                    } else {
                        1.0
                    }
                }
                QlinkCcDomain::Bulk => {
                    if self.wireless_loss_streak >= 4 {
                        0.92
                    } else {
                        0.97
                    }
                }
            };
            let trimmed = ((self.cwnd as f64) * factor).round() as u64;
            self.cwnd = trimmed.max(bdp_floor).min(self.dynamic_max_cwnd());
            // Keep ssthresh above cwnd during empty-queue RF loss so recovery never stalls!
            self.ssthresh = self
                .ssthresh
                .max(self.cwnd.saturating_mul(5) / 4)
                .min(self.dynamic_max_cwnd());
        } else {
            // Queue inflation + packet loss -> genuine router/link congestion: back off cleanly!
            self.wireless_loss_streak = 0;
            let floor = self.min_cwnd_congested();
            let factor = match self.domain {
                QlinkCcDomain::Media => 0.72,
                QlinkCcDomain::Bulk => 0.70,
            };
            let cut = ((self.cwnd as f64) * factor).round() as u64;
            self.cwnd = if self.has_fresh_bw_est(now) {
                let bdp_target = ((bdp as f64) * 0.90).round() as u64;
                cut.min(bdp_target.max(floor)).max(floor)
            } else {
                cut.max(floor)
            };
            self.ssthresh = self.cwnd;
        }
    }

    fn on_mtu_update(&mut self, new_mtu: u16) {
        self.mtu = u64::from(new_mtu.max(1200));
        self.cwnd = self.cwnd.max(self.min_cwnd_congested());
    }

    fn window(&self) -> u64 {
        self.cwnd
    }

    fn metrics(&self) -> ControllerMetrics {
        let mut m = ControllerMetrics::default();
        m.congestion_window = self.cwnd;
        m.ssthresh = Some(self.ssthresh);
        if self.bw_est_bytes_per_sec > 0.0 {
            m.pacing_rate = Some((self.bw_est_bytes_per_sec * 8.0) as u64);
        }
        m
    }

    fn clone_box(&self) -> Box<dyn Controller> {
        Box::new(self.clone())
    }

    fn initial_window(&self) -> u64 {
        self.initial_window
    }

    fn into_any(self: Box<Self>) -> Box<dyn Any> {
        self
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ack(cc: &mut QlinkDelayCc, now: Instant, bytes: u64, rtt_ms: u64, min_ms: u64) {
        cc.on_ack_sample(
            now,
            bytes,
            false,
            Duration::from_millis(rtt_ms),
            Duration::from_millis(rtt_ms),
            Duration::from_millis(min_ms),
        );
    }

    #[test]
    fn media_cc_resists_5g_random_loss_without_2400b_collapse() {
        let t0 = Instant::now();
        let mut cc = QlinkDelayCc::new(QlinkCcDomain::Media, 96 * 1024, t0, 1200);

        // Warm up baseline RTT & bandwidth estimate (~4 Mbps = 500 KB/s -> BDP ~40 KB at 80ms)
        for i in 1..=10 {
            let now = t0 + Duration::from_millis(i * 100);
            ack(&mut cc, now, 50_000, 80, 80);
        }

        // Simulate 40 rounds of 5G random wireless packet loss with flat 80ms RTT (delta_rtt == 0)
        for i in 11..=50 {
            let now = t0 + Duration::from_millis(i * 100);
            let sent = now - Duration::from_millis(80);
            cc.on_congestion_event(now, sent, false, 1200);
            ack(&mut cc, now + Duration::from_millis(10), 40_000, 80, 80);
        }

        assert!(
            cc.window() >= MEDIA_MIN_CWND_CLEAN,
            "5G random wireless loss must NEVER collapse media cwnd to 2400B; got {} B",
            cc.window()
        );
    }

    #[test]
    fn media_cc_cuts_cwnd_on_zero_loss_rlc_delay_inflation() {
        let t0 = Instant::now();
        let mut cc = QlinkDelayCc::new(QlinkCcDomain::Media, 256 * 1024, t0, 1200);

        // Establish 80ms clean baseline at 256 KiB cwnd
        ack(&mut cc, t0 + Duration::from_millis(100), 20_000, 80, 80);
        let before = cc.window();
        assert!(before >= 200 * 1024);

        // Cellular RLC buffers packets with ZERO packet loss -> RTT inflates 80ms -> 300ms
        for i in 1..=8 {
            let now = t0 + Duration::from_millis(100 + i * 150);
            ack(&mut cc, now, 6_000, 300, 80);
        }

        assert!(
            cc.window() < before / 2,
            "0%-loss cellular RLC delay inflation MUST cut cwnd decisively (was {before}, now {})",
            cc.window()
        );
        assert!(
            cc.window() >= MEDIA_MIN_CWND_CONGESTED,
            "congested floor must stay usable (>=16KiB), got {}",
            cc.window()
        );
    }

    #[test]
    fn bulk_cc_sustains_5g_throughput_under_loss_and_yields_on_delay() {
        let t0 = Instant::now();
        let mut cc = QlinkDelayCc::new(QlinkCcDomain::Bulk, 128 * 1024, t0, 1200);

        // 20 Mbps cellular uplink (~2.5 MB/s -> BDP ~200 KB at 80ms)
        for i in 1..=6 {
            let now = t0 + Duration::from_millis(i * 100);
            ack(&mut cc, now, 250_000, 80, 80);
        }

        // Isolated 5G random loss (RTT stays 80ms) -> bulk must stay >= 64 KiB (never 2400B timeout)
        for i in 7..=20 {
            let now = t0 + Duration::from_millis(i * 100);
            let sent = now - Duration::from_millis(80);
            cc.on_congestion_event(now, sent, false, 1200);
            ack(&mut cc, now + Duration::from_millis(5), 200_000, 80, 80);
        }
        let under_loss = cc.window();
        assert!(
            under_loss >= BULK_MIN_CWND_CLEAN,
            "bulk cwnd under 5G wireless loss must stay >= 64KiB, got {under_loss}"
        );

        // Queue inflation (RTT 80ms -> 220ms) -> bulk must yield immediately
        for i in 21..=26 {
            let now = t0 + Duration::from_millis(i * 150);
            ack(&mut cc, now, 20_000, 220, 80);
        }
        assert!(
            cc.window() < under_loss,
            "bulk must yield when delta_rtt inflates: before={under_loss}, after={}",
            cc.window()
        );
    }

    #[test]
    fn hard_cap_prevents_bbr_megabyte_cwnd_explosion() {
        let t0 = Instant::now();
        let mut media = QlinkDelayCc::new(QlinkCcDomain::Media, 96 * 1024, t0, 1200);
        let mut bulk = QlinkDelayCc::new(QlinkCcDomain::Bulk, 128 * 1024, t0, 1200);

        for i in 1..=500 {
            let now = t0 + Duration::from_millis(i * 20);
            ack(&mut media, now, 500_000, 5, 5);
            ack(&mut bulk, now, 500_000, 5, 5);
        }

        assert!(media.window() <= MEDIA_MAX_CWND_HARD);
        assert!(bulk.window() <= BULK_MAX_CWND_HARD);
    }

    #[test]
    fn static_desktop_app_limited_idle_never_collapses_cwnd_to_16kb() {
        let t0 = Instant::now();
        let mut cc = QlinkDelayCc::new(QlinkCcDomain::Media, 96 * 1024, t0, 1200);

        // Active 12 Mbps video (~1.5 MB/s -> BDP ~120 KB at 80ms)
        for i in 1..=10 {
            let now = t0 + Duration::from_millis(i * 100);
            ack(&mut cc, now, 150_000, 80, 80);
        }
        let active_cwnd = cc.window();
        assert!(active_cwnd >= 96 * 1024);

        // Simulate 60 seconds of static desktop keepalives (small app_limited=true ACKs every 2.5s)
        for k in 1..=24 {
            let now = t0 + Duration::from_millis(1000 + k * 2500);
            cc.on_ack_sample(
                now,
                64,
                true,
                Duration::from_millis(80),
                Duration::from_millis(80),
                Duration::from_millis(80),
            );
        }

        // Now user scrolls and hits a single 45ms delay jitter -> must NOT collapse straight to 16 KiB!
        let jitter_at = t0 + Duration::from_millis(62_000);
        cc.on_ack_sample(
            jitter_at,
            4_800,
            false,
            Duration::from_millis(125),
            Duration::from_millis(100),
            Duration::from_millis(80),
        );
        assert!(
            cc.window() >= 64 * 1024,
            "post-idle single jitter must not collapse cwnd to 16KiB: got {}",
            cc.window()
        );
    }

    #[test]
    fn media_cc_sustains_high_bitrate_under_5g_random_loss_without_32kb_prison() {
        let t0 = Instant::now();
        let mut cc = QlinkDelayCc::new(QlinkCcDomain::Media, 192 * 1024, t0, 1200);

        // Simulate 60 rounds (~6s) of 5G IPv6 Direct with flat 80ms RTT + heavy 5% RF random loss
        // (1 loss event every 100ms, matching real 2.1.6-dev field logs where ce climbed 10/sec!).
        for i in 1..=60 {
            let now = t0 + Duration::from_millis(i * 100);
            let sent = now - Duration::from_millis(80);
            cc.on_congestion_event(now, sent, false, 1200);
            ack(&mut cc, now + Duration::from_millis(10), 180_000, 80, 80);
        }

        // At 80ms RTT, >= 160 KiB cwnd supports >= 16 Mbps (vs 32 KiB = 3.2 Mbps prison!)
        assert!(
            cc.window() >= 160 * 1024,
            "empty-queue 5G random loss must NOT trap cwnd at 32KiB; got {} B",
            cc.window()
        );

        // Now inject genuine bufferbloat (RTT 80ms -> 200ms) -> must still cut decisively!
        let pre_bloat = cc.window();
        for i in 1..=6 {
            let now = t0 + Duration::from_millis(6200 + i * 120);
            ack(&mut cc, now, 20_000, 200, 80);
        }
        assert!(
            cc.window() < pre_bloat * 3 / 4,
            "genuine queue inflation must still cut cwnd (was {pre_bloat}, now {})",
            cc.window()
        );
    }
}
