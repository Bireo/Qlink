//! Pure-Rust Windows Media Foundation Hardware/Software H.264 / HEVC / AV1 Encoder & Decoder
//! + BT.709/BT.601 BGRA <-> NV12 color conversion + HDR 10-bit VRAM Tone-Map + 4-slot VRAM input ring.
//!
//! Zero external FFmpeg / C compiler dependencies — runs natively on every Windows 10/11 PC
//! using NVENC / AMD AMF / Intel QSV Hardware MFTs with automatic inbox software MFT fallback.

pub mod audio;
#[cfg(windows)]
pub mod codec;
pub mod color;
#[cfg(windows)]
pub mod mf_h264;
#[cfg(windows)]
pub mod gpu_convert;
#[cfg(windows)]
pub mod nvenc;
#[cfg(windows)]
pub mod nvenc_ffi;
pub mod timer;
#[cfg(windows)]
pub mod vram_ring;
