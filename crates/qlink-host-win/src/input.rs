//! Windows Host Input Injection (`SendInput`) with anti-stuck key tracking.

use qlink_proto::control::{InputEvent, InputKind};
use qlink_proto::media::{FastTouchDatagram, TouchContactPhase};
use std::collections::{HashMap, HashSet};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum InjectionOutcome { Complete, Failed, Partial }
impl InjectionOutcome {
    fn single(ok: bool) -> Self { if ok { Self::Complete } else { Self::Failed } }
}

#[derive(Default)]
struct InjectionProgress { attempted: usize, accepted: usize }
impl InjectionProgress {
    fn record(&mut self, attempted: usize, accepted: usize) {
        self.attempted = self.attempted.saturating_add(attempted);
        self.accepted = self.accepted.saturating_add(accepted.min(attempted));
    }
    fn outcome(&self) -> InjectionOutcome {
        if self.accepted == self.attempted { InjectionOutcome::Complete }
        else if self.accepted == 0 { InjectionOutcome::Failed }
        else { InjectionOutcome::Partial }
    }
}

// Unicode SendInput pairs each UTF-16 down with its corresponding up.
// An accepted prefix of odd length leaves exactly one unmatched down.
fn unmatched_unicode_down(units: &[u16], accepted: usize) -> Option<u16> {
    let count = accepted.min(units.len().saturating_mul(2));
    if count % 2 == 1 { units.get(count / 2).copied() } else { None }
}

fn retain_unconfirmed_releases<T: Copy + Eq + std::hash::Hash>(
    held: &mut HashSet<T>, mut release: impl FnMut(T) -> bool,
) {
    held.retain(|&item| !release(item));
}

#[derive(Default)]
pub struct WinInputInjector {
    /// Tracks held `(vk, scan_code, extended)` so `release_all()` releases the exact extended flags (zero stuck keys).
    held_keys: HashSet<(u16, u16, bool)>,
    held_mouse_buttons: HashSet<u32>,
    held_unicode_units: HashSet<u16>,
    target_monitor_rect: Option<(i32, i32, u32, u32)>,
    /// Active native Windows touch contacts (`pointer_id -> (px, py)`) for `InjectTouchInput`.
    active_touch_contacts: HashMap<u32, (i32, i32)>,
    touch_injection_ready: bool,
    touch_injection_tried: bool,
}

impl WinInputInjector {
    pub fn set_target_monitor(&mut self, rect: (i32, i32, u32, u32)) {
        if rect.2 > 0 && rect.3 > 0 {
            self.target_monitor_rect = Some(rect);
        }
    }

    /// Distinguish no accepted event from a partial compound event. A
    /// partial text/wheel event must not be replayed wholesale.
    pub(crate) fn inject(&mut self, ev: &InputEvent) -> InjectionOutcome {
        let Some(kind) = &ev.event else {
            return InjectionOutcome::Complete;
        };
        #[cfg(windows)]
        {
            self.inject_windows(kind)
        }
        #[cfg(not(windows))]
        {
            let _ = kind;
            InjectionOutcome::Complete
        }
    }

    /// Keep failed releases for retry on the same owner. True means all
    /// tracked input releases were accepted by the OS, not just attempted.
    pub fn release_all(&mut self) -> bool {
        #[cfg(windows)]
        {
            let touch_released = self.cancel_all_touch_contacts();
            retain_unconfirmed_releases(&mut self.held_keys, |(vk, scan, extended)| send_vk(vk, scan, extended, false));
            retain_unconfirmed_releases(&mut self.held_mouse_buttons, |btn| send_mouse_button(btn, false));
            retain_unconfirmed_releases(&mut self.held_unicode_units, send_unicode_up);
            touch_released && self.held_keys.is_empty() && self.held_mouse_buttons.is_empty()
                && self.held_unicode_units.is_empty()
        }
        #[cfg(not(windows))]
        {
            self.held_keys.clear();
            self.held_mouse_buttons.clear();
            self.active_touch_contacts.clear();
            self.held_unicode_units.clear();
            true
        }
    }

    fn track_key_result(&mut self, vk: u16, scan: u16, extended: bool, pressed: bool, accepted: bool) {
        if !accepted { return; }
        if pressed {
            self.held_keys.insert((vk, scan, extended));
        } else {
            self.held_keys.retain(|&(hvk, _, hext)| !(hvk == vk && hext == extended));
        }
    }

    fn track_button_result(&mut self, button: u32, pressed: bool, accepted: bool) {
        if !accepted || !(1..=5).contains(&button) { return; }
        if pressed { self.held_mouse_buttons.insert(button); }
        else { self.held_mouse_buttons.remove(&button); }
    }

    fn commit_touch_receipt(&mut self, proposed: HashMap<u32, (i32, i32)>, accepted: bool) -> bool {
        if accepted { self.active_touch_contacts = proposed; }
        accepted
    }

    #[cfg(windows)]
    fn tracked_vk(&mut self, vk: u16, scan: u16, extended: bool, pressed: bool) -> bool {
        let accepted = send_vk(vk, scan, extended, pressed);
        self.track_key_result(vk, scan, extended, pressed, accepted);
        accepted
    }

    #[cfg(windows)]
    fn tracked_mouse_button(&mut self, button: u32, pressed: bool) -> bool {
        let accepted = send_mouse_button(button, pressed);
        self.track_button_result(button, pressed, accepted);
        accepted
    }

    /// Injects a 0-RTT native multi-touch frame (`0x2A`) via Win32 `InjectTouchInput`
    /// (enabling smooth native UWP/Edge/Windows 11 touch scrolling, pinch-zoom inside apps,
    /// touch selection handles, and real multi-touch in Tablet Mode!).
    /// Automatically falls back to atomic mouse click/drag if `InjectTouchInput` is unavailable.
    pub fn inject_touch_frame(&mut self, frame: &FastTouchDatagram) -> bool {
        #[cfg(windows)]
        {
            self.inject_touch_frame_windows(frame)
        }
        #[cfg(not(windows))]
        {
            let _ = frame;
            true
        }
    }

    #[cfg(windows)]
    fn ensure_touch_injection(&mut self) -> bool {
        if self.touch_injection_tried {
            return self.touch_injection_ready;
        }
        self.touch_injection_tried = true;
        use windows::Win32::UI::Input::Pointer::{InitializeTouchInjection, TOUCH_FEEDBACK_INDIRECT};
        let ok = unsafe { InitializeTouchInjection(10, TOUCH_FEEDBACK_INDIRECT).is_ok() };
        self.touch_injection_ready = ok;
        if !ok {
            tracing::warn!("InitializeTouchInjection unavailable; native multi-touch will fall back to mouse emulation");
        }
        ok
    }

    #[cfg(windows)]
    fn cancel_all_touch_contacts(&mut self) -> bool {
        if self.active_touch_contacts.is_empty() { return true; }
        if !self.touch_injection_ready { return false; }
        use windows::Win32::Foundation::{POINT, RECT};
        use windows::Win32::UI::Input::Pointer::*;
        use windows::Win32::UI::WindowsAndMessaging::{
            PT_TOUCH, TOUCH_MASK_CONTACTAREA,
        };

        let mut infos: Vec<POINTER_TOUCH_INFO> = Vec::with_capacity(self.active_touch_contacts.len());
        for (&pid, &(px, py)) in &self.active_touch_contacts {
            let mut info = POINTER_TOUCH_INFO::default();
            info.pointerInfo.pointerType = PT_TOUCH;
            info.pointerInfo.pointerId = pid;
            info.pointerInfo.pointerFlags = POINTER_FLAG_UP | POINTER_FLAG_CANCELED;
            info.pointerInfo.ptPixelLocation = POINT { x: px, y: py };
            info.touchMask = TOUCH_MASK_CONTACTAREA;
            info.rcContact = RECT {
                left: px - 2,
                top: py - 2,
                right: px + 2,
                bottom: py + 2,
            };
            infos.push(info);
        }
        // A failed native batch does not prove the contacts were released.
        let accepted = unsafe { InjectTouchInput(&infos).is_ok() };
        self.commit_touch_receipt(HashMap::new(), accepted)
    }

    #[cfg(windows)]
    fn inject_touch_frame_windows(&mut self, frame: &FastTouchDatagram) -> bool {
        use windows::Win32::Foundation::{POINT, RECT};
        use windows::Win32::UI::Input::Pointer::*;
        use windows::Win32::UI::WindowsAndMessaging::{
            GetSystemMetrics, PT_TOUCH, SM_CXSCREEN, SM_CXVIRTUALSCREEN, SM_CYSCREEN,
            SM_CYVIRTUALSCREEN, SM_XVIRTUALSCREEN, SM_YVIRTUALSCREEN, TOUCH_FLAG_NONE,
            TOUCH_MASK_CONTACTAREA, TOUCH_MASK_PRESSURE,
        };

        if frame.contacts.is_empty() {
            return true;
        }
        if !self.ensure_touch_injection() {
            // Clean fallback for environments where InjectTouchInput is blocked
            if let Some(first) = frame.contacts.first() {
                if !send_mouse_abs_on_monitor(first.x, first.y, self.target_monitor_rect) {
                    return false;
                }
                match first.phase {
                    TouchContactPhase::Down => return self.tracked_mouse_button(1, true),
                    TouchContactPhase::Up | TouchContactPhase::Cancel =>
                        return self.tracked_mouse_button(1, false),
                    TouchContactPhase::Move => return true,
                }
            }
            return true;
        }

        let (vx, vy, vw, vh, mon) = unsafe {
            let vx = GetSystemMetrics(SM_XVIRTUALSCREEN);
            let vy = GetSystemMetrics(SM_YVIRTUALSCREEN);
            let vw = GetSystemMetrics(SM_CXVIRTUALSCREEN).max(1);
            let vh = GetSystemMetrics(SM_CYVIRTUALSCREEN).max(1);
            let mon = self.target_monitor_rect.unwrap_or_else(|| {
                let pw = GetSystemMetrics(SM_CXSCREEN).max(1) as u32;
                let ph = GetSystemMetrics(SM_CYSCREEN).max(1) as u32;
                (0, 0, pw, ph)
            });
            (vx, vy, vw, vh, mon)
        };

        let mut next_contacts = self.active_touch_contacts.clone();
        let mut seen_ids = HashSet::with_capacity(frame.contacts.len());
        let mut infos: Vec<POINTER_TOUCH_INFO> = Vec::with_capacity(frame.contacts.len() + next_contacts.len());

        for c in &frame.contacts {
            seen_ids.insert(c.pointer_id);
            let (mut px, mut py, _, _) = compute_virtual_desk_abs(c.x, c.y, mon, (vx, vy, vw, vh));
            let already_active = next_contacts.contains_key(&c.pointer_id);
            let flags = match c.phase {
                TouchContactPhase::Down => {
                    next_contacts.insert(c.pointer_id, (px, py));
                    if already_active {
                        POINTER_FLAG_UPDATE | POINTER_FLAG_INRANGE | POINTER_FLAG_INCONTACT
                    } else {
                        POINTER_FLAG_DOWN | POINTER_FLAG_INRANGE | POINTER_FLAG_INCONTACT
                    }
                }
                TouchContactPhase::Move => {
                    next_contacts.insert(c.pointer_id, (px, py));
                    if already_active {
                        POINTER_FLAG_UPDATE | POINTER_FLAG_INRANGE | POINTER_FLAG_INCONTACT
                    } else {
                        POINTER_FLAG_DOWN | POINTER_FLAG_INRANGE | POINTER_FLAG_INCONTACT
                    }
                }
                TouchContactPhase::Up => {
                    let Some((last_x, last_y)) = next_contacts.remove(&c.pointer_id) else { continue; };
                    // Win32 requires UP at the preceding known contact position.
                    // Using a newly reported coordinate here can cancel all contacts.
                    px = last_x;
                    py = last_y;
                    POINTER_FLAG_UP
                }
                TouchContactPhase::Cancel => {
                    let Some((last_x, last_y)) = next_contacts.remove(&c.pointer_id) else { continue; };
                    px = last_x;
                    py = last_y;
                    POINTER_FLAG_UP | POINTER_FLAG_CANCELED
                }
            };
            let mut info = POINTER_TOUCH_INFO::default();
            info.pointerInfo.pointerType = PT_TOUCH;
            info.pointerInfo.pointerId = c.pointer_id;
            info.pointerInfo.pointerFlags = flags;
            info.pointerInfo.ptPixelLocation = POINT { x: px, y: py };
            info.touchFlags = TOUCH_FLAG_NONE;
            info.touchMask = TOUCH_MASK_CONTACTAREA | TOUCH_MASK_PRESSURE;
            info.pressure = 512;
            info.rcContact = RECT {
                left: px - 4,
                top: py - 4,
                right: px + 4,
                bottom: py + 4,
            };
            infos.push(info);
        }

        // Windows requires EVERY currently active contact to be included in each `InjectTouchInput`
        // call, otherwise Windows drops omitted contacts! Carry stationary active contacts as UPDATE.
        for (&pid, &(px, py)) in &next_contacts {
            if seen_ids.contains(&pid) {
                continue;
            }
            let mut info = POINTER_TOUCH_INFO::default();
            info.pointerInfo.pointerType = PT_TOUCH;
            info.pointerInfo.pointerId = pid;
            info.pointerInfo.pointerFlags =
                POINTER_FLAG_UPDATE | POINTER_FLAG_INRANGE | POINTER_FLAG_INCONTACT;
            info.pointerInfo.ptPixelLocation = POINT { x: px, y: py };
            info.touchFlags = TOUCH_FLAG_NONE;
            info.touchMask = TOUCH_MASK_CONTACTAREA | TOUCH_MASK_PRESSURE;
            info.pressure = 512;
            info.rcContact = RECT {
                left: px - 4,
                top: py - 4,
                right: px + 4,
                bottom: py + 4,
            };
            infos.push(info);
        }

        if infos.is_empty() {
            return true;
        }
        let accepted = unsafe { InjectTouchInput(&infos).is_ok() };
        self.commit_touch_receipt(next_contacts, accepted)
    }

    #[cfg(windows)]
    fn inject_windows(&mut self, kind: &InputKind) -> InjectionOutcome {
        match kind {
            InputKind::Key(k) => {
                let vk = k.vk_code as u16;
                let scan = k.scan_code as u16;
                let extended = k.extended || is_extended_vk(vk);
                InjectionOutcome::single(self.tracked_vk(vk, scan, extended, k.pressed))
            }
            InputKind::MouseAbs(m) => InjectionOutcome::single(send_mouse_abs_on_monitor(
                m.x.clamp(0.0, 1.0),
                m.y.clamp(0.0, 1.0),
                self.target_monitor_rect,
            )),
            InputKind::MouseRel(m) => InjectionOutcome::single(send_mouse_rel(m.dx, m.dy)),
            InputKind::MouseButton(b) =>
                InjectionOutcome::single(self.tracked_mouse_button(b.button, b.pressed)),
            InputKind::MouseWheel(w) => send_mouse_wheel(w.dx, w.dy),
            InputKind::TextInput(t) => send_unicode_text(&t.content, self),
            InputKind::Gamepad(_) => InjectionOutcome::Complete,
        }
    }
}

#[cfg(windows)]
fn is_extended_vk(vk: u16) -> bool {
    matches!(
        vk,
        0x21..=0x28 // PageUp, PageDown, End, Home, Left, Up, Right, Down
        | 0x2C      // PrintScreen
        | 0x2D      // Insert
        | 0x2E      // Delete
        | 0x5B      // Left Win
        | 0x5C      // Right Win
        | 0x5D      // Apps / Menu
        | 0x6F      // Numpad Divide
        | 0x90      // NumLock
        | 0xA3      // Right Ctrl
        | 0xA5      // Right Alt
    )
}

#[cfg(windows)]
fn send_vk(vk: u16, scan: u16, extended: bool, pressed: bool) -> bool {
    use windows::Win32::UI::Input::KeyboardAndMouse::*;
    let resolved_scan = if scan != 0 {
        scan
    } else {
        unsafe { MapVirtualKeyW(vk as u32, MAPVK_VK_TO_VSC) as u16 }
    };
    let mut flags = KEYBD_EVENT_FLAGS(0);
    if extended {
        flags |= KEYEVENTF_EXTENDEDKEY;
    }
    if !pressed {
        flags |= KEYEVENTF_KEYUP;
    }
    let input = INPUT {
        r#type: INPUT_KEYBOARD,
        Anonymous: INPUT_0 {
            ki: KEYBDINPUT {
                wVk: VIRTUAL_KEY(vk),
                wScan: resolved_scan,
                dwFlags: flags,
                time: 0,
                dwExtraInfo: 0,
            },
        },
    };
    unsafe { SendInput(&[input], std::mem::size_of::<INPUT>() as i32) > 0 }
}

/// Maps normalized `[0.0..1.0]` coordinates onto the EXACT physical pixel rectangle of the
/// currently captured monitor, then converts into Win32 Virtual Desktop `[0..65535]` space
/// using pixel-center rounding `(offset * 65536 + 32768) / span` (zero off-by-one or multi-monitor skew!).
#[cfg(windows)]
pub fn compute_virtual_desk_abs(
    nx: f32,
    ny: f32,
    mon_rect: (i32, i32, u32, u32),
    virt_rect: (i32, i32, i32, i32),
) -> (i32, i32, i32, i32) {
    let (mx, my, mw, mh) = mon_rect;
    let (vx, vy, vw, vh) = virt_rect;
    let px = mx + (nx.clamp(0.0, 1.0) * (mw.saturating_sub(1) as f32)).round() as i32;
    let py = my + (ny.clamp(0.0, 1.0) * (mh.saturating_sub(1) as f32)).round() as i32;
    let vw64 = (vw.max(1)) as i64;
    let vh64 = (vh.max(1)) as i64;
    let off_x = (px - vx).clamp(0, vw.max(1) - 1) as i64;
    let off_y = (py - vy).clamp(0, vh.max(1) - 1) as i64;
    let abs_x = (((off_x * 65536) + 32768) / vw64).clamp(0, 65535) as i32;
    let abs_y = (((off_y * 65536) + 32768) / vh64).clamp(0, 65535) as i32;
    (px, py, abs_x, abs_y)
}

#[cfg(windows)]
fn send_mouse_abs_on_monitor(nx: f32, ny: f32, target_rect: Option<(i32, i32, u32, u32)>) -> bool {
    use windows::Win32::UI::Input::KeyboardAndMouse::*;
    use windows::Win32::UI::WindowsAndMessaging::{
        GetSystemMetrics, SM_CXSCREEN, SM_CXVIRTUALSCREEN, SM_CYSCREEN, SM_CYVIRTUALSCREEN,
        SM_XVIRTUALSCREEN, SM_YVIRTUALSCREEN,
    };
    unsafe {
        let vx = GetSystemMetrics(SM_XVIRTUALSCREEN);
        let vy = GetSystemMetrics(SM_YVIRTUALSCREEN);
        let vw = GetSystemMetrics(SM_CXVIRTUALSCREEN).max(1);
        let vh = GetSystemMetrics(SM_CYVIRTUALSCREEN).max(1);
        let mon = target_rect.unwrap_or_else(|| {
            let pw = GetSystemMetrics(SM_CXSCREEN).max(1) as u32;
            let ph = GetSystemMetrics(SM_CYSCREEN).max(1) as u32;
            (0, 0, pw, ph)
        });
        let (_px, _py, abs_x, abs_y) = compute_virtual_desk_abs(nx, ny, mon, (vx, vy, vw, vh));
        // IMPORTANT: Do NOT call SetCursorPos() before SendInput()!
        // Teleporting the cursor via SetCursorPos first makes win32k see delta=(0,0) when
        // SendInput arrives, silently suppressing WM_MOUSEMOVE / hover / RawInput notifications!
        let input = INPUT {
            r#type: INPUT_MOUSE,
            Anonymous: INPUT_0 {
                mi: MOUSEINPUT {
                    dx: abs_x,
                    dy: abs_y,
                    mouseData: 0,
                    dwFlags: MOUSEEVENTF_MOVE | MOUSEEVENTF_ABSOLUTE | MOUSEEVENTF_VIRTUALDESK,
                    time: 0,
                    dwExtraInfo: 0,
                },
            },
        };
        SendInput(&[input], std::mem::size_of::<INPUT>() as i32) > 0
    }
}

#[cfg(windows)]
fn send_mouse_rel(dx: i32, dy: i32) -> bool {
    use windows::Win32::UI::Input::KeyboardAndMouse::*;
    let input = INPUT {
        r#type: INPUT_MOUSE,
        Anonymous: INPUT_0 {
            mi: MOUSEINPUT {
                dx,
                dy,
                mouseData: 0,
                dwFlags: MOUSEEVENTF_MOVE,
                time: 0,
                dwExtraInfo: 0,
            },
        },
    };
    unsafe { SendInput(&[input], std::mem::size_of::<INPUT>() as i32) > 0 }
}

#[cfg(windows)]
fn send_mouse_button(button: u32, pressed: bool) -> bool {
    use windows::Win32::UI::Input::KeyboardAndMouse::*;
    let (flags, data) = match (button, pressed) {
        (1, true) => (MOUSEEVENTF_LEFTDOWN, 0),
        (1, false) => (MOUSEEVENTF_LEFTUP, 0),
        (2, true) => (MOUSEEVENTF_RIGHTDOWN, 0),
        (2, false) => (MOUSEEVENTF_RIGHTUP, 0),
        (3, true) => (MOUSEEVENTF_MIDDLEDOWN, 0),
        (3, false) => (MOUSEEVENTF_MIDDLEUP, 0),
        (4, true) => (MOUSEEVENTF_XDOWN, 1),
        (4, false) => (MOUSEEVENTF_XUP, 1),
        (5, true) => (MOUSEEVENTF_XDOWN, 2),
        (5, false) => (MOUSEEVENTF_XUP, 2),
        _ => return true,
    };
    let input = INPUT {
        r#type: INPUT_MOUSE,
        Anonymous: INPUT_0 {
            mi: MOUSEINPUT {
                dx: 0,
                dy: 0,
                mouseData: data,
                dwFlags: flags,
                time: 0,
                dwExtraInfo: 0,
            },
        },
    };
    unsafe { SendInput(&[input], std::mem::size_of::<INPUT>() as i32) > 0 }
}

#[cfg(windows)]
fn send_mouse_wheel(dx: i32, dy: i32) -> InjectionOutcome {
    use windows::Win32::UI::Input::KeyboardAndMouse::*;
    let mut progress = InjectionProgress::default();
    if dy != 0 {
        let input = INPUT {
            r#type: INPUT_MOUSE,
            Anonymous: INPUT_0 {
                mi: MOUSEINPUT {
                    dx: 0,
                    dy: 0,
                    mouseData: dy as u32,
                    dwFlags: MOUSEEVENTF_WHEEL,
                    time: 0,
                    dwExtraInfo: 0,
                },
            },
        };
        unsafe {
            progress.record(1, SendInput(&[input], std::mem::size_of::<INPUT>() as i32) as usize);
        }
    }
    if dx != 0 {
        let input = INPUT {
            r#type: INPUT_MOUSE,
            Anonymous: INPUT_0 {
                mi: MOUSEINPUT {
                    dx: 0,
                    dy: 0,
                    mouseData: dx as u32,
                    dwFlags: MOUSEEVENTF_HWHEEL,
                    time: 0,
                    dwExtraInfo: 0,
                },
            },
        };
        unsafe {
            progress.record(1, SendInput(&[input], std::mem::size_of::<INPUT>() as i32) as usize);
        }
    }
    progress.outcome()
}

#[cfg(windows)]
fn send_unicode_up(unit: u16) -> bool {
    use windows::Win32::UI::Input::KeyboardAndMouse::*;
    let input = INPUT {
        r#type: INPUT_KEYBOARD,
        Anonymous: INPUT_0 {
            ki: KEYBDINPUT {
                wVk: VIRTUAL_KEY(0), wScan: unit,
                dwFlags: KEYEVENTF_UNICODE | KEYEVENTF_KEYUP,
                time: 0, dwExtraInfo: 0,
            },
        },
    };
    unsafe { SendInput(&[input], std::mem::size_of::<INPUT>() as i32) == 1 }
}

#[cfg(windows)]
fn flush_unicode_units(units: &mut Vec<u16>, injector: &mut WinInputInjector,
                       progress: &mut InjectionProgress) -> bool {
    use windows::Win32::UI::Input::KeyboardAndMouse::*;
    if units.is_empty() {
        return true;
    }
    let mut inputs = Vec::with_capacity(units.len() * 2);
    for &unit in units.iter() {
        inputs.push(INPUT {
            r#type: INPUT_KEYBOARD,
            Anonymous: INPUT_0 {
                ki: KEYBDINPUT {
                    wVk: VIRTUAL_KEY(0),
                    wScan: unit,
                    dwFlags: KEYEVENTF_UNICODE,
                    time: 0,
                    dwExtraInfo: 0,
                },
            },
        });
        inputs.push(INPUT {
            r#type: INPUT_KEYBOARD,
            Anonymous: INPUT_0 {
                ki: KEYBDINPUT {
                    wVk: VIRTUAL_KEY(0),
                    wScan: unit,
                    dwFlags: KEYEVENTF_UNICODE | KEYEVENTF_KEYUP,
                    time: 0,
                    dwExtraInfo: 0,
                },
            },
        });
    }
    let accepted = unsafe { SendInput(&inputs, std::mem::size_of::<INPUT>() as i32) } as usize;
    progress.record(inputs.len(), accepted);
    if let Some(unit) = unmatched_unicode_down(units, accepted) {
        injector.held_unicode_units.insert(unit);
    }
    units.clear();
    accepted == inputs.len()
}

#[cfg(windows)]
/// Sends a printable ASCII character via real hardware virtual-key + scan-code events (`VkKeyScanExW`
/// + `MapVirtualKeyW`), which Windows 11 `LogonUI` PIN/password fields and secure dialogs accept
/// reliably (unlike `KEYEVENTF_UNICODE` / `VK_PACKET` which LogonUI silently ignores!).
fn resolve_ascii_vk(ch: char) -> Option<(u16, bool)> {
    use windows::Win32::UI::Input::KeyboardAndMouse::{
        GetKeyState, GetKeyboardLayout, VkKeyScanExW, VK_CAPITAL,
    };
    if !ch.is_ascii() || ch.is_ascii_control() {
        return None;
    }
    let mapped = unsafe { VkKeyScanExW(ch as u16, GetKeyboardLayout(0)) };
    if mapped == -1 {
        return None;
    }
    let vk = (mapped as u16) & 0x00FF;
    let shift_state = ((mapped as u16) >> 8) & 0x00FF;
    // Skip exotic AltGr/Ctrl combinations (bits 1/2); let KEYEVENTF_UNICODE handle those.
    if (shift_state & 0x06) != 0 || vk == 0 {
        return None;
    }
    let caps_on = unsafe { (GetKeyState(VK_CAPITAL.0 as i32) & 1) != 0 };
    let need_shift = ((shift_state & 0x01) != 0) ^ (ch.is_ascii_alphabetic() && caps_on);
    Some((vk, need_shift))
}

// Kept for the existing dedicated Host system-operations login workflow.
#[cfg(windows)]
pub(crate) fn send_ascii_via_vk_scancode(ch: char) -> bool {
    let Some((vk, need_shift)) = resolve_ascii_vk(ch) else { return false; };
    let mut ok = true;
    if need_shift {
        ok &= send_vk(0x10, 0, false, true);
    }
    ok &= send_vk(vk, 0, false, true);
    ok &= send_vk(vk, 0, false, false);
    if need_shift {
        ok &= send_vk(0x10, 0, false, false);
    }
    ok
}

#[cfg(windows)]
fn send_unicode_text(text: &str, injector: &mut WinInputInjector) -> InjectionOutcome {
    let locked = crate::system_ops::is_workstation_locked();
    let mut progress = InjectionProgress::default();
    let mut units = Vec::with_capacity(text.len());
    let mut chars = text.chars().peekable();
    'text: while let Some(ch) = chars.next() {
        let control_vk = match ch {
            '\r' => {
                if chars.peek() == Some(&'\n') { let _ = chars.next(); }
                Some(0x0D)
            }
            '\n' => Some(0x0D),
            '\t' => Some(0x09),
            '\x08' => Some(0x08),
            _ => None,
        };
        if let Some(vk) = control_vk {
            if !flush_unicode_units(&mut units, injector, &mut progress) { break; }
            for pressed in [true, false] {
                let ok = injector.tracked_vk(vk, 0, false, pressed);
                progress.record(1, usize::from(ok));
                if !ok { break 'text; }
            }
            continue;
        }
        // Keep the existing printable ASCII hardware-key route on LogonUI,
        // and preserve Unicode fallback for unmappable characters. If an
        // actual hardware sequence is partial, do not replay it as Unicode.
        if locked && ch.is_ascii() && !ch.is_ascii_control() {
            if !flush_unicode_units(&mut units, injector, &mut progress) { break; }
            if let Some((vk, shift)) = resolve_ascii_vk(ch) {
                let steps = [(0x10, true), (vk, true), (vk, false), (0x10, false)];
                let from = if shift { 0 } else { 1 };
                let to = if shift { 4 } else { 3 };
                for &(key, pressed) in &steps[from..to] {
                    let ok = injector.tracked_vk(key, 0, false, pressed);
                    progress.record(1, usize::from(ok));
                    if !ok { break 'text; }
                }
                continue;
            }
        }
        let mut buf = [0u16; 2];
        units.extend_from_slice(ch.encode_utf16(&mut buf));
    }
    let _ = flush_unicode_units(&mut units, injector, &mut progress);
    progress.outcome()
}

#[cfg(test)]
mod receipt_tests {
    use super::*;

    #[test]
    fn input_tracking_failed_key_and_button_transitions_do_not_forge_os_state() {
        let mut i = WinInputInjector::default();
        i.track_key_result(0x11, 29, true, true, false);
        assert!(i.held_keys.is_empty());
        i.track_key_result(0x11, 29, true, true, true);
        i.track_key_result(0x11, 29, true, false, false);
        assert!(i.held_keys.contains(&(0x11,29,true)));
        i.track_key_result(0x11, 29, true, false, true);
        assert!(i.held_keys.is_empty());
        i.track_button_result(1, true, false);
        assert!(i.held_mouse_buttons.is_empty());
        i.track_button_result(1, true, true);
        i.track_button_result(1, false, false);
        assert!(i.held_mouse_buttons.contains(&1));
        i.track_button_result(1, false, true);
        assert!(i.held_mouse_buttons.is_empty());
    }

    #[test]
    fn input_tracking_contact_batch_and_release_commit_only_on_accepted_receipt() {
        let mut i = WinInputInjector::default();
        let proposed = HashMap::from([(7,(100,200))]);
        assert!(!i.commit_touch_receipt(proposed.clone(), false));
        assert!(i.active_touch_contacts.is_empty());
        assert!(i.commit_touch_receipt(proposed.clone(), true));
        assert!(!i.commit_touch_receipt(HashMap::new(), false));
        assert_eq!(i.active_touch_contacts, proposed);
        assert!(i.commit_touch_receipt(HashMap::new(), true));
        assert!(i.active_touch_contacts.is_empty());
        let mut held = HashSet::from([1u32, 2, 3]);
        retain_unconfirmed_releases(&mut held, |id| id != 2);
        assert_eq!(held, HashSet::from([2]));
        retain_unconfirmed_releases(&mut held, |_| true);
        assert!(held.is_empty());
    }

    #[test]
    fn input_tracking_partial_unicode_prefix_and_compound_outcome_are_not_full_success() {
        let units = [0x41, 0xd83d, 0xde00];
        assert_eq!(unmatched_unicode_down(&units, 0), None);
        assert_eq!(unmatched_unicode_down(&units, 1), Some(0x41));
        assert_eq!(unmatched_unicode_down(&units, 2), None);
        assert_eq!(unmatched_unicode_down(&units, 3), Some(0xd83d));
        assert_eq!(unmatched_unicode_down(&units, 5), Some(0xde00));
        assert_eq!(unmatched_unicode_down(&units, 6), None);
        let mut progress = InjectionProgress::default();
        progress.record(6, 3);
        assert_eq!(progress.outcome(), InjectionOutcome::Partial);
        progress.record(1, 0);
        assert_eq!(progress.outcome(), InjectionOutcome::Partial);
        let mut failed = InjectionProgress::default();
        failed.record(2, 0);
        assert_eq!(failed.outcome(), InjectionOutcome::Failed);
    }
}

#[cfg(all(test, windows))]
mod tests {
    use super::compute_virtual_desk_abs;

    #[test]
    fn red_team_zero_pixel_mouse_mapping_across_single_and_multi_monitor_layouts() {
        // Test 1: Single 1080p, 1440p, 4K monitors
        for (w, h) in [(1920u32, 1080u32), (2560, 1440), (3840, 2160)] {
            let mon = (0i32, 0i32, w, h);
            let virt = (0i32, 0i32, w as i32, h as i32);
            for nx in [0.0f32, 0.25, 0.5, 0.75, 1.0] {
                for ny in [0.0f32, 0.25, 0.5, 0.75, 1.0] {
                    let (px, py, abs_x, abs_y) = compute_virtual_desk_abs(nx, ny, mon, virt);
                    let exp_px = (nx * (w - 1) as f32).round() as i32;
                    let exp_py = (ny * (h - 1) as f32).round() as i32;
                    assert_eq!((px, py), (exp_px, exp_py));
                    // Verify Win32 virtual desktop inverse `vx + floor(abs * vw / 65536)` lands on EXACT same pixel (0px error!)
                    let win_px = virt.0 + ((abs_x as i64 * virt.2 as i64) / 65536) as i32;
                    let win_py = virt.1 + ((abs_y as i64 * virt.3 as i64) / 65536) as i32;
                    assert_eq!((win_px, win_py), (exp_px, exp_py), "0px offset violation at ({nx},{ny}) on {w}x{h}");
                }
            }
        }

        // Test 2: Secondary monitor positioned to the LEFT with negative origin (-1920, 0) + Primary (2560x1440)
        // Virtual desktop spans x in [-1920..2560) (vw=4480), y in [0..1440) (vh=1440)
        let left_mon = (-1920i32, 0i32, 1920u32, 1080u32);
        let virt = (-1920i32, 0i32, 4480i32, 1440i32);
        for (nx, ny) in [(0.0f32, 0.0f32), (0.5, 0.5), (1.0, 1.0)] {
            let (px, py, abs_x, abs_y) = compute_virtual_desk_abs(nx, ny, left_mon, virt);
            let exp_px = -1920 + (nx * 1919.0).round() as i32;
            let exp_py = (ny * 1079.0).round() as i32;
            assert_eq!((px, py), (exp_px, exp_py));
            let win_px = virt.0 + ((abs_x as i64 * virt.2 as i64) / 65536) as i32;
            let win_py = virt.1 + ((abs_y as i64 * virt.3 as i64) / 65536) as i32;
            assert_eq!((win_px, win_py), (exp_px, exp_py), "negative-origin multi-monitor 0px mismatch");
        }
    }
}
