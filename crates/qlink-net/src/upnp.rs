//! Pure-Rust zero-dependency UPnP IGD (v1/v2) automatic UDP port mapping.
//!
//! Runs in parallel with STUN discovery during candidate gathering (typically <150ms on
//! UPnP-enabled home routers, capped at a tight timeout so non-UPnP networks pay 0ms overhead).
//! Produces `CandidateKind::UpnpV4` (Tier 2, priority 700) whenever the router holds a real
//! public IPv4 address and accepts our UDP `AddPortMapping` lease.
//!
//! Security hardening:
//! - SSDP `LOCATION`, `<URLBase>`, and `controlURL` MUST resolve to the EXACT same RFC1918
//!   private IPv4 as the SSDP responder (prevents rogue LAN SSDP -> SSRF to localhost/cloud metadata).
//! - XML extraction tolerates namespace prefixes (`<u:NewExternalIPAddress>`), attributes, and mixed case.
//! - Retries external port once (`local_port + 1`) on UPnP error `718` (`ConflictInMappingEntry`).

use crate::nic;
use std::net::{IpAddr, Ipv4Addr, SocketAddr, SocketAddrV4};
use std::sync::Mutex;
use std::time::{Duration, Instant};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpStream, UdpSocket};

/// Max UPnP mapping attempts allowed per sliding window (process-wide).
const UPNP_MAX_ATTEMPTS_PER_WINDOW: usize = 6;
const UPNP_RATE_WINDOW: Duration = Duration::from_secs(60);

static UPNP_ATTEMPTS: Mutex<Vec<Instant>> = Mutex::new(Vec::new());

/// Sliding-window limiter; returns `true` and records the attempt if allowed.
pub fn upnp_rate_limit_allows(now: Instant) -> bool {
    let mut guard = UPNP_ATTEMPTS.lock().unwrap_or_else(|e| e.into_inner());
    guard.retain(|t| now.saturating_duration_since(*t) < UPNP_RATE_WINDOW);
    if guard.len() >= UPNP_MAX_ATTEMPTS_PER_WINDOW {
        return false;
    }
    guard.push(now);
    true
}

const SSDP_MULTICAST: SocketAddrV4 = SocketAddrV4::new(Ipv4Addr::new(239, 255, 255, 250), 1900);
const MAX_HTTP_RESPONSE_BYTES: usize = 64 * 1024;

const IGD_SEARCH_TARGETS: &[&str] = &[
    "urn:schemas-upnp-org:device:InternetGatewayDevice:1",
    "urn:schemas-upnp-org:device:InternetGatewayDevice:2",
    "urn:schemas-upnp-org:service:WANIPConnection:1",
    "urn:schemas-upnp-org:service:WANPPPConnection:1",
];

const WAN_SERVICE_TYPES: &[&str] = &[
    "urn:schemas-upnp-org:service:WANIPConnection:2",
    "urn:schemas-upnp-org:service:WANIPConnection:1",
    "urn:schemas-upnp-org:service:WANPPPConnection:1",
];

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct UpnpMapping {
    pub external_addr: SocketAddr,
    pub gateway_host: String,
    pub service_type: String,
}

/// Returns `true` only if `ip` is a routable public IPv4 address (excludes RFC1918, CGNAT, Fake-IP, APIPA, loopback).
pub fn is_routable_public_v4(ip: Ipv4Addr) -> bool {
    !ip.is_private()
        && !ip.is_loopback()
        && !ip.is_link_local()
        && !ip.is_broadcast()
        && !ip.is_documentation()
        && !ip.is_unspecified()
        && !ip.is_multicast()
        && !nic::is_filtered_virtual_v4(ip)
}

/// Validates that a UPnP URL targets the EXACT same RFC1918 private IPv4 as the SSDP responder.
/// Prevents rogue LAN SSDP responders from redirecting HTTP/SOAP requests to `127.0.0.1`,
/// cloud metadata `169.254.169.254`, Clash Fake-IP `198.18.x.x`, or arbitrary external hosts.
pub fn validate_same_lan_gateway_host(url_host: &str, responder_ip: Ipv4Addr) -> bool {
    if !responder_ip.is_private() || nic::is_filtered_virtual_v4(responder_ip) {
        return false;
    }
    url_host
        .parse::<Ipv4Addr>()
        .is_ok_and(|parsed| parsed == responder_ip)
}

/// QLK-022: Strictly validates that both the SSDP responder AND the UPnP URL host match a known
/// physical default gateway IPv4 from `nic::gather_physical_gateways()`.
/// Prevents arbitrary rogue LAN hosts (same RFC1918 subnet, non-gateway) from spoofing SSDP/IGD.
pub fn validate_physical_gateway_host(
    url_host: &str,
    responder_ip: Ipv4Addr,
    physical_gateways: &[Ipv4Addr],
) -> bool {
    if physical_gateways.is_empty() || !physical_gateways.contains(&responder_ip) {
        return false;
    }
    validate_same_lan_gateway_host(url_host, responder_ip)
}

/// Discovers a local UPnP Internet Gateway Device and requests a UDP port mapping for `local_port`.
///
/// Safe to call unconditionally: strictly bounded by `timeout`, never panics, and returns `None`
/// cleanly on networks without UPnP or behind carrier CGNAT (non-public router WAN IP).
pub async fn discover_and_map_udp(
    local_port: u16,
    lease_secs: u32,
    timeout: Duration,
) -> Option<UpnpMapping> {
    if local_port == 0 || timeout.is_zero() {
        return None;
    }
    // Process-wide rate limit: untrusted ConnectRequests must not exhaust the router's UPnP table.
    if !upnp_rate_limit_allows(Instant::now()) {
        tracing::debug!("UPnP mapping skipped: process-wide rate limit reached");
        return None;
    }
    tokio::time::timeout(timeout, discover_and_map_inner(local_port, lease_secs))
        .await
        .ok()
        .flatten()
}

async fn discover_and_map_inner(local_port: u16, lease_secs: u32) -> Option<UpnpMapping> {
    let gateways = nic::gather_physical_gateways();
    if gateways.is_empty() {
        tracing::debug!("UPnP discovery skipped: no physical default gateway discovered");
        return None;
    }
    let locations = ssdp_discover(&gateways, Duration::from_millis(320)).await;
    if locations.is_empty() {
        return None;
    }

    for (responder_ip, loc) in locations {
        let Some((host, port, path)) = parse_http_url(&loc) else {
            continue;
        };
        if !validate_physical_gateway_host(&host, responder_ip, &gateways) {
            tracing::debug!(
                location = %loc,
                responder = %responder_ip,
                "Rejected UPnP LOCATION outside verified physical default gateways"
            );
            continue;
        }
        let Ok(xml) = http_get(&host, port, &path, Duration::from_millis(320)).await else {
            continue;
        };
        let Some((service_type, control_url)) = extract_igd_control_url(&xml) else {
            continue;
        };

        // Honor optional <URLBase> only if it stays pinned to the exact same verified physical gateway IP
        let base_for_resolve = extract_xml_tag(&xml, "URLBase")
            .filter(|ub| {
                parse_http_url(ub)
                    .is_some_and(|(h, _, _)| validate_physical_gateway_host(&h, responder_ip, &gateways))
            })
            .unwrap_or_else(|| loc.clone());

        let full_control = resolve_url(&base_for_resolve, &control_url);
        let Some((ctrl_host, ctrl_port, ctrl_path)) = parse_http_url(&full_control) else {
            continue;
        };
        if !validate_physical_gateway_host(&ctrl_host, responder_ip, &gateways) {
            continue;
        }
        let Some(local_ip) = local_v4_facing(&ctrl_host, ctrl_port) else {
            continue;
        };

        // 1) Query router's external IP first: skip AddPortMapping if router is behind CGNAT/private WAN
        let ext_ip = match soap_get_external_ip(
            &ctrl_host,
            ctrl_port,
            &ctrl_path,
            &service_type,
            Duration::from_millis(280),
        )
        .await
        {
            Some(ip) if is_routable_public_v4(ip) => ip,
            _ => continue,
        };

        // 2) Request UDP port mapping on the exact QUIC/mux port (retry +1 once on UPnP 718 conflict)
        let mut try_ext_port = local_port;
        for attempt in 0..2 {
            match soap_add_port_mapping(
                &ctrl_host,
                ctrl_port,
                &ctrl_path,
                &service_type,
                local_ip,
                local_port,
                try_ext_port,
                lease_secs,
                Duration::from_millis(280),
            )
            .await
            {
                AddMappingOutcome::Ok => {
                    let external_addr = SocketAddr::new(IpAddr::V4(ext_ip), try_ext_port);
                    tracing::info!(
                        external = %external_addr,
                        gateway = %ctrl_host,
                        service = %service_type,
                        "UPnP IGD UDP port mapping active"
                    );
                    return Some(UpnpMapping {
                        external_addr,
                        gateway_host: ctrl_host,
                        service_type,
                    });
                }
                AddMappingOutcome::PortConflict if attempt == 0 => {
                    try_ext_port = if local_port >= 65534 {
                        local_port - 1
                    } else {
                        local_port + 1
                    };
                }
                _ => break,
            }
        }
    }
    None
}

async fn ssdp_discover(gateways: &[Ipv4Addr], timeout: Duration) -> Vec<(Ipv4Addr, String)> {
    if gateways.is_empty() {
        return Vec::new();
    }
    let Ok(sock) = UdpSocket::bind("0.0.0.0:0").await else {
        return Vec::new();
    };

    for st in IGD_SEARCH_TARGETS {
        let req = format!(
            "M-SEARCH * HTTP/1.1\r\n\
             HOST: 239.255.255.250:1900\r\n\
             MAN: \"ssdp:discover\"\r\n\
             MX: 1\r\n\
             ST: {st}\r\n\r\n"
        );
        let _ = sock
            .send_to(req.as_bytes(), SocketAddr::V4(SSDP_MULTICAST))
            .await;
        // Also unicast directly to physical default gateways in case Wi-Fi/firewall filters multicast
        for gw in gateways {
            let _ = sock
                .send_to(req.as_bytes(), SocketAddr::new(IpAddr::V4(*gw), 1900))
                .await;
        }
    }

    let mut locations = Vec::new();
    let deadline = tokio::time::Instant::now() + timeout;
    let mut buf = [0u8; 2048];
    loop {
        let remain = deadline.saturating_duration_since(tokio::time::Instant::now());
        if remain.is_zero() {
            break;
        }
        match tokio::time::timeout(remain, sock.recv_from(&mut buf)).await {
            Ok(Ok((n, from))) => {
                let IpAddr::V4(resp_v4) = from.ip() else {
                    continue;
                };
                if !gateways.contains(&resp_v4)
                    || !resp_v4.is_private()
                    || nic::is_filtered_virtual_v4(resp_v4)
                {
                    continue;
                }
                if let Ok(text) = std::str::from_utf8(&buf[..n]) {
                    if let Some(loc) = parse_ssdp_location(text) {
                        if !parse_http_url(&loc).is_some_and(|(host, _, _)| {
                            validate_physical_gateway_host(&host, resp_v4, gateways)
                        }) {
                            continue;
                        }
                        let entry = (resp_v4, loc);
                        if !locations.contains(&entry) {
                            locations.push(entry);
                            if locations.len() >= 4 {
                                break;
                            }
                        }
                    }
                }
            }
            _ => break,
        }
    }
    locations
}

fn local_v4_facing(host: &str, port: u16) -> Option<Ipv4Addr> {
    let target: SocketAddr = format!("{host}:{port}").parse().ok()?;
    let std_sock = std::net::UdpSocket::bind("0.0.0.0:0").ok()?;
    std_sock.connect(target).ok()?;
    match std_sock.local_addr().ok()?.ip() {
        IpAddr::V4(v4) if !v4.is_unspecified() && !v4.is_loopback() => Some(v4),
        _ => None,
    }
}

async fn http_get(host: &str, port: u16, path: &str, timeout: Duration) -> std::io::Result<String> {
    let req = format!(
        "GET {path} HTTP/1.1\r\n\
         Host: {host}:{port}\r\n\
         Connection: close\r\n\r\n"
    );
    http_exchange(host, port, req.as_bytes(), timeout).await
}

async fn http_exchange(
    host: &str,
    port: u16,
    req: &[u8],
    timeout: Duration,
) -> std::io::Result<String> {
    let addr = format!("{host}:{port}");
    let mut stream = tokio::time::timeout(timeout, TcpStream::connect(&addr))
        .await
        .map_err(|_| std::io::Error::new(std::io::ErrorKind::TimedOut, "upnp connect timeout"))??;
    tokio::time::timeout(timeout, stream.write_all(req))
        .await
        .map_err(|_| std::io::Error::new(std::io::ErrorKind::TimedOut, "upnp write timeout"))??;
    let mut buf = Vec::with_capacity(4096);
    let mut tmp = [0u8; 2048];
    let deadline = tokio::time::Instant::now() + timeout;
    loop {
        let remain = deadline.saturating_duration_since(tokio::time::Instant::now());
        if remain.is_zero() {
            break;
        }
        match tokio::time::timeout(remain, stream.read(&mut tmp)).await {
            Ok(Ok(0)) => break,
            Ok(Ok(n)) => {
                let take = n.min(MAX_HTTP_RESPONSE_BYTES.saturating_sub(buf.len()));
                buf.extend_from_slice(&tmp[..take]);
                if buf.len() >= MAX_HTTP_RESPONSE_BYTES {
                    break;
                }
            }
            _ => break,
        }
    }
    Ok(String::from_utf8_lossy(&buf).into_owned())
}

async fn soap_get_external_ip(
    host: &str,
    port: u16,
    path: &str,
    service_type: &str,
    timeout: Duration,
) -> Option<Ipv4Addr> {
    let body = format!(
        "<?xml version=\"1.0\"?>\
         <s:Envelope xmlns:s=\"http://schemas.xmlsoap.org/soap/envelope/\" \
         s:encodingStyle=\"http://schemas.xmlsoap.org/soap/encoding/\">\
         <s:Body><u:GetExternalIPAddress xmlns:u=\"{service_type}\"/></s:Body>\
         </s:Envelope>"
    );
    let req = format!(
        "POST {path} HTTP/1.1\r\n\
         Host: {host}:{port}\r\n\
         Content-Type: text/xml; charset=\"utf-8\"\r\n\
         SOAPACTION: \"{service_type}#GetExternalIPAddress\"\r\n\
         Content-Length: {}\r\n\
         Connection: close\r\n\r\n\
         {body}",
        body.len()
    );
    let resp = http_exchange(host, port, req.as_bytes(), timeout)
        .await
        .ok()?;
    parse_external_ip_xml(&resp)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum AddMappingOutcome {
    Ok,
    PortConflict,
    Failed,
}

#[allow(clippy::too_many_arguments)]
async fn soap_add_port_mapping(
    host: &str,
    port: u16,
    path: &str,
    service_type: &str,
    internal_ip: Ipv4Addr,
    internal_port: u16,
    external_port: u16,
    lease_secs: u32,
    timeout: Duration,
) -> AddMappingOutcome {
    let body = format!(
        "<?xml version=\"1.0\"?>\
         <s:Envelope xmlns:s=\"http://schemas.xmlsoap.org/soap/envelope/\" \
         s:encodingStyle=\"http://schemas.xmlsoap.org/soap/encoding/\">\
         <s:Body><u:AddPortMapping xmlns:u=\"{service_type}\">\
         <NewRemoteHost></NewRemoteHost>\
         <NewExternalPort>{external_port}</NewExternalPort>\
         <NewProtocol>UDP</NewProtocol>\
         <NewInternalPort>{internal_port}</NewInternalPort>\
         <NewInternalClient>{internal_ip}</NewInternalClient>\
         <NewEnabled>1</NewEnabled>\
         <NewPortMappingDescription>Qlink P2P</NewPortMappingDescription>\
         <NewLeaseDuration>{lease_secs}</NewLeaseDuration>\
         </u:AddPortMapping></s:Body>\
         </s:Envelope>"
    );
    let req = format!(
        "POST {path} HTTP/1.1\r\n\
         Host: {host}:{port}\r\n\
         Content-Type: text/xml; charset=\"utf-8\"\r\n\
         SOAPACTION: \"{service_type}#AddPortMapping\"\r\n\
         Content-Length: {}\r\n\
         Connection: close\r\n\r\n\
         {body}",
        body.len()
    );
    let Ok(resp) = http_exchange(host, port, req.as_bytes(), timeout).await else {
        return AddMappingOutcome::Failed;
    };
    let status_code = resp
        .lines()
        .next()
        .and_then(|l| l.split_whitespace().nth(1))
        .unwrap_or("");
    if status_code == "200" {
        return AddMappingOutcome::Ok;
    }
    if extract_xml_tag(&resp, "errorCode").as_deref() == Some("718") {
        return AddMappingOutcome::PortConflict;
    }
    AddMappingOutcome::Failed
}

/// Extracts the `LOCATION` header URL from an SSDP HTTP response.
pub fn parse_ssdp_location(response: &str) -> Option<String> {
    for line in response.lines() {
        let trimmed = line.trim();
        if let Some((key, val)) = trimmed.split_once(':') {
            if key.trim().eq_ignore_ascii_case("location") {
                let url = val.trim();
                if url.starts_with("http://") {
                    return Some(url.to_string());
                }
            }
        }
    }
    None
}

/// Parses `http://host[:port][/path]` into `(host, port, path)`.
pub fn parse_http_url(url: &str) -> Option<(String, u16, String)> {
    let rest = url.strip_prefix("http://")?;
    let (authority, path) = match rest.find('/') {
        Some(idx) => (&rest[..idx], &rest[idx..]),
        None => (rest, "/"),
    };
    if authority.is_empty() {
        return None;
    }
    let (host, port) = match authority.rsplit_once(':') {
        Some((h, p)) => (h, p.parse::<u16>().ok()?),
        None => (authority, 80),
    };
    Some((host.to_string(), port, path.to_string()))
}

/// Resolves a relative UPnP `controlURL` against the device description `base_url`.
pub fn resolve_url(base_url: &str, control_url: &str) -> String {
    let trimmed = control_url.trim();
    if trimmed.starts_with("http://") {
        return trimmed.to_string();
    }
    let Some((host, port, base_path)) = parse_http_url(base_url) else {
        return trimmed.to_string();
    };
    if trimmed.starts_with('/') {
        format!("http://{host}:{port}{trimmed}")
    } else {
        let dir = match base_path.rfind('/') {
            Some(idx) => &base_path[..=idx],
            None => "/",
        };
        format!("http://{host}:{port}{dir}{trimmed}")
    }
}

/// Extracts `(service_type, controlURL)` for the highest-priority WANIPConnection/WANPPPConnection service.
pub fn extract_igd_control_url(xml: &str) -> Option<(String, String)> {
    let lower = xml.to_ascii_lowercase();
    for &svc in WAN_SERVICE_TYPES {
        let svc_lower = svc.to_ascii_lowercase();
        let mut search_from = 0usize;
        while let Some(pos) = lower[search_from..].find(&svc_lower) {
            let abs = search_from + pos;
            let block_end = lower[abs..]
                .find("</service>")
                .map(|off| abs + off)
                .unwrap_or_else(|| (abs + 1536).min(xml.len()));
            let block = &xml[abs..block_end];
            if let Some(ctrl) = extract_xml_tag(block, "controlURL") {
                return Some((svc.to_string(), ctrl));
            }
            search_from = abs + svc_lower.len();
        }
    }
    None
}

/// Extracts `<NewExternalIPAddress>x.x.x.x</NewExternalIPAddress>` from a SOAP response.
pub fn parse_external_ip_xml(xml: &str) -> Option<Ipv4Addr> {
    let val = extract_xml_tag(xml, "NewExternalIPAddress")?;
    val.trim().parse::<Ipv4Addr>().ok()
}

/// Case-insensitive, namespace-prefix- and attribute-tolerant XML leaf tag extractor.
/// Handles `<tag>v</tag>`, `<ns:tag attr="1">v</ns:tag>`, and `<TAG >v</TAG>`.
pub fn extract_xml_tag(xml: &str, tag: &str) -> Option<String> {
    let bytes = xml.as_bytes();
    let mut i = 0usize;
    while i < bytes.len() {
        let Some(lt_off) = xml[i..].find('<') else {
            break;
        };
        let open_start = i + lt_off;
        let Some(gt_off) = xml[open_start..].find('>') else {
            break;
        };
        let open_end = open_start + gt_off;
        let inside = xml[open_start + 1..open_end].trim();
        // Skip closing tags, comments, processing instructions, and self-closing tags
        if !inside.starts_with('/')
            && !inside.starts_with('!')
            && !inside.starts_with('?')
            && !inside.ends_with('/')
        {
            let raw_name = inside.split_whitespace().next().unwrap_or("");
            let local_name = raw_name
                .rsplit_once(':')
                .map(|(_, n)| n)
                .unwrap_or(raw_name);
            if local_name.eq_ignore_ascii_case(tag) {
                let content_start = open_end + 1;
                // Find matching closing tag `</[ns:]tag>`
                let mut j = content_start;
                while let Some(c_off) = xml[j..].find("</") {
                    let close_start = j + c_off;
                    let Some(c_gt) = xml[close_start..].find('>') else {
                        break;
                    };
                    let close_name = xml[close_start + 2..close_start + c_gt].trim();
                    let close_local = close_name
                        .rsplit_once(':')
                        .map(|(_, n)| n)
                        .unwrap_or(close_name);
                    if close_local.eq_ignore_ascii_case(tag) {
                        return Some(xml[content_start..close_start].trim().to_string());
                    }
                    j = close_start + c_gt + 1;
                }
            }
        }
        i = open_end + 1;
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn upnp_rate_limiter_caps_attempts_per_window() {
        // Uses a far-future synthetic clock so it never collides with real calls in other tests.
        let base = Instant::now() + Duration::from_secs(10_000);
        let mut allowed = 0;
        for i in 0..20 {
            if upnp_rate_limit_allows(base + Duration::from_millis(i)) {
                allowed += 1;
            }
        }
        assert_eq!(allowed, UPNP_MAX_ATTEMPTS_PER_WINDOW);
        // Window expiry releases capacity
        assert!(upnp_rate_limit_allows(
            base + UPNP_RATE_WINDOW + Duration::from_secs(1)
        ));
    }

    #[test]
    fn parses_ssdp_location_case_insensitively() {
        let resp = "HTTP/1.1 200 OK\r\n\
                    CACHE-CONTROL: max-age=1800\r\n\
                    Location: http://192.168.1.1:5000/rootDesc.xml\r\n\
                    ST: urn:schemas-upnp-org:device:InternetGatewayDevice:1\r\n\r\n";
        assert_eq!(
            parse_ssdp_location(resp).as_deref(),
            Some("http://192.168.1.1:5000/rootDesc.xml")
        );
    }

    #[test]
    fn rejects_ssdp_ssrf_to_localhost_metadata_or_other_hosts() {
        let gw = Ipv4Addr::new(192, 168, 1, 1);
        assert!(validate_same_lan_gateway_host("192.168.1.1", gw));
        assert!(!validate_same_lan_gateway_host("127.0.0.1", gw));
        assert!(!validate_same_lan_gateway_host("169.254.169.254", gw));
        assert!(!validate_same_lan_gateway_host("192.168.1.2", gw));
        assert!(!validate_same_lan_gateway_host("evil.example.com", gw));
        assert!(!validate_same_lan_gateway_host(
            "169.254.169.254",
            Ipv4Addr::new(169, 254, 169, 254)
        ));
    }

    #[test]
    fn qlk022_rejects_non_gateway_rogue_lan_ssdp_responders() {
        let gws = [Ipv4Addr::new(192, 168, 1, 1)];
        assert!(validate_physical_gateway_host("192.168.1.1", Ipv4Addr::new(192, 168, 1, 1), &gws));
        // Rogue LAN peer on the same /24 subnet claiming to be an IGD MUST be rejected
        assert!(!validate_physical_gateway_host("192.168.1.200", Ipv4Addr::new(192, 168, 1, 200), &gws));
        // Empty gateway list must fail closed
        assert!(!validate_physical_gateway_host("192.168.1.1", Ipv4Addr::new(192, 168, 1, 1), &[]));
        // Host mismatch still rejected
        assert!(!validate_physical_gateway_host("127.0.0.1", Ipv4Addr::new(192, 168, 1, 1), &gws));
    }

    #[test]
    fn extracts_wan_ip_control_url_with_namespaces_and_attributes() {
        let xml = r#"
        <root><device><serviceList>
          <service>
            <serviceType>urn:schemas-upnp-org:service:WANIPConnection:1</serviceType>
            <m:ControlURL xmlns:m="urn:test">/ctl/IPConn</m:ControlURL>
          </service>
        </serviceList></device></root>
        "#;
        let (svc, ctrl) = extract_igd_control_url(xml).expect("should find WANIPConnection");
        assert_eq!(svc, "urn:schemas-upnp-org:service:WANIPConnection:1");
        assert_eq!(ctrl, "/ctl/IPConn");
        assert_eq!(
            resolve_url("http://192.168.1.1:5000/rootDesc.xml", &ctrl),
            "http://192.168.1.1:5000/ctl/IPConn"
        );
        assert_eq!(
            resolve_url("http://192.168.1.1:5000/igd/desc.xml", "ctl/IPConn"),
            "http://192.168.1.1:5000/igd/ctl/IPConn"
        );
    }

    #[test]
    fn parses_namespaced_external_ip_and_rejects_cgnat_or_private() {
        let soap = "HTTP/1.0 200 OK\r\n\r\n\
            <s:Envelope><s:Body><u:GetExternalIPAddressResponse>\
            <u:NewExternalIPAddress xmlns:dt=\"urn:schemas-microsoft-com:datatypes\"> 114.242.12.34 </u:NewExternalIPAddress>\
            </u:GetExternalIPAddressResponse></s:Body></s:Envelope>";
        let ip = parse_external_ip_xml(soap).expect("parse ip");
        assert_eq!(ip, Ipv4Addr::new(114, 242, 12, 34));
        assert!(is_routable_public_v4(ip));
        assert!(!is_routable_public_v4(Ipv4Addr::new(100, 64, 1, 2)));
        assert!(!is_routable_public_v4(Ipv4Addr::new(192, 168, 1, 1)));
        assert!(!is_routable_public_v4(Ipv4Addr::new(198, 18, 0, 1)));
    }
}
