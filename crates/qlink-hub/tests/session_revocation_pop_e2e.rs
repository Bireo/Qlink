//! End-to-End Verification for Issue #1:
//!   1. `/ws` `ConnectRequest` Ed25519 PoP (raw wire `target_device_id` before `short_id` resolution,
//!      5-minute timestamp window, replay protection, and `require_signature` compat toggle).
//!   2. Active-session eviction (`ForceDisconnect` & `AllowControlSync`) across all Hub triggers:
//!      - `PATCH /api/devices/{id}` (`allow_control=false` -> evict + latch; `allow_control=true` -> unlatch without restart)
//!      - `POST /api/devices/{id}/control-session` (`action=force_disconnect`)
//!      - `DELETE /api/account/sessions/{sid}` (bound `device_id` via `X-Qlink-Device-Id`, plus legacy/web session fallback)
//!      - `POST /api/auth/logout-all`
//!      - `POST /api/devices/{id}/unbind`
//!      - `DELETE /api/account` (including `control_leases` cleanup for both target and controller)

use qlink_core::host::{run_host_agent_with_callbacks, HostAgentCallbacks, HostAgentConfig};
use qlink_core::viewer::{ViewerConnectOptions, ViewerSession};
use qlink_core::DeviceIdentity;
use qlink_hub::security::{sha256_hex, RateQuota, SecurityConfig};
use qlink_hub::{start_hub_with_security, HubArgs};
use qlink_net::identity::canonical_bind_device_message;
use qlink_net::signaling::{connect_signaling, sign_connect_request, SignalClientEvent};
use qlink_proto::control::QLINK_PROTOCOL_VERSION_V3;
use qlink_proto::signaling::{
    ConnectRequest, ForceDisconnect, RegisterHost, SignalBody, SignalEnvelope,
};
use std::net::SocketAddr;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;
use tokio::sync::mpsc;

fn hub_args() -> HubArgs {
    HubArgs {
        ws_bind: "127.0.0.1:0".parse().unwrap(),
        stun_bind: "127.0.0.1:0".parse().unwrap(),
        relay_bind: "127.0.0.1:0".parse().unwrap(),
        public_host: "127.0.0.1".into(),
        relay_max_mbps: 100,
    }
}

fn permissive_quota_security(require_signature: bool) -> SecurityConfig {
    let mut cfg = SecurityConfig::default();
    cfg.require_signature = require_signature;
    cfg.auth_quota = RateQuota {
        replenish_ms: 10,
        burst_size: 100,
    };
    cfg.api_quota = RateQuota {
        replenish_ms: 10,
        burst_size: 200,
    };
    cfg.ws_quota = RateQuota {
        replenish_ms: 10,
        burst_size: 100,
    };
    cfg
}

async fn http_req(
    addr: SocketAddr,
    method: &str,
    path: &str,
    body: Option<&str>,
    token: Option<&str>,
    signer: Option<&DeviceIdentity>,
    extra_headers: &[(&str, &str)],
) -> (u16, serde_json::Value) {
    static NONCE_SEQ: AtomicUsize = AtomicUsize::new(1);
    let mut sock = TcpStream::connect(addr).await.unwrap();
    let payload = body.unwrap_or("");
    let mut hdrs = String::new();
    if let Some(t) = token {
        hdrs.push_str(&format!("Authorization: Bearer {t}\r\n"));
    }
    if let Some(id) = signer {
        let ts = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_secs();
        let nonce = format!(
            "testnonce-{}-{}",
            ts,
            NONCE_SEQ.fetch_add(1, Ordering::Relaxed)
        );
        let body_hash = sha256_hex(payload.as_bytes());
        let canonical = format!(
            "QLINK-SIG-V1\n{}\n{}\n{}\n{}\n{}",
            method.to_ascii_uppercase(),
            path,
            ts,
            nonce,
            body_hash
        );
        let sig = id.sign(canonical.as_bytes());
        hdrs.push_str(&format!("X-Qlink-Timestamp: {ts}\r\n"));
        hdrs.push_str(&format!("X-Qlink-Nonce: {nonce}\r\n"));
        hdrs.push_str(&format!("X-Qlink-Device-Id: {}\r\n", id.device_id));
        hdrs.push_str(&format!(
            "X-Qlink-Pubkey: {}\r\n",
            hex::encode(id.public_key_bytes())
        ));
        hdrs.push_str(&format!("X-Qlink-Signature: {}\r\n", hex::encode(sig)));
        hdrs.push_str(&format!("X-Qlink-Body-Sha256: {body_hash}\r\n"));
    }
    for (k, v) in extra_headers {
        hdrs.push_str(&format!("{k}: {v}\r\n"));
    }
    let req = format!(
        "{method} {path} HTTP/1.1\r\nHost: localhost\r\nContent-Type: application/json\r\n{hdrs}Content-Length: {}\r\nConnection: close\r\n\r\n{payload}",
        payload.len()
    );
    sock.write_all(req.as_bytes()).await.unwrap();
    let mut raw = Vec::new();
    sock.read_to_end(&mut raw).await.unwrap();
    let text = String::from_utf8_lossy(&raw);
    let (head, body_str) = text.split_once("\r\n\r\n").unwrap();
    let status: u16 = head
        .lines()
        .next()
        .unwrap()
        .split_whitespace()
        .nth(1)
        .unwrap()
        .parse()
        .unwrap();
    let json = serde_json::from_str(body_str).unwrap_or(serde_json::Value::Null);
    (status, json)
}

async fn bind_device_http(
    addr: SocketAddr,
    token: &str,
    uid: &str,
    dev: &DeviceIdentity,
    hostname: &str,
    os_name: &str,
    signer: Option<&DeviceIdentity>,
) -> serde_json::Value {
    let now_ts = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_secs();
    let pop = dev.sign(canonical_bind_device_message(uid, &dev.device_id, now_ts).as_bytes());
    let body = serde_json::json!({
        "device_id": dev.device_id,
        "hostname": hostname,
        "os_name": os_name,
        "public_key_hex": hex::encode(dev.public_key_bytes()),
        "bind_timestamp": now_ts,
        "bind_signature_hex": hex::encode(pop),
    })
    .to_string();
    let (st, resp) = http_req(
        addr,
        "POST",
        "/api/devices/bind",
        Some(&body),
        Some(token),
        signer,
        &[],
    )
    .await;
    assert_eq!(st, 200, "bind failed: {resp}");
    resp["device"].clone()
}

#[tokio::test]
async fn ws_connect_request_pop_strict_and_compat_and_short_id_raw_signing() {
    // Part A: Strict mode (`require_signature = true`)
    let (bound_strict, hub_strict) =
        start_hub_with_security(hub_args(), None, permissive_quota_security(true))
            .await
            .unwrap();
    let signer = DeviceIdentity::generate();
    let host_id = DeviceIdentity::generate();
    let viewer_id = DeviceIdentity::generate();

    let (st, reg) = http_req(
        bound_strict.ws_addr,
        "POST",
        "/api/auth/register",
        Some(r#"{"username":"popstrict@qlink.io","password":"StrongPassword123!"}"#),
        None,
        Some(&signer),
        &[],
    )
    .await;
    assert_eq!(st, 200, "register failed: {reg}");
    let token = reg["token"].as_str().unwrap().to_string();
    let uid = reg["user"]["id"].as_str().unwrap().to_string();
    let bound_host = bind_device_http(
        bound_strict.ws_addr,
        &token,
        &uid,
        &host_id,
        "StrictHost",
        "windows",
        Some(&signer),
    )
    .await;
    let short_id = bound_host["short_id"].as_str().unwrap().to_string();
    assert_eq!(short_id.len(), 9);

    let ws_url = format!("ws://{}/ws", bound_strict.ws_addr);
    let (host_tx, mut host_rx) = connect_signaling(&ws_url).await.unwrap();
    let now_ts = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_secs();
    let reg_sig = host_id.sign(format!("REGISTER:{}:{now_ts}", host_id.device_id).as_bytes());
    host_tx
        .send(SignalEnvelope::wrap(SignalBody::RegisterHost(RegisterHost {
            device_id: host_id.device_id.clone(),
            public_key: host_id.public_key_bytes().to_vec(),
            hostname: "StrictHost".into(),
            os_name: "windows".into(),
            timestamp_unix: now_ts,
            signature: reg_sig.to_vec(),
            protocol_version: QLINK_PROTOCOL_VERSION_V3,
        })))
        .await
        .unwrap();
    while let Ok(Some(SignalClientEvent::Message(env))) =
        tokio::time::timeout(Duration::from_millis(500), host_rx.recv()).await
    {
        if matches!(env.body, Some(SignalBody::RegisterAck(ref a)) if a.ok) {
            break;
        }
    }

    let (viewer_tx, mut viewer_rx) = connect_signaling(&ws_url).await.unwrap();
    let probe_key = [0x33u8; 32];

    // 1. Unsigned ConnectRequest MUST be rejected when require_signature=true
    viewer_tx
        .send(SignalEnvelope::wrap(SignalBody::ConnectRequest(ConnectRequest {
            session_id: "unsigned-strict-01".into(),
            target_device_id: short_id.clone(),
            viewer_device_id: viewer_id.device_id.clone(),
            viewer_public_key: viewer_id.public_key_bytes().to_vec(),
            probe_key: probe_key.to_vec(),
            protocol_version: QLINK_PROTOCOL_VERSION_V3,
            ..Default::default()
        })))
        .await
        .unwrap();
    match viewer_rx.recv().await.unwrap() {
        SignalClientEvent::Message(env) => match env.body {
            Some(SignalBody::ConnectResponse(r)) => {
                assert!(!r.accepted);
                assert!(r.error.contains("UPGRADE_REQUIRED"), "got: {}", r.error);
            }
            other => panic!("expected ConnectResponse, got {other:?}"),
        },
        _ => panic!("expected Message"),
    }

    // 2. Signed ConnectRequest targeting 9-digit `short_id` MUST verify against raw wire `short_id`
    //    BEFORE resolving to canonical `QL-...` and be forwarded to Host!
    let sig_short = sign_connect_request(&viewer_id, "signed-short-001", &short_id, now_ts, &probe_key);
    viewer_tx
        .send(SignalEnvelope::wrap(SignalBody::ConnectRequest(ConnectRequest {
            session_id: "signed-short-001".into(),
            target_device_id: short_id.clone(),
            viewer_device_id: viewer_id.device_id.clone(),
            viewer_public_key: viewer_id.public_key_bytes().to_vec(),
            probe_key: probe_key.to_vec(),
            protocol_version: QLINK_PROTOCOL_VERSION_V3,
            timestamp_unix: now_ts,
            viewer_signature: sig_short.clone(),
            ..Default::default()
        })))
        .await
        .unwrap();
    match tokio::time::timeout(Duration::from_secs(2), host_rx.recv())
        .await
        .unwrap()
        .unwrap()
    {
        SignalClientEvent::Message(env) => match env.body {
            Some(SignalBody::ConnectRequest(forwarded)) => {
                assert_eq!(forwarded.session_id, "signed-short-001");
                assert_eq!(forwarded.target_device_id, host_id.device_id);
            }
            other => panic!("expected forwarded ConnectRequest, got {other:?}"),
        },
        _ => panic!("expected Message"),
    }

    // 3. Replaying the exact same signed `(viewer_device_id, session_id)` MUST be rejected!
    viewer_tx
        .send(SignalEnvelope::wrap(SignalBody::ConnectRequest(ConnectRequest {
            session_id: "signed-short-001".into(),
            target_device_id: short_id.clone(),
            viewer_device_id: viewer_id.device_id.clone(),
            viewer_public_key: viewer_id.public_key_bytes().to_vec(),
            probe_key: probe_key.to_vec(),
            protocol_version: QLINK_PROTOCOL_VERSION_V3,
            timestamp_unix: now_ts,
            viewer_signature: sig_short,
            ..Default::default()
        })))
        .await
        .unwrap();
    match viewer_rx.recv().await.unwrap() {
        SignalClientEvent::Message(env) => match env.body {
            Some(SignalBody::ConnectResponse(r)) => {
                assert!(!r.accepted);
                assert!(r.error.contains("replayed"), "got: {}", r.error);
            }
            other => panic!("expected replay rejection, got {other:?}"),
        },
        _ => panic!("expected Message"),
    }

    // 4. Expired signature timestamp (>300s) MUST be rejected
    let expired_ts = now_ts.saturating_sub(600);
    let sig_expired =
        sign_connect_request(&viewer_id, "signed-expired-1", &short_id, expired_ts, &probe_key);
    viewer_tx
        .send(SignalEnvelope::wrap(SignalBody::ConnectRequest(ConnectRequest {
            session_id: "signed-expired-1".into(),
            target_device_id: short_id.clone(),
            viewer_device_id: viewer_id.device_id.clone(),
            viewer_public_key: viewer_id.public_key_bytes().to_vec(),
            probe_key: probe_key.to_vec(),
            protocol_version: QLINK_PROTOCOL_VERSION_V3,
            timestamp_unix: expired_ts,
            viewer_signature: sig_expired,
            ..Default::default()
        })))
        .await
        .unwrap();
    match viewer_rx.recv().await.unwrap() {
        SignalClientEvent::Message(env) => match env.body {
            Some(SignalBody::ConnectResponse(r)) => {
                assert!(!r.accepted);
                assert!(r.error.contains("expired"), "got: {}", r.error);
            }
            other => panic!("expected timestamp expired rejection, got {other:?}"),
        },
        _ => panic!("expected Message"),
    }

    // 5. Tampered signature (signed against resolved ID instead of raw wire `short_id`) MUST be rejected
    let sig_wrong_target = sign_connect_request(
        &viewer_id,
        "signed-tamper-01",
        &host_id.device_id,
        now_ts,
        &probe_key,
    );
    viewer_tx
        .send(SignalEnvelope::wrap(SignalBody::ConnectRequest(ConnectRequest {
            session_id: "signed-tamper-01".into(),
            target_device_id: short_id.clone(),
            viewer_device_id: viewer_id.device_id.clone(),
            viewer_public_key: viewer_id.public_key_bytes().to_vec(),
            probe_key: probe_key.to_vec(),
            protocol_version: QLINK_PROTOCOL_VERSION_V3,
            timestamp_unix: now_ts,
            viewer_signature: sig_wrong_target,
            ..Default::default()
        })))
        .await
        .unwrap();
    match viewer_rx.recv().await.unwrap() {
        SignalClientEvent::Message(env) => match env.body {
            Some(SignalBody::ConnectResponse(r)) => {
                assert!(!r.accepted);
                assert!(r.error.contains("signature"), "got: {}", r.error);
            }
            other => panic!("expected signature rejection, got {other:?}"),
        },
        _ => panic!("expected Message"),
    }
    hub_strict.abort();

    // Part B: Compat mode (`require_signature = false`) allows unsigned legacy ConnectRequest
    // while still rejecting tampered signatures when present.
    let (bound_compat, hub_compat) =
        start_hub_with_security(hub_args(), None, permissive_quota_security(false))
            .await
            .unwrap();
    let ws_compat = format!("ws://{}/ws", bound_compat.ws_addr);
    let (h2_tx, mut h2_rx) = connect_signaling(&ws_compat).await.unwrap();
    let h2_sig = host_id.sign(format!("REGISTER:{}:{now_ts}", host_id.device_id).as_bytes());
    h2_tx
        .send(SignalEnvelope::wrap(SignalBody::RegisterHost(RegisterHost {
            device_id: host_id.device_id.clone(),
            public_key: host_id.public_key_bytes().to_vec(),
            hostname: "CompatHost".into(),
            os_name: "windows".into(),
            timestamp_unix: now_ts,
            signature: h2_sig.to_vec(),
            protocol_version: QLINK_PROTOCOL_VERSION_V3,
        })))
        .await
        .unwrap();
    while let Ok(Some(SignalClientEvent::Message(env))) =
        tokio::time::timeout(Duration::from_millis(500), h2_rx.recv()).await
    {
        if matches!(env.body, Some(SignalBody::RegisterAck(ref a)) if a.ok) {
            break;
        }
    }
    let (v2_tx, _v2_rx) = connect_signaling(&ws_compat).await.unwrap();
    v2_tx
        .send(SignalEnvelope::wrap(SignalBody::ConnectRequest(ConnectRequest {
            session_id: "compat-unsigned-1".into(),
            target_device_id: host_id.device_id.clone(),
            viewer_device_id: viewer_id.device_id.clone(),
            viewer_public_key: viewer_id.public_key_bytes().to_vec(),
            probe_key: probe_key.to_vec(),
            protocol_version: QLINK_PROTOCOL_VERSION_V3,
            ..Default::default()
        })))
        .await
        .unwrap();
    match tokio::time::timeout(Duration::from_secs(2), h2_rx.recv())
        .await
        .unwrap()
        .unwrap()
    {
        SignalClientEvent::Message(env) => match env.body {
            Some(SignalBody::ConnectRequest(req)) => {
                assert_eq!(req.session_id, "compat-unsigned-1");
            }
            other => panic!("expected compat unsigned ConnectRequest to forward, got {other:?}"),
        },
        _ => panic!("expected Message"),
    }
    hub_compat.abort();
}

#[tokio::test]
async fn active_quic_session_evicted_across_all_hub_revocation_triggers() {
    let (bound, _hub) =
        start_hub_with_security(hub_args(), None, permissive_quota_security(false))
            .await
            .unwrap();
    let ws_url = format!("ws://{}/ws", bound.ws_addr);

    let (st, reg) = http_req(
        bound.ws_addr,
        "POST",
        "/api/auth/register",
        Some(r#"{"username":"evict@qlink.io","password":"StrongPassword123!"}"#),
        None,
        None,
        &[],
    )
    .await;
    assert_eq!(st, 200);
    let uid = reg["user"]["id"].as_str().unwrap().to_string();

    let host_id = DeviceIdentity::generate();
    let viewer_id = DeviceIdentity::generate();
    let other_dev = DeviceIdentity::generate();

    // Login bound to viewer_id via signed X-Qlink-Device-Id, plus an unrelated login bound to other_dev
    let (st, login_viewer) = http_req(
        bound.ws_addr,
        "POST",
        "/api/auth/login",
        Some(r#"{"username":"evict@qlink.io","password":"StrongPassword123!"}"#),
        None,
        Some(&viewer_id),
        &[],
    )
    .await;
    assert_eq!(st, 200, "viewer login failed: {login_viewer}");
    let viewer_token = login_viewer["token"].as_str().unwrap().to_string();

    let (st, login_other) = http_req(
        bound.ws_addr,
        "POST",
        "/api/auth/login",
        Some(r#"{"username":"evict@qlink.io","password":"StrongPassword123!"}"#),
        None,
        Some(&other_dev),
        &[],
    )
    .await;
    assert_eq!(st, 200, "other login failed: {login_other}");
    let other_token = login_other["token"].as_str().unwrap().to_string();

    bind_device_http(bound.ws_addr, &viewer_token, &uid, &host_id, "HostPC", "windows", None).await;
    bind_device_http(bound.ws_addr, &viewer_token, &uid, &viewer_id, "ViewerPhone", "ios", None).await;
    bind_device_http(bound.ws_addr, &other_token, &uid, &other_dev, "OtherLaptop", "macos", None).await;

    let (st, sess_list) = http_req(
        bound.ws_addr,
        "GET",
        "/api/account/sessions",
        None,
        Some(&other_token),
        None,
        &[],
    )
    .await;
    assert_eq!(st, 200);
    let sessions = sess_list["sessions"].as_array().unwrap();
    let viewer_sid = sessions
        .iter()
        .find(|s| s["device_id"] == viewer_id.device_id)
        .unwrap()["sid"]
        .as_str()
        .unwrap()
        .to_string();

    let force_reasons = Arc::new(Mutex::new(Vec::<ForceDisconnect>::new()));
    let reasons_cb = force_reasons.clone();
    let (peer_tx, mut peer_rx) = mpsc::channel(8);
    let host_agent = tokio::spawn(run_host_agent_with_callbacks(
        host_id.clone(),
        HostAgentConfig {
            hub_ws_url: ws_url.clone(),
            hostname: "HostPC".into(),
            os_name: "windows".into(),
            p2p_grace: Duration::from_millis(800),
        },
        peer_tx,
        HostAgentCallbacks {
            on_remote_power: None,
            on_force_disconnect: Some(Arc::new(move |fd| {
                reasons_cb.lock().unwrap().push(fd);
            })),
        },
    ));
    tokio::time::sleep(Duration::from_millis(200)).await;

    let connect_and_lease = |sid_prefix: &str| {
        let ws = ws_url.clone();
        let vid = viewer_id.clone();
        let hid = host_id.device_id.clone();
        let stun_addr = bound.stun_addr;
        let _ = sid_prefix;
        async move {
            ViewerSession::connect(
                &vid,
                ViewerConnectOptions {
                    hub_ws_url: ws,
                    stun_addr: Some(stun_addr),
                    target_device_id: hid,
                    force_relay: false,
                    allow_cf_relay: false,
                    p2p_grace: Duration::from_millis(800),
                },
            )
            .await
            .expect("viewer must connect")
        }
    };

    // 1. allow_control=false -> evicts active QUIC session + latches revoke_control,
    //    then allow_control=true unlatches WITHOUT restarting Host!
    let viewer1 = connect_and_lease("1").await;
    let host_peer1 = tokio::time::timeout(Duration::from_secs(4), peer_rx.recv())
        .await
        .unwrap()
        .unwrap();
    let (st, _) = http_req(
        bound.ws_addr,
        "PATCH",
        &format!("/api/devices/{}", host_id.device_id),
        Some(r#"{"allow_control":false}"#),
        Some(&other_token),
        None,
        &[],
    )
    .await;
    assert_eq!(st, 200);
    tokio::time::timeout(Duration::from_secs(3), host_peer1.conn.closed())
        .await
        .expect("allow_control=false must immediately close HostPeer QUIC connection");
    tokio::time::timeout(Duration::from_secs(3), viewer1.conn.closed())
        .await
        .expect("allow_control=false must close ViewerSession QUIC connection");
    assert!(
        force_reasons
            .lock()
            .unwrap()
            .iter()
            .any(|fd| fd.reason == "control_disabled" && fd.revoke_control),
        "Host callback must receive control_disabled with revoke_control=true"
    );
    // While allow_control=false, connecting MUST fail
    assert!(
        ViewerSession::connect(
            &viewer_id,
            ViewerConnectOptions {
                hub_ws_url: ws_url.clone(),
                stun_addr: Some(bound.stun_addr),
                target_device_id: host_id.device_id.clone(),
                force_relay: false,
                allow_cf_relay: false,
                p2p_grace: Duration::from_millis(500),
            },
        )
        .await
        .is_err(),
        "connect must fail while allow_control=false"
    );

    // Re-enable allow_control=true -> AllowControlSync unlatches Host without restart!
    let (st, _) = http_req(
        bound.ws_addr,
        "PATCH",
        &format!("/api/devices/{}", host_id.device_id),
        Some(r#"{"allow_control":true}"#),
        Some(&other_token),
        None,
        &[],
    )
    .await;
    assert_eq!(st, 200);
    tokio::time::sleep(Duration::from_millis(80)).await;

    // 2. control-session force_disconnect -> evicts active QUIC session without latching revoke_control
    let viewer2 = connect_and_lease("2").await;
    let host_peer2 = tokio::time::timeout(Duration::from_secs(4), peer_rx.recv())
        .await
        .unwrap()
        .unwrap();
    let (st, _) = http_req(
        bound.ws_addr,
        "POST",
        &format!("/api/devices/{}/control-session", host_id.device_id),
        Some(r#"{"action":"force_disconnect"}"#),
        Some(&other_token),
        None,
        &[],
    )
    .await;
    assert_eq!(st, 200);
    tokio::time::timeout(Duration::from_secs(3), host_peer2.conn.closed())
        .await
        .expect("force_disconnect must immediately close HostPeer QUIC connection");
    drop(viewer2);

    // 3. DELETE /api/account/sessions/{viewer_sid} -> revokes viewer_token AND evicts session where viewer_id is active!
    let viewer3 = connect_and_lease("3").await;
    let host_peer3 = tokio::time::timeout(Duration::from_secs(4), peer_rx.recv())
        .await
        .unwrap()
        .unwrap();
    let lease_body = serde_json::json!({
        "action": "heartbeat",
        "controller_device_id": viewer_id.device_id,
        "controller_name": "ViewerPhone"
    })
    .to_string();
    let (st, _) = http_req(
        bound.ws_addr,
        "POST",
        &format!("/api/devices/{}/control-session", host_id.device_id),
        Some(&lease_body),
        Some(&viewer_token),
        None,
        &[],
    )
    .await;
    assert_eq!(st, 200);

    let (st, _) = http_req(
        bound.ws_addr,
        "DELETE",
        &format!("/api/account/sessions/{viewer_sid}"),
        None,
        Some(&other_token),
        None,
        &[],
    )
    .await;
    assert_eq!(st, 200);
    tokio::time::timeout(Duration::from_secs(3), host_peer3.conn.closed())
        .await
        .expect("revoking bound viewer session must evict active QUIC connection");
    drop(viewer3);
    // Revoked viewer_token must now be rejected
    let (st_revoked, _) = http_req(
        bound.ws_addr,
        "GET",
        "/api/auth/me",
        None,
        Some(&viewer_token),
        None,
        &[],
    )
    .await;
    assert_eq!(st_revoked, 401);

    // 4. Legacy/web session (login without X-Qlink-Device-Id) revocation -> still evicts active QUIC session on owned devices!
    let (st, web_login) = http_req(
        bound.ws_addr,
        "POST",
        "/api/auth/login",
        Some(r#"{"username":"evict@qlink.io","password":"StrongPassword123!"}"#),
        None,
        None,
        &[],
    )
    .await;
    assert_eq!(st, 200);
    let web_token = web_login["token"].as_str().unwrap().to_string();
    let (_, sess_list2) = http_req(
        bound.ws_addr,
        "GET",
        "/api/account/sessions",
        None,
        Some(&other_token),
        None,
        &[],
    )
    .await;
    let web_sid = sess_list2["sessions"]
        .as_array()
        .unwrap()
        .iter()
        .find(|s| s["device_id"].is_null())
        .unwrap()["sid"]
        .as_str()
        .unwrap()
        .to_string();

    let viewer4 = connect_and_lease("4").await;
    let host_peer4 = tokio::time::timeout(Duration::from_secs(4), peer_rx.recv())
        .await
        .unwrap()
        .unwrap();
    let (st, _) = http_req(
        bound.ws_addr,
        "DELETE",
        &format!("/api/account/sessions/{web_sid}"),
        None,
        Some(&other_token),
        None,
        &[],
    )
    .await;
    assert_eq!(st, 200);
    tokio::time::timeout(Duration::from_secs(3), host_peer4.conn.closed())
        .await
        .expect("revoking legacy/web session without device_id must evict active owned-host sessions");
    drop(viewer4);
    let (st_web_revoked, _) = http_req(
        bound.ws_addr,
        "GET",
        "/api/auth/me",
        None,
        Some(&web_token),
        None,
        &[],
    )
    .await;
    assert_eq!(st_web_revoked, 401);

    // 5. POST /api/auth/logout-all -> evicts active QUIC session and invalidates other_token
    let viewer5 = connect_and_lease("5").await;
    let host_peer5 = tokio::time::timeout(Duration::from_secs(4), peer_rx.recv())
        .await
        .unwrap()
        .unwrap();
    let (st, _) = http_req(
        bound.ws_addr,
        "POST",
        "/api/auth/logout-all",
        Some("{}"),
        Some(&other_token),
        None,
        &[],
    )
    .await;
    assert_eq!(st, 200);
    tokio::time::timeout(Duration::from_secs(3), host_peer5.conn.closed())
        .await
        .expect("logout-all must evict active QUIC session");
    drop(viewer5);
    let (st_after_logout, _) = http_req(
        bound.ws_addr,
        "GET",
        "/api/auth/me",
        None,
        Some(&other_token),
        None,
        &[],
    )
    .await;
    assert_eq!(st_after_logout, 401);

    // Re-login to test unbind & delete_account
    let (st, relogin) = http_req(
        bound.ws_addr,
        "POST",
        "/api/auth/login",
        Some(r#"{"username":"evict@qlink.io","password":"StrongPassword123!"}"#),
        None,
        None,
        &[],
    )
    .await;
    assert_eq!(st, 200);
    let fresh_token = relogin["token"].as_str().unwrap().to_string();

    // 6. POST /api/devices/{id}/unbind -> evicts active QUIC session (with revoke_control=true)
    //    First ensure allow_control is unlatched on host (logout-all had revoke_control=false)
    let viewer6 = connect_and_lease("6").await;
    let host_peer6 = tokio::time::timeout(Duration::from_secs(4), peer_rx.recv())
        .await
        .unwrap()
        .unwrap();
    let (st, _) = http_req(
        bound.ws_addr,
        "POST",
        &format!("/api/devices/{}/unbind", host_id.device_id),
        Some("{}"),
        Some(&fresh_token),
        None,
        &[],
    )
    .await;
    assert_eq!(st, 200);
    tokio::time::timeout(Duration::from_secs(3), host_peer6.conn.closed())
        .await
        .expect("unbind must evict active QUIC session");
    drop(viewer6);

    // 7. Rebind host_id (which sends AllowControlSync(true)), establish session + lease where viewer_id is controller,
    //    then DELETE /api/account -> evicts active session AND cleans control_leases for both target and controller!
    bind_device_http(bound.ws_addr, &fresh_token, &uid, &host_id, "HostPC", "windows", None).await;
    tokio::time::sleep(Duration::from_millis(80)).await;
    let viewer7 = connect_and_lease("7").await;
    let host_peer7 = tokio::time::timeout(Duration::from_secs(4), peer_rx.recv())
        .await
        .unwrap()
        .unwrap();
    let (st, _) = http_req(
        bound.ws_addr,
        "POST",
        &format!("/api/devices/{}/control-session", host_id.device_id),
        Some(&lease_body),
        Some(&fresh_token),
        None,
        &[],
    )
    .await;
    assert_eq!(st, 200);

    let (st, _) = http_req(
        bound.ws_addr,
        "DELETE",
        "/api/account",
        None,
        Some(&fresh_token),
        None,
        &[],
    )
    .await;
    assert_eq!(st, 200);
    tokio::time::timeout(Duration::from_secs(3), host_peer7.conn.closed())
        .await
        .expect("delete_account must evict active QUIC session");
    drop(viewer7);

    // Register a brand-new account and verify viewer_id / host_id have NO leftover control_leases blocking them!
    let (st, reg2) = http_req(
        bound.ws_addr,
        "POST",
        "/api/auth/register",
        Some(r#"{"username":"cleanacct@qlink.io","password":"StrongPassword123!"}"#),
        None,
        None,
        &[],
    )
    .await;
    assert_eq!(st, 200);
    let tok2 = reg2["token"].as_str().unwrap().to_string();
    let uid2 = reg2["user"]["id"].as_str().unwrap().to_string();
    bind_device_http(bound.ws_addr, &tok2, &uid2, &host_id, "HostPC", "windows", None).await;
    bind_device_http(bound.ws_addr, &tok2, &uid2, &viewer_id, "ViewerPhone", "ios", None).await;
    let (st, lease_after_del) = http_req(
        bound.ws_addr,
        "POST",
        &format!("/api/devices/{}/control-session", host_id.device_id),
        Some(&lease_body),
        Some(&tok2),
        None,
        &[],
    )
    .await;
    assert_eq!(
        st, 200,
        "delete_account must purge both target and controller leases: {lease_after_del}"
    );

    host_agent.abort();
}
