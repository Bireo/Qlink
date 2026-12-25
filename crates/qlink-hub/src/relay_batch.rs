//! Cross-platform UDP batch I/O (`recvmmsg`/`sendmmsg` on Linux/Android + safe non-blocking
//! batch fallback elsewhere) and lock-free `AtomicPeerPair` SeqLock for `qlink-hub` relay hot path.

use qlink_net::mux::{unwrap_v4_mapped, MAGIC_RELAY_QAD};
use std::io;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr, SocketAddrV4, SocketAddrV6};
use std::sync::atomic::{AtomicU16, AtomicU32, AtomicU64, AtomicU8, Ordering};
use std::sync::{Arc, Mutex};
use tokio::net::UdpSocket;

/// Maximum datagrams processed in a single batch syscall/poll turn.
pub const BATCH_SIZE: usize = 64;

/// Maximum UDP relay datagram buffer size per slot (matches legacy 2048-byte buffer).
pub const MAX_RELAY_PACKET_SIZE: usize = 2048;

/// Normalizes `target` IPv4 <-> IPv4-mapped IPv6 form to match our local relay UDP socket family.
#[inline]
pub(crate) fn normalize_udp_target(local: SocketAddr, target: SocketAddr) -> SocketAddr {
    match (local, target) {
        (SocketAddr::V4(_), SocketAddr::V6(v6)) => {
            if let Some(v4) = v6.ip().to_ipv4_mapped() {
                SocketAddr::new(IpAddr::V4(v4), v6.port())
            } else {
                target
            }
        }
        (SocketAddr::V6(_), SocketAddr::V4(v4)) => {
            SocketAddr::new(IpAddr::V6(v4.ip().to_ipv6_mapped()), v4.port())
        }
        _ => target,
    }
}

/// Upper bound on SeqLock optimistic read spins before falling back to `write_guard` lock.
pub const MAX_SEQLOCK_SPINS: usize = 64;

/// Writes a QAD observed-address echo packet `[0x05 | 16B token | ver(4|6) | port BE | ip]`
/// directly into `out` with zero heap allocation, returning the written byte length.
#[inline]
pub fn write_relay_qad_echo(token: &[u8; 16], observed: SocketAddr, out: &mut [u8]) -> usize {
    match observed {
        SocketAddr::V4(v4) => {
            const LEN: usize = 1 + 16 + 1 + 2 + 4;
            if out.len() < LEN {
                return 0;
            }
            out[0] = MAGIC_RELAY_QAD;
            out[1..17].copy_from_slice(token);
            out[17] = 4;
            out[18..20].copy_from_slice(&v4.port().to_be_bytes());
            out[20..24].copy_from_slice(&v4.ip().octets());
            LEN
        }
        SocketAddr::V6(v6) => {
            const LEN: usize = 1 + 16 + 1 + 2 + 16;
            if out.len() < LEN {
                return 0;
            }
            out[0] = MAGIC_RELAY_QAD;
            out[1..17].copy_from_slice(token);
            out[17] = 6;
            out[18..20].copy_from_slice(&v6.port().to_be_bytes());
            out[20..36].copy_from_slice(&v6.ip().octets());
            LEN
        }
    }
}

/// Lock-free atomic storage slot for one IPv4 or IPv6 `SocketAddr` (`family`: `0=None`, `4=V4`, `6=V6`).
#[derive(Debug)]
struct AtomicEndpointSlot {
    family: AtomicU8,
    port: AtomicU16,
    scope_id: AtomicU32,
    addr_hi: AtomicU64,
    addr_lo: AtomicU64,
}

impl AtomicEndpointSlot {
    fn new() -> Self {
        Self {
            family: AtomicU8::new(0),
            port: AtomicU16::new(0),
            scope_id: AtomicU32::new(0),
            addr_hi: AtomicU64::new(0),
            addr_lo: AtomicU64::new(0),
        }
    }

    #[inline]
    fn store_relaxed(&self, addr: Option<SocketAddr>) {
        match addr {
            None => {
                self.family.store(0, Ordering::Relaxed);
                self.port.store(0, Ordering::Relaxed);
                self.scope_id.store(0, Ordering::Relaxed);
                self.addr_hi.store(0, Ordering::Relaxed);
                self.addr_lo.store(0, Ordering::Relaxed);
            }
            Some(SocketAddr::V4(v4)) => {
                let ip_u32 = u32::from_be_bytes(v4.ip().octets());
                self.addr_hi.store(0, Ordering::Relaxed);
                self.addr_lo.store(ip_u32 as u64, Ordering::Relaxed);
                self.port.store(v4.port(), Ordering::Relaxed);
                self.scope_id.store(0, Ordering::Relaxed);
                self.family.store(4, Ordering::Relaxed);
            }
            Some(SocketAddr::V6(v6)) => {
                let octets = v6.ip().octets();
                let hi = u64::from_be_bytes([
                    octets[0], octets[1], octets[2], octets[3], octets[4], octets[5], octets[6],
                    octets[7],
                ]);
                let lo = u64::from_be_bytes([
                    octets[8], octets[9], octets[10], octets[11], octets[12], octets[13],
                    octets[14], octets[15],
                ]);
                self.addr_hi.store(hi, Ordering::Relaxed);
                self.addr_lo.store(lo, Ordering::Relaxed);
                self.port.store(v6.port(), Ordering::Relaxed);
                self.scope_id.store(v6.scope_id(), Ordering::Relaxed);
                self.family.store(6, Ordering::Relaxed);
            }
        }
    }

    #[inline]
    fn load_relaxed(&self) -> Option<SocketAddr> {
        match self.family.load(Ordering::Relaxed) {
            4 => {
                let lo = self.addr_lo.load(Ordering::Relaxed) as u32;
                let port = self.port.load(Ordering::Relaxed);
                Some(SocketAddr::V4(SocketAddrV4::new(
                    Ipv4Addr::from(lo.to_be_bytes()),
                    port,
                )))
            }
            6 => {
                let hi = self.addr_hi.load(Ordering::Relaxed).to_be_bytes();
                let lo = self.addr_lo.load(Ordering::Relaxed).to_be_bytes();
                let mut octets = [0u8; 16];
                octets[..8].copy_from_slice(&hi);
                octets[8..].copy_from_slice(&lo);
                let port = self.port.load(Ordering::Relaxed);
                let scope_id = self.scope_id.load(Ordering::Relaxed);
                Some(SocketAddr::V6(SocketAddrV6::new(
                    Ipv6Addr::from(octets),
                    port,
                    0,
                    scope_id,
                )))
            }
            _ => None,
        }
    }
}

#[derive(Debug)]
struct PeerWriteState {
    addrs: [Option<SocketAddr>; 2],
    last_seen_ms: [u64; 2],
}

/// 100% safe-Rust pure-atomic SeqLock storing a pair of relay peer endpoints (`IPv4`/`IPv6`).
///
/// - **Hot path (`is_reg == false`)**: lock-free, zero-allocation, zero-`unsafe` optimistic
///   SeqLock read bounded to [`MAX_SEQLOCK_SPINS`] retries (falls back to `write_guard` lock
///   if exceeded, preventing livelock under heavy writer preemption).
/// - **Write path (registration / roaming rebind)**: serialized under `write_guard`.
#[derive(Debug)]
pub struct AtomicPeerPair {
    seq: AtomicU64,
    slots: [AtomicEndpointSlot; 2],
    write_guard: Mutex<PeerWriteState>,
}

impl AtomicPeerPair {
    pub fn new() -> Self {
        Self {
            seq: AtomicU64::new(0),
            slots: [AtomicEndpointSlot::new(), AtomicEndpointSlot::new()],
            write_guard: Mutex::new(PeerWriteState {
                addrs: [None, None],
                last_seen_ms: [0, 0],
            }),
        }
    }

    #[inline]
    fn publish_slots_locked(&self, addrs: &[Option<SocketAddr>; 2]) {
        let s = self.seq.load(Ordering::Relaxed);
        debug_assert_eq!(s & 1, 0, "SeqLock sequence counter must be even under write_guard");
        self.seq.store(s.wrapping_add(1), Ordering::Release);
        std::sync::atomic::fence(Ordering::Release);
        self.slots[0].store_relaxed(addrs[0]);
        self.slots[1].store_relaxed(addrs[1]);
        std::sync::atomic::fence(Ordering::Release);
        self.seq.store(s.wrapping_add(2), Ordering::Release);
    }

    /// Reads the endpoint pair optimistically up to `max_spins` times, falling back to
    /// `write_guard` if contended. Returns `(pair, used_fallback)`.
    #[inline]
    pub fn read_pair_bounded(&self, max_spins: usize) -> ([Option<SocketAddr>; 2], bool) {
        for _ in 0..max_spins {
            let seq1 = self.seq.load(Ordering::Acquire);
            if seq1 & 1 != 0 {
                std::hint::spin_loop();
                continue;
            }
            std::sync::atomic::fence(Ordering::Acquire);
            let p0 = self.slots[0].load_relaxed();
            let p1 = self.slots[1].load_relaxed();
            std::sync::atomic::fence(Ordering::Acquire);
            let seq2 = self.seq.load(Ordering::Acquire);
            if seq1 == seq2 {
                return ([p0, p1], false);
            }
            std::hint::spin_loop();
        }
        let guard = self.write_guard.lock().unwrap_or_else(|e| e.into_inner());
        (guard.addrs, true)
    }

    #[inline]
    pub fn read_pair(&self) -> [Option<SocketAddr>; 2] {
        self.read_pair_bounded(MAX_SEQLOCK_SPINS).0
    }

    /// Resolves the forwarding target peer for `from_raw`.
    ///
    /// - Returns `Some(Some(peer))` when `from_raw` matches one slot and the peer slot is populated.
    /// - Returns `Some(None)` when `from_raw` is registered/known but the remote peer hasn't arrived yet.
    /// - Returns `None` when both slots are occupied by other endpoints and `is_reg == false`.
    #[inline]
    pub fn resolve_peer(
        &self,
        from_raw: SocketAddr,
        now_ms: u64,
        is_reg: bool,
    ) -> Option<Option<SocketAddr>> {
        if !is_reg {
            let [p0, p1] = self.read_pair();
            match (p0, p1) {
                (Some(a0), Some(a1)) => {
                    if a0 == from_raw {
                        return Some(Some(a1));
                    } else if a1 == from_raw {
                        return Some(Some(a0));
                    } else {
                        return None;
                    }
                }
                (Some(a0), None) if a0 == from_raw => return Some(None),
                (None, Some(a1)) if a1 == from_raw => return Some(None),
                _ => {}
            }
        }
        self.resolve_peer_slow(from_raw, now_ms, is_reg)
    }

    #[cold]
    fn resolve_peer_slow(
        &self,
        from_raw: SocketAddr,
        now_ms: u64,
        is_reg: bool,
    ) -> Option<Option<SocketAddr>> {
        let mut guard = self.write_guard.lock().unwrap_or_else(|e| e.into_inner());
        if guard.addrs[0] == Some(from_raw) {
            guard.last_seen_ms[0] = now_ms;
            return Some(guard.addrs[1]);
        }
        if guard.addrs[1] == Some(from_raw) {
            guard.last_seen_ms[1] = now_ms;
            return Some(guard.addrs[0]);
        }
        if guard.addrs[0].is_none() {
            guard.addrs[0] = Some(from_raw);
            guard.last_seen_ms[0] = now_ms;
            self.publish_slots_locked(&guard.addrs);
            return Some(guard.addrs[1]);
        }
        if guard.addrs[1].is_none() {
            guard.addrs[1] = Some(from_raw);
            guard.last_seen_ms[1] = now_ms;
            self.publish_slots_locked(&guard.addrs);
            return Some(guard.addrs[0]);
        }
        if is_reg {
            // Stage 5.4 socket rebind / Wi-Fi <-> 5G roam with valid 128-bit session token:
            // match same IP first (NAT port rebind), else replace the quieter slot so the active
            // remote peer is never evicted.
            let from_ip = unwrap_v4_mapped(from_raw).ip();
            let replace_idx = if guard.addrs[0].is_some_and(|a| unwrap_v4_mapped(a).ip() == from_ip) {
                0
            } else if guard.addrs[1].is_some_and(|a| unwrap_v4_mapped(a).ip() == from_ip) {
                1
            } else if guard.last_seen_ms[0] <= guard.last_seen_ms[1] {
                0
            } else {
                1
            };
            guard.addrs[replace_idx] = Some(from_raw);
            guard.last_seen_ms[replace_idx] = now_ms;
            self.publish_slots_locked(&guard.addrs);
            return Some(guard.addrs[1 - replace_idx]);
        }
        None
    }

    #[cfg(test)]
    fn force_seq_for_test(&self, val: u64) {
        self.seq.store(val, Ordering::SeqCst);
    }
}

#[cfg(any(target_os = "linux", target_os = "android"))]
mod linux_abi {
    use super::{Ipv4Addr, Ipv6Addr, SocketAddr, SocketAddrV4, SocketAddrV6};
    use std::ffi::{c_int, c_uint, c_void};

    pub const AF_INET: u16 = 2;
    pub const AF_INET6: u16 = 10;
    pub const MSG_DONTWAIT: c_int = 0x40;

    #[repr(C)]
    #[derive(Copy, Clone)]
    pub struct IoVec {
        pub iov_base: *mut c_void,
        pub iov_len: usize,
    }

    // SAFETY: Raw pointers inside `IoVec` are strictly initialized before synchronous FFI
    // calls (`recvmmsg`/`sendmmsg`) and point exclusively into the owning `RecvBatch`/`SendBatch`.
    unsafe impl Send for IoVec {}
    unsafe impl Sync for IoVec {}

    impl IoVec {
        pub const fn zeroed() -> Self {
            Self {
                iov_base: std::ptr::null_mut(),
                iov_len: 0,
            }
        }
    }

    #[cfg(not(target_env = "musl"))]
    #[repr(C)]
    #[derive(Copy, Clone)]
    pub struct MsgHdr {
        pub msg_name: *mut c_void,
        pub msg_namelen: u32,
        pub msg_iov: *mut IoVec,
        pub msg_iovlen: usize,
        pub msg_control: *mut c_void,
        pub msg_controllen: usize,
        pub msg_flags: c_int,
    }

    #[cfg(target_env = "musl")]
    #[repr(C)]
    #[derive(Copy, Clone)]
    pub struct MsgHdr {
        pub msg_name: *mut c_void,
        pub msg_namelen: u32,
        pub msg_iov: *mut IoVec,
        pub msg_iovlen: c_int,
        #[cfg(target_pointer_width = "64")]
        pub __pad1: c_int,
        pub msg_control: *mut c_void,
        pub msg_controllen: u32,
        #[cfg(target_pointer_width = "64")]
        pub __pad2: c_int,
        pub msg_flags: c_int,
    }

    // SAFETY: Pointers inside `MsgHdr` are only populated during synchronous FFI syscalls.
    unsafe impl Send for MsgHdr {}
    unsafe impl Sync for MsgHdr {}

    impl MsgHdr {
        pub const fn zeroed() -> Self {
            Self::new(std::ptr::null_mut(), 0, std::ptr::null_mut())
        }

        #[inline]
        pub const fn new(msg_name: *mut c_void, msg_namelen: u32, msg_iov: *mut IoVec) -> Self {
            #[cfg(not(target_env = "musl"))]
            {
                Self {
                    msg_name,
                    msg_namelen,
                    msg_iov,
                    msg_iovlen: 1,
                    msg_control: std::ptr::null_mut(),
                    msg_controllen: 0,
                    msg_flags: 0,
                }
            }
            #[cfg(target_env = "musl")]
            {
                Self {
                    msg_name,
                    msg_namelen,
                    msg_iov,
                    msg_iovlen: 1,
                    #[cfg(target_pointer_width = "64")]
                    __pad1: 0,
                    msg_control: std::ptr::null_mut(),
                    msg_controllen: 0,
                    #[cfg(target_pointer_width = "64")]
                    __pad2: 0,
                    msg_flags: 0,
                }
            }
        }
    }

    #[repr(C)]
    #[derive(Copy, Clone)]
    pub struct MMsgHdr {
        pub msg_hdr: MsgHdr,
        pub msg_len: c_uint,
    }

    impl MMsgHdr {
        pub const fn zeroed() -> Self {
            Self {
                msg_hdr: MsgHdr::zeroed(),
                msg_len: 0,
            }
        }

        #[inline]
        pub const fn new(msg_name: *mut c_void, msg_namelen: u32, msg_iov: *mut IoVec) -> Self {
            Self {
                msg_hdr: MsgHdr::new(msg_name, msg_namelen, msg_iov),
                msg_len: 0,
            }
        }
    }

    #[repr(C)]
    #[derive(Copy, Clone)]
    pub struct RawSockAddrIn {
        pub sin_family: u16,
        pub sin_port: u16,
        pub sin_addr: [u8; 4],
        pub sin_zero: [u8; 8],
    }

    #[repr(C)]
    #[derive(Copy, Clone)]
    pub struct RawSockAddrIn6 {
        pub sin6_family: u16,
        pub sin6_port: u16,
        pub sin6_flowinfo: u32,
        pub sin6_addr: [u8; 16],
        pub sin6_scope_id: u32,
    }

    #[repr(C)]
    #[derive(Copy, Clone)]
    pub union RawSockAddrStorage {
        pub family: u16,
        pub v4: RawSockAddrIn,
        pub v6: RawSockAddrIn6,
        pub _align: [u64; 16],
    }

    impl RawSockAddrStorage {
        pub const fn zeroed() -> Self {
            Self { _align: [0; 16] }
        }
    }

    pub const RAW_SOCKADDR_STORAGE_LEN: u32 =
        std::mem::size_of::<RawSockAddrStorage>() as u32;

    #[cfg(target_pointer_width = "64")]
    const _: () = {
        assert!(std::mem::size_of::<IoVec>() == 16);
        assert!(std::mem::offset_of!(IoVec, iov_base) == 0);
        assert!(std::mem::offset_of!(IoVec, iov_len) == 8);

        assert!(std::mem::size_of::<MsgHdr>() == 56);
        assert!(std::mem::offset_of!(MsgHdr, msg_name) == 0);
        assert!(std::mem::offset_of!(MsgHdr, msg_namelen) == 8);
        assert!(std::mem::offset_of!(MsgHdr, msg_iov) == 16);
        assert!(std::mem::offset_of!(MsgHdr, msg_iovlen) == 24);
        assert!(std::mem::offset_of!(MsgHdr, msg_control) == 32);
        assert!(std::mem::offset_of!(MsgHdr, msg_controllen) == 40);
        assert!(std::mem::offset_of!(MsgHdr, msg_flags) == 48);

        assert!(std::mem::size_of::<MMsgHdr>() == 64);
        assert!(std::mem::offset_of!(MMsgHdr, msg_hdr) == 0);
        assert!(std::mem::offset_of!(MMsgHdr, msg_len) == 56);

        assert!(std::mem::size_of::<RawSockAddrIn>() == 16);
        assert!(std::mem::size_of::<RawSockAddrIn6>() == 28);
        assert!(std::mem::size_of::<RawSockAddrStorage>() == 128);
        assert!(std::mem::align_of::<RawSockAddrStorage>() == 8);
    };

    #[cfg(target_pointer_width = "32")]
    const _: () = {
        assert!(std::mem::size_of::<IoVec>() == 8);
        assert!(std::mem::offset_of!(IoVec, iov_base) == 0);
        assert!(std::mem::offset_of!(IoVec, iov_len) == 4);

        assert!(std::mem::size_of::<MsgHdr>() == 28);
        assert!(std::mem::offset_of!(MsgHdr, msg_name) == 0);
        assert!(std::mem::offset_of!(MsgHdr, msg_namelen) == 4);
        assert!(std::mem::offset_of!(MsgHdr, msg_iov) == 8);
        assert!(std::mem::offset_of!(MsgHdr, msg_iovlen) == 12);
        assert!(std::mem::offset_of!(MsgHdr, msg_control) == 16);
        assert!(std::mem::offset_of!(MsgHdr, msg_controllen) == 20);
        assert!(std::mem::offset_of!(MsgHdr, msg_flags) == 24);

        assert!(std::mem::size_of::<MMsgHdr>() == 32);
        assert!(std::mem::offset_of!(MMsgHdr, msg_hdr) == 0);
        assert!(std::mem::offset_of!(MMsgHdr, msg_len) == 28);

        assert!(std::mem::size_of::<RawSockAddrIn>() == 16);
        assert!(std::mem::size_of::<RawSockAddrIn6>() == 28);
        assert!(std::mem::size_of::<RawSockAddrStorage>() == 128);
    };

    #[inline]
    pub fn encode_raw_sockaddr(addr: SocketAddr, storage: &mut RawSockAddrStorage) -> u32 {
        match addr {
            SocketAddr::V4(v4) => {
                storage.v4 = RawSockAddrIn {
                    sin_family: AF_INET,
                    sin_port: v4.port().to_be(),
                    sin_addr: v4.ip().octets(),
                    sin_zero: [0; 8],
                };
                std::mem::size_of::<RawSockAddrIn>() as u32
            }
            SocketAddr::V6(v6) => {
                storage.v6 = RawSockAddrIn6 {
                    sin6_family: AF_INET6,
                    sin6_port: v6.port().to_be(),
                    sin6_flowinfo: v6.flowinfo().to_be(),
                    sin6_addr: v6.ip().octets(),
                    sin6_scope_id: v6.scope_id(),
                };
                std::mem::size_of::<RawSockAddrIn6>() as u32
            }
        }
    }

    #[inline]
    pub fn decode_raw_sockaddr(storage: &RawSockAddrStorage, namelen: u32) -> Option<SocketAddr> {
        let len = namelen as usize;
        if len < std::mem::size_of::<u16>() {
            return None;
        }
        // SAFETY: `storage` starts with `family: u16` at offset 0 for both `sockaddr_in` and `sockaddr_in6`.
        let family = unsafe { storage.family };
        match family {
            AF_INET if len >= std::mem::size_of::<RawSockAddrIn>() => {
                // SAFETY: Kernel wrote a valid `sockaddr_in` of size >= 16 bytes.
                let v4 = unsafe { storage.v4 };
                Some(SocketAddr::V4(SocketAddrV4::new(
                    Ipv4Addr::from(v4.sin_addr),
                    u16::from_be(v4.sin_port),
                )))
            }
            AF_INET6 if len >= std::mem::size_of::<RawSockAddrIn6>() => {
                // SAFETY: Kernel wrote a valid `sockaddr_in6` of size >= 28 bytes.
                let v6 = unsafe { storage.v6 };
                Some(SocketAddr::V6(SocketAddrV6::new(
                    Ipv6Addr::from(v6.sin6_addr),
                    u16::from_be(v6.sin6_port),
                    u32::from_be(v6.sin6_flowinfo),
                    v6.sin6_scope_id,
                )))
            }
            _ => None,
        }
    }

    extern "C" {
        pub fn recvmmsg(
            sockfd: c_int,
            msgvec: *mut MMsgHdr,
            vlen: c_uint,
            flags: c_int,
            timeout: *mut c_void,
        ) -> c_int;
        pub fn sendmmsg(
            sockfd: c_int,
            msgvec: *mut MMsgHdr,
            vlen: c_uint,
            flags: c_int,
        ) -> c_int;
    }
}

fn boxed_array<T: Clone, const N: usize>(val: T) -> Box<[T; N]> {
    vec![val; N]
        .into_boxed_slice()
        .try_into()
        .unwrap_or_else(|_| unreachable!())
}

/// Pre-allocated per-worker receive batch buffer (`BATCH_SIZE * MAX_RELAY_PACKET_SIZE` = 128 KiB
/// on heap, keeping async worker task futures tiny with zero per-batch allocations).
pub struct RecvBatch {
    packets: Box<[[u8; MAX_RELAY_PACKET_SIZE]; BATCH_SIZE]>,
    addrs: [SocketAddr; BATCH_SIZE],
    lens: [usize; BATCH_SIZE],
    len: usize,
    #[cfg(any(target_os = "linux", target_os = "android"))]
    raw_addrs: Box<[linux_abi::RawSockAddrStorage; BATCH_SIZE]>,
    #[cfg(any(target_os = "linux", target_os = "android"))]
    iovecs: Box<[linux_abi::IoVec; BATCH_SIZE]>,
    #[cfg(any(target_os = "linux", target_os = "android"))]
    mmsgs: Box<[linux_abi::MMsgHdr; BATCH_SIZE]>,
}

impl RecvBatch {
    pub fn new() -> Self {
        let placeholder = SocketAddr::new(IpAddr::V4(Ipv4Addr::UNSPECIFIED), 0);
        Self {
            packets: boxed_array([0u8; MAX_RELAY_PACKET_SIZE]),
            addrs: [placeholder; BATCH_SIZE],
            lens: [0; BATCH_SIZE],
            len: 0,
            #[cfg(any(target_os = "linux", target_os = "android"))]
            raw_addrs: boxed_array(linux_abi::RawSockAddrStorage::zeroed()),
            #[cfg(any(target_os = "linux", target_os = "android"))]
            iovecs: boxed_array(linux_abi::IoVec::zeroed()),
            #[cfg(any(target_os = "linux", target_os = "android"))]
            mmsgs: boxed_array(linux_abi::MMsgHdr::zeroed()),
        }
    }

    #[inline]
    pub fn clear(&mut self) {
        self.len = 0;
    }

    #[inline]
    pub fn packet_len(&self, idx: usize) -> usize {
        self.lens[idx]
    }

    #[inline]
    pub fn packet_addr(&self, idx: usize) -> SocketAddr {
        self.addrs[idx]
    }

    #[inline]
    pub fn packet_slice(&self, idx: usize) -> &[u8] {
        &self.packets[idx][..self.lens[idx]]
    }

    #[inline]
    pub fn packet_mut(&mut self, idx: usize) -> &mut [u8] {
        &mut self.packets[idx]
    }
}

/// Pre-allocated per-worker outbound batch descriptor referencing slots inside [`RecvBatch`].
pub struct SendBatch {
    entries: [(SocketAddr, usize, usize); BATCH_SIZE],
    len: usize,
    #[cfg(any(target_os = "linux", target_os = "android"))]
    raw_addrs: Box<[linux_abi::RawSockAddrStorage; BATCH_SIZE]>,
    #[cfg(any(target_os = "linux", target_os = "android"))]
    iovecs: Box<[linux_abi::IoVec; BATCH_SIZE]>,
    #[cfg(any(target_os = "linux", target_os = "android"))]
    mmsgs: Box<[linux_abi::MMsgHdr; BATCH_SIZE]>,
}

impl SendBatch {
    pub fn new() -> Self {
        let placeholder = SocketAddr::new(IpAddr::V4(Ipv4Addr::UNSPECIFIED), 0);
        Self {
            entries: [(placeholder, 0, 0); BATCH_SIZE],
            len: 0,
            #[cfg(any(target_os = "linux", target_os = "android"))]
            raw_addrs: boxed_array(linux_abi::RawSockAddrStorage::zeroed()),
            #[cfg(any(target_os = "linux", target_os = "android"))]
            iovecs: boxed_array(linux_abi::IoVec::zeroed()),
            #[cfg(any(target_os = "linux", target_os = "android"))]
            mmsgs: boxed_array(linux_abi::MMsgHdr::zeroed()),
        }
    }

    #[inline]
    pub fn clear(&mut self) {
        self.len = 0;
    }

    #[inline]
    pub fn is_empty(&self) -> bool {
        self.len == 0
    }

    #[inline]
    pub fn push(&mut self, dest: SocketAddr, slot_idx: usize, pkt_len: usize) {
        debug_assert!(self.len < BATCH_SIZE);
        if self.len < BATCH_SIZE {
            self.entries[self.len] = (dest, slot_idx, pkt_len);
            self.len += 1;
        }
    }
}

/// Cross-platform batched UDP socket wrapper.
///
/// - On Linux/Android: uses `recvmmsg` inside `UdpSocket::try_io(Interest::READABLE, ...)` draining
///   all ready datagrams up to `BATCH_SIZE = 64` or `EAGAIN`/`EWOULDBLOCK` (preventing epoll
///   edge-triggered starvation), and flushes outbound batches via `sendmmsg`.
/// - On Windows / non-Linux Unix: uses safe non-blocking `try_recv_from` (up to `BATCH_SIZE = 64`
///   packets until `WouldBlock`) and immediate batch send fallback.
pub struct UdpBatchSocket {
    sock: Arc<UdpSocket>,
}

impl UdpBatchSocket {
    pub fn new(sock: Arc<UdpSocket>) -> Self {
        Self { sock }
    }

    #[cfg(any(target_os = "linux", target_os = "android"))]
    pub async fn recv_batch(&self, buf: &mut RecvBatch) -> io::Result<usize> {
        buf.clear();
        loop {
            self.sock.readable().await?;
            match self
                .sock
                .try_io(tokio::io::Interest::READABLE, || self.try_recv_batch_inner(buf))
            {
                Ok(n) => return Ok(n),
                Err(e) if e.kind() == io::ErrorKind::WouldBlock => {
                    if buf.len > 0 {
                        return Ok(buf.len);
                    }
                    continue;
                }
                Err(e) => {
                    if buf.len > 0 {
                        return Ok(buf.len);
                    }
                    if e.kind() == io::ErrorKind::ConnectionReset {
                        continue;
                    }
                    return Err(e);
                }
            }
        }
    }

    #[cfg(any(target_os = "linux", target_os = "android"))]
    fn try_recv_batch_inner(&self, buf: &mut RecvBatch) -> io::Result<usize> {
        use std::ffi::{c_uint, c_void};
        use std::os::fd::AsRawFd;

        let fd = self.sock.as_raw_fd();
        while buf.len < BATCH_SIZE {
            let start = buf.len;
            let rem = BATCH_SIZE - start;
            for i in start..BATCH_SIZE {
                buf.iovecs[i] = linux_abi::IoVec {
                    iov_base: buf.packets[i].as_mut_ptr().cast::<c_void>(),
                    iov_len: MAX_RELAY_PACKET_SIZE,
                };
                buf.mmsgs[i] = linux_abi::MMsgHdr::new(
                    (&mut buf.raw_addrs[i] as *mut linux_abi::RawSockAddrStorage).cast::<c_void>(),
                    linux_abi::RAW_SOCKADDR_STORAGE_LEN,
                    &mut buf.iovecs[i] as *mut linux_abi::IoVec,
                );
            }
            // SAFETY: `mmsgs[start..]` has `rem` initialized entries pointing into disjoint heap
            // allocations inside `buf` (`packets`, `raw_addrs`, `iovecs`) valid for this call.
            let ret = unsafe {
                linux_abi::recvmmsg(
                    fd,
                    buf.mmsgs[start..].as_mut_ptr(),
                    rem as c_uint,
                    linux_abi::MSG_DONTWAIT,
                    std::ptr::null_mut(),
                )
            };
            if ret < 0 {
                let err = io::Error::last_os_error();
                if err.kind() == io::ErrorKind::Interrupted {
                    continue;
                }
                // Propagate `WouldBlock` (`EAGAIN`/`EWOULDBLOCK`) so Tokio's `try_io` clears
                // the epoll `READABLE` bit only after the kernel queue is fully drained.
                return Err(err);
            }
            let count = ret as usize;
            if count == 0 {
                return Err(io::Error::from(io::ErrorKind::WouldBlock));
            }
            for i in start..(start + count) {
                let pkt_len = (buf.mmsgs[i].msg_len as usize).min(MAX_RELAY_PACKET_SIZE);
                let namelen = buf.mmsgs[i].msg_hdr.msg_namelen;
                if let Some(addr) = linux_abi::decode_raw_sockaddr(&buf.raw_addrs[i], namelen) {
                    buf.addrs[buf.len] = addr;
                    buf.lens[buf.len] = pkt_len;
                    if buf.len != i {
                        buf.packets.swap(buf.len, i);
                    }
                    buf.len += 1;
                }
            }
        }
        Ok(buf.len)
    }

    #[cfg(any(target_os = "linux", target_os = "android"))]
    pub async fn send_batch(
        &self,
        recv_buf: &RecvBatch,
        send_buf: &mut SendBatch,
    ) -> io::Result<usize> {
        if send_buf.len == 0 {
            return Ok(0);
        }
        let total = send_buf.len;
        let mut sent = 0usize;
        let mut writable_retries = 0u8;
        while sent < total {
            match self.sock.try_io(tokio::io::Interest::WRITABLE, || {
                self.try_send_batch_inner(recv_buf, send_buf, &mut sent)
            }) {
                Ok(()) => {}
                Err(e) if e.kind() == io::ErrorKind::WouldBlock => {
                    writable_retries += 1;
                    if writable_retries > 4 {
                        break;
                    }
                    self.sock.writable().await?;
                }
                Err(_) => {
                    sent += 1;
                }
            }
        }
        send_buf.clear();
        Ok(sent)
    }

    #[cfg(any(target_os = "linux", target_os = "android"))]
    fn try_send_batch_inner(
        &self,
        recv_buf: &RecvBatch,
        send_buf: &mut SendBatch,
        sent: &mut usize,
    ) -> io::Result<()> {
        use std::ffi::{c_uint, c_void};
        use std::os::fd::AsRawFd;

        let fd = self.sock.as_raw_fd();
        let total = send_buf.len;
        while *sent < total {
            let start = *sent;
            let rem = total - start;
            for i in start..total {
                let (dest, slot_idx, pkt_len) = send_buf.entries[i];
                let namelen = linux_abi::encode_raw_sockaddr(dest, &mut send_buf.raw_addrs[i]);
                send_buf.iovecs[i] = linux_abi::IoVec {
                    iov_base: recv_buf.packets[slot_idx][..pkt_len]
                        .as_ptr()
                        .cast_mut()
                        .cast::<c_void>(),
                    iov_len: pkt_len,
                };
                send_buf.mmsgs[i] = linux_abi::MMsgHdr::new(
                    (&mut send_buf.raw_addrs[i] as *mut linux_abi::RawSockAddrStorage)
                        .cast::<c_void>(),
                    namelen,
                    &mut send_buf.iovecs[i] as *mut linux_abi::IoVec,
                );
            }
            // SAFETY: `mmsgs[start..total]` has `rem` initialized entries reading from immutable
            // slices in `recv_buf.packets` and peer addresses in `send_buf.raw_addrs`.
            let ret = unsafe {
                linux_abi::sendmmsg(
                    fd,
                    send_buf.mmsgs[start..].as_mut_ptr(),
                    rem as c_uint,
                    linux_abi::MSG_DONTWAIT,
                )
            };
            if ret < 0 {
                let err = io::Error::last_os_error();
                if err.kind() == io::ErrorKind::Interrupted {
                    continue;
                }
                if err.kind() == io::ErrorKind::WouldBlock {
                    return Err(err);
                }
                *sent += 1;
                continue;
            }
            let count = ret as usize;
            if count == 0 {
                return Err(io::Error::from(io::ErrorKind::WouldBlock));
            }
            *sent += count;
        }
        Ok(())
    }

    #[cfg(not(any(target_os = "linux", target_os = "android")))]
    pub async fn recv_batch(&self, buf: &mut RecvBatch) -> io::Result<usize> {
        buf.clear();
        loop {
            self.sock.readable().await?;
            let mut transient_resets = 0u8;
            while buf.len < BATCH_SIZE {
                match self.sock.try_recv_from(&mut buf.packets[buf.len]) {
                    Ok((n, addr)) => {
                        buf.lens[buf.len] = n.min(MAX_RELAY_PACKET_SIZE);
                        buf.addrs[buf.len] = addr;
                        buf.len += 1;
                    }
                    Err(e) if e.kind() == io::ErrorKind::WouldBlock => {
                        break;
                    }
                    Err(e) if e.kind() == io::ErrorKind::Interrupted => {
                        continue;
                    }
                    Err(e) if e.kind() == io::ErrorKind::ConnectionReset => {
                        transient_resets += 1;
                        if transient_resets > 16 {
                            break;
                        }
                        continue;
                    }
                    Err(e) => {
                        if buf.len > 0 {
                            return Ok(buf.len);
                        }
                        return Err(e);
                    }
                }
            }
            if buf.len > 0 {
                return Ok(buf.len);
            }
        }
    }

    #[cfg(not(any(target_os = "linux", target_os = "android")))]
    pub async fn send_batch(
        &self,
        recv_buf: &RecvBatch,
        send_buf: &mut SendBatch,
    ) -> io::Result<usize> {
        let total = send_buf.len;
        let mut sent = 0usize;
        let mut idx = 0usize;
        let mut writable_retries = 0u8;
        while idx < total {
            let (dest, slot_idx, pkt_len) = send_buf.entries[idx];
            match self
                .sock
                .try_send_to(&recv_buf.packets[slot_idx][..pkt_len], dest)
            {
                Ok(_) => {
                    sent += 1;
                    idx += 1;
                }
                Err(e) if e.kind() == io::ErrorKind::WouldBlock => {
                    writable_retries += 1;
                    if writable_retries > 4 {
                        break;
                    }
                    self.sock.writable().await?;
                }
                Err(_) => {
                    idx += 1;
                }
            }
        }
        send_buf.clear();
        Ok(sent)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::AtomicBool;
    use std::sync::Arc;

    #[test]
    fn atomic_peer_pair_ipv4_ipv6_and_roaming_rebind() {
        let pair = AtomicPeerPair::new();
        let a_v4: SocketAddr = "198.51.100.10:40001".parse().unwrap();
        let b_v4: SocketAddr = "203.0.113.20:40002".parse().unwrap();
        let unknown_v4: SocketAddr = "192.0.2.99:55555".parse().unwrap();

        // Peer A registers first (remote peer B not yet present).
        assert_eq!(pair.resolve_peer(a_v4, 100, true), Some(None));
        // Data packet from unknown peer before B registers claims slot 1 (same as legacy).
        // Test reg from B first:
        assert_eq!(pair.resolve_peer(b_v4, 200, true), Some(Some(a_v4)));

        // Fast-path forwarding in both directions:
        assert_eq!(pair.resolve_peer(a_v4, 210, false), Some(Some(b_v4)));
        assert_eq!(pair.resolve_peer(b_v4, 210, false), Some(Some(a_v4)));
        // Unknown source on non-registration packet is rejected:
        assert_eq!(pair.resolve_peer(unknown_v4, 220, false), None);

        // NAT port rebind on same IPv4 (replaces A's slot while keeping B):
        let a_v4_rebind: SocketAddr = "198.51.100.10:41111".parse().unwrap();
        assert_eq!(pair.resolve_peer(a_v4_rebind, 300, true), Some(Some(b_v4)));
        assert_eq!(pair.resolve_peer(b_v4, 310, false), Some(Some(a_v4_rebind)));
        assert_eq!(pair.resolve_peer(a_v4, 310, false), None);

        // Roaming to IPv6 (with non-zero scope_id): B was seen at 200, A was seen at 300,
        // wait - if B sends a keepalive at 350 first, A is quieter (300 <= 350) so A gets replaced.
        assert_eq!(pair.resolve_peer(b_v4, 350, true), Some(Some(a_v4_rebind)));
        let a_v6 = SocketAddr::V6(SocketAddrV6::new(
            "fe80::1234:5678:9abc:def0".parse().unwrap(),
            51820,
            0,
            7,
        ));
        assert_eq!(pair.resolve_peer(a_v6, 400, true), Some(Some(b_v4)));
        assert_eq!(pair.resolve_peer(b_v4, 410, false), Some(Some(a_v6)));
        let [s0, s1] = pair.read_pair();
        assert!(s0 == Some(a_v6) || s1 == Some(a_v6));
        let recovered_v6 = if s0 == Some(a_v6) { s0 } else { s1 };
        match recovered_v6 {
            Some(SocketAddr::V6(v6)) => assert_eq!(v6.scope_id(), 7),
            other => panic!("expected IPv6 with scope_id=7, got {other:?}"),
        }
    }

    #[test]
    fn atomic_peer_pair_seqlock_64_spin_boundary_prevents_livelock() {
        let pair = AtomicPeerPair::new();
        let a: SocketAddr = "10.0.0.1:1001".parse().unwrap();
        let b: SocketAddr = "10.0.0.2:1002".parse().unwrap();
        assert_eq!(pair.resolve_peer(a, 10, true), Some(None));
        assert_eq!(pair.resolve_peer(b, 20, true), Some(Some(a)));

        let ([p0, p1], used_fallback_normal) = pair.read_pair_bounded(MAX_SEQLOCK_SPINS);
        assert!(!used_fallback_normal);
        assert_eq!([p0, p1], [Some(a), Some(b)]);

        // Force odd seq to simulate stalled/contended writer and verify bounded 64-spin fallback.
        pair.force_seq_for_test(1);
        let ([f0, f1], used_fallback_contended) = pair.read_pair_bounded(MAX_SEQLOCK_SPINS);
        assert!(
            used_fallback_contended,
            "exceeding MAX_SEQLOCK_SPINS=64 must trigger lock fallback instead of livelock"
        );
        assert_eq!([f0, f1], [Some(a), Some(b)]);
    }

    #[test]
    fn atomic_peer_pair_concurrent_v4_v6_roaming_stress() {
        let pair = Arc::new(AtomicPeerPair::new());
        let a_init: SocketAddr = "192.0.2.1:10000".parse().unwrap();
        let b_fixed: SocketAddr = "[2001:db8::2]:20000".parse().unwrap();
        pair.resolve_peer(a_init, 1, true);
        pair.resolve_peer(b_fixed, 2, true);

        let stop = Arc::new(AtomicBool::new(false));
        let mut readers = Vec::new();
        for _ in 0..4 {
            let p = pair.clone();
            let s = stop.clone();
            readers.push(std::thread::spawn(move || {
                let mut valid_reads = 0usize;
                while !s.load(Ordering::Relaxed) {
                    let [s0, s1] = p.read_pair();
                    assert!(s0.is_some() && s1.is_some(), "endpoints must never tear to None");
                    if let (Some(e0), Some(e1)) = (s0, s1) {
                        assert!(e0 == b_fixed || e1 == b_fixed, "fixed peer must never be torn");
                        let other = if e0 == b_fixed { e1 } else { e0 };
                        // Every written address uses port = 10000 + (iter % 500) and matching IP version.
                        match other {
                            SocketAddr::V4(v4) => {
                                assert_eq!(v4.ip().octets()[0..3], [192, 0, 2]);
                                assert!((10000..10500).contains(&v4.port()));
                            }
                            SocketAddr::V6(v6) => {
                                assert_eq!(v6.ip().segments()[0..2], [0x2001, 0x0db8]);
                                assert!((10000..10500).contains(&v6.port()));
                            }
                        }
                    }
                    valid_reads += 1;
                }
                assert!(valid_reads > 0);
            }));
        }

        let p_w = pair.clone();
        let writer = std::thread::spawn(move || {
            for i in 0u64..4000 {
                let port = 10000 + (i % 500) as u16;
                let a = if i % 2 == 0 {
                    SocketAddr::V4(SocketAddrV4::new(Ipv4Addr::new(192, 0, 2, (i % 200 + 1) as u8), port))
                } else {
                    SocketAddr::V6(SocketAddrV6::new(
                        Ipv6Addr::new(0x2001, 0x0db8, 0, 0, 0, 0, 1, (i % 200 + 1) as u16),
                        port,
                        0,
                        0,
                    ))
                };
                // Refresh fixed peer's timestamp so roaming always replaces slot 0.
                p_w.resolve_peer(b_fixed, 10 + i * 2, true);
                p_w.resolve_peer(a, 10 + i * 2 + 1, true);
            }
        });

        writer.join().unwrap();
        stop.store(true, Ordering::Relaxed);
        for r in readers {
            r.join().unwrap();
        }
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn udp_batch_socket_drains_and_flushes_over_batch_size() {
        let srv_sock = Arc::new(UdpSocket::bind("127.0.0.1:0").await.unwrap());
        let srv_addr = srv_sock.local_addr().unwrap();
        let cli_sock = UdpSocket::bind("127.0.0.1:0").await.unwrap();

        let batch_srv = UdpBatchSocket::new(srv_sock);
        const TOTAL: usize = 100; // > BATCH_SIZE (64) to exercise multi-batch drain + epoll reset

        let sender = tokio::spawn(async move {
            for seq in 0..TOTAL as u32 {
                let mut pkt = [0u8; 32];
                pkt[..4].copy_from_slice(&seq.to_be_bytes());
                cli_sock.send_to(&pkt, srv_addr).await.unwrap();
                if seq % 32 == 31 {
                    tokio::task::yield_now().await;
                }
            }
            let mut got = vec![false; TOTAL];
            let mut received = 0usize;
            let mut rbuf = [0u8; 128];
            let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(3);
            while received < TOTAL && tokio::time::Instant::now() < deadline {
                if let Ok(Ok((n, _))) =
                    tokio::time::timeout(std::time::Duration::from_millis(500), cli_sock.recv_from(&mut rbuf))
                        .await
                {
                    if n >= 4 {
                        let seq = u32::from_be_bytes(rbuf[..4].try_into().unwrap()) as usize;
                        if seq < TOTAL && !got[seq] {
                            got[seq] = true;
                            received += 1;
                        }
                    }
                }
            }
            assert_eq!(received, TOTAL, "all echoed batch packets must arrive");
        });

        let mut recv_buf = RecvBatch::new();
        let mut send_buf = SendBatch::new();
        let mut echoed = 0usize;
        let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(3);
        while echoed < TOTAL && tokio::time::Instant::now() < deadline {
            let n = tokio::time::timeout(
                std::time::Duration::from_millis(500),
                batch_srv.recv_batch(&mut recv_buf),
            )
            .await
            .unwrap()
            .unwrap();
            assert!(n >= 1 && n <= BATCH_SIZE);
            send_buf.clear();
            for i in 0..n {
                send_buf.push(recv_buf.packet_addr(i), i, recv_buf.packet_len(i));
            }
            let sent = batch_srv.send_batch(&recv_buf, &mut send_buf).await.unwrap();
            echoed += sent;
        }
        assert_eq!(echoed, TOTAL);
        sender.await.unwrap();
    }
}
