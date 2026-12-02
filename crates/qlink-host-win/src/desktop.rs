//! Thread-local desktop binding using only access granted to the current process.
//! This does not elevate privileges or switch the visible workstation desktop.
use anyhow::Result;
use windows::Win32::System::StationsAndDesktops::{
    CloseDesktop, GetThreadDesktop, OpenInputDesktop, SetThreadDesktop, HDESK,
    DESKTOP_CONTROL_FLAGS, DESKTOP_CREATEWINDOW, DESKTOP_READOBJECTS, DESKTOP_WRITEOBJECTS,
};
use windows::Win32::System::Threading::GetCurrentThreadId;

pub struct InputDesktop {
    original: HDESK,
    owned: Option<HDESK>,
    // SetThreadDesktop and restoration must run on the same capture thread.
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

    /// Called before capture initialization and when capture reports access loss.
    /// Access denied is returned to the caller, never worked around.
    pub fn refresh(&mut self) -> Result<()> {
        unsafe {
            let next = OpenInputDesktop(
                DESKTOP_CONTROL_FLAGS(0), false,
                windows::Win32::System::StationsAndDesktops::DESKTOP_ACCESS_FLAGS(
                    DESKTOP_READOBJECTS.0 | DESKTOP_WRITEOBJECTS.0 | DESKTOP_CREATEWINDOW.0,
                ),
            )?;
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
