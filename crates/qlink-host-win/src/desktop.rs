//! Thread-local desktop binding using only access granted to the current process.
//! This does not elevate privileges or switch the visible workstation desktop.
use anyhow::Result;
use windows::Win32::System::StationsAndDesktops::{
    CloseDesktop, GetThreadDesktop, OpenInputDesktop, SetThreadDesktop, HDESK,
    DESKTOP_CONTROL_FLAGS, DESKTOP_CREATEWINDOW, DESKTOP_READOBJECTS, DESKTOP_WRITEOBJECTS,
};
use windows::Win32::System::Threading::GetCurrentThreadId;

/// Full interactive desktop access mask (includes `DESKTOP_HOOKCONTROL`, `DESKTOP_JOURNALPLAYBACK`,
/// `DESKTOP_SWITCHDESKTOP`, `DESKTOP_READOBJECTS`, `DESKTOP_WRITEOBJECTS`, `DESKTOP_CREATEWINDOW`, etc.)
/// so `SetThreadDesktop` NEVER strips rights required by Win32 `SendInput`.
const DESKTOP_FULL_ACCESS: u32 = 0x01FF;
/// Win32 `MAXIMUM_ALLOWED` — asks the kernel for the maximum access permitted by the caller's token.
const ACCESS_MAXIMUM_ALLOWED: u32 = 0x0200_0000;

pub struct InputDesktop {
    original: HDESK,
    owned: Option<HDESK>,
    // SetThreadDesktop and restoration must run on the same thread.
    _thread_local: std::marker::PhantomData<std::rc::Rc<()>>,
}

impl InputDesktop {
    pub fn new() -> Result<Self> {
        let mut binding = Self {
            original: unsafe { GetThreadDesktop(GetCurrentThreadId())? },
            owned: None,
            _thread_local: std::marker::PhantomData,
        };
        binding.refresh()?;
        Ok(binding)
    }

    /// Called before capture initialization or when `SendInput` / capture reports access loss.
    /// Requests `MAXIMUM_ALLOWED` first (then `DESKTOP_FULL_ACCESS`, then minimal read/write)
    /// so `SetThreadDesktop` never downgrades a thread's native desktop permissions.
    pub fn refresh(&mut self) -> Result<()> {
        unsafe {
            let open_with = |mask: u32| {
                OpenInputDesktop(
                    DESKTOP_CONTROL_FLAGS(0),
                    false,
                    windows::Win32::System::StationsAndDesktops::DESKTOP_ACCESS_FLAGS(mask),
                )
            };
            let next = open_with(ACCESS_MAXIMUM_ALLOWED)
                .or_else(|_| open_with(DESKTOP_FULL_ACCESS))
                .or_else(|_| {
                    open_with(
                        DESKTOP_READOBJECTS.0 | DESKTOP_WRITEOBJECTS.0 | DESKTOP_CREATEWINDOW.0,
                    )
                })?;
            if let Err(e) = SetThreadDesktop(next) {
                let _ = CloseDesktop(next);
                return Err(e.into());
            }
            if let Some(previous) = self.owned.replace(next) {
                let _ = CloseDesktop(previous);
            }
        }
        Ok(())
    }
}

impl Drop for InputDesktop {
    fn drop(&mut self) {
        unsafe {
            // Windows forbids closing a desktop while this thread is attached to it.
            if SetThreadDesktop(self.original).is_ok() {
                if let Some(desktop) = self.owned.take() {
                    let _ = CloseDesktop(desktop);
                }
            }
        }
    }
}
