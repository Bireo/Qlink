import AVFoundation

/// Low-latency 48kHz Stereo/Mono PCM audio player using AVAudioEngine.
/// Runs all CoreAudio / AVAudioSession operations on a dedicated serial queue with a strict
/// bounded pending-buffer cap so Rust FFI callbacks and the UI Main Thread NEVER block or deadlock.
final class LowLatencyAudioEngine {
    private let engine = AVAudioEngine()
    private let player = AVAudioPlayerNode()
    private let audioQueue = DispatchQueue(label: "io.qlink.ios.audio", qos: .userInitiated)
    private let countLock = NSLock()
    private var format: AVAudioFormat?
    private var nodeAttached = false
    private var started = false
    private var pendingBuffers: Int = 0
    private var maxPendingBuffers: Int = 6
    private var needsFadeIn: Bool = true
    private var interruptionObserver: NSObjectProtocol?

    init() {
        interruptionObserver = NotificationCenter.default.addObserver(
            forName: AVAudioSession.interruptionNotification,
            object: nil,
            queue: nil
        ) { [weak self] note in
            guard let self,
                  let typeVal = note.userInfo?[AVAudioSessionInterruptionTypeKey] as? UInt,
                  let type = AVAudioSession.InterruptionType(rawValue: typeVal) else { return }
            self.audioQueue.async {
                if type == .began {
                    if self.started {
                        self.player.pause()
                        self.engine.pause()
                    }
                } else if type == .ended, self.started {
                    try? AVAudioSession.sharedInstance().setActive(true)
                    try? self.engine.start()
                    self.player.play()
                }
            }
        }
    }

    deinit {
        if let obs = interruptionObserver {
            NotificationCenter.default.removeObserver(obs)
        }
    }

    /// Non-blocking enqueue safe to call directly from Rust FFI threads.
    func writePcm(sampleRate: UInt32, channels: UInt16, samples: [Int16]) {
        guard !samples.isEmpty else { return }
        countLock.lock()
        if pendingBuffers >= maxPendingBuffers {
            // Drop excess packet cleanly to keep audio latency bounded (<120ms) and prevent memory bloat
            needsFadeIn = true
            countLock.unlock()
            return
        }
        let applyFade = needsFadeIn || pendingBuffers == 0
        needsFadeIn = false
        pendingBuffers += 1
        countLock.unlock()

        audioQueue.async { [weak self] in
            guard let self else { return }
            let chCount = max(1, min(2, Int(channels)))
            if !self.started {
                self.setupLocked(sampleRate: Double(sampleRate), channels: AVAudioChannelCount(chCount))
            }
            guard self.started, let fmt = self.format else {
                self.decrementPending()
                return
            }
            let stride = Int(fmt.channelCount)
            let frameCount = AVAudioFrameCount(samples.count / max(1, stride))
            guard frameCount > 0,
                  let buf = AVAudioPCMBuffer(pcmFormat: fmt, frameCapacity: frameCount),
                  let ch0 = buf.floatChannelData?[0] else {
                self.decrementPending()
                return
            }
            buf.frameLength = frameCount
            let ch1 = stride >= 2 ? buf.floatChannelData?[1] : nil
            let scale: Float = 1.0 / 32768.0
            let rampFrames = applyFade ? min(48, Int(frameCount)) : 0
            for i in 0..<Int(frameCount) {
                let base = i * stride
                let gain: Float = (rampFrames > 0 && i < rampFrames) ? (Float(i) / Float(rampFrames)) : 1.0
                ch0[i] = Float(samples[base]) * scale * gain
                if let ch1, base + 1 < samples.count {
                    ch1[i] = Float(samples[base + 1]) * scale * gain
                }
            }
            if !self.engine.isRunning {
                try? self.engine.start()
            }
            if !self.player.isPlaying {
                self.player.play()
            }
            self.player.scheduleBuffer(buf) { [weak self] in
                self?.decrementPending()
            }
        }
    }

    private func decrementPending() {
        countLock.lock()
        if pendingBuffers > 0 { pendingBuffers -= 1 }
        countLock.unlock()
    }

    private func setupLocked(sampleRate: Double, channels: AVAudioChannelCount) {
        let session = AVAudioSession.sharedInstance()
        try? session.setCategory(.playback, mode: .default, options: [.mixWithOthers])
        try? session.setPreferredIOBufferDuration(0.010)
        try? session.setActive(true)

        guard let fmt = AVAudioFormat(standardFormatWithSampleRate: sampleRate, channels: channels) else {
            return
        }
        if !nodeAttached {
            engine.attach(player)
            nodeAttached = true
        }
        if format?.sampleRate != fmt.sampleRate || format?.channelCount != fmt.channelCount {
            engine.disconnectNodeOutput(player)
            engine.connect(player, to: engine.mainMixerNode, format: fmt)
            format = fmt
        }
        do {
            try engine.start()
            player.play()
            started = true
        } catch {
            started = false
        }
    }

    func stop() {
        audioQueue.async { [weak self] in
            guard let self else { return }
            if self.started {
                self.player.stop()
                self.player.reset()
                self.engine.stop()
                self.started = false
            }
            self.countLock.lock()
            self.pendingBuffers = 0
            self.countLock.unlock()
        }
    }
}
