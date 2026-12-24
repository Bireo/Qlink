//! Cross-platform zero-dependency MMCSS real-time thread scheduling RAII guard.

use core::marker::PhantomData;

#[cfg(test)]
use core::cell::Cell;

#[cfg(test)]
thread_local! {
    static TEST_REVERT_COUNT: Cell<usize> = const { Cell::new(0) };
}

#[cfg(windows)]
mod win_mmcss {
    pub type Handle = isize;
    pub const THREAD_PRIORITY_ABOVE_NORMAL: i32 = 1;

    #[link(name = "avrt")]
    extern "system" {
        pub fn AvSetMmThreadCharacteristicsW(
            task_name: *const u16,
            task_index: *mut u32,
        ) -> Handle;
        pub fn AvRevertMmThreadCharacteristics(avrt_handle: Handle) -> i32;
    }

    #[link(name = "kernel32")]
    extern "system" {
        pub fn GetCurrentThread() -> Handle;
        pub fn SetThreadPriority(h_thread: Handle, n_priority: i32) -> i32;
    }

    #[inline]
    pub fn is_invalid_handle(h: Handle) -> bool {
        h == 0 || h == -1
    }

    #[inline]
    pub fn boost_above_normal() {
        unsafe {
            let _ = SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_ABOVE_NORMAL);
        }
    }
}

#[cfg(windows)]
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
/// On non-Windows targets, this is a zero-cost no-op guard.
///
/// Intentionally `!Send` and `!Sync` because `AvRevertMmThreadCharacteristics` has thread affinity.
pub struct MmcssGuard {
    #[cfg(windows)]
    handle: Option<win_mmcss::Handle>,
    _not_send_sync: PhantomData<*mut ()>,
}

impl MmcssGuard {
    /// Registers the current thread with the specified MMCSS task (`"Games"` or `"Pro Audio"`).
    ///
    /// Reads `QLINK_DISABLE_MMCSS` live on every call (never cached via `OnceLock`).
    /// When disabled, unsupported, or on registration failure, safely falls back to
    /// `THREAD_PRIORITY_ABOVE_NORMAL` without panicking.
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
                win_mmcss::boost_above_normal();
                return Self {
                    handle: None,
                    _not_send_sync: PhantomData,
                };
            }

            if !matches!(task_name, "Games" | "Pro Audio") {
                tracing::debug!(
                    task_name,
                    "Unsupported MMCSS task name; falling back to ABOVE_NORMAL"
                );
                win_mmcss::boost_above_normal();
                return Self {
                    handle: None,
                    _not_send_sync: PhantomData,
                };
            }

            let wide: Vec<u16> = task_name
                .encode_utf16()
                .chain(core::iter::once(0))
                .collect();
            let mut task_index: u32 = 0;
            let h = unsafe {
                win_mmcss::AvSetMmThreadCharacteristicsW(wide.as_ptr(), &mut task_index)
            };
            if !win_mmcss::is_invalid_handle(h) {
                Self {
                    handle: Some(h),
                    _not_send_sync: PhantomData,
                }
            } else {
                tracing::debug!(
                    task_name,
                    "AvSetMmThreadCharacteristicsW failed; falling back to ABOVE_NORMAL"
                );
                win_mmcss::boost_above_normal();
                Self {
                    handle: None,
                    _not_send_sync: PhantomData,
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
            let ok = unsafe { win_mmcss::AvRevertMmThreadCharacteristics(h) };
            #[cfg(test)]
            if ok != 0 {
                TEST_REVERT_COUNT.with(|c| c.set(c.get() + 1));
            }
            if ok == 0 {
                tracing::debug!("AvRevertMmThreadCharacteristics returned FALSE on drop");
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::ffi::OsString;
    use std::sync::Mutex;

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

    fn revert_count() -> usize {
        TEST_REVERT_COUNT.with(|c| c.get())
    }

    #[test]
    fn mmcss_guard_games_and_pro_audio_enter_and_drop() {
        let _lock = ENV_TEST_MUTEX.lock().unwrap();
        let _env = EnvRestore::capture_and_remove();

        for task in ["Games", "Pro Audio"] {
            for _ in 0..3 {
                let before = revert_count();
                let guard = MmcssGuard::enter(task);
                #[cfg(windows)]
                assert!(
                    guard.is_active(),
                    "expected MMCSS registration to succeed for {task}"
                );
                drop(guard);
                #[cfg(windows)]
                assert_eq!(
                    revert_count(),
                    before + 1,
                    "expected AvRevertMmThreadCharacteristics to run on drop for {task}"
                );
                #[cfg(not(windows))]
                let _ = before;
            }
        }
    }

    #[test]
    fn mmcss_guard_reverts_on_panic_unwind() {
        let _lock = ENV_TEST_MUTEX.lock().unwrap();
        let _env = EnvRestore::capture_and_remove();

        let before = revert_count();
        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let guard = MmcssGuard::enter("Games");
            #[cfg(windows)]
            assert!(guard.is_active());
            let _keep = guard;
            panic!("simulated worker panic to verify MMCSS unwind drop");
        }));
        assert!(result.is_err());
        #[cfg(windows)]
        assert_eq!(
            revert_count(),
            before + 1,
            "MmcssGuard must revert handle during panic unwind"
        );
        #[cfg(not(windows))]
        let _ = before;
    }

    #[test]
    fn mmcss_guard_live_kill_switch_toggle() {
        let _lock = ENV_TEST_MUTEX.lock().unwrap();
        let _env = EnvRestore::capture_and_remove();

        for val in ["1", "true", "TRUE", "on", "On"] {
            std::env::set_var("QLINK_DISABLE_MMCSS", val);
            let before = revert_count();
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
            assert_eq!(revert_count(), before);
        }

        // Clearing the env var in the same process must re-enable MMCSS immediately (no OnceLock).
        std::env::remove_var("QLINK_DISABLE_MMCSS");
        let guard = MmcssGuard::enter("Pro Audio");
        #[cfg(windows)]
        assert!(
            guard.is_active(),
            "MMCSS must re-enable immediately after QLINK_DISABLE_MMCSS is cleared"
        );
    }
}
