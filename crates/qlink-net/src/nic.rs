//! Anti-IP-drift physical NIC discovery & candidate classification.
//!
//! Explicitly filters out VPN/proxy/overlay/container virtual adapters (Clash/Wintun,
//! ZeroTier, Tailscale, WireGuard, Docker, WSL/Hyper-V, VMware, VirtualBox, Loopback)
//! so LAN direct stays on physical adapters and never detours or jumps IPs!

use qlink_proto::signaling::{Candidate, CandidateKind};
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};

/// Denylist substrings for virtual/overlay/proxy/container adapters across Windows, Linux, Android, iOS.
const DENIED_INTERFACE_SUBSTRINGS: &[&str] = &[
    "wintun",
    "clash",
    "mihomo",
    "sing-box",
    "singbox",
    "clash-meta",
    "clash.meta",
    "meta-tun",
    "v2ray",
    "zerotier",
    "tailscale",
    "wireguard",
    "vethernet",
    "hyper-v",
    "wsl",
    "vmware",
    "vmnet",
    "vbox",
    "virtualbox",
    "docker",
    "virbr",
    "loopback",
    "teredo",
    "isatap",
    "tap-windows",
    "openvpn",
    "npcap",
    "radmin",
    "hamachi",
    "easytier",
];

const DENIED_INTERFACE_PREFIXES: &[&str] = &[
    "zt", "docker", "br-", "veth", "virbr", "lo", "tun", "tap", "utun", "wg", "tailscale",
];

fn is_easytier_numbered_nic(lower: &str) -> bool {
    lower.starts_with("et_")
        || lower.starts_with("et-")
        || (lower.starts_with("et")
            && lower.len() >= 3
            && lower.as_bytes()[2].is_ascii_digit())
}

/// Returns `true` only for real physical network interfaces.
pub fn is_physical_interface(name: &str) -> bool {
    let lower = name.trim().to_ascii_lowercase();
    if lower.is_empty() {
        return false;
    }
    if is_easytier_numbered_nic(&lower) {
        return false;
    }
    if DENIED_INTERFACE_PREFIXES
        .iter()
        .any(|p| lower.starts_with(p))
    {
        return false;
    }
    if DENIED_INTERFACE_SUBSTRINGS
        .iter()
        .any(|sub| lower.contains(sub))
    {
        return false;
    }
    true
}

pub fn is_private_v4(ip: Ipv4Addr) -> bool {
    ip.is_private()
}

pub fn is_filtered_virtual_v4(ip: Ipv4Addr) -> bool {
    let [a, b, ..] = ip.octets();
    // RFC 2544 Clash/Mihomo TUN Fake-IP (198.18.0.0/15), APIPA (169.254.0.0/16),
    // or Tailscale/overlay CGNAT (100.64.0.0/10)
    (a == 198 && (b == 18 || b == 19))
        || (a == 169 && b == 254)
        || (a == 100 && (64..=127).contains(&b))
}

/// Discovers physical private IPv4 default gateways (e.g. iPhone/Android personal hotspot
/// gateway `172.20.10.1`, `192.168.43.1`, `10.79.53.84`) while skipping VPN/TUN gateways
/// like Mihomo `198.18.0.2`. Allows a Windows PC on a phone hotspot to punch directly to the
/// phone's hotspot interface in <1ms even when a VPN/TUN hijacks default public IPv4 routes!
pub fn gather_physical_gateways() -> Vec<Ipv4Addr> {
    #[cfg(windows)]
    {
        #[repr(C)]
        #[derive(Clone, Copy)]
        struct MibIpForwardRow {
            dw_forward_dest: u32,
            dw_forward_mask: u32,
            dw_forward_policy: u32,
            dw_forward_next_hop: u32,
            dw_forward_if_index: u32,
            dw_forward_type: u32,
            dw_forward_proto: u32,
            dw_forward_age: u32,
            dw_forward_next_hop_as: u32,
            dw_forward_metric1: u32,
            dw_forward_metric2: u32,
            dw_forward_metric3: u32,
            dw_forward_metric4: u32,
            dw_forward_metric5: u32,
        }
        #[link(name = "iphlpapi")]
        extern "system" {
            fn GetIpForwardTable(p_ip_forward_table: *mut u8, pdw_size: *mut u32, b_order: i32) -> u32;
        }
        let mut out = Vec::new();
        let mut size: u32 = 0;
        unsafe {
            let _ = GetIpForwardTable(std::ptr::null_mut(), &mut size, 0);
            if size < 4 || size > 4 * 1024 * 1024 {
                return out;
            }
            let mut buf = vec![0u8; size as usize];
            if GetIpForwardTable(buf.as_mut_ptr(), &mut size, 0) != 0 {
                return out;
            }
            let count = u32::from_ne_bytes([buf[0], buf[1], buf[2], buf[3]]) as usize;
            let row_sz = std::mem::size_of::<MibIpForwardRow>();
            let max_rows = (buf.len().saturating_sub(4)) / row_sz;
            for i in 0..count.min(max_rows) {
                let row_ptr = buf.as_ptr().add(4 + i * row_sz) as *const MibIpForwardRow;
                let row = std::ptr::read_unaligned(row_ptr);
                // Default route: dest == 0.0.0.0 && mask == 0.0.0.0
                if row.dw_forward_dest == 0 && row.dw_forward_mask == 0 {
                    let gw = Ipv4Addr::from(row.dw_forward_next_hop.to_ne_bytes());
                    if gw.is_private() && !is_filtered_virtual_v4(gw) && !out.contains(&gw) {
                        out.push(gw);
                    }
                }
            }
        }
        out
    }
    #[cfg(target_os = "linux")]
    {
        let mut out = Vec::new();
        if let Ok(content) = std::fs::read_to_string("/proc/net/route") {
            for line in content.lines().skip(1) {
                let cols: Vec<&str> = line.split_whitespace().collect();
                if cols.len() >= 4 && cols[1] == "00000000" {
                    let iface = cols[0];
                    if !is_physical_interface(iface) {
                        continue;
                    }
                    if let Ok(gw_raw) = u32::from_str_radix(cols[2], 16) {
                        let gw = Ipv4Addr::from(gw_raw.to_ne_bytes());
                        if gw.is_private() && !is_filtered_virtual_v4(gw) && !out.contains(&gw) {
                            out.push(gw);
                        }
                    }
                }
            }
        }
        out
    }
    #[cfg(not(any(windows, target_os = "linux")))]
    {
        Vec::new()
    }
}

pub fn is_public_v6(ip: Ipv6Addr) -> bool {
    let seg0 = ip.segments()[0];
    !ip.is_loopback()
        && !ip.is_unspecified()
        && !ip.is_multicast()
        && (seg0 & 0xffc0) != 0xfe80 // exclude link-local fe80::/10
        && (seg0 & 0xfe00) != 0xfc00 // exclude ULA fc00::/7
        && !ip.to_ipv4_mapped().is_some()
}

pub fn is_ula_v6(ip: Ipv6Addr) -> bool {
    (ip.segments()[0] & 0xfe00) == 0xfc00
}

/// Priority assigned to opt-in overlay/mesh NICs (EasyTier / WireGuard / Tailscale / ZeroTier).
/// Deliberately lower than Physical LAN (1000), Public IPv6 (800), UPnP (700), and Native STUN P2P (600),
/// yet strictly higher than Relay (100) so native direct/P2P always wins when reachable.
pub const OVERLAY_CANDIDATE_PRIORITY: u32 = 550;

/// Opt-in policy for including overlay/mesh virtual NICs (e.g. EasyTier, WireGuard, Tailscale).
#[derive(Clone, Debug, PartialEq, Eq, Default)]
pub enum OverlayNicPolicy {
    /// Strict anti-IP-drift default: physical NICs only.
    #[default]
    Disabled,
    /// Allow all recognized mesh/VPN overlay adapters (still excludes Clash/Mihomo Fake-IP & Docker/WSL/VMware).
    AllMesh,
    /// Allow virtual adapters whose interface name OR IP string matches any case-insensitive token
    /// (e.g. `easytier`, `et0`, `10.126.`).
    MatchTokens(Vec<String>),
}

impl OverlayNicPolicy {
    pub fn parse(spec: &str) -> Self {
        let trimmed = spec.trim();
        if trimmed.is_empty()
            || trimmed.eq_ignore_ascii_case("0")
            || trimmed.eq_ignore_ascii_case("false")
            || trimmed.eq_ignore_ascii_case("off")
            || trimmed.eq_ignore_ascii_case("none")
        {
            return Self::Disabled;
        }
        if trimmed == "1"
            || trimmed == "*"
            || trimmed.eq_ignore_ascii_case("true")
            || trimmed.eq_ignore_ascii_case("all")
        {
            return Self::AllMesh;
        }
        let tokens: Vec<String> = trimmed
            .split(|c| c == ',' || c == ';')
            .map(|s| s.trim().to_ascii_lowercase())
            .filter(|s| !s.is_empty())
            .collect();
        if tokens.is_empty() {
            Self::Disabled
        } else {
            Self::MatchTokens(tokens)
        }
    }

    pub fn from_env() -> Self {
        std::env::var("QLINK_ALLOW_OVERLAY_NICS")
            .ok()
            .map(|v| Self::parse(&v))
            .unwrap_or_default()
    }

    pub fn is_enabled(&self) -> bool {
        !matches!(self, Self::Disabled)
    }

    pub fn matches(&self, iface_name: &str, ip: IpAddr) -> bool {
        match self {
            Self::Disabled => false,
            Self::AllMesh => is_overlay_mesh_interface(iface_name),
            Self::MatchTokens(tokens) => {
                if is_blocked_proxy_or_container_nic(iface_name) {
                    return false;
                }
                let lower_name = iface_name.trim().to_ascii_lowercase();
                let ip_str = ip.to_string().to_ascii_lowercase();
                tokens
                    .iter()
                    .any(|tok| lower_name.contains(tok) || ip_str.starts_with(tok))
            }
        }
    }
}

/// Virtual NICs that are NEVER valid peer-to-peer mesh overlays (local proxies, hypervisors, containers).
fn is_blocked_proxy_or_container_nic(name: &str) -> bool {
    let lower = name.trim().to_ascii_lowercase();
    const NEVER_OVERLAY_SUBSTRINGS: &[&str] = &[
        "clash",
        "meta",
        "mihomo",
        "sing-box",
        "singbox",
        "v2ray",
        "vethernet",
        "hyper-v",
        "wsl",
        "vmware",
        "vmnet",
        "vbox",
        "virtualbox",
        "docker",
        "virbr",
        "loopback",
        "teredo",
        "isatap",
        "npcap",
    ];
    const NEVER_OVERLAY_PREFIXES: &[&str] = &["docker", "br-", "veth", "virbr", "lo"];
    NEVER_OVERLAY_PREFIXES.iter().any(|p| lower.starts_with(p))
        || NEVER_OVERLAY_SUBSTRINGS.iter().any(|s| lower.contains(s))
}

/// Returns `true` for recognized overlay/mesh VPN adapters (EasyTier, WireGuard, Tailscale, ZeroTier, Wintun/TUN).
pub fn is_overlay_mesh_interface(name: &str) -> bool {
    if is_physical_interface(name) || is_blocked_proxy_or_container_nic(name) {
        return false;
    }
    let lower = name.trim().to_ascii_lowercase();
    const MESH_SUBSTRINGS: &[&str] = &[
        "easytier",
        "wintun",
        "wireguard",
        "tailscale",
        "zerotier",
        "openvpn",
        "radmin",
        "hamachi",
    ];
    const MESH_PREFIXES: &[&str] = &["wg", "zt", "tun", "utun", "tailscale"];
    is_easytier_numbered_nic(&lower)
        || MESH_PREFIXES.iter().any(|p| lower.starts_with(p))
        || MESH_SUBSTRINGS.iter().any(|s| lower.contains(s))
}

fn is_fake_or_apipa_v4(ip: Ipv4Addr) -> bool {
    let [a, b, ..] = ip.octets();
    (a == 198 && (b == 18 || b == 19)) || (a == 169 && b == 254)
}

/// Lists detected overlay/mesh virtual interfaces (useful for diagnostics & EasyTier comparison tests).
pub fn detect_overlay_interfaces() -> Vec<(String, IpAddr)> {
    let Ok(ifaces) = if_addrs::get_if_addrs() else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for iface in ifaces {
        if iface.is_loopback() || !is_overlay_mesh_interface(&iface.name) {
            continue;
        }
        let ip = iface.ip();
        match ip {
            IpAddr::V4(v4) if !v4.is_unspecified() && !is_fake_or_apipa_v4(v4) => {}
            IpAddr::V6(v6) if is_public_v6(v6) || is_ula_v6(v6) => {}
            _ => continue,
        }
        let item = (iface.name, ip);
        if !out.contains(&item) {
            out.push(item);
        }
    }
    out
}

/// Gathers opt-in overlay/mesh NIC candidates (e.g. EasyTier virtual IP) at priority 550
/// (below physical LAN/IPv6/UPnP/native STUN P2P, above Relay).
pub fn gather_overlay_candidates(local_port: u16, policy: &OverlayNicPolicy) -> Vec<Candidate> {
    if !policy.is_enabled() {
        return Vec::new();
    }
    let Ok(ifaces) = if_addrs::get_if_addrs() else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for iface in ifaces {
        if iface.is_loopback() || is_physical_interface(&iface.name) {
            continue;
        }
        let ip = iface.ip();
        if !policy.matches(&iface.name, ip) {
            continue;
        }
        let kind = match ip {
            IpAddr::V4(v4) if !v4.is_unspecified() && !is_fake_or_apipa_v4(v4) => {
                CandidateKind::SrflxV4
            }
            IpAddr::V6(v6) if is_public_v6(v6) || is_ula_v6(v6) => CandidateKind::PublicV6,
            _ => continue,
        };
        let addr = SocketAddr::new(ip, local_port).to_string();
        if !out.iter().any(|c: &Candidate| c.addr == addr) {
            out.push(Candidate {
                kind: kind as i32,
                addr,
                priority: OVERLAY_CANDIDATE_PRIORITY,
            });
        }
    }
    out
}

/// Returns `true` if `ip` sits inside a well-known phone / OS personal-hotspot subnet:
/// - iPhone Personal Hotspot: `172.20.10.0/28`
/// - Android classic Wi-Fi hotspot: `192.168.43.0/24`
/// - Windows Mobile Hotspot / ICS: `192.168.137.0/24`
/// - Android Wi-Fi Direct / Samsung variants: `192.168.49.0/24`, `192.168.44.0/24`
pub fn is_phone_hotspot_v4(ip: Ipv4Addr) -> bool {
    let [a, b, c, d] = ip.octets();
    (a == 172 && b == 20 && c == 10 && d < 16)
        || (a == 192 && b == 168 && matches!(c, 43 | 44 | 49 | 137))
}

/// Reads IPv4 default routes as `(next_hop, interface_index, metric)` (Windows `GetIpForwardTable`).
#[cfg(windows)]
fn read_default_routes() -> Vec<(Ipv4Addr, u32, u32)> {
    #[repr(C)]
    #[derive(Clone, Copy)]
    struct Row {
        dest: u32,
        mask: u32,
        policy: u32,
        next_hop: u32,
        if_index: u32,
        typ: u32,
        proto: u32,
        age: u32,
        next_hop_as: u32,
        metric1: u32,
        metric2: u32,
        metric3: u32,
        metric4: u32,
        metric5: u32,
    }
    #[link(name = "iphlpapi")]
    extern "system" {
        fn GetIpForwardTable(table: *mut u8, size: *mut u32, order: i32) -> u32;
    }
    let mut out = Vec::new();
    let mut size: u32 = 0;
    unsafe {
        let _ = GetIpForwardTable(std::ptr::null_mut(), &mut size, 0);
        if size < 4 || size > 4 * 1024 * 1024 {
            return out;
        }
        let mut buf = vec![0u8; size as usize];
        if GetIpForwardTable(buf.as_mut_ptr(), &mut size, 0) != 0 {
            return out;
        }
        let count = u32::from_ne_bytes([buf[0], buf[1], buf[2], buf[3]]) as usize;
        let row_sz = std::mem::size_of::<Row>();
        let max_rows = buf.len().saturating_sub(4) / row_sz;
        for i in 0..count.min(max_rows) {
            let row = std::ptr::read_unaligned(buf.as_ptr().add(4 + i * row_sz) as *const Row);
            let is_default_v4 = row.dest == 0 && row.mask == 0;
            // Also detect split-prefix TUN hijacks (`0.0.0.0/1` and `128.0.0.0/1` used by WireGuard/sing-box/Clash)
            let mask_octets = row.mask.to_ne_bytes();
            let dest_octets = row.dest.to_ne_bytes();
            let is_split_tun_v4 = mask_octets == [128, 0, 0, 0]
                && (dest_octets == [0, 0, 0, 0] || dest_octets == [128, 0, 0, 0]);
            if is_default_v4 || is_split_tun_v4 {
                out.push((Ipv4Addr::from(row.next_hop.to_ne_bytes()), row.if_index, row.metric1));
            }
        }
    }
    out
}

/// Pure decision: given IPv4 default routes `(next_hop, if_index, metric)`, returns the physical interface
/// index to pin UDP traffic to when a TUN/VPN (Clash/Mihomo `198.18/15`, exit-node `100.64/10`) hijacks the
/// default route AND exactly ONE physical NIC owns a private default gateway.
pub fn decide_tun_bypass_if_index(routes: &[(Ipv4Addr, u32, u32)]) -> Option<u32> {
    let mut hijacked = false;
    let mut physical: Vec<u32> = Vec::new();
    for &(gw, if_index, _metric) in routes {
        if is_filtered_virtual_v4(gw) {
            hijacked = true;
        } else if gw.is_private() && !physical.contains(&if_index) {
            physical.push(if_index);
        }
    }
    if hijacked && physical.len() == 1 {
        Some(physical[0])
    } else {
        None
    }
}

/// QLK-022: Explicit enterprise-safe opt-in policy for bypassing TUN/VPN interfaces.
///
/// By default TUN bypass is disabled so Qlink never silently bypasses corporate VPN policies.
/// Users who intentionally run Clash/Mihomo TUN and want zero-TUN direct P2P can opt in via
/// `QLINK_ALLOW_TUN_BYPASS=1` (or explicit settings toggle).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TunBypassPolicy {
    DisabledByDefault,
    ExplicitlyDisabled,
    ExplicitlyEnabled,
}

impl TunBypassPolicy {
    pub fn parse(raw: Option<&str>) -> Self {
        match raw.map(str::trim) {
            Some(v)
                if v == "1"
                    || v.eq_ignore_ascii_case("true")
                    || v.eq_ignore_ascii_case("yes")
                    || v.eq_ignore_ascii_case("on") =>
            {
                Self::ExplicitlyEnabled
            }
            Some(v)
                if v == "0"
                    || v.eq_ignore_ascii_case("false")
                    || v.eq_ignore_ascii_case("no")
                    || v.eq_ignore_ascii_case("off") =>
            {
                Self::ExplicitlyDisabled
            }
            _ => Self::DisabledByDefault,
        }
    }

    pub fn from_env() -> Self {
        let raw = std::env::var("QLINK_ALLOW_TUN_BYPASS").ok();
        Self::parse(raw.as_deref())
    }

    pub fn is_allowed(self) -> bool {
        self == Self::ExplicitlyEnabled
    }
}

/// Smart runtime TUN bypass selection: if a Clash/Mihomo Fake-IP (`198.18.0.0/15`) or split-TUN
/// hijacks the default route and >=1 physical private gateway exists, picks the single physical NIC
/// (or lowest-metric physical NIC on multi-NIC PCs like Wi-Fi + Ethernet/Hyper-V).
pub fn decide_tun_bypass_if_index_smart(routes: &[(Ipv4Addr, u32, u32)]) -> Option<u32> {
    if let Some(single) = decide_tun_bypass_if_index(routes) {
        return Some(single);
    }
    let mut fake_ip_hijacked = false;
    let mut best_phys: Option<(u32, u32)> = None; // (metric, if_index)
    for &(gw, if_index, metric) in routes {
        let [a, b, ..] = gw.octets();
        if a == 198 && (b == 18 || b == 19) {
            fake_ip_hijacked = true;
        } else if !is_filtered_virtual_v4(gw) && gw.is_private() {
            if best_phys.is_none_or(|(best_m, _)| metric < best_m) {
                best_phys = Some((metric, if_index));
            }
        }
    }
    if fake_ip_hijacked {
        best_phys.map(|(_, idx)| idx)
    } else {
        None
    }
}

/// Windows interface index of the physical NIC to pin P2P UDP sockets to when Clash/Mihomo TUN hijacks
/// the default route (so hole-punching & media bypass the user-space TUN: real NAT mapping, lower latency).
pub fn tun_bypass_if_index() -> Option<u32> {
    #[cfg(windows)]
    {
        decide_tun_bypass_if_index_smart(&read_default_routes())
    }
    #[cfg(not(windows))]
    {
        None
    }
}

/// `true` if the MAC has the IEEE "locally administered" bit set (`xx:xx` first octet `& 0x02`).
/// Phone hotspots (Android / HyperOS / MIUI) almost always advertise a randomized, locally-administered
/// BSSID/gateway MAC, whereas retail home routers ship globally-unique OUIs.
pub fn is_locally_administered_mac(mac: [u8; 6]) -> bool {
    mac[0] & 0x02 != 0
}

/// Resolves the on-link IPv4 gateway's MAC via ARP (Windows only; instant when ARP-cached).
#[cfg(windows)]
fn gateway_mac(gw: Ipv4Addr) -> Option<[u8; 6]> {
    #[link(name = "iphlpapi")]
    extern "system" {
        fn SendARP(dest_ip: u32, src_ip: u32, mac_addr: *mut u32, phys_len: *mut u32) -> u32;
    }
    let mut mac = [0u32; 2];
    let mut len: u32 = 6;
    let dest = u32::from_ne_bytes(gw.octets());
    let rc = unsafe { SendARP(dest, 0, mac.as_mut_ptr(), &mut len) };
    if rc != 0 || len < 6 {
        return None;
    }
    let b0 = mac[0].to_ne_bytes();
    let b1 = mac[1].to_ne_bytes();
    Some([b0[0], b0[1], b0[2], b0[3], b1[0], b1[1]])
}

#[cfg(not(windows))]
fn gateway_mac(_gw: Ipv4Addr) -> Option<[u8; 6]> {
    None
}

fn detect_phone_hotspot_uncached() -> Option<(String, Ipv4Addr)> {
    let ifaces = if_addrs::get_if_addrs().ok()?;
    // 1) Well-known fixed hotspot subnets
    for iface in &ifaces {
        if iface.is_loopback() || !is_physical_interface(&iface.name) {
            continue;
        }
        if let IpAddr::V4(v4) = iface.ip() {
            if is_phone_hotspot_v4(v4) {
                return Some((iface.name.clone(), v4));
            }
        }
    }
    // 2) Randomized-subnet hotspots (e.g. Xiaomi HyperOS `10.x.x.x`): physical private NIC whose
    //    on-link gateway advertises a locally-administered MAC
    for gw in gather_physical_gateways() {
        let gw_oct = gw.octets();
        for iface in &ifaces {
            if iface.is_loopback() || !is_physical_interface(&iface.name) {
                continue;
            }
            if let IpAddr::V4(v4) = iface.ip() {
                if v4.is_private() && v4.octets()[..3] == gw_oct[..3] {
                    if gateway_mac(gw).is_some_and(is_locally_administered_mac) {
                        return Some((iface.name.clone(), v4));
                    }
                }
            }
        }
    }
    None
}

static HOTSPOT_CACHE: std::sync::Mutex<Option<(std::time::Instant, Option<(String, Ipv4Addr)>)>> =
    std::sync::Mutex::new(None);

/// Detects whether a PHYSICAL NIC of this machine is attached to a phone hotspot (fixed subnet OR
/// locally-administered gateway MAC). Cached for 20 s so the per-session race never blocks on ARP.
/// Returns `(interface_name, local_ip)`.
pub fn detect_phone_hotspot() -> Option<(String, Ipv4Addr)> {
    let mut guard = HOTSPOT_CACHE.lock().unwrap_or_else(|e| e.into_inner());
    if let Some((at, val)) = guard.as_ref() {
        if at.elapsed() < std::time::Duration::from_secs(20) {
            return val.clone();
        }
    }
    let fresh = detect_phone_hotspot_uncached();
    *guard = Some((std::time::Instant::now(), fresh.clone()));
    fresh
}

pub fn local_on_phone_hotspot() -> bool {
    detect_phone_hotspot().is_some()
}

/// Zero-packet OS route probe fallback for platforms where `getifaddrs()` / `NETLINK_ROUTE`
/// is restricted by SELinux (notably Android 11+ / API 30+). Connecting an unconnected UDP
/// socket sends ZERO packets on the wire and asks the kernel routing table for the real source
/// Wi-Fi LAN IPv4 / hotspot IPv4 / global IPv6 address.
pub fn probe_route_local_ips() -> Vec<IpAddr> {
    let mut out = Vec::new();
    let v4_targets = [
        "192.168.1.1:80",
        "192.168.0.1:80",
        "10.0.0.1:80",
        "172.16.0.1:80",
        "223.5.5.5:53",
    ];
    for target in v4_targets {
        if let Ok(sock) = std::net::UdpSocket::bind("0.0.0.0:0") {
            if sock.connect(target).is_ok() {
                if let Ok(SocketAddr::V4(local)) = sock.local_addr() {
                    let ip = *local.ip();
                    if !ip.is_loopback()
                        && !ip.is_unspecified()
                        && !ip.is_link_local()
                        && !is_filtered_virtual_v4(ip)
                        && !out.contains(&IpAddr::V4(ip))
                    {
                        out.push(IpAddr::V4(ip));
                    }
                }
            }
        }
    }
    let v6_targets = ["[2400:3200::1]:53", "[2606:4700:4700::1111]:53"];
    for target in v6_targets {
        if let Ok(sock) = std::net::UdpSocket::bind("[::]:0") {
            if sock.connect(target).is_ok() {
                if let Ok(SocketAddr::V6(local)) = sock.local_addr() {
                    let ip = *local.ip();
                    if is_public_v6(ip) && !out.contains(&IpAddr::V6(ip)) {
                        out.push(IpAddr::V6(ip));
                    }
                }
            }
        }
    }
    out
}

/// `true` if any PHYSICAL NIC owns a globally routable IPv6 address (most phone hotspots do NOT).
pub fn local_has_public_v6() -> bool {
    let from_ifaces = if_addrs::get_if_addrs()
        .map(|ifaces| {
            ifaces.into_iter().any(|i| {
                !i.is_loopback()
                    && is_physical_interface(&i.name)
                    && matches!(i.ip(), IpAddr::V6(v6) if is_public_v6(v6))
            })
        })
        .unwrap_or(false);
    if from_ifaces {
        return true;
    }
    probe_route_local_ips()
        .into_iter()
        .any(|ip| matches!(ip, IpAddr::V6(v6) if is_public_v6(v6)))
}

/// Gathers Tier 0 (LAN IPv4/IPv6) and Tier 1 (Public IPv6) candidates from physical NICs only.
/// Automatically falls back to zero-packet OS UDP route probing on Android 11+ where SELinux
/// blocks `getifaddrs()` / `NETLINK_ROUTE`, unlocking LAN Direct & IPv6 P2P on modern phones!
pub fn gather_physical_candidates(local_port: u16) -> Vec<Candidate> {
    let mut out = Vec::new();
    if let Ok(ifaces) = if_addrs::get_if_addrs() {
        for iface in ifaces {
            if iface.is_loopback() || !is_physical_interface(&iface.name) {
                continue;
            }
            let ip = iface.ip();
            let kind = match ip {
                IpAddr::V4(v4) if is_filtered_virtual_v4(v4) => continue,
                IpAddr::V4(v4) if is_private_v4(v4) => CandidateKind::LanV4,
                IpAddr::V4(v4) if !v4.is_link_local() && !v4.is_unspecified() => CandidateKind::SrflxV4,
                IpAddr::V6(v6) if is_public_v6(v6) => CandidateKind::PublicV6,
                IpAddr::V6(v6) if is_ula_v6(v6) => CandidateKind::LanV6,
                _ => continue,
            };
            let addr = SocketAddr::new(ip, local_port).to_string();
            if !out.iter().any(|c: &Candidate| c.addr == addr) {
                out.push(Candidate::new(kind, addr));
            }
        }
    }
    if out.is_empty() {
        for ip in probe_route_local_ips() {
            let kind = match ip {
                IpAddr::V4(v4) if is_private_v4(v4) => CandidateKind::LanV4,
                IpAddr::V4(_) => CandidateKind::SrflxV4,
                IpAddr::V6(v6) if is_public_v6(v6) => CandidateKind::PublicV6,
                IpAddr::V6(_) => CandidateKind::LanV6,
            };
            let addr = SocketAddr::new(ip, local_port).to_string();
            if !out.iter().any(|c: &Candidate| c.addr == addr) {
                out.push(Candidate::new(kind, addr));
            }
        }
    }
    out.sort_by(|a, b| b.priority.cmp(&a.priority));
    out
}

/// Phase 2.3: Physical IPv4 NIC with its directed subnet broadcast address for zero-Hub LAN discovery.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PhysicalLanNic {
    pub name: String,
    pub ip: Ipv4Addr,
    pub broadcast: Ipv4Addr,
}

/// Computes directed subnet broadcast `ip | !netmask` (falls back to `/24` if mask is 0 or host-only).
pub fn compute_subnet_broadcast(ip: Ipv4Addr, netmask: Ipv4Addr) -> Ipv4Addr {
    let mask_u32 = u32::from(netmask);
    let ip_u32 = u32::from(ip);
    if mask_u32 == 0 || mask_u32 == u32::MAX {
        Ipv4Addr::from((ip_u32 & 0xFFFF_FF00) | 0x0000_00FF)
    } else {
        Ipv4Addr::from(ip_u32 | !mask_u32)
    }
}

/// Enumerates all physical private IPv4 NICs and their directed subnet broadcast addresses,
/// strictly filtering out WSL2, Hyper-V, Docker, Clash/Mihomo TUN, and virtual adapters.
pub fn gather_physical_lan_broadcast_nics() -> Vec<PhysicalLanNic> {
    let Ok(ifaces) = if_addrs::get_if_addrs() else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for iface in ifaces {
        if iface.is_loopback() || !is_physical_interface(&iface.name) {
            continue;
        }
        if let if_addrs::IfAddr::V4(v4_if) = iface.addr {
            if is_filtered_virtual_v4(v4_if.ip) || !is_private_v4(v4_if.ip) {
                continue;
            }
            let broadcast = v4_if
                .broadcast
                .unwrap_or_else(|| compute_subnet_broadcast(v4_if.ip, v4_if.netmask));
            if !out.iter().any(|n: &PhysicalLanNic| n.ip == v4_if.ip) {
                out.push(PhysicalLanNic {
                    name: iface.name,
                    ip: v4_if.ip,
                    broadcast,
                });
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn filters_virtual_proxy_and_container_nics() {
        for bad in [
            "Wintun Userspace Tunnel",
            "Clash Meta",
            "clash-meta",
            "meta-tun",
            "vEthernet (WSL)",
            "vEthernet (Default Switch)",
            "ZeroTier One [abcdef]",
            "Tailscale",
            "VMware Network Adapter VMnet8",
            "docker0",
            "br-1234",
            "veth0a1b",
            "utun3",
            "lo",
        ] {
            assert!(!is_physical_interface(bad), "should reject {bad}");
        }
        for good in ["Ethernet", "Wi-Fi", "WLAN", "以太网", "eth0", "enp5s0", "wlan0", "en0", "MetaLAN Gigabit"] {
            assert!(is_physical_interface(good), "should allow {good}");
        }
    }

    #[test]
    fn decides_tun_bypass_only_when_hijacked_with_single_physical_nic() {
        let tun = (Ipv4Addr::new(198, 18, 0, 2), 45u32, 0u32);
        let wlan = (Ipv4Addr::new(10, 79, 53, 84), 2u32, 0u32);
        let eth = (Ipv4Addr::new(192, 168, 1, 1), 7u32, 25u32);
        assert_eq!(decide_tun_bypass_if_index(&[tun, wlan]), Some(2));
        assert_eq!(decide_tun_bypass_if_index(&[wlan]), None, "no TUN hijack -> no pinning");
        assert_eq!(decide_tun_bypass_if_index(&[tun]), None, "no physical NIC");
        assert_eq!(
            decide_tun_bypass_if_index(&[tun, wlan, eth]),
            None,
            "multi-NIC: pinning could break LAN direct on the other NIC"
        );
    }

    #[test]
    fn qlk022_tun_bypass_policy_requires_explicit_opt_in() {
        assert!(!TunBypassPolicy::parse(None).is_allowed());
        assert_eq!(TunBypassPolicy::parse(None), TunBypassPolicy::DisabledByDefault);
        assert!(!TunBypassPolicy::parse(Some("0")).is_allowed());
        assert!(!TunBypassPolicy::parse(Some("false")).is_allowed());
        assert!(TunBypassPolicy::parse(Some("1")).is_allowed());
        assert!(TunBypassPolicy::parse(Some("true")).is_allowed());
    }

    #[test]
    fn locally_administered_mac_detects_phone_hotspot_bssid() {
        assert!(is_locally_administered_mac([0x9e, 0x3c, 0x67, 0x4f, 0xeb, 0xaa]));
        assert!(is_locally_administered_mac([0x02, 0, 0, 0, 0, 1]));
        assert!(!is_locally_administered_mac([0xEC, 0x2E, 0x98, 0xEA, 0x03, 0x79]));
        assert!(!is_locally_administered_mac([0x00, 0x1A, 0x2B, 0x3C, 0x4D, 0x5E]));
    }

    #[test]
    fn detects_phone_hotspot_subnets() {
        for yes in ["172.20.10.1", "172.20.10.4", "172.20.10.15", "192.168.43.1", "192.168.43.200", "192.168.137.1", "192.168.49.1"] {
            assert!(is_phone_hotspot_v4(yes.parse().unwrap()), "{yes} should be hotspot");
        }
        for no in ["172.20.10.16", "172.20.11.1", "192.168.1.1", "10.0.0.2", "192.168.0.100", "8.8.8.8"] {
            assert!(!is_phone_hotspot_v4(no.parse().unwrap()), "{no} must not be hotspot");
        }
    }

    #[test]
    fn overlay_policy_allows_easytier_opt_in_while_blocking_clash_and_docker() {
        assert!(!is_physical_interface("easytier0"));
        assert!(!is_physical_interface("et0"));
        assert!(!is_physical_interface("et_a1b2c3d4"));
        assert!(!is_physical_interface("et-mesh"));
        assert!(is_overlay_mesh_interface("easytier0"));
        assert!(is_overlay_mesh_interface("et0"));
        assert!(is_overlay_mesh_interface("et_a1b2c3d4"));
        assert!(is_overlay_mesh_interface("Wintun Userspace Tunnel"));
        assert!(!is_overlay_mesh_interface("Clash Meta"));
        assert!(!is_overlay_mesh_interface("docker0"));
        assert!(!is_overlay_mesh_interface("Ethernet"));

        let disabled = OverlayNicPolicy::parse("");
        assert!(!disabled.is_enabled());
        assert!(!disabled.matches("easytier0", "10.126.126.1".parse().unwrap()));

        let all = OverlayNicPolicy::parse("1");
        assert!(all.matches("easytier0", "10.126.126.1".parse().unwrap()));
        assert!(!all.matches("Clash Meta", "198.18.0.1".parse().unwrap()));

        let custom = OverlayNicPolicy::parse("easytier,10.126.");
        assert!(custom.matches("Wintun", "10.126.126.5".parse().unwrap()));
        assert!(!custom.matches("Wintun", "10.0.0.5".parse().unwrap()));
        assert!(!custom.matches("Clash", "10.126.126.5".parse().unwrap()));
    }

    #[test]
    fn classifies_ipv6_correctly() {
        assert!(is_public_v6("240e:390:1234:5678::1".parse().unwrap()));
        assert!(!is_public_v6("fe80::1".parse().unwrap()));
        assert!(!is_public_v6("fd00::1".parse().unwrap()));
        assert!(!is_public_v6("::1".parse().unwrap()));
    }

    #[test]
    fn filters_fake_ip_and_discovers_real_gateways() {
        assert!(is_filtered_virtual_v4("198.18.0.1".parse().unwrap()));
        assert!(is_filtered_virtual_v4("198.19.255.254".parse().unwrap()));
        assert!(is_filtered_virtual_v4("169.254.12.34".parse().unwrap()));
        assert!(is_filtered_virtual_v4("100.79.80.75".parse().unwrap()));
        assert!(!is_filtered_virtual_v4("172.20.10.1".parse().unwrap()));
        assert!(!is_filtered_virtual_v4("10.79.53.84".parse().unwrap()));
        assert!(!is_filtered_virtual_v4("192.168.43.1".parse().unwrap()));
        let gws = gather_physical_gateways();
        for gw in &gws {
            assert!(!is_filtered_virtual_v4(*gw), "VPN gateway leaked: {gw}");
        }
        println!("[HOTSPOT GATEWAYS DISCOVERED] {:?}", gws);
    }

    #[test]
    fn probe_route_local_ips_filters_loopback_unspecified_and_virtual_ips() {
        let probed = probe_route_local_ips();
        for ip in &probed {
            assert!(!ip.is_loopback(), "loopback leaked: {ip}");
            assert!(!ip.is_unspecified(), "unspecified leaked: {ip}");
            match ip {
                IpAddr::V4(v4) => assert!(!is_filtered_virtual_v4(*v4), "virtual/fake IPv4 leaked: {v4}"),
                IpAddr::V6(v6) => assert!(is_public_v6(*v6), "non-public IPv6 leaked: {v6}"),
            }
        }
    }
}
