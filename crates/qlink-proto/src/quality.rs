//! Parser for the `quality:` argument carried by an `Unspecified` `HostCommand`.
//!
//! Every field is optional. A Viewer that only changed the frame rate sends only `fps=`,
//! and the Host must leave every other parameter untouched — treating a present `bitrate=`
//! as "the user chose a manual bitrate" is what silently pinned Auto mode to the startup
//! bitrate whenever a Viewer echoed its full state on every shortcut.

/// Sentinel wire value indicating PC-to-PC Unlimited FPS (capture runs at native monitor VSync/damage rate).
pub const UNLIMITED_FPS: u32 = 999;

/// Maximum bitrate ceiling supported on PC-to-PC LAN / Direct P2P (100 Mbps).
pub const MAX_BITRATE_KBPS: u32 = 100_000;

/// Normalizes a user/wire FPS value: `0` or `>= 241` means `UNLIMITED_FPS`; otherwise clamped `15..=240`.
#[inline]
pub fn normalize_target_fps(raw: u32) -> u32 {
    if raw == 0 || raw >= 241 {
        UNLIMITED_FPS
    } else {
        raw.clamp(15, 240)
    }
}

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct QualityDelta {
    pub auto: Option<bool>,
    pub fps: Option<u32>,
    pub bitrate: Option<u32>,
    pub chroma_444: Option<bool>,
    pub scale: Option<u32>,
}

impl QualityDelta {
    /// True when the command carried no recognised field at all.
    pub fn is_empty(&self) -> bool {
        *self == Self::default()
    }
}

pub fn parse_quality_command(arg: &str) -> QualityDelta {
    let Some(rest) = arg.trim().strip_prefix("quality:") else {
        return QualityDelta::default();
    };
    let mut d = QualityDelta::default();
    for part in rest.split(',') {
        let Some((k, v)) = part.split_once('=') else {
            continue;
        };
        let v = v.trim();
        match k.trim() {
            "auto" => d.auto = Some(matches!(v, "1" | "true" | "on")),
            "fps" => d.fps = v.parse::<u32>().ok().map(normalize_target_fps),
            "bitrate" => d.bitrate = v.parse::<u32>().ok().map(|b| b.clamp(1_000, MAX_BITRATE_KBPS)),
            "chroma" => d.chroma_444 = Some(v == "444"),
            "scale" => d.scale = v.parse::<u32>().ok().map(|s| s.clamp(25, 100)),
            _ => {}
        }
    }
    d
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn full_and_partial_commands_both_parse() {
        let full = parse_quality_command("quality:auto=0,fps=60,bitrate=14000,chroma=420,scale=100");
        assert_eq!(full.auto, Some(false));
        assert_eq!(full.fps, Some(60));
        assert_eq!(full.bitrate, Some(14_000));
        assert_eq!(full.chroma_444, Some(false));
        assert_eq!(full.scale, Some(100));

        let partial = parse_quality_command("quality:fps=120");
        assert_eq!(partial.fps, Some(120));
        assert_eq!(partial.bitrate, None, "an absent field must never be overwritten");
        assert_eq!(partial.auto, None);
        assert_eq!(partial.scale, None);
        assert_eq!(partial.chroma_444, None);
    }

    #[test]
    fn malformed_fields_are_ignored_not_fatal() {
        let d = parse_quality_command("quality:fps=abc,bitrate=,scale=999");
        assert_eq!(d.fps, None);
        assert_eq!(d.bitrate, None);
        assert_eq!(d.scale, Some(100), "scale is clamped, not dropped");
    }

    #[test]
    fn a_non_quality_argument_parses_to_all_none() {
        assert_eq!(parse_quality_command("sys:cad"), QualityDelta::default());
        assert_eq!(parse_quality_command(""), QualityDelta::default());
        assert!(parse_quality_command("quality:").is_empty());
    }

    #[test]
    fn auto_mode_accepts_the_spellings_the_viewer_sends() {
        assert_eq!(parse_quality_command("quality:auto=1").auto, Some(true));
        assert_eq!(parse_quality_command("quality:auto=true").auto, Some(true));
        assert_eq!(parse_quality_command("quality:auto=on").auto, Some(true));
        assert_eq!(parse_quality_command("quality:auto=0").auto, Some(false));
    }

    #[test]
    fn unlimited_fps_and_100mbps_4k_bitrate_parse_cleanly() {
        let d0 = parse_quality_command("quality:fps=0,bitrate=55000");
        assert_eq!(d0.fps, Some(UNLIMITED_FPS));
        assert_eq!(d0.bitrate, Some(55_000));
        let d999 = parse_quality_command("quality:fps=999,bitrate=100000");
        assert_eq!(d999.fps, Some(UNLIMITED_FPS));
        assert_eq!(d999.bitrate, Some(MAX_BITRATE_KBPS));
        assert_eq!(normalize_target_fps(144), 144);
        assert_eq!(normalize_target_fps(240), 240);
        assert_eq!(normalize_target_fps(0), UNLIMITED_FPS);
    }
}
