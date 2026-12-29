//! Ultra-low-latency media transport primitives for Qlink:
//! - Adaptive Reed-Solomon FEC over QUIC Unreliable Datagrams (0-RTT loss recovery)
//! - Send-side congestion controller (Governor) with dynamic base-RTT & FPS ladder
//! - Bounded DependencyGate, 90kHz wall-clock pacing, and viewer batch decode scheduler

pub mod audio;
pub mod audio_dsp;
pub mod audio_jitter;
pub mod av_sync;
pub mod diagnostics;
pub mod fec;
pub mod feedback;
pub mod weak_link;
pub mod governor;
pub mod idr;
pub mod link_coordinator;
pub mod metrics;
pub mod mmcss;
pub mod operating_point;
pub mod pacer;
pub mod pipeline;
pub mod sqc;
pub mod telemetry;
pub mod tuning;
