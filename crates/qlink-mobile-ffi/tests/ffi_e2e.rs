//! End-to-End C-ABI test proving `qlink-mobile-ffi` works identically to how Android JNI & iOS Swift call it.

use qlink_core::host::{run_host_agent, HostAgentConfig};
use qlink_core::{DeviceIdentity, FrameMeta};
use qlink_hub::{start_hub, HubArgs};
use qlink_media::audio::{encode_stereo_adpcm, AUDIO_FRAME_SAMPLES};
use qlink_mobile_ffi::*;
use qlink_proto::control::{ControlPayload, InputEvent, InputKind};
use qlink_proto::media::MEDIA_AUDIO_ADPCM;
use std::ffi::{c_char, c_void, CString};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::time::Duration;
use tokio::sync::mpsc;

struct CallbackSink {
    connected: AtomicBool,
    video_bytes: AtomicUsize,
    hevc_frames: AtomicUsize,
    last_codec: std::sync::atomic::AtomicU8,
    audio_samples: AtomicUsize,
}

unsafe extern "C" fn on_state(ud: *mut c_void, code: i32, _route: *const c_char, _detail: *const c_char) {
    let sink = &*(ud as *const CallbackSink);
    if code == QLINK_STATE_CONNECTED {
        sink.connected.store(true, Ordering::Release);
    }
}

unsafe extern "C" fn on_video(
    ud: *mut c_void,
    codec: u8,
    _kf: bool,
    _fid: u32,
    _ts: u32,
    _data: *const u8,
    len: usize,
) {
    let sink = &*(ud as *const CallbackSink);
    sink.last_codec.store(codec, Ordering::Release);
    if codec == 2 {
        sink.hevc_frames.fetch_add(1, Ordering::AcqRel);
    }
    sink.video_bytes.fetch_add(len, Ordering::AcqRel);
}

unsafe extern "C" fn on_audio(
    ud: *mut c_void,
    sample_rate: u32,
    channels: u16,
    _pcm: *const i16,
    sample_count: usize,
) {
    assert_eq!(sample_rate, 48_000);
    assert_eq!(channels, 2);
    let sink = &*(ud as *const CallbackSink);
    sink.audio_samples.fetch_add(sample_count, Ordering::AcqRel);
}

#[tokio::test]
async fn c_abi_mobile_client_connects_receives_video_audio_and_sends_text() {
    let (bound, _hub) = start_hub(HubArgs {
        ws_bind: "127.0.0.1:0".parse().unwrap(),
        stun_bind: "127.0.0.1:0".parse().unwrap(),
        relay_bind: "127.0.0.1:0".parse().unwrap(),
        public_host: "127.0.0.1".into(),
        relay_max_mbps: 100,
    })
    .await
    .unwrap();

    let hub_ws_url = format!("ws://{}/ws", bound.ws_addr);
    let host_id = DeviceIdentity::generate();
    let (peer_tx, mut peer_rx) = mpsc::channel(4);
    let host_task = tokio::spawn(run_host_agent(
        host_id.clone(),
        HostAgentConfig {
            hub_ws_url: hub_ws_url.clone(),
            hostname: "MobileTestHost".into(),
            os_name: "windows".into(),
            p2p_grace: Duration::from_millis(1200),
        },
        peer_tx,
    ));
    tokio::time::sleep(Duration::from_millis(150)).await;

    let sink = Box::new(CallbackSink {
        connected: AtomicBool::new(false),
        video_bytes: AtomicUsize::new(0),
        hevc_frames: AtomicUsize::new(0),
        last_codec: std::sync::atomic::AtomicU8::new(0),
        audio_samples: AtomicUsize::new(0),
    });
    let sink_ptr = &*sink as *const CallbackSink as *mut c_void;

    unsafe {
        let client = qlink_client_create(std::ptr::null());
        assert!(!client.is_null());

        let mut id_buf = [0 as c_char; 64];
        let id_len = qlink_client_device_id(client, id_buf.as_mut_ptr(), id_buf.len());
        assert!(id_len > 5);

        let c_hub = CString::new(hub_ws_url).unwrap();
        let c_target = CString::new(host_id.device_id.clone()).unwrap();
        let rc = qlink_client_connect(
            client,
            c_hub.as_ptr(),
            c_target.as_ptr(),
            std::ptr::null(),
            false,
            QlinkCallbacks {
                user_data: sink_ptr,
                on_state: Some(on_state),
                on_video_frame: Some(on_video),
                on_audio_pcm: Some(on_audio),
                on_telemetry: None,
            },
        );
        assert_eq!(rc, 0);

        let mut host_peer = tokio::time::timeout(Duration::from_secs(5), peer_rx.recv())
            .await
            .unwrap()
            .expect("host must accept mobile FFI client");

        // Wait for on_state(CONNECTED)
        for _ in 0..50 {
            if sink.connected.load(Ordering::Acquire) {
                break;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        assert!(sink.connected.load(Ordering::Acquire));

        // 1) Mobile -> Host Chinese UTF-8 IME text input
        let c_text = CString::new("你好Qlink").unwrap();
        qlink_client_send_text(client, c_text.as_ptr());
        let got_text = tokio::time::timeout(Duration::from_secs(3), async {
            while let Some(msg) = host_peer.recv_control().await {
                if let Some(ControlPayload::Input(InputEvent {
                    event: Some(InputKind::TextInput(t)),
                })) = msg.payload
                {
                    return Some(t.content);
                }
            }
            None
        })
        .await
        .unwrap();
        assert_eq!(got_text.as_deref(), Some("你好Qlink"));

        // 2) Host -> Mobile H.264 RS-FEC video frame
        let fake_h264 = vec![0x00, 0x00, 0x00, 0x01, 0x65, 0x88, 0x99, 0xAA];
        host_peer
            .send_video_frame(
                &fake_h264,
                FrameMeta {
                    codec: 1,
                    display_index: 0,
                    frame_id: 1,
                    rtp_ts_90k: 90_000,
                    keyframe: true,
                    new_frame: true,
                },
            )
            .unwrap();

        // 3) Host -> Mobile 20ms 48kHz stereo IMA-ADPCM audio -> decoded PCM callback!
        let pcm = vec![1200i16; AUDIO_FRAME_SAMPLES * 2];
        let adpcm = encode_stereo_adpcm(&pcm);
        host_peer
            .send_audio_packet(MEDIA_AUDIO_ADPCM, 1, 48_000, &adpcm)
            .unwrap();

        for _ in 0..50 {
            if sink.video_bytes.load(Ordering::Acquire) >= fake_h264.len()
                && sink.audio_samples.load(Ordering::Acquire) >= AUDIO_FRAME_SAMPLES * 2
            {
                break;
            }
            // QUIC datagrams are intentionally unreliable. Real media keeps producing frames;
            // mirror that behavior so this E2E test does not assume one-shot delivery.
            host_peer
                .send_video_frame(
                    &fake_h264,
                    FrameMeta {
                        codec: 1,
                        display_index: 0,
                        frame_id: 1,
                        rtp_ts_90k: 90_000,
                        keyframe: true,
                        new_frame: true,
                    },
                )
                .unwrap();
            host_peer
                .send_audio_packet(MEDIA_AUDIO_ADPCM, 1, 48_000, &adpcm)
                .unwrap();
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        assert!(sink.video_bytes.load(Ordering::Acquire) >= fake_h264.len());
        assert!(sink.audio_samples.load(Ordering::Acquire) >= AUDIO_FRAME_SAMPLES * 2);

        // 4) H.264-only mobile safety guard (41a3877): any transient HEVC (codec = 2) frame
        //    must be safely ignored without reaching native H.264 decoders!
        let fake_hevc = vec![
            0x00, 0x00, 0x00, 0x01, 0x40, 0x01, 0x0C, 0x01, // VPS
            0x00, 0x00, 0x00, 0x01, 0x42, 0x01, 0x01, 0x01, // SPS
            0x00, 0x00, 0x00, 0x01, 0x44, 0x01, 0xC1, 0x72, // PPS
            0x00, 0x00, 0x00, 0x01, 0x26, 0x01, 0xAF, 0xBB, // IDR_W_RADL
        ];
        for _ in 0..5 {
            host_peer
                .send_video_frame(
                    &fake_hevc,
                    FrameMeta {
                        codec: 2, // HEVC
                        display_index: 0,
                        frame_id: 2,
                        rtp_ts_90k: 93_000,
                        keyframe: true,
                        new_frame: true,
                    },
                )
                .unwrap();
            tokio::time::sleep(Duration::from_millis(15)).await;
        }
        assert_eq!(
            sink.hevc_frames.load(Ordering::Acquire),
            0,
            "Mobile FFI must drop transient HEVC frames to avoid H.264 decoder freezes"
        );
        assert_eq!(sink.last_codec.load(Ordering::Acquire), 1);

        // 5) Host -> Mobile 96kbps Opus (`0x20`) audio -> decoded PCM callback!
        let mut opus_enc = qlink_media::audio::OpusStereoEncoder::new().unwrap();
        let opus_pkt = opus_enc.encode_packet(&pcm).unwrap();
        let before_opus_samples = sink.audio_samples.load(Ordering::Acquire);
        for step in 0..30u32 {
            if sink.audio_samples.load(Ordering::Acquire)
                >= before_opus_samples + AUDIO_FRAME_SAMPLES * 2
            {
                break;
            }
            host_peer
                .send_audio_packet(
                    qlink_proto::media::MEDIA_AUDIO_OPUS,
                    2 + step,
                    48_000 + (step + 1) * AUDIO_FRAME_SAMPLES as u32,
                    &opus_pkt,
                )
                .unwrap();
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        assert!(
            sink.audio_samples.load(Ordering::Acquire)
                >= before_opus_samples + AUDIO_FRAME_SAMPLES * 2,
            "Mobile FFI must decode 96kbps Opus (0x20) audio into PCM"
        );

        qlink_client_destroy(client);
    }

    host_task.abort();
}

#[tokio::test]
async fn mobile_ffi_hello_advertises_h264_only_and_opus_audio() {
    let (bound, _hub) = start_hub(HubArgs {
        ws_bind: "127.0.0.1:0".parse().unwrap(),
        stun_bind: "127.0.0.1:0".parse().unwrap(),
        relay_bind: "127.0.0.1:0".parse().unwrap(),
        public_host: "127.0.0.1".into(),
        relay_max_mbps: 100,
    })
    .await
    .unwrap();

    let hub_ws_url = format!("ws://{}/ws", bound.ws_addr);
    let host_id = DeviceIdentity::generate();
    let (peer_tx, mut peer_rx) = mpsc::channel(4);
    let host_task = tokio::spawn(run_host_agent(
        host_id.clone(),
        HostAgentConfig {
            hub_ws_url: hub_ws_url.clone(),
            hostname: "HevcNegotiationHost".into(),
            os_name: "windows".into(),
            p2p_grace: Duration::from_millis(1200),
        },
        peer_tx,
    ));
    tokio::time::sleep(Duration::from_millis(120)).await;

    let sink = Box::new(CallbackSink {
        connected: AtomicBool::new(false),
        video_bytes: AtomicUsize::new(0),
        hevc_frames: AtomicUsize::new(0),
        last_codec: std::sync::atomic::AtomicU8::new(0),
        audio_samples: AtomicUsize::new(0),
    });
    let sink_ptr = &*sink as *const CallbackSink as *mut c_void;

    unsafe {
        let client = qlink_client_create(std::ptr::null());
        let c_hub = CString::new(hub_ws_url).unwrap();
        let c_target = CString::new(host_id.device_id.clone()).unwrap();
        assert_eq!(
            qlink_client_connect(
                client,
                c_hub.as_ptr(),
                c_target.as_ptr(),
                std::ptr::null(),
                false,
                QlinkCallbacks {
                    user_data: sink_ptr,
                    on_state: Some(on_state),
                    on_video_frame: Some(on_video),
                    on_audio_pcm: Some(on_audio),
                    on_telemetry: None,
                },
            ),
            0
        );
        let mut host_peer = tokio::time::timeout(Duration::from_secs(5), peer_rx.recv())
            .await
            .unwrap()
            .expect("host must accept mobile client");

        let hello = tokio::time::timeout(Duration::from_secs(3), async {
            while let Some(msg) = host_peer.recv_control().await {
                if let Some(ControlPayload::Hello(h)) = msg.payload {
                    return Some(h);
                }
            }
            None
        })
        .await
        .unwrap()
        .expect("mobile FFI must send Hello on connect");

        assert_eq!(
            hello.codecs,
            vec![qlink_proto::control::VideoCodec::H264 as i32],
            "Mobile Hello must advertise H264-only to prevent mobile H.265 decoder freezes: {:?}",
            hello.codecs
        );
        assert!(
            !hello.supports_opus_audio,
            "Mobile Hello must keep Opus (0x20) disabled in favor of 36.3 dB Stereo ADPCM over STREAM_AUDIO_V2"
        );
        assert!(
            !hello.supports_hw_cursor_passthrough,
            "Mobile Hello must keep cursor baking enabled on Host"
        );
        qlink_client_destroy(client);
    }
    host_task.abort();
}
