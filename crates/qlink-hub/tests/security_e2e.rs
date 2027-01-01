//! End-to-End Red-Team Security Verification for Qlink Hub (Axum 0.8 + tower_governor):
//!   1. Unauthenticated & non-admin access to `/devices` is blocked (`401` / `403`); security headers & strict CORS enforced
//!   2. Ed25519 request signing + timestamp skew (`+/-60s`) + Nonce anti-replay (`403 replay_detected` -> auto-blacklist)
//!   3. `tower_governor` rate limiting (`429 rate_limited`) -> risk accumulation -> automatic IP blacklist (`403 ip_blacklisted`)
//!   4. Proof-of-Work Captcha (`428 captcha_required` -> solve -> `200`, replay blocked `403`)
//!   5. Trusted-proxy anti-spoofing (`X-Forwarded-For` ignored from untrusted peers)

use qlink_core::DeviceIdentity;
use qlink_hub::security::{
    sha256_hex, solve_pow_challenge, PowChallenge, RateQuota, SecurityConfig,
};
use qlink_hub::{start_hub_with_security, HubArgs};
use std::collections::HashSet;
use std::net::SocketAddr;
use std::time::{SystemTime, UNIX_EPOCH};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;

struct HttpResp {
    status: u16,
    headers: String,
    json: serde_json::Value,
}

async fn send_http(
    addr: SocketAddr,
    method: &str,
    path: &str,
    body: &str,
    extra_headers: &[(&str, String)],
) -> HttpResp {
    let mut sock = TcpStream::connect(addr).await.unwrap();
    let mut req = format!(
        "{method} {path} HTTP/1.1\r\nHost: localhost\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n",
        body.len()
    );
    for (k, v) in extra_headers {
        req.push_str(&format!("{k}: {v}\r\n"));
    }
    req.push_str("\r\n");
    req.push_str(body);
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
    HttpResp {
        status,
        headers: head.to_string(),
        json,
    }
}

fn sign_headers(
    id: &DeviceIdentity,
    method: &str,
    path: &str,
    body: &str,
    ts_override: Option<u64>,
    nonce: &str,
) -> Vec<(&'static str, String)> {
    let ts = ts_override.unwrap_or_else(|| {
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_secs()
    });
    let body_hash = sha256_hex(body.as_bytes());
    let canonical = format!(
        "QLINK-SIG-V1\n{}\n{}\n{}\n{}\n{}",
        method.to_ascii_uppercase(),
        path,
        ts,
        nonce,
        body_hash
    );
    let sig = id.sign(canonical.as_bytes());
    vec![
        ("X-Qlink-Timestamp", ts.to_string()),
        ("X-Qlink-Nonce", nonce.to_string()),
        ("X-Qlink-Device-Id", id.device_id.clone()),
        ("X-Qlink-Pubkey", hex::encode(id.public_key_bytes())),
        ("X-Qlink-Signature", hex::encode(sig)),
        ("X-Qlink-Body-Sha256", body_hash),
    ]
}

fn hub_args() -> HubArgs {
    HubArgs {
        ws_bind: "127.0.0.1:0".parse().unwrap(),
        stun_bind: "127.0.0.1:0".parse().unwrap(),
        relay_bind: "127.0.0.1:0".parse().unwrap(),
        public_host: "127.0.0.1".into(),
        relay_max_mbps: 100,
    }
}

#[tokio::test]
async fn security_e2e_devices_lockdown_and_strict_headers() {
    let mut cfg = SecurityConfig::default();
    cfg.auth_quota = RateQuota {
        replenish_ms: 10,
        burst_size: 50,
    };
    cfg.api_quota = RateQuota {
        replenish_ms: 10,
        burst_size: 50,
    };
    let (bound, _hub) = start_hub_with_security(hub_args(), None, cfg).await.unwrap();

    // 1. Unauthenticated GET /devices MUST return 401 (fixed global device leak)
    let r = send_http(
        bound.ws_addr,
        "GET",
        "/devices",
        "",
        &[("Origin", "https://evil.example".to_string())],
    )
    .await;
    assert_eq!(r.status, 401);
    let hdr_lower = r.headers.to_ascii_lowercase();
    assert!(hdr_lower.contains("x-content-type-options: nosniff"));
    assert!(hdr_lower.contains("x-frame-options: deny"));
    assert!(
        !hdr_lower.contains("access-control-allow-origin: https://evil.example")
            && !hdr_lower.contains("access-control-allow-origin: *"),
        "evil origin must NOT be echoed in CORS"
    );

    // 2. Normal user CANNOT access GET /devices (403 admin_required)
    let reg = send_http(
        bound.ws_addr,
        "POST",
        "/api/auth/register",
        r#"{"username":"normaluser@qlink.io","password":"StrongPassword123"}"#,
        &[("Origin", "tauri://localhost".to_string())],
    )
    .await;
    assert_eq!(reg.status, 200);
    assert!(reg
        .headers
        .to_ascii_lowercase()
        .contains("access-control-allow-origin: tauri://localhost"));
    let token = reg.json["token"].as_str().unwrap().to_string();

    let dev_resp = send_http(
        bound.ws_addr,
        "GET",
        "/devices",
        "",
        &[("Authorization", format!("Bearer {token}"))],
    )
    .await;
    assert_eq!(dev_resp.status, 403);
    assert_eq!(dev_resp.json["code"], "admin_required");
}

#[tokio::test]
async fn security_e2e_ed25519_signature_timestamp_and_replay_auto_blacklist() {
    let mut cfg = SecurityConfig::default();
    cfg.require_signature = true;
    cfg.auth_quota = RateQuota {
        replenish_ms: 10,
        burst_size: 50,
    };
    cfg.api_quota = RateQuota {
        replenish_ms: 10,
        burst_size: 50,
    };
    let (bound, _hub) = start_hub_with_security(hub_args(), None, cfg).await.unwrap();
    let id = DeviceIdentity::generate();

    // 1. Unsigned request rejected with 403 signature_missing
    let r_unsigned = send_http(
        bound.ws_addr,
        "POST",
        "/api/auth/register",
        r#"{"username":"siguser@qlink.io","password":"StrongPassword123"}"#,
        &[("X-Forwarded-For", "198.51.100.10".to_string())],
    )
    .await;
    assert_eq!(r_unsigned.status, 403);
    assert_eq!(r_unsigned.json["code"], "signature_missing");

    // 2. Expired timestamp rejected with 401 timestamp_expired
    let expired_ts = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_secs()
        - 300;
    let body = r#"{"username":"siguser@qlink.io","password":"StrongPassword123"}"#;
    let mut hdrs_exp = sign_headers(&id, "POST", "/api/auth/register", body, Some(expired_ts), "nonce_expired_00000001");
    hdrs_exp.push(("X-Forwarded-For", "198.51.100.11".to_string()));
    let r_exp = send_http(bound.ws_addr, "POST", "/api/auth/register", body, &hdrs_exp).await;
    assert_eq!(r_exp.status, 401);
    assert_eq!(r_exp.json["code"], "timestamp_expired");

    // 3. Tampered body rejected with 403 body_tampered
    let mut hdrs_tamper = sign_headers(&id, "POST", "/api/auth/register", body, None, "nonce_tamper_00000002");
    hdrs_tamper.push(("X-Forwarded-For", "198.51.100.12".to_string()));
    let r_tamper = send_http(
        bound.ws_addr,
        "POST",
        "/api/auth/register",
        r#"{"username":"evil@qlink.io","password":"StrongPassword123"}"#,
        &hdrs_tamper,
    )
    .await;
    assert_eq!(r_tamper.status, 403);
    assert_eq!(r_tamper.json["code"], "body_tampered");

    // 4. Valid signed request succeeds (200)
    let mut hdrs_ok = sign_headers(&id, "POST", "/api/auth/register", body, None, "nonce_valid_00000003");
    hdrs_ok.push(("X-Forwarded-For", "198.51.100.20".to_string()));
    let r_ok = send_http(bound.ws_addr, "POST", "/api/auth/register", body, &hdrs_ok).await;
    assert_eq!(r_ok.status, 200, "valid Ed25519 signed request must succeed: {:?}", r_ok.json);

    // 5. Replaying the exact same Nonce MUST be blocked (403 replay_detected)
    let r_replay = send_http(bound.ws_addr, "POST", "/api/auth/register", body, &hdrs_ok).await;
    assert_eq!(r_replay.status, 403);
    assert_eq!(r_replay.json["code"], "replay_detected");

    // 6. Second replay pushes score to 100 (>=60) -> IP immediately blacklisted!
    let r_replay2 = send_http(bound.ws_addr, "POST", "/api/auth/register", body, &hdrs_ok).await;
    assert_eq!(r_replay2.status, 403);
    let r_after_ban = send_http(
        bound.ws_addr,
        "GET",
        "/health",
        "",
        &[("X-Forwarded-For", "198.51.100.20".to_string())],
    )
    .await;
    assert_eq!(r_after_ban.status, 403);
    assert_eq!(r_after_ban.json["code"], "ip_blacklisted");
}

#[tokio::test]
async fn security_e2e_governor_rate_limit_and_pow_captcha() {
    let mut cfg = SecurityConfig::default();
    cfg.require_captcha_on_register = true;
    cfg.pow_difficulty = 10; // fast deterministic PoW for CI (<10ms)
    cfg.api_quota = RateQuota {
        replenish_ms: 10_000,
        burst_size: 2,
    };
    let (bound, _hub) = start_hub_with_security(hub_args(), None, cfg).await.unwrap();

    // 1. Register without PoW returns 428 captcha_required with signed challenge
    let body = r#"{"username":"powuser@qlink.io","password":"StrongPassword123"}"#;
    let r_need_pow = send_http(
        bound.ws_addr,
        "POST",
        "/api/auth/register",
        body,
        &[("X-Forwarded-For", "203.0.113.5".to_string())],
    )
    .await;
    assert_eq!(r_need_pow.status, 428);
    assert_eq!(r_need_pow.json["code"], "captcha_required");
    let ch: PowChallenge = serde_json::from_value(r_need_pow.json["challenge"].clone()).unwrap();
    let solved_nonce = solve_pow_challenge(&ch).expect("PoW must solve");

    let pow_hdrs = vec![
        ("X-Forwarded-For", "203.0.113.5".to_string()),
        ("X-Qlink-Pow-Id", ch.challenge_id.clone()),
        ("X-Qlink-Pow-Prefix", ch.prefix.clone()),
        ("X-Qlink-Pow-Difficulty", ch.difficulty.to_string()),
        ("X-Qlink-Pow-Expires", ch.expires_at.to_string()),
        ("X-Qlink-Pow-Sig", ch.sig.clone()),
        ("X-Qlink-Pow-Nonce", solved_nonce.clone()),
    ];

    // 2. Register WITH solved PoW succeeds (200)
    let r_reg_ok = send_http(bound.ws_addr, "POST", "/api/auth/register", body, &pow_hdrs).await;
    assert_eq!(r_reg_ok.status, 200, "PoW verified register must succeed: {:?}", r_reg_ok.json);

    // 3. Reusing the SAME PoW challenge_id MUST be rejected (one-time consumption)
    let r_pow_replay = send_http(
        bound.ws_addr,
        "POST",
        "/api/auth/register",
        r#"{"username":"powuser2@qlink.io","password":"StrongPassword123"}"#,
        &pow_hdrs,
    )
    .await;
    assert_eq!(r_pow_replay.status, 403);
    assert_eq!(r_pow_replay.json["code"], "captcha_invalid");

    // 4. Trigger tower_governor rate limit on `/api/auth/me` (burst = 2)
    let rl_ip = ("X-Forwarded-For", "203.0.113.99".to_string());
    let _ = send_http(bound.ws_addr, "GET", "/api/auth/me", "", &[rl_ip.clone()]).await;
    let _ = send_http(bound.ws_addr, "GET", "/api/auth/me", "", &[rl_ip.clone()]).await;
    let r_limited = send_http(bound.ws_addr, "GET", "/api/auth/me", "", &[rl_ip]).await;
    assert_eq!(r_limited.status, 429);
    assert_eq!(r_limited.json["code"], "rate_limited");
}

#[tokio::test]
async fn security_e2e_untrusted_proxy_cannot_spoof_ip() {
    let mut cfg = SecurityConfig::default();
    // Empty trusted proxies -> X-Forwarded-For MUST be ignored!
    cfg.trusted_proxies = HashSet::new();
    cfg.api_quota = RateQuota {
        replenish_ms: 10_000,
        burst_size: 1,
    };
    let (bound, _hub) = start_hub_with_security(hub_args(), None, cfg).await.unwrap();

    // Even if attacker rotates X-Forwarded-For on every request, real peer IP 127.0.0.1 is rate limited!
    let r1 = send_http(
        bound.ws_addr,
        "GET",
        "/api/auth/me",
        "",
        &[("X-Forwarded-For", "1.1.1.1".to_string())],
    )
    .await;
    assert_eq!(r1.status, 401);

    let r2 = send_http(
        bound.ws_addr,
        "GET",
        "/api/auth/me",
        "",
        &[("X-Forwarded-For", "2.2.2.2".to_string())],
    )
    .await;
    assert_eq!(r2.status, 429, "untrusted X-Forwarded-For must not bypass rate limit");
}

#[tokio::test]
async fn security_e2e_hub_rejects_legacy_v1_signaling_protocol() {
    use qlink_net::signaling::{connect_signaling, SignalClientEvent};
    use qlink_proto::signaling::{ConnectRequest, RegisterHost, SignalBody, SignalEnvelope};

    let (bound, _hub) = start_hub_with_security(hub_args(), None, SecurityConfig::default())
        .await
        .unwrap();
    let ws_url = format!("ws://{}/ws", bound.ws_addr);
    let (sig_tx, mut sig_rx) = connect_signaling(&ws_url).await.unwrap();

    // 1. Legacy RegisterHost (protocol_version = 1) MUST be rejected with UPGRADE_REQUIRED
    let id = DeviceIdentity::generate();
    let ts = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_secs();
    let sig = id.sign(format!("REGISTER:{}:{ts}", id.device_id).as_bytes());
    sig_tx
        .send(SignalEnvelope::wrap(SignalBody::RegisterHost(RegisterHost {
            device_id: id.device_id.clone(),
            public_key: id.public_key_bytes().to_vec(),
            hostname: "old-host".into(),
            os_name: "windows".into(),
            timestamp_unix: ts,
            signature: sig.to_vec(),
            protocol_version: 2,
        })))
        .await
        .unwrap();
    match sig_rx.recv().await.unwrap() {
        SignalClientEvent::Message(env) => match env.body {
            Some(SignalBody::RegisterAck(a)) => {
                assert!(!a.ok);
                assert!(a.error.contains("UPGRADE_REQUIRED"), "got: {}", a.error);
            }
            other => panic!("expected RegisterAck, got {other:?}"),
        },
        _ => panic!("expected SignalClientEvent::Message"),
    }

    // 2. Legacy ConnectRequest (protocol_version = 2) MUST be rejected with UPGRADE_REQUIRED
    sig_tx
        .send(SignalEnvelope::wrap(SignalBody::ConnectRequest(ConnectRequest {
            session_id: "sess-old".into(),
            target_device_id: id.device_id.clone(),
            viewer_device_id: id.device_id.clone(),
            viewer_public_key: id.public_key_bytes().to_vec(),
            assist_code_hash: String::new(),
            candidates: vec![],
            probe_key: vec![0u8; 32],
            force_relay: false,
            same_account: false,
            relay_assist: false,
            protocol_version: 2,
            tools_only: false,
            ..Default::default()
        })))
        .await
        .unwrap();
    match sig_rx.recv().await.unwrap() {
        SignalClientEvent::Message(env) => match env.body {
            Some(SignalBody::ConnectResponse(r)) => {
                assert!(!r.accepted);
                assert!(r.error.contains("UPGRADE_REQUIRED"), "got: {}", r.error);
            }
            other => panic!("expected ConnectResponse, got {other:?}"),
        },
        _ => panic!("expected SignalClientEvent::Message"),
    }
}

#[tokio::test]
async fn hub_routes_candidate_trickle_bidirectionally_after_connect_response() {
    use qlink_net::identity::DeviceIdentity;
    use qlink_net::signaling::{connect_signaling, SignalClientEvent};
    use qlink_proto::control::QLINK_PROTOCOL_VERSION_V3;
    use qlink_proto::signaling::{
        Candidate, CandidateKind, CandidateTrickle, ConnectRequest, ConnectResponse, RegisterHost,
        SignalBody, SignalEnvelope,
    };
    use std::time::{SystemTime, UNIX_EPOCH};

    let (bound, _hub) = start_hub_with_security(hub_args(), None, SecurityConfig::default())
        .await
        .unwrap();
    let ws_url = format!("ws://{}/ws", bound.ws_addr);
    let host_id = DeviceIdentity::generate();
    let viewer_id = DeviceIdentity::generate();

    let (host_tx, mut host_rx) = connect_signaling(&ws_url).await.unwrap();
    let ts = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_secs();
    let sig = host_id.sign(format!("REGISTER:{}:{ts}", host_id.device_id).as_bytes());
    host_tx
        .send(SignalEnvelope::wrap(SignalBody::RegisterHost(RegisterHost {
            device_id: host_id.device_id.clone(),
            public_key: host_id.public_key_bytes().to_vec(),
            hostname: "trickle-host".into(),
            os_name: "windows".into(),
            timestamp_unix: ts,
            signature: sig.to_vec(),
            protocol_version: QLINK_PROTOCOL_VERSION_V3,
        })))
        .await
        .unwrap();
    let _ = host_rx.recv().await.unwrap();

    let (viewer_tx, mut viewer_rx) = connect_signaling(&ws_url).await.unwrap();
    let sid = "0123456789abcdef".to_string();
    viewer_tx
        .send(SignalEnvelope::wrap(SignalBody::ConnectRequest(ConnectRequest {
            session_id: sid.clone(),
            target_device_id: host_id.device_id.clone(),
            viewer_device_id: viewer_id.device_id.clone(),
            viewer_public_key: viewer_id.public_key_bytes().to_vec(),
            assist_code_hash: String::new(),
            candidates: vec![],
            probe_key: vec![0x11; 32],
            force_relay: false,
            same_account: false,
            relay_assist: false,
            protocol_version: QLINK_PROTOCOL_VERSION_V3,
            tools_only: false,
            ..Default::default()
        })))
        .await
        .unwrap();
    let _ = host_rx.recv().await.unwrap();

    host_tx
        .send(SignalEnvelope::wrap(SignalBody::ConnectResponse(ConnectResponse {
            session_id: sid.clone(),
            accepted: true,
            error: String::new(),
            host_public_key: host_id.public_key_bytes().to_vec(),
            candidates: vec![],
            relay_grant: None,
        })))
        .await
        .unwrap();
    let _ = host_rx.recv().await.unwrap(); // grant echo
    let _ = viewer_rx.recv().await.unwrap(); // ConnectResponse

    // Host -> Viewer trickle AFTER ConnectResponse MUST be delivered
    host_tx
        .send(SignalEnvelope::wrap(SignalBody::CandidateTrickle(CandidateTrickle {
            session_id: sid.clone(),
            to_device_id: viewer_id.device_id.clone(),
            candidate: None,
            candidates: vec![Candidate::new(CandidateKind::SrflxV4, "1.2.3.4:50000")],
            end_of_candidates: true,
            nat_hint: 2,
        })))
        .await
        .unwrap();
    match viewer_rx.recv().await.unwrap() {
        SignalClientEvent::Message(env) => match env.body {
            Some(SignalBody::CandidateTrickle(t)) => {
                assert_eq!(t.session_id, sid);
                assert_eq!(t.candidates.len(), 1);
                assert_eq!(t.candidates[0].addr, "1.2.3.4:50000");
                assert!(t.end_of_candidates);
            }
            other => panic!("expected Host->Viewer CandidateTrickle, got {other:?}"),
        },
        _ => panic!("expected Message"),
    }

    // Viewer -> Host trickle AFTER ConnectResponse MUST also be delivered
    viewer_tx
        .send(SignalEnvelope::wrap(SignalBody::CandidateTrickle(CandidateTrickle {
            session_id: sid.clone(),
            to_device_id: host_id.device_id.clone(),
            candidate: None,
            candidates: vec![Candidate::new(CandidateKind::SrflxV4, "5.6.7.8:60000")],
            end_of_candidates: false,
            nat_hint: 2,
        })))
        .await
        .unwrap();
    match host_rx.recv().await.unwrap() {
        SignalClientEvent::Message(env) => match env.body {
            Some(SignalBody::CandidateTrickle(t)) => {
                assert_eq!(t.candidates[0].addr, "5.6.7.8:60000");
            }
            other => panic!("expected Viewer->Host CandidateTrickle, got {other:?}"),
        },
        _ => panic!("expected Message"),
    }
}
