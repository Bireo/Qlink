//! One bounded, anonymous lifecycle per remote-control request, including retries.
use qlink_net::{
    diag::{ConnectTelemetryOutbox, ConnectTelemetryReport},
    mux::{MuxHandle, PhysicalTarget},
};
use std::{
    path::Path,
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

/// Keep one guard alive across all transport reconnects for a single user request.
pub struct ViewerConnectAttempt(MutexState);

type MutexState = Arc<Mutex<AttemptState>>;

#[derive(Clone)]
pub(crate) struct Observation {
    state: MutexState,
    transport: u64,
}

struct AttemptState {
    outbox: Option<Arc<ConnectTelemetryOutbox>>,
    runtime: Option<tokio::runtime::Handle>,
    start: Instant,
    report: ConnectTelemetryReport,
    transport: u64,
    transport_ready: bool,
    transport_auth: Option<bool>,
    direct_since: Option<(u64, Instant, u64, u64)>,
    next_seq: u32,
    observed_30s: bool,
    closed: bool,
}

impl ViewerConnectAttempt {
    pub fn new(hub: &str, cellular: bool, forced: bool, data_dir: Option<&Path>) -> Self {
        Self::start(hub, cellular, forced, false, data_dir)
    }

    pub(crate) fn start(
        hub: &str,
        cellular: bool,
        forced: bool,
        tools: bool,
        data_dir: Option<&Path>,
    ) -> Self {
        let mut state = AttemptState {
            outbox: if tools { None } else { ConnectTelemetryOutbox::open(hub, data_dir) },
            runtime: tokio::runtime::Handle::try_current().ok(),
            start: Instant::now(),
            report: ConnectTelemetryReport {
                attempt_id: hex::encode(rand::random::<[u8; 16]>()),
                platform: std::env::consts::OS.into(),
                local_nat: "Unknown".into(),
                remote_nat: "Unknown".into(),
                mode: if forced { "force_relay" } else { "fast" }.into(),
                cellular,
                fail_reason: Some("interrupted".into()),
                ..Default::default()
            },
            transport: 0,
            transport_ready: false,
            transport_auth: None,
            direct_since: None,
            next_seq: 0,
            observed_30s: false,
            closed: tools,
        };
        // Save a conservative outcome before any network work so process death
        // still leaves a denominator sample to replay on the next launch.
        let pending = state.prepare_emit(false);
        state.report.fail_reason = Some("cancelled".into());
        let attempt = Self(Arc::new(Mutex::new(state)));
        AttemptState::dispatch_emit(pending);
        attempt
    }

    pub(crate) fn transport(&self) -> Observation {
        let mut state = self.0.lock().unwrap_or_else(|e| e.into_inner());
        state.transport += 1;
        state.transport_ready = false;
        state.transport_auth = None;
        state.direct_since = None;
        Observation { state: self.0.clone(), transport: state.transport }
    }

    pub(crate) fn failure(&self, reason: &'static str) {
        let mut state = self.0.lock().unwrap_or_else(|e| e.into_inner());
        if !state.report.success {
            state.report.fail_reason = Some(reason.into());
        }
    }
}

impl Drop for ViewerConnectAttempt {
    fn drop(&mut self) {
        let pending = {
            let mut state = self.0.lock().unwrap_or_else(|e| e.into_inner());
            if !state.report.success {
                state.report.total_ms = state.elapsed_ms();
            }
            state.prepare_emit(true)
        };
        AttemptState::dispatch_emit(pending);
    }
}

type PendingEmit = (
    Arc<ConnectTelemetryOutbox>,
    Option<tokio::runtime::Handle>,
    ConnectTelemetryReport,
);

impl Observation {
    fn with_current(&self, update: impl FnOnce(&mut AttemptState) -> Option<PendingEmit>) {
        let pending = {
            let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
            if !state.closed && self.transport == state.transport {
                update(&mut state)
            } else {
                None
            }
        };
        AttemptState::dispatch_emit(pending);
    }

    pub(crate) fn connected(&self, report: ConnectTelemetryReport) {
        self.with_current(|state| {
            if !state.report.success {
                state.report.local_nat = report.local_nat;
                state.report.remote_nat = report.remote_nat;
                state.report.mode = report.mode;
                state.report.initial_route = report.initial_route;
                state.report.signaling_ms = report.signaling_ms;
                state.report.race_ms = report.race_ms;
                state.report.quic_ms = report.quic_ms;
                state.report.fail_reason = Some("auth_incomplete".into());
            }
            state.report.final_route = report.final_route;
            state.report.path_epoch = 0;
            state.report.promoted_to_p2p |= report.promoted_to_p2p;
            state.report.cf_fallback_to_aliyun |= report.cf_fallback_to_aliyun;
            state.transport_ready = true;
            state.record_auth()
        });
    }

    pub(crate) fn auth(&self, accepted: bool) {
        self.with_current(|state| {
            state.transport_auth = Some(accepted);
            state.record_auth()
        });
    }

    pub(crate) fn promoted(&self, route: &str, epoch: u64) {
        self.with_current(|state| {
            state.report.promoted_to_p2p = true;
            state.report.final_route = route.into();
            state.report.path_epoch = epoch;
            // Emit immediately so promotions (including post-30s handoff re-promotions)
            // are reported promptly even if the process exits abnormally later.
            state.prepare_emit(false)
        });
    }

    pub(crate) fn observe(&self, mux: &MuxHandle, conn: &quinn::Connection) {
        self.with_current(|state| state.observe(mux, conn));
    }
}

impl AttemptState {
    fn elapsed_ms(&self) -> u32 {
        self.start.elapsed().as_millis().min(u32::MAX as u128) as u32
    }

    fn prepare_emit(&mut self, is_final: bool) -> Option<PendingEmit> {
        if self.closed {
            return None;
        }
        self.next_seq = self.next_seq.saturating_add(1);
        self.report.event_seq = self.next_seq;
        self.report.is_final = Some(is_final);
        self.report.observation_ms = self.elapsed_ms();
        if is_final {
            self.closed = true;
        }
        self.outbox
            .as_ref()
            .map(|outbox| (outbox.clone(), self.runtime.clone(), self.report.clone()))
    }

    fn dispatch_emit(pending: Option<PendingEmit>) {
        if let Some((outbox, runtime, report)) = pending {
            // A desktop session may be dropped by the UI thread outside Tokio.
            let _runtime = runtime.as_ref().map(tokio::runtime::Handle::enter);
            outbox.enqueue(report);
        }
    }

    fn record_auth(&mut self) -> Option<PendingEmit> {
        if !self.transport_ready || self.report.success {
            return None;
        }
        match self.transport_auth {
            Some(true) => {
                self.report.total_ms = self.elapsed_ms();
                self.report.authorized = true;
                self.report.success = true;
                self.report.fail_reason = None;
                self.prepare_emit(false)
            }
            Some(false) => {
                self.report.fail_reason = Some("rejected".into());
                None
            }
            None => None,
        }
    }

    fn observe(&mut self, mux: &MuxHandle, conn: &quinn::Connection) -> Option<PendingEmit> {
        if !self.report.authorized { return None; }
        let Some(alias) = mux.alias_snapshot() else { return None; };
        let epoch = mux.path_epoch();
        self.report.path_epoch = epoch;
        let direct = matches!(alias.active, PhysicalTarget::Direct(_));
        self.report.final_route = match alias.active {
            PhysicalTarget::Direct(std::net::SocketAddr::V4(v))
                if v.ip().is_private() || v.ip().is_loopback() => "lan",
            PhysicalTarget::Direct(a) if a.is_ipv6() => "ipv6",
            PhysicalTarget::Direct(_) => "ipv4_p2p",
            PhysicalTarget::UdpRelay(_) => "aliyun_udp",
            PhysicalTarget::MasqueRelay => "masque_h3",
            PhysicalTarget::WsRelay if self.report.initial_route == "cf_ws" => "cf_ws",
            PhysicalTarget::WsRelay => "aliyun_ws",
        }.into();
        let now = Instant::now();
        let authorized_live = self.transport_auth == Some(true) && conn.close_reason().is_none();
        let live = direct && authorized_live
            && alias.last_quic_rx_at.elapsed() < Duration::from_secs(2)
            && now >= alias.rescue_guard_until;
        let mut stable = false;
        if live {
            let stats = conn.stats();
            let (rx, tx) = (stats.udp_rx.datagrams, stats.udp_tx.datagrams);
            match self.direct_since {
                Some((e, since, prev_rx, prev_tx)) if e == epoch => {
                    stable = since.elapsed() >= Duration::from_secs(2) && rx > prev_rx && tx > prev_tx;
                }
                _ => self.direct_since = Some((epoch, now, rx, tx)),
            }
        } else {
            self.direct_since = None;
        }
        if !self.observed_30s && self.start.elapsed() >= Duration::from_secs(30) {
            self.observed_30s = true;
            self.report.stable_direct_30s = authorized_live.then_some(stable);
            // Keep attempt open past the 30s snapshot so subsequent handoffs & re-promotions still emit.
            return self.prepare_emit(false);
        }
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn telemetry_transport_establishment_alone_is_a_failed_authorization() {
        let attempt = ViewerConnectAttempt::new("", false, false, None);
        let transport = attempt.transport();
        transport.connected(ConnectTelemetryReport { success: true, ..Default::default() });
        {
            let state = attempt.0.lock().unwrap();
            assert!(!state.report.success);
            assert_eq!(state.report.fail_reason.as_deref(), Some("auth_incomplete"));
        }
        transport.auth(false);
        let state = attempt.0.lock().unwrap();
        assert!(!state.report.authorized);
        assert_eq!(state.report.fail_reason.as_deref(), Some("rejected"));
    }

    #[test]
    fn telemetry_reconnect_shares_attempt_id_and_ignores_previous_transport_callbacks() {
        let attempt = ViewerConnectAttempt::new("", true, false, None);
        let first = attempt.transport();
        let attempt_id = attempt.0.lock().unwrap().report.attempt_id.clone();
        let second = attempt.transport();
        second.connected(ConnectTelemetryReport::default());
        first.auth(true);
        assert!(!attempt.0.lock().unwrap().report.success);
        second.auth(true);
        let third = attempt.transport();
        third.auth(false);
        third.connected(ConnectTelemetryReport::default());
        let state = attempt.0.lock().unwrap();
        assert_eq!(state.report.attempt_id, attempt_id);
        assert_eq!(state.report.event_seq, 2);
        assert!(state.report.authorized && state.report.success);
        assert!(state.report.fail_reason.is_none());
    }

    #[test]
    fn telemetry_promotion_emits_monotonically_and_continues_after_30s_snapshot() {
        let attempt = ViewerConnectAttempt::new("", false, false, None);
        let obs = attempt.transport();
        obs.connected(ConnectTelemetryReport {
            initial_route: "cf_ws".into(),
            final_route: "cf_ws".into(),
            ..Default::default()
        });
        obs.auth(true);
        {
            let state = attempt.0.lock().unwrap();
            assert_eq!(state.report.event_seq, 2);
            assert_eq!(state.report.is_final, Some(false));
        }

        obs.promoted("ipv4_p2p", 1);
        {
            let state = attempt.0.lock().unwrap();
            assert_eq!(state.report.event_seq, 3);
            assert_eq!(state.report.is_final, Some(false));
            assert!(state.report.promoted_to_p2p);
            assert_eq!(state.report.final_route, "ipv4_p2p");
            assert_eq!(state.report.path_epoch, 1);
        }

        // Simulate 30s observation completion; attempt MUST stay open for post-30s re-promotion.
        {
            let pending = {
                let mut state = attempt.0.lock().unwrap();
                state.observed_30s = true;
                state.report.stable_direct_30s = Some(true);
                let p = state.prepare_emit(false);
                assert!(!state.closed);
                assert_eq!(state.report.event_seq, 4);
                p
            };
            AttemptState::dispatch_emit(pending);
        }

        obs.promoted("ipv6", 2);
        {
            let state = attempt.0.lock().unwrap();
            assert_eq!(state.report.event_seq, 5);
            assert_eq!(state.report.is_final, Some(false));
            assert_eq!(state.report.final_route, "ipv6");
            assert_eq!(state.report.path_epoch, 2);
            assert_eq!(state.report.stable_direct_30s, Some(true));
        }
    }
}
