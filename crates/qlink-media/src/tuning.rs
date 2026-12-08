//! Centralized v2.0 Streaming Quality Control & Transport Tuning Profile (`TuningProfile`, M4).
//!
//! Eliminates scattered magic constants across capture, encoder, pacer, governor, and IDR limiter.
//! Supports zero-dependency runtime overrides via `QLINK_TUNING_JSON` (e.g. `{"lan_startup_4k_kbps":14000}`).

/// Configurable weak-net degradation priority order (Stage 4 S4.2).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DegradeOrder {
    /// Default general weak-net order: Bitrate -> Resolution -> FPS.
    BitrateResolutionFps,
    /// Crispness-first order (Office/Text): Bitrate -> FPS -> Resolution.
    BitrateFpsResolution,
    /// Lock resolution & FPS, adapt bitrate/QP only.
    BitrateOnly,
}

impl DegradeOrder {
    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim().trim_matches('"').to_ascii_lowercase().as_str() {
            "bitrate_res_fps" | "bitrate_resolution_fps" | "res_first" => {
                Some(Self::BitrateResolutionFps)
            }
            "bitrate_fps_res" | "bitrate_fps_resolution" | "fps_first" => {
                Some(Self::BitrateFpsResolution)
            }
            "bitrate_only" | "bitrate" => Some(Self::BitrateOnly),
            _ => None,
        }
    }

    pub fn from_env() -> Option<Self> {
        std::env::var("QLINK_DEGRADE_ORDER")
            .ok()
            .and_then(|v| Self::parse(&v))
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct TuningProfile {
    // LAN startup & burst smoothing
    pub lan_startup_1080p_kbps: u32,
    pub lan_startup_1440p_kbps: u32,
    pub lan_startup_4k_kbps: u32,
    pub lan_direct_burst_shards: usize,
    pub lan_light_spread_min_ms: f64,
    pub lan_light_spread_max_ms: f64,

    // 3-domain loss & LAN policy thresholds
    pub single_frame_deadzone_loss_pct: f32,
    pub single_frame_deadzone_rtt_delta_ms: f64,
    pub lan_loss_confirm_windows: u32,
    pub lan_loss_threshold_pct: f32,
    pub lan_rtt_spike_confirm_windows: u32,
    pub lan_rtt_spike_delta_ms: f64,
    pub lan_gentle_backoff_factor: f32,
    pub wan_loss_backoff_factor: f32,
    pub ramp_up_utilization_floor: f32,

    // Stage 4 weak-net adaptive degradation & recovery tuning
    pub degrade_order: DegradeOrder,
    pub degrade_down_dwell_ms: u64,
    pub degrade_up_dwell_ms: u64,
    pub degrade_cooldown_ms: u64,
    pub fast_recovery_hold_ms: u64,

    // IDR cooldowns by route class (ms)
    pub idr_cooldown_lan_ms: u64,
    pub idr_cooldown_p2p_ms: u64,
    pub idr_cooldown_relay_ms: u64,
    /// Global cooldown (ms) for read-only non-Controller Viewer IDR requests on shared renditions (QLK-033).
    pub idr_cooldown_non_controller_ms: u64,
}

impl Default for TuningProfile {
    fn default() -> Self {
        Self {
            lan_startup_1080p_kbps: 6_000,
            lan_startup_1440p_kbps: 9_000,
            lan_startup_4k_kbps: 12_000,
            lan_direct_burst_shards: 36,
            lan_light_spread_min_ms: 1.5,
            lan_light_spread_max_ms: 4.0,
            single_frame_deadzone_loss_pct: 1.0,
            single_frame_deadzone_rtt_delta_ms: 20.0,
            lan_loss_confirm_windows: 2,
            lan_loss_threshold_pct: 2.0,
            lan_rtt_spike_confirm_windows: 3,
            lan_rtt_spike_delta_ms: 25.0,
            lan_gentle_backoff_factor: 0.82,
            wan_loss_backoff_factor: 0.72,
            ramp_up_utilization_floor: 0.55,
            degrade_order: DegradeOrder::BitrateResolutionFps,
            degrade_down_dwell_ms: 1200,
            degrade_up_dwell_ms: 6000,
            degrade_cooldown_ms: 2500,
            fast_recovery_hold_ms: 900,
            idr_cooldown_lan_ms: 150,
            idr_cooldown_p2p_ms: 350,
            idr_cooldown_relay_ms: 600,
            idr_cooldown_non_controller_ms: 1500,
        }
    }
}

impl TuningProfile {
    /// Parses flat JSON numeric overrides from `raw` without pulling in `serde`/`serde_json`.
    pub fn from_json_overrides(raw: &str) -> Self {
        let mut p = Self::default();
        let body = raw.trim().trim_start_matches('{').trim_end_matches('}');
        for pair in body.split(',') {
            let Some((k, v)) = pair.split_once(':') else {
                continue;
            };
            let key = k.trim().trim_matches('"');
            let val = v.trim();
            match key {
                "lan_startup_1080p_kbps" => if let Ok(x) = val.parse() { p.lan_startup_1080p_kbps = x; },
                "lan_startup_1440p_kbps" => if let Ok(x) = val.parse() { p.lan_startup_1440p_kbps = x; },
                "lan_startup_4k_kbps" => if let Ok(x) = val.parse() { p.lan_startup_4k_kbps = x; },
                "lan_direct_burst_shards" => if let Ok(x) = val.parse() { p.lan_direct_burst_shards = x; },
                "lan_light_spread_min_ms" => if let Ok(x) = val.parse() { p.lan_light_spread_min_ms = x; },
                "lan_light_spread_max_ms" => if let Ok(x) = val.parse() { p.lan_light_spread_max_ms = x; },
                "single_frame_deadzone_loss_pct" => if let Ok(x) = val.parse() { p.single_frame_deadzone_loss_pct = x; },
                "lan_loss_confirm_windows" => if let Ok(x) = val.parse() { p.lan_loss_confirm_windows = x; },
                "lan_loss_threshold_pct" => if let Ok(x) = val.parse() { p.lan_loss_threshold_pct = x; },
                "lan_gentle_backoff_factor" => if let Ok(x) = val.parse() { p.lan_gentle_backoff_factor = x; },
                "wan_loss_backoff_factor" => if let Ok(x) = val.parse() { p.wan_loss_backoff_factor = x; },
                "degrade_order" => if let Some(o) = DegradeOrder::parse(val) { p.degrade_order = o; },
                "degrade_down_dwell_ms" => if let Ok(x) = val.parse::<u64>() { p.degrade_down_dwell_ms = x.clamp(400, 10_000); },
                "degrade_up_dwell_ms" => if let Ok(x) = val.parse::<u64>() { p.degrade_up_dwell_ms = x.clamp(2_000, 20_000); },
                "degrade_cooldown_ms" => if let Ok(x) = val.parse::<u64>() { p.degrade_cooldown_ms = x.clamp(1_000, 15_000); },
                "fast_recovery_hold_ms" => if let Ok(x) = val.parse::<u64>() { p.fast_recovery_hold_ms = x.clamp(500, 5_000); },
                "idr_cooldown_lan_ms" => if let Ok(x) = val.parse() { p.idr_cooldown_lan_ms = x; },
                "idr_cooldown_p2p_ms" => if let Ok(x) = val.parse() { p.idr_cooldown_p2p_ms = x; },
                "idr_cooldown_relay_ms" => if let Ok(x) = val.parse() { p.idr_cooldown_relay_ms = x; },
                "idr_cooldown_non_controller_ms" => if let Ok(x) = val.parse() { p.idr_cooldown_non_controller_ms = x; },
                _ => {}
            }
        }
        p
    }

    /// Loads default tuning profile and merges any JSON overrides from `QLINK_TUNING_JSON`
    /// plus `QLINK_DEGRADE_ORDER` if set.
    pub fn load_from_env() -> Self {
        let mut p = match std::env::var("QLINK_TUNING_JSON") {
            Ok(raw) => Self::from_json_overrides(&raw),
            Err(_) => Self::default(),
        };
        if let Some(order) = DegradeOrder::from_env() {
            p.degrade_order = order;
        }
        p
    }

    /// Resolution-tiered LAN Auto startup bitrate (replaces blind 20 Mbps LAN cold-start).
    pub fn lan_startup_bitrate_kbps(&self, width: u32, height: u32) -> u32 {
        let pixels = u64::from(width) * u64::from(height);
        if pixels >= 3840 * 2160 {
            self.lan_startup_4k_kbps
        } else if pixels >= 2560 * 1440 {
            self.lan_startup_1440p_kbps
        } else {
            self.lan_startup_1080p_kbps
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tuning_profile_tiers_lan_startup_bitrate_and_parses_overrides() {
        let p = TuningProfile::default();
        assert_eq!(p.lan_startup_bitrate_kbps(1920, 1080), 6_000);
        assert_eq!(p.lan_startup_bitrate_kbps(2560, 1440), 9_000);
        assert_eq!(p.lan_startup_bitrate_kbps(3840, 2160), 12_000);
        assert_eq!(p.lan_direct_burst_shards, 36);

        let ov = TuningProfile::from_json_overrides(
            r#"{"lan_startup_4k_kbps": 15000, "idr_cooldown_p2p_ms": 400}"#,
        );
        assert_eq!(ov.lan_startup_4k_kbps, 15_000);
        assert_eq!(ov.idr_cooldown_p2p_ms, 400);
    }
}
