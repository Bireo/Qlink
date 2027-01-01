//! One WASAPI owner for the viewer lifetime. The DSP render-reference producer
//! stays on this thread when a transport disconnects or the output device changes.
use crate::decode_session::{accepted_audio_tick, AudioClockReceipt, Unwrap32};
use qlink_core::viewer::AudioDatagram;
use qlink_media::audio_dsp::{DspAudioFrame, SpscRenderRefProducer, DSP_FRAME_SAMPLES_48K};
use qlink_media::audio_jitter::OrderedAudioReceiver;
use qlink_media::av_sync::{DriftAdaptiveResampler, SessionClock};
use qlink_win_codec::audio::{AudioReopen, WasapiPlayer};
use qlink_win_codec::timer::{MediaTimingActivity, MmcssGuard};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tokio::sync::mpsc;

pub enum Command {
    Connect(u64, mpsc::Receiver<AudioDatagram>),
    MuteChanged,
    Disconnect,
}

pub struct Output {
    pub live_epoch: Arc<AtomicU64>,
    pub muted: Arc<AtomicBool>,
    pub clock: Arc<SessionClock>,
    pub receipt: Arc<Mutex<Option<AudioClockReceipt>>>,
    pub render_ref: Option<SpscRenderRefProducer>,
}

impl Output {
    pub fn spawn(mut self) -> mpsc::UnboundedSender<Command> {
        let (tx, mut commands) = mpsc::unbounded_channel();
        std::thread::spawn(move || {
            let Ok(runtime) = tokio::runtime::Builder::new_current_thread()
                .enable_time()
                .build()
            else {
                tracing::warn!("Unable to create audio playback runtime");
                return;
            };
            let _priority = MmcssGuard::enter("Pro Audio");
            runtime.block_on(async {
                let mut stream: Option<Stream> = None;
                loop {
                    let command = if let Some(active) = stream.as_mut() {
                        tokio::select! {
                            biased;
                            command = commands.recv() => command,
                            frames = active.receive() => {
                                if let Some(frames) = frames {
                                    active.play(&mut self, frames);
                                    continue;
                                }
                                Some(Command::Disconnect)
                            }
                        }
                    } else {
                        commands.recv().await
                    };
                    self.publish(None);
                    if let Some(producer) = &self.render_ref {
                        producer.reset();
                    }
                    match command {
                        Some(Command::Connect(epoch, rx)) => stream = Some(Stream::new(epoch, rx)),
                        Some(Command::Disconnect) => stream = None,
                        Some(Command::MuteChanged) => {
                            if let Some(active) = stream.as_mut() {
                                active.discard();
                                active.jitter = OrderedAudioReceiver::new();
                                for _ in 0..active.rx.len() {
                                    let _ = active.rx.try_recv();
                                }
                            }
                        }
                        None => break,
                    }
                }
            });
        });
        tx
    }

    fn enabled(&self, epoch: u64) -> bool {
        self.live_epoch.load(Ordering::Acquire) == epoch && !self.muted.load(Ordering::Acquire)
    }

    fn publish(&self, value: Option<AudioClockReceipt>) {
        if let Ok(mut slot) = self.receipt.lock() {
            *slot = value.filter(|r| self.enabled(r.epoch));
        }
    }
}

struct Stream {
    epoch: u64,
    rx: mpsc::Receiver<AudioDatagram>,
    jitter: OrderedAudioReceiver,
    clock: Unwrap32,
    timer: tokio::time::Interval,
    activity: MediaTimingActivity,
    reopen: AudioReopen,
    device: Option<WasapiPlayer>,
    resampler: DriftAdaptiveResampler,
    stereo: Vec<i16>,
    reference: DspAudioFrame,
}

impl Stream {
    fn new(epoch: u64, rx: mpsc::Receiver<AudioDatagram>) -> Self {
        let mut timer = tokio::time::interval(Duration::from_millis(10));
        timer.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        Self {
            epoch,
            rx,
            jitter: OrderedAudioReceiver::new(),
            clock: Unwrap32::default(),
            timer,
            activity: MediaTimingActivity::default(),
            reopen: AudioReopen::default(),
            device: None,
            resampler: DriftAdaptiveResampler::new(),
            stereo: Vec::with_capacity(2048),
            reference: DspAudioFrame::new(),
        }
    }

    async fn receive(&mut self) -> Option<Vec<Vec<i16>>> {
        tokio::select! {
            packet = self.rx.recv() => {
                let p = packet?;
                Some(self.jitter.push_packet(p.kind, p.seq, p.timestamp_48k, &p.payload, Instant::now()))
            }
            _ = self.timer.tick(), if self.jitter.buffered() > 0 => {
                Some(self.jitter.drain_ready(Instant::now()))
            }
            _ = tokio::time::sleep(Duration::from_millis(500)), if self.activity.is_active() => {
                self.activity.check_quiet();
                Some(Vec::new())
            }
        }
    }

    fn discard(&mut self) {
        self.device = None;
        self.activity.clear();
        self.resampler.reset();
        self.reference.len = 0;
    }

    fn play(&mut self, owner: &mut Output, frames: Vec<Vec<i16>>) {
        if frames.is_empty() {
            return;
        }
        let tick = self
            .jitter
            .last_output_tick_48k()
            .and_then(|raw| self.clock.push_from_origin(raw));
        if !owner.enabled(self.epoch) {
            return;
        }
        // Recover from long scheduling stalls without playing the entire backlog.
        if self.rx.len() > 12 {
            return;
        }
        let changed = self
            .device
            .as_mut()
            .is_some_and(WasapiPlayer::default_device_changed);
        if changed
            || self
                .device
                .as_ref()
                .is_some_and(|p| p.buffered_ms() > 125.0)
        {
            self.discard();
            owner.publish(None);
            if let Some(producer) = &owner.render_ref {
                producer.reset();
            }
        }
        if self.device.is_none() {
            self.device = self.reopen.open("viewer playback", WasapiPlayer::open);
        }
        let Some(device) = self.device.as_ref() else {
            return;
        };
        let buffered_ms = device.buffered_ms();
        if buffered_ms > 5.0 {
            self.resampler
                .update_from_buffer_error_ms(buffered_ms - 45.0);
        }
        let count = frames.len();
        let skip = if count > 5 { count - 2 } else { 0 };
        for (index, pcm) in frames.into_iter().enumerate().skip(skip) {
            if !owner.enabled(self.epoch) {
                break;
            }
            self.resampler.process_stereo(&pcm, &mut self.stereo);
            let written = match device.write_samples_counted(&self.stereo) {
                Ok(queued) => queued,
                Err(error) => {
                    self.reopen.failed("viewer playback", &error);
                    self.discard();
                    owner.publish(None);
                    if let Some(producer) = &owner.render_ref {
                        producer.reset();
                    }
                    return;
                }
            };
            if written > 0 {
                self.reopen.recovered("viewer playback");
                self.activity.observe();
                if let Some(producer) = owner.render_ref.as_mut() {
                    // Preserve the residual 10ms reference across 959/961-frame drift corrections.
                    for pair in self.stereo[..written as usize * 2].chunks_exact(2) {
                        let offset = usize::from(self.reference.len);
                        self.reference.samples[offset] =
                            ((i32::from(pair[0]) + i32::from(pair[1])) / 2) as i16;
                        self.reference.len += 1;
                        if offset + 1 == DSP_FRAME_SAMPLES_48K {
                            let _ = producer
                                .try_feed_render_ref_frame(std::mem::take(&mut self.reference));
                        }
                    }
                }
            }
            if index + 1 == count {
                // The packet starts at tick. Subtract the *remaining* endpoint
                // queue from its end to estimate the sample currently playing.
                let receipt =
                    accepted_audio_tick(tick, self.stereo.len(), written).and_then(|start| {
                        let queued = u64::from(device.queued_frames().ok()?);
                        let end = start.saturating_add((pcm.len() / 2) as u64);
                        Some(AudioClockReceipt {
                            epoch: self.epoch,
                            pts_us: SessionClock::samples_48k_to_us(end.saturating_sub(queued)),
                            wall_us: owner.clock.now_us(),
                        })
                    });
                owner.publish(receipt);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn output_enabled_and_publish_gate_on_live_epoch_and_mute() {
        let live_epoch = Arc::new(AtomicU64::new(7));
        let muted = Arc::new(AtomicBool::new(false));
        let receipt = Arc::new(Mutex::new(None));
        let output = Output {
            live_epoch: live_epoch.clone(),
            muted: muted.clone(),
            clock: Arc::new(SessionClock::new()),
            receipt: receipt.clone(),
            render_ref: None,
        };

        assert!(!output.enabled(6));
        assert!(output.enabled(7));

        // Stale epoch receipt must be rejected.
        output.publish(Some(AudioClockReceipt {
            epoch: 6,
            pts_us: 10_000,
            wall_us: 20_000,
        }));
        assert!(receipt.lock().unwrap().is_none());

        // Matching live epoch publishes cleanly.
        output.publish(Some(AudioClockReceipt {
            epoch: 7,
            pts_us: 30_000,
            wall_us: 40_000,
        }));
        assert_eq!(receipt.lock().unwrap().unwrap().pts_us, 30_000);

        // Muting rejects/clears receipt publication.
        muted.store(true, Ordering::Release);
        assert!(!output.enabled(7));
        output.publish(Some(AudioClockReceipt {
            epoch: 7,
            pts_us: 50_000,
            wall_us: 60_000,
        }));
        assert!(receipt.lock().unwrap().is_none());
    }

    #[tokio::test(flavor = "current_thread")]
    async fn stream_discard_clears_reference_and_resampler_state() {
        let (_tx, rx) = mpsc::channel(4);
        let mut stream = Stream::new(3, rx);
        stream.reference.len = 120;
        stream.activity.observe();
        assert!(stream.activity.is_active());
        stream.discard();
        assert_eq!(stream.reference.len, 0);
        assert!(!stream.activity.is_active());
    }
}
