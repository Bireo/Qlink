//! Node C1 Black-Box Acceptance, Concurrency Preemption & Live Kill-Switch Gate Suite.
//!
//! Validates observable Node C1 guarantees without touching product source code:
//! 1. Real QUIC `qlink/2` (`MediaFriendlyCc`) + `qlink-bulk/2` (`LedbatPlusPlus`) concurrent
//!    large-file transfer over a shared constrained-bandwidth bottleneck coordinated by
//!    `LinkCoordinator` (`10/20 ms` DirectP2p, `4/8 ms` LAN, `B_bulk = max(B_min, C_hat - 1.15 * R_media)`):
//!    interactive video one-way queuing delay increment stays `< 10 ms` (LAN `< 4 ms`), and bulk
//!    yields immediately when media bitrate surges.
//! 2. 25-50 ms high-frequency delay-gradient feedback (`DelayGradientEstimator` + real E2EE
//!    `HostPeer`/`ViewerSession` `TelemetryFeedback`) & `NetSqc` asymmetric fast backoff (`<= 50 ms`,
//!    no `1500 ms` cooling stall).
//! 3. `PathMigrationController::on_path_transition_reset` on `UdpRelay <-> Direct` transitions:
//!    bumps `MediaCcBridge::epoch` & `MuxHandle::path_epoch`, refreshes GSO segments (`1` on Relay/
//!    dual-send, restored on Direct), and resets `DelayGradientEstimator` / `NetSqc` / `LinkCoordinator`.
//! 4. In-process live Kill-Switch toggling (`QLINK_DISABLE_SINGLE_LOOP_CC`,
//!    `QLINK_DISABLE_BULK_LEDBAT` `"0" -> "1" -> "0"`) plus static check against `OnceLock`/`LazyLock`.

#[path = "support/pacing_receipts.rs"]
mod pacing_receipts;

use bytes::Bytes;
use qlink_core::host::{run_host_agent, HostAgentConfig};
use qlink_core::viewer::{ViewerConnectOptions, ViewerSession};
use qlink_core::{DeviceIdentity, FrameMeta};
use qlink_hub::security::{RateQuota, SecurityConfig};
use qlink_hub::{start_hub_with_security, HubArgs};
use qlink_media::link_coordinator::{
    is_bulk_ledbat_disabled as lc_bulk_disabled, residual_bulk_budget_kbps, LinkCoordinator,
    RouteBudgetKind,
};
use qlink_media::pacer::MicroPacer;
use qlink_media::sqc::{
    is_single_loop_cc_disabled as sqc_single_loop_disabled, DelayGradientSample, NetSqc,
    SqcRouteKind,
};
use qlink_media::telemetry::DelayGradientEstimator;
use qlink_media::tuning::TuningProfile;
use qlink_net::congestion_cc::{
    is_bulk_ledbat_disabled as cc_bulk_disabled, is_single_loop_cc_disabled as cc_single_loop_disabled,
    MediaCcBridge, LEDBAT_TARGET_QUEUE_MS,
};
use qlink_net::identity::{AckPathProfile, ALPN_QLINK_BULK_V2, ALPN_QLINK_V2};
use qlink_net::migration::{PathMigrationConfig, PathMigrationController};
use qlink_net::mux::{bind_mux_socket, PhysicalTarget, RelayRoute};
use qlink_proto::control::ControlPayload;
use std::collections::VecDeque;
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tokio::net::UdpSocket;
use tokio::sync::mpsc;

static ENV_MUTEX: Mutex<()> = Mutex::new(());

struct EnvGuard {
    key: &'static str,
    prev: Option<std::ffi::OsString>,
}

impl EnvGuard {
    fn set(key: &'static str, val: Option<&str>) -> Self {
        let prev = std::env::var_os(key);
        match val {
            Some(v) => unsafe { std::env::set_var(key, v) },
            None => unsafe { std::env::remove_var(key) },
        }
        Self { key, prev }
    }
}

impl Drop for EnvGuard {
    fn drop(&mut self) {
        match self.prev.take() {
            Some(v) => unsafe { std::env::set_var(self.key, v) },
            None => unsafe { std::env::remove_var(self.key) },
        }
    }
}

/// Non-spinning async sleep using Tokio's timer wheel (prevents 5-task CPU starvation).
async fn precise_sleep_until(deadline: Instant) {
    let now = Instant::now();
    if deadline > now {
        tokio::time::sleep(deadline.duration_since(now).max(Duration::from_millis(1))).await;
    }
}

#[cfg(windows)]
struct HiresFrameTimer {
    handle: isize,
}

#[cfg(windows)]
mod win_frame_timer {
    pub const CREATE_WAITABLE_TIMER_HIGH_RESOLUTION: u32 = 0x0000_0002;
    pub const TIMER_ALL_ACCESS: u32 = 0x001F_0003;
    pub const THREAD_PRIORITY_ABOVE_NORMAL: i32 = 1;
    pub const INFINITE: u32 = 0xFFFF_FFFF;

    #[link(name = "kernel32")]
    extern "system" {
        pub fn GetCurrentThread() -> isize;
        pub fn SetThreadPriority(h_thread: isize, n_priority: i32) -> i32;
        pub fn CreateWaitableTimerExW(
            lp_timer_attributes: *const core::ffi::c_void,
            lp_timer_name: *const u16,
            dw_flags: u32,
            dw_desired_access: u32,
        ) -> isize;
        pub fn SetWaitableTimer(
            h_timer: isize,
            lp_due_time: *const i64,
            l_period: i32,
            pfn_completion_routine: *const core::ffi::c_void,
            lp_arg_to_completion_routine: *const core::ffi::c_void,
            f_resume: i32,
        ) -> i32;
        pub fn WaitForSingleObject(h_handle: isize, dw_milliseconds: u32) -> u32;
        pub fn CloseHandle(h_object: isize) -> i32;
    }
}

#[cfg(windows)]
impl HiresFrameTimer {
    fn new() -> Self {
        unsafe {
            let _ = win_frame_timer::SetThreadPriority(
                win_frame_timer::GetCurrentThread(),
                win_frame_timer::THREAD_PRIORITY_ABOVE_NORMAL,
            );
            let handle = win_frame_timer::CreateWaitableTimerExW(
                core::ptr::null(),
                core::ptr::null(),
                win_frame_timer::CREATE_WAITABLE_TIMER_HIGH_RESOLUTION,
                win_frame_timer::TIMER_ALL_ACCESS,
            );
            Self { handle }
        }
    }

    fn sleep_until(&self, deadline: Instant) {
        let now = Instant::now();
        if deadline <= now {
            return;
        }
        let rem = deadline.duration_since(now);
        if self.handle != 0 {
            let due_100ns = -((rem.as_micros().max(1) as i64) * 10);
            let ok = unsafe {
                win_frame_timer::SetWaitableTimer(
                    self.handle,
                    &due_100ns,
                    0,
                    core::ptr::null(),
                    core::ptr::null(),
                    0,
                )
            };
            if ok != 0 {
                unsafe {
                    win_frame_timer::WaitForSingleObject(self.handle, win_frame_timer::INFINITE);
                }
                return;
            }
        }
        std::thread::sleep(rem);
    }
}

#[cfg(windows)]
impl Drop for HiresFrameTimer {
    fn drop(&mut self) {
        if self.handle != 0 {
            unsafe {
                win_frame_timer::CloseHandle(self.handle);
            }
            self.handle = 0;
        }
    }
}

#[cfg(not(windows))]
struct HiresFrameTimer;

#[cfg(not(windows))]
impl HiresFrameTimer {
    fn new() -> Self {
        Self
    }

    fn sleep_until(&self, deadline: Instant) {
        let now = Instant::now();
        if deadline > now {
            std::thread::sleep(deadline.duration_since(now));
        }
    }
}

/// Shared constrained-bandwidth bottleneck proxy forwarding UDP packets for BOTH `qlink/2` (media)
/// and `qlink-bulk/2` (bulk) through one serialized bottleneck queue, tracking per-packet one-way
/// queuing delay increment on the forward link.
struct BottleneckHandles {
    media_proxy_addr: SocketAddr,
    bulk_proxy_addr: SocketAddr,
    media_q_samples_ms: Arc<Mutex<Vec<f64>>>,
    latest_queue_ms_x1000: Arc<AtomicU64>,
    stop: Arc<AtomicBool>,
}

impl Drop for BottleneckHandles {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Release);
    }
}

async fn spawn_shared_bottleneck_proxy(
    cap_bps: u64,
    one_way_prop: Duration,
    media_dst: SocketAddr,
    bulk_dst: SocketAddr,
) -> BottleneckHandles {
    let media_front = Arc::new(UdpSocket::bind("127.0.0.1:0").await.unwrap());
    let bulk_front = Arc::new(UdpSocket::bind("127.0.0.1:0").await.unwrap());
    let media_back = Arc::new(UdpSocket::bind("127.0.0.1:0").await.unwrap());
    let bulk_back = Arc::new(UdpSocket::bind("127.0.0.1:0").await.unwrap());

    let media_proxy_addr = media_front.local_addr().unwrap();
    let bulk_proxy_addr = bulk_front.local_addr().unwrap();

    let media_client_addr = Arc::new(Mutex::new(None::<SocketAddr>));
    let bulk_client_addr = Arc::new(Mutex::new(None::<SocketAddr>));
    let media_q_samples_ms = Arc::new(Mutex::new(Vec::<f64>::new()));
    let latest_queue_ms_x1000 = Arc::new(AtomicU64::new(0));
    let stop = Arc::new(AtomicBool::new(false));

    struct QueuedPkt {
        is_media: bool,
        deliver_at: Instant,
        payload: Vec<u8>,
    }

    let (fwd_tx, mut fwd_rx) = mpsc::unbounded_channel::<(bool, Vec<u8>, Instant)>();

    // Media front receiver
    {
        let mf = media_front.clone();
        let mca = media_client_addr.clone();
        let tx = fwd_tx.clone();
        let st = stop.clone();
        tokio::spawn(async move {
            let mut buf = vec![0u8; 4096];
            while !st.load(Ordering::Acquire) {
                match tokio::time::timeout(Duration::from_millis(20), mf.recv_from(&mut buf)).await
                {
                    Ok(Ok((n, src))) => {
                        *mca.lock().unwrap() = Some(src);
                        let _ = tx.send((true, buf[..n].to_vec(), Instant::now()));
                    }
                    Ok(Err(_)) => break,
                    Err(_) => {}
                }
            }
        });
    }

    // Bulk front receiver
    {
        let bf = bulk_front.clone();
        let bca = bulk_client_addr.clone();
        let tx = fwd_tx.clone();
        let st = stop.clone();
        tokio::spawn(async move {
            let mut buf = vec![0u8; 4096];
            while !st.load(Ordering::Acquire) {
                match tokio::time::timeout(Duration::from_millis(20), bf.recv_from(&mut buf)).await
                {
                    Ok(Ok((n, src))) => {
                        *bca.lock().unwrap() = Some(src);
                        let _ = tx.send((false, buf[..n].to_vec(), Instant::now()));
                    }
                    Ok(Err(_)) => break,
                    Err(_) => {}
                }
            }
        });
    }

    // Shared forward serialized bottleneck queue + scheduler
    {
        let mb = media_back.clone();
        let bb = bulk_back.clone();
        let q_samples = media_q_samples_ms.clone();
        let q_latest = latest_queue_ms_x1000.clone();
        let st = stop.clone();
        tokio::spawn(async move {
            let mut link_free_at = Instant::now();
            let mut pending: VecDeque<QueuedPkt> = VecDeque::new();
            while !st.load(Ordering::Acquire) {
                while let Ok((is_media, payload, arrived_at)) = fwd_rx.try_recv() {
                    let tx_secs = (payload.len() as f64 * 8.0) / (cap_bps as f64);
                    let tx_dur = Duration::from_secs_f64(tx_secs);
                    let start_tx = arrived_at.max(link_free_at);
                    let queue_wait = start_tx.saturating_duration_since(arrived_at);
                    let q_ms = queue_wait.as_secs_f64() * 1000.0;
                    // Bounded tail-drop router buffer (~160 KB equiv ~55 ms at 24 Mbps) to model real router FIFO
                    if q_ms > 55.0 && pending.len() > 32 {
                        continue;
                    }
                    link_free_at = start_tx + tx_dur;
                    let deliver_at = link_free_at + one_way_prop;
                    if is_media {
                        q_latest.store((q_ms * 1000.0) as u64, Ordering::Release);
                        q_samples.lock().unwrap().push(q_ms);
                    }
                    pending.push_back(QueuedPkt {
                        is_media,
                        deliver_at,
                        payload,
                    });
                }

                if let Some(front) = pending.front() {
                    let now = Instant::now();
                    if now >= front.deliver_at {
                        let pkt = pending.pop_front().unwrap();
                        let dst = if pkt.is_media { media_dst } else { bulk_dst };
                        let sock = if pkt.is_media { &mb } else { &bb };
                        let _ = sock.send_to(&pkt.payload, dst).await;
                        continue;
                    }
                    let wait_until = front.deliver_at;
                    tokio::select! {
                        _ = precise_sleep_until(wait_until) => {}
                        msg = fwd_rx.recv() => {
                            if let Some((is_media, payload, arrived_at)) = msg {
                                let tx_secs = (payload.len() as f64 * 8.0) / (cap_bps as f64);
                                let tx_dur = Duration::from_secs_f64(tx_secs);
                                let start_tx = arrived_at.max(link_free_at);
                                let q_ms = start_tx.saturating_duration_since(arrived_at).as_secs_f64() * 1000.0;
                                link_free_at = start_tx + tx_dur;
                                if is_media {
                                    q_latest.store((q_ms * 1000.0) as u64, Ordering::Release);
                                    q_samples.lock().unwrap().push(q_ms);
                                }
                                pending.push_back(QueuedPkt {
                                    is_media,
                                    deliver_at: link_free_at + one_way_prop,
                                    payload,
                                });
                            } else {
                                break;
                            }
                        }
                    }
                } else {
                    match tokio::time::timeout(Duration::from_millis(20), fwd_rx.recv()).await {
                        Ok(Some((is_media, payload, arrived_at))) => {
                            let tx_secs = (payload.len() as f64 * 8.0) / (cap_bps as f64);
                            let tx_dur = Duration::from_secs_f64(tx_secs);
                            let start_tx = arrived_at.max(link_free_at);
                            let q_ms = start_tx.saturating_duration_since(arrived_at).as_secs_f64() * 1000.0;
                            link_free_at = start_tx + tx_dur;
                            if is_media {
                                q_latest.store((q_ms * 1000.0) as u64, Ordering::Release);
                                q_samples.lock().unwrap().push(q_ms);
                            }
                            pending.push_back(QueuedPkt {
                                is_media,
                                deliver_at: link_free_at + one_way_prop,
                                payload,
                            });
                        }
                        Ok(None) => break,
                        Err(_) => {}
                    }
                }
            }
        });
    }

    // Reverse path (ACKs / reverse control) with base one-way propagation delay
    for (back, front, client_addr_ref) in [
        (media_back, media_front, media_client_addr),
        (bulk_back, bulk_front, bulk_client_addr),
    ] {
        let st = stop.clone();
        tokio::spawn(async move {
            let mut buf = vec![0u8; 4096];
            while !st.load(Ordering::Acquire) {
                match tokio::time::timeout(Duration::from_millis(20), back.recv_from(&mut buf))
                    .await
                {
                    Ok(Ok((n, _))) => {
                        let dst = *client_addr_ref.lock().unwrap();
                        if let Some(target) = dst {
                            let data = buf[..n].to_vec();
                            let f = front.clone();
                            tokio::spawn(async move {
                                precise_sleep_until(Instant::now() + one_way_prop).await;
                                let _ = f.send_to(&data, target).await;
                            });
                        }
                    }
                    Ok(Err(_)) => break,
                    Err(_) => {}
                }
            }
        });
    }

    BottleneckHandles {
        media_proxy_addr,
        bulk_proxy_addr,
        media_q_samples_ms,
        latest_queue_ms_x1000,
        stop,
    }
}

/// Downlink shared constrained-bandwidth bottleneck proxy (Server -> Client direction throttled
/// at `cap_bps`, Client -> Server ACKs/handshakes forwarded with `one_way_prop`), used to test
/// Host-to-Viewer `qlink-bulk/2` server-side LEDBAT++ download preemption.
async fn spawn_downlink_bottleneck_proxy(
    cap_bps: u64,
    one_way_prop: Duration,
    media_dst: SocketAddr,
    bulk_dst: SocketAddr,
) -> BottleneckHandles {
    let media_front = Arc::new(UdpSocket::bind("127.0.0.1:0").await.unwrap());
    let bulk_front = Arc::new(UdpSocket::bind("127.0.0.1:0").await.unwrap());
    let media_back = Arc::new(UdpSocket::bind("127.0.0.1:0").await.unwrap());
    let bulk_back = Arc::new(UdpSocket::bind("127.0.0.1:0").await.unwrap());

    let media_proxy_addr = media_front.local_addr().unwrap();
    let bulk_proxy_addr = bulk_front.local_addr().unwrap();

    let media_client_addr = Arc::new(Mutex::new(None::<SocketAddr>));
    let bulk_client_addr = Arc::new(Mutex::new(None::<SocketAddr>));
    let media_q_samples_ms = Arc::new(Mutex::new(Vec::<f64>::new()));
    let latest_queue_ms_x1000 = Arc::new(AtomicU64::new(0));
    let stop = Arc::new(AtomicBool::new(false));

    // Uplink (Client -> Server handshakes & ACKs) with base one-way propagation delay
    for (front, back, dst, client_addr_ref) in [
        (media_front.clone(), media_back.clone(), media_dst, media_client_addr.clone()),
        (bulk_front.clone(), bulk_back.clone(), bulk_dst, bulk_client_addr.clone()),
    ] {
        let st = stop.clone();
        tokio::spawn(async move {
            let mut buf = vec![0u8; 4096];
            while !st.load(Ordering::Acquire) {
                match tokio::time::timeout(Duration::from_millis(20), front.recv_from(&mut buf))
                    .await
                {
                    Ok(Ok((n, src))) => {
                        *client_addr_ref.lock().unwrap() = Some(src);
                        let data = buf[..n].to_vec();
                        let b = back.clone();
                        tokio::spawn(async move {
                            precise_sleep_until(Instant::now() + one_way_prop).await;
                            let _ = b.send_to(&data, dst).await;
                        });
                    }
                    Ok(Err(_)) => break,
                    Err(_) => {}
                }
            }
        });
    }

    struct QueuedPkt {
        is_media: bool,
        deliver_at: Instant,
        payload: Vec<u8>,
    }

    let (dl_tx, mut dl_rx) = mpsc::unbounded_channel::<(bool, Vec<u8>, Instant)>();

    for (back, is_media) in [(media_back, true), (bulk_back, false)] {
        let tx = dl_tx.clone();
        let st = stop.clone();
        tokio::spawn(async move {
            let mut buf = vec![0u8; 4096];
            while !st.load(Ordering::Acquire) {
                match tokio::time::timeout(Duration::from_millis(20), back.recv_from(&mut buf))
                    .await
                {
                    Ok(Ok((n, _))) => {
                        let _ = tx.send((is_media, buf[..n].to_vec(), Instant::now()));
                    }
                    Ok(Err(_)) => break,
                    Err(_) => {}
                }
            }
        });
    }

    // Shared downlink serialized bottleneck queue (Server -> Client)
    {
        let q_samples = media_q_samples_ms.clone();
        let q_latest = latest_queue_ms_x1000.clone();
        let st = stop.clone();
        tokio::spawn(async move {
            let mut link_free_at = Instant::now();
            let mut pending: VecDeque<QueuedPkt> = VecDeque::new();
            while !st.load(Ordering::Acquire) {
                while let Ok((is_media, payload, arrived_at)) = dl_rx.try_recv() {
                    let tx_secs = (payload.len() as f64 * 8.0) / (cap_bps as f64);
                    let tx_dur = Duration::from_secs_f64(tx_secs);
                    let start_tx = arrived_at.max(link_free_at);
                    let q_ms = start_tx.saturating_duration_since(arrived_at).as_secs_f64() * 1000.0;
                    if q_ms > 55.0 && pending.len() > 32 {
                        continue;
                    }
                    link_free_at = start_tx + tx_dur;
                    if is_media {
                        q_latest.store((q_ms * 1000.0) as u64, Ordering::Release);
                        q_samples.lock().unwrap().push(q_ms);
                    }
                    pending.push_back(QueuedPkt {
                        is_media,
                        deliver_at: link_free_at + one_way_prop,
                        payload,
                    });
                }

                if let Some(front) = pending.front() {
                    let now = Instant::now();
                    if now >= front.deliver_at {
                        let pkt = pending.pop_front().unwrap();
                        let (sock, dst_opt) = if pkt.is_media {
                            (&media_front, *media_client_addr.lock().unwrap())
                        } else {
                            (&bulk_front, *bulk_client_addr.lock().unwrap())
                        };
                        if let Some(dst) = dst_opt {
                            let _ = sock.send_to(&pkt.payload, dst).await;
                        }
                        continue;
                    }
                    let wait_until = front.deliver_at;
                    tokio::select! {
                        _ = precise_sleep_until(wait_until) => {}
                        msg = dl_rx.recv() => {
                            if let Some((is_media, payload, arrived_at)) = msg {
                                let tx_secs = (payload.len() as f64 * 8.0) / (cap_bps as f64);
                                let tx_dur = Duration::from_secs_f64(tx_secs);
                                let start_tx = arrived_at.max(link_free_at);
                                let q_ms = start_tx.saturating_duration_since(arrived_at).as_secs_f64() * 1000.0;
                                link_free_at = start_tx + tx_dur;
                                if is_media {
                                    q_latest.store((q_ms * 1000.0) as u64, Ordering::Release);
                                    q_samples.lock().unwrap().push(q_ms);
                                }
                                pending.push_back(QueuedPkt {
                                    is_media,
                                    deliver_at: link_free_at + one_way_prop,
                                    payload,
                                });
                            } else {
                                break;
                            }
                        }
                    }
                } else {
                    match tokio::time::timeout(Duration::from_millis(20), dl_rx.recv()).await {
                        Ok(Some((is_media, payload, arrived_at))) => {
                            let tx_secs = (payload.len() as f64 * 8.0) / (cap_bps as f64);
                            let tx_dur = Duration::from_secs_f64(tx_secs);
                            let start_tx = arrived_at.max(link_free_at);
                            let q_ms = start_tx.saturating_duration_since(arrived_at).as_secs_f64() * 1000.0;
                            link_free_at = start_tx + tx_dur;
                            if is_media {
                                q_latest.store((q_ms * 1000.0) as u64, Ordering::Release);
                                q_samples.lock().unwrap().push(q_ms);
                            }
                            pending.push_back(QueuedPkt {
                                is_media,
                                deliver_at: link_free_at + one_way_prop,
                                payload,
                            });
                        }
                        Ok(None) => break,
                        Err(_) => {}
                    }
                }
            }
        });
    }

    BottleneckHandles {
        media_proxy_addr,
        bulk_proxy_addr,
        media_q_samples_ms,
        latest_queue_ms_x1000,
        stop,
    }
}

async fn run_concurrent_quic_preemption_case(
    route: RouteBudgetKind,
    cap_kbps: u32,
    one_way_prop_ms: u64,
    media_low_kbps: u32,
    media_surge_kbps: u32,
    bulk_total_bytes: usize,
    max_p95_q_ms: f64,
) -> (f64, f64, u32, usize) {
    let host_id = DeviceIdentity::generate();
    let media_cli_id = DeviceIdentity::generate();
    let bulk_cli_id = DeviceIdentity::generate();

    let media_bridge = Arc::new(MediaCcBridge::new());
    let bulk_bridge = Arc::new(MediaCcBridge::new());
    media_bridge.set_target_bitrate_kbps(media_low_kbps);

    let srv_cfg_media = host_id
        .quic_server_config_for_profile_with_cc(
            Some(media_cli_id.public_key_bytes()),
            if route == RouteBudgetKind::LanDirect {
                AckPathProfile::WiredFullDuplexLan
            } else {
                AckPathProfile::DirectLowLatency
            },
            Some(media_bridge.clone()),
        )
        .unwrap();
    let srv_cfg_bulk = host_id
        .quic_server_config_for_profile_with_cc(
            Some(bulk_cli_id.public_key_bytes()),
            if route == RouteBudgetKind::LanDirect {
                AckPathProfile::WiredFullDuplexLan
            } else {
                AckPathProfile::DirectLowLatency
            },
            Some(bulk_bridge.clone()),
        )
        .unwrap();

    let media_srv_ep = quinn::Endpoint::server(
        srv_cfg_media,
        SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0),
    )
    .unwrap();
    let bulk_srv_ep = quinn::Endpoint::server(
        srv_cfg_bulk,
        SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0),
    )
    .unwrap();
    let media_srv_addr = media_srv_ep.local_addr().unwrap();
    let bulk_srv_addr = bulk_srv_ep.local_addr().unwrap();

    let bottleneck = spawn_shared_bottleneck_proxy(
        u64::from(cap_kbps) * 1000,
        Duration::from_millis(one_way_prop_ms),
        media_srv_addr,
        bulk_srv_addr,
    )
    .await;

    let mut media_cli_ep = quinn::Endpoint::client(SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0)).unwrap();
    let media_cli_cfg = media_cli_id
        .quic_client_config_for_path_with_cc(
            Some(host_id.public_key_bytes()),
            route == RouteBudgetKind::LanDirect,
            false,
            false,
            if route == RouteBudgetKind::LanDirect {
                AckPathProfile::WiredFullDuplexLan
            } else {
                AckPathProfile::DirectLowLatency
            },
            Some(media_bridge.clone()),
        )
        .unwrap();
    media_cli_ep.set_default_client_config(media_cli_cfg);

    let mut bulk_cli_ep = quinn::Endpoint::client(SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0)).unwrap();
    let bulk_cli_cfg = bulk_cli_id
        .quic_bulk_client_config_with_mtu_and_cc(
            Some(host_id.public_key_bytes()),
            1200,
            Some(bulk_bridge.clone()),
        )
        .unwrap();
    bulk_cli_ep.set_default_client_config(bulk_cli_cfg);

    let (media_srv_conn, media_cli_conn) = tokio::join!(
        async { media_srv_ep.accept().await.unwrap().await.unwrap() },
        async {
            media_cli_ep
                .connect(bottleneck.media_proxy_addr, "qlink.local")
                .unwrap()
                .await
                .unwrap()
        }
    );
    assert_eq!(
        media_cli_conn
            .handshake_data()
            .unwrap()
            .downcast::<quinn::crypto::rustls::HandshakeData>()
            .unwrap()
            .protocol
            .as_deref(),
        Some(ALPN_QLINK_V2)
    );

    let (bulk_srv_conn, bulk_cli_conn) = tokio::join!(
        async { bulk_srv_ep.accept().await.unwrap().await.unwrap() },
        async {
            bulk_cli_ep
                .connect(bottleneck.bulk_proxy_addr, "qlink.local")
                .unwrap()
                .await
                .unwrap()
        }
    );
    assert_eq!(
        bulk_cli_conn
            .handshake_data()
            .unwrap()
            .downcast::<quinn::crypto::rustls::HandshakeData>()
            .unwrap()
            .protocol
            .as_deref(),
        Some(ALPN_QLINK_BULK_V2)
    );

    // Clear handshake samples so we measure steady-state concurrent media+bulk queuing only
    bottleneck.media_q_samples_ms.lock().unwrap().clear();

    let media_rate_kbps = Arc::new(AtomicU32::new(media_low_kbps));
    let bulk_done = Arc::new(AtomicBool::new(false));
    let coordinator = Arc::new(Mutex::new(LinkCoordinator::new(route, cap_kbps)));
    let quota_after_surge = Arc::new(AtomicU32::new(u32::MAX));

    // Bulk receiver task
    let bulk_recv_task = tokio::spawn(async move {
        let mut uni = bulk_srv_conn.accept_uni().await.unwrap();
        let data = uni.read_to_end(bulk_total_bytes + 64 * 1024).await.unwrap();
        data
    });

    // Media receiver drain task
    let media_done = bulk_done.clone();
    let media_recv_task = tokio::spawn(async move {
        let mut receipts = pacing_receipts::Receipts::default();
        while !media_done.load(Ordering::Acquire) {
            match tokio::time::timeout(Duration::from_millis(50), media_srv_conn.read_datagram())
                .await
            {
                Ok(Ok(pkt)) => receipts.record(&pkt),
                Ok(Err(_)) => break,
                Err(_) => {}
            }
        }
        receipts
    });

    // Media sender task: 60 fps interactive datagrams smoothed via production MicroPacer,
    // surging bitrate halfway through
    let media_rate_tx = media_rate_kbps.clone();
    let media_bridge_tx = media_bridge.clone();
    let media_done_tx = bulk_done.clone();
    let is_lan = route == RouteBudgetKind::LanDirect;
    let is_relay = route == RouteBudgetKind::RelayBackup;
    let rtt_ms = (one_way_prop_ms as f64) * 2.0;
    let media_send_task = tokio::task::spawn_blocking(move || {
        let frame_timer = HiresFrameTimer::new();
        let pacer = MicroPacer::new(Arc::new(move |pkt| {
            let _ = media_cli_conn.send_datagram(pkt);
        }));
        pacer.sync_single_loop_budget_kbps(media_low_kbps);
        let t_start = Instant::now();
        let mut frame_idx = 0u64;
        let mut sent = Vec::with_capacity(360);
        while !media_done_tx.load(Ordering::Acquire) && t_start.elapsed() < Duration::from_secs(6) {
            if t_start.elapsed() >= Duration::from_millis(350) {
                media_rate_tx.store(media_surge_kbps, Ordering::Release);
                media_bridge_tx.set_target_bitrate_kbps(media_surge_kbps);
                pacer.sync_single_loop_budget_kbps(media_surge_kbps);
            }
            let rate = media_rate_tx.load(Ordering::Acquire);
            let bytes_per_frame = ((u64::from(rate) * 1000 / 8) / 60).max(900) as usize;
            let shards = bytes_per_frame.div_ceil(900);
            let mut frame_shards = Vec::with_capacity(shards);
            for s in 0..shards {
                let sz = if s + 1 == shards {
                    bytes_per_frame - s * 900
                } else {
                    900
                }
                .max(64);
                let mut pkt = vec![0x11u8; sz];
                pacing_receipts::tag(&mut pkt, frame_idx, s, shards);
                frame_shards.push(Bytes::from(pkt));
            }
            sent.push(Instant::now());
            pacer.enqueue_frame_routed(
                frame_idx as u32,
                false,
                frame_shards,
                rate,
                rtt_ms,
                is_lan,
                is_relay,
            );
            frame_idx += 1;
            frame_timer.sleep_until(t_start + Duration::from_micros(frame_idx * 16_667));
        }
        drop(pacer);
        sent
    });

    // Coordinator loop + Bulk sender task (LEDBAT++ + LinkCoordinator 10/20ms or LAN 4/8ms)
    let coord_loop = coordinator.clone();
    let q_latest = bottleneck.latest_queue_ms_x1000.clone();
    let m_rate = media_rate_kbps.clone();
    let surge_quota_out = quota_after_surge.clone();
    let coord_done = bulk_done.clone();
    let coord_task = tokio::spawn(async move {
        let base_rtt_ms = (one_way_prop_ms as f64) * 2.0;
        let t0 = Instant::now();
        while !coord_done.load(Ordering::Acquire) {
            let cur_q_ms = (q_latest.load(Ordering::Acquire) as f64) / 1000.0;
            let r_media = m_rate.load(Ordering::Acquire);
            let q = {
                let mut c = coord_loop.lock().unwrap();
                c.update_delta_rtt(cap_kbps, r_media, base_rtt_ms + cur_q_ms, Instant::now())
            };
            if t0.elapsed() >= Duration::from_millis(450) && r_media == media_surge_kbps {
                surge_quota_out.fetch_min(q, Ordering::AcqRel);
            }
            precise_sleep_until(Instant::now() + Duration::from_millis(10)).await;
        }
    });

    let payload = vec![0x5Au8; bulk_total_bytes];
    let expected_hash = blake3::hash(&payload);
    let bulk_start = Instant::now();
    let mut bulk_stream = bulk_cli_conn.open_uni().await.unwrap();
    let chunk_size = if cap_kbps <= 50_000 {
        4 * 1024
    } else {
        16 * 1024
    };
    tokio::time::timeout(Duration::from_secs(15), async {
        let mut offset = 0usize;
        while offset < payload.len() {
            let end = (offset + chunk_size).min(payload.len());
            let (delay, paused) = {
                let mut c = coordinator.lock().unwrap();
                let now = Instant::now();
                let snap = c.snapshot(now);
                if snap.bulk_paused || snap.bulk_quota_kbps == 0 {
                    (Duration::from_millis(10), true)
                } else {
                    (c.bulk_pace_delay(end - offset, now), false)
                }
            };
            if !delay.is_zero() {
                tokio::time::sleep(delay.min(Duration::from_millis(50))).await;
            }
            if paused {
                continue;
            }
            bulk_stream.write_all(&payload[offset..end]).await.unwrap();
            offset = end;
        }
    })
    .await
    .expect("bulk send loop must finish within 15s timeout");
    bulk_stream.finish().unwrap();

    let received = tokio::time::timeout(Duration::from_secs(10), bulk_recv_task)
        .await
        .expect("bulk stream must complete within 10s")
        .unwrap();
    let bulk_end = Instant::now();
    assert_eq!(received.len(), bulk_total_bytes);
    assert_eq!(blake3::hash(&received), expected_hash);

    bulk_done.store(true, Ordering::Release);
    let (sent, receipts, coordinator) = tokio::join!(media_send_task, media_recv_task, coord_task);
    coordinator.unwrap();

    let mut samples = bottleneck.media_q_samples_ms.lock().unwrap().clone();
    assert!(
        !samples.is_empty(),
        "must collect interactive media queue delay samples"
    );
    samples.sort_by(|a, b| a.total_cmp(b));
    let p50 = samples[samples.len() / 2];
    let p95 = samples[(((samples.len() as f64) * 0.95) as usize).min(samples.len() - 1)];
    receipts.unwrap().report(
        if is_lan { "upload_lan" } else { "upload_wan" },
        &sent.unwrap(), bulk_start, bulk_end, bulk_total_bytes, p95,
    );
    let observed_surge_quota = quota_after_surge.load(Ordering::Acquire);
    let expected_formula_cap =
        residual_bulk_budget_kbps(route, cap_kbps, media_surge_kbps);
    assert!(
        p95 < max_p95_q_ms,
        "[{route:?}] interactive media p95 queuing delay increment {p95:.2}ms must be < {max_p95_q_ms:.1}ms (p50={p50:.2}ms)"
    );
    assert!(
        observed_surge_quota <= expected_formula_cap,
        "[{route:?}] on media surge, bulk quota {observed_surge_quota} kbps must yield <= formula cap {expected_formula_cap} kbps"
    );
    (p50, p95, observed_surge_quota, samples.len())
}

#[tokio::test]
async fn c1_real_quic_concurrent_bulk_ledbat_preemption_and_low_queue_gate() {
    let _lock = ENV_MUTEX.lock().unwrap_or_else(|e| e.into_inner());
    let _g1 = EnvGuard::set("QLINK_DISABLE_SINGLE_LOOP_CC", Some("0"));
    let _g2 = EnvGuard::set("QLINK_DISABLE_BULK_LEDBAT", Some("0"));

    assert!(LEDBAT_TARGET_QUEUE_MS < 10.0);

    // 1. Table-driven LinkCoordinator 10/20ms (DirectP2p) & 4/8ms (LanDirect) + B_bulk formula checks
    let formula_cases = [
        (RouteBudgetKind::DirectP2p, 24_000u32, 15_000u32, 6_750u32),
        (RouteBudgetKind::DirectP2p, 20_000, 18_000, 800), // floored at B_min = 800
        (RouteBudgetKind::LanDirect, 100_000, 40_000, 54_000),
        (RouteBudgetKind::LanDirect, 10_000, 9_000, 1_500), // floored at B_min = 1500
        (RouteBudgetKind::RelayBackup, 10_000, 4_000, 2_000), // capped at 2000
    ];
    for (route, c_hat, r_media, expected) in formula_cases {
        assert_eq!(
            residual_bulk_budget_kbps(route, c_hat, r_media),
            expected,
            "B_bulk = max(B_min, C_hat - 1.15 * R_media) mismatch for {route:?}"
        );
    }

    // Verify DirectP2p 10ms throttle / 20ms hard-pause & LanDirect 4ms throttle / 8ms hard-pause
    let t0 = Instant::now();
    let mut p2p_lc = LinkCoordinator::new(RouteBudgetKind::DirectP2p, 30_000);
    let q_base = p2p_lc.update_delta_rtt(30_000, 8_000, 40.0, t0);
    assert!(q_base > 0);
    let q_throttled = p2p_lc.update_delta_rtt(30_000, 8_000, 51.0, t0 + Duration::from_millis(30)); // +11ms >= 10ms
    assert!(q_throttled > 0 && q_throttled < q_base);
    let q_paused = p2p_lc.update_delta_rtt(30_000, 8_000, 61.0, t0 + Duration::from_millis(60)); // +21ms >= 20ms
    assert_eq!(q_paused, 0);

    let mut lan_lc = LinkCoordinator::new(RouteBudgetKind::LanDirect, 100_000);
    let l_base = lan_lc.update_delta_rtt(100_000, 20_000, 2.0, t0);
    assert!(l_base > 0);
    let l_throttled = lan_lc.update_delta_rtt(100_000, 20_000, 6.5, t0 + Duration::from_millis(30)); // +4.5ms >= 4ms
    assert!(l_throttled > 0 && l_throttled < l_base);
    let l_paused = lan_lc.update_delta_rtt(100_000, 20_000, 10.5, t0 + Duration::from_millis(60)); // +8.5ms >= 8ms
    assert_eq!(l_paused, 0);

    // 2. Real QUIC concurrent media (qlink/2) + bulk (qlink-bulk/2) over shared bottleneck proxy
    let (p2p_p50, p2p_p95, p2p_surge_q, p2p_samples) = run_concurrent_quic_preemption_case(
        RouteBudgetKind::DirectP2p,
        24_000,
        10, // 20ms base RTT
        4_000,
        15_000,
        2 * 1024 * 1024,
        10.0,
    )
    .await;

    let (lan_p50, lan_p95, lan_surge_q, lan_samples) = run_concurrent_quic_preemption_case(
        RouteBudgetKind::LanDirect,
        200_000,
        1, // 2ms base RTT
        12_000,
        45_000,
        6 * 1024 * 1024,
        4.0,
    )
    .await;

    println!(
        "[C1 GATE - CONCURRENT BULK PREEMPTION] DirectP2p: p50={p2p_p50:.2}ms p95={p2p_p95:.2}ms (<10ms) surge_bulk_q={p2p_surge_q}kbps samples={p2p_samples} | LanDirect: p50={lan_p50:.2}ms p95={lan_p95:.2}ms (<4ms) surge_bulk_q={lan_surge_q}kbps samples={lan_samples}"
    );
}

#[tokio::test]
async fn c1_server_to_client_bulk_ledbat_preemption_and_low_queue_gate() {
    let _lock = ENV_MUTEX.lock().unwrap_or_else(|e| e.into_inner());
    let _g1 = EnvGuard::set("QLINK_DISABLE_SINGLE_LOOP_CC", Some("0"));
    let _g2 = EnvGuard::set("QLINK_DISABLE_BULK_LEDBAT", Some("0"));

    let route = RouteBudgetKind::DirectP2p;
    let cap_kbps = 24_000u32;
    let one_way_prop_ms = 10u64; // 20ms base RTT
    let media_low_kbps = 4_000u32;
    let media_surge_kbps = 15_000u32;
    let bulk_total_bytes = 2 * 1024 * 1024usize;

    let host_id = DeviceIdentity::generate();
    let media_cli_id = DeviceIdentity::generate();
    let bulk_cli_id = DeviceIdentity::generate();

    let media_bridge = Arc::new(MediaCcBridge::new());
    media_bridge.set_target_bitrate_kbps(media_low_kbps);

    let srv_cfg_media = host_id
        .quic_server_config_for_profile_with_cc(
            Some(media_cli_id.public_key_bytes()),
            AckPathProfile::DirectLowLatency,
            Some(media_bridge.clone()),
        )
        .unwrap();
    // 关键回归验证：Host 服务端使用 `quic_bulk_server_config_with_mtu_and_profile_and_cc`
    // 装配 LEDBAT++（qlink-bulk/2）向 Viewer 下发高带宽文件流
    let srv_cfg_bulk = host_id
        .quic_bulk_server_config_with_mtu_and_profile_and_cc(
            Some(bulk_cli_id.public_key_bytes()),
            1200,
            None,
        )
        .unwrap();

    let media_srv_ep = quinn::Endpoint::server(
        srv_cfg_media,
        SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0),
    )
    .unwrap();
    let bulk_srv_ep = quinn::Endpoint::server(
        srv_cfg_bulk,
        SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0),
    )
    .unwrap();
    let media_srv_addr = media_srv_ep.local_addr().unwrap();
    let bulk_srv_addr = bulk_srv_ep.local_addr().unwrap();

    let bottleneck = spawn_downlink_bottleneck_proxy(
        u64::from(cap_kbps) * 1000,
        Duration::from_millis(one_way_prop_ms),
        media_srv_addr,
        bulk_srv_addr,
    )
    .await;

    let mut media_cli_ep =
        quinn::Endpoint::client(SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0)).unwrap();
    let media_cli_cfg = media_cli_id
        .quic_client_config_for_path_with_cc(
            Some(host_id.public_key_bytes()),
            false,
            false,
            false,
            AckPathProfile::DirectLowLatency,
            Some(media_bridge.clone()),
        )
        .unwrap();
    media_cli_ep.set_default_client_config(media_cli_cfg);

    let mut bulk_cli_ep =
        quinn::Endpoint::client(SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0)).unwrap();
    let bulk_cli_cfg = bulk_cli_id
        .quic_bulk_client_config_with_mtu_and_cc(
            Some(host_id.public_key_bytes()),
            1200,
            None,
        )
        .unwrap();
    bulk_cli_ep.set_default_client_config(bulk_cli_cfg);

    let (media_srv_conn, media_cli_conn) = tokio::join!(
        async { media_srv_ep.accept().await.unwrap().await.unwrap() },
        async {
            media_cli_ep
                .connect(bottleneck.media_proxy_addr, "qlink.local")
                .unwrap()
                .await
                .unwrap()
        }
    );
    let (bulk_srv_conn, bulk_cli_conn) = tokio::join!(
        async { bulk_srv_ep.accept().await.unwrap().await.unwrap() },
        async {
            bulk_cli_ep
                .connect(bottleneck.bulk_proxy_addr, "qlink.local")
                .unwrap()
                .await
                .unwrap()
        }
    );
    assert_eq!(
        bulk_srv_conn
            .handshake_data()
            .unwrap()
            .downcast::<quinn::crypto::rustls::HandshakeData>()
            .unwrap()
            .protocol
            .as_deref(),
        Some(ALPN_QLINK_BULK_V2)
    );

    bottleneck.media_q_samples_ms.lock().unwrap().clear();

    let media_rate_kbps = Arc::new(AtomicU32::new(media_low_kbps));
    let bulk_done = Arc::new(AtomicBool::new(false));
    let coordinator = Arc::new(Mutex::new(LinkCoordinator::new(route, cap_kbps)));
    let quota_after_surge = Arc::new(AtomicU32::new(u32::MAX));

    // Viewer (Client) receives Host -> Viewer bulk stream
    let bulk_recv_task = tokio::spawn(async move {
        let mut uni = bulk_cli_conn.accept_uni().await.unwrap();
        uni.read_to_end(bulk_total_bytes + 64 * 1024).await.unwrap()
    });

    // Viewer (Client) drains Host -> Viewer interactive media datagrams
    let media_done = bulk_done.clone();
    let media_recv_task = tokio::spawn(async move {
        let mut receipts = pacing_receipts::Receipts::default();
        while !media_done.load(Ordering::Acquire) {
            match tokio::time::timeout(Duration::from_millis(50), media_cli_conn.read_datagram())
                .await
            {
                Ok(Ok(pkt)) => receipts.record(&pkt),
                Ok(Err(_)) => break,
                Err(_) => {}
            }
        }
        receipts
    });

    // Host (Server) sends 60 fps interactive media datagrams via MicroPacer
    let media_rate_tx = media_rate_kbps.clone();
    let media_bridge_tx = media_bridge.clone();
    let media_done_tx = bulk_done.clone();
    let rtt_ms = (one_way_prop_ms as f64) * 2.0;
    let media_send_task = tokio::task::spawn_blocking(move || {
        let frame_timer = HiresFrameTimer::new();
        let pacer = MicroPacer::new(Arc::new(move |pkt| {
            let _ = media_srv_conn.send_datagram(pkt);
        }));
        pacer.sync_single_loop_budget_kbps(media_low_kbps);
        let t_start = Instant::now();
        let mut frame_idx = 0u64;
        let mut sent = Vec::with_capacity(360);
        while !media_done_tx.load(Ordering::Acquire) && t_start.elapsed() < Duration::from_secs(6) {
            if t_start.elapsed() >= Duration::from_millis(350) {
                media_rate_tx.store(media_surge_kbps, Ordering::Release);
                media_bridge_tx.set_target_bitrate_kbps(media_surge_kbps);
                pacer.sync_single_loop_budget_kbps(media_surge_kbps);
            }
            let rate = media_rate_tx.load(Ordering::Acquire);
            let bytes_per_frame = ((u64::from(rate) * 1000 / 8) / 60).max(900) as usize;
            let shards = bytes_per_frame.div_ceil(900);
            let mut frame_shards = Vec::with_capacity(shards);
            for s in 0..shards {
                let sz = if s + 1 == shards {
                    bytes_per_frame - s * 900
                } else {
                    900
                }
                .max(64);
                let mut pkt = vec![0x11u8; sz];
                pacing_receipts::tag(&mut pkt, frame_idx, s, shards);
                frame_shards.push(Bytes::from(pkt));
            }
            sent.push(Instant::now());
            pacer.enqueue_frame_routed(
                frame_idx as u32,
                false,
                frame_shards,
                rate,
                rtt_ms,
                false,
                false,
            );
            frame_idx += 1;
            frame_timer.sleep_until(t_start + Duration::from_micros(frame_idx * 16_667));
        }
        drop(pacer);
        sent
    });

    // LinkCoordinator loop monitoring downlink queue delay
    let coord_loop = coordinator.clone();
    let q_latest = bottleneck.latest_queue_ms_x1000.clone();
    let m_rate = media_rate_kbps.clone();
    let surge_quota_out = quota_after_surge.clone();
    let coord_done = bulk_done.clone();
    let coord_task = tokio::spawn(async move {
        let base_rtt_ms = (one_way_prop_ms as f64) * 2.0;
        let t0 = Instant::now();
        while !coord_done.load(Ordering::Acquire) {
            let cur_q_ms = (q_latest.load(Ordering::Acquire) as f64) / 1000.0;
            let r_media = m_rate.load(Ordering::Acquire);
            let q = {
                let mut c = coord_loop.lock().unwrap();
                c.update_delta_rtt(cap_kbps, r_media, base_rtt_ms + cur_q_ms, Instant::now())
            };
            if t0.elapsed() >= Duration::from_millis(450) && r_media == media_surge_kbps {
                surge_quota_out.fetch_min(q, Ordering::AcqRel);
            }
            precise_sleep_until(Instant::now() + Duration::from_millis(10)).await;
        }
    });

    // Host (Server) sends 2 MiB qlink-bulk/2 downlink stream to Viewer
    let payload = vec![0xA7u8; bulk_total_bytes];
    let expected_hash = blake3::hash(&payload);
    let bulk_start = Instant::now();
    let mut bulk_stream = bulk_srv_conn.open_uni().await.unwrap();
    tokio::time::timeout(Duration::from_secs(15), async {
        let mut offset = 0usize;
        while offset < payload.len() {
            let end = (offset + 4 * 1024).min(payload.len());
            let (delay, paused) = {
                let mut c = coordinator.lock().unwrap();
                let now = Instant::now();
                let snap = c.snapshot(now);
                if snap.bulk_paused || snap.bulk_quota_kbps == 0 {
                    (Duration::from_millis(10), true)
                } else {
                    (c.bulk_pace_delay(end - offset, now), false)
                }
            };
            if !delay.is_zero() {
                tokio::time::sleep(delay.min(Duration::from_millis(50))).await;
            }
            if paused {
                continue;
            }
            bulk_stream.write_all(&payload[offset..end]).await.unwrap();
            offset = end;
        }
    })
    .await
    .expect("server-to-client bulk send loop must finish within 15s");
    bulk_stream.finish().unwrap();

    let received = tokio::time::timeout(Duration::from_secs(10), bulk_recv_task)
        .await
        .expect("server-to-client bulk stream must complete within 10s")
        .unwrap();
    let bulk_end = Instant::now();
    assert_eq!(received.len(), bulk_total_bytes);
    assert_eq!(blake3::hash(&received), expected_hash);

    bulk_done.store(true, Ordering::Release);
    let (sent, receipts, coordinator) = tokio::join!(media_send_task, media_recv_task, coord_task);
    coordinator.unwrap();

    let mut samples = bottleneck.media_q_samples_ms.lock().unwrap().clone();
    assert!(
        !samples.is_empty(),
        "must collect downlink interactive media queue delay samples"
    );
    samples.sort_by(|a, b| a.total_cmp(b));
    let p50 = samples[samples.len() / 2];
    let p95 = samples[(((samples.len() as f64) * 0.95) as usize).min(samples.len() - 1)];
    receipts.unwrap().report(
        "download_wan",
        &sent.unwrap(), bulk_start, bulk_end, bulk_total_bytes, p95,
    );
    let observed_surge_quota = quota_after_surge.load(Ordering::Acquire);
    let expected_formula_cap =
        residual_bulk_budget_kbps(route, cap_kbps, media_surge_kbps);
    assert!(
        p95 < 10.0,
        "server->client bulk LEDBAT++ interactive media p95 queue delay {p95:.2}ms must be < 10.0ms (p50={p50:.2}ms)"
    );
    assert!(
        observed_surge_quota <= expected_formula_cap,
        "on media surge, server->client bulk quota {observed_surge_quota} kbps must yield <= formula cap {expected_formula_cap} kbps"
    );
    println!(
        "[C1 GATE - S2C BULK LEDBAT++] DirectP2p: p50={p50:.2}ms p95={p95:.2}ms (<10ms) surge_bulk_q={observed_surge_quota}kbps samples={}",
        samples.len()
    );
}

#[tokio::test]
async fn c1_delay_gradient_25_50ms_and_net_sqc_fast_response_and_e2e_telemetry() {
    let _lock = ENV_MUTEX.lock().unwrap_or_else(|e| e.into_inner());
    let _g1 = EnvGuard::set("QLINK_DISABLE_SINGLE_LOOP_CC", Some("0"));

    // Part A: Table-driven 25-50ms delay-gradient -> NetSqc asymmetric fast response (<= 50ms, no 1500ms stall)
    let routes = [
        (SqcRouteKind::LanDirect, 40_000u32, 3.0_f64, 5.5_f64),
        (SqcRouteKind::DirectP2p, 20_000u32, 35.0_f64, 10.0_f64),
        (SqcRouteKind::RelayBackup, 8_000u32, 55.0_f64, 14.0_f64),
    ];
    for (route, init_kbps, base_rtt, q_spike) in routes {
        let mut est = DelayGradientEstimator::default();
        let mut sqc = NetSqc::new(route, init_kbps, TuningProfile::default());
        let t0 = Instant::now();

        // Warm anchor + steady packets
        let _ = est.observe_packet(1000, 5000, t0);
        let d0 = est.observe_packet(1030, 5030, t0 + Duration::from_millis(30));
        let dec0 = sqc.on_delay_gradient(
            DelayGradientSample {
                gradient_ms_per_s: d0.gradient_ms_per_s,
                queue_delay_ms: f64::from(d0.filtered_queue_delay_ms),
                rtt_ms: base_rtt,
                transport_loss_pct: 0.0,
                fec_unrec_frames: 0,
                local_drop_frames: 0,
                actual_bitrate_kbps: init_kbps,
                bitrate_ceiling_kbps: init_kbps,
            },
            t0 + Duration::from_millis(30),
        );
        assert_eq!(dec0.total_budget_kbps, init_kbps);

        // Inject rising queue gradient within 35ms (<= 50ms) and confirm immediate smooth backoff
        let t_spike = t0 + Duration::from_millis(65);
        let d1 = est.observe_packet(1065, 5065 + (q_spike * 2.5) as u16, t_spike);
        assert!(d1.gradient_ms_per_s > 12.0, "{route:?} gradient must rise > 12ms/s, got {}", d1.gradient_ms_per_s);

        let dec1 = sqc.on_delay_gradient(
            DelayGradientSample {
                gradient_ms_per_s: d1.gradient_ms_per_s,
                queue_delay_ms: q_spike,
                rtt_ms: base_rtt + q_spike,
                transport_loss_pct: 0.0,
                fec_unrec_frames: 0,
                local_drop_frames: 0,
                actual_bitrate_kbps: init_kbps,
                bitrate_ceiling_kbps: init_kbps,
            },
            t_spike,
        );
        assert_eq!(dec1.reason, "sqc_gradient_asymmetric_backoff");
        assert!(dec1.total_budget_kbps < init_kbps);

        // Second backoff 45ms later must NOT be blocked by legacy 1500ms cooldown!
        let t_spike2 = t_spike + Duration::from_millis(45);
        let dec2 = sqc.on_delay_gradient(
            DelayGradientSample {
                gradient_ms_per_s: 35.0,
                queue_delay_ms: q_spike + 4.0,
                rtt_ms: base_rtt + q_spike + 4.0,
                transport_loss_pct: 0.0,
                fec_unrec_frames: 0,
                local_drop_frames: 0,
                actual_bitrate_kbps: dec1.total_budget_kbps,
                bitrate_ceiling_kbps: init_kbps,
            },
            t_spike2,
        );
        assert_eq!(dec2.reason, "sqc_gradient_asymmetric_backoff");
        assert!(dec2.total_budget_kbps < dec1.total_budget_kbps);
    }

    // Part B: Real E2EE HostPeer <-> ViewerSession verifying live 25-50ms TelemetryFeedback cadence
    let mut sec = SecurityConfig::default();
    sec.ip_allowlist.insert("127.0.0.1".parse().unwrap());
    sec.ws_quota = RateQuota {
        replenish_ms: 50,
        burst_size: 100,
    };
    sec.max_ws_per_ip = 64;
    let (bound, _hub_task) = start_hub_with_security(
        HubArgs {
            ws_bind: "127.0.0.1:0".parse().unwrap(),
            stun_bind: "127.0.0.1:0".parse().unwrap(),
            relay_bind: "127.0.0.1:0".parse().unwrap(),
            public_host: "127.0.0.1".into(),
            relay_max_mbps: 100,
        },
        None,
        sec,
    )
    .await
    .unwrap();

    let hub_ws_url = format!("ws://{}/ws", bound.ws_addr);
    let host_id = DeviceIdentity::generate();
    let viewer_id = DeviceIdentity::generate();
    let (peer_tx, mut peer_rx) = mpsc::channel(4);
    let _host_agent = tokio::spawn(run_host_agent(
        host_id.clone(),
        HostAgentConfig {
            hub_ws_url: hub_ws_url.clone(),
            hostname: "C1TelemetryHost".into(),
            os_name: "windows".into(),
            p2p_grace: Duration::from_millis(600),
        },
        peer_tx,
    ));
    tokio::time::sleep(Duration::from_millis(120)).await;

    let mut viewer = ViewerSession::connect(
        &viewer_id,
        ViewerConnectOptions {
            hub_ws_url,
            stun_addr: Some(bound.stun_addr),
            target_device_id: host_id.device_id.clone(),
            force_relay: false,
            allow_cf_relay: false,
            p2p_grace: Duration::from_millis(600),
        },
    )
    .await
    .unwrap();
    let mut host_peer = tokio::time::timeout(Duration::from_secs(5), peer_rx.recv())
        .await
        .unwrap()
        .unwrap();
    let mut video_rx = viewer.take_video_rx();

    let kf = vec![0x5Au8; 8 * 1024];
    let pf = vec![0xA5u8; 3 * 1024];
    let sender = host_peer.video_sender();
    let send_task = tokio::spawn(async move {
        for fid in 1..=30u32 {
            let _ = sender
                .send_video_frame_paced(
                    if fid == 1 { &kf } else { &pf },
                    FrameMeta {
                        codec: 2,
                        display_index: 0,
                        frame_id: fid,
                        rtp_ts_90k: fid * 1500,
                        keyframe: fid == 1,
                        new_frame: true,
                    },
                )
                .await;
            tokio::time::sleep(Duration::from_millis(16)).await;
        }
    });

    let mut intervals = Vec::new();
    let deadline = Instant::now() + Duration::from_millis(750);
    while Instant::now() < deadline {
        tokio::select! {
            _ = video_rx.recv() => {}
            ctrl = host_peer.recv_control() => {
                if let Some(msg) = ctrl {
                    if let Some(ControlPayload::Telemetry(tf)) = msg.payload {
                        if tf.feedback_interval_ms > 0 && tf.feedback_interval_ms <= 65 {
                            intervals.push(tf.feedback_interval_ms);
                            assert!(tf.one_way_delay_gradient_ms.is_finite());
                            assert!(tf.filtered_queue_delay_ms >= 0.0 && tf.filtered_queue_delay_ms.is_finite());
                        }
                    }
                }
            }
            _ = tokio::time::sleep(Duration::from_millis(20)) => {}
        }
    }
    let _ = send_task.await;
    assert!(
        intervals.len() >= 4,
        "expected >= 4 high-frequency 25-50ms TelemetryFeedback reports during active video, got {:?}",
        intervals
    );
    println!(
        "[C1 GATE - 25-50ms TELEMETRY] count={} intervals_ms={:?}",
        intervals.len(),
        intervals
    );
}

#[tokio::test]
async fn c1_path_migration_reset_and_gso_refresh() {
    let (_mux_sock, mux, _ch) = bind_mux_socket(0).unwrap();
    let bridge = Arc::new(MediaCcBridge::new());
    let mig = PathMigrationController::new(PathMigrationConfig::lan());

    let logical_peer: SocketAddr = "10.0.0.2:50000".parse().unwrap();
    let direct_addr: SocketAddr = "127.0.0.1:51000".parse().unwrap();
    let relay_route = RelayRoute {
        server_addr: "127.0.0.1:3479".parse().unwrap(),
        session_token: [0x42u8; 16],
        virtual_peer: "10.255.0.1:3479".parse().unwrap(),
    };

    // 1. Start on UdpRelay -> GSO must be clamped to 1
    mux.set_logical_peer_alias(
        logical_peer,
        PhysicalTarget::UdpRelay(relay_route.clone()),
        Some(relay_route.clone()),
    );
    assert_eq!(mux.refresh_transmit_segments(), 1);
    let ep0 = bridge.epoch();
    let mux_ep0 = mux.path_epoch();

    // 2. Promote Relay -> Direct with 150ms dual-send overlap:
    //    - During overlap, GSO remains 1 to avoid duplicate-path GSO bursting.
    //    - Explicit `on_path_transition_reset` bumps bridge & mux epoch.
    mux.switch_alias_with_dual_send(
        PhysicalTarget::Direct(direct_addr),
        Duration::from_millis(150),
    );
    assert_eq!(mux.refresh_transmit_segments(), 1);
    let ep1 = mig.on_path_transition_reset(&mux, Some(&bridge));
    assert!(bridge.epoch() > ep0);
    assert!(ep1 > mux_ep0);

    // 3. After overlap expires on clean Direct, refresh_transmit_segments restores Direct GSO (>= 1)
    tokio::time::sleep(Duration::from_millis(170)).await;
    let direct_segs = mux.refresh_transmit_segments();
    assert!(direct_segs >= 1);
    assert_eq!(mux.cached_transmit_segments(), direct_segs);

    // 4. Simulate Direct blackhole -> UnilateralRelayRescue -> Relay forces segments back to 1 & bumps epoch
    let mut grad = DelayGradientEstimator::default();
    let t0 = Instant::now();
    let _ = grad.observe_packet(100, 100, t0);
    let spiked = grad.observe_packet(130, 210, t0 + Duration::from_millis(30));
    assert!(spiked.filtered_queue_delay_ms > 10.0);

    let mut sqc = NetSqc::new(SqcRouteKind::RelayBackup, 8_000, TuningProfile::default());
    let mut lc = LinkCoordinator::new(RouteBudgetKind::RelayBackup, 10_000);
    assert_eq!(
        lc.update_delta_rtt(10_000, 3_000, 140.0, t0),
        lc.update_delta_rtt(10_000, 3_000, 140.0, t0)
    );
    let _ = lc.update_delta_rtt(10_000, 3_000, 180.0, t0 + Duration::from_millis(20)); // triggers hard pause (+40ms >= 24ms)

    let pre_rescue_bridge = bridge.epoch();
    let pre_rescue_mux = mux.path_epoch();
    let _rescued = mux.trigger_unilateral_relay_rescue().unwrap();
    let _ = mig.on_path_transition_reset(&mux, Some(&bridge));
    assert_eq!(mux.refresh_transmit_segments(), 1);
    assert!(bridge.epoch() > pre_rescue_bridge);
    assert!(mux.path_epoch() > pre_rescue_mux);

    // Reset DelayGradientEstimator, NetSqc, and LinkCoordinator baselines for new path
    grad.reset();
    assert_eq!(grad.snapshot().filtered_queue_delay_ms, 0.0);
    sqc.reset_path_baseline();
    lc.reset_baseline();
    // After reset, 15ms Direct RTT establishes fresh clean baseline without inheriting 140ms Relay pause
    let post_reset_q = lc.update_delta_rtt(30_000, 5_000, 15.0, t0 + Duration::from_millis(30));
    assert!(post_reset_q > 0, "post-reset path must not inherit stale Relay pause");

    println!(
        "[C1 GATE - MIGRATION RESET] direct_segs={direct_segs} bridge_epoch={} mux_epoch={} post_reset_bulk_q={post_reset_q}kbps",
        bridge.epoch(),
        mux.path_epoch()
    );
}

#[test]
fn c1_live_kill_switch_toggle_and_no_oncelock() {
    let _lock = ENV_MUTEX.lock().unwrap_or_else(|e| e.into_inner());

    // 1. Static check: C1 Kill-Switch files must NOT cache QLINK_DISABLE_SINGLE_LOOP_CC or
    //    QLINK_DISABLE_BULK_LEDBAT in OnceLock / LazyLock.
    let workspace_root = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .unwrap()
        .parent()
        .unwrap()
        .to_path_buf();
    for rel in [
        "crates/qlink-net/src/congestion_cc.rs",
        "crates/qlink-media/src/sqc.rs",
        "crates/qlink-media/src/link_coordinator.rs",
        "crates/qlink-core/src/host.rs",
        "crates/qlink-core/src/viewer.rs",
    ] {
        let src = std::fs::read_to_string(workspace_root.join(rel)).unwrap();
        // Split out #[cfg(test)] mod tests if present so test helpers aren't conflated
        let prod_code: String = src
            .split("#[cfg(test)]")
            .next()
            .unwrap_or(&src)
            .lines()
            .filter(|l| {
                let t = l.trim_start();
                !t.starts_with("//")
            })
            .collect::<Vec<_>>()
            .join("\n");
        assert!(
            !prod_code.contains("OnceLock") && !prod_code.contains("LazyLock"),
            "{rel} production code must NOT contain OnceLock or LazyLock"
        );
    }

    // Also inspect `crates/qlink-host-win/src/main.rs` call sites of
    // `is_single_loop_cc_disabled` / `is_bulk_ledbat_disabled` / `QLINK_DISABLE_*`
    // to confirm real-time invocation without OnceLock / LazyLock caching.
    let host_win_src =
        std::fs::read_to_string(workspace_root.join("crates/qlink-host-win/src/main.rs")).unwrap();
    // A cfg(test) helper also lives inside the production ownership registry.
    // Scan through that helper up to the actual trailing unit-test module.
    let host_win_lines: Vec<&str> = host_win_src
        .lines()
        .take_while(|line| *line != "mod tests {")
        .collect();
    let mut found_host_win_cc_call = false;
    for (idx, line) in host_win_lines.iter().enumerate() {
        let t = line.trim_start();
        if t.starts_with("//") {
            continue;
        }
        if t.contains("is_single_loop_cc_disabled") || t.contains("is_bulk_ledbat_disabled") {
            found_host_win_cc_call = true;
            let lo = idx.saturating_sub(15);
            let hi = (idx + 16).min(host_win_lines.len());
            let window = host_win_lines[lo..hi].join("\n");
            assert!(
                !window.contains("OnceLock") && !window.contains("LazyLock"),
                "crates/qlink-host-win/src/main.rs around line {} must not cache kill-switch in OnceLock/LazyLock",
                idx + 1
            );
        }
        if t.contains("QLINK_DISABLE_SINGLE_LOOP_CC") || t.contains("QLINK_DISABLE_BULK_LEDBAT") {
            assert!(
                !t.contains("OnceLock") && !t.contains("LazyLock"),
                "crates/qlink-host-win/src/main.rs:{} must not cache QLINK_DISABLE_* in OnceLock/LazyLock",
                idx + 1
            );
        }
    }
    assert!(
        found_host_win_cc_call,
        "crates/qlink-host-win/src/main.rs must call is_single_loop_cc_disabled / is_bulk_ledbat_disabled directly"
    );

    // 2. Live toggle QLINK_DISABLE_SINGLE_LOOP_CC: "0" -> "1" -> "0"
    let _g_cc = EnvGuard::set("QLINK_DISABLE_SINGLE_LOOP_CC", Some("0"));
    assert!(!cc_single_loop_disabled());
    assert!(!sqc_single_loop_disabled());

    let mut sqc = NetSqc::new(SqcRouteKind::DirectP2p, 20_000, TuningProfile::default());
    let t0 = Instant::now();
    // Single-loop enabled: 12ms queue spike triggers sqc_gradient_asymmetric_backoff within 45ms
    let d_on = sqc.on_delay_gradient(
        DelayGradientSample {
            gradient_ms_per_s: 40.0,
            queue_delay_ms: 12.0,
            rtt_ms: 52.0,
            transport_loss_pct: 0.0,
            fec_unrec_frames: 0,
            local_drop_frames: 0,
            actual_bitrate_kbps: 20_000,
            bitrate_ceiling_kbps: 20_000,
        },
        t0,
    );
    assert_eq!(d_on.reason, "sqc_gradient_asymmetric_backoff");

    // Flip to "1" in the same process -> immediately routes to legacy on_telemetry (1500ms cooldown)
    unsafe { std::env::set_var("QLINK_DISABLE_SINGLE_LOOP_CC", "1") };
    assert!(cc_single_loop_disabled());
    assert!(sqc_single_loop_disabled());
    let d_off = sqc.on_delay_gradient(
        DelayGradientSample {
            gradient_ms_per_s: 40.0,
            queue_delay_ms: 12.0,
            rtt_ms: 52.0,
            transport_loss_pct: 0.0,
            fec_unrec_frames: 0,
            local_drop_frames: 0,
            actual_bitrate_kbps: 18_000,
            bitrate_ceiling_kbps: 20_000,
        },
        t0 + Duration::from_millis(50),
    );
    assert_ne!(d_off.reason, "sqc_gradient_asymmetric_backoff");

    // Flip back to "0" -> single-loop gradient backoff immediately restored
    unsafe { std::env::set_var("QLINK_DISABLE_SINGLE_LOOP_CC", "0") };
    assert!(!cc_single_loop_disabled());
    assert!(!sqc_single_loop_disabled());
    let d_restored = sqc.on_delay_gradient(
        DelayGradientSample {
            gradient_ms_per_s: 40.0,
            queue_delay_ms: 14.0,
            rtt_ms: 54.0,
            transport_loss_pct: 0.0,
            fec_unrec_frames: 0,
            local_drop_frames: 0,
            actual_bitrate_kbps: 18_000,
            bitrate_ceiling_kbps: 20_000,
        },
        t0 + Duration::from_millis(95),
    );
    assert_eq!(d_restored.reason, "sqc_gradient_asymmetric_backoff");

    // 3. Live toggle QLINK_DISABLE_BULK_LEDBAT: "0" -> "1" -> "0"
    let _g_bulk = EnvGuard::set("QLINK_DISABLE_BULK_LEDBAT", Some("0"));
    assert!(!cc_bulk_disabled());
    assert!(!lc_bulk_disabled());

    let mut lc = LinkCoordinator::new(RouteBudgetKind::DirectP2p, 30_000);
    let _ = lc.update_delta_rtt(30_000, 8_000, 40.0, t0);
    // +22ms queue -> hard pause (=0) under C1 10/20ms thresholds
    assert_eq!(
        lc.update_delta_rtt(30_000, 8_000, 62.0, t0 + Duration::from_millis(30)),
        0
    );

    // Flip to "1" -> legacy 65/130ms thresholds & legacy min floor immediately active
    unsafe { std::env::set_var("QLINK_DISABLE_BULK_LEDBAT", "1") };
    assert!(cc_bulk_disabled());
    assert!(lc_bulk_disabled());
    lc.reset_baseline();
    let _ = lc.update_delta_rtt(30_000, 8_000, 40.0, t0 + Duration::from_millis(40));
    let q_legacy = lc.update_delta_rtt(30_000, 8_000, 62.0, t0 + Duration::from_millis(70));
    assert!(q_legacy > 0, "+22ms must NOT pause under legacy 65/130ms thresholds");
    assert_eq!(
        residual_bulk_budget_kbps(RouteBudgetKind::DirectP2p, 10_000, 9_000),
        2_500
    );

    // Flip back to "0" -> 10/20ms thresholds & 800 kbps min floor immediately restored
    unsafe { std::env::set_var("QLINK_DISABLE_BULK_LEDBAT", "0") };
    assert!(!cc_bulk_disabled());
    assert!(!lc_bulk_disabled());
    assert_eq!(
        residual_bulk_budget_kbps(RouteBudgetKind::DirectP2p, 10_000, 9_000),
        800
    );
    assert_eq!(
        lc.update_delta_rtt(30_000, 8_000, 62.0, t0 + Duration::from_millis(100)),
        0
    );

    println!("[C1 GATE - KILL-SWITCH] Live 0->1->0 toggles & static no-OnceLock check PASS");
}
