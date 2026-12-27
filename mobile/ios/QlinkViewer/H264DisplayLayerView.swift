import AVFoundation
import CoreMedia
import SwiftUI
#if os(iOS)
import GameController
import UIKit
#elseif os(macOS)
import AppKit
#endif
import VideoToolbox

/// Zero-copy Apple VideoToolbox / AVSampleBufferDisplayLayer H.264 Annex-B renderer.
/// Supports native 120Hz ProMotion displays, CMTimebase monotonic sync, strict IDR gating,
/// bounded anti-backlog dropping, foreground auto-recovery, and thread-safe aspect ratio reporting.
final class H264DisplayLayerController {
    private(set) var displayLayer = AVSampleBufferDisplayLayer()
    private var formatDesc: CMVideoFormatDescription?
    private var activeCodec: UInt8 = 1 // 1 = H.264, 2 = HEVC
    private var vps: Data?
    private var sps: Data?
    private var pps: Data?
    private let queue = DispatchQueue(label: "io.qlink.ios.h264", qos: .userInteractive)
    private let stateLock = NSLock()
    private var pendingUnits: [(Data, Bool, UInt32, UInt64, UInt8)] = []
    private var pumpScheduled = false
    private var admissionNeedsKeyframe = true
    private var recoveryRequested = false
    private var sessionResetRequested = false
    private var interruptionRequested = false
    private var recreateResetRequested = false
    private var layerRecreateInFlight = false
    private var isBackgrounded = false
    private var _allowBackgroundDecode = false
    private var _lastRenderedFrameAt: Date? = nil
    private var _presentedFrameCount: UInt64 = 0
    private var _presentedFps: Float = 0
    private var generation: UInt64 = 0
    private var waitingForKeyframe: Bool = true
    private var hasNotifiedFirstFrame: Bool = false
    private var firstHevcIdrAt: Date?
    private var hevcFallbackSent: Bool = false
    private var hevcLayerFailCount: Int = 0
    private var hevcLayerFailWindowStart = Date.distantPast
    private var notReadyBackpressureStreak: Int = 0
    private var lastIdrRecovery = Date.distantPast
    private var lastRtpTs90k: UInt32?
    private var monotonicPts90k: Int64 = 0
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
    private var lastFrameWallTime: CFAbsoluteTime = 0
    private var idlePauseWorkItem: DispatchWorkItem?
    private var emaFrameInterval: Double = 1.0 / 60.0
    private var lastDisplayRateUpdate: CFAbsoluteTime = 0

    /// Timestamp of the last frame cleanly enqueued into a healthy AVSampleBufferDisplayLayer.
    var lastRenderedFrameAt: Date? {
        stateLock.lock()
        let v = _lastRenderedFrameAt
        stateLock.unlock()
        return v
    }

    var presentedFrameCount: UInt64 {
        stateLock.lock()
        let v = _presentedFrameCount
        stateLock.unlock()
        return v
    }

    var presentedFps: Float {
        stateLock.lock()
        let v = _presentedFps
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

    var onNeedIdr: (() -> Void)?
    var onFirstFrameDisplayed: (() -> Void)?
    var onVideoAspectChanged: ((CGFloat) -> Void)?
    var onRequestCodecFallback: ((UInt8, UInt8, String) -> Void)?
    var onDecodePresent: ((Float, Float) -> Void)?
    var onLocalFrameDropped: ((UInt32) -> Void)?
    private var lastPresentAt: CFAbsoluteTime = 0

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
    func recreateDisplayLayer() {
        stateLock.lock()
        generation &+= 1
        pendingUnits.removeAll(keepingCapacity: true)
        admissionNeedsKeyframe = true
        recreateResetRequested = true
        _presentedFps = 0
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
        oldLayer.removeFromSuperlayer()
        #if os(iOS)
        attachedHostView?.ensureDisplayLayerAttached()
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
            self.stateLock.unlock()
            if !allowBg {
                self.recreateDisplayLayer()
                self.requestIdrThrottled(force: true)
            } else {
                self.recoverAfterInterruption()
            }
            if want {
                self.setProMotionActive(true, preferredFps: fps)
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
                self._presentedFps = 0
            }
            self.stateLock.unlock()
            self.setProMotionActive(false)
        }
        #endif
    }

    deinit {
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
    private func setProMotionActive(_ active: Bool, preferredFps: Float = 60) {
        #if os(iOS)
        let hwMax = Float(max(60, min(120, UIScreen.main.maximumFramesPerSecond)))
        let shouldRunLink = active && preferredFps > 68 && hwMax > 68
        let nextDesired: Float = shouldRunLink ? hwMax : 0
        // Record desired state synchronously BEFORE dispatching to `.main` so a rapid
        // `setProMotionActive(false)` (e.g. backgrounding/reset) can NEVER be overridden by an
        // earlier queued `setProMotionActive(true)` block!
        stateLock.lock()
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
            let lastWall = self.lastFrameWallTime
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
        proMotionWanted = false
        proMotionActiveFps = 0
        proMotionDesiredFps = 0
        proMotionLinkRunning = false
        _videoWidth = 0
        _videoHeight = 0
        _lastRenderedFrameAt = nil
        _presentedFrameCount = 0
        _presentedFps = 0
        lastFrameWallTime = 0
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
    func recoverAfterInterruption() {
        stateLock.lock()
        generation &+= 1
        pendingUnits.removeAll(keepingCapacity: true)
        admissionNeedsKeyframe = true
        interruptionRequested = true
        let schedule = !pumpScheduled
        pumpScheduled = true
        stateLock.unlock()
        if schedule {
            queue.async { [weak self] in self?.drainPendingUnits() }
        }
    }

    private func containsIdr(_ data: Data, codec: UInt8) -> Bool {
        data.withUnsafeBytes { raw -> Bool in
            let bytes = raw.bindMemory(to: UInt8.self)
            var i = 0
            while i + 3 < bytes.count {
                if bytes[i] == 0 && bytes[i + 1] == 0 {
                    var header = -1
                    if bytes[i + 2] == 1 { header = i + 3 }
                    else if i + 4 < bytes.count && bytes[i + 2] == 0 && bytes[i + 3] == 1 {
                        header = i + 4
                    }
                    if header >= 0 {
                        if codec == 2 {
                            let nalType = (bytes[header] >> 1) & 0x3F
                            if nalType >= 16 && nalType <= 21 { return true }
                        } else if bytes[header] & 0x1f == 5 {
                            return true
                        }
                    }
                }
                i += 1
            }
            return false
        }
    }

    /// Parses H.264/HEVC Annex-B NALUs -> extracts VPS/SPS/PPS -> converts slices to 4-byte AVCC/HVCC -> enqueues to displayLayer.
    /// Smooth 6-slot queue absorbs normal 5G TTI microbursts (2-5 frames) with ZERO frame drops and ZERO IDR storms!
    func enqueueAnnexB(_ annexB: Data, keyframe: Bool, rtpTs90k: UInt32, codec: UInt8 = 1) {
        guard !annexB.isEmpty else { return }
        // Trust Rust `ReconstructedFrame.keyframe` directly (eliminates duplicate O(N) byte-by-byte Annex-B scan on every P-frame!).
        let independent = keyframe
        stateLock.lock()
        if isBackgrounded && !_allowBackgroundDecode {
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
            pendingUnits.append((annexB, independent, rtpTs90k, generation, codec))
        }
        let schedule = !pumpScheduled
        pumpScheduled = true
        stateLock.unlock()
        if droppedLocally {
            onLocalFrameDropped?(1)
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
                waitingForKeyframe = true
                hasNotifiedFirstFrame = false
                firstHevcIdrAt = nil
                hevcFallbackSent = false
                hevcLayerFailCount = 0
                hevcLayerFailWindowStart = .distantPast
                notReadyBackpressureStreak = 0
                lastIdrRecovery = .distantPast
                lastRtpTs90k = nil
                monotonicPts90k = 0
                layer.flushAndRemoveImage()
            } else if recreated {
                vps = nil
                sps = nil
                pps = nil
                formatDesc = nil
                waitingForKeyframe = true
                firstHevcIdrAt = nil
                hevcLayerFailCount = 0
                notReadyBackpressureStreak = 0
                lastRtpTs90k = nil
                monotonicPts90k = 0
            } else if interrupted {
                waitingForKeyframe = true
                layer.flush()
            }
            if bgBlocked {
                return
            }
            if recover || interrupted {
                waitingForKeyframe = true
                requestIdrThrottled(force: false)
            }
            guard let (data, keyframe, timestamp, gen, codec) = unit else { return }
            processAnnexB(data, keyframeHint: keyframe, rtpTs90k: timestamp, expectedGen: gen, codec: codec)
            // Smooth 5G microburst pacing ONLY when 3+ P-frames clump into the exact same burst
            // (`remaining >= 2`); never inject 5.5-7.5ms artificial latency on normal 1-2 frame LAN/5G cadence!
            if remaining >= 2 && remaining <= 4 && !keyframe {
                let targetGap = min(0.004, max(0.0025, emaFrameInterval * 0.25))
                let elapsed = CFAbsoluteTimeGetCurrent() - lastPresentAt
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

    private func requestIdrThrottled(force: Bool) {
        let now = Date()
        if force || now.timeIntervalSince(lastIdrRecovery) > 0.15 {
            lastIdrRecovery = now
            onNeedIdr?()
        }
    }

    private func processAnnexB(_ data: Data, keyframeHint: Bool, rtpTs90k: UInt32, expectedGen: UInt64, codec: UInt8) {
        let decodeStart = CFAbsoluteTimeGetCurrent()
        stateLock.lock()
        let curGen = generation
        let bgBlocked = isBackgrounded && !_allowBackgroundDecode
        let layer = displayLayer
        stateLock.unlock()
        // Never feed VideoToolbox while backgrounded or when a newer keyframe/reset has superseded this unit!
        if bgBlocked || expectedGen != curGen {
            return
        }

        let isHevc = (codec == 2)
        if codec != activeCodec {
            activeCodec = codec
            vps = nil
            sps = nil
            pps = nil
            formatDesc = nil
            waitingForKeyframe = true
            firstHevcIdrAt = nil
            layer.flush()
        }

        // HEVC watchdog & self-healing:
        // - If HEVC has ALREADY displayed frames cleanly (`hasNotifiedFirstFrame == true`), a transient
        //   `layer.status == .failed` (e.g. Control Center, brief background, or 1 corrupt slice)
        //   MUST recreate the display layer + request IDR and stay on HEVC instead of permanently downgrading!
        //   Only fall back to H.264 after >=3 consecutive failures within 5s (or 1.2s startup timeout).
        if isHevc && !hevcFallbackSent {
            let failedNow = (layer.status == .failed || layer.error != nil)
            let timedOut = (!hasNotifiedFirstFrame && firstHevcIdrAt != nil && Date().timeIntervalSince(firstHevcIdrAt!) >= 1.2)
            if failedNow && hasNotifiedFirstFrame {
                let now = Date()
                if now.timeIntervalSince(hevcLayerFailWindowStart) > 5.0 {
                    hevcLayerFailWindowStart = now
                    hevcLayerFailCount = 1
                } else {
                    hevcLayerFailCount += 1
                }
                if hevcLayerFailCount < 3 {
                    waitingForKeyframe = true
                    recreateDisplayLayer()
                    requestIdrThrottled(force: true)
                    return
                }
            }
            if failedNow || timedOut {
                hevcFallbackSent = true
                waitingForKeyframe = true
                recreateDisplayLayer()
                let reason = failedNow ? "ios_vt_hevc_layer_failed" : "ios_vt_hevc_watchdog_1200ms"
                onRequestCodecFallback?(2, 1, reason)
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

        if paramChanged {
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
                            self?.onVideoAspectChanged?(aspect)
                        }
                    }
                }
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
            waitingForKeyframe = true
            notReadyBackpressureStreak = 0
            recreateDisplayLayer()
            requestIdrThrottled(force: true)
            return
        }
        if layer.requiresFlushToResumeDecoding {
            layer.flush()
            notReadyBackpressureStreak = 0
            needDecoderReset = true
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
            } else {
                // Brief 1.5ms yield for VSync handoff, then NEVER force-enqueue a P-frame into
                // a non-ready AVSampleBufferDisplayLayer (which causes silent HW slice/frame skips
                // and persistent HEVC DPB macroblock corruption!). Flush cleanly and request IDR.
                usleep(1500)
                if !layer.isReadyForMoreMediaData {
                    notReadyBackpressureStreak = 0
                    layer.flush()
                    waitingForKeyframe = true
                    onLocalFrameDropped?(1)
                    requestIdrThrottled(force: false)
                    return
                }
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

        // Monotonic 90kHz PTS derived from RTP timestamps prevents CoreMedia/VideoToolbox
        // HEVC inter-frame reordering artifacts caused by feeding duplicate `CMTime.zero` PTS
        // on burst-clumped P-frames, while keeping `DisplayImmediately = true` for 0-queue latency.
        if isIdr || needDecoderReset || lastRtpTs90k == nil {
            lastRtpTs90k = rtpTs90k
            if monotonicPts90k <= 0 {
                monotonicPts90k = 1000
            } else {
                monotonicPts90k += 1500
            }
        } else if let prevRtp = lastRtpTs90k {
            let delta = Int32(bitPattern: rtpTs90k &- prevRtp)
            lastRtpTs90k = rtpTs90k
            let step = (delta > 0 && delta <= 90_000) ? Int64(delta) : 1000
            monotonicPts90k += step
        }
        let pts = CMTime(value: monotonicPts90k, timescale: 90_000)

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

        let enqueueStart = CFAbsoluteTimeGetCurrent()
        layer.enqueue(sampleBuf)
        let afterEnqueue = CFAbsoluteTimeGetCurrent()
        // Never mark a failed layer enqueue as rendered/displayed! Immediately recreate and request IDR.
        if layer.status == .failed || layer.error != nil {
            waitingForKeyframe = true
            recreateDisplayLayer()
            requestIdrThrottled(force: true)
            return
        }
        let decMs = Float(max(0.05, (afterEnqueue - decodeStart) * 1000.0))
        if lastPresentAt > 0 {
            let rawDt = afterEnqueue - lastPresentAt
            // Ignore sub-4ms radio burst back-to-back timestamps so HUD/ProMotion doesn't see fake 200fps
            if rawDt >= 0.004 {
                let dt = max(0.007, min(0.5, rawDt))
                emaFrameInterval = emaFrameInterval * 0.85 + dt * 0.15
            }
        }
        let liveFps = Float(1.0 / max(0.006, emaFrameInterval))
        // `DisplayImmediately = true` presents on the next VSync; measure enqueue + display handoff latency.
        let activeHz: Float = liveFps > 68 ? 120.0 : (liveFps <= 34 ? 30.0 : 60.0)
        let vsyncHalfMs: Float = 500.0 / activeHz
        let handoffMs = Float(max(0.0, (afterEnqueue - enqueueStart) * 1000.0))
        lastPresentAt = afterEnqueue
        stateLock.lock()
        lastFrameWallTime = afterEnqueue
        _lastRenderedFrameAt = Date()
        _presentedFrameCount &+= 1
        _presentedFps = liveFps
        let currentActiveFps = proMotionActiveFps
        stateLock.unlock()
        onDecodePresent?(decMs, handoffMs + vsyncHalfMs * 0.5)
        if isIdr {
            waitingForKeyframe = false
            if isHevc && firstHevcIdrAt == nil {
                firstHevcIdrAt = Date()
            }
        }
        if !hasNotifiedFirstFrame {
            hasNotifiedFirstFrame = true
            stateLock.lock()
            proMotionWanted = true
            let floorFps = userPreferredFps
            stateLock.unlock()
            lastDisplayRateUpdate = afterEnqueue
            setProMotionActive(true, preferredFps: max(liveFps, floorFps))
            onFirstFrameDisplayed?()
        } else if (afterEnqueue - lastDisplayRateUpdate >= 0.75)
            || (currentActiveFps > 0 && liveFps > currentActiveFps + 15)
            || (currentActiveFps == 0 && liveFps > 68) {
            stateLock.lock()
            let floorFps = userPreferredFps
            stateLock.unlock()
            let targetFps = max(liveFps, floorFps)
            lastDisplayRateUpdate = afterEnqueue
            if targetFps > 68 || currentActiveFps > 0 {
                setProMotionActive(true, preferredFps: targetFps)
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
    let onTouch: (_ x: Float, _ y: Float, _ relDx: Float, _ relDy: Float, _ viewPt: CGPoint, _ phase: UITouch.Phase) -> Void
    let onTwoFingerScroll: (_ dx: Int32, _ dy: Int32) -> Void
    let onTwoFingerRightClick: () -> Void
    var onThreeFingerMiddleClick: (() -> Void)? = nil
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
    var onNativeTouchRightClick: ((_ x: Float, _ y: Float) -> Void)? = nil

    func makeUIView(context: Context) -> TouchDisplayView {
        let v = TouchDisplayView(controller: controller)
        v.pinchZoomEnabled = pinchZoomEnabled
        v.onTouch = onTouch
        v.onTwoFingerScroll = onTwoFingerScroll
        v.onTwoFingerRightClick = onTwoFingerRightClick
        v.onThreeFingerMiddleClick = onThreeFingerMiddleClick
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
        v.onNativeTouchRightClick = onNativeTouchRightClick
        v.onViewportChanged = { scale, pan in
            DispatchQueue.main.async {
                if abs(zoomScale - scale) > 0.005 {
                    zoomScale = scale
                }
                if hypot(panOffset.x - pan.x, panOffset.y - pan.y) > 0.25 {
                    panOffset = pan
                }
            }
        }
        v.lastResetTick = resetZoomTick
        return v
    }

    func updateUIView(_ uiView: TouchDisplayView, context: Context) {
        let wasTablet = uiView.isTabletTouchMode
        uiView.pinchZoomEnabled = pinchZoomEnabled
        uiView.onTouch = onTouch
        uiView.onTwoFingerScroll = onTwoFingerScroll
        uiView.onTwoFingerRightClick = onTwoFingerRightClick
        uiView.onThreeFingerMiddleClick = onThreeFingerMiddleClick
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
        uiView.onNativeTouchRightClick = onNativeTouchRightClick
        if wasTablet && (!isTabletTouchMode || !isTouchMode) {
            uiView.cancelAllNativeTouches()
        }
        if uiView.lastResetTick != resetZoomTick {
            uiView.lastResetTick = resetZoomTick
            uiView.resetZoom(animated: true)
        } else {
            uiView.applyExternalPanIfNeeded(panOffset)
            uiView.reclampPanIfNeeded()
        }
        uiView.setKeyboardPanY(keyboardPanY)
    }

    final class TouchDisplayView: UIView, UIGestureRecognizerDelegate {
        let controller: H264DisplayLayerController
        var pinchZoomEnabled: Bool = true
        var onTouch: ((Float, Float, Float, Float, CGPoint, UITouch.Phase) -> Void)?
        var onTwoFingerScroll: ((Int32, Int32) -> Void)?
        var onTwoFingerRightClick: (() -> Void)?
        var onThreeFingerMiddleClick: (() -> Void)?
        var onCanvasTouchActiveChanged: ((Bool) -> Void)?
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
        var onNativeTouchRightClick: ((Float, Float) -> Void)?
        var lastResetTick: Int = 0

        private var ignoredLetterboxTouches: Set<ObjectIdentifier> = []
        private var activeNativeTouches: [ObjectIdentifier: (id: UInt32, x: Float, y: Float, startPt: CGPoint)] = [:]
        private var nextNativeTouchId: UInt32 = 1
        private var tabletLongPressWork: DispatchWorkItem? = nil

        private var scale: CGFloat = 1.0
        private var panOffset: CGPoint = .zero
        private var keyboardPanY: CGFloat = 0
        private var lastLayoutBounds: CGSize = .zero
        private var lastLayoutAspect: CGFloat = 0
        private var pinchStartScale: CGFloat = 1.0
        private var pinchStartPan: CGPoint = .zero
        private var pinchAnchor: CGPoint = .zero
        private var panStartOffset: CGPoint = .zero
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
        private var gestureContaminated = false
        private var trackedTouchStarts: [ObjectIdentifier: CGPoint] = [:]
        private var lastReportedCanvasTouchActive = false
        private var twoFingerMode: TwoFingerMode = .undecided

        init(controller: H264DisplayLayerController) {
            self.controller = controller
            super.init(frame: .zero)
            isMultipleTouchEnabled = true
            clipsToBounds = true
            backgroundColor = .black
            controller.attachHostView(self)
            layer.addSublayer(controller.displayLayer)

            let pinch = UIPinchGestureRecognizer(target: self, action: #selector(handlePinch(_:)))
            pinch.delegate = self
            pinch.cancelsTouchesInView = true
            addGestureRecognizer(pinch)

            let twoFingerPan = UIPanGestureRecognizer(target: self, action: #selector(handleTwoFingerPan(_:)))
            twoFingerPan.minimumNumberOfTouches = 2
            twoFingerPan.maximumNumberOfTouches = 2
            twoFingerPan.delegate = self
            twoFingerPan.cancelsTouchesInView = true
            addGestureRecognizer(twoFingerPan)

            let twoFingerTap = UITapGestureRecognizer(target: self, action: #selector(handleTwoFingerTap(_:)))
            twoFingerTap.numberOfTouchesRequired = 2
            twoFingerTap.numberOfTapsRequired = 1
            twoFingerTap.delegate = self
            twoFingerTap.cancelsTouchesInView = true
            addGestureRecognizer(twoFingerTap)

            let threeFingerTap = UITapGestureRecognizer(target: self, action: #selector(handleThreeFingerTap(_:)))
            threeFingerTap.numberOfTouchesRequired = 3
            threeFingerTap.numberOfTapsRequired = 1
            threeFingerTap.delegate = self
            threeFingerTap.cancelsTouchesInView = true
            addGestureRecognizer(threeFingerTap)

            // Strict anti-misfire: 2-finger & 3-finger taps must fail if pinch or 2-finger pan succeeds
            twoFingerTap.require(toFail: threeFingerTap)
            twoFingerTap.require(toFail: pinch)
            twoFingerTap.require(toFail: twoFingerPan)
            threeFingerTap.require(toFail: pinch)
            threeFingerTap.require(toFail: twoFingerPan)
        }
        required init?(coder: NSCoder) { fatalError() }

        func gestureRecognizer(
            _ gestureRecognizer: UIGestureRecognizer,
            shouldReceive touch: UITouch
        ) -> Bool {
            if GCMouse.current != nil && touch.type == .indirectPointer {
                return false
            }
            // In native Windows multi-touch mode (Tablet Touch), forward all multi-touch contacts
            // straight to `InjectTouchInput` without UIKit recognizers stealing or cancelling touches.
            if isTouchMode && isTabletTouchMode {
                return false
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

        override func willMove(toWindow newWindow: UIWindow?) {
            super.willMove(toWindow: newWindow)
            if newWindow == nil {
                stopScrollInertia()
                cancelAllNativeTouches()
            }
        }

        deinit {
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
            if let subs = layer.sublayers {
                for sub in subs where sub is AVSampleBufferDisplayLayer && sub !== activeLayer {
                    sub.removeFromSuperlayer()
                }
            }
            if activeLayer.superlayer !== layer {
                activeLayer.removeFromSuperlayer()
                layer.insertSublayer(activeLayer, at: 0)
            }
            if bounds.width > 0 && bounds.height > 0 {
                CATransaction.begin()
                CATransaction.setDisableActions(true)
                activeLayer.bounds = bounds
                activeLayer.position = CGPoint(x: bounds.midX, y: bounds.midY)
                applyTransform(animated: false)
                CATransaction.commit()
            }
        }

        override func layoutSubviews() {
            super.layoutSubviews()
            if bounds.width > 0 && bounds.height > 0 {
                lastLayoutBounds = bounds.size
                lastLayoutAspect = controller.videoAspect
                if scale > 1.01 {
                    let prev = panOffset
                    clampPan()
                    if hypot(prev.x - panOffset.x, prev.y - panOffset.y) > 0.25 {
                        onViewportChanged?(scale, panOffset)
                    }
                }
            }
            ensureDisplayLayerAttached()
        }

        func reclampPanIfNeeded() {
            guard bounds.width > 0 && bounds.height > 0 else { return }
            let aspect = controller.videoAspect
            let boundsChanged = abs(bounds.width - lastLayoutBounds.width) > 0.5 || abs(bounds.height - lastLayoutBounds.height) > 0.5
            let aspectChanged = abs(aspect - lastLayoutAspect) > 0.002
            guard boundsChanged || aspectChanged else { return }
            lastLayoutBounds = bounds.size
            lastLayoutAspect = aspect
            if scale > 1.01 {
                let prev = panOffset
                clampPan()
                applyTransform(animated: false)
                if hypot(prev.x - panOffset.x, prev.y - panOffset.y) > 0.25 {
                    onViewportChanged?(scale, panOffset)
                }
            }
        }

        func resetZoom(animated: Bool) {
            scale = 1.0
            panOffset = .zero
            applyTransform(animated: animated)
            onViewportChanged?(1.0, .zero)
        }

        func applyExternalPanIfNeeded(_ targetPan: CGPoint) {
            guard scale > 1.01, !isMultiTouchGestureActive else { return }
            guard hypot(panOffset.x - targetPan.x, panOffset.y - targetPan.y) > 0.25 else { return }
            panOffset = targetPan
            clampPan()
            applyTransform(animated: false)
        }

        func setKeyboardPanY(_ targetY: CGFloat) {
            guard abs(keyboardPanY - targetY) > 0.5 else { return }
            keyboardPanY = targetY
            applyTransform(animated: true)
        }

        private func cancelActiveSingleTouch() {
            let hadActive = activeSingleTouch != nil || lastSingleViewPt != nil
            activeSingleTouch = nil
            lastSingleViewPt = nil
            if hadActive {
                onTouch?(0, 0, 0, 0, .zero, .cancelled)
            }
        }

        @objc private func handleTwoFingerTap(_ gr: UITapGestureRecognizer) {
            guard gr.state == .ended && !twoFingerMoved && !threeFingerMoved && !gestureContaminated else { return }
            if isTouchMode {
                let gap = twoFingerChordSecondDownTs - twoFingerChordFirstDownTs
                let withinGap = twoFingerChordPeakCount == 2 && gap >= 0 && gap <= 0.160
                if twoFingerChordValid && withinGap {
                    cancelActiveSingleTouch()
                    let cPt = gr.location(in: self)
                    let (cx, cy) = normalizedDesktopPoint(from: cPt)
                    onTwoFingerPrecisionToggle?(cx, cy)
                }
                // Strictly suppress right-click in touch mode
                return
            }
            cancelActiveSingleTouch()
            onTwoFingerRightClick?()
        }

        @objc private func handleThreeFingerTap(_ gr: UITapGestureRecognizer) {
            if gr.state == .ended && !twoFingerMoved && !threeFingerMoved && !gestureContaminated {
                cancelActiveSingleTouch()
                onThreeFingerMiddleClick?()
            }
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
            twoFingerMoved = false
            twoFingerMode = .undecided
            if remainingTouches == 0 && trackedTouchStarts.isEmpty {
                multiTouchWaitingZero = false
                isMultiTouchGestureActive = false
            } else {
                // Keep multi-touch guard armed until ALL active touches actually end/cancel.
                multiTouchWaitingZero = true
            }
        }

        @objc private func handlePinch(_ gr: UIPinchGestureRecognizer) {
            guard pinchZoomEnabled else { return }
            switch gr.state {
            case .began:
                stopScrollInertia()
                isMultiTouchGestureActive = true
                multiTouchWaitingZero = false
                cancelActiveSingleTouch()
                pinchStartScale = scale
                pinchStartPan = panOffset
                pinchAnchor = gr.location(in: self)
            case .changed:
                if twoFingerMode == .scrollOrPan { return }
                if twoFingerMode == .undecided {
                    guard abs(gr.scale - 1.0) >= 0.10 else { return }
                    twoFingerMode = .pinch
                    twoFingerChordValid = false
                    pinchStartScale = scale
                    pinchStartPan = panOffset
                    pinchAnchor = gr.location(in: self)
                    gr.scale = 1.0
                }
                twoFingerMoved = true
                twoFingerChordValid = false
                let nextScale = max(1.0, min(5.0, pinchStartScale * gr.scale))
                let ratio = nextScale / max(1.0, pinchStartScale)
                scale = nextScale
                if scale <= 1.01 {
                    scale = 1.0
                    panOffset = .zero
                } else {
                    let ax = pinchAnchor.x - bounds.midX
                    let ay = pinchAnchor.y - bounds.midY
                    panOffset = CGPoint(
                        x: ax * (1.0 - ratio) + pinchStartPan.x * ratio,
                        y: ay * (1.0 - ratio) + pinchStartPan.y * ratio
                    )
                    clampPan()
                }
                applyTransform(animated: false)
                onViewportChanged?(scale, panOffset)
            case .ended, .cancelled, .failed:
                if scale < 1.05 {
                    scale = 1.0
                    panOffset = .zero
                    applyTransform(animated: true)
                    onViewportChanged?(1.0, .zero)
                }
                finishMultiTouchSafely(remainingTouches: gr.numberOfTouches)
            default: break
            }
        }

        @objc private func handleTwoFingerPan(_ gr: UIPanGestureRecognizer) {
            switch gr.state {
            case .began:
                stopScrollInertia()
                isMultiTouchGestureActive = true
                multiTouchWaitingZero = false
                twoFingerMoved = false
                cancelActiveSingleTouch()
                panStartOffset = panOffset
                lastTwoFingerPt = gr.translation(in: self)
                scrollAccumX = 0
                scrollAccumY = 0
                twoFingerScrollAnchored = false
                twoFingerScrollAnchorPt = gr.location(in: self)
            case .changed:
                if twoFingerMode == .pinch { return }
                let tr = gr.translation(in: self)
                // 12pt deadzone protects 2-finger tap right-click while engaging trackpad scroll cleanly
                if !twoFingerMoved && hypot(tr.x, tr.y) >= 12.0 {
                    twoFingerMoved = true
                    twoFingerChordValid = false
                    if twoFingerMode == .undecided {
                        twoFingerMode = .scrollOrPan
                    }
                    panStartOffset = panOffset
                    lastTwoFingerPt = tr
                }
                guard twoFingerMoved else { return }
                // In Phone Direct Touch mode, 1-finger swipe pans zoomed viewport while 2-finger pan
                // ALWAYS scrolls remote pages (even when zoomed in!).
                let directTouchMode = isTouchMode && !isTabletTouchMode && !isPrecisionPointerMode
                let twoFingerPansViewport = pinchZoomEnabled && scale > 1.02 && !directTouchMode
                if twoFingerPansViewport {
                    let stepX = tr.x - lastTwoFingerPt.x
                    let stepY = tr.y - lastTwoFingerPt.y
                    lastTwoFingerPt = tr
                    panOffset = CGPoint(x: panOffset.x + stepX, y: panOffset.y + stepY)
                    clampPan()
                    applyTransform(animated: false)
                    onViewportChanged?(scale, panOffset)
                } else {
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
                        if directTouchMode && !twoFingerScrollAnchored {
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
                let directTouchMode = isTouchMode && !isTabletTouchMode && !isPrecisionPointerMode
                let twoFingerDrivesScroll = directTouchMode || (!pinchZoomEnabled || scale <= 1.02)
                if gr.state == .ended && twoFingerMoved && twoFingerMode != .pinch && twoFingerDrivesScroll {
                    let v = gr.velocity(in: self)
                    startScrollInertia(vx: v.x, vy: v.y)
                }
                finishMultiTouchSafely(remainingTouches: gr.numberOfTouches)
            default: break
            }
        }

        private func clampPan() {
            let (_, _, vidW, vidH) = fittedVideoSize()
            let maxX = max(0, (vidW * scale - bounds.width) * 0.5)
            let maxY = max(0, (vidH * scale - bounds.height) * 0.5)
            panOffset.x = min(max(-maxX, panOffset.x), maxX)
            panOffset.y = min(max(-maxY, panOffset.y), maxY)
        }

        private func applyTransform(animated: Bool) {
            CATransaction.begin()
            CATransaction.setDisableActions(!animated)
            CATransaction.setAnimationDuration(0.24)
            var t = CATransform3DIdentity
            t = CATransform3DTranslate(t, panOffset.x, panOffset.y + keyboardPanY, 0)
            t = CATransform3DScale(t, scale, scale, 1)
            controller.displayLayer.transform = t
            CATransaction.commit()
        }

        private func fittedVideoSize() -> (vx0: CGFloat, vy0: CGFloat, vidW: CGFloat, vidH: CGFloat) {
            let bw = max(1, bounds.width)
            let bh = max(1, bounds.height)
            let aspect = max(0.3, min(4.0, controller.videoAspect))
            let vidW: CGFloat
            let vidH: CGFloat
            if bw / bh > aspect {
                vidH = bh
                vidW = bh * aspect
            } else {
                vidW = bw
                vidH = bw / aspect
            }
            return ((bw - vidW) * 0.5, (bh - vidH) * 0.5, max(1, vidW), max(1, vidH))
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

        private func normalizedDesktopPoint(from viewPoint: CGPoint) -> (Float, Float) {
            let bw = max(1, bounds.width)
            let bh = max(1, bounds.height)
            let z = max(1.0, scale)
            let unzoomedX = (viewPoint.x - bw * 0.5 - panOffset.x) / z + bw * 0.5
            let unzoomedY = (viewPoint.y - bh * 0.5 - (panOffset.y + keyboardPanY)) / z + bh * 0.5
            let (vx0, vy0, vidW, vidH) = fittedVideoSize()
            let hardSnap = 2.0 / z
            let easeBand = 4.0 / z
            let relX = unzoomedX - vx0
            let relY = unzoomedY - vy0
            let nx = Self.ergonomicEdgeAxis(relX, span: vidW, hardSnap: hardSnap, easeBand: easeBand)
            let ny = Self.ergonomicEdgeAxis(relY, span: vidH, hardSnap: hardSnap, easeBand: easeBand)
            return (nx, ny)
        }

        private func reportCanvasTouchActive(_ active: Bool) {
            if active != lastReportedCanvasTouchActive {
                lastReportedCanvasTouchActive = active
                onCanvasTouchActiveChanged?(active)
            }
        }

        private func filterIndirectPointerTouches(_ touches: Set<UITouch>) -> Set<UITouch> {
            guard GCMouse.current != nil else { return touches }
            return touches.filter { $0.type != .indirectPointer }
        }

        private func videoContentRect() -> CGRect {
            let bw = max(1, bounds.width)
            let bh = max(1, bounds.height)
            let (vx0, vy0, vidW, vidH) = fittedVideoSize()
            let z = max(1.0, scale)
            let left = (vx0 - bw * 0.5) * z + bw * 0.5 + panOffset.x
            let top = (vy0 - bh * 0.5) * z + bh * 0.5 + panOffset.y + keyboardPanY
            return CGRect(x: left, y: top, width: vidW * z, height: vidH * z)
        }

        func cancelAllNativeTouches() {
            tabletLongPressWork?.cancel()
            tabletLongPressWork = nil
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
                    activeNativeTouches[key] = (id: id, x: nx, y: ny, startPt: pt)
                    changedIds[key] = 1 // Down
                    emittedContacts.append((id: id, phase: 1, x: nx, y: ny))
                case .moved:
                    guard var cur = activeNativeTouches[key] else { continue }
                    if hypot(pt.x - cur.startPt.x, pt.y - cur.startPt.y) > 10.0 {
                        tabletLongPressWork?.cancel()
                        tabletLongPressWork = nil
                    }
                    cur.x = nx
                    cur.y = ny
                    activeNativeTouches[key] = cur
                    changedIds[key] = 2 // Move
                    emittedContacts.append((id: cur.id, phase: 2, x: nx, y: ny))
                case .ended:
                    tabletLongPressWork?.cancel()
                    tabletLongPressWork = nil
                    if let cur = activeNativeTouches.removeValue(forKey: key) {
                        changedIds[key] = 3 // Up
                        emittedContacts.append((id: cur.id, phase: 3, x: nx, y: ny))
                    }
                case .cancelled:
                    tabletLongPressWork?.cancel()
                    tabletLongPressWork = nil
                    if let cur = activeNativeTouches.removeValue(forKey: key) {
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

            // Arm single-finger stationary long-press right-click (cancel immediately if 2nd finger lands!)
            if phase == .began {
                if activeNativeTouches.count == 1, let only = activeNativeTouches.values.first {
                    tabletLongPressWork?.cancel()
                    let anchorX = only.x
                    let anchorY = only.y
                    let work = DispatchWorkItem { [weak self] in
                        guard let self, self.activeNativeTouches.count == 1 else { return }
                        self.cancelAllNativeTouches()
                        self.onNativeTouchRightClick?(anchorX, anchorY)
                    }
                    tabletLongPressWork = work
                    DispatchQueue.main.asyncAfter(deadline: .now() + 0.42, execute: work)
                } else {
                    tabletLongPressWork?.cancel()
                    tabletLongPressWork = nil
                }
            }

            reportCanvasTouchActive(!activeNativeTouches.isEmpty)
            guard !emittedContacts.isEmpty else { return }
            let ids = emittedContacts.map(\.id)
            let phases = emittedContacts.map(\.phase)
            let xs = emittedContacts.map(\.x)
            let ys = emittedContacts.map(\.y)
            onNativeTouchFrame?(ids, phases, xs, ys)
        }

        private func dispatch(_ rawTouches: Set<UITouch>, event: UIEvent?, phase: UITouch.Phase) {
            let filtered = filterIndirectPointerTouches(rawTouches)
            guard !filtered.isEmpty else { return }

            // Letterbox Black-Bar Guard: in Direct Touch & Tablet Multi-Touch modes, ignore touches
            // starting in portrait black letterbox bars so taps never clamp to desktop edges!
            let touches: Set<UITouch>
            if isTouchMode && !isPrecisionPointerMode {
                if phase == .began {
                    let validRect = videoContentRect().insetBy(dx: -4, dy: -4)
                    var accepted: Set<UITouch> = []
                    for t in filtered {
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
                    for t in filtered {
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
                    for t in filtered { ignoredLetterboxTouches.remove(ObjectIdentifier(t)) }
                }
                touches = filtered
            }
            guard !touches.isEmpty else { return }

            // Native Windows multi-touch pass-through (up to 5 contacts) in Tablet Touch Mode
            if isTouchMode && isTabletTouchMode {
                cancelActiveSingleTouch()
                dispatchNativeTabletTouches(touches, event: event, phase: phase)
                return
            }

            let allViewTouches = event?.touches(for: self)?.filter {
                (GCMouse.current == nil || $0.type != .indirectPointer)
                    && !ignoredLetterboxTouches.contains(ObjectIdentifier($0))
            } ?? []
            let selfActiveCount = allViewTouches.filter {
                $0.phase == .began || $0.phase == .moved || $0.phase == .stationary
            }.count

            if phase == .began {
                // If all touches currently on the view are fresh `.began` touches, any prior
                // cancelled multi-touch gesture has fully completed.
                if multiTouchWaitingZero && allViewTouches.allSatisfy({ $0.phase == .began }) {
                    multiTouchWaitingZero = false
                    isMultiTouchGestureActive = false
                }
                stopScrollInertia()
                oneFingerScrollLastPt = nil
                oneFingerScrollLastTs = 0
                oneFingerScrollLastMoveWallTs = 0
                oneFingerScrollVelX = 0
                oneFingerScrollVelY = 0
                if trackedTouchStarts.isEmpty {
                    gestureContaminated = false
                    twoFingerMoved = false
                    threeFingerMoved = false
                    twoFingerChordFirstDownTs = CACurrentMediaTime()
                    twoFingerChordSecondDownTs = touches.count == 2 ? twoFingerChordFirstDownTs : 0
                    twoFingerChordPeakCount = touches.count
                    twoFingerChordValid = touches.count <= 2
                    twoFingerChordStarts.removeAll()
                } else if selfActiveCount == 2 && twoFingerChordPeakCount < 2 {
                    let now = CACurrentMediaTime()
                    twoFingerChordPeakCount = 2
                    twoFingerChordSecondDownTs = now
                    if (now - twoFingerChordFirstDownTs) > 0.160 {
                        twoFingerChordValid = false
                    }
                } else if selfActiveCount >= 3 {
                    twoFingerChordPeakCount = selfActiveCount
                    twoFingerChordValid = false
                }
                for t in touches {
                    let pt = t.location(in: self)
                    trackedTouchStarts[ObjectIdentifier(t)] = pt
                    twoFingerChordStarts[ObjectIdentifier(t)] = pt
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
                    if let start = trackedTouchStarts[key] {
                        let disp = hypot(cur.x - start.x, cur.y - start.y)
                        if selfActiveCount <= 1 && disp >= 10.0 {
                            gestureContaminated = true
                        }
                        if selfActiveCount >= 2 && disp >= 12.0 {
                            threeFingerMoved = true
                            twoFingerMoved = true
                        }
                    }
                }
            }

            if phase == .ended || phase == .cancelled {
                for t in touches {
                    trackedTouchStarts.removeValue(forKey: ObjectIdentifier(t))
                }
                let allEnded = allViewTouches.allSatisfy { $0.phase == .ended || $0.phase == .cancelled }
                reportCanvasTouchActive(!allEnded)
                if multiTouchWaitingZero && (allEnded || trackedTouchStarts.isEmpty) {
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
                cancelActiveSingleTouch()
                return
            }

            let targetTouch: UITouch?
            if phase == .began {
                targetTouch = touches.first
                activeSingleTouch = targetTouch
            } else if let cur = activeSingleTouch, touches.contains(cur) {
                targetTouch = cur
            } else if activeSingleTouch == nil && phase == .moved {
                // Only re-anchor an orphaned single touch on active movement; never synthesize an orphan .ended!
                targetTouch = touches.first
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
            onTouch?(nx, ny, relDx, relDy, p, effectivePhase)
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
