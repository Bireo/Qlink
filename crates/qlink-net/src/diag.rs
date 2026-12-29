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
        s.push_str(&format!(
            "  TUN 旁路直出  : {}\n",
            match self.tun_bypass_if_index {
                Some(idx) => format!("已绕过 Clash/Mihomo TUN（锁定物理网卡 #{idx}，直连物理 IPv4/IPv6）"),
                None => "无需旁路（无 TUN 劫持或已开启 Overlay 白名单）".into(),
            }
        ));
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
    let tun_bypass_if_index = mux_handle.enable_tun_bypass();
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
        NatType::OpenInternet => "极佳 — 公网 IPv4 直连，几乎 100% P2P 满速".into(),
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
            "良好 — IPv4 为随机对称 NAT，将优先走公网 IPv6 直连，次选生日攻击打洞".into()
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
            recs.push("热点已有 IPv6：将优先走 IPv6 直连；已自动启用 6% FEC 底限与小突发平滑发包".into());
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
    /// Random per user request. Absent on legacy event-only reports.
    #[serde(default)]
    pub attempt_id: String,
    #[serde(default)]
    pub event_seq: u32,
    #[serde(default)]
    pub path_epoch: u64,
    #[serde(default)]
    pub cellular: bool,
    #[serde(default)]
    pub authorized: bool,
    #[serde(default)]
    pub stable_direct_30s: Option<bool>,
    #[serde(default)]
    pub observation_ms: u32,
    /// `Some(true)` on attempt close (Drop), `Some(false)` on in-flight updates; `None` on legacy v2 senders.
    #[serde(default)]
    pub is_final: Option<bool>,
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
}

impl ConnectTelemetryReport {
    /// Accept only anonymous category labels before saving or forwarding a report.
    pub fn sanitize(&mut self) -> bool {
        fn category(value: &mut String, allowed: &[&str], fallback: &str) {
            if !allowed.contains(&value.as_str()) {
                *value = fallback.into();
            }
        }
        if !self.attempt_id.is_empty() {
            if self.attempt_id.len() != 32 || !self.attempt_id.bytes().all(|b| b.is_ascii_hexdigit()) {
                return false;
            }
            self.attempt_id.make_ascii_lowercase();
        }
        category(&mut self.platform, &["windows", "macos", "linux", "android", "ios"], "other");
        for nat in [&mut self.local_nat, &mut self.remote_nat] {
            if nat.starts_with("Symmetric {") {
                *nat = "Symmetric".into();
            }
            category(nat, &["OpenInternet", "Cone", "Symmetric", "UdpBlocked", "Unknown"], "Unknown");
        }
        category(&mut self.mode, &["fast", "safe_plan1", "force_relay"], "unknown");
        let routes = ["lan", "ipv6", "ipv4_p2p", "aliyun_udp", "aliyun_ws", "masque_h3", "cf_ws", "assist"];
        category(&mut self.initial_route, &routes, "unknown");
        category(&mut self.final_route, &routes, "unknown");
        if let Some(reason) = &mut self.fail_reason {
            category(reason, &["interrupted", "cancelled", "auth_incomplete", "relay_policy",
                "offline", "rejected", "timeout", "direct_failed", "quic", "connect_failed"],
                "connect_failed");
        }
        true
    }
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

const TELEMETRY_QUEUE_CAP: usize = 64;
const TELEMETRY_ENDPOINT_CAP: usize = 8;
const TELEMETRY_QUEUE_BYTES: u64 = 64 * 1024;
const TELEMETRY_QUEUE_TTL: u64 = 24 * 60 * 60;

type TelemetryEndpoint = (bool, String, u16, String);
type OutboxKey = (TelemetryEndpoint, Option<std::path::PathBuf>);

#[derive(serde::Deserialize, serde::Serialize)]
struct QueuedTelemetry {
    enqueued_at: u64,
    report: ConnectTelemetryReport,
}

/// Local delivery queue containing only anonymous samples. The Hub receives the
/// same attempt ID and sequence if it handled a POST whose response was lost.
pub struct ConnectTelemetryOutbox {
    endpoint: TelemetryEndpoint,
    file: Option<std::path::PathBuf>,
    queue: std::sync::Mutex<std::collections::VecDeque<QueuedTelemetry>>,
    disk_lock: Arc<std::sync::Mutex<()>>,
    sender: Arc<tokio::sync::Semaphore>,
}

impl ConnectTelemetryOutbox {
    pub fn open(hub_ws_url: &str, data_dir: Option<&std::path::Path>) -> Option<Arc<Self>> {
        use std::collections::HashMap;
        use std::sync::{Mutex, OnceLock, Weak};

        static OUTBOXES: OnceLock<Mutex<HashMap<OutboxKey, Weak<ConnectTelemetryOutbox>>>> =
            OnceLock::new();
        let endpoint = parse_telemetry_endpoint(hub_ws_url)?;
        let (_, host, _, path) = &endpoint;
        if host.parse::<IpAddr>().is_err()
            && !host.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'.' || b == b'-')
        {
            return None;
        }
        if path.len() > 512 || !path.bytes().all(|b| b.is_ascii_graphic()) {
            return None;
        }
        let data_dir = data_dir.map(ToOwned::to_owned).or_else(telemetry_data_dir);
        let file = data_dir.map(|dir| {
            // Keep queues isolated by destination without storing a Hub URL or its query.
            let id = blake3::hash(format!("{endpoint:?}").as_bytes());
            dir.join("connect-telemetry").join(format!("{id}.json"))
        });
        let key = (endpoint.clone(), file.clone());
        {
            let mut outboxes = OUTBOXES.get_or_init(Default::default).lock().unwrap_or_else(|e| e.into_inner());
            outboxes.retain(|_, outbox| outbox.strong_count() != 0);
            if let Some(outbox) = outboxes.get(&key).and_then(Weak::upgrade) {
                return Some(outbox);
            }
        }
        // Perform blocking disk load outside the global OUTBOXES map mutex.
        let loaded = Self::load_locked(file.as_deref());
        let mut outboxes = OUTBOXES.get_or_init(Default::default).lock().unwrap_or_else(|e| e.into_inner());
        outboxes.retain(|_, outbox| outbox.strong_count() != 0);
        if let Some(outbox) = outboxes.get(&key).and_then(Weak::upgrade) {
            return Some(outbox);
        }
        let outbox = Arc::new(Self {
            endpoint,
            queue: Mutex::new(loaded),
            file,
            disk_lock: Arc::new(Mutex::new(())),
            sender: Arc::new(tokio::sync::Semaphore::new(1)),
        });
        outboxes.insert(key, Arc::downgrade(&outbox));
        Some(outbox)
    }

    pub fn enqueue(self: &Arc<Self>, mut report: ConnectTelemetryReport) {
        if !report.sanitize() || report.attempt_id.is_empty() {
            return;
        }
        {
            let mut queue = self.queue.lock().unwrap_or_else(|e| e.into_inner());
            Self::insert(&mut queue, report.clone());
        }
        if let Ok(runtime) = tokio::runtime::Handle::try_current() {
            let outbox = self.clone();
            let disk_report = report;
            runtime.spawn_blocking(move || {
                outbox.update_disk(|disk| {
                    // Only persist if this sample was not already acknowledged and removed
                    // from the in-memory queue before this blocking task ran.
                    let still_pending = outbox
                        .queue
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .iter()
                        .any(|q| {
                            q.report.attempt_id == disk_report.attempt_id
                                && q.report.event_seq >= disk_report.event_seq
                        });
                    if still_pending {
                        Self::insert(disk, disk_report);
                    }
                });
            });
            if let Ok(permit) = self.sender.clone().try_acquire_owned() {
                let outbox = self.clone();
                runtime.spawn(async move { outbox.flush(permit).await; });
            }
        } else {
            self.update_disk(|disk| Self::insert(disk, report));
        }
    }

    fn insert(queue: &mut std::collections::VecDeque<QueuedTelemetry>, report: ConnectTelemetryReport) {
        let now = unix_secs();
        queue.retain(|queued| now.saturating_sub(queued.enqueued_at) < TELEMETRY_QUEUE_TTL);
        let mut enqueued_at = now;
        if let Some(index) = queue.iter().position(|queued| queued.report.attempt_id == report.attempt_id) {
            if queue[index].report.event_seq >= report.event_seq {
                return;
            }
            if let Some(previous) = queue.remove(index) {
                enqueued_at = previous.enqueued_at;
            }
        }
        if queue.len() >= TELEMETRY_QUEUE_CAP {
            queue.pop_front();
        }
        queue.push_back(QueuedTelemetry { enqueued_at, report });
    }

    fn with_dir_lock<R>(dir: &std::path::Path, create_dir: bool, f: impl FnOnce() -> R) -> Option<R> {
        if create_dir {
            std::fs::create_dir_all(dir).ok()?;
        } else if !dir.exists() {
            return None;
        }
        let lock = std::fs::OpenOptions::new()
            .read(true).write(true).create(true).truncate(false)
            .open(dir.join(".lock"))
            .ok()?;
        lock.lock().ok()?;
        Some(f())
    }

    fn load_locked(file: Option<&std::path::Path>) -> std::collections::VecDeque<QueuedTelemetry> {
        let Some(file) = file else { return Default::default(); };
        let Some(dir) = file.parent() else { return Self::load(Some(file)); };
        Self::with_dir_lock(dir, false, || Self::load(Some(file))).unwrap_or_default()
    }

    fn update_disk(&self, update: impl FnOnce(&mut std::collections::VecDeque<QueuedTelemetry>)) {
        let Some(file) = self.file.as_ref() else { return; };
        let Some(dir) = file.parent() else { return; };
        // Serialize disk mutations per outbox (and across processes via directory lock) without
        // holding `self.queue` or stalling Tokio worker threads.
        let _disk_guard = self.disk_lock.lock().unwrap_or_else(|e| e.into_inner());
        let _ = Self::with_dir_lock(dir, true, || {
            let mut disk = Self::load(Some(file));
            update(&mut disk);
            self.save(file, dir, &disk);
        });
    }

    fn load(file: Option<&std::path::Path>) -> std::collections::VecDeque<QueuedTelemetry> {
        use std::io::Read;

        let Some(file) = file.and_then(|path| std::fs::File::open(path).ok()) else {
            return Default::default();
        };
        let mut bytes = Vec::new();
        if file.take(TELEMETRY_QUEUE_BYTES + 1).read_to_end(&mut bytes).is_err()
            || bytes.len() as u64 > TELEMETRY_QUEUE_BYTES
        {
            return Default::default();
        }
        let mut queue: std::collections::VecDeque<QueuedTelemetry> =
            serde_json::from_slice(&bytes).unwrap_or_default();
        let now = unix_secs();
        queue.retain_mut(|entry| {
            now.saturating_sub(entry.enqueued_at) < TELEMETRY_QUEUE_TTL
                && entry.report.sanitize()
                && !entry.report.attempt_id.is_empty()
        });
        queue.truncate(TELEMETRY_QUEUE_CAP);
        queue
    }

    fn save(
        &self,
        file: &std::path::Path,
        dir: &std::path::Path,
        queue: &std::collections::VecDeque<QueuedTelemetry>,
    ) {
        use std::io::Write;

        if queue.is_empty() {
            let _ = std::fs::remove_file(file);
            return;
        }
        let temp = file.with_extension(format!("tmp.{}", std::process::id()));
        let written = (|| -> std::io::Result<()> {
            let mut options = std::fs::OpenOptions::new();
            options.write(true).create(true).truncate(true);
            #[cfg(unix)]
            {
                use std::os::unix::fs::OpenOptionsExt;
                options.mode(0o600);
            }
            let mut snapshot = options.open(&temp)?;
            serde_json::to_writer(&mut snapshot, queue)?;
            snapshot.flush()?;
            drop(snapshot);
            // Retry briefly on Windows transient sharing-violation (AV / indexer) during rename.
            let mut last_err = None;
            for attempt in 0..4 {
                match std::fs::rename(&temp, file) {
                    Ok(()) => return Ok(()),
                    Err(e) => {
                        last_err = Some(e);
                        if attempt < 3 {
                            std::thread::sleep(Duration::from_millis(5));
                        }
                    }
                }
            }
            Err(last_err.unwrap_or_else(|| std::io::Error::other("rename failed")))
        })();
        if written.is_err() {
            let _ = std::fs::remove_file(&temp);
        } else {
            Self::prune_other_endpoints(dir, file);
        }
    }

    fn prune_other_endpoints(dir: &std::path::Path, current: &std::path::Path) {
        let Ok(entries) = std::fs::read_dir(dir) else { return; };
        let mut recent = Vec::new();
        let now = std::time::SystemTime::now();
        for entry in entries.flatten() {
            let path = entry.path();
            if path == current {
                continue;
            }
            let Some(file_name) = path.file_name().and_then(|s| s.to_str()) else { continue; };
            let Some((stem, suffix)) = file_name.split_once('.') else { continue; };
            if stem.len() != 64 || !stem.bytes().all(|b| b.is_ascii_hexdigit()) {
                continue;
            }
            let is_json = suffix == "json";
            let is_tmp = suffix == "tmp"
                || suffix
                    .strip_prefix("tmp.")
                    .is_some_and(|pid| !pid.is_empty() && pid.bytes().all(|b| b.is_ascii_digit()));
            if !is_json && !is_tmp {
                continue;
            }
            let Ok(metadata) = entry.metadata() else { continue; };
            let Ok(modified) = metadata.modified() else { continue; };
            if now.duration_since(modified).unwrap_or_default().as_secs() >= TELEMETRY_QUEUE_TTL {
                let _ = std::fs::remove_file(path);
            } else if is_json {
                recent.push((modified, path));
            }
        }
        recent.sort_unstable();
        let excess = recent.len().saturating_sub(TELEMETRY_ENDPOINT_CAP - 1);
        for (_, path) in recent.into_iter().take(excess) {
            let _ = std::fs::remove_file(path);
        }
    }

    async fn flush(self: &Arc<Self>, permit: tokio::sync::OwnedSemaphorePermit) {
        let mut permit = Some(permit);
        let mut delay = Duration::from_secs(1);
        loop {
            let (report_opt, expired_changed) = {
                let mut queue = self.queue.lock().unwrap_or_else(|e| e.into_inner());
                let old_len = queue.len();
                let now = unix_secs();
                queue.retain(|queued| now.saturating_sub(queued.enqueued_at) < TELEMETRY_QUEUE_TTL);
                let changed = queue.len() != old_len;
                match queue.front() {
                    Some(queued) => (Some(queued.report.clone()), changed),
                    None => {
                        // Release ownership while holding the queue lock so a concurrent enqueue
                        // can always acquire a sender after the queue becomes empty.
                        let _ = permit.take();
                        (None, changed)
                    }
                }
            };
            if expired_changed {
                let outbox = self.clone();
                let _ = tokio::task::spawn_blocking(move || outbox.update_disk(|_| {})).await;
            }
            let Some(report) = report_opt else {
                return;
            };
            let status = tokio::time::timeout(
                Duration::from_secs(2), post_connect_telemetry(&self.endpoint, &report),
            ).await.ok().flatten();
            if status.is_some_and(|code| (200..300).contains(&code)
                || ((400..500).contains(&code) && code != 408 && code != 429))
            {
                let ack_attempt_id = report.attempt_id.clone();
                let ack_seq = report.event_seq;
                {
                    let mut queue = self.queue.lock().unwrap_or_else(|e| e.into_inner());
                    queue.retain(|queued| {
                        queued.report.attempt_id != ack_attempt_id
                            || queued.report.event_seq > ack_seq
                    });
                }
                let outbox = self.clone();
                let _ = tokio::task::spawn_blocking(move || {
                    outbox.update_disk(|disk| {
                        disk.retain(|queued| {
                            queued.report.attempt_id != ack_attempt_id
                                || queued.report.event_seq > ack_seq
                        });
                    });
                }).await;
                delay = Duration::from_secs(1);
            } else {
                tokio::time::sleep(delay).await;
                delay = (delay * 2).min(Duration::from_secs(60));
            }
        }
    }
}

/// Submit a telemetry report without retaining a client-side outbox handle.
pub fn report_connect_telemetry_async(hub_ws_url: &str, mut report: ConnectTelemetryReport) {
    let Some(outbox) = ConnectTelemetryOutbox::open(hub_ws_url, None) else { return; };
    if !report.attempt_id.is_empty() {
        outbox.enqueue(report);
    } else if report.sanitize() {
        // Legacy event-only reports have no replay key.
        if let Ok(runtime) = tokio::runtime::Handle::try_current() {
            runtime.spawn(async move {
                let _ = tokio::time::timeout(
                    Duration::from_secs(2),
                    post_connect_telemetry(&outbox.endpoint, &report),
                ).await;
            });
        }
    }
}

fn unix_secs() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
}

fn telemetry_data_dir() -> Option<std::path::PathBuf> {
    if cfg!(target_os = "windows") {
        std::env::var_os("LOCALAPPDATA").map(|path| std::path::PathBuf::from(path).join("Qlink"))
    } else if cfg!(target_os = "macos") {
        std::env::var_os("HOME").map(|path| std::path::PathBuf::from(path).join("Library/Application Support/Qlink"))
    } else if cfg!(target_os = "linux") {
        std::env::var_os("XDG_STATE_HOME").map(std::path::PathBuf::from)
            .or_else(|| std::env::var_os("HOME").map(|path| std::path::PathBuf::from(path).join(".local/state")))
            .map(|path| path.join("qlink"))
    } else {
        None
    }
}

async fn post_connect_telemetry(endpoint: &TelemetryEndpoint, report: &ConnectTelemetryReport) -> Option<u16> {
    use tokio::io::{AsyncBufReadExt, AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt, BufReader};

    async fn exchange<T: AsyncRead + AsyncWrite + Unpin>(mut stream: T, request: &[u8]) -> Option<u16> {
        stream.write_all(request).await.ok()?;
        let mut line = String::new();
        BufReader::new(stream.take(256)).read_line(&mut line).await.ok()?;
        line.strip_prefix("HTTP/1.")?.split_ascii_whitespace().nth(1)?.parse().ok()
    }

    let (is_tls, host, port, path) = endpoint;
    let body = serde_json::to_vec(report).ok()?;
    let mut host_header = if host.contains(':') { format!("[{host}]") } else { host.clone() };
    if !((*is_tls && *port == 443) || (!*is_tls && *port == 80)) {
        host_header = format!("{host_header}:{port}");
    }
    let mut request = format!(
        "POST {path} HTTP/1.1\r\nHost: {host_header}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
        body.len()
    ).into_bytes();
    request.extend_from_slice(&body);
    let tcp = tokio::net::TcpStream::connect((host.as_str(), *port)).await.ok()?;
    if !is_tls {
        return exchange(tcp, &request).await;
    }
    let _ = rustls::crypto::ring::default_provider().install_default();
    let mut roots = rustls::RootCertStore::empty();
    roots.extend(webpki_roots::TLS_SERVER_ROOTS.iter().cloned());
    let config = rustls::ClientConfig::builder().with_root_certificates(roots).with_no_client_auth();
    let connector = tokio_rustls::TlsConnector::from(Arc::new(config));
    let sni = rustls::pki_types::ServerName::try_from(host.clone()).ok()?;
    exchange(connector.connect(sni, tcp).await.ok()?, &request).await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn telemetry_offline_sample_persists_and_retries_until_acknowledged() {
        use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
        use tokio::net::TcpListener;

        let dir = std::env::temp_dir().join(format!("qlink-telemetry-{}", rand::random::<u64>()));
        let reserved = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = reserved.local_addr().unwrap();
        let url = format!("ws://{addr}/ws?token=private-token");
        let outbox = ConnectTelemetryOutbox::open(&url, Some(&dir)).unwrap();
        let file = outbox.file.as_ref().unwrap().clone();

        outbox.enqueue(ConnectTelemetryReport {
            attempt_id: "a".repeat(32), event_seq: 3,
            platform: "some-user".into(), local_nat: "192.0.2.7".into(),
            fail_reason: Some("private peer name".into()), ..Default::default()
        });
        let snapshot = tokio::time::timeout(Duration::from_secs(2), async {
            loop {
                if let Ok(s) = std::fs::read_to_string(&file) {
                    if !s.is_empty() {
                        break s;
                    }
                }
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        })
        .await
        .expect("enqueue inside Tokio must persist snapshot via spawn_blocking");
        for private in ["some-user", "192.0.2.7", "private peer name", "private-token"] {
            assert!(!snapshot.contains(private));
        }
        let restored = ConnectTelemetryOutbox::load(Some(&file));
        assert_eq!(restored.len(), 1);
        assert_eq!(restored[0].report.event_seq, 3);
        assert_eq!(restored[0].report.fail_reason.as_deref(), Some("connect_failed"));

        // The first POST is consumed but its HTTP response is dropped.
        reserved.set_nonblocking(true).unwrap();
        let listener = TcpListener::from_std(reserved).unwrap();
        tokio::time::timeout(Duration::from_secs(6), async {
            for replay in [false, true] {
                let (stream, _) = listener.accept().await.unwrap();
                let mut reader = BufReader::new(stream);
                let mut length = None;
                loop {
                    let mut line = String::new();
                    assert!(reader.read_line(&mut line).await.unwrap() > 0);
                    if line == "\r\n" {
                        break;
                    }
                    if let Some(value) = line.strip_prefix("Content-Length: ") {
                        length = Some(value.trim().parse().unwrap());
                    }
                }
                let mut bytes = vec![0; length.unwrap()];
                reader.read_exact(&mut bytes).await.unwrap();
                let report: ConnectTelemetryReport = serde_json::from_slice(&bytes).unwrap();
                assert_eq!(report.attempt_id, "a".repeat(32));
                assert_eq!(report.event_seq, 3);
                if replay {
                    reader.get_mut().write_all(b"HTTP/1.1 204 No Content\r\nConnection: close\r\n\r\n").await.unwrap();
                }
            }
            while file.exists() {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        }).await.expect("queued report should retry and be removed after its HTTP acknowledgement");
        std::fs::remove_dir_all(dir).unwrap();
    }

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

    #[test]
    fn prunes_stale_pid_suffixed_temp_files() {
        let dir = std::env::temp_dir().join(format!("qlink-prune-tmp-{}", rand::random::<u64>()));
        std::fs::create_dir_all(&dir).unwrap();
        let hex_a = "a".repeat(64);
        let hex_b = "b".repeat(64);
        let current = dir.join(format!("{hex_a}.json"));
        let stale_pid_tmp = dir.join(format!("{hex_a}.tmp.4242"));
        let stale_plain_tmp = dir.join(format!("{hex_b}.tmp"));
        let fresh_pid_tmp = dir.join(format!("{hex_b}.tmp.9999"));
        let unrelated = dir.join("keep.txt");
        for p in [&current, &stale_pid_tmp, &stale_plain_tmp, &fresh_pid_tmp, &unrelated] {
            std::fs::write(p, b"[]").unwrap();
        }
        let expired = std::time::SystemTime::now() - Duration::from_secs(TELEMETRY_QUEUE_TTL + 60);
        for p in [&stale_pid_tmp, &stale_plain_tmp] {
            let f = std::fs::OpenOptions::new().write(true).open(p).unwrap();
            f.set_modified(expired).unwrap();
        }
        ConnectTelemetryOutbox::prune_other_endpoints(&dir, &current);
        assert!(current.exists());
        assert!(!stale_pid_tmp.exists(), "stale <64hex>.tmp.<pid> must be pruned");
        assert!(!stale_plain_tmp.exists(), "stale <64hex>.tmp must be pruned");
        assert!(fresh_pid_tmp.exists(), "fresh temp file must not be pruned");
        assert!(unrelated.exists(), "unrelated file must not be pruned");
        let _ = std::fs::remove_dir_all(dir);
    }
}
