//! S1 Unified 16-bit Capability Matrix, Presets & Host-Local Policy Evaluator.
//!
//! Security invariants:
//! - Bits 0..=15 define the known capability surface; bits 16..=31 are unknown and ALWAYS denied.
//! - Effective session permissions are strictly determined by the Host's local policy and
//!   never widened by client self-report or Hub overrides.
//! - If `capability_matrix_enabled == false` (local rollback) while a restricted local preset is
//!   active that legacy 2-role logic cannot enforce, the evaluator fails closed (rejects session).
//! - Unbound `qlink-file/1` (or bulk) connections are rejected by default unless bound to an
//!   authorized active primary session or explicitly permitted by local standalone `FileOnly` policy.

use crate::control::{
    BulkCapabilities, CapabilityPreset, HostActionKind, NegotiatedCapabilities, SessionRole,
};

/// Bit 0: Receive video stream & send `0x24` video shard NACK datagrams.
pub const CAP_VIEW: u32 = 1 << 0;
/// Bit 1: Receive desktop system audio stream.
pub const CAP_SYSTEM_AUDIO: u32 = 1 << 1;
/// Bit 2: Inject keyboard & mouse input (`0x23`/`0x25`/`0x26`/`0x27` & control stream).
pub const CAP_CONTROL: u32 = 1 << 2;
/// Bit 3: Bidirectional clipboard synchronization.
pub const CAP_CLIPBOARD: u32 = 1 << 3;
/// Bit 4: File list / stat / download (strictly under `--file-root`).
pub const CAP_FILE_DOWNLOAD: u32 = 1 << 4;
/// Bit 5: File upload / write / overwrite (strictly under `--file-root`).
pub const CAP_FILE_UPLOAD: u32 = 1 << 5;
/// Bit 6: Remote ConPTY terminal (`0x02`). Active revocation kills the full process tree.
pub const CAP_TERMINAL: u32 = 1 << 6;
/// Bit 7: Remote TCP port forwarding (`0x01`).
pub const CAP_PORT_FORWARD: u32 = 1 << 7;
/// Bit 8: Virtual gamepad input injection.
pub const CAP_GAMEPAD: u32 = 1 << 8;
/// Bit 9: Remote microphone audio upload (`0x22`).
pub const CAP_MIC: u32 = 1 << 9;
/// Bit 10: Physical privacy screen toggle. Active revocation immediately restores display.
pub const CAP_PRIVACY: u32 = 1 << 10;
/// Bit 11: Power actions (reboot, shutdown, monitor power off).
pub const CAP_POWER_ACTION: u32 = 1 << 11;
/// Bit 12: Lock workstation, Task Manager, launch system tools.
pub const CAP_LOCK_AND_SYS_TOOLS: u32 = 1 << 12;
/// Bit 13: Secure Attention Sequence (`Ctrl+Alt+Del`).
pub const CAP_CTRL_ALT_DEL: u32 = 1 << 13;
/// Bit 14: Wake-on-LAN relay forwarding.
pub const CAP_WOL_RELAY: u32 = 1 << 14;
/// Bit 15: Display switch, resolution, cursor visibility & host mute/display settings.
pub const CAP_DISPLAY_SETTINGS: u32 = 1 << 15;

/// Mask of all 16 defined capability bits (`0x0000_FFFF`). Unknown high bits `16..=31` are default-deny.
pub const CAP_ALL_KNOWN: u32 = (1 << 16) - 1;

/// Preset: ViewOnly (`仅观看`).
pub const PRESET_VIEW_ONLY: u32 = CAP_VIEW | CAP_SYSTEM_AUDIO;

/// Preset: FileOnly (`仅传文件`) — strictly excludes `VIEW`, `SYSTEM_AUDIO`, `CONTROL`.
pub const PRESET_FILE_ONLY: u32 = CAP_FILE_DOWNLOAD | CAP_FILE_UPLOAD;

/// Preset: Support (`远程协助`) — explicitly excludes `TERMINAL`, `PORT_FORWARD`, `POWER_ACTION`,
/// `PRIVACY` (requires explicit local Host confirmation), `WOL_RELAY`, `GAMEPAD`, `MIC`.
pub const PRESET_SUPPORT: u32 = CAP_VIEW
    | CAP_SYSTEM_AUDIO
    | CAP_CONTROL
    | CAP_CLIPBOARD
    | CAP_FILE_DOWNLOAD
    | CAP_FILE_UPLOAD
    | CAP_DISPLAY_SETTINGS
    | CAP_LOCK_AND_SYS_TOOLS
    | CAP_CTRL_ALT_DEL;

/// Preset: Full (`完全控制`) — bounded by Host local policy mask.
pub const PRESET_FULL: u32 = CAP_ALL_KNOWN;

/// Legacy `qlink/1` Controller baseline capability set (existing pre-S1 capabilities only;
/// still intersected with Host local switches and active preset).
pub const CAP_LEGACY_CONTROLLER: u32 = CAP_ALL_KNOWN;

/// Legacy non-Controller (`Viewer`) capability set: strictly view-only (`CAP_VIEW`).
pub const CAP_LEGACY_VIEWER: u32 = CAP_VIEW;

/// Legacy `qlink-file/1` bound tools session capability set.
pub const CAP_LEGACY_FILE_TOOLS: u32 = CAP_FILE_DOWNLOAD | CAP_FILE_UPLOAD;

/// Unified protocol capability negotiation version for S1+.
pub const UNIFIED_CAP_PROTOCOL_VER: u32 = 3;

/// Sanitizes any capability bitmask by stripping unknown bits (`16..=31`).
#[inline]
pub const fn sanitize_caps(mask: u32) -> u32 {
    mask & CAP_ALL_KNOWN
}

/// Returns `true` if `mask` sets any unknown/reserved bit (`16..=31`).
#[inline]
pub const fn has_unknown_caps(mask: u32) -> bool {
    (mask & !CAP_ALL_KNOWN) != 0
}

/// Returns `true` iff `required` is non-zero, contains zero unknown bits, and is fully present in `granted`.
#[inline]
pub const fn caps_allow(granted: u32, required: u32) -> bool {
    required != 0 && !has_unknown_caps(required) && (sanitize_caps(granted) & required) == required
}

/// Maps a [`CapabilityPreset`] to its canonical 16-bit capability bitmask.
pub const fn preset_mask(preset: CapabilityPreset) -> u32 {
    match preset {
        CapabilityPreset::ViewOnly => PRESET_VIEW_ONLY,
        CapabilityPreset::FileOnly => PRESET_FILE_ONLY,
        CapabilityPreset::Support => PRESET_SUPPORT,
        CapabilityPreset::Full | CapabilityPreset::Unspecified => PRESET_FULL,
    }
}

/// Human-readable audit name for a single capability bit (never leaks user content).
pub const fn cap_bit_name(bit: u32) -> &'static str {
    match bit {
        CAP_VIEW => "VIEW",
        CAP_SYSTEM_AUDIO => "SYSTEM_AUDIO",
        CAP_CONTROL => "CONTROL",
        CAP_CLIPBOARD => "CLIPBOARD",
        CAP_FILE_DOWNLOAD => "FILE_DOWNLOAD",
        CAP_FILE_UPLOAD => "FILE_UPLOAD",
        CAP_TERMINAL => "TERMINAL",
        CAP_PORT_FORWARD => "PORT_FORWARD",
        CAP_GAMEPAD => "GAMEPAD",
        CAP_MIC => "MIC",
        CAP_PRIVACY => "PRIVACY",
        CAP_POWER_ACTION => "POWER_ACTION",
        CAP_LOCK_AND_SYS_TOOLS => "LOCK_AND_SYS_TOOLS",
        CAP_CTRL_ALT_DEL => "CTRL_ALT_DEL",
        CAP_WOL_RELAY => "WOL_RELAY",
        CAP_DISPLAY_SETTINGS => "DISPLAY_SETTINGS",
        _ => "UNKNOWN_CAP",
    }
}

/// Maps every [`HostActionKind`] to its required capability bit.
/// Unmapped or `Unspecified` actions return `None` -> **default deny** (caller must handle
/// explicit non-action control arguments like `quality:`/`cursor:` separately if allowed).
pub const fn required_cap_for_host_action(action: HostActionKind) -> Option<u32> {
    match action {
        HostActionKind::SetPrivacyScreen => Some(CAP_PRIVACY),
        HostActionKind::Reboot
        | HostActionKind::Shutdown
        | HostActionKind::TurnOffMonitor
        | HostActionKind::UpdateHost => Some(CAP_POWER_ACTION),
        HostActionKind::LockWorkstation
        | HostActionKind::UnlockSession
        | HostActionKind::OpenTaskManager
        | HostActionKind::SetLockOnExit
        | HostActionKind::LaunchApp => Some(CAP_LOCK_AND_SYS_TOOLS),
        HostActionKind::SendWol => Some(CAP_WOL_RELAY),
        HostActionKind::SwitchDisplay
        | HostActionKind::SetResolution
        | HostActionKind::SetCursorVisible
        | HostActionKind::SetHostMute
        | HostActionKind::SetRestoreMuteOnExit
        | HostActionKind::CreateVirtualDisplay
        | HostActionKind::DestroyVirtualDisplay
        | HostActionKind::ConfigureVirtualDisplay => Some(CAP_DISPLAY_SETTINGS),
        HostActionKind::ReleaseAllInput => Some(CAP_CONTROL),
        HostActionKind::Unspecified => None,
    }
}

/// Strictly Host-local capability configuration (Hub / remote control plane MUST NOT relax this).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct HostLocalCapabilityPolicy {
    /// Local feature switch (`capability_matrix`). Only controllable locally on the Host.
    pub capability_matrix_enabled: bool,
    /// Host-local active preset ceiling (`ViewOnly`, `FileOnly`, `Support`, `Full`).
    pub local_preset: CapabilityPreset,
    /// Bitmask of locally enabled Host subsystems (remote shell, port forward, file transfer,
    /// gamepad, mic, local privacy confirmation, etc.).
    pub local_subsystem_mask: u32,
    /// Explicit local confirmation to allow `CAP_PRIVACY` during `Support` (remote assistance).
    pub support_privacy_confirmed: bool,
    /// Whether unbound standalone `qlink-file/1` connections are locally allowed (default: `false`).
    pub allow_standalone_file_only: bool,
    /// Whether this Host advertises `final_frame_ack` support (enabled in S4).
    pub host_supports_final_frame_ack: bool,
    /// Host bulk protocol capabilities advertised during unified negotiation.
    pub host_bulk_caps: BulkCapabilities,
}

impl Default for HostLocalCapabilityPolicy {
    fn default() -> Self {
        Self {
            capability_matrix_enabled: true,
            local_preset: CapabilityPreset::Full,
            local_subsystem_mask: CAP_ALL_KNOWN,
            support_privacy_confirmed: false,
            allow_standalone_file_only: false,
            host_supports_final_frame_ack: false,
            host_bulk_caps: BulkCapabilities::default(),
        }
    }
}

/// Authoritative Host decision produced at session negotiation time.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct EvaluatedSessionGrant {
    pub granted_caps_mask: u32,
    pub active_preset: CapabilityPreset,
    pub negotiated_final_frame_ack: bool,
    pub negotiated_bulk: BulkCapabilities,
    pub legacy_peer: bool,
}

/// Rejection reasons returned by [`HostLocalCapabilityPolicy::evaluate_session_grant`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PolicyRejectReason {
    /// `capability_matrix` was rolled back locally while a restricted preset is active
    /// that legacy 2-role logic cannot enforce (fail-closed).
    RollbackCannotEnforceLocalPreset,
    /// An unbound `qlink-file/1` / bulk connection attempted to join without an authorized
    /// primary session and without explicit local standalone `FileOnly` authorization.
    UnboundFileConnectionRejected,
    /// Resulting effective capability mask is empty (zero permitted capabilities).
    EmptyEffectiveCapabilities,
}

impl PolicyRejectReason {
    pub const fn message(self) -> &'static str {
        match self {
            Self::RollbackCannotEnforceLocalPreset => {
                "host capability matrix disabled while restricted preset is active (fail-closed)"
            }
            Self::UnboundFileConnectionRejected => {
                "unbound file-transfer connection rejected by default (no authorized primary session)"
            }
            Self::EmptyEffectiveCapabilities => {
                "session rejected: zero effective capabilities permitted by host policy"
            }
        }
    }
}

impl HostLocalCapabilityPolicy {
    /// Computes the maximum capability mask permitted by the Host's local preset & switches.
    pub fn host_ceiling_mask(&self) -> u32 {
        let mut base = preset_mask(self.local_preset);
        if self.local_preset == CapabilityPreset::Support && self.support_privacy_confirmed {
            base |= CAP_PRIVACY;
        }
        sanitize_caps(base & self.local_subsystem_mask)
    }

    /// True if rolling back `capability_matrix_enabled = false` can still safely enforce the
    /// Host's active `local_preset` using legacy 2-role permissions.
    /// Only `Full` / `Unspecified` can be represented by legacy Controller permissions;
    /// `ViewOnly`, `FileOnly`, and `Support` require fine-grained enforcement -> fail-closed!
    pub fn legacy_rollback_can_enforce(&self) -> bool {
        matches!(
            self.local_preset,
            CapabilityPreset::Full | CapabilityPreset::Unspecified
        )
    }

    /// Authoritatively evaluates the effective capabilities for an incoming session.
    ///
    /// - `assigned_role`: Authoritative Host-assigned role (never trusted from client alone).
    /// - `is_file_only_alpn`: True for `qlink-file/1` (or `qlink-file/2`) connections.
    /// - `bound_to_primary_session`: True when a file/bulk connection is cryptographically/session-bound
    ///   to an active authorized primary session for the same identity.
    /// - `primary_session_caps`: When `bound_to_primary_session` is true, the active primary session's
    ///   granted capability mask (so bulk never exceeds primary session file permissions).
    /// - `peer_caps`: Optional unified `NegotiatedCapabilities` sent by the client in `Hello`.
    pub fn evaluate_session_grant(
        &self,
        assigned_role: SessionRole,
        is_file_only_alpn: bool,
        bound_to_primary_session: bool,
        primary_session_caps: Option<u32>,
        peer_caps: Option<&NegotiatedCapabilities>,
    ) -> Result<EvaluatedSessionGrant, PolicyRejectReason> {
        // 1. Fail-closed rollback rule (v3.1 #1): if capability_matrix is disabled locally
        //    while a restricted preset is configured, reject the session instead of widening access.
        if !self.capability_matrix_enabled && !self.legacy_rollback_can_enforce() {
            return Err(PolicyRejectReason::RollbackCannotEnforceLocalPreset);
        }

        let host_ceiling = self.host_ceiling_mask();
        let legacy_peer = peer_caps.map_or(true, |c| c.protocol_ver < UNIFIED_CAP_PROTOCOL_VER);

        // 2. File-only / bulk ALPN connections (v3.1 #2): unbound file connections are rejected
        //    by default unless explicitly allowed by local standalone FileOnly policy.
        if is_file_only_alpn {
            if !bound_to_primary_session && !self.allow_standalone_file_only {
                return Err(PolicyRejectReason::UnboundFileConnectionRejected);
            }
            let base = if bound_to_primary_session {
                primary_session_caps.unwrap_or(0) & PRESET_FILE_ONLY
            } else {
                PRESET_FILE_ONLY
            };
            let granted = sanitize_caps(base & host_ceiling);
            if granted == 0 {
                return Err(PolicyRejectReason::EmptyEffectiveCapabilities);
            }
            let negotiated_bulk = peer_caps
                .and_then(|c| c.bulk.as_ref())
                .map(|pb| self.intersect_bulk(pb))
                .unwrap_or_default();
            return Ok(EvaluatedSessionGrant {
                granted_caps_mask: granted,
                active_preset: CapabilityPreset::FileOnly,
                negotiated_final_frame_ack: false,
                negotiated_bulk,
                legacy_peer,
            });
        }

        // 3. Primary interactive session (`qlink/1`):
        //    - Non-Controller is strictly view-only for legacy peers, or bounded to ViewOnly/requested subset.
        //    - Client requested_preset can ONLY narrow permissions, NEVER widen beyond Host ceiling.
        let role_cap = match assigned_role {
            SessionRole::Controller => CAP_LEGACY_CONTROLLER,
            SessionRole::Viewer | SessionRole::Unspecified => {
                if legacy_peer {
                    CAP_LEGACY_VIEWER
                } else {
                    PRESET_VIEW_ONLY
                }
            }
        };

        let requested_preset = peer_caps
            .and_then(|c| CapabilityPreset::try_from(c.requested_preset).ok())
            .unwrap_or(CapabilityPreset::Unspecified);

        let requested_mask = match requested_preset {
            CapabilityPreset::Unspecified => CAP_ALL_KNOWN,
            other => preset_mask(other),
        };

        let granted = sanitize_caps(host_ceiling & role_cap & requested_mask);
        if granted == 0 {
            return Err(PolicyRejectReason::EmptyEffectiveCapabilities);
        }

        // v3.1 #5: Legacy peers never negotiate `final_frame_ack` -> never enter deep static.
        let negotiated_final_frame_ack = self.host_supports_final_frame_ack
            && peer_caps.map_or(false, |c| c.supports_final_frame_ack);

        let negotiated_bulk = peer_caps
            .and_then(|c| c.bulk.as_ref())
            .map(|pb| self.intersect_bulk(pb))
            .unwrap_or_default();

        let active_preset = if granted == sanitize_caps(PRESET_FILE_ONLY & host_ceiling)
            && (granted & CAP_VIEW) == 0
        {
            CapabilityPreset::FileOnly
        } else if (granted & CAP_CONTROL) == 0 {
            CapabilityPreset::ViewOnly
        } else if (granted & (CAP_TERMINAL | CAP_PORT_FORWARD | CAP_POWER_ACTION)) == 0 {
            CapabilityPreset::Support
        } else {
            CapabilityPreset::Full
        };

        Ok(EvaluatedSessionGrant {
            granted_caps_mask: granted,
            active_preset,
            negotiated_final_frame_ack,
            negotiated_bulk,
            legacy_peer,
        })
    }

    fn intersect_bulk(&self, peer: &BulkCapabilities) -> BulkCapabilities {
        BulkCapabilities {
            bulk_alpn_v2: self.host_bulk_caps.bulk_alpn_v2 && peer.bulk_alpn_v2,
            file_resume_v1: self.host_bulk_caps.file_resume_v1 && peer.file_resume_v1,
            port_forward_routing: self.host_bulk_caps.port_forward_routing
                && peer.port_forward_routing,
            bulk_follow_migration: self.host_bulk_caps.bulk_follow_migration
                && peer.bulk_follow_migration,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn support_preset_excludes_privacy_terminal_port_forward_power_wol_gamepad_mic() {
        assert_eq!(PRESET_SUPPORT & CAP_PRIVACY, 0);
        assert_eq!(PRESET_SUPPORT & CAP_TERMINAL, 0);
        assert_eq!(PRESET_SUPPORT & CAP_PORT_FORWARD, 0);
        assert_eq!(PRESET_SUPPORT & CAP_POWER_ACTION, 0);
        assert_eq!(PRESET_SUPPORT & CAP_WOL_RELAY, 0);
        assert_eq!(PRESET_SUPPORT & CAP_GAMEPAD, 0);
        assert_eq!(PRESET_SUPPORT & CAP_MIC, 0);
        assert!(caps_allow(PRESET_SUPPORT, CAP_VIEW | CAP_CONTROL | CAP_CLIPBOARD | CAP_CTRL_ALT_DEL));
    }

    #[test]
    fn file_only_preset_excludes_view_audio_and_control() {
        assert_eq!(PRESET_FILE_ONLY & CAP_VIEW, 0);
        assert_eq!(PRESET_FILE_ONLY & CAP_SYSTEM_AUDIO, 0);
        assert_eq!(PRESET_FILE_ONLY & CAP_CONTROL, 0);
        assert!(caps_allow(PRESET_FILE_ONLY, CAP_FILE_DOWNLOAD | CAP_FILE_UPLOAD));
    }

    #[test]
    fn unknown_high_bits_are_always_denied() {
        let unknown_bit = 1u32 << 20;
        assert!(has_unknown_caps(unknown_bit));
        assert!(!caps_allow(u32::MAX, unknown_bit));
        assert!(!caps_allow(CAP_ALL_KNOWN, 0));
    }

    #[test]
    fn rollback_fails_closed_when_restricted_preset_is_active() {
        let policy = HostLocalCapabilityPolicy {
            capability_matrix_enabled: false,
            local_preset: CapabilityPreset::Support,
            ..Default::default()
        };
        let err = policy
            .evaluate_session_grant(SessionRole::Controller, false, false, None, None)
            .unwrap_err();
        assert_eq!(err, PolicyRejectReason::RollbackCannotEnforceLocalPreset);
    }

    #[test]
    fn unbound_file_connection_is_rejected_by_default() {
        let policy = HostLocalCapabilityPolicy::default();
        let err = policy
            .evaluate_session_grant(SessionRole::Viewer, true, false, None, None)
            .unwrap_err();
        assert_eq!(err, PolicyRejectReason::UnboundFileConnectionRejected);

        // Bound to an active primary session with file capabilities succeeds.
        let ok = policy
            .evaluate_session_grant(
                SessionRole::Viewer,
                true,
                true,
                Some(PRESET_SUPPORT),
                None,
            )
            .expect("bound file connection should succeed");
        assert_eq!(ok.granted_caps_mask, PRESET_FILE_ONLY);
        assert_eq!(ok.granted_caps_mask & CAP_VIEW, 0);
    }

    #[test]
    fn spoofed_legacy_non_controller_is_strictly_view_only() {
        let policy = HostLocalCapabilityPolicy::default();
        let grant = policy
            .evaluate_session_grant(SessionRole::Viewer, false, false, None, None)
            .expect("legacy viewer allowed to view");
        assert_eq!(grant.granted_caps_mask, CAP_VIEW);
        assert!(!grant.negotiated_final_frame_ack);
        assert!(grant.legacy_peer);
    }

    #[test]
    fn client_cannot_widen_beyond_host_local_preset() {
        let policy = HostLocalCapabilityPolicy {
            local_preset: CapabilityPreset::Support,
            support_privacy_confirmed: false,
            ..Default::default()
        };
        let greedy_client = NegotiatedCapabilities {
            protocol_ver: UNIFIED_CAP_PROTOCOL_VER,
            requested_preset: CapabilityPreset::Full as i32,
            supports_final_frame_ack: true,
            ..Default::default()
        };
        let grant = policy
            .evaluate_session_grant(
                SessionRole::Controller,
                false,
                false,
                None,
                Some(&greedy_client),
            )
            .expect("support grant");
        assert_eq!(grant.granted_caps_mask, PRESET_SUPPORT);
        assert_eq!(grant.granted_caps_mask & CAP_TERMINAL, 0);
        assert_eq!(grant.granted_caps_mask & CAP_PRIVACY, 0);
    }
}
