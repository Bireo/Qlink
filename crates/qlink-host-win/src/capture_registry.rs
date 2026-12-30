//! Process-wide Capture Ownership, Dual-Rendition Admission (`High`/`Low`), and Subscription Fanout (M2).
//!
//! Enforces v2.0 Architecture Invariants:
//! - I1: At most 1 capture owner per `display_index` (`CaptureRegistry`).
//! - I2: At most 2 active video renditions (`High` + `Low`), single-viewer keeps `direct_consumer` zero-copy.
//! - I3: Slow subscribers (e.g. 1 Mbps viewer) drop on their own bounded channel and NEVER block encoding or Controller.
//! - I6: Lock hierarchy `CaptureRegistry -> Rendition -> Subscription`; last subscriber leaving triggers clean teardown.

use qlink_proto::control::{CursorShape, QualityIntentMode, VideoCodec};
use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, AtomicU8, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
#[cfg(test)]
use std::time::Duration;
use std::time::Instant;
use tokio::sync::{broadcast, mpsc, watch};

pub const MAX_ACTIVE_RENDITIONS: usize = 2;
pub const MAX_CONCURRENT_VIEWERS: usize = 4;
#[cfg(test)]
pub const CAPTURE_GRACE_PERIOD: Duration = Duration::from_secs(10);
#[cfg(test)]
pub const RENDITION_GRACE_PERIOD: Duration = Duration::from_secs(5);
// 8-frame subscriber channel absorbs 120/144fps OS scheduling bursts without triggering IDR storms
// (stale frames >120ms are still dropped downstream in video_tx_task).
const SUBSCRIBER_QUEUE_CAP: usize = 8;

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
    pub target_fps: Arc<AtomicU32>,
    pub target_display: Arc<AtomicU32>,
    pub reload_capture: Arc<AtomicBool>,
    pub force_reconfig: Arc<AtomicBool>,
    pub capture_mode_label: Arc<Mutex<String>>,
    pub(crate) first_frame_diagnostic: crate::host_status_truth::FirstFrameDiagnostic,
    pub active_monitor_rect: Arc<Mutex<(i32, i32, u32, u32)>>,
    pub max_encode_w: Arc<AtomicU32>,
    pub max_encode_h: Arc<AtomicU32>,
    pub peer_max_w: Arc<AtomicU32>,
    pub peer_max_h: Arc<AtomicU32>,
    /// Peer advertised display refresh rate ceiling (`0` = unknown/unbounded, `>= 30` = cap target FPS).
    pub peer_max_fps: Arc<AtomicU32>,
    /// Monotonic epoch bumped strictly on explicit user FPS changes (prevents guard state clobbering).
    pub user_fps_epoch: Arc<AtomicU64>,
    /// Optional FPS cap set by `headroom_fps_guard` so telemetry recovery never fights GPU headroom guard (`0` = none).
    pub headroom_fps_cap: Arc<AtomicU32>,
    /// True when the active controller is a mobile client (`android`/`ios`), so manual UHD/Original
    /// unlocks crisp 2K (2560x1440) without forcing 4K beyond the phone's hardware decoder budget.
    pub peer_is_mobile: Arc<AtomicBool>,
    pub auto_quality: Arc<AtomicBool>,
    pub manual_tier_kbps: Arc<AtomicU32>,
    /// Reversible soft FPS ceiling applied when mobile telemetry reports Serious(2) / Critical(3)
    /// thermal state (`0` = no thermal cap). Never clobbers user's manual quality tier!
    pub thermal_fps_cap: Arc<AtomicU32>,
    cooling: Mutex<Option<(Instant, Instant)>>,
    pub delta_frame_bytes: Arc<AtomicUsize>,
    pub last_idr_bytes: Arc<AtomicUsize>,
    pub link_clean: Arc<AtomicBool>,
    /// Expiring limit owned by the controlling session. Never change user presets.
    pub weak_limit: Mutex<Option<(Instant, qlink_media::weak_link::Level)>>,
    pub quality_intent_mode: Arc<AtomicU8>,
    pub target_min_qp: Arc<AtomicU32>,
    pub target_max_qp: Arc<AtomicU32>,
    pub tight_vbv: Arc<AtomicBool>,
    pub user_scale_pct: Arc<AtomicU32>,
    /// Explicit GPU Super-Resolution target resolution packed as `(width << 32) | height` (`0` = off / 1:1 native).
    /// Runs pure-VRAM discrete-GPU-priority spatial upscaling + RCAS sharpening without mutating Windows DPI!
    pub super_res_target: Arc<std::sync::atomic::AtomicU64>,
    pub show_native_cursor: Arc<AtomicBool>,
    pub peer_hw_cursor_passthrough: Arc<AtomicBool>,
    pub hw_cursor_omitted_active: Arc<AtomicBool>,
    pub resend_cursor: Arc<AtomicBool>,
    pub negotiated_codec: Arc<AtomicU8>,
    /// Monotonic epoch bumped whenever `negotiated_codec` changes (`Hello` / `CodecFallback`),
    /// allowing `video_tx_task` to flush stale pre-negotiation queued frames and wait for IDR.
    pub codec_epoch: Arc<AtomicU64>,
    pub peer_protocol_v2: Arc<AtomicBool>,
    pub peer_hevc_444_decode: Arc<AtomicBool>,
    pub stream_state_tx: watch::Sender<ActiveStreamState>,
    pub cursor_tx: broadcast::Sender<CursorShape>,
    pub frame_seq: Arc<AtomicU32>,
    /// Node B3：Host `1-to-1` 待失效编码时间戳队列（容量上限 16，编码线程弹出并触发 `nvEncInvalidateRefFrames`）。
    pub pending_ltr_invalidate: Arc<Mutex<VecDeque<u64>>>,
}

impl VideoProducerControl {
    // Tighten immediately. Loosen one step per five seconds of continuous
    // cooler reports. A disconnect or suspend does not qualify as cooling.
    fn update_thermal_cap(&self, requested: u32, now: Instant) {
        let mut cooling = self.cooling.lock().unwrap_or_else(|e| e.into_inner());
        let current = self.thermal_fps_cap.load(Ordering::Acquire);
        let cap = if current != 0 && (requested == 0 || requested > current) {
            let (since, last) = cooling.get_or_insert((now, now));
            if now.saturating_duration_since(*last).as_secs() >= 2 { *since = now; }
            *last = now;
            if now.saturating_duration_since(*since).as_secs() < 5 { return; }
            if current == 45 { 60 } else { requested }
        } else {
            requested
        };
        *cooling = None;
        self.thermal_fps_cap.store(cap, Ordering::Release);
    }

    pub fn low_rendition_fps(&self) -> u32 {
        let requested = self.target_fps.load(Ordering::Relaxed).clamp(10, 60);
        self.current_weak_limit().fps(super::effective_fps_with_headroom(
            requested,
            self.peer_max_fps.load(Ordering::Acquire),
            self.thermal_fps_cap.load(Ordering::Acquire),
            self.headroom_fps_cap.load(Ordering::Acquire),
        ))
    }

    /// Secondary viewers of the same rendition cannot change the controller's
    /// encoder settings. A dedicated rendition still follows its sole viewer.
    pub fn apply_viewer_feedback(&self, controller: bool, subscribers: usize,
                                 thermal_level: u32, clean: bool) -> bool {
        if !controller && subscribers > 1 { return false; }
        let cap = match thermal_level {
            3.. => 45,
            2 => 60,
            _ => 0,
        };
        self.update_thermal_cap(cap, Instant::now());
        self.link_clean.store(clean, Ordering::Relaxed);
        true
    }

    pub fn current_weak_limit(&self) -> qlink_media::weak_link::Level {
        if !self.auto_quality.load(Ordering::Relaxed) {
            return Default::default();
        }
        self.weak_limit.lock().ok().and_then(|g| *g)
            .filter(|(at, _)| at.elapsed() < std::time::Duration::from_secs(2))
            .map(|(_, level)| level).unwrap_or_default()
    }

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
            target_fps: Arc::new(AtomicU32::new(init_fps)),
            target_display: Arc::new(AtomicU32::new(0)),
            reload_capture: Arc::new(AtomicBool::new(false)),
            force_reconfig: Arc::new(AtomicBool::new(false)),
            capture_mode_label: Arc::new(Mutex::new("DXGI".to_string())),
            first_frame_diagnostic: crate::host_status_truth::FirstFrameDiagnostic::default(),
            active_monitor_rect: Arc::new(Mutex::new((0, 0, 0, 0))),
            max_encode_w: Arc::new(AtomicU32::new(max_w)),
            max_encode_h: Arc::new(AtomicU32::new(max_h)),
            peer_max_w: Arc::new(AtomicU32::new(0)),
            peer_max_h: Arc::new(AtomicU32::new(0)),
            peer_max_fps: Arc::new(AtomicU32::new(0)),
            user_fps_epoch: Arc::new(AtomicU64::new(0)),
            headroom_fps_cap: Arc::new(AtomicU32::new(0)),
            peer_is_mobile: Arc::new(AtomicBool::new(false)),
            auto_quality: Arc::new(AtomicBool::new(auto_quality)),
            manual_tier_kbps: Arc::new(AtomicU32::new(if auto_quality { 0 } else { init_bitrate_kbps })),
            thermal_fps_cap: Arc::new(AtomicU32::new(0)),
            cooling: Mutex::new(None),
            delta_frame_bytes: Arc::new(AtomicUsize::new(0)),
            last_idr_bytes: Arc::new(AtomicUsize::new(0)),
            link_clean: Arc::new(AtomicBool::new(true)),
            weak_limit: Mutex::new(None),
            quality_intent_mode: Arc::new(AtomicU8::new(QualityIntentMode::Auto as u8)),
            target_min_qp: Arc::new(AtomicU32::new(10)),
            target_max_qp: Arc::new(AtomicU32::new(34)),
            tight_vbv: Arc::new(AtomicBool::new(false)),
            user_scale_pct: Arc::new(AtomicU32::new(100)),
            super_res_target: Arc::new(std::sync::atomic::AtomicU64::new(0)),
            show_native_cursor: Arc::new(AtomicBool::new(true)),
            peer_hw_cursor_passthrough: Arc::new(AtomicBool::new(false)),
            hw_cursor_omitted_active: Arc::new(AtomicBool::new(false)),
            resend_cursor: Arc::new(AtomicBool::new(false)),
            negotiated_codec: Arc::new(AtomicU8::new(init_codec as u8)),
            codec_epoch: Arc::new(AtomicU64::new(0)),
            peer_protocol_v2: Arc::new(AtomicBool::new(true)),
            peer_hevc_444_decode: Arc::new(AtomicBool::new(false)),
            stream_state_tx,
            cursor_tx,
            frame_seq: Arc::new(AtomicU32::new(1)),
            pending_ltr_invalidate: Arc::new(Mutex::new(VecDeque::with_capacity(16))),
        })
    }

    /// Node B3：压入待失效的编码时间戳（去重连续重复项并限制队列上限为 16）。
    #[cfg(test)]
    pub fn push_ltr_invalidate(&self, encode_ts: u64) {
        Self::push_ltr_invalidate_into(&self.pending_ltr_invalidate, encode_ts);
    }

    /// Node B3：向指定队列压入待失效的编码时间戳（去重连续重复项并限制队列上限为 16）。
    pub fn push_ltr_invalidate_into(queue: &Arc<Mutex<VecDeque<u64>>>, encode_ts: u64) {
        if encode_ts == 0 {
            return;
        }
        if let Ok(mut q) = queue.lock() {
            if q.back().copied() == Some(encode_ts) {
                return;
            }
            if q.len() >= 16 {
                q.pop_front();
            }
            q.push_back(encode_ts);
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum RenditionTier {
    High,
    Low,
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
    /// Node B3：来自编码器的单调 `inputTimeStamp`（NVENC >= 1，非 NVENC 为 0）。
    pub encode_timestamp: u64,
}

#[derive(Clone)]
pub struct SubscriberSender {
    pub sub_id: u64,
    pub tx: mpsc::Sender<Arc<SharedEncodedFrame>>,
    pub dropped_frames: Arc<AtomicU64>,
    pub needs_idr: Arc<AtomicBool>,
}

pub struct SubscriptionHandle {
    pub session_id: String,
    pub sub_id: u64,
    pub display_index: u32,
    pub tier: RenditionTier,
    pub rx: mpsc::Receiver<Arc<SharedEncodedFrame>>,
    #[cfg_attr(not(test), allow(dead_code))]
    pub dropped_frames: Arc<AtomicU64>,
    registry: Arc<CaptureRegistry>,
}

impl Drop for SubscriptionHandle {
    fn drop(&mut self) {
        self.registry.unsubscribe_if_matches(
            self.display_index,
            self.tier,
            &self.session_id,
            self.sub_id,
        );
    }
}

struct RenditionState {
    codec: VideoCodec,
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
    next_sub_id: AtomicU64,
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
            next_sub_id: AtomicU64::new(1),
        }
    }

    fn count_distinct_viewers_locked(g: &HashMap<u32, DisplayCaptureEntry>) -> usize {
        let distinct: HashSet<&str> = g
            .values()
            .flat_map(|d| d.renditions.values())
            .flat_map(|r| r.subscribers.keys().map(String::as_str))
            .collect();
        distinct.len()
    }

    fn is_session_subscribed_locked(
        g: &HashMap<u32, DisplayCaptureEntry>,
        session_id: &str,
    ) -> bool {
        g.values()
            .flat_map(|d| d.renditions.values())
            .any(|r| r.subscribers.contains_key(session_id))
    }

    pub fn last_encoded_bytes(&self) -> usize {
        self.last_encoded_bytes.load(Ordering::Relaxed)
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

    /// Selects `High` or `Low` rendition for an incoming viewer:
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
        if !Self::is_session_subscribed_locked(&g, &session_id)
            && Self::count_distinct_viewers_locked(&g) >= MAX_CONCURRENT_VIEWERS
        {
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
                    direct_consumer,
                    subscribers: HashMap::new(),
                    producer: None,
                    last_empty_at: None,
                },
            );
        }

        let (tx, rx) = mpsc::channel(SUBSCRIBER_QUEUE_CAP);
        let dropped_frames = Arc::new(AtomicU64::new(0));
        let sub_id = self.next_sub_id.fetch_add(1, Ordering::Relaxed);
        let rend = entry.renditions.get_mut(&tier).unwrap();
        rend.last_empty_at = None;
        rend.subscribers.insert(
            session_id.clone(),
            SubscriberSender {
                sub_id,
                tx,
                dropped_frames: dropped_frames.clone(),
                needs_idr: Arc::new(AtomicBool::new(true)),
            },
        );

        Ok(SubscriptionHandle {
            session_id,
            sub_id,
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
        if !Self::is_session_subscribed_locked(&g, &session_id)
            && Self::count_distinct_viewers_locked(&g) >= MAX_CONCURRENT_VIEWERS
        {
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
                    direct_consumer,
                    subscribers: HashMap::new(),
                    producer: None,
                    last_empty_at: None,
                },
            );
        }

        let (tx, rx) = mpsc::channel(SUBSCRIBER_QUEUE_CAP);
        let dropped_frames = Arc::new(AtomicU64::new(0));
        let sub_id = self.next_sub_id.fetch_add(1, Ordering::Relaxed);
        let rend = entry.renditions.get_mut(&tier).unwrap();
        rend.last_empty_at = None;
        rend.subscribers.insert(
            session_id.clone(),
            SubscriberSender {
                sub_id,
                tx,
                dropped_frames: dropped_frames.clone(),
                needs_idr: Arc::new(AtomicBool::new(true)),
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
                sub_id,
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

    /// Node B3：统计全局所有显示器与码流档位的活跃 Viewer 去重订阅总数（用于 `<= 1` 单端 LTR vs `> 1` 回退 IDR 判定）。
    pub fn total_subscriber_count(&self) -> usize {
        let g = self.displays.lock().unwrap_or_else(|e| e.into_inner());
        Self::count_distinct_viewers_locked(&g)
    }

    pub fn has_subscribers(&self, display_index: u32, tier: RenditionTier) -> bool {
        self.subscriber_count(display_index, tier) > 0
    }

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
            if rend.codec != codec {
                rend.codec = codec;
                for sub in rend.subscribers.values() {
                    sub.needs_idr.store(true, Ordering::Release);
                }
                if let Some(prod) = rend.producer.as_ref() {
                    prod.codec_epoch.fetch_add(1, Ordering::AcqRel);
                    prod.force_idr.store(true, Ordering::Release);
                }
            }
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
        let (senders, producer_idr): (Vec<SubscriberSender>, Option<Arc<AtomicBool>>) = {
            let g = self.displays.lock().unwrap_or_else(|e| e.into_inner());
            let Some(rend) = g.get(&display_index).and_then(|d| d.renditions.get(&tier)) else {
                return (0, 0);
            };
            // Never let another display, rendition or IDR steer this producer's content probe.
            if let Some(producer) = &rend.producer {
                if frame.keyframe {
                    producer.delta_frame_bytes.store(0, Ordering::Release);
                    producer.last_idr_bytes.store(frame.data.len(), Ordering::Release);
                } else {
                    producer.delta_frame_bytes.store(frame.data.len(), Ordering::Release);
                }
            }
            (
                rend.subscribers.values().cloned().collect(),
                rend.producer.as_ref().map(|p| p.force_idr.clone()),
            )
        };
        let mut delivered = 0usize;
        let mut dropped = 0usize;
        let mut any_needs_idr = false;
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
                    any_needs_idr = true;
                    dropped += 1;
                }
                Err(mpsc::error::TrySendError::Closed(_)) => {}
            }
        }
        // CRITICAL: Wake producer to emit a recovery IDR immediately whenever a subscriber's
        // bounded queue overflows — prevents the 850ms-1200ms 0-FPS blackout deadlock under
        // high-motion video/gaming bursts where NVENC uses NV_ENC_INFINITE_GOPLENGTH!
        if any_needs_idr {
            if let Some(idr) = producer_idr {
                idr.store(true, Ordering::Release);
            }
        }
        (delivered, dropped)
    }

    pub fn unsubscribe_if_matches(
        &self,
        display_index: u32,
        tier: RenditionTier,
        session_id: &str,
        sub_id: u64,
    ) {
        let mut g = self.displays.lock().unwrap_or_else(|e| e.into_inner());
        let now = Instant::now();
        if let Some(entry) = g.get_mut(&display_index) {
            if let Some(rend) = entry.renditions.get_mut(&tier) {
                let matches = rend
                    .subscribers
                    .get(session_id)
                    .is_some_and(|s| s.sub_id == sub_id);
                if matches {
                    rend.subscribers.remove(session_id);
                    if rend.subscribers.is_empty() {
                        rend.last_empty_at = Some(now);
                    }
                }
            }
            let any_subs = entry.renditions.values().any(|r| !r.subscribers.is_empty());
            if !any_subs {
                entry.last_empty_at = Some(now);
            }
        }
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
    #[cfg(test)]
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
    fn thermal_limits_release_in_steps_and_low_stream_honors_peer() {
        let ctrl = VideoProducerControl::new(120, 12000, 1920, 1080, true, true, VideoCodec::H264);
        let t = Instant::now();
        let sample = |sec, cap| ctrl.update_thermal_cap(cap, t + Duration::from_secs(sec));
        sample(0, 45);
        sample(1, 0);
        sample(10, 0);
        assert_eq!(ctrl.low_rendition_fps(), 45);
        for i in 11..=15 { sample(i, 0); }
        assert_eq!(ctrl.thermal_fps_cap.load(Ordering::Acquire), 60);
        for i in 16..=21 { sample(i, 0); }
        assert_eq!(ctrl.thermal_fps_cap.load(Ordering::Acquire), 0);
        assert_eq!(ctrl.low_rendition_fps(), 60);
        ctrl.peer_max_fps.store(30, Ordering::Release);
        assert_eq!(ctrl.low_rendition_fps(), 30);
        ctrl.headroom_fps_cap.store(24, Ordering::Release);
        assert_eq!(ctrl.low_rendition_fps(), 24);
        assert_eq!(ctrl.target_fps.load(Ordering::Relaxed), 120);
    }

    #[test]
    fn slow_viewer_cannot_change_shared_thermal_or_link_state() {
        let ctrl = VideoProducerControl::new(120, 12000, 1920, 1080, true, true, VideoCodec::H264);
        assert!(ctrl.apply_viewer_feedback(true, 2, 0, true));
        assert!(!ctrl.apply_viewer_feedback(false, 2, 3, false));
        assert_eq!(ctrl.thermal_fps_cap.load(Ordering::Acquire), 0);
        assert!(ctrl.link_clean.load(Ordering::Relaxed));
        assert!(ctrl.apply_viewer_feedback(false, 1, 3, false));
        assert_eq!(ctrl.thermal_fps_cap.load(Ordering::Acquire), 45);
        assert!(!ctrl.link_clean.load(Ordering::Relaxed));
        assert!(ctrl.apply_viewer_feedback(true, 2, 2, true));
        assert_eq!(ctrl.thermal_fps_cap.load(Ordering::Acquire), 45);
        assert!(ctrl.link_clean.load(Ordering::Relaxed));
    }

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
                encode_timestamp: 0,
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
    fn total_subscriber_count_tracks_across_tiers_and_ltr_queue_bounded() {
        let reg = Arc::new(CaptureRegistry::new());
        assert_eq!(reg.total_subscriber_count(), 0);
        let (s1, ctrl, _) = reg
            .subscribe_with_producer(
                0,
                RenditionTier::High,
                VideoCodec::H265,
                "v1".into(),
                true,
                || VideoProducerControl::new(60, 12_000, 1920, 1080, true, true, VideoCodec::H265),
            )
            .unwrap();
        assert_eq!(reg.total_subscriber_count(), 1);
        let s2 = reg
            .subscribe(0, RenditionTier::Low, VideoCodec::H264, "v2".into(), false)
            .unwrap();
        assert_eq!(reg.total_subscriber_count(), 2);

        for ts in 1..=25u64 {
            ctrl.push_ltr_invalidate(ts);
        }
        let q = ctrl.pending_ltr_invalidate.lock().unwrap();
        assert_eq!(q.len(), 16);
        assert_eq!(q.front().copied(), Some(10));
        assert_eq!(q.back().copied(), Some(25));
        drop(q);

        drop(s2);
        assert_eq!(reg.total_subscriber_count(), 1);
        drop(s1);
        assert_eq!(reg.total_subscriber_count(), 0);
    }

    #[test]
    fn update_rendition_codec_bumps_epoch_and_gates_subscribers_until_idr() {
        let reg = Arc::new(CaptureRegistry::new());
        let (mut sub, ctrl, _) = reg
            .subscribe_with_producer(
                0,
                RenditionTier::High,
                VideoCodec::H264,
                "v1".into(),
                true,
                || VideoProducerControl::new(60, 12_000, 1920, 1080, true, true, VideoCodec::H264),
            )
            .unwrap();
        // Deliver initial H264 IDR so subscriber clears initial `needs_idr`
        let h264_idr = Arc::new(SharedEncodedFrame {
            frame_id: 1,
            codec: VideoCodec::H264 as u8,
            keyframe: true,
            data: Arc::from(b"h264-idr".as_slice()),
            encoded_at: Instant::now(),
            capture_started: Instant::now(),
            cap_delta_10us: 5,
            enc_delta_10us: 5,
            extra_flags: 0,
            encode_timestamp: 0,
        });
        assert_eq!(reg.fanout_frame(0, RenditionTier::High, h264_idr), (1, 0));
        let _ = sub.rx.try_recv().unwrap();
        ctrl.force_idr.store(false, Ordering::Release);

        // Switch rendition codec H264 -> H265
        reg.update_rendition_codec(0, RenditionTier::High, VideoCodec::H265);
        assert_eq!(ctrl.codec_epoch.load(Ordering::Acquire), 1);
        assert!(ctrl.force_idr.load(Ordering::Acquire));

        // Any trailing P-frame must be dropped by CaptureRegistry until new IDR arrives
        let trailing_p = Arc::new(SharedEncodedFrame {
            frame_id: 2,
            codec: VideoCodec::H264 as u8,
            keyframe: false,
            data: Arc::from(b"h264-p".as_slice()),
            encoded_at: Instant::now(),
            capture_started: Instant::now(),
            cap_delta_10us: 5,
            enc_delta_10us: 5,
            extra_flags: 0,
            encode_timestamp: 0,
        });
        assert_eq!(reg.fanout_frame(0, RenditionTier::High, trailing_p), (0, 0));
        assert!(sub.rx.try_recv().is_err());

        let h265_idr = Arc::new(SharedEncodedFrame {
            frame_id: 3,
            codec: VideoCodec::H265 as u8,
            keyframe: true,
            data: Arc::from(b"h265-idr".as_slice()),
            encoded_at: Instant::now(),
            capture_started: Instant::now(),
            cap_delta_10us: 5,
            enc_delta_10us: 5,
            extra_flags: 0,
            encode_timestamp: 0,
        });
        assert_eq!(reg.fanout_frame(0, RenditionTier::High, h265_idr), (1, 0));
        assert_eq!(sub.rx.try_recv().unwrap().codec, VideoCodec::H265 as u8);
    }

    #[test]
    fn c3_stale_handle_drop_never_erases_newer_sub_after_rapid_tier_switch() {
        let reg = Arc::new(CaptureRegistry::new());
        let make_ctrl = || {
            VideoProducerControl::new(60, 8_000, 1920, 1080, true, true, VideoCodec::H264)
        };
        // Rapid High -> Low -> High switch before old High handle drops
        let (sub_high_old, _c1, _) = reg
            .subscribe_with_producer(0, RenditionTier::High, VideoCodec::H264, "v1".into(), true, make_ctrl)
            .unwrap();
        let (sub_low, _c2, _) = reg
            .subscribe_with_producer(0, RenditionTier::Low, VideoCodec::H264, "v1".into(), false, make_ctrl)
            .unwrap();
        let (mut sub_high_new, _c3, _) = reg
            .subscribe_with_producer(0, RenditionTier::High, VideoCodec::H264, "v1".into(), true, make_ctrl)
            .unwrap();
        assert_ne!(sub_high_old.sub_id, sub_high_new.sub_id);

        // Stale High handle drops after new High subscription already replaced it
        drop(sub_high_old);
        assert_eq!(
            reg.subscriber_count(0, RenditionTier::High),
            1,
            "stale SubscriptionHandle::Drop must NOT erase newer High subscription"
        );
        // Low handle drops cleanly when video_tx_task switches to sub_high_new
        drop(sub_low);
        assert_eq!(reg.subscriber_count(0, RenditionTier::Low), 0);
        assert_eq!(reg.subscriber_count(0, RenditionTier::High), 1);

        let idr = Arc::new(SharedEncodedFrame {
            frame_id: 1,
            codec: VideoCodec::H264 as u8,
            keyframe: true,
            data: Arc::from(b"idr".as_slice()),
            encoded_at: Instant::now(),
            capture_started: Instant::now(),
            cap_delta_10us: 5,
            enc_delta_10us: 5,
            extra_flags: 0,
            encode_timestamp: 0,
        });
        assert_eq!(reg.fanout_frame(0, RenditionTier::High, idr), (1, 0));
        assert!(sub_high_new.rx.try_recv().is_ok());

        drop(sub_high_new);
        assert_eq!(reg.subscriber_count(0, RenditionTier::High), 0);
    }

    #[test]
    fn c3_switch_tier_succeeds_at_max_concurrent_viewers_while_fifth_viewer_rejected() {
        let reg = Arc::new(CaptureRegistry::new());
        let make_ctrl = || {
            VideoProducerControl::new(60, 8_000, 1920, 1080, true, true, VideoCodec::H264)
        };
        let (v1_high, _, _) = reg
            .subscribe_with_producer(0, RenditionTier::High, VideoCodec::H264, "v1".into(), true, make_ctrl)
            .unwrap();
        let (v2_low, _, _) = reg
            .subscribe_with_producer(0, RenditionTier::Low, VideoCodec::H264, "v2".into(), false, make_ctrl)
            .unwrap();
        let (_v3_low, _, _) = reg
            .subscribe_with_producer(0, RenditionTier::Low, VideoCodec::H264, "v3".into(), false, make_ctrl)
            .unwrap();
        let (_v4_low, _, _) = reg
            .subscribe_with_producer(0, RenditionTier::Low, VideoCodec::H264, "v4".into(), false, make_ctrl)
            .unwrap();
        assert_eq!(reg.total_subscriber_count(), MAX_CONCURRENT_VIEWERS);

        // Fifth distinct viewer must still be rejected
        assert!(reg
            .subscribe_with_producer(0, RenditionTier::Low, VideoCodec::H264, "v5".into(), false, make_ctrl)
            .is_err());

        // Existing viewer v2 promoting Low -> High BEFORE dropping v2_low must succeed!
        let (v2_high, _, _) = reg
            .subscribe_with_producer(0, RenditionTier::High, VideoCodec::H264, "v2".into(), true, make_ctrl)
            .expect("existing viewer tier promotion must not deadlock at MAX_CONCURRENT_VIEWERS=4");
        // Existing viewer v1 demoting High -> Low BEFORE dropping v1_high must also succeed!
        let (_v1_low, _, _) = reg
            .subscribe_with_producer(0, RenditionTier::Low, VideoCodec::H264, "v1".into(), false, make_ctrl)
            .expect("existing viewer tier demotion must not deadlock at MAX_CONCURRENT_VIEWERS=4");

        // Fifth distinct viewer is STILL rejected while atomic switches overlap
        assert!(reg
            .subscribe_with_producer(0, RenditionTier::Low, VideoCodec::H264, "v5".into(), false, make_ctrl)
            .is_err());

        drop(v2_low);
        drop(v1_high);
        assert_eq!(reg.total_subscriber_count(), MAX_CONCURRENT_VIEWERS);
        assert_eq!(reg.subscriber_count(0, RenditionTier::High), 1);
        assert_eq!(reg.subscriber_count(0, RenditionTier::Low), 3);
        drop(v2_high);
    }
}
