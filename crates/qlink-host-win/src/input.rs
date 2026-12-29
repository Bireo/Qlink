//! Windows Host Input Injection (`SendInput`) with anti-stuck key tracking.

use qlink_proto::control::{InputEvent, InputKind};
use qlink_proto::media::{FastTouchDatagram, TouchContactPhase};
use std::collections::{HashMap, HashSet};

#[derive(Default)]
pub struct WinInputInjector {
    /// Tracks held `(vk, scan_code, extended)` so `release_all()` releases the exact extended flags (zero stuck keys).
    held_keys: HashSet<(u16, u16, bool)>,
    held_mouse_buttons: HashSet<u32>,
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

    /// Injects one remote input event. Returns `false` if Win32 `SendInput` returned 0
    /// (e.g. desktop switch / UAC / UIPI block), `true` otherwise.
    pub fn inject(&mut self, ev: &InputEvent) -> bool {
        let Some(kind) = &ev.event else {
            return true;
        };
        #[cfg(windows)]
        {
            self.inject_windows(kind)
        }
        #[cfg(not(windows))]
        {
            let _ = kind;
            true
        }
    }

    /// Releases every held key, mouse button, and native touch contact when a Viewer disconnects or loses focus.
    pub fn release_all(&mut self) {
        let keys: Vec<(u16, u16, bool)> = self.held_keys.drain().collect();
        let btns: Vec<u32> = self.held_mouse_buttons.drain().collect();
        #[cfg(windows)]
        {
            self.cancel_all_touch_contacts();
            for (vk, scan, extended) in keys {
                let _ = send_vk(vk, scan, extended, false);
            }
            for btn in btns {
                let _ = send_mouse_button(btn, false);
            }
        }
        #[cfg(not(windows))]
        let _ = (keys, btns);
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
    fn cancel_all_touch_contacts(&mut self) {
        if self.active_touch_contacts.is_empty() || !self.touch_injection_ready {
            self.active_touch_contacts.clear();
            return;
        }
        use windows::Win32::Foundation::{POINT, RECT};
        use windows::Win32::UI::Input::Pointer::*;
        use windows::Win32::UI::WindowsAndMessaging::{
            PT_TOUCH, TOUCH_MASK_CONTACTAREA,
        };

        let mut infos: Vec<POINTER_TOUCH_INFO> = Vec::with_capacity(self.active_touch_contacts.len());
        for (pid, (px, py)) in self.active_touch_contacts.drain() {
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
        if !infos.is_empty() {
            unsafe {
                let _ = InjectTouchInput(&infos);
            }
        }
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
                let _ = send_mouse_abs_on_monitor(first.x, first.y, self.target_monitor_rect);
                match first.phase {
                    TouchContactPhase::Down => {
                        self.held_mouse_buttons.insert(1);
                        return send_mouse_button(1, true);
                    }
                    TouchContactPhase::Up | TouchContactPhase::Cancel => {
                        self.held_mouse_buttons.remove(&1);
                        return send_mouse_button(1, false);
                    }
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

        let mut seen_ids = HashSet::with_capacity(frame.contacts.len());
        let mut infos: Vec<POINTER_TOUCH_INFO> = Vec::with_capacity(frame.contacts.len() + self.active_touch_contacts.len());

        for c in &frame.contacts {
            seen_ids.insert(c.pointer_id);
            let (px, py, _, _) = compute_virtual_desk_abs(c.x, c.y, mon, (vx, vy, vw, vh));
            let already_active = self.active_touch_contacts.contains_key(&c.pointer_id);
            let flags = match c.phase {
                TouchContactPhase::Down => {
                    self.active_touch_contacts.insert(c.pointer_id, (px, py));
                    if already_active {
                        POINTER_FLAG_UPDATE | POINTER_FLAG_INRANGE | POINTER_FLAG_INCONTACT
                    } else {
                        POINTER_FLAG_DOWN | POINTER_FLAG_INRANGE | POINTER_FLAG_INCONTACT
                    }
                }
                TouchContactPhase::Move => {
                    self.active_touch_contacts.insert(c.pointer_id, (px, py));
                    if already_active {
                        POINTER_FLAG_UPDATE | POINTER_FLAG_INRANGE | POINTER_FLAG_INCONTACT
                    } else {
                        POINTER_FLAG_DOWN | POINTER_FLAG_INRANGE | POINTER_FLAG_INCONTACT
                    }
                }
                TouchContactPhase::Up => {
                    self.active_touch_contacts.remove(&c.pointer_id);
                    if !already_active {
                        continue;
                    }
                    POINTER_FLAG_UP
                }
                TouchContactPhase::Cancel => {
                    self.active_touch_contacts.remove(&c.pointer_id);
                    if !already_active {
                        continue;
                    }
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
        for (&pid, &(px, py)) in &self.active_touch_contacts {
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
        unsafe { InjectTouchInput(&infos).is_ok() }
    }

    #[cfg(windows)]
    fn inject_windows(&mut self, kind: &InputKind) -> bool {
        match kind {
            InputKind::Key(k) => {
                let vk = k.vk_code as u16;
                let scan = k.scan_code as u16;
                let extended = k.extended || is_extended_vk(vk);
                if k.pressed {
                    self.held_keys.insert((vk, scan, extended));
                } else {
                    self.held_keys.retain(|&(hvk, _, hext)| !(hvk == vk && hext == extended));
                }
                send_vk(vk, scan, extended, k.pressed)
            }
            InputKind::MouseAbs(m) => send_mouse_abs_on_monitor(
                m.x.clamp(0.0, 1.0),
                m.y.clamp(0.0, 1.0),
                self.target_monitor_rect,
            ),
            InputKind::MouseRel(m) => send_mouse_rel(m.dx, m.dy),
            InputKind::MouseButton(b) => {
                if b.pressed {
                    self.held_mouse_buttons.insert(b.button);
                } else {
                    self.held_mouse_buttons.remove(&b.button);
                }
                send_mouse_button(b.button, b.pressed)
            }
            InputKind::MouseWheel(w) => send_mouse_wheel(w.dx, w.dy),
            InputKind::TextInput(t) => send_unicode_text(&t.content),
            InputKind::Gamepad(_) => true,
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
fn send_mouse_wheel(dx: i32, dy: i32) -> bool {
    use windows::Win32::UI::Input::KeyboardAndMouse::*;
    let mut ok = true;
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
            ok &= SendInput(&[input], std::mem::size_of::<INPUT>() as i32) > 0;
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
            ok &= SendInput(&[input], std::mem::size_of::<INPUT>() as i32) > 0;
        }
    }
    ok
}

#[cfg(windows)]
fn flush_unicode_units(units: &mut Vec<u16>) -> bool {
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
    units.clear();
    unsafe { SendInput(&inputs, std::mem::size_of::<INPUT>() as i32) > 0 }
}

#[cfg(windows)]
/// Sends a printable ASCII character via real hardware virtual-key + scan-code events (`VkKeyScanExW`
/// + `MapVirtualKeyW`), which Windows 11 `LogonUI` PIN/password fields and secure dialogs accept
/// reliably (unlike `KEYEVENTF_UNICODE` / `VK_PACKET` which LogonUI silently ignores!).
pub(crate) fn send_ascii_via_vk_scancode(ch: char) -> bool {
    use windows::Win32::UI::Input::KeyboardAndMouse::{
        GetKeyState, GetKeyboardLayout, VkKeyScanExW, VK_CAPITAL,
    };
    if !ch.is_ascii() || ch.is_ascii_control() {
        return false;
    }
    let mapped = unsafe { VkKeyScanExW(ch as u16, GetKeyboardLayout(0)) };
    if mapped == -1 {
        return false;
    }
    let vk = (mapped as u16) & 0x00FF;
    let shift_state = ((mapped as u16) >> 8) & 0x00FF;
    // Skip exotic AltGr/Ctrl combinations (bits 1/2); let KEYEVENTF_UNICODE handle those.
    if (shift_state & 0x06) != 0 || vk == 0 {
        return false;
    }
    let caps_on = unsafe { (GetKeyState(VK_CAPITAL.0 as i32) & 1) != 0 };
    let need_shift = ((shift_state & 0x01) != 0) ^ (ch.is_ascii_alphabetic() && caps_on);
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
fn send_unicode_text(text: &str) -> bool {
    let locked = crate::system_ops::is_workstation_locked();
    let mut ok = true;
    let mut units = Vec::with_capacity(text.len());
    let mut chars = text.chars().peekable();
    while let Some(ch) = chars.next() {
        match ch {
            '\r' => {
                if chars.peek() == Some(&'\n') {
                    let _ = chars.next();
                }
                ok &= flush_unicode_units(&mut units);
                ok &= send_vk(0x0D, 0, false, true);
                ok &= send_vk(0x0D, 0, false, false);
            }
            '\n' => {
                ok &= flush_unicode_units(&mut units);
                ok &= send_vk(0x0D, 0, false, true);
                ok &= send_vk(0x0D, 0, false, false);
            }
            '\t' => {
                ok &= flush_unicode_units(&mut units);
                ok &= send_vk(0x09, 0, false, true);
                ok &= send_vk(0x09, 0, false, false);
            }
            '\x08' => {
                ok &= flush_unicode_units(&mut units);
                ok &= send_vk(0x08, 0, false, true);
                ok &= send_vk(0x08, 0, false, false);
            }
            // On Win11 LogonUI (locked desktop), send ASCII via hardware VK+scancode because
            // LogonUI silently drops KEYEVENTF_UNICODE (VK_PACKET). On the normal desktop, keep
            // KEYEVENTF_UNICODE so active CJK IMEs (Pinyin/WeType) never hijack literal ASCII/URLs.
            c if locked && c.is_ascii() && !c.is_ascii_control() => {
                ok &= flush_unicode_units(&mut units);
                if !send_ascii_via_vk_scancode(c) {
                    let mut buf = [0u16; 2];
                    for &u in c.encode_utf16(&mut buf).iter() {
                        units.push(u);
                    }
                }
            }
            _ => {
                let mut buf = [0u16; 2];
                for &u in ch.encode_utf16(&mut buf).iter() {
                    units.push(u);
                }
            }
        }
    }
    ok &= flush_unicode_units(&mut units);
    ok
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
