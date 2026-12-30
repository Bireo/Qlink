//! End-to-End verification of Qlink Account System & Same-Account Multi-Device Discovery:
//!   1. Registers an account via Hub HTTP REST API (`/api/auth/register`)
//!   2. Logs in on a second client (`/api/auth/login`)
//!   3. Binds a Windows Host + an iPhone Viewer to the SAME account (`/api/devices/bind`)
//!   4. Brings the Windows Host online via WebSocket (`/ws`) and verifies `/api/devices/mine`
//!      immediately reflects `online = true`
//!   5. Connects Viewer -> Host and verifies `host_peer.same_account == true` (zero-friction trust!)

use qlink_core::host::{run_host_agent, HostAgentConfig};
use qlink_core::viewer::{ViewerConnectOptions, ViewerSession};
use qlink_core::DeviceIdentity;
use qlink_hub::{start_hub_with_store, HubArgs};
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;
use tokio::sync::mpsc;

async fn http_json(
    addr: std::net::SocketAddr,
    method: &str,
    path: &str,
    body: Option<&str>,
    token: Option<&str>,
) -> (u16, serde_json::Value) {
    let mut sock = TcpStream::connect(addr).await.unwrap();
    let payload = body.unwrap_or("");
    let auth_hdr = token
        .map(|t| format!("Authorization: Bearer {t}\r\n"))
        .unwrap_or_default();
    let req = format!(
        "{method} {path} HTTP/1.1\r\nHost: localhost\r\nContent-Type: application/json\r\n{auth_hdr}Content-Length: {}\r\nConnection: close\r\n\r\n{payload}",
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

#[tokio::test]
async fn e2e_account_login_device_binding_and_same_account_zero_friction_control() {
    let (bound, _hub) = start_hub_with_store(
        HubArgs {
            ws_bind: "127.0.0.1:0".parse().unwrap(),
            stun_bind: "127.0.0.1:0".parse().unwrap(),
            relay_bind: "127.0.0.1:0".parse().unwrap(),
            public_host: "127.0.0.1".into(),
            relay_max_mbps: 100,
        },
        None,
    )
    .await
    .unwrap();

    // 1. Register account
    let (st, reg) = http_json(
        bound.ws_addr,
        "POST",
        "/api/auth/register",
        Some(r#"{"username":"owner@qlink.io","password":"password123","display_name":"Owner"}"#),
        None,
    )
    .await;
    assert_eq!(st, 200, "register failed: {reg}");
    let token = reg["token"].as_str().unwrap().to_string();

    // 2. Login from second device
    let (st, login) = http_json(
        bound.ws_addr,
        "POST",
        "/api/auth/login",
        Some(r#"{"username":"owner@qlink.io","password":"password123"}"#),
        None,
    )
    .await;
    assert_eq!(st, 200, "login failed: {login}");
    let phone_token = login["token"].as_str().unwrap().to_string();

    let host_id = DeviceIdentity::generate();
    let phone_id = DeviceIdentity::generate();
    let owner_uid = reg["user"]["id"].as_str().unwrap().to_string();
    let now_ts = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs();

    // SEC-03 Red-Team: unsigned /api/devices/bind MUST be rejected with 403
    let unsigned_bind = serde_json::json!({
        "device_id": host_id.device_id,
        "hostname": "Hijack-PC",
        "os_name": "windows"
    })
    .to_string();
    let (st_unauth, _) = http_json(bound.ws_addr, "POST", "/api/devices/bind", Some(&unsigned_bind), Some(&token)).await;
    assert_eq!(st_unauth, 403, "unsigned bind MUST fail closed with 403");

    // 3. Bind both Windows Host & iPhone Viewer to the same account with Ed25519 PoP
    let host_pop = host_id.sign(
        qlink_net::identity::canonical_bind_device_message(&owner_uid, &host_id.device_id, now_ts)
            .as_bytes(),
    );
    let bind_host_body = serde_json::json!({
        "device_id": host_id.device_id,
        "hostname": "Home-PC",
        "os_name": "windows",
        "alias": "书房主力机",
        "mac_address": "AA:BB:CC:DD:EE:FF",
        "public_key_hex": hex::encode(host_id.public_key_bytes()),
        "bind_timestamp": now_ts,
        "bind_signature_hex": hex::encode(host_pop)
    })
    .to_string();
    let (st, _) = http_json(bound.ws_addr, "POST", "/api/devices/bind", Some(&bind_host_body), Some(&token)).await;
    assert_eq!(st, 200);

    let phone_pop = phone_id.sign(
        qlink_net::identity::canonical_bind_device_message(&owner_uid, &phone_id.device_id, now_ts)
            .as_bytes(),
    );
    let bind_phone_body = serde_json::json!({
        "device_id": phone_id.device_id,
        "hostname": "iPhone 16 Pro",
        "os_name": "ios",
        "allow_control": false,
        "public_key_hex": hex::encode(phone_id.public_key_bytes()),
        "bind_timestamp": now_ts,
        "bind_signature_hex": hex::encode(phone_pop)
    })
    .to_string();
    let (st, _) = http_json(bound.ws_addr, "POST", "/api/devices/bind", Some(&bind_phone_body), Some(&phone_token)).await;
    assert_eq!(st, 200);

    // Before Host connects to WS, it should show offline
    let (st, mine_before) = http_json(bound.ws_addr, "GET", "/api/devices/mine", None, Some(&phone_token)).await;
    assert_eq!(st, 200);
    let list_before = mine_before["devices"].as_array().unwrap();
    assert_eq!(list_before.len(), 2);
    let host_row_before = list_before.iter().find(|d| d["device_id"] == host_id.device_id).unwrap();
    assert_eq!(host_row_before["online"], false);

    // 4. Bring Host online via WebSocket signaling
    let hub_ws_url = format!("ws://{}/ws", bound.ws_addr);
    let (peer_tx, mut peer_rx) = mpsc::channel(4);
    let host_agent = tokio::spawn(run_host_agent(
        host_id.clone(),
        HostAgentConfig {
            hub_ws_url: hub_ws_url.clone(),
            hostname: "Home-PC".into(),
            os_name: "windows".into(),
            p2p_grace: Duration::from_millis(1200),
        },
        peer_tx,
    ));
    tokio::time::sleep(Duration::from_millis(180)).await;

    // Now /api/devices/mine MUST show Home-PC as online = true!
    let (st, mine_after) = http_json(bound.ws_addr, "GET", "/api/devices/mine", None, Some(&phone_token)).await;
    assert_eq!(st, 200);
    let host_row_after = mine_after["devices"]
        .as_array()
        .unwrap()
        .iter()
        .find(|d| d["device_id"] == host_id.device_id)
        .unwrap();
    assert_eq!(host_row_after["online"], true);
    assert_eq!(host_row_after["alias"], "书房主力机");

    // 5. Connect from Phone Viewer -> Home-PC Host and verify authoritative `same_account == true`!
    let viewer = ViewerSession::connect(
        &phone_id,
        ViewerConnectOptions {
            hub_ws_url,
            stun_addr: Some(bound.stun_addr),
            target_device_id: host_id.device_id.clone(),
            force_relay: false,
            allow_cf_relay: false,
            p2p_grace: Duration::from_millis(1200),
        },
    )
    .await
    .expect("same-account viewer must connect");

    let host_peer = tokio::time::timeout(Duration::from_secs(5), peer_rx.recv())
        .await
        .unwrap()
        .expect("host must accept peer");
    assert!(
        host_peer.same_account,
        "Hub must authoritatively stamp same_account=true for same-account devices!"
    );

    viewer.close();
    host_peer.close();
    host_agent.abort();
}

#[tokio::test]
async fn red_team_email_only_otp_anti_self_control_and_strict_one_to_one_zero_backdoor() {
    let (bound, _hub_task) = start_hub_with_store(
        HubArgs {
            ws_bind: "127.0.0.1:0".parse().unwrap(),
            stun_bind: "127.0.0.1:0".parse().unwrap(),
            relay_bind: "127.0.0.1:0".parse().unwrap(),
            public_host: "127.0.0.1".into(),
            relay_max_mbps: 100,
        },
        None,
    )
    .await
    .expect("hub must start");

    // 1. Phone-number OTP login/send-code must be rejected cleanly (Email-only policy)
    let sms_send = serde_json::json!({
        "account": "13800138000",
        "channel": "sms",
        "purpose": "login"
    })
    .to_string();
    let (st, body) = http_json(bound.ws_addr, "POST", "/api/auth/send-code", Some(&sms_send), None).await;
    assert_eq!(st, 400, "SMS OTP must be rejected while phone login is offline: {body}");
    assert!(body["error"].as_str().unwrap_or("").contains("手机号登录暂已下线"));

    // 2. Register email account & bind 4 devices (Host-A, Controller-B, Sneaky-C, Host-D)
    let reg = serde_json::json!({
        "username": "guard@example.com",
        "password": "Password123!",
        "display_name": "Guard"
    })
    .to_string();
    let (st, reg_resp) = http_json(bound.ws_addr, "POST", "/api/auth/register", Some(&reg), None).await;
    assert_eq!(st, 200, "email register failed: {reg_resp}");
    let token = reg_resp["token"].as_str().unwrap().to_string();

    let host_a = DeviceIdentity::generate();
    let ctrl_b = DeviceIdentity::generate();
    let sneaky_c = DeviceIdentity::generate();
    let host_d = DeviceIdentity::generate();

    let guard_uid = reg_resp["user"]["id"].as_str().unwrap().to_string();
    let guard_ts = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs();
    for (dev, name, os) in [
        (&host_a, "Host-A", "windows"),
        (&ctrl_b, "iPhone-B", "ios"),
        (&sneaky_c, "Sneaky-C", "windows"),
        (&host_d, "Host-D", "windows"),
    ] {
        let pop_sig = dev.sign(
            qlink_net::identity::canonical_bind_device_message(&guard_uid, &dev.device_id, guard_ts)
                .as_bytes(),
        );
        let bind_body = serde_json::json!({
            "device_id": dev.device_id,
            "hostname": name,
            "os_name": os,
            "public_key_hex": hex::encode(dev.public_key_bytes()),
            "bind_timestamp": guard_ts,
            "bind_signature_hex": hex::encode(pop_sig)
        })
        .to_string();
        let (st, b) = http_json(bound.ws_addr, "POST", "/api/devices/bind", Some(&bind_body), Some(&token)).await;
        assert_eq!(st, 200, "bind {name} failed: {b}");
    }

    let (_, mine) = http_json(bound.ws_addr, "GET", "/api/devices/mine", None, Some(&token)).await;
    let host_a_short = mine["devices"]
        .as_array()
        .unwrap()
        .iter()
        .find(|d| d["device_id"] == host_a.device_id)
        .unwrap()["short_id"]
        .as_str()
        .unwrap()
        .to_string();

    let hub_ws_url = format!("ws://{}/ws", bound.ws_addr);
    let (peer_tx, _peer_rx) = mpsc::channel(8);
    let host_task = tokio::spawn(run_host_agent(
        host_a.clone(),
        HostAgentConfig {
            hub_ws_url: hub_ws_url.clone(),
            hostname: "Host-A".into(),
            os_name: "windows".into(),
            p2p_grace: Duration::from_millis(800),
        },
        peer_tx,
    ));
    tokio::time::sleep(Duration::from_millis(220)).await;

    // 3. Anti-Self-Control: HTTP control-session (both full device_id AND 9-digit short_id) MUST reject!
    let self_lease = serde_json::json!({
        "action": "acquire",
        "controller_device_id": host_a.device_id,
        "controller_name": "Host-A"
    })
    .to_string();
    let (st, body) = http_json(
        bound.ws_addr,
        "POST",
        &format!("/api/devices/{}/control-session", host_a.device_id),
        Some(&self_lease),
        Some(&token),
    )
    .await;
    assert_eq!(st, 400, "self control-session must be rejected: {body}");

    let (st_short, body_short) = http_json(
        bound.ws_addr,
        "POST",
        &format!("/api/devices/{}/control-session", host_a_short),
        Some(&self_lease),
        Some(&token),
    )
    .await;
    assert_eq!(st_short, 400, "self control-session via short_id must be rejected: {body_short}");

    // 4. Anti-Self-Control at Core + Signaling layer (even via short_id alias!)
    let self_direct = ViewerSession::connect(
        &host_a,
        ViewerConnectOptions {
            hub_ws_url: hub_ws_url.clone(),
            stun_addr: Some(bound.stun_addr),
            target_device_id: host_a.device_id.clone(),
            force_relay: false,
            allow_cf_relay: false,
            p2p_grace: Duration::from_millis(600),
        },
    )
    .await;
    assert!(self_direct.is_err(), "core must reject self-control by device_id");

    let self_short = ViewerSession::connect(
        &host_a,
        ViewerConnectOptions {
            hub_ws_url: hub_ws_url.clone(),
            stun_addr: Some(bound.stun_addr),
            target_device_id: host_a_short.clone(),
            force_relay: false,
            allow_cf_relay: false,
            p2p_grace: Duration::from_millis(600),
        },
    )
    .await;
    assert!(self_short.is_err(), "hub/core must reject self-control via short_id alias");

    // 5. Strict 1-to-1: Controller-B acquires lease on Host-A
    let b_lease = serde_json::json!({
        "action": "acquire",
        "controller_device_id": ctrl_b.device_id,
        "controller_name": "iPhone-B"
    })
    .to_string();
    let (st, _) = http_json(
        bound.ws_addr,
        "POST",
        &format!("/api/devices/{}/control-session", host_a.device_id),
        Some(&b_lease),
        Some(&token),
    )
    .await;
    assert_eq!(st, 200);

    // 5a. Outgoing 1-to-1: Controller-B tries to also control Host-D -> 409 CONFLICT!
    let (st_out, body_out) = http_json(
        bound.ws_addr,
        "POST",
        &format!("/api/devices/{}/control-session", host_d.device_id),
        Some(&b_lease),
        Some(&token),
    )
    .await;
    assert_eq!(st_out, 409, "outgoing 1-to-1 must block second target: {body_out}");

    // 5b. Incoming 1-to-1 HTTP: Sneaky-C tries to acquire lease on Host-A -> 409 CONFLICT!
    let c_lease = serde_json::json!({
        "action": "acquire",
        "controller_device_id": sneaky_c.device_id,
        "controller_name": "Sneaky-C"
    })
    .to_string();
    let (st_in, body_in) = http_json(
        bound.ws_addr,
        "POST",
        &format!("/api/devices/{}/control-session", host_a.device_id),
        Some(&c_lease),
        Some(&token),
    )
    .await;
    assert_eq!(st_in, 409, "incoming 1-to-1 HTTP must block Sneaky-C: {body_in}");

    // 5c. Backdoor test: Sneaky-C tries to BYPASS HTTP lease and dial WS ConnectRequest directly!
    let backdoor = ViewerSession::connect(
        &sneaky_c,
        ViewerConnectOptions {
            hub_ws_url: hub_ws_url.clone(),
            stun_addr: Some(bound.stun_addr),
            target_device_id: host_a.device_id.clone(),
            force_relay: false,
            allow_cf_relay: false,
            p2p_grace: Duration::from_millis(600),
        },
    )
    .await;
    assert!(
        backdoor.is_err(),
        "Hub WS signaling MUST block Sneaky-C backdoor while Controller-B holds 1-to-1 lease!"
    );

    // 6. Host force_disconnect: Host-A kicks Controller-B -> lease cleared immediately -> Sneaky-C can now acquire!
    let force_kick = serde_json::json!({
        "action": "force_disconnect",
        "controller_device_id": host_a.device_id,
        "controller_name": "Host-A"
    })
    .to_string();
    let (st_kick, _) = http_json(
        bound.ws_addr,
        "POST",
        &format!("/api/devices/{}/control-session", host_a.device_id),
        Some(&force_kick),
        Some(&token),
    )
    .await;
    assert_eq!(st_kick, 200);

    let (st_after, _) = http_json(
        bound.ws_addr,
        "POST",
        &format!("/api/devices/{}/control-session", host_a.device_id),
        Some(&c_lease),
        Some(&token),
    )
    .await;
    assert_eq!(st_after, 200, "after host force_disconnect, another device must be able to acquire lease");

    host_task.abort();
}

#[tokio::test]
async fn cross_account_control_session_idor_blocked_and_account_delete_export() {
    let (bound, _hub) = start_hub_with_store(
        HubArgs {
            ws_bind: "127.0.0.1:0".parse().unwrap(),
            stun_bind: "127.0.0.1:0".parse().unwrap(),
            relay_bind: "127.0.0.1:0".parse().unwrap(),
            public_host: "127.0.0.1".into(),
            relay_max_mbps: 100,
        },
        None,
    )
    .await
    .unwrap();

    // Register Alice (owner) and Bob (attacker)
    let (_, reg_a) = http_json(
        bound.ws_addr,
        "POST",
        "/api/auth/register",
        Some(r#"{"username":"alice_idor@qlink.io","password":"Password123!"}"#),
        None,
    )
    .await;
    let tok_a = reg_a["token"].as_str().unwrap().to_string();
    let uid_a = reg_a["user"]["id"].as_str().unwrap().to_string();

    let (_, reg_b) = http_json(
        bound.ws_addr,
        "POST",
        "/api/auth/register",
        Some(r#"{"username":"bob_idor@qlink.io","password":"Password123!"}"#),
        None,
    )
    .await;
    let tok_b = reg_b["token"].as_str().unwrap().to_string();

    let host_a = DeviceIdentity::generate();
    let now_ts = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs();
    let msg = qlink_net::identity::canonical_bind_device_message(&uid_a, &host_a.device_id, now_ts);
    let sig_hex = hex::encode(host_a.sign(msg.as_bytes()));
    let bind_body = serde_json::json!({
        "device_id": host_a.device_id,
        "hostname": "Alice-PC",
        "os_name": "windows",
        "allow_control": true,
        "public_key_hex": hex::encode(host_a.public_key_bytes()),
        "bind_timestamp": now_ts,
        "bind_signature_hex": sig_hex,
    })
    .to_string();
    let (st_bind, _) = http_json(bound.ws_addr, "POST", "/api/devices/bind", Some(&bind_body), Some(&tok_a)).await;
    assert_eq!(st_bind, 200);

    // M-19: Bob MUST NOT be able to spoof `controller_device_id == host_a` to force_disconnect Alice's device!
    let evil_kick = serde_json::json!({
        "action": "force_disconnect",
        "controller_device_id": host_a.device_id,
        "controller_name": "Evil-Bob"
    })
    .to_string();
    let (st_evil_kick, _) = http_json(
        bound.ws_addr,
        "POST",
        &format!("/api/devices/{}/control-session", host_a.device_id),
        Some(&evil_kick),
        Some(&tok_b),
    )
    .await;
    assert_eq!(st_evil_kick, 403, "cross-account force_disconnect must return 403");

    // M-19: Bob MUST NOT be able to nudge Alice's device!
    let (st_evil_nudge, _) = http_json(
        bound.ws_addr,
        "POST",
        &format!("/api/devices/{}/nudge", host_a.device_id),
        Some(r#"{"from_device_id":"QL-EVIL-BOB-9999","from_name":"Bob"}"#),
        Some(&tok_b),
    )
    .await;
    assert_eq!(st_evil_nudge, 403, "cross-account nudge must return 403");

    // M-10: Alice can export her account data and permanently delete her account
    let (st_exp, exp_body) = http_json(bound.ws_addr, "GET", "/api/account/export", None, Some(&tok_a)).await;
    assert_eq!(st_exp, 200, "export must succeed: {exp_body}");
    assert_eq!(exp_body["devices"].as_array().map(|v| v.len()), Some(1));

    let (st_del, _) = http_json(bound.ws_addr, "DELETE", "/api/account", None, Some(&tok_a)).await;
    assert_eq!(st_del, 200, "account deletion must succeed");

    let (st_me_after, _) = http_json(bound.ws_addr, "GET", "/api/auth/me", None, Some(&tok_a)).await;
    assert_eq!(st_me_after, 401, "deleted account token must be rejected");
}
