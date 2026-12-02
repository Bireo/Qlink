//! Windows Workstation Lock helper (`LockWorkStation`).

use anyhow::Result;

/// Locks the Windows interactive desktop immediately (equivalent to `Win + L`).
pub fn lock_workstation() -> Result<()> {
    #[cfg(windows)]
    unsafe {
        windows::Win32::System::Shutdown::LockWorkStation()?;
        tracing::info!("Windows workstation locked via LockWorkStation()");
        Ok(())
    }
    #[cfg(not(windows))]
    {
        tracing::warn!("lock_workstation() is only supported on Windows hosts");
        Ok(())
    }
}
