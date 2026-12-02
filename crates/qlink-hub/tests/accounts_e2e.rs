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

    // 3. Bind both Windows Host & iPhone Viewer to the same account
    let bind_host_body = serde_json::json!({
        "device_id": host_id.device_id,
        "hostname": "Home-PC",
        "os_name": "windows",
        "alias": "书房主力机",
        "mac_address": "AA:BB:CC:DD:EE:FF"
    })
    .to_string();
    let (st, _) = http_json(bound.ws_addr, "POST", "/api/devices/bind", Some(&bind_host_body), Some(&token)).await;
    assert_eq!(st, 200);

    let bind_phone_body = serde_json::json!({
        "device_id": phone_id.device_id,
        "hostname": "iPhone 16 Pro",
        "os_name": "ios",
        "allow_control": false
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
