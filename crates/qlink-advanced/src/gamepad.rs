//! Virtual Xbox 360 Controller (`ViGEmBus` Dynamic FFI) + Local XInput Poller & Rumble.
//!
//! Zero compile-time C/C++ SDK dependencies:
//! - **Host side ([`VirtualGamepadHub`])**: Dynamically loads `ViGEmClient.dll` at runtime,
//!   manages up to 4 virtual Xbox 360 slots (`0..3`), converts [`GamepadState`] directly to
//!   the exact C ABI `XUSB_REPORT`, and forwards real game force-feedback motor values back
//!   as [`GamepadRumble`] over Control Stream 0!
//! - **Viewer side ([`XInputControllerHost`])**: Dynamically loads `xinput1_4.dll` (or fallback
//!   `xinput1_3.dll` / `xinput9_1_0.dll`) to poll up to 4 connected physical gamepads and apply
//!   incoming [`GamepadRumble`] vibration motors in real time!

use qlink_proto::control::{GamepadRumble, GamepadState};
use tokio::sync::mpsc;

/// Exact C ABI layout of `XUSB_REPORT` from Nefarius ViGEmClient (`ViGEm/Common.h`).
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct XusbReport {
    pub w_buttons: u16,
    pub b_left_trigger: u8,
    pub b_right_trigger: u8,
    pub s_thumb_lx: i16,
    pub s_thumb_ly: i16,
    pub s_thumb_rx: i16,
    pub s_thumb_ry: i16,
}

impl From<&GamepadState> for XusbReport {
    fn from(s: &GamepadState) -> Self {
        Self {
            w_buttons: (s.buttons & 0xFFFF) as u16,
            b_left_trigger: s.left_trigger.min(255) as u8,
            b_right_trigger: s.right_trigger.min(255) as u8,
            s_thumb_lx: s.left_x.clamp(i16::MIN as i32, i16::MAX as i32) as i16,
            s_thumb_ly: s.left_y.clamp(i16::MIN as i32, i16::MAX as i32) as i16,
            s_thumb_rx: s.right_x.clamp(i16::MIN as i32, i16::MAX as i32) as i16,
            s_thumb_ry: s.right_y.clamp(i16::MIN as i32, i16::MAX as i32) as i16,
        }
    }
}

/// Host-side 4-slot virtual Xbox 360 controller hub (graceful no-op if `ViGEmClient.dll` is absent).
pub struct VirtualGamepadHub {
    #[cfg(windows)]
    inner: Option<win_vigem::VigemRuntime>,
    #[cfg(not(windows))]
    _phantom: (),
}

impl VirtualGamepadHub {
    /// Probes for `ViGEmClient.dll` and connects to the ViGEmBus kernel driver if installed.
    pub fn open(rumble_tx: mpsc::Sender<GamepadRumble>) -> Self {
        #[cfg(windows)]
        {
            match win_vigem::VigemRuntime::try_load(rumble_tx) {
                Ok(rt) => {
                    tracing::info!("ViGEmBus virtual Xbox 360 gamepad driver connected");
                    Self { inner: Some(rt) }
                }
                Err(reason) => {
                    tracing::info!(
                        reason = %reason,
                        "ViGEmBus virtual gamepad unavailable (install ViGEmBus + place ViGEmClient.dll to enable)"
                    );
                    Self { inner: None }
                }
            }
        }
        #[cfg(not(windows))]
        {
            let _ = rumble_tx;
            Self { _phantom: () }
        }
    }

    pub fn driver_ready(&self) -> bool {
        #[cfg(windows)]
        {
            self.inner.is_some()
        }
        #[cfg(not(windows))]
        {
            false
        }
    }

    /// Applies one incoming [`GamepadState`] update (auto-plugging slot `0..3` on first use).
    pub fn submit(&mut self, state: &GamepadState) {
        #[cfg(windows)]
        if let Some(ref mut rt) = self.inner {
            rt.submit(state);
        }
        #[cfg(not(windows))]
        let _ = state;
    }

    /// Resets all active virtual controllers to neutral (called on Viewer disconnect).
    pub fn reset_all(&mut self) {
        #[cfg(windows)]
        if let Some(ref mut rt) = self.inner {
            rt.reset_all();
        }
    }
}

/// Viewer-side physical XInput controller poller + force-feedback rumble actuator.
pub struct XInputControllerHost {
    #[cfg(windows)]
    inner: Option<win_xinput::XInputRuntime>,
    last_states: [Option<GamepadState>; 4],
}

impl XInputControllerHost {
    pub fn open() -> Self {
        #[cfg(windows)]
        {
            let inner = win_xinput::XInputRuntime::try_load();
            if inner.is_some() {
                tracing::info!("Windows XInput gamepad poller ready (slots 0..3)");
            }
            Self {
                inner,
                last_states: [None, None, None, None],
            }
        }
        #[cfg(not(windows))]
        {
            Self {
                last_states: [None, None, None, None],
            }
        }
    }

    pub fn available(&self) -> bool {
        #[cfg(windows)]
        {
            self.inner.is_some()
        }
        #[cfg(not(windows))]
        {
            false
        }
    }

    /// Polls all 4 XInput slots and returns only slots whose button/axis state changed.
    pub fn poll_changes(&mut self) -> Vec<GamepadState> {
        let mut out = Vec::new();
        #[cfg(windows)]
        if let Some(ref rt) = self.inner {
            for slot in 0..4u32 {
                if let Some(state) = rt.get_state(slot) {
                    if self.last_states[slot as usize].as_ref() != Some(&state) {
                        self.last_states[slot as usize] = Some(state.clone());
                        out.push(state);
                    }
                } else {
                    self.last_states[slot as usize] = None;
                }
            }
        }
        out
    }

    /// Applies incoming Host `GamepadRumble` (0..255 motors) to the local physical XInput controller.
    pub fn set_rumble(&self, rumble: &GamepadRumble) {
        #[cfg(windows)]
        if let Some(ref rt) = self.inner {
            rt.set_rumble(rumble);
        }
        #[cfg(not(windows))]
        let _ = rumble;
    }
}

#[cfg(windows)]
mod win_vigem {
    use super::XusbReport;
    use qlink_proto::control::{GamepadRumble, GamepadState};
    use std::ffi::c_void;
    use tokio::sync::mpsc;
    use windows::core::{s, w, PCSTR};
    use windows::Win32::Foundation::{FreeLibrary, HMODULE};
    use windows::Win32::System::LibraryLoader::{GetProcAddress, LoadLibraryW};

    const VIGEM_ERROR_NONE: u32 = 0x2000_0000;

    type PVigemClient = *mut c_void;
    type PVigemTarget = *mut c_void;
    type X360NotifyCb = unsafe extern "system" fn(
        client: PVigemClient,
        target: PVigemTarget,
        large_motor: u8,
        small_motor: u8,
        led_number: u8,
        user_data: *mut c_void,
    );

    type FnAlloc = unsafe extern "C" fn() -> PVigemClient;
    type FnFree = unsafe extern "C" fn(PVigemClient);
    type FnConnect = unsafe extern "C" fn(PVigemClient) -> u32;
    type FnDisconnect = unsafe extern "C" fn(PVigemClient);
    type FnTargetX360Alloc = unsafe extern "C" fn() -> PVigemTarget;
    type FnTargetFree = unsafe extern "C" fn(PVigemTarget);
    type FnTargetAdd = unsafe extern "C" fn(PVigemClient, PVigemTarget) -> u32;
    type FnTargetRemove = unsafe extern "C" fn(PVigemClient, PVigemTarget) -> u32;
    type FnX360Update = unsafe extern "C" fn(PVigemClient, PVigemTarget, XusbReport) -> u32;
    type FnX360RegNotify = unsafe extern "C" fn(
        PVigemClient,
        PVigemTarget,
        X360NotifyCb,
        *mut c_void,
    ) -> u32;

    struct RumbleCbCtx {
        slot: u32,
        tx: mpsc::Sender<GamepadRumble>,
    }

    unsafe extern "system" fn vigem_rumble_trampoline(
        _client: PVigemClient,
        _target: PVigemTarget,
        large_motor: u8,
        small_motor: u8,
        _led_number: u8,
        user_data: *mut c_void,
    ) {
        if user_data.is_null() {
            return;
        }
        let ctx = &*(user_data as *const RumbleCbCtx);
        let _ = ctx.tx.try_send(GamepadRumble {
            slot: ctx.slot,
            left_motor: u32::from(large_motor),
            right_motor: u32::from(small_motor),
        });
    }

    struct SlotHandle {
        target: PVigemTarget,
        cb_ctx: Box<RumbleCbCtx>,
    }

    pub struct VigemRuntime {
        dll: HMODULE,
        client: PVigemClient,
        slots: [Option<SlotHandle>; 4],
        rumble_tx: mpsc::Sender<GamepadRumble>,
        fn_free: FnFree,
        fn_disconnect: FnDisconnect,
        fn_x360_alloc: FnTargetX360Alloc,
        fn_target_free: FnTargetFree,
        fn_target_add: FnTargetAdd,
        fn_target_remove: FnTargetRemove,
        fn_x360_update: FnX360Update,
        fn_x360_reg_notify: Option<FnX360RegNotify>,
    }

    unsafe fn sym<T>(dll: HMODULE, name: PCSTR) -> Option<T> {
        let addr = GetProcAddress(dll, name)?;
        Some(std::mem::transmute_copy(&addr))
    }

    impl VigemRuntime {
        pub fn try_load(rumble_tx: mpsc::Sender<GamepadRumble>) -> Result<Self, String> {
            unsafe {
                let dll = LoadLibraryW(w!("ViGEmClient.dll"))
                    .map_err(|e| format!("LoadLibraryW(ViGEmClient.dll) failed: {e}"))?;

                let fn_alloc: FnAlloc = sym(dll, s!("vigem_alloc"))
                    .ok_or_else(|| "missing vigem_alloc".to_string())?;
                let fn_free: FnFree = sym(dll, s!("vigem_free"))
                    .ok_or_else(|| "missing vigem_free".to_string())?;
                let fn_connect: FnConnect = sym(dll, s!("vigem_connect"))
                    .ok_or_else(|| "missing vigem_connect".to_string())?;
                let fn_disconnect: FnDisconnect = sym(dll, s!("vigem_disconnect"))
                    .ok_or_else(|| "missing vigem_disconnect".to_string())?;
                let fn_x360_alloc: FnTargetX360Alloc = sym(dll, s!("vigem_target_x360_alloc"))
                    .ok_or_else(|| "missing vigem_target_x360_alloc".to_string())?;
                let fn_target_free: FnTargetFree = sym(dll, s!("vigem_target_free"))
                    .ok_or_else(|| "missing vigem_target_free".to_string())?;
                let fn_target_add: FnTargetAdd = sym(dll, s!("vigem_target_add"))
                    .ok_or_else(|| "missing vigem_target_add".to_string())?;
                let fn_target_remove: FnTargetRemove = sym(dll, s!("vigem_target_remove"))
                    .ok_or_else(|| "missing vigem_target_remove".to_string())?;
                let fn_x360_update: FnX360Update = sym(dll, s!("vigem_target_x360_update"))
                    .ok_or_else(|| "missing vigem_target_x360_update".to_string())?;
                let fn_x360_reg_notify: Option<FnX360RegNotify> =
                    sym(dll, s!("vigem_target_x360_register_notification"));

                let client = fn_alloc();
                if client.is_null() {
                    let _ = FreeLibrary(dll);
                    return Err("vigem_alloc returned null".into());
                }
                let rc = fn_connect(client);
                if rc != VIGEM_ERROR_NONE {
                    fn_free(client);
                    let _ = FreeLibrary(dll);
                    return Err(format!("vigem_connect failed with 0x{rc:08X}"));
                }

                Ok(Self {
                    dll,
                    client,
                    slots: [None, None, None, None],
                    rumble_tx,
                    fn_free,
                    fn_disconnect,
                    fn_x360_alloc,
                    fn_target_free,
                    fn_target_add,
                    fn_target_remove,
                    fn_x360_update,
                    fn_x360_reg_notify,
                })
            }
        }

        pub fn submit(&mut self, state: &GamepadState) {
            let slot = (state.slot as usize).min(3);
            unsafe {
                if self.slots[slot].is_none() {
                    let target = (self.fn_x360_alloc)();
                    if target.is_null() {
                        return;
                    }
                    if (self.fn_target_add)(self.client, target) != VIGEM_ERROR_NONE {
                        (self.fn_target_free)(target);
                        return;
                    }
                    let mut cb_ctx = Box::new(RumbleCbCtx {
                        slot: slot as u32,
                        tx: self.rumble_tx.clone(),
                    });
                    if let Some(reg) = self.fn_x360_reg_notify {
                        let ptr = (&mut *cb_ctx) as *mut RumbleCbCtx as *mut c_void;
                        let _ = reg(self.client, target, vigem_rumble_trampoline, ptr);
                    }
                    self.slots[slot] = Some(SlotHandle { target, cb_ctx });
                    tracing::info!(slot, "Plugged virtual Xbox 360 controller via ViGEmBus");
                }
                if let Some(ref handle) = self.slots[slot] {
                    let report = XusbReport::from(state);
                    let _ = (self.fn_x360_update)(self.client, handle.target, report);
                }
            }
        }

        pub fn reset_all(&mut self) {
            unsafe {
                let neutral = XusbReport::default();
                for slot in self.slots.iter().flatten() {
                    let _ = (self.fn_x360_update)(self.client, slot.target, neutral);
                }
            }
        }
    }

    impl Drop for VigemRuntime {
        fn drop(&mut self) {
            unsafe {
                for slot in &mut self.slots {
                    if let Some(handle) = slot.take() {
                        let _ = (self.fn_target_remove)(self.client, handle.target);
                        (self.fn_target_free)(handle.target);
                        drop(handle.cb_ctx);
                    }
                }
                (self.fn_disconnect)(self.client);
                (self.fn_free)(self.client);
                let _ = FreeLibrary(self.dll);
            }
        }
    }
}

#[cfg(windows)]
mod win_xinput {
    use super::XusbReport;
    use qlink_proto::control::{GamepadRumble, GamepadState};
    use windows::core::{s, w};
    use windows::Win32::Foundation::{FreeLibrary, HMODULE};
    use windows::Win32::System::LibraryLoader::{GetProcAddress, LoadLibraryW};

    #[repr(C)]
    #[derive(Default)]
    struct XInputState {
        dw_packet_number: u32,
        gamepad: XusbReport,
    }

    #[repr(C)]
    struct XInputVibration {
        w_left_motor_speed: u16,
        w_right_motor_speed: u16,
    }

    type FnGetState = unsafe extern "system" fn(u32, *mut XInputState) -> u32;
    type FnSetState = unsafe extern "system" fn(u32, *mut XInputVibration) -> u32;

    pub struct XInputRuntime {
        dll: HMODULE,
        fn_get_state: FnGetState,
        fn_set_state: Option<FnSetState>,
    }

    impl XInputRuntime {
        pub fn try_load() -> Option<Self> {
            unsafe {
                let dll = LoadLibraryW(w!("xinput1_4.dll"))
                    .or_else(|_| LoadLibraryW(w!("xinput1_3.dll")))
                    .or_else(|_| LoadLibraryW(w!("xinput9_1_0.dll")))
                    .ok()?;
                let get_addr = GetProcAddress(dll, s!("XInputGetState"))?;
                let fn_get_state: FnGetState = std::mem::transmute(get_addr);
                let fn_set_state: Option<FnSetState> =
                    GetProcAddress(dll, s!("XInputSetState")).map(|a| std::mem::transmute(a));
                Some(Self {
                    dll,
                    fn_get_state,
                    fn_set_state,
                })
            }
        }

        pub fn get_state(&self, slot: u32) -> Option<GamepadState> {
            unsafe {
                let mut st = XInputState::default();
                if (self.fn_get_state)(slot, &mut st) != 0 {
                    return None;
                }
                Some(GamepadState {
                    slot,
                    buttons: u32::from(st.gamepad.w_buttons),
                    left_trigger: u32::from(st.gamepad.b_left_trigger),
                    right_trigger: u32::from(st.gamepad.b_right_trigger),
                    left_x: i32::from(st.gamepad.s_thumb_lx),
                    left_y: i32::from(st.gamepad.s_thumb_ly),
                    right_x: i32::from(st.gamepad.s_thumb_rx),
                    right_y: i32::from(st.gamepad.s_thumb_ry),
                })
            }
        }

        pub fn set_rumble(&self, rumble: &GamepadRumble) {
            let Some(set_fn) = self.fn_set_state else {
                return;
            };
            unsafe {
                // Scale 0..255 -> 0..65535 (XInput 16-bit motor range)
                let mut vib = XInputVibration {
                    w_left_motor_speed: (rumble.left_motor.min(255) as u16) * 257,
                    w_right_motor_speed: (rumble.right_motor.min(255) as u16) * 257,
                };
                let _ = set_fn(rumble.slot.min(3), &mut vib);
            }
        }
    }

    impl Drop for XInputRuntime {
        fn drop(&mut self) {
            unsafe {
                let _ = FreeLibrary(self.dll);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn xusb_report_matches_c_abi_size_and_clamps_values() {
        assert_eq!(std::mem::size_of::<XusbReport>(), 12);
        let state = GamepadState {
            slot: 0,
            buttons: 0x1001,
            left_trigger: 300,
            right_trigger: 128,
            left_x: 40_000,
            left_y: -40_000,
            right_x: 1234,
            right_y: -5678,
        };
        let r = XusbReport::from(&state);
        assert_eq!(r.w_buttons, 0x1001);
        assert_eq!(r.b_left_trigger, 255);
        assert_eq!(r.b_right_trigger, 128);
        assert_eq!(r.s_thumb_lx, i16::MAX);
        assert_eq!(r.s_thumb_ly, i16::MIN);
        assert_eq!(r.s_thumb_rx, 1234);
        assert_eq!(r.s_thumb_ry, -5678);
    }
}
