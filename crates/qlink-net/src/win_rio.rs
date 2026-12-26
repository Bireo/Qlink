//! Windows 高包率 Winsock2 Registered I/O (RIO) 接收隔离路径。
//!
//! 设计约束：
//! - 零新增外部 crate（严格不修改 `Cargo.lock`/`Cargo.toml`），在 `#[cfg(windows)]` 下使用
//!   纯 Rust `#[repr(C)]` + `#[link(name = "ws2_32")] extern "system"` 绑定 Winsock2 / RIO ABI；
//! - 非 Windows 平台提供轻量空桩（`is_available() -> false`），确保跨平台编译零破坏；
//! - 实时读取 `QLINK_WIN_RIO` Kill-Switch（零 `OnceLock`/`LazyLock`），设为 `"0"`/`"false"`/`"off"`
//!   时立即禁用 RIO 并退回既有 `MAX_BATCH_RECV = 1` (`drain_socket_batch`) 路径；
//! - 单次故障永久闩锁回落：一旦 RIO 探针、CQ/RQ 创建、Buffer 注册、`RIOReceiveEx`、`RIONotify`
//!   或 `RIODequeueCompletion` 出现任一错误，立即原子置位 `rio_latched_fallback = true` 并销毁 RIO 资源；
//! - `Poll::Pending` Waker 闭环：当 `RIODequeueCompletion` 返回 `0` 时，必须先通过 `RIONotify(cq)`
//!   （配合 `RIO_EVENT_COMPLETION` + `RegisterWaitForSingleObject` 异步唤醒 `cx.waker()`）再返回
//!   `Poll::Pending`，严禁丢失唤醒。

use std::fmt;
use std::io;
use std::net::SocketAddr;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::task::{Context, Poll};

/// 触发 RIO 接管的高包率阈值（Packets Per Second）。
pub const RIO_ACTIVATION_PPS_THRESHOLD: u64 = 1500;
/// RIO 单次 `poll_recv` 最大批量拉取包数。
pub const RIO_MAX_BATCH_RECV: usize = 16;

/// 实时读取 `QLINK_WIN_RIO` 环境变量（严禁使用 `OnceLock`/`LazyLock`）。
///
/// 仅当显式设置为 `"0"` / `"false"` / `"off"`（忽略大小写与首尾空白）时返回 `true`（禁用 RIO）。
#[inline]
pub fn is_win_rio_disabled() -> bool {
    let Some(raw) = std::env::var_os("QLINK_WIN_RIO") else {
        return false;
    };
    let v = raw.to_string_lossy();
    let t = v.trim();
    t == "0" || t.eq_ignore_ascii_case("false") || t.eq_ignore_ascii_case("off")
}

/// 500ms 双桶滑动 1 秒 PPS 估计器。
///
/// - 在任意 <= 1000ms 窗口内，仅当累计包数 `>= 1500` 时才判定达到 `>= 1500 PPS`；
/// - 可避免启动握手期间极小突发包（如 10ms 内收到 20 个包）误触发接管，同时不漏跨整秒边界流量。
#[derive(Debug)]
pub struct RioPpsTracker {
    /// `(bucket_idx << 32) | count`，其中 `bucket_idx = elapsed_ms / 500`。
    prev_bucket: AtomicU64,
    curr_bucket: AtomicU64,
    threshold_pps: u64,
}

impl Default for RioPpsTracker {
    fn default() -> Self {
        Self::new(RIO_ACTIVATION_PPS_THRESHOLD)
    }
}

impl RioPpsTracker {
    pub const fn new(threshold_pps: u64) -> Self {
        Self {
            prev_bucket: AtomicU64::new(0),
            curr_bucket: AtomicU64::new(0),
            threshold_pps,
        }
    }

    #[inline]
    fn pack(bucket: u64, count: u32) -> u64 {
        (bucket << 32) | (count as u64)
    }

    #[inline]
    fn unpack(packed: u64) -> (u64, u32) {
        (packed >> 32, (packed & 0xFFFF_FFFF) as u32)
    }

    /// 记录在 `elapsed_ms` 时刻收到的 `packets` 个包，并返回当前估计 PPS 是否达到阈值。
    pub fn observe_at(&self, packets: u32, elapsed_ms: u64) -> (u64, bool) {
        if packets == 0 {
            return (self.estimate_pps_at(elapsed_ms), false);
        }
        let bucket = (elapsed_ms / 500).saturating_add(1);
        loop {
            let cur_packed = self.curr_bucket.load(Ordering::Acquire);
            let (cur_b, cur_cnt) = Self::unpack(cur_packed);
            if cur_b == bucket {
                let next_cnt = cur_cnt.saturating_add(packets);
                let next_packed = Self::pack(bucket, next_cnt);
                if self
                    .curr_bucket
                    .compare_exchange_weak(
                        cur_packed,
                        next_packed,
                        Ordering::AcqRel,
                        Ordering::Acquire,
                    )
                    .is_ok()
                {
                    let (prev_b, prev_cnt) = Self::unpack(self.prev_bucket.load(Ordering::Acquire));
                    let pps = if prev_b + 1 == bucket {
                        (prev_cnt as u64).saturating_add(next_cnt as u64)
                    } else {
                        next_cnt as u64
                    };
                    return (pps, pps >= self.threshold_pps);
                }
            } else if bucket > cur_b {
                let next_packed = Self::pack(bucket, packets);
                if self
                    .curr_bucket
                    .compare_exchange_weak(
                        cur_packed,
                        next_packed,
                        Ordering::AcqRel,
                        Ordering::Acquire,
                    )
                    .is_ok()
                {
                    if cur_b != 0 && cur_b + 1 == bucket {
                        self.prev_bucket.store(cur_packed, Ordering::Release);
                    } else {
                        self.prev_bucket.store(0, Ordering::Release);
                    }
                    let (prev_b, prev_cnt) = Self::unpack(self.prev_bucket.load(Ordering::Acquire));
                    let pps = if prev_b + 1 == bucket {
                        (prev_cnt as u64).saturating_add(packets as u64)
                    } else {
                        packets as u64
                    };
                    return (pps, pps >= self.threshold_pps);
                }
            } else {
                // 时钟偶发乱序：仅保守计入当前桶
                let next_cnt = cur_cnt.saturating_add(packets);
                let next_packed = Self::pack(cur_b, next_cnt);
                if self
                    .curr_bucket
                    .compare_exchange_weak(
                        cur_packed,
                        next_packed,
                        Ordering::AcqRel,
                        Ordering::Acquire,
                    )
                    .is_ok()
                {
                    let pps = self.estimate_pps_at(elapsed_ms);
                    return (pps, pps >= self.threshold_pps);
                }
            }
        }
    }

    pub fn estimate_pps_at(&self, elapsed_ms: u64) -> u64 {
        let bucket = (elapsed_ms / 500).saturating_add(1);
        let (cur_b, cur_cnt) = Self::unpack(self.curr_bucket.load(Ordering::Acquire));
        let (prev_b, prev_cnt) = Self::unpack(self.prev_bucket.load(Ordering::Acquire));
        let mut sum = 0u64;
        if cur_b == bucket || cur_b + 1 == bucket {
            sum = sum.saturating_add(cur_cnt as u64);
        }
        if prev_b == bucket || prev_b + 1 == bucket {
            sum = sum.saturating_add(prev_cnt as u64);
        }
        sum
    }
}

/// 单个 RIO 接收槽位的解密/解复用回调结果。
pub enum RioPacketOutcome {
    /// 已投递 1 个有效 QUIC 包到调用方输出缓冲区，返回写入长度。
    Delivered(usize),
    /// 属于内部控制包（STUN/Probe/PMTU/QAD/Assist），已内部消费。
    Consumed,
}

#[cfg(windows)]
mod platform {
    use super::*;
    use std::ffi::c_void;
    use std::mem::{offset_of, size_of};
    use std::net::{Ipv4Addr, Ipv6Addr, SocketAddrV4, SocketAddrV6};
    use std::os::windows::io::{AsRawSocket, FromRawSocket, RawSocket};
    use std::ptr::{null, null_mut};
    use std::sync::{Arc, Mutex};
    use std::task::Waker;
    use std::time::Instant;

    pub const AF_INET: i32 = 2;
    pub const AF_INET6: i32 = 23;
    pub const SOCK_DGRAM: i32 = 2;
    pub const IPPROTO_UDP: i32 = 17;

    pub const WSA_FLAG_OVERLAPPED: u32 = 0x01;
    pub const WSA_FLAG_REGISTERED_IO: u32 = 0x100;
    pub const INVALID_SOCKET: usize = usize::MAX;
    pub const SOCKET_ERROR: i32 = -1;

    /// `IOC_INOUT (0xC000_0000) | IOC_WS2 (0x0800_0000) | 36`
    pub const SIO_GET_MULTIPLE_EXTENSION_FUNCTION_POINTER: u32 = 0xC800_0024;
    pub const RIO_CORRUPT_CQ: u32 = 0xFFFF_FFFF;
    pub const RIO_INVALID_BUFFERID: *mut c_void = usize::MAX as *mut c_void;

    const WSAECONNRESET: i32 = 10054;
    const WSAEMSGSIZE: i32 = 10040;
    const INFINITE: u32 = 0xFFFF_FFFF;
    const WT_EXECUTEINWAITTHREAD: u32 = 0x0000_0004;
    const INVALID_HANDLE_VALUE: *mut c_void = (-1isize) as *mut c_void;

    const RIO_RECV_RING_SIZE: usize = 128;
    const RIO_RECV_BUF_STRIDE: usize = 2048;
    const RIO_ADDR_BUF_STRIDE: usize = 32;

    #[repr(C)]
    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    pub struct Guid {
        pub data1: u32,
        pub data2: u16,
        pub data3: u16,
        pub data4: [u8; 8],
    }

    pub const WSAID_MULTIPLE_RIO: Guid = Guid {
        data1: 0x8509_e081,
        data2: 0x96dd,
        data3: 0x4005,
        data4: [0xb1, 0x65, 0x9e, 0x2e, 0xe8, 0xc7, 0x9e, 0x3f],
    };

    pub type RioBufferId = *mut c_void;
    pub type RioCq = *mut c_void;
    pub type RioRq = *mut c_void;

    #[repr(C)]
    #[derive(Clone, Copy, Debug)]
    pub struct RioBuf {
        pub buffer_id: RioBufferId,
        pub offset: u32,
        pub length: u32,
    }

    #[repr(C)]
    #[derive(Clone, Copy, Debug, Default)]
    pub struct RioResult {
        pub status: i32,
        pub bytes_transferred: u32,
        pub socket_context: u64,
        pub request_context: u64,
    }

    #[repr(C)]
    #[derive(Clone, Copy)]
    pub struct RioNotificationEvent {
        pub event_handle: *mut c_void,
        pub notify_reset: i32,
    }

    #[repr(C)]
    #[derive(Clone, Copy)]
    pub struct RioNotificationIocp {
        pub iocp_handle: *mut c_void,
        pub completion_key: *mut c_void,
        pub overlapped: *mut c_void,
    }

    #[repr(C)]
    #[derive(Clone, Copy)]
    pub union RioNotificationUnion {
        pub event: RioNotificationEvent,
        pub iocp: RioNotificationIocp,
    }

    #[repr(C)]
    #[derive(Clone, Copy)]
    pub struct RioNotificationCompletion {
        pub notification_type: u32,
        pub u: RioNotificationUnion,
    }

    pub const RIO_EVENT_COMPLETION: u32 = 1;

    #[repr(C)]
    #[derive(Clone, Copy, Debug, Default)]
    pub struct SockAddrIn {
        pub sin_family: u16,
        pub sin_port: [u8; 2],
        pub sin_addr: u32,
        pub sin_zero: [u8; 8],
    }

    #[repr(C)]
    #[derive(Clone, Copy, Debug, Default)]
    pub struct SockAddrIn6 {
        pub sin6_family: u16,
        pub sin6_port: [u8; 2],
        pub sin6_flowinfo: u32,
        pub sin6_addr: [u8; 16],
        pub sin6_scope_id: u32,
    }

    #[repr(C)]
    #[derive(Clone, Copy)]
    pub union SockAddrInet {
        pub ipv4: SockAddrIn,
        pub ipv6: SockAddrIn6,
        pub si_family: u16,
    }

    impl Default for SockAddrInet {
        fn default() -> Self {
            unsafe { std::mem::zeroed() }
        }
    }

    impl SockAddrInet {
        pub fn to_socket_addr(&self) -> Option<SocketAddr> {
            let family = unsafe { self.si_family } as i32;
            match family {
                AF_INET => {
                    let v4 = unsafe { self.ipv4 };
                    let port = u16::from_be_bytes(v4.sin_port);
                    let ip = Ipv4Addr::from(v4.sin_addr.to_ne_bytes());
                    Some(SocketAddr::V4(SocketAddrV4::new(ip, port)))
                }
                AF_INET6 => {
                    let v6 = unsafe { self.ipv6 };
                    let port = u16::from_be_bytes(v6.sin6_port);
                    let ip = Ipv6Addr::from(v6.sin6_addr);
                    let flowinfo = u32::from_be(v6.sin6_flowinfo);
                    Some(SocketAddr::V6(SocketAddrV6::new(
                        ip,
                        port,
                        flowinfo,
                        v6.sin6_scope_id,
                    )))
                }
                _ => None,
            }
        }
    }

    pub type LpfnRioReceive = unsafe extern "system" fn(
        socket_queue: RioRq,
        p_data: *const RioBuf,
        data_buffer_count: u32,
        flags: u32,
        request_context: *mut c_void,
    ) -> i32;

    pub type LpfnRioReceiveEx = unsafe extern "system" fn(
        socket_queue: RioRq,
        p_data: *const RioBuf,
        data_buffer_count: u32,
        p_local_address: *const RioBuf,
        p_remote_address: *const RioBuf,
        p_control_context: *const RioBuf,
        p_flags: *const RioBuf,
        flags: u32,
        request_context: *mut c_void,
    ) -> i32;

    pub type LpfnRioSend = unsafe extern "system" fn(
        socket_queue: RioRq,
        p_data: *const RioBuf,
        data_buffer_count: u32,
        flags: u32,
        request_context: *mut c_void,
    ) -> i32;

    pub type LpfnRioSendEx = unsafe extern "system" fn(
        socket_queue: RioRq,
        p_data: *const RioBuf,
        data_buffer_count: u32,
        p_local_address: *const RioBuf,
        p_remote_address: *const RioBuf,
        p_control_context: *const RioBuf,
        p_flags: *const RioBuf,
        flags: u32,
        request_context: *mut c_void,
    ) -> i32;

    pub type LpfnRioCloseCompletionQueue = unsafe extern "system" fn(cq: RioCq);

    pub type LpfnRioCreateCompletionQueue = unsafe extern "system" fn(
        queue_size: u32,
        notification_completion: *const RioNotificationCompletion,
    ) -> RioCq;

    pub type LpfnRioCreateRequestQueue = unsafe extern "system" fn(
        socket: usize,
        max_outstanding_receive: u32,
        max_receive_data_buffers: u32,
        max_outstanding_send: u32,
        max_send_data_buffers: u32,
        receive_cq: RioCq,
        send_cq: RioCq,
        socket_context: *mut c_void,
    ) -> RioRq;

    pub type LpfnRioDequeueCompletion = unsafe extern "system" fn(
        cq: RioCq,
        array: *mut RioResult,
        array_size: u32,
    ) -> u32;

    pub type LpfnRioDeregisterBuffer = unsafe extern "system" fn(buffer_id: RioBufferId);

    pub type LpfnRioNotify = unsafe extern "system" fn(cq: RioCq) -> i32;

    pub type LpfnRioRegisterBuffer =
        unsafe extern "system" fn(data_buffer: *mut u8, data_length: u32) -> RioBufferId;

    pub type LpfnRioResizeCompletionQueue =
        unsafe extern "system" fn(cq: RioCq, queue_size: u32) -> i32;

    pub type LpfnRioResizeRequestQueue = unsafe extern "system" fn(
        rq: RioRq,
        max_outstanding_receive: u32,
        max_outstanding_send: u32,
    ) -> i32;

    #[repr(C)]
    #[derive(Clone, Copy)]
    pub struct RioExtensionFunctionTable {
        pub cb_size: u32,
        pub rio_receive: Option<LpfnRioReceive>,
        pub rio_receive_ex: Option<LpfnRioReceiveEx>,
        pub rio_send: Option<LpfnRioSend>,
        pub rio_send_ex: Option<LpfnRioSendEx>,
        pub rio_close_completion_queue: Option<LpfnRioCloseCompletionQueue>,
        pub rio_create_completion_queue: Option<LpfnRioCreateCompletionQueue>,
        pub rio_create_request_queue: Option<LpfnRioCreateRequestQueue>,
        pub rio_dequeue_completion: Option<LpfnRioDequeueCompletion>,
        pub rio_deregister_buffer: Option<LpfnRioDeregisterBuffer>,
        pub rio_notify: Option<LpfnRioNotify>,
        pub rio_register_buffer: Option<LpfnRioRegisterBuffer>,
        pub rio_resize_completion_queue: Option<LpfnRioResizeCompletionQueue>,
        pub rio_resize_request_queue: Option<LpfnRioResizeRequestQueue>,
    }

    impl RioExtensionFunctionTable {
        pub fn zeroed() -> Self {
            Self {
                cb_size: size_of::<Self>() as u32,
                rio_receive: None,
                rio_receive_ex: None,
                rio_send: None,
                rio_send_ex: None,
                rio_close_completion_queue: None,
                rio_create_completion_queue: None,
                rio_create_request_queue: None,
                rio_dequeue_completion: None,
                rio_deregister_buffer: None,
                rio_notify: None,
                rio_register_buffer: None,
                rio_resize_completion_queue: None,
                rio_resize_request_queue: None,
            }
        }
    }

    #[derive(Clone, Copy)]
    pub struct RioDispatch {
        pub rio_receive_ex: LpfnRioReceiveEx,
        pub rio_close_completion_queue: LpfnRioCloseCompletionQueue,
        pub rio_create_completion_queue: LpfnRioCreateCompletionQueue,
        pub rio_create_request_queue: LpfnRioCreateRequestQueue,
        pub rio_dequeue_completion: LpfnRioDequeueCompletion,
        pub rio_deregister_buffer: LpfnRioDeregisterBuffer,
        pub rio_notify: LpfnRioNotify,
        pub rio_register_buffer: LpfnRioRegisterBuffer,
    }

    #[link(name = "ws2_32")]
    extern "system" {
        fn WSASocketW(
            af: i32,
            socket_type: i32,
            protocol: i32,
            lp_protocol_info: *const c_void,
            g: u32,
            dw_flags: u32,
        ) -> usize;

        fn WSAIoctl(
            s: usize,
            dw_io_control_code: u32,
            lpv_in_buffer: *const c_void,
            cb_in_buffer: u32,
            lpv_out_buffer: *mut c_void,
            cb_out_buffer: u32,
            lpcb_bytes_returned: *mut u32,
            lp_overlapped: *mut c_void,
            lp_completion_routine: *mut c_void,
        ) -> i32;

        fn WSAGetLastError() -> i32;
        fn WSAStartup(w_version_requested: u16, lp_wsa_data: *mut u64) -> i32;
        fn closesocket(s: usize) -> i32;
    }

    fn ensure_wsa_startup() {
        static WSA_INIT: std::sync::Once = std::sync::Once::new();
        WSA_INIT.call_once(|| {
            let mut wsa_data = [0u64; 64]; // >= sizeof(WSADATA) on Win64 (408B), 8B aligned
            unsafe {
                let _ = WSAStartup(0x0202, wsa_data.as_mut_ptr());
            }
        });
    }

    #[link(name = "kernel32")]
    extern "system" {
        fn CreateEventW(
            lp_event_attributes: *const c_void,
            b_manual_reset: i32,
            b_initial_state: i32,
            lp_name: *const u16,
        ) -> *mut c_void;

        fn CloseHandle(h_object: *mut c_void) -> i32;

        fn RegisterWaitForSingleObject(
            ph_new_wait_object: *mut *mut c_void,
            h_object: *mut c_void,
            callback: unsafe extern "system" fn(*mut c_void, u8),
            context: *mut c_void,
            dw_milliseconds: u32,
            dw_flags: u32,
        ) -> i32;

        fn UnregisterWaitEx(wait_handle: *mut c_void, completion_event: *mut c_void) -> i32;
    }

    /// 运行时探测 `WSAID_MULTIPLE_RIO` 扩展函数表。
    pub fn probe_rio_dispatch(raw_socket: usize) -> io::Result<RioDispatch> {
        ensure_wsa_startup();
        let mut table = RioExtensionFunctionTable::zeroed();
        let mut guid = WSAID_MULTIPLE_RIO;
        let mut bytes_returned = 0u32;
        let rc = unsafe {
            WSAIoctl(
                raw_socket,
                SIO_GET_MULTIPLE_EXTENSION_FUNCTION_POINTER,
                (&mut guid as *mut Guid).cast::<c_void>(),
                size_of::<Guid>() as u32,
                (&mut table as *mut RioExtensionFunctionTable).cast::<c_void>(),
                size_of::<RioExtensionFunctionTable>() as u32,
                &mut bytes_returned,
                null_mut(),
                null_mut(),
            )
        };
        if rc == SOCKET_ERROR {
            let err = unsafe { WSAGetLastError() };
            return Err(io::Error::from_raw_os_error(err));
        }
        Ok(RioDispatch {
            rio_receive_ex: table
                .rio_receive_ex
                .ok_or_else(|| io::Error::new(io::ErrorKind::Unsupported, "missing RIOReceiveEx"))?,
            rio_close_completion_queue: table.rio_close_completion_queue.ok_or_else(|| {
                io::Error::new(io::ErrorKind::Unsupported, "missing RIOCloseCompletionQueue")
            })?,
            rio_create_completion_queue: table.rio_create_completion_queue.ok_or_else(|| {
                io::Error::new(io::ErrorKind::Unsupported, "missing RIOCreateCompletionQueue")
            })?,
            rio_create_request_queue: table.rio_create_request_queue.ok_or_else(|| {
                io::Error::new(io::ErrorKind::Unsupported, "missing RIOCreateRequestQueue")
            })?,
            rio_dequeue_completion: table.rio_dequeue_completion.ok_or_else(|| {
                io::Error::new(io::ErrorKind::Unsupported, "missing RIODequeueCompletion")
            })?,
            rio_deregister_buffer: table.rio_deregister_buffer.ok_or_else(|| {
                io::Error::new(io::ErrorKind::Unsupported, "missing RIODeregisterBuffer")
            })?,
            rio_notify: table
                .rio_notify
                .ok_or_else(|| io::Error::new(io::ErrorKind::Unsupported, "missing RIONotify"))?,
            rio_register_buffer: table.rio_register_buffer.ok_or_else(|| {
                io::Error::new(io::ErrorKind::Unsupported, "missing RIORegisterBuffer")
            })?,
        })
    }

    /// 创建带有 `WSA_FLAG_OVERLAPPED | WSA_FLAG_REGISTERED_IO` 标志的原生 UDP socket。
    pub fn create_rio_raw_udp_socket(is_v6: bool) -> io::Result<std::net::UdpSocket> {
        ensure_wsa_startup();
        let af = if is_v6 { AF_INET6 } else { AF_INET };
        let s = unsafe {
            WSASocketW(
                af,
                SOCK_DGRAM,
                IPPROTO_UDP,
                null(),
                0,
                WSA_FLAG_OVERLAPPED | WSA_FLAG_REGISTERED_IO,
            )
        };
        if s == INVALID_SOCKET {
            let err = unsafe { WSAGetLastError() };
            return Err(io::Error::from_raw_os_error(err));
        }
        // 验证此 socket 可查询 RIO 扩展函数指针（LSP/VPN 拦截不兼容时及早回退）
        if let Err(e) = probe_rio_dispatch(s) {
            unsafe {
                let _ = closesocket(s);
            }
            return Err(e);
        }
        Ok(unsafe { std::net::UdpSocket::from_raw_socket(s as RawSocket) })
    }

    /// 探针自检：创建临时 RIO UDP socket 并验证 `WSAID_MULTIPLE_RIO` 是否可用。
    pub fn is_available() -> bool {
        if is_win_rio_disabled() {
            return false;
        }
        create_rio_raw_udp_socket(false).is_ok()
    }

    struct RioNotifyState {
        waker: Mutex<Option<Waker>>,
        armed: AtomicBool,
    }

    unsafe extern "system" fn rio_wait_callback(context: *mut c_void, _timed_out: u8) {
        if context.is_null() {
            return;
        }
        let state = &*(context as *const RioNotifyState);
        state.armed.store(false, Ordering::Release);
        let waker = state.waker.lock().ok().and_then(|mut g| g.take());
        if let Some(w) = waker {
            w.wake();
        }
    }

    pub struct RioRecvEngine {
        fns: RioDispatch,
        cq: RioCq,
        rq: RioRq,
        data_buf_id: RioBufferId,
        addr_buf_id: RioBufferId,
        data_mem: Box<[u8]>,
        addr_mem: Box<[u8]>,
        event_handle: *mut c_void,
        wait_handle: *mut c_void,
        notify_state: Arc<RioNotifyState>,
        notify_ctx_ptr: *const RioNotifyState,
        results_scratch: [RioResult; RIO_MAX_BATCH_RECV],
        injected_fault_after: Option<usize>,
        dequeued_total: usize,
    }

    // SAFETY: `RioRecvEngine` 仅在 `SlotRioState` 互斥锁保护下被单线程访问，
    // 其持有的 OS 句柄 (`cq`, `rq`, `event_handle`, `wait_handle`) 与固定堆缓冲区均为独占所有权，
    // `notify_state` 由 `Arc` + `UnregisterWaitEx(..., INVALID_HANDLE_VALUE)` 严格管理生命周期。
    unsafe impl Send for RioRecvEngine {}

    impl fmt::Debug for RioRecvEngine {
        fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
            f.debug_struct("RioRecvEngine")
                .field("cq", &(self.cq as usize))
                .field("rq", &(self.rq as usize))
                .field("dequeued_total", &self.dequeued_total)
                .finish()
        }
    }

    impl Drop for RioRecvEngine {
        fn drop(&mut self) {
            unsafe {
                if !self.wait_handle.is_null() {
                    let _ = UnregisterWaitEx(self.wait_handle, INVALID_HANDLE_VALUE);
                    self.wait_handle = null_mut();
                }
                if !self.notify_ctx_ptr.is_null() {
                    let _ = Arc::from_raw(self.notify_ctx_ptr);
                    self.notify_ctx_ptr = null();
                }
                if !self.event_handle.is_null() {
                    let _ = CloseHandle(self.event_handle);
                    self.event_handle = null_mut();
                }
                if !self.cq.is_null() {
                    (self.fns.rio_close_completion_queue)(self.cq);
                    self.cq = null_mut();
                }
                if self.data_buf_id != RIO_INVALID_BUFFERID && !self.data_buf_id.is_null() {
                    (self.fns.rio_deregister_buffer)(self.data_buf_id);
                    self.data_buf_id = RIO_INVALID_BUFFERID;
                }
                if self.addr_buf_id != RIO_INVALID_BUFFERID && !self.addr_buf_id.is_null() {
                    (self.fns.rio_deregister_buffer)(self.addr_buf_id);
                    self.addr_buf_id = RIO_INVALID_BUFFERID;
                }
            }
        }
    }

    impl RioRecvEngine {
        pub fn new(sock: &tokio::net::UdpSocket, injected_fault_after: Option<usize>) -> io::Result<Self> {
            let raw_socket = sock.as_raw_socket() as usize;
            let fns = probe_rio_dispatch(raw_socket)?;

            let event_handle = unsafe { CreateEventW(null(), 0, 0, null()) };
            if event_handle.is_null() {
                return Err(io::Error::last_os_error());
            }

            let notify_state = Arc::new(RioNotifyState {
                waker: Mutex::new(None),
                armed: AtomicBool::new(false),
            });
            let notify_ctx_ptr = Arc::into_raw(notify_state.clone());
            let mut wait_handle: *mut c_void = null_mut();
            let reg_ok = unsafe {
                RegisterWaitForSingleObject(
                    &mut wait_handle,
                    event_handle,
                    rio_wait_callback,
                    notify_ctx_ptr as *mut c_void,
                    INFINITE,
                    WT_EXECUTEINWAITTHREAD,
                )
            };
            if reg_ok == 0 {
                let err = io::Error::last_os_error();
                unsafe {
                    let _ = Arc::from_raw(notify_ctx_ptr);
                    let _ = CloseHandle(event_handle);
                }
                return Err(err);
            }

            let mut data_mem = vec![0u8; RIO_RECV_RING_SIZE * RIO_RECV_BUF_STRIDE].into_boxed_slice();
            let mut addr_mem = vec![0u8; RIO_RECV_RING_SIZE * RIO_ADDR_BUF_STRIDE].into_boxed_slice();

            let data_buf_id = unsafe {
                (fns.rio_register_buffer)(data_mem.as_mut_ptr(), data_mem.len() as u32)
            };
            if data_buf_id == RIO_INVALID_BUFFERID || data_buf_id.is_null() {
                let err = io::Error::from_raw_os_error(unsafe { WSAGetLastError() });
                tracing::debug!("rio_register_buffer(data) failed: {err}");
                unsafe {
                    let _ = UnregisterWaitEx(wait_handle, INVALID_HANDLE_VALUE);
                    let _ = Arc::from_raw(notify_ctx_ptr);
                    let _ = CloseHandle(event_handle);
                }
                return Err(err);
            }

            let addr_buf_id = unsafe {
                (fns.rio_register_buffer)(addr_mem.as_mut_ptr(), addr_mem.len() as u32)
            };
            if addr_buf_id == RIO_INVALID_BUFFERID || addr_buf_id.is_null() {
                let err = io::Error::from_raw_os_error(unsafe { WSAGetLastError() });
                tracing::debug!("rio_register_buffer(addr) failed: {err}");
                unsafe {
                    (fns.rio_deregister_buffer)(data_buf_id);
                    let _ = UnregisterWaitEx(wait_handle, INVALID_HANDLE_VALUE);
                    let _ = Arc::from_raw(notify_ctx_ptr);
                    let _ = CloseHandle(event_handle);
                }
                return Err(err);
            }

            let notif = RioNotificationCompletion {
                notification_type: RIO_EVENT_COMPLETION,
                u: RioNotificationUnion {
                    event: RioNotificationEvent {
                        event_handle,
                        notify_reset: 0,
                    },
                },
            };
            let cq = unsafe {
                (fns.rio_create_completion_queue)((RIO_RECV_RING_SIZE * 2) as u32, &notif)
            };
            if cq.is_null() {
                let err = io::Error::from_raw_os_error(unsafe { WSAGetLastError() });
                tracing::debug!("rio_create_completion_queue failed: {err}");
                unsafe {
                    (fns.rio_deregister_buffer)(addr_buf_id);
                    (fns.rio_deregister_buffer)(data_buf_id);
                    let _ = UnregisterWaitEx(wait_handle, INVALID_HANDLE_VALUE);
                    let _ = Arc::from_raw(notify_ctx_ptr);
                    let _ = CloseHandle(event_handle);
                }
                return Err(err);
            }

            let rq = unsafe {
                (fns.rio_create_request_queue)(
                    raw_socket,
                    RIO_RECV_RING_SIZE as u32,
                    1,
                    1,
                    1,
                    cq,
                    cq,
                    null_mut(),
                )
            };
            if rq.is_null() {
                let err = io::Error::from_raw_os_error(unsafe { WSAGetLastError() });
                tracing::warn!(error = %err, "rio_create_request_queue failed; falling back to standard UDP");
                unsafe {
                    (fns.rio_close_completion_queue)(cq);
                    (fns.rio_deregister_buffer)(addr_buf_id);
                    (fns.rio_deregister_buffer)(data_buf_id);
                    let _ = UnregisterWaitEx(wait_handle, INVALID_HANDLE_VALUE);
                    let _ = Arc::from_raw(notify_ctx_ptr);
                    let _ = CloseHandle(event_handle);
                }
                return Err(err);
            }

            let engine = Self {
                fns,
                cq,
                rq,
                data_buf_id,
                addr_buf_id,
                data_mem,
                addr_mem,
                event_handle,
                wait_handle,
                notify_state,
                notify_ctx_ptr,
                results_scratch: [RioResult::default(); RIO_MAX_BATCH_RECV],
                injected_fault_after,
                dequeued_total: 0,
            };

            for idx in 0..RIO_RECV_RING_SIZE {
                engine.post_recv_descriptor(idx)?;
            }

            Ok(engine)
        }

        #[inline]
        fn post_recv_descriptor(&self, idx: usize) -> io::Result<()> {
            let data_buf = RioBuf {
                buffer_id: self.data_buf_id,
                offset: (idx * RIO_RECV_BUF_STRIDE) as u32,
                length: RIO_RECV_BUF_STRIDE as u32,
            };
            let addr_buf = RioBuf {
                buffer_id: self.addr_buf_id,
                offset: (idx * RIO_ADDR_BUF_STRIDE) as u32,
                length: size_of::<SockAddrInet>() as u32,
            };
            let ok = unsafe {
                (self.fns.rio_receive_ex)(
                    self.rq,
                    &data_buf,
                    1,
                    null(),
                    &addr_buf,
                    null(),
                    null(),
                    0,
                    idx as *mut c_void,
                )
            };
            if ok == 0 {
                return Err(io::Error::from_raw_os_error(unsafe { WSAGetLastError() }));
            }
            Ok(())
        }

        #[inline]
        fn arm_notify(&self, cx: &Context<'_>) -> io::Result<()> {
            {
                let mut guard = self
                    .notify_state
                    .waker
                    .lock()
                    .map_err(|_| io::Error::new(io::ErrorKind::Other, "rio waker lock poisoned"))?;
                match guard.as_mut() {
                    Some(existing) if existing.will_wake(cx.waker()) => {}
                    _ => *guard = Some(cx.waker().clone()),
                }
            }
            if !self.notify_state.armed.swap(true, Ordering::AcqRel) {
                let rc = unsafe { (self.fns.rio_notify)(self.cq) };
                if rc != 0 {
                    self.notify_state.armed.store(false, Ordering::Release);
                    return Err(io::Error::from_raw_os_error(rc));
                }
            }
            Ok(())
        }

        pub fn poll_drain_batch<F>(
            &mut self,
            cx: &Context<'_>,
            max_out: usize,
            mut on_packet: F,
        ) -> io::Result<Poll<usize>>
        where
            F: FnMut(SocketAddr, &[u8], usize) -> RioPacketOutcome,
        {
            if max_out == 0 {
                return Ok(Poll::Ready(0));
            }
            let mut delivered = 0usize;
            while delivered < max_out {
                let remaining = (max_out - delivered).min(RIO_MAX_BATCH_RECV);
                if let Some(limit) = self.injected_fault_after {
                    if self.dequeued_total >= limit {
                        return Err(io::Error::from_raw_os_error(10022));
                    }
                }
                let count = unsafe {
                    (self.fns.rio_dequeue_completion)(
                        self.cq,
                        self.results_scratch.as_mut_ptr(),
                        remaining as u32,
                    )
                };
                if count == RIO_CORRUPT_CQ {
                    return Err(io::Error::new(
                        io::ErrorKind::BrokenPipe,
                        "RIO completion queue corrupted",
                    ));
                }
                if count == 0 {
                    break;
                }
                for i in 0..(count as usize) {
                    let res = self.results_scratch[i];
                    let idx = res.request_context as usize;
                    if idx >= RIO_RECV_RING_SIZE {
                        return Err(io::Error::new(
                            io::ErrorKind::InvalidData,
                            "RIO invalid descriptor index",
                        ));
                    }
                    self.dequeued_total = self.dequeued_total.saturating_add(1);
                    if res.status == 0 && res.bytes_transferred > 0 {
                        let pkt_len = (res.bytes_transferred as usize).min(RIO_RECV_BUF_STRIDE);
                        let data_off = idx * RIO_RECV_BUF_STRIDE;
                        let addr_off = idx * RIO_ADDR_BUF_STRIDE;
                        let mut sa = SockAddrInet::default();
                        unsafe {
                            std::ptr::copy_nonoverlapping(
                                self.addr_mem.as_ptr().add(addr_off),
                                (&mut sa as *mut SockAddrInet).cast::<u8>(),
                                size_of::<SockAddrInet>(),
                            );
                        }
                        if let Some(from_raw) = sa.to_socket_addr() {
                            match on_packet(
                                from_raw,
                                &self.data_mem[data_off..data_off + pkt_len],
                                delivered,
                            ) {
                                RioPacketOutcome::Delivered(_) => {
                                    delivered += 1;
                                }
                                RioPacketOutcome::Consumed => {}
                            }
                        }
                    } else if res.status != 0
                        && res.status != WSAECONNRESET
                        && res.status != WSAEMSGSIZE
                    {
                        return Err(io::Error::from_raw_os_error(res.status));
                    }
                    self.post_recv_descriptor(idx)?;
                }
            }

            if delivered > 0 {
                Ok(Poll::Ready(delivered))
            } else {
                self.arm_notify(cx)?;
                Ok(Poll::Pending)
            }
        }
    }

    #[derive(Debug)]
    pub struct SlotRioState {
        origin: Instant,
        pps: RioPpsTracker,
        active: AtomicBool,
        latched_fallback: AtomicBool,
        rio_socket_flagged: AtomicBool,
        engine: Mutex<Option<RioRecvEngine>>,
        injected_fault_after: Mutex<Option<usize>>,
    }

    impl SlotRioState {
        pub fn new(rio_socket_flagged: bool) -> Self {
            Self {
                origin: Instant::now(),
                pps: RioPpsTracker::default(),
                active: AtomicBool::new(false),
                latched_fallback: AtomicBool::new(false),
                rio_socket_flagged: AtomicBool::new(rio_socket_flagged),
                engine: Mutex::new(None),
                injected_fault_after: Mutex::new(None),
            }
        }

        #[inline]
        pub fn is_active(&self) -> bool {
            self.active.load(Ordering::Acquire)
                && !self.latched_fallback.load(Ordering::Acquire)
                && !is_win_rio_disabled()
        }

        #[inline]
        pub fn is_latched_fallback(&self) -> bool {
            self.latched_fallback.load(Ordering::Acquire)
        }

        #[inline]
        pub fn is_rio_socket_flagged(&self) -> bool {
            self.rio_socket_flagged.load(Ordering::Acquire)
        }

        pub fn current_pps(&self) -> u64 {
            self.pps
                .estimate_pps_at(self.origin.elapsed().as_millis() as u64)
        }

        pub fn inject_fault_after(&self, completions: Option<usize>) {
            if let Ok(mut g) = self.injected_fault_after.lock() {
                *g = completions;
            }
        }

        pub fn latch_fallback(&self) {
            self.latched_fallback.store(true, Ordering::Release);
            self.active.store(false, Ordering::Release);
            if let Ok(mut g) = self.engine.lock() {
                *g = None;
            }
        }

        /// 在 `drain_socket_batch` 收到包后统计 PPS；当且仅当：
        /// - socket 具备 `WSA_FLAG_REGISTERED_IO`；
        /// - `!is_win_rio_disabled()`；
        /// - `!is_latched_fallback()`；
        /// - 实测接收速率达到 `>= 1500 PPS`；
        /// 且完成队列/请求队列/缓冲区注册全部成功时，平滑切换为 RIO 独占接收路径。
        pub fn observe_rx_packets(&self, sock: &tokio::net::UdpSocket, count: u32) -> bool {
            if count == 0
                || self.active.load(Ordering::Acquire)
                || self.latched_fallback.load(Ordering::Acquire)
                || !self.rio_socket_flagged.load(Ordering::Acquire)
                || is_win_rio_disabled()
            {
                return false;
            }
            let elapsed_ms = self.origin.elapsed().as_millis() as u64;
            let (pps, reached) = self.pps.observe_at(count, elapsed_ms);
            if !reached {
                return false;
            }
            self.try_activate(sock, pps)
        }

        pub fn try_activate(&self, sock: &tokio::net::UdpSocket, pps: u64) -> bool {
            if self.latched_fallback.load(Ordering::Acquire)
                || !self.rio_socket_flagged.load(Ordering::Acquire)
                || is_win_rio_disabled()
            {
                return false;
            }
            let Ok(mut guard) = self.engine.lock() else {
                self.latch_fallback();
                return false;
            };
            if guard.is_some() {
                self.active.store(true, Ordering::Release);
                return true;
            }
            let fault_after = self
                .injected_fault_after
                .lock()
                .ok()
                .and_then(|g| *g);
            match RioRecvEngine::new(sock, fault_after) {
                Ok(engine) => {
                    *guard = Some(engine);
                    self.active.store(true, Ordering::Release);
                    tracing::info!(
                        pps,
                        threshold = RIO_ACTIVATION_PPS_THRESHOLD,
                        "Windows RIO receive isolation activated for high-PPS UDP socket"
                    );
                    true
                }
                Err(e) => {
                    tracing::warn!(
                        error = %e,
                        pps,
                        "Windows RIO initialization failed; latching permanent fallback to drain_socket_batch"
                    );
                    drop(guard);
                    self.latch_fallback();
                    false
                }
            }
        }

        pub fn poll_recv_rio<F>(
            &self,
            cx: &Context<'_>,
            max_out: usize,
            on_packet: F,
        ) -> Option<Poll<usize>>
        where
            F: FnMut(SocketAddr, &[u8], usize) -> RioPacketOutcome,
        {
            if !self.active.load(Ordering::Acquire)
                || self.latched_fallback.load(Ordering::Acquire)
            {
                return None;
            }
            if is_win_rio_disabled() {
                self.latch_fallback();
                return None;
            }
            let Ok(mut guard) = self.engine.lock() else {
                self.latch_fallback();
                return None;
            };
            let Some(ref mut engine) = *guard else {
                self.active.store(false, Ordering::Release);
                return None;
            };
            match engine.poll_drain_batch(cx, max_out, on_packet) {
                Ok(poll) => Some(poll),
                Err(e) => {
                    tracing::warn!(
                        error = %e,
                        "Windows RIO runtime error; latching permanent fallback and releasing RIO handles"
                    );
                    *guard = None;
                    drop(guard);
                    self.latch_fallback();
                    None
                }
            }
        }
    }

    pub fn verify_abi_layout() {
        assert_eq!(size_of::<Guid>(), 16);
        assert_eq!(size_of::<RioBuf>(), 16);
        assert_eq!(offset_of!(RioBuf, buffer_id), 0);
        assert_eq!(offset_of!(RioBuf, offset), 8);
        assert_eq!(offset_of!(RioBuf, length), 12);

        assert_eq!(size_of::<RioResult>(), 24);
        assert_eq!(offset_of!(RioResult, status), 0);
        assert_eq!(offset_of!(RioResult, bytes_transferred), 4);
        assert_eq!(offset_of!(RioResult, socket_context), 8);
        assert_eq!(offset_of!(RioResult, request_context), 16);

        assert_eq!(size_of::<SockAddrIn>(), 16);
        assert_eq!(size_of::<SockAddrIn6>(), 28);
        assert_eq!(size_of::<SockAddrInet>(), 28);
        assert_eq!(offset_of!(SockAddrIn, sin_port), 2);
        assert_eq!(offset_of!(SockAddrIn, sin_addr), 4);
        assert_eq!(offset_of!(SockAddrIn6, sin6_port), 2);
        assert_eq!(offset_of!(SockAddrIn6, sin6_addr), 8);
        assert_eq!(offset_of!(SockAddrIn6, sin6_scope_id), 24);

        #[cfg(target_pointer_width = "64")]
        {
            assert_eq!(size_of::<RioNotificationCompletion>(), 32);
            assert_eq!(offset_of!(RioNotificationCompletion, notification_type), 0);
            assert_eq!(offset_of!(RioNotificationCompletion, u), 8);

            assert_eq!(size_of::<RioExtensionFunctionTable>(), 112);
            assert_eq!(offset_of!(RioExtensionFunctionTable, cb_size), 0);
            assert_eq!(offset_of!(RioExtensionFunctionTable, rio_receive), 8);
            assert_eq!(offset_of!(RioExtensionFunctionTable, rio_receive_ex), 16);
            assert_eq!(offset_of!(RioExtensionFunctionTable, rio_send), 24);
            assert_eq!(offset_of!(RioExtensionFunctionTable, rio_send_ex), 32);
            assert_eq!(offset_of!(RioExtensionFunctionTable, rio_close_completion_queue), 40);
            assert_eq!(offset_of!(RioExtensionFunctionTable, rio_create_completion_queue), 48);
            assert_eq!(offset_of!(RioExtensionFunctionTable, rio_create_request_queue), 56);
            assert_eq!(offset_of!(RioExtensionFunctionTable, rio_dequeue_completion), 64);
            assert_eq!(offset_of!(RioExtensionFunctionTable, rio_deregister_buffer), 72);
            assert_eq!(offset_of!(RioExtensionFunctionTable, rio_notify), 80);
            assert_eq!(offset_of!(RioExtensionFunctionTable, rio_register_buffer), 88);
            assert_eq!(offset_of!(RioExtensionFunctionTable, rio_resize_completion_queue), 96);
            assert_eq!(offset_of!(RioExtensionFunctionTable, rio_resize_request_queue), 104);
        }
    }
}

#[cfg(not(windows))]
mod platform {
    use super::*;

    pub fn is_available() -> bool {
        false
    }

    #[derive(Debug)]
    pub struct SlotRioState {
        latched_fallback: AtomicBool,
    }

    impl SlotRioState {
        pub fn new(_rio_socket_flagged: bool) -> Self {
            Self {
                latched_fallback: AtomicBool::new(false),
            }
        }

        #[inline]
        pub fn is_active(&self) -> bool {
            false
        }

        #[inline]
        pub fn is_latched_fallback(&self) -> bool {
            self.latched_fallback.load(Ordering::Acquire)
        }

        #[inline]
        pub fn is_rio_socket_flagged(&self) -> bool {
            false
        }

        pub fn current_pps(&self) -> u64 {
            0
        }

        pub fn inject_fault_after(&self, _completions: Option<usize>) {}

        pub fn latch_fallback(&self) {
            self.latched_fallback.store(true, Ordering::Release);
        }

        #[inline]
        pub fn observe_rx_packets(&self, _sock: &tokio::net::UdpSocket, _count: u32) -> bool {
            false
        }

        pub fn try_activate(&self, _sock: &tokio::net::UdpSocket, _pps: u64) -> bool {
            false
        }

        #[inline]
        pub fn poll_recv_rio<F>(
            &self,
            _cx: &Context<'_>,
            _max_out: usize,
            _on_packet: F,
        ) -> Option<Poll<usize>>
        where
            F: FnMut(SocketAddr, &[u8], usize) -> RioPacketOutcome,
        {
            None
        }
    }
}

pub use platform::{is_available, SlotRioState};

#[cfg(windows)]
pub use platform::{
    create_rio_raw_udp_socket, probe_rio_dispatch, verify_abi_layout, Guid, RioBuf,
    RioExtensionFunctionTable, RioNotificationCompletion, RioResult, SockAddrIn, SockAddrIn6,
    SockAddrInet, RIO_CORRUPT_CQ, RIO_EVENT_COMPLETION, RIO_INVALID_BUFFERID,
    SIO_GET_MULTIPLE_EXTENSION_FUNCTION_POINTER, WSAID_MULTIPLE_RIO, WSA_FLAG_OVERLAPPED,
    WSA_FLAG_REGISTERED_IO,
};

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ENV_TEST_LOCK;

    struct EnvVarGuard {
        key: &'static str,
        prev: Option<std::ffi::OsString>,
    }

    impl EnvVarGuard {
        fn set(key: &'static str, val: Option<&str>) -> Self {
            let prev = std::env::var_os(key);
            match val {
                Some(v) => std::env::set_var(key, v),
                None => std::env::remove_var(key),
            }
            Self { key, prev }
        }
    }

    impl Drop for EnvVarGuard {
        fn drop(&mut self) {
            match &self.prev {
                Some(v) => std::env::set_var(self.key, v),
                None => std::env::remove_var(self.key),
            }
        }
    }

    #[test]
    fn win_rio_kill_switch_reads_realtime_without_oncelock() {
        let _lock = ENV_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let _g = EnvVarGuard::set("QLINK_WIN_RIO", None);
        assert!(!is_win_rio_disabled(), "default unset must allow RIO");

        for off in ["0", "false", "FALSE", "off", "Off", " 0 "] {
            std::env::set_var("QLINK_WIN_RIO", off);
            assert!(is_win_rio_disabled(), "QLINK_WIN_RIO={off:?} must disable RIO");
        }
        for on in ["1", "true", "on", ""] {
            std::env::set_var("QLINK_WIN_RIO", on);
            assert!(!is_win_rio_disabled(), "QLINK_WIN_RIO={on:?} must enable RIO");
        }
        std::env::remove_var("QLINK_WIN_RIO");
        assert!(!is_win_rio_disabled());
    }

    #[test]
    fn pps_tracker_enforces_1500_pps_threshold() {
        let tracker = RioPpsTracker::new(RIO_ACTIVATION_PPS_THRESHOLD);
        // 1499 packets in 1000ms (< 1500 PPS) must never activate
        for i in 0..1499 {
            let ts = (i as u64 * 900) / 1499;
            let (pps, active) = tracker.observe_at(1, ts);
            assert!(!active, "1499 PPS must not activate RIO (pps={pps})");
        }
        // Small startup burst (100 packets in 1ms) must not falsely activate
        let small = RioPpsTracker::new(RIO_ACTIVATION_PPS_THRESHOLD);
        let (_, small_active) = small.observe_at(100, 1);
        assert!(!small_active);

        // 1500th packet within 1s window triggers activation
        let high = RioPpsTracker::new(RIO_ACTIVATION_PPS_THRESHOLD);
        for i in 0..1499 {
            let (_, active) = high.observe_at(1, (i as u64) / 2);
            assert!(!active);
        }
        let (pps, active) = high.observe_at(1, 800);
        assert!(active && pps >= 1500, "1500 PPS must activate (pps={pps})");
    }

    #[cfg(windows)]
    #[test]
    fn abi_layout_and_probe_self_check() {
        let _lock = ENV_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let _g = EnvVarGuard::set("QLINK_WIN_RIO", None);
        verify_abi_layout();
        assert!(
            is_available(),
            "Windows 11 host ws2_32.dll must expose WSAID_MULTIPLE_RIO"
        );
    }

    #[cfg(windows)]
    #[tokio::test]
    async fn rio_loopback_batch16_notify_waker_and_fault_latch_fallback() {
        let _lock = ENV_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let _g = EnvVarGuard::set("QLINK_WIN_RIO", None);

        let std_sock = create_rio_raw_udp_socket(false).unwrap();
        let s2 = socket2::Socket::from(std_sock);
        s2.bind(&"127.0.0.1:0".parse::<SocketAddr>().unwrap().into())
            .unwrap();
        let std_sock: std::net::UdpSocket = s2.into();
        let rx_sock = tokio::net::UdpSocket::from_std(std_sock).unwrap();
        let rx_addr = rx_sock.local_addr().unwrap();

        let peer = tokio::net::UdpSocket::bind("127.0.0.1:0").await.unwrap();
        let peer_addr = peer.local_addr().unwrap();

        let state = SlotRioState::new(true);
        // 1) < 1500 PPS must NOT activate RIO
        assert!(!state.observe_rx_packets(&rx_sock, 1499));
        assert!(!state.is_active());
        assert!(!state.is_latched_fallback());

        // 2) >= 1500 PPS activates RIO engine
        assert!(state.observe_rx_packets(&rx_sock, 1));
        assert!(state.is_active());

        // 3) Burst 20 packets -> single poll_recv_rio caps at RIO_MAX_BATCH_RECV (16) and preserves remaining 4
        for seq in 0u8..20 {
            let pkt = [0x40, seq, b'R', b'I', b'O'];
            peer.send_to(&pkt, rx_addr).await.unwrap();
        }
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;

        let mut received = Vec::new();
        let first_batch = tokio::time::timeout(
            std::time::Duration::from_secs(1),
            std::future::poll_fn(|cx| {
                match state.poll_recv_rio(cx, RIO_MAX_BATCH_RECV, |from, data, _| {
                    assert_eq!(from, peer_addr);
                    received.push(data.to_vec());
                    RioPacketOutcome::Delivered(data.len())
                }) {
                    Some(Poll::Ready(n)) => Poll::Ready(n),
                    Some(Poll::Pending) => Poll::Pending,
                    None => panic!("RIO must remain active"),
                }
            }),
        )
        .await
        .unwrap();
        assert_eq!(first_batch, 16, "RIO batch must dequeue up to 16 packets per poll");

        let second_batch = tokio::time::timeout(
            std::time::Duration::from_secs(1),
            std::future::poll_fn(|cx| {
                match state.poll_recv_rio(cx, RIO_MAX_BATCH_RECV, |from, data, _| {
                    assert_eq!(from, peer_addr);
                    received.push(data.to_vec());
                    RioPacketOutcome::Delivered(data.len())
                }) {
                    Some(Poll::Ready(n)) => Poll::Ready(n),
                    Some(Poll::Pending) => Poll::Pending,
                    None => panic!("RIO must remain active"),
                }
            }),
        )
        .await
        .unwrap();
        assert_eq!(second_batch, 4);
        assert_eq!(received.len(), 20);

        // 4) Poll::Pending -> RIONotify waker wakeup verification:
        // Spawn delayed sender while receiver awaits poll_recv_rio (enters Poll::Pending first!)
        let peer2 = peer;
        tokio::spawn(async move {
            tokio::time::sleep(std::time::Duration::from_millis(30)).await;
            let _ = peer2.send_to(b"\x40WAKE", rx_addr).await;
        });
        let mut wake_pkt = Vec::new();
        let woke_n = tokio::time::timeout(
            std::time::Duration::from_secs(1),
            std::future::poll_fn(|cx| {
                match state.poll_recv_rio(cx, RIO_MAX_BATCH_RECV, |from, data, _| {
                    assert_eq!(from, peer_addr);
                    wake_pkt.extend_from_slice(data);
                    RioPacketOutcome::Delivered(data.len())
                }) {
                    Some(Poll::Ready(n)) => Poll::Ready(n),
                    Some(Poll::Pending) => Poll::Pending,
                    None => panic!("RIO must remain active"),
                }
            }),
        )
        .await
        .unwrap();
        assert_eq!(woke_n, 1);
        assert_eq!(wake_pkt, b"\x40WAKE");

        // 5) Kill-switch QLINK_WIN_RIO=0 immediately disables active RIO and latches fallback
        std::env::set_var("QLINK_WIN_RIO", "0");
        assert!(!state.is_active());
        let res_after_off = std::future::poll_fn(|cx| {
            Poll::Ready(state.poll_recv_rio(cx, 16, |_, _, _| RioPacketOutcome::Consumed))
        })
        .await;
        assert!(res_after_off.is_none());
        assert!(state.is_latched_fallback());
    }

    #[cfg(windows)]
    #[tokio::test]
    async fn rio_single_fault_injection_latches_permanent_fallback() {
        let _lock = ENV_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let _g = EnvVarGuard::set("QLINK_WIN_RIO", None);

        let std_sock = create_rio_raw_udp_socket(false).unwrap();
        let s2 = socket2::Socket::from(std_sock);
        s2.bind(&"127.0.0.1:0".parse::<SocketAddr>().unwrap().into())
            .unwrap();
        let std_sock: std::net::UdpSocket = s2.into();
        let rx_sock = tokio::net::UdpSocket::from_std(std_sock).unwrap();

        let state = SlotRioState::new(true);
        state.inject_fault_after(Some(0));
        assert!(state.try_activate(&rx_sock, 2000));
        assert!(state.is_active());

        let poll_none = std::future::poll_fn(|cx| {
            Poll::Ready(state.poll_recv_rio(cx, 16, |_, _, _| RioPacketOutcome::Consumed))
        })
        .await;
        assert!(poll_none.is_none(), "single RIO fault must trigger immediate fallback");
        assert!(state.is_latched_fallback());
        assert!(!state.is_active());

        // Attempting to re-activate after latched fallback must stay permanently disabled
        assert!(!state.observe_rx_packets(&rx_sock, 5000));
        assert!(!state.try_activate(&rx_sock, 5000));
        assert!(state.is_latched_fallback());
    }
}
