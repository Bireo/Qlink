//! Local QUIC only, with an isolated temporary file root and no desktop session.
use qlink_net::identity::DeviceIdentity;
use qlink_tools::file_transfer::{
    download_file_resumable, download_file_resumable_cancellable,
    handle_host_stream_with_perms_paced, upload_file_resumable,
    upload_file_resumable_paced_cancellable, TRANSFER_PAUSED_ERR,
};
use qlink_tools::{BulkPaceFn, STREAM_FILE_TRANSFER};
use std::{
    fs,
    path::PathBuf,
    sync::{
        atomic::{AtomicBool, AtomicUsize, Ordering},
        Arc,
    },
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

struct Fixture {
    server: quinn::Endpoint,
    client: quinn::Endpoint,
    conn: quinn::Connection,
    worker: tokio::task::JoinHandle<()>,
    root: PathBuf,
}

impl Fixture {
    async fn new(pacer: Option<BulkPaceFn>) -> Self {
        let host = DeviceIdentity::generate();
        let viewer = DeviceIdentity::generate();
        let server = quinn::Endpoint::server(
            host.quic_server_config(Some(viewer.public_key_bytes()))
                .unwrap(),
            "127.0.0.1:0".parse().unwrap(),
        )
        .unwrap();
        let mut client = quinn::Endpoint::client("127.0.0.1:0".parse().unwrap()).unwrap();
        client
            .set_default_client_config(viewer.quic_client_config(host.public_key_bytes()).unwrap());
        let (remote, local) = tokio::join!(
            async { server.accept().await.unwrap().await.unwrap() },
            async {
                client
                    .connect(server.local_addr().unwrap(), "qlink.local")
                    .unwrap()
                    .await
                    .unwrap()
            }
        );
        let ts = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let root = std::env::temp_dir().join(format!("qlink-pause-{}-{ts}", std::process::id()));
        fs::create_dir(&root).unwrap();
        let files = root.join("host");
        fs::create_dir(&files).unwrap();
        let worker = tokio::spawn(async move {
            while let Ok((send, mut recv)) = remote.accept_bi().await {
                let mut code = [0u8; 1];
                if recv.read_exact(&mut code).await.is_err() {
                    continue;
                }
                assert_eq!(code[0], STREAM_FILE_TRANSFER);
                // A paused transfer resets its stream. A retry uses the same connection.
                let _ = handle_host_stream_with_perms_paced(
                    send,
                    recv,
                    Some(&files),
                    None,
                    pacer.as_ref(),
                )
                .await;
            }
        });
        Self {
            server,
            client,
            conn: local,
            worker,
            root,
        }
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        self.worker.abort();
        self.client.close(0u32.into(), b"done");
        self.server.close(0u32.into(), b"done");
        let _ = fs::remove_dir_all(&self.root);
    }
}

const STALL: Duration = Duration::from_secs(2);
const LIMIT: Duration = Duration::from_secs(1);

fn pause_soon(flag: Arc<AtomicBool>) {
    tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(35)).await;
        flag.store(true, Ordering::Release);
    });
}

#[tokio::test]
async fn pause_during_upload_pacing_does_not_send_the_reserved_chunk() {
    let fx = Fixture::new(None).await;
    let flag = Arc::new(AtomicBool::new(false));
    let local = fx.root.join("source");
    let data = vec![43u8; 96 * 1024];
    fs::write(&local, &data).unwrap();
    let pause = flag.clone();
    let calls = AtomicUsize::new(0);
    let pacer: BulkPaceFn = Arc::new(move |_| {
        if calls.fetch_add(1, Ordering::Relaxed) == 0 {
            return Duration::ZERO;
        }
        pause_soon(pause.clone());
        STALL
    });
    let mut progress = Vec::new();
    let start = Instant::now();
    let result = upload_file_resumable_paced_cancellable(
        &fx.conn,
        &local,
        "object",
        Some(&pacer),
        Some(&flag),
        |n, _| progress.push(n),
    )
    .await;
    let waited = start.elapsed();
    println!("transfer start to pause completed in {waited:?}");
    assert_eq!(result.err().unwrap().to_string(), TRANSFER_PAUSED_ERR);
    assert_eq!(progress, vec![0, 32768], "a chunk was sent after pause");
    assert!(waited < LIMIT, "pause blocked for {waited:?}");
    let full = upload_file_resumable(&fx.conn, &local, "object", |_, _| {})
        .await
        .unwrap();
    assert_eq!(full.total_size, data.len() as u64);
    assert_eq!(fs::read(fx.root.join("host/object")).unwrap(), data);
}

#[tokio::test]
async fn cancelling_at_download_header_preserves_an_existing_target() {
    let fx = Fixture::new(None).await;
    let flag = AtomicBool::new(false);
    let local = fx.root.join("target");
    fs::write(fx.root.join("host/object"), [7u8; 4096]).unwrap();
    fs::write(&local, b"previous contents").unwrap();
    let result =
        download_file_resumable_cancellable(&fx.conn, "object", &local, 0, Some(&flag), |_, _| {
            flag.store(true, Ordering::Release)
        })
        .await;
    assert_eq!(result.err().unwrap().to_string(), TRANSFER_PAUSED_ERR);
    assert_eq!(fs::read(&local).unwrap(), b"previous contents");
}

#[tokio::test]
async fn pause_during_stalled_download_keeps_the_verified_prefix_and_resumes() {
    let first = AtomicBool::new(true);
    let fx = Fixture::new(Some(Arc::new(move |_| {
        if first.swap(false, Ordering::Relaxed) {
            STALL
        } else {
            Duration::ZERO
        }
    })))
    .await;
    let flag = Arc::new(AtomicBool::new(false));
    let local = fx.root.join("target");
    let data = vec![19u8; 96 * 1024 + 3];
    fs::write(fx.root.join("host/object"), &data).unwrap();
    fs::write(&local, &data[..4096]).unwrap();
    let start = Instant::now();
    let mut progress = Vec::new();
    let result =
        download_file_resumable_cancellable(&fx.conn, "object", &local, 0, Some(&flag), |n, _| {
            progress.push(n);
            if n == 4096 {
                pause_soon(flag.clone());
            }
        })
        .await;
    let waited = start.elapsed();
    println!("transfer start to pause completed in {waited:?}");
    assert_eq!(result.err().unwrap().to_string(), TRANSFER_PAUSED_ERR);
    assert_eq!(progress, vec![4096], "data committed after pause");
    assert!(waited < LIMIT, "pause blocked for {waited:?}");
    assert_eq!(fs::read(&local).unwrap(), &data[..4096]);
    let full = download_file_resumable(&fx.conn, "object", &local, 0, |_, _| {})
        .await
        .unwrap();
    assert_eq!(full.resumed_from_offset, 4096);
    assert_eq!(fs::read(&local).unwrap(), data);
}

#[tokio::test]
async fn paused_replacement_keeps_the_old_file_until_success() {
    let fx = Fixture::new(None).await;
    let flag = AtomicBool::new(false);
    let local = fx.root.join("target");
    let data = vec![29u8; 512 * 1024 + 5];
    fs::write(fx.root.join("host/object"), &data).unwrap();
    fs::write(&local, b"unrelated existing contents").unwrap();
    let mut received = 0;
    let result =
        download_file_resumable_cancellable(&fx.conn, "object", &local, 0, Some(&flag), |n, _| {
            received = n;
            if n != 0 {
                flag.store(true, Ordering::Release);
            }
        })
        .await;
    assert_eq!(result.err().unwrap().to_string(), TRANSFER_PAUSED_ERR);
    assert!(received > 0 && received < data.len() as u64);
    let intact = fs::read(&local).unwrap() == b"unrelated existing contents";
    assert!(intact, "pause destroyed the unrelated original");
    assert_eq!(fs::read_dir(&fx.root).unwrap().count(), 2);
    let done = download_file_resumable(&fx.conn, "object", &local, 0, |_, _| {})
        .await
        .unwrap();
    assert_eq!(done.resumed_from_offset, 0);
    assert_eq!(fs::read(&local).unwrap(), data);
    assert_eq!(fs::read_dir(&fx.root).unwrap().count(), 2);
}

#[tokio::test]
async fn empty_replacement_and_noop_resume_have_distinct_lengths() {
    let fx = Fixture::new(None).await;
    let local = fx.root.join("target");
    let remote = fx.root.join("host/object");
    fs::write(&local, [32u8; 16384]).unwrap();
    fs::copy(&local, &remote).unwrap();
    let same = download_file_resumable(&fx.conn, "object", &local, 0, |_, _| {})
        .await
        .unwrap();
    assert_eq!(same.resumed_from_offset, 16384);
    assert_eq!(same.transferred_bytes, 0);
    assert_eq!(fs::metadata(&local).unwrap().len(), 16384);
    fs::write(&remote, []).unwrap();
    let empty = download_file_resumable(&fx.conn, "object", &local, 0, |_, _| {})
        .await
        .unwrap();
    assert_eq!(empty.resumed_from_offset, 0);
    assert_eq!(empty.total_size, 0);
    assert_eq!(fs::metadata(&local).unwrap().len(), 0);
    assert_eq!(fs::read_dir(&fx.root).unwrap().count(), 2);
}

#[tokio::test]
async fn pre_cancelled_transfer_returns_before_file_or_connection_work() {
    let fx = Fixture::new(None).await;
    let local = fx.root.join("absent");
    let flag = AtomicBool::new(true);
    let up = upload_file_resumable_paced_cancellable(
        &fx.conn,
        &local,
        "absent",
        None,
        Some(&flag),
        |_, _| panic!("progress before admission"),
    )
    .await;
    assert_eq!(up.err().unwrap().to_string(), TRANSFER_PAUSED_ERR);
    let down =
        download_file_resumable_cancellable(&fx.conn, "absent", &local, 0, Some(&flag), |_, _| {
            panic!("progress before admission")
        })
        .await;
    assert_eq!(down.err().unwrap().to_string(), TRANSFER_PAUSED_ERR);
    assert!(!local.exists());
}

#[tokio::test]
async fn truncated_upload_never_replaces_a_prior_destination() {
    let fx = Fixture::new(None).await;
    let local = fx.root.join("source");
    let remote = fx.root.join("host/object");
    fs::write(&local, [21u8; 65536]).unwrap();
    fs::write(&remote, b"previous").unwrap();
    let flag = AtomicBool::new(false);
    let src = local.clone();
    let pacer: BulkPaceFn = Arc::new(move |_| {
        fs::OpenOptions::new()
            .write(true)
            .open(&src)
            .unwrap()
            .set_len(32768)
            .unwrap();
        Duration::ZERO
    });
    let err = upload_file_resumable_paced_cancellable(
        &fx.conn,
        &local,
        "object",
        Some(&pacer),
        Some(&flag),
        |_, _| {},
    )
    .await
    .unwrap_err();
    assert!(err.to_string().contains("upload source truncated"), "{err}");
    // The next request on the same serial fixture is a barrier for host cleanup.
    let old = fx.root.join("retrieved");
    download_file_resumable(&fx.conn, "object", &old, 0, |_, _| {})
        .await
        .unwrap();
    assert_eq!(fs::read(&old).unwrap(), b"previous");
    assert_eq!(fs::read_dir(fx.root.join("host")).unwrap().count(), 1);
}

#[tokio::test]
async fn bounded_download_acknowledges_only_the_requested_slice_and_resumes() {
    let fx = Fixture::new(None).await;
    let local = fx.root.join("target");
    let remote = fx.root.join("host/object");
    let bytes: Vec<_> = (0..131_071).map(|n| (n % 237) as u8).collect();
    fs::write(&remote, &bytes).unwrap();
    for (offset, limit) in [(0, 65535), (65535, 32769), (98304, 65536)] {
        let report = download_file_resumable(&fx.conn, "object", &local, limit, |_, _| {})
            .await
            .unwrap();
        let end = (offset + limit).min(bytes.len() as u64);
        assert_eq!(report.resumed_from_offset, offset);
        assert_eq!(report.transferred_bytes, end - offset);
        assert_eq!(report.total_size, bytes.len() as u64);
        assert_eq!(fs::read(&local).unwrap(), &bytes[..end as usize]);
    }
}
