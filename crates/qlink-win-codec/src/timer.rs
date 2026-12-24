//! High-resolution Windows 10/11 timer & EcoQoS opt-out helpers.
//!
//! Starting with Windows 11, windowless background processes (`CREATE_NO_WINDOW`) have
//! `timeBeginPeriod(1)` ignored unless `PROCESS_POWER_THROTTLING_IGNORE_TIMER_RESOLUTION`
//! is explicitly cleared via `SetProcessInformation`. Without this, every `std::thread::sleep`
//! (even 250us!) is rounded up to 15.625ms, capping async MFT and frame-pacing loops to ~20-40 FPS.

use std::marker::PhantomData;
use std::time::Duration;
use windows::core::{s, w, PCWSTR};
use windows::Win32::Foundation::{CloseHandle, HANDLE};
use windows::Win32::System::LibraryLoader::{GetProcAddress, LoadLibraryA};
use windows::Win32::System::Threading::{
    AvRevertMmThreadCharacteristics, AvSetMmThreadCharacteristicsW, CreateWaitableTimerExW,
    GetCurrentProcess, GetCurrentThread, ProcessPowerThrottling, SetProcessInformation,
    SetThreadPriority, SetWaitableTimer, WaitForSingleObject,
    CREATE_WAITABLE_TIMER_HIGH_RESOLUTION, INFINITE, PROCESS_POWER_THROTTLING_CURRENT_VERSION,
    PROCESS_POWER_THROTTLING_EXECUTION_SPEED, PROCESS_POWER_THROTTLING_STATE,
    THREAD_PRIORITY_ABOVE_NORMAL, TIMER_ALL_ACCESS,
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

#[cfg(test)]
thread_local! {
    static TEST_MMCSS_REVERT_COUNT: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

fn is_mmcss_disabled() -> bool {
    std::env::var_os("QLINK_DISABLE_MMCSS")
        .and_then(|v| v.into_string().ok())
        .is_some_and(|v| {
            let trimmed = v.trim();
            trimmed == "1"
                || trimmed.eq_ignore_ascii_case("true")
                || trimmed.eq_ignore_ascii_case("on")
        })
}

/// RAII guard for Windows Multimedia Class Scheduler Service (MMCSS) thread registration.
///
/// Registers the current thread with `"Games"` or `"Pro Audio"` via `AvSetMmThreadCharacteristicsW`
/// and automatically reverts registration on `Drop` (normal exit, early return, or panic unwind).
/// Intentionally `!Send` and `!Sync` because `AvRevertMmThreadCharacteristics` has thread affinity.
pub struct MmcssGuard {
    #[cfg(windows)]
    handle: Option<HANDLE>,
    _not_send_sync: PhantomData<*mut ()>,
}

impl MmcssGuard {
    /// Registers the current thread with the specified MMCSS task (`"Games"` or `"Pro Audio"`).
    ///
    /// Reads `QLINK_DISABLE_MMCSS` live on every call (never cached via `OnceLock`).
    /// When disabled, unsupported, or on registration failure, safely falls back to
    /// `boost_media_thread_priority()` without panicking.
    pub fn enter(task_name: &str) -> Self {
        #[cfg(not(windows))]
        {
            let _ = task_name;
            Self {
                _not_send_sync: PhantomData,
            }
        }
        #[cfg(windows)]
        {
            if is_mmcss_disabled() {
                tracing::debug!(
                    task_name,
                    "MMCSS disabled via QLINK_DISABLE_MMCSS; falling back to ABOVE_NORMAL"
                );
                boost_media_thread_priority();
                return Self {
                    handle: None,
                    _not_send_sync: PhantomData,
                };
            }

            let wide_name = match task_name {
                "Games" => w!("Games"),
                "Pro Audio" => w!("Pro Audio"),
                other => {
                    tracing::debug!(
                        task_name = other,
                        "Unsupported MMCSS task name; falling back to ABOVE_NORMAL"
                    );
                    boost_media_thread_priority();
                    return Self {
                        handle: None,
                        _not_send_sync: PhantomData,
                    };
                }
            };

            let mut task_index: u32 = 0;
            match unsafe { AvSetMmThreadCharacteristicsW(wide_name, &mut task_index) } {
                Ok(h) if !h.is_invalid() => Self {
                    handle: Some(h),
                    _not_send_sync: PhantomData,
                },
                Ok(_) => {
                    tracing::debug!(
                        task_name,
                        "AvSetMmThreadCharacteristicsW returned invalid handle; falling back to ABOVE_NORMAL"
                    );
                    boost_media_thread_priority();
                    Self {
                        handle: None,
                        _not_send_sync: PhantomData,
                    }
                }
                Err(e) => {
                    tracing::debug!(
                        task_name,
                        error = %e,
                        "AvSetMmThreadCharacteristicsW failed; falling back to ABOVE_NORMAL"
                    );
                    boost_media_thread_priority();
                    Self {
                        handle: None,
                        _not_send_sync: PhantomData,
                    }
                }
            }
        }
    }

    /// Returns `true` if this guard currently holds an active MMCSS registration handle.
    pub fn is_active(&self) -> bool {
        #[cfg(windows)]
        {
            self.handle.is_some()
        }
        #[cfg(not(windows))]
        {
            false
        }
    }
}

impl Drop for MmcssGuard {
    fn drop(&mut self) {
        #[cfg(windows)]
        if let Some(h) = self.handle.take() {
            let res = unsafe { AvRevertMmThreadCharacteristics(h) };
            #[cfg(test)]
            if res.is_ok() {
                TEST_MMCSS_REVERT_COUNT.with(|c| c.set(c.get() + 1));
            }
            if let Err(e) = res {
                tracing::debug!(error = %e, "AvRevertMmThreadCharacteristics failed on drop");
            }
        }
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
    use std::ffi::OsString;
    use std::sync::Mutex;
    use std::time::Instant;

    static ENV_TEST_MUTEX: Mutex<()> = Mutex::new(());

    struct EnvRestore {
        prev: Option<OsString>,
    }

    impl EnvRestore {
        fn capture_and_remove() -> Self {
            let prev = std::env::var_os("QLINK_DISABLE_MMCSS");
            std::env::remove_var("QLINK_DISABLE_MMCSS");
            Self { prev }
        }
    }

    impl Drop for EnvRestore {
        fn drop(&mut self) {
            match self.prev.take() {
                Some(v) => std::env::set_var("QLINK_DISABLE_MMCSS", v),
                None => std::env::remove_var("QLINK_DISABLE_MMCSS"),
            }
        }
    }

    fn mmcss_revert_count() -> usize {
        TEST_MMCSS_REVERT_COUNT.with(|c| c.get())
    }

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

    #[test]
    fn mmcss_guard_games_and_pro_audio_enter_and_drop() {
        let _lock = ENV_TEST_MUTEX.lock().unwrap();
        let _env = EnvRestore::capture_and_remove();

        for task in ["Games", "Pro Audio"] {
            for _ in 0..3 {
                let before = mmcss_revert_count();
                let guard = MmcssGuard::enter(task);
                assert!(
                    guard.is_active(),
                    "expected MMCSS registration to succeed for {task}"
                );
                drop(guard);
                assert_eq!(
                    mmcss_revert_count(),
                    before + 1,
                    "expected AvRevertMmThreadCharacteristics to run on drop for {task}"
                );
            }
        }
    }

    #[test]
    fn mmcss_guard_reverts_on_panic_unwind() {
        let _lock = ENV_TEST_MUTEX.lock().unwrap();
        let _env = EnvRestore::capture_and_remove();

        let before = mmcss_revert_count();
        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let guard = MmcssGuard::enter("Games");
            assert!(guard.is_active());
            let _keep = guard;
            panic!("simulated worker panic to verify MMCSS unwind drop");
        }));
        assert!(result.is_err());
        assert_eq!(
            mmcss_revert_count(),
            before + 1,
            "MmcssGuard must revert handle during panic unwind"
        );
    }

    #[test]
    fn mmcss_guard_live_kill_switch_toggle() {
        let _lock = ENV_TEST_MUTEX.lock().unwrap();
        let _env = EnvRestore::capture_and_remove();

        for val in ["1", "true", "TRUE", "on", "On"] {
            std::env::set_var("QLINK_DISABLE_MMCSS", val);
            let before = mmcss_revert_count();
            let g_games = MmcssGuard::enter("Games");
            let g_audio = MmcssGuard::enter("Pro Audio");
            assert!(
                !g_games.is_active(),
                "QLINK_DISABLE_MMCSS={val} should disable Games MMCSS"
            );
            assert!(
                !g_audio.is_active(),
                "QLINK_DISABLE_MMCSS={val} should disable Pro Audio MMCSS"
            );
            drop(g_games);
            drop(g_audio);
            assert_eq!(mmcss_revert_count(), before);
        }

        // Clearing the env var in the same process must re-enable MMCSS immediately (no OnceLock).
        std::env::remove_var("QLINK_DISABLE_MMCSS");
        let guard = MmcssGuard::enter("Pro Audio");
        assert!(
            guard.is_active(),
            "MMCSS must re-enable immediately after QLINK_DISABLE_MMCSS is cleared"
        );
    }
}
