//! P4: Decoupled E2EE BGP Assist Side-Channel (`MAGIC_ASSIST = 0x06`).
//!
//! Mirrors ONLY tiny critical flows — Input (`0x23..0x27`), Opus Audio (`0x20`/`0x28`),
//! Selective Shard NACK (`0x24`), and Emergency IDR — over the Hub's multi-line BGP UDP
//! endpoint (`3479/UDP`) when a Direct P2P link experiences cross-ISP loss/jitter or
//! cellular roaming.
//!
//! Design guarantees:
//! 1. **Zero QUIC CC/RTT pollution**: travels outside `quinn` so Direct P2P video congestion
//!    control & loss detection stay 100% pure.
//! 2. **Full E2EE with 0 extra RTT**: derives directional keys from QUIC TLS 1.3 exporter
//!    (`export_keying_material`), encrypted with BLAKE3-XOF + 16-byte BLAKE3 keyed MAC
//!    (Encrypt-then-MAC) + 64-packet anti-replay window. Hub never sees plaintext.
//! 3. **Zero cost on clean links**: hysteresis state machine activates on >=2% loss or +25ms
//!    RTT spike and auto-sleeps to `0 bps` after 10s of clean Direct P2P.

use qlink_net::mux::{MuxHandle, PhysicalTarget};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

pub const ASSIST_TYPE_DATAGRAM: u8 = 0x01;
pub const ASSIST_TYPE_IDR: u8 = 0x02;
pub const ASSIST_TYPE_STATE_HINT: u8 = 0x03;

const ASSIST_HEADER_LEN: usize = 8 + 1; // seq(8B BE) + kind(1B)
const ASSIST_TAG_LEN: usize = 16;
const ASSIST_MAX_PLAINTEXT: usize = 1280;

pub fn bgp_assist_enabled_by_env() -> bool {
    std::env::var("QLINK_ENABLE_BGP_ASSIST")
        .ok()
        .map(|v| !matches!(v.trim().to_ascii_lowercase().as_str(), "0" | "false" | "off"))
        .unwrap_or(true)
}

#[derive(Clone, Copy)]
struct DirectionKeys {
    enc_key: [u8; 32],
    mac_key: [u8; 32],
}

impl DirectionKeys {
    fn derive(master: &[u8; 32], dir_label: &str) -> Self {
        let mut enc_in = [0u8; 40];
        enc_in[..32].copy_from_slice(master);
        enc_in[32..].copy_from_slice(b"enc-xof!");
        let enc_ctx = format!("qlink-p4-assist-enc-{dir_label}");
        let enc_key = blake3::derive_key(&enc_ctx, &enc_in);

        let mut mac_in = [0u8; 40];
        mac_in[..32].copy_from_slice(master);
        mac_in[32..].copy_from_slice(b"mac-tag!");
        let mac_ctx = format!("qlink-p4-assist-mac-{dir_label}");
        let mac_key = blake3::derive_key(&mac_ctx, &mac_in);
        Self { enc_key, mac_key }
    }
}

struct ReplayWindow {
    initialized: bool,
    max_seq: u64,
    bitmap: u64,
}

impl ReplayWindow {
    fn new() -> Self {
        Self {
            initialized: false,
            max_seq: 0,
            bitmap: 0,
        }
    }

    fn check_and_accept(&mut self, seq: u64) -> bool {
        if seq == 0 {
            return false;
        }
        if !self.initialized {
            self.initialized = true;
            self.max_seq = seq;
            self.bitmap = 1;
            return true;
        }
        if seq > self.max_seq {
            let shift = seq - self.max_seq;
            if shift >= 64 {
                self.bitmap = 1;
            } else {
                self.bitmap = (self.bitmap << shift) | 1;
            }
            self.max_seq = seq;
            return true;
        }
        let delta = self.max_seq - seq;
        if delta >= 64 {
            return false;
        }
        let bit = 1u64 << delta;
        if (self.bitmap & bit) != 0 {
            return false;
        }
        self.bitmap |= bit;
        true
    }
}

/// Strict 1 Mbps (125 KiB/s) wire bandwidth cap for `0x06` BGP Assist side-channel.
const ASSIST_MAX_BYTES_PER_SEC: f64 = 125_000.0;
const ASSIST_BUCKET_BURST_BYTES: f64 = 32_768.0;

struct GuardState {
    min_rtt_ms: f32,
    bad_streak: u32,
    clean_streak: u32,
    force_until: Option<Instant>,
    peer_requested_until: Option<Instant>,
    budget_tokens: f64,
    budget_last_refill: Instant,
}

/// Shared, cheaply cloneable E2EE BGP Assist channel attached to a live `ViewerSession` or `HostPeer`.
#[derive(Clone)]
pub struct BgpAssistChannel {
    mux: MuxHandle,
    tx_keys: DirectionKeys,
    rx_keys: DirectionKeys,
    tx_seq: Arc<AtomicU64>,
    replay: Arc<Mutex<ReplayWindow>>,
    active: Arc<AtomicBool>,
    enabled: Arc<AtomicBool>,
    is_lan: bool,
    guard: Arc<Mutex<GuardState>>,
}

impl BgpAssistChannel {
    /// Derives E2EE keys directly from the active QUIC TLS 1.3 session (`0` extra handshake RTT).
    /// `user_opt_in`: must be `true` on Viewer ONLY when the user explicitly turned on the
    /// "中转优化辅助" toggle (otherwise after Direct P2P is established, 0 bytes go to Aliyun).
    pub fn from_quic_connection(
        conn: &quinn::Connection,
        session_id: &str,
        is_viewer: bool,
        mux: MuxHandle,
        is_lan: bool,
        user_opt_in: bool,
    ) -> Option<Self> {
        let mut master = [0u8; 32];
        conn.export_keying_material(&mut master, b"qlink-bgp-assist-v1", session_id.as_bytes())
            .ok()?;
        Some(Self::from_master_key(master, is_viewer, mux, is_lan, user_opt_in))
    }

    pub fn from_master_key(
        master: [u8; 32],
        is_viewer: bool,
        mux: MuxHandle,
        is_lan: bool,
        user_opt_in: bool,
    ) -> Self {
        let (tx_dir, rx_dir) = if is_viewer {
            ("v2h", "h2v")
        } else {
            ("h2v", "v2h")
        };
        let enabled = user_opt_in && bgp_assist_enabled_by_env() && !is_lan;
        Self {
            mux,
            tx_keys: DirectionKeys::derive(&master, tx_dir),
            rx_keys: DirectionKeys::derive(&master, rx_dir),
            tx_seq: Arc::new(AtomicU64::new(1)),
            replay: Arc::new(Mutex::new(ReplayWindow::new())),
            active: Arc::new(AtomicBool::new(false)),
            enabled: Arc::new(AtomicBool::new(enabled)),
            is_lan,
            guard: Arc::new(Mutex::new(GuardState {
                min_rtt_ms: 0.0,
                bad_streak: 0,
                clean_streak: 0,
                force_until: None,
                peer_requested_until: None,
                budget_tokens: ASSIST_BUCKET_BURST_BYTES,
                budget_last_refill: Instant::now(),
            })),
        }
    }

    /// Live hot-toggle for "使用中转改善网络" (`0x06` side-channel) with 0ms session disruption.
    pub fn set_user_opt_in(&self, opt_in: bool) {
        let next_enabled = opt_in && bgp_assist_enabled_by_env() && !self.is_lan;
        self.enabled.store(next_enabled, Ordering::Release);
        if !next_enabled {
            let was_active = self.active.swap(false, Ordering::AcqRel);
            if let Ok(mut g) = self.guard.lock() {
                g.bad_streak = 0;
                g.clean_streak = 0;
                g.force_until = None;
                g.peer_requested_until = None;
            }
            if was_active {
                let _ = self.send_frame(ASSIST_TYPE_STATE_HINT, &[0]);
            }
        }
    }

    #[inline]
    pub fn is_user_opted_in(&self) -> bool {
        self.enabled.load(Ordering::Acquire)
    }

    /// True ONLY when BGP Assist is armed, active, and the primary session is currently on Direct P2P
    /// (never duplicates packets when already routing full QUIC over Relay or on clean LAN!).
    pub fn is_active(&self) -> bool {
        if !self.enabled.load(Ordering::Acquire)
            || self.is_lan
            || !self.active.load(Ordering::Relaxed)
        {
            return false;
        }
        match self.mux.alias_snapshot() {
            Some(alias) => matches!(alias.active, PhysicalTarget::Direct(_)),
            None => false,
        }
    }

    /// Evaluates one 200ms telemetry tick (called by Viewer) and returns `Some(new_state)` on transition.
    pub fn update_telemetry(&self, transport_loss_pct: f32, rtt_ms: f32) -> Option<bool> {
        if !self.enabled.load(Ordering::Acquire) || self.is_lan {
            return None;
        }
        let now = Instant::now();
        let mut g = self.guard.lock().unwrap_or_else(|e| e.into_inner());
        if rtt_ms > 0.5 && (g.min_rtt_ms == 0.0 || rtt_ms < g.min_rtt_ms) {
            g.min_rtt_ms = rtt_ms;
        } else if rtt_ms > 0.5 {
            // Gently drift min_rtt upward over long sessions in case routing changed permanently
            g.min_rtt_ms = g.min_rtt_ms * 0.998 + rtt_ms * 0.002;
        }
        let rtt_spike = g.min_rtt_ms > 0.5 && rtt_ms >= 35.0 && (rtt_ms - g.min_rtt_ms) >= 25.0;
        let degraded = transport_loss_pct >= 2.0 || rtt_spike;
        let clean = transport_loss_pct < 1.5 && (g.min_rtt_ms == 0.0 || (rtt_ms - g.min_rtt_ms) <= 20.0);
        let forced = g.force_until.is_some_and(|dl| now < dl);
        let peer_req = g.peer_requested_until.is_some_and(|dl| now < dl);

        if degraded {
            g.bad_streak = g.bad_streak.saturating_add(1);
            g.clean_streak = 0;
        } else if clean {
            g.bad_streak = 0;
            g.clean_streak = g.clean_streak.saturating_add(1);
        } else {
            g.bad_streak = 0;
            g.clean_streak = 0;
        }

        let prev = self.active.load(Ordering::Relaxed);
        let next = if forced || peer_req || g.bad_streak >= 2 {
            true
        } else if prev && g.clean_streak >= 20 {
            // 20 x 200ms = 4s continuous clean P2P -> sleep back to 0 bps promptly
            false
        } else {
            prev
        };
        drop(g);

        if next != prev {
            self.active.store(next, Ordering::Release);
            let _ = self.send_state_hint(next);
            tracing::info!(
                active = next,
                loss_pct = transport_loss_pct,
                rtt_ms,
                "P4 BGP Assist side-channel state transitioned"
            );
            return Some(next);
        }
        None
    }

    /// Forces BGP Assist ON for `dur` (e.g. during Wi-Fi <-> 5G roaming transition).
    pub fn force_activate_for(&self, dur: Duration) {
        if !self.enabled.load(Ordering::Acquire) || self.is_lan {
            return;
        }
        let mut g = self.guard.lock().unwrap_or_else(|e| e.into_inner());
        g.force_until = Some(Instant::now() + dur);
        g.clean_streak = 0;
        drop(g);
        let prev = self.active.swap(true, Ordering::AcqRel);
        if !prev {
            let _ = self.send_state_hint(true);
        }
    }

    /// Applies an inbound peer activation hint (so Host mirrors Opus audio when Viewer sees loss).
    pub fn apply_peer_state_hint(&self, active: bool) {
        if !self.enabled.load(Ordering::Acquire) || self.is_lan {
            return;
        }
        let mut g = self.guard.lock().unwrap_or_else(|e| e.into_inner());
        if active {
            // Lease expires automatically in 25s if peer disconnects/stops refreshing
            g.peer_requested_until = Some(Instant::now() + Duration::from_secs(25));
            g.clean_streak = 0;
            self.active.store(true, Ordering::Release);
        } else {
            g.peer_requested_until = None;
            let forced = g.force_until.is_some_and(|dl| Instant::now() < dl);
            if !forced {
                self.active.store(false, Ordering::Release);
            }
        }
    }

    /// Refreshes expiry check on the Host side (e.g. before mirroring audio).
    pub fn check_peer_lease_alive(&self) -> bool {
        if !self.is_active() {
            return false;
        }
        let g = self.guard.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(dl) = g.peer_requested_until {
            if Instant::now() >= dl && g.force_until.is_none_or(|f| Instant::now() >= f) {
                drop(g);
                self.active.store(false, Ordering::Release);
                return false;
            }
        }
        true
    }

    /// Mirrors a critical small Qlink datagram (`0x20`/`0x23..0x27`/`0x24`) over `0x06` if active.
    pub fn mirror_datagram_if_active(&self, raw_dgram: &[u8]) -> bool {
        if !self.check_peer_lease_alive() {
            return false;
        }
        self.send_frame(ASSIST_TYPE_DATAGRAM, raw_dgram)
    }

    /// Mirrors an emergency IDR request over `0x06` if active.
    pub fn mirror_idr_if_active(&self, last_frame_id: u32) -> bool {
        if !self.is_active() {
            return false;
        }
        self.send_frame(ASSIST_TYPE_IDR, &last_frame_id.to_be_bytes())
    }

    /// Phase C (Node C2): Mirrors a 14B `0x24` `NACK_FLAG_INVALIDATE_LTR` over `0x06` if active.
    pub fn mirror_ltr_invalidate_if_active(&self, frame_id: u32) -> bool {
        let encoded = qlink_proto::media::NackShardsDatagram::for_ltr_invalidate(frame_id).encode();
        self.mirror_datagram_if_active(&encoded)
    }

    fn send_state_hint(&self, active: bool) -> bool {
        if !self.enabled.load(Ordering::Acquire) || self.is_lan {
            return false;
        }
        self.send_frame(ASSIST_TYPE_STATE_HINT, &[if active { 1 } else { 0 }])
    }

    fn send_frame(&self, kind: u8, plaintext: &[u8]) -> bool {
        let Some(sealed) = self.seal(kind, plaintext) else {
            return false;
        };
        // Enforce strict 1 Mbps (125 KiB/s) token-bucket cap on assist media/datagram traffic
        // (tiny control hints & IDR signals are always allowed).
        if kind != ASSIST_TYPE_STATE_HINT && kind != ASSIST_TYPE_IDR {
            let cost = sealed.len() as f64;
            if let Ok(mut g) = self.guard.lock() {
                let now = Instant::now();
                let dt = now.saturating_duration_since(g.budget_last_refill).as_secs_f64();
                g.budget_last_refill = now;
                g.budget_tokens = (g.budget_tokens + dt * ASSIST_MAX_BYTES_PER_SEC)
                    .min(ASSIST_BUCKET_BURST_BYTES);
                if g.budget_tokens < cost {
                    return false;
                }
                g.budget_tokens -= cost;
            }
        }
        self.mux.try_send_assist_datagram(&sealed)
    }

    pub fn seal(&self, kind: u8, plaintext: &[u8]) -> Option<Vec<u8>> {
        if plaintext.len() > ASSIST_MAX_PLAINTEXT {
            return None;
        }
        let seq = self.tx_seq.fetch_add(1, Ordering::Relaxed);
        let seq_bytes = seq.to_be_bytes();

        let mut out = Vec::with_capacity(ASSIST_HEADER_LEN + plaintext.len() + ASSIST_TAG_LEN);
        out.extend_from_slice(&seq_bytes);
        out.push(kind);

        // Encrypt via BLAKE3 keyed XOF keystream unique per (tx_enc_key, seq, kind)
        let mut xof = blake3::Hasher::new_keyed(&self.tx_keys.enc_key);
        xof.update(&seq_bytes);
        xof.update(&[kind]);
        let mut reader = xof.finalize_xof();
        let mut ks = vec![0u8; plaintext.len()];
        reader.fill(&mut ks);
        for (p, k) in plaintext.iter().zip(ks.iter()) {
            out.push(p ^ k);
        }

        // Authenticate header + ciphertext (Encrypt-then-MAC)
        let mut mac = blake3::Hasher::new_keyed(&self.tx_keys.mac_key);
        mac.update(&out);
        let tag = mac.finalize();
        out.extend_from_slice(&tag.as_bytes()[..ASSIST_TAG_LEN]);
        Some(out)
    }

    /// Authenticates, anti-replay checks, and decrypts an inbound `0x06` assist payload.
    pub fn open(&self, wire: &[u8]) -> Option<(u8, Vec<u8>)> {
        if wire.len() < ASSIST_HEADER_LEN + ASSIST_TAG_LEN {
            return None;
        }
        let body_len = wire.len() - ASSIST_TAG_LEN;
        let body = &wire[..body_len];
        let recv_tag = &wire[body_len..];

        // Verify MAC before touching replay state or decrypting
        let mut mac = blake3::Hasher::new_keyed(&self.rx_keys.mac_key);
        mac.update(body);
        let expected = mac.finalize();
        let mut diff = 0u8;
        for (a, b) in expected.as_bytes()[..ASSIST_TAG_LEN].iter().zip(recv_tag.iter()) {
            diff |= a ^ b;
        }
        if diff != 0 {
            return None;
        }

        let seq = u64::from_be_bytes(body[0..8].try_into().ok()?);
        let kind = body[8];
        let ct = &body[ASSIST_HEADER_LEN..];

        {
            let mut replay = self.replay.lock().unwrap_or_else(|e| e.into_inner());
            if !replay.check_and_accept(seq) {
                return None;
            }
        }

        let mut xof = blake3::Hasher::new_keyed(&self.rx_keys.enc_key);
        xof.update(&body[0..8]);
        xof.update(&[kind]);
        let mut reader = xof.finalize_xof();
        let mut ks = vec![0u8; ct.len()];
        reader.fill(&mut ks);
        let pt: Vec<u8> = ct.iter().zip(ks.iter()).map(|(c, k)| c ^ k).collect();
        Some((kind, pt))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use qlink_net::mux::bind_mux_socket;

    #[tokio::test]
    async fn aead_roundtrip_rejects_tamper_and_replay() {
        let (_ms1, mux1, _ch1) = bind_mux_socket(0).unwrap();
        let (_ms2, mux2, _ch2) = bind_mux_socket(0).unwrap();
        let master = [0x42u8; 32];
        let viewer = BgpAssistChannel::from_master_key(master, true, mux1, false, true);
        let host = BgpAssistChannel::from_master_key(master, false, mux2, false, true);

        let sealed = viewer.seal(ASSIST_TYPE_DATAGRAM, b"hello-nack-0x24").unwrap();
        // Ciphertext must not contain plaintext
        assert!(!sealed.windows(10).any(|w| w == b"hello-nack"));
        // Reflection back to sender must fail (directional keys)
        assert!(viewer.open(&sealed).is_none());
        // Tampered byte must fail MAC check
        let mut tampered = sealed.clone();
        tampered[10] ^= 0x01;
        assert!(host.open(&tampered).is_none());
        // Authentic decrypt succeeds once
        let (kind, pt) = host.open(&sealed).unwrap();
        assert_eq!(kind, ASSIST_TYPE_DATAGRAM);
        assert_eq!(pt, b"hello-nack-0x24");
        // Replay of exact same packet must be rejected
        assert!(host.open(&sealed).is_none());
    }

    #[tokio::test]
    async fn hysteresis_activates_on_loss_and_sleeps_on_clean_link() {
        let (_ms, mux, _ch) = bind_mux_socket(0).unwrap();
        let ch = BgpAssistChannel::from_master_key([0x11u8; 32], true, mux, false, true);
        // Single loss tick does not flap immediately
        assert_eq!(ch.update_telemetry(3.5, 40.0), None);
        // Second consecutive loss tick activates
        assert_eq!(ch.update_telemetry(3.0, 42.0), Some(true));
        // 19 clean ticks keep it warm (hysteresis)
        for _ in 0..19 {
            assert_eq!(ch.update_telemetry(0.0, 40.0), None);
        }
        // 20th clean tick (4s) puts it back to sleep (0 bps)
        assert_eq!(ch.update_telemetry(0.0, 40.0), Some(false));
    }

    #[tokio::test]
    async fn opt_out_never_activates_bgp_assist() {
        let (_ms, mux, _ch) = bind_mux_socket(0).unwrap();
        let ch = BgpAssistChannel::from_master_key([0x22u8; 32], true, mux, false, false);
        assert_eq!(ch.update_telemetry(10.0, 180.0), None);
        assert_eq!(ch.update_telemetry(10.0, 220.0), None);
        ch.force_activate_for(Duration::from_secs(5));
        ch.apply_peer_state_hint(true);
        assert!(!ch.is_active(), "BGP Assist MUST stay inactive when user did not opt in");
    }

    #[tokio::test]
    async fn ltr_invalidate_nack_mirrors_and_roundtrips_over_assist() {
        let (_ms1, mux1, _ch1) = bind_mux_socket(0).unwrap();
        let (_ms2, mux2, _ch2) = bind_mux_socket(0).unwrap();
        let master = [0x77u8; 32];
        let viewer = BgpAssistChannel::from_master_key(master, true, mux1, false, true);
        let host = BgpAssistChannel::from_master_key(master, false, mux2, false, true);

        let nack_wire =
            qlink_proto::media::NackShardsDatagram::for_ltr_invalidate(515).encode();
        let sealed = viewer.seal(ASSIST_TYPE_DATAGRAM, &nack_wire).unwrap();
        let (kind, pt) = host.open(&sealed).unwrap();
        assert_eq!(kind, ASSIST_TYPE_DATAGRAM);
        let dec = qlink_proto::media::NackShardsDatagram::decode(bytes::Bytes::from(pt)).unwrap();
        assert!(dec.is_ltr_invalidate());
        assert_eq!(dec.frame_id, 515);
    }

    #[tokio::test]
    async fn bgp_assist_hot_toggle_disables_and_reenables_live() {
        let (_ms, mux, _ch) = bind_mux_socket(0).unwrap();
        let ch = BgpAssistChannel::from_master_key([0x33u8; 32], true, mux, false, false);
        assert!(!ch.is_user_opted_in());
        assert_eq!(ch.update_telemetry(4.0, 60.0), None);
        // Live hot-enable ON
        ch.set_user_opt_in(true);
        assert!(ch.is_user_opted_in());
        assert_eq!(ch.update_telemetry(4.0, 60.0), None);
        assert_eq!(ch.update_telemetry(4.0, 65.0), Some(true));
        // Live hot-disable OFF immediately clears active state
        ch.set_user_opt_in(false);
        assert!(!ch.is_user_opted_in());
        assert!(!ch.is_active());
    }

    #[tokio::test]
    async fn bgp_assist_enforces_1mbps_token_bucket_cap() {
        let sink = tokio::net::UdpSocket::bind("127.0.0.1:0").await.unwrap();
        let relay_addr = sink.local_addr().unwrap();
        let (_ms, mux, _ch) = bind_mux_socket(0).unwrap();
        let relay = qlink_net::mux::RelayRoute {
            server_addr: relay_addr,
            session_token: [0xAB; 16],
            virtual_peer: qlink_net::mux::RELAY_VIRTUAL_PEER_V4,
        };
        mux.set_relay_route(Some(relay.clone()));
        mux.set_logical_peer_alias(
            relay_addr,
            qlink_net::mux::PhysicalTarget::Direct(relay_addr),
            Some(relay),
        );
        let ch = BgpAssistChannel::from_master_key([0x55u8; 32], true, mux.clone(), false, true);
        let _ = mux.send_raw_on_relay_socket(&[0u8], relay_addr).await;
        // Bursting 64 x 1000B (~64 KiB) instantaneously must be throttled by the <=1 Mbps bucket!
        let payload = vec![0x42u8; 1000];
        let mut sent = 0usize;
        for _ in 0..64 {
            if ch.send_frame(ASSIST_TYPE_DATAGRAM, &payload) {
                sent += 1;
            }
        }
        assert!(
            sent > 0 && sent <= 34,
            "1 Mbps / 32 KiB burst bucket must throttle instant burst, got {sent} packets"
        );
    }
}
