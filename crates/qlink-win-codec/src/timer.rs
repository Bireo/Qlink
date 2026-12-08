//! High-resolution Windows 10/11 timer & EcoQoS opt-out helpers.
//!
//! Starting with Windows 11, windowless background processes (`CREATE_NO_WINDOW`) have
//! `timeBeginPeriod(1)` ignored unless `PROCESS_POWER_THROTTLING_IGNORE_TIMER_RESOLUTION`
//! is explicitly cleared via `SetProcessInformation`. Without this, every `std::thread::sleep`
//! (even 250us!) is rounded up to 15.625ms, capping async MFT and frame-pacing loops to ~20-40 FPS.

use std::time::Duration;
use windows::core::{s, PCWSTR};
use windows::Win32::Foundation::{CloseHandle, HANDLE};
use windows::Win32::System::LibraryLoader::{GetProcAddress, LoadLibraryA};
use windows::Win32::System::Threading::{
    CreateWaitableTimerExW, GetCurrentProcess, GetCurrentThread, ProcessPowerThrottling,
    SetProcessInformation, SetThreadPriority, SetWaitableTimer, WaitForSingleObject,
    CREATE_WAITABLE_TIMER_HIGH_RESOLUTION, INFINITE, PROCESS_POWER_THROTTLING_CURRENT_VERSION,
    PROCESS_POWER_THROTTLING_EXECUTION_SPEED, PROCESS_POWER_THROTTLING_STATE,
    THREAD_PRIORITY_ABOVE_NORMAL, THREAD_PRIORITY_HIGHEST, TIMER_ALL_ACCESS,
};

/// `PROCESS_POWER_THROTTLING_IGNORE_TIMER_RESOLUTION` (Windows 11 22H2+ SDK constant = 0x4).
const PROCESS_POWER_THROTTLING_IGNORE_TIMER_RESOLUTION: u32 = 0x4;

/// Opts the current process out of Windows 11 timer-resolution throttling and EcoQoS core
/// throttling, and requests 1ms multimedia timer granularity.
pub fn disable_win11_timer_and_power_throttling() {
    unsafe {
        // Opt out of Windows 11 timer-resolution throttling + EcoQoS efficiency-core parking
        let state = PROCESS_POWER_THROTTLING_STATE {
            Version: PROCESS_POWER_THROTTLING_CURRENT_VERSION,
            ControlMask: PROCESS_POWER_THROTTLING_EXECUTION_SPEED
                | PROCESS_POWER_THROTTLING_IGNORE_TIMER_RESOLUTION,
            StateMask: 0,
        };
        let _ = SetProcessInformation(
            GetCurrentProcess(),
            ProcessPowerThrottling,
            (&state as *const PROCESS_POWER_THROTTLING_STATE).cast(),
            std::mem::size_of::<PROCESS_POWER_THROTTLING_STATE>() as u32,
        );

        // Request 1ms multimedia timer period (best-effort; paired with high-res waitable timers)
        if let Ok(mm_mod) = LoadLibraryA(s!("winmm.dll")) {
            if let Some(f) = GetProcAddress(mm_mod, s!("timeBeginPeriod")) {
                type TimeBeginFn = unsafe extern "system" fn(u32) -> u32;
                let time_begin: TimeBeginFn = std::mem::transmute(f);
                let _ = time_begin(1);
            }
        }
    }
}

/// Elevates the current capture/encode worker thread slightly above normal priority so
/// desktop capture and hardware encode are never starved by background apps or indexers.
pub fn boost_media_thread_priority() {
    unsafe {
        let _ = SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_ABOVE_NORMAL);
    }
}

/// Elevates interactive input-injection threads to `THREAD_PRIORITY_HIGHEST` (strictly below
/// `TIME_CRITICAL` so OS `audiodg.exe` real-time audio deadlines are never preempted, while
/// still preempting media capture/encode/UI threads under heavy CPU contention).
pub fn boost_input_thread_priority() {
    unsafe {
        let _ = SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_HIGHEST);
    }
}

/// Reusable 0.5ms-precision Windows waitable timer (`CREATE_WAITABLE_TIMER_HIGH_RESOLUTION`).
/// Works reliably even on Windows 11 background processes without burning CPU spin cycles.
pub struct HiResWaiter {
    handle: Option<HANDLE>,
}

// Each `HiResWaiter` owns a distinct OS kernel waitable timer handle (`HANDLE` is safe to move across threads).
unsafe impl Send for HiResWaiter {}

impl HiResWaiter {
    pub fn new() -> Self {
        let handle = unsafe {
            CreateWaitableTimerExW(
                None,
                PCWSTR::null(),
                CREATE_WAITABLE_TIMER_HIGH_RESOLUTION,
                TIMER_ALL_ACCESS.0,
            )
            .ok()
            .filter(|h| !h.is_invalid())
        };
        Self { handle }
    }

    /// Sleeps for `dur` using the high-resolution waitable timer (falling back to `thread::sleep`
    /// only on pre-1803 Windows where `CREATE_WAITABLE_TIMER_HIGH_RESOLUTION` is unavailable).
    pub fn sleep_for(&self, dur: Duration) {
        if dur.is_zero() {
            return;
        }
        if let Some(h) = self.handle {
            // Relative due time in negative 100-nanosecond intervals.
            let ticks_100ns = (dur.as_nanos() / 100).clamp(1, i64::MAX as u128) as i64;
            let due_time = -ticks_100ns;
            unsafe {
                if SetWaitableTimer(h, &due_time, 0, None, None, false).is_ok() {
                    let _ = WaitForSingleObject(h, INFINITE);
                    return;
                }
            }
        }
        std::thread::sleep(dur);
    }
}

impl Default for HiResWaiter {
    fn default() -> Self {
        Self::new()
    }
}

impl Drop for HiResWaiter {
    fn drop(&mut self) {
        if let Some(h) = self.handle.take() {
            unsafe {
                let _ = CloseHandle(h);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Instant;

    #[test]
    fn hi_res_waiter_achieves_sub_4ms_granularity() {
        disable_win11_timer_and_power_throttling();
        let waiter = HiResWaiter::new();
        // Warm up one tick
        waiter.sleep_for(Duration::from_millis(1));
        let start = Instant::now();
        for _ in 0..10 {
            waiter.sleep_for(Duration::from_micros(500));
        }
        let avg_ms = start.elapsed().as_secs_f64() * 1000.0 / 10.0;
        // Must NEVER degrade to Windows' 15.625ms legacy tick!
        assert!(
            avg_ms < 4.5,
            "HiResWaiter avg sleep for 0.5ms was {avg_ms:.2}ms (expected <4.5ms, not 15.6ms)"
        );
    }
}
