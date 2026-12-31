//! The same 3-of-72 trace as the decoder regression, over local QUIC.
//! Advancing the mux epoch is a deterministic accounting boundary, not a
//! physical network handover. No desktop, device, or external service.
mod support;

use qlink_core::host::{run_host_agent, HostAgentConfig, HostPeer};
use qlink_core::viewer::{ViewerConnectOptions, ViewerSession};
use qlink_core::{DeviceIdentity, FrameMeta, RouteKind};
use qlink_media::fec::encode_frame;
use qlink_proto::control::{ControlPayload, TelemetryFeedback};
use std::time::Duration;
use tokio::sync::mpsc;
use tokio::time::timeout;

async fn send_frame(peer: &HostPeer, viewer: &mut ViewerSession, id: u32, omit: bool) {
    let data = vec![id as u8; 4000];
    let meta = FrameMeta {
        codec: 2,
        display_index: 0,
        frame_id: id,
        rtp_ts_90k: id * 3600,
        keyframe: id == 1,
        new_frame: true,
    };
    let packets = encode_frame(&data, meta, 0.25).unwrap();
    assert_eq!(packets.len(), 6);
    for packet in packets.into_iter().skip(usize::from(omit)) {
        peer.conn.send_datagram(packet).unwrap();
    }
    let output = timeout(Duration::from_secs(2), viewer.recv_video_frame())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(output.frame_id, id);
    assert_eq!(output.data.as_ref(), data.as_slice());
    assert_eq!(output.recovered_by_fec, omit);
}

async fn next_feedback(peer: &mut HostPeer) -> TelemetryFeedback {
    loop {
        if let Some(ControlPayload::Telemetry(t)) = peer.recv_control().await.unwrap().payload {
            return t;
        }
    }
}

async fn trace(force_relay: bool) {
    let (addr, hub) = support::loopback_hub(true, 200).await;
    let url = format!("ws://{}/ws", addr.ws_addr);
    let host_id = DeviceIdentity::generate();
    let (tx, mut rx) = mpsc::channel(4);
    let grace = Duration::from_millis(1200);
    let host = tokio::spawn(run_host_agent(
        host_id.clone(),
        HostAgentConfig {
            hub_ws_url: url.clone(),
            hostname: "path-feedback".into(),
            os_name: "test".into(),
            p2p_grace: grace,
        },
        tx,
    ));
    tokio::time::sleep(Duration::from_millis(300)).await;
    let mut viewer = ViewerSession::connect(
        &DeviceIdentity::generate(),
        ViewerConnectOptions {
            hub_ws_url: url,
            stun_addr: Some(addr.stun_addr),
            target_device_id: host_id.device_id,
            force_relay,
            allow_cf_relay: false,
            p2p_grace: grace,
        },
    )
    .await
    .unwrap();
    let mut peer = rx.recv().await.unwrap();
    let expected = if force_relay {
        RouteKind::RelayBackup
    } else {
        RouteKind::LanDirect
    };
    assert_eq!(viewer.path.route, expected);
    assert_eq!(peer.path.route, expected);
    for id in 1..=12 {
        send_frame(&peer, &mut viewer, id, id >= 10).await;
    }
    let mut missing = 0;
    let mut packets = 0;
    let mut recovered = 0;
    let settled = loop {
        let t = next_feedback(&mut peer).await;
        missing += t.confirmed_missing_shards;
        packets += t.rx_packets_delta;
        recovered += t.fec_recovered_packets;
        assert_eq!(t.rx_packets_delta, t.received_packets);
        if missing >= 3 && packets >= 69 {
            break t;
        }
    };
    assert_eq!((missing, packets, recovered), (3, 69, 3));
    assert_eq!(settled.transport_sent_packets, 72);
    assert!((settled.transport_loss_percent - 4.166667).abs() < 1e-5);
    assert_eq!(settled.fec_unrecoverable_percent, 0.);
    let old = viewer.net_metrics();
    assert_eq!(old.shard_totals.confirmed_missing, 3);
    assert_eq!(old.shard_totals.expired_missing, 0);
    let epoch = viewer.mux_handle().bump_path_epoch();
    let fresh = loop {
        let t = next_feedback(&mut peer).await;
        if t.path_epoch == epoch {
            break t;
        }
    };
    assert_eq!(fresh.transport_sent_packets, 0);
    assert_eq!(fresh.transport_loss_percent, 0.);
    assert_eq!(viewer.net_metrics().shard_totals, old.shard_totals);
    // The reference survives the accounting transition: no new IDR.
    send_frame(&peer, &mut viewer, 13, false).await;
    let next = loop {
        let t = next_feedback(&mut peer).await;
        assert_eq!(t.path_epoch, epoch);
        assert_eq!(t.confirmed_missing_shards, 0);
        if t.transport_sent_packets >= 6 {
            break t;
        }
    };
    assert_eq!(next.transport_sent_packets, 6);
    assert_eq!(next.transport_loss_percent, 0.);
    println!("{expected:?} received={packets} repaired={recovered} confirmed={missing} loss={:.4}% after_switch={:.4}%", settled.transport_loss_percent, next.transport_loss_percent);
    viewer.close();
    peer.close();
    host.abort();
    hub.abort();
    let _ = host.await;
    let _ = hub.await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn feedback_matches_repair_accounting_on_direct_and_relay() {
    for force_relay in [false, true] {
        timeout(Duration::from_secs(20), trace(force_relay))
            .await
            .unwrap();
    }
}
