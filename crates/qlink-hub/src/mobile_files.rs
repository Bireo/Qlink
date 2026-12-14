//! Authenticated Mobile File Bridge (HTTP long-poll + bounded in-memory streaming).
//!
//! Enables Desktop (PC) and other Mobile devices owned by the SAME account to browse,
//! upload, download, create folders, and delete files on online Android/iOS devices
//! without requiring mobile devices to host QUIC NAT-holepunch listeners.
//!
//! Security & Hygiene:
//! - Every endpoint requires a valid account Bearer token (`require_account`).
//! - Caller MUST own `target_device_id` (`accounts.devices_for_account(&user.id)`).
//! - Transfers pipe bytes directly through bounded in-memory channels (16 × ~64 KiB)
//!   with zero disk buffering on Hub and strict timeout cleanup.

use axum::{
    body::{Body, Bytes},
    extract::{Path, Query, State},
    http::{header, HeaderMap, StatusCode},
    response::{IntoResponse, Response},
    Json,
};
use futures_util::StreamExt;
use serde::{Deserialize, Serialize};
use std::{
    collections::HashMap,
    io,
    sync::Arc,
    time::Duration,
};
use tokio::sync::{mpsc, oneshot, Mutex, RwLock};

use crate::{now_unix_ms, require_account, HubState};

const MAX_PENDING_CMDS_PER_DEVICE: usize = 16;
const RPC_TIMEOUT_SECS: u64 = 15;
const POLL_HOLD_SECS: u64 = 25;
const TRANSFER_WAIT_SECS: u64 = 25;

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

enum TransferPipe {
    /// Caller downloads FROM mobile: mobile POSTs chunks into `tx`, caller streams `rx`.
    Download {
        owner_account_id: String,
        tx: Mutex<Option<mpsc::Sender<Result<Bytes, io::Error>>>>,
        rx: Mutex<Option<mpsc::Receiver<Result<Bytes, io::Error>>>>,
        ready_tx: Mutex<Option<oneshot::Sender<Option<String>>>>,
        ready_rx: Mutex<Option<oneshot::Receiver<Option<String>>>>,
        created_ms: u64,
    },
    /// Caller uploads TO mobile: caller streams request body into `tx`, mobile GETs `rx`.
    Upload {
        owner_account_id: String,
        tx: Mutex<Option<mpsc::Sender<Result<Bytes, io::Error>>>>,
        rx: Mutex<Option<mpsc::Receiver<Result<Bytes, io::Error>>>>,
        done_tx: Mutex<Option<oneshot::Sender<Result<u64, String>>>>,
        done_rx: Mutex<Option<oneshot::Receiver<Result<u64, String>>>>,
        created_ms: u64,
    },
}

pub struct MobileFileBroker {
    agents: RwLock<HashMap<String, AgentQueue>>,
    pending_rpcs: Mutex<HashMap<String, oneshot::Sender<serde_json::Value>>>,
    transfers: RwLock<HashMap<String, Arc<TransferPipe>>>,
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
            transfers: RwLock::new(HashMap::new()),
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
        self.transfers.write().await.retain(|_, t| {
            let created = match t.as_ref() {
                TransferPipe::Download { created_ms, .. } => *created_ms,
                TransferPipe::Upload { created_ms, .. } => *created_ms,
            };
            now_ms.saturating_sub(created) <= 600_000
        });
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
        self.pending_rpcs.lock().await.insert(req_id.clone(), tx);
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

fn verify_owned_device(state: &HubState, account_id: &str, raw_device_id: &str) -> Result<String, (StatusCode, Json<serde_json::Value>)> {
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
        Ok(Some(cmd)) => (
            StatusCode::OK,
            Json(serde_json::json!({ "cmd": cmd })),
        ),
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
    transfer_id: Option<String>,
    #[serde(default)]
    payload: serde_json::Value,
    #[serde(default)]
    error: Option<String>,
    #[serde(default)]
    bytes: Option<u64>,
}

/// Mobile agent RPC reply / upload completion notification.
pub async fn mobile_files_reply_handler(
    State(state): State<Arc<HubState>>,
    headers: HeaderMap,
    Json(req): Json<ReplyReq>,
) -> impl IntoResponse {
    let user = match require_account(&state, &headers) {
        Ok(u) => u,
        Err(err) => return err,
    };
    if let Some(req_id) = req.req_id.as_deref().filter(|s| !s.is_empty()) {
        if let Some(tx) = state.mobile_files.pending_rpcs.lock().await.remove(req_id) {
            let body = if let Some(err) = req.error {
                serde_json::json!({ "error": err })
            } else {
                req.payload
            };
            let _ = tx.send(body);
        }
        return (StatusCode::OK, Json(serde_json::json!({ "ok": true })));
    }
    if let Some(tid) = req.transfer_id.as_deref().filter(|s| !s.is_empty()) {
        if let Some(pipe) = state.mobile_files.transfers.read().await.get(tid).cloned() {
            match pipe.as_ref() {
                TransferPipe::Download {
                    owner_account_id,
                    ready_tx,
                    ..
                } if owner_account_id == &user.id => {
                    if let Some(tx) = ready_tx.lock().await.take() {
                        let _ = tx.send(req.error);
                    }
                }
                TransferPipe::Upload {
                    owner_account_id,
                    done_tx,
                    ..
                } if owner_account_id == &user.id => {
                    if let Some(tx) = done_tx.lock().await.take() {
                        let res = match req.error {
                            Some(e) => Err(e),
                            None => Ok(req.bytes.unwrap_or(0)),
                        };
                        let _ = tx.send(res);
                    }
                }
                _ => {}
            }
        }
        return (StatusCode::OK, Json(serde_json::json!({ "ok": true })));
    }
    (
        StatusCode::BAD_REQUEST,
        Json(serde_json::json!({ "error": "缺少 req_id 或 transfer_id" })),
    )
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

#[derive(Deserialize)]
pub struct DownloadQuery {
    target_device_id: String,
    path: String,
}

/// Streams a file directly FROM an online mobile device to the caller.
pub async fn mobile_files_download_handler(
    State(state): State<Arc<HubState>>,
    headers: HeaderMap,
    Query(q): Query<DownloadQuery>,
) -> Response {
    let user = match require_account(&state, &headers) {
        Ok(u) => u,
        Err(err) => return err.into_response(),
    };
    let canonical = match verify_owned_device(&state, &user.id, &q.target_device_id) {
        Ok(id) => id,
        Err(err) => return err.into_response(),
    };
    let transfer_id = random_id();
    let (tx, rx) = mpsc::channel::<Result<Bytes, io::Error>>(16);
    let (ready_tx, ready_rx) = oneshot::channel::<Option<String>>();
    let pipe = Arc::new(TransferPipe::Download {
        owner_account_id: user.id.clone(),
        tx: Mutex::new(Some(tx)),
        rx: Mutex::new(Some(rx)),
        ready_tx: Mutex::new(Some(ready_tx)),
        ready_rx: Mutex::new(Some(ready_rx)),
        created_ms: now_unix_ms(),
    });
    state
        .mobile_files
        .transfers
        .write()
        .await
        .insert(transfer_id.clone(), pipe.clone());

    let cmd = MobileFileCmd {
        req_id: transfer_id.clone(),
        op: "push_file".to_string(),
        path: Some(q.path.clone()),
        dir: None,
        name: None,
        transfer_id: Some(transfer_id.clone()),
        size: None,
    };
    if let Err((code, msg)) = state.mobile_files.dispatch_cmd(&user.id, &canonical, cmd).await {
        state.mobile_files.transfers.write().await.remove(&transfer_id);
        return (code, Json(serde_json::json!({ "error": msg }))).into_response();
    }

    let ready_rx = match pipe.as_ref() {
        TransferPipe::Download { ready_rx, .. } => ready_rx.lock().await.take(),
        _ => None,
    };
    if let Some(rrx) = ready_rx {
        match tokio::time::timeout(Duration::from_secs(TRANSFER_WAIT_SECS), rrx).await {
            Ok(Ok(Some(err_msg))) => {
                state.mobile_files.transfers.write().await.remove(&transfer_id);
                return (
                    StatusCode::BAD_REQUEST,
                    Json(serde_json::json!({ "error": err_msg })),
                )
                    .into_response();
            }
            Ok(Ok(None)) => {}
            _ => {
                state.mobile_files.transfers.write().await.remove(&transfer_id);
                return (
                    StatusCode::GATEWAY_TIMEOUT,
                    Json(serde_json::json!({ "error": "等待手机发送文件超时" })),
                )
                    .into_response();
            }
        }
    }

    let rx = match pipe.as_ref() {
        TransferPipe::Download { rx, .. } => rx.lock().await.take(),
        _ => None,
    };
    let Some(rx) = rx else {
        state.mobile_files.transfers.write().await.remove(&transfer_id);
        return (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(serde_json::json!({ "error": "下载流不可用" })),
        )
            .into_response();
    };
    let cleanup_state = state.clone();
    let tid_clean = transfer_id.clone();
    let stream = async_stream_from_rx(rx, move || {
        let st = cleanup_state.clone();
        let tid = tid_clean.clone();
        tokio::spawn(async move {
            st.mobile_files.transfers.write().await.remove(&tid);
        });
    });
    let file_name = q
        .path
        .rsplit(['/', '\\'])
        .next()
        .filter(|s| !s.is_empty())
        .unwrap_or("download.bin");
    Response::builder()
        .status(StatusCode::OK)
        .header(header::CONTENT_TYPE, "application/octet-stream")
        .header(
            header::CONTENT_DISPOSITION,
            format!("attachment; filename=\"{}\"", file_name.replace('"', "_")),
        )
        .body(Body::from_stream(stream))
        .unwrap_or_else(|_| StatusCode::INTERNAL_SERVER_ERROR.into_response())
}

#[derive(Deserialize)]
pub struct UploadQuery {
    target_device_id: String,
    #[serde(default)]
    dir: String,
    name: String,
}

/// Streams a file directly TO an online mobile device from the caller.
pub async fn mobile_files_upload_handler(
    State(state): State<Arc<HubState>>,
    headers: HeaderMap,
    Query(q): Query<UploadQuery>,
    body: Body,
) -> impl IntoResponse {
    let user = match require_account(&state, &headers) {
        Ok(u) => u,
        Err(err) => return err,
    };
    let canonical = match verify_owned_device(&state, &user.id, &q.target_device_id) {
        Ok(id) => id,
        Err(err) => return err,
    };
    let safe_name = q.name.trim().replace(['/', '\\'], "_");
    if safe_name.is_empty() || safe_name == "." || safe_name == ".." {
        return (
            StatusCode::BAD_REQUEST,
            Json(serde_json::json!({ "error": "无效文件名" })),
        );
    }
    let content_len = headers
        .get(header::CONTENT_LENGTH)
        .and_then(|v| v.to_str().ok())
        .and_then(|s| s.parse::<u64>().ok());

    let transfer_id = random_id();
    let (tx, rx) = mpsc::channel::<Result<Bytes, io::Error>>(16);
    let (done_tx, done_rx) = oneshot::channel::<Result<u64, String>>();
    let pipe = Arc::new(TransferPipe::Upload {
        owner_account_id: user.id.clone(),
        tx: Mutex::new(Some(tx)),
        rx: Mutex::new(Some(rx)),
        done_tx: Mutex::new(Some(done_tx)),
        done_rx: Mutex::new(Some(done_rx)),
        created_ms: now_unix_ms(),
    });
    state
        .mobile_files
        .transfers
        .write()
        .await
        .insert(transfer_id.clone(), pipe.clone());

    let cmd = MobileFileCmd {
        req_id: transfer_id.clone(),
        op: "pull_file".to_string(),
        path: None,
        dir: Some(q.dir.clone()),
        name: Some(safe_name),
        transfer_id: Some(transfer_id.clone()),
        size: content_len,
    };
    if let Err((code, msg)) = state.mobile_files.dispatch_cmd(&user.id, &canonical, cmd).await {
        state.mobile_files.transfers.write().await.remove(&transfer_id);
        return (code, Json(serde_json::json!({ "error": msg })));
    }

    let tx = match pipe.as_ref() {
        TransferPipe::Upload { tx, .. } => tx.lock().await.take(),
        _ => None,
    };
    let done_rx = match pipe.as_ref() {
        TransferPipe::Upload { done_rx, .. } => done_rx.lock().await.take(),
        _ => None,
    };
    if let Some(tx) = tx {
        let mut data_stream = body.into_data_stream();
        while let Some(chunk) = data_stream.next().await {
            match chunk {
                Ok(b) => {
                    if tx.send(Ok(b)).await.is_err() {
                        break;
                    }
                }
                Err(e) => {
                    let _ = tx.send(Err(io::Error::new(io::ErrorKind::Other, e.to_string()))).await;
                    break;
                }
            }
        }
        drop(tx);
    }

    let result = match done_rx {
        Some(drx) => match tokio::time::timeout(Duration::from_secs(TRANSFER_WAIT_SECS), drx).await {
            Ok(Ok(Ok(bytes))) => (StatusCode::OK, Json(serde_json::json!({ "ok": true, "bytes": bytes }))),
            Ok(Ok(Err(e))) => (StatusCode::BAD_REQUEST, Json(serde_json::json!({ "error": e }))),
            _ => (
                StatusCode::GATEWAY_TIMEOUT,
                Json(serde_json::json!({ "error": "等待手机保存文件超时" })),
            ),
        },
        None => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(serde_json::json!({ "error": "上传通道异常" })),
        ),
    };
    state.mobile_files.transfers.write().await.remove(&transfer_id);
    result
}

/// Mobile agent POSTs file bytes into an active Download transfer.
pub async fn mobile_files_transfer_push_handler(
    State(state): State<Arc<HubState>>,
    headers: HeaderMap,
    Path(transfer_id): Path<String>,
    body: Body,
) -> impl IntoResponse {
    let user = match require_account(&state, &headers) {
        Ok(u) => u,
        Err(err) => return err,
    };
    let Some(pipe) = state.mobile_files.transfers.read().await.get(&transfer_id).cloned() else {
        return (
            StatusCode::NOT_FOUND,
            Json(serde_json::json!({ "error": "传输会话不存在或已过期" })),
        );
    };
    let (tx, ready_tx) = match pipe.as_ref() {
        TransferPipe::Download {
            owner_account_id,
            tx,
            ready_tx,
            ..
        } => {
            if owner_account_id != &user.id {
                return (
                    StatusCode::FORBIDDEN,
                    Json(serde_json::json!({ "error": "无权写入该传输会话" })),
                );
            }
            (tx.lock().await.take(), ready_tx.lock().await.take())
        }
        _ => {
            return (
                StatusCode::BAD_REQUEST,
                Json(serde_json::json!({ "error": "传输方向不匹配" })),
            )
        }
    };
    if let Some(rtx) = ready_tx {
        let _ = rtx.send(None);
    }
    let Some(tx) = tx else {
        return (
            StatusCode::CONFLICT,
            Json(serde_json::json!({ "error": "传输流已被占用" })),
        );
    };
    let mut total: u64 = 0;
    let mut stream = body.into_data_stream();
    while let Some(chunk) = stream.next().await {
        match chunk {
            Ok(b) => {
                total = total.saturating_add(b.len() as u64);
                if tx.send(Ok(b)).await.is_err() {
                    break;
                }
            }
            Err(e) => {
                let _ = tx.send(Err(io::Error::new(io::ErrorKind::Other, e.to_string()))).await;
                break;
            }
        }
    }
    drop(tx);
    (StatusCode::OK, Json(serde_json::json!({ "ok": true, "bytes": total })))
}

/// Mobile agent GETs file bytes from an active Upload transfer.
pub async fn mobile_files_transfer_pull_handler(
    State(state): State<Arc<HubState>>,
    headers: HeaderMap,
    Path(transfer_id): Path<String>,
) -> Response {
    let user = match require_account(&state, &headers) {
        Ok(u) => u,
        Err(err) => return err.into_response(),
    };
    let Some(pipe) = state.mobile_files.transfers.read().await.get(&transfer_id).cloned() else {
        return (
            StatusCode::NOT_FOUND,
            Json(serde_json::json!({ "error": "传输会话不存在或已过期" })),
        )
            .into_response();
    };
    let rx = match pipe.as_ref() {
        TransferPipe::Upload {
            owner_account_id,
            rx,
            ..
        } => {
            if owner_account_id != &user.id {
                return (
                    StatusCode::FORBIDDEN,
                    Json(serde_json::json!({ "error": "无权读取该传输会话" })),
                )
                    .into_response();
            }
            rx.lock().await.take()
        }
        _ => {
            return (
                StatusCode::BAD_REQUEST,
                Json(serde_json::json!({ "error": "传输方向不匹配" })),
            )
                .into_response()
        }
    };
    let Some(rx) = rx else {
        return (
            StatusCode::CONFLICT,
            Json(serde_json::json!({ "error": "传输流已被占用" })),
        )
            .into_response();
    };
    let stream = async_stream_from_rx(rx, || {});
    Response::builder()
        .status(StatusCode::OK)
        .header(header::CONTENT_TYPE, "application/octet-stream")
        .body(Body::from_stream(stream))
        .unwrap_or_else(|_| StatusCode::INTERNAL_SERVER_ERROR.into_response())
}

struct RxStream<F: FnOnce() + Send + Unpin> {
    rx: mpsc::Receiver<Result<Bytes, io::Error>>,
    on_done: Option<F>,
}

impl<F: FnOnce() + Send + Unpin> futures_util::Stream for RxStream<F> {
    type Item = Result<Bytes, io::Error>;

    fn poll_next(
        mut self: std::pin::Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
    ) -> std::task::Poll<Option<Self::Item>> {
        match self.rx.poll_recv(cx) {
            std::task::Poll::Ready(Some(item)) => std::task::Poll::Ready(Some(item)),
            std::task::Poll::Ready(None) => {
                if let Some(f) = self.on_done.take() {
                    f();
                }
                std::task::Poll::Ready(None)
            }
            std::task::Poll::Pending => std::task::Poll::Pending,
        }
    }
}

impl<F: FnOnce() + Send + Unpin> Drop for RxStream<F> {
    fn drop(&mut self) {
        if let Some(f) = self.on_done.take() {
            f();
        }
    }
}

fn async_stream_from_rx<F: FnOnce() + Send + Unpin>(
    rx: mpsc::Receiver<Result<Bytes, io::Error>>,
    on_done: F,
) -> RxStream<F> {
    RxStream {
        rx,
        on_done: Some(on_done),
    }
}
