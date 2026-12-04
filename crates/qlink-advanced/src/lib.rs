//! Qlink Phase 4 — Game-Grade & Security Enhancement Suite.
//!
//! Pure-Rust modules with zero compile-time C/C++ SDK dependencies:
//! - [`assist_auth`]: Zero-plaintext salted BLAKE3 challenge-response Remote Assistance Code
//! - [`wol`]: IEEE Wake-on-LAN Magic Packet builder & UDP broadcast sender
//! - [`privacy_screen`]: Crash-safe Windows `WDA_EXCLUDEFROMCAPTURE` black privacy overlay
//! - [`lock_screen`]: Win32 `LockWorkStation` helper
//! - [`gamepad`]: Runtime-loaded `ViGEmClient.dll` virtual Xbox 360 controller (4 slots + rumble)
//!   and runtime-loaded `xinput1_4.dll` local gamepad poller & rumble actuator

pub mod assist_auth;
pub mod gamepad;
pub mod lock_screen;
pub mod privacy_screen;
pub mod privacy_wallpapers;
pub mod wol;
