import AVFoundation

/// Low-latency 48kHz Stereo/Mono PCM audio player using AVAudioEngine.
/// Runs all CoreAudio / AVAudioSession operations on a dedicated serial queue with
/// generation-fenced reset on reconnect and bounded buffering so stale buffers from a
/// previous session NEVER cause 10-14s post-reconnect silence or fade-chop artifacts.
final class LowLatencyAudioEngine {
    private let engine = AVAudioEngine()
    private let player = AVAudioPlayerNode()
    private let audioQueue = DispatchQueue(label: "io.qlink.ios.audio", qos: .userInitiated)
    private let stateLock = NSLock()
    private var format: AVAudioFormat?
    private var nodeAttached = false
    private var needsReconnect = true
    private var started = false
    private var pendingBuffers: Int = 0
    private var maxPendingBuffers: Int = 24
    private var needsFadeIn: Bool = true
    private var lastWriteUptime: TimeInterval = 0
    private var generation: UInt64 = 0
    private var interruptionObserver: NSObjectProtocol?
    private var configChangeObserver: NSObjectProtocol?
    private var routeChangeObserver: NSObjectProtocol?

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
                    if self.nodeAttached && !self.needsReconnect && self.format != nil && self.player.engine === self.engine {
                        try? AVAudioSession.sharedInstance().setActive(true)
                        if (try? self.engine.start()) != nil && self.engine.isRunning {
                            self.player.play()
                        } else {
                            self.started = false
                            self.needsReconnect = true
                        }
                    } else {
                        self.started = false
                        self.needsReconnect = true
                    }
                }
            }
        }
        configChangeObserver = NotificationCenter.default.addObserver(
            forName: .AVAudioEngineConfigurationChange,
            object: engine,
            queue: nil
        ) { [weak self] _ in
            guard let self else { return }
            self.audioQueue.async {
                // CoreAudio invalidates internal graph connections on configuration change
                // (Bluetooth / Screen Recording / Mic toggle / PiP). Force full reconnect on next
                // writePcm so player.play() NEVER throws Obj-C NSInternalInconsistencyException!
                self.player.stop()
                self.engine.stop()
                self.engine.reset()
                self.format = nil
                self.started = false
                self.needsReconnect = true
            }
        }
        routeChangeObserver = NotificationCenter.default.addObserver(
            forName: AVAudioSession.routeChangeNotification,
            object: nil,
            queue: nil
        ) { [weak self] _ in
            guard let self else { return }
            self.audioQueue.async {
                guard self.started else { return }
                if !self.engine.isRunning {
                    if self.nodeAttached && !self.needsReconnect && self.format != nil && self.player.engine === self.engine {
                        try? AVAudioSession.sharedInstance().setActive(true)
                        if (try? self.engine.start()) != nil && self.engine.isRunning {
                            self.player.play()
                        } else {
                            self.started = false
                            self.needsReconnect = true
                        }
                    } else {
                        self.started = false
                        self.needsReconnect = true
                    }
                }
            }
        }
    }

    deinit {
        if let obs = interruptionObserver {
            NotificationCenter.default.removeObserver(obs)
        }
        if let obs = configChangeObserver {
            NotificationCenter.default.removeObserver(obs)
        }
        if let obs = routeChangeObserver {
            NotificationCenter.default.removeObserver(obs)
        }
        player.stop()
        engine.stop()
    }

    /// Resets engine & generation immediately when starting a new connection or reconnecting,
    /// discarding any unplayed buffers or completion callbacks from the previous session.
    func resetForNewSession() {
        stateLock.lock()
        generation &+= 1
        let targetGen = generation
        pendingBuffers = 0
        needsFadeIn = true
        lastWriteUptime = 0
        stateLock.unlock()

        audioQueue.async { [weak self] in
            guard let self else { return }
            self.stateLock.lock()
            let stillCurrent = (self.generation == targetGen)
            self.stateLock.unlock()
            guard stillCurrent else { return }
            if self.started {
                self.player.stop()
                self.player.reset()
                self.engine.stop()
                self.started = false
            }
        }
    }

    /// Non-blocking enqueue safe to call directly from Rust FFI threads.
    func writePcm(sampleRate: UInt32, channels: UInt16, samples: [Int16]) {
        guard !samples.isEmpty else { return }
        let now = ProcessInfo.processInfo.systemUptime

        stateLock.lock()
        if pendingBuffers >= maxPendingBuffers {
            // Drop excess packet cleanly to keep audio latency bounded (<200ms)
            needsFadeIn = true
            stateLock.unlock()
            return
        }
        // Only apply smooth 3ms fade-in after genuine silence/underrun (empty queue + >= 240ms gap)
        // or reset/drop; normal 5G cellular jitter (40-200ms) plays continuously without fade-chop!
        let genuineGap = pendingBuffers == 0 && lastWriteUptime > 0 && (now - lastWriteUptime) > 0.240
        let applyFade = needsFadeIn || genuineGap
        needsFadeIn = false
        lastWriteUptime = now
        pendingBuffers += 1
        let enqueueGen = generation
        stateLock.unlock()

        audioQueue.async { [weak self] in
            guard let self else { return }
            self.stateLock.lock()
            let validGen = (self.generation == enqueueGen)
            self.stateLock.unlock()
            guard validGen else { return }

            let chCount = max(1, min(2, Int(channels)))
            let wantSr = Double(sampleRate)
            let wantCh = AVAudioChannelCount(chCount)
            if !self.started || self.needsReconnect || self.format?.sampleRate != wantSr || self.format?.channelCount != wantCh {
                self.setupLocked(sampleRate: wantSr, channels: wantCh)
            }
            guard self.started, !self.needsReconnect, self.nodeAttached, self.player.engine === self.engine, let fmt = self.format else {
                self.decrementPending(expectedGen: enqueueGen)
                return
            }
            let stride = Int(fmt.channelCount)
            let frameCount = AVAudioFrameCount(samples.count / max(1, stride))
            guard frameCount > 0,
                  let buf = AVAudioPCMBuffer(pcmFormat: fmt, frameCapacity: frameCount),
                  let ch0 = buf.floatChannelData?[0] else {
                self.decrementPending(expectedGen: enqueueGen)
                return
            }
            buf.frameLength = frameCount
            let ch1 = stride >= 2 ? buf.floatChannelData?[1] : nil
            let scale: Float = 1.0 / 32768.0
            let rampFrames = applyFade ? min(144, Int(frameCount)) : 0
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
            guard self.engine.isRunning && self.nodeAttached && !self.needsReconnect && self.player.engine === self.engine else {
                self.started = false
                self.needsReconnect = true
                self.decrementPending(expectedGen: enqueueGen)
                return
            }
            if !self.player.isPlaying {
                self.player.play()
            }
            self.player.scheduleBuffer(buf) { [weak self] in
                self?.decrementPending(expectedGen: enqueueGen)
            }
        }
    }

    private func decrementPending(expectedGen: UInt64) {
        stateLock.lock()
        if generation == expectedGen && pendingBuffers > 0 {
            pendingBuffers -= 1
        }
        stateLock.unlock()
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
        if needsReconnect || format?.sampleRate != fmt.sampleRate || format?.channelCount != fmt.channelCount {
            player.stop()
            if engine.isRunning {
                engine.stop()
            }
            engine.disconnectNodeOutput(player)
            engine.connect(player, to: engine.mainMixerNode, format: fmt)
            format = fmt
        }
        do {
            engine.prepare()
            try engine.start()
            guard engine.isRunning else {
                started = false
                needsReconnect = true
                return
            }
            player.play()
            started = true
            needsReconnect = false
        } catch {
            started = false
            needsReconnect = true
        }
    }

    func stop() {
        resetForNewSession()
    }
}
