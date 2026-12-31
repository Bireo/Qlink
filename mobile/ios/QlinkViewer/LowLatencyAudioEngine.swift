import AVFoundation
import os

/// Serialized PCM writers publish into bounded preallocated slots. The CoreAudio pull
/// never waits for them: it can keep playing its own ring while the next packet is being filled.
/// The playout ring keeps the original 55ms adaptive fill target and 0.992x..1.008x drift range.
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
    // Two stereo slots; after a swap the producer cannot touch the consumer's slot.
    // Remaining packet lengths let the consumer apply the original trim/prime rules
    // per packet even if multiple writes accumulated between hardware pulls.
    private let stageL: UnsafeMutablePointer<Float>
    private let stageR: UnsafeMutablePointer<Float>
    private let stageRun: UnsafeMutablePointer<UInt16>
    private let stageLock: UnsafeMutablePointer<os_unfair_lock>
    private let resetGate: UnsafeMutablePointer<os_unfair_lock>
    private var writerSlot = 0
    private var stageStart = 0
    private var stageCount = 0
    private var stageDiscontinuity = false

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
        self.stageL = .allocate(capacity: capacityFrames * 2)
        self.stageR = .allocate(capacity: capacityFrames * 2)
        self.stageRun = .allocate(capacity: capacityFrames * 2)
        self.stageL.initialize(repeating: 0, count: capacityFrames * 2)
        self.stageR.initialize(repeating: 0, count: capacityFrames * 2)
        self.stageRun.initialize(repeating: 0, count: capacityFrames * 2)
        self.stageLock = .allocate(capacity: 1)
        self.resetGate = .allocate(capacity: 1)
        self.stageLock.initialize(to: os_unfair_lock())
        self.resetGate.initialize(to: os_unfair_lock())
    }

    deinit {
        bufL.deallocate()
        bufR.deallocate()
        stageL.deallocate()
        stageR.deallocate()
        stageRun.deallocate()
        stageLock.deallocate()
        resetGate.deallocate()
    }

    func reset() {
        // Only a reset may briefly suppress a pull, to prevent old-session audio leakage.
        // Fixed order: resetGate -> stageLock. Writers never take resetGate.
        os_unfair_lock_lock(resetGate)
        os_unfair_lock_lock(stageLock)
        stageStart = 0
        stageCount = 0
        stageDiscontinuity = false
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
        os_unfair_lock_unlock(stageLock)
        os_unfair_lock_unlock(resetGate)
    }

    /// Producer (called from Rust FFI thread): writes interleaved Int16 PCM into Float32 ring.
    func write(samples: [Int16], channels: Int) {
        let ch = max(1, min(2, channels))
        let frameCount = samples.count / ch
        guard frameCount > 0 else { return }
        let mask = capacityFrames - 1
        let scale: Float = 1.0 / 32768.0

        os_unfair_lock_lock(stageLock)
        defer { os_unfair_lock_unlock(stageLock) }

        // If the consumer has not taken a whole slot's worth, keep the recent
        // suffix rather than blocking, growing memory, or replaying a stale burst.
        if frameCount > capacityFrames - stageCount {
            let keep = min(stageCount, max(0, trimTargetFrames - frameCount))
            stageStart = (stageStart + stageCount - keep) & mask
            stageCount = keep
            stageDiscontinuity = true
        }
        let toWrite = min(frameCount, capacityFrames - stageCount)
        let base = writerSlot * capacityFrames
        var pos = (stageStart + stageCount) & mask
        for i in (frameCount - toWrite)..<frameCount {
            let sample = i * ch
            let l = Float(samples[sample]) * scale
            stageL[base + pos] = l
            stageR[base + pos] = ch == 2 ? Float(samples[sample + 1]) * scale : l
            stageRun[base + pos] = UInt16(frameCount - i) // <= 16,384
            pos = (pos + 1) & mask
        }
        stageCount += toWrite
    }

    /// Render-owned after a constant-time handoff. A busy writer postpones just
    /// the handoff; it does not silence or invalidate the already buffered audio.
    private func collectPublished() {
        guard os_unfair_lock_trylock(stageLock) else { return }
        let count = stageCount
        let base = writerSlot * capacityFrames
        var pos = stageStart
        let discontinuity = stageDiscontinuity
        if count > 0 {
            writerSlot ^= 1
            stageStart = 0
            stageCount = 0
            stageDiscontinuity = false
        }
        os_unfair_lock_unlock(stageLock)
        guard count > 0 else { return }

        if discontinuity {
            readPos = writePos
            availableFrames = 0
            fracPos = 0
            fadeInTotal = 144
            fadeInRemaining = 144
        }
        let mask = capacityFrames - 1
        var keepOld = availableFrames
        var left = count
        let start = pos
        // Simulate packet boundaries first; copy only the final surviving suffix.
        // If the rest fits under the soft cap, its individual boundaries cannot
        // cause a trim or affect priming, so coalesce it in constant time.
        while left > 0 {
            let frames = availableFrames + left <= maxBufferedFrames
                ? left : min(Int(stageRun[base + pos]), left)
            if availableFrames + frames > maxBufferedFrames {
                let keep = max(0, trimTargetFrames - frames)
                if availableFrames > keep {
                    keepOld -= min(keepOld, availableFrames - keep)
                    availableFrames = keep
                    fracPos = 0
                    fadeInTotal = 144
                    fadeInRemaining = 144
                }
            }
            availableFrames += frames
            updatePrimingAfterWrite()
            pos = (pos + frames) & mask
            left -= frames
        }
        readPos = (writePos - keepOld) & mask
        var rest = availableFrames - keepOld
        pos = (start + count - rest) & mask
        while rest > 0 {
            let n = min(rest, min(capacityFrames - pos, capacityFrames - writePos))
            bufL.advanced(by: writePos).update(from: stageL.advanced(by: base + pos), count: n)
            bufR.advanced(by: writePos).update(from: stageR.advanced(by: base + pos), count: n)
            writePos = (writePos + n) & mask
            pos = (pos + n) & mask
            rest -= n
        }
    }

    private func updatePrimingAfterWrite() {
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
    }

    /// Consumer (called on CoreAudio real-time I/O thread): zero allocations, zero Obj-C calls.
    func render(frameCount: Int, outL: UnsafeMutablePointer<Float>, outR: UnsafeMutablePointer<Float>?) {
        guard frameCount > 0 else { return }
        guard os_unfair_lock_trylock(resetGate) else {
            // A concurrent reset invalidated all buffered data. Do not read it.
            for i in 0..<frameCount { outL[i] = 0; outR?[i] = 0 }
            return
        }
        defer { os_unfair_lock_unlock(resetGate) }
        collectPublished()
        let mask = capacityFrames - 1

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
    }
}

/// Non-render-thread ownership. PCM admission and the ordering of graph commands
/// share one lock; a retiring graph has its own ring and can never drain new PCM.
private final class AudioPlaybackAdmission {
    let queue = DispatchQueue(label: "io.qlink.ios.audio", qos: .userInitiated)
    private let lock = NSLock()
    private var generation: UInt64 = 0
    private var ring: AudioRingBuffer?
    private var startRequested = false
    private var runningGeneration: UInt64?

    func write(samples: [Int16], channels: Int, start: @escaping (UInt64, AudioRingBuffer) -> Void) {
        guard !samples.isEmpty else { return }
        lock.lock(); defer { lock.unlock() }
        let buffer: AudioRingBuffer
        if let ring { buffer = ring } else {
            buffer = AudioRingBuffer(sampleRate: 48_000)
            ring = buffer
        }
        buffer.write(samples: samples, channels: channels)
        guard !startRequested else { return }
        startRequested = true
        let epoch = generation
        queue.async { start(epoch, buffer) }
    }

    func retire(_ teardown: @escaping () -> Void) {
        lock.lock(); defer { lock.unlock() }
        ring?.reset()
        ring = nil
        generation &+= 1
        startRequested = false
        runningGeneration = nil
        // Always execute retirement, in FIFO order, before a replacement start.
        queue.async { teardown() }
    }

    func isCurrent(_ epoch: UInt64) -> Bool {
        lock.lock(); defer { lock.unlock() }
        return generation == epoch
    }

    func completeStart(_ epoch: UInt64, success: Bool) {
        lock.lock(); defer { lock.unlock() }
        guard generation == epoch else { return }
        runningGeneration = success ? epoch : nil
        startRequested = success
    }

    func enqueueCurrent(_ action: @escaping (UInt64) -> Void) {
        lock.lock(); defer { lock.unlock() }
        let epoch = generation
        queue.async { action(epoch) }
    }

    /// Capture only a confirmed running generation; queued events from a retired
    /// graph must be rejected again on the audio queue before touching its state.
    func observeRunning(_ action: @escaping (UInt64) -> Void) {
        lock.lock(); defer { lock.unlock() }
        guard let epoch = runningGeneration else { return }
        queue.async { action(epoch) }
    }
}

/// Pull-based stereo PCM player with a preallocated, non-waiting render handoff.
final class LowLatencyAudioEngine {
    private let engine = AVAudioEngine()
    private let admission = AudioPlaybackAdmission()
    private var sourceNode: AVAudioSourceNode?
    // The graph state below is audio-queue owned. Producers only touch admission.
    private var activeRing: AudioRingBuffer?
    private var activeGeneration: UInt64?
    private var started = false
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
            self.admission.observeRunning { epoch in
                guard self.admission.isCurrent(epoch), self.activeGeneration == epoch else { return }
                if type == .began {
                    if self.started {
                        self.engine.pause()
                    }
                } else if type == .ended, self.started {
                    self.activeRing?.reset()
                    try? AVAudioSession.sharedInstance().setActive(true)
                    self.resumePlayback(epoch)
                }
            }
        }
        let routeObs = nc.addObserver(
            forName: AVAudioSession.routeChangeNotification,
            object: nil,
            queue: nil
        ) { [weak self] _ in
            guard let self else { return }
            self.admission.observeRunning { epoch in
                guard self.admission.isCurrent(epoch), self.activeGeneration == epoch, self.started else { return }
                self.activeRing?.reset()
                if !self.engine.isRunning {
                    try? AVAudioSession.sharedInstance().setActive(true)
                    self.resumePlayback(epoch)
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
            self.admission.observeRunning { epoch in
                guard self.admission.isCurrent(epoch), self.activeGeneration == epoch, self.started else { return }
                self.activeRing?.reset()
                if !self.engine.isRunning {
                    #if os(iOS)
                    try? AVAudioSession.sharedInstance().setActive(true)
                    #endif
                    self.resumePlayback(epoch)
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

    /// Silence the retired PCM ring now and serialize graph teardown before the next start.
    func resetForNewSession() {
        admission.retire { [weak self] in
            self?.stopGraph()
        }
    }

    /// Producers serialize with other producers, not the CoreAudio render loop.
    func writePcm(sampleRate: UInt32, channels: UInt16, samples: [Int16]) {
        admission.write(samples: samples, channels: Int(channels)) { [weak self] epoch, ring in
            guard let self, self.admission.isCurrent(epoch) else { return }
            self.setupAndStartLocked(sampleRate: Double(sampleRate > 0 ? sampleRate : 48_000), epoch: epoch, ring: ring)
        }
    }

    private func stopGraph() {
        if let node = sourceNode {
            engine.stop()
            engine.detach(node)
            sourceNode = nil
        }
        activeGeneration = nil
        activeRing = nil
        started = false
    }

    private func resumePlayback(_ epoch: UInt64) {
        do {
            if !engine.isRunning { try engine.start() }
            started = true
        } catch {
            started = false
        }
        admission.completeStart(epoch, success: started)
    }

    private func setupAndStartLocked(sampleRate: Double, epoch: UInt64, ring: AudioRingBuffer) {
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
            admission.completeStart(epoch, success: false)
            return
        }
        guard admission.isCurrent(epoch) else { return }
        if activeGeneration != epoch { stopGraph() }
        if sourceNode == nil {
            let ringRef = ring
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
            activeGeneration = epoch
            activeRing = ring
        }
        guard admission.isCurrent(epoch) else { return }
        resumePlayback(epoch)
    }

    /// Restores full-bandwidth `.playback` audio output after microphone capture stops.
    /// Pass `reactivate: false` when tearing down / disconnecting so iOS does not keep the audio
    /// session active unnecessarily and clears the orange microphone indicator immediately.
    func restorePlaybackCategoryIfNeeded(reactivate: Bool = true, preserveMovieMode: Bool = false) {
        admission.enqueueCurrent { [weak self] epoch in
            guard let self else { return }
            guard !reactivate || self.admission.isCurrent(epoch) else { return }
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
            if reactivate && self.started && self.activeGeneration == epoch && !self.engine.isRunning {
                self.resumePlayback(epoch)
            }
        }
    }

    /// Teardown-safe audio session cleanup used when disconnecting / exiting a remote session.
    /// Explicitly leaves `.playAndRecord` without calling `setActive(true)` so iOS clears
    /// the lock-screen orange microphone dot immediately.
    func deactivateAudioSessionAfterMicStop() {
        admission.retire { [weak self] in
            guard let self else { return }
            self.stopGraph()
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
