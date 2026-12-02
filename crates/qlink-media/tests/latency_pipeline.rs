use qlink_media::pipeline::{DependencyGate, FrameCadence};
use std::time::{Duration, Instant};
use tokio::sync::mpsc;

#[test]
fn capture_cadence_limits_immediate_gdi_without_delaying_overruns() {
    let start = Instant::now();
    let interval = Duration::from_millis(16);
    let mut cadence = FrameCadence::new(start);
    assert_eq!(cadence.delay(start), Duration::ZERO);
    cadence.started(start, interval);
    assert_eq!(
        cadence.delay(start + Duration::from_millis(3)),
        Duration::from_millis(13)
    );
    let late = start + Duration::from_millis(50);
    assert_eq!(cadence.delay(late), Duration::ZERO);
    cadence.started(late, interval);
    assert_eq!(cadence.delay(late), interval);
}

#[test]
fn dropped_frame_blocks_dependents_until_keyframe_is_actually_queued() {
    let (tx, mut rx) = mpsc::channel(1);
    let mut gate = DependencyGate::default();
    assert!(!gate.submit(&tx, 0, false));
    assert!(gate.submit(&tx, 1, true));
    assert!(!gate.submit(&tx, 2, false));
    // Even the recovery IDR can be dropped while the consumer is stalled.
    assert!(!gate.submit(&tx, 3, true));
    assert_eq!(rx.try_recv().unwrap(), 1);
    assert!(!gate.submit(&tx, 4, false));
    assert!(gate.submit(&tx, 5, true));
    assert_eq!(rx.try_recv().unwrap(), 5);
    assert!(gate.submit(&tx, 6, false));
}
