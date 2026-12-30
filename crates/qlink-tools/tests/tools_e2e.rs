//! End-to-End integration tests for Qlink Phase 3 QUIC Multi-Stream Efficiency Suite:
//!   1. Port Mapping / 内网穿透 (1 local TCP -> 1 QUIC Bi-Stream)
//!   2. Persistent Remote Terminal (Windows ConPTY + detach/reattach + 256 KiB scrollback replay)
//!   3. Resumable File Transfer + Directory Listing + Path Traversal Guard + BLAKE3 check
//!   4. Bidirectional Clipboard Sync over Control Stream 0 with anti-echo dedup

use qlink_core::host::{run_host_agent, HostAgentConfig};
use qlink_core::viewer::{ViewerConnectOptions, ViewerSession};
use qlink_core::DeviceIdentity;
use qlink_hub::{start_hub, HubArgs};
use qlink_proto::control::{ControlMessage, ControlPayload};
use qlink_tools::clipboard::ClipboardTracker;
use qlink_tools::file_transfer::{
    download_file_resumable, list_remote_dir, upload_file_resumable,
};
use qlink_tools::port_forward::start_local_port_forward;
use qlink_tools::terminal::{RemoteTerminalClient, TerminalEvent};
use qlink_tools::{spawn_host_tool_dispatcher, ToolHostContext};
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::mpsc;

fn unique_temp_dir(tag: &str) -> std::path::PathBuf {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos();
    let dir = std::env::temp_dir().join(format!("qlink_phase3_{tag}_{nanos}"));
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

#[tokio::test]
async fn e2e_phase3_quic_multistream_efficiency_suite() {
    let (bound, _hub_task) = start_hub(HubArgs {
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
    let viewer_id = DeviceIdentity::generate();

    let (peer_tx, mut peer_rx) = mpsc::channel(4);
    let host_agent = tokio::spawn(run_host_agent(
        host_id.clone(),
        HostAgentConfig {
            hub_ws_url: hub_ws_url.clone(),
            hostname: "Phase3Host".into(),
            os_name: "windows".into(),
            p2p_grace: Duration::from_millis(1200),
        },
        peer_tx,
    ));

    tokio::time::sleep(Duration::from_millis(150)).await;

    let mut viewer = ViewerSession::connect(
        &viewer_id,
        ViewerConnectOptions {
            hub_ws_url,
            stun_addr: Some(bound.stun_addr),
            target_device_id: host_id.device_id.clone(),
            force_relay: false,
            allow_cf_relay: false,
            p2p_grace: Duration::from_millis(1200),
        },
    )
    .await
    .expect("viewer must establish E2EE QUIC connection");

    let mut host_peer = tokio::time::timeout(Duration::from_secs(5), peer_rx.recv())
        .await
        .unwrap()
        .expect("host must accept peer");

    // Mount daemon-level ToolHostContext with sandboxed temp file root
    let host_root = unique_temp_dir("host_root");
    let viewer_dir = unique_temp_dir("viewer_dir");
    let tool_ctx = Arc::new(ToolHostContext::default().with_file_root(host_root.clone()));
    let tool_dispatcher = spawn_host_tool_dispatcher(host_peer.conn.clone(), tool_ctx.clone());

    // =========================================================================
    // 1. PORT MAPPING / 内网穿透 (1 TCP -> 1 QUIC Bi-Stream)
    // =========================================================================
    let echo_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let echo_port = echo_listener.local_addr().unwrap().port();
    let echo_task = tokio::spawn(async move {
        while let Ok((mut sock, _)) = echo_listener.accept().await {
            tokio::spawn(async move {
                let mut buf = [0u8; 4096];
                while let Ok(n) = sock.read(&mut buf).await {
                    if n == 0 {
                        break;
                    }
                    if sock.write_all(&buf[..n]).await.is_err() {
                        break;
                    }
                }
            });
        }
    });

    let fwd = start_local_port_forward(
        viewer.conn.clone(),
        "127.0.0.1:0".parse().unwrap(),
        "127.0.0.1".to_string(),
        echo_port,
    )
    .await
    .expect("start local port forward");

    // Verify multiple concurrent TCP streams through the QUIC tunnel
    for idx in 0..3u32 {
        let mut client = TcpStream::connect(fwd.local_addr()).await.unwrap();
        let payload = format!("Qlink-QUIC-PortForward-Test-{idx}-你好世界!").repeat(64);
        client.write_all(payload.as_bytes()).await.unwrap();
        let mut reply = vec![0u8; payload.len()];
        tokio::time::timeout(Duration::from_secs(3), client.read_exact(&mut reply))
            .await
            .unwrap()
            .unwrap();
        assert_eq!(reply, payload.as_bytes());
    }
    fwd.stop();
    echo_task.abort();

    // =========================================================================
    // 2. RESUMABLE FILE TRANSFER + DIRECTORY LISTING + PATH TRAVERSAL GUARD
    // =========================================================================
    let src_data: Vec<u8> = (0..300_000usize)
        .map(|i| ((i.wrapping_mul(31).wrapping_add(17)) & 0xFF) as u8)
        .collect();
    let local_upload_src = viewer_dir.join("sample_300k.bin");
    std::fs::write(&local_upload_src, &src_data).unwrap();

    // Upload 300 KiB file to Host
    let up_report = upload_file_resumable(
        &viewer.conn,
        &local_upload_src,
        "subdir/sample_300k.bin",
        |_, _| {},
    )
    .await
    .expect("upload_file_resumable must succeed");
    assert_eq!(up_report.resumed_from_offset, 0);
    assert_eq!(up_report.transferred_bytes, src_data.len() as u64);
    assert_eq!(up_report.total_size, src_data.len() as u64);

    // List remote directory
    let entries = list_remote_dir(&viewer.conn, "subdir")
        .await
        .expect("list_remote_dir must succeed");
    assert_eq!(entries.len(), 1);
    assert_eq!(entries[0].name, "sample_300k.bin");
    assert_eq!(entries[0].size, src_data.len() as u64);

    // Simulate interrupted download: fetch ONLY first 100,000 bytes
    let local_dl_dst = viewer_dir.join("downloaded_300k.bin");
    let part1 = download_file_resumable(
        &viewer.conn,
        "subdir/sample_300k.bin",
        &local_dl_dst,
        100_000,
        |_, _| {},
    )
    .await
    .expect("partial download must succeed");
    assert_eq!(part1.resumed_from_offset, 0);
    assert_eq!(part1.transferred_bytes, 100_000);
    assert_eq!(std::fs::metadata(&local_dl_dst).unwrap().len(), 100_000);

    // Resume download from offset 100,000!
    let part2 = download_file_resumable(
        &viewer.conn,
        "subdir/sample_300k.bin",
        &local_dl_dst,
        0,
        |_, _| {},
    )
    .await
    .expect("resumed download must succeed");
    assert_eq!(part2.resumed_from_offset, 100_000);
    assert_eq!(part2.transferred_bytes, 200_000);
    assert_eq!(std::fs::read(&local_dl_dst).unwrap(), src_data);

    // Path traversal outside file_root MUST be rejected
    let traversal = list_remote_dir(&viewer.conn, "../../etc").await;
    assert!(traversal.is_err(), "path traversal outside file_root must fail");

    // =========================================================================
    // 3. PERSISTENT REMOTE TERMINAL (Windows ConPTY + detach/reattach scrollback)
    // =========================================================================
    let mut term1 = RemoteTerminalClient::attach(&viewer.conn, "dev-shell", 100, 30, None)
        .await
        .expect("attach fresh terminal");
    assert!(!term1.info.resumed);
    #[cfg(windows)]
    assert_eq!(term1.info.backend, "conpty");

    term1
        .write_input(b"echo QLINK_PERSIST_MARKER_98765\r\n")
        .await
        .unwrap();

    // Read until marker appears in live PTY output
    let mut collected = String::new();
    let deadline = tokio::time::Instant::now() + Duration::from_secs(6);
    while tokio::time::Instant::now() < deadline && !collected.contains("QLINK_PERSIST_MARKER_98765") {
        if let Ok(Ok(Some(ev))) =
            tokio::time::timeout(Duration::from_millis(500), term1.recv_event()).await
        {
            match ev {
                TerminalEvent::Output(b) | TerminalEvent::Scrollback(b) => {
                    collected.push_str(&String::from_utf8_lossy(&b));
                }
                _ => {}
            }
        }
    }
    assert!(
        collected.contains("QLINK_PERSIST_MARKER_98765"),
        "expected PTY output to contain marker, got: {collected:?}"
    );

    // Detach WITHOUT killing the ConPTY process!
    term1.detach().await.unwrap();
    tokio::time::sleep(Duration::from_millis(120)).await;

    // Reattach to the exact same session_id and verify 256 KiB ring scrollback replay!
    let mut term2 = RemoteTerminalClient::attach(&viewer.conn, "dev-shell", 120, 40, None)
        .await
        .expect("reattach existing persistent terminal");
    assert!(term2.info.resumed, "reattach must report resumed=true");

    let mut replayed = String::new();
    let ev = tokio::time::timeout(Duration::from_secs(3), term2.recv_event())
        .await
        .unwrap()
        .unwrap()
        .expect("reattach must immediately send scrollback");
    match ev {
        TerminalEvent::Scrollback(b) => replayed.push_str(&String::from_utf8_lossy(&b)),
        other => panic!("expected Scrollback on reattach, got {other:?}"),
    }
    assert!(
        replayed.contains("QLINK_PERSIST_MARKER_98765"),
        "replayed scrollback must preserve prior output, got: {replayed:?}"
    );
    term2.kill().await.unwrap();

    // =========================================================================
    // 4. BIDIRECTIONAL CLIPBOARD SYNC (Control Stream 0 tag 17 + anti-echo)
    // =========================================================================
    let mut viewer_clip = ClipboardTracker::new(&viewer_id.device_id);
    let mut host_clip = ClipboardTracker::new(&host_id.device_id);

    let out_clip = viewer_clip
        .on_local_text("Phase3 双向剪贴板同步测试!".into())
        .unwrap();
    viewer
        .send_control(ControlPayload::Clipboard(out_clip))
        .await
        .unwrap();

    let got_clip = tokio::time::timeout(Duration::from_secs(3), async {
        while let Some(msg) = host_peer.recv_control().await {
            if let Some(ControlPayload::Clipboard(c)) = msg.payload {
                return Some(c);
            }
        }
        None
    })
    .await
    .unwrap()
    .expect("host must receive ClipboardSync");
    assert_eq!(got_clip.text, "Phase3 双向剪贴板同步测试!");
    assert!(host_clip.accept_remote_dry_run(&got_clip));
    // Anti-echo check: reading the same text locally on Host must NOT bounce back
    assert!(host_clip.on_local_text(got_clip.text.clone()).is_none());

    // Host -> Viewer clipboard update
    let host_reply = host_clip.on_local_text("Host reply text".into()).unwrap();
    host_peer
        .send_control(ControlMessage {
            seq: 200,
            ts_ms: 0,
            payload: Some(ControlPayload::Clipboard(host_reply)),
        })
        .await
        .unwrap();

    let viewer_got = tokio::time::timeout(Duration::from_secs(3), viewer.recv_control())
        .await
        .unwrap()
        .expect("viewer must receive Host ClipboardSync");
    match viewer_got.payload {
        Some(ControlPayload::Clipboard(c)) => {
            assert_eq!(c.text, "Host reply text");
            assert!(viewer_clip.accept_remote_dry_run(&c));
        }
        other => panic!("unexpected payload: {other:?}"),
    }

    // Cleanup
    tool_dispatcher.abort();
    viewer.close();
    host_peer.close();
    host_agent.abort();
    let _ = std::fs::remove_dir_all(&host_root);
    let _ = std::fs::remove_dir_all(&viewer_dir);
}
