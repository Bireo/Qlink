//! Process-wide Single-Owner Audio Capture & Dual-Codec Fanout Registry (`AudioRegistry`, M3).
//!
//! Enforces v2.0 Architecture Invariants:
//! - At most 1 WASAPI Loopback capture thread per Host process regardless of concurrent viewer count.
//! - Encodes each 20ms frame into `Opus` (+ XOR FEC) and/or `ADPCM` ONLY when at least one subscriber
//!   of that codec is active, then fans out `Arc<[u8]>` zero-copy across bounded per-subscriber channels.
//! - Slow subscribers drop locally without stalling the audio capture thread or other viewers.

use qlink_media::audio_dsp::{
    AdaptiveAec3Backend, DspAudioFrame, IsolatedAudioDspWorker, SpscRenderRefProducer,
    DSP_FRAME_SAMPLES_48K,
};
use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use tokio::sync::mpsc;

const AUDIO_SUB_QUEUE_CAP: usize = 16;
const FAR_END_ACTIVE_WINDOW_MS: u64 = 1500;

fn now_unix_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as u64
}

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
    pub captured_at: std::time::Instant,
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
    registry: Arc<AudioRegistry>,
}

impl Drop for AudioSubscription {
    fn drop(&mut self) {
        self.registry.unsubscribe(&self.session_id);
    }
}

/// Host 端双向音频回声消除桥接器：挂载于 `AudioRegistry`，通过 Wait-Free SPSC 将
/// `qlink-voice-mixer` 单一播放线程喂入的远端参考送入 `IsolatedAudioDspWorker(AdaptiveAec3Backend)`，
/// 并供 `run_shared_win_audio_loop` 按 Mid/Side 保立体声方式剥离远端语音回声。
///
/// 锁拆离不变量（`DEFECT-B4-01`）：
/// - `worker` 暴露无锁 `&self` 方法（`try_submit_mic_frame` / `recv_clean_frame_timeout`），
///   `process_loopback_mid_10ms` 阻塞等待 `8 ms` 超时期间**不持有任何写端锁**；
/// - `render_prod` 仅由唯一的 `qlink-voice-mixer` 线程在 `feed_far_end_pcm` 内使用，
///   两路完全独立、零相互阻塞。
pub struct HostAudioDspBridge {
    split: OnceLock<HostAudioDspSplit>,
    last_render_ref_ms: AtomicU64,
}

struct HostAudioDspSplit {
    worker: IsolatedAudioDspWorker,
    render_prod: Mutex<SpscRenderRefProducer>,
}

impl Default for HostAudioDspBridge {
    fn default() -> Self {
        Self::new()
    }
}

impl HostAudioDspBridge {
    pub fn new() -> Self {
        Self {
            split: OnceLock::new(),
            last_render_ref_ms: AtomicU64::new(0),
        }
    }

    #[cfg(test)]
    fn with_worker(mut worker: IsolatedAudioDspWorker) -> Self {
        let render_prod = worker
            .take_render_ref_producer()
            .expect("fresh IsolatedAudioDspWorker must yield SpscRenderRefProducer");
        let split = OnceLock::new();
        let _ = split.set(HostAudioDspSplit {
            worker,
            render_prod: Mutex::new(render_prod),
        });
        Self {
            split,
            last_render_ref_ms: AtomicU64::new(0),
        }
    }

    #[inline]
    fn ensure_started(&self) -> &HostAudioDspSplit {
        self.split.get_or_init(|| {
            let mut worker =
                IsolatedAudioDspWorker::spawn(Box::new(AdaptiveAec3Backend::new(true, true)));
            let render_prod = worker
                .take_render_ref_producer()
                .expect("fresh IsolatedAudioDspWorker must yield SpscRenderRefProducer");
            HostAudioDspSplit {
                worker,
                render_prod: Mutex::new(render_prod),
            }
        })
    }

    /// 仅允许由唯一的 `qlink-voice-mixer` 后台播放线程调用：喂入远端立体声 48 kHz PCM 参考流。
    /// 仅持 `render_prod` 独立短锁推入 SPSC，绝不触碰 `worker` 或被 `recv_clean_frame_timeout` 阻塞。
    pub fn feed_far_end_pcm(&self, pcm_stereo_48k: &[i16]) {
        if pcm_stereo_48k.len() < 2 {
            return;
        }
        let has_signal = pcm_stereo_48k.iter().any(|&s| s.unsigned_abs() >= 4);
        if has_signal {
            self.last_render_ref_ms
                .store(now_unix_ms().max(1), Ordering::Release);
        }
        let st = self.ensure_started();
        let mut prod = st.render_prod.lock().unwrap_or_else(|e| e.into_inner());
        for slice in pcm_stereo_48k.chunks(DSP_FRAME_SAMPLES_48K * 2) {
            let mut frame = DspAudioFrame::new();
            let mut count = 0usize;
            for lr in slice.chunks_exact(2) {
                frame.samples[count] =
                    ((i32::from(lr[0]) + i32::from(lr[1])) / 2) as i16;
                count += 1;
            }
            frame.len = count as u16;
            if frame.len > 0 {
                let _ = prod.try_feed_render_ref_frame(frame);
            }
        }
    }

    /// 判断远端语音播放是否在最近 `window_ms` 内活跃（`1500 ms` 窗口）。
    #[inline]
    pub fn is_far_end_active(&self, window_ms: u64) -> bool {
        let last = self.last_render_ref_ms.load(Ordering::Acquire);
        if last == 0 {
            return false;
        }
        now_unix_ms().saturating_sub(last) <= window_ms
    }

    /// 将 10ms（480 样本）单声道 Mid 切片送入独立 DSP 线程做远端回声消除。
    /// 全程仅调用 `worker` 的 `&self` 接口，不触碰 `render_prod` 锁。
    pub fn process_loopback_mid_10ms(&self, mid_480: &mut [i16]) -> bool {
        if mid_480.is_empty() || mid_480.len() > DSP_FRAME_SAMPLES_48K {
            return false;
        }
        if mid_480.iter().all(|&s| s.unsigned_abs() < 4) {
            return false;
        }
        let st = self.ensure_started();
        let frame = DspAudioFrame::from_slice(mid_480);
        if let Some(clean) = st
            .worker
            .process_mic_frame_sync(frame, Duration::from_millis(8))
        {
            let clean_slice = clean.as_slice();
            if clean_slice.len() == mid_480.len() {
                mid_480.copy_from_slice(clean_slice);
                return true;
            }
        }
        false
    }

    /// 对 20ms 立体声（交错 L/R）桌面 Loopback 帧执行 Mid/Side 保立体声回声剥离；
    /// 远端在最近 1500ms 内无语音时 100% 旁路直通（0 音色损失、0 CPU 开销）。
    pub fn process_loopback_stereo_20ms(&self, stereo_pcm: &mut [i16]) -> bool {
        if !self.is_far_end_active(FAR_END_ACTIVE_WINDOW_MS) {
            return false;
        }
        if stereo_pcm.iter().all(|&s| s.unsigned_abs() < 4) {
            return false;
        }
        let mut processed_any = false;
        for slice in stereo_pcm.chunks_exact_mut(DSP_FRAME_SAMPLES_48K * 2) {
            let mut mid = [0i16; DSP_FRAME_SAMPLES_48K];
            let mut side = [0i16; DSP_FRAME_SAMPLES_48K];
            let mut mid_in_sq = 0.0f64;
            let mut side_sq = 0.0f64;
            for (i, lr) in slice.chunks_exact(2).enumerate() {
                let l = i32::from(lr[0]);
                let r = i32::from(lr[1]);
                let m = (l + r) / 2;
                let s = (l - r) / 2;
                mid[i] = m as i16;
                side[i] = s as i16;
                mid_in_sq += (m as f64) * (m as f64);
                side_sq += (s as f64) * (s as f64);
            }
            if self.process_loopback_mid_10ms(&mut mid) {
                processed_any = true;
                let mut mid_out_sq = 0.0f64;
                for &m in &mid {
                    mid_out_sq += (m as f64) * (m as f64);
                }
                // 当 Mid 被深度抑回声至近静默且 Side 能量极小时，轻微压低扬声器左右失衡残余；
                // 真实立体声桌面音频（Side 能量显著或 Mid 未被抑制）100% 保持原 Side 声场。
                let side_gate = if mid_out_sq < mid_in_sq * 0.02 && side_sq < mid_in_sq * 0.04 {
                    0.25f32
                } else {
                    1.0f32
                };
                for (i, lr) in slice.chunks_exact_mut(2).enumerate() {
                    let m = i32::from(mid[i]);
                    let s = ((side[i] as f32) * side_gate).round() as i32;
                    lr[0] = (m + s).clamp(i16::MIN as i32, i16::MAX as i32) as i16;
                    lr[1] = (m - s).clamp(i16::MIN as i32, i16::MAX as i32) as i16;
                }
            }
        }
        processed_any
    }

    pub fn reset(&self) {
        self.last_render_ref_ms.store(0, Ordering::Release);
        if let Some(st) = self.split.get() {
            st.worker.reset();
        }
    }
}

/// Process-wide singleton audio fanout registry.
pub struct AudioRegistry {
    subscribers: Mutex<HashMap<String, AudioSubscriber>>,
    capture_running: AtomicBool,
    dsp_bridge: HostAudioDspBridge,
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
            dsp_bridge: HostAudioDspBridge::new(),
        }
    }

    /// 仅限 `qlink-voice-mixer` 单一后台播放线程调用，喂入远端语音播放参考流。
    pub fn feed_far_end_pcm(&self, pcm_stereo_48k: &[i16]) {
        self.dsp_bridge.feed_far_end_pcm(pcm_stereo_48k);
    }

    pub fn process_loopback_stereo_20ms(&self, stereo_pcm: &mut [i16]) -> bool {
        self.dsp_bridge.process_loopback_stereo_20ms(stereo_pcm)
    }

    #[cfg(test)]
    pub fn is_far_end_active(&self, window_ms: u64) -> bool {
        self.dsp_bridge.is_far_end_active(window_ms)
    }

    pub fn reset_dsp(&self) {
        self.dsp_bridge.reset();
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

    #[cfg(test)]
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
            captured_at: std::time::Instant::now(),
            data: Arc::from(b"opus".as_slice()),
        };
        assert_eq!(reg.fanout(AudioCodecChoice::Opus, opus_pkt), (1, 0));
        assert_eq!(sub_opus.rx.try_recv().unwrap().seq, 1);
        assert!(sub_adpcm.rx.try_recv().is_err());

        let adpcm_pkt = SharedAudioPacket {
            kind: qlink_proto::media::MEDIA_AUDIO_ADPCM,
            seq: 1,
            captured_at: std::time::Instant::now(),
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

    #[test]
    fn host_audio_dsp_bridge_bypasses_when_far_end_idle_and_cancels_stereo_echo_when_active() {
        let reg = AudioRegistry::new();
        // 1. 远端无人说话时：100% 旁路直通（逐比特无损）
        let orig: Vec<i16> = (0..1920)
            .map(|i| (((i as f32 * 0.17).sin()) * 9000.0) as i16)
            .collect();
        let mut bypassed = orig.clone();
        assert!(!reg.is_far_end_active(1500));
        assert!(!reg.process_loopback_stereo_20ms(&mut bypassed));
        assert_eq!(bypassed, orig, "idle far-end must bypass 100% bit-exact");

        // 2. 远端说话活跃时：Mid/Side 剥离远端单声道回声，同时保留本地纯立体声 Side 成分
        let mut lfsr = 0x5A3C_9175_u32;
        let mut lp = 0.0f32;
        let mut init_mid_pwr = 0.0f64;
        let mut final_mid_pwr = 0.0f64;
        for f in 0..80usize {
            let mut far_stereo = vec![0i16; 1920];
            let mut loopback_stereo = vec![0i16; 1920];
            for i in 0..960usize {
                let bit = ((lfsr >> 0) ^ (lfsr >> 2) ^ (lfsr >> 3) ^ (lfsr >> 5)) & 1;
                lfsr = (lfsr >> 1) | (bit << 15);
                let white = if (lfsr & 1) == 0 { 1.0f32 } else { -1.0f32 };
                lp = lp * 0.72 + white * 0.28;
                let s = (lp * 16_000.0) as i16;
                far_stereo[2 * i] = s;
                far_stereo[2 * i + 1] = s;
                // 模拟扬声器回传给 Loopback 的 0.65 倍远端语音回声
                let echo = (f32::from(s) * 0.65) as i16;
                loopback_stereo[2 * i] = echo;
                loopback_stereo[2 * i + 1] = echo;
            }
            reg.feed_far_end_pcm(&far_stereo);
            assert!(reg.is_far_end_active(1500));
            let processed = reg.process_loopback_stereo_20ms(&mut loopback_stereo);
            assert!(processed, "active far-end must engage HostAudioDspBridge");
            let pwr: f64 = loopback_stereo
                .iter()
                .map(|&s| f64::from(s) * f64::from(s))
                .sum::<f64>()
                / loopback_stereo.len() as f64;
            if f < 2 {
                init_mid_pwr += pwr / 2.0;
            }
            if f >= 70 {
                final_mid_pwr += pwr / 10.0;
            }
        }
        let erle_db = 10.0 * (init_mid_pwr / final_mid_pwr.max(1.0)).log10();
        assert!(
            erle_db >= 20.0,
            "HostAudioDspBridge Mid/Side must cancel >= 20 dB loopback echo, got {erle_db:.2} dB"
        );

        // 3. 静音帧必须保持 < 4 静音省流门限不被 CNG 污染
        let mut silence = vec![2i16; 1920];
        let _ = reg.process_loopback_stereo_20ms(&mut silence);
        assert!(silence.iter().all(|&s| s.unsigned_abs() < 4));
    }

    #[test]
    fn host_audio_dsp_bridge_feed_never_blocks_on_loopback_8ms_timeout() {
        use qlink_media::audio_dsp::AudioDspBackend;
        use std::sync::atomic::AtomicBool;
        use std::time::Instant;

        // 构造一个每次处理耗时 18ms 的慢速后端，强制 `process_loopback_mid_10ms` 触发 8ms 接收超时，
        // 并发验证 `feed_far_end_pcm` 绝不会被 `recv_clean_frame_timeout(8ms)` 锁死！
        struct SlowMicBackend;
        impl AudioDspBackend for SlowMicBackend {
            fn name(&self) -> &'static str {
                "slow-mic-test"
            }
            fn feed_render_ref(&mut self, _render_mono_48k: &[i16]) {}
            fn process_capture_mic(&mut self, _mic_mono_48k: &mut [i16]) {
                std::thread::sleep(Duration::from_millis(18));
            }
            fn reset(&mut self) {}
        }

        let bridge = Arc::new(HostAudioDspBridge::with_worker(
            IsolatedAudioDspWorker::spawn(Box::new(SlowMicBackend)),
        ));
        let stop = Arc::new(AtomicBool::new(false));
        let b_loop = bridge.clone();
        let s_loop = stop.clone();

        let loopback_thread = std::thread::spawn(move || {
            let mut mid = [500i16; DSP_FRAME_SAMPLES_48K];
            for _ in 0..15 {
                if s_loop.load(Ordering::Acquire) {
                    break;
                }
                let _ = b_loop.process_loopback_mid_10ms(&mut mid);
            }
        });

        // 略等片刻确保 loopback 线程已进入 `recv_clean_frame_timeout(8ms)` 阻塞等待
        std::thread::sleep(Duration::from_millis(12));

        let far_stereo = [1200i16; DSP_FRAME_SAMPLES_48K * 2];
        let mut max_feed_elapsed = Duration::ZERO;
        for _ in 0..200 {
            let t0 = Instant::now();
            bridge.feed_far_end_pcm(&far_stereo);
            let dt = t0.elapsed();
            if dt > max_feed_elapsed {
                max_feed_elapsed = dt;
            }
            std::thread::sleep(Duration::from_micros(200));
        }

        stop.store(true, Ordering::Release);
        loopback_thread.join().unwrap();

        assert!(
            max_feed_elapsed < Duration::from_millis(1),
            "feed_far_end_pcm must stay < 1ms without blocking on 8ms loopback recv timeout, got {max_feed_elapsed:?}"
        );
    }
}
