//! Process-wide Single-Owner Audio Capture & Dual-Codec Fanout Registry (`AudioRegistry`, M3).
//!
//! Enforces v2.0 Architecture Invariants:
//! - At most 1 WASAPI Loopback capture thread per Host process regardless of concurrent viewer count.
//! - Encodes each 20ms frame into `Opus` (+ XOR FEC) and/or `ADPCM` ONLY when at least one subscriber
//!   of that codec is active, then fans out `Arc<[u8]>` zero-copy across bounded per-subscriber channels.
//! - Slow subscribers drop locally without stalling the audio capture thread or other viewers.
#![allow(dead_code)]

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use tokio::sync::mpsc;

const AUDIO_SUB_QUEUE_CAP: usize = 16;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum AudioCodecChoice {
    Opus,
    Adpcm,
}

/// Zero-copy encoded audio packet fanned out to all subscribers of the matching codec.
#[derive(Clone, Debug)]
pub struct SharedAudioPacket {
    pub kind: u8,
    pub seq: u32,
    pub timestamp_48k: u32,
    pub data: Arc<[u8]>,
}

struct AudioSubscriber {
    codec: AudioCodecChoice,
    tx: mpsc::Sender<SharedAudioPacket>,
    dropped: Arc<AtomicU64>,
}

pub struct AudioSubscription {
    pub session_id: String,
    pub rx: mpsc::Receiver<SharedAudioPacket>,
    pub dropped: Arc<AtomicU64>,
    registry: Arc<AudioRegistry>,
}

impl Drop for AudioSubscription {
    fn drop(&mut self) {
        self.registry.unsubscribe(&self.session_id);
    }
}

/// Process-wide singleton audio fanout registry.
pub struct AudioRegistry {
    subscribers: Mutex<HashMap<String, AudioSubscriber>>,
    capture_running: AtomicBool,
}

impl Default for AudioRegistry {
    fn default() -> Self {
        Self::new()
    }
}

impl AudioRegistry {
    pub fn new() -> Self {
        Self {
            subscribers: Mutex::new(HashMap::new()),
            capture_running: AtomicBool::new(false),
        }
    }

    pub fn global() -> Arc<Self> {
        static GLOBAL: OnceLock<Arc<AudioRegistry>> = OnceLock::new();
        GLOBAL.get_or_init(|| Arc::new(AudioRegistry::new())).clone()
    }

    pub fn subscribe(
        self: &Arc<Self>,
        session_id: String,
        codec: AudioCodecChoice,
    ) -> AudioSubscription {
        let (tx, rx) = mpsc::channel(AUDIO_SUB_QUEUE_CAP);
        let dropped = Arc::new(AtomicU64::new(0));
        {
            let mut g = self.subscribers.lock().unwrap_or_else(|e| e.into_inner());
            g.insert(
                session_id.clone(),
                AudioSubscriber {
                    codec,
                    tx,
                    dropped: dropped.clone(),
                },
            );
        }
        AudioSubscription {
            session_id,
            rx,
            dropped,
            registry: self.clone(),
        }
    }

    pub fn update_codec(&self, session_id: &str, codec: AudioCodecChoice) {
        let mut g = self.subscribers.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(sub) = g.get_mut(session_id) {
            sub.codec = codec;
        }
    }

    pub fn unsubscribe(&self, session_id: &str) {
        let mut g = self.subscribers.lock().unwrap_or_else(|e| e.into_inner());
        g.remove(session_id);
    }

    /// Returns `(has_opus_subscribers, has_adpcm_subscribers)` so the single capture thread skips
    /// unused codecs completely (0 wasted CPU).
    pub fn active_codec_demands(&self) -> (bool, bool) {
        let g = self.subscribers.lock().unwrap_or_else(|e| e.into_inner());
        let mut want_opus = false;
        let mut want_adpcm = false;
        for sub in g.values() {
            match sub.codec {
                AudioCodecChoice::Opus => want_opus = true,
                AudioCodecChoice::Adpcm => want_adpcm = true,
            }
        }
        (want_opus, want_adpcm)
    }

    pub fn subscriber_count(&self) -> usize {
        self.subscribers
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .len()
    }

    pub fn try_claim_capture_owner(&self) -> bool {
        let g = self.subscribers.lock().unwrap_or_else(|e| e.into_inner());
        if g.is_empty() {
            return false;
        }
        self.capture_running
            .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
            .is_ok()
    }

    /// Atomically releases capture ownership ONLY if no subscribers remain (eliminates TOCTOU race).
    pub fn release_capture_owner_if_empty(&self) -> bool {
        let g = self.subscribers.lock().unwrap_or_else(|e| e.into_inner());
        if g.is_empty() {
            self.capture_running.store(false, Ordering::Release);
            true
        } else {
            false
        }
    }

    pub fn release_capture_owner(&self) {
        let _g = self.subscribers.lock().unwrap_or_else(|e| e.into_inner());
        self.capture_running.store(false, Ordering::Release);
    }

    /// Non-blocking zero-copy fanout of one encoded audio packet to all matching subscribers.
    pub fn fanout(&self, codec: AudioCodecChoice, pkt: SharedAudioPacket) -> (usize, usize) {
        let targets: Vec<(mpsc::Sender<SharedAudioPacket>, Arc<AtomicU64>)> = {
            let g = self.subscribers.lock().unwrap_or_else(|e| e.into_inner());
            g.values()
                .filter(|s| s.codec == codec)
                .map(|s| (s.tx.clone(), s.dropped.clone()))
                .collect()
        };
        let mut delivered = 0usize;
        let mut dropped = 0usize;
        for (tx, drop_cnt) in targets {
            match tx.try_send(pkt.clone()) {
                Ok(()) => delivered += 1,
                Err(mpsc::error::TrySendError::Full(_)) => {
                    drop_cnt.fetch_add(1, Ordering::Relaxed);
                    dropped += 1;
                }
                Err(mpsc::error::TrySendError::Closed(_)) => {}
            }
        }
        (delivered, dropped)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn single_capture_fans_out_opus_and_adpcm_independently_without_blocking() {
        let reg = Arc::new(AudioRegistry::new());
        assert!(!reg.try_claim_capture_owner(), "cannot claim without subscribers");
        let mut sub_opus = reg.subscribe("s-1".into(), AudioCodecChoice::Opus);
        let mut sub_adpcm = reg.subscribe("s-2".into(), AudioCodecChoice::Adpcm);
        assert!(reg.try_claim_capture_owner());
        assert!(!reg.try_claim_capture_owner(), "only one capture owner allowed");
        assert_eq!(reg.active_codec_demands(), (true, true));

        let opus_pkt = SharedAudioPacket {
            kind: qlink_proto::media::MEDIA_AUDIO_OPUS,
            seq: 1,
            timestamp_48k: 960,
            data: Arc::from(b"opus".as_slice()),
        };
        assert_eq!(reg.fanout(AudioCodecChoice::Opus, opus_pkt), (1, 0));
        assert_eq!(sub_opus.rx.try_recv().unwrap().seq, 1);
        assert!(sub_adpcm.rx.try_recv().is_err());

        let adpcm_pkt = SharedAudioPacket {
            kind: qlink_proto::media::MEDIA_AUDIO_ADPCM,
            seq: 1,
            timestamp_48k: 960,
            data: Arc::from(b"adpcm".as_slice()),
        };
        assert_eq!(reg.fanout(AudioCodecChoice::Adpcm, adpcm_pkt), (1, 0));
        assert_eq!(sub_adpcm.rx.try_recv().unwrap().seq, 1);

        drop(sub_opus);
        assert_eq!(reg.active_codec_demands(), (false, true));
        drop(sub_adpcm);
        assert_eq!(reg.subscriber_count(), 0);
        assert!(reg.release_capture_owner_if_empty());
        assert!(!reg.try_claim_capture_owner());
        let _sub3 = reg.subscribe("s3".into(), AudioCodecChoice::Opus);
        assert!(reg.try_claim_capture_owner());
        assert!(!reg.release_capture_owner_if_empty());
        drop(_sub3);
        assert!(reg.release_capture_owner_if_empty());
    }
}
