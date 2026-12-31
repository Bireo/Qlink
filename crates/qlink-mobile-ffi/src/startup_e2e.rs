//! Uses the real callback order and real 30 s deadline without a physical viewer.
use super::*;
use qlink_core::host::{run_host_agent, HostAgentConfig};
use qlink_core::FrameMeta;
use qlink_hub::{accounts::AccountStore, security::SecurityConfig, HubArgs};
use std::sync::atomic::{AtomicPtr, AtomicU32, AtomicU64, Ordering};

struct Sink {
    client: AtomicPtr<QlinkClient>,
    epoch: AtomicU64,
    attempt: AtomicU64,
    frames: AtomicU32,
    receipt: u32,
    error: Mutex<Option<(Instant, String)>>,
    evidence: Mutex<Option<String>>,
}
struct ClientGuard<'a>(&'a Sink);
impl Drop for ClientGuard<'_> {
    fn drop(&mut self) {
        // Keep the sink alive while destroy drains callbacks.
        unsafe {
            qlink_client_destroy(self.0.client.load(Ordering::Acquire));
        }
    }
}

unsafe extern "C" fn on_state(
    ud: *mut c_void,
    code: i32,
    _route: *const c_char,
    detail: *const c_char,
) {
    let s = &*ud.cast::<Sink>();
    if code == QLINK_STATE_CONNECTED {
        let client = s.client.load(Ordering::Acquire);
        let epoch = qlink_client_connection_epoch(client);
        let attempt = qlink_client_transport_attempt(client, epoch);
        s.epoch.store(epoch, Ordering::Release);
        s.attempt.store(attempt, Ordering::Release);
        qlink_client_record_output_for_transport(client, startup::EXPECT_OUTPUT, 0, epoch, attempt);
    } else if code == QLINK_STATE_ERROR {
        if let Ok(mut error) = s.error.lock() {
            *error = Some((
                Instant::now(),
                std::ffi::CStr::from_ptr(detail)
                    .to_string_lossy()
                    .into_owned(),
            ));
        }
    }
}

unsafe extern "C" fn on_video(
    ud: *mut c_void,
    _codec: u8,
    _kf: bool,
    _id: u32,
    _ts: u32,
    _data: *const u8,
    _len: usize,
) {
    let s = &*ud.cast::<Sink>();
    if s.frames.fetch_add(1, Ordering::AcqRel) == 0 {
        let client = s.client.load(Ordering::Acquire);
        let epoch = s.epoch.load(Ordering::Acquire);
        let attempt = s.attempt.load(Ordering::Acquire);
        // A decoder submission is not itself a native ready callback.
        qlink_client_record_decode_present_for_transport(client, 1., 1., epoch, attempt);
        if s.receipt != 0 {
            qlink_client_record_output_for_transport(client, s.receipt, 0, epoch, attempt);
        }
    }
}

unsafe extern "C" fn on_event(ud: *mut c_void, raw: *const c_char) {
    let s = &*ud.cast::<Sink>();
    let Ok(val) =
        serde_json::from_slice::<serde_json::Value>(std::ffi::CStr::from_ptr(raw).to_bytes())
    else {
        return;
    };
    if let Some(kind) = val.get("ready_evidence").and_then(|x| x.as_str()) {
        if let Ok(mut value) = s.evidence.lock() {
            *value = Some(kind.to_owned());
        }
    }
}

async fn run_case(video: bool, receipt: u32, retry_on_relay: bool) {
    let store = AccountStore::open(None).unwrap();
    store
        .set_relay_policy(Some(retry_on_relay), Some(false))
        .unwrap();
    let (bound, hub) = qlink_hub::start_hub_with_accounts(
        HubArgs {
            ws_bind: "127.0.0.1:0".parse().unwrap(),
            stun_bind: "127.0.0.1:0".parse().unwrap(),
            relay_bind: "127.0.0.1:0".parse().unwrap(),
            public_host: "127.0.0.1".into(),
            relay_max_mbps: 100,
        },
        store,
        SecurityConfig::default(),
    )
    .await
    .unwrap();
    let url = format!("ws://{}/ws", bound.ws_addr);
    let host = DeviceIdentity::generate();
    let (tx, mut rx) = tokio::sync::mpsc::channel(4);
    let task = tokio::spawn(run_host_agent(
        host.clone(),
        HostAgentConfig {
            hub_ws_url: url.clone(),
            hostname: "first-frame".into(),
            os_name: "test".into(),
            p2p_grace: Duration::from_millis(1200),
        },
        tx,
    ));
    tokio::time::sleep(Duration::from_millis(300)).await;
    let client = unsafe { qlink_client_create(std::ptr::null()) };
    assert!(!client.is_null());
    let sink = Box::new(Sink {
        client: AtomicPtr::new(client),
        epoch: AtomicU64::new(0),
        attempt: AtomicU64::new(0),
        frames: AtomicU32::new(0),
        receipt,
        error: Mutex::new(None),
        evidence: Mutex::new(None),
    });
    let guard = ClientGuard(&sink);
    let ud = (&*sink as *const Sink).cast_mut().cast();
    let url = CString::new(url).unwrap();
    let target = CString::new(host.device_id).unwrap();
    let stun = CString::new(bound.stun_addr.to_string()).unwrap();
    let start = Instant::now();
    unsafe {
        qlink_client_set_allow_pure_relay(client, retry_on_relay);
        qlink_client_set_event_callback(client, ud, Some(on_event));
        assert_eq!(
            qlink_client_connect_ex(
                client,
                url.as_ptr(),
                target.as_ptr(),
                stun.as_ptr(),
                false,
                false,
                QlinkCallbacks {
                    user_data: ud,
                    on_state: Some(on_state),
                    on_video_frame: Some(on_video),
                    on_audio_pcm: None,
                    on_telemetry: None
                }
            ),
            0
        );
    }
    let mut peer = tokio::time::timeout(Duration::from_secs(8), rx.recv())
        .await
        .unwrap()
        .unwrap();
    let mut tick = tokio::time::interval(Duration::from_millis(100));
    tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    let mut id = 0;
    let mut requested = false;
    while start.elapsed() < VIEWER_CONNECT_BUDGET + Duration::from_millis(1800) {
        tokio::select! {
            _=tick.tick()=>{
                if sink.error.lock().unwrap().is_some() {break;}
                if !requested && start.elapsed() >= Duration::from_secs(6) {
                    requested=true;
                    let epoch=sink.epoch.load(Ordering::Acquire);
                    let attempt=sink.attempt.load(Ordering::Acquire);
                    let accepted=unsafe { qlink_client_retry_startup_relay_for_transport(client,epoch,attempt) };
                    assert_eq!(accepted,retry_on_relay);
                    if accepted {
                        assert_eq!(peer.path.route,RouteKind::LanDirect);
                        let next=tokio::time::timeout(Duration::from_secs(7),rx.recv()).await.unwrap().unwrap();
                        assert_eq!(next.path.route,RouteKind::RelayBackup);
                        assert_eq!(unsafe { qlink_client_connection_epoch(client) },epoch);
                        peer=next;
                    }
                }
                if video && start.elapsed()<VIEWER_CONNECT_BUDGET-Duration::from_millis(200) {
                    id+=1;
                    peer.send_video_frame(&[5;3800],FrameMeta{
                        codec:1,display_index:0,frame_id:id,rtp_ts_90k:id*9000,keyframe:id%10==1,new_frame:true
                    }).unwrap();
                }
            }
            msg=peer.recv_control()=>if msg.is_none(){break;}
        }
    }
    tokio::time::sleep(Duration::from_millis(100)).await;
    let actual = sink.error.lock().unwrap().clone();
    assert!(requested);
    assert_eq!(
        sink.attempt.load(Ordering::Acquire),
        if retry_on_relay { 2 } else { 1 }
    );
    assert_eq!(sink.frames.load(Ordering::Acquire) > 0, video);
    let evidence = sink.evidence.lock().unwrap().clone();
    println!(
        "startup video={video} retry={retry_on_relay} receipt={receipt} evidence={evidence:?} error_after_ms={:?}",
        actual
            .as_ref()
            .map(|(at, _)| at.saturating_duration_since(start).as_millis())
    );
    if receipt == 0 {
        let (at, why) = actual.expect("the real dial timer must close an unready stream");
        let elapsed = at.saturating_duration_since(start);
        assert!(
            elapsed >= VIEWER_CONNECT_BUDGET
                && elapsed < VIEWER_CONNECT_BUDGET + Duration::from_millis(1500),
            "{elapsed:?}"
        );
        assert!(why.contains(if video {
            "画面就绪超时"
        } else {
            "视频首帧超时"
        }));
        assert_eq!(evidence, None);
        assert_eq!(
            unsafe { qlink_client_transport_attempt(client, sink.epoch.load(Ordering::Acquire)) },
            0
        );
    } else {
        assert!(actual.is_none());
        assert!(start.elapsed() >= VIEWER_CONNECT_BUDGET + Duration::from_secs(1));
        assert_eq!(
            evidence.as_deref(),
            Some(if receipt == startup::SURFACE_READY {
                "surface_ready"
            } else {
                "layer_submitted"
            })
        );
    }
    drop(guard);
    drop(sink);
    peer.close();
    task.abort();
    hub.abort();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn loopback_first_output_obeys_one_real_deadline_at_the_c_abi() {
    tokio::time::timeout(Duration::from_secs(50), async {
        tokio::join!(
            run_case(false, 0, false),
            run_case(false, 0, true),
            run_case(true, 0, false),
            run_case(true, startup::SURFACE_READY, false),
            run_case(true, startup::LAYER_SUBMITTED, false)
        );
    })
    .await
    .unwrap();
}
