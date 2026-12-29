//! Qlink Cross-Platform Core SDK (`qlink-core`).
//!
//! Designed to be consumed directly by `qlink-host-win` & `qlink-viewer-win` in Rust,
//! and exported via UniFFI to Android (Kotlin/Compose) and iOS (Swift/SwiftUI) in Phase 2.

mod attempt;
pub mod assist;
pub mod host;
pub mod input_order;
pub mod stream_io;
pub mod viewer;

/// Cover the late STUN and port-mapping results on both sides of a relay bootstrap.
const DISCOVERY_TAIL: std::time::Duration = std::time::Duration::from_secs(4);

fn finish_discovery(defer: bool, cleanup: impl FnOnce() + Send + 'static) {
    if defer {
        tokio::spawn(async move {
            tokio::time::sleep(DISCOVERY_TAIL).await;
            cleanup();
        });
    } else {
        cleanup();
    }
}

pub use qlink_media::fec::{FrameMeta, ReconstructedFrame};
pub use qlink_net::connector::{RouteKind, WonPath};
pub use qlink_net::identity::DeviceIdentity;
