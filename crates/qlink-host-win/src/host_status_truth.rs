//! Producer-owned diagnostics and truthful active video status.
//! No hardware queries, requested quality guesses, or cross-producer writes.
use std::sync::Mutex;

#[derive(Default)]
struct ProducerDiagnosticState {
    reason: String,
    terminal: bool,
}

#[derive(Default)]
pub(crate) struct FirstFrameDiagnostic(Mutex<ProducerDiagnosticState>);
impl FirstFrameDiagnostic {
    pub(crate) fn report(&self, reason: &str) {
        let mut state = self.0.lock().unwrap_or_else(|e| e.into_inner());
        if !state.terminal {
            state.reason = reason.to_owned();
        }
    }
    pub(crate) fn report_start_failure(&self, display: u32, stage: ProducerStartStage) {
        let mut state = self.0.lock().unwrap_or_else(|e| e.into_inner());
        state.reason = format!("capture_start_failed:{}:display={display}", stage.label());
        state.terminal = true;
    }
    pub(crate) fn clear(&self) {
        *self.0.lock().unwrap_or_else(|e| e.into_inner()) = ProducerDiagnosticState::default();
    }
    /// Preserve a fatal startup failure for existing subscribers holding this
    /// producer's Arc after registry release. Normal teardown still clears.
    pub(crate) fn clear_on_exit(&self) {
        let mut state = self.0.lock().unwrap_or_else(|e| e.into_inner());
        if !state.terminal {
            *state = ProducerDiagnosticState::default();
        }
    }
    fn current(&self) -> String {
        self.0.lock().unwrap_or_else(|e| e.into_inner()).reason.clone()
    }
}

#[derive(Clone, Copy)]
pub(crate) enum ProducerStartStage { CaptureOpen, EncoderOpen }
impl ProducerStartStage {
    fn label(self) -> &'static str {
        match self {
            Self::CaptureOpen => "capture_open",
            Self::EncoderOpen => "encoder_open",
        }
    }
}

/// A real desktop permission problem takes priority; a first-frame problem
/// belongs only to the producing instance and never overwrites that reason.
pub(crate) fn active_capture_reason(desktop_reason: &str, producer: &FirstFrameDiagnostic) -> String {
    if desktop_reason.is_empty() { producer.current() } else { desktop_reason.to_owned() }
}

/// Use only the published encoder receipt. Hardware preference is not proof of
/// an opened encoder, and requested scaling does not imply a changed stream.
pub(crate) fn active_video_receipt(width: u32, height: u32, encoder_name: &str, encoder_hw: bool)
    -> (u32, u32, String, bool)
{
    (width, height, encoder_name.to_owned(), encoder_hw && !encoder_name.is_empty())
}

/// The OS accepting a mode switch is not an encoder receipt. Keep existing
/// progress messages until a real non-empty encoder publishes matching output.
/// Viewers already reconcile changing actual HostStatus and have a timeout.
pub(crate) fn resolution_confirmation_status(
    active_width: u32, active_height: u32, encoder_name: &str,
    applied_display_width: u32, applied_display_height: u32, restoring: bool,
) -> &'static str {
    let name = encoder_name.to_ascii_lowercase();
    let stale_super_res_label = restoring && ["superres", "nis", "fsr", "xess", "gpu spatial sr"]
        .iter().any(|tag| name.contains(*tag));
    if !encoder_name.is_empty() && !stale_super_res_label
        && active_width > 0 && active_height > 0
        && (active_width, active_height) == (applied_display_width, applied_display_height)
    {
        "ok"
    } else if restoring {
        "sr_progress:restoring"
    } else {
        "sr_progress:encoding"
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn producers_cannot_clear_each_others_first_frame_failure() {
        let high = FirstFrameDiagnostic::default();
        let low = FirstFrameDiagnostic::default();
        high.report("first_frame_timeout:display=1");
        assert_eq!(active_capture_reason("", &high), "first_frame_timeout:display=1");
        assert_eq!(active_capture_reason("", &low), "");
        low.clear();
        assert_eq!(active_capture_reason("", &high), "first_frame_timeout:display=1");
        low.report("first_frame_timeout:display=2");
        high.clear();
        assert_eq!(active_capture_reason("", &high), "");
        assert_eq!(active_capture_reason("", &low), "first_frame_timeout:display=2");
        // Lock-screen service reason is independent and never erased by clearing a producer.
        low.clear();
        assert_eq!(active_capture_reason("winlogon_requires_service", &low), "winlogon_requires_service");
    }

    #[test]
    fn terminal_start_failure_survives_exit_for_only_its_producer() {
        let failed = FirstFrameDiagnostic::default();
        let next = FirstFrameDiagnostic::default();
        failed.report_start_failure(2, ProducerStartStage::CaptureOpen);
        failed.clear_on_exit();
        assert_eq!(active_capture_reason("", &failed), "capture_start_failed:capture_open:display=2");
        assert_eq!(active_capture_reason("", &next), "");
        // A newer/healthy producer's normal cleanup cannot erase failure.
        next.report("first_frame_timeout:display=0");
        next.clear_on_exit();
        assert_eq!(active_capture_reason("", &next), "");
        assert_eq!(active_capture_reason("", &failed), "capture_start_failed:capture_open:display=2");
        // Real permission issue remains highest priority; fatal receipt is retained behind it.
        assert_eq!(active_capture_reason("winlogon_requires_service", &failed), "winlogon_requires_service");
        assert_eq!(active_capture_reason("", &failed), "capture_start_failed:capture_open:display=2");
        failed.report("first_frame_timeout:other");
        assert_eq!(active_capture_reason("", &failed), "capture_start_failed:capture_open:display=2");
        let encoder = FirstFrameDiagnostic::default();
        encoder.report_start_failure(1, ProducerStartStage::EncoderOpen);
        encoder.clear_on_exit();
        assert_eq!(active_capture_reason("", &encoder), "capture_start_failed:encoder_open:display=1");
    }

    #[test]
    fn display_ack_does_not_forge_encoder_applied_geometry_or_ready_message() {
        assert_eq!(resolution_confirmation_status(0,0,"",3840,2160,false), "sr_progress:encoding");
        assert_eq!(resolution_confirmation_status(1920,1080,"NVENC",3840,2160,false), "sr_progress:encoding");
        assert_eq!(resolution_confirmation_status(3840,2160,"NVENC + FSR",3840,2160,false), "ok");
        assert_eq!(resolution_confirmation_status(3840,2160,"NVENC + FSR",1920,1080,true), "sr_progress:restoring");
        assert_eq!(resolution_confirmation_status(1920,1080,"NVENC + FSR",1920,1080,true), "sr_progress:restoring");
        assert_eq!(resolution_confirmation_status(1920,1080,"MF + GPU Spatial SR",1920,1080,true), "sr_progress:restoring");
        assert_eq!(resolution_confirmation_status(1920,1080,"NVENC",1920,1080,true), "ok");
    }

    #[test]
    fn active_receipt_distinguishes_pending_actual_and_stopped_scaling() {
        let pending = active_video_receipt(0, 0, "", true);
        assert_eq!(pending, (0, 0, "".into(), false));
        // Existing encoded stream remains 1080p until a requested 4K switch is applied.
        assert_eq!(active_video_receipt(1920,1080,"NVENC",true),
                   (1920,1080,"NVENC".into(),true));
        // The real pipeline publishes both its changed size and GPU label.
        assert_eq!(active_video_receipt(3840,2160,"NVENC + FSR",true),
                   (3840,2160,"NVENC + FSR".into(),true));
        // An OFF request must not fabricate completion before the pipeline publishes it.
        assert_eq!(active_video_receipt(3840,2160,"NVENC + FSR",true).2, "NVENC + FSR");
        assert_eq!(active_video_receipt(1920,1080,"MF software",false),
                   (1920,1080,"MF software".into(),false));
    }
}
