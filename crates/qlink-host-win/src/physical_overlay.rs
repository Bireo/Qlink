//! Host Physical-Screen Annotation & Message Popup Overlay Engine (`VIEW-01/02/05/08/09/10/11/12`, `DESK-08`).
//!
//! Confirmed Product Rules strictly enforced here:
//! 1. **Physical Screen Visibility**: Annotations and Message Popups render on native Win32 layered
//!    topmost windows on the Host's REAL physical monitor(s) so desk bystanders see them with the naked eye.
//! 2. **Zero Input Interference & Zero Focus Steal (`VIEW-09`)**:
//!    - Annotation HWND: `WS_EX_LAYERED | WS_EX_TRANSPARENT | WS_EX_TOPMOST | WS_EX_NOACTIVATE | WS_EX_TOOLWINDOW`
//!      -> 100% click-through & keyboard-through, never in taskbar, never in Alt+Tab.
//!    - Popup Toast HWND: `WS_EX_LAYERED | WS_EX_TOPMOST | WS_EX_NOACTIVATE | WS_EX_TOOLWINDOW` +
//!      `WM_MOUSEACTIVATE => MA_NOACTIVATE` -> desk user can click `[×]` to dismiss, NEVER steals foreground focus!
//! 3. **Content Safety & Anti-Phishing (`VIEW-05`)**:
//!    - Pure plain text only (strips control chars & BiDi RTL override chars `\u{202A}..\u{202E}` / `\u{2066}..\u{2069}`),
//!      zero HTML/script/command execution, mandatory `"来自 {sender_name}"` identity header, rate-limited & coalesced!
//! 4. **Privacy Screen Linkage with 60s Deferred Popup TTL (`VIEW-11`)**:
//!    - Enabling Privacy Screen IMMEDIATELY hides all active annotations & popups on the physical screen.
//!    - During Privacy Screen: incoming **annotations are dropped immediately** (never replayed on exit);
//!      incoming **popups are buffered with a strict 60-second TTL** (`PRIVACY_POPUP_TTL = 60s`).
//!    - On Privacy Screen exit (remote off OR physical `Ctrl+Alt+Shift+P`): popups older than 60s are
//!      discarded; valid popups `< 60s` are re-displayed cleanly under normal rate-limit/coalescing rules!
//! 5. **Zero-Residue Cleanup (`VIEW-12`)**:
//!    - Session disconnect clears sender strokes immediately; process crash/kill destroys all HWNDs in kernel!

use qlink_proto::control::{AnnotationEvent, AnnotationOp, MessagePopup, MessagePopupAck};
use std::collections::{HashMap, VecDeque};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

/// Confirmed product rule (`VIEW-11`): Popups received during Privacy Screen remain eligible for
/// deferred display upon exiting Privacy Screen for exactly 60 seconds; older popups are dropped.
pub const PRIVACY_POPUP_TTL: Duration = Duration::from_secs(60);

const MAX_ACTIVE_STROKES: usize = 512;
const MAX_POINTS_PER_STROKE: usize = 256;
const MAX_VISIBLE_POPUPS: usize = 3;
const MAX_DEFERRED_POPUPS: usize = 64;
const MAX_POPUP_TEXT_CHARS: usize = 280;
const POPUP_AUTO_DISMISS: Duration = Duration::from_secs(12);
const POPUP_RATE_WINDOW: Duration = Duration::from_millis(500);

#[derive(Clone, Debug)]
#[allow(dead_code)]
pub struct ActiveStroke {
    pub sender_id: String,
    pub display_index: u32,
    pub stroke_id: u64,
    pub color_argb: u32,
    pub thickness: f32,
    /// Normalized `[0.0, 1.0]` monitor points.
    pub points: Vec<(f32, f32)>,
    pub created_at: Instant,
    pub expires_at: Option<Instant>,
}

#[derive(Clone, Debug)]
#[allow(dead_code)]
pub struct VisiblePopup {
    pub message_id: u64,
    pub sender_id: String,
    pub sender_label: String,
    pub text: String,
    pub display_index: u32,
    pub coalesced_count: u32,
    pub shown_at: Instant,
    pub expires_at: Instant,
}

#[derive(Clone, Debug)]
struct DeferredPopup {
    popup: MessagePopup,
    sanitized_sender: String,
    sanitized_text: String,
    received_at: Instant,
}

#[derive(Clone, Debug, Default)]
#[allow(dead_code)]
pub struct OverlayStats {
    pub strokes_accepted: u64,
    pub strokes_dropped_privacy: u64,
    pub strokes_evicted_cap: u64,
    pub popups_displayed: u64,
    pub popups_coalesced: u64,
    pub popups_deferred_privacy: u64,
    pub popups_replayed_after_privacy: u64,
    pub popups_expired_in_privacy: u64,
    pub active_stroke_count: usize,
    pub visible_popup_count: usize,
    pub deferred_popup_count: usize,
    pub privacy_active: bool,
}

/// Sanitizes untrusted remote text for pure-text physical display (`VIEW-05`):
/// removes ASCII control characters (except space), BiDi/RTL spoofing overrides, and caps length.
pub fn sanitize_plain_text(input: &str, max_chars: usize) -> String {
    let mut out = String::with_capacity(input.len().min(max_chars * 4));
    let mut count = 0usize;
    for ch in input.chars() {
        if count >= max_chars {
            out.push('…');
            break;
        }
        // Strip BiDi/RTL override & isolate controls (anti-spoofing) + control chars
        let code = ch as u32;
        if matches!(
            code,
            0x0000..=0x0008
                | 0x000B..=0x001F
                | 0x007F..=0x009F
                | 0x200E..=0x200F
                | 0x202A..=0x202E
                | 0x2066..=0x2069
                | 0xFEFF
        ) {
            continue;
        }
        if ch == '\n' || ch == '\r' || ch == '\t' {
            out.push(' ');
        } else {
            out.push(ch);
        }
        count += 1;
    }
    out.trim().to_string()
}

/// Maps normalized `[0.0, 1.0]` annotation coordinates to physical pixel coordinates on `monitor_rect`.
#[inline]
pub fn map_normalized_to_monitor(
    nx: f32,
    ny: f32,
    monitor_rect: (i32, i32, u32, u32),
) -> (i32, i32) {
    let cx = if nx.is_finite() { nx.clamp(0.0, 1.0) } else { 0.0 };
    let cy = if ny.is_finite() { ny.clamp(0.0, 1.0) } else { 0.0 };
    let px = monitor_rect.0 + (cx * (monitor_rect.2.saturating_sub(1)) as f32).round() as i32;
    let py = monitor_rect.1 + (cy * (monitor_rect.3.saturating_sub(1)) as f32).round() as i32;
    (px, py)
}

/// Computes a popup toast rectangle strictly clamped inside `monitor_rect` (`VIEW-08`: never off-screen!).
pub fn compute_popup_rect_in_monitor(
    monitor_rect: (i32, i32, u32, u32),
    slot_index: usize,
) -> (i32, i32, i32, i32) {
    let (mx, my, mw, mh) = monitor_rect;
    let toast_w = 380i32.min((mw as i32 - 32).max(160));
    let toast_h = 96i32.min((mh as i32 - 32).max(64));
    let margin = 20i32;
    let gap = 12i32;
    let x = (mx + mw as i32 - toast_w - margin).max(mx + 8);
    let y = (my + margin + (slot_index as i32) * (toast_h + gap))
        .min(my + mh as i32 - toast_h - 8)
        .max(my + 8);
    (x, y, toast_w, toast_h)
}

/// Pure-Rust deterministic core for physical-screen annotations, popups, rate limits, and 60s privacy deferral.
pub struct OverlayCore {
    privacy_active: bool,
    strokes: VecDeque<ActiveStroke>,
    visible_popups: VecDeque<VisiblePopup>,
    deferred_popups: VecDeque<DeferredPopup>,
    last_popup_by_sender: HashMap<String, Instant>,
    stats: OverlayStats,
}

impl Default for OverlayCore {
    fn default() -> Self {
        Self::new()
    }
}

impl OverlayCore {
    pub fn new() -> Self {
        Self {
            privacy_active: false,
            strokes: VecDeque::with_capacity(64),
            visible_popups: VecDeque::with_capacity(MAX_VISIBLE_POPUPS),
            deferred_popups: VecDeque::with_capacity(16),
            last_popup_by_sender: HashMap::new(),
            stats: OverlayStats::default(),
        }
    }

    pub fn set_privacy_active(&mut self, active: bool, now: Instant) -> bool {
        if self.privacy_active == active {
            return false;
        }
        self.privacy_active = active;
        self.stats.privacy_active = active;
        if active {
            // VIEW-11: Immediately hide/drop existing annotations & hide visible popups!
            self.strokes.clear();
            self.visible_popups.clear();
            true
        } else {
            // VIEW-11: Exiting privacy screen -> replay ONLY popups received within the last 60 seconds!
            // Annotations received during privacy were already dropped and NEVER replayed.
            let pending: Vec<DeferredPopup> = self.deferred_popups.drain(..).collect();
            let mut replayed_any = false;
            for item in pending {
                if now.saturating_duration_since(item.received_at) > PRIVACY_POPUP_TTL {
                    self.stats.popups_expired_in_privacy += 1;
                    continue;
                }
                self.push_visible_popup_internal(
                    item.popup.message_id,
                    &item.popup.sender_id,
                    item.sanitized_sender,
                    item.sanitized_text,
                    item.popup.display_index,
                    now,
                );
                self.stats.popups_replayed_after_privacy += 1;
                replayed_any = true;
            }
            replayed_any
        }
    }

    pub fn handle_annotation(&mut self, ev: &AnnotationEvent, now: Instant) -> bool {
        self.prune_expired(now);
        if self.privacy_active {
            // VIEW-11: Drop annotations immediately during privacy screen; never buffer/replay!
            self.stats.strokes_dropped_privacy += 1;
            return false;
        }
        let op = AnnotationOp::try_from(ev.op).unwrap_or(AnnotationOp::Unspecified);
        match op {
            AnnotationOp::Stroke => {
                if ev.points.is_empty() {
                    return false;
                }
                let pts: Vec<(f32, f32)> = ev
                    .points
                    .iter()
                    .take(MAX_POINTS_PER_STROKE)
                    .map(|p| {
                        (
                            if p.x.is_finite() { p.x.clamp(0.0, 1.0) } else { 0.0 },
                            if p.y.is_finite() { p.y.clamp(0.0, 1.0) } else { 0.0 },
                        )
                    })
                    .collect();
                let thickness = if ev.thickness.is_finite() {
                    ev.thickness.clamp(1.0, 24.0)
                } else {
                    3.0
                };
                let color = if ev.color_argb == 0 {
                    0xFFFF3B30
                } else {
                    ev.color_argb
                };
                let expires_at = if ev.ttl_ms > 0 {
                    Some(now + Duration::from_millis(u64::from(ev.ttl_ms.min(600_000))))
                } else {
                    None
                };

                // Update existing stroke if same `(sender_id, stroke_id)` (incremental drawing), else push new
                if let Some(existing) = self
                    .strokes
                    .iter_mut()
                    .rev()
                    .find(|s| s.sender_id == ev.sender_id && s.stroke_id == ev.stroke_id)
                {
                    let is_cumulative_prefix = !existing.points.is_empty()
                        && pts.len() >= existing.points.len()
                        && existing
                            .points
                            .iter()
                            .zip(pts.iter())
                            .all(|(a, b)| (a.0 - b.0).abs() < 1e-5 && (a.1 - b.1).abs() < 1e-5);
                    if is_cumulative_prefix {
                        existing.points = pts.into_iter().take(MAX_POINTS_PER_STROKE).collect();
                    } else {
                        let space = MAX_POINTS_PER_STROKE.saturating_sub(existing.points.len());
                        existing.points.extend(pts.into_iter().take(space));
                    }
                    existing.expires_at = expires_at;
                } else {
                    while self.strokes.len() >= MAX_ACTIVE_STROKES {
                        self.strokes.pop_front();
                        self.stats.strokes_evicted_cap += 1;
                    }
                    self.strokes.push_back(ActiveStroke {
                        sender_id: ev.sender_id.clone(),
                        display_index: ev.display_index,
                        stroke_id: ev.stroke_id,
                        color_argb: color,
                        thickness,
                        points: pts,
                        created_at: now,
                        expires_at,
                    });
                }
                self.stats.strokes_accepted += 1;
                true
            }
            AnnotationOp::Undo => {
                if let Some(pos) = self
                    .strokes
                    .iter()
                    .rposition(|s| s.sender_id == ev.sender_id)
                {
                    self.strokes.remove(pos);
                    return true;
                }
                false
            }
            AnnotationOp::ClearSender => {
                let before = self.strokes.len();
                self.strokes.retain(|s| s.sender_id != ev.sender_id);
                self.strokes.len() != before
            }
            AnnotationOp::ClearAll => {
                let had = !self.strokes.is_empty();
                self.strokes.clear();
                had
            }
            AnnotationOp::Unspecified => false,
        }
    }

    pub fn handle_popup(&mut self, popup: &MessagePopup, now: Instant) -> MessagePopupAck {
        self.prune_expired(now);
        let text = sanitize_plain_text(&popup.text, MAX_POPUP_TEXT_CHARS);
        if text.is_empty() {
            return MessagePopupAck {
                message_id: popup.message_id,
                displayed: false,
                deferred_privacy: false,
                reason: "empty popup text rejected".into(),
            };
        }
        let sender_name = sanitize_plain_text(&popup.sender_name, 48);
        let sender_id = sanitize_plain_text(&popup.sender_id, 48);
        let sender_label = if sender_name.is_empty() {
            if sender_id.is_empty() {
                "来自 远程观看者".to_string()
            } else {
                format!("来自 {sender_id}")
            }
        } else if sender_id.is_empty() {
            format!("来自 {sender_name}")
        } else {
            format!("来自 {sender_name} ({sender_id})")
        };

        if self.privacy_active {
            // VIEW-11: Hold in 60s deferred buffer while privacy screen is ON
            if self.deferred_popups.len() >= MAX_DEFERRED_POPUPS {
                self.deferred_popups.pop_front();
            }
            self.deferred_popups.push_back(DeferredPopup {
                popup: popup.clone(),
                sanitized_sender: sender_label,
                sanitized_text: text,
                received_at: now,
            });
            self.stats.popups_deferred_privacy += 1;
            return MessagePopupAck {
                message_id: popup.message_id,
                displayed: false,
                deferred_privacy: true,
                reason: "deferred while privacy screen active (60s TTL)".into(),
            };
        }

        self.push_visible_popup_internal(
            popup.message_id,
            &popup.sender_id,
            sender_label,
            text,
            popup.display_index,
            now,
        );
        MessagePopupAck {
            message_id: popup.message_id,
            displayed: true,
            deferred_privacy: false,
            reason: "displayed on physical screen".into(),
        }
    }

    fn push_visible_popup_internal(
        &mut self,
        message_id: u64,
        sender_id: &str,
        sender_label: String,
        text: String,
        display_index: u32,
        now: Instant,
    ) {
        // Rate-limit & coalesce rapid popup floods from the same sender (`VIEW-05`)
        let is_flood = self
            .last_popup_by_sender
            .get(sender_id)
            .is_some_and(|t| now.saturating_duration_since(*t) < POPUP_RATE_WINDOW);
        self.last_popup_by_sender.insert(sender_id.to_string(), now);

        if is_flood {
            if let Some(existing) = self
                .visible_popups
                .iter_mut()
                .rev()
                .find(|p| p.sender_id == sender_id)
            {
                existing.text = text;
                existing.message_id = message_id;
                existing.coalesced_count = existing.coalesced_count.saturating_add(1);
                existing.expires_at = now + POPUP_AUTO_DISMISS;
                self.stats.popups_coalesced += 1;
                return;
            }
        }
        while self.visible_popups.len() >= MAX_VISIBLE_POPUPS {
            self.visible_popups.pop_front();
        }
        self.visible_popups.push_back(VisiblePopup {
            message_id,
            sender_id: sender_id.to_string(),
            sender_label,
            text,
            display_index,
            coalesced_count: 0,
            shown_at: now,
            expires_at: now + POPUP_AUTO_DISMISS,
        });
        self.stats.popups_displayed += 1;
    }

    /// Dismisses a popup manually clicked by the desk user (`VIEW-05`).
    pub fn dismiss_popup(&mut self, message_id: u64) -> bool {
        let before = self.visible_popups.len();
        self.visible_popups.retain(|p| p.message_id != message_id);
        self.visible_popups.len() != before
    }

    /// Clears all annotations & popups owned by a disconnected sender (`VIEW-12`).
    pub fn clear_sender(&mut self, sender_id: &str) -> bool {
        let s_before = self.strokes.len();
        let p_before = self.visible_popups.len();
        self.strokes.retain(|s| s.sender_id != sender_id);
        self.visible_popups.retain(|p| p.sender_id != sender_id);
        self.deferred_popups
            .retain(|d| d.popup.sender_id != sender_id);
        self.last_popup_by_sender.remove(sender_id);
        self.strokes.len() != s_before || self.visible_popups.len() != p_before
    }

    #[allow(dead_code)]
    pub fn clear_all(&mut self) {
        self.strokes.clear();
        self.visible_popups.clear();
        self.deferred_popups.clear();
    }

    pub fn prune_expired(&mut self, now: Instant) -> bool {
        let s_before = self.strokes.len();
        let p_before = self.visible_popups.len();
        self.strokes
            .retain(|s| s.expires_at.is_none_or(|exp| now < exp));
        self.visible_popups.retain(|p| now < p.expires_at);
        while let Some(front) = self.deferred_popups.front() {
            if now.saturating_duration_since(front.received_at) > PRIVACY_POPUP_TTL {
                self.deferred_popups.pop_front();
                self.stats.popups_expired_in_privacy += 1;
            } else {
                break;
            }
        }
        self.strokes.len() != s_before || self.visible_popups.len() != p_before
    }

    pub fn strokes(&self) -> &VecDeque<ActiveStroke> {
        &self.strokes
    }

    pub fn visible_popups(&self) -> &VecDeque<VisiblePopup> {
        &self.visible_popups
    }

    #[allow(dead_code)]
    pub fn stats(&self) -> OverlayStats {
        let mut st = self.stats.clone();
        st.active_stroke_count = self.strokes.len();
        st.visible_popup_count = self.visible_popups.len();
        st.deferred_popup_count = self.deferred_popups.len();
        st.privacy_active = self.privacy_active;
        st
    }
}

/// Process-wide Host Physical Overlay Manager coordinating `OverlayCore` with real Win32 HWNDs.
pub struct PhysicalOverlayManager {
    core: Arc<Mutex<OverlayCore>>,
    #[cfg(windows)]
    win_notifier: Mutex<Option<isize>>,
}

impl PhysicalOverlayManager {
    pub fn new() -> Arc<Self> {
        let mgr = Arc::new(Self {
            core: Arc::new(Mutex::new(OverlayCore::new())),
            #[cfg(windows)]
            win_notifier: Mutex::new(None),
        });
        #[cfg(windows)]
        mgr.ensure_win32_thread();
        mgr
    }

    pub fn set_privacy_active(&self, active: bool) {
        let changed = {
            let mut g = self.core.lock().unwrap_or_else(|e| e.into_inner());
            g.set_privacy_active(active, Instant::now())
        };
        if changed || active {
            self.trigger_repaint();
        }
    }

    pub fn handle_annotation(&self, ev: &AnnotationEvent) {
        let changed = {
            let mut g = self.core.lock().unwrap_or_else(|e| e.into_inner());
            g.handle_annotation(ev, Instant::now())
        };
        if changed {
            self.trigger_repaint();
        }
    }

    pub fn handle_popup(&self, popup: &MessagePopup) -> MessagePopupAck {
        let ack = {
            let mut g = self.core.lock().unwrap_or_else(|e| e.into_inner());
            g.handle_popup(popup, Instant::now())
        };
        if ack.displayed {
            self.trigger_repaint();
        }
        ack
    }

    pub fn clear_sender(&self, sender_id: &str) {
        let changed = {
            let mut g = self.core.lock().unwrap_or_else(|e| e.into_inner());
            g.clear_sender(sender_id)
        };
        if changed {
            self.trigger_repaint();
        }
    }

    #[allow(dead_code)]
    pub fn stats(&self) -> OverlayStats {
        let mut g = self.core.lock().unwrap_or_else(|e| e.into_inner());
        g.prune_expired(Instant::now());
        g.stats()
    }

    #[cfg(windows)]
    fn ensure_win32_thread(self: &Arc<Self>) {
        let core = self.core.clone();
        let (tx, rx) = std::sync::mpsc::sync_channel::<isize>(1);
        let _ = std::thread::Builder::new()
            .name("qlink-physical-overlay".into())
            .spawn(move || {
                win_overlay::run_overlay_loop(core, tx);
            });
        if let Ok(hwnd_raw) = rx.recv_timeout(Duration::from_millis(500)) {
            if hwnd_raw != 0 {
                if let Ok(mut g) = self.win_notifier.lock() {
                    *g = Some(hwnd_raw);
                }
            }
        }
    }

    #[cfg(windows)]
    fn trigger_repaint(&self) {
        if let Ok(g) = self.win_notifier.lock() {
            if let Some(hwnd_raw) = *g {
                win_overlay::post_refresh(hwnd_raw);
            }
        }
    }

    #[cfg(not(windows))]
    fn trigger_repaint(&self) {}
}

#[cfg(windows)]
mod win_overlay {
    use super::*;
    use std::ffi::c_void;
    use windows::core::{w, PCWSTR};
    use windows::Win32::Foundation::{COLORREF, HWND, LPARAM, LRESULT, POINT, RECT, SIZE, WPARAM};
    use windows::Win32::Graphics::Gdi::*;
    use windows::Win32::System::LibraryLoader::GetModuleHandleW;
    use windows::Win32::UI::WindowsAndMessaging::*;

    const WM_QLINK_REFRESH: u32 = WM_APP + 0x41;
    const TIMER_EXPIRE_ID: usize = 0x514C_01;

    pub fn post_refresh(hwnd_raw: isize) {
        unsafe {
            let _ = PostMessageW(
                HWND(hwnd_raw as *mut c_void),
                WM_QLINK_REFRESH,
                WPARAM(0),
                LPARAM(0),
            );
        }
    }

    struct OverlayWindowCtx {
        core: Arc<Mutex<OverlayCore>>,
        ann_hwnd: HWND,
        toast_hwnd: HWND,
        /// Clickable `[×]` close hitboxes for currently rendered popups (in toast client coords).
        close_rects: Vec<(u64, RECT)>,
    }

    pub fn run_overlay_loop(
        core: Arc<Mutex<OverlayCore>>,
        ready_tx: std::sync::mpsc::SyncSender<isize>,
    ) {
        unsafe {
            let hinst = GetModuleHandleW(PCWSTR::null()).unwrap_or_default();

            let ann_class = w!("QlinkPhysicalAnnotWnd");
            let wc_ann = WNDCLASSW {
                lpfnWndProc: Some(ann_wnd_proc),
                hInstance: hinst.into(),
                lpszClassName: ann_class,
                ..Default::default()
            };
            let _ = RegisterClassW(&wc_ann);

            let toast_class = w!("QlinkPhysicalToastWnd");
            let wc_toast = WNDCLASSW {
                lpfnWndProc: Some(toast_wnd_proc),
                hInstance: hinst.into(),
                lpszClassName: toast_class,
                ..Default::default()
            };
            let _ = RegisterClassW(&wc_toast);

            let vx = GetSystemMetrics(SM_XVIRTUALSCREEN);
            let vy = GetSystemMetrics(SM_YVIRTUALSCREEN);
            let vw = GetSystemMetrics(SM_CXVIRTUALSCREEN).max(1);
            let vh = GetSystemMetrics(SM_CYVIRTUALSCREEN).max(1);

            // Annotation window: 100% click-through & keyboard-through, never steals focus, hidden from taskbar & Alt+Tab!
            let Ok(ann_hwnd) = CreateWindowExW(
                WS_EX_TOPMOST
                    | WS_EX_TOOLWINDOW
                    | WS_EX_NOACTIVATE
                    | WS_EX_LAYERED
                    | WS_EX_TRANSPARENT,
                ann_class,
                w!("Qlink Annotation Overlay"),
                WS_POPUP,
                vx,
                vy,
                vw,
                vh,
                HWND::default(),
                None,
                hinst,
                None,
            ) else {
                let _ = ready_tx.send(0);
                return;
            };

            // Toast popup window: clickable `[×]` close button, NEVER steals focus, hidden from taskbar & Alt+Tab!
            let Ok(toast_hwnd) = CreateWindowExW(
                WS_EX_TOPMOST | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE | WS_EX_LAYERED,
                toast_class,
                w!("Qlink Message Toast"),
                WS_POPUP,
                vx + 20,
                vy + 20,
                380,
                110,
                HWND::default(),
                None,
                hinst,
                None,
            ) else {
                let _ = DestroyWindow(ann_hwnd);
                let _ = ready_tx.send(0);
                return;
            };

            let ctx = Box::into_raw(Box::new(OverlayWindowCtx {
                core,
                ann_hwnd,
                toast_hwnd,
                close_rects: Vec::new(),
            }));
            SetWindowLongPtrW(ann_hwnd, GWLP_USERDATA, ctx as isize);
            SetWindowLongPtrW(toast_hwnd, GWLP_USERDATA, ctx as isize);
            let _ = SetTimer(ann_hwnd, TIMER_EXPIRE_ID, 500, None);
            let _ = ready_tx.send(ann_hwnd.0 as isize);

            let mut msg = MSG::default();
            while GetMessageW(&mut msg, HWND::default(), 0, 0).as_bool() {
                let _ = TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }

            let _ = KillTimer(ann_hwnd, TIMER_EXPIRE_ID);
            let _ = DestroyWindow(toast_hwnd);
            let _ = DestroyWindow(ann_hwnd);
            drop(Box::from_raw(ctx));
        }
    }

    unsafe fn render_overlays(ctx: &mut OverlayWindowCtx) {
        let (privacy, strokes, popups) = {
            let mut g = ctx.core.lock().unwrap_or_else(|e| e.into_inner());
            g.prune_expired(Instant::now());
            (
                g.privacy_active,
                g.strokes().iter().cloned().collect::<Vec<_>>(),
                g.visible_popups().iter().cloned().collect::<Vec<_>>(),
            )
        };

        // 1. Annotation layered window
        if privacy || strokes.is_empty() {
            let _ = ShowWindow(ctx.ann_hwnd, SW_HIDE);
        } else {
            let vx = GetSystemMetrics(SM_XVIRTUALSCREEN);
            let vy = GetSystemMetrics(SM_YVIRTUALSCREEN);
            let vw = GetSystemMetrics(SM_CXVIRTUALSCREEN).max(1);
            let vh = GetSystemMetrics(SM_CYVIRTUALSCREEN).max(1);
            render_annotations_layered(ctx.ann_hwnd, vx, vy, vw, vh, &strokes);
            let _ = ShowWindow(ctx.ann_hwnd, SW_SHOWNOACTIVATE);
            let _ = SetWindowPos(
                ctx.ann_hwnd,
                HWND_TOPMOST,
                vx,
                vy,
                vw,
                vh,
                SWP_NOACTIVATE | SWP_SHOWWINDOW,
            );
        }

        // 2. Message Popup toast layered window
        ctx.close_rects.clear();
        if privacy || popups.is_empty() {
            let _ = ShowWindow(ctx.toast_hwnd, SW_HIDE);
        } else {
            let mon = query_monitor_rect(popups[0].display_index);
            let (tx, ty, tw, th) = compute_popup_rect_in_monitor(mon, 0);
            let total_h = (th * popups.len() as i32 + 10 * (popups.len() as i32 - 1))
                .min(mon.3 as i32 - 24)
                .max(th);
            render_popups_layered(
                ctx.toast_hwnd,
                tx,
                ty,
                tw,
                total_h,
                &popups,
                &mut ctx.close_rects,
            );
            let _ = ShowWindow(ctx.toast_hwnd, SW_SHOWNOACTIVATE);
            let _ = SetWindowPos(
                ctx.toast_hwnd,
                HWND_TOPMOST,
                tx,
                ty,
                tw,
                total_h,
                SWP_NOACTIVATE | SWP_SHOWWINDOW,
            );
        }
    }

    unsafe fn query_monitor_rect(display_index: u32) -> (i32, i32, u32, u32) {
        let displays = crate::system_ops::enumerate_displays();
        if let Some(d) = displays.get(display_index as usize).or_else(|| displays.first()) {
            return (d.left, d.top, d.width.max(1), d.height.max(1));
        }
        (
            GetSystemMetrics(SM_XVIRTUALSCREEN),
            GetSystemMetrics(SM_YVIRTUALSCREEN),
            GetSystemMetrics(SM_CXVIRTUALSCREEN).max(1) as u32,
            GetSystemMetrics(SM_CYVIRTUALSCREEN).max(1) as u32,
        )
    }

    unsafe fn render_annotations_layered(
        hwnd: HWND,
        vx: i32,
        vy: i32,
        vw: i32,
        vh: i32,
        strokes: &[ActiveStroke],
    ) {
        let screen_dc = GetDC(HWND::default());
        let mem_dc = CreateCompatibleDC(screen_dc);
        let bmi = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: vw,
                biHeight: -vh, // top-down DIB
                biPlanes: 1,
                biBitCount: 32,
                biCompression: BI_RGB.0,
                ..Default::default()
            },
            ..Default::default()
        };
        let mut bits: *mut c_void = std::ptr::null_mut();
        let Ok(hbmp) = CreateDIBSection(mem_dc, &bmi, DIB_RGB_COLORS, &mut bits, None, 0) else {
            let _ = DeleteDC(mem_dc);
            ReleaseDC(HWND::default(), screen_dc);
            return;
        };
        let old_bmp = SelectObject(mem_dc, hbmp);
        if !bits.is_null() {
            let slice =
                std::slice::from_raw_parts_mut(bits as *mut u32, (vw as usize) * (vh as usize));
            slice.fill(0); // fully transparent background

            for s in strokes {
                let mon = query_monitor_rect(s.display_index);
                let a = ((s.color_argb >> 24) & 0xFF).max(180);
                let r = (((s.color_argb >> 16) & 0xFF) * a) / 255;
                let g = (((s.color_argb >> 8) & 0xFF) * a) / 255;
                let b = ((s.color_argb & 0xFF) * a) / 255;
                let premul = (a << 24) | (r << 16) | (g << 8) | b;
                let rad = (s.thickness * 0.5).round().clamp(1.0, 12.0) as i32;

                let mut prev: Option<(i32, i32)> = None;
                for &(nx, ny) in &s.points {
                    let (px, py) = map_normalized_to_monitor(nx, ny, mon);
                    let lx = px - vx;
                    let ly = py - vy;
                    if let Some((x0, y0)) = prev {
                        draw_thick_line_premul(slice, vw, vh, x0, y0, lx, ly, rad, premul);
                    } else {
                        draw_disc_premul(slice, vw, vh, lx, ly, rad, premul);
                    }
                    prev = Some((lx, ly));
                }
            }
        }

        let pt_dst = POINT { x: vx, y: vy };
        let sz = SIZE { cx: vw, cy: vh };
        let pt_src = POINT { x: 0, y: 0 };
        let blend = BLENDFUNCTION {
            BlendOp: AC_SRC_OVER as u8,
            BlendFlags: 0,
            SourceConstantAlpha: 255,
            AlphaFormat: AC_SRC_ALPHA as u8,
        };
        let _ = UpdateLayeredWindow(
            hwnd,
            screen_dc,
            Some(&pt_dst),
            Some(&sz),
            mem_dc,
            Some(&pt_src),
            COLORREF(0),
            Some(&blend),
            ULW_ALPHA,
        );

        SelectObject(mem_dc, old_bmp);
        let _ = DeleteObject(hbmp);
        let _ = DeleteDC(mem_dc);
        ReleaseDC(HWND::default(), screen_dc);
    }

    fn draw_disc_premul(
        buf: &mut [u32],
        w: i32,
        h: i32,
        cx: i32,
        cy: i32,
        rad: i32,
        px: u32,
    ) {
        let r2 = rad * rad;
        let y0 = (cy - rad).max(0);
        let y1 = (cy + rad).min(h - 1);
        let x0 = (cx - rad).max(0);
        let x1 = (cx + rad).min(w - 1);
        for y in y0..=y1 {
            let dy = y - cy;
            let row = (y as usize) * (w as usize);
            for x in x0..=x1 {
                let dx = x - cx;
                if dx * dx + dy * dy <= r2 {
                    buf[row + x as usize] = px;
                }
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn draw_thick_line_premul(
        buf: &mut [u32],
        w: i32,
        h: i32,
        x0: i32,
        y0: i32,
        x1: i32,
        y1: i32,
        rad: i32,
        px: u32,
    ) {
        let dx = (x1 - x0).abs();
        let dy = (y1 - y0).abs();
        let steps = dx.max(dy).max(1);
        for i in 0..=steps {
            let x = x0 + (x1 - x0) * i / steps;
            let y = y0 + (y1 - y0) * i / steps;
            draw_disc_premul(buf, w, h, x, y, rad, px);
        }
    }

    unsafe fn render_popups_layered(
        hwnd: HWND,
        tx: i32,
        ty: i32,
        tw: i32,
        th: i32,
        popups: &[VisiblePopup],
        close_rects: &mut Vec<(u64, RECT)>,
    ) {
        let screen_dc = GetDC(HWND::default());
        let mem_dc = CreateCompatibleDC(screen_dc);
        let bmi = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: tw,
                biHeight: -th,
                biPlanes: 1,
                biBitCount: 32,
                biCompression: BI_RGB.0,
                ..Default::default()
            },
            ..Default::default()
        };
        let mut bits: *mut c_void = std::ptr::null_mut();
        let Ok(hbmp) = CreateDIBSection(mem_dc, &bmi, DIB_RGB_COLORS, &mut bits, None, 0) else {
            let _ = DeleteDC(mem_dc);
            ReleaseDC(HWND::default(), screen_dc);
            return;
        };
        let old_bmp = SelectObject(mem_dc, hbmp);

        // Dark card fill (235/255 opaque) + high-contrast text via GDI DrawTextW
        let card_h = (th / (popups.len().max(1) as i32)).max(64);
        let bg_brush = CreateSolidBrush(COLORREF(0x00241F1B)); // dark slate BGR
        let border_pen = CreatePen(PS_SOLID, 1, COLORREF(0x00FF9F43));
        let old_pen = SelectObject(mem_dc, border_pen);
        let old_brush = SelectObject(mem_dc, bg_brush);
        let _ = SetBkMode(mem_dc, TRANSPARENT);

        for (idx, p) in popups.iter().enumerate() {
            let top = (idx as i32) * card_h;
            let bottom = ((idx as i32 + 1) * card_h - 6).min(th);
            let _ = RoundRect(mem_dc, 0, top, tw, bottom, 12, 12);

            let close_rc = RECT {
                left: tw - 30,
                top: top + 6,
                right: tw - 6,
                bottom: top + 28,
            };
            close_rects.push((p.message_id, close_rc));

            let _ = SetTextColor(mem_dc, COLORREF(0x0066D9FF));
            let header = if p.coalesced_count > 0 {
                format!("{} (+{}条)", p.sender_label, p.coalesced_count)
            } else {
                p.sender_label.clone()
            };
            let mut header_w: Vec<u16> = header.encode_utf16().collect();
            let mut h_rc = RECT {
                left: 12,
                top: top + 8,
                right: tw - 36,
                bottom: top + 28,
            };
            let _ = DrawTextW(
                mem_dc,
                &mut header_w,
                &mut h_rc,
                DT_LEFT | DT_SINGLELINE | DT_END_ELLIPSIS | DT_NOPREFIX,
            );

            // Desk user manual `[×]` close button
            let mut x_w: Vec<u16> = "×".encode_utf16().collect();
            let mut x_rc = close_rc;
            let _ = DrawTextW(
                mem_dc,
                &mut x_w,
                &mut x_rc,
                DT_CENTER | DT_VCENTER | DT_SINGLELINE | DT_NOPREFIX,
            );

            let _ = SetTextColor(mem_dc, COLORREF(0x00FFFFFF));
            let mut body_w: Vec<u16> = p.text.encode_utf16().collect();
            let mut b_rc = RECT {
                left: 12,
                top: top + 30,
                right: tw - 12,
                bottom: bottom - 8,
            };
            let _ = DrawTextW(
                mem_dc,
                &mut body_w,
                &mut b_rc,
                DT_LEFT | DT_WORDBREAK | DT_END_ELLIPSIS | DT_NOPREFIX,
            );
        }

        // GDI writes A=0 while drawing RGB up to 255. ULW_ALPHA + AC_SRC_ALPHA strictly requires
        // premultiplied BGRA (R,G,B <= A): set per-pixel A=255 (0xFF) on drawn pixels and apply
        // card translucency globally via SourceConstantAlpha=240 to guarantee zero halo/clipping!
        if !bits.is_null() {
            let slice =
                std::slice::from_raw_parts_mut(bits as *mut u32, (tw as usize) * (th as usize));
            for px in slice.iter_mut() {
                if *px != 0 {
                    *px = (*px & 0x00FF_FFFF) | 0xFF00_0000;
                }
            }
        }

        let pt_dst = POINT { x: tx, y: ty };
        let sz = SIZE { cx: tw, cy: th };
        let pt_src = POINT { x: 0, y: 0 };
        let blend = BLENDFUNCTION {
            BlendOp: AC_SRC_OVER as u8,
            BlendFlags: 0,
            SourceConstantAlpha: 240,
            AlphaFormat: AC_SRC_ALPHA as u8,
        };
        let _ = UpdateLayeredWindow(
            hwnd,
            screen_dc,
            Some(&pt_dst),
            Some(&sz),
            mem_dc,
            Some(&pt_src),
            COLORREF(0),
            Some(&blend),
            ULW_ALPHA,
        );

        SelectObject(mem_dc, old_pen);
        SelectObject(mem_dc, old_brush);
        SelectObject(mem_dc, old_bmp);
        let _ = DeleteObject(border_pen);
        let _ = DeleteObject(bg_brush);
        let _ = DeleteObject(hbmp);
        let _ = DeleteDC(mem_dc);
        ReleaseDC(HWND::default(), screen_dc);
    }

    unsafe extern "system" fn ann_wnd_proc(
        hwnd: HWND,
        msg: u32,
        wparam: WPARAM,
        lparam: LPARAM,
    ) -> LRESULT {
        let ptr = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *mut OverlayWindowCtx;
        match msg {
            WM_QLINK_REFRESH | WM_DISPLAYCHANGE | WM_TIMER => {
                if !ptr.is_null() {
                    render_overlays(&mut *ptr);
                }
                LRESULT(0)
            }
            WM_MOUSEACTIVATE => LRESULT(MA_NOACTIVATE as isize),
            WM_DESTROY => {
                PostQuitMessage(0);
                LRESULT(0)
            }
            _ => DefWindowProcW(hwnd, msg, wparam, lparam),
        }
    }

    unsafe extern "system" fn toast_wnd_proc(
        hwnd: HWND,
        msg: u32,
        wparam: WPARAM,
        lparam: LPARAM,
    ) -> LRESULT {
        let ptr = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *mut OverlayWindowCtx;
        match msg {
            WM_MOUSEACTIVATE => {
                // Critical VIEW-09 invariant: NEVER steal foreground keyboard focus from active app/IME!
                LRESULT(MA_NOACTIVATE as isize)
            }
            WM_LBUTTONUP => {
                if !ptr.is_null() {
                    let ctx = &mut *ptr;
                    let x = (lparam.0 & 0xFFFF) as i16 as i32;
                    let y = ((lparam.0 >> 16) & 0xFFFF) as i16 as i32;
                    let mut dismissed = None;
                    for &(mid, rc) in &ctx.close_rects {
                        if x >= rc.left && x <= rc.right && y >= rc.top && y <= rc.bottom {
                            dismissed = Some(mid);
                            break;
                        }
                    }
                    if let Some(mid) = dismissed {
                        if let Ok(mut g) = ctx.core.lock() {
                            g.dismiss_popup(mid);
                        }
                        render_overlays(ctx);
                    }
                }
                LRESULT(0)
            }
            _ => DefWindowProcW(hwnd, msg, wparam, lparam),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use qlink_proto::control::AnnotationPoint;

    #[test]
    fn view05_and_view11_popup_sanitization_coalescing_and_60s_privacy_deferral() {
        let mut core = OverlayCore::new();
        let t0 = Instant::now();

        // 1. Plain-text sanitization strips BiDi/RTL override & control chars, prefixes sender identity
        let ack = core.handle_popup(
            &MessagePopup {
                sender_id: "QL-VIEWER-01".into(),
                sender_name: "Alice\u{202E}Admin".into(),
                message_id: 1,
                text: "请看这里\x07\u{202E}cmd /c calc.exe\n不要点击".into(),
                display_index: 0,
                sent_unix_ms: 1,
            },
            t0,
        );
        assert!(ack.displayed && !ack.deferred_privacy);
        let p = &core.visible_popups()[0];
        assert!(p.sender_label.contains("来自 AliceAdmin (QL-VIEWER-01)"));
        assert!(!p.text.contains('\u{202E}') && !p.text.contains('\x07'));

        // 2. Flood rate-limit & coalescing (1000 popups from same sender never exceed MAX_VISIBLE_POPUPS!)
        for id in 2..=1001u64 {
            let _ = core.handle_popup(
                &MessagePopup {
                    sender_id: "QL-VIEWER-01".into(),
                    sender_name: "Alice".into(),
                    message_id: id,
                    text: format!("flood #{id}"),
                    display_index: 0,
                    sent_unix_ms: id,
                },
                t0 + Duration::from_millis(50),
            );
        }
        assert!(core.visible_popups().len() <= MAX_VISIBLE_POPUPS);
        assert!(core.stats().popups_coalesced >= 900);

        // 3. Draw an annotation, then enable Privacy Screen -> existing strokes & popups IMMEDIATELY hidden!
        assert!(core.handle_annotation(
            &AnnotationEvent {
                sender_id: "QL-VIEWER-01".into(),
                sender_name: "Alice".into(),
                display_index: 0,
                op: AnnotationOp::Stroke as i32,
                stroke_id: 10,
                color_argb: 0xFFFF0000,
                thickness: 4.0,
                points: vec![AnnotationPoint { x: 0.2, y: 0.3 }],
                ttl_ms: 0,
            },
            t0 + Duration::from_secs(1),
        ));
        assert_eq!(core.strokes().len(), 1);

        core.set_privacy_active(true, t0 + Duration::from_secs(2));
        assert!(core.strokes().is_empty(), "Privacy ON must hide all existing annotations");
        assert!(core.visible_popups().is_empty(), "Privacy ON must hide all existing popups");

        // 4. During privacy: annotation is DROPPED; popup #2001 at t+5s (will be 65s old -> EXPIRED);
        //    popup #2002 at t+50s (will be 20s old -> VALID < 60s!)
        assert!(!core.handle_annotation(
            &AnnotationEvent {
                sender_id: "QL-VIEWER-01".into(),
                sender_name: "Alice".into(),
                display_index: 0,
                op: AnnotationOp::Stroke as i32,
                stroke_id: 11,
                color_argb: 0xFF00FF00,
                thickness: 4.0,
                points: vec![AnnotationPoint { x: 0.5, y: 0.5 }],
                ttl_ms: 0,
            },
            t0 + Duration::from_secs(5),
        ));
        let ack_old = core.handle_popup(
            &MessagePopup {
                sender_id: "QL-VIEWER-02".into(),
                sender_name: "Bob".into(),
                message_id: 2001,
                text: "too old message".into(),
                display_index: 0,
                sent_unix_ms: 2001,
            },
            t0 + Duration::from_secs(5),
        );
        assert!(!ack_old.displayed && ack_old.deferred_privacy);

        let ack_fresh = core.handle_popup(
            &MessagePopup {
                sender_id: "QL-VIEWER-02".into(),
                sender_name: "Bob".into(),
                message_id: 2002,
                text: "fresh message within 60s".into(),
                display_index: 0,
                sent_unix_ms: 2002,
            },
            t0 + Duration::from_secs(50),
        );
        assert!(!ack_fresh.displayed && ack_fresh.deferred_privacy);

        // 5. Exit privacy screen at t+70s -> #2001 is 65s old (DROPPED), #2002 is 20s old (REPLAYED!),
        //    annotations stay 0 (NEVER replayed!)
        core.set_privacy_active(false, t0 + Duration::from_secs(70));
        assert!(core.strokes().is_empty(), "Annotations during privacy must NEVER replay");
        assert_eq!(core.visible_popups().len(), 1);
        assert_eq!(core.visible_popups()[0].message_id, 2002);
        assert_eq!(core.stats().popups_expired_in_privacy, 1);
        assert_eq!(core.stats().popups_replayed_after_privacy, 1);
        assert_eq!(core.stats().strokes_dropped_privacy, 1);
    }

    #[test]
    fn view08_multi_monitor_coordinate_mapping_and_popup_clamping() {
        // Secondary vertical rotated monitor at (-1080, 0, 1080, 1920)
        let mon = (-1080, 0, 1080, 1920);
        assert_eq!(map_normalized_to_monitor(0.0, 0.0, mon), (-1080, 0));
        assert_eq!(map_normalized_to_monitor(1.0, 1.0, mon), (-1, 1919));
        // Out-of-range/NaN coordinates never escape monitor bounds
        assert_eq!(map_normalized_to_monitor(f32::NAN, 99.0, mon), (-1080, 1919));

        let (px, py, pw, ph) = compute_popup_rect_in_monitor(mon, 0);
        assert!(px >= mon.0 && px + pw <= mon.0 + mon.2 as i32);
        assert!(py >= mon.1 && py + ph <= mon.1 + mon.3 as i32);
    }

    #[test]
    fn view_annotation_cumulative_updates_do_not_duplicate_points() {
        let mut core = OverlayCore::default();
        let t0 = Instant::now();
        let send_stroke = |core: &mut OverlayCore, pts: &[(f32, f32)], t: Instant| {
            core.handle_annotation(
                &AnnotationEvent {
                    sender_id: "QL-VIEWER-01".into(),
                    sender_name: "Mobile".into(),
                    display_index: 0,
                    op: AnnotationOp::Stroke as i32,
                    stroke_id: 7,
                    color_argb: 0xFFFF3B5C,
                    thickness: 4.0,
                    points: pts
                        .iter()
                        .map(|&(x, y)| AnnotationPoint { x, y })
                        .collect(),
                    ttl_ms: 8000,
                },
                t,
            )
        };
        assert!(send_stroke(&mut core, &[(0.1, 0.2)], t0));
        assert!(send_stroke(&mut core, &[(0.1, 0.2), (0.3, 0.4)], t0));
        assert!(send_stroke(
            &mut core,
            &[(0.1, 0.2), (0.3, 0.4), (0.5, 0.6)],
            t0
        ));
        assert_eq!(core.strokes().len(), 1);
        assert_eq!(core.strokes()[0].points.len(), 3);
        assert!((core.strokes()[0].points[0].0 - 0.1).abs() < 1e-5);
        assert!((core.strokes()[0].points[2].0 - 0.5).abs() < 1e-5);
    }
}
