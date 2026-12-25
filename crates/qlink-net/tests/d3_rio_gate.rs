//! D3-Net 门禁测试：Windows Registered I/O (RIO) 接收隔离路径。
//!
//! 覆盖验证项：
//! 1. `RIO_BUF` / `RIORESULT` / `RIO_EXTENSION_FUNCTION_TABLE` / `SOCKADDR_INET` 结构体 `size_of`/`offset_of` 断言；
//! 2. 实机 `WSAID_MULTIPLE_RIO` probe 探测；
//! 3. `< 1500 PPS` 不激活 RIO、`>= 1500 PPS` 平滑激活 RIO；
//! 4. 真实 UDP 环回切换与批量收包（`RIOReceiveEx` 提取源地址、单批 <= 16 包、`RIONotify` 唤醒 `Poll::Pending`）；
//! 5. 故障注入永久闩锁回落（`rio_latched_fallback == true`）；
//! 6. `QLINK_WIN_RIO=0` / `"false"` / `"off"` 实时热切换（零 `OnceLock`）；
//! 7. `bind_mux_socket` / `bind_aux_udp_socket_on` 端到端 UDP 收发与 `MuxUdpSocket` 零阻塞回归。

use qlink_net::mux::{bind_aux_udp_socket_on, bind_mux_socket, normalize_target, unwrap_v4_mapped};
use qlink_net::win_rio::{
    is_available, is_win_rio_disabled, RioPacketOutcome, RioPpsTracker, SlotRioState,
    RIO_ACTIVATION_PPS_THRESHOLD, RIO_MAX_BATCH_RECV,
};
use quinn::udp::RecvMeta;
use quinn::AsyncUdpSocket;
use std::future::poll_fn;
use std::io::IoSliceMut;
use std::net::SocketAddr;
use std::sync::Mutex;
use std::task::Poll;
use std::time::Duration;
use tokio::net::UdpSocket;

static D3_ENV_LOCK: Mutex<()> = Mutex::new(());

struct EnvGuard {
    key: &'static str,
    prev: Option<std::ffi::OsString>,
}

impl EnvGuard {
    fn set(key: &'static str, val: Option<&str>) -> Self {
        let prev = std::env::var_os(key);
        match val {
            Some(v) => std::env::set_var(key, v),
            None => std::env::remove_var(key),
        }
        Self { key, prev }
    }
}

impl Drop for EnvGuard {
    fn drop(&mut self) {
        match &self.prev {
            Some(v) => std::env::set_var(self.key, v),
            None => std::env::remove_var(self.key),
        }
    }
}

#[test]
fn d3_gate_kill_switch_realtime_toggle() {
    let _lock = D3_ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let _g = EnvGuard::set("QLINK_WIN_RIO", None);

    assert!(!is_win_rio_disabled());
    for off in ["0", "false", "False", "OFF", " off "] {
        std::env::set_var("QLINK_WIN_RIO", off);
        assert!(
            is_win_rio_disabled(),
            "QLINK_WIN_RIO={off:?} must disable RIO immediately without OnceLock"
        );
    }
    std::env::set_var("QLINK_WIN_RIO", "1");
    assert!(!is_win_rio_disabled());
    std::env::remove_var("QLINK_WIN_RIO");
    assert!(!is_win_rio_disabled());
}

#[test]
fn d3_gate_pps_threshold_1500_boundary() {
    let tracker = RioPpsTracker::new(RIO_ACTIVATION_PPS_THRESHOLD);
    // < 1500 PPS (e.g. 1499 packets over 900ms) never activates
    for i in 0..1499u64 {
        let (_, active) = tracker.observe_at(1, (i * 900) / 1499);
        assert!(!active);
    }
    // 1500th packet within 1000ms crosses threshold
    let (pps, active) = tracker.observe_at(1, 950);
    assert!(active && pps >= 1500);
}

#[cfg(windows)]
#[test]
fn d3_gate_win_rio_abi_layout_and_probe() {
    let _lock = D3_ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let _g = EnvGuard::set("QLINK_WIN_RIO", None);

    qlink_net::win_rio::verify_abi_layout();
    assert!(
        is_available(),
        "Windows host ws2_32.dll must expose WSAID_MULTIPLE_RIO"
    );
}

#[cfg(not(windows))]
#[test]
fn d3_gate_non_windows_stub_is_unavailable() {
    assert!(!is_available());
}

#[tokio::test]
async fn d3_gate_mux_bind_and_loopback_udp_non_blocking_regression() {
    let _lock = D3_ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let _g = EnvGuard::set("QLINK_WIN_RIO", None);

    let (mux_sock, mux, _ch) = bind_mux_socket(0).unwrap();
    let mux_addr = mux.local_addr();
    let aux = bind_aux_udp_socket_on(None).unwrap();
    let aux_addr = aux.local_addr().unwrap();

    // Send & receive at < 1500 PPS through MuxUdpSocket
    let raw_dst: SocketAddr = format!("127.0.0.1:{}", mux_addr.port()).parse().unwrap();
    let dst = normalize_target(aux_addr, raw_dst);
    aux.send_to(b"\x40HELLO_MUX", dst).await.unwrap();

    let mut buf = vec![0u8; 2048];
    let mut meta = [RecvMeta::default()];
    let n = tokio::time::timeout(
        Duration::from_secs(1),
        poll_fn(|cx| {
            let mut iov = [IoSliceMut::new(&mut buf)];
            mux_sock.poll_recv(cx, &mut iov, &mut meta)
        }),
    )
    .await
    .unwrap()
    .unwrap();
    assert_eq!(n, 1);
    assert_eq!(&buf[..meta[0].len], b"\x40HELLO_MUX");
    assert_eq!(unwrap_v4_mapped(meta[0].addr).port(), aux_addr.port());
    assert!(!mux.rio_active(), "< 1500 PPS must not activate RIO");
}

#[cfg(windows)]
#[tokio::test]
async fn d3_gate_rio_real_loopback_switch_batch_waker_and_latched_fallback() {
    let _lock = D3_ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let _g = EnvGuard::set("QLINK_WIN_RIO", None);

    let std_rio = qlink_net::win_rio::create_rio_raw_udp_socket(false).unwrap();
    let s2 = socket2::Socket::from(std_rio);
    s2.bind(&"127.0.0.1:0".parse::<SocketAddr>().unwrap().into())
        .unwrap();
    let std_rio: std::net::UdpSocket = s2.into();
    let rx_sock = UdpSocket::from_std(std_rio).unwrap();
    let rx_addr = rx_sock.local_addr().unwrap();

    let peer = UdpSocket::bind("127.0.0.1:0").await.unwrap();
    let peer_addr = peer.local_addr().unwrap();

    let state = SlotRioState::new(true);
    assert!(!state.observe_rx_packets(&rx_sock, 1499));
    assert!(!state.is_active());

    // Simulate reaching 1500 PPS -> activates RIO engine
    assert!(state.observe_rx_packets(&rx_sock, 1));
    assert!(state.is_active());

    // Send 20 packets -> batch dequeue capped at 16
    for i in 0u8..20 {
        peer.send_to(&[0x40, i, 0xCA, 0xFE], rx_addr).await.unwrap();
    }
    tokio::time::sleep(Duration::from_millis(20)).await;

    let mut collected = Vec::new();
    let n1 = tokio::time::timeout(
        Duration::from_secs(1),
        poll_fn(|cx| {
            match state.poll_recv_rio(cx, RIO_MAX_BATCH_RECV, |from, data, _| {
                assert_eq!(from, peer_addr);
                collected.push(data.to_vec());
                RioPacketOutcome::Delivered(data.len())
            }) {
                Some(Poll::Ready(n)) => Poll::Ready(n),
                Some(Poll::Pending) => Poll::Pending,
                None => panic!("expected RIO active"),
            }
        }),
    )
    .await
    .unwrap();
    assert_eq!(n1, 16);

    let n2 = tokio::time::timeout(
        Duration::from_secs(1),
        poll_fn(|cx| {
            match state.poll_recv_rio(cx, RIO_MAX_BATCH_RECV, |from, data, _| {
                assert_eq!(from, peer_addr);
                collected.push(data.to_vec());
                RioPacketOutcome::Delivered(data.len())
            }) {
                Some(Poll::Ready(n)) => Poll::Ready(n),
                Some(Poll::Pending) => Poll::Pending,
                None => panic!("expected RIO active"),
            }
        }),
    )
    .await
    .unwrap();
    assert_eq!(n2, 4);
    assert_eq!(collected.len(), 20);

    // Verify Poll::Pending -> RIONotify waker wakeup
    tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(25)).await;
        let _ = peer.send_to(b"\x40NOTIFY_OK", rx_addr).await;
    });
    let mut woke_data = Vec::new();
    let n3 = tokio::time::timeout(
        Duration::from_secs(1),
        poll_fn(|cx| {
            match state.poll_recv_rio(cx, RIO_MAX_BATCH_RECV, |from, data, _| {
                assert_eq!(from, peer_addr);
                woke_data.extend_from_slice(data);
                RioPacketOutcome::Delivered(data.len())
            }) {
                Some(Poll::Ready(n)) => Poll::Ready(n),
                Some(Poll::Pending) => Poll::Pending,
                None => panic!("expected RIO active"),
            }
        }),
    )
    .await
    .unwrap();
    assert_eq!(n3, 1);
    assert_eq!(woke_data, b"\x40NOTIFY_OK");

    // Fault injection -> permanent latch fallback
    let std_rio_f = qlink_net::win_rio::create_rio_raw_udp_socket(false).unwrap();
    let s2_f = socket2::Socket::from(std_rio_f);
    s2_f.bind(&"127.0.0.1:0".parse::<SocketAddr>().unwrap().into())
        .unwrap();
    let rx_fault = UdpSocket::from_std(s2_f.into()).unwrap();
    let fault_state = SlotRioState::new(true);
    fault_state.inject_fault_after(Some(0));
    assert!(fault_state.try_activate(&rx_fault, 2000));
    let none_res = poll_fn(|cx| {
        Poll::Ready(fault_state.poll_recv_rio(cx, 16, |_, _, _| RioPacketOutcome::Consumed))
    })
    .await;
    assert!(none_res.is_none());
    assert!(fault_state.is_latched_fallback());
    assert!(!fault_state.is_active());
    assert!(!fault_state.try_activate(&rx_fault, 3000));
}

#[cfg(windows)]
#[tokio::test]
async fn d3_rio_latched_fallback_allows_standard_recv_from_on_same_socket() {
    let _lock = D3_ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let _g = EnvGuard::set("QLINK_WIN_RIO", None);

    // (a) 实证验证 Windows 11 Winsock2 内核边界：
    //     1) `WSA_FLAG_REGISTERED_IO` 套接字调用 `set_nonblocking(true)` (FIONBIO) 返回 `WSAEOPNOTSUPP (10045)`；
    //     2) `quinn::udp::UdpSocketState::new` (UDP_SEND_MSG_SIZE GSO) 返回 `WSAEOPNOTSUPP (10045)`；
    //     3) 生产 `bind_mux_socket(0)` 自动安全回落至纯 `socket2`（`!rio_socket_flagged()`、GSO 正常）。
    let std_rio = qlink_net::win_rio::create_rio_raw_udp_socket(false).unwrap();
    let s2 = socket2::Socket::from(std_rio);
    s2.bind(&"127.0.0.1:0".parse::<SocketAddr>().unwrap().into())
        .unwrap();
    let std_rio: std::net::UdpSocket = s2.into();
    let nonblock_res = std_rio.set_nonblocking(true);
    println!(
        "[D3-Net Probe] WSA_FLAG_REGISTERED_IO set_nonblocking(true) = {:?}",
        nonblock_res
    );
    assert_eq!(
        nonblock_res.as_ref().unwrap_err().raw_os_error(),
        Some(10045),
        "Windows 11 Winsock2 WSA_FLAG_REGISTERED_IO 必须对 FIONBIO 返回 WSAEOPNOTSUPP(10045)"
    );

    let rx_sock = UdpSocket::from_std(std_rio).unwrap();
    let rx_addr = rx_sock.local_addr().unwrap();
    let quinn_udp_res = quinn::udp::UdpSocketState::new((&rx_sock).into());
    println!(
        "[D3-Net Probe] quinn::udp::UdpSocketState::new on WSA_FLAG_REGISTERED_IO = {:?}",
        quinn_udp_res.as_ref().map(|s| s.max_gso_segments())
    );
    assert_eq!(
        quinn_udp_res.as_ref().unwrap_err().raw_os_error(),
        Some(10045),
        "Windows 11 Winsock2 WSA_FLAG_REGISTERED_IO 必须对 UdpSocketState::new 返回 WSAEOPNOTSUPP(10045)"
    );

    let (mux_sock_probe, mux_probe, _ch_probe) = bind_mux_socket(0).unwrap();
    println!(
        "[D3-Net Probe] bind_mux_socket(0).rio_socket_flagged() = {}, max_gso = {}",
        mux_probe.rio_socket_flagged(),
        mux_probe.active_slot_max_gso_segments()
    );
    assert!(
        !mux_probe.rio_socket_flagged(),
        "生产 bind_mux_socket(0) 拒绝 FIONBIO 后必须自动回落纯 socket2"
    );
    assert!(mux_probe.active_slot_has_udp_state());
    assert!(mux_probe.active_slot_max_gso_segments() > 1);
    assert!(mux_sock_probe.max_transmit_segments() > 1);
    drop(mux_sock_probe);
    drop(mux_probe);

    // (b) 将真实已激活并接收过包的 `WSA_FLAG_REGISTERED_IO` 槽位安装到 `MuxUdpSocket` 上：
    //     先通过 RIO 路径收取 1 个包，随后触发 `latch_fallback()` 并执行 `mux.rs` 原地纯 `socket2` 重绑恢复，
    //     验证同端口上 `drain_socket_batch` (`poll_recv`) 立即 100% 收到全部后续 8/8 个 UDP 包且 GSO 同步恢复。
    let peer = UdpSocket::bind("127.0.0.1:0").await.unwrap();
    let peer_addr = peer.local_addr().unwrap();

    let (mux_sock, mux, _ch) = bind_mux_socket(0).unwrap();
    assert!(
        mux.install_rio_relay_slot_for_test(std::sync::Arc::new(rx_sock), 2000)
            .unwrap(),
        "WSA_FLAG_REGISTERED_IO 测试槽位必须在 2000 PPS 条件下成功激活 RIO"
    );
    assert!(mux.rio_socket_flagged());
    assert!(mux.rio_active());
    assert!(!mux.active_slot_has_udp_state());
    assert_eq!(mux.active_slot_max_gso_segments(), 1);
    assert_eq!(mux.local_addr(), rx_addr);

    // 先经由 MuxUdpSocket::poll_recv (RIO 路径) 正常收 1 个包，确认 128 个 RIOReceiveEx 已挂起并就绪
    peer.send_to(b"\x40BEFORE_FALLBACK", rx_addr).await.unwrap();
    let mut one_buf = vec![0u8; 2048];
    let mut one_meta = [RecvMeta::default(); 1];
    let pre_n = tokio::time::timeout(
        Duration::from_secs(1),
        poll_fn(|cx| {
            let mut iovs = [IoSliceMut::new(&mut one_buf)];
            mux_sock.poll_recv(cx, &mut iovs, &mut one_meta)
        }),
    )
    .await
    .unwrap()
    .unwrap();
    assert_eq!(pre_n, 1);
    assert_eq!(unwrap_v4_mapped(one_meta[0].addr), peer_addr);
    assert_eq!(&one_buf[..one_meta[0].len], b"\x40BEFORE_FALLBACK");

    // 触发永久闩锁回落（drop RioRecvEngine、关闭 CQ、注销缓冲区）
    mux.trigger_rio_latch_fallback_for_test();
    assert!(mux.rio_latched_fallback());
    assert!(!mux.rio_active());

    // 通过 mux.rs 的原地纯 socket2 重绑路径释放旧 WSA_FLAG_REGISTERED_IO 句柄并同端口重绑
    assert!(
        mux.try_rebind_plain_slot_on_rio_fallback().unwrap(),
        "RIO 闩锁回落后必须触发原地纯 socket2 重绑"
    );
    assert_eq!(mux.local_addr(), rx_addr, "原地重绑后必须保持完全相同的本地端口");
    assert!(!mux.rio_socket_flagged(), "重绑后必须是纯 socket2 套接字");
    assert!(mux.rio_latched_fallback(), "重绑后必须保留 latched_fallback 标志");
    assert!(!mux.rio_active());
    assert!(mux.active_slot_has_udp_state(), "重绑后 UdpSocketState 必须同步恢复");
    assert!(
        mux.active_slot_max_gso_segments() > 1,
        "重绑后 GSO 能力必须同步恢复"
    );
    assert!(mux_sock.max_transmit_segments() > 1);
    assert!(!mux.try_rebind_plain_slot_on_rio_fallback().unwrap());

    // 在同一端口上发送 8 个新 UDP 包，验证 MuxUdpSocket::poll_recv -> drain_socket_batch 100% 收包
    let expected_count = 8usize;
    for seq in 0..expected_count {
        let payload = format!("\x40POST_FALLBACK_{seq}");
        peer.send_to(payload.as_bytes(), rx_addr).await.unwrap();
    }

    let mut received = Vec::with_capacity(expected_count);
    let mut bufs: Vec<Vec<u8>> = (0..16).map(|_| vec![0u8; 2048]).collect();
    let mut metas = [RecvMeta::default(); 16];
    while received.len() < expected_count {
        let n = tokio::time::timeout(
            Duration::from_secs(1),
            poll_fn(|cx| {
                let mut iovs: Vec<IoSliceMut<'_>> =
                    bufs.iter_mut().map(|b| IoSliceMut::new(b)).collect();
                mux_sock.poll_recv(cx, &mut iovs, &mut metas)
            }),
        )
        .await
        .unwrap_or_else(|_| {
            panic!(
                "timeout waiting for post-fallback UDP packets via drain_socket_batch (received {}/{expected_count})",
                received.len()
            )
        })
        .unwrap();
        for i in 0..n {
            assert_eq!(unwrap_v4_mapped(metas[i].addr), peer_addr);
            received.push(String::from_utf8_lossy(&bufs[i][..metas[i].len]).into_owned());
        }
    }
    assert_eq!(received.len(), expected_count);
    for (seq, pkt) in received.iter().enumerate() {
        assert_eq!(pkt, &format!("\x40POST_FALLBACK_{seq}"));
    }

    // 额外验证：未显式调用 try_rebind_plain_slot_on_rio_fallback 时，poll_recv 自身在检测到
    // `rio_socket_flagged && is_latched_fallback` 时也会自动原地重绑纯 socket2 并恢复收包与 GSO
    let std_rio_auto = qlink_net::win_rio::create_rio_raw_udp_socket(false).unwrap();
    let s2_auto = socket2::Socket::from(std_rio_auto);
    s2_auto
        .bind(&"127.0.0.1:0".parse::<SocketAddr>().unwrap().into())
        .unwrap();
    let rx_auto = UdpSocket::from_std(s2_auto.into()).unwrap();
    let rx_auto_addr = rx_auto.local_addr().unwrap();
    assert!(mux
        .install_rio_relay_slot_for_test(std::sync::Arc::new(rx_auto), 2000)
        .unwrap());
    assert!(mux.rio_socket_flagged() && mux.rio_active());
    mux.trigger_rio_latch_fallback_for_test();

    // 驱动一次 poll_recv：自动释放旧 RIO 句柄、原地重绑纯 socket2 并在新套接字上注册 waker
    let mut polled_once = false;
    let init_n = poll_fn(|cx| {
        if polled_once {
            return Poll::Ready(Ok(0));
        }
        polled_once = true;
        let mut iovs: Vec<IoSliceMut<'_>> = bufs.iter_mut().map(|b| IoSliceMut::new(b)).collect();
        match mux_sock.poll_recv(cx, &mut iovs, &mut metas) {
            Poll::Ready(r) => Poll::Ready(r),
            Poll::Pending => Poll::Ready(Ok(0)),
        }
    })
    .await
    .unwrap();
    assert_eq!(init_n, 0);
    assert!(!mux.rio_socket_flagged());
    assert!(mux.rio_latched_fallback());
    assert!(mux.active_slot_has_udp_state());
    assert!(mux.active_slot_max_gso_segments() > 1);

    for seq in 0..4usize {
        peer.send_to(format!("\x40AUTO_REBIND_{seq}").as_bytes(), rx_auto_addr)
            .await
            .unwrap();
    }
    let mut auto_received = Vec::with_capacity(4);
    while auto_received.len() < 4 {
        let n = tokio::time::timeout(
            Duration::from_secs(1),
            poll_fn(|cx| {
                let mut iovs: Vec<IoSliceMut<'_>> =
                    bufs.iter_mut().map(|b| IoSliceMut::new(b)).collect();
                mux_sock.poll_recv(cx, &mut iovs, &mut metas)
            }),
        )
        .await
        .unwrap()
        .unwrap();
        for i in 0..n {
            assert_eq!(unwrap_v4_mapped(metas[i].addr), peer_addr);
            auto_received.push(String::from_utf8_lossy(&bufs[i][..metas[i].len]).into_owned());
        }
    }
    for (seq, pkt) in auto_received.iter().enumerate() {
        assert_eq!(pkt, &format!("\x40AUTO_REBIND_{seq}"));
    }

    println!(
        "[D3-Net Fallback Probe] Received {}/{} packets via drain_socket_batch after plain socket2 rebind (GSO segments = {})",
        received.len(),
        expected_count,
        mux.active_slot_max_gso_segments()
    );
}
