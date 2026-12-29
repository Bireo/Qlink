//! bpp-anchored Operating Point Selector + zero-overhead Content Probe (M2).
//!
//! Inverts the legacy "fixed pixels chasing bitrate" control axis into:
//! `bpp = (bitrate_kbps * 1000) / (W * H * fps)` anchored to codec efficiency (`H.264 / HEVC / AV1`),
//! viewer physical capability (`max_width x max_height`), content class (`Static / OfficeText / Motion`),
//! and user quality intent (`Auto / OfficeText / Gaming / PowerSave`).

use qlink_proto::control::{QualityIntentMode, VideoCodec};
use std::time::{Duration, Instant};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ContentClass {
    Static,
    OfficeText,
    Motion,
}

/// Zero-overhead content classifier driven by DXGI DirtyRects damage ratio, encoded frame byte variance,
/// and recent user input activity (no extra GPU shaders or CPU pixel reads).
pub struct ContentProbe {
    ema_damage: f32,
    ema_frame_kb: f32,
    last_damage_at: Option<Instant>,
    last_class: ContentClass,
    motion_since: Option<Instant>,
    last_motion: Option<Instant>,
}

impl Default for ContentProbe {
    fn default() -> Self {
        Self::new()
    }
}

impl ContentProbe {
    pub fn new() -> Self {
        Self {
            ema_damage: 0.0,
            ema_frame_kb: 0.0,
            last_damage_at: None,
            last_class: ContentClass::OfficeText,
            motion_since: None,
            last_motion: None,
        }
    }

    /// Normalize a delta frame to the 1080p60 H.264 reference used by the
    /// classifier. Keyframes and recovery bursts are excluded at the producer.
    pub fn observe_video(&mut self, damage: f32, bytes: usize, size: (u32, u32),
        interval: Duration, codec: VideoCodec, now: Instant) -> ContentClass {
        let pixels = f64::from(size.0.max(1)) * f64::from(size.1.max(1));
        let cadence = (1.0 / (interval.as_secs_f64() * 60.0)).clamp(0.25, 2.0);
        let codec_scale = match codec {
            VideoCodec::H265 => 0.036 / 0.022,
            VideoCodec::Av1 => 0.036 / 0.016,
            _ => 1.0,
        };
        let normalized = bytes as f64 * (1920.0 * 1080.0 / pixels) * cadence * codec_scale;
        // A single unusually large transition cannot label a static desktop as motion.
        let previous = self.last_class;
        let candidate = self.observe(damage, normalized.min(96.0 * 1024.0) as usize, now);
        // A window switch or a single full-screen refresh is not a video.
        // Use elapsed time so 30 Hz and 120 Hz devices have the same dwell.
        if candidate == ContentClass::Motion {
            let start = *self.motion_since.get_or_insert(now);
            if previous == ContentClass::Motion || now.saturating_duration_since(start) >= Duration::from_millis(80) {
                self.last_motion = Some(now);
            } else {
                self.last_class = ContentClass::OfficeText;
            }
        } else {
            self.motion_since = None;
            if candidate == ContentClass::OfficeText && self.last_motion.is_some_and(|t|
                now.saturating_duration_since(t) < Duration::from_millis(250))
            {
                self.last_class = ContentClass::Motion;
            }
        }
        self.last_class
    }
    pub fn observe(&mut self, damage_ratio: f32, frame_bytes: usize, now: Instant) -> ContentClass {
        let dmg = if damage_ratio.is_finite() {
            damage_ratio.clamp(0.0, 1.0)
        } else {
            0.0
        };
        if dmg > 0.0005 {
            self.last_damage_at = Some(now);
        }
        let kb = frame_bytes as f32 / 1024.0;
        self.ema_damage = self.ema_damage * 0.75 + dmg * 0.25;
        self.ema_frame_kb = self.ema_frame_kb * 0.8 + kb * 0.2;

        let idle_for = self
            .last_damage_at
            .map_or(Duration::from_secs(10), |t| now.saturating_duration_since(t));

        self.last_class = if idle_for >= Duration::from_secs(2) && self.ema_damage < 0.005 {
            ContentClass::Static
        } else if self.ema_damage >= 0.35 || self.ema_frame_kb >= 45.0 {
            ContentClass::Motion
        } else {
            ContentClass::OfficeText
        };
        self.last_class
    }

    pub fn current(&self) -> ContentClass {
        self.last_class
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct OperatingPoint {
    pub width: u32,
    pub height: u32,
    pub fps: u32,
    pub min_qp: u32,
    pub max_qp: u32,
    pub tier_index: usize,
}

/// Computes `bpp = (bitrate_kbps * 1000) / (width * height * fps)`.
#[inline]
pub fn compute_bpp(bitrate_kbps: u32, width: u32, height: u32, fps: u32) -> f32 {
    let denom = (width.max(1) as f64) * (height.max(1) as f64) * (fps.max(1) as f64);
    ((bitrate_kbps as f64) * 1000.0 / denom) as f32
}

/// Snaps near-16:9 scaled targets to standard hardware-friendly resolutions (`1080p`, `900p`, `720p`)
/// so Auto downscaling never produces non-standard `1920x1072` or `2240x1264` frames.
#[inline]
fn snap_standard_16_9(w: u32, h: u32, max_w: u32, max_h: u32) -> Option<(u32, u32)> {
    // Check if source ceiling is ~16:9 (within 2%)
    let aspect = (max_w as f64) / (max_h.max(1) as f64);
    let target_aspect = f64::from(w) / f64::from(h.max(1));
    if (aspect - (16.0 / 9.0)).abs() > 0.04 || (target_aspect - aspect).abs() > 0.04 {
        return None;
    }
    const LADDER: [(u32, u32); 5] = [
        (3840, 2160),
        (2560, 1440),
        (1920, 1080),
        (1600, 900),
        (1280, 720),
    ];
    let mut best: Option<(u32, u32)> = None;
    let mut best_diff = u32::MAX;
    for &(sw, sh) in &LADDER {
        if sw <= max_w && sh <= max_h {
            let diff = sw.abs_diff(w) + sh.abs_diff(h);
            if diff < best_diff {
                best_diff = diff;
                best = Some((sw, sh));
            }
        }
    }
    best
}

/// Aligns dimensions to multiples of 16 (or standard 16:9 targets like 1920x1080 / 1600x900) required by HW encoders.
#[inline]
pub fn align16_bounded(w: u32, h: u32, max_w: u32, max_h: u32) -> (u32, u32) {
    if let Some((sw, sh)) = snap_standard_16_9(w, h, max_w, max_h) {
        return (sw, sh);
    }
    let aw = ((w / 16) * 16).clamp(320, max_w.max(320)) & !1;
    let ah = ((h / 16) * 16).clamp(240, max_h.max(240)) & !1;
    (aw, ah)
}

/// Computes effective ceiling `min(src, cfg_max, peer_max)` preserving source aspect ratio.
pub fn effective_max_dimensions(
    src_w: u32,
    src_h: u32,
    cfg_max_w: u32,
    cfg_max_h: u32,
    peer_max_w: u32,
    peer_max_h: u32,
) -> (u32, u32) {
    let bound_w = match (cfg_max_w > 0, peer_max_w >= 640) {
        (true, true) => cfg_max_w.min(peer_max_w),
        (true, false) => cfg_max_w,
        (false, true) => peer_max_w,
        (false, false) => src_w,
    };
    let bound_h = match (cfg_max_h > 0, peer_max_h >= 360) {
        (true, true) => cfg_max_h.min(peer_max_h),
        (true, false) => cfg_max_h,
        (false, true) => peer_max_h,
        (false, false) => src_h,
    };
    let (mut w, mut h) = (src_w.max(320), src_h.max(240));
    let mut scaled = false;
    if bound_w > 0 && w > bound_w {
        h = ((u64::from(h) * u64::from(bound_w)) / u64::from(w)) as u32;
        w = bound_w;
        scaled = true;
    }
    if bound_h > 0 && h > bound_h {
        w = ((u64::from(w) * u64::from(bound_h)) / u64::from(h)) as u32;
        h = bound_h;
        scaled = true;
    }
    if scaled {
        // Align downscaled frames to 16px blocks for NVENC/VideoToolbox sharpness (avoids odd 2094x1178 blur)
        align16_bounded(w, h, bound_w.max(320), bound_h.max(240))
    } else {
        ((w & !1).max(320), (h & !1).max(240))
    }
}

// Readability-first scale ladder:
// - 50% allows crisp 2x2 integer 4K->1080p and 1440p->720p downscaling on constrained links,
//   while `dims_for_tier` enforces a hard 1280x720 floor so 1080p NEVER collapses into mosaic!
const SCALE_LADDER_PCT: [u32; 5] = [100, 88, 75, 67, 50];
const DOWNSCALE_DWELL: Duration = Duration::from_secs(4);
const UPSCALE_DWELL: Duration = Duration::from_secs(2);
const SWITCH_COOLDOWN: Duration = Duration::from_millis(2200);

#[derive(Clone, Debug)]
pub struct OperatingPointSelector {
    slow_upgrade: bool,
    text_trial: bool,
    text_limited: bool,
    text_since: Option<Instant>,
    tier_index: usize,
    initialized: bool,
    below_since: Option<Instant>,
    above_since: Option<Instant>,
    last_switch: Option<Instant>,
}

impl Default for OperatingPointSelector {
    fn default() -> Self {
        Self::new()
    }
}

impl OperatingPointSelector {
    pub fn new() -> Self {
        Self {
            slow_upgrade: std::env::var("QLINK_STABLE_UPSCALE").is_ok_and(|v| v == "1"),
            text_trial: std::env::var("QLINK_NORMALIZE_CONTENT").is_ok_and(|v| v == "1"),
            text_limited: false,
            text_since: None,
            tier_index: 0,
            initialized: false,
            below_since: None,
            above_since: None,
            last_switch: None,
        }
    }

    pub fn reset(&mut self) {
        self.text_limited = false;
        self.text_since = None;
        self.initialized = false;
        self.tier_index = 0;
        self.below_since = None;
        self.above_since = None;
        self.last_switch = None;
    }

    fn bpp_bounds(codec: VideoCodec, _intent: QualityIntentMode, content: ContentClass) -> (f32, f32) {
        // Tighten upscale threshold to ~1.25x bpp_low (instead of ~1.9x) so Auto recovers
        // back to 100% native sharpness quickly once bandwidth rebounds!
        let (base_low, base_high) = match codec {
            VideoCodec::H265 => (0.022, 0.028),
            VideoCodec::Av1 => (0.016, 0.021),
            _ => (0.036, 0.045), // H.264
        };
        let scale = match content {
            ContentClass::OfficeText => 1.05,
            ContentClass::Motion => 0.90,
            ContentClass::Static => 1.0,
        };
        (base_low * scale, base_high * scale)
    }

    pub fn qp_bounds_for(codec: VideoCodec, bitrate_kbps: u32, _intent: QualityIntentMode) -> (u32, u32) {
        let _is_hevc_or_av1 = matches!(codec, VideoCodec::H265 | VideoCodec::Av1);
        // Balanced QP ladder: strictly decreasing `minQP` preserves crisp detail across tiers,
        // while keeping `maxQP` in [38, 46] so NVENC `enableMaxQP` NEVER overrides `maxBitRate`/VBV
        // and overshoots 14M -> 21.7-35.1M on high-motion 1440P/4K scenes!
        if bitrate_kbps >= 50_000 {
            (2, 38)
        } else if bitrate_kbps >= 34_000 {
            (4, 40)
        } else if bitrate_kbps >= 20_000 {
            (6, 42)
        } else if bitrate_kbps >= 11_000 {
            (8, 44)
        } else if bitrate_kbps >= 5_000 {
            (12, 46)
        } else {
            (14, 46)
        }
    }

    fn qp_bounds(codec: VideoCodec, bitrate_kbps: u32, intent: QualityIntentMode) -> (u32, u32) {
        Self::qp_bounds_for(codec, bitrate_kbps, intent)
    }

    fn dims_for_tier(base_w: u32, base_h: u32, tier: usize) -> (u32, u32) {
        let pct = SCALE_LADDER_PCT[tier.min(SCALE_LADDER_PCT.len() - 1)];
        if pct >= 100 {
            return (base_w, base_h);
        }
        // One scale for both axes. Clamping them separately stretches portrait
        // and ultrawide desktops when only one axis reaches the readability floor.
        let (floor_w, floor_h) = if base_w >= base_h { (1280, 720) } else { (720, 1280) };
        let scale = (f64::from(pct) / 100.0)
            .max(f64::from(floor_w) / f64::from(base_w.max(1)))
            .max(f64::from(floor_h) / f64::from(base_h.max(1)))
            .min(1.0);
        if scale == 1.0 { return (base_w, base_h); }
        let sw = (f64::from(base_w) * scale).round() as u32;
        let sh = (f64::from(base_h) * scale).round() as u32;
        align16_bounded(sw, sh, base_w, base_h)
    }

    /// Selects the optimal `(W, H, fps, QP)` operating point with hysteresis and startup instant pick.
    #[allow(clippy::too_many_arguments)]
    pub fn select(
        &mut self,
        src_w: u32,
        src_h: u32,
        cfg_max_w: u32,
        cfg_max_h: u32,
        peer_max_w: u32,
        peer_max_h: u32,
        bitrate_kbps: u32,
        fps_ceiling: u32,
        codec: VideoCodec,
        intent: QualityIntentMode,
        content: ContentClass,
        link_clean: bool,
        now: Instant,
    ) -> OperatingPoint {
        // Negotiated decode ceilings are hard limits, regardless of link rate.
        let (base_w, base_h) =
            effective_max_dimensions(src_w, src_h, cfg_max_w, cfg_max_h, peer_max_w, peer_max_h);
        let eff_fps = if fps_ceiling >= qlink_proto::quality::UNLIMITED_FPS {
            240
        } else {
            fps_ceiling.clamp(15, 240)
        };
        // Evaluate resolution bpp against <=120 FPS so selecting 144/240/Unlimited on mostly-static
        // desktop streams never forces an instant startup downscale to 75%/50%.
        let (bpp_low, bpp_high) = Self::bpp_bounds(codec, intent, content);
        let allows_text_preserve = matches!(
            intent,
            QualityIntentMode::Auto | QualityIntentMode::OfficeText
        );
        // P2.1: Spend more bits per frame before sacrificing native text resolution.
        // Both Auto (when OfficeText is detected) and explicit OfficeText intent automatically
        // preserve native resolution at 30fps by default (not gated behind QLINK_NORMALIZE_CONTENT).
        if !allows_text_preserve || eff_fps <= 30 {
            self.text_limited = false;
            self.text_since = None;
        } else {
            let native = compute_bpp(bitrate_kbps, base_w, base_h, eff_fps.min(120));
            let enter_eligible = match intent {
                QualityIntentMode::OfficeText => content != ContentClass::Motion,
                QualityIntentMode::Auto => content == ContentClass::OfficeText,
                _ => false,
            };
            let change = if self.text_limited {
                content == ContentClass::Motion || (link_clean && native >= bpp_high)
            } else {
                enter_eligible && native < bpp_low
            };
            if change {
                let dwell = if self.text_limited { UPSCALE_DWELL } else { Duration::from_secs(1) };
                let since = *self.text_since.get_or_insert(now);
                if !self.initialized || now.saturating_duration_since(since) >= dwell {
                    self.text_limited = !self.text_limited;
                    self.text_since = None;
                }
            } else {
                self.text_since = None;
            }
        }
        let eff_fps = if self.text_limited { 30 } else { eff_fps };
        let bpp_fps = eff_fps.min(120);
        let (mut min_qp, mut max_qp) = Self::qp_bounds(codec, bitrate_kbps, intent);
        if content == ContentClass::Static {
            // Keep static keepalive frames lightweight (prevents QP 1-4 burning 11-15.6 Mbps on idle desktop/lockscreen)
            min_qp = min_qp.max(16);
        }
        let mut text_preserve_active = self.text_limited;
        if allows_text_preserve && (self.text_limited || content == ContentClass::OfficeText) {
            // Tighten static/office text ceiling while keeping >= 34 so NVENC VBV still bounds spikes.
            let tighter_max_qp = max_qp.saturating_sub(4).max(34);
            if tighter_max_qp < max_qp {
                max_qp = tighter_max_qp;
                text_preserve_active = true;
            }
        }
        if self.text_trial && text_preserve_active {
            qlink_proto::exp_flags::record_exp_flag_trigger(
                qlink_proto::exp_flags::ExpFlag::NormalizeContent,
            );
        }

        // Allow 4K displays (base_w >= 3200) or severe weak cellular (< 2.5 Mbps) to reach 50%
        // (clean 1080p for 4K; clamped to >= 720p hard floor for 1080p/1440p). Normal 1080p/2K
        // stays >= 75% to keep text crisp!
        let max_tier = if base_w >= 3200 || bitrate_kbps < 2_500 {
            SCALE_LADDER_PCT.len() - 1
        } else {
            2
        };

        // Startup instant pick: choose the highest tier whose bpp >= bpp_low (bounded by `max_tier`).
        if !self.initialized {
            let mut chosen = max_tier;
            for idx in 0..=max_tier {
                let (tw, th) = Self::dims_for_tier(base_w, base_h, idx);
                if compute_bpp(bitrate_kbps, tw, th, bpp_fps) >= bpp_low {
                    chosen = idx;
                    break;
                }
            }
            self.tier_index = chosen;
            self.initialized = true;
            self.last_switch = Some(now);
            let (w, h) = Self::dims_for_tier(base_w, base_h, chosen);
            return OperatingPoint {
                width: w,
                height: h,
                fps: eff_fps,
                min_qp,
                max_qp,
                tier_index: chosen,
            };
        }

        let (cur_w, cur_h) = Self::dims_for_tier(base_w, base_h, self.tier_index);
        let cur_bpp = compute_bpp(bitrate_kbps, cur_w, cur_h, bpp_fps);
        let in_cooldown = self
            .last_switch
            .is_some_and(|t| now.saturating_duration_since(t) < SWITCH_COOLDOWN);

        if cur_bpp < bpp_low && self.tier_index < max_tier {
            self.above_since = None;
            let since = *self.below_since.get_or_insert(now);
            if !in_cooldown && now.saturating_duration_since(since) >= DOWNSCALE_DWELL {
                // Always step down by 1 tier (never double-jump into instant mosaic!)
                self.tier_index = (self.tier_index + 1).min(max_tier);
                self.below_since = None;
                self.last_switch = Some(now);
            }
        } else if link_clean && self.tier_index > 0 {
            self.below_since = None;
            let (up_w, up_h) = Self::dims_for_tier(base_w, base_h, self.tier_index - 1);
            let next_bpp = compute_bpp(bitrate_kbps, up_w, up_h, bpp_fps);
            if next_bpp >= bpp_high {
                let since = *self.above_since.get_or_insert(now);
                let elapsed = now.saturating_duration_since(since);
                let dwell = if self.slow_upgrade { Duration::from_secs(5) } else { UPSCALE_DWELL };
                if !in_cooldown && elapsed >= dwell {
                    self.tier_index -= 1;
                    self.above_since = None;
                    self.last_switch = Some(now);
                } else if self.slow_upgrade && !in_cooldown && elapsed >= UPSCALE_DWELL {
                    qlink_proto::exp_flags::record_exp_flag_trigger(
                        qlink_proto::exp_flags::ExpFlag::StableUpscale,
                    );
                }
            } else {
                self.above_since = None;
            }
        } else {
            self.below_since = None;
            self.above_since = None;
        }

        let (w, h) = Self::dims_for_tier(base_w, base_h, self.tier_index);
        OperatingPoint {
            width: w,
            height: h,
            fps: eff_fps,
            min_qp,
            max_qp,
            tier_index: self.tier_index,
        }
    }

    /// Directly nudges down one resolution tier in response to Viewer local decode backpressure
    /// (without blaming network congestion or reducing network FEC/bitrate).
    pub fn step_down_for_decoder_pressure(&mut self, now: Instant) -> bool {
        if self.tier_index + 1 < SCALE_LADDER_PCT.len() {
            self.tier_index += 1;
            self.last_switch = Some(now);
            self.above_since = None;
            self.below_since = None;
            true
        } else {
            false
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn high_bitrate_respects_mobile_decode_cap() {
        let op = OperatingPointSelector::new().select(
            3840, 2160, 3840, 2160, 1280, 720, 60_000, 60,
            VideoCodec::H265, QualityIntentMode::Auto, ContentClass::Static, true, Instant::now(),
        );
        assert!(op.width <= 1280 && op.height <= 720);
    }

    #[test]
    fn office_trial_preserves_native_text_then_releases_for_motion() {
        let mut sel = OperatingPointSelector::new();
        sel.text_trial = true;
        let t = Instant::now();
        let mut sample = |ms, intent, class| sel.select(
            1920, 1080, 1920, 1080, 1920, 1080, 3000, 60, VideoCodec::H264,
            intent, class, true, t + Duration::from_millis(ms),
        );
        let op = sample(0, QualityIntentMode::OfficeText, ContentClass::OfficeText);
        assert_eq!((op.width, op.height, op.fps), (1920, 1080, 30));
        assert_eq!(sample(200, QualityIntentMode::OfficeText, ContentClass::Motion).fps, 30);
        assert_eq!(sample(2300, QualityIntentMode::OfficeText, ContentClass::Motion).fps, 60);
        assert_eq!(sample(2400, QualityIntentMode::Gaming, ContentClass::OfficeText).fps, 60);
        sel.reset();
        assert!(!sel.text_limited);
    }

    #[test]
    fn normalized_motion_requires_sustained_changes_and_exits_after_a_pause() {
        for hz in [30, 60, 120] {
            let start = Instant::now();
            let dt = Duration::from_secs_f64(1.0 / hz as f64);
            let mut probe = ContentProbe::new();
            for i in 0..hz {
                let class = probe.observe_video(1.0, 4096, (1920, 1080), dt, VideoCodec::H264, start + dt * i);
                if i < 2 { assert_ne!(class, ContentClass::Motion); }
            }
            assert_eq!(probe.current(), ContentClass::Motion);
            for i in hz..2 * hz {
                let class = probe.observe_video(0.01, 4096, (1920, 1080), dt, VideoCodec::H264, start + dt * i);
                if i == hz + hz / 6 { assert_eq!(class, ContentClass::Motion); }
            }
            assert_eq!(probe.current(), ContentClass::OfficeText);
        }
    }

    #[test]
    fn motion_probe_handles_size_scaling_and_isolated_spikes() {
        let mut a = ContentProbe::new();
        let mut b = ContentProbe::new();
        let t = Instant::now();
        let dt = Duration::from_micros(16667);
        assert_eq!(a.observe_video(0.01, 900_000, (1920,1080), dt, VideoCodec::H264, t), ContentClass::OfficeText);
        for i in 1..24 {
            a.observe_video(0.01, 18_000, (1920,1080), dt, VideoCodec::H264, t + dt * i);
            b.observe_video(0.01, 72_000, (3840,2160), dt, VideoCodec::H264, t + dt * i);
        }
        assert_eq!(a.current(), b.current());
        assert_eq!(b.current(), ContentClass::OfficeText);
    }
    #[test]
    fn respects_viewer_max_width_and_downscales_4k_at_4mbps() {
        let mut sel = OperatingPointSelector::new();
        let t0 = Instant::now();
        // 4K Host + 1440p mobile Viewer @ 4 Mbps H.264 60fps steps down to 75% (1920x1072) without
        // collapsing below 720p readability floor!
        let op_h264 = sel.select(
            3840, 2160, 3840, 2160, 2560, 1440, 4_000, 60,
            VideoCodec::H264, QualityIntentMode::Auto, ContentClass::OfficeText, true, t0,
        );
        assert!(op_h264.width <= 1920, "4Mbps H.264 must step down from 1440p, got {}x{}", op_h264.width, op_h264.height);
        assert!(op_h264.height >= 720, "Auto must never collapse below 720p readability floor, got {}x{}", op_h264.width, op_h264.height);

        // Same 4 Mbps with HEVC supports sharper resolution cleanly
        let mut sel_hevc = OperatingPointSelector::new();
        let op_hevc = sel_hevc.select(
            3840, 2160, 3840, 2160, 2560, 1440, 4_000, 60,
            VideoCodec::H265, QualityIntentMode::Auto, ContentClass::OfficeText, true, t0,
        );
        assert!(op_hevc.width >= op_h264.width, "HEVC should sustain >= H.264 resolution at 4 Mbps");
        assert!(op_hevc.width <= 2560, "must never exceed mobile viewer max_width 2560");
    }

    #[test]
    fn auto_mode_never_collapses_below_720p_readability_floor() {
        let mut sel = OperatingPointSelector::new();
        let t0 = Instant::now();
        let op = sel.select(
            1920, 1080, 3840, 2160, 1920, 1080, 1_200, 60,
            VideoCodec::H264, QualityIntentMode::Auto, ContentClass::OfficeText, false, t0,
        );
        assert!(op.width >= 1280 && op.height >= 720, "must keep >=720p readability floor, got {}x{}", op.width, op.height);
        assert!(op.max_qp <= 46, "max_qp must stay <= 46, got {}", op.max_qp);
    }

    #[test]
    fn hysteresis_prevents_oscillation_across_boundary() {
        let mut sel = OperatingPointSelector::new();
        let t0 = Instant::now();
        let op0 = sel.select(
            1920, 1080, 3840, 2160, 1920, 1080, 10_000, 60,
            VideoCodec::H265, QualityIntentMode::Auto, ContentClass::Motion, true, t0,
        );
        assert_eq!((op0.width, op0.height), (1920, 1080));

        // Brief 1s dip to 1.5 Mbps must NOT trigger premature downscale
        let op1 = sel.select(
            1920, 1080, 3840, 2160, 1920, 1080, 1_500, 60,
            VideoCodec::H265, QualityIntentMode::Auto, ContentClass::Motion, false, t0 + Duration::from_secs(1),
        );
        assert_eq!(op1.tier_index, op0.tier_index);

        // Sustained >5s dip after cooldown triggers downscale cleanly
        let op2 = sel.select(
            1920, 1080, 3840, 2160, 1920, 1080, 1_500, 60,
            VideoCodec::H265, QualityIntentMode::Auto, ContentClass::Motion, false, t0 + Duration::from_secs(6),
        );
        assert!(op2.tier_index > op0.tier_index);
    }

    #[test]
    fn high_presets_differentiate_qp_and_legacy_intents_normalize_to_auto() {
        let (q_smooth, max_smooth) = OperatingPointSelector::qp_bounds_for(VideoCodec::H265, 6_000, QualityIntentMode::Auto);
        let (q_hd, max_hd) = OperatingPointSelector::qp_bounds_for(VideoCodec::H265, 14_000, QualityIntentMode::Auto);
        let (q_uhd, max_uhd) = OperatingPointSelector::qp_bounds_for(VideoCodec::H265, 24_000, QualityIntentMode::Auto);
        let (q_orig, max_orig) = OperatingPointSelector::qp_bounds_for(VideoCodec::H265, 40_000, QualityIntentMode::Auto);
        let (q_4k, max_4k) = OperatingPointSelector::qp_bounds_for(VideoCodec::H265, 60_000, QualityIntentMode::Auto);
        assert!(q_smooth > q_hd && q_hd > q_uhd && q_uhd > q_orig && q_orig > q_4k);
        // Guard against low maxQP (10-33) overriding NVENC maxBitRate/VBV on high motion!
        for max_q in [max_smooth, max_hd, max_uhd, max_orig, max_4k] {
            assert!(
                (38..=46).contains(&max_q),
                "max_qp must stay in [38, 46] so NVENC VBV enforces bitrate cap cleanly, got {max_q}"
            );
        }
        // Legacy intent modes normalize cleanly to Auto with zero hidden FPS/QP clamps.
        assert_eq!(
            OperatingPointSelector::qp_bounds_for(VideoCodec::H265, 24_000, QualityIntentMode::Gaming),
            OperatingPointSelector::qp_bounds_for(VideoCodec::H265, 24_000, QualityIntentMode::Auto)
        );
        assert_eq!(
            OperatingPointSelector::qp_bounds_for(VideoCodec::H265, 24_000, QualityIntentMode::PowerSave),
            OperatingPointSelector::qp_bounds_for(VideoCodec::H265, 24_000, QualityIntentMode::Auto)
        );

        let mut sel = OperatingPointSelector::new();
        let t0 = Instant::now();
        let ps = sel.select(
            2560, 1440, 3840, 2160, 2556, 1179, 20_000, 120,
            VideoCodec::H265, QualityIntentMode::PowerSave, ContentClass::Motion, true, t0,
        );
        assert_eq!(ps.fps, 120, "legacy PowerSave must no longer force a 30fps cap");
    }

    #[test]
    fn content_probe_ignores_non_finite_damage_and_recovers() {
        let mut probe = ContentProbe::new();
        let t0 = Instant::now();

        let c0 = probe.observe(0.20, 4 * 1024, t0);
        assert_eq!(c0, ContentClass::OfficeText);
        assert!(probe.ema_damage.is_finite());

        // 注入 NaN 与 Infinity，确保 ema_damage 不被污染
        let _ = probe.observe(f32::NAN, 4 * 1024, t0 + Duration::from_millis(16));
        assert!(probe.ema_damage.is_finite(), "f32::NAN 不得污染 ema_damage");

        let _ = probe.observe(f32::INFINITY, 4 * 1024, t0 + Duration::from_millis(32));
        assert!(
            probe.ema_damage.is_finite(),
            "f32::INFINITY 不得污染 ema_damage"
        );

        let _ = probe.observe(f32::NEG_INFINITY, 4 * 1024, t0 + Duration::from_millis(48));
        assert!(
            probe.ema_damage.is_finite(),
            "f32::NEG_INFINITY 不得污染 ema_damage"
        );

        // 后续正常帧输入应恢复平滑收敛并正确分类
        let mut cls = ContentClass::OfficeText;
        for i in 1..=8 {
            cls = probe.observe(0.80, 16 * 1024, t0 + Duration::from_millis(48 + i * 16));
        }
        assert!(probe.ema_damage.is_finite());
        assert!(
            probe.ema_damage > 0.35,
            "后续正常帧应恢复平滑收敛，当前 ema_damage={}",
            probe.ema_damage
        );
        assert_eq!(cls, ContentClass::Motion);
    }

    struct EnvVarGuard {
        name: &'static str,
        prev: Option<std::ffi::OsString>,
    }
    impl EnvVarGuard {
        fn set(name: &'static str, val: Option<&str>) -> Self {
            let prev = std::env::var_os(name);
            match val {
                Some(v) => std::env::set_var(name, v),
                None => std::env::remove_var(name),
            }
            Self { name, prev }
        }
    }
    impl Drop for EnvVarGuard {
        fn drop(&mut self) {
            match self.prev.take() {
                Some(v) => std::env::set_var(self.name, v),
                None => std::env::remove_var(self.name),
            }
        }
    }

    fn exercise_normalize_content_workload() -> (OperatingPoint, u64) {
        let before = qlink_proto::exp_flags::exp_flag_trigger_count(
            qlink_proto::exp_flags::ExpFlag::NormalizeContent,
        );
        let mut sel = OperatingPointSelector::new();
        let op = sel.select(
            1920, 1080, 1920, 1080, 1920, 1080, 3_000, 60,
            VideoCodec::H264, QualityIntentMode::Auto, ContentClass::OfficeText, true, Instant::now(),
        );
        let delta = qlink_proto::exp_flags::exp_flag_trigger_count(
            qlink_proto::exp_flags::ExpFlag::NormalizeContent,
        )
        .saturating_sub(before);
        (op, delta)
    }

    fn exercise_stable_upscale_workload() -> (OperatingPoint, OperatingPoint, u64) {
        let before = qlink_proto::exp_flags::exp_flag_trigger_count(
            qlink_proto::exp_flags::ExpFlag::StableUpscale,
        );
        let mut sel = OperatingPointSelector::new();
        let t0 = Instant::now();
        // Start downscaled at low bitrate, then rebound bandwidth clean.
        let low = sel.select(
            1920, 1080, 1920, 1080, 1920, 1080, 1_200, 60,
            VideoCodec::H264, QualityIntentMode::Auto, ContentClass::Motion, false, t0,
        );
        assert!(low.tier_index > 0, "startup must begin below native tier");
        // Seed above_since after cooldown passes, then sample at +3s (between 2s default and 5s slow_upgrade).
        let _ = sel.select(
            1920, 1080, 1920, 1080, 1920, 1080, 12_000, 60,
            VideoCodec::H264, QualityIntentMode::Auto, ContentClass::Motion, true, t0 + Duration::from_secs(3),
        );
        let mid = sel.select(
            1920, 1080, 1920, 1080, 1920, 1080, 12_000, 60,
            VideoCodec::H264, QualityIntentMode::Auto, ContentClass::Motion, true, t0 + Duration::from_secs(6),
        );
        let done = sel.select(
            1920, 1080, 1920, 1080, 1920, 1080, 12_000, 60,
            VideoCodec::H264, QualityIntentMode::Auto, ContentClass::Motion, true, t0 + Duration::from_secs(9),
        );
        let delta = qlink_proto::exp_flags::exp_flag_trigger_count(
            qlink_proto::exp_flags::ExpFlag::StableUpscale,
        )
        .saturating_sub(before);
        (mid, done, delta)
    }

    #[test]
    fn auto_mode_office_text_preserves_resolution_and_tightens_max_qp_while_gaming_and_motion_keep_fps() {
        // P2.1 must work BY DEFAULT even when QLINK_NORMALIZE_CONTENT is unset (or 0).
        let _g = EnvVarGuard::set("QLINK_NORMALIZE_CONTENT", None);
        let (_, default_max_qp) =
            OperatingPointSelector::qp_bounds_for(VideoCodec::H264, 3_000, QualityIntentMode::Auto);
        let mut sel = OperatingPointSelector::new();
        let t0 = Instant::now();
        let mut sample = |ms, intent, class| {
            sel.select(
                1920, 1080, 1920, 1080, 1920, 1080, 3_000, 60,
                VideoCodec::H264, intent, class, true, t0 + Duration::from_millis(ms),
            )
        };

        // P2.1: Auto + OfficeText automatically preserves 1080p at 30fps and tightens text max_qp.
        let op_text = sample(0, QualityIntentMode::Auto, ContentClass::OfficeText);
        assert_eq!((op_text.width, op_text.height, op_text.fps), (1920, 1080, 30));
        assert!(
            op_text.max_qp < default_max_qp && op_text.max_qp >= 34,
            "Auto+OfficeText must tighten max_qp below {default_max_qp} while keeping >=34, got {}",
            op_text.max_qp
        );

        // Sustained Motion (video/gameplay) releases 30fps cap and restores full motion QP ceiling.
        assert_eq!(sample(200, QualityIntentMode::Auto, ContentClass::Motion).fps, 30);
        let op_motion = sample(2_400, QualityIntentMode::Auto, ContentClass::Motion);
        assert_eq!(op_motion.fps, 60);
        assert_eq!(op_motion.max_qp, default_max_qp);

        // Explicit Gaming intent prioritizes framerate even when screen shows text.
        let mut gaming_sel = OperatingPointSelector::new();
        let op_gaming = gaming_sel.select(
            1920, 1080, 1920, 1080, 1920, 1080, 3_000, 60,
            VideoCodec::H264, QualityIntentMode::Gaming, ContentClass::OfficeText, true, t0,
        );
        assert_eq!(op_gaming.fps, 60);
        assert_eq!(op_gaming.max_qp, default_max_qp);
    }

    #[test]
    fn normalize_content_flag_triggers_only_when_enabled() {
        let (_, default_max_qp) =
            OperatingPointSelector::qp_bounds_for(VideoCodec::H264, 3_000, QualityIntentMode::Auto);
        let (op_off, delta_off) = {
            let _g = EnvVarGuard::set("QLINK_NORMALIZE_CONTENT", Some("0"));
            exercise_normalize_content_workload()
        };
        assert_eq!(delta_off, 0, "QLINK_NORMALIZE_CONTENT=0 must not trigger");
        // P2.1 Auto+OfficeText behavior is active by default even with QLINK_NORMALIZE_CONTENT=0.
        assert_eq!((op_off.width, op_off.height, op_off.fps), (1920, 1080, 30));
        assert!(op_off.max_qp < default_max_qp && op_off.max_qp >= 34);

        let (op_on, delta_on) = {
            let _g = EnvVarGuard::set("QLINK_NORMALIZE_CONTENT", Some("1"));
            exercise_normalize_content_workload()
        };
        assert!(delta_on > 0, "QLINK_NORMALIZE_CONTENT=1 must trigger on Auto+OfficeText");
        assert_eq!((op_on.width, op_on.height, op_on.fps), (1920, 1080, 30));
        assert_eq!(op_on.max_qp, op_off.max_qp);
    }

    #[test]
    fn normalize_content_env_activation_probe() {
        let enabled = std::env::var("QLINK_NORMALIZE_CONTENT").is_ok_and(|v| v == "1");
        let (_op, delta) = exercise_normalize_content_workload();
        println!("EXP_FLAG_TRIGGER:QLINK_NORMALIZE_CONTENT={delta}");
        if enabled {
            assert!(delta > 0, "QLINK_NORMALIZE_CONTENT=1 probe must trigger");
        } else {
            assert_eq!(delta, 0, "QLINK_NORMALIZE_CONTENT=0 probe must not trigger");
        }
    }

    #[test]
    fn stable_upscale_flag_triggers_only_when_enabled() {
        let (mid_off, _done_off, delta_off) = {
            let _g = EnvVarGuard::set("QLINK_STABLE_UPSCALE", Some("0"));
            exercise_stable_upscale_workload()
        };
        assert_eq!(delta_off, 0, "QLINK_STABLE_UPSCALE=0 must not trigger");

        let (mid_on, done_on, delta_on) = {
            let _g = EnvVarGuard::set("QLINK_STABLE_UPSCALE", Some("1"));
            exercise_stable_upscale_workload()
        };
        assert!(delta_on > 0, "QLINK_STABLE_UPSCALE=1 must trigger when holding back early upscale");
        assert!(mid_on.tier_index > mid_off.tier_index, "slow_upgrade must defer upscale at 3s");
        assert!(done_on.tier_index < mid_on.tier_index, "slow_upgrade must still upscale past 5s");
    }

    #[test]
    fn stable_upscale_env_activation_probe() {
        let enabled = std::env::var("QLINK_STABLE_UPSCALE").is_ok_and(|v| v == "1");
        let (_mid, _done, delta) = exercise_stable_upscale_workload();
        println!("EXP_FLAG_TRIGGER:QLINK_STABLE_UPSCALE={delta}");
        if enabled {
            assert!(delta > 0, "QLINK_STABLE_UPSCALE=1 probe must trigger");
        } else {
            assert_eq!(delta, 0, "QLINK_STABLE_UPSCALE=0 probe must not trigger");
        }
    }
}

#[test]
fn non_widescreen_content_retains_aspect_with_widescreen_cap() {
    for (w, h) in [(1080, 1920), (3440, 1440), (1440, 1080)] {
        let (x, y) = effective_max_dimensions(w, h, 1920, 1080, 0, 0);
        for tier in 0..SCALE_LADDER_PCT.len() {
            let (a, b) = OperatingPointSelector::dims_for_tier(x, y, tier);
            assert!(a <= x && b <= y);
            assert!((a as f64 * h as f64 / (b as f64 * w as f64) - 1.0).abs() < 0.03);
        }
    }
}
