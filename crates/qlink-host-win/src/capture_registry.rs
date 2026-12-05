//! Process-wide Capture Ownership, Dual-Rendition Admission (`High`/`Low`), and Subscription Fanout (M2).
//!
//! Enforces v2.0 Architecture Invariants:
//! - I1: At most 1 capture owner per `display_index` (`CaptureRegistry`).
//! - I2: At most 2 active video renditions (`High` + `Low`), single-viewer keeps `direct_consumer` zero-copy.
//! - I3: Slow subscribers (e.g. 1 Mbps viewer) drop on their own bounded channel and NEVER block encoding or Controller.
//! - I6: Lock hierarchy `CaptureRegistry -> Rendition -> Subscription`; last subscriber leaving triggers clean teardown.
#![allow(dead_code)]

use qlink_proto::control::VideoCodec;
use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};
use tokio::sync::mpsc;

pub const MAX_ACTIVE_RENDITIONS: usize = 2;
pub const MAX_CONCURRENT_VIEWERS: usize = 4;
pub const CAPTURE_GRACE_PERIOD: Duration = Duration::from_secs(10);
pub const RENDITION_GRACE_PERIOD: Duration = Duration::from_secs(5);
const SUBSCRIBER_QUEUE_CAP: usize = 4;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum RenditionTier {
    High,
    Low,
}

/// Zero-copy read-only encoded frame fanned out via `Arc` to all subscribers of a rendition.
#[derive(Clone, Debug)]
pub struct SharedEncodedFrame {
    pub frame_id: u32,
    pub codec: u8,
    pub keyframe: bool,
    pub data: Arc<[u8]>,
    pub wire_bytes: usize,
    pub encoded_at: Instant,
}

#[derive(Clone)]
pub struct SubscriberSender {
    pub session_id: String,
    pub is_controller: bool,
    pub tier: RenditionTier,
    pub tx: mpsc::Sender<Arc<SharedEncodedFrame>>,
    pub dropped_frames: Arc<AtomicU64>,
    pub needs_idr: Arc<AtomicBool>,
}

pub struct SubscriptionHandle {
    pub session_id: String,
    pub display_index: u32,
    pub tier: RenditionTier,
    pub rx: mpsc::Receiver<Arc<SharedEncodedFrame>>,
    pub dropped_frames: Arc<AtomicU64>,
    registry: Arc<CaptureRegistry>,
}

impl Drop for SubscriptionHandle {
    fn drop(&mut self) {
        self.registry
            .unsubscribe(self.display_index, self.tier, &self.session_id);
    }
}

struct RenditionState {
    tier: RenditionTier,
    codec: VideoCodec,
    direct_consumer: bool,
    subscribers: HashMap<String, SubscriberSender>,
    last_empty_at: Option<Instant>,
}

struct DisplayCaptureEntry {
    display_index: u32,
    renditions: HashMap<RenditionTier, RenditionState>,
    last_empty_at: Option<Instant>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RegistrySnapshot {
    pub active_displays: usize,
    pub active_renditions: usize,
    pub total_subscribers: usize,
    pub high_is_direct_zero_copy: bool,
}

/// Global single-owner registry for per-display capture & dual-rendition (`High`/`Low`) fanout.
pub struct CaptureRegistry {
    displays: Mutex<HashMap<u32, DisplayCaptureEntry>>,
}

impl Default for CaptureRegistry {
    fn default() -> Self {
        Self::new()
    }
}

impl CaptureRegistry {
    pub fn new() -> Self {
        Self {
            displays: Mutex::new(HashMap::new()),
        }
    }

    pub fn global() -> Arc<Self> {
        static GLOBAL: OnceLock<Arc<CaptureRegistry>> = OnceLock::new();
        GLOBAL.get_or_init(|| Arc::new(CaptureRegistry::new())).clone()
    }

    /// Selects `High` or `Low` rendition for an incoming viewer:
    /// - Controller always gets `High`.
    /// - Legacy H.264-only viewers joining an active HEVC/AV1 `High` session route to `Low` (H.264)
    ///   so they NEVER drag down the `High` rendition's codec or sharpness!
    pub fn choose_tier_for_viewer(
        &self,
        display_index: u32,
        is_controller: bool,
        viewer_supports_hevc: bool,
    ) -> (RenditionTier, VideoCodec) {
        if is_controller {
            let codec = if viewer_supports_hevc {
                VideoCodec::H265
            } else {
                VideoCodec::H264
            };
            return (RenditionTier::High, codec);
        }
        let g = self.displays.lock().unwrap_or_else(|e| e.into_inner());
        let high_is_hevc = g
            .get(&display_index)
            .and_then(|d| d.renditions.get(&RenditionTier::High))
            .is_some_and(|r| r.codec == VideoCodec::H265 || r.codec == VideoCodec::Av1);
        if high_is_hevc && !viewer_supports_hevc {
            (RenditionTier::Low, VideoCodec::H264)
        } else if viewer_supports_hevc {
            (RenditionTier::High, VideoCodec::H265)
        } else {
            (RenditionTier::Low, VideoCodec::H264)
        }
    }

    /// Subscribes a viewer to `(display_index, tier)` enforcing `MAX_CONCURRENT_VIEWERS` & `MAX_ACTIVE_RENDITIONS`.
    pub fn subscribe(
        self: &Arc<Self>,
        display_index: u32,
        tier: RenditionTier,
        codec: VideoCodec,
        session_id: String,
        is_controller: bool,
    ) -> Result<SubscriptionHandle, String> {
        let mut g = self.displays.lock().unwrap_or_else(|e| e.into_inner());
        let total_subs: usize = g
            .values()
            .flat_map(|d| d.renditions.values())
            .map(|r| r.subscribers.len())
            .sum();
        if total_subs >= MAX_CONCURRENT_VIEWERS {
            return Err(format!(
                "viewer limit reached (max {MAX_CONCURRENT_VIEWERS} concurrent sessions)"
            ));
        }
        let entry = g
            .entry(display_index)
            .or_insert_with(|| DisplayCaptureEntry {
                display_index,
                renditions: HashMap::new(),
                last_empty_at: None,
            });
        entry.last_empty_at = None;

        if !entry.renditions.contains_key(&tier) {
            if entry.renditions.len() >= MAX_ACTIVE_RENDITIONS {
                return Err(format!(
                    "rendition budget exhausted (max {MAX_ACTIVE_RENDITIONS} per display)"
                ));
            }
            // Invariant I1/I2: First active rendition is the zero-copy `direct_consumer`.
            let direct_consumer = !entry.renditions.values().any(|r| r.direct_consumer);
            entry.renditions.insert(
                tier,
                RenditionState {
                    tier,
                    codec,
                    direct_consumer,
                    subscribers: HashMap::new(),
                    last_empty_at: None,
                },
            );
        }

        let (tx, rx) = mpsc::channel(SUBSCRIBER_QUEUE_CAP);
        let dropped_frames = Arc::new(AtomicU64::new(0));
        let rend = entry.renditions.get_mut(&tier).unwrap();
        rend.last_empty_at = None;
        rend.subscribers.insert(
            session_id.clone(),
            SubscriberSender {
                session_id: session_id.clone(),
                is_controller,
                tier,
                tx,
                dropped_frames: dropped_frames.clone(),
                needs_idr: Arc::new(AtomicBool::new(true)),
            },
        );

        Ok(SubscriptionHandle {
            session_id,
            display_index,
            tier,
            rx,
            dropped_frames,
            registry: self.clone(),
        })
    }

    /// Non-blocking `Arc` fanout to all subscribers of `(display_index, tier)`.
    /// Slow subscribers drop on their own bounded channel (setting `needs_idr`) without ever stalling others!
    pub fn fanout_frame(
        &self,
        display_index: u32,
        tier: RenditionTier,
        frame: Arc<SharedEncodedFrame>,
    ) -> (usize, usize) {
        let senders: Vec<SubscriberSender> = {
            let g = self.displays.lock().unwrap_or_else(|e| e.into_inner());
            let Some(rend) = g.get(&display_index).and_then(|d| d.renditions.get(&tier)) else {
                return (0, 0);
            };
            rend.subscribers.values().cloned().collect()
        };
        let mut delivered = 0usize;
        let mut dropped = 0usize;
        for sub in senders {
            // Invariant I5: never deliver a P-frame before the subscriber receives its first IDR.
            if sub.needs_idr.load(Ordering::Acquire) {
                if !frame.keyframe {
                    continue;
                }
                sub.needs_idr.store(false, Ordering::Release);
            }
            match sub.tx.try_send(frame.clone()) {
                Ok(()) => delivered += 1,
                Err(mpsc::error::TrySendError::Full(_)) => {
                    sub.dropped_frames.fetch_add(1, Ordering::Relaxed);
                    sub.needs_idr.store(true, Ordering::Release);
                    dropped += 1;
                }
                Err(mpsc::error::TrySendError::Closed(_)) => {}
            }
        }
        (delivered, dropped)
    }

    pub fn unsubscribe(&self, display_index: u32, tier: RenditionTier, session_id: &str) {
        let mut g = self.displays.lock().unwrap_or_else(|e| e.into_inner());
        let now = Instant::now();
        if let Some(entry) = g.get_mut(&display_index) {
            if let Some(rend) = entry.renditions.get_mut(&tier) {
                rend.subscribers.remove(session_id);
                if rend.subscribers.is_empty() {
                    rend.last_empty_at = Some(now);
                }
            }
            let any_subs = entry.renditions.values().any(|r| !r.subscribers.is_empty());
            if !any_subs {
                entry.last_empty_at = Some(now);
            }
        }
    }

    /// Reaps empty renditions past `RENDITION_GRACE_PERIOD` and idle display captures past `CAPTURE_GRACE_PERIOD`.
    pub fn reap_expired(&self, now: Instant) -> (usize, usize) {
        let mut g = self.displays.lock().unwrap_or_else(|e| e.into_inner());
        let mut reaped_rend = 0usize;
        let mut reaped_disp = 0usize;
        for entry in g.values_mut() {
            let before = entry.renditions.len();
            entry.renditions.retain(|_, r| {
                !r.subscribers.is_empty()
                    || r.last_empty_at
                        .is_none_or(|t| now.saturating_duration_since(t) < RENDITION_GRACE_PERIOD)
            });
            reaped_rend += before - entry.renditions.len();
        }
        let before_d = g.len();
        g.retain(|_, d| {
            !d.renditions.is_empty()
                || d.last_empty_at
                    .is_none_or(|t| now.saturating_duration_since(t) < CAPTURE_GRACE_PERIOD)
        });
        reaped_disp += before_d - g.len();
        (reaped_disp, reaped_rend)
    }

    pub fn snapshot(&self) -> RegistrySnapshot {
        let g = self.displays.lock().unwrap_or_else(|e| e.into_inner());
        let active_displays = g.len();
        let active_renditions: usize = g.values().map(|d| d.renditions.len()).sum();
        let total_subscribers: usize = g
            .values()
            .flat_map(|d| d.renditions.values())
            .map(|r| r.subscribers.len())
            .sum();
        let high_is_direct_zero_copy = g
            .values()
            .filter_map(|d| d.renditions.get(&RenditionTier::High))
            .all(|r| r.direct_consumer);
        RegistrySnapshot {
            active_displays,
            active_renditions,
            total_subscribers,
            high_is_direct_zero_copy,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn slow_subscriber_never_blocks_controller_and_heterogeneous_h264_routes_to_low() {
        let reg = Arc::new(CaptureRegistry::new());
        let mut ctrl = reg
            .subscribe(0, RenditionTier::High, VideoCodec::H265, "ctrl-1".into(), true)
            .unwrap();
        let slow = reg
            .subscribe(0, RenditionTier::High, VideoCodec::H265, "slow-2".into(), false)
            .unwrap();

        // Heterogeneous H.264-only viewer joining HEVC High session routes to Low(H.264)!
        assert_eq!(
            reg.choose_tier_for_viewer(0, false, false),
            (RenditionTier::Low, VideoCodec::H264)
        );
        assert!(reg.snapshot().high_is_direct_zero_copy);

        // Fan out 12 frames while `slow` never drains its channel; `ctrl` receives every single frame!
        for fid in 1..=12u32 {
            let f = Arc::new(SharedEncodedFrame {
                frame_id: fid,
                codec: VideoCodec::H265 as u8,
                keyframe: fid == 1,
                data: Arc::from(b"nalu".as_slice()),
                wire_bytes: 4,
                encoded_at: Instant::now(),
            });
            reg.fanout_frame(0, RenditionTier::High, f);
            let got = ctrl.rx.try_recv().expect("controller must receive frame immediately");
            assert_eq!(got.frame_id, fid);
        }
        assert!(
            slow.dropped_frames.load(Ordering::Relaxed) >= 1,
            "slow subscriber must drop locally without blocking controller"
        );

        drop(ctrl);
        drop(slow);
        let (reaped_d, reaped_r) = reg.reap_expired(Instant::now() + Duration::from_secs(15));
        assert_eq!((reaped_d, reaped_r), (1, 1));
        assert_eq!(reg.snapshot().active_displays, 0);
    }
}
