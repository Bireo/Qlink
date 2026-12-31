use super::Level;
use std::time::{Duration, Instant};

/// Track whether this viewer has ever supplied actual display receipts.
/// The existing wire format always reports a one-second measurement window,
/// including for clients that can only confirm submission to the display layer.
#[derive(Default)]
pub struct OutputProgress {
    display_observed: bool,
}

impl OutputProgress {
    /// Keep raw display telemetry separate. A submission can guide quality on
    /// a submission-only renderer, but must never be shown as displayed FPS.
    pub fn sample(&mut self, t: &qlink_proto::control::TelemetryFeedback) -> Option<(u32, u32)> {
        if t.display_window_ms == 0 {
            return None;
        }
        self.display_observed |= t.displayed_fps > 0;
        let output = if self.display_observed {
            t.displayed_fps
        } else {
            t.submitted_fps
        };
        Some((t.rx_fps, output))
    }

    pub fn actual_displayed(&self, t: &qlink_proto::control::TelemetryFeedback) -> Option<u32> {
        (self.display_observed && t.display_window_ms > 0).then_some(t.displayed_fps)
    }
}

/// Additional evidence when available. A zero rate after a real display
/// sample means no progress. Older viewers have no such window.
#[derive(Debug, Default, Clone, Copy)]
pub struct Delivery {
    pub measured_fps: Option<(u32, u32)>, // complete frames, output progress
    pub stalled: bool,
    pub video_budget_kbps: Option<u32>, // after the controller's parity allowance
    pub delay_gradient_ms_per_s: f32,
}

impl Delivery {
    fn progressing(self) -> bool {
        !self.stalled
            && self.measured_fps.is_none_or(|(received, displayed)| {
                received >= 5 && displayed.saturating_mul(4) >= received.saturating_mul(3)
            })
    }

    fn fits(self, from: Level) -> bool {
        self.video_budget_kbps.is_none_or(|budget| {
            budget
                >= match from {
                    Level::Emergency => 1_500, // next tier's source cap
                    Level::Reduced => 2_000,
                    Level::Normal => 0,
                }
        })
    }
}

struct Trial {
    from: Level,
    until: Instant,
    queue_ms: f64,
}

#[derive(Default)]
pub(super) struct Recovery {
    clean: u8,
    stable: u8,
    floor_ms: Option<f64>,
    blocked: bool,
    trial: Option<Trial>,
    hold_until: Option<Instant>,
}

impl Recovery {
    pub(super) fn reset_progress(&mut self) {
        self.clean = 0;
        self.stable = 0;
        self.floor_ms = None;
    }

    /// Inspect every report, including those between the half-second windows.
    /// An unsuccessful upshift immediately re-applies the previous cap.
    pub(super) fn observe(
        &mut self,
        now: Instant,
        level: &mut Level,
        drops: u32,
        loss: f32,
        queue: f64,
        active: bool,
        delivery: Delivery,
    ) {
        let finite = (0.0..=100.0).contains(&loss)
            && queue.is_finite()
            && queue >= 0.
            && delivery.delay_gradient_ms_per_s.is_finite();
        let active_video = active && delivery.progressing();
        if let Some(trial) = &self.trial {
            if now >= trial.until || *level >= trial.from {
                self.trial = None;
            } else if drops > 0
                || (active
                    && (!finite
                        || delivery.stalled
                        || delivery
                            .measured_fps
                            .is_some_and(|(rx, shown)| rx >= 5 && shown == 0)
                        || !delivery.fits(trial.from)
                        || queue >= 55.
                        || queue > trial.queue_ms + 12.))
            {
                *level = trial.from;
                self.hold_until = Some(now + Duration::from_secs(4));
                self.trial = None;
                self.blocked = true;
            }
        }
        if *level == Level::Normal {
            return;
        }
        let supported = (loss < 4.0 && queue < 45.) || (loss <= 8.0 && queue < 25.);
        if !active_video
            || !finite
            || drops != 0
            || !supported
            || !delivery.fits(*level)
            || self.hold_until.is_some_and(|until| now < until)
            || (queue > 10. && delivery.delay_gradient_ms_per_s > 5.)
        {
            self.blocked = true;
        }
    }

    pub(super) fn window(
        &mut self,
        now: Instant,
        level: &mut Level,
        drops: u32,
        loss: f32,
        queue: f64,
    ) {
        let blocked = std::mem::take(&mut self.blocked);
        if *level == Level::Normal || blocked || drops != 0 {
            self.reset_progress();
            return;
        }
        let floor = self.floor_ms.get_or_insert(queue);
        if queue > *floor + 5. {
            self.reset_progress();
            return;
        }
        *floor = floor.min(queue);
        self.stable = self.stable.saturating_add(1);
        self.clean = if loss < 4. && queue < 35. {
            self.clean.saturating_add(1)
        } else {
            0
        };
        // Keep the existing 4-second clean path. Corrected moderate loss or
        // a flat standing queue gets a longer 6-second observation per step.
        if self.clean >= 8 || self.stable >= 12 {
            self.trial = Some(Trial {
                from: *level,
                until: now + Duration::from_secs(2),
                queue_ms: queue,
            });
            *level = if *level == Level::Emergency {
                Level::Reduced
            } else {
                Level::Normal
            };
            self.reset_progress();
        }
    }
}
