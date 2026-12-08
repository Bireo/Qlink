//! Built-in P2P & Network Connectivity Diagnostics (`qlink-net::diag`).
//!
//! Runs a fast (~1s) non-invasive audit of local physical NICs, Public IPv6, UPnP IGD,
//! multi-STUN NAT classification (Cone vs Sequential/Random Symmetric NAT), and optional
//! overlay/mesh NICs (e.g. EasyTier / WireGuard) to explain exact P2P readiness.

use crate::connector::{
    gather_candidates_with_report, NatType, StunObservation, DEFAULT_PUBLIC_STUN_HOSTS,
};
use crate::mux::bind_mux_socket;
use crate::nic::{self, OverlayNicPolicy};
use anyhow::Result;
use qlink_proto::signaling::CandidateKind;
use serde::Serialize;
use std::net::{IpAddr, SocketAddr};
use std::sync::Arc;
use std::time::Duration;

#[derive(Clone, Debug, Serialize)]
pub struct StunProbeResult {
    pub server: String,
    pub mapped: String,
    pub rtt_ms: f64,
}

#[derive(Clone, Debug, Serialize)]
pub struct NetworkDiagReport {
    pub nat_type: String,
    pub is_symmetric_nat: bool,
    pub lan_v4: Vec<String>,
    pub public_v6: Vec<String>,
    pub physical_gateways: Vec<String>,
    pub upnp_mapped: Option<String>,
    pub stun_results: Vec<StunProbeResult>,
    pub overlay_nics_detected: Vec<String>,
    pub overlay_policy_enabled: bool,
    pub phone_hotspot: Option<String>,
    pub tun_bypass_if_index: Option<u32>,
    pub tun_bypass_policy_allowed: bool,
    pub tun_bypass_notice: String,
    pub p2p_verdict: String,
    pub recommendations: Vec<String>,
}

impl NetworkDiagReport {
    pub fn format_human(&self) -> String {
        let mut s = String::new();
        s.push_str("============================================================\n");
        s.push_str("  Qlink P2P 网络与穿透能力诊断报告\n");
        s.push_str("============================================================\n");
        s.push_str(&format!("  NAT 类型      : {}\n", self.nat_type));
        s.push_str(&format!(
            "  物理 LAN IPv4 : {}\n",
            if self.lan_v4.is_empty() {
                "无".into()
            } else {
                self.lan_v4.join(", ")
            }
        ));
        s.push_str(&format!(
            "  公网 IPv6     : {}\n",
            if self.public_v6.is_empty() {
                "无（仅 IPv4）".into()
            } else {
                self.public_v6.join(", ")
            }
        ));
        s.push_str(&format!(
            "  物理默认网关  : {}\n",
            if self.physical_gateways.is_empty() {
                "未检测到".into()
            } else {
                self.physical_gateways.join(", ")
            }
        ));
        s.push_str(&format!(
            "  UPnP 端口映射 : {}\n",
            self.upnp_mapped
                .as_deref()
                .unwrap_or("不可用或路由器处于 CGNAT 内网")
        ));
        s.push_str(&format!(
            "  虚拟组网网卡  : {} (QLINK_ALLOW_OVERLAY_NICS={})\n",
            if self.overlay_nics_detected.is_empty() {
                "未检测到".into()
            } else {
                self.overlay_nics_detected.join(", ")
            },
            if self.overlay_policy_enabled {
                "已启用"
            } else {
                "默认隔离"
            }
        ));
        s.push_str(&format!(
            "  手机热点链路  : {}\n",
            self.phone_hotspot.as_deref().unwrap_or("否（非热点网络）")
        ));
        s.push_str(&format!("  TUN 旁路直出  : {}\n", self.tun_bypass_notice));
        s.push_str("------------------------------------------------------------\n");
        s.push_str(&format!("  STUN 多点探测 ({} 个响应):\n", self.stun_results.len()));
        if self.stun_results.is_empty() {
            s.push_str("    (无响应 — UDP 3478 可能被防火墙或代理拦截)\n");
        } else {
            for r in &self.stun_results {
                s.push_str(&format!(
                    "    - {:<24} -> {:<22} ({:.1} ms)\n",
                    r.server, r.mapped, r.rtt_ms
                ));
            }
        }
        s.push_str("------------------------------------------------------------\n");
        s.push_str(&format!("  综合评估      : {}\n", self.p2p_verdict));
        for rec in &self.recommendations {
            s.push_str(&format!("  建议          : {rec}\n"));
        }
        s.push_str("============================================================");
        s
    }
}

/// Runs a complete standalone P2P network diagnostic using a temporary QUIC-compatible Mux socket.
pub async fn run_network_diagnostics(stun_override: Option<SocketAddr>) -> Result<NetworkDiagReport> {
    let (mux_sock, mux_handle, mut channels) = bind_mux_socket(0)?;
    let tun_bypass_policy_allowed = nic::TunBypassPolicy::from_env().is_allowed();
    let tun_candidate_if = nic::tun_bypass_if_index();
    let tun_bypass_if_index = mux_handle.enable_tun_bypass();
    let tun_bypass_notice = match (tun_bypass_if_index, tun_candidate_if, tun_bypass_policy_allowed) {
        (Some(idx), _, _) => format!(
            "已显式开启并绕过 TUN（锁定物理网卡 #{idx}，QLINK_ALLOW_TUN_BYPASS=1）"
        ),
        (None, Some(idx), false) => format!(
            "检测到 TUN/VPN 劫持默认路由（候选物理网卡 #{idx}），出于企业网络策略安全默认未旁路；如需绕过代理直连 P2P 请显式设置 QLINK_ALLOW_TUN_BYPASS=1"
        ),
        _ => "无需旁路（未检测到单一物理网卡 TUN 劫持或已开启 Overlay 白名单）".into(),
    };
    // Drive MuxUdpSocket::poll_recv via an ephemeral quinn Endpoint so STUN responses demux identically to production.
    let endpoint = quinn::Endpoint::new_with_abstract_socket(
        quinn::EndpointConfig::default(),
        None,
        Arc::new(mux_sock),
        Arc::new(quinn::TokioRuntime),
    )?;

    let primary_stun = match stun_override {
        Some(sa) => Some(sa),
        None => {
            let mut found = None;
            for host in DEFAULT_PUBLIC_STUN_HOSTS.iter().take(4) {
                if let Ok(Ok(mut iter)) = tokio::time::timeout(
                    Duration::from_millis(650),
                    tokio::net::lookup_host(*host),
                )
                .await
                {
                    if let Some(sa) = iter.find(|a| match a.ip() {
                        IpAddr::V4(v4) => {
                            let [o0, o1, ..] = v4.octets();
                            !(o0 == 198 && (o1 == 18 || o1 == 19))
                        }
                        IpAddr::V6(_) => false,
                    }) {
                        found = Some(sa);
                        break;
                    }
                }
            }
            found.or_else(|| "111.206.174.2:3478".parse().ok())
        }
    };

    let report = gather_candidates_with_report(&mux_handle, &mut channels.stun_rx, primary_stun).await;
    drop(endpoint);

    let mut lan_v4 = Vec::new();
    let mut public_v6 = Vec::new();
    for c in &report.candidates {
        match c.kind_enum() {
            CandidateKind::LanV4 => lan_v4.push(c.addr.clone()),
            CandidateKind::PublicV6 => public_v6.push(c.addr.clone()),
            _ => {}
        }
    }

    let physical_gateways = nic::gather_physical_gateways()
        .into_iter()
        .map(|ip| ip.to_string())
        .collect::<Vec<_>>();

    let overlay_nics_detected = nic::detect_overlay_interfaces()
        .into_iter()
        .map(|(name, ip)| format!("{name} ({ip})"))
        .collect::<Vec<_>>();
    let overlay_policy_enabled = OverlayNicPolicy::from_env().is_enabled();

    let mut stun_results: Vec<StunProbeResult> = report
        .stun_observations
        .iter()
        .map(|o: &StunObservation| StunProbeResult {
            server: o.server.to_string(),
            mapped: o.mapped.to_string(),
            rtt_ms: (o.rtt_ms * 10.0).round() / 10.0,
        })
        .collect();
    stun_results.sort_by(|a, b| a.rtt_ms.total_cmp(&b.rtt_ms));

    let has_v6 = !public_v6.is_empty();
    let has_upnp = report.upnp_mapped.is_some();
    let phone_hotspot = nic::detect_phone_hotspot().map(|(name, ip)| format!("{name} ({ip})"));
    let (p2p_verdict, recommendations) = build_verdict(
        report.nat_type,
        has_v6,
        has_upnp,
        !overlay_nics_detected.is_empty(),
        overlay_policy_enabled,
        phone_hotspot.is_some(),
    );

    Ok(NetworkDiagReport {
        nat_type: report.nat_type.label(),
        is_symmetric_nat: report.nat_type.is_symmetric(),
        lan_v4,
        public_v6,
        physical_gateways,
        upnp_mapped: report.upnp_mapped.map(|a| a.to_string()),
        stun_results,
        overlay_nics_detected,
        overlay_policy_enabled,
        phone_hotspot,
        tun_bypass_if_index,
        tun_bypass_policy_allowed,
        tun_bypass_notice,
        p2p_verdict,
        recommendations,
    })
}

fn build_verdict(
    nat: NatType,
    has_v6: bool,
    has_upnp: bool,
    has_overlay: bool,
    overlay_enabled: bool,
    on_hotspot: bool,
) -> (String, Vec<String>) {
    let mut recs = Vec::new();
    let mut verdict: String = match nat {
        NatType::OpenInternet => "极佳 — 公网 IPv4 直连，几乎 100% 免费 P2P 满速".into(),
        NatType::Cone if has_v6 || has_upnp => {
            "极佳 — 锥型 NAT + IPv6/UPnP 双重加持，跨网 P2P 直连成功率极高".into()
        }
        NatType::Cone => {
            "优秀 — 锥型 NAT，可与绝大多数宽带和单侧 5G 对称 NAT 直接打洞成功".into()
        }
        NatType::Symmetric { stride: Some(_) } if has_v6 => {
            "优秀 — IPv4 为顺序对称 NAT，但具备公网 IPv6 直连通道 + 端口步长预测打洞".into()
        }
        NatType::Symmetric { stride: Some(_) } => {
            "良好 — 顺序对称 NAT，已启用步长预测 + 96 端口生日攻击，对端非对称 NAT 时高概率直连".into()
        }
        NatType::Symmetric { stride: None } if has_v6 => {
            "良好 — IPv4 为随机对称 NAT，将优先走免费公网 IPv6 直连，次选生日攻击打洞".into()
        }
        NatType::Symmetric { stride: None } => {
            "一般 — 随机对称 NAT 且无公网 IPv6；已启用生日攻击打洞，若双端均对称 NAT 将回落中转".into()
        }
        NatType::UdpBlocked => {
            "受限 — STUN UDP 无响应，公网 P2P 不可用，仅局域网或中转可用".into()
        }
        NatType::Unknown => "部分信息缺失 — 仅收到 1 个 STUN 响应，建议重试排查丢包".into(),
    };

    if on_hotspot {
        verdict.push_str(" ｜ 📶 当前处于手机热点链路");
        if !has_v6 {
            recs.push("热点无 IPv6：已自动启用「CGNAT 激进打洞（90ms 步长预测 + 220ms 生日攻击）」+ 6% FEC 底限 + 小突发平滑发包；若仍走中转，请尽量让对端使用 IPv6/宽带，或部署国内 UDP 中转".into());
        } else {
            recs.push("热点已有 IPv6：将优先走免费 IPv6 直连；已自动启用 6% FEC 底限与小突发平滑发包".into());
        }
        recs.push("手机热点稳定性建议：保持手机亮屏或关闭省电/流量节省、热点设为 5GHz 并靠近电脑、避免手机同时大流量后台下载".into());
    }
    if !has_v6 {
        recs.push("建议在路由器中开启 IPv6（国内宽带与 4G/5G 普及率高，可彻底绕过 IPv4 对称 NAT）".into());
    }
    if !has_upnp && !matches!(nat, NatType::OpenInternet) {
        recs.push("如为家用光猫/路由器且有公网 IPv4，开启路由器 UPnP 可自动提速直连".into());
    }
    if matches!(nat, NatType::Symmetric { .. } | NatType::UdpBlocked) {
        recs.push("极端双端对称 NAT 环境下，建议自建国内低延迟 qlink-hub 走纯 UDP 中转（保留 QUIC+FEC 抗丢包流畅度）".into());
    }
    if has_overlay && !overlay_enabled {
        recs.push("检测到 EasyTier/WireGuard 等虚拟组网网卡（默认隔离防串流）；如需对比测试或作中转兜底，可设置 QLINK_ALLOW_OVERLAY_NICS=1".into());
    }
    if recs.is_empty() {
        recs.push("当前网络环境已达 P2P 最佳状态，无需额外配置".into());
    }

    (verdict, recs)
}

/// Anonymous connection telemetry summary reported asynchronously to `qlink-hub` (`/api/telemetry/connect`).
#[derive(Clone, Debug, Default, serde::Serialize, serde::Deserialize)]
pub struct ConnectTelemetryReport {
    pub platform: String,
    pub local_nat: String,
    pub remote_nat: String,
    pub mode: String,
    pub initial_route: String,
    pub final_route: String,
    pub promoted_to_p2p: bool,
    pub cf_fallback_to_aliyun: bool,
    pub signaling_ms: u32,
    pub race_ms: u32,
    pub quic_ms: u32,
    pub total_ms: u32,
    pub success: bool,
    pub fail_reason: Option<String>,
    #[serde(default)]
    pub candidate_gather_ms: u32,
    #[serde(default)]
    pub first_frame_ms: u32,
    #[serde(default)]
    pub disconnect_count: u32,
    #[serde(default)]
    pub reconnect_count: u32,
    #[serde(default)]
    pub reconnect_ms: u32,
    #[serde(default)]
    pub path_switch_count: u32,
    #[serde(default)]
    pub stun_ms: u32,
    #[serde(default)]
    pub last_rx_gap_ms: u64,
    #[serde(default)]
    pub last_tx_gap_ms: u64,
    #[serde(default)]
    pub nat_timeout_suspected: bool,
    #[serde(default)]
    pub migration_recovery_ms: u32,
}

/// Maps `ws(s)://host[:port]/.../ws` -> `(is_tls, host, port, "/.../api/telemetry/connect")`.
pub fn parse_telemetry_endpoint(hub_ws_url: &str) -> Option<(bool, String, u16, String)> {
    let trimmed = hub_ws_url.trim();
    let (is_tls, rest) = if let Some(r) = trimmed.strip_prefix("wss://") {
        (true, r)
    } else if let Some(r) = trimmed.strip_prefix("ws://") {
        (false, r)
    } else {
        return None;
    };
    let (authority, raw_path) = match rest.find('/') {
        Some(idx) => (&rest[..idx], &rest[idx..]),
        None => (rest, ""),
    };
    let (host, port) = if let Some(stripped) = authority.strip_prefix('[') {
        let end = stripped.find(']')?;
        let h = &stripped[..end];
        let p = stripped[end + 1..]
            .strip_prefix(':')
            .and_then(|s| s.parse::<u16>().ok())
            .unwrap_or(if is_tls { 443 } else { 80 });
        (h.to_string(), p)
    } else if let Some((h, p_str)) = authority.rsplit_once(':') {
        let p = p_str.parse::<u16>().ok()?;
        (h.to_string(), p)
    } else {
        (authority.to_string(), if is_tls { 443 } else { 80 })
    };
    if host.is_empty() {
        return None;
    }
    let clean_path = raw_path.split('?').next().unwrap_or("");
    let prefix = clean_path.trim_end_matches("/ws").trim_end_matches('/');
    let path = format!("{prefix}/api/telemetry/connect");
    Some((is_tls, host, port, path))
}

/// Fire-and-forget POST of anonymous connection telemetry (2s hard cap, errors silently ignored).
/// Respects `QLINK_DISABLE_TELEMETRY=1` opt-out for user privacy compliance (M-10).
pub fn report_connect_telemetry_async(hub_ws_url: &str, report: ConnectTelemetryReport) {
    if std::env::var("QLINK_DISABLE_TELEMETRY")
        .ok()
        .is_some_and(|v| {
            let t = v.trim();
            t == "1" || t.eq_ignore_ascii_case("true") || t.eq_ignore_ascii_case("yes") || t.eq_ignore_ascii_case("on")
        })
    {
        return;
    }
    let Some((is_tls, host, port, path)) = parse_telemetry_endpoint(hub_ws_url) else {
        return;
    };
    let Ok(body) = serde_json::to_vec(&report) else {
        return;
    };
    tokio::spawn(async move {
        let _ = tokio::time::timeout(Duration::from_secs(2), async move {
            use tokio::io::AsyncWriteExt;
            let host_header = if (is_tls && port == 443) || (!is_tls && port == 80) {
                host.clone()
            } else {
                format!("{host}:{port}")
            };
            let mut req = format!(
                "POST {path} HTTP/1.1\r\nHost: {host_header}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                body.len()
            )
            .into_bytes();
            req.extend_from_slice(&body);
            let Ok(tcp) = tokio::net::TcpStream::connect((host.as_str(), port)).await else {
                return;
            };
            if is_tls {
                let _ = rustls::crypto::ring::default_provider().install_default();
                let mut roots = rustls::RootCertStore::empty();
                roots.extend(webpki_roots::TLS_SERVER_ROOTS.iter().cloned());
                let cfg = rustls::ClientConfig::builder()
                    .with_root_certificates(roots)
                    .with_no_client_auth();
                let connector = tokio_rustls::TlsConnector::from(std::sync::Arc::new(cfg));
                let Ok(sni) = rustls::pki_types::ServerName::try_from(host.clone()) else {
                    return;
                };
                if let Ok(mut tls) = connector.connect(sni, tcp).await {
                    let _ = tls.write_all(&req).await;
                    let _ = tls.shutdown().await;
                }
            } else {
                let mut tcp = tcp;
                let _ = tcp.write_all(&req).await;
                let _ = tcp.shutdown().await;
            }
        })
        .await;
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn maps_ws_signaling_urls_to_telemetry_http_endpoint() {
        assert_eq!(
            parse_telemetry_endpoint("wss://hub.qlinkapp.top/ws"),
            Some((true, "hub.qlinkapp.top".into(), 443, "/api/telemetry/connect".into()))
        );
        assert_eq!(
            parse_telemetry_endpoint("ws://127.0.0.1:9000/api/qlink/ws"),
            Some((false, "127.0.0.1".into(), 9000, "/api/qlink/api/telemetry/connect".into()))
        );
    }
}
