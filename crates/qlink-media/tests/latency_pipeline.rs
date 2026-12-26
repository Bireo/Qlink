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

#[test]
fn governor_fps_decision_maps_to_target_fps() {
    use qlink_media::governor::map_fps_decision;
    // Some(Some(x)) -> step to x; Some(None) -> restore to the user ceiling; None -> no change.
    assert_eq!(map_fps_decision(Some(Some(60)), 144, 144), Some(60));
    assert_eq!(map_fps_decision(Some(None), 60, 144), Some(144));
    assert_eq!(map_fps_decision(None, 60, 144), None);
    // Never let a ladder step exceed the user's ceiling or fall below the floor.
    assert_eq!(map_fps_decision(Some(Some(240)), 60, 144), Some(144));
    assert_eq!(map_fps_decision(Some(Some(3)), 60, 144), Some(15));
    // Restoring to a ceiling we are already at is a no-op (no needless encoder rebuild).
    assert_eq!(map_fps_decision(Some(None), 144, 144), None);
    // The ceiling itself is clamped to the supported 15..=240 range.
    assert_eq!(map_fps_decision(Some(Some(200)), 60, 200), Some(200));
    assert_eq!(map_fps_decision(Some(Some(300)), 60, 300), Some(240));
}
