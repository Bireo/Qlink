//! Mobile-to-Mobile remote control & assistance wire helpers.
//!
//! Designed for strict backward compatibility with Qlink v3.0 control protocol:
//! - Mobile system actions and multi-touch gestures travel inside
//!   `HostCommand { action: HostActionKind::Unspecified, enabled, arg: "mobile:..." }`,
//!   which legacy desktop Hosts safely ignore.
//! - Mobile Host metadata (`platform`, `capabilities`, `rotation`, `privacy_paused`,
//!   `secure_blocked`, `video_source`) embeds cleanly inside `HostStatus.displays_json`
//!   and `HostStatus.capture_mode` (`"mobile:android"` / `"mobile:ios"`).

use serde::{Deserialize, Serialize};

/// Mobile Host capability bitmask flags.
pub const MOBILE_CAP_TOUCH_INJECT: u32 = 1 << 0;
pub const MOBILE_CAP_MOBILE_NAV: u32 = 1 << 1;
pub const MOBILE_CAP_AUDIO_CAPTURE: u32 = 1 << 2;
pub const MOBILE_CAP_ANNOTATION_OVERLAY: u32 = 1 << 3;
/// Reserved for P3 external BLE HID hardware controller (e.g. ESP32 HID for iOS).
pub const MOBILE_CAP_EXTERNAL_HID: u32 = 1 << 5;

pub const MOBILE_TOUCH_PREFIX: &str = "mobile:touch:";
pub const MOBILE_CMD_PREFIX: &str = "mobile:";

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[repr(u8)]
pub enum MobileTouchAction {
    Down = 0,
    Move = 1,
    Up = 2,
    Cancel = 3,
}

impl MobileTouchAction {
    pub fn from_u8(v: u8) -> Option<Self> {
        match v {
            0 => Some(Self::Down),
            1 => Some(Self::Move),
            2 => Some(Self::Up),
            3 => Some(Self::Cancel),
            _ => None,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct MobileTouchPointer {
    pub id: u32,
    /// Normalized 0.0..=1.0 X coordinate in current video frame orientation.
    pub x: f32,
    /// Normalized 0.0..=1.0 Y coordinate in current video frame orientation.
    pub y: f32,
    /// Normalized 0.0..=1.0 touch pressure.
    pub pressure: f32,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct MobileTouchEvent {
    pub action: MobileTouchAction,
    pub action_index: u32,
    pub seq: u32,
    pub pointers: Vec<MobileTouchPointer>,
}

/// Typed mobile Host metadata embedded in `HostStatus.displays_json`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct MobileHostMeta {
    pub platform: String,
    pub capabilities: u32,
    pub rotation: u32,
    pub privacy_paused: bool,
    pub secure_blocked: bool,
}

impl Default for MobileHostMeta {
    fn default() -> Self {
        Self {
            platform: "android".to_string(),
            capabilities: 0,
            rotation: 0,
            privacy_paused: false,
            secure_blocked: false,
        }
    }
}

/// High-level mobile navigation & system actions carried in `HostCommand.arg`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum MobileHostAction {
    NavBack,
    NavHome,
    NavRecents,
    OpenNotifications,
    OpenQuickSettings,
    VolumeUp,
    VolumeDown,
    LockScreen,
    TakeScreenshot,
}

impl MobileHostAction {
    pub fn to_wire_arg(&self) -> String {
        match self {
            Self::NavBack => "mobile:nav_back".to_string(),
            Self::NavHome => "mobile:nav_home".to_string(),
            Self::NavRecents => "mobile:nav_recents".to_string(),
            Self::OpenNotifications => "mobile:notifications".to_string(),
            Self::OpenQuickSettings => "mobile:quick_settings".to_string(),
            Self::VolumeUp => "mobile:vol_up".to_string(),
            Self::VolumeDown => "mobile:vol_down".to_string(),
            Self::LockScreen => "mobile:lock".to_string(),
            Self::TakeScreenshot => "mobile:screenshot".to_string(),
        }
    }

    pub fn parse_wire_arg(arg: &str) -> Option<Self> {
        let rest = arg.strip_prefix(MOBILE_CMD_PREFIX)?;
        match rest {
            "nav_back" => Some(Self::NavBack),
            "nav_home" => Some(Self::NavHome),
            "nav_recents" => Some(Self::NavRecents),
            "notifications" => Some(Self::OpenNotifications),
            "quick_settings" => Some(Self::OpenQuickSettings),
            "vol_up" => Some(Self::VolumeUp),
            "vol_down" => Some(Self::VolumeDown),
            "lock" => Some(Self::LockScreen),
            "screenshot" => Some(Self::TakeScreenshot),
            _ => None,
        }
    }
}

/// Encodes a multi-touch event into a compact ASCII string (`mobile:touch:<a>,<idx>,<seq>|<id>,<x>,<y>,<p>;...`).
pub fn encode_mobile_touch_arg(ev: &MobileTouchEvent) -> String {
    let mut out = format!(
        "{}{},{},{}|",
        MOBILE_TOUCH_PREFIX, ev.action as u8, ev.action_index, ev.seq
    );
    for (i, p) in ev.pointers.iter().take(10).enumerate() {
        if i > 0 {
            out.push(';');
        }
        let x = p.x.clamp(0.0, 1.0);
        let y = p.y.clamp(0.0, 1.0);
        let pr = p.pressure.clamp(0.0, 1.0);
        out.push_str(&format!("{},{:.4},{:.4},{:.2}", p.id, x, y, pr));
    }
    out
}

/// Parses a compact multi-touch wire string back into [`MobileTouchEvent`].
pub fn parse_mobile_touch_arg(arg: &str) -> Option<MobileTouchEvent> {
    let rest = arg.strip_prefix(MOBILE_TOUCH_PREFIX)?;
    let (hdr, body) = rest.split_once('|')?;
    let mut hparts = hdr.split(',');
    let action_raw: u8 = hparts.next()?.parse().ok()?;
    let action = MobileTouchAction::from_u8(action_raw)?;
    let action_index: u32 = hparts.next()?.parse().ok()?;
    let seq: u32 = hparts.next()?.parse().ok()?;

    let mut pointers = Vec::new();
    if !body.is_empty() {
        for seg in body.split(';').take(10) {
            if seg.is_empty() {
                continue;
            }
            let mut pp = seg.split(',');
            let id: u32 = pp.next()?.parse().ok()?;
            let x: f32 = pp.next()?.parse().ok()?;
            let y: f32 = pp.next()?.parse().ok()?;
            let pressure: f32 = pp.next().and_then(|s| s.parse().ok()).unwrap_or(1.0);
            if !x.is_finite() || !y.is_finite() || !pressure.is_finite() {
                return None;
            }
            pointers.push(MobileTouchPointer {
                id,
                x: x.clamp(0.0, 1.0),
                y: y.clamp(0.0, 1.0),
                pressure: pressure.clamp(0.0, 1.0),
            });
        }
    }

    Some(MobileTouchEvent {
        action,
        action_index,
        seq,
        pointers,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mobile_touch_roundtrip_multi_finger() {
        let ev = MobileTouchEvent {
            action: MobileTouchAction::Move,
            action_index: 1,
            seq: 42,
            pointers: vec![
                MobileTouchPointer {
                    id: 0,
                    x: 0.25,
                    y: 0.75,
                    pressure: 0.85,
                },
                MobileTouchPointer {
                    id: 1,
                    x: 0.8125,
                    y: 0.125,
                    pressure: 1.0,
                },
            ],
        };
        let wire = encode_mobile_touch_arg(&ev);
        assert!(wire.starts_with("mobile:touch:1,1,42|"));
        let parsed = parse_mobile_touch_arg(&wire).expect("parse touch");
        assert_eq!(parsed.action, MobileTouchAction::Move);
        assert_eq!(parsed.action_index, 1);
        assert_eq!(parsed.seq, 42);
        assert_eq!(parsed.pointers.len(), 2);
        assert!((parsed.pointers[0].x - 0.25).abs() < 1e-3);
        assert!((parsed.pointers[1].x - 0.8125).abs() < 1e-3);
    }

    #[test]
    fn mobile_host_action_roundtrip() {
        for act in [
            MobileHostAction::NavBack,
            MobileHostAction::NavHome,
            MobileHostAction::NavRecents,
            MobileHostAction::OpenNotifications,
            MobileHostAction::OpenQuickSettings,
            MobileHostAction::VolumeUp,
            MobileHostAction::VolumeDown,
            MobileHostAction::LockScreen,
            MobileHostAction::TakeScreenshot,
        ] {
            let wire = act.to_wire_arg();
            assert_eq!(MobileHostAction::parse_wire_arg(&wire), Some(act));
        }
        assert_eq!(MobileHostAction::parse_wire_arg("quality:fps=60"), None);
    }
}
