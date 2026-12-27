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
        }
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
    if (aspect - (16.0 / 9.0)).abs() > 0.04 {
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
            tier_index: 0,
            initialized: false,
            below_since: None,
            above_since: None,
            last_switch: None,
        }
    }

    pub fn reset(&mut self) {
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
        // Hard readability floor: never shrink below 1280x720 when the source display is >= 720p!
        let min_w = base_w.min(1280);
        let min_h = base_h.min(720);
        let sw = ((u64::from(base_w) * u64::from(pct)) / 100).max(u64::from(min_w)) as u32;
        let sh = ((u64::from(base_h) * u64::from(pct)) / 100).max(u64::from(min_h)) as u32;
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
        // At >=4 Mbps, lift phone screen caps (when peer_max > 0) to native 2K (2560x1440)
        // without imposing a 2K cap when peer_max == 0 (unbounded desktop).
        let (eff_pmw, eff_pmh) = if peer_max_w > 0 && peer_max_h > 0 && bitrate_kbps >= 4_000 {
            (peer_max_w.max(2560), peer_max_h.max(1440))
        } else {
            (peer_max_w, peer_max_h)
        };
        let (base_w, base_h) =
            effective_max_dimensions(src_w, src_h, cfg_max_w, cfg_max_h, eff_pmw, eff_pmh);
        let eff_fps = if fps_ceiling >= qlink_proto::quality::UNLIMITED_FPS {
            240
        } else {
            fps_ceiling.clamp(15, 240)
        };
        // Evaluate resolution bpp against <=120 FPS so selecting 144/240/Unlimited on mostly-static
        // desktop streams never forces an instant startup downscale to 75%/50%.
        let bpp_fps = eff_fps.min(120);

        let (bpp_low, bpp_high) = Self::bpp_bounds(codec, intent, content);
        let (mut min_qp, max_qp) = Self::qp_bounds(codec, bitrate_kbps, intent);
        if content == ContentClass::Static {
            // Keep static keepalive frames lightweight (prevents QP 1-4 burning 11-15.6 Mbps on idle desktop/lockscreen)
            min_qp = min_qp.max(16);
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
                if !in_cooldown && now.saturating_duration_since(since) >= UPSCALE_DWELL {
                    self.tier_index -= 1;
                    self.above_since = None;
                    self.last_switch = Some(now);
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
            VideoCodec::H265, QualityIntentMode::Auto, ContentClass::OfficeText, true, t0,
        );
        assert_eq!((op0.width, op0.height), (1920, 1080));

        // Brief 1s dip to 1.5 Mbps must NOT trigger premature downscale
        let op1 = sel.select(
            1920, 1080, 3840, 2160, 1920, 1080, 1_500, 60,
            VideoCodec::H265, QualityIntentMode::Auto, ContentClass::OfficeText, false, t0 + Duration::from_secs(1),
        );
        assert_eq!(op1.tier_index, op0.tier_index);

        // Sustained >5s dip after cooldown triggers downscale cleanly
        let op2 = sel.select(
            1920, 1080, 3840, 2160, 1920, 1080, 1_500, 60,
            VideoCodec::H265, QualityIntentMode::Auto, ContentClass::OfficeText, false, t0 + Duration::from_secs(6),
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
}
