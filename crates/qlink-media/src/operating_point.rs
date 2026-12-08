//! bpp-anchored Operating Point Selector + zero-overhead Content Probe (M2).
//!
//! Inverts the legacy "fixed pixels chasing bitrate" control axis into:
//! `bpp = (bitrate_kbps * 1000) / (W * H * fps)` anchored to codec efficiency (`H.264 / HEVC / AV1`),
//! viewer physical capability (`max_width x max_height`), content class (`Static / OfficeText / Motion`),
//! and user quality intent (`Auto / OfficeText / Gaming / PowerSave`).

pub use crate::tuning::DegradeOrder;
use crate::tuning::TuningProfile;
use qlink_proto::control::{QualityIntentMode, VideoCodec};
use std::time::{Duration, Instant};

/// Stage 3 feature switch: content-aware encoding policy (OfficeText sharpness/QP/scale-floor vs
/// Motion fluidity + explicit weak-net degradation policy; default `true`, set
/// `QLINK_CONTENT_ADAPTIVE_ENC=0` for instant rollback).
pub fn content_adaptive_enc_enabled() -> bool {
    !matches!(
        std::env::var("QLINK_CONTENT_ADAPTIVE_ENC").as_deref(),
        Ok("0") | Ok("false") | Ok("FALSE")
    )
}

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
        self.observe_with_motion(damage_ratio, 0.0, frame_bytes, now)
    }

    /// Scroll/MoveRect-aware classifier: full-screen IDE/browser scrolling emits large DXGI MoveRects
    /// (`move_ratio >= 0.20`) and must remain `OfficeText` (sharp pixels) rather than downscaling as `Motion`.
    pub fn observe_with_motion(
        &mut self,
        damage_ratio: f32,
        move_ratio: f32,
        frame_bytes: usize,
        now: Instant,
    ) -> ContentClass {
        let dmg = damage_ratio.clamp(0.0, 1.0);
        let mv = move_ratio.clamp(0.0, 1.0);
        if dmg > 0.0005 || mv > 0.001 {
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
        } else if mv >= 0.20 && self.ema_frame_kb < 95.0 {
            ContentClass::OfficeText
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
const FPS_DEGRADE_LADDER: [u32; 4] = [60, 45, 30, 20];
const DOWNSCALE_DWELL: Duration = Duration::from_millis(2500);
const UPSCALE_DWELL: Duration = Duration::from_secs(5);
const SWITCH_COOLDOWN: Duration = Duration::from_secs(3);
const ANTI_OSC_DOWNSCALE_DWELL: Duration = Duration::from_millis(3000);
const ANTI_OSC_UPSCALE_DWELL: Duration = Duration::from_secs(8);
const ANTI_OSC_SWITCH_COOLDOWN: Duration = Duration::from_secs(4);

#[derive(Clone, Debug)]
pub struct OperatingPointSelector {
    tier_index: usize,
    fps_tier_index: usize,
    initialized: bool,
    below_since: Option<Instant>,
    above_since: Option<Instant>,
    last_switch: Option<Instant>,
    fps_below_since: Option<Instant>,
    fps_above_since: Option<Instant>,
    last_fps_switch: Option<Instant>,
    anti_osc: bool,
    weaknet_adapt: bool,
    degrade_order: DegradeOrder,
    down_dwell: Duration,
    up_dwell: Duration,
    switch_cooldown: Duration,
    bitrate_ewma_kbps: f32,
    recent_input_wake: bool,
}

impl Default for OperatingPointSelector {
    fn default() -> Self {
        Self::new()
    }
}

impl OperatingPointSelector {
    pub fn new() -> Self {
        let tuning = TuningProfile::load_from_env();
        Self {
            tier_index: 0,
            fps_tier_index: 0,
            initialized: false,
            below_since: None,
            above_since: None,
            last_switch: None,
            fps_below_since: None,
            fps_above_since: None,
            last_fps_switch: None,
            anti_osc: crate::sqc::anti_osc_enabled(),
            weaknet_adapt: crate::sqc::weaknet_adapt_enabled(),
            degrade_order: tuning.degrade_order,
            down_dwell: Duration::from_millis(tuning.degrade_down_dwell_ms),
            up_dwell: Duration::from_millis(tuning.degrade_up_dwell_ms),
            switch_cooldown: Duration::from_millis(tuning.degrade_cooldown_ms),
            bitrate_ewma_kbps: 0.0,
            recent_input_wake: false,
        }
    }

    pub fn with_degrade_order(mut self, order: DegradeOrder) -> Self {
        self.degrade_order = order;
        self
    }

    pub fn set_degrade_order(&mut self, order: DegradeOrder) {
        self.degrade_order = order;
    }

    pub fn degrade_order(&self) -> DegradeOrder {
        self.degrade_order
    }

    pub fn set_recent_input_wake(&mut self, active: bool) {
        self.recent_input_wake = active;
    }

    pub fn last_switch_at(&self) -> Option<Instant> {
        self.last_switch
    }

    pub fn reset(&mut self) {
        self.initialized = false;
        self.tier_index = 0;
        self.fps_tier_index = 0;
        self.below_since = None;
        self.above_since = None;
        self.last_switch = None;
        self.fps_below_since = None;
        self.fps_above_since = None;
        self.last_fps_switch = None;
        self.bitrate_ewma_kbps = 0.0;
    }

    fn fps_for_tier(fps_ceiling: u32, fps_tier_index: usize) -> u32 {
        if fps_tier_index == 0 {
            return fps_ceiling;
        }
        let step = FPS_DEGRADE_LADDER[fps_tier_index.min(FPS_DEGRADE_LADDER.len() - 1)];
        fps_ceiling.min(step)
    }

    fn bpp_bounds(codec: VideoCodec, intent: QualityIntentMode, content: ContentClass) -> (f32, f32) {
        let (base_low, base_high) = match codec {
            VideoCodec::H265 => (0.024, 0.044),
            VideoCodec::Av1 => (0.019, 0.036),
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

    /// Content-aware QP bounds (`Stage 3`):
    /// - `OfficeText` / `Static` tighten `max_qp` to prevent text over-quantization even under mid/low bitrates.
    /// - `Motion` preserves wider QP ceiling for smooth video/scrolling without VBV stalls.
    pub fn qp_bounds_for_content(
        codec: VideoCodec,
        bitrate_kbps: u32,
        intent: QualityIntentMode,
        content: ContentClass,
    ) -> (u32, u32) {
        let (base_min, base_max) = Self::qp_bounds_for(codec, bitrate_kbps, intent);
        if !content_adaptive_enc_enabled() {
            return (base_min, base_max);
        }
        match (intent, content) {
            (QualityIntentMode::Auto, ContentClass::Static) => (
                base_min.min(10),
                if bitrate_kbps < 4_500 {
                    base_max.min(28)
                } else {
                    base_max.min(24)
                },
            ),
            (QualityIntentMode::Auto, ContentClass::OfficeText) => (
                base_min.min(12),
                if bitrate_kbps < 4_500 {
                    base_max.min(30)
                } else {
                    base_max.min(26)
                },
            ),
            (QualityIntentMode::OfficeText, _) => (
                base_min.min(8),
                if bitrate_kbps < 4_500 {
                    base_max.min(28)
                } else {
                    base_max.min(24)
                },
            ),
            _ => (base_min, base_max),
        }
    }

    pub fn qp_bounds_for(codec: VideoCodec, bitrate_kbps: u32, intent: QualityIntentMode) -> (u32, u32) {
        let low_br = bitrate_kbps < 4_500;
        match intent {
            QualityIntentMode::OfficeText => (8, if low_br { 30 } else { 24 }),
            QualityIntentMode::Gaming => (14, if low_br { 38 } else { 34 }),
            QualityIntentMode::PowerSave => (18, 38),
            QualityIntentMode::Auto => {
                // Unlock sharper QP floor at UHD (>=18M) and Original (>=28M) so higher presets
                // actually emit finer detail instead of plateauing at QP=14 (~2.2 Mbps).
                let is_hevc_or_av1 = matches!(codec, VideoCodec::H265 | VideoCodec::Av1);
                if bitrate_kbps >= 28_000 {
                    (8, 28)
                } else if bitrate_kbps >= 18_000 {
                    (10, 30)
                } else if bitrate_kbps >= 8_000 {
                    (if is_hevc_or_av1 { 12 } else { 14 }, 34)
                } else {
                    (16, if low_br { 40 } else { 36 })
                }
            }
        }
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
        let mut eff_fps = fps_ceiling.clamp(15, 144);
        match intent {
            QualityIntentMode::PowerSave => {
                (base_w, base_h) = effective_max_dimensions(base_w, base_h, 1920, 1080, 0, 0);
                eff_fps = eff_fps.min(30);
            }
            QualityIntentMode::OfficeText
                if bitrate_kbps < 2_500 && eff_fps > 30 && content_adaptive_enc_enabled() =>
            {
                eff_fps = 30;
            }
            QualityIntentMode::OfficeText => {
                // Honor explicit user FPS selection (e.g. 90/144fps) instead of silently clamping to 60.
            }
            QualityIntentMode::Auto
                if content == ContentClass::Static
                    && bitrate_kbps < 15_000
                    && !self.recent_input_wake =>
            {
                eff_fps = eff_fps.min(30);
            }
            // Content-adaptive weak-net tradeoff: under constrained weak-net bitrate (< 3.0 Mbps),
            // OfficeText trades FPS down first (30fps, then 20fps under <1.2 Mbps extreme weak net)
            // to preserve crisp readable pixels instead of blurring text; Motion keeps FPS.
            QualityIntentMode::Auto
                if content == ContentClass::OfficeText && bitrate_kbps < 1_200 && eff_fps > 20 && content_adaptive_enc_enabled() =>
            {
                eff_fps = 20;
            }
            QualityIntentMode::Auto
                if content == ContentClass::OfficeText && bitrate_kbps < 3_000 && eff_fps > 30 =>
            {
                eff_fps = 30;
            }
            _ => {}
        }

        let (bpp_low, bpp_high) = Self::bpp_bounds(codec, intent, content);
        let (mut min_qp, max_qp) = Self::qp_bounds_for_content(codec, bitrate_kbps, intent, content);
        if intent == QualityIntentMode::Auto && content == ContentClass::Static {
            min_qp = min_qp.min(10);
        }

        // Stage 3 Anti-Blur Guard: OfficeText must NEVER trade text readability for extreme blur
        // (tier 5 = 38%). On <=1080p displays with >=1.2 Mbps, cap scale floor at 75% (tier 2 = 1440x800);
        // on 2K/4K displays, never drop below 1280x720 (tier 4 max, never tier 5).
        let is_text_priority = content_adaptive_enc_enabled()
            && (intent == QualityIntentMode::OfficeText
                || (intent == QualityIntentMode::Auto
                    && matches!(content, ContentClass::OfficeText | ContentClass::Static)));
        let max_allowed_tier = if is_text_priority {
            if base_w <= 1920 && bitrate_kbps >= 1_200 {
                2 // >= 75% on 1080p
            } else if base_w <= 1920 {
                3 // >= 67% even in extreme <1.2Mbps weak net (never 50%/38%!)
            } else {
                4 // >= 50% on 2K/4K (>=1280x720, never 38%!)
            }
        } else {
            SCALE_LADDER_PCT.len() - 1
        };

        // Stage 4 S4.2: Resolve effective degradation order.
        // Default: `BitrateResolutionFps` (Bitrate -> Resolution -> FPS); Stage 3's OfficeText
        // anti-blur guard (`max_allowed_tier`) and `<3Mbps -> 30fps` tradeoff above remain intact.
        let effective_order = if self.weaknet_adapt {
            self.degrade_order
        } else {
            DegradeOrder::BitrateResolutionFps
        };

        // Stage 4 S4.2 BitrateOnly mode: keep native dimensions & fps_ceiling, only adapt bitrate/QP.
        if self.weaknet_adapt && effective_order == DegradeOrder::BitrateOnly {
            self.tier_index = 0;
            self.fps_tier_index = 0;
            self.initialized = true;
            return OperatingPoint {
                width: base_w,
                height: base_h,
                fps: eff_fps,
                min_qp,
                max_qp,
                tier_index: 0,
            };
        }

        // Startup instant pick: immediately choose the highest tier whose bpp >= bpp_low so
        // 4K@4Mbps starts sharp on frame 1 instead of blurry for 3 seconds.
        if !self.initialized {
            let mut chosen = max_allowed_tier;
            for idx in 0..=max_allowed_tier {
                let (tw, th) = Self::dims_for_tier(base_w, base_h, idx);
                if compute_bpp(bitrate_kbps, tw, th, eff_fps) >= bpp_low {
                    chosen = idx;
                    break;
                }
            }
            self.tier_index = chosen;
            self.fps_tier_index = 0;
            self.initialized = true;
            self.last_switch = Some(now);
            self.last_fps_switch = Some(now);
            self.bitrate_ewma_kbps = bitrate_kbps as f32;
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

        // Stage 2 S2.5 / Stage 4 S4.2: smooth transient bitrate jitter while letting genuine
        // congestion drops (>30% plunge) propagate immediately into fast-down dwell.
        let eff_br_kbps = if self.anti_osc {
            let br_f = bitrate_kbps as f32;
            if self.bitrate_ewma_kbps <= 0.0 || br_f < self.bitrate_ewma_kbps * 0.70 {
                self.bitrate_ewma_kbps = br_f;
            } else {
                self.bitrate_ewma_kbps = self.bitrate_ewma_kbps * 0.70 + br_f * 0.30;
            }
            self.bitrate_ewma_kbps.round().max(500.0) as u32
        } else {
            bitrate_kbps
        };
        let (down_dwell, up_dwell, cooldown) = if self.weaknet_adapt {
            (self.down_dwell, self.up_dwell, self.switch_cooldown)
        } else if self.anti_osc {
            (
                ANTI_OSC_DOWNSCALE_DWELL,
                ANTI_OSC_UPSCALE_DWELL,
                ANTI_OSC_SWITCH_COOLDOWN,
            )
        } else {
            (DOWNSCALE_DWELL, UPSCALE_DWELL, SWITCH_COOLDOWN)
        };
        let up_cooldown = if self.weaknet_adapt {
            Duration::from_secs(6).max(cooldown)
        } else {
            cooldown
        };

        let mut active_fps = if self.weaknet_adapt {
            Self::fps_for_tier(eff_fps, self.fps_tier_index)
        } else {
            eff_fps
        };

        let (cur_w, cur_h) = Self::dims_for_tier(base_w, base_h, self.tier_index);
        let cur_bpp = compute_bpp(eff_br_kbps, cur_w, cur_h, active_fps);
        let in_down_cooldown = self
            .last_switch
            .is_some_and(|t| now.saturating_duration_since(t) < cooldown);
        let in_up_cooldown = self
            .last_switch
            .is_some_and(|t| now.saturating_duration_since(t) < up_cooldown);
        let in_fps_down_cd = self
            .last_fps_switch
            .is_some_and(|t| now.saturating_duration_since(t) < cooldown);
        let in_fps_up_cd = self
            .last_fps_switch
            .is_some_and(|t| now.saturating_duration_since(t) < up_cooldown);
        let max_fps_tier = FPS_DEGRADE_LADDER.len() - 1;
        let severe_bpp = cur_bpp < bpp_low * 0.5;
        let eff_down_dwell = if self.weaknet_adapt && severe_bpp {
            down_dwell.min(Duration::from_millis(800))
        } else {
            down_dwell
        };

        if self.weaknet_adapt && effective_order == DegradeOrder::BitrateFpsResolution {
            // Order: Bitrate -> FPS -> Resolution (upgrade in reverse: Resolution -> FPS).
            if cur_bpp < bpp_low {
                self.above_since = None;
                self.fps_above_since = None;
                if self.fps_tier_index < max_fps_tier && active_fps > 20 {
                    let since = *self.fps_below_since.get_or_insert(now);
                    if !in_fps_down_cd && now.saturating_duration_since(since) >= eff_down_dwell {
                        self.fps_tier_index = (self.fps_tier_index + 1).min(max_fps_tier);
                        self.fps_below_since = None;
                        self.last_fps_switch = Some(now);
                    }
                } else if self.tier_index < max_allowed_tier {
                    let since = *self.below_since.get_or_insert(now);
                    if !in_down_cooldown && now.saturating_duration_since(since) >= eff_down_dwell {
                        let step = if severe_bpp { 2 } else { 1 };
                        self.tier_index = (self.tier_index + step).min(max_allowed_tier);
                        self.below_since = None;
                        self.last_switch = Some(now);
                    }
                }
            } else if self.tier_index > max_allowed_tier && link_clean {
                self.tier_index = max_allowed_tier;
                self.last_switch = Some(now);
            } else if link_clean && self.tier_index > 0 {
                self.below_since = None;
                self.fps_below_since = None;
                let (up_w, up_h) = Self::dims_for_tier(base_w, base_h, self.tier_index - 1);
                let next_bpp = compute_bpp(eff_br_kbps, up_w, up_h, active_fps);
                if next_bpp >= bpp_high {
                    let since = *self.above_since.get_or_insert(now);
                    if !in_up_cooldown && now.saturating_duration_since(since) >= up_dwell {
                        self.tier_index -= 1;
                        self.above_since = None;
                        self.last_switch = Some(now);
                    }
                } else {
                    self.above_since = None;
                }
            } else if link_clean && self.fps_tier_index > 0 {
                self.fps_below_since = None;
                let next_fps = Self::fps_for_tier(eff_fps, self.fps_tier_index - 1);
                let next_bpp = compute_bpp(eff_br_kbps, cur_w, cur_h, next_fps);
                if next_bpp >= bpp_high {
                    let since = *self.fps_above_since.get_or_insert(now);
                    if !in_fps_up_cd && now.saturating_duration_since(since) >= up_dwell {
                        self.fps_tier_index -= 1;
                        self.fps_above_since = None;
                        self.last_fps_switch = Some(now);
                    }
                } else {
                    self.fps_above_since = None;
                }
            } else {
                self.below_since = None;
                self.above_since = None;
                self.fps_below_since = None;
                self.fps_above_since = None;
            }
        } else {
            // Order: Bitrate -> Resolution -> FPS (upgrade in reverse: FPS -> Resolution).
            if cur_bpp < bpp_low {
                self.above_since = None;
                self.fps_above_since = None;
                if self.tier_index < max_allowed_tier {
                    let since = *self.below_since.get_or_insert(now);
                    if !in_down_cooldown && now.saturating_duration_since(since) >= eff_down_dwell {
                        let step = if severe_bpp { 2 } else { 1 };
                        self.tier_index = (self.tier_index + step).min(max_allowed_tier);
                        self.below_since = None;
                        self.last_switch = Some(now);
                    }
                } else if self.weaknet_adapt && self.fps_tier_index < max_fps_tier && active_fps > 20 {
                    // Resolution already at floor -> degrade FPS next!
                    let since = *self.fps_below_since.get_or_insert(now);
                    if !in_fps_down_cd && now.saturating_duration_since(since) >= eff_down_dwell {
                        self.fps_tier_index = (self.fps_tier_index + 1).min(max_fps_tier);
                        self.fps_below_since = None;
                        self.last_fps_switch = Some(now);
                    }
                }
            } else if self.tier_index > max_allowed_tier && link_clean {
                // Returning from Motion extreme weak-net back to OfficeText: lift tier to text floor.
                self.tier_index = max_allowed_tier;
                self.last_switch = Some(now);
            } else if self.weaknet_adapt && link_clean && self.fps_tier_index > 0 {
                // Reverse upgrade: restore FPS before pushing resolution back up.
                self.below_since = None;
                self.fps_below_since = None;
                let next_fps = Self::fps_for_tier(eff_fps, self.fps_tier_index - 1);
                let next_bpp = compute_bpp(eff_br_kbps, cur_w, cur_h, next_fps);
                if next_bpp >= bpp_high {
                    let since = *self.fps_above_since.get_or_insert(now);
                    if !in_fps_up_cd && now.saturating_duration_since(since) >= up_dwell {
                        self.fps_tier_index -= 1;
                        self.fps_above_since = None;
                        self.last_fps_switch = Some(now);
                    }
                } else {
                    self.fps_above_since = None;
                }
            } else if link_clean && self.tier_index > 0 {
                self.below_since = None;
                let (up_w, up_h) = Self::dims_for_tier(base_w, base_h, self.tier_index - 1);
                let next_bpp = compute_bpp(eff_br_kbps, up_w, up_h, active_fps);
                if next_bpp >= bpp_high {
                    let since = *self.above_since.get_or_insert(now);
                    if !in_up_cooldown && now.saturating_duration_since(since) >= up_dwell {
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
                self.fps_below_since = None;
                self.fps_above_since = None;
            }
        }

        if self.weaknet_adapt {
            active_fps = Self::fps_for_tier(eff_fps, self.fps_tier_index);
        }
        let (w, h) = Self::dims_for_tier(base_w, base_h, self.tier_index);
        OperatingPoint {
            width: w,
            height: h,
            fps: active_fps,
            min_qp,
            max_qp,
            tier_index: self.tier_index,
        }
    }

    /// Computes an explicit user-perceivable weak-net degradation notice when Stage 3
    /// trades FPS or resolution under constrained bandwidth (`None` at full quality).
    pub fn format_degradation_notice(
        base_w: u32,
        op_w: u32,
        fps_ceiling: u32,
        op_fps: u32,
        tier_index: usize,
        content: ContentClass,
        link_clean: bool,
    ) -> Option<String> {
        let scale_pct = if base_w > 0 && op_w < base_w {
            ((u64::from(op_w) * 100) / u64::from(base_w)).clamp(25, 99) as u32
        } else {
            100
        };
        let fps_reduced = op_fps < fps_ceiling && fps_ceiling >= 30 && content != ContentClass::Static;
        let scaled = tier_index > 0 && scale_pct < 100;
        if scaled && fps_reduced {
            Some(format!("弱网保清: 分辨率 {}% · {}fps", scale_pct, op_fps))
        } else if scaled {
            Some(format!(
                "弱网降档: 分辨率 {}%{}",
                scale_pct,
                if link_clean { " (恢复中)" } else { "" }
            ))
        } else if fps_reduced && !link_clean {
            Some(format!("弱网保清: 帧率 {}fps (保持原分辨)", op_fps))
        } else {
            None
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

    #[test]
    fn stage3_office_text_never_blurs_below_75pct_and_tightens_qp() {
        let (min_txt, max_txt) = OperatingPointSelector::qp_bounds_for_content(
            VideoCodec::H265,
            3_500,
            QualityIntentMode::Auto,
            ContentClass::OfficeText,
        );
        let (_min_mot, max_mot) = OperatingPointSelector::qp_bounds_for_content(
            VideoCodec::H265,
            3_500,
            QualityIntentMode::Auto,
            ContentClass::Motion,
        );
        assert!(
            max_txt < max_mot && max_txt <= 30 && min_txt <= 12,
            "OfficeText must tighten max_qp vs Motion: txt=({min_txt},{max_txt}) mot_max={max_mot}"
        );

        let mut sel = OperatingPointSelector::new();
        let t0 = Instant::now();
        // 1080p OfficeText under weak 1.5 Mbps must trade FPS down to 20-30fps first and NEVER blur below 75% (1440px)!
        let op = sel.select(
            1920, 1080, 1920, 1080, 1920, 1080, 1_500, 60,
            VideoCodec::H264, QualityIntentMode::Auto, ContentClass::OfficeText, false, t0,
        );
        assert!(op.fps <= 30, "weak-net OfficeText must trade FPS first, got {}fps", op.fps);
        assert!(
            op.width >= 1440,
            "1080p OfficeText must not blur below 75% (1440px), got {}x{}",
            op.width, op.height
        );
        let notice = OperatingPointSelector::format_degradation_notice(
            1920, op.width, 60, op.fps, op.tier_index, ContentClass::OfficeText, false,
        );
        assert!(notice.is_some(), "weak-net degradation MUST emit a user-perceivable notice");
    }
}
