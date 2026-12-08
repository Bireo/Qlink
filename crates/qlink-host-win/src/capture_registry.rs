//! Process-wide Capture Ownership, Dual-Rendition Admission (`High`/`Low`), and Subscription Fanout (M2).
//!
//! Enforces v2.0 Architecture Invariants:
//! - I1: At most 1 capture owner per `display_index` (`CaptureRegistry`).
//! - I2: At most 2 active video renditions (`High` + `Low`), single-viewer keeps `direct_consumer` zero-copy.
//! - I3: Slow subscribers (e.g. 1 Mbps viewer) drop on their own bounded channel and NEVER block encoding or Controller.
//! - I6: Lock hierarchy `CaptureRegistry -> Rendition -> Subscription`; last subscriber leaving triggers clean teardown.

use qlink_proto::control::{CursorShape, QualityIntentMode, VideoCodec};
use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, AtomicU8, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};
use tokio::sync::{broadcast, watch};

pub const MAX_ACTIVE_RENDITIONS: usize = 2;
pub const MAX_CONCURRENT_VIEWERS: usize = 4;
pub const CAPTURE_GRACE_PERIOD: Duration = Duration::from_secs(10);
pub const RENDITION_GRACE_PERIOD: Duration = Duration::from_secs(5);

/// Feature flag `QLINK_S6_RESOURCE_REAP` (default ON; set `=0` to disable Stage 6 periodic resource reaping).
pub fn resource_reap_enabled() -> bool {
    std::env::var("QLINK_S6_RESOURCE_REAP")
        .map(|v| {
            let t = v.trim();
            t != "0" && !t.eq_ignore_ascii_case("false")
        })
        .unwrap_or(true)
}
const SUBSCRIBER_QUEUE_CAP_LEGACY: usize = 4;
const SUBSCRIBER_QUEUE_CAP_S2: usize = 3;

/// Feature flag `QLINK_S2_QUEUE_BACKPRESSURE` (default ON; set `=0` to revert to legacy queue depth & no pre-encode skip).
pub fn queue_backpressure_enabled() -> bool {
    std::env::var("QLINK_S2_QUEUE_BACKPRESSURE")
        .map(|v| {
            let t = v.trim();
            t != "0" && !t.eq_ignore_ascii_case("false")
        })
        .unwrap_or(true)
}

fn epoch_ms_now() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_millis() as u64)
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ActiveStreamState {
    pub fps: u32,
    pub bitrate_kbps: u32,
    pub width: u32,
    pub height: u32,
    pub encoder_name: String,
    pub encoder_hw: bool,
    pub codec_name: String,
}

/// Shared runtime controls owned by a single `(display_index, tier)` capture+encode producer.
/// Controller mutates bitrate/FPS/resolution/codec; Viewers read status and may only request IDR.
pub struct VideoProducerControl {
    pub stop: Arc<AtomicBool>,
    pub force_idr: Arc<AtomicBool>,
    pub target_bitrate: Arc<AtomicU32>,
    /// User's explicit manual preset bitrate ceiling (never modified by dynamic congestion backoff),
    /// used to strictly lock manual resolution tiers without mid-session resize oscillation.
    pub manual_bitrate_ceiling: Arc<AtomicU32>,
    pub target_fps: Arc<AtomicU32>,
    pub target_display: Arc<AtomicU32>,
    pub reload_capture: Arc<AtomicBool>,
    pub force_reconfig: Arc<AtomicBool>,
    pub capture_mode_label: Arc<Mutex<String>>,
    pub active_monitor_rect: Arc<Mutex<(i32, i32, u32, u32)>>,
    pub max_encode_w: Arc<AtomicU32>,
    pub max_encode_h: Arc<AtomicU32>,
    pub peer_max_w: Arc<AtomicU32>,
    pub peer_max_h: Arc<AtomicU32>,
    pub auto_quality: Arc<AtomicBool>,
    pub quality_intent_mode: Arc<AtomicU8>,
    pub target_min_qp: Arc<AtomicU32>,
    pub target_max_qp: Arc<AtomicU32>,
    pub tight_vbv: Arc<AtomicBool>,
    /// Live link cleanliness published by `NetSqc` so `EncodeSqc` never upscales during active loss/congestion.
    pub link_clean: Arc<AtomicBool>,
    pub user_scale_pct: Arc<AtomicU32>,
    pub show_native_cursor: Arc<AtomicBool>,
    pub peer_hw_cursor_passthrough: Arc<AtomicBool>,
    pub hw_cursor_omitted_active: Arc<AtomicBool>,
    pub resend_cursor: Arc<AtomicBool>,
    pub negotiated_codec: Arc<AtomicU8>,
    pub peer_protocol_v2: Arc<AtomicBool>,
    pub peer_hevc_444_decode: Arc<AtomicBool>,
    pub stream_state_tx: watch::Sender<ActiveStreamState>,
    pub cursor_tx: broadcast::Sender<CursorShape>,
    pub frame_seq: Arc<AtomicU32>,
    /// Stage 2 S2.2: Pre-encode backpressure signal from Controller (`0=ok, 1=mild, 2=heavy`).
    pub tx_backpressure_level: Arc<AtomicU8>,
    /// Stage 2 S2.1: Last authorized interactive input timestamp (epoch ms) for instant static-wake.
    pub last_input_epoch_ms: Arc<AtomicU64>,
    /// Stage 3: Live content class (`0=Static, 1=OfficeText, 2=Motion`) fed to encoder preset/QP/AQ.
    pub content_hint: Arc<AtomicU8>,
    /// Stage 3: Explicit weak-net quality degradation policy notice propagated to Viewer HUD.
    pub degradation_notice: Arc<Mutex<String>>,
    /// Process-wide per-rendition IDR arbiter shared by all subscribers (QLK-033).
    pub idr_arbiter: Arc<Mutex<qlink_media::idr::IdrArbiter>>,
}

impl VideoProducerControl {
    pub fn new(
        init_fps: u32,
        init_bitrate_kbps: u32,
        max_w: u32,
        max_h: u32,
        auto_quality: bool,
        prefer_hw: bool,
        init_codec: VideoCodec,
    ) -> Arc<Self> {
        let (stream_state_tx, _) = watch::channel(ActiveStreamState {
            fps: init_fps,
            bitrate_kbps: init_bitrate_kbps,
            width: 0,
            height: 0,
            encoder_name: String::new(),
            encoder_hw: prefer_hw,
            codec_name: if init_codec == VideoCodec::H265 {
                "HEVC".into()
            } else {
                "H264".into()
            },
        });
        let (cursor_tx, _) = broadcast::channel(16);
        Arc::new(Self {
            stop: Arc::new(AtomicBool::new(false)),
            force_idr: Arc::new(AtomicBool::new(true)),
            target_bitrate: Arc::new(AtomicU32::new(init_bitrate_kbps)),
            manual_bitrate_ceiling: Arc::new(AtomicU32::new(init_bitrate_kbps)),
            target_fps: Arc::new(AtomicU32::new(init_fps)),
            target_display: Arc::new(AtomicU32::new(0)),
            reload_capture: Arc::new(AtomicBool::new(false)),
            force_reconfig: Arc::new(AtomicBool::new(false)),
            capture_mode_label: Arc::new(Mutex::new("DXGI".to_string())),
            active_monitor_rect: Arc::new(Mutex::new((0, 0, 0, 0))),
            max_encode_w: Arc::new(AtomicU32::new(max_w)),
            max_encode_h: Arc::new(AtomicU32::new(max_h)),
            peer_max_w: Arc::new(AtomicU32::new(0)),
            peer_max_h: Arc::new(AtomicU32::new(0)),
            auto_quality: Arc::new(AtomicBool::new(auto_quality)),
            quality_intent_mode: Arc::new(AtomicU8::new(QualityIntentMode::Auto as u8)),
            target_min_qp: Arc::new(AtomicU32::new(10)),
            target_max_qp: Arc::new(AtomicU32::new(34)),
            tight_vbv: Arc::new(AtomicBool::new(false)),
            link_clean: Arc::new(AtomicBool::new(true)),
            user_scale_pct: Arc::new(AtomicU32::new(100)),
            show_native_cursor: Arc::new(AtomicBool::new(true)),
            peer_hw_cursor_passthrough: Arc::new(AtomicBool::new(false)),
            hw_cursor_omitted_active: Arc::new(AtomicBool::new(false)),
            resend_cursor: Arc::new(AtomicBool::new(false)),
            negotiated_codec: Arc::new(AtomicU8::new(init_codec as u8)),
            peer_protocol_v2: Arc::new(AtomicBool::new(true)),
            peer_hevc_444_decode: Arc::new(AtomicBool::new(false)),
            stream_state_tx,
            cursor_tx,
            frame_seq: Arc::new(AtomicU32::new(1)),
            tx_backpressure_level: Arc::new(AtomicU8::new(0)),
            last_input_epoch_ms: Arc::new(AtomicU64::new(0)),
            content_hint: Arc::new(AtomicU8::new(1)), // OfficeText default
            degradation_notice: Arc::new(Mutex::new(String::new())),
            idr_arbiter: Arc::new(Mutex::new(qlink_media::idr::IdrArbiter::new(
                qlink_media::idr::IdrRouteClass::DirectP2p,
                qlink_media::tuning::TuningProfile::load_from_env(),
            ))),
        })
    }

    /// Requests a keyframe through this rendition's shared `IdrArbiter` (QLK-033).
    /// Non-Controller viewers are globally throttled (`>= 1500ms` cooldown) so concurrent
    /// read-only sessions cannot induce IDR storms on the shared `High` rendition.
    pub fn request_idr_guarded(
        &self,
        is_controller: bool,
        reason: qlink_media::idr::IdrReason,
        now: Instant,
    ) -> bool {
        static DISABLE_ARBITER: OnceLock<bool> = OnceLock::new();
        let disabled = *DISABLE_ARBITER.get_or_init(|| {
            std::env::var("QLINK_DISABLE_VIEWER_IDR_ARBITER")
                .is_ok_and(|v| v == "1" || v.eq_ignore_ascii_case("true"))
        });
        if disabled {
            self.force_idr.store(true, Ordering::Release);
            return true;
        }
        let allowed = self
            .idr_arbiter
            .lock()
            .ok()
            .is_some_and(|mut a| a.request_for_role(reason, is_controller, now));
        if allowed {
            self.force_idr.store(true, Ordering::Release);
        }
        allowed
    }

    pub fn notify_idr_emitted(&self, rtt_ms: f64, now: Instant) {
        if let Ok(mut a) = self.idr_arbiter.lock() {
            a.on_idr_sent(rtt_ms, now);
        }
    }

    /// Lock-free interactive input signal for Stage 2 S2.1 instant static-screen wake.
    #[inline]
    pub fn mark_input_activity(&self) {
        self.last_input_epoch_ms
            .store(epoch_ms_now(), Ordering::Relaxed);
    }

    /// Returns `true` if authorized remote input occurred within `window_ms`.
    #[inline]
    pub fn input_active_within_ms(&self, window_ms: u64) -> bool {
        let last = self.last_input_epoch_ms.load(Ordering::Relaxed);
        last > 0 && epoch_ms_now().saturating_sub(last) <= window_ms
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum RenditionTier {
    High,
    Low,
}

/// Feature switch for `QLK-032` automatic heterogeneous Viewer tier migration on HEVC/4:4:4
/// upgrade (default `true`; set `QLINK_TIER_AUTO_MIGRATE=0` for instant rollback).
pub fn tier_auto_migrate_enabled() -> bool {
    !matches!(
        std::env::var("QLINK_TIER_AUTO_MIGRATE").as_deref(),
        Ok("0") | Ok("false") | Ok("FALSE")
    )
}

/// Zero-copy read-only encoded frame fanned out via `Arc` to all subscribers of a rendition.
#[derive(Clone, Debug)]
pub struct SharedEncodedFrame {
    #[cfg_attr(not(test), allow(dead_code))]
    pub frame_id: u32,
    pub codec: u8,
    pub keyframe: bool,
    pub data: Arc<[u8]>,
    pub encoded_at: Instant,
    pub capture_started: Instant,
    pub cap_delta_10us: u16,
    pub enc_delta_10us: u16,
    pub extra_flags: u8,
}

#[derive(Clone)]
pub struct SubscriberSender {
    pub tx: Arc<qlink_media::pipeline::FrameQueueTx<Arc<SharedEncodedFrame>>>,
    pub dropped_frames: Arc<AtomicU64>,
    pub needs_idr: Arc<AtomicBool>,
    pub is_controller: Arc<AtomicBool>,
    pub supports_hevc: Arc<AtomicBool>,
    pub supports_hevc_444: Arc<AtomicBool>,
    pub migrate_tx: Option<tokio::sync::mpsc::UnboundedSender<RenditionTier>>,
}

pub struct SubscriptionHandle {
    pub session_id: String,
    pub display_index: u32,
    pub tier: RenditionTier,
    pub rx: qlink_media::pipeline::FrameQueueRx<Arc<SharedEncodedFrame>>,
    #[cfg_attr(not(test), allow(dead_code))]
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
    codec: VideoCodec,
    chroma_444: bool,
    direct_consumer: bool,
    subscribers: HashMap<String, SubscriberSender>,
    producer: Option<Arc<VideoProducerControl>>,
    last_empty_at: Option<Instant>,
}

struct DisplayCaptureEntry {
    renditions: HashMap<RenditionTier, RenditionState>,
    last_empty_at: Option<Instant>,
    #[cfg(windows)]
    shared_vram_ring: Option<Arc<qlink_win_codec::vram_ring::VramInputRing>>,
}

#[cfg(test)]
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
    last_encoded_bytes: AtomicUsize,
    total_encoded_bytes: std::sync::atomic::AtomicU64,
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
            last_encoded_bytes: AtomicUsize::new(0),
            total_encoded_bytes: std::sync::atomic::AtomicU64::new(0),
        }
    }

    pub fn last_encoded_bytes(&self) -> usize {
        self.last_encoded_bytes.load(Ordering::Relaxed)
    }

    pub fn total_encoded_bytes(&self) -> u64 {
        self.total_encoded_bytes.load(Ordering::Relaxed)
    }

    #[cfg(windows)]
    pub fn publish_shared_ring(
        &self,
        display_index: u32,
        ring: Arc<qlink_win_codec::vram_ring::VramInputRing>,
    ) {
        let mut displays = self.displays.lock().unwrap_or_else(|e| e.into_inner());
        let entry = displays
            .entry(display_index)
            .or_insert_with(|| DisplayCaptureEntry {
                renditions: HashMap::new(),
                last_empty_at: None,
                shared_vram_ring: None,
            });
        entry.shared_vram_ring = Some(ring);
    }

    #[cfg(windows)]
    pub fn shared_ring(
        &self,
        display_index: u32,
    ) -> Option<Arc<qlink_win_codec::vram_ring::VramInputRing>> {
        let displays = self.displays.lock().unwrap_or_else(|e| e.into_inner());
        displays
            .get(&display_index)
            .and_then(|e| e.shared_vram_ring.clone())
    }

    #[cfg(windows)]
    pub fn clear_shared_ring(&self, display_index: u32) {
        let mut displays = self.displays.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(entry) = displays.get_mut(&display_index) {
            entry.shared_vram_ring = None;
        }
    }

    pub fn global() -> Arc<Self> {
        static GLOBAL: OnceLock<Arc<CaptureRegistry>> = OnceLock::new();
        GLOBAL.get_or_init(|| Arc::new(CaptureRegistry::new())).clone()
    }

    /// Selects `High` or `Low` rendition for an incoming viewer (`QLK-032`):
    /// - Controller always gets `High`.
    /// - Legacy H.264-only viewers joining an active HEVC/AV1 `High` session route to `Low` (H.264)
    ///   so they NEVER drag down the `High` rendition's codec or sharpness!
    #[cfg(test)]
    pub fn choose_tier_for_viewer(
        &self,
        display_index: u32,
        is_controller: bool,
        viewer_supports_hevc: bool,
    ) -> (RenditionTier, VideoCodec) {
        self.choose_tier_for_viewer_caps(display_index, is_controller, viewer_supports_hevc, false)
    }

    /// Capability-aware `High` / `Low` rendition selector (`QLK-032`):
    /// handles both HEVC/AV1 codec mismatch AND HEVC 4:4:4 chroma mismatch while letting
    /// compatible viewers share `High` zero-copy.
    pub fn choose_tier_for_viewer_caps(
        &self,
        display_index: u32,
        is_controller: bool,
        viewer_supports_hevc: bool,
        viewer_supports_444: bool,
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
        let high_state = g
            .get(&display_index)
            .and_then(|d| d.renditions.get(&RenditionTier::High))
            .map(|r| (r.codec, r.chroma_444));
        match high_state {
            Some((high_codec, high_444)) => {
                let codec_incompatible =
                    matches!(high_codec, VideoCodec::H265 | VideoCodec::Av1) && !viewer_supports_hevc;
                let chroma_incompatible = high_444 && !viewer_supports_444;
                if codec_incompatible || chroma_incompatible {
                    (RenditionTier::Low, VideoCodec::H264)
                } else {
                    (RenditionTier::High, high_codec)
                }
            }
            None => {
                let codec = if viewer_supports_hevc {
                    VideoCodec::H265
                } else {
                    VideoCodec::H264
                };
                (RenditionTier::High, codec)
            }
        }
    }

    /// Subscribes a viewer to `(display_index, tier)` enforcing `MAX_CONCURRENT_VIEWERS` & `MAX_ACTIVE_RENDITIONS`.
    #[cfg(test)]
    pub fn subscribe(
        self: &Arc<Self>,
        display_index: u32,
        tier: RenditionTier,
        codec: VideoCodec,
        session_id: String,
        _is_controller: bool,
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
                renditions: HashMap::new(),
                last_empty_at: None,
                #[cfg(windows)]
                shared_vram_ring: None,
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
                    codec,
                    chroma_444: false,
                    direct_consumer,
                    subscribers: HashMap::new(),
                    producer: None,
                    last_empty_at: None,
                },
            );
        }

        let q_cap = if queue_backpressure_enabled() {
            SUBSCRIBER_QUEUE_CAP_S2
        } else {
            SUBSCRIBER_QUEUE_CAP_LEGACY
        };
        let (tx, rx) = qlink_media::pipeline::frame_queue(q_cap);
        let dropped_frames = Arc::new(AtomicU64::new(0));
        let rend = entry.renditions.get_mut(&tier).unwrap();
        rend.last_empty_at = None;
        rend.subscribers.insert(
            session_id.clone(),
            SubscriberSender {
                tx: Arc::new(tx),
                dropped_frames: dropped_frames.clone(),
                needs_idr: Arc::new(AtomicBool::new(true)),
                is_controller: Arc::new(AtomicBool::new(_is_controller)),
                supports_hevc: Arc::new(AtomicBool::new(false)),
                supports_hevc_444: Arc::new(AtomicBool::new(false)),
                migrate_tx: None,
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

    /// Subscribes a viewer and either attaches to the live producer for `(display_index, tier)`
    /// (`should_spawn = false`, requesting an immediate IDR) or installs a new producer
    /// (`should_spawn = true`). Guarantees I1/I2 single capture+encode ownership per rendition!
    pub fn subscribe_with_producer<F>(
        self: &Arc<Self>,
        display_index: u32,
        tier: RenditionTier,
        codec: VideoCodec,
        session_id: String,
        _is_controller: bool,
        make_ctrl: F,
    ) -> Result<(SubscriptionHandle, Arc<VideoProducerControl>, bool), String>
    where
        F: FnOnce() -> Arc<VideoProducerControl>,
    {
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
                renditions: HashMap::new(),
                last_empty_at: None,
                #[cfg(windows)]
                shared_vram_ring: None,
            });
        entry.last_empty_at = None;

        if !entry.renditions.contains_key(&tier) {
            if entry.renditions.len() >= MAX_ACTIVE_RENDITIONS {
                return Err(format!(
                    "rendition budget exhausted (max {MAX_ACTIVE_RENDITIONS} per display)"
                ));
            }
            let direct_consumer = !entry.renditions.values().any(|r| r.direct_consumer);
            entry.renditions.insert(
                tier,
                RenditionState {
                    codec,
                    chroma_444: false,
                    direct_consumer,
                    subscribers: HashMap::new(),
                    producer: None,
                    last_empty_at: None,
                },
            );
        }

        let q_cap = if queue_backpressure_enabled() {
            SUBSCRIBER_QUEUE_CAP_S2
        } else {
            SUBSCRIBER_QUEUE_CAP_LEGACY
        };
        let (tx, rx) = qlink_media::pipeline::frame_queue(q_cap);
        let dropped_frames = Arc::new(AtomicU64::new(0));
        let rend = entry.renditions.get_mut(&tier).unwrap();
        rend.last_empty_at = None;
        rend.subscribers.insert(
            session_id.clone(),
            SubscriberSender {
                tx: Arc::new(tx),
                dropped_frames: dropped_frames.clone(),
                needs_idr: Arc::new(AtomicBool::new(true)),
                is_controller: Arc::new(AtomicBool::new(_is_controller)),
                supports_hevc: Arc::new(AtomicBool::new(false)),
                supports_hevc_444: Arc::new(AtomicBool::new(false)),
                migrate_tx: None,
            },
        );
        let (ctrl, should_spawn) = if let Some(existing) = rend.producer.as_ref() {
            existing.force_idr.store(true, Ordering::Release);
            (existing.clone(), false)
        } else {
            let created = make_ctrl();
            rend.producer = Some(created.clone());
            (created, true)
        };
        Ok((
            SubscriptionHandle {
                session_id,
                display_index,
                tier,
                rx,
                dropped_frames,
                registry: self.clone(),
            },
            ctrl,
            should_spawn,
        ))
    }

    pub fn subscriber_count(&self, display_index: u32, tier: RenditionTier) -> usize {
        let g = self.displays.lock().unwrap_or_else(|e| e.into_inner());
        g.get(&display_index)
            .and_then(|d| d.renditions.get(&tier))
            .map_or(0, |r| r.subscribers.len())
    }

    pub fn has_subscribers(&self, display_index: u32, tier: RenditionTier) -> bool {
        self.subscriber_count(display_index, tier) > 0
    }

    pub fn attach_migration_channel(
        &self,
        display_index: u32,
        tier: RenditionTier,
        session_id: &str,
        tx: tokio::sync::mpsc::UnboundedSender<RenditionTier>,
    ) {
        let mut g = self.displays.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(sub) = g
            .get_mut(&display_index)
            .and_then(|d| d.renditions.get_mut(&tier))
            .and_then(|r| r.subscribers.get_mut(session_id))
        {
            sub.migrate_tx = Some(tx);
        }
    }

    pub fn update_subscriber_caps(
        &self,
        display_index: u32,
        tier: RenditionTier,
        session_id: &str,
        is_controller: bool,
        supports_hevc: bool,
        supports_hevc_444: bool,
    ) {
        let g = self.displays.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(sub) = g
            .get(&display_index)
            .and_then(|d| d.renditions.get(&tier))
            .and_then(|r| r.subscribers.get(session_id))
        {
            sub.is_controller.store(is_controller, Ordering::Release);
            sub.supports_hevc.store(supports_hevc, Ordering::Release);
            sub.supports_hevc_444
                .store(supports_hevc_444, Ordering::Release);
        }
    }

    /// Updates `High`'s live codec / 4:4:4 state and notifies all incompatible existing non-controller
    /// subscribers on `High` to migrate to `RenditionTier::Low` (`QLK-032`).
    pub fn upgrade_high_and_notify_incompatible(
        &self,
        display_index: u32,
        new_codec: VideoCodec,
        new_chroma_444: bool,
        exempt_session_id: &str,
    ) -> Vec<String> {
        let mut notify_list: Vec<(String, tokio::sync::mpsc::UnboundedSender<RenditionTier>)> =
            Vec::new();
        {
            let mut g = self.displays.lock().unwrap_or_else(|e| e.into_inner());
            if let Some(rend) = g
                .get_mut(&display_index)
                .and_then(|d| d.renditions.get_mut(&RenditionTier::High))
            {
                rend.codec = new_codec;
                rend.chroma_444 = new_chroma_444;
                if tier_auto_migrate_enabled() {
                    let needs_hevc = matches!(new_codec, VideoCodec::H265 | VideoCodec::Av1);
                    for (sid, sub) in &rend.subscribers {
                        if sid == exempt_session_id || sub.is_controller.load(Ordering::Acquire) {
                            continue;
                        }
                        let hevc_mismatch =
                            needs_hevc && !sub.supports_hevc.load(Ordering::Acquire);
                        let chroma_mismatch =
                            new_chroma_444 && !sub.supports_hevc_444.load(Ordering::Acquire);
                        if hevc_mismatch || chroma_mismatch {
                            if let Some(ref tx) = sub.migrate_tx {
                                notify_list.push((sid.clone(), tx.clone()));
                            }
                        }
                    }
                }
            }
        }
        let mut migrated = Vec::with_capacity(notify_list.len());
        for (sid, tx) in notify_list {
            if tx.send(RenditionTier::Low).is_ok() {
                migrated.push(sid);
            }
        }
        migrated
    }

    #[allow(dead_code)]
    pub fn update_rendition_codec(
        &self,
        display_index: u32,
        tier: RenditionTier,
        codec: VideoCodec,
    ) {
        let mut g = self.displays.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(rend) = g
            .get_mut(&display_index)
            .and_then(|d| d.renditions.get_mut(&tier))
        {
            rend.codec = codec;
        }
    }

    pub fn active_high_codec(&self, display_index: u32) -> Option<VideoCodec> {
        let g = self.displays.lock().unwrap_or_else(|e| e.into_inner());
        g.get(&display_index)
            .and_then(|d| d.renditions.get(&RenditionTier::High))
            .map(|r| r.codec)
    }

    /// Atomically clears the producer ONLY if no subscribers remain and `ctrl` is still the active
    /// producer (race-free shutdown; prevents leaking capture/encoder handles or killing a new joiner).
    pub fn release_producer_if_empty(
        &self,
        display_index: u32,
        tier: RenditionTier,
        ctrl: &Arc<VideoProducerControl>,
    ) -> bool {
        let mut g = self.displays.lock().unwrap_or_else(|e| e.into_inner());
        let Some(entry) = g.get_mut(&display_index) else {
            return true;
        };
        let should_clear = entry.renditions.get(&tier).is_none_or(|r| {
            r.subscribers.is_empty()
                && r.producer
                    .as_ref()
                    .is_none_or(|p| Arc::ptr_eq(p, ctrl))
        });
        if !should_clear {
            return false;
        }
        entry.renditions.remove(&tier);
        if entry.renditions.is_empty() {
            g.remove(&display_index);
        }
        true
    }

    /// Unconditionally clears this producer slot if `ctrl` is still registered (used on fatal error).
    pub fn force_release_producer(
        &self,
        display_index: u32,
        tier: RenditionTier,
        ctrl: &Arc<VideoProducerControl>,
    ) {
        let mut g = self.displays.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(entry) = g.get_mut(&display_index) {
            if let Some(rend) = entry.renditions.get_mut(&tier) {
                if rend.producer.as_ref().is_some_and(|p| Arc::ptr_eq(p, ctrl)) {
                    rend.producer = None;
                }
            }
            if entry
                .renditions
                .get(&tier)
                .is_some_and(|r| r.subscribers.is_empty() && r.producer.is_none())
            {
                entry.renditions.remove(&tier);
            }
            if entry.renditions.is_empty() {
                g.remove(&display_index);
            }
        }
    }

    /// Non-blocking `Arc` fanout to all subscribers of `(display_index, tier)`.
    /// Slow subscribers drop on their own bounded channel (setting `needs_idr`) without ever stalling others!
    pub fn fanout_frame(
        &self,
        display_index: u32,
        tier: RenditionTier,
        frame: Arc<SharedEncodedFrame>,
    ) -> (usize, usize) {
        self.last_encoded_bytes
            .store(frame.data.len(), Ordering::Relaxed);
        self.total_encoded_bytes
            .fetch_add(frame.data.len() as u64, Ordering::Relaxed);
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
            // Keyframe-priority bounded eviction (Stage 2 S2.2): keyframes unconditionally evict
            // stale queued P-frames instead of getting rejected by `Full`, and never block encoding!
            match sub.tx.push(frame.clone(), frame.keyframe) {
                qlink_media::pipeline::PushOutcome::Queued { superseded } => {
                    if superseded > 0 {
                        sub.dropped_frames
                            .fetch_add(superseded as u64, Ordering::Relaxed);
                    }
                    delivered += 1;
                }
                qlink_media::pipeline::PushOutcome::Overflow => {
                    sub.dropped_frames.fetch_add(1, Ordering::Relaxed);
                    sub.needs_idr.store(true, Ordering::Release);
                    dropped += 1;
                }
                qlink_media::pipeline::PushOutcome::WaitingForIdr
                | qlink_media::pipeline::PushOutcome::Closed => {}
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
    /// Stage 6 (QLK-055): Enabled in production builds and signals any orphaned producer to stop cleanly.
    pub fn reap_expired(&self, now: Instant) -> (usize, usize) {
        let mut g = self.displays.lock().unwrap_or_else(|e| e.into_inner());
        let mut reaped_rend = 0usize;
        let mut reaped_disp = 0usize;
        for entry in g.values_mut() {
            let before = entry.renditions.len();
            entry.renditions.retain(|_, r| {
                let keep = !r.subscribers.is_empty()
                    || r.last_empty_at
                        .is_none_or(|t| now.saturating_duration_since(t) < RENDITION_GRACE_PERIOD);
                if !keep {
                    if let Some(ref prod) = r.producer {
                        prod.stop.store(true, Ordering::Release);
                    }
                }
                keep
            });
            let removed = before - entry.renditions.len();
            reaped_rend += removed;
            if entry.renditions.is_empty() {
                entry.shared_vram_ring = None;
                if entry.last_empty_at.is_none() {
                    entry.last_empty_at = Some(now);
                }
            }
        }
        let before_d = g.len();
        g.retain(|_, d| {
            let keep = !d.renditions.is_empty()
                || d.last_empty_at
                    .is_none_or(|t| now.saturating_duration_since(t) < CAPTURE_GRACE_PERIOD);
            if !keep {
                d.shared_vram_ring = None;
            }
            keep
        });
        reaped_disp += before_d - g.len();
        (reaped_disp, reaped_rend)
    }

    #[cfg(test)]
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
                encoded_at: Instant::now(),
                capture_started: Instant::now(),
                cap_delta_10us: 10,
                enc_delta_10us: 20,
                extra_flags: 0,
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

    #[test]
    fn shared_producer_spawns_once_for_multiple_viewers_and_releases_when_empty() {
        let reg = Arc::new(CaptureRegistry::new());
        let (sub1, ctrl1, spawn1) = reg
            .subscribe_with_producer(
                0,
                RenditionTier::High,
                VideoCodec::H264,
                "ctrl-1".into(),
                true,
                || VideoProducerControl::new(60, 8000, 1920, 1080, true, true, VideoCodec::H264),
            )
            .unwrap();
        assert!(spawn1, "first subscriber must spawn the single shared producer");
        ctrl1.force_idr.store(false, Ordering::Release);

        let (sub2, ctrl2, spawn2) = reg
            .subscribe_with_producer(
                0,
                RenditionTier::High,
                VideoCodec::H264,
                "viewer-2".into(),
                false,
                || unreachable!("must reuse live producer for second viewer"),
            )
            .unwrap();
        assert!(!spawn2, "second subscriber must share existing producer");
        assert!(Arc::ptr_eq(&ctrl1, &ctrl2));
        assert!(
            ctrl1.force_idr.load(Ordering::Acquire),
            "joining viewer must request immediate IDR on shared producer"
        );

        // Cannot release while subscribers remain
        drop(sub1);
        assert!(!reg.release_producer_if_empty(0, RenditionTier::High, &ctrl1));
        drop(sub2);
        assert!(reg.release_producer_if_empty(0, RenditionTier::High, &ctrl1));
        assert_eq!(reg.snapshot().active_displays, 0);
    }

    #[test]
    fn stage2_s22_full_queue_keyframe_evicts_stale_non_keyframes_without_blocking() {
        let reg = Arc::new(CaptureRegistry::new());
        let mut sub = reg
            .subscribe(0, RenditionTier::High, VideoCodec::H264, "s2-1".into(), true)
            .unwrap();
        let make_frame = |fid: u32, keyframe: bool| {
            Arc::new(SharedEncodedFrame {
                frame_id: fid,
                codec: VideoCodec::H264 as u8,
                keyframe,
                data: Arc::from(b"nalu".as_slice()),
                encoded_at: Instant::now(),
                capture_started: Instant::now(),
                cap_delta_10us: 5,
                enc_delta_10us: 10,
                extra_flags: 0,
            })
        };
        // Fill subscriber queue to capacity with IDR + P-frames
        assert_eq!(reg.fanout_frame(0, RenditionTier::High, make_frame(1, true)), (1, 0));
        assert_eq!(reg.fanout_frame(0, RenditionTier::High, make_frame(2, false)), (1, 0));
        assert_eq!(reg.fanout_frame(0, RenditionTier::High, make_frame(3, false)), (1, 0));
        // Incoming recovery keyframe MUST evict stale non-keyframes and enqueue immediately (never Full!)
        assert_eq!(reg.fanout_frame(0, RenditionTier::High, make_frame(4, true)), (1, 0));
        let got = sub.rx.try_recv().expect("keyframe must supersede stale queue");
        assert_eq!(got.frame_id, 4);
        assert!(got.keyframe);
        assert!(sub.dropped_frames.load(Ordering::Relaxed) >= 3);
    }

    #[test]
    fn qlk032_h264_viewer_first_then_hevc_controller_auto_migrates_to_low() {
        let reg = Arc::new(CaptureRegistry::new());
        // 1. H.264-only Viewer joins first and attaches to High(H.264)
        let (_v_sub, _v_ctrl, v_spawn) = reg
            .subscribe_with_producer(
                0,
                RenditionTier::High,
                VideoCodec::H264,
                "viewer-h264".into(),
                false,
                || VideoProducerControl::new(60, 8000, 1920, 1080, true, true, VideoCodec::H264),
            )
            .unwrap();
        assert!(v_spawn);
        let (mig_tx, mut mig_rx) = tokio::sync::mpsc::unbounded_channel();
        reg.attach_migration_channel(0, RenditionTier::High, "viewer-h264", mig_tx);
        reg.update_subscriber_caps(0, RenditionTier::High, "viewer-h264", false, false, false);

        // 2. HEVC Controller joins later on High and upgrades High -> H265
        let (_c_sub, _c_ctrl, c_spawn) = reg
            .subscribe_with_producer(
                0,
                RenditionTier::High,
                VideoCodec::H265,
                "ctrl-hevc".into(),
                true,
                || unreachable!("High producer already running"),
            )
            .unwrap();
        assert!(!c_spawn);
        reg.update_subscriber_caps(0, RenditionTier::High, "ctrl-hevc", true, true, false);

        let migrated = reg.upgrade_high_and_notify_incompatible(0, VideoCodec::H265, false, "ctrl-hevc");
        assert_eq!(migrated, vec!["viewer-h264".to_string()]);
        assert_eq!(mig_rx.try_recv().ok(), Some(RenditionTier::Low));

        // 3. Newly joining H.264-only viewer chooses Low(H.264); HEVC viewer shares High(H265)
        assert_eq!(
            reg.choose_tier_for_viewer_caps(0, false, false, false),
            (RenditionTier::Low, VideoCodec::H264)
        );
        assert_eq!(
            reg.choose_tier_for_viewer_caps(0, false, true, false),
            (RenditionTier::High, VideoCodec::H265)
        );
    }

    #[test]
    fn qlk032_444_upgrade_migrates_non444_hevc_viewer_to_low() {
        let reg = Arc::new(CaptureRegistry::new());
        let (_c_sub, _c_ctrl, _) = reg
            .subscribe_with_producer(
                0,
                RenditionTier::High,
                VideoCodec::H265,
                "ctrl-444".into(),
                true,
                || VideoProducerControl::new(60, 12000, 1920, 1080, true, true, VideoCodec::H265),
            )
            .unwrap();
        let (_v_sub, _v_ctrl, _) = reg
            .subscribe_with_producer(
                0,
                RenditionTier::High,
                VideoCodec::H265,
                "viewer-hevc420".into(),
                false,
                || unreachable!(),
            )
            .unwrap();
        let (mig_tx, mut mig_rx) = tokio::sync::mpsc::unbounded_channel();
        reg.attach_migration_channel(0, RenditionTier::High, "viewer-hevc420", mig_tx);
        reg.update_subscriber_caps(0, RenditionTier::High, "viewer-hevc420", false, true, false);

        // Controller toggles HEVC 4:4:4 -> 4:2:0-only viewer MUST migrate to Low(H.264)!
        let migrated = reg.upgrade_high_and_notify_incompatible(0, VideoCodec::H265, true, "ctrl-444");
        assert_eq!(migrated, vec!["viewer-hevc420".to_string()]);
        assert_eq!(mig_rx.try_recv().ok(), Some(RenditionTier::Low));
        assert_eq!(
            reg.choose_tier_for_viewer_caps(0, false, true, false),
            (RenditionTier::Low, VideoCodec::H264)
        );
        assert_eq!(
            reg.choose_tier_for_viewer_caps(0, false, true, true),
            (RenditionTier::High, VideoCodec::H265)
        );
    }
}
