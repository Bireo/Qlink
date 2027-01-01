//! Authenticated Mobile File Control-Plane Bridge (HTTP long-poll RPC for list/mkdir/delete).
//!
//! File content upload/download is strictly P2P QUIC (Aliyun HTTP transfer endpoints return 410 Gone).
//!
//! Security & Hygiene:
//! - Every endpoint requires a valid account Bearer token (`require_account`).
//! - Caller MUST own `target_device_id` (`accounts.devices_for_account(&user.id)`).
//! - Pending RPC replies are bound to `owner_account_id` and body-limited to 128 KiB.

use axum::{
    extract::{Query, State},
    http::{HeaderMap, StatusCode},
    response::IntoResponse,
    Json,
};
use serde::{Deserialize, Serialize};
use std::{collections::HashMap, sync::Arc, time::Duration};
use tokio::sync::{mpsc, oneshot, Mutex, RwLock};

use crate::{now_unix_ms, require_account, HubState};

const MAX_PENDING_CMDS_PER_DEVICE: usize = 16;
const RPC_TIMEOUT_SECS: u64 = 15;
const POLL_HOLD_SECS: u64 = 25;

#[derive(Clone, Debug, Serialize)]
pub struct MobileFileCmd {
    pub req_id: String,
    pub op: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub path: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub dir: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub transfer_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub size: Option<u64>,
}

struct AgentQueue {
    owner_account_id: String,
    tx: mpsc::Sender<MobileFileCmd>,
    rx: Arc<Mutex<mpsc::Receiver<MobileFileCmd>>>,
    last_poll_ms: u64,
}

pub struct MobileFileBroker {
    agents: RwLock<HashMap<String, AgentQueue>>,
    pending_rpcs: Mutex<HashMap<String, (String, oneshot::Sender<serde_json::Value>)>>,
}

impl Default for MobileFileBroker {
    fn default() -> Self {
        Self::new()
    }
}

impl MobileFileBroker {
    pub fn new() -> Self {
        Self {
            agents: RwLock::new(HashMap::new()),
            pending_rpcs: Mutex::new(HashMap::new()),
        }
    }

    pub async fn is_agent_online(&self, device_id: &str, now_ms: u64) -> bool {
        self.agents
            .read()
            .await
            .get(device_id)
            .is_some_and(|a| now_ms.saturating_sub(a.last_poll_ms) <= 65_000)
    }

    pub async fn prune_stale(&self, now_ms: u64) {
        self.agents
            .write()
            .await
            .retain(|_, a| now_ms.saturating_sub(a.last_poll_ms) <= 90_000);
    }

    async fn get_or_create_agent_rx(
        &self,
        owner_account_id: &str,
        device_id: &str,
    ) -> Arc<Mutex<mpsc::Receiver<MobileFileCmd>>> {
        let now = now_unix_ms();
        let mut agents = self.agents.write().await;
        if let Some(existing) = agents.get_mut(device_id) {
            if existing.owner_account_id == owner_account_id {
                existing.last_poll_ms = now;
                return existing.rx.clone();
            }
        }
        let (tx, rx) = mpsc::channel(MAX_PENDING_CMDS_PER_DEVICE);
        let rx_arc = Arc::new(Mutex::new(rx));
        agents.insert(
            device_id.to_string(),
            AgentQueue {
                owner_account_id: owner_account_id.to_string(),
                tx,
                rx: rx_arc.clone(),
                last_poll_ms: now,
            },
        );
        rx_arc
    }

    async fn dispatch_cmd(
        &self,
        owner_account_id: &str,
        device_id: &str,
        cmd: MobileFileCmd,
    ) -> Result<(), (StatusCode, String)> {
        let tx = {
            let agents = self.agents.read().await;
            let Some(slot) = agents.get(device_id) else {
                return Err((
                    StatusCode::SERVICE_UNAVAILABLE,
                    "手机未在前台在线，请先在手机上打开 Qlink".to_string(),
                ));
            };
            if slot.owner_account_id != owner_account_id {
                return Err((StatusCode::FORBIDDEN, "无权访问该设备文件".to_string()));
            }
            if now_unix_ms().saturating_sub(slot.last_poll_ms) > 70_000 {
                return Err((
                    StatusCode::SERVICE_UNAVAILABLE,
                    "手机文件通道暂未连接，请确认手机端 Qlink 在前台运行".to_string(),
                ));
            }
            slot.tx.clone()
        };
        tx.send(cmd).await.map_err(|_| {
            (
                StatusCode::SERVICE_UNAVAILABLE,
                "手机文件通道已断开，请重试".to_string(),
            )
        })
    }

    async fn call_rpc(
        &self,
        owner_account_id: &str,
        device_id: &str,
        op: &str,
        path: Option<String>,
    ) -> Result<serde_json::Value, (StatusCode, String)> {
        let req_id = random_id();
        let (tx, rx) = oneshot::channel();
        self.pending_rpcs
            .lock()
            .await
            .insert(req_id.clone(), (owner_account_id.to_string(), tx));
        let cmd = MobileFileCmd {
            req_id: req_id.clone(),
            op: op.to_string(),
            path,
            dir: None,
            name: None,
            transfer_id: None,
            size: None,
        };
        if let Err(err) = self.dispatch_cmd(owner_account_id, device_id, cmd).await {
            self.pending_rpcs.lock().await.remove(&req_id);
            return Err(err);
        }
        match tokio::time::timeout(Duration::from_secs(RPC_TIMEOUT_SECS), rx).await {
            Ok(Ok(val)) => Ok(val),
            Ok(Err(_)) => Err((StatusCode::BAD_GATEWAY, "手机端未返回文件结果".to_string())),
            Err(_) => {
                self.pending_rpcs.lock().await.remove(&req_id);
                Err((
                    StatusCode::GATEWAY_TIMEOUT,
                    "读取手机文件超时，请确认手机端 Qlink 保持在前台".to_string(),
                ))
            }
        }
    }
}

fn random_id() -> String {
    use rand::RngCore;
    let mut buf = [0u8; 12];
    rand::thread_rng().fill_bytes(&mut buf);
    hex::encode(buf)
}

fn verify_owned_device(
    state: &HubState,
    account_id: &str,
    raw_device_id: &str,
) -> Result<String, (StatusCode, Json<serde_json::Value>)> {
    let canonical = state.accounts.resolve_device_id(raw_device_id.trim());
    let owned = state
        .accounts
        .devices_for_account(account_id)
        .into_iter()
        .any(|d| d.device_id == canonical);
    if !owned {
        return Err((
            StatusCode::FORBIDDEN,
            Json(serde_json::json!({ "error": "设备不存在或不属于当前账号" })),
        ));
    }
    Ok(canonical)
}

#[derive(Deserialize)]
pub struct PollQuery {
    device_id: String,
}

/// Mobile agent long-poll endpoint: holds up to 25s waiting for file commands & keeps mobile online!
pub async fn mobile_files_poll_handler(
    State(state): State<Arc<HubState>>,
    headers: HeaderMap,
    Query(q): Query<PollQuery>,
) -> impl IntoResponse {
    let user = match require_account(&state, &headers) {
        Ok(u) => u,
        Err(err) => return err,
    };
    let canonical = match verify_owned_device(&state, &user.id, &q.device_id) {
        Ok(id) => id,
        Err(err) => return err,
    };
    state
        .mobile_presence
        .write()
        .await
        .insert(canonical.clone(), now_unix_ms());
    let rx_arc = state
        .mobile_files
        .get_or_create_agent_rx(&user.id, &canonical)
        .await;
    let mut rx = rx_arc.lock().await;
    match tokio::time::timeout(Duration::from_secs(POLL_HOLD_SECS), rx.recv()).await {
        Ok(Some(cmd)) => (StatusCode::OK, Json(serde_json::json!({ "cmd": cmd }))),
        _ => {
            state
                .mobile_presence
                .write()
                .await
                .insert(canonical.clone(), now_unix_ms());
            if let Some(slot) = state.mobile_files.agents.write().await.get_mut(&canonical) {
                slot.last_poll_ms = now_unix_ms();
            }
            (StatusCode::OK, Json(serde_json::json!({ "cmd": null })))
        }
    }
}

#[derive(Deserialize)]
pub struct ReplyReq {
    req_id: Option<String>,
    #[serde(default)]
    payload: serde_json::Value,
    #[serde(default)]
    error: Option<String>,
}

/// Mobile agent RPC reply notification (account-scoped to the pending RPC owner).
pub async fn mobile_files_reply_handler(
    State(state): State<Arc<HubState>>,
    headers: HeaderMap,
    Json(req): Json<ReplyReq>,
) -> impl IntoResponse {
    let user = match require_account(&state, &headers) {
        Ok(u) => u,
        Err(err) => return err,
    };
    let Some(req_id) = req.req_id.as_deref().filter(|s| !s.is_empty()) else {
        return (
            StatusCode::BAD_REQUEST,
            Json(serde_json::json!({ "error": "缺少 req_id" })),
        );
    };
    let mut pending = state.mobile_files.pending_rpcs.lock().await;
    if let Some((owner_account_id, _)) = pending.get(req_id) {
        if owner_account_id != &user.id {
            return (
                StatusCode::FORBIDDEN,
                Json(serde_json::json!({ "error": "无权回复该文件请求" })),
            );
        }
        if let Some((_, tx)) = pending.remove(req_id) {
            let body = if let Some(err) = req.error {
                serde_json::json!({ "error": err })
            } else {
                req.payload
            };
            let _ = tx.send(body);
        }
    }
    (StatusCode::OK, Json(serde_json::json!({ "ok": true })))
}

#[derive(Deserialize)]
pub struct MobileFileRpcReq {
    target_device_id: String,
    #[serde(default)]
    path: String,
}

pub async fn mobile_files_list_handler(
    State(state): State<Arc<HubState>>,
    headers: HeaderMap,
    Json(req): Json<MobileFileRpcReq>,
) -> impl IntoResponse {
    handle_simple_rpc(state, headers, req, "list").await
}

pub async fn mobile_files_mkdir_handler(
    State(state): State<Arc<HubState>>,
    headers: HeaderMap,
    Json(req): Json<MobileFileRpcReq>,
) -> impl IntoResponse {
    handle_simple_rpc(state, headers, req, "mkdir").await
}

pub async fn mobile_files_delete_handler(
    State(state): State<Arc<HubState>>,
    headers: HeaderMap,
    Json(req): Json<MobileFileRpcReq>,
) -> impl IntoResponse {
    handle_simple_rpc(state, headers, req, "delete").await
}

async fn handle_simple_rpc(
    state: Arc<HubState>,
    headers: HeaderMap,
    req: MobileFileRpcReq,
    op: &str,
) -> (StatusCode, Json<serde_json::Value>) {
    let user = match require_account(&state, &headers) {
        Ok(u) => u,
        Err(err) => return err,
    };
    let canonical = match verify_owned_device(&state, &user.id, &req.target_device_id) {
        Ok(id) => id,
        Err(err) => return err,
    };
    match state
        .mobile_files
        .call_rpc(&user.id, &canonical, op, Some(req.path))
        .await
    {
        Ok(val) => {
            if val.get("error").and_then(|v| v.as_str()).is_some() {
                (StatusCode::BAD_REQUEST, Json(val))
            } else {
                (StatusCode::OK, Json(val))
            }
        }
        Err((code, msg)) => (code, Json(serde_json::json!({ "error": msg }))),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::accounts::AccountStore;
    use crate::otp::{OtpGatewayConfig, OtpStore};
    use crate::security::{SecurityConfig, SecurityState};
    use crate::{ConnectTelemetryStore, ShardedRelayMap};
    use axum::http::header::AUTHORIZATION;
    use std::sync::atomic::AtomicU64;

    fn test_state() -> Arc<HubState> {
        let mut sec = SecurityConfig::default();
        sec.ip_allowlist.insert("127.0.0.1".parse().unwrap());
        Arc::new(HubState {
            hosts: RwLock::new(HashMap::new()),
            mobile_presence: RwLock::new(HashMap::new()),
            mobile_files: MobileFileBroker::new(),
            pending_sessions: RwLock::new(HashMap::new()),
            ws_relay_tunnels: RwLock::new(HashMap::new()),
            relay_sessions: ShardedRelayMap::new(),
            control_leases: RwLock::new(HashMap::new()),
            control_nudges: RwLock::new(HashMap::new()),
            nudge_cooldowns: RwLock::new(HashMap::new()),
            power_cooldowns: RwLock::new(HashMap::new()),
            connect_req_replays: RwLock::new(HashMap::new()),
            qr_sessions: RwLock::new(HashMap::new()),
            otp_store: Arc::new(OtpStore::new()),
            otp_gateways: Arc::new(OtpGatewayConfig::from_env()),
            accounts: Arc::new(AccountStore::open(None).unwrap()),
            security: Arc::new(SecurityState::new(sec, None)),
            public_stun_addr: String::new(),
            public_stun_secondary_addr: String::new(),
            public_relay_udp_addr: String::new(),
            public_masque_addr: String::new(),
            public_masque_pin: None,
            cf_relay_ws_url: String::new(),
            cf_relay_hmac_secret: String::new(),
            telemetry: ConnectTelemetryStore::new(None),
            relay_max_bytes_per_sec: 0,
            assist_max_bytes_per_sec: 0,
            global_relay_max_bytes_per_sec: 0,
            bgp_assist_enabled: true,
            global_bucket_200ms: AtomicU64::new(0),
            global_bucket_bytes: AtomicU64::new(0),
            qad_global_bucket_200ms: AtomicU64::new(0),
            qad_global_bucket_bytes: AtomicU64::new(0),
            relay_bytes_total: AtomicU64::new(0),
            assist_bytes_total: AtomicU64::new(0),
        })
    }

    #[tokio::test]
    async fn mobile_files_reply_rejects_cross_account_with_403_and_preserves_pending_rpc() {
        let state = test_state();
        let (owner_tok, owner) = state
            .accounts
            .register("alice@example.com", "Password123!", None)
            .unwrap();
        let (attacker_tok, _attacker) = state
            .accounts
            .register("mallory@example.com", "Password123!", None)
            .unwrap();

        let (tx, rx) = oneshot::channel();
        state
            .mobile_files
            .pending_rpcs
            .lock()
            .await
            .insert("rpc-123".to_string(), (owner.id.clone(), tx));

        // Attacker tries to hijack rpc-123 -> 403 Forbidden and pending RPC stays intact.
        let mut attacker_headers = HeaderMap::new();
        attacker_headers.insert(
            AUTHORIZATION,
            format!("Bearer {attacker_tok}").parse().unwrap(),
        );
        let resp_bad = mobile_files_reply_handler(
            State(state.clone()),
            attacker_headers,
            Json(ReplyReq {
                req_id: Some("rpc-123".to_string()),
                payload: serde_json::json!({ "files": ["poisoned"] }),
                error: None,
            }),
        )
        .await
        .into_response();
        assert_eq!(resp_bad.status(), StatusCode::FORBIDDEN);
        assert!(state.mobile_files.pending_rpcs.lock().await.contains_key("rpc-123"));

        // Owner replies cleanly -> 200 OK and delivers payload.
        let mut owner_headers = HeaderMap::new();
        owner_headers.insert(AUTHORIZATION, format!("Bearer {owner_tok}").parse().unwrap());
        let resp_ok = mobile_files_reply_handler(
            State(state.clone()),
            owner_headers,
            Json(ReplyReq {
                req_id: Some("rpc-123".to_string()),
                payload: serde_json::json!({ "files": ["photo.jpg"] }),
                error: None,
            }),
        )
        .await
        .into_response();
        assert_eq!(resp_ok.status(), StatusCode::OK);
        assert_eq!(rx.await.unwrap(), serde_json::json!({ "files": ["photo.jpg"] }));
    }
}
