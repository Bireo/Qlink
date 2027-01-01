//! Pure-Rust Windows Media Foundation Hardware/Software H.264 / HEVC / AV1 Encoder & Decoder
//! + BT.709/BT.601 BGRA <-> NV12 color conversion + HDR 10-bit VRAM Tone-Map + 4-slot VRAM input ring.
//!
//! Zero external FFmpeg / C compiler dependencies — runs natively on every Windows 10/11 PC
//! using NVENC / AMD AMF / Intel QSV Hardware MFTs with automatic inbox software MFT fallback.

pub mod audio;
#[cfg(windows)]
pub mod amf;
#[cfg(windows)]
pub mod codec;
pub mod color;
#[cfg(windows)]
pub mod mf_h264;
#[cfg(windows)]
pub mod gpu_convert;
#[cfg(windows)]
pub mod nvenc;
#[cfg(windows)]
pub mod nvenc_ffi;
#[cfg(windows)]
pub mod onevpl;
pub mod timer;
#[cfg(windows)]
pub mod vram_ring;

#[cfg(windows)]
pub use nvenc::{
    compute_optin_4strip_strips, is_optin_4strip_enabled, validate_single_au_annex_b,
    OptIn4StripController, OptIn4StripPolicy, OptInStripRegion,
};

use std::collections::VecDeque;
use std::fmt;
use std::time::{Duration, Instant};

/// Benign DXGI Present status when the target window/output is fully occluded.
pub const DXGI_STATUS_OCCLUDED_HR: i32 = 0x087A_0001_u32 as i32;
pub const DXGI_ERROR_DEVICE_REMOVED_HR: i32 = 0x887A_0005_u32 as i32;
pub const DXGI_ERROR_DEVICE_HUNG_HR: i32 = 0x887A_0006_u32 as i32;
pub const DXGI_ERROR_DEVICE_RESET_HR: i32 = 0x887A_0007_u32 as i32;
pub const DXGI_ERROR_DRIVER_INTERNAL_ERROR_HR: i32 = 0x887A_0020_u32 as i32;
pub const DXGI_ERROR_ACCESS_LOST_HR: i32 = 0x887A_0026_u32 as i32;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DxgiHrClass {
    Ok,
    Occluded,
    DeviceLost,
    AccessLost,
    OtherError,
}

#[inline]
pub fn classify_dxgi_hr(hr: i32) -> DxgiHrClass {
    if hr == DXGI_STATUS_OCCLUDED_HR {
        DxgiHrClass::Occluded
    } else if hr >= 0 {
        DxgiHrClass::Ok
    } else if matches!(
        hr,
        DXGI_ERROR_DEVICE_REMOVED_HR
            | DXGI_ERROR_DEVICE_HUNG_HR
            | DXGI_ERROR_DEVICE_RESET_HR
            | DXGI_ERROR_DRIVER_INTERNAL_ERROR_HR
    ) {
        DxgiHrClass::DeviceLost
    } else if hr == DXGI_ERROR_ACCESS_LOST_HR {
        DxgiHrClass::AccessLost
    } else {
        DxgiHrClass::OtherError
    }
}

#[inline]
pub fn is_dxgi_device_lost_hr(hr: i32) -> bool {
    matches!(classify_dxgi_hr(hr), DxgiHrClass::DeviceLost)
}

#[inline]
pub fn is_dxgi_recoverable_hr(hr: i32) -> bool {
    matches!(
        classify_dxgi_hr(hr),
        DxgiHrClass::DeviceLost | DxgiHrClass::AccessLost
    )
}

pub fn dxgi_hr_name(hr: i32) -> &'static str {
    match hr {
        DXGI_STATUS_OCCLUDED_HR => "DXGI_STATUS_OCCLUDED",
        DXGI_ERROR_DEVICE_REMOVED_HR => "DXGI_ERROR_DEVICE_REMOVED",
        DXGI_ERROR_DEVICE_HUNG_HR => "DXGI_ERROR_DEVICE_HUNG",
        DXGI_ERROR_DEVICE_RESET_HR => "DXGI_ERROR_DEVICE_RESET",
        DXGI_ERROR_DRIVER_INTERNAL_ERROR_HR => "DXGI_ERROR_DRIVER_INTERNAL_ERROR",
        DXGI_ERROR_ACCESS_LOST_HR => "DXGI_ERROR_ACCESS_LOST",
        _ if hr >= 0 => "S_OK",
        _ => "DXGI_ERROR",
    }
}

/// Structured recoverable GPU device-loss error propagated from capture, encode, and present.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct GpuDeviceLostError {
    pub stage: &'static str,
    pub hr: i32,
    pub removed_reason: Option<i32>,
}

impl fmt::Display for GpuDeviceLostError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let primary = self.removed_reason.unwrap_or(self.hr);
        write!(
            f,
            "{} ({}) at {} (hr=0x{:08x}, removed_reason={})",
            dxgi_hr_name(primary),
            if is_dxgi_device_lost_hr(primary) {
                "device_lost"
            } else {
                "dxgi_recoverable"
            },
            self.stage,
            self.hr as u32,
            match self.removed_reason {
                Some(r) => format!("0x{:08x}", r as u32),
                None => "none".to_string(),
            }
        )
    }
}

impl std::error::Error for GpuDeviceLostError {}

#[cfg(windows)]
pub fn device_removed_reason(
    device: &windows::Win32::Graphics::Direct3D11::ID3D11Device,
) -> Option<i32> {
    match unsafe { device.GetDeviceRemovedReason() } {
        Ok(()) => None,
        Err(e) => Some(e.code().0),
    }
}

#[cfg(windows)]
pub fn check_dxgi_device_lost(
    stage: &'static str,
    hr: i32,
    device: Option<&windows::Win32::Graphics::Direct3D11::ID3D11Device>,
) -> Option<GpuDeviceLostError> {
    let removed_reason = device.and_then(device_removed_reason);
    if is_dxgi_device_lost_hr(hr)
        || removed_reason.is_some_and(is_dxgi_device_lost_hr)
        || hr == DXGI_ERROR_ACCESS_LOST_HR
    {
        Some(GpuDeviceLostError {
            stage,
            hr,
            removed_reason,
        })
    } else {
        None
    }
}

/// Bounded sliding-window recovery budget preventing infinite TDR rebuild loops.
#[derive(Clone, Debug)]
pub struct BoundedRecoveryBudget {
    max_attempts: usize,
    window: Duration,
    attempts: VecDeque<Instant>,
    exhausted: bool,
}

impl BoundedRecoveryBudget {
    pub fn new(max_attempts: usize, window: Duration) -> Self {
        Self {
            max_attempts: max_attempts.max(1),
            window,
            attempts: VecDeque::with_capacity(max_attempts.max(1)),
            exhausted: false,
        }
    }

    fn prune(&mut self, now: Instant) {
        while let Some(&front) = self.attempts.front() {
            if now.saturating_duration_since(front) >= self.window {
                self.attempts.pop_front();
            } else {
                break;
            }
        }
        if self.attempts.len() < self.max_attempts {
            self.exhausted = false;
        }
    }

    pub fn can_attempt(&mut self, now: Instant) -> bool {
        self.prune(now);
        !self.exhausted && self.attempts.len() < self.max_attempts
    }

    pub fn record_attempt(&mut self, now: Instant) -> bool {
        self.prune(now);
        if self.attempts.len() >= self.max_attempts {
            self.exhausted = true;
            return false;
        }
        self.attempts.push_back(now);
        true
    }

    pub fn attempts_in_window(&self) -> usize {
        self.attempts.len()
    }

    pub fn reset(&mut self) {
        self.attempts.clear();
        self.exhausted = false;
    }
}

#[cfg(test)]
mod dxgi_tdr_tests {
    use super::*;

    #[test]
    fn dxgi_hr_classification_distinguishes_device_lost_access_lost_and_occluded() {
        assert_eq!(classify_dxgi_hr(0), DxgiHrClass::Ok);
        assert_eq!(classify_dxgi_hr(DXGI_STATUS_OCCLUDED_HR), DxgiHrClass::Occluded);
        assert!(!is_dxgi_device_lost_hr(DXGI_STATUS_OCCLUDED_HR));
        assert!(!is_dxgi_recoverable_hr(DXGI_STATUS_OCCLUDED_HR));

        for hr in [
            DXGI_ERROR_DEVICE_REMOVED_HR,
            DXGI_ERROR_DEVICE_RESET_HR,
            DXGI_ERROR_DEVICE_HUNG_HR,
            DXGI_ERROR_DRIVER_INTERNAL_ERROR_HR,
        ] {
            assert_eq!(classify_dxgi_hr(hr), DxgiHrClass::DeviceLost);
            assert!(is_dxgi_device_lost_hr(hr));
            assert!(is_dxgi_recoverable_hr(hr));
        }

        assert_eq!(classify_dxgi_hr(DXGI_ERROR_ACCESS_LOST_HR), DxgiHrClass::AccessLost);
        assert!(!is_dxgi_device_lost_hr(DXGI_ERROR_ACCESS_LOST_HR));
        assert!(is_dxgi_recoverable_hr(DXGI_ERROR_ACCESS_LOST_HR));

        let err = GpuDeviceLostError {
            stage: "swap_chain.Present",
            hr: DXGI_ERROR_DEVICE_REMOVED_HR,
            removed_reason: Some(DXGI_ERROR_DEVICE_HUNG_HR),
        };
        let msg = err.to_string();
        assert!(msg.contains("DXGI_ERROR_DEVICE_HUNG"));
        assert!(msg.contains("device_lost"));
    }

    #[test]
    fn bounded_recovery_budget_caps_rapid_tdr_bursts_and_recovers_after_window() {
        let t0 = Instant::now();
        let mut budget = BoundedRecoveryBudget::new(3, Duration::from_secs(60));
        assert!(budget.can_attempt(t0));
        assert!(budget.record_attempt(t0));
        assert!(budget.record_attempt(t0 + Duration::from_secs(5)));
        assert!(budget.record_attempt(t0 + Duration::from_secs(10)));
        assert!(!budget.can_attempt(t0 + Duration::from_secs(15)));
        assert!(!budget.record_attempt(t0 + Duration::from_secs(15)));
        assert_eq!(budget.attempts_in_window(), 3);

        // Once the oldest attempt ages past 60s, one more rebuild slot opens cleanly.
        assert!(budget.can_attempt(t0 + Duration::from_secs(61)));
        assert!(budget.record_attempt(t0 + Duration::from_secs(61)));
        assert!(!budget.record_attempt(t0 + Duration::from_secs(61)));

        budget.reset();
        assert_eq!(budget.attempts_in_window(), 0);
        assert!(budget.can_attempt(t0 + Duration::from_secs(61)));
    }
}
