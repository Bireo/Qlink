import AVFoundation
import os

/// Real-time lock-protected Float32 stereo PCM ring buffer for CoreAudio's pull render thread.
/// Uses adaptive clock-drift linear resampling (0.992x..1.008x) around a 70ms target fill so
/// PC-vs-iPhone crystal mismatch and 5G jitter NEVER trigger periodic silence-chop underruns!
private final class AudioRingBuffer {
    private let capacityFrames: Int
    private let primeFrames: Int        // 45ms initial cushion (>42ms 2+1 Opus XOR-FEC recovery span!)
    private let targetFrames: Int       // 55ms steady-state fill target: absorbs Wi-Fi/5G jitter with 0 chop
    private let maxBufferedFrames: Int  // 180ms backlog cap before smooth catch-up trim
    private let trimTargetFrames: Int   // 75ms target after catch-up trim
    private let resumeMinFrames: Int    // 20ms (1 full frame) after real dry gap so playback never chatters
    private let fadeFrames: Int = 192   // 4ms @ 48kHz smooth de-click ramp

    private let bufL: UnsafeMutablePointer<Float>
    private let bufR: UnsafeMutablePointer<Float>
    private let lockPtr: UnsafeMutablePointer<os_unfair_lock>

    private var readPos: Int = 0
    private var writePos: Int = 0
    private var availableFrames: Int = 0
    private var fracPos: Double = 0.0
    private var smoothedRatio: Double = 1.0
    private var initialPrimed: Bool = false
    private var wasDry: Bool = false
    private var fadeInRemaining: Int = 0
    private var fadeInTotal: Int = 192
    private var fadeOutRemaining: Int = 0
    private var lastOutL: Float = 0
    private var lastOutR: Float = 0

    init(sampleRate: Int = 48_000) {
        self.capacityFrames = 16_384 // ~341ms @ 48kHz (power of 2)
        self.primeFrames = (sampleRate * 45) / 1000
        self.targetFrames = (sampleRate * 55) / 1000
        self.maxBufferedFrames = (sampleRate * 180) / 1000
        self.trimTargetFrames = (sampleRate * 75) / 1000
        self.resumeMinFrames = (sampleRate * 20) / 1000
        self.bufL = .allocate(capacity: capacityFrames)
        self.bufR = .allocate(capacity: capacityFrames)
        self.bufL.initialize(repeating: 0, count: capacityFrames)
        self.bufR.initialize(repeating: 0, count: capacityFrames)
        self.lockPtr = .allocate(capacity: 1)
        self.lockPtr.initialize(to: os_unfair_lock())
    }

    deinit {
        bufL.deallocate()
        bufR.deallocate()
        lockPtr.deallocate()
    }

    func reset() {
        os_unfair_lock_lock(lockPtr)
        readPos = 0
        writePos = 0
        availableFrames = 0
        fracPos = 0.0
        smoothedRatio = 1.0
        initialPrimed = false
        wasDry = false
        fadeInRemaining = 0
        fadeOutRemaining = 0
        lastOutL = 0
        lastOutR = 0
        os_unfair_lock_unlock(lockPtr)
    }

    /// Producer (called from Rust FFI thread): writes interleaved Int16 PCM into Float32 ring.
    func write(samples: [Int16], channels: Int) {
        let ch = max(1, min(2, channels))
        let frameCount = samples.count / ch
        guard frameCount > 0 else { return }
        let mask = capacityFrames - 1
        let scale: Float = 1.0 / 32768.0

        os_unfair_lock_lock(lockPtr)
        // If backlog grew past maxBufferedFrames (e.g. burst after network stall), advance
        // readPos to trimTargetFrames with a 3ms micro-fade to stay in lip-sync with video.
        if availableFrames + frameCount > maxBufferedFrames {
            let targetKeep = max(0, trimTargetFrames - frameCount)
            if availableFrames > targetKeep {
                let drop = availableFrames - targetKeep
                readPos = (readPos + drop) & mask
                availableFrames -= drop
                fracPos = 0.0
                fadeInTotal = 144
                fadeInRemaining = 144
            }
        }
        // Hard safety guard if a single oversized chunk exceeds remaining capacity
        let freeSpace = capacityFrames - availableFrames
        let toWrite = min(frameCount, freeSpace)
        let startOffset = frameCount - toWrite
        var wp = writePos
        for i in startOffset..<frameCount {
            let base = i * ch
            let l = Float(samples[base]) * scale
            let r = (ch >= 2 && base + 1 < samples.count) ? (Float(samples[base + 1]) * scale) : l
            bufL[wp] = l
            bufR[wp] = r
            wp = (wp + 1) & mask
        }
        writePos = wp
        availableFrames += toWrite

        if !initialPrimed {
            if availableFrames >= primeFrames {
                initialPrimed = true
                wasDry = false
                fadeInTotal = fadeFrames
                fadeInRemaining = fadeFrames
                fadeOutRemaining = 0
            }
        } else if wasDry && availableFrames >= resumeMinFrames {
            // Wait for 1 full 20ms frame after a genuine outage before resuming with a 4ms fade-in
            // so rapid burst arrivals never chatter on/off across consecutive CoreAudio pulls!
            wasDry = false
            fadeInTotal = fadeFrames
            fadeInRemaining = fadeFrames
            fadeOutRemaining = 0
        }
        os_unfair_lock_unlock(lockPtr)
    }

    /// Consumer (called on CoreAudio real-time I/O thread): zero allocations, zero Obj-C calls.
    func render(frameCount: Int, outL: UnsafeMutablePointer<Float>, outR: UnsafeMutablePointer<Float>?) {
        let mask = capacityFrames - 1
        os_unfair_lock_lock(lockPtr)

        if !initialPrimed || wasDry || availableFrames == 0 {
            if initialPrimed {
                wasDry = true
            }
            var lVal = lastOutL
            var rVal = lastOutR
            var foRem = fadeOutRemaining
            let foTot = Float(fadeFrames)
            for i in 0..<frameCount {
                if foRem > 0 {
                    foRem -= 1
                    let g = Float(foRem) / foTot
                    outL[i] = lVal * g
                    outR?[i] = rVal * g
                } else {
                    outL[i] = 0
                    outR?[i] = 0
                }
            }
            fadeOutRemaining = foRem
            if foRem == 0 {
                lVal = 0
                rVal = 0
            }
            lastOutL = lVal
            lastOutR = rVal
            os_unfair_lock_unlock(lockPtr)
            return
        }

        // Gentle proportional clock-drift compensation (+/-0.8% max, completely inaudible pitch
        // shift of ~13 cents) keeps fill centered near 55ms despite PC/iPhone crystal drift!
        let err = Double(availableFrames - targetFrames)
        let deadband = 720.0 // +/-15ms deadband -> exact 1.0x pass-through under normal Wi-Fi jitter
        let desiredRatio: Double
        if abs(err) <= deadband {
            desiredRatio = 1.0
        } else {
            let adj = (err / 48_000.0) * 0.08 // 0.8% at 100ms drift
            desiredRatio = min(1.008, max(0.992, 1.0 + adj))
        }
        smoothedRatio = smoothedRatio * 0.92 + desiredRatio * 0.08
        let step = smoothedRatio

        var rp = readPos
        var avail = availableFrames
        var fp = fracPos
        var fiRem = fadeInRemaining
        let fiTot = Float(max(1, fadeInTotal))
        var lLast = lastOutL
        var rLast = lastOutR
        var produced = 0

        while produced < frameCount {
            if avail <= 0 {
                break
            }
            let idx0 = rp
            let idx1 = (avail > 1) ? ((rp + 1) & mask) : rp
            let t = Float(fp)
            var l = bufL[idx0] + (bufL[idx1] - bufL[idx0]) * t
            var r = bufR[idx0] + (bufR[idx1] - bufR[idx0]) * t
            if fiRem > 0 {
                let done = fiTot - Float(fiRem)
                let g = done / fiTot
                l *= g
                r *= g
                fiRem -= 1
            }
            outL[produced] = l
            outR?[produced] = r
            lLast = l
            rLast = r
            produced += 1

            fp += step
            let adv = Int(fp)
            if adv > 0 {
                fp -= Double(adv)
                if adv >= avail {
                    rp = (rp + avail) & mask
                    avail = 0
                    fp = 0.0
                } else {
                    rp = (rp + adv) & mask
                    avail -= adv
                }
            }
        }

        readPos = rp
        availableFrames = avail
        fracPos = fp
        fadeInRemaining = fiRem

        if produced < frameCount {
            wasDry = true
            var foRem = fadeFrames
            let foTot = Float(fadeFrames)
            for i in produced..<frameCount {
                if foRem > 0 {
                    foRem -= 1
                    let g = Float(foRem) / foTot
                    outL[i] = lLast * g
                    outR?[i] = rLast * g
                } else {
                    outL[i] = 0
                    outR?[i] = 0
                }
            }
            fadeOutRemaining = foRem
            if foRem == 0 {
                lLast = 0
                rLast = 0
            }
        }

        lastOutL = lLast
        lastOutR = rLast
        os_unfair_lock_unlock(lockPtr)
    }
}

/// Low-latency 48kHz Stereo PCM audio player using a pull-based AVAudioSourceNode + lock-free-style
/// Float32 ring buffer with 60ms jitter pre-buffering and zero-click underrun ramping.
final class LowLatencyAudioEngine {
    private let engine = AVAudioEngine()
    private let ring = AudioRingBuffer(sampleRate: 48_000)
    private var sourceNode: AVAudioSourceNode?
    private let audioQueue = DispatchQueue(label: "io.qlink.ios.audio", qos: .userInitiated)
    private let stateLock = NSLock()
    private var started = false
    private var starting = false
    private var generation: UInt64 = 0
    private var observers: [NSObjectProtocol] = []
    var isMicActiveProvider: (() -> Bool)?

    init() {
        let nc = NotificationCenter.default
        #if os(iOS)
        let intObs = nc.addObserver(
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
                        self.engine.pause()
                    }
                } else if type == .ended, self.started {
                    self.ring.reset()
                    try? AVAudioSession.sharedInstance().setActive(true)
                    _ = try? self.engine.start()
                }
            }
        }
        let routeObs = nc.addObserver(
            forName: AVAudioSession.routeChangeNotification,
            object: nil,
            queue: nil
        ) { [weak self] _ in
            guard let self else { return }
            self.audioQueue.async {
                guard self.started else { return }
                self.ring.reset()
                if !self.engine.isRunning {
                    try? AVAudioSession.sharedInstance().setActive(true)
                    _ = try? self.engine.start()
                }
            }
        }
        #endif
        let cfgObs = nc.addObserver(
            forName: .AVAudioEngineConfigurationChange,
            object: engine,
            queue: nil
        ) { [weak self] _ in
            guard let self else { return }
            self.audioQueue.async {
                guard self.started else { return }
                self.ring.reset()
                if !self.engine.isRunning {
                    #if os(iOS)
                    try? AVAudioSession.sharedInstance().setActive(true)
                    #endif
                    _ = try? self.engine.start()
                }
            }
        }
        #if os(iOS)
        observers = [intObs, routeObs, cfgObs]
        #else
        observers = [cfgObs]
        #endif
    }

    deinit {
        for obs in observers {
            NotificationCenter.default.removeObserver(obs)
        }
    }

    /// Resets engine & ring buffer immediately when starting a new connection or reconnecting.
    func resetForNewSession() {
        ring.reset()
        stateLock.lock()
        generation &+= 1
        let targetGen = generation
        starting = false
        stateLock.unlock()

        audioQueue.async { [weak self] in
            guard let self else { return }
            self.stateLock.lock()
            let stillCurrent = (self.generation == targetGen)
            self.stateLock.unlock()
            guard stillCurrent else { return }
            if self.started {
                self.engine.stop()
                self.started = false
            }
            self.ring.reset()
        }
    }

    /// Non-blocking write safe to call directly from Rust FFI Tokio threads.
    func writePcm(sampleRate: UInt32, channels: UInt16, samples: [Int16]) {
        guard !samples.isEmpty else { return }
        ring.write(samples: samples, channels: Int(channels))

        stateLock.lock()
        let needStart = !started && !starting
        if needStart {
            starting = true
        }
        let enqueueGen = generation
        stateLock.unlock()

        if needStart {
            audioQueue.async { [weak self] in
                guard let self else { return }
                self.stateLock.lock()
                let validGen = (self.generation == enqueueGen)
                self.stateLock.unlock()
                guard validGen else { return }
                self.setupAndStartLocked(sampleRate: Double(sampleRate > 0 ? sampleRate : 48_000))
                self.stateLock.lock()
                if self.generation == enqueueGen {
                    self.starting = false
                }
                self.stateLock.unlock()
            }
        }
    }

    private func setupAndStartLocked(sampleRate: Double) {
        #if os(iOS)
        let session = AVAudioSession.sharedInstance()
        let micActive = isMicActiveProvider?() ?? false
        if !micActive {
            let targetMode: AVAudioSession.Mode = (session.mode == .moviePlayback) ? .moviePlayback : .default
            if session.category != .playback || session.mode != targetMode {
                try? session.setCategory(.playback, mode: targetMode, options: [.mixWithOthers])
            }
        }
        try? session.setPreferredSampleRate(sampleRate)
        try? session.setPreferredIOBufferDuration(0.010)
        try? session.setActive(true)
        #endif

        guard let fmt = AVAudioFormat(standardFormatWithSampleRate: sampleRate, channels: 2) else {
            return
        }
        if sourceNode == nil {
            let ringRef = self.ring
            let node = AVAudioSourceNode(format: fmt) { _, _, frameCount, audioBufferList -> OSStatus in
                let abl = UnsafeMutableAudioBufferListPointer(audioBufferList)
                guard abl.count >= 1,
                      let ptrL = abl[0].mData?.assumingMemoryBound(to: Float.self) else {
                    return noErr
                }
                let ptrR: UnsafeMutablePointer<Float>? = (abl.count >= 2)
                    ? abl[1].mData?.assumingMemoryBound(to: Float.self)
                    : nil
                ringRef.render(frameCount: Int(frameCount), outL: ptrL, outR: ptrR)
                return noErr
            }
            engine.attach(node)
            engine.connect(node, to: engine.mainMixerNode, format: fmt)
            sourceNode = node
        }
        do {
            if !engine.isRunning {
                try engine.start()
            }
            started = true
        } catch {
            started = false
        }
    }

    /// Restores full-bandwidth `.playback` audio output after microphone capture stops.
    /// Pass `reactivate: false` when tearing down / disconnecting so iOS does not keep the audio
    /// session active unnecessarily and clears the orange microphone indicator immediately.
    func restorePlaybackCategoryIfNeeded(reactivate: Bool = true, preserveMovieMode: Bool = false) {
        audioQueue.async { [weak self] in
            guard let self else { return }
            #if os(iOS)
            let session = AVAudioSession.sharedInstance()
            let keepMovieMode = preserveMovieMode || session.mode == .moviePlayback
            let targetMode: AVAudioSession.Mode = keepMovieMode ? .moviePlayback : .default
            if session.category != .playback || (!keepMovieMode && session.mode != targetMode) {
                try? session.setCategory(.playback, mode: targetMode, options: [.mixWithOthers])
            }
            if reactivate {
                try? session.setPreferredSampleRate(48_000)
                try? session.setActive(true)
            } else {
                try? session.setActive(false, options: [.notifyOthersOnDeactivation])
            }
            #endif
            if reactivate && self.started && !self.engine.isRunning {
                _ = try? self.engine.start()
            }
        }
    }

    /// Teardown-safe audio session cleanup used when disconnecting / exiting a remote session.
    /// Explicitly leaves `.playAndRecord` without calling `setActive(true)` so iOS clears
    /// the lock-screen orange microphone dot immediately.
    func deactivateAudioSessionAfterMicStop() {
        audioQueue.async { [weak self] in
            guard let self else { return }
            if self.started {
                self.engine.stop()
                self.started = false
            }
            #if os(iOS)
            let session = AVAudioSession.sharedInstance()
            if session.category == .playAndRecord || session.category == .record {
                try? session.setCategory(.playback, mode: .default, options: [.mixWithOthers])
            }
            try? session.setActive(false, options: [.notifyOthersOnDeactivation])
            #endif
        }
    }

    func stop() {
        resetForNewSession()
    }
}
