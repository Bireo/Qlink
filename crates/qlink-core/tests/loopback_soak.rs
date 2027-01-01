//! Manual stability check. Only synthetic compressed payloads, an in-memory
//! account store and a loopback hub. No desktop, decoder or input injection.
#[path = "support/frame_timer.rs"]
mod frame_timer;
mod support;

use qlink_core::host::{run_host_agent, HostAgentConfig};
use qlink_core::viewer::{ViewerConnectOptions, ViewerSession};
use qlink_core::{DeviceIdentity, FrameMeta, RouteKind};
use qlink_media::fec::FrameTelemetryV2;
use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::sync::mpsc;

fn param(key: &str, default: u32, min: u32, max: u32) -> u32 {
    let n = std::env::var(key)
        .map(|s| s.parse().expect("unsigned integer"))
        .unwrap_or(default);
    assert!((min..=max).contains(&n), "{key} must be in {min}..={max}");
    n
}

fn percentiles(mut samples: Vec<u64>) -> Value {
    samples.sort_unstable();
    assert!(!samples.is_empty());
    let p = |n: usize| samples[(samples.len() * n).div_ceil(100) - 1];
    json!({"p50":p(50),"p95":p(95),"p99":p(99),"max":p(100)})
}

fn synthetic(id: u32, key: bool, key_bytes: usize) -> Vec<u8> {
    let len = if key {
        key_bytes
    } else {
        3_000 + (id as usize * 271 % 5_000)
    };
    (0..len)
        .map(|i| ((i * 17 + id as usize * 31) % 251) as u8)
        .collect()
}

// Runtime timer granularity can be coarser than an 8.33 ms frame. Drive
// the source separately, skip missed slots, and never grow a tick backlog.
fn source_clock(start: Instant, fps: u32) -> (mpsc::Receiver<()>, std::thread::JoinHandle<()>) {
    let (tx, tick) = mpsc::channel(1);
    let join = std::thread::spawn(move || {
        let timer = frame_timer::HiresFrameTimer::new();
        let mut slot = 0_u64;
        let hz = u64::from(fps);
        loop {
            let target = start + Duration::from_nanos(slot * 1_000_000_000 / hz);
            timer.sleep_until(target);
            if let Err(mpsc::error::TrySendError::Closed(_)) = tx.try_send(()) {
                break;
            }
            let elapsed_slots =
                (start.elapsed().as_nanos() * u128::from(fps) / 1_000_000_000) as u64;
            slot = slot.max(elapsed_slots) + 1;
        }
    });
    (tick, join)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "manual local media soak, requires an idle machine"]
async fn loopback_media_progress() {
    let secs = param("QLINK_SOAK_SECS", 60, 5, 7200);
    // Short rounds can exercise many disconnect/reconnect cycles in one
    // process; cap the aggregate duration at the previous maximum.
    let rounds = param("QLINK_SOAK_ROUNDS", 2, 1, 120);
    assert!(secs * rounds <= 86_400, "maximum one day of media per run");
    let fps = param("QLINK_SOAK_FPS", 60, 15, 120);
    // Default preserves the original immediate RS sender. Paced mode uses
    // the same v2 admission API as the Windows video worker. Optional RLNC
    // simulates the negotiated capability, never the live handshake.
    let paced = param("QLINK_SOAK_PACED", 0, 0, 1) != 0;
    let rlnc = param("QLINK_SOAK_RLNC", 0, 0, 1) != 0;
    assert!(paced || !rlnc, "QLINK_SOAK_RLNC requires QLINK_SOAK_PACED");
    let key_kib = param("QLINK_SOAK_IDR_KIB", 16, 1, 192);
    let rate_kbps = param("QLINK_SOAK_KBPS", 12_000, 500, 60_000);
    // Optional, one synthetic stall per session. Only hold the consumer,
    // keeping the source, datagram reader and control channel running.
    let hold_ms = param("QLINK_SOAK_RECEIVER_HOLD_MS", 0, 0, 250);
    // Optional idle tail for an external handle / memory sampler.
    let drain_secs = param("QLINK_SOAK_DRAIN_SECS", 0, 0, 180);
    let start = Instant::now();
    let (addr, hub) = support::loopback_hub(true, 200).await;
    let url = format!("ws://{}/ws", addr.ws_addr);
    let host_id = DeviceIdentity::generate();
    let viewer_id = DeviceIdentity::generate();
    let (tx, mut rx) = mpsc::channel(4);
    let grace = Duration::from_millis(1200);
    let host = tokio::spawn(run_host_agent(
        host_id.clone(),
        HostAgentConfig {
            hub_ws_url: url.clone(),
            hostname: "soak".into(),
            os_name: "test".into(),
            p2p_grace: grace,
        },
        tx,
    ));
    tokio::time::sleep(Duration::from_millis(300)).await;
    let mut rows = Vec::new();
    for round in 0..rounds {
        let relay = round % 2 == 1;
        let expected = if relay {
            RouteKind::RelayBackup
        } else {
            RouteKind::LanDirect
        };
        let connect = Instant::now();
        let mut viewer = tokio::time::timeout(
            Duration::from_secs(10),
            ViewerSession::connect(
                &viewer_id,
                ViewerConnectOptions {
                    hub_ws_url: url.clone(),
                    stun_addr: Some(addr.stun_addr),
                    target_device_id: host_id.device_id.clone(),
                    force_relay: relay,
                    allow_cf_relay: false,
                    p2p_grace: grace,
                },
            ),
        )
        .await
        .unwrap()
        .unwrap();
        let mut peer = tokio::time::timeout(Duration::from_secs(5), rx.recv())
            .await
            .unwrap()
            .unwrap();
        assert_eq!(viewer.path.route, expected);
        assert_eq!(peer.path.route, expected);
        let connected = Instant::now();
        let sender = paced.then(|| {
            let sender = peer.video_sender();
            sender.set_rate_hints(rate_kbps, fps);
            sender.set_wire_clock_origin(connected);
            sender.set_sliding_rlnc_enabled(rlnc);
            assert_eq!(
                sender.is_sliding_rlnc_enabled(),
                rlnc,
                "unexpected FEC override"
            );
            sender
        });
        // The datagram receive task owns the other strong references. Never
        // keep the session alive with the probe itself.
        let latency = Arc::downgrade(&viewer.latency_tracker());
        let local_drops = Arc::downgrade(&viewer.local_drop_counter());
        let run = Duration::from_secs(u64::from(secs));
        let (mut tick, timer) = source_clock(connected, fps);
        let mut source_gaps = vec![];
        let mut previous_send = None;
        let mut pending = BTreeMap::new();
        let mut lat = vec![];
        let mut gaps = vec![];
        let mut long_gaps = vec![];
        let mut last_rx = connected;
        let mut last_id = 0;
        let mut attempts = 0u32;
        let mut not_admitted = 0u32;
        let mut sent = 0u32;
        let mut keyframes_sent = 0u32;
        let mut recovered = 0u32;
        let mut first_us = None;
        let mut lost = 0u32;
        let mut payload_bytes = 0u64;
        let mut requested_idr = false;
        let mut idr_requests = 0u32;
        let mut stalls = Vec::new();
        let mut local_queue_us = Vec::new();
        let mut source_shards = 0u64;
        let hold_start = connected + Duration::from_millis(500);
        let hold_end = hold_start + Duration::from_millis(u64::from(hold_ms));
        loop {
            if connected.elapsed() >= run
                && (pending.is_empty() || connected.elapsed() >= run + Duration::from_secs(1))
            {
                break;
            }
            assert!(
                last_rx.elapsed() < Duration::from_secs(3),
                "media stopped progressing"
            );
            let consume = hold_ms == 0 || !(hold_start..hold_end).contains(&Instant::now());
            tokio::select! {
                next=tick.recv()=>{
                    next.expect("frame source stopped");
                    if connected.elapsed()>=run {continue;}
                    let id=attempts+1;
                    let key=std::mem::take(&mut requested_idr) || attempts%fps==0;
                    let data=synthetic(id,key,key_kib as usize * 1024);
                    let now=Instant::now();
                    if let Some(previous) = previous_send.replace(now) {
                        source_gaps.push(now.duration_since(previous).as_micros() as u64);
                    }
                    let stamp=(u64::from(attempts)*90_000/u64::from(fps)) as u32;
                    attempts+=1;
                    let meta=FrameMeta{
                        codec:2,display_index:0,frame_id:id,rtp_ts_90k:stamp,
                        keyframe:key,new_frame:true
                    };
                    let queued=if let Some(sender)=&sender {
                        let elapsed=now.duration_since(connected);
                        let info=FrameTelemetryV2{
                            protocol_v2:true,send_ts_ms_low:elapsed.as_millis() as u16,
                            session_clock_us:elapsed.as_micros() as u32,..Default::default()
                        };
                        sender.send_video_frame_v2_paced(&data,meta,info).await.unwrap()
                    }else{
                        peer.send_video_frame(&data,meta).unwrap()
                    };
                    if queued==0 {
                        assert!(paced,"immediate sender declined a synthetic frame");
                        // Keep the ID hole, just as the host does. Model a new
                        // keyframe at the next source opportunity. No encoder
                        // or route-specific cooldown is simulated.
                        not_admitted+=1;
                        requested_idr=true;
                        continue;
                    }
                    source_shards+=queued as u64;
                    pending.insert(id,(now,data,key));
                    sent+=1;
                    keyframes_sent+=u32::from(key);
                }
                frame=viewer.recv_video_frame_timed(), if consume=>{
                    let now=Instant::now();
                    let (frame, wait)=frame.expect("viewer closed");
                    local_queue_us.push(wait.as_micros() as u64);
                    if frame.frame_id>last_id+1 && stalls.len()<16 {
                        let q=viewer.video_queue_totals();
                        let lost_sent=pending.range(..frame.frame_id).count() as u32;
                        stalls.push(json!({
                            "not_admitted":frame.frame_id-last_id-1-lost_sent,"sent_missing":lost_sent,
                            "at_ms": now.duration_since(connected).as_millis() as u64,
                            "last":last_id,"next":frame.frame_id,"resumed_with_idr":frame.keyframe,
                            "gap_us":now.duration_since(last_rx).as_micros() as u64,
                            "queue_us":wait.as_micros() as u64,"overflow":q.overflow,
                            "waiting_for_idr":q.waiting_for_idr,"superseded":q.superseded,
                            "sender_overflow_shards":peer.pacer_stats().dropped_queue_overflow
                        }));
                    }
                    assert!(frame.frame_id>last_id,"duplicate or reversed output");
                    last_id=frame.frame_id;
                    let (tx_at,data,key)=pending.remove(&last_id).expect("unmatched frame");
                    while pending.first_key_value().is_some_and(|(id,_)| *id<last_id) {
                        pending.pop_first();
                        lost+=1;
                    }
                    assert_eq!(frame.keyframe,key);
                    assert_eq!(frame.rtp_ts_90k,(u64::from(last_id-1)*90_000/u64::from(fps)) as u32);
                    if paced {assert!(frame.protocol_v2);}
                    recovered+=u32::from(frame.recovered_by_fec);
                    assert!(frame.data.as_ref()==data.as_slice(),"mismatched payload for {last_id}");
                    payload_bytes+=data.len() as u64;
                    lat.push(now.duration_since(tx_at).as_micros() as u64);
                    if first_us.is_some() {
                        let gap=now.duration_since(last_rx);
                        if gap>Duration::from_millis(100) {
                            long_gaps.push(now.duration_since(connected));
                        }
                        gaps.push(gap.as_micros() as u64);
                    }
                    first_us.get_or_insert(now.duration_since(connect).as_micros() as u64);
                    last_rx=now;
                }
                msg=peer.recv_control()=>{
                    if let Some(qlink_proto::control::ControlPayload::RequestIdr(_))=msg.expect("host closed").payload {
                        requested_idr=true;
                        idr_requests+=1;
                    }
                }
            }
        }
        drop(tick);
        lost += pending.len() as u32;
        let received = lat.len() as u32;
        assert_eq!(attempts, sent + not_admitted);
        assert_eq!(sent, received + lost);
        let totals = viewer.net_metrics().shard_totals;
        let tx_stats = peer.pacer_stats();
        let q = viewer.video_queue_totals();
        let queued = viewer.video_queue_snapshot().depth as u64;
        assert_eq!(q.accepted, u64::from(received) + q.superseded + queued);
        let before_queue = u64::from(sent)
            .checked_sub(q.offered())
            .expect("unexpected duplicate");
        assert_eq!(
            u64::from(lost),
            before_queue + q.superseded + q.waiting_for_idr + q.overflow + queued
        );
        let late = lat.iter().filter(|&&us| us > 100_000).count() as u64;
        // Completion gaps and late frames have different denominators. A
        // source pause can produce a long gap with no late delivery at all.
        let mut left = 0;
        let mut worst_window = 0;
        for (right, &end) in long_gaps.iter().enumerate() {
            while end - long_gaps[left] >= Duration::from_secs(600) {
                left += 1;
            }
            worst_window = worst_window.max(right + 1 - left);
        }
        let close_at = Instant::now();
        viewer.close();
        peer.close();
        drop((sender, viewer, peer));
        let released = tokio::time::timeout(Duration::from_secs(3), async {
            while latency.upgrade().is_some() || local_drops.upgrade().is_some() {
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        })
        .await
        .is_ok();
        let release_us = close_at.elapsed().as_micros() as u64;
        tokio::task::spawn_blocking(move || timer.join().unwrap())
            .await
            .unwrap();
        let row = json!({"round":round+1,"route":format!("{expected:?}"),"seconds":secs,"target_fps":fps,
            "connect_us":connected.duration_since(connect).as_micros() as u64,"first_complete_us":first_us.unwrap(),
            "reader_released":released,"reader_release_observed_us":release_us,
            "hold_ms":hold_ms,"idr_requests":idr_requests,"keyframes_sent":keyframes_sent,
            "paced":paced,"sliding_rlnc_enabled":rlnc,"idr_kib":key_kib,
            "pacer":{"hint_kbps":paced.then_some(rate_kbps),"frames_enqueued":tx_stats.frames_enqueued,
                "shards_dispatched":tx_stats.shards_sent,"lan_bypass_frames":tx_stats.lan_bypass_frames},
            "attempts":attempts,"not_admitted":not_admitted,"fec_recovered":recovered,
            "over_100ms_or_missing":late+u64::from(lost+not_admitted),"first_gaps":stalls,
            "completion_gap_over_100ms":long_gaps.len(),"max_gap_count_over_100ms_in_600s":worst_window,
            "source_shards":source_shards,"sender_overflow_shards":tx_stats.dropped_queue_overflow,
            "missing_before_queue":before_queue,"local_queue_us":percentiles(local_queue_us),
            "frame_queue":{"accepted":q.accepted,"superseded":q.superseded,"overflow":q.overflow,
                "waiting_for_idr":q.waiting_for_idr,"peak_depth":q.peak_depth,"at_stop":queued},
            "last_published_totals":{"confirmed_missing":totals.confirmed_missing,
                "expired_missing":totals.expired_missing,"unverified":totals.unverified,
                "unknown_frame_gaps":totals.unknown_frame_gaps},
            "source_gap_us":percentiles(source_gaps), "source_slots_missed":(fps*secs).saturating_sub(attempts),
            "sent":sent,"complete":received,"missing":lost,"verified_bytes":payload_bytes,
            "send_to_complete_us":percentiles(lat),"complete_gap_us":percentiles(gaps)});
        println!("SOAK {row}");
        rows.push(row);
        let pause = Duration::from_millis(500).saturating_sub(close_at.elapsed());
        tokio::time::sleep(pause).await;
    }
    host.abort();
    hub.abort();
    let _ = host.await;
    let _ = hub.await;
    let active_ms = start.elapsed().as_millis() as u64;
    if drain_secs > 0 {
        println!("SOAK idle tail {drain_secs}s after all sessions closed");
        tokio::time::sleep(Duration::from_secs(drain_secs.into())).await;
    }
    let evidence = json!({"wall_ms":start.elapsed().as_millis() as u64,"active_ms":active_ms,
        "drain_secs":drain_secs,"sessions":rows});
    if let Some(dir) = std::env::var_os("QLINK_EVIDENCE_DIR") {
        std::fs::create_dir_all(&dir).unwrap();
        let out = std::path::PathBuf::from(dir).join(format!("soak-{rounds}x{secs}-{fps}fps.json"));
        std::fs::write(out, serde_json::to_vec_pretty(&evidence).unwrap()).unwrap();
    }
    for r in &rows {
        assert_eq!(r["reader_released"], true, "receiver retained after close");
        let complete = r["complete"].as_u64().unwrap();
        let attempts = r["attempts"].as_u64().unwrap();
        assert!(
            100 * attempts >= 90 * u64::from(fps * secs),
            "source timer starved"
        );
        assert!(
            complete * 1000 >= attempts * 995,
            "completion below 99.5% of attempts"
        );
        assert!(
            r["complete_gap_us"]["max"].as_u64().unwrap() < 1_000_000,
            "one-second media stall"
        );
    }
}
