//! Qlink Cross-Platform Core SDK (`qlink-core`).
//!
//! Designed to be consumed directly by `qlink-host-win` & `qlink-viewer-win` in Rust,
//! and exported via UniFFI to Android (Kotlin/Compose) and iOS (Swift/SwiftUI) in Phase 2.

pub mod assist;
pub mod host;
pub mod input_order;
pub mod stream_io;
pub mod viewer;

pub use qlink_media::fec::{FrameMeta, ReconstructedFrame};
pub use qlink_net::connector::{RouteKind, WonPath};
pub use qlink_net::identity::DeviceIdentity;
