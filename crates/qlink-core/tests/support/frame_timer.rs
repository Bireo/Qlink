//! Test frame source timer. No process-wide timer resolution changes.
use std::time::Instant;

#[cfg(windows)]
pub(super) struct HiresFrameTimer {
    handle: isize,
}

#[cfg(windows)]
mod win_frame_timer {
    pub const CREATE_WAITABLE_TIMER_HIGH_RESOLUTION: u32 = 0x0000_0002;
    pub const TIMER_ALL_ACCESS: u32 = 0x001F_0003;
    pub const THREAD_PRIORITY_ABOVE_NORMAL: i32 = 1;
    pub const INFINITE: u32 = 0xFFFF_FFFF;

    #[link(name = "kernel32")]
    extern "system" {
        pub fn GetCurrentThread() -> isize;
        pub fn SetThreadPriority(h_thread: isize, n_priority: i32) -> i32;
        pub fn CreateWaitableTimerExW(
            lp_timer_attributes: *const core::ffi::c_void,
            lp_timer_name: *const u16,
            dw_flags: u32,
            dw_desired_access: u32,
        ) -> isize;
        pub fn SetWaitableTimer(
            h_timer: isize,
            lp_due_time: *const i64,
            l_period: i32,
            pfn_completion_routine: *const core::ffi::c_void,
            lp_arg_to_completion_routine: *const core::ffi::c_void,
            f_resume: i32,
        ) -> i32;
        pub fn WaitForSingleObject(h_handle: isize, dw_milliseconds: u32) -> u32;
        pub fn CloseHandle(h_object: isize) -> i32;
    }
}

#[cfg(windows)]
impl HiresFrameTimer {
    pub fn new() -> Self {
        unsafe {
            let _ = win_frame_timer::SetThreadPriority(
                win_frame_timer::GetCurrentThread(),
                win_frame_timer::THREAD_PRIORITY_ABOVE_NORMAL,
            );
            let handle = win_frame_timer::CreateWaitableTimerExW(
                core::ptr::null(),
                core::ptr::null(),
                win_frame_timer::CREATE_WAITABLE_TIMER_HIGH_RESOLUTION,
                win_frame_timer::TIMER_ALL_ACCESS,
            );
            Self { handle }
        }
    }

    pub fn sleep_until(&self, deadline: Instant) {
        let now = Instant::now();
        if deadline <= now {
            return;
        }
        let rem = deadline.duration_since(now);
        if self.handle != 0 {
            let due_100ns = -((rem.as_micros().max(1) as i64) * 10);
            let ok = unsafe {
                win_frame_timer::SetWaitableTimer(
                    self.handle,
                    &due_100ns,
                    0,
                    core::ptr::null(),
                    core::ptr::null(),
                    0,
                )
            };
            if ok != 0 {
                unsafe {
                    win_frame_timer::WaitForSingleObject(self.handle, win_frame_timer::INFINITE);
                }
                return;
            }
        }
        std::thread::sleep(rem);
    }
}

#[cfg(windows)]
impl Drop for HiresFrameTimer {
    fn drop(&mut self) {
        if self.handle != 0 {
            unsafe {
                win_frame_timer::CloseHandle(self.handle);
            }
            self.handle = 0;
        }
    }
}

#[cfg(not(windows))]
pub(super) struct HiresFrameTimer;

#[cfg(not(windows))]
impl HiresFrameTimer {
    pub fn new() -> Self {
        Self
    }

    pub fn sleep_until(&self, deadline: Instant) {
        let now = Instant::now();
        if deadline > now {
            std::thread::sleep(deadline.duration_since(now));
        }
    }
}
