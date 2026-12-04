//! Parser for the `quality:` argument carried by an `Unspecified` `HostCommand`.
//!
//! Every field is optional. A Viewer that only changed the frame rate sends only `fps=`,
//! and the Host must leave every other parameter untouched — treating a present `bitrate=`
//! as "the user chose a manual bitrate" is what silently pinned Auto mode to the startup
//! bitrate whenever a Viewer echoed its full state on every shortcut.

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
            "fps" => d.fps = v.parse::<u32>().ok().map(|f| f.clamp(15, 144)),
            "bitrate" => d.bitrate = v.parse::<u32>().ok().map(|b| b.clamp(1_000, 50_000)),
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
}
