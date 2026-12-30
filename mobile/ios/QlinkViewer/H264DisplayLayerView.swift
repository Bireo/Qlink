import AVFoundation
import CoreMedia
import SwiftUI
#if os(iOS)
import UIKit
#elseif os(macOS)
import AppKit
#endif

/// Last encoded sample successfully submitted to AVFoundation, not a physical scan-out.
struct SubmittedVideoReceipt: Equatable {
    let submittedAt: Date
    let width: UInt32
    let height: UInt32
}

/// Local presentation ordering, not a measured render clock. Wrapping RTP is forward when the
/// signed half-range says so; delayed/backward packets must not change the good sequence anchor.
struct AppleRtpPresentationClock {
    private(set) var lastRtp90k: UInt32?
    private(set) var pts90k: Int64 = 0
    init() {}

    mutating func advance(_ raw: UInt32) -> Int64 {
        guard let previous = lastRtp90k else {
            lastRtp90k = raw
            pts90k = 1_000
            return pts90k
        }
        let delta = raw &- previous
        if delta > 0 && delta <= UInt32(Int32.max) {
            lastRtp90k = raw
            // DisplayImmediately is retained; bound a long hiatus without fabricating a new RTP anchor.
            pts90k += Int64(min(delta, 90_000))
        } else {
            // Preserve decoder ordering even for legacy sender duplicate/backward PTS, never poison anchor.
            pts90k += delta == 0 ? 1 : 1_000
        }
        return pts90k
    }
}

/// Zero-copy Apple VideoToolbox / AVSampleBufferDisplayLayer H.264 Annex-B renderer.
/// Supports native 120Hz ProMotion displays, CMTimebase monotonic sync, strict IDR gating,
/// bounded anti-backlog dropping, foreground auto-recovery, and thread-safe aspect ratio reporting.
final class H264DisplayLayerController {
    private(set) var displayLayer = AVSampleBufferDisplayLayer()
    private var formatDesc: CMVideoFormatDescription?
    // Cached on the decoder queue from the exact CMVideoFormatDescription, not geometry.
    private var encodedFormatSize: (width: UInt32, height: UInt32)?
    private var activeCodec: UInt8 = 1 // 1 = H.264, 2 = HEVC
    private var vps: Data?
    private var sps: Data?
    private var pps: Data?
    private let queue = DispatchQueue(label: "io.qlink.ios.h264", qos: .userInteractive)
    private let stateLock = NSLock()
    private var pendingUnits: [(Data, Bool, UInt32, UInt64, UInt8, DesktopMediaLane)] = []
    // Active lane is guarded by stateLock; consumer context never crosses decoder queue.
    private var activeMediaLane: DesktopMediaLane?
    private var submittedMediaLane: DesktopMediaLane?
    private var consumerMediaLane: DesktopMediaLane?
    private var consumerGeneration: UInt64 = 0
    private var pumpScheduled = false
    private var admissionNeedsKeyframe = true
    private var recoveryRequested = false
    private var sessionResetRequested = false
    private var interruptionRequested = false
    private var recreateResetRequested = false
    private var layerRecreateInFlight = false
    private var isBackgrounded = false
    private var _allowBackgroundDecode = false
    private var _lastSubmittedFrameAt: Date? = nil
    private var _submittedVideoReceipt: SubmittedVideoReceipt? = nil
    private var _submittedFrameCount: UInt64 = 0
    private var _submittedFps: Float = 0
    private var generation: UInt64 = 0
    private var waitingForKeyframe: Bool = true
    private var hasSubmittedFirstFrame: Bool = false
    private var hasSubmittedHevcFrame = false
    private var firstHevcIdrAt: Date? = nil
    private var hevcStallSince: Date? = nil
    private var hevcCleanSubmitCount: Int = 0
    private var hevcWatchdogWork: DispatchWorkItem? = nil
    private var hevcWatchdogSessionGen: UInt64 = 0
    private var hevcFallbackSent: Bool = false
    private var hevcLayerFailCount: Int = 0
    private var hevcLayerFailWindowStart = Date.distantPast
    private var notReadyBackpressureStreak: Int = 0
    private var lastIdrRecovery = Date.distantPast
    private var presentationClock = AppleRtpPresentationClock()
    private var _videoAspect: CGFloat = 16.0 / 9.0
    private var _videoWidth: Int = 0
    private var _videoHeight: Int = 0
    private var foregroundObserver: NSObjectProtocol?
    private var backgroundObserver: NSObjectProtocol?
    #if os(iOS)
    private var proMotionLink: CADisplayLink?
    private weak var attachedHostView: H264DisplayLayerView.TouchDisplayView?
    #endif
    private var proMotionWanted: Bool = false
    private var proMotionActiveFps: Float = 0
    private var proMotionDesiredFps: Float = 0
    private var proMotionLinkRunning: Bool = false
    private var userPreferredFps: Float = 60
    private var lastEnqueueWallTime: CFAbsoluteTime = 0
    private var idlePauseWorkItem: DispatchWorkItem?
    private var emaFrameInterval: Double = 1.0 / 60.0
    private var lastDisplayRateUpdate: CFAbsoluteTime = 0

    func activateMediaLane(_ lane: DesktopMediaLane) {
        stateLock.lock()
        activeMediaLane = lane
        stateLock.unlock()
    }

    func hasSubmittedFrame(on lane: DesktopMediaLane) -> Bool {
        stateLock.lock(); defer { stateLock.unlock() }
        return activeMediaLane === lane && submittedMediaLane === lane && _lastSubmittedFrameAt != nil
    }

    private func isCurrentMediaLane(_ lane: DesktopMediaLane) -> Bool {
        stateLock.lock()
        let current = activeMediaLane === lane
        stateLock.unlock()
        return current && lane.isActive
    }

    /// Timestamp of the last frame cleanly enqueued into a healthy AVSampleBufferDisplayLayer.
    var lastSubmittedFrameAt: Date? {
        stateLock.lock()
        let v = _lastSubmittedFrameAt
        stateLock.unlock()
        return v
    }

    var submittedVideoReceipt: SubmittedVideoReceipt? {
        stateLock.lock()
        let v = _submittedVideoReceipt
        stateLock.unlock()
        return v
    }

    var submittedFrameCount: UInt64 {
        stateLock.lock()
        let v = _submittedFrameCount
        stateLock.unlock()
        return v
    }

    var submittedFps: Float {
        stateLock.lock()
        let v = _submittedFps
        stateLock.unlock()
        return v
    }

    var allowBackgroundDecode: Bool {
        get {
            stateLock.lock()
            let v = _allowBackgroundDecode
            stateLock.unlock()
            return v
        }
        set {
            stateLock.lock()
            _allowBackgroundDecode = newValue
            stateLock.unlock()
        }
    }

    /// Current decoded video aspect ratio (width / height) for accurate zoomed coordinate mapping.
    var videoAspect: CGFloat {
        stateLock.lock()
        let v = _videoAspect
        stateLock.unlock()
        return v
    }

    var onNeedIdr: ((DesktopMediaLane) -> Void)?
    var onFirstFrameSubmitted: ((DesktopMediaLane) -> Void)?
    var onVideoAspectChanged: ((CGFloat) -> Void)?
    var onRequestCodecFallback: ((DesktopMediaLane, UInt8, UInt8, String) -> Void)?
    var onDecodeSubmit: ((DesktopMediaLane, Float, Float) -> Void)?
    var onLocalFrameDropped: ((DesktopMediaLane, UInt32) -> Void)?
    private var lastSubmitAt: CFAbsoluteTime = 0

    private func configureDisplayLayer(_ layer: AVSampleBufferDisplayLayer) {
        layer.videoGravity = .resizeAspect
        layer.backgroundColor = CGColor(red: 0, green: 0, blue: 0, alpha: 1)
        #if os(iOS)
        layer.contentsScale = UIScreen.main.scale
        #elseif os(macOS)
        layer.contentsScale = NSScreen.main?.backingScaleFactor ?? 2.0
        #endif
        layer.magnificationFilter = .linear
        layer.minificationFilter = .trilinear
        // Note: Intentionally do NOT attach `controlTimebase` when using
        // `kCMSampleAttachmentKey_DisplayImmediately = true` — Apple VideoToolbox presents
        // every decoded frame on the very next VSync with 0 presentation-queue hold!
    }

    private func currentDisplayLayer() -> AVSampleBufferDisplayLayer {
        stateLock.lock()
        let layer = displayLayer
        stateLock.unlock()
        return layer
    }

    #if os(iOS)
    func attachHostView(_ view: H264DisplayLayerView.TouchDisplayView) {
        attachedHostView = view
    }
    #endif

    /// Tears down a poisoned/background-invalidated `AVSampleBufferDisplayLayer` and installs a
    /// brand-new healthy layer on the host view so iOS foreground resume NEVER stays black!
    @discardableResult
    func recreateDisplayLayer(expectedLane: DesktopMediaLane? = nil) -> Bool {
        stateLock.lock()
        if let expectedLane, activeMediaLane !== expectedLane {
            stateLock.unlock()
            return false
        }
        generation &+= 1
        pendingUnits.removeAll(keepingCapacity: true)
        admissionNeedsKeyframe = true
        recreateResetRequested = true
        submittedMediaLane = nil
        _submittedVideoReceipt = nil
        _submittedFps = 0
        let shouldSwap = !layerRecreateInFlight
        if shouldSwap {
            layerRecreateInFlight = true
        }
        let schedule = !pumpScheduled
        pumpScheduled = true
        stateLock.unlock()

        if shouldSwap {
            if Thread.isMainThread {
                performMainThreadLayerSwap()
            } else {
                DispatchQueue.main.async { [weak self] in
                    self?.performMainThreadLayerSwap()
                }
            }
        }
        if schedule {
            queue.async { [weak self] in self?.drainPendingUnits() }
        }
        return true
    }

    private func performMainThreadLayerSwap() {
        let newLayer = AVSampleBufferDisplayLayer()
        configureDisplayLayer(newLayer)
        stateLock.lock()
        let oldLayer = displayLayer
        displayLayer = newLayer
        layerRecreateInFlight = false
        let reschedule = !pumpScheduled
        if reschedule { pumpScheduled = true }
        stateLock.unlock()
        oldLayer.flushAndRemoveImage()
        #if os(iOS)
        oldLayer.removeFromSuperlayer()
        attachedHostView?.ensureDisplayLayerAttached()
        #elseif os(macOS)
        if let hostLayer = oldLayer.superlayer {
            newLayer.frame = oldLayer.frame
            newLayer.autoresizingMask = oldLayer.autoresizingMask
            newLayer.contentsScale = oldLayer.contentsScale
            newLayer.videoGravity = oldLayer.videoGravity
            hostLayer.replaceSublayer(oldLayer, with: newLayer)
        }
        #endif
        if reschedule {
            queue.async { [weak self] in self?.drainPendingUnits() }
        }
    }

    init() {
        configureDisplayLayer(displayLayer)

        #if os(iOS)
        foregroundObserver = NotificationCenter.default.addObserver(
            forName: UIApplication.willEnterForegroundNotification,
            object: nil,
            queue: nil
        ) { [weak self] _ in
            guard let self else { return }
            self.stateLock.lock()
            self.isBackgrounded = false
            let want = self.proMotionWanted
            let fps = self.userPreferredFps
            let allowBg = self._allowBackgroundDecode
            let lane = self.activeMediaLane
            self.stateLock.unlock()
            guard let lane else { return }
            if !allowBg {
                self.recreateDisplayLayer(expectedLane: lane)
                self.queue.async { [weak self] in self?.requestIdrThrottled(force: true, lane: lane) }
            } else {
                self.recoverAfterInterruption(expectedLane: lane)
            }
            if want {
                self.setProMotionActive(true, preferredFps: fps, lane: lane)
            }
        }
        backgroundObserver = NotificationCenter.default.addObserver(
            forName: UIApplication.didEnterBackgroundNotification,
            object: nil,
            queue: nil
        ) { [weak self] _ in
            guard let self else { return }
            self.stateLock.lock()
            self.isBackgrounded = true
            if !self._allowBackgroundDecode {
                self.generation &+= 1
                self.pendingUnits.removeAll(keepingCapacity: true)
                self.admissionNeedsKeyframe = true
                self.submittedMediaLane = nil
                self._submittedVideoReceipt = nil
                self._submittedFps = 0
            }
            self.stateLock.unlock()
            self.setProMotionActive(false)
        }
        #endif
    }

    deinit {
        let wd = hevcWatchdogWork
        hevcWatchdogWork = nil
        wd?.cancel()
        if let obs = foregroundObserver {
            NotificationCenter.default.removeObserver(obs)
        }
        if let obs = backgroundObserver {
            NotificationCenter.default.removeObserver(obs)
        }
        #if os(iOS)
        let link = proMotionLink
        proMotionLink = nil
        if let link {
            DispatchQueue.main.async { link.invalidate() }
        }
        #endif
    }

    /// Immediately aligns the ProMotion display-link tier when the user switches target FPS in UI.
    func updateProMotionTier(preferredFps: Float) {
        let clamped = max(30, min(120, preferredFps))
        stateLock.lock()
        userPreferredFps = clamped
        stateLock.unlock()
        setProMotionActive(true, preferredFps: clamped)
    }

    /// Dynamically matches iOS ProMotion LTPO display cadence ONLY when `preferredFps > 68`
    /// (`CAFrameRateRange(minimum: 80, maximum: hwMax, preferred: hwMax)`). When `preferredFps <= 68`
    /// or paused/inactive, invalidates and nils `proMotionLink` so iPadOS drives UI/scrolls/drawers
    /// at native 120Hz without holding a 60Hz/30Hz CADisplayLink clamp on `.main`.
    private func setProMotionActive(_ active: Bool, preferredFps: Float = 60, lane: DesktopMediaLane? = nil) {
        #if os(iOS)
        let hwMax = Float(max(60, min(120, UIScreen.main.maximumFramesPerSecond)))
        let shouldRunLink = active && preferredFps > 68 && hwMax > 68
        let nextDesired: Float = shouldRunLink ? hwMax : 0
        // Record desired state synchronously BEFORE dispatching to `.main` so a rapid
        // `setProMotionActive(false)` (e.g. backgrounding/reset) can NEVER be overridden by an
        // earlier queued `setProMotionActive(true)` block!
        stateLock.lock()
        if let lane, activeMediaLane !== lane { stateLock.unlock(); return }
        let prevDesired = proMotionDesiredFps
        proMotionDesiredFps = nextDesired
        let alreadyMatches = (prevDesired == nextDesired)
            && ((shouldRunLink && proMotionLinkRunning && proMotionActiveFps == hwMax)
                || (!shouldRunLink && !proMotionLinkRunning && proMotionActiveFps == 0))
        stateLock.unlock()
        if alreadyMatches {
            return
        }
        DispatchQueue.main.async { [weak self] in
            guard let self else { return }
            self.stateLock.lock()
            let desiredNow = self.proMotionDesiredFps
            self.stateLock.unlock()
            if desiredNow > 68 {
                if self.proMotionLink == nil {
                    let link = CADisplayLink(target: ProMotionTicker.shared, selector: #selector(ProMotionTicker.noop))
                    link.add(to: .main, forMode: .common)
                    self.proMotionLink = link
                }
                self.stateLock.lock()
                let activeTier = self.proMotionActiveFps
                self.stateLock.unlock()
                if #available(iOS 15.0, *), activeTier != desiredNow {
                    self.proMotionLink?.preferredFrameRateRange = CAFrameRateRange(
                        minimum: 80,
                        maximum: desiredNow,
                        preferred: desiredNow
                    )
                }
                self.proMotionLink?.isPaused = false
                self.stateLock.lock()
                self.proMotionActiveFps = desiredNow
                self.proMotionLinkRunning = true
                self.stateLock.unlock()
                self.scheduleIdleProMotionPause()
            } else {
                self.idlePauseWorkItem?.cancel()
                self.idlePauseWorkItem = nil
                self.proMotionLink?.isPaused = true
                self.proMotionLink?.invalidate()
                self.proMotionLink = nil
                self.stateLock.lock()
                self.proMotionActiveFps = 0
                self.proMotionLinkRunning = false
                self.stateLock.unlock()
            }
        }
        #endif
    }

    private func scheduleIdleProMotionPause() {
        #if os(iOS)
        idlePauseWorkItem?.cancel()
        let item = DispatchWorkItem { [weak self] in
            guard let self else { return }
            let now = CFAbsoluteTimeGetCurrent()
            self.stateLock.lock()
            let lastWall = self.lastEnqueueWallTime
            self.stateLock.unlock()
            if now - lastWall >= 1.5 {
                self.proMotionLink?.isPaused = true
                self.stateLock.lock()
                self.proMotionLinkRunning = false
                self.stateLock.unlock()
            } else if self.proMotionLink != nil {
                // Stream is still active: check again after another 2s without churning `.main` per frame.
                self.scheduleIdleProMotionPause()
            }
        }
        idlePauseWorkItem = item
        DispatchQueue.main.asyncAfter(deadline: .now() + 2.0, execute: item)
        #endif
    }

    /// Resets decoder state cleanly between sessions so stale SPS/PPS/formatDesc/PTS
    /// from a previous connection can never poison a newly connected stream.
    func resetForNewSession() {
        stateLock.lock()
        generation &+= 1
        pendingUnits.removeAll(keepingCapacity: true)
        admissionNeedsKeyframe = true
        sessionResetRequested = true
        recoveryRequested = false
        interruptionRequested = false
        activeMediaLane = nil
        submittedMediaLane = nil
        proMotionWanted = false
        proMotionActiveFps = 0
        proMotionDesiredFps = 0
        proMotionLinkRunning = false
        _videoWidth = 0
        _videoHeight = 0
        _lastSubmittedFrameAt = nil
        _submittedVideoReceipt = nil
        _submittedFrameCount = 0
        _submittedFps = 0
        lastEnqueueWallTime = 0
        let schedule = !pumpScheduled
        pumpScheduled = true
        stateLock.unlock()
        #if os(iOS)
        DispatchQueue.main.async { [weak self] in
            guard let self else { return }
            self.idlePauseWorkItem?.cancel()
            self.idlePauseWorkItem = nil
            self.proMotionLink?.isPaused = true
            self.proMotionLink?.invalidate()
            self.proMotionLink = nil
        }
        #endif
        if schedule {
            queue.async { [weak self] in self?.drainPendingUnits() }
        }
    }

    func flush() {
        resetForNewSession()
    }

    /// Recovers VideoToolbox cleanly after iOS backgrounding, PiP transition, or orientation glitches.
    func recoverAfterInterruption(expectedLane: DesktopMediaLane? = nil) {
        stateLock.lock()
        if let expectedLane, activeMediaLane !== expectedLane { stateLock.unlock(); return }
        generation &+= 1
        pendingUnits.removeAll(keepingCapacity: true)
        admissionNeedsKeyframe = true
        interruptionRequested = true
        submittedMediaLane = nil
        _submittedVideoReceipt = nil
        let schedule = !pumpScheduled
        pumpScheduled = true
        stateLock.unlock()
        if schedule {
            queue.async { [weak self] in self?.drainPendingUnits() }
        }
    }

    /// Parses H.264/HEVC Annex-B NALUs -> extracts VPS/SPS/PPS -> converts slices to 4-byte AVCC/HVCC -> enqueues to displayLayer.
    /// Smooth 6-slot queue absorbs normal 5G TTI microbursts (2-5 frames) with ZERO frame drops and ZERO IDR storms!
    func enqueueAnnexB(_ annexB: Data, keyframe: Bool, rtpTs90k: UInt32, codec: UInt8 = 1, lane: DesktopMediaLane) {
        guard !annexB.isEmpty else { return }
        // Trust Rust `ReconstructedFrame.keyframe` directly (eliminates duplicate O(N) byte-by-byte Annex-B scan on every P-frame!).
        let independent = keyframe
        stateLock.lock()
        if activeMediaLane !== lane || (isBackgrounded && !_allowBackgroundDecode) {
            stateLock.unlock()
            return
        }
        var droppedLocally = false
        if independent {
            generation &+= 1
            pendingUnits.removeAll(keepingCapacity: true)
            admissionNeedsKeyframe = false
        } else if admissionNeedsKeyframe || pendingUnits.count >= 8 {
            if !admissionNeedsKeyframe {
                generation &+= 1
                pendingUnits.removeAll(keepingCapacity: true)
                droppedLocally = true
            }
            admissionNeedsKeyframe = true
            recoveryRequested = true
        }
        if !admissionNeedsKeyframe {
            pendingUnits.append((annexB, independent, rtpTs90k, generation, codec, lane))
        }
        let schedule = !pumpScheduled
        pumpScheduled = true
        stateLock.unlock()
        if droppedLocally {
            onLocalFrameDropped?(lane, 1)
        }
        // Exactly one dispatch block owns the bounded mailbox, including during an IDR flood.
        if schedule {
            queue.async { [weak self] in self?.drainPendingUnits() }
        }
    }

    private func drainPendingUnits() {
        while true {
            stateLock.lock()
            if layerRecreateInFlight {
                // Keep queued IDR/units intact until the fresh layer is installed on main thread.
                pumpScheduled = false
                stateLock.unlock()
                return
            }
            let reset = sessionResetRequested
            sessionResetRequested = false
            let recreated = recreateResetRequested
            recreateResetRequested = false
            let interrupted = interruptionRequested
            interruptionRequested = false
            let recover = recoveryRequested
            recoveryRequested = false
            let bgBlocked = isBackgrounded && !_allowBackgroundDecode
            if bgBlocked {
                pendingUnits.removeAll(keepingCapacity: true)
            }
            let unit = pendingUnits.isEmpty ? nil : pendingUnits.removeFirst()
            let remaining = pendingUnits.count
            consumerMediaLane = unit?.5 ?? activeMediaLane
            consumerGeneration = unit?.3 ?? generation
            if unit == nil { pumpScheduled = false }
            stateLock.unlock()
            let layer = currentDisplayLayer()
            // Apply resets in the same consumer before admitting any new-session unit.
            if reset {
                activeCodec = 1
                vps = nil
                sps = nil
                pps = nil
                formatDesc = nil
                encodedFormatSize = nil
                waitingForKeyframe = true
                hasSubmittedFirstFrame = false
                hasSubmittedHevcFrame = false
                firstHevcIdrAt = nil
                hevcStallSince = nil
                hevcCleanSubmitCount = 0
                cancelHevcWatchdogLocked()
                hevcFallbackSent = false
                hevcLayerFailCount = 0
                hevcLayerFailWindowStart = .distantPast
                notReadyBackpressureStreak = 0
                lastIdrRecovery = .distantPast
                presentationClock = AppleRtpPresentationClock()
                lastSubmitAt = 0
                layer.flushAndRemoveImage()
            } else if recreated {
                vps = nil
                sps = nil
                pps = nil
                formatDesc = nil
                encodedFormatSize = nil
                waitingForKeyframe = true
                notReadyBackpressureStreak = 0
                presentationClock = AppleRtpPresentationClock()
            } else if interrupted {
                waitingForKeyframe = true
                notReadyBackpressureStreak = 0
                layer.flush()
            }
            if bgBlocked {
                return
            }
            if recover || interrupted {
                if !reset && !recreated && !interrupted {
                    layer.flush()
                }
                waitingForKeyframe = true
                notReadyBackpressureStreak = 0
                requestIdrThrottled(force: false)
            }
            guard let (data, keyframe, timestamp, gen, codec, lane) = unit else { return }
            if !waitingForKeyframe && !keyframe && !layer.isReadyForMoreMediaData && remaining >= 2 {
                handleDecodeBackpressure(layer: layer, isHevc: codec == 2, immediate: true)
                continue
            }
            processAnnexB(data, keyframeHint: keyframe, rtpTs90k: timestamp, expectedGen: gen, codec: codec, lane: lane)
            // Smooth 5G microburst pacing ONLY when 3+ P-frames clump into the exact same burst
            // (`remaining >= 2`); never inject 5.5-7.5ms artificial latency on normal 1-2 frame LAN/5G cadence!
            if remaining >= 2 && remaining <= 4 && !keyframe {
                let targetGap = min(0.004, max(0.0025, emaFrameInterval * 0.25))
                let elapsed = CFAbsoluteTimeGetCurrent() - lastSubmitAt
                if elapsed < targetGap {
                    let waitSec = targetGap - elapsed
                    queue.asyncAfter(deadline: .now() + waitSec) { [weak self] in
                        self?.drainPendingUnits()
                    }
                    return
                }
            }
        }
    }

    // Called on the decoder queue; even a delayed watchdog keeps its original lane.
    private func requestIdrThrottled(force: Bool, lane: DesktopMediaLane? = nil) {
        guard let lane = lane ?? consumerMediaLane, isCurrentMediaLane(lane) else { return }
        let now = Date()
        if force || now.timeIntervalSince(lastIdrRecovery) > 0.15 {
            lastIdrRecovery = now
            onNeedIdr?(lane)
        }
    }

    private func handleDecodeBackpressure(layer: AVSampleBufferDisplayLayer, isHevc: Bool, immediate: Bool) {
        guard let lane = consumerMediaLane, isCurrentMediaLane(lane) else { return }
        notReadyBackpressureStreak += 1
        guard immediate || notReadyBackpressureStreak >= 2 else { return }
        notReadyBackpressureStreak = 0
        stateLock.lock()
        guard activeMediaLane === lane, generation == consumerGeneration else { stateLock.unlock(); return }
        generation &+= 1
        consumerGeneration = generation
        pendingUnits.removeAll(keepingCapacity: true)
        admissionNeedsKeyframe = true
        stateLock.unlock()
        // Smooth flush preserves the last clean frame on screen (no black flash) while clearing VT backlog.
        layer.flush()
        waitingForKeyframe = true
        if isHevc && hevcStallSince == nil {
            hevcStallSince = Date()
            armHevcWatchdogIfNeeded()
        }
        onLocalFrameDropped?(lane, 1)
        requestIdrThrottled(force: false, lane: lane)
    }

    private func cancelHevcWatchdogLocked() {
        hevcWatchdogWork?.cancel()
        hevcWatchdogWork = nil
        hevcWatchdogSessionGen &+= 1
    }

    private func triggerHevcFallback(reason: String, alreadyRecreated: Bool = false) {
        guard let lane = consumerMediaLane, isCurrentMediaLane(lane), !hevcFallbackSent else { return }
        hevcFallbackSent = true
        cancelHevcWatchdogLocked()
        waitingForKeyframe = true
        if !alreadyRecreated {
            guard recreateDisplayLayer(expectedLane: lane) else { return }
        }
        onRequestCodecFallback?(lane, 2, 1, reason)
        if !alreadyRecreated {
            requestIdrThrottled(force: true, lane: lane)
        }
    }

    private func armHevcWatchdogIfNeeded(markStartupIdr: Bool = false) {
        guard let lane = consumerMediaLane, isCurrentMediaLane(lane), !hevcFallbackSent else { return }
        if markStartupIdr && firstHevcIdrAt == nil {
            firstHevcIdrAt = Date()
        }
        guard hevcWatchdogWork == nil else { return }
        hevcWatchdogSessionGen &+= 1
        let token = hevcWatchdogSessionGen
        let work = DispatchWorkItem { [weak self] in
            guard let self,
                  self.hevcWatchdogSessionGen == token,
                  self.activeCodec == 2,
                  self.isCurrentMediaLane(lane),
                  !self.hevcFallbackSent else { return }
            let savedLane = self.consumerMediaLane
            self.consumerMediaLane = lane
            defer { self.consumerMediaLane = savedLane }
            self.hevcWatchdogWork = nil
            self.stateLock.lock()
            let bgBlocked = self.isBackgrounded && !self._allowBackgroundDecode
            let layer = self.displayLayer
            self.stateLock.unlock()
            guard !bgBlocked else { return }
            let layerFailed = (layer.status == .failed || layer.error != nil)
            let stalledStartup = !self.hasSubmittedHevcFrame && self.firstHevcIdrAt != nil
            let stalledOutput = layer.requiresFlushToResumeDecoding
                || (!layer.isReadyForMoreMediaData && self.hevcStallSince != nil)
            if stalledStartup || layerFailed || stalledOutput {
                #if os(macOS)
                let reason = layerFailed ? "macos_vt_hevc_layer_failed" : "macos_vt_hevc_watchdog_1200ms"
                #else
                let reason = layerFailed ? "ios_vt_hevc_layer_failed" : "ios_vt_hevc_watchdog_1200ms"
                #endif
                self.triggerHevcFallback(reason: reason)
            }
        }
        hevcWatchdogWork = work
        queue.asyncAfter(deadline: .now() + 1.2, execute: work)
    }

    private func recoverFailedLayer(isHevc: Bool) {
        guard let lane = consumerMediaLane, isCurrentMediaLane(lane) else { return }
        onLocalFrameDropped?(lane, 1)
        waitingForKeyframe = true
        guard recreateDisplayLayer(expectedLane: lane) else { return }
        if isHevc && !hevcFallbackSent {
            let now = Date()
            if now.timeIntervalSince(hevcLayerFailWindowStart) > 5.0 {
                hevcLayerFailWindowStart = now
                hevcLayerFailCount = 0
            }
            hevcLayerFailCount += 1
            // Fall back immediately if HEVC failed during startup (before 3 clean submits) or >= 3x in 5s.
            if !hasSubmittedHevcFrame || hevcCleanSubmitCount < 3 || hevcLayerFailCount >= 3 {
                #if os(macOS)
                let reason = "macos_vt_hevc_layer_failed"
                #else
                let reason = "ios_vt_hevc_layer_failed"
                #endif
                triggerHevcFallback(reason: reason, alreadyRecreated: true)
            }
        }
        requestIdrThrottled(force: true)
    }

    private func processAnnexB(_ data: Data, keyframeHint: Bool, rtpTs90k: UInt32, expectedGen: UInt64, codec: UInt8, lane: DesktopMediaLane) {
        stateLock.lock()
        let curGen = generation
        let bgBlocked = isBackgrounded && !_allowBackgroundDecode
        let laneMatches = activeMediaLane === lane
        let layer = displayLayer
        stateLock.unlock()
        // Never feed VideoToolbox while backgrounded or when a newer keyframe/reset has superseded this unit!
        if bgBlocked || expectedGen != curGen || !laneMatches || !lane.isActive {
            return
        }

        let isHevc = (codec == 2)
        if codec != activeCodec {
            stateLock.lock()
            if generation == expectedGen && activeMediaLane === lane { _submittedVideoReceipt = nil; submittedMediaLane = nil }
            stateLock.unlock()
            activeCodec = codec
            vps = nil
            sps = nil
            pps = nil
            formatDesc = nil
            encodedFormatSize = nil
            waitingForKeyframe = true
            hasSubmittedHevcFrame = false
            firstHevcIdrAt = nil
            hevcStallSince = nil
            hevcCleanSubmitCount = 0
            cancelHevcWatchdogLocked()
            hevcLayerFailCount = 0
            hevcLayerFailWindowStart = .distantPast
            layer.flush()
        }

        if layer.status == .failed || layer.error != nil {
            recoverFailedLayer(isHevc: isHevc)
            return
        }

        // 1.2s HEVC silent black-screen watchdog (cross-platform iOS & macOS):
        // Gate startup arming on `keyframeHint` (or post-NAL IDR / VPS+SPS+PPS below) so
        // non-keyframe P-frames arriving while `waitingForKeyframe == true` on slow 5G/relay
        // never falsely downgrade HEVC before the first HEVC keyframe even arrives.
        if isHevc && !hevcFallbackSent {
            if !hasSubmittedHevcFrame {
                if keyframeHint {
                    armHevcWatchdogIfNeeded(markStartupIdr: true)
                }
                if let started = firstHevcIdrAt, Date().timeIntervalSince(started) >= 1.2 {
                    #if os(macOS)
                    triggerHevcFallback(reason: "macos_vt_hevc_watchdog_1200ms")
                    #else
                    triggerHevcFallback(reason: "ios_vt_hevc_watchdog_1200ms")
                    #endif
                    return
                }
            } else if let stall = hevcStallSince, Date().timeIntervalSince(stall) >= 1.2 {
                #if os(macOS)
                triggerHevcFallback(reason: "macos_vt_hevc_watchdog_1200ms")
                #else
                triggerHevcFallback(reason: "ios_vt_hevc_watchdog_1200ms")
                #endif
                return
            }
        }

        var avcc = Data()
        avcc.reserveCapacity(data.count + 16)
        var paramChanged = false
        var hasIdrSlice = false

        // Zero-copy Annex-B start-code scanner (supports both H.264 AVCC and HEVC HVCC)
        data.withUnsafeBytes { rawBuf in
            guard let base = rawBuf.bindMemory(to: UInt8.self).baseAddress else { return }
            let count = rawBuf.count
            var starts: [(Int, Int)] = []
            starts.reserveCapacity(8)

            var i = 0
            while i + 3 <= count {
                if base[i] == 0 && base[i + 1] == 0 {
                    if i + 4 <= count && base[i + 2] == 0 && base[i + 3] == 1 {
                        starts.append((i, i + 4))
                        i += 4
                        continue
                    } else if base[i + 2] == 1 {
                        starts.append((i, i + 3))
                        i += 3
                        continue
                    }
                }
                i += 1
            }

            for idx in 0..<starts.count {
                let s = starts[idx].1
                let e = idx + 1 < starts.count ? starts[idx + 1].0 : count
                let naluLen = e - s
                if naluLen <= 0 { continue }

                if isHevc {
                    let nalType = (base[s] >> 1) & 0x3F
                    if nalType == 32 { // VPS
                        let naluData = Data(bytes: base + s, count: naluLen)
                        if vps != naluData { vps = naluData; paramChanged = true }
                    } else if nalType == 33 { // SPS
                        let naluData = Data(bytes: base + s, count: naluLen)
                        if sps != naluData { sps = naluData; paramChanged = true }
                    } else if nalType == 34 { // PPS
                        let naluData = Data(bytes: base + s, count: naluLen)
                        if pps != naluData { pps = naluData; paramChanged = true }
                    } else if nalType <= 21 { // VCL Slice (0..21; 16..21 = IRAP)
                        if nalType >= 16 && nalType <= 21 { hasIdrSlice = true }
                        var beLen = UInt32(naluLen).bigEndian
                        withUnsafeBytes(of: &beLen) { avcc.append(contentsOf: $0) }
                        avcc.append(base + s, count: naluLen)
                    }
                } else {
                    let nalType = base[s] & 0x1F
                    if nalType == 7 { // SPS
                        let naluData = Data(bytes: base + s, count: naluLen)
                        if sps != naluData {
                            sps = naluData
                            paramChanged = true
                        }
                    } else if nalType == 8 { // PPS
                        let naluData = Data(bytes: base + s, count: naluLen)
                        if pps != naluData {
                            pps = naluData
                            paramChanged = true
                        }
                    } else if nalType == 5 || nalType == 1 { // IDR / non-IDR Slice
                        if nalType == 5 { hasIdrSlice = true }
                        var beLen = UInt32(naluLen).bigEndian
                        withUnsafeBytes(of: &beLen) { avcc.append(contentsOf: $0) }
                        avcc.append(base + s, count: naluLen)
                    }
                }
            }
        }

        if isHevc && !hevcFallbackSent && !hasSubmittedHevcFrame
            && (hasIdrSlice || (vps != nil && sps != nil && pps != nil)) {
            armHevcWatchdogIfNeeded(markStartupIdr: true)
            if let started = firstHevcIdrAt, Date().timeIntervalSince(started) >= 1.2 {
                #if os(macOS)
                triggerHevcFallback(reason: "macos_vt_hevc_watchdog_1200ms")
                #else
                triggerHevcFallback(reason: "ios_vt_hevc_watchdog_1200ms")
                #endif
                return
            }
        }

        if paramChanged || formatDesc == nil {
            let newDesc: CMVideoFormatDescription?
            if isHevc, let vps, let sps, let pps {
                newDesc = createHevcFormatDescription(vps: vps, sps: sps, pps: pps)
            } else if !isHevc, let sps, let pps {
                newDesc = createFormatDescription(sps: sps, pps: pps)
            } else {
                newDesc = nil
            }
            if let desc = newDesc {
                formatDesc = desc
                // CoreMedia's coded width/height can include alignment padding (1088 vs 1080).
                // Measure the valid sample raster with clean aperture but no display pixel-aspect
                // conversion. This is computed only when parameter sets change, not per frame.
                let pixels = CMVideoFormatDescriptionGetPresentationDimensions(
                    desc, usePixelAspectRatio: false, useCleanAperture: true
                )
                if let width = UInt32(exactly: Double(pixels.width.rounded())), width > 0,
                   let height = UInt32(exactly: Double(pixels.height.rounded())), height > 0 {
                    encodedFormatSize = (width: width, height: height)
                } else {
                    encodedFormatSize = nil
                }
                let pres = CMVideoFormatDescriptionGetPresentationDimensions(
                    desc,
                    usePixelAspectRatio: true,
                    useCleanAperture: true
                )
                if pres.width > 0 && pres.height > 0 {
                    let newW = Int(pres.width.rounded())
                    let newH = Int(pres.height.rounded())
                    let aspect = CGFloat(pres.width) / CGFloat(pres.height)
                    stateLock.lock()
                    guard generation == expectedGen, activeMediaLane === lane, displayLayer === layer, !sessionResetRequested else {
                        stateLock.unlock()
                        return
                    }
                    let aspectChanged = abs(_videoAspect - aspect) > 0.005
                    let dimsChanged = (_videoWidth > 0 && _videoHeight > 0)
                        && (newW != _videoWidth || newH != _videoHeight)
                    _videoAspect = aspect
                    _videoWidth = newW
                    _videoHeight = newH
                    stateLock.unlock()
                    if aspectChanged || dimsChanged {
                        // ALWAYS flush on ANY coded-dimension change — including same-16:9 transitions
                        // like 3840x2160 <-> 2560x1440 <-> 1280x720 (Super-Res restore / quality tier switch)
                        // so AVSampleBufferDisplayLayer never stalls on old-resolution buffers!
                        layer.flush()
                    }
                    if aspectChanged {
                        DispatchQueue.main.async { [weak self] in
                            guard let self else { return }
                            self.stateLock.lock()
                            let stillCurrent = self.activeMediaLane === lane
                                && self._videoWidth == newW && self._videoHeight == newH
                                && abs(self._videoAspect - aspect) <= 0.005
                            self.stateLock.unlock()
                            guard stillCurrent else { return }
                            #if os(iOS)
                            self.attachedHostView?.syncVideoClipBoundsIfNeeded()
                            #endif
                            self.onVideoAspectChanged?(aspect)
                        }
                    }
                }
            } else {
                formatDesc = nil
                encodedFormatSize = nil
                stateLock.lock()
                if generation == expectedGen && activeMediaLane === lane { _submittedVideoReceipt = nil; submittedMediaLane = nil }
                stateLock.unlock()
                waitingForKeyframe = true
                requestIdrThrottled(force: false)
                return
            }
        }

        let isIdr = hasIdrSlice
        guard let desc = formatDesc, !avcc.isEmpty else {
            // Parameter sets not received yet (or SPS/PPS-only packet): request IDR promptly
            requestIdrThrottled(force: false)
            return
        }

        // If SPS/PPS/VPS changed (e.g. quality/resolution switch), gate on a clean IDR
        // so stale reference P-frames never poison the new CMVideoFormatDescription.
        if paramChanged && !isIdr {
            waitingForKeyframe = true
            requestIdrThrottled(force: false)
            return
        }

        // Strict IDR gate: NEVER feed a P-frame after startup, flush, or VideoToolbox failure!
        if waitingForKeyframe && !isIdr {
            requestIdrThrottled(force: false)
            return
        }

        var needDecoderReset = paramChanged
        if layer.status == .failed || layer.error != nil {
            notReadyBackpressureStreak = 0
            recoverFailedLayer(isHevc: isHevc)
            return
        }
        if layer.requiresFlushToResumeDecoding {
            layer.flush()
            notReadyBackpressureStreak = 0
            needDecoderReset = true
            if isHevc && hevcStallSince == nil {
                hevcStallSince = Date()
                armHevcWatchdogIfNeeded()
            }
            if !isIdr {
                waitingForKeyframe = true
                requestIdrThrottled(force: false)
                return
            }
        }

        if !layer.isReadyForMoreMediaData {
            if isIdr {
                layer.flush()
                notReadyBackpressureStreak = 0
                needDecoderReset = true
                if !layer.isReadyForMoreMediaData {
                    usleep(1000)
                    if !layer.isReadyForMoreMediaData {
                        handleDecodeBackpressure(layer: layer, isHevc: isHevc, immediate: true)
                        return
                    }
                }
            } else {
                // Brief 1.5ms yield for VSync handoff, then NEVER force-enqueue a P-frame into
                // a non-ready AVSampleBufferDisplayLayer (which causes silent HW slice/frame skips
                // and persistent HEVC DPB macroblock corruption!). Flush cleanly and request IDR.
                usleep(1500)
                if !layer.isReadyForMoreMediaData {
                    handleDecodeBackpressure(layer: layer, isHevc: isHevc, immediate: true)
                    return
                }
                // The layer recovered during the bounded wait. Preserve the reference chain.
                notReadyBackpressureStreak = 0
            }
        } else {
            notReadyBackpressureStreak = 0
        }

        var blockBuf: CMBlockBuffer?
        let status = avcc.withUnsafeBytes { rawPtr -> OSStatus in
            guard let base = rawPtr.baseAddress else { return -1 }
            var bb: CMBlockBuffer?
            let s1 = CMBlockBufferCreateWithMemoryBlock(
                allocator: kCFAllocatorDefault,
                memoryBlock: nil,
                blockLength: avcc.count,
                blockAllocator: kCFAllocatorDefault,
                customBlockSource: nil,
                offsetToData: 0,
                dataLength: avcc.count,
                flags: 0,
                blockBufferOut: &bb
            )
            guard s1 == noErr, let bb else { return s1 }
            let s2 = CMBlockBufferReplaceDataBytes(
                with: base,
                blockBuffer: bb,
                offsetIntoDestination: 0,
                dataLength: avcc.count
            )
            blockBuf = bb
            return s2
        }
        guard status == noErr, let blockBuf else { return }

        // Keep relative presentation timestamps ordered across RTP wrap, IDRs and late samples.
        // Ordinary IDRs retain the real cadence instead of injecting a fixed 60fps interval.
        let pts = CMTime(value: presentationClock.advance(rtpTs90k), timescale: 90_000)

        var sampleBuf: CMSampleBuffer?
        var sampleSize = avcc.count
        var timing = CMSampleTimingInfo(
            duration: .invalid,
            presentationTimeStamp: pts,
            decodeTimeStamp: .invalid
        )
        let s3 = CMSampleBufferCreateReady(
            allocator: kCFAllocatorDefault,
            dataBuffer: blockBuf,
            formatDescription: desc,
            sampleCount: 1,
            sampleTimingEntryCount: 1,
            sampleTimingArray: &timing,
            sampleSizeEntryCount: 1,
            sampleSizeArray: &sampleSize,
            sampleBufferOut: &sampleBuf
        )
        guard s3 == noErr, let sampleBuf else { return }

        if let attachments = CMSampleBufferGetSampleAttachmentsArray(sampleBuf, createIfNecessary: true) as? [NSMutableDictionary],
           let dict = attachments.first {
            // Display immediately with zero presentation queue delay!
            dict[kCMSampleAttachmentKey_DisplayImmediately] = kCFBooleanTrue
            if !isIdr {
                dict[kCMSampleAttachmentKey_NotSync] = kCFBooleanTrue
            } else if needDecoderReset {
                dict[kCMSampleBufferAttachmentKey_ResetDecoderBeforeDecoding] = kCFBooleanTrue
            }
        }

        stateLock.lock()
        guard generation == expectedGen, activeMediaLane === lane, displayLayer === layer,
              !sessionResetRequested, !isBackgrounded || _allowBackgroundDecode else {
            stateLock.unlock()
            return
        }
        let enqueueStart = CACurrentMediaTime()
        layer.enqueue(sampleBuf)
        let handoffMs = Float(max(0.05, (CACurrentMediaTime() - enqueueStart) * 1000))
        let afterEnqueue = CFAbsoluteTimeGetCurrent()
        if layer.status == .failed || layer.error != nil {
            stateLock.unlock()
            recoverFailedLayer(isHevc: isHevc)
            return
        }
        if lastSubmitAt > 0 {
            let rawDt = afterEnqueue - lastSubmitAt
            // Ignore sub-4ms radio burst back-to-back timestamps so HUD/ProMotion doesn't see fake 200fps
            if rawDt >= 0.004 {
                let dt = max(0.007, min(0.5, rawDt))
                emaFrameInterval = emaFrameInterval * 0.85 + dt * 0.15
            }
        }
        let liveFps = Float(1.0 / max(0.006, emaFrameInterval))
        lastSubmitAt = afterEnqueue
        lastEnqueueWallTime = afterEnqueue
        let submittedAt = Date()
        _lastSubmittedFrameAt = submittedAt
        submittedMediaLane = lane
        _submittedVideoReceipt = encodedFormatSize.map {
            SubmittedVideoReceipt(submittedAt: submittedAt, width: $0.width, height: $0.height)
        }
        _submittedFrameCount &+= 1
        _submittedFps = liveFps
        let currentActiveFps = proMotionActiveFps
        stateLock.unlock()
        // AVSampleBufferDisplayLayer supplies submission timing.
        onDecodeSubmit?(lane, 0, handoffMs)
        if isHevc {
            hasSubmittedHevcFrame = true
            hevcCleanSubmitCount += 1
            hevcStallSince = nil
            cancelHevcWatchdogLocked()
        }
        if isIdr {
            waitingForKeyframe = false
        }
        if !hasSubmittedFirstFrame {
            hasSubmittedFirstFrame = true
            stateLock.lock()
            proMotionWanted = true
            let floorFps = userPreferredFps
            stateLock.unlock()
            lastDisplayRateUpdate = afterEnqueue
            setProMotionActive(true, preferredFps: max(liveFps, floorFps), lane: lane)
            onFirstFrameSubmitted?(lane)
        } else if (afterEnqueue - lastDisplayRateUpdate >= 0.75)
            || (currentActiveFps > 0 && liveFps > currentActiveFps + 15)
            || (currentActiveFps == 0 && liveFps > 68) {
            stateLock.lock()
            let floorFps = userPreferredFps
            stateLock.unlock()
            let targetFps = max(liveFps, floorFps)
            lastDisplayRateUpdate = afterEnqueue
            if targetFps > 68 || currentActiveFps > 0 {
                setProMotionActive(true, preferredFps: targetFps, lane: lane)
            }
        }
    }

    private func createFormatDescription(sps: Data, pps: Data) -> CMVideoFormatDescription? {
        var desc: CMVideoFormatDescription?
        sps.withUnsafeBytes { spsPtr in
            pps.withUnsafeBytes { ppsPtr in
                guard let spsBase = spsPtr.baseAddress, let ppsBase = ppsPtr.baseAddress else { return }
                let ptrs = [spsBase.assumingMemoryBound(to: UInt8.self),
                            ppsBase.assumingMemoryBound(to: UInt8.self)]
                let sizes = [sps.count, pps.count]
                CMVideoFormatDescriptionCreateFromH264ParameterSets(
                    allocator: kCFAllocatorDefault,
                    parameterSetCount: 2,
                    parameterSetPointers: ptrs,
                    parameterSetSizes: sizes,
                    nalUnitHeaderLength: 4,
                    formatDescriptionOut: &desc
                )
            }
        }
        return desc
    }

    private func createHevcFormatDescription(vps: Data, sps: Data, pps: Data) -> CMVideoFormatDescription? {
        var desc: CMVideoFormatDescription?
        vps.withUnsafeBytes { vpsPtr in
            sps.withUnsafeBytes { spsPtr in
                pps.withUnsafeBytes { ppsPtr in
                    guard let vpsBase = vpsPtr.baseAddress,
                          let spsBase = spsPtr.baseAddress,
                          let ppsBase = ppsPtr.baseAddress else { return }
                    let ptrs = [
                        vpsBase.assumingMemoryBound(to: UInt8.self),
                        spsBase.assumingMemoryBound(to: UInt8.self),
                        ppsBase.assumingMemoryBound(to: UInt8.self),
                    ]
                    let sizes = [vps.count, sps.count, pps.count]
                    CMVideoFormatDescriptionCreateFromHEVCParameterSets(
                        allocator: kCFAllocatorDefault,
                        parameterSetCount: 3,
                        parameterSetPointers: ptrs,
                        parameterSetSizes: sizes,
                        nalUnitHeaderLength: 4,
                        extensions: nil,
                        formatDescriptionOut: &desc
                    )
                }
            }
        }
        return desc
    }
}

#if os(iOS)
/// Weak-free singleton target for ProMotion 120Hz `CADisplayLink` (avoids retain cycles with controller).
private final class ProMotionTicker: NSObject {
    static let shared = ProMotionTicker()
    @objc func noop() {}
}

/// Interactive H.264/HEVC Remote Video Surface with native 2-finger Pinch-to-Zoom (1.0x–5.0x),
/// 2-finger Pan (when zoomed) or 2-finger Smooth Scroll Wheel (when unzoomed), 2-finger Tap Right-Click,
/// and exact inverse-projected video-rect coordinate + unclamped trackpad delta mapping.
struct H264DisplayLayerView: UIViewRepresentable {
    let controller: H264DisplayLayerController
    @Binding var zoomScale: CGFloat
    @Binding var panOffset: CGPoint
    var keyboardPanY: CGFloat = 0
    let pinchZoomEnabled: Bool
    let resetZoomTick: Int
    let onTouch: (_ x: Float, _ y: Float, _ relDx: Float, _ relDy: Float, _ viewPt: CGPoint, _ phase: UITouch.Phase, _ timestamp: TimeInterval) -> Void
    let onTwoFingerScroll: (_ dx: Int32, _ dy: Int32) -> Void
    let onTwoFingerRightClick: () -> Void
    var onThreeFingerMiddleClick: (() -> Void)? = nil
    var onThreeFingerQuickTap: ((_ cx: Float, _ cy: Float) -> Void)? = nil
    var onThreeFingerHoldRightClick: ((_ cx: Float, _ cy: Float) -> Void)? = nil
    var onCanvasTouchActiveChanged: ((Bool) -> Void)? = nil
    var isTouchMode: Bool = false
    var isPrecisionPointerMode: Bool = false
    var isTabletTouchMode: Bool = false
    var allowOneFingerInertiaScroll: Bool = false
    var onTwoFingerPrecisionToggle: ((_ cx: Float, _ cy: Float) -> Void)? = nil
    var onOneFingerScroll: ((_ dx: Int32, _ dy: Int32) -> Void)? = nil
    var onTwoFingerScrollAnchor: ((_ x: Float, _ y: Float) -> Void)? = nil
    var canStartOneFingerInertia: (() -> Bool)? = nil
    var onNativeTouchFrame: ((_ pointerIds: [UInt32], _ phases: [UInt8], _ xs: [Float], _ ys: [Float]) -> Void)? = nil
    var onPencil: ((Float, Float, UITouch.Phase) -> Void)? = nil

    var onNativeTap: ((Float, Float) -> Void)? = nil
    var onPointerHover: ((Float, Float) -> Void)? = nil
    var onIndirectScroll: ((Int32, Int32) -> Void)? = nil
    var onPointerPrimaryButton: ((Float, Float, Bool) -> Void)? = nil
    var onPointerSecondaryButton: ((Float, Float, Bool) -> Void)? = nil
    var hideSystemPointerInVideoRect: Bool = false
    var isGcMouseCapturing: (() -> Bool)? = nil
    var onStageAttached: ((UIView) -> Void)? = nil
    var onViewportGesture: (() -> Void)? = nil

    func makeUIView(context: Context) -> TouchDisplayView {
        let v = TouchDisplayView(controller: controller)
        onStageAttached?(v)
        v.onViewportGesture = onViewportGesture
        v.pinchZoomEnabled = pinchZoomEnabled
        v.onTouch = onTouch
        v.onTwoFingerScroll = onTwoFingerScroll
        v.onTwoFingerRightClick = onTwoFingerRightClick
        v.onThreeFingerMiddleClick = onThreeFingerMiddleClick
        v.onThreeFingerQuickTap = onThreeFingerQuickTap
        v.onThreeFingerHoldRightClick = onThreeFingerHoldRightClick
        v.onCanvasTouchActiveChanged = onCanvasTouchActiveChanged
        v.isTouchMode = isTouchMode
        v.isPrecisionPointerMode = isPrecisionPointerMode
        v.isTabletTouchMode = isTabletTouchMode
        v.allowOneFingerInertiaScroll = allowOneFingerInertiaScroll
        v.onTwoFingerPrecisionToggle = onTwoFingerPrecisionToggle
        v.onOneFingerScroll = onOneFingerScroll
        v.onTwoFingerScrollAnchor = onTwoFingerScrollAnchor
        v.canStartOneFingerInertia = canStartOneFingerInertia
        v.onNativeTouchFrame = onNativeTouchFrame
        v.onNativeTap = onNativeTap
        v.onPointerHover = onPointerHover
        v.onIndirectScroll = onIndirectScroll
        v.onPointerPrimaryButton = onPointerPrimaryButton
        v.onPointerSecondaryButton = onPointerSecondaryButton
        v.setHideSystemPointerInVideoRect(hideSystemPointerInVideoRect)
        v.isGcMouseCapturing = isGcMouseCapturing
        v.onPencil = onPencil
        v.onViewportChanged = { scale, pan in
            if zoomScale != scale { zoomScale = scale }
            if panOffset != pan { panOffset = pan }
        }
        v.lastResetTick = resetZoomTick
        return v
    }

    func updateUIView(_ uiView: TouchDisplayView, context: Context) {
        uiView.onViewportGesture = onViewportGesture
        let wasTablet = uiView.isTabletTouchMode
        uiView.pinchZoomEnabled = pinchZoomEnabled
        uiView.onTouch = onTouch
        uiView.onTwoFingerScroll = onTwoFingerScroll
        uiView.onTwoFingerRightClick = onTwoFingerRightClick
        uiView.onThreeFingerMiddleClick = onThreeFingerMiddleClick
        uiView.onThreeFingerQuickTap = onThreeFingerQuickTap
        uiView.onThreeFingerHoldRightClick = onThreeFingerHoldRightClick
        uiView.onCanvasTouchActiveChanged = onCanvasTouchActiveChanged
        uiView.isTouchMode = isTouchMode
        uiView.isPrecisionPointerMode = isPrecisionPointerMode
        uiView.isTabletTouchMode = isTabletTouchMode
        uiView.allowOneFingerInertiaScroll = allowOneFingerInertiaScroll
        uiView.onTwoFingerPrecisionToggle = onTwoFingerPrecisionToggle
        uiView.onOneFingerScroll = onOneFingerScroll
        uiView.onTwoFingerScrollAnchor = onTwoFingerScrollAnchor
        uiView.canStartOneFingerInertia = canStartOneFingerInertia
        uiView.onNativeTouchFrame = onNativeTouchFrame
        uiView.onNativeTap = onNativeTap
        uiView.onPointerHover = onPointerHover
        uiView.onIndirectScroll = onIndirectScroll
        uiView.onPointerPrimaryButton = onPointerPrimaryButton
        uiView.onPointerSecondaryButton = onPointerSecondaryButton
        uiView.setHideSystemPointerInVideoRect(hideSystemPointerInVideoRect)
        uiView.isGcMouseCapturing = isGcMouseCapturing
        uiView.onPencil = onPencil
        if wasTablet && (!isTabletTouchMode || !isTouchMode) {
            uiView.cancelAllNativeTouches()
        }
        if uiView.lastResetTick != resetZoomTick {
            uiView.lastResetTick = resetZoomTick
            uiView.resetZoom(animated: true)
        } else {
            // Rebase native geometry before accepting SwiftUI's previous-size pan snapshot.
            uiView.reclampPanIfNeeded()
            uiView.applyExternalScaleIfNeeded(zoomScale)
            uiView.applyExternalPanIfNeeded(panOffset)
        }
        uiView.setKeyboardPanY(keyboardPanY)
    }

    final class TouchDisplayView: UIView, UIGestureRecognizerDelegate, UIPointerInteractionDelegate {
        let controller: H264DisplayLayerController
        var pinchZoomEnabled: Bool = true
        var onTouch: ((Float, Float, Float, Float, CGPoint, UITouch.Phase, TimeInterval) -> Void)?
        var onTwoFingerScroll: ((Int32, Int32) -> Void)?
        var onTwoFingerRightClick: (() -> Void)?
        var onThreeFingerMiddleClick: (() -> Void)?
        var onThreeFingerQuickTap: ((Float, Float) -> Void)?
        var onThreeFingerHoldRightClick: ((Float, Float) -> Void)?
        var onCanvasTouchActiveChanged: ((Bool) -> Void)?
        var onViewportGesture: (() -> Void)?
        var onViewportChanged: ((CGFloat, CGPoint) -> Void)?
        var isTouchMode: Bool = false
        var isPrecisionPointerMode: Bool = false
        var isTabletTouchMode: Bool = false
        var allowOneFingerInertiaScroll: Bool = false
        var onTwoFingerPrecisionToggle: ((Float, Float) -> Void)?
        var onOneFingerScroll: ((Int32, Int32) -> Void)?
        var onTwoFingerScrollAnchor: ((Float, Float) -> Void)?
        var canStartOneFingerInertia: (() -> Bool)?
        var onNativeTouchFrame: (([UInt32], [UInt8], [Float], [Float]) -> Void)?
        var onPencil: ((Float, Float, UITouch.Phase) -> Void)?
        var lastResetTick: Int = 0

        private var ignoredLetterboxTouches: Set<ObjectIdentifier> = []
        private var activeNativeTouches: [ObjectIdentifier: (id: UInt32, x: Float, y: Float, startPt: CGPoint)] = [:]
        var onNativeTap: ((Float, Float) -> Void)?
        var onPointerHover: ((Float, Float) -> Void)?
        var onIndirectScroll: ((Int32, Int32) -> Void)?
        var onPointerPrimaryButton: ((Float, Float, Bool) -> Void)?
        var onPointerSecondaryButton: ((Float, Float, Bool) -> Void)?
        var isGcMouseCapturing: (() -> Bool)?
        private var hideSystemPointerInVideoRect: Bool = false
        private var pointerInteraction: UIPointerInteraction? = nil
        private var activePrimaryPointerTouch: (id: ObjectIdentifier, nx: Float, ny: Float)? = nil
        private var activeSecondaryPointerTouch: (id: ObjectIdentifier, nx: Float, ny: Float)? = nil
        private var indirectScrollAccumX: CGFloat = 0
        private var indirectScrollAccumY: CGFloat = 0
        private var indirectScrollLastTrans: CGPoint = .zero
        private var nativeTapCandidate: ObjectIdentifier?
        private var nextNativeTouchId: UInt32 = 1
        private var ignoredPalms = Set<ObjectIdentifier>()
        private var pencil: UITouch?
        private var pencilPoint: (Float, Float) = (0, 0)

        private var scale: CGFloat = 1.0
        private var panOffset: CGPoint = .zero
        private var keyboardPanY: CGFloat = 0
        private var lastLayoutBounds: CGSize = .zero
        private var lastLayoutAspect: CGFloat = 0
        // Layout callbacks may run inside updateUIView. Publish only the latest frame and
        // never replay a previous SwiftUI snapshot over an unacknowledged UIKit gesture.
        private var publicationPending = false
        private var tabletViewportOwned = false
        private var rawPinchScale: CGFloat = 1
        private var previousPinchScale: CGFloat = 1
        private func publishViewport() {
            guard !publicationPending else { return }
            publicationPending = true
            DispatchQueue.main.async { [weak self] in
                guard let self else { return }
                self.onViewportChanged?(self.scale, self.panOffset)
                self.publicationPending = false
            }
        }
        private var pinchStartPan: CGPoint = .zero
        private var pinchAnchor: CGPoint = .zero
        private var lastTwoFingerPt: CGPoint = .zero
        private var scrollAccumX: CGFloat = 0
        private var scrollAccumY: CGFloat = 0
        private var scrollVelX: CGFloat = 0
        private var scrollVelY: CGFloat = 0
        private var scrollInertiaLink: CADisplayLink? = nil
        private var scrollInertiaLastTs: CFTimeInterval = 0
        private var scrollInertiaUsesOneFinger: Bool = false
        private var twoFingerScrollAnchored: Bool = false
        private var twoFingerScrollAnchorPt: CGPoint? = nil
        private var oneFingerScrollLastPt: CGPoint? = nil
        private var oneFingerScrollLastTs: CFTimeInterval = 0
        private var oneFingerScrollLastMoveWallTs: CFTimeInterval = 0
        private var oneFingerScrollVelX: CGFloat = 0
        private var oneFingerScrollVelY: CGFloat = 0
        private var twoFingerChordFirstDownTs: CFTimeInterval = 0
        private var twoFingerChordSecondDownTs: CFTimeInterval = 0
        private var twoFingerChordPeakCount: Int = 0
        private var twoFingerChordValid: Bool = false
        private var twoFingerChordStarts: [ObjectIdentifier: CGPoint] = [:]
        private var lastSingleViewPt: CGPoint? = nil
        private weak var activeSingleTouch: UITouch? = nil
        private enum TwoFingerMode { case undecided, pinch, scrollOrPan }
        private var isMultiTouchGestureActive = false
        private var multiTouchWaitingZero = false
        private var twoFingerMoved = false
        private var threeFingerMoved = false
        private var threeFingerChordActive = false
        private var threeFingerHoldFired = false
        private var threeFingerQuickTapSlopExceeded = false
        private var threeFingerChordStartTs: CFTimeInterval = 0
        private var threeFingerPeakCount: Int = 0
        private var threeFingerCentroidViewPt: CGPoint = .zero
        private var threeFingerChordStarts: [ObjectIdentifier: CGPoint] = [:]
        private var threeFingerHoldWork: DispatchWorkItem? = nil
        private var gestureContaminated = false
        private var trackedTouchStarts: [ObjectIdentifier: CGPoint] = [:]
        private var lastReportedCanvasTouchActive = false
        private var twoFingerMode: TwoFingerMode = .undecided
        /// Strictly bounds-clips the scaled/panned AVSampleBufferDisplayLayer to the fitted video rect
        /// so high-zoom (e.g. 2.2x) macroblocks NEVER spill into letterbox bars below the taskbar.
        private let videoClipLayer: CALayer = {
            let clip = CALayer()
            clip.masksToBounds = true
            clip.backgroundColor = UIColor.black.cgColor
            return clip
        }()

        init(controller: H264DisplayLayerController) {
            self.controller = controller
            super.init(frame: .zero)
            isMultipleTouchEnabled = true
            clipsToBounds = true
            backgroundColor = .black
            videoClipLayer.contentsScale = UIScreen.main.scale
            controller.attachHostView(self)
            layer.addSublayer(videoClipLayer)
            videoClipLayer.addSublayer(controller.displayLayer)

            let pinch = UIPinchGestureRecognizer(target: self, action: #selector(handlePinch(_:)))
            pinch.delegate = self
            pinch.cancelsTouchesInView = false
            addGestureRecognizer(pinch)

            let twoFingerPan = UIPanGestureRecognizer(target: self, action: #selector(handleTwoFingerPan(_:)))
            twoFingerPan.minimumNumberOfTouches = 2
            twoFingerPan.maximumNumberOfTouches = 2
            twoFingerPan.delegate = self
            twoFingerPan.cancelsTouchesInView = false
            addGestureRecognizer(twoFingerPan)

            let twoFingerTap = UITapGestureRecognizer(target: self, action: #selector(handleTwoFingerTap(_:)))
            twoFingerTap.numberOfTouchesRequired = 2
            twoFingerTap.numberOfTapsRequired = 1
            twoFingerTap.delegate = self
            twoFingerTap.cancelsTouchesInView = true
            addGestureRecognizer(twoFingerTap)

            // Strict anti-misfire: 2-finger tap must fail if pinch or 2-finger pan succeeds;
            // 3-finger hold (right-click) & 3-finger quick tap (virtual mouse / middle-click)
            // are handled directly by our unified touch-chord state machine in `dispatch(...)`.
            twoFingerTap.require(toFail: pinch)
            twoFingerTap.require(toFail: twoFingerPan)

            // iPadOS hardware mouse / Magic Keyboard trackpad hover + indirect scroll support
            // (operates seamlessly in ALL modes including Keymap when GCMouse is not capturing raw deltas).
            let hover = UIHoverGestureRecognizer(target: self, action: #selector(handlePointerHover(_:)))
            addGestureRecognizer(hover)

            let indirectScroll = UIPanGestureRecognizer(target: self, action: #selector(handleIndirectScroll(_:)))
            indirectScroll.allowedScrollTypesMask = .all
            indirectScroll.allowedTouchTypes = []
            indirectScroll.cancelsTouchesInView = false
            addGestureRecognizer(indirectScroll)

            let pi = UIPointerInteraction(delegate: self)
            addInteraction(pi)
            pointerInteraction = pi
        }
        required init?(coder: NSCoder) { fatalError() }

        func setHideSystemPointerInVideoRect(_ hide: Bool) {
            guard hideSystemPointerInVideoRect != hide else { return }
            hideSystemPointerInVideoRect = hide
            pointerInteraction?.invalidate()
        }

        func pointerInteraction(
            _ interaction: UIPointerInteraction,
            regionFor request: UIPointerRegionRequest,
            defaultRegion: UIPointerRegion
        ) -> UIPointerRegion? {
            guard hideSystemPointerInVideoRect, !isHardwareMouseOwningPointer() else { return nil }
            let rect = videoContentRect()
            guard rect.width > 1, rect.height > 1, rect.contains(request.location) else { return nil }
            return UIPointerRegion(rect: rect, identifier: "qlink.video.canvas" as NSString)
        }

        func pointerInteraction(
            _ interaction: UIPointerInteraction,
            styleFor region: UIPointerRegion
        ) -> UIPointerStyle? {
            guard (region.identifier as? String) == "qlink.video.canvas" else { return nil }
            return .hidden()
        }

        private func isHardwareMouseOwningPointer() -> Bool {
            isGcMouseCapturing?() ?? false
        }

        @objc private func handlePointerHover(_ gr: UIHoverGestureRecognizer) {
            guard !isHardwareMouseOwningPointer() else { return }
            switch gr.state {
            case .began, .changed:
                let pt = gr.location(in: self)
                guard videoContentRect().insetBy(dx: -4, dy: -4).contains(pt) else { return }
                let (nx, ny) = normalizedDesktopPoint(from: pt, exact: true)
                onPointerHover?(nx, ny)
            default:
                break
            }
        }

        @objc private func handleIndirectScroll(_ gr: UIPanGestureRecognizer) {
            guard !isHardwareMouseOwningPointer() else { return }
            switch gr.state {
            case .began:
                indirectScrollLastTrans = .zero
                indirectScrollAccumX = 0
                indirectScrollAccumY = 0
            case .changed:
                let trans = gr.translation(in: self)
                let dxPt = trans.x - indirectScrollLastTrans.x
                let dyPt = trans.y - indirectScrollLastTrans.y
                indirectScrollLastTrans = trans
                indirectScrollAccumX += dxPt * 4.5
                indirectScrollAccumY += dyPt * 4.5
                let wx = Int32(indirectScrollAccumX.rounded(.towardZero))
                let wy = Int32(indirectScrollAccumY.rounded(.towardZero))
                if wx != 0 || wy != 0 {
                    indirectScrollAccumX -= CGFloat(wx)
                    indirectScrollAccumY -= CGFloat(wy)
                    onIndirectScroll?(-wx, wy)
                }
            default:
                indirectScrollLastTrans = .zero
                indirectScrollAccumX = 0
                indirectScrollAccumY = 0
            }
        }

        /// Allows upper overlay layers (such as Keymap) to forward unclaimed indirect pointer
        /// touches straight into the display canvas without dropping them on the floor.
        func forwardPointerTouches(_ touches: Set<UITouch>, event: UIEvent?, phase: UITouch.Phase) {
            dispatch(touches, event: event, phase: phase)
        }

        func gestureRecognizer(
            _ gestureRecognizer: UIGestureRecognizer,
            shouldReceive touch: UITouch
        ) -> Bool {
            if touch.type == .pencil || pencil != nil || ignoredPalms.contains(ObjectIdentifier(touch)) { return false }
            if isHardwareMouseOwningPointer() && touch.type == .indirectPointer {
                return false
            }
            if isTouchMode && isTabletTouchMode {
                if gestureRecognizer is UIPinchGestureRecognizer { return pinchZoomEnabled }
                return gestureRecognizer is UIPanGestureRecognizer && scale > 1.01
            }
            return true
        }

        func gestureRecognizer(
            _ gestureRecognizer: UIGestureRecognizer,
            shouldRecognizeSimultaneouslyWith otherGestureRecognizer: UIGestureRecognizer
        ) -> Bool {
            // Only combine pinch + two-finger pan; never recognize taps simultaneously with pan/pinch!
            guard gestureRecognizer.view === self && otherGestureRecognizer.view === self else { return false }
            if gestureRecognizer is UITapGestureRecognizer || otherGestureRecognizer is UITapGestureRecognizer {
                return false
            }
            return true
        }

        private func cancelThreeFingerChord(markMoved: Bool) {
            threeFingerHoldWork?.cancel()
            threeFingerHoldWork = nil
            threeFingerChordActive = false
            threeFingerChordStarts.removeAll()
            if markMoved {
                threeFingerMoved = true
                threeFingerQuickTapSlopExceeded = true
            }
        }

        /// Discard the old chord before changing input routes. UIKit can deliver the
        /// remaining up events after a sheet appears or the app becomes inactive.
        func interruptInput() {
            stopScrollInertia()
            cancelPencil()
            if let sec = activeSecondaryPointerTouch {
                activeSecondaryPointerTouch = nil
                onPointerSecondaryButton?(sec.nx, sec.ny, false)
            }
            if let pri = activePrimaryPointerTouch {
                activePrimaryPointerTouch = nil
                onPointerPrimaryButton?(pri.nx, pri.ny, false)
            }
            cancelActiveSingleTouch()
            cancelAllNativeTouches()
            cancelThreeFingerChord(markMoved: false)
            threeFingerHoldFired = false
            threeFingerPeakCount = 0
            threeFingerQuickTapSlopExceeded = false
            for recognizer in gestureRecognizers ?? [] where recognizer.isEnabled {
                recognizer.isEnabled = false
                recognizer.isEnabled = true
            }
            trackedTouchStarts.removeAll()
            twoFingerChordStarts.removeAll()
            ignoredLetterboxTouches.removeAll()
            ignoredPalms.removeAll()
            isMultiTouchGestureActive = false
            multiTouchWaitingZero = false
            tabletViewportOwned = false
            twoFingerChordValid = false
            twoFingerMode = .undecided
            reportCanvasTouchActive(false)
        }

        override func willMove(toWindow newWindow: UIWindow?) {
            super.willMove(toWindow: newWindow)
            if newWindow == nil {
                stopScrollInertia()
                cancelPencil()
                cancelActiveSingleTouch()
                cancelAllNativeTouches()
                cancelThreeFingerChord(markMoved: false)
                threeFingerHoldFired = false
                threeFingerPeakCount = 0
            }
        }

        deinit {
            let holdWork = threeFingerHoldWork
            threeFingerHoldWork = nil
            holdWork?.cancel()
            let link = scrollInertiaLink
            scrollInertiaLink = nil
            if let link {
                if Thread.isMainThread {
                    link.invalidate()
                } else {
                    DispatchQueue.main.async { link.invalidate() }
                }
            }
        }

        override func didMoveToWindow() {
            super.didMoveToWindow()
            if window != nil {
                ensureDisplayLayerAttached()
            }
        }

        func ensureDisplayLayerAttached() {
            let activeLayer = controller.displayLayer
            if videoClipLayer.superlayer !== layer {
                videoClipLayer.removeFromSuperlayer()
                layer.insertSublayer(videoClipLayer, at: 0)
            }
            if let rootSubs = layer.sublayers {
                for sub in rootSubs where sub is AVSampleBufferDisplayLayer {
                    sub.removeFromSuperlayer()
                }
            }
            if let clipSubs = videoClipLayer.sublayers {
                for sub in clipSubs where sub is AVSampleBufferDisplayLayer && sub !== activeLayer {
                    sub.removeFromSuperlayer()
                }
            }
            if activeLayer.superlayer !== videoClipLayer {
                activeLayer.removeFromSuperlayer()
                videoClipLayer.insertSublayer(activeLayer, at: 0)
            }
            syncVideoClipGeometry(animated: false)
        }

        func syncVideoClipBoundsIfNeeded() {
            guard bounds.width > 0 && bounds.height > 0 else { return }
            reclampPanIfNeeded()
        }

        override func layoutSubviews() {
            super.layoutSubviews()
            _ = refreshLayoutGeometry()
            ensureDisplayLayerAttached()
        }

        /// Keep the same normalized focal point when orientation, toolbar reserves or
        /// source aspect changes. A stale SwiftUI echo is ignored while publishing the new pan.
        @discardableResult
        private func refreshLayoutGeometry() -> Bool {
            guard bounds.width > 0 && bounds.height > 0 else { return false }
            let aspect = controller.videoAspect
            let boundsChanged = abs(bounds.width - lastLayoutBounds.width) > 0.5 || abs(bounds.height - lastLayoutBounds.height) > 0.5
            let aspectChanged = abs(aspect - lastLayoutAspect) > 0.002
            guard boundsChanged || aspectChanged else { return false }

            let previousSize = lastLayoutBounds
            let previousAspect = lastLayoutAspect
            let previousPan = panOffset
            lastLayoutBounds = bounds.size
            lastLayoutAspect = aspect
            if scale > 1.01 && previousSize.width > 0 && previousSize.height > 0 && previousAspect > 0 {
                let old = IOSRemoteViewportGeometry(size: previousSize, aspect: previousAspect, zoom: scale, pan: panOffset, keyboardY: keyboardPanY)
                let next = IOSRemoteViewportGeometry(size: bounds.size, aspect: aspect, zoom: scale, keyboardY: keyboardPanY)
                let anchorNorm = old.normalizedPoint(pinchAnchor)
                panOffset = next.rebasedPan(from: old)
                pinchStartPan = panOffset
                if let pinch = gestureRecognizers?.compactMap({ $0 as? UIPinchGestureRecognizer }).first(where: { $0.state == .began || $0.state == .changed }) {
                    pinchAnchor = pinch.location(in: self)
                    previousPinchScale = max(0.001, pinch.scale)
                    rawPinchScale = scale
                } else {
                    pinchAnchor = viewportGeometry().screenPoint(anchorNorm)
                }
            } else if scale > 1.01 {
                clampPan()
            }
            if hypot(previousPan.x - panOffset.x, previousPan.y - panOffset.y) > 0.25 {
                publishViewport()
            }
            return true
        }

        func reclampPanIfNeeded() {
            if refreshLayoutGeometry() {
                syncVideoClipGeometry(animated: false)
            }
        }

        func resetZoom(animated: Bool) {
            scale = 1.0
            panOffset = .zero
            applyTransform(animated: animated)
            publishViewport()
        }

        func applyExternalScaleIfNeeded(_ targetScale: CGFloat) {
            guard !publicationPending, !isMultiTouchGestureActive, targetScale.isFinite else { return }
            let clamped = min(5.0, max(1.0, targetScale))
            guard abs(scale - clamped) > 0.005 else { return }
            scale = clamped
            if scale <= 1.01 {
                panOffset = .zero
            } else {
                clampPan()
            }
            applyTransform(animated: false)
        }

        func applyExternalPanIfNeeded(_ targetPan: CGPoint) {
            guard scale > 1.01, !publicationPending, !isMultiTouchGestureActive else { return }
            guard hypot(panOffset.x - targetPan.x, panOffset.y - targetPan.y) > 0.25 else { return }
            panOffset = targetPan
            clampPan()
            applyTransform(animated: false)
        }

        func setKeyboardPanY(_ targetY: CGFloat) {
            guard keyboardPanY != targetY else { return }
            keyboardPanY = targetY
            applyTransform(animated: !isMultiTouchGestureActive && activeSingleTouch == nil)
        }

        private func cancelActiveSingleTouch() {
            let hadActive = activeSingleTouch != nil || lastSingleViewPt != nil
            activeSingleTouch = nil
            lastSingleViewPt = nil
            if hadActive {
                onTouch?(0, 0, 0, 0, .zero, .cancelled, 0)
            }
        }

        @objc private func handleTwoFingerTap(_ gr: UITapGestureRecognizer) {
            guard gr.state == .ended && !twoFingerMoved && !threeFingerMoved && !gestureContaminated else { return }
            let gap = twoFingerChordSecondDownTs - twoFingerChordFirstDownTs
            guard twoFingerChordValid, twoFingerChordPeakCount == 2, gap >= 0, gap <= 0.160 else { return }
            if isTouchMode {
                cancelActiveSingleTouch()
                let cPt = gr.location(in: self)
                let (cx, cy) = normalizedDesktopPoint(from: cPt)
                onTwoFingerPrecisionToggle?(cx, cy)
                // Strictly suppress right-click in touch mode
                return
            }
            cancelActiveSingleTouch()
            onTwoFingerRightClick?()
        }

        private func stopScrollInertia() {
            scrollInertiaLink?.invalidate()
            scrollInertiaLink = nil
            scrollInertiaLastTs = 0
            scrollVelX = 0
            scrollVelY = 0
            scrollInertiaUsesOneFinger = false
        }

        private func startScrollInertia(vx: CGFloat, vy: CGFloat, useOneFinger: Bool = false) {
            stopScrollInertia()
            guard hypot(vx, vy) >= 120 else { return }
            scrollVelX = vx
            scrollVelY = vy
            scrollAccumX = 0
            scrollAccumY = 0
            scrollInertiaUsesOneFinger = useOneFinger
            scrollInertiaLastTs = 0
            let proxy = ScrollInertiaLinkProxy(owner: self)
            let link = CADisplayLink(target: proxy, selector: #selector(ScrollInertiaLinkProxy.tick(_:)))
            if #available(iOS 15.0, *) {
                link.preferredFrameRateRange = CAFrameRateRange(minimum: 60, maximum: 120, preferred: 120)
            }
            link.add(to: .main, forMode: .common)
            scrollInertiaLink = link
        }

        @objc fileprivate func stepScrollInertia(_ link: CADisplayLink) {
            let dt: CGFloat
            if scrollInertiaLastTs == 0 {
                dt = 1.0 / 120.0
            } else {
                dt = CGFloat(min(0.033, max(0.004, link.timestamp - scrollInertiaLastTs)))
            }
            scrollInertiaLastTs = link.timestamp
            // Frame-rate independent exponential decay equivalent to 0.90 per 16.6ms tick
            let decay = pow(0.90, dt * 60.0)
            scrollVelX *= decay
            scrollVelY *= decay
            let stepPxX = scrollVelX * dt
            let stepPxY = scrollVelY * dt
            if hypot(scrollVelX, scrollVelY) < 34.0 {
                stopScrollInertia()
                return
            }
            scrollAccumX += stepPxX
            scrollAccumY += stepPxY
            let step: CGFloat = 9.5
            var wx: Int32 = 0
            var wy: Int32 = 0
            if abs(scrollAccumY) >= step {
                let ticks = Int32(scrollAccumY / step)
                wy = ticks * 40
                scrollAccumY -= CGFloat(ticks) * step
            }
            if abs(scrollAccumX) >= step {
                let ticks = Int32(scrollAccumX / step)
                wx = -ticks * 40
                scrollAccumX -= CGFloat(ticks) * step
            }
            if wx != 0 || wy != 0 {
                if scrollInertiaUsesOneFinger {
                    (onOneFingerScroll ?? onTwoFingerScroll)?(wx, wy)
                } else {
                    onTwoFingerScroll?(wx, wy)
                }
            }
        }

        private func finishMultiTouchSafely(remainingTouches: Int = 0) {
            // A simultaneous recognizer may still own the pinch. Keep ownership
            // until the next fresh touch so the remaining finger cannot start a scroll.
            if remainingTouches == 0 && trackedTouchStarts.isEmpty {
                multiTouchWaitingZero = false
                isMultiTouchGestureActive = false
            } else {
                // Keep multi-touch guard armed until ALL active touches actually end/cancel.
                multiTouchWaitingZero = true
            }
        }

        // The camera overlay owns hit testing over the game. Use the same viewport
        // integration and clipping as the canvas, with centers in window coordinates.
        func transformFromCamera(center: CGPoint, factor: CGFloat?) {
            guard pencil == nil, !isMultiTouchGestureActive else { return }
            let sample = convert(center, from: nil)
            guard let factor else {
                stopScrollInertia()
                onViewportGesture?()
                pinchStartPan = panOffset
                rawPinchScale = scale
                pinchAnchor = sample
                return
            }
            guard factor.isFinite, factor > 0 else { return }
            if pinchZoomEnabled { rawPinchScale = min(5, max(1, rawPinchScale * factor)) }
            applyPinchSample(sample)
        }

        private func applyPinchSample(_ sample: CGPoint) {
            let center = hypot(sample.x - pinchAnchor.x, sample.y - pinchAnchor.y) < 0.6 ? pinchAnchor : sample
            let next = rawPinchScale
            let zoomChanged = abs(next - scale) >= scale * 0.003 || next == 1 || next == 5
            let ratio = zoomChanged ? next / scale : 1
            guard ratio != 1 || center != pinchAnchor else { return }
            if zoomChanged { scale = next }
            let ax = pinchAnchor.x - bounds.midX
            let ay = pinchAnchor.y - bounds.midY - keyboardPanY
            panOffset = CGPoint(
                x: ax * (1 - ratio) + pinchStartPan.x * ratio + center.x - pinchAnchor.x,
                y: ay * (1 - ratio) + pinchStartPan.y * ratio + center.y - pinchAnchor.y
            )
            clampPan()
            pinchStartPan = panOffset
            pinchAnchor = center
            applyTransform(animated: false)
            publishViewport()
        }

        @objc private func handlePinch(_ gr: UIPinchGestureRecognizer) {
            guard pinchZoomEnabled, pencil == nil else { return }
            switch gr.state {
            case .began:
                stopScrollInertia()
                onViewportGesture?()
                isMultiTouchGestureActive = true
                multiTouchWaitingZero = false
                cancelActiveSingleTouch()
                rawPinchScale = scale
                previousPinchScale = 1
                pinchStartPan = panOffset
                pinchAnchor = gr.location(in: self)
            case .changed:
                guard gr.numberOfTouches == 2, gr.scale.isFinite, gr.scale > 0 else { return }
                if twoFingerMode != .pinch {
                    let takingOverPan = twoFingerMode == .scrollOrPan
                    guard abs(gr.scale - 1) >= (takingOverPan ? 0.09 : 0.05) else { return }
                    takeTabletViewport()
                    if takingOverPan {
                        pinchStartPan = panOffset
                        pinchAnchor = gr.location(in: self)
                    }
                    twoFingerMode = .pinch
                    twoFingerChordValid = false
                }
                twoFingerMoved = true
                twoFingerChordValid = false
                cancelThreeFingerChord(markMoved: true)
                // Integrate from the last *clamped* frame. Otherwise motion beyond a
                // boundary must be unwound before the desktop can move again.
                rawPinchScale = min(5, max(1, rawPinchScale * gr.scale / previousPinchScale))
                previousPinchScale = gr.scale
                let sample = gr.location(in: self)
                applyPinchSample(sample)
            case .ended, .cancelled, .failed:
                if twoFingerMode == .pinch && scale <= 1.01 {
                    scale = 1.0
                    panOffset = .zero
                    applyTransform(animated: true)
                    publishViewport()
                }
                finishMultiTouchSafely(remainingTouches: gr.numberOfTouches)
            default: break
            }
        }

        @objc private func handleTwoFingerPan(_ gr: UIPanGestureRecognizer) {
            guard pencil == nil else { return }
            switch gr.state {
            case .began:
                stopScrollInertia()
                onViewportGesture?()
                isMultiTouchGestureActive = true
                multiTouchWaitingZero = false
                twoFingerMoved = false
                cancelActiveSingleTouch()
                lastTwoFingerPt = gr.translation(in: self)
                scrollAccumX = 0
                scrollAccumY = 0
                twoFingerScrollAnchored = false
                twoFingerScrollAnchorPt = gr.location(in: self)
            case .changed:
                if twoFingerMode == .pinch || gr.numberOfTouches != 2 { return }
                let tr = gr.translation(in: self)
                // Use centroid travel for ownership, independent of individual finger travel.
                if twoFingerMode == .undecided && hypot(tr.x, tr.y) >= 8.0 {
                    twoFingerMoved = true
                    twoFingerChordValid = false
                    cancelThreeFingerChord(markMoved: true)
                    twoFingerMode = .scrollOrPan
                    lastTwoFingerPt = tr
                }
                guard twoFingerMode == .scrollOrPan else { return }
                if scale > 1.01 {
                    takeTabletViewport()
                    let stepX = tr.x - lastTwoFingerPt.x
                    let stepY = tr.y - lastTwoFingerPt.y
                    lastTwoFingerPt = tr
                    panOffset = CGPoint(x: panOffset.x + stepX, y: panOffset.y + stepY)
                    clampPan()
                    applyTransform(animated: false)
                    publishViewport()
                } else {
                    guard !(isTouchMode && isTabletTouchMode) else { return }
                    var stepX = tr.x - lastTwoFingerPt.x
                    var stepY = tr.y - lastTwoFingerPt.y
                    lastTwoFingerPt = tr
                    // Ergonomic 2.2:1 dominant-axis lock suppresses unintended lateral wobble during vertical scroll
                    if abs(stepY) > abs(stepX) * 2.2 {
                        stepX = 0
                    } else if abs(stepX) > abs(stepY) * 2.2 {
                        stepY = 0
                    }
                    scrollAccumX += stepX
                    scrollAccumY += stepY
                    let threshold: CGFloat = 9.5
                    var wx: Int32 = 0
                    var wy: Int32 = 0
                    if abs(scrollAccumY) >= threshold {
                        let ticks = Int32(scrollAccumY / threshold)
                        wy = ticks * 40
                        scrollAccumY -= CGFloat(ticks) * threshold
                    }
                    if abs(scrollAccumX) >= threshold {
                        let ticks = Int32(scrollAccumX / threshold)
                        wx = -ticks * 40
                        scrollAccumX -= CGFloat(ticks) * threshold
                    }
                    if wx != 0 || wy != 0 {
                        if isTouchMode && !isPrecisionPointerMode && !twoFingerScrollAnchored {
                            twoFingerScrollAnchored = true
                            let anchorPt = twoFingerScrollAnchorPt ?? gr.location(in: self)
                            if videoContentRect().insetBy(dx: -4, dy: -4).contains(anchorPt) {
                                let (nx, ny) = normalizedDesktopPoint(from: anchorPt)
                                onTwoFingerScrollAnchor?(nx, ny)
                            }
                        }
                        onTwoFingerScroll?(wx, wy)
                    }
                }
            case .ended, .cancelled, .failed:
                let twoFingerDrivesScroll = scale <= 1.01 && !(isTouchMode && isTabletTouchMode)
                if gr.state == .ended && twoFingerMoved && twoFingerMode != .pinch && twoFingerDrivesScroll {
                    let v = gr.velocity(in: self)
                    startScrollInertia(vx: v.x, vy: v.y)
                }
                finishMultiTouchSafely(remainingTouches: gr.numberOfTouches)
            default: break
            }
        }

        private func viewportGeometry() -> IOSRemoteViewportGeometry {
            IOSRemoteViewportGeometry(size: bounds.size, aspect: controller.videoAspect, zoom: scale,
                                      pan: panOffset, keyboardY: keyboardPanY)
        }

        private func clampPan() {
            panOffset = viewportGeometry().clampedPan(panOffset)
        }

        private func fittedClipRect() -> CGRect {
            viewportGeometry().shiftedClip
        }

        private func syncVideoClipGeometry(animated: Bool) {
            guard bounds.width > 0 && bounds.height > 0 else { return }
            let activeLayer = controller.displayLayer
            let clipRect = fittedClipRect()
            CATransaction.begin()
            CATransaction.setDisableActions(!animated)
            if animated {
                CATransaction.setAnimationDuration(0.24)
            } else {
                if videoClipLayer.animation(forKey: "position") != nil {
                    videoClipLayer.removeAnimation(forKey: "position")
                }
                if videoClipLayer.animation(forKey: "bounds") != nil {
                    videoClipLayer.removeAnimation(forKey: "bounds")
                }
                if activeLayer.animation(forKey: "transform") != nil {
                    activeLayer.removeAnimation(forKey: "transform")
                }
                if activeLayer.animation(forKey: "bounds") != nil {
                    activeLayer.removeAnimation(forKey: "bounds")
                }
                if activeLayer.animation(forKey: "position") != nil {
                    activeLayer.removeAnimation(forKey: "position")
                }
            }
            videoClipLayer.masksToBounds = true
            videoClipLayer.bounds = CGRect(origin: .zero, size: clipRect.size)
            videoClipLayer.position = CGPoint(x: clipRect.midX, y: clipRect.midY)
            activeLayer.bounds = CGRect(origin: .zero, size: clipRect.size)
            activeLayer.position = CGPoint(x: clipRect.width * 0.5, y: clipRect.height * 0.5)
            var t = CATransform3DIdentity
            t = CATransform3DTranslate(t, panOffset.x, panOffset.y, 0)
            t = CATransform3DScale(t, scale, scale, 1)
            activeLayer.transform = t
            CATransaction.commit()
            pointerInteraction?.invalidate()
        }

        private func applyTransform(animated: Bool) {
            syncVideoClipGeometry(animated: animated)
        }

        private func fittedVideoSize() -> (vx0: CGFloat, vy0: CGFloat, vidW: CGFloat, vidH: CGFloat) {
            let rect = viewportGeometry().fittedRect
            return (rect.minX, rect.minY, max(1, rect.width), max(1, rect.height))
        }

        /// Maps touch point through inverse zoom/pan (+ keyboard auto-pan) into true normalized [0..1] desktop coords.
        /// Uses a 4pt corner-snap + 4..14pt smooth quadratic ease so desktop corners stay effortless to reach
        /// without hijacking taps on edge tabs, close buttons, or scrollbars.
        private static func ergonomicEdgeAxis(_ rel: CGFloat, span: CGFloat, hardSnap: CGFloat, easeBand: CGFloat) -> Float {
            guard span > 1 else { return 0.5 }
            if rel <= hardSnap { return 0.0 }
            if rel >= span - hardSnap { return 1.0 }
            if rel < easeBand {
                let t = (rel - hardSnap) / max(1.0, easeBand - hardSnap)
                let eased = t * t * (easeBand / span)
                return Float(max(0.0, min(1.0, eased)))
            }
            if rel > span - easeBand {
                let d = span - rel
                let t = (d - hardSnap) / max(1.0, easeBand - hardSnap)
                let eased = 1.0 - t * t * (easeBand / span)
                return Float(max(0.0, min(1.0, eased)))
            }
            return Float(max(0.0, min(1.0, rel / span)))
        }

        private func normalizedDesktopPoint(from viewPoint: CGPoint, exact: Bool = false) -> (Float, Float) {
            let viewport = viewportGeometry()
            if exact {
                let norm = viewport.normalizedPoint(viewPoint)
                return (Float(norm.x), Float(norm.y))
            }
            let unzoomed = viewport.unzoomedPoint(viewPoint)
            let rect = viewport.fittedRect
            let hardSnap = 2.0 / viewport.zoom
            let easeBand = 4.0 / viewport.zoom
            let nx = Self.ergonomicEdgeAxis(unzoomed.x - rect.minX, span: rect.width, hardSnap: hardSnap, easeBand: easeBand)
            let ny = Self.ergonomicEdgeAxis(unzoomed.y - rect.minY, span: rect.height, hardSnap: hardSnap, easeBand: easeBand)
            return (nx, ny)
        }

        private func reportCanvasTouchActive(_ active: Bool) {
            if active != lastReportedCanvasTouchActive {
                lastReportedCanvasTouchActive = active
                onCanvasTouchActiveChanged?(active)
            }
        }

        private func filterIndirectPointerTouches(_ touches: Set<UITouch>) -> Set<UITouch> {
            guard isHardwareMouseOwningPointer() else { return touches }
            return touches.filter {
                $0.type != .indirectPointer
                    || activeSecondaryPointerTouch?.id == ObjectIdentifier($0)
                    || activePrimaryPointerTouch?.id == ObjectIdentifier($0)
            }
        }

        private func videoContentRect() -> CGRect {
            let visible = viewportGeometry().visibleClip
            return visible.isEmpty ? .null : visible
        }

        private func takeTabletViewport() {
            guard isTouchMode && isTabletTouchMode && !tabletViewportOwned else { return }
            tabletViewportOwned = true
            cancelAllNativeTouches()
            reportCanvasTouchActive(false)
        }

        func cancelAllNativeTouches() {
            nativeTapCandidate = nil
            guard !activeNativeTouches.isEmpty else { return }
            var ids: [UInt32] = []
            var phases: [UInt8] = []
            var xs: [Float] = []
            var ys: [Float] = []
            for entry in activeNativeTouches.values.prefix(5) {
                ids.append(entry.id)
                phases.append(4) // Cancel
                xs.append(entry.x)
                ys.append(entry.y)
            }
            activeNativeTouches.removeAll()
            if !ids.isEmpty {
                onNativeTouchFrame?(ids, phases, xs, ys)
            }
        }

        private func dispatchNativeTabletTouches(_ touches: Set<UITouch>, event: UIEvent?, phase: UITouch.Phase) {
            var changedIds: [ObjectIdentifier: UInt8] = [:]
            var completedTap: (Float, Float)?
            var emittedContacts: [(id: UInt32, phase: UInt8, x: Float, y: Float)] = []

            for t in touches {
                let key = ObjectIdentifier(t)
                let pt = t.location(in: self)
                let (nx, ny) = normalizedDesktopPoint(from: pt)
                switch phase {
                case .began:
                    guard activeNativeTouches.count < 5 else { continue }
                    let id = nextNativeTouchId
                    nextNativeTouchId = nextNativeTouchId >= 10_000 ? 1 : nextNativeTouchId + 1
                    nativeTapCandidate = activeNativeTouches.isEmpty && touches.count == 1 ? key : nil
                    activeNativeTouches[key] = (id: id, x: nx, y: ny, startPt: pt)
                    changedIds[key] = 1 // Down
                    emittedContacts.append((id: id, phase: 1, x: nx, y: ny))
                case .moved:
                    guard var cur = activeNativeTouches[key] else { continue }
                    if hypot(pt.x - cur.startPt.x, pt.y - cur.startPt.y) > 10 { nativeTapCandidate = nil }
                    cur.x = nx
                    cur.y = ny
                    activeNativeTouches[key] = cur
                    changedIds[key] = 2 // Move
                    emittedContacts.append((id: cur.id, phase: 2, x: nx, y: ny))
                case .ended:
                    if let cur = activeNativeTouches.removeValue(forKey: key) {
                        if nativeTapCandidate == key && hypot(pt.x - cur.startPt.x, pt.y - cur.startPt.y) <= 10 {
                            completedTap = (nx, ny)
                        }
                        nativeTapCandidate = nil
                        changedIds[key] = 3 // Up
                        emittedContacts.append((id: cur.id, phase: 3, x: nx, y: ny))
                    }
                case .cancelled:
                    if let cur = activeNativeTouches.removeValue(forKey: key) {
                        nativeTapCandidate = nil
                        changedIds[key] = 4 // Cancel
                        emittedContacts.append((id: cur.id, phase: 4, x: nx, y: ny))
                    }
                default:
                    break
                }
            }

            // Include other active stationary contacts in the simultaneous frame (Windows InjectTouchInput expects all live contacts).
            for (key, cur) in activeNativeTouches where changedIds[key] == nil && emittedContacts.count < 5 {
                emittedContacts.append((id: cur.id, phase: 2, x: cur.x, y: cur.y))
            }

            reportCanvasTouchActive(!activeNativeTouches.isEmpty)
            guard !emittedContacts.isEmpty else { return }
            let ids = emittedContacts.map(\.id)
            let phases = emittedContacts.map(\.phase)
            let xs = emittedContacts.map(\.x)
            let ys = emittedContacts.map(\.y)
            onNativeTouchFrame?(ids, phases, xs, ys)
            // Changing the projection between a native down and up makes the host
            // interpret a tap as a drag. Move only after the up has been sent.
            if let tap = completedTap { onNativeTap?(tap.0, tap.1) }
        }

        private func cancelPencil() {
            guard pencil != nil else { return }
            pencil = nil
            onPencil?(pencilPoint.0, pencilPoint.1, .cancelled)
            reportCanvasTouchActive(false)
        }

        private func dispatchPencil(_ touch: UITouch, event: UIEvent?, phase: UITouch.Phase) {
            if phase == .began {
                guard videoContentRect().contains(touch.location(in: self)) else { return }
                cancelPencil()
                stopScrollInertia()
                cancelActiveSingleTouch()
                cancelAllNativeTouches()
                // Contacts that began before the Pencil touched down are palms too.
                for other in event?.touches(for: self) ?? [] where other.type == .direct {
                    ignoredPalms.insert(ObjectIdentifier(other))
                }
                trackedTouchStarts.removeAll()
                twoFingerChordValid = false
                multiTouchWaitingZero = false
                isMultiTouchGestureActive = false
                pencil = touch
                reportCanvasTouchActive(true)
            }
            guard pencil === touch else { return }
            if phase == .cancelled {
                cancelPencil()
                return
            }
            let samples = phase == .moved ? (event?.coalescedTouches(for: touch) ?? [touch]) : [touch]
            for sample in samples {
                pencilPoint = normalizedDesktopPoint(from: sample.preciseLocation(in: self), exact: true)
                onPencil?(pencilPoint.0, pencilPoint.1, phase)
            }
            if phase == .ended {
                pencil = nil
                reportCanvasTouchActive(false)
            }
        }

        private func dispatch(_ rawTouches: Set<UITouch>, event: UIEvent?, phase: UITouch.Phase) {
            if let pen = rawTouches.first(where: { $0.type == .pencil }) {
                dispatchPencil(pen, event: event, phase: phase)
                return
            }
            // Suppress palm contacts until lift, including any still down after the pen lifts.
            if pencil != nil {
                for touch in rawTouches {
                    if phase == .ended || phase == .cancelled {
                        ignoredPalms.remove(ObjectIdentifier(touch))
                    } else {
                        ignoredPalms.insert(ObjectIdentifier(touch))
                    }
                }
                return
            }
            let filtered = filterIndirectPointerTouches(rawTouches).filter { touch in
                let id = ObjectIdentifier(touch)
                if phase == .began { ignoredPalms.remove(id) }
                guard ignoredPalms.contains(id) else { return true }
                if phase == .ended || phase == .cancelled { ignoredPalms.remove(id) }
                return false
            }
            guard !filtered.isEmpty else { return }

            // Handle unlocked iPadOS / AssistiveTouch indirect mouse & trackpad clicks directly
            // at exact inverse-projected desktop coordinates (0-offset, bypasses touch-trackpad acceleration).
            if let secTouch = filtered.first(where: { t in
                t.type == .indirectPointer && (
                    (phase == .began && (event?.buttonMask.contains(.secondary) ?? false))
                    || activeSecondaryPointerTouch?.id == ObjectIdentifier(t)
                )
            }) {
                let pt = secTouch.location(in: self)
                let (nx, ny) = normalizedDesktopPoint(from: pt, exact: true)
                switch phase {
                case .began:
                    guard videoContentRect().insetBy(dx: -4, dy: -4).contains(pt) else { return }
                    activeSecondaryPointerTouch = (ObjectIdentifier(secTouch), nx, ny)
                    onPointerSecondaryButton?(nx, ny, true)
                case .moved:
                    activeSecondaryPointerTouch = (ObjectIdentifier(secTouch), nx, ny)
                    onPointerHover?(nx, ny)
                case .ended, .cancelled:
                    activeSecondaryPointerTouch = nil
                    onPointerSecondaryButton?(nx, ny, false)
                default:
                    break
                }
                return
            }

            if let priTouch = filtered.first(where: { t in
                t.type == .indirectPointer && (
                    phase == .began || activePrimaryPointerTouch?.id == ObjectIdentifier(t)
                )
            }) {
                let pt = priTouch.location(in: self)
                let (nx, ny) = normalizedDesktopPoint(from: pt, exact: true)
                switch phase {
                case .began:
                    guard videoContentRect().insetBy(dx: -4, dy: -4).contains(pt) else { return }
                    activePrimaryPointerTouch = (ObjectIdentifier(priTouch), nx, ny)
                    onPointerPrimaryButton?(nx, ny, true)
                case .moved:
                    activePrimaryPointerTouch = (ObjectIdentifier(priTouch), nx, ny)
                    onPointerHover?(nx, ny)
                case .ended, .cancelled:
                    activePrimaryPointerTouch = nil
                    onPointerPrimaryButton?(nx, ny, false)
                default:
                    break
                }
                return
            }

            // Never leak unclaimed indirect pointer touches (e.g. letterbox .moved/.ended) into finger gestures.
            let directFiltered = filtered.filter { $0.type != .indirectPointer }
            guard !directFiltered.isEmpty else { return }

            // Letterbox Black-Bar Guard: in Direct Touch & Tablet Multi-Touch modes, ignore touches
            // starting in portrait black letterbox bars so taps never clamp to desktop edges!
            let touches: Set<UITouch>
            if isTouchMode && !isPrecisionPointerMode {
                if phase == .began {
                    let validRect = videoContentRect().insetBy(dx: -4, dy: -4)
                    var accepted: Set<UITouch> = []
                    for t in directFiltered {
                        let key = ObjectIdentifier(t)
                        if validRect.contains(t.location(in: self)) {
                            accepted.insert(t)
                        } else {
                            ignoredLetterboxTouches.insert(key)
                        }
                    }
                    touches = accepted
                } else {
                    var accepted: Set<UITouch> = []
                    for t in directFiltered {
                        let key = ObjectIdentifier(t)
                        if ignoredLetterboxTouches.contains(key) {
                            if phase == .ended || phase == .cancelled {
                                ignoredLetterboxTouches.remove(key)
                            }
                        } else {
                            accepted.insert(t)
                        }
                    }
                    touches = accepted
                }
            } else {
                if phase == .ended || phase == .cancelled {
                    for t in directFiltered { ignoredLetterboxTouches.remove(ObjectIdentifier(t)) }
                }
                touches = directFiltered
            }
            guard !touches.isEmpty else { return }

            let contacts = event?.touches(for: self)?.filter { $0.type == .direct } ?? []
            if phase == .began && !contacts.isEmpty && contacts.allSatisfy({ $0.phase == .began }) {
                trackedTouchStarts.removeAll()
                multiTouchWaitingZero = false
                isMultiTouchGestureActive = false
                tabletViewportOwned = false
                twoFingerMode = .undecided
            }
            // A local transform owns the entire chord, including the last finger up.
            if isTouchMode && isTabletTouchMode {
                cancelActiveSingleTouch()
                if !tabletViewportOwned {
                    dispatchNativeTabletTouches(touches, event: event, phase: phase)
                }
                if !contacts.isEmpty && contacts.allSatisfy({ $0.phase == .ended || $0.phase == .cancelled }) {
                    tabletViewportOwned = false
                    isMultiTouchGestureActive = false
                    multiTouchWaitingZero = false
                }
                return
            }

            let allViewTouches = event?.touches(for: self)?.filter {
                $0.type != .pencil && $0.type != .indirectPointer
                    && !ignoredPalms.contains(ObjectIdentifier($0))
                    && !ignoredLetterboxTouches.contains(ObjectIdentifier($0))
            } ?? []
            let activeViewTouches = allViewTouches.filter {
                $0.phase == .began || $0.phase == .moved || $0.phase == .stationary
            }
            let selfActiveCount = activeViewTouches.count

            if phase == .began {
                // If all touches currently on the view are fresh `.began` touches, any prior
                // cancelled multi-touch gesture has fully completed.
                if multiTouchWaitingZero && !allViewTouches.isEmpty && allViewTouches.allSatisfy({ $0.phase == .began }) {
                    multiTouchWaitingZero = false
                    isMultiTouchGestureActive = false
                }
                stopScrollInertia()
                oneFingerScrollLastPt = nil
                oneFingerScrollLastTs = 0
                oneFingerScrollLastMoveWallTs = 0
                oneFingerScrollVelX = 0
                oneFingerScrollVelY = 0
                let now = CACurrentMediaTime()
                if trackedTouchStarts.isEmpty {
                    twoFingerMode = .undecided
                    gestureContaminated = false
                    twoFingerMoved = false
                    threeFingerMoved = false
                    cancelThreeFingerChord(markMoved: false)
                    threeFingerHoldFired = false
                    threeFingerQuickTapSlopExceeded = false
                    threeFingerPeakCount = 0
                    twoFingerChordFirstDownTs = now
                    twoFingerChordSecondDownTs = touches.count == 2 ? now : 0
                    twoFingerChordPeakCount = touches.count
                    twoFingerChordValid = touches.count <= 2
                    twoFingerChordStarts.removeAll()
                } else if selfActiveCount == 2 && twoFingerChordPeakCount < 2 {
                    twoFingerChordPeakCount = 2
                    twoFingerChordSecondDownTs = now
                    if (now - twoFingerChordFirstDownTs) > 0.160 {
                        twoFingerChordValid = false
                    }
                } else if selfActiveCount >= 3 {
                    twoFingerChordPeakCount = max(twoFingerChordPeakCount, selfActiveCount)
                    twoFingerChordValid = false
                }
                for t in touches {
                    let pt = t.location(in: self)
                    trackedTouchStarts[ObjectIdentifier(t)] = pt
                    twoFingerChordStarts[ObjectIdentifier(t)] = pt
                }

                // Unified 3-finger chord detection:
                // - Direct-touch 3-finger press-and-hold (0.40s, per-finger slop <= 18pt) -> Right-click at centroid.
                // - 3-finger quick tap (<= 0.26s, per-finger slop <= 16pt, suppressed if hold fired)
                //   -> Summon/toggle virtual mouse in direct-touch mode, or middle-click in pointer mode.
                if selfActiveCount == 3 && !threeFingerChordActive && !threeFingerHoldFired && !gestureContaminated && !twoFingerMoved && threeFingerPeakCount < 3 {
                    if (now - twoFingerChordFirstDownTs) <= 0.25 && activeViewTouches.count == 3 {
                        threeFingerChordActive = true
                        threeFingerChordStartTs = now
                        threeFingerPeakCount = 3
                        threeFingerHoldFired = false
                        threeFingerQuickTapSlopExceeded = false
                        threeFingerMoved = false
                        threeFingerChordStarts.removeAll(keepingCapacity: true)
                        var sumX: CGFloat = 0
                        var sumY: CGFloat = 0
                        for t in activeViewTouches {
                            let pt = t.location(in: self)
                            threeFingerChordStarts[ObjectIdentifier(t)] = pt
                            sumX += pt.x
                            sumY += pt.y
                        }
                        threeFingerCentroidViewPt = CGPoint(x: sumX / 3.0, y: sumY / 3.0)
                        cancelActiveSingleTouch()
                        multiTouchWaitingZero = true
                        isMultiTouchGestureActive = true

                        if isTouchMode && !isTabletTouchMode {
                            threeFingerHoldWork?.cancel()
                            let work = DispatchWorkItem { [weak self] in
                                guard let self,
                                      self.threeFingerChordActive,
                                      !self.threeFingerHoldFired,
                                      !self.threeFingerMoved,
                                      !self.gestureContaminated,
                                      self.threeFingerPeakCount == 3,
                                      self.isTouchMode,
                                      !self.isTabletTouchMode else { return }
                                self.threeFingerHoldWork = nil
                                self.threeFingerHoldFired = true
                                self.threeFingerChordActive = false
                                let (cx, cy) = self.normalizedDesktopPoint(from: self.threeFingerCentroidViewPt)
                                self.onThreeFingerHoldRightClick?(cx, cy)
                            }
                            threeFingerHoldWork = work
                            DispatchQueue.main.asyncAfter(deadline: .now() + 0.40, execute: work)
                        }
                    }
                } else if selfActiveCount >= 4 {
                    threeFingerPeakCount = selfActiveCount
                    cancelThreeFingerChord(markMoved: true)
                }
            }

            if phase == .moved {
                for t in touches {
                    let key = ObjectIdentifier(t)
                    let cur = t.location(in: self)
                    if let chordStart = twoFingerChordStarts[key] {
                        if hypot(cur.x - chordStart.x, cur.y - chordStart.y) > 12.0 {
                            twoFingerChordValid = false
                        }
                    }
                    if threeFingerChordActive, let start3 = threeFingerChordStarts[key] {
                        let disp3 = hypot(cur.x - start3.x, cur.y - start3.y)
                        if disp3 > 16.0 {
                            threeFingerQuickTapSlopExceeded = true
                        }
                        if disp3 > 18.0 {
                            cancelThreeFingerChord(markMoved: true)
                        }
                    }
                    if let start = trackedTouchStarts[key] {
                        let disp = hypot(cur.x - start.x, cur.y - start.y)
                        if selfActiveCount <= 1 && disp >= 10.0 {
                            gestureContaminated = true
                        }
                        if selfActiveCount == 2 && disp >= 12.0 {
                            twoFingerMoved = true
                        }
                    }
                }
            }

            if phase == .ended || phase == .cancelled {
                // Any finger lifting immediately cancels pending 3-finger hold so quick taps never race hold.
                threeFingerHoldWork?.cancel()
                threeFingerHoldWork = nil
                if phase == .cancelled {
                    cancelThreeFingerChord(markMoved: true)
                }
                for t in touches {
                    trackedTouchStarts.removeValue(forKey: ObjectIdentifier(t))
                }
                let allEnded = allViewTouches.allSatisfy { $0.phase == .ended || $0.phase == .cancelled }
                reportCanvasTouchActive(!allEnded)
                if allEnded || trackedTouchStarts.isEmpty {
                    if phase == .ended,
                       threeFingerChordActive,
                       !threeFingerHoldFired,
                       !threeFingerQuickTapSlopExceeded,
                       !threeFingerMoved,
                       !gestureContaminated,
                       threeFingerPeakCount == 3 {
                        let dur = CACurrentMediaTime() - threeFingerChordStartTs
                        if dur >= 0 && dur <= 0.26 {
                            cancelActiveSingleTouch()
                            let (cx, cy) = normalizedDesktopPoint(from: threeFingerCentroidViewPt)
                            if isTouchMode {
                                onThreeFingerQuickTap?(cx, cy)
                            } else {
                                onThreeFingerMiddleClick?()
                            }
                        }
                    }
                    threeFingerChordActive = false
                    threeFingerHoldFired = false
                    threeFingerQuickTapSlopExceeded = false
                    threeFingerPeakCount = 0
                    threeFingerChordStarts.removeAll()
                    multiTouchWaitingZero = false
                    isMultiTouchGestureActive = false
                }
            } else {
                reportCanvasTouchActive(selfActiveCount > 0)
            }

            if phase == .cancelled {
                cancelActiveSingleTouch()
                oneFingerScrollLastPt = nil
                oneFingerScrollVelX = 0
                oneFingerScrollVelY = 0
                return
            }
            if isMultiTouchGestureActive { return }
            if selfActiveCount >= 2 {
                // Never synthesize a new down from the finger left after a pinch or chord.
                multiTouchWaitingZero = true
                isMultiTouchGestureActive = true
                cancelActiveSingleTouch()
                return
            }

            let targetTouch: UITouch?
            if phase == .began {
                targetTouch = touches.first
                activeSingleTouch = targetTouch
            } else if let cur = activeSingleTouch, touches.contains(cur) {
                targetTouch = cur
            } else {
                return
            }
            guard let t = targetTouch else { return }

            let p = t.location(in: self)
            let (nx, ny) = normalizedDesktopPoint(from: p)
            let (_, _, vidW, vidH) = fittedVideoSize()
            var relDx: Float = 0
            var relDy: Float = 0
            var effectivePhase = phase
            if phase == .began {
                lastSingleViewPt = p
                oneFingerScrollLastPt = p
                oneFingerScrollLastTs = t.timestamp
                oneFingerScrollLastMoveWallTs = CACurrentMediaTime()
                oneFingerScrollVelX = 0
                oneFingerScrollVelY = 0
            } else if phase == .moved {
                if let prev = lastSingleViewPt {
                    // Unclamped isotropic delta: works anywhere on screen including portrait letterbox margins!
                    let denomW = max(140, vidW * max(1.0, scale))
                    let denomH = max(140, vidH * max(1.0, scale))
                    relDx = Float((p.x - prev.x) / denomW)
                    relDy = Float((p.y - prev.y) / denomH)
                    lastSingleViewPt = p
                    let dt = t.timestamp - oneFingerScrollLastTs
                    if let prevScroll = oneFingerScrollLastPt, dt > 0.001 && dt < 0.1 {
                        let instVx = (p.x - prevScroll.x) / CGFloat(dt)
                        let instVy = (p.y - prevScroll.y) / CGFloat(dt)
                        oneFingerScrollVelX = oneFingerScrollVelX == 0 ? instVx : (oneFingerScrollVelX * 0.45 + instVx * 0.55)
                        oneFingerScrollVelY = oneFingerScrollVelY == 0 ? instVy : (oneFingerScrollVelY * 0.45 + instVy * 0.55)
                    }
                    oneFingerScrollLastPt = p
                    oneFingerScrollLastTs = t.timestamp
                    oneFingerScrollLastMoveWallTs = CACurrentMediaTime()
                } else {
                    // Re-anchor cleanly when a single touch resumes moving after multi-touch cancellation
                    activeSingleTouch = t
                    lastSingleViewPt = p
                    oneFingerScrollLastPt = p
                    oneFingerScrollLastTs = t.timestamp
                    oneFingerScrollLastMoveWallTs = CACurrentMediaTime()
                    oneFingerScrollVelX = 0
                    oneFingerScrollVelY = 0
                    effectivePhase = .began
                }
            } else {
                activeSingleTouch = nil
                lastSingleViewPt = nil
            }
            onTouch?(nx, ny, relDx, relDy, p, effectivePhase, t.timestamp)
            if effectivePhase == .ended {
                if allowOneFingerInertiaScroll,
                   (canStartOneFingerInertia?() ?? false),
                   (CACurrentMediaTime() - oneFingerScrollLastMoveWallTs) <= 0.08 {
                    var vx = oneFingerScrollVelX
                    var vy = oneFingerScrollVelY
                    if abs(vy) > abs(vx) * 2.2 {
                        vx = 0
                    } else if abs(vx) > abs(vy) * 2.2 {
                        vy = 0
                    }
                    startScrollInertia(vx: vx, vy: vy, useOneFinger: true)
                }
                oneFingerScrollLastPt = nil
                oneFingerScrollVelX = 0
                oneFingerScrollVelY = 0
            }
        }

        override func touchesBegan(_ touches: Set<UITouch>, with event: UIEvent?) { dispatch(touches, event: event, phase: .began) }
        override func touchesMoved(_ touches: Set<UITouch>, with event: UIEvent?) { dispatch(touches, event: event, phase: .moved) }
        override func touchesEnded(_ touches: Set<UITouch>, with event: UIEvent?) { dispatch(touches, event: event, phase: .ended) }
        override func touchesCancelled(_ touches: Set<UITouch>, with event: UIEvent?) { dispatch(touches, event: event, phase: .cancelled) }
    }
}

private final class ScrollInertiaLinkProxy: NSObject {
    weak var owner: H264DisplayLayerView.TouchDisplayView?
    init(owner: H264DisplayLayerView.TouchDisplayView) { self.owner = owner }
    @objc func tick(_ link: CADisplayLink) {
        owner?.stepScrollInertia(link)
    }
}
#endif
