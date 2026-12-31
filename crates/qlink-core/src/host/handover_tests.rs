//! Real loopback QUIC transports with no desktop, capture, storage or public service.
use super::*;

const VIEWER: &str = "test-viewer";

struct Link {
    _server: quinn::Endpoint,
    _client: quinn::Endpoint,
    _remote: quinn::Connection,
    host: quinn::Connection,
}

impl Link {
    async fn open() -> Self {
        let host = DeviceIdentity::generate();
        let viewer = DeviceIdentity::generate();
        let config = host
            .quic_server_config(Some(viewer.public_key_bytes()))
            .unwrap();
        let addr = "127.0.0.1:0".parse::<SocketAddr>().unwrap();
        let server = quinn::Endpoint::server(config, addr).unwrap();
        let client = quinn::Endpoint::client(addr).unwrap();
        let config = viewer.quic_client_config(host.public_key_bytes()).unwrap();
        let conn = client
            .connect_with(config, server.local_addr().unwrap(), "qlink.local")
            .unwrap();
        let (remote, host) = tokio::time::timeout(Duration::from_secs(5), async {
            tokio::join!(conn, async { server.accept().await.unwrap().await })
        })
        .await
        .unwrap();
        Self {
            _server: server,
            _client: client,
            _remote: remote.unwrap(),
            host: host.unwrap(),
        }
    }

    fn bind(
        &self,
        registry: &ActiveViewerSessionRegistry,
        session: &str,
    ) -> Option<oneshot::Sender<()>> {
        registry.reserve(VIEWER, false, session.to_owned(), true);
        assert!(registry.promote_established(
            VIEWER,
            false,
            session,
            HostPeerCloseHandle(self.host.clone())
        ));
        registry.await_first_display(VIEWER, session, &self.host)
    }

    fn live(&self) -> bool {
        self.host.close_reason().is_none()
    }
}

fn sessions(registry: &ActiveViewerSessionRegistry) -> (String, Option<String>) {
    let guard = registry.inner.lock().unwrap();
    assert_eq!(guard.len(), 1);
    let entry = guard.values().next().unwrap();
    (
        entry.session_id.clone(),
        entry.prior.as_ref().map(|p| p.session_id.clone()),
    )
}

#[tokio::test]
async fn interrupted_attempt_restores_a_live_transport_before_and_after_promotion() {
    let registry = ActiveViewerSessionRegistry::default();
    let original = Link::open().await;
    assert!(original.bind(&registry, "original").is_none());

    registry.reserve(VIEWER, false, "cancelled".into(), true);
    drop(ActiveSessionCleanup {
        registry: registry.clone(),
        viewer_device_id: VIEWER.to_owned(),
        session_id: "cancelled".into(),
        tools_only: false,
    });
    assert_eq!(sessions(&registry), ("original".into(), None));
    assert!(original.live());

    let failed = Link::open().await;
    let _ready = failed.bind(&registry, "failed").unwrap();
    failed.host.close(0u32.into(), b"transport_failed");
    // Hold the peer and the feedback sender. Restoration follows the transport.
    tokio::time::timeout(Duration::from_secs(2), async {
        while sessions(&registry).0 != "original" {
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
    registry.unregister_if_matching(VIEWER, false, "failed");
    assert_eq!(sessions(&registry), ("original".into(), None));
    assert!(original.live());
}

#[tokio::test]
async fn third_attempt_keeps_only_the_original_until_current_feedback() {
    let registry = ActiveViewerSessionRegistry::default();
    let original = Link::open().await;
    let second = Link::open().await;
    let third = Link::open().await;
    assert!(original.bind(&registry, "first").is_none());
    let stale = second.bind(&registry, "second").unwrap();
    let current = third.bind(&registry, "third").unwrap();
    let _ = stale.send(());
    registry.unregister_if_matching(VIEWER, false, "second");
    tokio::task::yield_now().await;
    assert!(original.live() && !second.live() && third.live());
    assert_eq!(sessions(&registry), ("third".into(), Some("first".into())));
    current.send(()).unwrap();
    tokio::time::timeout(Duration::from_secs(2), original.host.closed())
        .await
        .unwrap();
    assert!(third.live());
    assert_eq!(sessions(&registry), ("third".into(), None));
}

#[tokio::test]
async fn missing_display_sender_preserves_grace_and_still_reaches_deadline() {
    let registry = ActiveViewerSessionRegistry::default();
    let original = Link::open().await;
    let replacement = Link::open().await;
    assert!(original.bind(&registry, "old").is_none());
    drop(replacement.bind(&registry, "new").unwrap());
    assert!(
        tokio::time::timeout(Duration::from_millis(180), original.host.closed())
            .await
            .is_err()
    );
    tokio::time::timeout(Duration::from_secs(5), original.host.closed())
        .await
        .unwrap();
    assert!(replacement.live());
    assert_eq!(sessions(&registry), ("new".into(), None));
}
