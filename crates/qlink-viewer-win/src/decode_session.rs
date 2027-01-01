//! Viewer-local decode ingress / clock contracts. Session IDs are not auth tokens.

pub const RECEIVE_BURST: usize = 8;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Ingress {
    Stale,
    Current,
    Next,
}

pub fn classify(epoch: u64, decoder_epoch: u64, live_epoch: u64) -> Ingress {
    if epoch != live_epoch {
        Ingress::Stale
    } else if epoch != decoder_epoch {
        Ingress::Next
    } else {
        Ingress::Current
    }
}

/// Preserve the reference chain after an independent frame has actually been
/// accepted into the ordered scheduler, even before the decoder consumes it.
pub fn can_buffer(waiting: bool, queued_keyframe: bool, incoming_keyframe: bool) -> bool {
    !waiting || queued_keyframe || incoming_keyframe
}

#[derive(Default)]
pub struct Unwrap32 {
    previous: Option<u32>,
    elapsed: u64,
}

impl Unwrap32 {
    /// Preserve the sender's session offset for streams that share a clock origin.
    /// First audio can follow first video by seconds (or arrive before it).
    pub fn push_from_origin(&mut self, value: u32) -> Option<u64> {
        if self.previous.is_none() {
            self.elapsed = u64::from(value);
        }
        self.push(value)
    }

    /// Wrap-safe forward timeline. A late/backward timestamp cannot poison the clock.
    pub fn push(&mut self, value: u32) -> Option<u64> {
        match self.previous {
            None => {
                self.previous = Some(value);
                Some(self.elapsed)
            }
            Some(last) => {
                let delta = value.wrapping_sub(last);
                if delta > i32::MAX as u32 {
                    return None;
                }
                self.previous = Some(value);
                self.elapsed = self.elapsed.saturating_add(u64::from(delta));
                Some(self.elapsed)
            }
        }
    }
}

#[derive(Debug, Clone, Copy)]
pub struct AudioClockReceipt {
    pub epoch: u64,
    pub pts_us: u64,
    pub wall_us: u64,
}

/// The selected picture carries the decoder output timestamp. When MF
/// omits it, the timestamp of the producing decode call is the fallback.
pub struct PhaseCandidate<P> {
    pub picture: P,
    pub input_us: u64,
}

impl<P> PhaseCandidate<P> {
    pub fn from_decode(picture: Option<P>, input_us: u64) -> Option<Self> {
        picture.map(|picture| Self { picture, input_us })
    }
}

/// A jitter drain may emit several older chunks, a repaired frame, or concealment.
/// Only a single unqueued, unassisted data packet has an identifiable input timestamp.
#[cfg(test)]
pub fn attributable_audio_tick(
    tick: Option<u64>, previously_buffered: usize, emitted: usize, repaired_or_concealed: bool,
) -> Option<u64> {
    tick.filter(|_| previously_buffered == 0 && emitted == 1 && !repaired_or_concealed)
}

/// Publish software enqueue timing only for a fully accepted nonempty stereo chunk.
/// Partial writes still play, but cannot drive the video phase gate.
pub fn accepted_audio_tick(tick: Option<u64>, stereo_samples: usize, queued_frames: u32) -> Option<u64> {
    tick.filter(|_| stereo_samples != 0 && stereo_samples % 2 == 0 && stereo_samples / 2 == queued_frames as usize)
}

pub fn estimate_audio_us(receipt: AudioClockReceipt, epoch: u64, now_us: u64) -> Option<u64> {
    let age = now_us.checked_sub(receipt.wall_us)?;
    if receipt.epoch != epoch || receipt.pts_us == 0 || receipt.wall_us == 0 || age > 250_000 {
        return None;
    }
    Some(receipt.pts_us.saturating_add(age.min(80_000)))
}

pub fn input_handoff_message(reason: &str) -> Option<&'static str> {
    match reason {
        "input_handoff_pending" => Some("等待上一会话安全释放输入，请稍后重试"),
        "input_release_pending" => Some("正在安全释放按键，暂缓输入"),
        "input_handoff_resolved" => Some("上一会话输入释放完成"),
        _ => None,
    }
}

pub fn capture_failure_message(reason: &str) -> Option<&'static str> {
    if reason.starts_with("capture_start_failed:capture_open") {
        Some("被控端屏幕采集启动失败，请检查显示器或采集权限")
    } else if reason.starts_with("capture_start_failed:encoder_open") {
        Some("被控端视频编码启动失败，请检查被控端显卡与编码器")
    } else if reason.starts_with("first_frame_timeout:") {
        Some("被控端画面采集未恢复，请检查显示器状态")
    } else if reason == "winlogon_requires_service" {
        Some("被控端锁屏需要系统服务权限")
    } else {
        None
    }
}

use std::time::{Duration, Instant};

pub fn display_observation_fresh(
    has_active_presenter: bool,
    last_frame_elapsed: Option<Duration>,
    stall_threshold: Duration,
) -> bool {
    has_active_presenter && last_frame_elapsed.is_some_and(|elapsed| elapsed < stall_threshold)
}

#[derive(Default)]
pub struct RemoteUpdateTracker {
    request: Option<UpdateRequest>,
}

struct UpdateRequest {
    epoch: u64,
    phase: u8,
    base: Option<[u32; 4]>,
    expected: Option<[u32; 4]>,
    pct: f64,
    last_progress: Instant,
}

fn version(raw: &str) -> Option<[u32; 4]> {
    let raw = raw.trim().trim_start_matches(['v', 'V']);
    let items = raw.split('.').collect::<Vec<_>>();
    if !(2..=4).contains(&items.len()) { return None; }
    let mut out = [0; 4];
    for (i, item) in items.into_iter().enumerate() {
        if item.is_empty() || !item.bytes().all(|b| b.is_ascii_digit()) { return None; }
        out[i] = item.parse().ok()?;
    }
    Some(out)
}

impl RemoteUpdateTracker {
    pub fn active(&self) -> bool { self.request.is_some() }

    pub fn begin(&mut self, epoch: u64, current_version: &str, now: Instant) -> bool {
        if self.active() { return false; }
        self.request = Some(UpdateRequest { epoch, phase: 0, base: version(current_version),
            expected: None, pct: 0.0, last_progress: now });
        true
    }

    /// Accept only a user-initiated request's monotonic phases on its source session.
    /// This is client compatibility with the existing protocol, not a remote job-id proof.
    pub fn observe(&mut self, epoch: u64, phase: &str, pct: f64, detail: &str, now: Instant) -> bool {
        let Some(req) = self.request.as_mut() else { return false; };
        if req.epoch != epoch { return false; }
        if phase == "error" || (phase == "up_to_date" && req.phase <= 1) {
            self.request = None;
            return true;
        }
        let rank = match phase {
            "checking" => 1, "downloading" => 2, "verifying" => 3,
            "installing" => 4, "restarting" => 5,
            _ => return false,
        };
        if rank < req.phase { return false; }
        let pct = if pct.is_finite() { pct.clamp(0.0, 100.0) } else { 0.0 };
        if rank == req.phase && pct <= req.pct { return false; }
        req.phase = rank;
        req.pct = pct;
        req.last_progress = now;
        if rank >= 4 {
            if let Some(expected) = version(detail) { req.expected = Some(expected); }
        }
        true
    }

    /// A new connection alone is not proof the new application installed.
    pub fn confirm_reconnected_version(&mut self, epoch: u64, reported: &str) -> bool {
        let Some(req) = &self.request else { return false; };
        if epoch == req.epoch || req.phase < 4 { return false; }
        let Some(actual) = version(reported) else { return false; };
        let confirmed = match req.expected {
            Some(expected) => actual >= expected,
            None => req.base.is_some_and(|base| actual > base),
        };
        if confirmed { self.request = None; }
        confirmed
    }

    pub fn expire(&mut self, now: Instant) -> bool {
        let Some(req) = &self.request else { return false; };
        let limit = if req.phase == 0 { 12 } else { 120 };
        if now.saturating_duration_since(req.last_progress) < Duration::from_secs(limit) { return false; }
        self.request = None;
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn audio_phase_requires_a_unique_data_timestamp() {
        assert_eq!(attributable_audio_tick(Some(960), 0, 1, false), Some(960));
        assert_eq!(attributable_audio_tick(None, 0, 1, false), None); // timer or parity
        assert_eq!(attributable_audio_tick(Some(960), 0, 0, false), None);
        assert_eq!(attributable_audio_tick(Some(960), 0, 2, false), None);
        assert_eq!(attributable_audio_tick(Some(960), 1, 1, false), None);
        assert_eq!(attributable_audio_tick(Some(960), 0, 1, true), None);
    }

    #[test]
    fn audio_phase_rejects_zero_partial_and_malformed_stereo_writes() {
        assert_eq!(accepted_audio_tick(Some(960), 1920, 960), Some(960));
        for (samples, frames) in [(1920, 0), (1920, 959), (1920, 961), (0, 0), (1919, 959)] {
            assert_eq!(accepted_audio_tick(Some(960), samples, frames), None);
        }
        assert_eq!(accepted_audio_tick(None, 1920, 960), None);
    }

    #[test]
    fn remote_update_requires_requested_order_and_new_session_version() {
        let mut u = RemoteUpdateTracker::default();
        let now = Instant::now();
        assert!(!u.observe(1, "installing", 96.0, "2.3.2", now));
        assert!(u.begin(1, "2.3.1", now));
        assert!(!u.begin(1, "2.3.1", now));
        assert!(u.observe(1, "checking", 0.0, "", now));
        assert!(!u.observe(2, "installing", 96.0, "2.3.2", now));
        assert!(u.observe(1, "installing", 96.0, "2.3.2", now));
        assert!(!u.observe(1, "downloading", 5.0, "", now));
        assert!(!u.confirm_reconnected_version(1, "2.3.2"));
        assert!(!u.confirm_reconnected_version(2, ""));
        assert!(!u.confirm_reconnected_version(2, "2.3.1"));
        assert!(u.confirm_reconnected_version(2, "v2.3.2"));
        assert!(!u.active());
        assert!(!u.observe(1, "restarting", 98.0, "2.3.2", now));
    }

    #[test]
    fn duplicate_update_messages_cannot_extend_deadline_or_make_unknown_version_success() {
        let mut u = RemoteUpdateTracker::default();
        let now = Instant::now();
        assert!(u.begin(1, "", now));
        assert!(u.observe(1, "installing", f64::NAN, "", now));
        assert!(!u.observe(1, "installing", f64::INFINITY, "", now + Duration::from_secs(80)));
        assert!(!u.confirm_reconnected_version(2, "2.3.2"));
        assert!(u.expire(now + Duration::from_secs(120)));
        assert!(!u.active());
    }

    #[test]
    fn input_handoff_feedback_does_not_claim_old_input_was_executed() {
        assert!(input_handoff_message("input_handoff_pending").unwrap().contains("重试"));
        assert!(input_handoff_message("input_release_pending").unwrap().contains("暂缓"));
        assert!(input_handoff_message("input_handoff_resolved").unwrap().contains("释放完成"));
        assert_eq!(input_handoff_message("other"), None);
    }

    #[test]
    fn startup_errors_are_not_misclassified_as_network_stalls() {
        assert!(capture_failure_message("capture_start_failed:capture_open:display=0").unwrap().contains("采集"));
        assert!(capture_failure_message("capture_start_failed:encoder_open:display=1").unwrap().contains("编码"));
        assert!(capture_failure_message("first_frame_timeout:zero_frames_after_gdi_sw_fallback:display=1").is_some());
        assert!(capture_failure_message("winlogon_requires_service").is_some());
        assert_eq!(capture_failure_message(""), None);
        assert_eq!(capture_failure_message("unknown"), None);
    }

    #[test]
    fn queued_idr_preserves_dependent_frames_before_decode() {
        assert!(!can_buffer(true, false, false));
        assert!(can_buffer(true, false, true));
        // The old loop discarded both contiguous dependent pictures here.
        assert!(can_buffer(true, true, false));
        assert!(can_buffer(false, false, false));
        assert!(!can_buffer(true, false, false)); // overflow cleared the recovery keyframe
    }

    #[test]
    fn stale_requests_cannot_cross_decoder_epoch() {
        assert_eq!(classify(1, 1, 2), Ingress::Stale);
        assert_eq!(classify(2, 1, 2), Ingress::Next);
        assert_eq!(classify(2, 2, 2), Ingress::Current);
        assert_eq!(classify(2, 1, 3), Ingress::Stale);
    }

    #[test]
    fn timestamp_wrap_and_backward_samples_do_not_reset_elapsed_time() {
        let mut t = Unwrap32::default();
        assert_eq!(t.push(u32::MAX - 20), Some(0));
        assert_eq!(t.push(10), Some(31));
        assert_eq!(t.push(5), None);
        assert_eq!(t.push(20), Some(41));
        let mut t = Unwrap32::default();
        assert_eq!(t.push(1), Some(0));
        assert_eq!(t.push(2_000_000_001), Some(2_000_000_000));
        assert_eq!(t.push(4_000_000_001), Some(4_000_000_000));
        assert_eq!(t.push(100_000_001), Some(4_394_967_296));
    }

    #[test]
    fn eight_hour_120hz_session_clock_remains_monotonic_through_wraps() {
        let mut clock = Unwrap32::default();
        for i in 0u64..=(8 * 60 * 60 * 120) {
            let expected_us = i * 1_000_000 / 120;
            let wire = expected_us as u32;
            assert_eq!(clock.push(wire), Some(expected_us));
        }
    }

    #[test]
    fn missing_stale_or_foreign_audio_clock_never_drops_new_video() {
        let r = AudioClockReceipt { epoch: 2, pts_us: 100_000, wall_us: 200_000 };
        assert_eq!(estimate_audio_us(r, 2, 240_000), Some(140_000));
        assert_eq!(estimate_audio_us(r, 3, 240_000), None);
        assert_eq!(estimate_audio_us(r, 2, 450_001), None);
        assert_eq!(estimate_audio_us(r, 2, 199_000), None);
    }

    #[test]
    fn display_observation_invalidates_without_presenter_or_on_media_stall() {
        let limit = Duration::from_millis(1500);
        assert!(display_observation_fresh(true, Some(Duration::from_millis(200)), limit));
        assert!(!display_observation_fresh(false, Some(Duration::from_millis(200)), limit));
        assert!(!display_observation_fresh(true, None, limit));
        assert!(!display_observation_fresh(true, Some(Duration::from_millis(1500)), limit));
    }
}
