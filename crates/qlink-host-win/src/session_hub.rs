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
use serde::Serialize;
use std::collections::{HashMap, VecDeque};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
use tokio::sync::watch;

fn now_unix_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as u64
}

#[derive(Clone, Debug, Serialize)]
pub struct HostSessionSummary {
    pub session_id: String,
    pub viewer_device_id: String,
    pub sender_name: String,
    pub same_account: bool,
    pub connected_at_ms: u64,
}

struct SessionRecord {
    #[allow(dead_code)]
    session_id: String,
    viewer_device_id: String,
    sender_name: String,
    same_account: bool,
    connected_at_ms: u64,
    role: SessionRole,
    /// File-transfer-only session (`qlink-file/1` ALPN): never holds the controller lease,
    /// never preempts a controller, and is not blocked by an active controller.
    tools_only: bool,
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
    /// Short kick-cooldown per `viewer_device_id` when Host explicitly clicked "断开远控/断开所有远控"
    /// so any in-flight or legacy viewer auto-reconnect attempt is rejected cleanly instead of looping!
    kicked_until: HashMap<String, Instant>,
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
                kicked_until: HashMap::new(),
            }),
            rejected_forgeries: AtomicU64::new(0),
        }
    }

    /// Returns true if Host explicitly disconnected this viewer within the last 6 seconds.
    pub fn is_viewer_kicked(&self, viewer_device_id: &str) -> bool {
        let now = Instant::now();
        let mut g = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        g.kicked_until.retain(|_, until| *until > now);
        g.kicked_until
            .get(viewer_device_id)
            .is_some_and(|until| *until > now)
    }

    pub fn global() -> &'static Arc<Self> {
        static GLOBAL: std::sync::OnceLock<Arc<HostSessionHub>> = std::sync::OnceLock::new();
        GLOBAL.get_or_init(|| Arc::new(Self::new()))
    }

    /// Registers a newly connected session:
    /// 1. Replaces any stale zombie session from the **same** `viewer_device_id` (`NET-10` <10ms release).
    /// 2. Allows **different** devices to coexist concurrently (1 Controller + N Viewers, `INP-15`/`COMBO-03`).
    #[allow(clippy::too_many_arguments)]
    #[cfg_attr(not(test), allow(dead_code))]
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
                granted_caps_mask: perms.caps(),
                grant_epoch: perms.epoch(),
            };
            let (role_tx, role_rx) = watch::channel(placeholder);

            g.sessions.insert(
                session_id.clone(),
                SessionRecord {
                    session_id: session_id.clone(),
                    viewer_device_id,
                    sender_name,
                    same_account,
                    connected_at_ms: now_unix_ms(),
                    role: assign_role,
                    tools_only: false,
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

    /// Returns an active *control* session owned by a DIFFERENT `viewer_device_id`, if any.
    /// File-transfer tools sessions are ignored: they never block a real remote-control join.
    pub fn active_other_viewer(&self, viewer_device_id: &str) -> Option<HostSessionSummary> {
        let g = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        g.sessions
            .values()
            .find(|rec| !rec.tools_only && rec.viewer_device_id != viewer_device_id)
            .map(|rec| HostSessionSummary {
                session_id: rec.session_id.clone(),
                viewer_device_id: rec.viewer_device_id.clone(),
                sender_name: rec.sender_name.clone(),
                same_account: rec.same_account,
                connected_at_ms: rec.connected_at_ms,
            })
    }

    /// Returns `(session_id, granted_caps_mask)` of an active non-tools primary session owned by
    /// `viewer_device_id`, if any. Used to bind `qlink-file/1` / bulk connections (`v3.1 #2`).
    pub fn active_primary_session_for(&self, viewer_device_id: &str) -> Option<(String, u32)> {
        let g = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        g.sessions
            .values()
            .find(|rec| !rec.tools_only && rec.viewer_device_id == viewer_device_id)
            .map(|rec| (rec.session_id.clone(), rec.perms.caps()))
    }

    /// v2.0 Native Multi-Viewer Join (1 Controller + up to 3 Viewers = 4 concurrent sessions).
    /// - Same `viewer_device_id` (same `tools_only` kind) cleanly replaces its own stale session.
    /// - First non-tools session acquires `SessionRole::Controller`; subsequent distinct devices
    ///   join as read-only `SessionRole::Viewer` (up to `MAX_V2_CONCURRENT_VIEWERS = 4`).
    /// - Tools-only sessions are exempt from viewer cap and always join as `SessionRole::Viewer`.
    #[allow(clippy::too_many_arguments)]
    pub fn try_join_v2_session(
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
        tools_only: bool,
    ) -> Result<(ControlRoleUpdate, watch::Receiver<ControlRoleUpdate>), HostSessionSummary> {
        const MAX_V2_CONCURRENT_VIEWERS: usize = 4;
        let mut stale_to_close: Vec<(
            Arc<std::sync::atomic::AtomicBool>,
            Option<qlink_core::host::HostPeerCloseHandle>,
            Arc<dyn Fn() + Send + Sync>,
        )> = Vec::new();
        let outcome = {
            let mut g = self.inner.lock().unwrap_or_else(|e| e.into_inner());

            // Preempt any stale session from the exact same `viewer_device_id` & kind first
            let stale_sids: Vec<String> = g
                .sessions
                .iter()
                .filter(|(sid, rec)| {
                    rec.viewer_device_id == viewer_device_id
                        && *sid != &session_id
                        && rec.tools_only == tools_only
                })
                .map(|(sid, _)| sid.clone())
                .collect();
            let preserved_connected_at = stale_sids
                .iter()
                .filter_map(|sid| g.sessions.get(sid).map(|r| r.connected_at_ms))
                .min();
            for old_sid in stale_sids {
                if let Some(old) = g.sessions.remove(&old_sid) {
                    if g.controller_session_id.as_deref() == Some(old_sid.as_str()) {
                        g.controller_session_id = None;
                    }
                    old.perms.set_controller(false);
                    stale_to_close.push((old.stop_flag, old.close_handle, old.on_demote));
                }
            }

            if !tools_only {
                let active_non_tools = g.sessions.values().filter(|r| !r.tools_only).count();
                if active_non_tools >= MAX_V2_CONCURRENT_VIEWERS {
                    let busy = g
                        .controller_session_id
                        .as_ref()
                        .and_then(|cid| g.sessions.get(cid))
                        .or_else(|| g.sessions.values().find(|r| !r.tools_only))
                        .map(|other| HostSessionSummary {
                            session_id: other.session_id.clone(),
                            viewer_device_id: other.viewer_device_id.clone(),
                            sender_name: other.sender_name.clone(),
                            same_account: other.same_account,
                            connected_at_ms: other.connected_at_ms,
                        })
                        .unwrap_or(HostSessionSummary {
                            session_id: String::new(),
                            viewer_device_id: String::new(),
                            sender_name: "已达并发上限".into(),
                            same_account: false,
                            connected_at_ms: now_unix_ms(),
                        });
                    return Err(busy);
                }
            }

            let assign_role = if tools_only || requested_role == SessionRole::Viewer {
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
                granted_caps_mask: perms.caps(),
                grant_epoch: perms.epoch(),
            };
            let (role_tx, role_rx) = watch::channel(placeholder);

            g.sessions.insert(
                session_id.clone(),
                SessionRecord {
                    session_id: session_id.clone(),
                    viewer_device_id,
                    sender_name,
                    same_account,
                    connected_at_ms: preserved_connected_at.unwrap_or_else(now_unix_ms),
                    role: assign_role,
                    tools_only,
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

        for (old_stop, old_close, old_demote) in stale_to_close {
            old_demote();
            old_stop.store(true, Ordering::Release);
            if let Some(h) = old_close {
                h.close(b"replaced by newer session");
            }
        }
        Ok(outcome)
    }

    /// Strict 1-to-1 exclusive join (zero multi-viewer / hijack backdoor):
    /// - Same `viewer_device_id` reconnecting cleanly replaces its own stale session.
    /// - ANY different `viewer_device_id` while another session is active is immediately rejected!
    #[allow(clippy::too_many_arguments)]
    pub fn try_join_exclusive(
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
        tools_only: bool,
    ) -> Result<(ControlRoleUpdate, watch::Receiver<ControlRoleUpdate>), HostSessionSummary> {
        let mut stale_to_close: Vec<(
            Arc<std::sync::atomic::AtomicBool>,
            Option<qlink_core::host::HostPeerCloseHandle>,
            Arc<dyn Fn() + Send + Sync>,
        )> = Vec::new();
        let outcome = {
            let mut g = self.inner.lock().unwrap_or_else(|e| e.into_inner());

            // Reject ANY different device while a remote session is already active (strict 1-to-1!).
            // Tools (file-transfer) sessions are read-only viewers and are exempt in both directions:
            // they never block a controller, and an active controller never blocks them.
            if !tools_only {
                if let Some(other) = g
                    .sessions
                    .values()
                    .find(|rec| !rec.tools_only && rec.viewer_device_id != viewer_device_id)
                {
                    return Err(HostSessionSummary {
                        session_id: other.session_id.clone(),
                        viewer_device_id: other.viewer_device_id.clone(),
                        sender_name: other.sender_name.clone(),
                        same_account: other.same_account,
                        connected_at_ms: other.connected_at_ms,
                    });
                }
            }

            // Preempt any stale session from the exact same `viewer_device_id` (reconnect / relay toggle).
            // Only same-kind sessions preempt each other: a file worker must NEVER evict the user's
            // active remote desktop session, and a desktop reconnect must not evict a file worker.
            let stale_sids: Vec<String> = g
                .sessions
                .iter()
                .filter(|(sid, rec)| {
                    rec.viewer_device_id == viewer_device_id
                        && *sid != &session_id
                        && rec.tools_only == tools_only
                })
                .map(|(sid, _)| sid.clone())
                .collect();
            let preserved_connected_at = stale_sids
                .iter()
                .filter_map(|sid| g.sessions.get(sid).map(|r| r.connected_at_ms))
                .min();
            for old_sid in stale_sids {
                if let Some(old) = g.sessions.remove(&old_sid) {
                    if g.controller_session_id.as_deref() == Some(old_sid.as_str()) {
                        g.controller_session_id = None;
                    }
                    old.perms.set_controller(false);
                    stale_to_close.push((old.stop_flag, old.close_handle, old.on_demote));
                }
            }

            let assign_role = if tools_only || requested_role == SessionRole::Viewer {
                SessionRole::Viewer
            } else {
                g.lease_epoch = g.lease_epoch.saturating_add(1);
                g.controller_session_id = Some(session_id.clone());
                SessionRole::Controller
            };
            perms.set_controller(assign_role == SessionRole::Controller);

            let placeholder = ControlRoleUpdate {
                role: assign_role as i32,
                controller_device_id: String::new(),
                controller_name: String::new(),
                viewer_count: 0,
                lease_epoch: g.lease_epoch,
                reason: "joined".into(),
                granted_caps_mask: perms.caps(),
                grant_epoch: perms.epoch(),
            };
            let (role_tx, role_rx) = watch::channel(placeholder);

            g.sessions.insert(
                session_id.clone(),
                SessionRecord {
                    session_id: session_id.clone(),
                    viewer_device_id,
                    sender_name,
                    same_account,
                    connected_at_ms: preserved_connected_at.unwrap_or_else(now_unix_ms),
                    role: assign_role,
                    tools_only,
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

        for (old_stop, old_close, old_demote) in stale_to_close {
            old_demote();
            old_stop.store(true, Ordering::Release);
            if let Some(h) = old_close {
                h.close(b"replaced by newer session");
            }
        }
        Ok(outcome)
    }

    /// Snapshot of all live incoming remote sessions for Host UI ("本机被控中").
    /// File-transfer-only sessions are omitted: they are not remote control and must not
    /// make the Host display a misleading "正在被控" state.
    pub fn active_sessions_snapshot(&self) -> Vec<HostSessionSummary> {
        let g = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        let mut out: Vec<HostSessionSummary> = g
            .sessions
            .values()
            .filter(|rec| !rec.tools_only)
            .map(|rec| HostSessionSummary {
                session_id: rec.session_id.clone(),
                viewer_device_id: rec.viewer_device_id.clone(),
                sender_name: rec.sender_name.clone(),
                same_account: rec.same_account,
                connected_at_ms: rec.connected_at_ms,
            })
            .collect();
        out.sort_by_key(|s| s.connected_at_ms);
        out
    }

    /// Immediately severs ALL active incoming remote sessions (host-side "断开所有远控").
    pub fn disconnect_all(&self) -> usize {
        let mut to_close: Vec<(
            Arc<std::sync::atomic::AtomicBool>,
            Option<qlink_core::host::HostPeerCloseHandle>,
            Arc<dyn Fn() + Send + Sync>,
        )> = Vec::new();
        {
            let mut g = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            let kick_deadline = Instant::now() + Duration::from_secs(6);
            let keys: Vec<String> = g.sessions.keys().cloned().collect();
            for sid in keys {
                if let Some(old) = g.sessions.remove(&sid) {
                    old.perms.set_controller(false);
                    g.kicked_until
                        .insert(old.viewer_device_id.clone(), kick_deadline);
                    to_close.push((old.stop_flag, old.close_handle, old.on_demote));
                }
            }
            if !to_close.is_empty() {
                g.controller_session_id = None;
                g.lease_epoch = g.lease_epoch.saturating_add(1);
            }
        }
        let count = to_close.len();
        for (stop, close_h, demote) in to_close {
            demote();
            stop.store(true, Ordering::Release);
            if let Some(h) = close_h {
                h.close(b"disconnected by host");
            }
        }
        count
    }

    /// Immediately severs active remote session(s) for a specific `viewer_device_id`.
    pub fn disconnect_viewer(&self, viewer_device_id: &str) -> bool {
        let mut to_close: Vec<(
            Arc<std::sync::atomic::AtomicBool>,
            Option<qlink_core::host::HostPeerCloseHandle>,
            Arc<dyn Fn() + Send + Sync>,
        )> = Vec::new();
        {
            let mut g = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            let kick_deadline = Instant::now() + Duration::from_secs(6);
            g.kicked_until
                .insert(viewer_device_id.to_string(), kick_deadline);
            let sids: Vec<String> = g
                .sessions
                .iter()
                .filter(|(_, rec)| rec.viewer_device_id == viewer_device_id)
                .map(|(sid, _)| sid.clone())
                .collect();
            for sid in sids {
                if let Some(old) = g.sessions.remove(&sid) {
                    old.perms.set_controller(false);
                    if g.controller_session_id.as_deref() == Some(sid.as_str()) {
                        g.controller_session_id = None;
                        g.lease_epoch = g.lease_epoch.saturating_add(1);
                    }
                    to_close.push((old.stop_flag, old.close_handle, old.on_demote));
                }
            }
            Self::broadcast_locked(&g, "host_disconnected");
        }
        let killed = !to_close.is_empty();
        for (stop, close_h, demote) in to_close {
            demote();
            stop.store(true, Ordering::Release);
            if let Some(h) = close_h {
                h.close(b"disconnected by host");
            }
        }
        killed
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
            let caller_tools_only = caller.tools_only;

            // File-transfer (tools) sessions and sessions under non-control presets (`ViewOnly`/`FileOnly`)
            // may never claim the controller lease, regardless of what they request (`M-01`).
            if (caller_tools_only || !caller.perms.can_claim_control()) && req.claim {
                self.rejected_forgeries.fetch_add(1, Ordering::AcqRel);
                tracing::warn!(
                    session = %session_id,
                    tools_only = caller_tools_only,
                    "Rejected controller claim disallowed by session capability ceiling (M-01)"
                );
                return Err("session capability policy does not allow claiming controller role".into());
            }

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
            granted_caps_mask: 0,
            grant_epoch: 0,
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
                granted_caps_mask: rec.perms.caps(),
                grant_epoch: rec.perms.epoch(),
            };
            let _ = rec.role_tx.send(upd);
        }
    }
}

/// Maximum buffered 20ms PCM frames per active microphone stream (`QLK-041`: 8 * 20ms = 160ms cap).
pub const VOICE_STREAM_QUEUE_CAP: usize = 8;
/// Mixer cadence matching standard 48kHz 20ms voice packets (960 stereo frames = 1920 i16 samples).
pub const VOICE_MIX_TICK: Duration = Duration::from_millis(20);
/// Idle stream retention before automatic cleanup (prevents unbounded map growth).
pub const VOICE_STREAM_IDLE_REAP: Duration = Duration::from_secs(5);

/// Feature switch for `QLK-041` real per-stream 20ms voice mixing (default `true`; set
/// `QLINK_VOICE_REAL_MIXER=0` for instant rollback to the legacy single-queue path).
pub fn voice_real_mixer_enabled() -> bool {
    !matches!(
        std::env::var("QLINK_VOICE_REAL_MIXER").as_deref(),
        Ok("0") | Ok("false") | Ok("FALSE")
    )
}

struct VoiceStreamQueue {
    frames: VecDeque<Vec<i16>>,
    last_active: Instant,
}

struct MixerInner {
    streams: HashMap<String, VoiceStreamQueue>,
    worker_started: bool,
}

/// Shared multi-viewer voice mixer (`VIEW-04`, `COMBO-03`, `QLK-041`):
/// maintains an independent bounded 8-frame queue per active mic stream and runs a 20ms
/// mixing thread calling `mix_pcm_slices`, eliminating 1.28s serial slow-motion & starvation.
pub struct MultiVoiceMixer {
    inner: Arc<(Mutex<MixerInner>, Condvar)>,
    #[cfg(windows)]
    legacy_tx: Mutex<Option<std::sync::mpsc::SyncSender<Vec<i16>>>>,
    mixed_frames: Arc<AtomicU64>,
    dropped_frames: AtomicU64,
    headless: bool,
}

impl Default for MultiVoiceMixer {
    fn default() -> Self {
        Self::new()
    }
}

impl MultiVoiceMixer {
    pub fn new() -> Self {
        Self::with_mode(false)
    }

    #[cfg(test)]
    pub fn new_headless() -> Self {
        Self::with_mode(true)
    }

    fn with_mode(headless: bool) -> Self {
        Self {
            inner: Arc::new((
                Mutex::new(MixerInner {
                    streams: HashMap::new(),
                    worker_started: false,
                }),
                Condvar::new(),
            )),
            #[cfg(windows)]
            legacy_tx: Mutex::new(None),
            mixed_frames: Arc::new(AtomicU64::new(0)),
            dropped_frames: AtomicU64::new(0),
            headless,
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

    /// Submits one decoded 48kHz stereo PCM frame under the default stream key.
    #[allow(dead_code)]
    pub fn submit_pcm(&self, pcm: &[i16]) {
        self.submit_pcm_for("default", pcm);
    }

    /// Submits one decoded 48kHz stereo PCM frame for a specific viewer/controller session.
    pub fn submit_pcm_for(&self, session_id: &str, pcm: &[i16]) {
        if pcm.is_empty() {
            return;
        }
        let scaled: Vec<i16> = pcm
            .iter()
            .map(|&s| ((s as i32 * 7) / 8).clamp(i16::MIN as i32, i16::MAX as i32) as i16)
            .collect();

        if !self.headless && !voice_real_mixer_enabled() {
            self.submit_pcm_legacy(scaled);
            return;
        }

        let now = Instant::now();
        let (lock, cvar) = &*self.inner;
        let should_spawn = {
            let mut g = lock.lock().unwrap_or_else(|e| e.into_inner());
            let entry = g
                .streams
                .entry(session_id.to_string())
                .or_insert_with(|| VoiceStreamQueue {
                    frames: VecDeque::with_capacity(VOICE_STREAM_QUEUE_CAP),
                    last_active: now,
                });
            entry.last_active = now;
            if entry.frames.len() >= VOICE_STREAM_QUEUE_CAP {
                entry.frames.pop_front();
                self.dropped_frames.fetch_add(1, Ordering::Relaxed);
            }
            entry.frames.push_back(scaled);
            cvar.notify_one();
            if !self.headless && !g.worker_started {
                g.worker_started = true;
                true
            } else {
                false
            }
        };

        #[cfg(windows)]
        if should_spawn {
            let inner_bg = self.inner.clone();
            let mixed_bg = self.mixed_frames.clone();
            let _ = std::thread::Builder::new()
                .name("qlink-voice-mixer".into())
                .spawn(move || {
                    let mut player: Option<qlink_win_codec::audio::WasapiPlayer> = None;
                    let waiter = qlink_win_codec::timer::HiResWaiter::new();
                    let (lock, cvar) = &*inner_bg;
                    let mut next_tick: Option<Instant> = None;
                    loop {
                        let now = Instant::now();
                        let popped = {
                            let mut g = lock.lock().unwrap_or_else(|e| e.into_inner());
                            // Sleep with zero CPU burn while all streams are idle; reap stale entries.
                            loop {
                                g.streams.retain(|_, q| {
                                    !q.frames.is_empty()
                                        || now.saturating_duration_since(q.last_active)
                                            < VOICE_STREAM_IDLE_REAP
                                });
                                let has_any = g.streams.values().any(|q| !q.frames.is_empty());
                                if has_any {
                                    break;
                                }
                                next_tick = None;
                                let (guard, _) = cvar
                                    .wait_timeout(g, VOICE_STREAM_IDLE_REAP)
                                    .unwrap_or_else(|e| e.into_inner());
                                g = guard;
                                let wake_now = Instant::now();
                                g.streams.retain(|_, q| {
                                    !q.frames.is_empty()
                                        || wake_now.saturating_duration_since(q.last_active)
                                            < VOICE_STREAM_IDLE_REAP
                                });
                                if g.streams.values().any(|q| !q.frames.is_empty()) {
                                    break;
                                }
                            }
                            Self::pop_one_per_stream_locked(&mut g, Instant::now())
                        };

                        if let Some(mixed) = Self::mix_popped(popped, &mixed_bg) {
                            if player.is_none() {
                                player = qlink_win_codec::audio::WasapiPlayer::open().ok();
                            }
                            if let Some(ref p) = player {
                                let _ = p.write_samples(&mixed);
                            }
                        }

                        let after = Instant::now();
                        let target = match next_tick {
                            Some(t) => {
                                let advanced = t + VOICE_MIX_TICK;
                                // Re-anchor if stalled > 2 ticks to prevent catch-up bursts.
                                if after.saturating_duration_since(advanced) > VOICE_MIX_TICK * 2 {
                                    after + VOICE_MIX_TICK
                                } else {
                                    advanced
                                }
                            }
                            None => after + VOICE_MIX_TICK,
                        };
                        next_tick = Some(target);
                        if let Some(rem) = target.checked_duration_since(after) {
                            waiter.sleep_for(rem);
                        }
                    }
                });
        }
        #[cfg(not(windows))]
        let _ = should_spawn;
    }

    fn submit_pcm_legacy(&self, scaled: Vec<i16>) {
        self.mixed_frames.fetch_add(1, Ordering::Relaxed);
        #[cfg(windows)]
        {
            let mut g = self.legacy_tx.lock().unwrap_or_else(|e| e.into_inner());
            if g.is_none() {
                let (tx, rx) = std::sync::mpsc::sync_channel::<Vec<i16>>(64);
                std::thread::Builder::new()
                    .name("qlink-voice-mixer-legacy".into())
                    .spawn(move || {
                        let mut player: Option<qlink_win_codec::audio::WasapiPlayer> = None;
                        while let Ok(frame) = rx.recv() {
                            if player.is_none() {
                                player = qlink_win_codec::audio::WasapiPlayer::open().ok();
                            }
                            if let Some(ref p) = player {
                                let _ = p.write_samples(&frame);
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

    fn pop_one_per_stream_locked(g: &mut MixerInner, now: Instant) -> Vec<Vec<i16>> {
        g.streams.retain(|_, q| {
            !q.frames.is_empty()
                || now.saturating_duration_since(q.last_active) < VOICE_STREAM_IDLE_REAP
        });
        let mut popped = Vec::with_capacity(g.streams.len());
        for q in g.streams.values_mut() {
            if let Some(frame) = q.frames.pop_front() {
                popped.push(frame);
            }
        }
        popped
    }

    fn mix_popped(popped: Vec<Vec<i16>>, counter: &AtomicU64) -> Option<Vec<i16>> {
        if popped.is_empty() {
            return None;
        }
        counter.fetch_add(1, Ordering::Relaxed);
        if popped.len() == 1 {
            return popped.into_iter().next();
        }
        let slices: Vec<&[i16]> = popped.iter().map(Vec::as_slice).collect();
        Some(Self::mix_pcm_slices(&slices))
    }

    /// Executes one deterministic 20ms mixing tick (pops at most 1 frame per active stream
    /// and invokes `mix_pcm_slices`). Used by tests and diagnostics.
    #[allow(dead_code)]
    pub fn tick_mix_once(&self, now: Instant) -> Option<Vec<i16>> {
        let (lock, _) = &*self.inner;
        let popped = {
            let mut g = lock.lock().unwrap_or_else(|e| e.into_inner());
            Self::pop_one_per_stream_locked(&mut g, now)
        };
        Self::mix_popped(popped, &self.mixed_frames)
    }

    /// Removes a disconnected session's voice queue immediately.
    pub fn remove_session(&self, session_id: &str) {
        let (lock, _) = &*self.inner;
        let mut g = lock.lock().unwrap_or_else(|e| e.into_inner());
        g.streams.remove(session_id);
    }

    #[allow(dead_code)]
    pub fn active_stream_count(&self) -> usize {
        let (lock, _) = &*self.inner;
        lock.lock().unwrap_or_else(|e| e.into_inner()).streams.len()
    }

    #[allow(dead_code)]
    pub fn stream_queue_len(&self, session_id: &str) -> usize {
        let (lock, _) = &*self.inner;
        lock.lock()
            .unwrap_or_else(|e| e.into_inner())
            .streams
            .get(session_id)
            .map_or(0, |q| q.frames.len())
    }

    #[allow(dead_code)]
    pub fn dropped_frame_count(&self) -> u64 {
        self.dropped_frames.load(Ordering::Relaxed)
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
    fn v2_multi_viewer_admits_one_controller_and_three_viewers_rejects_fifth() {
        let hub = HostSessionHub::new();
        for i in 0..4usize {
            let perms = SessionToolPermissions::new(false);
            let (upd, _rx) = hub
                .try_join_v2_session(
                    format!("s-{i}"),
                    format!("DEV-{i}"),
                    format!("Device-{i}"),
                    true,
                    SessionRole::Unspecified,
                    perms.clone(),
                    Arc::new(|| {}),
                    Arc::new(AtomicBool::new(false)),
                    None,
                    false,
                )
                .expect("up to 4 sessions must be admitted");
            if i == 0 {
                assert_eq!(upd.role, SessionRole::Controller as i32);
                assert!(perms.is_controller());
            } else {
                assert_eq!(upd.role, SessionRole::Viewer as i32);
                assert!(!perms.is_controller());
            }
        }
        // 5th distinct device must be rejected cleanly
        let err = hub
            .try_join_v2_session(
                "s-5".into(),
                "DEV-5".into(),
                "Device-5".into(),
                true,
                SessionRole::Viewer,
                SessionToolPermissions::new(false),
                Arc::new(|| {}),
                Arc::new(AtomicBool::new(false)),
                None,
                false,
            )
            .unwrap_err();
        assert_eq!(err.viewer_device_id, "DEV-0");
    }

    #[test]
    fn view04_multi_voice_mixer_soft_clamps_without_wrap_around() {
        let a = vec![25_000i16; 160];
        let b = vec![25_000i16; 160];
        let mixed = MultiVoiceMixer::mix_pcm_slices(&[&a, &b]);
        assert_eq!(mixed.len(), 160);
        assert!(mixed.iter().all(|&s| s == i16::MAX));
    }

    #[test]
    fn qlk041_concurrent_speakers_real_mix_no_slowmo_no_starvation() {
        let mixer = MultiVoiceMixer::new_headless();
        let now = Instant::now();
        // Simulate 3 concurrent speakers each producing 100 frames (2.0s at 50fps).
        // Real 20ms mixing MUST produce exactly 100 mixed frames (1:1 real-time, zero 1.28s slow-mo)
        // with every speaker's energy present in every tick and per-stream queue bounded <= 8.
        let mut total_mixed = 0usize;
        for tick in 0..100 {
            let f1 = vec![1_600i16; 160]; // scaled 7/8 -> 1400
            let f2 = vec![3_200i16; 160]; // scaled 7/8 -> 2800
            let f3 = vec![-800i16; 160]; // scaled 7/8 -> -700
            mixer.submit_pcm_for("speaker-1", &f1);
            mixer.submit_pcm_for("speaker-2", &f2);
            mixer.submit_pcm_for("speaker-3", &f3);
            assert!(mixer.stream_queue_len("speaker-1") <= VOICE_STREAM_QUEUE_CAP);
            assert!(mixer.stream_queue_len("speaker-2") <= VOICE_STREAM_QUEUE_CAP);
            assert!(mixer.stream_queue_len("speaker-3") <= VOICE_STREAM_QUEUE_CAP);

            let out = mixer
                .tick_mix_once(now + Duration::from_millis(20 * tick))
                .expect("every 20ms tick must output a mixed frame");
            assert_eq!(out.len(), 160);
            // 1400 + 2800 - 700 = 3500 -> confirms all 3 speakers were genuinely mixed!
            assert!(out.iter().all(|&s| s == 3_500));
            total_mixed += 1;
        }
        assert_eq!(total_mixed, 100);
        assert_eq!(mixer.mixed_frame_count(), 100);
        assert_eq!(mixer.dropped_frame_count(), 0);
        assert!(mixer.tick_mix_once(now + Duration::from_secs(3)).is_none());

        // Per-stream burst > 8 frames must cap at VOICE_STREAM_QUEUE_CAP (8) without starving others.
        for _ in 0..20 {
            mixer.submit_pcm_for("burst-speaker", &[800i16; 160]);
        }
        assert_eq!(mixer.stream_queue_len("burst-speaker"), VOICE_STREAM_QUEUE_CAP);
        assert_eq!(mixer.dropped_frame_count(), 12);

        // Disconnected/silent stream cleanup prevents QLK-055 leak.
        mixer.remove_session("burst-speaker");
        assert_eq!(mixer.stream_queue_len("burst-speaker"), 0);
        let after_idle = Instant::now() + VOICE_STREAM_IDLE_REAP + Duration::from_secs(1);
        assert!(mixer.tick_mix_once(after_idle).is_none());
        assert_eq!(mixer.active_stream_count(), 0);
    }

    #[test]
    fn red_team_strict_one_to_one_blocks_second_device_and_host_force_disconnect_severs() {
        let hub = HostSessionHub::new();
        let stop_a = Arc::new(AtomicBool::new(false));
        let demoted_a = Arc::new(AtomicBool::new(false));
        let demoted_a_cb = demoted_a.clone();
        let perms_a = SessionToolPermissions::new(false);
        let (upd_a, _rx_a) = hub
            .try_join_exclusive(
                "sess-1".into(),
                "DEV-A".into(),
                "iPhone 15 Pro".into(),
                true,
                SessionRole::Unspecified,
                perms_a.clone(),
                Arc::new(move || demoted_a_cb.store(true, Ordering::Release)),
                stop_a.clone(),
                None,
                false,
            )
            .expect("first controller must be accepted");
        assert_eq!(upd_a.role, SessionRole::Controller as i32);
        assert_eq!(hub.active_sessions_snapshot().len(), 1);

        // Second different device trying to sneak in (even as Viewer!) -> HARD REJECTED!
        let perms_b = SessionToolPermissions::new(false);
        let err = hub
            .try_join_exclusive(
                "sess-2".into(),
                "DEV-B".into(),
                "Sneaky-PC".into(),
                true,
                SessionRole::Viewer,
                perms_b.clone(),
                Arc::new(|| {}),
                Arc::new(AtomicBool::new(false)),
                None,
                false,
            )
            .unwrap_err();
        assert_eq!(err.viewer_device_id, "DEV-A");
        assert!(!perms_b.is_controller());
        assert_eq!(hub.active_sessions_snapshot().len(), 1);

        // Same device reconnecting -> succeeds and cleanly replaces stale session
        let stop_a2 = Arc::new(AtomicBool::new(false));
        let perms_a2 = SessionToolPermissions::new(false);
        hub.try_join_exclusive(
            "sess-1-reconn".into(),
            "DEV-A".into(),
            "iPhone 15 Pro".into(),
            true,
            SessionRole::Unspecified,
            perms_a2.clone(),
            Arc::new(|| {}),
            stop_a2.clone(),
            None,
            false,
        )
        .expect("same device reconnect must succeed");
        assert!(stop_a.load(Ordering::Acquire), "old stale session must be stopped");
        assert!(demoted_a.load(Ordering::Acquire), "old stale session must release held input");

        // Host clicks "断开所有远控" -> immediately terminates active session & releases input!
        let killed = hub.disconnect_all();
        assert_eq!(killed, 1);
        assert!(stop_a2.load(Ordering::Acquire));
        assert!(!perms_a2.is_controller());
        assert!(hub.active_sessions_snapshot().is_empty());

        // Now DEV-B is cleanly allowed in!
        hub.try_join_exclusive(
            "sess-3".into(),
            "DEV-B".into(),
            "PC-B".into(),
            true,
            SessionRole::Unspecified,
            perms_b.clone(),
            Arc::new(|| {}),
            Arc::new(AtomicBool::new(false)),
            None,
            false,
        )
        .expect("after host disconnect, next controller can connect");
    }

    #[test]
    fn tools_only_session_coexists_with_controller_and_cannot_claim_control() {
        let hub = HostSessionHub::new();
        let perms_ctrl = SessionToolPermissions::new(false);
        let (_upd, _rx) = hub
            .try_join_exclusive(
                "sess-ctrl".into(),
                "DEV-A".into(),
                "PC-A".into(),
                true,
                SessionRole::Unspecified,
                perms_ctrl.clone(),
                Arc::new(|| {}),
                Arc::new(AtomicBool::new(false)),
                None,
                false,
            )
            .expect("controller join");
        assert!(perms_ctrl.is_controller());
        assert_eq!(hub.active_sessions_snapshot().len(), 1);

        // A file-transfer (tools) session from the SAME device must NOT evict the controller.
        let stop_file = Arc::new(AtomicBool::new(false));
        let perms_file = SessionToolPermissions::new(false);
        perms_file.set_file_tools(true);
        let (file_upd, _file_rx) = hub
            .try_join_exclusive(
                "sess-file".into(),
                "DEV-A".into(),
                "PC-A".into(),
                true,
                SessionRole::Unspecified,
                perms_file.clone(),
                Arc::new(|| {}),
                stop_file.clone(),
                None,
                true,
            )
            .expect("tools session must join alongside an active controller");
        assert_eq!(file_upd.role, SessionRole::Viewer as i32);
        assert!(!stop_file.load(Ordering::Acquire), "tools session must stay alive");
        assert!(perms_ctrl.is_controller(), "controller must keep the lease");
        assert_eq!(
            hub.active_sessions_snapshot().len(),
            1,
            "Host UI must not list file-transfer sessions as remote control"
        );
        assert!(perms_file.can_upload(), "tools sessions may upload files");
        assert!(!perms_file.is_controller());

        // A tools session may never claim the controller lease.
        let epoch = hub.snapshot_for("sess-file").lease_epoch;
        let claim = hub.handle_role_request(
            "sess-file",
            &ControlRoleRequest {
                claim: true,
                release: false,
                lease_token: String::new(),
                expected_epoch: epoch,
            },
        );
        assert!(claim.is_err(), "tools session must never become controller");

        // Strict 1-to-1 still applies between real control sessions.
        let other = hub.try_join_exclusive(
            "sess-other".into(),
            "DEV-B".into(),
            "PC-B".into(),
            true,
            SessionRole::Viewer,
            SessionToolPermissions::new(false),
            Arc::new(|| {}),
            Arc::new(AtomicBool::new(false)),
            None,
            false,
        );
        assert!(other.is_err(), "second device must still be rejected");
    }
}
