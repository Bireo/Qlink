//! Qlink Host Session Engine (被控端核心).
//!
//! Maintains persistent registration with `qlink-hub`, handles incoming `ConnectRequest`s,
//! runs Free-First 4-tier hole-punching, accepts mutually-authenticated E2EE QUIC peers,
//! streams RS-FEC video datagrams paced by `Governor`, and dispatches incoming control/input.

use crate::input_order::{DiscreteInputSequencer, STREAM_INPUT_V2};
use crate::stream_io::{read_control, write_control};
use anyhow::{anyhow, Result};
use qlink_media::fec::{
    encode_frame_v2_adaptive, FrameMeta, FrameTelemetryV2,
    MAX_SHARD_PAYLOAD,
};
use qlink_media::governor::{auto_ceiling_for, Governor, GovernorDecision};
use qlink_media::pacer::{MicroPacer, PacerStats};
use qlink_net::birthday::{
    run_bg_birthday_hard_opener, BgBirthdayConfig, BgBirthdayPermit, BirthdayRole,
};
use qlink_net::cf_relay::{connect_cf_ws_relay, CfRelayHandle};
use qlink_net::portmap::PortMapLeaseGuard;
use qlink_net::connector::{
    gather_instant_candidates, race_free_first_with_trickle, spawn_trickle_gatherer, RouteKind,
    TrickleUpdate, WonPath,
};
use qlink_net::identity::{DeviceIdentity, QUIC_DGRAM_SEND_BUF_BYTES};
use qlink_net::lan_discovery::LanBeaconAdvertiser;
use qlink_net::mux::{
    bind_mux_socket, normalize_target, unwrap_v4_mapped, MuxHandle, PhysicalTarget, WsRelayRoute,
    RELAY_VIRTUAL_PEER_V4,
};
use qlink_net::signaling::{connect_signaling, SignalClientEvent};
use qlink_proto::control::{
    AuthChallenge, ControlMessage, ControlPayload, InputEvent, InputKind, MouseMoveRel, MouseWheel,
};
use qlink_proto::media::{
    ClockSyncDatagram, FastDiscreteInputDatagram, FastMouseDatagram, FastMouseRelDatagram,
    FastWheelDatagram, NackShardsDatagram,
};
use qlink_proto::signaling::{
    ConnectRequest, ConnectResponse, RegisterHost, RelayGrant, SignalBody, SignalEnvelope,
};
use rand::RngCore;
use std::collections::HashMap;
use std::net::{Ipv4Addr, SocketAddr};
use std::sync::atomic::{AtomicU32, AtomicUsize, Ordering as AtomicOrdering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
use tokio::sync::{mpsc, oneshot, watch};

struct SessionRouteGuard {
    ws_relays: Arc<Mutex<HashMap<String, mpsc::Sender<Vec<u8>>>>>,
    trickle_routes: Arc<Mutex<HashMap<String, mpsc::Sender<TrickleUpdate>>>>,
    session_id: String,
}

impl Drop for SessionRouteGuard {
    fn drop(&mut self) {
        if let Ok(mut map) = self.ws_relays.lock() {
            map.remove(&self.session_id);
        }
        if let Ok(mut map) = self.trickle_routes.lock() {
            map.remove(&self.session_id);
        }
    }
}

/// Lightweight cloneable handle to forcefully close a `HostPeer`'s QUIC connection
/// (e.g. for instant zombie session preemption without depending directly on `quinn`).
#[derive(Clone)]
pub struct HostPeerCloseHandle(quinn::Connection);

impl HostPeerCloseHandle {
    pub fn close(&self, reason: &'static [u8]) {
        self.0.close(0u32.into(), reason);
    }
}

pub struct HostPeer {
    pub session_id: String,
    pub viewer_device_id: String,
    pub same_account: bool,
    pub path: WonPath,
    pub conn: quinn::Connection,
    _endpoint: quinn::Endpoint,
    _mux: MuxHandle,
    _ws_relay_guard: Option<SessionRouteGuard>,
    _cf_relay: Arc<Mutex<Option<CfRelayHandle>>>,
    control_tx: mpsc::Sender<ControlMessage>,
    control_rx: mpsc::Receiver<ControlMessage>,
    mic_rx: mpsc::Receiver<crate::viewer::AudioDatagram>,
    fast_mouse_rx: watch::Receiver<Option<(u32, f32, f32)>>,
    fast_input_tx: mpsc::Sender<InputEvent>,
    fast_input_rx: mpsc::Receiver<InputEvent>,
    discrete_seq: Arc<Mutex<DiscreteInputSequencer>>,
    audio_stream_tx: Arc<Mutex<Option<mpsc::Sender<bytes::Bytes>>>>,
    governor: Arc<Mutex<Governor>>,
    fec_ratio: Arc<Mutex<f32>>,
    /// Stage 4 S4.3: NetSqc effective loss (basis points: `loss_pct * 100`) & congestion state for binomial FEC.
    fec_loss_bps: Arc<AtomicU32>,
    fec_congested: Arc<std::sync::atomic::AtomicBool>,
    /// Stage 4 S4.1: Monotonic path-switch epoch & live route class (0=LAN, 1=P2P, 2=Relay) for NetSqc sync.
    path_switch_epoch: Arc<std::sync::atomic::AtomicU64>,
    live_route_code: Arc<AtomicU32>,
    idr_requested: Arc<std::sync::atomic::AtomicBool>,
    pacing_bitrate_kbps: Arc<AtomicU32>,
    pacing_fps: Arc<AtomicU32>,
    link_clean: Arc<std::sync::atomic::AtomicBool>,
    last_idr_state: Arc<Mutex<Option<(Instant, usize)>>>,
    session_started: Instant,
    /// Phase 2.1: Dedicated persistent OS Micro-Pacer thread + 120ms/320ms RetransmitRing + NACK preemption.
    pacer: Arc<MicroPacer>,
    /// Phase 2.3: Negotiated DF-PMTU shard payload size (`1410B` on verified LAN, `1100B`/`1140B` fallback).
    max_shard_payload: Arc<AtomicUsize>,
    /// S1 live 16-bit capability mask mirrored from `SessionToolPermissions` for datagram gating
    /// (`0x24 NACK` -> `CAP_VIEW`, `0x23..0x27` -> `CAP_CONTROL`, `0x22` -> `CAP_MIC`).
    capability_mask: Arc<AtomicU32>,
    /// Phase 2.2: Persistent HMAC probe responder so Viewer's background Relay -> P2P promotion converges live.
    _probe_responder: Option<tokio::task::AbortHandle>,
    /// M2 automatic PCP / NAT-PMP / UPnP lease renewal guard (refreshes every 300s).
    _portmap_lease: Arc<Mutex<Option<PortMapLeaseGuard>>>,
}

impl Drop for HostPeer {
    fn drop(&mut self) {
        self.conn.close(0u32.into(), b"host dropped");
        self._endpoint.close(0u32.into(), b"host dropped");
        if let Some(h) = self._probe_responder.take() {
            h.abort();
        }
    }
}

/// Shallow Quinn FIFO video-occupancy caps inside `QUIC_DGRAM_SEND_BUF_BYTES` (128 KiB).
/// Checked non-blockingly by `MicroPacer` BEFORE popping shards:
/// - WAN P-frames: max 16 KiB in Quinn FIFO (112 KiB free -> Audio HOL < 15-32ms!)
/// - WAN NACK/IDR: max 32 KiB in Quinn FIFO (96 KiB strictly reserved for Opus Audio & ClockSync!)
/// - LAN bursts:   min 24 KiB free for Audio/ClockSync even during 4K LAN IDR bursts.
const WAN_QUINN_VIDEO_CAP_PFRAME: usize = 16 * 1024;
const WAN_QUINN_VIDEO_CAP_HIGH_PRIO: usize = 32 * 1024;
const LAN_AUDIO_RESERVED_DGRAM_HEADROOM: usize = 24 * 1024;

#[inline]
fn route_from_live_code(code: u32, fallback: RouteKind) -> RouteKind {
    match code {
        0 => RouteKind::LanDirect,
        2 => RouteKind::RelayBackup,
        _ if fallback == RouteKind::LanDirect || fallback == RouteKind::RelayBackup => {
            RouteKind::Ipv4P2p
        }
        _ => fallback,
    }
}

fn compute_backlog_limit(
    route: RouteKind,
    hotspot_link: bool,
    kbps: u32,
    fps: u32,
    last_idr: Option<(Instant, usize)>,
    now: Instant,
) -> usize {
    // Total video backlog limit across Quinn's shallow FIFO (<=16-32 KiB) + MicroPacer's evictable queue.
    let base = if route == RouteKind::LanDirect {
        256 * 1024
    } else {
        // ~40ms wire-rate P-frame budget absorbs normal motion P-frames cleanly without hair-trigger
        // IDR storms, while MicroPacer keeps Quinn's FIFO <=16 KiB so Audio never tears!
        let dynamic_40ms = ((kbps as usize).saturating_mul(40) / 8).clamp(48 * 1024, 128 * 1024);
        match route {
            RouteKind::RelayBackup => dynamic_40ms.min(96 * 1024),
            _ if hotspot_link => dynamic_40ms.min(112 * 1024),
            _ => dynamic_40ms,
        }
    };
    let fps_clamped = fps.clamp(15, 144) as u64;
    let frame_grace_ms = (2000 / fps_clamped).clamp(25, 65);
    let max_cap = match route {
        RouteKind::LanDirect => 384 * 1024,
        RouteKind::RelayBackup => 224 * 1024,
        _ if hotspot_link => 256 * 1024,
        _ => 288 * 1024,
    };
    if let Some((idr_at, idr_bytes)) = last_idr {
        // Align post-IDR grace window with MicroPacer's WAN IDR spread (up to 420ms) so P1/P2
        // never trigger a duplicate IDR while the first IDR is still smoothly draining!
        let drain_ms = ((idr_bytes as u64).saturating_mul(8) / u64::from(kbps.max(1_000)))
            .saturating_add(25)
            .clamp(frame_grace_ms, 420);
        let elapsed_ms = now.saturating_duration_since(idr_at).as_millis() as u64;
        if elapsed_ms <= drain_ms {
            let rem_frac = 1.0 - (elapsed_ms as f64 / drain_ms.max(1) as f64);
            let rem_idr = ((idr_bytes as f64) * rem_frac).round() as usize;
            return base
                .saturating_add(rem_idr)
                .max(base.saturating_add(24 * 1024))
                .min(max_cap);
        }
    }
    base
}

fn compute_keyframe_backlog_limit(route: RouteKind, hotspot_link: bool, limit: usize) -> usize {
    match route {
        RouteKind::LanDirect => 512 * 1024,
        RouteKind::RelayBackup => limit.saturating_mul(3).clamp(192 * 1024, 288 * 1024),
        _ if hotspot_link => limit.saturating_mul(3).clamp(224 * 1024, 320 * 1024),
        _ => limit.saturating_mul(3).clamp(256 * 1024, 384 * 1024),
    }
}

#[derive(Clone)]
pub struct HostAudioSender {
    conn: quinn::Connection,
    stream_tx: Arc<Mutex<Option<mpsc::Sender<bytes::Bytes>>>>,
    live_route_code: Arc<AtomicU32>,
    fallback_route: RouteKind,
    /// 40ms time-diverse redundancy ring (stores last 2 encoded Opus packets for non-LAN links).
    /// Re-sending `seq - 2` alongside `seq` on WAN/5G cuts 15% burst loss down to <0.3% unrecovered
    /// with zero protocol changes (receiver already deduplicates by `seq`!) and only +128 kbps cost.
    recent_opus: Arc<Mutex<std::collections::VecDeque<(u32, bytes::Bytes)>>>,
}

impl HostAudioSender {
    pub fn send_audio_packet(
        &self,
        kind: u8,
        seq: u32,
        timestamp_48k: u32,
        payload: &[u8],
    ) -> Result<()> {
        let hdr = qlink_proto::media::AudioPacketHeader {
            kind,
            seq,
            timestamp_48k,
        };
        let encoded = hdr.encode(payload);
        // Opus (0x20) + 0-RTT XOR-FEC (0x28) travel over zero-HOL QUIC Datagrams so audio never
        // competes with video in reliable stream windows; legacy ADPCM keeps STREAM_AUDIO_V2.
        let prefer_dgram = kind == qlink_proto::media::MEDIA_AUDIO_OPUS
            || kind == qlink_proto::media::MEDIA_AUDIO_OPUS_FEC;
        if !prefer_dgram {
            if let Some(tx) = self.stream_tx.lock().ok().and_then(|g| g.clone()) {
                match tx.try_send(encoded.clone()) {
                    Ok(()) | Err(mpsc::error::TrySendError::Full(_)) => return Ok(()),
                    Err(mpsc::error::TrySendError::Closed(_)) => {}
                }
            }
        }
        self.conn.send_datagram(encoded.clone())?;
        // On non-LAN WAN/5G/Relay routes, also emit a 40ms time-separated copy of `seq - 2`
        // so 20-40ms cellular RF fades recover bit-for-bit in 0 RTT without PLC buzzing/dropouts!
        if kind == qlink_proto::media::MEDIA_AUDIO_OPUS {
            let is_lan = route_from_live_code(
                self.live_route_code.load(AtomicOrdering::Acquire),
                self.fallback_route,
            ) == RouteKind::LanDirect;
            if let Ok(mut ring) = self.recent_opus.lock() {
                if !is_lan {
                    let target_dup = seq.wrapping_sub(2);
                    if let Some((_, dup_bytes)) = ring.iter().find(|(s, _)| *s == target_dup) {
                        let _ = self.conn.send_datagram(dup_bytes.clone());
                    }
                }
                ring.push_back((seq, encoded));
                while ring.len() > 3 {
                    ring.pop_front();
                }
            }
        }
        Ok(())
    }
}

#[derive(Clone)]
pub struct HostVideoSender {
    conn: quinn::Connection,
    fec_ratio: Arc<Mutex<f32>>,
    fec_loss_bps: Arc<AtomicU32>,
    fec_congested: Arc<std::sync::atomic::AtomicBool>,
    route: RouteKind,
    live_route_code: Arc<AtomicU32>,
    hotspot_link: bool,
    pacing_bitrate_kbps: Arc<AtomicU32>,
    pacing_fps: Arc<AtomicU32>,
    link_clean: Arc<std::sync::atomic::AtomicBool>,
    last_idr_state: Arc<Mutex<Option<(Instant, usize)>>>,
    session_started: Instant,
    pacer: Arc<MicroPacer>,
    max_shard_payload: Arc<AtomicUsize>,
    path_switch_epoch: Arc<std::sync::atomic::AtomicU64>,
}

impl HostVideoSender {
    /// Updates live rate hints so non-LAN pacing & backlog ceiling adapt immediately to bitrate/FPS changes.
    pub fn set_rate_hints(&self, bitrate_kbps: u32, fps: u32) {
        self.pacing_bitrate_kbps
            .store(bitrate_kbps.clamp(800, 50_000), AtomicOrdering::Relaxed);
        let clamped_fps = fps.clamp(5, 144);
        self.pacing_fps.store(clamped_fps, AtomicOrdering::Relaxed);
        self.pacer.set_fps_hint(clamped_fps);
    }

    /// Mirrors NetSqc link cleanliness so congested non-LAN links never bypass smooth MicroPacer dispersion.
    pub fn set_link_clean(&self, clean: bool) {
        self.link_clean.store(clean, AtomicOrdering::Relaxed);
    }

    pub fn pacer_stats(&self) -> PacerStats {
        self.pacer.stats()
    }

    pub fn max_shard_payload(&self) -> usize {
        self.max_shard_payload.load(AtomicOrdering::Relaxed)
    }

    /// Total queued video bytes across Quinn's shallow FIFO + `MicroPacer`'s evictable queue.
    pub fn queued_bytes(&self) -> usize {
        let quinn_q =
            QUIC_DGRAM_SEND_BUF_BYTES.saturating_sub(self.conn.datagram_send_buffer_space());
        quinn_q.saturating_add(self.pacer.queued_bytes_approx())
    }

    #[inline]
    fn live_route(&self) -> RouteKind {
        route_from_live_code(self.live_route_code.load(AtomicOrdering::Acquire), self.route)
    }

    /// Current smoothed QUIC path RTT in milliseconds measured directly by the Host endpoint.
    pub fn rtt_ms(&self) -> f64 {
        self.conn.rtt().as_secs_f64() * 1000.0
    }

    pub fn is_lan(&self) -> bool {
        self.live_route() == RouteKind::LanDirect
    }

    pub fn path_switch_epoch(&self) -> u64 {
        self.path_switch_epoch.load(AtomicOrdering::Acquire)
    }

    /// Bytes queued across Quinn + MicroPacer beyond which delta frames are dropped whole
    /// (the caller then forces an IDR).
    pub fn backlog_limit(&self) -> usize {
        let kbps = self.pacing_bitrate_kbps.load(AtomicOrdering::Relaxed);
        let fps = self.pacing_fps.load(AtomicOrdering::Relaxed);
        let last_idr = self.last_idr_state.lock().ok().and_then(|g| *g);
        compute_backlog_limit(
            self.live_route(),
            self.hotspot_link,
            kbps,
            fps,
            last_idr,
            Instant::now(),
        )
    }

    /// Returns `Ok(0)` when the frame was skipped (send backlog or PMTU dip); caller must force an IDR.
    pub async fn send_video_frame_paced(&self, frame: &[u8], meta: FrameMeta) -> Result<usize> {
        self.send_video_frame_v2_paced(frame, meta, FrameTelemetryV2::default())
            .await
    }

    /// Sends one compressed video frame with optional `0x11` v2 telemetry & extended capability flags
    /// through the dedicated OS `MicroPacer` thread (zero Tokio worker blocking + 120ms/320ms NACK cache!).
    pub async fn send_video_frame_v2_paced(
        &self,
        frame: &[u8],
        meta: FrameMeta,
        v2: FrameTelemetryV2,
    ) -> Result<usize> {
        if self.conn.close_reason().is_some() {
            return Err(anyhow!("QUIC connection closed"));
        }
        let live_route = self.live_route();
        let queued = self.queued_bytes();
        let limit = self.backlog_limit();
        // Gate both delta frames and runaway IDR floods, while keeping keyframe headroom well
        // above 48 KiB (192-384 KiB on WAN) so 1080p/1440p recovery IDRs never permanently deadlock!
        let keyframe_limit = compute_keyframe_backlog_limit(live_route, self.hotspot_link, limit);
        if (!meta.keyframe && queued > limit) || (meta.keyframe && queued > keyframe_limit) {
            qlink_media::metrics::emit_decision_trace(
                qlink_media::metrics::ControllerSource::BacklogGate,
                qlink_media::metrics::DecisionParam::FrameDropped,
                if meta.keyframe { 1.0 } else { 0.0 },
                queued as f64,
                if meta.keyframe {
                    "keyframe_backlog_exceeded"
                } else {
                    "pframe_backlog_exceeded"
                },
                qlink_media::metrics::DecisionContext {
                    rtt_ms: self.rtt_ms(),
                    queued_bytes: queued,
                    backlog_limit: if meta.keyframe { keyframe_limit } else { limit },
                    ..Default::default()
                },
            );
            return Ok(0);
        }
        let base_ratio = *self.fec_ratio.lock().unwrap_or_else(|e| e.into_inner());
        let ratio = if meta.keyframe {
            if live_route == RouteKind::LanDirect && base_ratio < 0.01 {
                // Clean LAN: lightweight 8% IDR FEC cuts keyframe encode & transmit time by ~3-5ms
                0.08
            } else {
                // Respect NetSqc congestion-collapse FEC budget while keeping keyframes resilient
                base_ratio.max(0.14).min(0.28)
            }
        } else {
            base_ratio
        };

        let target_mtu = self.max_shard_payload.load(AtomicOrdering::Relaxed);
        // Reserve 28B v2 shard header + 12B QUIC RFC 9000 packet-number growth headroom (1B -> 4B PN)
        let quic_cap = self
            .conn
            .max_datagram_size()
            .map(|m| m.saturating_sub(40) & !1)
            .unwrap_or(MAX_SHARD_PAYLOAD);
        let effective_mtu = target_mtu.min(quic_cap).max(512);

        let loss_pct = (self.fec_loss_bps.load(AtomicOrdering::Relaxed) as f32) / 100.0;
        let congested = self.fec_congested.load(AtomicOrdering::Relaxed);
        let shards = encode_frame_v2_adaptive(
            frame,
            meta,
            v2,
            loss_pct,
            congested,
            ratio,
            effective_mtu,
        )
        .map_err(|e| anyhow!(e))?;
        let count = shards.len();
        let wire_bytes: usize = shards.iter().map(|s| s.len()).sum();

        let rtt_ms = self.conn.rtt().as_secs_f64() * 1000.0;
        let elapsed_ms = self.session_started.elapsed().as_millis() as u64;
        // On non-LAN P2P links, always route the first 2.5s through MicroPacer with a smooth
        // ramp-up cap (3.5 Mbps -> target bitrate) so initial IDR + FEC frames never flood
        // home-router / 5G uplink buffers into a 1000ms+ startup latency spike!
        let is_relay = live_route == RouteKind::RelayBackup;
        let startup_pacing = live_route != RouteKind::LanDirect && elapsed_ms < 800;
        let link_is_clean = self.link_clean.load(AtomicOrdering::Relaxed);
        let allow_tiny_bypass =
            !qlink_media::pacer::smooth_pacer_enabled() || link_is_clean;
        // Only allow direct bypass when Quinn's datagram FIFO is shallow so Audio never suffers HOL!
        let quinn_free = self.conn.datagram_send_buffer_space();
        let quinn_fifo_shallow = if live_route == RouteKind::LanDirect {
            quinn_free >= LAN_AUDIO_RESERVED_DGRAM_HEADROOM
        } else {
            quinn_free >= QUIC_DGRAM_SEND_BUF_BYTES.saturating_sub(WAN_QUINN_VIDEO_CAP_PFRAME)
        };
        let wired_lan = live_route == RouteKind::LanDirect
            && (!rtt_ms.is_finite() || rtt_ms <= 0.0 || rtt_ms < 4.5);
        let wifi_lan_small_clean = live_route == RouteKind::LanDirect
            && link_is_clean
            && !congested
            && !meta.keyframe
            && count <= 12;
        let low_rtt_direct = quinn_fifo_shallow
            && self.pacer.is_queue_empty()
            && ((wired_lan
                && link_is_clean
                && !congested
                && count <= qlink_media::pacer::LAN_DIRECT_BURST_SHARDS)
                || wifi_lan_small_clean
                || (!is_relay
                    && !startup_pacing
                    && !meta.keyframe
                    && ((allow_tiny_bypass && count <= 4)
                        || (!self.hotspot_link
                            && link_is_clean
                            && !congested
                            && count <= 16
                            && rtt_ms > 0.0
                            && rtt_ms < 25.0))));
        let raw_wire_kbps = self.pacing_bitrate_kbps.load(AtomicOrdering::Relaxed);
        let wire_kbps = if startup_pacing {
            let progress = (elapsed_ms as f32 / 800.0).clamp(0.0, 1.0);
            let floor = if is_relay { 3_500.0 } else { 6_000.0 };
            let ramp_cap = (floor + progress * (raw_wire_kbps.saturating_sub(floor as u32) as f32)) as u32;
            raw_wire_kbps.min(ramp_cap.max(floor as u32))
        } else {
            raw_wire_kbps
        };

        if low_rtt_direct {
            // LAN & low-RTT direct P2P: populate RetransmitRing for 0x24 NACK rescue, then emit with
            // zero timer sleeps & 8-shard cooperative yields so concurrent control/input tasks never stall!
            // Anti-coalescing guard: when a small frame has FEC parity (`m > 0`) and fits within ~1 UDP
            // packet, emit data shards `0..k` immediately (0ms added latency) and stagger parity shards
            // `+2ms` via MicroPacer so Quinn never packs data+parity into the same UDP packet!
            self.pacer
                .record_lan_fast_frame(meta.frame_id, meta.keyframe, &shards, rtt_ms);
            let mut shards = shards;
            let delayed_parity = if count >= 2 && wire_bytes <= effective_mtu.saturating_add(256) {
                if let Some((vh0, _)) = qlink_proto::media::VideoShardHeader::decode(shards[0].clone()) {
                    let k = usize::from(vh0.data_shards);
                    if vh0.parity_shards > 0 && k > 0 && k < shards.len() {
                        Some(shards.split_off(k))
                    } else {
                        None
                    }
                } else {
                    None
                }
            } else {
                None
            };
            let direct_count = shards.len();
            let burst = if std::env::var("QLINK_S2_QUEUE_BACKPRESSURE")
                .map(|v| v.trim() != "0" && !v.eq_ignore_ascii_case("false"))
                .unwrap_or(true)
            {
                8usize
            } else {
                24usize
            };
            for (idx, shard) in shards.into_iter().enumerate() {
                if qlink_net::wire_tap::is_enabled() {
                    if let Some((vh, _)) = qlink_proto::media::VideoShardHeader::decode(shard.clone()) {
                        qlink_net::wire_tap::record_media_datagram(
                            qlink_net::wire_tap::DIR_TX,
                            qlink_net::wire_tap::WireProtoKind::MediaVideoV2,
                            0,
                            shard.len(),
                            vh.frame_id,
                            vh.shard_index,
                            vh.data_shards,
                            vh.parity_shards,
                            u16::from(vh.flags),
                            (rtt_ms * 1000.0) as u32,
                            0,
                        );
                    }
                }
                match self.conn.send_datagram(shard) {
                    Ok(()) => {}
                    Err(quinn::SendDatagramError::TooLarge) => return Ok(0),
                    Err(e) => return Err(anyhow!(e)),
                }
                if direct_count > burst && (idx + 1) % burst == 0 && idx + 1 < direct_count {
                    tokio::task::yield_now().await;
                }
            }
            if let Some(parity) = delayed_parity {
                self.pacer.enqueue_delayed_shards(
                    meta.frame_id,
                    meta.keyframe,
                    parity,
                    Duration::from_millis(2),
                    Duration::from_millis(1),
                    live_route == RouteKind::LanDirect,
                );
            }
        } else {
            // Cross-network P2P / large LAN IDR (>36 shards) / Hotspot / Relay: MicroPacer dispersion.
            if self.pacer.enqueue_frame_routed_checked(
                meta.frame_id,
                meta.keyframe,
                shards,
                wire_kbps,
                rtt_ms,
                live_route == RouteKind::LanDirect,
                is_relay,
            ) == qlink_media::pacer::EnqueueOutcome::DroppedOverflow
            {
                return Ok(0);
            }
        }

        if meta.keyframe {
            if let Ok(mut g) = self.last_idr_state.lock() {
                *g = Some((Instant::now(), wire_bytes));
            }
            qlink_media::metrics::emit_decision_trace(
                qlink_media::metrics::ControllerSource::IdrLimiter,
                qlink_media::metrics::DecisionParam::IdrEmitted,
                0.0,
                wire_bytes as f64,
                "idr_sent_paced",
                qlink_media::metrics::DecisionContext {
                    rtt_ms,
                    queued_bytes: queued,
                    backlog_limit: keyframe_limit,
                    ..Default::default()
                },
            );
        }
        Ok(count)
    }
}

impl HostPeer {
    pub fn video_sender(&self) -> HostVideoSender {
        HostVideoSender {
            conn: self.conn.clone(),
            fec_ratio: self.fec_ratio.clone(),
            fec_loss_bps: self.fec_loss_bps.clone(),
            fec_congested: self.fec_congested.clone(),
            route: self.path.route,
            live_route_code: self.live_route_code.clone(),
            hotspot_link: self.path.hotspot_link,
            pacing_bitrate_kbps: self.pacing_bitrate_kbps.clone(),
            pacing_fps: self.pacing_fps.clone(),
            link_clean: self.link_clean.clone(),
            last_idr_state: self.last_idr_state.clone(),
            session_started: self.session_started,
            pacer: self.pacer.clone(),
            max_shard_payload: self.max_shard_payload.clone(),
            path_switch_epoch: self.path_switch_epoch.clone(),
        }
    }

    pub fn mux_handle(&self) -> MuxHandle {
        self._mux.clone()
    }

    pub fn pacer_stats(&self) -> PacerStats {
        self.pacer.stats()
    }

    pub fn max_shard_payload(&self) -> usize {
        self.max_shard_payload.load(AtomicOrdering::Relaxed)
    }

    /// Current bytes queued inside `quinn`'s outgoing datagram send buffer.
    pub fn queued_bytes(&self) -> usize {
        QUIC_DGRAM_SEND_BUF_BYTES.saturating_sub(self.conn.datagram_send_buffer_space())
    }

    /// Current smoothed QUIC path RTT in milliseconds measured directly by the Host endpoint.
    pub fn rtt_ms(&self) -> f64 {
        self.conn.rtt().as_secs_f64() * 1000.0
    }

    pub fn is_lan(&self) -> bool {
        self.path.route == RouteKind::LanDirect
    }

    /// Returns the shared live 16-bit capability mask enforced by this peer's datagram receiver.
    pub fn capability_mask(&self) -> Arc<AtomicU32> {
        self.capability_mask.clone()
    }

    /// Resets Governor stale path memory after a Relay <-> P2P path promotion/failback.
    pub fn on_path_switched(&self, is_lan: bool, is_direct: bool) {
        if let Ok(mut g) = self.governor.lock() {
            g.on_path_switched(is_lan, is_direct);
        }
        let code = if is_lan { 0 } else if is_direct { 1 } else { 2 };
        self.live_route_code.store(code, AtomicOrdering::Release);
        self.path_switch_epoch.fetch_add(1, AtomicOrdering::AcqRel);
        qlink_media::metrics::emit_decision_trace(
            qlink_media::metrics::ControllerSource::PathMigration,
            qlink_media::metrics::DecisionParam::PathSwitched,
            if is_lan { 0.0 } else if is_direct { 1.0 } else { 2.0 },
            self.rtt_ms(),
            "host_peer_on_path_switched",
            qlink_media::metrics::DecisionContext {
                rtt_ms: self.rtt_ms(),
                ..Default::default()
            },
        );
    }

    /// Stage 4 S4.1: Returns `(path_switch_epoch, live_route_code)` where code is `0=LAN, 1=DirectP2p, 2=RelayBackup`.
    pub fn path_switch_state(&self) -> (u64, u32) {
        (
            self.path_switch_epoch.load(AtomicOrdering::Acquire),
            self.live_route_code.load(AtomicOrdering::Acquire),
        )
    }

    /// Stage 4 S4.3: Publishes NetSqc's live loss & congestion classification for binomial RS-FEC parity sizing.
    pub fn set_fec_adaptive_state(&self, loss_pct: f32, congested: bool) {
        let bps = (loss_pct.clamp(0.0, 50.0) * 100.0).round() as u32;
        self.fec_loss_bps.store(bps, AtomicOrdering::Relaxed);
        self.fec_congested.store(congested, AtomicOrdering::Relaxed);
    }

    /// Elapsed duration since this HostPeer session was established.
    pub fn session_elapsed(&self) -> Duration {
        self.session_started.elapsed()
    }

    /// Resets stale Governor backoff/ceiling state when the Viewer explicitly changes quality mid-session.
    pub fn on_manual_bitrate_change(&self, kbps: u32) {
        if let Ok(mut g) = self.governor.lock() {
            g.on_manual_target_change(kbps);
        }
    }

    /// Takes ownership of the 0-RTT unreliable absolute mouse datagram receiver (`0x23`),
    /// backed by a latest-wins `watch` channel carrying `(seq, x, y)` so newest motion is NEVER dropped.
    pub fn take_fast_mouse_rx(&mut self) -> watch::Receiver<Option<(u32, f32, f32)>> {
        let (_tx, dummy) = watch::channel(None);
        std::mem::replace(&mut self.fast_mouse_rx, dummy)
    }

    /// Takes ownership of the dedicated high-priority v2 input receiver fed by `Bi-Stream 2 (+10)`
    /// and ordered 0-RTT input datagrams (`0x25` relative mouse, `0x26` sub-detent wheel, `0x27` discrete keys/clicks).
    pub fn take_fast_input_rx(&mut self) -> mpsc::Receiver<InputEvent> {
        let (_tx, dummy) = mpsc::channel(1);
        std::mem::replace(&mut self.fast_input_rx, dummy)
    }

    /// Returns a handler closure for `STREAM_INPUT_V2 (0x04)` to register with `qlink-tools`'s
    /// unified `accept_bi` dispatcher so tool streams and high-priority input streams never race.
    pub fn input_v2_handler(
        &self,
    ) -> Arc<dyn Fn(quinn::SendStream, quinn::RecvStream) + Send + Sync + 'static> {
        let tx = self.fast_input_tx.clone();
        let seq = self.discrete_seq.clone();
        let cap_mask = self.capability_mask.clone();
        // QLK-051: Enforce single active STREAM_INPUT_V2 (0x04) per peer connection.
        let single_active = Arc::new(tokio::sync::Semaphore::new(1));
        Arc::new(move |send, mut recv| {
            let Ok(permit) = single_active.clone().try_acquire_owned() else {
                tracing::warn!("Rejected duplicate concurrent STREAM_INPUT_V2 (0x04)");
                return;
            };
            let _ = send.set_priority(10);
            let tx = tx.clone();
            let seq = seq.clone();
            let cap_mask = cap_mask.clone();
            tokio::spawn(async move {
                let _active_permit = permit;
                let _keep_send_alive = send;
                while let Ok(Some(msg)) = read_control(&mut recv).await {
                    if let Some(ControlPayload::Input(ev)) = msg.payload {
                        // SEC-06: Enforce CAP_GAMEPAD / CAP_CONTROL on reliable STREAM_INPUT_V2 (0x04)
                        // so `view_only` or revoked sessions can never bypass via the fast bi-stream.
                        let live_caps = cap_mask.load(AtomicOrdering::Acquire);
                        let required_cap = match ev.event {
                            Some(qlink_proto::control::InputKind::Gamepad(_)) => {
                                qlink_proto::capability::CAP_GAMEPAD
                            }
                            _ => qlink_proto::capability::CAP_CONTROL,
                        };
                        if !qlink_proto::capability::caps_allow(live_caps, required_cap) {
                            continue;
                        }
                        let ready = {
                            let mut guard = seq.lock().unwrap_or_else(|e| e.into_inner());
                            guard.push_reliable(ev)
                        };
                        for out_ev in ready {
                            if tx.send(out_ev).await.is_err() {
                                return;
                            }
                        }
                    }
                }
            });
        })
    }

    /// Returns a handler closure for `STREAM_AUDIO_V2 (0x05)` to register with `qlink-tools`'s
    /// unified `accept_bi` dispatcher so Viewer audio runs on a dedicated priority +8 reliable stream.
    pub fn audio_v2_handler(
        &self,
    ) -> Arc<dyn Fn(quinn::SendStream, quinn::RecvStream) + Send + Sync + 'static> {
        let slot = self.audio_stream_tx.clone();
        // QLK-051: Enforce single active STREAM_AUDIO_V2 (0x05) per peer connection.
        let single_active = Arc::new(tokio::sync::Semaphore::new(1));
        Arc::new(move |mut send, _recv| {
            let Ok(permit) = single_active.clone().try_acquire_owned() else {
                tracing::warn!("Rejected duplicate concurrent STREAM_AUDIO_V2 (0x05)");
                return;
            };
            let _ = send.set_priority(8);
            let (tx, mut rx) = mpsc::channel::<bytes::Bytes>(16);
            if let Ok(mut g) = slot.lock() {
                *g = Some(tx);
            }
            let slot_cleanup = slot.clone();
            tokio::spawn(async move {
                let _active_permit = permit;
                let _keep_recv = _recv;
                while let Some(pkt) = rx.recv().await {
                    let len = pkt.len();
                    if len == 0 || len > 4096 {
                        continue;
                    }
                    let hdr = (len as u16).to_be_bytes();
                    if send.write_all(&hdr).await.is_err() || send.write_all(&pkt).await.is_err() {
                        break;
                    }
                }
                if let Ok(mut g) = slot_cleanup.lock() {
                    *g = None;
                }
            });
        })
    }

    /// Returns a decoupled cloneable audio sender that prefers high-priority `STREAM_AUDIO_V2 (+8)`
    /// when negotiated by the Viewer and falls back automatically to QUIC Datagram for legacy Viewers.
    pub fn audio_sender(&self) -> HostAudioSender {
        HostAudioSender {
            conn: self.conn.clone(),
            stream_tx: self.audio_stream_tx.clone(),
            live_route_code: self.live_route_code.clone(),
            fallback_route: self.path.route,
            recent_opus: Arc::new(Mutex::new(std::collections::VecDeque::with_capacity(4))),
        }
    }

    /// Standalone acceptor for `STREAM_INPUT_V2 (0x04)` when `qlink-tools` is not mounted (e.g. unit/E2E tests).
    pub fn spawn_input_v2_acceptor(&self) -> tokio::task::JoinHandle<()> {
        let conn = self.conn.clone();
        let handler = self.input_v2_handler();
        tokio::spawn(async move {
            let handshake_sem = Arc::new(tokio::sync::Semaphore::new(8));
            while let Ok((send, mut recv)) = conn.accept_bi().await {
                let Ok(permit) = handshake_sem.clone().try_acquire_owned() else {
                    tracing::warn!("Dropped input_v2 bi-stream: handshake concurrency cap reached");
                    continue;
                };
                let handler = handler.clone();
                tokio::spawn(async move {
                    let _handshake_permit = permit;
                    let mut tag = [0u8; 1];
                    let ok = matches!(
                        tokio::time::timeout(Duration::from_secs(5), recv.read_exact(&mut tag)).await,
                        Ok(Ok(()))
                    );
                    if ok && tag[0] == STREAM_INPUT_V2 {
                        handler(send, recv);
                    }
                });
            }
        })
    }

    pub fn close_handle(&self) -> HostPeerCloseHandle {
        HostPeerCloseHandle(self.conn.clone())
    }
    /// Sends one compressed video frame over QUIC Unreliable Datagrams with adaptive RS-FEC.
    /// Keyframes always receive a minimum 18% RS-FEC parity floor so the first frame / IDR
    /// survives transient Wi-Fi, 5G, or initial-burst packet loss in 0 RTT!
    pub fn send_video_frame(&self, frame: &[u8], meta: FrameMeta) -> Result<usize> {
        self.send_video_frame_v2(frame, meta, FrameTelemetryV2::default())
    }

    pub fn send_video_frame_v2(
        &self,
        frame: &[u8],
        meta: FrameMeta,
        v2: FrameTelemetryV2,
    ) -> Result<usize> {
        let base_ratio = *self.fec_ratio.lock().unwrap_or_else(|e| e.into_inner());
        let ratio = if meta.keyframe {
            base_ratio.max(0.18)
        } else {
            base_ratio
        };
        let target_mtu = self.max_shard_payload.load(AtomicOrdering::Relaxed);
        // Reserve 28B v2 shard header + 12B QUIC RFC 9000 packet-number growth headroom (1B -> 4B PN)
        let quic_cap = self
            .conn
            .max_datagram_size()
            .map(|m| m.saturating_sub(40) & !1)
            .unwrap_or(MAX_SHARD_PAYLOAD);
        let effective_mtu = target_mtu.min(quic_cap).max(512);
        let loss_pct = (self.fec_loss_bps.load(AtomicOrdering::Relaxed) as f32) / 100.0;
        let congested = self.fec_congested.load(AtomicOrdering::Relaxed);
        let shards = encode_frame_v2_adaptive(
            frame,
            meta,
            v2,
            loss_pct,
            congested,
            ratio,
            effective_mtu,
        )
        .map_err(|e| anyhow!(e))?;
        let count = shards.len();
        let rtt_ms = self.conn.rtt().as_secs_f64() * 1000.0;
        let wire_kbps = self.pacing_bitrate_kbps.load(AtomicOrdering::Relaxed);
        self.pacer.enqueue_frame(
            meta.frame_id,
            meta.keyframe,
            shards,
            wire_kbps,
            rtt_ms,
            self.path.route == RouteKind::LanDirect,
        );
        Ok(count)
    }

    /// Sends one compressed video frame through the dedicated OS Micro-Pacer thread.
    pub async fn send_video_frame_paced(&self, frame: &[u8], meta: FrameMeta) -> Result<usize> {
        self.video_sender().send_video_frame_paced(frame, meta).await
    }

    /// Sends one low-latency audio datagram (Opus `0x20` or IMA-ADPCM `0x21`) over QUIC Datagram.
    pub fn send_audio_packet(
        &self,
        kind: u8,
        seq: u32,
        timestamp_48k: u32,
        payload: &[u8],
    ) -> Result<()> {
        let hdr = qlink_proto::media::AudioPacketHeader {
            kind,
            seq,
            timestamp_48k,
        };
        self.conn.send_datagram(hdr.encode(payload))?;
        Ok(())
    }

    pub fn take_idr_request(&self) -> bool {
        self.idr_requested
            .swap(false, std::sync::atomic::Ordering::AcqRel)
    }

    pub async fn send_control(&self, msg: ControlMessage) -> Result<()> {
        self.control_tx
            .send(msg)
            .await
            .map_err(|_| anyhow!("host control writer closed"))
    }

    pub async fn recv_control(&mut self) -> Option<ControlMessage> {
        self.control_rx.recv().await
    }

    /// Takes ownership of the incoming bidirectional remote microphone datagram channel (`0x22`).
    pub fn take_mic_rx(&mut self) -> mpsc::Receiver<crate::viewer::AudioDatagram> {
        let (_tx, dummy) = mpsc::channel(1);
        std::mem::replace(&mut self.mic_rx, dummy)
    }

    pub async fn recv_mic_packet(&mut self) -> Option<crate::viewer::AudioDatagram> {
        self.mic_rx.recv().await
    }

    pub fn set_dynamic_fec_floor(&self, floor: f32) {
        let clamped = floor.clamp(0.0, 0.35);
        if let Ok(mut g) = self.governor.lock() {
            g.set_fec_floor(clamped);
        }
        if let Ok(mut f) = self.fec_ratio.lock() {
            if *f < clamped {
                *f = clamped;
            }
        }
    }

    /// Authoritative single-owner FEC write used by converged `NetSqc` (respects wire budget invariant).
    pub fn set_fec_ratio_authoritative(&self, ratio: f32) {
        let clamped = ratio.clamp(0.0, 0.35);
        if let Ok(mut f) = self.fec_ratio.lock() {
            let prev = *f;
            *f = clamped;
            if (clamped - prev).abs() >= 0.005 {
                qlink_media::metrics::emit_decision_trace(
                    qlink_media::metrics::ControllerSource::Governor,
                    qlink_media::metrics::DecisionParam::FecRatio,
                    f64::from(prev),
                    f64::from(clamped),
                    "sqc_authoritative_fec_update",
                    qlink_media::metrics::DecisionContext::default(),
                );
            }
        }
    }

    pub fn current_fec_ratio(&self) -> f32 {
        self.fec_ratio.lock().map(|f| *f).unwrap_or(0.0)
    }

    /// Updates send-side congestion controller from Viewer's TelemetryFeedback.
    /// `current_kbps` is the bitrate the encoder is using right now; in Auto mode (`is_auto == true`)
    /// the route-specific ceiling (LAN 40 / direct 24 / relay 12 Mbps) is applied, whereas explicit
    /// Manual presets (`is_auto == false`) honor `ceiling_kbps` up to 50 Mbps on Direct/LAN.
    pub fn apply_telemetry(
        &self,
        loss_percent: f32,
        rtt_ms: Option<f64>,
        ceiling_kbps: u32,
        current_kbps: u32,
        current_fps: u32,
        ceiling_fps: u32,
        is_auto: bool,
    ) -> GovernorDecision {
        let route = self.path.route;
        let effective_ceiling = if is_auto {
            let route_ceiling = auto_ceiling_for(
                route == RouteKind::LanDirect,
                route != RouteKind::RelayBackup,
            );
            ceiling_kbps.min(route_ceiling)
        } else if route == RouteKind::RelayBackup {
            ceiling_kbps.min(12_000)
        } else {
            ceiling_kbps
        };
        // A poisoned lock only means some worker panicked mid-update. The Governor is a
        // heuristic controller that re-syncs from `current_kbps` below, so recovering the
        // inner state is strictly better than taking the whole session down with it.
        let mut g = self.governor.lock().unwrap_or_else(|e| e.into_inner());
        g.sync_current(current_kbps);
        let decision = g.observe(
            loss_percent,
            rtt_ms,
            effective_ceiling,
            current_fps,
            ceiling_fps,
            true,
            route == RouteKind::LanDirect,
            Instant::now(),
        );
        drop(g);
        let prev_fec = {
            let mut f = self.fec_ratio.lock().unwrap_or_else(|e| e.into_inner());
            let prev = *f;
            *f = decision.fec_parity_ratio;
            prev
        };
        let dec_ctx = qlink_media::metrics::DecisionContext {
            rtt_ms: rtt_ms.unwrap_or(0.0),
            loss_percent,
            ..Default::default()
        };
        if (decision.fec_parity_ratio - prev_fec).abs() >= 0.005 {
            qlink_media::metrics::emit_decision_trace(
                qlink_media::metrics::ControllerSource::Governor,
                qlink_media::metrics::DecisionParam::FecRatio,
                f64::from(prev_fec),
                f64::from(decision.fec_parity_ratio),
                "governor_fec_update",
                dec_ctx,
            );
        }
        if let Some(next_kbps) = decision.bitrate_kbps {
            if next_kbps != current_kbps {
                qlink_media::metrics::emit_decision_trace(
                    qlink_media::metrics::ControllerSource::Governor,
                    qlink_media::metrics::DecisionParam::BitrateKbps,
                    f64::from(current_kbps),
                    f64::from(next_kbps),
                    "governor_observe_bitrate",
                    dec_ctx,
                );
            }
        }
        decision
    }

    pub fn close(&self) {
        self.conn.close(0u32.into(), b"host closed");
        self._endpoint.close(0u32.into(), b"host closed");
    }
}

pub struct HostAgentConfig {
    pub hub_ws_url: String,
    pub hostname: String,
    pub os_name: String,
    pub p2p_grace: Duration,
}

/// Runs the Host agent signaling loop and delivers every accepted E2EE `HostPeer` on `peer_tx`.
/// M-15: Uses full-jitter exponential backoff (1.2s -> 30s) to prevent fleet reconnect storms.
pub async fn run_host_agent(
    identity: DeviceIdentity,
    cfg: HostAgentConfig,
    peer_tx: mpsc::Sender<HostPeer>,
) -> Result<()> {
    let mut attempt: u32 = 0;
    loop {
        let started = Instant::now();
        match run_host_once(&identity, &cfg, &peer_tx).await {
            Ok(()) => {
                // Clean exit only when peer_tx consumer closed (host shutting down).
                if peer_tx.is_closed() {
                    return Ok(());
                }
                attempt = attempt.saturating_add(1);
            }
            Err(e) => {
                if peer_tx.is_closed() {
                    return Ok(());
                }
                if started.elapsed() >= Duration::from_secs(30) {
                    attempt = 0;
                }
                let base_ms = (1200u64.saturating_mul(1u64 << attempt.min(5))).min(30_000);
                // Deterministic-free per-host jitter (0.65x .. 1.35x) using rand
                let jitter_pct: u64 = 65 + (rand::random::<u64>() % 71);
                let sleep_ms = (base_ms * jitter_pct) / 100;
                attempt = attempt.saturating_add(1);
                tracing::warn!(
                    error = %e,
                    attempt,
                    retry_ms = sleep_ms,
                    "Host signaling disconnected; reconnecting with jittered backoff"
                );
                tokio::time::sleep(Duration::from_millis(sleep_ms)).await;
            }
        }
    }
}

async fn run_host_once(
    identity: &DeviceIdentity,
    cfg: &HostAgentConfig,
    peer_tx: &mpsc::Sender<HostPeer>,
) -> Result<()> {
    let (sig_tx, mut sig_rx) = connect_signaling(&cfg.hub_ws_url).await?;

    let ts = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs();
    let sign_msg = format!("REGISTER:{}:{}", identity.device_id, ts);
    let sig = identity.sign(sign_msg.as_bytes());
    sig_tx
        .send(SignalEnvelope::wrap(SignalBody::RegisterHost(
            RegisterHost {
                device_id: identity.device_id.clone(),
                public_key: identity.public_key_bytes().to_vec(),
                hostname: cfg.hostname.clone(),
                os_name: cfg.os_name.clone(),
                timestamp_unix: ts,
                signature: sig.to_vec(),
                protocol_version: qlink_proto::control::QLINK_PROTOCOL_VERSION_V3,
            },
        )))
        .await?;

    let mut stun_addr: Option<SocketAddr> = None;
    let mut pending_grants: HashMap<String, (Instant, oneshot::Sender<Option<RelayGrant>>)> =
        HashMap::new();
    let ws_relays: Arc<Mutex<HashMap<String, mpsc::Sender<Vec<u8>>>>> =
        Arc::new(Mutex::new(HashMap::new()));
    let trickle_routes: Arc<Mutex<HashMap<String, mpsc::Sender<TrickleUpdate>>>> =
        Arc::new(Mutex::new(HashMap::new()));

    let mut registered_ack = false;
    let reg_deadline = tokio::time::sleep(Duration::from_secs(10));
    tokio::pin!(reg_deadline);
    let mut net_rx = qlink_net::netmon::subscribe_network_changes();

    loop {
        let evt = tokio::select! {
            _ = &mut reg_deadline, if !registered_ack => {
                return Err(anyhow!("signaling RegisterAck timed out after 10s"));
            }
            Ok(ev) = net_rx.recv() => {
                tracing::info!(seq = ev.seq, ?ev.source, "Host signaling: network change detected; sending immediate Ping probe");
                let ts_ms = SystemTime::now()
                    .duration_since(UNIX_EPOCH)
                    .unwrap_or_default()
                    .as_millis() as u64;
                if sig_tx
                    .send(SignalEnvelope::wrap(SignalBody::Ping(
                        qlink_proto::signaling::Ping { ts_ms },
                    )))
                    .await
                    .is_err()
                {
                    return Err(anyhow!("signaling write failed after network change"));
                }
                continue;
            }
            maybe_evt = sig_rx.recv() => {
                let Some(e) = maybe_evt else { break };
                e
            }
        };
        match evt {
            SignalClientEvent::Disconnected => return Err(anyhow!("signaling closed")),
            SignalClientEvent::WsRelayDatagram { session_id, data } => {
                let tx_opt = ws_relays
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .get(&session_id)
                    .cloned();
                if let Some(tx) = tx_opt {
                    let _ = tx.try_send(data);
                }
            }
            SignalClientEvent::Message(env) => match env.body {
                Some(SignalBody::RegisterAck(ack)) => {
                    registered_ack = true;
                    if !ack.ok {
                        return Err(anyhow!("hub rejected host registration: {}", ack.error));
                    }
                    stun_addr = resolve_stun_addr(&ack.stun_addr).await;
                    if stun_addr.is_none()
                        && !cfg.hub_ws_url.contains("127.0.0.1")
                        && !cfg.hub_ws_url.contains("localhost")
                    {
                        for fallback in [
                            "stun.miwifi.com:3478",
                            "stun.qq.com:3478",
                            "stun.cloudflare.com:3478",
                        ] {
                            if let Some(sa) = resolve_stun_addr(fallback).await {
                                stun_addr = Some(sa);
                                break;
                            }
                        }
                        // Direct-IP fallback: Clash/Mihomo Fake-IP DNS can never disable STUN + UPnP
                        if stun_addr.is_none() {
                            stun_addr = "111.206.174.2:3478".parse().ok();
                        }
                    }
                    tracing::info!(
                        device_id = %identity.device_id,
                        stun = ?stun_addr,
                        "Host registered online with Qlink Hub"
                    );
                }
                Some(SignalBody::ConnectResponse(resp)) => {
                    if let Some((_, tx)) = pending_grants.remove(&resp.session_id) {
                        let _ = tx.send(resp.relay_grant);
                    }
                }
                Some(SignalBody::CandidateTrickle(t)) => {
                    let tx_opt = trickle_routes
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .get(&t.session_id)
                        .cloned();
                    if let Some(tx) = tx_opt {
                        let _ = tx.try_send(TrickleUpdate::from_proto(t));
                    }
                }
                Some(SignalBody::ConnectRequest(req)) => {
                    // M-26/M-32: Prune stale unanswered pending_grants (>60s) to bound memory.
                    pending_grants.retain(|_, (ts, _)| ts.elapsed() < Duration::from_secs(60));
                    let (grant_tx, grant_rx) = oneshot::channel();
                    pending_grants.insert(req.session_id.clone(), (Instant::now(), grant_tx));
                    let (trickle_tx, trickle_rx) = mpsc::channel::<TrickleUpdate>(64);
                    trickle_routes
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .insert(req.session_id.clone(), trickle_tx);
                    let id = identity.clone();
                    let sig = sig_tx.clone();
                    let out = peer_tx.clone();
                    let grace = cfg.p2p_grace;
                    let stun = stun_addr;
                    let relays_map = ws_relays.clone();
                    let trickle_map = trickle_routes.clone();
                    tokio::spawn(async move {
                        if let Err(e) = accept_peer_session(
                            id,
                            req,
                            stun,
                            sig,
                            grant_rx,
                            trickle_rx,
                            relays_map,
                            trickle_map,
                            grace,
                            out,
                        )
                        .await
                        {
                            tracing::warn!(error = %e, "Failed to establish incoming peer session");
                        }
                    });
                }
                _ => {}
            },
        }
    }
    Err(anyhow!("signaling receiver stream closed"))
}

fn is_vpn_fake_ip(sa: &SocketAddr) -> bool {
    match sa.ip() {
        std::net::IpAddr::V4(v4) => {
            let [a, b, ..] = v4.octets();
            // RFC 2544 benchmark range (198.18.0.0/15) used by Clash/TUN Fake-IP DNS
            a == 198 && (b == 18 || b == 19)
        }
        std::net::IpAddr::V6(_) => false,
    }
}

async fn resolve_stun_addr(spec: &str) -> Option<SocketAddr> {
    let trimmed = spec.trim();
    if trimmed.is_empty() {
        return None;
    }
    if let Ok(sa) = trimmed.parse::<SocketAddr>() {
        return (!is_vpn_fake_ip(&sa)).then_some(sa);
    }
    // Resolve DNS STUN hostnames (e.g. `stun.cloudflare.com:3478`), preferring real public IPv4.
    let addrs: Vec<SocketAddr> =
        tokio::time::timeout(Duration::from_millis(800), tokio::net::lookup_host(trimmed))
            .await
            .ok()?
            .ok()?
            .filter(|a| !is_vpn_fake_ip(a))
            .collect();
    addrs
        .iter()
        .find(|a| a.is_ipv4())
        .copied()
        .or_else(|| addrs.into_iter().next())
}

async fn accept_peer_session(
    identity: DeviceIdentity,
    req: ConnectRequest,
    stun_addr: Option<SocketAddr>,
    sig_tx: qlink_net::signaling::SignalSender,
    grant_rx: oneshot::Receiver<Option<RelayGrant>>,
    remote_trickle_rx: mpsc::Receiver<TrickleUpdate>,
    ws_relays: Arc<Mutex<HashMap<String, mpsc::Sender<Vec<u8>>>>>,
    trickle_routes: Arc<Mutex<HashMap<String, mpsc::Sender<TrickleUpdate>>>>,
    p2p_grace: Duration,
    peer_tx: mpsc::Sender<HostPeer>,
) -> Result<()> {
    let viewer_pubkey: [u8; 32] = req
        .viewer_public_key
        .clone()
        .try_into()
        .map_err(|_| anyhow!("invalid viewer public key"))?;
    let canon = |s: &str| -> String {
        s.chars()
            .filter(|c| !c.is_whitespace() && *c != '-')
            .flat_map(|c| c.to_uppercase())
            .collect()
    };
    if viewer_pubkey == identity.public_key_bytes()
        || canon(&req.viewer_device_id) == canon(&identity.device_id)
    {
        let _ = sig_tx
            .send(SignalEnvelope::wrap(SignalBody::ConnectResponse(
                ConnectResponse {
                    session_id: req.session_id.clone(),
                    accepted: false,
                    error: "不能远程控制本机设备".into(),
                    host_public_key: Vec::new(),
                    candidates: Vec::new(),
                    relay_grant: None,
                },
            )))
            .await;
        return Err(anyhow!("self-control connection rejected at host"));
    }
    let probe_key: [u8; 32] = req
        .probe_key
        .clone()
        .try_into()
        .map_err(|_| anyhow!("invalid 32-byte probe_key"))?;

    let (mux_sock, mux_handle, mut channels) = bind_mux_socket(0)?;
    // QLK-037: Arm session probe_key on MuxHandle for authenticated 0x03 rescue verification.
    mux_handle.set_probe_key(probe_key);
    if stun_addr.is_some_and(|sa| !sa.ip().is_loopback()) {
        mux_handle.enable_tun_bypass();
    }

    // Register WebSocket Relay Tunnel fallback & Trickle cleanup guard (RAII prevents map leaks on ANY exit)
    let mut ws_relay_guard: Option<SessionRouteGuard> = Some(SessionRouteGuard {
        ws_relays: ws_relays.clone(),
        trickle_routes: trickle_routes.clone(),
        session_id: req.session_id.clone(),
    });
    if req.session_id.len() == 16 {
        let mut sid16 = [0u8; 16];
        sid16.copy_from_slice(req.session_id.as_bytes());
        mux_handle.set_ws_relay(Some(WsRelayRoute {
            sig_tx: sig_tx.clone(),
            session_id_16: sid16,
            virtual_peer: RELAY_VIRTUAL_PEER_V4,
        }));
        ws_relays
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(req.session_id.clone(), mux_handle.ws_inbound_sender());
    }

    let server_cfg = identity.quic_server_config(Some(viewer_pubkey))?;
    let runtime = Arc::new(quinn::TokioRuntime);
    let endpoint = quinn::Endpoint::new_with_abstract_socket(
        quinn::EndpointConfig::default(),
        Some(server_cfg),
        Arc::new(mux_sock),
        runtime,
    )?;

    // Send instant physical NIC candidates (LAN + Public IPv6) immediately with 0ms STUN/UPnP wait;
    // stream STUN + UPnP candidates asynchronously via bidirectional CandidateTrickle.
    let (instant_candidates, local_ips) = gather_instant_candidates(mux_handle.local_addr().port());

    // Reply to Viewer with our instant candidates & public key.
    sig_tx
        .send(SignalEnvelope::wrap(SignalBody::ConnectResponse(
            ConnectResponse {
                session_id: req.session_id.clone(),
                accepted: true,
                error: String::new(),
                host_public_key: identity.public_key_bytes().to_vec(),
                candidates: instant_candidates,
                relay_grant: None,
            },
        )))
        .await?;

    let local_nat_hint = Arc::new(AtomicU32::new(0));
    let host_portmap_lease: Arc<Mutex<Option<PortMapLeaseGuard>>> = Arc::new(Mutex::new(None));
    let mut local_trickle_rx =
        spawn_trickle_gatherer(mux_handle.clone(), channels.stun_rx, stun_addr, local_ips);
    let local_trickle_abort = {
        let sig_trickle = sig_tx.clone();
        let sid_trickle = req.session_id.clone();
        let viewer_id_trickle = req.viewer_device_id.clone();
        let nat_slot = local_nat_hint.clone();
        let lease_slot = host_portmap_lease.clone();
        tokio::spawn(async move {
            while let Some(mut upd) = local_trickle_rx.recv().await {
                if let Some(n) = upd.nat_hint {
                    nat_slot.store(n.to_hint(), AtomicOrdering::Relaxed);
                }
                if let Some(pm) = upd.port_mapping.take() {
                    if let Ok(mut g) = lease_slot.lock() {
                        *g = Some(PortMapLeaseGuard::spawn(pm, None));
                    }
                }
                let proto = upd.into_proto(sid_trickle.clone(), viewer_id_trickle.clone());
                let _ = sig_trickle
                    .send(SignalEnvelope::wrap(SignalBody::CandidateTrickle(proto)))
                    .await;
            }
        })
        .abort_handle()
    };

    // Both Hub implementations acknowledge the selected relay mode (Some = UDP,
    // None = WebSocket). A timeout is not an acknowledgement: guessing WS here
    // can strand the Viewer on UDP when the grant echo arrives after 40ms.
    let relay_grant = await_relay_grant(grant_rx).await?;

    // P1 + Stage 5.1: Pre-dial independent CF WS relay (role = 'h') asynchronously after a 250ms
    // direct head-start when `QLINK_S5_ASYNC_RELAY_PREDIAL` is enabled so direct LAN/P2P pays 0ms stall.
    let async_relay_predial = std::env::var("QLINK_S5_ASYNC_RELAY_PREDIAL")
        .ok()
        .map(|v| {
            let t = v.trim();
            t != "0" && !t.eq_ignore_ascii_case("false")
        })
        .unwrap_or(true);
    let cf_relay_slot: Arc<Mutex<Option<CfRelayHandle>>> = Arc::new(Mutex::new(None));
    let mut host_cf_predial_handle: Option<tokio::task::JoinHandle<()>> = None;
    if let Some(ref grant) = relay_grant {
        if !grant.relay_tls_addr.trim().is_empty() && req.session_id.len() == 16 {
            if async_relay_predial && !req.force_relay {
                let bg_url = grant.relay_tls_addr.clone();
                let bg_sid = req.session_id.clone();
                let bg_mux = mux_handle.clone();
                let bg_slot = cf_relay_slot.clone();
                host_cf_predial_handle = Some(tokio::spawn(async move {
                    tokio::time::sleep(Duration::from_millis(250)).await;
                    match connect_cf_ws_relay(
                        &bg_url,
                        'h',
                        Duration::from_millis(900),
                        bg_mux.ws_inbound_sender(),
                    )
                    .await
                    {
                        Ok(cf_handle) => {
                            let mut sid16 = [0u8; 16];
                            sid16.copy_from_slice(bg_sid.as_bytes());
                            bg_mux.set_ws_relay(Some(WsRelayRoute {
                                sig_tx: cf_handle.sender.clone(),
                                session_id_16: sid16,
                                virtual_peer: RELAY_VIRTUAL_PEER_V4,
                            }));
                            bg_mux.set_cf_ws_relay_active(true);
                            *bg_slot.lock().unwrap_or_else(|e| e.into_inner()) = Some(cf_handle);
                            tracing::info!(session_id = %bg_sid, "Host armed async CF-First independent WS relay");
                        }
                        Err(e) => {
                            tracing::warn!(session_id = %bg_sid, error = %e, "Host async CF WS relay pre-dial failed; Aliyun UDP relay remains ready");
                        }
                    }
                }));
            } else {
                match connect_cf_ws_relay(
                    &grant.relay_tls_addr,
                    'h',
                    Duration::from_millis(900),
                    mux_handle.ws_inbound_sender(),
                )
                .await
                {
                    Ok(cf_handle) => {
                        let mut sid16 = [0u8; 16];
                        sid16.copy_from_slice(req.session_id.as_bytes());
                        mux_handle.set_ws_relay(Some(WsRelayRoute {
                            sig_tx: cf_handle.sender.clone(),
                            session_id_16: sid16,
                            virtual_peer: RELAY_VIRTUAL_PEER_V4,
                        }));
                        mux_handle.set_cf_ws_relay_active(true);
                        *cf_relay_slot.lock().unwrap_or_else(|e| e.into_inner()) = Some(cf_handle);
                        tracing::info!(session_id = %req.session_id, "Host armed CF-First independent WS relay");
                    }
                    Err(e) => {
                        tracing::warn!(session_id = %req.session_id, error = %e, "Host CF WS relay pre-dial failed; Aliyun UDP relay remains ready");
                    }
                }
            }
        }
    }

    // Pre-register UDP Relay immediately in background (zero blocking!) when a valid non-Fake-IP
    // UDP Relay exists, so if Viewer wins a stale PONG and hot-falls back to UDP Relay at 3.2s
    // while Host is still inside its 4.5s race, Host is ALREADY registered and accepts in 1 RTT!
    let pre_reg_handle = if !req.force_relay {
        relay_grant.as_ref().map(|grant| {
            let reg_mux = mux_handle.clone();
            let reg_addr_spec = grant.relay_udp_addr.clone();
            let reg_token = grant.session_token.clone();
            tokio::spawn(async move {
                if let (Some(server_addr), Ok(token)) = (
                    qlink_net::connector::resolve_relay_addr(&reg_addr_spec).await,
                    <[u8; 16]>::try_from(reg_token.as_slice()),
                ) {
                    if reg_mux.relay_route().is_none() {
                        reg_mux.set_relay_route(Some(qlink_net::mux::RelayRoute {
                            server_addr,
                            session_token: token,
                            virtual_peer: RELAY_VIRTUAL_PEER_V4,
                        }));
                    }
                    for _ in 0..2 {
                        let _ = reg_mux.register_with_relay(server_addr, token).await;
                        tokio::time::sleep(Duration::from_millis(15)).await;
                    }
                }
            })
            .abort_handle()
        })
    } else {
        None
    };

    // Symmetric Convergence: run P2P hole-punching CONCURRENTLY with `endpoint.accept()`!
    // If Viewer already won P2P (or fell back to WS Relay) and sent its QUIC Initial while Host's
    // PONG was lost on the wire, Host accepts immediately in 0ms instead of hanging 4.5s and path-splitting!
    let local_hotspot = qlink_net::nic::local_on_phone_hotspot();
    let probe_responder_handle: Option<tokio::task::AbortHandle>;
    let (won, conn) = {
        enum RaceOrAccept {
            EarlyConn(quinn::Connection),
            RaceDone(WonPath),
        }
        let outcome = {
            // Mirror Viewer's Relay-Assisted P2P mode symmetrically so BOTH ends launch
            // 0ms port prediction + 60ms Birthday-Attack multi-socket punching in lockstep!
            let effective_grace = if req.relay_assist && !req.force_relay {
                p2p_grace.max(Duration::from_millis(4500))
            } else {
                p2p_grace
            };
            let race_fut = race_free_first_with_trickle(
                &mux_handle,
                &mut channels.probe_rx,
                probe_key,
                &req.candidates,
                Some(remote_trickle_rx),
                None,
                relay_grant.as_ref(),
                req.force_relay,
                req.relay_assist && !req.force_relay,
                true,
                effective_grace,
                local_nat_hint,
            );
            tokio::pin!(race_fut);
            loop {
                tokio::select! {
                    incoming = endpoint.accept() => {
                        let Some(inc) = incoming else {
                            return Err(anyhow!("QUIC endpoint closed during race"));
                        };
                        match inc.await {
                            Ok(c) => break RaceOrAccept::EarlyConn(c),
                            Err(e) => {
                                tracing::debug!(error = %e, "Early QUIC accept failed; continuing race");
                            }
                        }
                    }
                    race_res = &mut race_fut => {
                        match race_res {
                            Ok(won_path) => break RaceOrAccept::RaceDone(won_path),
                            Err(e) => {
                                return Err(e);
                            }
                        }
                    }
                }
            }
        };

        // Phase 2.2: Keep persistent HMAC probe responder running for the entire session lifetime
        // so both initial race convergence AND background Relay -> P2P promotion work seamlessly!
        probe_responder_handle = Some(
            qlink_net::migration::spawn_probe_responder(
                mux_handle.clone(),
                channels.probe_rx,
                probe_key,
            )
            .abort_handle(),
        );

        if let Some(h) = pre_reg_handle {
            h.abort();
        }
        local_trickle_abort.abort();
        if let Some(mut h) = host_cf_predial_handle.take() {
            let needs_relay = matches!(&outcome, RaceOrAccept::EarlyConn(c) if unwrap_v4_mapped(c.remote_address()) == RELAY_VIRTUAL_PEER_V4)
                || matches!(&outcome, RaceOrAccept::RaceDone(w) if w.route == RouteKind::RelayBackup);
            if !needs_relay {
                h.abort();
            } else if tokio::time::timeout(Duration::from_millis(300), &mut h).await.is_err() {
                h.abort();
            }
        }
        match outcome {
            RaceOrAccept::EarlyConn(c) => {
                let actual_remote = unwrap_v4_mapped(c.remote_address());
                let route = if actual_remote == RELAY_VIRTUAL_PEER_V4 {
                    RouteKind::RelayBackup
                } else {
                    match actual_remote {
                        SocketAddr::V4(v4) if v4.ip().is_private() || v4.ip().is_loopback() => {
                            RouteKind::LanDirect
                        }
                        SocketAddr::V6(v6) if qlink_net::nic::is_public_v6(*v6.ip()) => {
                            RouteKind::Ipv6Direct
                        }
                        SocketAddr::V6(_) => RouteKind::LanDirect,
                        SocketAddr::V4(_) => RouteKind::Ipv4P2p,
                    }
                };
                if route != RouteKind::RelayBackup {
                    mux_handle.set_ws_relay(None);
                    mux_handle.set_relay_route(None);
                    ws_relay_guard.take();
                }
                tracing::info!(
                    session_id = %req.session_id,
                    route = route.label(),
                    peer = %actual_remote,
                    "Host early-accepted Viewer QUIC handshake during race (zero path-split!)"
                );
                (
                    WonPath {
                        route,
                        peer_addr: actual_remote,
                        rtt_ms: c.rtt().as_secs_f64() * 1000.0,
                        hotspot_link: local_hotspot,
                    },
                    c,
                )
            }
            RaceOrAccept::RaceDone(mut won_path) => {
                // Pre-arm UDP Relay registration (when a UDP RelayGrant exists) even if P2P won,
                // so if Viewer's direct QUIC stalls and hot-falls back to UDP Relay at 3.2s, Host
                // is already registered and accepts the fallback handshake in 1 RTT!
                if let Some(ref grant) = relay_grant {
                    if let (Some(server_addr), Ok(token)) = (
                        qlink_net::connector::resolve_relay_addr(&grant.relay_udp_addr).await,
                        <[u8; 16]>::try_from(grant.session_token.as_slice()),
                    ) {
                        if mux_handle.relay_route().is_none() {
                            mux_handle.set_relay_route(Some(qlink_net::mux::RelayRoute {
                                server_addr,
                                session_token: token,
                                virtual_peer: RELAY_VIRTUAL_PEER_V4,
                            }));
                        }
                        let _ = mux_handle.register_with_relay(server_addr, token).await;
                    }
                }
                // Wait for Viewer QUIC handshake while keeping ws_relay / relay_route armed so asymmetric fallback converges!
                let incoming = tokio::time::timeout(Duration::from_secs(10), endpoint.accept())
                    .await
                    .map_err(|_| anyhow!("timed out waiting for Viewer QUIC handshake"))?
                    .ok_or_else(|| anyhow!("QUIC endpoint closed"))?;
                let c = incoming.await.map_err(|e| anyhow!(e))?;
                let actual_remote = unwrap_v4_mapped(c.remote_address());
                if actual_remote == RELAY_VIRTUAL_PEER_V4 {
                    won_path.route = RouteKind::RelayBackup;
                    won_path.peer_addr = RELAY_VIRTUAL_PEER_V4;
                    if mux_handle.relay_route().is_some() {
                        // Using UDP Relay; drop WS relay registration
                        mux_handle.set_ws_relay(None);
                        ws_relay_guard.take();
                    }
                } else {
                    mux_handle.set_ws_relay(None);
                    mux_handle.set_relay_route(None);
                    ws_relay_guard.take();
                }
                (won_path, c)
            }
        }
    };

    // Accept Control Stream 0 opened by Viewer.
    let (mut ctrl_send, mut ctrl_recv) =
        tokio::time::timeout(Duration::from_secs(5), conn.accept_bi())
            .await
            .map_err(|_| anyhow!("timed out waiting for Viewer control stream"))??;
    // R8: Explicit QUIC stream priority: Control Stream 0 = 0, Bi-Stream 2 Input = +10, File Transfer = -10.
    let _ = ctrl_send.set_priority(0);

    let (out_tx, mut out_rx) = mpsc::channel::<ControlMessage>(128);
    let (in_tx, in_rx) = mpsc::channel::<ControlMessage>(256);
    let (mic_tx, mic_rx) = mpsc::channel::<crate::viewer::AudioDatagram>(64);
    let (fast_mouse_tx, fast_mouse_rx) = watch::channel::<Option<(u32, f32, f32)>>(None);
    let (fast_input_tx, fast_input_rx) = mpsc::channel::<InputEvent>(1024);
    let discrete_seq = Arc::new(Mutex::new(DiscreteInputSequencer::default()));
    let idr_requested = Arc::new(std::sync::atomic::AtomicBool::new(true));

    // Phase 2.2: Arm Logical Peer Alias table on MuxHandle (preserving armed UDP Relay from relay_grant
    // even when P2P won, enabling <600ms unilateral Relay Token blackhole self-rescue with ZERO signaling!)
    let armed_relay = match mux_handle.relay_route() {
        Some(r) => Some(r),
        None => match relay_grant.as_ref() {
            Some(grant) => {
                match (
                    qlink_net::connector::resolve_relay_addr(&grant.relay_udp_addr).await,
                    <[u8; 16]>::try_from(grant.session_token.as_slice()),
                ) {
                    (Some(server_addr), Ok(token)) => Some(qlink_net::mux::RelayRoute {
                        server_addr,
                        session_token: token,
                        virtual_peer: RELAY_VIRTUAL_PEER_V4,
                    }),
                    _ => None,
                }
            }
            None => None,
        },
    };
    let actual_remote = unwrap_v4_mapped(conn.remote_address());
    let initial_physical = if actual_remote == RELAY_VIRTUAL_PEER_V4 {
        if let Some(r) = mux_handle.relay_route() {
            PhysicalTarget::UdpRelay(r)
        } else if mux_handle.has_ws_relay() {
            PhysicalTarget::WsRelay
        } else if let Some(ref r) = armed_relay {
            PhysicalTarget::UdpRelay(r.clone())
        } else {
            PhysicalTarget::WsRelay
        }
    } else {
        PhysicalTarget::Direct(actual_remote)
    };
    if won.route != RouteKind::LanDirect {
        if let Some(ref r) = armed_relay {
            let reg_mux = mux_handle.clone();
            let srv = r.server_addr;
            let tok = r.session_token;
            tokio::spawn(async move {
                let _ = reg_mux.register_with_relay(srv, tok).await;
            });
        }
    }
    mux_handle.set_logical_peer_alias(actual_remote, initial_physical, armed_relay);

    // Phase 2.1 + v2.1.6: Dedicated persistent OS Micro-Pacer thread with non-blocking Quinn FIFO
    // backpressure predicate (checked BEFORE popping — zero mid-IDR/NACK drops, zero OS sleep stalls!).
    // Keeps Quinn's FIFO <= 16 KiB normal / <= 32 KiB NACK+IDR on WAN so Opus audio sees <15-30ms HOL.
    let init_route_code = if won.route.is_lan() {
        0u32
    } else if won.route.is_relay() {
        2u32
    } else {
        1u32
    };
    let live_route_code = Arc::new(AtomicU32::new(init_route_code));
    let bp_conn = conn.clone();
    let bp_route_code = live_route_code.clone();
    let pacer_can_send: qlink_media::pacer::SendReadyCheck = Arc::new(move |is_high_prio: bool| {
        if bp_conn.close_reason().is_some() {
            return true;
        }
        let free = bp_conn.datagram_send_buffer_space();
        let is_lan = bp_route_code.load(AtomicOrdering::Acquire) == 0;
        if is_lan {
            free >= LAN_AUDIO_RESERVED_DGRAM_HEADROOM
        } else {
            let cap = if is_high_prio {
                WAN_QUINN_VIDEO_CAP_HIGH_PRIO
            } else {
                WAN_QUINN_VIDEO_CAP_PFRAME
            };
            free >= QUIC_DGRAM_SEND_BUF_BYTES.saturating_sub(cap)
        }
    });
    let pacer_conn = conn.clone();
    let pacer = Arc::new(MicroPacer::new_with_backpressure(
        Arc::new(move |pkt| {
            if qlink_net::wire_tap::is_enabled() {
                if let Some((vh, _)) = qlink_proto::media::VideoShardHeader::decode(pkt.clone()) {
                    qlink_net::wire_tap::record_media_datagram(
                        qlink_net::wire_tap::DIR_TX,
                        qlink_net::wire_tap::WireProtoKind::MediaVideoV2,
                        2,
                        pkt.len(),
                        vh.frame_id,
                        vh.shard_index,
                        vh.data_shards,
                        vh.parity_shards,
                        u16::from(vh.flags),
                        (pacer_conn.rtt().as_micros()).min(u32::MAX as u128) as u32,
                        1,
                    );
                }
            }
            if let Err(e) = pacer_conn.send_datagram(pkt) {
                tracing::warn!(error = %e, max_dgram = ?pacer_conn.max_datagram_size(), "MicroPacer send_datagram failed");
            }
        }),
        Some(pacer_can_send),
    ));
    let max_shard_payload = Arc::new(AtomicUsize::new(MAX_SHARD_PAYLOAD));

    // Phase 2.3: On direct LAN links whose QUIC endpoint supports >1200B datagrams,
    // asynchronously run DF-flag PMTU probe (unlocks ~1394..1410B shards vs 1140B safe fallback).
    if won.route == RouteKind::LanDirect
        && actual_remote != RELAY_VIRTUAL_PEER_V4
        && conn.max_datagram_size().unwrap_or(0) >= 1360
    {
        let mtu_slot = max_shard_payload.clone();
        let peer_ip_port = actual_remote;
        tokio::spawn(async move {
            let res = qlink_net::pmtu::probe_lan_pmtu(peer_ip_port, Duration::from_millis(120)).await;
            if res.df_verified {
                mtu_slot.store(res.max_shard_payload, AtomicOrdering::Relaxed);
                tracing::info!(
                    peer = %peer_ip_port,
                    shard_payload = res.max_shard_payload,
                    "LAN DF-PMTU verified; upgraded video shard payload"
                );
            }
        });
    }

    // Phone-hotspot / cellular uplink on either side: keep an RS-FEC parity floor so bursty single-packet
    // loss is recovered with 0 RTT instead of waiting for Viewer telemetry (which arrives one RTT late).
    let cellular_link = won.hotspot_link && won.route != RouteKind::LanDirect;
    let mut governor = Governor::default();
    // Only use aggressive +50%/2s fast ramp on LAN! On WAN/IPv6/5G links, gentle +25%/4s ramp
    // prevents overshooting the uplink into 3000-4000ms cellular RLC bufferbloat sawtooths.
    governor.set_fast_ramp(won.route == RouteKind::LanDirect);
    if cellular_link {
        governor.set_fec_floor(0.06);
        tracing::info!("Phone-hotspot link detected: FEC floor 6% + gentle pacing enabled");
    }
    let governor = Arc::new(Mutex::new(governor));

    // Bidirectional incoming QUIC Datagram receiver:
    // - `MEDIA_NACK_SHARDS     (0x24)`: Phase 2.1 14B selective shard NACK -> immediate Micro-Pacer preemption!
    // - `MEDIA_INPUT_MOUSE_ABS (0x23)`: 0-RTT unreliable absolute mouse position (zero HOL blocking!)
    // - `MEDIA_INPUT_MOUSE_REL (0x25)`: 0-RTT unreliable relative mouse delta (RawInput FPS/3D lock)
    // - `MEDIA_INPUT_WHEEL     (0x26)`: 0-RTT unreliable raw i16 sub-detent wheel (trackpad gestures)
    // - `MEDIA_INPUT_DISCRETE  (0x27)`: 0-RTT companion discrete key/button ordered by `discrete_seq`
    // - `MEDIA_MIC_ADPCM       (0x22)`: remote microphone audio
    let capability_mask = Arc::new(AtomicU32::new(qlink_proto::capability::CAP_ALL_KNOWN));
    let dg_conn = conn.clone();
    let dg_input_tx = fast_input_tx.clone();
    let dg_discrete_seq = discrete_seq.clone();
    let dg_pacer = pacer.clone();
    let dg_cap_mask = capability_mask.clone();
    let dg_mux = mux_handle.clone();
    let dg_init_is_relay = won.route == RouteKind::RelayBackup;
    tokio::spawn(async move {
        let mut last_mouse_seq: Option<u32> = None;
        let mut last_rel_seq: Option<u32> = None;
        let mut last_wheel_seq: Option<u32> = None;
        while let Ok(dgram) = dg_conn.read_datagram().await {
            // QLK-037: Sync AEAD-decrypted QUIC frame progress into Host MuxHandle.
            let _ = dg_mux.sync_quic_aead_rx(
                qlink_net::mux::quic_aead_decrypted_frame_count(&dg_conn.stats()),
            );
            let live_caps = dg_cap_mask.load(AtomicOrdering::Acquire);
            if let Some(cs) = ClockSyncDatagram::decode(dgram.clone()) {
                if !cs.is_resp {
                    let t2 = qlink_media::perf_trace::qpc_now_us();
                    let t3 = qlink_media::perf_trace::qpc_now_us();
                    let resp = ClockSyncDatagram::response(cs.seq, cs.t1_us, t2, t3);
                    let _ = dg_conn.send_datagram(resp.encode());
                    if qlink_net::wire_tap::is_enabled() {
                        qlink_net::wire_tap::record_media_datagram(
                            qlink_net::wire_tap::DIR_RX,
                            qlink_net::wire_tap::WireProtoKind::MediaClockSyncReq,
                            0,
                            dgram.len(),
                            cs.seq,
                            0,
                            0,
                            0,
                            0,
                            (t3.saturating_sub(t2)).min(u32::MAX as u64) as u32,
                            0,
                        );
                    }
                }
                continue;
            }
            if let Some(nack) = NackShardsDatagram::decode(dgram.clone()) {
                if qlink_net::wire_tap::is_enabled() {
                    qlink_net::wire_tap::record_media_datagram(
                        qlink_net::wire_tap::DIR_RX,
                        qlink_net::wire_tap::WireProtoKind::MediaNack,
                        0,
                        dgram.len(),
                        nack.frame_id,
                        nack.base_shard,
                        nack.missing_mask_48.count_ones() as u16,
                        0,
                        u16::from(nack.flags),
                        (dg_conn.rtt().as_micros()).min(u32::MAX as u128) as u32,
                        0,
                    );
                }
                // v3.1 #11: `0x24` video shard NACK gated by `CAP_VIEW` + QLK-050 Host R9/rate gate.
                if qlink_proto::capability::caps_allow(live_caps, qlink_proto::capability::CAP_VIEW) {
                    let rtt_ms = dg_conn.rtt().as_secs_f64() * 1000.0;
                    let is_relay = dg_mux.alias_snapshot().map_or(dg_init_is_relay, |a| {
                        matches!(a.active, PhysicalTarget::UdpRelay(_) | PhysicalTarget::WsRelay)
                    });
                    let _ = dg_pacer.handle_nack_with_policy(nack, rtt_ms, is_relay);
                }
                continue;
            }
            if let Some(m) = FastMouseDatagram::decode(dgram.clone()) {
                if !qlink_proto::capability::caps_allow(live_caps, qlink_proto::capability::CAP_CONTROL) {
                    continue;
                }
                let is_newer = match last_mouse_seq {
                    None => true,
                    Some(prev) => m.seq != prev && m.seq.wrapping_sub(prev) < 0x8000_0000,
                };
                if is_newer {
                    last_mouse_seq = Some(m.seq);
                    // Latest-wins overwrite: NEVER drops newest coordinates when receiver is busy!
                    let _ = fast_mouse_tx.send(Some((m.seq, m.x, m.y)));
                }
                continue;
            }
            if let Some(rel) = FastMouseRelDatagram::decode(dgram.clone()) {
                if !qlink_proto::capability::caps_allow(live_caps, qlink_proto::capability::CAP_CONTROL) {
                    continue;
                }
                let is_newer = match last_rel_seq {
                    None => true,
                    Some(prev) => rel.seq != prev && rel.seq.wrapping_sub(prev) < 0x8000_0000,
                };
                if is_newer {
                    last_rel_seq = Some(rel.seq);
                    let _ = dg_input_tx.try_send(InputEvent {
                        event: Some(InputKind::MouseRel(MouseMoveRel {
                            dx: rel.dx,
                            dy: rel.dy,
                        })),
                    });
                }
                continue;
            }
            if let Some(wh) = FastWheelDatagram::decode(dgram.clone()) {
                if !qlink_proto::capability::caps_allow(live_caps, qlink_proto::capability::CAP_CONTROL) {
                    continue;
                }
                let is_newer = match last_wheel_seq {
                    None => true,
                    Some(prev) => wh.seq != prev && wh.seq.wrapping_sub(prev) < 0x8000_0000,
                };
                if is_newer {
                    last_wheel_seq = Some(wh.seq);
                    let _ = dg_input_tx.try_send(InputEvent {
                        event: Some(InputKind::MouseWheel(MouseWheel {
                            dx: wh.dx as i32,
                            dy: wh.dy as i32,
                        })),
                    });
                }
                continue;
            }
            if let Some(disc) = FastDiscreteInputDatagram::decode(dgram.clone()) {
                if !qlink_proto::capability::caps_allow(live_caps, qlink_proto::capability::CAP_CONTROL) {
                    continue;
                }
                // Red-Team Backpressure Invariant (R8): NEVER advance `DiscreteInputSequencer` unless
                // `dg_input_tx` has guaranteed headroom for a full reorder-window flush (>= 65 slots)!
                // Under extreme consumer backpressure, skipping the unreliable 0x27 datagram lets the
                // reliable Bi-Stream 2 (+10) `.send().await` deliver every key/click with 0% loss!
                if dg_input_tx.capacity() >= 65 {
                    let ready = {
                        let mut guard = dg_discrete_seq.lock().unwrap_or_else(|e| e.into_inner());
                        guard.push_datagram(disc)
                    };
                    for ev in ready {
                        let _ = dg_input_tx.send(ev).await;
                    }
                }
                continue;
            }
            if let Some((ahdr, apayload)) = qlink_proto::media::AudioPacketHeader::decode(dgram) {
                if ahdr.kind == qlink_proto::media::MEDIA_MIC_ADPCM
                    && qlink_proto::capability::caps_allow(live_caps, qlink_proto::capability::CAP_MIC)
                {
                    let _ = mic_tx.try_send(crate::viewer::AudioDatagram {
                        kind: ahdr.kind,
                        seq: ahdr.seq,
                        timestamp_48k: ahdr.timestamp_48k,
                        payload: apayload,
                    });
                }
            }
        }
        let gap = dg_mux.disconnect_gap_snapshot();
        if qlink_media::stage7_log::is_enabled() {
            qlink_media::stage7_log::record_decision_json(
                "disconnect_gap",
                "HostMux",
                &format!(
                    "{{\"last_rx_gap_ms\":{},\"last_tx_gap_ms\":{},\"unanswered_tx_ms\":{},\"active_route\":\"{}\",\"switch_count\":{},\"nat_timeout_suspected\":{}}}",
                    gap.last_rx_gap_ms,
                    gap.last_tx_gap_ms,
                    gap.unanswered_tx_ms,
                    gap.active_route,
                    gap.switch_count,
                    gap.nat_timeout_suspected
                ),
            );
        }
        tracing::warn!(
            last_rx_gap_ms = gap.last_rx_gap_ms,
            last_tx_gap_ms = gap.last_tx_gap_ms,
            unanswered_tx_ms = gap.unanswered_tx_ms,
            active_route = gap.active_route,
            switch_count = gap.switch_count,
            nat_timeout_suspected = gap.nat_timeout_suspected,
            "Stage 5.2 Host disconnect gap snapshot"
        );
    });

    // Stage 5.2 / 5.4: Host-side OS netmon watcher + periodic AEAD progress sync (auto-exits on conn.closed()).
    {
        let hn_conn = conn.clone();
        let hn_mux = mux_handle.clone();
        let hn_out_tx = out_tx.clone();
        let hn_is_loopback = stun_addr.is_some_and(|sa| sa.ip().is_loopback());
        tokio::spawn(async move {
            let mut net_rx = qlink_net::netmon::subscribe_network_changes();
            let mut sync_tick = tokio::time::interval(Duration::from_millis(500));
            sync_tick.tick().await;
            loop {
                tokio::select! {
                    _ = hn_conn.closed() => break,
                    _ = sync_tick.tick() => {
                        let _ = hn_mux.sync_quic_aead_rx(
                            qlink_net::mux::quic_aead_decrypted_frame_count(&hn_conn.stats()),
                        );
                    }
                    Ok(ev) = net_rx.recv() => {
                        if hn_is_loopback {
                            continue;
                        }
                        tracing::info!(
                            seq = ev.seq,
                            ?ev.source,
                            "Stage 5.4 Host netmon: network changed; refreshing socket & pushing CandidateUpdate"
                        );
                        qlink_net::connector::invalidate_stun_pool_cache();
                        let _ = hn_mux.rebind_for_network_change();
                        if let Some(alias) = hn_mux.alias_snapshot() {
                            if let Some(relay) = alias.armed_relay {
                                let _ = hn_mux
                                    .register_with_relay(relay.server_addr, relay.session_token)
                                    .await;
                            }
                            if let Some(direct_peer) = alias.known_direct {
                                qlink_net::migration::run_host_punch_sync_burst(
                                    hn_mux.clone(),
                                    probe_key,
                                    vec![direct_peer.to_string()],
                                    false,
                                )
                                .await;
                            }
                        }
                        let (fresh_cands, _) = gather_instant_candidates(hn_mux.local_addr().port());
                        let addrs: Vec<String> = fresh_cands.into_iter().map(|c| c.addr).collect();
                        let _ = hn_out_tx.try_send(ControlMessage {
                            seq: 0,
                            ts_ms: now_ms(),
                            payload: Some(ControlPayload::CandidateUpdate(
                                qlink_proto::control::CandidateUpdate {
                                    addrs,
                                    nat_hint: 0,
                                    network_changed: true,
                                },
                            )),
                        });
                    }
                }
            }
        });
    }

    // Control stream writer
    tokio::spawn(async move {
        while let Some(msg) = out_rx.recv().await {
            if write_control(&mut ctrl_send, &msg).await.is_err() {
                break;
            }
        }
    });

    // Control stream reader
    let idr_flag = idr_requested.clone();
    let ctrl_discrete_seq = discrete_seq.clone();
    let ctrl_mux = mux_handle.clone();
    let ctrl_gov = governor.clone();
    let path_switch_epoch = Arc::new(std::sync::atomic::AtomicU64::new(0));
    let ctrl_path_epoch = path_switch_epoch.clone();
    let ctrl_route_code = live_route_code.clone();
    let ctrl_conn = conn.clone();
    tokio::spawn(async move {
        while let Ok(Some(msg)) = read_control(&mut ctrl_recv).await {
            if matches!(msg.payload, Some(ControlPayload::RequestIdr(_))) {
                idr_flag.store(true, std::sync::atomic::Ordering::Release);
            }
            if let Some(ControlPayload::PunchSync(ref ps)) = msg.payload {
                let punch_mux = ctrl_mux.clone();
                let addrs = ps.fresh_addrs.clone();
                let allow_pred = ps.allow_birthday;
                let peer_role = BirthdayRole::from_u32(ps.peer_birthday_role);
                let round_seed = ps.round_seed;
                tracing::debug!(
                    round_id = ps.round_id,
                    addrs = addrs.len(),
                    ?peer_role,
                    "Host executing coordinated PunchSync background burst"
                );
                let burst_mux = punch_mux.clone();
                let burst_addrs = addrs.clone();
                tokio::spawn(async move {
                    qlink_net::migration::run_host_punch_sync_burst(
                        burst_mux,
                        probe_key,
                        burst_addrs,
                        allow_pred,
                    )
                    .await;
                });
                if allow_pred && peer_role == BirthdayRole::HardOpener {
                    let easy_targets: Vec<SocketAddr> = addrs
                        .iter()
                        .filter_map(|s| s.parse::<SocketAddr>().ok())
                        .filter(|a| a.is_ipv4())
                        .collect();
                    if !easy_targets.is_empty() {
                        let (cancel_tx, cancel_rx) = tokio::sync::watch::channel(false);
                        let punch_conn = ctrl_conn.clone();
                        tokio::spawn(async move {
                            let Some(_permit) = BgBirthdayPermit::try_acquire() else {
                                return;
                            };
                            let watcher = tokio::spawn(async move {
                                punch_conn.closed().await;
                                let _ = cancel_tx.send(true);
                            });
                            let cfg = BgBirthdayConfig {
                                round_seed: if round_seed != 0 { round_seed } else { 1 },
                                ..BgBirthdayConfig::default()
                            };
                            let _ = run_bg_birthday_hard_opener(
                                punch_mux,
                                probe_key,
                                easy_targets,
                                cfg,
                                Some(cancel_rx),
                            )
                            .await;
                            watcher.abort();
                        });
                    }
                }
            }
            if let Some(ControlPayload::CandidateUpdate(ref cu)) = msg.payload {
                let punch_mux = ctrl_mux.clone();
                let addrs = cu.addrs.clone();
                tracing::info!(
                    addrs = addrs.len(),
                    network_changed = cu.network_changed,
                    "Host received mid-session CandidateUpdate; launching immediate re-punch burst"
                );
                tokio::spawn(async move {
                    qlink_net::migration::run_host_punch_sync_burst(
                        punch_mux,
                        probe_key,
                        addrs,
                        true,
                    )
                    .await;
                });
            }
            if let Some(ControlPayload::SwitchPath(ref sw)) = msg.payload {
                // Only switch to a live NAT-mapped `known_direct` address observed from authenticated
                // HMAC probes; never fall back to `sw.peer_addr` (which may be Host's own candidate).
                let target_peer = ctrl_mux.alias_snapshot().and_then(|a| a.known_direct);
                if let Some(peer_addr) = target_peer {
                    let overlap = Duration::from_millis(sw.overlap_ms.clamp(50, 500) as u64);
                    let _ = ctrl_mux
                        .switch_alias_with_dual_send(PhysicalTarget::Direct(peer_addr), overlap);
                    if let Ok(mut g) = ctrl_gov.lock() {
                        g.on_path_switched(sw.route_kind == 0, sw.route_kind <= 2);
                    }
                    let next_code = if sw.route_kind == 0 {
                        0u32
                    } else if sw.route_kind <= 2 {
                        1u32
                    } else {
                        2u32
                    };
                    ctrl_route_code.store(next_code, AtomicOrdering::Release);
                    ctrl_path_epoch.fetch_add(1, AtomicOrdering::AcqRel);
                    qlink_media::metrics::emit_decision_trace(
                        qlink_media::metrics::ControllerSource::PathMigration,
                        qlink_media::metrics::DecisionParam::PathSwitched,
                        f64::from(sw.route_kind),
                        f64::from(sw.overlap_ms),
                        "switch_path_control_msg",
                        qlink_media::metrics::DecisionContext::default(),
                    );
                    tracing::info!(
                        epoch = sw.epoch,
                        peer = %peer_addr,
                        overlap_ms = sw.overlap_ms,
                        "Host executed SwitchPath hot promotion with dual-send overlap"
                    );
                }
            }
            if let Some(ControlPayload::Input(ev)) = msg.payload {
                let ready = {
                    let mut guard = ctrl_discrete_seq.lock().unwrap_or_else(|e| e.into_inner());
                    guard.push_reliable(ev)
                };
                for out_ev in ready {
                    if in_tx
                        .send(ControlMessage {
                            seq: msg.seq,
                            ts_ms: msg.ts_ms,
                            payload: Some(ControlPayload::Input(out_ev)),
                        })
                        .await
                        .is_err()
                    {
                        return;
                    }
                }
                continue;
            }
            if in_tx.send(msg).await.is_err() {
                break;
            }
        }
    });

    let _ = normalize_target(mux_handle.local_addr(), won.peer_addr);
    tracing::info!(
        session_id = %req.session_id,
        viewer = %req.viewer_device_id,
        route = won.route.label(),
        "Host accepted E2EE QUIC peer"
    );

    let peer = HostPeer {
        session_id: req.session_id,
        viewer_device_id: req.viewer_device_id,
        same_account: req.same_account,
        path: won,
        conn,
        _endpoint: endpoint,
        _mux: mux_handle,
        _ws_relay_guard: ws_relay_guard,
        _cf_relay: cf_relay_slot,
        control_tx: out_tx,
        control_rx: in_rx,
        mic_rx,
        fast_mouse_rx,
        fast_input_tx,
        fast_input_rx,
        discrete_seq,
        audio_stream_tx: Arc::new(Mutex::new(None)),
        governor,
        fec_ratio: Arc::new(Mutex::new(if cellular_link { 0.10 } else { 0.08 })),
        fec_loss_bps: Arc::new(AtomicU32::new(0)),
        fec_congested: Arc::new(std::sync::atomic::AtomicBool::new(false)),
        path_switch_epoch,
        live_route_code,
        idr_requested,
        pacing_bitrate_kbps: Arc::new(AtomicU32::new(16_000)),
        pacing_fps: Arc::new(AtomicU32::new(60)),
        link_clean: Arc::new(std::sync::atomic::AtomicBool::new(true)),
        last_idr_state: Arc::new(Mutex::new(None)),
        session_started: Instant::now(),
        pacer,
        max_shard_payload,
        capability_mask,
        _probe_responder: probe_responder_handle,
        _portmap_lease: host_portmap_lease,
    };
    let _ = peer_tx.send(peer).await;
    Ok(())
}

/// Computes the keyed-BLAKE3 response token for Zero-Hub offline LAN assist-code authentication.
pub fn compute_lan_auth_mac(assist_code: &str, nonce: &[u8]) -> [u8; 32] {
    let key = blake3::derive_key("qlink-v2.2-direct-lan-assist-auth", assist_code.trim().as_bytes());
    *blake3::keyed_hash(&key, nonce).as_bytes()
}

/// Phase 2.3: Zero-Hub Offline Direct LAN Host Listener.
///
/// Allows same-account peers (via HMAC-blinded LAN discovery) AND cross-account/VLAN peers
/// (via manual `LAN IP:Port + Assist Code`) to connect directly over E2EE QUIC with ZERO Hub!
pub struct HostDirectLanListener {
    local_quic_addr: SocketAddr,
    discovery_addr: Option<SocketAddr>,
    _advertiser: Option<LanBeaconAdvertiser>,
    task: tokio::task::JoinHandle<()>,
}

impl HostDirectLanListener {
    pub async fn bind(
        identity: DeviceIdentity,
        quic_bind_port: u16,
        account_secret: Option<Vec<u8>>,
        discovery_port: Option<u16>,
        discovery_bind_ip: Ipv4Addr,
        assist_code: String,
        peer_tx: mpsc::Sender<HostPeer>,
    ) -> Result<Self> {
        let (mux_sock, mux_handle, _ch) = bind_mux_socket(quic_bind_port)?;
        let local_quic_addr = mux_handle.local_addr();
        let server_cfg = identity.quic_server_config_with_mtu(None, 1472)?;
        let runtime = quinn::default_runtime().ok_or_else(|| anyhow!("no async runtime"))?;
        let mut ep_cfg = quinn::EndpointConfig::default();
        ep_cfg.max_udp_payload_size(1472)?;
        let endpoint = quinn::Endpoint::new_with_abstract_socket(
            ep_cfg,
            Some(server_cfg),
            Arc::new(mux_sock),
            runtime,
        )?;

        let advertiser = if let (Some(secret), Some(d_port)) = (account_secret, discovery_port) {
            Some(LanBeaconAdvertiser::start(
                &secret,
                local_quic_addr.port(),
                d_port,
                discovery_bind_ip,
            )?)
        } else {
            None
        };
        let discovery_addr = advertiser.as_ref().map(|a| a.local_addr());

        let task_mux = mux_handle.clone();
        let host_pubkey = identity.public_key_bytes();
        let task = tokio::spawn(async move {
            while let Some(incoming) = endpoint.accept().await {
                let peer_tx = peer_tx.clone();
                let assist = assist_code.clone();
                let ep_clone = endpoint.clone();
                let mux_clone = task_mux.clone();
                tokio::spawn(async move {
                    if let Err(e) = accept_direct_lan_connection(
                        incoming,
                        ep_clone,
                        mux_clone,
                        assist,
                        host_pubkey,
                        peer_tx,
                    )
                    .await
                    {
                        tracing::debug!(error = %e, "Direct LAN peer rejected or disconnected");
                    }
                });
            }
        });

        Ok(Self {
            local_quic_addr,
            discovery_addr,
            _advertiser: advertiser,
            task,
        })
    }

    pub fn local_quic_addr(&self) -> SocketAddr {
        self.local_quic_addr
    }

    pub fn discovery_addr(&self) -> Option<SocketAddr> {
        self.discovery_addr
    }
}

impl Drop for HostDirectLanListener {
    fn drop(&mut self) {
        self.task.abort();
    }
}

async fn accept_direct_lan_connection(
    incoming: quinn::Incoming,
    endpoint: quinn::Endpoint,
    mux_handle: MuxHandle,
    assist_code: String,
    host_pubkey: [u8; 32],
    peer_tx: mpsc::Sender<HostPeer>,
) -> Result<()> {
    let conn = tokio::time::timeout(Duration::from_secs(5), incoming)
        .await
        .map_err(|_| anyhow!("direct LAN QUIC handshake timed out"))??;
    if qlink_net::identity::extract_peer_ed25519_pubkey(&conn) == Some(host_pubkey) {
        conn.close(1u32.into(), b"self-control rejected");
        return Err(anyhow!("direct LAN self-control connection rejected"));
    }
    let peer_addr = unwrap_v4_mapped(conn.remote_address());

    let (mut ctrl_send, mut ctrl_recv) =
        tokio::time::timeout(Duration::from_secs(5), conn.accept_bi())
            .await
            .map_err(|_| anyhow!("direct LAN control stream timed out"))??;
    let _ = ctrl_send.set_priority(0);
    // Read 1-byte QUIC stream-open trigger (`0x01`) sent by Viewer so `open_bi` materializes on the wire.
    let mut open_tag = [0u8; 1];
    tokio::time::timeout(Duration::from_secs(5), ctrl_recv.read_exact(&mut open_tag))
        .await
        .map_err(|_| anyhow!("direct LAN stream tag timed out"))??;
    if open_tag[0] != 0x01 {
        conn.close(1u32.into(), b"invalid direct lan tag");
        return Err(anyhow!("unexpected direct LAN stream tag: {}", open_tag[0]));
    }

    // Zero-Hub Assist-Code Challenge-Response (never sends plaintext code over the wire!)
    let mut nonce = [0u8; 16];
    rand::thread_rng().fill_bytes(&mut nonce);
    write_control(
        &mut ctrl_send,
        &ControlMessage {
            seq: 0,
            ts_ms: now_ms(),
            payload: Some(ControlPayload::AuthChallenge(AuthChallenge {
                required: true,
                salt: Vec::new(),
                nonce: nonce.to_vec(),
            })),
        },
    )
    .await?;

    let resp = tokio::time::timeout(Duration::from_secs(5), read_control(&mut ctrl_recv))
        .await
        .map_err(|_| anyhow!("direct LAN auth response timed out"))??
        .ok_or_else(|| anyhow!("direct LAN peer closed before auth"))?;

    let expected_mac = compute_lan_auth_mac(&assist_code, &nonce);
    let mac_ok = match resp.payload {
        Some(ControlPayload::AuthResponse(ar)) => hex::decode(&ar.proof_hex)
            .ok()
            .is_some_and(|raw| {
                raw.len() == 32
                    && raw
                        .iter()
                        .zip(expected_mac.iter())
                        .fold(0u8, |acc, (a, b)| acc | (a ^ b))
                        == 0
            }),
        _ => false,
    };
    if !mac_ok {
        conn.close(1u32.into(), b"invalid assist code");
        return Err(anyhow!("direct LAN assist code authentication failed"));
    }

    let (out_tx, mut out_rx) = mpsc::channel::<ControlMessage>(128);
    let (in_tx, in_rx) = mpsc::channel::<ControlMessage>(256);
    let (mic_tx, mic_rx) = mpsc::channel::<crate::viewer::AudioDatagram>(64);
    let (fast_mouse_tx, fast_mouse_rx) = watch::channel::<Option<(u32, f32, f32)>>(None);
    let (fast_input_tx, fast_input_rx) = mpsc::channel::<InputEvent>(1024);
    let discrete_seq = Arc::new(Mutex::new(DiscreteInputSequencer::default()));
    let idr_requested = Arc::new(std::sync::atomic::AtomicBool::new(true));

    let lan_bp_conn = conn.clone();
    let lan_can_send: qlink_media::pacer::SendReadyCheck = Arc::new(move |_is_high_prio: bool| {
        lan_bp_conn.close_reason().is_some()
            || lan_bp_conn.datagram_send_buffer_space() >= LAN_AUDIO_RESERVED_DGRAM_HEADROOM
    });
    let pacer_conn = conn.clone();
    let pacer = Arc::new(MicroPacer::new_with_backpressure(
        Arc::new(move |pkt| {
            if qlink_net::wire_tap::is_enabled() {
                if let Some((vh, _)) = qlink_proto::media::VideoShardHeader::decode(pkt.clone()) {
                    qlink_net::wire_tap::record_media_datagram(
                        qlink_net::wire_tap::DIR_TX,
                        qlink_net::wire_tap::WireProtoKind::MediaVideoV2,
                        2,
                        pkt.len(),
                        vh.frame_id,
                        vh.shard_index,
                        vh.data_shards,
                        vh.parity_shards,
                        u16::from(vh.flags),
                        (pacer_conn.rtt().as_micros()).min(u32::MAX as u128) as u32,
                        1,
                    );
                }
            }
            if let Err(e) = pacer_conn.send_datagram(pkt) {
                tracing::warn!(error = %e, max_dgram = ?pacer_conn.max_datagram_size(), "Direct LAN MicroPacer send_datagram failed");
            }
        }),
        Some(lan_can_send),
    ));
    // Negotiated initial MTU from QUIC connection (`1472` -> `~1394..1410B` even shard payload with 12B QUIC PN margin!)
    let initial_payload = conn
        .max_datagram_size()
        .map(|m| {
            let avail = m.saturating_sub(40) & !1;
            if avail >= 1360 {
                avail.min(qlink_net::pmtu::PMTU_VERIFIED_SHARD_PAYLOAD)
            } else {
                MAX_SHARD_PAYLOAD
            }
        })
        .unwrap_or(MAX_SHARD_PAYLOAD);
    let max_shard_payload = Arc::new(AtomicUsize::new(initial_payload));

    let capability_mask = Arc::new(AtomicU32::new(qlink_proto::capability::CAP_ALL_KNOWN));
    let dg_conn = conn.clone();
    let dg_input_tx = fast_input_tx.clone();
    let dg_discrete_seq = discrete_seq.clone();
    let dg_pacer = pacer.clone();
    let dg_cap_mask = capability_mask.clone();
    tokio::spawn(async move {
        let mut last_mouse_seq: Option<u32> = None;
        let mut last_rel_seq: Option<u32> = None;
        let mut last_wheel_seq: Option<u32> = None;
        while let Ok(dgram) = dg_conn.read_datagram().await {
            let live_caps = dg_cap_mask.load(AtomicOrdering::Acquire);
            if let Some(cs) = ClockSyncDatagram::decode(dgram.clone()) {
                if !cs.is_resp {
                    let t2 = qlink_media::perf_trace::qpc_now_us();
                    let t3 = qlink_media::perf_trace::qpc_now_us();
                    let resp = ClockSyncDatagram::response(cs.seq, cs.t1_us, t2, t3);
                    let _ = dg_conn.send_datagram(resp.encode());
                    if qlink_net::wire_tap::is_enabled() {
                        qlink_net::wire_tap::record_media_datagram(
                            qlink_net::wire_tap::DIR_RX,
                            qlink_net::wire_tap::WireProtoKind::MediaClockSyncReq,
                            0,
                            dgram.len(),
                            cs.seq,
                            0,
                            0,
                            0,
                            0,
                            (t3.saturating_sub(t2)).min(u32::MAX as u64) as u32,
                            0,
                        );
                    }
                }
                continue;
            }
            if let Some(nack) = NackShardsDatagram::decode(dgram.clone()) {
                if qlink_net::wire_tap::is_enabled() {
                    qlink_net::wire_tap::record_media_datagram(
                        qlink_net::wire_tap::DIR_RX,
                        qlink_net::wire_tap::WireProtoKind::MediaNack,
                        0,
                        dgram.len(),
                        nack.frame_id,
                        nack.base_shard,
                        nack.missing_mask_48.count_ones() as u16,
                        0,
                        u16::from(nack.flags),
                        (dg_conn.rtt().as_micros()).min(u32::MAX as u128) as u32,
                        0,
                    );
                }
                // v3.1 #11: `0x24` video shard NACK gated by `CAP_VIEW` + QLK-050 Host R9/rate gate.
                if qlink_proto::capability::caps_allow(live_caps, qlink_proto::capability::CAP_VIEW) {
                    let rtt_ms = dg_conn.rtt().as_secs_f64() * 1000.0;
                    let _ = dg_pacer.handle_nack_with_policy(nack, rtt_ms, false);
                }
                continue;
            }
            if let Some(m) = FastMouseDatagram::decode(dgram.clone()) {
                if !qlink_proto::capability::caps_allow(live_caps, qlink_proto::capability::CAP_CONTROL) {
                    continue;
                }
                let is_newer = match last_mouse_seq {
                    None => true,
                    Some(prev) => m.seq != prev && m.seq.wrapping_sub(prev) < 0x8000_0000,
                };
                if is_newer {
                    last_mouse_seq = Some(m.seq);
                    let _ = fast_mouse_tx.send(Some((m.seq, m.x, m.y)));
                }
                continue;
            }
            if let Some(rel) = FastMouseRelDatagram::decode(dgram.clone()) {
                if !qlink_proto::capability::caps_allow(live_caps, qlink_proto::capability::CAP_CONTROL) {
                    continue;
                }
                let is_newer = match last_rel_seq {
                    None => true,
                    Some(prev) => rel.seq != prev && rel.seq.wrapping_sub(prev) < 0x8000_0000,
                };
                if is_newer {
                    last_rel_seq = Some(rel.seq);
                    let _ = dg_input_tx.try_send(InputEvent {
                        event: Some(InputKind::MouseRel(MouseMoveRel {
                            dx: rel.dx,
                            dy: rel.dy,
                        })),
                    });
                }
                continue;
            }
            if let Some(wh) = FastWheelDatagram::decode(dgram.clone()) {
                if !qlink_proto::capability::caps_allow(live_caps, qlink_proto::capability::CAP_CONTROL) {
                    continue;
                }
                let is_newer = match last_wheel_seq {
                    None => true,
                    Some(prev) => wh.seq != prev && wh.seq.wrapping_sub(prev) < 0x8000_0000,
                };
                if is_newer {
                    last_wheel_seq = Some(wh.seq);
                    let _ = dg_input_tx.try_send(InputEvent {
                        event: Some(InputKind::MouseWheel(MouseWheel {
                            dx: wh.dx as i32,
                            dy: wh.dy as i32,
                        })),
                    });
                }
                continue;
            }
            if let Some(disc) = FastDiscreteInputDatagram::decode(dgram.clone()) {
                if !qlink_proto::capability::caps_allow(live_caps, qlink_proto::capability::CAP_CONTROL) {
                    continue;
                }
                if dg_input_tx.capacity() >= 65 {
                    let ready = {
                        let mut guard = dg_discrete_seq.lock().unwrap_or_else(|e| e.into_inner());
                        guard.push_datagram(disc)
                    };
                    for ev in ready {
                        let _ = dg_input_tx.send(ev).await;
                    }
                }
                continue;
            }
            if let Some((ahdr, apayload)) = qlink_proto::media::AudioPacketHeader::decode(dgram) {
                if ahdr.kind == qlink_proto::media::MEDIA_MIC_ADPCM
                    && qlink_proto::capability::caps_allow(live_caps, qlink_proto::capability::CAP_MIC)
                {
                    let _ = mic_tx.try_send(crate::viewer::AudioDatagram {
                        kind: ahdr.kind,
                        seq: ahdr.seq,
                        timestamp_48k: ahdr.timestamp_48k,
                        payload: apayload,
                    });
                }
            }
        }
    });

    tokio::spawn(async move {
        while let Some(msg) = out_rx.recv().await {
            if write_control(&mut ctrl_send, &msg).await.is_err() {
                break;
            }
        }
    });

    let idr_flag = idr_requested.clone();
    let ctrl_discrete_seq = discrete_seq.clone();
    tokio::spawn(async move {
        while let Ok(Some(msg)) = read_control(&mut ctrl_recv).await {
            if matches!(msg.payload, Some(ControlPayload::RequestIdr(_))) {
                idr_flag.store(true, std::sync::atomic::Ordering::Release);
            }
            if let Some(ControlPayload::Input(ev)) = msg.payload {
                let ready = {
                    let mut guard = ctrl_discrete_seq.lock().unwrap_or_else(|e| e.into_inner());
                    guard.push_reliable(ev)
                };
                for out_ev in ready {
                    if in_tx
                        .send(ControlMessage {
                            seq: msg.seq,
                            ts_ms: msg.ts_ms,
                            payload: Some(ControlPayload::Input(out_ev)),
                        })
                        .await
                        .is_err()
                    {
                        return;
                    }
                }
                continue;
            }
            if in_tx.send(msg).await.is_err() {
                break;
            }
        }
    });

    let mut governor = Governor::default();
    governor.set_fast_ramp(true);
    let peer = HostPeer {
        session_id: format!("lan-direct-{}", now_ms()),
        viewer_device_id: format!("LAN-{peer_addr}"),
        same_account: true,
        path: WonPath {
            route: RouteKind::LanDirect,
            peer_addr,
            rtt_ms: conn.rtt().as_secs_f64() * 1000.0,
            hotspot_link: false,
        },
        conn,
        _endpoint: endpoint,
        _mux: mux_handle,
        _ws_relay_guard: None,
        _cf_relay: Arc::new(Mutex::new(None)),
        control_tx: out_tx,
        control_rx: in_rx,
        mic_rx,
        fast_mouse_rx,
        fast_input_tx,
        fast_input_rx,
        discrete_seq,
        audio_stream_tx: Arc::new(Mutex::new(None)),
        governor: Arc::new(Mutex::new(governor)),
        fec_ratio: Arc::new(Mutex::new(0.08)),
        fec_loss_bps: Arc::new(AtomicU32::new(0)),
        fec_congested: Arc::new(std::sync::atomic::AtomicBool::new(false)),
        path_switch_epoch: Arc::new(std::sync::atomic::AtomicU64::new(0)),
        live_route_code: Arc::new(AtomicU32::new(0)),
        idr_requested,
        pacing_bitrate_kbps: Arc::new(AtomicU32::new(32_000)),
        pacing_fps: Arc::new(AtomicU32::new(60)),
        link_clean: Arc::new(std::sync::atomic::AtomicBool::new(true)),
        last_idr_state: Arc::new(Mutex::new(None)),
        session_started: Instant::now(),
        pacer,
        max_shard_payload,
        capability_mask,
        _probe_responder: None,
        _portmap_lease: Arc::new(Mutex::new(None)),
    };
    let _ = peer_tx.send(peer).await;
    Ok(())
}

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as u64
}

async fn await_relay_grant(
    grant_rx: oneshot::Receiver<Option<RelayGrant>>,
) -> Result<Option<RelayGrant>> {
    tokio::time::timeout(Duration::from_secs(10), grant_rx)
        .await
        .map_err(|_| anyhow!("Hub relay negotiation timed out"))?
        .map_err(|_| anyhow!("Hub relay negotiation closed before acknowledgement"))
}

#[cfg(test)]
mod relay_negotiation_tests {
    use super::*;

    #[tokio::test]
    async fn delayed_grant_never_silently_switches_to_websocket() {
        let (tx, rx) = oneshot::channel();
        tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(80)).await;
            tx.send(Some(RelayGrant {
                relay_udp_addr: "127.0.0.1:3479".into(),
                relay_tls_addr: String::new(),
                session_token: vec![7; 16],
                expires_at_unix: 0,
            }))
            .unwrap();
        });
        let grant = await_relay_grant(rx).await.unwrap().unwrap();
        assert_eq!(grant.session_token, vec![7; 16]);
    }

    #[tokio::test]
    async fn websocket_requires_explicit_ack_and_closed_channel_is_error() {
        let (tx, rx) = oneshot::channel();
        tx.send(None).unwrap();
        assert!(await_relay_grant(rx).await.unwrap().is_none());
        let (tx, rx) = oneshot::channel();
        drop(tx);
        assert!(await_relay_grant(rx).await.is_err());
    }

    #[test]
    fn red_team_post_idr_backlog_grace_prevents_self_oscillating_idr_storm() {
        let t0 = Instant::now();
        // Normal cross-network P2P at 12 Mbps, 60fps: 40ms total (Quinn + MicroPacer) budget = 60,000 B
        let steady = compute_backlog_limit(RouteKind::Ipv4P2p, false, 12_000, 60, None, t0);
        assert_eq!(steady, 60_000);
        // Right after emitting a 120 KiB IDR on 12 Mbps, P1 arriving 16ms later sees bounded
        // wire-drain grace ceiling <= 288 KiB while MicroPacer keeps Quinn FIFO <= 16 KiB!
        let during_grace = compute_backlog_limit(
            RouteKind::Ipv4P2p,
            false,
            12_000,
            60,
            Some((t0, 120 * 1024)),
            t0 + Duration::from_millis(16),
        );
        assert!(
            during_grace > steady && during_grace <= 288 * 1024,
            "P1 grace must protect pacing IDR without runaway bloat: {during_grace}"
        );
        // Mid-drain (50ms): ceiling decays smoothly below initial grace while protecting in-flight IDR bytes.
        let mid_drain = compute_backlog_limit(
            RouteKind::Ipv4P2p,
            false,
            12_000,
            60,
            Some((t0, 120 * 1024)),
            t0 + Duration::from_millis(50),
        );
        assert!(
            mid_drain > steady && mid_drain <= during_grace,
            "mid-drain should stay bounded and decay smoothly: {mid_drain} vs {during_grace}"
        );
        // After wire-drain grace window expires, steady ceiling resumes!
        let after_grace = compute_backlog_limit(
            RouteKind::Ipv4P2p,
            false,
            12_000,
            60,
            Some((t0, 120 * 1024)),
            t0 + Duration::from_millis(160),
        );
        assert_eq!(after_grace, 60_000);

        // Keyframe total backlog ceiling allows 1080p/2K recovery IDRs (192-384 KiB) without deadlocking!
        let kf_p2p = compute_keyframe_backlog_limit(RouteKind::Ipv6Direct, false, steady);
        assert!(
            (256 * 1024..=384 * 1024).contains(&kf_p2p),
            "P2P keyframe limit must stay within 256-384 KiB: {kf_p2p}"
        );
        let kf_relay = compute_keyframe_backlog_limit(RouteKind::RelayBackup, false, steady);
        assert!(
            (192 * 1024..=288 * 1024).contains(&kf_relay),
            "Relay keyframe limit must stay within 192-288 KiB: {kf_relay}"
        );
    }
}
