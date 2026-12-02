//! Pure-Rust Windows Media Foundation Hardware/Software H.264 Encoder & Decoder
//! + fast BT.709/BT.601 BGRA <-> NV12 color conversion.
//!
//! Zero external FFmpeg / C compiler dependencies — runs natively on every Windows 10/11 PC
//! using NVENC / AMD AMF / Intel QSV Hardware MFTs with automatic inbox software MFT fallback.

pub mod audio;
pub mod color;
#[cfg(windows)]
pub mod mf_h264;
#[cfg(windows)]
pub mod gpu_convert;
#[cfg(windows)]
pub mod timer;
