//! Session candidate gathering. Neither signaling loop waits for a DNS query.
//! Literal and cached addresses can report a mapping while DNS is still pending.
use super::*;
use futures_util::stream::{FuturesUnordered, StreamExt};
use tokio::time::Instant as Deadline;
use tokio_tungstenite::tungstenite::http::Uri;

const LOOKUP_BUDGET: Duration = Duration::from_millis(650);
const GATHER_BUDGET: Duration = Duration::from_millis(1800);
const RETRY: Duration = Duration::from_millis(220);

#[derive(Clone, Debug)]
pub struct StunPlan {
    primary: Option<SocketAddr>,
    extras: Vec<SocketAddr>,
    hostname: Option<String>,
    local_only: bool,
}

fn host_of(url: &str) -> Option<String> {
    let uri = url.trim().parse::<Uri>().ok()?;
    if !matches!(uri.scheme_str(), Some("ws" | "wss" | "http" | "https")) {
        return None;
    }
    Some(
        uri.host()?
            .trim_start_matches('[')
            .trim_end_matches(']')
            .to_owned(),
    )
}

fn loopback(host: &str) -> bool {
    host.eq_ignore_ascii_case("localhost")
        || host
            .parse::<IpAddr>()
            .is_ok_and(|ip| unwrap_v4_mapped(SocketAddr::new(ip, 0)).ip().is_loopback())
}

impl StunPlan {
    pub fn loopback_hub(url: &str) -> bool {
        host_of(url).is_some_and(|h| loopback(&h))
    }

    pub fn viewer(url: &str, configured: Option<SocketAddr>) -> Self {
        if let Some(addr) = configured {
            return Self::resolved(Some(addr), Vec::new());
        }
        let Some(host) = host_of(url) else {
            return Self::resolved(None, Vec::new());
        };
        if loopback(&host) {
            return Self::local(None);
        }
        if let Ok(ip) = host.parse::<IpAddr>() {
            return Self::resolved(Some(SocketAddr::new(ip, 3478)), Vec::new());
        }
        Self {
            hostname: Some(format!("{host}:3478")),
            ..Self::resolved(None, Vec::new())
        }
    }

    pub fn registered(url: &str, advertised: &str) -> Self {
        let spec = advertised.trim();
        let primary = spec.parse::<SocketAddr>().ok().map(unwrap_v4_mapped);
        if Self::loopback_hub(url) {
            // No public discovery or gateway mappings for a local-only Hub.
            return Self::local(primary.filter(|a| a.ip().is_loopback()));
        }
        let mut plan = Self::resolved(primary, Vec::new());
        if primary.is_none() && !spec.is_empty() {
            plan.hostname = Some(spec.to_owned());
        }
        plan
    }

    fn local(primary: Option<SocketAddr>) -> Self {
        Self {
            primary,
            extras: Vec::new(),
            hostname: None,
            local_only: true,
        }
    }

    pub(super) fn resolved(primary: Option<SocketAddr>, extras: Vec<SocketAddr>) -> Self {
        let primary = primary.map(unwrap_v4_mapped);
        if primary.is_some_and(|p| p.ip().is_loopback()) {
            return Self::local(primary);
        }
        Self {
            primary,
            extras,
            hostname: None,
            local_only: false,
        }
    }

    pub fn local_only(&self) -> bool {
        self.local_only
    }

    fn ready(&self) -> Vec<SocketAddr> {
        if self.local_only {
            return self.primary.into_iter().collect();
        }
        let mut pool = Vec::new();
        for addr in self
            .extras
            .iter()
            .copied()
            .chain(hub_pair(self.primary, DEFAULT_PUBLIC_STUN_HOSTS))
        {
            push_unique(&mut pool, addr);
        }
        if let Some(cached) = cached_stun_pool(DEFAULT_PUBLIC_STUN_HOSTS, Instant::now()) {
            for addr in cached {
                push_unique(&mut pool, addr);
            }
        } else {
            for addr in DEFAULT_PUBLIC_STUN_HOSTS
                .iter()
                .filter_map(|h| h.parse().ok())
            {
                push_unique(&mut pool, addr);
            }
        }
        rank_stun_servers(&pool)
    }

    pub fn spawn(
        self,
        mux: MuxHandle,
        mut stun_rx: mpsc::Receiver<DemuxPacket>,
        local_ips: Vec<IpAddr>,
    ) -> mpsc::Receiver<TrickleUpdate> {
        let (tx, rx) = mpsc::channel(16);
        tokio::spawn(async move {
            let known = self.ready();
            let local_port = mux.local_addr().port();
            let mut lookups = FuturesUnordered::new();
            if !self.local_only {
                if let Some(spec) = self.hostname {
                    lookups.push(resolve_batch(Some(spec)));
                }
                if cached_stun_pool(DEFAULT_PUBLIC_STUN_HOSTS, Instant::now()).is_none() {
                    lookups.push(resolve_batch(None));
                }
            }
            let gather = gather_stun(&mux, &mut stun_rx, &local_ips, &tx, known, &mut lookups);
            let portmap = async {
                if self.local_only {
                    return;
                }
                if let Some(m) = portmap::discover_and_map_any(local_port, 600, LOOKUP_BUDGET).await
                {
                    let _ = tx
                        .send(TrickleUpdate {
                            candidates: vec![Candidate::new(
                                CandidateKind::UpnpV4,
                                m.external_addr.to_string(),
                            )],
                            nat_hint: None,
                            end_of_candidates: false,
                            port_mapping: Some(m),
                        })
                        .await;
                }
            };
            // Closing the receiver cancels DNS, retransmission timers and mapping discovery
            // together. No detached producer survives a cancelled connection.
            let (hint, ()) = tokio::select! {
                _ = tx.closed() => return,
                done = async { tokio::join!(gather, portmap) } => done,
            };
            let _ = tx.send(nat_update(hint, true)).await;
        });
        rx
    }
}

fn push_unique(out: &mut Vec<SocketAddr>, addr: SocketAddr) {
    let addr = unwrap_v4_mapped(addr);
    if !is_vpn_fake_ip(&addr) && addr.port() != 0 && !out.contains(&addr) {
        out.push(addr);
    }
}

async fn resolve_batch(spec: Option<String>) -> Vec<SocketAddr> {
    let Some(spec) = spec else {
        return resolve_stun_pool_pair(None, None, DEFAULT_PUBLIC_STUN_HOSTS).await;
    };
    let Ok(Ok(iter)) = tokio::time::timeout(LOOKUP_BUDGET, tokio::net::lookup_host(&spec)).await
    else {
        return Vec::new();
    };
    let mut v4 = None;
    let mut v6 = None;
    for addr in iter.map(unwrap_v4_mapped).filter(|a| !is_vpn_fake_ip(a)) {
        if addr.is_ipv4() {
            v4.get_or_insert(addr);
        } else {
            v6.get_or_insert(addr);
        }
    }
    let mut out = hub_pair(v4.or(v6), DEFAULT_PUBLIC_STUN_HOSTS);
    if let Some(addr) = v6 {
        push_unique(&mut out, addr);
    }
    out
}

fn nat_update(hint: NatType, end_of_candidates: bool) -> TrickleUpdate {
    TrickleUpdate {
        candidates: Vec::new(),
        nat_hint: Some(hint),
        end_of_candidates,
        port_mapping: None,
    }
}

struct Binding {
    transaction: ([u8; 12], SocketAddr, Instant, bool),
    attempts: u8,
    next: Deadline,
}

fn extend(pending: &mut Vec<Binding>, addrs: Vec<SocketAddr>, initial: bool) {
    let now = Deadline::now();
    let mut slots = [4usize, 3];
    for addr in addrs {
        let addr = unwrap_v4_mapped(addr);
        if pending.iter().any(|p| p.transaction.1 == addr) {
            continue;
        }
        let left = &mut slots[usize::from(addr.is_ipv6())];
        let deferred = initial && *left == 0;
        *left = left.saturating_sub(1);
        let mut id = [0u8; 12];
        rand::thread_rng().fill_bytes(&mut id);
        pending.push(Binding {
            transaction: (id, addr, Instant::now(), false),
            attempts: u8::from(deferred),
            next: if deferred { now + RETRY } else { now },
        });
    }
}

async fn gather_stun<F>(
    mux: &MuxHandle,
    stun_rx: &mut mpsc::Receiver<DemuxPacket>,
    local_ips: &[IpAddr],
    tx: &mpsc::Sender<TrickleUpdate>,
    known: Vec<SocketAddr>,
    lookups: &mut FuturesUnordered<F>,
) -> NatType
where
    F: std::future::Future<Output = Vec<SocketAddr>>,
{
    let stop = Deadline::now() + GATHER_BUDGET;
    let mut pending = Vec::new();
    extend(&mut pending, known, true);
    let has_v4 = local_ips.iter().any(|ip| ip.is_ipv4() && !ip.is_loopback());
    let has_v6 = local_ips
        .iter()
        .any(|ip| matches!(ip, IpAddr::V6(v) if nic::is_public_v6(*v)));
    let mut emitted = HashSet::new();
    let mut replies = HashSet::new();
    let mut observations = Vec::new();
    let mut v4_sources = HashSet::new();
    let mut first_v4 = None;
    let mut first_v6 = None;
    let mut enough_v4 = None;

    while !pending.is_empty() || !lookups.is_empty() {
        let mut deadline = stop;
        if let Some(t) = enough_v4 {
            let grace_ms = if has_v6 && first_v6.is_none() {
                120
            } else {
                40
            };
            deadline = deadline.min(t + Duration::from_millis(grace_ms));
        } else if let Some(t) = first_v4 {
            deadline = deadline.min(t + RETRY);
        } else if let Some(t) = first_v6 {
            if !has_v4 || (lookups.is_empty() && pending.iter().all(|p| p.transaction.1.is_ipv6()))
            {
                deadline = deadline.min(t + Duration::from_millis(120));
            }
        }

        let now = Deadline::now();
        if now >= deadline {
            break;
        }
        let mut next = deadline;
        for item in &mut pending {
            let (id, server, sent_at, sent) = &mut item.transaction;
            if replies.contains(server) || item.attempts == 3 {
                continue;
            }
            if item.next <= now {
                let start = Instant::now();
                let req = stun::build_binding_request(*id);
                if mux.send_raw(&req, *server).await.is_ok() && !*sent {
                    *sent_at = start;
                    *sent = true;
                }
                item.attempts += 1;
                item.next = Deadline::now() + RETRY;
            }
            if item.attempts < 3 {
                next = next.min(item.next);
            }
        }

        tokio::select! {
            _ = tokio::time::sleep_until(next) => {}
            Some(addrs) = lookups.next(), if !lookups.is_empty() => {
                // Late answers get their own retry times, even after the original
                // three rounds have completed. Never reset an existing transaction.
                extend(&mut pending, addrs, false);
            }
            packet = stun_rx.recv() => {
                let Some(packet) = packet else { break };
                let Some((id, mapped)) = stun::parse_binding_response(&packet.data) else {continue};
                let Some(item) = pending.iter().find(|p|
                    matches_stun_reply(&p.transaction, id, packet.from, mapped, &replies)
                ) else {continue};
                let (_, server, sent_at, _) = item.transaction;
                let rtt_ms = sent_at.elapsed().as_secs_f64() * 1000.0;
                replies.insert(server);
                record_stun_rtt(server, rtt_ms);
                observations.push(StunObservation { server, mapped, rtt_ms });
                if emitted.insert(mapped) {
                    let kind = if mapped.is_ipv4() {CandidateKind::SrflxV4} else {CandidateKind::PublicV6};
                    let update = TrickleUpdate {
                        candidates: vec![Candidate::new(kind, mapped.to_string())],
                        nat_hint: None, end_of_candidates: false, port_mapping: None,
                    };
                    if tx.send(update).await.is_err() { return NatType::Unknown; }
                }
                let at = Deadline::now();
                if mapped.is_ipv4() {
                    v4_sources.insert(server.ip());
                    first_v4.get_or_insert(at);
                    let single_source = lookups.is_empty() && pending.iter().all(|p|
                        p.transaction.1.is_ipv6() || v4_sources.contains(&p.transaction.1.ip()));
                    if single_source || v4_sources.len() >= 2 ||
                        matches!(classify_nat_type(local_ips, &observations), NatType::Symmetric{..})
                    {
                        enough_v4.get_or_insert(at);
                    }
                } else {
                    first_v6.get_or_insert(at);
                }
            }
        }
    }

    // A successful early exit isn't a timeout for the other servers.
    if Deadline::now() >= stop {
        for item in &pending {
            let (_, srv, _, sent) = item.transaction;
            if sent && !replies.contains(&srv) {
                record_stun_timeout(srv);
            }
        }
    }
    let hint = if pending.iter().any(|p| p.transaction.3) {
        classify_nat_type(local_ips, &observations)
    } else {
        NatType::Unknown
    };
    let _ = tx.send(nat_update(hint, false)).await;
    hint
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::mux::bind_mux_socket;
    use tokio::time::timeout;

    #[test]
    fn session_plans_keep_local_discovery_private_and_do_not_wait_for_dns() {
        for url in ["ws://127.0.0.1:9000", "ws://[::1]/ws", "ws://LOCALHOST/ws"] {
            let plan = StunPlan::registered(url, "");
            assert!(plan.local_only() && plan.ready().is_empty());
            assert!(StunPlan::viewer(url, None).ready().is_empty());
        }
        let url = "wss://signal.example.invalid:9443/ws?redirect=localhost";
        let plan = StunPlan::viewer(url, None);
        assert_eq!(
            plan.hostname.as_deref(),
            Some("signal.example.invalid:3478")
        );
        assert!(!plan.local_only());
        assert!(plan.ready().iter().any(SocketAddr::is_ipv4));
        assert!(plan.ready().iter().any(SocketAddr::is_ipv6));
        let numeric = StunPlan::viewer("wss://[2001:db8::3]:443/ws", None);
        assert!(numeric.hostname.is_none());
        assert!(numeric
            .ready()
            .contains(&"[2001:db8::3]:3478".parse().unwrap()));
        let plan = StunPlan::registered(url, "192.0.2.3:3478");
        assert!(plan.ready().contains(&"192.0.2.3:3480".parse().unwrap()));
        let fake = StunPlan::registered(url, "198.18.0.1:3478");
        assert!(fake.ready().iter().all(|a| !is_vpn_fake_ip(a)));
    }

    #[test]
    fn late_dns_deduplicates_and_never_replaces_the_first_transaction() {
        let mut pending = Vec::new();
        let srv: SocketAddr = "192.0.2.1:3478".parse().unwrap();
        extend(&mut pending, vec![srv], true);
        pending[0].attempts = 3;
        let initial = pending[0].transaction;
        extend(
            &mut pending,
            vec![
                "[::ffff:192.0.2.1]:3478".parse().unwrap(),
                srv,
                "[2001:db8::1]:3478".parse().unwrap(),
            ],
            false,
        );
        assert_eq!(pending.len(), 2);
        assert_eq!(pending[0].transaction, initial);
        assert_eq!(pending[0].attempts, 3);
        assert_eq!(pending[1].attempts, 0);
        assert!(pending[1].next <= Deadline::now());
    }

    async fn answer(sock: &UdpSocket, inbound: &mpsc::Sender<DemuxPacket>, mapped: &str) {
        let mut buf = [0u8; 256];
        let (n, _) = sock.recv_from(&mut buf).await.unwrap();
        let id = stun::parse_binding_request(&buf[..n]).unwrap();
        inbound
            .send(DemuxPacket {
                from: sock.local_addr().unwrap(),
                data: stun::build_binding_response(id, mapped.parse().unwrap()),
            })
            .await
            .unwrap();
    }

    #[tokio::test]
    async fn known_mapping_precedes_slow_lookup_and_late_backup_still_participates() {
        timeout(Duration::from_secs(4), async {
            let (_socket, mux, _) = bind_mux_socket(0).unwrap();
            let first = UdpSocket::bind("127.0.0.1:0").await.unwrap();
            let backup = UdpSocket::bind("127.0.0.1:0").await.unwrap();
            let (release, delayed) = tokio::sync::oneshot::channel::<Vec<SocketAddr>>();
            let (packets, mut inbound) = mpsc::channel(8);
            let (tx, mut updates) = mpsc::channel(8);
            let mut dns = FuturesUnordered::new();
            dns.push(async { delayed.await.unwrap() });
            let started = Deadline::now();
            let gather = gather_stun(
                &mux,
                &mut inbound,
                &[],
                &tx,
                vec![first.local_addr().unwrap()],
                &mut dns,
            );
            let driver = async {
                answer(&first, &packets, "192.0.2.5:31000").await;
                let first_result = updates.recv().await.unwrap();
                assert_eq!(first_result.candidates[0].addr, "192.0.2.5:31000");
                let early = started.elapsed();
                // DNS cannot complete until an actual candidate has reached the consumer.
                release.send(vec![backup.local_addr().unwrap()]).unwrap();
                answer(&backup, &packets, "192.0.2.5:31001").await;
                let next = updates.recv().await.unwrap();
                assert_eq!(next.candidates[0].addr, "192.0.2.5:31001");
                eprintln!(
                    "loopback initial_mapping_us={} second_mapping_us={}",
                    early.as_micros(),
                    started.elapsed().as_micros()
                );
            };
            let (hint, _) = tokio::join!(gather, driver);
            assert!(matches!(hint, NatType::Symmetric { .. }));
        })
        .await
        .expect("known mapping must not await DNS");
    }

    #[tokio::test]
    async fn local_only_empty_plan_finishes_once_with_unknown_nat() {
        let (_socket, mux, channels) = bind_mux_socket(0).unwrap();
        let mut rx = StunPlan::local(None).spawn(mux, channels.stun_rx, Vec::new());
        let mut ended = 0;
        while let Some(msg) = timeout(Duration::from_secs(1), rx.recv()).await.unwrap() {
            assert!(msg.candidates.is_empty() && msg.port_mapping.is_none());
            assert_eq!(msg.nat_hint, Some(NatType::Unknown));
            ended += usize::from(msg.end_of_candidates);
        }
        assert_eq!(ended, 1);
    }

    #[tokio::test]
    async fn closing_consumer_stops_retries_and_releases_channel() {
        let (_socket, mux, _) = bind_mux_socket(0).unwrap();
        let srv = UdpSocket::bind("127.0.0.1:0").await.unwrap();
        let (tx, rx) = mpsc::channel(1);
        let updates = StunPlan::local(Some(srv.local_addr().unwrap())).spawn(mux, rx, Vec::new());
        let mut buf = [0; 48];
        timeout(Duration::from_secs(1), srv.recv_from(&mut buf))
            .await
            .unwrap()
            .unwrap();
        drop(updates);
        timeout(Duration::from_millis(600), tx.closed())
            .await
            .expect("gatherer leaked after consumer closed");
    }
}
