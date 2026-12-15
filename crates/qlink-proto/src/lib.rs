//! Wire-compatible Protobuf & compact binary frame definitions for Qlink.
//!
//! Uses `prost` derive directly so builds require zero external `protoc` binary
//! across Windows, Android NDK, and iOS targets, while remaining 100% wire-compatible
//! with `proto/signaling.proto` and `proto/control.proto`.

pub mod capability;
pub mod control;
pub mod media;
pub mod mobile;
pub mod quality;
pub mod signaling;

pub use prost::Message;
