use qlink_hub::{accounts::AccountStore, security::SecurityConfig, BoundHub, HubArgs};

/// Explicitly exercise both relay policies, independent of shell settings,
/// prior runs, the real account file and the production relay default.
pub async fn loopback_hub(
    allow_pure_relay: bool,
    relay_max_mbps: u64,
) -> (BoundHub, tokio::task::JoinHandle<anyhow::Result<()>>) {
    let store = AccountStore::open(None).unwrap();
    store
        .set_relay_policy(Some(allow_pure_relay), Some(false))
        .unwrap();
    qlink_hub::start_hub_with_accounts(
        HubArgs {
            ws_bind: "127.0.0.1:0".parse().unwrap(),
            stun_bind: "127.0.0.1:0".parse().unwrap(),
            relay_bind: "127.0.0.1:0".parse().unwrap(),
            public_host: "127.0.0.1".into(),
            relay_max_mbps,
        },
        store,
        SecurityConfig::default(),
    )
    .await
    .unwrap()
}
