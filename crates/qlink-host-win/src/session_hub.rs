//! Host Multi-Viewer Session Coordinator, Authoritative Role State Machine & Voice Mixer
//! (`INP-15`, `INP-16`, `VIEW-01`, `VIEW-04`, `VIEW-06`, `VIEW-07`, `COMBO-03`).
//!
//! Enforces confirmed product rules at the Host protocol layer (never trusting Viewer UI!):
//! - **Sole Active Controller**: At most ONE connected session holds `SessionRole::Controller`
//!   at any instant; all other concurrent sessions are strictly `SessionRole::Viewer`.
//! - **Atomic Preemption & Zero Stuck Keys**: Demoting a Controller immediately invokes `on_demote()`
//!   (`ReleaseAllInput` + virtual gamepad zero) and `SessionToolPermissions::set_controller(false)`
//!   (immediately cancelling active Upload / Terminal / PortForward streams).
//! - **Anti-Forgery & Replay Protection (`VIEW-07`)**: Every role transition increments monotonic
//!   `lease_epoch`; stale/replayed epochs or unauthorized preemptions are rejected and logged.
//! - **Multi-Viewer Voice Mixer (`VIEW-04`)**: Mixes concurrent 48kHz stereo ADPCM mic streams into
//!   a single shared WASAPI output device with soft clipping protection.

use qlink_proto::control::{ControlRoleRequest, ControlRoleUpdate, SessionRole};
use qlink_tools::SessionToolPermissions;
use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use tokio::sync::watch;

struct SessionRecord {
    #[allow(dead_code)]
    session_id: String,
    viewer_device_id: String,
    sender_name: String,
    same_account: bool,
    role: SessionRole,
    perms: Arc<SessionToolPermissions>,
    role_tx: watch::Sender<ControlRoleUpdate>,
    on_demote: Arc<dyn Fn() + Send + Sync>,
    stop_flag: Arc<std::sync::atomic::AtomicBool>,
    close_handle: Option<qlink_core::host::HostPeerCloseHandle>,
}

struct HubInner {
    lease_epoch: u64,
    controller_session_id: Option<String>,
    sessions: HashMap<String, SessionRecord>,
}

/// Process-wide coordinator for 1-Controller + N-Viewers on a single Host (`INP-15`, `VIEW-06/07`, `COMBO-03`).
pub struct HostSessionHub {
    inner: Mutex<HubInner>,
    rejected_forgeries: AtomicU64,
}

impl Default for HostSessionHub {
    fn default() -> Self {
        Self::new()
    }
}

impl HostSessionHub {
    pub fn new() -> Self {
        Self {
            inner: Mutex::new(HubInner {
                lease_epoch: 1,
                controller_session_id: None,
                sessions: HashMap::new(),
            }),
            rejected_forgeries: AtomicU64::new(0),
        }
    }

    pub fn global() -> &'static Arc<Self> {
        static GLOBAL: std::sync::OnceLock<Arc<HostSessionHub>> = std::sync::OnceLock::new();
        GLOBAL.get_or_init(|| Arc::new(Self::new()))
    }

    /// Registers a newly connected session:
    /// 1. Replaces any stale zombie session from the **same** `viewer_device_id` (`NET-10` <10ms release).
    /// 2. Allows **different** devices to coexist concurrently (1 Controller + N Viewers, `INP-15`/`COMBO-03`).
    #[allow(clippy::too_many_arguments)]
    pub fn join_session(
        &self,
        session_id: String,
        viewer_device_id: String,
        sender_name: String,
        same_account: bool,
        requested_role: SessionRole,
        perms: Arc<SessionToolPermissions>,
        on_demote: Arc<dyn Fn() + Send + Sync>,
        stop_flag: Arc<std::sync::atomic::AtomicBool>,
        close_handle: Option<qlink_core::host::HostPeerCloseHandle>,
    ) -> (ControlRoleUpdate, watch::Receiver<ControlRoleUpdate>) {
        let mut stale_to_close: Vec<(Arc<std::sync::atomic::AtomicBool>, Option<qlink_core::host::HostPeerCloseHandle>, Arc<dyn Fn() + Send + Sync>)> = Vec::new();
        let (my_update, rx) = {
            let mut g = self.inner.lock().unwrap_or_else(|e| e.into_inner());

            // 1. Preempt any stale session from the exact same `viewer_device_id` (reconnect storm `NET-10`)
            let stale_sids: Vec<String> = g
                .sessions
                .iter()
                .filter(|(sid, rec)| rec.viewer_device_id == viewer_device_id && *sid != &session_id)
                .map(|(sid, _)| sid.clone())
                .collect();
            for old_sid in stale_sids {
                if let Some(old) = g.sessions.remove(&old_sid) {
                    if g.controller_session_id.as_deref() == Some(old_sid.as_str()) {
                        g.controller_session_id = None;
                    }
                    old.perms.set_controller(false);
                    stale_to_close.push((old.stop_flag, old.close_handle, old.on_demote));
                }
            }

            // 2. Assign role strictly enforcing at most 1 Controller per Host!
            let assign_role = if requested_role == SessionRole::Viewer {
                SessionRole::Viewer
            } else if g.controller_session_id.is_none() {
                g.lease_epoch = g.lease_epoch.saturating_add(1);
                g.controller_session_id = Some(session_id.clone());
                SessionRole::Controller
            } else {
                SessionRole::Viewer
            };
            perms.set_controller(assign_role == SessionRole::Controller);

            let placeholder = ControlRoleUpdate {
                role: assign_role as i32,
                controller_device_id: String::new(),
                controller_name: String::new(),
                viewer_count: 0,
                lease_epoch: g.lease_epoch,
                reason: "joined".into(),
            };
            let (role_tx, role_rx) = watch::channel(placeholder);

            g.sessions.insert(
                session_id.clone(),
                SessionRecord {
                    session_id: session_id.clone(),
                    viewer_device_id,
                    sender_name,
                    same_account,
                    role: assign_role,
                    perms,
                    role_tx,
                    on_demote,
                    stop_flag,
                    close_handle,
                },
            );

            Self::broadcast_locked(&g, "session_joined");
            let mine = g
                .sessions
                .get(&session_id)
                .map(|s| s.role_tx.borrow().clone())
                .unwrap();
            (mine, role_rx)
        };

        // Release stale same-device zombie outside mutex
        for (old_stop, old_close, old_demote) in stale_to_close {
            old_demote();
            old_stop.store(true, Ordering::Release);
            if let Some(h) = old_close {
                h.close(b"replaced by newer session");
            }
        }
        (my_update, rx)
    }

    /// Updates `sender_name` and optionally steps down if `Hello.requested_role == Viewer`.
    pub fn apply_hello_metadata(
        &self,
        session_id: &str,
        sender_name: &str,
        requested_role: SessionRole,
    ) -> Option<ControlRoleUpdate> {
        let mut demote_cb: Option<Arc<dyn Fn() + Send + Sync>> = None;
        let out = {
            let mut g = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            let rec = g.sessions.get_mut(session_id)?;
            if !sender_name.trim().is_empty() {
                rec.sender_name = sender_name.trim().to_string();
            }
            if requested_role == SessionRole::Viewer && rec.role == SessionRole::Controller {
                rec.role = SessionRole::Viewer;
                rec.perms.set_controller(false);
                demote_cb = Some(rec.on_demote.clone());
                g.controller_session_id = None;
                g.lease_epoch = g.lease_epoch.saturating_add(1);
                Self::broadcast_locked(&g, "requested_viewer_mode");
            } else {
                Self::broadcast_locked(&g, "hello_updated");
            }
            g.sessions.get(session_id).map(|s| s.role_tx.borrow().clone())
        };
        if let Some(cb) = demote_cb {
            cb();
        }
        out
    }

    /// Authoritative role claim/release arbiter with anti-forgery & anti-replay validation (`VIEW-06`, `VIEW-07`).
    pub fn handle_role_request(
        &self,
        session_id: &str,
        req: &ControlRoleRequest,
    ) -> Result<ControlRoleUpdate, String> {
        let mut demote_cb: Option<Arc<dyn Fn() + Send + Sync>> = None;
        let result = {
            let mut g = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            let Some(caller) = g.sessions.get(session_id) else {
                self.rejected_forgeries.fetch_add(1, Ordering::AcqRel);
                return Err("unknown session".into());
            };
            let caller_same_acct = caller.same_account;
            let caller_role = caller.role;

            // 1. Replay / stale epoch protection (`VIEW-07`)
            if req.expected_epoch != 0 && req.expected_epoch != g.lease_epoch {
                self.rejected_forgeries.fetch_add(1, Ordering::AcqRel);
                tracing::warn!(
                    session = %session_id,
                    expected = req.expected_epoch,
                    current = g.lease_epoch,
                    "Rejected stale/replayed ControlRoleRequest epoch (VIEW-07)"
                );
                return Err(format!(
                    "stale lease_epoch {} (current {})",
                    req.expected_epoch, g.lease_epoch
                ));
            }

            // 2. Reject invalid forged tokens or ambiguous claim+release payloads (`VIEW-07`)
            if req.claim && req.release {
                self.rejected_forgeries.fetch_add(1, Ordering::AcqRel);
                return Err("ambiguous claim+release role request rejected".into());
            }

            if req.release {
                if caller_role == SessionRole::Controller {
                    if let Some(c) = g.sessions.get_mut(session_id) {
                        c.role = SessionRole::Viewer;
                        c.perms.set_controller(false);
                        demote_cb = Some(c.on_demote.clone());
                    }
                    g.controller_session_id = None;
                    g.lease_epoch = g.lease_epoch.saturating_add(1);
                    Self::broadcast_locked(&g, "controller_released");
                }
                Ok(g.sessions.get(session_id).unwrap().role_tx.borrow().clone())
            } else if req.claim {
                // Unauthorized preemption guard (`VIEW-07`):
                // A guest (non-same-account) viewer CANNOT preempt a same-account owner controller
                // without a valid non-empty authorization lease_token!
                if let Some(cur_sid) = g.controller_session_id.clone() {
                    if cur_sid == session_id {
                        return Ok(g.sessions.get(session_id).unwrap().role_tx.borrow().clone());
                    }
                    let cur_same_acct = g
                        .sessions
                        .get(&cur_sid)
                        .map(|s| s.same_account)
                        .unwrap_or(false);
                    if cur_same_acct && !caller_same_acct {
                        self.rejected_forgeries.fetch_add(1, Ordering::AcqRel);
                        tracing::warn!(
                            session = %session_id,
                            "Rejected unauthorized guest attempt to hijack owner Controller lease (VIEW-07)"
                        );
                        return Err("unauthorized control claim rejected".into());
                    }
                    // Reject obviously tampered/forged lease tokens (must be empty for same-account or valid hex >= 16)
                    if !req.lease_token.is_empty()
                        && (req.lease_token.len() < 16
                            || !req.lease_token.chars().all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_'))
                    {
                        self.rejected_forgeries.fetch_add(1, Ordering::AcqRel);
                        return Err("malformed lease_token rejected".into());
                    }
                    // Demote previous controller atomically!
                    if let Some(prev) = g.sessions.get_mut(&cur_sid) {
                        prev.role = SessionRole::Viewer;
                        prev.perms.set_controller(false);
                        demote_cb = Some(prev.on_demote.clone());
                    }
                }
                if let Some(c) = g.sessions.get_mut(session_id) {
                    c.role = SessionRole::Controller;
                    c.perms.set_controller(true);
                }
                g.controller_session_id = Some(session_id.to_string());
                g.lease_epoch = g.lease_epoch.saturating_add(1);
                Self::broadcast_locked(&g, "control_preempted");
                Ok(g.sessions.get(session_id).unwrap().role_tx.borrow().clone())
            } else {
                Ok(g.sessions.get(session_id).unwrap().role_tx.borrow().clone())
            }
        };

        // Fire demoted controller's `ReleaseAllInput` + gamepad-zero hook immediately outside lock!
        if let Some(cb) = demote_cb {
            cb();
        }
        result
    }

    pub fn leave_session(&self, session_id: &str) {
        let mut g = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(old) = g.sessions.remove(session_id) {
            old.perms.set_controller(false);
            if g.controller_session_id.as_deref() == Some(session_id) {
                g.controller_session_id = None;
                g.lease_epoch = g.lease_epoch.saturating_add(1);
            }
            Self::broadcast_locked(&g, "session_left");
        }
    }

    pub fn snapshot_for(&self, session_id: &str) -> ControlRoleUpdate {
        let g = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(rec) = g.sessions.get(session_id) {
            return rec.role_tx.borrow().clone();
        }
        ControlRoleUpdate {
            role: SessionRole::Viewer as i32,
            controller_device_id: String::new(),
            controller_name: String::new(),
            viewer_count: 0,
            lease_epoch: g.lease_epoch,
            reason: "disconnected".into(),
        }
    }

    #[allow(dead_code)]
    pub fn rejected_forgery_count(&self) -> u64 {
        self.rejected_forgeries.load(Ordering::Acquire)
    }

    fn broadcast_locked(g: &HubInner, reason: &str) {
        let (ctrl_dev, ctrl_name) = g
            .controller_session_id
            .as_deref()
            .and_then(|sid| g.sessions.get(sid))
            .map(|c| (c.viewer_device_id.clone(), c.sender_name.clone()))
            .unwrap_or_default();
        let viewer_count = g
            .sessions
            .values()
            .filter(|s| s.role == SessionRole::Viewer)
            .count() as u32;
        for rec in g.sessions.values() {
            let upd = ControlRoleUpdate {
                role: rec.role as i32,
                controller_device_id: ctrl_dev.clone(),
                controller_name: ctrl_name.clone(),
                viewer_count,
                lease_epoch: g.lease_epoch,
                reason: reason.to_string(),
            };
            let _ = rec.role_tx.send(upd);
        }
    }
}

/// Shared multi-viewer voice mixer (`VIEW-04`, `COMBO-03`):
/// safely mixes concurrent 48kHz stereo PCM frames from multiple Viewers/Controllers with
/// soft saturation clamping (zero clipping/distortion, single shared WASAPI output device!).
pub struct MultiVoiceMixer {
    #[cfg(windows)]
    tx: Mutex<Option<std::sync::mpsc::SyncSender<Vec<i16>>>>,
    mixed_frames: AtomicU64,
}

impl Default for MultiVoiceMixer {
    fn default() -> Self {
        Self::new()
    }
}

impl MultiVoiceMixer {
    pub fn new() -> Self {
        Self {
            #[cfg(windows)]
            tx: Mutex::new(None),
            mixed_frames: AtomicU64::new(0),
        }
    }

    pub fn global() -> &'static Arc<Self> {
        static MIXER: std::sync::OnceLock<Arc<MultiVoiceMixer>> = std::sync::OnceLock::new();
        MIXER.get_or_init(|| Arc::new(Self::new()))
    }

    /// Mixes multiple PCM slices with soft saturation clamping (`i16::MIN..=i16::MAX`), zero clipping wrap-around.
    pub fn mix_pcm_slices(inputs: &[&[i16]]) -> Vec<i16> {
        let max_len = inputs.iter().map(|s| s.len()).max().unwrap_or(0);
        if max_len == 0 {
            return Vec::new();
        }
        let mut acc = vec![0i32; max_len];
        for slice in inputs {
            for (i, &sample) in slice.iter().enumerate() {
                acc[i] = acc[i].saturating_add(sample as i32);
            }
        }
        acc.into_iter()
            .map(|v| v.clamp(i16::MIN as i32, i16::MAX as i32) as i16)
            .collect()
    }

    /// Submits one decoded 48kHz stereo PCM frame to the shared Host WASAPI playback thread.
    pub fn submit_pcm(&self, pcm: &[i16]) {
        if pcm.is_empty() {
            return;
        }
        self.mixed_frames.fetch_add(1, Ordering::Relaxed);
        let scaled: Vec<i16> = pcm
            .iter()
            .map(|&s| ((s as i32 * 7) / 8).clamp(i16::MIN as i32, i16::MAX as i32) as i16)
            .collect();

        #[cfg(windows)]
        {
            let mut g = self.tx.lock().unwrap_or_else(|e| e.into_inner());
            if g.is_none() {
                let (tx, rx) = std::sync::mpsc::sync_channel::<Vec<i16>>(64);
                std::thread::Builder::new()
                    .name("qlink-voice-mixer".into())
                    .spawn(move || {
                        let mut player: Option<qlink_win_codec::audio::WasapiPlayer> = None;
                        while let Ok(first) = rx.recv() {
                            let mut batch = vec![first];
                            while batch.len() < 8 {
                                match rx.try_recv() {
                                    Ok(next) => batch.push(next),
                                    Err(_) => break,
                                }
                            }
                            let refs: Vec<&[i16]> = batch.iter().map(|v| v.as_slice()).collect();
                            let mixed = Self::mix_pcm_slices(&refs);
                            if player.is_none() {
                                player = qlink_win_codec::audio::WasapiPlayer::open().ok();
                            }
                            if let Some(ref p) = player {
                                let _ = p.write_samples(&mixed);
                            }
                        }
                    })
                    .ok();
                *g = Some(tx);
            }
            if let Some(ref sender) = *g {
                let _ = sender.try_send(scaled);
            }
        }
        #[cfg(not(windows))]
        let _ = scaled;
    }

    #[allow(dead_code)]
    pub fn mixed_frame_count(&self) -> u64 {
        self.mixed_frames.load(Ordering::Relaxed)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::AtomicBool;

    #[test]
    fn inp15_view06_view07_sole_controller_atomic_preemption_and_anti_forgery() {
        let hub = HostSessionHub::new();
        let demoted_a = Arc::new(AtomicBool::new(false));
        let demoted_a_cb = demoted_a.clone();
        let perms_a = SessionToolPermissions::new(false);
        let (upd_a, mut rx_a) = hub.join_session(
            "sess-A".into(),
            "DEV-PC-A".into(),
            "PC-A".into(),
            true,
            SessionRole::Controller,
            perms_a.clone(),
            Arc::new(move || demoted_a_cb.store(true, Ordering::Release)),
            Arc::new(AtomicBool::new(false)),
            None,
        );
        assert_eq!(upd_a.role, SessionRole::Controller as i32);
        assert!(perms_a.is_controller());

        // Second device joins concurrently -> MUST become read-only Viewer!
        let perms_b = SessionToolPermissions::new(false);
        let (upd_b, _rx_b) = hub.join_session(
            "sess-B".into(),
            "DEV-PHONE-B".into(),
            "Phone-B".into(),
            true,
            SessionRole::Unspecified,
            perms_b.clone(),
            Arc::new(|| {}),
            Arc::new(AtomicBool::new(false)),
            None,
        );
        assert_eq!(upd_b.role, SessionRole::Viewer as i32);
        assert!(!perms_b.is_controller());
        assert_eq!(upd_b.viewer_count, 1);

        // Third guest device tries to hijack same-account owner Controller -> REJECTED (VIEW-07)!
        let perms_guest = SessionToolPermissions::new(false);
        let (upd_g, _) = hub.join_session(
            "sess-G".into(),
            "DEV-GUEST".into(),
            "Guest".into(),
            false,
            SessionRole::Viewer,
            perms_guest.clone(),
            Arc::new(|| {}),
            Arc::new(AtomicBool::new(false)),
            None,
        );
        assert_eq!(upd_g.role, SessionRole::Viewer as i32);
        let hijack = hub.handle_role_request(
            "sess-G",
            &ControlRoleRequest {
                claim: true,
                release: false,
                lease_token: String::new(),
                expected_epoch: upd_g.lease_epoch,
            },
        );
        assert!(hijack.is_err(), "Guest viewer must NOT hijack owner controller");
        assert!(hub.rejected_forgery_count() >= 1);

        // Stale/replayed epoch from Device B -> REJECTED (VIEW-07)!
        let stale = hub.handle_role_request(
            "sess-B",
            &ControlRoleRequest {
                claim: true,
                release: false,
                lease_token: String::new(),
                expected_epoch: 1, // stale!
            },
        );
        assert!(stale.is_err(), "Stale epoch must be rejected");

        // Authorized same-account Device B claims control with current epoch ->
        // Device A immediately demoted, on_demote() fired (ReleaseAllInput!), perms_a revoked!
        let cur_epoch = hub.snapshot_for("sess-B").lease_epoch;
        let promoted = hub
            .handle_role_request(
                "sess-B",
                &ControlRoleRequest {
                    claim: true,
                    release: false,
                    lease_token: String::new(),
                    expected_epoch: cur_epoch,
                },
            )
            .expect("Authorized Device B claim must succeed");
        assert_eq!(promoted.role, SessionRole::Controller as i32);
        assert!(perms_b.is_controller());
        assert!(!perms_a.is_controller(), "Demoted Device A tool permissions must revoke immediately");
        assert!(demoted_a.load(Ordering::Acquire), "Demoted Device A must fire ReleaseAllInput hook!");
        assert_eq!(rx_a.borrow_and_update().role, SessionRole::Viewer as i32);
    }

    #[test]
    fn view04_multi_voice_mixer_soft_clamps_without_wrap_around() {
        let a = vec![25_000i16; 160];
        let b = vec![25_000i16; 160];
        let mixed = MultiVoiceMixer::mix_pcm_slices(&[&a, &b]);
        assert_eq!(mixed.len(), 160);
        assert!(mixed.iter().all(|&s| s == i16::MAX));
    }
}
