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
        let dmg = damage_ratio.clamp(0.0, 1.0);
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

/// Aligns dimensions to multiples of 16 (fallback even for very small sizes) required by HW encoders.
#[inline]
pub fn align16_bounded(w: u32, h: u32, max_w: u32, max_h: u32) -> (u32, u32) {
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

const SCALE_LADDER_PCT: [u32; 6] = [100, 85, 75, 67, 50, 38];
const DOWNSCALE_DWELL: Duration = Duration::from_secs(3);
const UPSCALE_DWELL: Duration = Duration::from_secs(3);
const SWITCH_COOLDOWN: Duration = Duration::from_millis(2500);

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

    fn bpp_bounds(codec: VideoCodec, intent: QualityIntentMode, content: ContentClass) -> (f32, f32) {
        let (base_low, base_high) = match codec {
            VideoCodec::H265 => (0.022, 0.040),
            VideoCodec::Av1 => (0.016, 0.032),
            _ => (0.038, 0.072), // H.264
        };
        let scale = match (intent, content) {
            (QualityIntentMode::OfficeText, _) => 1.15,
            (QualityIntentMode::Gaming, _) => 0.85,
            (QualityIntentMode::PowerSave, _) => 1.0,
            (QualityIntentMode::Auto, ContentClass::OfficeText) => 1.08,
            (QualityIntentMode::Auto, ContentClass::Motion) => 0.90,
            (QualityIntentMode::Auto, ContentClass::Static) => 1.0,
        };
        (base_low * scale, base_high * scale)
    }

    pub fn qp_bounds_for(codec: VideoCodec, bitrate_kbps: u32, intent: QualityIntentMode) -> (u32, u32) {
        let low_br = bitrate_kbps < 4_500;
        match intent {
            QualityIntentMode::OfficeText => (8, if low_br { 30 } else { 24 }),
            QualityIntentMode::Gaming => (14, if low_br { 38 } else { 34 }),
            QualityIntentMode::PowerSave => (18, 38),
            QualityIntentMode::Auto => {
                // Strongly differentiate HD (12M), UHD (22M), Original (35M), and 4K Ultra (55M+)
                // minQP floors for crisp dark scenes & text, while keeping maxQP ceilings generous
                // enough (28..38) that fast 3D games / 4K video pans never emit 400KB+ VBV explosions!
                let is_hevc_or_av1 = matches!(codec, VideoCodec::H265 | VideoCodec::Av1);
                if bitrate_kbps >= 45_000 {
                    (4, 28)
                } else if bitrate_kbps >= 30_000 {
                    (6, 31)
                } else if bitrate_kbps >= 18_000 {
                    (9, 34)
                } else if bitrate_kbps >= 8_000 {
                    (if is_hevc_or_av1 { 12 } else { 13 }, 38)
                } else {
                    (16, if low_br { 42 } else { 38 })
                }
            }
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
        let sw = ((u64::from(base_w) * u64::from(pct)) / 100).max(640) as u32;
        let sh = ((u64::from(base_h) * u64::from(pct)) / 100).max(360) as u32;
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
        // OfficeText at >=8 Mbps preserves native 4K pixels; Auto at >=8 Mbps unlocks native 2K (2560x1440)
        // so phone screen height (1179px) never triggers blurry 0.81x Host-side downscaling!
        let (eff_pmw, eff_pmh) = if intent == QualityIntentMode::OfficeText && bitrate_kbps >= 8_000 {
            (peer_max_w.max(3840), peer_max_h.max(2160))
        } else if intent != QualityIntentMode::PowerSave && bitrate_kbps >= 8_000 {
            (peer_max_w.max(2560), peer_max_h.max(1440))
        } else {
            (peer_max_w, peer_max_h)
        };
        let (mut base_w, mut base_h) =
            effective_max_dimensions(src_w, src_h, cfg_max_w, cfg_max_h, eff_pmw, eff_pmh);
        let mut eff_fps = if fps_ceiling >= qlink_proto::quality::UNLIMITED_FPS {
            240
        } else {
            fps_ceiling.clamp(15, 240)
        };
        match intent {
            QualityIntentMode::PowerSave => {
                (base_w, base_h) = effective_max_dimensions(base_w, base_h, 1920, 1080, 0, 0);
                eff_fps = eff_fps.min(30);
            }
            QualityIntentMode::OfficeText => {
                // Honor explicit user FPS selection (e.g. 90/144fps) instead of silently clamping to 60.
            }
            QualityIntentMode::Auto if content == ContentClass::Static && bitrate_kbps < 15_000 => {
                eff_fps = eff_fps.min(30);
            }
            _ => {}
        }

        let (bpp_low, bpp_high) = Self::bpp_bounds(codec, intent, content);
        let (mut min_qp, max_qp) = Self::qp_bounds(codec, bitrate_kbps, intent);
        if intent == QualityIntentMode::Auto && content == ContentClass::Static {
            min_qp = min_qp.min(10);
        }

        // Startup instant pick: immediately choose the highest tier whose bpp >= bpp_low so
        // 4K@4Mbps starts sharp on frame 1 instead of blurry for 3 seconds.
        if !self.initialized {
            let mut chosen = SCALE_LADDER_PCT.len() - 1;
            for idx in 0..SCALE_LADDER_PCT.len() {
                let (tw, th) = Self::dims_for_tier(base_w, base_h, idx);
                if compute_bpp(bitrate_kbps, tw, th, eff_fps) >= bpp_low {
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
        let cur_bpp = compute_bpp(bitrate_kbps, cur_w, cur_h, eff_fps);
        let in_cooldown = self
            .last_switch
            .is_some_and(|t| now.saturating_duration_since(t) < SWITCH_COOLDOWN);

        if cur_bpp < bpp_low && self.tier_index + 1 < SCALE_LADDER_PCT.len() {
            self.above_since = None;
            let since = *self.below_since.get_or_insert(now);
            if !in_cooldown && now.saturating_duration_since(since) >= DOWNSCALE_DWELL {
                let step = if cur_bpp < bpp_low * 0.5 { 2 } else { 1 };
                self.tier_index = (self.tier_index + step).min(SCALE_LADDER_PCT.len() - 1);
                self.below_since = None;
                self.last_switch = Some(now);
            }
        } else if link_clean && self.tier_index > 0 {
            self.below_since = None;
            let (up_w, up_h) = Self::dims_for_tier(base_w, base_h, self.tier_index - 1);
            let next_bpp = compute_bpp(bitrate_kbps, up_w, up_h, eff_fps);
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
        // 4K Host + 1440p mobile Viewer @ 4 Mbps H.264 60fps must NEVER encode 4K or 1440p!
        let op_h264 = sel.select(
            3840, 2160, 3840, 2160, 2560, 1440, 4_000, 60,
            VideoCodec::H264, QualityIntentMode::Auto, ContentClass::OfficeText, true, t0,
        );
        assert!(op_h264.width <= 1600, "4Mbps H.264 must downscale below 1080p, got {}x{}", op_h264.width, op_h264.height);
        assert!(compute_bpp(4_000, op_h264.width, op_h264.height, op_h264.fps) >= 0.045);

        // Same 4 Mbps with HEVC supports sharper resolution (1080p/900p) cleanly
        let mut sel_hevc = OperatingPointSelector::new();
        let op_hevc = sel_hevc.select(
            3840, 2160, 3840, 2160, 2560, 1440, 4_000, 60,
            VideoCodec::H265, QualityIntentMode::Auto, ContentClass::OfficeText, true, t0,
        );
        assert!(op_hevc.width >= op_h264.width, "HEVC should sustain >= H.264 resolution at 4 Mbps");
        assert!(op_hevc.width <= 2560, "must never exceed mobile viewer max_width 2560");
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

        // Sustained >4s dip after cooldown triggers downscale cleanly
        let op2 = sel.select(
            1920, 1080, 3840, 2160, 1920, 1080, 1_500, 60,
            VideoCodec::H265, QualityIntentMode::Auto, ContentClass::OfficeText, false, t0 + Duration::from_secs(5),
        );
        assert!(op2.tier_index > op0.tier_index);
    }

    #[test]
    fn intents_and_high_presets_differentiate_qp_fps_and_native_pixels() {
        let (q_smooth, _) = OperatingPointSelector::qp_bounds_for(VideoCodec::H265, 5_000, QualityIntentMode::Auto);
        let (q_hd, _) = OperatingPointSelector::qp_bounds_for(VideoCodec::H265, 12_000, QualityIntentMode::Auto);
        let (q_uhd, _) = OperatingPointSelector::qp_bounds_for(VideoCodec::H265, 22_000, QualityIntentMode::Auto);
        let (q_orig, _) = OperatingPointSelector::qp_bounds_for(VideoCodec::H265, 35_000, QualityIntentMode::Auto);
        assert!(q_smooth > q_hd && q_hd > q_uhd && q_uhd > q_orig);

        let mut sel = OperatingPointSelector::new();
        let t0 = Instant::now();
        let ps = sel.select(
            2560, 1440, 3840, 2160, 2556, 1179, 12_000, 60,
            VideoCodec::H265, QualityIntentMode::PowerSave, ContentClass::Motion, true, t0,
        );
        assert_eq!(ps.fps, 30);

        let mut sel_office = OperatingPointSelector::new();
        let off = sel_office.select(
            2560, 1440, 3840, 2160, 2556, 1179, 20_000, 120,
            VideoCodec::H265, QualityIntentMode::OfficeText, ContentClass::OfficeText, true, t0,
        );
        assert_eq!((off.width, off.height), (2560, 1440));
        assert_eq!(off.fps, 120);
        assert_eq!(off.min_qp, 8);
    }
}
